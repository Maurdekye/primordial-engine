//! Stand-ins for far cells (render.md 6, "Far things"): one simplified model of everything that lies in a cell of the
//! world, drawn in place of it once the model's steps are too small to see.
//!
//! - **A picture then costs its pixels,** not the things in view: a cell twice as far is taken in a cell twice as wide.
//! - **Never missing, doubled or in its old place:** a stand-in holds only things that have been at rest for a while.
//!   As one of them changes, every stand-in it is in is gone, from that picture on (instances.rs).
//! - A 16 m cell's stand-in is made of the things in it; a larger one's of the at most 8 within it.

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use glam::{DVec3, Vec3};

use crate::instances::Instance;
use crate::simpler::{Look, Triangle, snapped};

/// A stand-in's steps across its cell.
pub(crate) const STEPS: f64 = 64.0;
/// The most triangles a stand-in has: it is made coarser until it has no more.
pub(crate) const MOST: usize = 8_192;
/// A stand-in takes over once its step covers less than this many pixels, and gives way again over the second: whoever
/// stands just there doesn't see it change back and forth.
pub(crate) const TAKES_OVER_PX: f64 = 3.0;
pub(crate) const GIVES_WAY_PX: f64 = 3.6;
/// A cell with fewer things than this is drawn as they are, unless a larger one is taken as a whole.
pub(crate) const FEW: u32 = 8;

/// scene.wgsl's `FarIn`: a corner of a triangle. Three of the same look and normal are one.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, PartialEq, Eq)]
pub(crate) struct Corner {
    /// In steps from the cell's middle; then the metalness, of 127.
    at: [i8; 4],
    /// Of 127; then the roughness.
    normal: [i8; 4],
    /// The square roots of the colour, of 255.
    color: [u8; 4],
    /// The glow against its largest part, and that one's size: see [`pack_glow`].
    glow: [u8; 4],
}

/// One simplified model, with places in steps from its cell's middle.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct StandIn {
    pub step: f32,
    pub corners: Vec<Corner>,
    /// What it stands for, for the tests.
    #[cfg(test)]
    pub holds: Vec<pe_seams::ObjectId>,
}

#[cfg(test)]
impl StandIn {
    /// How many of its corners are pure red.
    pub fn reds(&self) -> usize {
        self.corners.iter().filter(|c| c.color == [255, 0, 0, 255]).count()
    }
}

/// What a stand-in is made of.
pub(crate) enum Part {
    /// A model where and as large as the instance says, from the cell's middle.
    Thing(Arc<[Triangle]>, Instance),
    /// Another stand-in, its cell's middle from this one's.
    Cell(Arc<StandIn>, DVec3),
}

/// One model for all of `parts`, on steps of `step` metres or, if it would have too many triangles, on coarser ones.
pub(crate) fn stand_in(parts: &[Part], step: f32) -> StandIn {
    let mut step = step;
    loop {
        // Each time from the parts, so the moves of two steps don't add up.
        let made = snapped(parts.iter().flat_map(triangles), step);
        if made.len() <= MOST || !step.is_finite() {
            return StandIn {
                step,
                corners: made.iter().flat_map(|t| pack(t, step)).collect(),
                #[cfg(test)]
                holds: Vec::new(),
            };
        }
        step *= 2.0;
    }
}

fn triangles(part: &Part) -> Box<dyn Iterator<Item = Triangle> + '_> {
    match part {
        Part::Thing(model, i) => {
            let [x, y, z] = i.model.map(|[a, b, c, _]| Vec3::new(a, b, c));
            let t = Vec3::new(i.model[0][3], i.model[1][3], i.model[2][3]);
            // The normal's way: M S^-2, as scene.wgsl's.
            let n = [x, y, z].map(|c| c / c.length_squared().max(1e-30));
            let look = [
                i.color[0],
                i.color[1],
                i.color[2],
                i.params[0],
                i.emissive_rough[0],
                i.emissive_rough[1],
                i.emissive_rough[2],
                i.emissive_rough[3],
            ];
            Box::new(model.iter().map(move |m| Triangle {
                at: m.at.map(|p| t + x * p.x + y * p.y + z * p.z),
                normal: (n[0] * m.normal.x + n[1] * m.normal.y + n[2] * m.normal.z).normalize_or(m.normal),
                look,
            }))
        }
        Part::Cell(s, middle) => {
            let middle = middle.as_vec3();
            Box::new(s.corners.as_chunks::<3>().0.iter().map(move |c| unpack(c, s.step, middle)))
        }
    }
}

fn unit(x: f32) -> i8 {
    (x.clamp(-1.0, 1.0) * 127.0).round() as i8
}

fn byte(x: f32) -> u8 {
    (x.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A glow up to 2^8, from 2^-8 on: its parts against the largest, and that one's exponent.
fn pack_glow(g: [f32; 3]) -> [u8; 4] {
    let most = g.into_iter().fold(0f32, f32::max);
    if most.is_nan() || most < 1.0 / 256.0 {
        return [0; 4];
    }
    let g = g.map(|x| byte(x / most));
    [g[0], g[1], g[2], byte((most.log2() + 8.0) / 16.0)]
}

fn unpack_glow(g: [u8; 4]) -> [f32; 3] {
    let most = (f32::from(g[3]) / 255.0 * 16.0 - 8.0).exp2();
    [g[0], g[1], g[2]].map(|x| f32::from(x) / 255.0 * most)
}

fn pack(t: &Triangle, step: f32) -> [Corner; 3] {
    let l: &Look = &t.look;
    let normal = [unit(t.normal.x), unit(t.normal.y), unit(t.normal.z), unit(l[7])];
    let c = |x: f32| byte(x.max(0.0).sqrt());
    let color = [c(l[0]), c(l[1]), c(l[2]), 255];
    let glow = pack_glow([l[4], l[5], l[6]]);
    t.at.map(|p| {
        // Things reach out of their cell by half of it at most: 64 steps from the middle.
        let p = (p / step).round().clamp(Vec3::splat(-127.0), Vec3::splat(127.0));
        Corner { at: [p.x as i8, p.y as i8, p.z as i8, unit(l[3])], normal, color, glow }
    })
}

fn unpack(c: &[Corner; 3], step: f32, middle: Vec3) -> Triangle {
    let at = |k: usize| {
        let [x, y, z, _] = c[k].at.map(f32::from);
        middle + Vec3::new(x, y, z) * step
    };
    let n = c[0].normal.map(|x| f32::from(x) / 127.0);
    let color = c[0].color.map(|x| (f32::from(x) / 255.0).powi(2));
    let glow = unpack_glow(c[0].glow);
    let metal = f32::from(c[0].at[3]) / 127.0;
    Triangle {
        at: [at(0), at(1), at(2)],
        normal: Vec3::new(n[0], n[1], n[2]).normalize_or(Vec3::Y),
        look: [color[0], color[1], color[2], metal, glow[0], glow[1], glow[2], n[3]],
    }
}

/// How [`Corner`]s and the stand-ins' places are read: a corner each, and per stand-in its cell's middle from the
/// anchor and its step.
pub(crate) const LAYOUTS: [Option<wgpu::VertexBufferLayout<'static>>; 2] = [
    Some(wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Corner>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &wgpu::vertex_attr_array![0 => Sint8x4, 1 => Snorm8x4, 2 => Unorm8x4, 3 => Unorm8x4],
    }),
    Some(wgpu::VertexBufferLayout {
        array_stride: 16,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &wgpu::vertex_attr_array![4 => Float32x4],
    }),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lights::testing::Rng;
    use crate::simpler::cube;

    fn thing(at: Vec3, half: Vec3, color: [f32; 3], glow: f32) -> Part {
        let model = [[half.x, 0.0, 0.0, at.x], [0.0, half.y, 0.0, at.y], [0.0, 0.0, half.z, at.z]];
        let look = Instance {
            model,
            color: [color[0], color[1], color[2], 1.0],
            emissive_rough: [glow, 0.0, 0.0, 0.7],
            params: [0.25, 0.0, 0.0, 0.0],
        };
        Part::Thing(cube(Vec3::ZERO, Vec3::ONE).into(), look)
    }

    fn all(s: &StandIn) -> Vec<Triangle> {
        s.corners.as_chunks::<3>().0.iter().map(|c| unpack(c, s.step, Vec3::ZERO)).collect()
    }

    /// One thing on the grid comes back as it went in, but for the bytes' rounding.
    #[test]
    fn a_stand_in_has_the_look_and_place_of_what_it_stands_for() {
        let s = stand_in(&[thing(Vec3::new(1.0, 2.0, -3.0), Vec3::new(2.0, 0.5, 1.0), [0.8, 0.02, 0.3], 20.0)], 0.25);
        let t = all(&s);
        assert_eq!((t.len(), s.step), (12, 0.25));
        for t in &t {
            let want = [0.8, 0.02, 0.3, 0.25, 20.0, 0.0, 0.0, 0.7];
            for (a, b) in t.look.iter().zip(want) {
                assert!((a - b).abs() <= 0.006 + b * 0.03, "{:?}", t.look);
            }
            for p in t.at {
                let d = (p - Vec3::new(1.0, 2.0, -3.0)).abs();
                assert!((d - Vec3::new(2.0, 0.5, 1.0)).abs().max_element() < 1e-5, "{p:?}");
            }
            assert!((t.at[1] - t.at[0]).cross(t.at[2] - t.at[0]).dot(t.normal) > 0.0);
        }
    }

    /// Cells within cells: the colour and the covered area of many small things are still there three cells up.
    #[test]
    fn a_stand_in_of_stand_ins_keeps_the_area_and_the_colour() {
        let mut rng = Rng(4);
        let mut heap = |n: usize| -> Vec<Part> {
            let part = |_| {
                let half = Vec3::new(0.2, 0.3, 0.25);
                thing(
                    rng.point(7.0).as_vec3(),
                    half,
                    if rng.f() < 0.5 { [1.0, 0.0, 0.0] } else { [0.0, 0.0, 1.0] },
                    0.0,
                )
            };
            (0..n).map(part).collect()
        };
        let area = |t: &[Triangle]| -> (f32, f32) {
            t.iter().fold((0.0, 0.0), |(a, red), t| {
                let up = ((t.at[1] - t.at[0]).cross(t.at[2] - t.at[0]).y / 2.0).max(0.0);
                (a + up, red + up * t.look[0])
            })
        };
        let mut cells: Vec<Arc<StandIn>> = Vec::new();
        let (mut before, mut red) = (0.0, 0.0);
        for _ in 0..64 {
            let parts = heap(60);
            let t: Vec<Triangle> = parts.iter().flat_map(triangles).collect();
            let (a, r) = area(&t);
            (before, red) = (before + a, red + r);
            cells.push(Arc::new(stand_in(&parts, 0.25)));
        }
        let mut step = 0.25;
        while cells.len() > 1 {
            step *= 2.0;
            // Eight around each new middle, a quarter of the new cell away from it.
            let off = |k: usize| {
                DVec3::new(((k & 1) * 2) as f64 - 1.0, ((k >> 1 & 1) * 2) as f64 - 1.0, ((k >> 2) * 2) as f64 - 1.0)
                    * f64::from(step)
                    * STEPS
                    / 4.0
            };
            let next = |c: &[Arc<StandIn>]| {
                let parts: Vec<Part> = c.iter().enumerate().map(|(k, s)| Part::Cell(s.clone(), off(k))).collect();
                Arc::new(stand_in(&parts, step))
            };
            cells = cells.chunks(8).map(next).collect();
        }
        let (a, r) = area(&all(&cells[0]));
        assert!((0.75..1.25).contains(&(a / before)), "{a} of {before}");
        assert!((0.75..1.25).contains(&(r / red)), "{r} of {red} red");
    }

    /// However much lies in a cell, its stand-in has no more than so many triangles.
    #[test]
    fn a_full_cell_has_a_stand_in_of_a_bounded_size() {
        let mut rng = Rng(9);
        let parts: Vec<Part> =
            (0..10_000).map(|_| thing(rng.point(8.0).as_vec3(), Vec3::splat(0.3), [0.5; 3], 0.0)).collect();
        let start = std::time::Instant::now();
        let s = stand_in(&parts, 0.25);
        eprintln!("10,000 things: {} triangles, steps of {} m, {:?}", s.corners.len() / 3, s.step, start.elapsed());
        assert!(s.corners.len() / 3 <= MOST && s.corners.len() / 3 > 500);
        assert!(s.step > 0.25);
    }

    #[test]
    fn a_glow_keeps_its_size() {
        for g in [[0.0; 3], [0.01, 0.0, 0.005], [1.0, 0.5, 0.25], [200.0, 3.0, 100.0]] {
            let back = unpack_glow(pack_glow(g));
            let most = g.into_iter().fold(0f32, f32::max);
            for k in 0..3 {
                assert!((back[k] - g[k]).abs() <= most * 0.03 + 0.004, "{g:?} {back:?}");
            }
        }
    }
}
