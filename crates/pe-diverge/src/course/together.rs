//! Which of the cells that both sides did something in hang together, by what the two noted alone: so every machine finds the same, whatever of
//! it is here and wherever its player is. For where one of two versions has to stay in all of a place, or a wall would come from
//! one and what leans on it from the other.

use std::collections::{BTreeMap, BTreeSet};

use pe_core::coords::cell_size;
use pe_seams::CellKey;
use pe_seams::noted::Noted;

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
        self.0.insert(c, top);
        top
    }

    /// The lowest one names the set.
    pub(super) fn join(&mut self, a: CellKey, b: CellKey) {
        let (a, b) = (self.top(a), self.top(b));
        self.0.insert(a.max(b), a.min(b));
    }

    /// Joins what lies next to each other of `busy`, within `strip` and as far as a thing reaches out of its cell.
    pub(super) fn join_near(&mut self, busy: &BTreeSet<CellKey>, strip: f64) {
        let mut levels: BTreeMap<i32, Vec<CellKey>> = BTreeMap::new();
        busy.iter().for_each(|c| levels.entry(c.level).or_default().push(*c));
        for c in busy {
            for (&level, there) in levels.range(c.level..) {
                let up = level - c.level;
                // How many cells of that level the strip reaches: one, but for cells smaller than it.
                let Some(edge) = cell_size(level) else { continue };
                let far = ((strip / edge + 1.0 / 8.0).ceil() as i128).clamp(1, 8);
                let at = c.c.map(|v| v >> up.min(127));
                // All there are, if that is less than all places around it.
                if there.len() < (2 * far + 1).pow(3) as usize {
                    let near = |k: &&CellKey| (0..3).all(|a| k.c[a].abs_diff(at[a]) <= far as u128);
                    there.iter().filter(near).for_each(|k| self.join(*c, *k));
                    continue;
                }
                for x in -far..=far {
                    for y in -far..=far {
                        for z in -far..=far {
                            let k = CellKey { level, c: [at[0] + x, at[1] + y, at[2] + z] };
                            if busy.contains(&k) {
                                self.join(*c, k);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// `cells` by what hangs together: what one group lay in, where one thing went, and what lies next to each other within `strip` and as far
/// as a thing reaches out of its cell. A cell in which nothing is noted but that somebody was there joins nothing: the largest
/// ones would bring everything together.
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

    /// Neighbours hang together, and what a group or a thing on its way connects, over cells that aren't among them too. A large cell in
    /// which nothing is noted brings nothing together. Red with that one counted.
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
        let cells: BTreeSet<CellKey> =
            [0, 1, 10, 20, 30, 40].map(|x| cell(-5, x)).into_iter().chain([cell(9, 0)]).collect();
        let found = hang_together(&cells, [&a, &b], 3.0);
        let sets = [vec![cell(-5, 0), cell(-5, 1)], vec![cell(-5, 10), cell(-5, 20)], vec![cell(-5, 30), cell(-5, 40)]];
        let want: Vec<BTreeSet<CellKey>> =
            sets.into_iter().chain([vec![cell(9, 0)]]).map(|s| s.into_iter().collect()).collect();
        assert_eq!(found, want);
        assert_eq!(found, hang_together(&cells, [&b, &a], 3.0), "on both machines alike");
        assert_eq!(found.iter().map(|s| with_scripts(s, [&a, &b])).collect::<Vec<_>>(), [false, false, true, false]);
    }
}
