//! `PhysicsWorld::live_groups`, the group-tint debug view's source: the groups the step-4 digests hash, by least
//! member, whether each sleeps, and the statics.

use pe_physics::{BodyDesc, BodyKind, Geometry, ObjectId, PhysicsConfig, PhysicsWorld, ShapeDesc};

const DT: f32 = 1.0 / 60.0;

fn id(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn cube(pw: &mut PhysicsWorld, n: u128, at: [f64; 3]) {
    let d = BodyDesc::new(BodyKind::Dynamic, at)
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.4, 0.4, 0.4] }).with_density(1.0));
    pw.add_body(id(n), &d).unwrap();
}

/// A world: the ground (1, static), a stack of two cubes (30 under 20) and a lone cube (10) far from them.
fn world() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let ground = BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [50.0, 1.0, 50.0] }));
    pw.add_body(id(1), &ground).unwrap();
    cube(&mut pw, 30, [0.0, 0.4, 0.0]);
    cube(&mut pw, 20, [0.0, 1.2, 0.0]);
    cube(&mut pw, 10, [10.0, 0.4, 0.0]);
    pw
}

fn members(pw: &PhysicsWorld) -> Vec<Vec<ObjectId>> {
    pw.live_groups().0.into_iter().map(|g| g.members).collect()
}

/// The stack is one group (an island through its touching contact), the lone cube another, the ground in none; the
/// listing is the digests' grouping, member for member; at rest, both groups fall asleep.
#[test]
fn a_stack_is_one_group_a_lone_cube_another_and_both_fall_asleep() {
    let mut pw = world();
    pw.step(DT).unwrap();
    let (groups, statics) = pw.live_groups();
    assert_eq!(statics, vec![id(1)]);
    assert_eq!(members(&pw), vec![vec![id(10)], vec![id(20), id(30)]], "by least member");
    assert!(groups.iter().all(|g| !g.asleep), "awake after the first step");
    let digests: Vec<Vec<ObjectId>> = pw.group_digests().unwrap().into_iter().map(|d| d.members).collect();
    assert_eq!(members(&pw), digests, "the same groups the step-4 digests hash");
    let mut slept = None;
    for f in 0..1200 {
        pw.step(DT).unwrap();
        if pw.live_groups().0.iter().all(|g| g.asleep) {
            slept = Some(f);
            break;
        }
    }
    assert!(slept.is_some(), "both groups asleep within 20 s");
    assert_eq!(members(&pw), vec![vec![id(10)], vec![id(20), id(30)]], "asleep, the same groups");
}

/// Removing the bottom cube leaves the top one alone: a group's membership is read live each frame.
#[test]
fn a_removed_member_leaves_its_group() {
    let mut pw = world();
    for _ in 0..30 {
        pw.step(DT).unwrap();
    }
    pw.remove_body(id(30)).unwrap();
    pw.step(DT).unwrap();
    assert_eq!(members(&pw), vec![vec![id(10)], vec![id(20)]]);
}
