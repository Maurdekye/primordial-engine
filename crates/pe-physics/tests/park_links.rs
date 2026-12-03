//! The step mask's would-links and closure rules (re-solve step 4, L4's form (ii); box3d-fork park.rs, pe-physics
//! mask.rs). A parked shape is hidden, so the masked world makes no pair with it; the ghost tree reports each link the
//! unmasked world would have made instead (a broad-phase pair either way, a swept candidate, a mover's read), and L4
//! treats each as a joiner. A keep set must be closed (no contact, joint, island or sleeping set crosses it), and so
//! must the bodies `unpark_bodies` puts back. Under the canonical rules.
//!
//! Run: cargo test -p pe-physics --release --test park_links

mod common;

use common::DT;
use pe_physics::{
    BodyDesc, BodyKind, Geometry, InPlace, Keyframe, MoverInput, ObjectId, PLAYER, PhysicsConfig, PhysicsWorld,
    ReachRestore, ShapeDesc, WouldKind,
};

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

const BALL: u128 = 1;
const PLAYER_ID: u128 = 2;
/// The pile's boxes: 10, 11, 12, 13.
const PILE: [u128; 4] = [10, 11, 12, 13];

fn pile() -> Vec<ObjectId> {
    PILE.iter().map(|&n| oid(n)).collect()
}

/// A floor (top at y = 0), a pile of four 0.5 m boxes at x = 0, and a 0.2 m ball resting at x = -4.
fn world(bullet: bool) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let floor = BodyDesc::new(BodyKind::Static, [0.0, -0.5, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [30.0, 0.5, 30.0] }));
    pw.add_body(oid(100), &floor).unwrap();
    for (k, &n) in PILE.iter().enumerate() {
        let desc = BodyDesc::new(BodyKind::Dynamic, [0.0, 0.25 + 0.5 * k as f64, 0.0])
            .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.25; 3] }).with_density(1.0));
        pw.add_body(oid(n), &desc).unwrap();
    }
    let mut ball = BodyDesc::new(BodyKind::Dynamic, [-4.0, 0.2, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.2 }).with_density(1.0));
    ball.bullet = bullet;
    pw.add_body(oid(BALL), &ball).unwrap();
    pw.set_canonical_rules(true);
    pw
}

/// Whether `id` has a pair (touching or not) with a pile box: its group holds one.
fn meets_pile(pw: &PhysicsWorld, id: ObjectId) -> bool {
    pw.group_of(&[id], false).unwrap().0.iter().any(|m| PILE.contains(&m.to_u128()))
}

/// A late entry at frame 100: the ball sent at the pile at `speed` m/s.
fn late(pw: &mut PhysicsWorld, f: u64, speed: f32) {
    if f == 100 {
        pw.set_velocity(oid(BALL), [speed, 0.0, 0.0], [0.0; 3]).unwrap();
    }
}

/// The ball, sent into the resting pile by a late entry, is replayed in place from K = 90 with the pile parked. The
/// ghost check reports the pile at the very frame the unmasked replay's ball first pairs with it; the replay then
/// takes the pile as a joiner (unparked, the grown reach rewound to K) and ends equal to the whole replay.
#[test]
fn a_reached_body_driven_into_a_parked_pile_is_reported_when_the_pair_would_begin() {
    let mut pw = world(false);
    for _ in 0..90 {
        pw.step(DT).unwrap();
    }
    let key = pw.save_image().unwrap();
    let grouped = Keyframe::Grouped(pw.save_grouped(None).unwrap().0);
    for _ in 90..180 {
        pw.step(DT).unwrap();
    }
    let live = pw.save_image().unwrap();

    // The whole replay, and the frame its ball first pairs with the pile.
    pw.restore_image(&key).unwrap();
    let mut first_pair = None;
    for f in 90..180 {
        late(&mut pw, f, 10.0);
        pw.step(DT).unwrap();
        if first_pair.is_none() && meets_pile(&pw, oid(BALL)) {
            first_pair = Some(f);
            // A broad-phase pair, not yet touching (fat boxes overlap, no manifold): the would-link must fire on the
            // pair itself, or a non-touching contact could cross the reach unreported (@vdw-physics's case 2).
            let touching = pw.group_of(&[oid(BALL)], true).unwrap().0;
            assert!(!touching.iter().any(|m| PILE.contains(&m.to_u128())), "frame {f}: the first pair isn't touching");
        }
    }
    let first_pair = first_pair.expect("the ball reaches the pile");
    let full = (pw.physics_hash().unwrap(), pw.group_digests().unwrap());

    // In place: the ball alone, the pile parked.
    pw.restore_image(&live).unwrap();
    let InPlace::Restored { reach, parked, .. } = pw.restore_in_place(&grouped, &[oid(BALL)], 1.0).unwrap() else {
        panic!("the ball's reach restores");
    };
    assert_eq!((reach, parked), (vec![oid(BALL)], PILE.len()), "the pile parked");
    let mut first_link = None;
    for f in 90..180 {
        late(&mut pw, f, 10.0);
        pw.step(DT).unwrap();
        let links = pw.take_would_links();
        assert!(!meets_pile(&pw, oid(BALL)), "frame {f}: the masked world makes no pair with the pile");
        if !links.is_empty() {
            assert!(
                links
                    .iter()
                    .all(|l| l.kept == oid(BALL) && PILE.contains(&l.parked.to_u128()) && l.kind == WouldKind::Pair),
                "frame {f}: {links:?}"
            );
            first_link = Some(f);
            break;
        }
    }
    assert_eq!(first_link, Some(first_pair), "reported at the frame the pair would have begun");

    // The pile joins: unparked, and the grown reach rewound to K.
    assert_eq!(pw.unpark_bodies(&pile()).unwrap(), PILE.len());
    assert_eq!(pw.parked(), Some(0));
    let grown: Vec<ObjectId> = [oid(BALL)].into_iter().chain(pile()).collect();
    let restored = pw.restore_reach(&grouped, &grown, 1.0).unwrap();
    assert!(matches!(restored, ReachRestore::Restored { .. }), "{restored:?}");
    for f in 90..180 {
        late(&mut pw, f, 10.0);
        pw.step(DT).unwrap();
    }
    pw.unpark().unwrap();
    assert_eq!(pw.group_digests().unwrap(), full.1, "the groups");
    assert_eq!(pw.physics_hash().unwrap(), full.0, "the hash");
}

/// The check is symmetric: a parked box whose ghost is moved (L4 feeds the replaced history's boxes) onto the resting
/// kept ball is reported at the next step, as the unmasked world would pair them when the box's proxy moved.
#[test]
fn a_ghost_moved_onto_a_resting_kept_body_is_reported() {
    let mut pw = world(false);
    for _ in 0..90 {
        pw.step(DT).unwrap();
    }
    assert_eq!(pw.park_except(&[oid(BALL)]).unwrap(), PILE.len());
    pw.step(DT).unwrap();
    assert!(pw.take_would_links().is_empty(), "nothing meets while the ghosts rest");
    pw.set_parked_shape_bounds(oid(PILE[0]), 1, [-4.3, -0.1, -0.3], [-3.7, 0.5, 0.3]).unwrap();
    assert!(pw.set_parked_shape_bounds(oid(BALL), 1, [0.0; 3], [1.0; 3]).is_err(), "a kept body has no ghost");
    pw.step(DT).unwrap();
    let links = pw.take_would_links();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!((links[0].kept, links[0].parked, links[0].kind), (oid(BALL), oid(PILE[0]), WouldKind::Pair));
    pw.step(DT).unwrap();
    assert!(pw.take_would_links().is_empty(), "reported once, at the move");
    pw.unpark().unwrap();
}

/// A fast bullet's swept search meets the parked pile: reported as a swept would-link.
#[test]
fn a_bullet_s_swept_search_reports_a_parked_pile() {
    let mut pw = world(true);
    for _ in 0..90 {
        pw.step(DT).unwrap();
    }
    assert_eq!(pw.park_except(&[oid(BALL)]).unwrap(), PILE.len());
    pw.set_velocity(oid(BALL), [120.0, 0.0, 0.0], [0.0; 3]).unwrap();
    let mut swept = false;
    for _ in 0..10 {
        pw.step(DT).unwrap();
        swept |= pw.take_would_links().iter().any(|l| l.kind == WouldKind::Swept && l.kept == oid(BALL));
    }
    assert!(swept, "the bullet's path met the parked pile");
    pw.unpark().unwrap();
}

/// A player walking at the parked pile: its move's reads meet the ghosts, reported as mover would-links.
#[test]
fn a_player_s_move_reports_a_parked_pile() {
    let mut pw = world(false);
    pw.add_player(oid(PLAYER_ID), [-2.0, 0.0, 2.0], &PLAYER).unwrap();
    for _ in 0..90 {
        pw.step(DT).unwrap();
    }
    assert_eq!(pw.park_except(&[oid(BALL), oid(PLAYER_ID)]).unwrap(), PILE.len());
    let walk = MoverInput { walk: [3.0, -3.0], ..MoverInput::default() };
    let mut mover = None;
    for f in 0..60 {
        pw.move_player(oid(PLAYER_ID), &walk, &[], &PLAYER, DT).unwrap();
        pw.step(DT).unwrap();
        let links = pw.take_would_links();
        if let Some(l) = links.iter().find(|l| l.kind == WouldKind::Mover) {
            assert_eq!(l.kept, oid(PLAYER_ID));
            assert!(PILE.contains(&l.parked.to_u128()));
            mover = Some(f);
            break;
        }
    }
    assert!(mover.is_some(), "the player's move met the parked pile");
    pw.unpark().unwrap();
}

/// Two balls resting 0.1 m apart share a non-touching pair (their fat boxes overlap) but no island.
fn pair_world() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let floor = BodyDesc::new(BodyKind::Static, [0.0, -0.5, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [30.0, 0.5, 30.0] }));
    pw.add_body(oid(100), &floor).unwrap();
    for (n, x) in [(20u128, 0.0), (21, 0.7), (22, 10.0)] {
        let desc = BodyDesc::new(BodyKind::Dynamic, [x, 0.3, 0.0])
            .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.3 }).with_density(1.0));
        pw.add_body(oid(n), &desc).unwrap();
    }
    pw.set_canonical_rules(true);
    for _ in 0..90 {
        pw.step(DT).unwrap();
    }
    assert!(pw.group_of(&[oid(20)], false).unwrap().0.contains(&oid(21)), "the two balls share a pair");
    assert!(!pw.group_of(&[oid(20)], true).unwrap().0.contains(&oid(21)), "a pair that doesn't touch");
    pw
}

/// A keep set a contact crosses is refused, in release too (@vdw-physics's probe: a kept ball with a pair to a parked
/// one would step it, and wake its set mid-step on touching); with both kept, it parks.
#[test]
fn a_keep_set_a_pair_crosses_is_refused() {
    let mut pw = pair_world();
    let before = pw.physics_hash().unwrap();
    assert!(pw.park_except(&[oid(20)]).is_err(), "the pair crosses the keep set");
    assert_eq!(pw.parked(), None);
    assert_eq!(pw.physics_hash().unwrap(), before, "nothing moved");
    assert_eq!(pw.park_except(&[oid(20), oid(21)]).unwrap(), 1, "both kept: only the far ball parks");
    pw.unpark().unwrap();
    assert_eq!(pw.physics_hash().unwrap(), before);
}

/// A keep set holding part of a sleeping set (a resting stack, one island) is refused.
#[test]
fn a_keep_set_splitting_a_sleeping_set_is_refused() {
    let mut pw = world(false);
    for _ in 0..240 {
        pw.step(DT).unwrap();
    }
    assert!(!pw.is_awake(oid(PILE[0])).unwrap(), "the pile sleeps");
    let before = pw.physics_hash().unwrap();
    assert!(pw.park_except(&[oid(BALL), oid(PILE[0])]).is_err(), "half the sleeping pile is refused");
    assert_eq!(pw.parked(), None);
    assert_eq!(pw.physics_hash().unwrap(), before);
}

/// unpark_bodies puts back only a set closed against what stays parked: a ball with a pair to a ball that stays parked
/// is refused, and the two together are put back.
#[test]
fn unpark_bodies_refuses_a_body_with_a_pair_to_one_that_stays_parked() {
    let mut pw = pair_world();
    assert_eq!(pw.park_except(&[oid(22)]).unwrap(), 2);
    assert!(pw.unpark_bodies(&[oid(20)]).is_err(), "its pair to 21 crosses");
    assert_eq!(pw.parked(), Some(2), "nothing put back");
    assert_eq!(pw.unpark_bodies(&[oid(20), oid(21)]).unwrap(), 2);
    assert_eq!(pw.parked(), Some(0));
    pw.unpark().unwrap();
}

/// Two kinematic bodies never pair (the pair update pairs the dynamic tree with the others), so a parked kinematic's
/// ghost moved onto a kept kinematic reports nothing: no needless join.
#[test]
fn two_kinematics_make_no_would_link() {
    let mut pw = world(false);
    for (n, x) in [(30u128, -8.0), (31, 8.0)] {
        let desc = BodyDesc::new(BodyKind::Kinematic, [x, 1.0, 0.0])
            .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.1 }));
        pw.add_body(oid(n), &desc).unwrap();
    }
    for _ in 0..90 {
        pw.step(DT).unwrap();
    }
    pw.park_except(&[oid(BALL), oid(30)]).unwrap();
    pw.set_parked_shape_bounds(oid(31), 1, [-8.2, 0.8, -0.2], [-7.8, 1.2, 0.2]).unwrap();
    pw.step(DT).unwrap();
    assert!(pw.take_would_links().is_empty(), "a kinematic pair is no link");
    pw.set_parked_shape_bounds(oid(PILE[0]), 1, [-8.2, 0.8, -0.2], [-7.8, 1.2, 0.2]).unwrap();
    pw.step(DT).unwrap();
    let links = pw.take_would_links();
    assert_eq!(links.len(), 1, "a dynamic box's ghost on the kinematic is: {links:?}");
    pw.unpark().unwrap();
}
