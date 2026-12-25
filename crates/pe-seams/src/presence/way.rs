//! One player's way since the session began, found by the place: whoever asks who was in a cell looks only at what this player
//! signed near it, however long the session has lasted.
//!
//! While a player walks, most of the cells they are in stay the same: on a larger level for minutes or hours. So for each level
//! there is one [`Run`] for as long as its centre stays. **All runs about the same centre are kept together** ([`Spot`]): whoever walks to and fro
//! in one room for an hour has thousands of runs there, but only as many centres as there is room for. The centres are found by pieces of
//! space of [`PIECE`] cells a side.

use std::collections::BTreeMap;
use std::ops::{Deref, Range as Span, RangeInclusive};

use pe_core::coords::{CellKey, MAX_LEVEL};

use super::{Had, Stay};
use crate::ids::Frame;
use crate::quick::QuickMap;

/// As a power of two, how many cells of its level a piece has along a side.
const PIECE: u32 = 3;
/// Of a run that goes on.
const OPEN: u32 = u32::MAX;

/// What stays the same through a run.
#[derive(Clone, Copy, Debug)]
enum What {
    /// They are everywhere.
    All,
    /// The cell they are in on this level, and how far their range goes.
    Level(i8),
    /// They are linked to a cell: the one with this place in the list of the run's first stay.
    Link(u8),
}

/// The same with the place itself, for the runs that go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Slot {
    All,
    Level(i32),
    Link(CellKey),
}

/// What all runs of one [`Spot`] are about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum About {
    /// Everywhere.
    All,
    /// This cell in the middle, and so many on every side of it.
    Centre(CellKey, i128),
    Link(CellKey),
}

/// Every time they were in the same place.
#[derive(Clone, Debug)]
pub(super) struct Spot {
    pub(super) about: About,
    /// In order, none of them at the same time as another. With each, how many frames all those before it had together.
    runs: Vec<(u32, u64)>,
}

#[derive(Clone, Copy, Debug)]
struct Run {
    what: What,
    /// The stay it begins with, and the first one after it, or [`OPEN`].
    first: u32,
    after: u32,
    /// In [`Way::spots`].
    spot: u32,
}

/// All stays of one player, by frame.
#[derive(Clone, Debug, Default)]
pub(super) struct Way {
    stays: Vec<Stay>,
    /// By their first stay.
    runs: Vec<Run>,
    /// One that was emptied again stays: they mostly come back.
    spots: Vec<Spot>,
    found: QuickMap<About, u32>,
    /// By level, which centres lie in each piece of space.
    pieces: QuickMap<(i32, [i128; 3]), Vec<u32>>,
    open: BTreeMap<Slot, u32>,
    /// Which stay began a run (true) or ended one: what comes late is worked out again, and then it is undone from the back.
    done: Vec<(u32, u32, bool)>,
    /// The most cells any range of theirs has had on a side.
    widest: i128,
}

impl Deref for Way {
    type Target = [Stay];

    fn deref(&self) -> &[Stay] {
        &self.stays
    }
}

impl Way {
    pub(super) fn push(&mut self, stay: Stay) {
        let (i, before) = (self.stays.len() as u32, self.stays.last().cloned());
        self.stays.push(stay);
        let now = self.stays[i as usize].clone();
        let (had, has) = (before.as_ref().and_then(|s| s.range.as_ref()), now.range.as_ref());
        if had != has {
            let floor = |h: Option<&Had>| match h {
                Some(Had::Zone(z)) => z.floor(),
                _ => MAX_LEVEL + 1,
            };
            let on = |h: Option<&Had>, level: i32| match h {
                Some(Had::Zone(z)) => z.centres.at(level).map(|c| (c, z.cells)),
                _ => None,
            };
            if let Some(Had::Zone(z)) = has {
                self.widest = self.widest.max(z.cells.into());
            }
            for level in floor(had).min(floor(has))..=MAX_LEVEL {
                let (was, is) = (on(had, level), on(has, level));
                if was != is {
                    self.close(Slot::Level(level), i);
                    if is.is_some() {
                        self.begin(What::Level(level as i8), i);
                    }
                }
            }
            if (had == Some(&Had::All)) != (has == Some(&Had::All)) {
                self.close(Slot::All, i);
                if has == Some(&Had::All) {
                    self.begin(What::All, i);
                }
            }
        }
        let cells = |s: Option<&Stay>| -> Vec<CellKey> {
            s.and_then(|s| s.links.as_ref()).map(|l| l.cells.iter().map(|(c, _)| *c).collect()).unwrap_or_default()
        };
        let (had, has) = (cells(before.as_ref()), cells(Some(&now)));
        // Both lists are in order.
        had.iter().filter(|c| has.binary_search(c).is_err()).for_each(|c| self.close(Slot::Link(*c), i));
        for (k, _) in has.iter().enumerate().filter(|(_, c)| had.binary_search(c).is_err()) {
            self.begin(What::Link(k as u8), i);
        }
    }

    /// Only the first `n` stays are left, as if no other had been.
    pub(super) fn truncate(&mut self, n: usize) {
        while let Some((_, run, begun)) = self.done.pop_if(|(stay, ..)| *stay as usize >= n) {
            let slot = self.slot(run);
            if begun {
                self.open.remove(&slot);
                let run = self.runs.pop().expect("it was put in");
                self.spots[run.spot as usize].runs.pop();
            } else {
                self.runs[run as usize].after = OPEN;
                self.open.insert(slot, run);
            }
        }
        self.stays.truncate(n);
    }

    fn begin(&mut self, what: What, stay: u32) {
        let run = self.runs.len() as u32;
        self.runs.push(Run { what, first: stay, after: OPEN, spot: 0 });
        let slot = self.slot(run);
        let about = self.about(slot, stay);
        let new = self.spots.len() as u32;
        let spot = *self.found.entry(about).or_insert(new);
        if spot == new {
            self.spots.push(Spot { about, runs: Vec::new() });
            if let About::Centre(c, _) = about {
                self.pieces.entry((c.level, c.c.map(|x| x >> PIECE))).or_default().push(new);
            }
        }
        // The one before has ended by now.
        let before = self.spots[spot as usize].runs.last().map_or(0, |&(last, before)| {
            let r = &self.runs[last as usize];
            before + (self.stays[r.after as usize].from.0 - self.stays[r.first as usize].from.0)
        });
        self.spots[spot as usize].runs.push((run, before));
        self.runs[run as usize].spot = spot;
        self.open.insert(slot, run);
        self.done.push((stay, run, true));
    }

    fn close(&mut self, slot: Slot, stay: u32) {
        if let Some(run) = self.open.remove(&slot) {
            self.runs[run as usize].after = stay;
            self.done.push((stay, run, false));
        }
    }

    fn slot(&self, run: u32) -> Slot {
        let r = &self.runs[run as usize];
        match r.what {
            What::All => Slot::All,
            What::Level(level) => Slot::Level(level.into()),
            What::Link(k) => {
                let links = self.stays[r.first as usize].links.as_ref().expect("a run of a link begins with it");
                Slot::Link(links.cells[usize::from(k)].0)
            }
        }
    }

    /// What a run is about that begins with `stay`.
    fn about(&self, slot: Slot, stay: u32) -> About {
        match slot {
            Slot::All => About::All,
            Slot::Link(c) => About::Link(c),
            Slot::Level(level) => match &self.stays[stay as usize].range {
                Some(Had::Zone(z)) => {
                    About::Centre(z.centres.at(level).expect("a run of a level has one"), z.cells.into())
                }
                _ => unreachable!("a run of a level begins with a zone"),
            },
        }
    }

    /// The last frame from `from` to `to` in which they were present in a cell at most `wider` from `cell`, or `linked` to that one
    /// itself. It costs the centres they ever had near it, however often they were there.
    pub(super) fn latest(
        &self,
        cell: &CellKey,
        wider: i128,
        linked: bool,
        (from, to): (Frame, Frame),
    ) -> Option<Frame> {
        let near = self.near(cell, wider).filter_map(|spot| self.latest_of(spot, (from, to))).max();
        let of = |about: About| self.spot(&about).and_then(|spot| self.latest_of(spot, (from, to)));
        let link = if linked { of(About::Link(*cell)) } else { None };
        near.max(of(About::All)).max(link)
    }

    fn spot(&self, about: &About) -> Option<&Spot> {
        self.found.get(about).map(|i| &self.spots[*i as usize])
    }

    /// The centres on `cell`'s level from which they had a cell at most `wider` from it.
    fn near<'a>(&'a self, cell: &CellKey, wider: i128) -> impl Iterator<Item = &'a Spot> + use<'a> {
        let (cell, far) = (*cell, self.widest + wider);
        let along = move |a: usize| -> RangeInclusive<i128> { (cell.c[a] - far) >> PIECE..=(cell.c[a] + far) >> PIECE };
        let pieces = along(0).flat_map(move |x| along(1).flat_map(move |y| along(2).map(move |z| [x, y, z])));
        let spots = pieces.filter_map(move |at| self.pieces.get(&(cell.level, at))).flatten();
        spots.map(|i| &self.spots[*i as usize]).filter(move |s| match s.about {
            About::Centre(at, n) => (0..3).all(|a| (at.c[a] - cell.c[a]).abs() <= n + wider),
            _ => false,
        })
    }

    /// Of those that this one's runs were at, the last frame from `from` to `to`.
    fn latest_of(&self, spot: &Spot, (from, to): (Frame, Frame)) -> Option<Frame> {
        for r in self.back_from(spot, to) {
            // Of two stays from the same frame on the later one counts, so a run may have no frame at all.
            let last = self.last_of(r, to);
            let Some(last) = last.filter(|last| *last >= self.stays[r.first as usize].from) else { continue };
            // Whatever began before it had ended by then, too.
            return (last >= from).then_some(last);
        }
        None
    }

    /// The runs that began by `to`, the last one first.
    fn back_from(&self, spot: &Spot, to: Frame) -> impl Iterator<Item = &Run> {
        let began = |r: &(u32, u64)| self.stays[self.runs[r.0 as usize].first as usize].from <= to;
        spot.runs[..spot.runs.partition_point(began)].iter().rev().map(|r| &self.runs[r.0 as usize])
    }

    /// The last frame of a run that began by `to`, up to there. `None` before the first frame there is.
    fn last_of(&self, r: &Run, to: Frame) -> Option<Frame> {
        match r.after {
            OPEN => Some(to),
            after => self.stays[after as usize].from.0.checked_sub(1).map(|f| Frame(f).min(to)),
        }
    }

    /// The stays of a run.
    fn stays_of(&self, r: &Run) -> Span<usize> {
        r.first as usize..if r.after == OPEN { self.stays.len() } else { r.after as usize }
    }

    /// The last frame of the stay `i`, up to `to`. It may lie before its first one: then it has none.
    pub(super) fn last_frame(&self, i: usize, to: Frame) -> Frame {
        self.stays.get(i + 1).map_or(to, |next| Frame(next.from.0.saturating_sub(1)).min(to))
    }

    /// Every centre they ever had on any level, with a number of its own that stays the same while nothing is worked out again.
    pub(super) fn centres(&self) -> impl Iterator<Item = (usize, &Spot, CellKey, i128)> {
        self.spots.iter().enumerate().filter_map(|(i, s)| match s.about {
            About::Centre(c, n) => Some((i, s, c, n)),
            _ => None,
        })
    }

    /// The last frame up to `to` at which they were at `spot`.
    pub(super) fn last_at(&self, spot: &Spot, to: Frame) -> Option<Frame> {
        self.latest_of(spot, (Frame(0), to))
    }

    /// The times they were at `spot`, each as its stays, the last one first: those that began before `to`.
    pub(super) fn times(&self, spot: &Spot, to: Frame) -> impl Iterator<Item = Span<usize>> {
        self.back_from(spot, to).map(|r| self.stays_of(r))
    }

    /// The stays that began by `to` in which they were everywhere, the last one first.
    pub(super) fn everywhere(&self, to: Frame) -> impl Iterator<Item = usize> {
        let runs = self.spot(&About::All).into_iter().flat_map(move |s| self.times(s, to));
        runs.flat_map(move |r| r.rev().filter(move |i| self.stays[*i].from <= to))
    }

    /// Whether `is` holds of any time from `from` to `to` in which they had a cell at most `wider` from `cell`: with its centre, how many
    /// cells there are on every side of that, and its stays, of which some may lie outside.
    pub(super) fn any_near(
        &self,
        cell: &CellKey,
        wider: i128,
        (from, to): (Frame, Frame),
        mut is: impl FnMut(CellKey, i128, Span<usize>) -> bool,
    ) -> bool {
        self.near(cell, wider).any(|spot| {
            let About::Centre(c, n) = spot.about else { return false };
            let ends = |r: &&Run| self.last_of(r, to).is_some_and(|last| last >= from);
            self.back_from(spot, to).take_while(ends).any(|r| is(c, n, self.stays_of(r)))
        })
    }

    /// Whether they were ever linked to `cell`.
    pub(super) fn is_linked(&self, cell: &CellKey) -> bool {
        self.found.contains_key(&About::Link(*cell))
    }

    /// Whether they had `cell`, or had it at most `wider` from theirs, at every frame from `from` to `to`. `None` if they were ever linked to it: then that has to
    /// be gone through.
    pub(super) fn all_along(&self, cell: &CellKey, wider: i128, (from, to): (Frame, Frame)) -> Option<bool> {
        if from > to || cell.level > MAX_LEVEL || self.is_linked(cell) {
            return None;
        }
        Some(self.gaps(cell, wider, (from, to)).next().is_none())
    }

    /// The times from `from` to `to` in which they had no cell at most `wider` from `cell`, the last one first; a link says nothing here. Each costs
    /// the centres they had near it, and not how often they went from one to another in between.
    pub(super) fn gaps<'a>(
        &'a self,
        cell: &CellKey,
        wider: i128,
        (from, to): (Frame, Frame),
    ) -> impl Iterator<Item = (Frame, Frame)> + use<'a> {
        let near: Vec<&Spot> = self.near(cell, wider).chain(self.spot(&About::All)).collect();
        // Up to there it is still to be looked at, without that frame.
        let mut end = to.0.saturating_add(1);
        std::iter::from_fn(move || {
            // On one level they are at one place at a time, so the frames add up.
            let before = |f: u64| near.iter().map(|s| self.frames(s, f)).sum::<u64>();
            while end > from.0 {
                let until = Frame(end - 1);
                let Some(last) = near.iter().filter_map(|s| self.latest_of(s, (from, until))).max() else {
                    end = from.0;
                    return Some((from, until));
                };
                // From where on they had it all the time up to `last`.
                let (there, mut lo, mut hi) = (before(last.0 + 1), from.0, last.0);
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    if there - before(mid) == last.0 + 1 - mid {
                        hi = mid;
                    } else {
                        lo = mid + 1;
                    }
                }
                end = lo;
                if last < until {
                    return Some((last.next(), until));
                }
            }
            None
        })
    }

    /// At how many frames before `to` they were at `spot`.
    fn frames(&self, spot: &Spot, to: u64) -> u64 {
        let first = |r: &(u32, u64)| self.stays[self.runs[r.0 as usize].first as usize].from.0;
        let n = spot.runs.partition_point(|r| first(r) < to);
        spot.runs[..n].last().map_or(0, |r| {
            let after = self.runs[r.0 as usize].after;
            let end = if after == OPEN { to } else { self.stays[after as usize].from.0.min(to) };
            r.1 + (end - first(r))
        })
    }
}
