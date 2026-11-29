// Primordial Engine fork (D3): swept bodies (`solver/swept.rs`).
//
// SPDX-License-Identifier: MIT

use crate::body::{
    body_get_linear_velocity, body_get_mass as body_mass, body_get_position, body_is_awake, body_set_angular_velocity,
    body_set_linear_velocity, create_body,
};
use crate::math_functions::length_squared;
use crate::geometry::{Capsule, Sphere};
use crate::hull::make_box_hull;
use crate::id::BodyId;
use crate::math_functions::{Pos, Vec3, VEC3_ZERO};
use crate::recording::hash_world_state;
use crate::recording::snapshot::clone_world_via_snapshot;
use crate::constants::linear_slop;
use crate::mesh::{create_mesh, MeshDef};
use crate::shape::{create_capsule_shape, create_hull_shape, create_mesh_shape, create_sphere_shape};
use crate::types::{default_body_def, default_shape_def, default_world_def, BodyType, WorldDef};
use crate::world::{world_set_worker_count, World};

const DT: f32 = 1.0 / 60.0;
const SUB_STEPS: i32 = 4;

fn v3(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
}

fn pos(x: f32, y: f32, z: f32) -> Pos {
    Pos { x: x as _, y: y as _, z: z as _ }
}

fn x_of(world: &World, id: BodyId) -> f32 {
    body_get_position(world, id).x as f32
}

fn separate_sweep_islands(budget: i32, shapes_per_wall: usize) -> (World, Vec<BodyId>) {
    let mut world = World::new(&no_gravity());
    world.swept_iteration_budget = budget;
    let mut ids = Vec::new();
    let wall_shape = make_box_hull(0.005, 0.5, 0.5);
    for lane in 0..64 {
        let y = lane as f32 * 3.0;
        let mut def = default_body_def();
        def.position = pos(0.805, y, 0.0);
        let id = create_body(&mut world, &def);
        for _ in 0..shapes_per_wall {
            create_hull_shape(&mut world, id, &default_shape_def(), &wall_shape.base);
        }
        ids.push(ball(&mut world, pos(0.0, y, 0.0), 0.005, v3(400.0, 0.0, 0.0), true));
    }
    (world, ids)
}

#[test]
fn separate_islands_can_spend_more_than_a_single_budget() {
    let (mut world, ids) = separate_sweep_islands(16, 1);
    world.canonical_contact_order = true;
    world.step(DT / SUB_STEPS as f32, 1);
    assert!(world.swept_counters.iterations > 16);
    assert_eq!(world.swept_counters.exhausted, 0);
    assert!(ids.iter().all(|&id| x_of(&world, id) < 0.805));
}

#[test]
fn every_one_of_64_islands_can_exhaust_the_default_budget() {
    let budget = crate::solver::SWEPT_ITERATION_BUDGET;
    // Coincident wall shapes make enough candidates to exhaust each lane's cap, without joining the lanes.
    let (mut world, _) = separate_sweep_islands(budget, 384);
    world.canonical_contact_order = true;
    world.step(DT / SUB_STEPS as f32, 1);
    assert_eq!(world.swept_counters.iterations, 64 * budget);
    assert_eq!(world.swept_counters.exhausted, 1);
}

#[test]
#[ignore = "timing; run only in a clean window"]
fn measure_64_separate_sweep_islands() {
    let (scene, _) = separate_sweep_islands(16, 1);
    measure_sweep_scene("64 islands", &scene, 31);

    let (scene, _) = separate_sweep_islands(crate::solver::SWEPT_ITERATION_BUDGET, 384);
    measure_sweep_scene("64 islands exhausting at 1024", &scene, 5);

    let mut scene = World::new(&no_gravity());
    for lane in 0..32 {
        deflection_lane(&mut scene, 0.465, lane as f32 * 3.0, 0.0);
    }
    measure_sweep_scene("32 late-deflection lanes", &scene, 31);
}

fn measure_sweep_scene(label: &str, scene: &World, samples: usize) {
    for canonical in [false, true] {
        let mut elapsed = Vec::new();
        let mut counters = scene.swept_counters;
        for _ in 0..samples {
            let mut world = clone_world_via_snapshot(scene).unwrap();
            world.swept_iteration_budget = scene.swept_iteration_budget;
            world.canonical_contact_order = canonical;
            let start = std::time::Instant::now();
            world.step(DT / SUB_STEPS as f32, 1);
            elapsed.push(start.elapsed());
            counters = world.swept_counters;
        }
        elapsed.sort_unstable();
        println!("MEASURED {label} canonical={canonical}: {:.3} ms per step, {} queries, {} hits, {} reconsidered, {} exhausting sub-steps",
            elapsed[elapsed.len() / 2].as_secs_f64() * 1000.0, counters.iterations, counters.hits, counters.reconsidered, counters.exhausted);
    }
}

fn no_gravity() -> WorldDef {
    let mut def = default_world_def();
    def.gravity = VEC3_ZERO;
    def
}

/// A static box wall whose near face is at `x`, `thickness` thick, 2 m square.
fn wall(world: &mut World, x: f32, thickness: f32) {
    let mut def = default_body_def();
    def.position = pos(x + 0.5 * thickness, 0.0, 0.0);
    let id = create_body(world, &def);
    create_hull_shape(world, id, &default_shape_def(), &make_box_hull(0.5 * thickness, 1.0, 1.0).base);
}

/// A dynamic ball at `at` moving at `velocity`.
fn ball(world: &mut World, at: Pos, radius: f32, velocity: Vec3, swept: bool) -> BodyId {
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.position = at;
    def.linear_velocity = velocity;
    def.swept = swept;
    let id = create_body(world, &def);
    create_sphere_shape(world, id, &default_shape_def(), &Sphere { center: VEC3_ZERO, radius });
    id
}

/// A ball 1 m before a 1 cm wall, aimed at it `aim` radians off its normal at `speed`: the largest x its centre
/// reaches in a second.
fn farthest(speed: f32, radius: f32, aim: f32, swept: bool) -> f32 {
    let mut world = World::new(&no_gravity());
    wall(&mut world, 1.0, 0.01);
    let id = ball(&mut world, pos(0.0, 0.0, 0.0), radius, v3(speed * aim.cos(), speed * aim.sin(), 0.0), swept);
    let mut most = f32::NEG_INFINITY;
    for _ in 0..60 {
        world.step(DT, SUB_STEPS);
        most = most.max(x_of(&world, id));
    }
    most
}

#[test]
fn a_swept_ball_never_crosses_a_thin_static_wall() {
    let mut crossed_unswept = 0;
    for &speed in &[10.0f32, 50.0, 100.0, 200.0, 400.0] {
        for &radius in &[0.005f32, 0.02, 0.1] {
            for k in 0..7 {
                let aim = 0.2 * k as f32 - 0.6;
                let most = farthest(speed, radius, aim, true);
                // Never past the wall's middle (it is 1 cm thick, from x = 1).
                assert!(most < 1.005, "swept: {speed} m/s, r {radius}, aim {aim}: centre reached {most}");
                if farthest(speed, radius, aim, false) > 1.01 {
                    crossed_unswept += 1;
                }
            }
        }
    }
    println!("MEASURED unswept balls through the 1 cm wall: {crossed_unswept} of 105");
}

#[test]
fn a_swept_ball_bounces_off_a_wall_with_its_restitution() {
    for &(restitution, expect) in &[(1.0f32, -100.0f32), (0.0, 0.0)] {
        let mut world = World::new(&no_gravity());
        wall(&mut world, 1.0, 0.01);
        let mut def = default_body_def();
        def.type_ = BodyType::Dynamic;
        def.swept = true;
        def.linear_velocity = v3(100.0, 0.0, 0.0);
        let id = create_body(&mut world, &def);
        let mut shape = default_shape_def();
        shape.base_material.restitution = restitution;
        shape.base_material.friction = 0.0;
        create_sphere_shape(&mut world, id, &shape, &Sphere { center: VEC3_ZERO, radius: 0.02 });
        for _ in 0..30 {
            world.step(DT, SUB_STEPS);
        }
        let v = body_get_linear_velocity(&world, id).x;
        assert!((v - expect).abs() < 1.0, "restitution {restitution}: {v}");
        assert!(x_of(&world, id) < 1.0);
    }
}

#[test]
fn two_balls_head_on_keep_their_momentum_and_never_pass() {
    let mut world = World::new(&no_gravity());
    let a = ball(&mut world, pos(0.0, 0.0, 0.0), 0.02, v3(300.0, 0.0, 0.0), true);
    let b = ball(&mut world, pos(2.0, 0.0, 0.0), 0.02, v3(-300.0, 0.0, 0.0), false);
    for _ in 0..30 {
        world.step(DT, SUB_STEPS);
        assert!(x_of(&world, a) < x_of(&world, b), "passed through each other");
    }
    let (va, vb) = (body_get_linear_velocity(&world, a), body_get_linear_velocity(&world, b));
    assert!((va.x + vb.x).abs() < 0.01 * 300.0, "momentum {} + {}", va.x, vb.x);
}

#[test]
fn two_swept_balls_head_on_never_pass() {
    let mut world = World::new(&no_gravity());
    let a = ball(&mut world, pos(0.0, 0.0, 0.0), 0.005, v3(400.0, 0.0, 0.0), true);
    let b = ball(&mut world, pos(3.0, 0.0, 0.0), 0.005, v3(-400.0, 0.0, 0.0), true);
    for _ in 0..30 {
        world.step(DT, SUB_STEPS);
        assert!(x_of(&world, a) < x_of(&world, b), "passed through each other");
    }
}

/// Off centre the two may slide past each other, but only after the hit has turned them aside.
#[test]
fn two_swept_balls_off_centre_turn_each_other_aside() {
    let mut world = World::new(&no_gravity());
    let a = ball(&mut world, pos(0.0, 0.0, 0.0), 0.005, v3(400.0, 0.0, 0.0), true);
    let b = ball(&mut world, pos(3.0, 0.004, 0.0), 0.005, v3(-400.0, 0.0, 0.0), true);
    world.step(DT, SUB_STEPS);
    let (va, vb) = (body_get_linear_velocity(&world, a), body_get_linear_velocity(&world, b));
    assert!(va.y < -1.0 && vb.y > 1.0, "not turned aside: {va:?} {vb:?}");
    assert!((va.x + vb.x).abs() < 1.0 && (va.y + vb.y).abs() < 1.0, "momentum {va:?} {vb:?}");
}

#[test]
fn a_swept_ball_wakes_a_sleeping_box_and_moves_it() {
    let mut world = World::new(&default_world_def());
    // Ground.
    let mut def = default_body_def();
    def.position = pos(0.0, -0.5, 0.0);
    let ground = create_body(&mut world, &def);
    create_hull_shape(&mut world, ground, &default_shape_def(), &make_box_hull(20.0, 0.5, 20.0).base);
    // A box at rest, left to fall asleep.
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.position = pos(2.0, 0.25, 0.0);
    let block = create_body(&mut world, &def);
    create_hull_shape(&mut world, block, &default_shape_def(), &make_box_hull(0.25, 0.25, 0.25).base);
    for _ in 0..240 {
        world.step(DT, SUB_STEPS);
    }
    assert!(!body_is_awake(&world, block), "the box should be asleep");
    // A 5 cm ball of density 100 (52 g) into the 125 g box.
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.swept = true;
    def.position = pos(0.0, 0.25, 0.0);
    def.linear_velocity = v3(300.0, 0.0, 0.0);
    let bullet = create_body(&mut world, &def);
    let mut shape = default_shape_def();
    shape.density = 100.0;
    create_sphere_shape(&mut world, bullet, &shape, &Sphere { center: VEC3_ZERO, radius: 0.05 });
    let (mut moved, mut queries) = (false, 0);
    for _ in 0..20 {
        world.step(DT, SUB_STEPS);
        assert!(x_of(&world, bullet) < x_of(&world, block), "the ball passed into the box");
        moved |= body_get_linear_velocity(&world, block).x > 0.1;
        queries += world.swept_counters.iterations;
    }
    assert!(moved, "the hit never moved the box");
    // The sweep ran (a slow pair after the hit costs nothing, so the last step alone may spend no query).
    assert!(queries > 0);
}

#[test]
fn with_its_budget_spent_a_swept_ball_is_held_never_let_through() {
    let mut world = World::new(&no_gravity());
    wall(&mut world, 1.0, 0.01);
    let id = ball(&mut world, pos(0.0, 0.0, 0.0), 0.005, v3(400.0, 0.0, 0.0), true);
    world.swept_iteration_budget = 1;
    let mut holds = 0;
    for _ in 0..30 {
        world.step(DT, SUB_STEPS);
        holds += world.swept_counters.holds;
        assert!(x_of(&world, id) < 1.005);
    }
    assert!(holds > 0, "a budget of one query should run out");
}

/// Swept balls of each shape thrown into a loose pile, enough bodies for the parallel solve.
fn pile(world: &mut World) -> Vec<BodyId> {
    let mut def = default_body_def();
    def.position = pos(0.0, -0.5, 0.0);
    let ground = create_body(world, &def);
    create_hull_shape(world, ground, &default_shape_def(), &make_box_hull(20.0, 0.5, 20.0).base);
    let mut ids = Vec::new();
    for i in 0..80 {
        let mut def = default_body_def();
        def.type_ = BodyType::Dynamic;
        def.position = pos((i % 8) as f32 * 0.3, 0.2 + (i / 8) as f32 * 0.3, 0.0);
        let id = create_body(world, &def);
        create_hull_shape(world, id, &default_shape_def(), &make_box_hull(0.1, 0.1, 0.1).base);
        ids.push(id);
    }
    for k in 0..3 {
        let mut def = default_body_def();
        def.type_ = BodyType::Dynamic;
        def.swept = true;
        def.position = pos(-3.0, 0.5 + k as f32 * 0.6, 0.05 * k as f32);
        def.linear_velocity = v3(150.0 + 50.0 * k as f32, 0.0, 0.0);
        def.angular_velocity = v3(0.0, 0.0, 30.0);
        let id = create_body(world, &def);
        let shape = default_shape_def();
        match k {
            0 => create_sphere_shape(world, id, &shape, &Sphere { center: VEC3_ZERO, radius: 0.05 }),
            1 => create_capsule_shape(
                world,
                id,
                &shape,
                &Capsule { center1: v3(-0.05, 0.0, 0.0), center2: v3(0.05, 0.0, 0.0), radius: 0.03 },
            ),
            _ => create_hull_shape(world, id, &shape, &make_box_hull(0.04, 0.04, 0.04).base),
        };
        ids.push(id);
    }
    ids
}

#[test]
fn swept_hits_give_the_same_state_at_every_worker_count() {
    let mut hashes: Vec<Vec<u64>> = Vec::new();
    for &workers in &[1, 2, 4, 8] {
        let mut def = default_world_def();
        def.worker_count = workers;
        let mut world = World::new(&def);
        pile(&mut world);
        let mut run = Vec::new();
        for _ in 0..90 {
            world.step(DT, SUB_STEPS);
            run.push(hash_world_state(&world));
        }
        hashes.push(run);
    }
    for run in &hashes[1..] {
        assert_eq!(run, &hashes[0]);
    }
}

#[test]
fn a_restored_snapshot_replays_the_same_swept_hits() {
    let mut world = World::new(&default_world_def());
    pile(&mut world);
    for _ in 0..10 {
        world.step(DT, SUB_STEPS);
    }
    let mut copy = clone_world_via_snapshot(&world).expect("a snapshot");
    assert_eq!(copy.swept_bodies, world.swept_bodies, "the swept list is rebuilt from the flags");
    world_set_worker_count(&mut copy, 1);
    for _ in 0..60 {
        world.step(DT, SUB_STEPS);
        copy.step(DT, SUB_STEPS);
        assert_eq!(hash_world_state(&copy), hash_world_state(&world));
    }
}

#[test]
fn a_world_with_no_swept_body_runs_no_sweep() {
    let mut world = World::new(&default_world_def());
    let id = ball(&mut world, pos(0.0, 1.0, 0.0), 0.05, VEC3_ZERO, false);
    body_set_linear_velocity(&mut world, id, v3(1.0, 0.0, 0.0));
    for _ in 0..10 {
        world.step(DT, SUB_STEPS);
        assert_eq!(world.swept_counters, Default::default());
    }
}

/// A swept body that never comes near the others leaves them exactly as a world without it steps them, bit for bit:
/// the sweep touches only its candidates (the method's "bit-identical without bullets"; measured first on M1's
/// 850-ball pit, scratch/ccd/far1.log).
#[test]
fn a_far_swept_body_leaves_the_others_bit_identical() {
    let run = |with: bool| {
        let mut world = World::new(&default_world_def());
        let mut def = default_body_def();
        def.position = pos(0.0, -0.5, 0.0);
        let ground = create_body(&mut world, &def);
        create_hull_shape(&mut world, ground, &default_shape_def(), &make_box_hull(30.0, 0.5, 30.0).base);
        // A pile of twelve balls dropped onto the ground: contacts, jostling, islands.
        let pile: Vec<BodyId> = (0..12)
            .map(|k| {
                let at = pos(0.15 * (k % 4) as f32, 0.1 + 0.25 * (k / 4) as f32, 0.03 * (k % 3) as f32);
                ball(&mut world, at, 0.1, VEC3_ZERO, false)
            })
            .collect();
        if with {
            // Far off, fired further away.
            ball(&mut world, pos(20.0, 1.0, 0.0), 0.01, v3(30.0, 5.0, 0.0), true);
        }
        for _ in 0..120 {
            world.step(DT, SUB_STEPS);
        }
        pile.iter()
            .map(|&b| {
                let p = body_get_position(&world, b);
                let v = body_get_linear_velocity(&world, b);
                [p.x.to_bits(), p.y.to_bits(), p.z.to_bits(), v.x.to_bits() as u64, v.y.to_bits() as u64, v.z.to_bits() as u64]
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(run(true), run(false));
}

/// Three bullets fired into a pile of balls in a box stay well inside the budget, with no hold. The closing bound
/// along the contact normal is what keeps rolling and jostling contacts cheap: without it a hundred bullets in M1's
/// pit spent 262144 queries a step (scratch/ccd/cost-red-ccd-directional.log). Returns the most queries a step and
/// the holds.
fn bullets_into_a_pile() -> (i32, i32) {
    let mut world = World::new(&default_world_def());
    let mut def = default_body_def();
    def.position = pos(0.0, -0.5, 0.0);
    let floor = create_body(&mut world, &def);
    create_hull_shape(&mut world, floor, &default_shape_def(), &make_box_hull(2.0, 0.5, 2.0).base);
    for (x, z, hx, hz) in [(0.55, 0.0, 0.05, 0.6), (-0.55, 0.0, 0.05, 0.6), (0.0, 0.55, 0.6, 0.05), (0.0, -0.55, 0.6, 0.05)] {
        let mut def = default_body_def();
        def.position = pos(x, 0.3, z);
        let wall = create_body(&mut world, &def);
        create_hull_shape(&mut world, wall, &default_shape_def(), &make_box_hull(hx, 0.3, hz).base);
    }
    for k in 0..48 {
        let at = pos(0.13 * (k % 6) as f32 - 0.33, 0.07 + 0.13 * (k / 36) as f32, 0.13 * ((k / 6) % 6) as f32 - 0.33);
        ball(&mut world, at, 0.06, VEC3_ZERO, false);
    }
    for _ in 0..60 {
        world.step(DT, SUB_STEPS);
    }
    for (k, speed) in [(0, 60.0f32), (1, 120.0), (2, 30.0)] {
        let at = pos(-0.9, 0.5 + 0.1 * k as f32, 0.1 * k as f32 - 0.1);
        ball(&mut world, at, 0.01, v3(speed, -0.3 * speed, 0.0), true);
    }
    let (mut most, mut holds) = (0, 0);
    for _ in 0..120 {
        world.step(DT, SUB_STEPS);
        most = most.max(world.swept_counters.iterations);
        holds += world.swept_counters.holds;
    }
    (most, holds)
}

#[test]
fn bullets_into_a_pile_cost_few_queries_and_no_hold() {
    // Measured: at most 38 queries a step; 96 without the closing bound along the normal (scratch/ccd/pile-*.log).
    let (most, holds) = bullets_into_a_pile();
    assert!(most <= 64 && holds == 0, "{most} queries in a step, {holds} holds");
}

/// A bullet that starts inside something (spawned or teleported into it, or a crate edited in over it) isn't held
/// there: the contact solver pushes it out, a static box or a sleeping dynamic one (@design-reviewer's M1 on
/// d78fdfc0). Two starts: 3 cm inside the face (the cores overlap), and 20 cm inside (the cores' point clouds overlap,
/// M1's case). Returns, for each case, where the ball's centre ends and the holds over the last 30 frames.
fn bullets_started_inside_a_box() -> Vec<(f32, i32)> {
    [(false, 0.22f32), (true, 0.22), (false, 0.05), (true, 0.05)]
        .into_iter()
        .map(|(dynamic, at)| {
            let mut world = World::new(&no_gravity());
            let mut def = default_body_def();
            if dynamic {
                def.type_ = BodyType::Dynamic;
                def.is_awake = false;
            }
            let block = create_body(&mut world, &def);
            create_hull_shape(&mut world, block, &default_shape_def(), &make_box_hull(0.25, 0.25, 0.25).base);
            let id = ball(&mut world, pos(at, 0.0, 0.0), 0.05, VEC3_ZERO, true);
            let mut late = 0;
            for f in 0..60 {
                world.step(DT, SUB_STEPS);
                if f >= 30 {
                    late += world.swept_counters.holds;
                }
            }
            (x_of(&world, id) - x_of(&world, block), late)
        })
        .collect()
}

#[test]
fn a_bullet_started_inside_a_box_is_pushed_out_not_held() {
    for (k, (x, late)) in bullets_started_inside_a_box().into_iter().enumerate() {
        // Out past the face (0.25) by its radius, less the contact solver's slop.
        assert!(x > 0.25 + 0.05 - 0.01 && late == 0, "case {k}: centre {x} m from the box's, {late} late holds");
    }
}

/// A box bullet sliding and tumbling across a dynamic box floor (not a static plane) for a second, with no hold: the
/// rounded cores give a box-on-box graze room before the floor branch (@design-reviewer's Q1 on d78fdfc0). Returns
/// the holds and the Separates (counted as holds too) over the second.
fn a_box_bullet_across_a_box_floor() -> i32 {
    let mut world = World::new(&default_world_def());
    let mut def = default_body_def();
    def.position = pos(0.0, -0.5, 0.0);
    let ground = create_body(&mut world, &def);
    create_hull_shape(&mut world, ground, &default_shape_def(), &make_box_hull(20.0, 0.5, 20.0).base);
    // A heavy dynamic plank as the floor the bullet crosses.
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.position = pos(1.5, 0.05, 0.0);
    let plank = create_body(&mut world, &def);
    let mut shape = default_shape_def();
    shape.density = 2000.0;
    create_hull_shape(&mut world, plank, &shape, &make_box_hull(2.0, 0.05, 1.0).base);
    for _ in 0..30 {
        world.step(DT, SUB_STEPS);
    }
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.swept = true;
    def.allow_fast_rotation = true;
    def.position = pos(0.0, 0.2, 0.0);
    def.linear_velocity = v3(12.0, -2.0, 0.0);
    def.angular_velocity = v3(3.0, 0.0, -30.0);
    let id = create_body(&mut world, &def);
    create_hull_shape(&mut world, id, &default_shape_def(), &make_box_hull(0.04, 0.01, 0.02).base);
    let mut holds = 0;
    for _ in 0..60 {
        world.step(DT, SUB_STEPS);
        holds += world.swept_counters.holds;
        assert!(body_get_position(&world, id).y as f32 > 0.0, "the bullet sank through the plank");
    }
    holds
}

#[test]
fn a_box_bullet_tumbling_across_a_box_floor_is_never_held() {
    let holds = a_box_bullet_across_a_box_floor();
    assert!(holds == 0, "{holds} holds");
}

// ---- The ruling's cases (@coordinator-opus) ----

/// A dynamic box asleep in a world without gravity, its near face at `x`.
fn sleeping_box(world: &mut World, x: f32, half: f32, density: f32) -> BodyId {
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.position = pos(x + half, 0.0, 0.0);
    def.is_awake = false;
    let id = create_body(world, &def);
    let mut shape = default_shape_def();
    shape.density = density;
    shape.base_material.restitution = 1.0;
    shape.base_material.friction = 0.0;
    create_hull_shape(world, id, &shape, &make_box_hull(half, half, half).base);
    id
}

/// An elastic, frictionless swept ball.
fn elastic_ball(world: &mut World, at: Pos, radius: f32, density: f32, velocity: Vec3) -> BodyId {
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.position = at;
    def.linear_velocity = velocity;
    def.swept = true;
    let id = create_body(world, &def);
    let mut shape = default_shape_def();
    shape.density = density;
    shape.base_material.restitution = 1.0;
    shape.base_material.friction = 0.0;
    create_sphere_shape(world, id, &shape, &Sphere { center: VEC3_ZERO, radius });
    id
}

/// The box's velocity, the balls' momentum and the energy after one step of `balls` elastic hits on a sleeping box.
fn hits_on_a_sleeping_box(balls: usize) -> (f32, f32, f32, f32, f32) {
    let mut world = World::new(&no_gravity());
    let block = sleeping_box(&mut world, 1.0, 0.25, 1.0);
    let v = 60.0f32;
    let ids: Vec<BodyId> = (0..balls)
        .map(|k| elastic_ball(&mut world, pos(0.0, 0.1 - 0.2 * k as f32, 0.0), 0.05, 100.0, v3(v, 0.0, 0.0)))
        .collect();
    assert!(!body_is_awake(&world, block));
    let m = body_mass(&world, ids[0]);
    let m_box = body_mass(&world, block);
    let energy = |w: &World| {
        let mut e = 0.5 * m_box * length_squared(body_get_linear_velocity(w, block));
        for &id in &ids {
            e += 0.5 * m * length_squared(body_get_linear_velocity(w, id));
        }
        e
    };
    let before = energy(&world);
    world.step(DT, SUB_STEPS);
    assert!(body_is_awake(&world, block), "the hits woke the box");
    assert!(world.swept_counters.deferred >= balls as i32);
    let p: f32 = ids.iter().map(|&id| m * body_get_linear_velocity(&world, id).x).sum::<f32>()
        + m_box * body_get_linear_velocity(&world, block).x;
    (body_get_linear_velocity(&world, block).x, p, balls as f32 * m * v, before, energy(&world))
}

/// Two bullets hit one sleeping box in the same step: the second sees the box's pending velocity from the first, so
/// the box doesn't leave at about twice one hit's speed; momentum is kept and no energy is made (spin included).
#[test]
fn two_bullets_into_one_sleeping_box_see_its_pending_velocity() {
    let (one, ..) = hits_on_a_sleeping_box(1);
    let (two, p, p0, e0, e1) = hits_on_a_sleeping_box(2);
    assert!(one > 1.0 && two > one, "one hit {one}, two {two}");
    assert!(two < 1.9 * one, "a ~2v launch: two hits {two} vs one {one}");
    assert!((p - p0).abs() < 0.01 * p0, "momentum {p} vs {p0}");
    assert!(e1 <= 1.01 * e0, "energy made: {e0} -> {e1}");
}

/// A bullet a hundred times the sleeper's mass: it can't stop, so it waits at the sleeper for the rest of the step,
/// then the woken sleeper carries the impulse away; nothing passes through and momentum is kept.
#[test]
fn a_heavy_bullet_into_a_light_sleeper_keeps_momentum_and_never_passes() {
    let mut world = World::new(&no_gravity());
    let light = sleeping_box(&mut world, 1.0, 0.05, 1.0);
    let m_light = body_mass(&world, light);
    let radius = 0.05f32;
    let density = 100.0 * m_light / (4.0 / 3.0 * core::f32::consts::PI * radius * radius * radius);
    let heavy = elastic_ball(&mut world, pos(0.0, 0.0, 0.0), radius, density, v3(100.0, 0.0, 0.0));
    let m_heavy = body_mass(&world, heavy);
    assert!((m_heavy / m_light - 100.0).abs() < 1.0);
    let mut holds = 0;
    for _ in 0..20 {
        world.step(DT, SUB_STEPS);
        holds += world.swept_counters.holds;
        assert!(x_of(&world, heavy) < x_of(&world, light), "the heavy ball passed the light box");
    }
    assert!(holds > 0, "the heavy ball should have waited at the sleeper");
    let p = m_heavy * body_get_linear_velocity(&world, heavy).x + m_light * body_get_linear_velocity(&world, light).x;
    assert!((p - m_heavy * 100.0).abs() < 0.01 * m_heavy * 100.0, "momentum {p}");
}

/// A sleeping stack hit off centre, from a snapshot taken before the hit: the restored copy replays it exactly.
#[test]
fn an_off_centre_hit_on_a_sleeping_stack_replays_the_same_after_a_rollback() {
    let mut world = World::new(&default_world_def());
    let mut def = default_body_def();
    def.position = pos(0.0, -0.5, 0.0);
    let ground = create_body(&mut world, &def);
    create_hull_shape(&mut world, ground, &default_shape_def(), &make_box_hull(20.0, 0.5, 20.0).base);
    let mut stack = Vec::new();
    for k in 0..4 {
        let mut def = default_body_def();
        def.type_ = BodyType::Dynamic;
        def.position = pos(2.0, 0.25 + 0.5 * k as f32, 0.0);
        let id = create_body(&mut world, &def);
        create_hull_shape(&mut world, id, &default_shape_def(), &make_box_hull(0.25, 0.25, 0.25).base);
        stack.push(id);
    }
    for _ in 0..300 {
        world.step(DT, SUB_STEPS);
    }
    assert!(stack.iter().all(|&id| !body_is_awake(&world, id)), "the stack should be asleep");
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.swept = true;
    def.position = pos(0.0, 1.6, 0.2);
    def.linear_velocity = v3(200.0, 0.0, 0.0);
    let bullet = create_body(&mut world, &def);
    // The stack's boxes have the default density, 1000 kg/m^3 (125 kg each): a heavy bullet (1.34 kg) moves one.
    let mut shape = default_shape_def();
    shape.density = 5000.0;
    create_sphere_shape(&mut world, bullet, &shape, &Sphere { center: VEC3_ZERO, radius: 0.04 });
    let mut copy = clone_world_via_snapshot(&world).expect("a snapshot");
    for step in 0..90 {
        world.step(DT, SUB_STEPS);
        copy.step(DT, SUB_STEPS);
        if step == 0 {
            assert!(body_is_awake(&world, stack[3]), "the hit woke the top box");
            assert!(body_get_linear_velocity(&world, stack[3]).x > 0.5, "and pushed it");
        }
        assert_eq!(hash_world_state(&copy), hash_world_state(&world));
    }
}

/// An isolated off-centre pair, a ball into a spinning free box: the linear momentum is kept on every axis.
#[test]
fn an_isolated_off_centre_pair_keeps_its_momentum() {
    let mut world = World::new(&no_gravity());
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.position = pos(2.0, 0.1, -0.07);
    def.angular_velocity = v3(1.0, 2.0, 3.0);
    let block = create_body(&mut world, &def);
    create_hull_shape(&mut world, block, &default_shape_def(), &make_box_hull(0.2, 0.3, 0.25).base);
    let ball_id = ball(&mut world, pos(0.0, 0.0, 0.0), 0.03, v3(250.0, 3.0, -2.0), true);
    let momentum = |w: &World| {
        let (mb, mk) = (body_mass(w, ball_id), body_mass(w, block));
        let (vb, vk) = (body_get_linear_velocity(w, ball_id), body_get_linear_velocity(w, block));
        v3(mb * vb.x + mk * vk.x, mb * vb.y + mk * vk.y, mb * vb.z + mk * vk.z)
    };
    let before = momentum(&world);
    for _ in 0..10 {
        world.step(DT, SUB_STEPS);
    }
    let after = momentum(&world);
    let scale = before.x.abs();
    for (b, a) in [(before.x, after.x), (before.y, after.y), (before.z, after.z)] {
        assert!((a - b).abs() < 0.01 * scale, "momentum {before:?} -> {after:?}");
    }
    assert!(body_get_linear_velocity(&world, block).x > 0.1, "the box was hit");
}

/// Capsule and box bullets, tumbling end over end, never cross a thin static wall. Up to 150 m/s they aren't left stuck
/// against it either: from the tenth frame on no sweep holds them (traced 2026-11-25: a rod and a box deep against the
/// wall were held every sub-step while the contact solver tried to push them out). Known limit, not asserted: at 400
/// m/s and 200 rad/s the box takes 35 hits in a frame, ends spinning at about 1900 rad/s with its centre still
/// closing, and is held against the wall from then on.
#[test]
fn tumbling_capsule_and_box_bullets_never_cross_a_thin_wall() {
    for shape_kind in 0..2 {
        for &speed in &[50.0f32, 150.0, 400.0] {
            for &spin in &[0.0f32, 40.0, 200.0] {
                let mut world = World::new(&no_gravity());
                wall(&mut world, 1.0, 0.01);
                let mut def = default_body_def();
                def.type_ = BodyType::Dynamic;
                def.swept = true;
                def.allow_fast_rotation = true;
                def.linear_velocity = v3(speed, 0.0, 0.0);
                def.angular_velocity = v3(0.0, 0.0, spin);
                let id = create_body(&mut world, &def);
                let shape = default_shape_def();
                if shape_kind == 0 {
                    let c = Capsule { center1: v3(-0.06, 0.0, 0.0), center2: v3(0.06, 0.0, 0.0), radius: 0.01 };
                    create_capsule_shape(&mut world, id, &shape, &c);
                } else {
                    create_hull_shape(&mut world, id, &shape, &make_box_hull(0.06, 0.01, 0.03).base);
                }
                for f in 0..30 {
                    world.step(DT, SUB_STEPS);
                    let x = x_of(&world, id);
                    assert!(x < 1.005, "shape {shape_kind}, {speed} m/s, spin {spin}: centre at {x}");
                    let holds = world.swept_counters.holds;
                    let what = format!("shape {shape_kind}, {speed} m/s, spin {spin}");
                    assert!(f < 10 || speed > 150.0 || holds == 0, "{what}: frame {f}, {holds} holds");
                }
            }
        }
    }
}

/// A small spinning hull bullet slowed by its hit is the sweep's until the step ends (CCD part 2 E). Box3D makes
/// contacts once a step, so a pair that meets during one has no contact for the step's later sub-steps. A 2 cm
/// tetrahedron and a 2 cm cube spinning at 26 rad/s, fired at a 1 cm wall at 400 m/s: judged one sub-step at a time as
/// unable to close a slop, they drifted on through the wall over the step's last sub-steps (7 of them at 8 a step).
#[test]
fn a_small_spinning_hull_slowed_by_its_hit_never_drifts_through_a_thin_wall() {
    let a = 0.01;
    let tetra = [v3(a, a, a), v3(a, -a, -a), v3(-a, a, -a), v3(-a, -a, a)];
    let hulls = [crate::hull::create_hull(&tetra, 64).unwrap(), make_box_hull(a, a, a).base];
    for (k, hull) in hulls.iter().enumerate() {
        for (dt, sub_steps) in [(1.0 / 30.0, 8), (1.0 / 60.0, 4)] {
            for aim in [-0.3f32, -0.15, 0.0, 0.15] {
                let mut world = World::new(&no_gravity());
                wall(&mut world, 1.0, 0.01);
                let mut def = default_body_def();
                def.type_ = BodyType::Dynamic;
                def.swept = true;
                def.linear_velocity = v3(400.0 * aim.cos(), 400.0 * aim.sin(), 0.0);
                def.angular_velocity = v3(9.0, 20.0, -14.0);
                let id = create_body(&mut world, &def);
                let mut shape = default_shape_def();
                shape.density = 7800.0;
                create_hull_shape(&mut world, id, &shape, hull);
                let mut last = body_get_position(&world, id);
                for f in 0..15 {
                    world.step(dt, sub_steps);
                    let p = body_get_position(&world, id);
                    if (last.x < 1.005) != (p.x < 1.005) {
                        let s = (1.005 - last.x) / (p.x - last.x);
                        let (y, z) = (last.y + s * (p.y - last.y), last.z + s * (p.z - last.z));
                        assert!(
                            y.abs() > 0.98 || z.abs() > 0.98,
                            "hull {k}, {sub_steps} sub-steps, aim {aim}: through at frame {f}, from {last:?} to {p:?}, \
                             {:?}",
                            world.swept_counters
                        );
                    }
                    last = p;
                }
            }
        }
    }
}

/// A scene of bullets resting and sliding on a plane and on a stack, run with and without the flag.
fn resting_scene(swept: bool) -> (World, Vec<BodyId>) {
    let mut world = World::new(&default_world_def());
    let mut def = default_body_def();
    def.position = pos(0.0, -0.5, 0.0);
    let ground = create_body(&mut world, &def);
    create_hull_shape(&mut world, ground, &default_shape_def(), &make_box_hull(20.0, 0.5, 20.0).base);
    for k in 0..2 {
        let mut def = default_body_def();
        def.type_ = BodyType::Dynamic;
        def.position = pos(-2.0, 0.25 + 0.5 * k as f32, 0.0);
        let id = create_body(&mut world, &def);
        create_hull_shape(&mut world, id, &default_shape_def(), &make_box_hull(0.25, 0.25, 0.25).base);
    }
    let mut ids = Vec::new();
    let shapes: [(f32, f32, f32, Vec3); 4] = [
        (0.0, 0.1, 0.0, VEC3_ZERO),               // a box at rest on the plane
        (2.0, 0.05, 0.0, v3(5.0, 0.0, 0.0)),      // a capsule sliding on the plane
        (-2.0, 1.1, 0.0, VEC3_ZERO),              // a box resting on the stack
        (4.0, 0.1, 1.0, v3(0.0, 0.0, -3.0)),      // a box sliding on the plane
    ];
    for (i, &(x, y, z, v)) in shapes.iter().enumerate() {
        let mut def = default_body_def();
        def.type_ = BodyType::Dynamic;
        def.swept = swept;
        def.position = pos(x, y, z);
        def.linear_velocity = v;
        let id = create_body(&mut world, &def);
        if i == 1 {
            let c = Capsule { center1: v3(-0.1, 0.0, 0.0), center2: v3(0.1, 0.0, 0.0), radius: 0.05 };
            create_capsule_shape(&mut world, id, &default_shape_def(), &c);
        } else {
            create_hull_shape(&mut world, id, &default_shape_def(), &make_box_hull(0.1, 0.1, 0.1).base);
        }
        ids.push(id);
    }
    (world, ids)
}

/// Box and capsule bullets resting and sliding on the plane and on a stack: no sweep event and no hold, they fall
/// asleep, and they move exactly as unflagged bodies do.
#[test]
fn resting_and_sliding_bullets_raise_no_sweep_event_and_fall_asleep() {
    let (mut swept, ids) = resting_scene(true);
    let (mut plain, _) = resting_scene(false);
    for _ in 0..240 {
        swept.step(DT, SUB_STEPS);
        plain.step(DT, SUB_STEPS);
        let c = swept.swept_counters;
        assert_eq!((c.hits, c.holds, c.embedded, c.exhausted), (0, 0, 0, 0), "{c:?}");
        assert_eq!(hash_world_state(&swept), hash_world_state(&plain), "the flag changed a quiet scene");
    }
    assert!(ids.iter().all(|&id| !body_is_awake(&swept, id)), "the bullets should be asleep");
}

/// A swept ball crossing a fast-turning kinematic paddle at its pivot (1 m in a sub-step while the paddle turns
/// 11.25 deg, @astra-deliberator) is turned back, never through.
#[test]
fn a_swept_ball_crossing_a_turning_kinematic_paddle_at_its_pivot_is_turned_back() {
    let mut world = World::new(&no_gravity());
    let mut def = default_body_def();
    def.type_ = BodyType::Kinematic;
    def.position = pos(2.0, 0.0, 0.0);
    def.allow_fast_rotation = true;
    // 11.25 deg per 1/240 s.
    def.angular_velocity = v3(0.0, 0.196_349_54 * 240.0, 0.0);
    let paddle = create_body(&mut world, &def);
    create_hull_shape(&mut world, paddle, &default_shape_def(), &make_box_hull(0.005, 0.3, 0.3).base);
    let id = elastic_ball(&mut world, pos(0.0, 0.0, 0.0), 0.02, 1.0, v3(240.0, 0.0, 0.0));
    for _ in 0..3 {
        world.step(DT, SUB_STEPS);
    }
    assert!(body_get_linear_velocity(&world, id).x < 0.0, "not turned back: {:?}", body_get_linear_velocity(&world, id));
    assert!(x_of(&world, id) < 2.0);
}

/// A swept impact is reported among the step's contact hit events, like a contact's, when a shape asks for them: its
/// approach speed and normal, with a null contact id. Without the flag, none.
#[test]
fn a_swept_impact_is_a_hit_event_when_its_shapes_ask() {
    for flag in [true, false] {
        let mut world = World::new(&no_gravity());
        let mut def = default_body_def();
        def.position = pos(1.005, 0.0, 0.0);
        let wall_id = create_body(&mut world, &def);
        let mut shape = default_shape_def();
        shape.enable_hit_events = flag;
        create_hull_shape(&mut world, wall_id, &shape, &make_box_hull(0.005, 1.0, 1.0).base);
        let id = ball(&mut world, pos(0.0, 0.0, 0.0), 0.02, v3(100.0, 0.0, 0.0), true);
        world.step(DT, SUB_STEPS);
        let events: Vec<_> = crate::world::world_get_contact_events(&world).hit_events.to_vec();
        if !flag {
            assert!(events.is_empty(), "{events:?}");
            continue;
        }
        assert_eq!(events.len(), 1, "{events:?}");
        let e = events[0];
        assert_eq!(e.contact_id.index1, 0, "a sweep has no contact");
        assert!((e.approach_speed - 100.0).abs() < 1.0, "{e:?}");
        assert!(e.normal.x.abs() > 0.99, "{e:?}");
        assert!(x_of(&world, id) < 1.0);
    }
}

/// A static, frictionless, perfectly elastic thin box whose face, `half` long each way, lies on the plane through `at`
/// with unit normal `normal` (in the x-y plane): the box turned about z by the quaternion (0, 0, `sine`, `cosine`).
fn mirror(world: &mut World, at: Vec3, normal: Vec3, sine: f32, cosine: f32, half: f32) {
    let thick = 0.005;
    let mut def = default_body_def();
    def.position = pos(at.x - thick * normal.x, at.y - thick * normal.y, 0.0);
    def.rotation = crate::math_functions::Quat { v: v3(0.0, 0.0, sine), s: cosine };
    let id = create_body(world, &def);
    let mut shape = default_shape_def();
    shape.base_material.restitution = 1.0;
    shape.base_material.friction = 0.0;
    create_hull_shape(world, id, &shape, &make_box_hull(thick, half, 0.3).base);
}

/// One 1/240 s step (1.67 m): two 45 degree mirrors turn a 400 m/s bullet from +x to +y, then to -x, toward a static
/// ball beside its first path. Its third path lies inside the bounding box of the first two, which the searches
/// covered, but outside both paths, so only a search on that path finds the ball. The bullet must bounce off it, not
/// pass through. It spins (frictionless): each box grows by its piece's turn, the first box most, so the third path
/// lies inside that bounding box by about a millimetre on every side, not by rounding (in z the paths' boxes would
/// differ only by rounding).
#[test]
fn a_bullet_deflected_twice_in_a_sub_step_still_finds_what_its_third_path_meets() {
    let mut world = World::new(&no_gravity());
    let (r, s8, c8) = (0.01f32, 0.382_683_43f32, 0.923_879_5f32);
    let root_half = 0.707_106_77f32;
    // Mirror A, facing (-1, 1): its thin axis along (1, -1), a -45 degree turn.
    mirror(&mut world, v3(0.8, 0.0, 0.0), v3(-root_half, root_half, 0.0), -s8, c8, 0.3);
    // Mirror B above the first hit, facing (-1, -1): a +45 degree turn.
    let hit_x = 0.8 - r / root_half;
    mirror(&mut world, v3(hit_x, 0.4, 0.0), v3(-root_half, -root_half, 0.0), s8, c8, 0.3);
    // The ball on the third path, where B sends the bullet.
    let mut def = default_body_def();
    let ball_y = 0.4 - r / root_half;
    def.position = pos(0.5, ball_y, 0.0);
    let c_id = create_body(&mut world, &def);
    let mut shape = default_shape_def();
    shape.base_material.restitution = 1.0;
    shape.base_material.friction = 0.0;
    create_sphere_shape(&mut world, c_id, &shape, &Sphere { center: VEC3_ZERO, radius: 0.02 });

    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.swept = true;
    def.linear_velocity = v3(400.0, 0.0, 0.0);
    def.angular_velocity = v3(0.0, 0.0, 40.0);
    let id = create_body(&mut world, &def);
    create_sphere_shape(&mut world, id, &shape, &Sphere { center: VEC3_ZERO, radius: r });
    world.step(DT / SUB_STEPS as f32, 1);
    // Back off the ball (it meets it at about t = 0.87): on the mirrors' side of it, heading for B again.
    let p = body_get_position(&world, id);
    let v = body_get_linear_velocity(&world, id);
    assert!(
        p.x as f32 > 0.53 && v.x > 390.0,
        "the bullet passed through the ball: at ({}, {}) moving {v:?}, counters {:?}",
        p.x,
        p.y,
        world.swept_counters
    );
}

/// A bullet deflected after another body's reach grew is searched again within the larger reach, even when its new
/// path lies inside a box it searched before: that box's dynamic query reached only as far as the smaller reach.
/// One 1/240 s step (h): bullet S (120 m/s, 0.5 m a step) turns back at a wall at t = 0.5. A heavy bullet S2 knocks a
/// light unswept ball B (S's weight) to 240 m/s at t = 0.3, so the reach grows from 0.5 m to 0.7 m. B started out of
/// reach of S's first search and of its search at t = 0.3, but within the larger reach of S's path back, and meets S
/// at about t = 0.96. S must bounce off B, not pass it. S spins (frictionless), so its first box is wider than its
/// path back by the turn, about a millimetre on every side: inside it by more than rounding.
#[test]
fn a_bullet_deflected_after_the_reach_grew_finds_a_body_the_smaller_reach_missed() {
    let mut world = World::new(&no_gravity());
    let s = elastic_ball(&mut world, pos(0.0, 0.0, 0.0), 0.01, 1.0, v3(120.0, 0.0, 0.0));
    body_set_angular_velocity(&mut world, s, v3(0.0, 0.0, 40.0));
    wall(&mut world, 0.26, 0.1);
    let b_x = -0.655f32;
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.position = pos(b_x, 0.0, 0.0);
    let b = create_body(&mut world, &def);
    let mut shape = default_shape_def();
    shape.density = 1.0;
    shape.base_material.restitution = 1.0;
    shape.base_material.friction = 0.0;
    create_sphere_shape(&mut world, b, &shape, &Sphere { center: VEC3_ZERO, radius: 0.01 });
    // S2 closes the 0.15 m to B in 0.3 of the step.
    elastic_ball(&mut world, pos(b_x - 0.01 - 0.05 - 0.15, 0.0, 0.0), 0.05, 1000.0, v3(120.0, 0.0, 0.0));

    world.step(DT / SUB_STEPS as f32, 1);
    let (xs, xb) = (x_of(&world, s), x_of(&world, b));
    let vb = body_get_linear_velocity(&world, b);
    assert!(xs > xb, "S at {xs} passed B at {xb} (B moving {vb:?}), counters {:?}", world.swept_counters);
    // S and B weigh the same, so the elastic hit swaps their velocities.
    assert!(vb.x < 0.0, "B never met S: moving {vb:?}");
}

/// A swept ball C knocks an unswept ball n down from (`x`, 0.1) at about t = 0.33 and stops: all three balls weigh
/// the same, and C's 40 m/s goes to n. C starts 5 cm above n, beyond the contact solver's reach, so the sweep makes
/// that impact (a slop deep). n then crosses the line of a spinning bullet A at about t = 0.93. A sets off at
/// 120 m/s along +x from the origin. A's first search found n beside its path and turned it away: n was at rest,
/// 9 cm off A's line. Returns A and n.
fn knocked_into_a_bullet(world: &mut World, x: f32) -> (BodyId, BodyId) {
    deflection_lane(world, x, 0.0, 0.0)
}

fn deflection_lane(world: &mut World, x: f32, z: f32, deflector_height_offset: f32) -> (BodyId, BodyId) {
    let a = elastic_ball(world, pos(0.0, 0.0, z), 0.01, 1.0, v3(120.0, 0.0, 0.0));
    body_set_angular_velocity(world, a, v3(0.0, 0.0, 40.0));
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.position = pos(x, 0.1, z);
    let n = create_body(world, &def);
    let mut shape = default_shape_def();
    shape.density = 1.0;
    shape.base_material.restitution = 1.0;
    shape.base_material.friction = 0.0;
    create_sphere_shape(world, n, &shape, &Sphere { center: VEC3_ZERO, radius: 0.01 });
    elastic_ball(world, pos(x, 0.1 + 0.01 + 0.01 + 0.05 + deflector_height_offset, z),
        0.01, 1.0, v3(0.0, -40.0, 0.0));
    (a, n)
}

/// One 1/240 s step: a ball knocked into a bullet's path is met (at about t = 0.9, as A nears x = 0.465), though the
/// bullet's search turned it away and the bullet is never deflected before they meet. The ball's new piece brings
/// the pair back.
#[test]
fn a_ball_knocked_into_a_bullet_s_path_is_met() {
    let mut world = World::new(&no_gravity());
    let (a, n) = knocked_into_a_bullet(&mut world, 0.465);
    world.step(DT / SUB_STEPS as f32, 1);
    let (va, vn) = (body_get_linear_velocity(&world, a), body_get_linear_velocity(&world, n));
    // The ball comes down across the bullet's line as the bullet arrives: the hit turns the bullet downward.
    assert!(va.y < -10.0, "the bullet passed the ball: the bullet moving {va:?}, the ball {vn:?}");
}

#[test]
fn a_late_sweep_bridge_is_reported_in_its_own_frame() {
    fn scene(with_far_bullet: bool) -> ([f32; 2], [(f32, f32); 2]) {
        let mut world = World::new(&no_gravity());
        let (a, n) = knocked_into_a_bullet(&mut world, 0.465);
        if with_far_bullet {
            elastic_ball(&mut world, pos(30.0, 30.0, 0.0), 0.01, 1.0, v3(0.0, -40.0, 0.0));
        }
        world.canonical_contact_order = true;
        crate::coupling::enable_couplings(&mut world);
        let edge = (a.index1 - 1, n.index1 - 1);
        assert!(!crate::coupling::active_couplings(&world).contains(&edge));
        world.step(DT / SUB_STEPS as f32, 1);
        let reads = crate::coupling::take_sweep_reads(&mut world);
        assert!(reads.contains(&edge), "the deflected ball's bridge was absent from its frame");
        let velocities = [a, n].map(|id| {
            let v = body_get_linear_velocity(&world, id);
            (v.x, v.y)
        });
        assert!(velocities[0].1 < -10.0);
        ([x_of(&world, a), x_of(&world, n)], velocities)
    }
    assert_eq!(scene(true), scene(false));
}

#[test]
fn a_pending_sweep_hold_survives_an_unrelated_late_pair() {
    fn run(with_bridge: bool) -> (Pos, Vec3) {
        let mut world = World::new(&no_gravity());
        world.canonical_contact_order = true;
        world.swept_iteration_budget = 4;
        let mover = elastic_ball(&mut world, pos(0.0, 10.0, 0.0), 0.05, 1.0, v3(120.0, 0.0, 0.0));
        body_set_angular_velocity(&mut world, mover, v3(0.0, 0.0, 180.0));
        let mut obstacle = default_body_def();
        obstacle.position = pos(0.5942, 10.0, 0.0);
        let obstacle = create_body(&mut world, &obstacle);
        create_sphere_shape(&mut world, obstacle, &default_shape_def(), &Sphere { center: VEC3_ZERO, radius: 0.05 });
        let bridge = with_bridge.then(|| {
            // Raise the deflector so its own path ends short of A's. Only the deflected ball
            // enters A's path, and the earlier hit needs to prove just one pair.
            let (a, b) = deflection_lane(&mut world, 0.465, 0.0, 0.028);
            (a.index1 - 1, b.index1 - 1)
        });
        crate::coupling::enable_couplings(&mut world);

        // The spinning ball exhausts just short of the end. The other component admits a pair
        // after a hit near the middle of the step, before the spinning ball's hold is applied.
        world.step(DT / SUB_STEPS as f32, 1);
        assert_eq!(world.swept_counters.exhausted, 1);
        if let Some(edge) = bridge {
            let reads = crate::coupling::take_sweep_reads(&mut world);
            assert!(reads.contains(&edge), "missing bridge {edge:?} in {reads:?}: {:?}", world.swept_counters);
        }
        (body_get_position(&world, mover), body_get_linear_velocity(&world, mover))
    }

    let alone = run(false);
    assert!(alone.0.x > 0.49 && alone.0.x < 0.5, "expected a late hold, got {alone:?}");
    assert_eq!(run(true), alone, "the earlier deflection changed the other island's pending hold");
}

/// One 1/240 s step: a ball knocked toward a bullet's line is met on the bullet's way back from a wall (it turns at
/// about t = 0.51 and meets the ball at about t = 0.9, back near x = 0.045). When the ball was knocked, the paths
/// still didn't meet; the bullet's path back lies inside the box of its first search, so it isn't searched again.
/// Its new piece brings the pair back, because the ball's piece changed after the search turned it away.
#[test]
fn a_ball_knocked_toward_a_bullet_s_line_is_met_on_its_way_back() {
    let mut world = World::new(&no_gravity());
    let (a, n) = knocked_into_a_bullet(&mut world, 0.045);
    wall(&mut world, 0.26, 0.1);
    world.step(DT / SUB_STEPS as f32, 1);
    let (va, vn) = (body_get_linear_velocity(&world, a), body_get_linear_velocity(&world, n));
    assert!(va.y < -10.0, "the bullet passed the ball: the bullet moving {va:?}, the ball {vn:?}");
}

// CCD part 2 A: mesh triangles as partners.

/// A body of `type_` at `at`, turning at `spin` about z, with one frictionless, elastic mesh shape (front: counter-
/// clockwise). `identify_edges` gives the mesh its internal-edge flags.
fn mesh_body(
    world: &mut World,
    type_: BodyType,
    at: Pos,
    spin: f32,
    vertices: Vec<Vec3>,
    indices: Vec<i32>,
    identify_edges: bool,
) -> BodyId {
    let mesh = create_mesh(
        &MeshDef { vertices, stride: core::mem::size_of::<Vec3>(), indices, identify_edges, ..Default::default() },
        None,
    )
    .expect("a mesh");
    let mut def = default_body_def();
    def.type_ = type_;
    def.position = at;
    def.angular_velocity = v3(0.0, 0.0, spin);
    let id = create_body(world, &def);
    let mut shape = default_shape_def();
    shape.base_material.restitution = 1.0;
    shape.base_material.friction = 0.0;
    create_mesh_shape(world, id, &shape, &mesh, v3(1.0, 1.0, 1.0));
    id
}

/// A 1 m square of two triangles in the plane x = `x`, its front facing -x.
fn wall_facing_minus_x(x: f32) -> (Vec<Vec3>, Vec<i32>) {
    let v = vec![v3(x, -0.5, -0.5), v3(x, 0.5, -0.5), v3(x, 0.5, 0.5), v3(x, -0.5, 0.5)];
    (v, vec![0, 2, 1, 0, 3, 2])
}

/// A closed box mesh, half extents `h`, centred at `c`, its faces' fronts outward.
fn box_mesh(c: Vec3, h: Vec3) -> (Vec<Vec3>, Vec<i32>) {
    let mut v = Vec::new();
    for k in 0..8 {
        let sx = if k & 1 != 0 { 1.0 } else { -1.0 };
        let sy = if k & 2 != 0 { 1.0 } else { -1.0 };
        let sz = if k & 4 != 0 { 1.0 } else { -1.0 };
        v.push(v3(c.x + sx * h.x, c.y + sy * h.y, c.z + sz * h.z));
    }
    let i = vec![0, 2, 1, 1, 2, 3, 4, 5, 6, 5, 7, 6, 0, 1, 4, 1, 5, 4, 2, 6, 3, 3, 6, 7, 0, 4, 2, 2, 4, 6, 1, 3, 5, 3, 7, 5];
    (v, i)
}

/// A flat floor in the plane y = 0, its front up: `nx` by `nz` squares of `size`, two triangles each, from x = 0,
/// centred on z = 0.
fn triangulated_floor(nx: usize, nz: usize, size: f32) -> (Vec<Vec3>, Vec<i32>) {
    let mut v = Vec::new();
    for i in 0..=nx {
        for k in 0..=nz {
            v.push(v3(i as f32 * size, 0.0, k as f32 * size - 0.5 * nz as f32 * size));
        }
    }
    let at = |i: usize, k: usize| (i * (nz + 1) + k) as i32;
    let mut idx = Vec::new();
    for i in 0..nx {
        for k in 0..nz {
            // Counter-clockwise seen from above: +z before +x.
            idx.extend_from_slice(&[at(i, k), at(i, k + 1), at(i + 1, k), at(i + 1, k), at(i, k + 1), at(i + 1, k + 1)]);
        }
    }
    (v, idx)
}

/// A 400 m/s swept ball bounces off a static mesh wall one triangle thick, which faces it. Swept bodies skip Box3D's
/// own continuous pass, so without triangles as partners it would pass.
#[test]
fn a_swept_ball_bounces_off_a_one_triangle_thick_mesh_wall() {
    let mut world = World::new(&no_gravity());
    let (v, i) = wall_facing_minus_x(1.0);
    mesh_body(&mut world, BodyType::Static, pos(0.0, 0.0, 0.0), 0.0, v, i, false);
    let id = elastic_ball(&mut world, pos(0.0, 0.0, 0.0), 0.01, 1.0, v3(400.0, 0.0, 0.0));
    world.step(DT, SUB_STEPS);
    let (x, v) = (x_of(&world, id), body_get_linear_velocity(&world, id));
    assert!(x < 1.0 && v.x < -399.0, "the ball passed the wall: at x = {x}, moving {v:?}, {:?}", world.swept_counters);
}

/// Box3D's triangles are one-sided: a ball arriving from behind a mesh wall passes it, as through the contact
/// solver, and the sweep leaves those triangle pairs alone.
#[test]
fn a_swept_ball_passes_a_mesh_wall_from_behind() {
    let mut world = World::new(&no_gravity());
    let (v, i) = wall_facing_minus_x(1.0);
    mesh_body(&mut world, BodyType::Static, pos(0.0, 0.0, 0.0), 0.0, v, i, false);
    let id = elastic_ball(&mut world, pos(2.0, 0.0, 0.0), 0.01, 1.0, v3(-400.0, 0.0, 0.0));
    world.step(DT, SUB_STEPS);
    let (x, v) = (x_of(&world, id), body_get_linear_velocity(&world, id));
    assert!(x < 1.0 && v.x < -399.0, "the ball didn't pass from behind: at x = {x}, moving {v:?}");
    assert!(world.swept_counters.behind > 0, "{:?}", world.swept_counters);
}

/// The user's paddle case: a kinematic paddle, a closed box mesh 1 m long turning at 40 rad/s (32 m/s at the ball,
/// 13 cm a sub-step), meets a 1 cm swept ball at rest in its path and bats it away. Without triangles as partners
/// its leading face passes through the ball within a sub-step.
#[test]
fn a_kinematic_mesh_paddle_bats_a_ball_in_its_path() {
    let mut world = World::new(&no_gravity());
    let (v, i) = box_mesh(v3(0.6, 0.0, 0.0), v3(0.5, 0.05, 0.1));
    mesh_body(&mut world, BodyType::Kinematic, pos(0.0, 0.0, 0.0), 40.0, v, i, false);
    let id = elastic_ball(&mut world, pos(0.8, 0.3, 0.0), 0.01, 1.0, VEC3_ZERO);
    world.step(DT, SUB_STEPS);
    let v = body_get_linear_velocity(&world, id);
    assert!(length_squared(v) > 20.0 * 20.0, "the paddle passed the ball: it moves {v:?}, {:?}", world.swept_counters);
}

/// Three spinning bullets (a sphere, a capsule, a box) fired at 150 to 250 m/s low over a triangulated floor, among
/// resting boxes, past a turning mesh paddle, at a mesh wall, under gravity.
fn mesh_scene(world: &mut World) {
    let (v, i) = triangulated_floor(16, 8, 0.25);
    mesh_body(world, BodyType::Static, pos(0.0, 0.0, 0.0), 0.0, v, i, true);
    let (v, i) = wall_facing_minus_x(4.0);
    mesh_body(world, BodyType::Static, pos(0.0, 0.5, 0.0), 0.0, v, i, false);
    let (v, i) = box_mesh(v3(0.3, 0.0, 0.0), v3(0.25, 0.03, 0.1));
    mesh_body(world, BodyType::Kinematic, pos(2.0, 0.6, 0.0), 25.0, v, i, false);
    for k in 0..10 {
        let mut def = default_body_def();
        def.type_ = BodyType::Dynamic;
        def.position = pos(1.0 + 0.25 * k as f32, 0.1, 0.3 - 0.06 * k as f32);
        let id = create_body(world, &def);
        create_hull_shape(world, id, &default_shape_def(), &make_box_hull(0.1, 0.1, 0.1).base);
    }
    for k in 0..3 {
        let mut def = default_body_def();
        def.type_ = BodyType::Dynamic;
        def.swept = true;
        def.position = pos(0.2, 0.1 + 0.15 * k as f32, -0.2 + 0.2 * k as f32);
        def.linear_velocity = v3(150.0 + 50.0 * k as f32, -5.0, 0.0);
        def.angular_velocity = v3(0.0, 0.0, 30.0);
        let id = create_body(world, &def);
        let shape = default_shape_def();
        match k {
            0 => create_sphere_shape(world, id, &shape, &Sphere { center: VEC3_ZERO, radius: 0.05 }),
            1 => create_capsule_shape(
                world,
                id,
                &shape,
                &Capsule { center1: v3(-0.05, 0.0, 0.0), center2: v3(0.05, 0.0, 0.0), radius: 0.03 },
            ),
            _ => create_hull_shape(world, id, &shape, &make_box_hull(0.04, 0.04, 0.04).base),
        };
    }
}

/// [`mesh_scene`] gives the same state at 1, 2, 4 and 8 workers, and after a snapshot restore.
#[test]
fn mesh_hits_give_the_same_state_at_every_worker_count_and_after_a_snapshot() {
    let mut hashes: Vec<Vec<u64>> = Vec::new();
    for &workers in &[1, 2, 4, 8] {
        let mut def = default_world_def();
        def.worker_count = workers;
        let mut world = World::new(&def);
        mesh_scene(&mut world);
        let mut run = Vec::new();
        for _ in 0..60 {
            world.step(DT, SUB_STEPS);
            run.push(hash_world_state(&world));
        }
        hashes.push(run);
    }
    for run in &hashes[1..] {
        assert_eq!(run, &hashes[0]);
    }
    let mut world = World::new(&default_world_def());
    mesh_scene(&mut world);
    for _ in 0..10 {
        world.step(DT, SUB_STEPS);
    }
    let mut copy = clone_world_via_snapshot(&world).expect("a snapshot");
    world_set_worker_count(&mut copy, 1);
    for _ in 0..50 {
        world.step(DT, SUB_STEPS);
        copy.step(DT, SUB_STEPS);
        assert_eq!(hash_world_state(&copy), hash_world_state(&world));
    }
}

/// A swept ball and a swept box sliding at 50 m/s across a flat floor of 1000 triangles (edges identified), under
/// gravity, keep to the floor: the edges between its triangles don't bump them.
#[test]
fn bullets_sliding_across_a_triangulated_floor_keep_to_it() {
    let mut world = World::new(&default_world_def());
    let (v, i) = triangulated_floor(50, 10, 0.2);
    mesh_body(&mut world, BodyType::Static, pos(0.0, 0.0, 0.0), 0.0, v, i, true);
    let ball = elastic_ball(&mut world, pos(0.1, 0.01, -0.3), 0.01, 1.0, v3(50.0, 0.0, 0.0));
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.swept = true;
    def.position = pos(0.1, 0.02, 0.3);
    def.linear_velocity = v3(50.0, 0.0, 0.0);
    let cube = create_body(&mut world, &def);
    let mut shape = default_shape_def();
    shape.base_material.friction = 0.0;
    create_hull_shape(&mut world, cube, &shape, &make_box_hull(0.02, 0.02, 0.02).base);
    let mut worst = 0.0f32;
    for _ in 0..9 {
        world.step(DT, SUB_STEPS);
        for (id, rest) in [(ball, 0.01f32), (cube, 0.02f32)] {
            let (p, v) = (body_get_position(&world, id), body_get_linear_velocity(&world, id));
            worst = worst.max(v.y.abs());
            assert!((p.y as f32 - rest).abs() < 0.01, "left the floor: at {p:?} moving {v:?}, {:?}", world.swept_counters);
        }
    }
    eprintln!("RESULT floor slide: worst vertical speed {worst} m/s");
    assert!(worst < 0.5, "bumped: a vertical speed of {worst} m/s");
}

/// The costly case for triangle partners: a 1 cm bullet skimming a dense mesh floor (5000 triangles of 10 cm
/// squares) diagonally at 200 m/s, with no gravity, 2 mm above it and touching it. Every triangle under its path is a
/// candidate.
#[test]
fn a_bullet_skimming_a_dense_mesh_floor_costs_few_queries() {
    for height in [0.012f32, 0.01] {
        let mut world = World::new(&no_gravity());
        let (v, i) = triangulated_floor(50, 50, 0.1);
        mesh_body(&mut world, BodyType::Static, pos(0.0, 0.0, 0.0), 0.0, v, i, true);
        let id = elastic_ball(&mut world, pos(0.05, height, -2.45), 0.01, 1.0, v3(141.4, 0.0, 141.4));
        let (mut pairs, mut queries, mut culled, mut slow, mut most) = (0, 0, 0, 0, 0);
        for _ in 0..3 {
            world.step(DT, SUB_STEPS);
            let c = world.swept_counters;
            pairs += c.pairs;
            queries += c.iterations;
            culled += c.culled;
            slow += c.slow;
            most = most.max(c.iterations);
        }
        let p = body_get_position(&world, id);
        eprintln!(
            "RESULT skim at {height} m: pairs {pairs}, queries {queries} (most {most} a step), culled {culled}, slow {slow}, at {p:?}, {:?}",
            world.swept_counters
        );
        // Every candidate stays in front of its triangle's plane: proven apart without a query (611 queries in a step
        // without that test, at 2 mm).
        assert!(most <= 16, "{most} queries in a step skimming at {height} m");
        // Box3D's mesh contact rests a body a slop above a mesh (its rest offset): the bullet may rise to there.
        assert!(p.y as f32 > height - 2e-3 && (p.y as f32) < 0.01 + 2.0 * linear_slop(), "the bullet left its line: at {p:?}");
    }
}

/// CCD part 2 B: under an overload that lasts, the sweep's start rotates, so every body gets its turn. Twelve
/// bullets slide at 200 m/s, each on its own floor strip (0.5 mm in, frictionless, no gravity): every pair is swept
/// by the touching rule at a query or two a sub-step and never hits, and a budget of 8 covers only some of them.
/// Each sub-step's sweep starts just after the pair whose sweep ran out of budget, so every bullet moves; one that
/// always started at the first pair held the same bullets where they were.
#[test]
fn under_a_lasting_overload_every_bullet_gets_its_turn() {
    let mut world = World::new(&no_gravity());
    world.swept_iteration_budget = 8;
    let mut ids = Vec::new();
    for k in 0..12 {
        let z = 0.5 * k as f32;
        let mut def = default_body_def();
        def.position = pos(10.0, -0.05, z);
        let strip = create_body(&mut world, &def);
        create_hull_shape(&mut world, strip, &default_shape_def(), &make_box_hull(12.0, 0.05, 0.1).base);
        ids.push(elastic_ball(&mut world, pos(0.0, 0.0095, z), 0.01, 1.0, v3(200.0, 0.0, 0.0)));
    }
    let mut moved = vec![false; ids.len()];
    let mut exhausted = 0;
    for _ in 0..3 {
        let before: Vec<f32> = ids.iter().map(|&id| x_of(&world, id)).collect();
        world.step(DT, SUB_STEPS);
        exhausted += world.swept_counters.exhausted;
        for (k, &id) in ids.iter().enumerate() {
            // A held bullet stays exactly where it was.
            if x_of(&world, id) != before[k] {
                moved[k] = true;
            }
        }
    }
    eprintln!("RESULT overload: {exhausted} of 12 sub-steps ran out; moved {moved:?}");
    assert!(exhausted > 0, "the budget never ran out");
    assert!(moved.iter().all(|&m| m), "bullets held where they were throughout: {moved:?}");
}
