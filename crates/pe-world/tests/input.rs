//! Inputs (world-model.md 8.1): hand packs, grabs, claims and cooldowns, releases and pushes, with the tests the
//! coordinator's rulings ask for.

use bytes::Bytes;
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Note, Outcome, Reason, SignedEntry};
use pe_sim::Transform;
use pe_world::components::{Collider, DEFAULT_STRENGTH, Hand, RigidBody, hand_mode, shape_kind};
use pe_world::input::{MAX_POSES, frames};
use pe_world::{BlobStore, Footprint, HandPose, Input, InputSettings, PutBack, Read, World, input_phase, perm};

const ID: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn at(x: f64, y: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, 0.0])).unwrap()
}

fn pose(x: f64, engaged: bool) -> HandPose {
    HandPose { pos: at(x, 0.0), rot: ID, grip: 0.5, engaged, fingers: None }
}

const HAND_A: u128 = 1;
const HAND_B: u128 = 2;
/// A tray (a root body at x = 0.5) with a cup on it (its own body), and a ball far away.
const TRAY: u128 = 10;
const CUP: u128 = 11;
const FAR: u128 = 12;

struct Fx {
    a: EntryBuilder,
    b: EntryBuilder,
    ka: MemberKey,
    kb: MemberKey,
    w: World,
}

fn sphere(r: f32) -> Collider {
    Collider { kind: shape_kind::SPHERE, size: [r, 0.0, 0.0], ..Collider::default() }
}

fn fx() -> Fx {
    let keys = TestKeys::new(1, 3);
    let (ka, kb) = (keys.key(0), keys.key(1));
    let mut w = World::new(1, BlobStore::default());
    w.set_member(ka, perm::EDITOR);
    w.set_member(kb, perm::EDITOR);
    for (id, owner) in [(HAND_A, ka), (HAND_B, kb)] {
        w.create(oid(id), None, owner, pe_world::GENESIS).unwrap();
        w.insert(oid(id), Transform::at(at(0.5, 0.0))).unwrap();
        w.insert(oid(id), Hand { owner, ..Hand::default() }).unwrap();
    }
    w.create(oid(TRAY), None, ka, pe_world::GENESIS).unwrap();
    w.insert(oid(TRAY), Transform::at(at(0.5, 0.0))).unwrap();
    w.create(oid(CUP), Some(oid(TRAY)), ka, pe_world::GENESIS).unwrap();
    w.insert(oid(CUP), Transform::local([0.0, 0.1, 0.0])).unwrap();
    w.create(oid(FAR), None, ka, pe_world::GENESIS).unwrap();
    w.insert(oid(FAR), Transform::at(at(10.0, 0.0))).unwrap();
    for id in [TRAY, CUP, FAR] {
        w.insert(oid(id), RigidBody::STATIC_DEFAULT).unwrap();
        w.insert(oid(id), sphere(0.1)).unwrap();
    }
    Fx { a: EntryBuilder::new(&keys, 0), b: EntryBuilder::new(&keys, 1), ka, kb, w }
}

fn entry(b: &mut EntryBuilder, i: &Input) -> SignedEntry {
    b.next(Class::Input, Frame(0), Bytes::from(i.encode()))
}

fn input(w: &mut World, f: u64, b: &mut EntryBuilder, i: Input) -> (Outcome, Footprint) {
    let e = entry(b, &i);
    w.apply_input(Frame(f), &e)
}

fn ok(o: &(Outcome, Footprint)) {
    assert!(matches!(o.0, Outcome::Applied { .. }), "refused: {:?}", o.0);
}

fn refused(o: &(Outcome, Footprint)) -> Reason {
    match &o.0 {
        Outcome::Refused { reason, .. } => reason.clone(),
        a => panic!("applied: {a:?}"),
    }
}

fn grab(object: u128, hand: u128) -> Input {
    Input::Grab { object: oid(object), hand: Some(oid(hand)) }
}

fn hand(h: u128, poses: Vec<HandPose>, hold: u8) -> Input {
    Input::Hand { hand: oid(h), poses, hold }
}

/// Ends frames `from .. to`, as the replica does: `end_frame(f)`, then the frame becomes `f + 1`.
fn run(w: &mut World, from: u64, to: u64) {
    for f in from..to {
        w.end_frame(Frame(f));
        w.set_frame(Frame(f + 1));
    }
}

fn target(w: &World, h: u128) -> Pos {
    w.store().world_transform(oid(h)).unwrap().pos
}

#[test]
fn the_codec_is_strict_and_round_trips() {
    let all = [
        hand(HAND_A, vec![pose(1.0, true), pose(2.0, false)], 3),
        Input::Push { object: oid(TRAY), impulse: [1.0, -2.0, 0.5], at: Some(at(0.5, 0.1)) },
        Input::Push { object: oid(TRAY), impulse: [0.0; 3], at: None },
        grab(TRAY, HAND_A),
        Input::Grab { object: oid(TRAY), hand: None },
        Input::Release { object: oid(CUP) },
        Input::Throw { object: oid(CUP), linear: [3.0, -0.5, 7.25], angular: [0.0, 12.0, -1.5] },
        Input::HandMode { hand: oid(HAND_A), mode: hand_mode::WITHIN_REACH },
        Input::HandMode { hand: oid(HAND_A), mode: hand_mode::CLOSED_HAND },
        Input::Clear { maker: pe_core::MemberKey([7; 32]) },
        Input::Calls(pe_world::called::Calls {
            by: pe_core::EntryRef(pe_core::Hash([3; 32])),
            cells: vec![pe_core::coords::CellKey { level: -5, c: [1, 0, -2] }],
            ids: vec![pe_core::ObjectId::from_u128(1 << 100), pe_core::ObjectId::from_u128(1 << 101)],
        }),
    ];
    for i in &all {
        let b = i.encode();
        assert_eq!(Input::decode(&b).as_ref(), Some(i));
        let mut longer = b.clone();
        longer.push(0);
        assert_eq!(Input::decode(&longer), None, "trailing bytes");
        assert_eq!(Input::decode(&b[..b.len() - 1]), None, "truncated");
    }
    assert_eq!(Input::decode(&[6]), None, "unknown tag");
    let mut mode = Input::HandMode { hand: oid(HAND_A), mode: hand_mode::WITHIN_REACH }.encode();
    *mode.last_mut().unwrap() = hand_mode::MAX + 1;
    assert_eq!(Input::decode(&mode), None, "a mode past the last");
    let mut flag = Input::Grab { object: oid(TRAY), hand: None }.encode();
    *flag.last_mut().unwrap() = 2;
    assert_eq!(Input::decode(&flag), None, "a flag of 2");
    assert_eq!(Input::decode(&hand(HAND_A, vec![], 0).encode()), None, "no poses");
    assert_eq!(Input::decode(&hand(HAND_A, vec![pose(0.0, true); MAX_POSES + 1], 0).encode()), None);
    assert!(Input::decode(&hand(HAND_A, vec![pose(0.0, true); MAX_POSES], 0).encode()).is_some());
    assert_eq!(Input::decode(&Input::Release { object: ObjectId::NONE }.encode()), None, "a zero id");
}

#[test]
fn settings_convert_exactly_and_are_bounded() {
    assert_eq!((frames(500, 60), frames(166, 60)), (30, 10), "pe-session's CLAIM_FRAMES and CLAIM_COOLDOWN");
    assert_eq!((frames(166, 90), frames(166, 72), frames(0, 60)), (15, 12, 0));
    let mut w = fx().w;
    assert_eq!(w.input_settings(), InputSettings::default());
    for bad in [
        InputSettings { claim_ms: 99, ..InputSettings::default() },
        InputSettings { claim_ms: 5_001, ..InputSettings::default() },
        InputSettings { cooldown_ms: 2_001, ..InputSettings::default() },
        InputSettings { push_budget: 1_000_001, ..InputSettings::default() },
    ] {
        assert!(w.set_input_settings(bad).is_err());
    }
    assert_eq!(w.input_settings(), InputSettings::default(), "a refused setting changes nothing");
    assert!(w.set_input_settings(InputSettings { push_budget: 0, cooldown_ms: 0, ..InputSettings::default() }).is_ok());
}

#[test]
fn a_hand_input_writes_its_target_and_row_and_only_its_owner_may_send_it() {
    let mut f = fx();
    let r = input(&mut f.w, 5, &mut f.b, hand(HAND_A, vec![pose(1.0, true)], 0));
    assert_eq!(refused(&r), Reason::NotYourHand);
    let r = input(&mut f.w, 5, &mut f.a, hand(TRAY, vec![pose(1.0, true)], 0));
    assert_eq!(refused(&r), Reason::NotYourHand, "no Hand row");
    let bare = oid(4);
    f.w.create(bare, None, f.ka, pe_world::GENESIS).unwrap();
    f.w.insert(bare, Hand { owner: f.ka, ..Hand::default() }).unwrap();
    let root = f.w.root();
    let r = input(&mut f.w, 5, &mut f.a, hand(4, vec![pose(1.0, true)], 0));
    assert_eq!(refused(&r), Reason::Invalid { field: None }, "a hand with no Transform");
    assert_eq!(f.w.root(), root, "and nothing changed");
    let r = input(&mut f.w, 5, &mut f.a, hand(99, vec![pose(1.0, true)], 0));
    assert_eq!(refused(&r), Reason::Unknown(oid(99)));
    for bad in [
        HandPose { rot: [0.0, 0.0, 0.0, 1.01], ..pose(1.0, true) },
        HandPose { rot: [f32::NAN, 0.0, 0.0, 1.0], ..pose(1.0, true) },
        HandPose { grip: 1.5, ..pose(1.0, true) },
        HandPose { grip: f32::NAN, ..pose(1.0, true) },
    ] {
        let r = input(&mut f.w, 5, &mut f.a, hand(HAND_A, vec![pose(1.0, true), bad], 0));
        assert_eq!(refused(&r), Reason::Invalid { field: None }, "{bad:?}");
    }
    let root = f.w.root();
    let r = input(&mut f.w, 5, &mut f.a, hand(HAND_A, vec![pose(1.0, true), pose(2.0, false)], 3));
    ok(&r);
    assert_eq!(r.1.hands, [oid(HAND_A)]);
    assert_ne!(f.w.root(), root);
    assert_eq!(target(&f.w, HAND_A), at(1.0, 0.0), "pose 0 at the stamp frame");
    let h = *f.w.store().get::<Hand>(oid(HAND_A)).unwrap();
    assert_eq!((h.stamp, h.span, h.has_prev, h.engaged, h.grip), (5, 5, 0, 1, 0.5), "span covers 2 poses + hold 3");
    // A slightly off-unit rotation is accepted and stored normalized.
    let q = [0.0, 0.0, 0.0, 1.0005];
    ok(&input(&mut f.w, 6, &mut f.a, hand(HAND_A, vec![HandPose { rot: q, ..pose(1.0, true) }], 0)));
    assert_eq!(f.w.store().world_transform(oid(HAND_A)).unwrap().rot, ID);
    let h = *f.w.store().get::<Hand>(oid(HAND_A)).unwrap();
    assert_eq!((h.stamp, h.span, h.prev_stamp, h.prev_span, h.has_prev), (6, 1, 5, 5, 1));
}

#[test]
fn a_pack_writes_each_pose_at_its_frame_holds_the_last_and_a_later_input_replaces_it() {
    let mut f = fx();
    let poses = vec![pose(1.0, true), pose(2.0, true), pose(3.0, false)];
    ok(&input(&mut f.w, 10, &mut f.a, hand(HAND_A, poses, 2)));
    assert_eq!(f.w.hand_pack(oid(HAND_A)).map(|(s, p, h)| (s, p.len(), h)), Some((Frame(10), 3, 2)));
    run(&mut f.w, 10, 11);
    assert_eq!(target(&f.w, HAND_A), at(2.0, 0.0), "pose 1 at frame 11");
    run(&mut f.w, 11, 12);
    assert_eq!(target(&f.w, HAND_A), at(3.0, 0.0), "pose 2 at frame 12");
    let h = *f.w.store().get::<Hand>(oid(HAND_A)).unwrap();
    assert_eq!((h.engaged, h.stamp, h.span), (0, 10, 5), "engaged as the pose says; the stamp and span stay");
    run(&mut f.w, 12, 14);
    assert!(f.w.hand_pack(oid(HAND_A)).is_some(), "the last pose holds through frame 14, the pack still pending");
    run(&mut f.w, 14, 15);
    assert!(f.w.hand_pack(oid(HAND_A)).is_none(), "past its coverage the pack is dropped");
    assert_eq!(target(&f.w, HAND_A), at(3.0, 0.0), "and the hand keeps its last pose");

    // A later input replaces the pack from its own stamp.
    ok(&input(&mut f.w, 20, &mut f.a, hand(HAND_A, vec![pose(4.0, true), pose(5.0, true), pose(6.0, true)], 0)));
    run(&mut f.w, 20, 21);
    ok(&input(&mut f.w, 21, &mut f.a, hand(HAND_A, vec![pose(7.0, true), pose(8.0, true)], 0)));
    run(&mut f.w, 21, 22);
    assert_eq!(target(&f.w, HAND_A), at(8.0, 0.0), "the replacing pack's pose 1, not the old pack's pose 2");
}

#[test]
fn grabbing_a_held_objects_ancestor_is_refused_and_its_child_allowed_in_both_orders() {
    // B holds the cup; A grabs the tray under it: refused, naming B.
    let mut f = fx();
    ok(&input(&mut f.w, 1, &mut f.b, grab(CUP, HAND_B)));
    assert_eq!(refused(&input(&mut f.w, 1, &mut f.a, grab(TRAY, HAND_A))), Reason::Held { by: f.kb });
    // A holds the tray; B takes the cup off it: allowed (a cup off a carried tray).
    let mut f = fx();
    ok(&input(&mut f.w, 1, &mut f.a, grab(TRAY, HAND_A)));
    ok(&input(&mut f.w, 1, &mut f.b, grab(CUP, HAND_B)));
    let claims: Vec<_> = f.w.claims().map(|(o, c)| (o, c.member, c.hand)).collect();
    assert_eq!(claims, [(oid(TRAY), f.ka, oid(HAND_A)), (oid(CUP), f.kb, oid(HAND_B))]);
    // The tray's holder still renews, by grab and by an engaged hand input, while B holds the cup.
    ok(&input(&mut f.w, 5, &mut f.a, grab(TRAY, HAND_A)));
    ok(&input(&mut f.w, 6, &mut f.a, hand(HAND_A, vec![pose(0.0, true)], 0)));
    let tray = f.w.claims().find(|(o, _)| *o == oid(TRAY)).unwrap().1;
    assert_eq!((tray.since, tray.until), (Frame(1), Frame(6 + 30)));
}

#[test]
fn a_renewal_that_moves_the_claim_to_another_hand_checks_that_hands_reach() {
    let mut f = fx();
    let second = oid(3);
    f.w.create(second, None, f.ka, pe_world::GENESIS).unwrap();
    f.w.insert(second, Transform::at(at(5.0, 0.0))).unwrap();
    f.w.insert(second, Hand { owner: f.ka, ..Hand::default() }).unwrap();
    ok(&input(&mut f.w, 1, &mut f.a, grab(TRAY, HAND_A)));
    assert_eq!(refused(&input(&mut f.w, 2, &mut f.a, grab(TRAY, 3))), Reason::OutOfReach);
    let c = f.w.claims().next().unwrap().1;
    assert_eq!((c.hand, c.until), (oid(HAND_A), Frame(31)), "a refused renewal changes nothing");
    ok(&input(&mut f.w, 2, &mut f.a, hand(3, vec![pose(0.5, true)], 0)));
    ok(&input(&mut f.w, 3, &mut f.a, grab(TRAY, 3)));
    let c = f.w.claims().next().unwrap().1;
    assert_eq!((c.hand, c.since, c.until), (second, Frame(1), Frame(33)));
}

#[test]
fn of_two_grabs_of_one_object_in_a_frame_the_first_in_order_wins() {
    let mut f = fx();
    ok(&input(&mut f.w, 3, &mut f.a, grab(TRAY, HAND_A)));
    assert_eq!(refused(&input(&mut f.w, 3, &mut f.b, grab(TRAY, HAND_B))), Reason::Held { by: f.ka });
    let mut f = fx();
    ok(&input(&mut f.w, 3, &mut f.b, grab(TRAY, HAND_B)));
    assert_eq!(refused(&input(&mut f.w, 3, &mut f.a, grab(TRAY, HAND_A))), Reason::Held { by: f.kb });
}

#[test]
fn a_grab_needs_the_authors_hand_a_body_and_reach() {
    let mut f = fx();
    assert_eq!(refused(&input(&mut f.w, 1, &mut f.a, grab(TRAY, HAND_B))), Reason::NotYourHand);
    assert_eq!(refused(&input(&mut f.w, 1, &mut f.a, grab(FAR, HAND_A))), Reason::OutOfReach);
    assert_eq!(refused(&input(&mut f.w, 1, &mut f.a, grab(HAND_B, HAND_A))), Reason::Invalid { field: None });
    // Reach is the hand's 0.1 m plus 0.05 m slack plus the object's 0.1 m radius, from the hand's target.
    ok(&input(&mut f.w, 1, &mut f.a, hand(HAND_A, vec![pose(9.76, true)], 0)));
    ok(&input(&mut f.w, 1, &mut f.a, grab(FAR, HAND_A)));
    ok(&input(&mut f.w, 1, &mut f.b, hand(HAND_B, vec![pose(0.24, true)], 0)));
    assert_eq!(refused(&input(&mut f.w, 1, &mut f.b, grab(TRAY, HAND_B))), Reason::OutOfReach);
    // An agent's grab has no hand and no reach check.
    ok(&input(&mut f.w, 1, &mut f.b, Input::Grab { object: oid(TRAY), hand: None }));
    assert_eq!(f.w.claims().find(|(o, _)| *o == oid(TRAY)).unwrap().1.hand, ObjectId::NONE);
}

#[test]
fn implicit_renewal_survives_one_void_renewal() {
    let mut f = fx();
    ok(&input(&mut f.w, 0, &mut f.a, grab(TRAY, HAND_A)));
    run(&mut f.w, 0, 10);
    // A void renewal (refused: a bad grip) renews nothing...
    let bad = HandPose { grip: 2.0, ..pose(0.0, true) };
    assert!(matches!(input(&mut f.w, 10, &mut f.a, hand(HAND_A, vec![bad], 0)).0, Outcome::Refused { .. }));
    run(&mut f.w, 10, 20);
    // ...and a good one within the claim keeps the grip.
    ok(&input(&mut f.w, 20, &mut f.a, hand(HAND_A, vec![pose(0.0, true)], 0)));
    run(&mut f.w, 20, 49);
    assert_eq!(f.w.claims().count(), 1, "renewed to frame 50");
    // A disengaged input does not renew.
    ok(&input(&mut f.w, 49, &mut f.a, hand(HAND_A, vec![pose(0.0, false)], 0)));
    run(&mut f.w, 49, 50);
    assert_eq!(f.w.claims().count(), 0, "expired at frame 50");
    assert_eq!(f.w.cooldown(f.ka, oid(TRAY)), Some(Frame(60)));
}

#[test]
fn a_disconnected_holders_claim_expires_and_frees_the_subtree_whatever_its_pack_holds() {
    let mut f = fx();
    ok(&input(&mut f.w, 0, &mut f.a, grab(CUP, HAND_A)));
    // A long hold, engaged: written by end_frame every frame, but those poses never renew.
    ok(&input(&mut f.w, 0, &mut f.a, hand(HAND_A, vec![pose(0.5, true)], 255)));
    run(&mut f.w, 0, 29);
    assert_eq!(refused(&input(&mut f.w, 29, &mut f.b, grab(TRAY, HAND_B))), Reason::Held { by: f.ka });
    run(&mut f.w, 29, 30);
    assert_eq!(f.w.claims().count(), 0, "expired at 30");
    ok(&input(&mut f.w, 30, &mut f.b, grab(TRAY, HAND_B)));
    // A's cooldown on the cup runs to frame 40 (10 frames); a release by B frees the tray at once, with no cooldown.
    assert_eq!(f.w.cooldown(f.ka, oid(CUP)), Some(Frame(40)));
    assert_eq!(refused(&input(&mut f.w, 31, &mut f.a, grab(CUP, HAND_A))), Reason::Cooldown { until: Frame(40) });
    run(&mut f.w, 30, 40);
    assert_eq!(f.w.cooldown(f.ka, oid(CUP)), None, "cooldowns end");
    ok(&input(&mut f.w, 40, &mut f.b, Input::Release { object: oid(TRAY) }));
    assert_eq!(f.w.cooldown(f.kb, oid(TRAY)), None);
    ok(&input(&mut f.w, 40, &mut f.a, grab(TRAY, HAND_A)));
}

#[test]
fn a_release_without_a_claim_notes_no_effect() {
    let mut f = fx();
    ok(&input(&mut f.w, 1, &mut f.a, grab(TRAY, HAND_A)));
    let r = input(&mut f.w, 1, &mut f.b, Input::Release { object: oid(TRAY) });
    assert!(matches!(&r.0, Outcome::Applied { notes, .. } if notes == &[Note::NoEffect { op: 0 }]));
    assert_eq!(f.w.claims().count(), 1, "B cannot release A's claim");
}

/// A throw (8.1): the holder's ends the claim as a release does and hands its velocity to the physics; anyone else's
/// changes nothing and notes `NoEffect`; a non-finite value refuses it and the claim stays.
#[test]
fn only_the_holders_throw_ends_the_claim_and_reaches_the_physics() {
    let mut f = fx();
    ok(&input(&mut f.w, 1, &mut f.a, grab(TRAY, HAND_A)));
    let throw = |linear, angular| Input::Throw { object: oid(TRAY), linear, angular };
    let r = input(&mut f.w, 2, &mut f.b, throw([4.0, 0.0, 0.0], [0.0; 3]));
    assert!(matches!(&r.0, Outcome::Applied { notes, .. } if notes == &[Note::NoEffect { op: 0 }]));
    assert!(r.1.throws.is_empty(), "a non-holder's throw has no effect");
    for bad in [[f32::NAN, 0.0, 0.0], [0.0, f32::INFINITY, 0.0]] {
        assert_eq!(refused(&input(&mut f.w, 2, &mut f.a, throw(bad, [0.0; 3]))), Reason::Invalid { field: None });
        assert_eq!(refused(&input(&mut f.w, 2, &mut f.a, throw([0.0; 3], bad))), Reason::Invalid { field: None });
    }
    assert_eq!(f.w.claims().count(), 1, "still held");
    let before = f.w.root();
    let r = input(&mut f.w, 2, &mut f.a, throw([4.0, 1.0, -2.0], [0.0, 9.0, 0.0]));
    ok(&r);
    assert_eq!(
        r.1.throws,
        vec![pe_world::Thrown { object: oid(TRAY), linear: [4.0, 1.0, -2.0], angular: [0.0, 9.0, 0.0], author: f.ka }]
    );
    assert_eq!(f.w.claims().count(), 0, "released");
    assert_ne!(f.w.root(), before, "the claim's end is in the root");
    let r = input(&mut f.w, 3, &mut f.a, throw([4.0, 0.0, 0.0], [0.0; 3]));
    assert!(r.1.throws.is_empty(), "a second throw finds no claim");
}

#[test]
fn pushes_spend_a_budget_per_member_per_second() {
    let mut f = fx();
    let push = |x: f32| Input::Push { object: oid(TRAY), impulse: [x, 0.0, 0.0], at: None };
    let r = input(&mut f.w, 0, &mut f.b, push(1.5));
    ok(&r);
    assert_eq!(r.1.pushes.len(), 1);
    assert_eq!((r.1.pushes[0].author, r.1.pushes[0].impulse), (f.kb, [1.5, 0.0, 0.0]), "recorded with its author");
    assert_eq!(refused(&input(&mut f.w, 10, &mut f.b, push(-0.6))), Reason::Invalid { field: None }, "2.1 > 2.0");
    ok(&input(&mut f.w, 10, &mut f.b, push(-0.5)));
    ok(&input(&mut f.w, 10, &mut f.a, push(1.0)));
    run(&mut f.w, 0, 59);
    assert!(matches!(input(&mut f.w, 59, &mut f.b, push(0.1)).0, Outcome::Refused { .. }), "1.5 still in (-1, 59]");
    run(&mut f.w, 59, 60);
    ok(&input(&mut f.w, 60, &mut f.b, push(1.5)));
    assert!(matches!(input(&mut f.w, 60, &mut f.b, push(f32::INFINITY)).0, Outcome::Refused { .. }));

    // A push on an object someone else holds is refused, on that object only. By now there's room for one again.
    run(&mut f.w, 60, 70);
    ok(&input(&mut f.w, 70, &mut f.a, grab(CUP, HAND_A)));
    assert_eq!(
        refused(&input(&mut f.w, 70, &mut f.b, Input::Push { object: oid(CUP), impulse: [0.1, 0.0, 0.0], at: None })),
        Reason::Held { by: f.ka }
    );
    ok(&input(&mut f.w, 70, &mut f.a, Input::Push { object: oid(CUP), impulse: [0.1, 0.0, 0.0], at: None }));

    // Within the budget it is spent whatever comes of it: the sum follows from the member's own pushes alone.
    let mut f = fx();
    ok(&input(&mut f.w, 0, &mut f.a, grab(CUP, HAND_A)));
    let held = Input::Push { object: oid(CUP), impulse: [1.5, 0.0, 0.0], at: None };
    assert_eq!(refused(&input(&mut f.w, 0, &mut f.b, held)), Reason::Held { by: f.ka });
    let none = Input::Push { object: oid(99), impulse: [0.25, 0.0, 0.0], at: None };
    assert!(matches!(input(&mut f.w, 0, &mut f.b, none).0, Outcome::Refused { .. }));
    assert_eq!(refused(&input(&mut f.w, 0, &mut f.b, push(0.5))), Reason::Invalid { field: None }, "2.25 > 2.0");
    ok(&input(&mut f.w, 0, &mut f.b, push(0.25)));

    // Over the budget it isn't, so who pushes too hard all the time gets through what fits.
    let mut f = fx();
    let mut through = Vec::new();
    for n in 0..150 {
        if matches!(input(&mut f.w, n, &mut f.b, push(1.5)).0, Outcome::Applied { .. }) {
            through.push(n);
        }
        run(&mut f.w, n, n + 1);
    }
    assert_eq!(through, [0, 60, 120]);

    // push_budget = 0 turns remote push off.
    let mut f = fx();
    f.w.set_input_settings(InputSettings { push_budget: 0, ..InputSettings::default() }).unwrap();
    assert!(matches!(input(&mut f.w, 0, &mut f.b, push(0.0)).0, Outcome::Refused { .. }));
}

#[test]
fn a_pushs_point_must_lie_within_the_objects_bound() {
    let mut f = fx();
    let push = |p: Pos| Input::Push { object: oid(TRAY), impulse: [0.1, 0.0, 0.0], at: Some(p) };
    // The tray's bound is its own sphere (0.1; the cup is a body of its own), plus 0.05 slack.
    ok(&input(&mut f.w, 0, &mut f.b, push(at(0.5, 0.14))));
    assert_eq!(refused(&input(&mut f.w, 0, &mut f.b, push(at(0.5, 0.16)))), Reason::Invalid { field: None });
    assert_eq!(refused(&input(&mut f.w, 0, &mut f.b, push(at(1000.0, 0.0)))), Reason::Invalid { field: None });
}

#[test]
fn equal_inputs_give_equal_roots_and_a_refusal_changes_nothing() {
    let mut f = fx();
    let mut g = fx();
    for w in [&mut f, &mut g] {
        ok(&input(&mut w.w, 0, &mut w.a, hand(HAND_A, vec![pose(0.5, true), pose(0.6, true)], 4)));
        ok(&input(&mut w.w, 0, &mut w.a, grab(TRAY, HAND_A)));
        ok(&input(&mut w.w, 0, &mut w.b, Input::Push { object: oid(FAR), impulse: [0.0, 1.0, 0.0], at: None }));
        run(&mut w.w, 0, 3);
    }
    assert_eq!(f.w.root(), g.w.root());
    let root = f.w.root();
    for i in [
        grab(TRAY, HAND_B),
        Input::Grab { object: oid(99), hand: None },
        Input::Push { object: oid(TRAY), impulse: [9.0; 3], at: None },
    ] {
        let r = input(&mut f.w, 3, &mut f.b, i);
        assert!(matches!(r.0, Outcome::Refused { .. }));
        assert_eq!(r.1, Footprint::default());
        assert_eq!(f.w.root(), root);
    }
    // A wrong class, or bytes that do not decode, are Malformed.
    let e = f.a.next(Class::Edit, Frame(0), Bytes::from(grab(TRAY, HAND_A).encode()));
    assert_eq!(refused(&f.w.apply_input(Frame(3), &e)), Reason::Malformed);
    let e = f.a.next(Class::Input, Frame(0), Bytes::from_static(&[9]));
    assert_eq!(refused(&f.w.apply_input(Frame(3), &e)), Reason::Malformed);
}

#[test]
fn hand_inputs_sort_before_the_frames_other_entries() {
    let mut f = fx();
    let h = entry(&mut f.a, &hand(HAND_A, vec![pose(0.0, true)], 0));
    let g = entry(&mut f.a, &grab(TRAY, HAND_A));
    let e = f.a.next(Class::Edit, Frame(0), Bytes::from_static(&[0]));
    assert_eq!((input_phase(&h), input_phase(&g), input_phase(&e)), (0, 1, 1));
}

/// A hand's mode (8.1, @coordinator-opus): its owner's choice, set by an input at its frame, hashed with
/// the hand, the same on a replay; nobody else may set it.
#[test]
fn only_a_hands_owner_sets_its_mode_and_it_is_hashed() {
    let mut f = fx();
    assert_eq!(f.w.hand_mode(oid(HAND_A)), Some(hand_mode::CLOSED_HAND), "the default");
    assert_eq!(f.w.hand_mode(oid(TRAY)), None, "not a hand");
    let before = f.w.root();
    let always = |h| Input::HandMode { hand: oid(h), mode: hand_mode::WITHIN_REACH };
    assert_eq!(refused(&input(&mut f.w, 0, &mut f.b, always(HAND_A))), Reason::NotYourHand);
    assert_eq!(refused(&input(&mut f.w, 0, &mut f.a, always(TRAY))), Reason::NotYourHand);
    assert_eq!(f.w.root(), before, "a refusal changes nothing");
    let r = input(&mut f.w, 0, &mut f.a, always(HAND_A));
    ok(&r);
    assert_eq!(r.1, Footprint::default(), "a mode change has no physics footprint; the replica reads the mode");
    assert_eq!(f.w.hand_mode(oid(HAND_A)), Some(hand_mode::WITHIN_REACH));
    assert_eq!(f.w.hand_mode(oid(HAND_B)), Some(hand_mode::CLOSED_HAND), "per member, per hand");
    let after = f.w.root();
    assert_ne!(after, before, "the mode is in the hand's leaf");
    // The same mode again changes nothing.
    match input(&mut f.w, 0, &mut f.a, always(HAND_A)).0 {
        Outcome::Applied { notes, .. } => assert_eq!(notes, vec![Note::NoEffect { op: 0 }]),
        o => panic!("{o:?}"),
    }
    assert_eq!(f.w.root(), after);
    // A twin applying the same entry gets the same root; a hand input afterwards keeps the mode.
    let mut g = fx();
    ok(&input(&mut g.w, 0, &mut g.a, always(HAND_A)));
    assert_eq!(g.w.root(), after);
    ok(&input(&mut f.w, 1, &mut f.a, hand(HAND_A, vec![pose(0.5, true)], 0)));
    assert_eq!(f.w.hand_mode(oid(HAND_A)), Some(hand_mode::WITHIN_REACH));
}

/// A hand's strength (8.1): world logic writes [`DEFAULT_STRENGTH`] into both hands when it admits a member, the
/// owner's hand inputs and mode changes keep it, and it is in the hand's leaf.
#[test]
fn an_admitted_hand_has_the_default_strength_and_its_inputs_keep_it() {
    let keys = TestKeys::new(1, 3);
    let mut a = EntryBuilder::new(&keys, 0);
    let mut w = World::new(1, BlobStore::default());
    let hands = w.admit(pe_world::preset::m1_line(), keys.key(0), perm::EDITOR, Frame(0), Pos::ORIGIN).unwrap();
    let strength = |w: &World, h: ObjectId| w.store().get::<Hand>(h).map(|r| r.strength);
    for h in hands {
        assert_eq!(strength(&w, h), Some(DEFAULT_STRENGTH), "admitted at the default");
    }
    assert_eq!(Hand::default().strength, DEFAULT_STRENGTH, "and so is a default row");
    let near = w.store().world_transform(hands[0]).unwrap().pos;
    let pack = HandPose { pos: near, rot: ID, grip: 0.9, engaged: true, fingers: None };
    ok(&input(&mut w, 1, &mut a, Input::Hand { hand: hands[0], poses: vec![pack], hold: 0 }));
    ok(&input(&mut w, 1, &mut a, Input::HandMode { hand: hands[0], mode: hand_mode::WITHIN_REACH }));
    assert_eq!(w.store().get::<Hand>(hands[0]).map(|r| (r.grip, r.mode)), Some((0.9, hand_mode::WITHIN_REACH)));
    assert_eq!(strength(&w, hands[0]), Some(DEFAULT_STRENGTH), "kept by a hand input and a mode change");
    let before = w.root();
    let row = Hand { strength: 60.0, ..*w.store().get::<Hand>(hands[1]).unwrap() };
    w.insert(hands[1], row).unwrap();
    assert_ne!(w.root(), before, "the strength is in the hand's leaf");
}

/// In a world of physics-based players (6.6, config item 9) a member's hands are made with that kind's strength, and
/// the kind is in the root by itself.
#[test]
fn a_physical_player_s_hands_are_made_stronger() {
    use pe_world::PlayerKind;
    let keys = TestKeys::new(1, 3);
    let world = |kind| {
        let mut w = World::new(1, BlobStore::default());
        w.set_player_kind(kind);
        w
    };
    let (walked, mut w) = (world(PlayerKind::Walked), world(PlayerKind::Physical));
    assert_ne!(w.root(), walked.root());
    assert_ne!(w.root_hash(pe_seams::DomainId(0)), walked.root_hash(pe_seams::DomainId(0)));
    let hands = w.admit(pe_world::preset::m1_line(), keys.key(0), perm::EDITOR, Frame(0), Pos::ORIGIN).unwrap();
    for h in hands {
        let strength = w.store().get::<Hand>(h).map(|r| r.strength);
        assert_eq!(strength, Some(pe_world::components::PHYSICAL_STRENGTH));
    }
}

/// pe-app's pick (app.md 3.1 step 2; @coordinator-opus's ruling on the defaults, after @fable-reviewer): grabbable
/// balls around the origin, by id, with the distance from the origin to each surface.
const NEAR: u128 = 20; // 0.07
const BIG: u128 = 21; // 0.08
const SLACK: u128 = 22; // 0.12 from the origin: past reach (0.1 m), within reach plus slack (0.15 m)
const SHUN: u128 = 23; // 0.01, but its body isn't grabbable
const HAND_C: u128 = 3; // the second member's other hand, a body itself, inside reach
const HAND_A2: u128 = 4; // the first member's other hand

fn pose_at(x: f64, y: f64, engaged: bool) -> HandPose {
    HandPose { pos: at(x, y), rot: ID, grip: 0.5, engaged, fingers: None }
}

fn ball(w: &mut World, owner: MemberKey, id: u128, (x, y): (f64, f64), r: f32, grabbable: u8) {
    w.create(oid(id), None, owner, pe_world::GENESIS).unwrap();
    w.insert(oid(id), Transform::at(at(x, y))).unwrap();
    w.insert(oid(id), RigidBody { grabbable, ..RigidBody::STATIC_DEFAULT }).unwrap();
    w.insert(oid(id), sphere(r)).unwrap();
}

/// [`fx`] plus the pick's balls, and a hand that is a grabbable body inside reach.
fn pick_fx() -> Fx {
    let mut f = fx();
    let (ka, kb) = (f.ka, f.kb);
    ball(&mut f.w, ka, NEAR, (0.12, 0.0), 0.05, 1);
    ball(&mut f.w, ka, BIG, (-0.20, 0.0), 0.12, 1);
    ball(&mut f.w, ka, SLACK, (0.0, 0.17), 0.05, 1);
    ball(&mut f.w, ka, SHUN, (0.0, -0.06), 0.05, 0);
    ball(&mut f.w, kb, HAND_C, (0.03, 0.0), 0.05, 1);
    f.w.insert(oid(HAND_C), Hand { owner: kb, ..Hand::default() }).unwrap();
    f
}

fn pick(f: &Fx, now: u64, hand: u128, (x, y): (f64, f64)) -> Option<ObjectId> {
    f.w.pick_grab(Frame(now), f.ka, oid(hand), at(x, y))
}

#[test]
fn the_pick_is_the_nearest_grabbable_surface_within_reach_alone() {
    let mut f = pick_fx();
    // SHUN's surface and the other member's hand are nearer, but SHUN isn't grabbable and a hand is never picked.
    assert_eq!(pick(&f, 1, HAND_A, (0.0, 0.0)), Some(oid(NEAR)));
    // From (0, 0.34) only SLACK's surface is near, 0.12 m away: a `Grab` would apply there (reach plus slack), but
    // the pick takes reach alone, leaving the slack for prediction error.
    assert_eq!(pick(&f, 1, HAND_A, (0.0, 0.34)), None);
    ok(&input(&mut f.w, 1, &mut f.a, hand(HAND_A, vec![pose_at(0.0, 0.34, true)], 0)));
    ok(&input(&mut f.w, 1, &mut f.a, grab(SLACK, HAND_A)));
    // Picking changes nothing.
    let before = f.w.root();
    let _ = pick(&f, 1, HAND_A, (0.0, 0.0));
    assert_eq!(f.w.root(), before);
}

/// A grabbable box of half extents `half` at `(x, y)`, turned by `rot`: a platform, a slab, a plank.
fn plank(w: &mut World, owner: MemberKey, id: u128, (x, y): (f64, f64), half: [f32; 3], rot: [f32; 4]) {
    w.create(oid(id), None, owner, pe_world::GENESIS).unwrap();
    w.insert(oid(id), Transform::at(at(x, y)).with_rot(rot)).unwrap();
    w.insert(oid(id), RigidBody { grabbable: 1, ..RigidBody::STATIC_DEFAULT }).unwrap();
    w.insert(oid(id), Collider { kind: shape_kind::BOX, size: half, ..Collider::default() }).unwrap();
}

/// The 11-27 platform: 2 x 0.3 x 2 m, bounding radius 1.42 m.
const PLATFORM: u128 = 40;
const ON_TOP: u128 = 41;

/// The friend test's 11-27 problem 4: a large object in reach blocked every grab, because the pick
/// measured to its bounding sphere, which a hand above it is inside. The pick now measures the real shape: a ball in
/// the hand 0.3 m above the platform's top is picked, and the platform is out of reach there.
#[test]
fn a_ball_inside_a_platform_s_bounding_sphere_is_picked() {
    let mut f = fx();
    let ka = f.ka;
    plank(&mut f.w, ka, PLATFORM, (0.0, 0.0), [1.0, 0.15, 1.0], ID);
    ball(&mut f.w, ka, ON_TOP, (0.5, 0.5), 0.05, 1);
    assert_eq!(pick(&f, 1, HAND_A, (0.5, 0.5)), Some(oid(ON_TOP)));
    // With the ball gone, the platform's top is 0.35 m below the hand: past reach (0.1 m).
    assert_eq!(pick(&f, 1, HAND_A, (0.5, 0.45)), Some(oid(ON_TOP)), "still touching the ball");
    assert_eq!(pick(&f, 1, HAND_A, (-0.5, 0.5)), None, "over the platform, away from the ball");
}

/// A ball lying on the platform, with the hand at the ball: both touch the hand's sphere (gap 0), and the smaller
/// bounding radius wins (@coordinator-opus).
#[test]
fn a_ball_lying_on_a_platform_is_picked() {
    let mut f = fx();
    let ka = f.ka;
    plank(&mut f.w, ka, PLATFORM, (0.0, 0.0), [1.0, 0.15, 1.0], ID);
    ball(&mut f.w, ka, ON_TOP, (0.5, 0.2), 0.05, 1);
    assert_eq!(pick(&f, 1, HAND_A, (0.5, 0.2)), Some(oid(ON_TOP)));
    // The hand on the platform's top away from the ball: the platform.
    assert_eq!(pick(&f, 1, HAND_A, (-0.5, 0.2)), Some(oid(PLATFORM)));
}

/// Reach is measured to the oriented box: a plank 1 m long on x, turned a quarter about z, is long on y.
#[test]
fn the_pick_measures_a_turned_box() {
    let mut f = fx();
    let ka = f.ka;
    let quarter = [0.0, 0.0, std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2];
    plank(&mut f.w, ka, 50, (0.0, 0.0), [0.5, 0.02, 0.02], quarter);
    assert_eq!(pick(&f, 1, HAND_A, (0.0, 0.45)), Some(oid(50)), "along its length, now on y");
    assert_eq!(pick(&f, 1, HAND_A, (0.45, 0.0)), None, "across it: 0.43 m from its face");
}

/// Of shapes the hand's sphere doesn't touch, the nearest gap first, whatever their size.
#[test]
fn the_pick_prefers_a_touch_then_the_nearest_gap() {
    let mut f = fx();
    let ka = f.ka;
    // Both in reach (0.1 m), neither touching the hand's 0.09 m sphere: 60's surface is 0.098 away (gap 0.008), 61's
    // 0.095 (gap 0.005), so 61, though it's bigger.
    ball(&mut f.w, ka, 60, (0.148, 0.0), 0.05, 1);
    ball(&mut f.w, ka, 61, (-0.295, 0.0), 0.2, 1);
    assert_eq!(pick(&f, 1, HAND_A, (0.0, 0.0)), Some(oid(61)));
}

#[test]
fn the_pick_ties_to_the_lowest_id() {
    let mut f = fx();
    let ka = f.ka;
    ball(&mut f.w, ka, 31, (0.0, -0.1), 0.05, 1);
    ball(&mut f.w, ka, 30, (0.0, 0.1), 0.05, 1);
    assert_eq!(pick(&f, 1, HAND_A, (0.0, 0.0)), Some(oid(30)));
}

#[test]
fn the_pick_skips_what_a_grab_would_refuse_and_takes_what_my_other_hand_holds() {
    // Another member's claim: the next nearest is picked.
    let mut f = pick_fx();
    ok(&input(&mut f.w, 1, &mut f.b, hand(HAND_B, vec![pose_at(0.12, 0.0, true)], 0)));
    ok(&input(&mut f.w, 1, &mut f.b, grab(NEAR, HAND_B)));
    assert_eq!(pick(&f, 1, HAND_A, (0.0, 0.0)), Some(oid(BIG)));

    // Another member holding something in its subtree: a cup on NEAR, held by the other member.
    let mut f = pick_fx();
    let kb = f.kb;
    f.w.create(oid(40), Some(oid(NEAR)), kb, pe_world::GENESIS).unwrap();
    f.w.insert(oid(40), Transform::local([0.0, 0.3, 0.0])).unwrap();
    f.w.insert(oid(40), RigidBody { grabbable: 1, ..RigidBody::STATIC_DEFAULT }).unwrap();
    f.w.insert(oid(40), sphere(0.05)).unwrap();
    ok(&input(&mut f.w, 1, &mut f.b, hand(HAND_B, vec![pose_at(0.12, 0.3, true)], 0)));
    ok(&input(&mut f.w, 1, &mut f.b, grab(40, HAND_B)));
    assert_eq!(pick(&f, 1, HAND_A, (0.0, 0.0)), Some(oid(BIG)));

    // My own cooldown, after my claim on NEAR lapsed unrenewed.
    let mut f = pick_fx();
    ok(&input(&mut f.w, 1, &mut f.a, hand(HAND_A, vec![pose_at(0.12, 0.0, false)], 0)));
    ok(&input(&mut f.w, 1, &mut f.a, grab(NEAR, HAND_A)));
    run(&mut f.w, 1, 40);
    let until = f.w.cooldown(f.ka, oid(NEAR)).expect("the lapse set a cooldown");
    assert!(until > Frame(40), "{until:?}");
    assert_eq!(pick(&f, 40, HAND_A, (0.0, 0.0)), Some(oid(BIG)));
    assert_eq!(pick(&f, until.0, HAND_A, (0.0, 0.0)), Some(oid(NEAR)), "and NEAR again once it ends");

    // My other hand's claim: the pick takes it, and the grab moves the claim to the closing hand.
    let mut f = pick_fx();
    let ka = f.ka;
    f.w.create(oid(HAND_A2), None, ka, pe_world::GENESIS).unwrap();
    f.w.insert(oid(HAND_A2), Transform::at(at(0.12, 0.0))).unwrap();
    f.w.insert(oid(HAND_A2), Hand { owner: ka, ..Hand::default() }).unwrap();
    ok(&input(&mut f.w, 1, &mut f.a, grab(NEAR, HAND_A2)));
    assert_eq!(pick(&f, 1, HAND_A, (0.0, 0.0)), Some(oid(NEAR)));
    ok(&input(&mut f.w, 1, &mut f.a, hand(HAND_A, vec![pose_at(0.0, 0.0, true)], 0)));
    ok(&input(&mut f.w, 1, &mut f.a, grab(NEAR, HAND_A)));
    assert_eq!(f.w.claims().find(|(o, _)| *o == oid(NEAR)).unwrap().1.hand, oid(HAND_A));
}

/// The single-pass merge on the input path, as tests/putback.rs's `merge_any` for an edit: the others' final input
/// applied in O with its reads recorded, tried on a copy of W with its reads recorded; on a different verdict the
/// records both read are put back from O as it was, and the input applied again in W must give O's verdict.
fn merge_input(o: &mut World, w: &mut World, f: u64, e: &SignedEntry) -> (Vec<Read>, Option<PutBack>, Outcome) {
    let before = o.clone();
    o.record_reads(true);
    let (theirs, _) = o.apply_input(Frame(f), e);
    let reads = o.take_reads();
    o.record_reads(false);
    let mut trial = w.clone();
    trial.record_reads(true);
    let first = trial.apply_input(Frame(f), e).0;
    let w_reads = trial.take_reads();
    trial.record_reads(false);
    if first == theirs {
        *w = trial;
        return (reads, None, theirs);
    }
    let put = w.put_back(&before, &reads, &w_reads).expect("put back");
    let (again, _) = w.apply_input(Frame(f), e);
    assert_eq!(again, theirs, "after the put-back W gives O's verdict");
    (reads, Some(put), theirs)
}

/// @design-reviewer's H2 (a) on the input path: B holds the cup in W; the others' final grab of the tray under it
/// applies in O and is `Held` in W. The cup's claim is in the grab's read set (its subtree's claims, while
/// recording), so B's hold ends, B is told, and the grab applies in W too.
#[test]
fn a_final_grab_of_a_parent_ends_b_s_hold_on_its_child() {
    let mut f = fx();
    let mut o = f.w.clone();
    let mut w = f.w.clone();
    ok(&input(&mut w, 1, &mut f.b, grab(CUP, HAND_B)));
    let e = entry(&mut f.a, &grab(TRAY, HAND_A));
    let (reads, put, theirs) = merge_input(&mut o, &mut w, 1, &e);
    assert!(matches!(theirs, Outcome::Applied { .. }), "{theirs:?}");
    assert!(reads.contains(&Read::Claim(oid(CUP))), "{reads:?}");
    let put = put.expect("B's hold made it Held in W");
    assert_eq!(put.released, [(oid(CUP), f.kb)]);
    assert!(put.detached.is_empty());
    let claims = |w: &World| w.claims().collect::<Vec<_>>();
    assert_eq!(claims(&w), claims(&o));
}

/// @design-reviewer's L1: while recording, `grab_check` finds the holder by walking the grabbed subtree down; in play
/// it scans the claims up. The verdicts must be equal, since O's must be main's: random trees of bodies with live and
/// expired claims of both members, every object grabbed by each member, recording and not.
#[test]
fn a_grab_s_verdict_is_the_same_recording_or_not() {
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for round in 0..8 {
        let mut f = fx();
        let mut ids = vec![TRAY, CUP, FAR];
        for k in 0..24u128 {
            let id = 100 + k;
            let parent = match next(4) {
                0 => None,
                _ => Some(ids[next(ids.len() as u64) as usize]),
            };
            f.w.create(oid(id), parent.map(oid), f.ka, pe_world::GENESIS).unwrap();
            let t = match parent {
                Some(_) => Transform::local([0.0, 0.05, 0.0]),
                None => Transform::at(at(0.5, 0.0)),
            };
            f.w.insert(oid(id), t).unwrap();
            f.w.insert(oid(id), RigidBody::STATIC_DEFAULT).unwrap();
            f.w.insert(oid(id), sphere(0.05)).unwrap();
            ids.push(id);
        }
        for &id in &ids {
            if next(3) == 0 {
                let (member, hand) = if next(2) == 0 { (f.ka, HAND_A) } else { (f.kb, HAND_B) };
                let until = Frame(next(10));
                let c = pe_world::Claim { hand: oid(hand), member, since: Frame(0), until };
                f.w.set_claim(oid(id), c).unwrap();
            }
        }
        for &id in &ids {
            for who in 0..2 {
                let (b, h) = if who == 0 { (&mut f.a, HAND_A) } else { (&mut f.b, HAND_B) };
                let e = entry(b, &grab(id, h));
                let mut plain = f.w.clone();
                let mut recorded = f.w.clone();
                recorded.record_reads(true);
                let (x, y) = (plain.apply_input(Frame(5), &e).0, recorded.apply_input(Frame(5), &e).0);
                assert_eq!(x, y, "round {round}, object {id}, member {who}");
            }
        }
    }
}

/// A late pose's preview (`World::preview_pose`, pe-app's coalescer) leaves the hand's row, transform and pack as a step
/// that applied it at its stamp would have at the start of `next`: inside the pack's poses, in its hold, and past it.
#[test]
fn a_previewed_late_pose_leaves_the_hand_as_stepping_it_at_its_stamp_would() {
    let poses = vec![pose(1.0, true), pose(1.5, true), pose(2.0, true)];
    for next in [4, 5, 6, 7, 8, 9, 12] {
        let mut stepped = fx();
        let mut previewed = fx();
        let first = entry(&mut stepped.a, &hand(HAND_A, vec![pose(0.6, true)], 1));
        let late = entry(&mut stepped.a, &hand(HAND_A, poses.clone(), 2));
        for f in [&mut stepped, &mut previewed] {
            run(&mut f.w, 0, 1);
            ok(&f.w.apply_input(Frame(1), &first));
            run(&mut f.w, 1, 3);
        }
        ok(&stepped.w.apply_input(Frame(3), &late));
        run(&mut stepped.w, 3, next);
        run(&mut previewed.w, 3, next);
        assert!(previewed.w.preview_pose(Frame(3), Frame(next), &late).is_some(), "next {next}");
        let row = |w: &World| *w.store().get::<Hand>(oid(HAND_A)).unwrap();
        let pack = |w: &World| w.hand_pack(oid(HAND_A)).map(|(s, p, h)| (s, p.to_vec(), h));
        assert_eq!(row(&previewed.w), row(&stepped.w), "the row at next {next}");
        assert_eq!(target(&previewed.w, HAND_A), target(&stepped.w, HAND_A), "the target at next {next}");
        assert_eq!(pack(&previewed.w), pack(&stepped.w), "the pack at next {next}");
        // Once written it is the row's: a second preview, or one of an older stamp, changes nothing.
        assert!(previewed.w.preview_pose(Frame(3), Frame(next), &late).is_none());
        assert!(previewed.w.preview_pose(Frame(2), Frame(next), &late).is_none());
        assert_eq!(row(&previewed.w), row(&stepped.w));
    }
}

/// Only a pose is previewed, and only a late one: a grab, or a stamp at or past `next`, changes nothing.
#[test]
fn only_a_late_hand_pose_is_previewed() {
    let mut f = fx();
    run(&mut f.w, 0, 5);
    let before = f.w.store().get::<Hand>(oid(HAND_A)).copied();
    let g = entry(&mut f.a, &grab(TRAY, HAND_A));
    assert!(f.w.preview_pose(Frame(3), Frame(5), &g).is_none());
    let p = entry(&mut f.a, &hand(HAND_A, vec![pose(1.0, false)], 0));
    assert!(f.w.preview_pose(Frame(5), Frame(5), &p).is_none(), "a stamp at next is no late pose");
    assert_eq!(f.w.store().get::<Hand>(oid(HAND_A)).copied(), before);
    assert_eq!(f.w.preview_pose(Frame(4), Frame(5), &p), Some(oid(HAND_A)));
}
