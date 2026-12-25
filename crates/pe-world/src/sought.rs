//! What was looked for by its id and not found (world-model.md 3.5c; `regions/63-finding-by-id.md`). A machine has a part of a
//! world, so a thing that isn't here may be anywhere, or gone, and what a script asks of it has no answer. If nobody in the
//! session knows of it either, a reference to a thing long gone would keep its reader's cell open for good. So somebody who is
//! there signs that it wasn't found, and that is the answer, the same for everybody.
//!
//! **From when on:** from the step in which the reader's script asked first, which lies a few seconds before the entry. Up to then
//! that script's run was a guess, and so is all that came of it, so whoever has the reader goes back there and steps on with the
//! answer. The entry itself changes nothing in the world: it is kept beside it ([`World::signed_answers`]), and whoever steps the world
//! puts it in at its place ([`World::put_answer`]).
//!
//! **Whether the entry counts** goes by its author's rights and presence in the cell it names, never by the reader: the answer may
//! have made that delete itself or go elsewhere, and then the entry would take itself back.
//!
//! **It says nothing of the thing,** only of what `reader` is told of it: never that it is gone. Somebody who has it after all
//! says that, and the row is gone from that frame on.
//!
//! **It is a table by object,** the reader: hashed with it, and it goes where that goes, like [`crate::happened`]. A verdict on
//! such an entry needs nothing but the reader, or somebody who has the thing would refuse what somebody without it takes.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::{Frame, IdMap, MemberKey, ObjectId};
use pe_seams::Reason;
pub use pe_seams::told::{Looked, MOST_LOOKED};

use crate::world::World;

/// The most rows an object has. Beyond it the oldest go: whoever still wants to know those looks again.
pub const MOST_SOUGHT: usize = 256;

/// How long after the first step in which a script asked for something somebody may still sign that nobody has it, in seconds:
/// everybody who has the reader goes back that far.
pub const SIGNED_WITHIN_S: u64 = 10;

/// How long an answer is kept beside the world after it was signed, in seconds: by then nothing that was signed before it can
/// still take it back.
pub const ANSWER_KEPT_S: u64 = 60;

/// That nobody has something ([`Looked`]), and at which frame that was signed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Answer {
    pub signed: Frame,
    pub of: Looked,
}

/// By reader, what wasn't found and since which frame that is the answer.
pub(crate) type Sought = IdMap<Arc<BTreeMap<ObjectId, Frame>>>;

impl World {
    /// Since when `reader` is told that `id` isn't found. `None` if it is to be looked for, or lies in the reader's own cell:
    /// whoever has that sees it.
    pub fn not_found(&self, reader: ObjectId, id: ObjectId) -> Option<Frame> {
        let since = *self.sought.get(&reader)?.get(&id)?;
        self.store.unrecorded(|| {
            let places = self.places();
            let beside = places.cell(id).is_some_and(|c| places.cell(reader) == Some(c));
            (!beside).then_some(since)
        })
    }

    /// All that `reader` looked for and that wasn't found, in order of the ids.
    pub fn sought_by(&self, reader: ObjectId) -> impl Iterator<Item = (ObjectId, Frame)> + '_ {
        self.sought.get(&reader).into_iter().flat_map(|r| r.iter().map(|(id, f)| (*id, *f)))
    }

    /// What was signed as not found and is here: who looked, and for what. It goes over the rows, of which there are few.
    pub fn sought_but_here(&self) -> impl Iterator<Item = (ObjectId, ObjectId)> + '_ {
        let rows = self.sought.iter().flat_map(|(reader, r)| r.keys().map(|id| (*reader, *id)));
        rows.filter(|(_, id)| self.store.unrecorded(|| self.store.exists(*id)))
    }

    pub(crate) fn looked_input(&mut self, frame: Frame, author: MemberKey, l: &Looked) -> Result<(), Reason> {
        if !self.permits(author, 0) {
            return Err(Reason::NoPermission);
        }
        if !self.in_parts() {
            return Err(Reason::Invalid { field: None });
        }
        // Only somebody who is where it is read: it is their cell too that can't settle.
        if !self.present.at.may_act(&author, &l.cell) {
            return Err(Reason::OutOfReach);
        }
        let hz = u64::from(self.rate.hz());
        if let Some(since) = l.since {
            if since > frame || frame.0 - since.0 > SIGNED_WITHIN_S * hz {
                return Err(Reason::Invalid { field: None });
            }
            let answers = Arc::make_mut(&mut self.answers);
            answers.retain(|a| frame.0.saturating_sub(a.signed.0) <= ANSWER_KEPT_S * hz);
            answers.insert(Answer { signed: frame, of: l.clone() });
            return Ok(());
        }
        if !self.lies_in(l) {
            return Ok(());
        }
        let mut rows = self.sought.get(&l.reader).cloned().unwrap_or_default();
        let of = Arc::make_mut(&mut rows);
        for id in &l.ids {
            of.remove(id);
        }
        self.set_sought(l.reader, rows);
        Ok(())
    }

    /// What was signed lately, for whoever steps this world. It is no state of it.
    pub fn signed_answers(&self) -> &BTreeSet<Answer> {
        &self.answers
    }

    /// Puts `a` in, in the step of the frame it counts from, after that frame's entries and before its first script.
    pub fn put_answer(&mut self, a: &Answer) {
        if let Some(since) = a.of.since.filter(|_| self.lies_in(&a.of)) {
            a.of.ids.iter().for_each(|id| self.mark_not_found(a.of.reader, *id, since));
        }
    }

    fn lies_in(&self, l: &Looked) -> bool {
        self.store.unrecorded(|| self.store.exists(l.reader) && self.places().cell(l.reader) == Some(l.cell))
    }

    /// Everything that `reader`'s rows refer to and that isn't here.
    pub fn named_not_here(&self, reader: ObjectId) -> BTreeSet<ObjectId> {
        self.store.unrecorded(|| {
            let rows = self.store.registry().iter().filter_map(|d| Some((d, self.store.get_raw(d.id(), reader)?)));
            let named = rows.flat_map(|(d, row)| crate::links::links(d, row));
            named.filter(|id| self.find(*id) == crate::here::Found::NotHere).collect()
        })
    }

    /// `reader` is told from `frame` on that `id` isn't found, as if somebody had signed that.
    pub fn mark_not_found(&mut self, reader: ObjectId, id: ObjectId, frame: Frame) {
        let mut rows = self.sought.get(&reader).cloned().unwrap_or_default();
        let of = Arc::make_mut(&mut rows);
        // Of several who give up the first counts.
        of.entry(id).and_modify(|f| *f = (*f).min(frame)).or_insert(frame);
        while of.len() > MOST_SOUGHT {
            let oldest = of.iter().map(|(id, f)| (*f, *id)).min().expect("some");
            of.remove(&oldest.1);
        }
        self.set_sought(reader, rows);
    }

    pub(crate) fn set_sought(&mut self, reader: ObjectId, rows: Arc<BTreeMap<ObjectId, Frame>>) {
        if rows.is_empty() {
            self.sought.remove(&reader);
        } else {
            self.sought.insert(reader, rows);
        }
    }

    /// The reader's rows become those `from` has.
    pub(crate) fn copy_sought(&mut self, from: &World, reader: ObjectId) {
        self.set_sought(reader, from.sought.get(&reader).cloned().unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::here::{CellState, Here, Known};
    use crate::input::Input;
    use crate::{BlobStore, GENESIS, perm};
    use pe_core::coords::{Offset, Pos};
    use pe_seams::presence::{Centres, ORDINARY, Reach};
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{Class, DomainId, Outcome, SignedEntry};
    use pe_sim::Transform;

    const D: DomainId = DomainId(0);

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn pos(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).expect("in range")
    }

    /// Things 1 and 2 beside one another and 3 a kilometre away. The first member is at 1 and the second at 3.
    fn world(keys: &TestKeys) -> World {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        for (id, x) in [(1, 5.0), (2, 6.0), (3, 1_005.0)] {
            w.create(oid(id), None, keys.key(0), GENESIS).expect("made");
            w.insert(oid(id), Transform::at(pos(x))).expect("placed");
        }
        w.present.at.set_reach(Reach::NEAR, [], Frame(0));
        for (n, x) in [(0, 5.0), (1, 1_005.0)] {
            w.set_member(keys.key(n), perm::EDIT);
            let at = Centres::of(pos(x), ORDINARY).expect("a place");
            w.present_input(Frame(0), keys.key(n), at, false).expect("a first place");
        }
        w
    }

    fn of(reader: u128, since: Option<u64>, ids: &[u128]) -> Looked {
        let cell = world(&TestKeys::new(1, 3)).places().cell(oid(1)).expect("a place");
        Looked { reader: oid(reader), cell, since: since.map(Frame), ids: ids.iter().map(|n| oid(*n)).collect() }
    }

    fn looked(b: &mut EntryBuilder, at: u64, since: Option<u64>, ids: &[u128]) -> SignedEntry {
        b.next(Class::Input, Frame(at), Input::Looked(of(1, since, ids)).encode().into())
    }

    /// Whether it counts, and what it says put in at once.
    fn applied(w: &mut World, at: u64, e: &SignedEntry) -> bool {
        let applied = matches!(w.apply_input(Frame(at), e).0, Outcome::Applied { .. });
        let all: Vec<Answer> = w.signed_answers().iter().filter(|a| a.signed == Frame(at)).cloned().collect();
        all.iter().for_each(|a| w.put_answer(a));
        applied
    }

    /// Of two who give up at different frames the earlier counts, whichever comes first here, and one who has the thing takes
    /// the row away. Red if the later one counts.
    #[test]
    fn the_first_who_gives_up_counts() {
        let keys = TestKeys::new(1, 2);
        let mut b = EntryBuilder::new(&keys, 0);
        let before = world(&keys);
        let (early, late) = (looked(&mut b, 20, Some(10), &[3, 9]), looked(&mut b, 21, Some(12), &[9]));
        let mut w = before.clone();
        assert_eq!(w.not_found(oid(1), oid(9)), None);
        assert!(applied(&mut w, 21, &late));
        assert_eq!(w.not_found(oid(1), oid(9)), Some(Frame(12)));
        // The other one comes in, in either order.
        assert!(applied(&mut w, 20, &early));
        assert_eq!(w.not_found(oid(1), oid(9)), Some(Frame(10)));
        let mut w = before.clone();
        assert!(applied(&mut w, 20, &early) && applied(&mut w, 21, &late));
        assert_eq!(w.sought_by(oid(1)).collect::<Vec<_>>(), [(oid(3), Frame(10)), (oid(9), Frame(10))]);
        assert_eq!((w.not_found(oid(2), oid(9)), w.not_found(oid(1), oid(8))), (None, None));
        assert_ne!(w.root_hash(D), before.root_hash(D));
        assert!(applied(&mut w, 24, &looked(&mut b, 24, None, &[3, 8, 9])));
        assert_eq!(w.sought_by(oid(1)).count(), 0);
    }

    /// Who has the thing takes the entry like somebody without it, or their worlds part. Red with the thing asked for.
    #[test]
    fn who_has_the_thing_decides_alike() {
        let keys = TestKeys::new(1, 2);
        let mut b = EntryBuilder::new(&keys, 0);
        let mut w = world(&keys);
        let cell = w.places().cell(oid(1)).expect("a place");
        let mut p = w.part([oid(1), oid(2)]).expect("the same registry");
        let mut here = Here::only_from(0);
        here.set(cell, Known { state: CellState::Whole { since: Frame(0) }, within: true });
        p.set_here(here);
        for (at, since, ids) in [(6, Some(4), &[2, 3, 9][..]), (8, None, &[9])] {
            let e = looked(&mut b, at, since, ids);
            assert!(applied(&mut w, at, &e) && applied(&mut p, at, &e));
            assert!(p.open().is_empty());
            for id in [2, 3, 9] {
                assert_eq!(w.not_found(oid(1), oid(id)), p.not_found(oid(1), oid(id)), "{id} at {at}");
            }
        }
        // What lies beside the reader is there, whatever somebody signed.
        assert_eq!((w.not_found(oid(1), oid(2)), w.not_found(oid(1), oid(3))), (None, Some(Frame(4))));
        // The row comes along with the reader.
        let mut q = w.part([oid(2)]).expect("the same registry");
        q.put_in(&w, &std::collections::BTreeSet::from([oid(1)])).expect("the same registry");
        assert_eq!(q.not_found(oid(1), oid(3)), Some(Frame(4)));
        assert_eq!(
            q.rows_naming(crate::tree::table::SOUGHT, oid(1)),
            w.rows_naming(crate::tree::table::SOUGHT, oid(1))
        );
    }

    /// Only a member who is there says it, within ten seconds, in a world of parts. That the reader is gone, or lies elsewhere, takes
    /// away nothing of the entry, only its effect: the answer itself may have made it go. A thing that goes takes its rows along.
    /// Red if the entry is refused where its reader is gone.
    #[test]
    fn only_who_is_there_says_so() {
        let keys = TestKeys::new(1, 3);
        let mut w = world(&keys);
        let l = |reader| of(reader, Some(1), &[9]);
        assert_eq!(w.looked_input(Frame(1), keys.key(2), &l(1)), Err(Reason::NoPermission));
        assert_eq!(w.looked_input(Frame(1), keys.key(1), &l(1)), Err(Reason::OutOfReach));
        let last = 1 + SIGNED_WITHIN_S * u64::from(w.rate.hz());
        for late in [0, last + 1] {
            assert_eq!(w.looked_input(Frame(late), keys.key(0), &l(1)), Err(Reason::Invalid { field: None }), "{late}");
        }
        for reader in [7, 3, 1] {
            w.looked_input(Frame(last), keys.key(0), &l(reader)).expect("there");
        }
        let all = w.signed_answers().clone();
        assert_eq!((all.len(), w.sought_by(oid(1)).count()), (3, 0), "nothing yet");
        all.iter().for_each(|a| w.put_answer(a));
        assert_eq!([7, 3].map(|n| w.sought_by(oid(n)).count()), [0; 2]);
        assert!(w.not_found(oid(1), oid(9)).is_some());
        w.forget_happened(&[oid(1)]);
        assert_eq!(w.sought_by(oid(1)).count(), 0);
        w.present.at.set_reach(Reach::Everything, [], Frame(2));
        assert_eq!(w.looked_input(Frame(3), keys.key(0), &l(1)), Err(Reason::Invalid { field: None }));
    }

    /// No reader has more rows than it may, and the oldest go. An entry is written one way only.
    #[test]
    fn there_is_an_end_to_them() {
        let keys = TestKeys::new(1, 2);
        let mut w = world(&keys);
        for n in 0..(MOST_SOUGHT / MOST_LOOKED + 1) as u128 {
            let ids: Vec<u128> = (0..MOST_LOOKED as u128).map(|k| 10_000 - 100 * n + k).collect();
            w.put_answer(&Answer { signed: Frame(9), of: of(1, Some(n as u64 + 1), &ids) });
        }
        assert_eq!(w.sought_by(oid(1)).count(), MOST_SOUGHT);
        assert_eq!((w.not_found(oid(1), oid(10_000)), w.not_found(oid(1), oid(9_900))), (None, Some(Frame(2))));
        let of = |ids: &[u128]| Input::Looked(of(1, Some(3), ids));
        let found = Input::Looked(Looked { since: None, ..super::tests::of(1, None, &[4]) });
        assert_eq!(Input::decode(&found.encode()), Some(found));
        let b = of(&[4, 7]).encode();
        assert_eq!(Input::decode(&b), Some(of(&[4, 7])));
        assert!((0..b.len()).all(|n| Input::decode(&b[..n]).is_none()));
        for wrong in [&[][..], &[7, 4], &[4, 4], &[0, 4]] {
            assert_eq!(Input::decode(&of(wrong).encode()), None, "{wrong:?}");
        }
        assert_eq!(of(&[4]).named_objects(), []);
    }
}
