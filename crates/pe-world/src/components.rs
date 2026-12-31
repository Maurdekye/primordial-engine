//! The engine's components for M1 (world-model.md 3.2), beside pe-sim's `Node` and `Transform`.
//!
//! Each is a fixed-size row of plain data, little-endian, with a runtime description that covers it exactly. The
//! descriptions are also the schema WorldApi publishes, so field names are part of the interface: fields whose name
//! starts with `_` are padding, always zero, and readers skip them.

use bytemuck::{Pod, Zeroable};
use core::mem::offset_of;
use pe_core::{MemberKey, ObjectId};
use pe_sim::{Component, ComponentId, FieldDesc, FieldKind, LinkType, Registry};

/// A reference to a content-addressed blob (3.4): its BLAKE3 hash and its length. All zero is "none". The same
/// layout serves `BlobRef` (display) and `SimBlobRef` (simulation) fields; the field's kind says which.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct BlobRef {
    pub hash: [u8; 32],
    pub len: u64,
}

impl BlobRef {
    pub const NONE: BlobRef = BlobRef { hash: [0; 32], len: 0 };

    /// The reference to `bytes`: `BLAKE3(bytes)` (plain, a content address, 6.1) and the length.
    pub fn of(bytes: &[u8]) -> BlobRef {
        BlobRef { hash: pe_core::Hash::plain(bytes).0, len: bytes.len() as u64 }
    }

    pub fn is_none(&self) -> bool {
        *self == BlobRef::NONE
    }
}

/// Reserved component ids of pe-world's engine components (below [`ComponentId::FIRST_USER`]).
pub mod ids {
    use pe_sim::ComponentId;

    pub const NAME: ComponentId = ComponentId(3);
    pub const BODY_STATE: ComponentId = ComponentId(6);
    pub const LIGHT: ComponentId = ComponentId(8);
    pub const HAND: ComponentId = ComponentId(9);
    pub const SIM_SIZE: ComponentId = ComponentId(10);
    pub const PROTECTION: ComponentId = ComponentId(11);
    /// Registered only in worlds whose preset gives members a body ([`register_player`]).
    pub const PLAYER: ComponentId = ComponentId(12);
    /// Registered only in worlds whose preset sets the world's limits as a row ([`register_limits`]).
    pub const LIMITS: ComponentId = ComponentId(13);
    /// The rows a domain's settings root holds (`World settings`: [`LIMITS`], [`ACCESS`]). A domain has one root
    /// with them; it isn't content (`World::content_roots`), and no insert brings one.
    pub const SETTINGS: [ComponentId; 2] = [LIMITS, ACCESS];
    /// Every row that says something of the whole domain. An object at the top that has one lies in no cell, so everybody has
    /// it, whatever part of the domain they have (3.5).
    pub const OF_THE_DOMAIN: [ComponentId; 5] = [LIMITS, ACCESS, INVITED, SCRIPTS_HELD, SIM_RANGE];
    /// The rows that such an object can't have: what they belong to moves about, or is in play, and that has a cell.
    pub const NOT_OF_THE_DOMAIN: [ComponentId; 4] = [RIGID_BODY, FOLDER, PLAYER, HAND];
    /// Registered only in worlds whose preset holds folders ([`register_folder`]; the home domain).
    pub const FOLDER: ComponentId = ComponentId(14);
    /// Registered only in worlds whose preset holds the starter set ([`register_folder`] registers it too).
    pub const STARTER: ComponentId = ComponentId(15);
    /// Registered only in worlds whose preset sets who may join as a row ([`register_access`]).
    pub const ACCESS: ComponentId = ComponentId(16);
    /// A sound source (3.2): registered in every world, like [`LIGHT`], so a sounding object can be carried anywhere.
    pub const SOUND: ComponentId = ComponentId(17);
    /// Registered when a world first has an invited list ([`Invited`](super::Invited)): a Private domain's.
    pub const INVITED: ComponentId = ComponentId(18);
    /// A file in the world, to look at and take a copy of (3.2): registered in every world, like [`SOUND`].
    pub const FILE: ComponentId = ComponentId(32);
    /// Where a sound or a video is in its playing (3.2): registered in every world, like [`SOUND`].
    pub const PLAYBACK: ComponentId = ComponentId(20);
    /// Registered when a world first holds a player's name ([`PlayerName`](super::PlayerName)).
    pub const PLAYER_NAME: ComponentId = ComponentId(23);
    /// The sound files an object plays in turn (3.2): registered in every world, like [`SOUND`].
    pub const PLAYLIST: ComponentId = ComponentId(24);
    /// How an object is drawn.
    pub const RENDERER: ComponentId = ComponentId(26);
    /// What of an object is solid.
    pub const COLLIDER: ComponentId = ComponentId(27);
    /// How an object moves ([`RigidBody`](super::RigidBody)).
    pub const RIGID_BODY: ComponentId = ComponentId(28);
    pub const MATERIAL: ComponentId = ComponentId(29);
    /// The built-in shader's inputs.
    pub const STANDARD: ComponentId = ComponentId(30);
    /// Whether an object and its components are switched on ([`Active`](super::Active)).
    pub const ACTIVE: ComponentId = ComponentId(33);
    /// Registered only in a home opened without its scripts ([`ScriptsHeld`](super::ScriptsHeld)).
    pub const SCRIPTS_HELD: ComponentId = ComponentId(34);
    /// Registered when a guest first makes something ([`Made`](super::Made)).
    pub const MADE: ComponentId = ComponentId(35);
    /// Whatever is below it is one thing ([`OneThing`](super::OneThing)).
    pub const ONE_THING: ComponentId = ComponentId(36);
    /// Registered when a domain first says how far things are there ([`SimRange`](super::SimRange)).
    pub const SIM_RANGE: ComponentId = ComponentId(37);
    /// What hangs below it is as many things ([`Separate`](super::Separate)). The ids before it are given to other branches.
    pub const SEPARATE: ComponentId = ComponentId(52);
    /// Ids that named a component once and name none now, and that no save holds ([`super::old`] has those a save may).
    /// The list only grows: such an id is never given to anything else (3.2; `tests/saved_layouts.rs` checks it).
    pub const RETIRED: [ComponentId; 0] = [];
    /// The highest engine component id: move it when adding one.
    pub const LAST: ComponentId = SEPARATE;
    /// Ids below [`LAST`] given to components that haven't landed yet; each leaves the list as it lands.
    pub const RESERVED: &[ComponentId] = &[
        ComponentId(22),
        ComponentId(25),
        ComponentId(31),
        ComponentId(38),
        ComponentId(39),
        ComponentId(40),
        ComponentId(41),
        ComponentId(42),
        ComponentId(43),
        ComponentId(44),
        ComponentId(45),
        ComponentId(46),
        ComponentId(47),
        ComponentId(48),
        ComponentId(49),
        ComponentId(50),
        ComponentId(51),
    ];
}

/// `"name": field, Kind, count;` or, with a unit (world-model.md 3.6), `"name": field, Kind, count, "unit";`.
macro_rules! fields {
    ($t:ty; $($name:literal: $field:ident, $kind:ident, $count:expr $(, $unit:literal)?;)*) => {
        vec![$(FieldDesc::new($name, FieldKind::$kind, offset_of!($t, $field), $count)$(.with_unit($unit))?),*]
    };
}

/// Says what each named link takes (3.6a).
fn takes(mut fields: Vec<FieldDesc>, links: &[(&str, LinkType)]) -> Vec<FieldDesc> {
    for &(name, link) in links {
        fields.iter_mut().find(|f| f.name == name).expect("a field of that name").link = Some(link);
    }
    fields
}

/// Marks the named fields as colours in linear sRGB (3.6; @coordinator-opus).
fn colours(mut fields: Vec<FieldDesc>, names: &[&str]) -> Vec<FieldDesc> {
    for f in fields.iter_mut().filter(|f| names.contains(&f.name.as_str())) {
        f.color = Some(pe_sim::ColorSpace::LinearSrgb);
    }
    fields
}

mod object;
pub mod old;
pub use object::*;

/// An object's name: UTF-8 bytes in a display blob.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Name {
    pub text: BlobRef,
}

impl Component for Name {
    const ID: ComponentId = ids::NAME;
    const NAME: &'static str = "Name";
    fn fields() -> Vec<FieldDesc> {
        fields![Name; "text": text, BlobRef, 1;]
    }
}

/// The kinds of [`Shape`].
pub mod shape_kind {
    /// `size` is the half extents. A plane is a large thin box.
    pub const BOX: u32 = 1;
    /// `size[0]` is the radius.
    pub const SPHERE: u32 = 2;
    /// `size[0]` is the radius, `size[1]` the half length of the segment along the local y axis.
    pub const CAPSULE: u32 = 3;
    /// `mesh` is the triangle mesh, for static bodies only (3.2); `size` is the half extents of its bounding box about
    /// the shape's origin (8.1).
    pub const MESH: u32 = 4;
    /// `mesh` is a convex hull; `size` is the half extents of its bounding box about the shape's origin (8.1).
    pub const HULL: u32 = 5;
}

/// The kinds of [`Body`].
pub mod body_kind {
    pub const STATIC: u32 = 0;
    pub const KINEMATIC: u32 = 1;
    pub const DYNAMIC: u32 = 2;
}

/// Derived and hash-only (3.2): the simulated state of a bound body, written by pe-replica at cut frames, its digest only
/// where a root is taken. A script reads it as of the last cut, but never its digest; no other reader treats it as physics
/// truth.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct BodyState {
    pub linear: [f32; 3],
    pub angular: [f32; 3],
    pub sleep_time: f32,
    pub awake: u8,
    pub _pad: [u8; 3],
    /// The body's physics digest (6.3).
    pub digest: [u8; 32],
}

impl BodyState {
    /// Whether every number in it is one: the store takes no other row, and the body has none then.
    pub fn is_finite(&self) -> bool {
        self.linear.iter().chain(&self.angular).chain([&self.sleep_time]).all(|x| x.is_finite())
    }
}

impl Component for BodyState {
    const ID: ComponentId = ids::BODY_STATE;
    const NAME: &'static str = "BodyState";
    fn fields() -> Vec<FieldDesc> {
        fields![BodyState;
            "linear": linear, F32, 3, "m/s";
            "angular": angular, F32, 3, "rad/s";
            "sleep_time": sleep_time, F32, 1, "s";
            "awake": awake, Bool, 1;
            "_pad": _pad, U8, 3;
            "digest": digest, Hash, 1;
        ]
    }
}

/// The kinds of [`Light`].
pub mod light_kind {
    pub const POINT: u32 = 0;
    pub const SPOT: u32 = 1;
    pub const DIRECTIONAL: u32 = 2;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Light {
    pub kind: u32,
    pub intensity: f32,
    pub range: f32,
    pub color: [f32; 3],
    /// A spot light's cone (radians from its axis, the object's local -z, as in glTF): full intensity inside
    /// `inner_angle`, none beyond `outer_angle`, with 0 <= inner <= outer <= pi/2. Both are 0 for other kinds, so an
    /// unused angle never makes two equal lights hash differently. An edit outside these is refused
    /// ([`Light::invalid_angle`]).
    pub inner_angle: f32,
    pub outer_angle: f32,
}

impl Light {
    /// The field index (4 `inner_angle`, 5 `outer_angle`) of the first angle an edit may not write: for a spot light,
    /// outside 0 <= inner <= outer <= pi/2 (or not finite); for any other kind, not 0.
    pub fn invalid_angle(&self) -> Option<u32> {
        let (i, o) = (self.inner_angle, self.outer_angle);
        if self.kind == light_kind::SPOT {
            if !(0.0..=std::f32::consts::FRAC_PI_2).contains(&i) {
                return Some(4);
            }
            if !(i..=std::f32::consts::FRAC_PI_2).contains(&o) {
                return Some(5);
            }
            None
        } else if i.to_bits() != 0 {
            Some(4)
        } else if o.to_bits() != 0 {
            Some(5)
        } else {
            None
        }
    }
}

impl Component for Light {
    const ID: ComponentId = ids::LIGHT;
    const NAME: &'static str = "Light";
    fn fields() -> Vec<FieldDesc> {
        let f = fields![Light;
            "kind": kind, U32, 1;
            "intensity": intensity, F32, 1;
            "range": range, F32, 1, "m";
            "color": color, F32, 3;
            "inner_angle": inner_angle, F32, 1, "rad";
            "outer_angle": outer_angle, F32, 1, "rad";
        ];
        colours(f, &["color"])
    }
}

/// What a [`Sound`] plays.
pub mod sound_kind {
    /// One of the engine's built-in generators, named by [`Sound::generator`](super::Sound::generator).
    pub const GENERATOR: u32 = 0;
    /// The sound file in [`Sound::asset`](super::Sound::asset) (its manifest, blobs.md 2a), or without one the files of
    /// the object's [`Playlist`](super::Playlist), at the position its [`Playback`](super::Playback) gives; silent
    /// without a playback.
    pub const CLIP: u32 = 1;
    /// Reserved for a script's generator, its payload not yet designed: refused until it exists.
    pub const SCRIPT: u32 = 2;
}

/// The engine's built-in sound generators ([`sound_kind::GENERATOR`](super::sound_kind::GENERATOR)).
pub mod sound_gen {
    /// No generator: the only value a kind other than a generator may hold.
    pub const NONE: u32 = 0;
    /// The procedural dawn ambience (breeze, distant birds, faint crickets), synthesized in realtime. `params[0..3]`
    /// are its breeze, bird and cricket layers' linear gains, each 0 to [`DAWN_V8_PARAM_MAX`] (1 is the reference mix).
    pub const DAWN_V8: u32 = 1;
    /// The largest layer gain [`DAWN_V8`] takes.
    pub const DAWN_V8_PARAM_MAX: f32 = 4.0;
}

/// [`Sound::flags`](super::Sound::flags)' bits; every other bit is 0.
pub mod sound_flags {
    /// Sounding. Clear, the source is muted for everyone (the world's mute; a player's own volume is a local setting).
    pub const ENABLED: u32 = 1;
    /// A point source heard from the object's position. Clear, an ambient bed heard near the object (3.2).
    pub const SPATIAL: u32 = 2;
    /// Every defined bit.
    pub const ALL: u32 = ENABLED | SPATIAL;
}

/// A sound source on an object (3.2): what it plays and how it is heard. World state like [`Light`]: written by edits
/// and scripts, hashed and saved, never read by the step. Each machine renders it locally, from its own playback
/// clock, so nothing about it is agreed beyond the row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Sound {
    /// [`sound_kind`].
    pub kind: u32,
    /// [`sound_gen`]: which built-in generator, for [`sound_kind::GENERATOR`]; [`sound_gen::NONE`] otherwise.
    pub generator: u32,
    /// [`sound_flags`].
    pub flags: u32,
    /// Chooses the generator's variation, never its phase: 0 is the generator's reference output.
    pub seed: u32,
    /// Linear, 0 to [`MAX_GAIN`](Sound::MAX_GAIN); 1 is the generator's calibrated level.
    pub gain: f32,
    /// Metres, above 0: an ambient bed is at full level within it of the object and fades to silence by 1.5 times it;
    /// a spatial source's reference distance.
    pub radius: f32,
    /// The generator's own parameters; every slot it doesn't use is exactly 0, so two equal sounds hash equal.
    pub params: [f32; 8],
    /// A sound file's manifest, for a [`sound_kind::CLIP`] that isn't a playlist; [`BlobRef::NONE`] otherwise.
    pub asset: BlobRef,
}

impl Sound {
    /// The loudest a row may ask for: +12 dB over the generator's calibrated level. Every machine plays what the row
    /// says, so the shared rule caps it; a player's own volume is local.
    pub const MAX_GAIN: f32 = 4.0;

    /// How many of `params` a generator uses and the largest each may be, if `generator` is one; the rest are exactly 0.
    fn params_used(generator: u32) -> Option<(usize, f32)> {
        match generator {
            sound_gen::DAWN_V8 => Some((3, sound_gen::DAWN_V8_PARAM_MAX)),
            _ => None,
        }
    }

    /// The field index of the first field an edit may not write, if any (3.2): 0 a kind that is neither
    /// [`sound_kind::GENERATOR`] nor [`sound_kind::CLIP`], 1 an unknown generator, or any for a clip, 2 an undefined
    /// flag, 3 a clip's seed not 0, 4 a gain not finite, below +0 or above [`Sound::MAX_GAIN`], 5 a radius not finite
    /// or not above 0, 6 a parameter not finite, out of its generator's range, or unused and not exactly +0 (a clip
    /// uses none), 7 an asset where the kind takes none. -0 is refused wherever 0 is allowed, so two equal sounds hash
    /// equal.
    pub fn invalid_field(&self) -> Option<u32> {
        let clip = match self.kind {
            sound_kind::GENERATOR => false,
            sound_kind::CLIP => true,
            _ => return Some(0),
        };
        let (used, max) = match (clip, Self::params_used(self.generator)) {
            (true, _) if self.generator == sound_gen::NONE => (0, 0.0),
            (false, Some(p)) => p,
            _ => return Some(1),
        };
        if self.flags & !sound_flags::ALL != 0 {
            return Some(2);
        }
        if clip && self.seed != 0 {
            return Some(3);
        }
        if !(self.gain.is_sign_positive() && self.gain <= Self::MAX_GAIN) {
            return Some(4);
        }
        if !(self.radius.is_finite() && self.radius > 0.0) {
            return Some(5);
        }
        let (on, off) = self.params.split_at(used);
        let in_range = |p: &f32| p.is_sign_positive() && *p <= max;
        if !on.iter().all(in_range) || off.iter().any(|p| p.to_bits() != 0) {
            return Some(6);
        }
        if !clip && !self.asset.is_none() {
            return Some(7);
        }
        None
    }
}

impl Component for Sound {
    const ID: ComponentId = ids::SOUND;
    const NAME: &'static str = "Sound";
    fn fields() -> Vec<FieldDesc> {
        let f = fields![Sound;
            "kind": kind, U32, 1;
            "generator": generator, U32, 1;
            "flags": flags, U32, 1;
            "seed": seed, U32, 1;
            "gain": gain, F32, 1;
            "radius": radius, F32, 1, "m";
            "params": params, F32, 8;
            "asset": asset, BlobRef, 1;
        ];
        takes(f, &[("asset", LinkType::Sound)])
    }
}

/// What a [`File`] holds, for its icon; a hint, since what a reader does with the bytes depends on the bytes.
pub mod file_kind {
    /// Anything the engine doesn't show or play.
    pub const OTHER: u32 = 0;
    pub const PICTURE: u32 = 1;
    pub const SOUND: u32 = 2;
    pub const VIDEO: u32 = 3;
}

/// A file in the world (3.2): an object that carries one, to look at and take a copy of. Its name is the object's
/// [`Name`]. World state like [`Light`], never read by the step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct File {
    /// The file's manifest (blobs.md 2a), which names its chunks.
    pub content: BlobRef,
    /// The file's length in bytes, for its icon until the manifest is here; the manifest's own length is what counts.
    pub len: u64,
    /// [`file_kind`].
    pub kind: u32,
    /// Whether its card is drawn on the box it is on. Off where something else shows it, as a picture does.
    pub card: u8,
    pub _pad: [u8; 3],
}

impl File {
    /// The field index of the first field an edit may not write, if any: 0 no content, 2 an unknown kind.
    pub fn invalid_field(&self) -> Option<u32> {
        if self.content.is_none() {
            return Some(0);
        }
        (self.kind > file_kind::VIDEO).then_some(2)
    }
}

impl Component for File {
    const ID: ComponentId = ids::FILE;
    const NAME: &'static str = "File";
    fn fields() -> Vec<FieldDesc> {
        let f = fields![File;
            "content": content, BlobRef, 1;
            "len": len, U64, 1;
            "kind": kind, U32, 1;
            "card": card, Bool, 1;
            "_pad": _pad, U8, 3;
        ];
        takes(f, &[("content", LinkType::File)])
    }
}

/// Where a sound or a video is in its playing (3.2): agreed world state, with no host and no shared clock. The
/// position at a frame is a function of this row and the frame ([`Playback::at`]), so every machine that holds the row
/// has the same position at the same frame, and each hears or shows it at its own present.
///
/// Every write settles the row (apply.rs): the position reached at the entry's frame becomes `position`, `anchor`
/// becomes that frame, and then the written field applies. So an edit never carries a clock value, and pause, resume
/// and skip are writes of `playing` and `position`. Times are whole microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Playback {
    /// Where it was at `anchor`.
    pub position: u64,
    /// The frame `position` holds at: written by the world alone, at every write of the row.
    pub anchor: u64,
    /// How long the medium is.
    pub duration: u64,
    /// 0: it plays once and ends at `duration`. Otherwise it starts again every `period`, which is at least
    /// `duration`: the rest is a pause, silent.
    pub period: u64,
    /// 1 playing, 0 paused.
    pub playing: u32,
    pub _pad: u32,
}

impl Playback {
    /// The longest `duration`, `period` or `position`: 30 days.
    pub const MAX_TIME: u64 = 30 * 24 * 3600 * 1_000_000;
    /// The index of `position` in the fields.
    pub const POSITION: u16 = 0;
    /// The index of `anchor` in the fields.
    pub const ANCHOR: u16 = 1;

    /// The position at `frame` in a world of `hz` frames a second: below `period` when it repeats, else at most
    /// `duration`. The elapsed time is multiplied before it is divided, so it never drifts. A frame before `anchor`
    /// (a reader of an older state) gives the anchor's.
    pub fn at(&self, frame: u64, hz: u32) -> u64 {
        let ran = match self.playing {
            0 => 0,
            _ => u128::from(frame.saturating_sub(self.anchor)) * 1_000_000 / u128::from(hz.max(1)),
        };
        let p = u128::from(self.position) + ran;
        let p = if self.period > 0 { p % u128::from(self.period) } else { p.min(u128::from(self.duration)) };
        // Below `period`, or at most `duration`: both fit.
        p as u64
    }

    /// This row as it plays on an object with `list`: over the list's cycle, whatever its own duration and period.
    pub fn over(&self, list: Option<&Playlist>) -> Playback {
        match list.map(Playlist::cycle) {
            Some(cycle) => Playback { duration: cycle, period: cycle, ..*self },
            None => *self,
        }
    }

    /// The same playing, anchored at `frame`.
    pub fn settled(&self, frame: u64, hz: u32) -> Playback {
        Playback { position: self.at(frame, hz), anchor: frame, ..*self }
    }

    /// The field index of the first field an edit may not write, if any: 0 a position past [`Playback::MAX_TIME`],
    /// 2 a duration past it, 3 a period past it, or neither 0 nor at least `duration`, 4 `playing` neither 0 nor 1,
    /// 5 padding not 0. `anchor` is the world's own, never refused here.
    pub fn invalid_field(&self) -> Option<u32> {
        if self.position > Self::MAX_TIME {
            return Some(0);
        }
        if self.duration > Self::MAX_TIME {
            return Some(2);
        }
        if self.period > Self::MAX_TIME || (self.period != 0 && self.period < self.duration) {
            return Some(3);
        }
        if self.playing > 1 {
            return Some(4);
        }
        (self._pad != 0).then_some(5)
    }
}

impl Component for Playback {
    const ID: ComponentId = ids::PLAYBACK;
    const NAME: &'static str = "Playback";
    fn fields() -> Vec<FieldDesc> {
        fields![Playback;
            "position": position, U64, 1;
            "anchor": anchor, U64, 1;
            "duration": duration, U64, 1;
            "period": period, U64, 1;
            "playing": playing, U32, 1;
            "_pad": _pad, U32, 1;
        ]
    }
}

/// [`Playlist::flags`](super::Playlist::flags)' bits; every other bit is 0.
pub mod playlist_flags {
    /// Its world's genesis starts it at a clip chosen from the world's line, so each opening of a saved domain begins
    /// with another one, the same for everyone in it. Read by genesis alone, never by what is playing.
    pub const RANDOM_START: u32 = 1;
    /// Every defined bit.
    pub const ALL: u32 = RANDOM_START;
}

/// Sound files played in turn (3.2), for a [`Sound`] of kind [`sound_kind::CLIP`], instead of its own file. The object's
/// [`Playback`] runs over the whole cycle: each clip, then the gap, then the first again. Its `duration` and `period`
/// don't count then, so an edit of the list is one edit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Playlist {
    /// The files' manifests, in order; the unused slots after the last are [`BlobRef::NONE`].
    pub clips: [BlobRef; Playlist::MAX_CLIPS],
    /// Each clip's length in microseconds; 0 in an unused slot.
    pub lengths: [u64; Playlist::MAX_CLIPS],
    /// The silence after each clip, in microseconds.
    pub gap: u64,
    /// [`playlist_flags`].
    pub flags: u32,
    pub _pad: u32,
}

impl Playlist {
    pub const MAX_CLIPS: usize = 8;

    /// How many clips it has.
    pub fn len(&self) -> usize {
        self.clips.iter().take_while(|c| !c.is_none()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Where clip `k` starts in the cycle; past the last, the cycle's length.
    pub fn start_of(&self, k: usize) -> u64 {
        self.lengths.iter().take(k.min(self.len())).map(|l| l.saturating_add(self.gap)).fold(0, u64::saturating_add)
    }

    /// How long one round takes, the last gap included.
    pub fn cycle(&self) -> u64 {
        self.start_of(Self::MAX_CLIPS)
    }

    /// The clip playing at `position` in the cycle and how far into it; `None` in a gap, past the end or with no clips.
    pub fn at(&self, position: u64) -> Option<(usize, u64)> {
        let k = (0..self.len()).rev().find(|&k| self.start_of(k) <= position)?;
        let into = position - self.start_of(k);
        (into < self.lengths[k]).then_some((k, into))
    }

    /// The field index of the first field an edit may not write, if any: 0 a clip after an unused slot, 1 a length not
    /// above 0 for a clip, or not 0 for an unused slot, or a cycle longer than [`Playback::MAX_TIME`], 2 a gap past it, 3
    /// an undefined flag, 4 padding not 0.
    pub fn invalid_field(&self) -> Option<u32> {
        let n = self.len();
        if self.clips[n..].iter().any(|c| !c.is_none()) {
            return Some(0);
        }
        if self.lengths[..n].contains(&0) || self.lengths[n..].iter().any(|&l| l != 0) {
            return Some(1);
        }
        if self.gap > Playback::MAX_TIME {
            return Some(2);
        }
        if self.cycle() > Playback::MAX_TIME {
            return Some(1);
        }
        if self.flags & !playlist_flags::ALL != 0 {
            return Some(3);
        }
        (self._pad != 0).then_some(4)
    }
}

impl Component for Playlist {
    const ID: ComponentId = ids::PLAYLIST;
    const NAME: &'static str = "Playlist";
    fn fields() -> Vec<FieldDesc> {
        let f = fields![Playlist;
            "clips": clips, BlobRef, Playlist::MAX_CLIPS as u32;
            "lengths": lengths, U64, Playlist::MAX_CLIPS as u32;
            "gap": gap, U64, 1;
            "flags": flags, U32, 1;
            "_pad": _pad, U32, 1;
        ];
        takes(f, &[("clips", LinkType::Sound)])
    }
}

/// A member's hand (section 8): created by world logic at admission, then moved only by its owner's inputs. The
/// hand's target pose is its object's `Transform`; this row holds the rest of the newest input and the stream state
/// pe-replica's rule needs (replica.md 3.3), and its player's strength.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Hand {
    pub owner: MemberKey,
    /// The frame the newest input is stamped at, and the stamp of the input before it.
    pub stamp: u64,
    pub prev_stamp: u64,
    /// How many frames the newest input covers, and the one before it.
    pub span: u32,
    pub prev_span: u32,
    /// 0 left, 1 right.
    pub side: u32,
    pub grip: f32,
    /// The most force, in newtons, the hand's hold applies to what it holds (8.1): its player's strength. Set by world
    /// logic at admission ([`crate::PlayerKind::strength`]); not an input. Its later home is the character controller.
    pub strength: f32,
    pub engaged: u8,
    pub has_prev: u8,
    /// How the hand takes part in physics ([`hand_mode`]), its owner's choice (8.1): set only by the owner's
    /// `HandMode` input.
    pub mode: u8,
    pub _pad: [u8; 1],
}

/// A player's strength until the character controller holds it, N (8.1): provisional, the user's soft value of
/// 2026-11-19 ("~.5-1kg probably": a default player moves about 0.5-1 kg with no lag). 110 N holds 1 kg
/// tight up to a 100 m/s^2 flick against gravity; the user is still choosing between 110 and 60 N.
pub const DEFAULT_STRENGTH: f32 = 110.0;

/// The strength of a physics-based player's hand, N ([`crate::PlayerKind::Physical`]): enough for one hand to hold the
/// player's own weight, 75 kg at 15 m/s² (the user's answer of 2026-12-21, "3c": one bigger strength for everything).
/// The first value to feel (@coordinator-opus), this one constant.
pub const PHYSICAL_STRENGTH: f32 = 1500.0;

impl Default for Hand {
    /// A hand of [`DEFAULT_STRENGTH`], every other field zero. `Zeroable::zeroed` gives a strength of 0 instead, a hand
    /// that can hold nothing up: nothing calls it for `Hand`.
    fn default() -> Hand {
        Hand { strength: DEFAULT_STRENGTH, ..Zeroable::zeroed() }
    }
}

/// A hand's mode (8.1, D18b; @coordinator-opus): a personal comfort choice, per member, on the hand.
pub mod hand_mode {
    /// "Closed hand": physical only while the hand is closed (its input's `engaged`, the grasp). The default.
    pub const CLOSED_HAND: u8 = 0;
    /// "Always within reach": always physical within reach.
    pub const WITHIN_REACH: u8 = 1;
    /// The largest valid mode.
    pub const MAX: u8 = WITHIN_REACH;
}

impl Component for Hand {
    const ID: ComponentId = ids::HAND;
    const NAME: &'static str = "Hand";
    fn fields() -> Vec<FieldDesc> {
        fields![Hand;
            "owner": owner, MemberKey, 1;
            "stamp": stamp, U64, 1;
            "prev_stamp": prev_stamp, U64, 1;
            "span": span, U32, 1;
            "prev_span": prev_span, U32, 1;
            "side": side, U32, 1;
            "grip": grip, F32, 1;
            "strength": strength, F32, 1, "N";
            "engaged": engaged, Bool, 1;
            "has_prev": has_prev, Bool, 1;
            "mode": mode, U8, 1;
            "_pad": _pad, U8, 1;
        ]
    }
}

/// The simulation size (3.5), in metres: how large the object counts as at least, when it comes to how far away it is there.
/// Finite, at least `MIN_EXTENT`, and no edit sets more than [`Self::MOST`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct SimSize {
    pub metres: f64,
}

impl SimSize {
    /// The number alone makes nothing count as larger than this, metres, so one can get away from anything small
    /// ([`crate::places`]). The same in every domain: a setting would take things to other cells, also where nobody has them.
    pub const MOST: f64 = 64.0;

    /// The first field with a value no edit writes.
    pub(crate) fn invalid_field(&self) -> Option<u32> {
        (!self.metres.is_finite() || self.metres < pe_core::coords::MIN_EXTENT).then_some(0)
    }

    /// The metres it counts as, whatever it says: what is no size, from an old file, is the usual one.
    pub fn counts_as(&self) -> f64 {
        if self.metres > 0.0 { self.metres.min(Self::MOST) } else { 1.0 }
    }
}

impl Component for SimSize {
    const ID: ComponentId = ids::SIM_SIZE;
    const NAME: &'static str = "SimSize";
    fn fields() -> Vec<FieldDesc> {
        fields![SimSize; "metres": metres, F64, 1, "m";]
    }
}

/// Protects the object and its subtree (7.8): only `owner` may edit them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Protection {
    pub owner: MemberKey,
}

impl Component for Protection {
    const ID: ComponentId = ids::PROTECTION;
    const NAME: &'static str = "Protection";
    fn fields() -> Vec<FieldDesc> {
        fields![Protection; "owner": owner, MemberKey, 1;]
    }
}

/// The world's own limits (7.1): world state, so an ordinary edit changes them and every member switches at that
/// edit's frame (the friend test 11-27, @coordinator-opus). The plane carries one on its `World
/// settings` root. Only an admin member changes it, and never to 0 or past [`SHAPES_CEILING`] (7.1).
/// The first row in id order counts ([`World::shape_limit`](crate::World::shape_limit)); without one, the build's
/// [`MAX_SHAPES`](crate::edit::MAX_SHAPES).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Limits {
    /// The most collision shapes an edit may leave in the world, at most [`SHAPES_CEILING`].
    pub max_shapes: u32,
}

/// The highest `Limits.max_shapes` counts as: Box3D's own shape index has 22 bits (box3d-fork `MAX_SHAPES`), and a
/// world takes a few shapes outside the rows (the player bodies). A larger value is read as this.
pub const SHAPES_CEILING: u32 = (1 << 22) - 4096;

impl Component for Limits {
    const ID: ComponentId = ids::LIMITS;
    const NAME: &'static str = "Limits";
    fn fields() -> Vec<FieldDesc> {
        fields![Limits; "max_shapes": max_shapes, U32, 1;]
    }
}

/// A folder (design domain-eng d1, C5; @coordinator-opus): everything under an object with this row is
/// stored, not played. Its descendants are inert as a template folder's are ([`crate::templates`]): no body, no
/// collisions, no grab. The folder itself stays a live object (a crate you can pick up and carry its contents in).
/// My Domain renders the top level and keeps the rest in folders (the user's ruling, 11-27).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Folder {
    /// Reserved: always 0, so a flag given a meaning later finds no old world holding junk in it. An edit writing
    /// anything else is refused.
    pub flags: u32,
}

impl Component for Folder {
    const ID: ComponentId = ids::FOLDER;
    const NAME: &'static str = "Folder";
    fn fields() -> Vec<FieldDesc> {
        fields![Folder; "flags": flags, U32, 1;]
    }
}

/// Everything below an object with this row is a part of it, but for what moves freely by itself: they lie in one cell and
/// are moved as one (3.5, `places`). For an import with several fixed bodies, such as a house of walls, which would be
/// as many things otherwise ([`crate::content::Content::make_one`]). Taking the row off takes it apart. It changes nothing
/// else: each body stays the body it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct OneThing {
    /// Reserved, as [`Folder::flags`]: always 0.
    pub flags: u32,
}

impl Component for OneThing {
    const ID: ComponentId = ids::ONE_THING;
    const NAME: &'static str = "OneThing";
    fn fields() -> Vec<FieldDesc> {
        fields![OneThing; "flags": flags, U32, 1;]
    }
}

/// The opposite of [`OneThing`] (the user's, 2026-12-25): what hangs right below an object with this row is no part of it, nor of anything
/// above it, and the rules start afresh for each. So a town with a sign on it isn't one thing as large as all of it, and what is
/// small in it is there from closer than the town. The nearest of the two above something decides, and of one object that has both,
/// this one. The object itself goes by what is above it. It says nothing on or below what can move, by the physics or driven, and in a
/// folder: all of that comes along ([`crate::together`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Separate {
    /// Reserved, as [`Folder::flags`]: always 0.
    pub flags: u32,
}

impl Component for Separate {
    const ID: ComponentId = ids::SEPARATE;
    const NAME: &'static str = "Separate";
    fn fields() -> Vec<FieldDesc> {
        fields![Separate; "flags": flags, U32, 1;]
    }
}

/// Which built-in an object was copied from (design domain-eng d1): a label only. Nothing in play reads it, a copy
/// keeps it, and nothing follows a built-in's later versions through it (the user's ruling, 11-28).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Starter {
    /// [`starter_key`] of the starter object's name.
    pub key: u64,
}

impl Component for Starter {
    const ID: ComponentId = ids::STARTER;
    const NAME: &'static str = "Starter";
    fn fields() -> Vec<FieldDesc> {
        fields![Starter; "key": key, U64, 1;]
    }
}

/// The key of the starter object named `name`: the first 8 bytes of `BLAKE3("pe.starter" ‖ name)`, little-endian.
pub fn starter_key(name: &str) -> u64 {
    let mut h = pe_core::commit::Hasher::new("pe.starter");
    h.write(name.as_bytes());
    u64::from_le_bytes(h.finish().0[..8].try_into().expect("8 bytes"))
}

/// Registers [`Folder`] and [`Starter`] in `store`'s registry: a preset whose world holds folders and the starter set
/// (the home) calls it at genesis, so every other world keeps the registry, and the root, it always had.
pub fn register_folder(store: &mut pe_sim::SimStore) {
    store.register_engine(Folder::desc()).expect("the engine's Folder description");
    store.register_engine(Starter::desc()).expect("the engine's Starter description");
}

impl crate::World {
    /// Registers [`Folder`] in this world, as a preset with folders does at genesis. Not an edit: for a preset, or a
    /// test.
    pub fn register_folders(&mut self) {
        register_folder(&mut self.store);
    }
}

/// Registers [`Limits`] in `store`'s registry: a preset that sets the world's limits as a row calls it at genesis.
pub fn register_limits(store: &mut pe_sim::SimStore) {
    store.register_engine(Limits::desc()).expect("the engine's Limits description");
}

impl crate::World {
    /// Gives this world its limits as a row: [`Limits`] registered, on `id` (an existing object), as world logic does
    /// at genesis. Not an edit: for a preset, or a test.
    pub fn set_limits(&mut self, id: pe_core::ObjectId, limits: Limits) -> Result<(), crate::WorldError> {
        register_limits(&mut self.store);
        self.insert(id, limits)
    }
}

/// Who may join this world's session by its address (M2; app.md, "Join by address"), as the join paths read it: derived
/// from the [`Access`] row's `joinable` and `reach` ([`Visibility::of`]). Joining by address is the only way in (the
/// user, 2026-11-29: invites removed "for now"). A joinable session admits a join by address at once from an address
/// its reach takes (C14), as an admin (the user's ruling). Since the user's 12-16 ruling ("two separate toggles,
/// "joinable" and "browsable", and then a separate network access level") Closed is "not joinable": the text forms
/// `closed`, `lan` and `internet` stay for the carried choice and the console.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Visibility {
    /// Closed: nobody can join. A world without an Access row, or whose row isn't joinable, reads as this.
    #[default]
    Closed,
    /// Joins from private and local addresses, Tailscale's included ("LAN and VPN").
    Lan,
    /// Joins from any address.
    Internet,
}

impl Visibility {
    /// The row's value.
    pub fn code(self) -> u32 {
        match self {
            Visibility::Closed => 0,
            Visibility::Lan => 1,
            Visibility::Internet => 2,
        }
    }

    /// The level a row's value names; `None` for any other.
    pub fn of_code(c: u32) -> Option<Self> {
        match c {
            0 => Some(Visibility::Closed),
            1 => Some(Visibility::Lan),
            2 => Some(Visibility::Internet),
            _ => None,
        }
    }

    /// The text form (settings files, the console): `closed`, `lan`, `internet`.
    pub fn as_str(self) -> &'static str {
        match self {
            Visibility::Closed => "closed",
            Visibility::Lan => "lan",
            Visibility::Internet => "internet",
        }
    }

    /// The level a text form names (case-insensitive); `None` for any other text.
    pub fn parse(s: &str) -> Option<Self> {
        [Visibility::Closed, Visibility::Lan, Visibility::Internet]
            .into_iter()
            .find(|v| v.as_str().eq_ignore_ascii_case(s.trim()))
    }

    /// What a player reads: "Closed", "LAN and VPN", "Internet".
    pub fn label(self) -> &'static str {
        match self {
            Visibility::Closed => "Closed",
            Visibility::Lan => "LAN and VPN",
            Visibility::Internet => "Internet",
        }
    }

    /// The join setting a row's `reach` and `joinable` make: Closed when not joinable, else the reach's level.
    pub fn of(reach: Reach, joinable: bool) -> Visibility {
        match (joinable, reach) {
            (false, _) => Visibility::Closed,
            (true, Reach::Lan) => Visibility::Lan,
            (true, Reach::Anyone) => Visibility::Internet,
        }
    }

    /// The reach and joinable this join setting names (the carried choice's and the console's old text forms): Closed
    /// is LAN and VPN, not joinable.
    pub fn split(self) -> (Reach, bool) {
        match self {
            Visibility::Closed => (Reach::Lan, false),
            Visibility::Lan => (Reach::Lan, true),
            Visibility::Internet => (Reach::Anyone, true),
        }
    }
}

/// The network access level (the user's 12-16 ruling): how far joins and browsing reach. LAN and VPN by default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Reach {
    /// Private and local addresses, Tailscale's included ("LAN and VPN").
    #[default]
    Lan,
    /// Any address.
    Anyone,
}

impl Reach {
    /// The row's value: 1 or 2 (0 is no level, so a zeroed row is refused by an edit).
    pub fn code(self) -> u32 {
        match self {
            Reach::Lan => 1,
            Reach::Anyone => 2,
        }
    }

    /// The level a row's value names; `None` for any other.
    pub fn of_code(c: u32) -> Option<Self> {
        match c {
            1 => Some(Reach::Lan),
            2 => Some(Reach::Anyone),
            _ => None,
        }
    }

    /// The text form (the carried choice, the console): `lan`, `anyone`.
    pub fn as_str(self) -> &'static str {
        match self {
            Reach::Lan => "lan",
            Reach::Anyone => "anyone",
        }
    }

    /// The level a text form names (case-insensitive); `internet` is read as Anyone.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lan" => Some(Reach::Lan),
            "anyone" | "internet" => Some(Reach::Anyone),
            _ => None,
        }
    }

    /// What a player reads: "LAN and VPN", "Anyone".
    pub fn label(self) -> &'static str {
        match self {
            Reach::Lan => "LAN and VPN",
            Reach::Anyone => "Anyone",
        }
    }
}

/// Who may join or browse a domain (the user, 2026-12-22: "visibility (3 options)"), within its reach.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Who {
    #[default]
    Anyone,
    /// The keys on the [`Invited`] list.
    Invited,
    /// Those, and whoever a player here who may admit friends has added. The lists are the players' own and never world
    /// state, so each member's machine judges by its own player's (pe-app's `address::WorldAccess`).
    Friends,
}

impl Who {
    pub const ALL: [Who; 3] = [Who::Invited, Who::Friends, Who::Anyone];

    /// The row's value, [`Access::private`]'s: a world saved before friends were a choice reads as it did.
    pub fn code(self) -> u32 {
        match self {
            Who::Anyone => 0,
            Who::Invited => 1,
            Who::Friends => 2,
        }
    }

    /// What a row's value names; `None` for any other.
    pub fn of_code(c: u32) -> Option<Self> {
        Who::ALL.into_iter().find(|w| w.code() == c)
    }

    /// The text form (the console): `anyone`, `invited`, `friends`.
    pub fn as_str(self) -> &'static str {
        match self {
            Who::Anyone => "anyone",
            Who::Invited => "invited",
            Who::Friends => "friends",
        }
    }

    /// What a text form names (case-insensitive); `None` for any other text.
    pub fn parse(s: &str) -> Option<Self> {
        Who::ALL.into_iter().find(|w| w.as_str().eq_ignore_ascii_case(s.trim()))
    }

    /// What a player reads.
    pub fn label(self) -> &'static str {
        match self {
            Who::Anyone => "Anyone",
            Who::Invited => "Invite only",
            Who::Friends => "Friends",
        }
    }
}

/// The world's access row: world state, so an admin's edit changes it and every member takes it at that edit's frame,
/// as [`Limits`]. On the `World settings` root. Only an admin changes it, and only to values its fields name. The first
/// row in id order counts; without one, the world takes no join and isn't browsable.
///
/// Four settings, independent (the user's 12-16 ruling, "two separate toggles, "joinable" and "browsable", and then
/// a separate network access level"):
/// - `reach` ([`Reach::code`]): how far joins and browsing reach, LAN and VPN or anyone; it bounds both (the user:
///   "if the session is lan/vpn only, browsable is also lan/vpn only").
/// - `joinable` (0 or 1): whether a player may join ([`World::visibility`](crate::World::visibility) is Closed when
///   not).
/// - `browsable` (0 or 1; M2's domain browser Q6, the user's 11-27 ruling): whether a player who isn't a member may
///   list this domain's objects and copy them out, within the reach. Each member's machine reads it from its own
///   replica and decides alone whether it answers a browse ([`World::browsable`](crate::World::browsable)).
/// - `private` ([`Who::code`]; the user's 12-16 ruling, "a new setting for domains, to be "private" / "invite only"",
///   and 2026-12-22's third choice, friends): who may join or browse it. Unless that is anyone, it isn't listed or
///   announced, and each member's machine decides alone, from its own replica, and for friends its own player's list.
///   When an edit makes it invite only, its apply puts every member of that frame on the [`Invited`] list.
///
/// Every preset starts at LAN and VPN, joinable, not browsable, not private (C10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Access {
    /// [`Reach::code`].
    pub reach: u32,
    /// 1 if a player may join, else 0.
    pub joinable: u32,
    /// 1 if the domain may be browsed without joining, else 0.
    pub browsable: u32,
    /// [`Who::code`].
    pub private: u32,
}

impl Default for Access {
    /// A preset's start: LAN and VPN, joinable, not browsable, not private.
    fn default() -> Self {
        Access { reach: Reach::Lan.code(), joinable: 1, browsable: 0, private: 0 }
    }
}

impl Access {
    /// Whether every field holds a value it names (an edit can't write any other).
    pub fn valid(&self) -> bool {
        Reach::of_code(self.reach).is_some()
            && self.joinable <= 1
            && self.browsable <= 1
            && Who::of_code(self.private).is_some()
    }
}

impl Component for Access {
    const ID: ComponentId = ids::ACCESS;
    const NAME: &'static str = "Access";
    fn fields() -> Vec<FieldDesc> {
        fields![Access;
            "reach": reach, U32, 1; "joinable": joinable, U32, 1; "browsable": browsable, U32, 1; "private": private, U32, 1;
        ]
    }
}

/// Registers [`Access`] in `store`'s registry: a preset that sets who may join as a row calls it at genesis.
pub fn register_access(store: &mut pe_sim::SimStore) {
    store.register_engine(Access::desc()).expect("the engine's Access description");
}

impl crate::World {
    /// Gives this world its access row: [`Access`] registered, on `id` (an existing object), as world logic does at
    /// genesis. Not an edit: for a preset, or a test.
    pub fn set_access(&mut self, id: pe_core::ObjectId, access: Access) -> Result<(), crate::WorldError> {
        register_access(&mut self.store);
        self.insert(id, access)
    }

    /// The first [`Access`] row, in id order, if it holds values its fields name (an edit can't write others; see
    /// `apply`).
    pub fn access(&self) -> Option<Access> {
        self.store.registry().get(ids::ACCESS)?;
        // In a part: a settings row is in every one.
        self.store.iter::<Access>().min_by_key(|(id, _)| *id).map(|(_, a)| *a).filter(Access::valid)
    }

    /// Who may join by address (M2), as the join paths read it: Closed without an Access row or when it isn't
    /// joinable, else its reach's level ([`Visibility::of`]).
    pub fn visibility(&self) -> Visibility {
        self.access().map_or(Visibility::Closed, |a| Visibility::of(self.reach(), a.joinable == 1))
    }

    /// How far joins and browsing reach (the network access level); LAN and VPN without an Access row.
    pub fn reach(&self) -> Reach {
        self.access().and_then(|a| Reach::of_code(a.reach)).unwrap_or_default()
    }

    /// Whether the domain may be browsed without joining (Q6), within [`World::reach`]; off without an Access row.
    pub fn browsable(&self) -> bool {
        self.access().is_some_and(|a| a.browsable == 1)
    }

    /// Who may join or browse the domain; without an Access row nobody can, whoever this says.
    pub fn who(&self) -> Who {
        self.access().and_then(|a| Who::of_code(a.private)).unwrap_or_default()
    }

    /// The object carrying the world's [`Access`] row (the `World settings` root), which carries [`Invited`] too.
    pub(crate) fn settings_object(&self) -> Option<pe_core::ObjectId> {
        self.store.registry().get(ids::ACCESS)?;
        // In a part: a settings row is in every one.
        self.store.iter::<Access>().map(|(id, _)| id).min()
    }

    /// The invited list's row, if the world has one.
    fn invited_row(&self) -> Option<(pe_core::ObjectId, Invited)> {
        self.store.registry().get(ids::INVITED)?;
        let id = self.settings_object()?;
        self.store.get::<Invited>(id).map(|r| (id, *r))
    }

    /// The invited list (the Private item), in the order its keys were added; empty without one.
    pub fn invited(&self) -> Vec<MemberKey> {
        self.invited_row().map_or_else(Vec::new, |(_, row)| row.keys().to_vec())
    }

    /// Those of [`World::invited`] whom an admin invited by name. The rest are there because they were in the domain
    /// when it was made invite only: they may come back, but that says nothing of what they are to anybody.
    pub fn invited_by_name(&self) -> Vec<MemberKey> {
        self.invited_row().map_or_else(Vec::new, |(_, row)| row.by_name().collect())
    }

    /// A home's [`HomeAccess`](crate::preset::HomeAccess) as it stands now.
    pub fn home_access(&self) -> crate::preset::HomeAccess {
        crate::preset::HomeAccess {
            who: self.who(),
            invited: self.invited(),
            by_name: self.invited_by_name(),
            hold_scripts: false,
            angle: self.range_row().map(|r| r.angle),
            finest: self.range_row().map_or(0, |r| r.finest),
            largest: self.largest_reach().unwrap_or(0),
            only_range: false,
        }
    }

    /// The invited list's own test at this frame: true when the domain is open to anyone, else whether `key` is on
    /// [`Invited`]. It isn't the whole admission rule: pe-app's (`address::WorldAccess::admits_key`) also admits the
    /// domain's admins (@coordinator-opus, 2026-12-17) and friends, and never judges a current member by the list
    /// (taking a key off stops its next rejoin, and removes nobody). Joinable, Browsable and the reach are separate
    /// tests.
    pub fn admits_key(&self, key: MemberKey) -> bool {
        self.who() == Who::Anyone || self.invited().contains(&key)
    }

    /// Adds each of `keys` not on the invited list yet, in order, while there is room; whether any was added. The row
    /// goes on the settings object, registered then if it wasn't. `Err(Full)` if one didn't fit (those before it are
    /// added); `Err(Invalid)` without an Access row.
    ///
    /// None of them is invited by name for it, and one who was stays so. Not an edit: the seeding's apply, or trusted
    /// construction (a test).
    pub fn add_invited(&mut self, keys: impl IntoIterator<Item = MemberKey>) -> Result<bool, pe_seams::Reason> {
        self.invite(keys, false)
    }

    /// The `Invite` input's apply: `key` is on the list by name now, whether or not it was on it. Whether that changed
    /// anything, and the refusals, as [`World::add_invited`].
    pub fn invite_by_name(&mut self, key: MemberKey) -> Result<bool, pe_seams::Reason> {
        self.invite([key], true)
    }

    fn invite(&mut self, keys: impl IntoIterator<Item = MemberKey>, by_name: bool) -> Result<bool, pe_seams::Reason> {
        let id = self.settings_object().ok_or(pe_seams::Reason::Invalid { field: None })?;
        let mut row = self.invited_row().map_or_else(Invited::zeroed, |(_, r)| r);
        let (mut added, mut full) = (false, false);
        for k in keys {
            if !row.keys().contains(&k) {
                if !row.push(k) {
                    full = true;
                    break;
                }
                added = true;
            }
            added |= by_name && row.name(k);
        }
        if added {
            register_invited(&mut self.store);
            self.store.insert(id, row).map_err(|_| pe_seams::Reason::Invalid { field: None })?;
        }
        if full { Err(pe_seams::Reason::Full { limit: MAX_INVITED as u32 }) } else { Ok(added) }
    }

    /// Where the invited list's row is, as a footprint names a written row; `None` without one.
    pub fn invited_at(&self) -> Option<(pe_core::ObjectId, ComponentId)> {
        self.invited_row().map(|(id, _)| (id, ids::INVITED))
    }

    /// (The Private item) Who may join a home, and its invited list, as its `domain.toml` keeps them, set by world
    /// logic at genesis after its members are admitted (pe-app's genesis): `who` on the Access row, then on the list,
    /// unless it is open to anyone, every member (the owner) first, as an edit to it would, then `invited`, and `by_name`
    /// are marked as invited by name where they are on it. Not an edit: no window opens between the home's start and its
    /// settings (@design-reviewer's M1), and the list lasts from one opening to the next (H1). Keys past [`MAX_INVITED`]
    /// are left off, never a failed opening (@design-reviewer's M1 on 53d06cdfe): members first, so the owner is always on.
    pub fn set_home_access(&mut self, to: &crate::preset::HomeAccess) -> Result<(), pe_seams::Reason> {
        let crate::preset::HomeAccess { who, invited, by_name, .. } = to;
        let who = *who;
        let id = self.settings_object().ok_or(pe_seams::Reason::Invalid { field: None })?;
        let mut access = self.access().ok_or(pe_seams::Reason::Invalid { field: None })?;
        access.private = who.code();
        self.store.insert(id, access).map_err(|_| pe_seams::Reason::Invalid { field: None })?;
        let members: Vec<MemberKey> =
            if who != Who::Anyone { self.members.keys().copied().collect() } else { Vec::new() };
        let keys = members.into_iter().chain(invited.iter().copied()).filter(|k| *k != MemberKey::LOGIC);
        let list: Vec<MemberKey> = keys.collect();
        match self.add_invited(list) {
            Ok(_) | Err(pe_seams::Reason::Full { .. }) => {}
            Err(e) => return Err(e),
        }
        let on = self.invited();
        for &k in by_name.iter().filter(|k| on.contains(k)) {
            self.invite_by_name(k)?;
        }
        if let Some(range) = to.range() {
            self.set_angle(range).map_err(|_| pe_seams::Reason::Invalid { field: None })?;
        }
        Ok(())
    }

    /// Takes `key` off the invited list; whether it was on it.
    pub fn remove_invited(&mut self, key: MemberKey) -> bool {
        let Some((id, mut row)) = self.invited_row() else { return false };
        row.remove(key) && self.store.insert(id, row).is_ok()
    }
}

/// On the object that carries [`Access`] while a domain's scripts are held back ("Open without scripts"; logic.md 6.2c):
/// the world refuses every commit of a script, so the saved ones stay idle with all their data, and nobody can bring back
/// the one that made the home unplayable. World logic sets it at genesis ([`World::hold_scripts`]). An edit can only take
/// it away, and only an admin's: that starts the scripts. No save holds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct ScriptsHeld {
    /// Always 0: the row itself says it.
    pub reserved: u32,
}

impl Component for ScriptsHeld {
    const ID: ComponentId = ids::SCRIPTS_HELD;
    const NAME: &'static str = "ScriptsHeld";
    fn fields() -> Vec<FieldDesc> {
        fields![ScriptsHeld; "reserved": reserved, U32, 1;]
    }
}

impl crate::World {
    /// Holds this domain's scripts back ([`ScriptsHeld`]), as world logic does at genesis.
    pub fn hold_scripts(&mut self) -> Result<(), crate::WorldError> {
        let id = self.settings_object().ok_or(crate::WorldError::UnknownObject(pe_core::ObjectId::NONE))?;
        self.store.register_engine(ScriptsHeld::desc()).expect("the engine's ScriptsHeld description");
        self.insert(id, ScriptsHeld::default())
    }

    /// The object whose [`ScriptsHeld`] row holds the scripts back; `None` when they may run.
    pub fn scripts_held(&self) -> Option<pe_core::ObjectId> {
        self.store.registry().get(ids::SCRIPTS_HELD)?;
        // In a part: a settings row is in every one.
        self.store.iter::<ScriptsHeld>().map(|(id, _)| id).next()
    }
}

/// How small something may look to a player before it is gone for them, in this domain (world-model.md 3.5b): a setting, on the object that carries
/// [`Access`]. Only an admin changes it. What is drawn ends there, and what moves goes by the cells that cover it
/// ([`Reach::of_angle`](pe_seams::presence::Reach::of_angle)). Every machine has the whole domain, whatever it says. A domain without this row has no ranges, and one that has it
/// keeps it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct SimRange {
    /// For whoever has chosen nothing themselves: the angle across the whole width of a thing, thousandths of a degree; 0 for no limit. A domain from before there was
    /// one has that.
    pub angle: u32,
    /// The smallest angle that a player who isn't an admin may choose; 0 for any.
    pub finest: u32,
    /// How far a thing may reach from its middle, metres, by an edit ([`crate::too_large`]); 0, unless an admin says otherwise,
    /// for as far as it likes (the user). It counts as the next power of two.
    pub largest: u32,
}

impl SimRange {
    pub const fn of_angle(angle: u32) -> SimRange {
        SimRange { angle, finest: 0, largest: 0 }
    }

    /// The smallest angle for which `cells` cells on every side are enough. For tests, the command line and what older builds wrote.
    pub const fn of_cells(cells: u32) -> SimRange {
        SimRange::of_angle(pe_seams::presence::Reach::angle_of(cells))
    }

    pub fn valid(&self) -> bool {
        self.angle.max(self.finest) <= pe_seams::presence::Reach::MOST_ANGLE
    }
}

impl Component for SimRange {
    const ID: ComponentId = ids::SIM_RANGE;
    const NAME: &'static str = "SimRange";
    fn fields() -> Vec<FieldDesc> {
        fields![SimRange; "angle": angle, U32, 1; "finest": finest, U32, 1; "largest": largest, U32, 1, "m";]
    }
}

/// Registers [`SimRange`] in `store`'s registry, and with it whatever is registered elsewhere only once somebody needs it. In a
/// domain with a range two who can't hear each other go on in different places, and what each has is put together afterwards.
/// That takes the same registry on both sides, though a guest made the first thing on only one of them.
pub(crate) fn register_sim_range(store: &mut pe_sim::SimStore) {
    store.register_engine(SimRange::desc()).expect("the engine's SimRange description");
    register_made(store);
    register_player_name(store);
    register_invited(store);
}

impl crate::World {
    /// Sets how many cells things go on every side, 0 for a world without ranges, and things of any size: for tests.
    pub fn set_sim_range(&mut self, cells: u32) -> Result<(), crate::WorldError> {
        if cells == 0 { Ok(()) } else { self.set_angle(SimRange::of_cells(cells)) }
    }

    /// Sets how small something may look, and how large things may be, as world logic does at genesis.
    pub fn set_angle(&mut self, to: SimRange) -> Result<(), crate::WorldError> {
        let id = self.settings_object().ok_or(crate::WorldError::UnknownObject(pe_core::ObjectId::NONE))?;
        register_sim_range(&mut self.store);
        self.insert(id, to)
    }

    /// How far a thing may reach here, metres, if there is a limit ([`SimRange::largest`]).
    pub fn largest_reach(&self) -> Option<u32> {
        self.range_row().map(|r| r.largest).filter(|&m| m > 0)
    }

    fn range_row(&self) -> Option<SimRange> {
        // In a part: everybody has the object with the settings.
        let row = self.store.registry().get(ids::SIM_RANGE).and_then(|_| self.store.iter::<SimRange>().next());
        row.map(|(_, r)| *r)
    }

    /// The range of everybody who has chosen nothing themselves; a world without a [`SimRange`] row has none.
    pub fn sim_range(&self) -> pe_seams::presence::Reach {
        use pe_seams::presence::Reach;
        self.range_row().map_or(Reach::Everything, |r| Reach::of_angle(r.angle))
    }

    /// The angle under which something is drawn no longer, thousandths of a degree across its whole width; `None` without a limit.
    pub fn drawn_from(&self) -> Option<u32> {
        self.range_row().map(|r| r.angle).filter(|a| *a > 0)
    }
}

/// How many keys the invited list holds at most (the Private design, @fable-reviewer's "say 64") [I].
pub const MAX_INVITED: usize = 64;

/// A Private domain's invited list (the user's 12-16 rulings: an invite is an admin putting a player's key, picked
/// from People or Recent, on the domain's invited list; no codes; it lasts until an admin removes it). On the object
/// that carries [`Access`], kept apart from it so a change to the list never rewrites the other settings.
///
/// Changed only by operations applied in order, never by an edit's write of the row (@fable-reviewer's condition 1:
/// several admins act at once, and a whole-row write would lose a crossing invite or bring back a key just removed):
/// - an admin's `Invite` and `Uninvite` inputs ([`crate::input::Input`]), each applied to the row as it stands at its
///   frame;
/// - an edit that makes the domain invite only ([`Who::Invited`]): its apply adds every member of that frame
///   (@engine-architect's 1), none of them by name;
/// - a removal for cause (an admin's kick, or the game's split): pe-replica takes the key off at the removal's apply.
///
/// `keys[..count]` are the invited keys, in the order they were added, no key twice; the rest are zero. Bit `i` of
/// `by_name` says that an admin invited `keys[i]` by name, which is what gives a player a friend's role
/// (@ticket:primordial-engine/guest-rights-piece-5-which-role-somebody-gets-wh); an `Invite` of a key that is on the
/// list already sets it, nothing but the key's removal clears it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Invited {
    /// How many of `keys` are in use, at most [`MAX_INVITED`].
    pub count: u32,
    pub keys: [MemberKey; MAX_INVITED],
    pub by_name: [u32; MAX_INVITED / 32],
}

impl Invited {
    /// The keys in use; none for a count past [`MAX_INVITED`] (a row only this module writes).
    pub fn keys(&self) -> &[MemberKey] {
        self.keys.get(..self.count as usize).unwrap_or(&[])
    }

    /// The keys an admin invited by name.
    pub fn by_name(&self) -> impl Iterator<Item = MemberKey> + '_ {
        self.keys().iter().enumerate().filter(|&(i, _)| self.named(i)).map(|(_, &k)| k)
    }

    fn named(&self, i: usize) -> bool {
        self.by_name[i / 32] >> (i % 32) & 1 != 0
    }

    fn set_named(&mut self, i: usize, on: bool) {
        let bit = 1 << (i % 32);
        self.by_name[i / 32] = if on { self.by_name[i / 32] | bit } else { self.by_name[i / 32] & !bit };
    }

    /// Marks `key` as invited by name; false if it was, or isn't on the list.
    fn name(&mut self, key: MemberKey) -> bool {
        match self.keys().iter().position(|&k| k == key) {
            Some(i) if !self.named(i) => {
                self.set_named(i, true);
                true
            }
            _ => false,
        }
    }

    /// Adds `key` at the end, not by name; false if the list is full.
    fn push(&mut self, key: MemberKey) -> bool {
        let n = self.keys().len();
        if n >= MAX_INVITED {
            return false;
        }
        self.keys[n] = key;
        self.count = n as u32 + 1;
        true
    }

    /// Takes `key` out, keeping the others' order; false if it wasn't there.
    fn remove(&mut self, key: MemberKey) -> bool {
        let n = self.keys().len();
        let Some(i) = self.keys().iter().position(|&k| k == key) else { return false };
        self.keys.copy_within(i + 1..n, i);
        for j in i..n {
            self.set_named(j, j + 1 < n && self.named(j + 1));
        }
        self.keys[n - 1] = MemberKey::default();
        self.count = n as u32 - 1;
        true
    }
}

impl Component for Invited {
    const ID: ComponentId = ids::INVITED;
    const NAME: &'static str = "Invited";
    fn fields() -> Vec<FieldDesc> {
        fields![Invited; "count": count, U32, 1; "keys": keys, MemberKey, MAX_INVITED as u32;
            "by_name": by_name, U32, MAX_INVITED as u32 / 32;]
    }
}

/// Registers [`Invited`] in `store`'s registry.
pub fn register_invited(store: &mut pe_sim::SimStore) {
    store.register_engine(Invited::desc()).expect("the engine's Invited description");
}

/// The name a player goes by, on its own body (world-model.md 8.2; the user, 2026-12-21: other players see it). Written
/// only by its owner's [`SetName`](crate::input::Input::SetName), never by an edit (an admin's included) or a script.
/// It says what a player calls itself and grants nothing: who a player is stays its key, and two may share a name. It
/// leaves with the body, so a player who comes back sends it again.
///
/// `text[..len]` is UTF-8 that [`PlayerName::of`] accepts and the rest is zero, so one name has one encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct PlayerName {
    pub len: u32,
    pub text: [u8; PlayerName::MAX_BYTES],
}

impl PlayerName {
    /// The longest name, in characters and in bytes (a character takes at most four).
    pub const MAX_CHARS: usize = 32;
    pub const MAX_BYTES: usize = 128;

    /// Whether `c` may not be in a name: a control character, a line or paragraph separator, or one that changes the
    /// direction the text around it reads in. A fixed list, not a library's Unicode table, so every machine agrees.
    pub fn forbidden(c: char) -> bool {
        matches!(c,
            '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{61c}' | '\u{200e}' | '\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }

    /// The row for `name`, or `None` for one that can't be a name: past either limit, or holding a [`forbidden`]
    /// character. The empty name is no name.
    ///
    /// [`forbidden`]: PlayerName::forbidden
    pub fn of(name: &str) -> Option<PlayerName> {
        if name.len() > Self::MAX_BYTES || name.chars().count() > Self::MAX_CHARS || name.chars().any(Self::forbidden) {
            return None;
        }
        let mut row = PlayerName { len: name.len() as u32, text: [0; Self::MAX_BYTES] };
        row.text[..name.len()].copy_from_slice(name.as_bytes());
        Some(row)
    }

    /// The name; empty for none, or for a row this module didn't write.
    pub fn as_str(&self) -> &str {
        self.text.get(..self.len as usize).and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("")
    }
}

impl Component for PlayerName {
    const ID: ComponentId = ids::PLAYER_NAME;
    const NAME: &'static str = "PlayerName";
    fn fields() -> Vec<FieldDesc> {
        fields![PlayerName; "len": len, U32, 1; "text": text, U8, PlayerName::MAX_BYTES as u32;]
    }
}

/// Registers [`PlayerName`] in `store`'s registry.
pub fn register_player_name(store: &mut pe_sim::SimStore) {
    store.register_engine(PlayerName::desc()).expect("the engine's PlayerName description");
}

/// How an object that a guest made is counted (world-model.md 7.8a; [`crate::guests`]). World logic writes it as the object
/// is made; no edit and no script does, and a copy gets its own. A home saves it with the object's maker, and nothing else
/// that is saved has it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Made {
    /// The 64 m cube of the domain it was made in: its topmost object's place, divided by 64 m and rounded down.
    pub cube: [i64; 3],
    /// 1 for one that stands under nothing its maker made.
    pub thing: u8,
    pub _pad: [u8; 7],
}

impl Component for Made {
    const ID: ComponentId = ids::MADE;
    const NAME: &'static str = "Made";
    fn fields() -> Vec<FieldDesc> {
        fields![Made; "cube": cube, I64, 3; "thing": thing, Bool, 1; "_pad": _pad, U8, 7;]
    }
}

/// Registers [`Made`] in `store`'s registry.
pub fn register_made(store: &mut pe_sim::SimStore) {
    store.register_engine(Made::desc()).expect("the engine's Made description");
}

/// A member's player body (world-model.md 8.2): world logic makes it at admission in a preset with bodies, then
/// only its owner's `Move` and `Away` inputs (and the pose inputs that end an `Away`) change this row, and physics
/// moves the object. The object's `Transform` is at the feet; the hands are its children. The row holds the newest
/// Move sample the step reads, and what the step used last frame, so the mover can take the room-scale step as a
/// difference. pe-physics builds the player's shapes
/// from its own tuning, not from a `Shape` row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Player {
    pub owner: MemberKey,
    /// The frame the newest Move (or `Away`) is stamped at, and how many frames the newest Move's pack covers (samples
    /// plus `hold`); `span` is 0 before any Move, and an `Away` keeps it.
    pub stamp: u64,
    pub span: u32,
    /// The cumulative heading the player asked for, a wrapping angle (2^32 is one turn, positive turning left, 0
    /// facing -Z): the local side integrates it, and the step only reads it.
    pub heading: u32,
    /// The yaw the stick is relative to, in the rig frame, in the same units (the head's, for head-relative
    /// movement).
    pub stick_yaw: u32,
    /// Jump presses so far, wrapping.
    pub jumps: u32,
    /// The heading the step used last frame, for the room-scale step.
    pub prev_heading: u32,
    /// The movement stick after its dead zone, x right and y forward, in steps of 1/127; zero at rest and once the
    /// newest pack has run out.
    pub stick: [i8; 2],
    pub tracked: u8,
    /// 1 on the frame `jumps` rose (a press this frame), else 0: the mover's one-shot jump.
    pub jump: u8,
    /// The head's pose in the rig frame (metres; a unit quaternion `[x, y, z, w]`).
    pub head_pos: [f32; 3],
    pub head_rot: [f32; 4],
    /// The head position the step used last frame, in the rig frame.
    pub prev_head: [f32; 3],
    /// How far the feet moved over the last frame's step, in metres: the extra reach slack a grab by this body's
    /// hands gets, since it is judged before the step moves the body (8.2's known looseness, |v|·dt).
    pub moved: f32,
    /// 1 while the owner is away (the domain browser's B3): connected to this domain but present in another. Its
    /// `Away` input sets it and shows the body idle; the owner's next `Move`, `Hand` or `BodyHand` clears it.
    pub away: u8,
    pub _pad: [u8; 3],
    /// Where the feet were at the end of the last frame, as an offset from the world origin (`pos - ORIGIN`, 4.2).
    pub prev_feet: [f64; 3],
}

impl Component for Player {
    const ID: ComponentId = ids::PLAYER;
    const NAME: &'static str = "Player";
    fn fields() -> Vec<FieldDesc> {
        fields![Player;
            "owner": owner, MemberKey, 1;
            "stamp": stamp, U64, 1;
            "span": span, U32, 1;
            "heading": heading, U32, 1;
            "stick_yaw": stick_yaw, U32, 1;
            "jumps": jumps, U32, 1;
            "prev_heading": prev_heading, U32, 1;
            "stick": stick, I8, 2;
            "tracked": tracked, Bool, 1;
            "jump": jump, U8, 1;
            "head_pos": head_pos, F32, 3, "m";
            "head_rot": head_rot, F32, 4;
            "prev_head": prev_head, F32, 3, "m";
            "moved": moved, F32, 1, "m";
            "away": away, Bool, 1;
            "_pad": _pad, U8, 3;
            "prev_feet": prev_feet, F64, 3, "m";
        ]
    }
}

/// Registers [`Player`] in `store`'s registry: a preset with player bodies calls it at genesis. A world that never
/// does keeps the engine registry, and the root, it always had.
pub fn register_player(store: &mut pe_sim::SimStore) {
    store.register_engine(Player::desc()).expect("the engine's Player description");
}

/// The registry of a line's first branch from the origin: pe-sim's `Node` and `Transform`, and every component above
/// (3.2).
pub fn engine_registry() -> Registry {
    let mut r = Registry::new();
    r.register_type::<Name>().expect("engine component");
    r.register_type::<BodyState>().expect("engine component");
    r.register_type::<Light>().expect("engine component");
    r.register_type::<Hand>().expect("engine component");
    r.register_type::<SimSize>().expect("engine component");
    r.register_type::<Protection>().expect("engine component");
    r.register_type::<Sound>().expect("engine component");
    r.register_type::<File>().expect("engine component");
    r.register_type::<Playback>().expect("engine component");
    r.register_type::<Playlist>().expect("engine component");
    r.register_type::<Renderer>().expect("engine component");
    r.register_type::<Collider>().expect("engine component");
    r.register_type::<RigidBody>().expect("engine component");
    r.register_type::<Material>().expect("engine component");
    r.register_type::<Standard>().expect("engine component");
    r.register_type::<Active>().expect("engine component");
    r.register_type::<OneThing>().expect("engine component");
    r.register_type::<Separate>().expect("engine component");
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_cover_rows() {
        // `register_type` checks each description against its struct; this pins the sizes.
        let r = engine_registry();
        let sizes: Vec<(&str, usize)> = r.iter().map(|d| (d.name(), d.size())).collect();
        assert_eq!(
            sizes,
            [
                ("Node", 112),
                ("Transform", 80),
                ("Name", 40),
                ("BodyState", 64),
                ("Light", 32),
                ("Hand", 72),
                ("SimSize", 8),
                ("Protection", 32),
                ("Sound", 96),
                ("Playback", 40),
                ("Playlist", 400),
                ("Renderer", 72),
                ("Collider", 64),
                ("Body", 36),
                ("Material", 40),
                ("Standard", 312),
                ("File", 56),
                ("Active", 264),
                ("OneThing", 4),
                ("Separate", 4),
            ]
        );
    }

    /// The engine's colour fields (3.6; @coordinator-opus): `Standard`'s `color` and `emissive` and
    /// `Light.color` are linear sRGB, and no other engine field is a colour.
    #[test]
    fn the_engine_colours() {
        let r = engine_registry();
        let colours: Vec<(&str, &str)> = r
            .iter()
            .flat_map(|d| d.fields().iter().filter(|f| f.color.is_some()).map(move |f| (d.name(), f.name.as_str())))
            .collect();
        assert_eq!(colours, [("Light", "color"), ("Standard", "color"), ("Standard", "emissive")]);
        assert!(r.iter().flat_map(|d| d.fields()).all(|f| f.color.is_none_or(|c| c == pe_sim::ColorSpace::LinearSrgb)));
    }

    /// A sound's edit rules (3.2): the dawn ambience's row passes, and each broken field is named by its index.
    #[test]
    fn a_sound_names_the_field_an_edit_may_not_write() {
        let dawn = Sound {
            kind: sound_kind::GENERATOR,
            generator: sound_gen::DAWN_V8,
            flags: sound_flags::ENABLED,
            seed: 0,
            gain: 1.0,
            radius: 40.0,
            params: [1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            asset: BlobRef::NONE,
        };
        assert_eq!(dawn.invalid_field(), None);
        let quiet = Sound { flags: sound_flags::ALL, gain: 0.0, params: [0.0; 8], seed: 7, ..dawn };
        assert_eq!(quiet.invalid_field(), None, "every flag, silent, another seed");
        assert_eq!(Sound { params: [4.0, 0.0, 4.0, 0.0, 0.0, 0.0, 0.0, 0.0], ..dawn }.invalid_field(), None);
        let bad = |f: &dyn Fn(&mut Sound)| {
            let mut s = dawn;
            f(&mut s);
            s.invalid_field()
        };
        assert_eq!(bad(&|s| s.kind = sound_kind::SCRIPT), Some(0), "a reserved kind");
        assert_eq!(bad(&|s| s.generator = sound_gen::NONE), Some(1));
        assert_eq!(bad(&|s| s.generator = 2), Some(1));
        assert_eq!(bad(&|s| s.flags = 4), Some(2));
        assert_eq!(bad(&|s| s.gain = -0.5), Some(4));
        assert_eq!(bad(&|s| s.gain = f32::NAN), Some(4));
        assert_eq!(bad(&|s| s.gain = f32::INFINITY), Some(4));
        assert_eq!(bad(&|s| s.gain = -0.0), Some(4), "-0: equal sounds hash equal");
        assert_eq!(bad(&|s| s.gain = 4.5), Some(4), "louder than the cap");
        assert_eq!(bad(&|s| s.gain = 1e30), Some(4));
        assert_eq!(Sound { gain: Sound::MAX_GAIN, ..dawn }.invalid_field(), None, "the cap itself");
        assert_eq!(bad(&|s| s.radius = 0.0), Some(5));
        assert_eq!(bad(&|s| s.radius = f32::INFINITY), Some(5));
        assert_eq!(bad(&|s| s.params[0] = -1.0), Some(6), "a layer gain below 0");
        assert_eq!(bad(&|s| s.params[2] = 4.5), Some(6), "above the range");
        assert_eq!(bad(&|s| s.params[1] = f32::NAN), Some(6));
        assert_eq!(bad(&|s| s.params[0] = -0.0), Some(6), "-0 in a used slot too");
        assert_eq!(bad(&|s| s.params[3] = 1.0), Some(6), "an unused slot");
        assert_eq!(bad(&|s| s.params[7] = -0.0), Some(6), "-0 in an unused slot: equal sounds hash equal");
        assert_eq!(bad(&|s| s.asset = BlobRef::of(b"clip")), Some(7));
        assert_eq!(Sound::zeroed().invalid_field(), Some(1), "the zero row names no generator");
        let clip = Sound {
            kind: sound_kind::CLIP,
            generator: sound_gen::NONE,
            params: [0.0; 8],
            asset: BlobRef::of(b"a manifest"),
            ..dawn
        };
        assert_eq!(clip.invalid_field(), None, "a clip");
        assert_eq!(Sound { generator: sound_gen::DAWN_V8, ..clip }.invalid_field(), Some(1), "a clip has no generator");
        assert_eq!(Sound { seed: 1, ..clip }.invalid_field(), Some(3), "nor a variation");
        assert_eq!(Sound { params: [1.0; 8], ..clip }.invalid_field(), Some(6), "nor parameters");
        assert_eq!(Sound { asset: BlobRef::NONE, ..clip }.invalid_field(), None, "and none of its own for a playlist");
    }

    #[test]
    fn a_position_is_a_function_of_the_row_and_the_frame() {
        const S: u64 = 1_000_000;
        let p = Playback { position: 10 * S, anchor: 600, duration: 240 * S, period: 0, playing: 1, _pad: 0 };
        assert_eq!(p.at(600, 60), 10 * S);
        assert_eq!(p.at(660, 60), 11 * S);
        assert_eq!(p.at(601, 60), 10 * S + 16_666, "whole microseconds, rounded down");
        assert_eq!(p.at(603, 60), 10 * S + 50_000, "and never adding the rounding up");
        assert_eq!(p.at(690, 90), 11 * S, "at another rate");
        assert_eq!(p.at(0, 60), 10 * S, "a frame before the anchor");
        assert_eq!(p.at(u64::MAX, 60), 240 * S, "ended, however long ago");
        assert_eq!(Playback { playing: 0, ..p }.at(1_000_000, 60), 10 * S, "paused");
        // Four minutes of music and six of silence.
        let bed = Playback { period: 600 * S, ..p };
        assert_eq!(bed.at(600 + 60 * 300, 60), 310 * S, "in the pause");
        assert_eq!(bed.at(600 + 60 * 590, 60), 0, "and from the start again");
        assert_eq!(bed.at(600 + 60 * 600 * 1000, 60), 10 * S, "a thousand times over");
        // Settling at any frame changes nothing later, where a second holds whole frames.
        for f in [600, 720, 60_000] {
            assert_eq!(bed.settled(f, 60).at(120_000, 60), bed.at(120_000, 60), "settled at {f}");
        }
        assert_eq!(p.invalid_field(), None);
        assert_eq!(Playback::default().invalid_field(), None, "the zero row: nothing to play, paused");
        assert_eq!(Playback { position: Playback::MAX_TIME + 1, ..p }.invalid_field(), Some(0));
        assert_eq!(Playback { duration: Playback::MAX_TIME + 1, ..p }.invalid_field(), Some(2));
        assert_eq!(Playback { period: 239 * S, ..p }.invalid_field(), Some(3), "shorter than what it repeats");
        assert_eq!(Playback { playing: 2, ..p }.invalid_field(), Some(4));
        assert_eq!(Playback { _pad: 1, ..p }.invalid_field(), Some(5));
    }

    #[test]
    fn a_playlist_plays_each_clip_then_its_gap() {
        const S: u64 = 1_000_000;
        let mut l = Playlist { gap: 60 * S, ..Playlist::default() };
        for (k, s) in [120, 150, 180].into_iter().enumerate() {
            (l.clips[k], l.lengths[k]) = (BlobRef::of(&[k as u8 + 1]), s * S);
        }
        assert_eq!((l.len(), l.cycle(), l.invalid_field()), (3, 630 * S, None));
        assert_eq!([0, 1, 2, 3].map(|k| l.start_of(k)), [0, 180 * S, 390 * S, 630 * S]);
        assert_eq!(l.at(0), Some((0, 0)));
        assert_eq!(l.at(120 * S), None, "the first gap");
        assert_eq!(l.at(181 * S), Some((1, S)));
        assert_eq!(l.at(569 * S), Some((2, 179 * S)));
        assert_eq!((l.at(629 * S), l.at(9_999 * S)), (None, None));
        // A playback without lengths of its own runs over the cycle: ten minutes in, the third clip's gap; then round.
        let p = Playback { position: l.start_of(1), anchor: 0, playing: 1, ..Playback::default() }.over(Some(&l));
        assert_eq!(l.at(p.at(60 * 5, 60)), Some((1, 5 * S)), "started at the second");
        assert_eq!(l.at(p.at(60 * 451, 60)), Some((0, S)), "after the third and its gap, the first");

        assert_eq!(Playlist::default().invalid_field(), None, "an empty list");
        assert_eq!((Playlist::default().cycle(), Playlist::default().at(0)), (0, None));
        let bad = |f: &dyn Fn(&mut Playlist)| {
            let mut b = l;
            f(&mut b);
            b.invalid_field()
        };
        assert_eq!(bad(&|b| b.clips[1] = BlobRef::NONE), Some(0), "a hole");
        assert_eq!(bad(&|b| b.lengths[1] = 0), Some(1), "a clip with no length");
        assert_eq!(bad(&|b| b.lengths[5] = S), Some(1), "a length with no clip");
        assert_eq!(bad(&|b| b.lengths[0] = Playback::MAX_TIME), Some(1), "a cycle past the longest");
        assert_eq!(bad(&|b| b.lengths = [u64::MAX; 8]), Some(1), "and never an overflow");
        assert_eq!(bad(&|b| b.gap = u64::MAX), Some(2));
        assert_eq!(bad(&|b| b.flags = 2), Some(3));
        assert_eq!(bad(&|b| b._pad = 1), Some(4));
    }

    #[test]
    fn a_file_names_the_field_an_edit_may_not_write() {
        let f = File { content: BlobRef::of(b"m"), len: 3, kind: file_kind::SOUND, ..File::default() };
        assert_eq!(f.invalid_field(), None);
        assert_eq!(File { content: BlobRef::NONE, ..f }.invalid_field(), Some(0));
        assert_eq!(File { kind: 4, ..f }.invalid_field(), Some(2));
    }

    #[test]
    fn blob_ref_is_a_content_address() {
        let empty = BlobRef::of(b"");
        // BLAKE3 of no bytes, from the reference implementation's test vectors.
        let want = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";
        let got: String = empty.hash.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(got, want);
        assert_eq!(BlobRef::of(b"ball").len, 4);
        assert!(BlobRef::NONE.is_none() && !BlobRef::of(b"ball").is_none());
    }
}
