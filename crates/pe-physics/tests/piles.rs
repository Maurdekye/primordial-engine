//! A pile put back from a file's rows is the pile that was saved, in a world built anew ([`PhysicsWorld::put_piles`]).

use std::collections::BTreeMap;

use pe_core::{Offset, Pos};
use pe_physics::{
    BodyDesc, BodyKind, Geometry, GroupedImage, JointDesc, JointKey, Mesh, ObjectId, PhysicsConfig, PhysicsWorld,
    PileRefusal, PileRows, Push, ShapeDesc,
};

const DT: f32 = 1.0 / 60.0;
const FLOOR: ObjectId = ObjectId::from_u128(1);

type Things = BTreeMap<ObjectId, BodyDesc>;

fn oid(n: u32) -> ObjectId {
    let mix = |mut z: u64| {
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    let n = u64::from(n) + 1;
    ObjectId::from_u128((u128::from(mix(n.wrapping_mul(0x9e37_79b9_7f4a_7c15))) << 64) | u128::from(n))
}

/// In [0, 1).
fn rand(seed: u32, k: u32) -> f64 {
    f64::from((oid(seed.wrapping_mul(7919).wrapping_add(k)).to_u128() >> 96) as u32) / 4_294_967_296.0
}

fn cube(at: [f64; 3]) -> BodyDesc {
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(100.0);
    BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)
}

/// With what brings a round thing to rest.
trait Rolling {
    fn rolling(self) -> Self;
}
impl Rolling for ShapeDesc {
    fn rolling(self) -> ShapeDesc {
        ShapeDesc { rolling_resistance: 0.2, ..self }
    }
}

fn floor() -> BodyDesc {
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [100.0, 1.0, 100.0] });
    BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(shape)
}

/// The same made of two triangles, 40 m wide.
fn mesh_floor() -> BodyDesc {
    let v = [[-20.0, 0.0, -20.0], [20.0, 0.0, -20.0], [20.0, 0.0, 20.0], [-20.0, 0.0, 20.0]];
    let mesh = Mesh::new(&v, &[[0, 2, 1], [0, 3, 2]]).unwrap();
    let shape = ShapeDesc::new(Geometry::Mesh { mesh, scale: [1.0; 3], both_sides: false });
    BodyDesc::new(BodyKind::Static, [0.0; 3]).with_shape(shape)
}

/// `n` cubes on one another, each up to `by` / 2 off the middle, on a floor. At negative x and z, where the world's cells
/// round a place.
fn tower(n: u32, seed: u32, by: f64) -> Things {
    let at = |k: u32| [-3.3 + by * (rand(seed, k) - 0.5), 0.4 + 0.8 * f64::from(k), -7.1];
    (0..n).map(|k| (oid(k), cube(at(k)))).chain([(FLOOR, floor())]).collect()
}

/// Five by five and `n` high, dropped.
fn heap(n: u32) -> Things {
    let at = |n: u32| {
        let of = |k: u32, seed| f64::from(k) * 0.9 + 0.3 * rand(seed, n) - 9.0;
        [of(n % 5, 1), 0.5 + f64::from(n / 25), of(n / 5 % 5, 2)]
    };
    (0..25 * n).map(|k| (oid(k), cube(at(k)))).chain([(FLOOR, floor())]).collect()
}

fn build(things: &Things) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    things.iter().for_each(|(&id, d)| pw.add_body(id, d).unwrap());
    pw
}

/// To rest, at most a minute.
fn settle(pw: &mut PhysicsWorld) {
    let _ = (0..3600).find(|_| pw.step(DT).is_ok() && pw.awake_body_count() == 0);
}

fn saved(pw: &mut PhysicsWorld, before: Option<&GroupedImage>) -> GroupedImage {
    pw.save_grouped(before).unwrap().0
}

/// The things as a file says them: where they are, as the world's cells hold a place.
fn in_the_file(pw: &PhysicsWorld, things: &Things) -> Things {
    let held = |p: [f64; 3]| (Pos::ORIGIN.checked_add(Offset(p)).unwrap() - Pos::ORIGIN).0;
    let now = |(&id, d): (&ObjectId, &BodyDesc)| {
        let mut d = d.clone();
        let p = pw.pose(id).unwrap();
        (d.position, d.rotation) = (held(p.position), p.rotation);
        (id, d)
    };
    things.iter().map(now).collect()
}

/// `pw` closed and opened again, every pile put back.
fn reopen(pw: &mut PhysicsWorld, things: &Things) -> PhysicsWorld {
    let rows = saved(pw, None).piles_since(None, |_| true).rows;
    let mut new = build(&in_the_file(pw, things));
    let done = new.put_piles(&rows).unwrap();
    assert!(!done.is_empty() && done.iter().all(|d| d.is_ok()), "{done:?}");
    new
}

type Bits = ([u64; 3], [u32; 4], [u32; 3], [u32; 3], bool);
fn bits(pw: &PhysicsWorld, id: ObjectId) -> Bits {
    let (p, v) = (pw.pose(id).unwrap(), pw.velocity(id).unwrap());
    let f = |x: [f32; 3]| x.map(f32::to_bits);
    (p.position.map(f64::to_bits), p.rotation.map(f32::to_bits), f(v.0), f(v.1), pw.is_awake(id).unwrap())
}

fn differ(a: &PhysicsWorld, b: &PhysicsWorld, things: &Things) -> usize {
    things.keys().filter(|&&id| bits(a, id) != bits(b, id)).count()
}

/// The farthest any thing is in one from where it is in the other, in mm.
fn apart(a: &PhysicsWorld, b: &PhysicsWorld, things: &Things) -> f64 {
    let d = |id: &ObjectId| {
        let (a, b) = (a.pose(*id).unwrap().position, b.pose(*id).unwrap().position);
        (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f64>().sqrt() * 1000.0
    };
    things.keys().map(d).fold(0.0, f64::max)
}

/// Closed and opened before each of ten pushes, a pile ends where the one that was never closed does.
fn ten_times(name: &str, things: &Things, exact: bool) {
    let mut open = build(things);
    settle(&mut open);
    let mut again = reopen(&mut open, things);
    assert_eq!(again.awake_body_count(), 0, "{name} opens at rest");
    let start = build(&in_the_file(&open, things));
    let top = *things.iter().max_by(|a, b| a.1.position[1].total_cmp(&b.1.position[1])).unwrap().0;
    for k in 0..10 {
        let j = if k % 2 == 0 { 4.0 } else { -4.0 };
        for pw in [&mut open, &mut again] {
            pw.push(top, Push::Impulse([j, 0.0, 0.0])).unwrap();
            settle(pw);
        }
        again = reopen(&mut again, things);
        assert_eq!(again.awake_body_count(), 0, "{name} opens at rest");
    }
    let (moved, off, wrong) =
        (apart(&open, &start, things), apart(&open, &again, things), differ(&open, &again, things));
    println!("{name}: moved {moved:.1} mm; opened each time, {off:.4} mm from there, {wrong} not the same to the bit");
    assert!(moved < 200.0, "{name} stands: {moved}");
    assert!(if exact { off < 1e-6 } else { off < 20.0 }, "{name}: {off} mm off, {wrong} differ");
}

#[test]
fn a_pile_opens_as_if_it_had_never_been_closed() {
    ten_times("tower of 10", &tower(10, 1, 0.2), true);
    ten_times("tower of 20", &tower(20, 1, 0.2), true);
    ten_times("tower of 40", &tower(40, 7, 0.1), true);
    ten_times("dropped heap of 100", &heap(4), false);
}

/// Written, put back and written again, a pile at rest gives the same bytes, so that a home's first save writes nothing anew:
/// also where the things were made in another order than a file gives them, and where piles lie close but don't touch.
#[test]
fn an_opened_pile_is_written_the_same_again() {
    // Two slabs for a floor, both under the piles in the middle; two towers 5 cm apart; and all of it made last first.
    let other_half = ObjectId::from_u128(2);
    let halves = |mut t: Things| {
        for (id, x) in [(FLOOR, -103.3), (other_half, 96.7)] {
            let mut d = floor();
            d.position[0] = x;
            t.insert(id, d);
        }
        t
    };
    let mut close = tower(5, 1, 0.0);
    for k in 0..5 {
        close.insert(oid(50 + k), cube([-3.3, 0.4 + 0.8 * f64::from(k), -7.1 + 0.85]));
    }
    let worlds = [
        ("tower of 40", tower(40, 7, 0.1), 1),
        ("tower on two floors", halves(tower(10, 1, 0.2)), 1),
        ("two towers close by", close, 2),
        ("dropped heap of 100", heap(4), 1),
    ];
    for (name, things, piles) in worlds {
        let mut open = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        things.iter().rev().for_each(|(&id, d)| open.add_body(id, d).unwrap());
        settle(&mut open);
        assert_eq!(open.awake_body_count(), 0, "{name}");
        let first = saved(&mut open, None);
        let rows = first.piles_since(None, |_| true).rows;
        let largest = rows.iter().map(|r| r.members.len()).max().unwrap();
        println!(
            "{name}: {} piles, the largest of {largest}, the first on {} fixed things",
            rows.len(),
            rows[0].statics.len()
        );
        assert!(rows.len() >= piles, "{name}");
        if piles == 2 {
            assert_eq!(first.group_of(oid(0)).unwrap().members.len(), 10, "{name}: one group, as they lie so close");
        }
        assert!(
            name != "tower on two floors" || rows[0].statics == [FLOOR, other_half],
            "{name}: {:?}",
            rows[0].statics
        );
        let mut again = reopen(&mut open, &things);
        assert!(saved(&mut again, None).piles_since(None, |_| true).rows == rows, "{name}: not the same rows");
        for _ in 0..10 {
            again.step(DT).unwrap();
        }
        assert_eq!(again.awake_body_count(), 0, "{name} sleeps on");
        assert!(saved(&mut again, None).piles_since(None, |_| true).rows == rows, "{name}: not after ten steps");
    }
}

/// Other shapes, off-centre and more than one, on a mesh.
#[test]
fn a_pile_of_other_shapes_on_a_mesh_opens_too() {
    let v = |x: f32, z: f32| [x, 0.0, z];
    let mesh =
        Mesh::new(&[v(-60.0, -60.0), v(60.0, -60.0), v(60.0, 60.0), v(-60.0, 60.0)], &[[0, 2, 1], [0, 3, 2]]).unwrap();
    let ground = Geometry::Mesh { mesh, scale: [1.0; 3], both_sides: false };
    let mut things: Things =
        [(FLOOR, BodyDesc::new(BodyKind::Static, [0.0; 3]).with_shape(ShapeDesc::new(ground)))].into();
    for k in 0..5u32 {
        let at = [-20.0 + 3.0 * f64::from(k), 0.5, -20.0];
        // A slab under a cube with a knob, a ball beside them, and a rod across the cube.
        let slab = ShapeDesc::new(Geometry::Box { half_extents: [1.0, 0.1, 1.0] });
        let knob = ShapeDesc::new(Geometry::Box { half_extents: [0.1; 3] });
        things.insert(oid(4 * k), BodyDesc::new(BodyKind::Dynamic, at).with_shape(slab));
        let mut d = cube([at[0], at[1] + 0.6, at[2]]);
        d.shapes.push(ShapeDesc { geometry: Geometry::Sphere { center: [0.45, 0.0, 0.0], radius: 0.2 }, ..knob });
        things.insert(oid(4 * k + 1), d);
        let ball = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.15 }).rolling();
        let ball = BodyDesc::new(BodyKind::Dynamic, [at[0] - 0.7, at[1] + 0.3, at[2]]).with_shape(ball);
        things.insert(oid(4 * k + 2), ball);
        let rod = Geometry::Capsule { center1: [0.0, 0.0, -0.5], center2: [0.0, 0.0, 0.5], radius: 0.1 };
        let rod = ShapeDesc::new(rod).rolling();
        let rod = BodyDesc::new(BodyKind::Dynamic, [at[0], at[1] + 1.2, at[2]]).with_shape(rod);
        things.insert(oid(4 * k + 3), rod);
    }
    let mut open = build(&things);
    settle(&mut open);
    let mut again = reopen(&mut open, &things);
    let asleep = |pw: &PhysicsWorld| things.keys().filter(|&&id| !pw.is_awake(id).unwrap()).count();
    println!("{} of {} asleep", asleep(&open), things.len());
    assert_eq!(asleep(&again), asleep(&open));
    for f in 0..120 {
        if f % 30 == 0 {
            for pw in [&mut open, &mut again] {
                pw.push(oid(f / 30 * 4 + 1), Push::Impulse([0.0, 0.5, 0.0])).unwrap();
            }
        }
        open.step(DT).unwrap();
        again.step(DT).unwrap();
    }
    let off = apart(&open, &again, &things);
    println!("after two seconds: {off:.4} mm, {} not the same to the bit", differ(&open, &again, &things));
    assert!(off < 1.0, "{off} mm");
}

/// Its floor goes: what slept on it falls, as in the world that was never closed.
#[test]
fn an_opened_pile_falls_once_its_floor_goes() {
    let things = tower(6, 1, 0.1);
    let mut open = build(&things);
    settle(&mut open);
    let start = build(&in_the_file(&open, &things));
    let mut again = reopen(&mut open, &things);
    assert_eq!((open.awake_body_count(), again.awake_body_count()), (0, 0));
    let cubes: Things = things.into_iter().filter(|(id, _)| *id != FLOOR).collect();
    for pw in [&mut open, &mut again] {
        pw.remove_body(FLOOR).unwrap();
        for _ in 0..60 {
            pw.step(DT).unwrap();
        }
        assert!(cubes.keys().all(|&id| start.pose(id).unwrap().position[1] - pw.pose(id).unwrap().position[1] > 4.0));
    }
    let off = apart(&open, &again, &cubes);
    println!("{off:.4} mm");
    assert!(off < 1e-6, "{off} mm");
}

/// Closed in the middle of a fall, it goes on falling.
#[test]
fn a_falling_pile_goes_on_falling() {
    let things = tower(10, 3, 0.1);
    let mut open = build(&things);
    settle(&mut open);
    open.push(oid(4), Push::Impulse([800.0, 0.0, 100.0])).unwrap();
    for f in 0..90 {
        open.step(DT).unwrap();
        if f % 15 != 14 {
            continue;
        }
        let mut again = reopen(&mut open, &things);
        assert_eq!(differ(&open, &again, &things), 0, "frame {f}: the same speeds and places at once");
        let here = open.save_keyframe(None, 0.0).unwrap().0;
        for _ in 0..30 {
            open.step(DT).unwrap();
            again.step(DT).unwrap();
        }
        let off = apart(&open, &again, &things);
        println!(
            "closed at frame {f}, {} awake, half a second later: {off:.4} mm, {} differ",
            open.awake_body_count(),
            differ(&open, &again, &things)
        );
        open.restore_keyframe(&here).unwrap();
        assert!(off < 5.0, "frame {f}: {off} mm");
    }
    let from = build(&things);
    let fallen = |id: &&ObjectId| from.pose(**id).unwrap().position[1] - open.pose(**id).unwrap().position[1] > 0.7;
    let fallen = things.keys().filter(fallen).count();
    println!("{fallen} fell by more than 0.7 m, the farthest went {:.0} mm", apart(&open, &from, &things));
    assert!(fallen >= 3, "it fell");
}

/// Things that bounced or slid off something and came to rest alone, all at once: they sleep with the lost contact still
/// counted, as a step settles that for one island only.
#[test]
fn what_lies_alone_opens_at_rest() {
    let mut things: Things = [(FLOOR, floor())].into();
    for n in 0..12 {
        let mut d = cube([f64::from(n) * 3.0 - 20.0, 1.4, -7.1]);
        d.shapes[0].restitution = 0.5;
        things.insert(oid(n), d);
    }
    let mut open = build(&things);
    settle(&mut open);
    let rows = saved(&mut open, None).piles_since(None, |_| true).rows;
    assert_eq!(rows.len(), 12);
    let again = &mut reopen(&mut open, &things);
    assert_eq!((again.awake_body_count(), differ(&open, again, &things)), (0, 0));
    assert!(saved(again, None).piles_since(None, |_| true).rows == rows, "the same rows");
}

/// A pile with something in it that the file doesn't hold (a player on it) opens as if that had just left.
#[test]
fn what_the_file_doesnt_hold_has_just_left() {
    let mut things = tower(6, 1, 0.1);
    let guest = oid(99);
    things.insert(guest, cube([-3.3, 0.4 + 0.8 * 6.0, -7.1]));
    let mut open = build(&things);
    settle(&mut open);
    let image = saved(&mut open, None);
    let rows = image.piles_since(None, |id| id != guest).rows;
    assert!(rows.iter().all(|r| !r.members.contains(&guest)));
    open.remove_body(guest).unwrap();
    things.remove(&guest);
    let mut again = build(&in_the_file(&open, &things));
    let done = again.put_piles(&rows).unwrap();
    assert!(!done.is_empty() && done.iter().all(|r| r.is_ok()), "{done:?}");
    assert_eq!(again.awake_body_count(), 6, "what it lay on is awake");
    settle(&mut open);
    settle(&mut again);
    let off = apart(&open, &again, &things);
    println!("{off:.4} mm");
    assert!(off < 1.0, "{off} mm");
}

/// What doesn't fit leaves its own pile as built, awake, and the pile beside it asleep.
#[test]
fn a_pile_that_doesnt_fit_opens_awake() {
    // Two towers and a floor under each.
    let second = |id: ObjectId| oid(1000 + (0..4).find(|&k| oid(k) == id).unwrap());
    let mut things = tower(4, 1, 0.1);
    let other: Vec<_> = things.iter().filter(|(id, _)| **id != FLOOR).map(|(id, d)| (second(*id), d.clone())).collect();
    for (id, mut d) in other {
        d.position[0] -= 300.0;
        things.insert(id, d);
    }
    let its_floor = ObjectId::from_u128(2);
    let mut f = floor();
    f.position[0] = -300.0;
    things.insert(its_floor, f);
    let mut open = build(&things);
    settle(&mut open);
    let rows = saved(&mut open, None).piles_since(None, |_| true).rows;
    assert_eq!(rows.len(), 2);
    let file = in_the_file(&open, &things);
    let first = rows.iter().position(|r| r.members.contains(&oid(0))).unwrap();
    type Change = fn(&mut Things, &mut PileRows);
    let cases: [(&str, Change); 9] = [
        ("a thing is gone", |t, _| drop(t.remove(&oid(1)))),
        ("the floor is gone", |t, _| drop(t.remove(&FLOOR))),
        ("a thing was moved", |t, _| t.get_mut(&oid(2)).unwrap().position[0] += 0.001),
        ("a thing was turned", |t, _| t.get_mut(&oid(2)).unwrap().rotation = turned_by(0.001)),
        ("the floor was moved", |t, _| t.get_mut(&FLOOR).unwrap().position[1] -= 0.001),
        ("the floor is another", |t, _| t.get_mut(&FLOOR).unwrap().shapes[0].friction = 0.1),
        ("a thing is heavier", |t, _| t.get_mut(&oid(0)).unwrap().shapes[0].density = 200.0),
        ("rows of a later version", |_, r| r.bytes[0] += 1),
        ("a thing twice", |_, r| r.members[1] = r.members[0]),
    ];
    for (name, change) in cases {
        let (mut file, mut rows) = (file.clone(), rows.clone());
        change(&mut file, &mut rows[first]);
        let mut pw = build(&file);
        let done = pw.put_piles(&rows).unwrap();
        println!("{name}: {:?}", done[first]);
        assert!(done[first].is_err() && done[1 - first].is_ok(), "{name}: {done:?}");
        for (&id, _) in file.iter().filter(|(id, _)| ![FLOOR, its_floor].contains(id)) {
            let beside = (1000..1004).any(|k| oid(k) == id);
            assert_eq!(pw.is_awake(id).unwrap(), !beside, "{name}");
        }
        for _ in 0..60 {
            pw.step(DT).unwrap();
        }
        assert!((1000..1004).all(|k| !pw.is_awake(oid(k)).unwrap()), "{name}: the pile beside sleeps on");
        if name == "the floor is gone" {
            assert!(pw.pose(oid(0)).unwrap().position[1] < -2.0, "it fell");
        }
    }
    let done = build(&file).put_piles(&[rows[first].clone(), rows[first].clone()]).unwrap();
    assert!(matches!(done[..], [Ok(()), Err(PileRefusal::Twice(_))]), "{done:?}");
}

/// About the axis up, by `a` rad.
fn turned_by(a: f32) -> [f32; 4] {
    [0.0, a / 2.0, 0.0, (1.0 - a * a / 4.0).sqrt()]
}

/// A thing under a parent comes out of a file with its last bits rounded. It's put back as it was, to the bit.
#[test]
fn what_a_file_rounds_is_put_back_exact() {
    let things = tower(12, 1, 0.2);
    let mut open = build(&things);
    settle(&mut open);
    let rows = saved(&mut open, None).piles_since(None, |_| true).rows;
    let mut file = in_the_file(&open, &things);
    for (n, d) in file.iter_mut().filter(|(id, _)| **id != FLOOR).map(|(_, d)| d).enumerate() {
        for k in 0..3 {
            d.position[k] += 2.0e-5 * (rand(5, 10 * n as u32 + k as u32) - 0.5);
        }
        for k in 0..4 {
            d.rotation[k] += 5.0e-7 * (rand(6, 10 * n as u32 + k as u32) as f32 - 0.5);
        }
        let norm = d.rotation.iter().map(|c| c * c).sum::<f32>().sqrt();
        d.rotation = d.rotation.map(|c| c / norm);
    }
    let mut again = build(&file);
    assert!(differ(&open, &again, &things) >= 12, "the file rounded them");
    let done = again.put_piles(&rows).unwrap();
    assert!(done.iter().all(|d| d.is_ok()), "{done:?}");
    assert_eq!(differ(&open, &again, &things), 0);
    assert!(saved(&mut again, None).piles_since(None, |_| true).rows == rows, "the same rows");
    for pw in [&mut open, &mut again] {
        pw.push(oid(11), Push::Impulse([4.0, 0.0, 0.0])).unwrap();
        settle(pw);
    }
    let off = apart(&open, &again, &things);
    println!("after a push: {off:.6} mm, {} not the same to the bit", differ(&open, &again, &things));
    assert!(off < 1e-6, "{off} mm");
}

/// Bytes from anyone: no panic, and nothing thrown farther than a body may go.
fn crafted(name: &str, floor: BodyDesc) {
    let mut things = tower(3, 1, 0.1);
    things.insert(FLOOR, floor);
    let ball = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.2 }).rolling();
    things.insert(oid(7), BodyDesc::new(BodyKind::Dynamic, [-3.3, 2.6, -7.1]).with_shape(ball));
    let mut open = build(&things);
    settle(&mut open);
    open.push(oid(2), Push::Impulse([20.0, 0.0, 0.0])).unwrap();
    open.step(DT).unwrap();
    let rows = saved(&mut open, None).piles_since(None, |_| true).rows;
    let file = in_the_file(&open, &things);
    let (mut taken, mut refused, mut most) = (0, 0, [0.0f64; 2]);
    for r in &rows {
        for n in 0..r.bytes.len() {
            let cut = PileRows { bytes: r.bytes[..n].to_vec(), ..r.clone() };
            assert!(build(&file).put_piles(&[cut]).unwrap()[0].is_err(), "cut at {n}");
        }
        let words = r.bytes.len() / 4;
        for k in 0..4000u32 {
            let mut bad = r.clone();
            // One value, or two, replaced by another: any bits, not-a-number, the largest, a small count.
            for i in 0..=k % 2 {
                let at = 4 * ((rand(k, i) * words as f64) as usize) + (k / 7 % 4) as usize;
                let v = match k % 5 {
                    0 => (rand(k, 10 + i) * 4_294_967_296.0) as u32,
                    1 => f32::NAN.to_bits(),
                    2 => 1.0e9f32.to_bits(),
                    3 => f32::MAX.to_bits(),
                    _ => (rand(k, 20 + i) * 30.0) as u32,
                };
                let to = (at + 4).min(bad.bytes.len());
                bad.bytes[at..to].copy_from_slice(&v.to_le_bytes()[..to - at]);
            }
            let mut pw = build(&file);
            let ok = pw.put_piles(&[bad]).unwrap()[0].is_ok();
            *(if ok { &mut taken } else { &mut refused }) += 1;
            if ok {
                let [v, w] = five_steps(&mut pw, &things, &format!("{name}, case {k}"));
                most = [most[0].max(v), most[1].max(w)];
            }
        }
    }
    println!("{name}: {taken} taken, {refused} refused; at most {:.0} m/s, {:.0} rad/s", most[0], most[1]);
    assert!(taken > 20 && refused > 200, "both came up: {taken}, {refused}");
}

/// After each of five steps every thing is somewhere, and in none did it go farther than a body may. (The speed after a step
/// can be above that: the solver's last pass comes after the limit.) Gives the highest speed and spin seen.
fn five_steps(pw: &mut PhysicsWorld, things: &Things, name: &str) -> [f64; 2] {
    let size = |v: [f64; 3]| v.iter().map(|c| c * c).sum::<f64>().sqrt();
    let mut most = [0.0f64; 2];
    let at = |pw: &PhysicsWorld| -> Vec<[f64; 3]> { things.keys().map(|&id| pw.pose(id).unwrap().position).collect() };
    let mut before = at(pw);
    for _ in 0..5 {
        pw.step(DT).unwrap();
        let now = at(pw);
        for ((&id, now), was) in things.keys().zip(&now).zip(&before) {
            let (q, v) = (pw.pose(id).unwrap().rotation, pw.velocity(id).unwrap());
            let speeds = [size(v.0.map(f64::from)), size(v.1.map(f64::from))];
            let moved = size([0, 1, 2].map(|k| now[k] - was[k]));
            let numbers = q.iter().all(|c| c.is_finite()) && speeds.iter().all(|c| c.is_finite());
            assert!(moved <= 401.0 / 60.0 && numbers, "{name}: moved {moved} m to {now:?}, turned {q:?}, speeds {v:?}");
            most = [most[0].max(speeds[0]), most[1].max(speeds[1])];
        }
        before = now;
    }
    most
}

#[test]
fn a_crafted_file_does_no_harm() {
    crafted("box floor", floor());
    crafted("mesh floor", mesh_floor());
}

/// Where the last point of a pile's last contact has a value, from the end of the bytes; the one before is [`POINT`] earlier.
const POINT: usize = 40;
/// The bytes of a whole contact of four points between two boxes, whose shapes it names first.
const CONTACT: usize = 313;
const TRIANGLE: usize = 4;
const FORCE: usize = 12;
const ANCHOR_B: usize = 28;
const ANCHOR_A: usize = 40;

fn word(r: &PileRows, from_end: usize) -> [u8; 4] {
    let at = r.bytes.len() - from_end;
    r.bytes[at..at + 4].try_into().unwrap()
}

fn with_word(r: &PileRows, from_end: usize, v: [u8; 4]) -> PileRows {
    let (mut r, at) = (r.clone(), r.bytes.len() - from_end);
    r.bytes[at..at + 4].copy_from_slice(&v);
    r
}

/// A hit looks up what the floor's triangle is made of, by the number in the file.
#[test]
fn a_triangle_the_floor_hasnt_got_is_refused() {
    let cases = [
        ("mesh floor", mesh_floor(), 0..2, [-1, 2, 1_000_000, i32::MIN]),
        ("box floor", floor(), -1..0, [0, 2, 1_000_000, i32::MIN]),
    ];
    for (name, floor, right, wrong) in cases {
        let things: Things = [(FLOOR, floor), (oid(0), cube([-3.3, 0.4, -7.1]))].into();
        let mut open = build(&things);
        settle(&mut open);
        // It lies there as it did, and goes down at 5 m/s.
        open.push(oid(0), Push::Impulse([0.0, -256.0, 0.0])).unwrap();
        let rows = saved(&mut open, None).piles_since(None, |_| true).rows;
        assert_eq!(rows.len(), 1);
        let file = in_the_file(&open, &things);
        let its = i32::from_le_bytes(word(&rows[0], TRIANGLE));
        assert!(right.contains(&its), "{name}: triangle {its}");
        // One manifold of four points: its count comes before 40 bytes of its own and theirs.
        assert_eq!(rows[0].bytes[rows[0].bytes.len() - 4 * POINT - 41], 4, "{name}: four corners");
        let mut again = build(&file);
        assert!(again.put_piles(&rows).unwrap()[0].is_ok(), "{name}");
        again.step(DT).unwrap();
        assert!(!again.hits().is_empty(), "{name}: it hits");
        for t in wrong {
            let mut pw = build(&file);
            // All four, as a hit takes the first of the fastest.
            let bad = (0..4).fold(rows[0].clone(), |r, n| with_word(&r, TRIANGLE + n * POINT, t.to_le_bytes()));
            let done = pw.put_piles(&[bad]).unwrap();
            pw.step(DT).unwrap();
            assert!(done[0].is_err(), "{name}: triangle {t} was taken");
        }
    }
}

/// Any force at any distance, on a cube, on a grain and on a speck of nearly no mass (2 mm, the least physics makes a box):
/// refused, or everything is still somewhere after it.
#[test]
fn no_force_throws_a_thing_out_of_the_numbers() {
    let things = |half: f32, density: f32| -> Things {
        let shape = ShapeDesc::new(Geometry::Box { half_extents: [half; 3] }).with_density(density);
        let thing = BodyDesc::new(BodyKind::Dynamic, [0.0, f64::from(half), 0.0]).with_shape(shape);
        [(FLOOR, floor()), (oid(0), thing)].into()
    };
    let (mut taken, mut refused) = (0, 0);
    let cases = [("speck", things(0.001, 1.0e-25)), ("grain", things(0.005, 1.0)), ("cube", things(0.4, 100.0))];
    for (name, things) in cases {
        let mut open = build(&things);
        for _ in 0..5 {
            open.step(DT).unwrap();
        }
        let rows = saved(&mut open, None).piles_since(None, |_| true).rows;
        assert_eq!((rows.len(), open.awake_body_count()), (1, 1), "{name} lies there, awake");
        assert_eq!(rows[0].statics, [FLOOR], "{name} touches the floor");
        let file = in_the_file(&open, &things);
        let mut whole = build(&file);
        let done = whole.put_piles(&rows).unwrap();
        assert!(done[0].is_ok(), "{name}: {done:?}");
        five_steps(&mut whole, &things, name);
        let mut most = [(0.0, String::new()), (0.0, String::new())];
        for force in (-15..=9).map(|e| 10.0f32.powi(e)) {
            for arm in (-4..=5).map(|e| 10.0f32.powi(e)) {
                let mut r = with_word(&rows[0], FORCE, force.to_le_bytes());
                for anchor in [ANCHOR_A, ANCHOR_B] {
                    r = with_word(&r, anchor, arm.to_le_bytes());
                }
                let mut pw = build(&file);
                let ok = pw.put_piles(&[r]).unwrap()[0].is_ok();
                *(if ok { &mut taken } else { &mut refused }) += 1;
                if ok {
                    let case = format!("{force} N s at {arm} m");
                    let speeds = five_steps(&mut pw, &things, &format!("{name}, {case}"));
                    for (most, v) in most.iter_mut().zip(speeds).filter(|(most, v)| *v > most.0) {
                        *most = (v, case.clone());
                    }
                }
            }
        }
        println!("{name}: at most {:.3e} m/s ({}), {:.3e} rad/s ({})", most[0].0, most[0].1, most[1].0, most[1].1);
    }
    println!("{taken} taken, {refused} refused");
    assert!(taken > 100 && refused > 20, "both came up: {taken}, {refused}");
}

/// The same with every force of a contact forged at once, at any points and in any direction, on one flat thing or on two on one
/// another: the solver lets go of friction and turning forces only after its speed limit, and a flat thing's own spin turns it.
#[test]
fn no_forged_contact_throws_a_flat_thing_out_of_the_numbers() {
    // Where they are from the end of the bytes, the least and most powers of ten, and whether they have a sign: twist, friction
    // and rolling; then each of the four points' force, separation and two places.
    let mut words: Vec<_> = [188, 184, 180, 176, 172, 168, 164].map(|w| (w, 0.0, 9.0, true)).into();
    for end in (1..=4).map(|k| k * POINT) {
        words.push((end - 28, 0.0, 9.0, false));
        words.extend([24, 20, 16, 12, 8, 4, 0].map(|w| (end - w, -3.0, 5.0, true)));
    }
    let (mut taken, mut refused, mut most) = (0, 0, [0.0f64; 2]);
    for n in 0..40u32 {
        let of = |k: u32, least: f64, most: f64| 10.0f64.powf(least + (most - least) * rand(n, k)) as f32;
        let (size, flat, density) = (of(0, -0.5, 2.0), of(1, -1.0, 0.0), of(2, -1.0, 3.5));
        let half = [0.05 * size, (0.05 * size * flat).max(0.0011), 0.04 * size];
        let shape = ShapeDesc::new(Geometry::Box { half_extents: half }).with_density(density).rolling();
        let at = |k: u32| [0.0, f64::from(half[1]) * f64::from(2 * k + 1), 0.0];
        let thing = |k| (oid(k), BodyDesc::new(BodyKind::Dynamic, at(k)).with_shape(shape.clone()));
        let contacts = n as usize % 2 + 1;
        let things: Things = (0..contacts as u32).map(thing).chain([(FLOOR, floor())]).collect();
        let mut open = build(&things);
        for _ in 0..5 {
            open.step(DT).unwrap();
        }
        let rows = saved(&mut open, None).piles_since(None, |_| true).rows;
        let file = in_the_file(&open, &things);
        let name = format!("{contacts} of {half:?}, density {density}");
        for c in 0..contacts {
            let count = CONTACT * c + 4 * POINT + 41;
            assert_eq!(rows[0].bytes[rows[0].bytes.len() - count], 4, "{name}: four corners");
        }
        assert!(build(&file).put_piles(&rows).unwrap()[0].is_ok(), "{name}");
        for case in 0..300u32 {
            let mut r = rows[0].clone();
            let words = (0..contacts).flat_map(|c| words.iter().map(move |w| (CONTACT * c + w.0, w.1, w.2, w.3)));
            for (i, (word, least, most, signed)) in words.enumerate() {
                let k = 200 * (case + 1) + 2 * i as u32;
                let sign = if signed && rand(n, k + 1) < 0.5 { -1.0 } else { 1.0 };
                r = with_word(&r, word, (sign * 0.999 * of(k, least, most)).to_le_bytes());
            }
            let mut pw = build(&file);
            if pw.put_piles(&[r]).unwrap()[0].is_err() {
                refused += 1;
                continue;
            }
            taken += 1;
            let speeds = five_steps(&mut pw, &things, &format!("{name}, case {case}"));
            most = [0, 1].map(|k| most[k].max(speeds[k]));
        }
    }
    println!("{taken} taken, {refused} refused, at most {:.1e} m/s and {:.1e} rad/s", most[0], most[1]);
    assert!(taken > 100 && refused > 100, "both came up: {taken}, {refused}");
}

/// Stuck deep in a block, a thing touches it at a point far outside itself. That is no reason to refuse it.
#[test]
fn a_thing_stuck_in_a_block_is_put_back() {
    let block = ShapeDesc::new(Geometry::Box { half_extents: [10.0; 3] });
    let block = BodyDesc::new(BodyKind::Static, [0.0, -10.0, 0.0]).with_shape(block);
    let things: Things = [(FLOOR, block), (oid(0), cube([2.0, -5.0, 2.0]))].into();
    let mut open = build(&things);
    open.step(DT).unwrap();
    let rows = saved(&mut open, None).piles_since(None, |_| true).rows;
    let far = |from_end: usize| {
        let c = |k: usize| f32::from_le_bytes(word(&rows[0], from_end - 4 * k));
        (0..3).map(|k| c(k) * c(k)).sum::<f32>().sqrt()
    };
    let far = far(ANCHOR_A).min(far(ANCHOR_B));
    println!("the point is {far:.2} m from the middle of a thing that reaches {:.2} m", 0.4 * 3.0f32.sqrt());
    assert!(far > 1.0, "{far} m");
    let mut again = build(&in_the_file(&open, &things));
    let done = again.put_piles(&rows).unwrap();
    assert!(done[0].is_ok(), "{done:?}");
    five_steps(&mut again, &things, "stuck");
}

/// A joint isn't put back yet, so its pile isn't.
#[test]
fn a_pile_with_a_joint_opens_awake() {
    let things = tower(3, 1, 0.0);
    let mut open = build(&things);
    let weld = JointDesc::Weld { a: oid(0), b: Some(oid(1)), anchor_a: [0.0, 0.4, 0.0], anchor_b: [0.0, -0.4, 0.0] };
    open.add_joint(JointKey(5), &weld).unwrap();
    settle(&mut open);
    let rows = saved(&mut open, None).piles_since(None, |_| true).rows;
    let mut again = build(&in_the_file(&open, &things));
    assert!(again.put_piles(&rows).unwrap().iter().all(|r| r.is_err()));
    assert_eq!(again.awake_body_count(), 3);
}

/// A save costs the pile that was touched, whatever else lies there.
#[test]
fn an_untouched_pile_is_written_once() {
    let piles = if cfg!(debug_assertions) { 100 } else { 1000 };
    let mut things: Things = [(FLOOR, floor())].into();
    for n in 0..piles {
        for k in 0..3 {
            let at = [f64::from(n % 40) * 3.0 - 60.0, 0.4 + 0.8 * f64::from(k), f64::from(n / 40) * 3.0 - 60.0];
            things.insert(oid(3 * n + k), cube(at));
        }
    }
    let mut pw = build(&things);
    settle(&mut pw);
    let first = saved(&mut pw, None);
    let all = first.piles_since(None, |_| true);
    let size = |rows: &[PileRows]| rows.iter().map(|r| r.bytes.len()).sum::<usize>();
    assert_eq!((all.rows.len(), all.gone.len()), (piles as usize, 0));
    pw.push(oid(4), Push::Impulse([5.0, 0.0, 0.0])).unwrap();
    pw.step(DT).unwrap();
    let second = saved(&mut pw, Some(&first));
    let t = std::time::Instant::now();
    let one = second.piles_since(Some(&first), |_| true);
    println!(
        "{piles} piles: {} bytes; one of them pushed: {} bytes, {} us",
        size(&all.rows),
        size(&one.rows),
        t.elapsed().as_micros()
    );
    let members: Vec<ObjectId> = one.rows.iter().flat_map(|r| r.members.clone()).collect();
    let mut its: Vec<ObjectId> = (3..6).map(oid).collect();
    its.sort();
    assert_eq!((members, one.gone.into_iter().collect::<Vec<_>>()), (its.clone(), its));
}
