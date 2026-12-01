//! Re-solve step 4, E10 (track P step 3): keyframe images by group, copy-on-write, and the restore in place by group.
//! Off the live ring until L1 part 2's switch (@engine-architect's rulings): these tests check the pieces against
//! today's whole-world transfer, by the id-free hash and the group digests.

use pe_physics::{
    BodyDesc, BodyKind, GROUPED_MIN_RESTING, Geometry, GroupedImage, JointDesc, JointKey, Keyframe, ObjectId,
    PhysicsConfig, PhysicsWorld, Push, ShapeDesc,
};

const DT: f32 = 1.0 / 60.0;
const PILE: u32 = 24;

fn oid(pile: u32, n: u32) -> ObjectId {
    ObjectId::from_u128(u128::from(1000 * (pile + 1) + n))
}

/// The ground, then two piles 30 m apart: A (pile 0) is stirred by [`stir`], B (pile 1) falls asleep.
fn scene() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let ground = ShapeDesc::new(Geometry::Box { half_extents: [40.0, 1.0, 40.0] });
    pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(ground)).unwrap();
    for pile in 0..2 {
        let centre = if pile == 0 { -15.0 } else { 15.0 };
        for n in 0..PILE {
            let (ix, iz, layer) = (n % 4, (n / 4) % 3, n / 12);
            let at = [
                centre + 1.1 * f64::from(ix) - 1.65,
                0.45 + 1.0 * f64::from(layer),
                1.1 * f64::from(iz) - 1.1 + 0.05 * f64::from(n % 2),
            ];
            let geometry = if n % 2 == 0 {
                Geometry::Box { half_extents: [0.4, 0.4, 0.4] }
            } else {
                Geometry::Sphere { center: [0.0; 3], radius: 0.42 }
            };
            let desc = BodyDesc::new(BodyKind::Dynamic, at).with_shape(ShapeDesc::new(geometry).with_density(1.0));
            pw.add_body(oid(pile, n), &desc).unwrap();
        }
    }
    pw
}

/// Frame `f`'s pushes: every 15 frames one of A's bodies gets an upward kick.
fn stir(pw: &mut PhysicsWorld, f: u64) {
    if f.is_multiple_of(15) {
        let n = ((f / 15) * 7 % u64::from(PILE)) as u32;
        pw.push(oid(0, n), Push::Impulse([0.3, 4.0, -0.2])).unwrap();
    }
}

fn frame(pw: &mut PhysicsWorld, f: u64) {
    stir(pw, f);
    pw.step(DT).unwrap();
}

/// Grouped images every 4 frames from 0 to `to`, each against the one before; and the counts.
fn keyframes(pw: &mut PhysicsWorld, to: u64) -> (Vec<(u64, GroupedImage)>, usize, usize) {
    let (mut images, mut shared, mut groups) = (Vec::new(), 0, 0);
    for f in 0..to {
        if f.is_multiple_of(4) {
            let (image, counts) = pw.save_grouped(images.last().map(|(_, i)| i)).unwrap();
            shared += counts.shared;
            groups += counts.groups;
            images.push((f, image));
        }
        frame(pw, f);
    }
    (images, shared, groups)
}

/// B falls asleep and stays so: its groups are shared from keyframe to keyframe, A's never while stirred. Every shared
/// group equals a fresh save of it (save_grouped's debug check, in this debug test run).
#[test]
fn a_sleeping_pile_s_groups_are_shared_and_a_stirred_one_s_are_not() {
    let mut pw = scene();
    let (images, shared, groups) = keyframes(&mut pw, 600);
    assert!(shared > 0, "something was shared ({shared} of {groups})");
    let last = &images.last().unwrap().1;
    let before = &images[images.len() - 2].1;
    let b = last.group_of(oid(1, 0)).expect("B's group");
    assert!(b.asleep, "B is asleep at the end");
    let b_before = before.group_of(oid(1, 0)).unwrap();
    assert!(std::sync::Arc::ptr_eq(b, b_before), "B's group is the same image as the keyframe before's");
    let a = last.group_of(oid(0, 0)).expect("A's group");
    let a_before = before.group_of(oid(0, 0)).unwrap();
    assert!(!std::sync::Arc::ptr_eq(a, a_before), "A's group, stirred, is saved afresh");
}

/// Every group of the keyframe at K restored in place in the live world at P (the world at K again, in other slots),
/// then stepped on: the same future as the whole world rebuilt from K's transfer, by the id-free hash and the group digests, every frame.
#[test]
fn every_group_restored_in_place_steps_as_a_whole_restore() {
    run_restore(|image| image.groups.keys().copied().collect());
}

/// Only A's groups restored in place at P, with B asleep and untouched since K: again the world at K, the same future.
#[test]
fn a_stirred_pile_s_groups_restored_in_place_step_as_a_whole_restore() {
    run_restore(|image| {
        image.groups.iter().filter(|(_, g)| !g.members.iter().any(|m| *m >= oid(1, 0))).map(|(k, _)| *k).collect()
    });
}

/// Over an even and an odd span from K to P: Box3D's end-event buffer index flips each step, so a restore must put it
/// back with the step counter.
fn run_restore(pick: impl Fn(&GroupedImage) -> Vec<ObjectId>) {
    run_restore_to(&pick, 460);
    run_restore_to(&pick, 461);
}

fn run_restore_to(pick: &impl Fn(&GroupedImage) -> Vec<ObjectId>, p: u64) {
    const K: u64 = 400;
    let mut live = scene();
    let (images, _, _) = keyframes(&mut live, K);
    // The keyframe at K, grouped against the one before (so B's groups are shared), and whole.
    let (grouped, counts) = live.save_grouped(Some(&images.last().unwrap().1)).unwrap();
    assert!(counts.shared > 0, "B's groups are shared at K");
    let whole = live.save_transfer().unwrap();
    let check = live.check_hash().unwrap();
    for f in K..p {
        frame(&mut live, f);
    }
    let leasts = pick(&grouped);
    live.restore_groups(&grouped, &leasts).unwrap();
    let mut full = PhysicsWorld::from_transfer(PhysicsConfig::engine(), &whole, &check).unwrap();
    assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "P {p}: at K, after the restores");
    assert_eq!(live.group_digests().unwrap(), full.group_digests().unwrap(), "P {p}: the groups at K");
    for f in K..K + 180 {
        frame(&mut live, f);
        frame(&mut full, f);
        assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "P {p}, frame {f}: the futures diverge");
    }
}

/// A write to a sleeping body (a pose set, which leaves it asleep) unshares its group at the next keyframe: the
/// written mark, not the sleep stamp, catches it.
#[test]
fn a_write_to_a_sleeping_body_unshares_its_group() {
    let mut pw = scene();
    let (images, _, _) = keyframes(&mut pw, 400);
    let (prev, _) = pw.save_grouped(Some(&images.last().unwrap().1)).unwrap();
    let b = oid(1, 0);
    assert!(prev.group_of(b).unwrap().asleep, "B is asleep");
    let mut pose = pw.pose(b).unwrap();
    pose.position[1] += 0.001;
    pw.set_pose(b, pose).unwrap();
    let (next, _) = pw.save_grouped(Some(&prev)).unwrap();
    let (was, now) = (prev.group_of(b).unwrap(), next.group_of(b).unwrap());
    assert!(now.asleep, "the pose set left B asleep, so only the written mark can tell");
    assert!(!std::sync::Arc::ptr_eq(was, now), "the written group is saved afresh");
    let (again, counts) = pw.save_grouped(Some(&next)).unwrap();
    if again.group_of(b).unwrap().asleep {
        assert!(counts.shared > 0);
    }
}

/// The whole world reassembled from the keyframe's groups at P (a body added after K included, which K never had),
/// then stepped on: the same future as the world rebuilt from K's transfer, by the id-free hash, every frame. And a
/// static body added since refuses the reassembly.
#[test]
fn a_world_reassembled_from_its_groups_steps_as_a_whole_restore() {
    reassembled_at(461);
    reassembled_at(460);
}

/// The reassembly at `p`, an even or odd span after K.
fn reassembled_at(p: u64) {
    const K: u64 = 400;
    let mut live = scene();
    let (images, _, _) = keyframes(&mut live, K);
    let (grouped, _) = live.save_grouped(Some(&images.last().unwrap().1)).unwrap();
    let (whole, check) = (live.save_transfer().unwrap(), live.check_hash().unwrap());
    for f in K..p {
        if f == K + 10 {
            let ball = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.3 }).with_density(1.0);
            live.add_body(
                ObjectId::from_u128(9000),
                &BodyDesc::new(BodyKind::Dynamic, [-15.0, 6.0, 0.0]).with_shape(ball),
            )
            .unwrap();
        }
        frame(&mut live, f);
    }
    live.reassemble(&grouped).unwrap();
    assert!(live.pose(ObjectId::from_u128(9000)).is_err(), "the body added after K is gone");
    let mut full = PhysicsWorld::from_transfer(PhysicsConfig::engine(), &whole, &check).unwrap();
    assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "P {p}: at K, after the reassembly");
    for f in K..K + 180 {
        frame(&mut live, f);
        frame(&mut full, f);
        assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "P {p}, frame {f}: the futures diverge");
    }

    let post = ShapeDesc::new(Geometry::Box { half_extents: [0.2, 2.0, 0.2] });
    live.add_body(ObjectId::from_u128(9001), &BodyDesc::new(BodyKind::Static, [0.0, 1.0, 20.0]).with_shape(post))
        .unwrap();
    assert!(live.reassemble(&grouped).is_err(), "a static added since refuses it");
}

/// A mixed ring (E10's fallback): while most bodies move the keyframes are whole, and once B rests they are grouped;
/// the first grouped keyframe after a whole one saves every group afresh, and the next ones share (each shared group
/// checked against a fresh save in this debug run).
#[test]
fn keyframes_go_whole_while_most_bodies_move_and_grouped_once_enough_rest() {
    let mut pw = scene();
    let (mut prev, mut kinds, mut after_whole) = (None::<Keyframe>, Vec::new(), Vec::new());
    for f in 0..600 {
        if f % 4 == 0 {
            let (kf, counts) = pw.save_keyframe(prev.as_ref(), GROUPED_MIN_RESTING).unwrap();
            let grouped = matches!(kf, Keyframe::Grouped(_));
            if grouped && matches!(prev, Some(Keyframe::Whole { .. })) {
                after_whole.push(counts.shared);
            }
            kinds.push(grouped);
            prev = Some(kf);
        }
        frame(&mut pw, f);
    }
    assert!(!kinds[0], "the first keyframe, everything falling, is whole");
    assert!(*kinds.last().unwrap(), "the last, B resting, is grouped");
    assert!(!after_whole.is_empty() && after_whole.iter().all(|&s| s == 0), "after a whole one, nothing shared");
}

/// Per-group restore from a whole keyframe: A's groups at K taken out of K's whole image and put back in place at P
/// (B resting, untouched since K): the same future as the world rebuilt from K's transfer.
#[test]
fn a_pile_s_groups_restored_from_a_whole_keyframe_step_as_a_whole_restore() {
    for span in [61, 60] {
        restored_from_whole_after(span);
    }
}

fn restored_from_whole_after(span: u64) {
    const K: u64 = 400;
    let mut live = scene();
    for f in 0..K {
        frame(&mut live, f);
    }
    let (kf, _) = live.save_keyframe(None, 2.0).unwrap();
    assert!(matches!(kf, Keyframe::Whole { .. }), "forced whole");
    let (whole, check) = (live.save_transfer().unwrap(), live.check_hash().unwrap());
    for f in K..K + span {
        frame(&mut live, f);
    }
    let seeds: Vec<ObjectId> = (0..PILE).map(|n| oid(0, n)).collect();
    let (members, gone) = live.restore_at(&kf, &seeds).unwrap();
    assert!(gone.is_empty());
    assert!(members.iter().all(|m| *m < oid(1, 0)) && !members.is_empty(), "A's bodies only");
    let mut full = PhysicsWorld::from_transfer(PhysicsConfig::engine(), &whole, &check).unwrap();
    assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "span {span}: at K, after the restores");
    for f in K..K + 180 {
        frame(&mut live, f);
        frame(&mut full, f);
        assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "span {span}, frame {f}: diverged");
    }
}

/// A seed added between K and P, alone in the reach (a ball dropped far from both piles): restoring the reach at K
/// from either kind of keyframe removes it, as K's world lacks it, and the world then steps as the one rebuilt from
/// K's transfer (@engine-architect's M1).
#[test]
fn a_seed_added_since_the_keyframe_is_removed_by_the_restore() {
    const K: u64 = 400;
    for (min_resting, span) in [(0.0, 61), (2.0, 61), (0.0, 60), (2.0, 60)] {
        let mut live = scene();
        for f in 0..K {
            frame(&mut live, f);
        }
        let (kf, _) = live.save_keyframe(None, min_resting).unwrap();
        assert_eq!(matches!(kf, Keyframe::Whole { .. }), min_resting > 1.0);
        let (whole, check) = (live.save_transfer().unwrap(), live.check_hash().unwrap());
        let ball = ObjectId::from_u128(9100);
        for f in K..K + span {
            if f == K + 10 {
                let shape = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.3 }).with_density(1.0);
                live.add_body(ball, &BodyDesc::new(BodyKind::Dynamic, [0.0, 3.0, 12.0]).with_shape(shape)).unwrap();
            }
            frame(&mut live, f);
        }
        let mut seeds: Vec<ObjectId> = (0..PILE).map(|n| oid(0, n)).collect();
        seeds.push(ball);
        let (members, gone) = live.restore_at(&kf, &seeds).unwrap();
        assert_eq!(gone, vec![ball], "the ball added since is removed");
        assert!(!members.is_empty() && live.pose(ball).is_err());
        let mut full = PhysicsWorld::from_transfer(PhysicsConfig::engine(), &whole, &check).unwrap();
        assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "at K ({min_resting}, {span})");
        for f in K..K + 120 {
            frame(&mut live, f);
            frame(&mut full, f);
            assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "frame {f} ({min_resting}, {span})");
        }
    }
}

/// Two sleeping boxes hinged to the same static post, each its own group. A joint added to the second between two
/// keyframes changes the post's joint list, and so the links of the first group's joint edge on the post; the first
/// group is still shared, and the debug check, which leaves out links on outside statics, holds. Every group then
/// restored in place equals the world rebuilt from the second keyframe's transfer (@engine-architect's L1).
#[test]
fn a_group_hinged_to_a_shared_static_stays_shared_when_the_other_s_joints_change() {
    let post_id = ObjectId::from_u128(50);
    let (one, two) = (ObjectId::from_u128(51), ObjectId::from_u128(52));
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let post = BodyDesc::new(BodyKind::Static, [0.0, 3.0, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.1, 0.1, 0.1] }));
    pw.add_body(post_id, &post).unwrap();
    for (id, x) in [(one, -2.0), (two, 2.0)] {
        let desc = BodyDesc::new(BodyKind::Dynamic, [x * 0.5, 2.5, 0.0])
            .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.2, 0.2, 0.2] }).with_density(1.0));
        pw.add_body(id, &desc).unwrap();
    }
    let hinge = |b: ObjectId, x: f32| JointDesc::Spherical {
        a: post_id,
        b: Some(b),
        anchor_a: [x * 0.5, 0.0, 0.0],
        anchor_b: [0.0, 0.5, 0.0],
    };
    // The first box's hinge last, so it heads the post's joint list: the next joint added to the post rewrites its
    // edge's links there.
    pw.add_joint(JointKey(2), &hinge(two, 2.0)).unwrap();
    pw.add_joint(JointKey(1), &hinge(one, -2.0)).unwrap();
    for _ in 0..600 {
        pw.step(DT).unwrap();
    }
    let (first, _) = pw.save_grouped(None).unwrap();
    assert!(first.group_of(one).unwrap().asleep && first.group_of(two).unwrap().asleep, "both asleep");
    pw.add_joint(JointKey(3), &hinge(two, 2.0)).unwrap();
    let (second, counts) = pw.save_grouped(Some(&first)).unwrap();
    assert_eq!(counts.shared, 1, "the first box's group is shared");
    assert!(std::sync::Arc::ptr_eq(first.group_of(one).unwrap(), second.group_of(one).unwrap()));
    let (whole, check) = (pw.save_transfer().unwrap(), pw.check_hash().unwrap());
    for _ in 0..60 {
        pw.step(DT).unwrap();
    }
    let all: Vec<ObjectId> = second.groups.keys().copied().collect();
    pw.restore_groups(&second, &all).unwrap();
    let mut full = PhysicsWorld::from_transfer(PhysicsConfig::engine(), &whole, &check).unwrap();
    assert_eq!(pw.physics_hash().unwrap(), full.physics_hash().unwrap(), "after the restore");
    for f in 0..120 {
        pw.step(DT).unwrap();
        full.step(DT).unwrap();
        assert_eq!(pw.physics_hash().unwrap(), full.physics_hash().unwrap(), "frame {f}: the futures diverge");
    }
}
