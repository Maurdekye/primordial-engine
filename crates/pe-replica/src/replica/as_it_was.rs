//! (Regions, step R) What this machine has only as it was. It keeps cells beyond its player's range as they were when they came,
//! and nobody tells it what happens there. So a script takes something in them for the truth only if nobody else has been there
//! since: else it counts as not here, until the cell comes anew ([`pe_world::stage_part::Others`]).
//!
//! It goes by what everybody signed, as of the step that runs. So it goes back with the state, and it is what others go by who
//! say what a script did that can't run here ([`super::runs`]).

use std::sync::{Mutex, OnceLock};

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL};
use pe_seams::presence::{Extent, Presences, Range};
use pe_seams::statement::{Ends, Word};
use pe_seams::who_needs::Roll;
use pe_world::World;
use pe_world::here::{CellState, Here};

use super::telling::Near;
use super::*;

/// How long a stay is kept after its end, in frames: longer than what lies behind a player does at any rate. A copy from before that
/// is old.
const KEPT: u64 = 60 * 60 * 10;

/// The most cells one search is asked about.
const MOST: i128 = 4_096;

/// Up to so many cells of one level are looked at at once. Of more it is asked first whether anybody else was ever near them.
const FEW: i128 = 64;

/// Somebody was in these cells from the step of `from` on, up to that of `to`.
#[derive(Clone, Debug)]
struct Stay {
    at: Extent,
    from: Frame,
    to: Option<Frame>,
}

impl Stay {
    /// Whether some of it lies in the steps from `since` on up to before `until`.
    fn is_in(&self, (since, until): (Frame, Frame)) -> bool {
        self.from < until && self.to.is_none_or(|to| to > since)
    }
}

type Span = ([i128; 3], [i128; 3]);

/// Whether the cells of `a` are among those of `b` or next door.
fn meets(a: &Span, b: &Span) -> bool {
    (0..3).all(|i| b.0[i] - 1 <= a.1[i] && a.0[i] <= b.1[i] + 1)
}

/// How many stays a block has.
const BLOCK: usize = 64;

/// So many stays of one player that have ended, in order. Every state that knows of them has the same ones, so a block never changes.
#[derive(Debug)]
struct Block {
    all: Vec<Stay>,
    /// By level, from this one on: which cells they were in, all together. Worked out for the first search that comes by; `None` if they were
    /// everywhere.
    spans: OnceLock<Option<(i32, Vec<Span>)>>,
}

impl Block {
    fn from(&self) -> Frame {
        self.all[0].from
    }

    /// When the last of them ended.
    fn to(&self) -> Frame {
        self.all.last().and_then(|s| s.to).expect("only what has ended is in a block")
    }

    /// Whether any of them may have been near these cells of `level`.
    fn may_meet(&self, level: i32, cells: &Span) -> bool {
        let all = self.spans.get_or_init(|| {
            if self.all.iter().any(|s| s.at.is_everywhere()) {
                return None;
            }
            let of = |level| {
                let spans = self.all.iter().filter_map(|s| s.at.span(level));
                spans.reduce(|(a, b), (c, d)| {
                    (std::array::from_fn(|i| a[i].min(c[i])), std::array::from_fn(|i| b[i].max(d[i])))
                })
            };
            // Whoever is in a cell of a level is in one of each larger level too.
            let floor = (MIN_LEVEL..=MAX_LEVEL).find(|l| of(*l).is_some()).unwrap_or(MAX_LEVEL);
            Some((floor, (floor..=MAX_LEVEL).filter_map(of).collect()))
        });
        let Some((floor, all)) = all else { return true };
        let at = usize::try_from(level - floor).ok().and_then(|l| all.get(l));
        at.is_some_and(|s| meets(cells, s))
    }
}

/// Where one player was, in order; none of it overlaps.
#[derive(Clone, Debug)]
struct Way {
    who: MemberKey,
    blocks: Arc<Vec<Arc<Block>>>,
    /// What came after the blocks: at most [`BLOCK`]. Empty only if there are no blocks either.
    last: Arc<Vec<Stay>>,
}

impl Way {
    fn begin(who: MemberKey, at: Extent, from: Frame) -> Way {
        Way { who, blocks: Arc::default(), last: Arc::new(vec![Stay { at, from, to: None }]) }
    }

    fn open(&self) -> Option<&Stay> {
        self.last.last().filter(|s| s.to.is_none())
    }

    /// At the start of `at` they are in `now`. Whatever was noted of `at` and later is void.
    fn follow(&mut self, now: Option<&Range>, at: Frame) {
        while self.last.last().is_some_and(|s| s.from >= at) {
            let n = self.last.partition_point(|s| s.from < at);
            Arc::make_mut(&mut self.last).truncate(n);
            if n == 0
                && let Some(block) = Arc::make_mut(&mut self.blocks).pop()
            {
                self.last = Arc::new(block.all.clone());
            }
        }
        // Only the last one can reach up to `at`: none of them overlap.
        if let Some(s) = self.last.last().filter(|s| s.to.is_none_or(|to| to >= at)) {
            let to = (!now.is_some_and(|r| r.is_of(&s.at))).then_some(at);
            if s.to != to
                && let Some(s) = Arc::make_mut(&mut self.last).last_mut()
            {
                s.to = to;
            }
        }
        if let Some(r) = now.filter(|_| self.open().is_none()) {
            if self.last.len() >= BLOCK {
                let all = std::mem::take(&mut self.last);
                let all = Arc::try_unwrap(all).unwrap_or_else(|all| all.to_vec());
                Arc::make_mut(&mut self.blocks).push(Arc::new(Block { all, spans: OnceLock::new() }));
            }
            Arc::make_mut(&mut self.last).push(Stay { at: r.extent(), from: at, to: None });
        }
    }

    /// When the last of those ended that ended before `old`. Those whose whole block did are let go of.
    fn forget(&mut self, old: Frame) -> Option<Frame> {
        let ended = |s: &Stay| s.to.is_some_and(|to| to < old);
        let last_of = |all: &[Stay]| all[..all.partition_point(ended)].last().and_then(|s| s.to);
        let gone = self.blocks.partition_point(|b| b.to() < old);
        let mut until = gone.checked_sub(1).map(|i| self.blocks[i].to());
        if gone > 0 {
            Arc::make_mut(&mut self.blocks).drain(..gone);
        }
        until = last_of(self.blocks.first().map_or(&self.last[..], |b| &b.all[..])).or(until);
        if self.blocks.is_empty() && self.last.last().is_some_and(ended) {
            self.last = Arc::default();
        }
        until
    }

    /// Whether they were in these cells of `level` in any of these steps, or, with `beside`, next to them.
    fn was(&self, level: i32, cells: &Span, during: (Frame, Frame), beside: bool) -> bool {
        let among = |b: &Span| (0..3).all(|i| b.0[i] <= cells.1[i] && cells.0[i] <= b.1[i]);
        let is = |there: Span| if beside { meets(cells, &there) } else { among(&there) };
        let there = |s: &Stay| s.is_in(during) && (s.at.is_everywhere() || s.at.span(level).is_some_and(is));
        let first = self.blocks.partition_point(|b| b.to() <= during.0);
        let mut blocks = self.blocks[first..].iter().take_while(|b| b.from() < during.1);
        self.last.iter().rev().any(there) || blocks.any(|b| b.may_meet(level, cells) && b.all.iter().any(there))
    }
}

/// Who was where, up to some frame. Each state has its own, and while somebody walks they all differ: so they share what they have in common,
/// and a copy costs next to nothing.
#[derive(Clone, Debug, Default)]
pub(super) struct Stays {
    /// One for each player who was anywhere.
    ways: Vec<Way>,
    /// Those that ended before are forgotten. What is still here of them says nothing any more.
    known_from: Frame,
}

impl Stays {
    /// At the start of `at` they are as `now` says. Whatever was noted of `at` and later is void.
    pub(super) fn follow(&mut self, now: &Presences, at: Frame) {
        for way in &mut self.ways {
            way.follow(now.range(&way.who), at);
        }
        for (who, range) in now.ranges() {
            if !self.ways.iter().any(|w| w.who == *who) {
                self.ways.push(Way::begin(*who, range.extent(), at));
            }
        }
        let old = Frame(at.0.saturating_sub(KEPT));
        let until = self.ways.iter_mut().filter_map(|w| w.forget(old)).max();
        self.known_from = self.known_from.max(until.unwrap_or_default());
        self.ways.retain(|w| !w.last.is_empty());
    }

    /// Whether `now` says anything else than what was last noted.
    pub(super) fn is_new(&self, now: &Presences) -> bool {
        let on = self.ways.iter().filter_map(|w| Some((w.who, w.open()?)));
        on.clone().count() != now.ranges().count()
            || on.into_iter().any(|(who, s)| !now.range(&who).is_some_and(|r| r.is_of(&s.at)))
    }

    /// Whether somebody else than `me` may have changed something in `cell` in the steps from `since` on up to before `until`: they were
    /// in it or next door.
    #[cfg(test)]
    fn came(&self, cell: &CellKey, me: &MemberKey, during: (Frame, Frame)) -> bool {
        let others = || self.ways.iter().filter(|w| w.who != *me);
        during.0 < during.1
            && (during.0 < self.known_from || others().any(|w| w.was(cell.level, &(cell.c, cell.c), during, true)))
    }

    /// Whether somebody else than `me` was in `cell` itself, or with `beside` next to it, in any step before `until`, for each of them from the one on that `from` says.
    fn were(
        &self,
        cell: &CellKey,
        me: &MemberKey,
        from: &dyn Fn(&MemberKey) -> Frame,
        until: Frame,
        beside: bool,
    ) -> bool {
        let others = self.ways.iter().filter(|w| w.who != *me).map(|w| (w, (from(&w.who), until)));
        others
            .into_iter()
            .any(|(w, during)| during.0 < during.1 && w.was(cell.level, &(cell.c, cell.c), during, beside))
    }

    /// Whether `who` was in `cell` in a step from `from` on.
    fn was_there(&self, who: &MemberKey, cell: &CellKey, from: Frame) -> bool {
        let during = (from, Frame(u64::MAX));
        self.ways.iter().any(|w| w.who == *who && w.was(cell.level, &(cell.c, cell.c), during, false))
    }

    /// The last steps without a break in which `who` was in `cell`: from which on, and from which on no longer.
    fn last_in(&self, who: &MemberKey, cell: &CellKey) -> Option<(Frame, Frame)> {
        let way = self.ways.iter().find(|w| w.who == *who)?;
        let had = |s: &Stay| {
            let among = |(lo, hi): Span| (0..3).all(|i| (lo[i]..=hi[i]).contains(&cell.c[i]));
            s.at.is_everywhere() || s.at.span(cell.level).is_some_and(among)
        };
        let mut out: Option<(Frame, Frame)> = None;
        for s in way.last.iter().rev().chain(way.blocks.iter().rev().flat_map(|b| b.all.iter().rev())) {
            match &mut out {
                None if had(s) => out = Some((s.from, s.to.unwrap_or(Frame(u64::MAX)))),
                Some(on) if had(s) && s.to == Some(on.0) => on.0 = s.from,
                Some(_) => break,
                None => {}
            }
        }
        out
    }

    /// Whether somebody else than `me` was near these cells at any time.
    fn ever(&self, level: i32, lo: &CellKey, hi: &CellKey, me: &MemberKey) -> bool {
        let others = || self.ways.iter().filter(|w| w.who != *me);
        self.known_from > Frame(0) || others().any(|w| w.was(level, &(lo.c, hi.c), (Frame(0), Frame(u64::MAX)), true))
    }

    #[cfg(test)]
    fn count(&self) -> usize {
        self.ways.iter().map(|w| w.last.len() + w.blocks.iter().map(|b| b.all.len()).sum::<usize>()).sum()
    }
}

/// For the scripts of the step of `f`.
pub(super) struct AsItWas {
    pub(super) near: Near,
    pub(super) roll: Roll,
    /// This machine's player.
    pub(super) me: (MemberKey, usize),
    pub(super) here: Here,
    pub(super) f: Frame,
    /// Whatever is right only as of a frame before this one was old when this machine began ([`World::hold_all`]).
    pub(super) begun: Option<Frame>,
    /// Everything is right as of this frame ([`World::all_right_as_of`]).
    all_right: Frame,
    /// What came near as a copy, and what others told ([`World::come_near`], [`World::have_come`]).
    came_near: Arc<BTreeMap<ObjectId, Frame>>,
    /// Where the parts of those who are gone end, and up to where this machine has each one's word.
    ends: Ends,
    words: Arc<BTreeMap<MemberKey, Frame>>,
    told: Arc<BTreeSet<ObjectId>>,
    /// Which cells are old, of those asked about in this step: many scripts search the same ones, and each has to be held against all
    /// stays of the last minutes.
    old: Mutex<BTreeMap<CellKey, bool>>,
}

impl AsItWas {
    pub(super) fn new(near: Near, roll: Roll, me: (MemberKey, usize), here: Here, f: Frame) -> AsItWas {
        AsItWas {
            near,
            roll,
            me,
            here,
            f,
            begun: None,
            all_right: Frame(0),
            came_near: Arc::default(),
            ends: Ends::default(),
            words: Arc::default(),
            told: Arc::default(),
            old: Mutex::default(),
        }
    }

    fn of_all(self, w: &World) -> AsItWas {
        let (came_near, told) = w.near_and_told();
        let (ends, words) = (w.holds_all().map(|_| w.ends()).unwrap_or_default(), w.all_words());
        AsItWas { begun: w.holds_all(), all_right: w.is_all_right_as_of(), came_near, told, ends, words, ..self }
    }

    /// Whether the copy of `cell`, if one is here, is from before somebody else was there and this machine wasn't told.
    fn is_old(&self, cell: &CellKey) -> bool {
        let mut old = self.old.lock().unwrap_or_else(|e| e.into_inner());
        *old.entry(*cell).or_insert_with(|| self.find_old(cell))
    }

    fn find_old(&self, cell: &CellKey) -> bool {
        // Of a machine that has all of the domain nothing is missing: what has no frame isn't known to be right.
        let unknown = || self.begun.is_some() && self.here.all_from().is_some_and(|from| cell.level < from);
        let Some(known) = self.here.known(cell) else { return unknown() };
        let (CellState::Whole { since } | CellState::Started { since }) = known.state else { return unknown() };
        let present = &self.near.present;
        let itself = since;
        let since = since.max(self.all_right);
        if self.begun.is_some_and(|at| since < at) {
            return true;
        }
        // Of what each of them did it goes by their own word. "All right as of" is the least of those who are anywhere now, so it says nothing of somebody whose part has
        // ended and who still owes one (@physics-2, @engine-architect): what they were in since their last word stays old until it is in, and nothing else does.
        // Of whoever is gone nobody ever says more than what somebody has: once this machine has as much of the place, nothing they did there after that counts.
        let from = |who: &MemberKey| {
            let had = self.words.get(who).copied().unwrap_or_default().max(itself);
            self.ends.over(who, cell, had).map_or(had, |f| f.max(had))
        };
        let told_from = present.present(&self.me.0, cell).into_iter().chain(present.linked(&self.me.0, cell)).min();
        let until = told_from.unwrap_or(self.f).min(self.f);
        // What comes from next door into a place where nobody is, this machine was told of as soon as its player was anywhere.
        let told = present.range(&self.me.0).map_or(until, |r| r.told_since().min(until));
        let stays = &self.near.stays;
        since < until && since < stays.known_from
            || stays.were(cell, &self.me.0, &from, until, false)
            || stays.were(cell, &self.me.0, &from, told, true)
    }

    /// As of which frame `cell` is right here; `None` if it is from before this machine began.
    fn right_as_of(&self, cell: &CellKey) -> Option<Frame> {
        let (CellState::Whole { since } | CellState::Started { since }) = self.here.known(cell)?.state else {
            return None;
        };
        let since = since.max(self.all_right);
        self.begun.is_none_or(|at| since >= at).then_some(since)
    }

    /// Whether `id`, which lies near this player in `cell`, where others are and they aren't, or which is old, is right all the same: they were near it already when it was right,
    /// and have been told of all that became of it since.
    fn is_right_beside(&self, id: ObjectId, cell: &CellKey) -> bool {
        let right = self.right_as_of(cell).max(self.near.right_as_of(id));
        right.is_some_and(|f| self.near.is_near(id, &self.roll, self.me.1, f))
    }
}

impl pe_world::stage_part::Others for AsItWas {
    fn thing(&self, id: ObjectId) -> bool {
        if self.told.contains(&id) {
            return false;
        }
        if self.came_near.contains_key(&id) {
            return true;
        }
        let Some(who) = self.near.works_out(id, &self.roll) else { return false };
        let Some(cell) = self.near.places.cell(id) else { return false };
        if !who.has(self.me.1) {
            // Where nobody is this machine was told how it is, but not where it gets to if something takes it along.
            return !who.is_empty() || self.near.runs_alone(id) || self.is_old(&cell);
        }
        let present = &self.near.present;
        // A place that this machine's player has just come to is as old as it was, until its state of a frame since then is here. But what they brought along they
        // have worked out all the while. Beside their places, what only comes near is told with its state, and what rests there isn't.
        let others = || !present.has(&self.me.0, &cell) && present.in_cell(&cell).next().is_some();
        (others() || self.is_old(&cell)) && !self.is_right_beside(id, &cell)
    }

    fn followed_since(&self, id: ObjectId, at: Frame) -> bool {
        // What stands where nobody is wasn't worked out here: this machine was told of it, and its row says as of when.
        self.near.is_near(id, &self.roll, self.me.1, at) && !self.thing(id)
    }

    fn place(&self, cell: &CellKey) -> bool {
        self.is_old(cell)
    }

    fn runs_elsewhere(&self, id: ObjectId) -> bool {
        // Also in and beside this player's own places, as long as it isn't known to be right: it would be stepped from a state that may have gone long ago, and
        // what runs into it would be certain.
        self.thing(id)
    }

    fn around(&self, centre: Pos, radius: f32) -> bool {
        let Some(from) = self.here.all_from() else { return false };
        let to = |d: f64| centre.checked_add(Offset([d; 3])).unwrap_or(centre);
        let (lo, hi) = (to(-f64::from(radius)), to(f64::from(radius)));
        let floor = self.near.present.range(&self.me.0).map_or(from, Range::floor);
        (floor..from).any(|level| {
            let (Some(a), Some(b)) = (lo.cell(level), hi.cell(level)) else { return false };
            let many: i128 = (0..3).map(|i| b.c[i] - a.c[i] + 1).product();
            if many > FEW && !self.near.stays.ever(level, &a, &b, &self.me.0) {
                return false;
            }
            if many > MOST {
                return true;
            }
            let on = |i: usize| a.c[i]..=b.c[i];
            on(0)
                .flat_map(|x| on(1).flat_map(move |y| on(2).map(move |z| [x, y, z])))
                .any(|c| self.is_old(&CellKey { level, c }))
        })
    }
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// What is here only as it was, for the step of `f`; `None` in a world without ranges, and before anybody is told anything.
    pub(super) fn as_it_was(&self, f: Frame) -> Option<Arc<dyn pe_world::stage_part::Others>> {
        let world = self.world.pe_world().filter(|w| self.telling.on() && w.has_ranges())?;
        let me = self.telling.me.and_then(|me| Some((me, self.telling.roll.place(&me)?)))?;
        let near = self.telling.near(f)?.clone();
        let is = AsItWas::new(near, self.telling.roll.clone(), me, world.here().clone(), f);
        Some(Arc::new(is.of_all(world)))
    }

    /// The step of `f` begins: from here on the world knows what of it is only a copy ([`World::is_old`]).
    pub(super) fn ask_what_is_old(&mut self, f: Frame) {
        let new = self.world.pe_world_mut().map(|w| w.note_the_gone(f)).unwrap_or_default();
        self.want_what_is_left(&new, f);
        let others = self.as_it_was(f);
        if let Some(w) = self.world.pe_world_mut() {
            w.set_others(others);
            let changed: Vec<(ObjectId, crate::world::Change)> =
                w.make_nonsense().into_iter().map(|x| (x, crate::world::Change::Teleported)).collect();
            if !changed.is_empty() {
                let done = self.reconcile(f, &changed);
                self.reconciled(f, false, done);
            }
        }
    }

    /// It is known now how new anybody's word of those who are gone is. Where this machine has less, the newest is wanted, though nobody goes there: whoever has it may not know that this
    /// one lacks it.
    fn want_what_is_left(&mut self, new: &[(MemberKey, Frame)], f: Frame) {
        if new.is_empty() {
            return;
        }
        let (ends, near) = (self.ends_now(), self.telling.near(f).cloned());
        let Some((w, near)) = self.world.part_world_mut().zip(near) else { return };
        for (who, begun) in new {
            let Some(word) = ends.word(who, *begun) else { continue };
            let had = w.has_word_of(who).unwrap_or_default();
            let there = |c: &CellKey| near.stays.was_there(who, c, had.next());
            let itself = |c: &CellKey| match w.here().known(c).map(|k| k.state) {
                Some(CellState::Whole { since } | CellState::Started { since }) => since.max(had),
                _ => had,
            };
            let lacks = |c: &CellKey| there(c) && itself(c) < word.of(c);
            let mut cells: BTreeSet<CellKey> = w.cells_held(&there, &lacks).into_iter().collect();
            cells.extend(word.places.iter().map(|(c, _)| *c).filter(lacks));
            for c in cells {
                w.want_newest_in([c], word.of(&c));
            }
        }
    }

    fn ends_now(&self) -> Ends {
        self.world.pe_world().map(|w| w.ends()).unwrap_or_default()
    }

    /// How new what this machine has of the places of `who` is, who is gone: said with the end of their part ([`Word`]). Where somebody else is still there it doesn't matter.
    pub(super) fn has_of(&self, who: &MemberKey) -> Word {
        let Some(w) = self.world.part_world().filter(|w| w.holds_all().is_some()) else { return Word::default() };
        let all = w.has_word_of(who).unwrap_or_default();
        let from = w.holds_all().unwrap_or_default();
        let near = self.telling.near.last_key_value().map(|(_, n)| n);
        let Some((me, near)) = self.telling.me.zip(near) else { return Word { from, ..Word::new(all, []) } };
        let stays = &near.stays;
        // What they were in since then, and nobody else is in now.
        let there = |c: &CellKey| stays.was_there(who, c, all.next());
        let left = |c: &CellKey| there(c) && near.present.in_cell(c).all(|(m, _)| m == *who);
        let mut cells: BTreeSet<CellKey> = w.cells_held(&there, &left).into_iter().collect();
        // Also what this machine knows to be empty by now.
        let itself = |c: &CellKey| match w.here().known(c).map(|k| k.state) {
            Some(CellState::Whole { since } | CellState::Started { since }) => since,
            _ => Frame(0),
        };
        cells.extend(w.here().entries().map(|(c, _)| c).filter(|c| itself(c) > all && left(c)));
        let open = w.open();
        let right = |c: CellKey| {
            // Where this machine's player was themselves, it was right up to when they went, if it was as they came.
            let own = stays
                .last_in(&me, &c)
                .filter(|(from, _)| itself(&c) >= *from || !stays.were(&c, &me, &|_| itself(&c), *from, false));
            let until = own.map_or(Frame(0), |(_, to)| to.min(self.frame));
            (c, itself(&c).max(until))
        };
        Word { from, ..Word::new(all, cells.into_iter().filter(|c| !open.cells.contains_key(c)).map(right)) }
    }

    /// This machine has the whole domain from here on, as of this frame, and nothing of it ever goes.
    pub fn hold_everything(&mut self) {
        let part = self.become_a_part();
        let f = self.frame;
        if let Some(w) = self.world.pe_world_mut().filter(|w| w.has_ranges() && w.holds_all().is_none()) {
            w.hold_all(f);
        }
        self.ring.ask(self.frame);
        if part || self.ring.get(self.frame).is_none() {
            self.keyframe(self.frame);
        }
    }

    /// These are a guess from this frame on. For tests alone.
    #[doc(hidden)]
    pub fn guess(&mut self, things: impl IntoIterator<Item = ObjectId>) {
        let f = self.frame;
        if let Some(w) = self.world.pe_world_mut() {
            w.mark_open(things, f);
        }
    }

    /// [`World::talk_nonsense`].
    #[doc(hidden)]
    pub fn talk_nonsense(&mut self, seed: u64) {
        if let Some(w) = self.world.pe_world_mut() {
            w.talk_nonsense(seed);
        }
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::presence::{Centres, ORDINARY, Reach};

    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);

    /// Somebody was in a cell and has left it: what is from before they left is old, what came after isn't. After going back to before
    /// they came nothing is. Red if only who is there now counts, and if what was noted of a later frame stays.
    #[test]
    fn whoever_was_there_since_counts_though_they_left() {
        let mut p = Presences::default();
        p.set_reach(Reach::Cells(1), [], Frame(0));
        let mut stays = Stays::default();
        let cell = |x| CellKey { level: ORDINARY, c: [x, 0, 0] };
        let mut stands = |p: &mut Presences, who, x: f64, f: u64| {
            let at = Pos::ORIGIN.checked_add(Offset([x * 32.0 + 16.0, 1.0, 1.0])).expect("in range");
            p.sign(who, Centres::of(at, ORDINARY).expect("a place"), true, Frame(f), 60).expect("signed");
            if stays.is_new(p) {
                stays.follow(p, Frame(f));
            }
            stays.clone()
        };
        stands(&mut p, ME, 0.0, 10);
        let before = stands(&mut p, B, 20.0, 300);
        let after = stands(&mut p, B, 90.0, 900);
        let old = |s: &Stays, x, since| s.came(&cell(x), &ME, (Frame(since), Frame(950)));
        assert!(old(&after, 20, 500) && old(&after, 21, 100) && old(&after, 22, 899), "there, in range, next door");
        assert!(!old(&after, 20, 900) && !old(&after, 23, 500) && !old(&after, 0, 100));
        assert!(
            after.came(&cell(20), &ME, (Frame(100), Frame(301)))
                && !after.came(&cell(20), &ME, (Frame(100), Frame(300)))
        );
        // Back to frame 250, when B hadn't come.
        let mut back = before;
        let mut then = Presences::default();
        then.set_reach(Reach::Cells(1), [], Frame(0));
        then.sign(ME, Centres::of(Pos::ORIGIN, ORDINARY).expect("a place"), true, Frame(10), 60).expect("signed");
        back.follow(&then, Frame(250));
        assert!(!old(&back, 20, 100));
    }

    /// The same as a plain list of them all, that is copied and searched as a whole.
    #[derive(Clone, Default)]
    struct Plain {
        all: Vec<(MemberKey, Stay)>,
        known_from: Frame,
    }

    impl Plain {
        fn follow(&mut self, now: &Presences, at: Frame) {
            self.all.retain(|(_, s)| s.from < at);
            for (who, s) in &mut self.all {
                if s.to.is_none_or(|to| to >= at) {
                    s.to = (!now.range(who).is_some_and(|r| r.is_of(&s.at))).then_some(at);
                }
            }
            for (who, range) in now.ranges() {
                if !self.all.iter().any(|(w, s)| s.to.is_none() && w == who) {
                    self.all.push((*who, Stay { at: range.extent(), from: at, to: None }));
                }
            }
            let old = Frame(at.0.saturating_sub(KEPT));
            let known_from = &mut self.known_from;
            self.all.retain(|(_, s)| match s.to {
                Some(to) if to < old => {
                    *known_from = to.max(*known_from);
                    false
                }
                _ => true,
            });
        }

        fn is_new(&self, now: &Presences) -> bool {
            let on = self.all.iter().filter(|(_, s)| s.to.is_none());
            on.clone().count() != now.ranges().count()
                || !on.clone().all(|(w, s)| now.range(w).is_some_and(|r| r.is_of(&s.at)))
        }

        fn came(&self, cell: &CellKey, me: &MemberKey, (since, until): (Frame, Frame)) -> bool {
            let there = |s: &Stay| {
                let next_door = |(lo, hi): Span| (0..3).all(|a| (lo[a] - 1..=hi[a] + 1).contains(&cell.c[a]));
                s.at.is_everywhere() || s.at.span(cell.level).is_some_and(next_door)
            };
            let during = |s: &Stay| s.from < until && s.to.is_none_or(|to| to > since);
            since < until && (since < self.known_from || self.all.iter().any(|(w, s)| w != me && during(s) && there(s)))
        }

        fn ever(&self, level: i32, lo: &CellKey, hi: &CellKey, me: &MemberKey) -> bool {
            let there = |s: &Stay| {
                let near = |(a, b): Span| (0..3).all(|i| a[i] - 1 <= hi.c[i] && lo.c[i] <= b[i] + 1);
                s.at.is_everywhere() || s.at.span(level).is_some_and(near)
            };
            self.known_from > Frame(0) || self.all.iter().any(|(w, s)| w != me && there(s))
        }
    }

    fn random(seed: &mut u64, below: u64) -> u64 {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (*seed >> 33) % below
    }

    /// What somebody did in a cell this machine wasn't told of. What came from there into the next one, where nobody is, it was, from when its player was anywhere on. Red
    /// with the next one as old as the first.
    #[test]
    fn next_door_is_old_only_from_before_anybody_was_told() {
        let mut p = Presences::default();
        p.set_reach(Reach::Cells(1), [], Frame(0));
        let mut stays = Stays::default();
        for (who, x, f) in [(B, 20.0, 5), (ME, 0.0, 100)] {
            let at = Pos::ORIGIN.checked_add(Offset([x * 32.0 + 16.0, 1.0, 1.0])).expect("in range");
            p.sign(who, Centres::of(at, ORDINARY).expect("a place"), true, Frame(f), 60).expect("signed");
            stays.follow(&p, Frame(f));
        }
        let is_old = |x: i128, since: u64| {
            let cell = CellKey { level: ORDINARY, c: [x, 0, 0] };
            let mut here = Here::only_from(ORDINARY + 4);
            here.set(cell, pe_world::here::Known { state: CellState::Whole { since: Frame(since) }, within: false });
            let mut near = Near::default();
            (near.present, near.stays) = (p.clone(), Arc::new(stays.clone()));
            AsItWas::new(near, Roll::default(), (ME, 0), here, Frame(900)).is_old(&cell)
        };
        assert_eq!([(21, 200), (22, 200), (22, 99), (23, 99)].map(|(x, f)| is_old(x, f)), [true, false, true, false]);
    }

    /// Four walk about, stand, jump, leave and come again, and time goes back now and then, a little or far: whatever is asked, in any state that
    /// is still kept, the answer is that of a plain list. Red if a block isn't opened again when time goes back into it, if one is skipped that
    /// reaches into the time asked about, and if what is forgotten no longer counts as unknown.
    #[test]
    fn it_answers_like_a_plain_list() {
        let (mut unknown, mut there, mut not) = (0, 0, 0);
        for mut seed in 1..=6u64 {
            let rnd = &mut seed;
            let mut now = Presences::default();
            // In every other world everybody was everywhere at first.
            if random(rnd, 2) == 0 {
                now.set_reach(Reach::Cells(1), [MemberKey([1; 32]), B], Frame(0));
            } else {
                now.set_reach(Reach::Cells(1), [], Frame(0));
            }
            let mut at = [0i64; 4];
            let mut kept: Vec<(Frame, Presences, Stays, Plain)> = Vec::new();
            let (mut stays, mut plain, mut f) = (Stays::default(), Plain::default(), 1u64);
            for step in 0..2_400 {
                f += 1 + random(rnd, 80);
                if random(rnd, 60) == 0 && !kept.is_empty() {
                    // Mostly a few states back, sometimes hundreds.
                    let far = if random(rnd, 8) == 0 { kept.len() as u64 } else { 6.min(kept.len() as u64) };
                    kept.truncate(kept.len() - random(rnd, far) as usize);
                    let last = kept.last().expect("one is left").clone();
                    // Going back needs none of the state gone back to: what was noted later is void.
                    if random(rnd, 2) == 0 {
                        (stays, plain) = (last.2, last.3);
                    }
                    (now, f) = (last.1, last.0.0 + 1);
                }
                let k = random(rnd, 4) as usize;
                let who = MemberKey([k as u8 + 1; 32]);
                match random(rnd, 40) {
                    0 => now.leave(&who),
                    1 => at[k] = random(rnd, 60) as i64 - 30,
                    2..10 => {}
                    _ => at[k] += random(rnd, 3) as i64 - 1,
                }
                let to = Offset([at[k] as f64 * 32.0 + 16.0, 1.0, 1.0]);
                let centres = Centres::of(Pos::ORIGIN.checked_add(to).expect("in range"), ORDINARY).expect("a place");
                if now.known(&who) || random(rnd, 4) == 0 {
                    // Too soon for another jump: they stay where they are.
                    let _ = now.sign(who, centres, true, Frame(f), 60);
                }
                assert_eq!(stays.is_new(&now), plain.is_new(&now));
                if plain.is_new(&now) || random(rnd, 10) == 0 {
                    stays.follow(&now, Frame(f));
                    plain.follow(&now, Frame(f));
                }
                assert_eq!((stays.known_from, stays.is_new(&now)), (plain.known_from, false));
                kept.push((Frame(f), now.clone(), stays.clone(), plain.clone()));
                if kept.len() > 400 {
                    kept.remove(0);
                }
                for _ in 0..if step % 100 == 0 { 60 } else { 1 } {
                    let (_, _, stays, plain) = &kept[random(rnd, kept.len() as u64) as usize];
                    let level = ORDINARY - 1 + random(rnd, 5) as i32;
                    let mut x = || random(rnd, 80) as i128 - 40;
                    let cell = CellKey { level, c: [x(), 0, 0] };
                    let hi = CellKey { level, c: [cell.c[0] + x().abs() / 4, 0, 0] };
                    let me = MemberKey([random(rnd, 4) as u8 + 1; 32]);
                    let since = f.saturating_sub(random(rnd, 40_000));
                    let during = (Frame(since), Frame(since + random(rnd, 3_000)));
                    let is = plain.came(&cell, &me, during);
                    assert_eq!(stays.came(&cell, &me, during), is, "{cell:?} {during:?}");
                    assert_eq!(stays.ever(level, &cell, &hi, &me), plain.ever(level, &cell, &hi, &me));
                    match is {
                        true if during.0 < plain.known_from => unknown += 1,
                        true => there += 1,
                        false => not += 1,
                    }
                }
            }
            assert!(stays.ways.iter().any(|w| !w.blocks.is_empty()));
        }
        assert!(unknown > 100 && there > 100 && not > 100, "{unknown} {there} {not}");
    }

    /// Somebody walks for eleven minutes, and each state has its own list: what they share is there once, so all of them together have no more
    /// than a few entries each. Red if a state copies them all.
    #[test]
    fn states_share_what_they_know_of_a_walk() {
        let mut p = Presences::default();
        p.set_reach(Reach::Cells(2), [], Frame(0));
        let (mut stays, mut states) = (Arc::new(Stays::default()), Vec::new());
        for i in 0..11 * 60 * 4u64 {
            // Every quarter of a second a metre on.
            let at = Pos::ORIGIN.checked_add(Offset([i as f64 + 0.5, 1.0, 1.0])).expect("in range");
            let centres = Centres::of(at, ORDINARY - 5).expect("a place");
            p.sign(B, centres, false, Frame(i * 15), 60).expect("signed");
            Arc::make_mut(&mut stays).follow(&p, Frame(i * 15));
            states.push(Arc::clone(&stays));
        }
        let way = &stays.ways[0];
        assert!(stays.count() >= 2_400 && stays.count() <= 2_400 + 2 * BLOCK && way.blocks.len() >= 36);
        let (mut blocks, mut lists, mut ends) = (BTreeSet::new(), BTreeSet::new(), BTreeMap::new());
        for w in states.iter().flat_map(|s| &s.ways) {
            blocks.extend(w.blocks.iter().map(Arc::as_ptr));
            lists.insert(Arc::as_ptr(&w.blocks));
            ends.insert(Arc::as_ptr(&w.last), w.last.len());
        }
        let ends: usize = ends.values().sum();
        assert!(blocks.len() <= states.len() / BLOCK + 1, "{} blocks", blocks.len());
        assert!(lists.len() <= 2 * blocks.len() + 1, "{} lists of them", lists.len());
        assert!(ends <= states.len() * (BLOCK + 1) / 2 + BLOCK, "{ends} beside them");
    }

    /// Four others walk about for ten minutes, and scripts on `n` objects around this player search 5 m around themselves in every
    /// step: the time that takes for a step, in milliseconds. Every search gives what it gives when nothing is remembered.
    fn searches(n: u32, steps: u32) -> f64 {
        use pe_world::here::Known;
        let mut p = Presences::default();
        p.set_reach(Reach::Cells(1), [], Frame(0));
        let mut stays = Stays::default();
        let (mut at, end) = ([[0.0f64; 2]; 5], 60 * 600);
        for f in (0..end).step_by(60) {
            for (k, at) in at.iter_mut().enumerate() {
                let turn = f as f64 / 1_500.0 + k as f64 * 1.3;
                if k > 0 {
                    *at = [at[0] + 5.0 * turn.cos(), at[1] + 5.0 * turn.sin()];
                }
                let to = Offset([at[0] + 0.5, 1.0, at[1] + 0.5]);
                let centres = Centres::of(Pos::ORIGIN.checked_add(to).expect("in range"), ORDINARY).expect("a place");
                p.sign(MemberKey([k as u8 + 1; 32]), centres, true, Frame(f), 60).expect("signed");
            }
            if stays.is_new(&p) {
                stays.follow(&p, Frame(f));
            }
        }
        let mut here = Here::only_from(ORDINARY + 4);
        for level in ORDINARY..ORDINARY + 4 {
            let m = 16i128 >> (level - ORDINARY);
            let all = (-m..m).flat_map(|x| (-2..2).flat_map(move |y| (-m..m).map(move |z| [x, y, z])));
            all.for_each(|c| {
                let state = CellState::Whole { since: Frame(end / 2) };
                here.set(CellKey { level, c }, Known { state, within: level == ORDINARY });
            });
        }
        let mut near = Near::default();
        (near.present, near.stays) = (p, Arc::new(stays));
        let step = |f| AsItWas::new(near.clone(), Roll::default(), (ME, 0), here.clone(), Frame(f));
        let mut seed = 7u64;
        let mut next = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 40) as f64 / (1u64 << 24) as f64
        };
        let all: Vec<Pos> = (0..n)
            .map(|_| Offset([next() * 300.0 - 150.0, next() * 10.0, next() * 300.0 - 150.0]))
            .map(|o| Pos::ORIGIN.checked_add(o).expect("in range"))
            .collect();
        use pe_world::stage_part::Others as _;
        let once = step(end);
        let old = all.iter().filter(|p| once.around(**p, 5.0)).count();
        let alone = all.iter().filter(|p| step(end).around(**p, 5.0)).count();
        assert_eq!(old, alone);
        assert!(old > 0 && old < all.len(), "{old} of {n}");
        let from = std::time::Instant::now();
        for f in 0..steps {
            let now = step(end + u64::from(f));
            assert!(all.iter().filter(|p| now.around(**p, 5.0)).count() > 0);
        }
        println!("{n}: {} stays, {old} of them search where somebody else was", near.stays.count());
        from.elapsed().as_secs_f64() * 1e3 / f64::from(steps)
    }

    #[test]
    fn a_search_gives_the_same_whoever_searched_before() {
        searches(50, 1);
    }

    #[test]
    #[ignore = "a measurement"]
    fn cost_of_searches_among_walkers() {
        for n in [1_000, 4_000] {
            println!("{n} objects that search: {:.3} ms a step", searches(n, 60));
        }
    }
}
