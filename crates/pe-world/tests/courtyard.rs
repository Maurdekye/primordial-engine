//! The home courtyard (pe-world `preset::courtyard`, v0.2.0): the converter's output matches the model the user
//! accepted (m8: 100 pieces, 20 meshes, 2,604 triangles drawn; m5 with the outer ground a 1 km octagon and a third
//! terrace ring), every blob is
//! a well-formed `PEM1`, and a home built from it has the courtyard as its ground, meshes built, and members arriving on the court floor.

use pe_core::{LineId, Pos};
use pe_sim::Component;
use pe_world::BlobStore;
use pe_world::components::{Collider, Name, RigidBody, Standard, body_kind, shape_kind};
use pe_world::content::{Content, Item};
use pe_world::preset::courtyard::{
    AMBIENCE, AMBIENCE_RADIUS, ARRIVAL_AT, BASIN_FLOOR_Y, COURT_FLOOR_Y, MESHES, PIECES, RING_RISE, ROOT, court_y,
    courtyard, dawn_ambience, dawn_sound, half_extents, on_the_court, third_ring, top_y, v0_2_0_courtyard,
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
    assert_eq!(PIECES.len(), 100);
    assert_eq!(MESHES.len(), 20);
    let model_parts = |m: usize| MESHES[m].1.iter().filter(|p| !is_basin(p.material));
    let primitives: usize = (0..MESHES.len()).map(|m| model_parts(m).count()).sum();
    assert_eq!(primitives, 39);
    let stored: usize = (0..MESHES.len()).flat_map(model_parts).map(|p| read(p.blob).1.len()).sum();
    assert_eq!(stored, 592, "triangles stored once in the meshes (m8-pieces.md)");
    let drawn: usize = PIECES.iter().flat_map(|p| model_parts(p.mesh)).map(|p| read(p.blob).1.len()).sum();
    assert_eq!(drawn, 2604, "triangles drawn (m8-pieces.md)");
    let names: std::collections::BTreeSet<_> = PIECES.iter().map(|p| p.name).collect();
    assert_eq!(names.len(), 100, "every piece's name is its own");
    assert_eq!(PIECES.iter().filter(|p| third_ring(p)).count(), 36, "the third ring (m8-pieces.md: terrace3)");
    let ground = PIECES.iter().find(|p| p.name == "ground_outer").unwrap();
    let half = half_extents(ground.parts()[0].blob);
    assert!(half[0] >= 500.0 && half[2] >= 500.0, "the platform: a 1 km octagon flat to flat: {half:?}");
    for want in ["pond_water", "pond_kerb", "court_floor", "ground_outer", "stair_t2_SE", "bench_t2_E_b", "terrace3_N"]
    {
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

/// The home's origin is the surrounding platform's top (m6 rebased, 2026-12-03, the user's rulings), three rings above
/// the court (m8): the platform and the third terrace stand at y 0, the second terrace at -1.3, the first at -2.6 and
/// the court (its floor, the pond, the court's benches and plots) at [`COURT_FLOOR_Y`], -3.9, each exactly the model's
/// f32. Members arrive on the court floor.
#[test]
fn the_origin_is_the_platform_s_top_and_the_court_lies_below_it() {
    let (court, terrace1, terrace2) = (-3.9f32, -2.6f32, -1.3f32);
    assert_eq!((COURT_FLOOR_Y as f32, RING_RISE), (court, 1.3));
    let at = |name: &str| PIECES.iter().find(|p| p.name == name).unwrap().at[1];
    for name in ["court_floor", "pond_water", "pond_kerb", "bench_court_N", "plot_court_inner_NE", "stair_t1_NE"] {
        assert_eq!(at(name).to_bits(), court.to_bits(), "{name}");
    }
    for name in ["terrace1_N", "plot_t1_E_b", "stair_t2_SE"] {
        assert_eq!(at(name).to_bits(), terrace1.to_bits(), "{name}");
    }
    for name in ["terrace2_N", "bench_t2_E_b", "stair_t3_NW"] {
        assert_eq!(at(name).to_bits(), terrace2.to_bits(), "{name}");
    }
    for name in ["ground_outer", "terrace3_N", "bench_t3_S_end_b", "plot_t3_W_mid_a"] {
        assert_eq!(at(name), 0.0, "{name}");
    }
    let levels: std::collections::BTreeSet<u32> = PIECES.iter().map(|p| p.at[1].to_bits()).collect();
    let want = [court, terrace1, terrace2, 0.0].map(f32::to_bits).into_iter().collect();
    assert_eq!(levels, want, "four levels, no other");
    assert_eq!(ARRIVAL_AT[1], COURT_FLOOR_Y);
}

/// A home given the courtyard by v0.2.0 holds it with two rings and its court at the origin ([`v0_2_0_courtyard`]):
/// its court reads as 0 and its top ring as 2.6 m up, the height pe-app's home lowers it by, once, keeping its two
/// rings (the coordinator's ruling A, 2026-12-08). A new courtyard's top is the origin.
#[test]
fn an_older_courtyard_reads_its_two_rings_and_a_new_one_its_three() {
    let close = |a: Option<f64>, b: f64| a.is_some_and(|a| (a - b).abs() < 1e-6);
    let c = courtyard();
    assert!(close(top_y(&c), 0.0), "{:?}", top_y(&c));
    let old = v0_2_0_courtyard();
    let root = old.tops().next().unwrap();
    assert_eq!(
        (0..old.items.len()).filter(|&i| old.items[i].parent == Some(root)).count(),
        63,
        "64 less the outer ground"
    );
    assert!(close(court_y(&old), 0.0), "{:?}", court_y(&old));
    assert!(close(top_y(&old), 2.0 * RING_RISE), "{:?}", top_y(&old));
    let mut lowered = old.clone();
    lowered.raise(-top_y(&old).unwrap());
    assert!(close(court_y(&lowered), -2.0 * RING_RISE) && close(top_y(&lowered), 0.0), "its platform at the origin");
    let arrival = lowered.tops().nth(1).unwrap();
    assert!((lowered.top_view(arrival).unwrap().pos[1] - -2.0 * RING_RISE).abs() < 1e-6, "on its court");
    assert_eq!(top_y(&starter()), None);
}

/// The court floor's height is read from the content itself (pe-app's home lowers an older save by it,
/// @engine-architect's M1): a new courtyard's is `COURT_FLOOR_Y`, one placed before the origin moved has it at 0, and
/// it follows the courtyard wherever its owner moves it, renamed or not; content without it has none. A home world
/// built from it reads the same height, and so does its floor and its ground.
#[test]
fn the_court_s_height_is_read_from_the_content_and_the_world() {
    let close = |a: Option<f64>, b: f64| a.is_some_and(|a| (a - b).abs() < 1e-6);
    let c = courtyard();
    assert!(close(court_y(&c), COURT_FLOOR_Y), "{:?}", court_y(&c));
    let old = v0_2_0_courtyard();
    assert!(close(court_y(&old), 0.0), "{:?}", court_y(&old));
    let mut moved = c.clone();
    assert!(moved.move_top(0, 40.0, -3.0) && moved.raise_top(0, 1.5));
    assert!(close(court_y(&moved), COURT_FLOOR_Y + 1.5));
    assert_eq!(court_y(&starter()), None);
    assert_eq!(court_y(&Content::default()), None);
    assert!(close(Some(home::ground_y(&old)), 0.0) && home::ground_y(&starter()) == 0.0);
    assert!((home::floor_top(&c) - (COURT_FLOOR_Y - home::FLOOR_UNDER)).abs() < 1e-9);
    assert!((home::floor_top(&old) - -home::FLOOR_UNDER).abs() < 1e-9, "under the old court");
    assert_eq!(home::floor_top(&starter()), 0.0);
    // Most pieces decide (@engine-architect's Low A and B): the court floor alone moved 5 m up, or every court-level
    // piece 1 m up, the court is still where the rest say; and a home whose ground is its own static object, with no
    // courtyard piece, keeps the floor under the origin.
    let mut floor_moved = c.clone();
    let court_floor = (0..c.items.len() as u32).find(|&i| name_of(&c, &c.items[i as usize]) == "court_floor").unwrap();
    assert!(floor_moved.raise_item(court_floor, 5.0));
    assert!(close(court_y(&floor_moved), COURT_FLOOR_Y), "{:?}", court_y(&floor_moved));
    let court_level = |i: u32| {
        let it = &c.items[i as usize];
        it.parent == Some(0) && PIECES.iter().any(|p| p.name == name_of(&c, it) && p.at[1] == COURT_FLOOR_Y as f32)
    };
    let mut court_moved = c.clone();
    let lifted = (0..c.items.len() as u32).filter(|&i| court_level(i)).filter(|&i| court_moved.raise_item(i, 1.0));
    assert_eq!(lifted.count(), 23);
    assert!(close(court_y(&court_moved), COURT_FLOOR_Y), "{:?}", court_y(&court_moved));
    let mut own = starter();
    let body = own.items[0].rows.iter_mut().find(|(c, _)| *c == RigidBody::ID).unwrap();
    let mut b: RigidBody = bytemuck::pod_read_unaligned(&body.1);
    b.kind = body_kind::STATIC;
    body.1 = bytemuck::bytes_of(&b).to_vec();
    assert!(has_ground(&own) && court_y(&own).is_none());
    assert_eq!((home::ground_y(&own), home::floor_top(&own)), (0.0, -home::FLOOR_UNDER));
    let h = home_on(line(), 7, BlobStore::default(), Pos::ORIGIN, &c).expect("the home");
    assert!(close(h.world.court_y(), COURT_FLOOR_Y), "{:?}", h.world.court_y());
    let bare = home_on(line(), 7, BlobStore::default(), Pos::ORIGIN, &starter()).unwrap();
    assert_eq!(bare.world.court_y(), None);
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
    assert_eq!(tops.len(), 3, "the courtyard's root, the arrival marker and the ambience");
    assert_eq!(name_of(&c, &c.items[tops[0] as usize]), ROOT);
    assert!(row_of::<RigidBody>(&c.items[tops[0] as usize]).is_none(), "the root is no body: its pieces are");
    assert_eq!(name_of(&c, &c.items[tops[1] as usize]), ARRIVAL);
    let pieces: Vec<u32> = (0..c.items.len() as u32).filter(|&i| c.items[i as usize].parent == Some(tops[0])).collect();
    assert_eq!(pieces.len(), 100);
    let mut blobs = std::collections::BTreeSet::new();
    for (k, &top) in pieces.iter().enumerate() {
        let piece = &PIECES[k];
        let item = &c.items[top as usize];
        assert_eq!(name_of(&c, item), piece.name);
        let body = row_of::<RigidBody>(item);
        let children: Vec<&Item> = c.items.iter().filter(|i| i.parent == Some(top)).collect();
        assert_eq!(children.len(), piece.parts().len(), "{}", piece.name);
        for (child, part) in children.iter().zip(piece.parts()) {
            assert_eq!(name_of(&c, child), part.material);
            let shape = row_of::<Collider>(child).unwrap();
            assert_eq!(shape.kind, shape_kind::MESH);
            assert_eq!(shape.size, half_extents(part.blob));
            assert_eq!(c.blobs[&shape.mesh.hash], part.blob);
            blobs.insert(shape.mesh.hash);
            assert_eq!(row_of::<Standard>(child).unwrap().color, part.colour);
            // A solid piece is one static body; the pond's colliding parts each carry their own.
            let own = row_of::<RigidBody>(child);
            match body {
                Some(b) => assert!(b.kind == body_kind::STATIC && own.is_none(), "{}", piece.name),
                None => assert_eq!(own.map(|b| b.kind), part.collides.then_some(body_kind::STATIC), "{}", piece.name),
            }
        }
        assert_eq!(body.is_none(), piece.name == "pond_water", "{}", piece.name);
    }
    // m8's second-terrace centre plot and third-terrace mid plot are the same mesh, byte for byte (their two parts).
    assert_eq!(blobs.len(), 39, "39 model primitives and the basin's two parts, two shared, each stored once");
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
    assert_eq!(w.content_roots(&h.scenery).len(), 3, "the courtyard, the arrival marker and the ambience");
    // The courtyard is the ground: the floor lies under it, below the pond's basin floor, catching whatever a
    // removed piece no longer holds up.
    let floor_top = |w: &pe_world::World| {
        let f = find(w, home::names::FLOOR).expect("a floor");
        let t = w.store().get::<pe_sim::Transform>(f).expect("placed");
        let half = w.store().get::<Collider>(f).expect("a box").size[1];
        (t.root_pos().expect("a root") - Pos::ORIGIN).0[1] + f64::from(half)
    };
    // The basin floor is in the pond's frame, so both are measured from the court floor.
    assert!((floor_top(w) - (COURT_FLOOR_Y - home::FLOOR_UNDER)).abs() < 1e-9);
    assert!(-home::FLOOR_UNDER < f64::from(BASIN_FLOOR_Y));
    assert!((home::ground_y(&c) - COURT_FLOOR_Y).abs() < 1e-6, "the court floor, as the model's f32");
    assert_eq!(home::ground_y(&starter()), 0.0);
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
    assert_eq!(c.tops().count(), starter().tops().count() + 3);
    assert_eq!(c.items[..before], starter().items[..]);
    let decoded = Content::decode(&c.encode()).expect("the appended content is well formed");
    assert_eq!(decoded, c);
    assert!(has_ground(&c));
    let h = home_on(line(), 7, BlobStore::default(), Pos::ORIGIN, &c).expect("the home");
    assert_eq!(h.world.content_roots(&h.scenery).len(), starter().tops().count() + 3);
}

/// The home's ambience (the home ambience item; world-model.md 3.2): a new courtyard brings one object, named
/// [`AMBIENCE`], at the court's centre on its floor, holding the dawn generator's `Sound` row at its reference mix over
/// [`AMBIENCE_RADIUS`], valid as an edit would need it. It draws nothing (no `Collider`, no `Renderer`) and is no body,
/// so the court is read without it; built into a home, its row is in the world as written.
#[test]
fn a_new_courtyard_brings_the_dawn_ambience_at_its_court_s_centre() {
    use pe_world::components::{Sound, sound_flags, sound_gen};
    let s = dawn_sound();
    assert_eq!(s.invalid_field(), None, "an edit would write it");
    assert_eq!((s.generator, s.flags, s.gain, s.radius), (sound_gen::DAWN_V8, sound_flags::ENABLED, 1.0, 24.0));
    assert_eq!(s.params, [1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let c = courtyard();
    let amb = c.tops().last().unwrap();
    let item = &c.items[amb as usize];
    assert_eq!(name_of(&c, item), AMBIENCE);
    assert_eq!(row_of::<Sound>(item), Some(s));
    assert!(row_of::<Collider>(item).is_none() && row_of::<Standard>(item).is_none(), "invisible by default");
    assert!(
        row_of::<RigidBody>(item).is_none() && !c.items.iter().any(|i| i.parent == Some(amb)),
        "no body, no children"
    );
    assert_eq!(c.top_view(amb).unwrap().pos, [0.0, COURT_FLOOR_Y, 0.0], "the court's centre, on its floor");
    let alone = dawn_ambience(-2.6);
    assert_eq!(alone.items.len(), 1);
    assert_eq!(alone.top_view(0).unwrap().pos, [0.0, -2.6, 0.0]);
    assert_eq!(court_y(&alone), None, "no courtyard piece: it says nothing of the court");
    const { assert!(AMBIENCE_RADIUS > 19.7, "every ring within it") };
    let h = home_on(line(), 7, BlobStore::default(), Pos::ORIGIN, &c).expect("the home");
    let id = pe_world::preset::find(&h.world, AMBIENCE).expect("in the world");
    assert_eq!(h.world.store().get::<Sound>(id), Some(&s));
}
