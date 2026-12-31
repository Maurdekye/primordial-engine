//! (Regions, step R) What this machine has only as it was. It keeps cells beyond its player's range as they were when they came,
//! and nobody tells it what happens there. So a script takes something in them for the truth only if nobody else has been there
//! since: else it counts as not here, until the cell comes anew ([`pe_world::stage_part::Others`]).
//!
//! It goes by what everybody signed, as of the step that runs. So it goes back with the state, and it is what others go by who
//! say what a script did that can't run here ([`super::runs`]).

use std::ops::ControlFlow;
use std::sync::{Mutex, OnceLock};

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL, cell_size};
use pe_seams::presence::{Extent, ORDINARY, Presences, Range};
use pe_seams::statement::{Ends, Word, Words};
use pe_seams::who_needs::{Cells, Players, Roll};
use pe_world::World;
use pe_world::here::{CellState, Here};
use pe_world::stage_part::Others;

use super::anew::Anew;
use super::silent::Silence;
use super::telling::{Near, STRIP};
use super::*;

/// How long a stay is kept after its end, in frames: longer than what lies behind a player does at any rate. A copy from before that
/// is old.
const KEPT: u64 = 60 * 60 * 10;

/// Up to so many cells of one level are looked at one by one. Of more only those that somebody else was in since their last word, or next door to: the others are right.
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

/// How many cells there are in a box.
fn many((lo, hi): &Span) -> i128 {
    (0..3).fold(1, |n: i128, i| n.saturating_mul(hi[i] - lo[i] + 1))
}

/// At most [`FEW`] cells of a box, spread evenly over it, its corners among them.
fn spread((lo, hi): Span) -> impl Iterator<Item = [i128; 3]> {
    let on = move |i: usize| {
        let (wide, last) = (hi[i] - lo[i], 3.min(hi[i] - lo[i]));
        (0..=last).map(move |n| lo[i] + if last == 0 { 0 } else { wide * n / last })
    };
    on(0).flat_map(move |x| on(1).flat_map(move |y| on(2).map(move |z| [x, y, z])))
}

fn cells_of((lo, hi): Span) -> impl Iterator<Item = [i128; 3]> {
    let on = move |i: usize| lo[i]..=hi[i];
    on(0).flat_map(move |x| on(1).flat_map(move |y| on(2).map(move |z| [x, y, z])))
}

/// What of `a` is also in `b`.
fn in_both(a: &Span, b: &Span) -> Option<Span> {
    let both = (std::array::from_fn(|i| a.0[i].max(b.0[i])), std::array::from_fn(|i| a.1[i].min(b.1[i])));
    (0..3).all(|i| both.0[i] <= both.1[i]).then_some(both)
}

/// `a` without what is in `b` too, in at most six boxes.
fn without(a: &Span, b: &Span) -> Vec<Span> {
    let Some(b) = in_both(a, b) else { return vec![*a] };
    let (mut rest, mut out) = (*a, Vec::new());
    for i in 0..3 {
        if rest.0[i] < b.0[i] {
            let mut below = rest;
            (below.1[i], rest.0[i]) = (b.0[i] - 1, b.0[i]);
            out.push(below);
        }
        if rest.1[i] > b.1[i] {
            let mut above = rest;
            (above.0[i], rest.1[i]) = (b.1[i] + 1, b.1[i]);
            out.push(above);
        }
    }
    out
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

    /// Whether they were everywhere in one of them.
    fn is_wide(&self) -> bool {
        self.levels().is_none()
    }

    fn levels(&self) -> &Option<(i32, Vec<Span>)> {
        self.spans.get_or_init(|| {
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
        })
    }

    /// Whether any of them may have been near these cells of `level`.
    fn may_meet(&self, level: i32, cells: &Span) -> bool {
        let Some((floor, all)) = self.levels() else { return true };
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

    /// Whether they were anywhere in any of these steps.
    fn was_anywhere(&self, during: (Frame, Frame)) -> bool {
        self.last.iter().any(|s| s.is_in(during))
            || self.blocks.iter().any(|b| during.0 < b.to() && b.all.iter().any(|s| s.is_in(during)))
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

/// Who was with somebody in the cell that they signed to be in ([`Stays::company`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Company {
    Nobody,
    Somebody,
    /// They were in no cell at all: their part had ended, or they counted again and hadn't signed yet where they are.
    Nowhere,
    /// It is from before this machine knew who was where, or so long ago that some of it may be forgotten.
    Unknown,
}

/// Who was where, up to some frame. Each state has its own, and while somebody walks they all differ: so they share what they have in common,
/// and a copy costs next to nothing.
#[derive(Clone, Debug, Default)]
pub(super) struct Stays {
    /// One for each player who was anywhere.
    ways: Vec<Way>,
    /// Those that ended before are forgotten. What is still here of them says nothing any more.
    known_from: Frame,
    /// From where on it is known at all who was where. `None` as long as nothing is.
    begun: Option<Frame>,
}

impl Stays {
    /// [`Self::follow_all`] of a machine that knows of nobody's word.
    #[cfg(test)]
    pub(super) fn follow(&mut self, now: &Presences, at: Frame) {
        self.follow_all(now, at, None);
    }

    /// At the start of `at` they are as `now` says. Whatever was noted of `at` and later is void. `words`, of a machine that has the whole domain: up to where all that each
    /// of them did is in. Where they were after that is never forgotten, however long ago it was: only that says which places are old, and all others are right.
    pub(super) fn follow_all(&mut self, now: &Presences, at: Frame, words: Option<&dyn Fn(&MemberKey) -> Frame>) {
        self.begun = Some(self.begun.map_or(at, |f| f.min(at)));
        for way in &mut self.ways {
            way.follow(now.range(&way.who), at);
        }
        for (who, range) in now.ranges() {
            if !self.ways.iter().any(|w| w.who == *who) {
                self.ways.push(Way::begin(*who, range.extent(), at));
            }
        }
        let old = Frame(at.0.saturating_sub(KEPT));
        let until = self.ways.iter_mut().filter_map(|w| {
            let before = words.map_or(old, |word| word(&w.who).min(old));
            w.forget(before)
        });
        let until = until.max().unwrap_or_default();
        if words.is_none() {
            self.known_from = self.known_from.max(until);
        }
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
        self.who_were(cell, me, from, until, beside).next().is_some()
    }

    /// Each of whom [`Self::were`] holds.
    pub(super) fn who_were<'a>(
        &'a self,
        cell: &'a CellKey,
        me: &'a MemberKey,
        from: &'a dyn Fn(&MemberKey) -> Frame,
        until: Frame,
        beside: bool,
    ) -> impl Iterator<Item = MemberKey> + 'a {
        let others = self.ways.iter().filter(move |w| w.who != *me).map(move |w| (w, (from(&w.who), until)));
        let was = move |(w, during): &(&Way, (Frame, Frame))| {
            during.0 < during.1 && w.was(cell.level, &(cell.c, cell.c), *during, beside)
        };
        others.filter(was).map(|(w, _)| w.who)
    }

    /// The least frame that `from` says of anybody else than `me` who `was` there from that one on and before `until`.
    fn owed(
        &self,
        me: &MemberKey,
        from: &dyn Fn(&MemberKey) -> Frame,
        until: Frame,
        was: impl Fn(&Way, (Frame, Frame)) -> bool,
    ) -> Option<Frame> {
        let others = self.ways.iter().filter(|w| w.who != *me).map(|w| (w, from(&w.who)));
        others.filter(|(w, from)| *from < until && was(w, (*from, until))).map(|(_, from)| from).min()
    }

    /// Who else was present at `at` in the cell that `who` signed to be in.
    pub(super) fn company(&self, who: &MemberKey, at: Frame, now: Frame) -> Company {
        let during = (at, at.next());
        if at.0.saturating_add(KEPT) < now.0 || self.begun.is_none_or(|f| at < f) {
            return Company::Unknown;
        }
        let Some(way) = self.ways.iter().find(|w| w.who == *who) else { return Company::Nowhere };
        let stay = way.last.iter().rev().chain(way.blocks.iter().rev().flat_map(|b| b.all.iter().rev()));
        let stay = stay.take_while(|s| s.to.is_none_or(|to| at < to)).find(|s| s.is_in(during));
        let Some(stay) = stay else { return Company::Nowhere };
        // Their own cell is in the middle of those that they are present in.
        let Some((lo, hi)) = stay.at.span(ORDINARY) else { return Company::Somebody };
        let own: [i128; 3] = std::array::from_fn(|i| lo[i] + (hi[i] - lo[i]) / 2);
        let others = self.ways.iter().filter(|w| w.who != *who);
        let is_alone =
            !stay.at.is_everywhere() && !others.into_iter().any(|w| w.was(ORDINARY, &(own, own), during, false));
        if is_alone { Company::Nobody } else { Company::Somebody }
    }

    /// Whether `who` was in `cell` in a step from `from` on.
    pub(super) fn was_there(&self, who: &MemberKey, cell: &CellKey, from: Frame) -> bool {
        let during = (from, Frame(u64::MAX));
        self.ways.iter().any(|w| w.who == *who && w.was(cell.level, &(cell.c, cell.c), during, false))
    }

    /// Whether `who` was in `cell` in the step of `at`.
    pub(super) fn was_there_at(&self, who: &MemberKey, cell: &CellKey, at: Frame) -> bool {
        let during = (at, at.next());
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

    /// Whether somebody else than `me` was everywhere, from the frame that `from` says of them on and before `until`.
    fn was_everywhere(&self, me: &MemberKey, from: &dyn Fn(&MemberKey) -> Frame, until: Frame) -> bool {
        self.ways.iter().filter(|w| w.who != *me).any(|w| {
            let during = (from(&w.who), until);
            let is = |s: &Stay| s.at.is_everywhere() && s.is_in(during);
            let first = w.blocks.partition_point(|b| b.to() <= during.0);
            during.0 < until
                && (w.last.iter().any(is) || w.blocks[first..].iter().any(|b| b.is_wide() && b.all.iter().any(is)))
        })
    }

    /// Goes through the cells of `level` in this box in which somebody else than `me` was, or next door to them, from the frame that `from` says of them on and before `until`,
    /// until `see` has seen enough. A cell may come more than once. It costs those cells and the stays they come from. Not where they were [everywhere](Self::was_everywhere).
    fn cells_of_others(
        &self,
        (level, within): (i32, &Span),
        me: &MemberKey,
        from: &dyn Fn(&MemberKey) -> Frame,
        until: Frame,
        see: &mut dyn FnMut([i128; 3]) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        for w in self.ways.iter().filter(|w| w.who != *me) {
            let during = (from(&w.who), until);
            if during.0 >= until {
                continue;
            }
            let first = w.blocks.partition_point(|b| b.to() <= during.0);
            let blocks = w.blocks[first..].iter().rev().filter(|b| b.may_meet(level, within));
            // Whoever walks has nearly the same cells from one stay to the next.
            let mut before: Option<Span> = None;
            for s in w.last.iter().rev().chain(blocks.flat_map(|b| b.all.iter().rev())).filter(|s| s.is_in(during)) {
                let near = s.at.span(level).map(|(lo, hi)| (lo.map(|x| x - 1), hi.map(|x| x + 1)));
                let Some(there) = near.and_then(|b| in_both(within, &b)) else { continue };
                let new = before.as_ref().map_or_else(|| vec![there], |b| without(&there, b));
                for c in new.into_iter().flat_map(cells_of) {
                    see(c)?;
                }
                before = Some(there);
            }
        }
        ControlFlow::Continue(())
    }

    #[cfg(test)]
    fn count(&self) -> usize {
        self.ways.iter().map(|w| w.last.len() + w.blocks.iter().map(|b| b.all.len()).sum::<usize>()).sum()
    }
}

/// How new what is here of a place is.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Age {
    Right,
    /// Somebody who can be reached still owes a word on it.
    Old,
    /// It is old, but only these could say how it is, and nobody hears from them. So nothing is gained by waiting: it runs here, as a guess (@engine-architect).
    Unheard(Vec<MemberKey>),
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
    old: Mutex<BTreeMap<CellKey, Age>>,
    /// [`Self::least_owed`].
    least: OnceLock<Option<Frame>>,
    /// Whether somebody still owes a word on steps in which they were everywhere.
    wide: OnceLock<bool>,
    /// Who is silent now, also in a step that is made again of a frame from before: no state says so ([`super::silent`]).
    silent: Arc<Silence>,
    /// The last frame at which all began anew, and whose version of each place counts since ([`super::anew`]).
    anew: Option<Arc<Anew>>,
    /// Once they did: this machine's player's body and hands, and what they hold.
    own: BTreeSet<ObjectId>,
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
            least: OnceLock::new(),
            wide: OnceLock::new(),
            silent: Arc::default(),
            anew: None,
            own: BTreeSet::new(),
        }
    }

    fn of_all(self, w: &World, silent: Arc<Silence>, anew: Option<Arc<Anew>>) -> AsItWas {
        let (came_near, told) = w.near_and_told();
        let (begun, all_right) = (w.holds_all(), w.is_all_right_as_of());
        let (ends, words) = (begun.map(|_| w.ends()).unwrap_or_default(), w.all_words());
        let own = anew.as_ref().map(|_| w.on_player(self.me.0)).unwrap_or_default();
        AsItWas { begun, all_right, came_near, told, ends, words, silent, anew, own, ..self }
    }

    /// Whether the copy of `cell`, if one is here, is from before somebody else was there and this machine wasn't told.
    fn is_old(&self, cell: &CellKey) -> bool {
        self.asks(cell, |age| *age != Age::Right)
    }

    /// `None` where it isn't old, or somebody who can be reached can still say how it is.
    fn unheard_of(&self, cell: &CellKey) -> Option<Vec<MemberKey>> {
        let of = |age: &Age| match age {
            Age::Unheard(who) => Some(who.clone()),
            Age::Right | Age::Old => None,
        };
        if self.silent.is_nobody() { None } else { self.asks(cell, of) }
    }

    fn asks<T>(&self, cell: &CellKey, what: impl FnOnce(&Age) -> T) -> T {
        let mut old = self.old.lock().unwrap_or_else(|e| e.into_inner());
        what(old.entry(*cell).or_insert_with(|| self.find_age(cell)))
    }

    /// The places within `radius` metres of `centre` of which `is` holds. While everything is from before this machine began, of those of a level of which nothing is known and where nobody
    /// was only a few, if they are more than [`FEW`]: these stand for the others.
    fn around_which(&self, centre: Pos, radius: f32, is: impl Fn(&Age) -> bool) -> Vec<CellKey> {
        let mut out = BTreeSet::new();
        let _ = self.look_around(centre, radius, &is, &mut |c| {
            out.insert(c);
            ControlFlow::Continue(())
        });
        out.into_iter().collect()
    }

    /// Up to which frame at least all that anybody else did is in; `None` if it is all of it.
    fn least_owed(&self) -> Option<Frame> {
        *self.least.get_or_init(|| {
            let from = |who: &MemberKey| self.words.get(who).copied().unwrap_or_default();
            self.near.stays.owed(&self.me.0, &from, self.f, |w, during| w.was_anywhere(during))
        })
    }

    /// The smallest level that anybody's own cells here are on.
    fn least(&self, from: i32) -> i32 {
        // Whoever is everywhere takes part in the smallest level there is. Of those on which nothing is known here the next larger ones say as much.
        let least = |r: &Range| match r.is_everywhere() {
            true => self.here.entries().next().map_or(from, |(c, _)| c.level).min(from - 1),
            false => r.floor(),
        };
        self.near.present.range(&self.me.0).map_or(from, least)
    }

    /// Goes through the places within `radius` metres of `centre` of which `is` holds, until `found` has enough. **It costs the places in which others were since their last word,**
    /// not how many there are within that radius: of the smallest things' cells there are tens of thousands around a single door.
    fn look_around(
        &self,
        centre: Pos,
        radius: f32,
        is: &dyn Fn(&Age) -> bool,
        found: &mut dyn FnMut(CellKey) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let Some(from) = self.here.all_from() else { return ControlFlow::Continue(()) };
        let to = |d: f64| centre.checked_add(Offset([d; 3])).unwrap_or(centre);
        let (lo, hi) = (to(-f64::from(radius)), to(f64::from(radius)));
        let own = self.near.present.range(&self.me.0);
        let from_before = self.begun.is_some_and(|at| self.all_right < at);
        let words = |who: &MemberKey| self.words.get(who).copied().unwrap_or_default();
        let owed = self.least_owed();
        if self.begun.is_some() && !from_before {
            // Mostly nobody owes anything of it: this player has been there themselves for longer than that, and is told of all.
            let Some(owed) = owed else { return ControlFlow::Continue(()) };
            if own.is_some_and(|r| r.covers(lo, hi, owed)) {
                return ControlFlow::Continue(());
            }
        }
        let mut see = |c: CellKey| if self.asks(&c, is) { found(c) } else { ControlFlow::Continue(()) };
        for level in self.least(from)..from {
            let (Some(a), Some(b)) = (lo.cell(level), hi.cell(level)) else { continue };
            let within = (a.c, b.c);
            let at = |c| CellKey { level, c };
            let known = || self.here.entries_in(level, within.0, within.1);
            if many(&within) <= FEW {
                cells_of(within).map(at).try_for_each(&mut see)?;
                continue;
            }
            // All of which nothing is known are from before this machine began, wherever anybody was. So one of them says that there are any, and what is spread over the box how soon they are
            // right: each step names them anew, and thousands of them took five times as long as a frame lasts (@engine-architect).
            if from_before {
                self.here.first_unknown(level, within.0, within.1).into_iter().try_for_each(&mut see)?;
                spread(within).map(at).try_for_each(&mut see)?;
                known().try_for_each(&mut see)?;
            }
            // Of a machine that lets go of places: of what is from before anybody remembers who was where, nobody can say.
            if self.begun.is_none() && self.near.stays.known_from > Frame(0) {
                known().try_for_each(&mut see)?;
            }
            // Until somebody signs where they are, they are everywhere: over 4 million cells of 12 cm are within 10 m, and as long as this player is everywhere too, there are far smaller ones. All are as
            // old as each other then but for those near this player, which lie in one box: so a few spread over them and what is known here say as much.
            if !from_before && *self.wide.get_or_init(|| self.near.stays.was_everywhere(&self.me.0, &words, self.f)) {
                spread(within).map(at).try_for_each(&mut see)?;
                known().try_for_each(&mut see)?;
            }
            self.near.stays.cells_of_others((level, &within), &self.me.0, &words, self.f, &mut |c| {
                // Where this player has been since before that, they are told.
                let is_told = || owed.is_some_and(|f| self.not_told_until(&at(c)).0 <= f);
                if is_told() { ControlFlow::Continue(()) } else { see(at(c)) }
            })?;
        }
        ControlFlow::Continue(())
    }

    /// All that is old within `radius` metres of `centre`, if each of these places is right as of `since` or later.
    fn late_since(&self, since: Frame, centre: Pos, radius: f32) -> Vec<CellKey> {
        let itself = |c: &CellKey| match self.here.known(c).map(|k| k.state) {
            Some(CellState::Whole { since } | CellState::Started { since }) => since,
            _ => Frame(0),
        };
        let mut old = BTreeSet::new();
        // The first one that isn't settles it: while everything is from before this machine began that is nearly the first of all.
        let all = self.look_around(centre, radius, &|age| *age == Age::Old, &mut |c| {
            if self.right(&c, itself(&c), self.all_right, &self.words) < since {
                return ControlFlow::Break(());
            }
            old.insert(c);
            ControlFlow::Continue(())
        });
        if all.is_break() { Vec::new() } else { old.into_iter().collect() }
    }

    /// All the others who are anywhere.
    fn others(&self) -> impl Iterator<Item = MemberKey> + '_ {
        self.near.present.ranges().map(|(m, _)| *m).filter(|m| *m != self.me.0)
    }

    /// Of a place that is old. `owe`: who could still say what they did there. If that is nobody and it is old all the same, anybody might know, so all of them
    /// are asked.
    fn age_of(&self, owe: BTreeSet<MemberKey>) -> Age {
        if self.silent.is_nobody() {
            return Age::Old;
        }
        let who: Vec<MemberKey> = if owe.is_empty() { self.others().collect() } else { owe.into_iter().collect() };
        if who.iter().all(|m| self.silent.is(m)) { Age::Unheard(who) } else { Age::Old }
    }

    /// Of a place that is only right as of a frame from before this machine began.
    #[allow(clippy::wrong_self_convention, reason = "it is about a place from before, and makes nothing")]
    fn from_before(&self) -> Age {
        // With nobody else in the domain what is here is all there is, or it would stay old for good.
        if self.others().next().is_none() && self.near.present.known(&self.me.0) {
            return Age::Right;
        }
        let owes = |m: &MemberKey| self.words.get(m).copied() < self.begun;
        self.age_of(self.others().filter(owes).collect())
    }

    /// Whose version of `cell`, which by itself is right as of `itself`, counts since all began anew, if it is from before that ([`Anew::whose`]).
    fn counts_since_anew(&self, cell: &CellKey, itself: Frame) -> Option<(Frame, MemberKey)> {
        let a = self.anew.as_ref().filter(|a| itself < a.at)?;
        a.whose(cell, |m| self.near.present.range(m).is_some()).map(|(who, _)| (a.at, who))
    }

    /// As of which frame a place is right by itself, which is here as of `itself`: for whoever's version counts since all began anew it is as of then. The other one, if it is somebody else's.
    ///
    /// **Once that one's word from then on is in (`words`), so is it here.** They named all that they have, and their word only counts once every place that is another here has come. A place with nothing in it, for both, is
    /// never named, so nothing else says that it is right: it was old for good, and whatever looked into it was a guess with each step (`1343p2`, @chunks-reviewer).
    fn itself_since(
        &self,
        cell: &CellKey,
        itself: Frame,
        words: &BTreeMap<MemberKey, Frame>,
    ) -> Result<Frame, MemberKey> {
        match self.counts_since_anew(cell, itself) {
            Some((at, who)) if who == self.me.0 || words.get(&who).is_some_and(|said| *said >= at) => Ok(at),
            Some((_, who)) => Err(who),
            None => Ok(itself),
        }
    }

    fn find_age(&self, cell: &CellKey) -> Age {
        // Of a machine that has all of the domain nothing is missing: what has no frame isn't known to be right.
        // But it is as right as the whole domain is, like anywhere else ([`World::right_up_to`]).
        let itself = match self.here.known(cell).map(|k| k.state) {
            Some(CellState::Whole { since } | CellState::Started { since }) => since,
            _ if self.begun.is_some() && self.here.all_from().is_some_and(|from| cell.level < from) => Frame(0),
            _ => return Age::Right,
        };
        let itself = match self.itself_since(cell, itself, &self.words) {
            Ok(itself) => itself,
            // However much has been told since: it was told of another version of the place.
            Err(who) => return self.age_of([who].into()),
        };
        let since = itself.max(self.all_right);
        if self.begun.is_some_and(|at| since < at) {
            return self.from_before();
        }
        // Of what each of them did it goes by their own word. "All right as of" is the least of those who are anywhere now, so it says nothing of somebody whose part has
        // ended and who still owes one (@physics-2, @engine-architect): what they were in since their last word stays old until it is in, and nothing else does.
        // Of whoever is gone nobody ever says more than what somebody has: once this machine has as much of the place, nothing they did there after that counts.
        let from = |who: &MemberKey| self.counts_from(who, cell, itself, &self.words);
        let (until, told) = self.not_told_until(cell);
        let stays = &self.near.stays;
        let mut owe: BTreeSet<MemberKey> = stays.who_were(cell, &self.me.0, &from, until, false).collect();
        owe.extend(stays.who_were(cell, &self.me.0, &from, told, true));
        // Of a machine that has the whole domain nothing is forgotten that anybody still owes a word on ([`Stays::follow_all`]).
        let forgotten = self.begun.is_none() && since < until && since < stays.known_from;
        // What somebody does whom nobody hears from this machine isn't told either.
        let heard = || !owe.iter().any(|m| self.silent.is(m));
        match forgotten || !owe.is_empty() && !(heard() && self.has_been_near(cell, itself)) {
            true => self.age_of(owe),
            false => Age::Right,
        }
    }

    /// Whether this machine's player has been near all of `cell` since it was right, which by itself is right as of `itself`: then they work out what is in it, however small it
    /// is, and were told of whatever came in. So nobody there can have anything that they lack, as [`Self::is_right_beside`] says of a single thing. Without that whatever
    /// looks around itself between two players who stand together would be a guess for as long as they do (@engine-architect).
    fn has_been_near(&self, cell: &CellKey, itself: Frame) -> bool {
        let (Some(begun), Some(range)) = (self.begun, self.near.present.range(&self.me.0)) else { return false };
        let (Some(edge), Some(low)) = (cell_size(cell.level), cell.min_corner()) else { return false };
        // What is in reach of every spot in the cell, by the same strip as for a thing at that spot.
        let by = STRIP - edge;
        let corner = |d: f64| low.checked_add(Offset([d; 3])).ok().filter(|_| by >= 0.0);
        let Some((lo, hi)) = corner(-by).zip(corner(STRIP)) else { return false };
        let Some(all) = Cells::around(cell.level, lo, hi) else { return false };
        // Mostly this player isn't near at all, and that costs less to ask.
        if !range.since_by(all.level, all.lo, all.hi, self.f) {
            return false;
        }
        let right = self.right(cell, itself, self.all_right, &self.words);
        right >= begun && range.since_by(all.level, all.lo, all.hi, right)
    }

    /// From which frame on what `who` did in `cell` isn't in yet, which by itself is right as of `itself`.
    fn counts_from(&self, who: &MemberKey, cell: &CellKey, itself: Frame, words: &BTreeMap<MemberKey, Frame>) -> Frame {
        let had = words.get(who).copied().unwrap_or_default().max(itself);
        self.ends.over(who, cell, had).map_or(had, |f| f.max(had))
    }

    /// Up to which frame this machine isn't told what others do in `cell`, and what comes into it from next door.
    fn not_told_until(&self, cell: &CellKey) -> (Frame, Frame) {
        let present = &self.near.present;
        let told_from = present.present(&self.me.0, cell).into_iter().chain(present.linked(&self.me.0, cell)).min();
        let until = told_from.unwrap_or(self.f).min(self.f);
        // What comes from next door into a place where nobody is, this machine was told of as soon as its player was anywhere.
        (until, present.range(&self.me.0).map_or(until, |r| r.told_since().min(until)))
    }

    /// As of which frame `cell` is right here; `None` if it is from before this machine began.
    fn right_as_of(&self, cell: &CellKey) -> Option<Frame> {
        let (CellState::Whole { since } | CellState::Started { since }) = self.here.known(cell)?.state else {
            return None;
        };
        // Of another one's version nothing here is right, however near this player was all the while.
        self.itself_since(cell, since, &self.words).ok()?;
        let since = self.right(cell, since, self.all_right, &self.words);
        self.begun.is_none_or(|at| since >= at).then_some(since)
    }

    /// Whether `id`, which lies near this player in `cell`, where others are and they aren't, or which is old, is right all the same: they were near it already when it was right,
    /// and have been told of all that became of it since.
    fn is_right_beside(&self, id: ObjectId, cell: &CellKey) -> bool {
        let itself = match self.here.known(cell).map(|k| k.state) {
            Some(CellState::Whole { since } | CellState::Started { since }) => since,
            _ => Frame(0),
        };
        // This player's own body and what they hold go by what they do, whoever's version of the place counts: else they'd stand still until it has come (@chunks-reviewer).
        let counts = self.counts_since_anew(cell, itself).filter(|_| !self.own.contains(&id));
        let theirs = counts.filter(|(_, who)| *who != self.me.0).map(|(at, _)| at);
        // What was worked out here before all began anew is right no more where another one's version counts. What ran in the step before that frame is as of that very frame: it is still this machine's
        // own version. With that taken for right, whatever was moving then stayed as each had it, and no answer ever took its place (case 46, `l46-968a`).
        let itself = self.near.right_as_of(id).filter(|f| theirs.is_none_or(|at| *f > at));
        let right = self.right_as_of(cell).filter(|f| theirs.is_none_or(|at| *f >= at)).max(itself);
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

    fn right(&self, cell: &CellKey, since: Frame, all: Frame, words: &BTreeMap<MemberKey, Frame>) -> Frame {
        let since = match self.itself_since(cell, since, words) {
            Ok(since) => since,
            Err(_) => return since,
        };
        if since >= all {
            return since;
        }
        let from = |who: &MemberKey| self.counts_from(who, cell, since, words);
        let (until, told) = self.not_told_until(cell);
        let stays = &self.near.stays;
        let owed = stays.owed(&self.me.0, &from, until.min(all), |w, during| {
            w.was(cell.level, &(cell.c, cell.c), during, false)
                || during.0 < told && w.was(cell.level, &(cell.c, cell.c), (during.0, during.1.min(told)), true)
        });
        owed.unwrap_or(all)
    }

    fn since_anew(&self, cell: &CellKey, itself: Frame) -> Frame {
        self.itself_since(cell, itself, &self.words).unwrap_or(itself)
    }

    fn owed(&self, all: Frame, words: &BTreeMap<MemberKey, Frame>) -> Option<Frame> {
        let from = |who: &MemberKey| words.get(who).copied().unwrap_or_default();
        self.near.stays.owed(&self.me.0, &from, all, |w, during| w.was_anywhere(during))
    }

    /// Whoever is in a place is in each cube around it too, on that one's level. That this machine was told of a cube says nothing of the smaller places in it.
    fn owed_in(&self, cube: &CellKey, since: Frame, all: Frame, words: &BTreeMap<MemberKey, Frame>) -> Option<Frame> {
        // Of a larger one nobody can tell at once whose version of each place in it counts. Once everybody's word from then on is in, it doesn't matter.
        let is_in = |at: Frame| self.others().all(|m| words.get(&m).is_some_and(|said| *said >= at));
        if self.anew.as_ref().is_some_and(|a| since < a.at && !is_in(a.at)) {
            return Some(since);
        }
        let from = |who: &MemberKey| words.get(who).copied().unwrap_or_default().max(since);
        self.near.stays.owed(&self.me.0, &from, all, |w, during| {
            during.0 < during.1 && w.was(cube.level, &(cube.c, cube.c), during, true)
        })
    }

    fn runs_elsewhere(&self, id: ObjectId) -> bool {
        // Also in and beside this player's own places, as long as it isn't known to be right: it would be stepped from a state that may have gone long ago, and
        // what runs into it would be certain. But not if nobody who can be reached will ever say what it is: it would stand there for good.
        self.thing(id) && !self.runs_as_guess(id)
    }

    fn told_from_afar(&self, id: ObjectId) -> bool {
        // With nobody there nobody would say it.
        let elsewhere = |who: Players| !who.is_empty() && !who.has(self.me.1);
        self.told.contains(&id) && self.near.works_out(id, &self.roll).is_some_and(elsewhere)
    }

    fn runs_as_guess(&self, id: ObjectId) -> bool {
        // Only what this machine's player is near: what runs elsewhere with nobody there doesn't run at all.
        let near = || self.near.works_out(id, &self.roll).is_some_and(|who| who.has(self.me.1));
        let unheard = || self.near.places.cell(id).is_some_and(|c| self.unheard_of(&c).is_some());
        !self.silent.is_nobody() && unheard() && near() && self.thing(id)
    }

    fn unheard(&self, cell: &CellKey) -> Vec<MemberKey> {
        self.unheard_of(cell).unwrap_or_default()
    }

    fn late_around(&self, reader: ObjectId, centre: Pos, radius: f32) -> Vec<CellKey> {
        let since = || self.near.present.present(&self.me.0, &self.near.places.cell(reader)?);
        since().map(|since| self.late_since(since, centre, radius)).unwrap_or_default()
    }

    fn guess_around(&self, centre: Pos, radius: f32) -> Vec<CellKey> {
        match self.silent.is_nobody() {
            true => Vec::new(),
            false => self.around_which(centre, radius, |age| matches!(age, Age::Unheard(_))),
        }
    }

    fn old_around(&self, centre: Pos, radius: f32) -> Vec<CellKey> {
        self.around_which(centre, radius, |age| *age != Age::Right)
    }

    fn around(&self, centre: Pos, radius: f32) -> bool {
        self.look_around(centre, radius, &|age| *age == Age::Old, &mut |_| ControlFlow::Break(())).is_break()
    }
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// What is here only as it was, for the step of `f`; `None` in a world without ranges, and before anybody is told anything.
    pub(super) fn as_it_was(&self, f: Frame) -> Option<Arc<dyn pe_world::stage_part::Others>> {
        let world = self.world.pe_world().filter(|w| self.telling.on() && w.has_ranges())?;
        let me = self.telling.me.and_then(|me| Some((me, self.telling.roll.place(&me)?)))?;
        let near = self.telling.near(f)?.clone();
        let is = AsItWas::new(near, self.telling.roll.clone(), me, world.here().clone(), f);
        Some(Arc::new(is.of_all(world, self.cells.arrivals.4.now(), self.cells.arrivals.anew().upto(f))))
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
            // What was wanted of theirs may have gone with somebody who had it.
            let nobody = |c: &CellKey| near.present.in_cell(c).next().is_none();
            w.want_no_newer(|c| (nobody(c) && near.stays.was_there(who, c, word.of(c).next())).then(|| word.of(c)));
        }
    }

    fn ends_now(&self) -> Ends {
        self.world.pe_world().map(|w| w.ends()).unwrap_or_default()
    }

    /// What this machine says with the end of `who`'s part, that `begun` then ([`pe_seams::Replica::has_of`]).
    pub(super) fn has_of(&self, who: &MemberKey, begun: Frame) -> Option<Words> {
        let Some(w) = self.world.part_world().filter(|w| w.holds_all().is_some()) else {
            return Some(Words::default());
        };
        if self.cells.arrivals.far().any_from(self.frame) {
            return None;
        }
        let before = w.taken_out().into_iter().filter(|(_, at, _)| *at < begun);
        let older = before.map(|(m, at, last)| {
            // They may be back, and what they have done since is no part of it.
            let up_to = |f: Frame| last.map_or(f, |last| f.min(last));
            let all = self.has_word_of(&m);
            let word = Word::new(up_to(all.all), all.places.into_iter().map(|(c, f)| (c, up_to(f))));
            (m, at, Word { from: all.from, ..word })
        });
        let words = Words { of: self.has_word_of(who), older: older.collect() };
        self.cells.arrivals.far().is_said_of(*who, begun);
        Some(words)
    }

    /// How new what this machine has of the places of `who` is, who is gone ([`Word`]). Where somebody else is still there it doesn't matter.
    fn has_word_of(&self, who: &MemberKey) -> Word {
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

    /// These places are a guess from this frame on, whatever lies in them. For tests alone.
    #[doc(hidden)]
    pub fn guess_places(&mut self, cells: impl IntoIterator<Item = CellKey>) {
        let f = self.frame;
        if let Some(w) = self.world.pe_world_mut() {
            let cells = cells.into_iter().map(|c| (c, f)).collect();
            w.open_too(&pe_world::open::Open { cells, ..Default::default() });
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

    /// Two walk past each other. Each is alone where they are as long as the other one isn't present there, by what both signed up to that frame, also if it is asked for later. Whoever was nowhere yet
    /// was nowhere. What lies too long ago isn't known, nor what was before anything was noted. Red with who is there now, and with only those counted who stand in the same cell.
    #[test]
    fn whoever_nobody_else_is_present_with_is_alone() {
        let mut p = Presences::default();
        p.set_reach(Reach::Cells(1), [], Frame(0));
        let mut stays = Stays::default();
        for (f, who, x) in [(10, ME, 0.0), (100, B, 5.0), (200, B, 1.0), (300, B, 0.0), (400, B, -1.0), (500, B, -4.0)]
        {
            let at = Pos::ORIGIN.checked_add(Offset([x * 32.0 + 16.0, 1.0, 1.0])).expect("in range");
            p.sign(who, Centres::of(at, ORDINARY).expect("a place"), true, Frame(f), 60).expect("signed");
            stays.follow(&p, Frame(f));
        }
        let now = Frame(600);
        let with = |f: u64| [ME, B].map(|m| stays.company(&m, Frame(f), now));
        assert_eq!([with(5), with(50)], [[Company::Unknown; 2], [Company::Nobody, Company::Nowhere]]);
        assert_eq!(with(150), [Company::Nobody; 2]);
        assert_eq!([with(250), with(350), with(450)], [[Company::Somebody; 2]; 3], "next door is present there too");
        assert_eq!([with(550), with(600)], [[Company::Nobody; 2]; 2]);
        assert_eq!(stays.company(&ME, Frame(250), Frame(251 + KEPT)), Company::Unknown);
        // Somebody leaves, and is nowhere until they are back.
        p.end(B);
        stays.follow(&p, Frame(700));
        let at = Pos::ORIGIN.checked_add(Offset([16.0, 1.0, 1.0])).expect("in range");
        p.go_on(B, Frame(800));
        p.sign(B, Centres::of(at, ORDINARY).expect("a place"), true, Frame(800), 60).expect("signed");
        stays.follow(&p, Frame(800));
        let with = |f: u64| [ME, B].map(|m| stays.company(&m, Frame(f), Frame(900)));
        assert_eq!([with(699), with(700)], [[Company::Nobody; 2], [Company::Nobody, Company::Nowhere]]);
        assert_eq!([with(799), with(800)], [[Company::Nobody, Company::Nowhere], [Company::Somebody; 2]]);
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

    /// (@engine-architect) B was alone somewhere when their part ended, and hasn't said yet what they did there last. Carl has had his say of a later frame, and he is the
    /// only one who is anywhere else by now, so everything is right as of then: but for the places that B was in since their last word. These are old until B's word
    /// reaches the end of their part, and nothing else is, also not where B was only before that. Red with the frame of the whole domain counted for each place.
    #[test]
    fn whoever_still_owes_a_word_leaves_only_their_own_places_old() {
        const CARL: MemberKey = MemberKey([3; 32]);
        let mut p = Presences::default();
        p.set_reach(Reach::Cells(1), [], Frame(0));
        let mut stays = Stays::default();
        // B is in cell 20 first, and in cell 60 from 900 on, until their part ends at 1300.
        for (who, x, f) in [(ME, 0.0, 5), (CARL, 100.0, 5), (B, 20.0, 5), (B, 60.0, 900)] {
            let at = Pos::ORIGIN.checked_add(Offset([x * 32.0 + 16.0, 1.0, 1.0])).expect("in range");
            p.sign(who, Centres::of(at, ORDINARY).expect("a place"), true, Frame(f), 60).expect("signed");
            stays.follow(&p, Frame(f));
        }
        p.leave(&B);
        stays.follow(&p, Frame(1_300));
        let is_old = |x: i128, word_of_b: u64| {
            let cell = CellKey { level: ORDINARY, c: [x, 0, 0] };
            let mut here = Here::only_from(ORDINARY + 4);
            here.set(cell, pe_world::here::Known { state: CellState::Whole { since: Frame(100) }, within: false });
            let mut near = Near::default();
            (near.present, near.stays) = (p.clone(), Arc::new(stays.clone()));
            let words = [(B, Frame(word_of_b)), (CARL, Frame(1_440))].into();
            let is = AsItWas::new(near, Roll::default(), (ME, 0), here, Frame(1_500));
            AsItWas { all_right: Frame(1_440), words: Arc::new(words), ..is }.is_old(&cell)
        };
        assert!(is_old(60, 1_080), "nobody knows yet what B did there");
        assert!(!is_old(20, 1_080), "B was there before their last word only");
        assert!(!is_old(200, 1_080), "nobody ever was");
        assert!(is_old(100, 1_080), "Carl has been there since his last word");
        assert!(!is_old(60, 1_440), "B's word is in");
    }

    /// A box without another one is all that isn't in both, once.
    #[test]
    fn a_box_without_another_one_is_all_the_rest_of_it() {
        let mut seed = 5u64;
        for _ in 0..2_000 {
            let mut one = || {
                let lo: [i128; 3] = std::array::from_fn(|_| random(&mut seed, 8) as i128);
                (lo, lo.map(|x| x + random(&mut seed, 5) as i128))
            };
            let (a, b) = (one(), one());
            let mut rest: Vec<[i128; 3]> = without(&a, &b).into_iter().flat_map(cells_of).collect();
            rest.sort_unstable();
            let in_b = |c: &[i128; 3]| (0..3).all(|i| (b.0[i]..=b.1[i]).contains(&c[i]));
            assert_eq!(rest, cells_of(a).filter(|c| !in_b(c)).collect::<Vec<_>>(), "{a:?} {b:?}");
        }
    }

    /// A door at 0, and what somebody has who holds the whole domain, takes part from 25 cm on, and looks 5 m around it: tens of thousands of the smallest cells. The second
    /// player was at the door and went, and walks about far away. The third stands far away, and nobody has heard from them since 900.
    struct Door {
        now: Presences,
        stays: Stays,
        words: BTreeMap<MemberKey, Frame>,
    }

    const CARL: MemberKey = MemberKey([3; 32]);
    const SMALLEST: i32 = ORDINARY - 7;

    impl Door {
        fn new() -> Door {
            let mut d = Door::with_all_there();
            d.stands(B, 300.0, 600);
            d.words = [(B, Frame(900)), (CARL, Frame(900))].into();
            d
        }

        /// Before the second one goes.
        fn with_all_there() -> Door {
            let mut now = Presences::default();
            now.set_reach(Reach::Cells(2), [], Frame(0));
            let mut d = Door { now, stays: Stays::default(), words: BTreeMap::new() };
            d.stands(ME, 0.1, 5);
            d.stands(CARL, 900.0, 5);
            d.stands(B, 3.0, 5);
            d
        }

        fn stands(&mut self, who: MemberKey, x: f64, f: u64) {
            let at = Pos::ORIGIN.checked_add(Offset([x, 0.1, 0.1])).expect("in range");
            let centres = Centres::of(at, SMALLEST).expect("a place");
            // Never by a jump: only one a second counts.
            self.now.sign(who, centres, false, Frame(f), 60).expect("signed");
            let words = self.words.clone();
            let word = |m: &MemberKey| match *m == ME {
                true => Frame(u64::MAX),
                false => words.get(m).copied().unwrap_or_default(),
            };
            self.stays.follow_all(&self.now, Frame(f), Some(&word));
        }

        fn at(&self, f: u64) -> AsItWas {
            let mut near = Near::default();
            (near.present, near.stays) = (self.now.clone(), Arc::new(self.stays.clone()));
            let is = AsItWas::new(near, Roll::default(), (ME, 0), Here::only_from(ORDINARY + 4), Frame(f));
            let all_right = self.words.values().copied().min().expect("two others");
            AsItWas { begun: Some(Frame(1)), all_right, words: Arc::new(self.words.clone()), ..is }
        }
    }

    /// Whoever is told of everybody's places up to 900 knows what is around the door, however many cells that are: nobody else has been there since. A quarter of an hour later as well,
    /// though one of the others hasn't said anything more all the while: only where they are nobody knows. Red with too many cells counted as old, and with what was
    /// forgotten of the one who walks counted for all places (@chunks-reviewer).
    #[test]
    fn a_door_is_right_where_nobody_else_has_been_since_their_word() {
        use pe_world::stage_part::Others as _;
        let mut d = Door::new();
        let to = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 0.1, 0.1])).expect("in range");
        assert!(!d.at(1_000).around(to(0.0), 5.0), "right as of 900, and nobody was there since");
        assert!(d.at(1_000).old_around(to(0.0), 5.0).is_empty());
        assert!(d.at(1_000).around(to(300.0), 5.0), "who is there says it later");
        // The one who left had been there after an older word of theirs. Whoever stood there all the while was told of it; for whoever only came after that it is old.
        let word = d.words.insert(B, Frame(500)).expect("there was one");
        assert!(!d.at(1_000).around(to(0.0), 5.0), "they were near it all along");
        d.words.insert(B, word);
        let mut late = Door::with_all_there();
        late.stands(ME, -300.0, 400);
        late.stands(B, 300.0, 600);
        late.words = [(B, Frame(500)), (CARL, Frame(900))].into();
        late.stands(ME, 0.1, 700);
        assert!(late.at(1_000).around(to(0.0), 5.0), "the other one was there, and they weren't");
        late.words.insert(B, word);
        assert!(!late.at(1_000).around(to(0.0), 5.0));
        for i in 0..15 * 60u64 {
            let f = 1_000 + i * 60;
            d.words.insert(B, Frame(f - 60));
            d.stands(B, 300.0 + (i % 40) as f64, f);
        }
        let end = d.at(55_000);
        assert!(!end.around(to(0.0), 5.0) && end.old_around(to(0.0), 5.0).is_empty());
        assert!(end.around(to(900.0), 5.0), "nobody knows what the silent one did there");
        assert!(d.stays.count() < 700, "what everybody's word is in on is forgotten: {}", d.stays.count());
    }

    /// When a domain's range is set, everybody is everywhere until they sign where they are, and stays so for whoever lacks their word on that. All around the door is old for as long, and only a
    /// few of its places are named, not each of the millions within 10 m. Red with all of them looked at: whoever is everywhere takes part in the very smallest too, so it never ends and takes
    /// gigabytes (@provenance-eng).
    #[test]
    fn of_somebody_who_was_everywhere_only_a_few_places_are_named() {
        use pe_world::stage_part::Others as _;
        let mut now = Presences::default();
        now.set_reach(Reach::Cells(1), [ME, B], Frame(1));
        let mut d = Door { now, stays: Stays::default(), words: [(B, Frame(0))].into() };
        d.stays.follow_all(&d.now, Frame(1), Some(&|_: &MemberKey| Frame(0)));
        let door = Pos::ORIGIN.checked_add(Offset([0.0, 1.0, 0.0])).expect("in range");
        let named = |d: &Door, f: u64| {
            let is = AsItWas { begun: Some(Frame(0)), ..d.at(f) };
            (is.around(door, 10.0), is.old_around(door, 10.0).len())
        };
        assert_eq!(named(&d, 4), (false, 0), "they are everywhere themselves, so they were told of all since then");
        let looked = |f: u64| {
            let is = AsItWas { begun: Some(Frame(0)), ..d.at(f) };
            let _ = is.around(door, 10.0);
            is.old.into_inner().expect("one thread").len()
        };
        assert!(looked(4) <= 64, "of one level, as nothing is known here: {}", looked(4));
        d.stands(ME, -13.0, 5);
        let few = |n: usize| (1..2_000).contains(&n);
        let (old, n) = named(&d, 6);
        assert!(old && few(n), "the other one hasn't signed: {old}, {n}");
        d.stands(B, 2_000.0, 7);
        let (old, n) = named(&d, 300);
        assert!(old && few(n), "their word on it isn't in: {old}, {n}");
        d.words.insert(B, Frame(20));
        assert_eq!(named(&d, 300), (false, 0), "they were far away since");
        // Of the many cells of a level some all over the box, and each once.
        for wide in [[1i128, 5, 1 << 60], [160; 3], [0; 3]] {
            let all: Vec<_> = spread(([-7; 3], wide.map(|x| x - 7))).collect();
            let each: BTreeSet<_> = all.iter().copied().collect();
            assert!(all.len() == each.len() && all.len() as i128 <= FEW);
            assert!(each.contains(&[-7; 3]) && each.contains(&wide.map(|x| x - 7)));
        }
        assert_eq!(many(&([0; 3], [1 << 64; 3])), i128::MAX, "more than fit");
    }

    /// Every place around the door that is old, of all there are, as it was done while everything was from before this machine began.
    fn each_old_one(is: &AsItWas, door: Pos, radius: f64) -> Vec<CellKey> {
        let to = |d: f64| door.checked_add(Offset([d; 3])).expect("in range");
        let from = is.here.all_from().expect("a part");
        let of = |level: i32| {
            let [lo, hi] = [-radius, radius].map(|d| to(d).cell(level).expect("a cell").c);
            cells_of((lo, hi)).map(move |c| CellKey { level, c })
        };
        (is.least(from)..from).flat_map(of).filter(|c| is.is_old(c)).collect()
    }

    /// (@engine-architect) While everything is from before this machine began, only a few places of each level are named that nothing is known of. Whether anything around the door is old comes out as
    /// with every place looked at, also where all but one are known, and once the others' words are in the named ones are right as soon as all are. So a guess doesn't end sooner. What was told last
    /// says the same too. Red without the first one of which nothing is known, and without those where others were.
    #[test]
    fn what_is_from_before_is_as_old_as_with_every_place_looked_at() {
        use pe_world::stage_part::Others as _;
        let (mut seed, mut old, mut right, mut waits) = (3u64, 0, 0, 0);
        let door = Pos::ORIGIN.checked_add(Offset([0.0, 0.1, 0.1])).expect("in range");
        for n in 0..600 {
            let mut d = Door::with_all_there();
            // The second one is somewhere around the door, or far away, and goes elsewhere later.
            for f in [600, 1_200] {
                let x = [0.4, 1.0, 1.5, 3.0, 300.0][random(&mut seed, 5) as usize];
                d.stands(B, x, f);
            }
            if random(&mut seed, 2) == 0 {
                d.stands(ME, -300.0, 700);
            }
            // Not up to the edge of a cell.
            let radius = [0.625, 0.8125, 1.0625][random(&mut seed, 3) as usize];
            let mut here = Here::only_from(ORDINARY + 4);
            let known =
                |since| pe_world::here::Known { state: CellState::Whole { since: Frame(since) }, within: false };
            let all = |level: i32| {
                let [lo, hi] = [-radius, radius].map(|d| {
                    let at = door.checked_add(Offset([d; 3])).expect("in range");
                    at.cell(level).expect("a cell").c
                });
                cells_of((lo, hi)).map(move |c| CellKey { level, c })
            };
            // Of every third all are known, of the next one all but one, and of the last one some.
            let cells: Vec<CellKey> = (SMALLEST..ORDINARY + 4).flat_map(all).collect();
            let hole = random(&mut seed, 500.min(cells.len() as u64)) as usize;
            for (i, c) in cells.iter().enumerate() {
                if match n % 3 {
                    0 => true,
                    1 => i != hole,
                    _ => random(&mut seed, 4) == 0,
                } {
                    here.set(*c, known(1_000 + random(&mut seed, 60)));
                }
            }
            // In every other world some larger cubes are known with all in them, from before or after this machine began, as whoever comes in has them.
            for _ in 0..if n % 2 == 0 { 0 } else { 1 + random(&mut seed, 4) } {
                let up = 1 + random(&mut seed, 6) as u32;
                let [x, y, z] = cells[random(&mut seed, 500.min(cells.len() as u64)) as usize].c;
                let cube = CellKey { level: SMALLEST + up as i32, c: [x >> up, y >> up, z >> up] };
                let since = Frame([100, 1_000 + random(&mut seed, 60)][random(&mut seed, 2) as usize]);
                here.set(cube, pe_world::here::Known { state: CellState::Whole { since }, within: true });
            }
            let at = |f: u64, b: u64, carl: u64| {
                let mut d = Door { now: d.now.clone(), stays: d.stays.clone(), words: BTreeMap::new() };
                d.words = [(B, Frame(b)), (CARL, Frame(carl))].into();
                AsItWas { begun: Some(Frame(950)), here: here.clone(), ..d.at(f) }
            };
            let is = at(1_300, 900, 900);
            let (each, named) = (each_old_one(&is, door, radius), is.old_around(door, radius as f32));
            assert!(named.iter().all(|c| each.contains(c)), "{n}: it names one that isn't old");
            assert_eq!(is.around(door, radius as f32), !each.is_empty(), "{n}");
            assert_eq!(named.is_empty(), each.is_empty(), "{n}");
            let later = is.late_since(Frame(950), door, radius as f32).is_empty();
            let least = |c: &CellKey| is.right_as_of(c).is_some();
            assert_eq!(later, each.is_empty() || !each.iter().all(least), "{n}: what was told last");
            if each.is_empty() {
                right += 1;
                continue;
            }
            old += 1;
            for (b, carl) in [(1_000, 900), (900, 1_000), (960, 960), (1_100, 1_000), (1_250, 1_000), (1_300, 1_300)] {
                let then = at(1_320, b, carl);
                let waits_for = |all: &[CellKey]| all.iter().any(|c| then.is_old(c));
                assert_eq!(waits_for(&named), waits_for(&each), "{n}: with words up to {b} and {carl}");
                waits += usize::from(waits_for(&each));
            }
        }
        assert!(old > 100 && right > 20 && waits > 100, "it tests little: {old}, {right}, {waits}");
    }

    /// While all is from before this machine began, each place where somebody really was and this player wasn't is named too, as later on. Red with only a few of each level named: mostly a larger place around it says
    /// as much, but not of a look so wide that it goes over more than those few of the largest places too.
    #[test]
    fn where_somebody_was_is_named_while_all_is_from_before() {
        use pe_world::stage_part::Others as _;
        let door = Pos::ORIGIN.checked_add(Offset([298.0, 0.1, 0.1])).expect("in range");
        let mut d = Door::with_all_there();
        d.stands(B, 300.0, 600);
        let words = [(B, Frame(900)), (CARL, Frame(900))].into();
        let d = Door { words, ..d };
        let is = AsItWas { begun: Some(Frame(950)), ..d.at(1_000) };
        for radius in [10.0, 700.0] {
            let named: BTreeSet<CellKey> = is.old_around(door, radius).into_iter().collect();
            for level in SMALLEST..ORDINARY + 4 {
                let at = d.now.range(&B).and_then(|r| r.centre(level)).expect("they are in one");
                // Of a larger one this player is told themselves.
                let is_told = d.now.present(&ME, &at).is_some();
                assert!(is_told || named.contains(&at), "{at:?} isn't named, with {radius} m");
                assert!(!is_told || level > ORDINARY, "it tests nothing: {at:?}");
            }
        }
    }

    /// How many places a door looks at that looks 10 m around itself while all is from before this machine began. Red with thousands of each level, which took 80 ms in each step. It's the same with
    /// 4,000 places known far away.
    #[test]
    fn a_door_looks_at_few_places_while_all_is_from_before() {
        use pe_world::stage_part::Others as _;
        let door = Pos::ORIGIN.checked_add(Offset([0.0, 0.1, 0.1])).expect("in range");
        let looked = |far: i128| {
            let mut here = Here::only_from(ORDINARY + 4);
            for n in 0..far {
                let known = pe_world::here::Known { state: CellState::Whole { since: Frame(7) }, within: false };
                here.set(CellKey { level: SMALLEST, c: [n % 40, 10_000 + n / 40, 0] }, known);
            }
            let is = AsItWas { begun: Some(Frame(950)), here, ..Door::new().at(1_000) };
            assert!(is.around(door, 10.0) && !is.old_around(door, 10.0).is_empty());
            is.old.into_inner().expect("one thread").len()
        };
        assert!(looked(0) <= 65 * 11, "{} places", looked(0));
        assert_eq!(looked(0), looked(4_000));
    }

    /// (@chunks-reviewer) Where somebody really was is named one by one also while their time everywhere still counts: a script that goes on with what was told late rests on that. Red with only a few
    /// places named for as long as somebody was everywhere.
    #[test]
    fn where_somebody_signed_is_named_though_they_were_everywhere_before() {
        use pe_world::stage_part::Others as _;
        let mut now = Presences::default();
        now.set_reach(Reach::Cells(1), [ME, B], Frame(1));
        let mut d = Door { now, stays: Stays::default(), words: [(B, Frame(0))].into() };
        d.stays.follow_all(&d.now, Frame(1), Some(&|_: &MemberKey| Frame(0)));
        d.stands(ME, -13.0, 5);
        d.stands(B, 3.0, 7);
        let door = Pos::ORIGIN.checked_add(Offset([0.0, 0.1, 0.1])).expect("in range");
        let is = AsItWas { begun: Some(Frame(0)), ..d.at(300) };
        let named: BTreeSet<CellKey> = is.old_around(door, 10.0).into_iter().collect();
        for level in SMALLEST..ORDINARY - 2 {
            let at = d.now.range(&B).and_then(|r| r.centre(level)).expect("they are in one");
            assert!(named.contains(&at), "{at:?} isn't named");
        }
    }

    /// The second player owes a word, and was at the door and then 300 m away since. No cube says a later frame than any place in it is right as of, and one that they weren't near says nothing.
    /// Red with cubes asked as places are: the first one was told of the large ones around the door all along, and not of the small ones 3 m away.
    #[test]
    fn a_cube_is_right_only_as_far_as_every_place_in_it() {
        use pe_world::stage_part::Others as _;
        let d = Door::new();
        let is = d.at(1_000);
        let (words, since, all) = ([(B, Frame(550)), (CARL, Frame(1_000))].into(), Frame(7), Frame(1_000));
        let owed = |c: &CellKey| is.owed_in(c, since, all, &words);
        // On the line they all stand on.
        let on_it = |x: f64, level: i32| {
            Pos::ORIGIN.checked_add(Offset([x, 0.1, 0.1])).expect("in range").cell(level).expect("a cell")
        };
        let mut before = 0;
        for x in [0.1, 3.0, 40.0, 300.0, 900.0] {
            for level in SMALLEST..=ORDINARY + 4 {
                let right = is.right(&on_it(x, level), since, all, &words);
                before += usize::from(right < all);
                for up in level..=ORDINARY + 4 {
                    let cube = on_it(x, up);
                    assert!(owed(&cube).unwrap_or(all) <= right, "{x} m: {level} in {cube:?}");
                }
            }
        }
        assert!(before > 3, "it tests nothing");
        assert_eq!(owed(&on_it(300.0, ORDINARY)), Some(Frame(550)));
        assert_eq!(owed(&on_it(900.0, ORDINARY)), None, "whose word is in");
    }

    /// The second one stands 4 m from the door and walks about there: the smallest things around them the first one is told of only now and then. All those places are named, not only as many as
    /// can be counted quickly, and nothing but those. Until each has come once it is waited for, and from then on the script goes by what was told last. Once the
    /// word on it is in there is no doubt left. Red with none of them named, and with a script that waits for as long as the two stand there.
    #[test]
    fn a_door_goes_by_what_was_told_last_of_whoever_stands_near_it() {
        use pe_world::stage_part::Others as _;
        let mut d = Door::new();
        let door = Pos::ORIGIN.checked_add(Offset([0.1; 3])).expect("in range");
        // The first one was away, so that they weren't near these places yet when the others' word was right.
        d.stands(ME, 300.0, 1_000);
        d.stands(ME, 0.1, 1_050);
        for i in 0..20u64 {
            d.stands(B, 4.0 + 0.2 * (i % 3) as f64, 1_100 + i * 30);
        }
        let old = |d: &Door, f: u64| d.at(f).old_around(door, 5.0);
        assert!(d.at(1_700).around(door, 5.0));
        let named = old(&d, 1_700);
        let small: BTreeSet<CellKey> = named.iter().copied().filter(|c| c.level == SMALLEST).collect();
        assert!(small.len() > 60 && small.len() < 1_000, "{}", small.len());
        assert!(small.iter().all(|c| (13..=21).contains(&c.c[0])), "around where they were: {small:?}");
        let mut one_by_one = BTreeSet::new();
        let is = d.at(1_700);
        for level in SMALLEST..ORDINARY + 4 {
            let (a, b) = (level_cell(-4.9, level), level_cell(5.1, level));
            let all = cells_of((a.c, b.c)).map(|c| CellKey { level, c });
            one_by_one.extend(all.filter(|c| is.is_old(c)));
        }
        assert_eq!(named.iter().copied().collect::<BTreeSet<_>>(), one_by_one);
        // The others' word is from when this player had been there for long: each has come once.
        assert_eq!(d.at(1_700).late_since(Frame(5), door, 5.0), named);
        assert!(d.at(1_700).late_since(Frame(1_000), door, 5.0).is_empty(), "not since this player came");
        d.words = [(B, Frame(1_700)), (CARL, Frame(1_700))].into();
        assert!(!d.at(1_700).around(door, 5.0));
    }

    /// Two stand 4 m apart at a door that looks 5 m around itself. Whoever was near the smallest places around the other one when these were right is told of all that comes there,
    /// so the door is right for both, for as long as they stand there. Whoever has only just come isn't, until the others' word is from later than that. Red
    /// without [`AsItWas::has_been_near`], and with everybody near counted whenever they came.
    #[test]
    fn a_door_between_two_who_stand_there_is_right_for_both() {
        use pe_world::stage_part::Others as _;
        let door = Pos::ORIGIN.checked_add(Offset([0.1; 3])).expect("in range");
        let mut d = Door::new();
        for i in 0..20u64 {
            d.stands(B, 4.0 + 0.2 * (i % 3) as f64, 1_100 + i * 30);
        }
        assert!(!d.at(1_700).around(door, 5.0) && d.at(1_700).old_around(door, 5.0).is_empty());
        // This one went far away and came back after the last word.
        d.stands(ME, 300.0, 1_800);
        d.stands(ME, 0.1, 1_900);
        assert!(d.at(2_000).around(door, 5.0), "somebody else was there while this one wasn't");
        d.words = [(B, Frame(1_950)), (CARL, Frame(1_950))].into();
        d.stands(B, 4.0, 1_960);
        assert!(!d.at(2_000).around(door, 5.0));
    }

    fn level_cell(x: f64, level: i32) -> CellKey {
        Pos::ORIGIN.checked_add(Offset([x; 3])).expect("in range").cell(level).expect("a cell")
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
                    // The same cells as one by one, whichever box they are asked in. Time in which somebody was everywhere is asked about by itself.
                    if during.0 >= plain.known_from && !stays.was_everywhere(&me, &|_| during.0, during.1) {
                        let within = ([cell.c[0], -4, 0], [hi.c[0], 4, 1]);
                        let mut found = BTreeSet::new();
                        let _ = stays.cells_of_others((level, &within), &me, &|_| during.0, during.1, &mut |c| {
                            assert!(in_both(&within, &(c, c)).is_some());
                            found.insert(c);
                            ControlFlow::Continue(())
                        });
                        let one_by_one = |c: &[i128; 3]| plain.came(&CellKey { level, c: *c }, &me, during);
                        assert_eq!(found, cells_of(within).filter(one_by_one).collect(), "{within:?} {during:?}");
                    }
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
