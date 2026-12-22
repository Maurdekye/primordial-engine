//! Box3D's search tree beside shapes at rest: a step goes over the nodes of what moves, however many others the tree
//! holds, and a world restored from an image taken between such steps goes on as the one it was taken from.

use pe_physics::{BodyDesc, BodyKind, Geometry, ObjectId, PhysicsConfig, PhysicsWorld, ShapeDesc, Transfer};

const DT: f32 = 1.0 / 60.0;
/// The tree of the dynamic bodies' shapes.
const DYNAMIC: usize = 2;

fn oid(n: u32) -> ObjectId {
    ObjectId::from_u128(u128::from(1000 + n))
}

fn cube(at: [f64; 3]) -> BodyDesc {
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(1.0);
    BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)
}

/// `n` cubes asleep on a floor, 80 to a row.
fn asleep(n: u32) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [100.0, 1.0, 100.0] });
    pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(shape)).unwrap();
    for i in 0..n {
        let at = [f64::from(i % 80) * 1.2 - 48.0, 0.4, f64::from(i / 80) * 1.2 - 30.0];
        pw.add_body(oid(i), &cube(at)).unwrap();
    }
    for _ in 0..120 {
        pw.step(DT).unwrap();
    }
    assert!((0..n).all(|i| !pw.is_awake(oid(i)).unwrap()), "every cube sleeps");
    pw
}

/// One cube flies a second over the others, touching none.
fn throw(pw: &mut PhysicsWorld) -> ObjectId {
    let id = oid(100_000);
    pw.add_body(id, &cube([-20.0, 5.0, -30.0])).unwrap();
    pw.set_velocity(id, [12.0, 5.0, 7.0], [1.0, 2.0, 3.0]).unwrap();
    id
}

#[test]
fn a_step_goes_over_the_nodes_of_what_moves() {
    let runs = [250, 1_000, 4_000].map(|n| {
        let mut pw = asleep(n);
        let id = throw(&mut pw);
        let before = pw.raw().broad_phase.trees[DYNAMIC].gone_over();
        let mut way = Vec::new();
        for _ in 0..60 {
            pw.step(DT).unwrap();
            way.push((pw.pose(id).unwrap(), pw.velocity(id).unwrap()));
        }
        (pw.raw().broad_phase.trees[DYNAMIC].gone_over() - before, way)
    });
    assert!(runs.iter().all(|r| r.1 == runs[0].1), "the cube flies the same way beside any number of others");
    // A level of the tree for each doubling, gone over a few times in each step.
    let over = runs.map(|r| r.0);
    let level = 60 * 8;
    assert!(over[1] <= over[0] + 2 * level && over[2] <= over[0] + 4 * level, "{over:?}");
}

#[test]
fn a_world_restored_between_such_steps_goes_on_alike() {
    let mut pw = asleep(1_000);
    throw(&mut pw);
    let mut out_of_order = 0;
    for step in 0..60 {
        pw.step(DT).unwrap();
        if step % 10 != 3 {
            continue;
        }
        let tree = &pw.raw().broad_phase.trees[DYNAMIC];
        out_of_order += usize::from(!tree.dfs_ordered());
        let sent = pw.save_transfer().unwrap().to_bytes();
        let mut back = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        back.restore_transfer(&Transfer::from_bytes(&sent).unwrap()).unwrap();
        assert!(back.save_transfer().unwrap().to_bytes() == sent, "step {step}: the restored world, saved again");
        for later in 0..20 {
            pw.step(DT).unwrap();
            back.step(DT).unwrap();
            assert_eq!(pw.physics_hash().unwrap(), back.physics_hash().unwrap(), "step {step} and {later} more");
        }
        let [a, b] = [&mut pw, &mut back].map(|w| w.save_transfer().unwrap().to_bytes());
        assert!(a == b, "step {step}: both saved 20 steps later");
        pw.restore_transfer(&Transfer::from_bytes(&sent).unwrap()).unwrap();
    }
    assert!(out_of_order >= 5, "images of trees that were rebuilt in place: {out_of_order}");
}
