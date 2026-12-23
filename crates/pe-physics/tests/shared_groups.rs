//! Saved states share the groups that didn't change ([`pe_physics::Groups`]), and saving, going back and putting two
//! histories together cost what changed (Isolation Invariance).

use std::collections::BTreeSet;
use std::sync::Arc;

use pe_physics::{
    BodyDesc, BodyKind, GROUPED_MIN_RESTING, Geometry, GroupedImage, InPlace, JointDesc, JointKey, Keyframe, ObjectId,
    PhysicsConfig, PhysicsWorld, Push, ShapeDesc,
};

const DT: f32 = 1.0 / 60.0;

/// Ids in no order, as the game's hashes are.
fn oid(n: u32) -> ObjectId {
    let mix = |mut z: u64| {
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    let n = u64::from(n) + 1;
    ObjectId::from_u128((u128::from(mix(n.wrapping_mul(0x9e37_79b9_7f4a_7c15))) << 64) | u128::from(n))
}

fn ground() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [400.0, 1.0, 400.0] });
    pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(shape)).unwrap();
    pw
}

fn cube(pw: &mut PhysicsWorld, n: u32, at: [f64; 3]) {
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(1.0);
    pw.add_body(oid(n), &BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)).unwrap();
}

/// Cubes far apart, `n` of them, asleep.
fn field(n: u32) -> PhysicsWorld {
    let mut pw = ground();
    for i in 0..n {
        cube(&mut pw, i, [f64::from(i % 70) * 4.0 - 140.0, 0.4, f64::from(i / 70) * 4.0 - 140.0]);
    }
    for _ in 0..120 {
        pw.step(DT).unwrap();
    }
    assert!((0..n).all(|i| !pw.is_awake(oid(i)).unwrap()), "at rest");
    pw
}

/// The nodes this thread's maps have walked over or copied so far, and those their look-ups by id have passed.
fn nodes() -> [u64; 2] {
    [pe_core::idmap::visits(), pe_core::idmap::looked()]
}

fn since(from: [u64; 2]) -> [u64; 2] {
    let now = nodes();
    [now[0] - from[0], now[1] - from[1]]
}

fn grouped(k: &Keyframe) -> &GroupedImage {
    let Keyframe::Grouped(g) = k else { panic!("a whole keyframe") };
    g
}

fn hop(pw: &mut PhysicsWorld, n: u32) {
    pw.push(oid(n), Push::Impulse([0.0, 1.0, 0.0])).unwrap();
}

/// @engine-architect's High on the design. Cube B is awake at a keyframe K2 and falls asleep after it. A replay from an
/// earlier keyframe leaves B out, parked asleep, and in it cube A falls asleep before K2. The newest sleep is then not the
/// last one made: a search from the end of a list in the order the sleeps were made stops at A's and misses B's, and going
/// back to K2 would leave B asleep where it was awake.
#[test]
fn a_sleep_left_out_of_a_replay_is_still_found() {
    const A: u32 = 0;
    const B: u32 = 1;
    // Frame 0 lifts A, frame 10 lifts B; `again` lifts A once more there. After each frame `each` sees the world.
    let run = |pw: &mut PhysicsWorld,
               frames: std::ops::Range<u32>,
               again: Option<u32>,
               each: &mut dyn FnMut(u32, &mut PhysicsWorld)| {
        for f in frames {
            match f {
                0 => hop(pw, A),
                10 => hop(pw, B),
                _ => {}
            }
            if again == Some(f) {
                hop(pw, A);
            }
            pw.step(DT).unwrap();
            each(f + 1, pw);
        }
    };
    let asleep_at = |n: u32| {
        let mut at = None;
        run(&mut field(3), 0..200, None, &mut |f, pw| {
            if f > 11 && at.is_none() && !pw.is_awake(oid(n)).unwrap() {
                at = Some(f);
            }
        });
        at.expect("it sleeps again")
    };
    let (a, b) = (asleep_at(A), asleep_at(B));
    let (k1, k2, end) = (a - 3, a + 3, b + 4);
    assert!(k1 > 10 && k2 < b, "A sleeps at {a}, B at {b}");

    let mut pw = field(3);
    let base = pw.save_keyframe(None, 0.0).unwrap().0;
    let mut keys = Vec::new();
    run(&mut pw, 0..end, Some(k1), &mut |f, pw| {
        if f == k1 || f == k2 {
            let key = pw.save_keyframe(Some(keys.last().unwrap_or(&base)), 0.0).unwrap().0;
            keys.push(key);
        }
    });
    let slept = !pw.is_awake(oid(B)).unwrap();
    assert!(slept && pw.is_awake(oid(A)).unwrap(), "B slept after K2; A, lifted again, is awake");

    // A late input: A isn't lifted again. Only A is replayed.
    let InPlace::Restored { reach, .. } = pw.restore_in_place(&keys[0], &[oid(A)], 1.0).unwrap() else { panic!() };
    assert_eq!(reach, [oid(A)]);
    let mut made = None;
    run(&mut pw, k1..end, None, &mut |f, pw| {
        if f == k2 {
            made = Some(pw.save_grouped_of(&[oid(A)], None).unwrap().0);
        }
    });
    assert!(pw.unpark().unwrap());
    let old = grouped(&keys[1]);
    let new = GroupedImage::compose(&made.unwrap(), &BTreeSet::from([oid(A)]), old).unwrap();
    assert!(Arc::ptr_eq(&new.groups[&oid(B)], &old.groups[&oid(B)]) && !new.groups[&oid(B)].asleep);

    pw.restore_keyframe(&Keyframe::Grouped(new)).unwrap();
    let mut straight = field(3);
    run(&mut straight, 0..k2, None, &mut |_, _| {});
    assert!(pw.is_awake(oid(B)).unwrap(), "B is awake at K2");
    assert_eq!(pw.physics_hash().unwrap(), straight.physics_hash().unwrap(), "the world is K2's");
    for f in k2..end + 30 {
        pw.step(DT).unwrap();
        straight.step(DT).unwrap();
        assert_eq!(pw.physics_hash().unwrap(), straight.physics_hash().unwrap(), "frame {f}");
    }
}

/// Putting the replayed groups and the replaced history's together shares every other group with the latter, and so does
/// each save with the one before: a comparison names what changed and nothing else.
#[test]
fn what_didnt_change_is_shared() {
    let mut pw = field(300);
    let k0 = pw.save_keyframe(None, 0.0).unwrap().0;
    let k1 = pw.save_keyframe(Some(&k0), 0.0).unwrap().0;
    hop(&mut pw, 7);
    for _ in 0..4 {
        pw.step(DT).unwrap();
    }
    let k2 = pw.save_keyframe(Some(&k1), 0.0).unwrap().0;
    let names = |a: &GroupedImage, b: &GroupedImage| {
        let mut out = Vec::new();
        let from = pe_core::idmap::visits();
        a.groups.diff(&b.groups, |id, _, _| out.push(id));
        (out, pe_core::idmap::visits() - from)
    };
    let (changed, walked) = names(grouped(&k1), grouped(&k2));
    assert_eq!(changed, [oid(7)]);
    assert!(walked < 16, "{walked} nodes compared, of 300 groups");

    let reach = BTreeSet::from([oid(7), oid(12)]);
    let (made, _) = pw.save_grouped_of(&[oid(7), oid(12)], None).unwrap();
    let both = GroupedImage::compose(&made, &reach, grouped(&k2)).unwrap();
    let (changed, walked) = names(&both, grouped(&k2));
    assert_eq!(changed.into_iter().collect::<BTreeSet<_>>(), reach);
    assert!(walked < 32, "{walked} nodes compared, of 300 groups");
    assert_eq!(both.groups.len(), 300);
    assert_eq!((both.groups.sum().bodies, both.groups.sum().awake), (300, 1));
}

/// One rollback with three saves, in a world with `standing` cubes at rest, by the map nodes it walks: as many with
/// 4,000 as with 250, but for the maps' depth. Debug builds compare every shared group, so this counts in release only.
#[test]
#[cfg_attr(debug_assertions, ignore = "debug builds compare every shared group; run it with --release")]
fn a_rollback_doesnt_walk_what_rests() {
    let cost = |standing: u32| {
        let mut pw = field(standing);
        let mut ring = vec![pw.save_keyframe(None, 0.0).unwrap().0];
        let go = |pw: &mut PhysicsWorld, ring: &mut Vec<Keyframe>| {
            for f in 0..12u32 {
                hop(pw, f % 5);
                pw.step(DT).unwrap();
                if f % 4 == 3 {
                    ring.push(pw.save_keyframe(ring.last(), 0.0).unwrap().0);
                }
            }
        };
        go(&mut pw, &mut ring);
        go(&mut pw, &mut ring);
        let from = nodes();
        let back = ring.len() - 4;
        pw.restore_keyframe(&ring[back]).unwrap();
        ring.truncate(back + 1);
        go(&mut pw, &mut ring);
        assert!(pw.last_restore().put_back <= 5 && pw.last_restore().left >= standing as usize - 5);
        since(from)
    };
    let ([small, few], [large, many]) = (cost(250), cost(4000));
    // Five groups at four states, each a path of at most four more nodes, in the two maps and the reference.
    assert!(large < small + 5 * 4 * 4 * 3, "{small} nodes walked with 250 cubes at rest, {large} with 4,000");
    assert!(large < 2000, "{large}");
    // Not one look-up for each cube at rest, whatever a few more for the moving ones cost in a deeper map.
    assert!(many < few + 3750 / 2, "{few} nodes looked up with 250 cubes at rest, {many} with 4,000");
}

/// A world built from a grouped keyframe takes its groups as the marks' reference: its first save shares them all.
#[test]
fn a_world_built_from_a_keyframe_shares_its_groups() {
    let mut pw = field(40);
    let whole = pw.save_keyframe(None, 0.0).unwrap().0;
    hop(&mut pw, 3);
    pw.step(DT).unwrap();
    let key = pw.save_keyframe(Some(&whole), 0.0).unwrap().0;
    let mut copy = PhysicsWorld::from_keyframe_with(*pw.config(), &key, &pw.registry_snapshot()).unwrap();
    hop(&mut copy, 9);
    copy.step(DT).unwrap();
    let next = copy.save_keyframe(Some(&key), 0.0).unwrap().0;
    let mut changed = Vec::new();
    grouped(&key).groups.diff(&grouped(&next).groups, |id, _, _| changed.push(id));
    assert_eq!(changed.into_iter().collect::<BTreeSet<_>>(), BTreeSet::from([oid(3), oid(9)]));
}

/// [`PhysicsWorld::bodies_added_since`]: adds, a restore by groups, and what isn't known.
#[test]
fn the_bodies_added_since_a_generation() {
    let mut pw = field(30);
    let since = |pw: &PhysicsWorld, g: u64| pw.bodies_added_since(g).map(|v| v.into_iter().collect::<BTreeSet<_>>());
    let g0 = pw.bodies_gen();
    assert_eq!(since(&pw, g0), Some(BTreeSet::new()));
    let first = pw.save_keyframe(None, 0.0).unwrap().0;
    let key = pw.save_keyframe(Some(&first), 0.0).unwrap().0;
    cube(&mut pw, 100, [0.0, 9.0, 0.0]);
    let g1 = pw.bodies_gen();
    pw.remove_body(oid(100)).unwrap();
    cube(&mut pw, 101, [0.0, 9.0, 0.0]);
    assert_eq!(since(&pw, g0), Some(BTreeSet::from([oid(100), oid(101)])));
    assert_eq!(since(&pw, g1), Some(BTreeSet::from([oid(101)])));
    let g2 = pw.bodies_gen();
    hop(&mut pw, 4);
    pw.step(DT).unwrap();
    pw.restore_keyframe(&key).unwrap();
    assert!(!pw.has_body(oid(101)));
    assert_eq!(since(&pw, g2), Some(BTreeSet::from([oid(4)])), "only the group put back");
    let other = field(1).bodies_gen();
    assert_eq!(since(&pw, other), None, "another world's generation");
    pw.restore_keyframe(&first).unwrap();
    assert_eq!(since(&pw, g2), None, "a whole image replaced every body");
    let g3 = pw.bodies_gen();
    for n in 0..5000 {
        cube(&mut pw, 1000 + n, [0.0, 50.0 + f64::from(n), 0.0]);
    }
    assert_eq!(since(&pw, g3), None, "long past");
    assert_eq!(pw.bodies_added_since(pw.bodies_gen()), Some(Vec::new()));
}

/// The number of workers changes, and a world takes over another's, in the middle of a run: the same results.
#[test]
fn the_workers_can_change_hands_between_two_steps() {
    let build = |workers: i32| {
        let mut pw = PhysicsWorld::new(PhysicsConfig::engine().with_workers(workers)).unwrap();
        let shape = ShapeDesc::new(Geometry::Box { half_extents: [60.0, 1.0, 60.0] });
        pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(shape))
            .unwrap();
        for n in 0..240u32 {
            cube(&mut pw, n, [f64::from(n % 6) * 0.7, 0.5 + f64::from(n / 36), f64::from((n / 6) % 6) * 0.7]);
        }
        pw
    };
    let (mut one, mut old, mut new) = (build(1), build(3), build(1));
    for f in 0..90 {
        if f == 30 {
            new.take_workers_from(&mut old);
            assert_eq!((new.config().workers, old.config().workers), (3, 1));
        }
        if f == 60 {
            old.set_workers(2);
        }
        for pw in [&mut one, &mut old, &mut new] {
            pw.step(DT).unwrap();
        }
        let hash = one.physics_hash().unwrap();
        assert_eq!([old.physics_hash().unwrap(), new.physics_hash().unwrap()], [hash; 2], "frame {f}");
    }
}

/// A joint's ends are found through the body, also after a rollback put it in another slot; the world anchor has none.
#[test]
fn a_joint_names_its_ends() {
    let mut pw = field(12);
    let whole = pw.save_keyframe(None, 0.0).unwrap().0;
    let (between, held) = (JointKey(5), JointKey(6));
    let [a, b] = [2, 3].map(|n| pw.pose(oid(n)).unwrap().position[0]);
    let anchors = [0.0; 3];
    let desc = |a, b, length| JointDesc::Distance { a, b, anchor_a: anchors, anchor_b: anchors, length };
    pw.add_joint(between, &desc(oid(2), Some(oid(3)), (b - a) as f32)).unwrap();
    let ends = Some((Some(oid(2)), Some(oid(3))));
    assert_eq!(pw.joint_objects(between), ends);
    let key = pw.save_keyframe(Some(&whole), 0.0).unwrap().0;
    hop(&mut pw, 2);
    pw.step(DT).unwrap();
    pw.restore_keyframe(&key).unwrap();
    assert_eq!(pw.last_restore().put_back, 2);
    assert_eq!(pw.joint_objects(between), ends);
    pw.add_joint(held, &desc(oid(8), None, 1.0)).unwrap();
    assert_eq!(pw.joint_objects(held), Some((Some(oid(8)), None)));
}

fn wall(pw: &mut PhysicsWorld, n: u32, at: [f64; 3], half: [f32; 3]) {
    let shape = ShapeDesc::new(Geometry::Box { half_extents: half });
    pw.add_body(oid(n), &BodyDesc::new(BodyKind::Static, at).with_shape(shape)).unwrap();
}

/// Walls placed and taken away in the frames a rollback goes over, among cubes at rest: each state is the one a run with
/// no rollback has, the keyframes stay grouped, and only what the walls touch is put back.
///
/// Wall 900 lands so close beside sleeping cube 5 that they pair without touching: the cube's record changes, and nothing
/// wakes it. It comes after the first save by group (at 4): one before shares nothing, so the cube would be saved afresh
/// whether marked or not. Wall 901 stands under cube 6, which falls when it goes. Reds: `quiet_contacts` left unread; the bodies a
/// removed static touched left unmarked.
#[test]
fn walls_come_and_go_under_rollbacks() {
    let build = || {
        let mut pw = field(60);
        let at = pw.pose(oid(6)).unwrap().position;
        wall(&mut pw, 901, [at[0] + 2.0, 0.5, at[2]], [0.45, 0.5, 0.45]);
        cube(&mut pw, 200, [at[0] + 2.0, 1.4, at[2]]);
        for _ in 0..120 {
            pw.step(DT).unwrap();
        }
        assert!(!pw.is_awake(oid(200)).unwrap());
        pw
    };
    let act = |pw: &mut PhysicsWorld, f: u32| {
        let beside = pw.pose(oid(5)).unwrap().position;
        match f {
            5 => wall(pw, 900, [beside[0] + 0.4 + 0.1 + 0.02, 0.5, beside[2]], [0.1, 0.5, 0.5]),
            9 => pw.remove_body(oid(901)).unwrap(),
            17 => pw.remove_body(oid(900)).unwrap(),
            20 => wall(pw, 901, [0.0, 7.0, 0.0], [0.3; 3]),
            _ => {}
        }
        hop(pw, f % 3);
        pw.step(DT).unwrap();
    };
    let mut straight = build();
    let mut hashes = vec![straight.physics_hash().unwrap()];
    let of_five = |pw: &PhysicsWorld| {
        let groups = pw.physics_hash_and_groups().unwrap().2;
        groups.into_iter().find(|g| g.members.contains(&oid(5))).unwrap().hash
    };
    for f in 0..60 {
        let before = (f == 5).then(|| of_five(&straight));
        act(&mut straight, f);
        hashes.push(straight.physics_hash().unwrap());
        if let Some(before) = before {
            assert!(!straight.is_awake(oid(5)).unwrap(), "the wall beside it wakes nothing");
            assert_ne!(before, of_five(&straight), "but the cube's record has the pair");
        }
    }

    let mut pw = build();
    let mut ring = vec![(0u32, pw.save_keyframe(None, 0.0).unwrap().0)];
    for f in 0..60u32 {
        act(&mut pw, f);
        let now = f + 1;
        assert_eq!(pw.physics_hash().unwrap(), hashes[now as usize], "frame {now}");
        if now % 4 == 0 {
            let key = pw.save_keyframe(ring.last().map(|k| &k.1), 0.0).unwrap().0;
            assert_eq!(grouped(&key).physics_hash(), Some(hashes[now as usize]), "the keyframe at {now}");
            ring.push((now, key));
        }
        // Back 4 to 16 frames, twice where a wall came or went in between, and forward again.
        if now % 6 == 0 && ring.len() > 5 {
            for back in [ring.len() - 4, ring.len() - 2] {
                let (at, key) = &ring[back];
                pw.restore_keyframe(key).unwrap();
                assert_eq!(pw.physics_hash().unwrap(), hashes[*at as usize], "back at {at} from {now}");
                assert!(pw.last_restore().put_back < 12, "{:?} from {now} to {at}", pw.last_restore());
                for g in *at..now {
                    act(&mut pw, g);
                    assert_eq!(pw.physics_hash().unwrap(), hashes[g as usize + 1], "frame {} again", g + 1);
                }
            }
        }
    }
}

/// Placing one wall costs a save and a restore no more in a world with 2,000 other walls.
#[test]
#[cfg_attr(debug_assertions, ignore = "debug builds compare every shared group; run it with --release")]
fn a_wall_doesnt_cost_the_other_walls() {
    let cost = |walls: u32| {
        let mut pw = field(50);
        for n in 0..walls {
            wall(&mut pw, 10_000 + n, [f64::from(n % 100) * 3.0, 30.0, f64::from(n / 100) * 3.0], [0.5; 3]);
        }
        pw.step(DT).unwrap();
        let first = pw.save_keyframe(None, 0.0).unwrap().0;
        let k0 = pw.save_keyframe(Some(&first), 0.0).unwrap().0;
        pw.step(DT).unwrap();
        let from = nodes();
        wall(&mut pw, 900, [1.0, 60.0, 1.0], [0.5; 3]);
        pw.step(DT).unwrap();
        let k1 = pw.save_keyframe(Some(&k0), 0.0).unwrap().0;
        pw.step(DT).unwrap();
        pw.restore_keyframe(&k0).unwrap();
        assert!(!pw.has_body(oid(900)) && pw.last_restore().put_back == 0);
        pw.restore_keyframe(&k1).unwrap();
        assert!(pw.has_body(oid(900)) && pw.last_restore().put_back == 0);
        since(from)
    };
    let ([few, some], [many, more]) = (cost(20), cost(2000));
    assert!(many < few + 8 * 6, "{few} nodes walked with 20 walls, {many} with 2,000");
    assert!(more < some + 1980 / 2, "{some} nodes looked up with 20 walls, {more} with 2,000");
}

/// Nor in a world with 4,000 boxes at rest: the save after it stays grouped, takes afresh only the box the wall touches, and
/// going back and forward over it puts only that one back (@api-eng: beside 10,000 the frame took 41 ms while the save
/// after a wall was whole).
#[test]
#[cfg_attr(debug_assertions, ignore = "as a_wall_doesnt_cost_the_other_walls")]
fn a_wall_doesnt_cost_the_boxes_at_rest() {
    let cost = |boxes: u32| {
        let mut pw = field(boxes);
        let first = pw.save_keyframe(None, GROUPED_MIN_RESTING).unwrap().0;
        let k0 = pw.save_keyframe(Some(&first), GROUPED_MIN_RESTING).unwrap().0;
        let at = pw.pose(oid(5)).unwrap().position;
        let from = nodes();
        wall(&mut pw, 1_000_000, [at[0] + 0.52, 0.5, at[2]], [0.1, 0.5, 0.5]);
        pw.step(DT).unwrap();
        let (k1, counts) = pw.save_keyframe(Some(&k0), GROUPED_MIN_RESTING).unwrap();
        assert_eq!((counts.groups, counts.shared), (boxes as usize, boxes as usize - 1), "all but the box it touches");
        pw.step(DT).unwrap();
        for (k, there) in [(&k0, false), (&k1, true)] {
            pw.restore_keyframe(k).unwrap();
            assert_eq!(pw.has_body(oid(1_000_000)), there);
            assert!(pw.last_restore().put_back <= 1, "{:?}", pw.last_restore());
        }
        since(from)
    };
    let ([few, some], [many, more]) = (cost(250), cost(4000));
    println!("{few} nodes walked with 250 boxes, {many} with 4,000");
    // One box at three states, looked up or put into a tree at most ten times each, at most four nodes deeper. Going over all
    // boxes once is 250 nodes at least.
    assert!(many < few + 3 * 10 * 4, "{few} nodes walked with 250 boxes, {many} with 4,000");
    assert!(more < some + 3750 / 2, "{some} nodes looked up with 250 boxes, {more} with 4,000");
}

/// With every moving body awake, the states of a world of walls are still kept by group, and a save and a restore cost no
/// more with ten times the walls (@engine-architect's Medium: the walls weren't counted among what rests).
#[test]
#[cfg_attr(debug_assertions, ignore = "as a_wall_doesnt_cost_the_other_walls")]
fn awake_bodies_dont_make_a_state_copy_the_walls() {
    let cost = |walls: u32| {
        let mut pw = field(50);
        for n in 0..walls {
            wall(&mut pw, 10_000 + n, [f64::from(n % 100) * 3.0, 30.0, f64::from(n / 100) * 3.0], [0.5; 3]);
        }
        let stir = |pw: &mut PhysicsWorld| {
            (0..50).for_each(|n| hop(pw, n));
            pw.step(DT).unwrap();
        };
        stir(&mut pw);
        let first = pw.save_keyframe(None, GROUPED_MIN_RESTING).unwrap().0;
        let k0 = pw.save_keyframe(Some(&first), GROUPED_MIN_RESTING).unwrap().0;
        stir(&mut pw);
        let mut parts = Vec::new();
        let from = nodes();
        let k1 = pw.save_keyframe(Some(&k0), GROUPED_MIN_RESTING).unwrap().0;
        parts.push(since(from));
        assert_eq!((grouped(&k0).groups.sum().awake, grouped(&k1).groups.sum().awake), (50, 50));
        stir(&mut pw);
        for k in [&k0, &k1] {
            let from = nodes();
            pw.restore_keyframe(k).unwrap();
            parts.push(since(from));
            // Not counted: an image's hash reads every wall's record.
            assert_eq!(Some(pw.physics_hash().unwrap()), grouped(k).physics_hash());
        }
        // A save of the groups holding some bodies only, as a selective rollback makes (@engine-architect).
        stir(&mut pw);
        let seeds: Vec<ObjectId> = (0..50).map(oid).collect();
        let from = nodes();
        pw.save_grouped_of(&seeds, Some(grouped(&k1))).unwrap();
        parts.push(since(from));
        [0, 1].map(|i| parts.iter().map(|p| p[i]).sum::<u64>())
    };
    let (few, many) = (cost(200), cost(2000));
    println!("{few:?} nodes walked and looked up with 200 walls, {many:?} with 2,000");
    for i in 0..2 {
        assert!(many[i] < few[i] + 8 * 6, "{few:?} nodes walked and looked up with 200 walls, {many:?} with 2,000");
    }
}

/// A cube on its own, at rest, is edited to a fixed one and back, or the other way round (the game rebuilds the body under
/// the same id). Each state holds it once, as what it is then, and going back or forward over an edit gives the state a run
/// without rollbacks has (@engine-architect's High: the group it had stayed beside the fixed body).
#[test]
fn a_cube_turned_fixed_and_back_is_saved_once() {
    const TURNED: u32 = 40;
    let put = |pw: &mut PhysicsWorld, kind: BodyKind| {
        if pw.has_body(oid(TURNED)) {
            pw.remove_body(oid(TURNED)).unwrap();
        }
        let density = if kind == BodyKind::Static { 0.0 } else { 1.0 };
        let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(density);
        pw.add_body(oid(TURNED), &BodyDesc::new(kind, [0.0, 0.4, 200.0]).with_shape(shape)).unwrap();
    };
    for [first, then] in [[BodyKind::Dynamic, BodyKind::Static], [BodyKind::Static, BodyKind::Dynamic]] {
        let build = || {
            let mut pw = field(30);
            put(&mut pw, first);
            for _ in 0..90 {
                pw.step(DT).unwrap();
            }
            assert!(first == BodyKind::Static || !pw.is_awake(oid(TURNED)).unwrap());
            pw
        };
        let act = |pw: &mut PhysicsWorld, f: u32| {
            match f {
                10 | 90 => put(pw, then),
                50 => put(pw, first),
                _ => {}
            }
            if f % 25 == 3 {
                hop(pw, 0);
            }
            pw.step(DT).unwrap();
        };
        let mut straight = build();
        let mut hashes = vec![straight.physics_hash().unwrap()];
        for f in 0..130 {
            act(&mut straight, f);
            hashes.push(straight.physics_hash().unwrap());
        }

        let mut pw = build();
        let mut ring = vec![(0u32, pw.save_keyframe(None, 0.0).unwrap().0)];
        for f in 0..130u32 {
            act(&mut pw, f);
            let now = f + 1;
            if now % 4 == 0 {
                let key = pw.save_keyframe(ring.last().map(|k| &k.1), 0.0).unwrap().0;
                assert_eq!(grouped(&key).physics_hash(), Some(hashes[now as usize]), "{first:?}: the state at {now}");
                assert_eq!(pw.check_resting(None, 1).unwrap().refused_saves, 0);
                ring.push((now, key));
            }
            if now % 6 == 0 && ring.len() > 5 {
                for back in [ring.len() - 4, ring.len() - 2] {
                    let (at, key) = &ring[back];
                    pw.restore_keyframe(key).unwrap();
                    assert_eq!(pw.physics_hash().unwrap(), hashes[*at as usize], "{first:?}: back at {at} from {now}");
                    assert!(pw.last_restore().put_back < 5, "{:?}", pw.last_restore());
                    for g in *at..now {
                        act(&mut pw, g);
                        assert_eq!(pw.physics_hash().unwrap(), hashes[g as usize + 1], "{first:?}: {} again", g + 1);
                    }
                }
            }
        }
        // From any of them to any other, forward too.
        for i in [2, 20, 5, 30, 14, 1, 24, 3, 11, 29] {
            let (at, key) = &ring[i];
            pw.restore_keyframe(key).unwrap();
            assert_eq!(pw.physics_hash().unwrap(), hashes[*at as usize], "{first:?}: over to {at}");
        }
    }
}

/// A ball rolls past a sleeping cube, so close that the two pair without touching, and a state saved then has them in one
/// group. Once the ball is by, or gone, the cube's record has a contact less than that state says, though nothing wrote it
/// and it never woke: the check during play passes over it, since the next save groups the two again (@engine-architect's
/// High on the check).
#[test]
fn a_ball_that_rolled_past_is_no_fault() {
    for deleted in [false, true] {
        let mut pw = ground();
        cube(&mut pw, 5, [0.0, 0.4, 0.0]);
        for _ in 0..90 {
            pw.step(DT).unwrap();
        }
        let first = pw.save_grouped(None).unwrap().0;
        let ball = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.3 }).with_density(1.0);
        let mut ball = BodyDesc::new(BodyKind::Dynamic, [-1.5, 0.3, 0.4 + 0.3 + 0.03]).with_shape(ball);
        ball.linear_velocity = [1.5, 0.0, 0.0];
        pw.add_body(oid(7), &ball).unwrap();
        let paired = |pw: &PhysicsWorld| pw.group_of(&[oid(5)], false).unwrap().0.len() == 2;
        let until = |pw: &mut PhysicsWorld, want: bool| {
            for _ in 0..300 {
                if paired(pw) == want {
                    return;
                }
                pw.step(DT).unwrap();
            }
            panic!("paired: never {want}");
        };
        until(&mut pw, true);
        let beside = pw.save_grouped(Some(&first)).unwrap().0;
        assert_eq!(beside.group_of(oid(5)).unwrap().members.len(), 2);
        if deleted {
            pw.remove_body(oid(7)).unwrap();
        } else {
            until(&mut pw, false);
        }
        assert!(!paired(&pw) && !pw.is_awake(oid(5)).unwrap(), "it slept through");
        let check = pw.check_resting(None, 6).unwrap();
        assert_eq!((check.compared, check.wrong), (1, vec![]), "deleted: {deleted}");
        let after = pw.save_grouped(Some(&beside)).unwrap().0;
        assert_eq!(after.physics_hash(), Some(pw.physics_hash().unwrap()));
        assert_eq!(after.group_of(oid(5)).unwrap().members, [oid(5)]);
    }
}
