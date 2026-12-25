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
use pe_seams::presence::ALL_FROM;
use pe_seams::returning::OnlyEdited;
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
}

/// What becomes of each cell that either side has anything noted for that counts there; every other one is the same on both.
/// `apart` is the first frame that the two didn't share, and `strip` how far beyond its box something may count for what moves
/// there: a touch, and twice the farthest that anything moves in a frame.
///
/// **A place into which one side only threw something, and which it never had,** it began with nothing ([`Noted::lacks`]): the other side may
/// have it, and has it right but for that. If neither has it, what went there on both sides is put together, and waits there until somebody
/// comes ([`Base::Nobody`]).
pub fn sort(apart: Frame, strip: f64, noted: [&Noted; 2]) -> BTreeMap<CellKey, Verdict> {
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

/// (Every player holds the whole domain) What only edits did in places that nobody of either side was in since they parted. There time stood, so whoever has both sides' edits can do them again
/// on their own copy of the place, however old that is, and needs neither the other side's version nor a small world.
///
/// **Only edits:** a push, a call or what flew in is nothing that is done again ([`Noted::edits`]), and a place with any of that is left to the usual way ([`sort`]). So is an edit that did
/// something in another place too, one that somebody was in; one that read something that was changed where somebody was, since that isn't the same for everybody; one that read an old copy of something that
/// stood elsewhere, where somebody was; and all others that share a place with one of these. The same on both sides.
///
/// **What it was done to may really have stood where somebody was,** by the other side's notes. There it counts by [`sort`], and here all the same: whoever only edited an old copy has nothing newer of its
/// place to give, and what else was edited there would be gone.
pub fn only_edited(apart: Frame, noted: [&Noted; 2]) -> OnlyEdited {
    let mut left: BTreeMap<(Frame, Hash), EditIn> = BTreeMap::new();
    for e in noted.iter().flat_map(|n| &n.edits).filter(|e| e.at >= apart) {
        left.entry((e.at, e.what)).or_default().read.extend(e.read.iter().copied());
    }
    if left.is_empty() {
        return OnlyEdited::default();
    }
    let groups: Vec<&(Vec<CellKey>, Span)> = noted.iter().flat_map(|n| &n.groups).collect();
    let mut busy: BTreeSet<CellKey> = BTreeSet::new();
    for n in noted {
        busy.extend(running(&n.present, &groups).into_keys());
        busy.extend(n.started.keys().chain(&n.lacks));
    }
    for (c, f, what) in noted.iter().flat_map(|n| &n.happened).filter(|h| h.1 >= apart) {
        // Everybody is in the largest ones at any time.
        match left.get_mut(&(*f, *what)) {
            Some(e) if c.level < ALL_FROM => _ = e.cells.insert(*c),
            Some(e) => {
                e.goes = true;
                busy.insert(*c);
            }
            None => _ = busy.insert(*c),
        }
    }
    // What was done to things, by whichever way, and the cells that each came to lie in.
    let changed = noted.iter().flat_map(|n| n.changed.iter().map(|c| c.id).chain(n.aimed.iter().map(|a| a.0)));
    let changed: BTreeSet<ObjectId> = changed.collect();
    let lay = |x: &ObjectId| noted.iter().filter_map(|n| n.lay.get(x)).flatten().filter_map(|(_, c)| *c).collect();
    let lay: BTreeMap<ObjectId, Vec<CellKey>> =
        left.values().flat_map(|e| e.read.iter().map(|(x, _)| *x)).map(|x| (x, lay(&x))).collect();
    loop {
        let is_busy = |c: &CellKey| c.level >= ALL_FROM || busy.contains(c);
        let went_by_else = |(x, c): &(ObjectId, Option<CellKey>)| {
            let stood_elsewhere = noted.iter().filter_map(|n| n.stood.get(x)).any(|s| *c != Some(*s));
            let is_another = changed.contains(x) || !lay[x].is_empty();
            stood_elsewhere || is_another && (c.is_none_or(|c| is_busy(&c)) || lay[x].iter().any(is_busy))
        };
        let goes = |e: &EditIn| e.goes || !e.cells.is_disjoint(&busy) || e.read.iter().any(went_by_else);
        let gone: Vec<(Frame, Hash)> = left.iter().filter(|(_, e)| goes(e)).map(|(k, _)| *k).collect();
        if gone.is_empty() {
            let edits =
                left.iter().filter(|(_, e)| !e.cells.is_empty()).map(|((_, what), _)| Noted::short(what)).collect();
            return OnlyEdited { cells: left.into_values().flat_map(|e| e.cells).collect(), edits, busy };
        }
        for k in gone {
            busy.extend(left.remove(&k).expect("just found").cells);
        }
    }
}

/// An edit of [`only_edited`]: where it did something, and what it read elsewhere.
#[derive(Default)]
struct EditIn {
    cells: BTreeSet<CellKey>,
    read: BTreeSet<(ObjectId, Option<CellKey>)>,
    /// It is left to the usual way whatever else there is.
    goes: bool,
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
    let any = |x: usize, c: &CellKey| {
        runs[x].contains_key(c)
            || did[x].contains_key(c)
            || with(Rule::Waiting) && noted[x].happened.iter().any(|(at, ..)| at == c)
    };
    let happened: BTreeSet<CellKey> = noted.iter().flat_map(|n| n.happened.iter().map(|(c, ..)| *c)).collect();
    let started = noted.iter().flat_map(|n| n.started.keys().copied());
    let mut cells: BTreeSet<CellKey> = happened.into_iter().chain(started).collect();
    cells.extend(runs.iter().flat_map(|r| r.keys()).chain(did.iter().flat_map(|d| d.keys())));

    let mut out = BTreeMap::new();
    for c in cells {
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
    let changed: Vec<&Change> = x.changed.iter().filter(|c| !both(c)).collect();
    if with(Rule::Aimed) {
        // It met the object where it lay then, not where it was brought later: that follows from it, for whoever steps it. Where
        // `y` never moved the object, it's in the cell that the thing was sent to, or `x` moved it, and has that noted.
        let theirs: BTreeSet<&(ObjectId, Frame, Hash)> = y.aimed.iter().collect();
        for (id, f, _) in x.aimed.iter().filter(|a| !theirs.contains(a)) {
            let lay = y.lay.get(id).map_or(&[][..], Vec::as_slice);
            let before = lay.partition_point(|(at, _)| at < f);
            // It hadn't gone anywhere yet, or never did. Then `y` may still have had it elsewhere than `x`, who has only an old copy of it.
            let at_first = || y.lay_first.get(id).map(|(_, c)| *c).or_else(|| y.stood.get(id).copied());
            if let Some(cell) = lay[..before].is_empty().then(at_first).flatten() {
                earlier(&mut first, cell, *f);
            }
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
        let mut ran: BTreeMap<i32, BTreeMap<CellKey, Vec<Span>>> = BTreeMap::new();
        for (c, spans) in y_ran {
            ran.entry(c.level).or_default().insert(*c, spans.clone());
        }
        for c in &changed {
            for (&level, cells) in &ran {
                near(c, level, strip, cells, |cell, spans| {
                    if let Some(f) = spans.iter().filter_map(|s| s.at_or_after(c.from)).min() {
                        earlier(&mut first, cell, f);
                    }
                });
            }
        }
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
            let met = changed.iter().filter(|c| overlap((c.lo, c.hi), (*lo, *hi)));
            if let Some(f) = met.filter_map(|c| span.at_or_after(c.from)).min() {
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
        for (what, f) in x.common.iter().filter(|c| !theirs.contains(c)) {
            let mut at = |cell: &CellKey, span: &Span| {
                if let Some(f) = span.at_or_after(*f) {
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

/// Gives `f` each of `cells`, all of one level, that a thing in which `c` can touch: within the strip, and as far as a thing
/// reaches out of its cell. It costs the cells around the change or those there are, whichever is less.
fn near(c: &Change, level: i32, strip: f64, cells: &BTreeMap<CellKey, Vec<Span>>, mut f: impl FnMut(CellKey, &[Span])) {
    let Some(edge) = cell_size(level) else { return };
    let out = Offset([strip + edge * REACHES_OUT; 3]);
    let cell = |p: Option<Pos>| p.and_then(|p| p.cell(level)).map(|k| k.c);
    let (lo, hi) = (cell(c.lo.checked_sub(out).ok()), cell(c.hi.checked_add(out).ok()));
    // Beyond the end of the space there is nothing.
    let from = |a: usize| lo.map_or(i128::MIN, |l| l[a]);
    let to = |a: usize| hi.map_or(i128::MAX, |h| h[a]);
    let around = (0..3).try_fold(1i128, |n, a| n.checked_mul(to(a).checked_sub(from(a))?.checked_add(1)?));
    if around.is_some_and(|n| n <= cells.len() as i128) {
        for x in from(0)..=to(0) {
            for y in from(1)..=to(1) {
                for z in from(2)..=to(2) {
                    let k = CellKey { level, c: [x, y, z] };
                    if let Some(spans) = cells.get(&k) {
                        f(k, spans);
                    }
                }
            }
        }
    } else {
        for (k, spans) in cells {
            if (0..3).all(|a| (from(a)..=to(a)).contains(&k.c[a])) {
                f(*k, spans);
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
