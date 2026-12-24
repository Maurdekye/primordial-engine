//! Models with fewer triangles, for things far away (render.md 6, "Far things"): every corner is moved to the nearest
//! point of a grid, and the triangles that lose their area go.
//!
//! - **What is seen stays as large on average.** A small thing becomes a whole step wide or vanishes, by where it lies,
//!   so a heap far away keeps its outline and its brightness instead of fading out.
//! - **A large flat thing keeps its few triangles.**
//! - Display only, and made on a thread of its own ([`Background`]): machines needn't agree on it.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};

use glam::Vec3;

use crate::mesh::{DrawnMesh, FlatMesh};

/// A flat model isn't made simpler than this many triangles.
const FEW: usize = 24;
/// The grid steps across a model, for its simpler versions.
const STEPS: [f32; 4] = [64.0, 32.0, 16.0, 8.0];
/// How far the finest of them moves a corner at most, as a part of the model's radius.
pub(crate) const FINEST: f32 = 1.0 / STEPS[0];
/// A version is worth its memory if it has at most this part of the triangles of the one before.
const WORTH: f32 = 0.7;

/// How a triangle looks: its colour, metalness, glow and roughness.
pub(crate) type Look = [f32; 8];

/// A triangle, counter-clockwise from its front, which way it faces, and its look (nothing for a bare model's).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Triangle {
    pub at: [Vec3; 3],
    pub normal: Vec3,
    pub look: Look,
}

/// `triangles` with their corners on a grid of this step round the origin. Those that become the same are one, facing
/// the way they do on average, and looking so. In an order that depends on the triangles alone.
pub(crate) fn snapped(triangles: impl IntoIterator<Item = Triangle>, step: f32) -> Vec<Triangle> {
    let mut found: HashMap<[[i32; 3]; 3], (f32, Vec3, Look)> = HashMap::new();
    for t in triangles {
        let mut c = t.at.map(|p| (p / step).round().to_array().map(|x| x.clamp(-1e6, 1e6) as i32));
        // The smallest first, turning neither way: the same triangle has the same corners in the same order.
        let first = (0..3).min_by_key(|k| c[*k]).expect("three corners");
        c.rotate_left(first);
        let [a, b, d] = c.map(|p| glam::I64Vec3::from(p.map(i64::from)));
        if (b - a).cross(d - a) == glam::I64Vec3::ZERO {
            continue;
        }
        let area = (t.at[1] - t.at[0]).cross(t.at[2] - t.at[0]).length();
        let (areas, normal, look) = found.entry(c).or_default();
        *areas += area;
        *normal += t.normal * area;
        look.iter_mut().zip(t.look).for_each(|(sum, x)| *sum += x * area);
    }
    let mut out: Vec<_> = found.into_iter().collect();
    out.sort_unstable_by_key(|(c, _)| *c);
    out.into_iter()
        .map(|(c, (area, n, look))| {
            let at = c.map(|p| Vec3::from(p.map(|x| x as f32)) * step);
            let normal = n.normalize_or((at[1] - at[0]).cross(at[2] - at[0]).normalize_or(Vec3::Y));
            Triangle { at, normal, look: look.map(|x| x / area.max(1e-30)) }
        })
        .collect()
}

/// A flat model's triangles.
pub(crate) fn flat_triangles(m: &FlatMesh) -> Vec<Triangle> {
    let corners = m.positions.as_chunks::<3>().0.iter().zip(m.normals.as_chunks::<3>().0);
    corners
        .map(|(p, n)| Triangle { at: [p[0], p[1], p[2]].map(Vec3::from), normal: n[0].into(), look: [0.0; 8] })
        .collect()
}

/// A drawn model's triangles, each facing the way its corners do on average.
pub(crate) fn drawn_triangles(m: &DrawnMesh) -> Vec<Triangle> {
    let triangle = |t: &[u32; 3]| {
        let at = t.map(|k| Vec3::from(m.positions[k as usize]));
        let normal = t.iter().map(|k| Vec3::from(m.normals[*k as usize])).sum::<Vec3>();
        let normal = normal.normalize_or((at[1] - at[0]).cross(at[2] - at[0]).normalize_or(Vec3::Y));
        Triangle { at, normal, look: [0.0; 8] }
    };
    m.triangles.iter().map(triangle).collect()
}

/// Simpler versions of a model, each with how far its corners were moved at most along an axis, as a part of the
/// model's radius: the finest first. None for a model that has few triangles already.
pub(crate) fn versions(all: &[Triangle]) -> Vec<(f32, FlatMesh)> {
    let radius = all.iter().flat_map(|t| t.at).fold(0f32, |r, p| r.max(p.length()));
    let mut out = Vec::new();
    let mut last = all.len();
    for steps in STEPS {
        if last <= FEW {
            break;
        }
        // From the whole model each time, or the moves would add up.
        let made = snapped(all.iter().copied(), 2.0 * radius / steps);
        if made.is_empty() {
            break;
        }
        if made.len() as f32 > last as f32 * WORTH {
            continue;
        }
        last = made.len();
        let positions: Vec<[f32; 3]> = made.iter().flat_map(|t| t.at.map(|p| p.to_array())).collect();
        let normals = made.iter().flat_map(|t| [t.normal.to_array(); 3]).collect();
        let radius = positions.iter().fold(0f32, |r, p| r.max(Vec3::from(*p).length()));
        out.push((1.0 / steps, FlatMesh { positions, normals, radius }));
    }
    out
}

type Job<T> = Box<dyn FnOnce() -> T + Send>;

/// Work done on a thread of its own, one piece after another. The thread starts with the first piece and ends with
/// this.
pub(crate) struct Background<T> {
    thread: Option<(Sender<Job<T>>, Receiver<T>)>,
    asked: usize,
}

impl<T> Default for Background<T> {
    fn default() -> Self {
        Background { thread: None, asked: 0 }
    }
}

impl<T: Send + 'static> Background<T> {
    /// Do `job`, unless there's no thread to be had: then it is never done, and nothing else changes.
    pub fn ask(&mut self, job: impl FnOnce() -> T + Send + 'static) {
        if self.thread.is_none() {
            let (jobs, todo) = channel::<Job<T>>();
            let (made, done) = channel();
            let work = move || {
                while let Ok(job) = todo.recv() {
                    if made.send(job()).is_err() {
                        break;
                    }
                }
            };
            if std::thread::Builder::new().name("pe-render simpler".into()).spawn(work).is_err() {
                return;
            }
            self.thread = Some((jobs, done));
        }
        if let Some((jobs, _)) = &self.thread
            && jobs.send(Box::new(job)).is_ok()
        {
            self.asked += 1;
        }
    }

    /// The next piece that is done, if one is.
    pub fn done(&mut self) -> Option<T> {
        let made = self.thread.as_ref()?.1.try_recv().ok()?;
        self.asked -= 1;
        Some(made)
    }

    /// How many pieces were asked for and haven't been handed out by [`Background::done`].
    pub fn open(&self) -> usize {
        self.asked
    }
}

/// A box's twelve triangles.
#[cfg(test)]
pub(crate) fn cube(middle: Vec3, half: Vec3) -> Vec<Triangle> {
    let mut out = Vec::new();
    for n in [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y, Vec3::Z, Vec3::NEG_Z] {
        let a = if n.x.abs() > 0.5 { Vec3::Y } else { Vec3::X };
        let b = n.cross(a);
        let p = |s: f32, t: f32| middle + (n + a * s + b * t) * half;
        for at in [[p(-1.0, -1.0), p(1.0, -1.0), p(1.0, 1.0)], [p(-1.0, -1.0), p(1.0, 1.0), p(-1.0, 1.0)]] {
            out.push(Triangle { at, normal: n, look: [0.0; 8] });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lights::testing::Rng;

    /// The area seen from `from`, far away: of the triangles that face there.
    fn seen(t: &[Triangle], from: Vec3) -> f32 {
        t.iter().map(|t| ((t.at[1] - t.at[0]).cross(t.at[2] - t.at[0]).dot(from) / 2.0).max(0.0)).sum()
    }

    /// Things far smaller than the grid's step still cover as much of the picture, taken together, from every side.
    #[test]
    fn small_things_cover_as_much_as_before() {
        let mut rng = Rng(11);
        let (mut before, mut after) = ([0f32; 3], [0f32; 3]);
        let mut count = 0;
        for _ in 0..40_000 {
            // Each alone, so none hides another.
            let t = cube(rng.point(50.0).as_vec3(), Vec3::new(0.1, 0.2, 0.15));
            let s = snapped(t.iter().copied(), 1.0);
            count += s.len();
            for (k, from) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
                before[k] += seen(&t, from);
                after[k] += seen(&s, from);
            }
        }
        for k in 0..3 {
            let kept = after[k] / before[k];
            assert!((0.93..1.07).contains(&kept), "along {k}: {kept}");
        }
        assert!(count < 40_000 * 12 / 2, "{count} triangles are left");
    }

    /// A floor keeps its triangles whatever its size, and what lies on one spot many times is there once.
    #[test]
    fn a_floor_stays_and_doubles_go() {
        let floor = cube(Vec3::new(0.0, -1.0, 0.0), Vec3::new(500.0, 1.0, 500.0));
        assert_eq!(snapped(floor.iter().copied(), 1.0).len(), 12);
        let heap = (0..1_000).flat_map(|k| cube(Vec3::splat(k as f32 * 1e-5), Vec3::splat(3.0)));
        let s = snapped(heap, 1.0);
        assert_eq!(s.len(), 12);
        assert!(s.iter().all(|t| (t.normal.length() - 1.0).abs() < 1e-5));
        assert!(s.iter().all(|t| (t.at[1] - t.at[0]).cross(t.at[2] - t.at[0]).dot(t.normal) > 0.0), "turned over");
    }

    /// A ball of flat triangles, `n` around.
    fn ball(n: usize) -> FlatMesh {
        let at = |i: usize, k: usize| {
            let (a, b) = (std::f32::consts::TAU * i as f32 / n as f32, std::f32::consts::PI * k as f32 / n as f32);
            Vec3::new(b.sin() * a.cos(), b.cos(), b.sin() * a.sin())
        };
        let mut m = FlatMesh { positions: Vec::new(), normals: Vec::new(), radius: 1.0 };
        for i in 0..n {
            for k in 0..n {
                let (a, b, c, d) = (at(i, k), at(i + 1, k), at(i + 1, k + 1), at(i, k + 1));
                for t in [[a, b, c], [a, c, d]] {
                    let face = (t[1] - t[0]).cross(t[2] - t[0]);
                    if face.length() > 1e-9 {
                        m.positions.extend(t.map(|p| p.to_array()));
                        m.normals.extend([face.normalize().to_array(); 3]);
                    }
                }
            }
        }
        m
    }

    /// Each version has far fewer triangles than the one before, and none has its corners moved further than it says.
    #[test]
    fn a_model_has_simpler_versions() {
        let m = ball(100);
        let all = flat_triangles(&m);
        let v = versions(&all);
        assert!(v.len() >= 3, "{}", v.len());
        let mut last = m.positions.len();
        for (moved, s) in &v {
            assert!(s.positions.len() as f32 <= last as f32 * WORTH);
            last = s.positions.len();
            assert_eq!(s.positions.len(), s.normals.len());
            for p in &s.positions {
                let off = (Vec3::from(*p).length() - 1.0).abs();
                assert!(off <= moved * 3f32.sqrt() + 1e-4, "{off} with {moved}");
            }
        }
        assert!(last * 30 < m.positions.len(), "{} of {} triangles are left", last / 3, m.positions.len() / 3);
        assert_eq!(versions(&all), v, "not the same each time");
        assert!(versions(&flat_triangles(&ball(3))).is_empty(), "a model of a few triangles stays as it is");
    }

    #[test]
    fn background_work_comes_back_in_order() {
        let mut b = Background::default();
        assert_eq!((b.done(), b.open()), (None, 0));
        for k in 0..20 {
            b.ask(move || k);
        }
        let mut got = Vec::new();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while got.len() < 20 && std::time::Instant::now() < until {
            got.extend(b.done());
        }
        assert_eq!((got, b.open()), ((0..20).collect(), 0));
    }
}
