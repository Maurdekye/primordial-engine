//! Primordial Engine fork: the leg joint (joint/leg.rs). A 75 kg character, rotation locked, its feet 1 m under its
//! centre, stood on static, moving and dynamic ground.
//!
//! SPDX-License-Identifier: MIT

use crate::body::{
    body_apply_force_to_center, body_get_angular_velocity, body_get_linear_velocity, body_get_mass,
    body_get_mass_data, body_get_transform, body_is_awake, body_set_linear_velocity, create_body,
};
use crate::geometry::Sphere;
use crate::group::{insert_group_into_fresh, save_group};
use crate::hull::make_box_hull;
use crate::id::{BodyId, JointId};
use crate::joint::{
    create_leg_joint, destroy_joint, joint_get_constraint_force, joint_get_linear_separation,
    joint_get_type, joint_wake_bodies, leg_joint_get_ride_force, leg_joint_get_target, leg_joint_set_target,
    make_joint_id, JointType,
};
use crate::math_functions::{
    add, cross, length, mul_mv, mul_sv, sub, Pos, Quat, Transform, Vec3, PI, QUAT_IDENTITY,
    VEC3_ZERO,
};
use crate::recording::{
    clone_world_via_snapshot, hash_world_state, validate_replay, Recording,
};
use crate::shape::{create_hull_shape, create_sphere_shape};
use crate::types::{
    default_body_def, default_leg_joint_def, default_shape_def, default_world_def, BodyType,
    LegJointDef, MotionLocks,
};
use crate::world::{world_start_recording, world_stop_recording, World};

const DT: f32 = 1.0 / 60.0;
const SUB_STEPS: i32 = 4;
const MASS: f32 = 75.0;
const GRAVITY: f32 = 15.0;
const WEIGHT: f32 = MASS * GRAVITY;

fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
}

fn pos(x: f32, y: f32, z: f32) -> Pos {
    Pos { x: x as _, y: y as _, z: z as _ }
}

fn step(world: &mut World) {
    world.step(DT, SUB_STEPS);
}

fn world(gravity: f32) -> World {
    let mut def = default_world_def();
    def.gravity = v(0.0, -gravity, 0.0);
    let mut world = World::new(&def);
    world.canonical_contact_order = true;
    world
}

/// The test keys every shape and joint itself, as pe-physics does.
fn key(world: &mut World, shape: crate::id::ShapeId, k: u128) {
    world.shapes[(shape.index1 - 1) as usize].canonical_key = (k, 1);
}

/// A box whose top centre is at `top`.
fn ground(world: &mut World, type_: BodyType, top: Pos, half: Vec3, mass: f32) -> BodyId {
    let mut def = default_body_def();
    def.type_ = type_;
    def.position = pos(top.x as f32, top.y as f32 - half.y, top.z as f32);
    let body = create_body(world, &def);
    let mut shape = default_shape_def();
    shape.density = mass / (8.0 * half.x * half.y * half.z);
    let hull = make_box_hull(half.x, half.y, half.z);
    let s = create_hull_shape(world, body, &shape, &hull.base);
    key(world, s, body.index1 as u128);
    body
}

/// The character with its feet at `feet`.
fn character(world: &mut World, feet: Pos, locked: bool) -> BodyId {
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.position = pos(feet.x as f32, feet.y as f32 + 1.0, feet.z as f32);
    def.motion_locks = MotionLocks {
        angular_x: locked,
        angular_y: locked,
        angular_z: locked,
        ..MotionLocks::default()
    };
    let body = create_body(world, &def);
    let radius = 0.25;
    let mut shape = default_shape_def();
    shape.density = MASS / (4.0 / 3.0 * PI * radius * radius * radius);
    let s = create_sphere_shape(world, body, &shape, &Sphere { center: VEC3_ZERO, radius });
    key(world, s, body.index1 as u128);
    assert!((body_get_mass(world, body) - MASS).abs() < 0.01);
    body
}

/// Legs that can do everything a test needs, standing `body` on `on` at the world's `point`, level ground.
fn legs(world: &World, on: BodyId, body: BodyId, point: Pos) -> LegJointDef {
    let mut def = default_leg_joint_def();
    def.base.body_id_a = on;
    def.base.body_id_b = body;
    let xf = body_get_transform(world, on);
    def.base.local_frame_a = Transform {
        p: v(
            (point.x - xf.p.x) as f32,
            (point.y - xf.p.y) as f32,
            (point.z - xf.p.z) as f32,
        ),
        q: QUAT_IDENTITY,
    };
    def.base.local_frame_b.p = v(0.0, -1.0, 0.0);
    def.max_drive_force = 3000.0;
    def.max_push_force = 6000.0;
    def.max_lift_impulse = 100.0;
    def.ride_rate = 15.0;
    def.max_rise_speed = 4.0;
    def.max_drop_speed = 6.0;
    def.rise_brake = 12.0;
    def
}

fn make(world: &mut World, def: &LegJointDef) -> JointId {
    let joint = create_leg_joint(world, def);
    world.joints[(joint.index1 - 1) as usize].canonical_key = 1;
    joint
}

fn feet(world: &World, body: BodyId) -> Vec3 {
    let p = body_get_transform(world, body).p;
    v(p.x as f32, p.y as f32 - 1.0, p.z as f32)
}

/// A character standing on a wide static floor at y = 0, with its legs changed by `tune`.
fn standing(tune: impl FnOnce(&mut LegJointDef)) -> (World, BodyId, JointId) {
    let mut world = world(GRAVITY);
    let floor = ground(&mut world, BodyType::Static, pos(0.0, 0.0, 0.0), v(50.0, 1.0, 50.0), 0.0);
    let body = character(&mut world, pos(0.0, 0.0, 0.0), true);
    let mut def = legs(&world, floor, body, pos(0.0, 0.0, 0.0));
    tune(&mut def);
    let joint = make(&mut world, &def);
    (world, body, joint)
}

/// Two full hands (3,000 N) and the character's weight on the push, while a full drive starts it walking: the height
/// holds to 0.1 mm, and the walk accelerates at the drive's whole 40 m/s². With one cap for both, as a motor joint has,
/// it would sink. (@fable-reviewer's sum: 1,125 + 3,000 N.)
#[test]
fn the_ride_holds_a_two_handed_load_while_the_drive_is_at_its_cap() {
    let (mut world, body, joint) = standing(|_| {});
    assert_eq!(joint_get_type(&world, joint), JointType::Leg);
    leg_joint_set_target(&mut world, joint, v(5.0, 0.0, 0.0), 0.0);
    assert_eq!(leg_joint_get_target(&world, joint), (v(5.0, 0.0, 0.0), 0.0));
    let mut worst = 0.0f32;
    for frame in 1..=60 {
        body_apply_force_to_center(&mut world, body, v(0.0, -3000.0, 0.0), true);
        step(&mut world);
        worst = worst.max(feet(&world, body).y.abs());
        let speed = body_get_linear_velocity(&world, body).x;
        let want = (40.0 * DT * frame as f32).min(5.0);
        assert!((speed - want).abs() < 0.01, "frame {frame}: {speed} m/s, want {want}");
    }
    let (push, pull) = leg_joint_get_ride_force(&world, joint);
    println!("LEG load: worst height {worst} m, push {push} N, pull {pull} N");
    assert!(worst < 1.0e-4, "the height moved {worst} m");
    assert!((push - (WEIGHT + 3000.0)).abs() < 5.0, "push {push} N");
    assert_eq!(pull, 0.0);
    let force = joint_get_constraint_force(&world, joint);
    assert!((force.y - push).abs() < 1.0e-2 && force.x.abs() < 5.0, "{force:?}");
    assert!(joint_get_linear_separation(&world, joint) < 1.0e-4);
}

/// Each cap holds alone: a push 100 N short of the weight sinks at the acceleration that leaves, and a side pull is
/// held to the last newton of the drive and slips past it.
#[test]
fn each_part_is_capped_on_its_own() {
    let (mut world, body, joint) = standing(|def| def.max_push_force = WEIGHT - 100.0);
    for _ in 0..30 {
        step(&mut world);
    }
    let (fall, want) = (-body_get_linear_velocity(&world, body).y, 100.0 / MASS * 0.5);
    assert!((fall - want).abs() < 0.01, "sinks at {fall} m/s, want {want}");
    let (push, _) = leg_joint_get_ride_force(&world, joint);
    assert!((push - (WEIGHT - 100.0)).abs() < 0.1, "push {push} N");

    for (pull, holds) in [(110.0, true), (2950.0, true), (3050.0, false)] {
        let (mut world, body, _) = standing(|_| {});
        for _ in 0..300 {
            body_apply_force_to_center(&mut world, body, v(0.0, 0.0, pull), true);
            step(&mut world);
        }
        let moved = feet(&world, body).z;
        println!("LEG side pull {pull} N for 5 s: moved {moved} m");
        if holds {
            assert!(moved.abs() < 1.0e-3, "{pull} N dragged a braced character {moved} m");
        } else {
            // 50 N over the cap on 75 kg for 5 s: 8.3 m.
            assert!((moved - 8.33).abs() < 0.3, "{pull} N moved it {moved} m");
        }
    }
}

/// With a footing, the drive is capped by the push too: 0.8 of the weight here, so 12 m/s².
#[test]
fn a_footing_caps_the_drive_by_the_push() {
    let (mut world, body, joint) = standing(|def| {
        def.enable_footing = true;
        def.footing = 0.8;
    });
    // One step, so the push is there to stand on.
    step(&mut world);
    leg_joint_set_target(&mut world, joint, v(0.0, 0.0, 5.0), 0.0);
    for _ in 0..15 {
        step(&mut world);
    }
    let speed = body_get_linear_velocity(&world, body).z;
    assert!((speed - 0.8 * GRAVITY * 0.25).abs() < 0.05, "{speed} m/s");
}

/// Two free bodies, no gravity, both able to turn: whatever the legs do (push up, drive across, pull down, lift), the
/// pair's linear and angular momentum stay zero. This is why a character can't lift itself by what it stands on.
#[test]
fn every_part_pushes_back_on_the_ground() {
    let mut world = world(0.0);
    let top = pos(0.3, 0.0, -0.2);
    let block = ground(&mut world, BodyType::Dynamic, pos(0.0, 0.0, 0.0), v(1.0, 0.2, 0.8), 100.0);
    let body = character(&mut world, top, false);
    let mut def = legs(&world, block, body, pos(0.0, -0.1, 0.0));
    // Tilted ground, so all three axes take part.
    def.base.local_frame_a.q = Quat { v: v(0.0, 0.0, 0.0998334), s: 0.9950042 };
    def.max_pull_force = 2000.0;
    let joint = make(&mut world, &def);
    let momentum = |world: &World| {
        let (mut p, mut l, mut biggest) = (VEC3_ZERO, VEC3_ZERO, 0.0f32);
        for b in [block, body] {
            let (mass, vel) = (body_get_mass(world, b), body_get_linear_velocity(world, b));
            let xf = body_get_transform(world, b);
            let at = v(xf.p.x as f32, xf.p.y as f32, xf.p.z as f32);
            let w = crate::math_functions::inv_rotate_vector(xf.q, body_get_angular_velocity(world, b));
            let spin = mul_mv(body_get_mass_data(world, b).inertia, w);
            p = add(p, mul_sv(mass, vel));
            let spin = crate::math_functions::rotate_vector(xf.q, spin);
            l = add(l, add(cross(at, mul_sv(mass, vel)), spin));
            biggest = biggest.max(mass * length(vel));
        }
        (length(p), length(l), biggest)
    };
    let (mut pushed, mut pulled) = (0.0f32, 0.0f32);
    for (frames, target, lift) in
        [(10, v(2.0, 0.0, 1.0), 0.0), (10, v(-1.0, 0.0, 0.5), 0.0), (2, VEC3_ZERO, 3.0), (20, v(0.5, 0.0, 0.0), 0.0)]
    {
        leg_joint_set_target(&mut world, joint, target, lift);
        for _ in 0..frames {
            step(&mut world);
            let (push, pull) = leg_joint_get_ride_force(&world, joint);
            pushed = pushed.max(push);
            pulled = pulled.max(pull);
            let (p, l, biggest) = momentum(&world);
            println!("LEG momentum: linear {p}, angular {l}, of {biggest} N s exchanged");
            assert!(p < 1.0e-3 * biggest.max(1.0), "linear momentum {p} N s");
            // The step's own integration of a spinning box drifts a little.
            assert!(l < 1.0e-2 * biggest.max(1.0), "angular momentum {l} N m s");
        }
    }
    assert!(pushed > 0.0 && pulled > 0.0, "both ride parts ran: {pushed} N, {pulled} N");
}

/// A platform carries who stands on it: a rising, sliding one takes the character along, with no input.
#[test]
fn a_moving_platform_carries() {
    let mut world = world(GRAVITY);
    let platform =
        ground(&mut world, BodyType::Kinematic, pos(0.0, 0.0, 0.0), v(2.0, 0.2, 2.0), 0.0);
    let body = character(&mut world, pos(0.5, 0.0, 0.0), true);
    let def = legs(&world, platform, body, pos(0.0, 0.0, 0.0));
    make(&mut world, &def);
    let speed = v(2.0, 1.0, -0.5);
    body_set_linear_velocity(&mut world, platform, speed);
    for _ in 0..30 {
        step(&mut world);
    }
    let at = |world: &World| {
        let (f, p) = (feet(world, body), body_get_transform(world, platform).p);
        v(f.x - p.x as f32, f.y - (p.y as f32 + 0.2), f.z - p.z as f32)
    };
    let before = at(&world);
    for _ in 0..120 {
        step(&mut world);
    }
    let (after, vel) = (at(&world), body_get_linear_velocity(&world, body));
    println!("LEG platform: from {before:?} to {after:?} at {vel:?}");
    assert!(length(sub(after, before)) < 1.0e-3, "slid from {before:?} to {after:?}");
    assert!(length(sub(vel, speed)) < 1.0e-2, "{vel:?}");
    assert!(after.y.abs() < 1.0e-3, "height {}", after.y);
}

/// A step up of 0.3 m, with no pull to stop the rise: up at no more than the ride's speed, never past the height, and
/// there within half a second. A step down of 0.3 m with a pull: down at no more than the ride's speed, never below.
#[test]
fn the_ride_reaches_the_height_and_stops_there() {
    for (start, pull) in [(-0.3f32, 0.0f32), (0.3, 3000.0)] {
        let mut world = world(GRAVITY);
        let floor =
            ground(&mut world, BodyType::Static, pos(0.0, 0.0, 0.0), v(50.0, 1.0, 50.0), 0.0);
        let body = character(&mut world, pos(0.0, start, 0.0), true);
        let mut def = legs(&world, floor, body, pos(0.0, 0.0, 0.0));
        def.max_pull_force = pull;
        make(&mut world, &def);
        let mut past = 0.0f32;
        for frame in 1..=60 {
            step(&mut world);
            let (y, vy) = (feet(&world, body).y, body_get_linear_velocity(&world, body).y);
            past = past.max(-y * start.signum());
            assert!((-6.01..=4.01).contains(&vy), "frame {frame}: {vy} m/s");
            if frame % 6 == 0 {
                println!("LEG ride from {start}: frame {frame}, height {y} m, {vy} m/s");
            }
            assert!(frame < 30 || y.abs() < 2.0e-3, "frame {frame}: {y} m off");
        }
        assert!(past < 1.0e-3, "from {start}: {past} m past the height");
    }
}

/// A jump is a lift for one frame, then no joint. From the floor it leaves at the lift's speed. From a free block the
/// two part at that speed, each with the same momentum. From a crate resting on the floor it's nearly the whole speed,
/// because the floor holds the crate.
#[test]
fn a_lift_is_a_jump_that_pushes_the_ground_away() {
    const JUMP: f32 = 5.2;
    let run = |on: BodyType, mass: f32, gravity: f32, floor: bool| {
        let mut world = world(gravity);
        if floor {
            ground(&mut world, BodyType::Static, pos(0.0, -0.8, 0.0), v(50.0, 1.0, 50.0), 0.0);
        }
        let block = ground(&mut world, on, pos(0.0, 0.0, 0.0), v(0.4, 0.4, 0.4), mass);
        let body = character(&mut world, pos(0.0, 0.0, 0.0), true);
        let mut def = legs(&world, block, body, pos(0.0, 0.0, 0.0));
        def.max_lift_impulse = 1000.0;
        let joint = make(&mut world, &def);
        for _ in 0..60 {
            step(&mut world);
        }
        leg_joint_set_target(&mut world, joint, VEC3_ZERO, JUMP);
        // A target doesn't wake the bodies, and a character standing still sleeps.
        joint_wake_bodies(&mut world, joint);
        step(&mut world);
        destroy_joint(&mut world, joint, true);
        let up = |b| body_get_linear_velocity(&world, b).y;
        println!("LEG jump on {on:?} {mass} kg, floor {floor}: up {}, block {}", up(body), up(block));
        (up(body), up(block))
    };
    let (up, _) = run(BodyType::Static, 0.0, GRAVITY, false);
    assert!((up - JUMP).abs() < 0.02, "{up} m/s off the floor");
    let (up, down) = run(BodyType::Dynamic, 40.0, 0.0, false);
    assert!((up - down - JUMP).abs() < 0.02, "part at {} m/s", up - down);
    assert!((MASS * up + 40.0 * down).abs() < 0.1, "momentum {}", MASS * up + 40.0 * down);
    let (up, down) = run(BodyType::Dynamic, 40.0, GRAVITY, true);
    assert!(up > 0.9 * JUMP && up < JUMP + 0.05, "{up} m/s off a resting crate, which moves at {down}");
}

/// Standing still with an unchanged target, a character and the crate under it fall asleep; a side pull wakes them.
#[test]
fn a_character_standing_still_sleeps_with_what_it_stands_on() {
    let (mut world, body, block, _) = on_a_crate();
    let mut slept = None;
    for frame in 0..240 {
        step(&mut world);
        if !body_is_awake(&world, body) && !body_is_awake(&world, block) {
            slept = Some(frame);
            break;
        }
    }
    println!("LEG sleep: at frame {slept:?}");
    assert!(slept.is_some(), "a character standing still never slept");
    body_apply_force_to_center(&mut world, body, v(200.0, 0.0, 0.0), true);
    step(&mut world);
    assert!(body_is_awake(&world, body) && body_is_awake(&world, block), "woken together");
}

/// A character on a 60 kg crate on a static floor.
fn on_a_crate() -> (World, BodyId, BodyId, JointId) {
    let mut world = world(GRAVITY);
    ground(&mut world, BodyType::Static, pos(0.0, -0.8, 0.0), v(50.0, 1.0, 50.0), 0.0);
    let block = ground(&mut world, BodyType::Dynamic, pos(0.0, 0.0, 0.0), v(0.6, 0.4, 0.6), 60.0);
    let body = character(&mut world, pos(0.1, 0.05, 0.0), true);
    let mut def = legs(&world, block, body, pos(0.0, 0.0, 0.0));
    def.enable_footing = true;
    def.footing = 0.8;
    let joint = make(&mut world, &def);
    (world, body, block, joint)
}

/// A walk back and forth, with a hop's lift every 40 frames (the joint stays, so it lands again).
fn walk(world: &mut World, joint: JointId, frame: i32) {
    let side = if frame / 20 % 2 == 0 { 1.5 } else { -1.5 };
    let lift = if frame % 40 == 39 { 2.0 } else { 0.0 };
    leg_joint_set_target(world, joint, v(side, 0.0, 0.3), lift);
    step(world);
}

/// The joint's whole state is in the image: a world restored mid-walk steps on bit for bit.
#[test]
fn an_image_mid_walk_repeats_bit_for_bit() {
    let (mut world, _, _, joint) = on_a_crate();
    for at in [0, 25, 39] {
        for frame in 0..at {
            walk(&mut world, joint, frame);
        }
        let mut copy = clone_world_via_snapshot(&world).expect("snapshot restore");
        // The canonical rules and keys aren't in the image: their owner sets them again after a restore.
        copy.canonical_contact_order = true;
        for (shape, from) in copy.shapes.iter_mut().zip(&world.shapes) {
            shape.canonical_key = from.canonical_key;
        }
        copy.joints[(joint.index1 - 1) as usize].canonical_key = 1;
        let there = JointId { world0: copy.world_id, ..joint };
        assert_eq!(joint_get_type(&copy, there), JointType::Leg);
        assert_eq!(hash_world_state(&world), hash_world_state(&copy), "restored at {at}");
        for frame in at..at + 90 {
            walk(&mut world, joint, frame);
            walk(&mut copy, there, frame);
            assert_eq!(hash_world_state(&world), hash_world_state(&copy), "frame {frame}");
        }
    }
}

/// A recording of a walk, the joint's creation included, replays to the same hashes.
#[test]
fn a_recording_replays() {
    let mut world = World::new(&default_world_def());
    world_start_recording(&mut world, Recording::new(0));
    let floor = ground(&mut world, BodyType::Static, pos(0.0, 0.0, 0.0), v(50.0, 1.0, 50.0), 0.0);
    let body = character(&mut world, pos(0.0, 0.2, 0.0), true);
    let mut def = legs(&world, floor, body, pos(0.0, 0.0, 0.0));
    def.enable_footing = true;
    def.footing = 0.8;
    def.max_pull_force = 500.0;
    def.drive_velocity = v(1.0, 0.0, 0.0);
    let joint = create_leg_joint(&mut world, &def);
    for frame in 0..90 {
        walk(&mut world, joint, frame);
    }
    let moved = feet(&world, body);
    assert!(length(moved) > 0.1, "it walked: {moved:?}");
    let recording = world_stop_recording(&mut world).expect("recording active");
    assert!(validate_replay(recording.data(), 1));
}

/// A group holding the character, its crate and the joint, saved mid-walk and inserted into a world with only the
/// floor, steps on bit for bit as in the world it came from (re-solve step 4: a group replayed alone).
#[test]
fn a_group_with_legs_replays_alone_bit_for_bit() {
    let (mut world, body, block, joint) = on_a_crate();
    for frame in 0..33 {
        walk(&mut world, joint, frame);
    }
    let members = [block.index1 - 1, body.index1 - 1];
    let image = save_group(&world, &members, &[0]).unwrap();
    let mut alone = self::world(GRAVITY);
    ground(&mut alone, BodyType::Static, pos(0.0, -0.8, 0.0), v(50.0, 1.0, 50.0), 0.0);
    let (ids, joints) = insert_group_into_fresh(&mut alone, &image, &[0]);
    assert_eq!(joints.len(), 1);
    alone.joints[joints[0] as usize].canonical_key = 1;
    let there = make_joint_id(&alone, joints[0]);
    let sims = |world: &World, bodies: &[i32]| -> Vec<String> {
        let sim = |&b: &i32| {
            let body = &world.bodies[b as usize];
            let sims = &world.solver_sets[body.set_index as usize].body_sims;
            format!("{:?}", sims[body.local_index as usize])
        };
        bodies.iter().map(sim).collect()
    };
    assert_eq!(sims(&alone, &ids), sims(&world, &members), "as saved");
    for frame in 33..153 {
        walk(&mut world, joint, frame);
        walk(&mut alone, there, frame);
        assert_eq!(sims(&alone, &ids), sims(&world, &members), "frame {frame}");
    }
}
