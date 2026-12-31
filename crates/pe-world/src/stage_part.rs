//! What a logic stage may take for the truth in a part of a world (world-model.md 3.5a, logic.md 3.6a): of anything a script
//! asks for, whether it is here, a guess, or missing. "Not here" is never told a script as "there is none".

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::{CellKey, MIN_LEVEL, Offset, Pos};
use pe_core::{Frame, MemberKey, ObjectId};

use crate::here::{Found, Place};
use crate::world::World;

/// How sure an answer about something is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sure {
    /// It is as everybody has it, also if there is none.
    Yes,
    /// Something that led to it isn't here.
    Guess,
    /// It isn't here, and nothing here says what became of it.
    NotHere,
}

/// What of a part of a world is here only as it was: somebody else has been there since, and this machine wasn't told.
pub trait Others: Send + Sync {
    fn thing(&self, id: ObjectId) -> bool;
    /// Whether that's so of `id`, and whoever is there says what scripts do on it.
    fn runs_elsewhere(&self, id: ObjectId) -> bool;
    /// Whether this machine was told of `id` for this very step, by those who are there, and its own player isn't. [`Self::thing`] doesn't hold of it then, but whoever is there says
    /// what scripts do on it all the same.
    fn told_from_afar(&self, _id: ObjectId) -> bool {
        false
    }
    /// Whether this machine has worked out `id` since `at` without a break, or was told of it, and from a state that was right.
    fn followed_since(&self, id: ObjectId, at: Frame) -> bool;
    /// The same as [`Self::thing`] of all that is here of `cell`.
    fn place(&self, cell: &CellKey) -> bool;
    /// The same as [`Self::thing`] for some place within `radius` metres of `centre`.
    fn around(&self, centre: Pos, radius: f32) -> bool;
    /// Whether [`Self::thing`] holds of `id` only for want of a word from somebody nobody hears from. Then nobody can say how it is, and it runs here, as a guess.
    fn runs_as_guess(&self, _id: ObjectId) -> bool {
        false
    }
    /// Whether nobody hears from `who` now, so that the others go on without them.
    fn is_silent(&self, _who: &MemberKey) -> bool {
        false
    }
    /// The places within `radius` metres of `centre` of which the same holds. [`Self::around`] doesn't count those.
    fn guess_around(&self, _centre: Pos, _radius: f32) -> Vec<CellKey> {
        Vec::new()
    }
    /// The places within `radius` metres of `centre` that are old, if each has come here once at least since this player has been where `reader` is. Somebody goes on changing them,
    /// so they stay old for as long as those two are that near each other, and nothing is gained by waiting. Empty if one of them hasn't.
    fn late_around(&self, _reader: ObjectId, _centre: Pos, _radius: f32) -> Vec<CellKey> {
        Vec::new()
    }
    /// All the places within `radius` metres of `centre` that are old.
    fn old_around(&self, _centre: Pos, _radius: f32) -> Vec<CellKey> {
        Vec::new()
    }
    /// Who that is, for what runs so in `cell`.
    fn unheard(&self, _cell: &CellKey) -> Vec<MemberKey> {
        Vec::new()
    }
    /// As of which frame `cell` is right by itself, which is here as of `itself`: once all have begun anew it is as of then where this machine's version counts (`regions/101`).
    fn since_anew(&self, cell: &CellKey, itself: Frame) -> Frame {
        let _ = cell;
        itself
    }
    /// As of which frame `cell` is right, which by itself is as of `since`, where everything is as of `all` but for what those did of whom less is in than that. `words`: up to which
    /// frame it is, of each.
    fn right(&self, _cell: &CellKey, since: Frame, all: Frame, _words: &BTreeMap<MemberKey, Frame>) -> Frame {
        since.max(all)
    }
    /// The least of these, of those who were anywhere after it and before `all`.
    fn owed(&self, _all: Frame, _words: &BTreeMap<MemberKey, Frame>) -> Option<Frame> {
        None
    }
    /// The same for a cube, which is right by itself as of `since`: of those who were in it, or next to it, after their word. It may say so of an earlier frame than any place in the cube
    /// is right as of, never of a later one.
    fn owed_in(&self, _cube: &CellKey, since: Frame, all: Frame, words: &BTreeMap<MemberKey, Frame>) -> Option<Frame> {
        self.owed(all, words).map(|f| f.max(since))
    }
}

/// The world as a stage began, for what isn't here of it.
#[derive(Clone, Debug)]
pub struct StagePart(Arc<World>);

/// What was signed as not found at some time.
#[derive(Clone, Default)]
pub struct SoughtThen(crate::sought::Sought);

impl SoughtThen {
    /// The readers that are told something else than `before`.
    pub fn since(&self, before: &SoughtThen) -> Vec<ObjectId> {
        let mut out = Vec::new();
        if !self.0.ptr_eq(&before.0) {
            before.0.diff(&self.0, |id, _, _| out.push(id));
        }
        out
    }
}

impl StagePart {
    /// `None` for a world that is here whole and where nothing was signed as not found: then every answer is the truth, and
    /// nobody asks.
    pub fn of(w: &World) -> Option<StagePart> {
        (!w.here().is_all() || !w.open().is_empty() || !w.sought.is_empty()).then(|| StagePart(Arc::new(w.clone())))
    }

    /// Whether `id` was a guess as the stage began.
    pub fn is_open(&self, id: ObjectId) -> bool {
        self.0.open().things.contains_key(&id)
    }

    /// Whether `id` was a guess only for a place that isn't here ([`crate::open::Open::away`]): once that is here, it is none.
    pub fn is_away(&self, id: ObjectId) -> bool {
        self.0.open().away.contains(&id)
    }

    /// Whether the two were parts of one thing as the stage began.
    pub fn same_thing(&self, a: ObjectId, b: ObjectId) -> bool {
        let places = self.0.places();
        let of = |x: ObjectId| places.home(x).and_then(|h| h.thing);
        a == b || of(a).is_some_and(|t| of(b) == Some(t))
    }

    /// How sure is what the stage's store says of `id`, which `exists` there or doesn't.
    pub fn thing(&self, id: ObjectId, exists: bool) -> Sure {
        let w = &*self.0;
        if self.is_open(id) {
            return Sure::Guess;
        }
        if exists || id.is_none() {
            return Sure::Yes;
        }
        match w.find(id) {
            Found::NotHere => Sure::NotHere,
            // Whatever removed it may not have happened.
            Found::Gone { .. } if w.tombstone_cell(id).is_some_and(|c| w.open().cells.contains_key(&c)) => Sure::Guess,
            Found::Here | Found::Gone { .. } | Found::Never => Sure::Yes,
        }
    }

    /// Whether it was signed that what `reader` names `id` wasn't found (world-model.md 3.5c). Then that is the answer, also
    /// for whoever has it, but not for one that lies in the reader's own cell: whoever has that sees it.
    pub fn not_found(&self, reader: ObjectId, id: ObjectId) -> bool {
        self.0.not_found(reader, id).is_some()
    }

    /// All that was signed so.
    pub fn sought(&self) -> SoughtThen {
        SoughtThen(self.0.sought.clone())
    }

    /// The same for `id` with all that hangs below it.
    pub fn whole(&self, id: ObjectId, exists: bool) -> Sure {
        match self.thing(id, exists) {
            // One made in this stage has nothing below it that isn't here.
            Sure::Yes if self.0.find(id) == Found::Here && !self.0.children_whole(id) => Sure::NotHere,
            // What hangs there may be out of date.
            Sure::Yes if !self.old_below(id).is_empty() => Sure::Guess,
            sure => sure,
        }
    }

    /// All at or below `id` that is here only as it was.
    pub fn old_below(&self, id: ObjectId) -> Vec<ObjectId> {
        self.0.with_below([id].into()).into_iter().filter(|x| self.0.is_old_thing(*x)).collect()
    }

    /// The same for all that lies within `radius` metres of `centre`, whatever its size, if it matters to anybody what is there.
    pub fn around(&self, centre: Pos, radius: f32) -> Sure {
        let r = f64::from(radius);
        // Past the end of the space there is nothing to miss.
        let to = |r: f64| centre.checked_add(Offset([r; 3])).unwrap_or(centre);
        let (lo, hi) = (to(-r), to(r));
        // What is small and in nobody's ring isn't lacking: nobody has it, or finds it there ([`Presences::counts`]).
        let presences = self.0.presences();
        // Where the whole domain is here, a cell that the map doesn't name lacks nothing. Whether it is old is said by whoever knows who was there ([`Others::around`]). One that
        // is on its way is named, and is waited for (@pushout-eng).
        let here = self.0.here();
        let has_it = |c: &CellKey| self.0.has_everything() && here.known(c).is_none() && !here.is_coming_in(c);
        match here.around_but(lo, hi, &|c| presences.counts(c) && !has_it(c), &|_| false) {
            Place::Here if self.0.open_around(&lo, &hi, MIN_LEVEL) => Sure::Guess,
            Place::Here => Sure::Yes,
            Place::Coming(_) | Place::Missing(_) => Sure::NotHere,
        }
    }

    /// The guesses for which that is one ([`Sure::Guess`]): what lies in the places there that are. `None` if one of these is a guess for nothing that is here. It costs what is a
    /// guess.
    pub fn guesses_around(&self, centre: Pos, radius: f32) -> Option<BTreeSet<ObjectId>> {
        let r = f64::from(radius);
        let to = |r: f64| centre.checked_add(Offset([r; 3])).unwrap_or(centre);
        let mut cells = self.0.open_cells_around(&to(-r), &to(r), MIN_LEVEL);
        let (all, mut out) = (cells.clone(), BTreeSet::new());
        let open = self.0.open();
        // Also one that has gone on since, or went: it may be there all the same.
        for (x, been) in open.been.iter().filter(|(x, _)| open.things.contains_key(x)) {
            for c in been.cells.iter().filter(|c| all.contains(c)) {
                cells.remove(c);
                out.insert(*x);
            }
        }
        cells.is_empty().then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::here::{CellState, Here, Known};
    use crate::{BlobStore, GENESIS};
    use pe_core::coords::CellKey;
    use pe_core::{Frame, MemberKey};
    use pe_sim::Transform;

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn at(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 5.0, 5.0])).expect("near")
    }

    /// Four answers stay apart: here, there is none, a guess, and not here. Red with "not here" taken for "there is none".
    #[test]
    fn not_here_is_never_none() {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        for n in [1, 2, 3] {
            w.create(oid(n), None, MemberKey([1; 32]), GENESIS).expect("made");
            w.store.insert(oid(n), Transform::at(at(5.0 * n as f64))).expect("placed");
        }
        assert!(StagePart::of(&w).is_none(), "all of it is here");
        let mut here = Here::only_from(-4);
        let known = Known { state: CellState::Whole { since: Frame(0) }, within: true };
        here.set(CellKey { level: -5, c: [0, 0, 0] }, known);
        w.set_here(here.clone());
        w.mark_open([oid(2)], Frame(0));
        let p = StagePart::of(&w).expect("a part");
        let sure = |id: u128, exists| p.thing(oid(id), exists);
        assert_eq!([sure(1, true), sure(2, true), sure(9, false)], [Sure::Yes, Sure::Guess, Sure::NotHere]);
        // One that a script made or removed in this very stage.
        assert_eq!((sure(9, true), sure(1, false), p.thing(ObjectId::NONE, false)), (Sure::Yes, Sure::Yes, Sure::Yes));
        // Its cell reaches from 0 to 32 m, and what lies beyond may reach in from an eighth of a cell further.
        assert_eq!(p.around(at(16.0), 1.0), Sure::Guess, "an open thing is in that cell");
        assert_eq!(p.around(at(16.0), 30.0), Sure::NotHere);
        w.guesses_of(&World::new(1, BlobStore::default()));
        let p = StagePart::of(&w).expect("a part");
        for (x, r, sure) in [(16.0, 0.5, Sure::Yes), (31.9, 1.0, Sure::NotHere), (900.0, 1.0, Sure::NotHere)] {
            assert_eq!(p.around(at(x), r), sure, "{r} m around {x}");
        }
    }

    /// On a machine that has the whole domain a search lacks nothing in a cell that the map doesn't name, and does in one that is on its way. Red with every gap in the
    /// map a missing place: whatever a script did there stayed a guess, since no place was named that could end it (@pushout-eng).
    #[test]
    fn a_gap_in_the_map_of_somebody_who_has_everything_lacks_nothing() {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        let mut here = Here::only_from(-4);
        w.set_here(here.clone());
        let around = |w: &World| StagePart::of(w).expect("a part").around(at(16.0), 1.0);
        assert_eq!(around(&w), Sure::NotHere);
        w.hold_all(Frame(0));
        assert_eq!(around(&w), Sure::Yes);
        here.set(CellKey { level: -5, c: [0, 0, 0] }, Known { state: CellState::Coming, within: true });
        w.set_here(here);
        assert_eq!(around(&w), Sure::NotHere);
    }

    /// (@engine-architect) A player on new ground has the large places and what is in their ring, and no smaller ones farther off: nobody asks for those. A search
    /// that comes there lacks nothing, as long as they are in nobody's ring. Red with every level asked for: whatever a script counted there stayed a guess.
    #[test]
    fn a_search_lacks_nothing_small_that_is_in_nobodys_ring() {
        use pe_seams::presence::{Centres, ORDINARY, Reach, SMALL};
        const ME: MemberKey = MemberKey([1; 32]);
        const OTHER: MemberKey = MemberKey([2; 32]);
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        [ME, OTHER].into_iter().for_each(|m| w.set_member(m, crate::perm::EDIT));
        w.present.at.set_reach(Reach::Cells(1), [], Frame(0));
        let stands = |x: f64| Centres::of(at(x), SMALL - 1).expect("a place");
        w.present_input(Frame(0), ME, stands(2.0), true).expect("they come");
        let mut here = Here::only_from(ORDINARY + 1);
        let known = Known { state: CellState::Started { since: Frame(0) }, within: false };
        for level in SMALL..=ORDINARY {
            let n = 1i128 << (ORDINARY - level);
            let row = |x| (-1..n).flat_map(move |y| (-1..n).map(move |z| CellKey { level, c: [x, y, z] }));
            (-1..=n).flat_map(row).for_each(|c| here.set(c, known));
        }
        w.set_here(here);
        let around = |w: &World, x| StagePart::of(w).expect("a part").around(at(x), 1.0);
        assert_eq!(around(&w, 2.0), Sure::NotHere, "in their ring it is lacking");
        assert_eq!(around(&w, 28.0), Sure::Yes);
        assert_eq!(around(&w, 60.0), Sure::NotHere, "a large place is lacking wherever it is");
        // Somebody else stands there, who takes part in as small things.
        w.present_input(Frame(0), OTHER, stands(28.0), true).expect("they come");
        assert_eq!(around(&w, 28.0), Sure::NotHere);
    }
}
