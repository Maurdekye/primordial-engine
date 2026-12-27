//! What pe-replica needs from pe-world: the calls of docs/spec/replica.md 8.1, proposed to @world-model under
//! pe-seams's ruling 9 (both crates sit behind S2, so they agree on these between them).
//!
//! [`crate::peworld::PeWorld`] implements it over pe-world's `World`, and [`crate::mock::MockWorld`] is a small
//! world model for tests and the harness.

use std::any::Any;
use std::collections::BTreeSet;
use std::sync::Arc;

use pe_seams::{
    Activation, DomainId, Frame, Hash, ImportError, MemberKey, ObjectClass, ObjectId, Outcome, Pos, SignedEntry,
    SimRate, Stage, Tree, Trie, ViewFlags, ViewObject,
};
use pe_world::RowsOf;
use pe_world::script::AssetId;
pub use pe_world::script::ScriptTouch;

use crate::logic::{ScriptEvent, ScriptRunner};

// ---- what an applied entry or a logic stage changed ----------------------------------------------------------------

/// What changed about one object's physics-relevant rows (replica.md 3.2). A physical object the world model cannot
/// build ([`Unbuildable`]) is `Created` when it becomes physical and `Rebuilt` when a body it had can no longer be
/// built: the replica tries, gives it no body and counts a fault.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    /// Created, or became physical (gained `Body` and `Shape`), or can be built again: a body is added at its world
    /// transform, at rest.
    Created,
    /// Deleted, or stopped being physical: its body goes, with its joints.
    Removed,
    /// Its `Shape` or `Body` fields, or its world scale, changed: the body is rebuilt, keeping pose and velocities.
    Rebuilt,
    /// An edit set its `Transform` (a teleport): exactly the new pose, velocities kept, awake, history reset.
    Teleported,
    /// A logic stage set its velocity (world-model.md 7.9's `set_velocity`, or a copy's launch), in m/s at its centre
    /// of mass and rad/s about it, world frame: after the body's own `Created`, `Rebuilt` or `Teleported` in the same
    /// change set, if it has one.
    Velocity { linear: [f32; 3], angular: [f32; 3] },
    /// A logic stage placed this player body (world-model.md 8.2's `place_player`): its player is put at the row's
    /// feet, at rest, as from the void respawn ([`crate::players::respawn`]). A player body has no `Body` row, so
    /// `Teleported` can't say it.
    Placed,
    /// Reparented: its world pose is kept, and nothing changes in the physics, unless it is static and an ancestor
    /// moved it (then `Rebuilt`).
    Reparented,
}

/// An impulse that an entry or a logic stage applies before the step (world-model.md 8).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PushFx {
    pub object: ObjectId,
    /// Newton seconds, in the world frame.
    pub impulse: [f32; 3],
    /// Where it applies, in the world frame; `None` at the centre of mass.
    pub at: Option<Pos>,
}

/// A throw an entry applied (world-model.md 8.1): the velocity the holder's hand gave `object` as it let go, in the
/// world frame, `linear` at its centre of mass in m/s and `angular` in rad/s. The replica gives it to the object as
/// the entry applies, capped, if the object is with the hand that held it ([`crate::hands::throw`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThrowFx {
    pub object: ObjectId,
    pub linear: [f32; 3],
    pub angular: [f32; 3],
}

/// The physics effects of one applied entry, or of one logic stage's change set, and what its record carries
/// besides the outcome. Empty for a refused entry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Effects {
    /// In id order, at most one per object, except `Rebuilt` then `Teleported` for a body whose shapes or fields
    /// and whose world pose an entry both changed (a rebuild keeps a moving body's physics pose), and a logic stage's
    /// `Velocity` after the body's own change (a created or rebuilt body starts at rest).
    pub changed: Vec<(ObjectId, Change)>,
    pub pushes: Vec<PushFx>,
    /// The holder's throws, in op order (world-model.md 8.1).
    pub throws: Vec<ThrowFx>,
    /// The objects a `Grab` began holding, in op order (world-model.md 8.1). The physics acts on a hold through the
    /// hands (3.3), so this is only for the author's check after an interaction (3.4).
    pub grabs: Vec<ObjectId>,
    /// Every object whose record the entry wrote, in id order: those its ops wrote, created or removed, and the
    /// descendants whose world transforms followed a moved object (re-solve step 4, L4: a masked job's touches cover
    /// writes the physics never sees). Empty from a model that doesn't report them ([`WorldModel::reports_writes`]).
    /// Not a physics effect.
    pub written: Vec<ObjectId>,
}

/// What one logic stage did, for the replica ([`WorldModel::logic_stage`]; logic.md 9.2a).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LogicFx {
    /// The physics effects of what the scripts created, removed, reparented and moved.
    pub effects: Effects,
    /// The events the scripts emitted, in order, each with its object's world position after the stage.
    pub events: Vec<(ScriptEvent, Pos)>,
    /// Local counts, not world state: host-stack faults and floating-point resets (N11).
    pub host_faults: u32,
    pub fp_resets: u32,
    /// The objects compared with what the links remember, and the links that had left one out ([`pe_seams::LookCheck`]).
    pub looks: pe_seams::LookCheck,
    /// Scripts that did not run on this machine (a build fault here: [`crate::logic::StageOutcome::missing`]).
    pub missing: Vec<AssetId>,
    /// What each script that ran in this stage touched and read, for re-solve step 4's reach (in the order the
    /// scripts ran; [`ScriptTouch`]). Not world state.
    pub scripts: Vec<ScriptTouch>,
    /// What ran, for others, if [`WorldModel::set_elsewhere`] asked for it. Not world state.
    pub ran: crate::logic::Ran,
}

impl Effects {
    /// No physics effects.
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.pushes.is_empty() && self.throws.is_empty() && self.grabs.is_empty()
    }
}

// ---- what the physics reads ----------------------------------------------------------------------------------------

/// A body's kind (world-model.md 3.2, `Body`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyKind {
    Static,
    Kinematic,
    Dynamic,
}

/// One shape of a body, in the body's frame, already scaled by the object's world scale (replica.md 2.1), but for a
/// mesh, which Box3D scales.
#[derive(Clone, Debug, PartialEq)]
pub enum ShapeRow {
    Sphere {
        center: [f32; 3],
        radius: f32,
    },
    Capsule {
        center1: [f32; 3],
        center2: [f32; 3],
        radius: f32,
    },
    Box {
        center: [f32; 3],
        rotation: [f32; 4],
        half_extents: [f32; 3],
    },
    /// A mesh built from its blob (world-model.md 3.2), at its body's origin, unturned (v1), with the object's world
    /// scale, signs included: Box3D scales it, and reads its winding back when an odd number of axes are negative, so
    /// a negative axis mirrors it.
    Mesh {
        mesh: pe_physics::Mesh,
        scale: [f32; 3],
    },
    /// A hull's points from its blob, in the body's frame: scaled on the shape's own axes, signs included (a negative
    /// axis mirrors it), then turned, then offset, as an offset box's corners are.
    Hull {
        points: Vec<[f32; 3]>,
    },
}

/// One shape of a body and its density: pe-world keeps a density on each `Shape` row (world-model.md 3.2).
#[derive(Clone, Debug, PartialEq)]
pub struct ShapePart {
    pub shape: ShapeRow,
    /// Kg per cubic metre (replica.md 2.1: mass becomes density).
    pub density: f32,
    /// The object whose `Shape` this is: the body itself, or one of its compound children. A collision hit names it
    /// (S5 v1.11's `Hit::part_a`); the physics never reads it.
    pub object: ObjectId,
}

/// The physics view of one physical object: its `Body`, its shapes (its own `Shape`, then its compound children's in
/// id order) and its world transform.
#[derive(Clone, Debug, PartialEq)]
pub struct BodyRow {
    pub kind: BodyKind,
    pub pos: Pos,
    pub rotation: [f32; 4],
    pub shapes: Vec<ShapePart>,
    pub friction: f32,
    pub restitution: f32,
    pub rolling_resistance: f32,
    pub linear_damping: f32,
    pub angular_damping: f32,
    pub gravity_scale: f32,
    pub bullet: bool,
    pub may_sleep: bool,
    pub grabbable: bool,
}

/// Why the world model cannot build a physical object's body (replica.md 2.1), as a code the inspector can tell apart;
/// `Display` gives the words. The object has no body, and each time the replica tries to build it, at its start or
/// when an entry or a logic stage makes it physical or changes it, it counts a fault: every reason but
/// [`Unbuildable::BlobAbsent`] is the same on every machine that holds the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unbuildable {
    /// A body kind the physics does not have.
    Kind,
    /// A shape the replica cannot build, and why.
    Shape(ShapeReason),
    /// No world pose: the body has no `Transform` or its frame is out of range, or a compound child's place in the
    /// body cannot be composed.
    Pose,
    /// A dynamic body with a mesh whose shapes together have no mass (world-model.md 3.2): Box3D would give it no
    /// inverse mass. `dropped` counts the triangles Box3D left out under the minimum area when they are what opened
    /// a mesh, else 0 (pe-physics's `Massless`).
    Mass { dropped: u32 },
    /// A mesh's or a hull's blob that this machine's blob store lacks: a local condition, not the world's (world-model.md
    /// 3.4), so the replica counts it apart from its faults ([`crate::ReplicaImpl::absent_blobs`]). Any reason of
    /// another shape of the body that every machine finds comes first.
    BlobAbsent { blob: Hash },
}

/// Why a shape can't be built ([`Unbuildable::Shape`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeReason {
    /// A `Shape.kind` the replica has no shape for.
    UnknownKind,
    /// A sphere or a capsule under non-uniform scale.
    NonUniformScale,
    /// A mesh or a hull in a world whose blob-shapes setting is off (world-model.md 6.6, config item 8): the object is
    /// still drawn, but nothing collides with it.
    SwitchOff,
    /// A mesh or a hull shape that names no blob.
    NoBlob,
    /// A mesh's or a hull's blob that can't be read or built (world-model.md 3.2's formats and the fork's limits). A
    /// hull blob's points are checked as the blob gives them, before the shape's scale: one authored past the size limit
    /// is refused even where its scale would shrink it (@design-reviewer's N2 on CCD part 2 D).
    BadBlob,
    /// An axis of a mesh's or a hull's world scale (parent scales included) under 1e-6 in magnitude, the fork's floor
    /// on scale (`pe_physics::limits::MIN_MESH_SCALE`, world-model.md 3.2), or not a number: 0 is x, 1 is y, 2 is z.
    ScaleFloor { axis: u8 },
    /// A mesh whose place in its body, composed down the chain, isn't the body's origin, unturned (world-model.md 3.2,
    /// v1): Box3D's mesh has no local transform.
    MisplacedMesh,
    /// A hull its scale leaves unbuildable, flattened past what Box3D's hull builder takes or past the size limit:
    /// checked as `add_body` checks it, for a hull scaled other than 1 or -1 on some axis (a turn or an offset can't
    /// flatten one, though an offset past the size limit is refused by `add_body` alone; @coordinator-opus, R3).
    ScaledHull,
}

impl std::fmt::Display for Unbuildable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unbuildable::Kind => write!(f, "a body kind the physics doesn't have"),
            Unbuildable::Shape(why) => write!(f, "{why}"),
            Unbuildable::Pose => write!(
                f,
                "no world pose: no Transform, a frame out of range, or a child's place in the body can't be composed"
            ),
            Unbuildable::Mass { dropped } => write!(f, "{}", pe_physics::PhysicsError::Massless { dropped: *dropped }),
            Unbuildable::BlobAbsent { .. } => {
                write!(f, "this machine lacks the shape's blob, so it can't build the body until the bytes arrive")
            }
        }
    }
}

impl std::fmt::Display for ShapeReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ShapeReason::UnknownKind => write!(f, "a shape kind the physics doesn't have"),
            ShapeReason::NonUniformScale => write!(f, "a sphere or a capsule under non-uniform scale"),
            ShapeReason::SwitchOff => {
                write!(f, "meshes and hulls are built only in a world founded with its blob-shapes setting on")
            }
            ShapeReason::NoBlob => write!(f, "a mesh or hull shape that names no blob"),
            ShapeReason::BadBlob => write!(
                f,
                "a mesh or hull blob that can't be read or built (a hull's points are checked before its scale is applied)"
            ),
            ShapeReason::ScaleFloor { axis } => write!(
                f,
                "the shape's world scale {} is under 1e-6 in magnitude, Box3D's floor on scale: rescale the mesh at import",
                ["x", "y", "z"].get(usize::from(*axis)).copied().unwrap_or("?")
            ),
            ShapeReason::MisplacedMesh => write!(
                f,
                "a mesh child must sit at its body's origin, unturned: snap it there, or make the mesh the body's own shape"
            ),
            ShapeReason::ScaledHull => write!(
                f,
                "the hull's scale flattens it too far to build, or takes it past the size limit: rescale the hull at import"
            ),
        }
    }
}

/// A hand's radius in metres: the sphere a hand without a `Shape` of its own carries in the view (S5; a collider,
/// which pe-render doesn't draw: it draws the avatar's hand marker of the same reach, render.md 6), and the body it
/// will push with once the replica steps hand inputs. pe-session's `HAND_R` (archive/crates/pe-session/src/session/
/// sim.rs:29).
pub const HAND_RADIUS: f32 = 0.09;

/// A hand's row (world-model.md 8): what its owner's newest input set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandRow {
    pub hand: ObjectId,
    pub owner: MemberKey,
    pub target: Pos,
    pub rotation: [f32; 4],
    pub grip: f32,
    pub engaged: bool,
    /// The frames the newest input covers: from its stamp, `span` frames.
    pub stamp: Frame,
    pub span: u32,
    /// The stamp of the input before it, if any: the stream rule of replica.md 3.3.
    pub previous: Option<(Frame, u32)>,
    /// When its body is physical (D18b, per member): [`crate::hands::hand_mode`].
    pub mode: u8,
    /// Its player's strength, N: the most force its hold applies to what it holds ([`crate::hands::grab_spring`];
    /// world-model.md 8.1).
    pub strength: f32,
    /// Where the replica drives the hand's body this frame in place of coasting it, if anywhere: a late pose's
    /// preview, the place a step of the pose at its stamp and the coast since would have left it
    /// ([`crate::ReplicaImpl::previewed_poses`]; pe-app's coalescer). Never the world model's: always `None` from
    /// [`WorldModel::hands`], set by the replica for a live frame only.
    pub body_target: Option<Pos>,
}

/// A player body's row (world-model.md 8.2; the friend test's locomotion, L3): what the drive turns into the body's
/// move each frame ([`crate::players`]), and what the view's rig and heads come from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerRow {
    /// The body: a root at the player's feet, its hands its children. It has no `Body` row: its pe-physics player is
    /// the replica's own, as a hand's body is.
    pub body: ObjectId,
    pub owner: MemberKey,
    /// The body's world position, its feet.
    pub feet: Pos,
    /// The newest Move sample as the step reads it: the stick after its dead zone in steps of 1/127, the yaw it is
    /// relative to in the rig frame and the cumulative heading (wrapping angles, 2^32 one turn, positive turning
    /// left, 0 facing -Z).
    pub stick: [i8; 2],
    pub stick_yaw: u32,
    pub heading: u32,
    /// A jump press in this frame: the row's one-shot.
    pub jump: bool,
    /// The head's pose in the rig frame, and the head position the step used in the frame before.
    pub head_pos: [f32; 3],
    pub head_rot: [f32; 4],
    pub prev_head: [f32; 3],
    pub tracked: bool,
    /// The owner is away (pe-world's `Player::away`). For the view only: no step reads it here.
    pub away: bool,
}

/// A claim (world-model.md 7.2): `hand` holds `object` since frame `since`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaimRow {
    pub object: ObjectId,
    pub hand: ObjectId,
    pub member: MemberKey,
    pub since: Frame,
}

/// The world settings the physics takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhysicsSettings {
    pub rate: SimRate,
    pub gravity: [f32; 3],
    /// The domain's physics origin (world-model.md 4.2): bodies are simulated at `pos - origin`.
    pub origin: Pos,
}

// ---- what the replica writes ---------------------------------------------------------------------------------------

/// The bodies of a saved state, as [`WorldModel::write_physics_since`] compares a few rows with them.
pub trait SavedBodies {
    /// The first `most` bodies after `after` (from the first with `None`), in id order.
    fn after(&self, after: Option<ObjectId>, most: usize) -> Vec<ObjectId>;
    /// A body's row; `None` for one that has none.
    fn row(&self, id: ObjectId) -> Option<BodyStateRow>;
}

/// A bound body's `BodyState` row at a cut frame (replica.md 2.3): derived, hashed, never read by the step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyStateRow {
    pub linear: [f32; 3],
    pub angular: [f32; 3],
    pub awake: bool,
    pub sleep_time: f32,
    pub digest: [u8; 32],
}

// ---- the order within a frame --------------------------------------------------------------------------------------

/// Where an entry applies within its frame (world-model.md 8.1; @coordinator-opus's apply-order ruling): every `First` entry before every `Second` one, and within a phase in agreed order. There are
/// exactly two phases: another is a seam and spec change. pe-world's `input_phase` is 0 for a hand input (`First`) and
/// 1 for anything else (`Second`), so a grab's reach is measured after its frame's hand movement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Phase {
    /// Applies first: pe-world's hand inputs. The default, so a model without phases applies in agreed order.
    #[default]
    First,
    /// Applies after every `First` entry of its frame.
    Second,
}

/// A frame's entries in apply order: a stable sort by `phase`, so within a phase they keep their agreed order, and
/// none is dropped. It is the only path by which anything applies a frame's entries: the replica's step (live, in a
/// re-simulation, in rung 1's replay and in the re-step for a root at a cut) and the harness's oracle. Void entries are
/// removed before it. Hashes (the cut, the chains, the change record) stay in agreed order, and only the state root
/// reflects this one: an author's own entries in one frame can apply out of their sequence order.
pub fn apply_order<'a>(
    entries: impl IntoIterator<Item = &'a SignedEntry>,
    phase: impl Fn(&SignedEntry) -> Phase,
) -> Vec<&'a SignedEntry> {
    let mut order: Vec<&SignedEntry> = entries.into_iter().collect();
    // Stable: `sort_unstable_by_key` could reorder the entries of one phase.
    order.sort_by_key(|e| phase(e));
    order
}

/// A saved state's tree, owning the state ([`WorldModel::own_tree`]).
pub type OwnedTree = Arc<dyn Tree + Send + Sync>;

// ---- the trait -----------------------------------------------------------------------------------------------------

/// What a world model keeps of a state for [`WorldModel::view_changed`].
pub type ViewMark = Box<dyn Any + Send + Sync>;

/// What a world model keeps of a state for [`WorldModel::physical_changed`].
pub type PhysicalMark = Arc<dyn Any + Send + Sync>;

/// What may be otherwise in a view than at a mark ([`WorldModel::view_changed`]): each list in id order, no id twice or
/// in both.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewChanged {
    /// The objects of which anything may differ.
    pub any: Vec<ObjectId>,
    /// Those of which only the place may ([`WorldModel::place_in_view`]): the most, while things fall.
    pub moved: Vec<ObjectId>,
}

/// Where an object is, how it is turned, and its scale, as [`WorldModel::view_objects`] has them.
pub type Place = (Pos, [f32; 4], [f32; 3]);

/// A state's physics as a root takes it in: the domain's `physics_global`, and the hashes of the static bodies and the groups
/// it is made of, which a root by cell counts with their objects.
#[derive(Clone, Debug, Default)]
pub struct PhysicsPart {
    pub global: Hash,
    pub statics: Option<Arc<Trie>>,
    pub groups: Option<Arc<Trie>>,
}

impl From<&pe_physics::PhysicsTree> for PhysicsPart {
    fn from(t: &pe_physics::PhysicsTree) -> PhysicsPart {
        PhysicsPart { global: Hash(t.hash()), statics: t.statics().cloned(), groups: t.groups().cloned() }
    }
}

/// Without the hashes it is made of: for a world model without a root by cell.
impl From<Hash> for PhysicsPart {
    fn from(global: Hash) -> PhysicsPart {
        PhysicsPart { global, ..PhysicsPart::default() }
    }
}

/// The leaves a write of the physics refreshed: each object's hash, `None` for one gone.
pub type CutLeaves = Vec<(ObjectId, Option<Hash>)>;

/// pe-world, as the replica drives it (replica.md 3 and 8.1). Every call is deterministic in the state and its
/// arguments.
///
/// pe-app's `FaultWorld` (pe-app src/fault.rs) forwards every method to [`crate::PeWorld`], defaulted ones included:
/// add any new method there too, or every replica pe-app builds silently takes the default.
pub trait WorldModel: Send {
    /// A saved state, for keyframes and held roots: copy-on-write (world-model.md 5.2), so cheap to take every few
    /// frames and to keep.
    type Saved: Clone + Send + Sync;

    fn domain(&self) -> DomainId;

    // the step

    /// The entry's phase within its frame ([`apply_order`]). It reads only the entry, never the state. It is part of
    /// the determinism contract, so changing it is a world-format change. The default leaves every entry `First`, so a
    /// model without phases applies its frames in agreed order.
    fn phase(_entry: &SignedEntry) -> Phase
    where
        Self: Sized,
    {
        Phase::First
    }
    /// Whether `entry` is a hand pose (pe-world's `Hand` or `BodyHand` input): what pe-app's coalescer holds back and
    /// the replica previews ([`WorldModel::preview_pose`]). Read for the re-sim frame budget's counts only (replica.md
    /// 4.4). The default says no.
    fn is_pose(_entry: &SignedEntry) -> bool
    where
        Self: Sized,
    {
        false
    }
    /// Stage 1, once per entry in apply order ([`apply_order`]): the outcome, and for an applied entry its physics
    /// effects.
    fn apply(&mut self, frame: Frame, entry: &SignedEntry) -> (Outcome, Effects);
    /// What the physics has to say before `entry` is applied: where a player's body has room (world-model.md 8.2a). `None`:
    /// nothing. The answer goes to [`Self::physics_said`], right before [`Self::apply`].
    fn asks_physics(&self, _frame: Frame, _entry: &SignedEntry) -> Option<pe_world::arrive::ArrivalAsk> {
        None
    }
    /// Which of the places it was asked for has room, if one has, for the next entry.
    fn physics_said(&mut self, _found: Option<usize>) {}
    /// The objects applying `entry` may affect directly, read from the entry and this state without applying it: its
    /// author's hand and player bodies, the objects those hands hold, and every object its payload names (re-solve
    /// step 4, L4's seeds at a masked job's base). Optional and a hint for speed, never for correctness: the replica
    /// checks each touch a step finds, and one outside the reach joins the reach (L4's growth) or makes the job whole.
    /// Bodies a hand moves by contact are not declared; the couplings bring them. The default declares nothing.
    fn declared_touches(&self, _entry: &SignedEntry) -> Vec<ObjectId> {
        Vec::new()
    }
    /// The objects whose world pose composes with one of `bodies`' (re-solve step 4, L4's nesting closure): every
    /// ancestor of each (its pose is read wherever the body's world pose is: the write-back converting the body's
    /// pose into its local transform, an entry placing or measuring it) and every descendant (whose local transform
    /// and world pose follow the body's). In any order, `bodies` themselves left out. A masked chase joins each of
    /// these it doesn't reach, every step, so no reached body's pose is composed with a parked one's K-era pose.
    /// Optional; a model that doesn't say (`None`, the default) runs every re-run job whole.
    fn nesting_of(&self, _bodies: &[ObjectId]) -> Option<Vec<ObjectId>> {
        None
    }
    /// `id` and its ancestors, nearest first (L4 (b)'s ruling C): a masked chase walks every object it tests to its
    /// owner, the first of these the physics has a body for, so a bodiless hand under a parked player body is
    /// leaf-side. Empty for an object that is gone.
    fn ancestry(&self, _id: ObjectId) -> Vec<ObjectId> {
        Vec::new()
    }
    /// Whether [`Self::ancestry`] answers (L4 (b)): a masked chase needs it, so without it a job runs whole.
    fn reports_owners(&self) -> bool {
        false
    }
    /// L4 (b): record what the next [`Self::apply`] reads (the model's read set), until [`Self::end_reads`]. False,
    /// the default, when the model can't: a masked chase then can't tell an entry's stale reads, and its job runs
    /// whole.
    fn begin_reads(&mut self) -> bool {
        false
    }
    /// Whether [`Self::begin_reads`] records (L4 (b)): a masked chase needs it, so without it a job runs whole.
    fn reports_reads(&self) -> bool {
        false
    }
    /// The reads recorded since [`Self::begin_reads`] ([`EntryReads`]); recording ends. `None`, the default, when
    /// nothing was recorded.
    fn end_reads(&mut self) -> Option<EntryReads> {
        None
    }
    /// Whether [`Effects::written`] lists every object an applied entry wrote (re-solve step 4, L4). Optional; a model
    /// that doesn't (the default) runs every re-run job whole.
    fn reports_writes(&self) -> bool {
        false
    }
    /// Claims and cooldowns expire at `frame + 1` (world-model.md 7.2). Returns what became of code commits at this
    /// frame's end (S5 v1.8's `FrameView.activations`; logic.md 6.2a), in asset order: activated, voided, or
    /// activated as the local member's prediction (option (i)).
    fn end_frame(&mut self, frame: Frame) -> Vec<Activation>;

    // the logic stages (crate::logic)

    /// Whether the world has scripts, shared or local: a row in its modules table (logic.md 6.1). A masked job doesn't
    /// cross a frame that leaves it so. A model without scripts, the default, has none.
    fn scripted(&self) -> bool {
        false
    }
    /// One logic stage of `frame` (`stage` is `LogicPrePhysics` or `LogicPostPhysics`), run by `runner` over the
    /// scripts the modules table lists (crate::logic): what they changed, as physics effects, and what they emitted.
    /// A model without scripts, the default, does nothing.
    fn logic_stage(&mut self, _frame: Frame, _stage: Stage, _runner: &mut dyn ScriptRunner) -> LogicFx {
        LogicFx::default()
    }
    /// Whether the logic stages from here on say what each script touched and read ([`LogicFx::scripts`]). It costs a step
    /// for each of a script's objects, so only a replica that reads it asks for it. No default: a wrapper that didn't pass
    /// it on would report no touches, and a re-solve would leave scripts out.
    fn report_touches(&mut self, on: bool);
    /// What others say of runs in the next logic stage, which then says what ran in it ([`LogicFx::ran`]). No default, as for
    /// [`Self::report_touches`]: without it a script that reaches out of a part of the world would stay a guess.
    fn set_elsewhere(&mut self, said: Option<std::sync::Arc<crate::logic::Elsewhere>>);
    /// The scripts of the next logic stage run as if all of the world were here, whatever is missing in this part of it: for whoever finds out by itself what they asked for that isn't, and steps the frame
    /// once more with that ([`crate::replica::again`]). No default, as for [`Self::report_touches`]: without it such a script would stay a guess.
    fn scripts_miss_nothing(&mut self);
    /// Each row of the modules table: its asset, its module (the metered bytes' hash, `author_module`) and its
    /// activation frame, for the replica's vote holds (S2 v1.7). Shared scripts only: a replica without a runner refuses
    /// to step a world that has any. A model without scripts, the default, has none.
    fn script_activations(&self) -> Vec<(AssetId, Hash, Frame)> {
        Vec::new()
    }
    /// The modules the world names, each with its source's length (S2 v1.18 `Replica::module_sources`): every modules
    /// row and every pending commit not voided, by `author_module`. A model without scripts, the default, has none.
    fn module_sources(&self) -> Vec<(Hash, u64)> {
        Vec::new()
    }

    // the author's prediction of its own code commit (logic.md 6.2a's option (i))

    /// The local member ([`crate::ReplicaConfig::local`]), whose own code commits the model predicts. Called once, when
    /// the replica is made. The default, a model without scripts, ignores it.
    fn set_local(&mut self, _local: Option<MemberKey>) {}
    /// Where a prediction that just ended started, `c`: the replica steps again from there under the rule, at once.
    /// Taken: `None` until the next prediction ends. The default never predicts.
    fn take_replay_from(&mut self) -> Option<Frame> {
        None
    }
    /// The first frame the live history ran a prediction in, `c + 1`, while it stands or its replay is pending: no
    /// keyframe or live root at or past it is a cut's, so a vote's or finalize's re-step starts from a state that
    /// never ran it (C4, F3's preview slice; @coordinator-opus), and this machine votes on the old code's
    /// state the cut's entries select, never on its preview. The default never predicts.
    fn predicted_from(&self) -> Option<Frame> {
        None
    }
    /// A late hand pose's preview (pe-world's `World::preview_pose`): the rows a step would have left at the start of
    /// `next` had `entry`, stamped `stamp` below it, been applied at its stamp. The hand it wrote, if any. The default
    /// previews nothing.
    fn preview_pose(&mut self, _stamp: Frame, _next: Frame, _entry: &SignedEntry) -> Option<ObjectId> {
        None
    }
    /// A late `Move`'s preview (pe-world's `World::preview_move`): the body's row as a step of `entry` at its stamp
    /// would have left it at the start of `next`, with the live line's last applied head kept. The body written, if
    /// any. The default previews nothing.
    fn preview_move(&mut self, _stamp: Frame, _next: Frame, _entry: &SignedEntry) -> Option<ObjectId> {
        None
    }
    /// Whether the live frame about to end is canonical: a rung-1 replay's below its cut, whose root there is the
    /// cut's entries' alone. No prediction activates in such a frame, though its entries are watched as in any live
    /// frame, so a prediction still starts and ends there (C4). Set before each live frame's end. The default never
    /// predicts.
    fn set_canonical(&mut self, _canonical: bool) {}
    /// Whether the replica is stepping off its live history (`root_of_set`'s re-step from a first difference): the
    /// model's machine state must not change there, so no prediction starts or runs in such a step. The default has
    /// no such state.
    fn set_scratch(&mut self, _scratch: bool) {}

    // what the physics reads

    /// An object's physics view: `Ok(None)` if it is not physical, and an error if it is but its body cannot be
    /// built (2.1).
    fn body(&self, id: ObjectId) -> Result<Option<BodyRow>, Unbuildable>;
    /// Every physical object, in id order: for building a physics world from scratch. Exactly the objects whose
    /// [`body`](WorldModel::body) is not `Ok(None)`.
    fn physical(&self) -> Vec<ObjectId>;
    /// A key for [`physical`](WorldModel::physical)'s result, if the model keeps one: equal keys, from any two states
    /// of any models in this process, mean equal results, and a key that differs says only that the result may have
    /// changed. With one, [`hands::sync`](crate::hands::sync) reads `physical` again, and runs its stale-body pass,
    /// only when something it depends on changed (E4). `None` (the default): every step reads and runs both.
    fn physical_key(&self) -> Option<[u64; 6]> {
        None
    }
    /// Whether `id` is one of [`physical`](WorldModel::physical)'s objects.
    fn is_physical(&self, id: ObjectId) -> bool {
        self.physical().contains(&id)
    }
    /// Its state now, to find later which objects became physical or stopped being it: cheap to take and to hold.
    /// `None`, the default, keeps nothing.
    fn physical_mark(&self) -> Option<PhysicalMark> {
        None
    }
    /// The objects whose answer to [`is_physical`](WorldModel::is_physical) can be another than in the state `mark` was
    /// taken of, whichever of the two came first. `None` if the model can't tell.
    fn physical_changed(&self, _mark: &PhysicalMark) -> Option<Vec<ObjectId>> {
        None
    }
    /// Every `Hand` row, in id order.
    fn hands(&self) -> Vec<HandRow>;
    /// The claims, in the held objects' id order.
    fn claims(&self) -> Vec<ClaimRow>;
    /// Every player body with its row, in id order (world-model.md 8.2): the replica walks each with the mover once a
    /// frame, before the hands ([`crate::players`]). A model without bodies, the default, has none.
    fn players(&self) -> Vec<PlayerRow> {
        Vec::new()
    }
    /// Where a player body that fell into the void is put back (world-model.md 8.2; [`crate::players::VOID_DEPTH`]):
    /// a function of the world's state at the frame, so every replica puts it in the same place. Asked only when a
    /// body has fallen. `None`, the default, never respawns: the body falls on.
    fn respawn_point(&self) -> Option<Pos> {
        None
    }
    fn settings(&self) -> PhysicsSettings;

    /// The world itself, whole or a part of it, for a model that has one of pe-world's.
    fn pe_world(&self) -> Option<&pe_world::World> {
        None
    }
    /// [`Self::pe_world`], to write to.
    fn pe_world_mut(&mut self) -> Option<&mut pe_world::World> {
        None
    }
    /// [`Self::pe_world`] as [`Self::save`] kept it.
    fn saved_world(saved: &Self::Saved) -> Option<&pe_world::World> {
        let _ = saved;
        None
    }

    /// [`Self::saved_world`], to change what is known of the cells in it.
    fn saved_world_mut(saved: &mut Self::Saved) -> Option<&mut pe_world::World> {
        let _ = saved;
        None
    }
    /// (Regions, step 3c) Sets the map of what is here, also in a world that was here whole.
    fn set_here(&mut self, here: pe_world::here::Here) {
        let _ = here;
    }

    /// (Regions) The world, if this machine has only a part of it ([`pe_world::here`]). `None`, the default: it has all of it,
    /// and nothing asks what is missing.
    fn part_world(&self) -> Option<&pe_world::World> {
        None
    }
    /// [`Self::part_world`], to put cells in and take them out.
    fn part_world_mut(&mut self) -> Option<&mut pe_world::World> {
        None
    }

    /// (Regions, step 3d) Whether everybody has only what is near them of this world, and states that part. `false`, the
    /// default: everybody has all of it, and signs its root.
    fn in_parts(&self) -> bool {
        false
    }

    /// (Regions, step R) Puts in what was signed as not found ([`pe_world::World::put_answer`]).
    fn put_answer(&mut self, a: &pe_world::sought::Answer) {
        let _ = a;
    }

    /// (Regions, step 3d) From here on no time runs because of `who`, who is gone.
    fn end_presence(&mut self, who: MemberKey) {
        let _ = who;
    }

    /// (Regions) The step ends: this came and went in it of what guests made, here and elsewhere, and goes into the counts
    /// ([`pe_world::World::count_in`]).
    fn count_in(&mut self, all: &[pe_world::guests::Change]) {
        let _ = all;
    }

    /// (Regions, step 3d) For those who are gone, the last frame at which it did, by what this world says of them.
    fn ends(&self) -> pe_seams::statement::Ends {
        Default::default()
    }

    /// (Regions, step 3d) What a statement of this state takes, once its root was taken ([`Self::root`]). `None`, the default:
    /// everybody has all of the world, and signs that root.
    fn part(&self) -> Option<Arc<dyn pe_seams::Part>> {
        None
    }

    /// Whether this world's players are physics-based (world-model.md 6.6, config item 9), instead of walked by the
    /// mover ([`crate::players`]). The same for a world's whole life, on every machine in it.
    fn physical_players(&self) -> bool {
        false
    }

    // what the frame view draws (S5)

    /// What the frame view draws, once per publication (S5): every object with something to draw, and (S5 v1.16, for
    /// pe-world) every other placed object but a player's body root as a marker-only entry, in id order, at
    /// its world pose and scale, with its shape, appearance, light, bounding radius, hand owner, holder and edit
    /// version. The model leaves the velocities zero and the flags empty: the replica fills the velocities from its
    /// physics and marks the local member's hands `OWN_HAND` ([`crate::ReplicaConfig::local`]). The default draws
    /// each physical body it can build at its pose with its bounding radius and nothing else, which is all a model
    /// without visuals (the mock) can say.
    fn view_objects(&self) -> Vec<ViewObject> {
        self.physical()
            .into_iter()
            .filter_map(|id| {
                let row = self.body(id).ok().flatten()?;
                Some(ViewObject {
                    id,
                    class: ObjectClass::World,
                    pos: row.pos,
                    rotation: row.rotation,
                    scale: [1.0; 3],
                    linear_velocity: [0.0; 3],
                    angular_velocity: [0.0; 3],
                    shape: None,
                    light: None,
                    sound: None,
                    drawn: None,
                    face: None,
                    file: None,
                    radius: crate::replica::bounding_radius(&row.shapes),
                    hand_of: None,
                    body_of: None,
                    held_by: None,
                    grip: None,
                    fingers: None,
                    flags: ViewFlags::default(),
                    version: None,
                })
            })
            .collect()
    }

    /// Its state now, to find later what the view must draw anew ([`Self::view_changed`]): cheap to take and to hold.
    /// `None`, the default, keeps nothing, so every view is built whole. The replica takes it before it builds the view,
    /// so what this machine fetches in between counts as changed the next time. `again` holds at least what
    /// [`Self::view_changed`] gives now for the last mark, so the new one needn't look at any other object; `None` if
    /// that isn't known.
    fn view_mark(&self, _again: Option<&[ObjectId]>) -> Option<ViewMark> {
        None
    }
    /// Every object whose entry in [`Self::view_objects`] may differ from the one at `mark`, or is only in one of the
    /// two. Always in [`ViewChanged::any`], changed or not: every hand, every player's body and its parts, and everything
    /// held, now and at `mark`. `None`, the default: any may differ.
    fn view_changed(&self, _mark: &ViewMark) -> Option<ViewChanged> {
        None
    }
    /// The place of an object that [`Self::view_objects`] has, without building the rest of its entry. `None`, the
    /// default: build it.
    fn place_in_view(&self, _id: ObjectId) -> Option<Place> {
        None
    }
    /// The entries [`Self::view_objects`] has for `ids`, which are in id order and once each. The default builds them
    /// all.
    fn view_some(&self, ids: &[ObjectId]) -> Vec<ViewObject> {
        let mut all = self.view_objects();
        all.retain(|o| ids.binary_search(&o.id).is_ok());
        all
    }

    /// The `n`th object that may have an entry in [`Self::view_objects`], counted round and round, at a cost that doesn't
    /// grow with the world: a few are looked at in each view although nothing changed them. The default gives none.
    fn view_placed(&self, _n: usize) -> Option<ObjectId> {
        None
    }

    /// The model's read-only snapshot of its live state, for [`pe_seams::Replica::world_snapshot`]: `final_frame` is
    /// the frame of the replica's last agreed cut. `None` by default, for a model without one (the mock).
    fn snapshot(&self, _final_frame: Frame) -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }

    /// A saved state's read-only snapshot, for [`pe_seams::Replica::agreed_snapshot`]. `None` by default.
    fn snapshot_of(_saved: &Self::Saved, _final_frame: Frame) -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }

    /// A saved state itself, opaque (for the trait's saved state at a cut until F6's cut retirement):
    /// `Some(Arc::new(saved.clone()))` from a model whose `Saved` is `'static`. No default, so a wrapper can't
    /// silently answer `None`: the S7 job would then send a whole state onto a base the replica does hold, and the
    /// import would miss every leaf the merge removed (@design-reviewer's M1 on fa2cab365). A wrapper forwards its
    /// inner model's.
    fn saved_any(saved: &Self::Saved) -> Option<Arc<dyn Any + Send + Sync>>;

    // what the replica writes

    /// Step 7's write-back (replica.md 3), once per frame: every body that moved, in id order, with its world pose.
    /// pe-world converts each against the frame's final world poses, parents first, so the result does not depend on
    /// the order (@world-model). Returns the bodies whose pose is out of range (world-model.md 4.3), in
    /// id order: nothing is written for them, and the rest apply.
    fn write_poses(&mut self, poses: &[(ObjectId, Pos, [f32; 4])]) -> Vec<ObjectId>;
    /// After the frame's moves, once per frame: each player body, in id order, with the dynamic body its move stood on
    /// (pe-physics `player_ground`), `None` for none. The world model remembers it for a short while, so its claim
    /// rule never lets a player claim what it stands on (world-model.md 8.1; the 2026-11-28 live test). A world
    /// without that rule (the mock) ignores it.
    fn write_grounds(&mut self, _grounds: &[(ObjectId, Option<ObjectId>)]) {}
    /// Once in each new live frame, in released games too: a few more objects, going round, where what the model keeps
    /// beside its state to find it by is compared with the state, and put right if it's wrong. How many it compared, and how
    /// many were wrong: any is a fault of the engine. It costs the same however large the world is. The default keeps nothing.
    fn check_kept(&mut self) -> (u64, u64) {
        (0, 0)
    }
    /// Repairs out-of-limit transforms that trusted code wrote, and returns how many: nonzero is a fault (3.1).
    fn maintain_transforms(&mut self) -> u32;
    /// At a cut frame, before the root: every bound body's `BodyState`, and the domain's `physics_global`. It replaces
    /// every `BodyState` row: a body missing from `rows` has none afterwards. The root of a `save()` taken right after
    /// it, once restored, is the root taken then (rung 1 checks `Cv` that way).
    fn write_physics(&mut self, rows: &[(ObjectId, BodyStateRow)], physics: &PhysicsPart);
    /// The same rows as [`WorldModel::write_physics`] writes, from those of `last`, a state it was called for: `rows` are the
    /// objects whose row may be another since, `None` for no row. What it doesn't name isn't looked at, but for a few rows
    /// compared with `bodies`, going round. `false` if one was wrong, now or in an earlier check: [`WorldModel::write_physics`]
    /// has to write them all. For a root taken off the live line: it refreshes no stored leaf hash.
    #[must_use]
    fn write_physics_since(
        &mut self,
        last: &Self::Saved,
        rows: &[(ObjectId, Option<BodyStateRow>)],
        physics: &PhysicsPart,
        bodies: &dyn SavedBodies,
    ) -> bool;
    /// How much of what roots keep from one to the next was compared with what it stands for since this was last asked, in
    /// this world and every copy of it, and how much of that was wrong (a fault; nothing is kept from then on).
    fn take_kept_check(&self) -> (u64, u64);
    /// At cut `at` where no root is taken: [`WorldModel::write_physics`]'s rows but for their digests, which stay as they
    /// were, as `physics_global` does. What a script reads of a body is written, and the same bodies have a row. A `save()`
    /// carries that it was done ([`WorldModel::motion_at`]). A model without scripts, the default, needs none.
    fn write_motion(&mut self, _rows: &[(ObjectId, BodyStateRow)], _at: Frame) {}
    /// [`WorldModel::write_motion`] where only these objects may have another row than they hold, `None` for no row.
    fn write_motion_of(&mut self, _rows: &[(ObjectId, Option<BodyStateRow>)], _at: Frame) {}
    /// Whether the rows are those `write_motion` would write from `rows` (the check of `write_motion_of`).
    fn motion_is(&self, _rows: &[(ObjectId, BodyStateRow)]) -> bool {
        true
    }
    /// Whether `id`'s row is the one `write_motion_of` would write from `row`.
    fn motion_row_is(&self, _id: ObjectId, _row: Option<BodyStateRow>) -> bool {
        true
    }
    /// The first `most` objects after `after` (from the first with `None`) that have such a row, in id order.
    fn motion_rows_after(&self, _after: Option<ObjectId>, _most: usize) -> Vec<ObjectId> {
        Vec::new()
    }
    /// The cut of the last [`WorldModel::write_motion`] or [`WorldModel::write_motion_of`] on this state's history.
    fn motion_at(&self) -> Option<Frame> {
        None
    }
    /// What the body rows were written from, as [`WorldModel::note_rows`] left it. Every write of them takes the note away,
    /// a `save()` carries it.
    fn rows_of(&self) -> Option<&RowsOf> {
        None
    }
    /// Notes what the body rows were written from.
    fn note_rows(&mut self, _of: Option<RowsOf>) {}
    /// How often something an edit made took the place of something here with the same id (world-model.md 2.1), in every copy and re-run
    /// together. No honest edit does that, so anything but 0 is somebody's trick or a fault of ours.
    fn pushed_out(&self) -> u64 {
        0
    }
    /// The objects that came back since the last write of the body rows and have none until the next cut, whether or not the
    /// physics noticed. Every write of the rows empties it, a `save()` carries it.
    fn brought_back(&self) -> Arc<BTreeSet<ObjectId>> {
        Arc::default()
    }
    /// Puts [`WorldModel::brought_back`] as it was, after a write of the rows of a cut before those came back.
    fn note_brought_back(&mut self, _ids: Arc<BTreeSet<ObjectId>>) {}
    /// Takes that note away from a saved state unless `keep` says otherwise.
    fn forget_rows_of(_saved: &mut Self::Saved, _keep: &dyn Fn(&RowsOf) -> bool)
    where
        Self: Sized,
    {
    }

    // state

    /// The root of the current state; at a cut frame, after `write_physics`.
    fn root(&self) -> Hash;
    /// [`Self::root`] with nothing taken from an earlier root's making: the same value, for a check on what is kept.
    fn root_anew(&self) -> Hash;
    /// The objects whose leaves the last `write_physics` refreshed, each with its leaf hash then (`None`: gone), in id
    /// order, taken once: every object written since the refresh before it (re-solve step 4, L4's live leaf log).
    /// Shared, as a clone of this world may hold it too: who only lets it go copies nothing, however many it names.
    /// Optional with [`Self::root_with`]: `None` (the default) runs every re-run job whole.
    fn take_cut_leaves(&mut self) -> Option<Arc<CutLeaves>> {
        None
    }
    /// Whether the root goes by cell. Then [`Self::root_with`] has none: a leaf alone doesn't say which thing and cell its
    /// object is in, and both can be others in the replaced history.
    fn goes_by_cell(&self) -> bool {
        false
    }
    /// [`Self::root`] with `leaves`' objects' leaf hashes given (`None`: absent), in id order, and `rows`' table rows
    /// given (`None`: absent; every other row this state's): a masked job's root, whose unreached objects' leaves and
    /// object-keyed table rows are the replaced history's (L4, and L4 (b)'s ruling E). Optional; `None` (the default)
    /// runs every re-run job whole.
    fn root_with(&self, _leaves: &[(ObjectId, Option<Hash>)], _rows: &[TableRowRec]) -> Option<Hash> {
        None
    }
    /// Every object's leaf hash in `saved`, in id order (L4: a masked job compares its base's with the live history's
    /// at K, and reads unreached leaves from the live history's). Optional with [`Self::root_with`].
    fn leaves_of(_saved: &Self::Saved) -> Option<Vec<(ObjectId, Hash)>> {
        None
    }
    /// `ids`' objects become `from`'s, each as `from` holds it or gone (L4: a masked job's unreached objects at P0,
    /// from the live history's keyframe there); nothing else changes. Optional with [`Self::root_with`]: false (the
    /// default, or a refusal) and nothing changed.
    fn copy_objects_from(&mut self, _from: &Self::Saved, _ids: &[ObjectId]) -> bool {
        false
    }
    /// The table rows keyed by `ids` become `from`'s (L4 (b), ruling E: a table row keyed by a leaf-side object is
    /// that object's state, taken with its record at the handover and at a join's refresh). False, the default, and
    /// nothing changed: a model without it runs masked jobs whole.
    fn copy_table_rows_from(&mut self, _from: &Self::Saved, _ids: &[ObjectId]) -> bool {
        false
    }
    /// L4 (b), ruling E: a cut's take of the object-keyed table rows, at cut `at`: the rows that differ from the
    /// state's cut base (the take before it in this state's history), and that base, named by its frame and take id;
    /// the rows now become the base. The root log's record carries them. `None`, the default: the model can't say,
    /// and a masked job that needs the record runs whole.
    fn take_cut_rows(&mut self, _at: Frame) -> Option<CutRowsRec> {
        None
    }
    /// `saved`'s cut base (its last take), with every object-keyed row in it: a masked job's seed, read on the live
    /// history's world at K. `None`: no take yet, or the model can't say.
    fn cut_base_rows_of(_saved: &Self::Saved) -> Option<BaseRowsRec> {
        None
    }
    /// Every object-keyed table row of `saved`, in table and key order (a full listing). `None`, the default: the
    /// model can't say.
    fn object_rows_of(_saved: &Self::Saved) -> Option<Vec<TableRowRec>> {
        None
    }
    /// Whether [`Self::written_since`] answers (L4's default-on piece 3): a masked chase needs it, so without it, the
    /// default, a job runs whole (`model_reports_no_non_entry_writes`).
    fn reports_non_entry_writes(&self) -> bool {
        false
    }
    /// The objects written since `before`, a save of this world taken earlier in the same frame, with no hash refresh
    /// between (L4's default-on piece 3, @engine-architect's ruling (c)): every object touched since that wasn't
    /// touched since the last refresh at `before`; of those touched at `before` already, the ones `check` names whose
    /// record differs now by its bytes (existence, `Node`, every row; not row versions); and the object of every
    /// object-keyed table row that differs. In id order. With every hash stale at `before` or now (a restore), there is
    /// no touch set to diff, and every object `check` names is compared. `None`, the default, when the model can't
    /// tell.
    fn written_since(&self, _before: &Self::Saved, _check: &dyn Fn(ObjectId) -> bool) -> Option<Vec<ObjectId>> {
        None
    }
    /// What this world wrote to `id`'s record since `before` that differs from `other`'s (L4's default-on piece 3,
    /// [`crate::ReplicaConfig::masked_check`]'s guard): each part that differs from `other` and changed since
    /// `before`, as `exists`, `Node`, `<Component>.<field>` (`<Component>.row` without a description), and `table
    /// <index> tag <byte>` for an object-keyed table row keyed by it (`tag -` for a key that is the id alone); and
    /// `world pose` when a `Transform` is among them and `id`'s world transform differs from `other`'s. Empty when
    /// nothing such differs, and, the default, when the model can't tell.
    fn record_diff(&self, _before: &Self::Saved, _other: &Self::Saved, _id: ObjectId) -> Vec<String> {
        Vec::new()
    }
    /// Every object, in id order (L4 (b): a masked copy lists its leaf-side objects at each cut). Empty, the default.
    fn object_ids(&self) -> Vec<ObjectId> {
        Vec::new()
    }
    /// [`Self::object_ids`] and [`Self::ancestry`] of a saved world (the handover's P0 world, walked in its own tree).
    fn objects_in(_saved: &Self::Saved) -> Vec<ObjectId> {
        Vec::new()
    }
    fn ancestry_in(_saved: &Self::Saved, _id: ObjectId) -> Vec<ObjectId> {
        Vec::new()
    }
    fn save(&self) -> Self::Saved;
    fn restore(&mut self, saved: &Self::Saved);
    /// The S2 tree calls on a saved root.
    fn tree<'a>(&'a self, saved: &'a Self::Saved) -> Box<dyn Tree + 'a>;
    /// [`Self::tree`], owning the state it reads. Building one goes over the whole world, so a state that is served
    /// keeps its own.
    fn own_tree(&self, saved: Self::Saved) -> OwnedTree;
    /// The state with no objects, no rows and empty world tables. Not genesis, which would bring the registry and the
    /// settings along. It is only ever an import base, for an import from empty (a joiner, or a replica that answered
    /// `Damaged` at the cut), never a state to step from (@world-model).
    fn empty(&self) -> Self::Saved;
    /// Rung 2's and a joiner's world-model part: `saved` patched from records, each checked against
    /// `import.target_root` before anything is applied (`BadProof`), with every leaf in `import.absent` removed. The
    /// patched state is the state at the cut's frame. It refuses a bound body that comes in a record, or that
    /// `absent` removes, without the physics image (`NeedsPhysicsImage`): either changes the physics. It refuses an
    /// image whose `global` is not the cut's `physics_global` record (`PhysicsCheck`; @world-model).
    fn import(&self, saved: &Self::Saved, import: &pe_seams::CutImport) -> Result<Self::Saved, ImportError>;
    /// (Regions, step 2) A world of a part of the records, each checked as in [`WorldModel::import`]; or the objects that
    /// have to come first, since some of these hang below them. It is one to step, never to sign: its own records aren't all
    /// as they came. The default has none.
    fn import_part(&self, import: &pe_seams::CutImport) -> Result<Result<Self::Saved, Vec<ObjectId>>, ImportError> {
        let _ = import;
        Err(ImportError::NotKept)
    }
    /// (Regions) A world made of what every part has ([`pe_world::World::common_bytes`]), with every place missing. The default has
    /// none.
    fn start(&self, common: &[u8]) -> Result<Self::Saved, ImportError> {
        let _ = common;
        Err(ImportError::NotKept)
    }
    /// After [`WorldModel::restore`] of such a part: the bodies whose hash is in a record here and that `physics` doesn't have,
    /// or `PhysicsCheck` if it has another in the place of one.
    fn bodies_to_come(&self, physics: &PhysicsPart) -> Result<Vec<ObjectId>, ImportError> {
        let _ = physics;
        Ok(Vec::new())
    }
    /// Whether there is such an object here. The default says so of all: asked only of a part.
    fn exists(&self, id: ObjectId) -> bool {
        let _ = id;
        true
    }
}

/// What one applied entry read (re-solve step 4, L4 (b); [`WorldModel::end_reads`]), for a masked chase: in its copy, a
/// leaf-sourced (parked) object's physics-written records are the replaced history's at K, so an entry that read one
/// may come out otherwise than in the new history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EntryReads {
    /// The objects one of whose records it read that are not on the model's list of records only entries write (any
    /// record a physics step or a frame's end writes or derives, and any the model doesn't know: fail-closed), in id
    /// order.
    pub stale: Vec<ObjectId>,
    /// Every object any record it read is keyed by, in id order.
    pub keyed: Vec<ObjectId>,
    /// The records keyed by no object it read.
    pub tables: Vec<TableRead>,
    /// The objects whose records it wrote itself, in id order, not the subtrees that move with them (whose records
    /// don't change), with the bodies its pushes, throws and grabs act on. `None` when the model can't say (a
    /// protocol entry): the exemption test then fails.
    pub wrote: Option<Vec<ObjectId>>,
}

/// A record keyed by no object that an entry read ([`EntryReads::tables`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TableRead {
    /// A member's role (the governance table's row).
    Member(pe_seams::MemberKey),
    /// A member's push window.
    Push(pe_seams::MemberKey),
    /// Any other: a module, a whole component's field mode, a registered component.
    Other,
}

/// A table row keyed by an object (re-solve step 4, L4 (b), ruling E), as a root's table hash consumes it: the table,
/// the row's full key and value bytes (`None`: the row is gone), and the object its key names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRowRec {
    pub object: ObjectId,
    pub table: u8,
    pub key: Vec<u8>,
    pub value: Option<Vec<u8>>,
}

impl TableRowRec {
    /// Its charged size in bytes.
    pub fn bytes(&self) -> usize {
        16 + 1 + 16 + self.key.len() + self.value.as_ref().map_or(0, Vec::len)
    }
}

/// What a cut's table rows ([`TableRowRec`]) are a delta from (L4 (b), ruling E).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowsBaseRec {
    /// Nothing: the rows are every object-keyed row (a fresh or imported state's first take, or a listing).
    Full,
    /// The take `take` at cut `frame`. A frame alone doesn't name a take: a rollback takes at the same cut frames
    /// again, with other state (@fable-reviewer).
    Since { frame: Frame, take: u64 },
    /// The model gave no rows: a job reading this record runs whole.
    Unknown,
}

/// A cut's take ([`WorldModel::take_cut_rows`]): its id, its base, and the rows that differ from the base (a removed
/// row as `None`), in table and key order. A record the replica makes itself (a masked copy's, a job's derived owed
/// cut) is no take (`take` `None`), so nothing names it as a base (@fable-reviewer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CutRowsRec {
    pub take: Option<u64>,
    pub base: RowsBaseRec,
    pub rows: Vec<TableRowRec>,
}

/// A state's cut base ([`WorldModel::cut_base_rows_of`]): the take's frame and id, and every object-keyed row in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseRowsRec {
    pub frame: Frame,
    pub take: u64,
    pub rows: Vec<TableRowRec>,
}
