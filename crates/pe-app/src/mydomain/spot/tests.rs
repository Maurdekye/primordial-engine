use pe_sim::Transform;
use pe_world::content::Builder;
use pe_world::edit::Row;
use pe_world::preset::courtyard::{ARRIVAL_AT, COURT_FLOOR_Y, courtyard};

use super::*;

fn row<T: Component>(v: T) -> Row {
    let mut store = SimStore::new(Arc::new(engine_registry()), 0);
    let id = ObjectId::from_u128(1);
    store.create(id).unwrap();
    store.insert(id, v).unwrap();
    Row { component: T::ID, instance: 0, bytes: store.get_raw(T::ID, id).unwrap().to_vec() }
}

fn cube(half: [f32; 3], at: [f64; 3], body: Body) -> Content {
    let mut b = Builder::default();
    let shape = Shape { kind: shape_kind::BOX, density: 300.0, size: half, ..Shape::default() };
    b.top(&[row(Transform::local(at)), row(shape), row(body)], "Crate");
    b.finish()
}

fn put(home: &mut Content, piece: &Content, at: [f64; 3]) {
    let top = home.items.len() as u32;
    home.append(piece);
    let y = home.top_view(top).unwrap().pos[1];
    assert!(home.move_top(top, at[0], at[2]) && home.raise_top(top, at[1] - y));
}

/// The user's rule on the shipped home, for 200 crates of many sizes kept one after another: each stands on one level
/// everywhere under it (sampled far more finely than the search does), out of the pond, clear of every crate before it, of
/// every bench and of where players arrive, and on ground a player can reach, never the hidden floor under the court.
#[test]
fn two_hundred_kept_crates_stand_level_and_clear() {
    let mut home = courtyard();
    let scene = Scene::of(&home);
    let tris: Vec<&Tri> = scene.tris.iter().collect();
    let mut placed: Vec<([f64; 3], DVec3)> = Vec::new();
    let mut sizes = Draw(7);
    for k in 0..200 {
        let half = [0.05 + 0.6 * sizes.unit(), 0.05 + 0.6 * sizes.unit(), 0.05 + 0.6 * sizes.unit()];
        let piece = cube(half.map(|h| h as f32), [0.0, 9.0, 0.0], Body::DYNAMIC_DEFAULT);
        let h = DVec3::from_array(half.map(|h| f64::from(h as f32)));
        let at = find(&home, &piece, None);
        let ground = at[1] - h.y;
        assert!(ground > COURT_FLOOR_Y - LEVEL, "crate {k} is under the court: {at:?}");
        for i in 0..=8 {
            for j in 0..=8 {
                let (x, z) = (at[0] + h.x * (f64::from(i) / 4.0 - 1.0), at[2] + h.z * (f64::from(j) / 4.0 - 1.0));
                let y = standable(&tris, x, z, HEADROOM);
                assert!(y.is_some_and(|y| (y - ground).abs() < 2.0 * LEVEL), "crate {k} at {at:?}, {x} {z}: {y:?}");
            }
        }
        let gap = |c: [f64; 3], half: DVec3| {
            let d = [0, 1, 2].map(|a| (at[a] - c[a]).abs() - h[a] - half[a]);
            d[0].max(d[1]).max(d[2])
        };
        for (n, (c, half)) in placed.iter().enumerate() {
            assert!(gap(*c, *half) > GAP - 1e-6, "crates {k} and {n}: {at:?} {c:?}");
        }
        assert!(gap(ARRIVAL_AT, DVec3::ZERO).max(0.0) > 0.7, "crate {k} is where players arrive: {at:?}");
        assert!(at[0].hypot(at[2]) + h.x.hypot(h.z) > 1.9, "crate {k} is in the pond: {at:?}");
        put(&mut home, &piece, at);
        placed.push((at, h));
    }
    let near = placed.iter().filter(|(at, _)| at[0].hypot(at[2]) < 22.0).count();
    assert!(near > 60, "most early crates are among the terraces: {near}");
    // Their places differ: a random draw, not a row.
    let columns: std::collections::BTreeSet<i64> = placed.iter().map(|(at, _)| (at[0] * 100.0) as i64).collect();
    assert!(columns.len() > 150, "{}", columns.len());
}

#[test]
fn the_same_object_in_the_same_home_gets_the_same_place() {
    let (home, piece) = (courtyard(), cube([0.2; 3], [0.0; 3], Body::DYNAMIC_DEFAULT));
    let at = find(&home, &piece, None);
    assert_eq!(find(&home, &piece, None), at);
    let mut more = home.clone();
    put(&mut more, &piece, at);
    assert_ne!(find(&more, &piece, None), at);
}

/// "If you are precise, you can choose where": the place itself when the object fits there, else the closest that does.
#[test]
fn a_chosen_place_is_kept_or_the_closest_that_fits() {
    let (mut home, piece) = (courtyard(), cube([0.2; 3], [0.0; 3], Body::DYNAMIC_DEFAULT));
    let open = [40.0, -31.0];
    let at = find(&home, &piece, Some(open));
    assert_eq!([at[0], at[2]], open);
    assert!((at[1] - 0.2).abs() < 1e-6, "on the platform, at the origin's height: {at:?}");
    put(&mut home, &piece, at);
    let beside = find(&home, &piece, Some(open));
    let moved = (beside[0] - open[0]).hypot(beside[2] - open[1]);
    assert!(moved > 0.4 + GAP - 1e-6 && moved < 1.6, "{beside:?}");
    // Tossed at the pond: beside it.
    let pond = find(&home, &piece, Some([0.0, 0.0]));
    let r = pond[0].hypot(pond[2]);
    assert!(r > 1.9 && r < 4.0, "{pond:?}");
}

#[test]
fn a_ceiling_a_box_and_a_crate_s_top_are_each_read_right() {
    let floor = Content::default();
    assert_eq!(ground_at(&floor, 3.0, 3.0), Some(0.0), "the plain floor");
    // A roof with headroom under it: the ground stays the floor, not the roof.
    let roof = cube([2.0, 0.1, 2.0], [0.0, 2.6, 0.0], Body::STATIC_DEFAULT);
    assert!((ground_at(&roof, 0.5, 0.3).unwrap() - floor_top(&roof)).abs() < 1e-6);
    // One too low to stand under: its top.
    let low = cube([2.0, 0.1, 2.0], [0.0, 1.0, 0.0], Body::STATIC_DEFAULT);
    assert!((ground_at(&low, 0.5, 0.3).unwrap() - 1.1).abs() < 1e-6);
    // A block standing on the floor, its foot level with it: its top, never its inside.
    let foot = floor_top(&low);
    let block = cube([1.0, 1.5, 1.0], [0.0, foot + 1.5, 0.0], Body::STATIC_DEFAULT);
    assert!((ground_at(&block, 0.2, 0.1).unwrap() - (foot + 3.0)).abs() < 1e-6);
    // A loose crate's flat top isn't ground, and nothing is put on it.
    let mut home = Content::default();
    put(&mut home, &cube([1.0, 0.5, 1.0], [0.0; 3], Body::DYNAMIC_DEFAULT), [5.0, 0.5, 5.0]);
    let at = find(&home, &cube([0.1; 3], [0.0; 3], Body::DYNAMIC_DEFAULT), Some([5.0, 5.0]));
    assert!((at[1] - 0.1).abs() < 1e-6 && (at[0] - 5.0).abs().max((at[2] - 5.0).abs()) > 1.1, "{at:?}");
}

/// With no room anywhere the search still ends: the object goes on top of what is there.
#[test]
fn a_full_home_puts_it_on_top() {
    let mut home = Content::default();
    put(&mut home, &cube([200.0, 1.0, 200.0], [0.0; 3], Body::DYNAMIC_DEFAULT), [0.0, 1.0, 0.0]);
    let at = find(&home, &cube([0.25; 3], [0.0; 3], Body::DYNAMIC_DEFAULT), None);
    assert!((at[1] - 2.25).abs() < 1e-6, "{at:?}");
}

/// Boxes saved with a huge size, still or loose, or with one that is no number: the object goes to the floor, never to a
/// height the world can't hold.
#[test]
fn a_box_of_no_real_size_never_sends_it_out_of_the_world() {
    let piece = cube([0.25; 3], [0.0; 3], Body::DYNAMIC_DEFAULT);
    for body in [Body::STATIC_DEFAULT, Body::DYNAMIC_DEFAULT] {
        let home = cube([1e30; 3], [0.0; 3], body);
        for wanted in [None, Some([3.0, 3.0])] {
            let at = find(&home, &piece, wanted);
            assert!((at[1] - floor_top(&home) - 0.25).abs() < 1e-6, "{at:?}");
        }
        let broken = cube([f32::NAN, 1.0, 1.0], [0.0; 3], body);
        assert_eq!(Scene::of(&broken).tris.len(), 12, "the plain floor's only");
        let at = find(&broken, &piece, None);
        assert!((at[1] - floor_top(&broken) - 0.25).abs() < 1e-6, "{at:?}");
    }
}

#[test]
fn a_broken_mesh_blob_is_no_ground_and_no_panic() {
    let whole = pe_world::preset::courtyard::MESHES[0].1[0].blob;
    assert!(triangles(whole).is_some());
    for cut in 0..whole.len().min(400) {
        assert!(triangles(&whole[..cut]).is_none(), "cut at {cut}");
    }
    let mut bad = whole.to_vec();
    let end = bad.len();
    bad[end - 4..].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(triangles(&bad).is_none(), "a corner past the vertices");
    // A corner that is no number: the whole mesh is left out, and the place stays a finite one, on top of a full home too.
    let piece = cube([0.25; 3], [0.0; 3], Body::DYNAMIC_DEFAULT);
    for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut bad = whole.to_vec();
        for at in (8..44).step_by(4) {
            bad[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        let mut b = Builder::default();
        let mesh = b.blob(&bad);
        let shape = Shape { kind: shape_kind::MESH, density: 1.0, size: [1.0; 3], mesh, ..Shape::default() };
        b.top(&[row(Transform::local([0.0; 3])), row(shape), row(Body::STATIC_DEFAULT)], "Broken");
        let mut home = b.finish();
        assert!(Scene::of(&home).tris.len() == 12, "the plain floor's only: {v}");
        put(&mut home, &cube([200.0, 1.0, 200.0], [0.0; 3], Body::DYNAMIC_DEFAULT), [0.0, 1.0, 0.0]);
        let at = find(&home, &piece, None);
        assert!((at[1] - 2.25).abs() < 1e-6, "{v}: {at:?}");
    }
}

/// A mirrored object still faces out: its top is ground, its inside is not.
#[test]
fn a_mirrored_box_is_read_as_a_box() {
    let mut b = Builder::default();
    let shape = Shape { kind: shape_kind::BOX, density: 300.0, size: [1.0, 0.5, 1.0], ..Shape::default() };
    let t = Transform { scale: [-1.0, 1.0, 1.0], ..Transform::local([0.0, 0.5, 0.0]) };
    b.top(&[row(t), row(shape), row(Body::STATIC_DEFAULT)], "Mirrored");
    let y = ground_at(&b.finish(), 0.2, 0.3).unwrap();
    assert!((y - 1.0).abs() < 1e-6, "{y}");
}

/// (Timing, by hand) A home holding far more triangles than the shipped one.
#[test]
#[ignore = "a timing, run by hand in release"]
fn a_heavy_home_is_searched_in_time() {
    let mut home = courtyard();
    for _ in 0..200 {
        home.append(&courtyard());
    }
    let from = std::time::Instant::now();
    let at = find(&home, &cube([0.2; 3], [0.0; 3], Body::DYNAMIC_DEFAULT), None);
    println!("{} triangles: {:?}, {at:?}", Scene::of(&home).tris.len(), from.elapsed());
}
