//! The pool table as the replica builds it (@ticket:primordial-engine/m2-pool-table-a-playable-physics-pool-table-vr-a):
//! the home's starter content (pe-world `preset::pool`) through the edit path, its bodies from the world's rows through
//! pe-replica's `WorldModel::body` and `bodies::desc`, and the break of pe-physics's `examples/pool_break.rs` on them.
//!
//! Per break it reports, with @vdw-physics's additions: balls through balls (`pass`, as the spike), the
//! largest end-of-frame overlap per pair kind (ball-ball, ball past a cushion's nose, ball into the bed, mm), balls off
//! the table or jumped onto the rails, pocketed balls, the swept counters (most pairs in a sub-step's step, distance
//! queries, holds, sub-steps whose budget ran out), the mean step time, and whether 1 and 4 workers end at the same
//! Box3D state hash (and a second 1-worker run too).
//!
//! Release only: `cargo run --release --locked -p pe-replica --example pool_home`.

use std::time::Instant;

use pe_physics::{ObjectId, PhysicsConfig, PhysicsWorld};
use pe_replica::PeWorld;
use pe_replica::bodies::desc;
use pe_replica::world::WorldModel;
use pe_seams::{DomainId, Pos};
use pe_world::BlobStore;
use pe_world::preset::home::{POOL_TABLE_AT, home_on, starter};
use pe_world::preset::pool::{self, names};
use pe_world::preset::{find, genesis_line};

const SETTLE: usize = 180;
const SHOT: usize = 480;
const DEEP: f32 = 0.010;
const R: f32 = pool::BALL_R;
const H: f32 = pool::BED_TOP;
const LX: f32 = pool::HALF_X;
const LZ: f32 = pool::HALF_Z;

struct Scene {
    pw: PhysicsWorld,
    table: ObjectId,
    balls: Vec<ObjectId>,
    cue_ball: ObjectId,
    origin: Pos,
}

fn scene(hz: u32, workers: i32) -> Scene {
    let blobs = BlobStore::default();
    let home = home_on(genesis_line(b"pool_home"), 3, blobs, Pos::ORIGIN, &starter()).expect("the home");
    let world = home.world;
    let mut balls = vec![find(&world, names::CUE_BALL).expect("the cue ball")];
    for n in 1..=15 {
        balls.push(find(&world, &format!("{}{n}", names::BALL_PREFIX)).expect("a ball"));
    }
    let table = find(&world, names::TABLE).expect("the table");
    let pe = PeWorld::new(world, DomainId(0));
    let settings = pe.settings();
    let config =
        PhysicsConfig { gravity: settings.gravity, ..PhysicsConfig::engine() }.with_tick_rate(hz).expect("a rate");
    let mut pw = PhysicsWorld::new(config).expect("a world");
    pw.set_workers(workers);
    for id in pe.physical() {
        if let Ok(Some(row)) = pe.body(id) {
            pw.add_body(id, &desc(&row, settings.origin)).expect("a body");
        }
    }
    Scene { pw, table, cue_ball: balls[0], balls, origin: settings.origin }
}

fn near_pocket(x: f32, z: f32) -> bool {
    let corner = x.abs() > LX - pool::CORNER_GAP - 0.03 && z.abs() > LZ - pool::CORNER_GAP - 0.03;
    let side = x.abs() < pool::SIDE_GAP + 0.03 && z.abs() > LZ - 0.03;
    corner || side
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[derive(Default, Debug, Clone, Copy)]
struct Out {
    pass: u32,
    ball_mm: f32,
    cushion_mm: f32,
    bed_mm: f32,
    jump_mm: f32,
    off: u32,
    pocketed: u32,
    pairs: i32,
    iterations: i64,
    holds: i64,
    exhausted: i64,
    step_us: f64,
    asleep: bool,
    hash: u64,
}

fn run(hz: u32, workers: i32, speed: f32, aim: f32) -> Out {
    let mut s = scene(hz, workers);
    let dt = 1.0 / hz as f32;
    let scale = |f: usize| f * hz as usize / 60;
    let mut out = Out::default();
    for _ in 0..scale(SETTLE) {
        s.pw.step(dt).expect("step");
    }
    out.asleep = s.pw.awake_body_count() == 0;
    // Positions in the table's floor frame: the table body sits at the bed's centre.
    let at = |pw: &PhysicsWorld, id: ObjectId, t: [f64; 3]| {
        let p = pw.pose(id).unwrap().position;
        let bed_c = f64::from(H) - 0.025;
        [(p[0] - t[0]) as f32, (p[1] - t[1] + bed_c) as f32, (p[2] - t[2]) as f32]
    };
    let _ = s.origin;
    s.pw.set_velocity(s.cue_ball, [speed, 0.0, speed * aim], [0.0; 3]).expect("shot");
    let t0 = s.pw.pose(s.table).unwrap().position;
    let mut prev: Vec<[f32; 3]> = s.balls.iter().map(|&b| at(&s.pw, b, t0)).collect();
    let mut gone = [false; 16];
    let mut spent = 0.0;
    for _ in 0..scale(SHOT) {
        let t = Instant::now();
        s.pw.step(dt).expect("step");
        spent += t.elapsed().as_secs_f64();
        let c = s.pw.raw().swept_counters;
        out.pairs = out.pairs.max(c.pairs);
        out.iterations += i64::from(c.iterations);
        out.holds += i64::from(c.holds);
        out.exhausted += i64::from(c.exhausted);
        let tp = s.pw.pose(s.table).unwrap().position;
        let now: Vec<[f32; 3]> = s.balls.iter().map(|&b| at(&s.pw, b, tp)).collect();
        let hits = s.pw.hits();
        for i in 0..16 {
            for j in i + 1..16 {
                let (a, b) = (s.balls[i], s.balls[j]);
                let hit = hits.iter().any(|h| (h.a == a && h.b == b) || (h.a == b && h.b == a));
                let d0: Vec<f32> = (0..3).map(|k| prev[j][k] - prev[i][k]).collect();
                let m: Vec<f32> = (0..3).map(|k| now[j][k] - now[i][k] - d0[k]).collect();
                let mm: f32 = m.iter().map(|v| v * v).sum();
                let u = if mm > 0.0 { (-(0..3).map(|k| d0[k] * m[k]).sum::<f32>() / mm).clamp(0.0, 1.0) } else { 0.0 };
                let closest = (0..3).map(|k| (d0[k] + u * m[k]).powi(2)).sum::<f32>().sqrt();
                if closest < 2.0 * R - DEEP && !hit {
                    out.pass += 1;
                }
                out.ball_mm = out.ball_mm.max((2.0 * R - dist(now[i], now[j])) * 1000.0);
            }
        }
        for (k, p) in now.iter().enumerate() {
            let [x, y, z] = *p;
            if x.abs() < LX && z.abs() < LZ {
                out.jump_mm = out.jump_mm.max((y - H - R) * 1000.0);
            }
            let on_bed = y > H && y < H + 2.0 * R;
            if on_bed && !near_pocket(x, z) {
                let past = (x.abs() - (LX - R)).max(z.abs() - (LZ - R));
                out.cushion_mm = out.cushion_mm.max(past * 1000.0);
                if x.abs() < LX && z.abs() < LZ {
                    out.bed_mm = out.bed_mm.max((H + R - y) * 1000.0);
                }
            }
            let off_table = y < 0.3 || x.abs() > LX + pool::RAIL_W + 0.1 || z.abs() > LZ + pool::RAIL_W + 0.1;
            let on_rail = y > H + 2.0 * R && (x.abs() > LX || z.abs() > LZ);
            if !gone[k] && (off_table || on_rail) {
                out.off += 1;
                gone[k] = true;
            }
        }
        prev = now;
    }
    out.pocketed = prev.iter().filter(|p| p[1] < H - 0.1 && p[1] > 0.3).count() as u32;
    out.step_us = spent / scale(SHOT) as f64 * 1e6;
    out.hash = s.pw.box3d_hash().expect("hash");
    out
}

fn main() {
    let _ = POOL_TABLE_AT;
    println!(
        "hz speed aim | pass ball_mm cushion_mm bed_mm jump_mm off pocketed | pairs iterations holds exhausted | step_us asleep | same_1x2 same_1v4"
    );
    for hz in [60u32, 120] {
        for speed in [4.0f32, 8.0, 12.0, 16.0] {
            for aim in [0.0f32, 0.02, -0.05] {
                let a = run(hz, 1, speed, aim);
                let b = run(hz, 1, speed, aim);
                let c = run(hz, 4, speed, aim);
                println!(
                    "{hz} {speed} {aim} | {} {:.1} {:.1} {:.1} {:.0} {} {} | {} {} {} {} | {:.0} {} | {} {}",
                    a.pass,
                    a.ball_mm.max(0.0),
                    a.cushion_mm.max(0.0),
                    a.bed_mm.max(0.0),
                    a.jump_mm,
                    a.off,
                    a.pocketed,
                    a.pairs,
                    a.iterations,
                    a.holds,
                    a.exhausted,
                    a.step_us,
                    a.asleep,
                    a.hash == b.hash,
                    a.hash == c.hash
                );
            }
        }
    }
}
