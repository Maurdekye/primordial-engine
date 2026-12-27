//! Many boxes, to find those that meet another one without going through all of them.

use std::collections::{BTreeMap, BTreeSet};

use super::notes::Area;

/// The edge of a cube of the grid, m, if nothing else is said.
const EDGE: f64 = 4.0;
/// A box in more cubes than this is kept apart, and compared with every one that is asked for.
const MOST: f64 = 64.0;

/// Boxes by where they lie, each named by its place in the order they came in.
#[derive(Clone, Debug)]
pub(super) struct Boxes {
    edge: f64,
    all: Vec<Area>,
    in_cube: BTreeMap<[i64; 3], Vec<usize>>,
    wide: Vec<usize>,
}

impl Default for Boxes {
    fn default() -> Boxes {
        Boxes::in_cubes_of(EDGE)
    }
}

/// The cubes of that edge that `area` reaches into, the lowest and the highest. `None` for too many of them, or a box that isn't one.
fn cubes(area: &Area, edge: f64) -> Option<([i64; 3], [i64; 3])> {
    let [lo, hi] = [area.lo, area.hi].map(|c| c.map(|v| (v / edge).floor()));
    let many: f64 = (0..3).map(|i| hi[i] - lo[i] + 1.0).product();
    // Not true either for what is no number.
    let one = (0..3).all(|i| area.lo[i] <= area.hi[i]) && many <= MOST;
    one.then(|| (lo.map(|v| v as i64), hi.map(|v| v as i64)))
}

fn each((lo, hi): ([i64; 3], [i64; 3])) -> impl Iterator<Item = [i64; 3]> {
    let of = move |x| (lo[1]..=hi[1]).flat_map(move |y| (lo[2]..=hi[2]).map(move |z| [x, y, z]));
    (lo[0]..=hi[0]).flat_map(of)
}

impl Boxes {
    pub fn of(all: impl IntoIterator<Item = Area>) -> Boxes {
        let mut out = Boxes::default();
        all.into_iter().for_each(|a| out.push(a));
        out
    }

    /// None yet, in a grid of such cubes: for boxes about as large as that.
    pub fn in_cubes_of(edge: f64) -> Boxes {
        Boxes { edge, all: Vec::new(), in_cube: BTreeMap::new(), wide: Vec::new() }
    }

    /// In the order they came in.
    pub fn all(&self) -> &[Area] {
        &self.all
    }

    /// One more, by the next number.
    pub fn push(&mut self, a: Area) {
        let i = self.all.len();
        match cubes(&a, self.edge) {
            Some(c) => each(c).for_each(|c| self.in_cube.entry(c).or_default().push(i)),
            None => self.wide.push(i),
        }
        self.all.push(a);
    }

    /// Those that meet `area`; touching counts ([`Area::meets`]).
    pub fn meeting(&self, area: &Area) -> BTreeSet<usize> {
        let meets = |i: &usize| self.all[*i].meets(area);
        match cubes(area, self.edge) {
            Some(c) => {
                let there = each(c).filter_map(|c| self.in_cube.get(&c)).flatten();
                there.chain(&self.wide).copied().filter(meets).collect()
            }
            None => (0..self.all.len()).filter(meets).collect(),
        }
    }

    /// Whether any of them meets `area`.
    pub fn any(&self, area: &Area) -> bool {
        let meets = |i: &usize| self.all[*i].meets(area);
        match cubes(area, self.edge) {
            Some(c) => self.wide.iter().any(meets) || each(c).filter_map(|c| self.in_cube.get(&c)).flatten().any(meets),
            None => self.all.iter().any(|a| a.meets(area)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers that look like chance, the same each time.
    fn numbers() -> impl FnMut(f64, f64) -> f64 {
        let mut at = 0x9e37_79b9_7f4a_7c15_u64;
        move |from, to| {
            at ^= at << 13;
            at ^= at >> 7;
            at ^= at << 17;
            from + (to - from) * (at >> 11) as f64 / (1_u64 << 53) as f64
        }
    }

    /// [R16] The same boxes are found as by going through all of them: small ones and ground as wide as the world, on both sides of
    /// the origin, on the edges of the cubes, and at the end of the space.
    #[test]
    fn the_boxes_that_meet_one_are_those_that_going_through_all_finds() {
        let mut n = numbers();
        let mut all: Vec<Area> = Vec::new();
        for i in 0..600 {
            let wide = if i % 50 == 0 { 900.0 } else { 3.0 };
            let lo = [n(-60.0, 60.0), n(-6.0, 6.0), n(-60.0, 60.0)];
            // Every third one begins and ends right on an edge.
            let lo = if i % 3 == 0 { lo.map(|v| (v / EDGE).round() * EDGE) } else { lo };
            let size = [n(0.0, wide), n(0.0, 2.0), n(0.0, wide)];
            let size = if i % 3 == 0 { size.map(|v| (v / EDGE).round() * EDGE) } else { size };
            all.push(Area { lo, hi: std::array::from_fn(|k| lo[k] + size[k]) });
        }
        let end = 1e30;
        all.push(Area { lo: [end, 0.0, 0.0], hi: [end, 1.0, 1.0] });
        all.push(Area { lo: [f64::NEG_INFINITY; 3], hi: [f64::INFINITY; 3] });
        all.push(Area { lo: [f64::NAN; 3], hi: [f64::NAN; 3] });

        let boxes = Boxes::of(all.iter().copied());
        let mut found = 0;
        for a in &all {
            let by_all: BTreeSet<usize> = (0..all.len()).filter(|&i| all[i].meets(a)).collect();
            assert_eq!(boxes.meeting(a), by_all, "{a:?}");
            assert_eq!(boxes.any(a), !by_all.is_empty(), "{a:?}");
            found += by_all.len();
        }
        assert!(found > 2 * all.len(), "hardly any of them meet: {found}");
        assert!(!boxes.wide.is_empty() && boxes.wide.len() < 40, "{}", boxes.wide.len());
        // Where nothing lies but the one without an end.
        let nowhere = Area { lo: [2000.0; 3], hi: [2001.0; 3] };
        assert_eq!(boxes.meeting(&nowhere).len(), 1);
        assert!(!Boxes::of(all[..600].iter().copied()).any(&nowhere));
    }
}
