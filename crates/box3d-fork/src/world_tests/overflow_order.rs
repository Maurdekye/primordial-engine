//! L0 (re-solve step 4, L1 audit F1): the overflow colour is solved serially, in array order, and its arrays change by
//! appends and swap-removes, so two worlds of equal content can hold its contacts and joints in different orders.
//! Under `World::canonical_contact_order` the step sorts them first (`constraint_graph::sort_overflow`), so the order
//! a history left behind doesn't reach the solution.

use crate::body::create_body;
use crate::constraint_graph::OVERFLOW_INDEX;
use crate::hull::make_box_hull;
use crate::joint::create_spherical_joint;
use crate::math_functions::{Pos, Vec3};
use crate::recording::hash::hash_world_state;
use crate::shape::create_hull_shape;
use crate::types::{default_body_def, default_shape_def, default_spherical_joint_def, default_world_def, BodyType};
use crate::world::World;

fn pos(x: f32, y: f32, z: f32) -> Pos {
    Pos { x: x as _, y: y as _, z: z as _ }
}

/// A dynamic hub plate on the ground carrying 32 boxes, more than there are dynamic colours, so the hub is in every
/// dynamic colour and the rest of its contacts go to the overflow colour; after 30 frames, three spherical joints
/// from the hub to boxes, colliding connected, which go there too. Every shape and joint is keyed (in creation order, standing in for an
/// owner's keys), and the world runs `canonical` or not, without sleep. Stepped 40 frames.
fn hub_world(canonical: bool) -> World {
    // No sleep: a resting pile would sleep, and a sleeping island has no constraint in the graph.
    let mut def = default_world_def();
    def.enable_sleep = false;
    let mut world = World::new(&def);
    world.canonical_contact_order = canonical;
    let mut keyed = 0u128;
    let mut key_last_shape = |world: &mut World, shape: crate::id::ShapeId| {
        keyed += 1;
        world.shapes[(shape.index1 - 1) as usize].canonical_key = (keyed << 8) | 1;
    };
    let mut body_def = default_body_def();
    body_def.position = pos(0.0, -1.0, 0.0);
    let ground = create_body(&mut world, &body_def);
    let s = create_hull_shape(&mut world, ground, &default_shape_def(), &make_box_hull(20.0, 1.0, 20.0).base);
    key_last_shape(&mut world, s);
    let mut body_def = default_body_def();
    body_def.type_ = BodyType::Dynamic;
    body_def.position = pos(0.0, 0.25, 0.0);
    let hub = create_body(&mut world, &body_def);
    let s = create_hull_shape(&mut world, hub, &default_shape_def(), &make_box_hull(4.0, 0.25, 4.0).base);
    key_last_shape(&mut world, s);
    let small = make_box_hull(0.2, 0.2, 0.2);
    let mut boxes = Vec::new();
    for i in 0..6 {
        for j in 0..6 {
            let (x, z) = (-3.5 + 1.4 * i as f32, -3.5 + 1.4 * j as f32);
            if x.abs() < 1.0 && z.abs() < 1.0 {
                continue;
            }
            let mut body_def = default_body_def();
            body_def.type_ = BodyType::Dynamic;
            body_def.position = pos(x, 0.7, z);
            let b = create_body(&mut world, &body_def);
            let s = create_hull_shape(&mut world, b, &default_shape_def(), &small.base);
            key_last_shape(&mut world, s);
            boxes.push((b, x, z));
        }
    }
    for _ in 0..30 {
        world.step(1.0 / 60.0, 4);
    }
    for (k, &(b, x, z)) in boxes.iter().step_by(11).enumerate() {
        let mut def = default_spherical_joint_def();
        def.base.body_id_a = hub;
        def.base.body_id_b = b;
        def.base.local_frame_a.p = Vec3::new(x, 0.25, z);
        def.base.local_frame_b.p = Vec3::new(0.0, -0.2, 0.0);
        // Keep the hub-box contact: a joint that doesn't collide destroys it, freeing a dynamic colour for the next joint.
        def.base.collide_connected = true;
        let j = create_spherical_joint(&mut world, &def);
        world.joints[(j.index1 - 1) as usize].canonical_key = k as u64 + 1;
    }
    for _ in 0..10 {
        world.step(1.0 / 60.0, 4);
    }
    world
}

/// The overflow colour's contacts and joint sims, reversed, their `local_index` rewritten: equal content, another
/// order, as another history could leave it.
fn reverse_overflow(world: &mut World) {
    let overflow = &mut world.constraint_graph.colors[OVERFLOW_INDEX as usize];
    overflow.contacts.reverse();
    overflow.joint_sims.reverse();
    let contacts: Vec<i32> = overflow.contacts.iter().map(|c| c.contact_id).collect();
    let joints: Vec<i32> = overflow.joint_sims.iter().map(|j| j.joint_id).collect();
    for (i, c) in contacts.into_iter().enumerate() {
        world.contacts[c as usize].local_index = i as i32;
    }
    for (i, j) in joints.into_iter().enumerate() {
        world.joints[j as usize].local_index = i as i32;
    }
}

/// Each frame's state hash, over `n` frames.
fn run(world: &mut World, n: usize) -> Vec<u64> {
    (0..n)
        .map(|_| {
            world.step(1.0 / 60.0, 4);
            hash_world_state(world)
        })
        .collect()
}

#[test]
fn under_the_canonical_rules_the_overflow_colour_s_order_does_not_reach_the_future() {
    let (mut kept, mut reordered) = (hub_world(true), hub_world(true));
    let overflow = &kept.constraint_graph.colors[OVERFLOW_INDEX as usize];
    assert!(overflow.contacts.len() >= 2, "overflow contacts: {}", overflow.contacts.len());
    assert!(overflow.joint_sims.len() >= 2, "overflow joints: {}", overflow.joint_sims.len());
    assert_eq!(hash_world_state(&kept), hash_world_state(&reordered));
    reverse_overflow(&mut reordered);
    assert_eq!(run(&mut reordered, 120), run(&mut kept, 120), "the futures diverge");
}

/// The scene is a real test of the order: without the rules, the same reversal changes the future.
#[test]
fn without_the_canonical_rules_the_overflow_colour_s_order_reaches_the_future() {
    let (mut kept, mut reordered) = (hub_world(false), hub_world(false));
    reverse_overflow(&mut reordered);
    assert_ne!(run(&mut reordered, 120), run(&mut kept, 120));
}
