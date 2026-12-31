//! Seam S5, the frame view: what the simulation publishes once per frame for pe-render, pe-xr and pe-api, and the
//! hand inputs that flow the other way (xr.md 8.1; render.md 5, 8, 12; replica.md 7; divergence.md 8, 11.3;
//! world-model.md 9.3; api.md 9.1, 11).
//!
//! - **A plain value, published as `Arc<FrameView>`** into a slot the render thread reads without blocking the
//!   simulation. It is never mutated after publishing. Consumers take `&FrameView`; a mock is just a value.
//! - **Two poses** (divergence.md D1): the view carries the simulated pose only. The drawn pose is pe-render's own;
//!   the simulation never reads it. pe-render blends a correction when an object is marked
//!   [`ViewFlags::CORRECTED`], and never corrects the local player's hands or what they hold (D4).
//! - **Numbers reach the renderer only by subtracting a `Pos`** (the camera's), so a large coordinate never reaches
//!   a GPU float.
//! - **One-shot effects fire once:** each has a stable [`EffectKey`] across replays, and a replay that removes one
//!   lists its key in [`FrameView::retracted`].
//! - **Code commits activate or are voided at a frame's end** (logic.md 6.2a): [`FrameView::activations`] records
//!   each, keyed by [`ActivationKey`], and [`FrameView::activations_retracted`] names those a re-simulation no longer
//!   produced (S5 v1.8).
//! - **No GPU types here.** `GpuContext`, eye views and `render_views` are pe-render's, agreed between WS-render
//!   and WS-xr.
//!
//! **Provisional in v0:** the drawable component shapes ([`Shape`], [`Appearance`], [`Light`]) follow
//! world-model.md 3 and may gain fields with pe-world; [`Effect`]'s freshness fields, which WS-render and WS-diverge
//! settle with the display layer's tests.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bytes::Bytes;
use pe_core::coords::CellKey;

use crate::entry::{Class, DomainId};
use crate::ids::{EntryRef, Frame, Hash, MemberKey, ObjectId, Pos};
use crate::replica::{Outcome, Version};
use crate::time::HostTime;
use crate::view_objects::ViewObjects;

// ---- hands, from pe-xr and the desktop hand ------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Hand {
    Left,
    Right,
}

impl Hand {
    pub const BOTH: [Hand; 2] = [Hand::Left, Hand::Right];

    pub fn index(self) -> usize {
        match self {
            Hand::Left => 0,
            Hand::Right => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HandSource {
    Tracked,
    Controller,
    Desktop,
}

/// A pose in the local player's rig frame (the tracking space): metres, right-handed, +Y up, -Z forward. The
/// orientation is a unit quaternion in OpenXR's order, (x, y, z, w).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RigPose {
    pub position: [f32; 3],
    pub orientation: [f32; 4],
}

impl RigPose {
    pub const IDENTITY: RigPose = RigPose { position: [0.0; 3], orientation: [0.0, 0.0, 0.0, 1.0] };
}

/// One hand of the local player at one host time (xr.md 5.1). The simulation thread quantizes it into pe-world's
/// `Input` (a target `Pos`, a rotation, the grip and the engaged flag).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandInput {
    pub hand: Hand,
    pub source: HandSource,
    pub sampled_at: HostTime,
    /// Whether the pose is valid now. When false, the pose is the last valid one.
    pub tracked: bool,
    pub pose: RigPose,
    pub linear_velocity: Option<[f32; 3]>,
    pub angular_velocity: Option<[f32; 3]>,
    /// 0 open .. 1 closed.
    pub grip: f32,
    /// The grasp, decided on the author's machine with hysteresis.
    pub closed: bool,
    /// Bumped when the pose jumps for a reason other than motion, so a jump is never read as a throw.
    pub discontinuity: u32,
    /// A tracked hand's finger bends at the same time, rad, toward the palm (world-model.md 8.1, "Fingers"; the order
    /// of pe-world's finger set: the thumb's metacarpal, proximal and distal, then three joints per finger). `None`
    /// for a controller or the desktop hand, and for a tracked hand whose joints weren't all located this frame.
    pub fingers: Option<[f32; 15]>,
}

/// Written by pe-xr (or pe-render's desktop hand), read by the simulation thread.
pub trait HandFeed: Send + Sync {
    /// The local player's hand for a simulation frame's host time; `None` while the hand is absent.
    fn hand_at(&self, hand: Hand, at: HostTime) -> Option<HandInput>;
}

/// One sample of the local player's locomotion (friend-test locomotion; refound-plan.md piece 7). pe-xr's actions or
/// the desktop's keys write it, and the simulation thread reads it once a frame into the member's `Move` entry
/// (pe-world). Raw values only, never a derived velocity, so a controller can be wrapped later (the trinket seam).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveInput {
    pub sampled_at: HostTime,
    /// The movement stick after its dead zone: x right, y forward, each in -1..=1, and zero at rest.
    pub stick: [f32; 2],
    /// The yaw the stick is relative to, in the rig frame: radians about +Y, 0 facing -Z, positive turning left. The
    /// head's for head-relative movement, the left controller's for hand-relative.
    pub stick_yaw: f32,
    /// The cumulative heading the player has asked for, a wrapping angle (2^32 is one turn, positive turning left).
    /// The local side integrates snaps and smooth turns into it at the display's rate. The simulation only reads it,
    /// so a lost or thinned sample heals at the next (@fable-reviewer's yaw fix).
    pub heading: u32,
    /// Jump presses so far, wrapping. Each increase is one jump, a one-shot value the simulation applies once.
    pub jumps: u32,
    /// The head's pose in the rig frame. With room-scale walking it moves the body (refound-plan.md piece 7).
    pub head: RigPose,
    /// Whether the head pose is valid now. When false, `head` is the last valid one.
    pub tracked: bool,
}

/// Written by pe-xr (or the desktop's keys), read by the simulation thread.
pub trait MoveFeed: Send + Sync {
    /// The local player's locomotion for a simulation frame's host time. `None` while there is none: no headset and
    /// no desktop movement.
    fn move_at(&self, at: HostTime) -> Option<MoveInput>;
}

// ---- the view ------------------------------------------------------------------------------------------------------

/// The local player's rig in the world: an exact position, a rotation and a uniform scale (the player's scale). The
/// tracking space's origin: a tracked pose `p` in the rig frame is at `pos + rotation * (scale * p)` in the world. In a
/// world whose preset gives members a player body (S5 v1.12; world-model.md 8.2), the rig follows the local member's
/// body: at its feet, less the head's offset over the floor turned by the heading ([`FrameView::local_rig`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RigTransform {
    pub pos: Pos,
    pub rotation: [f32; 4],
    pub scale: f32,
}

/// An object's persistence class (world-model.md 3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObjectClass {
    /// Shared, hashed and saved.
    World,
    /// This machine's own: never shared or hashed.
    Local,
}

/// A blob by its content hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlobRef(pub Hash);

/// A solid's or a drawn mesh's shape (world-model.md 3.2), in the object's own space before its scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    Sphere {
        radius: f32,
    },
    Box {
        half_extents: [f32; 3],
    },
    Capsule {
        radius: f32,
        half_height: f32,
    },
    Mesh(BlobRef),
    /// Drawn only: a rectangle in the XY plane, its front toward +Z.
    Flat {
        half_extents: [f32; 2],
    },
}

/// How an object is drawn (S5 v1.18; world-model.md 3.2b, `Renderer`).
#[derive(Clone, Debug, PartialEq)]
pub struct Drawn {
    pub mesh: Shape,
    /// The mesh's bounding radius in metres, world scale applied.
    pub radius: f32,
    /// Whether it casts a shadow.
    pub shadows: bool,
    /// One for each material in a view, shared by every object that uses it.
    pub material: Arc<Material>,
}

impl Drawn {
    /// `mesh` in plain grey ([`Material::PLAIN`]), casting a shadow.
    pub fn plain(mesh: Shape, radius: f32) -> Drawn {
        Drawn { mesh, radius, shadows: true, material: Arc::new(Material::PLAIN) }
    }
}

/// Whether what is behind a surface shows through it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Blend {
    /// Alpha counts for nothing.
    #[default]
    Solid,
    /// Nothing is drawn where alpha is under [`Material::cutoff`].
    Cutout,
    Blended,
}

/// The pictures a material's values are multiplied by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Maps {
    pub color: Option<BlobRef>,
    pub normal: Option<BlobRef>,
    /// Its green.
    pub roughness: Option<BlobRef>,
    /// Its blue.
    pub metalness: Option<BlobRef>,
    /// Its red.
    pub occlusion: Option<BlobRef>,
    pub emissive: Option<BlobRef>,
}

/// What a surface looks like (world-model.md 3.2b, `Material` and `Standard`). Colours are linear.
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    /// The object it is on, the same from view to view; `None` for [`Material::PLAIN`].
    pub source: Option<ObjectId>,
    /// Who made that object. A player who hides them sees none of its `maps` (render.md 6, "Display meshes").
    pub by: Option<MemberKey>,
    pub blend: Blend,
    pub both_sides: bool,
    pub color: [f32; 4],
    pub emissive: [f32; 3],
    pub roughness: f32,
    pub metalness: f32,
    pub maps: Maps,
    pub normal_strength: f32,
    pub occlusion_strength: f32,
    pub cutoff: f32,
    /// How often the maps repeat across the mesh's texture coordinates, and how far they are moved.
    pub tile: [f32; 2],
    pub offset: [f32; 2],
    /// The normal map's green points down.
    pub green_down: bool,
    /// Pixels stay sharp up close.
    pub sharp: bool,
    /// Past its edges a map repeats its last pixel.
    pub clamp: bool,
    /// Shows the colour as it is, whatever light falls on it.
    pub unlit: bool,
    /// A player's shader, which draws the surface instead of the colours, numbers and maps above.
    pub custom: Option<Custom>,
}

/// A player's shader on a surface, with what it reads.
#[derive(Clone, Debug, PartialEq)]
pub struct Custom {
    pub shader: Hash,
    /// The numbers of its inputs, a 32-bit word each, in the shader's order.
    pub words: Arc<[u32]>,
    /// Its images, in the shader's order.
    pub images: Arc<[Option<BlobRef>]>,
    /// The material's own values were chosen to stand for it, so it may be drawn with them far away. They are what shows
    /// until the shader is there, and where it can't be drawn, either way.
    pub has_values: bool,
}

impl Material {
    /// What an object without a material is drawn with: plain grey.
    pub const PLAIN: Material = Material {
        source: None,
        by: None,
        blend: Blend::Solid,
        both_sides: false,
        color: [0.7, 0.7, 0.7, 1.0],
        emissive: [0.0; 3],
        roughness: 0.6,
        metalness: 0.0,
        maps: Maps { color: None, normal: None, roughness: None, metalness: None, occlusion: None, emissive: None },
        normal_strength: 1.0,
        occlusion_strength: 1.0,
        cutoff: 0.5,
        tile: [1.0; 2],
        offset: [0.0; 2],
        green_down: false,
        sharp: false,
        clamp: false,
        unlit: false,
        custom: None,
    };

    /// Whether it shows anything of its maker's besides values: what a player who hides them doesn't see.
    pub fn has_media(&self) -> bool {
        let m = &self.maps;
        let maps = [m.color, m.normal, m.roughness, m.metalness, m.occlusion, m.emissive];
        self.custom.is_some() || maps.iter().any(Option::is_some)
    }
}

/// A surface's colours and how it shines, as pe-render draws one. Colours are linear RGB(A).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Appearance {
    pub base_color: [f32; 4],
    pub emissive: [f32; 3],
    pub roughness: f32,
    pub metalness: f32,
    pub material: Option<BlobRef>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LightKind {
    Point,
    Spot { inner_angle: f32, outer_angle: f32 },
    Directional,
}

/// world-model.md 3.2, `Light`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    pub kind: LightKind,
    pub color: [f32; 3],
    pub intensity: f32,
    pub range: f32,
}

/// world-model.md 3.2, `Sound`: a sounding source as the display layer hears it. pe-replica lists only valid, enabled
/// rows, so a muted or broken source has none.
#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    pub generator: SoundGenerator,
    /// A point source at the object; otherwise an ambient bed heard near it.
    pub spatial: bool,
    /// The generator's variation (never its phase).
    pub seed: u32,
    /// Linear; 1 is the generator's calibrated level.
    pub gain: f32,
    /// Metres: an ambient bed's full-level zone (silent by 1.5 times it), a spatial source's reference distance.
    pub radius: f32,
}

/// What a [`Sound`] plays: one of the engine's built-in generators, or sound files.
#[derive(Clone, Debug, PartialEq)]
pub enum SoundGenerator {
    /// The procedural dawn ambience, with its breeze, bird and cricket layers' linear gains.
    DawnV8 { layers: [f32; 3] },
    /// Files, at the place the world gives them. Shared, since every object of a view has room for a sound.
    Clips(Arc<SoundClips>),
}

/// Sound files played in turn and where they are, at the view's frame (world-model.md 3.2, `Playback` and `Playlist`).
/// One file alone is a list of one. The place is agreed world state worked out for that frame, so a display layer goes
/// on from it by its own time since the view, and corrects itself at the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoundClips {
    /// Each file's manifest, the first `count`.
    pub files: [BlobRef; SoundClips::MAX],
    /// How long each is, microseconds.
    pub lengths_us: [u64; SoundClips::MAX],
    pub count: u8,
    /// The silence after each.
    pub gap_us: u64,
    /// After the last one's gap, the first again. Otherwise the end is the end.
    pub repeats: bool,
    /// Whether the place moves on.
    pub playing: bool,
    /// The place at the view's frame, from the first file's start, gaps included.
    pub at_us: u64,
    /// Who made the object it is on, as [`Face::by`].
    pub by: MemberKey,
}

impl SoundClips {
    pub const MAX: usize = 8;

    /// Whether the last file has ended `later_us` after the view's frame, for good.
    pub fn over(&self, later_us: u64) -> bool {
        let n = usize::from(self.count).min(Self::MAX);
        let files: u128 = self.lengths_us[..n].iter().map(|&l| u128::from(l)).sum();
        let gaps = u128::from(self.gap_us) * n.saturating_sub(1) as u128;
        !self.repeats && u128::from(self.at_us) + u128::from(later_us) >= files + gaps
    }

    /// Which file plays `later_us` after the view's frame, and how far into it, in microseconds. `None` in a gap, past
    /// the end, and while paused.
    pub fn at(&self, later_us: u64) -> Option<(usize, u64)> {
        if !self.playing {
            return None;
        }
        let n = usize::from(self.count).min(Self::MAX);
        let mut place = u128::from(self.at_us) + u128::from(later_us);
        let round: u128 = self.lengths_us[..n].iter().map(|&l| u128::from(l) + u128::from(self.gap_us)).sum();
        if self.repeats && round > 0 {
            place %= round;
        }
        for (k, &l) in self.lengths_us[..n].iter().enumerate() {
            if place < u128::from(l) {
                return Some((k, place as u64));
            }
            place = place.checked_sub(u128::from(l) + u128::from(self.gap_us))?;
        }
        None
    }
}

/// What an object shows on a flat face of it, toward its local +Z: a picture, or the card a file is drawn as
/// (world-model.md 3.2, `Picture` and `File`). pe-replica lists only valid rows.
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    pub shows: Shows,
    /// Width and height, metres, before the object's scale.
    pub size: [f32; 2],
    /// How far along local +Z from the object's origin it lies, metres, before the object's scale: the front of a box,
    /// or 0.
    pub lift: f32,
    /// Who made the object: who brought it in, or copied it.
    pub by: MemberKey,
}

/// What a [`Face`] shows. Its file's parts may not all be here yet.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Shows {
    /// `file`'s manifest.
    Picture { file: BlobRef, both_sides: bool },
    /// A file's card, on the box's front and back. One that plays has its controls on it: `playing` is whether it is.
    Card { file: BlobRef, kind: FileKind, len: u64, name: Arc<str>, playing: Option<bool> },
}

impl Shows {
    /// The manifest of the file it shows.
    pub fn file(&self) -> &BlobRef {
        match self {
            Shows::Picture { file, .. } | Shows::Card { file, .. } => file,
        }
    }
}

/// The file an object is, to take a copy of (world-model.md 3.2, `File`), whether or not anything shows it: its card is
/// a [`Face`], and a picture is drawn by a material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarriedFile {
    /// Its manifest. Its parts may not all be here yet.
    pub content: BlobRef,
    /// The object's name, which is the file's.
    pub name: Arc<str>,
    /// Who made the object: who brought it in, or copied it.
    pub by: MemberKey,
}

/// What a file says it is, for its card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FileKind {
    Other,
    Picture,
    Sound,
    Video,
}

/// Per-object flags for the display layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ViewFlags(pub u8);

impl ViewFlags {
    /// A hand of the local player: drawn from tracking, never corrected.
    pub const OWN_HAND: ViewFlags = ViewFlags(1);
    /// Held by a hand of the local player, in the current predicted state: never corrected.
    pub const HELD_LOCAL: ViewFlags = ViewFlags(2);
    /// Its simulated pose was rewritten by a replay, a repair or a merge since the last publication.
    pub const CORRECTED: ViewFlags = ViewFlags(4);
    /// A `Release` of it by the local player applied in the steps this view covers (render.md 8, D4's hand-off): a hold
    /// that ends in this view ended because the player let go, not by a lost race or a lapsed claim. Set by pe-app,
    /// which knows its own `Release` entries, from the view's step records (app.md 3, step 6).
    pub const RELEASED_LOCAL: ViewFlags = ViewFlags(8);
    /// Held by a hand of the local player ([`ViewFlags::HELD_LOCAL`] too), but kept more than [`BREAK_AWAY`] from its
    /// place in the hand in the simulation: blocked by a wall, say, or too heavy to follow (render.md 8, D4's
    /// break-away; S5 v1.9). It is drawn where it is simulated, still never corrected. Set by pe-replica, which knows
    /// each grab's place, at publication.
    pub const HELD_AWAY: ViewFlags = ViewFlags(16);
    /// The local player's own body, or a drawn part of it (S5 v1.12, the friend test's locomotion): the first-person
    /// view hides it, in VR and on the desktop, as the player's own head is never drawn either. Set by pe-replica on
    /// every object whose [`ViewObject::body_of`] is the local member.
    pub const OWN_BODY: ViewFlags = ViewFlags(32);
    /// A [`ViewFlags::HELD_AWAY`] object that touches something other than its holder's hands, in the simulation, or
    /// did within the last few publications: a wall, the floor, another object (render.md 8, D4's break-away). Only such an object is drawn where it is
    /// simulated. One that is away only because it lags its place, too heavy or too fast to follow, is still drawn at
    /// the drawn hand, at its simulated offset from the simulated hand, so the hand's run-ahead doesn't throw it out
    /// along the hand's path (@item:primordial-engine/friend-test-11-27-feedback-held-object-arc-still). Set by
    /// pe-replica at publication.
    pub const HELD_BLOCKED: ViewFlags = ViewFlags(64);

    pub fn contains(self, f: ViewFlags) -> bool {
        self.0 & f.0 == f.0
    }

    pub fn with(self, f: ViewFlags) -> ViewFlags {
        ViewFlags(self.0 | f.0)
    }
}

/// D4's break-away distance, m (render.md 8; provisional, @coordinator-opus): a held object kept farther
/// than this from its place in the hand is [`ViewFlags::HELD_AWAY`], drawn where it is simulated.
pub const BREAK_AWAY: f64 = 0.05;
/// The distance a [`ViewFlags::HELD_AWAY`] object must come back within before it is drawn at the hand again, m
/// (provisional): below [`BREAK_AWAY`], so a gap hovering near it doesn't flicker between the two (@design-reviewer's
/// L1 on the break-away).
pub const BREAK_BACK: f64 = 0.03;

/// Which hand holds an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Holder {
    pub member: MemberKey,
    /// The hand object. A held object's grip offset is its pose relative to this hand's simulated pose.
    /// `ObjectId::NONE` for a hand-less hold (an agent's grab, world-model.md 8.1): there is no grip to latch to,
    /// the hold is shown as such ("moved by X, hand-less"), and the object is never `HELD_LOCAL`.
    pub hand: ObjectId,
}

/// One object in the view.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewObject {
    pub id: ObjectId,
    pub class: ObjectClass,
    /// The simulated world pose.
    pub pos: Pos,
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    /// Live velocities, so the display layer can extrapolate between simulation frames.
    pub linear_velocity: [f32; 3],
    pub angular_velocity: [f32; 3],
    /// What is solid of it, its `Collider`: never drawn. What touches, grabs and finds a player's body goes by this.
    pub shape: Option<Shape>,
    pub light: Option<Light>,
    /// A sounding source on it, heard locally and never drawn (invisible by default).
    pub sound: Option<Sound>,
    /// What it shows on its front (S5 v1.17), drawn with the object and never touched. Shared: few objects have one.
    pub face: Option<Arc<Face>>,
    /// The file it is, if it is one. Shared, as `face` is.
    pub file: Option<Arc<CarriedFile>>,
    /// Its look (S5 v1.18). `None` for an object without a `Renderer`, one switched off, or one with an empty mesh.
    pub drawn: Option<Drawn>,
    /// `shape`'s bounding radius in metres, world scale applied (render.md 12); [`Self::seen_radius`] is the look's.
    pub radius: f32,
    /// For a hand: its member, and which hand.
    pub hand_of: Option<(MemberKey, Hand)>,
    /// For a player's body (S5 v1.12; world-model.md 8.2): its member. Set on the body's root and on each of its
    /// children that is not a hand, such as its drawn capsule: what pe-render draws as that player's body, or hides as
    /// [`ViewFlags::OWN_BODY`]. Such an object's velocities are the body's, from its player in the physics, so it
    /// extrapolates with the body. `None` on everything else, and in a world without bodies.
    pub body_of: Option<MemberKey>,
    pub held_by: Option<Holder>,
    /// For a hand (S5 v1.14): its grip from its newest input, 0 open to 1 closed, as every hand entry carries it
    /// (world-model.md `HandPose::grip`). pe-render curls that player's paw by it (render.md 8.5). `None` on
    /// everything else.
    pub grip: Option<f32>,
    /// For a hand (S5 v1.15): its newest recorded finger bends, rad, in pe-world's finger-set order (the thumb's
    /// metacarpal, proximal and distal, then three joints per finger; world-model.md 8.1, "Fingers"). `None` when the
    /// hand has none (a controller, the desktop hand, tracking lost), and on everything else. pe-render poses that
    /// player's paw by it (render.md 8.5).
    pub fingers: Option<[f32; 15]>,
    pub flags: ViewFlags,
    /// The object's edit version, so a UI can show "changed by the agent"; `None` for an object no edit has written
    /// (genesis, or trusted engine code).
    pub version: Option<Version>,
}

impl ViewObject {
    /// Whether anything of its own is drawn: invisible by default (render.md 6).
    pub fn is_drawn(&self) -> bool {
        self.drawn.is_some()
    }

    /// The bounding radius of what is drawn, or of what is solid when nothing is.
    pub fn seen_radius(&self) -> f32 {
        self.drawn.as_ref().map_or(self.radius, |d| d.radius)
    }
}

/// What caused an effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EffectCause {
    Entry(EntryRef),
    Physics,
    Logic,
}

/// The kind of a one-shot effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EffectKind {
    GrabWon,
    /// A grab lost a race; the effect's data names the winner.
    GrabLost,
    EditApplied,
    EditRefused,
    ContactBegin,
    /// An event a script declared (logic.md 3.2). The number is the first 8 bytes, little-endian, of
    /// `Hash::of("pe.script.event", asset ‖ name)`: the script's 32-byte asset id, then the UTF-8 name of the event
    /// type as its system's `emits` list declares it. So it stays the same when a script reorders that list, and for
    /// every system that emits it (@coordinator-opus; S5 v1.7). Such an effect's cause is
    /// [`EffectCause::Logic`]; its `object` is the emitting object, `at` that object's world position after the stage,
    /// `data` the event's bytes, `own` false, and `ordinal` counts that object's events of this kind in the frame, in
    /// stage order. A re-simulated one has no `trigger_arrived`, so it is never played (D6), though it can be
    /// retracted.
    Script(u64),
}

/// An effect's key, stable across replays (divergence.md D6): a key already played is never played again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EffectKey {
    pub frame: Frame,
    pub cause: EffectCause,
    pub object: ObjectId,
    pub kind: EffectKind,
    /// The ordinal among that object's events of that frame.
    pub ordinal: u32,
}

/// A one-shot effect: a sound, particles, a haptic pulse.
#[derive(Clone, Debug, PartialEq)]
pub struct Effect {
    pub key: EffectKey,
    pub at: Pos,
    /// Caused by the local player's own action: plays at once.
    pub own: bool,
    /// It arose in a re-simulation of its frame, not the first simulation.
    pub resimulated: bool,
    /// For a re-simulated effect, when the entry whose arrival caused the re-simulation arrived. An effect with no
    /// newly arrived cause (a repair, a merge) has `None` and is never played (D6); otherwise it plays only within
    /// `T_effect_lag` (1 s) of its frame.
    pub trigger_arrived: Option<HostTime>,
    /// Kind-specific data.
    pub data: Bytes,
}

/// A collision hit in this machine's physics (S5 v1.11; the friend test's impact sounds): two bodies approached
/// along their contact normal at the world's hit threshold (1 m/s) or faster and pushed apart (pe-physics `Hit`). It
/// is for sounds only. Nothing reads it back into the simulation, and it is not part of any root.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    /// The frame whose physics step produced it.
    pub frame: Frame,
    /// That frame's host time on the shared time base, as [`FrameView::sim_time`] is the view's.
    pub sim_time: HostTime,
    /// It arose in a re-simulation of its frame, not the frame's first step on this machine (as
    /// [`Effect::resimulated`]).
    pub resimulated: bool,
    /// The two bodies' objects, in the physics' order for the contact.
    pub a: ObjectId,
    pub b: ObjectId,
    /// The objects whose shapes touched: the body itself, or the compound child whose `Collider` it was. Its material
    /// in the same view is the hit's on that side.
    pub part_a: ObjectId,
    pub part_b: ObjectId,
    /// Where they met, in world coordinates.
    pub at: Pos,
    /// The contact normal, a unit vector from `a` to `b`.
    pub normal: [f32; 3],
    /// How fast they approached along the normal, in m/s.
    pub speed: f32,
}

/// The view's counters for this publication.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewCounters {
    /// Objects whose simulated pose a re-simulation changed since the last view.
    pub corrections: u32,
    /// The deepest rollback since the last view, in frames.
    pub deepest_rollback: u64,
    pub frames_resimulated: u64,
    /// Floating-point environment resets by the guard.
    pub fp_resets: u32,
    /// The local member's own interactions (grab begins, pushes and throws) whose body the final history left other
    /// than the author first simulated it: a correction that hit a body this member had just acted on (replica.md
    /// 3.4; S5 v1.10). Counted as each frame goes final.
    pub interactions_corrected: u32,
    /// Objects the replica's rolling check found otherwise than the last view had them, though nothing told it they had
    /// changed (replica.md 7; S5 v1.19). The view that counts one has it right. Each is a bug to report.
    pub missed: u32,
    /// The objects that check has compared: at 0 it never ran, and `missed` says nothing.
    pub compared: u64,
    /// It found objects wrong a second time, so every object is built anew for each view from here on.
    pub kept_off: bool,
}

/// An entry stepped, with its outcome: the change record beside S5 (api.md 9.1), for WorldApi's `apply`, `watch` and
/// history. A re-stepped entry appears again; the newest verdict wins, and within one view a later record of the same
/// entry is the newer one.
///
/// **Complete at the final frame** (S5 v1.4 and v1.5; @ballpit-viz, after @shader-reviewer's L1 on
/// render.md 8.1; @coordinator-opus). A view's `changes`, with those of the views
/// before it, hold the final verdict of every entry stamped below that view's `final_frame` (a cut at frame `f` covers
/// the entries stamped below `f`; S3), as the newest record of that entry. A view's `changes` may carry the final
/// record of an entry together with the `final_frame` that first passes its frame, so a reader applies a view's
/// `changes` before its `final_frame`; no record of an entry reaches a view whose *predecessor's* `final_frame` was
/// already past its frame (S5 v1.6; @design-reviewer's Low 2 on harness/changes, the reading pe-replica builds),
/// except a [`StepRecord::corrected`] one, and the first verdict of an entry held over (v1.13, below).
/// pe-render's notices and WorldApi's `watch` tell a verdict once `final_frame` passes its entry's frame, and rely
/// on this. It holds
/// because `final_frame` is my last agreed cut, which a diverged replica does not move, and because the replica
/// records, before `final_frame` passes them:
/// - the entries it re-steps while finalizing (its own root check, and its rebase onto the floor);
/// - after a rung-1 repair, the entries the replay re-stepped from my last agreed cut;
/// - after a rung-2 import at a cut, one [`Outcome::Unknown`] for each entry of the cut's order from my last agreed
///   cut up to the cut: they were stepped on the wrong state, and this replica cannot know their verdicts;
/// - one [`Outcome::Dropped`] for each entry it stepped that the final order leaves out (voided, or pending below a
///   final cut, which only a void ends). With re-runs swapped in (v0.1.3), a later final cut may still include a
///   pending one: it stays without a verdict until S3 voids it (`Dropped`, then), a cut includes it (applied or
///   refused, then, as a correction), or S3 keeps its frame no more (`Unknown`, then).
///
/// **Corrections** (S5 v1.13; v0.1.3 part (1), @engine-architect). A verdict is final for the agreed
/// cut it was told at. A later final cut that includes a late entry stamped below it supersedes it, on every honest
/// replica alike: the replica re-runs the frames from the late entry up off the live loop and swaps the result in, and
/// the next view carries the re-run's records, those below an earlier view's `final_frame` marked
/// [`StepRecord::corrected`]; a corrected record may restate the same verdict. The newest record still wins. A reader
/// that told a verdict sees its correction as a later record of the same entry; pe-render tells none (no notice for a
/// record below the last `final_frame` it saw, the coordinator's ruling for v0.1.3); WorldApi marks it corrected
/// (S6 v1.15's `corrected`, api.md 5.4).
///
/// A reader can rely on this only if it takes every view, in order. pe-app feeds WorldApi's `ChangeLog` at each
/// publication on the simulation thread, and pe-render's queue hands the render thread every view since its last
/// read. After a gap the queue marks (an overflow, or a new reader), the reader drops what it held per entry, so it
/// never tells a verdict whose newer record it skipped (@coordinator-opus).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRecord {
    pub entry: EntryRef,
    pub author: MemberKey,
    pub class: Class,
    /// The frame it was stepped at.
    pub frame: Frame,
    pub outcome: Outcome,
    /// A correction (S5 v1.13): its frame was below the `final_frame` of a view published before this record's, so
    /// it supersedes a verdict already final there (a late entry re-run in, above).
    pub corrected: bool,
}

/// (Outcomes floor; @coordinator-opus's ruling on @engine-architect's design, 2026-12-16; api.md 5.4) The frames
/// `[from, to)` a swap re-stepped below the replica's outcome floor `to`. A replica keeps the outcome it told for each
/// entry only within [`crate::agree::OUTCOMES_WINDOW_S`] of its present and above its final frame, so it can't compare
/// an older re-step with what it told: the verdicts there may have changed, and none of them is itemised in
/// [`FrameView::changes`]. It is set whenever a swap re-steps there, changed or not: a re-step older than the window
/// and below the final frame told, such as a divergence repair's (@fable-reviewer). From `to` up, a swap's corrections
/// are itemised as [`StepRecord::corrected`] records, as before. Two swaps before one publication give one span, from
/// the lower `from` to the higher `to`, at the later swap's T. A reader that tracks verdicts treats those it holds in
/// the span as unknown at `repaired_at` (WorldApi: one `session` item, and `unknown` with `repaired_at`, api.md 5.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnlistedCorrections {
    pub from: Frame,
    pub to: Frame,
    /// The swap's frame T, where its state replaced the live line's: at or above every verdict it changed. On the
    /// origin line at height `u64::MAX`, as the replica names a frame it holds no cut for; only its frame is meant.
    pub repaired_at: crate::agree::CutRef,
}

/// A code commit's key in [`FrameView::activations`]: the script asset and the commit, its entry and op (S5 v1.8). A
/// record published later with the same key supersedes the earlier one, whatever its frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ActivationKey {
    /// The script asset (pe-world's `AssetId`).
    pub asset: [u8; 32],
    /// The commit: its entry and op, the version it brings.
    pub version: Version,
}

/// What became of a code commit at the end of a frame (logic.md 6.2a; pe-world's `FrameEnd`; S5 v1.8,
/// @coordinator-opus). Under 6.2a a commit only makes a pending version; it activates
/// once a quorum of its voters has attested their builds, or is voided, both at a frame's end and never in an entry's
/// step, so no [`StepRecord`] names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activation {
    pub key: ActivationKey,
    /// The frame at whose end it happened: an activated version runs from `frame + 1`. A local script's version
    /// (logic.md 7.5) is current from its commit's own frame, and this is that frame.
    pub frame: Frame,
    pub outcome: ActivationOutcome,
}

/// An [`Activation`]'s outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivationOutcome {
    /// The new version runs from the next frame. `rekeyed` names the objects whose rows the re-key moved to the new
    /// version's ids, in id order; it is empty when no re-key was needed (a script's first version, or a same-source
    /// commit, logic.md 6.1).
    Activated { rekeyed: Vec<ObjectId> },
    /// The commit was voided, and the old version stays bound.
    Voided {
        why: VoidedWhy,
        /// For [`VoidedWhy::RekeyBlockedAtActivation`], the objects that blocked the re-key, in id order: the first 16
        /// and how many more (pe-world's `Blocked`). Empty and 0 for every other reason.
        objects: Vec<ObjectId>,
        more: u32,
        /// Every counted `BuildFailed` at the void, in voter key order, each with why: who could not build it, for
        /// the author's notice (Q1 (c) of the user's build-asymmetry ruling). The failures explain the
        /// void when `why` is `QuorumUnreachable` (with any voters who left) or `Unattested` (the rest had not
        /// attested by `D`); a `QuorumUnreachable` with no failure is one that voters' leaving caused
        /// (@api-eng). Empty when none failed.
        failed: Vec<(MemberKey, BuildFailure)>,
    },
}

/// Why a code commit was voided (logic.md 6.2a). The codes are pe-world's `VoidKind`'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum VoidedWhy {
    /// No quorum of its voters attested it by its deadline `D` (6.2a item 4).
    Unattested = 1,
    /// At its activation frame, its re-key would lose data on an object its committer may not edit (world-model.md 7.9).
    RekeyBlockedAtActivation = 2,
    /// At its activation frame, its re-key would move more rows than pe-world allows.
    RekeyTooLarge = 3,
    /// At its activation frame, its author no longer held `EDIT`.
    AuthorRevokedAtActivation = 4,
    /// The voters that attested, plus those still members that had neither attested nor failed, could no longer
    /// reach the quorum (6.2a item 4, for `BuildFailed` and for Leave).
    QuorumUnreachable = 5,
    /// Its script was removed while it waited (world-model.md 7.9a).
    Removed = 6,
}

impl VoidedWhy {
    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Option<VoidedWhy> {
        match code {
            1 => Some(VoidedWhy::Unattested),
            2 => Some(VoidedWhy::RekeyBlockedAtActivation),
            3 => Some(VoidedWhy::RekeyTooLarge),
            4 => Some(VoidedWhy::AuthorRevokedAtActivation),
            5 => Some(VoidedWhy::QuorumUnreachable),
            6 => Some(VoidedWhy::Removed),
            _ => None,
        }
    }
}

/// Why a member's build of a pending version failed (logic.md 6.2a item 2): the reason a `BuildFailed` entry carries.
/// The codes are fixed, since pe-world writes them into the entry and into the hashed pending row (@world-model), and pe-world's op uses this type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BuildFailure {
    /// The compiler refused the source.
    Compile = 1,
    /// The build service refused what the build read (logic.md 6.2b's dep-info check).
    Refused = 2,
    /// The build passed the memory cap (6.2a item 5).
    Cap = 3,
    /// The module or the manifest differs from the author's, after a clean rebuild.
    Mismatch = 4,
    /// The machine failed with no compiler diagnostic (a disk, an antivirus, a killed process), after its retries.
    Local = 5,
}

impl BuildFailure {
    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Option<BuildFailure> {
        match code {
            1 => Some(BuildFailure::Compile),
            2 => Some(BuildFailure::Refused),
            3 => Some(BuildFailure::Cap),
            4 => Some(BuildFailure::Mismatch),
            5 => Some(BuildFailure::Local),
            _ => None,
        }
    }

    /// A short name for history lines and notices (@api-eng).
    pub fn name(self) -> &'static str {
        match self {
            BuildFailure::Compile => "compile error",
            BuildFailure::Refused => "refused input",
            BuildFailure::Cap => "memory cap",
            BuildFailure::Mismatch => "module mismatch",
            BuildFailure::Local => "local fault",
        }
    }
}

/// This replica's standing with the quorum, so a reader never infers it from two frame numbers (S5 v1.5;
/// @coordinator-opus, on @fable-reviewer's advice).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Health {
    /// My root matched at my newest final cut, so `final_frame` moves with the final cuts.
    #[default]
    Agreed,
    /// My root differed from the quorum's at the final cut at frame `since`, or could not be computed there (rung 2
    /// is due), and no later final cut has agreed: a repair is under way, and `final_frame` waits at my last agreed
    /// cut. pe-render shows "resyncing" once this lasts about 1-2 s; agents see it in WorldApi's session.
    Repairing { since: Frame },
}

/// A player's head in the view (S5 v1.12; the friend test's locomotion): where its body's rig puts the head pose the
/// player's newest Move carried.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeadView {
    pub member: MemberKey,
    /// The player's body object: its Move entries' target, and the root its drawn parts' `body_of` belongs to.
    pub body: ObjectId,
    /// The head's world pose at the view's frame: the player's rig (its body's feet, heading and head offset over the
    /// floor) composed with the head's rig-frame pose.
    pub pos: Pos,
    pub rotation: [f32; 4],
    /// The local member's head: drawn by no one, as the camera is there.
    pub own: bool,
    /// (S5 v1.17) The player is away: in this domain, but present in another (world-model.md 8.2, `Away`). Their body
    /// stands idle, with its eyes shut.
    pub away: bool,
}

/// The frame view.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameView {
    /// The state this view shows: the domain at frame `frame`, after every frame below it.
    pub frame: Frame,
    pub domain: DomainId,
    /// The host time of this frame on the shared time base.
    pub sim_time: HostTime,
    /// The settled frame: every entry stamped below it is held from every present member, so this machine's view below
    /// it changes only by a repair. Agreement with the others shows in the pair states, not here. Never moves back,
    /// except across a re-base. Named `final_frame` from before F6, when it was the last final cut's frame.
    ///
    /// (M2 F6 E, @engine-architect) It is the frame this machine's change records settle below: the source's settled
    /// frame h, or the first frame of this machine's own previewed code below it while the preview stands. `None` while
    /// the source has given no settled frame. When h jumps further than the replica settles in one advance, it climbs
    /// toward that frame as the settling catches up, waiting at the first recorded frame not yet settled, so no record
    /// below it is untold; it never moves back, and a consumer never confirms past what it was told.
    pub final_frame: Option<Frame>,
    /// Whether my root agrees with the quorum's, or a repair is under way (S5 v1.5).
    pub health: Health,
    /// The local player's rig at `frame`. In a world whose preset gives members a body (S5 v1.12), it follows the
    /// local member's body: `pos` is the body's feet less the head's offset over the floor turned by the heading,
    /// `rotation` the heading's turn about +Y, so the tracked head stands over the feet. Before the body exists, and in
    /// a world without bodies, it is the identity at the origin. The rig is the simulated one, at the view's frame:
    /// pe-render resolves it to each drawn frame's time between views (render.md 7), as it does the objects.
    pub local_rig: RigTransform,
    /// Sorted by id. Every object with something to draw, and (S5 v1.16) every other placed object but a player's
    /// body root as a marker-only entry: no shape, light or hand, radius 0, for pe-render's debug markers and the
    /// inspector (render.md 6). Whatever draws, collides or hovers reads `shape`, so those entries change none of it.
    /// Held so that views share what didn't change: a reader compares two of them ([`ViewObjects::diff`]) or asks for
    /// a kind ([`ViewObjects::having`]) rather than go over them all (S5 v1.19).
    pub objects: ViewObjects,
    pub effects: Vec<Effect>,
    /// Keys of effects a replay removed: a sustained effect stops, faded.
    pub retracted: Vec<EffectKey>,
    pub counters: ViewCounters,
    /// The entries stepped since the last publication, with their outcomes; complete at `final_frame` (see
    /// [`StepRecord`]).
    pub changes: Vec<StepRecord>,
    /// (Outcomes floor; @coordinator-opus's ruling on @engine-architect's design, 2026-12-16; api.md 5.4) A swap since
    /// the last publication re-stepped frames below the replica's outcome floor ([`UnlistedCorrections`]), or `None`.
    pub unlisted_corrections: Option<UnlistedCorrections>,
    /// The code commits activated or voided at the ends of the frames this view's steps covered, in step order, then
    /// asset order (S5 v1.8; logic.md 6.2a). Like `changes`, a record a reader takes in every view, in order: a
    /// re-simulated frame end publishes its records again, and a record with the same [`ActivationKey`] supersedes
    /// the earlier one, whatever its frame. So the author's prediction of its own commit (6.2a's option (i)), recorded
    /// at the commit's frame, is replaced by the agreed record or the void. Provisional above `final_frame`, as
    /// `changes` are.
    pub activations: Vec<Activation>,
    /// Keys of activation records an earlier view published that this view's steps no longer produce, and that no
    /// record in this view supersedes: a re-simulation without them, as when a late entry removes the attestation
    /// that completed a quorum, or the commit itself. A rung-2 import retracts the records views carried below its
    /// cut, even when the imported history has them: the importer never steps those frames again, and the outcome
    /// then shows only in the world's modules row (@vdw-physics, accepted for M1). The reader drops what it held for
    /// each key; a later record with the same key may follow (S5 v1.8; @vdw-physics, as
    /// [`FrameView::retracted`] does for effects).
    pub activations_retracted: Vec<ActivationKey>,
    /// The collision hits of the frames stepped since the last publication, re-simulations included, in frame order
    /// and each frame's in the physics' order (S5 v1.11; @coordinator-opus's ruling on the friend test's impact
    /// sounds). Each frame's come from its latest step: a frame stepped twice before a view carries only the later
    /// step's, since no view showed the first and the world no longer has it. A frame re-stepped after a view showed
    /// it carries its hits again, `resimulated`, in a later view. The reader matches those with the ones it had (the
    /// same pair at about the same time) and plays only what is new. It also drops a new hit whose `sim_time` is more
    /// than a short horizon (about 100-200 ms) behind this view's, so a correction never sounds late: a deep
    /// re-simulation, such as an outage's, carries hits from seconds back (@design-reviewer's L1). A rung-2 import
    /// drops the unpublished hits of the frames below its cut, which the importer never steps again. Equal frames
    /// give equal hits on every replica.
    pub hits: Vec<Hit>,
    /// The lowest frame stepped since the last publication (S5 v1.11), or `None` if none was. Every frame from it up
    /// to `frame` was stepped since then, and `hits` lists exactly the hits of their latest steps, so a frame in
    /// that range that `hits` doesn't name had none. After a rollback it is below the last view's frame. A reader
    /// that keeps hits by frame matches `hits` against its record for this range, plays only those it lacks, then
    /// replaces the record for the range with `hits`, so a hit the re-step no longer has is gone from it too.
    pub hits_from: Option<Frame>,
    /// Every player body's head at `frame` (S5 v1.12; the friend test's locomotion), one per body in member order;
    /// empty in a world without bodies. pe-render draws the heads not marked `own`.
    pub heads: Vec<HeadView>,
    /// (Regions) For whoever draws and sounds, where the view has only what is near its player; `None` where it has everything.
    pub places: Option<ViewPlaces>,
}

/// What a view says of the places around the local player ([`FrameView::places`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ViewPlaces {
    /// Where the player stands.
    pub me: Pos,
    /// Whether the domain has a range: what isn't in the view may be here and far away for good. Else the rest is only on its way.
    pub ranged: bool,
    /// How many cells next to the player's are in range on every side: the world's setting.
    pub around: u32,
    /// The cell of the thing that each light and sound of the view is a part of: they go out towards the farthest cells that are
    /// here. Shared with the last view unless one of them changed. Empty where nothing is to be dimmed.
    pub cells: Arc<BTreeMap<ObjectId, CellKey>>,
    /// How far from the player each of them is out, m: as far away as its thing gets too small to be drawn, or somewhat nearer. Shared like the cells.
    pub ends: Arc<BTreeMap<ObjectId, f32>>,
    /// The objects that the views of the last moment put in or left out because their place came or went, and not because
    /// somebody made or removed them. One that `objects` has came, one that it lacks has left.
    pub with_place: Arc<BTreeSet<ObjectId>>,
}

impl FrameView {
    /// An object by id.
    pub fn object(&self, id: ObjectId) -> Option<&ViewObject> {
        self.objects.get(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_codes_round_trip() {
        for c in 1..=5u8 {
            assert_eq!(BuildFailure::from_code(c).map(BuildFailure::code), Some(c));
        }
        for c in 1..=6u8 {
            assert_eq!(VoidedWhy::from_code(c).map(VoidedWhy::code), Some(c));
        }
        assert_eq!((BuildFailure::from_code(0), BuildFailure::from_code(6)), (None, None));
        assert_eq!((VoidedWhy::from_code(0), VoidedWhy::from_code(7)), (None, None));
        assert_eq!(BuildFailure::Mismatch.name(), "module mismatch");
    }

    #[test]
    fn flags_compose() {
        let f = ViewFlags::default().with(ViewFlags::OWN_HAND).with(ViewFlags::CORRECTED);
        assert!(f.contains(ViewFlags::OWN_HAND));
        assert!(f.contains(ViewFlags::CORRECTED));
        assert!(!f.contains(ViewFlags::HELD_LOCAL));
        assert!(!f.contains(ViewFlags::RELEASED_LOCAL));
        assert!(!f.contains(ViewFlags::HELD_AWAY));
        let all = [
            ViewFlags::OWN_HAND,
            ViewFlags::HELD_LOCAL,
            ViewFlags::CORRECTED,
            ViewFlags::RELEASED_LOCAL,
            ViewFlags::HELD_AWAY,
            ViewFlags::OWN_BODY,
            ViewFlags::HELD_BLOCKED,
        ];
        assert_eq!(all.iter().fold(0, |bits, f| bits | f.0), 0b111_1111, "each flag its own bit");
    }
}
