//! [`PhysicsWorld`]: one Box3D world, its bodies bound to sim objects, and its joints.

use std::collections::BTreeMap;

use box3d_rust::body::{
    body_apply_angular_impulse, body_apply_force, body_apply_force_to_center, body_apply_linear_impulse,
    body_apply_linear_impulse_to_center, body_apply_torque, body_get_angular_velocity, body_get_contact_capacity,
    body_get_contact_data, body_get_linear_velocity, body_get_local_center, body_get_mass, body_get_shape_count,
    body_get_shapes, body_get_transform, body_get_type, body_is_awake, body_is_valid, body_reset_history,
    body_set_angular_velocity, body_set_awake, body_set_linear_velocity, body_set_max_contact_force,
    body_set_target_transform, body_set_transform, create_body, destroy_body,
};
use box3d_rust::core::get_length_units_per_meter;
use box3d_rust::distance::{DistanceInput, SimplexCache, make_proxy, shape_distance};
use box3d_rust::geometry::{Capsule, ShapeType, Sphere, compute_capsule_mass, compute_sphere_mass};
use box3d_rust::hull::{HullData, compute_hull_mass, create_hull, get_hull_points, make_box_hull};
use box3d_rust::id::{BodyId, JointId, ShapeId};
use box3d_rust::joint::{
    JointType, create_distance_joint, create_filter_joint, create_motor_joint, create_spherical_joint,
    create_weld_joint, destroy_joint, joint_get_body_a, joint_get_body_b, joint_get_local_frame_a,
    joint_get_local_frame_b, joint_set_local_frame_a, joint_wake_bodies, motor_joint_get_max_spring_force,
    motor_joint_set_angular_velocity, motor_joint_set_carry, motor_joint_set_linear_velocity,
};
use box3d_rust::math_functions::{
    Pos, Quat, TRANSFORM_IDENTITY, Transform as BoxTransform, VEC3_ZERO, Vec3, WorldTransform as BoxWorldTransform,
    add, inv_mul_quat, inv_rotate_vector, is_normalized_quat, mul, mul_quat, mul_sv, offset_pos, rotate_vector, sub,
    sub_pos, transform_world_point,
};
use box3d_rust::recording::hash_world_state;
use box3d_rust::shape::{
    create_capsule_shape, create_hull_shape, create_mesh_shape, create_sphere_shape, shape_get_body, shape_get_capsule,
    shape_get_hull, shape_get_mesh, shape_get_name, shape_get_sphere, shape_get_type, shape_is_valid,
};
use box3d_rust::solver::make_soft;
use box3d_rust::types::{
    BodyType, default_body_def, default_distance_joint_def, default_filter_joint_def, default_motor_joint_def,
    default_query_filter, default_shape_def, default_spherical_joint_def, default_weld_joint_def,
};
use box3d_rust::world::{
    World, world_cast_mover, world_get_awake_body_count, world_set_worker_count, world_take_workers,
};
use pe_core::ids::ObjectId;
use pe_sim::{SimStore, Transform, WorldTransform};

use crate::config::PhysicsConfig;
use crate::desc::limits::{MAX_DAMPING, MAX_PUSH, MAX_SIZE, MAX_SPEED};
use crate::desc::{BodyDesc, BodyKind, Geometry, ShapeDesc, bounded, position, unit_quat};
use crate::error::PhysicsError;

pub(crate) fn vec3(v: [f32; 3]) -> Vec3 {
    Vec3 { x: v[0], y: v[1], z: v[2] }
}

/// Box3D's `Pos` is `f32` unless the fork's `double-precision` feature is on; the engine API is
/// `f64` either way.
pub(crate) fn pos(v: [f64; 3]) -> Pos {
    Pos { x: v[0] as _, y: v[1] as _, z: v[2] as _ }
}

/// [`pos`] the other way. The cast is the identity in the fork's default double-precision mode.
#[allow(clippy::unnecessary_cast)]
pub(crate) fn from_pos(p: Pos) -> [f64; 3] {
    [p.x as f64, p.y as f64, p.z as f64]
}

/// A pose's position bounded and its rotation exactly as given, which must be unit length as
/// Box3D judges it (`is_normalized_quat`): the exact setters never renormalize.
fn exact_rotation(pose: &Pose) -> Result<Quat, PhysicsError> {
    position(&pose.position, "pose position")?;
    let q = quat(pose.rotation);
    if !pose.rotation.iter().all(|c| c.is_finite()) || !is_normalized_quat(q) {
        return Err(PhysicsError::InvalidValue("pose rotation is not unit length"));
    }
    Ok(q)
}

fn quat(q: [f32; 4]) -> Quat {
    Quat { v: Vec3 { x: q[0], y: q[1], z: q[2] }, s: q[3] }
}

/// A body's pose, in the physics world's frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub position: [f64; 3],
    /// Unit quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
}

/// One player's push on an object, applied at the start of a frame (design 7: interactions
/// become forces, impulses or joints). Vectors are in the physics world's frame, bounded by
/// [`crate::limits::MAX_PUSH`]; points by [`crate::limits::MAX_POSITION`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Push {
    /// A linear impulse (N s) through the centre of mass.
    Impulse([f32; 3]),
    /// A linear impulse at a world point; also changes the spin.
    ImpulseAt { impulse: [f32; 3], point: [f64; 3] },
    /// An angular impulse (N m s).
    AngularImpulse([f32; 3]),
    /// A force (N) through the centre of mass, for this frame's step only.
    Force([f32; 3]),
    /// A force at a world point, for this frame's step only.
    ForceAt { force: [f32; 3], point: [f64; 3] },
    /// A torque (N m), for this frame's step only.
    Torque([f32; 3]),
}

/// Engine handle of a joint, chosen by the caller from deterministic state (for example the id
/// of the interaction that made it), like an [`ObjectId`]. The joint table is part of the
/// physics state, so a rollback restores it with the world: after a rollback a key names
/// whatever joint the restored state has under it, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JointKey(pub u64);

/// Which [`JointDesc`] a joint was made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum JointKind {
    Spherical = 0,
    Weld = 1,
    Distance = 2,
    Grab = 3,
    /// A physics-based player's legs, made by [`PhysicsWorld::drive_player`] and never from a [`JointDesc`].
    Leg = 4,
    /// Two bodies that never touch each other ([`JointDesc::Apart`]).
    Apart = 5,
}

impl JointKind {
    /// The Box3D joint type a joint of this kind is made as.
    pub(crate) fn box3d_type(self) -> JointType {
        match self {
            JointKind::Spherical => JointType::Spherical,
            JointKind::Weld => JointType::Weld,
            JointKind::Distance => JointType::Distance,
            JointKind::Grab => JointType::Motor,
            JointKind::Leg => JointType::Leg,
            JointKind::Apart => JointType::Filter,
        }
    }

    pub(crate) fn from_u8(v: u8) -> Option<JointKind> {
        Some(match v {
            0 => JointKind::Spherical,
            1 => JointKind::Weld,
            2 => JointKind::Distance,
            3 => JointKind::Grab,
            4 => JointKind::Leg,
            5 => JointKind::Apart,
            _ => return None,
        })
    }
}

/// A grab's spring: it pulls `b`'s anchor towards `a`'s (linear and angular, same hertz), so a
/// held object follows the hand instead of drifting from it. `hertz = 0` turns it off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GrabSpring {
    pub hertz: f32,
    pub damping_ratio: f32,
    pub max_force: f32,
    pub max_torque: f32,
}

/// How far from its place a grab's spring may see its object in one step ([`PhysicsWorld::step_holding`]), m.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HoldReach {
    /// The most error the spring sees.
    pub reach: f32,
    /// The upward part of the error (against gravity, which holds the object up) the spring keeps seeing, up to this
    /// much, where `reach` would cut it: its support.
    pub support: f32,
}

/// A joint between two bound objects (or one object and the world, `b = None`). Anchors are
/// in each body's local frame. The two ends must be different bodies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum JointDesc {
    /// Ball and socket: the anchors stay together.
    Spherical { a: ObjectId, b: Option<ObjectId>, anchor_a: [f32; 3], anchor_b: [f32; 3] },
    /// The two frames stay fixed relative to each other.
    Weld { a: ObjectId, b: Option<ObjectId>, anchor_a: [f32; 3], anchor_b: [f32; 3] },
    /// The anchors stay `length` apart.
    Distance { a: ObjectId, b: Option<ObjectId>, anchor_a: [f32; 3], anchor_b: [f32; 3], length: f32 },
    /// A grab, like a hand holding an object (D72 grabs): drives `b`'s velocity towards `a`'s
    /// plus a target velocity, with force caps, and optionally springs `anchor_b` towards
    /// `anchor_a` and `b`'s rotation towards the rotation relative to `a` it had when the joint was
    /// made (the spring's `max_torque`). `a = None` uses a static world anchor.
    Grab {
        a: Option<ObjectId>,
        b: ObjectId,
        anchor_a: [f32; 3],
        anchor_b: [f32; 3],
        max_force: f32,
        max_torque: f32,
        spring: Option<GrabSpring>,
    },
    /// No force at all: while it is there, `a` and `b` never touch, as the ends of any joint here don't.
    Apart { a: ObjectId, b: ObjectId },
}

/// A hold by a hand on a physics-based player's body, for one step ([`PhysicsWorld::step_carrying`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carried {
    /// The hold, from [`PhysicsWorld::add_hold`].
    pub hold: JointKey,
    /// The body of the hand it was made for: where the object's place is, and how it moves.
    pub hand: ObjectId,
}

/// A hand body that goes with a physics-based player's body ([`PhysicsWorld::step_carrying`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rider {
    pub hand: ObjectId,
    pub player: ObjectId,
}

/// The joints by key, read as that map, and the keys of each kind.
#[derive(Default)]
pub(crate) struct JointTable {
    map: BTreeMap<JointKey, JointEntry>,
    by_kind: std::collections::BTreeSet<(u8, JointKey)>,
}

impl std::ops::Deref for JointTable {
    type Target = BTreeMap<JointKey, JointEntry>;
    fn deref(&self) -> &BTreeMap<JointKey, JointEntry> {
        &self.map
    }
}

impl FromIterator<(JointKey, JointEntry)> for JointTable {
    fn from_iter<I: IntoIterator<Item = (JointKey, JointEntry)>>(joints: I) -> JointTable {
        let map: BTreeMap<_, _> = joints.into_iter().collect();
        let by_kind = map.iter().map(|(&k, j)| (j.kind as u8, k)).collect();
        JointTable { map, by_kind }
    }
}

impl JointTable {
    pub(crate) fn insert(&mut self, key: JointKey, joint: JointEntry) {
        self.remove(&key);
        self.by_kind.insert((joint.kind as u8, key));
        self.map.insert(key, joint);
    }

    pub(crate) fn remove(&mut self, key: &JointKey) -> Option<JointEntry> {
        let joint = self.map.remove(key)?;
        self.by_kind.remove(&(joint.kind as u8, *key));
        Some(joint)
    }

    /// The keys of `kind`, in order. Costs them, not the others.
    fn of_kind(&self, kind: JointKind) -> impl Iterator<Item = JointKey> + '_ {
        let kind = kind as u8;
        self.by_kind.range((kind, JointKey(0))..=(kind, JointKey(u64::MAX))).map(|&(_, k)| k)
    }
}

/// A joint in the table: its Box3D id and its kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct JointEntry {
    pub(crate) id: JointId,
    pub(crate) kind: JointKind,
}

/// A hard contact in the latest step, for impact sounds and never for play: Box3D's contact hit event, two shapes that
/// approached along their normal at the world's hit threshold (1 m/s) or faster and took a normal impulse
/// ([`PhysicsWorld::hits`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    /// The two bodies' objects, in Box3D's order for the contact.
    pub a: ObjectId,
    pub b: ObjectId,
    /// Each shape's place in its body's [`BodyDesc::shapes`], for its material.
    pub shape_a: u32,
    pub shape_b: u32,
    /// Where they met, in the physics world's frame, and the normal from `a` to `b`.
    pub point: [f64; 3],
    pub normal: [f32; 3],
    /// How fast they approached along the normal, m/s.
    pub speed: f32,
}

/// A Box3D world whose bodies belong to sim objects.
///
/// * Bodies are created and destroyed only through this type, keyed by [`ObjectId`]. The
///   binding table is sorted by id, so every iteration over it is in the same order on every
///   peer.
/// * [`PhysicsWorld::raw`] exposes the Box3D world read-only. `raw_mut` (feature `raw`, for test
///   scenes and tools only) can break every invariant here: bodies created through it are not
///   bound, and settings or callbacks changed through it are not carried by images.
/// * Length units are process-wide in Box3D (`set_length_units_per_meter`), so every world in a
///   process shares them; the engine uses metres, and refuses to create or step a world
///   otherwise.
/// * A restore that fails after it has started writing poisons the world: every call that
///   reads or changes the simulation is refused until a good image is restored.
pub struct PhysicsWorld {
    pub(crate) world: World,
    pub(crate) config: PhysicsConfig,
    pub(crate) bodies: BTreeMap<ObjectId, BodyId>,
    /// The bodies' objects by Box3D body index ([`BodyId::index1`]), for [`PhysicsWorld::hits`]: `bodies` the other
    /// way, kept where it changes.
    pub(crate) objects: crate::slots::Slots,
    pub(crate) joints: JointTable,
    /// The static body grabs with no `a` attach to (created on first use).
    pub(crate) anchor: Option<BodyId>,
    /// The bodies whose contacts push with at most a force, N ([`PhysicsWorld::set_contact_cap`]): a setting, like a
    /// kinematic target, in no image or hash.
    pub(crate) contact_caps: BTreeMap<ObjectId, f32>,
    /// The players' states ([`PhysicsWorld::move_player`]), by object; each is also a bound body.
    pub(crate) players: BTreeMap<ObjectId, crate::player::PlayerState>,
    /// The dynamic body each player's latest move stood on ([`PhysicsWorld::player_ground`]): a report of that move,
    /// in no image or hash, like [`PhysicsWorld::hits`].
    pub(crate) grounds: BTreeMap<ObjectId, ObjectId>,
    pub(crate) images: crate::image::ImageRegistry,
    pub(crate) poisoned: bool,
    /// The coupling log when on ([`PhysicsWorld::set_couplings`]): what changed since it was last read. Not in any
    /// image.
    pub(crate) couplings: Option<crate::coupling::Couplings>,
    /// Where steps and moves looked since it was last read, when on ([`PhysicsWorld::set_looking`]). In no image.
    pub(crate) looked: Option<crate::looked::Looked>,
    /// Whom each object still waits for, when on ([`PhysicsWorld::set_waits`]). In every saved state, in no hash.
    pub(crate) waits: Option<Box<crate::waits::Waits>>,
    /// What stood still and went on since it was last asked for ([`PhysicsWorld::went_on`]). In no image.
    pub(crate) went_on: Vec<Vec<ObjectId>>,
    /// The coupling log's last saved state, shared by saves while the log hasn't changed (L4's (a)).
    pub(crate) coupling_cache: Option<std::sync::Arc<crate::coupling::CouplingState>>,
    /// Restores that seeded the coupling log afresh ([`PhysicsWorld::coupling_reseeds`]).
    pub(crate) coupling_reseeds: u64,
    /// The bodies [`Self::remove_body`] destroyed while the proxy-move log is on, since the last `take_moves` (its
    /// removal rows; L4's ghost lifetimes).
    pub(crate) gone_moves: Vec<ObjectId>,
    /// Each Box3D body slot's object, for the bodies generation it was built at (the coupling snapshot's names).
    pub(crate) slot_objects: (u64, std::sync::Arc<Vec<Option<ObjectId>>>),
    /// The coupling log's snapshot and put-back costs ([`PhysicsWorld::coupling_costs`]).
    pub(crate) coupling_costs: crate::coupling::CouplingCosts,
    /// A new generation ([`fresh_gen`]) whenever the bound bodies or the players may have changed
    /// ([`PhysicsWorld::bodies_gen`]).
    pub(crate) bodies_gen: u64,
    /// The bodies' generation of the grouped image last restored, and this world's right after it.
    pub(crate) restored_gen: (u64, u64),
    /// The latest generations and what each added ([`PhysicsWorld::bodies_added_since`]).
    added: Added,
    /// The bodies written at the API since the last [`PhysicsWorld::take_written`] (E10's copy-on-write keyframes).
    /// Local, in no image.
    pub(crate) written: crate::grouped::Written,
    /// What the marks are relative to: the groups' images when their members' marks were
    /// last taken ([`crate::grouped`]'s module docs). Local, in no image.
    pub(crate) marks_ref: crate::grouped::MarksRef,
    /// Where its saved states keep the last hash tree made of one of them ([`GroupedImage::physics_tree`]). Local.
    ///
    /// [`GroupedImage::physics_tree`]: crate::GroupedImage::physics_tree
    pub(crate) last_tree: crate::groups_digest::LastTree,
    /// What the last restore of a grouped keyframe left in place ([`Self::last_restore`]). Local.
    pub(crate) last_restore: crate::grouped::RestoreCounts,
    /// Grouped saves refused for not holding each body once ([`crate::RestingCheck::refused_saves`]). Local.
    pub(crate) refused_saves: u32,
    /// This world's identity for the marks an image carries ([`crate::grouped::Marks`]): a fresh generation. Local.
    pub(crate) world_gen: u64,
    /// A new generation ([`fresh_gen`]) whenever a static body may have been added or removed (statics can't move):
    /// a grouped image is reassembled only onto the statics it was saved with. Local, in no image.
    pub(crate) statics_gen: u64,
    /// Bodies added (players included) while bodies were parked, since the last park ([`Self::added_while_parked`]).
    /// Local, in no image.
    pub(crate) parked_adds: u64,
    /// The thread that built this world was in another floating-point mode ([`PhysicsWorld::take_mode_reset`]).
    mode_reset: bool,
}

/// The latest generations of the bound bodies ([`PhysicsWorld::bodies_changed`]).
#[derive(Default)]
struct Added {
    /// What every generation after this one added is in `rows`.
    from: u64,
    /// Each generation with an object it added; one that added none has one row. In order.
    rows: std::collections::VecDeque<(u64, Option<ObjectId>)>,
}

/// The most rows [`Added`] keeps.
const ADDED_KEPT: usize = 4096;

/// What the static anchor (grabs and joints with no other end) is called where a saved state names the statics: it has no
/// object. Object ids are hashes, and none is this one.
pub(crate) const ANCHOR: ObjectId = ObjectId::from_u128(u128::MAX);

/// The source of [`PhysicsWorld::bodies_gen`]'s values: each is handed out once in the process.
static NEXT_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A generation no world has had.
pub(crate) fn fresh_gen() -> u64 {
    NEXT_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The fork's worker-count limit.
const MAX_WORKERS: i32 = 32;

/// A shape as a capsule for [`PhysicsWorld::static_in_way`], in its body's frame: its two centres and its radius. A
/// sphere or capsule is itself; a hull is the smallest capsule about its centre, along the longest side of its
/// bounding box, that holds every one of its points (@coordinator-opus: it errs towards a held object
/// not being carried, the side the wall ruling chose, so a hull passing close by a wall's edge may be held back).
/// `None` for shapes pe-physics never makes.
fn mover_of(world: &World, shape: ShapeId) -> Option<(Vec3, Vec3, f32)> {
    match shape_get_type(world, shape) {
        ShapeType::Sphere => {
            let s = shape_get_sphere(world, shape);
            Some((s.center, s.center, s.radius))
        }
        ShapeType::Capsule => {
            let c = shape_get_capsule(world, shape);
            Some((c.center1, c.center2, c.radius))
        }
        ShapeType::Hull => {
            let hull = shape_get_hull(world, shape)?;
            capsule_around(hull.center, hull.aabb.lower_bound, hull.aabb.upper_bound, get_hull_points(hull))
        }
        // A mesh as a hull: the capsule around its scaled vertices, about the centre of their box (world-model.md
        // 3.2, "holding"). Every vertex Box3D keeps counts, used by a triangle or not, which only widens it.
        ShapeType::Mesh => {
            let (data, scale) = shape_get_mesh(world, shape)?;
            let points: Vec<Vec3> = data.vertices.iter().map(|&p| mul(scale, p)).collect();
            let first = *points.first()?;
            let (mut lo, mut hi) = (first, first);
            for p in &points {
                lo = Vec3 { x: lo.x.min(p.x), y: lo.y.min(p.y), z: lo.z.min(p.z) };
                hi = Vec3 { x: hi.x.max(p.x), y: hi.y.max(p.y), z: hi.z.max(p.z) };
            }
            let c = Vec3 { x: 0.5 * (lo.x + hi.x), y: 0.5 * (lo.y + hi.y), z: 0.5 * (lo.z + hi.z) };
            capsule_around(c, lo, hi, &points)
        }
        _ => None,
    }
}

/// The smallest capsule about `c`, along the longest side of the box `lo`..`hi`, that holds every one of `points`.
fn capsule_around(c: Vec3, lo: Vec3, hi: Vec3, points: &[Vec3]) -> Option<(Vec3, Vec3, f32)> {
    let half = [0.5 * (hi.x - lo.x), 0.5 * (hi.y - lo.y), 0.5 * (hi.z - lo.z)];
    let axis = (1..3).fold(0, |a, i| if half[i] > half[a] { i } else { a });
    // Each point's place along the axis from the centre, and its distance from the axis.
    let parts: Vec<(f32, f32)> = points
        .iter()
        .map(|p| {
            let d = [p.x - c.x, p.y - c.y, p.z - c.z];
            let off: f32 = (0..3).filter(|&i| i != axis).map(|i| d[i] * d[i]).sum();
            (d[axis], off.sqrt())
        })
        .collect();
    let radius = parts.iter().map(|&(_, r)| r).fold(0.0_f32, f32::max);
    if !(radius.is_finite() && radius > 0.0) {
        return None;
    }
    // Long enough that every point is within `radius` of the segment.
    let length =
        parts.iter().map(|&(t, r)| t.abs() - (radius * radius - r * r).max(0.0).sqrt()).fold(0.0_f32, f32::max);
    let mut u = [0.0_f32; 3];
    u[axis] = 1.0;
    let end = |k: f32| Vec3 { x: c.x + k * u[0], y: c.y + k * u[1], z: c.z + k * u[2] };
    Some((end(-length), end(length), radius))
}

/// `v` shortened to at most `reach` along its own direction (`v` itself if it is within it).
fn within(v: Vec3, reach: f32) -> Vec3 {
    let length = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    if length > reach {
        let k = reach / length;
        Vec3 { x: v.x * k, y: v.y * k, z: v.z * k }
    } else {
        v
    }
}

/// The name of a mesh shape's back ([`Geometry::Mesh`]'s `both_sides`): the second Box3D shape, the same triangles
/// reversed, made right after its front. Box3D keeps shape names in its images (by a hash of the name), so a restored
/// world knows its backs; a back shares its front's place in [`BodyDesc::shapes`]. No other shape has a name: if a
/// shape ever takes its name from the world, that path must refuse this one, or the shape would read as a back
/// (@design-reviewer's note on CCD part 2 C).
pub(crate) const BACK_NAME: &str = "pe-physics: the back of the mesh shape before this one";

/// The hull each of `desc`'s shapes needs, built: a box's and a hull's, `None` for the others. A hull that can't be
/// built refuses ([`PhysicsError::BadHull`]).
fn hulls_of(desc: &BodyDesc) -> Result<Vec<Option<HullData>>, PhysicsError> {
    desc.shapes
        .iter()
        .map(|shape| match &shape.geometry {
            Geometry::Box { half_extents: h } => Ok(Some(make_box_hull(h[0], h[1], h[2]).base)),
            Geometry::Hull { points } => build_hull(points).map(Some).ok_or(PhysicsError::BadHull),
            _ => Ok(None),
        })
        .collect()
}

/// A dynamic body with a mesh needs mass from its shapes together (world-model.md 3.2), as Box3D sums it: a shape of
/// density 0 adds none, and the sum has mass if any shape has. `hulls` are [`hulls_of`]'s. Any other body has nothing
/// to weigh, and is built as before.
fn weigh(desc: &BodyDesc, hulls: &[Option<HullData>]) -> Result<(), PhysicsError> {
    if desc.kind != BodyKind::Dynamic || !desc.has_mesh() {
        return Ok(());
    }
    let mut mass = false;
    let mut dropped = 0u32;
    for (shape, hull) in desc.shapes.iter().zip(hulls) {
        let d = shape.density;
        let m = match (&shape.geometry, hull) {
            _ if d == 0.0 => 0.0,
            (Geometry::Sphere { center, radius }, _) => {
                compute_sphere_mass(&Sphere { center: vec3(*center), radius: *radius }, d).mass
            }
            (Geometry::Capsule { center1, center2, radius }, _) => {
                let capsule = Capsule { center1: vec3(*center1), center2: vec3(*center2), radius: *radius };
                compute_capsule_mass(&capsule, d).mass
            }
            (Geometry::Mesh { mesh, scale, .. }, _) => {
                if mesh.is_blob_closed() && !mesh.is_closed() {
                    dropped += mesh.dropped() as u32;
                }
                mesh.mass(*scale, d)
            }
            (_, Some(hull)) => compute_hull_mass(hull, d).mass,
            _ => unreachable!("a box's or a hull's hull is built"),
        };
        mass |= m > 0.0;
    }
    if mass { Ok(()) } else { Err(PhysicsError::Massless { dropped }) }
}

/// Whether a [`Geometry::Hull`] of `points` can be built: the shape's own checks (4 to 64 points, each finite and
/// within the size limit), then the fork's hull builder. For pe-replica, which checks a hull blob's points once, as
/// the blob gives them, before it places them (world-model.md 3.2): a placed hull its scale flattens too far can still
/// be refused by [`PhysicsWorld::add_body`].
pub fn check_hull(points: &[[f32; 3]]) -> Result<(), PhysicsError> {
    checked_hull(points).map(|_| ())
}

/// The vertices of the hull built from `points` ([`check_hull`]'s checks), for an importer to write as its blob: every
/// machine then builds that hull at the first try, where a rounder one is refused at 64 vertices and built again.
pub fn hull_vertices(points: &[[f32; 3]]) -> Result<Vec<[f32; 3]>, PhysicsError> {
    Ok(checked_hull(points)?.points.iter().map(|p| [p.x, p.y, p.z]).collect())
}

/// [`check_hull`], giving the hull it built.
pub(crate) fn checked_hull(points: &[[f32; 3]]) -> Result<HullData, PhysicsError> {
    ShapeDesc::new(Geometry::Hull { points: points.to_vec() }).validate()?;
    build_hull(points).ok_or(PhysicsError::BadHull)
}

/// The fork's hull of `points`, as every hull shape is built ([`hulls_of`], [`check_hull`]): at most 64 vertices,
/// else at most 44. Box3D keeps at most 128 edges, so a hull of triangles has at most 44 vertices (3 V - 6 edges);
/// one whose surface is bigger is refused at 64, and built again at 44, which simplifies it to 44 vertices. Every hull
/// that builds at 64 is built as before (@coordinator-opus, CCD part 2 E).
fn build_hull(points: &[[f32; 3]]) -> Option<HullData> {
    let points: Vec<Vec3> = points.iter().map(|&p| vec3(p)).collect();
    create_hull(&points, 64).or_else(|| create_hull(&points, MAX_TRIANGLE_HULL_VERTICES))
}

/// The most vertices a hull of triangles can have within Box3D's 128 edges (3 V - 6 <= 128).
const MAX_TRIANGLE_HULL_VERTICES: i32 = 44;

impl BodyDesc {
    /// Whether any of its shapes is a mesh.
    fn has_mesh(&self) -> bool {
        self.shapes.iter().any(|s| matches!(s.geometry, Geometry::Mesh { .. }))
    }

    /// [`PhysicsWorld::add_body`]'s mass check, without a world: `Err(Massless)` when this is a dynamic body with a
    /// mesh whose shapes together have no mass (world-model.md 3.2), or `Err(BadHull)` when it is one and one of its
    /// hulls can't be built. `Ok` for any other body, unweighed. For pe-replica, which says why such a body can't be
    /// built (`Unbuildable::Mass`) before it asks for one. A closed mesh's mass is summed once per scale and density
    /// ([`crate::Mesh::mass`]), so asking again costs little.
    pub fn check_mass(&self) -> Result<(), PhysicsError> {
        if self.kind != BodyKind::Dynamic || !self.has_mesh() {
            return Ok(());
        }
        weigh(self, &hulls_of(self)?)
    }
}

/// Whether `shape` is a mesh shape's back ([`BACK_NAME`]).
fn is_back(world: &World, shape: ShapeId) -> bool {
    shape_get_type(world, shape) == ShapeType::Mesh && shape_get_name(world, shape) == BACK_NAME
}

/// The point of `shape` nearest `q` (both in its body's frame) and its distance, 0 when `q` lies in or on it, for
/// [`PhysicsWorld::nearest_point`]: a sphere, capsule or hull by GJK, a mesh by the box of its scaled vertices. `None`
/// for any other shape.
fn nearest_on(world: &World, shape: ShapeId, q: Vec3) -> Option<(f32, Vec3)> {
    let proxy = match shape_get_type(world, shape) {
        ShapeType::Sphere => {
            let s = shape_get_sphere(world, shape);
            make_proxy(&[s.center], s.radius)
        }
        ShapeType::Capsule => {
            let c = shape_get_capsule(world, shape);
            make_proxy(&[c.center1, c.center2], c.radius)
        }
        // Box3D's hulls have no rounding radius (`HullData` has none), so 0 is exact.
        ShapeType::Hull => make_proxy(get_hull_points(shape_get_hull(world, shape)?), 0.0),
        ShapeType::Mesh => {
            let (data, scale) = shape_get_mesh(world, shape)?;
            let mut points = data.vertices.iter().map(|&p| mul(scale, p));
            let first = points.next()?;
            let (mut lo, mut hi) = (first, first);
            for p in points {
                lo = Vec3 { x: lo.x.min(p.x), y: lo.y.min(p.y), z: lo.z.min(p.z) };
                hi = Vec3 { x: hi.x.max(p.x), y: hi.y.max(p.y), z: hi.z.max(p.z) };
            }
            let at = Vec3 { x: q.x.clamp(lo.x, hi.x), y: q.y.clamp(lo.y, hi.y), z: q.z.clamp(lo.z, hi.z) };
            let d = Vec3 { x: q.x - at.x, y: q.y - at.y, z: q.z - at.z };
            return Some(((d.x * d.x + d.y * d.y + d.z * d.z).sqrt(), at));
        }
        _ => return None,
    };
    let input = DistanceInput {
        proxy_a: proxy,
        proxy_b: make_proxy(&[q], 0.0),
        transform: TRANSFORM_IDENTITY,
        use_radii: true,
    };
    let out = shape_distance(&input, &mut SimplexCache::default(), None);
    Some((out.distance, out.point_a))
}

fn check_length_units() -> Result<(), PhysicsError> {
    if get_length_units_per_meter() == 1.0 { Ok(()) } else { Err(PhysicsError::LengthUnits) }
}

impl PhysicsWorld {
    /// A new, empty world. Refuses an invalid configuration, and Box3D length units other than
    /// metres. The worker count is clamped to 1..=32.
    ///
    /// The calling thread's floating-point mode is reset to the default first, as before every frame, and stays so: a
    /// world is also built outside a frame, from a transfer or a saved state, and what is put into it there (hulls, mass)
    /// must not depend on what a library left the thread in. [`Self::take_mode_reset`] tells that it was needed.
    pub fn new(config: PhysicsConfig) -> Result<PhysicsWorld, PhysicsError> {
        let mode_reset = !pe_core::fpenv::check_and_reset();
        config.validate()?;
        check_length_units()?;
        let config = PhysicsConfig { workers: config.workers.clamp(1, MAX_WORKERS), ..config };
        let bodies_gen = fresh_gen();
        let mut world = World::new(&config.world_def());
        // Re-solve step 4, L0: the canonical rules, the only rules for engine worlds (D-S2; `PhysicsConfig::canonical_rules`).
        world.canonical_contact_order = config.canonical_rules;
        Ok(PhysicsWorld {
            world,
            config,
            bodies: BTreeMap::new(),
            objects: Default::default(),
            joints: JointTable::default(),
            anchor: None,
            contact_caps: BTreeMap::new(),
            players: BTreeMap::new(),
            grounds: BTreeMap::new(),
            images: crate::image::ImageRegistry::default(),
            poisoned: false,
            couplings: None,
            looked: None,
            waits: None,
            went_on: Default::default(),
            coupling_cache: None,
            coupling_reseeds: 0,
            gone_moves: Vec::new(),
            slot_objects: (0, Default::default()),
            coupling_costs: Default::default(),
            bodies_gen,
            restored_gen: (bodies_gen, bodies_gen),
            added: Added { from: bodies_gen, rows: Default::default() },
            written: crate::grouped::Written { all: true, ..Default::default() },
            marks_ref: Default::default(),
            last_tree: Default::default(),
            last_restore: Default::default(),
            refused_saves: 0,
            world_gen: fresh_gen(),
            statics_gen: fresh_gen(),
            parked_adds: 0,
            mode_reset,
        })
    }

    /// Whether [`Self::new`] had to reset the floating-point mode; false from the second call on. The replica counts it in
    /// `fp_resets`, as it does a frame's own reset.
    pub fn take_mode_reset(&mut self) -> bool {
        std::mem::take(&mut self.mode_reset)
    }

    /// Refuse calls while stepping or while poisoned.
    pub(crate) fn usable(&self) -> Result<(), PhysicsError> {
        if self.poisoned {
            return Err(PhysicsError::Poisoned);
        }
        if self.world.locked {
            return Err(PhysicsError::Locked);
        }
        Ok(())
    }

    /// A failed restore left this world unusable until a good image is restored.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    pub fn config(&self) -> &PhysicsConfig {
        &self.config
    }

    /// Makes this world, built from an image of `old`'s line and stepped on from there, ready to take `old`'s place in a
    /// replica (a re-run's swap): what belongs to the place and not to the state comes over. `old` is taken apart field
    /// by field, so a new field doesn't compile until it is decided here.
    pub fn take_place_of(&mut self, old: &mut PhysicsWorld) {
        let PhysicsWorld {
            // The place's: the number of worker threads, the switches of the logs, and the counters.
            world,
            config,
            couplings,
            looked,
            waits,
            coupling_reseeds,
            coupling_costs,
            // A reset not told yet: this world tells it.
            mode_reset,
            // The state, and what is derived from it: this world's own.
            bodies: _,
            objects: _,
            joints: _,
            anchor: _,
            players: _,
            // In no image, but made by this world's own steps up to its frame: `old`'s are of a later one.
            contact_caps: _,
            grounds: _,
            // Mostly one registry for both, as this world was built from an image of `old`'s line. A history fetch's is
            // another: none of `old`'s images is used after its swap.
            images: _,
            // Each world's own: a refused restore of `old`'s is none of this one's.
            poisoned: _,
            // What changed since the logs were last read, and what is cached of them: `old`'s line's.
            coupling_cache: _,
            gone_moves: _,
            went_on: _,
            slot_objects: _,
            // The bookkeeping of saves: relative to each world's own images. The generations are unique in the process.
            bodies_gen: _,
            restored_gen: _,
            added: _,
            written: _,
            marks_ref: _,
            world_gen: _,
            statics_gen: _,
            last_tree: _,
            parked_adds: _,
            last_restore: _,
            refused_saves: _,
        } = old;
        if self.config.workers != config.workers {
            self.set_workers(config.workers);
        }
        if couplings.is_some() && !self.couplings_on() {
            self.set_couplings(true);
        }
        if looked.is_some() && !self.looking() {
            self.set_looking(true);
        }
        if let Some(old) = waits {
            self.take_waits_place(old);
        }
        if world.moves.is_some() && self.world.moves.is_none() {
            self.set_moves(true);
        }
        if world.notes_wakes && !self.notes_wakes() {
            self.set_notes_wakes(true);
        }
        self.coupling_reseeds += *coupling_reseeds;
        self.coupling_costs.add(coupling_costs);
        self.mode_reset |= *mode_reset;
    }

    /// Change the worker-thread count (clamped to 1..=32). The results do not change (D2).
    pub fn set_workers(&mut self, workers: i32) {
        self.config.workers = workers.clamp(1, MAX_WORKERS);
        world_set_worker_count(&mut self.world, self.config.workers);
    }

    /// Takes over `old`'s worker threads, which goes on without any: no thread is started, and none of `old`'s ended. The
    /// results of neither change (D2). For a world that takes another's place in one frame.
    pub fn take_workers_from(&mut self, old: &mut PhysicsWorld) {
        world_take_workers(&mut self.world, &mut old.world);
        (self.config.workers, old.config.workers) = (old.config.workers, 1);
    }

    /// The Box3D world, read-only.
    pub fn raw(&self) -> &World {
        &self.world
    }

    /// The Box3D world, for test scenes and tools only; see the type docs.
    #[cfg(feature = "raw")]
    pub fn raw_mut(&mut self) -> &mut World {
        self.written.all = true;
        &mut self.world
    }

    /// Moves a body by `by` in x with nothing marked as written: the fault [`Self::check_resting`] is there to find.
    #[cfg(feature = "raw")]
    pub fn move_unmarked(&mut self, id: ObjectId, by: f32) {
        let body = &self.world.bodies[(self.bodies[&id].index1 - 1) as usize];
        let (set, at) = (body.set_index as usize, body.local_index as usize);
        self.world.solver_sets[set].body_sims[at].center.x += f64::from(by);
    }

    // ---------------------------------------------------------------------------------------
    // Bodies
    // ---------------------------------------------------------------------------------------

    /// Create `id`'s body. Shapes are created in the order given, and the hull of a `Box` is
    /// shared by every body with the same half extents (Box3D's hull database interns it). A mesh shape with both
    /// sides is two Box3D shapes, its front then its back. A dynamic body with a mesh shape is refused when its shapes
    /// together have no mass ([`PhysicsError::Massless`]), before anything is created.
    /// A shape's canonical key is its place in the body's shape list ([`PhysicsWorld::set_canonical_keys`]), which is
    /// content only because a body's shapes are only ever made with the body (here and in `add_player`): an edit of a
    /// live body's shapes would have to re-key it.
    pub fn add_body(&mut self, id: ObjectId, desc: &BodyDesc) -> Result<(), PhysicsError> {
        if id.is_none() {
            return Err(PhysicsError::NoneObject);
        }
        if self.bodies.contains_key(&id) {
            return Err(PhysicsError::AlreadyBound(id));
        }
        self.usable()?;
        let rotation = desc.validate()?;
        // Build hulls first so a bad hull refuses the call before anything is created.
        let hulls = hulls_of(desc)?;
        let has_mesh = desc.has_mesh();
        for shape in &desc.shapes {
            if let Geometry::Mesh { mesh, both_sides: true, .. } = &shape.geometry {
                mesh.back().ok_or(PhysicsError::BadMesh("Box3D could not build the mesh's back"))?;
            }
        }
        weigh(desc, &hulls)?;
        // A body with a mesh has its mass computed once, at its last shape: each update moves the centre of mass, so
        // a body without one keeps Box3D's update at every shape, bit for bit as before. Box3D's update also sets the
        // body's centre and its extents, which sleeping and continuous collision read, so for a body with a mesh those
        // too are set once, from all its shapes, at the last (@design-reviewer's N2 on CCD part 2 C).
        let last = desc.shapes.len().wrapping_sub(1);

        let mut def = default_body_def();
        def.type_ = match desc.kind {
            BodyKind::Static => BodyType::Static,
            BodyKind::Kinematic => BodyType::Kinematic,
            BodyKind::Dynamic => BodyType::Dynamic,
        };
        def.position = pos(desc.position);
        def.rotation = quat(rotation);
        def.linear_velocity = vec3(desc.linear_velocity);
        def.angular_velocity = vec3(desc.angular_velocity);
        def.linear_damping = desc.linear_damping;
        def.angular_damping = desc.angular_damping;
        def.gravity_scale = desc.gravity_scale;
        // The fork's swept bodies (box3d-fork D3), never Box3D's own `is_bullet` (world-model.md 3.2).
        def.swept = desc.bullet;
        def.enable_sleep = desc.enable_sleep;
        let body = create_body(&mut self.world, &def);

        for (k, (shape, hull)) in desc.shapes.iter().zip(&hulls).enumerate() {
            let mut sd = default_shape_def();
            sd.update_body_mass = !has_mesh || k == last;
            sd.density = shape.density;
            sd.base_material.friction = shape.friction;
            sd.base_material.restitution = shape.restitution;
            sd.base_material.rolling_resistance = shape.rolling_resistance;
            // Hit events for impact sounds ([`PhysicsWorld::hits`]), on every shape on every machine whatever its
            // sound setting: a rule of the physics version, since the flag is in the image and so in the check hash
            // (@coordinator-opus). Reporting them changes no pose or velocity.
            sd.enable_hit_events = true;
            sd.filter.group_index = desc.part_of.map_or(0, crate::legs::player_group);
            match (&shape.geometry, hull) {
                (Geometry::Sphere { center, radius }, _) => {
                    create_sphere_shape(&mut self.world, body, &sd, &Sphere { center: vec3(*center), radius: *radius });
                }
                (Geometry::Capsule { center1, center2, radius }, _) => {
                    let capsule = Capsule { center1: vec3(*center1), center2: vec3(*center2), radius: *radius };
                    create_capsule_shape(&mut self.world, body, &sd, &capsule);
                }
                (Geometry::Mesh { mesh, scale, both_sides }, _) => {
                    let scale = vec3(*scale);
                    match mesh.back().filter(|_| *both_sides) {
                        Some(back) => {
                            // The front first, without the mass update; the back carries it if it is the last.
                            let update = sd.update_body_mass;
                            sd.update_body_mass = false;
                            create_mesh_shape(&mut self.world, body, &sd, mesh.front(), scale);
                            sd.update_body_mass = update;
                            sd.density = 0.0;
                            sd.name = BACK_NAME.to_string();
                            create_mesh_shape(&mut self.world, body, &sd, back, scale);
                        }
                        None => {
                            create_mesh_shape(&mut self.world, body, &sd, mesh.front(), scale);
                        }
                    }
                }
                (_, Some(hull)) => {
                    create_hull_shape(&mut self.world, body, &sd, hull);
                }
                _ => unreachable!("hull built above"),
            }
        }
        self.bodies.insert(id, body);
        self.objects.insert(body.index1, id);
        self.bodies_changed(&[id]);
        self.key_added(id, body);
        self.wrote(id);
        if desc.kind == BodyKind::Static {
            self.statics_gen = fresh_gen();
        }
        self.parked_add();
        Ok(())
    }

    /// Destroy `id`'s body and the joints attached to it.
    pub fn remove_body(&mut self, id: ObjectId) -> Result<(), PhysicsError> {
        self.usable()?;
        self.writable(id)?;
        self.hand_on_waits(id);
        self.remove_quietly(id)?;
        // What it touched goes on without it.
        self.drain_went_on();
        self.went_on.iter_mut().for_each(|g| g.retain(|&x| x != id));
        self.went_on.retain(|g| !g.is_empty());
        Ok(())
    }

    /// [`Self::remove_body`] of one that goes with all it touches, or that a restore puts back: nobody takes over its list
    /// ([`crate::Wait`]).
    pub(crate) fn remove_quietly(&mut self, id: ObjectId) -> Result<(), PhysicsError> {
        self.usable()?;
        self.writable(id)?;
        let body = self.bodies.remove(&id).ok_or(PhysicsError::NotBound(id))?;
        self.bodies_changed(&[]);
        self.wrote(id);
        self.contact_caps.remove(&id);
        self.players.remove(&id);
        self.grounds.remove(&id);
        if let Some(w) = &mut self.waits {
            w.now.remove(id);
        }
        let is_static = body_get_type(&self.world, body) == BodyType::Static;
        if is_static {
            self.statics_gen = fresh_gen();
            // What touches it has its contacts in its own record. One that doesn't quite touch isn't woken by the removal.
            for id in self.touching(body.index1 - 1) {
                self.wrote(id);
            }
        }
        let jointed = self.joints_on(body.index1 - 1);
        destroy_body(&mut self.world, body);
        // A removal row for a body the log carries boxes of (never a static's).
        if self.world.moves.is_some() && !is_static {
            self.gone_moves.push(id);
        }
        // Its couplings' ends, and its touches in the step log, are named while it still has its object.
        self.drain_couplings();
        self.drain_step_log();
        self.objects.remove(&body.index1);
        // Box3D destroyed the attached joints; forget their keys.
        for key in jointed {
            self.joints.remove(&key);
        }
        Ok(())
    }

    /// The keys of the joints on Box3D's body `b`.
    pub(crate) fn joints_on(&self, b: i32) -> Vec<JointKey> {
        let mut out = Vec::new();
        let mut at = self.world.bodies[b as usize].head_joint_key;
        while at != -1 {
            out.extend(self.joint_key(at >> 1));
            at = self.world.joints[(at >> 1) as usize].edges[(at & 1) as usize].next_key;
        }
        out
    }

    /// The key of Box3D's joint `j`: the one it carries for the canonical rules, or, where those are off and a restore
    /// left it without, found in the table.
    pub(crate) fn joint_key(&self, j: i32) -> Option<JointKey> {
        let carried = JointKey(self.world.joints[j as usize].canonical_key);
        if self.joints.get(&carried).is_some_and(|e| e.id.index1 - 1 == j) {
            return Some(carried);
        }
        self.joints.iter().find(|(_, e)| e.id.index1 - 1 == j).map(|(k, _)| *k)
    }

    /// The objects with a contact, touching or not, or a joint to Box3D's body `b`.
    pub(crate) fn touching(&self, b: i32) -> Vec<ObjectId> {
        let mut out = Vec::new();
        let mut key = self.world.bodies[b as usize].head_contact_key;
        while key != -1 {
            let edges = &self.world.contacts[(key >> 1) as usize].edges;
            out.extend(self.objects.get(&(edges[(1 - (key & 1)) as usize].body_id + 1)).copied());
            key = edges[(key & 1) as usize].next_key;
        }
        let mut key = self.world.bodies[b as usize].head_joint_key;
        while key != -1 {
            let edges = &self.world.joints[(key >> 1) as usize].edges;
            out.extend(self.objects.get(&(edges[(1 - (key & 1)) as usize].body_id + 1)).copied());
            key = edges[(key & 1) as usize].next_key;
        }
        out
    }

    /// Gives every shape a canonical key from its body's object id and its place on the body, and every joint its
    /// [`JointKey`], for Box3D's canonical rules (`canonical_contact_order`). Not in the image. Under the rules, every
    /// add keys what it adds, and a restore or a group insert keys the whole world, so a caller needs this only after
    /// turning the rules on.
    pub fn set_canonical_keys(&mut self) {
        let bodies: Vec<(ObjectId, BodyId)> = self.bodies.iter().map(|(&id, &b)| (id, b)).collect();
        for (id, body) in bodies {
            self.key_shapes(id, body);
        }
        for (key, joint) in self.joints.iter() {
            self.world.joints[(joint.id.index1 - 1) as usize].canonical_key = key.0;
        }
    }

    /// One body's shapes' canonical keys ([`Self::set_canonical_keys`]).
    pub(crate) fn key_shapes(&mut self, id: ObjectId, body: BodyId) {
        let mut shape = self.world.bodies[(body.index1 - 1) as usize].head_shape_id;
        let mut n: u32 = 1;
        while shape != -1 {
            self.world.shapes[shape as usize].canonical_key = (id.to_u128(), n);
            shape = self.world.shapes[shape as usize].next_shape_id;
            n += 1;
        }
    }

    /// Under the rules, `id`'s new body's shapes keyed (every add calls it).
    pub(crate) fn key_added(&mut self, id: ObjectId, body: BodyId) {
        if self.world.canonical_contact_order {
            self.key_shapes(id, body);
        }
    }

    /// Debug builds: every bound body's shapes and every joint carry the keys [`Self::set_canonical_keys`] gives.
    #[cfg(debug_assertions)]
    fn assert_keyed(&self) {
        for (&id, &body) in &self.bodies {
            let mut shape = self.world.bodies[(body.index1 - 1) as usize].head_shape_id;
            let mut n: u32 = 1;
            while shape != -1 {
                debug_assert_eq!(self.world.shapes[shape as usize].canonical_key, (id.to_u128(), n), "{id:?}");
                shape = self.world.shapes[shape as usize].next_shape_id;
                n += 1;
            }
        }
        for (key, joint) in self.joints.iter() {
            debug_assert_eq!(self.world.joints[(joint.id.index1 - 1) as usize].canonical_key, key.0, "{key:?}");
        }
    }

    /// Box3D's canonical rules (`canonical_contact_order`) on or off, with every shape and joint keyed when on
    /// ([`Self::set_canonical_keys`]). A world starts as its configuration says ([`PhysicsConfig::canonical_rules`]):
    /// on for every engine world (D-S2), with no compatibility mode. Changing them is a test knob only, for comparing
    /// the two orders; it changes every result. Not in the image or the transfer.
    pub fn set_canonical_rules(&mut self, on: bool) {
        self.world.canonical_contact_order = on;
        self.written.all = true;
        if on {
            self.set_canonical_keys();
        }
    }

    pub fn has_body(&self, id: ObjectId) -> bool {
        self.bodies.contains_key(&id)
    }

    /// Whether `id` is bound to a static body.
    pub fn is_static(&self, id: ObjectId) -> bool {
        self.static_body(id).is_some()
    }

    /// A generation of the bound bodies and the players: equal values, from any two states of any worlds in this
    /// process, mean the same [`objects`](Self::objects) and the same players. Adding or removing a body or a player
    /// takes a value never handed out before, and so does every image restore. For callers that cache what they derive
    /// from the body set (pe-replica's stale-body pass, E4); never hashed or sent.
    pub fn bodies_gen(&self) -> u64 {
        self.bodies_gen
    }

    /// The objects whose bodies were added since the bodies' generation was `since`, in any order; one can be here twice,
    /// or be gone again. A restore adds the bodies it puts back, and none for a group it leaves in place. `None` where
    /// that isn't known (a generation that isn't this world's, one from before a whole image was restored, or one long
    /// past): go over [`Self::objects`]. A body the step mask puts back in sight ([`Self::unpark`]) isn't added: a
    /// caller that passed over parked bodies must remember that it did.
    pub fn bodies_added_since(&self, since: u64) -> Option<Vec<ObjectId>> {
        if since == self.bodies_gen {
            return Some(Vec::new());
        }
        let rows = &self.added.rows;
        let known = since == self.added.from || rows.binary_search_by_key(&since, |&(g, _)| g).is_ok();
        known.then(|| rows.range(rows.partition_point(|&(g, _)| g <= since)..).filter_map(|&(_, id)| id).collect())
    }

    /// The bound bodies or the players changed, `added` among them: a new generation ([`Self::bodies_gen`]).
    pub(crate) fn bodies_changed(&mut self, added: &[ObjectId]) {
        self.bodies_gen = fresh_gen();
        let Added { from, rows } = &mut self.added;
        if added.is_empty() {
            rows.push_back((self.bodies_gen, None));
        }
        rows.extend(added.iter().map(|&id| (self.bodies_gen, Some(id))));
        while rows.len() > ADDED_KEPT {
            *from = rows.pop_front().expect("over the limit").0;
        }
    }

    /// Every bound body was replaced: a new generation, with nothing known before it.
    pub(crate) fn bodies_replaced(&mut self) {
        self.bodies_gen = fresh_gen();
        self.added = Added { from: self.bodies_gen, rows: Default::default() };
    }

    /// The first `most` bound objects after `after` (from the first with `None`), in id order.
    pub fn objects_after(&self, after: Option<ObjectId>, most: usize) -> Vec<ObjectId> {
        let from = after.map_or(std::ops::Bound::Unbounded, std::ops::Bound::Excluded);
        self.bodies.range((from, std::ops::Bound::Unbounded)).take(most).map(|(&id, _)| id).collect()
    }

    /// The bound objects, in id order.
    pub fn objects(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.bodies.keys().copied()
    }

    pub fn body_count(&self) -> usize {
        self.bodies.len()
    }

    fn body(&self, id: ObjectId) -> Result<BodyId, PhysicsError> {
        self.bodies.get(&id).copied().ok_or(PhysicsError::NotBound(id))
    }

    /// Like `body`, for reads: also refused while poisoned.
    pub(crate) fn live_body(&self, id: ObjectId) -> Result<BodyId, PhysicsError> {
        if self.poisoned {
            return Err(PhysicsError::Poisoned);
        }
        self.body(id)
    }

    /// The Box3D body of `id` (for tools; engine code should not need it).
    pub fn body_id(&self, id: ObjectId) -> Option<BodyId> {
        self.bodies.get(&id).copied()
    }

    pub fn pose(&self, id: ObjectId) -> Result<Pose, PhysicsError> {
        let xf = body_get_transform(&self.world, self.live_body(id)?);
        Ok(Pose {
            position: [xf.p.x as f64, xf.p.y as f64, xf.p.z as f64],
            rotation: [xf.q.v.x, xf.q.v.y, xf.q.v.z, xf.q.s],
        })
    }

    /// Whether `id`'s body is touching a body that is none of `except`'s: only contacts Box3D reports as touching
    /// (`GetContactData` returns those; a near contact without manifold points is not one), against an object's body
    /// or one of no object (render.md 8: a held object kept from its place is drawn where it
    /// is simulated only while something blocks it, @item:primordial-engine/friend-test-11-27-feedback-held-object-arc-still).
    /// A read of the last step's contacts; changes nothing.
    pub fn touches_other_than(&self, id: ObjectId, except: &[ObjectId]) -> Result<bool, PhysicsError> {
        let body = self.live_body(id)?;
        let capacity = usize::try_from(body_get_contact_capacity(&self.world, body)).unwrap_or(0);
        Ok(body_get_contact_data(&self.world, body, capacity).iter().any(|cd| {
            let (a, b) = (shape_get_body(&self.world, cd.shape_id_a), shape_get_body(&self.world, cd.shape_id_b));
            let other = if a.index1 == body.index1 { b } else { a };
            self.objects.get(&other.index1).is_none_or(|o| !except.contains(o))
        }))
    }

    /// Linear and angular velocity.
    pub fn velocity(&self, id: ObjectId) -> Result<([f32; 3], [f32; 3]), PhysicsError> {
        let body = self.live_body(id)?;
        let v = body_get_linear_velocity(&self.world, body);
        let w = body_get_angular_velocity(&self.world, body);
        Ok(([v.x, v.y, v.z], [w.x, w.y, w.z]))
    }

    /// The body's centre of mass in its own frame, m, from its shapes' densities (Box3D's local centre): the point
    /// whose velocity is the body's linear velocity. A body's origin for one with no mass.
    pub fn local_center(&self, id: ObjectId) -> Result<[f32; 3], PhysicsError> {
        let c = body_get_local_center(&self.world, self.live_body(id)?);
        Ok([c.x, c.y, c.z])
    }

    /// The body's mass, kg, from its shapes' densities: 0 for a static or kinematic body.
    pub fn mass(&self, id: ObjectId) -> Result<f32, PhysicsError> {
        Ok(body_get_mass(&self.world, self.live_body(id)?))
    }

    pub fn is_awake(&self, id: ObjectId) -> Result<bool, PhysicsError> {
        Ok(body_is_awake(&self.world, self.live_body(id)?))
    }

    /// The bound bodies that are awake ([`Self::is_awake`]), in id order, from Box3D's awake set: the cost follows the
    /// awake bodies, not all of them. None while poisoned.
    pub fn awake_objects(&self) -> Vec<ObjectId> {
        if self.poisoned {
            return Vec::new();
        }
        let awake = &self.world.solver_sets[box3d_rust::solver_set::AWAKE_SET as usize].body_sims;
        let mut ids: Vec<ObjectId> = awake.iter().filter_map(|b| self.objects.get(&(b.body_id + 1)).copied()).collect();
        ids.sort_unstable();
        ids
    }

    /// The players, in id order ([`Self::is_player`]).
    pub fn player_objects(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.players.keys().copied()
    }

    pub fn awake_body_count(&self) -> i32 {
        world_get_awake_body_count(&self.world)
    }

    /// Every bound body is still valid in Box3D.
    pub fn all_bodies_valid(&self) -> bool {
        self.bodies.values().all(|&b| body_is_valid(&self.world, b))
    }

    // ---------------------------------------------------------------------------------------
    // Interactions
    // ---------------------------------------------------------------------------------------

    /// Apply a push to `id`, waking it. Forces and torques last for the next step only.
    pub fn push(&mut self, id: ObjectId, push: Push) -> Result<(), PhysicsError> {
        self.usable()?;
        self.writable(id)?;
        let body = self.body(id)?;
        self.wrote(id);
        let w = &mut self.world;
        match push {
            Push::Impulse(i) => {
                bounded(&i, MAX_PUSH, "impulse")?;
                body_apply_linear_impulse_to_center(w, body, vec3(i), true);
            }
            Push::ImpulseAt { impulse, point } => {
                bounded(&impulse, MAX_PUSH, "impulse")?;
                position(&point, "impulse point")?;
                body_apply_linear_impulse(w, body, vec3(impulse), pos(point), true);
            }
            Push::AngularImpulse(i) => {
                bounded(&i, MAX_PUSH, "angular impulse")?;
                body_apply_angular_impulse(w, body, vec3(i), true);
            }
            Push::Force(f) => {
                bounded(&f, MAX_PUSH, "force")?;
                body_apply_force_to_center(w, body, vec3(f), true);
            }
            Push::ForceAt { force, point } => {
                bounded(&force, MAX_PUSH, "force")?;
                position(&point, "force point")?;
                body_apply_force(w, body, vec3(force), pos(point), true);
            }
            Push::Torque(t) => {
                bounded(&t, MAX_PUSH, "torque")?;
                body_apply_torque(w, body, vec3(t), true);
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------------------------------------
    // Carried state and targets (P2-3: a touch entry's resulting body state, hands)
    // ---------------------------------------------------------------------------------------

    /// Marks `id` written ([`crate::grouped::Written`]).
    pub(crate) fn wrote(&mut self, id: ObjectId) {
        if !self.written.all {
            self.written.ids.insert(id);
        }
    }

    /// Marks both ends of the joint in Box3D slot `joint` written (a static end marks nothing that matters).
    pub(crate) fn wrote_joint(&mut self, joint: i32) {
        let ends = self.world.joints[joint as usize].edges.map(|e| e.body_id);
        for b in ends {
            if let Some(&id) = self.objects.get(&(b + 1)) {
                self.wrote(id);
            }
        }
    }

    /// The bodies written since the last call ([`crate::grouped::Written`]), and the marks cleared, relative to no
    /// group image: the next grouped save shares nothing.
    pub fn take_written(&mut self) -> crate::grouped::Written {
        self.marks_ref = Default::default();
        self.take_marks()
    }

    /// A bound kinematic or dynamic body, for a setter.
    fn moving_body(&self, id: ObjectId) -> Result<BodyId, PhysicsError> {
        self.usable()?;
        self.writable(id)?;
        let body = self.body(id)?;
        if body_get_type(&self.world, body) == BodyType::Static {
            return Err(PhysicsError::InvalidValue("a static body cannot be moved"));
        }
        Ok(body)
    }

    /// Apply carried state (P2-3: a touch entry's resulting body state): the pose and both
    /// velocities, exactly these bits, and the body awake with its sleep timer at zero.
    ///
    /// **Every peer applies it, the toucher included, at the same frame.** Writing a pose makes
    /// Box3D recompute the body's derived state (centre of mass, inertia, broad-phase proxy)
    /// from it, while the toucher's own body has those integrated; for a body whose centre of
    /// mass is off its origin they differ by rounding, and `box3d_hash` / `state_hash` do not
    /// show it until the next step (review SET-1). Sleep state is not carried: carried state is
    /// awake by definition, so a body asleep on one peer and awake on another, or with different
    /// sleep timers, ends the same everywhere (SET-2). Both checks run before anything is
    /// written. Refused for static bodies.
    ///
    /// The body's history is forgotten too (the fork's `body_reset_history`): its contacts are
    /// destroyed and recreated on the next step, so a recycled manifold (anchors from first
    /// touch, warm-start impulses) on one peer and a fresh one on another cannot make the next
    /// step differ. Speculatively a receiver's copy can differ from the toucher's at that frame;
    /// in the confirmed history every peer's world is identical there, so the reset is the same
    /// op everywhere. Touch-begin fires again for the body's contacts, and it has no warm start
    /// for one step.
    pub fn set_state(
        &mut self,
        id: ObjectId,
        pose: Pose,
        linear: [f32; 3],
        angular: [f32; 3],
    ) -> Result<(), PhysicsError> {
        let body = self.moving_body(id)?;
        let q = exact_rotation(&pose)?;
        bounded(&linear, MAX_SPEED, "linear velocity")?;
        bounded(&angular, MAX_SPEED, "angular velocity")?;
        let w = &mut self.world;
        body_set_transform(w, body, pos(pose.position), q);
        body_set_linear_velocity(w, body, vec3(linear));
        body_set_angular_velocity(w, body, vec3(angular));
        body_set_awake(w, body, true);
        body_reset_history(w, body);
        self.wrote(id);
        Ok(())
    }

    /// Overwrite a body's pose with exactly these bits. The rotation must be unit length as
    /// Box3D judges it (`is_normalized_quat`); it is taken as it is, never renormalized. Like
    /// Box3D's `body_set_transform`, this does not wake the body. Carried state goes through
    /// [`Self::set_state`] instead, on every peer. Refused for static bodies.
    pub fn set_pose(&mut self, id: ObjectId, pose: Pose) -> Result<(), PhysicsError> {
        let body = self.moving_body(id)?;
        let q = exact_rotation(&pose)?;
        body_set_transform(&mut self.world, body, pos(pose.position), q);
        self.wrote(id);
        Ok(())
    }

    /// Overwrite a body's linear and angular velocity with exactly these values (bounded by
    /// [`crate::limits::MAX_SPEED`]). Like Box3D's setters, a non-zero velocity wakes the body.
    /// Both are checked before either is written. Refused for static bodies.
    pub fn set_velocity(&mut self, id: ObjectId, linear: [f32; 3], angular: [f32; 3]) -> Result<(), PhysicsError> {
        let body = self.moving_body(id)?;
        bounded(&linear, MAX_SPEED, "linear velocity")?;
        bounded(&angular, MAX_SPEED, "angular velocity")?;
        body_set_linear_velocity(&mut self.world, body, vec3(linear));
        body_set_angular_velocity(&mut self.world, body, vec3(angular));
        self.wrote(id);
        Ok(())
    }

    /// Set a body's velocities so that it reaches `target` after `dt` seconds (Box3D's
    /// `body_set_target_transform`, for hands). `dt` is in [1 ms, 1 s], so the velocities stay
    /// finite. A sleeping body is woken only if `wake`. The rotation is normalized as in a
    /// [`BodyDesc`]; Box3D turns a body by at most a quarter of pi (45 degrees) per step, so a
    /// larger turn takes more than one step. Refused for static bodies.
    pub fn set_target(&mut self, id: ObjectId, target: Pose, dt: f32, wake: bool) -> Result<(), PhysicsError> {
        let body = self.moving_body(id)?;
        position(&target.position, "target position")?;
        let rotation = unit_quat(target.rotation, "target rotation is not a unit quaternion")?;
        if !(1.0e-3..=1.0).contains(&dt) {
            return Err(PhysicsError::InvalidValue("target time step"));
        }
        let target = BoxWorldTransform { p: pos(target.position), q: quat(rotation) };
        body_set_target_transform(&mut self.world, body, target, dt, wake);
        self.wrote(id);
        Ok(())
    }

    // ---------------------------------------------------------------------------------------
    // Joints
    // ---------------------------------------------------------------------------------------

    fn anchor_body(&mut self) -> BodyId {
        if let Some(anchor) = self.anchor {
            return anchor;
        }
        let mut def = default_body_def();
        def.type_ = BodyType::Static;
        let anchor = create_body(&mut self.world, &def);
        self.anchor = Some(anchor);
        // A static body added: a grouped image saved before it is not this world's statics (L3).
        self.statics_gen = fresh_gen();
        anchor
    }

    /// Resolve a joint's two ends (`None` is the world anchor), refusing a joint from a body to
    /// itself. The bound ends are resolved before the anchor is created, so a refusal creates
    /// nothing.
    fn joint_ends(&mut self, a: Option<ObjectId>, b: Option<ObjectId>) -> Result<(BodyId, BodyId), PhysicsError> {
        if a.is_some() && a == b {
            return Err(PhysicsError::SameBody);
        }
        for &o in a.iter().chain(b.iter()) {
            self.writable(o)?;
        }
        let bound_a = a.map(|a| self.body(a)).transpose()?;
        let bound_b = b.map(|b| self.body(b)).transpose()?;
        let body_a = bound_a.unwrap_or_else(|| self.anchor_body());
        let body_b = bound_b.unwrap_or_else(|| self.anchor_body());
        Ok((body_a, body_b))
    }

    /// Create a joint under `key` (see [`JointKey`]).
    pub fn add_joint(&mut self, key: JointKey, desc: &JointDesc) -> Result<(), PhysicsError> {
        self.usable()?;
        if self.joints.contains_key(&key) {
            return Err(PhysicsError::JointExists(key.0));
        }
        let frame = |p: [f32; 3]| BoxTransform { p: vec3(p), q: quat([0.0, 0.0, 0.0, 1.0]) };
        let anchors = |a: &[f32; 3], b: &[f32; 3]| {
            bounded(a, MAX_SIZE, "anchor")?;
            bounded(b, MAX_SIZE, "anchor")
        };
        let cap = |v: f32, max: f32, what| {
            if v.is_finite() && (0.0..=max).contains(&v) { Ok(()) } else { Err(PhysicsError::InvalidValue(what)) }
        };
        // Validate everything and resolve both ends before creating anything.
        let (id, kind) = match *desc {
            JointDesc::Spherical { a, b, anchor_a, anchor_b } => {
                anchors(&anchor_a, &anchor_b)?;
                let (body_a, body_b) = self.joint_ends(Some(a), b)?;
                let mut def = default_spherical_joint_def();
                def.base.body_id_a = body_a;
                def.base.body_id_b = body_b;
                def.base.local_frame_a = frame(anchor_a);
                def.base.local_frame_b = frame(anchor_b);
                (create_spherical_joint(&mut self.world, &def), JointKind::Spherical)
            }
            JointDesc::Weld { a, b, anchor_a, anchor_b } => {
                anchors(&anchor_a, &anchor_b)?;
                let (body_a, body_b) = self.joint_ends(Some(a), b)?;
                let mut def = default_weld_joint_def();
                def.base.body_id_a = body_a;
                def.base.body_id_b = body_b;
                def.base.local_frame_a = frame(anchor_a);
                def.base.local_frame_b = frame(anchor_b);
                (create_weld_joint(&mut self.world, &def), JointKind::Weld)
            }
            JointDesc::Distance { a, b, anchor_a, anchor_b, length } => {
                anchors(&anchor_a, &anchor_b)?;
                cap(length, MAX_SIZE, "joint length")?;
                let (body_a, body_b) = self.joint_ends(Some(a), b)?;
                let mut def = default_distance_joint_def();
                def.base.body_id_a = body_a;
                def.base.body_id_b = body_b;
                def.base.local_frame_a = frame(anchor_a);
                def.base.local_frame_b = frame(anchor_b);
                def.length = length;
                (create_distance_joint(&mut self.world, &def), JointKind::Distance)
            }
            JointDesc::Grab { a, b, anchor_a, anchor_b, max_force, max_torque, spring } => {
                anchors(&anchor_a, &anchor_b)?;
                cap(max_force, MAX_PUSH, "grab force")?;
                cap(max_torque, MAX_PUSH, "grab torque")?;
                if let Some(sp) = spring {
                    cap(sp.hertz, MAX_DAMPING, "grab spring hertz")?;
                    cap(sp.damping_ratio, MAX_DAMPING, "grab spring damping ratio")?;
                    cap(sp.max_force, MAX_PUSH, "grab spring force")?;
                    cap(sp.max_torque, MAX_PUSH, "grab spring torque")?;
                }
                let (body_a, body_b) = self.joint_ends(a, Some(b))?;
                let mut def = default_motor_joint_def();
                def.base.body_id_a = body_a;
                def.base.body_id_b = body_b;
                // The angular spring holds `b`'s rotation relative to `a` as it is now, not `a`'s own.
                let (qa, qb) = (body_get_transform(&self.world, body_a).q, body_get_transform(&self.world, body_b).q);
                def.base.local_frame_a = BoxTransform { p: vec3(anchor_a), q: inv_mul_quat(qa, qb) };
                def.base.local_frame_b = frame(anchor_b);
                def.max_velocity_force = max_force;
                def.max_velocity_torque = max_torque;
                if let Some(sp) = spring {
                    def.linear_hertz = sp.hertz;
                    def.linear_damping_ratio = sp.damping_ratio;
                    def.max_spring_force = sp.max_force;
                    def.angular_hertz = sp.hertz;
                    def.angular_damping_ratio = sp.damping_ratio;
                    def.max_spring_torque = sp.max_torque;
                }
                (create_motor_joint(&mut self.world, &def), JointKind::Grab)
            }
            JointDesc::Apart { a, b } => {
                let (body_a, body_b) = self.joint_ends(Some(a), Some(b))?;
                let mut def = default_filter_joint_def();
                def.base.body_id_a = body_a;
                def.base.body_id_b = body_b;
                (create_filter_joint(&mut self.world, &def), JointKind::Apart)
            }
        };
        self.joints.insert(key, JointEntry { id, kind });
        // Under the rules, the joint's key orders it among joints between the same two bodies (L0).
        self.world.joints[(id.index1 - 1) as usize].canonical_key = key.0;
        self.wrote_joint(id.index1 - 1);
        self.drain_couplings();
        Ok(())
    }

    /// Hold `object` for `player`'s hand `hand` under `key`: a grab from the player's body, so the hold's reaction goes
    /// into the player, but with its frame kept in the hand's: `anchor_hand` is the object's place in the hand, and the
    /// spring keeps the rotation it has relative to the hand now. Between steps the joint says where the object goes in
    /// the hand and nothing about the player's body, so step it only with [`Self::step_carrying`], which puts that
    /// place on the body for the step.
    #[allow(clippy::too_many_arguments)]
    pub fn add_hold(
        &mut self,
        key: JointKey,
        player: ObjectId,
        hand: ObjectId,
        object: ObjectId,
        anchor_hand: [f32; 3],
        anchor_object: [f32; 3],
        spring: GrabSpring,
    ) -> Result<(), PhysicsError> {
        let (h, o) = (self.live_body(hand)?, self.live_body(object)?);
        let desc = JointDesc::Grab {
            a: Some(player),
            b: object,
            anchor_a: anchor_hand,
            anchor_b: anchor_object,
            max_force: 0.0,
            max_torque: 0.0,
            spring: Some(spring),
        };
        self.add_joint(key, &desc)?;
        let id = self.joints[&key].id;
        let q = inv_mul_quat(body_get_transform(&self.world, h).q, body_get_transform(&self.world, o).q);
        joint_set_local_frame_a(&mut self.world, id, BoxTransform { p: vec3(anchor_hand), q });
        Ok(())
    }

    /// The keys of every [`JointKind::Grab`] joint, in key order (no Box3D call, so poisoned or not). For pe-replica's
    /// grab pass over held objects only (E4).
    pub fn grab_joints(&self) -> impl Iterator<Item = JointKey> + '_ {
        self.joints.of_kind(JointKind::Grab)
    }

    /// The keys of every joint of `kind`, in key order.
    pub fn joints_of(&self, kind: JointKind) -> impl Iterator<Item = JointKey> + '_ {
        self.joints.of_kind(kind)
    }

    /// The kind of the joint under `key`.
    pub fn joint_kind(&self, key: JointKey) -> Option<JointKind> {
        self.joints.get(&key).map(|j| j.kind)
    }

    /// The objects the joint under `key` joins, its `a` end and then its `b` end, as it was made: `None` for an end
    /// at the world anchor (a joint made with `b = None`, or a grab with `a = None`). `None` if there is no such
    /// joint, or while the world is poisoned.
    pub fn joint_objects(&self, key: JointKey) -> Option<(Option<ObjectId>, Option<ObjectId>)> {
        if self.poisoned {
            return None;
        }
        let joint = self.joints.get(&key)?;
        let object = |body: BodyId| self.objects.get(&body.index1).copied();
        Some((object(joint_get_body_a(&self.world, joint.id)), object(joint_get_body_b(&self.world, joint.id))))
    }

    /// Set a grab's target velocities (the hand's motion relative to `a`), waking both bodies.
    pub fn set_grab_velocity(
        &mut self,
        key: JointKey,
        linear: [f32; 3],
        angular: [f32; 3],
    ) -> Result<(), PhysicsError> {
        self.usable()?;
        bounded(&linear, MAX_SPEED, "grab velocity")?;
        bounded(&angular, MAX_SPEED, "grab velocity")?;
        let joint = *self.joints.get(&key).ok_or(PhysicsError::UnknownJoint(key.0))?;
        if joint.kind != JointKind::Grab {
            return Err(PhysicsError::NotAGrab(key.0));
        }
        motor_joint_set_linear_velocity(&mut self.world, joint.id, vec3(linear));
        motor_joint_set_angular_velocity(&mut self.world, joint.id, vec3(angular));
        joint_wake_bodies(&mut self.world, joint.id);
        self.wrote_joint(joint.id.index1 - 1);
        Ok(())
    }

    pub fn remove_joint(&mut self, key: JointKey) -> Result<(), PhysicsError> {
        self.usable()?;
        let joint = self.joints.remove(&key).ok_or(PhysicsError::UnknownJoint(key.0))?;
        self.wrote_joint(joint.id.index1 - 1);
        destroy_joint(&mut self.world, joint.id, true);
        self.drain_couplings();
        Ok(())
    }

    pub fn joint_count(&self) -> usize {
        self.joints.len()
    }

    // ---------------------------------------------------------------------------------------
    // Stepping and state
    // ---------------------------------------------------------------------------------------

    /// Advance by `dt` seconds (0 < dt <= 1) in the configuration's sub-steps ([`PhysicsConfig::sub_steps`]).
    pub fn step(&mut self, dt: f32) -> Result<(), PhysicsError> {
        self.step_holding(dt, &[])
    }

    /// Advance by `dt` like [`PhysicsWorld::step`], with each listed grab's spring seeing at most its [`HoldReach`] of
    /// error during the step (world-model.md 8.1's hold bound). The error `e`, from the object's anchor to its place
    /// on `a`, is shortened to `reach` along its own direction, then its upward part (against gravity) is raised back
    /// to `min(up(e), support)` if shortening took it below that: `e' = e1 + max(0, min(up(e), support) - up(e1))`
    /// upwards, with `e1` the shortened error and `up(x)` the part of `x` against gravity. So the spring sees at most
    /// `reach + support` in any direction, and keeps what it needs to hold the object up. A grab whose object is
    /// farther from its place pulls it as if it were that far, through the same point of the object, so the speed
    /// the spring gives it is bounded (an object kept from its place, pinned by a wall say, comes back as if from its
    /// reach away). For the step the
    /// spring's anchor on `a` is moved that much towards the object, its position only, and put back after it, so
    /// between steps every grab keeps the anchor it was made with (its object's place on `a`): images, digests and
    /// rollbacks never see a moved one, and the bound is a function of the state at the step's start. `a`'s anchor is
    /// moved rather than the object's because `a` is the hand's kinematic body (or the world anchor), which no joint
    /// force moves, so the object is still pulled through its own anchor, with no turn from the move. In a world
    /// without gravity there is no support: `e' = e1`. `reaches` names grab joints, each at most once, with reach and
    /// support in `0..=MAX_SIZE`; a refusal changes nothing.
    pub fn step_holding(&mut self, dt: f32, reaches: &[(JointKey, HoldReach)]) -> Result<(), PhysicsError> {
        self.step_carrying(dt, reaches, &[], &[])
    }

    /// [`Self::step_holding`] with physics-based players' hands ([`Self::add_legged_player`]).
    ///
    /// **`carried`**: the holds of [`Self::add_hold`], each listed in `reaches` too. For the step, a hold's place on the
    /// player's body is where the hand's body has it at the step's start (bounded as any hold's), and it moves on the
    /// body as the hand moves relative to the player: at the hand's velocity less the player's, turning with the hand.
    /// So the object sees the hand's swing within the step, whatever the step does to the player, and pulls on the
    /// player's body, not on the hand. The place is put back after the step, as a bounded hold's is. Its ends are kept
    /// awake.
    ///
    /// **`riders`**: every hand body of such a player, holding or not, that was driven to where the player's velocity
    /// at the step's start would take it. What the step changed of the player's motion is added to the hand after it,
    /// pose and velocity, so between steps a hand is at its place on the body.
    pub fn step_carrying(
        &mut self,
        dt: f32,
        reaches: &[(JointKey, HoldReach)],
        carried: &[Carried],
        riders: &[Rider],
    ) -> Result<(), PhysicsError> {
        self.usable()?;
        check_length_units()?;
        if !(dt.is_finite() && dt > 0.0 && dt <= 1.0) {
            return Err(PhysicsError::InvalidValue("step time"));
        }
        let mut keys: Vec<JointKey> = reaches.iter().map(|&(key, _)| key).collect();
        keys.sort_unstable();
        if keys.windows(2).any(|w| w[0] == w[1]) {
            return Err(PhysicsError::InvalidValue("a grab listed twice"));
        }
        let [gx, gy, gz] = self.config.gravity;
        let g = (gx * gx + gy * gy + gz * gz).sqrt();
        let down = (g > 0.0).then(|| Vec3 { x: gx / g, y: gy / g, z: gz / g });
        if carried.iter().any(|c| keys.binary_search(&c.hold).is_err()) {
            return Err(PhysicsError::InvalidValue("a carried hold with no reach"));
        }
        let ride = |r: &Rider| -> Result<(BodyId, BodyId, Pos, Vec3), PhysicsError> {
            let (hand, player) = (self.moving_body(r.hand)?, self.live_body(r.player)?);
            let at = body_get_transform(&self.world, player).p;
            Ok((hand, player, at, body_get_linear_velocity(&self.world, player)))
        };
        let riding = riders.iter().map(ride).collect::<Result<Vec<_>, _>>()?;
        // Validate everything and compute every moved anchor before changing anything.
        let mut moved = Vec::new();
        for &(key, reach) in reaches {
            let valid = |r: f32| r.is_finite() && (0.0..=MAX_SIZE).contains(&r);
            if !(valid(reach.reach) && valid(reach.support)) {
                return Err(PhysicsError::InvalidValue("grab reach"));
            }
            let joint = *self.joints.get(&key).ok_or(PhysicsError::UnknownJoint(key.0))?;
            if joint.kind != JointKind::Grab {
                return Err(PhysicsError::NotAGrab(key.0));
            }
            let home = joint_get_local_frame_a(&self.world, joint.id);
            let a = joint_get_body_a(&self.world, joint.id);
            // The body the place is kept on: the joint's own, or the hand's for a carried hold.
            let hand = carried.iter().find(|c| c.hold == key).map(|c| self.live_body(c.hand)).transpose()?;
            let xa = body_get_transform(&self.world, hand.unwrap_or(a));
            let xb = body_get_transform(&self.world, joint_get_body_b(&self.world, joint.id));
            let place = transform_world_point(xa, home.p);
            let anchor_b = transform_world_point(xb, joint_get_local_frame_b(&self.world, joint.id).p);
            let error = sub_pos(place, anchor_b);
            // The error shortened to `reach`, then its upward part raised back towards the support (8.1).
            let mut seen = within(error, reach.reach);
            if let Some(d) = down {
                let up = |v: Vec3| (-(v.x * d.x + v.y * d.y + v.z * d.z)).max(0.0);
                let raise = (up(error).min(reach.support) - up(seen)).max(0.0);
                seen = Vec3 { x: seen.x - raise * d.x, y: seen.y - raise * d.y, z: seen.z - raise * d.z };
            }
            let mut frame = home;
            let bounded = seen != error;
            if bounded {
                let cut = Vec3 { x: error.x - seen.x, y: error.y - seen.y, z: error.z - seen.z };
                let excess = inv_rotate_vector(xa.q, cut);
                frame.p = Vec3 { x: home.p.x - excess.x, y: home.p.y - excess.y, z: home.p.z - excess.z };
            }
            let mut carry = None;
            if let Some(hand) = hand {
                let on = body_get_transform(&self.world, a);
                let arm = rotate_vector(xa.q, frame.p);
                let world = &self.world;
                let velocity = sub(body_get_linear_velocity(world, hand), body_get_linear_velocity(world, a));
                let spin = sub(body_get_angular_velocity(world, hand), body_get_angular_velocity(world, a));
                carry = Some((arm, velocity, spin));
                let p = inv_rotate_vector(on.q, sub_pos(transform_world_point(xa, frame.p), on.p));
                frame = BoxTransform { p, q: inv_mul_quat(on.q, mul_quat(xa.q, frame.q)) };
            }
            if bounded || carry.is_some() {
                moved.push((joint.id, home, frame, carry));
            }
        }
        for &(id, _, frame, carry) in &moved {
            joint_set_local_frame_a(&mut self.world, id, frame);
            if carry.is_some() {
                joint_wake_bodies(&mut self.world, id);
                motor_joint_set_carry(&mut self.world, id, carry);
            }
            self.wrote_joint(id.index1 - 1);
        }
        self.world.swept_iteration_budget = self.config.swept_budget;
        // Under the canonical rules every shape and joint needs its key. Every add keys what it adds, and every restore
        // and group insert keys the world (L0: no per-step re-key); debug builds check it.
        #[cfg(debug_assertions)]
        if self.world.canonical_contact_order {
            self.assert_keyed();
        }
        // The contact caps hold for this step only in Box3D, so its world between steps (images, digests) never has
        // one.
        let capped: Vec<(BodyId, f32)> =
            self.contact_caps.iter().filter_map(|(id, &f)| self.bodies.get(id).map(|&b| (b, f))).collect();
        for &(body, force) in &capped {
            body_set_max_contact_force(&mut self.world, body, Some(force));
        }
        self.world.step(dt, self.config.sub_steps);
        self.drain_step_log();
        self.drain_went_on();
        self.note_carried(carried, riders);
        self.spread_waits();
        // A sleeping body a new static lies next to has a new contact in its record, and nothing woke it.
        for b in std::mem::take(&mut self.world.quiet_contacts) {
            if let Some(&id) = self.objects.get(&(b + 1)) {
                self.wrote(id);
            }
        }
        for &(body, _) in &capped {
            body_set_max_contact_force(&mut self.world, body, None);
        }
        for &(id, home, _, carry) in &moved {
            joint_set_local_frame_a(&mut self.world, id, home);
            if carry.is_some() {
                motor_joint_set_carry(&mut self.world, id, None);
            }
        }
        for (r, (hand, player, from, v)) in riders.iter().zip(riding) {
            let to = body_get_transform(&self.world, player).p;
            let now = body_get_linear_velocity(&self.world, player);
            let gained = sub(now, v);
            let off = sub(sub_pos(to, from), mul_sv(dt, v));
            if gained == VEC3_ZERO && off == VEC3_ZERO {
                continue;
            }
            let at = body_get_transform(&self.world, hand);
            let velocity = add(body_get_linear_velocity(&self.world, hand), gained);
            body_set_transform(&mut self.world, hand, offset_pos(at.p, off), at.q);
            body_set_linear_velocity(&mut self.world, hand, velocity);
            self.wrote(r.hand);
        }
        self.drain_couplings();
        Ok(())
    }

    /// The speed `spring` asks for per metre of error, 1/s, in a step of `dt`: Box3D's soft-constraint bias rate,
    /// `omega / (2 zeta + h omega)` at the configured sub-step `h = dt / sub_steps`. A grab whose object is `d` from
    /// its place pulls it towards it at no more than about this times `d`.
    pub fn grab_spring_rate(&self, spring: GrabSpring, dt: f32) -> f32 {
        make_soft(spring.hertz, spring.damping_ratio, dt / self.config.sub_steps as f32).bias_rate
    }

    /// Whether static geometry lies in the way of `object` moving to `to`, for a placement that must not carry a held
    /// object through a wall (world-model.md 8.1). Each of the object's shapes is swept by the move of its own centre,
    /// keeping its rotation, with Box3D's mover cast against static shapes only: a sphere or capsule as itself, a hull
    /// (a box) or a mesh as the smallest capsule about its centre, along the longest side of its bounding box, that
    /// holds every one of its points, a mesh's scaled vertices (see `mover_of`); a mesh's back is its front's shape.
    /// The mover cast passes a shape the object already touches or overlaps unless the move goes into it, so an object
    /// resting on the floor may slide along it. The answer is only yes or no, so the order in which Box3D visits shapes
    /// cannot change it.
    pub fn static_in_way(&self, object: ObjectId, to: &Pose) -> Result<bool, PhysicsError> {
        let q = exact_rotation(to)?;
        let body = self.live_body(object)?;
        if self.world.locked {
            return Err(PhysicsError::Locked);
        }
        let from = body_get_transform(&self.world, body);
        let to = BoxWorldTransform { p: pos(to.position), q };
        let filter = default_query_filter();
        let world = &self.world;
        let count = usize::try_from(body_get_shape_count(world, body)).unwrap_or(0);
        for shape in body_get_shapes(world, body, count) {
            if is_back(world, shape) {
                continue;
            }
            let Some((c1, c2, radius)) = mover_of(world, shape) else {
                continue;
            };
            let mid = Vec3 { x: 0.5 * (c1.x + c2.x), y: 0.5 * (c1.y + c2.y), z: 0.5 * (c1.z + c2.z) };
            let start = transform_world_point(from, mid);
            let translation = sub_pos(transform_world_point(to, mid), start);
            if translation.x == 0.0 && translation.y == 0.0 && translation.z == 0.0 {
                continue;
            }
            let mover = Capsule {
                center1: rotate_vector(from.q, Vec3 { x: c1.x - mid.x, y: c1.y - mid.y, z: c1.z - mid.z }),
                center2: rotate_vector(from.q, Vec3 { x: c2.x - mid.x, y: c2.y - mid.y, z: c2.z - mid.z }),
                radius,
            };
            let mut only_static = |id: ShapeId| body_get_type(world, shape_get_body(world, id)) == BodyType::Static;
            if world_cast_mover(world, start, &mover, translation, &filter, Some(&mut only_static)) < 1.0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The most force the spring of the grab under `key` applies, N: the [`GrabSpring::max_force`] it was made with.
    pub fn grab_force(&self, key: JointKey) -> Result<f32, PhysicsError> {
        if self.poisoned {
            return Err(PhysicsError::Poisoned);
        }
        let joint = *self.joints.get(&key).ok_or(PhysicsError::UnknownJoint(key.0))?;
        if joint.kind != JointKind::Grab {
            return Err(PhysicsError::NotAGrab(key.0));
        }
        Ok(motor_joint_get_max_spring_force(&self.world, joint.id))
    }

    /// The anchor of the grab under `key` on its `a` end, in `a`'s frame: where it holds its object (the object's
    /// anchor is pulled there).
    pub fn grab_anchor(&self, key: JointKey) -> Result<[f32; 3], PhysicsError> {
        if self.poisoned {
            return Err(PhysicsError::Poisoned);
        }
        let joint = *self.joints.get(&key).ok_or(PhysicsError::UnknownJoint(key.0))?;
        if joint.kind != JointKind::Grab {
            return Err(PhysicsError::NotAGrab(key.0));
        }
        let p = joint_get_local_frame_a(&self.world, joint.id).p;
        Ok([p.x, p.y, p.z])
    }

    /// All the touching contacts of `id`'s body push with at most `force` N in all from the next step on, `None`
    /// for no cap (the user's ruling of 2026-11-27 for the hands: "apply at most an impulse of 110N when hands
    /// collide with an object"). For each body it touches the force is shared evenly by their touching points, each
    /// point's normal impulse in a sub-step at most `force h / n` in every solver pass; friction and rolling
    /// resistance follow from it (Box3D's `body_set_max_contact_force`). A setting like a kinematic target: in no
    /// image, digest or state hash, so a caller sets it again after [`PhysicsWorld::restore_image`], which clears
    /// every cap; removing the body clears its own. Refuses an unbound object and a force not finite or below 0.
    pub fn set_contact_cap(&mut self, id: ObjectId, force: Option<f32>) -> Result<(), PhysicsError> {
        self.usable()?;
        self.live_body(id)?;
        match force {
            Some(f) if !(f.is_finite() && f >= 0.0) => Err(PhysicsError::InvalidValue("contact cap")),
            Some(f) => {
                self.contact_caps.insert(id, f);
                Ok(())
            }
            None => {
                self.contact_caps.remove(&id);
                Ok(())
            }
        }
    }

    /// The normal impulse the touching contacts between `a`'s and `b`'s bodies applied over the latest step, N s: the
    /// sum of their manifold points' total normal impulse (Box3D's sum over the step's sub-steps, restitution
    /// included), 0 when they don't touch. For measuring, never for play. Refuses an unbound object.
    pub fn normal_impulse_between(&self, a: ObjectId, b: ObjectId) -> Result<f32, PhysicsError> {
        let (ba, bb) = (self.live_body(a)?, self.live_body(b)?);
        if self.world.locked {
            return Err(PhysicsError::Locked);
        }
        let world = &self.world;
        let mut sum = 0.0f32;
        for c in body_get_contact_data(world, ba, usize::MAX) {
            let (x, y) = (shape_get_body(world, c.shape_id_a), shape_get_body(world, c.shape_id_b));
            if !((x == ba && y == bb) || (x == bb && y == ba)) {
                continue;
            }
            for m in &c.manifolds {
                for p in &m.points[..m.point_count as usize] {
                    sum += p.total_normal_impulse;
                }
            }
        }
        Ok(sum)
    }

    /// The cap [`PhysicsWorld::set_contact_cap`] gave `id`'s contacts, if any.
    pub fn contact_cap(&self, id: ObjectId) -> Option<f32> {
        self.contact_caps.get(&id).copied()
    }

    /// The anchor of the grab under `key` on its object (`b`), in the object's frame: the point of the object its
    /// spring pulls to [`PhysicsWorld::grab_anchor`].
    pub fn grab_object_anchor(&self, key: JointKey) -> Result<[f32; 3], PhysicsError> {
        if self.poisoned {
            return Err(PhysicsError::Poisoned);
        }
        let joint = *self.joints.get(&key).ok_or(PhysicsError::UnknownJoint(key.0))?;
        if joint.kind != JointKind::Grab {
            return Err(PhysicsError::NotAGrab(key.0));
        }
        let p = joint_get_local_frame_b(&self.world, joint.id).p;
        Ok([p.x, p.y, p.z])
    }

    /// The point of `object` nearest `point` (a position as [`PhysicsWorld::pose`] gives them), in the object's own
    /// frame: `point` itself if it lies in or on one of the object's shapes. A grab holds its object by it, the point
    /// the hand took hold of (the user's ruling of 2026-11-27: "grab them by the point i grab"). A
    /// sphere, capsule or hull (a box) by Box3D's GJK distance; a mesh by the box of its scaled vertices, as the mover
    /// and the pick take a mesh, its back skipped; so a point inside a concave mesh's box but outside its triangles
    /// counts as inside, and answers itself, which may lie in empty space. Among several shapes the nearest wins, the
    /// first in the body's shape order on a tie; a body with no shape answers its origin. Computed in the object's
    /// frame, so the same wherever the object is.
    pub fn nearest_point(&self, object: ObjectId, point: [f64; 3]) -> Result<[f32; 3], PhysicsError> {
        position(&point, "nearest point")?;
        let body = self.live_body(object)?;
        let world = &self.world;
        let xf = body_get_transform(world, body);
        let q = inv_rotate_vector(xf.q, sub_pos(pos(point), xf.p));
        let count = usize::try_from(body_get_shape_count(world, body)).unwrap_or(0);
        let mut best: Option<(f32, Vec3)> = None;
        for shape in body_get_shapes(world, body, count) {
            if is_back(world, shape) {
                continue;
            }
            let Some((d, at)) = nearest_on(world, shape, q) else { continue };
            if d <= 0.0 {
                return Ok([q.x, q.y, q.z]);
            }
            if best.is_none_or(|(b, _)| d < b) {
                best = Some((d, at));
            }
        }
        Ok(best.map_or([0.0; 3], |(_, p)| [p.x, p.y, p.z]))
    }

    /// The hard contacts of the latest step ([`Hit`]), in content order: by the pair of sides (object, shape place),
    /// the lesser first, then point, normal and speed by their bits. Box3D's own order is by contact id, which depends
    /// on history (L0's sorted events), so this is the same for equal content however it was reached. Empty before
    /// the first step and after any restore (an image, a transfer, groups), until the next step. Reading them changes nothing. Read them
    /// right after the step: the events name shapes, so a body removed since then drops its hits (@design-reviewer's
    /// nit on ef7f9b7c).
    pub fn hits(&self) -> Vec<Hit> {
        let events = &self.world.contact_hit_events;
        let mut out = Vec::with_capacity(events.len());
        for e in events {
            let (Some((a, shape_a)), Some((b, shape_b))) = (self.side(e.shape_id_a), self.side(e.shape_id_b)) else {
                continue;
            };
            out.push(Hit {
                a,
                b,
                shape_a,
                shape_b,
                point: from_pos(e.point),
                normal: [e.normal.x, e.normal.y, e.normal.z],
                speed: e.approach_speed,
            });
        }
        out.sort_by_cached_key(|h| {
            let (x, y) = ((h.a, h.shape_a), (h.b, h.shape_b));
            (x.min(y), x.max(y), h.point.map(f64::to_bits), h.normal.map(f32::to_bits), h.speed.to_bits())
        });
        out
    }

    /// A shape's body's object and the shape's place in its body's [`BodyDesc::shapes`].
    fn side(&self, shape: ShapeId) -> Option<(ObjectId, u32)> {
        // A shape removed since the step (a write-back of its group reuses the slot under a new generation) is no
        // longer the one the event named: its event is dropped, never read as the new shape's (@design-reviewer).
        if !shape_is_valid(&self.world, shape) {
            return None;
        }
        let body = shape_get_body(&self.world, shape);
        let object = *self.objects.get(&body.index1)?;
        // Box3D lists a body's shapes newest first. A mesh shape's back (both sides) comes right after its front and
        // shares its place: the place is how many fronts are older, less one for a back (its own front is older).
        let count = usize::try_from(body_get_shape_count(&self.world, body)).unwrap_or(0);
        let shapes = body_get_shapes(&self.world, body, count);
        let at = shapes.iter().position(|&s| s == shape)?;
        let older_fronts = shapes[at + 1..].iter().filter(|&&s| !is_back(&self.world, s)).count();
        let place = if is_back(&self.world, shape) { older_fronts.checked_sub(1)? } else { older_fronts };
        Some((object, place as u32))
    }

    /// Box3D's state hash: every body's transform and velocities (the C reference's hash,
    /// which the spikes' traces record). Refused while poisoned.
    pub fn box3d_hash(&self) -> Result<u64, PhysicsError> {
        self.usable()?;
        Ok(hash_world_state(&self.world))
    }

    /// The per-frame state hash (design 9.1): [`Self::box3d_hash`] (body transforms and
    /// velocities) plus the binding and joint tables. XXH64 (pe-core), so it composes with the
    /// sim store's hash. It does not cover sleep timers, contact caches, warm starts, islands or
    /// the settings; [`Self::check_hash`] covers the whole state. Refused while poisoned.
    pub fn state_hash(&self) -> Result<u64, PhysicsError> {
        self.not_parked()?;
        let mut h = pe_core::hash::Hasher::new(0);
        h.write_u64(self.box3d_hash()?);
        h.write_u64(self.bodies.len() as u64);
        for (id, body) in &self.bodies {
            h.write(&id.to_u128().to_le_bytes());
            h.write_u32(body.index1 as u32);
            h.write_u32(body.generation as u32);
        }
        h.write_u64(self.joints.len() as u64);
        for (key, joint) in self.joints.iter() {
            h.write_u64(key.0);
            h.write_u32(joint.id.index1 as u32);
            h.write_u32(joint.id.generation as u32);
            h.write_u32(joint.kind as u32);
        }
        h.write_u64(self.players.len() as u64);
        let mut bytes = Vec::with_capacity(crate::player::PlayerState::BYTES);
        for (id, state) in &self.players {
            h.write(&id.to_u128().to_le_bytes());
            bytes.clear();
            state.put(&mut bytes);
            h.write(&bytes);
        }
        Ok(h.finish())
    }

    // ---------------------------------------------------------------------------------------
    // Sim store
    // ---------------------------------------------------------------------------------------

    /// Write every bound body's pose into its object's `Transform` in `store`. The physics
    /// world's origin is the corner of level-0 chunk `origin`, so a body at physics position
    /// `p` is at world position `origin + p`.
    ///
    /// * A root object (no transformed ancestor) gets that position rebased into its own chunk.
    /// * An object under a frame gets the local transform that puts it there in its frame's
    ///   current world transform. Objects are written ancestors first (by depth, then id), so a
    ///   bound frame has moved before its children are placed in it.
    /// * Scale is kept as it is: physics does not read it (colliders come from [`BodyDesc`]).
    /// * Bound objects without a `Transform` are skipped.
    /// * An object whose pose the sim store refuses (outside its limits, for example under a
    ///   frame scaled near zero) keeps its transform and is listed in
    ///   [`WriteBack::refused`]; the others are still written (review P22R-7). Each transform
    ///   is written whole or not at all.
    pub fn write_root_transforms(&self, store: &mut SimStore, origin: [i64; 3]) -> Result<WriteBack, PhysicsError> {
        if self.poisoned {
            return Err(PhysicsError::Poisoned);
        }
        let depth = |store: &SimStore, mut id: ObjectId| {
            let mut d = 0u32;
            while let Some(p) = store.parent(id) {
                d += 1;
                id = p;
            }
            d
        };
        let mut order: Vec<(u32, ObjectId, BodyId)> = self
            .bodies
            .iter()
            .filter(|&(&id, _)| store.exists(id) && store.has::<Transform>(id))
            .map(|(&id, &body)| (depth(store, id), id, body))
            .collect();
        order.sort_unstable_by_key(|&(d, id, _)| (d, id));

        let mut out = WriteBack::default();
        for &(_, id, body) in &order {
            match self.place(store, id, body, origin) {
                Some(t) => {
                    *store.get_mut::<Transform>(id).expect("filtered above") = t;
                    out.written += 1;
                }
                None => out.refused.push(id),
            }
        }
        Ok(out)
    }

    /// The transform that puts `id` at `body`'s pose (see [`Self::write_root_transforms`]).
    fn place(&self, store: &SimStore, id: ObjectId, body: BodyId, origin: [i64; 3]) -> Option<Transform> {
        let current = *store.get::<Transform>(id).expect("checked by the caller");
        let xf = body_get_transform(&self.world, body);
        let p = [xf.p.x as f64, xf.p.y as f64, xf.p.z as f64];
        let rot = [xf.q.v.x, xf.q.v.y, xf.q.v.z, xf.q.s];
        let frame = store.frame_of(id);
        let t = match frame {
            None => Transform { chunk: origin, pos: p, rot, scale: current.scale, _pad: 0 }.rebased(),
            Some(f) => {
                let fw = store.world_transform(f).expect("a frame has a Transform");
                // `origin`'s corner moved by the body's region-frame position: the wall's own operations.
                let pos = pe_core::Pos::at_chunk(origin).ok()?.checked_add(pe_core::Offset(p)).ok()?;
                let target = WorldTransform { pos, rot, scale: [1.0; 3] };
                Transform { scale: current.scale, ..target.local_in(Some(&fw)) }
            }
        };
        t.validate(frame.is_some()).is_ok().then_some(t)
    }
}

/// What [`PhysicsWorld::write_root_transforms`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[must_use = "refused objects keep their old transforms"]
pub struct WriteBack {
    /// Transforms written.
    pub written: usize,
    /// Objects whose pose the sim store refused, in write order; their transforms are unchanged.
    pub refused: Vec<ObjectId>,
}
