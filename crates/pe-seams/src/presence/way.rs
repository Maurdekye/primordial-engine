//! One player's way since the session began, found by the place: whoever asks who was in a cell looks only at what this player
//! signed near it, however long the session has lasted.
//!
//! While a player walks, most of the cells they are in stay the same: on a larger level for minutes or hours. So for each level
//! there is one [`Run`] for as long as its centre stays, and they are kept by pieces of space of [`PIECE`] cells a side.

use std::collections::BTreeMap;
use std::ops::{Deref, RangeInclusive};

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

/// Where a run is found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Piece {
    /// Everywhere.
    All,
    /// Their cell on this level lies in this piece of space.
    Space(i32, [i128; 3]),
    Link(CellKey),
}

#[derive(Clone, Copy, Debug)]
struct Run {
    what: What,
    /// The stay it begins with, and the first one after it, or [`OPEN`].
    first: u32,
    after: u32,
}

/// All stays of one player, by frame.
#[derive(Clone, Debug, Default)]
pub(super) struct Way {
    stays: Vec<Stay>,
    /// By their first stay.
    runs: Vec<Run>,
    /// Which runs there are in each, in order.
    pieces: QuickMap<Piece, Vec<u32>>,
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
                let piece = self.piece_of(slot, run);
                let runs = self.pieces.get_mut(&piece).expect("it was put in one");
                runs.pop();
                if runs.is_empty() {
                    self.pieces.remove(&piece);
                }
                self.open.remove(&slot);
                self.runs.pop();
            } else {
                self.runs[run as usize].after = OPEN;
                self.open.insert(slot, run);
            }
        }
        self.stays.truncate(n);
    }

    fn begin(&mut self, what: What, stay: u32) {
        let run = self.runs.len() as u32;
        self.runs.push(Run { what, first: stay, after: OPEN });
        let slot = self.slot(run);
        let piece = self.piece_of(slot, run);
        self.pieces.entry(piece).or_default().push(run);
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

    fn piece_of(&self, slot: Slot, run: u32) -> Piece {
        match slot {
            Slot::All => Piece::All,
            Slot::Link(c) => Piece::Link(c),
            Slot::Level(level) => {
                let (centre, _) = self.centre(&self.runs[run as usize], level).expect("a run of a level has one");
                Piece::Space(level, centre.c.map(|x| x >> PIECE))
            }
        }
    }

    /// The cell they were in on `level` through that run, and how many they had on a side.
    fn centre(&self, r: &Run, level: i32) -> Option<(CellKey, i128)> {
        match &self.stays[r.first as usize].range {
            Some(Had::Zone(z)) => Some((z.centres.at(level)?, z.cells.into())),
            _ => None,
        }
    }

    /// The last frame from `from` to `to` in which they were present in a cell at most `wider` from `cell`, or `linked` to that one
    /// itself.
    pub(super) fn latest(
        &self,
        cell: &CellKey,
        wider: i128,
        linked: bool,
        (from, to): (Frame, Frame),
    ) -> Option<Frame> {
        let is_near = |r: &Run| match r.what {
            What::Level(level) => {
                i32::from(level) == cell.level
                    && self
                        .centre(r, cell.level)
                        .is_some_and(|(at, n)| (0..3).all(|a| (at.c[a] - cell.c[a]).abs() <= n + wider))
            }
            What::All => true,
            What::Link(_) => self.stays[r.first as usize].links.as_ref().is_some_and(|l| l.since(cell).is_some()),
        };
        let of = |piece: Piece| self.latest_of(&piece, is_near, (from, to));
        let far = self.widest + wider;
        let along = |a: usize| -> RangeInclusive<i128> { (cell.c[a] - far) >> PIECE..=(cell.c[a] + far) >> PIECE };
        let pieces = along(0).flat_map(|x| along(1).flat_map(move |y| along(2).map(move |z| [x, y, z])));
        let near = pieces.filter_map(|at| of(Piece::Space(cell.level, at))).max();
        let link = if linked { of(Piece::Link(*cell)) } else { None };
        near.max(of(Piece::All)).max(link)
    }

    /// The same of one piece. Its runs of one level follow one another, so from the back the first that counts is the last.
    fn latest_of(&self, piece: &Piece, counts: impl Fn(&Run) -> bool, (from, to): (Frame, Frame)) -> Option<Frame> {
        let runs = self.pieces.get(piece)?;
        let first = |run: &u32| self.stays[self.runs[*run as usize].first as usize].from;
        let runs = &runs[..runs.partition_point(|r| first(r) <= to)];
        for run in runs.iter().rev() {
            let r = &self.runs[*run as usize];
            // Of two stays from the same frame on the later one counts, so a run may have no frame at all.
            let last = match r.after {
                OPEN => Some(to),
                after => self.stays[after as usize].from.0.checked_sub(1).map(|f| Frame(f).min(to)),
            };
            let Some(last) = last.filter(|last| *last >= first(run)) else { continue };
            if last < from {
                // Whatever began before it had ended by then, too.
                return None;
            }
            if counts(r) {
                return Some(last);
            }
        }
        None
    }
}
