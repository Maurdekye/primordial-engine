//! Where a view's objects are, to find the few near a place without going over them all.
//!
//! Each object is in one cell of a grid whose cells are at least as wide as the object: a grid for each power of two of
//! the width. So whatever reaches into a ball lies, in each grid, at most half a cell outside the cells the ball meets.
//! A change costs one cell, and a search costs the cells it meets, however many objects lie elsewhere.

use std::collections::{BTreeMap, HashMap, HashSet};

use glam::DVec3;
use pe_seams::{ObjectId, Pos, ViewObject, ViewObjects};

use crate::pose::offset_vec;

type Cell = [i64; 3];

/// The narrowest cells, 2^-3 m (12.5 cm), and the widest, 2^20 m: what is wider, or not a number, is always looked at.
const LEVELS: std::ops::RangeInclusive<i32> = -3..=20;
const HUGE: i32 = *LEVELS.end() + 1;

/// Where each object of a view may be touched or pointed at. Whoever searches has one, and brings it up to the view it
/// searches ([`Near::follow`]), after however many views.
#[derive(Default)]
pub struct Near {
    /// The objects as they were followed last.
    view: ViewObjects,
    cells: BTreeMap<i32, HashMap<Cell, HashSet<ObjectId>>>,
    place: HashMap<ObjectId, (i32, Cell)>,
}

fn width(level: i32) -> f64 {
    2f64.powi(level)
}

/// How far from its place an object reaches: what is solid of it, what is drawn, its debug marker or what it shows on a face,
/// whichever is the largest.
fn reach_of(o: &ViewObject) -> f32 {
    let marker = crate::markers::MARKER_RADIUS;
    let face = o.face.as_ref().map_or(0.0, |f| {
        let s = o.scale.map(f32::abs);
        let ([w, h], lift) = (f.size, f.lift.abs() * s[2]);
        (w * s[0] / 2.0).hypot(h * s[1] / 2.0).hypot(lift) + crate::faces::STAND_OFF as f32
    });
    // Not `max` alone: it would drop a radius that isn't a number.
    let seen = o.seen_radius();
    if o.radius.is_finite() && seen.is_finite() { o.radius.max(seen).max(marker).max(face) } else { f32::INFINITY }
}

fn cell(at: Pos, level: i32) -> Cell {
    let w = width(level);
    offset_vec(at - Pos::ORIGIN).to_array().map(|x| (x / w).floor() as i64)
}

impl Near {
    /// Brings the search up to `view`: costs what differs from the last one followed.
    pub fn follow(&mut self, view: &ViewObjects) {
        self.follow_by(view, |o| Some(reach_of(o)));
    }

    /// [`Near::follow`] with another idea of how far an object reaches, metres; `None` for one that isn't looked for.
    /// It depends on the object alone, and is the same at each call.
    pub fn follow_by(&mut self, view: &ViewObjects, reach: impl Fn(&ViewObject) -> Option<f32>) {
        let was = std::mem::replace(&mut self.view, view.clone());
        view.diff(&was, |d| match d.now.and_then(|o| Some((o, reach(o)?))) {
            Some((o, reach)) => self.put(o.id, o.pos, reach),
            None => self.remove(d.id),
        });
    }

    /// `id` is at `at` now, with everything of it within `radius`.
    fn put(&mut self, id: ObjectId, at: Pos, radius: f32) {
        let across = 2.0 * f64::from(radius);
        let to = if across.is_finite() && across <= width(*LEVELS.end()) {
            let level = (across.max(width(*LEVELS.start())).log2().ceil() as i32).clamp(*LEVELS.start(), *LEVELS.end());
            (level, cell(at, level))
        } else {
            (HUGE, [0; 3])
        };
        if self.place.get(&id) == Some(&to) {
            return;
        }
        self.remove(id);
        self.cells.entry(to.0).or_default().entry(to.1).or_default().insert(id);
        self.place.insert(id, to);
    }

    fn remove(&mut self, id: ObjectId) {
        let Some((level, at)) = self.place.remove(&id) else { return };
        let grid = self.cells.get_mut(&level).expect("its grid");
        let there = grid.get_mut(&at).expect("its cell");
        there.remove(&id);
        if there.is_empty() {
            grid.remove(&at);
        }
        if grid.is_empty() {
            self.cells.remove(&level);
        }
    }

    /// Gives `f` every object that may reach within `reach` of `at`, once each: some of them don't.
    pub fn around(&self, at: Pos, reach: f64, mut f: impl FnMut(ObjectId)) {
        let c = offset_vec(at - Pos::ORIGIN).to_array();
        for (&level, grid) in &self.cells {
            if level == HUGE {
                grid.values().flatten().for_each(|id| f(*id));
                continue;
            }
            let w = width(level);
            let far = reach + w / 2.0;
            let lo = c.map(|x| ((x - far) / w).floor() as i64);
            let hi = c.map(|x| ((x + far) / w).floor() as i64);
            // By the cells the ball meets, or by those that hold anything, whichever are fewer.
            let met = (0..3).map(|k| (hi[k] - lo[k] + 1) as f64).product::<f64>();
            if met <= grid.len() as f64 {
                for x in lo[0]..=hi[0] {
                    for y in lo[1]..=hi[1] {
                        for z in lo[2]..=hi[2] {
                            grid.get(&[x, y, z]).into_iter().flatten().for_each(|id| f(*id));
                        }
                    }
                }
            } else {
                let meets = |at: &Cell| (0..3).all(|k| (lo[k]..=hi[k]).contains(&at[k]));
                grid.iter().filter(|(at, _)| meets(at)).flat_map(|(_, ids)| ids).for_each(|id| f(*id));
            }
        }
    }

    /// Every object that the first `reach` metres of the ray from `from` along `dir` (unit) may meet, in id order: some of
    /// them they don't.
    pub fn along(&self, from: Pos, dir: DVec3, reach: f64) -> Vec<ObjectId> {
        let mut found = Vec::new();
        let c = offset_vec(from - Pos::ORIGIN);
        for (&level, grid) in &self.cells {
            if level == HUGE {
                found.extend(grid.values().flatten());
                continue;
            }
            // An object lies within half a cell of its place, and every point of the ray within half a cell of one of
            // these steps: so its place is in a step's cell or one beside it.
            let w = width(level);
            let steps = (reach / w).ceil().max(0.0);
            if steps * 9.0 + 27.0 >= grid.len() as f64 {
                for (at, ids) in grid {
                    let mid = DVec3::from_array(at.map(|x| (x as f64 + 0.5) * w)) - c;
                    let on = dir * mid.dot(dir).clamp(0.0, reach);
                    if (mid - on).length() <= w * (3f64.sqrt() / 2.0 + 0.5) {
                        found.extend(ids);
                    }
                }
                continue;
            }
            let mut last: Option<Cell> = None;
            for k in 0..=steps as u64 {
                let at = (c + dir * (k as f64 * w).min(reach)).to_array().map(|x| (x / w).floor() as i64);
                if last == Some(at) {
                    continue;
                }
                for i in 0..27i64 {
                    let n: Cell = [at[0] + i % 3 - 1, at[1] + i / 3 % 3 - 1, at[2] + i / 9 - 1];
                    // The ray goes one way along each axis, so what was beside an earlier step and is beside this one was
                    // beside the last one too.
                    if last.is_none_or(|l| (0..3).any(|k| (n[k] - l[k]).abs() > 1)) {
                        found.extend(grid.get(&n).into_iter().flatten());
                    }
                }
                last = Some(at);
            }
        }
        found.sort_unstable();
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::Offset;

    fn at(v: DVec3) -> Pos {
        Pos::ORIGIN.checked_add(Offset(v.to_array())).unwrap()
    }

    /// Whatever reaches into the ball is among those found, after moves and removals, and most of the rest isn't.
    #[test]
    fn a_search_finds_all_that_reach_in_and_few_others() {
        // A plain generator: any spread will do.
        let mut s = 7u64;
        let mut next = || {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (s >> 33) as f64 / (1u64 << 31) as f64
        };
        let mut near = Near::default();
        let mut all: HashMap<ObjectId, (DVec3, f32)> = HashMap::new();
        for n in 0..6_000u32 {
            let id = ObjectId::from_u128(u128::from(n % 3_000) + 1);
            if n % 7 == 0 {
                near.remove(id);
                all.remove(&id);
                continue;
            }
            let p = DVec3::new(next() * 80.0 - 40.0, next() * 4.0, next() * 80.0 - 40.0);
            // From a point to a floor.
            let r = if n % 500 == 1 { 60.0 } else { (next() * next()) as f32 };
            near.put(id, at(p), r);
            all.insert(id, (p, r));
        }
        near.put(ObjectId::from_u128(9_999), Pos::ORIGIN, f32::INFINITY);
        for _ in 0..200 {
            let (c, reach) = (DVec3::new(next() * 80.0 - 40.0, next() * 4.0, next() * 80.0 - 40.0), next());
            let mut found = HashSet::new();
            near.around(at(c), reach, |id| assert!(found.insert(id), "once"));
            for (id, (p, r)) in &all {
                assert!(found.contains(id) || (*p - c).length() > reach + f64::from(*r), "{id:?} at {p}, {r}");
            }
            assert!(found.contains(&ObjectId::from_u128(9_999)), "one without an end is always looked at");
            assert!(found.len() < 150, "{} of {}", found.len(), all.len());

            // And the same of a ray.
            let dir = DVec3::new(next() - 0.5, next() * 0.2 - 0.1, next() - 0.5).normalize();
            let reach = next() * 30.0;
            let found = near.along(at(c), dir, reach);
            assert!(found.windows(2).all(|w| w[0] < w[1]), "once each, in order");
            for (id, (p, r)) in &all {
                let on = c + dir * (*p - c).dot(dir).clamp(0.0, reach);
                assert!(found.contains(id) || (*p - on).length() > f64::from(*r), "{id:?} at {p}, {r}");
            }
            assert!(found.len() < 400, "{} of {}", found.len(), all.len());
        }
        let ids: Vec<ObjectId> = near.place.keys().copied().collect();
        ids.into_iter().for_each(|id| near.remove(id));
        assert!(near.cells.is_empty(), "nothing is left of what went");
    }

    fn object(id: u128, pos: Pos, radius: f32) -> ViewObject {
        ViewObject {
            id: ObjectId::from_u128(id),
            class: pe_seams::ObjectClass::World,
            pos,
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            shape: None,
            light: None,
            sound: None,
            drawn: None,
            face: None,
            file: None,
            radius,
            hand_of: None,
            body_of: None,
            held_by: None,
            grip: None,
            fingers: None,
            flags: Default::default(),
            version: None,
        }
    }

    /// What is drawn is found as far as it reaches, though nothing of it is solid.
    #[test]
    fn a_look_without_a_collider_is_found() {
        let mut o = object(1, at(DVec3::new(0.0, 0.0, -5.0)), 0.0);
        o.drawn = Some(pe_seams::Drawn::plain(pe_seams::Shape::Sphere { radius: 2.0 }, 2.0));
        let mut near = Near::default();
        near.follow(&vec![o].into());
        let mut found = Vec::new();
        near.around(at(DVec3::new(0.0, 0.0, -3.2)), 0.3, |id| found.push(id));
        assert_eq!(found, [ObjectId::from_u128(1)]);
    }

    /// Followed from view to view, over any moves, new sizes, additions and removals, and over views nobody searched, a
    /// ray and a hand find just what they find in a search built from the last view alone. The rolling check of the
    /// picture doesn't see these: a ray that misses would show nowhere else.
    #[test]
    fn a_search_that_follows_finds_what_a_fresh_one_does() {
        let mut s = 11u64;
        let mut next = || {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (s >> 33) as f64 / (1u64 << 31) as f64
        };
        let (mut view, mut kept) = (ViewObjects::new(), Near::default());
        let (mut hands, mut rays) = (0, 0);
        for round in 0..150 {
            for _ in 0..1 + (next() * 40.0) as usize {
                let id = 1 + (next() * 400.0) as u128;
                let to = at(DVec3::new(next() * 20.0 - 10.0, next() * 3.0, next() * 20.0 - 10.0));
                match (next() * 5.0) as u32 {
                    0 => drop(view.remove(ObjectId::from_u128(id))),
                    // Moves only, by a little or far.
                    1 => view.edit(ObjectId::from_u128(id), |o| o.pos = to),
                    2 => view.edit(ObjectId::from_u128(id), |o| {
                        o.pos = o.pos.checked_add(Offset([0.01, 0.0, 0.0])).unwrap();
                    }),
                    _ => view.put(object(id, to, if id == 7 { f32::NAN } else { (next() * next() * 4.0) as f32 })),
                }
            }
            // Not every view is searched.
            if round % 3 == 1 {
                continue;
            }
            kept.follow(&view);
            let mut fresh = Near::default();
            fresh.follow(&view);
            for _ in 0..20 {
                let c = at(DVec3::new(next() * 20.0 - 10.0, next() * 3.0, next() * 20.0 - 10.0));
                let near = |n: &Near| {
                    let mut found = Vec::new();
                    n.around(c, 0.3, |id| found.push(id));
                    found.sort_unstable();
                    found
                };
                assert_eq!(near(&kept), near(&fresh), "a hand, round {round}");
                hands += near(&fresh).len();
                let dir = DVec3::new(next() - 0.5, next() * 0.2 - 0.1, next() - 0.5).normalize();
                let along = kept.along(c, dir, 8.0);
                assert_eq!(along, fresh.along(c, dir, 8.0), "a ray, round {round}");
                rays += along.len();
            }
        }
        assert!(hands > 1_000 && rays > 1_000, "they met things: {hands}, {rays}");
    }
}
