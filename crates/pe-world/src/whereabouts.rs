//! Where things are that aren't here (`regions/63-finding-by-id.md`): what this machine saw or was told last, and how it
//! goes on asking. An id says nothing about places, and a reference stays the bare id.
//!
//! **A hint is never an answer.** It says where to look. That a thing is somewhere is proven by that cell's signed content,
//! and that it is gone by the mark of its removal. So hints aren't signed, hashed or saved, a wrong one costs time and
//! never a wrong result, and each machine drops them as it likes.
//!
//! **"Not found" isn't "gone" either.** Once everybody who could know has said that they don't, somebody may sign that the
//! thing wasn't found as of a frame, so that a dead reference doesn't keep its reader from settling for ever.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use pe_core::coords::CellKey;
use pe_core::{Frame, MemberKey, ObjectId};
pub use pe_seams::told::Seen;

use crate::here::Found;
use crate::world::World;

/// The most hints kept: about 5 MB. The ones told of longest ago go first.
pub const MOST_HINTS: usize = 100_000;

/// How long a search goes on at least before anybody may say that it found nothing, in milliseconds: somebody who has just
/// come may not have told what they know yet.
pub const SEARCH_MS: u64 = 3_000;

/// How long somebody who was asked has to answer, in milliseconds. After that they count as knowing nothing: somebody whose
/// machine or line is stuck would keep the reader's cell open for everybody.
pub const ANSWERS_WITHIN_MS: u64 = 4_000;

/// How long a search waits for answers at most, in milliseconds, however late somebody was asked: what comes of it has to be
/// signed within [`crate::sought::SIGNED_WITHIN_S`].
pub const SEARCH_MOST_MS: u64 = 7_000;

/// The hints of a machine.
#[derive(Clone, Debug, Default)]
pub struct Whereabouts {
    /// Each with its place in `told`.
    seen: HashMap<ObjectId, (Seen, u64)>,
    told: BTreeMap<u64, ObjectId>,
    next: u64,
}

impl Whereabouts {
    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    pub fn of(&self, id: ObjectId) -> Option<Seen> {
        self.seen.get(&id).map(|s| s.0)
    }

    /// `id` was seen somewhere. The later frame counts, whoever tells first.
    pub fn tell(&mut self, id: ObjectId, seen: Seen) {
        if let Some((had, place)) = self.seen.get(&id).copied() {
            if had.at > seen.at {
                return;
            }
            self.told.remove(&place);
        } else if self.seen.len() >= MOST_HINTS
            && let Some((_, oldest)) = self.told.pop_first()
        {
            self.seen.remove(&oldest);
        }
        self.next += 1;
        self.told.insert(self.next, id);
        self.seen.insert(id, (seen, self.next));
    }

    /// `cell` as it was at `at` is here, and `id` isn't in it: a hint that it was there up to then is worth nothing any more.
    /// A later one stands, since it may have come there after.
    pub fn not_there(&mut self, id: ObjectId, cell: &CellKey, at: Frame) {
        if let Some((_, place)) = self.seen.get(&id).filter(|(s, _)| s.cell == *cell && s.at <= at) {
            self.told.remove(place);
            self.seen.remove(&id);
        }
    }

    /// What this machine can tell others of `ids`: where they are if they are here, where they went from if they are gone, so
    /// that whoever asks finds the proof there, else the hints.
    pub fn for_others(&self, w: &World, ids: impl IntoIterator<Item = ObjectId>) -> Vec<(ObjectId, Seen)> {
        let (places, at) = (w.places(), w.store().frame());
        let here = |id| Some(Seen { cell: places.cell(id)?, at });
        let gone = |id| Some(Seen { cell: w.tombstone_cell(id)?, at });
        ids.into_iter().filter_map(|id| Some((id, here(id).or_else(|| gone(id)).or_else(|| self.of(id))?))).collect()
    }

    /// `ids` are let go of, in the state `w` that still has them.
    pub fn let_go(&mut self, w: &World, ids: impl IntoIterator<Item = ObjectId>) {
        let (places, at) = (w.places(), w.store().frame());
        for id in ids {
            if let Some(cell) = places.cell(id) {
                self.tell(id, Seen { cell, at });
            }
        }
    }
}

/// Where to go on looking for a thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Here,
    /// It was removed at this frame.
    Gone {
        since: Frame,
    },
    /// There is none. Only a machine with the whole world says so.
    Never,
    /// It may be in this cell, which isn't here.
    In(CellKey),
    /// Nothing here says where: the others have to be asked.
    Ask,
}

impl World {
    /// Where to go on looking for `id`, by what this machine has and by its hints.
    pub fn look_for(&self, id: ObjectId, hints: &Whereabouts) -> Look {
        match self.find(id) {
            Found::Here => Look::Here,
            Found::Gone { .. } => Look::Gone { since: self.tombstone(id).map_or(self.store().frame(), |t| t.frame) },
            Found::Never => Look::Never,
            // A cell that is here doesn't have it, whatever the hint says.
            Found::NotHere => match hints.of(id) {
                Some(seen) if !self.here().has(&seen.cell) => Look::In(seen.cell),
                _ => Look::Ask,
            },
        }
    }
}

/// What somebody says who was asked for a thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    /// Where to look.
    Seen(Seen),
    /// They have no hint. Not that it doesn't exist.
    Unknown,
}

/// One thing that is being looked for.
#[derive(Clone, Debug)]
struct Search {
    began_ms: u64,
    /// Whom this machine has asked, when, and what they said to the last question.
    asked: BTreeMap<MemberKey, (u64, Option<Said>)>,
}

/// What a machine is looking for. It knows no network: [`Searches::next`] says whom to ask, and whoever sends and receives
/// brings back what they said.
#[derive(Clone, Debug, Default)]
pub struct Searches(BTreeMap<ObjectId, Search>);

/// What to do next about a search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Ask these.
    Ask(Vec<MemberKey>),
    /// Some haven't answered yet, or it is too early to give up.
    Wait,
    /// Nobody knows. Whoever is present where it is read may sign that it isn't found.
    NotFound,
}

impl Searches {
    /// Looks for `id` from now on, if it doesn't already.
    pub fn begin(&mut self, id: ObjectId, now_ms: u64) {
        self.0.entry(id).or_insert_with(|| Search { began_ms: now_ms, asked: BTreeMap::new() });
    }

    /// It was found, or nobody wants to know any more.
    pub fn end(&mut self, id: ObjectId) {
        self.0.remove(&id);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn ids(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.0.keys().copied()
    }

    /// `from` said this of `id`. What nobody asked them for counts for nothing.
    pub fn said(&mut self, id: ObjectId, from: MemberKey, what: Said, hints: &mut Whereabouts) {
        let Some(answer) = self.0.get_mut(&id).and_then(|s| s.asked.get_mut(&from)) else { return };
        answer.1 = Some(what);
        if let Said::Seen(seen) = what {
            hints.tell(id, seen);
        }
    }

    /// The hints led nowhere: those who gave one are asked again, since the thing may have gone on meanwhile, and the others
    /// have nothing to add.
    pub fn led_nowhere(&mut self, id: ObjectId) {
        if let Some(s) = self.0.get_mut(&id) {
            s.asked.retain(|_, (_, said)| !matches!(said, Some(Said::Seen(_))));
        }
    }

    /// What to do next about `id`, with `connected` to ask. Whoever is asked here counts as asked.
    pub fn next(&mut self, id: ObjectId, connected: &BTreeSet<MemberKey>, now_ms: u64) -> Option<Next> {
        let s = self.0.get_mut(&id)?;
        // Who left can't say anything any more, and is asked anew if they come back.
        s.asked.retain(|m, _| connected.contains(m));
        let ask: Vec<MemberKey> = connected.iter().filter(|m| !s.asked.contains_key(m)).copied().collect();
        if !ask.is_empty() {
            s.asked.extend(ask.iter().map(|&m| (m, (now_ms, None))));
            return Some(Next::Ask(ask));
        }
        let took = now_ms.saturating_sub(s.began_ms);
        let nobody = s.asked.values().all(|(at, said)| match said {
            Some(Said::Unknown) => true,
            Some(Said::Seen(_)) => false,
            None => now_ms.saturating_sub(*at) >= ANSWERS_WITHIN_MS || took >= SEARCH_MOST_MS,
        });
        let enough = took >= SEARCH_MS;
        Some(if nobody && enough { Next::NotFound } else { Next::Wait })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::here::{CellState, Here, Known};
    use crate::{BlobStore, GENESIS};
    use pe_core::coords::{Offset, Pos};
    use pe_sim::Transform;

    fn id(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn cell(x: i128) -> CellKey {
        CellKey { level: -5, c: [x, 0, 0] }
    }

    fn seen(x: i128, at: u64) -> Seen {
        Seen { cell: cell(x), at: Frame(at) }
    }

    /// The later sighting counts in whatever order they are told, and a cell without the thing refutes only what is older.
    #[test]
    fn the_latest_hint_counts() {
        let mut h = Whereabouts::default();
        for (x, at) in [(1, 10), (2, 30), (3, 20)] {
            h.tell(id(7), seen(x, at));
        }
        assert_eq!(h.of(id(7)), Some(seen(2, 30)));
        h.not_there(id(7), &cell(2), Frame(29));
        h.not_there(id(7), &cell(3), Frame(99));
        assert_eq!(h.of(id(7)), Some(seen(2, 30)), "it came there later, or wasn't said to be there");
        h.not_there(id(7), &cell(2), Frame(30));
        assert_eq!((h.of(id(7)), h.len()), (None, 0));
    }

    /// It never holds more than it may, and what goes is what was told of longest ago.
    #[test]
    fn the_oldest_hints_go_first() {
        let mut h = Whereabouts::default();
        for n in 0..MOST_HINTS as u128 {
            h.tell(id(n + 1), seen(0, 1));
        }
        h.tell(id(1), seen(1, 2));
        h.tell(id(0xffff_ffff), seen(2, 3));
        assert_eq!((h.len(), h.told.len()), (MOST_HINTS, MOST_HINTS));
        assert!(h.of(id(1)).is_some() && h.of(id(2)).is_none() && h.of(id(3)).is_some());
    }

    /// Three answers stay apart, and a hint is only where to look next. Red: what no hint names is gone; a hint is believed
    /// though the cell is here without the thing.
    #[test]
    fn a_hint_is_no_answer() {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        w.create(id(1), None, MemberKey([1; 32]), GENESIS).unwrap();
        let at = Pos::ORIGIN.checked_add(Offset([5.0, 5.0, 5.0])).expect("near");
        w.store.insert(id(1), Transform::at(at)).unwrap();
        let mut h = Whereabouts::default();
        assert_eq!((w.look_for(id(1), &h), w.look_for(id(2), &h)), (Look::Here, Look::Never));
        h.tell(id(2), seen(4, 9));
        assert_eq!(w.look_for(id(2), &h), Look::Never, "a whole world knows better than any hint");

        let mut here = Here::only_from(-4);
        here.set(cell(0), Known { state: CellState::Whole { since: Frame(0) }, within: true });
        w.set_here(here.clone());
        assert_eq!((w.look_for(id(1), &h), w.look_for(id(2), &h)), (Look::Here, Look::In(cell(4))));
        assert_eq!(w.look_for(id(3), &h), Look::Ask, "never gone");
        here.set(cell(4), Known { state: CellState::Coming, within: true });
        w.set_here(here.clone());
        assert_eq!(w.look_for(id(2), &h), Look::In(cell(4)), "on its way isn't here");
        here.set(cell(4), Known { state: CellState::Whole { since: Frame(9) }, within: true });
        w.set_here(here);
        assert_eq!(w.look_for(id(2), &h), Look::Ask);
        // What is here is told as it is, and what isn't by the hint.
        assert_eq!(h.for_others(&w, [id(1), id(2), id(3)]), [(id(1), seen(0, 0)), (id(2), seen(4, 9))]);
    }

    /// Nobody gives up before all who are connected have said that they don't know, or have had their time to, nor right away. Red:
    /// who hasn't answered yet counts as not knowing; one who never does is waited for.
    #[test]
    fn only_what_nobody_knows_is_not_found() {
        let who = |n: u8| MemberKey([n; 32]);
        let mut there = BTreeSet::from([who(1), who(2)]);
        let (mut s, mut h) = (Searches::default(), Whereabouts::default());
        assert_eq!(s.next(id(5), &there, 0), None, "nobody looks for it");
        s.begin(id(5), 1_000);
        assert_eq!(s.next(id(5), &there, 1_000), Some(Next::Ask(vec![who(1), who(2)])));
        s.said(id(5), who(1), Said::Unknown, &mut h);
        s.said(id(5), who(9), Said::Seen(seen(1, 1)), &mut h);
        assert!(h.is_empty(), "nobody asked them");
        let late = 1_000 + ANSWERS_WITHIN_MS;
        assert_eq!(s.next(id(5), &there, late - 1), Some(Next::Wait), "the second hasn't answered");
        assert_eq!(s.clone().next(id(5), &there, late), Some(Next::NotFound), "and never will");
        // The second knows, but it isn't there any more: they are asked again.
        s.said(id(5), who(2), Said::Seen(seen(3, 40)), &mut h);
        assert_eq!((s.next(id(5), &there, 60_000), h.of(id(5))), (Some(Next::Wait), Some(seen(3, 40))));
        h.not_there(id(5), &cell(3), Frame(50));
        s.led_nowhere(id(5));
        assert_eq!(s.next(id(5), &there, 60_000), Some(Next::Ask(vec![who(2)])));
        s.said(id(5), who(2), Said::Unknown, &mut h);
        // Somebody new is asked too, and who leaves is waited for no longer.
        there.insert(who(3));
        assert_eq!(s.next(id(5), &there, 60_000), Some(Next::Ask(vec![who(3)])));
        there.remove(&who(3));
        assert_eq!(s.next(id(5), &there, 60_000), Some(Next::NotFound));
        // Not right away, even if all have answered, or nobody is there.
        s.begin(id(6), 60_000);
        let nobody = BTreeSet::new();
        assert_eq!(s.next(id(6), &nobody, 60_000 + SEARCH_MS - 1), Some(Next::Wait));
        assert_eq!(s.next(id(6), &nobody, 60_000 + SEARCH_MS), Some(Next::NotFound));
        s.end(id(6));
        assert_eq!(s.ids().collect::<Vec<_>>(), [id(5)]);
    }
}
