//! What a rollback's saves and its restore cost by how many bodies stand still: `standing` cubes at rest, each on its
//! own or in piles of 10, and `moving` cubes in piles kicked each frame. A rollback restores the keyframe 12 frames back
//! and steps 12 frames, a keyframe every fourth, the coupling and move logs on, as the game keeps them. Median rollback,
//! in microseconds, with the 12 steps' own beside it: what grows with `standing` is a cost of what rests (Isolation
//! Invariance). Release only.

use std::hint::black_box;
use std::time::Instant;

use pe_physics::{BodyDesc, BodyKind, Geometry, ObjectId, PhysicsConfig, PhysicsWorld, Push, ShapeDesc};

const DT: f32 = 1.0 / 60.0;

/// Ids in no order, as the game's hashes are.
fn oid(n: u32) -> ObjectId {
    let mix = |mut z: u64| {
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    let n = u64::from(n) + 1;
    ObjectId::from_u128((u128::from(mix(n.wrapping_mul(0x9e37_79b9_7f4a_7c15))) << 64) | u128::from(n))
}

fn add(pw: &mut PhysicsWorld, id: u32, spot: u32, n: u32) {
    let at = [
        f64::from(spot % 140) * 4.0 - 280.0 + 0.9 * f64::from(n % 3),
        0.4 + 0.81 * f64::from(n / 6),
        f64::from(spot / 140) * 4.0 - 280.0 + 0.9 * f64::from((n / 3) % 2),
    ];
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(1.0);
    pw.add_body(oid(id), &BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)).unwrap();
}

fn world(standing: u32, per: u32, moving: u32) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let ground = ShapeDesc::new(Geometry::Box { half_extents: [320.0, 1.0, 320.0] });
    pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(ground)).unwrap();
    for i in 0..moving {
        add(&mut pw, i, i / 10, i % 10);
    }
    for i in 0..standing {
        add(&mut pw, moving + i, moving / 10 + 1 + i / per, i % per);
    }
    for _ in 0..600 {
        pw.step(DT).unwrap();
    }
    pw
}

fn main() {
    for per in [1u32, 10] {
        for standing in [0u32, 250, 1000, 4000, 16_000] {
            for moving in [20u32, 250] {
                let mut pw = world(standing, per, moving);
                pw.set_couplings(true);
                pw.set_moves(true);
                let step = |pw: &mut PhysicsWorld, f: u32| {
                    for p in 0..moving / 10 {
                        pw.push(oid(p * 10 + (f + p) % 10), Push::Impulse([0.1, 0.8, 0.0])).unwrap();
                    }
                    pw.step(DT).unwrap();
                    black_box((pw.couplings_changed(), pw.take_moves()));
                };
                let (first, _) = pw.save_keyframe(None, 0.0).unwrap();
                let (mut ring, mut runs) = (vec![first], Vec::new());
                for run in 0..45u32 {
                    // Live: four frames and a keyframe; the ring holds the newest four.
                    for f in 0..4 {
                        step(&mut pw, run * 4 + f);
                    }
                    ring.push(pw.save_keyframe(ring.last(), 0.0).unwrap().0);
                    if ring.len() < 5 {
                        continue;
                    }
                    ring.remove(0);
                    let t = Instant::now();
                    pw.restore_keyframe(&ring[0]).unwrap();
                    let restore = t.elapsed();
                    ring.truncate(1);
                    let (mut save, mut steps) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
                    for f in 0..12 {
                        let t = Instant::now();
                        step(&mut pw, run * 7 + f);
                        steps += t.elapsed();
                        if f % 4 == 3 {
                            let t = Instant::now();
                            let k = pw.save_keyframe(ring.last(), 0.0).unwrap().0;
                            save += t.elapsed();
                            ring.push(k);
                        }
                    }
                    runs.push([restore, save, steps]);
                }
                let median = |i: usize| {
                    let mut v: Vec<f64> = runs.iter().map(|r| r[i].as_secs_f64() * 1e6).collect();
                    v.sort_by(f64::total_cmp);
                    v[v.len() / 2]
                };
                println!(
                    "{standing} standing in {per}s, {moving} moving: restore {:.0} us, 3 saves {:.0} us, 12 steps {:.0} us",
                    median(0),
                    median(1),
                    median(2)
                );
            }
        }
    }
}
