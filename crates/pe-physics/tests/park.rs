//! The step mask (re-solve step 4, L4's form (ii)): park every body outside a reach so a step moves only the reach,
//! then put the rest back as it was (box3d-fork park.rs, pe-physics mask.rs), and replay a reach in place from a
//! grouped keyframe. Under the canonical rules.
//!
//! Run: cargo test -p pe-physics --release --test park

mod common;

use common::{DT, splitmix64};
use pe_physics::{
    BodyDesc, BodyKind, Geometry, GroupDigest, InPlace, JointDesc, JointKey, Keyframe, ObjectId, PhysicsConfig,
    PhysicsWorld, Push, ReachRestore, ShapeDesc, compose_physics_hash,
};

const SIDE: usize = 4;
const LAYERS: usize = 3;
const PER_PILE: usize = SIDE * SIDE * LAYERS;

/// Pile p's n-th body: 1000 (p + 1) + n. The ground is 1.
fn oid(pile: usize, n: usize) -> ObjectId {
    ObjectId::from_u128(1000 * (pile as u128 + 1) + n as u128)
}

fn pile_of(id: ObjectId) -> usize {
    (id.to_u128() / 1000) as usize - 1
}

/// Pile p's centre on x: piles 0 and 1 at -60 and 60 m, a third pile at 0.
fn centre(pile: usize) -> f64 {
    [-60.0, 60.0, 0.0][pile]
}

fn body(pile: usize, n: usize) -> BodyDesc {
    let (ix, rest) = (n % SIDE, n / SIDE);
    let (iz, layer) = (rest % SIDE, rest / SIDE);
    let centre = centre(pile);
    let jitter = (n as f32 * 0.618_034).fract() * 0.2 - 0.1;
    let position = [
        f64::from((ix as f32 - SIDE as f32 * 0.5) * 1.1 + jitter) + centre,
        f64::from(0.5 + layer as f32 * 1.2),
        f64::from((iz as f32 - SIDE as f32 * 0.5) * 1.1 - jitter),
    ];
    let geometry = match n % 3 {
        0 => Geometry::Box { half_extents: [0.4, 0.4, 0.4] },
        1 => Geometry::Sphere { center: [0.0; 3], radius: 0.45 },
        _ => Geometry::Capsule { center1: [-0.3, 0.0, 0.0], center2: [0.3, 0.0, 0.0], radius: 0.25 },
    };
    BodyDesc::new(BodyKind::Dynamic, position).with_shape(ShapeDesc::new(geometry).with_density(1.0))
}

/// Joined pairs in each pile's bottom layer: bodies 2k and 2k + 1 of a row, 1.1 m apart.
fn joined(n: usize) -> bool {
    n < SIDE * SIDE && n.is_multiple_of(2) && n % SIDE < SIDE - 1
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
enum Order {
    PileByPile,
    Interleaved,
}

/// The ground, then `piles` in `order`, then their joints; under the canonical rules.
fn world(config: PhysicsConfig, order: Order, piles: &[usize]) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(config).unwrap();
    let ground = BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [100.0, 1.0, 40.0] }));
    pw.add_body(ObjectId::from_u128(1), &ground).unwrap();
    // Walls round each pile, 12 m high, 8 m out from its centre: no body of one pile can reach the other's (a kick
    // lifts a body about 5 m), so the piles' groups never meet.
    for &p in piles {
        let centre = centre(p);
        let walls = [(8.0, 0.0, 0.5, 8.5), (-8.0, 0.0, 0.5, 8.5), (0.0, 8.0, 8.5, 0.5), (0.0, -8.0, 8.5, 0.5)];
        for (k, (x, z, hx, hz)) in walls.into_iter().enumerate() {
            let desc = BodyDesc::new(BodyKind::Static, [centre + x, 6.0, z])
                .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [hx, 6.0, hz] }));
            pw.add_body(ObjectId::from_u128(10 + 4 * p as u128 + k as u128), &desc).unwrap();
        }
    }
    let mut bodies: Vec<(usize, usize)> = Vec::new();
    match order {
        Order::PileByPile => piles.iter().for_each(|&p| bodies.extend((0..PER_PILE).map(|n| (p, n)))),
        Order::Interleaved => (0..PER_PILE).for_each(|n| bodies.extend(piles.iter().map(|&p| (p, n)))),
    }
    for &(p, n) in &bodies {
        pw.add_body(oid(p, n), &body(p, n)).unwrap();
    }
    for &(p, n) in bodies.iter().rev() {
        if joined(n) {
            let d = JointDesc::Distance {
                a: oid(p, n),
                b: Some(oid(p, n + 1)),
                anchor_a: [0.0; 3],
                anchor_b: [0.0; 3],
                length: 1.1,
            };
            pw.add_joint(JointKey((p * 10000 + n) as u64), &d).unwrap();
        }
    }
    pw.set_canonical_rules(true);
    pw
}

/// Kicks that keep a pile stirred (contacts begin and end, islands merge, split, sleep and wake).
fn kick(pile: usize, frame: u64) -> Option<(ObjectId, [f32; 3])> {
    let phase = if pile == 0 { 0 } else { 7 };
    if frame < 30 || !(frame + phase).is_multiple_of(25) || frame > 1200 {
        return None;
    }
    let r = splitmix64(frame * 31 + pile as u64);
    let n = (r % PER_PILE as u64) as usize;
    let side = ((r >> 20) % 7) as f32 - 3.0;
    Some((oid(pile, n), [side, 6.0 + ((r >> 30) % 5) as f32, -side * 0.5]))
}

fn step(pw: &mut PhysicsWorld, f: u64, piles: &[usize]) {
    for &p in piles {
        if let Some((id, j)) = kick(p, f).filter(|(id, _)| pw.has_body(*id)) {
            pw.push(id, Push::Impulse(j)).unwrap();
        }
    }
    pw.step(DT).unwrap();
}

/// The groups wholly in `pile`.
fn pile_groups(pw: &PhysicsWorld, pile: usize) -> Vec<GroupDigest> {
    let groups = pw.group_digests().unwrap();
    for g in &groups {
        assert!(g.members.iter().all(|&m| pile_of(m) == pile_of(g.key)), "a group spans both piles: {:?}", g.members);
    }
    groups.into_iter().filter(|g| pile_of(g.key) == pile).collect()
}

fn pile(p: usize) -> Vec<ObjectId> {
    (0..PER_PILE).map(|n| oid(p, n)).collect()
}

/// One body of each of `pile`'s groups in the keyframe, so a reach seeded with these takes the whole pile only by
/// closing over its groups. (One body no longer reaches a stirred pile: its resting parts split off into groups of
/// their own, and what couples them again between the keyframe and now is the caller's to add, as the replica does.)
fn one_per_group(grouped: &Keyframe, pile: usize) -> Vec<ObjectId> {
    let Keyframe::Grouped(image) = grouped else { panic!("a grouped keyframe") };
    let seeds: Vec<_> = image.groups.keys().copied().filter(|&k| k >= oid(0, 0) && pile_of(k) == pile).collect();
    assert!(!seeds.is_empty() && seeds.len() < PER_PILE, "some of the pile's groups hold several bodies");
    seeds
}

/// Parking every body and putting it back, with no step between or after twenty masked steps (whose step counter is
/// then set back), leaves the world as it was: the same hash, and the same future for 300 frames.
#[test]
fn parking_everything_and_putting_it_back_changes_nothing() {
    let config = PhysicsConfig::engine();
    let (mut kept, mut parked) = (world(config, Order::PileByPile, &[0, 1]), world(config, Order::PileByPile, &[0, 1]));
    for f in 0..100 {
        step(&mut kept, f, &[0, 1]);
        step(&mut parked, f, &[0, 1]);
    }
    let n = parked.park_except(&[]).unwrap();
    assert_eq!(n, 2 * PER_PILE, "every dynamic body parked");
    assert!(parked.physics_hash().is_err(), "no hash while parked");
    assert!(parked.unpark().unwrap());
    assert_eq!(parked.physics_hash().unwrap(), kept.physics_hash().unwrap(), "parked and put back at once");

    let awake = parked.raw().solver_sets[box3d_rust::solver_set::AWAKE_SET as usize].body_sims.len();
    assert!(awake > 0, "awake bodies were parked (the piles are still moving at frame 100)");
    let (index, events) = (parked.raw().step_index, parked.raw().end_event_array_index);
    parked.park_except(&[]).unwrap();
    for _ in 0..20 {
        parked.step(DT).unwrap();
    }
    parked.unpark().unwrap();
    (parked.raw_mut().step_index, parked.raw_mut().end_event_array_index) = (index, events);
    assert_eq!(parked.group_digests().unwrap(), kept.group_digests().unwrap(), "after twenty masked steps");
    assert_eq!(parked.physics_hash().unwrap(), kept.physics_hash().unwrap(), "after twenty masked steps");
    for f in 100..400 {
        step(&mut kept, f, &[0, 1]);
        step(&mut parked, f, &[0, 1]);
        assert_eq!(parked.physics_hash().unwrap(), kept.physics_hash().unwrap(), "frame {f}: the futures diverge");
    }
}

/// With pile 1 parked, pile 0 steps as it does alone, and pile 1 comes back as it was: checked at frame 200 (parked
/// at 100, put back and parked again) and 300.
#[test]
fn a_pile_steps_as_alone_while_the_other_is_parked() {
    let config = PhysicsConfig::engine();
    let (mut both, mut alone) = (world(config, Order::PileByPile, &[0, 1]), world(config, Order::PileByPile, &[0]));
    for f in 0..100 {
        step(&mut both, f, &[0, 1]);
        step(&mut alone, f, &[0]);
    }
    assert_eq!(pile_groups(&both, 0), pile_groups(&alone, 0), "pile 0 at frame 100");
    let pile1 = pile_groups(&both, 1);
    for f in 100..300 {
        if f == 100 || f == 200 {
            assert_eq!(both.park_except(&pile(0)).unwrap(), PER_PILE, "pile 1 parked");
        }
        step(&mut both, f, &[0]);
        step(&mut alone, f, &[0]);
        if f == 199 || f == 299 {
            both.unpark().unwrap();
            assert_eq!(pile_groups(&both, 0), pile_groups(&alone, 0), "pile 0 at frame {}", f + 1);
            assert_eq!(pile_groups(&both, 1), pile1, "pile 1 as parked, at frame {}", f + 1);
        }
    }
}

/// A body kept while a pile is parked passes where the pile sits: it moves exactly as in a world without the pile.
#[test]
fn a_kept_body_passes_where_a_parked_pile_sits() {
    let config = PhysicsConfig::engine();
    let (mut with, mut without) = (world(config, Order::PileByPile, &[1]), world(config, Order::PileByPile, &[1]));
    for f in 0..120 {
        step(&mut with, f, &[1]);
        step(&mut without, f, &[1]);
    }
    for id in pile(1) {
        without.remove_body(id).unwrap();
    }
    let ball = ObjectId::from_u128(9000);
    let mut d = BodyDesc::new(BodyKind::Dynamic, [54.0, 1.5, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.3 }).with_density(1.0));
    d.linear_velocity = [9.0, 0.0, 0.0];
    with.add_body(ball, &d).unwrap();
    without.add_body(ball, &d).unwrap();
    with.park_except(&[ball]).unwrap();
    let push = Push::Impulse([0.0, 1.0, 0.0]);
    assert!(with.push(oid(1, 0), push).is_err(), "a parked body can't be pushed");
    assert!(with.push(ball, Push::Impulse([0.0; 3])).is_ok(), "a kept one can");
    for f in 0..90 {
        with.step(DT).unwrap();
        without.step(DT).unwrap();
        let (a, b) = (with.pose(ball).unwrap(), without.pose(ball).unwrap());
        assert_eq!(a.position, b.position, "frame {f}: the ball's path");
    }
    with.unpark().unwrap();
    let ball_group = |pw: &PhysicsWorld| pw.group_digests().unwrap().into_iter().find(|g| g.key == ball).unwrap();
    assert_eq!(ball_group(&with), ball_group(&without), "the ball's group at the end");
}

/// The in-place replay: a late kick at frame 210 into pile 0, replayed from the keyframe at 200 to 260 with only pile 0
/// moved back and stepped (pile 1 parked at 260), ends with the full replay's hash.
#[test]
fn a_reach_replayed_in_place_ends_as_the_full_replay() {
    let config = PhysicsConfig::engine();
    let mut pw = world(config, Order::PileByPile, &[0, 1]);
    for f in 0..200 {
        step(&mut pw, f, &[0, 1]);
    }
    let key = pw.save_image().unwrap();
    let grouped = Keyframe::Grouped(pw.save_grouped(None).unwrap().0);
    for f in 200..260 {
        step(&mut pw, f, &[0, 1]);
    }
    let live = pw.save_image().unwrap();
    let late = |pw: &mut PhysicsWorld, f: u64| {
        if f == 210 {
            pw.push(oid(0, 7), Push::Impulse([2.0, 5.0, 0.0])).unwrap();
        }
    };

    // The full replay.
    pw.restore_image(&key).unwrap();
    for f in 200..260 {
        late(&mut pw, f);
        step(&mut pw, f, &[0, 1]);
    }
    let full = (pw.physics_hash().unwrap(), pw.group_digests().unwrap());

    // In place, from the live world at 260.
    pw.restore_image(&live).unwrap();
    let InPlace::Restored { reach, gone, parked, .. } = pw.restore_in_place(&grouped, &pile(0), 1.0).unwrap() else {
        panic!("a grouped keyframe under a share of 1 restores");
    };
    assert_eq!((reach, gone, parked), (pile(0), vec![], PER_PILE), "pile 0 back, pile 1 parked");
    for f in 200..260 {
        late(&mut pw, f);
        step(&mut pw, f, &[0]);
    }
    pw.unpark().unwrap();
    assert_eq!(pw.group_digests().unwrap(), full.1, "the groups");
    assert_eq!(pw.physics_hash().unwrap(), full.0, "the hash");
}

/// The reach is closed in place: given one body of each of pile 0's groups, restore_in_place grows it to those bodies'
/// groups at the keyframe and now, all of pile 0, and the replay still ends as the full replay.
#[test]
fn a_reach_given_one_body_is_closed_over_its_groups() {
    let config = PhysicsConfig::engine();
    let mut pw = world(config, Order::PileByPile, &[0, 1]);
    for f in 0..200 {
        step(&mut pw, f, &[0, 1]);
    }
    let key = pw.save_image().unwrap();
    let grouped = Keyframe::Grouped(pw.save_grouped(None).unwrap().0);
    for f in 200..260 {
        step(&mut pw, f, &[0, 1]);
    }
    let live = pw.save_image().unwrap();
    let late = |pw: &mut PhysicsWorld, f: u64| {
        if f == 210 {
            pw.push(oid(0, 7), Push::Impulse([2.0, 5.0, 0.0])).unwrap();
        }
    };
    let seeds = one_per_group(&grouped, 0);
    let now = pw.group_of(&seeds, false).unwrap().0;
    pw.restore_image(&key).unwrap();
    let then = pw.group_of(&seeds, false).unwrap().0;
    for f in 200..260 {
        late(&mut pw, f);
        step(&mut pw, f, &[0, 1]);
    }
    let full = pw.physics_hash().unwrap();

    pw.restore_image(&live).unwrap();
    let InPlace::Restored { reach, parked, .. } = pw.restore_in_place(&grouped, &seeds, 1.0).unwrap() else {
        panic!("a grouped keyframe under a share of 1 restores");
    };
    assert_eq!(reach, pile(0), "the reach grew from {} seeds to the pile", seeds.len());
    assert!(then.iter().chain(&now).all(|id| reach.contains(id)), "it holds both groups");
    assert!(reach.iter().all(|&id| pile_of(id) == 0), "and nothing of pile 1");
    assert_eq!(parked, 2 * PER_PILE - reach.len(), "the rest is parked");
    for f in 200..260 {
        late(&mut pw, f);
        step(&mut pw, f, &[0]);
    }
    pw.unpark().unwrap();
    assert_eq!(pw.physics_hash().unwrap(), full, "the hash");
}

/// The in-place replay from a grouped keyframe (E10, no scratch world): a late kick at 210 into pile 0, replayed from
/// the keyframe at 200 with only pile 0's groups put back and stepped, ends with the full replay's hash, over an even
/// and an odd span (Box3D's event buffer index flips each step, so it must go back with the step counter).
#[test]
fn a_reach_replayed_in_place_from_a_grouped_keyframe_ends_as_the_full_replay() {
    for until in [260u64, 261] {
        let config = PhysicsConfig::engine();
        let mut pw = world(config, Order::PileByPile, &[0, 1]);
        for f in 0..200 {
            step(&mut pw, f, &[0, 1]);
        }
        let key = pw.save_image().unwrap();
        let grouped = Keyframe::Grouped(pw.save_grouped(None).unwrap().0);
        for f in 200..until {
            step(&mut pw, f, &[0, 1]);
        }
        let live = pw.save_image().unwrap();
        let late = |pw: &mut PhysicsWorld, f: u64| {
            if f == 210 {
                pw.push(oid(0, 7), Push::Impulse([2.0, 5.0, 0.0])).unwrap();
            }
        };
        pw.restore_image(&key).unwrap();
        for f in 200..until {
            late(&mut pw, f);
            step(&mut pw, f, &[0, 1]);
        }
        let full = (pw.physics_hash().unwrap(), pw.group_digests().unwrap());

        pw.restore_image(&live).unwrap();
        let seeds = one_per_group(&grouped, 0);
        let InPlace::Restored { reach, parked, .. } = pw.restore_in_place(&grouped, &seeds, 1.0).unwrap() else {
            panic!("until {until}: a grouped keyframe under a share of 1 restores");
        };
        assert!(reach.iter().all(|&id| pile_of(id) == 0), "until {until}: nothing of pile 1 in the reach");
        assert_eq!(reach, pile(0), "until {until}: the reach grew from {} seeds to the pile", seeds.len());
        assert_eq!(parked, 2 * PER_PILE - reach.len(), "until {until}: the rest is parked");
        for f in 200..until {
            late(&mut pw, f);
            step(&mut pw, f, &[0]);
        }
        pw.unpark().unwrap();
        assert_eq!(pw.group_digests().unwrap(), full.1, "until {until}: the groups");
        assert_eq!(pw.physics_hash().unwrap(), full.0, "until {until}: the hash");
    }
}

/// L4 piece 4's masked root: at every frame of an in-place replay, the parked world's shared digest and unparked
/// groups, composed with the replaced history's groups at that frame that hold no reached body, give the full
/// replay's physics hash there. The replaced history's groups come from a record (L4's root log), never the parked
/// bodies.
#[test]
fn a_masked_replays_unparked_digests_with_the_replaced_rows_compose_the_full_hash() {
    let config = PhysicsConfig::engine();
    let mut pw = world(config, Order::PileByPile, &[0, 1]);
    for f in 0..200 {
        step(&mut pw, f, &[0, 1]);
    }
    let key = pw.save_image().unwrap();
    let grouped = Keyframe::Grouped(pw.save_grouped(None).unwrap().0);
    let mut rows = Vec::new();
    for f in 200..260 {
        step(&mut pw, f, &[0, 1]);
        let (hash, _, groups) = pw.physics_hash_and_groups().unwrap();
        assert_eq!(hash, pw.physics_hash().unwrap(), "one encoding, the same hash");
        rows.push(groups);
    }
    let live = pw.save_image().unwrap();
    let late = |pw: &mut PhysicsWorld, f: u64| {
        if f == 210 {
            pw.push(oid(0, 7), Push::Impulse([2.0, 5.0, 0.0])).unwrap();
        }
    };
    pw.restore_image(&key).unwrap();
    let mut full = Vec::new();
    let mut full_parts = Vec::new();
    for f in 200..260 {
        late(&mut pw, f);
        step(&mut pw, f, &[0, 1]);
        full.push(pw.physics_hash().unwrap());
        let (_, shared, groups) = pw.physics_hash_and_groups().unwrap();
        full_parts.push((shared, groups, pw.shared_records().unwrap()));
    }
    pw.restore_image(&live).unwrap();
    let seeds = one_per_group(&grouped, 0);
    let InPlace::Restored { reach, .. } = pw.restore_in_place(&grouped, &seeds, 1.0).unwrap() else {
        panic!("a grouped keyframe under a share of 1 restores");
    };
    assert!(pw.group_digests().is_err(), "the whole digests refuse a parked world");
    let mut differ = 0;
    for (i, f) in (200..260).enumerate() {
        late(&mut pw, f);
        step(&mut pw, f, &[0]);
        let (shared, mut groups) = pw.unparked_digests().unwrap();
        assert!(groups.iter().flat_map(|g| &g.members).all(|m| reach.contains(m)), "{f}: only the reach's groups");
        groups.extend(rows[i].iter().filter(|g| !g.members.iter().any(|m| reach.contains(m))).cloned());
        groups.sort_by_key(|g| g.key);
        if compose_physics_hash(&shared, &groups) != Some(full[i]) {
            let (fs, fg, fr) = &full_parts[i];
            let mr = pw.shared_records().unwrap();
            for (a, b) in mr.iter().zip(fr) {
                if a != b {
                    let at = a.iter().zip(b).position(|(x, y)| x != y);
                    eprintln!(
                        "DIFF class {} len {} vs {} first diff at byte {at:?}: {:?} vs {:?}",
                        a[0],
                        a.len(),
                        b.len(),
                        &a[..a.len().min(64)],
                        &b[..b.len().min(64)]
                    );
                }
            }
            eprintln!("records {} vs {}", mr.len(), fr.len());
            let only_m: Vec<_> = groups.iter().filter(|g| !fg.contains(g)).map(|g| (g.key, g.members.len())).collect();
            let only_f: Vec<_> = fg.iter().filter(|g| !groups.contains(g)).map(|g| (g.key, g.members.len())).collect();
            panic!(
                "{f}: shared equal {}, groups {} vs {}, only masked {only_m:?}, only full {only_f:?}",
                *fs == shared,
                groups.len(),
                fg.len()
            );
        }
        let unmasked =
            rows[i].iter().filter(|g| g.members.iter().any(|m| reach.contains(m))).cloned().collect::<Vec<_>>();
        differ += usize::from(
            unmasked
                != groups.iter().filter(|g| g.members.iter().any(|m| reach.contains(m))).cloned().collect::<Vec<_>>(),
        );
    }
    assert!(differ > 0, "the late push changed the reach's groups (else the test shows nothing)");
}

/// The per-body digests compose by group across a shared static (pe-physics digest.rs): two histories that differ
/// in pile 1 alone have the same ground and walls digests, so one history's statics and pile 0 with the other's pile
/// 1 are the other's digests. A static's digest covers no contacts (re-solve step 4's masked root takes the
/// unreached bodies' rows from the replaced history).
#[test]
fn per_body_digests_compose_by_group_across_a_shared_static() {
    let config = PhysicsConfig::engine();
    let (mut a, mut b) = (world(config, Order::PileByPile, &[0, 1]), world(config, Order::PileByPile, &[0, 1]));
    for f in 0..200 {
        if f == 120 {
            b.push(oid(1, 7), Push::Impulse([2.0, 5.0, 0.0])).unwrap();
        }
        step(&mut a, f, &[0, 1]);
        step(&mut b, f, &[0, 1]);
    }
    let (da, db) = (a.body_digests().unwrap(), b.body_digests().unwrap());
    let pile1 = |id: &ObjectId| id.to_u128() >= 2000;
    assert_ne!(
        da.iter().filter(|(id, _)| pile1(id)).collect::<Vec<_>>(),
        db.iter().filter(|(id, _)| pile1(id)).collect::<Vec<_>>(),
        "the push changed pile 1"
    );
    let mut composed: Vec<_> =
        da.iter().filter(|(id, _)| !pile1(id)).chain(db.iter().filter(|(id, _)| pile1(id))).copied().collect();
    composed.sort_by_key(|(id, _)| *id);
    assert_eq!(composed, db, "A's statics and pile 0 with B's pile 1 are B's digests");
}

/// The fallback at K: a reach holding more than the allowed share of the keyframe's awake bodies is refused as
/// TooLarge before anything changes (nothing restored, nothing parked); under the share it is restored.
#[test]
fn a_reach_too_large_at_the_keyframe_changes_nothing() {
    let config = PhysicsConfig::engine();
    let mut pw = world(config, Order::PileByPile, &[0, 1]);
    for f in 0..200 {
        step(&mut pw, f, &[0, 1]);
    }
    let (image, _) = pw.save_grouped(None).unwrap();
    let awake: usize = image.groups.values().filter(|g| !g.asleep).map(|g| g.members.len()).sum();
    assert!(awake > PER_PILE, "both piles are stirred at the keyframe: {awake} awake");
    for f in 200..230 {
        step(&mut pw, f, &[0, 1]);
    }
    let before = pw.physics_hash().unwrap();
    let grouped = Keyframe::Grouped(image);
    let both = [one_per_group(&grouped, 0), one_per_group(&grouped, 1)].concat();
    let got = pw.restore_in_place(&grouped, &both, 0.5).unwrap();
    let InPlace::TooLarge { awake: a, awake_reached, reach } = got else { panic!("both piles: {got:?}") };
    assert_eq!(a, awake);
    assert!(awake_reached * 2 > awake && reach > 1, "{awake_reached} of {awake}, reach {reach}");
    assert_eq!(pw.parked(), None, "nothing parked");
    assert_eq!(pw.physics_hash().unwrap(), before, "nothing restored");
    let got = pw.restore_in_place(&grouped, &both, 1.0).unwrap();
    assert!(matches!(got, InPlace::Restored { parked: 0, .. }), "under a share of 1 it restores: {got:?}");
    pw.unpark().unwrap();
}

/// L4's joiner (re-solve step 4, L4 design section 3): a late kick into pile 0 at 210 is replayed in place from K =
/// 200 with piles 1 and 2 parked; at 230 a late kick into pile 1 arrives, so pile 1 joins. Its live bodies are parked
/// at the present, so it is unparked alone (`unpark_bodies`; pile 2 stays parked), and the grown reach is restored at
/// a common step, here K, and re-stepped. After the unpark the world equals the whole replay with both kicks.
#[test]
fn a_joiner_is_unparked_alone_and_the_grown_reach_replays_from_a_common_step() {
    let config = PhysicsConfig::engine();
    let piles = [0, 1, 2];
    let mut pw = world(config, Order::PileByPile, &piles);
    for f in 0..200 {
        step(&mut pw, f, &piles);
    }
    let key = pw.save_image().unwrap();
    let grouped = Keyframe::Grouped(pw.save_grouped(None).unwrap().0);
    for f in 200..260 {
        step(&mut pw, f, &piles);
    }
    let live = pw.save_image().unwrap();
    let late = |pw: &mut PhysicsWorld, f: u64| {
        if f == 210 {
            pw.push(oid(0, 7), Push::Impulse([2.0, 5.0, 0.0])).unwrap();
        }
        if f == 230 && pw.has_body(oid(1, 7)) && !pw.is_parked(oid(1, 7)) {
            pw.push(oid(1, 7), Push::Impulse([-2.0, 5.0, 0.0])).unwrap();
        }
    };
    pw.restore_image(&key).unwrap();
    for f in 200..260 {
        late(&mut pw, f);
        step(&mut pw, f, &piles);
    }
    let full = (pw.physics_hash().unwrap(), pw.group_digests().unwrap());

    // In place: pile 0's reach from K, piles 1 and 2 parked, stepped to the joiner's frame.
    pw.restore_image(&live).unwrap();
    let seeds = one_per_group(&grouped, 0);
    let InPlace::Restored { reach, parked, .. } = pw.restore_in_place(&grouped, &seeds, 1.0).unwrap() else {
        panic!("a grouped keyframe under a share of 1 restores");
    };
    assert!(reach.iter().all(|&id| pile_of(id) == 0) && parked == 2 * PER_PILE, "piles 1 and 2 parked");
    for f in 200..230 {
        late(&mut pw, f);
        step(&mut pw, f, &[0]);
    }
    // The joiner: its group can't be restored while parked, and half of a parked island can't be put back.
    let grown = [&reach[..], &one_per_group(&grouped, 1)[..]].concat();
    assert!(pw.restore_reach(&grouped, &grown, 1.0).is_err(), "a parked joiner isn't replaced");
    assert_eq!(pw.parked(), Some(2 * PER_PILE), "nothing parked or unparked");
    assert!(reach.iter().all(|&id| pw.has_body(id)), "and no reached body removed");
    assert!(pw.unpark_bodies(&[oid(1, 7)]).is_err(), "half an island is refused");
    assert_eq!(pw.unpark_bodies(&pile(1)).unwrap(), PER_PILE, "pile 1 put back alone");
    assert_eq!(pw.parked(), Some(PER_PILE), "pile 2 still parked");
    assert!(pw.is_parked(oid(2, 0)) && !pw.is_parked(oid(1, 7)));
    // Rewind the grown reach to a common step (K always qualifies) and re-step it, with the joiner's kick.
    let restored = pw.restore_reach(&grouped, &grown, 1.0).unwrap();
    assert!(matches!(restored, ReachRestore::Restored { .. }), "{restored:?}");
    for f in 200..260 {
        late(&mut pw, f);
        step(&mut pw, f, &[0, 1]);
    }
    pw.unpark().unwrap();
    assert_eq!(pw.group_digests().unwrap(), full.1, "the groups");
    assert_eq!(pw.physics_hash().unwrap(), full.0, "the hash");
}

/// A keep set that splits an awake island is refused (in release too), and nothing moves.
#[test]
fn a_keep_set_splitting_an_island_is_refused() {
    let config = PhysicsConfig::engine();
    let mut pw = world(config, Order::PileByPile, &[0, 1]);
    for f in 0..60 {
        step(&mut pw, f, &[0, 1]);
    }
    let group = pw.group_of(&[oid(0, 7)], false).unwrap().0;
    assert!(group.len() > 1, "oid(0, 7) shares a group");
    let before = pw.physics_hash().unwrap();
    assert!(pw.park_except(&[oid(0, 7)]).is_err(), "half an island is refused");
    assert_eq!(pw.parked(), None, "nothing parked");
    assert_eq!(pw.physics_hash().unwrap(), before, "nothing moved");
}

/// Parking needs the canonical rules (unpark's new slots and colours must not steer the steps after it): refused
/// without them, in release too, and nothing moves.
#[test]
fn parking_without_the_canonical_rules_is_refused() {
    let config = PhysicsConfig::engine();
    let mut pw = world(config, Order::PileByPile, &[0, 1]);
    for f in 0..60 {
        step(&mut pw, f, &[0, 1]);
    }
    pw.set_canonical_rules(false);
    let before = pw.check_hash().unwrap();
    assert!(pw.park_except(&pile(0)).is_err(), "refused without the rules");
    assert_eq!(pw.parked(), None, "nothing parked");
    assert_eq!(pw.check_hash().unwrap(), before, "nothing moved");
    pw.set_canonical_rules(true);
    assert_eq!(pw.park_except(&pile(0)).unwrap(), PER_PILE, "with the rules, pile 1 parks");
    pw.unpark().unwrap();
}

/// Diagnostic: which id-free records a park and unpark changes.
#[test]
#[ignore = "diagnostic"]
fn diag_park_unpark_differences() {
    let config = PhysicsConfig::engine();
    let (mut kept, mut parked) = (world(config, Order::PileByPile, &[0, 1]), world(config, Order::PileByPile, &[0, 1]));
    for f in 0..100 {
        step(&mut kept, f, &[0, 1]);
        step(&mut parked, f, &[0, 1]);
    }
    parked.park_except(&[]).unwrap();
    parked.unpark().unwrap();
    let (a, b) = (kept.id_free_parts(), parked.id_free_parts());
    let am: std::collections::BTreeMap<_, _> = a.iter().cloned().collect();
    let bm: std::collections::BTreeMap<_, _> = b.iter().cloned().collect();
    for k in pe_physics::id_free_differences(&a, &b, 8) {
        let key = k.as_bytes().to_vec();
        let (x, y) = (am.get(&key), bm.get(&key));
        let (x, y) = (x.map_or("", |s| s.as_str()), y.map_or("", |s| s.as_str()));
        let at = x.bytes().zip(y.bytes()).position(|(p, q)| p != q).unwrap_or(x.len().min(y.len()));
        let from = at.saturating_sub(40);
        println!("DIFF {k} (lens {} {}, first hex diff at {at})", x.len(), y.len());
        println!("  kept:   ..{}", &x[from.min(x.len())..x.len().min(at + 120)]);
        println!("  parked: ..{}", &y[from.min(y.len())..y.len().min(at + 120)]);
    }
}

/// L4 piece 5's F1 (@engine-architect): a parked world saves its reach's groups (`save_grouped_of`, the masked copy's
/// own state at a ring-key frame g), and a restore of them there, still parked, re-steps to the same digests: a
/// joiner's rewind starts from that state.
#[test]
fn a_parked_world_saves_its_reach_and_re_steps_from_it_alike() {
    let config = PhysicsConfig::engine();
    let mut pw = world(config, Order::PileByPile, &[0, 1]);
    for f in 0..200 {
        step(&mut pw, f, &[0, 1]);
    }
    let grouped = Keyframe::Grouped(pw.save_grouped(None).unwrap().0);
    for f in 200..260 {
        step(&mut pw, f, &[0, 1]);
    }
    let late = |pw: &mut PhysicsWorld, f: u64| {
        if f == 210 {
            pw.push(oid(0, 7), Push::Impulse([2.0, 5.0, 0.0])).unwrap();
        }
    };
    let seeds = one_per_group(&grouped, 0);
    let InPlace::Restored { reach, .. } = pw.restore_in_place(&grouped, &seeds, 1.0).unwrap() else {
        panic!("a grouped keyframe under a share of 1 restores");
    };
    let reach: Vec<ObjectId> = reach.into_iter().collect();
    for f in 200..215 {
        late(&mut pw, f);
        step(&mut pw, f, &[0]);
    }
    let (at_g, _) = pw.save_grouped_of(&reach, None).expect("a parked world saves its reach");
    assert!(pw.parked().is_some_and(|n| n > 0), "still parked after the save");
    let run = |pw: &mut PhysicsWorld| {
        (215..240)
            .map(|f| {
                late(pw, f);
                step(pw, f, &[0]);
                pw.unparked_digests().unwrap()
            })
            .collect::<Vec<_>>()
    };
    let first = run(&mut pw);
    let leasts: Vec<ObjectId> = at_g.groups.keys().copied().collect();
    pw.restore_groups(&at_g, &leasts).expect("the reach's groups back at g, the rest parked");
    let again = run(&mut pw);
    assert_eq!(first.len(), again.len());
    for (i, (a, b)) in first.iter().zip(&again).enumerate() {
        assert_eq!(a, b, "frame {}: the re-step from the saved reach is the first one", 215 + i);
    }
}

/// A keyframe asked of a parked world is refused with nothing changed (@neon-reviewer's first Low on ring-marks): the
/// write marks stay, so the next save still knows what was written. Red (the check for parked bodies after the marks
/// are taken): the push's mark is gone.
#[test]
fn a_keyframe_refused_while_parked_keeps_the_write_marks() {
    let mut pw = world(PhysicsConfig::engine(), Order::PileByPile, &[0, 1]);
    for f in 0..200 {
        step(&mut pw, f, &[0, 1]);
    }
    let (base, _) = pw.save_keyframe(None, 0.0).unwrap();
    let grouped = Keyframe::Grouped(pw.save_grouped(None).unwrap().0);
    let seeds = one_per_group(&grouped, 0);
    assert!(matches!(pw.restore_in_place(&grouped, &seeds, 1.0).unwrap(), InPlace::Restored { .. }));
    pw.push(oid(0, 7), Push::Impulse([0.0, 1.0, 0.0])).unwrap();
    assert!(pw.save_keyframe(None, 0.0).is_err(), "parked: no whole keyframe");
    assert!(pw.save_keyframe(Some(&base), 0.0).is_err(), "parked: none on a base either");
    assert!(pw.take_written().has(oid(0, 7)), "the push's mark stands after both refusals");
}
