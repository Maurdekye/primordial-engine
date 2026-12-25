//! What a logic stage may take for the truth in a part of a world (world-model.md 3.5a, logic.md 3.6a): of anything a script
//! asks for, whether it is here, a guess, or missing. "Not here" is never told a script as "there is none".

use std::sync::Arc;

use pe_core::ObjectId;
use pe_core::coords::{MIN_LEVEL, Offset, Pos};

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
    /// The same as [`Self::thing`] for some place within `radius` metres of `centre`.
    fn around(&self, centre: Pos, radius: f32) -> bool;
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
            sure => sure,
        }
    }

    /// The same for all that lies within `radius` metres of `centre`, whatever its size.
    pub fn around(&self, centre: Pos, radius: f32) -> Sure {
        let r = f64::from(radius);
        // Past the end of the space there is nothing to miss.
        let to = |r: f64| centre.checked_add(Offset([r; 3])).unwrap_or(centre);
        let (lo, hi) = (to(-r), to(r));
        match self.0.here().around(lo, hi) {
            Place::Here if self.0.open_around(&lo, &hi, MIN_LEVEL) => Sure::Guess,
            Place::Here => Sure::Yes,
            Place::Coming(_) | Place::Missing(_) => Sure::NotHere,
        }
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
}
