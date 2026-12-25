//! (Regions, steps 3 and 5) Which players need a thing at a frame, and which of them have to be told of it because they
//! couldn't work it out themselves (world-model.md 3.5b). Things that come near and actions ask the same question.
//!
//! **A bunch** is everything that can move and might act on each other in the coming step: what touches, leans on each other
//! or is linked, and what comes close enough to, in a chain, whichever of them moves. Close enough goes by the way the two make
//! in one step, never by the strip below, or a street with somebody every 20 m would be one bunch. It is needed as one: a stone that falls
//! onto a crate moves the ship under it, and a ship that rams a crate is stopped by it, so whoever has the ship needs both a
//! step before they meet.
//!
//! - **Needed** ([`Bunch::needed`]) by whoever is present in the cell of one of its members, each on its own level, and by
//!   whoever is present in a cell near it, in a strip of about 13 m. The first is what makes everybody's part right, the
//!   second gives what is told the time it takes on the way: a thing is there before it can be seen or touched.
//! - **Told** ([`told`]) are those who need it and didn't a frame ago: they couldn't work out how it got here. Both are asked
//!   of the same frame's presences, so what somebody walked up to isn't told, unless it moves before they can have it. It comes with its cell, by loading, and whoever
//!   gives a cell gives all that the newcomer needs from there on by this rule, not only what lies in it.
//! - **Fixed things** act on what moves and on nothing else, so they join no bunch. Those that a member touches, and those near
//!   one that moves, are needed by whoever needs its bunch ([`From::Fixed`]): a far ship is stopped by a rock too small to be in
//!   range, and leans on it when it has come to rest.
//!
//! So whoever needs a bunch has all that the next step of it takes, though they don't have the places it lies in, as long as
//! somebody is present there to tell them.
//!
//! Every machine that holds a bunch whole gets the same answer, since it follows from the state and the signed presences
//! alone. It costs what is in the bunch, so a caller asks for what moved.

use std::collections::BTreeSet;
use std::ops::{BitAnd, BitOr, BitOrAssign, Not};

use pe_core::coords::{CellKey, MAX_LEVEL, Pos};

use crate::presence::{MARGIN, Presences, Range};
use crate::{Frame, MemberKey};

/// Some of the players a [`Present`] knows, by their places in its order: at most 64.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Players(u64);

const _: () = assert!(crate::MAX_MEMBERS <= 64);

impl Players {
    pub const NONE: Players = Players(0);
    pub const ALL: Players = Players(u64::MAX);

    /// The one at `place`.
    ///
    /// # Panics
    /// From the 65th on.
    pub fn one(place: usize) -> Players {
        assert!(place < 64, "at most 64 players");
        Players(1 << place)
    }

    pub fn has(self, place: usize) -> bool {
        place < 64 && self.0 >> place & 1 == 1
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn count(self) -> u32 {
        self.0.count_ones()
    }

    /// Their places, ascending.
    pub fn places(self) -> impl Iterator<Item = usize> {
        (0..64).filter(move |&i| self.has(i))
    }
}

impl FromIterator<usize> for Players {
    fn from_iter<I: IntoIterator<Item = usize>>(places: I) -> Players {
        places.into_iter().fold(Players::NONE, |a, i| a | Players::one(i))
    }
}

impl BitOr for Players {
    type Output = Players;
    fn bitor(self, o: Players) -> Players {
        Players(self.0 | o.0)
    }
}

impl BitOrAssign for Players {
    fn bitor_assign(&mut self, o: Players) {
        *self = *self | o;
    }
}

impl BitAnd for Players {
    type Output = Players;
    fn bitand(self, o: Players) -> Players {
        Players(self.0 & o.0)
    }
}

impl Not for Players {
    type Output = Players;
    fn not(self) -> Players {
        Players(!self.0)
    }
}

/// Who has which cells at one frame, by the signed presences: whoever is present there, and whoever is linked to them, since a
/// script where they are asks something there. Whether time runs there is another question ([`Presences::runs`]).
pub trait Present {
    /// Whether everybody is present everywhere, as in a world without ranges: then nobody is ever told anything.
    fn everywhere(&self) -> bool;

    /// Everybody it knows of.
    fn everybody(&self) -> Players;

    /// Who has `cell`.
    fn in_cell(&self, cell: &CellKey) -> Players;

    /// Who has at least one of these cells.
    fn in_cells(&self, cells: &Cells) -> Players;

    /// Everybody, if nobody is present in `cell`: they all hold the whole domain. No time runs there, and their copies are right as long as
    /// everybody is told what comes into it.
    fn in_gap(&self, cell: &CellKey) -> Players {
        let _ = cell;
        Players::NONE
    }

    /// Since when the one at `place` has had `cell` without a break.
    fn since(&self, place: usize, cell: &CellKey) -> Option<Frame>;

    /// Who is at `place`.
    fn key(&self, place: usize) -> Option<MemberKey>;
}

/// The order in which one machine counts the players: each keeps their place for as long as it runs, whoever comes and goes.
/// Another machine's order is another one, so nothing said to others goes by it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roll(Vec<MemberKey>);

impl Roll {
    /// Everybody in `now` gets a place who has none. `false` if there was no room, and all places are given anew: whatever was
    /// noted by the old ones is void.
    pub fn take_in(&mut self, now: &Presences) -> bool {
        let new: Vec<MemberKey> = now.ranges().map(|(m, _)| *m).filter(|m| !self.0.contains(m)).collect();
        self.0.extend(new);
        if self.0.len() <= 64 {
            return true;
        }
        self.0 = now.ranges().map(|(m, _)| *m).take(64).collect();
        false
    }

    /// Whether everybody on `was` has the same place here, so that what was noted by that one holds by this one too.
    pub fn goes_on(&self, was: &Roll) -> bool {
        self.0.starts_with(&was.0)
    }

    pub fn place(&self, who: &MemberKey) -> Option<usize> {
        self.0.iter().position(|m| m == who)
    }

    pub fn key(&self, place: usize) -> Option<MemberKey> {
        self.0.get(place).copied()
    }
}

/// [`Present`] by what the players signed.
#[derive(Clone, Copy, Debug)]
pub struct Signed<'a> {
    pub now: &'a Presences,
    pub roll: &'a Roll,
    /// Only the cells that somebody has had in range since this frame or longer count.
    pub since: Option<Frame>,
    /// Whether everybody holds the whole domain. Then whoever is beside something small needs it at any speed ([`Cells::are_beside`]).
    pub whole: bool,
}

impl Signed<'_> {
    /// Whoever has a range that `is` so, or is linked to a `cell` that is, for long enough.
    fn those(&self, is: impl Fn(&Range) -> bool, cell: impl Fn(&CellKey) -> bool) -> Players {
        let long = |f: Frame| self.since.is_none_or(|by| f <= by);
        let linked = |m: &MemberKey| self.now.links(m).any(|(c, f)| cell(&c) && long(f));
        let here = self.now.ranges().filter(|(m, r)| is(r) || linked(m));
        here.filter_map(|(m, _)| self.roll.place(m)).filter(|&p| p < 64).collect()
    }
}

impl Present for Signed<'_> {
    fn everywhere(&self) -> bool {
        self.now.reach() == crate::presence::Reach::Everything
    }

    fn everybody(&self) -> Players {
        self.those(|_| true, |_| false)
    }

    fn in_cell(&self, cell: &CellKey) -> Players {
        self.those(|r| r.since(cell).is_some_and(|f| self.since.is_none_or(|by| f <= by)), |c| c == cell)
    }

    fn in_cells(&self, cells: &Cells) -> Players {
        let near = |r: &Range| match self.since {
            Some(by) if self.whole => cells.have_been_beside(r, by),
            None if self.whole => cells.are_beside(r),
            Some(by) => r.since_by(cells.level, cells.lo, cells.hi, by),
            None => cells.in_range(r),
        };
        self.those(near, |c| cells.has(c))
    }

    fn in_gap(&self, cell: &CellKey) -> Players {
        // Present is present, however short a time.
        if self.now.in_cell(cell).next().is_some() {
            return Players::NONE;
        }
        self.those(|r| self.since.is_none_or(|by| r.told_since() <= by), |c| c == cell)
    }

    fn since(&self, place: usize, cell: &CellKey) -> Option<Frame> {
        let who = self.roll.key(place)?;
        self.now.present(&who, cell).or_else(|| self.now.linked(&who, cell))
    }

    fn key(&self, place: usize) -> Option<MemberKey> {
        self.roll.key(place)
    }
}

/// A block of cells of one level, from `lo` to `hi`, both in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Cells {
    pub level: i32,
    pub lo: [i128; 3],
    pub hi: [i128; 3],
}

impl Cells {
    /// Those that the box from `lo` to `hi` meets on `level`; `None` for a level there isn't.
    pub fn around(level: i32, lo: Pos, hi: Pos) -> Option<Cells> {
        let (a, b) = (lo.cell(level)?.c, hi.cell(level)?.c);
        let axis = |f: fn(i128, i128) -> i128| std::array::from_fn(|i| f(a[i], b[i]));
        Some(Cells { level, lo: axis(i128::min), hi: axis(i128::max) })
    }

    pub fn has(&self, cell: &CellKey) -> bool {
        cell.level == self.level && (0..3).all(|a| (self.lo[a]..=self.hi[a]).contains(&cell.c[a]))
    }

    /// Whether any of them is in range `r`.
    pub fn in_range(&self, r: &Range) -> bool {
        let own = r.span(self.level).map(|(lo, hi)| Cells { level: self.level, lo, hi });
        r.is_everywhere() || own.is_some_and(|c| c.meets(self))
    }

    /// The same where everybody holds the whole domain, and so has what is small as well while they walk: on the levels below the smallest that `r` takes part in, they are in
    /// the cell that they are in on that one.
    pub fn are_beside(&self, r: &Range) -> bool {
        let floor = r.floor();
        if self.level >= floor {
            return self.in_range(r);
        }
        let up = floor - self.level;
        r.centre(floor).is_some_and(|c| (0..3).all(|a| (self.lo[a] >> up..=self.hi[a] >> up).contains(&c.c[a])))
    }

    /// Whether [`Self::are_beside`] has held of whoever has this range since `by` without a break, as far as that can be told: whoever walks doesn't have any small cell for
    /// long. So it goes by the larger ones too. Whoever has had one of those in range for that long was never farther from it than their range goes, so if that far
    /// around it all is in these cells, they were always beside them. What is said here of somebody who signs places they aren't in may be wrong, to their own loss.
    pub fn have_been_beside(&self, r: &Range, by: Frame) -> bool {
        if r.is_everywhere() || r.since_by(self.level, self.lo, self.hi, by) {
            return r.since_by(self.level, self.lo, self.hi, by);
        }
        for level in r.floor().max(self.level + 1)..=MAX_LEVEL {
            let up = level - self.level;
            let Some(n) = r.span(level).map(|(lo, hi)| (hi[0] - lo[0]) / 2).filter(|_| up < 32) else { return false };
            let edge = 1i128 << up;
            // On each level the centre is at most a part of a cell behind them ([`MARGIN`]): on this one, and on the one that they were in these cells on.
            let far = n * edge + (2.0 * MARGIN * edge as f64).ceil() as i128;
            let (lo, hi) = (self.lo.map(|x| (x + far + edge - 1) >> up), self.hi.map(|x| ((x + 1 - far) >> up) - 1));
            if (0..3).any(|a| self.hi[a] + 1 - self.lo[a] < 2 * far + edge) {
                return false;
            }
            if (0..3).all(|a| lo[a] <= hi[a]) && r.since_by(level, lo, hi, by) {
                return true;
            }
        }
        false
    }

    /// Whether the two have a cell in common.
    pub fn meets(&self, other: &Cells) -> bool {
        self.level == other.level && (0..3).all(|a| self.lo[a] <= other.hi[a] && other.lo[a] <= self.hi[a])
    }
}

/// Where a bunch is, as far as it matters who needs it ([module docs](self)). Many members share a cell, so it is small
/// even for a large heap.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bunch {
    /// The cells its members lie in.
    cells: BTreeSet<CellKey>,
    /// The cells near them, each member's on its own level.
    near: BTreeSet<Cells>,
}

impl Bunch {
    /// A member in `cell`. Whoever is present in a cell that the box from `lo` to `hi` meets needs it too: its own box, and the
    /// strip around it.
    pub fn add(&mut self, cell: CellKey, lo: Pos, hi: Pos) {
        self.cells.insert(cell);
        // One that reaches nowhere but into its own cell adds nothing by it.
        let own = Cells { level: cell.level, lo: cell.c, hi: cell.c };
        self.near.extend(Cells::around(cell.level, lo, hi).filter(|c| *c != own));
    }

    /// Makes it one with `other`: what the two may do to each other within one step decides it, not the strip
    /// ([module docs](self)).
    pub fn join(&mut self, other: &Bunch) {
        self.cells.extend(&other.cells);
        self.near.extend(&other.near);
    }

    /// The cells its members lie in.
    pub fn cells(&self) -> impl Iterator<Item = &CellKey> {
        self.cells.iter()
    }

    /// Whether somebody with this range, who is linked to these cells besides, needs it. `whole`: [`Signed::whole`].
    pub fn needed_in(&self, r: &Range, links: &[CellKey], whole: bool) -> bool {
        let near = |c: &Cells| if whole { c.are_beside(r) } else { c.in_range(r) };
        self.cells.iter().any(|c| r.holds(c) || links.contains(c))
            || self.near.iter().any(|c| near(c) || links.iter().any(|l| c.has(l)))
    }

    /// Who needs it: whoever is near it, and everybody where nobody is present in a cell that one of its members lies in. Only the former work out what
    /// becomes of it ([`From::Ran`]).
    pub fn needed(&self, by: &(impl Present + ?Sized)) -> Players {
        self.cells.iter().fold(self.near(by), |all, c| all | by.in_gap(c))
    }

    /// Who has it in range, or it is so near that it may come there: they compute it.
    pub fn near(&self, by: &(impl Present + ?Sized)) -> Players {
        let mut out = Players::NONE;
        for c in &self.cells {
            out |= by.in_cell(c);
        }
        for c in &self.near {
            out |= by.in_cells(c);
        }
        out
    }
}

/// Where a thing was a frame ago, for who had it then and so can have worked out what became of it.
#[derive(Clone, Copy, Debug)]
pub enum From<'a> {
    /// In this bunch, or made by something in it.
    Bunch(&'a Bunch),
    /// In this bunch, which these had besides: they were near it before and keep it a little longer than they need it, so that
    /// what rocks back and forth at an edge isn't told each time.
    Kept(&'a Bunch, Players),
    /// The same for something that ran in the last step, though it may have been where nobody is: whoever isn't near doesn't work it out, and has it
    /// as it was when they were told of it. That says that it runs, so they don't take it for right.
    Ran(&'a Bunch, Players),
    /// Fixed, in `cell`, and near something in the bunch `by` that moved, if any.
    Fixed { cell: CellKey, by: Option<&'a Bunch> },
    /// An action made it or put it here, and whoever needs it now got that action.
    Action,
}

impl From<'_> {
    /// Who had it then.
    /// `by`: whoever has had a place in range long enough to have all of it.
    pub fn had(&self, by: &(impl Present + ?Sized)) -> Players {
        match self {
            From::Bunch(b) => b.needed(by),
            From::Kept(b, also) => b.needed(by) | *also,
            From::Ran(b, also) => b.near(by) | *also,
            From::Fixed { cell, by: near } => {
                by.in_cell(cell) | by.in_gap(cell) | near.map_or(Players::NONE, |b| b.near(by))
            }
            From::Action => Players::ALL,
        }
    }

    /// Who knows how it is now without having worked it out, if by now it `runs` or not: whoever had it, and has been told that it runs, if it goes on
    /// doing so.
    fn knew(&self, runs: bool, by: &(impl Present + ?Sized)) -> Players {
        match self {
            From::Ran(b, also) if runs => b.needed(by) | *also,
            From::Bunch(_) | From::Kept(..) if runs => Players::NONE,
            _ => self.had(by),
        }
    }
}

/// Whose state of a thing in `cell` goes over the line, of all in `tellers`: whoever has been present there longest, and of two
/// the one with the lower key. It saves traffic and gives nobody a right: everybody tells what they have by its hash.
pub fn speaker(by: &(impl Present + ?Sized), tellers: Players, cell: &CellKey) -> Option<usize> {
    let since = |p: usize| (by.since(p, cell).unwrap_or(Frame(u64::MAX)), by.key(p));
    tellers.places().min_by_key(|&p| since(p))
}

/// Who has to be told of things that go together, now in the bunch `now` or fixed near something in it that moves: those who
/// need them and lacked one of them a frame ago. `was`: where each of them was then; `by`: the presences of the present frame.
///
/// `long`: the same, but only by the places that somebody has had in range long enough to have loaded them. What moves in one
/// that is newer they are told, or a ball could roll from a place that isn't here yet into one that is.
///
/// `runs`: whether time ran for them in the last step, and does in the next one. Where nobody is, nobody but those who are near work that out. So all the others are
/// told as it comes there, as it begins to run there, and as it stands again.
pub fn told<'a>(
    [by, long]: [&(impl Present + ?Sized); 2],
    was: impl IntoIterator<Item = From<'a>>,
    now: &Bunch,
    runs: bool,
) -> Players {
    if by.everywhere() {
        return Players::NONE;
    }
    let near = now.near(by);
    let far = now.needed(by) & !near;
    let (mut had, mut knew) = (near, far);
    for w in was {
        if (had | knew).is_empty() {
            break;
        }
        had = had & w.had(long);
        knew = knew & w.knew(runs, long);
    }
    (near & !had) | (far & !knew)
}

#[cfg(test)]
mod tests;
