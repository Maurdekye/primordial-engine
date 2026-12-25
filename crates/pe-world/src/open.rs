//! What of a part of a world is a guess (world-model.md 3.5a): the things that met something that isn't here, and the
//! cells they lie in or have been in since. None of it is signed, given to anybody or settled.
//!
//! **It is marked where it begins:** an entry without a verdict here opens what it may have changed
//! ([`World::may_change`]), a step what reached into a place that is missing, a script what it would have written. Whoever
//! steps the world passes it on to whatever the open things touched, since physics alone knows that.
//!
//! **A mark never ends by itself.** The missing part comes, the world goes back to a state from before the mark, and is
//! stepped again with it; a state has its marks as it has its map. Leaving a cell doesn't clear it: without the guess the
//! thing might still be there.
//!
//! It is no state of the world: two machines have different marks and the same rows. But it goes along with a state that is
//! frozen, saved or given on, or a guess would become the truth.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use pe_core::coords::{CellKey, Pos};
use pe_core::{Hash, ObjectId};
use pe_seams::Frame;
use pe_sim::Component;

use crate::components::{BlobRef, Name};
use crate::edit::{Op, Row, Target};
use crate::here::Found;
use crate::places::Places;
use crate::world::World;

/// The marks of one state, each with the frame it began at: the state at the start of that frame is right, what came of it
/// may not be.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Open {
    pub things: BTreeMap<ObjectId, Frame>,
    pub cells: BTreeMap<CellKey, Frame>,
    /// Something that isn't here may have become the place where members arrive, or have been it ([`World::arrival_spot`]).
    pub arrivals: Option<Frame>,
    /// Things that are here [`World::alone`] and may be smaller than the level there says, since others of their parts changed that aren't
    /// here. That is no guess in the things' own rows, only in the cells they may lie in.
    pub sizes: BTreeMap<ObjectId, Size>,
}

impl Open {
    pub fn is_empty(&self) -> bool {
        self.things.is_empty() && self.cells.is_empty() && self.arrivals.is_none() && self.sizes.is_empty()
    }
}

/// How large a thing is is a guess ([`Open::sizes`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub since: Frame,
    /// Where it was when the cells it may lie in were opened last: the smallest of them. Those on this one and around it aren't
    /// opened again, or a cell that came in since, and hasn't got it, would never be sure.
    pub at: CellKey,
}

/// Whether `outer` is `cell`, or has all of it in it.
fn is_around(outer: &CellKey, cell: &CellKey) -> bool {
    let up = outer.level.checked_sub(cell.level).and_then(|up| u32::try_from(up).ok());
    up.is_some_and(|up| (0..3).all(|a| cell.c[a] >> up.min(127) == outer.c[a]))
}

/// The hash of a cell, or why this machine has none to give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellHash {
    /// It is here, and this is what it holds.
    Is(Hash),
    /// It is here, and there is nothing in it.
    Empty,
    /// It is here, but part of it is a guess since this frame.
    Open(Frame),
    /// It isn't here: never the same as empty.
    NotHere,
}

/// The places of whichever copy of a world asked last, shared by all of them: following costs what differs.
#[derive(Clone, Debug, Default)]
pub(crate) struct Followed(Arc<Mutex<(Option<Frame>, Places)>>);

pub(crate) fn earlier<K: Ord>(marks: &mut BTreeMap<K, Frame>, key: K, since: Frame) {
    marks.entry(key).and_modify(|f| *f = since.min(*f)).or_insert(since);
}

impl World {
    /// Where every object of this state belongs.
    pub fn places(&self) -> Places {
        let mut kept = self.followed.0.lock().unwrap_or_else(|e| e.into_inner());
        // The tree has places too, mostly of a frame ago: whichever is nearer leaves less to follow.
        let far = |f: Frame| f.0.abs_diff(self.store.frame().0);
        if let Some((frame, places)) = self.places_of_tree()
            && kept.0.is_none_or(|had| far(frame) < far(had))
        {
            kept.1 = places;
        }
        self.store.unrecorded(|| kept.1.follow(self));
        kept.0 = Some(self.store.frame());
        kept.1.clone()
    }

    /// [`Self::places`] for whoever reads a state on another thread than the one that steps. What all copies share is locked
    /// only to copy it (a few references) and stays where it is: following it back to an older state would hold up the step,
    /// and make it follow all the way forward again. So while there is no copy yet, each call goes over all objects: until
    /// [`Self::places`] or the first root of a world by cell.
    pub fn places_aside(&self) -> Places {
        let (at, mut places) = {
            let kept = self.followed.0.lock().unwrap_or_else(|e| e.into_inner());
            (kept.0, kept.1.clone())
        };
        let far = |f: Frame| f.0.abs_diff(self.store.frame().0);
        if let Some((frame, of_tree)) = self.places_of_tree()
            && at.is_none_or(|had| far(frame) < far(had))
        {
            places = of_tree;
        }
        self.store.unrecorded(|| places.follow(self));
        places
    }

    /// What of this state is a guess.
    pub fn open(&self) -> &Open {
        &self.open
    }

    /// Marks `ids` open since `since`, or since earlier if they were, with the cells they lie in. To be called while they are
    /// where they were when it began: before they are moved or removed.
    pub fn mark_open(&mut self, ids: impl IntoIterator<Item = ObjectId>, since: Frame) {
        let ids = self.not_yet_open(ids, since);
        if !ids.is_empty() {
            self.mark_open_in(ids, since, &self.places());
        }
    }

    fn not_yet_open(&self, ids: impl IntoIterator<Item = ObjectId>, since: Frame) -> BTreeSet<ObjectId> {
        ids.into_iter().filter(|x| self.open.things.get(x).is_none_or(|f| *f > since)).collect()
    }

    /// [`Self::mark_open`], with the cells they lay in by `places`, an earlier state's.
    pub(crate) fn mark_open_in(&mut self, ids: BTreeSet<ObjectId>, since: Frame, places: &Places) {
        let ids = self.not_yet_open(ids, since);
        if ids.is_empty() {
            return;
        }
        let open = Arc::make_mut(&mut self.open);
        for x in ids {
            if let Some(cell) = places.cell(x) {
                earlier(&mut open.cells, cell, since);
            }
            earlier(&mut open.things, x, since);
        }
    }

    /// The cells of the marks of those of `ids` that are gone, and of all that went with them: an entry about them may have brought
    /// them back. To be asked of the state before it, which has the marks still.
    pub(crate) fn mark_cells_of<'a>(&self, ids: impl IntoIterator<Item = &'a ObjectId>) -> BTreeSet<CellKey> {
        let by: BTreeSet<_> = ids.into_iter().filter_map(|x| self.tombstones.get(x)).map(|t| t.by).collect();
        by.iter().flat_map(|by| self.tombstones.of_delete(by)).filter_map(|(_, t)| t.cell).collect()
    }

    /// `cells` are partly a guess since `since`. Where the things in them are then is for others to tell.
    pub(crate) fn open_cells(&mut self, cells: BTreeSet<CellKey>, since: Frame) {
        if !cells.is_empty() {
            let open = Arc::make_mut(&mut self.open);
            cells.into_iter().for_each(|c| earlier(&mut open.cells, c, since));
        }
    }

    /// Somebody undeleted a thing of which nothing is here. Whatever went with it may be back, and all that says so here is a mark
    /// that hangs below something that isn't here: the cells of those are a guess. It costs the marks here.
    pub(crate) fn open_loose_marks(&mut self, since: Frame) {
        let loose = |t: &crate::world::Tombstone| {
            let mut up = t.parent;
            while let Some(p) = up {
                match self.tombstones.get(&p) {
                    _ if self.store.exists(p) => return false,
                    Some(above) if above.by == t.by => up = above.parent,
                    Some(_) => return false,
                    None => return true,
                }
            }
            false
        };
        // In a part: the marks here are what this is about.
        let all = self.tombstones.values().filter(|t| loose(t));
        let cells: BTreeSet<CellKey> = all.filter_map(|t| t.cell).collect();
        if !cells.is_empty() {
            let open = Arc::make_mut(&mut self.open);
            cells.into_iter().for_each(|c| earlier(&mut open.cells, c, since));
        }
    }

    /// Those of `ids` that are here, with everything below them that is: what moves when they do.
    pub fn with_all_below(&self, ids: impl IntoIterator<Item = ObjectId>) -> BTreeSet<ObjectId> {
        self.with_below(ids.into_iter().collect())
    }

    /// The cells `t` may lie in if it is as large as what is known of it ([`Self::alone`]), or smaller, from the smallest on.
    fn may_lie_in(&self, places: &Places, t: ObjectId) -> Vec<CellKey> {
        let of = |t| Some((places.thing(t)?.at?.pos, places.level_here(t)?, self.alone.get(&t).copied()?));
        let Some((at, low, high)) = of(t) else { return Vec::new() };
        (low..=high.max(low)).filter_map(|level| at.cell(level)).collect()
    }

    /// How large each of `things` is, which are here [`Self::alone`], is a guess since `since`: it may be smaller than the level known of it.
    /// Every cell it may lie in is open.
    pub(crate) fn guess_sizes(&mut self, things: BTreeSet<ObjectId>, since: Frame) {
        let places = self.places();
        for t in things {
            let cells = self.may_lie_in(&places, t);
            let Some(&at) = cells.first() else { continue };
            let sizes = &mut Arc::make_mut(&mut self.open).sizes;
            let since = sizes.get(&t).map_or(since, |s| since.min(s.since));
            sizes.insert(t, Size { since, at });
            self.open_cells(cells.into_iter().collect(), since);
        }
    }

    /// Marks the cells that things whose size is a guess have come to since. It costs those things.
    fn follow_sizes(&mut self) {
        if self.open.sizes.is_empty() {
            return;
        }
        let places = self.places();
        // One that is gone may still be brought back, and lacks parts then as before.
        let gone: Vec<ObjectId> = self
            .open
            .sizes
            .keys()
            .copied()
            .filter(|&t| matches!(self.find(t), Found::Never | Found::NotHere))
            .collect();
        for t in gone {
            Arc::make_mut(&mut self.open).sizes.remove(&t);
            Arc::make_mut(&mut self.alone).remove(&t);
        }
        let mut came: Vec<(ObjectId, Size, BTreeSet<CellKey>)> = Vec::new();
        for (&t, size) in &self.open.sizes {
            let cells = self.may_lie_in(&places, t);
            let new: BTreeSet<CellKey> = cells.iter().copied().filter(|c| !is_around(c, &size.at)).collect();
            if let Some(&at) = cells.first().filter(|_| !new.is_empty()) {
                came.push((t, Size { at, ..*size }, new));
            }
        }
        for (t, size, new) in came {
            Arc::make_mut(&mut self.open).sizes.insert(t, size);
            self.open_cells(new, size.since);
        }
    }

    /// Marks the cells that open things have come to since. A cell that isn't here has a mark only as long as something open lies in it or may, or
    /// something that is here went from there, which may be a guess ([`Self::rests_on_guess`]). There is nothing else of it here. Once
    /// a frame, at its end; it costs what is open.
    pub fn follow_open(&mut self) {
        self.follow_sizes();
        if self.open.is_empty() {
            return;
        }
        let (mut came, mut lies) = (Vec::<(CellKey, Frame)>::new(), BTreeSet::new());
        if !(self.open.things.is_empty() && self.open.sizes.is_empty()) {
            let places = self.places();
            came.extend(self.open.things.iter().filter_map(|(&x, &since)| Some((places.cell(x)?, since))));
            lies.extend(self.open.sizes.keys().flat_map(|&t| self.may_lie_in(&places, t)));
        }
        lies.extend(came.iter().map(|(cell, _)| *cell));
        let nothing = |c: &CellKey| !lies.contains(c) && self.gone_in(&[(*c, false)]).is_empty();
        let left: Vec<CellKey> = self.open.cells.keys().filter(|c| !self.here.has(c) && nothing(c)).copied().collect();
        if !left.is_empty() {
            let open = Arc::make_mut(&mut self.open);
            left.iter().for_each(|c| _ = open.cells.remove(c));
        }
        if came.iter().any(|(cell, since)| self.open.cells.get(cell).is_none_or(|f| f > since)) {
            let open = Arc::make_mut(&mut self.open);
            for (cell, since) in came {
                earlier(&mut open.cells, cell, since);
            }
        }
    }

    /// Takes the marks of `ids` away: they are about to be replaced, or to go. The cells they were in stay open.
    pub(crate) fn forget_open(&mut self, ids: &[ObjectId]) {
        if ids.iter().any(|x| self.open.things.contains_key(x)) {
            let open = Arc::make_mut(&mut self.open);
            for x in ids {
                open.things.remove(x);
            }
        }
    }

    /// `cells` are here as they really are, or here no more, each marked `true` with every smaller one in it: nothing of them is a
    /// guess, but for the open things in them ([`Self::follow_open`]). To be called once they are in, or out, and the map says so.
    pub fn close_cells(&mut self, cells: &BTreeMap<CellKey, bool>) {
        let of: Vec<CellKey> = self.open.cells.keys().copied().filter(|c| crate::here::covers(cells, c)).collect();
        if !of.is_empty() {
            let open = Arc::make_mut(&mut self.open);
            of.iter().for_each(|c| _ = open.cells.remove(c));
        }
        self.sizes_were_wrong(cells);
    }

    /// Its marks are `other`'s, a state of the same things, and so is what it has [`Self::alone`].
    pub fn guesses_of(&mut self, other: &World) {
        self.open = Arc::clone(&other.open);
        self.alone = Arc::clone(&other.alone);
    }

    /// Takes over the marks of a part that was put in: what was a guess where it came from is one here.
    pub fn open_too(&mut self, other: &Open) {
        if other.is_empty() {
            return;
        }
        let open = Arc::make_mut(&mut self.open);
        other.things.iter().for_each(|(&x, &since)| earlier(&mut open.things, x, since));
        other.cells.iter().for_each(|(&c, &since)| earlier(&mut open.cells, c, since));
        open.arrivals = open.arrivals.into_iter().chain(other.arrivals).min();
        for (&t, size) in &other.sizes {
            open.sizes.entry(t).and_modify(|s| s.since = s.since.min(size.since)).or_insert(*size);
        }
    }

    /// Whether some cell with a point of the box from `lo` to `hi` is partly a guess. It costs the open cells.
    pub(crate) fn open_around(&self, lo: &Pos, hi: &Pos) -> bool {
        self.open.cells.keys().any(|c| {
            let at = |p: &Pos| p.cell(c.level).map(|p| p.c);
            match (at(lo), at(hi)) {
                (Some(lo), Some(hi)) => (0..3).all(|a| (lo[a]..=hi[a]).contains(&c.c[a])),
                _ => true,
            }
        })
    }

    /// Whether `tx`, which has no verdict here, may have changed which object marks where members arrive
    /// ([`crate::preset::ARRIVAL`]) by something that isn't here: naming it so, or moving it to the top.
    pub(crate) fn may_move_arrivals(&self, tx: &crate::edit::Transaction) -> bool {
        let name = Name { text: BlobRef::of(crate::preset::ARRIVAL.as_bytes()) };
        let so = |r: &Row| r.component == Name::ID && r.bytes == bytemuck::bytes_of(&name);
        let missing = |id: &ObjectId| !self.store.unrecorded(|| self.store.exists(*id));
        tx.ops.iter().any(|op| match op {
            Op::Create { rows, .. } | Op::Bring { rows, .. } => rows.iter().any(so),
            Op::SetRow { row, .. } => so(row),
            Op::SetField { component, value, .. } | Op::SetFieldIn { component, value, .. } => {
                *component == Name::ID && value == bytemuck::bytes_of(&name)
            }
            Op::Reparent { id: Target::Existing(id), parent: Target::Root, .. } | Op::Undelete { id } => missing(id),
            _ => false,
        })
    }

    pub(crate) fn mark_arrivals(&mut self, since: Frame) {
        if self.open.arrivals.is_none_or(|f| f > since) {
            Arc::make_mut(&mut self.open).arrivals = Some(since);
        }
    }

    /// If it isn't sure here where members arrive and `from` knows: the objects to take from it for that, and it is sure from
    /// here on.
    pub fn arrivals_from(&mut self, from: &World) -> BTreeSet<ObjectId> {
        if self.open.arrivals.is_none() || from.open.arrivals.is_some() {
            return BTreeSet::new();
        }
        Arc::make_mut(&mut self.open).arrivals = None;
        let open = |x: &ObjectId| self.open.things.contains_key(x);
        let mut take: BTreeSet<ObjectId> = from.arrival_objects();
        take.retain(|x| open(x) || !self.store.exists(*x));
        take.extend(self.arrival_objects().into_iter().filter(open));
        take
    }

    /// The hash of `cell` in this state (6.2a), if it is here and nothing of it is a guess: what may be signed.
    pub fn cell_hash(&self, cell: &CellKey) -> CellHash {
        if !self.here.has(cell) {
            return CellHash::NotHere;
        }
        if let Some(&since) = self.open.cells.get(cell) {
            return CellHash::Open(since);
        }
        match self.hash_of_cell(cell) {
            Some(hash) => CellHash::Is(hash),
            None => CellHash::Empty,
        }
    }
}
