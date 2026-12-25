//! An admin's yes to joining two histories (world-model.md 3.5d): somebody who left, crashed or was set aside comes back after more
//! than about a minute and built meanwhile, or a place gets its real state that was used without it for longer than that.
//!
//! - **It is signed only once both versions are saved** on the PC of the admin who says it. So it means both, and nothing is joined
//!   that nobody can go back from.
//! - **The first one counts,** in the agreed order, for each one it names. A later one changes nothing, and is no error: two
//!   admins may press at the same moment. "Later" is no entry at all.
//! - **It covers all that somebody did apart up to that end.** If an earlier leave of theirs turns up later, the end moves to an
//!   earlier frame, and the yes holds for it too.
//! - **It rests on what may still change** until its frame is settled: a kick of that admin may come in with an earlier stamp. So the
//!   result of a joining goes in only after that ([`Said::at`]).
//! - **If the two can't be joined,** an admin says which one stays, also after a yes to joining them.
//! - **It says nothing of whether there is such a return.** The ends are forgotten ten minutes after they are known
//!   ([`crate::presence`]), and a yes may come hours later. One to nothing does nothing.
//!
//! The rows follow from the entries alone, so everybody has the same. They are the session's, and aren't saved with the domain: once
//! nobody is there any more, there is nothing left to join with.

use std::collections::BTreeMap;
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::{EntryRef, Frame, Hash, MemberKey};
use pe_seams::Reason;
use pe_seams::presence::{read_cell, write_cell};

use crate::presence::{Copied, Real};
use crate::world::{World, perm};

/// Whose history a yes is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Whose {
    /// All that `who` did apart before they were let in anew, at frame `began`. Everybody has the same one, and an end of theirs
    /// that moves doesn't change it.
    Return { who: MemberKey, began: Frame },
    /// The real state of a cell that began without it: that copy.
    Place { cell: CellKey, copy: Copied },
    /// Of all cells of which `by` said up to `to` that they have the real state, and that wait for a yes. `hash` says which those are
    /// and with which copies ([`World::waiting_places`]): whoever agrees has seen and saved these.
    Places { by: MemberKey, to: Frame, hash: Hash },
}

/// What an admin says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Answer {
    /// The two are joined.
    Join = 0,
    /// They can't be: what those who came back did stays, or the real state of the place.
    KeepTheirs = 1,
    /// They can't be: what is here stays.
    KeepOurs = 2,
}

impl Answer {
    fn from_byte(b: u8) -> Option<Answer> {
        [Answer::Join, Answer::KeepTheirs, Answer::KeepOurs].into_iter().find(|a| *a as u8 == b)
    }
}

/// An `Input::Agrees`: one answer for all who were apart together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agrees {
    pub answer: Answer,
    /// In order, each once, [`MOST`] at the most.
    pub to: Vec<Whose>,
}

/// The most that one entry names.
pub const MOST: usize = 8;
/// The most rows there are. The oldest go first.
pub const ROWS: usize = 64;

/// Who said something, when, and with which entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Said {
    pub answer: Answer,
    pub by: MemberKey,
    pub at: Frame,
    pub entry: EntryRef,
}

/// What admins said of one history: the first who had it joined, and the first who said which one stays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Agreed {
    pub join: Option<Said>,
    pub keep: Option<Said>,
}

impl Agreed {
    /// What counts now: that one of them stays, if somebody had to say so.
    pub fn counts(&self) -> Option<&Said> {
        self.keep.as_ref().or(self.join.as_ref())
    }

    /// The first one of a kind counts.
    pub(crate) fn say(&mut self, s: Said) {
        let of = if s.answer == Answer::Join { &mut self.join } else { &mut self.keep };
        of.get_or_insert(s);
    }

    /// `flags u8`, 1 with a yes to joining and 2 with one that stays, then for each `the answer u8 ‖ by 32 ‖ frame u64 ‖ the entry's id
    /// 32`.
    pub(crate) fn write(&self, v: &mut Vec<u8>) {
        v.push(u8::from(self.join.is_some()) | u8::from(self.keep.is_some()) << 1);
        for s in self.join.iter().chain(&self.keep) {
            v.push(s.answer as u8);
            v.extend(s.by.0);
            v.extend(s.at.0.to_le_bytes());
            v.extend(s.entry.0.0);
        }
    }

    pub(crate) fn read(v: &mut &[u8]) -> Option<Agreed> {
        let said = |v: &mut &[u8]| {
            Some(Said {
                answer: Answer::from_byte(arr::<1>(v)?[0])?,
                by: MemberKey(arr(v)?),
                at: Frame(u64::from_le_bytes(arr(v)?)),
                entry: EntryRef(Hash(arr(v)?)),
            })
        };
        let [flags] = arr(v)?;
        let join = if flags & 1 != 0 { Some(said(v)?) } else { None };
        let keep = if flags & 2 != 0 { Some(said(v)?) } else { None };
        let right =
            flags < 4 && join.is_none_or(|s| s.answer == Answer::Join) && keep.is_none_or(|s| s.answer != Answer::Join);
        right.then_some(Agreed { join, keep })
    }

    /// When it was first spoken of.
    fn first(&self) -> Frame {
        self.join.iter().chain(&self.keep).map(|s| s.at).min().unwrap_or_default()
    }
}

/// What was said, by whose history it is.
pub type All = BTreeMap<Whose, Agreed>;

fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (a, rest) = b.split_at_checked(n)?;
    *b = rest;
    Some(a)
}

fn arr<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
    take(b, N)?.try_into().ok()
}

/// `0 ‖ who 32 ‖ began u64`; `1 ‖ the cell ‖ its hash 32 ‖ its step u64`; or `2 ‖ by 32 ‖ to u64 ‖ the hash 32`; big-endian.
fn write_whose(out: &mut Vec<u8>, w: &Whose) {
    match w {
        Whose::Return { who, began } => {
            out.push(0);
            out.extend(who.0);
            out.extend(began.0.to_be_bytes());
        }
        Whose::Place { cell, copy } => {
            out.push(1);
            write_cell(out, cell);
            out.extend(copy.hash.0);
            out.extend(copy.step.to_be_bytes());
        }
        Whose::Places { by, to, hash } => {
            out.push(2);
            out.extend(by.0);
            out.extend(to.0.to_be_bytes());
            out.extend(hash.0);
        }
    }
}

fn read_whose(b: &mut &[u8]) -> Option<Whose> {
    Some(match arr::<1>(b)? {
        [0] => Whose::Return { who: MemberKey(arr(b)?), began: Frame(u64::from_be_bytes(arr(b)?)) },
        [1] => {
            let (cell, hash) = (read_cell(b)?, Hash(arr(b)?));
            Whose::Place { cell, copy: Copied { hash, step: u64::from_be_bytes(arr(b)?) } }
        }
        [2] => Whose::Places { by: MemberKey(arr(b)?), to: Frame(u64::from_be_bytes(arr(b)?)), hash: Hash(arr(b)?) },
        _ => return None,
    })
}

impl Agrees {
    /// `the answer u8 ‖ how many u8 ‖ whose, in order`.
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        out.extend([self.answer as u8, self.to.len().min(255) as u8]);
        self.to.iter().for_each(|w| write_whose(out, w));
    }

    pub(crate) fn decode(b: &mut &[u8]) -> Option<Agrees> {
        let [answer, n] = arr(b)?;
        (1..=MOST).contains(&usize::from(n)).then_some(())?;
        let to = (0..n).map(|_| read_whose(b)).collect::<Option<Vec<_>>>()?;
        let answer = Answer::from_byte(answer)?;
        to.is_sorted_by(|a, b| a < b).then_some(Agrees { answer, to })
    }
}

/// The table's entries (6.6): whose, as in the entry; and what was said ([`Agreed::write`]).
pub(crate) fn entries(t: &All) -> Vec<(Vec<u8>, Vec<u8>)> {
    let row = |(w, a): (&Whose, &Agreed)| {
        let (mut k, mut v) = (Vec::new(), Vec::new());
        write_whose(&mut k, w);
        a.write(&mut v);
        (k, v)
    };
    t.iter().map(row).collect()
}

/// The table from its entries; `None` for any [`entries`] wouldn't write.
pub(crate) fn from_entries(entries: &[(&[u8], &[u8])]) -> Option<All> {
    let mut out = All::new();
    for &(mut k, mut v) in entries {
        let (w, a) = (read_whose(&mut k)?, Agreed::read(&mut v)?);
        if !k.is_empty() || !v.is_empty() || a.counts().is_none() || out.insert(w, a).is_some() {
            return None;
        }
    }
    (out.len() <= ROWS).then_some(out)
}

impl World {
    /// What admins said of joining this history with the one here. Of a return the word on that end, or else the one on the next
    /// end of theirs that anybody spoke of.
    pub fn agreed(&self, whose: &Whose) -> Option<&Agreed> {
        match *whose {
            Whose::Return { who, began } => {
                let later = Whose::Return { who, began }..=Whose::Return { who, began: Frame(u64::MAX) };
                self.agreed.range(later).next().map(|(_, a)| a)
            }
            Whose::Place { .. } | Whose::Places { .. } => self.agreed.get(whose),
        }
    }

    /// The cells of which `by` said up to `to` that they have the real state, and of which nobody has agreed yet though somebody has to;
    /// and the hash that names just these with their copies.
    pub fn waiting_places(&self, by: MemberKey, to: Frame) -> (Vec<(CellKey, Real)>, Hash) {
        let hz = self.rate().hz();
        let waits = |r: &Real| r.by == by && r.here <= to && r.decided(hz).is_none();
        let all: Vec<_> = self.real_states().filter(|(_, r)| waits(r)).map(|(c, r)| (*c, *r)).collect();
        let mut h = pe_core::commit::Hasher::new("pe.world.places.v1");
        for (cell, r) in &all {
            let mut b = Vec::new();
            write_cell(&mut b, cell);
            h.write(&b).write(&r.copy.hash.0).write_u64(r.copy.step).write_u64(r.shared.0).write(&r.bytes.0);
        }
        (all, h.finish())
    }

    /// An admin's answer.
    pub(crate) fn agrees_input(
        &mut self,
        frame: Frame,
        author: MemberKey,
        entry: EntryRef,
        a: Agrees,
    ) -> Result<(), Reason> {
        if !self.permits(author, perm::ADMIN) {
            return Err(Reason::NoPermission);
        }
        // Nothing is apart from a frame on that hasn't come.
        let ahead = |w: &Whose| matches!(w, Whose::Return { began: f, .. } | Whose::Places { to: f, .. } if *f > frame);
        if a.to.iter().any(ahead) {
            return Err(Reason::Invalid { field: None });
        }
        let said = Said { answer: a.answer, by: author, at: frame, entry };
        // The cells it is about. A yes to many that was given before is none of these any more, and no error.
        let mut cells: Vec<CellKey> = Vec::new();
        for w in &a.to {
            match *w {
                Whose::Return { .. } => {}
                Whose::Place { cell, copy } => {
                    let same = self.real_states().any(|(c, r)| *c == cell && r.copy == copy);
                    cells.extend(same.then_some(cell));
                }
                Whose::Places { by, to, hash } => {
                    if self.agreed.get(w).is_some_and(|a| a.join.is_some()) {
                        continue;
                    }
                    let (all, now) = self.waiting_places(by, to);
                    // Which one stays is said of each by itself: some of them may have been joined.
                    if a.answer != Answer::Join || now != hash || all.is_empty() {
                        return Err(Reason::Invalid { field: None });
                    }
                    cells.extend(all.iter().map(|(c, _)| *c));
                }
            }
        }
        self.present.say(&cells, said);
        let all = Arc::make_mut(&mut self.agreed);
        for w in a.to {
            all.entry(w).or_default().say(said);
        }
        while all.len() > ROWS {
            let oldest = all.iter().map(|(w, a)| (a.first(), *w)).min().expect("there are some").1;
            all.remove(&oldest);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{Class, Outcome};

    use super::*;
    use crate::Input;

    const F: Frame = Frame(100);

    fn back(n: u8, began: u64) -> Whose {
        Whose::Return { who: MemberKey([n; 32]), began: Frame(began) }
    }

    fn place(x: i128) -> Whose {
        let cell = CellKey { level: pe_seams::presence::ORDINARY, c: [x, 0, -2] };
        Whose::Place { cell, copy: Copied { hash: Hash([4; 32]), step: 70 } }
    }

    /// Two admins and a guest.
    fn world(keys: &TestKeys) -> World {
        let mut w = World::new(1, crate::BlobStore::default());
        w.set_member(keys.key(0), perm::ADMIN);
        w.set_member(keys.key(1), perm::ADMIN);
        w.set_member(keys.key(2), perm::EDITOR);
        w
    }

    fn says(w: &mut World, b: &mut EntryBuilder, at: Frame, answer: Answer, to: Vec<Whose>) -> (EntryRef, Outcome) {
        let e = b.next(Class::Input, at, Input::Agrees(Agrees { answer, to }).encode().into());
        (e.id(), w.apply_input(at, &e).0)
    }

    /// Only an admin's counts, and the first one, for each history it names: also a second admin's at the same moment is no error,
    /// and takes nothing from it. One names all who were apart together, and each is found by itself. Red with a guest's taken,
    /// and with the last one counting.
    #[test]
    fn the_first_admin_s_yes_counts() {
        let keys = TestKeys::new(3, 3);
        let mut w = world(&keys);
        let mut by = [0, 1, 2].map(|n| EntryBuilder::new(&keys, n));
        let refused = says(&mut w, &mut by[2], F, Answer::Join, vec![back(8, 40)]).1;
        assert_eq!(refused, Outcome::Refused { op: None, reason: Reason::NoPermission });
        assert_eq!(w.agreed(&back(8, 40)), None);

        let (first, done) = says(&mut w, &mut by[0], F, Answer::Join, vec![back(8, 40), back(9, 41)]);
        assert!(matches!(done, Outcome::Applied { .. }));
        let (_, again) = says(&mut w, &mut by[1], F.next(), Answer::Join, vec![back(7, 9), back(8, 40)]);
        assert!(matches!(again, Outcome::Applied { .. }), "it's no error");
        for whose in [back(8, 40), back(9, 41)] {
            let said = w.agreed(&whose).and_then(Agreed::counts).expect("a yes");
            assert_eq!((said.by, said.at, said.entry, said.answer), (keys.key(0), F, first, Answer::Join));
        }
        assert_eq!(w.agreed(&back(7, 9)).unwrap().counts().unwrap().by, keys.key(1), "what only the second one named");
        assert_eq!((w.agreed(&back(8, 41)), w.agreed(&place(1))), (None, None), "another parting, another matter");
        assert_eq!(w.agreed(&back(8, 33)), w.agreed(&back(8, 40)), "their own earlier leave turned up");
        assert_eq!(w.agreed(&back(7, 40)), None, "nobody else's");
    }

    /// If two can't be joined, the first admin who says which one stays has the last word, whoever had said yes before.
    #[test]
    fn which_one_stays_counts_over_a_yes() {
        let keys = TestKeys::new(3, 3);
        let mut w = world(&keys);
        let mut by = [0, 1].map(|n| EntryBuilder::new(&keys, n));
        says(&mut w, &mut by[0], F, Answer::Join, vec![place(3)]);
        says(&mut w, &mut by[1], F, Answer::KeepTheirs, vec![place(3)]);
        says(&mut w, &mut by[0], F.next(), Answer::KeepOurs, vec![place(3)]);
        says(&mut w, &mut by[0], F.next(), Answer::Join, vec![place(3)]);
        let a = w.agreed(&place(3)).unwrap();
        assert_eq!((a.counts().unwrap().answer, a.join.unwrap().at), (Answer::KeepTheirs, F));
    }

    /// One yes to all that somebody brought names just the cells that waited, and which copies: with one more it is none, and what waits
    /// after it is another matter. Which one stays is said of a cell by itself, also after a yes. Red with the hash not looked at, and
    /// with a row that needs no yes counted in.
    #[test]
    fn one_yes_covers_all_that_somebody_brought() {
        let keys = TestKeys::new(3, 3);
        let mut w = world(&keys);
        let mut by = [0, 1, 2].map(|n| EntryBuilder::new(&keys, n));
        let guest = keys.key(2);
        let cell = |x: i128| CellKey { level: pe_seams::presence::ORDINARY, c: [x, 0, -2] };
        let real = |here: u64, by_admin: bool| Real {
            copy: Copied { hash: Hash([4; 32]), step: 70 },
            from: Frame(20),
            began: None,
            shared: Frame(0),
            bytes: Hash([5; 32]),
            here: Frame(here),
            by: guest,
            by_admin,
            said: Agreed::default(),
        };
        w.present.set_real([(cell(1), real(30, false)), (cell(2), real(31, false)), (cell(3), real(32, true))]);
        let of = |w: &World, to: u64| {
            let (all, hash) = w.waiting_places(guest, Frame(to));
            (all.len(), Whose::Places { by: guest, to: Frame(to), hash })
        };
        let decided = |w: &World| w.real_states().map(|(_, r)| r.decided(60)).collect::<Vec<_>>();
        let itself = Some((Frame(32), Answer::Join));
        assert_eq!(decided(&w), [None, None, itself]);
        let ((one, first), (two, both)) = (of(&w, 30), of(&w, 40));
        assert_eq!((one, two), (1, 2));

        // A better copy of one came meanwhile.
        w.present.set_real([(cell(2), Real { copy: Copied { hash: Hash([3; 32]), step: 71 }, ..real(35, false) })]);
        let refused = Outcome::Refused { op: None, reason: Reason::Invalid { field: None } };
        assert_eq!(says(&mut w, &mut by[0], F, Answer::Join, vec![both]).1, refused);
        assert_eq!(says(&mut w, &mut by[0], F, Answer::KeepOurs, vec![first]).1, refused, "that is said of one alone");
        assert_eq!(decided(&w), [None, None, itself]);
        let done = |o: Outcome| matches!(o, Outcome::Applied { .. });
        assert!(done(says(&mut w, &mut by[0], F, Answer::Join, vec![first]).1));
        assert_eq!(decided(&w), [Some((F, Answer::Join)), None, itself]);
        assert!(done(says(&mut w, &mut by[1], F.next(), Answer::Join, vec![first]).1), "it's no error");
        assert_eq!(w.agreed(&first).unwrap().counts().unwrap().by, keys.key(0));
        let (n, rest) = of(&w, 40);
        assert_eq!((n, w.agreed(&rest)), (1, None));
        assert!(done(says(&mut w, &mut by[1], Frame(120), Answer::Join, vec![rest]).1));

        let one = Whose::Place { cell: cell(1), copy: real(0, false).copy };
        assert!(done(says(&mut w, &mut by[1], Frame(130), Answer::KeepOurs, vec![one]).1));
        let kept = Some((Frame(130), Answer::KeepOurs));
        assert_eq!(decided(&w), [kept, Some((Frame(120), Answer::Join)), itself]);
    }

    /// The entry and the table come back from their bytes, and nothing else is one: not an empty one, nor one with too many names,
    /// out of order or twice, nor an unknown answer.
    #[test]
    fn it_is_written_one_way() {
        let of = |to: Vec<Whose>| Input::Agrees(Agrees { answer: Answer::KeepOurs, to });
        let i = of(vec![
            back(1, 3),
            back(1, 4),
            back(2, 0),
            place(-7),
            Whose::Places { by: MemberKey([1; 32]), to: Frame(9), hash: Hash([6; 32]) },
        ]);
        let b = i.encode();
        assert_eq!(Input::decode(&b).as_ref(), Some(&i));
        assert!(i.named_objects().is_empty());
        for n in 0..b.len() {
            assert_eq!(Input::decode(&b[..n]), None, "cut at {n}");
        }
        for (at, bit) in (0..b.len()).flat_map(|at| (0..8).map(move |bit| (at, bit))) {
            let mut other = b.clone();
            other[at] ^= 1 << bit;
            assert!(Input::decode(&other).is_none_or(|o| o.encode() == other), "byte {at}, bit {bit}");
        }
        let many = |n: u8| (0..n).map(|k| back(k, 1)).collect::<Vec<_>>();
        assert!(Input::decode(&of(many(8)).encode()).is_some());
        for wrong in [many(0), many(9), vec![back(2, 0), back(1, 0)], vec![back(1, 0), back(1, 0)]] {
            assert_eq!(Input::decode(&of(wrong).encode()), None);
        }

        let keys = TestKeys::new(3, 3);
        let mut w = world(&keys);
        let mut a = EntryBuilder::new(&keys, 0);
        says(&mut w, &mut a, F, Answer::Join, vec![back(1, 3), place(2)]);
        says(&mut w, &mut a, F, Answer::KeepOurs, vec![place(2), place(5)]);
        let rows = entries(&w.agreed);
        assert_eq!(rows.len(), 3);
        let borrowed: Vec<(&[u8], &[u8])> = rows.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        assert_eq!(from_entries(&borrowed).as_ref(), Some(&*w.agreed));
        assert_eq!(from_entries(&[borrowed[0], borrowed[0]]), None, "one row twice");
        for n in 0..borrowed[1].1.len() {
            assert_eq!(from_entries(&[(borrowed[1].0, &borrowed[1].1[..n])]), None, "a value cut at {n}");
        }
    }

    /// There are never more rows than [`ROWS`]: the oldest go, by when they were first spoken of. One about a parting that hasn't
    /// been yet is refused.
    #[test]
    fn the_oldest_rows_go() {
        let keys = TestKeys::new(3, 3);
        let mut w = world(&keys);
        let mut a = EntryBuilder::new(&keys, 0);
        for f in 0..70u64 {
            says(&mut w, &mut a, Frame(200 + f), Answer::Join, vec![back(1, f)]);
            // Speaking of it again makes it no younger.
            says(&mut w, &mut a, Frame(200 + f), Answer::Join, vec![back(1, 0)]);
        }
        assert_eq!(w.agreed.len(), ROWS);
        assert!(
            w.agreed(&back(1, 69)).is_some()
                && w.agreed.contains_key(&back(1, 7))
                && !w.agreed.contains_key(&back(1, 2))
        );
        let (_, o) = says(&mut w, &mut a, Frame(300), Answer::Join, vec![back(1, 301)]);
        assert_eq!(o, Outcome::Refused { op: None, reason: Reason::Invalid { field: None } });
    }
}
