//! Regions, step 4: the lists of whom a thing still waits for ([`pe_physics::Wait`]). Whatever a late action changes has it in
//! its list, the lists go wherever their things go, and nothing else notices them.

use std::collections::BTreeMap;

#[path = "common/field.rs"]
mod field;

use field::{DT, Random, build, drive, field, id, moves};
use pe_physics::{
    BodyDesc, BodyKind, GROUPED_MIN_RESTING, Geometry, GroupedImage, Keyframe, ObjectId, PhysicsConfig, PhysicsWorld,
    Push, Rider, ShapeDesc, Wait,
};

/// The one whose action comes late, and somebody else.
const LATE: u32 = 7;
const OTHER: u32 = 3;

fn world(seed: u64) -> (PhysicsWorld, Vec<ObjectId>, Random) {
    let mut r = Random(seed);
    let (made_of, joints) = field(&mut r, seed % 2 == 1);
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    build(&mut pw, &made_of, &joints);
    let ids = made_of.iter().filter(|(_, d)| d.kind == BodyKind::Dynamic).map(|(&m, _)| m).collect();
    (pw, ids, r)
}

/// Up to two pushes for this frame.
fn pushes(r: &mut Random, pw: &PhysicsWorld, ids: &[ObjectId], speed: f32) -> Vec<(ObjectId, Push)> {
    let one = |r: &mut Random| {
        let on = ids[r.below(ids.len() as u32) as usize];
        let by = pw.mass(on).unwrap() * speed;
        (on, Push::Impulse([r.signed() * by, r.signed().max(0.0) * by * 0.3, r.signed() * by]))
    };
    (0..r.below(3)).map(|_| one(r)).collect()
}

/// A body's state, bit for bit, whether it is awake, and how long it has rested.
fn bits(pw: &PhysicsWorld, m: ObjectId) -> Vec<u64> {
    let (p, (v, w)) = (pw.pose(m).unwrap(), pw.velocity(m).unwrap());
    let rested = pw.raw().bodies[(pw.body_id(m).unwrap().index1 - 1) as usize].sleep_time;
    let small = p.rotation.into_iter().chain(v).chain(w).chain([rested]).map(|x| u64::from(x.to_bits()));
    p.position.into_iter().map(f64::to_bits).chain(small).chain([u64::from(pw.is_awake(m).unwrap())]).collect()
}

fn lists(pw: &PhysicsWorld) -> BTreeMap<ObjectId, Vec<Wait>> {
    pw.waiting().map(|(m, l)| (m, l.to_vec())).collect()
}

/// Each has what either of them has: whoever computed a thing tells it with its list. To the end, also what that joins.
fn tell_each_other(worlds: &mut [PhysicsWorld; 2]) {
    loop {
        let has = [lists(&worlds[0]), lists(&worlds[1])];
        if has[0] == has[1] {
            return;
        }
        for (pw, theirs) in worlds.iter_mut().zip(has.iter().rev()) {
            theirs.iter().for_each(|(&m, l)| pw.add_waits(m, l).unwrap());
            pw.spread_waits();
        }
    }
}

#[derive(Debug, Default)]
struct Found {
    /// Body-frames that came out differently, those of them without the late action in their list, and those with it.
    differ: usize,
    missed: usize,
    named: usize,
    bodies: usize,
}

/// Two worlds that differ in one push at frame 40. It is in the list of what it hits from then on.
fn late_push(seed: u64, frames: usize) -> Found {
    let (one, ids, mut r) = world(seed);
    let mut worlds = [one, world(seed).0];
    worlds.iter_mut().for_each(|w| w.set_waits(true));
    let mut out = Found::default();
    let speed = if seed % 2 == 1 { 40.0 } else { 8.0 };
    for f in 0..40 + frames {
        let pushed = pushes(&mut r, &worlds[0], &ids, speed);
        for w in &mut worlds {
            drive(w, f);
            pushed.iter().for_each(|&(on, p)| w.push(on, p).unwrap());
        }
        if f == 40 {
            let on = ids[r.below(ids.len() as u32) as usize];
            let by = worlds[0].mass(on).unwrap();
            worlds[0].push(on, Push::Impulse([9.0 * by, 3.0 * by, 7.0 * by])).unwrap();
            worlds.iter_mut().for_each(|w| w.add_waits(on, &[Wait { who: LATE, until: 40 }]).unwrap());
        }
        worlds.iter_mut().for_each(|w| w.step(DT).unwrap());
        tell_each_other(&mut worlds);
        for m in worlds[0].objects().filter(|&m| moves(m)).collect::<Vec<_>>() {
            let named = worlds[0].waits_of(m).iter().any(|w| w.who == LATE);
            let differs = bits(&worlds[0], m) != bits(&worlds[1], m);
            out.differ += usize::from(differs);
            out.named += usize::from(named);
            out.missed += usize::from(differs && !named);
            out.bodies += usize::from(f >= 40);
        }
    }
    out
}

#[test]
fn what_a_late_push_changes_has_it_in_its_list() {
    let mut all = Found::default();
    for seed in 0..10 {
        let one = late_push(seed, 120);
        println!("seed {seed}: {one:?}");
        all.differ += one.differ;
        all.missed += one.missed;
        all.named += one.named;
        all.bodies += one.bodies;
    }
    println!("{all:?}");
    assert_eq!(all.missed, 0, "changed without having it in its list");
    assert!(all.differ > 1_000, "the push changed something");
    assert!(all.named * 2 < all.bodies, "not everything waits");
}

#[test]
#[ignore = "a longer search, release only"]
fn a_long_search_for_what_no_list_names() {
    let bad: Vec<u64> = (100..180).filter(|&seed| late_push(seed, 300).missed > 0).collect();
    assert!(bad.is_empty(), "{bad:?}");
}

/// With the lists on, the world is the same, and a rollback brings back the lists of its frame, from a state by group and from a
/// whole one: stepped again, they come out as they did.
#[test]
fn a_rollback_brings_the_lists_back() {
    let mut together = 0;
    for seed in 0..4 {
        let (mut plain, ids, mut r) = world(seed);
        let mut pw = world(seed).0;
        pw.set_waits(true);
        let given: Vec<Vec<(ObjectId, Push)>> = (0..150).map(|_| pushes(&mut r, &pw, &ids, 10.0)).collect();
        let step = |w: &mut PhysicsWorld, f: usize| {
            drive(w, f);
            given[f].iter().for_each(|&(on, p)| w.push(on, p).unwrap());
            if f % 40 == 20 {
                for (k, who) in [LATE, OTHER].into_iter().enumerate() {
                    w.add_waits(ids[(f * 7 + k * 31) % ids.len()], &[Wait { who, until: f as u64 }]).unwrap();
                }
            }
            w.step(DT).unwrap();
        };
        let (mut states, mut was): (Vec<Keyframe>, Vec<_>) = (Vec::new(), Vec::new());
        for f in 0..150usize {
            let state = if f.is_multiple_of(2) {
                pw.save_by_group(states.last()).unwrap().0
            } else {
                pw.save_keyframe(None, GROUPED_MIN_RESTING).unwrap().0
            };
            states.push(state);
            was.push(lists(&pw));
            step(&mut pw, f);
            step(&mut plain, f);
            assert_eq!(pw.physics_hash(), plain.physics_hash(), "seed {seed}, frame {f}: no step reads them");
        }
        assert!(plain.waiting().next().is_none());
        together += was.iter().filter(|l| l.values().any(|w| w.len() == 2)).count();
        for (g, t) in [(130, 150), (77, 100), (20, 45), (0, 30)] {
            pw.restore_keyframe(&states[g]).unwrap();
            assert_eq!(lists(&pw), was[g], "seed {seed}, back at {g}");
            for f in g..t {
                step(&mut pw, f);
                if f + 1 < 150 {
                    assert_eq!(lists(&pw), was[f + 1], "seed {seed}, from {g}, seen at {}", f + 1);
                }
            }
        }
        // What is here by now stays out, also of an older state.
        pw.fulfilled(LATE, 60);
        pw.restore_keyframe(&states[70]).unwrap();
        let left: BTreeMap<_, _> = (was[70].iter())
            .map(|(&m, l)| (m, l.iter().copied().filter(|w| w.who != LATE).collect::<Vec<_>>()))
            .filter(|(_, l)| !l.is_empty())
            .collect();
        assert_eq!(lists(&pw), left);
    }
    assert!(together > 20, "both came together in {together} states");
}

fn boxed(kind: BodyKind, at: [f64; 3], half: [f32; 3]) -> BodyDesc {
    BodyDesc::new(kind, at).with_shape(ShapeDesc::new(Geometry::Box { half_extents: half }).with_density(200.0))
}

const FLOOR: ObjectId = ObjectId::from_u128(1);

fn floor() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    pw.add_body(FLOOR, &boxed(BodyKind::Static, [0.0, -1.0, 0.0], [40.0, 1.0, 40.0])).unwrap();
    pw.set_waits(true);
    pw
}

fn cube(at: [f64; 3]) -> BodyDesc {
    boxed(BodyKind::Dynamic, at, [0.4; 3])
}

fn grouped(k: &Keyframe) -> &GroupedImage {
    let Keyframe::Grouped(g) = k else { panic!("by group") };
    g
}

const A: Wait = Wait { who: LATE, until: 10 };
const B: Wait = Wait { who: OTHER, until: 12 };

/// A part of a state, and of a running world, has the lists of its things and no others.
#[test]
fn a_part_takes_its_lists_along() {
    let mut pw = floor();
    let (tower, alone): (Vec<ObjectId>, _) = ((10..13).map(id).collect(), id(20));
    for (n, &m) in tower.iter().enumerate() {
        pw.add_body(m, &cube([0.0, 0.405 + 0.805 * n as f64, 0.0])).unwrap();
    }
    pw.add_body(alone, &cube([9.0, 0.405, 0.0])).unwrap();
    pw.add_waits(tower[2], &[A]).unwrap();
    pw.add_waits(alone, &[B]).unwrap();
    (0..5).for_each(|_| pw.step(DT).unwrap());
    let all = lists(&pw);
    assert_eq!(all.len(), 4, "the tower and the one alone, not the floor: {all:?}");
    assert!(tower.iter().all(|m| all[m] == [A]) && all[&alone] == [B]);

    let state = pw.save_by_group(None).unwrap().0;
    let (part, _) = grouped(&state).only(&tower).unwrap();
    assert_eq!(part.waiting().map(|(m, _)| m).collect::<Vec<_>>(), tower);
    let (rest, _) = grouped(&state).only(&[alone]).unwrap();
    assert_eq!(rest.with(&part).unwrap().waiting().count(), 4);
    pw.take_out(&tower).unwrap();
    assert_eq!(lists(&pw).keys().copied().collect::<Vec<_>>(), [alone]);
    pw.put_in(&part).unwrap();
    assert_eq!(lists(&pw), all);
    // Without lists, as from bytes: they come beside it.
    let bare = grouped(&state).with_waits(&[(alone, vec![A]), (id(99), vec![A])]);
    assert_eq!(bare.waits_of(alone), [B, A]);
    assert_eq!(bare.waiting().count(), 4);
}

/// A wall or a floor with a list gives it to all that touch it, resting or not, and gets none back. Whoever goes hands
/// theirs on. A script takes over the list of what it read.
#[test]
fn lists_are_handed_on() {
    let mut pw = floor();
    let (one, two, far) = (id(10), id(11), id(12));
    pw.add_body(one, &cube([0.0, 0.405, 0.0])).unwrap();
    pw.add_body(two, &cube([0.0, 1.21, 0.0])).unwrap();
    pw.add_body(far, &cube([9.0, 0.405, 0.0])).unwrap();
    (0..200).for_each(|_| pw.step(DT).unwrap());
    assert!(!pw.is_awake(one).unwrap() && !pw.is_awake(far).unwrap());
    pw.add_waits(one, &[A]).unwrap();
    pw.step(DT).unwrap();
    assert_eq!((pw.waits_of(two), pw.waits_of(FLOOR), pw.waits_of(far)), (&[A][..], &[][..], &[][..]));
    pw.take_over_waits(far, two).unwrap();
    assert_eq!(pw.waits_of(far), [A]);
    pw.add_waits(FLOOR, &[B]).unwrap();
    pw.spread_waits();
    assert!([one, two, far].iter().all(|&m| pw.waits_of(m) == [B, A]), "{:?}", lists(&pw));
    pw.fulfilled(OTHER, 11);
    assert_eq!(pw.waits_of(one), [B, A], "up to 12 it is");
    pw.fulfilled(OTHER, 12);
    pw.fulfilled(LATE, 12);
    assert_eq!(pw.waiting().count(), 0);
    let late = Wait { who: LATE, until: 13 };
    pw.add_waits(two, &[A, late]).unwrap();
    assert_eq!(pw.waits_of(two), [late]);
    pw.remove_body(two).unwrap();
    assert_eq!(lists(&pw), BTreeMap::from([(one, vec![late])]), "handed on, and gone with it");
}

/// What lay between two goes before the step that would have passed on the one's list: the other has it all the same.
#[test]
fn whoever_goes_hands_on_what_was_given_just_now() {
    let mut pw = floor();
    let stack = [(id(10), 0.405), (id(11), 1.21), (id(12), 2.015)];
    stack.iter().for_each(|&(m, y)| pw.add_body(m, &cube([0.0, y, 0.0])).unwrap());
    (0..10).for_each(|_| pw.step(DT).unwrap());
    pw.add_waits(stack[0].0, &[A]).unwrap();
    pw.remove_body(stack[1].0).unwrap();
    assert_eq!(pw.waits_of(stack[2].0), [A]);
}

/// Two that parted stay one island until one of them has rested for a while. What the one is given goes to the other until
/// then, also in the very step that splits them, and no longer.
#[test]
fn what_parted_is_one_until_its_island_is_split() {
    let (low, high) = (id(10), id(11));
    let after = |steps: usize| {
        let mut pw = floor();
        pw.add_body(low, &cube([0.0, 0.405, 0.0])).unwrap();
        pw.add_body(high, &cube([0.0, 1.21, 0.0])).unwrap();
        (0..10).for_each(|_| pw.step(DT).unwrap());
        let by = pw.mass(high).unwrap();
        pw.push(high, Push::Impulse([3.0 * by, 4.0 * by, 0.0])).unwrap();
        (0..steps).for_each(|_| pw.step(DT).unwrap());
        pw
    };
    let one = |pw: &PhysicsWorld| {
        let island = |m| pw.raw().bodies[(pw.body_id(m).unwrap().index1 - 1) as usize].island_id;
        island(low) == island(high)
    };
    let given = |steps: usize| {
        let mut pw = after(steps);
        assert!(pw.pose(high).unwrap().position[1] > 1.5, "well above the other after {steps}");
        pw.add_waits(high, &[A]).unwrap();
        pw.step(DT).unwrap();
        (one(&pw), pw.waits_of(low).to_vec())
    };
    let split = (1..60).find(|&n| !one(&after(n))).expect("they are split in the end");
    assert_eq!(given(split - 5), (true, vec![A]), "they only share an island");
    assert_eq!(given(split - 1), (false, vec![A]), "the step that splits them");
    assert_eq!(given(split), (false, vec![]), "after it");
}

/// What a player gets only in this step, from what they touch, goes on to what their hand pushes, though that was looked at
/// before.
#[test]
fn what_a_player_gets_goes_on_to_what_their_hand_pushes() {
    let mut pw = floor();
    let (me, hand, pushed, near) = (id(30), id(31), id(32), id(33));
    pw.add_legged_player(me, [0.0; 3], &pe_physics::PLAYER).unwrap();
    pw.add_body(hand, &boxed(BodyKind::Kinematic, [2.0, 0.5, 0.0], [0.1; 3])).unwrap();
    pw.add_body(pushed, &cube([2.505, 0.405, 0.0])).unwrap();
    pw.add_body(near, &cube([-0.63, 0.405, 0.0])).unwrap();
    let step = |pw: &mut PhysicsWorld| pw.step_carrying(DT, &[], &[], &[Rider { hand, player: me }]).unwrap();
    (0..5).for_each(|_| step(&mut pw));
    pw.add_waits(pushed, &[B]).unwrap();
    pw.add_waits(near, &[A]).unwrap();
    step(&mut pw);
    let of = |m| pw.waits_of(m).to_vec();
    assert_eq!((of(near), of(me)), (vec![A], vec![A]), "the player touches it, and gets nothing from their hand");
    assert_eq!((of(hand), of(pushed)), (vec![B, A], vec![B, A]));
}

/// The hand of a player with legs goes where the player goes, and what it pushes with them.
#[test]
fn a_carried_hand_waits_with_its_player() {
    let mut pw = floor();
    let (me, hand, pushed, params) = (id(30), id(31), id(32), pe_physics::PLAYER);
    pw.add_legged_player(me, [0.0; 3], &params).unwrap();
    pw.add_body(hand, &boxed(BodyKind::Kinematic, [2.0, 0.5, 0.0], [0.1; 3])).unwrap();
    pw.add_body(pushed, &cube([2.505, 0.405, 0.0])).unwrap();
    pw.set_looking(true);
    let step = |pw: &mut PhysicsWorld| pw.step_carrying(DT, &[], &[], &[Rider { hand, player: me }]).unwrap();
    (0..5).for_each(|_| step(&mut pw));
    pw.take_looked();
    pw.add_waits(pushed, &[B]).unwrap();
    step(&mut pw);
    assert_eq!((pw.waits_of(hand), pw.waits_of(me)), (&[B][..], &[][..]), "in one island, but the player isn't");
    let looked = pw.take_looked();
    assert_eq!(pw.joined_to(&[pushed], &looked).into_iter().collect::<Vec<_>>(), [hand, pushed]);
    pw.add_waits(me, &[A]).unwrap();
    step(&mut pw);
    assert_eq!((pw.waits_of(hand), pw.waits_of(pushed)), (&[B, A][..], &[B, A][..]));
    let looked = pw.take_looked();
    assert_eq!(pw.joined_to(&[me], &looked).into_iter().collect::<Vec<_>>(), [me, hand, pushed]);
}

/// A player who stands beside a cube at rest reads it without waking it: it is named, and its list then goes to them.
#[test]
fn what_a_player_reads_at_rest_is_named() {
    let mut pw = floor();
    let (me, cube_id, params) = (id(30), id(31), pe_physics::PLAYER);
    pw.add_body(cube_id, &cube([0.9, 0.405, 0.0])).unwrap();
    (0..90).for_each(|_| pw.step(DT).unwrap());
    pw.add_player(me, [0.0; 3], &params).unwrap();
    pw.move_player(me, &Default::default(), &[], &params, DT).unwrap();
    pw.step(DT).unwrap();
    assert!(!pw.is_awake(cube_id).unwrap());
    assert_eq!(pw.read_at_rest(), [cube_id]);
    assert_eq!(pw.waits_of(me), []);
    pw.add_waits(cube_id, &[A]).unwrap();
    pw.spread_waits();
    assert_eq!(pw.waits_of(me), [A]);
}

/// What the lists cost a step, in a heap that is stirred and beside things at rest.
#[test]
#[ignore = "a table, release only"]
fn what_the_lists_cost() {
    println!(
        "heap, resting | step without lists, on but none, on the heap, on what rests, looking only: us, medians of 60"
    );
    for (heap, resting) in [(250, 0), (250, 1_000), (250, 4_000), (1_000, 0), (4_000, 0)] {
        let mut row = Vec::new();
        for how in 0..5 {
            let mut pw = floor();
            pw.set_waits((1..4).contains(&how));
            pw.set_looking(how == 4);
            let side = 10;
            for n in 0..heap {
                let at = [f64::from(n % side), f64::from(n / side % side), f64::from(n / side / side)];
                pw.add_body(id(1_000 + n as u128), &cube([at[0] * 0.85, 0.42 + at[2] * 0.82, at[1] * 0.85])).unwrap();
            }
            for n in 0..resting {
                let at = [f64::from(n % 64) - 32.0, f64::from(n / 64) - 38.0];
                pw.add_body(id(100_000 + n as u128), &boxed(BodyKind::Dynamic, [at[0], 0.21, at[1]], [0.2; 3]))
                    .unwrap();
            }
            (0..120).for_each(|_| pw.step(DT).unwrap());
            match how {
                2 => pw.add_waits(id(1_000), &[A]).unwrap(),
                3 => (0..resting).for_each(|n| pw.add_waits(id(100_000 + n as u128), &[A]).unwrap()),
                _ => {}
            }
            let mut took = Vec::new();
            for f in 0..60 {
                for k in 0..heap / 50 {
                    let m = id(1_000 + ((f * 37 + k * 53) % heap) as u128);
                    pw.push(m, Push::Impulse([60.0, 90.0, 30.0])).unwrap();
                }
                let t = std::time::Instant::now();
                pw.step(DT).unwrap();
                pw.take_looked();
                took.push(t.elapsed().as_secs_f64() * 1e6);
            }
            took.sort_by(f64::total_cmp);
            row.push(format!("{:.0} ({} with a list)", took[30], pw.waiting().count()));
        }
        println!("{heap}, {resting} | {}", row.join(", "));
    }
}
