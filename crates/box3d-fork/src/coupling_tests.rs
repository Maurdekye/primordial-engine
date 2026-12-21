//! The coupling log's invariant (ii) (`check_coupling_log`): the coupled pairs join every island's members.

use crate::body::{body_disable, body_set_type, create_body, destroy_body, get_body_full_id};
use crate::coupling::{active_couplings, check_coupling_log, enable_couplings};
use crate::hull::make_cube_hull;
use crate::math_functions::Pos;
use crate::shape::create_hull_shape;
use crate::types::{BodyType, default_body_def, default_shape_def, default_world_def};
use crate::world::World;

/// Three cubes touch in a row, so the middle one alone joins the outer two. When it goes (destroyed, disabled or
/// turned static), the outer two still share an island until a split, so they stay coupled. The log dropped the
/// middle's pending links with it and left the two uncoupled: a reach over one missed the other.
#[test]
fn an_island_stays_coupled_when_the_body_joining_it_goes() {
    let mut wrong = Vec::new();
    for how in ["destroyed", "disabled", "static"] {
        let mut world = World::new(&default_world_def());
        world.canonical_contact_order = true;
        world.gravity = crate::math_functions::VEC3_ZERO;
        enable_couplings(&mut world);
        let cube = make_cube_hull(0.5);
        let ids: Vec<_> = [0.0f32, 0.98, 1.96]
            .into_iter()
            .map(|x| {
                let mut def = default_body_def();
                def.type_ = BodyType::Dynamic;
                def.position = Pos { x: x as _, y: 0.0 as _, z: 0.0 as _ };
                let id = create_body(&mut world, &def);
                create_hull_shape(&mut world, id, &default_shape_def(), &cube.base);
                id
            })
            .collect();
        world.step(1.0 / 60.0, 4);
        let [a, b, c] = [0, 1, 2].map(|i| get_body_full_id(&world, ids[i]));
        let island = |w: &World, i: i32| w.bodies[i as usize].island_id;
        assert_eq!([island(&world, a), island(&world, c)], [island(&world, b); 2], "{how}: one island of three");
        assert!(!active_couplings(&world).contains(&(a.min(c), a.max(c))), "{how}: only the middle joins them");
        check_coupling_log(&world).unwrap();

        match how {
            "destroyed" => destroy_body(&mut world, ids[1]),
            "disabled" => body_disable(&mut world, ids[1]),
            _ => body_set_type(&mut world, ids[1], BodyType::Static),
        }
        assert_eq!(island(&world, a), island(&world, c), "{how}: the outer two still share an island");
        if let Err(e) = check_coupling_log(&world) {
            wrong.push(format!("{how}: {e}"));
        } else if !active_couplings(&world).contains(&(a.min(c), a.max(c))) {
            wrong.push(format!("{how}: the outer two aren't coupled"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
