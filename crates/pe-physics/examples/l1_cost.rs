//! The cost of L1's id-free physics hash (re-solve step 4, track Q): in the ball pit (500 and 850 balls, 6 cm, 18 g,
//! dropped in rows of 16 and layered upwards), the time of `physics_hash` (every group's digest and the shared
//! digest, composed) against `check_hash` (the whole-image hash it replaces as `physics_global`), and of
//! `group_digests` alone. It also times a root's physics part as pe-replica's `physics_rows` takes it, before and
//! after the switch: the transfer serialized and its bytes hashed (`CheckHash::of`, the old `physics_global`), against
//! the transfer serialized (still kept for snapshots) plus `physics_hash`. Both are measured every 30 frames over 600 frames (10 s at 60 Hz): while the balls fall,
//! while they settle and once most sleep. It also reports the group count and the step time.
//!
//! Every configuration runs `runs` times (default 3), interleaved so that drift hits all. Release only:
//! `cargo run --release --locked -p pe-physics --example l1_cost [runs]`.

use std::time::Instant;

use pe_physics::{BodyDesc, BodyKind, CheckHash, Geometry, ObjectId, PhysicsConfig, PhysicsWorld, ShapeDesc};

const DT: f32 = 1.0 / 60.0;
const FRAMES: usize = 600;
const EVERY: usize = 30;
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

fn build(balls: u32) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).expect("a world");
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

/// One sample: frame, step µs, check_hash µs, physics_hash µs, group_digests µs, groups, root before µs, root after µs.
type Sample = (usize, f64, f64, f64, f64, usize, f64, f64);

fn micros(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e6
}

fn run(balls: u32) -> Vec<Sample> {
    let mut pw = build(balls);
    let mut out = Vec::new();
    let mut step_us = 0.0;
    for f in 1..=FRAMES {
        let t = Instant::now();
        pw.step(DT).expect("step");
        step_us += micros(t);
        if f % EVERY == 0 {
            let t = Instant::now();
            let c = pw.check_hash().expect("check hash");
            let check = micros(t);
            let t = Instant::now();
            let p = pw.physics_hash().expect("physics hash");
            let phys = micros(t);
            let t = Instant::now();
            let g = pw.group_digests().expect("group digests");
            let groups_us = micros(t);
            let t = Instant::now();
            let bytes = pw.save_transfer().expect("transfer").to_bytes();
            let old = CheckHash::of(&bytes);
            let before = micros(t);
            let t = Instant::now();
            let bytes2 = pw.save_transfer().expect("transfer").to_bytes();
            let new = pw.physics_hash().expect("physics hash");
            let after = micros(t);
            std::hint::black_box((c, p, old, new, bytes.len(), bytes2.len()));
            out.push((f, step_us / EVERY as f64, check, phys, groups_us, g.len(), before, after));
            step_us = 0.0;
        }
    }
    out
}

fn main() {
    let runs: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(3);
    let counts = [500u32, 850];
    let mut all: Vec<Vec<Vec<Sample>>> = vec![Vec::new(); counts.len()];
    for r in 0..runs {
        for (k, &n) in counts.iter().enumerate() {
            eprintln!("run {} / {runs}: {n} balls", r + 1);
            all[k].push(run(n));
        }
    }
    for (k, &n) in counts.iter().enumerate() {
        println!("== {n} balls, {runs} runs (min over runs per frame; µs) ==");
        println!("frame  step  check_hash  physics_hash  group_digests  groups  ratio  root_before  root_after  added");
        let rows = all[k][0].len();
        let (mut sc, mut sp, mut sb, mut sa) = (0.0, 0.0, 0.0, 0.0);
        for i in 0..rows {
            let min = |f: fn(&Sample) -> f64| all[k].iter().map(|r| f(&r[i])).fold(f64::INFINITY, f64::min);
            let (step, check, phys, groups) = (min(|s| s.1), min(|s| s.2), min(|s| s.3), min(|s| s.4));
            let (before, after) = (min(|s| s.6), min(|s| s.7));
            let s = &all[k][0][i];
            assert!(all[k].iter().all(|r| r[i].5 == s.5), "the group count is the same in every run");
            sc += check;
            sp += phys;
            sb += before;
            sa += after;
            println!(
                "{:5} {:6.0} {:11.0} {:13.0} {:14.0} {:7} {:6.2} {:12.0} {:11.0} {:6.0}",
                s.0,
                step,
                check,
                phys,
                groups,
                s.5,
                phys / check,
                before,
                after,
                after - before
            );
        }
        println!(
            "mean check_hash {:.0} µs, physics_hash {:.0} µs, ratio {:.2}",
            sc / rows as f64,
            sp / rows as f64,
            sp / sc
        );
        println!(
            "mean root physics part: before {:.0} µs, after {:.0} µs, added {:.0} µs ({:.2}x)",
            sb / rows as f64,
            sa / rows as f64,
            (sa - sb) / rows as f64,
            sa / sb
        );
    }
}
