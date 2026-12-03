//! The proxy-move log's rows (re-solve step 4, L4 piece 5's ghost boxes): one per shape whose fat box changed, named
//! by (object, place) and sorted by them, so neither the broad phase's traversal order nor a body's shape order
//! decides a ghost; a new body's first boxes included; and a removal row for each body removed while the log is on, so
//! a ghost's lifetime can be read from the log.
//!
//! Run: cargo test -p pe-physics --test shape_moves

mod common;

use common::DT;
use pe_physics::{BodyDesc, BodyKind, Geometry, ObjectId, PhysicsConfig, PhysicsWorld, ShapeDesc, ShapeMove};

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

/// A dumbbell: two 0.2 m balls 0.6 m apart on one body, falling from `y`.
fn dumbbell(y: f64) -> BodyDesc {
    let ball = |x: f32| ShapeDesc::new(Geometry::Sphere { center: [x, 0.0, 0.0], radius: 0.2 }).with_density(1.0);
    BodyDesc::new(BodyKind::Dynamic, [0.0, y, 0.0]).with_shape(ball(-0.3)).with_shape(ball(0.3))
}

/// A floor, then the bodies in an order that differs from their ids': 50 before 30 (a dumbbell each) and the ball 20.
fn world() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let floor = BodyDesc::new(BodyKind::Static, [0.0, -0.5, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [30.0, 0.5, 30.0] }));
    pw.add_body(oid(100), &floor).unwrap();
    let mut far = dumbbell(3.0);
    far.position[0] = 4.0;
    pw.add_body(oid(50), &far).unwrap();
    pw.add_body(oid(30), &dumbbell(2.0)).unwrap();
    let ball = BodyDesc::new(BodyKind::Dynamic, [-4.0, 1.0, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.2 }).with_density(1.0));
    pw.add_body(oid(20), &ball).unwrap();
    pw
}

fn key(m: &ShapeMove) -> (ObjectId, u32) {
    (m.object, m.place)
}

#[test]
fn the_rows_name_each_shape_by_its_place_in_key_order() {
    let mut pw = world();
    pw.set_moves(true);
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..40 {
        pw.step(DT).unwrap();
        let rows = pw.take_moves();
        let keys: Vec<_> = rows.iter().map(key).collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted, "a frame's rows in (object, place) order");
        for m in &rows {
            assert!(m.bounds.is_some(), "no removal without one: {m:?}");
            assert!(m.place >= 1, "a keyed shape's place counts from 1: {m:?}");
        }
        seen.extend(keys);
    }
    // Both shapes of each falling dumbbell moved, and the ball's one.
    for want in [(oid(20), 1), (oid(30), 1), (oid(30), 2), (oid(50), 1), (oid(50), 2)] {
        assert!(seen.contains(&want), "{want:?} moved: {seen:?}");
    }
}

#[test]
fn a_removed_body_leaves_a_removal_row_and_a_new_one_its_first_boxes() {
    let mut pw = world();
    pw.set_moves(true);
    for _ in 0..5 {
        pw.step(DT).unwrap();
    }
    pw.take_moves();
    pw.remove_body(oid(30)).unwrap();
    let mut late = dumbbell(1.0);
    late.position[2] = 3.0;
    pw.add_body(oid(40), &late).unwrap();
    pw.step(DT).unwrap();
    let rows = pw.take_moves();
    assert!(
        rows.contains(&ShapeMove { object: oid(30), place: 0, bounds: None }),
        "the removed body's removal row: {rows:?}"
    );
    assert!(rows.iter().all(|m| m.object != oid(30) || m.place == 0), "no box for a removed body: {rows:?}");
    for place in [1, 2] {
        assert!(
            rows.iter().any(|m| m.object == oid(40) && m.place == place && m.bounds.is_some()),
            "the new body's shape {place}'s first box: {rows:?}"
        );
    }
    // Off, a removal leaves nothing behind for the next time the log is on.
    pw.set_moves(false);
    pw.remove_body(oid(40)).unwrap();
    pw.set_moves(true);
    pw.step(DT).unwrap();
    assert!(pw.take_moves().iter().all(|m| m.bounds.is_some()), "no removal row from while the log was off");
}

/// A grouped keyframe's shape tree boxes (the ghosts at K) are what the move log gives each shape through the next
/// frame: a row is noted at a step's pair update (when Box3D's pair test reads the box), so the boxes a step's end
/// enlarged come as the next frame's rows. The log from the bodies' creation on, replayed through K + 1, ends at K's
/// keyframe's boxes.
#[test]
fn a_grouped_keyframe_s_tree_boxes_are_the_move_log_s_through_the_next_frame() {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    pw.set_moves(true);
    let floor = BodyDesc::new(BodyKind::Static, [0.0, -0.5, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [30.0, 0.5, 30.0] }));
    pw.add_body(oid(100), &floor).unwrap();
    pw.add_body(oid(30), &dumbbell(2.0)).unwrap();
    let mut far = dumbbell(1.0);
    far.position[0] = 4.0;
    pw.add_body(oid(50), &far).unwrap();
    // A grouped keyframe rests on a whole one under the same statics.
    let (base, _) = pw.save_keyframe(None, 0.0).unwrap();
    let mut last = std::collections::BTreeMap::new();
    let mut note = |rows: Vec<ShapeMove>| {
        for m in rows {
            last.insert(key(&m), m.bounds.expect("no removal"));
        }
    };
    for _ in 0..30 {
        pw.step(DT).unwrap();
        note(pw.take_moves());
    }
    let (key_k, _) = pw.save_keyframe(Some(&base), 0.0).unwrap();
    pw.step(DT).unwrap();
    note(pw.take_moves());
    let boxes = key_k.shape_tree_boxes().expect("a grouped keyframe");
    let from_key: std::collections::BTreeMap<_, _> = boxes.iter().map(|&(id, place, b)| ((id, place), b)).collect();
    assert_eq!(from_key.len(), 4, "two dumbbells' shapes: {from_key:?}");
    assert_eq!(from_key, last, "the keyframe's tree boxes are the log's through the next frame");
}

/// A restore starts the move log over (@vdw-physics's review probe, kept as the red): rows and removal rows of the
/// history it replaced are gone, through a whole image, a keyframe and a grouped restore alike.
#[test]
fn a_restore_leaves_no_rows_of_the_replaced_history() {
    for how in ["image", "keyframe", "groups"] {
        let mut pw = world();
        let (base, _) = pw.save_keyframe(None, 0.0).unwrap();
        pw.set_moves(true);
        pw.step(DT).unwrap();
        let _ = pw.take_moves();
        let live = pw.save_image().unwrap();
        let (key, _) = pw.save_keyframe(Some(&base), 0.0).unwrap();
        // A scratch history: a removal and steps, then the live state back.
        pw.remove_body(oid(30)).unwrap();
        for _ in 0..20 {
            pw.step(DT).unwrap();
        }
        match how {
            "image" => pw.restore_image(&live).unwrap(),
            "keyframe" => pw.restore_keyframe(&key).unwrap(),
            _ => {
                let pe_physics::Keyframe::Grouped(g) = &key else { panic!("a grouped keyframe") };
                let leasts: Vec<ObjectId> = g.groups.keys().copied().collect();
                pw.restore_groups(g, &leasts).unwrap();
            }
        }
        let leaked = pw.take_moves();
        assert!(leaked.is_empty(), "{how}: rows of the replaced history after a restore: {leaked:?}");
    }
}

/// A scratch region with the logs suspended logs no moves, and the rows logged before it come back with the log.
#[test]
fn a_suspended_log_takes_no_scratch_rows() {
    let run = |scratch: bool| {
        let mut pw = world();
        pw.set_moves(true);
        pw.step(DT).unwrap();
        pw.take_moves();
        for _ in 0..10 {
            pw.step(DT).unwrap();
        }
        if scratch {
            let live = pw.save_image().unwrap();
            let log = pw.suspend_couplings();
            pw.remove_body(oid(30)).unwrap();
            for _ in 0..5 {
                pw.step(DT).unwrap();
            }
            pw.restore_image(&live).unwrap();
            pw.resume_couplings(log);
        }
        pw.take_moves()
    };
    let plain = run(false);
    assert!(!plain.is_empty());
    assert_eq!(run(true), plain, "the live rows from before the region, and none of the region's");
}
