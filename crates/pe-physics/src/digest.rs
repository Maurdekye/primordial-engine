//! Per-body physics digests: the half of the physics in a root that localizes a divergence to one body
//! (docs/spec/replica.md 5.1).
//!
//! A digest covers what one body carries: its pose bits, its velocities, its awake flag and sleep timer, and the
//! touching contacts it covers, manifold by manifold, point by point ([`covers`]). Each touching pair is covered
//! once: by its lower id between two non-static bodies, and by the non-static body when the other is static. A
//! static body's digest covers no contacts, so it never sums the contacts of the groups resting on it (re-solve step
//! 4: a masked root composes the reached groups' state with the replaced history's other groups). A contact with a
//! body that has no object id (the grab anchor, which is not bound) is in neither side's digest;
//! [`PhysicsWorld::check_hash`] covers it.
//!
//! **Equal digests do not mean equal futures.** A step also reads state that belongs to no body:
//! - the id pools;
//! - the constraint graph's colours;
//! - solver-set membership and order;
//! - islands and the broad-phase trees;
//! - the caches of contacts that are not touching.
//!
//! Only [`PhysicsWorld::check_hash`] covers all of it. A replica's root carries both: the digests to name the bodies
//! that differ, the check hash to make the root complete.

use box3d_rust::body::{
    body_get_angular_velocity, body_get_contact_capacity, body_get_contact_data, body_get_linear_velocity,
    body_get_transform, body_is_awake,
};
use box3d_rust::core::NULL_INDEX;
use box3d_rust::id::BodyId;
use box3d_rust::manifold::Manifold;
use box3d_rust::math_functions::{Vec3, WorldTransform};
use box3d_rust::types::BodyType;
use box3d_rust::world::World;
use pe_core::ids::ObjectId;

use crate::error::PhysicsError;
use crate::world::PhysicsWorld;

/// The context of pe-core's commit hasher (BLAKE3 key derivation), in pe-core's "pe.…" convention, so a body digest
/// cannot be confused with another BLAKE3 use (chunks-reviewer's note 3 on the port).
const BODY_DIGEST_CONTEXT: &str = "pe.body";

/// The 256-bit digest of one body's physics state (see the module documentation for what it covers).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BodyDigest(pub [u8; 32]);

impl std::fmt::Display for BodyDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl std::fmt::Debug for BodyDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BodyDigest({self})")
    }
}

struct Writer(pe_core::commit::Hasher);

impl Writer {
    fn u8(&mut self, v: u8) {
        self.0.write(&[v]);
    }
    fn u32(&mut self, v: u32) {
        self.0.write(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.write(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.0.write(&v.to_bits().to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.0.write(&v.to_bits().to_le_bytes());
    }
    fn vec3(&mut self, v: Vec3) {
        self.f32(v.x);
        self.f32(v.y);
        self.f32(v.z);
    }
    fn id(&mut self, id: ObjectId) {
        self.0.write(&id.to_u128().to_le_bytes());
    }
}

/// The position of shape `shape` in its body's shape list: the order the body's shapes were created in, which is
/// the same on every replica that built the body the same way.
fn shape_position(world: &World, shape: usize) -> u32 {
    let body = world.shapes[shape].body_id as usize;
    let mut s = world.bodies[body].head_shape_id;
    let mut position = 0;
    while s != NULL_INDEX {
        if s as usize == shape {
            return position;
        }
        position += 1;
        s = world.shapes[s as usize].next_shape_id;
    }
    u32::MAX
}

/// Whether the digest of body `own` (Box3D index, object `own_id`) covers its touching contact with body `other`
/// (`other_id`): never for a static body; always with a static one; otherwise by the lower id. Each touching pair is
/// covered by exactly one side (two static bodies never touch).
fn covers(world: &World, own: usize, own_id: ObjectId, other: usize, other_id: ObjectId) -> bool {
    let is_static = |b: usize| world.bodies[b].type_ == BodyType::Static;
    if is_static(own) {
        return false;
    }
    covered_by(own_id, other_id, is_static(other))
}

/// [`covers`] for a body that isn't static.
pub(crate) fn covered_by(own: ObjectId, other: ObjectId, other_static: bool) -> bool {
    other_static || other > own
}

/// What a body's digest covers besides its contacts.
pub(crate) struct Parts {
    pub transform: WorldTransform,
    pub linear: Vec3,
    pub angular: Vec3,
    pub awake: bool,
    pub sleep_time: f32,
}

/// A touching contact a body's digest covers.
pub(crate) struct Covered<M> {
    pub other: ObjectId,
    /// The shapes' places on their bodies ([`shape_position`]).
    pub own_shape: u32,
    pub other_shape: u32,
    /// Whether this body's shape is Box3D's shape A.
    pub is_a: bool,
    pub manifolds: M,
}

/// The digest of body `id` ([`PhysicsWorld::body_digests`] says what it covers): of one in a world and of one in a saved
/// state alike.
pub(crate) fn digest_of<M: AsRef<[Manifold]>>(id: ObjectId, b: &Parts, mut contacts: Vec<Covered<M>>) -> BodyDigest {
    HASHED.set(HASHED.get() + 1);
    let mut w = Writer(pe_core::commit::Hasher::new(BODY_DIGEST_CONTEXT));
    w.id(id);
    w.f64(b.transform.p.x);
    w.f64(b.transform.p.y);
    w.f64(b.transform.p.z);
    w.vec3(b.transform.q.v);
    w.f32(b.transform.q.s);
    w.vec3(b.linear);
    w.vec3(b.angular);
    w.u8(b.awake as u8);
    w.f32(b.sleep_time);
    contacts.sort_by_key(|c| (c.other, c.own_shape, c.other_shape));
    w.u32(contacts.len() as u32);
    for c in &contacts {
        w.id(c.other);
        w.u32(c.own_shape);
        w.u32(c.other_shape);
        w.u8(c.is_a as u8);
        w.u32(c.manifolds.as_ref().len() as u32);
        for m in c.manifolds.as_ref() {
            w.vec3(m.normal);
            w.f32(m.twist_impulse);
            w.vec3(m.friction_impulse);
            w.vec3(m.rolling_impulse);
            w.i32(m.point_count);
            for p in m.points.iter().take(m.point_count.clamp(0, m.points.len() as i32) as usize) {
                w.vec3(p.anchor_a);
                w.vec3(p.anchor_b);
                w.f32(p.separation);
                w.f32(p.base_separation);
                w.f32(p.normal_impulse);
                w.f32(p.total_normal_impulse);
                w.f32(p.normal_velocity);
                w.u32(p.feature_id);
                w.i32(p.triangle_index);
                w.u8(p.persisted as u8);
            }
        }
    }
    BodyDigest(w.0.finish().0)
}

thread_local! {
    static HASHED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many body digests this thread has taken: for the tests of who pays for how many.
#[doc(hidden)]
pub fn digests_taken() -> u64 {
    HASHED.get()
}

/// Two bodies, as [`PhysicsWorld::digest_coverage`] names a touching pair.
type Pair = (ObjectId, ObjectId);

impl PhysicsWorld {
    /// Every bound body's [`BodyDigest`], in id order.
    ///
    /// The contacts a body's digest covers are its touching contacts with static bodies and with non-static bodies of
    /// a higher id; a static body's covers none ([`covers`]). They are taken in a canonical order: the other body's
    /// id, then this body's shape position, then the other's. Each carries:
    /// - which side this body is (Box3D's shape A or B);
    /// - per manifold: the normal and the friction, twist and rolling impulses;
    /// - per point: the anchors, separations, impulses, normal velocity, feature id, triangle index and the
    ///   persisted flag.
    ///
    /// Refused while poisoned or stepping.
    pub fn body_digests(&self) -> Result<Vec<(ObjectId, BodyDigest)>, PhysicsError> {
        self.digests(self.bodies.iter().map(|(&id, &body)| (id, body)))
    }

    /// [`Self::body_digests`] of `ids` alone, in their order: the same digests, at the cost of those bodies. An id with
    /// no body here is left out.
    pub fn body_digests_of(
        &self,
        ids: impl IntoIterator<Item = ObjectId>,
    ) -> Result<Vec<(ObjectId, BodyDigest)>, PhysicsError> {
        self.digests(ids.into_iter().filter_map(|id| Some((id, *self.bodies.get(&id)?))))
    }

    fn digests(
        &self,
        of: impl Iterator<Item = (ObjectId, BodyId)>,
    ) -> Result<Vec<(ObjectId, BodyDigest)>, PhysicsError> {
        self.usable()?;
        let world = &self.world;
        let mut out = Vec::with_capacity(of.size_hint().0);
        for (id, body) in of {
            let index = (body.index1 - 1) as usize;
            let capacity = body_get_contact_capacity(world, body).max(0) as usize;
            let mut contacts: Vec<Covered<Vec<Manifold>>> = Vec::new();
            for cd in body_get_contact_data(world, body, capacity) {
                let shape_a = (cd.shape_id_a.index1 - 1) as usize;
                let shape_b = (cd.shape_id_b.index1 - 1) as usize;
                let is_a = world.shapes[shape_a].body_id as usize == index;
                let (own, other) = if is_a { (shape_a, shape_b) } else { (shape_b, shape_a) };
                // Bodies that are not bound (the grab anchor) have none.
                let Some(&other_id) = self.objects.get(&(world.shapes[other].body_id + 1)) else {
                    continue;
                };
                if !covers(world, index, id, world.shapes[other].body_id as usize, other_id) {
                    continue;
                }
                let (own_shape, other_shape) = (shape_position(world, own), shape_position(world, other));
                contacts.push(Covered { other: other_id, own_shape, other_shape, is_a, manifolds: cd.manifolds });
            }
            let parts = Parts {
                transform: body_get_transform(world, body),
                linear: body_get_linear_velocity(world, body),
                angular: body_get_angular_velocity(world, body),
                // One that stands still is as it was when it stopped (still.rs).
                awake: body_is_awake(world, body) || box3d_rust::solver_set::stands(world, body.index1 - 1),
                sleep_time: world.bodies[index].sleep_time,
            };
            out.push((id, digest_of(id, &parts, contacts)));
        }
        Ok(out)
    }

    /// The touching pairs between bound bodies, each as (the body whose digest covers it, the other), in order, and
    /// every touching pair as seen from both sides (lower id first), deduplicated: for the coverage test (each pair
    /// covered exactly once).
    #[doc(hidden)]
    pub fn digest_coverage(&self) -> (Vec<Pair>, Vec<Pair>) {
        let world = &self.world;
        let mut owner: Vec<Option<ObjectId>> = vec![None; world.bodies.len()];
        for (&id, body) in &self.bodies {
            if let Some(slot) = owner.get_mut((body.index1 - 1) as usize) {
                *slot = Some(id);
            }
        }
        let (mut covered, mut all) = (Vec::new(), Vec::new());
        for (&id, &body) in &self.bodies {
            let index = (body.index1 - 1) as usize;
            let capacity = body_get_contact_capacity(world, body).max(0) as usize;
            for cd in body_get_contact_data(world, body, capacity) {
                let (a, b) = ((cd.shape_id_a.index1 - 1) as usize, (cd.shape_id_b.index1 - 1) as usize);
                let other = if world.shapes[a].body_id as usize == index { b } else { a };
                let other_body = world.shapes[other].body_id as usize;
                let Some(other_id) = owner.get(other_body).copied().flatten() else { continue };
                all.push((id.min(other_id), id.max(other_id)));
                if covers(world, index, id, other_body, other_id) {
                    covered.push((id, other_id));
                }
            }
        }
        covered.sort_unstable();
        all.sort_unstable();
        all.dedup();
        (covered, all)
    }
}
