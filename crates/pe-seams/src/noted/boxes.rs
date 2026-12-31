//! Where somebody was, as boxes of cells: with a range of 8 cells that is fifty thousand cells wherever they stand, and for ten minutes on foot a million. Nearly all of them are empty, so nothing
//! ever makes a list of them: whoever needs to know asks for one cell at a time.

use super::Span;
use crate::cubes::is_cube;
use crate::{CellKey, Frame};

/// All cells of one level from the lowest on, so many along each axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Block {
    pub lowest: CellKey,
    pub size: [u64; 3],
}

impl Block {
    fn cells(self) -> impl Iterator<Item = CellKey> {
        let Block { lowest: CellKey { level, c }, size } = self;
        let along = move |a: usize| (0..size[a]).map(move |n| c[a] + i128::from(n));
        along(0).flat_map(move |x| along(1).flat_map(move |y| along(2).map(move |z| CellKey { level, c: [x, y, z] })))
    }

    /// The highest cell in it.
    fn highest(&self) -> [i128; 3] {
        std::array::from_fn(|a| self.lowest.c[a].saturating_add(i128::from(self.size[a]) - 1))
    }

    fn holds(&self, c: &CellKey) -> bool {
        let last = self.highest();
        c.level == self.lowest.level && (0..3).all(|a| (self.lowest.c[a]..=last[a]).contains(&c.c[a]))
    }

    /// Whether any cell of it lies in `cube`, or is it.
    fn meets(&self, cube: &CellKey) -> bool {
        let Some(up) = cube.level.checked_sub(self.lowest.level).and_then(|n| u32::try_from(n).ok()) else {
            return false;
        };
        let (last, up) = (self.highest(), up.min(127));
        (0..3).all(|a| (self.lowest.c[a] >> up..=last[a] >> up).contains(&cube.c[a]))
    }

    pub(super) fn is_sound(&self) -> bool {
        self.size.iter().all(|n| *n > 0)
            && is_cube(&self.lowest)
            && is_cube(&CellKey { c: self.highest(), ..self.lowest })
    }

    /// `cells`, each once, in few boxes: first those in a row along z, then such rows beside each other along y, then such planes along x. Every cell is in one of them.
    fn of(cells: impl Iterator<Item = CellKey>) -> Vec<Block> {
        let mut all: Vec<Block> = cells.map(|c| Block { lowest: c, size: [1; 3] }).collect();
        for a in [2, 1, 0] {
            // What may be put together stands one after the other: the same but for where it begins along this axis.
            let but = |b: &Block| {
                let (mut lowest, mut size) = (b.lowest, b.size);
                (lowest.c[a], size[a]) = (0, 0);
                (lowest, size)
            };
            all.sort_unstable_by_key(|b| (but(b), b.lowest.c[a]));
            let mut out: Vec<Block> = Vec::new();
            for b in all {
                match out.last_mut() {
                    Some(l) if but(l) == but(&b) && l.lowest.c[a] + i128::from(l.size[a]) == b.lowest.c[a] => {
                        l.size[a] += b.size[a];
                    }
                    _ => out.push(b),
                }
            }
            all = out;
        }
        all
    }
}

/// Cells that somebody was in, each with when, in boxes of those of one time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Boxes {
    /// By level, then by about how wide they are ([`wide`]), then from the lowest on, each once: whoever asks for a cell looks only at those that begin near it.
    all: Vec<(Block, Span)>,
}

/// The power of two that is no more than its width along x.
fn wide(b: &Block) -> u32 {
    b.size[0].max(1).ilog2()
}

impl Boxes {
    pub(super) fn of(mut all: Vec<(Block, Span)>) -> Boxes {
        all.sort_unstable_by_key(|(b, s)| (b.lowest.level, wide(b), *b, *s));
        all.dedup();
        Boxes { all }
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// How many boxes.
    pub fn len(&self) -> usize {
        self.all.len()
    }

    /// How many cells are in them; one that is in several counts as often. For the log.
    pub fn count(&self) -> u64 {
        let of = |b: &Block| b.size.iter().fold(1u64, |n, by| n.saturating_mul(*by));
        self.all.iter().map(|(b, _)| of(b)).fold(0, u64::saturating_add)
    }

    /// Those of one level.
    fn on(&self, level: i32) -> &[(Block, Span)] {
        let from = self.all.partition_point(|(b, _)| b.lowest.level < level);
        let long = self.all[from..].partition_point(|(b, _)| b.lowest.level == level);
        &self.all[from..from + long]
    }

    /// When they were in `cell`. It costs the boxes that begin no farther before it along x than they are wide.
    pub fn times<'a>(&'a self, cell: &'a CellKey) -> impl Iterator<Item = Span> + 'a {
        let mut left = self.on(cell.level);
        let near = std::iter::from_fn(move || {
            let (first, x) = (wide(&left.first()?.0), cell.c[0]);
            let (alike, rest) = left.split_at(left.partition_point(|(b, _)| wide(b) == first));
            left = rest;
            let from = alike.partition_point(|(b, _)| b.lowest.c[0] <= x.saturating_sub(2i128 << first));
            let to = alike.partition_point(|(b, _)| b.lowest.c[0] <= x);
            Some(&alike[from.min(to)..to])
        });
        near.flatten().filter(|(b, _)| b.holds(cell)).map(|(_, s)| *s)
    }

    pub fn holds(&self, cell: &CellKey) -> bool {
        self.times(cell).next().is_some()
    }

    /// Whether any cell of them lies in `cube`, or is it.
    pub fn meets(&self, cube: &CellKey) -> bool {
        let upto = self.all.partition_point(|(b, _)| b.lowest.level <= cube.level);
        self.all[..upto].iter().any(|(b, _)| b.meets(cube))
    }

    /// Every cell of them. As many as there are: only for whoever made them.
    pub fn cells(&self) -> impl Iterator<Item = CellKey> + '_ {
        self.all.iter().flat_map(|(b, _)| b.cells())
    }

    /// The first frame of any of them.
    pub fn from(&self) -> Option<Frame> {
        self.all.iter().map(|(_, s)| s.from).min()
    }

    /// By when it was, for whoever writes them: a time, and its boxes.
    pub(super) fn by_time(&self) -> Vec<(Span, Vec<Block>)> {
        let mut all: Vec<(Span, Block)> = self.all.iter().map(|(b, s)| (*s, *b)).collect();
        all.sort_unstable();
        all.chunk_by(|a, b| a.0 == b.0).map(|of| (of[0].0, of.iter().map(|(_, b)| *b).collect())).collect()
    }

    /// Those of what began before `until`.
    pub fn retain_before(&mut self, until: Frame) {
        self.all.retain(|(_, s)| s.from < until);
    }

    pub fn with(&mut self, other: Boxes) {
        if self.is_empty() {
            *self = other;
        } else if !other.is_empty() {
            self.all.extend(other.all);
            *self = Boxes::of(std::mem::take(&mut self.all));
        }
    }
}

/// Puts cells into [`Boxes`] as they come, so that no list of all of them is ever made.
#[derive(Debug, Default)]
pub struct Boxing(Vec<(Block, Span)>);

impl Boxing {
    /// `cells`, in any order.
    pub fn add(&mut self, cells: &mut Vec<(CellKey, Span)>) {
        cells.sort_unstable_by_key(|(c, s)| (*s, *c));
        cells.dedup();
        for of in cells.chunk_by(|a, b| a.1 == b.1) {
            self.0.extend(Block::of(of.iter().map(|(c, _)| *c)).into_iter().map(|b| (b, of[0].1)));
        }
        cells.clear();
    }

    /// All cells of `level` from corner to corner.
    pub fn block(&mut self, level: i32, (lo, hi): ([i128; 3], [i128; 3]), span: Span) {
        let size = std::array::from_fn(|a| u64::try_from(hi[a] - lo[a] + 1).unwrap_or_default());
        if size.iter().all(|n| *n > 0) {
            self.0.push((Block { lowest: CellKey { level, c: lo }, size }, span));
        }
    }

    pub fn done(self) -> Boxes {
        Boxes::of(self.0)
    }
}

impl FromIterator<(CellKey, Span)> for Boxes {
    fn from_iter<T: IntoIterator<Item = (CellKey, Span)>>(cells: T) -> Boxes {
        let mut out = Boxing::default();
        out.add(&mut cells.into_iter().collect());
        out.done()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::iter::successors;

    use super::*;

    /// Cells here and there, and in rows, for several times: each is in the boxes at just the times it was in the list, and a cube meets them if a cell of the list lies in it. Red with a box one longer or
    /// shorter, and with a cube looked at by its lowest corner alone.
    #[test]
    fn boxes_say_of_each_cell_what_the_list_says() {
        for seed in 1..=30u64 {
            let mut n = seed;
            let mut next = |of: u64| {
                n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                (n >> 33) % of
            };
            let mut list: Vec<(CellKey, Span)> = Vec::new();
            for _ in 0..12 {
                let (level, from) = (next(3) as i32 - 5, Frame(next(4)));
                let span = Span::new(from, (next(2) == 0).then(|| Frame(10 + next(3))));
                let at: [i128; 3] = std::array::from_fn(|_| i128::from(next(9)) - 6);
                let size = std::array::from_fn(|_| 1 + next(4));
                list.extend(Block { lowest: CellKey { level, c: at }, size }.cells().map(|c| (c, span)));
            }
            let boxes: Boxes = list.iter().copied().collect();
            assert!(boxes.len() * 3 < list.len(), "{} of {}", boxes.len(), list.len());
            list.sort_unstable();
            list.dedup();
            assert_eq!(boxes.count(), list.len() as u64);
            let up = |k: &CellKey| successors(Some(*k), |k| Some(k.parent())).take(4);
            let around: BTreeSet<CellKey> = list.iter().flat_map(|(k, _)| up(k)).collect();
            for level in -6..=-2 {
                for c in (Block { lowest: CellKey { level, c: [-8; 3] }, size: [14; 3] }).cells() {
                    let mut is: Vec<Span> = boxes.times(&c).collect();
                    is.sort_unstable();
                    let of: Vec<Span> = list.iter().filter(|(k, _)| *k == c).map(|(_, s)| *s).collect();
                    assert_eq!(is, of, "seed {seed}, {c:?}");
                    assert_eq!(boxes.meets(&c), around.contains(&c), "seed {seed}, {c:?}");
                }
            }
        }
    }
}
