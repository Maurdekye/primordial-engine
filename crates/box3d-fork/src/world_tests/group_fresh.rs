//! Re-solve step 4, L3: a group saved out of one world and inserted into a fresh one (a scratch world that holds only
//! its static bodies) comes back with its bodies' and shapes' names, its shapes in their list order, and the saved
//! world's `step_index`, and steps on bit for bit as in the world it came from.

use crate::body::create_body;
use crate::group::{insert_group_into_fresh, save_group};
use crate::hull::{make_box_hull, make_offset_box_hull};
use crate::math_functions::{Pos, Vec3};
use crate::shape::create_hull_shape;
use crate::types::{default_body_def, default_shape_def, default_world_def, BodyType};
use crate::world::World;

fn pos(x: f32, y: f32, z: f32) -> Pos {
    Pos { x: x as _, y: y as _, z: z as _ }
}

/// A world under the canonical rules with a ground box (the static body, id 0), keyed by the test.
fn ground_world() -> World {
    let mut world = World::new(&default_world_def());
    world.canonical_contact_order = true;
    let mut body_def = default_body_def();
    body_def.position = pos(0.0, -1.0, 0.0);
    let ground = create_body(&mut world, &body_def);
    let s = create_hull_shape(&mut world, ground, &default_shape_def(), &make_box_hull(20.0, 1.0, 20.0).base);
    world.shapes[(s.index1 - 1) as usize].canonical_key = (1, 1);
    world
}

/// The names of a body's shapes, in its shape list's order.
fn shape_names(world: &World, body: i32) -> Vec<String> {
    let mut names = Vec::new();
    let mut s = world.bodies[body as usize].head_shape_id;
    while s != -1 {
        names.push(world.names.find_name_with_default(world.shapes[s as usize].name_id, "").to_string());
        s = world.shapes[s as usize].next_shape_id;
    }
    names
}

/// Each moving body's sim, by its exact bits (Debug prints floats round-trip exactly).
fn sims(world: &World, bodies: &[i32]) -> Vec<String> {
    bodies
        .iter()
        .map(|&b| {
            let body = &world.bodies[b as usize];
            format!("{:?}", world.solver_sets[body.set_index as usize].body_sims[body.local_index as usize])
        })
        .collect()
}

#[test]
fn a_group_inserted_into_a_fresh_world_keeps_its_names_its_shape_order_and_the_step_index() {
    let mut saved = ground_world();
    let mut body_def = default_body_def();
    body_def.type_ = BodyType::Dynamic;
    body_def.position = pos(0.0, 0.6, 0.0);
    body_def.name = "dumbbell".to_string();
    let b = create_body(&mut saved, &body_def);
    let mut key = 2u128;
    for (name, x) in [("left", -0.6f32), ("right", 0.6)] {
        let mut shape_def = default_shape_def();
        shape_def.name = name.to_string();
        let hull = make_offset_box_hull(0.25, 0.25, 0.25, Vec3::new(x, 0.0, 0.0));
        let s = create_hull_shape(&mut saved, b, &shape_def, &hull.base);
        saved.shapes[(s.index1 - 1) as usize].canonical_key = (key, 1);
        key += 1;
    }
    for _ in 0..37 {
        saved.step(1.0 / 60.0, 4);
    }
    let member = b.index1 - 1;
    let ground = 0;
    let image = save_group(&saved, &[member], &[ground]).unwrap();
    assert_eq!(image.step_index, 37);

    let mut fresh = ground_world();
    assert_eq!(fresh.step_index, 0);
    let (ids, _) = insert_group_into_fresh(&mut fresh, &image, &[ground]);
    assert_eq!(fresh.step_index, saved.step_index, "a fresh world takes the saved step_index");
    assert_eq!(fresh.end_event_array_index, saved.end_event_array_index, "and the end-event index, by its parity");
    let names = |w: &World, b: i32| w.names.find_name_with_default(w.bodies[b as usize].name_id, "").to_string();
    assert_eq!(names(&fresh, ids[0]), "dumbbell", "the body's name came along");
    assert_eq!(shape_names(&fresh, ids[0]), shape_names(&saved, member), "the shapes, named, in the same order");
    assert_eq!(shape_names(&saved, member).len(), 2);

    assert_eq!(sims(&fresh, &ids), sims(&saved, &[member]), "the group as saved");
    for frame in 0..120 {
        saved.step(1.0 / 60.0, 4);
        fresh.step(1.0 / 60.0, 4);
        assert_eq!(sims(&fresh, &ids), sims(&saved, &[member]), "frame {frame}: the futures diverge");
    }
}

/// A group can never hold a compound shape, so [`insert_group`](crate::group::insert_group), which writes shapes
/// without counting compounds, can't drift `compound_shape_count` (hashed by the id-free World record, read by the
/// broad phase). A compound shape is refused on a non-static body, a body holding one can't be made non-static, and a
/// static body is never a group member. If the fork ever lifts the first two, this fails, and the group code must
/// count compounds or refuse them (@engine-architect's ruling on the guard).
#[test]
fn a_group_can_never_hold_a_compound_shape() {
    use crate::body::{body_get_type, body_set_type};
    use crate::compound::{create_compound, destroy_compound, CompoundDef, CompoundHullDef};
    use crate::geometry::default_surface_material;
    use crate::group::GroupError;
    use crate::math_functions::{Transform, QUAT_IDENTITY, VEC3_ZERO};
    use crate::shape::create_baked_compound_shape;
    let mut world = ground_world();
    let hull = make_box_hull(0.5, 0.5, 0.5);
    let hulls = [CompoundHullDef {
        hull: &hull.base,
        transform: Transform { p: VEC3_ZERO, q: QUAT_IDENTITY },
        material: default_surface_material(),
    }];
    let compound = create_compound(&CompoundDef { hulls: &hulls, ..CompoundDef::default() }).expect("compound");
    // On a dynamic body: refused.
    let mut body_def = default_body_def();
    body_def.type_ = BodyType::Dynamic;
    body_def.position = pos(0.0, 3.0, 0.0);
    let dynamic = create_body(&mut world, &body_def);
    let refused = create_baked_compound_shape(&mut world, dynamic, &default_shape_def(), &compound);
    assert_eq!(refused.index1, 0, "a compound shape on a dynamic body is refused");
    assert_eq!(world.compound_shape_count, 0);
    // On a static body: made, and the body can't become dynamic or kinematic.
    body_def.type_ = BodyType::Static;
    let fixed = create_body(&mut world, &body_def);
    let made = create_baked_compound_shape(&mut world, fixed, &default_shape_def(), &compound);
    assert_ne!(made.index1, 0, "a compound shape on a static body is made");
    assert_eq!(world.compound_shape_count, 1);
    for to in [BodyType::Dynamic, BodyType::Kinematic] {
        body_set_type(&mut world, fixed, to);
        assert_eq!(body_get_type(&world, fixed), BodyType::Static, "made {to:?}: refused");
    }
    // A static body is never a member.
    let b = fixed.index1 - 1;
    assert!(matches!(save_group(&world, &[b], &[]), Err(GroupError::BadMember { body }) if body == b));
    assert_eq!(world.compound_shape_count, 1, "nothing changed");
    destroy_compound(compound);
}
