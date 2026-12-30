//! Regions, step 3a: taking parts of a world out of a state or a running world and putting them in, one call at a time. All
//! of them together, with rollbacks, are in `loading_calls.rs`.

use std::collections::BTreeSet;

use pe_physics::{
    BodyDesc, BodyKind, Bounds, Carried, Geometry, GrabSpring, GroupedImage, HoldReach, JointDesc, JointKey, Keyframe,
    Looked, MoverInput, ObjectId, PhysicsConfig, PhysicsError, PhysicsWorld, Rider, ShapeDesc,
};

const DT: f32 = 1.0 / 60.0;

fn id(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

const FLOOR: ObjectId = ObjectId::from_u128(1);
/// A cube that slides into another, a swept ball, and a tower.
const CUBES: [ObjectId; 2] = [ObjectId::from_u128(2001), ObjectId::from_u128(2002)];
const BALL: ObjectId = ObjectId::from_u128(4000);
fn tower() -> Vec<ObjectId> {
    (3000..3003).map(id).collect()
}

fn floor() -> BodyDesc {
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [40.0, 1.0, 40.0] });
    BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(shape)
}

fn cube(at: [f64; 3]) -> BodyDesc {
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(200.0);
    BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)
}

/// The floor, two cubes that meet, a tower at rest away from them, and a swept ball that hits the tower.
fn meeting() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    pw.add_body(FLOOR, &floor()).unwrap();
    pw.add_body(CUBES[0], &cube([-2.0, 0.41, 0.0]).with_velocity([5.0, 0.0, 0.0], [0.0; 3])).unwrap();
    pw.add_body(CUBES[1], &cube([0.0, 0.41, 0.1])).unwrap();
    for (n, m) in tower().into_iter().enumerate() {
        pw.add_body(m, &cube([10.0, 0.4 + 0.8 * n as f64, 0.0])).unwrap();
    }
    let shape = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.1 }).with_density(200.0);
    let mut ball = BodyDesc::new(BodyKind::Dynamic, [4.0, 1.2, 0.0]).with_shape(shape);
    ball.bullet = true;
    pw.add_body(BALL, &ball.with_velocity([12.0, 2.0, 0.0], [0.0; 3])).unwrap();
    pw
}

fn grouped(k: &Keyframe) -> &GroupedImage {
    let Keyframe::Grouped(g) = k else { panic!("by group") };
    g
}

fn save(pw: &mut PhysicsWorld, prev: Option<&Keyframe>) -> Keyframe {
    pw.save_by_group(prev).unwrap().0
}

fn world_of(state: &GroupedImage, like: &PhysicsWorld) -> PhysicsWorld {
    let key = Keyframe::Grouped(state.clone());
    PhysicsWorld::from_keyframe_with(*like.config(), &key, &like.registry_snapshot()).unwrap()
}

/// A body's state, bit for bit.
fn bits(pw: &PhysicsWorld, m: ObjectId) -> Vec<u64> {
    let (p, (v, w)) = (pw.pose(m).unwrap(), pw.velocity(m).unwrap());
    let small = p.rotation.into_iter().chain(v).chain(w).map(|x| u64::from(x.to_bits()));
    p.position.into_iter().map(f64::to_bits).chain(small).chain([u64::from(pw.is_awake(m).unwrap())]).collect()
}

/// At every frame, the one in which two boxes first meet included: taken apart into what isn't joined and put together again,
/// in the states and in a running world, it is the same state and goes on the same.
#[test]
fn a_state_taken_apart_and_put_together_goes_on_the_same() {
    let mut pw = meeting();
    let mut states = vec![save(&mut pw, None)];
    for _ in 0..90 {
        pw.step(DT).unwrap();
        let state = save(&mut pw, states.last());
        states.push(state);
    }
    let hash = |t: usize| grouped(&states[t]).physics_hash().unwrap();
    let mut counts = BTreeSet::new();
    for (t, whole) in states.iter().take(80).map(grouped).enumerate() {
        let mut left: BTreeSet<ObjectId> = whole.objects().filter(|&m| m != FLOOR).collect();
        // The floor by itself: nothing leans on it before the first step.
        let mut parts = vec![whole.only(&[FLOOR]).unwrap().0];
        while let Some(m) = left.pop_last() {
            let (part, along) = whole.only(&[m]).unwrap();
            assert_eq!(part.step, whole.step, "its step comes along");
            left.retain(|m| !along.contains(m));
            parts.push(part);
        }
        counts.insert(parts.len() - 1);
        let both = parts[1..].iter().fold(parts[0].clone(), |all, p| all.with(p).unwrap());
        assert_eq!(both.physics_hash().unwrap(), hash(t), "frame {t}");
        let (mut through, mut live) = (world_of(&both, &pw), world_of(&parts[0], &pw));
        for p in &parts[1..] {
            assert_eq!(live.put_in(p).unwrap().missed, [], "frame {t}: whoever is about to meet still will");
        }
        assert_eq!(live.physics_hash().unwrap(), hash(t), "frame {t}, put in");
        for u in t + 1..=t + 10 {
            for (w, name) in [(&mut through, "the states"), (&mut live, "a running world")] {
                w.step(DT).unwrap();
                assert_eq!(w.physics_hash().unwrap(), hash(u), "through {name}, frame {t}, seen at {u}");
            }
        }
    }
    assert!(counts.contains(&4) && counts.first() < Some(&4), "apart at first, then not all: {counts:?}");
}

/// Two that met while they were stepped apart are named when they come together, at every frame in which the first won't look for
/// itself: it slides into the second, passes through it and comes to rest there.
#[test]
fn a_pair_that_met_apart_is_named() {
    let mut pw = meeting();
    let start = save(&mut pw, None);
    let alone = |m: ObjectId| world_of(&grouped(&start).only(&[m, FLOOR]).unwrap().0, &pw);
    let (mut a, mut b) = (alone(CUBES[0]), alone(CUBES[1]));
    let (mut named, mut looked) = (0, 0);
    for _ in 0..240 {
        a.step(DT).unwrap();
        b.step(DT).unwrap();
        if !a.body_boxes()[&CUBES[0]].overlaps(&b.body_boxes()[&CUBES[1]]) {
            continue;
        }
        let states = [&mut a, &mut b].map(|w| save(w, None));
        let mut both = world_of(grouped(&states[1]), &pw);
        let got = both.put_in(grouped(&states[0])).unwrap();
        assert_eq!(got.boxes.iter().map(|b| b.0).collect::<Vec<_>>(), [CUBES[0]]);
        if got.missed.is_empty() {
            // It has just been marked: the next step finds the pair, which isn't what happened either.
            both.set_looking(true);
            both.step(DT).unwrap();
            assert!(both.take_looked().looks.iter().any(|l| l.object == CUBES[0]), "then it looks at once");
            looked += 1;
        } else {
            assert_eq!(got.missed, [(CUBES[0], CUBES[1])]);
            named += 1;
        }
    }
    assert!(named > 0 && looked > 0, "named {named} times, about to look {looked} times");
}

/// What is put in is shared by the next saved state, not copied, and what rests looks nowhere.
#[test]
fn rest_costs_nothing_after_a_load() {
    let mut pw = meeting();
    pw.remove_body(BALL).unwrap();
    pw.set_looking(true);
    let mut last = save(&mut pw, None);
    for _ in 0..240 {
        pw.step(DT).unwrap();
        last = save(&mut pw, Some(&last));
    }
    pw.take_looked();
    pw.step(DT).unwrap();
    assert_eq!(pw.take_looked().looks, [], "everything sleeps");
    assert_eq!(pw.moved_boxes(), []);
    let mut other = meeting();
    other.step(DT).unwrap();
    let moved = other.moved_boxes();
    other.set_looking(true);
    other.step(DT).unwrap();
    let mut looks = other.take_looked().looks;
    looks.retain(|l| l.object != BALL);
    assert!(moved.iter().any(|m| m.0 == CUBES[0]) && moved.iter().any(|m| m.0 == BALL), "{moved:?}");
    for l in &looks {
        assert!(moved.contains(&(l.object, l.bounds)), "{l:?} was named a step before, in {moved:?}");
    }
    last = save(&mut pw, Some(&last));
    let (part, along) = grouped(&last).only(&tower()).unwrap();
    assert_eq!(along, [FLOOR]);
    pw.take_out(&tower()).unwrap();
    let without = save(&mut pw, Some(&last));
    assert!(grouped(&without).group_of(id(3000)).is_none());
    pw.put_in(&part).unwrap();
    let with = Keyframe::Grouped(grouped(&without).with(&part).unwrap());
    let (now, counts) = pw.save_by_group(Some(&with)).unwrap();
    let all = grouped(&last).groups.len();
    assert_eq!((counts.groups, counts.shared), (all, all), "{counts:?}");
    assert_eq!(grouped(&now).physics_hash(), grouped(&last).physics_hash());
    pw.step(DT).unwrap();
    assert_eq!(pw.take_looked().looks, []);
}

/// What stood still while nobody was near goes on from there at another frame. Without being told the frame, it's refused.
#[test]
fn what_was_frozen_goes_on_where_it_stopped() {
    let mut pw = meeting();
    (0..12).for_each(|_| pw.step(DT).unwrap());
    let then = save(&mut pw, None);
    let (frozen, _) = grouped(&then).only(&CUBES).unwrap();
    let mut other = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    other.add_body(FLOOR, &floor()).unwrap();
    other.add_body(id(5000), &cube([-10.0, 3.0, 0.0])).unwrap();
    (0..57).for_each(|_| other.step(DT).unwrap());
    let now = save(&mut other, None);
    assert_eq!(other.put_in(&frozen), Err(PhysicsError::InvalidValue("a part of another frame")));
    assert!(grouped(&now).with(&frozen).is_err());
    let thawed = frozen.at_frame_of(grouped(&now)).unwrap();
    assert!(grouped(&now).with(&thawed).is_ok());
    // Or set going some frames before, alone, and put in once it is up to date.
    for before in [3, 4] {
        let mut alone = world_of(&frozen.stood(grouped(&now), before).unwrap(), &pw);
        (0..before).for_each(|_| alone.step(DT).unwrap());
        let part = save(&mut alone, None);
        let mut then = world_of(grouped(&now), &other);
        assert_eq!(then.put_in(grouped(&part)).unwrap().missed, [], "{before} frames before");
        assert_eq!(then.physics_hash(), Ok(grouped(&now).with(grouped(&part)).unwrap().physics_hash().unwrap()));
    }
    // Other things that are set back as far can be put in beside it before it goes on, as the floor of a hall is. Red with the world's
    // record left at the later frame: then it's refused as a part of a world of other settings.
    let (beside, _) = grouped(&now).only(&[id(5000)]).unwrap();
    for before in [3, 4] {
        let mut alone = world_of(&frozen.stood(grouped(&now), before).unwrap(), &pw);
        alone.put_in(&beside.stood(grouped(&now), before).unwrap()).unwrap();
        (0..before).for_each(|_| alone.step(DT).unwrap());
        let both = save(&mut alone, None);
        let both = grouped(&both);
        assert!(
            both.step == grouped(&now).step && both.holds(id(5000)) && both.holds(CUBES[0]),
            "{before} frames before"
        );
    }
    other.put_in(&thawed).unwrap();
    for n in 0..60 {
        pw.step(DT).unwrap();
        other.step(DT).unwrap();
        for m in CUBES {
            assert_eq!(bits(&other, m), bits(&pw, m), "{n} frames on");
        }
    }
}

/// A state that comes too late to be stepped up takes the place of what was guessed.
#[test]
fn a_later_state_takes_the_place_of_a_guess() {
    let mut pw = meeting();
    let start = save(&mut pw, None);
    let (one, _) = grouped(&start).only(&CUBES[..1]).unwrap();
    // The first cube alone goes through the place of the second, which isn't here.
    let mut guess = world_of(&one, &pw);
    for _ in 0..30 {
        pw.step(DT).unwrap();
        guess.step(DT).unwrap();
    }
    let (real, mine) = (save(&mut pw, None), save(&mut guess, None));
    let (part, along) = grouped(&real).only(&CUBES[1..]).unwrap();
    assert_eq!(along, [FLOOR, CUBES[0]], "they touch by now");
    assert_eq!(grouped(&mine).with(&part).unwrap_err(), PhysicsError::AlreadyBound(CUBES[0]));
    let both = grouped(&mine).replaced(&part, &[]).unwrap();
    guess.restore_keyframe(&Keyframe::Grouped(both)).unwrap();
    for _ in 0..30 {
        pw.step(DT).unwrap();
        guess.step(DT).unwrap();
        for m in CUBES {
            assert_eq!(bits(&guess, m), bits(&pw, m));
        }
    }
    // A group of mine that would be cut is refused, and named.
    let one = one.at_frame_of(grouped(&real)).unwrap();
    assert_eq!(grouped(&real).replaced(&one, &[]).unwrap_err(), PhysicsError::ReachNotClosed(CUBES[0]));
}

/// An edit made a wall move, or something that moves a wall, and only the later state knows of it: it is there once, as that
/// has it.
#[test]
fn what_was_a_wall_and_moves_is_there_once() {
    let edited = id(50);
    let with = |kind: BodyKind| {
        let mut pw = meeting();
        let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(200.0);
        pw.add_body(edited, &BodyDesc::new(kind, [-10.0, 0.405, 0.0]).with_shape(shape)).unwrap();
        (0..5).for_each(|_| pw.step(DT).unwrap());
        let state = save(&mut pw, None);
        (pw, state)
    };
    let both = [with(BodyKind::Static), with(BodyKind::Dynamic)];
    for (mine, theirs) in [(0, 1), (1, 0)] {
        let [mine, real] = [mine, theirs].map(|i| grouped(&both[i].1));
        let (part, _) = real.only(&[edited]).unwrap();
        assert_eq!(mine.with(&part).unwrap_err(), PhysicsError::AlreadyBound(edited));
        let now = mine.replaced(&part, &[]).unwrap();
        assert_eq!(now.objects().filter(|m| *m == edited).count(), 1);
        assert_eq!(now.has_static(edited), real.has_static(edited));
        assert_eq!(now.physics_hash(), real.physics_hash());
        world_of(&now, &both[0].0).step(DT).unwrap();
    }
}

/// My guess has something lying on a wall that moves by now, and the later state has it elsewhere: that says so, too, or nothing
/// is changed.
#[test]
fn what_leans_on_a_wall_that_goes_is_named() {
    let (edited, on_it) = (id(50), id(51));
    let with = |kind: BodyKind, at: [f64; 3]| {
        let mut pw = meeting();
        let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(200.0);
        pw.add_body(edited, &BodyDesc::new(kind, [-10.0, 0.405, 0.0]).with_shape(shape)).unwrap();
        pw.add_body(on_it, &cube(at)).unwrap();
        (0..5).for_each(|_| pw.step(DT).unwrap());
        save(&mut pw, None)
    };
    let mine = with(BodyKind::Static, [-10.0, 1.215, 0.0]);
    let real = with(BodyKind::Dynamic, [-20.0, 0.405, 0.0]);
    let (mine, real) = (grouped(&mine), grouped(&real));
    let part = real.only(&[edited]).unwrap().0;
    assert!(!part.holds(on_it));
    assert_eq!(mine.replaced(&part, &[]).unwrap_err(), PhysicsError::ReachNotClosed(on_it));
    let now = mine.replaced(&real.only(&[edited, on_it]).unwrap().0, &[]).unwrap();
    assert_eq!(now.physics_hash(), real.physics_hash());
}

/// What lay against a wall that is taken away between two steps is open with it, and nothing that is made after it.
#[test]
fn a_wall_that_is_taken_away_is_named() {
    let (wall, on_it, after) = (id(10), id(20), id(21));
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    pw.add_body(FLOOR, &floor()).unwrap();
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.5; 3] });
    pw.add_body(wall, &BodyDesc::new(BodyKind::Static, [0.0, 0.5, 0.0]).with_shape(shape)).unwrap();
    pw.add_body(on_it, &cube([0.0, 1.405, 0.0])).unwrap();
    pw.set_looking(true);
    (0..5).for_each(|_| pw.step(DT).unwrap());
    pw.take_looked();
    let was = pw.body_id(wall).unwrap().index1;
    pw.remove_body(wall).unwrap();
    pw.add_body(after, &cube([9.0, 3.0, 0.0])).unwrap();
    assert_eq!(pw.body_id(after).unwrap().index1, was, "in its place");
    pw.step(DT).unwrap();
    let looked = pw.take_looked();
    assert_eq!(pw.joined_to(&[wall], &looked), BTreeSet::from([wall, on_it]));
    assert_eq!(pw.joined_to(&[after], &looked), BTreeSet::from([after]));
}

/// A group goes out whole or not at all, and a refused call changes nothing.
#[test]
fn a_group_goes_whole() {
    let mut pw = meeting();
    pw.step(DT).unwrap();
    let before = pw.physics_hash().unwrap();
    assert_eq!(pw.take_out(&[id(3000)]), Err(PhysicsError::ReachNotClosed(id(3001))));
    assert_eq!(pw.take_out(&[id(3000), id(77)]), Err(PhysicsError::NotBound(id(77))));
    assert!(matches!(pw.take_out(&[FLOOR]), Err(PhysicsError::ReachNotClosed(_))), "the floor they stand on");
    let state = save(&mut pw, None);
    let (part, _) = grouped(&state).only(&[id(3000)]).unwrap();
    assert_eq!(pw.put_in(&part), Err(PhysicsError::AlreadyBound(id(3000))));
    assert_eq!(grouped(&state).only(&[id(77)]).unwrap_err(), PhysicsError::NotBound(id(77)));
    assert_eq!(pw.physics_hash().unwrap(), before);
    let at = |x: f32| Bounds { lower: [x - 0.5, 0.0, -0.5], upper: [x + 0.5, 0.7, 0.5] };
    assert!(pw.reaching(&at(10.0)).contains(&id(3000)));
    assert_eq!(pw.reaching(&at(20.0)), []);
}

/// What is held together goes apart if one of the two stays away: the other one is as it was, as fast as before. Whoever wants the two only together is told so.
#[test]
fn what_was_held_comes_as_fast_as_it_was() {
    let mut pw = meeting();
    let [a, b] = CUBES;
    let held = JointDesc::Weld { a, b: Some(b), anchor_a: [1.0, 0.0, 0.05], anchor_b: [-1.0, 0.0, -0.05] };
    pw.add_joint(JointKey(7), &held).unwrap();
    (0..5).for_each(|_| pw.step(DT).unwrap());
    let state = save(&mut pw, None);
    let (both, _) = grouped(&state).only(&[a]).unwrap();
    assert!(both.holds(b), "one group");
    assert!(pw.velocity(a).unwrap().0[0] > 1.0, "it moves");
    assert!(pw.without(&both, &[b]).unwrap().is_none(), "only together");
    let alone = pw.without_joined(&both, &[b]).unwrap().expect("by group");
    assert!(alone.holds(a) && !alone.holds(b));
    let mut w = world_of(&alone, &pw);
    assert_eq!(bits(&w, a), bits(&pw, a));
    assert_eq!(w.joint_kind(JointKey(7)), None);
    w.step(DT).unwrap();
}

/// Whoever is open passes that on: in an island all go as one, a lift or a hand too. A wall is only open if it is named, since
/// nobody knows where it was, and then passes on to all it touched, also where they parted in that step.
#[test]
fn what_is_open_passes_on_to_what_it_moves() {
    const LIFT: ObjectId = ObjectId::from_u128(10);
    const HAND: ObjectId = ObjectId::from_u128(11);
    const RIDER: ObjectId = ObjectId::from_u128(20);
    const HELD: ObjectId = ObjectId::from_u128(21);
    const LYING: ObjectId = ObjectId::from_u128(22);
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    pw.add_body(FLOOR, &floor()).unwrap();
    let moved = |at: [f64; 3], half: [f32; 3]| {
        BodyDesc::new(BodyKind::Kinematic, at).with_shape(ShapeDesc::new(Geometry::Box { half_extents: half }))
    };
    pw.add_body(LIFT, &moved([0.0, 3.0, 0.0], [1.0, 0.1, 1.0])).unwrap();
    pw.add_body(RIDER, &cube([0.0, 3.505, 0.0])).unwrap();
    pw.add_body(HAND, &moved([5.0, 3.0, 0.0], [0.1; 3])).unwrap();
    pw.add_body(HELD, &cube([5.0, 2.4, 0.0])).unwrap();
    let hold = JointDesc::Weld { a: HAND, b: Some(HELD), anchor_a: [0.0, -0.1, 0.0], anchor_b: [0.0, 0.5, 0.0] };
    pw.add_joint(JointKey(1), &hold).unwrap();
    pw.add_body(LYING, &cube([9.0, 0.405, 0.0])).unwrap();
    // A player of each kind walks into a cube.
    let walkers = [(id(30), id(31), 15.0), (id(32), id(33), 20.0)];
    let params = pe_physics::PLAYER;
    pw.add_player(id(30), [15.0, 0.0, 0.0], &params).unwrap();
    pw.add_legged_player(id(32), [20.0, 0.0, 0.0], &params).unwrap();
    walkers.iter().for_each(|&(_, cube_id, x)| pw.add_body(cube_id, &cube([x + 1.0, 0.405, 0.0])).unwrap());
    pw.set_looking(true);
    (0..10).for_each(|_| pw.step(DT).unwrap());
    pw.take_looked();
    let set = |ids: &[ObjectId]| ids.iter().copied().collect::<BTreeSet<_>>();
    let none = Looked::default();
    for (open, all) in [
        (LIFT, &[LIFT, RIDER][..]),
        (HAND, &[HAND, HELD]),
        (FLOOR, &[FLOOR, LYING, id(31), id(33)]),
        (RIDER, &[LIFT, RIDER]),
        (HELD, &[HAND, HELD]),
        (LYING, &[LYING]),
    ] {
        assert_eq!(pw.joined_to(&[open], &none), set(all), "{open:?}");
    }
    // Thrown up off the floor.
    pw.set_velocity(LYING, [0.0, 6.0, 0.0], [0.0; 3]).unwrap();
    let mut parted = false;
    for _ in 0..5 {
        pw.step(DT).unwrap();
        let looked = pw.take_looked();
        assert!(looked.looks.iter().all(|l| l.opens == (l.object != LIFT)), "{looked:?}");
        if !pw.joined_to(&[FLOOR], &none).contains(&LYING) {
            assert!(pw.joined_to(&[FLOOR], &looked).contains(&LYING), "they parted in this step");
            parted = true;
            break;
        }
    }
    assert!(parted);
    let walk = MoverInput { walk: [2.0, 0.0], ..Default::default() };
    for _ in 0..30 {
        pw.take_looked();
        pw.move_player(id(30), &walk, &[], &params, DT).unwrap();
        pw.drive_player(id(32), JointKey(2), &walk, &[], &[], &params, &pe_physics::LEGS, DT).unwrap();
        pw.step(DT).unwrap();
    }
    let looked = pw.take_looked();
    for (me, cube, _) in walkers {
        assert_eq!(pw.joined_to(&[cube], &looked), set(&[me, cube]), "a player goes by what is in the way");
        assert_eq!(pw.joined_to(&[me], &looked), set(&[me, cube]), "and pushes it");
        assert!(looked.looks.iter().filter(|l| l.object == me).all(|l| l.opens));
    }
}

/// A hand goes where the player who carries it goes, and pulls on their body while it holds something, so then each is open
/// with the other.
#[test]
fn a_hand_and_its_player_are_open_together() {
    let (me, hand, held, hold) = (id(30), id(31), id(32), JointKey(1));
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    pw.add_body(FLOOR, &floor()).unwrap();
    pw.add_legged_player(me, [0.0; 3], &pe_physics::PLAYER).unwrap();
    let ball = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.05 });
    pw.add_body(hand, &BodyDesc::new(BodyKind::Kinematic, [2.0, 1.5, 0.0]).with_shape(ball).part_of(me)).unwrap();
    pw.add_body(held, &cube([2.5, 0.405, 0.0])).unwrap();
    pw.set_looking(true);
    let after = |pw: &mut PhysicsWorld, carried: &[Carried]| {
        let reach: Vec<_> = carried.iter().map(|c| (c.hold, HoldReach { reach: 0.1, support: 0.002 })).collect();
        pw.step_carrying(DT, &reach, carried, &[Rider { hand, player: me }]).unwrap();
        pw.take_looked()
    };
    (0..5).for_each(|_| drop(after(&mut pw, &[])));
    let looked = after(&mut pw, &[]);
    let set = |ids: &[ObjectId]| ids.iter().copied().collect::<BTreeSet<_>>();
    assert_eq!(pw.joined_to(&[me], &looked), set(&[me, hand]));
    assert_eq!(pw.joined_to(&[hand], &looked), set(&[hand]), "empty it pulls on nobody");
    let spring = GrabSpring { hertz: 60.0, damping_ratio: 1.0, max_force: 100.0, max_torque: 30.0 };
    pw.add_hold(hold, me, hand, held, [0.5, -1.1, 0.0], [0.0; 3], spring).unwrap();
    let looked = after(&mut pw, &[Carried { hold, hand }]);
    for open in [me, hand, held] {
        assert_eq!(pw.joined_to(&[open], &looked), set(&[me, hand, held]), "{open:?}");
    }
}

/// With looks noted, everything comes out the same, and a debug build checks that no search was forgotten: a player walks into
/// cubes and jumps, a swept ball hits a tower, and a fast cube that isn't swept hits the floor.
#[test]
fn noting_looks_changes_nothing() {
    let play = |on: bool| {
        let mut pw = meeting();
        pw.set_looking(on);
        let (me, params) = (id(6000), pe_physics::PLAYER);
        pw.add_player(me, [-4.0, 0.0, 0.0], &params).unwrap();
        let fast = cube([10.0, 0.5, 9.0]).with_velocity([0.0, -5.0, -60.0], [3.0, 40.0, 0.0]);
        pw.add_body(id(6001), &fast).unwrap();
        let mut looks = 0;
        for f in 0..120 {
            let input = MoverInput { walk: [3.0, 0.0], jump: f % 40 == 20, ..Default::default() };
            pw.move_player(me, &input, &[], &params, DT).unwrap();
            pw.step(DT).unwrap();
            let looked = pw.take_looked();
            assert!(!on || looked.looks.iter().any(|l| l.object == me), "a move looks");
            looks += looked.looks.len();
        }
        (pw.physics_hash().unwrap(), looks)
    };
    let (with, without) = (play(true), play(false));
    assert_eq!(with.0, without.0);
    assert!(with.1 > 200 && without.1 == 0, "{} {}", with.1, without.1);
}

/// What saving every state by group costs beside a state saved as today, and what noting looks costs a step: a heap that is
/// stirred, so that nothing of it can be shared.
#[test]
#[ignore = "a table, release only"]
fn what_a_part_of_the_world_costs_beside_all_of_it() {
    println!("cubes | step, looks off and on | saved as today, by group | whole, groups");
    for (side, high) in [(6, 7), (16, 16), (20, 10)] {
        let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        pw.add_body(FLOOR, &floor()).unwrap();
        for n in 0..side * side * high {
            let (x, y, z) = (n % side, n / (side * side), n / side % side);
            let at = |k: i32| f64::from(k - side / 2) * 0.9 + 0.05 * f64::from(y % 3);
            pw.add_body(id(5000 + n as u128), &cube([at(x), 0.45 + 0.85 * f64::from(y), at(z)])).unwrap();
        }
        let (mut steps, mut saves) = ([Vec::new(), Vec::new()], [Vec::new(), Vec::new()]);
        let (mut today, mut by_group) = (save(&mut pw, None), save(&mut pw, None));
        let (mut whole, mut groups) = (0, 0);
        let us = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e6;
        for f in 0..240 {
            // Stirred all the time.
            for k in 0..4 {
                let m = id(5000 + ((f * 37 + k * 101) % (side * side * high)) as u128);
                pw.push(m, pe_physics::Push::Impulse([200.0, 300.0, 100.0 * k as f32])).unwrap();
            }
            // Switched seldom: the first step after it isn't counted, since it makes room.
            let on = f / 4 % 2 == 1;
            if f % 4 == 0 {
                pw.set_looking(on);
            }
            let t = std::time::Instant::now();
            pw.step(DT).unwrap();
            pw.take_looked();
            if f % 4 > 0 {
                steps[usize::from(on)].push(us(t));
            }
            // Each kind of save several times in a row, so that neither starts from the other's.
            let t = std::time::Instant::now();
            if f / 8 % 2 == 0 {
                today = pw.save_keyframe(Some(&today), pe_physics::GROUPED_MIN_RESTING).unwrap().0;
                saves[0].push(us(t));
                whole += usize::from(matches!(today, Keyframe::Whole { .. }));
            } else {
                by_group = save(&mut pw, Some(&by_group));
                saves[1].push(us(t));
                groups = grouped(&by_group).groups.len();
            }
        }
        let median = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let [a, b, c, d] = [steps, saves].into_iter().flatten().map(median).collect::<Vec<_>>().try_into().unwrap();
        println!("{} | {a:.0} {b:.0} us | {c:.0} {d:.0} us | {whole} of 120, {groups}", side * side * high);
    }
}
