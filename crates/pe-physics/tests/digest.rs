//! Per-body digests (docs/spec/replica.md 5.1), and what restores a physics state exactly (6.2): the whole
//! canonical transfer does; rebuilding a world body by body from poses and velocities does not.

mod common;

use common::*;
use pe_physics::{ObjectId, PhysicsConfig, PhysicsWorld, digests_taken};

/// The pile, stepped with the scripted inputs up to `frames`.
fn pile_at(frames: u64) -> Game {
    let mut g = Game::pile(PhysicsConfig::engine());
    g.step_scripted(&scripted_inputs(), frames);
    g
}

#[test]
fn equal_worlds_have_equal_digests() {
    let a = pile_at(200);
    let b = pile_at(200);
    let da = a.pw.body_digests().unwrap();
    assert_eq!(da.len(), 257, "the ground and 256 pile bodies");
    assert_eq!(da, b.pw.body_digests().unwrap());
    // A world restored from a's transfer has a's digests too.
    let transfer = a.pw.save_transfer().unwrap();
    let c = PhysicsWorld::from_transfer(PhysicsConfig::engine(), &transfer, &a.pw.check_hash().unwrap()).unwrap();
    assert_eq!(da, c.body_digests().unwrap());
}

/// The digests of a few named bodies are theirs among all bodies': touching or alone, awake or asleep, static or not.
/// Only the named ones are hashed, and an id without a body gives none.
#[test]
fn named_bodies_digests_are_theirs_among_all() {
    let pile = pile_at(200).pw;
    let mut asleep = stack(3, [1, 2, 4]);
    let top = ObjectId::from_u128(4);
    for _ in 0..600 {
        asleep.step(1.0 / 72.0).unwrap();
    }
    assert!(!asleep.is_awake(top).unwrap(), "the case: a stack at rest");
    for pw in [pile, asleep] {
        let all = pw.body_digests().unwrap();
        for d in &all {
            let before = digests_taken();
            assert_eq!(pw.body_digests_of([d.0]).unwrap(), [*d]);
            assert_eq!(digests_taken() - before, 1);
        }
        let unknown = ObjectId::from_u128(u128::MAX);
        assert!(all.iter().all(|d| d.0 != unknown));
        assert_eq!(pw.body_digests_of([all[2].0, unknown, all[0].0]).unwrap(), [all[2], all[0]]);
        assert_eq!(pw.body_digests_of([unknown]).unwrap(), []);
    }
}

#[test]
fn one_changed_body_changes_its_own_digest_only() {
    let a = pile_at(200);
    let mut b = pile_at(200);
    // An awake body, so changing its velocity wakes no island.
    let k: ObjectId = *a.objects.iter().find(|&&id| a.pw.is_awake(id).unwrap()).expect("an awake body at frame 200");
    let (v, w) = b.pw.velocity(k).unwrap();
    b.pw.set_velocity(k, [f32::from_bits(v[0].to_bits() ^ 1), v[1], v[2]], w).unwrap();
    let (da, db) = (a.pw.body_digests().unwrap(), b.pw.body_digests().unwrap());
    let differing: Vec<ObjectId> = da.iter().zip(&db).filter(|(x, y)| x != y).map(|(x, _)| x.0).collect();
    assert_eq!(differing, vec![k], "one bit of one body's velocity shows in that body's digest alone");
    assert_ne!(a.pw.check_hash().unwrap(), b.pw.check_hash().unwrap(), "and in the full check hash");
}

/// The control behind replica.md 5.2 and 6.2, and @diverge-eng's test at the physics level: a world restored from
/// the whole transfer steps on exactly like the original for 600 frames; a fresh world given every body's exact
/// pose and velocities (all that patching rows can give) does not.
#[test]
fn transfer_import_is_exact_and_per_body_import_is_not() {
    let inputs = scripted_inputs();
    let mut a = pile_at(200);
    let transfer = a.pw.save_transfer().unwrap();
    let pw = PhysicsWorld::from_transfer(PhysicsConfig::engine(), &transfer, &a.pw.check_hash().unwrap()).unwrap();
    let mut b = Game { pw, objects: a.objects.clone(), frame: a.frame, claims: a.claims.clone(), seed: SEED };
    let (pw, objects) = pile_world(PhysicsConfig::engine(), 8, 4);
    let mut c = Game { pw, objects, frame: a.frame, claims: a.claims.clone(), seed: SEED };
    for &id in &a.objects {
        let (v, w) = a.pw.velocity(id).unwrap();
        c.pw.set_state(id, a.pw.pose(id).unwrap(), v, w).unwrap();
    }
    let mut per_body_differs_at = None;
    while a.frame < 800 {
        let f = a.frame;
        let now: Vec<Interaction> = inputs.iter().copied().filter(|i| i.frame == f).collect();
        a.advance(&now);
        b.advance(&now);
        c.advance(&now);
        let h = a.pw.box3d_hash().unwrap();
        assert_eq!(h, b.pw.box3d_hash().unwrap(), "transfer import, frame {f}");
        if f % 100 == 99 {
            assert_eq!(
                a.pw.check_hash().unwrap(),
                b.pw.check_hash().unwrap(),
                "transfer import, check hash, frame {f}"
            );
            assert_eq!(
                a.pw.body_digests().unwrap(),
                b.pw.body_digests().unwrap(),
                "transfer import, digests, frame {f}"
            );
        }
        if per_body_differs_at.is_none() && h != c.pw.box3d_hash().unwrap() {
            per_body_differs_at = Some(f);
        }
    }
    println!(
        "RESULT import: the transfer import stayed exact for 600 frames; the per-body import first differed at frame {per_body_differs_at:?}"
    );
    assert!(
        per_body_differs_at.is_some(),
        "the per-body import stayed equal for 600 frames: the control does not bite"
    );
}

/// A stack of three boxes on a static ground, its ids as given, settled.
fn stack(ground: u128, boxes: [u128; 3]) -> PhysicsWorld {
    use pe_physics::{BodyDesc, BodyKind, Geometry, ShapeDesc};
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let floor = BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [10.0, 1.0, 10.0] }));
    pw.add_body(ObjectId::from_u128(ground), &floor).unwrap();
    for (i, id) in boxes.into_iter().enumerate() {
        let desc = BodyDesc::new(BodyKind::Dynamic, [0.0, 0.5 + 1.0 * i as f64, 0.0])
            .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.5, 0.5, 0.5] }).with_density(1.0));
        pw.add_body(ObjectId::from_u128(id), &desc).unwrap();
    }
    for _ in 0..60 {
        pw.step(1.0 / 72.0).unwrap();
    }
    pw
}

/// Each touching pair is covered by exactly one body's digest, whichever side has the higher id, and a static body's
/// digest covers none: its contacts go into the other body's (re-solve step 4: a static's digest never sums the
/// groups resting on it).
#[test]
fn each_contact_is_covered_once_and_never_by_a_static_body() {
    for (ground, boxes) in [(1, [2, 3, 4]), (100, [2, 3, 4]), (3, [1, 2, 4])] {
        let pw = stack(ground, boxes);
        let (covered, all) = pw.digest_coverage();
        assert_eq!(all.len(), 3, "ground {ground}: the ground and the boxes touch in a column: {all:?}");
        let mut once: Vec<(ObjectId, ObjectId)> = covered.iter().map(|&(a, b)| (a.min(b), a.max(b))).collect();
        once.sort_unstable();
        assert_eq!(once, all, "ground {ground}: every touching pair covered exactly once");
        let g = ObjectId::from_u128(ground);
        assert!(covered.iter().all(|&(by, _)| by != g), "ground {ground}: a static covers no contact: {covered:?}");
    }
    let pile = pile_at(200);
    let (covered, all) = pile.pw.digest_coverage();
    let mut once: Vec<(ObjectId, ObjectId)> = covered.iter().map(|&(a, b)| (a.min(b), a.max(b))).collect();
    once.sort_unstable();
    assert_eq!(once, all, "the pile: every touching pair covered exactly once");
}
