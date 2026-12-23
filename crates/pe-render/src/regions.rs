//! Cells of the world and what lies in them (render.md 6, "The kept world"), so that what a view can't see is passed
//! over without being looked at.
//!
//! - **A thing's cell depends on its size:** 16 m cells for most, smaller ones for tiny things, larger ones for large
//!   things. So a cell's bounds are never much larger than the cell, and the f32 numbers relative to its middle are
//!   never coarse for the things in it.
//! - **Cells lie in cells twice as wide,** up to [`TOP`]; those under 16 m in cells up to 8 times as wide. A search
//!   leaves out a whole cell with all it holds.
//! - **A cell of 16 m or more can have a stand-in** (far.rs), drawn in place of all that lies in it, smaller cells
//!   included.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use pe_core::coords::{CHUNK, CHUNK_EXP, CellKey, MIN_LEVEL, ceil_log2, cell_size};
use pe_seams::Pos;

/// The level of the outermost cells, 8 km wide.
const TOP: i32 = 3;
/// The cells of ordinary things: 16 m.
const ORDINARY: i32 = 4 - CHUNK_EXP;
/// A thing's cell is at most this many times as wide as the thing, or ordinary.
const TINY: f64 = 64.0;

/// Which cell, and whether it is one of its own for things reaching further out of it than its bounds allow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Region {
    cell: CellKey,
    huge: bool,
}

/// The region of a thing at `pos` whose bounding sphere has this radius. Any radius is taken: one that is no number, or
/// has no end, is huge.
pub(crate) fn region_of(pos: Pos, radius: f64) -> Region {
    let size = 2.0 * radius;
    // Up to a whole chunk, 1,024 m: larger cells would only make the numbers in them coarser.
    let level = |size| ceil_log2(size).map_or(MIN_LEVEL, |l| (l - CHUNK_EXP).clamp(MIN_LEVEL, 0));
    let level = if size > 16.0 { level(size) } else { level(size * TINY).min(ORDINARY) };
    let level = if size.is_finite() { level } else { 0 };
    let cell = pos.cell(level).expect("a level within the supported ones");
    Region { cell, huge: size > CHUNK || size.is_nan() }
}

impl Region {
    fn half(&self) -> f64 {
        cell_size(self.cell.level).expect("a level within the supported ones") / 2.0
    }

    /// The cell's middle. `None` past the end of the supported range, which only a cell wider than a chunk can lie at.
    fn middle(&self) -> Option<Pos> {
        let (level, half) = (self.cell.level, self.half());
        let corner = if level >= 0 {
            self.cell.min_corner()?
        } else {
            let mut chunk = [0i64; 3];
            let mut within = [0f64; 3];
            for a in 0..3 {
                chunk[a] = i64::try_from(self.cell.c[a] >> -level).ok()?;
                within[a] = (self.cell.c[a] & ((1i128 << -level) - 1)) as f64 * 2.0 * half;
            }
            Pos::at_chunk(chunk).ok()?.checked_add(pe_seams::Offset(within)).ok()?
        };
        corner.checked_add(pe_seams::Offset([half; 3])).ok()
    }

    /// Whether the cell can have a stand-in. One for things that reach further than its bounds can't.
    fn wide(&self) -> bool {
        self.cell.level >= ORDINARY && !self.huge
    }

    /// The next larger cell around this one: one level up, or below 16 m the next that is a multiple of 3.
    fn around(&self) -> Option<Region> {
        let level = self.cell.level;
        let level = if level < ORDINARY { (level.div_euclid(3) + 1) * 3 } else { level + 1 };
        if self.huge || level > TOP {
            return None;
        }
        let up = level - self.cell.level;
        let r = Region { cell: CellKey { level, c: self.cell.c.map(|c| c >> up) }, huge: false };
        r.middle().map(|_| r)
    }
}

pub(crate) struct Node<T> {
    region: Region,
    pub middle: Pos,
    half: f64,
    around: Option<usize>,
    pub within: Vec<usize>,
    /// What lies in this very cell, and how far that reaches from where it is, at most.
    pub own: Option<(T, f64)>,
    pub far: Far,
}

impl<T> Node<T> {
    /// Half the width of a cube round everything that lies in the cell, smaller cells included.
    pub fn bounds(&self) -> f64 {
        // Those within are at most half as wide, and what lies in them reaches out by half of that at most.
        let within = if self.within.is_empty() { 0.0 } else { self.half * 1.5 };
        within.max(self.own.as_ref().map_or(0.0, |(_, reach)| self.half + reach))
    }

    pub fn wide(&self) -> bool {
        self.region.wide()
    }

    /// The step of the finest stand-in the cell can have, m.
    pub fn step(&self) -> f64 {
        2.0 * self.half / crate::far::STEPS
    }

    /// Whether nothing smaller than this cell can have a stand-in.
    pub fn smallest(&self) -> bool {
        self.region.cell.level <= ORDINARY
    }
}

/// What a cell knows of the parts of objects in it and in the cells within it.
#[derive(Default)]
pub(crate) struct Far {
    /// Those that have been at rest for a while, which a stand-in holds, and the others, which are drawn on their own.
    pub settled: u32,
    pub restless: u32,
    /// When a settled one last came or went.
    pub changed: Duration,
    /// Its number among all changes of all cells: another one is another content.
    pub change: u64,
    pub made: Option<Made>,
}

/// A cell's stand-in as it is.
pub(crate) struct Made {
    pub model: Arc<crate::far::StandIn>,
    /// Its corners on the card.
    pub corners: Option<wgpu::Buffer>,
    /// Whether the last picture drew it, and when one last did or it went into a larger one.
    pub drawn: Cell<bool>,
    pub used: Cell<Duration>,
}

/// Things by the region they lie in.
pub(crate) struct Regions<T> {
    changes: u64,
    /// A part was taken away that wasn't counted: a bug, found by `Resting::look_round`.
    pub wrong: bool,
    nodes: Vec<Option<Node<T>>>,
    free: Vec<usize>,
    at: HashMap<Region, usize>,
    outermost: Vec<usize>,
}

impl<T> Default for Regions<T> {
    fn default() -> Self {
        Regions {
            changes: 0,
            wrong: false,
            nodes: Vec::new(),
            free: Vec::new(),
            at: HashMap::new(),
            outermost: Vec::new(),
        }
    }
}

impl<T: Default> Regions<T> {
    /// What lies in `region`, made empty if nothing does, now with something in it of this radius. The index is the
    /// region's until [`Regions::emptied`].
    pub fn put(&mut self, region: Region, radius: f64) -> (usize, &mut T) {
        let i = self.node(region);
        let own = self.nodes[i].as_mut().expect("just found").own.get_or_insert_with(|| (T::default(), 0.0));
        // Not a number counts as endless.
        own.1 = if radius <= own.1 {
            own.1
        } else if radius.is_nan() {
            f64::INFINITY
        } else {
            radius
        };
        (i, &mut own.0)
    }

    fn node(&mut self, region: Region) -> usize {
        if let Some(i) = self.at.get(&region) {
            return *i;
        }
        let around = region.around().map(|r| self.node(r));
        let middle = region.middle().expect("a chunk's cells and those `around` gives have a middle");
        let node =
            Node { region, middle, half: region.half(), around, within: Vec::new(), own: None, far: Far::default() };
        let i = match self.free.pop() {
            Some(i) => {
                self.nodes[i] = Some(node);
                i
            }
            None => {
                self.nodes.push(Some(node));
                self.nodes.len() - 1
            }
        };
        self.at.insert(region, i);
        match around {
            Some(a) => self.nodes[a].as_mut().expect("just made").within.push(i),
            None => self.outermost.push(i),
        }
        i
    }

    /// Nothing lies in region `i` any more.
    pub fn emptied(&mut self, mut i: usize) {
        let Some(node) = self.nodes[i].as_mut() else { return };
        node.own = None;
        while let Some(node) = self.nodes[i].take_if(|n| n.own.is_none() && n.within.is_empty()) {
            self.at.remove(&node.region);
            self.free.push(i);
            let siblings = match node.around {
                Some(a) => &mut self.nodes[a].as_mut().expect("it holds this one").within,
                None => &mut self.outermost,
            };
            siblings.retain(|s| *s != i);
            let Some(a) = node.around else { return };
            i = a;
        }
    }
}

impl<T> Regions<T> {
    pub fn node_at(&self, i: usize) -> Option<&Node<T>> {
        self.nodes.get(i)?.as_ref()
    }

    pub fn node_at_mut(&mut self, i: usize) -> Option<&mut Node<T>> {
        self.nodes.get_mut(i)?.as_mut()
    }

    pub fn outermost(&self) -> &[usize] {
        &self.outermost
    }

    /// So many more settled and restless parts lie in region `i`, for it and all around it. If the settled ones change,
    /// none of them has a stand-in any more.
    pub fn count_parts(&mut self, i: usize, settled: i32, restless: i32, now: Duration) {
        self.changes += 1;
        let mut wrong = false;
        let mut add = |n: &mut u32, by| {
            let sum = n.checked_add_signed(by);
            wrong |= sum.is_none();
            *n = sum.unwrap_or(0);
        };
        let mut next = Some(i);
        while let Some(n) = next.and_then(|i| self.nodes[i].as_mut()) {
            add(&mut n.far.settled, settled);
            add(&mut n.far.restless, restless);
            if settled != 0 {
                (n.far.changed, n.far.change, n.far.made) = (now, self.changes, None);
            }
            next = n.around;
        }
        self.wrong |= wrong;
    }

    /// Region `i`'s stand-in, and those of all cells around it, are no longer right.
    pub fn forget(&mut self, i: usize, now: Duration) {
        self.changes += 1;
        let mut next = Some(i);
        while let Some(n) = next.and_then(|i| self.nodes[i].as_mut()) {
            (n.far.changed, n.far.change, n.far.made) = (now, self.changes, None);
            next = n.around;
        }
    }

    pub fn half(&self, i: usize) -> f64 {
        self.nodes[i].as_ref().expect("a region in use").half
    }

    pub fn get(&self, i: usize) -> Option<&T> {
        Some(&self.nodes.get(i)?.as_ref()?.own.as_ref()?.0)
    }

    pub fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        Some(&mut self.nodes.get_mut(i)?.as_mut()?.own.as_mut()?.0)
    }

    /// Region `i`'s middle: what the numbers in it are relative to.
    pub fn middle(&self, i: usize) -> Pos {
        self.nodes[i].as_ref().expect("a region in use").middle
    }

    /// Which region `i` is: an order for regions that doesn't depend on when they were made.
    pub fn region(&self, i: usize) -> Region {
        self.nodes[i].as_ref().expect("a region in use").region
    }

    /// Give `found` every region with something in it that may touch a space, with the middle of a cube holding all of
    /// that and half the cube's width. `touches`: whether such a cube touches the space, and it may say yes too often,
    /// never no.
    pub fn search(&self, mut touches: impl FnMut(Pos, f64) -> bool, mut found: impl FnMut(usize, Pos, f64)) {
        let mut open = self.outermost.clone();
        while let Some(i) = open.pop() {
            let n = self.nodes[i].as_ref().expect("a region in use");
            if let Some(half) = n.own.as_ref().map(|(_, reach)| n.half + reach)
                && touches(n.middle, half)
            {
                found(i, n.middle, half);
            }
            // As `Node::bounds`.
            if !n.within.is_empty() && touches(n.middle, n.half * 1.5) {
                open.extend_from_slice(&n.within);
            }
        }
    }

    /// How many regions there are, those that only hold others included.
    #[cfg(test)]
    pub fn count(&self) -> usize {
        self.at.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lights::testing::Rng;
    use crate::pose::offset_vec;
    use pe_seams::Offset;

    fn at(p: [f64; 3]) -> Pos {
        Pos::ORIGIN.checked_add(Offset(p)).unwrap()
    }

    /// Every thing that touches the space asked for is found, whatever its size and wherever it lies.
    #[test]
    fn a_search_finds_everything_that_touches() {
        let mut rng = Rng(7);
        let mut r = Regions::<Vec<(Pos, f64)>>::default();
        let mut all = Vec::new();
        for _ in 0..3_000 {
            let far = 10f64.powf(rng.within(0.0, 5.0));
            let p = at(rng.point(far).to_array());
            let radius = 10f64.powf(rng.within(-4.0, 4.0));
            r.put(region_of(p, radius), radius).1.push((p, radius));
            all.push((p, radius));
        }
        for _ in 0..200 {
            let far = 10f64.powf(rng.within(0.0, 5.0));
            let (middle, half) = (at(rng.point(far).to_array()), 10f64.powf(rng.within(-1.0, 4.0)));
            let touch = |p: Pos, h: f64| offset_vec(p - middle).abs().max_element() <= half + h;
            let (mut found, mut asked) = (Vec::new(), 0);
            r.search(
                |p, h| {
                    asked += 1;
                    touch(p, h)
                },
                |i, _, _| found.extend_from_slice(r.get(i).unwrap()),
            );
            for t in all.iter().filter(|t| touch(t.0, t.1)) {
                assert!(found.contains(t), "{t:?} touches {middle:?} {half}");
            }
            assert!(asked <= 2 * r.count());
        }
    }

    /// What lies out of the space asked for costs a search the outermost cells at most, not one step per thing.
    #[test]
    fn a_search_passes_over_what_is_elsewhere() {
        let asked = |n: usize| {
            let mut r = Regions::<u32>::default();
            r.put(region_of(at([1.0; 3]), 0.2), 0.2);
            for i in 0..n {
                let p = at([20_000.0 + (i % 100) as f64 * 9.0, 0.0, (i / 100) as f64 * 9.0]);
                *r.put(region_of(p, 0.2), 0.2).1 += 1;
            }
            let (mut asked, mut found) = (0, 0);
            r.search(
                |p, h| {
                    asked += 1;
                    offset_vec(p - at([0.0; 3])).abs().max_element() <= 50.0 + h
                },
                |_, _, _| found += 1,
            );
            assert_eq!(found, 1);
            asked
        };
        assert_eq!(asked(100), asked(10_000));
    }

    #[test]
    fn an_emptied_region_is_gone_with_those_that_only_held_it() {
        let mut r = Regions::<u32>::default();
        let (a, _) = r.put(region_of(at([1.0; 3]), 0.2), 0.2);
        let (b, _) = r.put(region_of(at([100.0; 3]), 0.2), 0.2);
        assert!(a != b && r.count() > 2);
        r.emptied(a);
        assert!(r.get(a).is_none() && r.get(b).is_some());
        r.emptied(b);
        assert_eq!((r.count(), r.outermost.len()), (0, 0));
    }

    /// A thing's cell suits its size, up to the ends of the world and past every size.
    #[test]
    fn every_size_and_place_has_a_region() {
        let width = |radius: f64| 2.0 * region_of(at([5.0; 3]), radius).half();
        assert_eq!((width(0.2), width(8.0), width(8.5), width(400.0)), (16.0, 16.0, 32.0, 1024.0));
        assert!(width(0.001) <= 0.128 * 2.0 && width(0.001) >= 0.128, "{}", width(0.001));
        let ends = [Pos::ORIGIN, Pos::at_chunk([i64::MAX; 3]).unwrap(), Pos::at_chunk([i64::MIN + 1; 3]).unwrap()];
        for p in ends {
            for radius in [0.0, 1e-300, 0.2, 5e3, f64::MAX, f64::INFINITY, f64::NAN, -1.0] {
                let mut r = Regions::<u32>::default();
                let (i, _) = r.put(region_of(p, radius), radius);
                let from = offset_vec(p - r.middle(i)).abs().max_element();
                assert!(from <= r.nodes[i].as_ref().unwrap().half, "{p:?} {radius}: {from}");
                let mut found = 0;
                r.search(|m, h| offset_vec(m - p).abs().max_element() <= h, |_, _, _| found += 1);
                assert_eq!(found, 1, "{p:?} {radius}");
                r.emptied(i);
                assert_eq!(r.count(), 0);
            }
        }
    }
}
