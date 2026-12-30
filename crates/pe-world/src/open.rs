//! What of a part of a world is a guess (world-model.md 3.5a): the things that met something that isn't here, and the
//! cells they lie in or have been in since. None of it is signed, given to anybody or settled.
//!
//! **It is marked where it begins:** an entry without a verdict here opens what it may have changed
//! ([`World::may_change`]), a step what reached into a place that is missing, a script what it would have written. Whoever
//! steps the world passes it on to whatever the open things touched, since physics alone knows that.
//!
//! **A mark never ends by itself.** The missing part comes, the world goes back to a state from before the mark, and is
//! stepped again with it; a state has its marks as it has its map. Leaving a cell doesn't clear it: without the guess the
//! thing might still be there. The one exception: what is a guess only for a place that wasn't here ([`Open::away`]) is none any more once
//! that place begins on this machine, since nobody knows better then ([`World::away_is_sure`]).
//!
//! It is no state of the world: two machines have different marks and the same rows. But it goes along with a state that is
//! frozen, saved or given on, or a guess would become the truth.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};

use pe_core::coords::{CellKey, Offset, Pos};
use pe_core::{Hash, MemberKey, ObjectId};
use pe_seams::Frame;
use pe_sim::Component;

use crate::components::{BlobRef, Name};
use crate::edit::{Op, Row, Target};
use crate::here::Found;
use crate::places::Places;
use crate::world::World;

/// The marks of one state, each with the frame it began at: the state at the start of that frame is right, what came of it
/// may not be.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Open {
    pub things: BTreeMap<ObjectId, Frame>,
    /// Those of them that are a guess only because they looked into a place that isn't here, or touched something that did. Once that place is
    /// here from where it began, nobody knows better about them.
    pub away: BTreeSet<ObjectId>,
    pub cells: BTreeMap<CellKey, Frame>,
    /// Those of `cells` that are a guess only for the open things that lay in them. Once each of these is known as it really is, none is missing
    /// there, and the cell is right ([`World::follow_open`]), whatever is a guess elsewhere. Nobody else could say so of a place that only this
    /// machine's player is in.
    pub visited: BTreeSet<CellKey>,
    /// Where each open thing has been since it became one. It stays when the thing is let go of or goes with its place: without the guess it
    /// might still be in one of those cells. It ends once it is known how the thing really is.
    pub been: BTreeMap<ObjectId, Been>,
    /// Something that isn't here may have become the place where members arrive, or have been it ([`World::arrival_spot`]).
    pub arrivals: Option<Frame>,
    /// Things that are here [`World::alone`] and may be smaller than the level there says, since others of their parts changed that aren't
    /// here. That is no guess in the things' own rows, only in the cells they may lie in.
    pub sizes: BTreeMap<ObjectId, Size>,
    /// Those of `things` that this machine's player doesn't need where they are and only still keeps: nobody is asked about them, no
    /// statement names them and nothing waits for them, until they are needed again ([`World::keep_silent`]).
    pub silent: BTreeSet<ObjectId>,
    /// Those that came back so to where they are needed, with the first frame at which they did: once somebody says how one really is, it is
    /// known what it was from there on. Also while it is silent again.
    pub back: BTreeMap<ObjectId, Frame>,
    /// What scripts asked for and isn't here, by the open thing that asked: the first step in which it did, and the cell it lay
    /// in as that step's scripts began. It is looked for as long as this stands ([`crate::sought`]): also when the thing went on to
    /// where it isn't here any more, or was deleted, since that cell stays a guess until somebody has answered.
    pub wants: BTreeMap<(ObjectId, ObjectId), (Frame, CellKey)>,
}

/// Where something has been as a guess ([`Open::been`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Been {
    pub cells: BTreeSet<CellKey>,
    /// The box around all that it reached for while something of that wasn't here.
    pub reached: Option<(Pos, Pos)>,
}

impl Been {
    fn reach(&mut self, (lo, hi): (Pos, Pos)) {
        let Some((a, b)) = self.reached else {
            self.reached = Some((lo, hi));
            return;
        };
        // How far the new corners lie outside the old ones.
        let by = |from: Pos, to: Pos, pick: fn(f64, f64) -> f64| Offset((to - from).0.map(|d| pick(d, 0.0)));
        let grown = a.checked_add(by(a, lo, f64::min)).ok().zip(b.checked_add(by(b, hi, f64::max)).ok());
        self.reached = grown.or(self.reached);
    }
}

impl Open {
    /// Nobody waits any more for what was asked where nothing is open.
    fn drop_wants(&mut self) {
        let (things, cells) = (&self.things, &self.cells);
        let open = |(first, cell): &(Frame, CellKey)| cells.get(cell).is_some_and(|since| since <= first);
        self.wants.retain(|(reader, _), want| things.contains_key(reader) || open(want));
    }

    pub fn is_empty(&self) -> bool {
        self.things.is_empty() && self.cells.is_empty() && self.arrivals.is_none() && self.sizes.is_empty()
    }

    /// The open thing `x` is in `cell`, which is a guess for it since `since`.
    fn visit(&mut self, x: ObjectId, cell: CellKey, since: Frame) {
        self.been.entry(x).or_default().cells.insert(cell);
        if !self.cells.contains_key(&cell) {
            self.visited.insert(cell);
        }
        earlier(&mut self.cells, cell, since);
    }

    /// Whether it has to be known how `x` really is, wherever it is by now: it was in a cell that is still a guess for it, and that `is` so.
    pub fn left(&self, x: &ObjectId, is: impl Fn(&CellKey) -> bool) -> bool {
        self.been.get(x).is_some_and(|b| b.cells.iter().any(|c| self.visited.contains(c) && is(c)))
    }

    /// Those of `ids` that can't have met one of `others`, nor something that has met one, and so on: as guesses the two were never in cells that
    /// touch, each with as much around it as a thing may reach out of it. A script could have to do with both from far away: what it does is
    /// never in [`Self::away`], and whoever changes that has to follow it here, too. It costs the cells in which open things have been.
    pub fn never_near(&self, ids: Vec<ObjectId>, others: &[ObjectId]) -> Vec<ObjectId> {
        let cells: BTreeSet<CellKey> = self.been.values().flat_map(|b| &b.cells).copied().collect();
        let mut levels: Vec<i32> = cells.iter().map(|c| c.level).collect();
        levels.dedup();
        let mut beside: BTreeMap<CellKey, Vec<CellKey>> = BTreeMap::new();
        for c in &cells {
            for level in levels.iter().copied().filter(|l| *l >= c.level) {
                // In eighths of `c`'s width: it, and what reaches out of it and into it.
                let up = level - c.level;
                let out = 1 + (1i128 << up);
                let of = |a: usize| (8 * c.c[a] - out) >> (up + 3)..=(8 * c.c[a] + 8 + out) >> (up + 3);
                for (x, y, z) in of(0).flat_map(|x| of(1).flat_map(move |y| of(2).map(move |z| (x, y, z)))) {
                    let by = CellKey { level, c: [x, y, z] };
                    if by != *c && cells.contains(&by) {
                        beside.entry(*c).or_default().push(by);
                        beside.entry(by).or_default().push(*c);
                    }
                }
            }
        }
        let mut lay: BTreeMap<CellKey, Vec<ObjectId>> = BTreeMap::new();
        self.been.iter().for_each(|(x, b)| b.cells.iter().for_each(|c| lay.entry(*c).or_default().push(*x)));
        let mut met: BTreeSet<ObjectId> = others.iter().copied().collect();
        let mut next: Vec<ObjectId> = others.to_vec();
        let mut seen: BTreeSet<CellKey> = BTreeSet::new();
        while let Some(x) = next.pop() {
            for c in self.been.get(&x).into_iter().flat_map(|b| &b.cells) {
                for by in beside.get(c).into_iter().flatten().chain([c]) {
                    if seen.insert(*by) {
                        next.extend(lay[by].iter().filter(|x| met.insert(**x)));
                    }
                }
            }
        }
        ids.into_iter().filter(|x| !met.contains(x)).collect()
    }

    /// After some of `cells` went.
    fn forget_visits(&mut self) {
        self.visited.retain(|c| self.cells.contains_key(c));
        self.drop_wants();
    }

    /// The things that are a guess and that this machine's player needs: those that others are asked about.
    pub fn asked(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.things.keys().copied().filter(|x| !self.silent.contains(x))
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

/// The places that the copies of a world were followed to last, shared by all of them: following costs what differs. **Each thread has its own**, brought along by nobody else. With
/// one for all, the game and a job that stepped the same minutes again beside it brought it back and forth between two states that lay hundreds of frames apart, several times in
/// each step, and waited for each other meanwhile: in the rounds after a cut that was two thirds of the time of a player's simulation (2026-12-30).
#[derive(Clone, Debug, Default)]
pub(crate) struct Followed(Arc<Mutex<Vec<Arc<Of>>>>);

/// The places of a state that a thread asked for last.
#[derive(Debug)]
struct Of {
    /// Gone once the thread has ended.
    thread: Weak<()>,
    /// Its frame, and how often any thread has asked by then.
    at: AtomicU64,
    asked: AtomicU64,
    places: Mutex<Places>,
}

thread_local! {
    /// As long as this thread runs.
    static RUNS: Arc<()> = Arc::default();
}

/// A thread that hasn't asked for so long, by what all others asked, has none any more either: it keeps the rows of its state from going.
const UNASKED: u64 = 10_000;

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Followed {
    /// This thread's. A new one begins with the one nearest to `frame`. Those of threads that have ended go.
    fn mine(&self, frame: Frame) -> Arc<Of> {
        let me = RUNS.try_with(Arc::downgrade).unwrap_or_default();
        let mut all = locked(&self.0);
        let now = all.iter().map(|o| o.asked.load(Ordering::Relaxed)).max().unwrap_or(0) + 1;
        let is_mine = |o: &Arc<Of>| o.thread.ptr_eq(&me) && me.strong_count() > 0;
        let had = all.iter().find(|o| is_mine(o)).cloned();
        let mine = had.unwrap_or_else(|| {
            let (at, places) = nearest(&all, frame).unwrap_or_default();
            let new = Of { thread: me.clone(), at: at.0.into(), asked: now.into(), places: Mutex::new(places) };
            all.push(Arc::new(new));
            Arc::clone(all.last().expect("pushed"))
        });
        mine.asked.store(now, Ordering::Relaxed);
        all.retain(|o| o.thread.strong_count() > 0 && now - o.asked.load(Ordering::Relaxed) < UNASKED);
        mine
    }

    /// A table for worlds that are to be asked in turn with those that have this one, and must not bring it along. It begins with the one nearest to `frame`.
    pub(crate) fn apart(&self, frame: Frame) -> Followed {
        let Some((at, places)) = self.near(frame) else { return Followed::default() };
        let me = RUNS.try_with(Arc::downgrade).unwrap_or_default();
        let of = Of { thread: me, at: at.0.into(), asked: 0.into(), places: Mutex::new(places) };
        Followed(Arc::new(Mutex::new(vec![Arc::new(of)])))
    }

    /// A copy of the one nearest to `frame`, with its own frame.
    fn near(&self, frame: Frame) -> Option<(Frame, Places)> {
        nearest(&locked(&self.0), frame)
    }
}

/// Of those whose thread isn't bringing them along just now: nobody is waited for. `None`: whoever asks works it out anew.
fn nearest(all: &[Arc<Of>], frame: Frame) -> Option<(Frame, Places)> {
    let mut by: Vec<(u64, &Arc<Of>)> =
        all.iter().map(|o| (o.at.load(Ordering::Relaxed).abs_diff(frame.0), o)).collect();
    by.sort_by_key(|(far, _)| *far);
    by.iter().find_map(|(_, o)| {
        let places = match o.places.try_lock() {
            Ok(p) => p.clone(),
            Err(TryLockError::Poisoned(p)) => p.into_inner().clone(),
            Err(TryLockError::WouldBlock) => return None,
        };
        // One that has only just been made stands for nothing yet.
        places.is_followed().then(|| (Frame(o.at.load(Ordering::Relaxed)), places))
    })
}

pub(crate) fn earlier<K: Ord>(marks: &mut BTreeMap<K, Frame>, key: K, since: Frame) {
    marks.entry(key).and_modify(|f| *f = since.min(*f)).or_insert(since);
}

/// Whether some of `c` is between `lo` and `hi`.
fn is_in(c: &CellKey, lo: &Pos, hi: &Pos) -> bool {
    let at = |p: &Pos| p.cell(c.level).map(|p| p.c);
    match (at(lo), at(hi)) {
        (Some(lo), Some(hi)) => (0..3).all(|a| (lo[a]..=hi[a]).contains(&c.c[a])),
        _ => true,
    }
}

impl World {
    /// Where every object of this state belongs.
    pub fn places(&self) -> Places {
        let now = self.store.frame();
        let mine = self.followed.mine(now);
        let mut places = locked(&mine.places);
        // The tree has places too, mostly of a frame ago: whichever is nearer leaves less to follow.
        let had = places.is_followed().then(|| mine.at.load(Ordering::Relaxed).abs_diff(now.0));
        if let Some((frame, of_tree)) = self.places_of_tree()
            && had.is_none_or(|had| frame.0.abs_diff(now.0) < had)
        {
            *places = of_tree;
        }
        self.store.unrecorded(|| places.follow(self));
        mine.at.store(now.0, Ordering::Relaxed);
        places.clone()
    }

    /// How many threads have a table of places of their own.
    #[cfg(test)]
    pub(crate) fn tables(&self) -> usize {
        locked(&self.followed.0).len()
    }

    /// [`Self::places`] for whoever only reads a state now and then on a thread of its own: it keeps nothing for the next time. While there is nothing to begin with, each call goes over all objects.
    pub fn places_aside(&self) -> Places {
        let now = self.store.frame();
        let (had, mut places) = self.followed.near(now).map_or((None, Places::default()), |(f, p)| (Some(f), p));
        if let Some((frame, of_tree)) = self.places_of_tree()
            && had.is_none_or(|had| frame.0.abs_diff(now.0) < had.0.abs_diff(now.0))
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
        let ids: Vec<ObjectId> = ids.into_iter().collect();
        self.forget_away(&ids);
        let ids = self.not_yet_open(ids, since);
        if !ids.is_empty() {
            self.mark_open_in(ids, since, &self.places());
        }
    }

    /// Those of `ids` that are a guess are only still kept here ([`Open::silent`]).
    pub fn keep_silent(&mut self, ids: impl IntoIterator<Item = ObjectId>) {
        let new = |x: &ObjectId| self.open.things.contains_key(x) && !self.open.silent.contains(x);
        let ids: Vec<ObjectId> = ids.into_iter().filter(new).collect();
        if !ids.is_empty() {
            Arc::make_mut(&mut self.open).silent.extend(ids);
        }
    }

    /// `ids` are needed at the start of `at`, whatever of them was only still kept.
    pub fn needed_again(&mut self, ids: impl IntoIterator<Item = ObjectId>, at: Frame) {
        let ids: Vec<ObjectId> = ids.into_iter().filter(|x| self.open.silent.contains(x)).collect();
        if ids.is_empty() {
            return;
        }
        let open = Arc::make_mut(&mut self.open);
        for x in ids {
            open.silent.remove(&x);
            open.back.entry(x).or_insert(at);
        }
    }

    /// `ids` turned out to be as they really are.
    pub fn are_certain(&mut self, ids: impl IntoIterator<Item = ObjectId>) {
        let ids: Vec<ObjectId> = ids.into_iter().collect();
        self.forget_open(&ids);
        self.are_known(ids);
    }

    /// It is known how `ids` really are, or that they are gone: where they have been as a guess, they aren't missing.
    pub(crate) fn are_known(&mut self, ids: impl IntoIterator<Item = ObjectId>) {
        let ids: Vec<ObjectId> = ids.into_iter().filter(|x| self.open.been.contains_key(x)).collect();
        if !ids.is_empty() {
            let open = Arc::make_mut(&mut self.open);
            ids.iter().for_each(|x| _ = open.been.remove(x));
        }
    }

    /// Nobody will ever say whether `x` really left those of the places it was in as a guess that `it` holds for: it counts as if it had.
    pub fn has_left(&mut self, x: ObjectId, it: impl Fn(&CellKey) -> bool) {
        if self.open.been.get(&x).is_some_and(|b| b.cells.iter().any(&it))
            && let Some(been) = Arc::make_mut(&mut self.open).been.get_mut(&x)
        {
            been.cells.retain(|c| !it(c));
        }
    }

    /// The open thing `x` reached into this box, of which something isn't here.
    pub fn reached_out(&mut self, x: ObjectId, reach: (Pos, Pos)) {
        if self.open.things.contains_key(&x) {
            Arc::make_mut(&mut self.open).been.entry(x).or_default().reach(reach);
        }
    }

    /// Those of `ids` that are a guess only since `at`, the frame of this state, are still right in it, and so are the cells that they opened.
    /// For what is told of them.
    pub fn are_certain_yet(&mut self, ids: impl IntoIterator<Item = ObjectId>, at: Frame) {
        let ids: Vec<ObjectId> = ids.into_iter().filter(|x| self.open.things.get(x) == Some(&at)).collect();
        if ids.is_empty() {
            return;
        }
        self.are_certain(ids);
        if self.open.things.is_empty() {
            let open = Arc::make_mut(&mut self.open);
            open.cells.retain(|_, since| *since != at);
            open.forget_visits();
        }
    }

    /// [`Self::mark_open`], for things that are a guess only because of a place that isn't here ([`Open::away`]). One that is a guess for
    /// another reason stays that. Where the whole domain is here no place is missing for good, so nothing would ever end such a guess: there they lean on what
    /// may still come ([`Self::lean_on_what_comes`]).
    pub fn mark_away(&mut self, ids: impl IntoIterator<Item = ObjectId>, since: Frame) {
        if self.holds_all().is_some() {
            return self.lean_on_what_comes(ids.into_iter().collect(), since);
        }
        let ids: Vec<ObjectId> = ids.into_iter().filter(|x| !self.open.things.contains_key(x)).collect();
        if !ids.is_empty() {
            self.mark_open(ids.iter().copied(), since);
            Arc::make_mut(&mut self.open).away.extend(ids);
        }
    }

    /// These are a guess for another reason too.
    fn forget_away(&mut self, ids: &[ObjectId]) {
        self.forget_leans(ids);
        if ids.iter().any(|x| self.open.away.contains(x)) {
            let open = Arc::make_mut(&mut self.open);
            ids.iter().for_each(|x| _ = open.away.remove(x));
        }
    }

    fn not_yet_open(&self, ids: impl IntoIterator<Item = ObjectId>, since: Frame) -> BTreeSet<ObjectId> {
        ids.into_iter().filter(|x| self.open.things.get(x).is_none_or(|f| *f > since)).collect()
    }

    /// [`Self::mark_open`], with the cells they lay in by `places`, an earlier state's.
    pub(crate) fn mark_open_in(&mut self, ids: BTreeSet<ObjectId>, since: Frame, places: &Places) {
        self.forget_away(&ids.iter().copied().collect::<Vec<_>>());
        let ids = self.not_yet_open(ids, since);
        if ids.is_empty() {
            return;
        }
        let open = Arc::make_mut(&mut self.open);
        for x in ids {
            if let Some(cell) = places.cell(x) {
                open.visit(x, cell, since);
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
    pub fn open_cells(&mut self, cells: BTreeSet<CellKey>, since: Frame) {
        if !cells.is_empty() {
            let open = Arc::make_mut(&mut self.open);
            for c in cells {
                earlier(&mut open.cells, c, since);
                open.visited.remove(&c);
            }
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
            for c in cells {
                earlier(&mut open.cells, c, since);
                open.visited.remove(&c);
            }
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

    /// In the step of `f` scripts asked for this, each on its object, and it isn't here. With each, whatever else the reader refers
    /// to and isn't here is wanted too: a script that goes through a list would come to the next one only once the one before is
    /// answered. `places` is where things lay before.
    pub(crate) fn want(&mut self, wants: &BTreeSet<(ObjectId, ObjectId)>, f: Frame, places: &Places) {
        for &(reader, id) in wants {
            // What lies nowhere everybody has, and with it all that it refers to. What is no guess any more has its answer.
            let Some(cell) = places.cell(reader).filter(|_| self.open.things.contains_key(&reader)) else { continue };
            if self.open.wants.contains_key(&(reader, id)) {
                continue;
            }
            let all = self.named_not_here(reader).into_iter().chain([id]);
            let open = Arc::make_mut(&mut self.open);
            for id in all {
                open.wants.entry((reader, id)).or_insert((f, cell));
            }
        }
    }

    /// Marks the cells that open things have come to since. A cell that isn't here has a mark only as long as something open lies in it or may, or
    /// something that is here went from there, which may be a guess ([`Self::rests_on_guess`]). There is nothing else of it here. Those that are
    /// only marked for what lay in them ([`Open::visited`]) are right again once that is known. Once a frame, at its end; it costs what is open.
    pub fn follow_open(&mut self) {
        self.follow_sizes();
        if self.open.is_empty() {
            return;
        }
        let (mut came, mut lies) = (Vec::<(ObjectId, CellKey, Frame)>::new(), BTreeSet::new());
        if !(self.open.things.is_empty() && self.open.sizes.is_empty()) {
            let places = self.places();
            came.extend(self.open.things.iter().filter_map(|(&x, &since)| Some((x, places.cell(x)?, since))));
            lies.extend(self.open.sizes.keys().flat_map(|&t| self.may_lie_in(&places, t)));
        }
        lies.extend(came.iter().map(|(_, cell, _)| *cell));
        let nothing = |c: &&CellKey| !self.here.has(c) && !lies.contains(c);
        let mut left: Vec<CellKey> = self.open.cells.keys().filter(nothing).copied().collect();
        if !left.is_empty() {
            let filled = self.cubes();
            left.retain(|c| !filled.has_gone(c));
        }
        if !left.is_empty() {
            let open = Arc::make_mut(&mut self.open);
            left.iter().for_each(|c| _ = open.cells.remove(c));
            open.forget_visits();
        }
        let new = |(x, cell, since): &(ObjectId, CellKey, Frame)| {
            let been = self.open.been.get(x).is_some_and(|b| b.cells.contains(cell));
            !been || self.open.cells.get(cell).is_none_or(|f| f > since)
        };
        if came.iter().any(new) {
            let open = Arc::make_mut(&mut self.open);
            for (x, cell, since) in came {
                open.visit(x, cell, since);
            }
        }
        if !self.open.visited.is_empty() {
            let unknown = self.open.been.values().flat_map(|b| &b.cells).copied();
            let unknown: BTreeSet<CellKey> = unknown.chain(lies).collect();
            if !self.open.visited.is_subset(&unknown) {
                let open = Arc::make_mut(&mut self.open);
                let known: Vec<CellKey> = open.visited.difference(&unknown).copied().collect();
                known.iter().for_each(|c| _ = open.cells.remove(c));
                open.forget_visits();
            }
        }
        // Whether something went that was a guess is none any more once each of the places it was in is certain. What was in none is compared by everybody with all that has no place.
        if self.holds_all().is_some() {
            let (cells, been) = (&self.open.cells, &self.open.been);
            let is_over = |x: &ObjectId| {
                let mut lay = been.get(x).into_iter().flat_map(|b| b.cells.iter().copied()).chain(self.went_from(*x));
                let first = lay.next();
                first.is_some_and(|c| !cells.contains_key(&c)) && !lay.any(|c| cells.contains_key(&c))
            };
            let gone = self.open.things.keys().filter(|x| is_over(x) && self.went(x));
            let gone: Vec<ObjectId> = gone.copied().collect();
            if !gone.is_empty() {
                self.are_certain(gone);
            }
        }
        // Of what isn't here any more only the cells matter that still are a guess for it.
        let over = |(x, b): (&ObjectId, &Been)| {
            !self.open.things.contains_key(x) && !b.cells.iter().any(|c| self.open.visited.contains(c))
        };
        if self.open.been.iter().any(over) {
            let open = Arc::make_mut(&mut self.open);
            let (things, visited) = (&open.things, &open.visited);
            open.been.retain(|x, b| things.contains_key(x) || b.cells.iter().any(|c| visited.contains(c)));
        }
    }

    /// Takes the marks of `ids` away: they are about to be replaced, or to go. The cells they were in stay open.
    pub(crate) fn forget_open(&mut self, ids: &[ObjectId]) {
        self.forget_leans(ids);
        if ids.iter().any(|x| self.old.late.contains(x)) {
            let late = Arc::make_mut(&mut self.old.late);
            ids.iter().for_each(|x| _ = late.remove(x));
        }
        if ids.iter().any(|x| self.open.things.contains_key(x)) {
            let open = Arc::make_mut(&mut self.open);
            for x in ids {
                open.things.remove(x);
                open.silent.remove(x);
                open.back.remove(x);
                open.away.remove(x);
            }
            open.drop_wants();
        }
    }

    /// `cells` are here as they really are, or here no more, each marked `true` with every smaller one in it: nothing of them is a
    /// guess, but for the open things in them ([`Self::follow_open`]). To be called once they are in, or out, and the map says so.
    pub fn close_cells(&mut self, cells: &BTreeMap<CellKey, bool>) {
        let of: Vec<CellKey> = self.open.cells.keys().copied().filter(|c| crate::here::covers(cells, c)).collect();
        if !of.is_empty() {
            let open = Arc::make_mut(&mut self.open);
            of.iter().for_each(|c| _ = open.cells.remove(c));
            open.forget_visits();
        }
        self.sizes_were_wrong(cells);
    }

    /// Whether `x` was deleted here. If it was a guess before that, so is whether it went: that ends with the places it was in ([`Self::place_may_end`]). The mark of a deletion belongs to its place,
    /// and whose version of a place counts is the same for everybody.
    fn went(&self, x: &ObjectId) -> bool {
        matches!(self.find(*x), Found::Gone { .. })
    }

    /// The first frame since which something is a guess that was in `c` as one, and that is still here.
    fn guessed_in(&self, c: &CellKey) -> Option<Frame> {
        let open = &self.open;
        let is_in = |x: &ObjectId| open.been.get(x).is_some_and(|b| b.cells.contains(c)) && !self.went(x);
        open.things.iter().filter(|(x, _)| is_in(x)).map(|(_, since)| *since).min()
    }

    /// Whether everybody has had their say on all that those lean on that were deleted here as a guess and had been in `c`: what they went by may have been otherwise, and then the deletion, too.
    fn gone_are_said(&self, c: &CellKey, me: &MemberKey) -> bool {
        let is_said = |x: &ObjectId| self.leans(*x).is_none_or(|on| !self.went(x) || self.is_all_said(on, me));
        self.open.been.iter().filter(|(_, b)| b.cells.contains(c)).all(|(x, _)| is_said(x))
    }

    /// Since when `c` is a guess, if it needn't be one any more but for the things in it that are one: everything is here, and everybody who was there has said what they did.
    /// Without anybody whom nobody hears. Whose version of it counts is another question. Nothing ends the mark of a place by itself, and whoever is alone there would wait for good. Nor does
    /// anything else end that of a thing that was deleted as a guess: no statement names it (case 1, @harness-eng, @engine-architect, @chunks-reviewer). `me`: this machine's player.
    pub fn place_may_end(&self, c: &CellKey, me: &MemberKey) -> Option<Frame> {
        let since = *self.open.cells.get(c)?;
        let is_here = || self.here().known(c).is_none_or(|k| k.state.is_here());
        let is_said = || !self.is_old(c) || self.is_unheard(c);
        // One that is marked for just these things ends with them.
        let more = || !self.open.visited.contains(c) || self.guessed_in(c).is_none_or(|first| first > since);
        // How large something is that may lie there only others can tell.
        let sized = || {
            let places = (!self.open.sizes.is_empty()).then(|| self.places());
            places.is_some_and(|p| self.open.sizes.keys().any(|t| self.may_lie_in(&p, *t).contains(c)))
        };
        let ends = self.holds_all().is_some() && more() && is_here() && is_said() && !sized();
        (ends && self.gone_are_said(c, me)).then_some(since)
    }

    /// `c` is as it is here: from here on it is a guess only as long as something is one that has been there.
    pub fn place_is_certain(&mut self, c: &CellKey) {
        if !self.open.cells.contains_key(c) {
            return;
        }
        let first = self.guessed_in(c);
        let gone: Vec<ObjectId> = self.open.things.keys().filter(|x| self.went(x)).copied().collect();
        let open = Arc::make_mut(&mut self.open);
        // What went from there and isn't a guess, or isn't here any more, really has.
        let stays = |x: &ObjectId| open.things.contains_key(x) && gone.binary_search(x).is_err();
        open.been.iter_mut().filter(|(x, _)| !stays(x)).for_each(|(_, b)| _ = b.cells.remove(c));
        // That of what was deleted as a guess stays until none of its places is one ([`Self::follow_open`]).
        open.been.retain(|x, b| open.things.contains_key(x) || !b.cells.is_empty());
        match first {
            Some(since) => {
                open.cells.insert(*c, since);
                open.visited.insert(*c);
            }
            None => _ = open.cells.remove(c),
        }
        open.forget_visits();
    }

    /// The things of [`Open::away`] are no guess any more, nor are the cells in which no other guess lies: for a part whose place begins.
    pub fn away_is_sure(&mut self) {
        if self.open.away.is_empty() {
            return;
        }
        let places = self.places();
        let open = Arc::make_mut(&mut self.open);
        for x in std::mem::take(&mut open.away) {
            open.things.remove(&x);
            open.been.remove(&x);
        }
        let others: BTreeSet<CellKey> = open.things.keys().filter_map(|&x| places.cell(x)).collect();
        open.cells.retain(|c, _| others.contains(c));
        open.forget_visits();
    }

    /// Those of `ids` that are in [`Open::away`] are no guess any more. Their cells stay marked: to be called before [`Self::close_cells`].
    pub fn these_are_sure(&mut self, ids: &BTreeSet<ObjectId>) {
        if ids.iter().any(|x| self.open.away.contains(x)) {
            let open = Arc::make_mut(&mut self.open);
            for x in ids.iter().filter(|x| open.away.remove(x)) {
                open.things.remove(x);
                open.been.remove(x);
            }
        }
    }

    /// Its marks are `other`'s, a state of the same things, and so is what it has [`Self::alone`]. What they lean on goes along: what leans and is no guess
    /// would be marked as one again by the next step, with all that it touches.
    pub fn guesses_of(&mut self, other: &World) {
        self.open = Arc::clone(&other.open);
        self.old.leans = other.leaning_by();
        self.old.late = Arc::clone(&other.old.late);
        self.alone = Arc::clone(&other.alone);
    }

    /// Takes over the marks of a part that was put in: what was a guess where it came from is one here.
    pub fn open_too(&mut self, other: &Open) {
        if other.is_empty() {
            return;
        }
        let open = Arc::make_mut(&mut self.open);
        let new = |x: &&ObjectId| !open.things.contains_key(*x);
        let away: Vec<ObjectId> = other.away.iter().filter(new).copied().collect();
        other.things.keys().filter(|x| !other.away.contains(x)).for_each(|x| _ = open.away.remove(x));
        open.away.extend(away);
        other.things.iter().for_each(|(&x, &since)| earlier(&mut open.things, x, since));
        for (&c, &since) in &other.cells {
            match other.visited.contains(&c) {
                true if !open.cells.contains_key(&c) => _ = open.visited.insert(c),
                true => {}
                false => _ = open.visited.remove(&c),
            }
            earlier(&mut open.cells, c, since);
        }
        for (x, b) in &other.been {
            let been = open.been.entry(*x).or_default();
            been.cells.extend(&b.cells);
            b.reached.into_iter().for_each(|r| been.reach(r));
        }
        open.arrivals = open.arrivals.into_iter().chain(other.arrivals).min();
        for (&t, size) in &other.sizes {
            open.sizes.entry(t).and_modify(|s| s.since = s.since.min(size.since)).or_insert(*size);
        }
        for (&row, &want) in &other.wants {
            open.wants.entry(row).and_modify(|w| *w = want.min(*w)).or_insert(want);
        }
    }

    /// Whether it may end a guess that `ids` and `cells` are known as they are, though they are here just so. That is one of these things itself, or anything that was in one of these
    /// places as a guess, went by a copy there, or reached for something there while it wasn't here. Also what has gone since: without the guess it might still be there ([`Open::been`]).
    /// Whatever else is a guess ends by other words. Not what is only still kept ([`Open::silent`]). It costs what is open.
    pub fn guesses_about(&self, cells: &BTreeMap<CellKey, bool>, ids: &BTreeSet<ObjectId>) -> bool {
        let (open, there) = (&self.open, |c: &CellKey| crate::here::covers(cells, c));
        let been = |b: &Been| {
            b.cells.iter().any(there) || b.reached.is_some_and(|(lo, hi)| cells.keys().any(|c| is_in(c, &lo, &hi)))
        };
        // Many may have one long list of places: that is gone through once.
        let mut not: Option<&crate::leans::LeansOn> = None;
        let mut leans = |x: ObjectId| {
            let on = self.leans(x).filter(|on| !not.is_some_and(|n| n.goes_by_the_same(on)));
            not = on.or(not);
            on.is_some_and(|on| on.places().any(there))
        };
        open.asked().any(|x| ids.contains(&x) || leans(x))
            || open.been.iter().any(|(x, b)| !open.silent.contains(x) && been(b))
    }

    /// Whether some cell of `least` or a larger level with a point of the box from `lo` to `hi` is partly a guess. It costs the open
    /// cells.
    pub(crate) fn open_around(&self, lo: &Pos, hi: &Pos, least: i32) -> bool {
        self.open.cells.keys().filter(|c| c.level >= least).any(|c| is_in(c, lo, hi))
    }

    /// Those cells.
    pub(crate) fn open_cells_around(&self, lo: &Pos, hi: &Pos, least: i32) -> BTreeSet<CellKey> {
        self.open.cells.keys().filter(|c| c.level >= least && is_in(c, lo, hi)).copied().collect()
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
        self.cells_now().hash(cell)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Collider, shape_kind};
    use crate::{BlobStore, GENESIS};

    /// (@chunks-reviewer) A thing that is a guess only because a place wasn't here is none any more once that place begins. One that was a guess for
    /// another reason stays one, whichever of the two came first. Red with all of them taken for sure.
    #[test]
    fn only_what_a_missing_place_made_a_guess_becomes_sure() {
        let mut w = World::new(1, BlobStore::default());
        let ids = [1u128, 2, 3].map(ObjectId::from_u128);
        ids.iter().for_each(|x| w.create(*x, None, MemberKey([1; 32]), GENESIS).expect("made"));
        let [away, before, after] = ids;
        w.mark_open([before], Frame(3));
        w.mark_away([away, before, after], Frame(5));
        w.mark_open([after], Frame(7));
        assert_eq!(w.open().away, [away].into());
        let part = w.part(ids).expect("a part");
        assert_eq!(part.open(), w.open(), "it goes with them");
        w.away_is_sure();
        assert_eq!(w.open().things, [(before, Frame(3)), (after, Frame(5))].into());
        assert!(w.open().away.is_empty());
    }

    /// (@design-reviewer) What a guess can have met: whatever was in the same cells, or in cells beside those, on other levels too, and what that can
    /// have met. Red with only the same cells counted, and with nothing followed further.
    #[test]
    fn what_was_never_near_a_guess_has_nothing_to_do_with_it() {
        let x = |n: u128| ObjectId::from_u128(n);
        let been = |cells: &[(i32, i128)]| Been {
            cells: cells.iter().map(|&(level, along)| CellKey { level, c: [along, 0, 0] }).collect(),
            reached: None,
        };
        // The large cell goes from 32 to 40 of the small ones, and its things reach out of it by one.
        let all = [(1, been(&[(-5, 3)])), (2, been(&[(-5, 4)])), (3, been(&[(-5, 6), (-5, 5)])), (4, been(&[(-5, 8)]))];
        let all = all.into_iter().chain([(5, been(&[(-2, 4)])), (6, been(&[(-5, 41)])), (7, been(&[(-5, 43)]))]);
        let open = Open { been: all.map(|(n, b)| (x(n), b)).collect(), ..Open::default() };
        let left = |others: &[u128]| {
            let others: Vec<ObjectId> = others.iter().map(|n| x(*n)).collect();
            open.never_near((1..=7).map(x).collect(), &others)
        };
        assert_eq!(left(&[]), (1..=7).map(x).collect::<Vec<_>>());
        assert_eq!(left(&[1]), [4, 5, 6, 7].map(x), "over the second to the third, which isn't beside the fourth");
        assert_eq!(left(&[6]), [1, 2, 3, 4, 7].map(x), "one that reaches into the large cell");
        assert_eq!(left(&[5]), left(&[6]), "the same from the other side");
        assert_eq!(left(&[7]), [1, 2, 3, 4, 5, 6].map(x));
    }

    /// (@physics-2, @engine-architect, @light-bounce) Whoever says that a place is as it is here ends no guess that has nothing to do with it. It may end one that was there, reached into it, or went by a copy there,
    /// and that also if it has gone since; and one of what came along. Red with every guess counted, and with each of these left out.
    #[test]
    fn a_guess_elsewhere_has_nothing_to_do_with_a_place_that_is_as_it_is_here() {
        let [x, other] = [1u128, 2].map(ObjectId::from_u128);
        let cell = |level: i32, along: i128| CellKey { level, c: [along, 0, 0] };
        let at = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range");
        // From 32 to 64 m, without what is smaller in it, and with it.
        let (place, all) = (BTreeMap::from([(cell(-5, 1), false)]), BTreeMap::from([(cell(-5, 1), true)]));
        let been = |cells: &[CellKey], reached| Been { cells: cells.iter().copied().collect(), reached };
        let with = |things: &[ObjectId], b: Been| {
            let mut w = World::new(1, BlobStore::default());
            let open = Arc::make_mut(&mut w.open);
            open.things = things.iter().map(|x| (*x, Frame(3))).collect();
            open.been = [(x, b)].into();
            w
        };
        let none = BTreeSet::new();
        let elsewhere = with(&[x], been(&[cell(-5, 2), cell(-10, 40)], Some((at(65.0), at(90.0)))));
        assert!(!elsewhere.guesses_about(&place, &none), "it is elsewhere");
        assert!(!elsewhere.guesses_about(&place, &[other].into()), "nor is it what came along");
        assert!(elsewhere.guesses_about(&place, &[x].into()), "it came along");
        assert!(elsewhere.guesses_about(&all, &none), "it was in a smaller place in it, and that is known too");
        for things in [&[x][..], &[]] {
            let was_there = with(things, been(&[cell(-5, 1), cell(-5, 2)], None));
            assert!(was_there.guesses_about(&place, &none), "it was there: {things:?}");
            let reached = with(things, been(&[cell(-5, 2)], Some((at(63.0), at(65.0)))));
            assert!(reached.guesses_about(&place, &none), "it reached for something there: {things:?}");
        }
        let mut leans = with(&[x], been(&[cell(-5, 2)], None));
        leans.mark_leaning(
            [other].into(),
            Frame(3),
            &crate::leans::LeansOn::of(Frame(4), [(cell(-5, 1), BTreeSet::new())].into()),
        );
        assert!(leans.guesses_about(&place, &none), "it went by a copy there");
        assert!(!leans.guesses_about(&BTreeMap::from([(cell(-5, 3), true)]), &none));
        // It is only still kept: nothing waits for that.
        let mut kept = with(&[x], been(&[cell(-5, 1)], None));
        kept.keep_silent([x]);
        assert!(!kept.guesses_about(&place, &[x].into()));
    }

    /// (@engine-architect) A box became a guess in one place and flies into the next. As long as nobody knows how it really is, it may still be in the
    /// first: also once it is let go of, whatever is a guess besides. Once it is told, both are right again, and so they are if it is said to be gone. A
    /// place that something else made a guess stays one. Red with the place right as soon as nothing here is a guess.
    #[test]
    fn a_place_is_right_again_only_once_all_that_lay_there_as_a_guess_is_known() {
        let (box_, maker) = (ObjectId::from_u128(7), MemberKey([1; 32]));
        let at = |x: f64| pe_sim::Transform::at(Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range"));
        let world = |x: f64| {
            let mut w = World::new(1, BlobStore::default());
            w.create(box_, None, maker, GENESIS).expect("made");
            w.insert(box_, at(x)).expect("placed");
            let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
            w.insert(box_, shape).expect("a shape");
            w
        };
        let [first, then] = [5.0, 500.0].map(|x| world(x).places().cell(box_).expect("a cell"));
        assert_ne!(first, then);
        for how in ["let go", "told", "gone"] {
            let mut w = world(5.0);
            w.mark_open([box_], Frame(3));
            w.follow_open();
            w.insert(box_, at(500.0)).expect("moved");
            w.follow_open();
            assert_eq!(w.open().cells.keys().copied().collect::<BTreeSet<_>>(), [first, then].into(), "{how}");
            match how {
                "let go" => drop(w.unload([box_]).expect("the same registry")),
                "told" => w.put_in(&world(500.0), &[box_].into()).expect("the same registry"),
                _ => {
                    w.are_certain([box_]);
                    w.unload([box_]).expect("the same registry");
                }
            }
            w.follow_open();
            assert_eq!(w.open().cells.contains_key(&first), how == "let go", "{how}: {:?}", w.open());
            assert_eq!(w.open().is_empty(), how != "let go", "{how}: {:?}", w.open());
            // A word on it comes later after all.
            w.put_in(&world(500.0), &[box_].into()).expect("the same registry");
            w.follow_open();
            assert!(w.open().is_empty() && w.open().been.is_empty(), "{how}: {:?}", w.open());
        }
        // (@design-reviewer) Whatever else is a guess elsewhere, and for however long.
        let mut w = world(5.0);
        let other = ObjectId::from_u128(8);
        w.create(other, None, maker, GENESIS).expect("made");
        w.insert(other, at(500.0)).expect("placed");
        w.mark_open([box_, other], Frame(3));
        w.follow_open();
        w.are_certain([box_]);
        w.follow_open();
        assert!(!w.open().cells.contains_key(&first) && w.open().asked().eq([other]), "{:?}", w.open());
        // It went on, and nobody will ever say so.
        let mut w = world(5.0);
        w.mark_open([box_], Frame(3));
        w.follow_open();
        w.insert(box_, at(500.0)).expect("moved");
        w.follow_open();
        w.has_left(box_, |c| *c == first);
        w.follow_open();
        assert_eq!(w.open().cells.keys().copied().collect::<Vec<_>>(), [then]);
        assert_eq!(w.open().asked().collect::<Vec<_>>(), [box_]);
        // What of it is taken along elsewhere doesn't say that it's right there once the box is.
        let mut w = world(500.0);
        w.mark_open([box_], Frame(3));
        w.follow_open();
        w.insert(box_, at(5.0)).expect("moved");
        w.follow_open();
        w.create(other, None, maker, GENESIS).expect("made");
        w.insert(other, at(500.0)).expect("placed");
        let part = w.part([other]).expect("a part");
        assert!(part.open().cells.contains_key(&then) && part.open().visited.is_empty(), "{:?}", part.open());
        let mut w = world(5.0);
        w.mark_open([box_], Frame(3));
        w.open_cells([first].into(), Frame(4));
        w.are_certain([box_]);
        w.follow_open();
        assert!(w.open().cells.contains_key(&first), "something else may be missing there");
    }

    /// (Case 1; @harness-eng, @engine-architect, @chunks-reviewer) A box became a guess in one place, went on into the next, and was deleted there. Nothing else ends that guess: each place may end, and with the last one
    /// it is over, whether the box leaned on something or not. If it did, no place ends before everybody has had their say on that. A crate in one of the places that is still here and a guess keeps
    /// that one, not the other. Red with what is gone still counted, with only what leans on nothing let go, and with nobody's word waited for.
    #[test]
    fn what_was_deleted_as_a_guess_is_one_only_as_long_as_its_places_are() {
        use crate::leans::LeansOn;
        use pe_seams::presence::Reach;
        let [box_, crate_] = [7u128, 8].map(ObjectId::from_u128);
        let [me, other] = [1u8, 2].map(|n| MemberKey([n; 32]));
        let at = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range");
        for (leans, beside) in [(false, false), (false, true), (true, false), (true, true)] {
            let what = format!("leans {leans}, a crate that is a guess in the first place {beside}");
            let mut w = World::new(1, BlobStore::default());
            for (n, x) in [(me, 5.0), (other, 5.0)] {
                w.set_member(n, crate::perm::EDITOR);
                crate::test_util::stand_at(&mut w, 40, &[(n, at(x))], Frame(0));
            }
            assert!(w.presences().reach() != Reach::Everything);
            w.hold_all(Frame(0));
            for (id, x) in [(box_, 5.0), (crate_, 6.0)] {
                w.create(id, None, me, GENESIS).expect("made");
                w.insert(id, pe_sim::Transform::at(at(x))).expect("placed");
                let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
                w.insert(id, shape).expect("a shape");
            }
            let first = w.places().cell(box_).expect("a cell");
            assert_eq!(w.places().cell(crate_), Some(first));
            // It went by a place that comes only later, and by what the other one did there.
            let far = CellKey { level: first.level, c: [900, 0, 0] };
            let on = LeansOn::of(Frame(5), [(far, [other].into())].into());
            match leans {
                true => w.mark_leaning([box_].into(), Frame(3), &on),
                false => w.mark_open([box_], Frame(3)),
            }
            if beside {
                w.mark_open([crate_], Frame(3));
            }
            w.follow_open();
            w.insert(box_, pe_sim::Transform::at(at(500.0))).expect("moved");
            w.follow_open();
            let then = w.places().cell(box_).expect("a cell");
            assert_ne!(first, then);
            let all = |w: &World| w.open().cells.keys().copied().collect::<BTreeSet<_>>();
            let may = |w: &World| [first, then].map(|c| w.place_may_end(&c, &me));
            assert_eq!((all(&w), may(&w)), ([first, then].into(), [None; 2]), "{what}: it is still here");
            w.delete_for_test(box_, Frame(6));
            w.follow_open();
            assert!(w.open().things.contains_key(&box_) && all(&w) == [first, then].into(), "{what}: a guess still");
            if leans {
                w.set_others(Some(Arc::new(IsOld(far))));
                assert_eq!(may(&w), [None; 2], "{what}: the other one may still say something");
                w.word_is_in(other, Frame(5), &me);
            }
            let since = Some(Frame(3));
            assert_eq!(may(&w), [since.filter(|_| !beside), since], "{what}");
            w.place_is_certain(&then);
            w.follow_open();
            assert!(w.open().things.contains_key(&box_) && all(&w) == [first].into(), "{what}: {:?}", w.open());
            if beside {
                w.are_certain([crate_]);
                w.follow_open();
                assert_eq!((all(&w), may(&w)[0]), ([first].into(), since), "{what}: only the box is left");
            }
            w.place_is_certain(&first);
            w.follow_open();
            assert!(w.open().is_empty() && w.open().been.is_empty(), "{what}: {:?}", w.open());
            assert!(w.leaning().next().is_none(), "{what}");
        }
    }

    /// Only this place is old.
    struct IsOld(CellKey);

    impl crate::stage_part::Others for IsOld {
        fn thing(&self, _: ObjectId) -> bool {
            false
        }
        fn runs_elsewhere(&self, _: ObjectId) -> bool {
            false
        }
        fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
            true
        }
        fn place(&self, c: &CellKey) -> bool {
            *c == self.0
        }
        fn around(&self, _: Pos, _: f32) -> bool {
            false
        }
        fn right(&self, _: &CellKey, since: Frame, _: Frame, _: &BTreeMap<MemberKey, Frame>) -> Frame {
            since
        }
    }
}
