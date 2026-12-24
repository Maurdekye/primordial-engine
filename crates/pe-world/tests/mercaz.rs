//! The Mercaz as content and as a world (pe-world `preset::mercaz`).

use pe_core::{Hash, LineId, Pos};
use pe_seams::test_util::TestKeys;
use pe_sim::Component;
use pe_world::components::{Collider, Light, Material, Renderer, RigidBody, Standard, light_kind, shape_kind};
use pe_world::preset::mercaz::{self, names};
use pe_world::preset::{Preset, Session, find, m1_session};
use pe_world::{BlobStore, World, perm};

fn world(seed: u64) -> World {
    let keys = TestKeys::new(3, 1);
    let s = Session {
        seed,
        origin: Pos::ORIGIN,
        preset: Preset::Mercaz,
        line: LineId(Hash([7; 32])),
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(keys.key(0), perm::ADMIN | perm::EDIT)],
    };
    m1_session(&s, BlobStore::default()).expect("the city")
}

/// The whole model is there: every block, the triangles and lamps it was made with, each mesh well formed, and each drawn
/// part with a look.
#[test]
fn the_city_holds_all_of_its_model() {
    let c = mercaz::city();
    let names: Vec<String> = c.tops().map(|t| c.item_view(t).expect("an item").name).collect();
    assert_eq!(names.iter().filter(|n| n.starts_with("Building ")).count(), 30);
    assert_eq!(names.iter().filter(|n| n.starts_with("Court ")).count(), 5);
    for n in [names::GROUND, pe_world::preset::ARRIVAL, names::AMBIENCE] {
        assert_eq!(names.iter().filter(|m| *m == n).count(), 1, "{n}");
    }
    let (mut drawn, mut solid, mut lamps) = (0, 0, 0);
    for (i, it) in c.items.iter().enumerate() {
        let row = |id| it.rows.iter().find(|(c, _)| *c == id).map(|(_, b)| &b[..]);
        if let Some(b) = row(Light::ID) {
            let l: Light = bytemuck::pod_read_unaligned(b);
            assert!(l.kind == light_kind::POINT && l.intensity > 1.0 && l.range >= 8.0, "{l:?}");
            lamps += 1;
        }
        let collider = row(Collider::ID).map(bytemuck::pod_read_unaligned::<Collider>);
        let renderer = row(Renderer::ID).map(bytemuck::pod_read_unaligned::<Renderer>);
        assert!(collider.is_none_or(|s| s.kind == shape_kind::MESH));
        let Some(mesh) = collider.map(|s| s.mesh).or(renderer.map(|s| s.mesh)) else { continue };
        let blob = &c.blobs[&mesh.hash];
        let n = |at: usize| u32::from_le_bytes(blob[at..at + 4].try_into().unwrap()) as usize;
        let (vertices, at) = (n(4), 8 + 12 * n(4));
        assert_eq!((&blob[..4], blob.len()), (&b"PEM1"[..], at + 4 + 12 * n(at)));
        assert!((0..3 * n(at)).all(|k| n(at + 4 + 4 * k) < vertices), "an index past the vertices");
        // Drawn or solid, never both, and what is solid without a look is named as that.
        let (looks, body) = (renderer.is_some(), collider.is_some());
        assert_eq!((row(Material::ID).is_some(), row(Standard::ID).is_some()), (looks, looks));
        assert_eq!(row(RigidBody::ID).is_some(), body);
        let name = c.item_view(i as u32).expect("an item").name;
        assert_eq!((looks, body), (name != mercaz::SOLID, name == mercaz::SOLID), "{name}");
        *(if body { &mut solid } else { &mut drawn }) += n(at);
    }
    assert_eq!((drawn, lamps), (141_596, 109), "as the model has them");
    assert!(solid < drawn && solid > drawn * 9 / 10, "all but foliage and flames: {solid}");
}

/// The same session makes the same world on every machine, with the meshes built and the ground at its root.
#[test]
fn the_city_s_world_is_the_same_from_the_same_session() {
    let a = world(5);
    let root = |w: &World| w.root_hash(pe_seams::DomainId(0));
    assert_eq!(root(&a), root(&world(5)));
    assert_ne!(root(&a), root(&world(6)), "the seed is in the ids");
    assert!(find(&a, names::GROUND).is_some());
    let feet = (a.join_spawn() - Pos::ORIGIN).0;
    assert!((feet[0] - mercaz::ARRIVAL_AT[0]).abs() < 2.0 && feet[1] == mercaz::ARRIVAL_AT[1], "{feet:?}");
}
