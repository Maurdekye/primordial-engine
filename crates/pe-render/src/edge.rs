//! How strong the lights and sounds of the world are towards the edge of what this machine has of it (regions; render.md
//! 6), so that none stops from one step to the next when its place is dropped.
//!
//! A thing is in range while it lies in the player's cell of its size or in one of the few next to that on every side. So
//! with two of them, nothing closer than two cells is ever dropped, wherever the borders lie, and by there a light or sound
//! is out. And it is out where its thing gets too small to be drawn, by the domain's angle. Nothing here is agreed on: it is only what this player sees and hears.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_seams::{FrameView, ObjectId, Pos};

use crate::scene::LightItem;

/// What of the world is there only while the player is near. The default has the world without an edge: everything is there
/// wherever the player is, and nothing changes.
#[derive(Clone, Debug)]
pub struct Edge {
    /// This machine has only a part of the world, so its things fade as they come and go with their place.
    pub is_one: bool,
    /// Where the player is, as their range goes by.
    pub me: Pos,
    /// How many cells next to the player's are in range on every side: the world's setting.
    pub around: u32,
    /// The cell of the thing each light and sound is a part of. One that isn't here is at full strength everywhere, so a
    /// mistake costs a fade and silences nothing.
    pub cells: Arc<BTreeMap<ObjectId, CellKey>>,
    /// How far from the player each of them is out, m, since its thing isn't drawn from about there on.
    pub ends: Arc<BTreeMap<ObjectId, f32>>,
    /// The objects that came into the world or left it because their place was loaded or dropped, each for long enough that
    /// a view with the change is drawn meanwhile. One that is in the view came, one that isn't has left.
    pub with_place: Arc<BTreeSet<ObjectId>>,
}

impl Default for Edge {
    fn default() -> Self {
        Edge {
            is_one: false,
            me: Pos::ORIGIN,
            around: 2,
            cells: Arc::default(),
            ends: Arc::default(),
            with_place: Arc::default(),
        }
    }
}

impl Edge {
    /// As the view has it.
    pub fn of(view: &FrameView) -> Edge {
        view.places.as_ref().map_or_else(Edge::default, |p| Edge {
            is_one: true,
            me: p.me,
            around: p.around,
            cells: p.cells.clone(),
            ends: p.ends.clone(),
            with_place: p.with_place.clone(),
        })
    }

    /// How strong the light or sound of object `id` at `at` is, 0 to 1.
    pub fn strength(&self, id: ObjectId, at: Pos) -> f32 {
        let by_cells = self.cells.get(&id).map_or(1.0, |cell| strength(self.me, self.around, at, *cell));
        by_cells.min(self.ends.get(&id).map_or(1.0, |end| before(self.me, at, *end)))
    }

    /// Dims `lights` by it, and leaves out those that are out. A sun lies in a cell of the largest size, so it stays; one
    /// that is part of something solid goes by that thing's size, as any lamp.
    pub(crate) fn dim(&self, lights: &mut Vec<LightItem>) {
        if self.cells.is_empty() {
            return;
        }
        lights.retain_mut(|l| {
            let s = self.strength(l.id, l.pose.pos);
            l.light.intensity *= s;
            s > 0.0
        });
    }
}

/// How strong a light or sound at `at` is for a player at `me`, when its thing lies in `cell` and `around` cells next to the
/// player's are in range (at least one): out that many cells' widths away and full up to one less, by the largest of the three axes.
///
/// What rides along with a larger thing lies in that one's cell and maybe not within it. It counts from the nearest place
/// in the cell, since it is there as long as the cell is.
pub fn strength(me: Pos, around: u32, at: Pos, cell: CellKey) -> f32 {
    let (Some(wide), Some(mine)) = (cell.size(), me.cell(cell.level)) else { return 1.0 };
    let to = (at - me).0;
    let far = (0..3).fold(0f64, |far, k| {
        // Where the player is within their own cell, and from there the cell's near and far side.
        let (chunk, local) = (i128::from(me.chunk_index()[k]), (me - chunk_corner(me)).0[k]);
        let inside = match cell.level {
            level @ 0.. => (chunk - (mine.c[k] << level)) as f64 * pe_core::coords::CHUNK + local,
            _ => local.rem_euclid(wide),
        };
        let near = cell.c[k].saturating_sub(mine.c[k]) as f64 * wide - inside;
        far.max(to[k].clamp(near, near + wide).abs())
    });
    let x = (far / wide - (f64::from(around.max(1)) - 1.0)).clamp(0.0, 1.0);
    (1.0 - x * x * (3.0 - 2.0 * x)) as f32
}

/// How strong one is that is out `end` metres from the player: full up to three quarters of that.
fn before(me: Pos, at: Pos, end: f32) -> f32 {
    if end.is_infinite() {
        return 1.0;
    }
    let far = (at - me).length() as f32;
    let x = if end > 0.0 { (4.0 * far / end - 3.0).clamp(0.0, 1.0) } else { 1.0 };
    1.0 - x * x * (3.0 - 2.0 * x)
}

/// The corner of the chunk `p` is in.
fn chunk_corner(p: Pos) -> Pos {
    Pos::at_chunk(p.chunk_index()).expect("a position's own chunk")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lights::testing::{Rng, light};
    use glam::{DQuat, DVec3};
    use pe_seams::{LightKind, Offset};

    fn at(d: [f64; 3]) -> Pos {
        Pos::ORIGIN.checked_add(Offset(d)).unwrap()
    }

    /// Of a thing at `p` with cells of 32 m.
    fn cell(p: Pos) -> CellKey {
        p.cell(-5).unwrap()
    }

    /// Where its thing gets too small to be drawn it is out, however many cells are here; one without an end isn't. Red with the cells alone.
    #[test]
    fn it_is_out_where_its_thing_is_no_longer_drawn() {
        let (me, id) = (at([5.0, 1.0, -7.0]), ObjectId::from_u128(1));
        let mut e = Edge { around: 1 << 20, me, ..Edge::default() };
        let far = |e: &Edge, d: f64| e.strength(id, me.checked_add(Offset([0.0, d, 0.0])).unwrap());
        e.cells = Arc::new([(id, cell(me))].into());
        e.ends = Arc::new([(id, 50.0)].into());
        assert_eq!([0.0, 37.0, 50.0, 80.0].map(|d| far(&e, d)), [1.0, 1.0, 0.0, 0.0]);
        let steps: Vec<f32> = (0..=600).map(|d| far(&e, f64::from(d) * 0.1)).collect();
        assert!(steps.windows(2).all(|w| w[1] <= w[0] && w[0] - w[1] < 0.02), "it steps or rises");
        e.ends = Arc::new([(id, f32::INFINITY)].into());
        assert_eq!(far(&e, 5_000.0), 1.0);
    }

    #[test]
    fn full_for_one_cell_and_out_at_two() {
        let me = at([5.0, 1.0, -7.0]);
        let s = |d: [f64; 3]| {
            let p = me.checked_add(Offset(d)).unwrap();
            strength(me, 2, p, cell(p))
        };
        for axis in 0..3 {
            for side in [-1.0, 1.0] {
                let along = |d: f64| s(std::array::from_fn(|k| if k == axis { side * d } else { 0.0 }));
                assert_eq!([along(0.0), along(32.0)], [1.0, 1.0], "axis {axis}");
                assert!((along(48.0) - 0.5).abs() < 1e-6, "halfway: {}", along(48.0));
                assert_eq!([along(64.0), along(500.0)], [0.0, 0.0]);
                let steps: Vec<f32> = (0..=640).map(|d| along(f64::from(d) * 0.1)).collect();
                assert!(steps.windows(2).all(|w| w[1] <= w[0] && w[0] - w[1] < 0.005), "it steps or rises");
            }
        }
        // By the largest axis, as the range goes, and not by the distance.
        assert_eq!(s([31.0, 31.0, 31.0]), 1.0);
        assert_eq!(s([1.0, 65.0, 1.0]), 0.0);
        // With four cells around: full up to three.
        let far = |x: f64| strength(at([0.0; 3]), 4, at([x, 0.0, 0.0]), cell(at([x, 0.0, 0.0])));
        assert_eq!([far(96.0), far(112.0), far(128.0)], [1.0, 0.5, 0.0]);
    }

    /// Whatever the borders do and however large the cells: what is dropped was out, near the origin and far from it.
    #[test]
    fn nothing_is_dropped_that_can_still_be_seen_or_heard() {
        let mut rng = Rng(11);
        let (mut dropped, mut there) = (0, 0);
        for trial in 0..20_000 {
            let level = -9 + trial % 12;
            let wide = pe_core::coords::cell_size(level).unwrap();
            let home = Pos::at_chunk([[0; 3], [-3, 0, 7], [1 << 40, -(1 << 40), 5]][trial as usize % 3]).unwrap();
            let me = home.checked_add(Offset(rng.point(wide * 2.0).to_array())).unwrap();
            let around = 1 + trial as u32 / 12 % 4;
            let p = me.checked_add(Offset(rng.point(wide * (f64::from(around) + 1.5)).to_array())).unwrap();
            // Most lie in the cell they are in; some ride along with what lies in one nearby.
            let mut c = p.cell(level).unwrap();
            if trial % 4 == 0 {
                c.c[trial as usize / 4 % 3] += if rng.f() < 0.5 { -1 } else { 1 };
            }
            let mine = me.cell(level).unwrap();
            let has = (0..3).all(|k| (c.c[k] - mine.c[k]).abs() <= i128::from(around));
            let s = strength(me, around, p, c);
            assert!((0.0..=1.0).contains(&s), "trial {trial}: {s}");
            if has {
                there += u32::from(s > 0.0);
            } else {
                dropped += 1;
                assert_eq!(s, 0.0, "trial {trial}: dropped at level {level} while it shone or sounded");
            }
        }
        assert!(there > 3_000 && dropped > 5_000, "{there} there, {dropped} dropped");
    }

    /// What rides on a ship is there as long as the ship is, at the ship's own strength where it lies outside its cell.
    #[test]
    fn what_rides_along_goes_by_the_cell_it_lies_in() {
        let (me, ship) = (at([1.0, 1.0, 1.0]), at([40.0, 1.0, 1.0]));
        let lamp = at([70.0, 1.0, 1.0]);
        assert_eq!(strength(me, 2, lamp, cell(lamp)), 0.0, "by itself it is out");
        let on_ship = strength(me, 2, lamp, cell(ship));
        assert_eq!(on_ship, strength(me, 2, at([64.0, 1.0, 1.0]), cell(ship)));
        assert!(on_ship > 0.0, "{on_ship}");
    }

    #[test]
    fn a_world_without_an_edge_and_one_that_isnt_named_stay_as_they_are() {
        let far = DVec3::new(0.0, 0.0, -900.0);
        let mut all: Vec<LightItem> = (1..=4)
            .map(|n| LightItem {
                id: ObjectId::from_u128(n),
                ..light(far * (n as f64 / 4.0), DQuat::IDENTITY, LightKind::Point, 5.0, 3.0)
            })
            .collect();
        all[3].light.kind = LightKind::Directional;
        let was = all.clone();
        let same = |a: &[LightItem], b: &[LightItem]| format!("{a:?}") == format!("{b:?}");
        Edge::default().dim(&mut all);
        assert!(same(&all, &was));
        // 1 is out of reach, 2 isn't named, 3 is near for its size, and 4 is a sun.
        let level = [(0, -5), (2, 3), (3, pe_core::coords::MAX_LEVEL)];
        let cells = level.map(|(n, level)| (was[n].id, was[n].pose.pos.cell(level).unwrap())).into_iter().collect();
        Edge { cells: Arc::new(cells), ..Default::default() }.dim(&mut all);
        assert!(same(&all, &was[1..]), "{all:?}");
    }
}
