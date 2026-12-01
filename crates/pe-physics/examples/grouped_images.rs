//! E10 (re-solve step 4, track P step 3): what keyframe images cost by group, copy-on-write, against today's
//! whole-world image, over the same history (@engine-architect's budget question). A keyframe every 4 frames for
//! 30 s; per keyframe, the whole image's bytes and the grouped image's new bytes (its groups not shared with the
//! keyframe before), the share of bodies in shared groups, and each save's time. Local: changes no result.
//!
//! `cargo run --release -p pe-physics --example grouped_images`. Scenes: the ball pit at 500 and 850 balls (one
//! group while it moves), and rooms: 24 piles of 10 boxes, one stirred at a time, the rest asleep.

use std::sync::Arc;
use std::time::Instant;

use pe_physics::{
    BodyDesc, BodyKind, GROUPED_MIN_RESTING, Geometry, GroupedImage, Keyframe, ObjectId, PhysicsConfig, PhysicsWorld,
    Push, ShapeDesc,
};

const DT: f32 = 1.0 / 60.0;
const FRAMES: u64 = 1800;
const SPACING: u64 = 4;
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

const ROOMS: u32 = 24;
const PER_ROOM: u32 = 10;

fn rooms(config: PhysicsConfig) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(config).expect("a world");
    pw.add_body(id(1), &static_box([0.0, -0.5, 0.0], [60.0, 0.5, 60.0])).expect("floor");
    for r in 0..ROOMS {
        let (cx, cz) = (f64::from(r % 6) * 16.0 - 40.0, f64::from(r / 6) * 16.0 - 24.0);
        for n in 0..PER_ROOM {
            let at = [
                cx + 0.9 * f64::from(n % 3) + 0.05 * jitter(n),
                0.4 + 0.85 * f64::from(n / 3),
                cz + 0.1 * jitter(n + r),
            ];
            let desc = BodyDesc::new(BodyKind::Dynamic, at)
                .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.4, 0.4, 0.4] }).with_density(1.0));
            pw.add_body(id(1000 + r * 100 + n), &desc).expect("box");
        }
    }
    pw
}

/// Rooms: every 15 frames a box of the stirred room (a new room every 2 s) is kicked.
fn stir_rooms(pw: &mut PhysicsWorld, f: u64) {
    if f.is_multiple_of(15) {
        let room = ((f / 120) % u64::from(ROOMS)) as u32;
        let n = ((f / 15) % u64::from(PER_ROOM)) as u32;
        pw.push(id(1000 + room * 100 + n), Push::Impulse([0.5, 6.0, -0.3])).expect("kick");
    }
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn measure(name: &str, mut pw: PhysicsWorld, stir: fn(&mut PhysicsWorld, u64)) {
    let mut prev: Option<GroupedImage> = None;
    let (mut whole, mut grouped, mut reused, mut bodies) = (0usize, 0usize, 0usize, 0usize);
    let (mut t_whole, mut t_grouped) = (Vec::new(), Vec::new());
    let (mut steady_whole, mut steady_grouped, mut keyframes, mut steady) = (0usize, 0usize, 0usize, 0usize);
    for f in 0..FRAMES {
        if f.is_multiple_of(SPACING) {
            let t = Instant::now();
            let image = pw.save_image().expect("image");
            t_whole.push(t.elapsed().as_secs_f64() * 1e6);
            let w = image.world_bytes().len();
            let t = Instant::now();
            let (g, counts) = pw.save_grouped(prev.as_ref()).expect("grouped");
            t_grouped.push(t.elapsed().as_secs_f64() * 1e6);
            let new: usize = g
                .groups
                .iter()
                .filter(|(k, s)| !prev.as_ref().and_then(|p| p.groups.get(*k)).is_some_and(|o| Arc::ptr_eq(o, s)))
                .map(|(_, s)| s.group().bytes())
                .sum();
            whole += w;
            grouped += new;
            reused += counts.shared_bodies;
            bodies += counts.bodies;
            keyframes += 1;
            if f >= FRAMES / 3 {
                steady_whole += w;
                steady_grouped += new;
                steady += 1;
            }
            prev = Some(g);
        }
        stir(&mut pw, f);
        pw.step(DT).expect("step");
    }
    let per_s = 60.0 / SPACING as f64;
    println!(
        "RESULT grouped_images scene={name} keyframes={keyframes} whole_mean_bytes={} grouped_new_mean_bytes={}          whole_per_s={} grouped_per_s={} steady_whole_per_s={} steady_grouped_per_s={} reused_bodies_pct={:.1}          save_us_median whole={:.0} grouped={:.0}",
        whole / keyframes,
        grouped / keyframes,
        (whole as f64 / keyframes as f64 * per_s) as usize,
        (grouped as f64 / keyframes as f64 * per_s) as usize,
        (steady_whole as f64 / steady as f64 * per_s) as usize,
        (steady_grouped as f64 / steady as f64 * per_s) as usize,
        100.0 * reused as f64 / bodies.max(1) as f64,
        median(&mut t_whole),
        median(&mut t_grouped),
    );
}

/// The mixed ring ([`PhysicsWorld::save_keyframe`] at [`GROUPED_MIN_RESTING`]): per keyframe, a whole image's bytes
/// or the grouped image's new bytes, against the whole image's every time.
fn measure_ring(name: &str, mut pw: PhysicsWorld, stir: fn(&mut PhysicsWorld, u64)) {
    let mut prev: Option<Keyframe> = None;
    let (mut ring, mut whole_only, mut wholes, mut keyframes, mut steady_ring, mut steady_whole, mut steady) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut t_ring = Vec::new();
    for f in 0..FRAMES {
        if f.is_multiple_of(SPACING) {
            let t = Instant::now();
            let (kf, _) = pw.save_keyframe(prev.as_ref(), GROUPED_MIN_RESTING).expect("keyframe");
            t_ring.push(t.elapsed().as_secs_f64() * 1e6);
            let w = pw.save_image().expect("image").world_bytes().len();
            let cost = match (&kf, &prev) {
                (Keyframe::Whole { image, .. }, _) => {
                    wholes += 1;
                    image.world_bytes().len()
                }
                (Keyframe::Grouped(g), p) => {
                    let p = match p {
                        Some(Keyframe::Grouped(p)) => Some(p),
                        _ => None,
                    };
                    g.groups
                        .iter()
                        .filter(|(k, s)| !p.and_then(|p| p.groups.get(*k)).is_some_and(|o| Arc::ptr_eq(o, s)))
                        .map(|(_, s)| s.group().bytes())
                        .sum()
                }
            };
            ring += cost;
            whole_only += w;
            keyframes += 1;
            if f >= FRAMES / 3 {
                steady_ring += cost;
                steady_whole += w;
                steady += 1;
            }
            prev = Some(kf);
        }
        stir(&mut pw, f);
        pw.step(DT).expect("step");
    }
    let per_s = 60.0 / SPACING as f64;
    println!(
        "RESULT ring scene={name} keyframes={keyframes} whole_keyframes={wholes} ring_per_s={} whole_per_s={}          steady_ring_per_s={} steady_whole_per_s={} ring_over_whole={:.3} save_us_median={:.0}",
        (ring as f64 / keyframes as f64 * per_s) as usize,
        (whole_only as f64 / keyframes as f64 * per_s) as usize,
        (steady_ring as f64 / steady as f64 * per_s) as usize,
        (steady_whole as f64 / steady as f64 * per_s) as usize,
        ring as f64 / whole_only as f64,
        median(&mut t_ring),
    );
}

fn main() {
    let config = PhysicsConfig::engine();
    measure("pit500", build(config, 500), |_, _| {});
    measure("pit850", build(config, 850), |_, _| {});
    measure("rooms", rooms(config), stir_rooms);
    measure_ring("pit500", build(config, 500), |_, _| {});
    measure_ring("pit850", build(config, 850), |_, _| {});
    measure_ring("rooms", rooms(config), stir_rooms);
}
