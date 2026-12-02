//! The fox's body model (render.md 8.5): one player's drawn pose, from what the view says about them. Display only.
//!
//! - **Root:** at the body's feet (the body root's pose, world-model.md 8.2), turned to the body's yaw. The yaw follows
//!   the head's facing past a dead zone that closes while walking, so the body turns with a turning head but not with
//!   every glance.
//! - **Legs and body:** @avatar-modeler's clips (anim/CLIPS.md). Idle runs on the clip clock (this machine's display
//!   clock: the frame's drawn time); walk advances with the feet's speed over the ground, so a foot doesn't slide (up to a
//!   cap); jump
//!   plays takeoff, air and landing from the body's vertical velocity.
//! - **Head, spine, arms:** pe-anim's aim and two-bone IK. The spine leans so the head joint lands under the drawn head;
//!   the neck and head turn to its orientation; each arm reaches the drawn hand, the elbow toward a fixed pole (down,
//!   back and out), and the hand turns its fingers along the hand's forward.
//!
//! The memory kept between frames (the yaw, the walk phase, the smoothed speed, the air state and its timers, the last
//! time) is display memory, and so is the last feet the caller keeps: if a limb ever matters to the game it becomes
//! agreed controller state (render.md 8.5). The solvers keep none.

use crate::avatar::AvatarAsset;
use pe_anim::ik::{aim, rotate_joint, set_model_rotation, two_bone_apply};
use pe_anim::math::{
    Quat, Transform, Vec3, add, from_axis_angle, len, nlerp, normalize_or, qconj, qmul, rotate, scale, sub,
};
use pe_anim::{Layer, Pose, blend};

/// The walk and run clips' ground speeds, m/s (anim/CLIPS.md): full stick is 5.0 m/s (pe-physics PLAYER max_walk).
pub const WALK_SPEED: f32 = 1.1;
pub const RUN_SPEED: f32 = 5.0;
/// The speeds across which walk gives way to run, m/s: walk looks hurried past about 1.6 times its rate [I, tuning].
pub const RUN_FROM: f32 = 1.6;
pub const RUN_TO: f32 = 3.5;
/// The body's yaw dead zone when standing, radians (35 degrees) [I, tuning].
pub const YAW_DEAD_ZONE: f32 = 0.61;
/// The upward speed at which the body counts as having jumped, m/s, and the downward speed at which it falls [I]. A
/// jump starts at about 5.2 m/s; 2.5 m/s is past what running up a ramp gives (5 m/s up a 30 degree slope).
pub const JUMP_UP: f32 = 2.5;
pub const FALL_DOWN: f32 = -2.5;
/// A landing is an impact: the body was falling faster than this, m/s, and its vertical speed is now near zero.
pub const LAND_FROM: f32 = -1.0;
/// Near zero, m/s.
pub const STILL: f32 = 0.3;
/// In the air, a vertical speed near zero for this long, s, is a landing too (on a ledge at the jump's top, with no
/// impact): longer than a jump's apex, which passes through `STILL` in about 60 ms [I].
pub const STILL_LANDS: f64 = 0.25;
/// The fastest ground speed a sample may give, m/s: past it the feet's move was a correction or a snap, not a step,
/// and the sample is skipped (the legs would flail for half a second).
pub const MAX_GROUND_SPEED: f32 = 2.0 * RUN_SPEED;
/// Where the wrist sits behind the drawn hand's centre, along its forward, m [I, tuning with @xr-eng].
pub const WRIST_BACK: f32 = 0.08;
/// The eyes' midpoint from the head joint in the rest pose, in the drawn head's frame (x right, y up, -z forward), m
/// [V, the rig: eyes at (±0.034, 1.599, 0.04), head joint at (0, 1.53, -0.005)].
pub const EYES_FROM_HEAD: Vec3 = [0.0, 0.069, -0.045];

/// The joints the body model drives, by the rig's VRM names.
#[derive(Clone, Debug)]
pub struct FoxRig {
    pub spine: [usize; 3],
    pub neck: usize,
    pub head: usize,
    /// Left then right: upper arm, lower arm, hand, middle finger's first joint.
    pub arms: [[usize; 4]; 2],
    /// The clips: idle, walk, jump_start, jump_air, jump_land, run.
    pub clips: [usize; 6],
}

impl FoxRig {
    pub fn of(fox: &AvatarAsset) -> Option<FoxRig> {
        let j = |n: &str| fox.skeleton.find(n);
        let arm = |s: &str| {
            Some([
                j(&format!("{s}UpperArm"))?,
                j(&format!("{s}LowerArm"))?,
                j(&format!("{s}Hand"))?,
                j(&format!("{s}MiddleProximal"))?,
            ])
        };
        let c = |n: &str| fox.clips.iter().position(|(c, _)| c.name == n);
        Some(FoxRig {
            spine: [j("spine")?, j("chest")?, j("upperChest")?],
            neck: j("neck")?,
            head: j("head")?,
            arms: [arm("left")?, arm("right")?],
            clips: [c("idle")?, c("walk")?, c("jump_start")?, c("jump_air")?, c("jump_land")?, c("run")?],
        })
    }
}

/// A pose in the frame of the drawn world, relative to the frame's anchor (render.md 5): a position and a rotation.
pub type Placed = (Vec3, Quat);

/// What the view says about one player this display frame.
#[derive(Clone, Copy, Debug)]
pub struct FoxInput {
    /// The clip clock, seconds: this machine's display clock (the frame's drawn time). Display only (render.md 8.5).
    pub time: f64,
    /// The feet, relative to the anchor, and their displacement since the last frame this driver saw (from the
    /// world positions, in f64, before the cast: render.md 5).
    pub feet: Vec3,
    pub moved: Vec3,
    /// The body's velocity, m/s (walking, falling, jumping; not the room-scale step).
    pub velocity: Vec3,
    pub head: Option<Placed>,
    /// Left, right.
    pub hands: [Option<Placed>; 2],
    /// Draw no head (the local player's own fox in VR: the camera is in it).
    pub hide_head: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Air {
    Ground,
    /// In the air since this clip time.
    Up(f64),
    /// Landed at this clip time.
    Landed(f64),
}

/// One player's display memory.
#[derive(Clone, Debug)]
pub struct FoxDriver {
    yaw: Option<f32>,
    /// The gait's phase, 0 to 1: walk and run share it (both start at the left foot's touch-down).
    phase: f32,
    /// Smoothed horizontal speed, m/s.
    speed: f32,
    last_time: Option<f64>,
    air: Air,
    /// The last frame's vertical speed, m/s, and since when (clip time) it has been near zero in the air.
    last_vy: f32,
    still_since: Option<f64>,
}

impl Default for FoxDriver {
    fn default() -> Self {
        FoxDriver {
            yaw: None,
            phase: 0.0,
            speed: 0.0,
            last_time: None,
            air: Air::Ground,
            last_vy: 0.0,
            still_since: None,
        }
    }
}

/// A posed fox: the root (model to anchor-relative world) and each joint's model transform.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FoxPose {
    pub root: Transform,
    pub model: Vec<Transform>,
}

/// The yaw whose forward (-Z turned about +Y) is the horizontal part of `dir`; `None` when that part is zero.
fn yaw_of(dir: Vec3) -> Option<f32> {
    let h = [dir[0], 0.0, dir[2]];
    (len(h) > 1e-4).then(|| pe_anim::dmath::atan2(-h[0], -h[2]))
}

fn wrap(a: f32) -> f32 {
    let tau = std::f32::consts::TAU;
    let r = a - (a / tau + 0.5).floor() * tau;
    if r.is_finite() { r } else { 0.0 }
}

impl FoxDriver {
    /// Pose the fox for this frame.
    pub fn pose(&mut self, fox: &AvatarAsset, rig: &FoxRig, input: &FoxInput, out: &mut FoxPose) {
        let dt = match self.last_time {
            Some(t) if input.time > t => ((input.time - t) as f32).min(0.25),
            _ => 0.0,
        };
        self.last_time = Some(input.time);
        // Speed over the ground, from the feet's displacement (it includes room-scale steps the velocity lacks).
        let ground = len([input.moved[0], 0.0, input.moved[2]]);
        if dt > 0.0 && ground / dt <= MAX_GROUND_SPEED {
            let k = dt / (dt + 0.12);
            self.speed += (ground / dt - self.speed) * k;
        }
        let walk_w = smoothstep(0.08, 0.45, self.speed);
        let run_w = smoothstep(RUN_FROM, RUN_TO, self.speed);
        // Air state from the body's vertical velocity.
        // A landing is an impact (falling, then still), or a stillness that outlasts a jump's top.
        let vy = input.velocity[1];
        let still = vy.abs() < STILL;
        self.still_since = if still { Some(self.still_since.unwrap_or(input.time)) } else { None };
        let impact = still && self.last_vy < LAND_FROM;
        let stayed = self.still_since.is_some_and(|t| input.time - t >= STILL_LANDS);
        self.last_vy = vy;
        self.air = match self.air {
            Air::Ground | Air::Landed(_) if vy > JUMP_UP || vy < FALL_DOWN => Air::Up(input.time),
            Air::Up(_) if impact || stayed => Air::Landed(input.time),
            Air::Landed(at) if input.time - at > 0.4 => Air::Ground,
            a => a,
        };
        // Yaw: toward the head's facing, past a dead zone that closes as the walk comes in.
        let head_fwd = input.head.map(|(_, r)| rotate(r, [0.0, 0.0, -1.0]));
        let want = head_fwd.and_then(yaw_of).or_else(|| yaw_of(input.velocity));
        let yaw = match (self.yaw, want) {
            (None, w) => w.unwrap_or(0.0),
            (Some(y), Some(w)) => {
                let d = wrap(w - y);
                let dead = YAW_DEAD_ZONE * (1.0 - walk_w);
                if d.abs() > dead { wrap(y + d - dead * d.signum()) } else { y }
            }
            (Some(y), None) => y,
        };
        self.yaw = Some(yaw);
        // The model faces +Z; the engine's yaw 0 faces -Z: a half turn, then the yaw.
        let root_r =
            qmul(from_axis_angle([0.0, 1.0, 0.0], yaw), from_axis_angle([0.0, 1.0, 0.0], std::f32::consts::PI));
        out.root = Transform { t: input.feet, r: root_r, s: [1.0; 3] };

        // Clips.
        let clip = |i: usize| &fox.clips[rig.clips[i]].0;
        let rest = fox.skeleton.rest_pose();
        let sample = |i: usize, t: f64, looping: bool| {
            let c = clip(i);
            let mut p = rest.clone();
            c.sample(c.local_time(t as f32, looping), &mut p);
            p
        };
        let idle_t = input.time % f64::from(clip(0).duration);
        let idle = sample(0, idle_t, true);
        // Cycles per second at this speed, each clip's own (a planted foot moves back at the clip's speed), blended
        // as the clips are: the feet slide only as far as the blend mixes two strides.
        let cycles = |speed: f32, i: usize| self.speed / speed / clip(i).duration;
        let rate = cycles(WALK_SPEED, 1) * (1.0 - run_w) + cycles(RUN_SPEED, 5) * run_w;
        self.phase = (self.phase + rate * dt).fract();
        let walk = sample(1, f64::from(self.phase * clip(1).duration), true);
        let run = sample(5, f64::from(self.phase * clip(5).duration), true);
        let mut ground = Pose(Vec::new());
        blend(
            &rest,
            &[
                Layer { pose: &idle, weight: 1.0 - walk_w, mask: None },
                Layer { pose: &walk, weight: walk_w * (1.0 - run_w), mask: None },
                Layer { pose: &run, weight: walk_w * run_w, mask: None },
            ],
            &mut ground,
        );
        let mut pose = Pose(Vec::new());
        match self.air {
            Air::Ground => pose = ground,
            Air::Up(at) => {
                // Takeoff from its crouch (0.1 s, as the body launches the instant jump is pressed), into the air loop.
                let t = input.time - at;
                let start = sample(2, 0.1 + t, false);
                let air = sample(3, t, true);
                let w = smoothstep(0.0, 0.1, t as f32);
                blend(
                    &rest,
                    &[Layer { pose: &start, weight: 1.0 - w, mask: None }, Layer { pose: &air, weight: w, mask: None }],
                    &mut pose,
                );
            }
            Air::Landed(at) => {
                let t = input.time - at;
                let land = sample(4, t, false);
                let w = smoothstep(0.25, 0.4, t as f32);
                blend(
                    &rest,
                    &[
                        Layer { pose: &land, weight: 1.0 - w, mask: None },
                        Layer { pose: &ground, weight: w, mask: None },
                    ],
                    &mut pose,
                );
            }
        }
        if input.hide_head {
            pose.0[rig.head].s = [0.0; 3];
        }
        let skel = &fox.skeleton;
        let model = &mut out.model;
        skel.model(&pose, model);

        // Into the model frame: the root's inverse.
        let inv = out.root.inverse();
        let local = |p: Placed| (inv.point(p.0), qnormalize4(qmul(qconj(out.root.r), p.1)));
        if let Some(head) = input.head.map(local) {
            // The head joint's target: the eyes' midpoint, less the eyes' offset in the head's frame.
            let target = sub(head.0, rotate(head.1, EYES_FROM_HEAD));
            for (k, &j) in rig.spine.iter().enumerate() {
                let w = [0.35, 0.35, 0.3][k];
                let q = aim(model[j].t, sub(model[rig.head].t, model[j].t), target, w);
                rotate_joint(skel, &mut pose, model, j, q);
            }
            // The head's orientation: the drawn head's, turned into the model's facing; the neck takes 40 % of the turn.
            let flip = from_axis_angle([0.0, 1.0, 0.0], std::f32::consts::PI);
            let rest_head = fox_rest_model_rotation(fox, rig.head);
            let want = qnormalize4(qmul(qmul(head.1, flip), rest_head));
            let delta = qmul(want, qconj(model[rig.head].r));
            rotate_joint(skel, &mut pose, model, rig.neck, nlerp(pe_anim::math::QUAT_ID, delta, 0.4));
            set_model_rotation(skel, &mut pose, model, rig.head, want);
        }
        for (side, hand) in input.hands.iter().enumerate() {
            let Some(hand) = hand.map(local) else { continue };
            let [upper, lower, wrist, finger] = rig.arms[side];
            let fwd = rotate(hand.1, [0.0, 0.0, -1.0]);
            let target = sub(hand.0, scale(fwd, WRIST_BACK));
            // The elbow: down, back (the model faces +Z) and out (+X is the fox's left).
            let out_x = if side == 0 { 1.0 } else { -1.0 };
            let pole = normalize_or([0.3 * out_x, -1.0, -0.6], [0.0, -1.0, 0.0]);
            two_bone_apply(skel, &mut pose, model, [upper, lower, wrist], target, pole);
            let q = aim(model[wrist].t, sub(model[finger].t, model[wrist].t), add(model[wrist].t, fwd), 1.0);
            rotate_joint(skel, &mut pose, model, wrist, q);
        }
    }
}

fn qnormalize4(q: Quat) -> Quat {
    pe_anim::math::qnormalize(q)
}

/// Joint `j`'s model rotation in the rest pose.
fn fox_rest_model_rotation(fox: &AvatarAsset, j: usize) -> Quat {
    let mut m = Vec::new();
    fox.skeleton.model(&fox.skeleton.rest_pose(), &mut m);
    m[j].r
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    if t.is_finite() { t * t * (3.0 - 2.0 * t) } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(time: f64) -> FoxInput {
        FoxInput {
            time,
            feet: [0.0; 3],
            moved: [0.0; 3],
            velocity: [0.0; 3],
            head: None,
            hands: [None, None],
            hide_head: false,
        }
    }

    fn world(p: &FoxPose, j: usize) -> Vec3 {
        p.root.point(p.model[j].t)
    }

    #[test]
    fn standing_the_fox_faces_where_the_head_looks_and_its_head_and_hands_land_where_drawn() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).expect("the rig's joints and clips");
        let mut d = FoxDriver::default();
        let mut p = FoxPose::default();
        // Looking along -Z (yaw 0), eyes at 1.6 m, hands forward of the chest at 1.1 m.
        let head = ([0.0, 1.6, 0.0], pe_anim::math::QUAT_ID);
        let hands =
            [Some(([-0.25, 1.1, -0.35], pe_anim::math::QUAT_ID)), Some(([0.25, 1.1, -0.35], pe_anim::math::QUAT_ID))];
        let i = FoxInput { head: Some(head), hands, ..input(1.0) };
        d.pose(fox, &rig, &i, &mut p);
        // The nose ahead: the eyes are in front of the head joint along -Z.
        let eye = world(&p, fox.skeleton.find("leftEye").unwrap());
        let head_j = world(&p, rig.head);
        assert!(eye[2] < head_j[2], "facing -Z: eye {eye:?}, head {head_j:?}");
        // The fox's left hand is the player's left (-X here, facing -Z).
        let lh = world(&p, rig.arms[0][2]);
        let rh = world(&p, rig.arms[1][2]);
        assert!(lh[0] < 0.0 && rh[0] > 0.0, "left {lh:?}, right {rh:?}");
        // The wrists reach their targets, WRIST_BACK behind the drawn hands.
        assert!(len(sub(lh, [-0.25, 1.1, -0.35 + WRIST_BACK])) < 0.01, "{lh:?}");
        assert!(len(sub(rh, [0.25, 1.1, -0.35 + WRIST_BACK])) < 0.01, "{rh:?}");
        // The head joint sits under the drawn eyes (the spine leans what it can).
        let target = sub(head.0, EYES_FROM_HEAD);
        assert!(len(sub(head_j, target)) < 0.05, "head joint {head_j:?} against {target:?}");
        assert!(p.model.iter().all(|t| t.t.iter().chain(&t.r).all(|x| x.is_finite())));
    }

    #[test]
    fn turning_the_head_past_the_dead_zone_turns_the_body_and_a_glance_does_not() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let mut d = FoxDriver::default();
        let mut p = FoxPose::default();
        let look = |deg: f32| Some(([0.0, 1.6, 0.0], from_axis_angle([0.0, 1.0, 0.0], deg.to_radians())));
        d.pose(fox, &rig, &FoxInput { head: look(0.0), ..input(0.0) }, &mut p);
        d.pose(fox, &rig, &FoxInput { head: look(20.0), ..input(0.1) }, &mut p);
        assert_eq!(d.yaw, Some(0.0), "a glance inside the dead zone");
        d.pose(fox, &rig, &FoxInput { head: look(90.0), ..input(0.2) }, &mut p);
        let y = d.yaw.unwrap().to_degrees();
        assert!((y - (90.0 - YAW_DEAD_ZONE.to_degrees())).abs() < 0.1, "turned to the dead zone's edge: {y}");
    }

    #[test]
    fn walking_advances_the_phase_by_distance_and_a_jump_goes_up_and_lands() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let mut d = FoxDriver::default();
        let mut p = FoxPose::default();
        // 1.1 m/s for a second at 60 Hz: about one walk cycle once the speed has settled.
        for k in 0..120 {
            let i = FoxInput { moved: [0.0, 0.0, -1.1 / 60.0], velocity: [0.0, 0.0, -1.1], ..input(k as f64 / 60.0) };
            d.pose(fox, &rig, &i, &mut p);
        }
        assert!((d.speed - 1.1).abs() < 0.02, "speed {}", d.speed);
        let phase = d.phase;
        for k in 120..180 {
            let i = FoxInput { moved: [0.0, 0.0, -1.1 / 60.0], velocity: [0.0, 0.0, -1.1], ..input(k as f64 / 60.0) };
            d.pose(fox, &rig, &i, &mut p);
        }
        assert!(
            (d.phase - phase).abs() < 0.02 || (d.phase - phase).abs() > 0.98,
            "one cycle a second: {phase} -> {}",
            d.phase
        );
        // At full stick, 5 m/s: the run, one cycle per 0.6 s.
        for k in 180..300 {
            let i = FoxInput { moved: [0.0, 0.0, -5.0 / 60.0], velocity: [0.0, 0.0, -5.0], ..input(k as f64 / 60.0) };
            d.pose(fox, &rig, &i, &mut p);
        }
        let phase = d.phase;
        for k in 300..336 {
            let i = FoxInput { moved: [0.0, 0.0, -5.0 / 60.0], velocity: [0.0, 0.0, -5.0], ..input(k as f64 / 60.0) };
            d.pose(fox, &rig, &i, &mut p);
        }
        let step = (d.phase - phase).abs();
        assert!(step < 0.02 || step > 0.98, "one run cycle in 0.6 s: {phase} -> {}", d.phase);
    }

    /// A real jump at 60 Hz: up at 5.2 m/s, through the top (where the vertical speed is near zero for a few frames),
    /// down to the impact. The fox is in the air from takeoff to the impact, never landing at the top (review M1).
    #[test]
    fn a_jump_lands_at_its_impact_not_at_its_top() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let mut d = FoxDriver::default();
        let mut p = FoxPose::default();
        let at = |k: u32| 1.0 + k as f64 / 60.0;
        d.pose(fox, &rig, &input(at(0)), &mut p);
        // 5.2 m/s under 9.81 m/s^2: the top at 0.53 s, back on the ground at 1.06 s (frame 64).
        for k in 1..64 {
            let vy = 5.2 - 9.81 * (k - 1) as f32 / 60.0;
            d.pose(fox, &rig, &FoxInput { velocity: [0.0, vy, 0.0], ..input(at(k)) }, &mut p);
            assert!(matches!(d.air, Air::Up(_)), "frame {k}, vy {vy}: {:?}", d.air);
        }
        d.pose(fox, &rig, &input(at(64)), &mut p);
        assert!(matches!(d.air, Air::Landed(_)), "the impact lands it");
        for k in 65..100 {
            d.pose(fox, &rig, &input(at(k)), &mut p);
        }
        assert_eq!(d.air, Air::Ground);
        // Onto a ledge at the top: no impact, but the stillness outlasts an apex.
        d.pose(fox, &rig, &FoxInput { velocity: [0.0, 5.2, 0.0], ..input(at(100)) }, &mut p);
        for k in 101..140 {
            d.pose(fox, &rig, &input(at(k)), &mut p);
        }
        assert!(!matches!(d.air, Air::Up(_)), "a ledge at the top lands it");
        // Running up a ramp (1.7 m/s upward at 5 m/s) is not a jump.
        for k in 140..200 {
            d.pose(fox, &rig, &FoxInput { velocity: [0.0, 1.7, -4.7], ..input(at(k)) }, &mut p);
        }
        assert_eq!(d.air, Air::Ground);
    }

    /// A correction or a snap moves the feet metres in a frame: the speed ignores it (review L1).
    #[test]
    fn a_snap_of_the_feet_is_not_a_step() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let mut d = FoxDriver::default();
        let mut p = FoxPose::default();
        d.pose(fox, &rig, &input(1.0), &mut p);
        d.pose(fox, &rig, &FoxInput { moved: [10.0, 0.0, 0.0], ..input(1.0 + 1.0 / 60.0) }, &mut p);
        assert_eq!(d.speed, 0.0);
    }

    #[test]
    fn hiding_the_head_collapses_it_and_its_children_only() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let mut p = FoxPose::default();
        FoxDriver::default().pose(fox, &rig, &FoxInput { hide_head: true, ..input(0.0) }, &mut p);
        let ear = fox.skeleton.find("leftEar").unwrap();
        assert_eq!(p.model[ear].s, [0.0; 3]);
        // Blending sums scales by weight, so an unhidden joint's scale is 1 to within rounding.
        assert!(p.model[rig.arms[0][2]].s.iter().all(|x| (x - 1.0).abs() < 1e-5));
    }
}
