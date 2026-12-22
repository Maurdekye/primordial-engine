//! What saving a keyframe costs by how much moves: piles of 10 cubes at rest, some of them kicked each frame, a keyframe
//! every fourth frame on the one before, as the game keeps them; median of 60, in microseconds. Release only:
//! `cargo run -p pe-physics --release --example keyframe_save_cost`.

use std::time::Instant;

use pe_physics::{BodyDesc, BodyKind, Geometry, ObjectId, PhysicsConfig, PhysicsWorld, Push, ShapeDesc};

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

fn main() {
    println!("bodies | piles kicked | groups | shared | save us");
    for piles in [25u32, 50, 100, 400] {
        for kicked in [0, 1, piles / 4, piles] {
            let mut pw = world(piles);
            let (mut newest, _) = pw.save_keyframe(None, 0.35).unwrap();
            let (mut times, mut counts) = (Vec::new(), Default::default());
            for f in 0..260u32 {
                if f % 4 == 0 {
                    let t = Instant::now();
                    let saved = pw.save_keyframe(Some(&newest), 0.35).unwrap();
                    if f >= 20 {
                        times.push(t.elapsed().as_secs_f64() * 1e6);
                    }
                    (newest, counts) = saved;
                }
                for p in 0..kicked {
                    pw.push(oid(p, f % PER), Push::Impulse([0.1, 0.8, 0.0])).unwrap();
                }
                pw.step(DT).unwrap();
            }
            times.sort_by(f64::total_cmp);
            println!(
                "{} | {kicked} | {} | {} | {:.0}",
                piles * PER,
                counts.groups,
                counts.shared,
                times[times.len() / 2]
            );
        }
    }
}
