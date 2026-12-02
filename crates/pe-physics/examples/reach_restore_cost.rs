//! L3 (re-solve step 4): what restoring a reach costs per group, the restore L4 runs at K and at a joiner's rewind
//! frame g. Eight separate piles of `n` bodies; a grouped keyframe at K = 120, the world stepped on 30 frames, then pile
//! 0's reach restored at K with `restore_reach`. Timed against a whole-image restore of the same world, the median of
//! 21 runs each, the world put back between runs (untimed). Release only:
//! `cargo run -p pe-physics --release --example reach_restore_cost`.

use std::time::Instant;

use pe_physics::{BodyDesc, BodyKind, Geometry, ObjectId, PhysicsConfig, PhysicsWorld, Push, ReachRestore, ShapeDesc};

const PILES: u32 = 8;
const DT: f32 = 1.0 / 60.0;

fn oid(pile: u32, k: u32) -> ObjectId {
    ObjectId::from_u128(u128::from(100_000 * (pile + 1) + k))
}

fn world(n: u32) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let ground = ShapeDesc::new(Geometry::Box { half_extents: [200.0, 1.0, 200.0] });
    pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(ground)).unwrap();
    for pile in 0..PILES {
        let (cx, cz) = (f64::from(pile % 4) * 20.0 - 30.0, f64::from(pile / 4) * 20.0 - 10.0);
        for k in 0..n {
            let (ix, iz, layer) = (k % 5, (k / 5) % 5, k / 25);
            let at = [
                cx + 1.05 * f64::from(ix) - 2.1 + 0.03 * f64::from(layer % 2),
                0.45 + 0.95 * f64::from(layer),
                cz + 1.05 * f64::from(iz) - 2.1,
            ];
            let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.45, 0.45, 0.45] }).with_density(1.0);
            pw.add_body(oid(pile, k), &BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)).unwrap();
        }
    }
    pw
}

fn frame(pw: &mut PhysicsWorld, f: u64, n: u32) {
    if f.is_multiple_of(10) {
        for pile in 0..PILES {
            let k = ((f / 10) as u32 * 7 + pile) % n;
            pw.push(oid(pile, k), Push::Impulse([0.5, 3.0, -0.3])).unwrap();
        }
    }
    pw.step(DT).unwrap();
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn main() {
    println!(
        "n per pile | bodies | restored | reach restore us (median) | us per restored body | whole restore us (median)"
    );
    for n in [8u32, 25, 75, 150, 300] {
        let mut pw = world(n);
        for f in 0..120 {
            frame(&mut pw, f, n);
        }
        let (base, _) = pw.save_keyframe(None, 0.0).unwrap();
        let (kf, _) = pw.save_keyframe(Some(&base), 0.0).unwrap();
        for f in 120..150 {
            frame(&mut pw, f, n);
        }
        let now = pw.save_image().unwrap();
        let (mut joins, mut wholes, mut joined) = (Vec::new(), Vec::new(), 0);
        for _ in 0..21 {
            pw.restore_image(&now).unwrap();
            let t = Instant::now();
            let got = pw.restore_reach(&kf, &[oid(0, 0)], 1.0).unwrap();
            joins.push(t.elapsed().as_secs_f64() * 1e6);
            let ReachRestore::Restored { members, .. } = got else { panic!("{got:?}") };
            joined = members.len();
            let t = Instant::now();
            pw.restore_image(&now).unwrap();
            wholes.push(t.elapsed().as_secs_f64() * 1e6);
        }
        let join = median(joins);
        println!(
            "{n} | {} | {joined} | {join:.1} | {:.2} | {:.1}",
            n * PILES,
            join / joined.max(1) as f64,
            median(wholes)
        );
    }
}
