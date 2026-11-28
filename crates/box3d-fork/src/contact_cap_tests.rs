// Primordial Engine fork (the hand's contact cap): `body_set_max_contact_force` on the wide and the scalar (overflow)
// solver paths, and its share between a body's shapes.
//
// SPDX-License-Identifier: MIT

use crate::body::{body_get_contact_data, body_get_position, body_set_max_contact_force, create_body, get_body_full_id};
use crate::constraint_graph::OVERFLOW_INDEX;
use crate::geometry::Sphere;
use crate::hull::{make_box_hull, make_offset_box_hull};
use crate::id::BodyId;
use crate::math_functions::{Pos, Vec3, VEC3_ZERO};
use crate::shape::{create_hull_shape, create_sphere_shape, shape_get_body};
use crate::types::{default_body_def, default_shape_def, default_world_def, BodyType};
use crate::world::World;

const DT: f32 = 1.0 / 60.0;
const SUB_STEPS: i32 = 4;
const STRENGTH: f32 = 110.0;

fn pos(x: f32, y: f32, z: f32) -> Pos {
    Pos { x: x as _, y: y as _, z: z as _ }
}

/// What one push measured: the most normal impulse between the hand and the box in a step, the most touching
/// contacts between them in a step, whether every touching one was in the overflow color, and where the box ended.
struct Push {
    max_impulse: f32,
    max_contacts: usize,
    all_overflow: bool,
    box_x: f32,
}

/// The hand's contacts with `other` this step: (normal impulse summed over their points, touching contacts, all in
/// the overflow color).
fn between(world: &World, hand: BodyId, other: BodyId) -> (f32, usize, bool) {
    let (mut sum, mut count) = (0.0f32, 0);
    for c in body_get_contact_data(world, hand, usize::MAX) {
        let (x, y) = (shape_get_body(world, c.shape_id_a), shape_get_body(world, c.shape_id_b));
        if !((x == hand && y == other) || (x == other && y == hand)) {
            continue;
        }
        let mut points = 0;
        for m in &c.manifolds {
            for p in &m.points[..m.point_count as usize] {
                sum += p.total_normal_impulse;
            }
            points += m.point_count;
        }
        count += usize::from(points > 0);
    }
    // Every touching contact of the hand's body, read from the world's own list.
    let body = &world.bodies[get_body_full_id(world, hand) as usize];
    let mut key = body.head_contact_key;
    let mut overflow = true;
    while key != crate::core::NULL_INDEX {
        let contact = &world.contacts[(key >> 1) as usize];
        key = contact.edges[(key & 1) as usize].next_key;
        if contact.manifolds.iter().map(|m| m.point_count).sum::<i32>() > 0 {
            overflow &= contact.color_index == OVERFLOW_INDEX;
        }
    }
    (sum, count, overflow)
}

/// A 300 kg, 1 m box (friction 0.6, so 110 N can't slide it) rests on the floor; a capped kinematic 15 cm ball runs
/// into the middle of its -x face at 1 m/s for a second, so it presses on the box all along. `tiles`: the floor is 25
/// static 20 cm tiles under the box, so the box's 22 colors for contacts with non-dynamic bodies are taken before the
/// hand comes, and the hand's contact goes to the overflow color, the scalar solver (constraint_graph.rs). `split`:
/// the box is two shapes, its halves in z, and the ball runs at their seam, so it touches both.
fn push(cap: Option<f32>, tiles: bool, split: bool) -> Push {
    let mut world = World::new(&default_world_def());
    let floor = create_body(&mut world, &default_body_def());
    if tiles {
        for i in 0..5 {
            for k in 0..5 {
                let at = Vec3 { x: -0.4 + 0.2 * i as f32, y: -0.1, z: -0.4 + 0.2 * k as f32 };
                create_hull_shape(&mut world, floor, &default_shape_def(), &make_offset_box_hull(0.1, 0.1, 0.1, at).base);
            }
        }
    } else {
        let at = Vec3 { x: 0.0, y: -0.5, z: 0.0 };
        create_hull_shape(&mut world, floor, &default_shape_def(), &make_offset_box_hull(5.0, 0.5, 5.0, at).base);
    }
    let mut def = default_body_def();
    def.type_ = BodyType::Dynamic;
    def.position = pos(0.0, 0.5, 0.0);
    def.enable_sleep = false;
    let block = create_body(&mut world, &def);
    let mut shape = default_shape_def();
    shape.density = 300.0;
    shape.base_material.friction = 0.6;
    if split {
        for z in [-0.25f32, 0.25] {
            let at = Vec3 { x: 0.0, y: 0.0, z };
            create_hull_shape(&mut world, block, &shape, &make_offset_box_hull(0.5, 0.5, 0.25, at).base);
        }
    } else {
        create_hull_shape(&mut world, block, &shape, &make_box_hull(0.5, 0.5, 0.5).base);
    }
    // The box settles, and its floor contacts take their colors.
    for _ in 0..30 {
        world.step(DT, SUB_STEPS);
    }
    let mut def = default_body_def();
    def.type_ = BodyType::Kinematic;
    def.position = pos(-0.5 - 0.15 - 0.01, 0.5, 0.0);
    def.linear_velocity = Vec3 { x: 1.0, y: 0.0, z: 0.0 };
    def.enable_sleep = false;
    let hand = create_body(&mut world, &def);
    create_sphere_shape(&mut world, hand, &default_shape_def(), &Sphere { center: VEC3_ZERO, radius: 0.15 });
    body_set_max_contact_force(&mut world, hand, cap);
    let mut out = Push { max_impulse: 0.0, max_contacts: 0, all_overflow: true, box_x: 0.0 };
    for _ in 0..60 {
        world.step(DT, SUB_STEPS);
        let (sum, count, overflow) = between(&world, hand, block);
        out.max_impulse = out.max_impulse.max(sum);
        out.max_contacts = out.max_contacts.max(count);
        if count > 0 {
            out.all_overflow &= overflow;
        }
    }
    out.box_x = body_get_position(&world, block).x as f32;
    out
}

#[test]
fn a_capped_body_pushes_with_at_most_its_force_on_the_wide_and_the_scalar_path() {
    let bound = STRENGTH * DT * (1.0 + 1e-4);
    for (tiles, split) in [(false, false), (true, false), (false, true), (true, true)] {
        let capped = push(Some(STRENGTH), tiles, split);
        let free = push(None, tiles, split);
        println!(
            "RESULT cap tiles {tiles} split {split}: max step impulse {:.4} N s (110 N x dt = {:.4}), uncapped {:.4}; \
             contacts {} (uncapped {}), overflow {}; box x {:.4} (uncapped {:.4})",
            capped.max_impulse,
            STRENGTH * DT,
            free.max_impulse,
            capped.max_contacts,
            free.max_contacts,
            capped.all_overflow,
            capped.box_x,
            free.box_x
        );
        let case = format!("tiles {tiles}, split {split}");
        // The path under test: the hand's contacts are in the overflow color exactly when the tiles took the colors.
        assert!(capped.max_contacts > 0, "{case}: the hand touched the box");
        assert_eq!(capped.all_overflow, tiles, "{case}: the hand's contacts on the path under test");
        assert_eq!(free.all_overflow, tiles, "{case}: the uncapped hand's contacts on the path under test");
        // Two shapes: the hand touched both at once, so one force is shared between them.
        assert_eq!(capped.max_contacts, if split { 2 } else { 1 }, "{case}: touching contacts");
        // The control needs more than the cap, so the cap is what holds the capped push.
        assert!(free.max_impulse > 2.0 * STRENGTH * DT, "{case}: uncapped it pushes harder: {}", free.max_impulse);
        assert!(capped.max_impulse > 0.5 * STRENGTH * DT, "{case}: the hand pressed: {}", capped.max_impulse);
        assert!(capped.max_impulse <= bound, "{case}: at most 110 N: {} > {bound}", capped.max_impulse);
        // 110 N can't slide 300 kg on friction 0.6.
        assert!(capped.box_x.abs() < 1e-3, "{case}: the box stayed: {}", capped.box_x);
    }
}
