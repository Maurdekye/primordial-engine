//! When a player signs a new place: their own machine decides that from where it has them, and everybody goes by what they
//! signed. So nothing here has to come out alike anywhere else.

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL, Pos, cell_size, level_for_extent};

use super::{Centres, MARGIN};
use crate::ids::Frame;

/// A player on their way.
#[derive(Clone, Copy, Debug)]
pub struct Going {
    /// Where their head is.
    pub at: Pos,
    /// Metres in a second.
    pub speed: f64,
    /// How large they are, 1 for an ordinary player: what they make has a simulation size of so many metres.
    pub scale: f64,
}

/// The cells of a thing are 32 times as wide as it is large. The smallest a player takes part in are an eighth of their own
/// size wide: of things of 4 mm for an ordinary one.
const ORDINARY_WIDE: f64 = 32.0;
const SMALLEST_WIDE: f64 = 0.125;
/// Whoever slows down gets a level back only below two thirds of the speed at which it went: else they would drop and fetch it
/// with every step.
const SLOWER: f64 = 1.5;
/// The parts of a second between two entries.
const A_SECOND: u64 = 4;

impl Going {
    /// The smallest level to take part in: none whose cells are passed in less than a second, but always that of ordinary things.
    fn floor(&self, before: Option<i32>) -> i32 {
        let level = |wide: f64| level_for_extent(wide).unwrap_or(if wide < 1.0 { MIN_LEVEL } else { MAX_LEVEL });
        let at = |speed: f64| {
            let passed = if speed > 0.0 { level(speed) } else { MIN_LEVEL };
            passed.clamp(level(self.scale * SMALLEST_WIDE), level(self.scale * ORDINARY_WIDE))
        };
        match before {
            Some(had) if at(self.speed) <= had => at(self.speed * SLOWER).min(had),
            _ => at(self.speed),
        }
    }

    /// The cells they are in, who were in `had` before: a centre stays while they are only a little past its border.
    pub fn centres(&self, had: Option<&Centres>) -> Option<Centres> {
        let floor = self.floor(had.map(Centres::floor));
        Centres::new(floor, |level| {
            let is = self.at.cell(level)?;
            Some(had.and_then(|c| c.at(level)).filter(|c| stays(self.at, &is, c)).unwrap_or(is))
        })
    }

    /// Where they are to sign that they are at `frame`, if it is time to: something changed since `last`, and either a quarter
    /// of a second has gone by, or they are more than a cell away from where they said. So their own cell is always in the
    /// range they signed, however fast they are.
    pub fn signs(&self, last: Option<(&Centres, Frame)>, frame: Frame, hz: u32) -> Option<Centres> {
        let centres = self.centres(last.map(|(c, _)| c))?;
        let Some((had, when)) = last else { return Some(centres) };
        let far = || {
            (had.floor()..=MAX_LEVEL).any(|level| match (self.at.cell(level), had.at(level)) {
                (Some(is), Some(was)) => (0..3).any(|a| (is.c[a] - was.c[a]).abs() > 1),
                _ => true,
            })
        };
        let due = frame.0 >= when.0 + u64::from(hz) / A_SECOND;
        (centres != *had && (due || far())).then_some(centres)
    }
}

/// Whether the centre `had` stays, for somebody at `at`, which lies in the cell `is`: they are past its border by no more than
/// the margin.
fn stays(at: Pos, is: &CellKey, had: &CellKey) -> bool {
    let Some(edge) = cell_size(is.level) else { return false };
    let past = into(at, is.level);
    (0..3).all(|a| match is.c[a] - had.c[a] {
        0 => true,
        1 => past[a] <= MARGIN * edge,
        -1 => edge - past[a] <= MARGIN * edge,
        _ => false,
    })
}

/// How far into its cell of `level` a place is, along each axis, metres.
pub(super) fn into(at: Pos, level: i32) -> [f64; 3] {
    let chunk = at.chunk_index();
    let local = Pos::at_chunk(chunk).map_or([0.0; 3], |corner| (at - corner).0);
    let edge = cell_size(level).unwrap_or(f64::INFINITY);
    std::array::from_fn(|a| match u32::try_from(level) {
        Ok(up) => {
            let below = i128::from(chunk[a]) & ((1i128 << up) - 1);
            below as f64 * pe_core::coords::CHUNK + local[a]
        }
        Err(_) => local[a] % edge,
    })
}
