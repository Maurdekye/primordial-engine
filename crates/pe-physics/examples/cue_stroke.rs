//! The pool cue's stroke through the hold (@ticket:primordial-engine/m2-pool-table-a-playable-physics-pool-table-vr-a):
//! can one hand holding the cue at its butt, driven as pe-replica drives a hand, strike the cue ball at 3-10 m/s?
//!
//! The hold is `hold_sweep.rs`'s, with pe-replica's values: a kinematic hand moved by `set_target` once a frame, its
//! move capped at `MAX_HAND_PUSH_SPEED` (10 m/s); a critically damped grab spring at `HOLD_HZ` (60 Hz) whose force is
//! the player's strength (110 N) capped at the held mass times `HOLD_ACCELERATION + g` (200 m/s^2); the angular drive
//! at `GRAB_TORQUE`; and the speed-aware hold bound through `step_holding`. The cue is the pool table's (a capsule
//! 1.47 m long, 12 mm radius, about 0.55 kg), held 0.1 m from its butt, lying level along x with its tip 0.1 m behind a
//! cue ball (a bullet, 170 g) on a static bed. The hand rests 0.5 s, speeds up evenly over 0.3 m to `v`, and keeps `v`
//! (the follow-through).
//!
//! Per stroke: the hand's speed and the cue's at the frame before the ball moves (`vdw-physics`: the tip
//! at the spring's settled lag, not the hand), the most the cue led or trailed its place in the hand while speeding up,
//! and the ball's speed after. A measurement: it prints, it asserts nothing.
//! `cargo run --release --locked -p pe-physics --example cue_stroke`.

use pe_physics::{
    BodyDesc, BodyKind, Geometry, GrabSpring, HoldReach, JointDesc, JointKey, ObjectId, PhysicsConfig, PhysicsWorld,
    Pose, ShapeDesc,
};

const G: f32 = 9.81;
const CAP: f64 = 10.0;
const HOLD_HZ: f32 = 60.0;
const ACCEL: f32 = 200.0;
const STRENGTH: f32 = 110.0;
const TORQUE: f32 = 100.0;
const KEY: JointKey = JointKey(3);
const ID_ROT: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
const BALL_R: f32 = 0.028_575;
const CUE_R: f32 = 0.012;
const CUE_HALF: f32 = 0.723;
const CUE_DENSITY: f32 = 830.0;
const GRIP: f32 = 0.1;
const BED: f64 = 0.8;

fn id(n: u32) -> ObjectId {
    ObjectId::from_u128((5u128 << 32) | u128::from(n))
}

fn norm(v: [f32; 3]) -> f64 {
    f64::from((v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt())
}

struct Stroke {
    hand_v: f64,
    cue_v: f64,
    lead_mm: f64,
    trail_mm: f64,
    ball_v: f64,
}

fn stroke(rate: u32, v: f64) -> Stroke {
    let config = PhysicsConfig { gravity: [0.0, -G, 0.0], ..PhysicsConfig::engine() }.with_tick_rate(rate).unwrap();
    let dt = 1.0 / rate as f32;
    let mut pw = PhysicsWorld::new(config).unwrap();
    let bed = BodyDesc::new(BodyKind::Static, [0.0, BED - 0.025, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [3.0, 0.025, 1.0] }).with_friction(0.8));
    pw.add_body(id(1), &bed).unwrap();
    // The cue's axis is its local y; turned a quarter about z it lies along x, its tip at +x. Its centre is level with
    // the ball's centre, so the cue hangs in the hand above the bed.
    let h = std::f32::consts::FRAC_1_SQRT_2;
    let ball_x = 0.0;
    let tip_x = ball_x - f64::from(BALL_R) - 0.1;
    let cue_c = tip_x - f64::from(CUE_HALF + CUE_R);
    let y = BED + f64::from(BALL_R);
    let cue = BodyDesc::new(BodyKind::Dynamic, [cue_c, y, 0.0]).with_rotation([0.0, 0.0, -h, h]).with_shape(
        ShapeDesc::new(Geometry::Capsule {
            center1: [0.0, -CUE_HALF, 0.0],
            center2: [0.0, CUE_HALF, 0.0],
            radius: CUE_R,
        })
        .with_density(CUE_DENSITY)
        .with_friction(0.4)
        .with_restitution(0.5),
    );
    pw.add_body(id(2), &cue).unwrap();
    let mut ball = BodyDesc::new(BodyKind::Dynamic, [ball_x, y, 0.0]).with_shape(
        ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: BALL_R })
            .with_density(0.17 / (4.0 / 3.0 * std::f32::consts::PI * BALL_R.powi(3)))
            .with_friction(0.05)
            .with_restitution(0.93),
    );
    ball.bullet = true;
    pw.add_body(id(3), &ball).unwrap();
    // The hand at the grip, 0.1 m from the butt, holding the cue there; the hand is a small kinematic sphere out of
    // the cue's way above it.
    let grip_x = cue_c - f64::from(CUE_HALF) + f64::from(GRIP);
    let hand0 = [grip_x, y + 0.08, 0.0];
    let hand = BodyDesc::new(BodyKind::Kinematic, hand0)
        .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.03 }));
    pw.add_body(id(4), &hand).unwrap();
    let mass = pw.mass(id(2)).unwrap();
    let spring =
        GrabSpring { hertz: HOLD_HZ, damping_ratio: 1.0, max_force: STRENGTH.min(mass * (ACCEL + G)), max_torque: 0.0 };
    // The cue's local point under the hand: along its axis (local y) from the centre, the hand 0.08 m above it.
    let along = (grip_x - cue_c) as f32;
    pw.add_joint(
        KEY,
        &JointDesc::Grab {
            a: Some(id(4)),
            b: id(2),
            anchor_a: [0.0, -0.08, 0.0],
            anchor_b: [0.0, along, 0.0],
            max_force: 0.0,
            max_torque: TORQUE,
            spring: Some(spring),
        },
    )
    .unwrap();
    let k = f64::from(pw.grab_spring_rate(spring, dt));
    let omega = 2.0 * std::f64::consts::PI * f64::from(HOLD_HZ);
    let support = f64::from(ACCEL + G) / (omega * omega);
    let rest = (0.5 * rate as f64) as usize;
    let ramp = 0.3;
    let accel = v * v / (2.0 * ramp);
    let mut out = Stroke { hand_v: 0.0, cue_v: 0.0, lead_mm: 0.0, trail_mm: 0.0, ball_v: 0.0 };
    let (mut prev_hand, mut prev_cue) = (0.0, 0.0);
    let mut hit = None;
    for f in 0..rest + (3.0 * rate as f64) as usize {
        let t = (f.saturating_sub(rest)) as f64 * f64::from(dt);
        let s = if f < rest {
            0.0
        } else if t < v / accel {
            0.5 * accel * t * t
        } else {
            ramp + v * (t - v / accel)
        };
        let target = [hand0[0] + s, hand0[1], hand0[2]];
        let now = pw.pose(id(4)).unwrap().position;
        let far = (target[0] - now[0]).abs();
        let step = CAP * f64::from(dt);
        let to = if far > step { [now[0] + step * (target[0] - now[0]).signum(), now[1], now[2]] } else { target };
        pw.set_target(id(4), Pose { position: to, rotation: ID_ROT }, dt, true).unwrap();
        let vh = norm(pw.velocity(id(4)).unwrap().0);
        let reach = (CAP - vh).max(0.0) / k;
        pw.step_holding(dt, &[(KEY, HoldReach { reach: reach as f32, support: support as f32 })]).unwrap();
        let ball_v = norm(pw.velocity(id(3)).unwrap().0);
        if hit.is_none() {
            // The cue's lead over its place in the hand, along x (positive: ahead of the hand).
            let lead = pw.pose(id(2)).unwrap().position[0] - (pw.pose(id(4)).unwrap().position[0] - grip_x + cue_c);
            out.lead_mm = out.lead_mm.max(lead * 1000.0);
            out.trail_mm = out.trail_mm.max(-lead * 1000.0);
            if ball_v > 0.05 {
                hit = Some(f);
                out.hand_v = prev_hand;
                out.cue_v = prev_cue;
            }
            prev_hand = vh;
            prev_cue = norm(pw.velocity(id(2)).unwrap().0);
        } else if hit.is_some_and(|h| f == h + 2) {
            out.ball_v = ball_v;
        }
    }
    out
}

fn main() {
    println!("hz v_target | hand_v cue_v (before the hit) | lead_mm trail_mm | ball_v");
    for rate in [60u32, 120] {
        for v in [2.0, 3.0, 5.0, 8.0, 10.0] {
            let s = stroke(rate, v);
            println!(
                "{rate} {v} | {:.2} {:.2} | {:.1} {:.1} | {:.2}",
                s.hand_v, s.cue_v, s.lead_mm, s.trail_mm, s.ball_v
            );
        }
    }
}
