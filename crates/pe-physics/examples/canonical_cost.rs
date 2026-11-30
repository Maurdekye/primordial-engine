//! The cost of Box3D's canonical rules (re-solve step 4, L0; `PhysicsConfig::canonical_rules`), which every engine
//! world runs since D-S2: the step time with the rules on against off, in the ball pit (500 and 850 balls, 6 cm,
//! 20 kg/m3, dropped in rows of 16 and layered upwards; l1_cost's scene), over 600 frames (10 s at 60 Hz) in three
//! phases: falling (frames 1-200), settling (201-400) and mostly asleep (401-600). It reports each phase's median and
//! mean step time, and the whole run's.
//!
//! Every configuration runs `runs` times (default 5), interleaved (on, off, on, off, ...) so that drift hits both;
//! each frame's figure is the minimum over the runs. Release only, on a quiet machine:
//! `cargo run --release --locked -p pe-physics --example canonical_cost [runs] [workers]`.

use std::time::Instant;

use pe_physics::{BodyDesc, BodyKind, Geometry, ObjectId, PhysicsConfig, PhysicsWorld, ShapeDesc};

const DT: f32 = 1.0 / 60.0;
const FRAMES: usize = 600;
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

/// Each frame's step time, µs.
fn run(config: PhysicsConfig, balls: u32) -> Vec<f64> {
    let mut pw = build(config, balls);
    (0..FRAMES)
        .map(|_| {
            let t = Instant::now();
            pw.step(DT).expect("step");
            t.elapsed().as_secs_f64() * 1e6
        })
        .collect()
}

fn median(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len() as f64
}

fn main() {
    let mut args = std::env::args().skip(1);
    let runs: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(5);
    let workers: i32 = args.next().and_then(|a| a.parse().ok()).unwrap_or(1);
    let on = PhysicsConfig::engine().with_workers(workers);
    let off = PhysicsConfig { canonical_rules: false, ..on };
    for balls in [500u32, 850] {
        let (mut best_on, mut best_off) = (vec![f64::INFINITY; FRAMES], vec![f64::INFINITY; FRAMES]);
        let (mut worst_on, mut worst_off) = (vec![0.0f64; FRAMES], vec![0.0f64; FRAMES]);
        let (mut totals_on, mut totals_off) = (Vec::new(), Vec::new());
        for r in 0..runs {
            eprintln!("run {} / {runs}: {balls} balls, {workers} workers", r + 1);
            for (config, best, worst, totals) in [
                (on, &mut best_on, &mut worst_on, &mut totals_on),
                (off, &mut best_off, &mut worst_off, &mut totals_off),
            ] {
                let times = run(config, balls);
                totals.push(times.iter().sum::<f64>() / 1e3);
                for ((b, w), t) in best.iter_mut().zip(worst.iter_mut()).zip(times) {
                    *b = b.min(t);
                    *w = w.max(t);
                }
            }
        }
        // Spread: each run's whole-run total (ms), and the median over frames of (max - min) / min across the runs
        // (frames whose min is 0, an asleep world's, left out).
        let spread = |best: &[f64], worst: &[f64]| {
            median(
                &best
                    .iter()
                    .zip(worst)
                    .filter(|(b, _)| **b > 0.0)
                    .map(|(b, w)| 100.0 * (w - b) / b)
                    .collect::<Vec<_>>(),
            )
        };
        let fmt = |v: &[f64]| v.iter().map(|t| format!("{t:.1}")).collect::<Vec<_>>().join(" ");
        println!("-- {balls} balls: run totals ms, on [{}], off [{}]", fmt(&totals_on), fmt(&totals_off));
        println!(
            "-- {balls} balls: per-frame spread across runs (median of (max - min) / min): on {:.1}%, off {:.1}%",
            spread(&best_on, &worst_on),
            spread(&best_off, &worst_off)
        );
        println!("== {balls} balls, {workers} workers, {runs} runs (min over runs per frame; step µs) ==");
        println!(
            "{:<22} {:>10} {:>10} {:>10} {:>10} {:>9}",
            "phase", "on med", "off med", "on mean", "off mean", "mean +%"
        );
        for (name, range) in [
            ("falling 1-200", 0..200),
            ("settling 201-400", 200..400),
            ("asleep 401-600", 400..600),
            ("all 1-600", 0..600),
        ] {
            let (a, b) = (&best_on[range.clone()], &best_off[range]);
            let (ma, mb) = (mean(a), mean(b));
            println!(
                "{name:<22} {:>10.1} {:>10.1} {:>10.1} {:>10.1} {:>8.1}%",
                median(a),
                median(b),
                ma,
                mb,
                100.0 * (ma - mb) / mb
            );
        }
    }
}
