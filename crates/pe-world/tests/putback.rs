//! Put-back (pe-world `putback`, the single-pass merge's copy of the records an entry read from O into W): rows,
//! records, a deleted object brought back, an object O deleted taken from W, parents and places, poses, claims, the
//! order, scans' whole ranges, and ruling A's detach of W-only objects.

use std::collections::BTreeSet;

use bytes::Bytes;
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Hash, Outcome, Reason, SignedEntry};
use pe_sim::{Component, ComponentDesc, ComponentId, FieldDesc, FieldKind, Transform};
use pe_world::components::{Name, Protection};
use pe_world::edit::{Actor, AssetTarget, Op, Precondition, Row, Target, Transaction};
use pe_world::script::{MAX_SCRIPTS, pack_source, script_component_id, tag_desc};
use pe_world::shader::{Input, Inputs, Shader, What};
use pe_world::{BlobRef, BlobStore, Caps, Claim, Footprint, GENESIS, PutBack, Read, World, WorldError, perm};

fn oid(k: u128) -> ObjectId {
    ObjectId::from_u128(k)
}

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

fn edit(w: &mut World, b: &mut EntryBuilder, ops: Vec<Op>) {
    let t =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    let e = b.next(Class::Edit, Frame(1), Bytes::from(t.encode()));
    let (o, _) = w.apply_edit(Frame(1), &e);
    assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
}

/// O as it was: roots 1 (holding 2 and 3, in that order) and 5 (holding 6), each with a transform and a name.
fn base() -> World {
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys().key(0), perm::EDITOR);
    w.set_member(keys().key(1), perm::EDITOR);
    let owner = MemberKey([1; 32]);
    for (id, parent) in [(1, None), (2, Some(1)), (3, Some(1)), (5, None), (6, Some(5))] {
        w.create(oid(id), parent.map(oid), owner, GENESIS).expect("created");
        let at = match parent {
            Some(_) => Transform::local([0.0, 0.5, id as f64]),
            None => Transform::at(Pos::ORIGIN.checked_add(Offset([id as f64, 0.0, 0.0])).unwrap()),
        };
        w.insert(oid(id), at).expect("transform");
        let text = w.blobs().put(format!("o{id}").as_bytes());
        w.insert(oid(id), Name { text }).expect("name");
    }
    w.settle_apart_anew();
    w
}

fn claim(w: &World, id: u128) -> Option<Claim> {
    w.claims().find(|&(o, _)| o == oid(id)).map(|(_, c)| c)
}

fn rename(w: &mut World, id: u128, to: &str) {
    let text = w.blobs().put(to.as_bytes());
    w.insert(oid(id), Name { text }).expect("name");
}

/// Every record of `ids` either world has: what an object-wide put-back of them reads.
fn all(o: &World, w: &World, ids: &[u128]) -> Vec<Read> {
    let mut out = Vec::new();
    for &k in ids {
        let x = oid(k);
        out.extend([Read::Exists(x), Read::Row(x, ComponentId::NODE), Read::Children(x), Read::Claim(x)]);
        for world in [o, w] {
            out.extend(world.store().object_rows(x).into_iter().map(|(c, ..)| Read::Row(x, c)));
        }
    }
    out
}

fn objects(reads: &[Read]) -> BTreeSet<ObjectId> {
    reads.iter().filter_map(Read::object).collect()
}

#[test]
fn rows_and_a_deleted_object_come_back_exactly() {
    let o = base();
    let mut w = o.clone();
    let mut b = EntryBuilder::new(&keys(), 0);
    rename(&mut w, 2, "renamed in W");
    edit(&mut w, &mut b, vec![Op::Delete { id: Target::Existing(oid(3)) }]);
    assert!(w.tombstone(oid(3)).is_some());
    assert_ne!(w.root(), o.root());
    let put = w.put_back(&o, &all(&o, &w, &[3, 2]), &[]).expect("put back");
    let fp = put.footprint;
    assert_eq!(w.root(), o.root(), "W is O again");
    assert!(w.tombstone(oid(3)).is_none());
    assert_eq!(fp.created, [oid(3)]);
    assert!(fp.rows.contains(&(oid(2), Name::ID)));
    assert_eq!(w.store().children(oid(1)).collect::<Vec<_>>(), [oid(2), oid(3)], "3 back in its place");
}

#[test]
fn an_object_o_deleted_goes_from_w_and_its_w_child_becomes_a_root() {
    let mut o = base();
    let mut b = EntryBuilder::new(&keys(), 0);
    let mut w = o.clone();
    edit(&mut o, &mut b, vec![Op::Delete { id: Target::Existing(oid(6)) }]);
    w.create(oid(7), Some(oid(6)), MemberKey([1; 32]), GENESIS).expect("created");
    w.insert(oid(7), Transform::local([0.0, 1.0, 0.0])).expect("transform");
    let seven = w.store().world_transform(oid(7));
    let put = w.put_back(&o, &[Read::Exists(oid(6))], &[]).expect("put back");
    let fp = put.footprint;
    assert_eq!(put.detached, [oid(7)], "B is told (9.3: a removal copied from O, a tombstone included)");
    assert!(!w.store().exists(oid(6)));
    assert_eq!(w.tombstone(oid(6)), o.tombstone(oid(6)));
    assert_eq!(w.store().parent(oid(7)), None, "W's child is orphaned");
    assert_eq!(w.store().world_transform(oid(7)), seven, "where it was");
    assert_eq!(fp.removed, [oid(6)]);
    assert_eq!(fp.reparented, [(oid(7), true)]);
}

/// @design-reviewer's F1: a removal's W child that is a removal itself goes too, and isn't reported as kept.
#[test]
fn a_removal_s_child_that_is_removed_too_is_not_reported_detached() {
    let mut o = base();
    o.create(oid(7), Some(oid(6)), MemberKey([1; 32]), GENESIS).expect("created");
    o.insert(oid(7), Transform::local([0.0, 1.0, 0.0])).expect("transform");
    let mut w = o.clone();
    let mut b = EntryBuilder::new(&keys(), 0);
    edit(&mut o, &mut b, vec![Op::Delete { id: Target::Existing(oid(6)) }]);
    assert!(!o.store().exists(oid(7)));
    let put = w.put_back(&o, &[Read::Exists(oid(6)), Read::Exists(oid(7))], &[]).expect("put back");
    assert_eq!(put.detached, []);
    assert!(!w.store().exists(oid(6)) && !w.store().exists(oid(7)));
    assert_eq!(w.tombstone(oid(7)), o.tombstone(oid(7)));
    assert_eq!(put.footprint.removed, [oid(6), oid(7)]);
    assert_eq!(put.footprint.reparented, [], "7 is removed, not moved");
}

#[test]
fn only_the_records_read_come_back() {
    let o = base();
    let mut w = o.clone();
    w.insert(oid(1), Transform::at(Pos::ORIGIN.checked_add(Offset([9.0, 0.0, 0.0])).unwrap())).expect("moved");
    rename(&mut w, 2, "painted in W");
    // 2's parent link and transform were read: both equal O's already, so nothing changes, and 2 moves with 1.
    let reads = [Read::Row(oid(2), ComponentId::NODE), Read::Row(oid(2), Transform::ID)];
    let fp = w.put_back(&o, &reads, &[]).expect("put back").footprint;
    assert_eq!(fp, Footprint::default());
    assert_ne!(w.store().world_transform(oid(2)), o.store().world_transform(oid(2)));
    assert_ne!(w.store().get::<Name>(oid(2)), o.store().get::<Name>(oid(2)), "the name wasn't read: B's stays");
    // With 1's transform read too, 2 is where O has it, and still B's name.
    let fp = w.put_back(&o, &[Read::Row(oid(1), Transform::ID)], &[]).expect("put back").footprint;
    assert_eq!(fp.rows, [(oid(1), Transform::ID)]);
    assert_eq!(w.store().world_transform(oid(2)), o.store().world_transform(oid(2)));
    assert_ne!(w.store().get::<Name>(oid(2)), o.store().get::<Name>(oid(2)));
}

#[test]
fn a_parent_link_read_takes_the_child_back_to_its_place() {
    let o = base();
    let mut w = o.clone();
    let mut b = EntryBuilder::new(&keys(), 0);
    let ops = vec![Op::Reparent {
        id: Target::Existing(oid(2)),
        parent: Target::Existing(oid(5)),
        index: None,
        keep_world: true,
    }];
    edit(&mut w, &mut b, ops);
    let fp = w.put_back(&o, &all(&o, &w, &[1, 2, 5]), &[]).expect("put back").footprint;
    assert_eq!(w.store().children(oid(1)).collect::<Vec<_>>(), [oid(2), oid(3)]);
    assert_eq!(w.store().children(oid(5)).collect::<Vec<_>>(), [oid(6)]);
    assert_eq!(fp.reparented, [(oid(2), true)]);
    assert_eq!(w.root(), o.root());
}

#[test]
fn a_claim_becomes_o_s() {
    let mut o = base();
    let mut w = o.clone();
    let held = Claim { hand: oid(5), member: MemberKey([2; 32]), since: Frame(0), until: Frame(100) };
    w.set_claim(oid(2), held).expect("claim");
    let put = w.put_back(&o, &[Read::Claim(oid(2))], &[]).expect("put back");
    assert_eq!(claim(&w, 2), None, "B's grab in W ends");
    assert_eq!(put.released, [(oid(2), held.member)], "and B is told");
    assert_eq!(put.footprint.grabs, []);
    o.set_claim(oid(3), held).expect("claim");
    let put = w.put_back(&o, &[Read::Claim(oid(3))], &[]).expect("put back");
    assert_eq!(claim(&w, 3), Some(held));
    assert_eq!(put.footprint.grabs, [oid(3)]);
    assert_eq!(w.root(), o.root());
}

#[test]
fn the_order_of_the_set_does_not_matter() {
    let o = base();
    let mut w = o.clone();
    let mut b = EntryBuilder::new(&keys(), 0);
    rename(&mut w, 6, "renamed in W");
    edit(&mut w, &mut b, vec![Op::Delete { id: Target::Existing(oid(1)) }]);
    let mut a = w.clone();
    let mut z = w.clone();
    let mut reads = all(&o, &w, &[1, 2, 3, 6, 6]);
    let fa = a.put_back(&o, &reads, &[]).expect("put back");
    reads.reverse();
    let fz = z.put_back(&o, &[], &reads).expect("put back");
    assert_eq!(a.root(), z.root());
    assert_eq!(fa, fz);
    assert_eq!(fa.footprint.created, [oid(1), oid(2), oid(3)], "ancestors first");
    assert_eq!(a.root(), o.root());
}

/// An edit by `b`'s member. Each `Name` it writes carries its text inline, as an edit must (3.4).
fn signed(b: &mut EntryBuilder, preconditions: Vec<Precondition>, ops: Vec<(Op, Option<Vec<u8>>)>) -> SignedEntry {
    let inline = ops.iter().filter_map(|(_, t)| t.clone()).collect();
    let ops = ops.into_iter().map(|(op, _)| op).collect();
    let t = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops, blobs: vec![] };
    b.next(Class::Edit, Frame(1), Bytes::from(t.encode()))
}

/// A `SetRow` naming `id` `to`, with the name's bytes for the edit's inline blobs.
fn rename_op(w: &World, id: u128, to: &str) -> (Op, Option<Vec<u8>>) {
    let text = w.blobs().put(to.as_bytes());
    let row = Row { component: Name::ID, instance: 0, bytes: bytemuck::bytes_of(&Name { text }).to_vec() };
    (Op::SetRow { id: Target::Existing(oid(id)), row }, Some(to.as_bytes().to_vec()))
}

fn plain(op: Op) -> (Op, Option<Vec<u8>>) {
    (op, None)
}

/// One of the others' final entries in the single-pass merge: applied in O with its reads recorded (`R`), then tried
/// on a copy of W under O's caps, with its reads recorded too (`R_W`). If W's verdict differs, `R ∪ R_W` is put back
/// from O as it was before the entry, and the entry is applied again in W, which must give O's verdict. Returns `R`,
/// the put-back if one happened, and O's verdict.
fn merge_any(o: &mut World, w: &mut World, e: &SignedEntry) -> (Vec<Read>, Option<PutBack>, Outcome) {
    let before = o.clone();
    o.record_reads(true);
    let (theirs, _) = o.apply_edit(Frame(1), e);
    let reads = o.take_reads();
    o.record_reads(false);
    let caps = Caps::of(&theirs);
    let mut trial = w.clone();
    trial.record_reads(true);
    let first = trial.apply_edit_with(Frame(1), e, caps.clone()).0;
    let w_reads = trial.take_reads();
    trial.record_reads(false);
    if first.agrees(&theirs) {
        *w = trial;
        return (reads, None, theirs);
    }
    let put = w.put_back(&before, &reads, &w_reads).expect("put back");
    let (again, _) = w.apply_edit_with(Frame(1), e, caps);
    assert!(again.agrees(&theirs), "after the put-back W gives O's verdict: {again:?}, {theirs:?}");
    (reads, Some(put), theirs)
}

/// [`merge_any`], for an entry O applies.
fn merge(o: &mut World, w: &mut World, e: &SignedEntry) -> (Vec<Read>, Option<PutBack>) {
    let (reads, put, theirs) = merge_any(o, w, e);
    assert!(matches!(theirs, Outcome::Applied { .. }), "O applies the entry: {theirs:?}");
    (reads, put)
}

#[test]
fn a_stale_precondition_in_w_is_put_back_and_the_entry_applies() {
    let mut o = base();
    let mut w = o.clone();
    let mut b = EntryBuilder::new(&keys(), 0);
    let mut them = EntryBuilder::new(&keys(), 1);
    let mine = signed(&mut b, vec![], vec![rename_op(&w, 2, "B's")]);
    let (mine, _) = w.apply_edit(Frame(1), &mine);
    assert!(matches!(mine, Outcome::Applied { .. }), "{mine:?}");
    let guard = Precondition::Version { id: oid(2), component: Name::ID, instance: 0, is: GENESIS };
    let e = signed(&mut them, vec![guard], vec![rename_op(&o, 2, "C's")]);
    let (reads, put) = merge(&mut o, &mut w, &e);
    assert!(put.is_some(), "B's rename made it stale in W");
    assert!(reads.contains(&Read::Row(oid(2), Name::ID)));
    let read = objects(&reads);
    assert!(!read.contains(&oid(5)) && !read.contains(&oid(6)), "bounded: the other root isn't read: {reads:?}");
    assert_eq!(w.store().get::<Name>(oid(2)), o.store().get::<Name>(oid(2)));
}

#[test]
fn an_object_b_deleted_comes_back_for_an_entry_that_needs_it() {
    let mut o = base();
    let mut w = o.clone();
    let mut b = EntryBuilder::new(&keys(), 0);
    let mut them = EntryBuilder::new(&keys(), 1);
    edit(&mut w, &mut b, vec![Op::Delete { id: Target::Existing(oid(3)) }]);
    let e = signed(&mut them, vec![], vec![rename_op(&o, 3, "C's")]);
    let (_, put) = merge(&mut o, &mut w, &e);
    assert!(put.is_some());
    assert!(w.store().exists(oid(3)) && w.tombstone(oid(3)).is_none());
    assert_eq!(w.store().parent(oid(3)), Some(oid(1)));
}

#[test]
fn a_cycle_b_made_is_put_back_through_the_parent_chain() {
    let mut o = base();
    let mut w = o.clone();
    let mut b = EntryBuilder::new(&keys(), 0);
    let mut them = EntryBuilder::new(&keys(), 1);
    let under = |id, parent| Op::Reparent {
        id: Target::Existing(oid(id)),
        parent: Target::Existing(oid(parent)),
        index: None,
        keep_world: true,
    };
    edit(&mut w, &mut b, vec![under(1, 6)]);
    let e = signed(&mut them, vec![], vec![plain(under(5, 2))]);
    let mut trial = w.clone();
    assert!(matches!(trial.apply_edit(Frame(1), &e).0, Outcome::Refused { reason: Reason::Cycle, .. }));
    let (reads, put) = merge(&mut o, &mut w, &e);
    assert!(put.is_some());
    let read = objects(&reads);
    assert!(read.contains(&oid(1)) && read.contains(&oid(2)) && read.contains(&oid(5)), "{reads:?}");
    assert_eq!(w.store().parent(oid(5)), Some(oid(2)));
    assert_eq!(w.store().parent(oid(1)), None, "1 was on the chain the entry read, so it is O's again");
}

#[test]
fn a_hold_b_has_in_w_is_put_back_for_a_delete() {
    let mut o = base();
    let mut w = o.clone();
    let mut them = EntryBuilder::new(&keys(), 1);
    let held = Claim { hand: oid(5), member: keys().key(0), since: Frame(0), until: Frame(100) };
    w.set_claim(oid(6), held).expect("B holds 6");
    let e = signed(&mut them, vec![], vec![plain(Op::Delete { id: Target::Existing(oid(6)) })]);
    let (_, put) = merge(&mut o, &mut w, &e);
    let put = put.expect("B's hold refused the delete in W");
    assert_eq!(put.released, [(oid(6), held.member)]);
    assert!(!w.store().exists(oid(6)));
    assert_eq!(claim(&w, 6), None);
}

#[test]
fn an_entry_with_the_same_verdict_needs_no_put_back() {
    let mut o = base();
    let mut w = o.clone();
    let mut them = EntryBuilder::new(&keys(), 1);
    rename(&mut w, 6, "B's");
    let e = signed(&mut them, vec![], vec![rename_op(&o, 2, "C's")]);
    let (_, put) = merge(&mut o, &mut w, &e);
    assert!(put.is_none());
    assert_ne!(w.store().get::<Name>(oid(6)), o.store().get::<Name>(oid(6)), "B's own change stays");
}

/// @design-reviewer's r8 H1: B holds two objects under 1; the final delete's held-subtree scan stops at the first in
/// W, but while recording it reads them all, so both holds end, and the delete applies. B's unrelated hold on 5,
/// moved in W, stays as W's.
#[test]
fn every_hold_under_a_deleted_object_ends_not_only_the_first() {
    let mut o = base();
    let mut w = o.clone();
    let mut them = EntryBuilder::new(&keys(), 1);
    let held = Claim { hand: oid(9), member: keys().key(0), since: Frame(0), until: Frame(100) };
    for id in [2, 3, 5] {
        w.set_claim(oid(id), held).expect("B holds it");
    }
    w.insert(oid(5), Transform::at(Pos::ORIGIN.checked_add(Offset([7.0, 0.0, 0.0])).unwrap())).expect("moved");
    let five = (w.store().get::<Transform>(oid(5)).copied(), w.store().parent(oid(5)));
    let e = signed(&mut them, vec![], vec![plain(Op::Delete { id: Target::Existing(oid(1)) })]);
    let (_, put) = merge(&mut o, &mut w, &e);
    let put = put.expect("B's holds refused the delete in W");
    assert_eq!(put.released, [(oid(2), held.member), (oid(3), held.member)]);
    assert!(!w.store().exists(oid(1)));
    assert_eq!(claim(&w, 5), Some(held), "the unrelated hold stays");
    assert_eq!((w.store().get::<Transform>(oid(5)).copied(), w.store().parent(oid(5))), five, "and where B put it");
}

/// Case (b) and ruling A: B makes 7 under 1 and holds it. The final delete of 1 reaches 7 as a descendant in W, so 7
/// is detached, a root where it was, and keeps B's hold; the delete then comes out as in O.
#[test]
fn a_w_only_object_under_a_deleted_one_is_detached_and_kept() {
    let mut o = base();
    let mut w = o.clone();
    let mut them = EntryBuilder::new(&keys(), 1);
    w.create(oid(7), Some(oid(1)), MemberKey([1; 32]), GENESIS).expect("created");
    w.insert(oid(7), Transform::local([0.0, 2.0, 0.0])).expect("transform");
    let held = Claim { hand: oid(9), member: keys().key(0), since: Frame(0), until: Frame(100) };
    w.set_claim(oid(7), held).expect("B holds 7");
    let seven = w.store().world_transform(oid(7));
    let e = signed(&mut them, vec![], vec![plain(Op::Delete { id: Target::Existing(oid(1)) })]);
    let (_, put) = merge(&mut o, &mut w, &e);
    let put = put.expect("B's hold on 7 refused the delete in W");
    assert_eq!(put.detached, [oid(7)]);
    assert_eq!(put.released, []);
    assert!(!w.store().exists(oid(1)));
    assert!(w.store().exists(oid(7)) && w.store().parent(oid(7)).is_none());
    assert_eq!(w.store().world_transform(oid(7)), seven);
    assert_eq!(claim(&w, 7), Some(held), "a detached object keeps B's hold");
}

/// Ruling A's TooDeep case: B builds a chain under 3 past the depth limit, and paints 2. The final reparent of 1
/// under 6 applies in O; in W the chain makes it too deep, so the chain is detached; B's paint on 2 survives.
#[test]
fn a_w_only_chain_that_makes_a_reparent_too_deep_is_detached() {
    let mut o = base();
    let mut w = o.clone();
    let mut them = EntryBuilder::new(&keys(), 1);
    let mut parent = oid(3);
    // The deepest object sits at the limit's last level in W (1 a root); under 6, 1 sits two levels lower.
    for k in 0..pe_world::DEPTH_LIMIT as u128 - 2 {
        let id = oid(1000 + k);
        w.create(id, Some(parent), MemberKey([1; 32]), GENESIS).expect("created");
        parent = id;
    }
    rename(&mut w, 2, "B's paint");
    let e = signed(
        &mut them,
        vec![],
        vec![plain(Op::Reparent {
            id: Target::Existing(oid(1)),
            parent: Target::Existing(oid(6)),
            index: None,
            keep_world: true,
        })],
    );
    let mut trial = w.clone();
    assert!(matches!(trial.apply_edit(Frame(1), &e).0, Outcome::Refused { reason: Reason::TooDeep { .. }, .. }));
    let (_, put) = merge(&mut o, &mut w, &e);
    let put = put.expect("the chain made it too deep in W");
    assert_eq!(put.detached, [oid(1000)]);
    assert_eq!(w.store().parent(oid(1)), Some(oid(6)));
    assert_eq!(w.store().parent(oid(1000)), None);
    assert_ne!(w.store().get::<Name>(oid(2)), o.store().get::<Name>(oid(2)), "B's paint survives");
}

/// X deleted by one delete in O and by another in W (@coordinator-opus): B deletes 3, then the others'
/// delete of 1 takes 1, 2 and 3 in O but only 1 and 2 in W, so 3's tombstones name different deletes. Their final
/// undelete of 1 restores 1, 2 and 3 in O and 1 and 2 in W. An undelete's verdict lists no objects (`created` is only
/// a create op's), so the verdicts match: no merge fault and no put-back, and B's own delete of 3 stands in W.
#[test]
fn an_object_two_deletes_removed_is_no_merge_fault_and_b_s_delete_stands() {
    let mut o = base();
    let mut w = o.clone();
    let mut b = EntryBuilder::new(&keys(), 0);
    let mut them = EntryBuilder::new(&keys(), 1);
    edit(&mut w, &mut b, vec![Op::Delete { id: Target::Existing(oid(3)) }]);
    // The delete applied in each copy as it stands (whether the merge itself would put back for it doesn't matter
    // here: this is the state where the two tombstones differ).
    let d = signed(&mut them, vec![], vec![plain(Op::Delete { id: Target::Existing(oid(1)) })]);
    for c in [&mut o, &mut w] {
        assert!(matches!(c.apply_edit(Frame(1), &d).0, Outcome::Applied { .. }));
    }
    for x in [1, 2, 3] {
        assert!(!o.store().exists(oid(x)) && !w.store().exists(oid(x)), "{x} gone in both");
    }
    assert_ne!(o.tombstone(oid(3)).map(|t| t.by), w.tombstone(oid(3)).map(|t| t.by), "different deletes");
    let u = signed(&mut them, vec![], vec![plain(Op::Undelete { id: oid(1) })]);
    let (reads, put) = merge(&mut o, &mut w, &u);
    assert!(reads.contains(&Read::Exists(oid(3))), "the scan read the same delete's tombstone: {reads:?}");
    assert!(put.is_none(), "the same verdict in W");
    for x in [1, 2] {
        assert!(o.store().exists(oid(x)) && w.store().exists(oid(x)), "{x} back in both");
    }
    assert!(o.store().exists(oid(3)), "O's undelete restores the same delete's 3");
    assert!(!w.store().exists(oid(3)) && w.tombstone(oid(3)).is_some(), "B's delete of 3 stands in W");
}

/// @design-reviewer's H1 on 2450370ac: a delete reads nothing of the object's siblings, so B's W-only object beside a deleted, held one stays where B put it. And the put-back
/// touches nothing else of B's: the held object's own paint survives in W's tombstone, and an unrelated object B
/// holds, renamed and moved keeps its claim, rows and pose.
#[test]
fn a_delete_put_back_leaves_b_s_sibling_paint_and_unrelated_holds_alone() {
    let mut o = base();
    let mut w = o.clone();
    let mut them = EntryBuilder::new(&keys(), 1);
    // B's W-only plate 7 beside 3 under 1, paint on 3, and a hold on 3.
    w.create(oid(7), Some(oid(1)), MemberKey([1; 32]), GENESIS).expect("created");
    rename(&mut w, 3, "B's paint");
    let held = Claim { hand: oid(5), member: keys().key(0), since: Frame(0), until: Frame(100) };
    w.set_claim(oid(3), held).expect("B holds 3");
    // Unrelated: B holds 6, renamed it and moved it.
    rename(&mut w, 6, "B's six");
    w.insert(oid(6), Transform::local([0.0, 2.0, 6.0])).expect("moved");
    let six = Claim { hand: oid(5), member: keys().key(0), since: Frame(0), until: Frame(100) };
    w.set_claim(oid(6), six).expect("B holds 6");
    let (name6, pose6) = (w.store().get::<Name>(oid(6)).copied(), w.store().get::<Transform>(oid(6)).copied());
    let e = signed(&mut them, vec![], vec![plain(Op::Delete { id: Target::Existing(oid(3)) })]);
    let (reads, put) = merge(&mut o, &mut w, &e);
    let put = put.expect("B's hold refused the delete in W");
    assert!(!reads.contains(&Read::Children(oid(1))), "{reads:?}");
    assert!(put.detached.is_empty(), "{put:?}");
    assert_eq!(w.store().parent(oid(7)), Some(oid(1)), "B's plate stays on 1");
    assert_eq!(put.released, [(oid(3), held.member)]);
    assert!(!w.store().exists(oid(3)));
    let name_row = |t: &pe_world::Tombstone| t.rows.iter().find(|(c, ..)| *c == Name::ID).map(|r| r.1.clone());
    assert_ne!(
        w.tombstone(oid(3)).and_then(name_row),
        o.tombstone(oid(3)).and_then(name_row),
        "B's paint survives in W's tombstone"
    );
    assert_eq!(claim(&w, 6), Some(six));
    assert_eq!((w.store().get::<Name>(oid(6)).copied(), w.store().get::<Transform>(oid(6)).copied()), (name6, pose6));
}

/// @harness-eng's model v4 case: B's copy W has C, under 1, which both copies have, with the id the others' final
/// create gives it (W took that create in from B's log earlier). In O the create applies; in W it is `Exists`. The
/// entry reads C directly (its existence) and 1's child list, so C is W-only both as a direct read and under a walked
/// child list. It must be removed, not detached, so the create applies again in W.
#[test]
fn a_w_only_object_read_directly_and_under_a_walked_list_is_removed_not_detached() {
    let mut o = base();
    let mut w = o.clone();
    let mut them = EntryBuilder::new(&keys(), 1);
    let create = Op::Create { new: 0, parent: Target::Existing(oid(1)), index: None, rows: vec![] };
    let seen = Precondition::Children { id: oid(1), is: o.store().children_mark(oid(1)) };
    let e = signed(&mut them, vec![seen], vec![plain(create)]);
    let c = ObjectId::created(e.entry.line, keys().key(1), e.entry.chain, e.entry.seq, 0);
    w.create(c, Some(oid(1)), MemberKey([1; 32]), GENESIS).expect("C in W");
    w.insert(c, Transform::local([0.0, 3.0, 0.0])).expect("transform");
    let (reads, put) = merge(&mut o, &mut w, &e);
    assert!(reads.contains(&Read::Exists(c)) && reads.contains(&Read::Children(oid(1))), "{reads:?}");
    let put = put.expect("C's id is taken in W");
    assert_eq!(put.detached, [], "removed, not detached");
    assert_eq!(w.store().parent(c), Some(oid(1)));
    assert_eq!(w.store().children(oid(1)).collect::<Vec<_>>(), o.store().children(oid(1)).collect::<Vec<_>>());
    assert_eq!(w.store().get::<Transform>(c), o.store().get::<Transform>(c), "C is the create's, not W's");
}

/// The two-merge landing's orphan (@coordinator-opus's v4 M1 ruling): a root at its world pose, once.
#[test]
fn a_landing_orphan_becomes_a_root_at_its_world_pose() {
    let mut w = base();
    let pose = w.store().world_transform(oid(2));
    let fp = w.make_root_keep_pose(oid(2)).expect("2 is live");
    assert_eq!(fp.reparented, [(oid(2), true)]);
    assert!(w.store().parent(oid(2)).is_none());
    assert_eq!(w.store().world_transform(oid(2)), pose);
    assert_eq!(w.make_root_keep_pose(oid(2)).expect("still live"), Footprint::default(), "a root stays");
    assert!(w.make_root_keep_pose(oid(99)).is_err());
}

/// 1 (both copies) holds W2-only 7 > 8 > hand 9 > 10, and 7 > 11 > 12; 8 is held.
fn landing_tree() -> World {
    let mut w = base();
    let owner = MemberKey([1; 32]);
    for (id, parent) in [(7, 1), (8, 7), (9, 8), (10, 9), (11, 7), (12, 11)] {
        w.create(oid(id), Some(oid(parent)), owner, GENESIS).expect("created");
        w.insert(oid(id), Transform::local([0.0, 1.0, id as f64])).expect("transform");
    }
    let hand = pe_world::components::Hand { owner: keys().key(0), ..bytemuck::Zeroable::zeroed() };
    w.insert(oid(9), hand).expect("a hand");
    let held = Claim { hand: oid(9), member: keys().key(0), since: Frame(0), until: Frame(100) };
    w.set_claim(oid(8), held).expect("8 held");
    w
}

/// The coordinator's per-object rule: 7 and 8 joined before the delete and go, with their claim and no tombstone;
/// 11's part joined after it and becomes a root, whole; the hand 9 under 8 is made a root and kept, whole.
#[test]
fn a_landing_destroys_the_set_roots_the_later_parts_and_keeps_the_hand() {
    let mut w = landing_tree();
    let poses = [9, 11].map(|i| w.store().world_transform(oid(i)));
    let destroy = BTreeSet::from([oid(7), oid(8)]);
    let (detached, fp) = w.settle_landing(&destroy, &[oid(11)]).expect("the sets fit");
    assert_eq!(detached, [oid(9)]);
    assert_eq!(fp.reparented, [(oid(11), true), (oid(9), true)], "roots first");
    assert_eq!(fp.removed, [oid(7), oid(8)]);
    assert!(!w.store().exists(oid(7)) && !w.store().exists(oid(8)));
    assert!(w.tombstone(oid(7)).is_none() && w.tombstone(oid(8)).is_none(), "no entry deleted them");
    assert_eq!(claim(&w, 8), None, "the claim goes with its object");
    for (i, pose) in [9, 11].into_iter().zip(poses) {
        assert!(w.store().parent(oid(i)).is_none());
        assert_eq!(w.store().world_transform(oid(i)), pose);
    }
    assert_eq!((w.store().parent(oid(10)), w.store().parent(oid(12))), (Some(oid(9)), Some(oid(11))), "whole");
    assert_eq!(w.store().children(oid(1)).collect::<Vec<_>>(), [oid(2), oid(3)]);
    // A hand in the set is kept and made a root, not destroyed.
    let mut w = landing_tree();
    let (detached, fp) = w.settle_landing(&BTreeSet::from([oid(7), oid(8), oid(9)]), &[oid(11)]).expect("the sets fit");
    assert_eq!(detached, [oid(9)]);
    assert_eq!(fp.removed, [oid(7), oid(8)]);
    assert_eq!(w.store().parent(oid(10)), Some(oid(9)));
}

/// @harness-eng's landing_depth case, with the depth limit 1: B made D under X, so B's nest of X under P was
/// `TooDeep` in W only; main's final create under X is `TooDeep` in O and applies in W. Putting back X's parent link
/// carries D past the limit, though the create never read D: D is detached, and the create is refused in W too.
#[test]
fn a_parent_link_put_back_that_carries_a_w_only_object_too_deep_detaches_it() {
    let world = |x_under_p: bool| {
        let mut w = World::new(1, BlobStore::default());
        w.set_depth_limit(1);
        for i in 0..2 {
            w.set_member(keys().key(i), perm::EDITOR);
        }
        let owner = MemberKey([1; 32]);
        for (id, parent) in [(100, None), (101, x_under_p.then_some(100))] {
            w.create(oid(id), parent.map(oid), owner, GENESIS).expect("created");
            w.insert(oid(id), Transform::local([0.0, 1.0, 0.0])).expect("transform");
        }
        w
    };
    let mut o = world(true);
    let mut w = world(false);
    w.create(oid(102), Some(oid(101)), MemberKey([1; 32]), GENESIS).expect("D, B's");
    w.insert(oid(102), Transform::local([0.0, 2.0, 0.0])).expect("transform");
    let mut them = EntryBuilder::new(&keys(), 1);
    let create = Op::Create { new: 0, parent: Target::Existing(oid(101)), index: None, rows: vec![] };
    let e = signed(&mut them, vec![], vec![plain(create)]);
    let (_, put, theirs) = merge_any(&mut o, &mut w, &e);
    assert!(matches!(theirs, Outcome::Refused { .. }), "TooDeep in O: {theirs:?}");
    let put = put.expect("W applied it");
    assert_eq!(put.detached, [oid(102)]);
    assert_eq!(w.store().parent(oid(101)), Some(oid(100)), "X's parent link is O's");
    assert_eq!(w.store().world_transform(oid(101)), o.store().world_transform(oid(101)), "X's pose is O's");
    // D is detached at the world pose X's put-back records carry it to, as ruling A's detach is.
    assert!(w.store().parent(oid(102)).is_none());
    let x = w.store().world_transform(oid(101)).unwrap();
    assert_eq!(w.store().world_transform(oid(102)).unwrap().pos, x.pos.checked_add(Offset([0.0, 2.0, 0.0])).unwrap());
}

/// @design-reviewer's L2: the top is the topmost object whose W parent isn't its O parent, here the shared Y that B
/// moved under X, not the W-only D below it. Limit 2; B renamed X and moved Y under it, so main's final entry, which
/// read X's object version, is stale in W only; putting back X's record nests X under P and takes D to depth 3.
#[test]
fn a_depth_detach_takes_the_shared_object_b_moved_not_only_w_only_ones() {
    let world = |x_under_p: bool| {
        let mut w = World::new(1, BlobStore::default());
        w.set_depth_limit(2);
        for i in 0..2 {
            w.set_member(keys().key(i), perm::EDITOR);
        }
        let owner = MemberKey([1; 32]);
        for (id, parent) in [(100, None), (101, x_under_p.then_some(100)), (103, None)] {
            w.create(oid(id), parent.map(oid), owner, GENESIS).expect("created");
            w.insert(oid(id), Transform::local([0.0, 1.0, 0.0])).expect("transform");
        }
        w
    };
    let mut o = world(true);
    let mut w = world(false);
    let mut b = EntryBuilder::new(&keys(), 0);
    let (name, _) = rename_op(&w, 101, "B's");
    let nest = Op::Reparent {
        id: Target::Existing(oid(103)),
        parent: Target::Existing(oid(101)),
        index: None,
        keep_world: true,
    };
    let mine = signed(&mut b, vec![], vec![(name, Some(b"B's".to_vec())), plain(nest)]);
    assert!(matches!(w.apply_edit(Frame(1), &mine).0, Outcome::Applied { .. }));
    w.create(oid(104), Some(oid(103)), MemberKey([1; 32]), GENESIS).expect("D, B's");
    let mut them = EntryBuilder::new(&keys(), 1);
    let guard = Precondition::ObjectVersion { id: oid(101), is: GENESIS };
    let e = signed(&mut them, vec![guard], vec![rename_op(&o, 100, "C's")]);
    let (_, put) = merge(&mut o, &mut w, &e);
    let put = put.expect("stale in W");
    assert_eq!(w.store().parent(oid(101)), Some(oid(100)), "X's parent link is O's");
    assert_eq!(put.detached, [oid(103)], "the shared Y, with D under it");
    assert!(w.store().parent(oid(103)).is_none());
    assert_eq!(w.store().parent(oid(104)), Some(oid(103)));
}

/// Sets that don't fit are merge.rs's bug: refused, and nothing changes.
#[test]
fn a_landing_whose_sets_do_not_fit_is_refused_and_changes_nothing() {
    let w = landing_tree();
    let destroy = BTreeSet::from([oid(7), oid(8)]);
    let misfit = |destroy: &BTreeSet<ObjectId>, roots: &[ObjectId]| {
        let mut x = w.clone();
        let e = x.settle_landing(destroy, roots).expect_err("misfit");
        assert_eq!(x.root(), w.root(), "nothing changes");
        e
    };
    assert_eq!(misfit(&destroy, &[oid(7), oid(11)]), WorldError::LandingSet { object: oid(7) }, "in both");
    assert_eq!(misfit(&destroy, &[oid(11), oid(2)]), WorldError::LandingSet { object: oid(2) }, "1 survives");
    assert_eq!(
        misfit(&BTreeSet::from([oid(7)]), &[oid(11)]),
        WorldError::LandingSet { object: oid(8) },
        "8 in neither"
    );
    assert_eq!(misfit(&destroy, &[oid(99)]), WorldError::UnknownObject(oid(99)));
}

/// The commit of a new small script, the `n`-th.
fn script(b: &mut EntryBuilder, n: usize) -> SignedEntry {
    let lib = format!("// small script {n}\n");
    let source: Bytes = pack_source(&[("src/lib.rs", lib.as_bytes())]).expect("packs").into();
    let v = Hash(BlobRef::of(&source).hash);
    let ops = vec![
        Op::Register { components: vec![tag_desc(&v)], modes: vec![] },
        Op::commit_script(AssetTarget::New(0), None, source, Hash([1; 32]), Hash([2; 32]), Hash([3; 32]), 1),
    ];
    signed(b, vec![], ops.into_iter().map(plain).collect())
}

/// The script limit in a merge (logic.md 4.4; divergence.md 9.3's counts), with two places left at the split. While apart
/// the others fill them (and are refused a third), and so does B. In the merged order one of the others' comes first, then
/// B's two, then the rest. B's first fits and its second is refused, with the reason, on every machine that merges; each of
/// the others' ends as it did, so the world holds one script too many and takes no more.
#[test]
fn a_merge_refuses_the_same_scripts_on_every_machine() {
    let mut start = base();
    let mut b = EntryBuilder::new(&keys(), 0);
    let mut them = EntryBuilder::new(&keys(), 1);
    for n in 0..MAX_SCRIPTS - 2 {
        let e = script(&mut them, n);
        assert!(matches!(start.apply_edit(Frame(1), &e).0, Outcome::Applied { .. }), "script {n}");
    }
    let theirs: Vec<SignedEntry> = (0..3).map(|n| script(&mut them, 1_000 + n)).collect();
    let mine: Vec<SignedEntry> = (0..2).map(|n| script(&mut b, 2_000 + n)).collect();
    let full = Reason::TooManyScripts { limit: MAX_SCRIPTS as u32 };
    let applied = |o: &Outcome| matches!(o, Outcome::Applied { .. });
    let refused = |o: &Outcome| *o == Outcome::Refused { op: Some(1), reason: full.clone() };
    let merged = || {
        let (mut o, mut w) = (start.clone(), start.clone());
        let first = merge_any(&mut o, &mut w, &theirs[0]).2;
        let mine: Vec<Outcome> = mine.iter().map(|e| w.apply_edit(Frame(1), e).0).collect();
        let rest: Vec<Outcome> = theirs[1..].iter().map(|e| merge_any(&mut o, &mut w, e).2).collect();
        (w, [vec![first], mine, rest].concat())
    };
    let (mut w, out) = merged();
    assert!(applied(&out[0]) && applied(&out[1]) && refused(&out[2]), "{out:?}");
    assert!(applied(&out[3]) && refused(&out[4]), "the others' end as they did: {out:?}");
    let (on_another, again) = merged();
    assert_eq!((again, on_another.root()), (out, w.root()));
    assert_eq!(w.pending().len(), MAX_SCRIPTS + 1);
    assert!(refused(&w.apply_edit(Frame(1), &script(&mut b, 3_000)).0), "over the limit, nothing new fits");
}

/// The others' object comes to the place it has in O, though B moved one sibling away and put another there: nobody's list
/// is read for it, so B's stay where B put them.
#[test]
fn an_object_put_between_two_reads_no_sibling_and_lies_where_it_does_in_o() {
    let mut o = base();
    o.create(oid(4), Some(oid(1)), MemberKey([1; 32]), GENESIS).expect("a third child");
    let mut w = o.clone();
    let mut b = EntryBuilder::new(&keys(), 0);
    let mut them = EntryBuilder::new(&keys(), 1);
    let to = |id, parent, index| Op::Reparent {
        id: Target::Existing(oid(id)),
        parent: Target::Existing(oid(parent)),
        index,
        keep_world: true,
    };
    // B moves 2 away and adds 7, and renames 5, which makes the others' entry stale in W.
    edit(&mut w, &mut b, vec![to(2, 5, None)]);
    w.create(oid(7), Some(oid(1)), MemberKey([1; 32]), GENESIS).expect("B's");
    let mine = signed(&mut b, vec![], vec![rename_op(&w, 5, "B's")]);
    assert!(matches!(w.apply_edit(Frame(1), &mine).0, Outcome::Applied { .. }));
    let guard = Precondition::Version { id: oid(5), component: Name::ID, instance: 0, is: GENESIS };
    let between = Some(o.store().place_at(oid(1), oid(6), 2).0);
    let e = signed(&mut them, vec![guard], vec![plain(to(6, 1, between))]);
    let (reads, put) = merge(&mut o, &mut w, &e);
    assert!(put.is_some_and(|p| p.detached.is_empty()) && !reads.contains(&Read::Children(oid(1))));
    let children = |w: &World, p| w.store().children(oid(p)).collect::<Vec<_>>();
    assert_eq!(children(&o, 1), [oid(2), oid(3), oid(6), oid(4)]);
    assert_eq!(children(&w, 1), [oid(3), oid(6), oid(4), oid(7)]);
    assert_eq!(w.store().parent(oid(2)), Some(oid(5)), "2 stays where B moved it");
}

/// The first thing below a group marks it, whichever side hung it there: nothing the other side did takes the mark off, be it a
/// delete of the group or a change of something else of it. Red with O's record put back as it is.
#[test]
fn the_mark_of_a_first_child_outlives_what_the_other_side_did() {
    let mut o = base();
    o.create(oid(4), None, MemberKey([1; 32]), GENESIS).expect("an empty group");
    o.insert(oid(4), Transform::at(Pos::ORIGIN)).expect("transform");
    rename(&mut o, 4, "o4");
    o.settle_apart_anew();
    assert!(o.may_have_more(oid(1)) && !o.may_have_more(oid(4)));
    let mut b = EntryBuilder::new(&keys(), 0);
    let mut them = EntryBuilder::new(&keys(), 1);
    let below = || {
        let t = Transform::local([300.0, 0.0, 0.0]);
        let t = Row { component: Transform::ID, instance: 0, bytes: bytemuck::bytes_of(&t).to_vec() };
        Op::Create { new: 0, parent: Target::Existing(oid(4)), index: None, rows: vec![t] }
    };
    // B deleted it while it was empty.
    let (mut o1, mut w) = (o.clone(), o.clone());
    edit(&mut w, &mut b, vec![Op::Delete { id: Target::Existing(oid(4)) }]);
    let e = signed(&mut them, vec![], vec![plain(below())]);
    let (_, put) = merge(&mut o1, &mut w, &e);
    assert!(put.is_some() && w.may_have_more(oid(4)) && w.apart_holds());
    assert_eq!(w.object_record(oid(4)), o1.object_record(oid(4)));
    // B hung the first thing there, and the others rename it in an edit that is stale here: 4's own record comes back.
    let mut w = o.clone();
    edit(&mut w, &mut b, vec![below()]);
    let mine = signed(&mut b, vec![], vec![rename_op(&w, 5, "B's")]);
    assert!(matches!(w.apply_edit(Frame(1), &mine).0, Outcome::Applied { .. }));
    let guard = Precondition::Version { id: oid(5), component: Name::ID, instance: 0, is: GENESIS };
    let e = signed(&mut them, vec![guard], vec![rename_op(&o, 4, "C's")]);
    let (reads, put) = merge(&mut o, &mut w, &e);
    assert!(put.is_some() && reads.contains(&Read::Row(oid(4), ComponentId::NODE)));
    assert!(!o.may_have_more(oid(4)) && w.may_have_more(oid(4)) && w.apart_holds());
}

/// A delete that names the children its author saw comes out as in O, though B took one of them away and put another there.
#[test]
fn a_delete_that_names_its_children_gets_o_s_verdict() {
    let mut o = base();
    let mut w = o.clone();
    let mut b = EntryBuilder::new(&keys(), 0);
    let mut them = EntryBuilder::new(&keys(), 1);
    let away =
        Op::Reparent { id: Target::Existing(oid(2)), parent: Target::Existing(oid(5)), index: None, keep_world: true };
    edit(&mut w, &mut b, vec![away]);
    w.create(oid(7), Some(oid(1)), MemberKey([1; 32]), GENESIS).expect("B's");
    w.insert(oid(7), Transform::local([0.0, 1.0, 0.0])).expect("transform");
    let seen = Precondition::Children { id: oid(1), is: o.store().children_mark(oid(1)) };
    let e = signed(&mut them, vec![seen], vec![plain(Op::Delete { id: Target::Existing(oid(1)) })]);
    let (_, put) = merge(&mut o, &mut w, &e);
    assert_eq!(put.expect("stale in W").detached, [oid(7)], "B keeps what the author never saw");
    assert!([1, 2, 3].iter().all(|&k| !o.store().exists(oid(k)) && !w.store().exists(oid(k))));
    assert!(w.store().parent(oid(7)).is_none() && w.store().exists(oid(7)));
}

/// One of the others commits a script's next version, which drops a component. What B did meanwhile with that component's
/// data on an object that B protects decides nothing: applied in O, it applies in W, and refused in O, it's refused with
/// the same objects named. B's other work stays.
#[test]
fn a_script_s_new_version_gets_o_s_verdict_whatever_b_protects() {
    let key = |k| keys().key(k);
    let source = |n: u8| -> Bytes { pack_source(&[("src/lib.rs", &[b'/', b'/', n][..])]).expect("packs").into() };
    let v = |s: &Bytes| Hash(BlobRef::of(s).hash);
    let lamp = |v: &Hash| {
        let on = vec![FieldDesc::new("on", FieldKind::U32, 0, 1)];
        ComponentDesc::new(script_component_id(v, "Lamp", on.clone()).unwrap(), "Lamp", on).unwrap()
    };
    let commit = |b: &mut EntryBuilder, to, base, s: &Bytes, components| {
        let h = Hash([1; 32]);
        let op = Op::commit_script(to, base, s.clone(), h, h, h, 1).as_local();
        signed(b, vec![], vec![plain(Op::Register { components, modes: vec![] }), plain(op)])
    };
    let mut start = base();
    let mut them = EntryBuilder::new(&keys(), 1);
    let (one, two) = (source(b'1'), source(b'2'));
    let had = lamp(&v(&one));
    let first = commit(&mut them, AssetTarget::New(0), None, &one, vec![tag_desc(&v(&one)), had.clone()]);
    assert!(matches!(start.apply_edit(Frame(1), &first).0, Outcome::Applied { .. }));
    let (asset, version) = start.modules().iter().next().map(|(a, m)| (*a, m.version)).unwrap();
    let next = commit(&mut them, AssetTarget::Existing(asset), Some(version), &two, vec![tag_desc(&v(&two))]);
    let mut b = EntryBuilder::new(&keys(), 0);
    let mut light = |w: &mut World, id: u128, on: u32| {
        let row = Row { component: had.id(), instance: 0, bytes: on.to_le_bytes().to_vec() };
        edit(w, &mut b, vec![Op::SetRow { id: Target::Existing(oid(id)), row }]);
    };
    let protect = |w: &mut World, id: u128| w.insert(oid(id), Protection { owner: key(0) }).expect("protected");

    // B lights a lamp on 5 and protects it, and makes 7, which O doesn't have, the same way.
    let (mut o, mut w) = (start.clone(), start.clone());
    w.create(oid(7), None, key(0), GENESIS).expect("B's");
    for id in [5, 7] {
        light(&mut w, id, 1);
        protect(&mut w, id);
    }
    assert!(matches!(
        w.clone().apply_edit(Frame(1), &next).0,
        Outcome::Refused { reason: Reason::RekeyBlocked { .. }, .. }
    ));
    let (_, put) = merge(&mut o, &mut w, &next);
    assert_eq!(put, None, "nothing of B's goes back");
    assert_eq!(w.modules(), o.modules());
    assert!(w.store().get_raw(had.id(), oid(7)).is_none() && w.store().get::<Protection>(oid(7)).is_some());

    // Refused in O for 5; B has put its lamp out and protects 6 instead.
    light(&mut start, 5, 1);
    protect(&mut start, 5);
    let (mut o, mut w) = (start.clone(), start);
    light(&mut w, 5, 0);
    light(&mut w, 6, 1);
    protect(&mut w, 6);
    let (_, put, theirs) = merge_any(&mut o, &mut w, &next);
    let blocked = Reason::RekeyBlocked { objects: vec![oid(5)], more: 0 };
    assert_eq!((put, theirs), (None, Outcome::Refused { op: Some(1), reason: blocked }));
}

/// A shader's new version moves its inputs with the commit itself, and it goes the same way: what B set and protects
/// meanwhile, on an object O doesn't have, decides nothing.
#[test]
fn a_shader_s_new_version_gets_o_s_verdict_whatever_b_protects() {
    let shader = |names: &[&str]| {
        let what = What::F32 { default: vec![0.5], color: false, range: None };
        let inputs =
            names.iter().map(|n| Input { name: (*n).into(), what: what.clone(), about: String::new() }).collect();
        Shader { helpers: 1, inputs: Inputs::new("Water", "", inputs).unwrap(), text: "// water".into() }
    };
    let (one, two) = (shader(&["deep", "speed"]), shader(&["deep"]));
    let mut start = base();
    let mut them = EntryBuilder::new(&keys(), 1);
    let mut commit =
        |to, base, s: &Shader| signed(&mut them, vec![], vec![plain(Op::commit_shader(to, base, s.pack().into()))]);
    let first = commit(AssetTarget::New(0), None, &one);
    assert!(matches!(start.apply_edit(Frame(1), &first).0, Outcome::Applied { .. }));
    let (asset, version) = start.idle_scripts().iter().next().map(|(a, s)| (*a, s.version)).unwrap();
    let next = commit(AssetTarget::Existing(asset), Some(version), &two);
    let of = |s: &Shader| s.component(&asset, &Hash(BlobRef::of(&s.pack()).hash)).id();

    let (mut o, mut w) = (start.clone(), start);
    w.create(oid(7), None, keys().key(0), GENESIS).expect("B's");
    let bytes = [0.25f32, 2.0].iter().flat_map(|x| x.to_le_bytes()).collect();
    let row = Row { component: of(&one), instance: 0, bytes };
    edit(&mut w, &mut EntryBuilder::new(&keys(), 0), vec![Op::SetRow { id: Target::Existing(oid(7)), row }]);
    w.insert(oid(7), Protection { owner: keys().key(0) }).expect("protected");
    assert!(matches!(
        w.clone().apply_edit(Frame(1), &next).0,
        Outcome::Refused { reason: Reason::RekeyBlocked { .. }, .. }
    ));
    let (_, put) = merge(&mut o, &mut w, &next);
    assert_eq!(put, None, "nothing of B's goes back");
    assert_eq!(w.idle_scripts(), o.idle_scripts());
    assert_eq!(w.store().get_raw(of(&two), oid(7)), Some(&0.25f32.to_le_bytes()[..]), "and its value moved along");
    assert!(w.store().get::<Protection>(oid(7)).is_some());
}
