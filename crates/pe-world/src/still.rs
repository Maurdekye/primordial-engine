//! Since when time stands still (world-model.md 3.5a, regions step 4). It runs in a cell as long as somebody is present there.
//! From the first step for which nobody is, it stands, and the state says since when: how much of it is caught up when somebody
//! comes, and by how much its times move, has to come out the same for everybody, also for those who fetch the place later.
//!
//! - **A mark for each cell that was left with something in it** ([`World::leave_cells`]). It lies in the cell beside the marks of
//!   what went from there, so it comes and goes with the cell and is in its hash. It goes when the cell is woken: until then
//!   nothing runs there, even if somebody is present again. A cell that nobody was ever present in has none, nor has one that was
//!   empty when the last one left it, until something that ran on stops there: that leaves the mark. Else nothing would wake it.
//! - **A row for each group that ran on without anybody in its cells and then stopped** ([`World::stops`]), under its least
//!   member: what a moving thing touched, or what was moving when the last one left. It goes when the group goes on.
//!
//! What counts for a thing is its group's row, or else the latest mark of the cells it lies in. Both are in steps of the domain,
//! which count on from one session to the next.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pe_core::commit::Hasher;
use pe_core::coords::{CellKey, Offset, Pos, cell_size};
use pe_core::idmap::Row;
use pe_core::{EntryRef, Frame, Hash, IdMap, MemberKey, ObjectId};
use pe_seams::presence::Presences;

use crate::here::{CellState, Here, REACHES_OUT};
use crate::places::Places;
use crate::stones::{Stones, Trace};
use crate::world::World;

/// The step from which on a group has stood still.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Since(pub u64);

impl Row for Since {
    type Sum = ();
    fn sum(&self) {}
    fn same(&self, other: &Self) -> bool {
        self == other
    }
}

/// For which objects time stands still in one step, asked as it begins and the same for all of that step ([`World::standing`]): their scripts don't run in it.
#[derive(Debug)]
pub struct Standing {
    of: Of,
    /// Tells it from every other one here.
    number: u64,
    /// What [`Self::since`] said last, and since which: many ask for the same.
    since: Mutex<Option<(u64, MayRun)>>,
}

/// The things that may not stand any more though they did; `None` if any may.
type MayRun = Option<Arc<Vec<ObjectId>>>;

#[derive(Debug)]
enum Of {
    Live {
        present: Presences,
        places: Places,
        stones: Arc<Stones>,
        /// What moves in this step, in id order: something it touches lies where somebody is.
        moves: Vec<ObjectId>,
        /// The cells that were asked for already.
        cells: Mutex<BTreeMap<CellKey, bool>>,
    },
    /// In the lone world of a place that wakes: what waits for its own step.
    Lone(BTreeSet<ObjectId>),
}

impl Standing {
    fn new(of: Of) -> Standing {
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        Standing { of, number: NUMBER.fetch_add(1, Ordering::Relaxed), since: Mutex::default() }
    }

    /// For a lone world in which `waits` stand.
    pub fn lone(waits: BTreeSet<ObjectId>) -> Standing {
        Standing::new(Of::Lone(waits))
    }

    /// Which of the things that stood by `was` may not stand by this one, each with all that hangs below it: those that lie elsewhere now, and those that move on now. `None` if any of them may:
    /// somebody is present elsewhere, or a place has another mark. While nobody goes anywhere it costs what moves, and nothing for what stands.
    pub fn since(&self, was: &Standing) -> MayRun {
        if self.number == was.number {
            return Some(Arc::default());
        }
        let mut last = self.since.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((number, all)) = &*last
            && *number == was.number
        {
            return all.clone();
        }
        let all = self.may_run_since(was).map(Arc::new);
        *last = Some((was.number, all.clone()));
        all
    }

    fn may_run_since(&self, was: &Standing) -> Option<Vec<ObjectId>> {
        let (
            Of::Live { present, places, stones, moves, .. },
            Of::Live { present: p, places: pl, stones: s, moves: m, .. },
        ) = (&self.of, &was.of)
        else {
            return None;
        };
        if !Arc::ptr_eq(stones, s) || present != p {
            return None;
        }
        let (homes, things) = places.differ(pl);
        let went = |x: &ObjectId| places.cell(*x) != pl.cell(*x);
        let begins = moves.iter().filter(|x| m.binary_search(x).is_err());
        Some(homes.into_iter().chain(things).filter(went).chain(begins.copied()).collect())
    }

    /// Whether time stands still for `x`: nobody is present in its cell, or that wasn't woken yet, and it isn't something that moves on, nor hangs on such a thing. What
    /// lies nowhere, and what was only made in this step, runs. An old copy where somebody is doesn't stand: they say what its scripts do.
    pub fn stands(&self, x: ObjectId) -> bool {
        let Of::Live { present, places, stones, moves, cells } = &self.of else {
            return matches!(&self.of, Of::Lone(waits) if waits.contains(&x));
        };
        let Some(c) = places.cell(x) else { return false };
        let runs = || present.runs([c]) && stands_since(stones, &c).is_none();
        if *cells.lock().unwrap_or_else(|e| e.into_inner()).entry(c).or_insert_with(runs) {
            return false;
        }
        let moves = |x: ObjectId| moves.binary_search(&x).is_ok();
        // What it hangs below takes it along.
        let thing = |x: ObjectId| places.home(x).and_then(|h| h.thing);
        !moves(x) && !std::iter::successors(thing(x), |t| places.hangs_below(*t)).any(moves)
    }
}

/// The step from which on `c` has stood, by the marks among `stones`.
fn stands_since(stones: &Stones, c: &CellKey) -> Option<u64> {
    stones.trace(&mark_of(c)).filter(|t| t.cell == Some(*c)).map(|t| t.frame.0)
}

/// The table: a row for each group that stopped, by its least member.
pub(crate) type Stops = IdMap<Since>;

/// What a cell's mark is kept under among the marks of what went: no object has this id.
pub(crate) fn mark_of(c: &CellKey) -> ObjectId {
    let mut h = Hasher::new("pe.stands");
    h.write_u32(c.level as u32);
    for v in c.c {
        h.write_u128(v as u128);
    }
    let Hash(b) = h.finish();
    ObjectId::from_u128(u128::from_le_bytes(b[..16].try_into().expect("16 of 32 bytes")))
}

/// Whether what is here of `c` is only an older copy, or nothing, that stands in since nobody could give the place: it was begun without its real state, and nobody is there who goes on with it. That says
/// nothing of how the place really is. Where somebody is, what they work out is how it goes on for all.
pub(crate) fn stands_in(here: &Here, now: &Presences, c: &CellKey) -> bool {
    here.known(c).is_some_and(|k| matches!(k.state, CellState::Started { .. })) && !now.runs([*c])
}

/// Whether what a machine has of `c` is surely as it really is there, for all that `me`, its player, was told: they have it in range, or the
/// things of it came by themselves (`here` hasn't got the cell). Of any other cell that goes for a copy from after they were anywhere at all
/// ([`Range::told_since`](pe_seams::presence::Range::told_since)), if nobody is present in it and nobody has been since. In doubt it isn't.
/// A cell's mark counts the steps of every session, and `before` are those of the ones before this.
pub(crate) fn is_sure(
    here: &Here,
    (stones, before): (&Stones, u64),
    now: &Presences,
    me: &MemberKey,
    c: &CellKey,
) -> bool {
    let Some(range) = now.range(me).filter(|_| !now.has(me, c) && here.has(c)) else { return true };
    let since = match here.known(c).map(|k| k.state) {
        Some(CellState::Whole { since } | CellState::Started { since }) => since,
        // One of a level that everybody has all of.
        _ => return true,
    };
    let stood = stones.trace(&mark_of(c)).is_none_or(|t| Frame(t.frame.0.saturating_sub(before)) <= since);
    now.in_cell(c).next().is_none() && stood && range.told_since() <= since
}

impl World {
    /// [`is_sure`] of the cell `x` lies in. Not of what isn't there any more, however right that place is ([`World::is_astray`]).
    pub fn has_surely(&self, me: &MemberKey, x: ObjectId) -> bool {
        let cell = self.places().cell(x).or_else(|| self.went_from(x));
        !self.is_astray(x) && cell.is_none_or(|c| self.is_sure_of(me, &c))
    }

    /// [`is_sure`].
    pub fn is_sure_of(&self, me: &MemberKey, c: &CellKey) -> bool {
        is_sure(self.here(), (&self.tombstones, self.steps_before()), &self.presences(), me, c)
    }

    /// Whether all that lies or reaches into the box from `lo` to `hi` is here, and [`is_sure`], in the cells that count
    /// ([`Presences::counts_to`]). A small one that they only still keep doesn't: nobody can have changed it since. Once it is here it costs the entries of the map,
    /// and the cubes far around everything that the box meets.
    pub fn has_surely_around(&self, me: &MemberKey, lo: Pos, hi: Pos) -> bool {
        let here = self.here();
        // As far out as [`Here::around`] looks.
        let meets = |c: &CellKey| {
            let out = cell_size(c.level).map(|edge| Offset([edge * REACHES_OUT; 3]));
            let lo = out.and_then(|out| lo.checked_sub(out).ok()).unwrap_or(lo).cell(c.level);
            let hi = out.and_then(|out| hi.checked_add(out).ok()).unwrap_or(hi).cell(c.level);
            lo.zip(hi).is_none_or(|(lo, hi)| (0..3).all(|a| (lo.c[a]..=hi.c[a]).contains(&c.c[a])))
        };
        let now = self.presences();
        let counts = |c: &CellKey| now.counts_to(me, c);
        here.around_but(lo, hi, &counts, &|_| false).is_here() && {
            let before = self.steps_before();
            // Somebody may have built by now in what was empty far around.
            let near = here.entries().map(|(c, _)| c).filter(meets).chain(here.beyond_in(lo, hi));
            near.filter(counts).all(|c| is_sure(here, (&self.tombstones, before), &now, me, &c))
        }
    }

    /// Whether what is here of `c` only stands in for it ([`stands_in`]).
    pub fn only_stands_in(&self, c: &CellKey) -> bool {
        stands_in(self.here(), &self.presences(), c)
    }

    /// The step from which on time has stood still in `c`; `None` if it runs there or nothing was in it.
    pub fn cell_stands(&self, c: &CellKey) -> Option<u64> {
        stands_since(&self.tombstones, c)
    }

    /// The cells of `zone` in which time stands still, each with the step from which on ([`Self::cell_stands`]). It costs the cells there
    /// that anything went from: a cell's mark is one of those.
    pub fn cells_that_stand(&self, zone: &pe_seams::presence::walking::Zone) -> Vec<(CellKey, u64)> {
        let gone = self.cubes().with_gone(&|c| zone.meets(c), &|c| zone.holds(c));
        gone.into_iter().filter_map(|c| Some((c, self.cell_stands(&c)?))).collect()
    }

    /// For whom time stands still in the step that begins. `moves`: what the physics moves in it, in id order.
    pub fn standing(&self, moves: Vec<ObjectId>) -> Standing {
        let (present, places, stones) = (self.presences(), self.places(), Arc::clone(&self.tombstones));
        Standing::new(Of::Live { present, places, stones, moves, cells: Mutex::default() })
    }

    /// Whether time runs in `c` for those who are present as `now` says: somebody is, and the cell was woken since it last stood.
    pub fn time_runs(&self, now: &Presences, c: &CellKey) -> bool {
        now.runs([*c]) && self.cell_stands(c).is_none()
    }

    /// Whether `c` is waking: somebody is present there as `now` says, and it is on its way until its minute is in. That one is made with its mark, so this stays till then.
    pub fn is_waking(&self, now: &Presences, c: &CellKey) -> bool {
        let comes = self.here().known(c).is_some_and(|k| k.state == CellState::Coming);
        comes && self.cell_stands(c).is_some() && now.runs([*c])
    }

    /// Those of `ids` that in `came`, how somebody else had some places earlier, are the marks of places in which time runs here by now: they were woken since, or never stood here.
    /// Each with its place. With one of these put in, nothing would run there any more, and nothing would wake it: that is only done in the frame in which somebody comes
    /// ([`Self::cells_to_wake`]). It comes out alike for all, also where a place is only a copy, since they all know who is where. It costs the marks among `ids`.
    pub fn marks_of_awake(&self, came: &World, ids: &BTreeSet<ObjectId>) -> BTreeMap<ObjectId, CellKey> {
        let marks = ids.iter().filter_map(|x| Some((*x, came.went_from(*x)?))).filter(|(x, c)| mark_of(c) == *x);
        let marks: BTreeMap<ObjectId, CellKey> = marks.collect();
        if marks.is_empty() {
            return marks;
        }
        let now = self.presences();
        marks.into_iter().filter(|(_, c)| now.runs([*c]) && !self.is_waking(&now, c)).collect()
    }

    /// The entries of this frame are in, and `before` is who was present until then: each cell that the last one of them left
    /// with something in it stands still from this step on. Gives those. It costs the cells with something in them that somebody
    /// has left, and nothing where nobody did.
    ///
    /// Not one that is on its way: what lies in it isn't all there is, whoever gives it says since when it stands, and with a mark it would look like one that waits to be woken here
    /// (@chunks-reviewer). One that does wait for that has its mark already.
    pub fn leave_cells(&mut self, before: &Presences) -> Vec<CellKey> {
        let now = self.presences();
        let steps = self.steps();
        let mut left: Vec<CellKey> = Vec::new();
        for (who, was) in before.ranges() {
            if now.range(who) == Some(was) {
                continue;
            }
            let gone = |c: &CellKey| was.holds(c) && !now.runs([*c]);
            left.extend(self.cells_that_hold(&|cube| was.meets(cube), &gone).into_iter().map(|(c, _)| c));
        }
        left.sort_unstable();
        left.dedup();
        left.retain(|c| self.cell_stands(c).is_none() && self.here().has(c));
        if !left.is_empty() {
            let filled = self.cubes();
            left.retain(|c| filled.holds_things(c));
        }
        self.stands_from(&left, steps);
        left
    }

    /// The cells here that are to be woken, in order, since somebody is present in them from `f` on and time stood still there. It costs the
    /// ranges of those who are elsewhere since then.
    pub fn cells_to_wake(&self, now: &Presences, f: Frame) -> Vec<CellKey> {
        let since = |c: &CellKey| now.ranges().filter_map(|(_, r)| r.since(c)).min();
        let mut out: Vec<CellKey> = Vec::new();
        for (_, r) in now.ranges() {
            let comes = |c: &CellKey| r.since(c) == Some(f) && since(c) == Some(f) && self.cell_stands(c).is_some();
            out.extend(self.cells_that_hold(&|cube| r.meets(cube), &comes).into_iter().map(|(c, _)| c));
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The part of whoever was in `cells` ended with the state of `last`. Those of them where nobody is now, that hold something and have no mark stand since the step from
    /// that state on, as they do for everybody who had something in them then already. As in [`Self::leave_cells`] not one that is on its way: they may only have guessed what they gave of it.
    pub fn stand_since_the_end(&mut self, cells: &[CellKey], last: Frame) {
        let (now, filled) = (self.presences(), self.cubes());
        let bare = |c: &&CellKey| {
            filled.holds_things(c) && !now.runs([**c]) && self.cell_stands(c).is_none() && self.here().has(c)
        };
        let bare: Vec<CellKey> = cells.iter().filter(bare).copied().collect();
        drop(filled);
        self.stands_from(&bare, self.steps_before().saturating_add(last.0));
    }

    /// Time has stood still in `cells` since step `since`, the first that wasn't made there: for a place that comes in as somebody
    /// kept it, before anybody left a mark in it. Whatever is said of one already is replaced.
    pub fn stands_from(&mut self, cells: &[CellKey], since: u64) {
        if cells.is_empty() {
            return;
        }
        let marks = Arc::make_mut(&mut self.tombstones);
        for c in cells {
            let never = Frame(u64::MAX);
            marks.leave(
                mark_of(c),
                Trace { by: EntryRef(Hash::ZERO), frame: Frame(since), ends: never, cell: Some(*c) },
            );
        }
    }

    /// `cells` are awake: time runs there again.
    pub fn wake_cells<'a>(&mut self, cells: impl IntoIterator<Item = &'a CellKey>) {
        for c in cells {
            if self.cell_stands(c).is_some() {
                Arc::make_mut(&mut self.tombstones).remove(&mark_of(c));
            }
        }
    }

    /// The group with these members has stood still since step `since`, which was the first not made for it.
    pub fn stops(&mut self, members: &[ObjectId], since: u64) {
        self.mark_bare_cells_of(members, since);
        if let Some(&least) = members.iter().min() {
            self.stops.insert(least, Since(since));
        }
    }

    /// Whatever cell of these members, a group that has stood still since step `since`, has no mark gets one, if nobody is present
    /// there and it is here.
    pub fn mark_bare_cells_of(&mut self, members: &[ObjectId], since: u64) {
        let (now, places) = (self.presences(), self.places());
        let bare = |c: &CellKey| self.here().has(c) && !now.runs([*c]) && self.cell_stands(c).is_none();
        let mut cells: Vec<CellKey> = members.iter().filter_map(|&x| places.cell(x)).filter(bare).collect();
        cells.sort_unstable();
        cells.dedup();
        self.stands_from(&cells, since);
    }

    /// The step from which on the group with these members (all of them) has stood still, if anything says so: its own row, or
    /// the latest mark of the cells they lie in. `None` for one that runs in this state.
    pub fn stands_since(&self, members: &[ObjectId]) -> Option<u64> {
        self.stood_since(&self.presences(), members)
    }

    /// [`Self::stands_since`] for those who are present as `now` says. It runs as soon as it does in one of its cells: then the
    /// marks of the others don't count, since it was taken along there.
    fn stood_since(&self, now: &Presences, members: &[ObjectId]) -> Option<u64> {
        if members.iter().any(|&x| !self.lies_still(now, x)) {
            return None;
        }
        if let Some(own) = members.iter().filter_map(|x| self.stops.get(x)).map(|s| s.0).max() {
            return Some(own);
        }
        let places = self.places();
        members.iter().filter_map(|&x| self.cell_stands(&places.cell(x)?)).max()
    }

    /// Something that runs touched the group with these members, so it goes on from here: its row goes, and whatever its rows say
    /// of a frame moves by as long as it stood. `now` is who was present until then.
    pub fn goes_on(&mut self, now: &Presences, members: &[ObjectId]) {
        if let Some(since) = self.stood_since(now, members) {
            let all = self.with_all_below(members.iter().copied());
            self.move_times_of(self.steps() as i64 - since as i64, |x| all.contains(&x));
        }
        self.forget_stops(members);
    }

    /// Whether `x` lies where time stands still, by its cell alone.
    pub(crate) fn lies_still(&self, now: &Presences, x: ObjectId) -> bool {
        self.places().cell(x).is_some_and(|c| !self.time_runs(now, &c))
    }

    /// The row of the group that has `x` as its least member, if it has one.
    pub fn stop_of(&self, x: ObjectId) -> Option<Since> {
        self.stops.get(&x).copied()
    }

    /// These objects are gone, or their groups go on: their rows go.
    pub(crate) fn forget_stops<'a>(&mut self, of: impl IntoIterator<Item = &'a ObjectId>) {
        if !self.stops.is_empty() {
            for x in of {
                self.stops.remove(x);
            }
        }
    }

    /// `x`'s becomes what `from` has.
    pub(crate) fn copy_stops(&mut self, from: &World, x: ObjectId) {
        match from.stop_of(x) {
            Some(s) => drop(self.stops.insert(x, s)),
            None => self.forget_stops([&x]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Folder, Playback, RigidBody, body_kind};
    use crate::here::{CellState, Here, Known};
    use crate::{BlobStore, GENESIS, perm};

    use pe_core::MemberKey;
    use pe_core::coords::MAX_LEVEL;
    use pe_seams::presence::{Centres, ORDINARY, Reach, SMALL};
    use pe_sim::Transform;

    const ME: MemberKey = MemberKey([1; 32]);
    /// Comes only at frame 200, where a test has them.
    const LATE: MemberKey = MemberKey([7; 32]);

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn at(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).expect("in range")
    }

    /// Somebody of ordinary size, near `x`.
    fn there(x: f64) -> Centres {
        Centres::of(at(x), ORDINARY).expect("cells")
    }

    /// Two things 1 km apart, and somebody beside the first.
    fn world() -> World {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        for (id, x) in [(1, 5.0), (2, 1_005.0)] {
            w.create(oid(id), None, ME, GENESIS).expect("made");
            w.insert(oid(id), Transform::at(at(x))).expect("placed");
        }
        w.set_member(ME, perm::EDIT);
        w.present.at.set_reach(Reach::NEAR, [], Frame(0));
        w.present_input(Frame(0), ME, there(5.0), true).expect("there");
        w
    }

    /// Whoever leaves a cell with something in it leaves a mark, whoever comes back finds it, and it goes when the cell wakes. The
    /// other cell, in which nobody was, has none. The marks and rows are in the root, and a part of the world has those of its
    /// cells and things.
    #[test]
    fn what_is_left_says_since_when_it_stands() {
        let mut w = world();
        let places = w.places();
        let [a, b] = [1, 2].map(|x| places.cell(oid(x)).expect("it lies somewhere"));
        assert!(w.time_runs(&w.presences(), &a) && !w.time_runs(&w.presences(), &b));
        assert_eq!(w.leave_cells(&w.presences()), [], "nobody left");

        let root = w.root_hash_anew(pe_seams::DomainId(0));
        let before = w.presences();
        w.set_frame(Frame(90));
        w.present_input(Frame(90), ME, there(1_005.0), true).expect("a jump");
        assert_eq!(w.leave_cells(&before), [a]);
        assert_eq!((w.cell_stands(&a), w.cell_stands(&b)), (Some(90), None));
        assert_eq!((w.stands_since(&[oid(1)]), w.stands_since(&[oid(2)])), (Some(90), None));
        assert!(w.time_runs(&w.presences(), &b), "somebody came where nobody ever was");
        assert_ne!(w.root_hash_anew(pe_seams::DomainId(0)), root);
        assert_eq!(w.gone_in(&[(a, false)]).len(), 1, "it lies in its cell");

        // Back again: until it is woken it stands.
        let before = w.presences();
        w.set_frame(Frame(200));
        w.present_input(Frame(200), ME, there(5.0), true).expect("a jump");
        assert_eq!(w.leave_cells(&before), [b]);
        assert!(!w.time_runs(&w.presences(), &a));

        // What ran there meanwhile has a row of its own, which goes with it.
        w.set_frame(Frame(150));
        w.stops(&[oid(1)], 150);
        assert_eq!((w.stands_since(&[oid(1)]), w.cell_stands(&a)), (Some(150), Some(90)));
        let mut here = Here::only_from(MAX_LEVEL + 1);
        here.set(a, Known { state: CellState::Whole { since: Frame(0) }, within: false });
        let mut part = w.part([oid(1)].into_iter().chain(w.gone_in(&[(a, false)]))).expect("a part");
        part.set_here(here);
        assert_eq!((part.stands_since(&[oid(1)]), part.cell_stands(&a)), (Some(150), Some(90)));
        assert_eq!((part.stop_of(oid(2)), part.cell_stands(&b)), (None, None));

        w.wake_cells([&a]);
        w.forget_stops([&oid(1)]);
        assert!(w.time_runs(&w.presences(), &a) && w.stands_since(&[oid(1)]).is_none());
    }

    /// (@chunks-reviewer, @world-model) A place that is on its way gets no mark, whoever leaves it, and though somebody whose part has ended gave what they guess of it: a mark on such a place says that it
    /// waits to be woken here, with all there is in it. One that is here gets it. Red with either of the two not asking whether it is here.
    #[test]
    fn a_place_on_its_way_gets_no_mark() {
        for is_here in [true, false] {
            let mut w = world();
            let a = w.places().cell(oid(1)).expect("it lies somewhere");
            let mut here = Here::only_from(MAX_LEVEL + 1);
            let state = if is_here { CellState::Whole { since: Frame(0) } } else { CellState::Coming };
            here.set(a, Known { state, within: false });
            w.set_here(here);
            let before = w.presences();
            w.set_frame(Frame(90));
            w.present_input(Frame(90), ME, there(1_005.0), true).expect("a jump");
            let mut ended = w.clone();
            assert_eq!(w.leave_cells(&before).contains(&a), is_here, "here {is_here}: left");
            assert_eq!(w.cell_stands(&a).is_some(), is_here, "here {is_here}: left");
            ended.stand_since_the_end(&[a], Frame(80));
            assert_eq!(ended.cell_stands(&a).is_some(), is_here, "here {is_here}: given by somebody who is gone");
        }
    }

    /// Somebody hears of all that comes into places where nobody is, however far away, but only since they are there themselves: a copy from before says nothing, nor does one
    /// of the next place, from which something may reach into the box. Red with whatever is here taken for sure, with only the box's own cells asked, and
    /// with only the entries of the map asked.
    #[test]
    fn an_old_copy_around_is_not_sure() {
        let mut w = world();
        w.set_member(LATE, perm::EDIT);
        w.set_frame(Frame(200));
        w.present_input(Frame(200), LATE, there(5.0), true).expect("they come");
        let in_middle = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 16.0, 16.0])).expect("in range");
        // Their range goes up to 96 m, and the ring around it up to 128 m.
        let [beside, beyond] = [110.0, 130.0].map(|x| in_middle(x).cell(ORDINARY).expect("a cell"));
        let map = |since: &[(CellKey, u64)]| {
            let mut here = Here::only_from(ORDINARY + 1);
            for (c, f) in since {
                here.set(*c, Known { state: CellState::Whole { since: Frame(*f) }, within: true });
            }
            here
        };
        let mut is = |since: &[(CellKey, u64)], x: f64| {
            w.set_here(map(since));
            w.has_surely_around(&LATE, in_middle(x), in_middle(x + 1.0))
        };
        assert!(!is(&[], 110.0), "it isn't here");
        assert!(!is(&[(beside, 199)], 110.0), "a copy from before");
        assert!(is(&[(beside, 200)], 110.0));
        assert!(is(&[(beside, 200), (beyond, 200)], 110.0), "the next one is 17 m away");
        assert!(!is(&[(beside, 200)], 126.0), "what lies in the next one may reach here");
        assert!(!is(&[(beside, 200), (beyond, 199)], 126.0), "a copy from before of that one");
        assert!(is(&[(beside, 200), (beyond, 200)], 126.0), "they would have heard of it");
        // The same where the next one has no entry of its own.
        let mut far = |x: f64| {
            w.set_here(map(&[(beside, 200)]).with_beyond([-100; 3], [100; 3], Frame(0)));
            w.has_surely_around(&LATE, in_middle(x), in_middle(x + 1.0))
        };
        assert!(far(110.0));
        assert!(!far(126.0) && !far(2_000.0), "it was empty before they came");
    }

    /// (@home-eng, @engine-architect) A place that nobody had is here without what is smaller in it, and nobody asks for more than the player's
    /// smallest level: that is enough to be sure of what stands there. It isn't where somebody else takes part in something smaller, for whatever this
    /// player isn't told of. Red with a look down to the smallest level there is: whoever came to new ground stayed a guess.
    #[test]
    fn what_is_smaller_than_a_player_takes_part_in_is_not_lacking() {
        const OTHER: MemberKey = MemberKey([9; 32]);
        let mut w = world();
        w.set_member(OTHER, perm::EDIT);
        w.set_frame(Frame(90));
        w.present_input(Frame(90), ME, Centres::of(at(5.0), SMALL).expect("a place"), true).expect("a jump");
        w.set_frame(Frame(200));
        let at = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 16.0, 16.0])).expect("in range");
        // One that begins, or stands in.
        let whole = |c: CellKey, here: &mut Here| {
            here.set(c, Known { state: CellState::Started { since: Frame(200) }, within: false });
        };
        let mut here = Here::only_from(ORDINARY + 1);
        whole(CellKey { level: ORDINARY, c: [0; 3] }, &mut here);
        for level in [ORDINARY - 1, SMALL] {
            let all = 1 << (ORDINARY - level);
            let cells = (0..all * all * all).map(|n| [n / all / all, n / all % all, n % all]);
            cells.for_each(|c| whole(CellKey { level, c }, &mut here));
        }
        w.set_here(here.clone());
        assert!(!w.here().around(at(16.0), at(17.0)).is_here(), "nothing smaller is here");
        assert!(w.has_surely_around(&ME, at(16.0), at(17.0)));
        // An old copy of something smaller changes nothing.
        let small = at(16.0).cell(ORDINARY - 3).expect("a cell");
        here.set(small, Known { state: CellState::Whole { since: Frame(1) }, within: true });
        w.set_here(here);
        assert!(w.has_surely_around(&ME, at(16.0), at(17.0)));
        // Somebody stands there who takes part in smaller things.
        let centres = Centres::of(at(16.0), ORDINARY - 3).expect("a place");
        w.present_input(Frame(200), OTHER, centres, true).expect("a jump");
        assert!(!w.has_surely_around(&ME, at(16.0), at(17.0)));
    }

    /// (@chunks-reviewer, @engine-architect) Somebody stands on new ground and takes part in small things, but only close by. What is small and lies
    /// further off, in nobody's ring, isn't lacking there, and an old copy of it that they kept is no reason for doubt. In somebody else's ring it is
    /// lacking, also if they aren't present there: they have what lies there. Red with the player's smallest level for every place, with the others'
    /// ranges alone, and with only the player's own ring.
    #[test]
    fn what_is_small_and_in_nobody_s_ring_is_not_lacking() {
        const OTHER: MemberKey = MemberKey([9; 32]);
        let mut w = world();
        w.set_member(OTHER, perm::EDIT);
        w.set_member(LATE, perm::EDIT);
        w.set_frame(Frame(200));
        let at = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 16.0, 16.0])).expect("in range");
        let stands = |x: f64, floor: i32| Centres::of(at(x), floor).expect("a place");
        w.present_input(Frame(200), LATE, stands(16.0, ORDINARY - 6), true).expect("they come");
        // All of their ring has begun, each place without what is smaller in it.
        let mut here = Here::only_from(ORDINARY + 1);
        for level in (ORDINARY - 6..=ORDINARY).rev() {
            let c = at(16.0).cell(level).expect("a cell").c;
            for n in 0..7 * 7 * 7 {
                let cell = CellKey { level, c: [c[0] + n / 49 - 3, c[1] + n / 7 % 7 - 3, c[2] + n % 7 - 3] };
                here.set(cell, Known { state: CellState::Started { since: Frame(200) }, within: false });
            }
        }
        w.set_here(here.clone());
        // 10 m away: places of 4 m are in their ring there, those of 2 m aren't.
        let (lo, hi) = (at(26.5), at(27.5));
        let small = at(27.0).cell(ORDINARY - 4).expect("a cell");
        assert!(!w.here().has(&small) && !w.here().around_from(lo, hi, small.level).is_here());
        assert!(w.has_surely_around(&LATE, lo, hi));
        here.set(small, Known { state: CellState::Whole { since: Frame(1) }, within: true });
        w.set_here(here);
        assert!(!w.is_sure_of(&LATE, &small) && w.has_surely_around(&LATE, lo, hi), "one that they kept");
        // What is no smaller than 8 m counts wherever it is: here only the place of 32 m around it has begun.
        assert!(!w.has_surely_around(&LATE, at(79.0), at(81.0)), "nobody's ring, but places of 16 m and 8 m");
        // Not to somebody so fast that they take part in none of those. It is the same spot, so no jump: a second one would come too soon.
        let mut fast = w.clone();
        fast.present_input(Frame(200), LATE, stands(16.0, ORDINARY), false).expect("the same spot");
        assert!(fast.has_surely_around(&LATE, at(79.0), at(81.0)));
        for (x, present) in [(32.5, false), (27.0, true), (1_000.0, false)] {
            let mut w = w.clone();
            w.present_input(Frame(200), OTHER, stands(x, small.level), true).expect("a jump");
            assert_eq!(w.presences().in_cell(&small).next().is_some(), present, "{x}");
            assert_eq!(w.has_surely_around(&LATE, lo, hi), x > 100.0, "somebody at {x}");
        }
    }

    /// What stops in a cell that nobody was ever in leaves the mark there, so that somebody who comes finds it to be woken. Where
    /// somebody is, it leaves none.
    #[test]
    fn what_stops_where_nobody_was_leaves_a_mark() {
        let mut w = world();
        let places = w.places();
        let [a, b] = [1, 2].map(|x| places.cell(oid(x)).expect("it lies somewhere"));
        w.set_frame(Frame(90));
        w.stops(&[oid(1), oid(2)], 91);
        assert_eq!((w.cell_stands(&a), w.cell_stands(&b)), (None, Some(91)));
        w.set_frame(Frame(120));
        w.present_input(Frame(120), ME, there(1_005.0), true).expect("a jump");
        assert_eq!(w.cells_to_wake(&w.presences(), Frame(120)), [b]);
    }

    /// A place that wakes: what has stood since before its first frame goes on there, its times moved by as long as it stood by
    /// its mark, not by the age of the copy. What stopped later waits for its own step.
    #[test]
    fn each_goes_on_from_its_own_step() {
        let mut w = world();
        w.create(oid(3), None, ME, GENESIS).expect("made");
        w.insert(oid(3), Transform::at(at(6.0))).expect("placed");
        for x in [1, 3] {
            let song = Playback { position: 0, anchor: 50, duration: 9_000_000, period: 0, playing: 1, _pad: 0 };
            w.insert(oid(x), song).expect("a song");
        }
        let before = w.presences();
        w.set_frame(Frame(90));
        w.present_input(Frame(90), ME, there(1_005.0), true).expect("a jump");
        let [cell] = w.leave_cells(&before)[..] else { panic!("one cell") };
        w.set_frame(Frame(140));
        let ids: BTreeSet<ObjectId> = [oid(1), oid(3)].into_iter().chain(w.gone_in(&[(cell, false)])).collect();
        w.stops(&[oid(3)], 2_500);
        let kept = w.part(ids.iter().copied()).expect("a part");

        w.set_frame(Frame(3_000));
        let mut here = Here::only_from(MAX_LEVEL + 1);
        here.set(cell, Known { state: CellState::Whole { since: Frame(2_000) }, within: false });
        let islands = [vec![oid(1)], vec![oid(3)]];
        let woken = w.woken(&kept, &ids, here, Frame(2_000), &islands).expect("the same registry");
        let anchor = |x| woken.world.store().get::<Playback>(oid(x)).expect("a song").anchor;
        assert_eq!((anchor(1), anchor(3)), (50 + 2_000 - 90, 50));
        let waits = crate::stood::Waits { step: 2_500, groups: vec![vec![oid(3)]], all: [oid(3)].into() };
        assert_eq!(woken.waits, [waits]);
        assert_eq!(woken.world.cell_stands(&cell), None);
        assert_eq!(woken.world.stands_since(&[oid(3)]), None);
        assert_eq!(woken.ids, [oid(1), oid(3)].into());
    }

    /// A folder has stood still for longer than the ball in it, and somebody's things were taken away in between. The two come and go
    /// together, so both go by the later step and stay, as they do from a file. With a ball that stood just as long, both go. Red
    /// with each by its own step.
    #[test]
    fn what_comes_along_is_judged_by_the_latest_step() {
        const SAM: MemberKey = MemberKey([2; 32]);
        let mut w = world();
        w.create(oid(3), None, SAM, GENESIS).expect("made");
        w.insert(oid(3), Transform::at(at(6.0))).expect("placed");
        w.insert(oid(3), Folder::default()).expect("a folder");
        w.create(oid(4), Some(oid(3)), SAM, GENESIS).expect("made");
        w.insert(oid(4), Transform::local([0.5, 0.0, 0.0])).expect("placed");
        w.insert(oid(4), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a ball");
        let before = w.presences();
        w.set_frame(Frame(90));
        w.present_input(Frame(90), ME, there(1_005.0), true).expect("a jump");
        let [cell] = w.leave_cells(&before)[..] else { panic!("one cell") };
        for (ball, stays) in [(90, false), (100, true)] {
            let mut w = w.clone();
            w.set_frame(Frame(140));
            let ids: BTreeSet<ObjectId> = [1, 3, 4].map(oid).into_iter().chain(w.gone_in(&[(cell, false)])).collect();
            w.stops(&[oid(4)], ball);
            let kept = w.part(ids.iter().copied()).expect("a part");
            Arc::make_mut(&mut w.cleared).insert(SAM, 95);
            w.set_frame(Frame(3_000));
            let mut here = Here::only_from(MAX_LEVEL + 1);
            here.set(cell, Known { state: CellState::Whole { since: Frame(2_000) }, within: false });
            let islands = [vec![oid(1)], vec![oid(4)]];
            let woken = w.woken(&kept, &ids, here, Frame(2_000), &islands).expect("the same registry");
            let there = [1, 3, 4].map(|x| woken.world.store().exists(oid(x)));
            assert_eq!(there, [true, stays, stays], "a ball that stood since {ball}");
        }
    }

    /// Whose scripts stand: whatever lies where nobody is, unless it moves on, since something that it touches lies where somebody is, or hangs on such a thing. What lies nowhere doesn't stand. In a lone
    /// world those that wait do. Red with what moves on asked by its cell alone, and with what lies nowhere taken for alone.
    #[test]
    fn whose_scripts_stand_still() {
        let mut w = world();
        for (id, below, x) in [(3, None, 6.0), (4, Some(oid(3)), 0.5), (5, None, 1_005.0)] {
            w.create(oid(id), below, ME, GENESIS).expect("made");
            let t = if below.is_some() { Transform::local([x, 0.0, 0.0]) } else { Transform::at(at(x)) };
            w.insert(oid(id), t).expect("placed");
        }
        w.create(oid(6), None, ME, GENESIS).expect("made");
        let all = [3, 4, 5, 6, 7].map(oid);
        assert_eq!(all.map(|x| w.standing(Vec::new()).stands(x)), [false, false, true, false, false]);
        w.set_frame(Frame(90));
        w.present_input(Frame(90), ME, there(1_005.0), true).expect("a jump");
        assert_eq!(all.map(|x| w.standing(Vec::new()).stands(x)), [true, true, false, false, false]);
        assert_eq!(all.map(|x| w.standing(vec![oid(3)]).stands(x)), [false; 5]);
        let lone = Standing::lone([oid(3)].into());
        assert_eq!(all.map(|x| lone.stands(x)), [true, false, false, false, false]);
    }
}
