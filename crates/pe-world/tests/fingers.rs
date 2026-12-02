//! Recorded fingers (world-model.md 8.1, "Fingers"; stage (i)): hand inputs carry per-pose finger sets under tags 9
//! and 10, the root holds each hand's newest set, and a world without fingers keeps every byte and hash it had.

use bytes::Bytes;
use pe_core::{Frame, LineId, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Cut, CutImport, CutRef, DomainId, LeafKey, Outcome, PhysicsImage, Reason, SignedEntry, Tree};
use pe_sim::Transform;
use pe_world::components::Hand;
use pe_world::fingers::{FINGERS_END, FingerSet};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::tree::table;
use pe_world::{BlobStore, BodyHandPose, Footprint, HandPose, Input, World, input_phase, perm};

const LINE: LineId = LineId(pe_core::Hash([7; 32]));
const D: DomainId = DomainId(1);
const ID: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
const HAND: u128 = 3;

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn at(x: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).unwrap()
}

/// A world with one member's free hand (no body): `Hand` inputs.
fn free_hand(keys: &TestKeys) -> World {
    let k = keys.key(0);
    let mut w = World::new(1, BlobStore::default());
    w.set_member(k, perm::EDIT);
    w.create(oid(HAND), None, k, pe_world::GENESIS).unwrap();
    w.insert(oid(HAND), Transform::at(at(0.5))).unwrap();
    w.insert(oid(HAND), Hand { owner: k, ..Hand::default() }).unwrap();
    w
}

/// The plane: each member has a body with its hands as children: `BodyHand` inputs.
fn plane(keys: &TestKeys) -> World {
    let s = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(keys.key(0), perm::ADMIN | perm::EDIT), (keys.key(1), perm::EDIT)],
    };
    m1_session(&s, BlobStore::default()).expect("the plane")
}

fn left_hand(w: &World, keys: &TestKeys) -> ObjectId {
    let mut v: Vec<(ObjectId, u32)> =
        w.store().iter::<Hand>().filter(|(_, h)| h.owner == keys.key(0)).map(|(id, h)| (id, h.side)).collect();
    v.sort_by_key(|x| x.1);
    v[0].0
}

fn send(w: &mut World, f: u64, b: &mut EntryBuilder, i: &Input) -> (Outcome, Footprint) {
    let e: SignedEntry = b.next(Class::Input, Frame(f), Bytes::from(i.encode()));
    w.apply_input(Frame(f), &e)
}

fn ok(o: &(Outcome, Footprint)) {
    assert!(matches!(o.0, Outcome::Applied { .. }), "refused: {:?}", o.0);
}

fn reason(o: &(Outcome, Footprint)) -> Reason {
    match &o.0 {
        Outcome::Refused { reason, .. } => reason.clone(),
        a => panic!("applied: {a:?}"),
    }
}

fn run(w: &mut World, from: u64, to: u64) {
    for f in from..to {
        w.end_frame(Frame(f));
        w.set_frame(Frame(f + 1));
    }
}

fn set(v: u8) -> FingerSet {
    [v; 15]
}

fn pose(x: f64, fingers: Option<FingerSet>) -> HandPose {
    HandPose { pos: at(x), rot: ID, grip: 0.5, engaged: false, fingers }
}

fn body_pose(fingers: Option<FingerSet>) -> BodyHandPose {
    BodyHandPose { offset: Offset([0.1, 1.0, 0.0]), rot: ID, grip: 0.0, engaged: false, fingers }
}

fn hand(poses: Vec<HandPose>) -> Input {
    Input::Hand { hand: oid(HAND), poses, hold: 0 }
}

#[test]
fn the_codec_uses_tags_9_and_10_only_with_sets_and_is_strict() {
    // Without a set: tag 0 and the bytes a hand input always had; with one: tag 9, a mask and the sets.
    let plain = hand(vec![pose(1.0, None), pose(2.0, None)]);
    let with = hand(vec![pose(1.0, Some(set(7))), pose(2.0, None), pose(3.0, Some(set(9)))]);
    let (p, w) = (plain.encode(), with.encode());
    assert_eq!((p[0], w[0]), (0, 9));
    assert_eq!(Input::decode(&p), Some(plain));
    assert_eq!(Input::decode(&w), Some(with.clone()));
    let body = Input::BodyHand { hand: oid(HAND), poses: vec![body_pose(None), body_pose(Some(set(3)))], hold: 1 };
    let bb = body.encode();
    assert_eq!(bb[0], 10);
    assert_eq!(Input::decode(&bb), Some(body.clone()));
    let body_plain = Input::BodyHand { hand: oid(HAND), poses: vec![body_pose(None)], hold: 1 };
    assert_eq!(body_plain.encode()[0], 7);
    // Both are hand inputs: phase 0, before the frame's other entries.
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    for i in [&with, &body] {
        let e = b.next(Class::Input, Frame(0), Bytes::from(i.encode()));
        assert_eq!(input_phase(&e), 0);
    }
    // The finger section sits after the poses, before the hold: 3 poses, mask 0b101.
    let mask_at = w.len() - 1 - 2 * 15 - 2;
    assert_eq!(&w[mask_at..mask_at + 2], &[0b101, 0]);
    // A mask of zero under tag 9 (one meaning, one encoding), a bit past the poses, too few bytes: malformed.
    let mut zero = w[..mask_at].to_vec();
    zero.extend_from_slice(&[0, 0]);
    zero.push(*w.last().unwrap());
    assert_eq!(Input::decode(&zero), None);
    let mut past = w.clone();
    past[mask_at] = 0b1001;
    assert_eq!(Input::decode(&past), None);
    assert_eq!(Input::decode(&w[..w.len() - 2]), None);
}

#[test]
fn a_pose_sets_the_hand_s_fingers_an_unmarked_pose_holds_them_and_the_empty_set_ends_them() {
    let keys = keys();
    let mut w = free_hand(&keys);
    let mut b = EntryBuilder::new(&keys, 0);
    assert_eq!(w.hand_fingers(oid(HAND)), None);
    // Pose 0 carries a set; pose 1 doesn't (it holds it); pose 2 carries another.
    ok(&send(&mut w, 10, &mut b, &hand(vec![pose(1.0, Some(set(5))), pose(2.0, None), pose(3.0, Some(set(6)))])));
    assert_eq!(w.hand_fingers(oid(HAND)), Some(set(5)));
    run(&mut w, 10, 11);
    assert_eq!(w.hand_fingers(oid(HAND)), Some(set(5)), "pose 1 holds the set before it");
    run(&mut w, 11, 12);
    assert_eq!(w.hand_fingers(oid(HAND)), Some(set(6)), "pose 2's set at frame 12");
    // An entry whose first pose has no set holds the hand's.
    ok(&send(&mut w, 20, &mut b, &hand(vec![pose(4.0, None)])));
    assert_eq!(w.hand_fingers(oid(HAND)), Some(set(6)));
    // The empty set ends them; a plain hand input then leaves them ended.
    ok(&send(&mut w, 21, &mut b, &hand(vec![pose(4.0, Some(FINGERS_END))])));
    assert_eq!(w.hand_fingers(oid(HAND)), None);
    ok(&send(&mut w, 22, &mut b, &hand(vec![pose(4.0, None)])));
    assert_eq!(w.hand_fingers(oid(HAND)), None);
}

#[test]
fn a_set_with_some_but_not_all_bytes_255_is_invalid_and_changes_nothing() {
    let keys = keys();
    let mut w = free_hand(&keys);
    let mut b = EntryBuilder::new(&keys, 0);
    ok(&send(&mut w, 1, &mut b, &hand(vec![pose(1.0, Some(set(5)))])));
    let root = w.root();
    let mut bad = set(5);
    bad[7] = 255;
    let r = send(&mut w, 2, &mut b, &hand(vec![pose(1.0, Some(bad))]));
    assert!(matches!(reason(&r), Reason::Invalid { .. }));
    assert_eq!(w.root(), root);
    assert_eq!(w.hand_fingers(oid(HAND)), Some(set(5)));
}

#[test]
fn a_world_without_fingers_keeps_its_hash_and_fingers_change_it() {
    let keys = keys();
    let (mut a, mut c) = (free_hand(&keys), free_hand(&keys));
    let (mut ba, mut bc) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 0));
    // The same poses, one without fingers and one with: the hash differs only by the fingers.
    ok(&send(&mut a, 1, &mut ba, &hand(vec![pose(1.0, None), pose(2.0, None)])));
    ok(&send(&mut c, 1, &mut bc, &hand(vec![pose(1.0, Some(set(4))), pose(2.0, None)])));
    assert_ne!(a.root(), c.root());
    assert_ne!(a.root_hash(D), c.root_hash(D));
    let entries = a.table_entries(table::HAND_PACKS);
    assert!(entries.iter().all(|(k, _)| k.len() == 16), "no finger rows without fingers");
    let entries = c.table_entries(table::HAND_PACKS);
    assert_eq!(entries.iter().filter(|(k, _)| k.len() == 17 && k[16] == 4).count(), 1, "one set under tag 4");
    // Ended, the table is the one a world without fingers has.
    run(&mut a, 1, 3);
    run(&mut c, 1, 3);
    ok(&send(&mut c, 3, &mut bc, &hand(vec![pose(2.0, Some(FINGERS_END))])));
    ok(&send(&mut a, 3, &mut ba, &hand(vec![pose(2.0, None)])));
    assert!(c.table_entries(table::HAND_PACKS).iter().all(|(k, _)| k.len() == 16), "no finger row once ended");
    // Once the last packs have run out, the two tables are the same.
    run(&mut a, 3, 4);
    run(&mut c, 3, 4);
    assert_eq!(c.table_entries(table::HAND_PACKS), a.table_entries(table::HAND_PACKS));
}

/// Every object and table of `target`, and its config, as records.
fn full_import(target: &World) -> CutImport {
    let t = target.tree(D);
    let mut keys: Vec<LeafKey> = target.store().objects().iter().map(|&id| LeafKey::Object(id)).collect();
    keys.extend((0..table::COUNT as u8).map(LeafKey::Table));
    keys.push(LeafKey::Config);
    let physics =
        PhysicsImage { domain: D, frame: target.frame(), global: pe_core::Hash::ZERO, bytes: Default::default() };
    CutImport {
        blobs: vec![],
        cut: Cut { at: CutRef { line: target.line(), height: 0, frame: target.frame() }, heads: Vec::new() },
        target_root: t.root(),
        records: t.export(&keys),
        absent: Vec::new(),
        physics: Some(physics),
    }
}

/// A state taken in the middle of a pack (a body-hand pack, so its pending table is the root's body packs) and
/// restored, by a clone or by an import, steps on to the same fingers as the unbroken run (@fable-reviewer's point 4).
#[test]
fn a_state_restored_mid_pack_steps_on_to_the_same_fingers() {
    let keys = keys();
    let mut w = plane(&keys);
    let mut b = EntryBuilder::new(&keys, 0);
    let left = left_hand(&w, &keys);
    let poses = vec![body_pose(Some(set(1))), body_pose(None), body_pose(Some(set(2))), body_pose(Some(set(3)))];
    ok(&send(&mut w, 1, &mut b, &Input::BodyHand { hand: left, poses, hold: 0 }));
    run(&mut w, 1, 2);
    // Mid-pack: frame 2 has pose 1's (held) set; poses 2 and 3 are still pending.
    assert_eq!(w.hand_fingers(left), Some(set(1)));
    let mut clone = w.clone();
    let mut joined = World::new(0, w.blobs().clone()).import(D, &full_import(&w)).expect("an import");
    assert_eq!(joined.root_hash(D), w.root_hash(D));
    for v in [&mut w, &mut clone, &mut joined] {
        run(v, 2, 3);
        assert_eq!(v.hand_fingers(left), Some(set(2)));
        run(v, 3, 4);
        assert_eq!(v.hand_fingers(left), Some(set(3)));
    }
    assert_eq!(clone.root_hash(D), w.root_hash(D));
    assert_eq!(joined.root_hash(D), w.root_hash(D));
}

/// Two worlds given the same entries hold the same fingers and the same root.
#[test]
fn the_same_entries_give_the_same_fingers() {
    let keys = keys();
    let (mut a, mut c) = (plane(&keys), plane(&keys));
    let (mut ba, mut bc) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 0));
    let left = left_hand(&a, &keys);
    for (w, b) in [(&mut a, &mut ba), (&mut c, &mut bc)] {
        let poses = vec![body_pose(Some(set(9))), body_pose(Some(set(10)))];
        ok(&send(w, 1, b, &Input::BodyHand { hand: left, poses, hold: 2 }));
        run(w, 1, 5);
    }
    assert_eq!(a.hand_fingers(left), Some(set(10)));
    assert_eq!(a.hand_fingers(left), c.hand_fingers(left));
    assert_eq!(a.root_hash(D), c.root_hash(D));
}

/// A late finger entry's preview (`World::preview_pose`, pe-app's coalescer) leaves the hand's fingers, as well as its
/// row and target, as stepping it at its stamp would at the start of `next`: inside the pack, in its hold and past
/// it (@fable-reviewer's F3).
#[test]
fn a_previewed_late_finger_entry_leaves_the_fingers_as_stepping_it_would() {
    let keys = keys();
    let poses = vec![pose(1.0, Some(set(1))), pose(1.5, None), pose(2.0, Some(set(2))), pose(2.5, Some(set(3)))];
    for next in [4, 5, 6, 7, 8, 9, 12] {
        let mut stepped = free_hand(&keys);
        let mut previewed = free_hand(&keys);
        let mut b = EntryBuilder::new(&keys, 0);
        let first = b.next(Class::Input, Frame(0), Bytes::from(hand(vec![pose(0.6, Some(set(7)))]).encode()));
        let late_input = Input::Hand { hand: oid(HAND), poses: poses.clone(), hold: 2 };
        let late = b.next(Class::Input, Frame(0), Bytes::from(late_input.encode()));
        for w in [&mut stepped, &mut previewed] {
            run(w, 0, 1);
            ok(&w.apply_input(Frame(1), &first));
            run(w, 1, 3);
        }
        ok(&stepped.apply_input(Frame(3), &late));
        run(&mut stepped, 3, next);
        run(&mut previewed, 3, next);
        assert_eq!(previewed.hand_fingers(oid(HAND)), Some(set(7)), "before the preview, the older set");
        assert!(previewed.preview_pose(Frame(3), Frame(next), &late).is_some(), "next {next}");
        assert_eq!(previewed.hand_fingers(oid(HAND)), stepped.hand_fingers(oid(HAND)), "the fingers at next {next}");
        assert_eq!(previewed.store().world_transform(oid(HAND)), stepped.store().world_transform(oid(HAND)));
        // And they step on alike.
        run(&mut stepped, next, next + 3);
        run(&mut previewed, next, next + 3);
        assert_eq!(previewed.hand_fingers(oid(HAND)), stepped.hand_fingers(oid(HAND)), "after next {next}");
    }
}

/// No edit can remove a hand, alone or with a deleted ancestor (the whole delete is refused), so a hand goes only by
/// its member's leave (or a put-back's copy, which copies its finger row with it). The leave takes the hand's finger
/// set: the table is empty and the root equals a world whose hand never had fingers (@engine-architect's Low).
#[test]
fn a_hand_goes_only_by_the_leave_and_takes_its_fingers_with_it() {
    use pe_world::edit::{Actor, Op, Target, Transaction};
    const PARENT: u128 = 9;
    let keys = keys();
    let parented = || {
        let k = keys.key(0);
        let mut w = World::new(1, BlobStore::default());
        w.set_member(k, perm::EDIT);
        w.create(oid(PARENT), None, k, pe_world::GENESIS).unwrap();
        w.insert(oid(PARENT), Transform::at(at(0.0))).unwrap();
        w.create(oid(HAND), Some(oid(PARENT)), k, pe_world::GENESIS).unwrap();
        w.insert(oid(HAND), Transform::local([0.5, 0.0, 0.0])).unwrap();
        w.insert(oid(HAND), Hand { owner: k, ..Hand::default() }).unwrap();
        w
    };
    let (mut with, mut without) = (parented(), parented());
    let (mut a, mut c) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 0));
    ok(&send(&mut with, 1, &mut a, &hand(vec![pose(1.0, Some(set(5)))])));
    ok(&send(&mut without, 1, &mut c, &hand(vec![pose(1.0, None)])));
    run(&mut with, 1, 3);
    run(&mut without, 1, 3);
    assert_eq!(with.hand_fingers(oid(HAND)), Some(set(5)));
    let tx = |id: u128| Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: None,
        preconditions: vec![],
        ops: vec![Op::Delete { id: Target::Existing(oid(id)) }],
        blobs: vec![],
    };
    for id in [HAND, PARENT] {
        let e = a.next(Class::Edit, Frame(3), Bytes::from(tx(id).encode()));
        let (o, _) = with.apply_edit(Frame(3), &e);
        assert!(matches!(o, Outcome::Refused { .. }), "deleting {id}: {o:?}");
    }
    let gone = pe_core::EntryRef(pe_core::Hash([3; 32]));
    for w in [&mut with, &mut without] {
        w.leave(keys.key(0), gone).expect("the leave");
        assert!(!w.store().exists(oid(HAND)));
        run(w, 3, 4);
    }
    assert_eq!(with.hand_fingers(oid(HAND)), None);
    assert!(with.table_entries(table::HAND_PACKS).is_empty());
    assert_eq!(with.root_hash(D), without.root_hash(D));
}
