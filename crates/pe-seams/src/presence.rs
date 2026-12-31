//! Who is in range of which cell, and since when (world-model.md 3.5b).
//!
//! **A player signs where they are:** the cell they are in, for every level from the smallest they take part in
//! ([`Centres`]). Their range is that cell and as many on every side as the world says ([`Reach`]). It counts as signed,
//! whatever anybody finds out later about where their body was, since not everybody has the body.
//!
//! - **[`Presences`]: everybody at one frame.** The world keeps it as a table. It follows from the entries up to that frame
//!   alone, in whatever order they came in.
//! - **[`Trail`]: every frame since the session began,** for places that everybody has left and for frames older than any kept
//!   state. It is no state: never hashed.
//!
//! **An end has two frames.** Time ran because of whoever is gone only as far as anybody can tell what happened there
//! ([`Presences::end`]). What they did after that still counts, until the entry that takes them out. So there are two
//! questions: who is [present](Presences::present), by which time runs, and who [may act](Presences::may_act).
//!
//! **A player may be linked to cells elsewhere** ([`Presences::link`]), since a script where they are asks something there. They
//! have those cells and are told what happens in them, but no time runs there because of them, and they may not act there. So
//! whoever asks who has a cell takes [`Presences::holding`].
//!
//! **In a world of "everything"** nobody signs any of this and everybody is present everywhere.
//!
//! It costs by the players and the levels, never by what is in the cells.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::{CHUNK_EXP, CellKey, MAX_LEVEL, MIN_LEVEL, Offset, Pos, cell_size};

use crate::cubes::is_cube;
use crate::ids::{Frame, MemberKey};
use crate::statement::Gap;

mod going;
mod loading;
mod untold;
pub mod walking;
mod way;

pub use going::Going;
pub use loading::{GROUND, Lack, Loading, Whom};
pub use untold::Untold;
pub use walking::Zone;
use way::Way;

/// How far a player's range goes: a setting of the world. The cells don't change with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reach {
    /// A world without ranges, there whole for everybody and signed as one. No domain is opened so any more; tests are.
    #[default]
    Everything,
    /// Everybody is present everywhere. The domain goes by cells like any other, only that nobody is ever elsewhere.
    All,
    /// This many cells on every side of the one a player is in, 1 or more.
    Cells(u32),
}

/// What a thing of the least size that counts, 1 m from its middle, has across, metres by one thousandth of a degree, in millimetres: so far away it looks as large as an
/// angle, times that angle.
const MM_BY_ANGLE: u32 = 114_591_559;
/// A range covers so many millimetres less than its cells: how far past its cell's border somebody may be before they sign that ([`MARGIN`] of a cell of
/// [`ORDINARY`]), and how far they get until it counts.
const PAST_MM: u32 = 4_000 + 1_750;
/// How wide the cells of [`ORDINARY`] are, millimetres.
const ORDINARY_MM: u32 = 32_000;

impl Reach {
    /// The smallest angle at which a thing is there in a new domain, thousandths of a degree across its whole width.
    pub const NEW_ANGLE: u32 = 1_000;
    /// The largest that a domain or a player may have.
    pub const MOST_ANGLE: u32 = 15_000;
    /// What tests take that don't care, and what lies around somebody of whom nothing else is known.
    pub const NEAR: Reach = Reach::Cells(2);
    pub const FAR: Reach = Reach::Cells(4);

    /// The most cells that a range goes. What is looked at for each range is a block of cells, so it grows with the third power of this.
    pub const MOST: u32 = 8;

    /// The range in which everything lies that looks at least `angle` thousandths of a degree wide to a player, 0 for all there is: **the one rule from angles to cells**
    /// (world-model.md 3.5b). It is the same for every size, since the cells grow with the things in them. All machines go by it, so it is part of the format. Where that
    /// takes more than [`Reach::MOST`] cells everything is in range, and what is drawn still ends at the angle.
    pub const fn of_angle(angle: u32) -> Reach {
        if angle == 0 {
            return Reach::All;
        }
        match (MM_BY_ANGLE / angle + PAST_MM).div_ceil(ORDINARY_MM) {
            n if n > Reach::MOST => Reach::All,
            n => Reach::Cells(n),
        }
    }

    /// The smallest angle for which `cells` cells are enough, 0 for more than [`Reach::MOST`].
    pub const fn angle_of(cells: u32) -> u32 {
        if cells == 0 || cells > Reach::MOST { 0 } else { MM_BY_ANGLE / (ORDINARY_MM * cells - PAST_MM) + 1 }
    }

    /// What comes next on the way from this range to `to`: one cell more on every side, or all of it at once if it is no wider. A place that somebody comes to is woken by itself, so where the
    /// range grows not all of a domain does at once.
    pub fn towards(self, to: Reach) -> Reach {
        match (self, to) {
            (Reach::Cells(n), Reach::All) if n < Reach::MOST => Reach::Cells(n + 1),
            (Reach::Cells(n), Reach::Cells(m)) if n < m => Reach::Cells(n + 1),
            _ => to,
        }
    }

    pub fn valid(self) -> bool {
        !matches!(self, Reach::Cells(n) if n == 0 || n > Reach::MOST)
    }
}

/// How many levels have numbers ([`Centres::number`]).
const NUMBERED: u32 = 32;
/// And how many cells on every side. An action in one that is farther names no place, and goes to everybody.
pub const NUMBERED_CELLS: i8 = Reach::MOST as i8;

/// How far away first, then along x, y and z.
fn step_key(by: &[i8; 3]) -> (i8, [i8; 3]) {
    (by.iter().map(|x| x.saturating_abs()).max().unwrap_or(0), *by)
}

/// The ways to all cells that far around one, in the order of [`step_key`].
fn steps() -> &'static [[i8; 3]] {
    static ALL: std::sync::OnceLock<Vec<[i8; 3]>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let far = -NUMBERED_CELLS..=NUMBERED_CELLS;
        let mut all: Vec<[i8; 3]> = far
            .clone()
            .flat_map(|x| {
                far.clone().flat_map({
                    let far = far.clone();
                    move |y| far.clone().map(move |z| [x, y, z])
                })
            })
            .collect();
        all.sort_unstable_by_key(step_key);
        all
    })
}

/// The cell of `level` around `cell`, itself at its own level.
fn around(cell: &CellKey, level: i32) -> CellKey {
    CellKey { level, c: cell.c.map(|c| c >> (level - cell.level)) }
}

/// The cells a player is in, one for each level from their smallest up to the largest there is: what they sign.
///
/// A centre stays a little past its cell's border, so nobody's range flickers. So the cell of one level need not lie in that
/// of the next: where it does, only the smaller one is written down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Centres {
    /// By level. Each stands for the levels up to the next one, by the cells around it. Shared by all that keep them.
    cells: Arc<[CellKey]>,
}

/// The most cells one [`Centres`] may name.
const MOST_CELLS: usize = 32;

/// Whether somebody in the cells `below` can be in `c` as well: a centre stays behind by less than a cell, so the cell of a larger
/// level is the one around theirs or beside it.
fn is_about(below: &[CellKey], c: &CellKey) -> bool {
    below.iter().all(|b| {
        let is = around(b, c.level).c;
        (0..3).all(|a| (is[a] - c.c[a]).abs() <= 1)
    })
}

impl Centres {
    /// The cell `of` each level from `floor` on; `None` if one of them isn't a cell of that level, if they aren't all about one
    /// place, or if too many are named.
    pub fn new(floor: i32, of: impl Fn(i32) -> Option<CellKey>) -> Option<Centres> {
        if !(MIN_LEVEL..=MAX_LEVEL).contains(&floor) {
            return None;
        }
        let mut cells: Vec<CellKey> = Vec::new();
        for level in floor..=MAX_LEVEL {
            let c = of(level)?;
            if c.level != level || !is_cube(&c) {
                return None;
            }
            if cells.last().is_none_or(|below| around(below, level) != c) {
                if !is_about(&cells, &c) {
                    return None;
                }
                cells.push(c);
            }
        }
        (cells.len() <= MOST_CELLS).then_some(Centres { cells: cells.into() })
    }

    /// The cells that hold `pos`.
    pub fn of(pos: Pos, floor: i32) -> Option<Centres> {
        Centres::new(floor, |level| pos.cell(level))
    }

    /// The smallest level the player takes part in: of what lies on smaller ones, they have nothing.
    pub fn floor(&self) -> i32 {
        self.cells[0].level
    }

    /// The cell they are in on `level`; `None` below [`Self::floor`] and past the largest level.
    pub fn at(&self, level: i32) -> Option<CellKey> {
        if level > MAX_LEVEL {
            return None;
        }
        self.cells.iter().rev().find(|c| c.level <= level).map(|c| around(c, level))
    }

    /// A number for each cell that is at most [`NUMBERED_CELLS`] cells from the one they are in on its level, on the 32 levels from
    /// their smallest up: the nearer, the smaller. It doesn't depend on how far their range goes. `None` for any other.
    pub fn number(&self, cell: &CellKey) -> Option<u32> {
        let (up, c) =
            (u32::try_from(cell.level - self.floor()).ok().filter(|up| *up < NUMBERED)?, self.at(cell.level)?.c);
        let mut by = [0; 3];
        for a in 0..3 {
            by[a] = i8::try_from(cell.c[a].checked_sub(c[a])?).ok()?;
        }
        let n = steps().binary_search_by_key(&step_key(&by), step_key).ok()?;
        Some(n as u32 * NUMBERED + up)
    }

    /// The cell with this [`number`](Self::number).
    pub fn numbered(&self, number: u32) -> Option<CellKey> {
        let level = self.floor() + (number % NUMBERED) as i32;
        let (c, by) = (self.at(level)?.c, steps().get((number / NUMBERED) as usize)?);
        let mut out = CellKey { level, c };
        for (c, by) in out.c.iter_mut().zip(by) {
            *c = c.checked_add(i128::from(*by))?;
        }
        Some(out)
    }

    /// `how many cells u8`, then each by level: `level i8 ‖ x, y, z`, each a zigzag LEB128 varint.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.cells.len() as u8);
        for c in self.cells.iter() {
            out.push(c.level as i8 as u8);
            c.c.iter().for_each(|x| write_varint(out, *x));
        }
    }

    /// Reads [`Self::encode`]'s bytes from the front of `b`. `None` for anything it wouldn't write.
    pub fn decode(b: &mut &[u8]) -> Option<Centres> {
        let (&n, mut rest) = b.split_first()?;
        if n == 0 || usize::from(n) > MOST_CELLS {
            return None;
        }
        let mut cells: Vec<CellKey> = Vec::with_capacity(n.into());
        for _ in 0..n {
            let (&level, r) = rest.split_first()?;
            rest = r;
            let level = i32::from(level as i8);
            let c = CellKey { level, c: [read_varint(&mut rest)?, read_varint(&mut rest)?, read_varint(&mut rest)?] };
            let follows = cells.last().is_none_or(|below| below.level < level && around(below, level) != c);
            if !(MIN_LEVEL..=MAX_LEVEL).contains(&level) || !is_cube(&c) || !follows || !is_about(&cells, &c) {
                return None;
            }
            cells.push(c);
        }
        *b = rest;
        Some(Centres { cells: cells.into() })
    }
}

/// Writes a cell's coordinate: a zigzag LEB128 varint, as [`Pos::encode`] has them.
pub fn write_varint(out: &mut Vec<u8>, v: i128) {
    let mut z = ((v << 1) ^ (v >> 127)) as u128;
    while z > 0x7f {
        out.push((z & 0x7f) as u8 | 0x80);
        z >>= 7;
    }
    out.push(z as u8);
}

/// Reads [`write_varint`]'s bytes from the front of `b`; `None` for a longer way to write the same.
pub fn read_varint(b: &mut &[u8]) -> Option<i128> {
    let mut z = 0u128;
    for shift in (0..128).step_by(7) {
        let (&byte, rest) = b.split_first()?;
        *b = rest;
        let part = u128::from(byte & 0x7f);
        if part.checked_shl(shift)? >> shift != part {
            return None;
        }
        z |= part << shift;
        if byte < 0x80 {
            // The shortest way to write it, or it has two.
            return (byte != 0 || shift == 0).then_some(((z >> 1) as i128) ^ -((z & 1) as i128));
        }
    }
    None
}

/// `level i8 ‖ x, y, z`, each a varint.
pub fn write_cell(out: &mut Vec<u8>, c: &CellKey) {
    out.push(c.level as i8 as u8);
    c.c.iter().for_each(|x| write_varint(out, *x));
}

pub fn read_cell(b: &mut &[u8]) -> Option<CellKey> {
    let (&level, rest) = b.split_first()?;
    *b = rest;
    let c = CellKey { level: i32::from(level as i8), c: [read_varint(b)?, read_varint(b)?, read_varint(b)?] };
    ((MIN_LEVEL..=MAX_LEVEL).contains(&c.level) && is_cube(&c)).then_some(c)
}

/// Coordinates from the first to the last, both among them, that have been in range since the same frame.
type Run = (i128, i128, Frame);

/// Since when a player has had each of the cells of one level. A cell is in range as long as each of its three coordinates
/// is, so it is enough to know that of each coordinate. Whoever goes on foot has few different frames, however far their range goes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Since {
    /// All of them since then.
    All(Frame),
    /// Along x, then y, then z: from which coordinate on, counted from the lowest in range, up to where the next one begins.
    Each(Arc<[Vec<(u64, Frame)>; 3]>),
}

impl Since {
    /// For the cells of one level at most `k` from `c`: since when `had` says of the coordinates along an axis, in order, or since `frame`.
    fn around(c: [i128; 3], k: i128, frame: Frame, had: impl Fn(usize) -> Vec<Run>) -> Since {
        let each: [Vec<(u64, Frame)>; 3] = std::array::from_fn(|a| {
            let (lo, hi) = (c[a] - k, c[a] + k);
            let mut out: Vec<(u64, Frame)> = Vec::new();
            let mut add = |x: i128, f: Frame| {
                if out.last().is_none_or(|(_, last)| *last != f) {
                    out.push(((x - lo) as u64, f));
                }
            };
            let mut next = lo;
            for (from, to, f) in
                had(a).into_iter().map(|(x, y, f)| (x.max(lo), y.min(hi), f)).filter(|(x, y, _)| x <= y)
            {
                if from > next {
                    add(next, frame);
                }
                add(from, f);
                next = to + 1;
            }
            if next <= hi {
                add(next, frame);
            }
            out
        });
        let first = each[0][0].1;
        if each.iter().all(|runs| runs.len() == 1 && runs[0].1 == first) {
            Since::All(first)
        } else {
            Since::Each(each.into())
        }
    }

    /// Of the coordinate `x` along `axis`, where `c` is the middle one of those at most `k` from it.
    fn along(&self, c: i128, k: i128, axis: usize, x: i128) -> Option<Frame> {
        let at = x.checked_sub(c - k)?;
        (0..=2 * k).contains(&at).then(|| match self {
            Since::All(f) => *f,
            Since::Each(all) => all[axis][all[axis].partition_point(|(from, _)| i128::from(*from) <= at) - 1].1,
        })
    }

    /// All of them along `axis`, in order.
    fn runs(&self, c: i128, k: i128, axis: usize) -> Vec<Run> {
        let (lo, hi) = (c - k, c + k);
        match self {
            Since::All(f) => vec![(lo, hi, *f)],
            Since::Each(all) => {
                let next = all[axis].iter().skip(1).map(|(from, _)| lo + i128::from(*from) - 1).chain([hi]);
                all[axis].iter().zip(next).map(|((from, f), to)| (lo + i128::from(*from), to, *f)).collect()
            }
        }
    }

    /// `levels` from the smallest up, those that are alike in one.
    fn write(levels: &[Since], out: &mut Vec<u8>) {
        for alike in levels.chunk_by(|a, b| a == b) {
            out.push(alike.len() as u8);
            match &alike[0] {
                Since::All(f) => {
                    out.push(0);
                    out.extend(f.0.to_le_bytes());
                }
                Since::Each(all) => {
                    out.push(1);
                    for runs in all.iter() {
                        write_varint(out, runs.len() as i128);
                        for (from, f) in runs {
                            write_varint(out, i128::from(*from));
                            out.extend(f.0.to_le_bytes());
                        }
                    }
                }
            }
        }
    }

    /// So many `levels` from the front of `b`, each with the cells at most `k` from the middle; `None` for anything that
    /// [`Self::write`] wouldn't write.
    fn read(b: &mut &[u8], levels: usize, k: u64) -> Option<Vec<Since>> {
        let mut out: Vec<Since> = Vec::with_capacity(levels);
        while out.len() < levels {
            let ([alike, kind], rest) = b.split_first_chunk::<2>()?;
            *b = rest;
            let one = match kind {
                0 => Since::All(read_frame(b)?),
                1 => {
                    let mut each: [Vec<(u64, Frame)>; 3] = Default::default();
                    for runs in &mut each {
                        for _ in 0..read_varint(b)? {
                            let from = u64::try_from(read_varint(b)?).ok()?;
                            let f = read_frame(b)?;
                            let follows = match runs.last() {
                                None => from == 0,
                                Some((last, was)) => *last < from && *was != f,
                            };
                            if !follows || from > 2 * k {
                                return None;
                            }
                            runs.push((from, f));
                        }
                    }
                    let first = each[0].first()?.1;
                    if each.iter().any(Vec::is_empty) || each.iter().all(|r| r.len() == 1 && r[0].1 == first) {
                        return None;
                    }
                    Since::Each(each.into())
                }
                _ => return None,
            };
            let alike = usize::from(*alike);
            if alike == 0 || out.len() + alike > levels || out.last() == Some(&one) {
                return None;
            }
            out.extend(std::iter::repeat_n(one, alike));
        }
        Some(out)
    }
}

fn read_frame(b: &mut &[u8]) -> Option<Frame> {
    let (f, rest) = b.split_first_chunk::<8>()?;
    *b = rest;
    Some(Frame(u64::from_le_bytes(*f)))
}

/// How many cells around a range somebody has with it on every side: its ring. In a cell of it they aren't present, so no time runs there
/// because of them; but where nobody else is present either, they are told what comes into it.
pub const RING: u32 = 1;

/// The cells one player has in range at one frame, and since when without a break.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Range(Kind);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    /// All there are: in a world of [`Reach::All`], and for whoever was here when the setting went from there to less, until they sign where they
    /// are. Since that frame, or since when the range said that they had until then.
    Everywhere(Frame, Option<Arc<Range>>),
    Cells {
        centres: Centres,
        n: u32,
        /// When they signed it.
        signed: Frame,
        /// From [`Centres::floor`] on, a level each.
        since: Vec<Since>,
        /// The same for the cells in range or in the [`RING`] around it.
        ring: Vec<Since>,
    },
}

/// Which cells a [`Range`] has, without since when: small, for whoever keeps many of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extent(Option<(Centres, u32)>);

impl Extent {
    pub fn is_everywhere(&self) -> bool {
        self.0.is_none()
    }

    /// [`Range::span`].
    pub fn span(&self, level: i32) -> Option<([i128; 3], [i128; 3])> {
        let (centres, n) = self.0.as_ref()?;
        let (c, n) = (centres.at(level)?.c, i128::from(*n));
        Some((c.map(|x| x - n), c.map(|x| x + n)))
    }
}

impl Range {
    pub fn extent(&self) -> Extent {
        Extent(match &self.0 {
            Kind::Everywhere(..) => None,
            Kind::Cells { centres, n, .. } => Some((centres.clone(), *n)),
        })
    }

    /// Whether these are its cells.
    pub fn is_of(&self, extent: &Extent) -> bool {
        match (&self.0, &extent.0) {
            (Kind::Everywhere(..), None) => true,
            (Kind::Cells { centres, n, .. }, Some((c, k))) => n == k && centres == c,
            _ => false,
        }
    }

    /// All cells, since `from`.
    pub fn everywhere(from: Frame) -> Range {
        Range(Kind::Everywhere(from, None))
    }

    /// All cells since `frame`, but for those that they had before: since then.
    fn opened(self: &Arc<Range>, frame: Frame) -> Arc<Range> {
        match &self.0 {
            Kind::Everywhere(..) => self.clone(),
            Kind::Cells { .. } => Arc::new(Range(Kind::Everywhere(frame, Some(self.clone())))),
        }
    }

    /// The range from `frame` on, after `before`, for somebody who signs `centres` then, or whose `n` changes.
    fn next(before: Option<&Range>, centres: Centres, n: u32, signed: Frame, frame: Frame) -> Range {
        let on = |more: u32| -> Vec<Since> {
            let of = |level| centres.at(level).expect("from its smallest level on").c;
            let k = i128::from(n) + i128::from(more);
            let had = |level: i32, a: usize| before.map_or_else(Vec::new, |b| b.runs(level, a, more));
            (centres.floor()..=MAX_LEVEL).map(|l| Since::around(of(l), k, frame, |a| had(l, a))).collect()
        };
        let (since, ring) = (on(0), on(RING));
        Range(Kind::Cells { centres, n, signed, since, ring })
    }

    /// Since when the coordinates along `axis` are in range on `level`, or with `more` in the [`RING`] around it, in order; for one that is everywhere from the
    /// lowest number there is to the highest.
    fn runs(&self, level: i32, axis: usize, more: u32) -> Vec<Run> {
        match &self.0 {
            Kind::Everywhere(from, before) => {
                let had = before.as_ref().map_or_else(Vec::new, |b| b.runs(level, axis, more));
                let (Some(first), Some(last)) = (had.first().copied(), had.last().copied()) else {
                    return vec![(i128::MIN, i128::MAX, *from)];
                };
                let (below, above) = ((i128::MIN, first.0 - 1, *from), (last.1 + 1, i128::MAX, *from));
                std::iter::once(below).chain(had).chain([above]).collect()
            }
            Kind::Cells { centres, n, since, ring, .. } => {
                let Some(c) = centres.at(level) else { return Vec::new() };
                let of = if more == 0 { since } else { ring };
                of[(level - centres.floor()) as usize].runs(c.c[axis], i128::from(*n) + i128::from(more), axis)
            }
        }
    }

    /// Since when the coordinate `x` along `axis` is in range on `level`.
    fn along(&self, level: i32, axis: usize, x: i128) -> Option<Frame> {
        match &self.0 {
            Kind::Everywhere(from, before) => {
                Some(before.as_ref().and_then(|b| b.along(level, axis, x)).unwrap_or(*from))
            }
            Kind::Cells { centres, n, since, .. } => {
                let c = centres.at(level)?.c[axis];
                since[(level - centres.floor()) as usize].along(c, i128::from(*n), axis, x)
            }
        }
    }

    /// The same for the range with its [`RING`]: a cell came into that with the last of its three coordinates.
    pub fn along_ring(&self, level: i32, axis: usize, x: i128) -> Option<Frame> {
        match &self.0 {
            Kind::Everywhere(from, before) => {
                Some(before.as_ref().and_then(|b| b.along_ring(level, axis, x)).unwrap_or(*from))
            }
            Kind::Cells { centres, n, ring, .. } => {
                let c = centres.at(level)?.c[axis];
                ring[(level - centres.floor()) as usize].along(c, i128::from(*n) + i128::from(RING), axis, x)
            }
        }
    }

    pub fn is_everywhere(&self) -> bool {
        matches!(self.0, Kind::Everywhere(..))
    }

    /// Where they signed to be; `None` for one that is [everywhere](Self::everywhere).
    pub fn centres(&self) -> Option<&Centres> {
        match &self.0 {
            Kind::Everywhere(..) => None,
            Kind::Cells { centres, .. } => Some(centres),
        }
    }

    /// When they signed it.
    pub fn signed_at(&self) -> Frame {
        match &self.0 {
            Kind::Everywhere(from, _) => *from,
            Kind::Cells { signed, .. } => *signed,
        }
    }

    /// The cell they are in on `level`; `None` below [`Self::floor`], and for one that is everywhere.
    pub fn centre(&self, level: i32) -> Option<CellKey> {
        self.centres()?.at(level)
    }

    /// The smallest level they take part in.
    pub fn floor(&self) -> i32 {
        self.centres().map_or(MIN_LEVEL, Centres::floor)
    }

    pub fn holds(&self, cell: &CellKey) -> bool {
        self.since(cell).is_some()
    }

    /// Since when `cell` has been in range without a break.
    pub fn since(&self, cell: &CellKey) -> Option<Frame> {
        (0..3).try_fold(Frame(0), |f, a| Some(f.max(self.along(cell.level, a, cell.c[a])?)))
    }

    /// Since when `cell` has been in range or in the [`RING`] around it without a break: whoever goes from the one to the other has had it
    /// all the time.
    pub fn ring_since(&self, cell: &CellKey) -> Option<Frame> {
        (0..3).try_fold(Frame(0), |f, a| Some(f.max(self.along_ring(cell.level, a, cell.c[a])?)))
    }

    /// Since when they have been somewhere without a break. From then on they are told of all that comes into a place where nobody is, however far away
    /// that is: everybody holds the whole domain. By the largest cells, which nobody leaves on foot. Whoever does by a jump counts from there on, and is told
    /// once too often.
    pub fn told_since(&self) -> Frame {
        match &self.0 {
            Kind::Everywhere(from, before) => before.as_ref().map_or(*from, |b| b.told_since().min(*from)),
            Kind::Cells { signed, ring, .. } => match ring.last() {
                Some(Since::All(f)) => *f,
                Some(Since::Each(all)) => all.iter().flatten().map(|(_, f)| *f).min().unwrap_or(*signed),
                None => *signed,
            },
        }
    }

    /// The lowest and the highest coordinates in range on `level`; `None` where there are none, and for one that is
    /// everywhere.
    pub fn span(&self, level: i32) -> Option<([i128; 3], [i128; 3])> {
        let Kind::Cells { centres, n, .. } = &self.0 else { return None };
        let (c, n) = (centres.at(level)?.c, i128::from(*n));
        Some((c.map(|x| x - n), c.map(|x| x + n)))
    }

    /// From which frame on every cell in range that is `cube` or, `within`, lies in it has been in range: the last one's. `None`
    /// where there is none.
    pub fn newest_in(&self, cube: &CellKey, within: bool) -> Option<Frame> {
        self.newest(cube, within, 0)
    }

    /// The same with the [`RING`]: the newest of [`Self::ring_since`].
    pub fn ring_newest_in(&self, cube: &CellKey, within: bool) -> Option<Frame> {
        self.newest(cube, within, RING)
    }

    fn newest(&self, cube: &CellKey, within: bool, more: u32) -> Option<Frame> {
        // Some cell of a cube is one that they came to last.
        if let (Kind::Everywhere(from, _), true) = (&self.0, within) {
            return Some(*from);
        }
        // A cell is in range since the last of its three coordinates is, and any three make one.
        let on = |level: i32| {
            let up = (cube.level.min(MAX_LEVEL) - level) as u32;
            let newest = |a: usize| {
                let (lo, hi) = match cube.level > MAX_LEVEL {
                    true => (i128::MIN, i128::MAX),
                    false => (cube.c[a] << up, ((cube.c[a] + 1) << up) - 1),
                };
                self.runs(level, a, more).into_iter().filter(|(x, y, _)| *x <= hi && lo <= *y).map(|(.., f)| f).max()
            };
            Some(newest(0)?.max(newest(1)?).max(newest(2)?))
        };
        let top = cube.level.min(MAX_LEVEL);
        if !within {
            return on(cube.level);
        }
        (self.floor()..=top).filter_map(on).max()
    }

    /// Whether one of the cells of `level` from `lo` to `hi`, both among them, has been in range since `by` or longer.
    pub fn since_by(&self, level: i32, lo: [i128; 3], hi: [i128; 3], by: Frame) -> bool {
        // A cell is in range since the last of its three coordinates is, and any three make one.
        (0..3).all(|a| self.runs(level, a, 0).into_iter().any(|(x, y, f)| f <= by && x <= hi[a] && lo[a] <= y))
    }

    /// Every cell in range on `level` there can be, by x, then y, then z; none for one that is everywhere.
    pub fn cells(&self, level: i32) -> impl Iterator<Item = CellKey> + use<> {
        let (lo, hi) = self.span(level).unwrap_or(([0; 3], [-1; 3]));
        let all = (lo[0]..=hi[0]).flat_map(move |x| (lo[1]..=hi[1]).map(move |y| (x, y)));
        all.flat_map(move |(x, y)| (lo[2]..=hi[2]).map(move |z| CellKey { level, c: [x, y, z] })).filter(is_cube)
    }

    /// Whether any cell in range is `cube` or lies in it, on whatever level.
    pub fn meets(&self, cube: &CellKey) -> bool {
        if self.is_everywhere() {
            return true;
        }
        let within = |level: i32| {
            let (lo, hi) = self.span(level)?;
            // The cube's cells of that level: from `at` on, `wide` of them on every side.
            let by = (cube.level.min(MAX_LEVEL) - level) as u32;
            Some((0..3).all(|a| hi[a] >> by >= cube.c[a] && lo[a] >> by <= cube.c[a]))
        };
        if cube.level > MAX_LEVEL {
            return true;
        }
        (self.floor()..=cube.level).rev().any(|level| within(level) == Some(true))
    }

    /// Whether everything that lies or reaches into the box from `lo` to `hi`, from the smallest level in range up, has been in
    /// range since `by` or longer: nothing reaches farther than an eighth of its cell.
    pub fn covers(&self, lo: Pos, hi: Pos, by: Frame) -> bool {
        if let Kind::Everywhere(from, before) = &self.0 {
            return *from <= by || before.as_ref().is_some_and(|b| b.covers(lo, hi, by));
        }
        (self.floor()..=MAX_LEVEL).all(|level| {
            let far = cell_size(level).expect("a level there is") / 8.0;
            let to = |p: Pos, d: f64| p.checked_add(Offset([d; 3])).unwrap_or(p).cell(level);
            let (Some(a), Some(b), Some((from, last))) = (to(lo, -far), to(hi, far), self.span(level)) else {
                return false;
            };
            (0..3).all(|i| {
                let mut newer = self.runs(level, i, 0).into_iter().filter(|(.., f)| *f > by);
                let none = !newer.any(|(x, y, _)| x <= b.c[i] && a.c[i] <= y);
                a.c[i] >= from[i] && b.c[i] <= last[i] && none
            })
        })
    }

    /// Whether any cell in range on `level` meets the box from `lo` to `hi`.
    pub fn in_box(&self, level: i32, lo: Pos, hi: Pos) -> bool {
        if self.is_everywhere() {
            return true;
        }
        let (Some((from, to)), Some(lo), Some(hi)) = (self.span(level), lo.cell(level), hi.cell(level)) else {
            return false;
        };
        (0..3).all(|a| lo.c[a] <= to[a] && hi.c[a] >= from[a])
    }

    /// The number of `cell` in this range, from the smallest level up: short for the cell, as long as this is their range.
    /// `None` for one that isn't in it, or so far up that no number is left.
    pub fn number(&self, cell: &CellKey) -> Option<u16> {
        let (lo, hi) = self.span(cell.level)?;
        if !self.holds(cell) {
            return None;
        }
        let wide = hi[0] - lo[0] + 1;
        let place = (0..3).fold(0, |n, a| n * wide + (cell.c[a] - lo[a]));
        u16::try_from(i128::from(cell.level - self.floor()) * wide.pow(3) + place).ok()
    }

    /// The cell with this [`number`](Self::number).
    pub fn numbered(&self, number: u16) -> Option<CellKey> {
        let Kind::Cells { centres, n, .. } = &self.0 else { return None };
        let (wide, number) = (2 * i128::from(*n) + 1, i128::from(number));
        let level = centres.floor() + (number / wide.pow(3)) as i32;
        let (lo, _) = self.span(level)?;
        let place = number % wide.pow(3);
        let c = [place / wide.pow(2), place / wide % wide, place % wide];
        Some(CellKey { level, c: [lo[0] + c[0], lo[1] + c[1], lo[2] + c[2]] })
    }

    /// The table's record of it: `0 ‖ from u64` for one that is everywhere, or `2 ‖ from u64 ‖` the record of the range they had before, or
    /// `1 ‖ n varint ‖ signed u64 ‖ the centres ‖` since when, for the levels from the smallest up, those that are alike in one: `how many u8 ‖ 0 ‖ frame u64` or
    /// `how many u8 ‖ 1 ‖` and for x, y and z `how many varint ‖ each from which coordinate on varint, counted from the lowest, and since when u64`. Then the same
    /// for the range with its [`RING`].
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match &self.0 {
            Kind::Everywhere(from, before) => {
                out.push(if before.is_some() { 2 } else { 0 });
                out.extend(from.0.to_le_bytes());
                out.extend(before.iter().flat_map(|b| b.encode()));
            }
            Kind::Cells { centres, n, signed, since, ring } => {
                out.push(1);
                write_varint(&mut out, i128::from(*n));
                out.extend(signed.0.to_le_bytes());
                centres.encode(&mut out);
                Since::write(since, &mut out);
                Since::write(ring, &mut out);
            }
        }
        out
    }

    /// The range in [`Self::encode`]'s bytes; `None` for anything it wouldn't write.
    pub fn decode(b: &[u8]) -> Option<Range> {
        let (&kind, mut b) = b.split_first()?;
        let range = match kind {
            0 => Range::everywhere(read_frame(&mut b)?),
            1 => {
                let n = read_cells(&mut b)?;
                let signed = read_frame(&mut b)?;
                let centres = Centres::decode(&mut b)?;
                let levels = (MAX_LEVEL - centres.floor() + 1) as usize;
                let since = Since::read(&mut b, levels, n.into())?;
                let ring = Since::read(&mut b, levels, u64::from(n) + u64::from(RING))?;
                Range(Kind::Cells { centres, n, signed, since, ring })
            }
            2 => {
                let from = read_frame(&mut b)?;
                // One with a range, looked at before it is read: a row that only says this again and again would go as deep as it is long.
                let before = (b.first() == Some(&1)).then(|| Range::decode(std::mem::take(&mut b)))??;
                Range(Kind::Everywhere(from, Some(Arc::new(before))))
            }
            _ => return None,
        };
        b.is_empty().then_some(range)
    }
}

/// How many cells a range goes on every side, a varint; `None` for any that no range has.
fn read_cells(b: &mut &[u8]) -> Option<u32> {
    u32::try_from(read_varint(b)?).ok().filter(|n| Reach::Cells(*n).valid())
}

/// The fastest anything goes, metres in a second: the engine's own limit. Nobody comes from one place to another sooner.
pub const FASTEST: f64 = 1.0e4;
/// How far past its cell's border a centre may stay, in parts of the cell: one eighth.
pub const MARGIN: f64 = 0.125;
/// The shortest time between two jumps.
pub const BETWEEN_JUMPS: f64 = 1.0;

/// The most cells one player is linked to.
pub const MOST_LINKS: usize = 32;
/// The shortest time between two changes of them, seconds: a script may ask something else in every frame, and everybody there
/// would load cells in every frame.
pub const BETWEEN_LINKS: f64 = 0.25;

/// Why an entry of presence doesn't count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotThere {
    /// In a world without ranges nobody signs where they are, and where everybody is everywhere nobody is linked to anything.
    Everything,
    /// Nobody gets there in that time, and it doesn't say that they jumped.
    TooFar,
    /// Another jump right after one, or other links right after some.
    TooSoon,
    /// Links of somebody who has yet to sign where they are.
    Nowhere,
    /// Too many links, or not in order.
    NoLinks,
}

/// The cells somebody is linked to, in order, each since when; and when they signed that.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Links {
    signed: Frame,
    cells: Vec<(CellKey, Frame)>,
}

impl Links {
    fn since(&self, cell: &CellKey) -> Option<Frame> {
        self.cells.binary_search_by(|(c, _)| c.cmp(cell)).ok().map(|i| self.cells[i].1)
    }
}

/// Somebody who has a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Holder {
    pub who: MemberKey,
    /// Without a break since then.
    pub since: Frame,
    /// Only linked to it: no time runs there because of them.
    pub linked: bool,
}

/// Everybody at one frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presences {
    reach: Reach,
    ranges: Arc<BTreeMap<MemberKey, Arc<Range>>>,
    /// Those because of whom time no longer runs, though they are members yet.
    over: Arc<BTreeSet<MemberKey>>,
    /// When each of them last jumped, as long as another jump would be too soon.
    jumped: Arc<BTreeMap<MemberKey, Frame>>,
    /// Of those who have a range.
    links: Arc<BTreeMap<MemberKey, Arc<Links>>>,
    /// The angle that each of them has chosen for themselves ([`Reach::of_angle`]), as they signed it last with where they are; nothing for whoever goes by the domain's.
    angles: Arc<BTreeMap<MemberKey, u16>>,
}

impl Presences {
    /// Everybody of `members` everywhere: what a world of "everything" answers.
    pub fn of_everything(members: impl IntoIterator<Item = MemberKey>) -> Presences {
        let all = Arc::new(Range::everywhere(Frame(0)));
        Presences { ranges: Arc::new(members.into_iter().map(|m| (m, all.clone())).collect()), ..Presences::default() }
    }

    pub fn reach(&self) -> Reach {
        self.reach
    }

    /// Whether nothing is kept: so it is in a world of "everything".
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty() && self.jumped.is_empty()
    }

    /// Everybody because of whom time runs, with what they have in range.
    pub fn ranges(&self) -> impl Iterator<Item = (&MemberKey, &Range)> {
        self.ranges.iter().filter(|(m, _)| !self.over.contains(*m)).map(|(m, r)| (m, &**r))
    }

    /// Those who have a range and because of whom time no longer runs.
    pub fn over(&self) -> impl Iterator<Item = &MemberKey> {
        self.over.iter()
    }

    /// What `who` has in range; `None` for somebody who is nowhere: not a member, new and yet to sign where they are, or gone
    /// so that time no longer runs because of them.
    pub fn range(&self, who: &MemberKey) -> Option<&Range> {
        self.ranges.get(who).filter(|_| !self.over.contains(who)).map(|r| &**r)
    }

    /// The range that `who` signed last, also after time has ended because of them.
    pub fn last_range(&self, who: &MemberKey) -> Option<&Range> {
        self.ranges.get(who).map(|r| &**r)
    }

    /// Whether `who` has a range, also after time has ended because of them.
    pub fn known(&self, who: &MemberKey) -> bool {
        self.ranges.contains_key(who)
    }

    /// Where `who` signed to be, also after time has ended because of them.
    pub fn signed(&self, who: &MemberKey) -> Option<&Centres> {
        self.ranges.get(who)?.centres()
    }

    /// Whether `who` may act in `cell`: they signed that it is in their range. Also after time has ended because of them.
    pub fn may_act(&self, who: &MemberKey, cell: &CellKey) -> bool {
        self.ranges.get(who).is_some_and(|r| r.holds(cell))
    }

    /// Since when `who` has been present in `cell` without a break; `None` if they aren't.
    pub fn present(&self, who: &MemberKey, cell: &CellKey) -> Option<Frame> {
        self.range(who)?.since(cell)
    }

    /// Whether it matters what lies in `cell`, the same for everybody. Not if it is smaller than [`SMALL`] and in nobody's range or [`RING`]: nobody asks
    /// for such a one or gives it, no time runs there, and whoever came to new ground would wait for it for good. In anybody's ring it does: they have what
    /// lies there, and are sure of what runs into it. If it doesn't, no smaller one in it does either: a ring lies within that of the next level. Where
    /// nobody has signed anything, every cell matters.
    pub fn counts(&self, cell: &CellKey) -> bool {
        self.counts_from(cell, SMALL)
    }

    /// [`Self::counts`] for what `me` looks into themselves: nor do cells smaller than the smallest they signed, in nobody's ring. Whoever is faster than
    /// 8 m/s signs none of 8 m, so on new ground they would be a guess for all of those that they pass.
    pub fn counts_to(&self, me: &MemberKey, cell: &CellKey) -> bool {
        self.counts_from(cell, self.range(me).map_or(SMALL, |r| r.floor().max(SMALL)))
    }

    fn counts_from(&self, cell: &CellKey, level: i32) -> bool {
        let mut all = self.ranges().peekable();
        cell.level >= level || all.peek().is_none() || all.any(|(_, r)| r.ring_since(cell).is_some())
    }

    /// Who is present in `cell`, each with since when.
    pub fn in_cell(&self, cell: &CellKey) -> impl Iterator<Item = (MemberKey, Frame)> {
        self.ranges().filter_map(move |(m, r)| Some((*m, r.since(cell)?)))
    }

    /// Who is present in any cell of `level` that meets the box from `lo` to `hi`.
    pub fn in_box(&self, level: i32, lo: Pos, hi: Pos) -> impl Iterator<Item = MemberKey> {
        self.ranges().filter(move |(_, r)| r.in_box(level, lo, hi)).map(|(m, _)| *m)
    }

    /// Since when `who` has been linked to `cell` without a break; `None` if they aren't, or are gone. They may be present there
    /// besides.
    pub fn linked(&self, who: &MemberKey, cell: &CellKey) -> Option<Frame> {
        self.links_of(who)?.since(cell)
    }

    fn links_of(&self, who: &MemberKey) -> Option<&Arc<Links>> {
        self.links.get(who).filter(|_| !self.over.contains(who))
    }

    /// The cells `who` is linked to, in order, each with since when.
    pub fn links(&self, who: &MemberKey) -> impl Iterator<Item = (CellKey, Frame)> {
        self.links_of(who).into_iter().flat_map(|l| l.cells.iter().copied())
    }

    /// Whether `who` has `cell`: present there, or linked to it.
    pub fn has(&self, who: &MemberKey, cell: &CellKey) -> bool {
        self.range(who).is_some_and(|r| r.holds(cell)) || self.linked(who, cell).is_some()
    }

    /// Who has `cell`, since they are present there or linked to it: those who are told what happens in it, whose copies are
    /// compared, and who can give it to others.
    pub fn holding(&self, cell: &CellKey) -> impl Iterator<Item = Holder> {
        self.ranges().filter_map(move |(m, r)| {
            let here = r.since(cell).map(|since| Holder { who: *m, since, linked: false });
            here.or_else(|| self.linked(m, cell).map(|since| Holder { who: *m, since, linked: true }))
        })
    }

    /// Who has any cell of `level` that meets the box from `lo` to `hi`.
    pub fn holding_in(&self, level: i32, lo: Pos, hi: Pos) -> impl Iterator<Item = MemberKey> {
        let within = move |c: &CellKey| {
            let (Some(a), Some(b)) = (lo.cell(level), hi.cell(level)) else { return false };
            c.level == level && (0..3).all(|i| (a.c[i].min(b.c[i])..=a.c[i].max(b.c[i])).contains(&c.c[i]))
        };
        let has = move |m: &MemberKey, r: &Range| r.in_box(level, lo, hi) || self.links(m).any(|(c, _)| within(&c));
        self.ranges().filter(move |(m, r)| has(m, r)).map(|(m, _)| *m)
    }

    /// Whether anybody is present in any of `cells`: so time runs for a group whose members lie in them.
    pub fn runs(&self, cells: impl IntoIterator<Item = CellKey>) -> bool {
        cells.into_iter().any(|c| self.in_cell(&c).next().is_some())
    }

    /// Who can say what lies in the box from `lo` to `hi`, on every level: for a thing that goes where I am not. From the
    /// largest level down, each level's cells in as few pieces as there are different answers. Where nobody is present,
    /// whoever has the thing loads the piece.
    pub fn answering(&self, lo: Pos, hi: Pos) -> Vec<Piece> {
        let mut out = Vec::new();
        for level in (MIN_LEVEL..=MAX_LEVEL).rev() {
            let (Some(from), Some(to)) = (lo.cell(level), hi.cell(level)) else { return out };
            let (lo_c, hi_c): ([i128; 3], [i128; 3]) =
                (std::array::from_fn(|a| from.c[a].min(to.c[a])), std::array::from_fn(|a| from.c[a].max(to.c[a])));
            // Whose range meets it here or on a smaller level, and where it does here.
            let here = |r: &Range, l: i32| r.in_box(l, lo, hi) && (r.is_everywhere() || r.floor() <= l);
            if !self.ranges().any(|(_, r)| (MIN_LEVEL..=level).rev().any(|l| here(r, l))) {
                out.push(Piece { level, lo: lo_c, hi: hi_c, and_smaller: true, who: Vec::new() });
                return out;
            }
            let there: Vec<(MemberKey, [i128; 3], [i128; 3])> = self
                .ranges()
                .filter(|(_, r)| here(r, level))
                .map(|(m, r)| match r.span(level) {
                    Some((a, b)) => {
                        (*m, std::array::from_fn(|i| a[i].max(lo_c[i])), std::array::from_fn(|i| b[i].min(hi_c[i])))
                    }
                    None => (*m, lo_c, hi_c),
                })
                .collect();
            // Between two neighbouring borders of ranges along each axis the answer is the same.
            let cuts = |a: usize| -> Vec<(i128, i128)> {
                let borders = there.iter().flat_map(|(_, x, y)| [x[a], y[a] + 1]);
                let all: BTreeSet<i128> = borders.chain([lo_c[a], hi_c[a] + 1]).collect();
                let all: Vec<i128> = all.into_iter().collect();
                all.windows(2).map(|w| (w[0], w[1] - 1)).collect()
            };
            let (xs, ys, zs) = (&cuts(0), &cuts(1), &cuts(2));
            for (x, y, z) in xs.iter().flat_map(|x| ys.iter().flat_map(move |y| zs.iter().map(move |z| (*x, *y, *z)))) {
                let (lo, hi) = ([x.0, y.0, z.0], [x.1, y.1, z.1]);
                let has =
                    |(_, a, b): &&(MemberKey, [i128; 3], [i128; 3])| (0..3).all(|i| a[i] <= lo[i] && hi[i] <= b[i]);
                let who = there.iter().filter(has).map(|(m, ..)| *m).collect();
                out.push(Piece { level, lo, hi, and_smaller: false, who });
            }
        }
        out
    }

    /// `who` signs at `frame` to be in `centres`, by a jump if `jumps`. `hz` is the world's rate.
    pub fn sign(
        &mut self,
        who: MemberKey,
        centres: Centres,
        jumps: bool,
        frame: Frame,
        hz: u32,
    ) -> Result<(), NotThere> {
        let before = self.ranges.get(&who).cloned();
        let n = match self.reach {
            Reach::Everything => return Err(NotThere::Everything),
            // With the first one they are there, and everywhere. Nothing else follows from where they are.
            Reach::All => {
                if before.is_none() {
                    Arc::make_mut(&mut self.ranges).insert(who, Arc::new(Range::everywhere(frame)));
                }
                return Ok(());
            }
            Reach::Cells(n) => n,
        };
        if let Some(Range(Kind::Cells { centres: from, signed, .. })) = before.as_deref()
            && !jumps
            && !within(from, &centres, frame.0.saturating_sub(signed.0) as f64 / f64::from(hz) * FASTEST)
        {
            return Err(NotThere::TooFar);
        }
        if jumps {
            let pause = (BETWEEN_JUMPS * f64::from(hz)) as u64;
            if self.jumped.get(&who).is_some_and(|f| frame.0 < f.0 + pause) {
                return Err(NotThere::TooSoon);
            }
            // The table keeps none that no longer matters.
            let last = Arc::make_mut(&mut self.jumped);
            last.retain(|_, f| frame.0 < f.0 + pause);
            last.insert(who, frame);
        }
        let range = Range::next(before.as_deref(), centres, n, frame, frame);
        Arc::make_mut(&mut self.ranges).insert(who, Arc::new(range));
        Ok(())
    }

    /// The angle that `who` has chosen for themselves, as they signed it last.
    pub fn angle(&self, who: &MemberKey) -> Option<u16> {
        self.angles.get(who).copied()
    }

    /// `who`, who has just signed where they are, has chosen `angle` with it, or nothing. Every angle counts here; how far their range goes is another question.
    pub fn choose(&mut self, who: MemberKey, angle: Option<u16>) {
        if self.angle(&who) == angle || !self.ranges.contains_key(&who) {
            return;
        }
        let angles = Arc::make_mut(&mut self.angles);
        match angle {
            Some(a) => _ = angles.insert(who, a),
            None => _ = angles.remove(&who),
        }
    }

    /// `who` signs at `frame` to be linked to just these `cells`, in order.
    pub fn link(&mut self, who: MemberKey, cells: &[CellKey], frame: Frame, hz: u32) -> Result<(), NotThere> {
        if !matches!(self.reach, Reach::Cells(_)) {
            return Err(NotThere::Everything);
        }
        if !self.ranges.contains_key(&who) {
            return Err(NotThere::Nowhere);
        }
        if cells.len() > MOST_LINKS || !cells.is_sorted_by(|a, b| a < b) {
            return Err(NotThere::NoLinks);
        }
        let before = self.links.get(&who).cloned();
        if before.as_ref().is_some_and(|l| frame.0 < l.signed.0 + (BETWEEN_LINKS * f64::from(hz)) as u64) {
            return Err(NotThere::TooSoon);
        }
        let since = |c: &CellKey| before.as_ref().and_then(|l| l.since(c)).unwrap_or(frame);
        let cells = cells.iter().map(|c| (*c, since(c))).collect();
        Arc::make_mut(&mut self.links).insert(who, Arc::new(Links { signed: frame, cells }));
        Ok(())
    }

    /// Time no longer runs because of `who`, who is gone: from the step on that starts at the last state they have part in
    /// ([`Gap::last`](crate::statement::Gap::last)). It is named later, so what stands still from there on is worked out again.
    /// They stay a member, and may act, until they [leave](Self::leave).
    pub fn end(&mut self, who: MemberKey) {
        if self.ranges.contains_key(&who) && !self.over.contains(&who) {
            Arc::make_mut(&mut self.over).insert(who);
        }
    }

    /// Time runs again because of `who` from `frame` on, in all they have in range, as if they had come there at `frame`.
    pub fn go_on(&mut self, who: MemberKey, frame: Frame) {
        let Some(range) = self.ranges.get(&who) else { return };
        let anew = match &range.0 {
            Kind::Everywhere(..) => Range::everywhere(frame),
            Kind::Cells { centres, n, signed, .. } => Range::next(None, centres.clone(), *n, *signed, frame),
        };
        Arc::make_mut(&mut self.ranges).insert(who, Arc::new(anew));
        if let Some(l) = self.links.get(&who) {
            let cells = l.cells.iter().map(|(c, _)| (*c, frame)).collect();
            let anew = Links { signed: l.signed, cells };
            Arc::make_mut(&mut self.links).insert(who, Arc::new(anew));
        }
        if self.over.contains(&who) {
            Arc::make_mut(&mut self.over).remove(&who);
        }
    }

    /// `who` is no longer a member.
    pub fn leave(&mut self, who: &MemberKey) {
        if self.over.contains(who) {
            Arc::make_mut(&mut self.over).remove(who);
        }
        if self.ranges.contains_key(who) {
            Arc::make_mut(&mut self.ranges).remove(who);
        }
        if self.jumped.contains_key(who) {
            Arc::make_mut(&mut self.jumped).remove(who);
        }
        if self.links.contains_key(who) {
            Arc::make_mut(&mut self.links).remove(who);
        }
        if self.angles.contains_key(who) {
            Arc::make_mut(&mut self.angles).remove(who);
        }
    }

    /// The world's setting from `frame` on. In a frame it comes after all that is signed in it.
    ///
    /// Where it was a world without ranges, each of `members` is everywhere until they sign where they are: nobody is missing anywhere in
    /// between, and nobody has to know at which frame it will change. The same from [`Reach::All`] to less. From less to that, everybody comes to
    /// all that they didn't have, at `frame`.
    pub fn set_reach(&mut self, reach: Reach, members: impl IntoIterator<Item = MemberKey>, frame: Frame) {
        if reach == self.reach {
            return;
        }
        let ranges = match reach {
            Reach::Everything => {
                (self.jumped, self.over, self.links) = (Arc::default(), Arc::default(), Arc::default());
                self.angles = Arc::default();
                BTreeMap::new()
            }
            Reach::All | Reach::Cells(_) if self.reach == Reach::Everything => {
                let all = Arc::new(Range::everywhere(frame));
                members.into_iter().map(|m| (m, all.clone())).collect()
            }
            Reach::All => self.ranges.iter().map(|(m, r)| (*m, r.opened(frame))).collect(),
            Reach::Cells(n) => {
                let to = |r: &Arc<Range>| match &r.0 {
                    Kind::Everywhere(..) => r.clone(),
                    Kind::Cells { centres, signed, .. } => {
                        Arc::new(Range::next(Some(r), centres.clone(), n, *signed, frame))
                    }
                };
                self.ranges.iter().map(|(m, r)| (*m, to(r))).collect()
            }
        };
        (self.reach, self.ranges) = (reach, Arc::new(ranges));
    }

    /// The table's rows; none in a world without ranges. First, under an empty key, how many cells on every side, a varint, or 0 for all of them. Then a
    /// member's key; and `flags u8`, 1 if they jumped just now, 2 if time no longer runs because of them, 4 if they signed
    /// links and 8 if they chose an angle, `when they jumped u64` if they did, `the angle u16` if so, `when they signed the links u64 ‖ how many u8 ‖ each a level i8, three varints
    /// and since when u64` if so, and their range's record.
    pub fn entries(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let n = match self.reach {
            Reach::Everything => return Vec::new(),
            Reach::All => 0,
            Reach::Cells(n) => n,
        };
        let mut setting = Vec::new();
        write_varint(&mut setting, i128::from(n));
        let row = |(m, r): (&MemberKey, &Arc<Range>)| {
            let (jumped, links) = (self.jumped.get(m), self.links.get(m));
            let angle = self.angles.get(m);
            let flags = [jumped.is_some(), self.over.contains(m), links.is_some(), angle.is_some()];
            let flags: u8 = (0..4).map(|i| u8::from(flags[i]) << i).sum();
            let mut v = vec![flags];
            v.extend(jumped.into_iter().flat_map(|f| f.0.to_le_bytes()));
            v.extend(angle.into_iter().flat_map(|a| a.to_le_bytes()));
            if let Some(l) = links {
                v.extend(l.signed.0.to_le_bytes());
                v.push(l.cells.len() as u8);
                for (c, since) in &l.cells {
                    write_cell(&mut v, c);
                    v.extend(since.0.to_le_bytes());
                }
            }
            v.extend(r.encode());
            (m.0.to_vec(), v)
        };
        std::iter::once((Vec::new(), setting)).chain(self.ranges.iter().map(row)).collect()
    }

    /// The table from its rows; `None` for any that [`Self::entries`] wouldn't write.
    pub fn from_entries(rows: &[(&[u8], &[u8])]) -> Option<Presences> {
        let Some(((none, setting), rows)) = rows.split_first() else { return Some(Presences::default()) };
        let mut setting = *setting;
        let reach = match u32::try_from(read_varint(&mut setting)?).ok()? {
            0 => Reach::All,
            n => Reach::Cells(n),
        };
        if !none.is_empty() || !setting.is_empty() || !reach.valid() {
            return None;
        }
        let (mut ranges, mut over, mut jumped) = (BTreeMap::new(), BTreeSet::new(), BTreeMap::new());
        let (mut links, mut angles) = (BTreeMap::new(), BTreeMap::new());
        for (k, v) in rows {
            let who = MemberKey((*k).try_into().ok()?);
            if ranges.last_key_value().is_some_and(|(last, _)| *last >= who) {
                return None;
            }
            let (&flags, mut v) = v.split_first()?;
            if flags > 15 {
                return None;
            }
            if flags & 1 != 0 {
                let (f, rest) = v.split_first_chunk::<8>()?;
                jumped.insert(who, Frame(u64::from_le_bytes(*f)));
                v = rest;
            }
            if flags & 2 != 0 {
                over.insert(who);
            }
            if flags & 8 != 0 {
                let (a, rest) = v.split_first_chunk::<2>()?;
                let a = u16::from_le_bytes(*a);
                if u32::from(a) > Reach::MOST_ANGLE {
                    return None;
                }
                angles.insert(who, a);
                v = rest;
            }
            if flags & 4 != 0 {
                let frame = |v: &mut &[u8]| {
                    let (f, rest) = v.split_first_chunk::<8>()?;
                    *v = rest;
                    Some(Frame(u64::from_le_bytes(*f)))
                };
                let signed = frame(&mut v)?;
                let (&n, rest) = v.split_first()?;
                v = rest;
                let one = |_| Some((read_cell(&mut v)?, frame(&mut v)?));
                let cells = (0..n).map(one).collect::<Option<Vec<(CellKey, Frame)>>>()?;
                if cells.len() > MOST_LINKS || !cells.is_sorted_by(|a, b| a.0 < b.0) {
                    return None;
                }
                links.insert(who, Arc::new(Links { signed, cells }));
            }
            let range = Range::decode(v)?;
            if matches!(&range.0, Kind::Cells { n: is, .. } if Reach::Cells(*is) != reach) {
                return None;
            }
            ranges.insert(who, Arc::new(range));
        }
        let (ranges, over, jumped) = (Arc::new(ranges), Arc::new(over), Arc::new(jumped));
        Some(Presences { reach, ranges, over, jumped, links: Arc::new(links), angles: Arc::new(angles) })
    }
}

/// Cells of one level that the same players are present in ([`Presences::answering`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub level: i32,
    /// The lowest and the highest cell's coordinates.
    pub lo: [i128; 3],
    pub hi: [i128; 3],
    /// With all smaller cells in them: nobody has any.
    pub and_smaller: bool,
    /// Who is present there; empty where whoever needs it loads it.
    pub who: Vec<MemberKey>,
}

/// Whether somebody who signed `from` can be in `to` after going `far` metres: on every level both have, the two cells are no
/// further apart, but for what a centre may stay behind.
fn within(from: &Centres, to: &Centres, far: f64) -> bool {
    (from.floor().max(to.floor())..=MAX_LEVEL).all(|level| {
        let (Some(a), Some(b), Some(edge)) = (from.at(level), to.at(level), pe_core::coords::cell_size(level)) else {
            return false;
        };
        // How many whole cells lie between them, along the axis with the most.
        let between = (0..3).map(|i| (a.c[i] - b.c[i]).unsigned_abs().saturating_sub(1)).max().unwrap_or(0);
        between as f64 * edge <= far + 2.0 * MARGIN * edge
    })
}

// ---- all frames -----------------------------------------------------------------------------------------------------

/// Something that changes who is present where. In a frame the ends come first, then all that is signed, then who leaves, then
/// the setting: so it is in the world too, where all of it but the last two comes before anything anybody does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A gap of somebody's ([`crate::statement::Gap`]), at its last frame: the step from that state on doesn't run because of
    /// them, nor does any before the frame at which the gap `begun`, whatever they sign in between. It becomes known later.
    Ended { who: MemberKey, begun: Frame },
    /// Somebody signs where they are.
    Signed { who: MemberKey, centres: Centres, jumps: bool },
    /// Somebody signs which cells they are linked to, in order.
    Linked { who: MemberKey, cells: Vec<CellKey> },
    /// Somebody whose time has ended goes on from this frame. Where it hasn't ended, it changes nothing.
    GoesOn { who: MemberKey },
    /// Somebody is no longer a member, or comes back with a new game: what they had is over.
    Left { who: MemberKey },
    /// The world's setting, and who is a member then.
    Reach { reach: Reach, members: Vec<MemberKey> },
}

impl Event {
    /// Whether `who` says where they are with it, or what they are linked to.
    pub fn is_place_of(&self, who: &MemberKey) -> bool {
        matches!(self, Event::Signed { who: of, .. } | Event::Linked { who: of, .. } if of == who)
    }
}

/// An event's place: its frame, its kind, whom it is about, and for what is signed, its number in their chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Place(Frame, u8, MemberKey, u64);

/// Frames in which somebody has the same cells: up to the next stay's first one.
#[derive(Clone, Debug)]
struct Stay {
    from: Frame,
    /// How many events led to it.
    after: usize,
    /// Neither while time doesn't run because of them.
    range: Option<Had>,
    links: Option<Arc<Links>>,
}

impl Stay {
    /// Whether it had `cube`, or if `within` any cell in it.
    fn has_any(&self, cube: &CellKey, within: bool) -> bool {
        let lies_in = |c: &CellKey| {
            let up = cube.level - c.level;
            up == 0 && c == cube || up > 0 && (0..3).all(|a| c.c[a] >> up == cube.c[a])
        };
        let linked = || self.links.as_ref().is_some_and(|l| l.cells.iter().any(|(c, _)| lies_in(c)));
        if within { self.range.as_ref().is_some_and(|r| r.meets(cube)) || linked() } else { self.has(cube) }
    }

    fn has(&self, cell: &CellKey) -> bool {
        let linked = || self.links.as_ref().is_some_and(|l| l.since(cell).is_some());
        self.range.as_ref().is_some_and(|r| r.holds(cell)) || linked()
    }
}

/// The cells somebody had, without since when: a trail keeps it for as long as the session lasts.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Had {
    All,
    Zone(Zone),
}

impl Had {
    fn of(r: &Range) -> Had {
        match &r.0 {
            Kind::Everywhere(..) => Had::All,
            Kind::Cells { centres, n, .. } => Had::Zone(Zone { centres: centres.clone(), cells: *n }),
        }
    }

    fn holds(&self, cell: &CellKey) -> bool {
        match self {
            Had::All => true,
            Had::Zone(z) => z.holds(cell),
        }
    }

    /// Whether any cell of it is `cube` or lies in it, on whatever level.
    fn meets(&self, cube: &CellKey) -> bool {
        match self {
            Had::All => true,
            Had::Zone(z) => z.meets(cube),
        }
    }
}

/// How many events lie between two kept [`Presences`].
const KEPT_EVERY: usize = 64;
/// So many of the newest are kept, and of those before them one in as many: each has everybody's whole ranges.
const KEPT_ALL: usize = 32;

/// Everybody at every frame since the session began. An event may come late: what follows from it is worked out again.
#[derive(Clone, Debug)]
pub struct Trail {
    hz: u32,
    /// Of the time before it knows nothing.
    begins: Frame,
    /// Whatever was right only up to an earlier frame than this one is old ([`Self::began_with_all`]).
    old_before: Frame,
    events: Vec<(Place, Event)>,
    /// Everybody at the beginning and after some of the events, by how many: every [`KEPT_EVERY`], and further back fewer.
    kept: BTreeMap<usize, Presences>,
    /// Who was where, by frame. Of two stays from the same frame on, the later one counts.
    stays: BTreeMap<MemberKey, Way>,
    gaps: Gaps,
    /// From where on whoever has such a gap goes on.
    goes_on: Gaps,
    joined: Vec<Joined>,
    undone: Vec<Undone>,
}

/// Somebody wasn't there after `from`, or was again, and that is known here only since `to` ([`Trail::undoes`]).
#[derive(Clone, Debug)]
struct Undone {
    from: Frame,
    to: Frame,
    /// Where they had been until then.
    there: Had,
}

/// How much a [`Trail`] knows of the time before a frame ([`Trail::known_before`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownBefore {
    pub events: usize,
    pub gaps: BTreeMap<(MemberKey, Frame), Frame>,
    pub goes_on: BTreeMap<(MemberKey, Frame), Frame>,
}

/// What these did from the first frame to the last is in every cell that is here ([`Trail::joined`]).
#[derive(Clone, Debug)]
struct Joined {
    who: BTreeSet<MemberKey>,
    from: Frame,
    to: Frame,
}

/// After all that somebody signs in a frame.
const LAST: u64 = u64::MAX;

/// By whose gap it is and when it began, a frame: of each that has been named its last one ([`Trail::gaps`]).
type Gaps = BTreeMap<(MemberKey, Frame), Frame>;

impl Trail {
    /// The trail of a session that begins at `from` with these presences: none in a world of "everything".
    pub fn new(hz: u32, from: Frame, start: Presences) -> Trail {
        let way = |m: &MemberKey, r: &Range| {
            let mut way = Way::default();
            way.push(Stay { from, after: 0, range: Some(Had::of(r)), links: start.links_of(m).cloned() });
            way
        };
        let stays = start.ranges().map(|(m, r)| (*m, way(m, r))).collect();
        Trail {
            hz,
            begins: from,
            old_before: Frame(0),
            events: Vec::new(),
            kept: [(0, start)].into(),
            stays,
            gaps: Gaps::new(),
            goes_on: Gaps::new(),
            joined: Vec::new(),
            undone: Vec::new(),
        }
    }

    /// This player's world is one that somebody gave whole, as of `at` ([`walking::Walks::give_all`]): whatever was right in it only up to an earlier frame was old at
    /// the giver's already, and stays so until it comes anew. Who has been where since says nothing of that.
    pub fn began_with_all(&mut self, at: Frame) {
        self.old_before = at;
    }

    /// Before which frame ([`Self::began_with_all`]).
    pub fn old_before(&self) -> Frame {
        self.old_before
    }

    /// Takes in what happened at `frame`: `seq` is the entry's number in its author's chain, 0 for what isn't signed by whom it
    /// is about. The same event twice counts once, and of one gap only the last frame that was named last. Whether somebody signed
    /// a place that doesn't count shows only here, as in the world: it depends on what they signed before.
    pub fn add(&mut self, frame: Frame, seq: u64, event: Event) {
        self.add_all([(frame, seq, event)]);
    }

    /// The same for any number of them, in any order. What follows the first one that is new is worked out once and not after each: when somebody's entries of some
    /// seconds came at once, that took half a second in one tick.
    pub fn add_all(&mut self, all: impl IntoIterator<Item = (Frame, u64, Event)>) {
        let first = all.into_iter().filter_map(|(frame, seq, event)| self.put(frame, seq, event)).min();
        if let Some(at) = first {
            self.work_out(at);
        }
    }

    /// Puts it in its place, and gives the first place from which on all has to be worked out again; `None` if it was there.
    fn put(&mut self, frame: Frame, seq: u64, event: Event) -> Option<usize> {
        let place = match &event {
            Event::Ended { who, begun } => Place(frame, 0, *who, begun.0),
            // All signed by whom they are about: in the order of that chain.
            Event::Signed { who, .. } | Event::Linked { who, .. } | Event::GoesOn { who } => Place(frame, 1, *who, seq),
            Event::Left { who } => Place(frame, 2, *who, seq),
            Event::Reach { .. } => Place(frame, 3, MemberKey([0; 32]), seq),
        };
        let mut from = usize::MAX;
        if let Event::Ended { who, begun } = event {
            let before = self.gaps.insert((who, begun), frame).filter(|last| *last != frame);
            let named = before.and_then(|last| self.found(&Place(last, 0, who, begun.0)).ok());
            if let Some(i) = named {
                self.events.remove(i);
                from = i;
            }
        }
        let at = self.found(&place).err()?;
        self.events.insert(at, (place, event));
        Some(at.min(from))
    }

    /// A gap of `who`'s, as the world has it now: with its last frame, and with the frame from which on they go on. As often as one
    /// likes: only the last word counts. That they signed to go on says nothing, since the world may have refused it. From which frame on
    /// it is another than it was thought here, if it is.
    pub fn end(&mut self, who: MemberKey, gap: &Gap) -> Option<Frame> {
        let last = self.gaps.get(&(who, gap.begun)).copied();
        let last = (last != Some(gap.last)).then(|| last.map_or(gap.last, |l| l.min(gap.last)));
        self.add(gap.last, 0, Event::Ended { who, begun: gap.begun });
        let before = match gap.again {
            Some(f) => self.goes_on.insert((who, gap.begun), f),
            None => self.goes_on.remove(&(who, gap.begun)),
        };
        if before == gap.again {
            return last;
        }
        let from = last.into_iter().chain(before).chain(gap.again).min();
        if let Some(i) = before.and_then(|f| self.found(&Place(f, 1, who, LAST)).ok()) {
            self.events.remove(i);
            self.work_out(i);
        }
        if let Some(f) = gap.again {
            self.add(f, LAST, Event::GoesOn { who });
        }
        from
    }

    /// Whether `who` went on at frame `at` after a gap, with what they had themselves or had fetched meanwhile.
    pub fn went_on(&self, who: &MemberKey, at: Frame) -> bool {
        self.goes_on.range((*who, Frame(0))..=(*who, Frame(u64::MAX))).any(|(_, again)| *again == at)
    }

    fn found(&self, place: &Place) -> Result<usize, usize> {
        self.events.binary_search_by(|(p, _)| p.cmp(place))
    }

    /// Works out what follows from event `at` and the later ones.
    fn work_out(&mut self, at: usize) {
        self.kept.retain(|n, _| *n <= at);
        let (&from, now) = self.kept.last_key_value().expect("the beginning");
        let mut now = now.clone();
        for way in self.stays.values_mut() {
            way.truncate(way.partition_point(|s| s.after <= from));
        }
        for i in from..self.events.len() {
            let (Place(from, _, who, _), event) = &self.events[i];
            let (from, after) = (*from, i + 1);
            step(&mut now, from, event, self.hz, &self.gaps);
            let about: Vec<MemberKey> = match event {
                Event::Reach { .. } => self.stays.keys().chain(now.ranges.keys()).copied().collect(),
                _ => vec![*who],
            };
            for m in about {
                let range = now.range(&m).map(Had::of);
                let links = now.links_of(&m).cloned();
                // Since when they have each is no matter here.
                fn cells(l: Option<&Arc<Links>>) -> impl Iterator<Item = CellKey> {
                    l.into_iter().flat_map(|l| &l.cells).map(|(c, _)| *c)
                }
                let way = self.stays.entry(m).or_default();
                let last = way.last();
                if last.and_then(|s| s.range.as_ref()) != range.as_ref()
                    || !cells(last.and_then(|s| s.links.as_ref())).eq(cells(links.as_ref()))
                {
                    way.push(Stay { from, after, range, links });
                }
            }
            if after % KEPT_EVERY == 0 {
                self.kept.insert(after, now.clone());
                if let Some(old) = after.checked_sub(KEPT_ALL * KEPT_EVERY).filter(|n| n % (KEPT_ALL * KEPT_EVERY) != 0)
                {
                    self.kept.remove(&old);
                }
            }
        }
    }

    /// (Regions, step 4) `who`, who weren't heard from `from` to `to`, are again, and what they did meanwhile is in: whatever is here
    /// now of a cell they were near then is right, or isn't here any more. So that they were there says nothing of its being old
    /// ([`Trail::is_old`]). What they signed in that time is to be added now, and so is every end of theirs that still holds: the
    /// time of those who come back hadn't ended.
    pub fn joined(&mut self, who: BTreeSet<MemberKey>, from: Frame, to: Frame) {
        self.gaps.retain(|(m, _), last| *last < from || !who.contains(m));
        let before = self.events.len();
        let first = self.events.partition_point(|(p, _)| p.0 < from);
        let mut i = 0;
        self.events.retain(|(_, e)| {
            i += 1;
            i <= first || !matches!(e, Event::Ended { who: m, .. } if who.contains(m))
        });
        self.joined.push(Joined { who, from, to });
        if self.events.len() < before {
            self.work_out(first);
        }
    }

    /// Whether there is a frame from `from` to `to` at which it counts that `who` was somewhere.
    fn counts(&self, who: &MemberKey, mut from: Frame, to: Frame) -> bool {
        let all_in = |f: Frame| self.joined.iter().find(|j| (j.from..=j.to).contains(&f) && j.who.contains(who));
        while from <= to {
            match all_in(from) {
                Some(j) => from = j.to.next(),
                None => return true,
            }
        }
        false
    }

    /// Everybody at the end of frame `f`.
    pub fn at(&self, f: Frame) -> Presences {
        let n = self.events.partition_point(|(p, _)| p.0 <= f);
        let (&from, now) = self.kept.range(..=n).next_back().expect("the beginning");
        let mut now = now.clone();
        for (Place(frame, ..), event) in &self.events[from..n] {
            step(&mut now, *frame, event, self.hz, &self.gaps);
        }
        now
    }

    /// The same for each of these frames, which come in order. Each event counts once: with [`Self::at`] for every step that somebody took in three minutes the game stood still for more than a second.
    pub fn along(&self, frames: impl IntoIterator<Item = Frame>, mut say: impl FnMut(Frame, &Presences)) {
        let mut last: Option<(usize, Presences)> = None;
        for f in frames {
            let n = self.events.partition_point(|(p, _)| p.0 <= f);
            let (from, mut now) = last.take().unwrap_or_else(|| {
                let (&from, now) = self.kept.range(..=n).next_back().expect("the beginning");
                (from, now.clone())
            });
            debug_assert!(from <= n, "in order");
            for (Place(frame, ..), event) in self.events.get(from..n).unwrap_or_default() {
                step(&mut now, *frame, event, self.hz, &self.gaps);
            }
            say(f, &now);
            last = Some((n, now));
        }
    }

    /// Who was the last in `cell` before frame `before`, and until when. Several, if they were there at the same frame. Empty if
    /// nobody ever was. The step from that frame is the last that ran there because of them, so the state one frame later is the
    /// newest of theirs that counts.
    ///
    /// It looks only at what they signed near the cell ([`Way`]), however long the session has lasted.
    pub fn last_in(&self, cell: &CellKey, before: Frame) -> Vec<(MemberKey, Frame)> {
        self.last(cell, false, before, |_| true)
    }

    /// Whether nobody has had this cell from `from` on, also by a link. Not known, and so not said, if the trail begins only after that.
    pub fn had_by_nobody_since(&self, cell: &CellKey, from: Frame) -> bool {
        self.begins <= from && self.last_holding(cell, Frame(u64::MAX)).iter().all(|(_, f)| *f < from)
    }

    /// The same for who had it last, also by a link: for whoever wants it, though time stood still there.
    pub fn last_holding(&self, cell: &CellKey, before: Frame) -> Vec<(MemberKey, Frame)> {
        self.last(cell, true, before, |_| true)
    }

    /// The same among all but `me`: whoever is there without having it is the last one there themselves.
    pub fn last_others(&self, me: &MemberKey, cell: &CellKey, before: Frame) -> Vec<(MemberKey, Frame)> {
        self.last(cell, true, before, |m| m != me)
    }

    /// Grows with whatever becomes known of who was where: as long as it is the same, every answer about the past is.
    pub fn how_much(&self) -> usize {
        self.events.len() + self.goes_on.len() + self.undone.len() + self.joined.len()
    }

    /// When `who` left last, or came back with a new game, which then had nothing of what they had before in memory.
    pub fn left(&self, who: &MemberKey) -> Option<Frame> {
        let left = |(p, e): &(Place, Event)| matches!(e, Event::Left { who: m } if m == who).then_some(p.0);
        self.events.iter().rev().find_map(left)
    }

    /// What [`Self::last_by`] goes by for frames before `r`: as long as it's the same, so is every answer. An event only ever comes in, but
    /// for the beginning and the end of a gap, which may go to another frame.
    pub fn known_before(&self, r: Frame) -> KnownBefore {
        let events = self.events.partition_point(|(p, _)| p.0 < r);
        KnownBefore { events, gaps: self.gaps.clone(), goes_on: self.goes_on.clone() }
    }

    /// Up to when `who` had this cell last, if they ever did.
    pub fn last_by(&self, who: &MemberKey, cell: &CellKey, before: Frame) -> Option<Frame> {
        self.last(cell, true, before, |m| m == who).first().map(|(_, f)| *f)
    }

    fn last(
        &self,
        cell: &CellKey,
        linked: bool,
        before: Frame,
        of: impl Fn(&MemberKey) -> bool,
    ) -> Vec<(MemberKey, Frame)> {
        let Some(to) = before.0.checked_sub(1).map(Frame) else { return Vec::new() };
        let last = |(m, way): (&MemberKey, &Way)| Some((*m, way.latest(cell, 0, linked, (Frame(0), to))?));
        let mut all: Vec<(MemberKey, Frame)> = self.stays.iter().filter(|(m, _)| of(m)).filter_map(last).collect();
        let latest = all.iter().map(|(_, f)| *f).max();
        all.retain(|(_, f)| Some(*f) == latest);
        all
    }

    /// Who was present from `from` to `to` in one of the cells around `cell`, or in it: something may have come from there.
    pub fn next_door(&self, cell: &CellKey, from: Frame, to: Frame) -> Vec<MemberKey> {
        let was = |(_, way): &(&MemberKey, &Way)| way.latest(cell, 1, false, (from, to)).is_some();
        self.stays.iter().filter(was).map(|(m, _)| *m).collect()
    }

    /// Whether `who` was present from `from` to `to` in `cell` or in one of those around it, or may have been, since the trail begins only after `from`. If not, nothing of that ran at theirs.
    pub fn may_have_run(&self, who: &MemberKey, cell: &CellKey, (from, to): (Frame, Frame)) -> bool {
        self.begins > from || self.stays.get(who).is_some_and(|way| way.latest(cell, 1, false, (from, to)).is_some())
    }

    /// All events, in order: for somebody who joins, or a keeper.
    pub fn events(&self) -> impl Iterator<Item = (Frame, u64, &Event)> {
        self.events.iter().map(|(p, e)| (p.0, p.3, e))
    }
}

fn step(now: &mut Presences, frame: Frame, event: &Event, hz: u32, gaps: &Gaps) {
    match event {
        Event::Ended { who, .. } => now.end(*who),
        // One that doesn't count changes nothing, here as in the world.
        Event::Signed { who, centres, jumps } => drop(now.sign(*who, centres.clone(), *jumps, frame, hz)),
        Event::Linked { who, cells } => drop(now.link(*who, cells, frame, hz)),
        Event::GoesOn { who } if now.over.contains(who) => now.go_on(*who, frame),
        Event::GoesOn { .. } => {}
        Event::Left { who } => now.leave(who),
        Event::Reach { reach, members } => now.set_reach(*reach, members.iter().copied(), frame),
    }
    // Whoever is gone before anything of theirs has settled since they came, or went on, has a gap from before that: no time runs
    // because of them in between.
    for ((who, begun), last) in gaps {
        if *last <= frame && frame < *begun {
            now.end(*who);
        }
    }
}

/// The level of the cells of an ordinary thing, 1 m large: 32 m wide.
pub const ORDINARY: i32 = 5 - CHUNK_EXP;
/// The level of the cells of 8 m. What lies in smaller ones reaches less than 12.5 cm from its middle.
pub const SMALL: i32 = ORDINARY - 2;

#[cfg(test)]
mod tests;
