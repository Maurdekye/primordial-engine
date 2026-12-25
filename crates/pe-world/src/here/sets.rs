//! The same entries set in many maps ([`Sets`]).
//!
//! A place that comes in is right in every state from its frame on, and a few hundred of those are kept. While somebody walks, no two of these have the same map, but nearly
//! all pieces of one ([`super::entries`]) are those of the others. With each entry looked for and set in each map by itself, a friend who came back held the game up for
//! up to half a second, and every map had pieces of its own afterwards.
//!
//! So what the entries make of a piece is worked out once, and all maps that share the piece share what became of it. That goes for a cell that has an entry already which says as
//! much of what is in it: mostly all of them, since a place that comes again has the same cells. The others are set one by one ([`Here::set`]).

use std::collections::BTreeSet;
use std::sync::Arc;

use pe_core::coords::CellKey;

use super::entries::Made;
use super::{Here, Known};

/// Entries to be set in one map after the other: in each as [`Here::set`] does it with one after the other.
#[derive(Debug, Default)]
pub struct Sets {
    all: Vec<(CellKey, Known)>,
    /// They are in order, and none says anything of another: so it doesn't matter which is set first.
    apart: bool,
    made: Made,
    /// The last map as it was, and as it is now.
    last: Option<(Here, Here)>,
}

impl Sets {
    pub fn new(cells: &[(CellKey, Known)]) -> Sets {
        let mut all = cells.to_vec();
        all.sort_by_key(|e| e.0);
        let whole: BTreeSet<CellKey> = all.iter().filter(|(_, k)| k.within).map(|(c, _)| *c).collect();
        let levels: BTreeSet<i32> = whole.iter().map(|c| c.level).collect();
        let around = |c: &CellKey, level: i32| CellKey { level, c: c.c.map(|x| x >> (level - c.level)) };
        let is_in_another = |c: &CellKey| levels.range(c.level + 1..).any(|level| whole.contains(&around(c, *level)));
        let apart = all.windows(2).all(|two| two[0].0 != two[1].0) && !all.iter().any(|(c, _)| is_in_another(c));
        if !apart {
            all = cells.to_vec();
        }
        Sets { all, apart, ..Sets::default() }
    }

    /// Sets them in `here`; not those of a level that is always here, nor anything in a whole world.
    pub fn set(&mut self, here: &mut Here) {
        let Some(from) = here.all_from() else { return };
        if let Some((_, is)) = self.last.as_ref().filter(|(was, _)| was.is_same(here)) {
            *here = is.clone();
            return;
        }
        let was = here.clone();
        if self.apart {
            self.set_apart(here, from);
        } else {
            self.all.iter().filter(|(c, _)| c.level < from).for_each(|&(c, known)| here.set(c, known));
        }
        self.last = Some((was, here.clone()));
    }

    fn set_apart(&mut self, here: &mut Here, from: i32) {
        let Some(map) = &mut here.0 else { return };
        let all = &self.all[..self.all.partition_point(|(c, _)| c.level < from)];
        let (mut cells, mut left) = (map.cells.clone(), Vec::new());
        let is_other = cells.say(all, &mut self.made, &mut left);
        if !is_other && left.is_empty() {
            return;
        }
        let map = Arc::make_mut(map);
        map.cells = cells;
        map.counted.forget();
        left.into_iter().map(|n| all[n]).for_each(|(c, known)| map.change(c, Some(known), known.within));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::here::{CellState, lies_in};
    use pe_seams::Frame;

    const TOP: i32 = -5;
    const LOW: i32 = -8;

    fn numbers(mut seed: u64) -> impl FnMut(u64) -> u64 {
        move |n| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        }
    }

    fn known(since: u64, within: bool) -> Known {
        Known { state: CellState::Whole { since: Frame(since) }, within }
    }

    /// Any cell of a few in the space of two of the largest along each axis.
    fn any(next: &mut impl FnMut(u64) -> u64) -> CellKey {
        let level = LOW + next(4) as i32;
        CellKey { level, c: std::array::from_fn(|_| i128::from(next(2 << (TOP - level)))) }
    }

    fn one_by_one(here: &Here, cells: &[(CellKey, Known)]) -> Here {
        let mut here = here.clone();
        cells.iter().filter(|(c, _)| c.level <= TOP).for_each(|&(c, k)| here.set(c, k));
        here
    }

    /// Every map says of every cell what it does with them set one by one, whatever it had, in whatever order they come, and also where one stands for all in it that is
    /// named as well, one is named twice, or one is always here. The maps from before stay as they were. Red with one that lies in another taken for one apart, and with an entry
    /// replaced that says less of what is in it.
    #[test]
    fn many_maps_say_what_each_would_by_itself() {
        let every: Vec<CellKey> = (LOW..=TOP)
            .flat_map(|level| {
                let n = 2i128 << (TOP - level);
                (0..n * n * n).map(move |i| CellKey { level, c: [i / (n * n), i / n % n, i % n] })
            })
            .collect();
        let says = |h: &Here| every.iter().map(|c| h.known(c).map(|k| k.state)).collect::<Vec<_>>();
        let (mut apart, mut not) = (0, 0);
        for seed in 1..=60 {
            let mut next = numbers(seed);
            let mut here = Here::only_from(TOP + 1);
            if seed % 3 == 0 {
                here = here.with_beyond([0; 3], [1; 3], Frame(3));
            }
            let mut maps = Vec::new();
            for n in 0..40u64 {
                let (c, within) = (any(&mut next), next(3) == 0);
                match next(8) {
                    0 => here.forget(c, within),
                    _ => here.set(c, known(n, within)),
                }
                maps.push(here.clone());
                // Some states share one map.
                maps.extend((next(3) == 0).then(|| here.clone()));
            }
            let mut cells: Vec<(CellKey, Known)> = Vec::new();
            for _ in 0..1 + next(24) {
                // Mostly one that has an entry in the last map.
                let had: Vec<_> = here.entries().collect();
                let (c, k) = match next(4) {
                    0 => (any(&mut next), known(100, next(4) == 0)),
                    _ if had.is_empty() => continue,
                    _ => {
                        let (c, k) = had[next(had.len() as u64) as usize];
                        (c, known(100 + next(2), k.within))
                    }
                };
                // In every other round they don't lie in each other.
                let meets = |(d, l): &(CellKey, Known)| {
                    c == *d
                        || l.within && c.level < d.level && lies_in(&c, d)
                        || k.within && d.level < c.level && lies_in(d, &c)
                };
                if seed % 2 == 0 || !cells.iter().any(meets) {
                    cells.push((c, k));
                }
            }
            if seed % 5 == 0 {
                cells.push((CellKey { level: TOP + 1, c: [0; 3] }, known(100, false)));
            }
            let mut sets = Sets::new(&cells);
            if sets.apart {
                apart += 1
            } else {
                not += 1
            }
            for (n, was) in maps.iter().enumerate() {
                let before = says(was);
                let mut is = was.clone();
                sets.set(&mut is);
                assert_eq!(says(&is), says(&one_by_one(was, &cells)), "seed {seed}, map {n}: {cells:?}");
                assert_eq!(says(was), before, "seed {seed}, map {n} from before");
            }
        }
        assert!(apart > 20 && not > 10, "both came up: {apart}, {not}");
        let mut whole = Here::default();
        Sets::new(&[(CellKey { level: TOP, c: [0; 3] }, known(1, true))]).set(&mut whole);
        assert!(whole.is_all());
    }

    /// A few hundred maps as somebody who walks leaves them, each with a few entries that are other than in the one before, and the entries of a place that comes again.
    fn walked(maps: u64) -> (Vec<Here>, Vec<(CellKey, Known)>) {
        let mut here = Here::only_from(TOP + 1);
        let side = |level: i32| 16i128 << (TOP - level);
        for level in [TOP, TOP - 1] {
            let n = side(level);
            for i in 0..n * n * 2 {
                here.set(CellKey { level, c: [i / (n * 2), i / 2 % n, i % 2] }, known(1, level < TOP));
            }
        }
        let mut next = numbers(7);
        let mut out = Vec::new();
        for f in 0..maps {
            for _ in 0..3 {
                let n = side(TOP - 1) as u64;
                let c = CellKey { level: TOP - 1, c: [i128::from(next(n)), i128::from(next(n)), i128::from(next(2))] };
                here.set(c, known(2 + f, true));
            }
            out.push(here.clone());
        }
        let place = |c: &CellKey| (0..2).all(|a| c.c[a] >> (TOP - c.level) < 10);
        let cells = here.entries().filter(|(c, _)| place(c)).map(|(c, k)| (c, known(1_000, k.within))).collect();
        (out, cells)
    }

    /// What the maps shared they share afterwards: 300 of them have less that is their own than ten whole ones. Red with every piece worked out for each map.
    #[test]
    fn what_maps_shared_they_still_share() {
        let (maps, cells) = walked(300);
        assert!(cells.len() > 500, "{}", cells.len());
        let own = |maps: &[Here]| -> usize {
            let of = |h: &Here| h.0.as_ref().expect("a part").cells.clone();
            maps.windows(2).map(|two| of(&two[1]).own_bytes(&of(&two[0]))).sum()
        };
        let whole = maps[0].entries().count() * size_of::<(CellKey, Known)>();
        let mut sets = Sets::new(&cells);
        let mut is = maps.clone();
        is.iter_mut().for_each(|h| sets.set(h));
        let alone: Vec<Here> = maps.iter().map(|h| one_by_one(h, &cells)).collect();
        assert!(is.iter().zip(&alone).all(|(a, b)| a == b));
        println!(
            "a map has {whole} bytes; 300 of them share all but {} before, {} after, {} one by one",
            own(&maps),
            own(&is),
            own(&alone)
        );
        assert!(own(&is) < 2 * own(&maps) && own(&is) * 4 < own(&alone));
    }

    #[test]
    #[ignore = "measures time"]
    fn what_it_costs_to_set_a_place_in_many_maps() {
        let (maps, cells) = walked(300);
        let ms = |f: &mut dyn FnMut(&mut Here)| {
            let mut is = maps.clone();
            let at = std::time::Instant::now();
            is.iter_mut().for_each(f);
            at.elapsed().as_secs_f64() * 1e3
        };
        for _ in 0..3 {
            let mut sets = Sets::new(&cells);
            let once = ms(&mut |h| sets.set(h));
            let each = ms(&mut |h| cells.iter().for_each(|&(c, k)| h.set(c, k)));
            println!(
                "SETS {} entries in {} maps of {}: {once:.1} ms, one by one {each:.1} ms",
                cells.len(),
                maps.len(),
                maps[0].entries().count()
            );
        }
    }
}
