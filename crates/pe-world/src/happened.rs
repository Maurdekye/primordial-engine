//! What happened to each thing (agreement.md 3b, regions step 3d): a running hash for each object that an action has named,
//! over those actions and whether each counted. Two parts of a world that differed once and are equal again still differ
//! in it, so nobody takes a frame for settled at which somebody was told another result.
//!
//! **It is a table by object,** hashed with the object it names. So it goes where the object goes: into another cell, back
//! with a rollback, along with a cell that is fetched or a thing that is told. Somebody who has only one of two things an
//! action names can't say whether it counted. Their thing is open then, and whoever tells them its real state tells them that
//! with it. A thing that is removed takes it along: its tombstone shows that it was here.
//!
//! **Only in a world that isn't there whole for everybody** ([`World::presences`]): elsewhere the root says it all.

use std::collections::BTreeSet;

use pe_core::commit::Hasher;
use pe_core::idmap::Row;
use pe_core::{EntryRef, Frame, IdMap, ObjectId};
use pe_seams::presence::Reach;
use pe_seams::statement::{Short, chained};
use pe_seams::{Class, SignedEntry};

use crate::world::World;

/// An object's running hash.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Trace(pub Short);

impl Row for Trace {
    type Sum = ();
    fn sum(&self) {}
    fn same(&self, other: &Self) -> bool {
        self == other
    }
}

/// The table: a row for each object that an action has named.
pub(crate) type Traces = IdMap<Trace>;

/// Whether `entry` leaves a trace. Those that come with every frame don't: a pose shows in what it moved, and nobody is told
/// whether it counted; a published value is a row of its own. What says where somebody is changes tables that everybody has.
pub(crate) fn leaves_a_trace(entry: &SignedEntry) -> bool {
    use crate::Input::*;
    match entry.entry.class {
        Class::Edit => true,
        Class::Input => !matches!(
            crate::Input::decode(&entry.entry.payload),
            None | Some(
                Hand { .. }
                    | BodyHand { .. }
                    | Move { .. }
                    | Publish { .. }
                    | Away { .. }
                    | Present { .. }
                    | Gone(_)
                    | Started(_)
            )
        ),
        Class::Governance | Class::Protocol => false,
    }
}

impl World {
    /// Whether everybody has only what is near them of this world. Then what happens to things is kept, and each states their
    /// part ([`World::parts`]).
    pub fn in_parts(&self) -> bool {
        self.present.at.reach() != Reach::Everything
    }

    /// `x`'s running hash; `None` if no action has named it.
    pub fn trace_of(&self, x: ObjectId) -> Option<Trace> {
        self.happened.get(&x).copied()
    }

    /// These objects are gone, and their rows with them, here and in [`crate::sought`].
    pub(crate) fn forget_happened<'a>(&mut self, gone: impl IntoIterator<Item = &'a ObjectId>) {
        if !self.happened.is_empty() || !self.sought.is_empty() {
            gone.into_iter().for_each(|x| {
                self.happened.remove(x);
                self.sought.remove(x);
            });
        }
    }

    /// `x`'s becomes what `from` has, here and in [`crate::sought`].
    pub(crate) fn copy_happened(&mut self, from: &World, x: ObjectId) {
        match from.trace_of(x) {
            Some(t) => drop(self.happened.insert(x, t)),
            None => drop(self.happened.remove(&x)),
        }
        self.copy_sought(from, x);
    }

    /// `entry` named `named` at `frame`, and counted or was refused. In the order in which a frame's entries apply.
    pub(crate) fn note_happened(&mut self, frame: Frame, named: &BTreeSet<ObjectId>, entry: EntryRef, counted: bool) {
        let mut h = Hasher::new("pe.happened");
        h.write_hash(&entry.0).write_u8(u8::from(counted));
        let what = h.finish();
        for &x in named.iter().filter(|x| self.store.unrecorded(|| self.store.exists(**x))) {
            let last = self.happened.get(&x).copied().unwrap_or_default();
            self.happened.insert(x, Trace(chained(last.0, frame, what)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{Actor, Op, Row as EditRow, Target, Transaction};
    use crate::here::{CellState, Here, Known};
    use crate::{BlobStore, GENESIS, perm};
    use bytes::Bytes;
    use pe_core::coords::{Offset, Pos};
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{DomainId, Outcome};
    use pe_sim::{Component, Transform};

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn at(x: f64) -> Transform {
        Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).expect("in range"))
    }

    /// Two things, 200 m apart, in a world where everybody has what is near them.
    fn world(keys: &TestKeys) -> World {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        for (id, x) in [(1, 5.0), (2, 205.0)] {
            w.create(oid(id), None, keys.key(0), GENESIS).expect("made");
            w.insert(oid(id), at(x)).expect("placed");
        }
        w.set_member(keys.key(0), perm::EDIT);
        w.present.at.set_reach(Reach::NEAR, [keys.key(0)], Frame(0));
        w
    }

    fn edit(b: &mut EntryBuilder, ops: Vec<Op>) -> SignedEntry {
        let t = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        b.next(Class::Edit, Frame(1), Bytes::from(t.encode()))
    }

    fn moved(id: u128, x: f64) -> Op {
        let bytes = bytemuck::bytes_of(&at(x)).to_vec();
        Op::SetRow { id: Target::Existing(oid(id)), row: EditRow { component: Transform::ID, instance: 0, bytes } }
    }

    const D: DomainId = DomainId(0);

    /// One of two worlds refuses what the other takes, and the next action makes them equal again. The hashes still differ.
    /// Red without the table, as in a world that everybody has whole.
    #[test]
    fn what_differed_once_shows_though_it_is_equal_again() {
        for regions in [true, false] {
            let keys = TestKeys::new(1, 1);
            let mut b = EntryBuilder::new(&keys, 0);
            let mut w = world(&keys);
            if !regions {
                w.present.at.set_reach(Reach::Everything, [keys.key(0)], Frame(0));
            }
            let mut other = w.clone();
            other.set_member(keys.key(0), perm::OTHERS);
            let first = edit(&mut b, vec![moved(1, 7.0)]);
            assert!(matches!(w.apply_edit(Frame(1), &first).0, Outcome::Applied { .. }));
            assert!(matches!(other.apply_edit(Frame(1), &first).0, Outcome::Refused { .. }));
            other.set_member(keys.key(0), perm::EDIT);
            let second = edit(&mut b, vec![moved(1, 9.0)]);
            for w in [&mut w, &mut other] {
                assert!(matches!(w.apply_edit(Frame(2), &second).0, Outcome::Applied { .. }));
            }
            assert_eq!(w.object_record(oid(1)), other.object_record(oid(1)), "the thing itself is the same");
            assert_eq!(w.trace_of(oid(1)).is_some(), regions);
            assert_eq!(w.trace_of(oid(1)) != other.trace_of(oid(1)), regions);
            assert_eq!(w.root_hash(D) != other.root_hash(D), regions);
            assert_eq!(w.trace_of(oid(2)), None, "nobody named the other thing");
            // A thing that goes takes its row along.
            let gone = edit(&mut b, vec![Op::Delete { id: Target::Existing(oid(1)) }]);
            assert!(matches!(w.apply_edit(Frame(3), &gone).0, Outcome::Applied { .. }));
            assert_eq!(w.trace_of(oid(1)), None);
        }
    }

    /// Somebody with one of the two things has the same for it as somebody with both, unless an action named both: then theirs is
    /// a guess, and the row that comes with the thing's real state makes it right. Red with a row noted without a verdict.
    #[test]
    fn a_part_has_the_same_for_what_it_can_judge() {
        let keys = TestKeys::new(1, 1);
        let mut b = EntryBuilder::new(&keys, 0);
        let mut w = world(&keys);
        let cell = w.places().cell(oid(1)).expect("a place");
        let mut p = w.part([oid(1)]).expect("the same registry");
        let mut here = Here::only_from(0);
        here.set(cell, Known { state: CellState::Whole { since: Frame(0) }, within: true });
        p.set_here(here);
        let both =
            |w: &mut World, p: &mut World, e: &SignedEntry| (w.apply_edit(Frame(1), e).0, p.apply_edit(Frame(1), e).0);
        let near = edit(&mut b, vec![moved(1, 6.0)]);
        let far = edit(&mut b, vec![moved(2, 206.0)]);
        for e in [&near, &far] {
            both(&mut w, &mut p, e);
            assert!(p.open().is_empty() && w.trace_of(oid(1)) == p.trace_of(oid(1)));
        }
        assert!(w.trace_of(oid(1)).is_some() && w.trace_of(oid(2)).is_some() && p.trace_of(oid(2)).is_none());
        let named = edit(&mut b, vec![moved(1, 8.0), moved(2, 208.0)]);
        let (whole, part) = both(&mut w, &mut p, &named);
        assert!(matches!((whole, part), (Outcome::Applied { .. }, Outcome::NotHere { .. })));
        assert!(p.open().things.contains_key(&oid(1)));
        assert_ne!(w.trace_of(oid(1)), p.trace_of(oid(1)));
        p.put_in(&w, &BTreeSet::from([oid(1)])).expect("the same registry");
        assert_eq!(w.trace_of(oid(1)), p.trace_of(oid(1)));
    }
}
