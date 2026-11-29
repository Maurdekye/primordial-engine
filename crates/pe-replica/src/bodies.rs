//! Bodies: the world model's physical objects as pe-physics bodies (replica.md 2.1, 3.2).
//!
//! Everything here is a function of the world model's rows and the physics state, applied in id order, so every
//! replica makes the same calls in the same order. A refused physics call is a fault, counted and reported; it never
//! panics and never stops the frame (3.1). So is a physical object the world model cannot build ([`Unbuildable`]):
//! it has no body (2.1).

use pe_physics::{BodyDesc, BodyKind as PhysicsKind, Geometry, PhysicsError, PhysicsWorld, Pose, Push, ShapeDesc};
use pe_seams::{Hash, ObjectId, Pos};

use crate::world::{BodyKind, BodyRow, Change, PushFx, ShapePart, ShapeRow, Unbuildable, WorldModel};

const IDENTITY: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// A body's description from its row, placed relative to the domain's physics origin, at rest.
pub fn desc(row: &BodyRow, origin: Pos) -> BodyDesc {
    let kind = match row.kind {
        BodyKind::Static => PhysicsKind::Static,
        BodyKind::Kinematic => PhysicsKind::Kinematic,
        BodyKind::Dynamic => PhysicsKind::Dynamic,
    };
    let mut d = BodyDesc::new(kind, (row.pos - origin).0).with_rotation(row.rotation);
    d.linear_damping = row.linear_damping;
    d.angular_damping = row.angular_damping;
    d.gravity_scale = row.gravity_scale;
    d.bullet = row.bullet;
    d.enable_sleep = row.may_sleep;
    for part in &row.shapes {
        d = d.with_shape(shape(part, row));
    }
    d
}

fn shape(part: &ShapePart, row: &BodyRow) -> ShapeDesc {
    let geometry = match part.shape {
        ShapeRow::Sphere { center, radius } => Geometry::Sphere { center, radius },
        ShapeRow::Capsule { center1, center2, radius } => Geometry::Capsule { center1, center2, radius },
        ShapeRow::Box { center, rotation, half_extents } if center == [0.0; 3] && rotation == IDENTITY => {
            Geometry::Box { half_extents }
        }
        // pe-physics's box is centred on its body, unturned. A compound child's box, offset or turned, becomes the
        // hull of its eight corners: the same solid, and the same on every replica.
        ShapeRow::Box { center, rotation, half_extents } => {
            Geometry::Hull { points: corners(center, rotation, half_extents) }
        }
        // One side only: whether a mesh collides from behind too is the user's choice, not made yet (CCD part 2 C).
        ShapeRow::Mesh { ref mesh, scale } => Geometry::Mesh { mesh: mesh.clone(), scale, both_sides: false },
        ShapeRow::Hull { ref points } => Geometry::Hull { points: points.clone() },
    };
    let mut shape = ShapeDesc::new(geometry)
        .with_density(part.density)
        .with_friction(row.friction)
        .with_restitution(row.restitution);
    shape.rolling_resistance = row.rolling_resistance;
    shape
}

fn corners(center: [f32; 3], rotation: [f32; 4], half: [f32; 3]) -> Vec<[f32; 3]> {
    (0..8u8)
        .map(|i| {
            let sign = |bit: u8, h: f32| if i & bit == 0 { -h } else { h };
            let r = rotate(rotation, [sign(1, half[0]), sign(2, half[1]), sign(4, half[2])]);
            [center[0] + r[0], center[1] + r[1], center[2] + r[2]]
        })
        .collect()
}

/// `v` turned by the unit quaternion `q = [x, y, z, w]`: v + 2w (u x v) + 2 u x (u x v), with u = (x, y, z).
fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let u = [q[0], q[1], q[2]];
    let t = cross(u, v).map(|c| 2.0 * c);
    let ut = cross(u, t);
    [v[0] + q[3] * t[0] + ut[0], v[1] + q[3] * t[1] + ut[1], v[2] + q[3] * t[2] + ut[2]]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// A refused physics call, or a physical object the world model cannot build (2.1): either is one fault. A body whose
/// blob this machine lacks is not one: it is a local condition, counted apart ([`Unbuildable::BlobAbsent`]).
enum Fault {
    Fault,
    Absent(Hash),
}

impl From<PhysicsError> for Fault {
    fn from(_: PhysicsError) -> Fault {
        Fault::Fault
    }
}

impl From<Unbuildable> for Fault {
    fn from(why: Unbuildable) -> Fault {
        match why {
            Unbuildable::BlobAbsent { blob } => Fault::Absent(blob),
            _ => Fault::Fault,
        }
    }
}

/// What [`reconcile`] met besides the changes it made.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    /// Physics calls refused, and bodies the world model cannot build.
    pub faults: u32,
    /// Bodies it could not build because this machine lacks a blob of theirs, with the blob, in the given order.
    pub absent: Vec<(ObjectId, Hash)>,
}

/// Where [`reconcile`] reads each changed object's body row: the world model ([`WorldModel::body`]), or rows recorded
/// from it ([`RecordedRows`], track R's shadow group replay).
pub trait BodyRows {
    fn body(&self, id: ObjectId) -> Result<Option<BodyRow>, Unbuildable>;
    /// A player body's feet, from its `Player` row (a placed player lands there, world-model.md 8.2).
    fn player_feet(&self, id: ObjectId) -> Option<Pos>;
}

impl<W: WorldModel + ?Sized> BodyRows for W {
    fn body(&self, id: ObjectId) -> Result<Option<BodyRow>, Unbuildable> {
        WorldModel::body(self, id)
    }

    fn player_feet(&self, id: ObjectId) -> Option<Pos> {
        self.players().into_iter().find(|r| r.body == id).map(|r| r.feet)
    }
}

/// Body rows as the world model gave them when a reconcile read them (crate::reach_probe's shadow): an object not
/// recorded has none. It also holds each placed player body's feet.
#[derive(Clone, Debug, Default)]
pub struct RecordedRows {
    pub rows: std::collections::BTreeMap<ObjectId, Result<Option<BodyRow>, Unbuildable>>,
    pub feet: std::collections::BTreeMap<ObjectId, Pos>,
}

impl BodyRows for RecordedRows {
    fn body(&self, id: ObjectId) -> Result<Option<BodyRow>, Unbuildable> {
        self.rows.get(&id).cloned().unwrap_or(Ok(None))
    }

    fn player_feet(&self, id: ObjectId) -> Option<Pos> {
        self.feet.get(&id).copied()
    }
}

/// Bring the physics in line with what an entry or a logic stage changed (3.2), in the given order (id order).
pub fn reconcile<W: BodyRows + ?Sized>(
    world: &W,
    physics: &mut PhysicsWorld,
    origin: Pos,
    changed: &[(ObjectId, Change)],
) -> Reconciled {
    let mut out = Reconciled::default();
    for &(id, change) in changed {
        let done = match change {
            Change::Created => create(world, physics, origin, id),
            Change::Removed => remove(physics, id).map_err(Fault::from),
            Change::Rebuilt => rebuild(world, physics, origin, id),
            Change::Teleported => teleport(world, physics, origin, id),
            Change::Velocity { linear, angular } if physics.has_body(id) => {
                physics.set_velocity(id, linear, angular).map_err(Fault::from)
            }
            Change::Velocity { .. } | Change::Reparented => Ok(()),
            Change::Placed => place(world, physics, origin, id),
        };
        match done {
            Ok(()) => {}
            Err(Fault::Fault) => out.faults += 1,
            Err(Fault::Absent(blob)) => out.absent.push((id, blob)),
        }
    }
    out
}

/// A placed player body (world-model.md 8.2): its player at the row's feet, at rest ([`crate::players::respawn`]). A
/// body the rows no longer list, or with no player yet, is left to `players::sync` before the moves.
fn place<W: BodyRows + ?Sized>(world: &W, physics: &mut PhysicsWorld, origin: Pos, id: ObjectId) -> Result<(), Fault> {
    if !physics.is_player(id) {
        return Ok(());
    }
    let Some(feet) = world.player_feet(id) else { return Ok(()) };
    crate::players::respawn(physics, id, (feet - origin).0).map_err(Fault::from)
}

/// Created, or became physical: a body at its world transform, at rest. One the world model cannot build gets none.
fn create<W: BodyRows + ?Sized>(world: &W, physics: &mut PhysicsWorld, origin: Pos, id: ObjectId) -> Result<(), Fault> {
    remove(physics, id)?;
    match world.body(id)? {
        Some(row) => Ok(physics.add_body(id, &desc(&row, origin))?),
        None => Ok(()),
    }
}

/// `id`'s row, if it is physical and can be built. One that is not physical loses any body it has; so does one the
/// world model cannot build, which is a fault (2.1).
fn row_or_remove<W: BodyRows + ?Sized>(
    world: &W,
    physics: &mut PhysicsWorld,
    id: ObjectId,
) -> Result<Option<BodyRow>, Fault> {
    let row = world.body(id);
    if !matches!(row, Ok(Some(_))) {
        remove(physics, id)?;
    }
    Ok(row?)
}

fn remove(physics: &mut PhysicsWorld, id: ObjectId) -> Result<(), PhysicsError> {
    if physics.has_body(id) { physics.remove_body(id) } else { Ok(()) }
}

/// Its shapes, body fields or scale changed: rebuilt, keeping the pose and velocities a moving body has in the
/// physics. A static body takes its row's pose, which is how an ancestor's move reaches it.
fn rebuild<W: BodyRows + ?Sized>(
    world: &W,
    physics: &mut PhysicsWorld,
    origin: Pos,
    id: ObjectId,
) -> Result<(), Fault> {
    let Some(row) = row_or_remove(world, physics, id)? else {
        return Ok(());
    };
    if !physics.has_body(id) {
        return create(world, physics, origin, id);
    }
    let (pose, (linear, angular)) = (physics.pose(id)?, physics.velocity(id)?);
    physics.remove_body(id)?;
    let mut d = desc(&row, origin);
    if row.kind != BodyKind::Static {
        d.position = pose.position;
        d.rotation = pose.rotation;
        d.linear_velocity = linear;
        d.angular_velocity = angular;
    }
    Ok(physics.add_body(id, &d)?)
}

/// An edit set its transform: exactly the new pose, velocities kept, awake, contact history reset (`set_state`). A
/// static body cannot be moved in place, so it is rebuilt at the new pose.
fn teleport<W: BodyRows + ?Sized>(
    world: &W,
    physics: &mut PhysicsWorld,
    origin: Pos,
    id: ObjectId,
) -> Result<(), Fault> {
    let Some(row) = row_or_remove(world, physics, id)? else {
        return Ok(());
    };
    if !physics.has_body(id) || row.kind == BodyKind::Static {
        return rebuild(world, physics, origin, id);
    }
    let (linear, angular) = physics.velocity(id)?;
    Ok(physics.set_state(id, Pose { position: (row.pos - origin).0, rotation: row.rotation }, linear, angular)?)
}

/// The single-pass merge's put-back (pe-world `World::put_back`): each of `bodies` moves as it does in `from`, O's
/// physics just before the entry. Its linear and angular velocity become O's. A body that either side lacks is skipped,
/// as is one already moving so. Returns the faults: a velocity O's physics can't give or W's refuses.
///
/// **Order** (@engine-architect): `put_back`, then the put-back footprint's own reconcile (so a body it creates or
/// rebuilds is in W's physics), then `copy_motion`, then the entry's effects. Called before that reconcile, a created
/// body is skipped and keeps its desc velocity.
///
/// Not copied [I]: the sleep state and timer (pe-physics has no setter that puts a body to sleep; a non-zero
/// velocity wakes it, as in O), and contact history (rebuilt by the next step, as after any teleport). So a body
/// asleep in O but awake in W gets O's zero velocity and stays awake on W's timer: it falls asleep at another frame
/// than in O. Every replica merges alike, so they don't split; it is a difference from a full replay, limited to sleep
/// and timers, and its fix is pe-physics's (a separate item).
pub fn copy_motion(physics: &mut PhysicsWorld, from: &PhysicsWorld, bodies: &[ObjectId]) -> u32 {
    let mut faults = 0;
    for &id in bodies {
        if !physics.has_body(id) || !from.has_body(id) {
            continue;
        }
        let Ok((linear, angular)) = from.velocity(id) else {
            faults += 1;
            continue;
        };
        if physics.velocity(id).is_ok_and(|v| v == (linear, angular)) {
            continue;
        }
        // A static body's velocity is zero on both sides, so it was skipped above.
        if physics.set_velocity(id, linear, angular).is_err() {
            faults += 1;
        }
    }
    faults
}

/// One push through pe-physics's bounded `push`. A push on an object that has no body does nothing.
pub fn push(physics: &mut PhysicsWorld, origin: Pos, p: &PushFx) -> Result<(), PhysicsError> {
    if !physics.has_body(p.object) {
        return Ok(());
    }
    let push = match p.at {
        None => Push::Impulse(p.impulse),
        Some(at) => Push::ImpulseAt { impulse: p.impulse, point: (at - origin).0 },
    };
    physics.push(p.object, push)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_motion_gives_w_o_s_velocities_and_skips_what_either_lacks() {
        let config = pe_physics::PhysicsConfig { gravity: [0.0; 3], ..pe_physics::PhysicsConfig::engine() };
        let ball = |x: f64| {
            BodyDesc::new(PhysicsKind::Dynamic, [x, 1.0, 0.0])
                .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.2 }))
        };
        let (a, b, c) = (ObjectId::from_u128(1), ObjectId::from_u128(2), ObjectId::from_u128(3));
        let mut o = PhysicsWorld::new(config).unwrap();
        let mut w = PhysicsWorld::new(config).unwrap();
        for (id, x) in [(a, 0.0), (b, 2.0)] {
            o.add_body(id, &ball(x)).unwrap();
            w.add_body(id, &ball(x)).unwrap();
        }
        w.add_body(c, &ball(4.0)).unwrap();
        o.set_velocity(a, [3.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap();
        w.set_velocity(b, [0.0, 0.0, -2.0], [0.0; 3]).unwrap();
        w.set_velocity(c, [1.0, 0.0, 0.0], [0.0; 3]).unwrap();
        assert_eq!(copy_motion(&mut w, &o, &[a, b, c, ObjectId::from_u128(9)]), 0);
        assert_eq!(w.velocity(a).unwrap(), o.velocity(a).unwrap());
        assert_eq!(w.velocity(b).unwrap(), ([0.0; 3], [0.0; 3]), "b is at rest in O");
        assert_eq!(w.velocity(c).unwrap(), ([1.0, 0.0, 0.0], [0.0; 3]), "O has no c: W's own stays");
    }

    #[test]
    fn a_turned_box_becomes_the_hull_of_its_corners() {
        // A quarter turn about y maps x to -z.
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let c = corners([1.0, 0.0, 0.0], [0.0, s, 0.0, s], [2.0, 1.0, 0.5]);
        assert_eq!(c.len(), 8);
        let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-5);
        // The corner (+2, +1, +0.5) turns to (+0.5, +1, -2), then moves by the centre.
        assert!(c.iter().any(|&p| near(p, [1.5, 1.0, -2.0])), "{c:?}");
        assert!(c.iter().any(|&p| near(p, [0.5, -1.0, 2.0])), "{c:?}");
    }
}
