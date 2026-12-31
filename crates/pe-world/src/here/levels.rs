//! What is known of every cell of a range or a zone, without looking each one up: a range of 8 has 17 cells along each axis on each
//! of ten levels, about 49,000, and each look climbs up to ten levels.
//!
//! - **Level by level, from the largest down** ([`Here::each_level`]). A cell takes what is known of the one around it, and the map's
//!   own entries go on top of that. So it costs a copy for each cell, and one look for each entry.
//! - **No further down than anything can be another there** ([`Here::lacks_in`]): below the smallest entry every cell is as the one around
//!   it.
//! - **What a range lacks is kept with the map** ([`Counted`]) until either changes. At rest it costs nothing.

use std::sync::{Arc, Mutex, OnceLock};

use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_seams::Frame;
use pe_seams::presence::{Centres, Range};
use pe_seams::statement::{Lack, outermost};

use super::{Beyond, CellState, Here, Known, Map};

/// The cells of one level from the lowest to the highest, both among them, with what is known of each.
#[derive(Clone, Debug)]
pub struct Level {
    level: i32,
    lo: [i128; 3],
    wide: [usize; 3],
    nearest: Vec<Option<Nearest>>,
}

/// The entry of a cell, or of the nearest cube around it that has one.
#[derive(Clone, Copy, Debug)]
struct Nearest {
    known: Known,
    own: bool,
}

impl Level {
    /// `None` for no cells. Those past the end of the space aren't among them.
    fn of(level: i32, (lo, hi): ([i128; 3], [i128; 3])) -> Option<Level> {
        let end = 1i128 << (MAX_LEVEL - level);
        let (lo, hi) = (lo.map(|x| x.max(-end)), hi.map(|x| x.min(end - 1)));
        let some = (0..3).all(|a| lo[a] <= hi[a]);
        some.then(|| Level {
            level,
            lo,
            wide: std::array::from_fn(|a| (hi[a] - lo[a]) as usize + 1),
            nearest: Vec::new(),
        })
    }

    pub fn level(&self) -> i32 {
        self.level
    }

    fn len(&self) -> usize {
        self.wide.iter().product()
    }

    fn hi(&self, axis: usize) -> i128 {
        self.lo[axis] + self.wide[axis] as i128 - 1
    }

    /// Where `c` is among them; `None` for one that isn't.
    fn place(&self, c: &[i128; 3]) -> Option<usize> {
        let at = |a: usize| usize::try_from(c[a] - self.lo[a]).ok().filter(|x| *x < self.wide[a]);
        Some((at(0)? * self.wide[1] + at(1)?) * self.wide[2] + at(2)?)
    }

    /// The cells, by x, then y, then z.
    fn cells(&self) -> impl Iterator<Item = CellKey> + use<> {
        let (level, lo, [x, y, z]) = (self.level, self.lo, self.wide.map(|w| w as i128));
        let all = (0..x).flat_map(move |x| (0..y).flat_map(move |y| (0..z).map(move |z| [x, y, z])));
        all.map(move |by| CellKey { level, c: std::array::from_fn(|a| lo[a] + by[a]) })
    }

    /// What is known of `cell`, as [`Here::known`] has it. `None` for one that isn't among them, too.
    pub fn known(&self, cell: &CellKey) -> Option<Known> {
        self.at(self.place(&cell.c).filter(|_| cell.level == self.level)?)
    }

    fn at(&self, place: usize) -> Option<Known> {
        self.nearest[place].filter(|n| n.own || n.known.within).map(|n| n.known)
    }

    /// Every cell of which anything is known, with that, by x, then y, then z.
    pub fn each(&self) -> impl Iterator<Item = (CellKey, Known)> + '_ {
        self.cells().enumerate().filter_map(|(n, c)| Some((c, self.at(n)?)))
    }

    /// The same, but only those that came later than the frame they are right at. A cell came with the last of its three coordinates, and
    /// `rows` say when each of those did, by axis, from the lowest on. One without a frame hasn't come.
    pub fn each_since<'a>(&'a self, rows: &'a [Vec<Option<Frame>>; 3]) -> impl Iterator<Item = (CellKey, Known)> + 'a {
        let [x, y, z] = self.wide;
        let all = (0..x).filter_map(move |i| Some((i, rows[0][i]?))).flat_map(move |(i, a)| {
            (0..y)
                .filter_map(move |j| Some((j, rows[1][j]?.max(a))))
                .flat_map(move |(j, b)| (0..z).filter_map(move |k| Some(([i, j, k], rows[2][k]?.max(b)))))
        });
        all.filter_map(move |(by, came)| {
            let known = self.at((by[0] * y + by[1]) * z + by[2])?;
            let (CellState::Whole { since } | CellState::Started { since }) = known.state else { return None };
            let c = || std::array::from_fn(|a| self.lo[a] + by[a] as i128);
            (since < came).then(|| (CellKey { level: self.level, c: c() }, known))
        })
    }

    /// Whether `cell` is among them.
    pub fn has(&self, cell: &CellKey) -> bool {
        cell.level == self.level && self.place(&cell.c).is_some()
    }

    /// The cubes `up` levels further up that any of them lie in, in order, each with the frame at which all of those in it were right that
    /// are among them; `None` if it isn't the same for all, or if one isn't here with everything in it.
    pub fn alike(&self, up: u32) -> Vec<(CellKey, Option<Frame>)> {
        let lo = self.lo.map(|x| x >> up);
        let wide: [usize; 3] = std::array::from_fn(|a| ((self.hi(a) >> up) - lo[a]) as usize + 1);
        let mut all: Vec<Option<Option<Frame>>> = vec![None; wide.iter().product()];
        let to: [Vec<usize>; 3] =
            std::array::from_fn(|a| self.along(a).map(|x| ((x >> up) - lo[a]) as usize).collect());
        let places = to[0].iter().flat_map(|i| {
            let (y, z) = (&to[1], &to[2]);
            y.iter().flat_map(move |j| z.iter().map(move |k| (i * wide[1] + j) * wide[2] + k))
        });
        for (at, cube) in places.enumerate() {
            let since = self.at(at).filter(|k| k.within).and_then(|k| match k.state {
                CellState::Whole { since } | CellState::Started { since } => Some(since),
                CellState::Coming => None,
            });
            all[cube] = Some(all[cube].map_or(since, |had| had.filter(|had| Some(*had) == since)));
        }
        let cubes = Level { level: self.level + up as i32, lo, wide, nearest: Vec::new() };
        cubes.cells().zip(all).filter_map(|(c, since)| Some((c, since?))).collect()
    }

    /// The coordinates along `axis`.
    pub fn along(&self, axis: usize) -> std::ops::RangeInclusive<i128> {
        self.lo[axis]..=self.hi(axis)
    }
}

/// For each coordinate along each axis of `level`, where the cube around it is along that axis in `around`.
fn ways_up(level: &Level, around: &Level) -> [Vec<Option<usize>>; 3] {
    std::array::from_fn(|a| {
        let up = |x: i128| usize::try_from((x >> 1) - around.lo[a]).ok().filter(|x| *x < around.wide[a]);
        level.along(a).map(up).collect()
    })
}

/// Of each cell of `level` in turn, where the one around it is in `around`; `None` for one that isn't there.
fn each_up(up: &[Vec<Option<usize>>; 3], around: &Level) -> impl Iterator<Item = Option<usize>> {
    let [_, y, z] = around.wide;
    up[0].iter().flat_map(move |i| {
        up[1].iter().flat_map(move |j| up[2].iter().map(move |k| Some(((*i)? * y + (*j)?) * z + (*k)?)))
    })
}

impl Map {
    /// The entries of the cells of `level`.
    fn own(&self, level: &Level) -> impl Iterator<Item = (usize, Known)> {
        let end = |x: i128, y: i128| CellKey { level: level.level, c: [x, y, y] };
        let slab = self.cells.range(end(level.lo[0], i128::MIN)..=end(level.hi(0), i128::MAX));
        slab.filter_map(move |(c, k)| Some((level.place(&c.c)?, *k)))
    }

    /// Fills in what is known of the cells of `level`, `around` being the level above.
    fn fill(&self, level: &mut Level, around: Option<&Level>) {
        let own: Vec<(usize, Known)> = self.own(level).collect();
        let len = level.len();
        level.nearest.clear();
        match around {
            Some(around) => {
                let up = ways_up(level, around);
                let cells = level.cells();
                let nearest = each_up(&up, around).zip(cells).map(|(up, cell)| match up {
                    Some(up) => around.nearest[up].map(|n| Nearest { own: false, ..n }),
                    None => self.outer(&cell).map(|(_, known)| Nearest { known, own: false }),
                });
                level.nearest.extend(nearest);
            }
            None => {
                level.nearest.resize(len, None);
                if let Some(b) = &self.beyond {
                    self.fill_beyond(level, b);
                }
            }
        }
        for (at, known) in own {
            level.nearest[at] = Some(Nearest { known, own: true });
        }
    }

    fn fill_beyond(&self, level: &mut Level, b: &Beyond) {
        let known = Known { state: CellState::Whole { since: b.since }, within: true };
        let is = |a: usize, x: i128| (b.lo[a]..=b.hi[a]).contains(&x);
        for (n, c) in level.cells().enumerate() {
            if (0..3).all(|a| is(a, c.c[a])) {
                level.nearest[n] = Some(Nearest { known, own: true });
            }
        }
        for c in &b.not {
            if let Some(n) = level.place(&c.c) {
                level.nearest[n] = None;
            }
        }
    }

    /// What of `range` isn't here, a cube with all in it where none of that is.
    fn lacks_in(&self, range: &Range) -> Vec<Lack> {
        let floor = range.floor();
        let mut levels: Vec<Level> = Vec::new();
        for level in (floor..self.from).rev() {
            let Some(l) = range.span(level).and_then(|s| Level::of(level, s)) else { break };
            levels.push(l);
        }
        // Down to one level below the smallest entry: from there on all in a cube is as that is. But for a cell whose cube isn't in range,
        // so that nothing speaks for it: that level has to be looked at itself.
        let lies_in =
            |l: &Level, around: &Level| (0..3).all(|a| l.lo[a] >> 1 >= around.lo[a] && l.hi(a) >> 1 <= around.hi(a));
        let has_own = |n: &usize| self.own(&levels[*n]).next().is_some();
        let entry = (0..levels.len()).rev().find(has_own).map_or(0, |n| n + 1);
        let alone = (1..levels.len()).rev().find(|n| !lies_in(&levels[*n], &levels[n - 1])).unwrap_or(0);
        levels.truncate(entry.max(alone) + 1);
        for n in 0..levels.len() {
            let (above, rest) = levels.split_at_mut(n);
            self.fill(&mut rest[0], above.last());
        }
        let here = |l: &Level, at: usize| l.at(at).is_some_and(|k| k.state.is_here());
        // Whether anything smaller in a cell is here, from below.
        let mut below: Vec<Vec<bool>> = levels.iter().map(|l| vec![false; l.len()]).collect();
        for n in (1..levels.len()).rev() {
            let (l, around) = (&levels[n], &levels[n - 1]);
            let up = ways_up(l, around);
            for (at, up) in each_up(&up, around).enumerate() {
                if let Some(up) = up.filter(|_| below[n][at] || here(l, at)) {
                    below[n - 1][up] = true;
                }
            }
        }
        let (mut out, mut named) = (Vec::new(), Vec::<bool>::new());
        for (n, l) in levels.iter().enumerate() {
            // Whether a cube around it is named with all in it.
            let around: Vec<bool> = match n.checked_sub(1).map(|n| &levels[n]) {
                Some(around) => each_up(&ways_up(l, around), around).map(|up| up.is_some_and(|up| named[up])).collect(),
                None => vec![false; l.len()],
            };
            named.clear();
            for (at, cell) in l.cells().enumerate() {
                let lacks = !around[at] && !here(l, at);
                if lacks {
                    out.push(Lack { cell, within: !below[n][at] });
                }
                named.push(around[at] || lacks && !below[n][at]);
            }
        }
        outermost(out)
    }
}

/// What the last range that was asked about lacks ([`Here::lacks_in`]). It goes with the map: a copy that is changed has none, nor has a
/// map that is changed in place ([`Counted::forget`]).
#[derive(Debug, Default)]
pub(super) struct Counted {
    lacks: Mutex<Option<(Asked, Arc<[Lack]>)>>,
    /// The cells that are on their way ([`Here::coming`]).
    coming: OnceLock<Arc<[CellKey]>>,
}

/// All of a range that says which cells are in it.
type Asked = (Centres, i128);

impl Clone for Counted {
    fn clone(&self) -> Counted {
        Counted::default()
    }
}

/// It says nothing that the map doesn't.
impl PartialEq for Counted {
    fn eq(&self, _: &Counted) -> bool {
        true
    }
}

impl Counted {
    pub(super) fn forget(&mut self) {
        *self = Counted::default();
    }
}

#[cfg(test)]
thread_local! {
    static COUNTED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How often this thread has gone over the cells of a range.
#[cfg(test)]
fn counted() -> u64 {
    COUNTED.with(std::cell::Cell::get)
}

impl Here {
    /// What is known of the cells that `span` names by their lowest and highest coordinates on each level, from the largest level that isn't
    /// always here down to `floor`. Nothing for a whole world.
    pub fn each_level(
        &self,
        floor: i32,
        span: impl Fn(i32) -> Option<([i128; 3], [i128; 3])>,
        mut f: impl FnMut(&Level),
    ) {
        let Some(m) = &self.0 else { return };
        let mut around: Option<Level> = None;
        for level in (floor..m.from).rev() {
            let Some(mut l) = span(level).and_then(|s| Level::of(level, s)) else { return };
            m.fill(&mut l, around.as_ref());
            f(&l);
            around = Some(l);
        }
    }

    /// The cells that are on their way. It goes over the map once after each change of it, and costs nothing until the next one.
    pub fn coming(&self) -> Arc<[CellKey]> {
        let Some(m) = &self.0 else { return Arc::default() };
        let all = || m.cells.iter().filter(|(_, k)| k.state == CellState::Coming).map(|(c, _)| *c).collect();
        Arc::clone(m.counted.coming.get_or_init(all))
    }

    /// What of `range`, which isn't everywhere, isn't here, as a statement names it ([`outermost`]).
    pub(crate) fn lacks_in(&self, range: &Range) -> Arc<[Lack]> {
        let (Some(m), Some(centres), Some((lo, hi))) = (&self.0, range.centres(), range.span(range.floor())) else {
            return Arc::default();
        };
        let asked = (centres.clone(), hi[0] - lo[0]);
        let mut kept = m.counted.lacks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, lacks)) = kept.as_ref().filter(|(a, _)| *a == asked) {
            return Arc::clone(lacks);
        }
        #[cfg(test)]
        COUNTED.with(|n| n.set(n.get() + 1));
        let lacks: Arc<[Lack]> = m.lacks_in(range).into();
        *kept = Some((asked, Arc::clone(&lacks)));
        lacks
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeSet;

    use pe_seams::MemberKey;
    use pe_seams::presence::{Event, Presences, Reach, Trail};

    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);

    /// Numbers that come out the same each time.
    pub(crate) fn random(seed: u64) -> impl FnMut(u64) -> u64 {
        let mut s = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        move |n| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s % n
        }
    }

    /// Somewhere to stand, with a centre that is behind on some levels, as one is just past a border.
    pub(crate) fn stands(next: &mut impl FnMut(u64) -> u64, floor: i32) -> Centres {
        loop {
            let mut c: [i128; 3] = std::array::from_fn(|_| i128::from(next(9)) - 4);
            let mut all = vec![c];
            for level in floor..MAX_LEVEL {
                c = c.map(|x| (x >> 1) + if level < floor + 8 { [0, 0, 0, 1, -1][next(5) as usize] } else { 0 });
                all.push(c);
            }
            if let Some(is) = Centres::new(floor, |level| Some(CellKey { level, c: all[(level - floor) as usize] })) {
                return is;
            }
        }
    }

    /// The range after some steps, so that not all of it came at once.
    pub(crate) fn walks(next: &mut impl FnMut(u64) -> u64, cells: u32, floor: i32) -> Range {
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(cells), members: vec![ME] });
        for f in 1..=4 {
            t.add(Frame(f * 100), f, Event::Signed { who: ME, centres: stands(next, floor), jumps: true });
        }
        t.at(Frame(400)).range(&ME).expect("signed").clone()
    }

    /// Sets or forgets something in or beside what `range` has.
    pub(crate) fn change(next: &mut impl FnMut(u64) -> u64, h: &mut Here, range: &Range) {
        let from = h.all_from().expect("a part");
        let level = range.floor() - 1 + next((from - range.floor() + 1) as u64) as i32;
        let (lo, hi) = range.span(level.max(range.floor())).expect("it has some");
        let at = |x: i128| if level < range.floor() { 2 * x } else { x };
        let one = |a: usize, by: u64| at(lo[a] - 1 + i128::from(by));
        let by: [u64; 3] = std::array::from_fn(|a| next((hi[a] - lo[a] + 3) as u64));
        let cell = CellKey { level, c: std::array::from_fn(|a| one(a, by[a])) };
        let since = Frame(next(5) * 90);
        let state = match next(6) {
            0 => CellState::Coming,
            1 => CellState::Started { since },
            _ => CellState::Whole { since },
        };
        match next(4) {
            0 => h.forget(cell, next(2) == 0),
            _ => h.set(cell, Known { state, within: next(3) > 0 }),
        }
    }

    /// A map with this and that in it; some have a box of cubes without an entry each.
    pub(crate) fn some(next: &mut impl FnMut(u64) -> u64, range: &Range) -> Here {
        let mut h = Here::only_from(range.floor() + 1 + next(6) as i32);
        if next(2) == 0 {
            let (lo, hi) = range.span(h.all_from().expect("a part") - 1).expect("it has some");
            h = h.with_beyond(
                lo.map(|x| x + i128::from(next(3)) - 1),
                hi.map(|x| x + 1 - i128::from(next(3))),
                Frame(50),
            );
        }
        for _ in 0..next(40) {
            change(next, &mut h, range);
        }
        h
    }

    /// Level by level each cell is known as it is by itself, and those that came into the ring later than they are right are the ones that
    /// say so by themselves. Of eight and of 64 cubes at once it is said what is said of each of them. Red with a cube's entry taken for
    /// one of the cells in it, with the cubes beyond left out, and with cells whose larger one isn't among them passed over.
    #[test]
    fn whole_levels_are_known_as_each_cell_is() {
        let (mut seen, mut came, mut same) = (0, 0, 0);
        for seed in 0..120 {
            let mut next = random(seed + 1);
            let range = walks(&mut next, [1, 2, 3, 5][seed as usize % 4], -5);
            let h = some(&mut next, &range);
            let mut levels = Vec::new();
            h.each_level(
                -5,
                |level| range.span(level),
                |l| {
                    levels.push(l.level());
                    let all: Vec<_> = range.cells(l.level()).filter_map(|c| Some((c, h.known(&c)?))).collect();
                    assert_eq!(l.each().collect::<Vec<_>>(), all, "seed {seed}");
                    assert!(range.cells(l.level()).all(|c| l.has(&c) && l.known(&c) == h.known(&c)));
                    let rows = |a: usize| -> Vec<Option<Frame>> {
                        l.along(a).map(|x| range.along_ring(l.level(), a, x).filter(|f| f.0 <= 300)).collect()
                    };
                    let later: Vec<_> = l.each_since(&std::array::from_fn(rows)).collect();
                    let is = |(c, k): &(CellKey, Known)| {
                        let came = range.ring_since(c).filter(|f| f.0 <= 300);
                        crate::walk::since(k).zip(came).is_some_and(|(since, came)| since < came)
                    };
                    assert_eq!(later, all.iter().filter(|x| is(x)).copied().collect::<Vec<_>>(), "seed {seed}");
                    (seen, came) = (seen + all.len(), came + later.len());
                    for up in [1, 2] {
                        for (cube, since) in l.alike(up) {
                            let of = range.cells(l.level()).filter(|c| c.c.map(|x| x >> up) == cube.c);
                            let of: BTreeSet<_> = of
                                .map(|c| h.known(&c).filter(|k| k.within).as_ref().and_then(crate::walk::since))
                                .collect();
                            assert_eq!(
                                since,
                                of.first().copied().flatten().filter(|_| of.len() == 1),
                                "seed {seed}, {cube:?}"
                            );
                            same += usize::from(since.is_some());
                        }
                    }
                },
            );
            assert_eq!(levels, (-5..h.all_from().expect("a part")).rev().collect::<Vec<_>>());
        }
        assert!(seen > 10_000 && came > 1_000 && same > 1_000, "{seen}, {came}, {same}");
    }

    /// What a range lacks is counted once, until the map changes, also in place, or the range does. Red with either left out.
    #[test]
    fn what_is_lacking_is_counted_once_until_something_changes() {
        let mut next = random(5);
        let [one, other] = [0, 1].map(|_| walks(&mut next, 2, -5));
        let mut h = Here::only_from(0);
        let from = counted();
        let named = |h: &Here, r: &Range| h.lacks_in(r).to_vec();
        let first = named(&h, &one);
        assert!(!first.is_empty() && named(&h, &one) == first && named(&h.clone(), &one) == first);
        assert_eq!(counted() - from, 1);
        assert_ne!(named(&h, &other), first);
        assert_ne!(named(&h, &one), named(&h, &other));
        let cell = range_top(&one);
        h.set(cell, Known { state: CellState::Whole { since: Frame(1) }, within: true });
        let now = named(&h, &one);
        assert!(first.iter().any(|l| l.cell == cell) && now.iter().all(|l| l.cell != cell));
        h.forget(cell, true);
        assert_eq!(named(&h, &one), first);
        let (lo, hi) = one.span(-1).expect("it has some");
        assert!(named(&h.with_beyond(lo, hi, Frame(1)), &one).is_empty());
    }

    fn range_top(range: &Range) -> CellKey {
        range.centre(-1).expect("it has one")
    }
}
