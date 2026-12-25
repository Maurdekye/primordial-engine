//! Where the objects with a component are, for `pe.query_near` (logic.md 3.4): a search looks at what is near its centre,
//! not at the world.
//!
//! - **What it holds:** each object's world position, in cells of the sizes that were searched for: the smallest at least
//!   the search's radius, so a search looks in 27 cells.
//! - **How it follows the world:** by comparing the rows it was made from with those of the store that asks
//!   ([`pe_sim::KeptRows`]). So it is right for any state: a rollback, a restore, a copy on another thread. Only the
//!   objects that a changed row can have moved are placed again.
//! - **What is off isn't there** (3.2a) unless the search includes it: neither in the cells nor when each search looks at every
//!   object, so nobody pays for it. Searches that include it have cells of their own. What is under a folder is there for all.
//! - **It decides nothing.** What a search finds, and what it costs its script, follow from the objects in those cells
//!   alone: the same on every machine, whatever this holds and however large the world is.
//! - **A few objects are compared at the first search of each step,** going round ([`Near::compare`]), in released games too:
//!   a self-check that steps the world again searches the same cells. At the first difference they are given up for good,
//!   and each search looks at every object.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};

use std::sync::Arc;

use pe_core::{ObjectId, Pos, coords::CHUNK};
use pe_sim::{ComponentId, KeptRows, Node, SimStore};
use pe_world::components::ids;
use pe_world::switch::off_in;

use super::away::{Out, View, between, listed_off};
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

/// What a search is for: a component, and whether what is off counts too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Sought {
    pub(super) component: ComponentId,
    pub(super) disabled: bool,
}

/// The objects one kind of search looks among.
#[derive(Default)]
struct Points {
    /// The tag that it goes with, if it is a script's.
    tag: Option<ComponentId>,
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
    /// What was out of play then.
    out: Arc<Out>,
    of: BTreeMap<Sought, Points>,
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

/// Where object `id` is for a search for `what`, which goes with `tag`: nowhere without that component. Nor, unless what is
/// off counts, if `off` says that the object is off, or if the component is by itself.
fn shown(
    store: &SimStore,
    id: ObjectId,
    what: Sought,
    tag: Option<ComponentId>,
    off: impl FnOnce(ObjectId) -> bool,
) -> Option<Pos> {
    let c = what.component;
    store.get_raw(c, id).filter(|_| what.disabled || !off(id) && !listed_off(store, id, c, tag))?;
    store.world_transform(id).map(|w| w.pos)
}

/// Whether `id` is off by `out`; [`off_in`] says so by the rows.
fn off(out: &Out) -> impl Fn(ObjectId) -> bool + Copy + '_ {
    |id| out.get(&id).is_some_and(|s| s.off)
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

    /// Brings it to `store`'s state, in which `out` are out of play. Whether anything changed.
    fn follow(&mut self, store: &SimStore, out: &Arc<Out>) -> bool {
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
        // What went off or came on, and what may have listed something as off or no longer does.
        moved.extend(between(&self.out, out));
        moved.extend(store.changed_rows(kept, ids::ACTIVE));
        let mut changed = !moved.is_empty() || !Arc::ptr_eq(&self.out, out);
        for (&what, points) in &mut self.of {
            let c = what.component;
            let own = if c == ComponentId::TRANSFORM { Vec::new() } else { store.changed_rows(kept, c) };
            changed |= !own.is_empty();
            for &id in moved.iter().chain(&own) {
                let now = shown(store, id, what, points.tag, off(out));
                self.placed += u64::from(now != points.at.get(&id).copied());
                points.put(id, now);
            }
        }
        changed
    }

    /// Compares the next few objects that a search for `what` looks among with the world, going round, once in a step: some of
    /// the world's, that they are here where they are there and in their cells, and some of those here, that they are in the
    /// world.
    fn compare(&mut self, store: &SimStore, what: Sought) {
        let Some(points) = self.of.get_mut(&what).filter(|p| p.compared.0 != self.clock) else { return };
        let component = what.component;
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
            // By the rows, not by the list of what is out of play: that may be what is wrong.
            let now = shown(store, id, what, points.tag, |id| off_in(store, id));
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

    /// Every object with `what` within `radius` metres of `centre`, but `but`, with its distance squared and its offset from
    /// there. The script pays for each object in the cells looked in.
    pub(super) fn search(
        &mut self,
        store: &SimStore,
        view: &View,
        what: Sought,
        (centre, but): (Pos, ObjectId),
        radius: f32,
        fuel: &mut i64,
    ) -> Result<Vec<(f64, ObjectId, [f64; 3])>, Fault> {
        let (component, size) = (table(what.component), size_for(radius));
        let what = Sought { component, ..what };
        let tag = view.tags.get(&component).copied();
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
        let keep = self.follow(store, &view.out) || self.kept_in != self.clock || !self.of.contains_key(&what);
        self.compare(store, what);
        if self.given_up {
            for (id, _) in store.rows(component) {
                let Some(p) = shown(store, id, what, tag, |id| off_in(store, id)) else { continue };
                if cell(p, width).iter().zip(mid).all(|(c, m)| (c - m).abs() <= 1) {
                    look(id, p, fuel)?;
                }
            }
            return Ok(hits);
        }
        let points = self.of.entry(what).or_insert_with(|| {
            let placed = |(id, _)| Some((id, shown(store, id, what, tag, off(&view.out))?));
            let at: BTreeMap<ObjectId, Pos> = store.rows(component).filter_map(placed).collect();
            self.placed += at.len() as u64;
            Points { tag, at, ..Points::default() }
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
            let mut tables: Vec<ComponentId> = self.of.keys().map(|w| w.component).collect();
            tables.extend([ComponentId::TRANSFORM, ComponentId::NODE, ids::ACTIVE]);
            self.out = Arc::clone(&view.out);
            (self.kept, self.kept_in) = (Some(store.keep_columns(&tables)), self.clock);
        }
        paid.map(|()| hits)
    }
}

#[cfg(test)]
#[path = "near_tests.rs"]
mod tests;
