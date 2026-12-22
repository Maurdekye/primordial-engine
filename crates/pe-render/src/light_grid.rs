//! The light grid (render.md 6): which lights each part of a view needs.
//!
//! - **The shape:** a pyramid holding everything the view's eyes see, cut into [`COLUMNS`] x [`COLUMNS`] columns and
//!   [`SLICES`] depth slices. A headset's two eyes share one: its axis is their mean direction, its sides are the
//!   widest of both eyes' frustum corner rays, and its apex is moved back until both eyes are inside.
//! - **Looked up by position:** the shader finds a pixel's column and slice from its anchor-relative position
//!   (lit.wgsl, `shade_at`), so one lookup serves either eye, one pass or two, and opaque and transparent surfaces
//!   alike. It reads no depth buffer.
//! - **Two masks:** each column and each slice has a bit per light that may touch it, and a pixel's lights are the bits
//!   set in both. One light's bits are thus the box round its sphere; two lights never mix. The size is fixed, so
//!   nothing overflows where lights crowd.
//! - **Never too tight:** a light's bits cover its whole reach, clamped to the grid's edge as the shader clamps a
//!   position. Too loose costs time, never a pixel.
//! - **Too wide to be a pyramid** (a side past [`WIDEST`], or eyes facing apart): every light gets every column, and
//!   only the slices tell them apart.

use glam::{DMat3, DVec3};
use pe_seams::Pos;

use crate::camera::Camera;
use crate::light_limit::Cells;
use crate::lights::{MAX_LIGHTS, Reach};
use crate::pose::offset_vec;

/// Columns along each side of the grid (lit.wgsl's `GRID_COLUMNS`).
pub(crate) const COLUMNS: usize = 16;
/// Depth slices (lit.wgsl's `GRID_SLICES`).
pub(crate) const SLICES: usize = 32;
/// 32-bit words in one mask (lit.wgsl's `MASK_WORDS`).
pub(crate) const MASK_WORDS: usize = MAX_LIGHTS / 32;
/// Masks in one grid: the columns, row after row, then the slices.
pub(crate) const MASKS: usize = COLUMNS * COLUMNS + SLICES;

/// The widest side a pyramid may have, from its axis: 80 degrees.
const WIDEST: f64 = 80.0 * std::f64::consts::PI / 180.0;
/// The slices' first and last bounds in near-plane distances: 0.25 m and 128 m at rig scale 1, and in proportion at any
/// other, since the near plane scales with the rig. The first slice also holds everything nearer, the last everything
/// farther.
const FIRST_BOUND: f64 = 12.5;
const LAST_BOUND: f64 = 6400.0;
/// How far, in columns and slices, a light's bits reach past its exact bounds: the shader's f32 position and `log2`.
const SLACK: f64 = 0.02;

/// Where the grid lies, as the shader takes it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GridPlace {
    /// Rows applied to `(position, 1)`: the column and the row coordinate, each times the depth, and the depth.
    pub rows: [[f32; 4]; 3],
    /// The slice of depth `w` is `log2(w) * scale + bias`, clamped.
    pub scale: f32,
    pub bias: f32,
}

/// One view's light grid.
#[derive(Clone, Debug)]
pub(crate) struct LightGrid {
    pub place: GridPlace,
    /// [`MASKS`] masks of [`MASK_WORDS`] words.
    pub masks: Vec<u32>,
    anchor: Pos,
    /// Anchor axes to the grid's: +X right, +Y up, +Z along the axis.
    turn: DMat3,
    apex: DVec3,
    /// The sides' slopes `[left, right, down, up]`; `None` when too wide.
    sides: Option<[f64; 4]>,
    scale: f64,
    bias: f64,
}

impl LightGrid {
    /// An empty grid for a view of `eyes` (at least one), for positions relative to `anchor`.
    pub fn new(eyes: &[Camera], anchor: Pos) -> LightGrid {
        let near = eyes[0].near.max(f64::MIN_POSITIVE);
        let scale = (SLICES - 2) as f64 / (LAST_BOUND / FIRST_BOUND).log2();
        let bias = 1.0 - (near * FIRST_BOUND).log2() * scale;
        // The mean of the eyes' directions. Eyes that cancel out keep the first one's, and are too wide anyway.
        let mean = |axis: DVec3| {
            let sum: DVec3 = eyes.iter().map(|e| e.pose.rot * axis).sum();
            sum.try_normalize().unwrap_or(eyes[0].pose.rot * axis)
        };
        let ahead = mean(DVec3::NEG_Z);
        let right = ahead.cross(mean(DVec3::Y)).try_normalize().unwrap_or_else(|| ahead.any_orthonormal_vector());
        let turn = DMat3::from_cols(right, right.cross(ahead), ahead).transpose();
        let at: Vec<DVec3> = eyes.iter().map(|e| turn * offset_vec(e.pose.pos - anchor)).collect();
        let sides = side_slopes(eyes, turn);
        let mid = at.iter().sum::<DVec3>() / at.len() as f64;
        // How far behind the anchor the apex must be for this eye to be inside every side.
        let back = |e: &DVec3| match sides {
            Some([l, r, d, u]) => {
                let (x, y) = (e.x - mid.x, e.y - mid.y);
                (x / l).max(x / r).max(y / d).max(y / u).max(0.0) - e.z
            }
            None => -e.z,
        };
        let apex = DVec3::new(mid.x, mid.y, -at.iter().map(back).fold(f64::NEG_INFINITY, f64::max));
        let row = |v: DVec3, c: f64| [v.x as f32, v.y as f32, v.z as f32, c as f32];
        let (x, y, z) = (turn.row(0), turn.row(1), turn.row(2));
        // column * depth = COLUMNS * (across - lo * depth) / (hi - lo), as one row over the position.
        let across = |axis: DVec3, from: f64, lo: f64, hi: f64| {
            let k = COLUMNS as f64 / (hi - lo);
            row((axis - z * lo) * k, (lo * apex.z - from) * k)
        };
        let rows = match sides {
            Some([l, r, d, u]) => [across(x, apex.x, l, r), across(y, apex.y, d, u), row(z, -apex.z)],
            None => [[0.0; 4], [0.0; 4], row(z, -apex.z)],
        };
        LightGrid {
            place: GridPlace { rows, scale: scale as f32, bias: bias as f32 },
            masks: vec![0; MASKS * MASK_WORDS],
            anchor,
            turn,
            apex,
            sides,
            scale,
            bias,
        }
    }

    /// The columns, rows and slices a light may touch.
    pub fn cells(&self, reach: &Reach) -> Cells {
        let all = (0, COLUMNS - 1);
        match *reach {
            Reach::Everywhere => Cells { cols: all, rows: all, slices: (0, SLICES - 1) },
            Reach::Sphere(centre, r) => {
                let c = self.turn * offset_vec(centre - self.anchor) - self.apex;
                let slices = (self.slice(c.z - r, -SLACK), self.slice(c.z + r, SLACK));
                let (cols, rows) = match self.sides {
                    Some([l, rt, d, u]) => (span(c.x, c.z, r, l, rt), span(c.y, c.z, r, d, u)),
                    None => (all, all),
                };
                Cells { cols, rows, slices }
            }
        }
    }

    /// Set light `i`'s bit in every column and slice of `c`.
    pub fn add(&mut self, i: usize, c: &Cells) {
        let (word, bit) = (i / 32, 1u32 << (i % 32));
        for row in c.rows.0..=c.rows.1 {
            for col in c.cols.0..=c.cols.1 {
                self.masks[(row * COLUMNS + col) * MASK_WORDS + word] |= bit;
            }
        }
        for s in c.slices.0..=c.slices.1 {
            self.masks[(COLUMNS * COLUMNS + s) * MASK_WORDS + word] |= bit;
        }
    }

    /// The slice of depth `w`, moved by `slack` slices. A depth at or behind the apex is in the first.
    fn slice(&self, w: f64, slack: f64) -> usize {
        // `as usize` takes a negative, and the log2 of 0 (minus infinity), to 0.
        ((w.max(0.0).log2() * self.scale + self.bias + slack) as usize).min(SLICES - 1)
    }
}

/// The slopes `[left, right, down, up]` of the pyramid holding every eye's frustum, or `None` when a side is wider than
/// [`WIDEST`]. A frustum's rays all lie between its corners', so the corners' slopes bound them.
fn side_slopes(eyes: &[Camera], turn: DMat3) -> Option<[f64; 4]> {
    // Each side leans outward at least a little, so there is always a place for the apex behind the eyes.
    let mut s = [-1e-2f64, 1e-2, -1e-2, 1e-2];
    for e in eyes {
        for x in [e.fov.left, e.fov.right] {
            for y in [e.fov.down, e.fov.up] {
                let ray = turn * (e.pose.rot * DVec3::new((x as f64).tan(), (y as f64).tan(), -1.0));
                if ray.z.is_nan() || ray.z <= 0.0 {
                    return None;
                }
                let (sx, sy) = (ray.x / ray.z, ray.y / ray.z);
                s = [s[0].min(sx), s[1].max(sx), s[2].min(sy), s[3].max(sy)];
            }
        }
    }
    s.iter().all(|v| v.abs() <= WIDEST.tan()).then_some(s)
}

/// The first and last column that a sphere may touch, in front of the apex: its centre `c` across and `w` deep from the
/// apex, its radius `r`, between the sides' slopes `lo` and `hi`.
fn span(c: f64, w: f64, r: f64, lo: f64, hi: f64) -> (usize, usize) {
    const LAST: usize = COLUMNS - 1;
    // The squared distance from the apex to where the two lines through it touch the sphere; none when it holds the
    // apex.
    let along2 = c * c + w * w - r * r;
    if along2.is_nan() || along2 <= r * r * 1e-6 {
        return (0, LAST);
    }
    let along = along2.sqrt();
    let column = |slope: f64, slack: f64| (((slope - lo) / (hi - lo) * COLUMNS as f64 + slack) as usize).min(LAST);
    // Each line's direction, (across, deep). One that points sideways or behind bounds nothing in front: the sphere
    // goes on past that edge of the grid, or, past both, isn't in front at all.
    let (low, high) = ((c * along - w * r, w * along + c * r), (c * along + w * r, w * along - c * r));
    let first = if low.1 > 0.0 {
        column(low.0 / low.1, -SLACK)
    } else if c > 0.0 {
        LAST
    } else {
        0
    };
    let last = if high.1 > 0.0 {
        column(high.0 / high.1, SLACK)
    } else if c < 0.0 {
        0
    } else {
        LAST
    };
    (first, last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{DepthRange, Fov};
    use crate::light_limit::Limits;
    use crate::lights::FrameLights;
    use crate::lights::testing::{Rng, at, light, lights_point, reach_of};
    use crate::pose::WorldPose;
    use glam::{DQuat, Vec3, Vec4};
    use pe_seams::LightKind;

    /// The column mask and the slice mask of an anchor-relative position, as lit.wgsl's `masks_at` finds them, in f32.
    fn masks_at(p: &GridPlace, world: Vec3) -> (usize, usize) {
        let row = |k: usize| Vec4::from(p.rows[k]).dot(world.extend(1.0));
        let w = row(2).max(1e-30);
        let across = |k: usize| (row(k) / w).clamp(0.0, COLUMNS as f32 - 0.5) as usize;
        let slice = (w.log2() * p.scale + p.bias).clamp(0.0, SLICES as f32 - 0.5) as usize;
        (across(1) * COLUMNS + across(0), COLUMNS * COLUMNS + slice)
    }

    fn eye(p: DVec3, rot: DQuat, fov: Fov, rig: f64) -> Camera {
        let mut c = Camera::placed(WorldPose { pos: at(p), rot }, fov, DepthRange::VR);
        c.near *= rig;
        c.far = c.far.map(|f| f * rig);
        c
    }

    /// Wherever a light gives a point in view any strength, the point's column and slice both have its bit: for one eye
    /// and for two canted ones, narrow and too wide for a pyramid, at rig scales from 0.01 to 100, with lights round
    /// the camera and far from it.
    #[test]
    fn a_lit_point_in_view_always_finds_its_light() {
        let mut rng = Rng(11);
        let (mut lit, mut wide, mut round_the_eye, mut small_columns, mut small) = (0, 0, 0, 0, 0);
        for trial in 0..6000 {
            let rig = 10f64.powf(rng.within(-2.0, 2.0));
            let (head, turn) = (rng.point(20.0), rng.turn());
            let most = if trial % 3 == 0 { 1.5 } else { 1.1 };
            let mut side = || rng.within(0.3, most) as f32;
            let fov = Fov { left: -side(), right: side(), up: side(), down: -side() };
            let mut eyes = vec![eye(head, turn, fov, rig)];
            if trial % 2 == 1 {
                let cant = rng.within(-0.1, 0.4);
                let apart = turn * DVec3::new(0.032, rng.within(-0.01, 0.01), rng.within(-0.01, 0.01)) * rig;
                eyes = vec![
                    eye(head - apart, turn * DQuat::from_rotation_y(cant), fov, rig),
                    eye(head + apart, turn * DQuat::from_rotation_y(-cant), fov, rig),
                ];
            }
            let kind = if rng.f() < 0.5 {
                LightKind::Point
            } else {
                let outer = rng.within(0.0, std::f64::consts::FRAC_PI_2) as f32;
                LightKind::Spot { inner_angle: outer * rng.f() as f32, outer_angle: outer }
            };
            let range = rng.within(0.1, 8.0) * rig;
            let far = if trial % 4 == 0 { range * 0.5 } else { 15.0 * rig };
            let l = light(head + rng.point(far), rng.turn(), kind, 1.0, range as f32);
            let anchor = eyes[0].pose.pos;
            let mut grid = LightGrid::new(&eyes, anchor);
            // The last word's highest bit.
            let i = MAX_LIGHTS - 1;
            grid.add(i, &grid.cells(&reach_of(&l)));
            let has = |mask: usize| (grid.masks[mask * MASK_WORDS + i / 32] >> (i % 32)) & 1 == 1;
            let away = offset_vec(l.pose.pos - anchor).length();
            wide += grid.sides.is_none() as u32;
            round_the_eye += (away < range) as u32;
            let in_view = eyes.iter().any(|e| e.volume().touches_sphere(l.pose.pos, range));
            if grid.sides.is_some() && in_view && away > 6.0 * range {
                small += 1;
                small_columns += (0..COLUMNS * COLUMNS).filter(|&m| has(m)).count();
            }
            for _ in 0..40 {
                let e = &eyes[(rng.f() * eyes.len() as f64) as usize];
                let z = e.near + rng.within(0.0, 25.0) * rig * rng.f();
                let x = rng.within((fov.left as f64).tan(), (fov.right as f64).tan()) * z;
                let y = rng.within((fov.down as f64).tan(), (fov.up as f64).tan()) * z;
                let p = offset_vec(e.pose.pos - Pos::ORIGIN) + e.pose.rot * DVec3::new(x, y, -z);
                if lights_point(&l, p) {
                    lit += 1;
                    let (column, slice) = masks_at(&grid.place, offset_vec(at(p) - anchor).as_vec3());
                    assert!(has(column), "trial {trial}: column {column} lacks {l:?} at {p:?}");
                    assert!(has(slice), "trial {trial}: slice {slice} lacks {l:?} at {p:?}");
                }
            }
        }
        // Each hard case was really met, and the bits aren't simply all set.
        let mean = small_columns as f64 / small as f64;
        eprintln!("{lit} lit points, {wide} wide, {round_the_eye} round the eye, {small} small at {mean:.1} columns");
        assert!(lit > 10_000, "{lit} lit points");
        assert!(wide > 200 && round_the_eye > 500, "{wide} too wide, {round_the_eye} round the eye");
        assert!(small > 50 && mean < 40.0, "a small light takes {mean:.1} of 256 columns ({small} lights)");
    }

    /// The masks split the view: lights at its two sides are in their own columns, near and far ones in their own
    /// slices.
    #[test]
    fn lights_apart_in_view_share_no_mask() {
        let cam = eye(DVec3::ZERO, DQuat::IDENTITY, Fov::symmetric(1.2, 1.0), 1.0);
        let lamp = |p: [f64; 3]| light(DVec3::from_array(p), DQuat::IDENTITY, LightKind::Point, 1.0, 0.3);
        let share = |a: [f64; 3], b: [f64; 3]| {
            let mut g = LightGrid::new(&[cam], cam.pose.pos);
            g.add(0, &g.cells(&reach_of(&lamp(a))));
            g.add(1, &g.cells(&reach_of(&lamp(b))));
            let both = |mut m: std::ops::Range<usize>| m.any(|k| g.masks[k * MASK_WORDS] == 3);
            (both(0..COLUMNS * COLUMNS), both(COLUMNS * COLUMNS..MASKS))
        };
        assert_eq!(share([-2.0, 0.0, -5.0], [2.0, 0.0, -5.0]), (false, true), "left and right");
        assert_eq!(share([0.0, -2.0, -5.0], [0.0, 2.0, -5.0]), (false, true), "below and above");
        assert_eq!(share([0.0, 0.0, -3.0], [0.0, 0.0, -9.0]), (true, false), "near and far");
    }

    /// A light with no end is in every mask; eyes facing apart fall back to slices alone.
    #[test]
    fn an_endless_light_is_in_every_mask() {
        let fov = Fov::symmetric(1.0, 1.0);
        let back = DQuat::from_rotation_y(std::f64::consts::PI);
        let (a, b) = (eye(DVec3::ZERO, DQuat::IDENTITY, fov, 1.0), eye(DVec3::ZERO, back, fov, 1.0));
        for eyes in [vec![a], vec![a, b]] {
            let mut g = LightGrid::new(&eyes, a.pose.pos);
            assert_eq!(g.sides.is_none(), eyes.len() == 2);
            g.add(33, &g.cells(&Reach::Everywhere));
            assert!((0..MASKS).all(|m| g.masks[m * MASK_WORDS + 1] == 2 && g.masks[m * MASK_WORDS] == 0));
            assert!(g.place.rows.iter().flatten().all(|v| v.is_finite()));
        }
    }

    /// Every point of a sphere in front of the apex is in the sphere's columns, wherever the sphere is: ahead, beside
    /// the apex with a part behind it, round it. One beside it doesn't take every column.
    #[test]
    fn a_sphere_s_columns_hold_all_of_it_in_front() {
        let mut rng = Rng(5);
        let (mut checked, mut beside, mut columns) = (0, 0, 0);
        for trial in 0..200_000 {
            let (lo, hi) = (-rng.within(0.01, 5.0), rng.within(0.01, 5.0));
            let (c, w, r) = (rng.within(-10.0, 10.0), rng.within(-4.0, 10.0), rng.within(0.01, 6.0));
            let (first, last) = span(c, w, r, lo, hi);
            if w.abs() < r && c.hypot(w) > r * 1.01 {
                beside += 1;
                columns += last + 1 - first;
            }
            for k in 0..12 {
                // Half of them on the rim, where the bounds are.
                let (a, d) = (rng.within(0.0, std::f64::consts::TAU), if k % 2 == 0 { r } else { r * rng.f() });
                let (x, z) = (c + d * a.sin(), w + d * a.cos());
                if z > 1e-9 {
                    let at = ((x / z - lo) / (hi - lo) * COLUMNS as f64).clamp(0.0, COLUMNS as f64 - 0.5) as usize;
                    checked += 1;
                    assert!((first..=last).contains(&at), "trial {trial}: column {at} of {first}..={last}");
                }
            }
        }
        let mean = columns as f64 / beside as f64;
        eprintln!("{checked} points, {beside} spheres beside the apex, at {mean:.1} columns");
        assert!(checked > 1_000_000 && beside > 10_000, "{checked} points, {beside} beside the apex");
        assert!(mean < 13.0, "one beside the apex takes {mean:.1} of 16 columns");
    }

    /// The limits hold: at most the setting's lights and the masks' bits, and no more lights without an end than an
    /// average pixel may have.
    #[test]
    fn the_pick_keeps_to_its_limits() {
        let cam = eye(DVec3::ZERO, DQuat::IDENTITY, Fov::symmetric(1.0, 1.0), 1.0);
        let lamps = |n: usize, range: f32| -> Vec<_> {
            (0..n).map(|_| light(DVec3::new(0.27, 0.27, -4.0), DQuat::IDENTITY, LightKind::Point, 1.0, range)).collect()
        };
        let view = |l: &[crate::scene::LightItem], lights| {
            FrameLights::new(l, cam.pose.pos).for_view(&[cam], Limits { lights, load: 16 }, None)
        };
        for n in [1, 16, 17, 300] {
            let v = view(&lamps(n, 0.2), MAX_LIGHTS);
            assert_eq!((v.lights.len(), v.left_out), (n.min(MAX_LIGHTS), n - n.min(MAX_LIGHTS)));
            assert!(v.grid.is_some() || n <= 16, "{n} lights");
        }
        assert_eq!(view(&lamps(300, 0.2), 40).lights.len(), 40, "the setting's limit");
        assert_eq!(view(&lamps(300, 0.2), 9999).lights.len(), MAX_LIGHTS, "never past the masks' bits");
        let v = view(&lamps(100, 0.0), MAX_LIGHTS);
        assert_eq!((v.lights.len(), v.left_out, v.load), (16, 84, 16.0), "endless lights");
    }
}
