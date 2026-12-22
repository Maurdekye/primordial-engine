//! What a whole rollback's restore costs by how much changed since the keyframe: piles of 10 cubes at rest, some of them
//! kicked each frame, then the keyframe 9 frames back restored. The restore that leaves resting groups alone
//! ([`PhysicsWorld::restore_keyframe`]) against the one that takes every body out and puts it back
//! ([`PhysicsWorld::reassemble`]); median of 41 each, in microseconds, the world stepped on between runs,
//! and each restored world checked against a full one by the id-free hash. Release only:
//! `cargo run -p pe-physics --release --example restore_changed_cost`.

use std::time::Instant;

use pe_physics::{BodyDesc, BodyKind, Geometry, Keyframe, ObjectId, PhysicsConfig, PhysicsWorld, Push, ShapeDesc};

const DT: f32 = 1.0 / 60.0;
const PER: u32 = 10;

fn oid(pile: u32, n: u32) -> ObjectId {
    ObjectId::from_u128(u128::from(100 * (pile + 1) + n))
}

fn world(piles: u32) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let ground = ShapeDesc::new(Geometry::Box { half_extents: [200.0, 1.0, 200.0] });
    pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(ground)).unwrap();
    for p in 0..piles {
        for n in 0..PER {
            let at = [
                f64::from(p % 20) * 6.0 - 60.0 + 0.9 * f64::from(n % 3),
                0.4 + 0.81 * f64::from(n / 6),
                f64::from(p / 20) * 6.0 - 60.0 + 0.9 * f64::from((n / 3) % 2),
            ];
            let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(1.0);
            pw.add_body(oid(p, n), &BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)).unwrap();
        }
    }
    for _ in 0..600 {
        pw.step(DT).unwrap();
    }
    pw
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn main() {
    println!("bodies | piles kicked | put back | left | every body put back us | only what changed us");
    for piles in [25u32, 50, 100, 400] {
        for kicked in [0, 1, piles / 4, piles] {
            let mut times = [Vec::new(), Vec::new()];
            let mut counts = Default::default();
            for (way, times) in times.iter_mut().enumerate() {
                let mut pw = world(piles);
                let kick = |pw: &mut PhysicsWorld, f: u32| {
                    for p in 0..kicked {
                        pw.push(oid(p, f % PER), Push::Impulse([0.1, 0.8, 0.0])).unwrap();
                    }
                    pw.step(DT).unwrap();
                };
                let (mut newest, _) = pw.save_keyframe(None, 0.0).unwrap();
                for run in 0..41 {
                    for f in 0..4 {
                        kick(&mut pw, run * 4 + f);
                    }
                    (newest, _) = pw.save_keyframe(Some(&newest), 0.0).unwrap();
                    let k = newest.clone();
                    for f in 0..9 {
                        if f % 4 == 3 {
                            (newest, _) = pw.save_keyframe(Some(&newest), 0.0).unwrap();
                        }
                        kick(&mut pw, run + f);
                    }
                    let Keyframe::Grouped(image) = &k else { panic!("a grouped keyframe") };
                    let t = Instant::now();
                    if way == 0 {
                        pw.reassemble(image).unwrap()
                    } else {
                        pw.restore_keyframe(&k).unwrap()
                    }
                    times.push(t.elapsed().as_secs_f64() * 1e6);
                    counts = pw.last_restore();
                    let got = pw.physics_hash().unwrap();
                    pw.reassemble(image).unwrap();
                    assert_eq!(got, pw.physics_hash().unwrap(), "both restores give the same world");
                    newest = k;
                }
            }
            let [all, changed] = times.map(median);
            println!("{} | {kicked} | {} | {} | {all:.0} | {changed:.0}", piles * PER, counts.put_back, counts.left);
        }
    }
}
