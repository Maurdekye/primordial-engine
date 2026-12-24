//! E1, the replay-cost harness (@ticket:primordial-engine/continuous-interaction-re-solve-cost-preempt-eve, step 1;
//! spec `diverge-eng/resolve-e1-harness-spec.md`): where a replay's CPU goes, per overhead, per scene and player count.
//! It measures and decides nothing, and changes no engine behaviour.
//!
//! N real [`Sim`]s on one [`Hub`] with a one-way delay per pair, ticked in turn on virtual time (`hub.now` set per
//! frame), each member's hands playing a synthetic pose track through a [`Puppet`], each VR member leading its display
//! by 4 frames through [`DisplayLead`](crate::shown::DisplayLead). Grown from sim.rs's
//! `coalesced_pose_rollbacks_re_simulate_less_and_change_no_root`. Each run gives one JSON line ([`Report`]).
//!
//! Runs: `cargo test --release -p pe-app --lib -- --ignored resolve_cost::grid --nocapture` with `PE_RESOLVE_GRID`
//! naming a grid ([`grid`]) and `PE_RESOLVE_OUT` a folder for the JSON lines. For a normal-priority run (a worker sweep,
//! a figure for the user), build the test binary under heavy.sh with `--no-run` and start it directly with the same
//! filter (spec 6).
//!
//! Milestone 1: two-member ball pit, swat and open mixes, window off and 100 ms, the probe's summary plus the tick-work
//! distribution; red 1 (the probe changes nothing) and red 3's unread-share answers.
//!
//! Milestone 2: 1-8 members; closed-sway and still tracks; delay jitter and the burst mode on the [`Hub`]; the knobs
//! (window, physics workers, keyframe policy, `reuse_live`); each replay attributed to the members whose entries were at
//! its changed frame (from pe-app's cut log, 1.11); red 4 (the worker count changes no root).
//!
//! (M2 F6) Roots are compared at the frames the members sign ([`MemberReport::signed`]), one every [`sig_interval`]
//! frames below each member's settled frame: a 600-frame run's last is frame 480. A run's tail after its last signed
//! frame goes uncompared, where the vote's cuts came every 6 frames; a divergence there, once made, only shows in a
//! longer run.

use crate::clock::LocalClock;
use crate::sim::tests::{Hub, Port, Puppet, RATE, runner};
use crate::sim::{Budget, Sim, SimStats};
use pe_render::present::FrameSlot;
use pe_seams::{Frame, FrameClock, HostTime, Pos, Replica};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash as _, Hasher};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// What one member's hand does, frame by frame (spec 2's synthetic generators).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Track {
    /// Case A: an open hand swaying 10 cm in free air, 3 m up. An open hand has no body, so the physics never reads it.
    Open,
    /// A hand that closes in free air, goes down into the pit closed, and sweeps through the balls at 0.9 m a second:
    /// every pose change reaches bodies.
    Swat,
    /// Case B: a hand closed in free air, 1.5 m up, swaying 10 cm. A closed hand has a body, so the physics reads its
    /// poses, but it touches nothing.
    Closed,
    /// A hand held open and still, only the jitter moving it: the floor of what a present member sends.
    Still,
    /// A held ball (step 4's G1 scenes): an open hand goes down into the pit's middle over a second, closes there on a
    /// ball at frame 120, lifts it to 1 m over the next second and then carries it, swaying 20 cm each way every two
    /// seconds.
    Hold,
    /// A two-player carry (L1's shadow, d2 L1 (d)): member 0 holds as in `Hold`; every other member's hand follows 3 cm
    /// beside it and closes on the same ball at the same frame, so two hands hold one ball.
    Carry,
}

impl Track {
    fn name(self) -> &'static str {
        match self {
            Track::Open => "open",
            Track::Swat => "swat",
            Track::Closed => "closed",
            Track::Still => "still",
            Track::Hold => "hold",
            Track::Carry => "carry",
        }
    }

    /// Member `k`'s right hand at frame `f`: its rig position (the rig is the identity at the origin) and whether it is
    /// closed. `jitter` adds a few millimetres, the same for the same seed.
    fn pose(self, k: usize, f: u64, seed: u64) -> ([f32; 3], bool) {
        let z = if self == Track::Carry { 0.03 * k as f32 - 0.2 } else { 0.15 * k as f32 - 0.2 };
        let j = jitter(seed, k, f);
        let (p, closed) = match self {
            Track::Open => {
                let a = (f as f32 + 17.0 * k as f32) * 0.21;
                ([0.1 * a.sin(), 3.0 + 0.05 * a.cos(), 0.4 * k as f32], false)
            }
            Track::Swat => {
                // Closed in the air for half a second (no ball in reach, so no grab), down into the pit over a second,
                // then back and forth across it at the balls' height, a full sweep every two seconds.
                let (down_from, sweep_from) = (30, 120);
                if f < down_from {
                    ([-0.45, 1.5, z], true)
                } else if f < sweep_from {
                    let t = (f - down_from) as f32 / (sweep_from - down_from) as f32;
                    ([-0.45, 1.5 - t * (1.5 - SWEEP_Y), z], true)
                } else {
                    let a = (f - sweep_from) as f32 * std::f32::consts::TAU / 180.0;
                    ([-0.45 * a.cos(), SWEEP_Y, z], true)
                }
            }
            Track::Closed => {
                let a = (f as f32 + 17.0 * k as f32) * 0.21;
                ([0.1 * a.sin(), 1.5 + 0.05 * a.cos(), 0.4 * k as f32], true)
            }
            Track::Still => ([0.0, 3.0, 0.4 * k as f32], false),
            Track::Hold | Track::Carry => {
                let (down_from, close_at, up_by) = (30, 120, 240);
                if f < down_from {
                    ([0.0, 1.0, z], false)
                } else if f < close_at {
                    let t = (f - down_from) as f32 / (close_at - down_from) as f32;
                    ([0.0, 1.0 - t * (1.0 - SWEEP_Y), z], false)
                } else if f < up_by {
                    let t = (f - close_at) as f32 / (up_by - close_at) as f32;
                    ([0.0, SWEEP_Y + t * (1.0 - SWEEP_Y), z], true)
                } else {
                    let a = (f - up_by) as f32 * std::f32::consts::TAU / 180.0;
                    ([0.2 * a.sin(), 1.0, z], true)
                }
            }
        };
        ([p[0] + j[0], p[1] + j[1], p[2] + j[2]], closed)
    }
}

/// The swat's height: among the settled balls, under the walls' top (pe-world's pit: walls 0.6 m, balls 0.06 m).
const SWEEP_Y: f32 = 0.2;

/// Up to 2 mm on each axis, from the seed, the member and the frame.
fn jitter(seed: u64, k: usize, f: u64) -> [f32; 3] {
    let mut h = DefaultHasher::new();
    (seed, k, f).hash(&mut h);
    let x = h.finish();
    let at = |s: u32| ((x >> s) & 0xffff) as f32 / 65_535.0 * 0.004 - 0.002;
    [at(0), at(16), at(32)]
}

/// One run's inputs (spec 2's knobs that milestone 1 has).
#[derive(Clone, Debug)]
pub(crate) struct Scenario {
    pub balls: usize,
    /// One track per member.
    pub tracks: Vec<Track>,
    /// The coalescing window in host milliseconds (`Sim::with_coalesce_window`): 0 is off, 100 is the binary's
    /// (`coalesce::WINDOW`, the default).
    pub window_ms: u64,
    pub frames: u64,
    /// One-way delay between every pair, in milliseconds (90, the 11-26 VR run).
    pub delay_ms: u64,
    pub seed: u64,
    /// Whether the replay-cost probe runs (red 1 compares a run with and without it).
    pub probe: bool,
    /// Test-only (red 1's own red): member 0's hand moves 1 mm at this frame, as a probe that perturbed input would.
    pub perturb_at: Option<u64>,
    /// Each message's one-way delay is drawn from `delay_ms ± jitter_ms` (0: fixed), links kept in order as pe-net's
    /// reliable streams are.
    pub jitter_ms: u64,
    /// Every 2 s, member 0 holds what it sends for 150 ms and then releases it together, each message then taking its
    /// usual delay (spec 2's burst mode; the Hub's `hold`).
    pub burst: bool,
    /// `ReplicaConfig.physics.with_workers`.
    pub workers: i32,
    pub keyframes: Keyframes,
    /// `ReplicaConfig.reuse_live`.
    pub reuse_live: bool,
    /// pe-app's frame budget as the binary has it (`Budget::new`), fitted to each frame's measured wall time. Off (the
    /// default), every tick may step up to `Budget::MAX` and so always reaches its present: a run then repeats bit for
    /// bit whatever the machine's load (spec 1, "runs are repeatable"), which the reds need. On, a loaded machine
    /// steps less per tick and publishes other views.
    pub real_budget: bool,
    /// A hook over each member's replica as it is built (index, replica), before the harness boxes it: a probe or
    /// a debug shadow attaches here and keeps what it records in an `Arc` it holds (as `with_cost_probe` does).
    pub replica_hook: Option<ReplicaHook>,
    /// The spawn flood (the 11-27 friend test's box-stack pile, @coordinator-opus's benchmark): on the plane instead of
    /// the pit, member 0 asks pe-api for this many Box stacks a second from [`FLOOD_FROM`] on, each where the spawn
    /// button puts one in front of a still head ([`crate::spawn::in_front`]), so they pile on one spot.
    pub flood: Option<u32>,
    /// `ReplicaConfig.skip_replay_roots` (E3): a replay takes no roots and leaves them to the cut's vote. On by default,
    /// as in the binary.
    pub skip_replay_roots: bool,
    /// `ReplicaConfig.masked_jobs` (L4): the live entry log, and a re-run job's dry run.
    pub masked_jobs: bool,
    /// The roots go by object id instead of by cell. Masked jobs need it, and so does every run that is compared with one.
    pub by_id: bool,
    /// `ReplicaConfig.masked_refuse_all` (L4's default-on piece 4): with masked jobs on, every job runs whole.
    pub masked_refuse_all: bool,
    /// L4's default-on piece 4's "own area" scene: a second pit of `balls` balls whose centre is `at` from the pit's
    /// ([`pe_world::preset::ball_pit_with_annex`]), and member `member`'s hands moved there by `at`.
    pub annex: Option<Annex>,
    /// `ReplicaConfig.keyframe_min_resting` set to 0, so every key is grouped (L4's default-on piece 4's (c)).
    pub grouped_always: bool,
    /// The member whose messages the burst mode holds (member 0 by default), and for how long each time (ms; spec 2's
    /// 150 by default). A hold longer than finality's lag lets the others finalize past its entries, so they arrive
    /// below the floor and start re-run jobs.
    pub burst_member: usize,
    pub burst_hold_ms: u64,
    /// Late entries re-run as every session's replica does (`crate::world::with_reruns`: jobs, swapped in near the
    /// present). Off by default, as the earlier grids ran.
    pub reruns: bool,
}

/// [`Scenario::replica_hook`]'s function.
#[derive(Clone)]
pub(crate) struct ReplicaHook(
    pub  Arc<
        dyn Fn(
                usize,
                pe_replica::ReplicaImpl<crate::fault::FaultWorld>,
            ) -> pe_replica::ReplicaImpl<crate::fault::FaultWorld>
            + Send
            + Sync,
    >,
);

impl std::fmt::Debug for ReplicaHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReplicaHook")
    }
}

/// The flood's first spawn: 2 s in, after the plane settles.
const FLOOD_FROM: u64 = 180;

/// The keyframe ring's policy (`ReplicaConfig.policy`): today's `Log(4)`, or a keyframe every `n` frames kept for as
/// long (the denser points of the memory-versus-CPU slider, E5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keyframes {
    Log4,
    Every(u64),
    /// A keyframe every `n` frames, kept young for 64 spacings (L4's default-on piece 4's (c): keys at every cut over
    /// a job's window).
    Young(u64),
}

impl Keyframes {
    fn name(self) -> String {
        match self {
            Keyframes::Log4 => "log4".into(),
            Keyframes::Every(n) => format!("every{n}"),
            Keyframes::Young(n) => format!("young{n}"),
        }
    }

    fn policy(self) -> pe_replica::ring::Policy {
        match self {
            Keyframes::Log4 => pe_replica::ring::Policy::log4(RATE.hz()),
            // `dense` spacings stay young: 64 frames' worth covers the deepest replay seen (10) many times over.
            Keyframes::Every(n) => pe_replica::ring::Policy { spacing: n.max(1), dense: 64 / n.max(1) },
            Keyframes::Young(n) => pe_replica::ring::Policy { spacing: n.max(1), dense: 64 },
        }
    }
}

impl Default for Scenario {
    /// The two-member pit of milestone 1: swat and open, the 100 ms window, 600 frames, 90 ms, every knob at today's default.
    fn default() -> Scenario {
        Scenario {
            balls: pe_world::preset::BALLS,
            tracks: vec![Track::Swat, Track::Open],
            window_ms: 100,
            frames: 600,
            delay_ms: 90,
            seed: 5,
            probe: true,
            perturb_at: None,
            jitter_ms: 0,
            burst: false,
            workers: 1,
            keyframes: Keyframes::Log4,
            reuse_live: true,
            real_budget: false,
            replica_hook: None,
            flood: None,
            skip_replay_roots: true,
            masked_jobs: false,
            by_id: false,
            masked_refuse_all: false,
            annex: None,
            grouped_always: false,
            burst_member: 0,
            burst_hold_ms: 150,
            reruns: false,
        }
    }
}

/// [`Scenario::annex`]'s pit: who plays there, how many balls, and where (m, from the pit's centre).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Annex {
    pub member: usize,
    pub balls: usize,
    pub at: [f64; 3],
}

impl Scenario {
    /// Member `k`'s hand at frame `f`: its track's pose, moved to the annex for the annex's member.
    fn pose(&self, k: usize, f: u64) -> ([f32; 3], bool) {
        let (mut p, closed) = self.tracks[k].pose(k, f, self.seed);
        if let Some(a) = self.annex.filter(|a| a.member == k) {
            for (x, d) in p.iter_mut().zip(a.at) {
                *x += d as f32;
            }
        }
        (p, closed)
    }

    /// `swat+open*3` style: each track's name, a count after `*`.
    pub(crate) fn mix(&self) -> String {
        let mut parts: Vec<(Track, usize)> = Vec::new();
        for t in &self.tracks {
            match parts.last_mut() {
                Some((last, n)) if last == t => *n += 1,
                _ => parts.push((*t, 1)),
            }
        }
        let part = |(t, n): &(Track, usize)| if *n == 1 { t.name().to_string() } else { format!("{}*{n}", t.name()) };
        parts.iter().map(part).collect::<Vec<_>>().join("+")
    }
}

/// p50, p95, p99 and the largest of a set of samples.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Dist {
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

impl Dist {
    fn of(mut v: Vec<f64>) -> Dist {
        if v.is_empty() {
            return Dist::default();
        }
        v.sort_by(f64::total_cmp);
        let q = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
        Dist { p50: q(0.5), p95: q(0.95), p99: q(0.99), max: v[v.len() - 1] }
    }

    fn json(&self) -> serde_json::Value {
        serde_json::json!({ "p50": self.p50, "p95": self.p95, "p99": self.p99, "max": self.max })
    }
}

/// One member's measures in a run.
#[derive(Clone, Debug)]
pub(crate) struct MemberReport {
    pub stats: SimStats,
    /// Its own `tick()` calls' wall time, in milliseconds.
    pub tick_ms: Dist,
    pub ticks_over_11_1_ms: u64,
    pub ticks_over_16_7_ms: u64,
    /// (M2 F6) The frame signatures it signed, in order ([`Sim::signed_points`]): what its final cuts' roots were under
    /// the vote. It signs nothing above its settled frame, so above the highest its history may still be a prediction.
    pub signed: Vec<pe_seams::SigPoint>,
    /// A hash of every effect in every view it published, in order: red 1's event stream.
    pub effects: u64,
    /// Its rollbacks by cause (from its cut log): for each other member, the rollbacks whose changed frame held that
    /// member's entries (its own entry is 0), and the frames those rollbacks stepped again. A rollback with two members' entries counts for
    /// both. `uncaused`: a rollback with no member's entry at its changed frame (a void, or a prediction's end).
    pub by_cause: Vec<(u64, u64)>,
    pub uncaused: (u64, u64),
    /// Per second of simulated time (by the present frame each rollback was at): rollbacks, the deepest, and the frames
    /// they stepped again. Shows the burst mode's holds as spikes.
    pub per_second: Vec<(u64, u64, u64)>,
    /// Per second of the run: its ticks' p50, p95 and largest wall time, in milliseconds.
    pub per_second_ticks: Vec<(f64, f64, f64)>,
}

/// The spawn flood's asks (Scenario.flood): sent, refused by pe-api, and failed calls.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FloodStats {
    pub asked: u64,
    pub refused: u64,
    pub errors: u64,
}

/// A run's result: its scenario, each member's measures, and the run's wall time.
pub(crate) struct Report {
    pub scenario: Scenario,
    pub members: Vec<MemberReport>,
    pub wall_s: f64,
    pub flood: FloodStats,
}

impl Report {
    /// Each member's signed points ([`MemberReport::signed`]).
    pub(crate) fn signed(&self) -> Vec<Vec<pe_seams::SigPoint>> {
        self.members.iter().map(|m| m.signed.clone()).collect()
    }

    /// The roots the members signed, by (frame, digest) ([`agreed_sig_roots`]); `Err` on a split (two members, two
    /// roots at one frame and digest).
    pub(crate) fn sig_roots(&self) -> Result<SigRoots, String> {
        agreed_sig_roots(&self.signed()).map_err(|e| format!("{}: {e}", self.scenario.mix()))
    }

    /// The run as one JSON line (spec 1 and 3). Rates are per second of simulated time.
    pub(crate) fn json(&self) -> serde_json::Value {
        let s = &self.scenario;
        let sim_s = s.frames as f64 / f64::from(RATE.hz());
        let members: Vec<serde_json::Value> = (self.members.iter().enumerate())
            .map(|(i, m)| {
                let st = &m.stats;
                let costs = st.replay_costs.map(|c| {
                    let share =
                        |a: u64, b: u64| if b == 0 { serde_json::Value::Null } else { (a as f64 / b as f64).into() };
                    serde_json::json!({
                        "replays": c.replays,
                        "replays_per_s": c.replays as f64 / sim_s,
                        "frames_replayed": c.frames_replayed,
                        "frames_before_change": c.frames_before_change,
                        "before_per_replay": { "p50": c.before_per_replay.p50, "p95": c.before_per_replay.p95 },
                        "root_replayed_ms": c.root_replayed_us as f64 / 1e3,
                        "roots_replayed": c.roots_replayed,
                        "root_discarded_ms": c.root_discarded_us as f64 / 1e3,
                        "roots_discarded": c.roots_discarded,
                        "root_live_ms": c.root_live_us as f64 / 1e3,
                        "root_scratch_ms": c.root_scratch_us as f64 / 1e3,
                        "scan_replayed_ms": c.scan_replayed_us as f64 / 1e3,
                        "scan_live_ms": c.scan_live_us as f64 / 1e3,
                        "replays_compared": c.replays_compared,
                        "replays_unread": c.replays_unread,
                        "unread_share": share(c.replays_unread, c.replays_compared),
                        "split_ms": split(&c).json(),
                        "replay_per_replay_us": { "p50": c.replay_per_replay_us.p50, "p95": c.replay_per_replay_us.p95 },
                        "restore_per_replay_us": { "p50": c.restore_per_replay_us.p50, "p95": c.restore_per_replay_us.p95 },
                        "step_live_ms": c.step_live_us as f64 / 1e3,
                        "physics_live_ms": c.physics_live_us as f64 / 1e3,
                    })
                });
                serde_json::json!({
                    "member": i,
                    "track": s.tracks[i].name(),
                    "rollbacks": st.phases.rollbacks,
                    "resimulated": st.phases.resimulated,
                    "stepped": st.phases.stepped,
                    "resimulated_per_s": st.phases.resimulated as f64 / sim_s,
                    "deepest_rollback": st.deepest_rollback,
                    "advance_ms": st.phases.advance_ns as f64 / 1e6,
                    "settled": st.settled.map(|f| f.0),
                    "signed": m.signed.len(),
                    "voided_own": st.voided_own,
                    "voided_others": st.voided_others,
                    "desync_episodes": st.desync_episodes,
                    "tick_ms": m.tick_ms.json(),
                    "ticks_over_11_1_ms": m.ticks_over_11_1_ms,
                    "ticks_over_16_7_ms": m.ticks_over_16_7_ms,
                    "replay_costs": costs,
                    "per_second_tick_ms": (m.per_second_ticks.iter())
                        .map(|(a, b, c)| serde_json::json!([a, b, c]))
                        .collect::<Vec<_>>(),
                    "hands": (m.stats.hands.iter())
                        .map(|h| serde_json::json!({ "closes": h.closes, "grabs": h.grabs, "releases": h.releases }))
                        .collect::<Vec<_>>(),
                    "rollbacks_by_cause": (m.by_cause.iter().enumerate())
                        .map(|(k, (n, d))| serde_json::json!({ "member": k, "rollbacks": n, "frames": d }))
                        .collect::<Vec<_>>(),
                    "rollbacks_uncaused": { "rollbacks": m.uncaused.0, "frames": m.uncaused.1 },
                    "per_second": (m.per_second.iter())
                        .map(|(n, deepest, frames)| serde_json::json!([n, deepest, frames]))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        let worst = (self.members.iter()).map(|m| m.tick_ms.p95).fold(0.0, f64::max);
        serde_json::json!({
            "harness": "resolve_cost/m2",
            "scene": if s.flood.is_some() { "plane".to_string() } else { format!("pit{}", s.balls) },
            "balls": s.balls,
            "members": s.tracks.len(),
            "mix": s.mix(),
            "window_ms": s.window_ms,
            "frames": s.frames,
            "sim_s": sim_s,
            "delay_ms": s.delay_ms,
            "lead_frames": 4,
            "jitter_ms": s.jitter_ms,
            "burst": s.burst,
            "burst_member": s.burst_member,
            "burst_hold_ms": s.burst_hold_ms,
            "grouped_always": s.grouped_always,
            "reruns": s.reruns,
            "masked_jobs": s.masked_jobs,
            "by_id": s.by_id,
            "masked_refuse_all": s.masked_refuse_all,
            "annex": s.annex.map(|a| serde_json::json!({ "member": a.member, "balls": a.balls, "at": a.at })),
            "workers": s.workers,
            "keyframes": s.keyframes.name(),
            "reuse_live": s.reuse_live,
            "skip_replay_roots": s.skip_replay_roots,
            "budget": if s.real_budget { "real" } else { "unlimited" },
            "flood_per_s": s.flood,
            "flood": { "asked": self.flood.asked, "refused": self.flood.refused, "errors": self.flood.errors },
            "seed": s.seed,
            "probe": s.probe,
            "commit": env!("PE_SOURCE_COMMIT"),
            "machine": { "os": std::env::consts::OS, "threads": std::thread::available_parallelism().map_or(0, |n| n.get()) },
            "build": if cfg!(debug_assertions) { "debug" } else { "release" },
            "wall_s": self.wall_s,
            "worst_member_tick_p95_ms": worst,
            "per_member": members,
        })
    }
}

/// One member's replay time split per overhead (spec 3), in milliseconds: the probe's restore and re-step timers, and
/// within the re-steps its physics, roots, scans, keyframes and digest; `other` is the re-steps' rest.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Split {
    pub replay: f64,
    pub restore: f64,
    pub physics: f64,
    pub roots: f64,
    pub scans: f64,
    pub keyframes: f64,
    pub digest: f64,
    /// The step's other named stages (pe-replica costs::Stages): entries, logic, movers, hands, hits, the frame's end, and the
    /// bodies' motion rows at a cut that takes no root.
    pub entries: f64,
    pub logic: f64,
    pub movers: f64,
    pub hands: f64,
    pub hits: f64,
    pub end: f64,
    pub motion: f64,
    pub other: f64,
}

impl Split {
    /// The timed parts' share of the replay time (red 2 wants at least 0.9).
    pub(crate) fn covered(&self) -> f64 {
        let parts = self.restore
            + self.physics
            + self.roots
            + self.scans
            + self.keyframes
            + self.digest
            + self.entries
            + self.logic
            + self.movers
            + self.hands
            + self.hits
            + self.end
            + self.motion;
        if self.replay == 0.0 { 1.0 } else { parts / self.replay }
    }

    fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "replay": self.replay, "restore": self.restore, "physics": self.physics, "roots": self.roots,
            "scans": self.scans, "keyframes": self.keyframes, "digest": self.digest, "entries": self.entries,
            "logic": self.logic, "movers": self.movers, "hands": self.hands, "hits": self.hits, "end": self.end,
            "motion": self.motion, "other": self.other,
            "covered": self.covered(),
        })
    }
}

pub(crate) fn split(c: &pe_replica::costs::ReplayCostSummary) -> Split {
    let ms = |us: u64| us as f64 / 1e3;
    Split {
        replay: ms(c.restore_us + c.restep_us),
        restore: ms(c.restore_us),
        physics: ms(c.physics_replayed_us),
        roots: ms(c.root_replayed_us),
        scans: ms(c.scan_replayed_us),
        keyframes: ms(c.keyframe_replayed_us),
        digest: ms(c.digest_replayed_us),
        entries: ms(c.stages_replayed_us.entries),
        logic: ms(c.stages_replayed_us.logic),
        movers: ms(c.stages_replayed_us.movers),
        hands: ms(c.stages_replayed_us.hands),
        hits: ms(c.stages_replayed_us.hits),
        end: ms(c.stages_replayed_us.end),
        motion: ms(c.stages_replayed_us.motion),
        other: ms(c.other_replayed_us()),
    }
}

/// Runs `s` to the end and gathers its report.
pub(crate) fn run(s: &Scenario) -> Report {
    use pe_agree::Node;
    use pe_seams::agree::{Cut, CutRef};
    use pe_seams::test_util::TestKeys;
    struct Member {
        sim: Sim,
        slot: Arc<FrameSlot>,
        puppet: Puppet,
        lead: Arc<crate::shown::DisplayLead>,
        ticks: Vec<f64>,
        effects: DefaultHasher,
        seen: Option<Frame>,
        cut_log: crate::cutlog::test_util::Shared,
        api: Option<Arc<dyn pe_seams::world_api::WorldApi>>,
    }
    let n = s.tracks.len();
    let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
    let keys = TestKeys::new(11, n as u32);
    let members = keys.sorted_keys();
    let line = pe_world::preset::m1_line();
    let hub = Hub::default();
    {
        let ms = |x: u64| x as i64 * 1_000_000;
        let (mut d, mut j, mut o) = (
            hub.delay.lock().expect("the delays"),
            hub.jitter.lock().expect("the jitter"),
            hub.in_order.lock().expect("the in-order links"),
        );
        for a in 0..n {
            for b in (0..n).filter(|b| *b != a) {
                let link = (keys.key(a), keys.key(b));
                d.insert(link, ms(s.delay_ms));
                if s.jitter_ms > 0 {
                    let (lo, hi) = (s.delay_ms.saturating_sub(s.jitter_ms), s.delay_ms + s.jitter_ms);
                    j.insert(link, (ms(lo), ms(hi)));
                    o.insert(link, 0);
                }
            }
        }
    }
    let mut sims: Vec<Member> = Vec::new();
    for i in 0..n {
        let me = keys.key(i);
        let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
        let config = crate::genesis::world_node(line, members.clone(), genesis);
        let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
        let mut world = match (s.flood, s.annex) {
            (Some(_), _) => pe_world::preset::plane_on(line, s.seed, pe_world::BlobStore::default(), Pos::ORIGIN),
            (None, Some(a)) => pe_world::preset::ball_pit_with_annex(
                s.seed,
                pe_world::BlobStore::default(),
                Pos::ORIGIN,
                s.balls,
                a.at,
                a.balls,
            ),
            (None, None) => {
                pe_world::preset::ball_pit_with(s.seed, pe_world::BlobStore::default(), Pos::ORIGIN, s.balls)
            }
        };
        world.go_by_cell(!s.by_id);
        let (workers, policy, reuse_live, skip_roots) =
            (s.workers, s.keyframes.policy(), s.reuse_live, s.skip_replay_roots);
        let (masked, refuse_all, grouped_always) = (s.masked_jobs, s.masked_refuse_all, s.grouped_always);
        // The job records l4_piece4_runs reads, kept only where the harness re-runs jobs.
        let keep_jobs = s.reruns;
        let replica = crate::world::ball_pit_replica_tuned(world, &members, me, RATE, clock.clone(), runner(), |c| {
            c.physics = c.physics.with_workers(workers);
            c.policy = policy;
            c.reuse_live = reuse_live;
            c.skip_replay_roots = skip_roots;
            c.skip_unsigned_roots = skip_roots;
            c.masked_jobs = masked;
            c.masked_refuse_all = refuse_all;
            c.job_costs = keep_jobs;
            if grouped_always {
                c.keyframe_min_resting = 0.0;
            }
        })
        .expect("a replica");
        let replica = if s.reruns { crate::world::with_reruns(replica) } else { replica };
        let probe = s.probe.then(pe_replica::costs::probe);
        let replica = match &s.replica_hook {
            Some(h) => (h.0)(i, replica),
            None => replica,
        };
        let replica: Box<dyn Replica> = match &probe {
            Some(p) => Box::new(replica.with_cost_probe(p.clone())),
            None => Box::new(replica),
        };
        let slot = Arc::new(FrameSlot::new());
        let puppet = Puppet::default();
        let (p, closed) = s.pose(i, 0);
        puppet.set(p, closed);
        let feed: Arc<dyn pe_seams::HandFeed> = Arc::new(puppet.clone());
        let lead = Arc::new(crate::shown::DisplayLead::default());
        let cut_log = crate::cutlog::test_util::Shared::default();
        let log = crate::cutlog::CutLog::to_writer(Box::new(cut_log.clone()), HostTime(0)).expect("a cut log");
        let budget = if s.real_budget { Budget::new(RATE) } else { Budget::with_share(RATE, 1e9) };
        let sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), budget)
            .with_cut_log(log)
            .with_local(me, keys.nonce(i, 0), feed)
            .with_transport(Box::new(Port::new(me, hub.clone())), None)
            .with_shown(lead.clone())
            .with_coalesce_window(std::time::Duration::from_millis(s.window_ms));
        let sim = match probe {
            Some(p) => sim.with_cost_probe(p),
            None => sim,
        };
        let (sim, api) = match (s.flood, i) {
            (Some(_), 0) => {
                let ports = sim.ports("Plane", || {}).expect("pe-api's ports");
                let api = ports.api();
                (sim.with_api(ports), Some(api))
            }
            _ => (sim, None),
        };
        let m = Member {
            sim,
            slot,
            puppet,
            lead,
            ticks: Vec::new(),
            effects: DefaultHasher::new(),
            seen: None,
            cut_log,
            api,
        };
        sims.push(m);
    }
    let started = Instant::now();
    let mut flood = FloodStats::default();
    for f in 1..=s.frames {
        let now = clock.host_time_of(Frame(f));
        hub.now.store(now.0, Ordering::SeqCst);
        if s.burst && n > 1 && f % (2 * u64::from(RATE.hz())) == 0 {
            let mut hold = hub.hold.lock().expect("the holds");
            let from = s.burst_member.min(n - 1);
            for b in (0..n).filter(|b| *b != from) {
                hold.insert((keys.key(from), keys.key(b)), (now.0, now.0 + s.burst_hold_ms as i64 * 1_000_000));
            }
        }
        for (k, m) in sims.iter_mut().enumerate() {
            // 46 ms of display lead at 90 Hz: 4 frames (B ruling).
            m.lead.record(now, 46_000_000);
            let (mut p, closed) = s.pose(k, f);
            if k == 0 && s.perturb_at == Some(f) {
                p[0] += 0.001;
            }
            m.puppet.set(p, closed);
            if let (Some(per_s), Some(api)) = (s.flood, &m.api)
                && f >= FLOOD_FROM
                && (f - FLOOD_FROM).is_multiple_of((u64::from(RATE.hz()) / u64::from(per_s.max(1))).max(1))
            {
                use pe_seams::world_api::{ApplyOpts, Status, Wait};
                let at = crate::spawn::in_front([0.0, 1.6, 0.0], [0.0, 0.0, -1.0], crate::spawn::Kind::Stack, &[]);
                let tx = crate::spawn::spawn_tx(crate::spawn::Kind::Stack, at);
                let opts = ApplyOpts { wait: Wait::None, ..Default::default() };
                flood.asked += 1;
                match api.apply(&crate::spawn::person(keys.key(0)), tx, &opts) {
                    Ok(o) if matches!(o.status, Status::Refused) => flood.refused += 1,
                    Ok(_) => {}
                    Err(_) => flood.errors += 1,
                }
            }
            let t = Instant::now();
            m.sim.tick(now).expect("ticked");
            m.ticks.push(t.elapsed().as_secs_f64() * 1e3);
            if let Some(v) = m.slot.newest()
                && m.seen != Some(v.frame)
            {
                m.seen = Some(v.frame);
                v.frame.0.hash(&mut m.effects);
                for e in &v.effects {
                    format!("{e:?}").hash(&mut m.effects);
                }
            }
        }
    }
    let wall_s = started.elapsed().as_secs_f64();
    let short = |k: usize| keys.key(k).0[..4].iter().map(|b| format!("{b:02x}")).collect::<String>();
    let shorts: Vec<String> = (0..n).map(short).collect();
    let members = sims
        .into_iter()
        .map(|m| {
            let mut by_cause = vec![(0u64, 0u64); n];
            let mut uncaused = (0u64, 0u64);
            let seconds = s.frames.div_ceil(u64::from(RATE.hz())) as usize + 1;
            let mut per_second = vec![(0u64, 0u64, 0u64); seconds];
            let rollbacks = crate::cutlog::parse_rollbacks(&m.cut_log.text());
            for line in rollbacks.iter().cloned() {
                let at = &mut per_second[((line.present / u64::from(RATE.hz())) as usize).min(seconds - 1)];
                *at = (at.0 + 1, at.1.max(line.depth), at.2 + line.depth);
                let mut any = false;
                for (k, sk) in shorts.iter().enumerate() {
                    // The cut log marks the logging member's own entries with `*`: those are never a cause, since a
                    // member's own entries are never late on its own machine.
                    if line.at.iter().any(|e| e.starts_with(sk.as_str())) {
                        by_cause[k].0 += 1;
                        by_cause[k].1 += line.depth;
                        any = true;
                    }
                }
                if !any {
                    uncaused.0 += 1;
                    uncaused.1 += line.depth;
                }
            }
            let over = |ms: f64| m.ticks.iter().filter(|t| **t > ms).count() as u64;
            MemberReport {
                stats: SimStats { replay_costs: m.sim.replay_costs(), ..m.sim.stats().clone() },
                ticks_over_11_1_ms: over(1000.0 / 90.0),
                ticks_over_16_7_ms: over(1000.0 / 60.0),
                tick_ms: Dist::of(m.ticks.clone()),
                signed: m.sim.signed_points().to_vec(),
                effects: m.effects.finish(),
                by_cause,
                uncaused,
                per_second,
                per_second_ticks: (m.ticks.chunks(RATE.hz() as usize))
                    .map(|c| {
                        let d = Dist::of(c.to_vec());
                        (d.p50, d.p95, d.max)
                    })
                    .collect(),
            }
        })
        .collect();
    Report { scenario: s.clone(), members, wall_s, flood }
}

/// (M2 F6) The signature interval in frames at the harness's rate: pe-app's world settings' `sig_every` on its cut
/// grid ([`pe_seams::sig_interval`]), what every member's replica signs at.
pub(crate) fn sig_interval() -> u64 {
    let settings = crate::genesis::settings();
    pe_seams::sig_interval(settings.sig_every, settings.cut_every(RATE.hz()))
}

/// (M2 F6) The fewest signed points two runs must compare for a check to count: a 600-frame run at the default
/// 120-frame interval signs 4 or 5 below its settled frame (the vote's checks asked for 10 final heights of about 60).
pub(crate) const MIN_SIGNED: usize = 3;

/// Two runs' signed roots compared ([`same_sig_roots`]): `Err` on a split within either run, at the first (frame,
/// digest) both signed with different roots, or with fewer than [`MIN_SIGNED`] in common. `Ok` gives how many.
fn same_signed(a: &Report, b: &Report) -> Result<usize, String> {
    same_sig_roots(&a.sig_roots()?, &b.sig_roots()?, MIN_SIGNED)
}

/// Whether two runs of one scenario agree bit for bit: the roots at every signed point both have ([`same_signed`]),
/// and every member's effect stream. `Err` says what differs. Red 1's comparison, and the start of
/// `same_as_full_replay`.
pub(crate) fn same_outcome(a: &Report, b: &Report) -> Result<usize, String> {
    let shared = same_signed(a, b)?;
    for (i, (x, y)) in a.members.iter().zip(&b.members).enumerate() {
        if x.effects != y.effects {
            return Err(format!("member {i}'s effect stream differs"));
        }
    }
    Ok(shared)
}

/// The grids (spec 7). `m1`: the two-member pit, swat and open mixes, window off and 100 ms. `m2-members`: 1, 2, 4 and 8
/// members, one swatter and the rest open, then all swatting, at 200 and 500 balls. `m2-knobs`: the two-member
/// swat+open at window off/100 ms, keyframes log4/every 2/every 1, reuse_live on/off, jitter ±15 ms and the burst mode.
/// `m2-workers`: swat+open at 1, 2, 4 and 8 workers (a figure needs a normal-priority run: module docs). `smoke`: one
/// short run.
fn grid(name: &str, frames: u64) -> Vec<Scenario> {
    let base = Scenario { frames, ..Scenario::default() };
    let at = |tracks: Vec<Track>, window_ms: u64| Scenario { tracks, window_ms, ..base.clone() };
    let mixes = [vec![Track::Open, Track::Open], vec![Track::Swat, Track::Open], vec![Track::Swat, Track::Swat]];
    let one_swatter = |n: usize| (0..n).map(|k| if k == 0 { Track::Swat } else { Track::Open }).collect::<Vec<_>>();
    match name {
        "m1" => mixes.iter().flat_map(|m| [at(m.clone(), 0), at(m.clone(), 100)]).collect(),
        "m2-members" => {
            let mut out = Vec::new();
            for balls in [200, 500] {
                for n in [1, 2, 4, 8] {
                    out.push(Scenario { balls, tracks: one_swatter(n), ..base.clone() });
                    if n > 1 {
                        out.push(Scenario { balls, tracks: vec![Track::Swat; n], ..base.clone() });
                    }
                }
            }
            out
        }
        "m2-knobs" => {
            let mut out = vec![at(one_swatter(2), 0), at(one_swatter(2), 100)];
            for keyframes in [Keyframes::Every(2), Keyframes::Every(1)] {
                out.push(Scenario { keyframes, ..base.clone() });
            }
            out.push(Scenario { reuse_live: false, ..base.clone() });
            out.push(Scenario { jitter_ms: 15, ..base.clone() });
            out.push(Scenario { jitter_ms: 15, burst: true, ..base.clone() });
            out.push(Scenario { tracks: vec![Track::Closed, Track::Open], ..base.clone() });
            out.push(Scenario { tracks: vec![Track::Still, Track::Still], ..base.clone() });
            out
        }
        "m2-workers" => [1, 2, 4, 8].into_iter().map(|workers| Scenario { workers, ..base.clone() }).collect(),
        // The spawn flood: two members, member 0 spawning 4 Box stacks a second (the 11-27 bursts) for most of a minute.
        "flood" => vec![Scenario { tracks: vec![Track::Still, Track::Still], flood: Some(4), ..base.clone() }],
        // E3 on and off: swat+open and swat x2 at 200 and 500 balls.
        "e3" => {
            let mut out = Vec::new();
            for balls in [200, 500] {
                for tracks in [vec![Track::Swat, Track::Open], vec![Track::Swat, Track::Swat]] {
                    for skip_replay_roots in [false, true] {
                        out.push(Scenario { balls, tracks: tracks.clone(), skip_replay_roots, ..base.clone() });
                    }
                }
            }
            out
        }
        "smoke" => vec![Scenario { frames: frames.min(300), ..base }],
        other => {
            panic!("no grid {other:?}; the grids are m1, m2-members, m2-knobs, m2-workers, flood, e3 and smoke")
        }
    }
}

/// Runs `PE_RESOLVE_GRID` (default `m1`), `PE_RESOLVE_FRAMES` frames each (default 900, 10 s), and writes one JSON
/// line per run to `PE_RESOLVE_OUT/<grid>.jsonl` (default: this test binary's folder) and to the output.
#[test]
#[ignore = "the E1 harness's grid: run on purpose, in release (module docs)"]
fn grid_runs() {
    let name = std::env::var("PE_RESOLVE_GRID").unwrap_or_else(|_| "m1".into());
    let frames = std::env::var("PE_RESOLVE_FRAMES").ok().and_then(|f| f.parse().ok()).unwrap_or(900);
    let out = std::env::var_os("PE_RESOLVE_OUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_exe().expect("this binary").parent().expect("its folder").to_path_buf());
    std::fs::create_dir_all(&out).expect("the output folder");
    let path = out.join(format!("{name}.jsonl"));
    let mut lines = String::new();
    for s in grid(&name, frames) {
        let r = run(&s);
        let line = r.json().to_string();
        println!("{line}");
        lines.push_str(&line);
        lines.push('\n');
        std::fs::write(&path, &lines).expect("the JSON lines");
    }
    println!("wrote {}", path.display());
}

/// L1's shadow (re-solve step 4 track Q, d2 L1 (d)): the id-free `physics_hash` beside every `physics_global` each
/// member takes, over the built scenes (swat, hold, a two-player carry, the 200- and 500-ball mixes, 4 workers and the
/// spawn flood), `PE_RESOLVE_FRAMES` frames each (default 600). One JSON line per scene to
/// `PE_RESOLVE_OUT/l1-shadow.jsonl`; fails if any scene has a finding (physics_shadow's three-case rule, and a
/// masked-only frame no fingerprinted kind explains). (M2 F6) Members are compared through the highest signature frame
/// every member signed with one digest ([`common_sig_frame`]): above it, where the run stops, each still holds a
/// prediction made without the others' latest entries. So that a scene can't pass by comparing nothing, each fails
/// unless every member signed within a signature interval and a second of the run's end, and the members are compared
/// at every frame below that all of them signed (each roots a signature frame). `owed_open` counts the frames a re-step
/// passed owing its root and nothing rooted again: those aren't compared.
#[test]
#[ignore = "L1's shadow over the harness scenes: run on purpose, in release"]
fn l1_shadow_runs() {
    use pe_replica::physics_shadow::PhysicsShadow;
    let frames = std::env::var("PE_RESOLVE_FRAMES").ok().and_then(|f| f.parse().ok()).unwrap_or(600);
    let out = std::env::var_os("PE_RESOLVE_OUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_exe().expect("this binary").parent().expect("its folder").to_path_buf());
    std::fs::create_dir_all(&out).expect("the output folder");
    let path = out.join("l1-shadow.jsonl");
    let base = Scenario { frames, probe: false, ..Scenario::default() };
    let mut scenes = Vec::new();
    for balls in [200, 500] {
        for tracks in [vec![Track::Open, Track::Open], vec![Track::Swat, Track::Open], vec![Track::Swat, Track::Swat]] {
            scenes.push(Scenario { balls, tracks, ..base.clone() });
        }
    }
    scenes.push(Scenario { tracks: vec![Track::Hold, Track::Swat], ..base.clone() });
    scenes.push(Scenario { tracks: vec![Track::Carry, Track::Carry], ..base.clone() });
    scenes.push(Scenario { tracks: vec![Track::Swat; 4], ..base.clone() });
    scenes.push(Scenario { workers: 4, ..base.clone() });
    scenes.push(Scenario { tracks: vec![Track::Still, Track::Still], flood: Some(4), ..base.clone() });
    let (mut lines, mut dirty) = (String::new(), Vec::new());
    for s in scenes {
        let shadow = Arc::new(PhysicsShadow::new());
        let held = shadow.clone();
        let s = Scenario {
            replica_hook: Some(ReplicaHook(Arc::new(move |i, r| r.with_physics_shadow(held.clone(), i)))),
            ..s
        };
        let r = run(&s);
        let mix = r.scenario.mix();
        assert!(r.members.iter().all(|m| !m.signed.is_empty()), "{mix}: a member signed nothing");
        let through = common_sig_frame(&r.signed()).unwrap_or_else(|| panic!("{mix}: no frame every member signed"));
        assert!(
            through.0 + sig_interval() + u64::from(RATE.hz()) >= frames,
            "{mix}: signing stops at {through:?} of {frames}"
        );
        // The signature frames every member signed, through `through`: each member rooted each, so each is compared.
        let finals = (r.members.iter())
            .map(|m| m.signed.iter().filter(|p| p.frame <= through).map(|p| p.frame))
            .map(|f| f.collect::<std::collections::BTreeSet<Frame>>().len())
            .min()
            .unwrap_or(0);
        let v = shadow.verdicts_through(through);
        assert!(v.compared >= finals && finals > 0, "{mix}: {} frames compared, {finals} signed frames", v.compared);
        let kinds = |f: fn(&pe_replica::physics_shadow::MaskedKinds) -> bool| {
            v.masked_only.iter().filter(|m| m.3.as_ref().is_some_and(f)).count()
        };
        let line = serde_json::json!({
            "scene": r.scenario.mix(),
            "balls": s.balls,
            "members": s.tracks.len(),
            "workers": s.workers,
            "flood": s.flood,
            "frames": frames,
            "through": through.0,
            "finals": finals,
            "owed_open": v.owed_open,
            "records": v.records,
            "compared": v.compared,
            "both_equal": v.both_equal,
            "both_unequal": v.both_unequal,
            "masked_only": v.masked_only.len(),
            "masked_slots": kinds(|k| k.slots),
            "masked_ids": kinds(|k| k.ids),
            "masked_order": kinds(|k| k.order),
            "first_masked_only": format!("{:?}", &v.masked_only[..v.masked_only.len().min(4)]),
            "unexplained": format!("{:?}", v.unexplained),
            "not_a_function": format!("{:?}", v.not_a_function),
            "later_split": format!("{:?}", v.later_split),
            "unencoded": v.unencoded,
            "clean": v.clean(),
        });
        println!("{line}");
        lines.push_str(&line.to_string());
        lines.push('\n');
        std::fs::write(&path, &lines).expect("the JSON lines");
        if !v.clean() {
            dirty.push(r.scenario.mix());
        }
    }
    println!("wrote {}", path.display());
    assert!(dirty.is_empty(), "findings in {dirty:?}");
}

/// One ended job's record for the l4-p4 rows (L4's default-on piece 4): times in ms.
fn job_json(j: &pe_replica::rerun::JobRecord) -> serde_json::Value {
    let ms = |ns: u64| ns as f64 / 1e6;
    let c = &j.cost;
    let m = j.mask.as_ref();
    serde_json::json!({
        "base": j.base.0, "end": j.end,
        "mask_start_ms": ms(c.mask_start_ns), "setup_ms": ms(c.setup_ns),
        "masked_ms": ms(c.masked_ns), "masked_frames": c.masked_frames,
        "whole_ms": ms(c.whole_ns), "whole_frames": c.whole_frames,
        "rebuild_ms": ms(c.rebuild_ns), "window1_ms": ms(c.windows_ns[0]), "window2_ms": ms(c.windows_ns[1]),
        "wall_ms": ms(c.wall_ns),
        "refused": m.and_then(|m| m.refused),
        "violation": m.and_then(|m| m.violation).map(|(v, f)| serde_json::json!([v.name(), f.0])),
        "whole_from": m.and_then(|m| m.whole_from).map(|f| f.0),
        "reach_k": m.map(|m| [m.reach_k.0, m.reach_k.1]),
        "joins": m.map(|m| m.joins.iter().map(|&(j, g, n)| [j.0, g.0, n as u64]).collect::<Vec<_>>()),
        "restepped": m.map(|m| m.restepped),
        "handed": m.map(|m| m.end.is_some_and(|e| e.violation.is_none()) && m.violation.is_none()),
        "end_frame_leaf_writes": m.map(|m| m.end_frame_leaf_writes),
        "row_missing_why": m.and_then(|m| m.row_missing_why.clone()),
        "tail_keys": m.map(|m| [m.tail_keys.0, m.tail_keys.1]),
    })
}

/// Re-solve step 4, L4's default-on piece 4 (@engine-architect's plan ruling): masked against whole re-run jobs, each
/// job timed. Modes: `whole` (masked jobs on, every job refused at its start: the live loop's cost the same as
/// `masked`'s), `masked`, and the live-only pair `live_off` (masked jobs off) and `live_switch` (as `whole`), run
/// `PE_L4_LIVE_FRAMES` frames each (default 900) once per scene. Scenes at 500 balls: four swatters, four still hands,
/// `annex` (three still hands at the pit, member 3 swatting a 20-ball annex 9 m along x, the only member in burst
/// mode), and `annex_busy` (the same with members 0-2 swatting the pit, so the annex is a small share of what's awake). Every scene has the burst mode on, so late entries start jobs; its seed and holds are the same in every
/// mode. `PE_L4_REPS` reps (default 4) alternate whole and masked; `PE_L4_SCENES` and `PE_L4_MODES` pick some;
/// `PE_RESOLVE_FRAMES` frames each (default 2700, 30 s). One JSON line per run to `PE_RESOLVE_OUT/l4-p4.jsonl`, each
/// member's live tick times and every job it ended. It measures and decides nothing.
#[test]
#[ignore = "L4's default-on piece 4's measurements: run on purpose, in release"]
fn l4_piece4_runs() {
    use pe_replica::l4log::{L4LogReport, L4Logs};
    use std::sync::Mutex;
    let env = |k: &str, d: u64| std::env::var(k).ok().and_then(|f| f.parse().ok()).unwrap_or(d);
    let frames = env("PE_RESOLVE_FRAMES", 2700);
    let live_frames = env("PE_L4_LIVE_FRAMES", 900);
    let reps = env("PE_L4_REPS", 4);
    let scenes_only = std::env::var("PE_L4_SCENES").ok();
    let modes_only = std::env::var("PE_L4_MODES").ok();
    let picked = |only: &Option<String>, x: &str| only.as_ref().is_none_or(|o| o.split(',').any(|y| y == x));
    let mean =
        |v: &[u32]| if v.is_empty() { 0.0 } else { v.iter().map(|&x| f64::from(x)).sum::<f64>() / v.len() as f64 };
    let q = |v: &[u32], p: f64| {
        let mut v = v.to_vec();
        v.sort_unstable();
        v.get(((v.len().max(1) - 1) as f64 * p).round() as usize).copied().unwrap_or(0)
    };
    let out = std::env::var_os("PE_RESOLVE_OUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_exe().expect("this binary").parent().expect("its folder").to_path_buf());
    std::fs::create_dir_all(&out).expect("the output folder");
    let path = out.join("l4-p4.jsonl");
    let hold = env("PE_L4_HOLD_MS", 800);
    // (c): keys at every cut kept young, and every key grouped (test knobs: they size what fixes 1 and 2 would give).
    // PE_L4_GROUPED=1 the grouped knob alone.
    let aligned = env("PE_L4_ALIGNED", 0) == 1;
    let grouped = aligned || env("PE_L4_GROUPED", 0) == 1;
    let cut_every = u64::from(RATE.hz()).div_ceil(10);
    let base = Scenario {
        frames,
        balls: 500,
        burst: true,
        burst_hold_ms: hold,
        reruns: true,
        keyframes: if aligned { Keyframes::Young(cut_every) } else { Keyframes::Log4 },
        grouped_always: grouped,
        by_id: true,
        ..Scenario::default()
    };
    let annex = Annex { member: 3, balls: 20, at: [9.0, 0.0, 0.0] };
    let scenes: [(&str, Scenario); 4] = [
        ("swat*4", Scenario { tracks: vec![Track::Swat; 4], ..base.clone() }),
        ("still*4", Scenario { tracks: vec![Track::Still; 4], ..base.clone() }),
        (
            "annex",
            Scenario {
                tracks: vec![Track::Still, Track::Still, Track::Still, Track::Swat],
                annex: Some(annex),
                burst_member: annex.member,
                ..base.clone()
            },
        ),
        (
            "annex_busy",
            Scenario {
                tracks: vec![Track::Swat, Track::Swat, Track::Swat, Track::Swat],
                annex: Some(annex),
                burst_member: annex.member,
                ..base.clone()
            },
        ),
    ];
    let mut lines = String::new();
    // Each scene's reps alternate the order of whole and masked; the live-only pair comes last, once per scene.
    let mut runs: Vec<(usize, usize, &str, u64)> = Vec::new();
    for rep in 0..reps as usize {
        let order = if rep % 2 == 0 { ["whole", "masked"] } else { ["masked", "whole"] };
        for k in 0..scenes.len() {
            runs.extend(order.map(|mode| (rep, k, mode, frames)));
        }
    }
    for k in 0..scenes.len() {
        runs.extend(["live_off", "live_switch"].map(|mode| (0, k, mode, live_frames)));
    }
    for (rep, k, mode, run_frames) in runs {
        let (name, s0) = &scenes[k];
        {
            if !picked(&scenes_only, name) || !picked(&modes_only, mode) {
                continue;
            }
            let sinks: Vec<Arc<Mutex<L4LogReport>>> =
                (0..s0.tracks.len()).map(|_| Arc::new(Mutex::new(L4LogReport::default()))).collect();
            let held = sinks.clone();
            let logs = L4Logs { couplings: false, moves: false, rows: false };
            let s = Scenario {
                frames: run_frames,
                replica_hook: Some(ReplicaHook(Arc::new(move |i, r| r.with_l4_logs(logs, held[i].clone())))),
                masked_jobs: mode != "live_off",
                masked_refuse_all: mode == "whole" || mode == "live_switch",
                ..s0.clone()
            };
            let r = run(&s);
            let members: Vec<serde_json::Value> = (r.members.iter().zip(&sinks))
                .map(|(m, sink)| {
                    let l = sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    serde_json::json!({
                        "tick_ms": m.tick_ms.json(),
                        "stepped": m.stats.phases.stepped,
                        "resimulated": m.stats.phases.resimulated,
                        "reruns": reruns_json(&l.reruns),
                        // (M2 F6) Signing, for the Pending caveat: signed points, the highest signed frame, and the
                        // cuts a job left unanswered or held waiting.
                        "signed": m.signed.len(),
                        "signed_max": m.signed.iter().map(|p| p.frame.0).max(),
                        "unmatched": l.reruns.unmatched,
                        "final_waits": l.reruns.final_waits,
                        "jobs": l.jobs.iter().map(job_json).collect::<Vec<_>>(),
                        "keys": {
                            "grouped": { "n": l.key_grouped_ns.len(), "us_mean": mean(&l.key_grouped_ns) / 1e3,
                                "us_p95": f64::from(q(&l.key_grouped_ns, 0.95)) / 1e3,
                                "bytes_mean": mean(&l.key_grouped_bytes), "bytes_max": q(&l.key_grouped_bytes, 1.0) },
                            "whole": { "n": l.key_whole_ns.len(), "us_mean": mean(&l.key_whole_ns) / 1e3,
                                "us_p95": f64::from(q(&l.key_whole_ns, 0.95)) / 1e3,
                                "bytes_mean": mean(&l.key_whole_bytes), "bytes_max": q(&l.key_whole_bytes, 1.0) },
                        },
                    })
                })
                .collect();
            let line = serde_json::json!({
                "scene": name, "mode": mode, "rep": rep, "frames": run_frames, "wall_s": r.wall_s, "aligned": aligned,
                "grouped": grouped,
                "members": members,
            });
            println!("{line}");
            lines.push_str(&line.to_string());
            lines.push('\n');
            std::fs::write(&path, &lines).expect("the jsonl");
        }
    }
    println!("wrote {}", path.display());
}

/// A member's re-run jobs for the l4-step0 rows: started and how they ended, each job's base kind, and how masked
/// jobs went by reason (pe-replica's `MaskCounts`: handed over masked, whole from a rewind, refused at the start by
/// reason, or whole at a violation as `whole_at_<kind>`; nonzero ones only).
fn reruns_json(r: &pe_replica::rerun::RerunCounts) -> serde_json::Value {
    let mask: serde_json::Map<String, serde_json::Value> =
        r.mask.named().into_iter().map(|(name, n)| (name, n.into())).collect();
    serde_json::json!({
        "started": r.started, "done": r.done, "swaps": r.swaps, "missed": r.missed, "failed": r.failed,
        "base": { "swapped": r.base_swapped, "derived": r.base_derived, "first": r.base_first, "ring": r.base_ring, "unknown": r.base_unknown },
        "masked_reports": r.mask.reports,
        "masked": mask,
    })
}

/// Re-solve step 4, L4 step 0 (@engine-architect's open points 2 and 3, `step4-l4-design-d1.md` section 6): what the
/// live loop would keep for L4's re-run job and what it costs, over pit 500 with four swatters, a holder with two
/// swatters, a swatter with two open hands, and four still hands (mostly asleep). Each scene runs with the logs off,
/// with the coupling and proxy-move logs on, and with the digest rows on (pe-replica `l4log`; `PE_L4_MODES` picks
/// some, `PE_L4_SCENES` some scenes by mix), `PE_L4_REPS` times each (default 1) in that order, `PE_RESOLVE_FRAMES` frames each (default 2700, 30 s). One JSON line per run to
/// `PE_RESOLVE_OUT/l4-step0.jsonl`. It measures and decides nothing.
#[test]
#[ignore = "L4 step 0's measurements: run on purpose, in release"]
fn l4_step0_runs() {
    use pe_replica::l4log::{L4LogReport, L4Logs};
    use std::sync::Mutex;
    let frames = std::env::var("PE_RESOLVE_FRAMES").ok().and_then(|f| f.parse().ok()).unwrap_or(2700);
    let reps: usize = std::env::var("PE_L4_REPS").ok().and_then(|f| f.parse().ok()).unwrap_or(1);
    let only = std::env::var("PE_L4_SCENES").ok();
    // The modes to run (`off,logs,rows`); the first one run is what the others must match.
    let modes_only = std::env::var("PE_L4_MODES").ok();
    let out = std::env::var_os("PE_RESOLVE_OUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_exe().expect("this binary").parent().expect("its folder").to_path_buf());
    std::fs::create_dir_all(&out).expect("the output folder");
    let path = out.join("l4-step0.jsonl");
    let base = Scenario { frames, balls: 500, by_id: true, ..Scenario::default() };
    let scenes = [
        vec![Track::Swat; 4],
        vec![Track::Hold, Track::Swat, Track::Swat],
        vec![Track::Swat, Track::Open, Track::Open],
        vec![Track::Still; 4],
    ];
    // `masked`: L4 piece 3's live cost, the coupling log with masked jobs on (the entry log, and a job's dry input).
    let modes: [(&str, Option<L4Logs>); 4] = [
        ("off", None),
        ("logs", Some(L4Logs { couplings: true, moves: true, rows: false })),
        ("rows", Some(L4Logs { couplings: false, moves: false, rows: true })),
        ("masked", Some(L4Logs { couplings: true, moves: false, rows: false })),
    ];
    let mean =
        |v: &[u32]| if v.is_empty() { 0.0 } else { v.iter().map(|&x| f64::from(x)).sum::<f64>() / v.len() as f64 };
    let q = |v: &[u32], p: f64| {
        let mut v = v.to_vec();
        v.sort_unstable();
        v.get(((v.len().max(1) - 1) as f64 * p).round() as usize).copied().unwrap_or(0)
    };
    let mut lines = String::new();
    for _ in 0..reps {
        for tracks in &scenes {
            let s0 = Scenario { tracks: tracks.clone(), ..base.clone() };
            if only.as_ref().is_some_and(|o| !o.split(',').any(|x| x == s0.mix())) {
                continue;
            }
            let mut off: Option<Report> = None;
            for (mode, logs) in modes {
                if modes_only.as_ref().is_some_and(|o| !o.split(',').any(|x| x == mode)) {
                    continue;
                }
                let sinks: Vec<Arc<Mutex<L4LogReport>>> =
                    (0..tracks.len()).map(|_| Arc::new(Mutex::new(L4LogReport::default()))).collect();
                let held = sinks.clone();
                let s = Scenario {
                    replica_hook: logs
                        .map(|logs| ReplicaHook(Arc::new(move |i, r| r.with_l4_logs(logs, held[i].clone())))),
                    masked_jobs: mode == "masked",
                    ..s0.clone()
                };
                let r = run(&s);
                let members: Vec<serde_json::Value> = (r.members.iter().zip(&sinks))
                    .map(|(m, sink)| {
                        let l = sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        let c = m.stats.replay_costs.as_ref();
                        let stepped = m.stats.phases.stepped.max(1) as f64;
                        let root_rows = serde_json::json!({ "n": l.root_rows.len(), "rows_mean": mean(&l.root_rows),
                                "rows_max": q(&l.root_rows, 1.0), "bytes_mean": mean(&l.root_rows_bytes),
                                "bytes_max": q(&l.root_rows_bytes, 1.0), "us_mean": mean(&l.root_rows_ns) / 1e3,
                                "us_p95": f64::from(q(&l.root_rows_ns, 0.95)) / 1e3,
                                "us_max": f64::from(q(&l.root_rows_ns, 1.0)) / 1e3 });
                        serde_json::json!({
                            "tick_ms": m.tick_ms.json(),
                            "stepped": m.stats.phases.stepped,
                            "resimulated": m.stats.phases.resimulated,
                            "step_live_ms_per_frame": c.map(|c| c.step_live_us as f64 / 1e3 / stepped),
                            "physics_live_ms_per_frame": c.map(|c| c.physics_live_us as f64 / 1e3 / stepped),
                            "root_live_ms": c.map(|c| c.root_live_us as f64 / 1e3),
                            "reseed_us": { "n": l.reseed_ns.len(), "mean": mean(&l.reseed_ns) / 1e3,
                                "p95": f64::from(q(&l.reseed_ns, 0.95)) / 1e3, "sum_ms": l.reseed_ns.iter().map(|&x| f64::from(x)).sum::<f64>() / 1e6 },
                            "replays": c.map(|c| c.replays),
                            "restore_ms": c.map(|c| c.restore_us as f64 / 1e3),
                            "restep_ms": c.map(|c| c.restep_us as f64 / 1e3),
                            "physics_replayed_ms": c.map(|c| c.physics_replayed_us as f64 / 1e3),
                            "drain_us": { "n": l.drain_ns.len(), "mean": mean(&l.drain_ns) / 1e3,
                                "p95": f64::from(q(&l.drain_ns, 0.95)) / 1e3, "max": f64::from(q(&l.drain_ns, 1.0)) / 1e3 },
                            "row_us": { "n": l.row_ns.len(), "mean": mean(&l.row_ns) / 1e3,
                                "p95": f64::from(q(&l.row_ns, 0.95)) / 1e3 },
                            "row_groups": { "mean": mean(&l.row_groups), "max": q(&l.row_groups, 1.0) },
                            "row_bytes": { "mean": mean(&l.row_bytes), "max": q(&l.row_bytes, 1.0) },
                            "span_frames": { "mean": mean(&l.span_frames), "p95": q(&l.span_frames, 0.95),
                                "max": q(&l.span_frames, 1.0) },
                            "peak_log_frames": l.peak_log_frames,
                            "peak_log_bytes": l.peak_log_bytes,
                            "peak_rows": l.peak_rows,
                            "peak_row_bytes": l.peak_row_bytes,
                            "peak_row_bytes_members": l.peak_row_bytes_members,
                            "kept_transfer_bytes": l.kept_transfer_bytes,
                            "kept_images_unique_bytes": l.kept_images_unique_bytes,
                            "kept_images_capped_bytes": l.kept_images_capped_bytes,
                            "kept_ring_unique_bytes": l.kept_ring_unique_bytes,
                            "kept_ring_grouped": l.kept_ring_grouped,
                            "keyframes_grouped": l.keyframes_grouped,
                            "keyframes_whole": l.keyframes_whole,
                            "coupling_reseeds": l.coupling_reseeds,
                            "snapshots": l.coupling_costs.snapshots,
                            "snapshot_ms": l.coupling_costs.snapshot_ns as f64 / 1e6,
                            "put_backs": l.coupling_costs.put_backs,
                            "put_back_ms": l.coupling_costs.put_back_ns as f64 / 1e6,
                            "put_backs_remapped": l.coupling_costs.remapped,
                            "put_back_map_ms": l.coupling_costs.put_back_map_ns as f64 / 1e6,
                            "put_back_set_ms": l.coupling_costs.put_back_set_ns as f64 / 1e6,
                            "root_rows": root_rows,
                            "reruns": reruns_json(&l.reruns),
                        })
                    })
                    .collect();
                // A split fails the row, after its line is written.
                let roots = r.sig_roots();
                let line = serde_json::json!({
                    "harness": "resolve_cost/l4-step0",
                    "scene": format!("pit{}", s.balls),
                    "mix": s.mix(),
                    "mode": mode,
                    "frames": frames,
                    "commit": env!("PE_SOURCE_COMMIT"),
                    "machine": { "os": std::env::consts::OS,
                        "threads": std::thread::available_parallelism().map_or(0, |n| n.get()) },
                    "build": if cfg!(debug_assertions) { "debug" } else { "release" },
                    "wall_s": r.wall_s,
                    "roots": roots.as_ref().map_or(0, |x| x.len()),
                    // The logs change nothing: the same roots and effect streams as the run without them.
                    "same_as_off": off.as_ref().map(|o| same_outcome(o, &r).map_err(|e| e.to_string())),
                    "per_member": members,
                });
                println!("{line}");
                lines.push_str(&line.to_string());
                lines.push('\n');
                std::fs::write(&path, &lines).expect("the JSON lines");
                if let Err(e) = roots {
                    panic!("{mode}: {e}");
                }
                if let Some(o) = &off {
                    let same = same_outcome(o, &r);
                    assert!(same.is_ok(), "{} {mode}: {same:?}", s.mix());
                } else {
                    off = Some(r);
                }
            }
        }
    }
    println!("wrote {}", path.display());
}

/// Red 1 (spec 4): the probe changes nothing. The same scenario with the probe on and off gives the same roots at
/// every signed point both share and the same effect streams; and the comparison catches a 1 mm change of one member's
/// hand at one frame, as a probe that perturbed input would make (its own red).
#[test]
#[ignore = "two-machine runs: release (module docs)"]
fn the_probe_changes_nothing() {
    assert!(crate::world::cost_probe().is_none(), "no process-wide probe, so `probe: false` measures nothing");
    let s = Scenario::default();
    let on = run(&s);
    let off = run(&Scenario { probe: false, ..s.clone() });
    let shared = same_outcome(&on, &off).unwrap_or_else(|e| panic!("probe on and off: {e}"));
    println!("probe on and off agree at {shared} signed points");
    let perturbed = run(&Scenario { probe: false, perturb_at: Some(200), ..s });
    let seen = same_outcome(&on, &perturbed).expect_err("a 1 mm change at frame 200 went unseen");
    assert!(!seen.contains("in common"), "seen only by comparing too little: {seen}");
    println!("the 1 mm change: {seen}");
}

/// Red 3's unread-share answers (spec 4): with two open hands every compared replay finds nothing new for the physics
/// (at least 95 %), and with two swats nearly none do (at most 10 %).
#[test]
#[ignore = "two-machine runs: release (module docs)"]
fn open_hands_go_unread_and_swats_are_read() {
    let s = |tracks| Scenario { tracks, window_ms: 0, ..Scenario::default() };
    let share = |r: &Report| -> Vec<f64> {
        (r.members.iter())
            .map(|m| {
                let c = m.stats.replay_costs.expect("probed");
                assert!(c.replays_compared > 10, "{}: {c:?}", r.scenario.mix());
                c.replays_unread as f64 / c.replays_compared as f64
            })
            .collect()
    };
    let open = run(&s(vec![Track::Open, Track::Open]));
    let swat = run(&s(vec![Track::Swat, Track::Swat]));
    let (o, w) = (share(&open), share(&swat));
    println!("unread share: open {o:?}, swat {w:?}");
    assert!(o.iter().all(|x| *x >= 0.95), "open hands: {o:?}");
    assert!(w.iter().all(|x| *x <= 0.10), "swats: {w:?}");
}

/// Red 4 (spec 4): the physics worker count changes no root and no effect (parallel-physics.md 5): the same scenario at
/// 1, 2 and 4 workers. Correctness only; under heavy.sh's idle priority the workers' timings mean nothing.
#[test]
#[ignore = "two-machine runs: release (module docs)"]
fn the_worker_count_changes_nothing() {
    let one = run(&Scenario { workers: 1, ..Scenario::default() });
    for workers in [2, 4] {
        let many = run(&Scenario { workers, ..Scenario::default() });
        let shared = same_outcome(&one, &many).unwrap_or_else(|e| panic!("1 and {workers} workers: {e}"));
        println!("1 and {workers} workers agree at {shared} signed points");
    }
}

/// Each replay is put down to the members whose entries were at its changed frame: with one swatter and one open hand,
/// the open member's rollbacks are the swatter's and the swatter's the open member's; with four members, every other
/// member causes some. Also checks the knobs reach the replica: every-frame keyframes leave no frame before the change.
#[test]
#[ignore = "two-machine runs: release (module docs)"]
fn replays_are_put_down_to_their_causes() {
    let r = run(&Scenario::default());
    let (a, b) = (&r.members[0], &r.members[1]);
    println!("member 0 by cause {:?} ({:?}), member 1 {:?} ({:?})", a.by_cause, a.uncaused, b.by_cause, b.uncaused);
    assert!(a.by_cause[1].0 > 0 && b.by_cause[0].0 > 0, "each member's rollbacks come from the other");
    assert!(a.by_cause[0] == (0, 0) && b.by_cause[1] == (0, 0), "never from a member's own entries");
    let total = |m: &MemberReport| m.stats.phases.rollbacks;
    assert!(a.by_cause[1].0 + a.uncaused.0 >= total(a) / 2, "most of member 0's rollbacks have a cause: {a:?}");
    let four =
        run(&Scenario { tracks: vec![Track::Swat, Track::Open, Track::Open, Track::Swat], ..Scenario::default() });
    for (i, m) in four.members.iter().enumerate() {
        for k in (0..4).filter(|k| *k != i) {
            assert!(m.by_cause[k].0 > 0, "member {i} has no rollback from member {k}: {:?}", m.by_cause);
        }
        assert_eq!(m.by_cause[i], (0, 0), "member {i}'s own entries");
    }
    let dense = run(&Scenario { keyframes: Keyframes::Every(1), ..Scenario::default() });
    for (i, m) in dense.members.iter().enumerate() {
        let c = m.stats.replay_costs.expect("probed");
        assert_eq!(c.frames_before_change, 0, "member {i}: a keyframe every frame: {c:?}");
    }
}

/// Red 2 (spec 4): the split adds up. The restore and the re-steps' timed parts (physics, roots, scans, keyframes,
/// digest, and the named stages: entries, logic, movers, hands, hits, the frame's end, motion rows) are at least 90 % of the replay time, the probe's restore plus re-step timers, for every member of a swat and
/// an open run. Its red is a commit that stops counting the physics timer (branch logic/resolve-e1-red2).
#[test]
#[ignore = "two-machine runs: release (module docs)"]
fn the_split_adds_up() {
    for tracks in [vec![Track::Swat, Track::Open], vec![Track::Open, Track::Open]] {
        let r = run(&Scenario { tracks, ..Scenario::default() });
        for (i, m) in r.members.iter().enumerate() {
            let c = m.stats.replay_costs.expect("probed");
            assert!(c.replays > 10, "{} member {i}: {c:?}", r.scenario.mix());
            let sp = split(&c);
            println!("{} member {i}: {sp:?}, covered {:.3}", r.scenario.mix(), sp.covered());
            assert!(
                sp.covered() >= 0.9,
                "{} member {i}: the parts are {:.3} of the replay",
                r.scenario.mix(),
                sp.covered()
            );
        }
    }
}

/// The plain full replay a saving is checked against (spec 4): coalescing off, `reuse_live` off, today's keyframes, and
/// the burst mode on, so late packets are forced. Every later saving's setting goes here off too, once it has one.
pub(crate) fn full_replay(s: &Scenario) -> Scenario {
    // Never the variant's test-only perturbation: the reference is the unperturbed scenario.
    Scenario {
        window_ms: 0,
        reuse_live: false,
        keyframes: Keyframes::Log4,
        burst: true,
        probe: false,
        perturb_at: None,
        skip_replay_roots: false,
        ..s.clone()
    }
}

/// Spec 4's reusable check for every later saving: `variant` (a saving on) gives the same roots as the plain full
/// replay of the same scenario, at every signed point both have and for every member, with the burst mode forcing late
/// packets in both. Roots cover the world and every claim. Effect streams are compared only when the two runs replay at
/// the same pace (the same window): a different window publishes different predicted views, which changes the stream
/// without changing what settles. `Ok` gives the signed points compared.
pub(crate) fn same_as_full_replay(variant: &Scenario) -> Result<usize, String> {
    let v = Scenario { burst: true, ..variant.clone() };
    let full = full_replay(&v);
    let (a, b) = (run(&v), run(&full));
    let shared = same_signed(&a, &b).map_err(|e| format!("against the full replay: {e}"))?;
    if v.window_ms == full.window_ms {
        for (i, (x, y)) in a.members.iter().zip(&b.members).enumerate() {
            if x.effects != y.effects {
                return Err(format!("member {i}'s effect stream differs from the full replay's"));
            }
        }
    }
    Ok(shared)
}

/// `same_as_full_replay` on today's savings (the 100 ms window, `reuse_live`, denser keyframes), and its own red: a variant whose
/// member 0 moved 1 mm at one frame is told apart from the full replay.
#[test]
#[ignore = "two-machine runs: release (module docs)"]
fn todays_savings_match_the_full_replay() {
    for (name, v) in [
        ("100 ms window + reuse_live", Scenario::default()),
        ("every-frame keyframes", Scenario { keyframes: Keyframes::Every(1), ..Scenario::default() }),
        (
            "four members",
            Scenario { tracks: vec![Track::Swat, Track::Open, Track::Closed, Track::Swat], ..Scenario::default() },
        ),
    ] {
        let n = same_as_full_replay(&v).unwrap_or_else(|e| panic!("{name}: {e}"));
        println!("{name}: the same as the full replay at {n} signed points");
    }
    let broken = Scenario { perturb_at: Some(200), ..Scenario::default() };
    let seen = same_as_full_replay(&broken).expect_err("a 1 mm change at frame 200 went unseen");
    assert!(!seen.contains("in common"), "seen only by comparing too little: {seen}");
    println!("the 1 mm change: {seen}");
}

/// The burst mode bites: with member 0's messages held 150 ms every 2 s, member 1's deepest rollback in the seconds after
/// a hold is deeper than in the seconds without one.
#[test]
#[ignore = "two-machine runs: release (module docs)"]
fn the_burst_mode_deepens_the_replays_after_each_hold() {
    let r = run(&Scenario { burst: true, frames: 900, ..Scenario::default() });
    let ps = &r.members[1].per_second;
    println!("member 1 per second (rollbacks, deepest, frames): {ps:?}");
    let calm = run(&Scenario { frames: 900, ..Scenario::default() });
    for (name, x) in [("burst", &r), ("calm", &calm)] {
        let st: Vec<_> = x.members.iter().map(|m| (m.stats.voided_own, m.stats.voided_others)).collect();
        println!("{name}: voided (own, others) per member {st:?}");
    }
    // Holds start at seconds 2, 4, 6, 8, ...; a release comes 150 ms later, in the same second. A packet held from the
    // hold's start arrives 9 frames later than it would have, so the deepest rollback in every held second must be at
    // least 6 frames deeper than the deepest in any calm one.
    // The first second warms up, and the run's last seconds are partial: neither counts.
    let (held, calm): (Vec<_>, Vec<_>) = (1..ps.len() - 2).partition(|t| t % 2 == 0);
    let calm_deepest = calm.iter().map(|t| ps[*t].1).max().unwrap_or(0);
    for t in &held {
        assert!(
            ps[*t].1 >= calm_deepest + 6,
            "second {t}: deepest {} against {calm_deepest} when calm: {ps:?}",
            ps[*t].1
        );
    }
}

/// The held-ball scene holds a ball: the holding member's hand grabs, in a stirred pit and on its own.
#[test]
#[ignore = "two-machine runs: release (module docs)"]
fn the_hold_track_takes_a_ball() {
    for tracks in [vec![Track::Swat, Track::Hold], vec![Track::Hold, Track::Open]] {
        let s = Scenario { tracks, frames: 600, ..Scenario::default() };
        let r = run(&s);
        let k = s.tracks.iter().position(|t| *t == Track::Hold).expect("a held ball");
        assert!(r.members[k].stats.hands.iter().any(|h| h.grabs > 0), "{}: member {k}'s hand took no ball", s.mix());
    }
}

/// The spawn flood spawns: a short flood's stacks are all accepted and both members agree on the roots.
#[test]
#[ignore = "two-machine runs: release (module docs)"]
fn the_flood_spawns_its_stacks() {
    let r =
        run(&Scenario { tracks: vec![Track::Still, Track::Still], flood: Some(4), frames: 600, ..Scenario::default() });
    assert!(r.flood.asked >= 25 && r.flood.refused == 0 && r.flood.errors == 0, "{:?}", r.flood);
    let roots = r.sig_roots().unwrap_or_else(|e| panic!("{e}"));
    assert!(roots.len() >= MIN_SIGNED, "few signed points: {}", roots.len());
}

/// E3's saving keeps the roots: skipping the replays' roots gives the same final roots as the full replay.
#[test]
#[ignore = "two-machine runs: release (module docs)"]
fn skipping_replay_roots_matches_the_full_replay() {
    let n = same_as_full_replay(&Scenario { skip_replay_roots: true, ..Scenario::default() }).expect("the same roots");
    println!("skip_replay_roots: the same as the full replay at {n} signed points");
}

// ---- F6: the signed points in place of the final cuts (@world-chunks, 2026-12-09) -------------------------------
//
// F6 removes the vote and its final cuts. A member's roots are then the ones it signs at the signature frames: a
// `SigPoint { frame, digest, root }` for each, the digest naming the entry set its state there holds. Two members at
// one frame with different digests hold different sets (one is catching up), so their roots may rightly differ: roots
// are compared per (frame, digest), never per frame alone.

/// Roots by the (frame, set digest) they were signed at.
pub(crate) type SigRoots = BTreeMap<(Frame, pe_seams::Hash), pe_seams::Hash>;

/// The roots the members signed, by (frame, digest): `Err` at the first (frame, digest) two members signed with
/// different roots (a desync, what `Report::roots`' split was).
pub(crate) fn agreed_sig_roots(members: &[Vec<pe_seams::SigPoint>]) -> Result<SigRoots, String> {
    let mut all = SigRoots::new();
    for (i, points) in members.iter().enumerate() {
        for p in points {
            if all.insert((p.frame, p.digest), p.root).is_some_and(|was| was != p.root) {
                return Err(format!("member {i}'s root at frame {} (digest {:?}) splits", p.frame.0, p.digest));
            }
        }
    }
    Ok(all)
}

/// Two runs of one scenario's signed roots compared at every (frame, digest) both signed: `Ok` with how many. `Err` at
/// the first frame both runs signed with no digest in common (they held different entries there, as a changed input
/// makes: the vote's cuts differed in their heads), at the first (frame, digest) whose roots differ, or with fewer than
/// `min` in common.
pub(crate) fn same_sig_roots(a: &SigRoots, b: &SigRoots, min: usize) -> Result<usize, String> {
    let frames = |r: &SigRoots| r.keys().map(|k| k.0).collect::<std::collections::BTreeSet<Frame>>();
    for f in frames(a).intersection(&frames(b)) {
        if !a.keys().any(|k| k.0 == *f && b.contains_key(k)) {
            return Err(format!("the runs signed frame {} over different entries", f.0));
        }
    }
    let shared: Vec<&(Frame, pe_seams::Hash)> = a.keys().filter(|k| b.contains_key(k)).collect();
    if let Some(k) = shared.iter().find(|k| a[k] != b[k]) {
        return Err(format!("the roots differ at frame {} (digest {:?})", k.0.0, k.1));
    }
    if shared.len() < min {
        return Err(format!("only {} signed points in common", shared.len()));
    }
    Ok(shared.len())
}

/// The highest signature frame every member signed with one digest (the masked rows' "through" frame, which the highest
/// cut every member saw was).
pub(crate) fn common_sig_frame(members: &[Vec<pe_seams::SigPoint>]) -> Option<Frame> {
    let (first, rest) = members.split_first()?;
    (first.iter())
        .filter(|p| rest.iter().all(|m| m.iter().any(|q| q.frame == p.frame && q.digest == p.digest)))
        .map(|p| p.frame)
        .max()
}

#[cfg(test)]
mod sig_points {
    use super::*;
    use pe_seams::{Hash, SigPoint};

    fn at(frame: u64, digest: u8, root: u8) -> SigPoint {
        SigPoint { frame: Frame(frame), digest: Hash([digest; 32]), root: Hash([root; 32]) }
    }

    #[test]
    fn members_agree_by_frame_and_digest_and_a_catching_up_member_is_no_split() {
        // Member 1 signed frame 240 with another set (it lacked entries): a different root there is no split.
        let members = vec![vec![at(120, 1, 10), at(240, 2, 20)], vec![at(120, 1, 10), at(240, 3, 21)]];
        let roots = agreed_sig_roots(&members).expect("no split");
        assert_eq!(roots.len(), 3);
        assert_eq!(common_sig_frame(&members), Some(Frame(120)), "240 isn't signed with one digest by both");
    }

    #[test]
    fn one_digest_two_roots_is_a_split() {
        let members = vec![vec![at(120, 1, 10)], vec![at(120, 1, 11)]];
        assert!(agreed_sig_roots(&members).unwrap_err().contains("frame 120"));
    }

    #[test]
    fn two_runs_compare_at_the_points_both_signed() {
        // In run a, member 1 signed 360 catching up (digest 4); both runs' member 0 signed it with digest 5.
        let a = agreed_sig_roots(&[vec![at(120, 1, 10), at(240, 2, 20), at(360, 5, 41)], vec![at(360, 4, 40)]])
            .expect("no split");
        let b = agreed_sig_roots(&[vec![at(120, 1, 10), at(240, 2, 20), at(360, 5, 41), at(480, 6, 60)]])
            .expect("one member");
        assert_eq!(same_sig_roots(&a, &b, 3), Ok(3), "(360, 4) is a's alone, and 480 b's alone: not compared");
        assert!(same_sig_roots(&a, &b, 4).unwrap_err().contains("only 3"));
        let c = agreed_sig_roots(&[vec![at(120, 1, 10), at(240, 2, 99)]]).expect("one member");
        assert!(same_sig_roots(&a, &c, 1).unwrap_err().contains("roots differ at frame 240"));
        // A changed input: frame 240 signed over other entries in each run.
        let d = agreed_sig_roots(&[vec![at(120, 1, 10), at(240, 3, 20)]]).expect("one member");
        assert!(same_sig_roots(&a, &d, 1).unwrap_err().contains("frame 240 over different entries"));
        assert!(same_sig_roots(&d, &a, 1).unwrap_err().contains("frame 240 over different entries"));
    }
}
