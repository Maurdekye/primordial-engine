//! The coupling log saved with an image or keyframe and put back after its restore (re-solve step 4, L4's (a), agreed
//! with @engine-architect): no seed from the whole world, and the put-back log goes on exactly as the uninterrupted
//! one, pending links included, which a seed can't do (a seed links each island as a star from its first body). In
//! debug every put-back is also checked against the world (box3d-fork `check_coupling_log`).
//!
//! Run: cargo test -p pe-physics --test coupling_put_back

mod common;

use common::DT;
use pe_physics::{
    BodyDesc, BodyKind, CouplingState, Couplings, Geometry, Keyframe, ObjectId, PhysicsConfig, PhysicsWorld, Push,
    ShapeDesc,
};

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

/// The stack's boxes, bottom to top, and a ball beside it.
const STACK: [u128; 4] = [10, 11, 12, 13];
const BALL: u128 = 20;

/// A floor, a stack of four 0.5 m boxes, and a 0.2 m ball resting 1.5 m away; the coupling log on; 60 frames to settle.
fn world() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let floor = BodyDesc::new(BodyKind::Static, [0.0, -0.5, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [30.0, 0.5, 30.0] }));
    pw.add_body(oid(100), &floor).unwrap();
    for (k, &n) in STACK.iter().enumerate() {
        let desc = BodyDesc::new(BodyKind::Dynamic, [0.0, 0.25 + 0.5 * k as f64, 0.0])
            .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.25; 3] }).with_density(1.0));
        pw.add_body(oid(n), &desc).unwrap();
    }
    let ball = BodyDesc::new(BodyKind::Dynamic, [-1.5, 0.2, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.2 }).with_density(1.0));
    pw.add_body(oid(BALL), &ball).unwrap();
    pw.set_couplings(true);
    for _ in 0..60 {
        pw.step(DT).unwrap();
        pw.couplings_changed();
    }
    pw
}

/// The inputs after K: the top box knocked off sideways at K+5 (its contact with the box below ends while the stack
/// is still one island, so the log keeps a pending link), and the ball rolled into the stack's foot at K+10.
fn inputs(pw: &mut PhysicsWorld, i: u64) {
    if i == 5 {
        pw.push(oid(STACK[3]), Push::Impulse([6.0, 0.0, 0.0])).unwrap();
    }
    if i == 10 {
        pw.push(oid(BALL), Push::Impulse([1.2, 0.0, 0.0])).unwrap();
    }
}

/// `n` frames from now with [`inputs`]: each frame's changes, then the log's lasting state at the end.
fn run(pw: &mut PhysicsWorld, n: u64) -> (Vec<Couplings>, CouplingState) {
    let mut frames = Vec::new();
    for i in 0..n {
        inputs(pw, i);
        pw.step(DT).unwrap();
        frames.push(pw.couplings_changed());
    }
    (frames, (*pw.coupling_state().expect("the log is on")).clone())
}

/// Links and pending links by object, pair for pair (a state's slots and generation are the log's own, not compared).
fn same(a: &CouplingState, b: &CouplingState) -> bool {
    (a.links(), a.pending()) == (b.links(), b.pending())
}

const N: u64 = 40;

#[test]
fn a_whole_keyframe_s_put_back_log_goes_on_as_the_uninterrupted_one() {
    let mut pw = world();
    // A resting share above 1 is never met: the keyframe is whole.
    let (at_k, _) = pw.save_keyframe(None, 2.0).unwrap();
    assert!(matches!(at_k, Keyframe::Whole { .. }));
    let (frames, end) = run(&mut pw, N);
    assert!(!end.pending().is_empty(), "the scene must leave a pending link, or this compares nothing special");

    pw.restore_keyframe(&at_k).unwrap();
    assert_eq!(pw.coupling_reseeds(), 0, "the keyframe carried its log: nothing seeded");
    assert_eq!(pw.coupling_costs().remapped, 0, "a whole restore keeps the slots: the saved links go back as they are");
    let (again, end_again) = run(&mut pw, N);
    assert_eq!(frames, again, "the put-back log changes as the uninterrupted one, frame for frame");
    assert!(same(&end, &end_again), "and ends the same, pending links included: {end:?} vs {end_again:?}");

    // A seed after the same restore can't know which links joined the stack's island, so it links it as a star.
    pw.restore_keyframe(&at_k).unwrap();
    pw.set_couplings(true);
    let (_, seeded) = run(&mut pw, N);
    assert!(!same(&end, &seeded), "a seed's pending links aren't the log's: this row shows what (a) keeps");
}

#[test]
fn a_grouped_keyframe_s_put_back_log_goes_on_as_the_uninterrupted_one() {
    let mut pw = world();
    let (whole, _) = pw.save_keyframe(None, 0.0).unwrap();
    pw.step(DT).unwrap();
    pw.couplings_changed();
    let (at_k, _) = pw.save_keyframe(Some(&whole), 0.0).unwrap();
    assert!(matches!(at_k, Keyframe::Grouped(_)), "the second keyframe is grouped on the first's base");
    let (frames, end) = run(&mut pw, N);

    pw.restore_keyframe(&at_k).unwrap();
    assert_eq!(pw.coupling_reseeds(), 0, "the keyframe carried its log: nothing seeded");
    // The reassembly put the bodies in other slots: the put-back maps the links by object (the fallback path).
    assert_eq!(pw.coupling_costs().remapped, 1, "a grouped restore that moved slots remaps");
    let (again, end_again) = run(&mut pw, N);
    if let Some(i) = (0..frames.len()).find(|&i| frames[i] != again[i]) {
        panic!(
            "frame {i}: uninterrupted {:?}
put back {:?}
ends same: {}",
            frames[i],
            again[i],
            same(&end, &end_again)
        );
    }
    assert!(
        same(&end, &end_again),
        "and ends the same, pending links included:
{end:?}
{end_again:?}"
    );
}

#[test]
fn an_unchanged_log_is_shared_between_saves_and_a_changed_one_is_not() {
    let mut pw = world();
    let a = pw.coupling_state().unwrap();
    let b = pw.coupling_state().unwrap();
    assert!(std::sync::Arc::ptr_eq(&a, &b), "nothing changed: one shared state");
    run(&mut pw, 10);
    let c = pw.coupling_state().unwrap();
    assert!(!std::sync::Arc::ptr_eq(&a, &c) && !same(&a, &c), "the knocked box changed the log");
}

#[test]
fn a_scratch_region_leaves_the_suspended_log_as_it_was() {
    let mut pw = world();
    let (at_k, _) = pw.save_keyframe(None, 2.0).unwrap();
    run(&mut pw, 20);
    let before = pw.coupling_state().unwrap();
    // As the replica's scratch re-steps do: save the live image, suspend the log, restore K, step, restore back.
    let live = pw.save_image().unwrap();
    let log = pw.suspend_couplings();
    pw.restore_keyframe(&at_k).unwrap();
    run_unlogged(&mut pw, 20);
    pw.restore_image(&live).unwrap();
    pw.resume_couplings(log);
    assert_eq!(pw.coupling_reseeds(), 0, "a suspended log is neither put back nor seeded by the scratch's restores");
    let after = pw.coupling_state().unwrap();
    assert!(std::sync::Arc::ptr_eq(&before, &after), "the same log, untouched");
}

/// [`run`] with the log off (a scratch region's steps).
fn run_unlogged(pw: &mut PhysicsWorld, n: u64) {
    for i in 0..n {
        inputs(pw, i);
        pw.step(DT).unwrap();
    }
}

#[test]
fn an_image_saved_outside_a_keyframe_carries_no_log_and_its_restore_seeds() {
    let mut pw = world();
    let image = pw.save_image().unwrap();
    run(&mut pw, 10);
    pw.restore_image(&image).unwrap();
    assert_eq!(pw.coupling_reseeds(), 1, "only keyframes carry the log: a plain image's restore seeds it, counted");
}

#[test]
fn a_transfer_restore_seeds_the_log_and_counts_it() {
    let mut pw = world();
    let t = pw.save_transfer().unwrap();
    run(&mut pw, N);
    pw.restore_transfer(&t).unwrap();
    assert_eq!(pw.coupling_reseeds(), 1, "a transfer carries no log: seeded, and counted");
}
