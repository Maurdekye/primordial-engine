//! The canonical tree over a world's cells and their hashes (world-model.md 6.2): cubes within cubes, from the largest
//! down. A cell lies under every larger cell that contains it, so where no branch is, there's nothing in that cube on its
//! own level or any smaller one. Larger things that reach into it hang further up.
//!
//! Like a [`Trie`](crate::Trie), the shape follows from the cells alone, and trees share what they have in common:
//! [`Cubes::with`] makes the one after some changes from the one before, and hashes only the nodes above a change
//! (Isolation Invariance).

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::Arc;

use pe_core::commit::Hasher;
use pe_core::coords::{CHUNK, CellKey, MAX_LEVEL, MIN_LEVEL, Pos, cell_size};

use crate::ids::Hash;
use crate::statement::Lack;

/// The level of the one cube that holds all others. A cell can't lie on it: it's only where positive and negative cells
/// of the largest level meet, which no cell contains together.
pub const TOP_LEVEL: i32 = MAX_LEVEL + 1;

/// The cube that holds all others.
pub const EVERYTHING: CellKey = CellKey { level: TOP_LEVEL, c: [0; 3] };
const TOP: CellKey = EVERYTHING;

/// Whether `cube` is one: a cell of a level there is, within the largest ones, or the cube that holds everything.
pub fn is_cube(cube: &CellKey) -> bool {
    match cube.level {
        TOP_LEVEL => *cube == TOP,
        MIN_LEVEL..=MAX_LEVEL => cube.c.iter().all(|c| matches!(c >> (MAX_LEVEL - cube.level), -1 | 0)),
        _ => false,
    }
}

/// The cube of `level` that `cube` lies in, itself at its own level.
fn above(cube: &CellKey, level: i32) -> CellKey {
    match level {
        TOP_LEVEL => TOP,
        _ => CellKey { level, c: cube.c.map(|c| c >> (level - cube.level)) },
    }
}

/// Which of the eight cubes of `outer` holds `inner` (0 to 7: x, y, z, the lower half first), or `None` if none does:
/// `inner` is `outer` itself, lies elsewhere or is larger.
pub fn octant_of(outer: &CellKey, inner: &CellKey) -> Option<u8> {
    if inner.level >= outer.level || above(inner, outer.level) != *outer {
        return None;
    }
    let c = above(inner, outer.level - 1).c;
    Some((0..3).fold(0, |n, axis| n | (((c[axis] & 1) as u8) << axis)))
}

/// The cube in this octant of `outer`, or `None` if there's no such cube.
pub fn cube_at(outer: &CellKey, octant: u8) -> Option<CellKey> {
    if !is_cube(outer) || outer.level == MIN_LEVEL || octant >= 8 {
        return None;
    }
    let bit = |axis: usize| i128::from((octant >> axis) & 1);
    // Beneath the one that holds everything, the odd one is the one below zero.
    let c = |axis: usize| if outer.level == TOP_LEVEL { -bit(axis) } else { 2 * outer.c[axis] + bit(axis) };
    Some(CellKey { level: outer.level - 1, c: [c(0), c(1), c(2)] })
}

/// The smallest cube that holds both.
fn common(a: &CellKey, b: &CellKey) -> CellKey {
    let level = a.level.max(b.level);
    let (x, y) = (above(a, level), above(b, level));
    // How many levels further up the last axis on which they differ comes together.
    let up = (0..3).map(|axis| i128::BITS - (x.c[axis] ^ y.c[axis]).leading_zeros()).max().unwrap_or(0) as i32;
    if level == TOP_LEVEL || level + up > MAX_LEVEL { TOP } else { above(a, level + up) }
}

/// What lies near a place, by its size as well as its distance: each cube of which some point is, along every axis, at most
/// `metres` and `eighths` eighths of the cube's own edge away. A cube in one that isn't near isn't either, so whoever walks
/// down the tree leaves out whole branches.
///
/// A thing reaches at most an eighth of its cell's edge beyond the cell (world-model.md 3.5a). So with one eighth it is
/// everything that can reach to within `metres`; with sixteen and no metres, a thing's own cell and two more on each side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Near {
    pub at: Pos,
    pub metres: u32,
    pub eighths: u32,
}

/// Its place is never NaN.
impl Eq for Near {}

impl Near {
    /// As `eighths`: everything there is.
    pub const ALL: u32 = u32::MAX;

    pub fn has(&self, cube: &CellKey) -> bool {
        let (Some(edge), Some(here)) = (cell_size(cube.level), self.at.cell(cube.level)) else {
            // The one that holds everything; there's no other without a size.
            return cube.level == TOP_LEVEL;
        };
        if self.eighths == Near::ALL {
            return true;
        }
        let within = f64::from(self.metres) + edge / 8.0 * f64::from(self.eighths);
        // Where it is in its own cell of that level, exact but for what lies below a chunk's last bits.
        let chunk = self.at.chunk_index();
        let local = self.at - Pos::at_chunk(chunk).expect("its own");
        (0..3).all(|axis| {
            let inside = match cube.level {
                0.. => (i128::from(chunk[axis]) - (here.c[axis] << cube.level)) as f64 * CHUNK + local.0[axis],
                _ => local.0[axis] - (local.0[axis] / edge).floor() * edge,
            };
            let cells = cube.c[axis] - here.c[axis];
            let away = match cells {
                0 => 0.0,
                1.. => (cells - 1) as f64 * edge + (edge - inside),
                _ => (-cells - 1) as f64 * edge + inside,
            };
            away <= within
        })
    }
}

/// One node as it goes to another player: a cube, the hash of the cell it is, if it has one, and its present children by
/// octant ([`octant_of`]), in order. A child is the smallest cube with everything in that octant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CubeNode {
    pub cube: CellKey,
    pub cell: Option<Hash>,
    pub children: Vec<(u8, Hash)>,
}

impl CubeNode {
    /// `BLAKE3-derive("pe.cube") ‖ level i32 ‖ x, y, z i128 ‖ 1 and the cell's hash, or 0 ‖ the child mask u8 ‖ the
    /// present children's hashes, in octant order`. Integers are little-endian.
    ///
    /// `None` when the node is malformed, so a peer's bad node is a fault, never a panic: no such cube; children out of
    /// order or past the eighth, or beneath a cube of the smallest level; a cell on the level above the largest; and one the
    /// canonical tree doesn't have, with no cell and fewer than two children.
    pub fn hash(&self) -> Option<Hash> {
        let ordered = self.children.windows(2).all(|w| w[0].0 < w[1].0) && self.children.iter().all(|&(n, _)| n < 8);
        let placed = is_cube(&self.cube)
            && (self.children.is_empty() || self.cube.level > MIN_LEVEL)
            && (self.cell.is_none() || self.cube.level < TOP_LEVEL);
        if !ordered || !placed || (self.cell.is_none() && self.children.len() < 2) {
            return None;
        }
        let mut h = Hasher::new("pe.cube");
        h.write(&self.cube.level.to_le_bytes());
        for c in self.cube.c {
            h.write(&c.to_le_bytes());
        }
        match &self.cell {
            Some(cell) => h.write_u8(1).write_hash(cell),
            None => h.write_u8(0),
        };
        h.write_u8(self.children.iter().fold(0, |m, &(n, _)| m | (1 << n)));
        for (_, child) in &self.children {
            h.write_hash(child);
        }
        Some(h.finish())
    }

    /// Whether `child`, fetched as the one in octant `n`, is it: its hash is the one named here, and it lies where it has
    /// to. So a path down is never longer than there are levels, whoever sent it.
    pub fn takes(&self, n: u8, child: &CubeNode) -> bool {
        let named = self.children.iter().find(|(c, _)| *c == n).map(|(_, h)| *h);
        named.is_some() && child.hash() == named && octant_of(&self.cube, &child.cube) == Some(n)
    }
}

/// What a cell holds, as the tree sees it: by its hash alone.
pub trait Content: Clone {
    fn hash(&self) -> Hash;
}

impl Content for Hash {
    fn hash(&self) -> Hash {
        *self
    }
}

/// A node with everything below it, `C` what a cell holds. A world without cells has no node: `None`, whose hash is [`Cubes::root_hash`]'s.
#[derive(Debug)]
pub struct Cubes<C = Hash> {
    hash: Hash,
    cube: CellKey,
    cell: Option<C>,
    /// By octant, in order. At least two, or one beside a cell.
    children: Vec<(u8, Arc<Cubes<C>>)>,
}

thread_local! {
    static HASHED: Cell<u64> = const { Cell::new(0) };
}

/// How many of these nodes this thread has made so far, each hashed once, for tests that a change costs its own path alone.
#[doc(hidden)]
pub fn cubes_hashed() -> u64 {
    HASHED.with(Cell::get)
}

/// A cell with what it holds, or `None` where there's none (any more).
pub type CellChange<C = Hash> = (CellKey, Option<C>);

impl<C: Content> Cubes<C> {
    /// The tree of `cells`, in any order, none twice.
    pub fn new(cells: impl IntoIterator<Item = (CellKey, C)>) -> Option<Arc<Cubes<C>>> {
        Cubes::with(None, cells.into_iter().map(|(cell, hash)| (cell, Some(hash))).collect())
    }

    /// `old` with `changes` made, in any order, no cell twice: a cell set, or taken out with `None`, whether or not it was
    /// there. It's the tree [`Self::new`] gives for the cells then. Only the nodes above a change are hashed; every other
    /// branch is `old`'s own.
    pub fn with(old: Option<&Arc<Cubes<C>>>, mut changes: Vec<CellChange<C>>) -> Option<Arc<Cubes<C>>> {
        let holds = |cube: &CellKey, cell: &CellKey| cube == cell || octant_of(cube, cell).is_some();
        // What was never here needn't be taken out.
        changes.retain(|(cell, hash)| hash.is_some() || old.is_some_and(|t| holds(&t.cube, cell)));
        if changes.is_empty() {
            return old.cloned();
        }
        let cubes = old.map(|t| t.cube).into_iter().chain(changes.iter().map(|(cell, _)| *cell));
        let cube = cubes.reduce(|a, b| common(&a, &b)).expect("one change at least");
        let same = old.filter(|t| t.cube == cube);
        let mut cell = same.and_then(|t| t.cell.clone());
        let mut below: [Vec<CellChange<C>>; 8] = Default::default();
        let mut set = false;
        for (at, hash) in changes {
            match octant_of(&cube, &at) {
                Some(n) => below[n as usize].push((at, hash)),
                None => {
                    assert!(!std::mem::replace(&mut set, true), "no cell twice");
                    cell = hash;
                }
            }
        }
        // The old tree goes on whole in its octant, or its children each in theirs.
        let within = |n: u8| match same {
            Some(t) => t.child(n),
            None => old.filter(|t| octant_of(&cube, &t.cube) == Some(n)),
        };
        let mut children: Vec<(u8, Arc<Cubes<C>>)> = Vec::new();
        for (n, changes) in (0..8u8).zip(below) {
            children.extend(Cubes::with(within(n), changes).map(|c| (n, c)));
        }
        if let Some(t) = same
            && t.content() == cell.as_ref().map(C::hash)
            && t.children.len() == children.len()
            && t.children.iter().zip(&children).all(|(a, b)| a.0 == b.0 && Arc::ptr_eq(&a.1, &b.1))
        {
            return Some(t.clone());
        }
        match (&cell, children.len()) {
            (None, 0) => None,
            // A single branch takes the place of a cube that has nothing of its own.
            (None, 1) => children.pop().map(|(_, c)| c),
            _ => Some(Cubes::hashed(cube, cell, children)),
        }
    }

    fn hashed(cube: CellKey, cell: Option<C>, children: Vec<(u8, Arc<Cubes<C>>)>) -> Arc<Cubes<C>> {
        HASHED.with(|h| h.set(h.get() + 1));
        let mut t = Cubes { hash: Hash::ZERO, cube, cell, children };
        t.hash = t.node().hash().expect("a cell of a level there is");
        Arc::new(t)
    }

    fn child(&self, n: u8) -> Option<&Arc<Cubes<C>>> {
        self.children.iter().find(|(c, _)| *c == n).map(|(_, c)| c)
    }

    /// The hash of the cell this node is, if it has one.
    fn content(&self) -> Option<Hash> {
        self.cell.as_ref().map(C::hash)
    }

    /// This node's hash.
    pub fn hash(&self) -> Hash {
        self.hash
    }

    /// The hash of a tree, the empty one's included.
    pub fn root_hash(tree: Option<&Arc<Cubes<C>>>) -> Hash {
        tree.map_or_else(|| Hash::of("pe.empty", &[]), |t| t.hash)
    }

    /// This node as it goes to another player.
    pub fn node(&self) -> CubeNode {
        let children = self.children.iter().map(|(n, c)| (*n, c.hash)).collect();
        CubeNode { cube: self.cube, cell: self.content(), children }
    }

    /// The node with everything in `cube`: the largest one that lies in it. `None` if there's nothing. The nodes above it on
    /// the way down go to `path`.
    pub fn covering<'t>(&'t self, cube: &CellKey, path: &mut Vec<&'t Cubes<C>>) -> Option<&'t Cubes<C>> {
        if self.cube == *cube || octant_of(cube, &self.cube).is_some() {
            return Some(self);
        }
        let child = self.child(octant_of(&self.cube, cube)?)?;
        path.push(self);
        child.covering(cube, path)
    }

    /// What `cell` holds, if the tree has it.
    pub fn get<'t>(tree: Option<&'t Arc<Cubes<C>>>, cell: &CellKey) -> Option<&'t C> {
        tree?.covering(cell, &mut Vec::new()).filter(|t| t.cube == *cell)?.cell.as_ref()
    }

    /// Whether the tree has exactly `hash` for `cell` (`None`: no such cell), and every node on the way there is right: its
    /// hash made anew is the one it has, and it is where the shape puts it. For a check that goes round a kept tree.
    pub fn holds(tree: Option<&Arc<Cubes<C>>>, cell: &CellKey, hash: Option<Hash>) -> bool {
        let Some(mut t) = tree else { return hash.is_none() };
        loop {
            // A node the canonical tree doesn't have has no hash.
            if t.node().hash() != Some(t.hash) {
                return false;
            }
            if t.cube == *cell {
                return t.content() == hash;
            }
            let Some(n) = octant_of(&t.cube, cell) else { return hash.is_none() };
            let Some(child) = t.child(n) else { return hash.is_none() };
            if octant_of(&t.cube, &child.cube) != Some(n) {
                return false;
            }
            t = child;
        }
    }

    /// The first `most` cells after `after` (from the first with `None`), a cell before those in it, then octant by octant.
    pub fn cells_after(tree: Option<&Arc<Cubes<C>>>, after: Option<CellKey>, most: usize) -> Vec<CellKey> {
        let mut out = Vec::new();
        if let Some(t) = tree {
            t.collect_after(after.as_ref(), most, &mut out);
        }
        out
    }

    fn collect_after(&self, after: Option<&CellKey>, most: usize, out: &mut Vec<CellKey>) {
        if out.len() >= most {
            return;
        }
        // Where to go on: with this cell, or beneath it from an octant on, in which `after` may still lie.
        let (mut own, mut from, mut inside) = (true, 0, None);
        if let Some(after) = after {
            if let Some(n) = octant_of(&self.cube, after) {
                (own, from, inside) = (false, n, Some(after));
            } else if self.cube == *after {
                own = false;
            } else if octant_of(after, &self.cube).is_none() {
                // Apart: everything here comes after it, or before.
                let both = common(&self.cube, after);
                if octant_of(&both, &self.cube) < octant_of(&both, after) {
                    return;
                }
            }
        }
        out.extend((own && self.cell.is_some()).then_some(self.cube));
        for (n, child) in self.children.iter().filter(|(n, _)| *n >= from) {
            child.collect_after(inside.filter(|_| *n == from), most, out);
        }
    }

    /// The cells for which `holds`, with what each holds, a cell before those in it, then octant by octant. Only branches are
    /// walked whose cube `meets` lets through, which it has to for every cube around a cell that `holds`: so it costs what is
    /// asked for, not what there is.
    pub fn each_in<'t>(
        tree: Option<&'t Arc<Cubes<C>>>,
        meets: &dyn Fn(&CellKey) -> bool,
        holds: &dyn Fn(&CellKey) -> bool,
        out: &mut Vec<(CellKey, &'t C)>,
    ) {
        let Some(t) = tree.filter(|t| meets(&t.cube)) else { return };
        out.extend(t.cell.as_ref().filter(|_| holds(&t.cube)).map(|c| (t.cube, c)));
        t.children.iter().for_each(|(_, c)| Cubes::each_in(Some(c), meets, holds, out));
    }

    /// What lies in the tree but in none of the places `left`, in as few pieces as can be: a cube with all in it where nothing of it is among those, and else its own cell and what
    /// lies in it by itself. Two trees that have the same outside of `left` give the same, whatever each has in there. It costs the places left out, not what there is.
    pub fn outside_of(
        tree: Option<&Arc<Cubes<C>>>,
        left: &[Lack],
        hash: &dyn Fn(&C) -> Hash,
        out: &mut Vec<(CellKey, Hash)>,
    ) {
        let Some(t) = tree else { return };
        if left.iter().any(|l| l.covers(&Lack { cell: t.cube, within: true })) {
            return;
        }
        let lies_in = |l: &Lack| l.cell.level <= t.cube.level && above(&l.cell, t.cube.level) == t.cube;
        if !left.iter().any(lies_in) {
            out.push((t.cube, t.hash));
            return;
        }
        let alone = Lack { cell: t.cube, within: false };
        out.extend(t.cell.as_ref().filter(|_| !left.iter().any(|l| l.covers(&alone))).map(|c| (t.cube, hash(c))));
        t.children.iter().for_each(|(_, c)| Cubes::outside_of(Some(c), left, hash, out));
    }

    /// The first `most` cells that are `cube` or lie in it.
    pub fn cells_in(tree: Option<&Arc<Cubes<C>>>, cube: &CellKey, most: usize) -> Vec<CellKey> {
        let mut out = Vec::new();
        if let Some(t) = tree.and_then(|t| t.covering(cube, &mut Vec::new())) {
            t.collect_after(None, most, &mut out);
        }
        out
    }

    /// Whether nothing lies in `cube` but what is on its own level, if that.
    pub fn nothing_smaller(tree: Option<&Arc<Cubes<C>>>, cube: &CellKey) -> bool {
        let within = tree.and_then(|t| t.covering(cube, &mut Vec::new()));
        within.is_none_or(|t| t.cube == *cube && t.children.is_empty())
    }

    /// Every cell at or beneath this node.
    pub fn cells(&self, out: &mut BTreeSet<CellKey>) {
        out.extend(self.cell.is_some().then_some(self.cube));
        self.children.iter().for_each(|(_, c)| c.cells(out));
    }

    /// The cells that only one of the two trees has, or whose hash differs. Equal hashes are equal branches (a node's hash
    /// binds its cube and children), so only the paths that differ are walked.
    pub fn diff(a: Option<&Arc<Cubes<C>>>, b: Option<&Arc<Cubes<C>>>, out: &mut BTreeSet<CellKey>) {
        let (a, b) = match (a, b) {
            (Some(a), Some(b)) if a.hash == b.hash => return,
            (Some(a), Some(b)) => (a, b),
            (one, other) => return one.or(other).into_iter().for_each(|t| t.cells(out)),
        };
        // The larger cube, and the other: the same, in one of its octants, or apart from it.
        let (up, down) = if a.cube.level >= b.cube.level { (a, b) } else { (b, a) };
        let at = octant_of(&up.cube, &down.cube);
        if up.cube != down.cube && at.is_none() {
            up.cells(out);
            down.cells(out);
            return;
        }
        let cell = if at.is_none() { down.content() } else { None };
        out.extend((up.content() != cell).then_some(up.cube));
        for n in 0..8 {
            let below = if at.is_none() { down.child(n) } else { (at == Some(n)).then_some(down) };
            Cubes::diff(up.child(n), below, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Numbers from a fixed seed.
    fn numbers(mut seed: u64) -> impl FnMut() -> i128 {
        move || {
            seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            i128::from(seed >> 33)
        }
    }

    /// 200 cells of a few levels, many within one another, on both sides of the origin and at the ends of the range.
    fn close_cells(next: &mut impl FnMut() -> i128) -> Vec<CellKey> {
        let mut cells = BTreeSet::new();
        while cells.len() < 200 {
            let level = [MIN_LEVEL, -10, -5, -5, -4, 0, 3, MAX_LEVEL][(next() % 8) as usize];
            let far = 1i128 << (MAX_LEVEL - level);
            let cell = CellKey {
                level,
                c: [(); 3].map(|()| match next() % 12 {
                    0 => far - 1,
                    1 => -far,
                    n => ((n - 6) << (next() % 7)).clamp(-far, far - 1),
                }),
            };
            assert!(is_cube(&cell), "{cell:?}");
            cells.insert(cell);
        }
        cells.into_iter().collect()
    }

    fn tree(of: &BTreeMap<CellKey, Hash>) -> Option<Arc<Cubes>> {
        Cubes::new(of.iter().map(|(&cell, &h)| (cell, h)))
    }

    /// The whole tree in words, to compare shapes and not only root hashes.
    fn every_node(t: Option<&Arc<Cubes>>) -> Vec<CubeNode> {
        let mut out: Vec<CubeNode> = t.iter().map(|t| t.node()).collect();
        t.iter().flat_map(|t| &t.children).for_each(|(_, c)| out.extend(every_node(Some(c))));
        out
    }

    /// What lies in a cube is found by walking to it alone. Red with `meets` left out: every node is looked at.
    #[test]
    fn a_walk_costs_what_it_asks_for() {
        let mut next = numbers(0x1234_5678_9abc_def1);
        let cells = close_cells(&mut next);
        let all: BTreeMap<CellKey, Hash> = cells.iter().map(|c| (*c, Hash([3; 32]))).collect();
        let t = tree(&all);
        let mut found = 0;
        for around in &cells {
            let cube = if around.level < MAX_LEVEL { above(around, around.level + 1) } else { *around };
            let looked = Cell::new(0);
            let within = |c: &CellKey| *c == cube || octant_of(&cube, c).is_some();
            let meets = |c: &CellKey| {
                looked.set(looked.get() + 1);
                within(c) || octant_of(c, &cube).is_some()
            };
            let mut out = Vec::new();
            Cubes::each_in(t.as_ref(), &meets, &within, &mut out);
            let got: BTreeSet<CellKey> = out.iter().map(|(c, _)| *c).collect();
            let want: BTreeSet<CellKey> = cells.iter().filter(|c| within(c)).copied().collect();
            assert_eq!((got.len(), &got), (out.len(), &want));
            // Itself, its nodes, and on the way down at most eight at each level.
            assert!(looked.get() <= 2 * want.len() + 8 * (TOP_LEVEL - cube.level + 2) as usize, "{}", looked.get());
            found += want.len();
        }
        assert!(found > cells.len(), "{found}: more than the cells themselves");
    }

    /// Two trees that differ only in the places left out say the same of the rest, and any other difference shows, wherever it is. Mostly it is said in a few pieces, not in a cell each. Red with
    /// the hash of a cube named in which something is left out, and with a cell left out whose cube holds others.
    #[test]
    fn what_lies_outside_of_some_places_is_said_in_few_pieces() {
        let mut next = numbers(0x1234_5678_9abc_def1);
        let cells = close_cells(&mut next);
        let whole: BTreeMap<CellKey, Hash> =
            cells.iter().enumerate().map(|(n, c)| (*c, Hash::of("cubes.test", &[n as u8]))).collect();
        let said = |of: &BTreeMap<CellKey, Hash>, left: &[Lack]| {
            let mut out = Vec::new();
            Cubes::outside_of(tree(of).as_ref(), left, &|h| *h, &mut out);
            out.sort_unstable();
            out
        };
        assert_eq!(said(&whole, &[]).len(), 1);
        for round in 0..100 {
            let one = |n: i128| cells[(n % 200) as usize];
            let mut left: Vec<Lack> = (0..1 + round % 4).map(|_| Lack { cell: one(next()), within: false }).collect();
            if round % 3 == 0 {
                let c = one(next());
                left.push(Lack { cell: above(&c, (c.level + 2).min(MAX_LEVEL)), within: true });
            }
            let is_out = |c: &CellKey| left.iter().any(|l| l.covers(&Lack { cell: *c, within: false }));
            let mut other = whole.clone();
            for (c, h) in &whole {
                match next() % 3 {
                    0 if is_out(c) => _ = other.remove(c),
                    1 if is_out(c) => _ = other.insert(*c, Hash::of("cubes.other", &h.0)),
                    _ => {}
                }
            }
            let is = said(&whole, &left);
            assert_eq!(is, said(&other, &left), "round {round}");
            assert!(is.is_sorted_by(|a, b| a.0 < b.0) && is.len() < 150, "round {round}: {}", is.len());
            let outside: Vec<&CellKey> = cells.iter().filter(|c| !is_out(c)).collect();
            let c = *outside[(next() as usize) % outside.len()];
            other.insert(c, Hash::of("cubes.other", b"another"));
            assert_ne!(is, said(&other, &left), "round {round}: {c:?}");
        }
    }

    /// Cells set, changed and taken out over 400 rounds, a few at a time and now and then all: each tree, made from the one
    /// before, is the one made anew, whatever the order, and `diff` names what differs from ten rounds before.
    #[test]
    fn a_changed_tree_is_the_one_built_anew() {
        let mut next = numbers(0x9e37_79b9_7f4a_7c15);
        let cells = close_cells(&mut next);
        let mut now: BTreeMap<CellKey, Hash> = BTreeMap::new();
        let mut kept: Option<Arc<Cubes>> = None;
        let mut earlier = (now.clone(), kept.clone());
        for round in 0..400 {
            let mut changes: BTreeMap<CellKey, Option<Hash>> = BTreeMap::new();
            if round % 97 == 96 {
                changes.extend(cells.iter().map(|&cell| (cell, None)));
            }
            for _ in 0..next() % 9 {
                let cell = cells[(next() % cells.len() as i128) as usize];
                changes.insert(cell, (next() % 3 != 0).then(|| Hash([(next() % 4) as u8; 32])));
            }
            for (&cell, h) in &changes {
                match h {
                    Some(h) => now.insert(cell, *h),
                    None => now.remove(&cell),
                };
            }
            let mut changes: Vec<_> = changes.into_iter().collect();
            if next() % 2 == 0 {
                changes.reverse();
            }
            kept = Cubes::with(kept.as_ref(), changes);
            assert_eq!(every_node(kept.as_ref()), every_node(tree(&now).as_ref()), "round {round}");
            if (round + 1) % 10 == 0 {
                let mut differ = BTreeSet::new();
                Cubes::diff(earlier.1.as_ref(), kept.as_ref(), &mut differ);
                let all = now.keys().chain(earlier.0.keys()).copied();
                let want: BTreeSet<CellKey> = all.filter(|c| now.get(c) != earlier.0.get(c)).collect();
                assert_eq!(differ, want, "round {round}: what differs");
                earlier = (now.clone(), kept.clone());
            }
        }
    }

    /// Every node is one another player takes: it has its hash, and each child lies in the octant it is named for.
    #[test]
    fn every_child_is_taken_where_it_lies_and_nowhere_else() {
        let mut next = numbers(3);
        let t = Cubes::new(close_cells(&mut next).into_iter().map(|c| (c, Hash([1; 32])))).expect("cells");
        fn walk(t: &Cubes, depth: usize) -> usize {
            assert!(depth <= (TOP_LEVEL - MIN_LEVEL) as usize);
            let node = t.node();
            for (n, child) in &t.children {
                assert!((0..8).all(|m| node.takes(m, &child.node()) == (m == *n)), "{:?} in {:?}", child.cube, t.cube);
            }
            1 + t.children.iter().map(|(_, c)| walk(c, depth + 1)).sum::<usize>()
        }
        assert!(walk(&t, 0) > 200);
        // A node that names two real branches, each in the other's octant, has a hash of its own, but takes neither.
        let mut swapped = t.node();
        (swapped.children[0].1, swapped.children[1].1) = (swapped.children[1].1, swapped.children[0].1);
        assert!(swapped.hash().is_some_and(|h| h != t.hash()));
        for (i, other) in [(0, 1), (1, 0)] {
            assert!(
                !swapped.takes(swapped.children[i].0, &t.children[other].1.node()),
                "a branch passed off as another"
            );
        }
    }

    /// Whatever has everything in a cube is found by it: from the cell itself up to the whole, and nothing where there's
    /// nothing.
    #[test]
    fn the_node_covering_a_cube_has_all_its_cells() {
        let mut next = numbers(11);
        let cells = close_cells(&mut next);
        let (held, others): (Vec<CellKey>, Vec<CellKey>) = cells.into_iter().partition(|_| next() % 4 != 0);
        let t = Cubes::new(held.iter().map(|&c| (c, Hash([1; 32])))).expect("cells");
        let cubes = held.iter().chain(&others).flat_map(|c| (c.level..=TOP_LEVEL).step_by(3).map(|l| above(c, l)));
        let (mut found, mut empty) = (0, 0);
        for cube in cubes.collect::<BTreeSet<_>>() {
            let inside = |c: &&CellKey| **c == cube || octant_of(&cube, c).is_some();
            let want: BTreeSet<CellKey> = held.iter().filter(inside).copied().collect();
            let mut got = BTreeSet::new();
            if let Some(node) = t.covering(&cube, &mut Vec::new()) {
                node.cells(&mut got);
            }
            assert_eq!(got, want, "{cube:?}");
            if want.is_empty() { empty += 1 } else { found += 1 }
        }
        assert!(found > 100 && empty > 10, "{found} cubes with something, {empty} without");
    }

    /// (Isolation Invariance) One changed cell hashes the nodes above it, however many cells there are; one set to what it
    /// was hashes none, and neither does taking out one that isn't there.
    #[test]
    fn a_change_hashes_the_nodes_above_it_alone() {
        let hashed = |side: i128| {
            let at = |x: i128, z: i128| CellKey { level: -5, c: [x - side / 2, 0, z - side / 2] };
            let all = (0..side).flat_map(|x| (0..side).map(move |z| (at(x, z), Hash([1; 32]))));
            let before = Cubes::new(all).expect("cells");
            let from = cubes_hashed();
            let same =
                Cubes::with(Some(&before), vec![(at(3, 5), Some(Hash([1; 32]))), (at(-9, 0), None)]).expect("cells");
            assert!(Arc::ptr_eq(&before, &same) && cubes_hashed() == from, "nothing changed");
            let changed = Cubes::with(Some(&before), vec![(at(3, 5), Some(Hash([2; 32])))]).expect("cells");
            assert_ne!(changed.hash(), before.hash());
            cubes_hashed() - from
        };
        let (few, many) = (hashed(16), hashed(128));
        assert!(few >= 4 && many <= few + 3, "{few} nodes among 256 cells, {many} among 16,384");
    }

    /// Going round by [`Cubes::cells_after`], each cell holds and none that isn't there does; a wrong value, a node with a
    /// stale hash and one in the wrong place are found.
    #[test]
    fn a_wrong_cell_or_node_does_not_hold() {
        let mut next = numbers(7);
        let (left_out, held): (Vec<CellKey>, Vec<CellKey>) =
            close_cells(&mut next).into_iter().partition(|_| next() % 5 == 0);
        let value = |c: &CellKey| Hash::of("t", &c.c[0].to_le_bytes());
        let t = Cubes::new(held.iter().map(|c| (*c, value(c))));
        let (mut at, mut seen) = (None, Vec::<CellKey>::new());
        loop {
            let some = Cubes::cells_after(t.as_ref(), at, 7);
            assert!(some.iter().all(|c| Cubes::holds(t.as_ref(), c, Some(value(c)))));
            seen.extend(&some);
            at = some.last().copied();
            if some.len() < 7 {
                break;
            }
        }
        assert_eq!(
            (seen.len(), seen.iter().copied().collect::<BTreeSet<_>>()),
            (held.len(), held.iter().copied().collect())
        );
        // From a cell that isn't there, too, everything after it and nothing before.
        for c in &left_out {
            let rest = Cubes::cells_after(t.as_ref(), Some(*c), usize::MAX);
            assert_eq!(rest, seen[seen.len() - rest.len()..], "after {c:?}");
            assert!(rest.iter().all(|r| octant_of(r, c).is_none()), "what holds {c:?} comes before it");
        }
        assert!(left_out.iter().all(|c| Cubes::holds(t.as_ref(), c, None) && Cubes::get(t.as_ref(), c).is_none()));
        assert!(!Cubes::holds(t.as_ref(), &held[0], None) && !Cubes::holds(t.as_ref(), &held[0], Some(Hash::ZERO)));

        let t = t.expect("cells");
        let copy = |cube, cell, children: &Vec<(u8, Arc<Cubes>)>| Cubes {
            hash: t.hash,
            cube,
            cell,
            children: children.clone(),
        };
        let stale = Arc::new(copy(t.cube, Some(Hash::ZERO), &t.children));
        assert!(!Cubes::holds(Some(&stale), &held[0], Some(value(&held[0]))), "a stale hash");
        let mut swapped: Vec<(u8, Arc<Cubes>)> = t.children.clone();
        let (a, b) = (swapped[0].1.clone(), swapped[1].1.clone());
        (swapped[0].1, swapped[1].1) = (b, a);
        let moved = Cubes::hashed(t.cube, t.cell, swapped);
        let under =
            *held.iter().find(|c| octant_of(&t.cube, c) == Some(t.children[0].0)).expect("a cell in that octant");
        assert!(!Cubes::holds(Some(&moved), &under, Some(value(&under))), "two branches in each other's place");
    }

    /// What is near a place, against the distance worked out from the cubes' corners; and whatever lies in a cube that isn't
    /// near isn't near either, or a walk down the tree would leave it out unseen.
    #[test]
    fn near_goes_by_distance_and_size_and_a_whole_branch_is_near_or_not() {
        let mut seed: u64 = 0x5851_f42d_4c95_7f2d;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let (mut near, mut far, mut held) = (0, 0, 0);
        for _ in 0..20_000 {
            let p: [f64; 3] = [(); 3].map(|()| next(60_000) as f64 / 16.0 - 1_900.0);
            let at = Pos::ORIGIN.checked_add(pe_core::coords::Offset(p)).expect("in range");
            let n = Near { at, metres: [0, 16, 200][next(3) as usize], eighths: [0, 1, 16][next(3) as usize] };
            let level = next(12) as i32 - 8;
            let edge = cell_size(level).expect("a level");
            let c = p.map(|p| (p / edge).floor() as i128 + i128::from(next(9)) - 4);
            let cube = CellKey { level, c };
            let within = f64::from(n.metres) + edge / 8.0 * f64::from(n.eighths);
            let away = |axis: usize| {
                let lo = c[axis] as f64 * edge;
                (lo - p[axis]).max(p[axis] - (lo + edge)).max(0.0)
            };
            let want = (0..3).all(|axis| away(axis) <= within);
            assert_eq!(n.has(&cube), want, "{n:?} {cube:?}");
            if want {
                near += 1
            } else {
                far += 1
            }
            let inner = cube_at(&cube, next(8) as u8).expect("a smaller one");
            if n.has(&inner) {
                assert!(want, "{inner:?} is near and {cube:?} around it isn't");
                held += 1;
            }
            assert!(Near { eighths: Near::ALL, ..n }.has(&cube) && n.has(&TOP));
        }
        assert!(near > 2_000 && far > 2_000 && held > 1_000, "{near}, {far}, {held}");
        // At the end of the space, where metres from the origin aren't exact any more.
        let at = Pos::at_chunk([i64::MAX, 0, i64::MIN + 1]).expect("in range");
        let n = Near { at, metres: 16, eighths: 1 };
        let own = at.cell(-5).expect("a level");
        let beside = |x: i128| CellKey { c: [own.c[0] - x, own.c[1], own.c[2]], ..own };
        assert!(n.has(&own) && n.has(&beside(1)) && !n.has(&beside(2)));
    }

    /// What isn't a node of any canonical tree has no hash.
    #[test]
    fn a_malformed_node_has_no_hash() {
        let cube = CellKey { level: -5, c: [3, -4, 0] };
        let h = Hash([1; 32]);
        let node = |cube, cell, children: &[u8]| {
            CubeNode { cube, cell, children: children.iter().map(|&n| (n, h)).collect() }.hash()
        };
        assert!(node(cube, Some(h), &[]).is_some() && node(cube, None, &[0, 7]).is_some());
        assert!(node(TOP, None, &[0, 7]).is_some());
        let bad = [
            node(cube, None, &[]),
            node(cube, None, &[4]),
            node(cube, Some(h), &[8]),
            node(cube, Some(h), &[3, 2]),
            node(cube, Some(h), &[2, 2]),
            node(TOP, Some(h), &[0, 7]),
            node(CellKey { level: TOP_LEVEL, c: [1, 0, 0] }, None, &[0, 7]),
            node(CellKey { level: TOP_LEVEL + 1, c: [0; 3] }, None, &[0, 7]),
            node(CellKey { level: MIN_LEVEL, c: [0; 3] }, Some(h), &[1]),
            node(CellKey { level: MIN_LEVEL - 1, c: [0; 3] }, Some(h), &[]),
            node(CellKey { level: MAX_LEVEL, c: [1, 0, 0] }, Some(h), &[]),
            node(CellKey { level: 0, c: [1 << 64, 0, 0] }, Some(h), &[]),
        ];
        assert!(bad.iter().all(Option::is_none), "{bad:?}");
        // And its place and its cell are part of the hash.
        let mut all = BTreeSet::new();
        all.extend(
            [cube, CellKey { level: -4, ..cube }, CellKey { c: [3, -4, 1], ..cube }].map(|c| node(c, Some(h), &[])),
        );
        all.extend([node(cube, Some(h), &[0, 7]), node(cube, None, &[0, 7]), node(cube, Some(h), &[0, 6])]);
        assert_eq!(all.len(), 6);
    }
}
