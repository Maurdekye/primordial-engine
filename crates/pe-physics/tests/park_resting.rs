//! Selective re-stepping's cheap setup: [`PhysicsWorld::restore_in_place`] parks a group that rested untouched since the
//! keyframe where it lies, without hiding it. Each row replays one span twice from one state: once so, and once with
//! every parked body hidden, as `park_except` does. The reached bodies and the would-links must be the same in every
//! frame, and the world the same once unparked. Under the canonical rules.
//!
//! Run: cargo test -p pe-physics --locked --test park_resting

mod common;

use common::DT;
use pe_physics::{
    BodyDesc, BodyKind, Geometry, InPlace, Keyframe, MoverInput, ObjectId, PLAYER, PhysicsConfig, PhysicsWorld, Push,
    ReachRestore, ShapeDesc, WouldKind, WouldLink,
};

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

const BALL: u128 = 1;
const PLAYER_ID: u128 = 2;
/// A stack at x = 0, asleep long before the keyframe.
const STACK: [u128; 4] = [10, 11, 12, 13];
/// A stack at x = 20, kicked every few frames.
const STIRRED: [u128; 3] = [20, 21, 22];
const K: u64 = 300;
const NOW: u64 = 340;

fn cube(at: [f64; 3]) -> BodyDesc {
    BodyDesc::new(BodyKind::Dynamic, at)
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.25; 3] }).with_density(1.0))
}

fn world(bullet: bool) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let floor = BodyDesc::new(BodyKind::Static, [0.0, -0.5, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [40.0, 0.5, 40.0] }));
    pw.add_body(oid(100), &floor).unwrap();
    for (ids, x) in [(&STACK[..], 0.0), (&STIRRED[..], 20.0)] {
        for (k, &n) in ids.iter().enumerate() {
            pw.add_body(oid(n), &cube([x, 0.25 + 0.5 * k as f64, 0.0])).unwrap();
        }
    }
    let mut ball = BodyDesc::new(BodyKind::Dynamic, [-4.0, 0.2, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.2 }).with_density(1.0));
    ball.bullet = bullet;
    pw.add_body(oid(BALL), &ball).unwrap();
    // Near enough to walk into the resting stack well within the replay.
    pw.add_player(oid(PLAYER_ID), [-1.5, 0.0, 1.5], &PLAYER).unwrap();
    pw
}

fn frame(pw: &mut PhysicsWorld, f: u64, walk: [f32; 2]) {
    if f.is_multiple_of(8) && !pw.is_parked(oid(STIRRED[0])) {
        // To and fro, and too weak to lift the top cube off: the stack stays one group, awake.
        let to = if f.is_multiple_of(16) { 0.02 } else { -0.02 };
        pw.push(oid(STIRRED[2]), Push::Impulse([to, 0.03, 0.0])).unwrap();
    }
    let input = MoverInput { walk, ..MoverInput::default() };
    pw.move_player(oid(PLAYER_ID), &input, &[], &PLAYER, DT).unwrap();
    pw.step(DT).unwrap();
}

/// The world at `NOW`, and its keyframe at `K`; a keyframe every four frames since, as the game keeps them.
fn at_now(bullet: bool, touch: impl Fn(&mut PhysicsWorld, u64)) -> (PhysicsWorld, Keyframe) {
    let mut pw = world(bullet);
    for f in 0..K {
        frame(&mut pw, f, [0.0; 2]);
    }
    let (mut newest, _) = pw.save_keyframe(None, 0.0).unwrap();
    let mut at_k = None;
    for f in K..NOW {
        if f.is_multiple_of(4) {
            (newest, _) = pw.save_keyframe(Some(&newest), 0.0).unwrap();
            at_k.get_or_insert_with(|| newest.clone());
        }
        touch(&mut pw, f);
        frame(&mut pw, f, [0.0; 2]);
    }
    (pw, at_k.unwrap())
}

/// Replays K..NOW from `late`'s change on, both ways; the links of both, and how many bodies rested in place.
fn both_ways(bullet: bool, late: impl Fn(&mut PhysicsWorld, u64), walk: [f32; 2]) -> (Vec<WouldLink>, usize) {
    let seeds = [oid(BALL), oid(PLAYER_ID)];
    let run = |hide: bool| {
        let (mut pw, key) = at_now(bullet, |_, _| {});
        let resting = if hide {
            let ReachRestore::Restored { members, .. } = pw.restore_reach(&key, &seeds, 1.0).unwrap() else { panic!() };
            pw.park_except(&members).unwrap();
            assert_eq!(pw.hidden_bodies().len(), pw.parked().unwrap(), "every parked body hidden");
            0
        } else {
            let got = pw.restore_in_place(&key, &seeds, 1.0).unwrap();
            let InPlace::Restored { parked, resting, .. } = got else { panic!("{got:?}") };
            let hidden = pw.hidden_bodies();
            assert_eq!(hidden.len() + resting, parked);
            assert!(STACK.iter().all(|&n| pw.is_parked(oid(n)) && !hidden.contains(&oid(n))), "the stack rests");
            assert!(STIRRED.iter().all(|&n| hidden.contains(&oid(n))), "the kicked stack is hidden");
            assert!(pw.push(oid(STACK[0]), Push::Impulse([1.0; 3])).is_err(), "a resting parked body isn't written");
            resting
        };
        let (mut frames, mut links) = (Vec::new(), Vec::new());
        for f in K..NOW {
            late(&mut pw, f);
            frame(&mut pw, f, walk);
            links.extend(pw.take_would_links());
            frames.push((pw.unparked_digests().unwrap(), links.len()));
        }
        assert!(pw.unpark().unwrap());
        (frames, links, pw.physics_hash().unwrap(), resting)
    };
    let (hidden, rested) = (run(true), run(false));
    for (i, (a, b)) in hidden.0.iter().zip(&rested.0).enumerate() {
        assert_eq!(a, b, "frame {}: the reached bodies and the links so far", K + i as u64);
    }
    assert_eq!(hidden.1, rested.1, "the would-links");
    assert_eq!(hidden.2, rested.2, "the world put back");
    (rested.1, rested.3)
}

/// Nothing meets the stack: no link, and the world as a replay with everything hidden leaves it.
#[test]
fn a_replay_beside_a_resting_stack_is_the_same_with_the_stack_left_in_place() {
    let late = |pw: &mut PhysicsWorld, f| {
        if f == K + 5 {
            pw.push(oid(BALL), Push::Impulse([-0.05, 0.0, 0.02])).unwrap();
        }
    };
    let (links, resting) = both_ways(false, late, [0.0; 2]);
    assert!(links.is_empty(), "{links:?}");
    assert_eq!(resting, STACK.len());
}

/// A ball sent into the resting stack: the pair is reported, never made, in the same frame as with the stack hidden.
#[test]
fn a_ball_sent_at_a_resting_stack_is_reported_as_a_pair() {
    let late = |pw: &mut PhysicsWorld, f| {
        if f == K + 5 {
            pw.set_velocity(oid(BALL), [10.0, 0.0, 0.0], [0.0; 3]).unwrap();
        }
    };
    let (links, _) = both_ways(false, late, [0.0; 2]);
    let named = |l: &WouldLink| l.kind == WouldKind::Pair && l.kept == oid(BALL) && STACK.contains(&l.parked.to_u128());
    assert!(links.iter().any(named), "{links:?}");
}

/// A bullet whose path crosses the resting stack within a step: reported as swept, and it flies on as if alone.
#[test]
fn a_bullet_through_a_resting_stack_is_reported_as_swept() {
    let late = |pw: &mut PhysicsWorld, f| {
        if f == K + 5 {
            pw.set_velocity(oid(BALL), [120.0, 0.0, 0.0], [0.0; 3]).unwrap();
        }
    };
    let (links, _) = both_ways(true, late, [0.0; 2]);
    assert!(links.iter().any(|l| l.kind == WouldKind::Swept && l.kept == oid(BALL)), "{links:?}");
}

/// A player walking into the resting stack: its move's reads are reported, and it neither stops at the stack nor shoves
/// it awake.
#[test]
fn a_player_walking_into_a_resting_stack_is_reported_as_a_mover() {
    let (links, _) = both_ways(false, |_, _| {}, [5.0, -5.0]);
    assert!(links.iter().any(|l| l.kind == WouldKind::Mover && l.kept == oid(PLAYER_ID)), "{links:?}");
}

/// Only a group untouched over the whole span rests in place: a stack written, or woken and asleep again, since the
/// keyframe is hidden, with ghosts for the replaced history to move.
#[test]
fn a_stack_touched_since_the_keyframe_is_hidden() {
    type Touch = fn(&mut PhysicsWorld, u64);
    let moved: Touch = |pw, f| {
        if f == K + 6 {
            let mut pose = pw.pose(oid(STACK[3])).unwrap();
            pose.position[0] += 0.01;
            pw.set_pose(oid(STACK[3]), pose).unwrap();
        }
    };
    let just_now: Touch = |pw, f| {
        if f == NOW - 1 {
            pw.push(oid(STACK[3]), Push::Impulse([0.0, 0.01, 0.0])).unwrap();
        }
    };
    for (name, touch) in [("a pose set", moved), ("a push after the newest keyframe", just_now)] {
        let (mut pw, key) = at_now(false, touch);
        let got = pw.restore_in_place(&key, &[oid(BALL), oid(PLAYER_ID)], 1.0).unwrap();
        let InPlace::Restored { resting, .. } = got else { panic!("{got:?}") };
        assert_eq!(resting, 0, "{name}");
        assert!(STACK.iter().all(|&n| pw.hidden_bodies().contains(&oid(n))), "{name}: the stack is hidden");
        let boxes = key.shape_tree_boxes_of(&pw.hidden_bodies()).unwrap();
        let all = key.shape_tree_boxes().unwrap();
        let hidden = pw.hidden_bodies();
        let wanted: Vec<_> = all.into_iter().filter(|(id, ..)| hidden.contains(id)).collect();
        assert_eq!(boxes, wanted, "{name}: the hidden bodies' boxes at the keyframe");
        pw.unpark().unwrap();
    }
}
