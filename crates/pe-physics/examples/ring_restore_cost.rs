//! L3 (the ring on E10 keyframes): what a whole-world restore from a ring keyframe costs, three ways, on the ball pit
//! at 500 balls (@engine-architect's Q3 on the ring plan): a grouped keyframe reassembled with the statics unchanged;
//! a grouped keyframe after a static edit (its base restored first, then reassembled); and a whole image. Median of
//! 21 each, in microseconds, with the three restored states checked equal by the id-free hash. Then what the live loop
//! pays for keyframes (@engine-architect's C3): a keyframe every 4 frames over 30 s of the pit falling and settling,
//! saved whole, grouped whenever a base allows it, and under the ring's rule (grouped from a resting share of
//! `GROUPED_MIN_RESTING`); per phase, the median save and the save time per second of play. Local: changes no result.
//!
//! `cargo run --release -p pe-physics --example ring_restore_cost`.

use std::time::Instant;

use pe_physics::{
    BodyDesc, BodyKind, GROUPED_MIN_RESTING, Geometry, Keyframe, ObjectId, PhysicsConfig, PhysicsWorld, Push, ShapeDesc,
};

const DT: f32 = 1.0 / 60.0;
const PIT_W: f64 = 1.2;
const WALL_T: f32 = 0.1;
const WALL_H: f32 = 0.6;

fn id(n: u32) -> ObjectId {
    ObjectId::from_u128((3u128 << 32) | u128::from(n))
}

fn static_box(at: [f64; 3], half: [f32; 3]) -> BodyDesc {
    BodyDesc::new(BodyKind::Static, at).with_shape(ShapeDesc::new(Geometry::Box { half_extents: half }))
}

/// A small fraction from `i` alone (the golden ratio's), for a deterministic jitter.
fn jitter(i: u32) -> f64 {
    (f64::from(i) * 0.618_033_988_75).fract()
}

fn build(config: PhysicsConfig, balls: u32) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(config).expect("a world");
    pw.add_body(id(1), &static_box([0.0, -0.5, 0.0], [2.0, 0.5, 2.0])).expect("floor");
    let (w, t, h) = (PIT_W, f64::from(WALL_T), f64::from(WALL_H));
    let side = (w + 2.0 * t) as f32;
    let walls = [
        ([w + t, h, 0.0], [WALL_T, WALL_H, side]),
        ([-w - t, h, 0.0], [WALL_T, WALL_H, side]),
        ([0.0, h, w + t], [side, WALL_H, WALL_T]),
        ([0.0, h, -w - t], [side, WALL_H, WALL_T]),
    ];
    for (k, (at, half)) in walls.into_iter().enumerate() {
        pw.add_body(id(2 + k as u32), &static_box(at, half)).expect("wall");
    }
    let spacing = 2.0 * w / 16.0;
    for i in 0..balls {
        let (col, row, layer) = (f64::from(i % 16), f64::from((i / 16) % 16), f64::from(i / 256));
        let x = -w + spacing * (col + 0.5) + 0.01 * (jitter(i) - 0.5);
        let z = -w + spacing * (row + 0.5) + 0.01 * (jitter(i + 7) - 0.5);
        let desc = BodyDesc::new(BodyKind::Dynamic, [x, 0.1 + 0.15 * layer + 0.6 * jitter(i + 13), z])
            .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.06 }).with_density(20.0));
        pw.add_body(id(100 + i), &desc).expect("ball");
    }
    pw
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// The keyframe saves of 30 s of `balls` falling and settling, one every 4 frames, under `rule`: `None` saves whole
/// images; `Some(r)` saves the ring's keyframes at resting share `r`, each on the one before. Per phase (0-10 s, the
/// fall; 10-30 s, settling and asleep): the median save in microseconds, the save time per second of play in
/// milliseconds, and how many saves were grouped.
fn saves(balls: u32, rule: Option<f64>) -> [(f64, f64, usize); 2] {
    let mut pw = build(PhysicsConfig::engine(), balls);
    let mut prev: Option<Keyframe> = None;
    let mut times: [Vec<f64>; 2] = [Vec::new(), Vec::new()];
    let mut grouped = [0usize; 2];
    for f in 0..1800u64 {
        if f.is_multiple_of(4) {
            let phase = usize::from(f >= 600);
            let t = Instant::now();
            match rule {
                None => {
                    pw.save_image().expect("whole");
                }
                Some(r) => {
                    let (kf, _) = pw.save_keyframe(prev.as_ref(), r).expect("keyframe");
                    grouped[phase] += usize::from(matches!(kf, Keyframe::Grouped(_)));
                    prev = Some(kf);
                }
            }
            times[phase].push(t.elapsed().as_secs_f64() * 1e6);
        }
        pw.step(DT).expect("step");
    }
    let seconds = [10.0, 20.0];
    [0, 1].map(|p| {
        let total: f64 = times[p].iter().sum();
        (median(&mut times[p]), total / 1000.0 / seconds[p], grouped[p])
    })
}

fn report_saves() {
    for balls in [500u32, 850] {
        let rules = [("whole", None), ("grouped", Some(0.0)), ("ring rule", Some(GROUPED_MIN_RESTING))];
        for (name, rule) in rules {
            let [fall, rest] = saves(balls, rule);
            println!(
                "pit{balls} saves, {name}: fall {:.0} us median, {:.1} ms/s, {} grouped | settling {:.0} us median, {:.1} ms/s, {} grouped",
                fall.0, fall.1, fall.2, rest.0, rest.1, rest.2
            );
        }
    }
}

fn main() {
    for balls in [500u32, 850] {
        let mut pw = build(PhysicsConfig::engine(), balls);
        for _ in 0..1200 {
            pw.step(DT).expect("step");
        }
        let (base, _) = pw.save_keyframe(None, 0.0).expect("base");
        // A few balls kicked, so K holds awake groups beside the resting ones.
        for k in 0..4 {
            pw.push(id(100 + 37 * k), Push::Impulse([0.0, 0.02, 0.0])).expect("push");
        }
        for _ in 0..20 {
            pw.step(DT).expect("step");
        }
        let (kf, counts) = pw.save_keyframe(Some(&base), 0.0).expect("K");
        assert!(matches!(kf, Keyframe::Grouped(_)), "grouped on its base");
        let whole = pw.save_image().expect("whole at K");
        let want = pw.physics_hash().expect("hash");
        for _ in 0..30 {
            pw.step(DT).expect("step");
        }
        let now = pw.save_image().expect("now");
        let wall = BodyDesc::new(BodyKind::Static, [0.0, 0.5, 3.0])
            .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.5, 0.5, 0.1] }));
        let (mut direct, mut based, mut full) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..21 {
            pw.restore_image(&now).expect("now");
            let t = Instant::now();
            pw.restore_keyframe(&kf).expect("direct");
            direct.push(t.elapsed().as_secs_f64() * 1e6);
            assert_eq!(pw.physics_hash().expect("hash"), want, "direct");
            pw.restore_image(&now).expect("now");
            pw.add_body(ObjectId::from_u128(9), &wall).expect("a static edit");
            let t = Instant::now();
            pw.restore_keyframe(&kf).expect("through the base");
            based.push(t.elapsed().as_secs_f64() * 1e6);
            assert_eq!(pw.physics_hash().expect("hash"), want, "through the base");
            pw.restore_image(&now).expect("now");
            let t = Instant::now();
            pw.restore_image(&whole).expect("whole");
            full.push(t.elapsed().as_secs_f64() * 1e6);
            assert_eq!(pw.physics_hash().expect("hash"), want, "whole");
        }
        let (d, b, w) = (median(&mut direct), median(&mut based), median(&mut full));
        let ratios = (d / w, b / w);
        println!("pit{balls}: {} group(s), {} bodies", counts.groups, counts.bodies);
        println!("  reassemble {d:.0} us | base + reassemble {b:.0} us | whole {w:.0} us | ratios {ratios:.2?}");
    }
    report_saves();
}
