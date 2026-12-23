//! Where the objects with a component are, for `pe.query_near` (logic.md 3.4): a search looks at what is near its centre,
//! not at the world.
//!
//! - **What it holds:** each object's world position, in cells of the sizes that were searched for: the smallest at least
//!   the search's radius, so a search looks in 27 cells.
//! - **How it follows the world:** by comparing the rows it was made from with those of the store that asks
//!   ([`pe_sim::KeptRows`]). So it is right for any state: a rollback, a restore, a copy on another thread. Only the
//!   objects that a changed row can have moved are placed again.
//! - **It decides nothing.** What a search finds, and what it costs its script, follow from the objects in those cells
//!   alone: the same on every machine, whatever this holds and however large the world is.
//! - **A few objects are compared at the first search of each step,** going round ([`Near::compare`]), in released games too:
//!   a self-check that steps the world again searches the same cells. At the first difference they are given up for good,
//!   and each search looks at every object.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};

use pe_core::{ObjectId, Pos, coords::CHUNK};
use pe_sim::{ComponentId, KeptRows, Node, SimStore};

use super::work;
use crate::pose;
use crate::runtime::{Fault, charge};

/// The radius limit in metres for both script stages, and the largest cells' width.
pub(super) const RADIUS: f32 = 64.0;
/// The smallest cells' width, metres.
const SMALLEST: f64 = 0.25;
/// How many frames a component, or a size of cells, that no search asks for is still followed: 5 minutes. Following costs
/// what moves, and making it anew goes over every object that has the component.
const UNUSED: u64 = 18_000;

/// The objects compared at a component's first search in a step.
const COMPARED: usize = 4;

type Cell = [i128; 3];

/// Cells of one width, each object under its own.
#[derive(Default)]
struct Cells {
    at: BTreeMap<(Cell, ObjectId), Pos>,
    /// The frame of the last search.
    used: u64,
}

/// The objects with one component.
#[derive(Default)]
struct Points {
    at: BTreeMap<ObjectId, Pos>,
    /// By the power of two their width is.
    sizes: BTreeMap<i32, Cells>,
    /// The frame begun in which objects were last compared, and the last ones: of the world's, and of these.
    compared: (u64, ObjectId, ObjectId),
}

#[derive(Default)]
pub(super) struct Near {
    /// The rows all of it stands for, and the frame begun in which they were kept.
    kept: Option<KeptRows>,
    kept_in: u64,
    of: BTreeMap<ComponentId, Points>,
    /// Frames begun.
    clock: u64,
    /// How many objects were placed since it was made: what following the world cost.
    placed: u64,
    /// The objects compared, and the differences found, since [`Near::counts`].
    counts: (u64, u32),
    /// A difference was found once.
    given_up: bool,
}

/// The size of cells for a search of `radius`: the least power of two of metres, at least [`SMALLEST`], that is no less.
fn size_for(radius: f32) -> i32 {
    let mut size = SMALLEST.log2() as i32;
    while f64::from(size).exp2() < f64::from(radius) {
        size += 1;
    }
    size
}

/// The cell of `pos` among those `width` metres wide, a power of two up to a chunk's.
fn cell(pos: Pos, width: f64) -> Cell {
    let chunk = pos.chunk_index();
    let local = (pos - Pos::at_chunk(chunk).expect("a valid position's chunk is valid")).0;
    // Exact: a division by a power of two.
    std::array::from_fn(|a| i128::from(chunk[a]) * (CHUNK / width) as i128 + (local[a] / width) as i128)
}

impl Points {
    fn put(&mut self, id: ObjectId, now: Option<Pos>) {
        let was = match now {
            Some(p) => self.at.insert(id, p),
            None => self.at.remove(&id),
        };
        if was == now {
            return;
        }
        for (&size, cells) in &mut self.sizes {
            let width = f64::from(size).exp2();
            if let Some(p) = was {
                cells.at.remove(&(cell(p, width), id));
            }
            if let Some(p) = now {
                cells.at.insert((cell(p, width), id), p);
            }
        }
    }
}

/// The table whose rows say which objects have `component`: a pose is every placed object's.
fn table(component: ComponentId) -> ComponentId {
    if component == pose::ID { ComponentId::TRANSFORM } else { component }
}

impl Near {
    /// A frame begins: what no search has asked for in a while is dropped.
    pub(super) fn frame(&mut self) {
        self.clock += 1;
        let clock = self.clock;
        for points in self.of.values_mut() {
            points.sizes.retain(|_, c| clock - c.used < UNUSED);
        }
        self.of.retain(|_, p| !p.sizes.is_empty());
        if self.of.is_empty() {
            self.kept = None;
        }
    }

    /// Brings it to `store`'s state. Whether anything changed.
    fn follow(&mut self, store: &SimStore) -> bool {
        let Some(kept) = &self.kept else { return true };
        let mut moved: BTreeSet<ObjectId> = BTreeSet::new();
        let mut tops = store.changed_rows(kept, ComponentId::TRANSFORM);
        // An edit below a parent writes its links too: of a `Node` row only the parent counts.
        let up = |n: Option<&Node>| n.map(|n| n.parent);
        tops.extend(
            (store.changed_rows(kept, ComponentId::NODE).into_iter())
                .filter(|&x| up(kept.get::<Node>(x)) != up(store.get::<Node>(x))),
        );
        // What hangs below it moves with it.
        while let Some(x) = tops.pop() {
            if moved.insert(x) {
                tops.extend(store.children(x));
            }
        }
        let mut changed = !moved.is_empty();
        for (&c, points) in &mut self.of {
            let own = if c == ComponentId::TRANSFORM { Vec::new() } else { store.changed_rows(kept, c) };
            changed |= !own.is_empty();
            for &id in moved.iter().chain(&own) {
                let now = store.get_raw(c, id).and_then(|_| store.world_transform(id)).map(|w| w.pos);
                self.placed += u64::from(now != points.at.get(&id).copied());
                points.put(id, now);
            }
        }
        changed
    }

    /// Compares the next few objects with `component` with the world, going round, once in a step: some of the world's, that
    /// they are here where they are there and in their cells, and some of those here, that they are in the world.
    fn compare(&mut self, store: &SimStore, component: ComponentId) {
        let Some(points) = self.of.get_mut(&component).filter(|p| p.compared.0 != self.clock) else { return };
        let (_, theirs, ours) = points.compared;
        let mut on = store.rows(component);
        if on.seek(theirs).is_some() {
            on.next();
        }
        let there: Vec<ObjectId> = on.chain(store.rows(component)).take(COMPARED).map(|r| r.0).collect();
        let on = points.at.range((Excluded(ours), Unbounded)).chain(&points.at);
        let here: Vec<ObjectId> = on.take(COMPARED).map(|p| *p.0).collect();
        let last = |ids: &[ObjectId]| ids.last().copied().unwrap_or(ObjectId::NONE);
        points.compared = (self.clock, last(&there), last(&here));
        self.counts.0 += there.len().min(store.rows(component).left()) as u64;
        let right = there.iter().chain(&here).all(|&id| {
            let now = store.get_raw(component, id).and_then(|_| store.world_transform(id)).map(|w| w.pos);
            let placed = |p: Pos| {
                let mut sizes = points.sizes.iter();
                sizes.all(|(&size, c)| c.at.get(&(cell(p, f64::from(size).exp2()), id)) == Some(&p))
            };
            points.at.get(&id).copied() == now && now.is_none_or(placed)
        });
        // Each object in its own cell and as many in the cells as there are: none is left over in another.
        let whole = points.sizes.values().all(|c| c.at.len() == points.at.len());
        if !(right && whole) {
            self.counts.1 += 1;
            (self.given_up, self.kept) = (true, None);
            self.of.clear();
        }
    }

    /// The objects compared and the differences found since the last call.
    pub(super) fn counts(&mut self) -> (u64, u32) {
        std::mem::take(&mut self.counts)
    }

    /// Every object with `component` within `radius` metres of `centre`, but `but`, with its distance squared and its
    /// offset from there. The script pays for each object in the cells looked in.
    pub(super) fn search(
        &mut self,
        store: &SimStore,
        component: ComponentId,
        (centre, but): (Pos, ObjectId),
        radius: f32,
        fuel: &mut i64,
    ) -> Result<Vec<(f64, ObjectId, [f64; 3])>, Fault> {
        let (component, size) = (table(component), size_for(radius));
        let width = f64::from(size).exp2();
        let mid = cell(centre, width);
        let within = f64::from(radius) * f64::from(radius);
        let mut hits = Vec::new();
        let mut look = |id: ObjectId, p: Pos, fuel: &mut i64| {
            charge(fuel, work::NEAR_LOOKED, "query_near candidates")?;
            let d = (p - centre).0;
            let far = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
            if id != but && far <= within {
                hits.push((far, id, d));
            }
            Ok::<(), Fault>(())
        };
        // Once a frame in any case, so that rows written as they were aren't compared again at each search.
        let keep = self.follow(store) || self.kept_in != self.clock || !self.of.contains_key(&component);
        self.compare(store, component);
        if self.given_up {
            for (id, _) in store.rows(component) {
                let Some(p) = store.world_transform(id).map(|w| w.pos) else { continue };
                if cell(p, width).iter().zip(mid).all(|(c, m)| (c - m).abs() <= 1) {
                    look(id, p, fuel)?;
                }
            }
            return Ok(hits);
        }
        let points = self.of.entry(component).or_insert_with(|| {
            let placed = |(id, _)| Some((id, store.world_transform(id)?.pos));
            let at: BTreeMap<ObjectId, Pos> = store.rows(component).filter_map(placed).collect();
            self.placed += at.len() as u64;
            Points { at, ..Points::default() }
        });
        let cells = points.sizes.entry(size).or_insert_with(|| {
            let at = points.at.iter().map(|(&id, &p)| ((cell(p, width), id), p)).collect();
            Cells { at, used: 0 }
        });
        cells.used = self.clock;
        let mut paid = Ok(());
        'cells: for x in mid[0] - 1..=mid[0] + 1 {
            for y in mid[1] - 1..=mid[1] + 1 {
                let first = ([x, y, mid[2] - 1], ObjectId::NONE);
                let last = ([x, y, mid[2] + 1], ObjectId::from_u128(u128::MAX));
                for (&(_, id), &p) in cells.at.range(first..=last) {
                    paid = look(id, p, fuel);
                    if paid.is_err() {
                        break 'cells;
                    }
                }
            }
        }
        if keep {
            let mut tables: Vec<ComponentId> = self.of.keys().copied().collect();
            tables.extend([ComponentId::TRANSFORM, ComponentId::NODE]);
            (self.kept, self.kept_in) = (Some(store.keep_columns(&tables)), self.clock);
        }
        paid.map(|()| hits)
    }
}

#[cfg(test)]
#[path = "near_tests.rs"]
mod tests;
