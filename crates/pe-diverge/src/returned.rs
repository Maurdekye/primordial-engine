//! (Regions, step 4) Two sides of a session meet after a time apart: which cells have to be worked out again, and from which
//! frame ([`sort`]).
//!
//! A side is the players who heard each other meanwhile. Time ran in a cell where one of them was present, so most cells only
//! one side did anything in, and those are taken over from it as they are. Where both did, neither has the right history: it
//! contains the actions of both.
//!
//! **A cell is taken over only if the other side has nothing at all noted that counts there.** One that is taken over wrongly
//! is never noticed: both sides have the same wrong state from then on. So each side notes what of its doings may count in a
//! place it was never in, and what it relied on that it couldn't see change ([`Noted`]), and whatever isn't sure is worked out
//! again. A forgotten case costs work where both have something noted; where only one has, it would cost the right world, which
//! is what the random test is for.
//!
//! **It costs what the two sides noted,** whatever the world holds.
//!
//! What the cells worked out again then change elsewhere isn't asked here: whoever steps them sees what leaves them.

use std::collections::{BTreeMap, BTreeSet};

use pe_core::coords::cell_size;
pub use pe_seams::noted::{Change, Common, HowNew, Noted, Span};
use pe_seams::{CellKey, Frame, Hash, ObjectId, Offset, Pos};

/// One of the two sides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side {
    A,
    B,
}

impl Side {
    pub fn other(self) -> Side {
        match self {
            Side::A => Side::B,
            Side::B => Side::A,
        }
    }
}

/// What a cell is worked out again from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    /// The last state at or before the frame that both sides have: the same on both.
    Common,
    /// This side's, at or before the frame: the other one began the place without it. It is in this side's history.
    Real(Side),
    /// The copy that this side began from, the newest there is: nobody has the real state. The frame is that of the first one there.
    Begun(Side),
    /// Nobody has any state of it, and both began with nothing.
    Empty,
    /// Nobody began it either: each of the two only knows of what went there.
    Nobody,
}

/// What becomes of a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Both sides have the same.
    Same,
    /// This side has it right.
    From(Side),
    /// Neither has it right from the start of this frame on.
    Again { from: Frame, base: Base },
}

/// A rule of [`sort`], for the tests: without any one of them it has to fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    Groups,
    Aimed,
    Strip,
    Reads,
    Searches,
    Counts,
    Common,
    Presence,
    Waiting,
    Real,
    Left,
    Marks,
}

/// What becomes of each cell that either side has anything noted for that counts there; every other one is the same on both.
///
/// So is one that has been empty on both since they parted ([`is_idle`]), whoever was there and whatever moved beside it: somebody who is walking as the two part was in thousands of those, and
/// they were all fetched and worked out (case 40). What comes into it from a place that is worked out again goes there as into any other.
///
/// `apart` is the first frame that the two didn't share, and `strip` how far beyond its box something may count for what moves
/// there: a touch, and twice the farthest that anything moves in a frame.
///
/// **A place into which one side only threw something, and which it never had,** it began with nothing ([`Noted::lacks`]): the other side may
/// have it, and has it right but for that. If neither has it, what went there on both sides is put together, and waits there until somebody
/// comes ([`Base::Nobody`]).
///
/// **A place in which one side only acted from afar,** with nobody of either near it, is worked out on both ([`only_marks`]), though only one of them has anything noted there. Such an action is refused, as whoever does
/// it is too far away, but it leaves its mark on the thing it named (`pe_world::happened`). By the log nobody ever was at that place, so nobody is asked for it: the other side kept its own without the mark, and the two never fitted
/// again (797).
///
/// **Whoever was everywhere names only the cells in which something went on for them** ([`Noted::everywhere`]). They were in all others too, and what the other side did there counts for them as
/// anywhere else: so those are filled in first ([`filled_in`]). The same of somebody with a range, and of the empty places in it ([`Noted::boxes`]). Of a place that is empty for whoever was there and that nobody names
/// nothing comes out: it is the same on both.
pub fn sort(apart: Frame, strip: f64, noted: [&Noted; 2]) -> BTreeMap<CellKey, Verdict> {
    if noted.iter().any(|n| !n.everywhere.is_empty() || !n.boxes.is_empty() || !n.passed.is_empty()) {
        let [a, b] = filled_in(noted);
        return sort_filled(apart, strip, [&a, &b]);
    }
    sort_filled(apart, strip, noted)
}

/// What the two noted, with all in one list that `sort` goes by: [`Noted::present`] and [`Noted::now`] of each cell that one of them names. When they were there and what they have there is asked of each side's
/// boxes, and of when it was everywhere.
///
/// **Somebody everywhere was in all of them, but counts only where something went on** for either, or beside which one of them changed something. All others are as they were, on both. So a cell in which only the
/// other one was, and nothing went on for it, isn't one of its either: else each that isn't empty near somebody with a range would be fetched.
///
/// The same of somebody without notes, for the places that they were in ([`Noted::passed`]).
///
/// It costs what they name, for each of the boxes near it.
fn filled_in(noted: [&Noted; 2]) -> [Noted; 2] {
    let mut named: BTreeSet<CellKey> = BTreeSet::new();
    for n in noted {
        named.extend(n.went_on());
        named.extend(&n.beside);
    }
    let mut all = named.clone();
    for n in noted {
        all.extend(n.now.keys().chain(&n.unsaid));
        all.extend(n.present.iter().map(|(c, _)| *c));
    }
    let every = noted.map(|n| {
        let mut spans = Vec::new();
        n.everywhere.iter().for_each(|s| _ = add(&mut spans, *s));
        spans
    });
    [0, 1].map(|x| {
        let mut n = noted[x].clone();
        let there_too = |c: &CellKey, s: &Span| {
            let mut other = every[1 - x].clone();
            noted[1 - x].passed.times(c).for_each(|t| _ = add(&mut other, t));
            first_alone(&[*s], &other).is_none()
        };
        n.present.retain(|(c, s)| named.contains(c) || !there_too(c, s));
        for c in &all {
            n.present.extend(n.boxes.times(c).filter(|s| named.contains(c) || !there_too(c, s)).map(|s| (*c, s)));
            if let Some(says) = noted[x].says(c) {
                n.now.insert(*c, says);
            }
        }
        n.present.extend(named.iter().flat_map(|c| n.passed.times(c).map(move |s| (*c, s))));
        (n.boxes, n.passed) = Default::default();
        n.present.extend(every[x].iter().flat_map(|s| named.iter().map(|c| (*c, *s))));
        n
    })
}

fn sort_filled(apart: Frame, strip: f64, noted: [&Noted; 2]) -> BTreeMap<CellKey, Verdict> {
    if noted.iter().all(|n| n.lacks.is_empty()) {
        return sort_without(None, apart, strip, noted);
    }
    let mut both = noted.map(Clone::clone);
    for x in 0..2 {
        for c in noted[x].lacks.difference(&noted[1 - x].lacks).filter(|c| !noted[x].started.contains_key(c)) {
            both[x].started.insert(*c, HowNew::Empty);
            // By the log it may never have been there, and have the place all the same: from the start, or beside where it was.
            if !noted[1 - x].started.contains_key(c) {
                both[1 - x].real.entry(*c).or_insert(HowNew::kept(0));
            }
        }
    }
    let mut out = sort_without(None, apart, strip, [&both[0], &both[1]]);
    for c in noted[0].lacks.intersection(&noted[1].lacks) {
        if let Some(Verdict::Again { base: base @ Base::Common, .. }) = out.get_mut(c) {
            *base = Base::Nobody;
        }
    }
    out
}

type First = BTreeMap<CellKey, Frame>;

fn earlier(first: &mut First, cell: CellKey, f: Frame) -> bool {
    match first.get_mut(&cell) {
        Some(was) if *was <= f => false,
        Some(was) => {
            *was = f;
            true
        }
        None => {
            first.insert(cell, f);
            true
        }
    }
}

fn sort_without(without: Option<Rule>, apart: Frame, strip: f64, noted: [&Noted; 2]) -> BTreeMap<CellKey, Verdict> {
    let with = |r: Rule| without != Some(r);
    let groups: Vec<&(Vec<CellKey>, Span)> =
        if with(Rule::Groups) { noted.iter().flat_map(|n| &n.groups).collect() } else { Vec::new() };
    let runs = [0, 1].map(|x| running(&noted[x].present, &groups));
    // What each side did that the other lacks, by the first frame at which it counts in a cell.
    let did = [0, 1].map(|x| {
        let mut first = did(noted[x], noted[1 - x], &runs[1 - x], strip, &with);
        spread(&mut first, &groups);
        first
    });
    let happened = noted.map(|n| n.happened.iter().map(|(c, ..)| *c).collect::<BTreeSet<CellKey>>());
    let any = |x: usize, c: &CellKey| {
        runs[x].contains_key(c) || did[x].contains_key(c) || with(Rule::Waiting) && happened[x].contains(c)
    };
    let marks = if with(Rule::Marks) { [0, 1].map(|x| only_marks(noted[x], &runs)) } else { Default::default() };
    let named = not_idle(noted, with(Rule::Left));
    let started = noted.iter().flat_map(|n| n.started.keys().copied());
    let mut cells: BTreeSet<CellKey> = happened.iter().flatten().copied().chain(started).collect();
    cells.extend(runs.iter().flat_map(|r| r.keys()).chain(did.iter().flat_map(|d| d.keys())));

    let mut out = BTreeMap::new();
    let nothing = Noted::nothing();
    for c in cells {
        if !named.contains(&c) && is_idle(&c, noted, &nothing) {
            out.insert(c, Verdict::Same);
            continue;
        }
        // From when on anybody was there, or something of it waits: from there on all of it goes on top of a state that isn't both's.
        let ran = runs.iter().filter_map(|r| r.get(&c)?.first().map(|s| s.from));
        let begins = ran.chain(did.iter().filter_map(|d| d.get(&c).copied())).min().map(|f| f.max(apart));
        // The real state of a place counts whatever was done there without it, however much newer that is; and a newer copy before an
        // older one.
        let (base, wrong) = if with(Rule::Real) { begins_from(&c, noted) } else { (Base::Common, None) };
        let alike = noted[0].now.get(&c).is_some_and(|a| noted[1].now.get(&c) == Some(a));
        let verdict = if let Some(side) = wrong {
            begins.map(|from| Verdict::Again { from, base }).unwrap_or(Verdict::From(side))
        } else {
            match (any(0, &c), any(1, &c)) {
                (false, false) => continue,
                (a, b) if a != b && base == Base::Common && marks[usize::from(b)].contains(&c) => {
                    Verdict::Again { from: begins.unwrap_or(apart), base }
                }
                (true, false) => Verdict::From(Side::A),
                (false, true) => Verdict::From(Side::B),
                // Time stood there on both sides, and the same came into it. If something else did, each side has only its own.
                (true, true) if alike && runs.iter().all(|r| !r.contains_key(&c)) => Verdict::Same,
                (true, true) => {
                    let ran = |x: usize| runs[x].get(&c).map_or(&[][..], Vec::as_slice);
                    let until = (0..2).flat_map(|x| {
                        let alone = first_alone(ran(x), ran(1 - x)).filter(|_| with(Rule::Presence));
                        [did[x].get(&c).copied(), alone]
                    });
                    match until.flatten().min() {
                        Some(from) if base == Base::Common => Verdict::Again { from: from.max(apart), base },
                        Some(from) => Verdict::Again { from: begins.unwrap_or(from), base },
                        // Both had everything that counts, as far as was noted. If they differ all the same, something wasn't; and
                        // where one doesn't say what it has, nobody knows.
                        None if alike => Verdict::Same,
                        None if base != Base::Common => Verdict::Again { from: begins.unwrap_or(apart), base },
                        None => Verdict::Again { from: apart, base },
                    }
                }
            }
        };
        out.insert(c, verdict);
    }
    out
}

/// The places in which all that happened to `n`'s side were actions, and where nobody was in the time apart, nor any group that somebody was at (`runs`): whoever acted there was too far away for it. Not those that something came into or left,
/// for only that side has what is there now, nor one that it lacks itself.
fn only_marks(n: &Noted, runs: &[BTreeMap<CellKey, Vec<Span>>; 2]) -> BTreeSet<CellKey> {
    let is_far = |c: &CellKey| runs.iter().all(|r| !r.contains_key(c));
    let mut acted: BTreeMap<CellKey, Vec<Span>> = BTreeMap::new();
    n.acted.iter().filter(|(c, ..)| is_far(c)).for_each(|(c, _, s)| acted.entry(*c).or_default().push(*s));
    if acted.is_empty() {
        return BTreeSet::new();
    }
    let was = |s: &Span, f: Frame| s.from <= f && s.ends_after(f);
    let other = n.happened.iter().filter(|(c, f, _)| !acted.get(c).is_some_and(|a| a.iter().any(|s| was(s, *f))));
    let lay = n.lay.values().flatten().filter_map(|(_, c)| *c).chain(n.lay_first.values().map(|(_, c)| *c));
    let not: BTreeSet<CellKey> = other.map(|h| h.0).chain(lay).chain(n.lacks.iter().copied()).collect();
    acted.into_keys().filter(|c| !not.contains(c)).collect()
}

/// Whether nothing lies in `c` on either side and nothing happened there. A side that doesn't say what it has now did nothing there, and has what both had as they parted.
fn is_idle(c: &CellKey, noted: [&Noted; 2], nothing: &Hash) -> bool {
    let now = noted.map(|n| n.now.get(c));
    now.iter().any(Option::is_some) && now.into_iter().flatten().all(|h| h == nothing)
}

/// Where something lay for a while that isn't there any more, or something moved, or part of a group may be, or that somebody began without its real state, or acted in: these may be empty now and weren't as the two
/// parted, or not all of it is known.
pub(crate) fn not_idle(noted: [&Noted; 2], left: bool) -> BTreeSet<CellKey> {
    let mut out: BTreeSet<CellKey> = BTreeSet::new();
    for n in noted {
        out.extend(n.groups.iter().flat_map(|(cells, _)| cells));
        out.extend(n.started.keys().chain(&n.lacks).chain(n.real.keys()));
        // An action that was refused, and wouldn't be with what the other side did (@chunks-reviewer).
        out.extend(n.counted.iter().map(|(c, ..)| *c).chain(n.acted.iter().map(|(c, ..)| *c)));
        if left {
            out.extend(n.lay.values().flatten().filter_map(|(_, c)| *c));
            out.extend(n.lay_first.values().map(|(_, c)| *c));
            out.extend(n.moving.iter().map(|(c, _)| *c));
        }
    }
    out
}

/// What `c` is worked out from if one of the two or both began it without its real state: the newest state there is, which is the same on
/// every machine. And whose that is if whatever the other one has began from an older one.
pub(crate) fn begins_from(c: &CellKey, noted: [&Noted; 2]) -> (Base, Option<Side>) {
    let begun = noted.map(|n| n.started.get(c));
    if begun == [None, None] {
        return (Base::Common, None);
    }
    let [a, b] = [0, 1].map(|x| (begun[x].or(noted[x].real.get(c)), begun[x].is_none()));
    let (x, side) = if a >= b { (0, Side::A) } else { (1, Side::B) };
    let newer = a.0 != b.0;
    match begun[x] {
        None => (Base::Real(side), newer.then_some(side)),
        Some(HowNew::Empty) => (Base::Empty, None),
        // If the other one began from an older copy, or with nothing, its actions go on top of this one.
        Some(_) => (Base::Begun(side), None),
    }
}

/// Where and when time ran for one side: where its players were, and wherever a group lay that has a member there.
fn running(present: &[(CellKey, Span)], groups: &[&(Vec<CellKey>, Span)]) -> BTreeMap<CellKey, Vec<Span>> {
    let mut out: BTreeMap<CellKey, Vec<Span>> = BTreeMap::new();
    for (c, s) in present {
        add(out.entry(*c).or_default(), *s);
    }
    let by_cell = by_cell(groups);
    let mut left: Vec<CellKey> = out.keys().copied().collect();
    while let Some(c) = left.pop() {
        for &g in by_cell.get(&c).into_iter().flatten() {
            let (cells, lay) = groups[g];
            let ran: Vec<Span> = out[&c].iter().filter_map(|s| s.within(lay)).collect();
            for to in cells.iter().filter(|to| **to != c) {
                if ran.iter().fold(false, |new, s| add(out.entry(*to).or_default(), *s) | new) {
                    left.push(*to);
                }
            }
        }
    }
    out.retain(|_, spans| !spans.is_empty());
    out
}

fn by_cell(groups: &[&(Vec<CellKey>, Span)]) -> BTreeMap<CellKey, Vec<usize>> {
    let mut out: BTreeMap<CellKey, Vec<usize>> = BTreeMap::new();
    for (n, (cells, _)) in groups.iter().enumerate() {
        cells.iter().for_each(|c| out.entry(*c).or_default().push(n));
    }
    out
}

/// Puts `s` into `spans`, which lie apart from each other and in order. Whether that says anything new.
fn add(spans: &mut Vec<Span>, s: Span) -> bool {
    if spans.iter().any(|t| t.from <= s.from && (t.to.is_none() || s.to.is_some_and(|to| t.to >= Some(to)))) {
        return false;
    }
    let mut all = s;
    // Those it meets or follows on.
    spans.retain(|t| {
        let apart = t.to.is_some_and(|to| to < all.from) || all.to.is_some_and(|to| to < t.from);
        if !apart {
            all.from = all.from.min(t.from);
            all.to = all.to.zip(t.to).map(|(a, b)| a.max(b));
        }
        apart
    });
    let at = spans.partition_point(|t| t.from < all.from);
    spans.insert(at, all);
    true
}

/// The first frame in `spans` that isn't in `others`.
fn first_alone(spans: &[Span], others: &[Span]) -> Option<Frame> {
    spans.iter().find_map(|s| match others.iter().find(|o| o.from <= s.from && o.ends_after(s.from)) {
        None => Some(s.from),
        Some(o) => o.to.filter(|to| s.ends_after(*to)),
    })
}

/// The first frame at which something `x` did, and `y` lacks, counts in a cell: what happened there, and what it did elsewhere
/// that something of `y`'s went by.
fn did(x: &Noted, y: &Noted, y_ran: &BTreeMap<CellKey, Vec<Span>>, strip: f64, with: &dyn Fn(Rule) -> bool) -> First {
    let mut first = First::new();
    let theirs: BTreeSet<&(CellKey, Frame, Hash)> = y.happened.iter().collect();
    for h in &x.happened {
        // In a cell where time stood it waits.
        if !theirs.contains(h) && (with(Rule::Waiting) || y_ran.contains_key(&h.0)) {
            earlier(&mut first, h.0, h.1);
        }
    }

    let mut theirs: BTreeMap<(ObjectId, Frame), Vec<&Change>> = BTreeMap::new();
    y.changed.iter().for_each(|c| theirs.entry((c.id, c.from)).or_default().push(c));
    let both = |c: &&Change| theirs.get(&(c.id, c.from)).is_some_and(|of| of.contains(c));
    let mut changed: Vec<&Change> = x.changed.iter().filter(|c| !both(c)).collect();
    changed.sort_by_key(|c| c.from);
    if with(Rule::Aimed) {
        // It met the object where it lay then, not where it was brought later: that follows from it, for whoever steps it. Where
        // `y` never moved the object, it's in the cell that the thing was sent to, or `x` moved it, and has that noted.
        let theirs: BTreeSet<&(ObjectId, Frame, Hash)> = y.aimed.iter().collect();
        for (id, f, _) in x.aimed.iter().filter(|a| !theirs.contains(a)) {
            let lay = y.lay.get(id).map_or(&[][..], Vec::as_slice);
            let before = lay.partition_point(|(at, _)| at < f);
            // Within its frame it may have come before or after the move.
            let then = lay[before..].iter().take_while(|(at, _)| at == f);
            for (_, cell) in lay[..before].last().into_iter().chain(then) {
                if let Some(cell) = cell {
                    earlier(&mut first, *cell, *f);
                }
            }
        }
    }
    if with(Rule::Strip) {
        // Also where nothing moved: what lies in the strip may touch something at rest, and what still moves there goes on.
        touched(&changed, y_ran, strip, &mut |cell, f| _ = earlier(&mut first, cell, f));
    }
    if with(Rule::Reads) && !y.reads.is_empty() {
        let mut by_id: BTreeMap<ObjectId, Frame> = BTreeMap::new();
        for c in &changed {
            by_id.entry(c.id).and_modify(|f| *f = c.from.min(*f)).or_insert(c.from);
        }
        // Also what `x` only named, and may not have had all of: a thing without a body leaves no way, and an action that lacked something
        // did nothing there.
        let theirs: BTreeSet<&(ObjectId, Frame, Hash)> = y.aimed.iter().collect();
        for (id, f, _) in x.aimed.iter().filter(|a| !theirs.contains(a)) {
            by_id.entry(*id).and_modify(|g| *g = (*f).min(*g)).or_insert(*f);
        }
        // A read that ended before the first change saw what `x` had too.
        for (cell, id, span) in &y.reads {
            if let Some(f) = by_id.get(id).and_then(|f| span.at_or_after(*f)) {
                earlier(&mut first, *cell, f);
            }
        }
    }
    if with(Rule::Searches) {
        for (cell, lo, hi, span) in &y.searched {
            // A later one says no earlier frame.
            let met = changed.iter().find(|c| overlap((c.lo, c.hi), (*lo, *hi)));
            if let Some(f) = met.and_then(|c| span.at_or_after(c.from)) {
                earlier(&mut first, *cell, f);
            }
        }
    }
    if with(Rule::Counts) {
        for (cell, member, at) in &y.counted {
            if x.counts.iter().any(|(m, f)| m == member && f <= at) {
                earlier(&mut first, *cell, *at);
            }
        }
    }
    if with(Rule::Common) {
        let theirs: BTreeSet<&(Common, Frame)> = y.common.iter().collect();
        // The first time counts: a later one says no earlier frame.
        let mut common: BTreeMap<&Common, Frame> = BTreeMap::new();
        for (what, f) in x.common.iter().filter(|c| !theirs.contains(c)) {
            common.entry(what).and_modify(|g| *g = (*f).min(*g)).or_insert(*f);
        }
        for (what, f) in common {
            let mut at = |cell: &CellKey, span: &Span| {
                if let Some(f) = span.at_or_after(f) {
                    earlier(&mut first, *cell, f);
                }
            };
            match what {
                Common::Of(m) => y.acted.iter().chain(&y.made).filter(|a| a.1 == *m).for_each(|(c, _, s)| at(c, s)),
                Common::Moving => y.moving.iter().for_each(|(c, s)| at(c, s)),
                Common::Script(id) => y.scripts.iter().filter(|a| a.1 == *id).for_each(|(c, _, s)| at(c, s)),
                Common::MadeBy(m) => y.made.iter().filter(|a| a.1 == *m).for_each(|(c, _, s)| at(c, s)),
                Common::Anywhere => {
                    y_ran.iter().for_each(|(c, spans)| spans.iter().for_each(|s| at(c, s)));
                }
            }
        }
    }
    first
}

/// What counts in one cell of a group counts in all of them, from when it lay so.
fn spread(first: &mut First, groups: &[&(Vec<CellKey>, Span)]) {
    let by_cell = by_cell(groups);
    let mut left: Vec<CellKey> = first.keys().copied().collect();
    while let Some(c) = left.pop() {
        for &g in by_cell.get(&c).into_iter().flatten() {
            let (cells, lay) = groups[g];
            let Some(f) = lay.at_or_after(first[&c]) else { continue };
            for to in cells {
                if earlier(first, *to, f) {
                    left.push(*to);
                }
            }
        }
    }
}

/// Gives `f` each cell of `ran` that one of `changed` can touch, or a thing in it: within the strip, and as far as a thing reaches out of its cell. Each with the first frame at which time
/// ran there from such a change on.
///
/// A later change says no earlier frame of a cell than one before it. So they come in the order of their frames, each cell counts once, and of the changes that reach the same cells only the
/// first is looked at. Each change with each cell that it reaches took seconds in a domain of which everybody has every place, and the game stood still for it (case 33).
fn touched(changed: &[&Change], ran: &BTreeMap<CellKey, Vec<Span>>, strip: f64, f: &mut dyn FnMut(CellKey, Frame)) {
    debug_assert!(changed.is_sorted_by_key(|c| c.from));
    let mut levels: BTreeMap<i32, BTreeMap<[i128; 3], &[Span]>> = BTreeMap::new();
    for (c, spans) in ran {
        levels.entry(c.level).or_default().insert(c.c, spans);
    }
    for (level, mut cells) in levels {
        let Some(edge) = cell_size(level) else { continue };
        let out = Offset([strip + edge * REACHES_OUT; 3]);
        let cell = |p: Option<Pos>| p.and_then(|p| p.cell(level)).map(|k| k.c);
        let (mut least, mut most) = ([i128::MAX; 3], [i128::MIN; 3]);
        for c in cells.keys() {
            (least, most) = ([0, 1, 2].map(|a| least[a].min(c[a])), [0, 1, 2].map(|a| most[a].max(c[a])));
        }
        let mut seen: BTreeSet<([i128; 3], [i128; 3])> = BTreeSet::new();
        for c in changed {
            if cells.is_empty() {
                break;
            }
            // Beyond the end of the space there is nothing.
            let (lo, hi) = (cell(c.lo.checked_sub(out).ok()), cell(c.hi.checked_add(out).ok()));
            let lo = [0, 1, 2].map(|a| lo.map_or(least[a], |l| l[a].max(least[a])));
            let hi = [0, 1, 2].map(|a| hi.map_or(most[a], |h| h[a].min(most[a])));
            if (0..3).any(|a| lo[a] > hi[a]) || !seen.insert((lo, hi)) {
                continue;
            }
            let around = (0..3).try_fold(1i128, |n, a| n.checked_mul(hi[a].checked_sub(lo[a])?.checked_add(1)?));
            // It costs the cells around the change or those there are, whichever is less.
            let there: Vec<[i128; 3]> = if around.is_some_and(|n| n <= cells.len() as i128) {
                let [x, y, z] = [0, 1, 2].map(|a| lo[a]..=hi[a]);
                let all = x.flat_map(|x| y.clone().map(move |y| (x, y)));
                all.flat_map(|(x, y)| z.clone().map(move |z| [x, y, z])).filter(|k| cells.contains_key(k)).collect()
            } else {
                cells.keys().filter(|k| (0..3).all(|a| (lo[a]..=hi[a]).contains(&k[a]))).copied().collect()
            };
            for k in there {
                let spans = cells.remove(&k).unwrap_or_default();
                if let Some(at) = spans.iter().filter_map(|s| s.at_or_after(c.from)).min() {
                    f(CellKey { level, c: k }, at);
                }
            }
        }
    }
}

/// How far beyond its cell a thing may reach, as a part of the cell's width.
const REACHES_OUT: f64 = 1.0 / 8.0;

fn overlap(a: (Pos, Pos), b: (Pos, Pos)) -> bool {
    let (d, e) = ((b.1 - a.0).0, (a.1 - b.0).0);
    (0..3).all(|axis| d[axis] >= 0.0 && e[axis] >= 0.0)
}

#[cfg(test)]
mod tests;
