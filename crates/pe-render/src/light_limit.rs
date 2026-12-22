//! How many lights a view can afford (render.md 6): which of those that reach it are drawn, and how strongly.
//!
//! - **What is limited:** the lights a pixel is shaded with, on average over the view
//!   (`RenderSettings::max_light_load`). A lamp that lights a corner costs little and one that fills the view a lot, so
//!   counting lamps would be wrong both ways.
//! - **How it's measured ([`Load`]):** the view's light grid at half its resolution. Each column counts the most lights
//!   that share one of its depth slices, since a pixel is in one slice; the load is the mean over the columns. It is a
//!   bound, never too low.
//! - **Who stays:** the best first, brightest and nearest. One that would go past the limit is left out, and a smaller
//!   one after it may still fit.
//! - **Nothing pops ([`LightMemory`]):** a view remembers its lights from frame to frame. One that loses its place
//!   fades out over [`FADE_S`], and one that gains a place fades in once there is room for it. A light that is drawn
//!   outranks an equal one that isn't, so two alike don't swap back and forth. One whose reach has only just come into
//!   view starts at full strength: it lights nothing in sight yet.
//! - **No memory, no fade:** a capture picks the best lights as if it were the first frame, so a scene has one picture.

use std::time::{Duration, Instant};

use pe_seams::ObjectId;

use crate::light_grid::{COLUMNS, SLICES};

/// How long a light takes to fade out of a view that can't afford it, or into one that can again.
const FADE_S: f32 = 0.3;
/// How many times faster it fades out while the drawn lights are over twice the limit (in 50 ms).
const HURRY: f32 = 6.0;
/// The longest a frame counts for: after a stall a fade goes on, rather than having ended.
const LONGEST: Duration = Duration::from_millis(33);
/// How much better a light must be than one already drawn to take its place.
const HOLD: f64 = 1.25;
/// A view not drawn for this long starts afresh.
const FORGET: Duration = Duration::from_secs(1);

/// Columns along each side, and depth slices, of a [`Load`].
const SIDE: usize = COLUMNS / 2;
const DEPTH: usize = SLICES / 2;
/// Loads are counted in lights per column, summed over the columns: this many to one light in the whole view.
const VIEW: u32 = (SIDE * SIDE) as u32;

/// The most a view draws with.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub lights: usize,
    /// The most lights its average pixel is shaded with.
    pub load: u32,
}

/// The part of a light grid a light may touch: its first and last column, row and slice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cells {
    pub cols: (usize, usize),
    pub rows: (usize, usize),
    pub slices: (usize, usize),
}

/// What a set of lights costs a view.
struct Load {
    /// Lights in each cell, a column's slices together.
    cells: [u16; SIDE * SIDE * DEPTH],
    /// The most in any one slice of each column.
    peaks: [u16; SIDE * SIDE],
    sum: u32,
}

impl Load {
    fn new() -> Load {
        Load { cells: [0; SIDE * SIDE * DEPTH], peaks: [0; SIDE * SIDE], sum: 0 }
    }

    /// The load with a light in `c` too; with `add`, it is added.
    fn with(&mut self, c: &Cells, add: bool) -> u32 {
        let mut sum = self.sum;
        for row in c.rows.0 / 2..=c.rows.1 / 2 {
            for col in c.cols.0 / 2..=c.cols.1 / 2 {
                let column = row * SIDE + col;
                let slices = &mut self.cells[column * DEPTH..][c.slices.0 / 2..=c.slices.1 / 2];
                let most = slices.iter().fold(0, |a, b| a.max(*b)) + 1;
                sum += u32::from(most.saturating_sub(self.peaks[column]));
                if add {
                    slices.iter_mut().for_each(|n| *n += 1);
                    self.peaks[column] = self.peaks[column].max(most);
                }
            }
        }
        if add {
            self.sum = sum;
        }
        sum
    }

    /// The lights an average pixel is shaded with, at most.
    fn mean(&self) -> f32 {
        self.sum as f32 / VIEW as f32
    }

    /// Add a light in `c` if the load stays within `limit`.
    fn fit(&mut self, c: &Cells, limit: u32) -> bool {
        let fits = self.with(c, false) <= limit;
        if fits {
            self.with(c, true);
        }
        fits
    }
}

/// The lights an average pixel is shaded with, at most, when all of these are drawn.
pub(crate) fn load_of(lights: impl Iterator<Item = Cells>) -> f32 {
    let mut load = Load::new();
    lights.for_each(|c| {
        load.with(&c, true);
    });
    load.mean()
}

/// What tells a light from another between frames: its object, or its place in the scene when it has none.
pub(crate) type LightKey = (ObjectId, u32);

/// A light that can reach a view.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Candidate {
    pub key: LightKey,
    pub score: f64,
    pub cells: Cells,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Held {
    key: LightKey,
    /// 0 to 1; 0 waits for room.
    strength: f32,
    /// Whether it had a place in the view, rather than fading out of it.
    placed: bool,
}

/// The lights that could reach one view in its last frame, and how strongly each was drawn.
#[derive(Clone, Debug, Default)]
pub(crate) struct LightMemory {
    /// In the keys' order.
    held: Vec<Held>,
    at: Option<Instant>,
    /// How far a fade goes this frame.
    step: f32,
}

impl LightMemory {
    /// Start a frame of this view at `now`.
    pub fn tick(&mut self, now: Instant) {
        let since = self.at.replace(now).map(|t| now.saturating_duration_since(t));
        match since {
            Some(d) if d < FORGET => self.advance(d),
            _ => self.held.clear(),
        }
    }

    /// Start a frame `after` the last.
    pub fn advance(&mut self, after: Duration) {
        self.step = after.min(LONGEST).as_secs_f32() / FADE_S;
    }

    fn of(&self, key: LightKey) -> Option<Held> {
        self.held.binary_search_by(|h| h.key.cmp(&key)).ok().map(|i| self.held[i])
    }

    /// Whether every light that could reach the view in the last frame was drawn at full strength.
    pub fn settled(&self) -> bool {
        self.held.iter().all(|h| h.strength == 1.0)
    }

    /// Remember a frame in which every light was drawn at full strength.
    pub fn all_drawn(&mut self, keys: impl Iterator<Item = LightKey>) {
        self.keep(keys.map(|key| Held { key, strength: 1.0, placed: true }));
    }

    fn keep(&mut self, held: impl Iterator<Item = Held>) {
        self.held.clear();
        self.held.extend(held);
        self.held.sort_unstable_by_key(|h| h.key);
    }
}

/// How strongly each of `lights` is drawn, 0 for one left out, and the drawn ones' load.
pub(crate) fn strengths(lights: &[Candidate], most: Limits, memory: Option<&mut LightMemory>) -> (Vec<f32>, f32) {
    let before: Vec<Option<Held>> = lights.iter().map(|l| memory.as_ref().and_then(|m| m.of(l.key))).collect();
    let step = memory.as_ref().map_or(1.0, |m| m.step);
    let had_place = |i: usize| before[i].is_some_and(|h| h.placed);
    let limit = most.load.saturating_mul(VIEW);
    // The lights already drawn may add up to one more, so that one at the limit's edge isn't dropped for a hair.
    let held_limit = limit.saturating_add(VIEW);

    // The places, best first. Stable, so equal lights keep the scene's order.
    let rank = |i: usize| lights[i].score * if had_place(i) { HOLD } else { 1.0 };
    let mut order: Vec<usize> = (0..lights.len()).collect();
    order.sort_by(|&a, &b| rank(b).total_cmp(&rank(a)));
    let (mut load, mut count) = (Load::new(), 0);
    let mut placed = vec![false; lights.len()];
    for &i in &order {
        if count < most.lights && load.fit(&lights[i].cells, if had_place(i) { held_limit } else { limit }) {
            placed[i] = true;
            count += 1;
        }
    }

    // What is on the screen already moves toward its place, or out of it: faster when the drawn lights are far over the
    // limit, as in a quick turn toward many, and at once when they are so far over that only a jump explains it.
    let on_screen: Vec<usize> = (0..lights.len()).filter(|&i| before[i].is_some_and(|h| h.strength > 0.0)).collect();
    let over = load_of(on_screen.iter().map(|&i| lights[i].cells)) / most.load.max(1) as f32;
    let out_step = if over > 4.0 {
        1.0
    } else if over > 2.0 {
        step * HURRY
    } else {
        step
    };
    let mut out = vec![0.0f32; lights.len()];
    let (mut drawn, mut count) = (Load::new(), 0);
    for &i in &on_screen {
        let was = before[i].map_or(0.0, |h| h.strength);
        out[i] = (was + if placed[i] { step } else { -out_step }).clamp(0.0, 1.0);
        if out[i] > 0.0 {
            drawn.with(&lights[i].cells, true);
            count += 1;
        }
    }
    // The others with a place start as soon as there is room.
    for &i in order.iter().filter(|&&i| placed[i] && before[i].is_none_or(|h| h.strength == 0.0)) {
        if count < most.lights && drawn.fit(&lights[i].cells, held_limit) {
            out[i] = if before[i].is_none() { 1.0 } else { step.min(1.0) };
            count += 1;
        }
    }

    if let Some(m) = memory {
        let now = lights.iter().zip(&out).zip(&placed);
        m.keep(now.map(|((l, &strength), &placed)| Held { key: l.key, strength, placed }));
    }
    (out, drawn.mean())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{Camera, DepthRange, Fov};
    use crate::lights::testing::{Rng, at, light};
    use crate::lights::{FrameLights, MAX_LIGHTS, ViewLights};
    use crate::pose::WorldPose;
    use crate::scene::LightItem;
    use glam::{DQuat, DVec3};
    use pe_seams::LightKind;

    /// A 90 Hz frame, and its part of a fade.
    const FRAME: Duration = Duration::from_nanos(11_111_111);
    const STEP: f32 = 1.0 / 90.0 / FADE_S;
    const MOST: Limits = Limits { lights: MAX_LIGHTS, load: 16 };

    fn lamp(id: u128, p: DVec3, intensity: f32, range: f32) -> LightItem {
        LightItem { id: ObjectId::from_u128(id), ..light(p, DQuat::IDENTITY, LightKind::Point, intensity, range) }
    }

    /// `n` lamps within `r` of `middle`, no two alike.
    fn cluster(n: u128, middle: DVec3, r: f64, range: f32) -> Vec<LightItem> {
        let mut rng = Rng(3);
        (0..n).map(|i| lamp(i + 1, middle + rng.point(r), rng.within(0.8, 1.2) as f32, range)).collect()
    }

    fn head(p: DVec3, rot: DQuat) -> [Camera; 2] {
        let fov = Fov { left: -0.85, right: 0.75, up: 0.8, down: -0.85 };
        [-0.032, 0.032].map(|x| Camera::placed(WorldPose { pos: at(p + rot * DVec3::X * x), rot }, fov, DepthRange::VR))
    }

    /// One frame after `m`'s last. Checks that a light that could already reach the view changes by no more than
    /// `most` steps of a fade.
    fn frame(m: &mut LightMemory, lights: &[LightItem], eyes: [Camera; 2], most: f32, what: &str) -> ViewLights {
        let before = m.held.clone();
        m.advance(FRAME);
        let v = FrameLights::new(lights, eyes[0].pose.pos).for_view(&eyes, MOST, Some(m));
        for h in &before {
            if let Some(now) = m.of(h.key) {
                let by = (now.strength - h.strength).abs();
                assert!(by <= most * STEP * 1.001, "{what}: {:?} went {} to {}", h.key, h.strength, now.strength);
            }
        }
        v
    }

    /// Into a dense cluster and back out at a walk: far off all its lamps are drawn, inside it the view keeps to its
    /// limit, and no lamp ever jumps.
    #[test]
    fn a_walk_into_a_cluster_fades_its_lamps() {
        let lamps = cluster(64, DVec3::new(0.0, 1.5, -14.0), 0.8, 3.0);
        let mut m = LightMemory::default();
        let (mut most_out, mut worst) = (0, 0.0f32);
        for k in 0..2 * 840 {
            let along = (k.min(1680 - k)) as f64 / 90.0 * 1.5;
            let eyes = head(DVec3::new(0.0, 1.6, -along), DQuat::IDENTITY);
            let v = frame(&mut m, &lamps, eyes, 1.0, &format!("frame {k}"));
            if k == 0 {
                assert_eq!((v.lights.len(), v.left_out), (64, 0), "far off");
            }
            most_out = most_out.max(v.left_out);
            worst = worst.max(v.load);
        }
        eprintln!("at most {most_out} of 64 left out, load at most {worst}");
        assert!(most_out >= 40, "inside the cluster only {most_out} were left out");
        assert!(worst <= 24.0, "a load of {worst}");
        assert!(m.settled() && m.held.len() == 64, "back where it began, all are drawn");
    }

    /// A quick turn (300 degrees a second) onto a cluster 5 m off, a pause and away again: no lamp jumps, and what the
    /// turn ends on is mostly there at once rather than fading in under the player's eyes.
    #[test]
    fn a_quick_turn_onto_a_cluster_fades_its_lamps() {
        let lamps = cluster(64, DVec3::new(0.0, 1.5, -5.0), 0.8, 2.5);
        let mut m = LightMemory::default();
        let sum = |m: &LightMemory| m.held.iter().map(|h| h.strength).sum::<f32>();
        let (mut arrived, mut settled, mut worst) = (0.0, 0.0, 0.0f32);
        for k in 0..260 {
            let turn = match k {
                0..54 => 180.0 - k as f64 * 300.0 / 90.0,
                54..144 => 0.0,
                _ => (k - 144) as f64 * 300.0 / 90.0,
            };
            let eyes = head(DVec3::new(0.0, 1.6, 0.0), DQuat::from_rotation_y(turn.to_radians()));
            let v = frame(&mut m, &lamps, eyes, HURRY, &format!("frame {k}, {turn:.0} degrees"));
            worst = worst.max(v.load);
            if k == 54 {
                arrived = sum(&m);
            }
            if k == 143 {
                settled = sum(&m);
            }
        }
        eprintln!("{arrived:.1} lamps on arrival, {settled:.1} settled, load at most {worst:.1}");
        assert!(settled >= 16.0, "{settled} lamps drawn");
        assert!(arrived >= 0.7 * settled, "{arrived} lamps on arrival, {settled} a second later");
        assert!(worst <= 64.0, "a load of {worst}");
    }

    /// When one of seventeen endless lamps goes and the sixteen left all fit, the one that had no place comes in by
    /// steps, not at once; and a lamp that is taken out of the scene mid-fade doesn't disturb the others.
    #[test]
    fn a_lamp_left_out_comes_in_by_steps_when_another_goes() {
        let mut lamps: Vec<LightItem> =
            (0..17).map(|i| lamp(i + 1, DVec3::new(0.0, 0.0, -4.0), 20.0 - i as f32, 0.0)).collect();
        let eyes = head(DVec3::ZERO, DQuat::IDENTITY);
        let mut m = LightMemory::default();
        let v = frame(&mut m, &lamps, eyes, 1.0, "seventeen");
        assert_eq!((v.lights.len(), v.left_out), (16, 1));
        lamps.remove(3);
        let v = frame(&mut m, &lamps, eyes, 1.0, "sixteen");
        assert_eq!((v.lights.len(), v.left_out), (16, 0));
        assert!(!m.settled(), "it came in at once");
        // Mid-fade another goes, the first in the scene, so every place in the list shifts.
        lamps.remove(0);
        for k in 0..30 {
            frame(&mut m, &lamps, eyes, 1.0, &format!("fifteen, frame {k}"));
        }
        assert!(m.settled() && m.held.len() == 15);
    }

    /// Two lamps that keep trading places by a hair, at a view's limit: the one drawn stays.
    #[test]
    fn near_equal_lamps_do_not_swap() {
        let mut lamps: Vec<LightItem> =
            (0..17).map(|i| lamp(i + 1, DVec3::new(0.0, 0.0, -4.0), if i < 15 { 9.0 } else { 1.0 }, 0.0)).collect();
        let eyes = head(DVec3::ZERO, DQuat::IDENTITY);
        let mut m = LightMemory::default();
        frame(&mut m, &lamps, eyes, 1.0, "first");
        for k in 0..40 {
            lamps[15].light.intensity = 1.0 + (k % 2) as f32 * 0.1;
            lamps[16].light.intensity = 1.1 - (k % 2) as f32 * 0.1;
            frame(&mut m, &lamps, eyes, 0.0, &format!("frame {k}"));
        }
    }

    /// Lamps spread over a floor, each lighting its own few metres, all stay: 64 of them within the limit.
    #[test]
    fn sixty_four_lamps_spread_over_a_floor_all_stay() {
        let spread = |n: usize| -> Vec<LightItem> {
            let side = (n as f64).sqrt().ceil();
            let place = |i: usize| ((i as f64 % side + 0.5) / side, ((i as f64 / side).floor() + 0.5) / side);
            let put = |(x, z): (f64, f64)| DVec3::new((x - 0.5) * 14.0, 1.2, -1.0 - z * 14.0);
            (0..n).map(|i| lamp(i as u128 + 1, put(place(i)), 2.0, 2.5)).collect()
        };
        let eyes = head(DVec3::new(0.0, 1.6, 1.0), DQuat::from_rotation_x(-0.25));
        let pick = |n| FrameLights::new(&spread(n), eyes[0].pose.pos).for_view(&eyes, MOST, None);
        let (v, many) = (pick(64), pick(256));
        eprintln!("64: load {:.1}. 256: {} drawn, {} left out", v.load, many.lights.len(), many.left_out);
        assert_eq!((v.lights.len(), v.left_out), (64, 0), "a load of {}", v.load);
        assert!(many.lights.len() >= 48 && many.load <= 16.0, "{} of 256, a load of {}", many.lights.len(), many.load);
    }

    /// A stall doesn't end a fade at once, and a view not drawn for a while starts afresh.
    #[test]
    fn a_long_frame_is_not_a_whole_fade() {
        let mut m = LightMemory::default();
        let t = Instant::now();
        m.tick(t);
        m.all_drawn([(ObjectId::from_u128(1), 0)].into_iter());
        m.tick(t + Duration::from_millis(500));
        assert!(m.step < 0.12 && m.held.len() == 1, "a step of {}", m.step);
        m.tick(t + Duration::from_millis(1600));
        assert!(m.held.is_empty());
    }
}
