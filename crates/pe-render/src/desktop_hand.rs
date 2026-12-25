//! The desktop hand (render.md 9): a mouse ray that produces the same `HandInput` as pe-xr's tracked hands, for B,
//! who has no headset (plan M1, demo step 4).
//!
//! - **Hovering:** the hand sits where the ray first hits a drawn solid, 3 cm short of its surface, so pointing at
//!   something never disturbs it. With nothing hit, it stays at the last depth (1.5 m to start).
//! - **Grab:** the left button closes the hand; while closed the ray's depth is locked at the grab distance, so the
//!   held object moves in the plane facing the camera. The wheel changes the depth. Releasing opens the hand; its
//!   velocity at release throws.
//! - **What has a panel with buttons stays in the hand** without the button ([`MouseGrip`]), since the same button presses
//!   them. A click that no panel took puts it down. While the mouse is on the panel the hand keeps still.
//! - **Push** (deliberate, review L3): holding Shift drives the hand along the ray to 10 cm past the surface it
//!   hovers over, at about 1 m/s.
//! - **Strike** (a device mapping, like mouse look; @coordinator-opus, the pool table's desktop C3):
//!   while holding something, hold F and drag the mouse down to draw the hand back along the held object's long
//!   axis (up to `strike_max_draw`); let go of F and the hand thrusts forward along that axis, past where it started,
//!   at a speed that grows with the draw (at least `strike_min_speed`), then eases back to the ray. A draw under
//!   `strike_dead_zone` does nothing. The ray is frozen from the F press to the end of the thrust. With F already
//!   held when the grab closes, the strike arms on the grab's frame: the draw starts with the grab. Generic: it knows nothing of cues, only the held solid's longest axis ([`long_axis`]), so a cue
//!   strikes a ball as a VR hand would, through ordinary Hand inputs. A cue's own aim and power belong to its scripts
//!   once per-player fields exist (logic.md 7).
//! - **Orientation:** a grip pose as a controller's (OpenXR's axes): the fingers (-Y) along the ray, the palm facing
//!   down; Q and E roll it about the ray.
//! - **Hit tests** use each drawn object's own shape (a sphere, a box, a capsule; a mesh by its bounding sphere), on
//!   the CPU, against the last drawn poses: the render thread never asks the simulation. A ray hits a solid only
//!   where it enters it from outside: a solid the camera is inside (the pit's floor box, a wall, a ball the eye
//!   flew into) is never a hit at distance 0, so it can't pin the hand to the camera (the M1 session of 2026-11-20,
//!   where the floor's 2.87 m bounding sphere held the hand 0.2 m in front of the eye).
//! - `discontinuity` is bumped when the hover depth jumps by more than 20 cm, so a jump is never read as a throw.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use glam::{DQuat, DVec3};
use pe_seams::{
    FrameView, Hand, HandFeed, HandInput, HandSource, HostTime, ObjectId, Pos, RigPose, RigTransform, Shape, ViewFlags,
    ViewObject,
};

use crate::display::{DisplayFrame, DrawnObject};
use crate::pose::{WorldPose, offset_vec, quat};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopHandSettings {
    pub hover_gap: f64,
    pub start_depth: f64,
    pub push_past: f64,
    pub push_speed: f64,
    pub jump: f64,
    pub min_depth: f64,
    pub max_depth: f64,
    /// Metres of depth per wheel notch.
    pub wheel_step: f64,
    /// Radians of roll per second while Q or E is held.
    pub roll_rate: f64,
    /// Metres of strike draw per pixel the cursor moves down while F is held.
    pub strike_per_px: f64,
    /// The most a strike draws back, metres.
    pub strike_max_draw: f64,
    /// The thrust's speed at the full draw, m/s (pe-replica caps a hand at 10 m/s).
    pub strike_max_speed: f64,
    /// How far the thrust carries past where the draw started, metres.
    pub strike_follow: f64,
    /// How fast the hand eases back to the ray after a thrust, m/s.
    pub strike_return: f64,
    /// A draw shorter than this, metres, cancels the strike when F is let go (a tap of F with a jittery mouse).
    pub strike_dead_zone: f64,
    /// The thrust's least speed, m/s, so a short draw still ends in a fraction of a second.
    pub strike_min_speed: f64,
    /// The longest frame the strike steps by, seconds: after a hitch the stroke keeps its speed instead of jumping
    /// to its end in one frame (pe-replica's hand-speed cap would then smear it, and the hit would depend on the
    /// frame rate).
    pub strike_max_dt: f64,
}

impl Default for DesktopHandSettings {
    fn default() -> Self {
        DesktopHandSettings {
            hover_gap: 0.03,
            start_depth: 1.5,
            push_past: 0.10,
            push_speed: 1.0,
            jump: 0.20,
            min_depth: 0.2,
            max_depth: 20.0,
            wheel_step: 0.1,
            roll_rate: 2.0,
            strike_per_px: 0.001,
            strike_max_draw: 0.3,
            strike_max_speed: 8.0,
            strike_follow: 0.12,
            strike_return: 0.5,
            strike_dead_zone: 0.005,
            strike_min_speed: 1.0,
            strike_max_dt: 0.05,
        }
    }
}

/// The input of one display frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerInput {
    pub at: HostTime,
    /// The ray from the camera through the cursor, in the world.
    pub origin: Pos,
    pub dir: DVec3,
    pub left: bool,
    pub shift: bool,
    /// Wheel notches since the last frame (positive: away).
    pub wheel: f64,
    /// −1 (Q), 0 or +1 (E).
    pub roll: f64,
    /// F held: a strike draws (module doc).
    pub strike: bool,
    /// The cursor's height in the window, pixels from the top: the strike's draw reads its change.
    pub cursor_y: f64,
    /// The long axis of what the hand holds, a unit vector in the world ([`long_axis`]); `None` holding nothing.
    pub held_axis: Option<DVec3>,
}

impl PointerInput {
    /// A frame's input with no strike: the cursor at 0 and nothing held.
    pub fn plain(
        at: HostTime,
        origin: Pos,
        dir: DVec3,
        left: bool,
        shift: bool,
        wheel: f64,
        roll: f64,
    ) -> PointerInput {
        PointerInput { at, origin, dir, left, shift, wheel, roll, strike: false, cursor_y: 0.0, held_axis: None }
    }
}

/// A solid's shape, world scale applied, in the target's own frame (a capsule along its y axis).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Solid {
    Sphere { radius: f64 },
    Box { half_extents: DVec3 },
    Capsule { radius: f64, half_height: f64 },
}

/// A solid the ray may hit: a drawn object's shape at its drawn pose.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub pose: WorldPose,
    pub solid: Solid,
}

impl Target {
    /// A sphere (also a mesh's bounding stand-in).
    pub fn sphere(center: Pos, radius: f64) -> Target {
        Target { pose: WorldPose { pos: center, rot: DQuat::IDENTITY }, solid: Solid::Sphere { radius } }
    }

    /// The target for a drawn object: its shape scaled by the object's scale. A sphere or a capsule under a
    /// non-uniform scale takes the larger axis for its radius; a mesh is its bounding sphere (`bound`, world scale
    /// applied).
    pub fn of_shape(pose: WorldPose, shape: &Shape, scale: [f32; 3], bound: f64) -> Target {
        let [sx, sy, sz] = scale.map(|k| (k as f64).abs());
        let solid = match *shape {
            Shape::Sphere { radius } => Solid::Sphere { radius: radius as f64 * sx.max(sy).max(sz) },
            Shape::Box { half_extents: [x, y, z] } => {
                Solid::Box { half_extents: DVec3::new(x as f64 * sx, y as f64 * sy, z as f64 * sz) }
            }
            Shape::Capsule { radius, half_height } => {
                Solid::Capsule { radius: radius as f64 * sx.max(sz), half_height: half_height as f64 * sy }
            }
            Shape::Mesh(_) => Solid::Sphere { radius: bound },
            Shape::Flat { half_extents: [x, y] } => {
                Solid::Box { half_extents: DVec3::new(x as f64 * sx, y as f64 * sy, 0.0) }
            }
        };
        Target { pose, solid }
    }

    /// The target for what is solid of a view object drawn at `pose`: `None` for one with nothing solid, the local player's own
    /// hands and what they hold, and the own body the camera is in (the hand never hits itself).
    pub fn of_object(o: &ViewObject, pose: WorldPose) -> Option<Target> {
        let own = o.flags.contains(ViewFlags::OWN_HAND)
            || o.flags.contains(ViewFlags::HELD_LOCAL)
            || o.flags.contains(ViewFlags::OWN_BODY);
        let shape = o.shape.as_ref().filter(|_| !own)?;
        Some(Target::of_shape(pose, shape, o.scale, o.radius as f64))
    }

    /// The target for what is seen of an object at `pose`, solid or not; `None` for one that draws nothing.
    pub fn of_look(o: &ViewObject, pose: WorldPose) -> Option<Target> {
        let d = o.drawn.as_ref()?;
        Some(Target::of_shape(pose, &d.mesh, o.scale, f64::from(d.radius)))
    }

    /// Where the ray (`d` of unit length) enters the solid, as a distance from `origin`; `None` when it misses, or
    /// when `origin` is inside or on it.
    pub fn entry(&self, origin: Pos, d: DVec3) -> Option<f64> {
        let inv = self.pose.rot.inverse();
        let o = inv * offset_vec(origin - self.pose.pos);
        let d = inv * d;
        match self.solid {
            Solid::Sphere { radius } => sphere_entry(o, d, radius),
            Solid::Box { half_extents } => box_entry(o, d, half_extents),
            Solid::Capsule { radius, half_height } => capsule_entry(o, d, radius, half_height),
        }
    }
}

/// The entry of a ray from `o` along unit `d` into a sphere at the origin; `None` from inside or on it.
fn sphere_entry(o: DVec3, d: DVec3, r: f64) -> Option<f64> {
    let b = o.dot(d);
    let c = o.length_squared() - r * r;
    if c <= 0.0 {
        return None;
    }
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let t = -b - disc.sqrt();
    (t > 0.0).then_some(t)
}

/// The slab test against a box centred at the origin; `None` from inside or on it.
fn box_entry(o: DVec3, d: DVec3, h: DVec3) -> Option<f64> {
    if o.x.abs() <= h.x && o.y.abs() <= h.y && o.z.abs() <= h.z {
        return None;
    }
    let (mut near, mut far) = (f64::NEG_INFINITY, f64::INFINITY);
    for (oi, di, hi) in [(o.x, d.x, h.x), (o.y, d.y, h.y), (o.z, d.z, h.z)] {
        if di == 0.0 {
            if oi.abs() > hi {
                return None;
            }
            continue;
        }
        let (a, b) = ((-hi - oi) / di, (hi - oi) / di);
        near = near.max(a.min(b));
        far = far.min(a.max(b));
    }
    (near <= far && near > 0.0).then_some(near)
}

/// A capsule along y, its segment from −`hh` to +`hh`: the nearer of its side's and its caps' entries; `None` from
/// inside or on it.
fn capsule_entry(o: DVec3, d: DVec3, r: f64, hh: f64) -> Option<f64> {
    let on_axis = DVec3::new(0.0, o.y.clamp(-hh, hh), 0.0);
    if (o - on_axis).length_squared() <= r * r {
        return None;
    }
    let mut best: Option<f64> = None;
    // The side: the infinite cylinder x² + z² = r², kept where |y| <= hh.
    let a = d.x * d.x + d.z * d.z;
    if a > 0.0 {
        let b = o.x * d.x + o.z * d.z;
        let c = o.x * o.x + o.z * o.z - r * r;
        let disc = b * b - a * c;
        if disc >= 0.0 {
            let t = (-b - disc.sqrt()) / a;
            if t > 0.0 && (o.y + t * d.y).abs() <= hh {
                best = Some(t);
            }
        }
    }
    for cy in [-hh, hh] {
        if let Some(t) = sphere_entry(o - DVec3::new(0.0, cy, 0.0), d, r) {
            best = Some(best.map_or(t, |b: f64| b.min(t)));
        }
    }
    best
}

/// The right hand's grip pose (OpenXR's axes, as a controller's: 12-21 point 8) with its fingers along `dir` (-Y)
/// and, unrolled, its palm (-X) facing down: +X is the world's up across the ray, Z = X x Y. Rolled (Q / E) about its
/// Y, which is the ray. A ray straight up or down takes the world's -Z for +X's part.
fn grip_along(dir: DVec3) -> DQuat {
    let y = -dir;
    let x = (DVec3::Y - y * DVec3::Y.dot(y))
        .try_normalize()
        .unwrap_or_else(|| (DVec3::NEG_Z - y * DVec3::NEG_Z.dot(y)).normalize());
    let z = x.cross(y);
    DQuat::from_mat3(&glam::DMat3::from_cols(x, y, z)).normalize()
}

/// How far ahead the desktop hand looks for something to stop at, m: past its longest reach (`max_depth`).
const LOOK_AHEAD: f64 = 60.0;

/// What the desktop's ray may hit: the solids of the last picture, each where it was drawn.
#[derive(Default)]
pub struct Targets {
    near: crate::near::Near,
    view: Option<Arc<FrameView>>,
    /// The objects that weren't at rest in it.
    unrested: Vec<DrawnObject>,
}

impl Targets {
    /// The picture just made: `frame`, of `view`.
    pub fn drawn(&mut self, view: &Arc<FrameView>, frame: &DisplayFrame) {
        self.near.follow(&view.objects);
        self.view = Some(view.clone());
        self.unrested.clone_from(&frame.objects);
    }

    /// Those the ray from `origin` along `dir` may hit within [`LOOK_AHEAD`], in no order.
    pub fn ahead(&self, origin: Pos, dir: DVec3) -> Vec<Target> {
        let Some(view) = &self.view else { return Vec::new() };
        let moving = self.unrested.iter().filter_map(|d| Target::of_object(view.object(d.id)?, d.pose));
        let at_rest = |id: &ObjectId| self.unrested.binary_search_by_key(id, |d| d.id).is_err();
        let ahead = self.near.along(origin, dir.normalize_or(DVec3::NEG_Z), LOOK_AHEAD);
        let resting = (ahead.iter().filter(|id| at_rest(id)))
            .filter_map(|id| view.object(*id).and_then(|o| Target::of_object(o, WorldPose::of(o))));
        moving.chain(resting).collect()
    }
}

/// The nearest entry along the ray, as a distance from its origin: never 0, since a solid the origin is inside is
/// not hit.
pub fn first_hit(origin: Pos, dir: DVec3, targets: &[Target]) -> Option<f64> {
    let d = dir.normalize_or_zero();
    if d == DVec3::ZERO {
        return None;
    }
    targets.iter().filter_map(|t| t.entry(origin, d)).fold(None, |best, t| Some(best.map_or(t, |b: f64| b.min(t))))
}

/// A held solid's long axis in the world, as a unit vector pointing along `dir` (the ray), not back at the eye: a
/// capsule's segment, a box's longest side (the first of equal ones), or `dir` itself for a sphere.
pub fn long_axis(t: &Target, dir: DVec3) -> DVec3 {
    let dir = dir.normalize_or(DVec3::NEG_Z);
    let local = match t.solid {
        Solid::Sphere { .. } => return dir,
        Solid::Capsule { .. } => DVec3::Y,
        Solid::Box { half_extents: h } => {
            if h.x >= h.y && h.x >= h.z {
                DVec3::X
            } else if h.y >= h.z {
                DVec3::Y
            } else {
                DVec3::Z
            }
        }
    };
    let a = (t.pose.rot * local).normalize_or(dir);
    if a.dot(dir) < 0.0 { -a } else { a }
}

/// Whether the left button holds the window's hand closed.
#[derive(Debug, Default)]
pub struct MouseGrip {
    /// What is held has a panel, by the last frame.
    stayed: bool,
    /// What is held was put down, and the view may still show it held.
    put_down: bool,
    /// The press that put it down is still on: it takes nothing else.
    spent: bool,
    /// Where the hand last pointed beside the panel, in the camera's own frame.
    aim: Option<DVec3>,
}

impl MouseGrip {
    /// Where the hand points, for a pointer along `dir` in the camera's own frame: over the panel of what it holds, where
    /// it last pointed beside it.
    pub fn aims(&mut self, dir: DVec3, ui: Option<&crate::menu::UiOutput>) -> DVec3 {
        match self.aim {
            Some(aim) if ui.is_some_and(|ui| ui.over) => aim,
            _ => *self.aim.insert(dir),
        }
    }

    /// For one frame: `left` is down, there were `clicks` since the last one, and `ui` is what the menus and panels gave.
    pub fn closed(&mut self, left: bool, clicks: u32, ui: Option<&crate::menu::UiOutput>) -> bool {
        let (took, stays) = ui.map_or((false, false), |ui| (ui.took[2], ui.stays));
        self.spent &= left;
        let begins = stays && !self.stayed;
        self.stayed = stays;
        if !stays {
            self.put_down = false;
            return left && !took && !self.spent;
        }
        // The button went up before the view showed what it took: it was let go of like any other thing.
        self.put_down |= begins && !left;
        if clicks > 0 && !took {
            (self.put_down, self.spent) = (true, left);
        }
        !self.put_down
    }
}

/// A strike in progress (module doc).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Strike {
    /// F held: the frozen ray and axis, the cursor height at the press, and the draw so far (metres, `<= 0`).
    Drawing { origin: Pos, dir: DVec3, axis: DVec3, y0: f64, along: f64 },
    /// F let go: the hand moves along the axis at `speed` until `strike_follow` past the start.
    Thrusting { origin: Pos, dir: DVec3, axis: DVec3, along: f64, speed: f64 },
    /// After a thrust: the hand's leftover offset from the ray (a world vector) eases back to zero.
    Returning { offset: DVec3 },
}

pub struct DesktopHand {
    settings: DesktopHandSettings,
    depth: f64,
    closed: bool,
    roll: f64,
    discontinuity: u32,
    last: Option<(HostTime, WorldPose)>,
    velocity: DVec3,
    strike: Option<Strike>,
}

impl DesktopHand {
    pub fn new(settings: DesktopHandSettings) -> DesktopHand {
        DesktopHand {
            settings,
            depth: settings.start_depth,
            closed: false,
            roll: 0.0,
            discontinuity: 0,
            last: None,
            velocity: DVec3::ZERO,
            strike: None,
        }
    }

    pub fn depth(&self) -> f64 {
        self.depth
    }

    /// One display frame: the hand's world pose, and its `HandInput` in the rig frame.
    pub fn update(&mut self, input: &PointerInput, targets: &[Target], rig: &RigTransform) -> (WorldPose, HandInput) {
        let s = self.settings;
        let dt = self.last.map_or(0.0, |(t, _)| input.at.secs_since(t)).max(0.0);
        let dir = input.dir.normalize_or(DVec3::NEG_Z);
        if input.left && !self.closed {
            self.closed = true; // grab: the depth locks where it is
        } else if !input.left && self.closed {
            self.closed = false;
        }
        self.depth = (self.depth + input.wheel * s.wheel_step).clamp(s.min_depth, s.max_depth);
        if !self.closed {
            if let Some(hit) = first_hit(input.origin, dir, targets) {
                let want = if input.shift { hit + s.push_past } else { (hit - s.hover_gap).max(s.min_depth) };
                if input.shift {
                    // Driven along the ray at about push_speed, never teleported into the solid.
                    let step = s.push_speed * dt;
                    self.depth += (want - self.depth).clamp(-step, step);
                } else {
                    if (want - self.depth).abs() > s.jump {
                        self.discontinuity += 1;
                    }
                    self.depth = want;
                }
            }
            self.depth = self.depth.clamp(s.min_depth, s.max_depth);
        }
        self.roll += input.roll * s.roll_rate * dt;
        let (origin, dir, offset) = self.strike_step(input, dir, dt);
        let rot = (grip_along(dir) * DQuat::from_rotation_y(self.roll)).normalize();
        let pose = WorldPose { pos: origin, rot }.moved(dir * self.depth + offset);
        if let Some((t, p)) = self.last
            && input.at > t
        {
            let v = offset_vec(pose.pos - p.pos) / input.at.secs_since(t);
            // A light smoothing, so a throw reads the motion of the last few frames.
            self.velocity = self.velocity * 0.5 + v * 0.5;
        }
        self.last = Some((input.at, pose));
        let r_inv = quat(rig.rotation).inverse();
        let k = 1.0 / (rig.scale as f64).max(1e-9);
        let local = (r_inv * offset_vec(pose.pos - rig.pos)) * k;
        let lrot = (r_inv * pose.rot).normalize();
        let lvel = (r_inv * self.velocity) * k;
        let hand = HandInput {
            hand: Hand::Right,
            source: HandSource::Desktop,
            sampled_at: input.at,
            tracked: true,
            pose: RigPose {
                position: [local.x as f32, local.y as f32, local.z as f32],
                orientation: [lrot.x as f32, lrot.y as f32, lrot.z as f32, lrot.w as f32],
            },
            linear_velocity: Some([lvel.x as f32, lvel.y as f32, lvel.z as f32]),
            angular_velocity: None,
            grip: if self.closed { 1.0 } else { 0.0 },
            closed: self.closed,
            discontinuity: self.discontinuity,
            fingers: None,
        };
        (pose, hand)
    }
}

impl DesktopHand {
    /// Whether a strike is drawing, thrusting or easing back.
    pub fn striking(&self) -> bool {
        self.strike.is_some()
    }

    /// One frame of the strike (module doc): the ray to place the hand on (frozen while drawing and thrusting) and the
    /// hand's offset from its place on it.
    fn strike_step(&mut self, input: &PointerInput, dir: DVec3, dt: f64) -> (Pos, DVec3, DVec3) {
        let s = self.settings;
        let dt = dt.min(s.strike_max_dt);
        let next = match self.strike {
            None => match input.held_axis {
                Some(axis) if self.closed && input.strike => {
                    Some(Strike::Drawing { origin: input.origin, dir, axis, y0: input.cursor_y, along: 0.0 })
                }
                _ => None,
            },
            Some(Strike::Drawing { .. }) if !self.closed => None,
            Some(Strike::Drawing { origin, dir, axis, y0, .. }) => {
                let along = -((input.cursor_y - y0) * s.strike_per_px).clamp(0.0, s.strike_max_draw);
                if input.strike {
                    Some(Strike::Drawing { origin, dir, axis, y0, along })
                } else if -along >= s.strike_dead_zone {
                    let speed = (s.strike_max_speed * (-along / s.strike_max_draw)).max(s.strike_min_speed);
                    Some(Strike::Thrusting { origin, dir, axis, along, speed })
                } else {
                    None
                }
            }
            Some(Strike::Thrusting { origin, dir: d, axis, along, speed }) => {
                let along = (along + speed * dt).min(s.strike_follow);
                if along >= s.strike_follow || !self.closed {
                    // The thrust's end, relative to where the live ray puts the hand, eased back from there.
                    let end = WorldPose { pos: origin, rot: DQuat::IDENTITY }.moved(d * self.depth + axis * along);
                    let live = WorldPose { pos: input.origin, rot: DQuat::IDENTITY }.moved(dir * self.depth);
                    Some(Strike::Returning { offset: offset_vec(end.pos - live.pos) })
                } else {
                    Some(Strike::Thrusting { origin, dir: d, axis, along, speed })
                }
            }
            Some(Strike::Returning { offset }) => {
                let (step, len) = (s.strike_return * dt, offset.length());
                (len > step).then(|| Strike::Returning { offset: offset * ((len - step) / len) })
            }
        };
        self.strike = next;
        match next {
            Some(Strike::Drawing { origin, dir, axis, along, .. })
            | Some(Strike::Thrusting { origin, dir, axis, along, .. }) => (origin, dir, axis * along),
            Some(Strike::Returning { offset }) => (input.origin, dir, offset),
            None => (input.origin, dir, DVec3::ZERO),
        }
    }
}

/// The desktop hand's samples, read by the simulation thread like pe-xr's tracked hands.
#[derive(Default)]
pub struct DesktopHandFeed {
    ring: Mutex<VecDeque<HandInput>>,
}

impl DesktopHandFeed {
    const KEEP: usize = 64;

    pub fn push(&self, h: HandInput) {
        let mut r = self.ring.lock().expect("hand ring");
        r.push_back(h);
        while r.len() > Self::KEEP {
            r.pop_front();
        }
    }
}

impl HandFeed for DesktopHandFeed {
    /// The newest sample at or before `at`; the oldest if all are later.
    fn hand_at(&self, hand: Hand, at: HostTime) -> Option<HandInput> {
        if hand != Hand::Right {
            return None;
        }
        let r = self.ring.lock().expect("hand ring");
        r.iter().rev().find(|h| h.sampled_at <= at).or(r.front()).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::Offset;

    fn at(x: f64, y: f64, z: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, y, z])).unwrap()
    }

    const RIG: RigTransform = RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 };

    fn input(t_ms: i64, left: bool, shift: bool) -> PointerInput {
        PointerInput::plain(HostTime::from_millis(t_ms), Pos::ORIGIN, DVec3::NEG_Z, left, shift, 0.0, 0.0)
    }

    #[test]
    fn hovering_stops_short_and_a_jump_is_a_discontinuity() {
        let mut h = DesktopHand::new(DesktopHandSettings::default());
        let ball = [Target::sphere(at(0.0, 0.0, -2.0), 0.5)];
        let (p, i) = h.update(&input(0, false, false), &ball, &RIG);
        assert!((h.depth() - 1.47).abs() < 1e-9);
        assert!((offset_vec(p.pos - Pos::ORIGIN).z + 1.47).abs() < 1e-9);
        assert_eq!(i.discontinuity, 0, "1.5 m to 1.47 m is not a jump");
        let far = [Target::sphere(at(0.0, 0.0, -6.0), 0.5)];
        let (_, i) = h.update(&input(16, false, false), &far, &RIG);
        assert_eq!(i.discontinuity, 1);
        assert!(!i.closed && i.source == HandSource::Desktop);
    }

    /// The hand's pose is a grip pose (OpenXR's axes, 12-21 point 8), as a controller's is: the fingers (-Y) run
    /// along the ray, the right palm (-X) faces down while unrolled, and Q / E roll it about the ray.
    #[test]
    fn the_hand_is_a_grip_pose_with_its_fingers_along_the_ray() {
        for dir in [DVec3::NEG_Z, DVec3::new(0.6, -0.3, -0.7).normalize(), DVec3::new(-0.2, 0.5, -0.8).normalize()] {
            let mut h = DesktopHand::new(DesktopHandSettings::default());
            let at0 = PointerInput::plain(HostTime::from_millis(0), Pos::ORIGIN, dir, false, false, 0.0, 0.0);
            let (p, i) = h.update(&at0, &[], &RIG);
            assert!((p.rot * DVec3::NEG_Y).dot(dir) > 0.999, "{dir}: fingers {}", p.rot * DVec3::NEG_Y);
            let palm = p.rot * DVec3::NEG_X;
            assert!(palm.dot(dir).abs() < 1e-6 && palm.y < -0.4, "{dir}: palm {palm}");
            let q = i.pose.orientation;
            assert!(
                (DQuat::from_xyzw(q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64) * DVec3::NEG_Y).dot(dir) > 0.999
            );
            // Rolled for a second: still along the ray, the palm turned about it.
            let rolled = PointerInput {
                roll: 1.0,
                ..PointerInput::plain(HostTime::from_millis(1000), Pos::ORIGIN, dir, false, false, 0.0, 0.0)
            };
            let (r, _) = h.update(&rolled, &[], &RIG);
            assert!((r.rot * DVec3::NEG_Y).dot(dir) > 0.999);
            assert!((r.rot * DVec3::NEG_X).dot(palm) < 0.999, "rolled");
        }
    }

    #[test]
    fn a_grab_locks_the_depth_and_the_wheel_moves_it() {
        let mut h = DesktopHand::new(DesktopHandSettings::default());
        let ball = [Target::sphere(at(0.0, 0.0, -2.0), 0.5)];
        h.update(&input(0, false, false), &ball, &RIG);
        let (_, i) = h.update(&input(16, true, false), &[], &RIG);
        assert!(i.closed && i.grip == 1.0);
        let d = h.depth();
        h.update(&input(32, true, false), &[Target::sphere(at(0.0, 0.0, -0.8), 0.1)], &RIG);
        assert_eq!(h.depth(), d, "locked while closed");
        h.update(&PointerInput { wheel: 2.0, ..input(48, true, false) }, &[], &RIG);
        assert!((h.depth() - (d + 0.2)).abs() < 1e-9);
    }

    #[test]
    fn a_strike_draws_back_along_the_held_axis_thrusts_past_the_start_and_eases_back() {
        let mut h = DesktopHand::new(DesktopHandSettings::default());
        let ball = [Target::sphere(at(0.0, 0.0, -2.0), 0.5)];
        h.update(&input(0, false, false), &ball, &RIG);
        let (start, _) = h.update(&input(10, true, false), &[], &RIG);
        // Held along x, the ray along -z: the axis is the held solid's, not the ray.
        let cue = Target {
            pose: WorldPose { pos: at(0.0, 0.0, -1.47), rot: DQuat::from_rotation_z(-std::f64::consts::FRAC_PI_2) },
            solid: Solid::Capsule { radius: 0.012, half_height: 0.72 },
        };
        let axis = long_axis(&cue, DVec3::new(0.3, 0.0, -1.0).normalize());
        assert!((axis - DVec3::X).length() < 1e-9, "{axis}");
        let held = |t, strike, y| PointerInput { strike, cursor_y: y, held_axis: Some(axis), ..input(t, true, false) };
        h.update(&held(20, true, 100.0), &[], &RIG);
        // 200 px down draws 0.2 m back along +x's opposite; the cursor's ray is frozen meanwhile.
        let (drawn, _) =
            h.update(&PointerInput { dir: DVec3::new(1.0, 0.0, -1.0), ..held(30, true, 300.0) }, &[], &RIG);
        let d = offset_vec(drawn.pos - start.pos);
        assert!((d - DVec3::new(-0.2, 0.0, 0.0)).length() < 1e-9, "{d}");
        // Let go of F: the thrust starts from the draw, at 8 m/s x 0.2 / 0.3, up to 0.12 m past the start.
        h.update(&held(40, false, 300.0), &[], &RIG);
        let (p1, _) = h.update(&held(50, false, 300.0), &[], &RIG);
        let x1 = offset_vec(p1.pos - start.pos).x;
        assert!((x1 - (-0.2 + 8.0 * 0.2 / 0.3 * 0.01)).abs() < 1e-9, "{x1}");
        let mut t = 50;
        let mut most: f64 = x1;
        while h.striking() && t < 3000 {
            t += 10;
            let (p, _) = h.update(&held(t, false, 300.0), &[], &RIG);
            most = most.max(offset_vec(p.pos - start.pos).x);
        }
        assert!((most - 0.12).abs() < 1e-9, "the thrust carries 0.12 m past the start: {most}");
        assert!(!h.striking(), "eased back by {t} ms");
        let (end, _) = h.update(&held(t + 10, false, 300.0), &[], &RIG);
        assert!(offset_vec(end.pos - start.pos).length() < 1e-9, "back on the ray");
    }

    /// A hand holding a solid along `axis` at t = 10 ms, F pressed at 20 ms with the cursor at 100 px.
    fn holding(axis: DVec3) -> (DesktopHand, Pos, impl Fn(i64, bool, f64) -> PointerInput) {
        let mut h = DesktopHand::new(DesktopHandSettings::default());
        let ball = [Target::sphere(at(0.0, 0.0, -2.0), 0.5)];
        h.update(&input(0, false, false), &ball, &RIG);
        let (start, _) = h.update(&input(10, true, false), &[], &RIG);
        let held =
            move |t, strike, y| PointerInput { strike, cursor_y: y, held_axis: Some(axis), ..input(t, true, false) };
        h.update(&held(20, true, 100.0), &[], &RIG);
        (h, start.pos, held)
    }

    #[test]
    fn a_tiny_draw_does_nothing_and_a_short_one_ends_quickly() {
        // 1 px (1 mm, under the 5 mm dead zone): letting go of F ends the strike at once.
        let (mut h, _, held) = holding(DVec3::NEG_Z);
        h.update(&held(30, true, 101.0), &[], &RIG);
        h.update(&held(40, false, 101.0), &[], &RIG);
        assert!(!h.striking(), "a 1 px draw is cancelled");
        // 6 px: the thrust runs at the 1 m/s floor, so its 0.126 m are done in well under 300 ms.
        let (mut h, _, held) = holding(DVec3::NEG_Z);
        h.update(&held(30, true, 106.0), &[], &RIG);
        h.update(&held(40, false, 106.0), &[], &RIG);
        let mut t = 40;
        while matches!(h.strike, Some(Strike::Thrusting { .. })) {
            t += 10;
            h.update(&held(t, false, 106.0), &[], &RIG);
        }
        assert!(t - 40 <= 200, "the thrust took {} ms", t - 40);
    }

    #[test]
    fn a_hitch_does_not_make_the_thrust_jump() {
        // A full draw thrusts at 8 m/s; a 300 ms frame steps it by 50 ms (0.4 m) at most, not to its end at once.
        let (mut h, start, held) = holding(DVec3::NEG_Z);
        h.update(&held(30, true, 400.0), &[], &RIG);
        h.update(&held(40, false, 400.0), &[], &RIG);
        let (p, _) = h.update(&held(340, false, 400.0), &[], &RIG);
        let along = -offset_vec(p.pos - start).z;
        assert!((along - (-0.3 + 8.0 * 0.05)).abs() < 1e-9, "{along}");
    }

    #[test]
    fn a_strike_needs_something_held() {
        let mut h = DesktopHand::new(DesktopHandSettings::default());
        h.update(&PointerInput { strike: true, cursor_y: 0.0, ..input(0, false, false) }, &[], &RIG);
        assert!(!h.striking(), "an open hand doesn't strike");
        h.update(&PointerInput { strike: true, ..input(10, true, false) }, &[], &RIG);
        assert!(!h.striking(), "holding nothing drawable doesn't strike");
    }

    #[test]
    fn a_push_drives_past_the_surface_at_about_a_metre_a_second() {
        let mut h = DesktopHand::new(DesktopHandSettings::default());
        let ball = [Target::sphere(at(0.0, 0.0, -2.0), 0.5)];
        h.update(&input(0, false, false), &ball, &RIG);
        let mut t = 0;
        for _ in 0..30 {
            t += 10;
            h.update(&input(t, false, true), &ball, &RIG);
        }
        // 0.3 s at 1 m/s from 1.47 m, capped at 1.6 m (10 cm past the surface at 1.5 m).
        assert!((h.depth() - 1.6).abs() < 1e-6, "{}", h.depth());
    }

    fn floor_box() -> Target {
        // The pit's floor (pe-world preset): half extents [2.0, 0.5, 2.0], its centre 0.5 m below the top.
        Target {
            pose: WorldPose { pos: at(0.0, -0.5, 0.0), rot: DQuat::IDENTITY },
            solid: Solid::Box { half_extents: DVec3::new(2.0, 0.5, 2.0) },
        }
    }

    #[test]
    fn a_box_is_hit_as_a_box_and_never_from_inside() {
        let eye = at(0.0, 1.6, 1.5);
        let floor = floor_box();
        // Its bounding sphere (radius 2.87 m) holds the eye: the old test gave a hit at 0 here.
        assert!(offset_vec(eye - floor.pose.pos).length() < DVec3::new(2.0, 0.5, 2.0).length());
        let down = DVec3::new(0.0, -1.0, -0.2).normalize();
        let hit = first_hit(eye, down, &[floor]).expect("the floor's top");
        assert!((hit - 1.6 / down.y.abs()).abs() < 1e-9, "{hit}");
        assert_eq!(first_hit(eye, DVec3::Y, &[floor]), None, "looking up misses it");
        assert_eq!(first_hit(at(0.0, -0.2, 0.0), DVec3::NEG_Y, &[floor]), None, "from inside: no hit");
        // Rotated a quarter turn about y, a long thin box is hit on its long side.
        let bar = Target {
            pose: WorldPose { pos: at(0.0, 0.0, -3.0), rot: DQuat::from_rotation_y(std::f64::consts::FRAC_PI_2) },
            solid: Solid::Box { half_extents: DVec3::new(0.1, 0.1, 1.0) },
        };
        let h = first_hit(Pos::ORIGIN, DVec3::new(0.25, 0.0, -1.0), &[bar]).expect("the bar's long side");
        assert!((h - 2.9 * DVec3::new(0.25, 0.0, -1.0).length()).abs() < 1e-9, "{h}");
    }

    #[test]
    fn spheres_and_capsules_are_hit_where_the_ray_enters() {
        let ball = Target::sphere(at(0.0, 0.0, -2.0), 0.5);
        assert!((first_hit(Pos::ORIGIN, DVec3::NEG_Z, &[ball]).unwrap() - 1.5).abs() < 1e-9);
        assert_eq!(first_hit(at(0.0, 0.0, -2.1), DVec3::NEG_Z, &[ball]), None, "from inside: no hit");
        assert_eq!(first_hit(Pos::ORIGIN, DVec3::Z, &[ball]), None, "behind");
        let cap = Target {
            pose: WorldPose { pos: at(0.0, 0.0, -2.0), rot: DQuat::IDENTITY },
            solid: Solid::Capsule { radius: 0.2, half_height: 0.5 },
        };
        let side = first_hit(Pos::ORIGIN, DVec3::NEG_Z, &[cap]).unwrap();
        assert!((side - 1.8).abs() < 1e-9, "the side: {side}");
        let top = first_hit(at(0.0, 3.0, -2.0), DVec3::NEG_Y, &[cap]).unwrap();
        assert!((top - 2.3).abs() < 1e-9, "the top cap: {top}");
        assert_eq!(first_hit(at(0.0, 0.6, -2.0), DVec3::NEG_Y, &[cap]), None, "inside the top cap");
        // The nearest of several, wherever they are in the list.
        let near = Target::sphere(at(0.0, 0.0, -1.0), 0.1);
        assert!((first_hit(Pos::ORIGIN, DVec3::NEG_Z, &[cap, ball, near]).unwrap() - 0.9).abs() < 1e-9);
    }

    #[test]
    fn a_shape_takes_the_objects_scale() {
        let pose = WorldPose { pos: at(0.0, 0.0, -3.0), rot: DQuat::IDENTITY };
        let b = Target::of_shape(pose, &Shape::Box { half_extents: [0.5, 0.5, 0.5] }, [2.0, 1.0, 1.0], 9.9);
        assert_eq!(b.solid, Solid::Box { half_extents: DVec3::new(1.0, 0.5, 0.5) });
        let s = Target::of_shape(pose, &Shape::Sphere { radius: 0.1 }, [1.0, 3.0, 1.0], 9.9);
        assert_eq!(s.solid, Solid::Sphere { radius: 0.1f32 as f64 * 3.0 });
        let m = Target::of_shape(pose, &Shape::Mesh(pe_seams::BlobRef(pe_seams::Hash([0; 32]))), [1.0; 3], 0.7);
        assert_eq!(m.solid, Solid::Sphere { radius: 0.7 });
    }

    #[test]
    fn hovering_over_the_floor_puts_the_hand_on_it_not_at_the_eye() {
        // The M1 session's bug: from a spawn slot the hand sat at min_depth (0.2 m) on every frame.
        let mut h = DesktopHand::new(DesktopHandSettings::default());
        let eye = at(0.0, 1.6, 1.5);
        let dir = DVec3::new(0.0, -1.0, -1.0).normalize();
        h.update(&PointerInput { origin: eye, dir, ..input(0, false, false) }, &[floor_box()], &RIG);
        let want = 1.6 * 2f64.sqrt() - 0.03;
        assert!((h.depth() - want).abs() < 1e-9, "{} against {want}", h.depth());
    }

    #[test]
    fn the_feed_returns_the_sample_for_a_frame() {
        let f = DesktopHandFeed::default();
        let mut h = DesktopHand::new(DesktopHandSettings::default());
        for k in 0..5 {
            let (_, i) = h.update(&input(k * 16, false, false), &[], &RIG);
            f.push(i);
        }
        assert_eq!(f.hand_at(Hand::Right, HostTime::from_millis(40)).unwrap().sampled_at, HostTime::from_millis(32));
        assert!(f.hand_at(Hand::Left, HostTime::from_millis(40)).is_none());
    }
}
