//! The home courtyard (pe-world `preset::courtyard`, v0.2.0): the converter's output matches the model the user
//! accepted (m6: 64 pieces, 16 meshes, 1,780 triangles drawn; m5 with the outer ground a 1 km octagon), every blob is
//! a well-formed `PEM1`, and a home built from it has the courtyard as its ground, meshes built, and members arriving on the court floor.

use pe_core::{LineId, Pos};
use pe_sim::Component;
use pe_world::BlobStore;
use pe_world::components::{Appearance, Body, Name, Shape, body_kind, shape_kind};
use pe_world::content::{Content, Item};
use pe_world::preset::courtyard::{
    ARRIVAL_AT, BASIN_FLOOR_Y, MESHES, PIECES, ROOT, courtyard, half_extents, on_the_court,
};
use pe_world::preset::home::{self, has_ground, home_on, starter};
use pe_world::preset::{ARRIVAL, find, genesis_line};

fn line() -> LineId {
    genesis_line(b"the courtyard")
}

/// A `PEM1` blob read back: its positions and triangles.
fn read(blob: &[u8]) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
    assert_eq!(&blob[..4], b"PEM1");
    let u = |at: usize| u32::from_le_bytes(blob[at..at + 4].try_into().unwrap());
    let f = |at: usize| f32::from_le_bytes(blob[at..at + 4].try_into().unwrap());
    let nv = u(4) as usize;
    let v = (0..nv).map(|i| [f(8 + 12 * i), f(12 + 12 * i), f(16 + 12 * i)]).collect();
    let at = 8 + 12 * nv;
    let nt = u(at) as usize;
    assert_eq!(blob.len(), at + 4 + 12 * nt, "exactly as long as its counts say");
    let t = (0..nt).map(|i| [u(at + 4 + 12 * i), u(at + 8 + 12 * i), u(at + 12 + 12 * i)]).collect();
    (v, t)
}

fn is_basin(material: &str) -> bool {
    material.starts_with("basin_")
}

#[test]
fn the_table_is_the_model_the_user_accepted() {
    assert_eq!(PIECES.len(), 64);
    assert_eq!(MESHES.len(), 16);
    let model_parts = |m: usize| MESHES[m].1.iter().filter(|p| !is_basin(p.material));
    let primitives: usize = (0..MESHES.len()).map(|m| model_parts(m).count()).sum();
    assert_eq!(primitives, 30);
    let stored: usize = (0..MESHES.len()).flat_map(model_parts).map(|p| read(p.blob).1.len()).sum();
    assert_eq!(stored, 464, "triangles stored once in the meshes (m6-pieces.md)");
    let drawn: usize = PIECES.iter().flat_map(|p| model_parts(p.mesh)).map(|p| read(p.blob).1.len()).sum();
    assert_eq!(drawn, 1780, "triangles drawn (m6-pieces.md)");
    let names: std::collections::BTreeSet<_> = PIECES.iter().map(|p| p.name).collect();
    assert_eq!(names.len(), 64, "every piece's name is its own");
    let ground = PIECES.iter().find(|p| p.name == "ground_outer").unwrap();
    let half = half_extents(ground.parts()[0].blob);
    assert!(half[0] >= 500.0 && half[2] >= 500.0, "the platform: a 1 km octagon flat to flat: {half:?}");
    for want in ["pond_water", "pond_kerb", "court_floor", "ground_outer", "stair_t2_SE", "bench_t2_E_b"] {
        assert!(names.contains(want), "{want}");
    }
}

#[test]
fn every_blob_is_well_formed_and_its_size_is_its_box() {
    for (mesh, parts) in MESHES {
        for p in parts {
            let (v, t) = read(p.blob);
            assert!(!v.is_empty() && !t.is_empty(), "{mesh}.{}", p.material);
            assert!(t.iter().flatten().all(|&i| (i as usize) < v.len()), "{mesh}.{}: an index in range", p.material);
            assert!(v.iter().flatten().all(|c| c.is_finite()));
            let mut seen = std::collections::BTreeSet::new();
            assert!(v.iter().all(|p| seen.insert(p.map(f32::to_bits))), "{mesh}: equal positions are merged");
            let h = half_extents(p.blob);
            for k in 0..3 {
                let most = v.iter().map(|p| p[k].abs()).fold(0.0f32, f32::max);
                assert_eq!(h[k].to_bits(), most.to_bits());
            }
            assert!(p.colour.iter().all(|c| (0.0..=1.0).contains(c)) && p.colour[3] == 1.0);
        }
    }
}

/// The pond (@coordinator-opus with @fable-reviewer): its water surface is drawn and never collides; a basin 0.15 m
/// under it, which a player climbs out of onto the kerb (0.27 m, under the mover's 0.3 m step-up).
#[test]
fn the_pond_is_a_shallow_basin_under_a_surface_that_does_not_collide() {
    let pond = PIECES.iter().find(|p| p.name == "pond_water").unwrap();
    let parts = pond.parts();
    let water = parts.iter().find(|p| p.material == "water").unwrap();
    assert!(!water.collides);
    let floor = parts.iter().find(|p| p.material == "basin_floor").unwrap();
    let wall = parts.iter().find(|p| p.material == "basin_wall").unwrap();
    assert!(floor.collides && wall.collides);
    assert!(read(floor.blob).0.iter().all(|p| p[1] == BASIN_FLOOR_Y));
    let (wv, wt) = read(wall.blob);
    assert_eq!(wt.len(), 16);
    let ys: std::collections::BTreeSet<u32> = wv.iter().map(|p| p[1].to_bits()).collect();
    assert_eq!(ys, [BASIN_FLOOR_Y.to_bits(), (-0.12f32).to_bits()].into_iter().collect());
    let kerb_top = 0.0f32;
    assert!(kerb_top - BASIN_FLOOR_Y < 0.3 && -0.12 - BASIN_FLOOR_Y >= 0.1);
    // Every other part of every piece collides.
    for p in &PIECES {
        for part in p.parts() {
            assert_eq!(part.collides, part.material != "water", "{}.{}", p.name, part.material);
        }
    }
}

fn name_of(c: &Content, item: &Item) -> String {
    let (_, row) = item.rows.iter().find(|r| r.0 == Name::ID).expect("a name");
    let n: Name = bytemuck::pod_read_unaligned(row);
    String::from_utf8(c.blobs[&n.text.hash].clone()).unwrap()
}

fn row_of<T: bytemuck::Pod + Component>(item: &Item) -> Option<T> {
    item.rows.iter().find(|r| r.0 == T::ID).map(|r| bytemuck::pod_read_unaligned(&r.1))
}

#[test]
fn the_content_is_a_piece_an_object_with_a_child_per_part() {
    let c = courtyard();
    let tops: Vec<u32> = c.tops().collect();
    assert_eq!(tops.len(), 2, "the courtyard's root and the arrival marker");
    assert_eq!(name_of(&c, &c.items[tops[0] as usize]), ROOT);
    assert!(row_of::<Body>(&c.items[tops[0] as usize]).is_none(), "the root is no body: its pieces are");
    assert_eq!(name_of(&c, &c.items[tops[1] as usize]), ARRIVAL);
    let pieces: Vec<u32> = (0..c.items.len() as u32).filter(|&i| c.items[i as usize].parent == Some(tops[0])).collect();
    assert_eq!(pieces.len(), 64);
    let mut blobs = std::collections::BTreeSet::new();
    for (k, &top) in pieces.iter().enumerate() {
        let piece = &PIECES[k];
        let item = &c.items[top as usize];
        assert_eq!(name_of(&c, item), piece.name);
        let body = row_of::<Body>(item);
        let children: Vec<&Item> = c.items.iter().filter(|i| i.parent == Some(top)).collect();
        assert_eq!(children.len(), piece.parts().len(), "{}", piece.name);
        for (child, part) in children.iter().zip(piece.parts()) {
            assert_eq!(name_of(&c, child), part.material);
            let shape = row_of::<Shape>(child).unwrap();
            assert_eq!(shape.kind, shape_kind::MESH);
            assert_eq!(shape.size, half_extents(part.blob));
            assert_eq!(c.blobs[&shape.mesh.hash], part.blob);
            blobs.insert(shape.mesh.hash);
            assert_eq!(row_of::<Appearance>(child).unwrap().base, part.colour);
            // A solid piece is one static body; the pond's colliding parts each carry their own.
            let own = row_of::<Body>(child);
            match body {
                Some(b) => assert!(b.kind == body_kind::STATIC && own.is_none(), "{}", piece.name),
                None => assert_eq!(own.map(|b| b.kind), part.collides.then_some(body_kind::STATIC), "{}", piece.name),
            }
        }
        assert_eq!(body.is_none(), piece.name == "pond_water", "{}", piece.name);
    }
    assert_eq!(blobs.len(), 32, "30 model primitives and the basin's two parts, each stored once");
}

/// The court's clear ground (`on_the_court`, where pe-app moves an older home's objects and keeps new ones) has no
/// raised piece over it: no vertex of anything but the court floor, the pond and the low grass plots lies inside it.
#[test]
fn the_court_s_clear_ground_has_nothing_standing_on_it() {
    let low = |name: &str| name == "court_floor" || name.starts_with("pond_") || name.starts_with("plot_court_");
    let turn = |q: [f32; 4], v: [f32; 3]| {
        let (q, v) = (q.map(f64::from), v.map(f64::from));
        let t =
            [2.0 * (q[1] * v[2] - q[2] * v[1]), 2.0 * (q[2] * v[0] - q[0] * v[2]), 2.0 * (q[0] * v[1] - q[1] * v[0])];
        let c = [q[1] * t[2] - q[2] * t[1], q[2] * t[0] - q[0] * t[2], q[0] * t[1] - q[1] * t[0]];
        [v[0] + q[3] * t[0] + c[0], v[1] + q[3] * t[1] + c[1], v[2] + q[3] * t[2] + c[2]]
    };
    let mut checked = 0;
    for piece in PIECES.iter().filter(|p| !low(p.name)) {
        for part in piece.parts() {
            for v in read(part.blob).0 {
                let w = turn(piece.rot, v);
                let (x, z) = (w[0] + f64::from(piece.at[0]), w[2] + f64::from(piece.at[2]));
                assert!(!on_the_court(x, z), "{} has a vertex over the clear ground at ({x:.2}, {z:.2})", piece.name);
                checked += 1;
            }
        }
    }
    assert!(checked > 1000, "{checked}");
    for (x, z) in [(5.5, 0.0), (0.0, -5.5), (4.5, 4.5), (-5.5, -3.5)] {
        assert!(on_the_court(x, z), "({x}, {z})");
    }
    assert!(on_the_court(ARRIVAL_AT[0], ARRIVAL_AT[2]));
    for (x, z) in [(-12.0, -2.5), (6.0, 0.0), (0.0, -6.35), (5.0, 5.0), (300.0, 0.0)] {
        assert!(!on_the_court(x, z), "({x}, {z})");
    }
}

#[test]
fn a_home_on_the_courtyard_has_its_floor_under_it_builds_meshes_and_admits_on_the_court() {
    let c = courtyard();
    assert!(has_ground(&c) && !has_ground(&starter()) && !has_ground(&Content::default()));
    let h = home_on(line(), 7, BlobStore::default(), Pos::ORIGIN, &c).expect("the home");
    let w = &h.world;
    assert!(w.settings().blob_shapes, "a home builds its mesh pieces");
    assert_eq!(h.scenery.len(), 3, "the floor, the lamp and World settings");
    assert_eq!(w.content_roots(&h.scenery).len(), 2, "the courtyard and the arrival marker");
    // The courtyard is the ground: the floor lies under it, below the pond's basin floor, catching whatever a
    // removed piece no longer holds up.
    let floor_top = |w: &pe_world::World| {
        let f = find(w, home::names::FLOOR).expect("a floor");
        let t = w.store().get::<pe_sim::Transform>(f).expect("placed");
        let half = w.store().get::<Shape>(f).expect("a box").size[1];
        (t.root_pos().expect("a root") - Pos::ORIGIN).0[1] + f64::from(half)
    };
    assert!((floor_top(w) + home::FLOOR_UNDER).abs() < 1e-9 && -home::FLOOR_UNDER < f64::from(BASIN_FLOOR_Y));
    let spawn = w.join_spawn();
    let want = Pos::ORIGIN.checked_add(pe_core::Offset(ARRIVAL_AT)).unwrap();
    assert_eq!(spawn, want, "the first member arrives at the marker, on the court's south path");
    // Deterministic: the same arguments, the same world.
    let again = home_on(line(), 7, BlobStore::default(), Pos::ORIGIN, &c).unwrap();
    assert_eq!(w.root(), again.world.root());
    // Content without ground has the floor at the origin (the built-ins), and the old arrival row.
    let bare = home_on(line(), 7, BlobStore::default(), Pos::ORIGIN, &starter()).unwrap();
    assert_eq!(bare.scenery, h.scenery, "the same scenery ids");
    assert!(floor_top(&bare.world).abs() < 1e-9);
    let old = Pos::ORIGIN.checked_add(pe_core::Offset([0.0, 0.0, 1.5])).unwrap();
    assert_eq!(bare.world.join_spawn(), old);
}

/// A home saved before v0.2.0 (the 32 m floor, its own objects) gets the courtyard appended once (pe-app's load):
/// its objects keep their places and subtrees, and the courtyard becomes its ground.
#[test]
fn an_older_home_with_the_courtyard_appended_keeps_its_objects() {
    let mut c = starter();
    let before = c.items.len();
    c.append(&courtyard());
    assert_eq!(c.items.len(), before + courtyard().items.len());
    assert_eq!(c.tops().count(), starter().tops().count() + 2);
    assert_eq!(c.items[..before], starter().items[..]);
    let decoded = Content::decode(&c.encode()).expect("the appended content is well formed");
    assert_eq!(decoded, c);
    assert!(has_ground(&c));
    let h = home_on(line(), 7, BlobStore::default(), Pos::ORIGIN, &c).expect("the home");
    assert_eq!(h.world.content_roots(&h.scenery).len(), starter().tops().count() + 2);
}
