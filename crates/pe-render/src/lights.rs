//! Which lights a view draws with (render.md 6): the world's lights posed for the frame, then picked per view.
//!
//! - **The key light** is the scene's first directional light; it alone casts a shadow. The rest are point and spot
//!   lights and any further directional ones.
//! - **A view picks its own lights:** those that can reach it, best first (brightest and nearest), up to the settings'
//!   limits and [`MAX_LIGHTS`] (light_limit.rs). A light whose reach lies wholly outside the view never takes a place
//!   from one that lights it. Both eyes of a headset are one view: a light that reaches either eye is drawn for both.
//! - **Two ways to shade:** with every light at every pixel, or through a grid (light_grid.rs) that gives each pixel
//!   only the lights that may reach it ([`grid_pays`]).
//! - A light out of reach changes no pixel: past its range, and outside its cone, a light adds exactly nothing
//!   (lit.wgsl's `window` and the cone's `smoothstep`).

use bytemuck::{Pod, Zeroable};
use glam::{DVec3, Vec3};
use pe_seams::{LightKind, ObjectId, Offset, Pos};

use crate::camera::{Camera, ViewVolume};
use crate::light_grid::LightGrid;
use crate::light_limit::{Candidate, Cells, LightKey, LightMemory, Limits, load_of, strengths};
use crate::pose::offset_vec;
use crate::scene::LightItem;

/// The most lights a view draws with, besides the key light: a bit each in the grid's masks.
pub(crate) const MAX_LIGHTS: usize = 256;
/// The most lights a view can be shaded with without a grid: its uniforms hold this many.
pub(crate) const FEW_LIGHTS: usize = 16;
/// Fewer lights than this are always shaded without a grid.
const GRID_FROM: usize = 4;
/// Up to [`FEW_LIGHTS`] lights go through a grid when that leaves an average pixel with less than this share of them:
/// each costs more there, for finding it.
const GRID_SHARE: f32 = 0.7;

/// Whether `count` lights, `load` of them to an average pixel, are shaded faster through a grid.
fn grid_pays(count: usize, load: f32) -> bool {
    count > FEW_LIGHTS || (count >= GRID_FROM && load < GRID_SHARE * count as f32)
}

/// lit.wgsl's `GpuLight`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub(crate) struct GpuLight {
    pub pos_range: [f32; 4],
    pub color_kind: [f32; 4],
    pub dir_outer: [f32; 4],
    pub inner: [f32; 4],
}

/// The space a light can reach.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Reach {
    Everywhere,
    /// A sphere holding all of it: centre and radius in metres.
    Sphere(Pos, f64),
}

/// A light other than the key, posed for the frame.
#[derive(Clone, Copy, Debug)]
struct Posed {
    key: LightKey,
    gpu: GpuLight,
    /// Where it stands; `None` for a directional light, which outranks every other.
    at: Option<Pos>,
    intensity: f64,
    reach: Reach,
}

/// A frame's lights, before any view picks from them.
#[derive(Clone, Debug)]
pub(crate) struct FrameLights {
    /// The key light's direction of travel and colour, when the scene has a directional light.
    pub key: Option<(Vec3, Vec3)>,
    rest: Vec<Posed>,
    /// What the lights' positions are relative to.
    anchor: Pos,
}

/// The lights one view draws with.
#[derive(Clone, Debug, Default)]
pub(crate) struct ViewLights {
    /// Best first.
    pub lights: Vec<GpuLight>,
    /// How many more could reach the view, but were left out by its limits.
    pub left_out: usize,
    /// The most of them an average pixel is shaded with; 0 when they are too few to measure.
    pub load: f32,
    /// Which part of the view each light may touch, when it is shaded through a grid.
    pub grid: Option<LightGrid>,
}

#[cfg(test)]
impl ViewLights {
    /// The same lights, each with its bit in every mask.
    pub fn everywhere(mut self) -> ViewLights {
        if let Some(grid) = &mut self.grid {
            let all = grid.cells(&Reach::Everywhere);
            (0..self.lights.len()).for_each(|i| grid.add(i, &all));
        }
        self
    }
}

impl FrameLights {
    /// The scene's lights, their positions relative to the frame's `anchor`.
    pub fn new(lights: &[LightItem], anchor: Pos) -> FrameLights {
        let mut out = FrameLights { key: None, rest: Vec::new(), anchor };
        for (i, l) in lights.iter().enumerate() {
            let dir = (l.pose.rot * DVec3::NEG_Z).normalize();
            let color = Vec3::from(l.light.color) * l.light.intensity;
            let (kind, outer, inner) = match l.light.kind {
                LightKind::Directional if out.key.is_none() => {
                    out.key = Some((dir.as_vec3(), color));
                    continue;
                }
                LightKind::Directional => (2.0, -1.0, -1.0),
                LightKind::Point => (0.0, -1.0, -1.0),
                LightKind::Spot { inner_angle, outer_angle } => {
                    let (outer, inner) = spot_edges(inner_angle, outer_angle);
                    (1.0, outer, inner)
                }
            };
            let rel = offset_vec(l.pose.pos - anchor);
            let directional = matches!(l.light.kind, LightKind::Directional);
            out.rest.push(Posed {
                key: (l.id, if l.id == ObjectId::NONE { i as u32 } else { 0 }),
                gpu: GpuLight {
                    pos_range: [rel.x as f32, rel.y as f32, rel.z as f32, l.light.range],
                    color_kind: [color.x, color.y, color.z, kind],
                    dir_outer: [dir.x as f32, dir.y as f32, dir.z as f32, outer],
                    inner: [inner, 0.0, 0.0, 0.0],
                },
                at: (!directional).then_some(l.pose.pos),
                intensity: l.light.intensity as f64,
                reach: reach(l, dir),
            });
        }
        out
    }

    /// The lights a view of `eyes` (one camera, or a headset's two) draws with, best first by the first eye. `memory`:
    /// the view's own, from its last frame; `None` for a picture on its own.
    pub fn for_view(&self, eyes: &[Camera], most: Limits, mut memory: Option<&mut LightMemory>) -> ViewLights {
        let Some(first) = eyes.first() else { return ViewLights::default() };
        let most = Limits { lights: most.lights.min(MAX_LIGHTS), ..most };
        let volumes: Vec<ViewVolume> = eyes.iter().map(Camera::volume).collect();
        let mut reaching: Vec<(f64, &Posed)> = self
            .rest
            .iter()
            .filter(|l| match l.reach {
                Reach::Everywhere => true,
                Reach::Sphere(c, r) => volumes.iter().any(|v| v.touches_sphere(c, r)),
            })
            .map(|l| (l.score(first.pose.pos), l))
            .collect();
        // Stable, so equal scores keep the scene's order from frame to frame.
        reaching.sort_by(|a, b| b.0.total_cmp(&a.0));
        let count = reaching.len();
        // So few that all fit, whatever they reach, and every one the view remembers is at full strength: one left out
        // or fading must still come in by steps.
        let all_fit =
            count <= FEW_LIGHTS.min(most.lights).min(most.load as usize) && memory.as_ref().is_none_or(|m| m.settled());
        if all_fit && let Some(m) = &mut memory {
            m.all_drawn(reaching.iter().map(|(_, l)| l.key));
        }
        if all_fit && count < GRID_FROM {
            return ViewLights { lights: reaching.iter().map(|(_, l)| l.gpu).collect(), ..Default::default() };
        }

        let mut grid = LightGrid::new(eyes, self.anchor);
        let cells: Vec<Cells> = reaching.iter().map(|(_, l)| grid.cells(&l.reach)).collect();
        let (strength, load) = if all_fit {
            (vec![1.0; count], load_of(cells.iter().copied()))
        } else {
            let lights = reaching.iter().zip(&cells);
            let lights: Vec<Candidate> =
                lights.map(|((score, l), &cells)| Candidate { key: l.key, score: *score, cells }).collect();
            strengths(&lights, most, memory)
        };
        let mut view = ViewLights { load, ..Default::default() };
        let mut drawn = Vec::with_capacity(count);
        for (((_, l), cells), s) in reaching.iter().zip(&cells).zip(strength) {
            if s > 0.0 {
                let mut gpu = l.gpu;
                // Eased, since the eye sees the first steps out of the dark best.
                gpu.color_kind[..3].iter_mut().for_each(|c| *c *= s * s);
                view.lights.push(gpu);
                drawn.push(*cells);
            }
        }
        view.left_out = count - drawn.len();
        if grid_pays(drawn.len(), load) {
            drawn.iter().enumerate().for_each(|(i, c)| grid.add(i, c));
            view.grid = Some(grid);
        }
        view
    }
}

impl Posed {
    /// How much this light matters seen from `eye`: its intensity over the squared distance.
    fn score(&self, eye: Pos) -> f64 {
        self.at.map_or(f64::MAX, |at| self.intensity / offset_vec(at - eye).length_squared().max(1.0))
    }
}

/// The space `l` reaches, `dir` its direction of travel. A range of 0 or less has no end (lit.wgsl's `window`), and
/// one that isn't a number is taken the same way, so it is never dropped for a bound it doesn't have.
fn reach(l: &LightItem, dir: DVec3) -> Reach {
    let range = l.light.range as f64;
    if matches!(l.light.kind, LightKind::Directional) || range.is_nan() || range <= 0.0 {
        return Reach::Everywhere;
    }
    // A hair over the range, for the rounding between here and the shader's f32 distance.
    let range = range * (1.0 + 1e-3) + 1e-3;
    let whole = Reach::Sphere(l.pose.pos, range);
    let LightKind::Spot { outer_angle, .. } = l.light.kind else { return whole };
    // The smallest sphere round a cone of half-angle `a` and slant `range`: for a narrow cone it passes through the tip
    // and the rim; for a wide one it is centred on the rim's plane.
    let a = (outer_angle as f64 + 1e-3).clamp(0.0, std::f64::consts::FRAC_PI_2);
    let (along, radius) = if a <= std::f64::consts::FRAC_PI_4 {
        let r = range / (2.0 * a.cos());
        (r, r)
    } else {
        (range * a.cos(), range * a.sin())
    };
    match l.pose.pos.checked_add(Offset((dir * along).to_array())) {
        Ok(c) => Reach::Sphere(c, radius * (1.0 + 1e-3)),
        Err(_) => whole,
    }
}

/// The sphere `l` can light, its middle and radius; `None` for a light without an end to its reach.
pub(crate) fn reach_of(l: &LightItem) -> Option<(Pos, f64)> {
    match reach(l, (l.pose.rot * DVec3::NEG_Z).normalize()) {
        Reach::Everywhere => None,
        Reach::Sphere(c, r) => Some((c, r)),
    }
}

/// The gap the shader's cone falloff keeps between its edges' cosines.
const SPOT_EDGE_GAP: f32 = 1e-4;

/// A spot light's cone as the shader's `smoothstep(outer, inner, cos)` takes it: the cosines of the outer and inner
/// angles, the inner at least [`SPOT_EDGE_GAP`] above the outer. WGSL leaves `smoothstep` undefined for equal edges
/// (a NaN on some GPUs), and pe-world allows a hard-edged cone, inner == outer, down to 0 == 0. The cone keeps its
/// outer edge; a hard edge becomes a 1e-4 ramp inside it.
fn spot_edges(inner_angle: f32, outer_angle: f32) -> (f32, f32) {
    let outer = outer_angle.cos();
    (outer, inner_angle.cos().max(outer + SPOT_EDGE_GAP))
}

/// What this module's tests and the grid's share.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::pose::WorldPose;
    use glam::DQuat;
    use pe_seams::Light;

    /// The space `l` reaches.
    pub fn reach_of(l: &LightItem) -> Reach {
        reach(l, (l.pose.rot * DVec3::NEG_Z).normalize())
    }

    /// WGSL's smoothstep, as lit.wgsl uses it for the cone.
    pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
        let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    pub fn at(p: DVec3) -> Pos {
        Pos::ORIGIN.checked_add(Offset(p.to_array())).unwrap()
    }

    pub fn light(p: DVec3, rot: DQuat, kind: LightKind, intensity: f32, range: f32) -> LightItem {
        let light = Light { kind, color: [1.0; 3], intensity, range };
        LightItem { id: ObjectId::NONE, pose: WorldPose { pos: at(p), rot }, light }
    }

    /// A small deterministic generator (splitmix64), uniform in [0, 1).
    pub struct Rng(pub u64);

    impl Rng {
        pub fn f(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }

        pub fn within(&mut self, a: f64, b: f64) -> f64 {
            a + (b - a) * self.f()
        }

        pub fn point(&mut self, r: f64) -> DVec3 {
            DVec3::new(self.within(-r, r), self.within(-r, r), self.within(-r, r))
        }

        pub fn turn(&mut self) -> DQuat {
            let axis = self.point(1.0).try_normalize().unwrap_or(DVec3::Y);
            DQuat::from_axis_angle(axis, self.within(0.0, std::f64::consts::TAU))
        }
    }

    /// Whether the shader's falloff gives `l` any strength at `p` (lit.wgsl, `shade_at`).
    pub fn lights_point(l: &LightItem, p: DVec3) -> bool {
        let d = offset_vec(l.pose.pos - at(p)).as_vec3();
        let dist = d.length();
        if l.light.range > 0.0 && dist >= l.light.range {
            return false;
        }
        match l.light.kind {
            LightKind::Spot { inner_angle, outer_angle } => {
                let (outer, inner) = spot_edges(inner_angle, outer_angle);
                let dir = (l.pose.rot * DVec3::NEG_Z).as_vec3();
                smoothstep(outer, inner, (-d / dist.max(1e-4)).dot(dir)) > 0.0
            }
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::camera::{DepthRange, Fov};
    use crate::pose::WorldPose;
    use glam::DQuat;

    /// A hard-edged spot (inner == outer, 0 == 0 too) keeps its edges apart, so the falloff is defined everywhere;
    /// a soft one is unchanged.
    #[test]
    fn spot_edges_never_meet() {
        for a in [0.0f32, 0.1, 0.5, 1.0, std::f32::consts::FRAC_PI_2] {
            let (outer, inner) = spot_edges(a, a);
            assert!(inner - outer >= SPOT_EDGE_GAP * 0.99, "angle {a}: {outer} {inner}");
            for cd in [-1.0f32, 0.0, outer - 1e-3, outer, outer + 5e-5, inner, 1.0] {
                assert!(smoothstep(outer, inner, cd).is_finite(), "angle {a}, cos {cd}");
            }
            assert_eq!(smoothstep(outer, inner, outer - 1e-3), 0.0, "outside the cone: dark");
        }
        assert_eq!(spot_edges(0.2, 0.6), (0.6f32.cos(), 0.2f32.cos()), "a soft cone as it was");
    }

    /// The lights a view picks with no memory, at most `lights` of them.
    fn pick(all: &[LightItem], eyes: &[Camera], lights: usize) -> ViewLights {
        FrameLights::new(all, eyes[0].pose.pos).for_view(eyes, Limits { lights, load: 16 }, None)
    }

    fn camera(p: DVec3, rot: DQuat, fov: Fov) -> Camera {
        Camera::placed(WorldPose { pos: at(p), rot }, fov, DepthRange::DESKTOP)
    }

    /// Every light that gives a point in view any strength is picked, for one camera and for two canted eyes. Points
    /// are drawn inside the views, so each trial that lights one is a real case.
    #[test]
    fn a_light_that_reaches_a_point_in_view_is_never_left_out() {
        let mut rng = Rng(7);
        let (mut lit, mut dropped) = (0, 0);
        for trial in 0..4000 {
            let (head, turn) = (rng.point(20.0), rng.turn());
            let fov = Fov {
                left: -rng.within(0.3, 1.2) as f32,
                right: rng.within(0.3, 1.2) as f32,
                up: rng.within(0.3, 1.2) as f32,
                down: -rng.within(0.3, 1.2) as f32,
            };
            let mut eyes = vec![camera(head, turn, fov)];
            if trial % 2 == 1 {
                let cant = rng.within(0.0, 0.3);
                let apart = turn * DVec3::X * rng.within(0.05, 1.0);
                eyes = vec![
                    camera(head - apart, turn * DQuat::from_rotation_y(cant), fov),
                    camera(head + apart, turn * DQuat::from_rotation_y(-cant), fov),
                ];
            }
            let kind = if rng.f() < 0.5 {
                LightKind::Point
            } else {
                let outer = rng.within(0.0, std::f64::consts::FRAC_PI_2) as f32;
                LightKind::Spot { inner_angle: outer * rng.f() as f32, outer_angle: outer }
            };
            let range = rng.within(0.2, 12.0) as f32;
            let l = light(head + rng.point(15.0), rng.turn(), kind, 1.0, range);
            let picked = pick(&[l], &eyes, MAX_LIGHTS).lights.len() == 1;
            dropped += !picked as u32;
            for _ in 0..40 {
                let eye = &eyes[(rng.f() * eyes.len() as f64) as usize];
                let z = eye.near + rng.within(0.0, 30.0);
                let x = rng.within((fov.left as f64).tan(), (fov.right as f64).tan()) * z;
                let y = rng.within((fov.down as f64).tan(), (fov.up as f64).tan()) * z;
                let p = offset_vec(eye.pose.pos - Pos::ORIGIN) + eye.pose.rot * DVec3::new(x, y, -z);
                if lights_point(&l, p) {
                    lit += 1;
                    assert!(picked, "trial {trial}: {l:?} lights {p:?} but was left out");
                }
            }
        }
        // The test would pass on a cull that does nothing, or on points no light reaches.
        assert!(lit > 2000, "{lit} lit points");
        assert!(dropped > 500, "{dropped} lights left out");
    }

    /// Bright lights behind the camera don't take the places of a dim one in front of it; a light with no range
    /// reaches everywhere, wherever it stands.
    #[test]
    fn lights_out_of_reach_take_no_place() {
        let cam = camera(DVec3::ZERO, DQuat::IDENTITY, Fov::symmetric(1.0, 1.0));
        let mut all: Vec<LightItem> = (0..20)
            .map(|i| light(DVec3::new(i as f64, 0.0, 9.0), DQuat::IDENTITY, LightKind::Point, 100.0, 4.0))
            .collect();
        all.push(light(DVec3::new(0.0, 0.0, -5.0), DQuat::IDENTITY, LightKind::Point, 1.0, 3.0));
        let v = pick(&all, &[cam], 16);
        assert_eq!((v.lights.len(), v.left_out), (1, 0));
        assert_eq!(v.lights[0].pos_range, [0.0, 0.0, -5.0, 3.0]);
        for range in [0.0, -1.0] {
            let behind = light(DVec3::new(0.0, 0.0, 50.0), DQuat::IDENTITY, LightKind::Point, 1.0, range);
            assert_eq!(pick(&[behind], &[cam], 16).lights.len(), 1, "range {range}");
        }
    }

    /// Each view picks for itself: two cameras back to back each get the lights before them, and past the limit the
    /// best are kept, a directional light first, then the brightest for their distance.
    #[test]
    fn each_view_picks_its_own_lights_best_first() {
        let turn = DQuat::from_rotation_y(std::f64::consts::PI);
        let fov = Fov::symmetric(1.0, 1.0);
        let (ahead, back) = (camera(DVec3::ZERO, DQuat::IDENTITY, fov), camera(DVec3::ZERO, turn, fov));
        let mut all: Vec<LightItem> = (1..=20)
            .map(|i| light(DVec3::new(0.0, 0.0, -5.0), DQuat::IDENTITY, LightKind::Point, i as f32, 2.0))
            .collect();
        all.push(light(DVec3::new(0.0, 0.0, 5.0), DQuat::IDENTITY, LightKind::Point, 99.0, 2.0));
        let sun = light(DVec3::ZERO, DQuat::IDENTITY, LightKind::Directional, 3.0, 0.0);
        all.extend([sun, sun]);
        let f = FrameLights::new(&all, Pos::ORIGIN);
        assert_eq!(f.key, Some((Vec3::NEG_Z, Vec3::splat(3.0))), "the first directional light is the key");
        let (a, b) = (pick(&all, &[ahead], 16), pick(&all, &[back], 16));
        assert_eq!((a.lights.len(), a.left_out), (16, 5));
        assert_eq!(a.lights[0].color_kind[3], 2.0, "the second directional light first");
        let kept: Vec<f32> = a.lights[1..].iter().map(|l| l.color_kind[0]).collect();
        assert_eq!(kept, (6..=20).rev().map(|i| i as f32).collect::<Vec<_>>());
        assert_eq!((b.lights.len(), b.lights[1].color_kind[0]), (2, 99.0));
    }
}
