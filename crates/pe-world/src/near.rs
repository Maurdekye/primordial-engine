//! Where the bodies a hand can close on are, so [`World::pick_grab`] looks only at those near the hand and not at every
//! body of the world.
//!
//! **What it holds:** one sphere for each grabbable body, about the body's place and around all its shapes' bounding
//! spheres ([`World::bounds`]), in a grid. A sphere lies in the cell its centre is in, of the smallest cell size that is
//! at least its radius, so the cells a search looks in depend on its reach alone, not on the size of the world.
//!
//! **How it follows the world:** by comparing the rows it was made from with those of the world that asks
//! ([`pe_sim::KeptRows`]). So it needs no notice of a write, and it is right for any copy of the world: a rollback, a
//! swap, an older snapshot. Only the bodies that a changed row can have moved or reshaped are looked at again.
//!
//! **How it comes to be:** a running game makes it whole in its first frame ([`Near::build`]), among all else that goes over
//! the whole world when it opens, so that no later frame and no grab pays for a whole world at rest. From then on only a
//! search brings it up to date, so the first grab after a while pays for the bodies that moved meanwhile, each once.
//!
//! It is no state: never hashed, saved or sent, and it decides nothing. It only leaves out bodies that are too far away
//! to be picked.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Bound;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, TryLockError};

use pe_core::ObjectId;
use pe_core::coords::{CellKey, Offset, Pos, cell_size, level_for_extent};
use pe_sim::{Component, ComponentId, KeptRows, SimStore};

use crate::components::{Active, Collider, Hand, RigidBody};
use crate::follow::Touched;
use crate::world::World;

/// The rows a sphere is made from.
const READ: [ComponentId; 6] =
    [ComponentId::NODE, ComponentId::TRANSFORM, RigidBody::ID, Collider::ID, Hand::ID, Active::ID];

/// The smallest cells, half a metre: smaller ones would only make a search look in more of them.
const SMALLEST: i32 = -11;

/// The largest radius a sphere in the grid has, metres. A larger one is looked at in every search.
const LARGEST: f64 = 1.0e6;

/// What a search adds to a sphere's radius, for the rounding between the two ways of measuring: a part of the radius, and
/// metres.
const ROUNDING: (f64, f64) = (1.0e-6, 1.0e-3);

/// How many bodies' spheres each search compares with ones made anew, going round ([`Grid::check`]).
const CHECKED: usize = 2;

/// The grid, shared by every copy of a world.
#[derive(Clone, Default)]
pub(crate) struct Near(Arc<Shared>);

#[derive(Default)]
struct Shared {
    grid: Mutex<Option<Grid>>,
    /// The spheres compared and those that were wrong, until [`Near::counted`] takes them.
    compared: AtomicU64,
    wrong: AtomicU64,
}

impl fmt::Debug for Near {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Near")
    }
}

/// A body's sphere.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Sphere {
    In(CellKey, Pos, f64),
    /// Too large for the grid, or without a finite size.
    Any,
}

#[derive(Debug, Default)]
struct Grid {
    /// The rows it stands for.
    kept: Option<KeptRows>,
    /// Each body's sphere. A cell's bodies lie next to each other, and so do the cells along z.
    cells: BTreeMap<(CellKey, ObjectId), (Pos, f64)>,
    /// How many bodies each size of cell holds.
    levels: BTreeMap<i32, usize>,
    /// Looked at in every search.
    any: BTreeSet<ObjectId>,
    /// Where each body is: its cell, or `None` in `any`.
    at: BTreeMap<ObjectId, Option<CellKey>>,
    /// Where [`Grid::check`] stopped.
    checked: ObjectId,
}

impl Near {
    /// The bodies whose shapes can be within `reach` of `target` in `w`, and maybe others. `None` where that can't be
    /// told: next to the end of the space, while `w` notes what is read, since this would read other rows, or while
    /// another thread's search has the grid, which this one doesn't wait for.
    pub fn of(&self, w: &World, target: Pos, reach: f64) -> Option<Vec<ObjectId>> {
        if w.store.recording() {
            return None;
        }
        let mut grid = match self.0.grid.try_lock() {
            Ok(grid) => grid,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        // Taken out while it changes: a panic halfway leaves none, and the next search makes a new one.
        let mut g = grid.take().unwrap_or_default();
        g.follow(w);
        let (compared, wrong) = g.check(w, CHECKED);
        self.0.compared.fetch_add(compared, Ordering::Relaxed);
        self.0.wrong.fetch_add(wrong, Ordering::Relaxed);
        let found = g.within(target, reach);
        *grid = Some(g);
        found
    }

    /// Makes the grid where there is none yet: called in each new frame, so in a game's first one. How many bodies' spheres
    /// it made.
    pub fn build(&self, w: &World) -> usize {
        let mut grid = match self.0.grid.try_lock() {
            Ok(grid) => grid,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return 0,
        };
        if grid.is_some() || w.store.recording() {
            return 0;
        }
        let mut g = Grid::default();
        g.follow(w);
        grid.insert(g).at.len()
    }

    /// The spheres compared with ones made anew since this was last asked, and how many of them were wrong.
    pub fn counted(&self) -> (u64, u64) {
        (self.0.compared.swap(0, Ordering::Relaxed), self.0.wrong.swap(0, Ordering::Relaxed))
    }
}

impl Grid {
    /// Brings the grid to `w`'s state.
    fn follow(&mut self, w: &World) {
        let again: Vec<ObjectId> = match &self.kept {
            None => w.store.iter::<RigidBody>().map(|(id, _)| id).collect(),
            Some(kept) => changed_bodies(&w.store, kept).into_iter().collect(),
        };
        for id in again {
            self.put(id, sphere(w, id));
        }
        self.kept = Some(w.store.keep_columns(&READ));
    }

    /// Compares the spheres of the next `most` bodies, those of `w` and those in the grid, with ones made anew, and puts
    /// the wrong ones right. How many it compared, and how many were wrong: any is a fault. After [`Grid::follow`].
    fn check(&mut self, w: &World, most: usize) -> (u64, u64) {
        let here = (Bound::Excluded(self.checked), Bound::Unbounded);
        let mut next: BTreeSet<ObjectId> = self.at.range(here).take(most).map(|(id, _)| *id).collect();
        next.extend(w.store.ids_after(RigidBody::ID, self.checked).take(most));
        let next: Vec<ObjectId> = next.into_iter().take(most).collect();
        self.checked = next.last().copied().filter(|_| next.len() == most).unwrap_or(ObjectId::NONE);
        let mut wrong = 0;
        for &id in &next {
            let s = sphere(w, id);
            if self.held(id) != s {
                wrong += 1;
                self.put(id, s);
            }
        }
        (next.len() as u64, wrong)
    }

    /// `id`'s sphere, as a search finds it.
    fn held(&self, id: ObjectId) -> Option<Sphere> {
        match self.at.get(&id)? {
            Some(cell) => {
                let (centre, radius) = *self.cells.get(&(*cell, id))?;
                self.levels.contains_key(&cell.level).then_some(Sphere::In(*cell, centre, radius))
            }
            None => self.any.contains(&id).then_some(Sphere::Any),
        }
    }

    fn put(&mut self, id: ObjectId, s: Option<Sphere>) {
        match self.at.remove(&id) {
            Some(Some(cell)) => {
                self.cells.remove(&(cell, id));
                if let Some(n) = self.levels.get_mut(&cell.level) {
                    *n -= 1;
                    if *n == 0 {
                        self.levels.remove(&cell.level);
                    }
                }
            }
            Some(None) => {
                self.any.remove(&id);
            }
            None => {}
        }
        match s {
            Some(Sphere::In(cell, centre, radius)) => {
                self.cells.insert((cell, id), (centre, radius));
                *self.levels.entry(cell.level).or_default() += 1;
                self.at.insert(id, Some(cell));
            }
            Some(Sphere::Any) => {
                self.any.insert(id);
                self.at.insert(id, None);
            }
            None => {}
        }
    }

    fn within(&self, target: Pos, reach: f64) -> Option<Vec<ObjectId>> {
        let mut out: Vec<ObjectId> = self.any.iter().copied().collect();
        let (part, metres) = ROUNDING;
        for &level in self.levels.keys() {
            let d = reach + cell_size(level)? * (1.0 + part) + metres;
            let lo = target.checked_sub(Offset([d; 3])).ok()?.cell(level)?.c;
            let hi = target.checked_add(Offset([d; 3])).ok()?.cell(level)?.c;
            for x in lo[0]..=hi[0] {
                for y in lo[1]..=hi[1] {
                    let first = (CellKey { level, c: [x, y, lo[2]] }, ObjectId::NONE);
                    let last = (CellKey { level, c: [x, y, hi[2]] }, ObjectId::from_u128(u128::MAX));
                    for (&(_, id), (centre, radius)) in self.cells.range(first..=last) {
                        let r = reach + radius * (1.0 + part) + metres;
                        if centre.dist2(&target) <= r * r {
                            out.push(id);
                        }
                    }
                }
            }
        }
        Some(out)
    }
}

/// The sphere around `id`'s shapes, or `None` for a body no hand can close on, whatever its place.
fn sphere(w: &World, id: ObjectId) -> Option<Sphere> {
    if !w.grabbable(id) {
        return None;
    }
    let centre = w.placed(id)?.pos;
    let parts = w.bounds(id);
    // A shape whose size is no number is left out of the bounds, but not of the pick's own measure.
    if parts.len() != shapes(w, id) {
        return Some(Sphere::Any);
    }
    if parts.is_empty() {
        return None;
    }
    let radius = parts.iter().map(|&(c, r)| c.dist2(&centre).sqrt() + r).fold(0.0, f64::max);
    if !radius.is_finite() || radius > LARGEST {
        return Some(Sphere::Any);
    }
    let level = level_for_extent(radius).map_or(SMALLEST, |l| l.max(SMALLEST));
    Some(centre.cell(level).map_or(Sphere::Any, |cell| Sphere::In(cell, centre, radius)))
}

/// How many placed shapes the pick measures of `body`, as [`World::bounds`] walks them.
fn shapes(w: &World, body: ObjectId) -> usize {
    let (mut n, mut stack) = (0, vec![body]);
    while let Some(x) = stack.pop() {
        n += usize::from(w.solid(x).is_some() && w.placed(x).is_some());
        stack.extend(w.store.children(x).filter(|&c| RigidBody::on(&w.store, c).is_none()));
    }
    n
}

/// Every object whose sphere can be another than in `kept`: bodies, and objects that were one.
fn changed_bodies(s: &SimStore, kept: &KeptRows) -> BTreeSet<ObjectId> {
    let mut t = Touched::new(s, kept);
    // All that hangs below what moved moved with it, and the body it is a part of has another shape.
    let mut moved = t.rehung();
    moved.extend(t.switched());
    moved.extend(t.rows(ComponentId::TRANSFORM));
    t.below(moved);
    for x in t.rows(Collider::ID) {
        t.owner(Some(x));
    }
    t.bodies();
    let hands = t.rows(Hand::ID);
    t.found.extend(hands);
    t.found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::shape_kind;
    use crate::{BlobStore, GENESIS, perm};
    use pe_core::{Frame, MemberKey};
    use pe_sim::Transform;

    const ME: MemberKey = MemberKey([7; 32]);
    const HAND: u128 = 1;

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn pos(x: f64, y: f64, z: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
    }

    fn ball(r: f32) -> Collider {
        Collider { kind: shape_kind::SPHERE, size: [r, 0.0, 0.0], ..Collider::default() }
    }

    fn body(w: &mut World, id: u128, at: Pos, shape: Collider) {
        w.create(oid(id), None, ME, GENESIS).expect("made");
        w.insert(oid(id), Transform::at(at)).expect("placed");
        w.insert(oid(id), RigidBody { grabbable: 1, ..RigidBody::default() }).expect("a body");
        w.insert(oid(id), shape).expect("a shape");
    }

    fn world() -> World {
        let mut w = World::new(1, BlobStore::default());
        w.set_member(ME, perm::EDITOR);
        w.create(oid(HAND), None, ME, GENESIS).expect("a hand");
        w.insert(oid(HAND), Transform::at(pos(0.0, 0.0, 0.0))).expect("placed");
        w.insert(oid(HAND), Hand { owner: ME, ..Hand::default() }).expect("a hand's row");
        w
    }

    /// Both ways of picking agree at `target`.
    fn same(w: &World, target: Pos, what: &str) -> Option<ObjectId> {
        let full = w.pick_grab_among_all(Frame(1), ME, oid(HAND), target);
        assert_eq!(w.pick_grab(Frame(1), ME, oid(HAND), target), full, "{what}");
        full
    }

    /// Whatever changes, and whichever older state is asked in between, a pick among the bodies near the hand is the pick
    /// among all of them: bodies moved, turned into parts and back, hung elsewhere, reshaped, removed, and made hands.
    #[test]
    fn a_pick_near_the_hand_is_the_pick_among_all() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut found = 0;
        for round in 0..6 {
            let mut w = world();
            let mut old: Vec<World> = Vec::new();
            let mut ids: Vec<u128> = Vec::new();
            for step in 0..300u128 {
                let mut place = || pos(next(40) as f64 * 0.1 - 2.0, next(10) as f64 * 0.1, next(40) as f64 * 0.1 - 2.0);
                let (there, target) = (place(), place());
                let which = if ids.is_empty() { 0 } else { next(ids.len() as u64) as usize };
                let kind = if ids.len() < 20 { 0 } else { next(14) };
                let id = ids.get(which).copied().map_or(ObjectId::NONE, oid);
                match kind {
                    12 | 13 => {
                        let a = Active { on: u8::from(next(2) > 0), ..Active::default() };
                        w.insert(id, a).expect("a switch");
                    }
                    0 | 1 => {
                        let size = [0.03, 0.1, 0.4, 3.0, 2.0e6][next(5) as usize];
                        let shape = match next(3) {
                            0 => ball(size),
                            1 => Collider { kind: shape_kind::CAPSULE, size: [size, 0.2, 0.0], ..Collider::default() },
                            _ => Collider { kind: shape_kind::BOX, size: [size, 0.05, 0.1], ..Collider::default() },
                        };
                        body(&mut w, 100 + step, there, shape);
                        ids.push(100 + step);
                    }
                    2 | 3 if w.store.frame_of(id).is_none() => {
                        // Refused if it had no place and one below it would be left in a chunk: then nothing changes.
                        let _ = w.insert(id, Transform::at(there));
                    }
                    2 | 3 => {
                        w.insert(id, Transform::local([0.1 * next(5) as f64, 0.1, 0.0])).expect("moved in its frame");
                    }
                    4 | 5 => {
                        // Refused where it would hang below itself, or can't be placed there: then nothing changes.
                        let to = oid(ids[next(ids.len() as u64) as usize]);
                        let to = (next(3) > 0).then_some(to);
                        let _ = w.store.set_parent_keep_world(id, to, None);
                    }
                    6 => {
                        let _ = w.store.remove::<RigidBody>(id);
                    }
                    7 => {
                        w.insert(
                            id,
                            RigidBody {
                                grabbable: u8::from(next(4) > 0),
                                active: u8::from(next(4) > 0),
                                ..RigidBody::default()
                            },
                        )
                        .expect("a body");
                    }
                    8 => {
                        let _ = w.store.remove::<Collider>(id);
                    }
                    9 => {
                        w.insert(id, ball(0.05 * (1 + next(6)) as f32)).expect("reshaped");
                    }
                    10 => {
                        w.store.destroy(id).expect("removed");
                        ids.retain(|&i| w.store.exists(oid(i)));
                    }
                    _ if next(3) == 0 => w.insert(id, Hand { owner: ME, ..Hand::default() }).expect("a hand now"),
                    _ => {
                        let _ = w.store.remove::<Transform>(id);
                    }
                }
                let what = format!("round {round}, step {step}, change {kind}");
                found += usize::from(same(&w, target, &what).is_some());
                if step % 25 == 0 {
                    old.push(w.clone());
                }
                if step % 10 == 0 {
                    let was = &old[next(old.len() as u64) as usize];
                    same(was, target, &format!("{what}: an older state"));
                }
            }
            // And with a grid made from nothing.
            w.near = Near::default();
            same(&w, pos(0.0, 0.5, 0.0), "a new grid");
        }
        assert!(found > 200, "{found} picks found something");
    }

    /// The check that goes round finds a wrong sphere, a missing one and one of no body, puts them right, and
    /// [`World::check_kept`] reports them.
    #[test]
    fn a_wrong_sphere_is_found_and_put_right() {
        let mut w = world();
        for k in 0..20 {
            body(&mut w, 10 + k, pos(20.0 + k as f64, 0.0, 0.0), ball(0.05));
        }
        let mut round = crate::KeptRound::default();
        let mut searches = |w: &mut World, what: &str| {
            for _ in 0..30 {
                w.near.of(w, pos(0.0, 0.0, 0.0), 0.1).expect("a grid");
            }
            let (compared, wrong) = w.check_kept(&mut round, 0);
            assert!(compared >= 40, "{what}: {compared} compared");
            wrong
        };
        assert_eq!(searches(&mut w, "nothing wrong"), 0);
        /// What it is, the body, and the x and the radius of the sphere put in for it.
        type Fault<'a> = (&'a str, u128, Option<(f64, f64)>);
        let faults: [Fault<'_>; 3] =
            [("too small", 12, Some((22.0, 0.01))), ("missing", 13, None), ("of no body", 99, Some((25.0, 0.05)))];
        for (what, id, s) in faults {
            {
                let mut grid = w.near.0.grid.lock().expect("no panic");
                let s = s.map(|(x, r)| {
                    let at = pos(x, 0.0, 0.0);
                    Sphere::In(at.cell(SMALLEST).expect("a cell"), at, r)
                });
                grid.as_mut().expect("made").put(oid(id), s);
            }
            assert_eq!(searches(&mut w, what), 1, "{what}");
            assert_eq!(searches(&mut w, what), 0, "{what}: put right");
        }
    }

    /// The first frame makes the whole grid and the later ones nothing, whatever moves meanwhile, and nor does a state from
    /// before, put back in a rollback. The first search then finds what a grid made anew does.
    #[test]
    fn the_first_frame_makes_the_grid_and_the_later_ones_nothing() {
        for n in [0u128, 1, 300] {
            let mut w = world();
            for k in 0..n {
                body(&mut w, 100 + k, pos(0.2 * (k % 20) as f64, 0.0, 0.2 * (k / 20) as f64), ball(0.05));
            }
            let mut round = crate::kept::KeptRound::default();
            assert!(w.near.0.grid.lock().expect("no panic").is_none(), "none before the first frame");
            let before = w.clone();
            w.check_kept(&mut round, 1);
            let made = |w: &World| w.near.0.grid.lock().expect("no panic").as_ref().map(|g| g.at.len());
            assert_eq!(made(&w), Some(n as usize), "whole after the first frame");
            // One moves, one goes and one comes.
            if n > 1 {
                w.insert(oid(107), Transform::at(pos(0.25, 0.0, 0.1))).expect("moved");
                w.store.destroy(oid(100 + n / 2)).expect("gone");
            }
            for k in 0..3 {
                body(&mut w, 1000 + k, pos(0.3, 0.0, 0.05 * k as f64), ball(0.03));
                assert_eq!(w.near.build(&w), 0, "{n} bodies: a later frame makes none");
                assert_eq!(made(&w), Some(n as usize), "nor follows");
            }
            // The state from before is put back, and the same frames come again.
            let after = std::mem::replace(&mut w, before);
            assert_eq!((w.near.build(&w), made(&w)), (0, Some(n as usize)), "{n} bodies: a state put back makes none");
            same(&w, pos(0.21, 0.0, 0.0), "in the state put back");
            w = after;
            let target = pos(0.21, 0.0, 0.0);
            same(&w, target, "the first search");
            let first = std::mem::take(&mut w.near);
            w.near.of(&w, target, 0.1).expect("made at once");
            first.of(&w, target, 0.1).expect("free");
            let (a, b) = (first.0.grid.lock().expect("no panic"), w.near.0.grid.lock().expect("no panic"));
            let (a, b) = (a.as_ref().expect("a grid"), b.as_ref().expect("a grid"));
            assert_eq!((&a.cells, &a.levels, &a.any, &a.at), (&b.cells, &b.levels, &b.any, &b.at), "{n} bodies");
        }
    }

    /// A search that finds the grid taken by another thread doesn't wait: every body is looked at then, with the same pick.
    #[test]
    fn a_search_waits_for_no_other() {
        let mut w = world();
        body(&mut w, 10, pos(0.05, 0.0, 0.0), ball(0.05));
        let held = w.near.clone();
        let taken = held.0.grid.lock().expect("no panic");
        assert!(w.near.of(&w, pos(0.0, 0.0, 0.0), 0.1).is_none());
        assert_eq!(same(&w, pos(0.0, 0.0, 0.0), "taken"), Some(oid(10)));
        drop(taken);
        assert!(w.near.of(&w, pos(0.0, 0.0, 0.0), 0.1).is_some());
    }

    /// What a search looks at, and what following a change looks at, don't grow with the bodies elsewhere.
    #[test]
    fn bodies_elsewhere_are_not_looked_at() {
        let mut looked = Vec::new();
        for n in [0u128, 200, 2000] {
            let mut w = world();
            for k in 0..5 {
                body(&mut w, 10 + k, pos(0.1 * k as f64, 0.0, 0.0), ball(0.05));
            }
            for k in 0..n {
                body(&mut w, 1000 + k, pos(20.0 + (k % 50) as f64, 0.0, (k / 50) as f64), ball(0.05));
            }
            let near = w.near.of(&w, pos(0.0, 0.0, 0.0), 0.1).expect("a grid");
            let mut before = w.store.keep_columns(&READ);
            w.insert(oid(11), Transform::at(pos(0.12, 0.0, 0.0))).expect("moved");
            let again = changed_bodies(&w.store, &before);
            before = w.store.keep_columns(&READ);
            assert_eq!(changed_bodies(&w.store, &before), BTreeSet::new());
            looked.push((near, again));
        }
        assert_eq!(looked[0].1, BTreeSet::from([oid(11)]));
        assert!(looked[0].0.len() <= 5 && looked.iter().all(|l| *l == looked[0]), "{looked:?}");
    }

    /// Near the end of the space there is no grid to ask, and a search still answers.
    #[test]
    fn a_pick_at_the_end_of_the_space_goes_over_all() {
        let mut w = world();
        let end =
            Pos::at_chunk([i64::MAX; 3]).expect("the last chunk").checked_add(Offset([1023.9; 3])).expect("in it");
        body(&mut w, 10, pos(0.0, 0.0, 0.0), ball(0.05));
        assert_eq!(w.near.of(&w, end, 0.1), None);
        assert_eq!(same(&w, end, "at the end"), None);
    }

    /// The times on @ticket:primordial-engine/closing-a-hand-searches-only-the-objects-near-it. Run in release:
    /// `cargo test -p pe-world --release --lib near::tests::the_time -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn the_time_a_pick_takes() {
        let median = |mut f: Box<dyn FnMut(usize) -> u128 + '_>| {
            let mut v: Vec<u128> = (0..200).map(&mut f).collect();
            v.sort_unstable();
            v[100] as f64 / 1e3
        };
        for n in [100u128, 1000, 4000, 10_000, 20_000, 100_000] {
            let mut w = world();
            for k in 0..n {
                let (x, y, z) = ((k % 20) as f64, (k / 20 % 10) as f64, (k / 200) as f64);
                body(&mut w, 1000 + k, pos(0.4 * x, 0.4 * y, 0.4 * z), ball(0.2));
            }
            let target = pos(0.4, 0.4, 0.15);
            let took = |f: &dyn Fn() -> Option<ObjectId>| {
                let t = std::time::Instant::now();
                assert!(std::hint::black_box(f()).is_some());
                t.elapsed().as_nanos()
            };
            // The state's first hash, which opening a world makes among much else.
            let t = std::time::Instant::now();
            std::hint::black_box(w.root_hash(pe_seams::DomainId(0)));
            let hash = t.elapsed().as_nanos() as f64 / 1e3;
            let first = took(&|| w.pick_grab(Frame(1), ME, oid(HAND), target)) as f64 / 1e3;
            // The same after a start whose first frame made the grid, and what that took.
            w.near = Near::default();
            let t = std::time::Instant::now();
            w.near.build(&w);
            let part = t.elapsed().as_nanos() as f64 / 1e3;
            let built = took(&|| w.pick_grab(Frame(1), ME, oid(HAND), target)) as f64 / 1e3;
            let all = median(Box::new(|_| took(&|| w.pick_grab_among_all(Frame(1), ME, oid(HAND), target))));
            let rest = median(Box::new(|_| took(&|| w.pick_grab(Frame(1), ME, oid(HAND), target))));
            let mut moved = |count: u128| {
                median(Box::new(|k| {
                    for i in 0..count {
                        let t =
                            Transform::at(pos(0.4 * (i % 20) as f64 + 0.001 * k as f64, 9.0, 0.4 * (i / 20) as f64));
                        w.insert(oid(1000 + n - 1 - i), t).expect("moved");
                    }
                    took(&|| w.pick_grab(Frame(1), ME, oid(HAND), target))
                }))
            };
            let (five, half) = (moved(5), moved(n / 2));
            println!(
                "{n} bodies: among all {all:.1} us; near {rest:.1}, with 5 moved {five:.1}, half {half:.1}; first {first:.1}, once made in the first frame {built:.1}, which took {part:.1}; the state's first hash {hash:.1}"
            );
        }
    }
}
