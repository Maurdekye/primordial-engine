//! World step and sleep tests from test_world.c.

use crate::body::{body_enable_sleep, body_is_sleep_enabled, create_body};
use crate::contact::contact_flags;
use crate::core::NULL_INDEX;
use crate::geometry::Sphere;
use crate::hull::{make_box_hull, make_cube_hull};
use crate::math_functions::{Pos, VEC3_ZERO};
use crate::shape::{create_hull_shape, create_sphere_shape};
use crate::solver_set::AWAKE_SET;
use crate::types::{default_body_def, default_shape_def, default_world_def, BodyType};
use crate::world::World;
/// (EmptyWorld)
#[test]
fn empty_world() {
    let mut world = World::new(&default_world_def());
    let time_step = 1.0 / 60.0;
    let sub_step_count = 1;

    for _ in 0..60 {
        world.step(time_step, sub_step_count);
    }

    assert_eq!(world.step_index, 60);
}

/// Create up to BODY_COUNT bodies then destroy them all while stepping.
/// (DestroyAllBodiesWorld)
#[test]
fn destroy_all_bodies_world() {
    const BODY_COUNT: usize = 10;

    let mut world = World::new(&default_world_def());

    let mut count = 0usize;
    let mut creating = true;
    let mut body_ids = [crate::id::NULL_BODY_ID; BODY_COUNT];

    let mut body_def = default_body_def();
    body_def.type_ = BodyType::Dynamic;
    let cube = make_cube_hull(0.5);

    for _ in 0..(2 * BODY_COUNT + 10) {
        if creating {
            if count < BODY_COUNT {
                body_ids[count] = create_body(&mut world, &body_def);
                let shape_def = default_shape_def();
                create_hull_shape(&mut world, body_ids[count], &shape_def, &cube.base);
                count += 1;
            } else {
                creating = false;
            }
        } else if count > 0 {
            crate::body::destroy_body(&mut world, body_ids[count - 1]);
            body_ids[count - 1] = crate::id::NULL_BODY_ID;
            count -= 1;
        }

        world.step(1.0 / 60.0, 3);
    }

    let counters = crate::world::world_get_counters(&world);
    assert_eq!(counters.body_count, 0);
}

/// Collide pass promotes an overlapping non-touching contact into the graph.
#[test]
fn step_collide_marks_overlapping_contact_touching() {
    let mut world = World::new(&default_world_def());

    let mut ground_def = default_body_def();
    ground_def.type_ = BodyType::Static;
    let ground = create_body(&mut world, &ground_def);

    let mut ball_def = default_body_def();
    ball_def.type_ = BodyType::Dynamic;
    ball_def.position = Pos {
        x: 0.0 as _,
        y: 0.5 as _,
        z: 0.0 as _,
    };
    let ball = create_body(&mut world, &ball_def);

    let shape_def = default_shape_def();
    let box_hull = make_box_hull(5.0, 0.5, 5.0);
    create_hull_shape(&mut world, ground, &shape_def, &box_hull.base);

    let mut ball_shape = default_shape_def();
    ball_shape.density = 1.0;
    let sphere = Sphere {
        center: VEC3_ZERO,
        radius: 0.5,
    };
    create_sphere_shape(&mut world, ball, &ball_shape, &sphere);

    world.step(1.0 / 60.0, 1);

    assert_eq!(
        world.solver_sets[AWAKE_SET as usize].contact_indices.len(),
        0
    );
    let mut found_touching = false;
    for contact in &world.contacts {
        if contact.contact_id == NULL_INDEX {
            continue;
        }
        if (contact.flags & contact_flags::TOUCHING) != 0 {
            found_touching = true;
            assert_ne!(contact.color_index, NULL_INDEX);
            assert_ne!(contact.island_id, NULL_INDEX);
            assert!(!contact.manifolds.is_empty());
        }
    }
    assert!(found_touching);
}

/// A settled body falls asleep: its island moves to a sleeping solver set,
/// touching contacts leave the constraint graph, and the move event reports
/// fell_asleep. (b3TrySleepIsland via the sleep pass in b3Solve)
#[test]
fn body_falls_asleep_after_settling() {
    use crate::body::is_body_awake;
    use crate::solver_set::FIRST_SLEEPING_SET;

    let mut world = World::new(&default_world_def());

    let mut ground_def = default_body_def();
    ground_def.type_ = BodyType::Static;
    let ground = create_body(&mut world, &ground_def);
    let ground_hull = make_box_hull(5.0, 0.5, 5.0);
    create_hull_shape(&mut world, ground, &default_shape_def(), &ground_hull.base);

    let mut box_def = default_body_def();
    box_def.type_ = BodyType::Dynamic;
    box_def.position = Pos {
        x: 0.0 as _,
        y: 1.05 as _,
        z: 0.0 as _,
    };
    let box_id = create_body(&mut world, &box_def);
    let cube = make_cube_hull(0.5);
    let mut cube_shape = default_shape_def();
    cube_shape.density = 1.0;
    create_hull_shape(&mut world, box_id, &cube_shape, &cube.base);

    let box_index = crate::body::get_body_full_id(&world, box_id);

    let mut sleep_step = NULL_INDEX;
    for step in 0..300 {
        world.step(1.0 / 60.0, 4);
        if !is_body_awake(&world, box_index) {
            sleep_step = step;
            break;
        }
    }

    assert!(sleep_step != NULL_INDEX, "body never fell asleep");

    // The island moved to a sleeping solver set.
    let set_index = world.bodies[box_index as usize].set_index;
    assert!(set_index >= FIRST_SLEEPING_SET);
    assert_eq!(world.solver_sets[AWAKE_SET as usize].body_sims.len(), 0);
    assert_eq!(world.solver_sets[AWAKE_SET as usize].island_sims.len(), 0);

    // Touching contacts moved out of the constraint graph into the sleeping set.
    let sleep_set = &world.solver_sets[set_index as usize];
    assert!(!sleep_set.contact_indices.is_empty());
    for &contact_id in &sleep_set.contact_indices {
        let contact = &world.contacts[contact_id as usize];
        assert_eq!(contact.set_index, set_index);
        assert_eq!(contact.color_index, NULL_INDEX);
        assert!((contact.flags & contact_flags::TOUCHING) != 0);
    }
    for color in &world.constraint_graph.colors {
        assert!(color.convex_contacts.is_empty());
        assert!(color.contacts.is_empty());
    }

    // The sleep step reported the fell_asleep move event.
    assert!(world.body_move_events.iter().any(|e| e.fell_asleep));
}

/// A new touching contact wakes a sleeping island; the woken contacts return
/// to the constraint graph and the island can fall back asleep afterwards.
/// (b3WakeSolverSet via b3LinkContact)
#[test]
fn sleeping_body_wakes_on_new_touching_contact() {
    use crate::body::is_body_awake;

    let mut world = World::new(&default_world_def());

    let mut ground_def = default_body_def();
    ground_def.type_ = BodyType::Static;
    let ground = create_body(&mut world, &ground_def);
    let ground_hull = make_box_hull(5.0, 0.5, 5.0);
    create_hull_shape(&mut world, ground, &default_shape_def(), &ground_hull.base);

    let mut box_def = default_body_def();
    box_def.type_ = BodyType::Dynamic;
    box_def.position = Pos {
        x: 0.0 as _,
        y: 1.05 as _,
        z: 0.0 as _,
    };
    let first_id = create_body(&mut world, &box_def);
    let cube = make_cube_hull(0.5);
    let mut cube_shape = default_shape_def();
    cube_shape.density = 1.0;
    create_hull_shape(&mut world, first_id, &cube_shape, &cube.base);

    let first_index = crate::body::get_body_full_id(&world, first_id);

    let mut asleep = false;
    for _ in 0..300 {
        world.step(1.0 / 60.0, 4);
        if !is_body_awake(&world, first_index) {
            asleep = true;
            break;
        }
    }
    assert!(asleep, "first body never fell asleep");

    // Drop a second box onto the sleeping one.
    box_def.position = Pos {
        x: 0.0 as _,
        y: 3.0 as _,
        z: 0.0 as _,
    };
    let second_id = create_body(&mut world, &box_def);
    create_hull_shape(&mut world, second_id, &cube_shape, &cube.base);
    let second_index = crate::body::get_body_full_id(&world, second_id);

    let mut woke = false;
    for _ in 0..300 {
        world.step(1.0 / 60.0, 4);
        if is_body_awake(&world, first_index) {
            woke = true;
            break;
        }
    }
    assert!(woke, "sleeping body never woke from the new contact");

    // Both boxes settle back to sleep in the same island.
    let mut both_asleep = false;
    for _ in 0..600 {
        world.step(1.0 / 60.0, 4);
        if !is_body_awake(&world, first_index) && !is_body_awake(&world, second_index) {
            both_asleep = true;
            break;
        }
    }
    assert!(both_asleep, "stack never settled back to sleep");
    assert_eq!(
        world.bodies[first_index as usize].set_index,
        world.bodies[second_index as usize].set_index
    );
}

/// Destroying the middle body of a three-cube row leaves one island with a
/// pending split; the split pass separates the survivors so both can sleep
/// in their own solver sets. (b3SplitIsland via b3SplitIslandTask)
#[test]
fn island_splits_after_constraint_removal_and_sleeps() {
    use crate::body::{destroy_body, is_body_awake};

    let mut world = World::new(&default_world_def());

    let mut ground_def = default_body_def();
    ground_def.type_ = BodyType::Static;
    let ground = create_body(&mut world, &ground_def);
    let ground_hull = make_box_hull(10.0, 0.5, 10.0);
    create_hull_shape(&mut world, ground, &default_shape_def(), &ground_hull.base);

    // Three cubes in a row, overlapping slightly so neighbors touch.
    let cube = make_cube_hull(0.5);
    let mut cube_shape = default_shape_def();
    cube_shape.density = 1.0;

    let mut ids = Vec::new();
    let mut indices = Vec::new();
    for i in 0..3 {
        let mut box_def = default_body_def();
        box_def.type_ = BodyType::Dynamic;
        box_def.position = Pos {
            x: (i as f32 * 0.98) as _,
            y: 1.05 as _,
            z: 0.0 as _,
        };
        let id = create_body(&mut world, &box_def);
        create_hull_shape(&mut world, id, &cube_shape, &cube.base);
        ids.push(id);
        indices.push(crate::body::get_body_full_id(&world, id));
    }

    // Let contacts form so all three cubes join one island.
    world.step(1.0 / 60.0, 4);
    let island_a = world.bodies[indices[0] as usize].island_id;
    assert_ne!(island_a, NULL_INDEX);
    assert_eq!(island_a, world.bodies[indices[1] as usize].island_id);
    assert_eq!(island_a, world.bodies[indices[2] as usize].island_id);

    // Destroy the middle cube: its contacts unlink, marking the island for a split.
    destroy_body(&mut world, ids[1]);
    assert!(world.islands[island_a as usize].constraint_remove_count > 0);

    // Without the split the island could never sleep (pending split + two
    // bodies). Both survivors sleeping in different sets proves the split ran.
    let mut both_asleep = false;
    for _ in 0..600 {
        world.step(1.0 / 60.0, 4);
        if !is_body_awake(&world, indices[0]) && !is_body_awake(&world, indices[2]) {
            both_asleep = true;
            break;
        }
    }
    assert!(both_asleep, "survivors never fell asleep after the split");
    assert_ne!(
        world.bodies[indices[0] as usize].island_id,
        world.bodies[indices[2] as usize].island_id
    );
    assert_ne!(
        world.bodies[indices[0] as usize].set_index,
        world.bodies[indices[2] as usize].set_index
    );
}

/// Sleep disabled keeps a settled body awake. (world.enable_sleep == false)
#[test]
fn sleep_disabled_keeps_body_awake() {
    use crate::body::is_body_awake;

    let mut world_def = default_world_def();
    world_def.enable_sleep = false;
    let mut world = World::new(&world_def);

    let mut ground_def = default_body_def();
    ground_def.type_ = BodyType::Static;
    let ground = create_body(&mut world, &ground_def);
    let ground_hull = make_box_hull(5.0, 0.5, 5.0);
    create_hull_shape(&mut world, ground, &default_shape_def(), &ground_hull.base);

    let mut box_def = default_body_def();
    box_def.type_ = BodyType::Dynamic;
    box_def.position = Pos {
        x: 0.0 as _,
        y: 1.05 as _,
        z: 0.0 as _,
    };
    let box_id = create_body(&mut world, &box_def);
    let cube = make_cube_hull(0.5);
    let mut cube_shape = default_shape_def();
    cube_shape.density = 1.0;
    create_hull_shape(&mut world, box_id, &cube_shape, &cube.base);

    let box_index = crate::body::get_body_full_id(&world, box_id);

    for _ in 0..120 {
        world.step(1.0 / 60.0, 4);
        assert!(is_body_awake(&world, box_index));
    }
}

/// (EnableSleepFlagSyncTest) — EnableSleep must sync bodySim/bodyState flags.
#[test]
fn enable_sleep_flag_sync() {
    let mut world = World::new(&default_world_def());

    let mut body_def = default_body_def();
    body_def.type_ = BodyType::Dynamic;
    body_def.enable_sleep = false;
    let body_id = create_body(&mut world, &body_def);

    assert!(!body_is_sleep_enabled(&world, body_id));

    body_enable_sleep(&mut world, body_id, true);
    assert!(body_is_sleep_enabled(&world, body_id));

    // Would trip validate_solver_sets if bodySim/bodyState flags were stale.
    world.step(1.0 / 60.0, 4);
}

/// (EnableSleepNoopUnlockTest) — no-op EnableSleep must not leak world->locked.
#[test]
fn enable_sleep_noop_unlock() {
    let mut world = World::new(&default_world_def());

    let mut body_def = default_body_def();
    body_def.type_ = BodyType::Dynamic;
    body_def.enable_sleep = true;
    let body_id = create_body(&mut world, &body_def);

    // No-op: enableSleep is already true. Must not leak the world lock.
    body_enable_sleep(&mut world, body_id, true);

    // Would fail if the lock had leaked (world.locked stays true).
    body_enable_sleep(&mut world, body_id, false);
    assert!(!body_is_sleep_enabled(&world, body_id));
    assert!(!world.locked);
}

/// Under the canonical rules (re-solve step 4), an island owing a split splits once ANY of its bodies has rested for
/// `TIME_TO_SLEEP`, as upstream's split candidate does, so its resting part sleeps while another part keeps moving.
/// The rule was "every body rested", and a pile that touched once stayed one awake group while any member moved
/// (the 12-21 two-player test, points 4, 5 and 13).
#[test]
fn canonical_an_island_splits_off_its_resting_part_while_another_part_keeps_moving() {
    use crate::body::{body_set_linear_velocity, is_body_awake};
    use crate::math_functions::Vec3;

    let mut world = World::new(&default_world_def());
    world.canonical_contact_order = true;

    let mut ground_def = default_body_def();
    ground_def.type_ = BodyType::Static;
    ground_def.position = Pos { x: 0.0 as _, y: -0.5 as _, z: 0.0 as _ };
    let ground = create_body(&mut world, &ground_def);
    let gs = create_hull_shape(&mut world, ground, &default_shape_def(), &make_box_hull(200.0, 0.5, 200.0).base);
    world.shapes[(gs.index1 - 1) as usize].canonical_key = (1, 1);

    // Two cubes side by side, overlapping slightly so they touch and share an island.
    let cube = make_cube_hull(0.5);
    let mut cube_shape = default_shape_def();
    cube_shape.density = 1.0;
    let mut ids = Vec::new();
    let mut indices = Vec::new();
    for (i, x) in [0.0f32, 0.98].into_iter().enumerate() {
        let mut def = default_body_def();
        def.type_ = BodyType::Dynamic;
        def.position = Pos { x: x as _, y: 0.5 as _, z: 0.0 as _ };
        let id = create_body(&mut world, &def);
        let s = create_hull_shape(&mut world, id, &cube_shape, &cube.base);
        world.shapes[(s.index1 - 1) as usize].canonical_key = (2 + i as u128, 1);
        ids.push(id);
        indices.push(crate::body::get_body_full_id(&world, id));
    }
    world.step(1.0 / 60.0, 4);
    let island = world.bodies[indices[0] as usize].island_id;
    assert_ne!(island, NULL_INDEX);
    assert_eq!(island, world.bodies[indices[1] as usize].island_id, "the touching cubes share an island");

    // The second cube slides away and never stops: the contact ends (a split is owed) and the island keeps a mover.
    let (mut split, mut rested_asleep) = (false, false);
    for _ in 0..240 {
        body_set_linear_velocity(&mut world, ids[1], Vec3 { x: 2.0, y: 0.0, z: 0.0 });
        world.step(1.0 / 60.0, 4);
        split |= world.bodies[indices[0] as usize].island_id != world.bodies[indices[1] as usize].island_id;
        if !is_body_awake(&world, indices[0]) {
            rested_asleep = true;
            break;
        }
    }
    assert!(split, "the island never split while one of its bodies kept moving");
    assert!(rested_asleep, "the resting cube never fell asleep while the other kept moving");
    assert!(is_body_awake(&world, indices[1]), "the moving cube is awake");
}

/// Under the canonical rules a contact's colour is content, so destroying a fixed body that two sleeping cubes touch
/// may not let the order of its contact list choose their colours: all its contacts (and joints) go before anything
/// wakes. Waking at the first one gave the other cube's contact with the wall the first static colour, and its contact
/// with the ground the second.
#[test]
fn canonical_a_destroyed_wall_s_contacts_are_gone_before_what_it_touched_wakes() {
    use crate::body::{destroy_body, is_body_awake};
    use crate::constraint_graph::OVERFLOW_INDEX;
    use crate::joint::create_spherical_joint;
    use crate::math_functions::Vec3;
    use crate::types::default_spherical_joint_def;

    let at = |x: f32, y: f32, z: f32| Pos { x: x as _, y: y as _, z: z as _ };
    // The wall's key comes first, so its contacts would be coloured before the ground's.
    let add = |world: &mut World, type_: BodyType, p: Pos, half: [f32; 3], key: u128| {
        let mut def = default_body_def();
        def.type_ = type_;
        def.position = p;
        let id = create_body(world, &def);
        let s = create_hull_shape(world, id, &default_shape_def(), &make_box_hull(half[0], half[1], half[2]).base);
        world.shapes[(s.index1 - 1) as usize].canonical_key = (key, 1);
        (id, s.index1 - 1)
    };
    // Whether the contact between two shapes touches, and its colour.
    let between = |world: &World, a: i32, b: i32| {
        let c = world.contacts.iter().find(|c| {
            c.contact_id != NULL_INDEX && [(a, b), (b, a)].contains(&(c.shape_id_a, c.shape_id_b))
        });
        c.map(|c| ((c.flags & contact_flags::TOUCHING) != 0, c.color_index))
    };
    for joined in [false, true] {
        let mut world = World::new(&default_world_def());
        world.canonical_contact_order = true;
        let (_, ground) = add(&mut world, BodyType::Static, at(0.0, -0.5, 0.0), [20.0, 0.5, 20.0], 9);
        let (wall_id, wall) = add(&mut world, BodyType::Static, at(0.5, 0.5, 0.6), [1.2, 0.4, 0.1], 1);
        let cubes = [(0.0, 2), (1.0, 3)]
            .map(|(x, key)| add(&mut world, BodyType::Dynamic, at(x, 0.5, 0.0), [0.5; 3], key));
        if joined {
            let mut def = default_spherical_joint_def();
            def.base.body_id_a = wall_id;
            def.base.body_id_b = cubes[0].0;
            def.base.local_frame_a.p = Vec3::new(-0.5, 0.0, -0.1);
            def.base.local_frame_b.p = Vec3::new(0.0, 0.0, 0.5);
            def.base.collide_connected = true;
            let j = create_spherical_joint(&mut world, &def);
            world.joints[(j.index1 - 1) as usize].canonical_key = 1;
        }
        let indices = cubes.map(|(id, _)| crate::body::get_body_full_id(&world, id));
        for _ in 0..600 {
            world.step(1.0 / 60.0, 4);
            if indices.iter().all(|&b| !is_body_awake(&world, b)) {
                break;
            }
        }
        assert!(indices.iter().all(|&b| !is_body_awake(&world, b)), "the cubes sleep (joined {joined})");
        for (_, cube) in cubes {
            for other in [wall, ground] {
                assert_eq!(between(&world, cube, other), Some((true, NULL_INDEX)), "touching, asleep (joined {joined})");
            }
        }

        destroy_body(&mut world, wall_id);
        assert!(indices.iter().all(|&b| is_body_awake(&world, b)), "the cubes woke (joined {joined})");
        for (_, cube) in cubes {
            let first = Some((true, OVERFLOW_INDEX - 1));
            assert_eq!(between(&world, cube, ground), first, "the first static colour is the ground's (joined {joined})");
        }
    }
}
