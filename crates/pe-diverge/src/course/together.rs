//! Which of the cells that both sides did something in hang together, by what the two noted alone: so every machine finds the same, whatever of
//! it is here and wherever its player is. For where one of two versions has to stay in all of a place, or a wall would come from
//! one and what leans on it from the other.

use std::collections::{BTreeMap, BTreeSet};

use pe_core::coords::cell_size;
use pe_seams::CellKey;
use pe_seams::noted::Noted;
use pe_seams::presence::ALL_FROM;

/// Cells that hang together: each set as large as it is.
#[derive(Default)]
pub(super) struct Sets(BTreeMap<CellKey, CellKey>);

impl Sets {
    pub(super) fn top(&mut self, c: CellKey) -> CellKey {
        let above = *self.0.entry(c).or_insert(c);
        if above == c {
            return c;
        }
        let top = self.top(above);
        if top != above {
            self.0.insert(c, top);
        }
        top
    }

    /// The lowest one names the set.
    pub(super) fn join(&mut self, a: CellKey, b: CellKey) {
        let (a, b) = (self.top(a), self.top(b));
        if a != b {
            self.0.insert(a.max(b), a.min(b));
        }
    }

    /// Joins what lies next to each other of `busy`, within `strip` and as far as a thing reaches out of its cell. A return can have ten thousand
    /// places, and the smallest have thousands of others around them. So it goes by blocks in which all hang together anyway ([`Near`]), and
    /// what lies around a larger place is looked up once for all the small ones in it.
    pub(super) fn join_near(&mut self, busy: &BTreeSet<CellKey>, strip: f64) {
        let mut near = Near::new(busy, strip);
        near.join_blocks();
        // One of those around each place of a larger level that has a smaller one in it: all of them hang together by then.
        let mut around: BTreeMap<CellKey, Option<usize>> = BTreeMap::new();
        for i in 0..near.all.len() {
            let c = near.all[i];
            for n in 0..near.levels.len() {
                let level = near.levels[n].0;
                if level <= c.level {
                    continue;
                }
                let at = CellKey { level, c: c.c.map(|v| v >> (level - c.level).min(127)) };
                let one = *around.entry(at).or_insert_with(|| near.join_around(at, near.levels[n].1));
                one.into_iter().for_each(|k| near.join(i, k));
            }
        }
        for i in 0..near.all.len() {
            let top = near.top(i);
            self.join(near.all[i], near.all[top]);
        }
    }
}

/// [`Sets::join_near`] while it goes on. Each place goes by its number in `all`.
struct Near {
    all: Vec<CellKey>,
    /// For each one that comes before it in its set, or itself.
    tops: Vec<usize>,
    /// The levels there are, each with how many of its cells the strip reaches: one, but for cells smaller than it.
    levels: Vec<(i32, i128)>,
    /// The places by blocks of cells, on each level so large that any two in one reach each other. So all in one hang together, and what else a cell
    /// reaches lies in a block beside its own.
    blocks: BTreeMap<CellKey, Vec<usize>>,
}

impl Near {
    fn new(busy: &BTreeSet<CellKey>, strip: f64) -> Near {
        let all: Vec<CellKey> = busy.iter().copied().collect();
        let (mut levels, mut blocks): (Vec<(i32, i128)>, BTreeMap<_, Vec<usize>>) = Default::default();
        for (i, c) in all.iter().enumerate() {
            let far = match levels.last() {
                Some((level, far)) if *level == c.level => *far,
                _ => {
                    let far = cell_size(c.level).map_or(1.0, |edge| (strip / edge + 1.0 / 8.0).ceil());
                    levels.push((c.level, (far as i128).clamp(1, 8)));
                    levels[levels.len() - 1].1
                }
            };
            blocks.entry(block(*c, far)).or_default().push(i);
        }
        Near { tops: (0..all.len()).collect(), all, levels, blocks }
    }

    fn top(&mut self, mut i: usize) -> usize {
        while self.tops[i] != i {
            self.tops[i] = self.tops[self.tops[i]];
            i = self.tops[i];
        }
        i
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.top(a), self.top(b));
        self.tops[a.max(b)] = a.min(b);
    }

    /// Joins all of one level that reach each other.
    fn join_blocks(&mut self) {
        let blocks = std::mem::take(&mut self.blocks);
        for (at, these) in &blocks {
            these.iter().for_each(|i| self.join(these[0], *i));
            let far = self.levels.iter().find(|(level, _)| *level == at.level).map_or(1, |l| l.1);
            // Each two blocks once.
            for those in beside(*at).filter(|b| b > at).filter_map(|b| blocks.get(&b)) {
                if self.top(these[0]) == self.top(those[0]) {
                    continue;
                }
                let all = &self.all;
                if these.iter().any(|a| those.iter().any(|b| reaches(all[*a], all[*b], far))) {
                    self.join(these[0], those[0]);
                }
            }
        }
        self.blocks = blocks;
    }

    /// Joins those that `at` reaches on its own level, and gives back one of them.
    fn join_around(&mut self, at: CellKey, far: i128) -> Option<usize> {
        let mut one: Option<usize> = None;
        for b in beside(block(at, far)) {
            let Some(first) = self.blocks.get(&b).map(|those| those[0]) else { continue };
            if one.is_some_and(|one| self.top(one) == self.top(first)) {
                continue;
            }
            if self.blocks[&b].iter().any(|k| reaches(at, self.all[*k], far)) {
                self.join(*one.get_or_insert(first), first);
            }
        }
        one
    }
}

/// The block of cells that `c` lies in ([`Near::blocks`]).
fn block(c: CellKey, far: i128) -> CellKey {
    CellKey { level: c.level, c: c.c.map(|v| v.div_euclid(far + 1)) }
}

/// A block and the 26 around it.
fn beside(b: CellKey) -> impl Iterator<Item = CellKey> {
    let by = move |n: i128| [b.c[0] + n / 9 - 1, b.c[1] + n / 3 % 3 - 1, b.c[2] + n % 3 - 1];
    (0..27).map(move |n| CellKey { level: b.level, c: by(n) })
}

/// Whether two cells of one level lie at most `far` cells from each other along each axis.
fn reaches(a: CellKey, b: CellKey, far: i128) -> bool {
    (0..3).all(|x| a.c[x].abs_diff(b.c[x]) <= far as u128)
}

/// `cells` by what hangs together: what one group lay in, where one thing went, and what lies next to each other within `strip` and as far
/// as a thing reaches out of its cell. A cell in which nothing is noted but that somebody was there joins nothing, nor do the largest ones by lying near it, whatever
/// is noted there: everything lies in one of those, and a sun that a script turns would bring all places of the world together (@chunks-reviewer).
pub(super) fn hang_together(cells: &BTreeSet<CellKey>, noted: [&Noted; 2], strip: f64) -> Vec<BTreeSet<CellKey>> {
    let mut sets = Sets(cells.iter().map(|c| (*c, *c)).collect());
    let mut busy: BTreeSet<CellKey> = BTreeSet::new();
    for n in noted {
        busy.extend(n.happened.iter().map(|(c, ..)| *c).chain(n.moving.iter().map(|(c, _)| *c)));
        busy.extend(n.scripts.iter().map(|(c, ..)| *c));
        let groups = n.groups.iter().map(|(g, _)| g.clone());
        let went = n.lay.values().map(|lay| lay.iter().filter_map(|(_, c)| *c).collect::<Vec<_>>());
        for all in groups.chain(went) {
            busy.extend(all.iter().copied());
            all.windows(2).for_each(|w| sets.join(w[0], w[1]));
        }
    }
    busy.retain(|c| c.level < ALL_FROM);
    sets.join_near(&busy, strip);
    let mut out: BTreeMap<CellKey, BTreeSet<CellKey>> = BTreeMap::new();
    for c in cells {
        out.entry(sets.top(*c)).or_default().insert(*c);
    }
    out.into_values().collect()
}

/// Whether something of a script lay in one of `cells` on either side.
pub(super) fn with_scripts(cells: &BTreeSet<CellKey>, noted: [&Noted; 2]) -> bool {
    noted.iter().any(|n| n.scripts.iter().any(|(c, ..)| cells.contains(c)))
}

#[cfg(test)]
mod tests {
    use pe_seams::noted::Span;
    use pe_seams::{Frame, Hash, ObjectId};

    use super::*;

    fn cell(level: i32, x: i128) -> CellKey {
        CellKey { level, c: [x, 0, 0] }
    }

    /// Each place with each one around it, as [`Sets::join_near`] says it.
    fn join_each(sets: &mut Sets, busy: &BTreeSet<CellKey>, strip: f64) {
        for (c, k) in busy.iter().flat_map(|c| busy.iter().map(move |k| (c, k))).filter(|(c, k)| k.level >= c.level) {
            let far = (strip / cell_size(k.level).expect("a level") + 1.0 / 8.0).ceil().clamp(1.0, 8.0) as u128;
            let up = k.level - c.level;
            if (0..3).all(|a| k.c[a].abs_diff(c.c[a] >> up.min(127)) <= far) {
                sets.join(*c, *k);
            }
        }
    }

    /// `n` places on `levels`, spread over a cube of `wide` smallest cells around the origin.
    fn scattered(n: usize, levels: std::ops::RangeInclusive<i32>, wide: i128, mut seed: u64) -> BTreeSet<CellKey> {
        let mut next = |of: i128| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            i128::from(seed >> 33).rem_euclid(of)
        };
        let least = *levels.start();
        let many = i128::from(*levels.end() - least + 1);
        let mut one = || {
            let up = next(many) as i32;
            CellKey { level: least + up, c: [(); 3].map(|()| (next(wide) - wide / 2) >> up) }
        };
        (0..n).map(|_| one()).collect()
    }

    /// It finds what looking at each pair finds, thinly spread and close together, over several levels, with cells smaller than the strip and larger
    /// ones. Red with blocks one cell larger, with blocks beside each other joined unlooked, and with only the first block around a larger place.
    #[test]
    fn neighbours_are_the_same_as_by_looking_at_each_pair() {
        let mut kinds = BTreeSet::new();
        for (n, levels, wide) in [
            (300, -12..=-12, 60),
            (300, -12..=-12, 24),
            (300, -13..=-5, 400),
            (300, -13..=-5, 90),
            (200, -9..=-3, 40),
            (60, -12..=-12, 200),
        ] {
            for (seed, strip) in (0..20).flat_map(|seed| [(seed, 1.0), (seed, 13.5)]) {
                let busy = scattered(n, levels.clone(), wide, seed);
                let (mut by_blocks, mut by_pairs) = (Sets::default(), Sets::default());
                by_blocks.join_near(&busy, strip);
                join_each(&mut by_pairs, &busy, strip);
                let of = |sets: &mut Sets| busy.iter().map(|c| sets.top(*c)).collect::<Vec<_>>();
                let found = of(&mut by_blocks);
                assert_eq!(found, of(&mut by_pairs), "{n} on {levels:?} in {wide}, strip {strip}, seed {seed}");
                kinds.insert(found.iter().collect::<BTreeSet<_>>().len());
            }
        }
        assert!(kinds.len() > 5, "all in one, or each alone, tests nothing: {kinds:?}");
        // Two of 2 m that don't reach each other, and one of 25 cm between them that both reach. Without it they stay two.
        let two = [cell(-9, -7), cell(-9, 7)];
        for (between, sets) in [(vec![cell(-12, 0)], 1), (vec![], 2)] {
            let busy: BTreeSet<CellKey> = two.into_iter().chain(between).collect();
            let (mut by_blocks, mut by_pairs) = (Sets::default(), Sets::default());
            by_blocks.join_near(&busy, 13.5);
            join_each(&mut by_pairs, &busy, 13.5);
            let tops = |of: &mut Sets| busy.iter().map(|c| of.top(*c)).collect::<BTreeSet<_>>();
            assert_eq!((tops(&mut by_blocks).len(), tops(&mut by_pairs).len()), (sets, sets));
        }
    }

    /// What a large return costs. It used to be seconds, in one tick.
    #[test]
    #[ignore = "a table, release only"]
    fn what_hanging_together_costs() {
        println!("places, levels, spread over | ms");
        for (n, levels, wide) in [
            (10_000, -10..=-9, 26),
            (10_000, -12..=-12, 60),
            (10_000, -12..=-12, 1_000),
            (10_000, -13..=-5, 400),
            (40_000, -13..=-5, 4_000),
        ] {
            let busy = scattered(n, levels.clone(), wide, 1);
            let t = std::time::Instant::now();
            Sets::default().join_near(&busy, 13.5);
            let ms = t.elapsed().as_secs_f64() * 1e3;
            println!("{:6} {levels:?} {wide:5} | {ms:8.1}", busy.len());
            assert!(n > 10_000 || ms < 50.0, "{ms} ms");
        }
    }

    /// Neighbours hang together, and what a group or a thing on its way connects, over cells that aren't among them too. A large cell in
    /// which nothing is noted brings nothing together, nor does one of the largest in which something is. Red with either counted.
    #[test]
    fn what_hangs_together_is_found_from_the_notes() {
        let mut a = Noted::default();
        let mut b = Noted::default();
        for x in [0, 1, 10, 20, 30, 40] {
            a.happened.push((cell(-5, x), Frame(5), Hash([1; 32])));
        }
        b.groups.push((vec![cell(-5, 10), cell(-5, 15), cell(-5, 20)], Span::new(Frame(1), None)));
        a.lay.insert(ObjectId::from_u128(1), vec![(Frame(3), Some(cell(-5, 30))), (Frame(4), Some(cell(-5, 40)))]);
        a.scripts.push((cell(-5, 40), [1; 32], Span::new(Frame(1), None)));
        // A sun that a script turns.
        a.happened.push((cell(9, 0), Frame(5), Hash([1; 32])));
        b.scripts.push((cell(9, 0), [1; 32], Span::new(Frame(1), None)));
        let cells: BTreeSet<CellKey> =
            [0, 1, 10, 20, 30, 40].map(|x| cell(-5, x)).into_iter().chain([cell(9, 0)]).collect();
        let found = hang_together(&cells, [&a, &b], 3.0);
        let sets = [vec![cell(-5, 0), cell(-5, 1)], vec![cell(-5, 10), cell(-5, 20)], vec![cell(-5, 30), cell(-5, 40)]];
        let want: Vec<BTreeSet<CellKey>> =
            sets.into_iter().chain([vec![cell(9, 0)]]).map(|s| s.into_iter().collect()).collect();
        assert_eq!(found, want);
        assert_eq!(found, hang_together(&cells, [&b, &a], 3.0), "on both machines alike");
        assert_eq!(found.iter().map(|s| with_scripts(s, [&a, &b])).collect::<Vec<_>>(), [false, false, true, true]);
    }
}
