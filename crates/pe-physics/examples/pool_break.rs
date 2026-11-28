//! The pool table's break-shot spike (@ticket:primordial-engine/m2-pool-table-a-playable-physics-pool-table-vr-a,
//! step 1): a 9-ft table at real scale (bed 2.54 x 1.27 m, balls r = 28.575 mm and 170 g), its table one compound
//! body of boxes as pe-replica builds them (an offset box is the hull of its corners), 15 balls racked and a cue ball
//! fired into them. It counts what continuous collision must stop at break speed:
//!
//! - **pass:** two balls whose straight paths over a frame overlap by more than [`DEEP`] with no hard hit between
//!   them that frame (Box3D reports a hit at 1 m/s or more), so one went through the other;
//! - **cushion:** a ball beyond a cushion's nose line, at bed height, away from every pocket mouth;
//! - **bed:** a ball sunk more than [`DEEP`] into the bed inside the playing area;
//! - **lost:** a ball off the table altogether (floor, or out past the rails);
//! - **overlap:** the deepest ball-ball overlap seen at a frame's end.
//!
//! For each table (static, or dynamic at about 300 kg and allowed to sleep: the coordinator's C2), bullets (none, the
//! cue ball, all 16), tick rate (60, 120 Hz) and speed (4 to 16 m/s), straight on and 2 % off, it reports those counts,
//! the pocketed balls and the mean step time. Before the shot the rack settles for [`SETTLE`] frames, which measures
//! stability: each ball's drift, the table's, and whether all sleep. Every case runs twice and compares Box3D's
//! state hash. Release only: `cargo run --release --locked -p pe-physics --example pool_break`.

use std::time::Instant;

use pe_physics::{BodyDesc, BodyKind, Geometry, ObjectId, PhysicsConfig, PhysicsWorld, ShapeDesc};

const R: f32 = 0.028_575;
const BALL_KG: f32 = 0.17;
/// Half the playing area: 2.54 x 1.27 m between the cushions' noses.
const LX: f32 = 1.27;
const LZ: f32 = 0.635;
/// The bed's top above the floor.
const H: f32 = 0.80;
/// The corner pocket's gap along each side from the corner, and half the side pocket's gap.
const CORNER: f32 = 0.08;
const SIDE: f32 = 0.065;
/// Cushion nose height above the bed (0.635 of the ball's diameter) and its half-height.
const NOSE: f32 = 0.0363;
const CUSHION_HALF_H: f32 = 0.02;
/// The cushion-and-rail width outward from the nose.
const RAIL_W: f32 = 0.15;
/// The depth that counts as a tunnel, not a contact (linear slop is 5 mm).
const DEEP: f32 = 0.010;
const SETTLE: usize = 180;
const SHOT: usize = 480;

const TABLE: u32 = 1;
const FLOOR: u32 = 2;
const CUE: u32 = 100;

fn id(n: u32) -> ObjectId {
    ObjectId::from_u128((7u128 << 32) | u128::from(n))
}

/// The hull of a box's eight corners, offset by `c` in the body's frame (pe-replica's compound child box).
fn offset_box(c: [f32; 3], h: [f32; 3]) -> Geometry {
    let mut points = Vec::with_capacity(8);
    for i in 0..8u8 {
        let s = |bit: u8| if i & bit != 0 { 1.0 } else { -1.0 };
        points.push([c[0] + s(1) * h[0], c[1] + s(2) * h[1], c[2] + s(4) * h[2]]);
    }
    Geometry::Hull { points }
}

/// The table's boxes (centre, half extents, density) in its frame, origin on the floor below the bed's centre. Its
/// material is per body, as in the world model (Body.friction, Body.restitution): cloth, cushions and rails share one.
fn table_boxes() -> Vec<([f32; 3], [f32; 3], f32)> {
    let mut b = Vec::new();
    let slate = 1600.0;
    let wood = 600.0;
    // The bed, exactly the playing area: a ball whose centre crosses its edge at a pocket's gap falls.
    b.push(([0.0, H - 0.025, 0.0], [LX, 0.025, LZ], slate));
    let cy = H + NOSE;
    let w = RAIL_W / 2.0;
    // Long cushions: two per side, from the corner gap to the side gap.
    let long_half = (LX - CORNER - SIDE) / 2.0;
    let long_cx = SIDE + long_half;
    for sx in [-1.0, 1.0] {
        for sz in [-1.0, 1.0] {
            b.push(([sx * long_cx, cy, sz * (LZ + w)], [long_half, CUSHION_HALF_H, w], wood));
        }
    }
    // Short cushions, one per end.
    for sx in [-1.0, 1.0] {
        b.push(([sx * (LX + w), cy, 0.0], [w, CUSHION_HALF_H, LZ - CORNER], wood));
    }
    // The catch tray under the bed, with walls, and an apron from it up to the rails.
    let tray_y = H - 0.25;
    let (ox, oz) = (LX + RAIL_W, LZ + RAIL_W);
    b.push(([0.0, tray_y, 0.0], [ox, 0.02, oz], wood));
    for sz in [-1.0, 1.0] {
        b.push(([0.0, (tray_y + H) / 2.0, sz * (oz - 0.02)], [ox, (H - tray_y) / 2.0, 0.02], wood));
    }
    for sx in [-1.0, 1.0] {
        b.push(([sx * (ox - 0.02), (tray_y + H) / 2.0, 0.0], [0.02, (H - tray_y) / 2.0, oz], wood));
    }
    // Four legs.
    for sx in [-1.0, 1.0] {
        for sz in [-1.0, 1.0] {
            b.push(([sx * (LX - 0.1), tray_y / 2.0, sz * (LZ - 0.1)], [0.06, tray_y / 2.0 - 0.02, 0.06], wood));
        }
    }
    b
}

#[derive(Clone, Copy, PartialEq)]
enum Bullets {
    None,
    Cue,
    All,
}

#[derive(Clone, Copy)]
struct Case {
    dynamic_table: bool,
    bullets: Bullets,
    hz: u32,
    speed: f32,
    off: f32,
}

#[derive(Default, Debug, Clone, Copy, PartialEq)]
struct Outcome {
    pass: u32,
    cushion: u32,
    bed: u32,
    lost: u32,
    pocketed: u32,
    overlap_mm: f32,
    settle_drift_mm: f32,
    sink_mm: f32,
    table_drift_mm: f32,
    asleep_before_shot: bool,
    step_us: f64,
    hash: u64,
}

fn rack() -> Vec<[f64; 3]> {
    let d = 2.0 * f64::from(R) + 0.0002;
    let apex = f64::from(LX) / 2.0;
    let y = f64::from(H + R);
    let mut out = Vec::new();
    for k in 0..5 {
        for j in 0..=k {
            let x = apex + f64::from(k) * d * 3f64.sqrt() / 2.0;
            let z = (f64::from(j) - f64::from(k) / 2.0) * d;
            out.push([x, y, z]);
        }
    }
    out
}

fn build(case: Case) -> PhysicsWorld {
    let config = PhysicsConfig::engine().with_tick_rate(case.hz).expect("a rate");
    let mut pw = PhysicsWorld::new(config).expect("a world");
    let floor = BodyDesc::new(BodyKind::Static, [0.0, -0.5, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [6.0, 0.5, 6.0] }));
    pw.add_body(id(FLOOR), &floor).expect("floor");
    let kind = if case.dynamic_table { BodyKind::Dynamic } else { BodyKind::Static };
    let mut table = BodyDesc::new(kind, [0.0; 3]);
    for (c, h, density) in table_boxes() {
        let mut s = ShapeDesc::new(offset_box(c, h)).with_density(density).with_friction(0.8).with_restitution(0.75);
        s.rolling_resistance = 0.0;
        table = table.with_shape(s);
    }
    pw.add_body(id(TABLE), &table).expect("table");
    let density = BALL_KG / (4.0 / 3.0 * std::f32::consts::PI * R * R * R);
    let ball = |at: [f64; 3], bullet: bool| {
        let mut s = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: R })
            .with_density(density)
            .with_friction(0.05)
            .with_restitution(0.93);
        s.rolling_resistance = 0.01;
        let mut d = BodyDesc::new(BodyKind::Dynamic, at).with_shape(s);
        d.linear_damping = 0.0;
        d.angular_damping = 0.05;
        d.bullet = bullet;
        d
    };
    for (n, at) in rack().into_iter().enumerate() {
        pw.add_body(id(CUE + 1 + n as u32), &ball(at, case.bullets == Bullets::All)).expect("ball");
    }
    let cue_at = [-f64::from(LX) / 2.0, f64::from(H + R), 0.0];
    pw.add_body(id(CUE), &ball(cue_at, case.bullets != Bullets::None)).expect("cue ball");
    pw
}

fn balls() -> impl Iterator<Item = u32> {
    CUE..=CUE + 15
}

fn near_pocket(x: f32, z: f32) -> bool {
    let corner = x.abs() > LX - CORNER - 0.03 && z.abs() > LZ - CORNER - 0.03;
    let side = x.abs() < SIDE + 0.03 && z.abs() > LZ - 0.03;
    corner || side
}

/// A position in the table's frame (the table barely turns: its translation is enough at this depth).
fn local(p: [f64; 3], t: [f64; 3]) -> [f32; 3] {
    [(p[0] - t[0]) as f32, (p[1] - t[1]) as f32, (p[2] - t[2]) as f32]
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn run(case: Case) -> Outcome {
    let mut pw = build(case);
    let dt = 1.0 / case.hz as f32;
    let scale = |frames: usize| frames * case.hz as usize / 60;
    let mut out = Outcome::default();
    let start: Vec<[f64; 3]> = balls().map(|b| pw.pose(id(b)).unwrap().position).collect();
    for _ in 0..scale(SETTLE) {
        pw.step(dt).expect("step");
    }
    let table0 = pw.pose(id(TABLE)).unwrap().position;
    let table_y0 = table0[1];
    for (k, b) in balls().enumerate() {
        let p = pw.pose(id(b)).unwrap().position;
        let drift = dist(local(p, [0.0; 3]), local(start[k], [0.0; 3])) * 1000.0;
        out.settle_drift_mm = out.settle_drift_mm.max(drift);
        out.sink_mm = out.sink_mm.max(((f64::from(H + R) - (p[1] - table_y0)) * 1000.0) as f32);
    }
    out.table_drift_mm = dist(local(table0, [0.0; 3]), [0.0; 3]) * 1000.0;
    out.asleep_before_shot = pw.awake_body_count() == 0;
    pw.set_velocity(id(CUE), [case.speed, 0.0, case.speed * case.off], [0.0; 3]).expect("shot");
    let mut flagged = [false; 16];
    let mut prev: Vec<[f32; 3]> = balls().map(|b| local(pw.pose(id(b)).unwrap().position, table0)).collect();
    let mut spent = 0.0f64;
    for _ in 0..scale(SHOT) {
        let t = Instant::now();
        pw.step(dt).expect("step");
        spent += t.elapsed().as_secs_f64();
        let tp = pw.pose(id(TABLE)).unwrap().position;
        let now: Vec<[f32; 3]> = balls().map(|b| local(pw.pose(id(b)).unwrap().position, tp)).collect();
        let hits = pw.hits();
        let hit = |i: usize, j: usize| {
            let (a, b) = (id(CUE + i as u32), id(CUE + j as u32));
            hits.iter().any(|h| (h.a == a && h.b == b) || (h.a == b && h.b == a))
        };
        for i in 0..16 {
            for j in i + 1..16 {
                let d0 = [prev[j][0] - prev[i][0], prev[j][1] - prev[i][1], prev[j][2] - prev[i][2]];
                let d1 = [now[j][0] - now[i][0], now[j][1] - now[i][1], now[j][2] - now[i][2]];
                let m = [d1[0] - d0[0], d1[1] - d0[1], d1[2] - d0[2]];
                let mm = m[0] * m[0] + m[1] * m[1] + m[2] * m[2];
                let s =
                    if mm > 0.0 { (-(d0[0] * m[0] + d0[1] * m[1] + d0[2] * m[2]) / mm).clamp(0.0, 1.0) } else { 0.0 };
                let closest = dist([d0[0] + s * m[0], d0[1] + s * m[1], d0[2] + s * m[2]], [0.0; 3]);
                if closest < 2.0 * R - DEEP && !hit(i, j) {
                    out.pass += 1;
                }
                out.overlap_mm = out.overlap_mm.max((2.0 * R - dist(now[i], now[j])) * 1000.0);
            }
        }
        for (k, p) in now.iter().enumerate() {
            if flagged[k] {
                continue;
            }
            let [x, y, z] = *p;
            let inside = x.abs() < LX - 0.01 && z.abs() < LZ - 0.01;
            if y < 0.3 || x.abs() > LX + RAIL_W + 0.1 || z.abs() > LZ + RAIL_W + 0.1 || y > H + 0.5 {
                out.lost += 1;
                flagged[k] = true;
            } else if y > H - 0.02 && (x.abs() > LX + 0.005 || z.abs() > LZ + 0.005) && !near_pocket(x, z) {
                out.cushion += 1;
                flagged[k] = true;
            } else if inside && y < H + R - DEEP && !near_pocket(x, z) {
                out.bed += 1;
                flagged[k] = true;
            }
        }
        prev = now;
    }
    out.pocketed = prev.iter().filter(|p| p[1] < H - 0.1).count() as u32;
    out.overlap_mm = out.overlap_mm.max(0.0);
    out.step_us = spent / scale(SHOT) as f64 * 1e6;
    out.hash = pw.box3d_hash().expect("hash");
    out
}

fn main() {
    println!(
        "table bullets hz speed off | pass cushion bed lost pocketed overlap_mm | settle_mm sink_mm table_mm asleep | step_us same"
    );
    for dynamic_table in [false, true] {
        for bullets in [Bullets::None, Bullets::Cue, Bullets::All] {
            for hz in [60u32, 120] {
                for speed in [4.0f32, 8.0, 12.0, 16.0] {
                    for off in [0.0f32, 0.02] {
                        let case = Case { dynamic_table, bullets, hz, speed, off };
                        let a = run(case);
                        let b = run(case);
                        let name = match bullets {
                            Bullets::None => "none",
                            Bullets::Cue => "cue",
                            Bullets::All => "all",
                        };
                        println!(
                            "{} {} {} {} {} | {} {} {} {} {} {:.1} | {:.2} {:.2} {:.2} {} | {:.0} {}",
                            if dynamic_table { "dyn" } else { "static" },
                            name,
                            hz,
                            speed,
                            off,
                            a.pass,
                            a.cushion,
                            a.bed,
                            a.lost,
                            a.pocketed,
                            a.overlap_mm,
                            a.settle_drift_mm,
                            a.sink_mm,
                            a.table_drift_mm,
                            a.asleep_before_shot,
                            (a.step_us + b.step_us) / 2.0,
                            a.hash == b.hash
                        );
                    }
                }
            }
        }
    }
}
