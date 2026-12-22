//! The leg joint: a character's legs. Primordial Engine fork; upstream Box3D has no such joint.
//!
//! It stands body B (the character) on body A (the ground, static or moving) with two capped parts:
//!
//! * **The ride**, along the ground's normal (frame A's y axis). B's anchor is the feet, frame A's origin a point of the
//!   ground. The ride drives the feet's height over the ground to zero at a bounded speed: a push that lifts, holds and
//!   lands, and a pull that keeps the feet down where the ground falls away. Each has its own force cap, so the ground
//!   can push hard and pull weakly, or not at all.
//! * **The drive**, across the normal: a target velocity relative to the ground under the feet, with its own force cap,
//!   and optionally capped at a footing coefficient times the push the ride delivers (like friction).
//!
//! Every impulse acts on both bodies, equal and opposite, at the feet. A motor joint can't do this: it has one cap for
//! the whole force vector, so walking hard would take the support away.
//!
//! Both parts are velocity constraints like the motor joint's, solved the same with and without bias, so the height
//! error becomes real velocity, not a position correction the relax pass takes back. There is no angular part: lock B's
//! rotation, or balance it with another joint.
//!
//! SPDX-License-Identifier: MIT

use super::{get_joint_sim_check_type, get_joint_sim_check_type_ref, JointSim, JointType, LegJoint};
use crate::body::{body_flags, BodyState, IDENTITY_BODY_STATE};
use crate::core::NULL_INDEX;
use crate::id::JointId;
use crate::math_functions::{
    add, add_mm, blend2, blend3, clamp_float, cross, det, dot, length_squared2,
    make_matrix_from_quat, max_float, min_float, mul_add, mul_mv, mul_quat, mul_sub, mul_sv,
    mul_sv2, rotate_vector, solve2, sub, sub2, sub_pos, Mat2, Vec2, Vec3,
};
use crate::solver::StepContext;
use crate::solver_set::AWAKE_SET;
use crate::world::World;

/// Set what the legs do: the velocity of the feet over the ground, in world space (its part along the ground's normal is
/// ignored), and the lift, a speed off the ground the ride drives to instead of holding the height, for a jump
/// (0: none). It pushes until the two part at that speed, but never past that speed above the ground's own at the
/// start of the step. Doesn't wake the bodies.
pub fn leg_joint_set_target(
    world: &mut World,
    joint_id: JointId,
    drive_velocity: Vec3,
    lift_speed: f32,
) {
    crate::recording::with_recording(world, |rec| {
        rec.write_leg_joint_set_target(joint_id, drive_velocity, lift_speed);
    });
    let joint = get_joint_sim_check_type(world, joint_id, JointType::Leg).leg_mut();
    joint.drive_velocity = drive_velocity;
    joint.lift_speed = max_float(0.0, lift_speed);
}

/// The target velocity across the ground and the lift ([`leg_joint_set_target`]).
pub fn leg_joint_get_target(world: &World, joint_id: JointId) -> (Vec3, f32) {
    let joint = get_joint_sim_check_type_ref(world, joint_id, JointType::Leg).leg();
    (joint.drive_velocity, joint.lift_speed)
}

/// The force the ride pushed the feet up with and the force it pulled them down with in the latest sub-step, N, both
/// along the ground's normal and never negative.
pub fn leg_joint_get_ride_force(world: &World, joint_id: JointId) -> (f32, f32) {
    let joint = get_joint_sim_check_type_ref(world, joint_id, JointType::Leg).leg();
    (
        world.inv_h * joint.push_impulse,
        world.inv_h * joint.pull_impulse,
    )
}

/// The force on body B in the latest sub-step.
pub fn get_leg_joint_force(world: &World, base: &JointSim) -> Vec3 {
    let joint = base.leg();
    mul_sv(
        world.inv_h,
        blend3(
            joint.drive_impulse.x,
            joint.axis_x,
            joint.push_impulse - joint.pull_impulse,
            joint.normal,
            joint.drive_impulse.y,
            joint.axis_z,
        ),
    )
}

pub fn prepare_leg_joint(world: &World, base: &mut JointSim, context: &StepContext) {
    debug_assert!(base.type_ == JointType::Leg);

    let body_a = &world.bodies[base.body_id_a as usize];
    let body_b = &world.bodies[base.body_id_b as usize];
    debug_assert!(body_a.set_index == AWAKE_SET || body_b.set_index == AWAKE_SET);

    let body_sim_a =
        &world.solver_sets[body_a.set_index as usize].body_sims[body_a.local_index as usize];
    let body_sim_b =
        &world.solver_sets[body_b.set_index as usize].body_sims[body_b.local_index as usize];

    base.inv_mass_a = body_sim_a.inv_mass;
    base.inv_mass_b = body_sim_b.inv_mass;
    base.inv_i_a = body_sim_a.inv_inertia_world;
    base.inv_i_b = body_sim_b.inv_inertia_world;
    base.fixed_rotation = det(add_mm(base.inv_i_a, base.inv_i_b)) < 1000.0 * f32::MIN_POSITIVE;

    let (frame_a, frame_b) = (base.local_frame_a, base.local_frame_b);
    let slot = |body: &crate::body::Body| {
        if body.set_index == AWAKE_SET {
            body.local_index
        } else {
            NULL_INDEX
        }
    };
    let axes = make_matrix_from_quat(mul_quat(body_sim_a.transform.q, frame_a.q));
    let a = state(&world.solver_sets[AWAKE_SET as usize].body_states, slot(body_a));

    let joint = base.leg_mut();
    joint.index_a = slot(body_a);
    joint.index_b = slot(body_b);
    joint.anchor_a = rotate_vector(
        body_sim_a.transform.q,
        sub(frame_a.p, body_sim_a.local_center),
    );
    joint.anchor_b = rotate_vector(
        body_sim_b.transform.q,
        sub(frame_b.p, body_sim_b.local_center),
    );
    joint.delta_center = sub_pos(body_sim_b.center, body_sim_a.center);
    joint.axis_x = axes.cx;
    joint.normal = axes.cy;
    joint.axis_z = axes.cz;
    let feet = add(joint.delta_center, joint.anchor_b);
    joint.ground_speed = dot(add(a.linear_velocity, cross(a.angular_velocity, feet)), joint.normal);

    if !context.enable_warm_starting {
        joint.reset_impulses();
    }
}

/// Where the joint acts in one sub-step, and its three axes, from the bodies' states.
struct Row {
    /// The feet from each body's centre: both bodies get their impulse there.
    r_a: Vec3,
    r_b: Vec3,
    axis_x: Vec3,
    normal: Vec3,
    axis_z: Vec3,
    /// The feet's height over the ground, along the normal.
    height: f32,
}

fn row(joint: &LegJoint, a: &BodyState, b: &BodyState) -> Row {
    let r_a = rotate_vector(a.delta_rotation, joint.anchor_a);
    let r_b = rotate_vector(b.delta_rotation, joint.anchor_b);
    let centers = add(sub(b.delta_position, a.delta_position), joint.delta_center);
    // The feet from A's centre.
    let feet = add(centers, r_b);
    let normal = rotate_vector(a.delta_rotation, joint.normal);
    Row {
        r_a: feet,
        r_b,
        axis_x: rotate_vector(a.delta_rotation, joint.axis_x),
        normal,
        axis_z: rotate_vector(a.delta_rotation, joint.axis_z),
        height: dot(sub(feet, r_a), normal),
    }
}

fn state(states: &[BodyState], index: i32) -> BodyState {
    if index == NULL_INDEX {
        IDENTITY_BODY_STATE
    } else {
        states[index as usize]
    }
}

/// Write a state back, if its body is dynamic.
fn put(states: &mut [BodyState], index: i32, state: BodyState) {
    if state.flags & body_flags::DYNAMIC_FLAG != 0 {
        states[index as usize] = state;
    }
}

/// Apply `impulse` at the feet: to B, and its opposite to A.
fn apply(base: &JointSim, r: &Row, a: &mut BodyState, b: &mut BodyState, impulse: Vec3) {
    a.linear_velocity = mul_sub(a.linear_velocity, base.inv_mass_a, impulse);
    a.angular_velocity = sub(
        a.angular_velocity,
        mul_mv(base.inv_i_a, cross(r.r_a, impulse)),
    );
    b.linear_velocity = mul_add(b.linear_velocity, base.inv_mass_b, impulse);
    b.angular_velocity = add(
        b.angular_velocity,
        mul_mv(base.inv_i_b, cross(r.r_b, impulse)),
    );
}

/// The feet's velocity over the ground right under them.
fn relative_velocity(r: &Row, a: &BodyState, b: &BodyState) -> Vec3 {
    sub(
        add(b.linear_velocity, cross(b.angular_velocity, r.r_b)),
        add(a.linear_velocity, cross(a.angular_velocity, r.r_a)),
    )
}

pub fn warm_start_leg_joint(base: &mut JointSim, states: &mut [BodyState]) {
    debug_assert!(base.type_ == JointType::Leg);

    let joint = *base.leg();
    let mut a = state(states, joint.index_a);
    let mut b = state(states, joint.index_b);
    let r = row(&joint, &a, &b);
    let impulse = blend3(
        joint.drive_impulse.x,
        r.axis_x,
        joint.push_impulse - joint.pull_impulse,
        r.normal,
        joint.drive_impulse.y,
        r.axis_z,
    );
    apply(base, &r, &mut a, &mut b, impulse);
    put(states, joint.index_a, a);
    put(states, joint.index_b, b);
}

pub fn solve_leg_joint(base: &mut JointSim, context: &StepContext, states: &mut [BodyState]) {
    debug_assert!(base.type_ == JointType::Leg);

    let mut joint = *base.leg();
    let (m, i_a, i_b) = (
        base.inv_mass_a + base.inv_mass_b,
        base.inv_i_a,
        base.inv_i_b,
    );
    let mut a = state(states, joint.index_a);
    let mut b = state(states, joint.index_b);
    let r = row(&joint, &a, &b);

    // The drive, first, so the ride has the last word on the height.
    {
        let cdot = sub(relative_velocity(&r, &a, &b), joint.drive_velocity);
        let cdot = Vec2 {
            x: dot(cdot, r.axis_x),
            y: dot(cdot, r.axis_z),
        };
        let (s_ax, s_bx) = (cross(r.r_a, r.axis_x), cross(r.r_b, r.axis_x));
        let (s_az, s_bz) = (cross(r.r_a, r.axis_z), cross(r.r_b, r.axis_z));
        let kxx = m + dot(s_ax, mul_mv(i_a, s_ax)) + dot(s_bx, mul_mv(i_b, s_bx));
        let kxz = dot(s_ax, mul_mv(i_a, s_az)) + dot(s_bx, mul_mv(i_b, s_bz));
        let kzz = m + dot(s_az, mul_mv(i_a, s_az)) + dot(s_bz, mul_mv(i_b, s_bz));
        let k = Mat2 {
            cx: Vec2 { x: kxx, y: kxz },
            cy: Vec2 { x: kxz, y: kzz },
        };

        let mut most = context.h * joint.max_drive_force;
        if joint.enable_footing {
            // The push of the ride's latest solve, as a contact's friction uses its normal impulse.
            most = min_float(most, joint.footing * joint.push_impulse);
        }
        let old = joint.drive_impulse;
        let mut new = sub2(old, solve2(k, cdot));
        let l2 = length_squared2(new);
        if l2 > most * most {
            new = mul_sv2(most / l2.sqrt(), new);
        }
        joint.drive_impulse = new;
        let delta = sub2(new, old);
        let impulse = blend2(delta.x, r.axis_x, delta.y, r.axis_z);
        apply(base, &r, &mut a, &mut b, impulse);
    }

    // The ride: a push and a pull along the normal.
    {
        let (s_a, s_b) = (cross(r.r_a, r.normal), cross(r.r_b, r.normal));
        let k = m + dot(s_a, mul_mv(i_a, s_a)) + dot(s_b, mul_mv(i_b, s_b));
        let mass = if k > 0.0 { 1.0 / k } else { 0.0 };
        // An error never closes faster than in one sub-step.
        let rate = min_float(joint.ride_rate, context.inv_h);

        // The push: at least this fast off the ground. Below the height, up at the ride's speed, slowing in time to
        // stop there without a pull; above it, no faster down than half the push can still stop at the height (the
        // other half carries the weight and the load), nor than reaches it this sub-step. So a landing bends the legs
        // before the feet meet the ground, and doesn't sink them into it.
        let up = if joint.lift_speed > 0.0 {
            joint.lift_speed
        } else if r.height < 0.0 {
            let depth = -r.height;
            let braked = (2.0 * joint.rise_brake * depth).sqrt();
            min_float(min_float(rate * depth, braked), joint.max_rise_speed)
        } else {
            let stoppable = (joint.max_push_force * k * r.height).sqrt();
            -min_float(context.inv_h * r.height, stoppable)
        };
        let cdot = dot(relative_velocity(&r, &a, &b), r.normal);
        let old = joint.push_impulse;
        let mut new = old - mass * (cdot - up);
        if joint.lift_speed > 0.0 {
            // Nor faster than that off the ground as it moved before the step. A crate pushed into the floor rebounds
            // within the step, and without this the legs would add their speed to its rebound's. This bounds B's own
            // speed, so B's mass alone answers for it, and the smaller of the two pushes keeps both.
            let k_b = base.inv_mass_b + dot(s_b, mul_mv(i_b, s_b));
            let feet = add(b.linear_velocity, cross(b.angular_velocity, r.r_b));
            let over = dot(feet, r.normal) - (joint.ground_speed + up);
            if k_b > 0.0 {
                new = min_float(new, old - over / k_b);
            }
        }
        // A lift's cap is an impulse, shared evenly by the sub-steps: a force's would shrink with the step.
        let most = if joint.lift_speed > 0.0 {
            context.h * context.inv_dt * joint.max_lift_impulse
        } else {
            context.h * joint.max_push_force
        };
        joint.push_impulse = clamp_float(new, 0.0, most);
        let delta = joint.push_impulse - old;
        apply(base, &r, &mut a, &mut b, mul_sv(delta, r.normal));

        // The pull: at most this fast off the ground. Above the height, down at the ride's speed; below it, no faster
        // up than reaches it this sub-step. A lift lets go.
        let old = joint.pull_impulse;
        joint.pull_impulse = if joint.lift_speed > 0.0 {
            0.0
        } else {
            let most_up = if r.height > 0.0 {
                -min_float(rate * r.height, joint.max_drop_speed)
            } else {
                -context.inv_h * r.height
            };
            let cdot = dot(relative_velocity(&r, &a, &b), r.normal);
            clamp_float(
                old + mass * (cdot - most_up),
                0.0,
                context.h * joint.max_pull_force,
            )
        };
        let delta = old - joint.pull_impulse;
        apply(base, &r, &mut a, &mut b, mul_sv(delta, r.normal));
    }

    *base.leg_mut() = joint;
    put(states, joint.index_a, a);
    put(states, joint.index_b, b);
}
