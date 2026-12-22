//! What selective re-stepping's setup costs (design section 6: at most 1 ms at 500 bodies): the reach restored at the
//! keyframe 9 frames back and everything else parked, then put back after the replay. Loose cubes kept moving are the
//! reach; the rest are piles of 10 at rest. Resting groups parked where they lie ([`PhysicsWorld::restore_in_place`])
//! against every parked body hidden; median of 41 each, in microseconds, and each replayed world checked by the id-free
//! hash. Release only: `cargo run -p pe-physics --release --example park_setup_cost`.

use std::time::Instant;

use pe_physics::{
    BodyDesc, BodyKind, Geometry, InPlace, Keyframe, ObjectId, PhysicsConfig, PhysicsWorld, Push, ReachRestore,
    ShapeDesc,
};

const DT: f32 = 1.0 / 60.0;
const PER: u32 = 10;

fn loose(n: u32) -> ObjectId {
    ObjectId::from_u128(u128::from(1_000_000 + n))
}

fn cube(at: [f64; 3]) -> BodyDesc {
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(1.0);
    BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)
}

fn world(bodies: u32, reached: u32) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let ground = ShapeDesc::new(Geometry::Box { half_extents: [300.0, 1.0, 300.0] });
    pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(ground)).unwrap();
    for i in 0..bodies - reached {
        let (p, n) = (i / PER, i % PER);
        let at = [
            f64::from(p % 20) * 6.0 - 60.0 + 0.9 * f64::from(n % 3),
            0.4 + 0.81 * f64::from(n / 6),
            f64::from(p / 20) * 6.0 - 60.0 + 0.9 * f64::from((n / 3) % 2),
        ];
        pw.add_body(ObjectId::from_u128(u128::from(100 + i)), &cube(at)).unwrap();
    }
    for n in 0..reached {
        pw.add_body(loose(n), &cube([f64::from(n % 10) * 3.0 - 15.0, 0.4, 100.0 + 3.0 * f64::from(n / 10)])).unwrap();
    }
    for _ in 0..600 {
        pw.step(DT).unwrap();
    }
    pw
}

fn frame(pw: &mut PhysicsWorld, f: u32, reached: u32) {
    for n in 0..reached {
        if (f + n).is_multiple_of(5) {
            pw.push(loose(n), Push::Impulse([0.0, 0.5, 0.0])).unwrap();
        }
    }
    pw.step(DT).unwrap();
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn main() {
    println!("bodies | reached | hidden: setup, put back us | in place: setup, put back us | resting | hidden");
    for bodies in [250u32, 500, 1000, 4000] {
        for reached in [1u32, 10, 100] {
            let mut cells = Vec::new();
            let mut counts = (0, 0);
            for in_place in [false, true] {
                let (mut setup, mut back) = (Vec::new(), Vec::new());
                let mut pw = world(bodies, reached);
                let seeds: Vec<ObjectId> = (0..reached).map(loose).collect();
                let (mut newest, _) = pw.save_keyframe(None, 0.0).unwrap();
                let mut f = 0;
                for _ in 0..41 {
                    let mut key: Option<(Keyframe, u32)> = None;
                    for i in 0..13 {
                        if i % 4 == 0 {
                            (newest, _) = pw.save_keyframe(Some(&newest), 0.0).unwrap();
                            if i == 4 {
                                key = Some((newest.clone(), f));
                            }
                        }
                        frame(&mut pw, f, reached);
                        f += 1;
                    }
                    let (key, from) = key.unwrap();
                    let live = pw.physics_hash().unwrap();
                    let t = Instant::now();
                    if in_place {
                        let got = pw.restore_in_place(&key, &seeds, 1.0).unwrap();
                        let InPlace::Restored { resting, parked, .. } = got else { panic!("{got:?}") };
                        counts = (resting, parked - resting);
                    } else {
                        let got = pw.restore_reach(&key, &seeds, 1.0).unwrap();
                        let ReachRestore::Restored { members, .. } = got else { panic!("{got:?}") };
                        pw.park_except(&members).unwrap();
                    }
                    setup.push(t.elapsed().as_secs_f64() * 1e6);
                    for g in from..f {
                        frame(&mut pw, g, reached);
                    }
                    assert!(pw.take_would_links().is_empty(), "nothing meets");
                    let t = Instant::now();
                    pw.unpark().unwrap();
                    back.push(t.elapsed().as_secs_f64() * 1e6);
                    assert_eq!(pw.physics_hash().unwrap(), live, "the replay ends where the live world was");
                }
                cells.push((median(setup), median(back)));
            }
            println!(
                "{bodies} | {reached} | {:.0}, {:.0} | {:.0}, {:.0} | {} | {}",
                cells[0].0, cells[0].1, cells[1].0, cells[1].1, counts.0, counts.1
            );
        }
    }
}
