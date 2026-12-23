//! What a root says of the bodies, read from a saved state alone ([`GroupedImage::body_rows_since`]), is what the world
//! that saved it says, and only the bodies of groups that changed are hashed (Isolation Invariance).

use std::collections::BTreeMap;

use pe_physics::{
    BodyDesc, BodyKind, BodyRow, Geometry, GroupedImage, Keyframe, ObjectId, PhysicsConfig, PhysicsWorld, Push,
    ShapeDesc, digests_taken,
};

const DT: f32 = 1.0 / 60.0;

fn oid(n: u32) -> ObjectId {
    ObjectId::from_u128(u128::from(n.wrapping_mul(0x9e37_79b1)) << 64 | u128::from(n + 1))
}

fn add(pw: &mut PhysicsWorld, n: u32, kind: BodyKind, half: [f32; 3], at: [f64; 3]) {
    let shape = ShapeDesc::new(Geometry::Box { half_extents: half }).with_density(1.0);
    pw.add_body(oid(n), &BodyDesc::new(kind, at).with_shape(shape)).unwrap();
}

/// A floor, and `stacks` stacks of three cubes far apart: stack `s` holds the bodies `10 s + 1` to `10 s + 3`.
fn stacks(stacks: u32) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    add(&mut pw, 0, BodyKind::Static, [400.0, 1.0, 400.0], [0.0, -1.0, 0.0]);
    for s in 0..stacks {
        for i in 0..3 {
            let (x, z) = (f64::from(s % 40) * 5.0 - 100.0, f64::from(s / 40) * 5.0 - 100.0);
            add(&mut pw, 10 * s + 1 + i, BodyKind::Dynamic, [0.4; 3], [x, 0.41 + 0.81 * f64::from(i), z]);
        }
    }
    pw
}

fn steps(pw: &mut PhysicsWorld, n: u32) {
    (0..n).for_each(|_| pw.step(DT).unwrap());
}

fn grouped(k: &Keyframe) -> &GroupedImage {
    let Keyframe::Grouped(g) = k else { panic!("a whole keyframe") };
    g
}

/// The world saved by group, however much of it moves.
fn save(pw: &mut PhysicsWorld, prev: Option<&Keyframe>) -> Keyframe {
    Keyframe::Grouped(pw.save_grouped(prev.map(grouped)).unwrap().0)
}

/// What the world itself says of each body.
fn of_world(pw: &PhysicsWorld) -> BTreeMap<ObjectId, BodyRow> {
    let row = |(id, digest)| {
        let (linear, angular) = pw.velocity(id).unwrap();
        let sleep_time = pw.raw().bodies[(pw.body_id(id).unwrap().index1 - 1) as usize].sleep_time;
        let (awake, player) = (pw.is_awake(id).unwrap(), pw.is_player(id));
        (id, BodyRow { linear, angular, awake, sleep_time, digest, player })
    };
    pw.body_digests().unwrap().into_iter().map(row).collect()
}

/// Going round by [`GroupedImage::bodies_after`], each body once and with the row the whole list has for it.
#[test]
fn the_bodies_one_after_another_are_all_of_them() {
    let mut pw = stacks(9);
    steps(&mut pw, 30);
    let key = save(&mut pw, None);
    let image = grouped(&key);
    let all: BTreeMap<ObjectId, Option<BodyRow>> = image.body_rows_since(None).into_iter().collect();
    let (mut at, mut seen) = (None, Vec::<ObjectId>::new());
    loop {
        let some = image.bodies_after(at, 5);
        seen.extend(&some);
        at = some.last().copied();
        if some.len() < 5 {
            break;
        }
    }
    assert_eq!(seen, all.keys().copied().collect::<Vec<_>>(), "each once, in order, the floor among them");
    assert!(all.iter().all(|(&id, row)| image.body_row(id) == *row));
    assert_eq!(image.body_row(oid(9_999)), None);
}

/// Red with a contact's covered side turned round, a sleeping body read as awake, a gone body kept, or a static left out.
#[test]
fn a_saved_state_s_rows_are_its_world_s_and_the_changed_ones_bring_an_older_state_s_up_to_it() {
    let mut pw = stacks(12);
    steps(&mut pw, 10);
    let (mut last, mut kept): (Option<Keyframe>, BTreeMap<ObjectId, BodyRow>) = (None, BTreeMap::new());
    let mut seen = [0usize; 3];
    for round in 0..40u32 {
        match round {
            // A push topples a stack, a body goes, one comes, a wall comes and goes.
            16 => pw.push(oid(23), Push::Impulse([1.5, 0.0, 0.3])).unwrap(),
            18 => pw.remove_body(oid(33)).unwrap(),
            20 => add(&mut pw, 9001, BodyKind::Dynamic, [0.3; 3], [-97.0, 3.0, -97.5]),
            22 => add(&mut pw, 9002, BodyKind::Static, [0.2, 1.0, 2.0], [-98.0, 1.0, -100.0]),
            30 => pw.remove_body(oid(9002)).unwrap(),
            _ => {}
        }
        steps(&mut pw, 6);
        let key = save(&mut pw, last.as_ref());
        let (image, want) = (grouped(&key), of_world(&pw));
        let all: BTreeMap<_, _> = image.body_rows_since(None).into_iter().map(|(id, r)| (id, r.unwrap())).collect();
        assert_eq!(all, want, "round {round}: the whole state's rows");
        assert_eq!(image.physics_hash().unwrap(), pw.physics_hash().unwrap(), "round {round}: the physics hash");
        for (id, row) in image.body_rows_since(last.as_ref().map(grouped)) {
            seen[usize::from(row.is_none())] += 1;
            match row {
                Some(row) => drop(kept.insert(id, row)),
                None => drop(kept.remove(&id)),
            }
        }
        assert_eq!(kept, want, "round {round}: the older rows with the changed ones put in");
        seen[2] = want.values().filter(|r| r.awake).count();
        last = Some(key);
    }
    assert!(seen[0] > 40 && seen[1] == 2 && seen[2] == 0, "bodies moved, two went, all rest at the end: {seen:?}");
}

/// Red with a group's rows made anew each time.
#[test]
fn a_saved_state_hashes_only_what_moved_however_many_bodies_rest() {
    let hashed = |n: u32| {
        let mut pw = stacks(n);
        steps(&mut pw, 240);
        assert_eq!(pw.awake_body_count(), 0, "at rest");
        let first = save(&mut pw, None);
        let before = digests_taken();
        assert_eq!(grouped(&first).body_rows_since(None).len(), 3 * n as usize + 1);
        let all = digests_taken() - before;
        // The top cube of one stack is pushed: its stack is one group.
        pw.push(oid(3), Push::Impulse([0.1, 0.0, 0.0])).unwrap();
        steps(&mut pw, 6);
        let second = save(&mut pw, Some(&first));
        let before = digests_taken();
        let rows = grouped(&second).body_rows_since(None);
        assert_eq!(rows.len(), 3 * n as usize + 1);
        let again = digests_taken() - before;
        let changed = grouped(&second).body_rows_since(Some(grouped(&first))).len();
        assert_eq!(digests_taken() - before, again, "asked once more: nothing is hashed");
        (all, again, changed)
    };
    assert_eq!(hashed(20), (61, 3, 3));
    assert_eq!(hashed(400), (1201, 3, 3));
}

/// A body that was made after a state was saved and is gone again has no trace in that state, in the last one saved, or among
/// the bodies there are: what changed since that state names it all the same, in the world itself and in a copy built from the
/// state. Red with only the states compared.
#[test]
fn a_body_that_came_and_went_is_named_among_what_changed() {
    let mut pw = stacks(6);
    steps(&mut pw, 200);
    let key = save(&mut pw, None);
    let mut copy = PhysicsWorld::from_keyframe_with(PhysicsConfig::engine(), &key, &pw.registry_snapshot()).unwrap();
    for w in [&mut pw, &mut copy] {
        assert_eq!(w.changed_from(&key).map(|c| c.contains(&oid(900))), Some(false));
        add(w, 900, BodyKind::Dynamic, [0.4; 3], [50.0, 30.0, 50.0]);
        steps(w, 3);
        w.remove_body(oid(900)).unwrap();
        // It takes the marks along.
        let _ = save(w, Some(&key));
        steps(w, 2);
        let changed = w.changed_from(&key).expect("known");
        assert!(changed.contains(&oid(900)), "{} named", changed.len());
        assert!(changed.len() <= 2, "and nothing that rests: {}", changed.len());
    }
}
