//! What a machine loads next, whom it asks and what it lets go ([`Loading`]): without side effects, from where its player is
//! and who else is where. The fetching itself is pe-diverge's.
//!
//! - **One cell more than the range is wanted, and two more are kept.** So nobody who goes back and forth at a border fetches
//!   and drops. Small ones stay with the larger one around them, as long as nobody else was there.
//! - **Whoever is fast wants what lies ahead,** as far as they get in twice the time a cell takes to come, and less to the
//!   sides.
//! - **First comes the ground they stand on,** then what moves, then everything by its size over its distance: large things
//!   before small ones. Where loading can't keep up, small ones are what is missing.

use pe_core::Offset;
use pe_core::coords::{CellKey, Pos, cell_size};

use super::{Presences, Reach, SMALL, Trail};
use crate::ids::{Frame, MemberKey};

/// The player, and all it takes to say what they need.
#[derive(Clone, Copy)]
pub struct Loading<'a> {
    pub who: MemberKey,
    /// Where they are now, not where they were when the last answer was asked for.
    pub at: Pos,
    /// Metres in a second.
    pub velocity: Offset,
    /// How long a cell takes from asking to being here, seconds, lately.
    pub takes: f64,
    pub frame: Frame,
    pub presences: &'a Presences,
    pub trail: &'a Trail,
    /// Around each large thing that this machine has and that moves far from here, how far it gets while a cell loads: from
    /// the lowest corner to the highest. What lies there and nobody is present to tell of is loaded too.
    pub far: &'a [(Pos, Pos)],
    /// Cells wherever they are that are wanted each by itself, since a script here may ask for something in them. `true`: it has
    /// asked and waits, so that one comes before what is only seen. The others come last.
    pub alone: &'a [(CellKey, bool)],
}

/// What is within so many metres of an ordinary player comes first of all.
pub const GROUND: f64 = 16.0;
/// How many cells more than the range are wanted, and kept.
const WANTED: i128 = super::RING as i128;
const KEPT: i128 = 2;

/// Something that isn't here yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lack {
    /// The cell, or the cube with everything in it.
    pub cube: CellKey,
    /// Whether something moves there, as far as somebody said.
    pub moves: bool,
}

/// Whom to ask for a cell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Whom {
    /// For its state, the first one first. Whoever hasn't got it whole says so and sends nothing. Empty if nobody in the
    /// session has ever been there: then a keeper has it, or nobody.
    pub state: Vec<MemberKey>,
    /// For what came into it since then: everybody who was there or next door.
    pub told: Vec<MemberKey>,
}

impl Loading<'_> {
    /// Whether `cube` is to be here, a cell or a cube with all in it. Smaller cells are only wanted where larger ones are.
    pub fn wants(&self, cube: &CellKey) -> bool {
        self.within(cube, WANTED) || self.ahead(cube) || self.around_far(cube) || self.is_alone(cube)
    }

    /// Whether nothing further out than the ring is wanted: they stand still, and nothing of theirs moves far away.
    pub fn only_around(&self) -> bool {
        self.far.is_empty() && self.velocity.0.iter().all(|v| (v * 2.0 * self.takes).abs() < 0.01)
    }

    /// Whether `cell`, which is here, stays. One below [`SMALL`] outside the ring only [as long as it is right](Self::is_small_and_right): it doesn't
    /// count there ([`Presences::counts`]), so nobody would find out that somebody else came by and changed something in it.
    pub fn keeps(&self, cell: &CellKey) -> bool {
        self.within(cell, if cell.level < SMALL { WANTED } else { KEPT })
            || self.ahead(cell)
            || self.around_far(cell)
            || self.is_alone(cell)
            || self.is_small_and_right(cell)
    }

    /// Small cells stay as long as the one of [`SMALL`] around them does, or the larger one that whoever is fast signs last: how small the cells are that a
    /// player signs goes by their speed, so else all the small ones would go whenever somebody sets out, and where they stop nobody would have
    /// them any more.
    ///
    /// **Only while nobody else has the cell of [`super::ORDINARY`] around them,** or gets it with their next step ([`super::RING`]): what this player kept and doesn't
    /// sign, nobody tells the others of, and a crate in that cell that runs into it would lie elsewhere for them (@chunks-reviewer). And only as long as nobody else can
    /// have changed anything there since this player had it.
    fn is_small_and_right(&self, cell: &CellKey) -> bool {
        let Some(centres) = self.presences.range(&self.who).and_then(|r| r.centres()) else { return false };
        let level = SMALL.max(centres.floor());
        if cell.level >= level {
            return false;
        }
        let around = CellKey { level, c: cell.c.map(|c| c >> (level - cell.level)) };
        let ordinary = level.max(super::ORDINARY);
        let large = CellKey { level: ordinary, c: cell.c.map(|c| c >> (ordinary - cell.level)) };
        let others = || self.presences.ranges().filter(|(m, _)| **m != self.who);
        let theirs = others().any(|(_, r)| r.ring_since(&large).is_some())
            || self.presences.holding(&large).any(|h| h.who != self.who);
        if theirs || !self.within(&around, KEPT) {
            return false;
        }
        // Whoever has never signed it has it from when the domain was there whole for everybody.
        let had = self.trail.last_by(&self.who, cell, self.frame.next()).unwrap_or(Frame(0));
        !self.trail.is_old(cell, &self.who, self.presences, (had, self.frame))
    }

    fn is_alone(&self, cube: &CellKey) -> bool {
        self.alone.iter().any(|(c, _)| c == cube)
    }

    fn cells(&self) -> Option<i128> {
        match self.presences.reach() {
            Reach::Everything | Reach::All => None,
            Reach::Cells(n) => Some(n.into()),
        }
    }

    /// Whether it is in the range that they signed, or `more` cells from it.
    fn within(&self, cube: &CellKey, more: i128) -> bool {
        let (Some(n), Some(r)) = (self.cells(), self.presences.range(&self.who)) else { return true };
        if r.is_everywhere() || cell_size(cube.level).is_none() {
            return true;
        }
        r.centre(cube.level).is_some_and(|c| (0..3).all(|a| (c.c[a] - cube.c[a]).abs() <= n + more))
    }

    /// Whether they come near it while two cells load, one after the other. To the sides one cell less than the range counts. None below [`SMALL`]: nobody
    /// would say what changes there before it is in the ring. Of those, whoever passes them signs none that they are through in less than a second.
    fn ahead(&self, cube: &CellKey) -> bool {
        let (Some(n), Some(r)) = (self.cells(), self.presences.range(&self.who)) else { return true };
        let (Some(edge), true) = (cell_size(cube.level), cube.level >= r.floor().max(SMALL)) else { return false };
        let way = self.velocity.0.map(|v| v * 2.0 * self.takes);
        let aside = (n - 1).max(1) as f64 * edge;
        let Some((lo, hi)) = from_here(self.at, cube) else { return false };
        // Where along the way they are within the cube made larger by that, axis by axis.
        let (mut first, mut last) = (0.0f64, 1.0f64);
        for a in 0..3 {
            let (lo, hi) = (lo[a] - aside, hi[a] + aside);
            if way[a] == 0.0 {
                if lo > 0.0 || hi < 0.0 {
                    return false;
                }
            } else {
                let (x, y) = (lo / way[a], hi / way[a]);
                (first, last) = (first.max(x.min(y)), last.min(x.max(y)));
            }
        }
        first <= last
    }

    /// Whether a large thing of theirs that is far away comes to it, and nobody is there who tells of it. Not to small cells in
    /// nobody's ring ([`Presences::counts_to`]): a look is complete without those, nobody gives them and nothing stands in for them, so they would be
    /// asked for for good.
    fn around_far(&self, cube: &CellKey) -> bool {
        if !self.presences.counts_to(&self.who, cube) {
            return false;
        }
        let meets = |(lo, hi): &(Pos, Pos)| {
            let (Some(a), Some(b)) = (lo.cell(cube.level), hi.cell(cube.level)) else { return true };
            (0..3).all(|i| (a.c[i]..=b.c[i]).contains(&cube.c[i]))
        };
        self.far.iter().any(meets) && self.presences.in_cell(cube).all(|(m, _)| m == self.who)
    }

    /// What of `lacks` to ask for, the first first; what isn't wanted is left out.
    pub fn first(&self, lacks: impl IntoIterator<Item = Lack>) -> Vec<Lack> {
        let mut all: Vec<((u8, f64), Lack)> = lacks
            .into_iter()
            .filter(|l| self.wants(&l.cube))
            .map(|l| {
                let away = self.away(&l.cube);
                let rank = match cell_size(l.cube.level) {
                    _ if away <= GROUND => (0, away),
                    _ if l.moves && self.within(&l.cube, 0) => (1, away),
                    _ if self.alone.contains(&(l.cube, true)) => (1, 0.0),
                    _ if self.alone.contains(&(l.cube, false)) => (3, away),
                    // The one that looks largest first.
                    Some(edge) => (2, away / edge),
                    None => (2, 0.0),
                };
                (rank, l)
            })
            .collect();
        // Of two alike, always the same one first.
        let place = |l: &Lack| (std::cmp::Reverse(l.cube.level), l.cube.c);
        all.sort_by(|((a, x), l), ((b, y), m)| a.cmp(b).then(x.total_cmp(y)).then_with(|| place(l).cmp(&place(m))));
        all.into_iter().map(|(_, l)| l).collect()
    }

    /// Whether some of `cube` is what they stand on or could touch next.
    pub fn is_near(&self, cube: &CellKey) -> bool {
        self.is_within(cube, GROUND)
    }

    /// Whether some of `cube` is no further from them than that.
    pub fn is_within(&self, cube: &CellKey, metres: f64) -> bool {
        self.away(cube) <= metres
    }

    /// How far it is to the nearest point of `cube`, metres.
    fn away(&self, cube: &CellKey) -> f64 {
        let Some((lo, hi)) = from_here(self.at, cube) else { return 0.0 };
        let d = |a: usize| lo[a].max(-hi[a]).max(0.0);
        (0..3).map(|a| d(a) * d(a)).sum::<f64>().sqrt()
    }

    /// Whom to ask for `cell`.
    ///
    /// Whoever has been there longest has had the most time to get it whole; then those who are only linked to it. Where nobody
    /// has it, the last ones who had. And as
    /// something may have come in from a cell beside it since, everybody who was there or next door is asked for that.
    pub fn whom(&self, cell: &CellKey) -> Whom {
        let others = |m: &MemberKey| *m != self.who;
        let holding = self.presences.holding(cell).filter(|h| others(&h.who));
        let mut here: Vec<(bool, Frame, MemberKey)> = holding.map(|h| (h.linked, h.since, h.who)).collect();
        here.sort_unstable();
        let (state, since): (Vec<MemberKey>, Frame) = if here.is_empty() {
            // Not this player, who may be there already without having it.
            let last = self.trail.last_others(&self.who, cell, self.frame);
            (last.iter().map(|(m, _)| *m).collect(), last.first().map_or(Frame(0), |(_, f)| *f))
        } else {
            (here.iter().map(|(.., m)| *m).collect(), here[0].1)
        };
        let near = self.trail.next_door(cell, since, self.frame);
        Whom { state, told: near.into_iter().filter(others).collect() }
    }
}

/// The lowest and the highest corner of `cube` as seen from `at`, metres; `None` for the cube that holds everything.
fn from_here(at: Pos, cube: &CellKey) -> Option<([f64; 3], [f64; 3])> {
    let (edge, is) = (cell_size(cube.level)?, at.cell(cube.level)?);
    let into = super::going::into(at, cube.level);
    let lo: [f64; 3] = std::array::from_fn(|a| (cube.c[a] - is.c[a]) as f64 * edge - into[a]);
    Some((lo, lo.map(|x| x + edge)))
}
