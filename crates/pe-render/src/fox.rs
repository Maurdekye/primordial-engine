//! The fox's body model (render.md 8.5): one player's drawn pose, from what the view says about them. Display only.
//!
//! - **Root:** at the body's feet (the body root's pose, world-model.md 8.2), turned to the body's yaw. The yaw follows
//!   the head's facing past a dead zone that closes while walking, so the body turns with a turning head but not with
//!   every glance.
//! - **Legs and body:** @world-fable's clips for Fox 02 (fox-fresh/02/anim/CLIPS02.md). Idle runs on the clip clock
//!   (this machine's display clock: the frame's drawn time); walk advances with the feet's speed over the ground, so a
//!   foot doesn't slide (up to a cap); jump plays takeoff, air and landing from the body's vertical velocity.
//! - **Head, spine, arms:** pe-anim's aim and two-bone IK. The spine leans so the head joint lands under the drawn head;
//!   the neck and head turn to its orientation; each arm reaches the drawn hand, the elbow toward a fixed pole (down,
//!   back and out), and the hand turns its fingers along the grip pose's -Y ([`FINGERS_IN_GRIP`]) and its palm to the
//!   drawn hand's palm (OpenXR's grip pose: the palm faces +X on the left hand, -X on the right).
//! - **Fingers** (the own paw only, [`FoxInput::fingers`]): each finger joint bends toward the palm by the angle a
//!   tracked hand's joints give ([`fingers_from_joints`]), or by a controller's grip ([`fingers_from_grip`]). Only the
//!   bend is followed, not the spread; the thumb's metacarpal is not driven, and the thumb bends straight toward the
//!   palm rather than across it toward the little finger, so a fist's thumb doesn't wrap over the fingers.
//!
//! The memory kept between frames (the yaw, the walk phase, the smoothed speed, the air state and its timers, the last
//! time) is display memory, and so is the last feet the caller keeps: if a limb ever matters to the game it becomes
//! agreed controller state (render.md 8.5). The solvers keep none.

use crate::avatar::AvatarAsset;
use pe_anim::ik::{aim, rotate_joint, set_model_rotation, two_bone_apply};
use pe_anim::math::{
    Quat, Transform, Vec3, add, cross, dot, from_axis_angle, len, nlerp, normalize_or, qconj, qmul, rotate, scale, sub,
};
use pe_anim::{Layer, Pose, blend};

/// The walk and run clips' ground speeds, m/s, as authored: full stick is 5.0 m/s (pe-physics PLAYER max_walk).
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
/// Where the wrist sits behind the drawn hand's centre, along its fingers, m [I, tuning with @xr-eng].
pub const WRIST_BACK: f32 = 0.08;
/// The fingers' direction in a hand's pose: OpenXR's grip pose has -Z through the closed hand from the little finger
/// to the thumb and +X out of the left palm (into the right), so the fingers run along -Y on both hands (12-21 point
/// 8). Every hand source gives a grip pose (xr.md 5.1; the desktop hand too).
pub const FINGERS_IN_GRIP: Vec3 = [0.0, -1.0, 0.0];
/// The fox is drawn this many times its modelled size: its eyes at 1.70 m (the user's ruling on 12-21 point 6,
/// "less scale up + slightly longer arms").
pub const FOX_SCALE: f32 = 1.06;
/// Each arm bone (upper arm, forearm) is drawn this many times its modelled length, along the bone: with
/// [`FOX_SCALE`], a reach of 0.63 m from shoulder to grip, an adult's (12-21 point 6).
pub const ARM_LENGTH: f32 = 1.15;
/// The most the hips drop to bring the head down (a crouch), as a fraction of the leg's length (12-21 point 1a).
pub const MAX_CROUCH: f32 = 0.7;
/// A hand target beyond this many times the arm's reach (shoulder to wrist) starts to let go of the arm, and past
/// [`REACH_DROP_TO`] the arm keeps the clips' pose: a desktop hand hovering on a wall metres away isn't reached for
/// (12-21 point 1b) [I, tuning].
pub const REACH_DROP_FROM: f32 = 1.3;
pub const REACH_DROP_TO: f32 = 1.8;
/// The eyes' midpoint from the head joint in the rest pose, in the drawn head's frame (x right, y up, -z forward), m
/// [V, Fox 02's bind pose: the eyes' vertices centred at (±0.0438, 1.5996, 0.0512), the head joint at (0, 1.5596, 0),
/// the asset facing +z].
pub const EYES_FROM_HEAD: Vec3 = [0.0, 0.040, -0.0512];

/// The clip that shuts the fox's eyes: open (the bind pose) at its start, fully shut at its end. It moves the joints of
/// the eye openings' edges only (`EyelidUpper.L` and so on), and no other clip moves them. It is played by place, not by the clock ([`FoxInput::eyes_shut`]).
pub const EYES_SHUT_CLIP: &str = "eyes_shut";

/// One hand's finger bends: per digit (thumb, index, middle, ring, little), the bend at each of the fox's three
/// joints of that digit (thumb: metacarpal, proximal, distal; fingers: proximal, intermediate, distal), radians,
/// positive toward the palm, 0 straight. A digit that is `None` stays as posed; the thumb's first value is not used
/// (its metacarpal is not driven).
pub type Fingers = [Option<[f32; 3]>; 5];

/// A controller's open hand and fist, radians [I, tuning]: [`fingers_from_grip`] goes from one to the other.
pub const OPEN: [[f32; 3]; 5] =
    [[0.0, 0.1, 0.1], [0.15, 0.2, 0.1], [0.15, 0.2, 0.1], [0.15, 0.2, 0.1], [0.15, 0.2, 0.1]];
pub const FIST: [[f32; 3]; 5] = [[0.0, 0.6, 0.7], [1.4, 1.6, 0.9], [1.45, 1.6, 0.9], [1.5, 1.6, 0.9], [1.5, 1.6, 0.9]];

/// The joints of each digit, by name: thumb, then the fingers.
const DIGITS: [(&str, [&str; 3]); 5] = [
    ("Thumb", ["Metacarpal", "Proximal", "Distal"]),
    ("Index", ["Proximal", "Intermediate", "Distal"]),
    ("Middle", ["Proximal", "Intermediate", "Distal"]),
    ("Ring", ["Proximal", "Intermediate", "Distal"]),
    ("Little", ["Proximal", "Intermediate", "Distal"]),
];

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
    /// Left then right: each digit's three joints, in [`Fingers`]' order.
    pub digits: [[[usize; 3]; 5]; 2],
    /// Left then right: the index and little fingers' proximal joints, for the palm ([`palm_normal`]).
    pub palm: [[usize; 2]; 2],
    pub hips: usize,
    /// Left then right: upper leg, lower leg, foot.
    pub legs: [[usize; 3]; 2],
    /// [`EYES_SHUT_CLIP`]'s place among the clips. `None`: a model without lids, whose eyes stay open.
    pub eyes_shut: Option<usize>,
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
        let digits = |s: &str| -> Option<[[usize; 3]; 5]> {
            let mut out = [[0; 3]; 5];
            for (d, (digit, joints)) in DIGITS.iter().enumerate() {
                for (k, joint) in joints.iter().enumerate() {
                    out[d][k] = j(&format!("{s}{digit}{joint}"))?;
                }
            }
            Some(out)
        };
        let palm = |s: &str| Some([j(&format!("{s}IndexProximal"))?, j(&format!("{s}LittleProximal"))?]);
        let leg = |s: &str| Some([j(&format!("{s}UpperLeg"))?, j(&format!("{s}LowerLeg"))?, j(&format!("{s}Foot"))?]);
        Some(FoxRig {
            spine: [j("spine")?, j("chest")?, j("upperChest")?],
            neck: j("neck")?,
            head: j("head")?,
            arms: [arm("left")?, arm("right")?],
            clips: [c("idle")?, c("walk")?, c("jump_start")?, c("jump_air")?, c("jump_land")?, c("run")?],
            digits: [digits("left")?, digits("right")?],
            palm: [palm("left")?, palm("right")?],
            hips: j("hips")?,
            legs: [leg("left")?, leg("right")?],
            eyes_shut: c(EYES_SHUT_CLIP),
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
    /// Left, right: the fingers' bends, or `None` to leave the fingers as the clips pose them.
    pub fingers: [Option<Fingers>; 2],
    /// Left, right: which way the palm faces in the drawn hand's own frame, when known better than by OpenXR's grip
    /// convention (+X out of the left palm, -X out of the right): a tracked hand's, from its joints
    /// ([`palm_in_hand`]).
    pub palms: [Option<Vec3>; 2],
    /// How far the eyes are shut, 0 (open) to 1 (shut).
    pub eyes_shut: f32,
}

/// Which way a hand's palm faces, from four of its points: the index and little fingers' roots, the middle finger's
/// root and the wrist. The same rule for the fox's joints and a tracked hand's, in any right-handed frame. `side` 0 is
/// the left hand.
pub fn palm_normal(side: usize, index: Vec3, little: Vec3, middle: Vec3, wrist: Vec3) -> Option<Vec3> {
    let n = cross(sub(index, little), sub(middle, wrist));
    let l = len(n);
    let sign = if side == 0 { -1.0 } else { 1.0 };
    (l > 1e-9 && l.is_finite()).then(|| scale(n, sign / l))
}

/// A digit's bend axis: across its first bone (`first`, from the joint before the digit) and the palm, so a turn by
/// a positive angle about it bends the digit toward the palm. Every joint of the digit bends about it, so a bend
/// past a right angle (a fist) keeps its sign. `None` for a bone along the palm's normal.
pub fn bend_axis(first: Vec3, palm: Vec3) -> Option<Vec3> {
    let a = cross(first, palm);
    let l = len(a);
    (l > 1e-9 && l.is_finite()).then(|| scale(a, 1.0 / l))
}

/// The bend from direction `a` to direction `b` about `axis` (both taken across it), radians; `None` for a direction
/// along the axis.
pub fn bend(a: Vec3, b: Vec3, axis: Vec3) -> Option<f32> {
    bend_about(a, b, axis)
}

/// A tracked hand's finger bends (OpenXR's 26 joints, `crate::HandJoints`), `side` 0 the left: each joint's bend from
/// the bone before it, toward the palm. A digit with a joint the runtime didn't locate is `None`; `None` without the
/// palm's joints.
pub fn fingers_from_joints(side: usize, joints: &crate::HandJoints) -> Option<Fingers> {
    let p = |i: usize| joints.0[i].valid.then_some(joints.0[i].position);
    // OpenXR: wrist 1, thumb 2-5, index 6-10, middle 11-15, ring 16-20, little 21-25.
    let palm = palm_normal(side, p(7)?, p(22)?, p(12)?, p(1)?)?;
    let chain = |c: [usize; 5]| -> Option<[f32; 3]> {
        let q = c.map(p);
        let axis = bend_axis(sub(q[1]?, q[0]?), palm)?;
        let mut out = [0.0; 3];
        for k in 0..3 {
            let (a, b, c) = (q[k]?, q[k + 1]?, q[k + 2]?);
            out[k] = bend(sub(b, a), sub(c, b), axis)?;
        }
        Some(out)
    };
    let mut f: Fingers = [None; 5];
    // The thumb's chain starts at the wrist: its first bend (from the wrist's line) is given but not driven.
    f[0] = chain([1, 2, 3, 4, 5]);
    for (d, digit) in f.iter_mut().enumerate().skip(1) {
        let m = 1 + 5 * d;
        *digit = chain([m, m + 1, m + 2, m + 3, m + 4]);
    }
    Some(f)
}

/// Which way a tracked hand's palm faces in the frame of `hand` (its pose, in the joints' frame, as a rotation). Its
/// pose has the grip's axes, given by the runtime or turned from the palm joint's (xr.md 5.1), but the two can differ
/// by tens of degrees, so the joints say. `None` without the palm's joints.
pub fn palm_in_hand(side: usize, joints: &crate::HandJoints, hand: Quat) -> Option<Vec3> {
    let p = |i: usize| joints.0[i].valid.then_some(joints.0[i].position);
    let palm = palm_normal(side, p(7)?, p(22)?, p(12)?, p(1)?)?;
    Some(rotate(qconj(pe_anim::math::qnormalize(hand)), palm))
}

/// The fifteen bends of a hand whose every digit is located, in [`Fingers`]' order (the thumb's three first), for
/// recording them (world-model.md 8.1, "Fingers"); `None` if a digit is missing.
pub fn flat_bends(f: &Fingers) -> Option<[f32; 15]> {
    let mut out = [0.0; 15];
    for (d, digit) in f.iter().enumerate() {
        out[3 * d..3 * d + 3].copy_from_slice(&(*digit)?);
    }
    Some(out)
}

/// [`Fingers`] from fifteen recorded bends, in their order.
pub fn fingers_of_bends(b: &[f32; 15]) -> Fingers {
    std::array::from_fn(|d| Some([b[3 * d], b[3 * d + 1], b[3 * d + 2]]))
}

/// A controller's fingers: from [`OPEN`] at grip 0 to [`FIST`] at grip 1.
pub fn fingers_from_grip(grip: f32) -> Fingers {
    let g = if grip.is_finite() { grip.clamp(0.0, 1.0) } else { 0.0 };
    std::array::from_fn(|d| Some(std::array::from_fn(|k| OPEN[d][k] + (FIST[d][k] - OPEN[d][k]) * g)))
}

/// The fox's digit `d` of hand `side`: its bend axis ([`bend_axis`], from the bone into the digit's first joint) and
/// its current bends, the last 0 (that joint has no child to measure by: its bone is taken to carry on from the one
/// before).
fn fox_digit(
    skel: &pe_anim::Skeleton,
    model: &[Transform],
    rig: &FoxRig,
    side: usize,
    d: usize,
) -> Option<(Vec3, [f32; 3])> {
    let [index, little] = rig.palm[side];
    let [_, _, wrist, middle] = rig.arms[side];
    let palm = palm_normal(side, model[index].t, model[little].t, model[middle].t, model[wrist].t)?;
    let js = rig.digits[side][d];
    let into = sub(model[js[0]].t, model[skel.parent(js[0])?].t);
    let axis = bend_axis(into, palm)?;
    let b0 = bend(into, sub(model[js[1]].t, model[js[0]].t), axis)?;
    let b1 = bend(sub(model[js[1]].t, model[js[0]].t), sub(model[js[2]].t, model[js[1]].t), axis)?;
    Some((axis, [b0, b1, 0.0]))
}

/// Bend each finger joint of hand `side` to `fingers`, in model space, about its digit's bend axis.
fn pose_fingers(
    skel: &pe_anim::Skeleton,
    pose: &mut Pose,
    model: &mut Vec<Transform>,
    rig: &FoxRig,
    side: usize,
    fingers: &Fingers,
) {
    for (d, want) in fingers.iter().enumerate() {
        let Some(want) = want else { continue };
        let js = rig.digits[side][d];
        for k in usize::from(d == 0)..3 {
            // Measured afresh after the joint before it turned (the axis stays: the digit's root and the palm don't move).
            let Some((axis, now)) = fox_digit(skel, model, rig, side, d) else { break };
            if !want[k].is_finite() {
                continue;
            }
            // The last joint has no child to measure its bend by: it starts from its bind pose (taken as straight on),
            // so a curl the clips gave it isn't added on top (@engine-architect's L1).
            if k == 2 {
                pose.0[js[k]].r = skel.rest()[js[k]].r;
                skel.model(pose, model);
            }
            rotate_joint(skel, pose, model, js[k], from_axis_angle(axis, want[k] - now[k]));
        }
    }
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
        out.root = Transform { t: input.feet, r: root_r, s: [FOX_SCALE; 3] };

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
        // The clips' ground speeds scale with the fox (a longer stride).
        let cycles = |speed: f32, i: usize| self.speed / (speed * FOX_SCALE) / clip(i).duration;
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
        // The lids, at their place between open and shut. Open, they stay in the bind pose, untouched.
        if let Some(i) = rig.eyes_shut
            && input.eyes_shut > 0.0
        {
            let lids = &fox.clips[i].0;
            lids.sample(input.eyes_shut.min(1.0) * lids.duration, &mut pose);
        }
        // Longer arms (12-21 point 6): each arm bone is scaled along its length (the bone's +Y), which carries its
        // child out along it; the hand takes the inverse, so the hand and fingers keep their size.
        for [upper, _, wrist, _] in rig.arms {
            pose.0[upper].s = [1.0, ARM_LENGTH, 1.0];
            pose.0[wrist].s = [1.0, 1.0 / ARM_LENGTH, 1.0];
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
            // A head lower than the fox's crouches it (12-21 point 1a): the hips drop by the difference, up to
            // MAX_CROUCH of the leg, and each leg bends to keep its foot where the clip put it (knees forward, the
            // model's +Z). In the air too, where the clip's feet are the jump's: a low head's hips stay down through
            // a jump instead of springing up at the take-off and dropping at the landing.
            let [l_up, l_low, l_foot] = rig.legs[0];
            let leg_len = len(sub(model[l_low].t, model[l_up].t)) + len(sub(model[l_foot].t, model[l_low].t));
            let drop = (model[rig.head].t[1] - target[1]).clamp(0.0, MAX_CROUCH * leg_len);
            if drop > 1e-4 {
                let feet = rig.legs.map(|[_, _, f]| (model[f].t, model[f].r));
                pose.0[rig.hips].t[1] -= drop;
                skel.model(&pose, model);
                for (side, [up, low, foot]) in rig.legs.into_iter().enumerate() {
                    let out_x = if side == 0 { 1.0 } else { -1.0 };
                    let pole = normalize_or([0.1 * out_x, 0.0, 1.0], [0.0, 0.0, 1.0]);
                    two_bone_apply(skel, &mut pose, model, [up, low, foot], feet[side].0, pole);
                    set_model_rotation(skel, &mut pose, model, foot, feet[side].1);
                }
            }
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
            let fwd = rotate(hand.1, FINGERS_IN_GRIP);
            let target = sub(hand.0, scale(fwd, WRIST_BACK));
            // A hand far out of reach (a desktop hand on a wall metres away, 12-21 point 1b) lets go of the arm: from
            // REACH_DROP_FROM to REACH_DROP_TO times the arm's reach the IK fades out, and past it the arm keeps the
            // clips' pose.
            let reach = len(sub(model[lower].t, model[upper].t)) + len(sub(model[wrist].t, model[lower].t));
            let held =
                1.0 - smoothstep(REACH_DROP_FROM * reach, REACH_DROP_TO * reach, len(sub(target, model[upper].t)));
            if held <= 0.0 {
                if let Some(f) = &input.fingers[side] {
                    pose_fingers(skel, &mut pose, model, rig, side, f);
                }
                continue;
            }
            let before = [upper, lower, wrist].map(|j| pose.0[j].r);
            // The elbow: down, back (the model faces +Z) and out (+X is the fox's left).
            let out_x = if side == 0 { 1.0 } else { -1.0 };
            let pole = normalize_or([0.3 * out_x, -1.0, -0.6], [0.0, -1.0, 0.0]);
            two_bone_apply(skel, &mut pose, model, [upper, lower, wrist], target, pole);
            let q = aim(model[wrist].t, sub(model[finger].t, model[wrist].t), add(model[wrist].t, fwd), 1.0);
            rotate_joint(skel, &mut pose, model, wrist, q);
            // The palm turned about the fingers to face as the drawn hand's (OpenXR's grip: +X out of the left palm,
            // -X out of the right).
            let [index, little] = rig.palm[side];
            let along = sub(model[finger].t, model[wrist].t);
            if let Some(palm) = palm_normal(side, model[index].t, model[little].t, model[finger].t, model[wrist].t)
                && let Some(turn) =
                    bend_about(palm, rotate(hand.1, input.palms[side].unwrap_or([out_x, 0.0, 0.0])), along)
            {
                let axis = normalize_or(along, fwd);
                rotate_joint(skel, &mut pose, model, wrist, from_axis_angle(axis, turn));
            }
            if held < 1.0 {
                for (k, j) in [upper, lower, wrist].into_iter().enumerate() {
                    pose.0[j].r = nlerp(before[k], pose.0[j].r, held);
                }
                skel.model(&pose, model);
            }
            if let Some(f) = &input.fingers[side] {
                pose_fingers(skel, &mut pose, model, rig, side, f);
            }
        }
    }
}

/// The angle about `axis` that turns `from` to `to` (both taken across `axis`), radians; `None` if either is along it.
fn bend_about(from: Vec3, to: Vec3, axis: Vec3) -> Option<f32> {
    let la = len(axis);
    if !(la > 1e-9 && la.is_finite()) {
        return None;
    }
    let a = scale(axis, 1.0 / la);
    let f = sub(from, scale(a, dot(from, a)));
    let t = sub(to, scale(a, dot(to, a)));
    if !(len(f) > 1e-6 && len(t) > 1e-6) {
        return None;
    }
    Some(pe_anim::dmath::atan2(dot(cross(f, t), a), dot(f, t)))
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
            fingers: [None, None],
            palms: [None, None],
            eyes_shut: 0.0,
        }
    }

    /// The fox with a made-up lid joint over each eye, under the head, which a made-up [`EYES_SHUT_CLIP`] turns down by
    /// 1 rad. The model's own clip of that name, once it has one, is left out, so the test holds for either model.
    fn with_lids() -> AvatarAsset {
        use pe_anim::{Clip, Interp, Keys, Skeleton, Track, Transform};
        let mut fox = AvatarAsset::fox().clone();
        fox.clips.retain(|(c, _)| c.name != EYES_SHUT_CLIP);
        let s = &fox.skeleton;
        let head = s.find("head").unwrap();
        let (n, mut names) = (s.len(), s.names().to_vec());
        let mut parents: Vec<u16> = (0..n).map(|i| s.parent(i).map_or(u16::MAX, |p| p as u16)).collect();
        let (mut rest, mut bind) = (s.rest().to_vec(), s.inverse_bind().to_vec());
        for (name, x) in [("test lid L", 0.0438), ("test lid R", -0.0438)] {
            names.push(name.into());
            parents.push(head as u16);
            rest.push(Transform { t: [x, 0.04, 0.05], r: pe_anim::math::QUAT_ID, s: [1.0; 3] });
            bind.push(bind[head]);
        }
        fox.skeleton = Skeleton::new(names, parents, rest, bind).unwrap();
        let turn = |j: usize| Track {
            joint: j as u16,
            translation: None,
            rotation: Some(Keys {
                times: vec![0.0, 1.0],
                values: vec![pe_anim::math::QUAT_ID, from_axis_angle([1.0, 0.0, 0.0], 1.0)],
                interp: Interp::Linear,
            }),
            scale: None,
        };
        let clip =
            Clip { name: EYES_SHUT_CLIP.into(), duration: 1.0, tracks: vec![turn(n), turn(n + 1)], events: vec![] };
        fox.clips.push((clip, false));
        fox
    }

    /// The eyes shut by the lids alone: each lid goes the way its clip says, the rest of the fox doesn't move at all,
    /// and open eyes are the model's own. The fox's lids follow its head, so an unseen head hides them too.
    #[test]
    fn shutting_the_eyes_moves_the_lids_and_nothing_else() {
        let fox = with_lids();
        let rig = FoxRig::of(&fox).unwrap();
        let lids = ["test lid L", "test lid R"].map(|n| fox.skeleton.find(n).unwrap());
        let posed = |eyes_shut: f32, hide_head: bool| {
            let head = Some(([0.0, 1.7, 0.0], from_axis_angle([0.0, 1.0, 0.0], 0.3)));
            let mut p = FoxPose::default();
            FoxDriver::default().pose(&fox, &rig, &FoxInput { head, eyes_shut, hide_head, ..input(1.0) }, &mut p);
            p
        };
        let open = posed(0.0, false);
        for shut in [0.25, 0.5, 1.0, 7.0] {
            let p = posed(shut, false);
            for (j, (a, b)) in open.model.iter().zip(&p.model).enumerate() {
                if lids.contains(&j) {
                    let turned = 2.0 * pe_anim::math::qdot(a.r, b.r).abs().min(1.0).acos();
                    let want = f32::min(shut, 1.0);
                    assert!((turned - want).abs() < 0.03, "shut {shut}: lid {j} turned {turned} rad");
                    assert_eq!(a.t, b.t, "shut {shut}: it turns in place");
                } else {
                    assert_eq!(a, b, "shut {shut}: joint {j} moved");
                }
            }
        }
        assert!(lids.iter().all(|&j| posed(1.0, true).model[j].s == [0.0; 3]), "hidden with the head");
        // A model without lids keeps its eyes open.
        let bare = AvatarAsset { clips: fox.clips[..fox.clips.len() - 1].to_vec(), ..fox.clone() };
        let rig = FoxRig::of(&bare).unwrap();
        assert_eq!(rig.eyes_shut, None);
        let mut p = FoxPose::default();
        let head = Some(([0.0, 1.7, 0.0], from_axis_angle([0.0, 1.0, 0.0], 0.3)));
        FoxDriver::default().pose(&bare, &rig, &FoxInput { head, eyes_shut: 1.0, ..input(1.0) }, &mut p);
        assert_eq!(p, open);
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
        // The eyes: EYES_FROM_HEAD ahead of the head joint in its own frame (the asset faces +z, the fox's own -z).
        let hm = &p.model[rig.head];
        let eye = p.root.point(add(hm.t, rotate(hm.r, [0.0, EYES_FROM_HEAD[1], -EYES_FROM_HEAD[2]])));
        let head_j = world(&p, rig.head);
        assert!(eye[2] < head_j[2], "facing -Z: eye {eye:?}, head {head_j:?}");
        // The fox's left hand is the player's left (-X here, facing -Z).
        let lh = world(&p, rig.arms[0][2]);
        let rh = world(&p, rig.arms[1][2]);
        assert!(lh[0] < 0.0 && rh[0] > 0.0, "left {lh:?}, right {rh:?}");
        // The wrists reach their targets, WRIST_BACK behind the drawn hands along the fingers: the grip's -Y, down for
        // an unturned grip.
        assert!(len(sub(lh, [-0.25, 1.1 + WRIST_BACK, -0.35])) < 0.01, "{lh:?}");
        assert!(len(sub(rh, [0.25, 1.1 + WRIST_BACK, -0.35])) < 0.01, "{rh:?}");
        // The head joint sits under the drawn eyes (the spine leans what it can).
        let target = sub(head.0, EYES_FROM_HEAD);
        assert!(len(sub(head_j, target)) < 0.05, "head joint {head_j:?} against {target:?}");
        assert!(p.model.iter().all(|t| t.t.iter().chain(&t.r).all(|x| x.is_finite())));
    }

    /// A tracked hand, palm down (-Y), fingers along -Z, in OpenXR's joint order: each digit's bones bent toward the
    /// palm by `bends` (the thumb's first value too), from straight.
    fn tracked(side: usize, bends: [[f32; 3]; 5]) -> crate::HandJoints {
        // Palm down, the thumb side is -X on the right hand and +X on the left.
        let s = if side == 0 { 1.0 } else { -1.0 };
        let mut j = [crate::HandJoint::default(); crate::HandJoints::COUNT];
        let mut put = |i: usize, p: Vec3| j[i] = crate::HandJoint { position: p, radius: 0.01, valid: true };
        put(0, [0.0, 0.0, -0.04]);
        put(1, [0.0, 0.0, 0.0]);
        // A chain of four bones from `start` along `u` (in the XZ plane), each turned further toward -Y.
        let chain = |start: Vec3, u: Vec3, lens: [f32; 4], b: [f32; 3]| -> [Vec3; 4] {
            let u = normalize_or(u, [0.0, 0.0, -1.0]);
            let mut at = start;
            let mut turn = 0.0;
            std::array::from_fn(|k| {
                if k > 0 {
                    turn += b[k - 1];
                }
                let d = add(scale(u, turn.cos()), scale([0.0, -1.0, 0.0], turn.sin()));
                at = add(at, scale(d, lens[k]));
                at
            })
        };
        // Thumb: the wrist to its metacarpal (2), then three bones.
        for (k, at) in
            chain([0.0; 3], [s * 0.6, 0.0, -0.8], [0.035, 0.035, 0.03, 0.025], bends[0]).into_iter().enumerate()
        {
            put(2 + k, at);
        }
        for (d, bend) in bends.iter().enumerate().skip(1) {
            let x = s * (0.03 - 0.02 * (d - 1) as f32);
            let m = 1 + 5 * d;
            put(m, [x, 0.0, -0.02]);
            for (k, at) in
                chain([x, 0.0, -0.02], [0.0, 0.0, -1.0], [0.06, 0.04, 0.03, 0.02], *bend).into_iter().enumerate()
            {
                put(m + 1 + k, at);
            }
        }
        crate::HandJoints(j)
    }

    fn near3(a: [f32; 3], b: [f32; 3], tol: f32) -> bool {
        a.iter().zip(&b).all(|(x, y)| (x - y).abs() < tol)
    }

    #[test]
    fn a_tracked_hand_gives_each_joint_its_bend_toward_the_palm() {
        let bends = [[0.0, 0.4, 0.3], [0.3, 0.5, 0.2], [0.6, 0.9, 0.5], [1.2, 1.4, 0.8], [-0.1, 0.1, 0.0]];
        for side in [0, 1] {
            let j = tracked(side, bends);
            let p = |i: usize| j.0[i].position;
            let palm = palm_normal(side, p(7), p(22), p(12), p(1)).expect("the palm");
            assert!(near3(palm, [0.0, -1.0, 0.0], 1e-4), "the palm faces down: {palm:?}");
            let f = fingers_from_joints(side, &j).expect("the fingers");
            for d in 0..5 {
                let got = f[d].expect("located");
                // The thumb's first bend is from the wrist's line, which runs along its metacarpal here.
                assert!(near3(got, bends[d], 1e-3), "side {side}, digit {d}: {got:?} against {:?}", bends[d]);
            }
            // Straight fingers bend 0.
            let flat = fingers_from_joints(side, &tracked(side, [[0.0; 3]; 5])).unwrap();
            assert!(flat.iter().all(|d| near3(d.unwrap(), [0.0; 3], 1e-4)));
            // A joint not located leaves its digit alone; no palm, no fingers.
            let mut lost = j;
            lost.0[18].valid = false;
            let f = fingers_from_joints(side, &lost).unwrap();
            assert!(f[3].is_none() && f[2].is_some() && f[4].is_some());
            lost.0[1].valid = false;
            assert!(fingers_from_joints(side, &lost).is_none());
        }
    }

    /// A curl already on a fingertip joint (as a clip might give it) isn't added to: the last joint starts from its
    /// bind pose.
    #[test]
    fn a_fingertip_curled_beforehand_ends_where_an_unposed_one_does() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let skel = &fox.skeleton;
        let fist = fingers_from_grip(1.0);
        let run = |pre: bool| {
            let mut pose = skel.rest_pose();
            if pre {
                for side in [0, 1] {
                    for d in 0..5 {
                        let j = rig.digits[side][d][2];
                        pose.0[j].r = qmul(from_axis_angle([1.0, 0.0, 0.0], 0.5), pose.0[j].r);
                    }
                }
            }
            let mut model = Vec::new();
            skel.model(&pose, &mut model);
            for side in [0, 1] {
                pose_fingers(skel, &mut pose, &mut model, &rig, side, &fist);
            }
            model
        };
        let (plain, curled) = (run(false), run(true));
        for side in [0, 1] {
            for d in 0..5 {
                let j = rig.digits[side][d][2];
                let gap = (0..4).map(|i| (plain[j].r[i] - curled[j].r[i]).abs()).fold(0f32, f32::max);
                assert!(gap < 1e-5, "side {side}, digit {d}: {gap}");
            }
        }
    }

    #[test]
    fn a_grip_goes_from_the_open_hand_to_the_fist() {
        let all = |f: Fingers, want: [[f32; 3]; 5]| f.iter().zip(&want).all(|(a, b)| near3(a.unwrap(), *b, 1e-6));
        assert!(all(fingers_from_grip(0.0), OPEN));
        assert!(all(fingers_from_grip(1.0), FIST));
        assert!(all(fingers_from_grip(7.0), FIST));
        assert!(all(fingers_from_grip(f32::NAN), OPEN));
    }

    /// The fox's bends, read back from its posed joints: each finger's first two joints (the last has no child to
    /// measure by), and the thumb's proximal.
    fn bends_of(p: &FoxPose, rig: &FoxRig, side: usize) -> [[f32; 2]; 5] {
        let skel = &AvatarAsset::fox().skeleton;
        std::array::from_fn(|d| {
            let (_, b) = fox_digit(skel, &p.model, rig, side, d).unwrap();
            [b[0], b[1]]
        })
    }

    #[test]
    fn the_paw_bends_as_told_and_its_palm_faces_as_the_drawn_hand() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let head = ([0.0, 1.6, 0.0], pe_anim::math::QUAT_ID);
        let pose = |hands: [Option<Placed>; 2], fingers: [Option<Fingers>; 2]| {
            let mut p = FoxPose::default();
            FoxDriver::default().pose(fox, &rig, &FoxInput { head: Some(head), hands, fingers, ..input(1.0) }, &mut p);
            p
        };
        let id = pe_anim::math::QUAT_ID;
        let level = [Some(([-0.25, 1.1, -0.35], id)), Some(([0.25, 1.1, -0.35], id))];
        for grip in [0.0, 0.5, 1.0] {
            let f = fingers_from_grip(grip);
            let p = pose(level, [Some(f), Some(f)]);
            for side in [0, 1] {
                let got = bends_of(&p, &rig, side);
                for d in 0..5 {
                    let want = f[d].unwrap();
                    for k in usize::from(d == 0)..2 {
                        let g = got[d][k];
                        assert!((g - want[k]).abs() < 0.02, "grip {grip}, side {side}, digit {d}, joint {k}: {g}");
                    }
                }
            }
            assert!(p.model.iter().all(|t| t.t.iter().chain(&t.r).all(|x| x.is_finite())));
        }
        // A fist's fingertips are further toward the palm than an open hand's.
        let tips = |p: &FoxPose, side: usize| {
            let m = &p.model;
            let [index, little] = rig.palm[side];
            let [_, _, wrist, middle] = rig.arms[side];
            let palm = palm_normal(side, m[index].t, m[little].t, m[middle].t, m[wrist].t).unwrap();
            (1..5).map(|d| dot(sub(m[rig.digits[side][d][2]].t, m[wrist].t), palm)).sum::<f32>()
        };
        let (open, fist) = (pose(level, [Some(OPEN.map(Some)); 2]), pose(level, [Some(FIST.map(Some)); 2]));
        for side in [0, 1] {
            assert!(tips(&fist, side) > tips(&open, side) + 0.05, "side {side}");
        }
        // The palm faces as the drawn hand's (OpenXR's grip: +X out of the left palm, -X out of the right), turned
        // about the hand's -Z or not.
        for roll in [0.0f32, 1.2, -2.0] {
            let r = from_axis_angle([0.0, 0.0, -1.0], roll);
            let p = pose([Some(([-0.25, 1.1, -0.35], r)), Some(([0.25, 1.1, -0.35], r))], [None, None]);
            for side in [0, 1] {
                let w = |j: usize| world(&p, j);
                let [index, little] = rig.palm[side];
                let [_, _, wrist, middle] = rig.arms[side];
                let palm = palm_normal(side, w(index), w(little), w(middle), w(wrist)).unwrap();
                let want = rotate(r, [if side == 0 { 1.0 } else { -1.0 }, 0.0, 0.0]);
                assert!(dot(palm, want) > 0.9, "roll {roll}, side {side}: palm {palm:?} against {want:?}");
            }
        }
        // A tracked hand's palm, from its joints, in its pose's frame: palm down in the joints' frame is -Y for a
        // pose turned by nothing, and is turned with any other pose.
        for side in [0, 1] {
            let j = tracked(side, [[0.0; 3]; 5]);
            assert!(near3(palm_in_hand(side, &j, id).unwrap(), [0.0, -1.0, 0.0], 1e-4));
            let q = from_axis_angle([0.0, 0.0, -1.0], 0.7);
            let back = rotate(q, palm_in_hand(side, &j, q).unwrap());
            assert!(near3(back, [0.0, -1.0, 0.0], 1e-4), "{back:?}");
        }
        // Told so, the fox's palms face forward (-Z) with the hands' poses unturned, their fingers down (-Y).
        let mut p = FoxPose::default();
        let ahead = Some([0.0, 0.0, -1.0]);
        let i = FoxInput { head: Some(head), hands: level, palms: [ahead, ahead], ..input(1.0) };
        FoxDriver::default().pose(fox, &rig, &i, &mut p);
        for side in [0, 1] {
            let w = |j: usize| world(&p, j);
            let [index, little] = rig.palm[side];
            let [_, _, wrist, middle] = rig.arms[side];
            let palm = palm_normal(side, w(index), w(little), w(middle), w(wrist)).unwrap();
            assert!(dot(palm, [0.0, 0.0, -1.0]) > 0.9, "side {side}: palm {palm:?}");
        }
    }

    /// OpenXR's grip pose (12-21 point 8): -Z runs through the closed hand from the little finger to the thumb, +X is
    /// out of the left palm and into the right, so the fingers run along -Y on both hands. The paw's fingers follow
    /// the grip's -Y, and the wrist sits WRIST_BACK behind the grip point along them, for any turn of the hand.
    #[test]
    fn the_paw_points_its_fingers_along_the_grips_minus_y() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let head = ([0.0, 1.6, 0.0], pe_anim::math::QUAT_ID);
        // Fingers forward (-Y to -Z: a quarter turn about +X), then rolled about the fingers, or pitched up a little.
        let forward = from_axis_angle([1.0, 0.0, 0.0], std::f32::consts::FRAC_PI_2);
        for turn in [
            forward,
            qmul(from_axis_angle([0.0, 0.0, -1.0], 0.8), forward),
            qmul(from_axis_angle([1.0, 0.0, 0.0], 0.4), forward),
        ] {
            let hands = [Some(([-0.2, 1.15, -0.3], turn)), Some(([0.2, 1.15, -0.3], turn))];
            let mut p = FoxPose::default();
            FoxDriver::default().pose(fox, &rig, &FoxInput { head: Some(head), hands, ..input(1.0) }, &mut p);
            let fingers = rotate(turn, [0.0, -1.0, 0.0]);
            for side in [0, 1] {
                let [_, _, wrist, middle] = rig.arms[side];
                let along = normalize_or(sub(world(&p, middle), world(&p, wrist)), [0.0; 3]);
                assert!(dot(along, fingers) > 0.95, "side {side}: fingers {along:?} against the grip's -Y {fingers:?}");
                let want = sub(hands[side].unwrap().0, scale(fingers, WRIST_BACK));
                assert!(len(sub(world(&p, wrist), want)) < 0.01, "side {side}: wrist {:?}", world(&p, wrist));
            }
        }
    }

    /// A hand far out of reach (a desktop hand on a wall metres away, 12-21 point 1b) doesn't lock the arm out toward
    /// it: past [`REACH_DROP_TO`] times the arm's reach the arm keeps the clips' pose; within reach it follows the hand.
    #[test]
    fn a_hand_far_out_of_reach_leaves_the_arm_relaxed() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let head = ([0.0, 1.6, 0.0], pe_anim::math::QUAT_ID);
        let forward = from_axis_angle([1.0, 0.0, 0.0], std::f32::consts::FRAC_PI_2);
        let pose = |hand: Option<Placed>| {
            let mut p = FoxPose::default();
            FoxDriver::default().pose(
                fox,
                &rig,
                &FoxInput { head: Some(head), hands: [None, hand], ..input(1.0) },
                &mut p,
            );
            p
        };
        let [_, _, wrist, _] = rig.arms[1];
        let relaxed = world(&pose(None), wrist);
        // Three metres ahead at chest height: the arm stays as the clips pose it.
        let far = world(&pose(Some(([0.2, 1.3, -3.0], forward))), wrist);
        assert!(len(sub(far, relaxed)) < 0.02, "far: wrist {far:?}, relaxed {relaxed:?}");
        // Within reach: the wrist lands at its target.
        let near = world(&pose(Some(([0.2, 1.15, -0.3], forward))), wrist);
        let want = [0.2, 1.15, -0.3 + WRIST_BACK];
        assert!(len(sub(near, want)) < 0.01, "near: wrist {near:?}");
    }

    /// The joint's position in the bind pose (from its inverse bind: a rotation and a translation).
    fn bind_position(fox: &AvatarAsset, j: usize) -> Vec3 {
        let m = fox.skeleton.inverse_bind()[j];
        let t = [m[3][0], m[3][1], m[3][2]];
        // The inverse of [R | t] puts the joint at -R^T t (the columns of R are m[0..3]).
        [
            -dot([m[0][0], m[0][1], m[0][2]], t),
            -dot([m[1][0], m[1][1], m[1][2]], t),
            -dot([m[2][0], m[2][1], m[2][2]], t),
        ]
    }

    /// The user's ruling on 12-21 point 6 ("less scale up + slightly longer arms"): the fox is drawn 1.06 times its
    /// modelled size, its eyes at 1.70 m, and each arm bone is 1.15 times its modelled length, so a hand 0.63 m from
    /// the shoulder (an adult's reach) is reached.
    #[test]
    fn the_fox_is_scaled_up_with_longer_arms() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let mut p = FoxPose::default();
        FoxDriver::default().pose(fox, &rig, &input(1.0), &mut p);
        assert!(p.root.s.iter().all(|s| (s - 1.06).abs() < 1e-6), "scale {:?}", p.root.s);
        for side in [0, 1] {
            let [upper, lower, wrist, _] = rig.arms[side];
            let bind = len(sub(bind_position(fox, lower), bind_position(fox, upper)))
                + len(sub(bind_position(fox, wrist), bind_position(fox, lower)));
            let now = len(sub(p.model[lower].t, p.model[upper].t)) + len(sub(p.model[wrist].t, p.model[lower].t));
            assert!((now / bind - 1.15).abs() < 0.005, "side {side}: arm {now} against {bind} modelled");
        }
        // A hand held 0.63 m out from the right shoulder, fingers forward: the wrist reaches its target.
        let head = ([0.0, 1.70, 0.0], pe_anim::math::QUAT_ID);
        let forward = from_axis_angle([1.0, 0.0, 0.0], std::f32::consts::FRAC_PI_2);
        let mut p = FoxPose::default();
        let mut d = FoxDriver::default();
        let shoulder = {
            d.pose(fox, &rig, &FoxInput { head: Some(head), ..input(1.0) }, &mut p);
            world(&p, rig.arms[1][0])
        };
        let hand = add(shoulder, [0.0, -0.1, -0.62]);
        d.pose(fox, &rig, &FoxInput { head: Some(head), hands: [None, Some((hand, forward))], ..input(1.0) }, &mut p);
        let want = sub(hand, [0.0, 0.0, -WRIST_BACK * 1.06]);
        let got = world(&p, rig.arms[1][2]);
        assert!(len(sub(got, want)) < 0.01, "wrist {got:?} against {want:?}");
    }

    /// A head lower than the fox's (crouching, or sitting as the friend did on 12-21: eyes at 1.12 m) lowers the hips
    /// and bends the knees, the feet staying where they were, instead of folding the fox forward at the waist on
    /// straight legs (12-21 point 1a).
    #[test]
    fn a_low_head_crouches_the_fox_with_its_feet_planted() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let (lf, rf) = (fox.skeleton.find("leftFoot").unwrap(), fox.skeleton.find("rightFoot").unwrap());
        let hips = fox.skeleton.find("hips").unwrap();
        let at = |eye: f32| {
            let mut p = FoxPose::default();
            let head = ([0.0, eye, 0.0], pe_anim::math::QUAT_ID);
            FoxDriver::default().pose(fox, &rig, &FoxInput { head: Some(head), ..input(1.0) }, &mut p);
            p
        };
        let standing = at(1.70);
        for eye in [1.45, 1.12] {
            let p = at(eye);
            for f in [lf, rf] {
                let gap = len(sub(world(&p, f), world(&standing, f)));
                assert!(gap < 0.03, "eyes at {eye}: a foot moved {gap} m");
            }
            let target = eye - 1.06 * EYES_FROM_HEAD[1];
            let head = world(&p, rig.head);
            assert!((head[1] - target).abs() < 0.04, "eyes at {eye}: head joint at {head:?}, target height {target}");
            let up = normalize_or(sub(head, world(&p, hips)), [0.0; 3]);
            assert!(up[1] > 0.8, "eyes at {eye}: the trunk leans {:?} (folded at the waist)", up);
        }
    }

    /// The low head again, through a jump at 60 Hz: the hips keep their height under the head at the take-off and the
    /// landing, instead of springing up half a metre in one frame and dropping back in another.
    #[test]
    fn a_low_head_keeps_the_hips_down_through_a_jump() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let hips = fox.skeleton.find("hips").unwrap();
        let mut d = FoxDriver::default();
        let mut p = FoxPose::default();
        let mut last: Option<f32> = None;
        for k in 0..110 {
            // Standing, up at 5.2 m/s under gravity, then on the ground again.
            let vy = if (10..74).contains(&k) { 5.2 - 9.81 * (k - 10) as f32 / 60.0 } else { 0.0 };
            let i = FoxInput {
                velocity: [0.0, vy, 0.0],
                head: Some(([0.0, 1.12, 0.0], pe_anim::math::QUAT_ID)),
                ..input(1.0 + k as f64 / 60.0)
            };
            d.pose(fox, &rig, &i, &mut p);
            // Over the feet: the body's own rise is the root's.
            let y = world(&p, hips)[1];
            if let Some(l) = last {
                assert!((y - l).abs() < 0.12, "frame {k} ({:?}): the hips moved {} m in a frame", d.air, y - l);
            }
            last = Some(y);
        }
        assert_eq!(d.air, Air::Ground, "it jumped and landed");
    }

    /// The wrist button (`menu::wrist_place`) sits on the back of the fox's left wrist, facing out of it.
    #[test]
    fn the_wrist_button_sits_on_the_back_of_the_foxs_left_wrist() {
        use glam::{DQuat, DVec3};
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).unwrap();
        let head = ([0.0, 1.7, 0.0], pe_anim::math::QUAT_ID);
        // The hand ahead of the chest, its fingers forward, rolled or not.
        let forward = from_axis_angle([1.0, 0.0, 0.0], std::f32::consts::FRAC_PI_2);
        for turn in [forward, qmul(from_axis_angle([0.0, 0.0, -1.0], 0.9), forward)] {
            let grip = [-0.2, 1.2, -0.3];
            let mut p = FoxPose::default();
            let i = FoxInput { head: Some(head), hands: [Some((grip, turn)), None], ..input(1.0) };
            FoxDriver::default().pose(fox, &rig, &i, &mut p);
            let pose = crate::pose::WorldPose {
                pos: pe_seams::Pos::ORIGIN.checked_add(pe_seams::Offset(grip.map(f64::from))).unwrap(),
                rot: DQuat::from_array(turn.map(f64::from)),
            };
            let button = crate::menu::wrist_place(&pose, 1.0);
            let at = crate::pose::offset_vec(button.pos - pe_seams::Pos::ORIGIN).as_vec3().to_array();
            let [_, _, wrist, middle] = rig.arms[0];
            let gap = sub(at, world(&p, wrist));
            assert!(len(gap) < 0.06, "the button is {} m from the wrist joint", len(gap));
            let [index, little] = rig.palm[0];
            let w = |j: usize| world(&p, j);
            let palm = palm_normal(0, w(index), w(little), w(middle), w(wrist)).unwrap();
            let face = (button.rot * DVec3::Z).as_vec3().to_array();
            assert!(dot(face, palm) < -0.9, "it faces {face:?}, the palm {palm:?}");
            assert!(dot(gap, palm) < 0.0, "on the back of the wrist, not in the palm");
        }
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
        // The clips' ground speeds times the fox's scale (1.06, a longer stride): a walk cycle takes a second at 1.17
        // m/s, once the speed has settled, at 60 Hz.
        let (walk, run) = (1.1f32 * 1.06, 5.0f32 * 1.06);
        for k in 0..120 {
            let i = FoxInput { moved: [0.0, 0.0, -walk / 60.0], velocity: [0.0, 0.0, -walk], ..input(k as f64 / 60.0) };
            d.pose(fox, &rig, &i, &mut p);
        }
        assert!((d.speed - walk).abs() < 0.02, "speed {}", d.speed);
        let phase = d.phase;
        for k in 120..180 {
            let i = FoxInput { moved: [0.0, 0.0, -walk / 60.0], velocity: [0.0, 0.0, -walk], ..input(k as f64 / 60.0) };
            d.pose(fox, &rig, &i, &mut p);
        }
        assert!(
            (d.phase - phase).abs() < 0.02 || (d.phase - phase).abs() > 0.98,
            "one cycle a second: {phase} -> {}",
            d.phase
        );
        // At 5.3 m/s: the run, one cycle per 0.6 s.
        for k in 180..300 {
            let i = FoxInput { moved: [0.0, 0.0, -run / 60.0], velocity: [0.0, 0.0, -run], ..input(k as f64 / 60.0) };
            d.pose(fox, &rig, &i, &mut p);
        }
        let phase = d.phase;
        for k in 300..336 {
            let i = FoxInput { moved: [0.0, 0.0, -run / 60.0], velocity: [0.0, 0.0, -run], ..input(k as f64 / 60.0) };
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
