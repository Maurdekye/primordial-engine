//! How many collision shapes lie in each cell (world-model.md 7.1), for a domain where the shape limit goes by cell: no
//! machine that holds a part of a world knows how many there are in all of it.
//!
//! It follows the world by comparing, as [`crate::places`] does, so it is right for any copy of it, whatever led there, and
//! costs what changed. Nobody asks as long as all that is here is within one cell's limit. It is no state.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use pe_core::ObjectId;
use pe_core::coords::CellKey;
use pe_sim::KeptRows;

use crate::components::ids;
use crate::places::Places;
use crate::world::World;

/// Where the limits on what the world holds are counted.
#[derive(Clone, Debug, Default)]
pub(crate) struct ShapesByCell(Arc<Mutex<Counts>>);

#[derive(Debug, Default)]
struct Counts {
    /// The state it stands for.
    kept: Option<(KeptRows, Places)>,
    /// The thing each object with a shape is a part of; `None` for one without a place.
    of: HashMap<ObjectId, Option<ObjectId>>,
    /// Where each thing with shapes lies, and how many it has.
    things: HashMap<Option<ObjectId>, (Option<CellKey>, usize)>,
    cells: HashMap<Option<CellKey>, usize>,
}

impl Counts {
    fn follow(&mut self, w: &World) {
        let (s, places) = (w.store(), w.places());
        let (again, moved): (BTreeSet<ObjectId>, Vec<ObjectId>) = match self.kept.take() {
            None => {
                *self = Counts::default();
                (s.rows(ids::COLLIDER).map(|r| r.0).collect(), Vec::new())
            }
            Some((rows, before)) => {
                let (homes, things) = places.differ(&before);
                let shaped = |x: &ObjectId| self.of.contains_key(x) || s.get_raw(ids::COLLIDER, *x).is_some();
                let mut again = BTreeSet::from_iter(s.changed_rows(&rows, ids::COLLIDER));
                again.extend(homes.into_iter().filter(shaped));
                (again, things)
            }
        };
        // What moved first, so that every thing is in the cell it is in now when its parts are counted.
        for t in moved {
            let Some((cell, n)) = self.things.get_mut(&Some(t)) else { continue };
            let now = places.thing(t).map(|t| t.cell);
            if now != *cell {
                let n = *n;
                let from = std::mem::replace(cell, now);
                self.count(from, -(n as isize));
                self.count(now, n as isize);
            }
        }
        for x in again {
            if let Some(thing) = self.of.remove(&x) {
                self.part(thing, None, -1);
            }
            if s.get_raw(ids::COLLIDER, x).is_some() {
                let thing = places.home(x).and_then(|h| h.thing);
                self.of.insert(x, thing);
                self.part(thing, thing.and_then(|t| places.thing(t)).map(|t| t.cell), 1);
            }
        }
        self.kept = Some((s.keep_columns(&[ids::COLLIDER]), places));
    }

    /// `thing`, which lies in `cell` if it isn't known yet, has `by` more shapes.
    fn part(&mut self, thing: Option<ObjectId>, cell: Option<CellKey>, by: isize) {
        let (cell, n) = self.things.entry(thing).or_insert((cell, 0));
        *n = n.checked_add_signed(by).expect("no more taken out than there were");
        let (cell, left) = (*cell, *n);
        if left == 0 {
            self.things.remove(&thing);
        }
        self.count(cell, by);
    }

    fn count(&mut self, cell: Option<CellKey>, by: isize) {
        let n = self.cells.entry(cell).or_insert(0);
        *n = n.checked_add_signed(by).expect("no more taken out than there were");
        if *n == 0 {
            self.cells.remove(&cell);
        }
    }
}

impl World {
    /// Whether the limits on what the world holds are each cell's: the shape limit, and what scripts may do and make
    /// (logic.md 4.4, 4.5). In a domain with a range, whose machines hold only parts of it. That is in the state, so all of them
    /// agree on it.
    pub fn limits_by_cell(&self) -> bool {
        self.has_ranges()
    }

    /// How many shapes lie in `cell`; `None`: without a place.
    pub fn shapes_in(&self, cell: Option<CellKey>) -> usize {
        self.store.unrecorded(|| {
            let mut counts = self.shapes.0.lock().unwrap_or_else(|e| e.into_inner());
            counts.follow(self);
            counts.cells.get(&cell).copied().unwrap_or(0)
        })
    }

    /// Whether the edit that led from `before` to this state leaves a cell in which it adds a shape with more than `max`, and
    /// more than it had: how many the fullest of them had, and how many it has now. `wrote` are the objects it may have given one.
    pub(crate) fn overfull_cell(
        &self,
        before: &World,
        wrote: impl IntoIterator<Item = ObjectId>,
        max: usize,
    ) -> Option<(usize, usize)> {
        let new = |x: &ObjectId| self.store.get_raw(ids::COLLIDER, *x).is_some();
        let had = |x: &ObjectId| before.store.get_raw(ids::COLLIDER, *x).is_some();
        self.store.unrecorded(|| {
            before.store.unrecorded(|| {
                let places = self.places();
                let cells: BTreeSet<Option<CellKey>> =
                    wrote.into_iter().filter(|x| new(x) && !had(x)).map(|x| places.cell(x)).collect();
                let full = cells.into_iter().map(|c| (c, self.shapes_in(c))).filter(|&(_, now)| now > max);
                let full = full.map(|(c, now)| (before.shapes_in(c), now)).filter(|&(had, now)| now > had);
                full.max_by_key(|&(_, now)| now)
            })
        })
    }
}

/// What a logic stage needs to count by cell: the world as the stage began.
#[derive(Clone, Debug)]
pub struct StageCells {
    world: Arc<World>,
    places: Arc<OnceLock<Places>>,
}

impl StageCells {
    pub(crate) fn of(w: &World) -> Option<StageCells> {
        w.limits_by_cell().then(|| StageCells { world: Arc::new(w.clone()), places: Arc::default() })
    }

    /// The cell `object` lay in as the stage began; `None` without a place.
    pub fn cell(&self, object: ObjectId) -> Option<CellKey> {
        self.places.get_or_init(|| self.world.store.unrecorded(|| self.world.places())).cell(object)
    }

    /// How many shapes it had.
    pub fn shapes(&self, cell: Option<CellKey>) -> usize {
        self.world.shapes_in(cell)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Collider, shape_kind};
    use crate::{BlobStore, GENESIS};
    use pe_core::MemberKey;
    use pe_core::coords::{Offset, Pos};
    use pe_sim::Transform;

    /// The counts by going over everything.
    fn anew(w: &World) -> HashMap<Option<CellKey>, usize> {
        let places = Places::new(w);
        let mut out = HashMap::new();
        for (x, _) in w.store().rows(ids::COLLIDER) {
            *out.entry(places.cell(x)).or_insert(0) += 1;
        }
        out
    }

    /// Random worlds that change in every way a shape can come to another cell or go, each looked at after some steps, and
    /// older copies in between: always what going over all shapes gives. Red: a thing that moves leaves its shapes behind.
    #[test]
    fn the_counts_follow_any_change() {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut dice = move |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) % n
        };
        let at = |k: u64| Transform::at(Pos::ORIGIN.checked_add(Offset([k as f64 * 20.0, 0.0, 0.0])).expect("near"));
        let ball = |r: f32| Collider { kind: shape_kind::SPHERE, size: [r, 0.0, 0.0], ..Collider::default() };
        let (me, id) = (MemberKey([1; 32]), |k: u64| ObjectId::from_u128(k as u128 + 1));
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        let mut old = w.clone();
        for step in 0..600 {
            let k = id(dice(40));
            if !w.store().exists(k) {
                w.create(k, None, me, GENESIS).unwrap();
                w.store.insert(k, at(dice(12))).unwrap();
            }
            match dice(7) {
                0 | 1 => w.store.insert(k, ball([0.1, 1.0, 30.0][dice(3) as usize])).unwrap(),
                2 => drop(w.store.remove_raw(ids::COLLIDER, k)),
                3 => w.store.insert(k, at(dice(12))).unwrap(),
                4 => {
                    let p = Some(id(dice(40))).filter(|p| *p != k && w.store().exists(*p));
                    let _ = w.store.set_parent(k, p, None);
                }
                5 => drop(w.store.destroy(k)),
                _ => old = w.clone(),
            }
            let one = if dice(5) == 0 { &old } else { &w };
            if dice(3) == 0 {
                let all = anew(one);
                assert_eq!(all.values().sum::<usize>(), one.store().count(ids::COLLIDER));
                // The counts follow when they are asked, also where there is nothing any more.
                assert_eq!(one.shapes_in(None), all.get(&None).copied().unwrap_or(0), "step {step}");
                for (cell, n) in all {
                    assert_eq!(one.shapes_in(cell), n, "step {step}, {cell:?}");
                }
                let counts = one.shapes.0.lock().unwrap();
                assert_eq!(counts.cells.values().sum::<usize>(), one.store().count(ids::COLLIDER), "step {step}");
            }
        }
    }
}
