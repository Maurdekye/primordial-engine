//! Regions, step 4: time stands still where nobody is. What moved stops as it is, in mid-air too, costs nothing, can be touched,
//! and goes on as if nothing had been in between (`pe-physics/src/still.rs`).

use std::collections::BTreeSet;

#[path = "common/field.rs"]
mod field;

use field::{DT, Random, build, drive, field, id, moves};
use pe_physics::{
    BodyDesc, BodyKind, Geometry, GroupedImage, JointDesc, JointKey, Keyframe, ObjectId, PhysicsConfig, PhysicsWorld,
    Push, ShapeDesc,
};

fn grouped(k: &Keyframe) -> &GroupedImage {
    let Keyframe::Grouped(g) = k else { panic!("by group") };
    g
}

fn save(pw: &mut PhysicsWorld, prev: Option<&Keyframe>) -> Keyframe {
    pw.save_by_group(prev).unwrap().0
}

/// A world of its own with `state` in it.
fn world_of(state: &GroupedImage, like: &PhysicsWorld) -> PhysicsWorld {
    let key = Keyframe::Grouped(state.clone());
    PhysicsWorld::from_keyframe_with(*like.config(), &key, &like.registry_snapshot()).unwrap()
}

/// A body's state, bit for bit, and how long it has rested.
fn bits(pw: &PhysicsWorld, m: ObjectId) -> Vec<u64> {
    let (p, (v, w)) = (pw.pose(m).unwrap(), pw.velocity(m).unwrap());
    let rested = pw.raw().bodies[(pw.body_id(m).unwrap().index1 - 1) as usize].sleep_time;
    let small = p.rotation.into_iter().chain(v).chain(w).chain([rested]).map(|x| u64::from(x.to_bits()));
    p.position.into_iter().map(f64::to_bits).chain(small).collect()
}

fn all_bits(pw: &PhysicsWorld) -> Vec<(ObjectId, Vec<u64>)> {
    pw.objects().filter(|&m| moves(m)).map(|m| (m, bits(pw, m))).collect()
}

fn boxed(kind: BodyKind, at: [f64; 3], half: [f32; 3]) -> BodyDesc {
    BodyDesc::new(kind, at).with_shape(ShapeDesc::new(Geometry::Box { half_extents: half }).with_density(200.0))
}

fn floor() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    pw.add_body(id(1), &boxed(BodyKind::Static, [0.0, -1.0, 0.0], [40.0, 1.0, 40.0])).unwrap();
    pw
}

/// What makes `m` faster by `by`, m/s.
fn faster(pw: &PhysicsWorld, m: ObjectId, by: [f32; 3]) -> Push {
    let mass = pw.mass(m).unwrap();
    Push::Impulse(by.map(|x| x * mass))
}

fn thing(n: u128) -> ObjectId {
    id(3_000 + n)
}

/// A state from before something stood still is put in for a moment and stepped, and the present comes back with all that stood in
/// it: from then on it is as in a world that never looked. Red with a whole image set aside, which can't hold it.
#[test]
fn a_look_at_an_older_state_leaves_what_stands() {
    let (mut looks, mut never) = (heap(5), heap(5));
    for pw in [&mut looks, &mut never] {
        pw.add_body(thing(100), &boxed(BodyKind::Dynamic, [20.0, 30.0, 0.0], [0.2; 3])).unwrap();
    }
    let old = looks.save_keyframe(None, 1.0).unwrap().0;
    assert!(matches!(old, Keyframe::Whole { .. }));
    for pw in [&mut looks, &mut never] {
        (0..5).for_each(|_| pw.step(DT).unwrap());
        pw.stand_where(|m| m == thing(100)).unwrap();
        (0..3).for_each(|_| pw.step(DT).unwrap());
    }
    assert!(!looks.standing().is_empty() && looks.save_image().is_err());

    let aside = looks.set_aside().unwrap();
    looks.restore_keyframe(&old).unwrap();
    looks.step(DT).unwrap();
    assert!(looks.standing().is_empty());
    looks.put_back(&aside).unwrap();
    let same = |a: &PhysicsWorld, b: &PhysicsWorld, when: &str| {
        assert_eq!(a.standing(), b.standing(), "{when}");
        assert_eq!(all_bits(a), all_bits(b), "{when}");
        assert_eq!(a.physics_hash().unwrap(), b.physics_hash().unwrap(), "{when}");
    };
    same(&looks, &never, "back");
    for pw in [&mut looks, &mut never] {
        (0..10).for_each(|_| pw.step(DT).unwrap());
        let all = pw.standing().concat();
        pw.go_on(&all).unwrap();
        (0..60).for_each(|_| pw.step(DT).unwrap());
    }
    same(&looks, &never, "gone on");
}

/// Cubes that fall on one another and slide off, some joined, and a lift that pushes through them. Nothing in it is swept: the
/// swept pass goes by the frame's number, so one that stopped may not end like one that didn't.
fn heap(seed: u64) -> PhysicsWorld {
    let (mut pw, mut r) = (floor(), Random(seed));
    for n in 0..24 {
        let at = [f64::from(r.signed()), 0.6 + 0.9 * n as f64 / 3.0, f64::from(r.signed())];
        let (v, w) =
            ([r.signed() * 3.0, r.signed() * 3.0, r.signed() * 3.0], [r.signed() * 4.0, r.signed() * 4.0, 0.0]);
        pw.add_body(thing(n), &boxed(BodyKind::Dynamic, at, [0.25, 0.2, 0.3]).with_velocity(v, w)).unwrap();
    }
    for n in 0..4 {
        let (a, b) = (thing(n * 5), Some(thing(n * 5 + 1)));
        let desc = JointDesc::Spherical { a, b, anchor_a: [0.0, 0.5, 0.0], anchor_b: [0.0, -0.5, 0.0] };
        pw.add_joint(JointKey(n as u64 + 1), &desc).unwrap();
    }
    let lift = boxed(BodyKind::Kinematic, [-4.0, 0.3, 0.0], [0.3, 0.2, 2.0]).with_velocity([2.0, 0.0, 0.0], [0.0; 3]);
    pw.add_body(thing(90), &lift).unwrap();
    pw
}

/// Stopped at any frame of a fall, for a while, everything ends where it does without a stop, to the bit: with its speeds, the
/// forces in its contacts and their solving order, how long it has rested, and what was just about to meet.
#[test]
fn what_stood_still_goes_on_as_if_nothing_had_been() {
    let mut stopped_in_the_air = 0;
    for (seed, stop) in (0..if cfg!(debug_assertions) { 24 } else { 120 }).map(|n| (n % 8, 3 + n as usize)) {
        let mut plain = heap(seed);
        (0..stop).for_each(|_| plain.step(DT).unwrap());
        let mut pw = heap(seed);
        (0..stop).for_each(|_| pw.step(DT).unwrap());
        // Of the groups: the world's own part has the step.
        let (was, hash) = (all_bits(&pw), pw.physics_hash().unwrap());
        let groups = pw.group_digests().unwrap();

        let islands = pw.stand_where(|_| false).unwrap();
        let stands = islands.concat();
        stopped_in_the_air += stands.iter().filter(|&&m| pw.pose(m).unwrap().position[1] > 1.0).count();
        assert!(stop > 60 || stands.len() > 20, "{} stand", stands.len());
        assert!(stands.iter().all(|&m| pw.stands(m) && !pw.is_awake(m).unwrap()));
        let state = save(&mut pw, None);
        assert!(islands.iter().all(|g| grouped(&state).islands().contains(g)));
        assert_eq!(pw.physics_hash().unwrap(), hash, "the hash is that of when it stopped");
        assert_eq!(grouped(&state).physics_hash(), Some(hash), "and a saved state's");
        for _ in 0..51 {
            pw.step(DT).unwrap();
        }
        assert_eq!(all_bits(&pw), was, "seed {seed}, stopped at {stop}: nothing moves");
        assert_eq!(pw.group_digests().unwrap(), groups, "nor their hashes");
        assert_eq!(pw.went_on(), Vec::<Vec<ObjectId>>::new());
        assert_eq!(pw.standing(), islands);

        assert_eq!(pw.go_on(&stands).unwrap(), islands);
        assert_eq!(pw.group_digests().unwrap(), groups);
        for f in 0..90 {
            pw.step(DT).unwrap();
            plain.step(DT).unwrap();
            assert_eq!(all_bits(&pw), all_bits(&plain), "seed {seed}, stopped at {stop}, {f} frames on");
        }
    }
    assert!(stopped_in_the_air > 100, "{stopped_in_the_air}");
}

/// Whoever had the place loaded all the while and whoever fetches it as it was when it stopped go on alike, swept things,
/// players, lifts and all.
#[test]
fn loaded_and_fetched_go_on_alike() {
    for seed in 0..if cfg!(debug_assertions) { 2 } else { 8 } {
        let mut r = Random(seed);
        let (made_of, joints) = field(&mut r, seed % 2 == 1);
        let mut loaded = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        build(&mut loaded, &made_of, &joints);
        let ids: Vec<ObjectId> = made_of.iter().filter(|(_, d)| d.kind == BodyKind::Dynamic).map(|(&m, _)| m).collect();
        let mut act = |f: usize, worlds: &mut [&mut PhysicsWorld]| {
            let on = ids[r.below(ids.len() as u32) as usize];
            let push = faster(worlds[0], on, [r.signed() * 9.0, r.signed().abs() * 4.0, r.signed() * 9.0]);
            for w in worlds {
                drive(w, f);
                w.push(on, push).unwrap();
                w.step(DT).unwrap();
            }
        };
        (0..60).for_each(|f| act(f, &mut [&mut loaded]));
        let kept = save(&mut loaded, None);
        let stands = loaded.stand_where(|_| false).unwrap();
        (0..133).for_each(|_| loaded.step(DT).unwrap());
        let now = save(&mut loaded, None);
        let mut fetched = world_of(&grouped(&kept).at_frame_of(grouped(&now)).unwrap(), &loaded);
        assert_eq!(loaded.go_on(&stands.concat()).unwrap(), stands);
        for f in 60..160 {
            act(f, &mut [&mut loaded, &mut fetched]);
            assert_eq!(loaded.physics_hash().unwrap(), fetched.physics_hash().unwrap(), "seed {seed}, frame {f}");
        }
    }
}

/// A box hangs in the air where nobody is. A ball that rolls in hits it: the ball is thrown off course, and the box goes on in
/// that step with the speed it had. Another beside it, untouched, stays.
#[test]
fn what_is_touched_goes_on_with_its_speed() {
    let (ball, hit, beside) = (thing(1), thing(2), thing(3));
    let run = |with_box: bool| {
        let mut pw = floor();
        let shape = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.2 }).with_density(2_000.0);
        let desc = BodyDesc::new(BodyKind::Dynamic, [-3.0, 0.2, 0.0]).with_shape(shape);
        pw.add_body(ball, &desc.with_velocity([6.0, 0.0, 0.0], [0.0; 3])).unwrap();
        for (m, z) in [(hit, 0.0), (beside, 3.0)] {
            if with_box {
                let desc = boxed(BodyKind::Dynamic, [0.0, 0.5, z], [0.2; 3]);
                pw.add_body(m, &desc.with_velocity([0.0, 0.0, 1.5], [0.0, 2.0, 0.0])).unwrap();
            }
        }
        let mut went = None;
        for f in 0..60 {
            let stood = with_box.then(|| [hit, beside].map(|m| bits(&pw, m)));
            pw.stand_where(|m| m == ball).unwrap();
            if f == 0 && with_box {
                assert_eq!(pw.standing(), [[hit], [beside]]);
            }
            pw.step(DT).unwrap();
            let on = pw.went_on();
            if !on.is_empty() {
                assert_eq!((went, &on.concat()[..]), (None, &[hit][..]));
                went = Some(f);
                let (v, _) = pw.velocity(hit).unwrap();
                assert!(v[2] > 1.0 && v[0] > 0.0 && v[1] != 0.0, "its own speed, the push and its weight: {v:?}");
            } else if went.is_none() {
                assert_eq!(stood, with_box.then(|| [hit, beside].map(|m| bits(&pw, m))), "frame {f}");
            }
            if with_box {
                assert_eq!(pw.pose(beside).unwrap().position, [0.0, 0.5, 3.0]);
            }
        }
        assert_eq!(went.is_some(), with_box);
        pw.pose(ball).unwrap().position[0]
    };
    assert!(run(false) > run(true) + 0.3, "the box was in its way");
}

/// Joined to something that moves, or written to, it goes on. One that is taken away leaves the rest of its group going.
#[test]
fn a_joint_or_a_push_makes_it_go_on() {
    let build = || {
        let mut pw = floor();
        for (n, x) in [(1, 0.0), (2, 0.805), (3, 5.0)] {
            pw.add_body(thing(n), &boxed(BodyKind::Dynamic, [x, 0.39, 0.0], [0.4; 3])).unwrap();
        }
        let desc =
            JointDesc::Weld { a: thing(1), b: Some(thing(2)), anchor_a: [0.4, 0.0, 0.0], anchor_b: [-0.4, 0.0, 0.0] };
        pw.add_joint(JointKey(1), &desc).unwrap();
        pw.step(DT).unwrap();
        assert_eq!(pw.stand_where(|m| m == thing(3)).unwrap(), [[thing(1), thing(2)]]);
        assert_eq!(pw.island_of(thing(2)), [thing(1), thing(2)]);
        pw
    };
    let both = [thing(1), thing(2)];
    let mut pw = build();
    pw.push(thing(1), faster(&pw, thing(1), [0.0, 1.0, 0.0])).unwrap();
    assert_eq!(pw.went_on(), [both]);
    let mut pw = build();
    let desc =
        JointDesc::Distance { a: thing(3), b: Some(thing(2)), anchor_a: [0.0; 3], anchor_b: [0.0; 3], length: 4.0 };
    pw.add_joint(JointKey(2), &desc).unwrap();
    assert_eq!(pw.went_on(), [both]);
    pw.step(DT).unwrap();
    let mut pw = build();
    pw.remove_body(thing(1)).unwrap();
    assert_eq!(pw.went_on(), [[thing(2)]]);
    let mut pw = build();
    pw.take_out(&both).unwrap();
    assert_eq!((pw.went_on(), pw.standing()), (vec![], vec![]));
    pw.step(DT).unwrap();
    // What comes to rest and wakes is named where that is asked for.
    pw.set_notes_wakes(true);
    let mut rested = Vec::new();
    for _ in 0..120 {
        pw.step(DT).unwrap();
        rested.extend(pw.came_to_rest());
    }
    assert_eq!(rested, [[thing(3)]]);
    pw.push(thing(3), faster(&pw, thing(3), [0.0, 1.0, 0.0])).unwrap();
    assert_eq!(pw.went_on(), [[thing(3)]]);
}

/// (The count of a script after a return; @chunks-reviewer) What comes in asleep hasn't just come to rest, neither beside something that moves nor in a world with nothing in it. Red in the
/// empty one with the stamp of its sleep left as it was put in: it was noted as stopped in that step, and its minute was cut short.
#[test]
fn what_comes_in_asleep_has_not_just_come_to_rest() {
    let mut pw = floor();
    pw.add_body(thing(0), &boxed(BodyKind::Dynamic, [0.0, 0.25, 0.0], [0.25; 3])).unwrap();
    pw.add_body(thing(1), &boxed(BodyKind::Dynamic, [10.0, 900.0, 0.0], [0.25; 3])).unwrap();
    let mut rested = Vec::new();
    for _ in 0..120 {
        pw.step(DT).unwrap();
        rested.extend(pw.came_to_rest());
    }
    assert_eq!(rested, [[thing(0)]], "it rests by now, and the other one falls");
    let state = save(&mut pw, None);
    let (part, _) = grouped(&state).only(&[thing(0)]).unwrap();
    for beside in [vec![thing(1)], vec![]] {
        let mut other = world_of(&grouped(&state).only(&beside).unwrap().0, &pw);
        other.put_in(&part).unwrap();
        for n in 1..=3 {
            other.step(DT).unwrap();
            assert_eq!(other.came_to_rest(), Vec::<Vec<ObjectId>>::new(), "{n} steps on, beside {beside:?}");
        }
        assert_eq!(other.pose(thing(0)).unwrap(), pw.pose(thing(0)).unwrap(), "it stays asleep");
    }
}

/// For whom time runs at frame `f`: a strip of the field that wanders to and fro.
fn runs(pw: &PhysicsWorld, f: usize) -> BTreeSet<ObjectId> {
    let middle = 14.0 * f64::from(pe_core::dmath::sin_cos(f as f32 * 0.025).0);
    let near = |&m: &ObjectId| (pw.pose(m).unwrap().position[0] - middle).abs() < 5.0;
    pw.objects().filter(|&m| moves(m)).filter(near).collect()
}

/// A field where time runs in a strip only. A rollback stops and goes on at the same frames again and gives the same hashes,
/// and so does a machine that is told nothing of what stands, only for whom time runs.
#[test]
fn a_rollback_stops_and_goes_on_at_the_same_frames() {
    let (mut stopped, mut touched) = (0, 0);
    for seed in 0..if cfg!(debug_assertions) { 2 } else { 6 } {
        let mut r = Random(seed);
        let (made_of, joints) = field(&mut r, seed % 2 == 1);
        let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        build(&mut pw, &made_of, &joints);
        let ids: Vec<ObjectId> = made_of.iter().filter(|(_, d)| d.kind == BodyKind::Dynamic).map(|(&m, _)| m).collect();
        let frames = if cfg!(debug_assertions) { 90 } else { 260 };
        let given: Vec<(ObjectId, [f32; 3])> = (0..frames)
            .map(|_| {
                let on = ids[r.below(ids.len() as u32) as usize];
                (on, [r.signed() * 12.0, r.signed().abs() * 3.0, r.signed() * 12.0])
            })
            .collect();
        // What stands is asked too, as after every change of who is where.
        let frame = |pw: &mut PhysicsWorld, f: usize| {
            let runs = runs(pw, f);
            let again: Vec<ObjectId> =
                pw.standing().into_iter().filter(|g| g.iter().any(|m| runs.contains(m))).flatten().collect();
            pw.go_on(&again).unwrap();
            let stands = pw.stand_where(|m| runs.contains(&m)).unwrap();
            drive(pw, f);
            let (on, by) = given[f];
            if pw.island_of(on).iter().any(|m| runs.contains(m)) {
                pw.push(on, faster(pw, on, by)).unwrap();
            }
            pw.step(DT).unwrap();
            (stands, pw.went_on())
        };
        let (mut states, mut did): (Vec<Keyframe>, Vec<_>) = (Vec::new(), Vec::new());
        for f in 0..frames {
            let state = save(&mut pw, states.last());
            assert_eq!(grouped(&state).physics_hash(), Some(pw.physics_hash().unwrap()), "seed {seed}, frame {f}");
            states.push(state);
            did.push(frame(&mut pw, f));
            stopped += did[f].0.concat().len();
            touched += did[f].1.concat().len();
            if f % 23 == 22 {
                let g = f + 1 - (1 + r.below(22) as usize);
                pw.restore_keyframe(&states[g]).unwrap();
                // Its own bookkeeping of what stands is lost to the other.
                let mut other = world_of(grouped(&states[g]), &pw);
                let all: Vec<ObjectId> = other.standing().into_iter().flatten().collect();
                other.go_on(&all).unwrap();
                for (t, state) in states.iter().enumerate().skip(g) {
                    let hash = grouped(state).physics_hash();
                    assert_eq!(Some(pw.physics_hash().unwrap()), hash, "seed {seed}, back at {g}, frame {t}");
                    assert_eq!(Some(other.physics_hash().unwrap()), hash, "seed {seed}, another from {g}, frame {t}");
                    assert_eq!(frame(&mut pw, t), did[t], "seed {seed}, back at {g}, frame {t}");
                    let (stands, went) = frame(&mut other, t);
                    assert_eq!(went, did[t].1);
                    assert!(t == g || stands == did[t].0);
                }
            }
        }
    }
    println!("{stopped} stopped, {touched} went on by a touch");
    let enough = if cfg!(debug_assertions) { 5 } else { 30 };
    assert!(stopped > 200 && touched > enough, "{stopped} stopped, {touched} went on by a touch");
}

/// What stands still in a saved state is shared by the next ones, and a step costs nothing for it.
#[test]
fn what_stands_is_shared_between_states() {
    let mut pw = heap(3);
    (0..12).for_each(|_| pw.step(DT).unwrap());
    pw.stand_where(|_| false).unwrap();
    // One of the very step at which they stopped may be from before that.
    pw.step(DT).unwrap();
    let first = save(&mut pw, None);
    pw.step(DT).unwrap();
    let (next, counts) = pw.save_by_group(Some(&first)).unwrap();
    assert_eq!((counts.shared, counts.shared_bodies), (counts.groups, 25), "{counts:?}");
    pw.restore_keyframe(&next).unwrap();
    assert!(pw.standing().iter().flatten().count() == 25);
    // A state saved whole can't hold it: the usual save gives one by group.
    assert!(pw.save_image().is_err() && matches!(pw.save_keyframe(None, 1.0).unwrap().0, Keyframe::Grouped(_)));
}

/// What a step costs beside things that stand still in the air, and what asking for whom time runs costs.
#[test]
#[ignore = "a table, release only"]
fn what_standing_costs() {
    println!("moving, standing | step, save by group | asking all that moves: us, medians of 100");
    for (moving, standing) in [(200, 0), (200, 1_000), (200, 4_000), (1_000, 0), (4_000, 0)] {
        let mut pw = floor();
        for n in 0..moving + standing {
            let (row, far) = if n < moving { (n, 0.0) } else { (n - moving, 200.0) };
            let at = [
                f64::from(row % 40) * 0.9 - 18.0,
                0.5 + f64::from(row / 1_600) * 2.0,
                f64::from(row / 40 % 40) * 0.9 - 18.0,
            ];
            let desc = boxed(BodyKind::Dynamic, [at[0], at[1] + far, at[2]], [0.4; 3]);
            pw.add_body(id(5_000 + n as u128), &desc.with_velocity([0.0, 0.0, 0.1], [0.0; 3])).unwrap();
        }
        let runs = |m: ObjectId| m < id(5_000 + moving as u128);
        pw.stand_where(runs).unwrap();
        let (mut last, mut times) = (save(&mut pw, None), [const { Vec::new() }; 3]);
        for f in 0..100 {
            let t = std::time::Instant::now();
            assert!(pw.stand_where(runs).unwrap().is_empty());
            times[2].push(t.elapsed());
            for n in 0..moving {
                let v = [if f % 20 < 10 { 1.0 } else { -1.0 }, 0.0, 0.0];
                pw.set_velocity(id(5_000 + n as u128), v, [0.0; 3]).unwrap();
            }
            let t = std::time::Instant::now();
            pw.step(DT).unwrap();
            times[0].push(t.elapsed());
            let t = std::time::Instant::now();
            last = save(&mut pw, Some(&last));
            times[1].push(t.elapsed());
        }
        assert_eq!(pw.standing().len(), standing as usize);
        let [step, save, ask] = times.map(|mut t| {
            t.sort_unstable();
            t[50].as_secs_f64() * 1e6
        });
        println!("{moving:5} {standing:5} | {step:8.1} {save:8.1} | {ask:6.1}");
    }
}
