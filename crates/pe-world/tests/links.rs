//! Links between objects (world-model.md 3.2): set by `SetLink`, to an object the same change makes too, and followed by
//! a copy.

use bytes::Bytes;
use pe_core::{Frame, ObjectId, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, FieldPath, Outcome, Reason};
use pe_sim::{ComponentId, Transform};
use pe_world::components::ids;
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::links::links;
use pe_world::test_util::{link_desc, register_links};
use pe_world::{BlobStore, World, perm};

struct Fx {
    a: EntryBuilder,
    w: World,
}

fn fx() -> Fx {
    let keys = TestKeys::new(1, 1);
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys.key(0), perm::EDITOR);
    register_links(&mut w);
    Fx { a: EntryBuilder::new(&keys, 0), w }
}

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

impl Fx {
    fn run(&mut self, t: &Transaction) -> Outcome {
        self.w.apply_edit(Frame(1), &self.a.next(Class::Edit, Frame(1), Bytes::from(t.encode()))).0
    }

    /// Applies `ops`: the objects made and the inverse.
    fn ok(&mut self, ops: Vec<Op>) -> (Vec<ObjectId>, Transaction) {
        match self.run(&tx(ops)) {
            Outcome::Applied { created, inverse: Some(b), .. } => (created, Transaction::decode(&b).expect("decodes")),
            o => panic!("{o:?}"),
        }
    }

    fn refused(&mut self, ops: Vec<Op>) -> (Option<u32>, Reason) {
        let before = self.w.store().state_hash();
        let Outcome::Refused { op, reason } = self.run(&tx(ops)) else { panic!("applied") };
        assert_eq!(self.w.store().state_hash(), before, "nothing changed");
        (op, reason)
    }

    fn row(&self, id: ObjectId) -> [ObjectId; 3] {
        bytemuck::pod_read_unaligned(self.w.store().get_raw(link_desc().id(), id).expect("a row of links"))
    }
}

const NONE: ObjectId = ObjectId::NONE;

fn links_row(to: [ObjectId; 3]) -> Row {
    Row { component: link_desc().id(), instance: 0, bytes: bytemuck::bytes_of(&to).to_vec() }
}

fn make(new: u32, parent: Target) -> Op {
    let place = Row::of(&Transform::at(Pos::ORIGIN));
    Op::Create { new, parent, index: None, rows: vec![place, links_row([NONE; 3])] }
}

fn set(id: Target, field: u16, element: u32, to: Target) -> Op {
    Op::SetLink { id, component: link_desc().id(), instance: 0, field, element, to }
}

/// Three things and what they share, made last, in one change; one undo takes all four away.
#[test]
fn one_change_makes_an_object_and_what_links_to_it() {
    let mut f = fx();
    let mut ops: Vec<Op> =
        (0..3).flat_map(|k| [make(k, Target::Root), set(Target::New(k), 0, 0, Target::New(3))]).collect();
    ops.push(make(3, Target::Root));
    let (made, undo) = f.ok(ops);
    for &user in &made[..3] {
        assert_eq!(f.row(user), [made[3], NONE, NONE]);
    }
    f.ok(undo.ops);
    assert!(made.iter().all(|&o| !f.w.store().exists(o)));
}

/// A link may name only what the change makes, an object, or nothing; and it sits in a field of links, inside it.
#[test]
fn a_link_that_fits_nothing_is_refused_whole() {
    let mut f = fx();
    let (made, _) = f.ok(vec![make(0, Target::Root)]);
    let o = Target::Existing(made[0]);
    let never = f.refused(vec![make(0, Target::Root), set(Target::New(0), 0, 0, Target::New(1))]);
    assert_eq!(never, (Some(1), Reason::Invalid { field: None }), "nothing makes number 1");
    let c = link_desc().id();
    let at = |c: ComponentId, field| Reason::Invalid { field: Some(FieldPath { component: c.0, field }) };
    assert_eq!(f.refused(vec![set(o, 0, 1, o)]), (Some(0), at(c, 0)), "one element");
    assert_eq!(f.refused(vec![set(o, 1, 2, o)]), (Some(0), at(c, 1)), "two elements");
    assert_eq!(f.refused(vec![set(o, 2, 0, o)]), (Some(0), at(c, 2)), "no such field");
    let place = Op::SetLink { id: o, component: ids::RIGID_BODY, instance: 0, field: 0, element: 0, to: o };
    assert_eq!(f.refused(vec![place]), (Some(0), at(ids::RIGID_BODY, 0)), "a number, not a link");
}

/// Each element is set on its own; an undo puts back what was there; `Root` empties it.
#[test]
fn an_element_is_set_alone_and_an_undo_puts_it_back() {
    let mut f = fx();
    let (m, _) = f.ok(vec![make(0, Target::Root), make(1, Target::Root)]);
    let o = Target::Existing(m[0]);
    f.ok(vec![set(o, 1, 1, Target::Existing(m[1]))]);
    assert_eq!(f.row(m[0]), [NONE, NONE, m[1]]);
    let (_, undo) = f.ok(vec![set(o, 1, 1, Target::Root), set(o, 1, 0, o)]);
    assert_eq!(f.row(m[0]), [NONE, m[0], NONE]);
    f.ok(undo.ops);
    assert_eq!(f.row(m[0]), [NONE, NONE, m[1]]);
}

/// A link to an object deleted meanwhile still applies, and works again once the object is back.
#[test]
fn a_link_to_a_deleted_object_applies() {
    let mut f = fx();
    let (m, _) = f.ok(vec![make(0, Target::Root), make(1, Target::Root)]);
    f.ok(vec![Op::Delete { id: Target::Existing(m[1]) }]);
    f.ok(vec![set(Target::Existing(m[0]), 0, 0, Target::Existing(m[1]))]);
    assert_eq!(f.row(m[0])[0], m[1]);
    f.ok(vec![Op::Undelete { id: m[1] }]);
    assert!(f.w.store().exists(f.row(m[0])[0]));
}

/// A copy's links to objects of the copied subtree, before or after them in it, name the copy's own; one to anything
/// else is shared. A copy of the copy does the same.
#[test]
fn a_copy_links_to_its_own_parts_and_shares_the_rest() {
    let mut f = fx();
    let (m, _) =
        f.ok(vec![make(0, Target::Root), make(1, Target::New(0)), make(2, Target::New(0)), make(3, Target::Root)]);
    let [top, a, b, other] = [m[0], m[1], m[2], m[3]];
    let to = |id, r| Op::SetRow { id: Target::Existing(id), row: links_row(r) };
    f.ok(vec![to(top, [b, other, NONE]), to(a, [top, a, b]), to(b, [a, other, b])]);
    let copy = |w: &World, id| {
        let of = pe_world::edit::copied_mark(&w.copied_with(id, 3));
        Op::Copy { source: Target::Existing(id), new: 0, parent: Target::Root, index: None, size: 3, of }
    };
    let mut from = top;
    for _ in 0..2 {
        let one = copy(&f.w, from);
        let (c, _) = f.ok(vec![one]);
        assert_eq!(f.row(c[0]), [c[2], other, NONE]);
        assert_eq!(f.row(c[1]), [c[0], c[1], c[2]]);
        assert_eq!(f.row(c[2]), [c[1], other, c[2]]);
        from = c[0];
    }
    assert_eq!(f.row(top), [b, other, NONE], "the source is as it was");
    let desc = link_desc();
    let row = f.w.store().get_raw(desc.id(), top).unwrap();
    assert_eq!(links(&desc, row).collect::<Vec<_>>(), [b, other]);
}

/// A change may link to what its own `Copy` makes.
#[test]
fn a_link_may_name_a_copy_the_change_makes() {
    let mut f = fx();
    let (m, _) = f.ok(vec![make(0, Target::Root), make(1, Target::New(0))]);
    let copy = Op::Copy {
        source: Target::Existing(m[0]),
        new: 5,
        parent: Target::Root,
        index: None,
        size: 2,
        of: pe_world::edit::copied_mark(&m),
    };
    let (c, _) = f.ok(vec![set(Target::Existing(m[0]), 0, 0, Target::New(6)), copy]);
    assert_eq!(f.row(m[0])[0], c[1], "the copy's child");
    assert_eq!(f.row(c[0])[0], c[1], "copied after it was set: it names the copy's child already");
}

#[test]
fn set_link_has_one_encoding() {
    let o = Target::Existing(ObjectId::from_u128(7));
    for to in [Target::Root, o, Target::New(9)] {
        let t = tx(vec![set(o, 1, 3, to)]);
        let b = t.encode();
        assert_eq!(Transaction::decode(&b).as_ref(), Some(&t));
        assert!((0..b.len()).all(|n| Transaction::decode(&b[..n]).is_none()), "cut short");
    }
}
