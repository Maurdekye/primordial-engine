//! Re-solve step 4, E10 (track P step 3): keyframe images by group, copy-on-write, and the restore in place by group.
//! Off the live ring until L1 part 2's switch (@engine-architect's rulings): these tests check the pieces against
//! today's whole-world transfer, by the id-free hash and the group digests.

use std::collections::BTreeSet;

use pe_physics::{
    BodyDesc, BodyKind, GROUPED_MIN_RESTING, Geometry, GroupedImage, JointDesc, JointKey, Keyframe, ObjectId,
    PhysicsConfig, PhysicsError, PhysicsWorld, Push, ReachRestore, ShapeDesc,
};

const DT: f32 = 1.0 / 60.0;
const PILE: u32 = 24;

/// A grouped keyframe of `pw` as it is, sharing nothing: its base first (a whole keyframe, L3's ring), then the
/// grouped one on it.
fn grouped_keyframe(pw: &mut PhysicsWorld) -> Result<(Keyframe, pe_physics::GroupedCounts), pe_physics::PhysicsError> {
    let (base, _) = pw.save_keyframe(None, 0.0)?;
    pw.save_keyframe(Some(&base), 0.0)
}

fn oid(pile: u32, n: u32) -> ObjectId {
    ObjectId::from_u128(u128::from(1000 * (pile + 1) + n))
}

/// All of a pile's bodies. A pile is several groups once parts of it have rested and split off, so a test about "the
/// pile" seeds with all of them.
fn all_of(pile: u32) -> Vec<ObjectId> {
    (0..PILE).map(|n| oid(pile, n)).collect()
}

/// One body of each of a pile's groups in `kf`: a reach seeded with these takes the whole pile only by closing over
/// the groups.
fn one_per_group(kf: &Keyframe, pile: u32) -> Vec<ObjectId> {
    let Keyframe::Grouped(image) = kf else { panic!("a grouped keyframe") };
    let seeds: Vec<_> = image.groups.keys().copied().filter(|k| (oid(pile, 0)..oid(pile + 1, 0)).contains(k)).collect();
    assert!(seeds.len() < PILE as usize, "some of the pile's groups hold several bodies");
    seeds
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

/// L3: a reach's save (save_grouped_of, during a masked replay) takes only the reach's write marks. B written, then
/// A's reach saved: the next whole save still sees B written and saves its group afresh.
#[test]
fn a_reach_save_keeps_the_other_bodies_write_marks() {
    let mut pw = scene();
    let (images, _, _) = keyframes(&mut pw, 400);
    let (prev, _) = pw.save_grouped(Some(&images.last().unwrap().1)).unwrap();
    let b = oid(1, 0);
    assert!(prev.group_of(b).unwrap().asleep, "B is asleep");
    let mut pose = pw.pose(b).unwrap();
    pose.position[1] += 0.001;
    pw.set_pose(b, pose).unwrap();
    let (reach, _) = pw.save_grouped_of(&[oid(0, 0)], Some(&prev)).unwrap();
    assert!(reach.group_of(b).is_none() && reach.group_of(oid(0, 0)).is_some(), "A's reach only");
    let (next, _) = pw.save_grouped(Some(&prev)).unwrap();
    let (was, now) = (prev.group_of(b).unwrap(), next.group_of(b).unwrap());
    assert!(now.asleep && !std::sync::Arc::ptr_eq(was, now), "B's mark stayed: its group is saved afresh");
}

/// The whole world reassembled from the keyframe's groups at P (a body added after K included, which K never had),
/// then stepped on: the same future as the world rebuilt from K's transfer, by the id-free hash, every frame. And a
/// static body added since goes with it.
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
    let at_k = full.physics_hash().unwrap();
    assert_eq!(live.physics_hash().unwrap(), at_k, "P {p}: at K, after the reassembly");
    for f in K..K + 180 {
        frame(&mut live, f);
        frame(&mut full, f);
        assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "P {p}, frame {f}: the futures diverge");
    }

    let post = ShapeDesc::new(Geometry::Box { half_extents: [0.2, 2.0, 0.2] });
    live.add_body(ObjectId::from_u128(9001), &BodyDesc::new(BodyKind::Static, [0.0, 1.0, 20.0]).with_shape(post))
        .unwrap();
    assert_ne!(live.physics_hash().unwrap(), at_k);
    live.reassemble(&grouped).unwrap();
    assert!(!live.has_body(ObjectId::from_u128(9001)), "the static added since is gone");
    assert_eq!(live.physics_hash().unwrap(), at_k, "P {p}: at K again, past a static");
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

/// L3: a whole keyframe at K leaves the reach to a whole replay. restore_reach says so and changes nothing.
#[test]
fn a_whole_keyframe_leaves_the_reach_to_a_whole_replay() {
    const K: u64 = 400;
    let mut live = scene();
    for f in 0..K {
        frame(&mut live, f);
    }
    let (kf, _) = live.save_keyframe(None, 2.0).unwrap();
    assert!(matches!(kf, Keyframe::Whole { .. }), "forced whole");
    for f in K..K + 61 {
        frame(&mut live, f);
    }
    let before = live.physics_hash().unwrap();
    let seeds: Vec<ObjectId> = (0..PILE).map(|n| oid(0, n)).collect();
    assert_eq!(live.restore_reach(&kf, &seeds, 1.0).unwrap(), ReachRestore::WholeKeyframe);
    assert_eq!(live.physics_hash().unwrap(), before, "nothing changed");
}

/// A seed added between K and P, alone in the reach (a ball dropped far from both piles): restoring the reach at K
/// removes it, as K's world lacks it, and the world then steps as the one rebuilt from K's transfer, over an odd and
/// an even span (@engine-architect's M1 on E10).
#[test]
fn a_seed_added_since_the_keyframe_is_removed_by_the_restore() {
    const K: u64 = 400;
    for span in [61, 60] {
        let mut live = scene();
        for f in 0..K {
            frame(&mut live, f);
        }
        let (kf, _) = grouped_keyframe(&mut live).unwrap();
        assert!(matches!(kf, Keyframe::Grouped(_)));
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
        let ReachRestore::Restored { members, gone, .. } = live.restore_reach(&kf, &seeds, 1.0).unwrap() else {
            panic!("span {span}: not restored");
        };
        assert_eq!(gone, vec![ball], "span {span}: the ball added since is removed");
        assert!(!members.is_empty() && live.pose(ball).is_err());
        let mut full = PhysicsWorld::from_transfer(PhysicsConfig::engine(), &whole, &check).unwrap();
        assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "span {span}: at K");
        for f in K..K + 120 {
            frame(&mut live, f);
            frame(&mut full, f);
            assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "span {span}, frame {f}");
        }
    }
}

/// L3: the reach closes over the live couplings as well as K's groups (@physics-2's closure). A ball added after K
/// lands on pile A; seeded with one body of each of A's groups, the reach takes all of A at K and the ball (coupled to A
/// now, absent at K, so removed); nothing of B. The world then steps as the one rebuilt from K's transfer.
#[test]
fn a_reach_closes_over_the_keyframe_s_groups_and_the_live_couplings() {
    const K: u64 = 400;
    let mut live = scene();
    for f in 0..K {
        frame(&mut live, f);
    }
    let (kf, _) = grouped_keyframe(&mut live).unwrap();
    let (whole, check) = (live.save_transfer().unwrap(), live.check_hash().unwrap());
    let ball = ObjectId::from_u128(9200);
    for f in K..K + 61 {
        if f == K + 10 {
            let shape = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.3 }).with_density(1.0);
            live.add_body(ball, &BodyDesc::new(BodyKind::Dynamic, [-15.0, 4.0, 0.0]).with_shape(shape)).unwrap();
        }
        frame(&mut live, f);
    }
    let seeds = one_per_group(&kf, 0);
    assert!(live.group_of(&seeds, false).unwrap().0.contains(&ball), "the ball is on pile A now");
    let ReachRestore::Restored { members, gone, awake, awake_reached } = live.restore_reach(&kf, &seeds, 1.0).unwrap()
    else {
        panic!("not restored");
    };
    assert_eq!(gone, vec![ball], "the ball, coupled to A now and absent at K, is removed");
    assert!(members.iter().all(|m| *m < oid(1, 0)), "nothing of B");
    assert_eq!(members.len(), PILE as usize, "all of A");
    assert!(awake_reached > 0 && awake_reached <= awake, "{awake_reached} of {awake}");
    let mut full = PhysicsWorld::from_transfer(PhysicsConfig::engine(), &whole, &check).unwrap();
    assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "at K");
    for f in K..K + 120 {
        frame(&mut live, f);
        frame(&mut full, f);
        assert_eq!(live.physics_hash().unwrap(), full.physics_hash().unwrap(), "frame {f}");
    }
}

/// L3: the fallback at K. A reach holding more than the allowed share of K's awake bodies is TooLarge, with nothing
/// changed; a reach of B alone, asleep at K, holds none of them and is restored even at a share of 0.
#[test]
fn a_reach_too_large_at_the_keyframe_changes_nothing() {
    const K: u64 = 400;
    let mut live = scene();
    for f in 0..K {
        frame(&mut live, f);
    }
    let (kf, _) = grouped_keyframe(&mut live).unwrap();
    for f in K..K + 30 {
        frame(&mut live, f);
    }
    let before = live.physics_hash().unwrap();
    let got = live.restore_reach(&kf, &one_per_group(&kf, 0), 0.5).unwrap();
    let ReachRestore::TooLarge { awake, awake_reached, reach } = got else { panic!("A at 0.5: {got:?}") };
    assert!(awake > 0 && awake_reached == awake && reach >= PILE as usize, "{awake_reached} of {awake}, {reach}");
    assert_eq!(live.physics_hash().unwrap(), before, "nothing changed");
    let got = live.restore_reach(&kf, &[oid(1, 3)], 0.0).unwrap();
    let ReachRestore::Restored { members, awake_reached: 0, .. } = got else { panic!("B at 0: {got:?}") };
    assert!(members.iter().all(|m| *m >= oid(1, 0)) && !members.is_empty(), "B only");
}

/// Every shape of the piles reports contact begin and end events (off by default), so a test can see them.
fn with_contact_events(pw: &mut PhysicsWorld) {
    use box3d_rust::body::body_get_shapes;
    use box3d_rust::shape::shape_enable_contact_events;
    let objects: Vec<ObjectId> = pw.objects().filter(|&o| o >= oid(0, 0)).collect();
    for object in objects {
        let body = pw.body_id(object).unwrap();
        for shape in body_get_shapes(pw.raw(), body, 8) {
            shape_enable_contact_events(pw.raw_mut(), shape, true);
        }
    }
}

/// How many events of each list the raw world holds: begin, the two end buffers (current slot first), hits.
fn events(pw: &PhysicsWorld) -> [usize; 4] {
    let w = pw.raw();
    let slot = w.end_event_array_index as usize;
    [w.contact_begin_events.len(), w.contact_end_events[slot].len(), w.contact_end_events[1 - slot].len(), {
        w.contact_hit_events.len()
    }]
}

/// L3 (@engine-architect's Low on E10): a restore leaves no event of the replaced state, as a world rebuilt from K's
/// transfer has none: the reach restore, a reassembly and a whole image restore all clear every event list.
#[test]
fn a_restore_leaves_no_event_of_the_replaced_state() {
    const K: u64 = 400;
    let mut live = scene();
    with_contact_events(&mut live);
    for f in 0..K {
        frame(&mut live, f);
    }
    let (kf, _) = grouped_keyframe(&mut live).unwrap();
    let Keyframe::Grouped(grouped) = &kf else { panic!("grouped") };
    let image = live.save_image().unwrap();
    // On from K to the first frame after K + 60 that ends with events (the stirred pile makes and breaks contacts).
    let at_p = |live: &mut PhysicsWorld| {
        let mut f = K;
        while f < K + 61 || events(live).iter().sum::<usize>() == 0 {
            assert!(f < K + 400, "no events by frame {f}");
            frame(live, f);
            f += 1;
        }
    };
    at_p(&mut live);
    assert!(matches!(live.restore_reach(&kf, &[oid(0, 0)], 1.0).unwrap(), ReachRestore::Restored { .. }));
    assert_eq!(events(&live), [0; 4], "after the reach restore");
    at_p(&mut live);
    live.reassemble(grouped).unwrap();
    assert_eq!(events(&live), [0; 4], "after the reassembly");
    at_p(&mut live);
    live.restore_image(&image).unwrap();
    assert_eq!(events(&live), [0; 4], "after the whole restore");
}

/// L3 item 2 (and item 4 through it): the whole state at frame F of a masked replay is the reach's groups, saved in
/// the replaying copy, composed with the replaced history's keyframe at F for everything else. The copy is built at
/// P0, A's reach is restored at K and replayed to F with a late kick (B, unreached and asleep, is left as it is). The
/// composed state, restored into a world rebuilt at K, is the full replay's at F, hash and future (an odd span K..F).
/// A joiner's rewind (L4 design 3) restores reach and joiner from such a composed image at a common step.
#[test]
fn a_masked_replay_s_state_composed_with_the_replaced_history_is_the_full_replay_s() {
    const K: u64 = 400;
    const F: u64 = 433;
    const P0: u64 = 460;
    let late = |pw: &mut PhysicsWorld, f: u64| {
        if f == K + 5 {
            pw.push(oid(0, 3), Push::Impulse([1.0, 6.0, 0.0])).unwrap();
        }
    };
    let engine = PhysicsConfig::engine();
    let mut live = scene();
    for f in 0..K {
        frame(&mut live, f);
    }
    let (at_k, _) = grouped_keyframe(&mut live).unwrap();
    let (whole, check) = (live.save_transfer().unwrap(), live.check_hash().unwrap());
    for f in K..F {
        frame(&mut live, f);
    }
    let (at_f, _) = grouped_keyframe(&mut live).unwrap();
    let Keyframe::Grouped(rest) = &at_f else { panic!("grouped at F") };
    for f in F..P0 {
        frame(&mut live, f);
    }
    let mut copy =
        PhysicsWorld::from_transfer(engine, &live.save_transfer().unwrap(), &live.check_hash().unwrap()).unwrap();
    let seeds: Vec<ObjectId> = (0..PILE).map(|n| oid(0, n)).collect();
    assert!(matches!(copy.restore_reach(&at_k, &seeds, 1.0).unwrap(), ReachRestore::Restored { .. }));
    for f in K..F {
        late(&mut copy, f);
        frame(&mut copy, f);
    }
    let (reach, _) = copy.save_grouped_of(&seeds, None).unwrap();
    assert!(reach.groups.values().all(|g| g.members.iter().all(|m| *m < oid(1, 0))), "A's groups only");
    let reached: BTreeSet<ObjectId> = seeds.iter().copied().collect();
    let composed = GroupedImage::compose(&reach, &reached, rest).unwrap();
    let Keyframe::Grouped(k_image) = &at_k else { panic!("grouped at K") };
    assert!(GroupedImage::compose(&reach, &reached, k_image).is_err(), "another step refuses it");
    let other = rest.groups.values().find(|g| g.members.len() > 1 && !reached.contains(&g.members[0]));
    let other = other.expect("an unreached group of two or more at F");
    let straddling: BTreeSet<ObjectId> = reached.iter().copied().chain([other.members[1]]).collect();
    assert_eq!(
        GroupedImage::compose(&reach, &straddling, rest).unwrap_err(),
        PhysicsError::ReachNotClosed(other.members[0]),
        "a rest group half in the reach: the reach wasn't closed"
    );

    let mut full = PhysicsWorld::from_transfer(engine, &whole, &check).unwrap();
    for f in K..F {
        late(&mut full, f);
        frame(&mut full, f);
    }
    let mut back = PhysicsWorld::from_transfer(engine, &whole, &check).unwrap();
    let all: Vec<ObjectId> = (0..2).flat_map(|p| (0..PILE).map(move |n| oid(p, n))).collect();
    let got = back.restore_reach(&Keyframe::Grouped(composed), &all, 1.0).unwrap();
    assert!(matches!(got, ReachRestore::Restored { .. }), "{got:?}");
    assert_eq!(back.group_digests().unwrap(), full.group_digests().unwrap(), "the groups at F");
    assert_eq!(back.physics_hash().unwrap(), full.physics_hash().unwrap(), "at F");
    for f in F..F + 120 {
        frame(&mut back, f);
        frame(&mut full, f);
        assert_eq!(back.physics_hash().unwrap(), full.physics_hash().unwrap(), "frame {f}");
    }
}

/// L3, @engine-architect's M1: a body the replay removed stays out of the composed state, though the replaced
/// history still holds it at F, alone in its group (so no body the replay saved shares a group with it). A lone ball
/// C rests far from both piles; the late entry removes it at K + 5, and the reach is A and C. Composed with the reach
/// set, C is left out; restored at K, C (bound there) is removed as gone, and the world is the full replay's at F.
#[test]
fn a_body_the_replay_removed_stays_out_of_the_composed_state() {
    const K: u64 = 400;
    const F: u64 = 433;
    let c = ObjectId::from_u128(9300);
    let late = |pw: &mut PhysicsWorld, f: u64| {
        if f == K + 5 {
            pw.remove_body(c).unwrap();
        }
    };
    let engine = PhysicsConfig::engine();
    let mut live = scene();
    let ball = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.3 }).with_density(1.0);
    live.add_body(c, &BodyDesc::new(BodyKind::Dynamic, [0.0, 0.3, 12.0]).with_shape(ball)).unwrap();
    for f in 0..K {
        frame(&mut live, f);
    }
    let (at_k, _) = grouped_keyframe(&mut live).unwrap();
    let (whole, check) = (live.save_transfer().unwrap(), live.check_hash().unwrap());
    for f in K..F {
        frame(&mut live, f);
    }
    let (at_f, _) = grouped_keyframe(&mut live).unwrap();
    let Keyframe::Grouped(rest) = &at_f else { panic!("grouped at F") };
    assert_eq!(rest.group_of(c).map(|g| g.members.clone()), Some(vec![c]), "C alone in its group at F");
    let mut copy =
        PhysicsWorld::from_transfer(engine, &live.save_transfer().unwrap(), &live.check_hash().unwrap()).unwrap();
    let mut seeds: Vec<ObjectId> = (0..PILE).map(|n| oid(0, n)).collect();
    seeds.push(c);
    assert!(matches!(copy.restore_reach(&at_k, &seeds, 1.0).unwrap(), ReachRestore::Restored { .. }));
    for f in K..F {
        late(&mut copy, f);
        frame(&mut copy, f);
    }
    let (reach, _) = copy.save_grouped_of(&seeds, None).unwrap();
    let reached: BTreeSet<ObjectId> = seeds.iter().copied().collect();
    let composed = GroupedImage::compose(&reach, &reached, rest).unwrap();
    assert!(composed.group_of(c).is_none(), "C, removed by the replay, stays out");

    let mut full = PhysicsWorld::from_transfer(engine, &whole, &check).unwrap();
    for f in K..F {
        late(&mut full, f);
        frame(&mut full, f);
    }
    let mut back = PhysicsWorld::from_transfer(engine, &whole, &check).unwrap();
    let mut all: Vec<ObjectId> = (0..2).flat_map(|p| (0..PILE).map(move |n| oid(p, n))).collect();
    all.push(c);
    let got = back.restore_reach(&Keyframe::Grouped(composed), &all, 1.0).unwrap();
    let ReachRestore::Restored { gone, .. } = got else { panic!("{got:?}") };
    assert_eq!(gone, vec![c], "C, bound at K, is removed");
    assert_eq!(back.physics_hash().unwrap(), full.physics_hash().unwrap(), "at F");
    for f in F..F + 60 {
        frame(&mut back, f);
        frame(&mut full, f);
        assert_eq!(back.physics_hash().unwrap(), full.physics_hash().unwrap(), "frame {f}");
    }
}

/// L3, @design-reviewer's question: a write-back after a step (the group removed and put back, reusing its shapes'
/// slots under new generations) leaves no hit of the step read as the new shapes'. hits() drops events whose shape id
/// is no longer valid.
#[test]
fn a_written_back_group_s_old_hits_are_dropped() {
    let mut pw = scene();
    let touches_a = |pw: &PhysicsWorld| {
        let a = pw.group_of(&[oid(0, 0)], false).unwrap().0;
        pw.hits().iter().any(|h| a.contains(&h.a) || a.contains(&h.b))
    };
    let mut f = 0;
    while f < 30 || !touches_a(&pw) {
        assert!(f < 600, "no hit on A's group by frame {f}");
        frame(&mut pw, f);
        f += 1;
    }
    let (a, _) = pw.group_of(&[oid(0, 0)], false).unwrap();
    let group = pw.save_group(&a).unwrap();
    pw.remove_group(&a).unwrap();
    pw.insert_group(&group).unwrap();
    assert!(
        pw.hits().is_empty() || pw.hits().iter().all(|h| !a.contains(&h.a) && !a.contains(&h.b)),
        "{:?}",
        pw.hits()
    );
}

/// L3 (@design-reviewer's note on step 2): a group put into a fresh world takes the step it was saved at and the
/// end-event index with it (saved at an odd step), and then steps as in the saved world, digest for digest. A second
/// group is refused, the world now holding moving bodies.
#[test]
fn a_group_put_into_a_fresh_world_takes_its_step_and_steps_as_saved() {
    const K: u64 = 401;
    let mut live = scene();
    for f in 0..K {
        frame(&mut live, f);
    }
    let a = live.group_of(&all_of(0), false).unwrap().0;
    let b = live.group_of(&all_of(1), false).unwrap().0;
    let (group_a, group_b) = (live.save_group(&a).unwrap(), live.save_group(&b).unwrap());
    let mut fresh = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let ground = ShapeDesc::new(Geometry::Box { half_extents: [40.0, 1.0, 40.0] });
    fresh
        .add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(ground))
        .unwrap();
    fresh.insert_group_into_fresh(&group_a).unwrap();
    assert_eq!(fresh.raw().step_index, K);
    assert_eq!(fresh.raw().end_event_array_index, live.raw().end_event_array_index, "the index by its parity");
    assert!(fresh.insert_group_into_fresh(&group_b).is_err(), "moving bodies now");
    let of_a = |pw: &PhysicsWorld| -> Vec<_> {
        pw.group_digests().unwrap().into_iter().filter(|d| d.key < oid(1, 0)).map(|d| d.hash).collect()
    };
    assert_eq!(of_a(&fresh), of_a(&live), "A as saved");
    for f in K..K + 60 {
        frame(&mut live, f);
        frame(&mut fresh, f);
        assert_eq!(of_a(&fresh), of_a(&live), "frame {f}: A's futures diverge");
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

/// L3's ring: `live` stepped to frame 200 with a whole keyframe there (the base), then to `K` with a grouped keyframe
/// on it, and the canonical transfer and check hash at `K`.
fn based_keyframe_at(
    live: &mut PhysicsWorld,
    k: u64,
) -> (Keyframe, Keyframe, pe_physics::Transfer, pe_physics::CheckHash) {
    for f in 0..200 {
        frame(live, f);
    }
    let (base, _) = live.save_keyframe(None, 0.0).unwrap();
    assert!(matches!(base, Keyframe::Whole { .. }), "no prev: whole");
    for f in 200..k {
        frame(live, f);
    }
    let (kf, _) = live.save_keyframe(Some(&base), 0.0).unwrap();
    assert!(matches!(kf, Keyframe::Grouped(_)), "on a base: grouped");
    (base, kf, live.save_transfer().unwrap(), live.check_hash().unwrap())
}

/// `got` equals the world rebuilt from `whole` at `from` and steps as it for 60 frames, by the id-free hash.
fn steps_as(got: &mut PhysicsWorld, whole: &pe_physics::Transfer, check: &pe_physics::CheckHash, from: u64) {
    let mut full = PhysicsWorld::from_transfer(PhysicsConfig::engine(), whole, check).unwrap();
    assert_eq!(got.physics_hash().unwrap(), full.physics_hash().unwrap(), "at {from}");
    for f in from..from + 60 {
        frame(got, f);
        frame(&mut full, f);
        assert_eq!(got.physics_hash().unwrap(), full.physics_hash().unwrap(), "frame {f}");
    }
}

/// L3's ring: a restore takes the image's statics generation, so after a restore and back (grid_root's pattern) a
/// grouped keyframe from before still reassembles directly, and the world steps as the one rebuilt from K.
#[test]
fn a_grouped_keyframe_still_reassembles_after_a_restore_and_back() {
    const K: u64 = 300;
    let mut live = scene();
    let (_, kf, whole, check) = based_keyframe_at(&mut live, K);
    for f in K..K + 30 {
        frame(&mut live, f);
    }
    let now = live.save_image().unwrap();
    live.restore_image(&now).unwrap();
    let Keyframe::Grouped(g) = &kf else { unreachable!() };
    live.reassemble(g).expect("the statics generation came back with the image");
    steps_as(&mut live, &whole, &check, K);
}

/// L3's ring: a rollback to a grouped keyframe from before a static was added takes the static away, and the world steps
/// as the one rebuilt from K.
#[test]
fn a_rollback_past_a_static_edit_takes_the_static_away() {
    const K: u64 = 300;
    let mut live = scene();
    let (_, kf, whole, check) = based_keyframe_at(&mut live, K);
    let wall = ObjectId::from_u128(9300);
    for f in K..K + 40 {
        if f == K + 10 {
            let shape = ShapeDesc::new(Geometry::Box { half_extents: [1.0, 1.0, 0.2] });
            live.add_body(wall, &BodyDesc::new(BodyKind::Static, [0.0, 1.0, 12.0]).with_shape(shape)).unwrap();
        }
        frame(&mut live, f);
    }
    live.restore_keyframe(&kf).unwrap();
    assert!(live.body_id(wall).is_none(), "the static added after K is gone");
    steps_as(&mut live, &whole, &check, K);
}

/// L3's ring: a re-run's copy seeded from a grouped keyframe (its statics and groups in an empty world) equals one
/// seeded from the whole image at the same frame.
#[test]
fn a_copy_seeded_from_a_grouped_keyframe_equals_one_from_the_whole_image() {
    const K: u64 = 300;
    let mut live = scene();
    let (_, kf, whole, check) = based_keyframe_at(&mut live, K);
    let (image, snapshot) = (live.save_image().unwrap(), live.registry_snapshot());
    let mut from_whole = PhysicsWorld::from_image_with(PhysicsConfig::engine(), &image, &snapshot).unwrap();
    let mut from_grouped = PhysicsWorld::from_keyframe_with(PhysicsConfig::engine(), &kf, &snapshot).unwrap();
    assert_eq!(from_grouped.physics_hash().unwrap(), from_whole.physics_hash().unwrap(), "at K");
    steps_as(&mut from_grouped, &whole, &check, K);
    steps_as(&mut from_whole, &whole, &check, K);
}

/// A grouped image holds its statics: it goes back into a world built from bytes (a join, a repair), and into a copy that
/// has another wall in the same place's stead, and is there the state it was saved from.
#[test]
fn a_grouped_image_brings_its_statics_into_any_world() {
    const K: u64 = 300;
    let mut live = scene();
    let (_, kf, whole, check) = based_keyframe_at(&mut live, K);
    let Keyframe::Grouped(g) = &kf else { unreachable!() };
    let at_k = g.physics_hash().unwrap();
    let mut joined = PhysicsWorld::from_transfer(PhysicsConfig::engine(), &whole, &check).unwrap();
    joined.reassemble(g).unwrap();
    assert_eq!(joined.physics_hash().unwrap(), at_k, "in a transfer's world");
    let (image, snapshot) = (live.save_image().unwrap(), live.registry_snapshot());
    let mut copy = PhysicsWorld::from_image_with(PhysicsConfig::engine(), &image, &snapshot).unwrap();
    let wall = |at: f64| {
        BodyDesc::new(BodyKind::Static, [at, 1.0, 12.0])
            .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [1.0, 1.0, 0.2] }))
    };
    live.add_body(ObjectId::from_u128(9300), &wall(0.0)).unwrap();
    copy.add_body(ObjectId::from_u128(9300), &wall(5.0)).unwrap();
    let ours = (live.physics_hash().unwrap(), copy.physics_hash().unwrap());
    assert_ne!(ours.0, ours.1, "the two walls differ");
    let (on_live, _) = live.save_grouped(None).unwrap();
    let (on_copy, _) = copy.save_grouped(None).unwrap();
    copy.reassemble(&on_live).unwrap();
    live.reassemble(&on_copy).unwrap();
    assert_eq!((copy.physics_hash().unwrap(), live.physics_hash().unwrap()), ours, "each is the other");
    live.reassemble(g).unwrap();
    assert!(!live.has_body(ObjectId::from_u128(9300)));
    assert_eq!(live.physics_hash().unwrap(), at_k, "and back at K, with no wall");
}

/// A joint to the world anchor, a static body with no object: keyframes stay grouped, and a rollback across the joint's
/// making takes the anchor away or brings it back.
#[test]
fn a_joint_to_the_world_anchor_is_saved_by_group() {
    let mut pw = scene();
    for f in 0..200 {
        frame(&mut pw, f);
    }
    let (first, _) = pw.save_keyframe(None, 0.0).unwrap();
    let (before, _) = pw.save_keyframe(Some(&first), 0.0).unwrap();
    let was = pw.physics_hash().unwrap();
    let tether = JointDesc::Spherical { a: oid(1, 0), b: None, anchor_a: [0.0; 3], anchor_b: [15.0, 2.0, 0.0] };
    pw.add_joint(JointKey(7), &tether).unwrap();
    for f in 200..210 {
        frame(&mut pw, f);
    }
    let (after, _) = pw.save_keyframe(Some(&before), 0.0).unwrap();
    let is = pw.physics_hash().unwrap();
    for (key, hash, joint) in [(&before, was, false), (&after, is, true), (&before, was, false), (&after, is, true)] {
        let Keyframe::Grouped(g) = key else { panic!("grouped") };
        pw.restore_keyframe(key).unwrap();
        assert_eq!((pw.physics_hash().unwrap(), g.physics_hash()), (hash, Some(hash)));
        assert_eq!(pw.joint_kind(JointKey(7)).is_some(), joint);
    }
    let mut straight = scene();
    for f in 0..240 {
        if f == 200 {
            straight.add_joint(JointKey(7), &tether).unwrap();
        }
        frame(&mut straight, f);
    }
    for f in 210..240 {
        frame(&mut pw, f);
    }
    assert_eq!(pw.physics_hash().unwrap(), straight.physics_hash().unwrap(), "the same future as with no rollback");
}

// ---------------------------------------------------------------------------------------
// Restores and the write marks (re-solve step 4's restore-marks follow-up, @engine-architect's rulings): a restore
// from a grouped K leaves the marks relative to K, and a save shares only the image the marks are relative to.

/// Keys every 4 frames to 600, each against the one before; from frame 300 on, the ring rolls back to the previous
/// key and re-steps its 4 frames before each save (a session that rolls back before every key). Returns the keys
/// from 300 on: (grouped, whole, groups shared).
fn ring_rolling_back(rollback: bool) -> (usize, usize, usize) {
    let mut pw = scene();
    let mut prev: Option<(u64, Keyframe)> = None;
    let (mut grouped, mut whole, mut shared) = (0, 0, 0);
    for f in 0..600 {
        if f % 4 == 0 {
            if rollback && f >= 300 {
                let (k, key) = prev.as_ref().unwrap();
                pw.restore_keyframe(key).unwrap();
                for g in *k..f {
                    frame(&mut pw, g);
                }
            }
            let (kf, counts) = pw.save_keyframe(prev.as_ref().map(|p| &p.1), GROUPED_MIN_RESTING).unwrap();
            if f >= 300 {
                match kf {
                    Keyframe::Grouped(_) => grouped += 1,
                    Keyframe::Whole { .. } => whole += 1,
                }
                shared += counts.shared;
            }
            prev = Some((f, kf));
        }
        frame(&mut pw, f);
    }
    (grouped, whole, shared)
}

/// A ring that rolls back before every key keeps grouped keys that share B's resting groups, as one that never rolls
/// back does (before the follow-up: 0 of 75 grouped). Every shared group is checked against a fresh save (debug).
#[test]
fn a_ring_that_rolls_back_before_every_key_still_shares_the_resting_groups() {
    let (g0, w0, s0) = ring_rolling_back(false);
    let (g1, w1, s1) = ring_rolling_back(true);
    assert_eq!((g0, w0), (75, 0), "no rollback: every key from 300 on is grouped");
    assert_eq!((g1, w1), (g0, w0), "rolling back before each key changes no key's kind");
    assert!(s1 > 0 && s1 == s0, "and shares as much ({s1} against {s0})");
}

/// After a restore of a grouped K, K's resting groups are shared by the next save: at once, and 4 frames on. A world
/// restored from K by its groups steps on as one restored whole from K's transfer, frame by frame, with the lowered
/// sleep stamps (they are bookkeeping only: no step reads them).
#[test]
fn a_restored_grouped_keyframe_s_resting_groups_are_shared_and_it_steps_as_a_whole_restore() {
    const K: u64 = 400;
    let mut pw = scene();
    for f in 0..K {
        frame(&mut pw, f);
    }
    let (whole, check) = (pw.save_transfer().unwrap(), pw.check_hash().unwrap());
    let (k, _) = grouped_keyframe(&mut pw).unwrap();
    let Keyframe::Grouped(kg) = &k else { panic!("K is grouped") };
    let resting = kg.groups.values().filter(|g| g.asleep).count();
    assert!(resting > 0, "B rests at K");
    for f in K..K + 8 {
        frame(&mut pw, f);
    }
    pw.restore_keyframe(&k).unwrap();
    let (_, at_once) = pw.save_grouped(Some(kg)).unwrap();
    assert_eq!(at_once.shared, resting, "right after the restore, every resting group of K is shared");
    pw.restore_keyframe(&k).unwrap();
    let mut full = PhysicsWorld::from_transfer(PhysicsConfig::engine(), &whole, &check).unwrap();
    assert_eq!(pw.physics_hash().unwrap(), full.physics_hash().unwrap(), "at K");
    for f in K..K + 4 {
        frame(&mut pw, f);
        frame(&mut full, f);
        assert_eq!(pw.physics_hash().unwrap(), full.physics_hash().unwrap(), "frame {f}");
    }
    let (_, later) = pw.save_grouped(Some(kg)).unwrap();
    assert!(later.shared > 0, "4 frames on, the groups still resting are shared");
    for f in K + 4..K + 180 {
        frame(&mut pw, f);
        frame(&mut full, f);
        assert_eq!(pw.physics_hash().unwrap(), full.physics_hash().unwrap(), "frame {f}: the futures diverge");
    }
}

/// The identity guard, the older-keyframe case: K1 saved, a sleeping body of B posed (it stays asleep), K2 saved
/// (taking the mark), then a save against K1, as the ring's set filter can ask. K1's image of B's group predates the
/// pose, so it is not shared (before the follow-up it was, and the debug check panicked).
#[test]
fn a_save_against_an_older_keyframe_misses_no_write_a_later_save_took() {
    let mut pw = scene();
    let (images, _, _) = keyframes(&mut pw, 400);
    let (k1, _) = pw.save_grouped(Some(&images.last().unwrap().1)).unwrap();
    let b = oid(1, 0);
    assert!(k1.group_of(b).unwrap().asleep, "B is asleep");
    let mut pose = pw.pose(b).unwrap();
    pose.position[1] += 0.001;
    pw.set_pose(b, pose).unwrap();
    assert!(!pw.is_awake(b).unwrap(), "the pose set left B asleep");
    let (k2, _) = pw.save_grouped(Some(&k1)).unwrap();
    assert!(!std::sync::Arc::ptr_eq(k1.group_of(b).unwrap(), k2.group_of(b).unwrap()), "K2 saved B's group afresh");
    let (k3, _) = pw.save_grouped(Some(&k1)).unwrap();
    assert!(!std::sync::Arc::ptr_eq(k1.group_of(b).unwrap(), k3.group_of(b).unwrap()), "K1's stale image isn't shared");
    let (_, counts) = pw.save_grouped(Some(&k3)).unwrap();
    assert!(counts.shared > 0, "against the reference itself, it is shared again");
}

/// The identity guard, the ways the marks lose their reference: a transfer restore, a world imported from a transfer
/// and a copy built from an image each hold K1's state, yet the next save shares nothing with K1 (no bookkeeping comes
/// with them: every body counts as written). Each such save becomes the reference, so the save after it shares.
#[test]
fn a_transfer_restore_or_a_copy_shares_nothing_until_the_next_save() {
    let mut pw = scene();
    let (images, _, _) = keyframes(&mut pw, 400);
    let image = pw.save_image().unwrap();
    let (whole, check) = (pw.save_transfer().unwrap(), pw.check_hash().unwrap());
    let (k1, _) = pw.save_grouped(Some(&images.last().unwrap().1)).unwrap();
    assert!(k1.groups.values().any(|g| g.asleep), "B is asleep");
    let snapshot = pw.registry_snapshot();
    let mut t = scene();
    t.restore_transfer(&whole).unwrap();
    let worlds = [
        ("transfer restore", t),
        ("import", PhysicsWorld::from_transfer(PhysicsConfig::engine(), &whole, &check).unwrap()),
        ("copy from an image", PhysicsWorld::from_image_with(PhysicsConfig::engine(), &image, &snapshot).unwrap()),
    ];
    for (how, mut w) in worlds {
        let (next, counts) = w.save_grouped(Some(&k1)).unwrap();
        assert_eq!(counts.shared, 0, "{how}: nothing shared with K1");
        let (_, again) = w.save_grouped(Some(&next)).unwrap();
        assert!(again.shared > 0, "{how}: the save after it shares");
    }
}

/// A root's scratch re-step and back (pe-replica's take_root at a cut frame): save the live image, restore the key
/// before (by its groups), step on, restore the live image. The image puts the marks, their references and the sleep
/// stamps back, so every key saved after it is as it is without the scratch, grouped and sharing alike
/// (@physics-2's count: before this, every cut-frame key was whole).
#[test]
fn a_scratch_re_step_and_back_leaves_the_next_key_as_without_it() {
    let run = |scratch: bool| {
        let mut pw = scene();
        let mut prev: Option<Keyframe> = None;
        let mut keys = Vec::new();
        for f in 0..480u64 {
            if f % 4 == 0 {
                if scratch && f >= 300 {
                    let live = pw.save_image().unwrap();
                    pw.restore_keyframe(prev.as_ref().unwrap()).unwrap();
                    for g in f - 4..f + 2 {
                        frame(&mut pw, g);
                    }
                    pw.restore_image(&live).unwrap();
                }
                let (kf, counts) = pw.save_keyframe(prev.as_ref(), GROUPED_MIN_RESTING).unwrap();
                if f >= 300 {
                    keys.push((matches!(kf, Keyframe::Grouped(_)), counts));
                }
                prev = Some(kf);
            }
            frame(&mut pw, f);
        }
        keys
    };
    let (plain, scratched) = (run(false), run(true));
    assert!(plain.iter().all(|&(g, c)| g && c.shared > 0), "without the scratch: grouped and sharing");
    assert_eq!(scratched, plain, "the scratch and back changes no key");
}

/// The bookkeeping an older image carries is that image's: restored, it shares only the groups that are still the
/// image its marks are relative to. B posed (it stays asleep) and saved afresh in K2 after the image; a restore of the
/// image (B back at its old pose) then a save against K2 doesn't share K2's image of B, whose pose is the new one.
#[test]
fn a_restore_of_an_older_image_shares_only_the_groups_its_marks_still_name() {
    let mut pw = scene();
    let (images, _, _) = keyframes(&mut pw, 400);
    let (k1, _) = pw.save_grouped(Some(&images.last().unwrap().1)).unwrap();
    let old = pw.save_image().unwrap();
    let b = oid(1, 0);
    let mut pose = pw.pose(b).unwrap();
    pose.position[1] += 0.001;
    pw.set_pose(b, pose).unwrap();
    let (k2, _) = pw.save_grouped(Some(&k1)).unwrap();
    assert!(!std::sync::Arc::ptr_eq(k1.group_of(b).unwrap(), k2.group_of(b).unwrap()), "K2 saved B afresh");
    pw.restore_image(&old).unwrap();
    let (k3, _) = pw.save_grouped(Some(&k2)).unwrap();
    assert!(!std::sync::Arc::ptr_eq(k2.group_of(b).unwrap(), k3.group_of(b).unwrap()), "K2's B, posed, isn't shared");
    pw.restore_image(&old).unwrap();
    let (_, counts) = pw.save_grouped(Some(&k1)).unwrap();
    assert!(counts.shared > 0, "against K1, whose images the old marks name, it shares");
}

/// The predictor after a whole restore (the investment): a whole key W, then the ring rolls back to the newest key
/// before each save. The key after W is grouped, saving every group afresh (nothing to reuse yet), and every key
/// after that shares B's, though each save follows a restore.
#[test]
fn after_a_whole_restore_the_next_key_is_grouped_once_enough_rests_and_the_one_after_shares() {
    let mut pw = scene();
    for f in 0..400 {
        frame(&mut pw, f);
    }
    let (w, _) = pw.save_keyframe(None, GROUPED_MIN_RESTING).unwrap();
    assert!(matches!(w, Keyframe::Whole { .. }), "no prev: whole");
    let (mut prev, mut k) = (w, 400u64);
    let mut kinds = Vec::new();
    for _ in 0..10 {
        let at = k + 4;
        for f in k..at {
            frame(&mut pw, f);
        }
        pw.restore_keyframe(&prev).unwrap();
        for f in k..at {
            frame(&mut pw, f);
        }
        let (kf, counts) = pw.save_keyframe(Some(&prev), GROUPED_MIN_RESTING).unwrap();
        kinds.push((matches!(kf, Keyframe::Grouped(_)), counts.shared));
        (prev, k) = (kf, at);
    }
    assert_eq!(kinds[0], (true, 0), "after the whole restore: grouped, every group afresh");
    assert!(kinds[1..].iter().all(|&(g, s)| g && s > 0), "then grouped and sharing: {kinds:?}");
}

/// A grouped keyframe at `k` resting on a whole one saved at step 0, before any step (a session's first key, whose
/// world never stepped: Box3D's `inv_h` and `inv_dt` are still 0 there), with the live state at `k`.
fn keyframe_on_a_step_0_base(
    live: &mut PhysicsWorld,
    k: u64,
) -> (Keyframe, pe_physics::Transfer, pe_physics::CheckHash) {
    let (base, _) = live.save_keyframe(None, 0.0).unwrap();
    assert!(matches!(base, Keyframe::Whole { step: 0, .. }), "no prev: whole, at step 0");
    for f in 0..k {
        frame(live, f);
    }
    let (kf, _) = live.save_keyframe(Some(&base), 0.0).unwrap();
    assert!(matches!(kf, Keyframe::Grouped(_)), "on a base: grouped");
    (kf, live.save_transfer().unwrap(), live.check_hash().unwrap())
}

/// @neon-reviewer's High on L4: a grouped keyframe records the world's `inv_h` and `inv_dt` as they were at its step,
/// which the id-free hash holds. A copy seeded from one resting on a step-0 base (a re-run's seed) is the live state
/// at K by the hash, not the base's step-0 values with K's bodies.
#[test]
fn a_copy_seeded_from_a_grouped_keyframe_on_a_step_0_base_is_the_state_at_k() {
    const K: u64 = 120;
    let mut live = scene();
    let (kf, whole, check) = keyframe_on_a_step_0_base(&mut live, K);
    let mut copy = PhysicsWorld::from_keyframe_with(PhysicsConfig::engine(), &kf, &live.registry_snapshot()).unwrap();
    steps_as(&mut copy, &whole, &check, K);
}

/// The same through a rollback past a static edit, which restores the step-0 base first.
#[test]
fn a_rollback_past_a_static_edit_to_a_grouped_keyframe_on_a_step_0_base_is_the_state_at_k() {
    const K: u64 = 120;
    let mut live = scene();
    let (kf, whole, check) = keyframe_on_a_step_0_base(&mut live, K);
    for f in K..K + 20 {
        if f == K + 5 {
            let shape = ShapeDesc::new(Geometry::Box { half_extents: [1.0, 1.0, 0.2] });
            let wall = BodyDesc::new(BodyKind::Static, [0.0, 1.0, 12.0]).with_shape(shape);
            live.add_body(ObjectId::from_u128(9300), &wall).unwrap();
        }
        frame(&mut live, f);
    }
    live.restore_keyframe(&kf).expect("through its base");
    steps_as(&mut live, &whole, &check, K);
}

/// A restore in place after the sim rate changed (a rate change in force from a frame after K): the world's `inv_h`
/// and `inv_dt` go back to K's with its bodies, by reassembly and by a restore of every group.
#[test]
fn a_restore_in_place_across_a_rate_change_is_the_state_at_k() {
    const K: u64 = 300;
    for every_group in [false, true] {
        let mut live = scene();
        let (_, kf, _, _) = based_keyframe_at(&mut live, K);
        let at_k = live.physics_hash().unwrap();
        for f in K..K + 20 {
            stir(&mut live, f);
            live.step(DT / 2.0).unwrap();
        }
        let Keyframe::Grouped(g) = &kf else { unreachable!() };
        if every_group {
            let leasts: Vec<ObjectId> = g.groups.keys().copied().collect();
            live.restore_groups(g, &leasts).unwrap();
        } else {
            live.reassemble(g).unwrap();
        }
        assert_eq!(live.physics_hash().unwrap(), at_k, "every group {every_group}: the state at K");
    }
}

/// A keyframe saved before any step since a static was added is grouped too: the static's image has its moved mark, and a
/// restore puts it back with the static, so its first pairs are found again.
#[test]
fn a_keyframe_before_any_step_since_a_static_was_added_has_its_mark() {
    let mut live = scene();
    let (first, _) = live.save_keyframe(None, 0.0).unwrap();
    let (kf, _) = live.save_keyframe(Some(&first), 0.0).unwrap();
    assert!(matches!(kf, Keyframe::Grouped(_)), "at step 0");
    frame(&mut live, 0);
    let (settled, _) = live.save_keyframe(Some(&kf), 0.0).unwrap();
    // In the middle of pile 0: its first step makes contacts with bodies that touched nothing of it before.
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.3, 0.3, 0.3] });
    live.add_body(ObjectId::from_u128(9300), &BodyDesc::new(BodyKind::Static, [0.0, 1.0, 0.0]).with_shape(shape))
        .unwrap();
    let (added, _) = live.save_keyframe(Some(&settled), 0.0).unwrap();
    assert!(matches!(added, Keyframe::Grouped(_)), "before a step");
    let mut hashes = vec![live.physics_hash().unwrap()];
    for f in 1..40 {
        frame(&mut live, f);
        hashes.push(live.physics_hash().unwrap());
    }
    for _ in 0..2 {
        live.restore_keyframe(&settled).unwrap();
        assert!(!live.has_body(ObjectId::from_u128(9300)));
        live.restore_keyframe(&added).unwrap();
        assert_eq!(live.physics_hash().unwrap(), hashes[0], "at the add");
        for (f, hash) in (1..40).zip(&hashes[1..]) {
            frame(&mut live, f);
            assert_eq!(live.physics_hash().unwrap(), *hash, "frame {f}");
        }
    }
}

/// pe-replica's L4 piece 7: a world built from a grouped keyframe hands its state to another world built from the same
/// registry snapshot (a masked copy, which can't save its base itself) as an image written against that world's
/// registry. The image restores with that world's registry snapshot, to the same state, stepping the same future; it
/// does not with the saving world's; and a world whose registry holds other blobs refuses to adopt.
#[test]
fn an_adopted_image_restores_against_the_adopting_world_s_registry() {
    const K: u64 = 400;
    let mut live = scene();
    keyframes(&mut live, K);
    let (grouped, _) = grouped_keyframe(&mut live).unwrap();
    assert!(matches!(grouped, Keyframe::Grouped(_)));
    let snapshot = live.registry_snapshot();
    let config = PhysicsConfig::engine();
    let mut base = PhysicsWorld::from_keyframe_with(config, &grouped, &snapshot).unwrap();
    for f in K..K + 30 {
        frame(&mut live, f);
    }
    let (later, _) = live.save_keyframe(None, 0.0).unwrap();
    let host = PhysicsWorld::from_keyframe_with(config, &later, &live.registry_snapshot()).unwrap();
    let image = host.adopt_image(&mut base).unwrap();
    assert!(!image.has_marks(), "the other world's marks, which this one never takes, stay behind");
    assert!(PhysicsWorld::from_image_with(config, &image, &base.registry_snapshot()).is_err());
    let mut back = PhysicsWorld::from_image_with(config, &image, &host.registry_snapshot()).unwrap();
    assert_eq!(back.physics_hash().unwrap(), base.physics_hash().unwrap(), "at K");
    for f in K..K + 120 {
        frame(&mut back, f);
        frame(&mut base, f);
        assert_eq!(back.physics_hash().unwrap(), base.physics_hash().unwrap(), "frame {f}: the futures diverge");
    }
    let mut stranger = scene();
    stranger.save_image().unwrap();
    let mut other = scene();
    let tetra = vec![[0.0, 0.0, 0.0], [0.9, 0.0, 0.0], [0.0, 0.9, 0.0], [0.0, 0.0, 0.9]];
    let hull = ShapeDesc::new(Geometry::Hull { points: tetra }).with_density(1.0);
    other
        .add_body(ObjectId::from_u128(9100), &BodyDesc::new(BodyKind::Dynamic, [0.0, 5.0, 0.0]).with_shape(hull))
        .unwrap();
    assert!(stranger.adopt_image(&mut other).is_err(), "other blobs: refused");
}

/// An image saved before any step under its statics (their broad-phase moved marks still set) goes back into a world that
/// has stepped since and cleared them: the marks come with the statics.
#[test]
fn an_image_saved_before_the_first_step_goes_back_after_it() {
    let mut pw = scene();
    let (early, _) = pw.save_grouped(None).unwrap();
    let at = pw.physics_hash().unwrap();
    pw.step(DT).unwrap();
    let after = pw.physics_hash().unwrap();
    for _ in 0..2 {
        pw.reassemble(&early).unwrap();
        assert_eq!(pw.physics_hash().unwrap(), at, "before the first step");
        pw.step(DT).unwrap();
        assert_eq!(pw.physics_hash().unwrap(), after, "after it");
    }
}

/// A partial restore without parking (@neon-reviewer's third Low on ring-marks): the step counter goes back to the
/// image's, and so do the references of the groups left as they are. A box asleep since before K is still shared after
/// it. A box that a ball then wakes and pushes, and that sleeps again before the step of the last save, is saved afresh.
/// Red (`refs_back_to` changes nothing): its reference stands at the later step, so its sleep looks older than that,
/// and its old image is shared (debug builds panic on the difference).
#[test]
fn a_group_a_partial_restore_left_alone_is_saved_afresh_once_it_moved() {
    let (ball, cube) = (ObjectId::from_u128(10), ObjectId::from_u128(11));
    // Both asleep at K, saved there and again 600 steps later, then the ball alone restored at K.
    let restored = || {
        let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        let ground = ShapeDesc::new(Geometry::Box { half_extents: [40.0, 1.0, 40.0] });
        pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(ground))
            .unwrap();
        let sphere = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.4 }).with_density(1.0);
        pw.add_body(ball, &BodyDesc::new(BodyKind::Dynamic, [-3.0, 0.4, 0.0]).with_shape(sphere)).unwrap();
        let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(1.0);
        pw.add_body(cube, &BodyDesc::new(BodyKind::Dynamic, [0.0, 0.4, 0.0]).with_shape(shape)).unwrap();
        for _ in 0..300 {
            pw.step(DT).unwrap();
        }
        let (at_k, _) = pw.save_grouped(None).unwrap();
        assert!(at_k.groups.len() == 2 && at_k.groups.values().all(|g| g.asleep), "two groups, asleep at K");
        for _ in 0..600 {
            pw.step(DT).unwrap();
        }
        let (later, counts) = pw.save_grouped(Some(&at_k)).unwrap();
        assert_eq!(counts.shared, 2, "both shared at the later save");
        pw.restore_groups(&at_k, &[ball]).unwrap();
        assert_eq!(pw.raw().step_index, at_k.step, "back at K");
        (pw, later)
    };

    let (mut pw, later) = restored();
    let (next, _) = pw.save_grouped(Some(&later)).unwrap();
    assert!(std::sync::Arc::ptr_eq(&next.groups[&cube], &later.groups[&cube]), "asleep since before K: still shared");

    let (mut pw, later) = restored();
    let was = pw.pose(cube).unwrap();
    pw.set_velocity(ball, [6.0, 0.0, 0.0], [0.0; 3]).unwrap();
    while !pw.is_awake(cube).unwrap() {
        assert!(pw.raw().step_index < later.step, "the ball never reached the box");
        pw.step(DT).unwrap();
    }
    for _ in 0..5 {
        pw.step(DT).unwrap();
    }
    pw.remove_body(ball).unwrap();
    while pw.is_awake(cube).unwrap() {
        pw.step(DT).unwrap();
        assert!(pw.raw().step_index < later.step, "asleep again before the later save's step");
    }
    assert_ne!(pw.pose(cube).unwrap(), was, "the ball pushed the box");
    let (next, _) = pw.save_grouped(Some(&later)).unwrap();
    assert!(!std::sync::Arc::ptr_eq(&next.groups[&cube], &later.groups[&cube]), "it moved: saved afresh");
}
