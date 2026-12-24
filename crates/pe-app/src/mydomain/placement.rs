use std::sync::Arc;

use glam::DVec3;
use pe_seams::{ObjectId, Pos};
use pe_sim::transform::rotate;
use pe_sim::{ComponentId, SimStore, Transform, WorldTransform};
use pe_world::components::{Collider, Renderer, engine_registry, ids, outline, shape_kind};
use pe_world::content::Content;

use super::TakeOutPose;

/// Extra room beyond the player's capsule, so the near edge is within reach without intersecting the player.
const BODY_GAP: f64 = 0.40;

/// The bounds of what's solid and what's drawn, without what is switched off, in the content's authored orientation, with
/// the root's position at the origin.
/// Composition uses the same hierarchy rules as the live world, including rotated and scaled children.
pub(super) fn shape_bounds(content: &Content) -> Option<(DVec3, DVec3)> {
    let mut store = SimStore::new(Arc::new(engine_registry()), 0);
    let id = |i: u32| ObjectId::from_u128(u128::from(i) + 1);
    for (i, item) in content.items.iter().enumerate() {
        let object = id(i as u32);
        store.create(object).ok()?;
        if let Some(parent) = item.parent {
            store.set_parent(object, Some(id(parent)), None).ok()?;
        }
        for (component, bytes) in &item.rows {
            if [ComponentId::TRANSFORM, ids::COLLIDER, ids::RENDERER, ids::ACTIVE].contains(component) {
                store.insert_raw(*component, object, bytes).ok()?;
            }
        }
        if item.parent.is_none()
            && let Some(t) = store.get::<Transform>(object).copied()
        {
            store.insert(object, Transform { chunk: [0; 3], pos: [0.0; 3], ..t }).ok()?;
        }
    }

    let mut min = DVec3::splat(f64::INFINITY);
    let mut max = DVec3::splat(f64::NEG_INFINITY);
    let on = |id: ObjectId, c| pe_world::switch::there(&store, id, c);
    let solid = store.iter::<Collider>().filter(|(id, _)| on(*id, ids::COLLIDER));
    let solid = solid.filter_map(|(id, c)| Some((id, outline(None, Some(c))?)));
    let drawn = store.iter::<Renderer>().filter(|(id, _)| on(*id, ids::RENDERER));
    let drawn = drawn.filter_map(|(id, r)| Some((id, outline(Some(r), None)?)));
    for (object, shape) in solid.chain(drawn) {
        let Some(transform) = store.world_transform(object) else { continue };
        let centre = DVec3::from_array((transform.pos - Pos::ORIGIN).0);
        let extent = shape_extent(shape, &transform);
        min = min.min(centre - extent);
        max = max.max(centre + extent);
    }
    Some(if min.is_finite() && max.is_finite() { (min, max) } else { (DVec3::ZERO, DVec3::ZERO) })
}

pub(super) fn shape_extent((kind, size): (u32, [f32; 3]), transform: &WorldTransform) -> DVec3 {
    let scale = DVec3::from_array(transform.scale.map(f64::from)).abs();
    let size = DVec3::from_array(size.map(f64::from)).abs();
    let rot = |axis: DVec3| DVec3::from_array(rotate(transform.rot, axis.to_array())).abs();
    match kind {
        shape_kind::SPHERE => DVec3::splat(size.x * scale.max_element()),
        shape_kind::CAPSULE => {
            DVec3::splat(size.x * scale.max_element()) + rot(DVec3::Y) * size.y * scale.max_element()
        }
        _ => {
            let half = size * scale;
            rot(DVec3::X) * half.x + rot(DVec3::Y) * half.y + rot(DVec3::Z) * half.z
        }
    }
}

/// Where a take-out puts `content`'s top-level object: its footprint ahead of the head, at the floor the rig gives
/// (or the head's height less the player's); with no head pose yet (a menu opened before the first one, so reachable
/// outside tests), ahead of the origin on `ground`, the destination's ground (`super::ground_of`; @engine-architect's
/// L2).
pub(super) fn take_out_at(content: &Content, head: Option<TakeOutPose>, ground: f64) -> Option<[f64; 3]> {
    let (min, max) = shape_bounds(content)?;
    let (centre, forward, floor) = match head {
        Some(TakeOutPose { head, floor_y }) => {
            let eye = DVec3::from_array((head.pos - Pos::ORIGIN).0);
            let view = head.rot * DVec3::NEG_Z;
            let forward = DVec3::new(view.x, 0.0, view.z).try_normalize().unwrap_or(DVec3::NEG_Z);
            let guess = eye.y - f64::from(pe_physics::PLAYER.height) + super::DROP_HEIGHT;
            (DVec3::new(eye.x, 0.0, eye.z), forward, floor_y.unwrap_or(guess))
        }
        None => (DVec3::ZERO, DVec3::NEG_Z, ground),
    };
    // Centre the footprint across the view and translate its near edge past the player's body.
    let middle = (min + max) * 0.5;
    let along = forward.dot(middle);
    let lateral = DVec3::new(middle.x, 0.0, middle.z) - forward * along;
    let near = along - forward.abs().dot((max - min) * 0.5);
    let at = centre - lateral + forward * (f64::from(pe_physics::PLAYER.radius) + BODY_GAP - near).max(BODY_GAP);
    Some([at.x, floor - min.y, at.z])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is switched off takes no room: a part by its object's switch, or a collider by its own.
    #[test]
    fn what_is_off_takes_no_room() {
        use pe_sim::Component;
        use pe_world::components::Active;
        use pe_world::content::Item;
        fn row<T: Component>(v: T) -> (ComponentId, Vec<u8>) {
            (T::ID, bytemuck::bytes_of(&v).to_vec())
        }
        let part = |parent, x, collider, active| {
            let rows = vec![
                row(Transform::local([x, 0.0, 0.0])),
                row(collider),
                row(Active { on: active, ..Active::default() }),
            ];
            Item { parent, rows }
        };
        let small = Collider { size: [0.5; 3], ..Collider::default() };
        let far = |on, active| {
            let items = vec![part(None, 0.0, small, 1), part(Some(0), 5.0, Collider { active, ..small }, on)];
            shape_bounds(&Content { items, ..Content::default() }).unwrap().1.x
        };
        assert_eq!([far(1, 1), far(0, 1), far(1, 0)], [5.5, 0.5, 0.5]);
    }
    use glam::{DQuat, Quat, Vec3};
    use pe_render::pose::WorldPose;
    use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl, mock::MockClock};
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{Class, DomainId, Frame, Offset, Outcome, Replica, SimRate};
    use pe_world::edit::Actor;
    use pe_world::preset::home::{home_on, starter};
    use pe_world::{BlobStore, components::RigidBody, perm};
    use std::time::Duration;

    #[test]
    fn all_builtins_take_out_clear_of_the_player_and_settle_upright() {
        let content = starter();
        let keys = TestKeys::new(3, 1);
        let me = keys.key(0);
        let line = pe_world::preset::m1_line();
        let rate = SimRate::DEFAULT;
        let pool = content.tops().last().unwrap();
        let cases = content.tops().map(|top| (top, 0.0)).chain([(pool, 2.5)]);
        for (top, height) in cases {
            let origin = Pos::ORIGIN.checked_add(Offset([0.0, height, 0.0])).unwrap();
            let name = content.top_view(top).unwrap().name;
            let mut world = home_on(line, 1, BlobStore::default(), origin, &Content::default()).unwrap().world;
            let feet = world.join_spawn();
            world.admit(line, me, perm::ADMIN | perm::EDITOR, Frame(0), feet).unwrap();
            let head = WorldPose { pos: feet.checked_add(Offset([0.0, 1.7, 0.0])).unwrap(), rot: DQuat::IDENTITY };
            let snap = world.snapshot(Frame(0));
            let pose = TakeOutPose { head, floor_y: Some((feet - Pos::ORIGIN).0[1]) };
            let take = super::super::take_out_tx(&content, top, &snap, None, Some(pose), None).unwrap();
            let view = pe_api::world::WorldView::new(snap.clone(), None);
            let resolved = pe_api::resolve::resolve_tx(&view, &take, &|_| None).unwrap();
            let edit = pe_api::edit::to_world(&resolved, Actor::Person, &snap, None).unwrap();
            let mut author = EntryBuilder::on_line(&keys, 0, line);
            let entry = author.next(Class::Edit, Frame(0), bytes::Bytes::from(edit.tx.encode()));
            let (out, _) = world.apply_edit(Frame(0), &entry);
            let Outcome::Applied { created, .. } = out else { panic!("{name}: {out:?}") };
            let pos = |id| world.store().world_transform(id).unwrap();
            let root = created[resolved.refs[super::super::TAKEN_OUT_REF] as usize];
            let piece = content.subtree(top, None).unwrap();
            let (min, max) = shape_bounds(&piece).unwrap();
            let at = DVec3::from_array((pos(root).pos - Pos::ORIGIN).0);
            assert!((at.y + min.y - height).abs() < 1.0e-6, "{name} sits on the floor");
            assert!(
                (feet - Pos::ORIGIN).0[2] - (at.z + max.z) > f64::from(pe_physics::PLAYER.radius),
                "{name} clears the player"
            );
            let bodies: Vec<_> = created
                .into_iter()
                .filter(|&id| world.store().get::<RigidBody>(id).is_some())
                .map(|id| (id, pos(id)))
                .collect();
            assert!(!bodies.is_empty(), "{name} must exercise physics");
            let mut config = ReplicaConfig::new(rate, Duration::from_millis(133), Arc::new(MockClock::new(rate)));
            config.physics = config.physics.with_workers(1);
            let mut replica = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).unwrap();
            let mut source = crate::standin::SoloAgreement::new(line);
            for f in 1..=u64::from(rate.hz()) * 2 {
                replica.advance(Frame(f), &mut source);
                for (id, original) in &bodies {
                    let pose = replica.physics().pose(*id).unwrap();
                    // The physics poses are relative to this world's origin, including the raised floor.
                    let start = (original.pos - origin).0;
                    assert!((pose.position[1] - start[1]).abs() < 0.12, "{name} fell or tipped at {f}: {pose:?}");
                    assert!((pose.position[2] - start[2]).abs() < 0.12, "{name} slid at {f}: {pose:?}");
                    // Check the authored up axis. A round ball may roll without tipping over.
                    let object = replica.world().world().store();
                    if object.get::<Collider>(*id).is_none_or(|s| s.kind != shape_kind::SPHERE) {
                        let up = Quat::from_array(pose.rotation) * Vec3::Y;
                        let expected = Quat::from_array(original.rot) * Vec3::Y;
                        assert!(up.dot(expected) > 0.98, "{name} tipped at {f}: {pose:?}");
                    }
                }
            }
            for (id, _) in &bodies {
                let (linear, angular) = replica.physics().velocity(*id).unwrap();
                assert!(Vec3::from_array(linear).length() < 0.25, "{name} did not settle: {linear:?}");
                assert!(Vec3::from_array(angular).length() < 1.0, "{name} still spinning: {angular:?}");
            }
        }
    }
}
