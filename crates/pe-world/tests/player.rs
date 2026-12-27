//! Player bodies (world-model.md 8.2; friend-test locomotion, piece L2): the body at admission, leave and rejoin,
//! the `Move` input, `BodyHand` poses in the body's frame, and their packs in the root and in an import.

use bytes::Bytes;
use pe_core::{EntryRef, Frame, Hash, LineId, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Cut, CutImport, CutRef, DomainId, Outcome, PhysicsImage, Reason, SignedEntry, Tree};
use pe_world::components::{Hand, Player, PlayerName};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::tree::table;
use pe_world::{BlobStore, BodyHandPose, Footprint, HandPose, Input, MoveSample, World, WorldError, perm};

const LINE: LineId = LineId(pe_core::Hash([7; 32]));
const D: DomainId = DomainId(1);

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

fn session(preset: Preset) -> Session {
    let keys = keys();
    Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(keys.key(0), perm::ADMIN | perm::EDITOR), (keys.key(1), perm::EDITOR)],
    }
}

fn plane() -> World {
    m1_session(&session(Preset::Plane), BlobStore::default()).expect("the plane")
}

fn pit() -> World {
    m1_session(&session(Preset::BallPit { balls: 8 }), BlobStore::default()).expect("the pit")
}

fn input(w: &mut World, f: u64, b: &mut EntryBuilder, i: &Input) -> (Outcome, Footprint) {
    let e: SignedEntry = b.next(Class::Input, Frame(f), Bytes::from(i.encode()));
    w.apply_input(Frame(f), &e)
}

fn applied(o: &Outcome) -> bool {
    matches!(o, Outcome::Applied { .. })
}

fn reason(o: &Outcome) -> Reason {
    match o {
        Outcome::Refused { reason, .. } => reason.clone(),
        other => panic!("not refused: {other:?}"),
    }
}

fn sample(stick: [i8; 2], jumps: u32, head: [f32; 3]) -> MoveSample {
    MoveSample {
        stick,
        stick_yaw: 1 << 30,
        heading: 7,
        jumps,
        head_pos: head,
        head_rot: [0.0, 0.0, 0.0, 1.0],
        tracked: true,
    }
}

fn player(w: &World, body: ObjectId) -> Player {
    *w.store().get::<Player>(body).expect("a Player row")
}

fn hands_of(w: &World, member: MemberKey) -> Vec<ObjectId> {
    let mut v: Vec<ObjectId> = w.store().iter::<Hand>().filter(|(_, h)| h.owner == member).map(|(id, _)| id).collect();
    v.sort_by_key(|&id| w.store().get::<Hand>(id).map(|h| h.side));
    v
}

/// `id`'s local position, checked to be in `parent`'s frame.
fn offset(w: &World, id: ObjectId, parent: ObjectId) -> [f64; 3] {
    assert_eq!(w.store().parent(id), Some(parent));
    w.store().get::<pe_sim::Transform>(id).expect("a transform").pos
}

#[test]
fn the_plane_gives_each_member_a_body_at_its_feet_with_its_hands_as_children() {
    let keys = keys();
    let w = plane();
    for i in 0..2 {
        let k = keys.key(i);
        let body = w.body_of(k).expect("a body");
        assert_eq!(player(&w, body).owner, k);
        assert_eq!(w.store().parent(body), None, "the body is a root");
        let hands = hands_of(&w, k);
        assert_eq!(hands.len(), 2);
        for (side, &h) in hands.iter().enumerate() {
            assert_eq!(w.store().parent(h), Some(body), "the hands are the body's children");
            let x = if side == 0 { -0.25 } else { 0.25 };
            assert_eq!(offset(&w, h, body), [x, 1.2, 0.3]);
        }
    }
    assert_eq!(w.players().len(), 2);
    assert!(w.players().windows(2).all(|p| p[0].body < p[1].body), "in id order");
    // Each body's one other child is its drawn capsule: a collider and a renderer with no body, so never physical.
    for i in 0..2 {
        let body = w.body_of(keys.key(i)).unwrap();
        let shape = body_shape(&w, body);
        let s = w.store().get::<pe_world::components::Renderer>(shape).expect("a renderer");
        let mesh = pe_world::components::BuiltinMesh::named(&s.mesh);
        assert_eq!((mesh, s.size), (Some(pe_world::components::BuiltinMesh::Capsule), [0.25, 0.6, 0.0]));
        let solid = w.store().get::<pe_world::components::Collider>(shape).expect("a collider");
        assert_eq!((solid.kind, solid.size), (pe_world::components::shape_kind::CAPSULE, s.size));
        assert_eq!(offset(&w, shape, body), [0.0, 0.85, 0.0]);
        assert!(w.store().get::<pe_world::components::Standard>(shape).is_some());
        assert!(w.store().get::<pe_world::components::RigidBody>(shape).is_none());
        assert!(w.store().get::<pe_world::components::RigidBody>(body).is_none(), "the root never carries Body");
        assert!(!w.physical().contains(&shape) && !w.physical().contains(&body));
    }
    // The pit has no bodies: root hands, no Player in its registry, so its roots are M1's.
    let p = pit();
    assert_eq!(p.body_of(keys.key(0)), None);
    assert!(p.players().is_empty());
    assert!(p.store().registry().get(pe_world::components::ids::PLAYER).is_none());
    assert!(hands_of(&p, keys.key(0)).iter().all(|&h| p.store().parent(h).is_none()));
}

#[test]
fn a_move_and_a_body_hand_round_trip_and_their_codecs_are_bounded() {
    let body = ObjectId::from_u128(9);
    let m = Input::Move { body, samples: vec![sample([127, -127], 3, [0.1, 1.6, -0.2]); 3], hold: 4 };
    let bytes = m.encode();
    assert_eq!(Input::decode(&bytes), Some(m.clone()));
    let mut long = bytes.clone();
    long.push(0);
    assert_eq!(Input::decode(&long), None, "a trailing byte");
    assert_eq!(Input::decode(&Input::Move { body, samples: vec![], hold: 0 }.encode()), None, "no samples");
    let many = Input::Move { body, samples: vec![sample([0, 0], 0, [0.0; 3]); 17], hold: 0 };
    assert_eq!(Input::decode(&many.encode()), None, "more than 16 samples");
    let pose = BodyHandPose {
        offset: Offset([0.3, 1.1, -0.4]),
        rot: [0.0, 0.0, 0.0, 1.0],
        grip: 0.5,
        engaged: true,
        fingers: None,
    };
    let bh = Input::BodyHand { hand: body, poses: vec![pose; 2], hold: 1 };
    assert_eq!(Input::decode(&bh.encode()), Some(bh));
    assert_eq!(MoveSample::quantise_stick([1.0, 0.0]), [127, 0]);
    assert_eq!(MoveSample::quantise_stick([-1.0, 0.0]), [-127, 0], "symmetric, never -128");
    assert_eq!(MoveSample::quantise_stick([1.0, 1.0]), [90, 90], "the length is clamped to 1");
    assert_eq!(MoveSample::quantise_stick([f32::NAN, -5.0]), [0, -127]);
}

#[test]
fn only_the_owner_moves_a_body_and_a_bad_sample_is_refused() {
    let keys = keys();
    let mut w = plane();
    let (mut b0, mut b1) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let body = w.body_of(keys.key(0)).unwrap();
    let m = Input::Move { body, samples: vec![sample([40, 0], 0, [0.0, 1.6, 0.0])], hold: 0 };
    let before = w.root_hash(D);
    let (o, _) = input(&mut w, 1, &mut b1, &m);
    assert_eq!(reason(&o), Reason::NotYourHand, "another member's body");
    assert_eq!(w.root_hash(D), before, "a refused Move changes nothing");
    let bad = Input::Move { body, samples: vec![sample([i8::MIN, 0], 0, [0.0; 3])], hold: 0 };
    assert!(matches!(reason(&input(&mut w, 1, &mut b0, &bad).0), Reason::Invalid { .. }));
    let far = Input::Move { body, samples: vec![sample([0, 0], 0, [0.0, 99.0, 0.0])], hold: 0 };
    assert!(matches!(reason(&input(&mut w, 1, &mut b0, &far).0), Reason::Invalid { .. }));
    let (o, fp) = input(&mut w, 1, &mut b0, &m);
    assert!(applied(&o), "{o:?}");
    assert_eq!(fp.players, [body]);
    assert_eq!(player(&w, body).stick, [40, 0]);
    assert_eq!(pe_world::input_phase(&b0.next(Class::Input, Frame(1), Bytes::from(m.encode()))), 0);
}

#[test]
fn a_move_pack_is_read_frame_by_frame_then_held_then_the_stick_stops() {
    let keys = keys();
    let mut w = plane();
    let mut b = EntryBuilder::new(&keys, 0);
    let body = w.body_of(keys.key(0)).unwrap();
    let m = Input::Move { body, samples: vec![sample([10, 0], 0, [0.0; 3]), sample([20, 5], 0, [0.0; 3])], hold: 2 };
    assert!(applied(&input(&mut w, 1, &mut b, &m).0));
    let p = player(&w, body);
    assert_eq!((p.stamp, p.span, p.stick), (1, 4, [10, 0]));
    let mut sticks = Vec::new();
    for f in 1..=5 {
        w.end_frame(Frame(f));
        sticks.push(player(&w, body).stick);
    }
    assert_eq!(
        sticks,
        [[20, 5], [20, 5], [20, 5], [0, 0], [0, 0]],
        "frames 2-6: the second sample, held twice, then none"
    );
    assert_eq!(player(&w, body).heading, 7, "the heading stays after the pack runs out");
}

#[test]
fn a_jump_lasts_one_frame_and_a_first_or_repeated_count_never_jumps() {
    let keys = keys();
    let mut w = plane();
    let mut b = EntryBuilder::new(&keys, 0);
    let body = w.body_of(keys.key(0)).unwrap();
    let mv = |jumps| Input::Move { body, samples: vec![sample([0, 0], jumps, [0.0; 3])], hold: 0 };
    assert!(applied(&input(&mut w, 1, &mut b, &mv(5)).0));
    assert_eq!(player(&w, body).jump, 0, "the first sample adopts the count");
    w.end_frame(Frame(1));
    assert!(applied(&input(&mut w, 2, &mut b, &mv(6)).0));
    assert_eq!(player(&w, body).jump, 1, "a press");
    w.end_frame(Frame(2));
    assert_eq!(player(&w, body).jump, 0, "for one frame");
    assert!(applied(&input(&mut w, 3, &mut b, &mv(6)).0));
    assert_eq!(player(&w, body).jump, 0, "the same count again is no press");
}

#[test]
fn what_the_step_used_last_frame_rolls_forward_for_the_room_scale_step() {
    let keys = keys();
    let mut w = plane();
    let mut b = EntryBuilder::new(&keys, 0);
    let body = w.body_of(keys.key(0)).unwrap();
    let mv =
        |head, heading| Input::Move { body, samples: vec![MoveSample { heading, ..sample([0, 0], 0, head) }], hold: 9 };
    assert!(applied(&input(&mut w, 1, &mut b, &mv([0.0, 1.6, 0.0], 100)).0));
    let p = player(&w, body);
    assert_eq!((p.prev_head, p.prev_heading), ([0.0, 1.6, 0.0], 100), "no room-scale step at the start");
    w.end_frame(Frame(1));
    assert!(applied(&input(&mut w, 2, &mut b, &mv([0.1, 1.6, 0.0], 200)).0));
    let p = player(&w, body);
    assert_eq!((p.head_pos, p.prev_head, p.heading, p.prev_heading), ([0.1, 1.6, 0.0], [0.0, 1.6, 0.0], 200, 100));
    w.end_frame(Frame(2));
    let p = player(&w, body);
    assert_eq!((p.prev_head, p.prev_heading), ([0.1, 1.6, 0.0], 200), "a held sample is no further step");
}

#[test]
fn body_hand_poses_are_in_the_body_s_frame_and_the_hands_follow_the_body() {
    let keys = keys();
    let mut w = plane();
    let mut b = EntryBuilder::new(&keys, 0);
    let body = w.body_of(keys.key(0)).unwrap();
    let [left, _] = hands_of(&w, keys.key(0))[..] else { panic!("two hands") };
    let pose = |x| BodyHandPose {
        offset: Offset([x, 1.0, -0.4]),
        rot: [0.0, 0.0, 0.0, 1.0],
        grip: 1.0,
        engaged: true,
        fingers: None,
    };
    let (o, fp) = input(&mut w, 1, &mut b, &Input::BodyHand { hand: left, poses: vec![pose(0.3), pose(0.4)], hold: 0 });
    assert!(applied(&o), "{o:?}");
    assert_eq!(fp.hands, [left]);
    assert_eq!(offset(&w, left, body), [0.3, 1.0, -0.4]);
    // The body moves (physics writes its pose back): the hand moves with it, at the same offset.
    let moved = Pos::ORIGIN.checked_add(Offset([5.0, 0.0, -3.0])).unwrap();
    w.write_poses(&[(body, moved, [0.0, 0.0, 0.0, 1.0])]);
    assert_eq!(offset(&w, left, body), [0.3, 1.0, -0.4]);
    let world = w.snapshot(w.frame()).offset_in(left, None).unwrap().0;
    assert!(world.iter().zip([5.3, 1.0, -3.4]).all(|(a, b)| (a - b).abs() < 1e-9), "{world:?}");
    w.end_frame(Frame(1));
    assert_eq!(offset(&w, left, body), [0.4, 1.0, -0.4], "the pack's second pose");
    // Another member's, a pose too far from the body, and a root hand are refused.
    let mut b1 = EntryBuilder::new(&keys, 1);
    let one = Input::BodyHand { hand: left, poses: vec![pose(0.3)], hold: 0 };
    assert_eq!(reason(&input(&mut w, 2, &mut b1, &one).0), Reason::NotYourHand);
    let far = Input::BodyHand { hand: left, poses: vec![pose(9.0)], hold: 0 };
    assert!(matches!(reason(&input(&mut w, 2, &mut b, &far).0), Reason::Invalid { .. }));
    let mut p = pit();
    let root_hand = hands_of(&p, keys.key(0))[0];
    let r = Input::BodyHand { hand: root_hand, poses: vec![pose(0.3)], hold: 0 };
    assert!(matches!(reason(&input(&mut p, 1, &mut b, &r).0), Reason::Invalid { .. }), "a root hand has no body");
    // A world-frame `Hand` input on a body's hand still places it in the world (converted to the body's frame), and
    // ends a pending BodyHand pack.
    let at = Pos::ORIGIN.checked_add(Offset([5.0, 1.5, -3.0])).unwrap();
    let hp = HandPose { pos: at, rot: [0.0, 0.0, 0.0, 1.0], grip: 0.0, engaged: false, fingers: None };
    assert!(applied(&input(&mut w, 2, &mut b, &Input::Hand { hand: left, poses: vec![hp], hold: 0 }).0));
    assert_eq!(offset(&w, left, body), [0.0, 1.5, 0.0]);
}

#[test]
fn leaving_removes_the_body_with_its_hands_and_a_rejoin_makes_a_new_one() {
    let keys = keys();
    let mut w = plane();
    let k = keys.key(1);
    let body = w.body_of(k).unwrap();
    let mut b = EntryBuilder::new(&keys, 1);
    let m = Input::Move { body, samples: vec![sample([5, 5], 0, [0.0; 3]); 3], hold: 0 };
    assert!(applied(&input(&mut w, 1, &mut b, &m).0));
    let shape = body_shape(&w, body);
    let report = w.leave(k, EntryRef(Hash([0x1e; 32]))).expect("a member");
    assert_eq!(report.bodies, [body, shape], "the body, then its drawn shape");
    assert!(!w.store().exists(shape));
    assert_eq!(report.hands.len(), 2);
    assert!(!w.store().exists(body));
    assert_eq!(w.body_of(k), None);
    assert_eq!(w.players().len(), 1);
    w.end_frame(Frame(1));
    let spawn = w.join_spawn();
    w.admit(LINE, k, perm::EDITOR, Frame(9), spawn).expect("a rejoin");
    let again = w.body_of(k).expect("a new body");
    assert_ne!(again, body, "the ids include the admission frame");
    assert_eq!(again, ObjectId::body(LINE, k, 0, Frame(9)));
    assert!(hands_of(&w, k).iter().all(|&h| w.store().parent(h) == Some(again)));
}

/// A body, its drawn shape and its hands are its player's, and so is what hangs on any of them, however far below. Nothing else is anybody's. Red with only the thing itself looked at.
#[test]
fn what_hangs_on_a_body_is_its_player_s() {
    let keys = keys();
    let mut w = plane();
    let id = ObjectId::from_u128;
    for k in [keys.key(0), keys.key(1)] {
        let body = w.body_of(k).unwrap();
        let mut theirs = hands_of(&w, k).to_vec();
        theirs.extend([body, body_shape(&w, body)]);
        assert_eq!(theirs.len(), 4);
        assert!(theirs.iter().all(|x| w.on_whose_body(*x) == Some(k)), "{theirs:?}");
    }
    let (k, version) = (keys.key(1), pe_world::GENESIS);
    let hand = hands_of(&w, k)[1];
    for (x, on) in [(id(900), Some(hand)), (id(901), Some(id(900))), (id(902), None)] {
        w.create(x, on, keys.key(0), version).unwrap();
    }
    assert_eq!([id(900), id(901), id(902), id(903)].map(|x| w.on_whose_body(x)), [Some(k), Some(k), None, None]);
}

/// Every object and table of `target`, and its config, as records.
fn full_import(target: &World) -> CutImport {
    let t = target.tree(D);
    let keys = pe_seams::all_keys(&t).expect("whole");
    let physics = PhysicsImage { domain: D, frame: target.frame(), global: Hash::ZERO, bytes: Default::default() };
    CutImport {
        blobs: vec![],
        cut: Cut { at: CutRef { line: target.line(), height: 0, frame: target.frame() }, heads: Vec::new() },
        target_root: t.root(),
        records: t.export(&keys),
        absent: Vec::new(),
        physics: Some(physics),
    }
}

#[test]
fn pending_body_packs_are_in_the_root_and_reach_a_joiner_through_an_import() {
    let keys = keys();
    let mut w = plane();
    let mut b = EntryBuilder::new(&keys, 0);
    let body = w.body_of(keys.key(0)).unwrap();
    let left = hands_of(&w, keys.key(0))[0];
    let before = (w.root_hash(D), w.root());
    let m = Input::Move { body, samples: vec![sample([1, 2], 0, [0.0; 3]); 4], hold: 2 };
    assert!(applied(&input(&mut w, 1, &mut b, &m).0));
    let after_move = (w.root_hash(D), w.root());
    assert_ne!(after_move.0, before.0);
    assert_ne!(after_move.1, before.1, "the older state hash covers the packs too");
    let pose = BodyHandPose {
        offset: Offset([0.1, 1.0, 0.0]),
        rot: [0.0, 0.0, 0.0, 1.0],
        grip: 0.0,
        engaged: false,
        fingers: None,
    };
    assert!(applied(&input(&mut w, 1, &mut b, &Input::BodyHand { hand: left, poses: vec![pose; 3], hold: 0 }).0));
    assert_ne!(w.root_hash(D), after_move.0);
    let entries = w.table_entries(table::HAND_PACKS);
    assert_eq!(entries.iter().filter(|(k, _)| k.len() == 17).count(), 2, "one Move and one BodyHand pack");
    assert!(entries.windows(2).all(|e| e[0].0 < e[1].0), "in key order");
    // A joiner from a bare world: the registry brings `Player`, and the packs come with the hand-packs table.
    let mut got = World::new(0, w.blobs().clone()).import(D, &full_import(&w)).expect("an import");
    assert_eq!(got.root_hash(D), w.root_hash(D));
    assert_eq!(got.players(), w.players());
    // Both go on reading the same packs.
    w.end_frame(Frame(1));
    got.end_frame(Frame(1));
    assert_eq!(got.root_hash(D), w.root_hash(D));
    assert_eq!(player(&got, body).stick, [1, 2]);
}

#[test]
fn a_moving_body_s_hand_reaches_as_far_further_as_the_body_moved_last_step() {
    let keys = keys();
    let grab_after = |step: f64| {
        let mut w = plane();
        let mut b = EntryBuilder::new(&keys, 0);
        let body = w.body_of(keys.key(0)).unwrap();
        let left = hands_of(&w, keys.key(0))[0];
        let feet = w.snapshot(w.frame()).offset_in(body, None).unwrap().0;
        let moved = Pos::ORIGIN.checked_add(Offset([feet[0] + step, feet[1], feet[2]])).unwrap();
        w.write_poses(&[(body, moved, [0.0, 0.0, 0.0, 1.0])]);
        w.end_frame(Frame(1));
        assert!((f64::from(player(&w, body).moved) - step).abs() < 1e-6);
        // A grabbable ball, r 0.05, 0.40 m from the hand: its surface 0.35 m away, past reach plus slack (0.15 m).
        let hand = w.snapshot(w.frame()).offset_in(left, None).unwrap().0;
        let ball = ObjectId::from_u128(0xba11);
        w.create(ball, None, keys.key(0), pe_world::GENESIS).unwrap();
        let at = Pos::ORIGIN.checked_add(Offset([hand[0] + 0.40, hand[1], hand[2]])).unwrap();
        w.insert(ball, pe_sim::Transform::at(at)).unwrap();
        w.insert(
            ball,
            pe_world::components::RigidBody { grabbable: 1, ..pe_world::components::RigidBody::STATIC_DEFAULT },
        )
        .unwrap();
        let shape = pe_world::components::Collider {
            kind: pe_world::components::shape_kind::SPHERE,
            size: [0.05, 0.0, 0.0],
            ..Default::default()
        };
        w.insert(ball, shape).unwrap();
        input(&mut w, 2, &mut b, &Input::Grab { object: ball, hand: Some(left) }).0
    };
    assert_eq!(reason(&grab_after(0.0)), Reason::OutOfReach, "a body at rest: reach plus slack only");
    assert!(applied(&grab_after(0.3)), "0.3 m moved: 0.45 m");
}

fn edit(w: &mut World, f: u64, b: &mut EntryBuilder, ops: Vec<pe_world::edit::Op>) -> Outcome {
    let t = pe_world::edit::Transaction {
        inline: vec![],
        actor: pe_world::edit::Actor::Person,
        label: None,
        preconditions: vec![],
        ops,
        blobs: vec![],
    };
    let e: SignedEntry = b.next(Class::Edit, Frame(f), Bytes::from(t.encode()));
    w.apply_edit(Frame(f), &e).0
}

fn set_row<T: pe_sim::Component>(id: ObjectId, v: T) -> pe_world::edit::Op {
    let row = pe_world::edit::Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() };
    pe_world::edit::Op::SetRow { id: pe_world::edit::Target::Existing(id), row }
}

fn invalid(o: &Outcome) -> bool {
    matches!(o, Outcome::Refused { reason: Reason::Invalid { .. }, .. })
}

/// @chunks-reviewer's I1 and M1 on cc8da1fb: an edit wrote `Player` rows (a hijack, and a leave that destroyed
/// scenery past undo) and placed another member's body. Only world logic and the mover place a body (8.2).
#[test]
fn no_edit_or_script_writes_a_player_row_or_places_a_body() {
    let keys = keys();
    let mut w = plane();
    let mut b0 = EntryBuilder::new(&keys, 0);
    let mut b1 = EntryBuilder::new(&keys, 1);
    let (k0, k1) = (keys.key(0), keys.key(1));
    let body = w.body_of(k0).unwrap();
    let scenery = w
        .store()
        .iter::<pe_sim::Transform>()
        .map(|(id, _)| id)
        .find(|&id| w.store().parent(id).is_none() && w.store().get::<Player>(id).is_none())
        .expect("a scenery root");
    let mine = Player { owner: k1, ..player(&w, body) };
    let mut f = 1;
    let mut refused = |w: &mut World, b: &mut EntryBuilder, op: pe_world::edit::Op, what: &str| {
        let o = edit(w, f, b, vec![op]);
        assert!(invalid(&o), "{what}: {o:?}");
        f += 1;
    };
    refused(&mut w, &mut b1, set_row(body, mine), "another member's body's Player row");
    refused(&mut w, &mut b0, set_row(scenery, mine), "a Player row on scenery");
    let row = pe_world::edit::Op::RemoveRow {
        id: pe_world::edit::Target::Existing(body),
        component: pe_world::components::ids::PLAYER,
        instance: 0,
        tag: 0,
    };
    refused(&mut w, &mut b0, row, "removing a body's Player row");
    let mut t = *w.store().get::<pe_sim::Transform>(body).unwrap();
    t.scale = [3.0; 3];
    refused(&mut w, &mut b1, set_row(body, t), "scaling another member's body");
    refused(&mut w, &mut b0, set_row(body, t), "scaling one's own body");
    let up = pe_world::edit::Op::Reparent {
        id: pe_world::edit::Target::Existing(body),
        parent: pe_world::edit::Target::Existing(scenery),
        index: None,
        keep_world: true,
    };
    refused(&mut w, &mut b0, up, "reparenting a body");
    refused(
        &mut w,
        &mut b1,
        pe_world::edit::Op::Delete { id: pe_world::edit::Target::Existing(body) },
        "deleting a body",
    );
    let size = w.store().subtree(body).len() as u32;
    let copy = pe_world::edit::Op::Copy {
        source: pe_world::edit::Target::Existing(body),
        new: 0,
        parent: pe_world::edit::Target::Root,
        index: None,
        size,
        of: pe_world::edit::copied_mark(&w.store().subtree(body)),
    };
    refused(&mut w, &mut b0, copy, "copying a body");
    assert_eq!(w.body_of(k0), Some(body));
    assert_eq!(w.body_of(k1).map(|b| b == body), Some(false), "k1 keeps its own body");
    assert_eq!(w.players().len(), 2);
    // Scripts may write a Transform, but not a body's.
    let check = w.script_row_checker();
    assert!(check(pe_sim::ComponentId::TRANSFORM, body, bytemuck::bytes_of(&t)).is_err());
    assert!(check(pe_sim::ComponentId::TRANSFORM, scenery, bytemuck::bytes_of(&t)).is_ok());
}

/// @chunks-reviewer's M1: a teleport (a respawn, or a bad mover step) can't open a hand's reach past one step's
/// bound.
#[test]
fn a_body_s_move_counts_at_most_max_moved_for_reach() {
    let keys = keys();
    let mut w = plane();
    let body = w.body_of(keys.key(0)).unwrap();
    let feet = w.snapshot(w.frame()).offset_in(body, None).unwrap().0;
    let far = Pos::ORIGIN.checked_add(Offset([feet[0] + 100.0, feet[1], feet[2]])).unwrap();
    w.write_poses(&[(body, far, [0.0, 0.0, 0.0, 1.0])]);
    w.end_frame(Frame(1));
    assert_eq!(f64::from(player(&w, body).moved), pe_world::player::MAX_MOVED);
}

/// `body`'s drawn shape: its one child that isn't a hand (8.2).
fn body_shape(w: &World, body: ObjectId) -> ObjectId {
    let kids: Vec<ObjectId> = w.store().children(body).filter(|&c| w.store().get::<Hand>(c).is_none()).collect();
    assert_eq!(kids.len(), 1, "one drawn shape");
    kids[0]
}

/// @engine-architect: the drawn shape is protected like the body, and nothing an edit makes goes
/// directly under a body, so a body's children are all logic's. Under a hand still works; at a leave, a hand's child
/// becomes a root and the shape goes with the body.
#[test]
fn a_body_s_drawn_shape_is_logic_s_and_no_edit_puts_anything_under_a_body() {
    let keys = keys();
    let mut w = plane();
    let mut b0 = EntryBuilder::new(&keys, 0);
    let mut b1 = EntryBuilder::new(&keys, 1);
    let k0 = keys.key(0);
    let body = w.body_of(k0).unwrap();
    let shape = body_shape(&w, body);
    let mut f = 1;
    let mut refused = |w: &mut World, b: &mut EntryBuilder, op: pe_world::edit::Op, what: &str| {
        let o = edit(w, f, b, vec![op]);
        assert!(invalid(&o), "{what}: {o:?}");
        f += 1;
    };
    let mut t = *w.store().get::<pe_sim::Transform>(shape).unwrap();
    t.scale = [2.0; 3];
    refused(&mut w, &mut b0, set_row(shape, t), "moving one's own drawn shape");
    let red = pe_world::components::Standard { color: [1.0, 0.0, 0.0, 1.0], ..Default::default() };
    // Its look is editable, as a hand's is (7.5: only the rows that place it are logic's).
    let o = edit(&mut w, 100, &mut b1, vec![set_row(shape, red)]);
    assert!(applied(&o), "{o:?}");
    refused(&mut w, &mut b1, pe_world::edit::Op::Delete { id: pe_world::edit::Target::Existing(shape) }, "deleting it");
    let away = pe_world::edit::Op::Reparent {
        id: pe_world::edit::Target::Existing(shape),
        parent: pe_world::edit::Target::Root,
        index: None,
        keep_world: true,
    };
    refused(&mut w, &mut b0, away, "reparenting it out");
    let copy = pe_world::edit::Op::Copy {
        source: pe_world::edit::Target::Existing(shape),
        new: 0,
        parent: pe_world::edit::Target::Root,
        index: None,
        size: 1,
        of: pe_world::edit::copied_mark(&[shape]),
    };
    refused(&mut w, &mut b0, copy, "copying it");
    let under = pe_world::edit::Op::Create {
        new: 0,
        parent: pe_world::edit::Target::Existing(body),
        index: None,
        rows: vec![],
    };
    refused(&mut w, &mut b0, under, "creating under a body");
    let check = w.script_row_checker();
    assert!(check(pe_sim::ComponentId::TRANSFORM, shape, bytemuck::bytes_of(&t)).is_err(), "no script writes it");
    // Under a hand is still allowed; at the leave that child becomes a root, and the shape goes with the body.
    let left = hands_of(&w, k0)[0];
    let on_hand = pe_world::edit::Op::Create {
        new: 0,
        parent: pe_world::edit::Target::Existing(left),
        index: None,
        rows: vec![],
    };
    let o = edit(&mut w, f, &mut b0, vec![on_hand]);
    assert!(applied(&o), "{o:?}");
    let kid = w.store().children(left).next().expect("the hand's child");
    let report = w.leave(k0, EntryRef(Hash([0x2e; 32]))).expect("a member");
    assert_eq!(report.bodies, [body, shape]);
    assert!(w.store().exists(kid) && w.store().parent(kid).is_none(), "the hand's child is a root");
}

/// pe-review-astra's area 02 §1 (@coordinator-opus's ruling (a)): an edit may put an object under a body's drawn
/// shape, one level below the body, and such an object is its editor's, not logic's. So the body's leave rescues it
/// as it rescues a hand's children: B's props under A's capsule (made there, copied there and reparented there),
/// under A's hand and at the root all stay, at their world poses and with B's claims, and a second world given the
/// same entries and the same leave ends at the same root.
#[test]
fn a_leave_keeps_what_others_put_under_the_body_s_drawn_shape() {
    use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
    use pe_world::edit::{Op, Row, Target};
    let keys = keys();
    let (k0, k1) = (keys.key(0), keys.key(1));
    let start = plane();
    let body = start.body_of(k0).unwrap();
    let shape = body_shape(&start, body);
    let hand = hands_of(&start, k0)[0];
    let row = |c: pe_sim::ComponentId, bytes: &[u8]| Row { component: c, instance: 0, bytes: bytes.to_vec() };
    let prop = |x: f64| {
        let t = pe_sim::Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.2, 0.0])).unwrap());
        let body =
            RigidBody { kind: body_kind::DYNAMIC, grabbable: 1, ..pe_world::components::RigidBody::STATIC_DEFAULT };
        let shape = Collider { kind: shape_kind::BOX, density: 300.0, size: [0.1; 3], ..Collider::default() };
        vec![
            row(pe_sim::ComponentId::TRANSFORM, bytemuck::bytes_of(&t)),
            row(pe_world::components::ids::RIGID_BODY, bytemuck::bytes_of(&body)),
            row(pe_world::components::ids::COLLIDER, bytemuck::bytes_of(&shape)),
        ]
    };
    let create = |new: u32, parent: Target, x: f64| Op::Create { new, parent, index: None, rows: prop(x) };
    // B's entries, kept so a second world can be given the same ones.
    let mut b1 = EntryBuilder::new(&keys, 1);
    let mut entries: Vec<(u64, Class, SignedEntry)> = Vec::new();
    let tx = |ops: Vec<Op>| {
        pe_world::edit::Transaction {
            inline: vec![],
            actor: pe_world::edit::Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        }
        .encode()
    };
    let mut w = start.clone();
    let mut apply =
        |w: &mut World, entries: &mut Vec<(u64, Class, SignedEntry)>, f: u64, class: Class, bytes: Vec<u8>| {
            let e: SignedEntry = b1.next(class, Frame(f), Bytes::from(bytes));
            let o = if class == Class::Edit { w.apply_edit(Frame(f), &e).0 } else { w.apply_input(Frame(f), &e).0 };
            assert!(applied(&o), "frame {f}: {o:?}");
            entries.push((f, class, e));
        };
    let roots = |w: &World| -> Vec<ObjectId> { w.store().roots().collect() };
    let before = roots(&w);
    let ops = vec![
        create(0, Target::Existing(shape), 0.0),
        create(1, Target::Existing(hand), 0.5),
        create(2, Target::Root, 1.0),
        create(3, Target::Root, 1.5),
    ];
    apply(&mut w, &mut entries, 1, Class::Edit, tx(ops));
    let made_at_root: Vec<ObjectId> = roots(&w).into_iter().filter(|r| !before.contains(r)).collect();
    assert_eq!(made_at_root.len(), 2, "two props at the root");
    let made = w.store().children(shape).next().expect("the prop made under the capsule");
    let on_hand = w.store().children(hand).next().expect("the prop under the hand");
    let (root_prop, moving) = (made_at_root[0], made_at_root[1]);
    let copy = Op::Copy {
        source: Target::Existing(root_prop),
        new: 0,
        parent: Target::Existing(shape),
        index: None,
        size: 1,
        of: pe_world::edit::copied_mark(&[root_prop]),
    };
    apply(&mut w, &mut entries, 2, Class::Edit, tx(vec![copy]));
    let reparent =
        Op::Reparent { id: Target::Existing(moving), parent: Target::Existing(shape), index: None, keep_world: true };
    apply(&mut w, &mut entries, 3, Class::Edit, tx(vec![reparent]));
    let under: Vec<ObjectId> = w.store().children(shape).collect();
    assert_eq!(under.len(), 3, "made, copied and reparented under the capsule: {under:?}");
    assert!(under.contains(&made) && under.contains(&moving));
    let props: Vec<ObjectId> = under.iter().copied().chain([on_hand, root_prop]).collect();
    for (i, &p) in props.iter().enumerate() {
        apply(&mut w, &mut entries, 4 + i as u64, Class::Input, Input::Grab { object: p, hand: None }.encode());
    }
    let posed = |w: &World| -> Vec<_> { props.iter().map(|&p| w.store().world_transform(p)).collect() };
    let poses = posed(&w);
    assert!(poses.iter().all(Option::is_some), "{poses:?}");
    let claims = |w: &World| -> Vec<(ObjectId, MemberKey)> {
        w.claims().filter(|(o, _)| props.contains(o)).map(|(o, c)| (o, c.member)).collect()
    };
    assert_eq!(claims(&w).len(), props.len(), "B holds every prop");
    assert!(claims(&w).iter().all(|(_, m)| *m == k1));
    let leave = EntryRef(Hash([0x3e; 32]));
    let report = w.leave(k0, leave).expect("a member");
    assert_eq!(report.bodies, [body, shape], "only the body and its drawn shape go");
    for &p in &props {
        assert!(w.store().exists(p), "{p:?} is still there");
        assert!(report.moved.contains(&p) || p == root_prop, "{p:?} is in the report's moved list: {report:?}");
    }
    for &p in &under {
        assert_eq!(w.store().parent(p), None, "a prop from under the capsule is a root");
    }
    assert_eq!(posed(&w), poses, "every prop keeps its world pose");
    assert_eq!(claims(&w).len(), props.len(), "and B's claims");
    // A second world given the same entries and the same leave ends at the same root.
    let mut w2 = start.clone();
    for (f, class, e) in &entries {
        let o = if *class == Class::Edit { w2.apply_edit(Frame(*f), e).0 } else { w2.apply_input(Frame(*f), e).0 };
        assert!(applied(&o), "{o:?}");
    }
    w2.leave(k0, leave).expect("a member");
    assert_eq!(w2.root_hash(D), w.root_hash(D));
}

/// A dynamic 240 kg platform under nobody, made in genesis (an engine-made object).
fn platform(w: &mut World, id: u128) -> ObjectId {
    use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
    let id = ObjectId::from_u128(id);
    w.create(id, None, MemberKey::LOGIC, pe_world::GENESIS).expect("a platform");
    w.insert(id, pe_sim::Transform::at(Pos::ORIGIN.checked_add(Offset([3.0, 0.15, 0.0])).unwrap())).expect("its place");
    w.insert(
        id,
        RigidBody { kind: body_kind::DYNAMIC, grabbable: 1, ..pe_world::components::RigidBody::STATIC_DEFAULT },
    )
    .expect("its body");
    w.insert(id, Collider { kind: shape_kind::BOX, density: 40.0, size: [1.0, 0.15, 1.0], ..Collider::default() })
        .expect("its shape");
    id
}

/// A ground in a put-back (@vdw-physics, 8.1's `Supports`): the owner's grab of the platform reads the body's ground
/// entry, so a ground only O has (O refuses, W takes) or only W has (O takes, W refuses) is in the reads by its key, and
/// the put-back gives W O's entry; the grab then comes out as in O.
#[test]
fn a_ground_only_one_copy_has_is_read_and_put_back_by_its_key() {
    let keys = keys();
    let mut base = plane();
    let ground = platform(&mut base, 0x6A0);
    let body = base.body_of(keys.key(0)).unwrap();
    base.set_frame(Frame(1));
    let mut grounded = base.clone();
    grounded.write_grounds(&[(body, Some(ground))]);
    let grab = Input::Grab { object: ground, hand: None };
    let tag3 =
        |w: &World| w.table_entries(table::HAND_PACKS).into_iter().filter(|(k, _)| k.len() == 17 && k[16] == 3).count();
    for (o, mut w, refused_in_o) in [(grounded.clone(), base.clone(), true), (base.clone(), grounded.clone(), false)] {
        let b = EntryBuilder::new(&keys, 0);
        let run = |w: &World| {
            let mut w = w.clone();
            w.record_reads(true);
            let out = input(&mut w, 2, &mut b.clone(), &grab).0;
            (out, w.take_reads())
        };
        let (theirs, reads) = run(&o);
        let (mine, w_reads) = run(&w);
        assert_eq!(applied(&theirs), !refused_in_o, "{theirs:?}");
        assert_eq!(applied(&mine), refused_in_o, "{mine:?}");
        if refused_in_o {
            assert_eq!(reason(&theirs), Reason::Supports);
            assert!(reads.contains(&pe_world::Read::Pack(body, 3)), "O read the entry: {reads:?}");
        } else {
            assert!(w_reads.contains(&pe_world::Read::Pack(body, 3)), "W read the entry: {w_reads:?}");
        }
        w.put_back(&o, &reads, &w_reads).expect("put back");
        assert_eq!(tag3(&w), tag3(&o), "W's ground entry is O's");
        let again = input(&mut w, 2, &mut b.clone(), &grab).0;
        assert_eq!(applied(&again), applied(&theirs), "{again:?}");
    }
}

/// A player body's ground (8.1's `Supports`; @world-model's L1 on ba0935d5): written, it is in the hand-packs table
/// under tag 3 and in both hashes, refuses its owner's grab of it, and reaches a joiner through an import, where it
/// refuses the grab too. Past `GROUND_MS` (15 frames at 60 Hz) it leaves the table, the world's roots are again those
/// of a twin that never had it, and another member's grab then takes the platform. (That another member may grab it
/// while it counts is pe-replica players' test; this one doesn't check it.)
#[test]
fn a_ground_is_in_the_root_reaches_a_joiner_refuses_its_owner_s_grab_and_expires() {
    let keys = keys();
    let mut w = plane();
    let ground = platform(&mut w, 0x6A0);
    let mut twin = w.clone();
    let body = w.body_of(keys.key(0)).unwrap();
    w.set_frame(Frame(1));
    twin.set_frame(Frame(1));
    let before = (w.root_hash(D), w.root());
    w.write_grounds(&[(body, Some(ground))]);
    assert_ne!(w.root_hash(D), before.0, "the root covers it");
    assert_ne!(w.root(), before.1, "the older state hash covers it");
    let entries = w.table_entries(table::HAND_PACKS);
    assert_eq!(entries.iter().filter(|(k, _)| k.len() == 17 && k[16] == 3).count(), 1, "one ground under tag 3");
    // An import carries it, and the joiner refuses the owner's grab the same way.
    let mut got = World::new(0, w.blobs().clone()).import(D, &full_import(&w)).expect("an import");
    assert_eq!((got.root_hash(D), got.root()), (w.root_hash(D), w.root()));
    let grab = Input::Grab { object: ground, hand: None };
    let mut b = EntryBuilder::new(&keys, 0);
    assert_eq!(reason(&input(&mut w, 2, &mut b.clone(), &grab).0), Reason::Supports);
    assert_eq!(reason(&input(&mut got, 2, &mut b, &grab).0), Reason::Supports);
    // Its entry stands through frame 1 + 15 (`supports` checks only that the entry is there, not its frame); the end of
    // frame 16 drops it, as it no longer counts at 17, and the roots are then the twin's.
    for f in 2..=15 {
        w.end_frame(Frame(f));
        twin.end_frame(Frame(f));
        assert_eq!(w.table_entries(table::HAND_PACKS).iter().filter(|(k, _)| k.len() == 17).count(), 1, "{f}");
    }
    w.end_frame(Frame(16));
    twin.end_frame(Frame(16));
    assert!(w.table_entries(table::HAND_PACKS).iter().all(|(k, _)| k.len() != 17 || k[16] != 3), "expired");
    assert_eq!((w.root_hash(D), w.root()), (twin.root_hash(D), twin.root()), "the roots of a world that never had it");
    // Once it has expired, another member's grab takes the platform.
    let mut b1 = EntryBuilder::new(&keys, 1);
    assert!(applied(&input(&mut w, 17, &mut b1, &grab).0), "another member's grab takes it");
}

/// A late `BodyHand` pose's preview (`World::preview_pose`, pe-app's coalescer) leaves the hand's row, its offset in the
/// body and the body pack as a step that applied it at its stamp would have at the start of `next`.
#[test]
fn a_previewed_late_body_hand_pose_leaves_the_hand_as_stepping_it_would() {
    let keys = keys();
    let pose = |x| BodyHandPose {
        offset: Offset([x, 1.0, -0.4]),
        rot: [0.0, 0.0, 0.0, 1.0],
        grip: 1.0,
        engaged: true,
        fingers: None,
    };
    let run = |w: &mut World, from: u64, to: u64| {
        for f in from..to {
            w.end_frame(Frame(f));
            w.set_frame(Frame(f + 1));
        }
    };
    for next in [4, 5, 6, 7, 9] {
        let (mut stepped, mut previewed) = (plane(), plane());
        let [left, _] = hands_of(&stepped, keys.key(0))[..] else { panic!("two hands") };
        let body = stepped.body_of(keys.key(0)).unwrap();
        let mut b = EntryBuilder::new(&keys, 0);
        let first: SignedEntry = b.next(
            Class::Input,
            Frame(1),
            Bytes::from(Input::BodyHand { hand: left, poses: vec![pose(0.2)], hold: 0 }.encode()),
        );
        let late: SignedEntry = b.next(
            Class::Input,
            Frame(3),
            Bytes::from(
                Input::BodyHand { hand: left, poses: vec![pose(0.3), pose(0.35), pose(0.4)], hold: 1 }.encode(),
            ),
        );
        for w in [&mut stepped, &mut previewed] {
            run(w, 0, 1);
            assert!(applied(&w.apply_input(Frame(1), &first).0));
            run(w, 1, 3);
        }
        assert!(applied(&stepped.apply_input(Frame(3), &late).0));
        run(&mut stepped, 3, next);
        run(&mut previewed, 3, next);
        assert!(previewed.preview_pose(Frame(3), Frame(next), &late).is_some(), "next {next}");
        let row = |w: &World| *w.store().get::<Hand>(left).unwrap();
        assert_eq!(row(&previewed), row(&stepped), "the row at next {next}");
        assert_eq!(offset(&previewed, left, body), offset(&stepped, left, body), "the offset at next {next}");
        assert!(previewed.preview_pose(Frame(3), Frame(next), &late).is_none(), "once only");
        // The frames after go on alike: the pack, if any is left, writes the same poses.
        run(&mut stepped, next, next + 3);
        run(&mut previewed, next, next + 3);
        assert_eq!(offset(&previewed, left, body), offset(&stepped, left, body), "after next {next}");
        assert_eq!(row(&previewed), row(&stepped));
    }
}

/// A late `Move`'s preview (`World::preview_move`, pe-app's coalescer;
/// @ticket:primordial-engine/coalescer-a-late-move-holds-the-other-player-s-b) leaves the body's row as stepping it at
/// its stamp would have at the start of `next`, at every `next` inside the pack's span and past it (the stick at rest),
/// but for what the step used last frame: the live line's, so the next step's room-scale move and turn are the whole
/// way from what it last applied, taken once. A row already at the stamp or newer isn't previewed again.
#[test]
fn a_previewed_late_move_leaves_the_body_s_row_as_stepping_it_at_its_stamp_would() {
    let keys = keys();
    let walk = |b: ObjectId| Input::Move { body: b, samples: vec![sample([0, 127], 0, [0.0, 1.6, 0.0])], hold: 9 };
    let late = |b: ObjectId| Input::Move {
        body: b,
        samples: vec![
            MoveSample { heading: 300, ..sample([0, 0], 0, [0.2, 1.6, 0.0]) },
            MoveSample { heading: 400, ..sample([40, 0], 0, [0.3, 1.6, 0.0]) },
        ],
        hold: 2,
    };
    for next in 4..=9u64 {
        let (mut stepped, mut previewed) = (plane(), plane());
        let body = stepped.body_of(keys.key(1)).unwrap();
        let mut b = EntryBuilder::new(&keys, 1);
        let first: SignedEntry = b.next(Class::Input, Frame(1), Bytes::from(walk(body).encode()));
        let e: SignedEntry = b.next(Class::Input, Frame(3), Bytes::from(late(body).encode()));
        for w in [&mut stepped, &mut previewed] {
            assert!(applied(&w.apply_input(Frame(1), &first).0));
            w.end_frame(Frame(1));
            w.end_frame(Frame(2));
        }
        assert!(applied(&stepped.apply_input(Frame(3), &e).0));
        for f in 3..next {
            stepped.end_frame(Frame(f));
            previewed.end_frame(Frame(f));
        }
        let live = player(&previewed, body);
        assert_eq!(previewed.preview_move(Frame(3), Frame(next), &e), Some(body), "next {next}");
        let (want, got) = (player(&stepped, body), player(&previewed, body));
        assert_eq!(
            Player { prev_head: live.prev_head, prev_heading: live.prev_heading, ..want },
            got,
            "next {next}: the row as stepping put it, but the live line's last applied head and heading"
        );
        assert_eq!(got.stick, if next - 3 >= u64::from(got.span) { [0, 0] } else { want.stick }, "next {next}");
        assert_eq!(previewed.preview_move(Frame(3), Frame(next), &e), None, "next {next}: already at its stamp");
    }
}

/// A body's first `Move`, previewed late (@world-model's M1): its first sample sets what the step used last frame, as
/// stepping it at its stamp does, so the preview takes no room-scale step from the rig origin. The head's move from
/// there is the stepped line's own, items[last] - samples[0].
#[test]
fn a_previewed_late_first_move_takes_no_room_scale_step_from_the_rig_origin() {
    let keys = keys();
    let first = |b: ObjectId| Input::Move {
        body: b,
        samples: vec![
            MoveSample { heading: 300, ..sample([0, 0], 0, [0.3, 1.6, -0.2]) },
            MoveSample { heading: 400, ..sample([0, 0], 0, [0.35, 1.6, -0.2]) },
        ],
        hold: 2,
    };
    for next in 4..=7u64 {
        let (mut stepped, mut previewed) = (plane(), plane());
        let body = stepped.body_of(keys.key(1)).unwrap();
        let mut b = EntryBuilder::new(&keys, 1);
        let e: SignedEntry = b.next(Class::Input, Frame(3), Bytes::from(first(body).encode()));
        for w in [&mut stepped, &mut previewed] {
            for f in 1..3 {
                w.end_frame(Frame(f));
            }
        }
        assert!(applied(&stepped.apply_input(Frame(3), &e).0));
        for f in 3..next {
            stepped.end_frame(Frame(f));
            previewed.end_frame(Frame(f));
        }
        assert_eq!(previewed.preview_move(Frame(3), Frame(next), &e), Some(body), "next {next}");
        let (want, got) = (player(&stepped, body), player(&previewed, body));
        assert_eq!((got.prev_head, got.prev_heading), ([0.3, 1.6, -0.2], 300), "next {next}: the first sample's");
        assert_eq!(Player { prev_head: got.prev_head, prev_heading: got.prev_heading, ..want }, got, "next {next}");
        let delta = |p: &Player| [p.head_pos[0] - p.prev_head[0], p.head_pos[2] - p.prev_head[2]];
        assert_eq!(delta(&got), [0.35f32 - 0.3, 0.0], "next {next}: the head's move since the first sample, once");
    }
}

/// An admission whose body id is already taken (`World::admission`, M2 F4b) records the member with no body and no
/// hands; its next admission makes both, the hands under the body.
#[test]
fn an_admission_whose_body_id_is_taken_records_the_member_without_a_body() {
    let key = TestKeys::new(9, 1).key(0);
    let mut w = plane();
    assert!(!w.permits(key, 0) && w.body_of(key).is_none(), "a key that isn't a member");
    let taken = ObjectId::body(LINE, key, 0, Frame(4));
    w.create(taken, None, MemberKey::LOGIC, pe_world::GENESIS).unwrap();
    let a = w.admission(LINE, key, perm::EDITOR, Frame(4), Pos::ORIGIN).unwrap();
    assert_eq!((a.hands, a.spawn_failed), (None, Some(WorldError::Duplicate(taken))));
    assert_eq!(w.body_of(key), None);
    assert!(w.store().iter::<Hand>().all(|(_, h)| h.owner != key));
    assert!(w.permits(key, perm::EDITOR), "the member recorded");
    let a = w.admission(LINE, key, perm::EDITOR, Frame(5), Pos::ORIGIN).unwrap();
    let body = w.body_of(key).expect("a body at its next admission");
    assert_eq!(body, ObjectId::body(LINE, key, 0, Frame(5)));
    for h in a.hands.expect("its hands") {
        assert_eq!(w.store().parent(h), Some(body));
    }
}

#[test]
fn a_member_with_no_body_or_hands_has_its_inputs_refused_and_keeps_its_role() {
    let nine = TestKeys::new(9, 1);
    let key = nine.key(0);
    let mut w = plane();
    let taken = ObjectId::body(LINE, key, 0, Frame(4));
    w.create(taken, None, MemberKey::LOGIC, pe_world::GENESIS).unwrap();
    let a = w.admission(LINE, key, perm::ADMIN | perm::EDITOR, Frame(4), Pos::ORIGIN).unwrap();
    assert_eq!(a.hands, None);
    let objects = w.store().objects().collect::<Vec<_>>();
    let mut b = EntryBuilder::new(&nine, 0);
    // The ids its spawn would have made: none exists, or (the body's) isn't a body.
    let [left, right] = [0, 1].map(|side| ObjectId::hand(LINE, key, side, Frame(4)));
    let hp = HandPose { pos: Pos::ORIGIN, rot: [0.0, 0.0, 0.0, 1.0], grip: 0.0, engaged: false, fingers: None };
    let bp = BodyHandPose {
        offset: Offset([0.3, 1.0, -0.4]),
        rot: [0.0, 0.0, 0.0, 1.0],
        grip: 0.0,
        engaged: false,
        fingers: None,
    };
    for (f, i) in [
        Input::Move { body: taken, samples: vec![sample([10, 0], 0, [0.0; 3])], hold: 0 },
        Input::Hand { hand: left, poses: vec![hp], hold: 0 },
        Input::BodyHand { hand: right, poses: vec![bp], hold: 0 },
    ]
    .iter()
    .enumerate()
    {
        let (o, _) = input(&mut w, 5 + f as u64, &mut b, i);
        assert!(matches!(o, Outcome::Refused { .. }), "{i:?}: {o:?}");
    }
    assert!(w.store().objects().eq(objects), "nothing made or removed");
    assert_eq!(w.body_of(key), None);
    // It keeps its role: it is an admin like any other.
    assert!(w.permits(key, perm::ADMIN | perm::EDITOR));
    // A returning member with its body and hands needs no spawn: a spawn point out of range doesn't matter.
    let edge = Pos::at_chunk([i64::MAX, 0, 0]).unwrap().checked_add(Offset([1023.9, 0.0, 0.0])).unwrap();
    let whole = keys().key(1);
    let before = w.store().objects().collect::<Vec<_>>();
    let a = w.admission(LINE, whole, perm::EDITOR, Frame(9), edge).unwrap();
    assert_eq!(a.spawn_failed, None);
    assert!(a.hands.is_some());
    assert!(w.store().objects().eq(before));
}

/// A grabbable ball 0.08 m to the right of `hand`, well within its reach.
fn ball_by(w: &mut World, hand: ObjectId, member: MemberKey, id: u128) -> ObjectId {
    let at = w.snapshot(w.frame()).offset_in(hand, None).unwrap().0;
    let ball = ObjectId::from_u128(id);
    w.create(ball, None, member, pe_world::GENESIS).unwrap();
    let at = Pos::ORIGIN.checked_add(Offset([at[0] + 0.08, at[1], at[2]])).unwrap();
    w.insert(ball, pe_sim::Transform::at(at)).unwrap();
    w.insert(ball, pe_world::components::RigidBody { grabbable: 1, ..pe_world::components::RigidBody::STATIC_DEFAULT })
        .unwrap();
    let shape = pe_world::components::Collider {
        kind: pe_world::components::shape_kind::SPHERE,
        size: [0.05, 0.0, 0.0],
        ..Default::default()
    };
    w.insert(ball, shape).unwrap();
    ball
}

#[test]
fn an_away_entry_shows_the_body_idle_and_lets_go_of_what_it_holds() {
    let keys = keys();
    let mut w = plane();
    let mut b = EntryBuilder::new(&keys, 0);
    let me = keys.key(0);
    let body = w.body_of(me).unwrap();
    let [left, right] = hands_of(&w, me)[..] else { panic!("two hands") };
    // Present: walking, looking aside, hands raised and closed, holding a ball, with packs still to come.
    let head = [0.2, 1.7, -0.1];
    let look = [0.0, 0.38268343, 0.0, 0.9238795];
    let walk =
        Input::Move { body, samples: vec![MoveSample { head_rot: look, ..sample([60, 40], 0, head) }; 4], hold: 3 };
    assert!(applied(&input(&mut w, 1, &mut b, &walk).0));
    let raised = |x| BodyHandPose {
        offset: Offset([x, 1.5, -0.4]),
        rot: [0.0, 0.0, 0.0, 1.0],
        grip: 1.0,
        engaged: true,
        fingers: None,
    };
    for (h, x) in [(left, -0.3), (right, 0.3)] {
        let poses = Input::BodyHand { hand: h, poses: vec![raised(x); 3], hold: 2 };
        assert!(applied(&input(&mut w, 1, &mut b, &poses).0));
    }
    let ball = ball_by(&mut w, left, me, 0xa11);
    assert!(applied(&input(&mut w, 1, &mut b, &Input::Grab { object: ball, hand: Some(left) }).0));
    let their_left = hands_of(&w, keys.key(1))[0];
    let other = ball_by(&mut w, their_left, keys.key(1), 0xa12);
    let mut b1 = EntryBuilder::new(&keys, 1);
    let theirs = Input::Grab { object: other, hand: Some(their_left) };
    assert!(applied(&input(&mut w, 1, &mut b1, &theirs).0));
    w.end_frame(Frame(1));
    let before = player(&w, body);
    assert_eq!(before.away, 0);

    let (o, fp) = input(&mut w, 2, &mut b, &Input::Away { body });
    assert!(applied(&o), "{o:?}");
    assert!(fp.players.contains(&body) && fp.hands.contains(&left) && fp.hands.contains(&right), "{fp:?}");
    let p = player(&w, body);
    assert_eq!(p.away, 1);
    assert_eq!((p.stick, p.jump, p.tracked), ([0, 0], 0, 0), "standing still");
    assert_eq!(p.head_rot, [0.0, 0.0, 0.0, 1.0], "looking ahead");
    assert_eq!(p.head_pos, before.head_pos, "the head stays over the same spot: no room-scale step");
    assert_eq!(p.heading, before.heading, "facing as it was");
    assert!(!w.claims().any(|(o, _)| o == ball), "its hand let go");
    assert!(w.claims().any(|(o, _)| o == other), "another member's hold is theirs");
    for (side, h) in [(0, left), (1, right)] {
        let x = if side == 0 { -0.25 } else { 0.25 };
        assert_eq!(offset(&w, h, body), [x, 1.2, 0.3], "the hand at its rest place on the body");
        let r = *w.store().get::<Hand>(h).unwrap();
        assert_eq!((r.stamp, r.span, r.has_prev, r.grip, r.engaged), (2, 1, 0, 0.0, 0), "a fresh, open hand");
        assert_eq!(w.hand_fingers(h), None);
        assert!(w.hand_pack(h).is_none());
    }
    // The packs it had are gone: later frames leave the body idle.
    for f in 2..8 {
        w.end_frame(Frame(f));
    }
    let p = player(&w, body);
    assert_eq!(p.away, 1);
    assert_eq!(p.stick, [0, 0]);
    assert_eq!(p.head_pos, p.prev_head);
    for (x, h) in [(-0.25, left), (0.25, right)] {
        assert_eq!(offset(&w, h, body), [x, 1.2, 0.3]);
    }
}

#[test]
fn an_away_body_comes_back_with_its_owner_s_next_pose_and_takes_no_grab_until_then() {
    let keys = keys();
    let me = keys.key(0);
    for back in 0..3 {
        let mut w = plane();
        let mut b = EntryBuilder::new(&keys, 0);
        let body = w.body_of(me).unwrap();
        let left = hands_of(&w, me)[0];
        assert!(applied(&input(&mut w, 1, &mut b, &Input::Away { body }).0));
        let ball = ball_by(&mut w, left, me, 0xb0 + back);
        let grab = Input::Grab { object: ball, hand: Some(left) };
        let field = pe_seams::FieldPath { component: pe_world::components::ids::PLAYER.0, field: 14 };
        let away = Reason::Invalid { field: Some(field) };
        assert_eq!(reason(&input(&mut w, 2, &mut b, &grab).0), away, "no grab while away, naming Player's away");
        assert_eq!(player(&w, body).away, 1);
        // Another member's pose input for this body is refused, and brings nothing back.
        let theirs = Input::Move { body, samples: vec![sample([0, 0], 0, [0.0, 1.6, 0.0])], hold: 0 };
        assert_eq!(reason(&input(&mut w, 2, &mut EntryBuilder::new(&keys, 1), &theirs).0), Reason::NotYourHand);
        assert_eq!(player(&w, body).away, 1);
        let pose = BodyHandPose {
            offset: Offset([-0.25, 1.2, 0.3]),
            rot: [0.0, 0.0, 0.0, 1.0],
            grip: 0.0,
            engaged: false,
            fingers: None,
        };
        // A world-frame pose where the hand is (a body hand takes those too).
        let here = w.snapshot(w.frame()).offset_in(left, None).unwrap().0;
        let here = Pos::ORIGIN.checked_add(Offset(here)).unwrap();
        let hp = HandPose { pos: here, rot: [0.0, 0.0, 0.0, 1.0], grip: 0.0, engaged: false, fingers: None };
        let returns = match back {
            0 => Input::Move { body, samples: vec![sample([0, 0], 0, [0.0, 1.6, 0.0])], hold: 0 },
            1 => Input::BodyHand { hand: left, poses: vec![pose], hold: 0 },
            _ => Input::Hand { hand: left, poses: vec![hp], hold: 0 },
        };
        let (o, fp) = input(&mut w, 3, &mut b, &returns);
        assert!(applied(&o), "{o:?}");
        assert!(fp.players.contains(&body), "the return writes the body's row, so its footprint names it ({back})");
        assert_eq!(player(&w, body).away, 0, "back with its owner's input ({back})");
        let o = input(&mut w, 4, &mut b, &grab).0;
        assert!(applied(&o), "and it may grab again ({back}): {o:?}");
    }
}

#[test]
fn an_away_entry_is_its_owner_s_and_round_trips() {
    let keys = keys();
    let mut w = plane();
    let body = w.body_of(keys.key(0)).unwrap();
    let away = Input::Away { body };
    assert_eq!(Input::decode(&away.encode()), Some(away.clone()));
    let mut long = away.encode();
    long.push(0);
    assert_eq!(Input::decode(&long), None, "a trailing byte");
    assert_eq!(away.named_objects(), [body]);
    let mut b1 = EntryBuilder::new(&keys, 1);
    let before = player(&w, body);
    assert_eq!(reason(&input(&mut w, 1, &mut b1, &away).0), Reason::NotYourHand, "another member's body");
    assert_eq!(player(&w, body), before);
    let e: SignedEntry = b1.next(Class::Input, Frame(1), Bytes::from(away.encode()));
    assert_eq!(pe_world::input::input_phase(&e), 1, "with the releases, after the frame's hand inputs");
    // A world with no bodies has nothing to be away with.
    let mut p = pit();
    let root = hands_of(&p, keys.key(0))[0];
    let mut b = EntryBuilder::new(&keys, 0);
    assert!(matches!(input(&mut p, 1, &mut b, &Input::Away { body: root }).0, Outcome::Refused { .. }));
}

#[test]
fn a_late_move_from_before_away_never_previews_over_the_idle_body_and_a_first_move_after_away_takes_no_step() {
    let keys = keys();
    let me = keys.key(0);
    let mut w = plane();
    let mut b = EntryBuilder::new(&keys, 0);
    let body = w.body_of(me).unwrap();
    let walk = |head| Input::Move { body, samples: vec![sample([60, 0], 0, head)], hold: 2 };
    // Away before the body ever moved: its span stays 0, and the entry's stamp is the row's.
    assert!(applied(&input(&mut w, 5, &mut b, &Input::Away { body }).0));
    let p = player(&w, body);
    assert_eq!((p.away, p.stamp, p.span), (1, 5, 0));
    w.end_frame(Frame(5));
    // A late Move stamped before the Away isn't previewed over the idle body; one stamped after it is (a return).
    let stale: SignedEntry = b.next(Class::Input, Frame(3), Bytes::from(walk([0.3, 1.6, 0.0]).encode()));
    let before = player(&w, body);
    assert_eq!(w.preview_move(Frame(3), Frame(7), &stale), None);
    assert_eq!(player(&w, body), before, "still away, standing still");
    let fresh: SignedEntry = b.next(Class::Input, Frame(6), Bytes::from(walk([0.3, 1.6, 0.0]).encode()));
    assert_eq!(w.preview_move(Frame(6), Frame(7), &fresh), Some(body));
    let p = player(&w, body);
    assert_eq!(p.away, 0, "a Move after the Away brings it back");
    // The body's first Move after an Away is still its first: it adopts the head as "used last frame", so it takes
    // no room-scale step from the rig's origin.
    assert_eq!(p.prev_head, [0.3, 1.6, 0.0]);
    // The same with a Move that had come before the Away: the next Move is no first, and keeps the step's history.
    let mut w = plane();
    assert!(applied(&input(&mut w, 1, &mut b, &walk([0.1, 1.6, 0.0])).0));
    assert!(applied(&input(&mut w, 4, &mut b, &Input::Away { body }).0));
    let p = player(&w, body);
    assert_eq!((p.stamp, p.span), (4, 3), "the Away's stamp, the Move's span");
    let late: SignedEntry = b.next(Class::Input, Frame(2), Bytes::from(walk([0.2, 1.6, 0.0]).encode()));
    assert_eq!(w.preview_move(Frame(2), Frame(6), &late), None, "older than the Away");
    assert_eq!(player(&w, body).away, 1);
    // A body that never moved, went away and came back by a hand input: a late Move from before the Away still
    // doesn't preview (the row keeps the Away's stamp).
    let mut w = plane();
    let left = hands_of(&w, me)[0];
    assert!(applied(&input(&mut w, 5, &mut b, &Input::Away { body }).0));
    let pose = BodyHandPose {
        offset: Offset([-0.25, 1.2, 0.3]),
        rot: [0.0, 0.0, 0.0, 1.0],
        grip: 0.0,
        engaged: false,
        fingers: None,
    };
    assert!(applied(&input(&mut w, 6, &mut b, &Input::BodyHand { hand: left, poses: vec![pose], hold: 0 }).0));
    let p = player(&w, body);
    assert_eq!((p.away, p.stamp, p.span), (0, 5, 0));
    let late: SignedEntry = b.next(Class::Input, Frame(4), Bytes::from(walk([0.2, 1.6, 0.0]).encode()));
    assert_eq!(w.preview_move(Frame(4), Frame(7), &late), None, "older than the Away the body came back from");
}

/// (A1) `SetName`: the owner's own body carries the name, near or away; another member's try, and an admin's edit of the
/// row, change nothing; the same name again has no effect; an empty one clears it; and it goes with the body.
#[test]
fn a_player_names_its_own_body_and_nobody_else_can() {
    let keys = keys();
    let (k0, k1) = (keys.key(0), keys.key(1));
    let mut w = plane();
    let (mut b0, mut b1) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let body = w.body_of(k0).unwrap();
    assert!(w.store().registry().get(pe_world::components::ids::PLAYER_NAME).is_none(), "no names, no component");
    fn names(w: &World) -> Vec<(pe_core::MemberKey, &str)> {
        w.player_names().into_iter().filter(|(_, n)| !n.is_empty()).collect()
    }
    let set = |body, name: &str| Input::SetName { body, name: name.as_bytes().to_vec() };
    let ann = set(body, "Zoë 日本");
    assert_eq!(Input::decode(&ann.encode()), Some(ann.clone()));
    assert_eq!(reason(&input(&mut w, 1, &mut b1, &ann).0), Reason::NotYourHand);
    assert_eq!(names(&w), []);
    let (o, fp) = input(&mut w, 1, &mut b0, &ann);
    assert!(applied(&o), "{o:?}");
    assert_eq!(fp.rows, [(body, pe_world::components::ids::PLAYER_NAME)], "a masked replay sees the row");
    assert_eq!(names(&w), [(k0, "Zoë 日本")]);
    assert_eq!(w.player_names().len(), 2, "a player without a name is listed, with none");
    let (again, fp) = input(&mut w, 2, &mut b0, &ann);
    let Outcome::Applied { notes, .. } = &again else { panic!("{again:?}") };
    assert_eq!((notes.len(), fp.rows.len()), (1, 0), "the same name: no effect");
    // No edit writes or removes it: not the owner's, who is an admin here, nor another's.
    let forged = set_row(body, PlayerName::of("Mallory").unwrap());
    let gone = pe_world::edit::Op::RemoveRow {
        id: pe_world::edit::Target::Existing(body),
        component: pe_world::components::ids::PLAYER_NAME,
        instance: 0,
        tag: 0,
    };
    for (f, op) in [(3, forged.clone()), (4, gone)] {
        let o = edit(&mut w, f, &mut b0, vec![op]);
        assert!(matches!(o, Outcome::Refused { reason: Reason::Invalid { .. }, .. }), "{o:?}");
    }
    let o = edit(&mut w, 4, &mut b1, vec![forged]);
    assert!(matches!(o, Outcome::Refused { .. }), "{o:?}");
    assert_eq!(w.player_name(body), Some("Zoë 日本"));
    // Away, it can still be named.
    assert!(applied(&input(&mut w, 5, &mut b0, &Input::Away { body }).0));
    assert!(applied(&input(&mut w, 5, &mut b0, &set(body, "Zoë")).0));
    assert_eq!(w.player_name(body), Some("Zoë"));
    assert_eq!(player(&w, body).away, 1, "a name brings nobody back");
    assert!(applied(&input(&mut w, 6, &mut b0, &set(body, "")).0));
    assert_eq!((w.player_name(body), names(&w)), (None, vec![]));
    let theirs = w.body_of(k1).unwrap();
    assert!(applied(&input(&mut w, 7, &mut b1, &set(theirs, "Zoë")).0));
    assert_eq!(names(&w), [(k1, "Zoë")], "two may use one name, and each is its own body's");
}

#[test]
fn a_name_that_can_t_be_shown_plainly_is_refused() {
    let keys = keys();
    let mut w = plane();
    let mut b = EntryBuilder::new(&keys, 0);
    let body = w.body_of(keys.key(0)).unwrap();
    let long = "é".repeat(PlayerName::MAX_CHARS);
    let mut f = 1;
    let mut give = |w: &mut World, name: &[u8]| {
        f += 1;
        input(w, f, &mut b, &Input::SetName { body, name: name.to_vec() }).0
    };
    assert!(applied(&give(&mut w, long.as_bytes())), "{} characters are fine", PlayerName::MAX_CHARS);
    assert!(applied(&give(&mut w, "🦊".repeat(PlayerName::MAX_CHARS).as_bytes())), "at four bytes each too");
    assert!(applied(&give(&mut w, b"Ann")));
    let bad = ["a\nb", "a\u{7f}", "a\u{85}", "a\u{202e}b", "\u{200f}a", "a\u{2066}", "\u{61c}", "a\u{2028}b"];
    for name in bad.iter().map(|n| n.as_bytes()).chain([format!("{long}e").as_bytes(), &[0xff, b'a'], &[0xc3]]) {
        let o = give(&mut w, name);
        assert_eq!(reason(&o), Reason::Invalid { field: None }, "{name:?}");
    }
    assert_eq!(reason(&give(&mut w, &[b'a'; 129])), Reason::Malformed, "past the row's bytes it doesn't decode");
    assert_eq!(w.player_name(body), Some("Ann"), "a refused name changes nothing");
    let row = PlayerName::of("Ann").unwrap();
    assert!(row.text[3..].iter().all(|&b| b == 0), "one encoding a name");
}
