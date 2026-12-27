//! The world a machine opens (app.md 4, step 5), on pe-world through pe-replica's [`PeWorld`]: a new, empty world from
//! the origin ([`open_new`]), or M1's ball pit with the local member admitted ([`open_ball_pit`]). An opened save and a
//! joiner's import come later. Each is under [`FaultWorld`], which injects `--inject-fault-at`'s fault when this
//! process armed one ([`crate::fault`]).

use std::sync::{Arc, OnceLock};

use pe_replica::{CostProbe, PeWorld, ReplicaImpl, ScriptRunner, WorldModel};
use pe_seams::{DomainId, Frame, FrameClock, MemberKey, Offset, Pos, Replica, SimRate};
use pe_world::{BlobStore, World, perm, preset};

use crate::fault::{Fault, FaultWorld};

/// The member key this machine plays as until pe-net-crypto's identity lands (app.md 4, step 2). A fixed key is enough
/// for a world alone: the ball pit admits it as its admin, and the view marks its hands as the local player's.
// TODO(pe-net-crypto): the member key from this machine's identity file.
pub const DEV_MEMBER: MemberKey = MemberKey([0x1d; 32]);

/// A new, empty world at frame 0 under pe-replica's replica, at `rate`. The replica takes the frame clock, so the
/// view's `sim_time` is on the shared time base (S5). `seed` and `rate` are world settings; they come from the world
/// once configuration names it (app.md 4, step 1). The cut grid is this build's consensus setting, as in a session
/// ([`crate::genesis::replica_config`]). `runner` runs the world's scripts (pe-replica's `logic`): pe-app owns it,
/// since the build service hands it its modules.
pub fn open_new(
    seed: u64,
    rate: SimRate,
    clock: Arc<dyn FrameClock>,
    runner: Box<dyn ScriptRunner>,
) -> Result<Box<dyn Replica>, String> {
    let mut world = World::new(seed, BlobStore::default());
    world.set_rate(rate);
    let config = crate::genesis::replica_config(&crate::genesis::settings(), rate, clock);
    let replica =
        ReplicaImpl::new(FaultWorld::armed(PeWorld::new(world, DomainId(0))), config).map_err(|e| format!("{e:?}"))?;
    Ok(Box::new(probed(with_reruns(replica.with_runner(runner)))))
}

/// The replay costs' probe (pe_replica::costs) this process gives every replica it opens, once [`arm_cost_probe`]
/// made it: this machine's own counters and timers, never agreed state. `SimStats::replay_costs` reads it.
static COST_PROBE: OnceLock<CostProbe> = OnceLock::new();

/// The replay-cost probe `PE_REPLAY_COSTS` asks for: by default the times alone, which the end line's `replay_costs`
/// shows; with `all`, for tests and for finding faults, also what the physics read, which costs 2 to 8 % of every
/// rollback; none with `0`.
pub fn cost_probe_for(setting: Option<&str>) -> Option<CostProbe> {
    match setting.map(str::trim) {
        Some("0") => None,
        Some("all") => Some(pe_replica::costs::probe()),
        _ => Some(pe_replica::costs::probe_times()),
    }
}

/// Make `probe` this process's replay-cost probe (main does, with [`cost_probe_for`]'s): every replica opened from now on
/// measures into it. The first one stays.
pub fn arm_cost_probe(probe: CostProbe) {
    let _ = COST_PROBE.set(probe);
}

/// This process's replay-cost probe, if armed.
pub fn cost_probe() -> Option<CostProbe> {
    COST_PROBE.get().cloned()
}

/// How near the present a late entry's re-run is swapped in, in frames (pe-replica's `with_swaps`, replica.md P4):
/// the job parks at the first cut-grid frame within this of the present [I: the tests' 15, a quarter second at 60 Hz].
pub const SWAP_WITHIN: u64 = 15;

/// A replica over this machine's world with late entries re-run on a thread of their own and swapped in (v0.1.3 part
/// 1; pe-replica P3-P6), as every session's is: without it a change below the floor is a fault, and members diverge
/// or stop finalizing after a dark spell (P2-1's red, `sim::tests`). Each job runs on its own thread
/// ([`step_back`]), so a long re-run (a late entry's, or the re-sim budget's routed rollback) costs
/// the simulation thread only its feed and the swap, not the frames it re-steps. v0.1.3 and v0.1.4 stepped the job on
/// the simulation thread, 8 frames a tick (`with_reruns`, a wiring miss; the re-run threading fix).
///
/// pe-app's own unit rows keep each job on the simulation thread ([`on_sim_thread`]): they tick their members in
/// lockstep as fast as the machine goes, with no wall clock between ticks, so a job on a thread of its own would fall
/// behind by however the scheduler ran it, and their frame and job counts would move with it. Builds and the
/// integration rows run it threaded; `sim::tests` has a paced row for the threaded path.
pub fn with_reruns(replica: ReplicaImpl<FaultWorld>) -> ReplicaImpl<FaultWorld> {
    if cfg!(test) { on_sim_thread(replica) } else { threaded(replica) }
}

/// [`with_reruns`] as a build runs it: each job on a thread of its own.
pub(crate) fn threaded(replica: ReplicaImpl<FaultWorld>) -> ReplicaImpl<FaultWorld> {
    // (M2 F6 E) A donor's near-ask re-step runs on a thread of its own too (@engine-architect's ruling on the donor's
    // hitch): the driver answers the ask when it completes (`Sim::drive_hold`). One place turns on every off-thread
    // job.
    pe_world::set_search_thread_start(step_back);
    let replica = replica
        .with_threaded_reruns(Some(step_back))
        .with_returns()
        .with_hold_thread(Some(step_back))
        .with_swaps(SWAP_WITHIN)
        .with_places();
    // The root each machine signs every 2 s covers the whole world, so it is taken on a thread too.
    let (thread, check) = sig_switches();
    let replica = if check { replica.with_sig_check(true).with_handed_check(true) } else { replica };
    if thread { replica.with_sig_thread(Some(step_back)) } else { replica }
}

/// [`threaded`] for a row in simulated time, whose members tick as fast as the machine goes: the signed roots are taken in
/// the tick. On a thread, a busy machine would let seconds of the row go by before a root is there, and what the row finds
/// signed and compared at its end would follow the scheduler. A row waits for the other jobs while one is open
/// (`sim::tests`' `pace_while_open`); a root starts every 2 s, and nobody sees it run. Rows at the rate's own pace, and
/// pe-replica's, have the thread.
#[cfg(test)]
pub(crate) fn threaded_in_sim_time(replica: ReplicaImpl<FaultWorld>) -> ReplicaImpl<FaultWorld> {
    threaded(replica).with_sig_thread_inline()
}

/// Whether signature roots are taken on a thread, and whether each is also compared with one taken in the step: yes and
/// no, unless `PE_SIG_THREAD=0` or `PE_SIG_CHECK=1` says otherwise, to measure and to check them. The check covers the physics
/// worlds that swaps hand over as well. Local: neither changes a root.
pub fn sig_switches() -> (bool, bool) {
    let is = |name: &str, value: &str| std::env::var(name).is_ok_and(|v| v.trim() == value);
    (!is("PE_SIG_THREAD", "0"), is("PE_SIG_CHECK", "1"))
}

/// (Regions, step 2) Whether this player comes into a domain once what lies around them is there, with the rest following
/// ([`crate::entering`]): only where `PE_ENTER_EARLY=1` says so, for a trial. Local: nobody else needs to know.
pub fn enters_early() -> bool {
    std::env::var("PE_ENTER_EARLY").is_ok_and(|v| v.trim() == "1")
}

/// [`with_reruns`] as v0.1.3 and v0.1.4 ran it, and as pe-app's lockstep unit rows do: each job steps on the simulation
/// thread, at most 8 frames a tick.
pub(crate) fn on_sim_thread(replica: ReplicaImpl<FaultWorld>) -> ReplicaImpl<FaultWorld> {
    replica.with_reruns().with_returns().with_swaps(SWAP_WITHIN).with_places().with_sig_thread_inline()
}

/// Run on the thread of a job beside the game as it starts, a late entry's re-run or a part of a world made for somebody else. On Linux it steps
/// back a little behind the simulation, render and network threads: they get more of a full machine, and it still gets its share.
///
/// **On Windows it stays at normal priority.** There a thread below the others gets nothing at all while they keep every processor busy, but for a
/// short turn every few seconds. On a full machine a newcomer's first re-run had used 0.06 s of processor time after two minutes, so they stated
/// nothing and nothing settled for anybody (@physics-2, 2026-12-30, on a machine full of builds). And the game itself stood still for 2.5 s at a time
/// without using the processor, most likely for a lock that such a thread held. At the same priority Windows gives each its turn. So this holds for
/// every such thread, also where nobody waits for what it makes: they all use the running world's shared states, or its memory.
///
/// Elsewhere (macOS) it does nothing either. Best effort: a refusal leaves the thread as it is.
pub fn step_back() {
    #[cfg(target_os = "linux")]
    {
        // On Linux a nice value is the calling thread's alone when set with `who` 0 [V: setpriority(2), "Bugs": the
        // threads of a process don't share one]. 5 below normal; raising it again would need privileges.
        // SAFETY: no pointers; it only sets the calling thread's nice value.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 5) };
    }
}

/// (B8) For the measurement only: the Windows thread priority a domain connected in the background takes
/// (`i32::MIN`: none set). The app sets none: a connected domain's simulation keeps normal priority, as the present
/// one's, since its own players wait on it. Lowered, it starved under load and held their settling back by seconds,
/// while the present domain gained nothing measurable (domain browser M2, B8).
#[cfg(test)]
pub static BACKGROUND_LEVEL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(i32::MIN);

/// (B8) For the measurement only: the calling simulation thread takes [`BACKGROUND_LEVEL`] while its domain is in the
/// background (`below`) and normal priority while present, if a test set a level. Windows only.
#[cfg(test)]
pub fn test_background_priority(below: bool) {
    let level = BACKGROUND_LEVEL.load(std::sync::atomic::Ordering::Relaxed);
    if level == i32::MIN {
        return;
    }
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn GetCurrentThread() -> *mut core::ffi::c_void;
            fn SetThreadPriority(thread: *mut core::ffi::c_void, priority: i32) -> i32;
        }
        /// `THREAD_PRIORITY_NORMAL`.
        const NORMAL: i32 = 0;
        // SAFETY: the pseudo-handle of the calling thread, which needs no closing; the call only sets its priority.
        unsafe { SetThreadPriority(GetCurrentThread(), if below { level } else { NORMAL }) };
    }
    #[cfg(not(windows))]
    let _ = below;
}

/// `replica`, measuring into this process's replay-cost probe if one is armed.
pub fn probed<W: WorldModel>(replica: ReplicaImpl<W>) -> ReplicaImpl<W> {
    match cost_probe() {
        Some(p) => replica.with_cost_probe(p),
        None => replica,
    }
}

/// Where the `i`-th admitted member's hands start, before its first hand input moves them: at chest height over the
/// pit's near edge, 0.6 m apart along it. In VR the display draws the local hands at the headset's late-latched
/// poses wherever this is.
pub(crate) fn hand_spawn(i: usize) -> Pos {
    Pos::ORIGIN.checked_add(Offset([0.6 * i as f64, 1.2, 1.5])).unwrap_or(Pos::ORIGIN)
}

/// M1's ball pit (@world-model's disposable genesis preset), its floor's top at the origin, with `me` admitted at frame 0
/// as its admin, so the world holds `me`'s two hands (world-model.md 8). The replica marks `me`'s hands, and what they
/// hold, as the local player's in the frame view (`ReplicaConfig::local`, S5), so the display draws them from tracking.
///
/// `seed` places the balls. The rate is the world's own setting (app.md 4, step 1): the frame clock must run at it, and
/// a clock at another rate is refused rather than the world's setting overridden.
pub fn open_ball_pit(
    seed: u64,
    me: MemberKey,
    rate: SimRate,
    clock: Arc<dyn FrameClock>,
    runner: Box<dyn ScriptRunner>,
) -> Result<Box<dyn Replica>, String> {
    ball_pit(preset::ball_pit(seed, BlobStore::default(), Pos::ORIGIN), &[me], me, rate, clock, runner)
}

/// A ball pit `world` with every one of `members` admitted at frame 0 as an admin, in key order so that every machine
/// builds the same state (pe-agree M1's membership is fixed at the line's start), and `me`'s hands marked as the
/// local player's.
pub(crate) fn ball_pit(
    world: World,
    members: &[MemberKey],
    me: MemberKey,
    rate: SimRate,
    clock: Arc<dyn FrameClock>,
    runner: Box<dyn ScriptRunner>,
) -> Result<Box<dyn Replica>, String> {
    Ok(Box::new(ball_pit_replica(world, members, me, rate, clock, runner)?))
}

/// [`ball_pit`]'s replica, unboxed: a test reaches pe-replica's test-only damage through it. Over this process's armed
/// fault, if any ([`crate::fault::armed`]).
pub(crate) fn ball_pit_replica(
    world: World,
    members: &[MemberKey],
    me: MemberKey,
    rate: SimRate,
    clock: Arc<dyn FrameClock>,
    runner: Box<dyn ScriptRunner>,
) -> Result<ReplicaImpl<FaultWorld>, String> {
    ball_pit_replica_with(world, members, me, rate, clock, runner, crate::fault::armed())
}

/// [`ball_pit_replica`] with `fault` injected, whatever this process armed: a test gives one member a fault.
pub(crate) fn ball_pit_replica_with(
    world: World,
    members: &[MemberKey],
    me: MemberKey,
    rate: SimRate,
    clock: Arc<dyn FrameClock>,
    runner: Box<dyn ScriptRunner>,
    fault: Option<Arc<Fault>>,
) -> Result<ReplicaImpl<FaultWorld>, String> {
    ball_pit_replica_over(world, members, me, rate, clock, runner, |w| FaultWorld::new(w, fault))
}

/// [`ball_pit_replica`] with its replica configuration changed by `tune` before the replica is made: the E1 harness's
/// knobs (physics workers, keyframe policy, `reuse_live`; crate::resolve_cost). No fault and no process probe.
/// Unlike every session's replica it runs without re-runs ([`with_reruns`]): E1 measures inline rollback and replay,
/// and no late entry below its floor arrives in it, so its numbers are the inline path's, not a re-run job's.
#[cfg(test)]
pub(crate) fn ball_pit_replica_tuned(
    mut world: World,
    members: &[MemberKey],
    me: MemberKey,
    rate: SimRate,
    clock: Arc<dyn FrameClock>,
    runner: Box<dyn ScriptRunner>,
    tune: impl FnOnce(&mut pe_replica::ReplicaConfig),
) -> Result<ReplicaImpl<FaultWorld>, String> {
    let mut sorted = members.to_vec();
    sorted.sort();
    sorted.dedup();
    for (i, m) in sorted.iter().enumerate() {
        world
            .admit(preset::m1_line(), *m, perm::ADMIN | perm::EDITOR | perm::AGENT, Frame(0), hand_spawn(i))
            .map_err(|e| format!("admitting member {i}: {e:?}"))?;
    }
    let mut config = crate::genesis::replica_config(&crate::genesis::settings(), rate, clock);
    config.local = Some(me);
    tune(&mut config);
    let replica = ReplicaImpl::new(FaultWorld::new(PeWorld::new(world, DomainId(0)), None), config)
        .map_err(|e| format!("{e:?}"))?;
    Ok(replica.with_runner(runner))
}

/// [`ball_pit_replica_with`] over the model `wrap` makes of the world: a test slows one replica
/// ([`FaultWorld::with_slow`]).
pub(crate) fn ball_pit_replica_over(
    world: World,
    members: &[MemberKey],
    me: MemberKey,
    rate: SimRate,
    clock: Arc<dyn FrameClock>,
    runner: Box<dyn ScriptRunner>,
    wrap: impl FnOnce(PeWorld) -> FaultWorld,
) -> Result<ReplicaImpl<FaultWorld>, String> {
    Ok(probed(with_reruns(ball_pit_bare(world, members, me, rate, clock, runner, wrap)?)))
}

/// [`ball_pit_replica`] with each re-run job on a thread of its own, as a build runs it ([`threaded`]), where pe-app's
/// unit rows otherwise keep it on the simulation thread ([`with_reruns`]): the paced threaded row in `sim::tests`.
#[cfg(test)]
pub(crate) fn ball_pit_threaded(
    world: World,
    members: &[MemberKey],
    me: MemberKey,
    rate: SimRate,
    clock: Arc<dyn FrameClock>,
    runner: Box<dyn ScriptRunner>,
) -> Result<ReplicaImpl<FaultWorld>, String> {
    ball_pit_reruns(world, members, me, rate, clock, runner, threaded)
}

/// [`ball_pit_replica`] with its re-runs wired by `reruns` ([`threaded`] or [`on_sim_thread`]): a row whose members
/// run on threads of their own, or in lockstep, as it says.
#[cfg(test)]
pub(crate) fn ball_pit_reruns(
    world: World,
    members: &[MemberKey],
    me: MemberKey,
    rate: SimRate,
    clock: Arc<dyn FrameClock>,
    runner: Box<dyn ScriptRunner>,
    reruns: fn(ReplicaImpl<FaultWorld>) -> ReplicaImpl<FaultWorld>,
) -> Result<ReplicaImpl<FaultWorld>, String> {
    ball_pit_wrapped((world, |w| FaultWorld::new(w, None)), members, me, rate, clock, runner, reruns)
}

/// [`ball_pit_reruns`] with its world wrapped by this, which may spoil it.
#[cfg(test)]
pub(crate) fn ball_pit_wrapped(
    (world, wrap): (World, impl FnOnce(PeWorld) -> FaultWorld),
    members: &[MemberKey],
    me: MemberKey,
    rate: SimRate,
    clock: Arc<dyn FrameClock>,
    runner: Box<dyn ScriptRunner>,
    reruns: fn(ReplicaImpl<FaultWorld>) -> ReplicaImpl<FaultWorld>,
) -> Result<ReplicaImpl<FaultWorld>, String> {
    Ok(probed(reruns(ball_pit_bare(world, members, me, rate, clock, runner, wrap)?)))
}

/// [`ball_pit_replica_over`] before its re-runs are wired.
fn ball_pit_bare(
    mut world: World,
    members: &[MemberKey],
    me: MemberKey,
    rate: SimRate,
    clock: Arc<dyn FrameClock>,
    runner: Box<dyn ScriptRunner>,
    wrap: impl FnOnce(PeWorld) -> FaultWorld,
) -> Result<ReplicaImpl<FaultWorld>, String> {
    if world.rate() != rate {
        return Err(format!("the ball pit runs at {:?}, the frame clock at {rate:?}", world.rate()));
    }
    let mut sorted = members.to_vec();
    sorted.sort();
    sorted.dedup();
    if !sorted.contains(&me) {
        return Err("the local member is not one of the world's members".into());
    }
    for (i, m) in sorted.iter().enumerate() {
        world
            .admit(preset::m1_line(), *m, perm::ADMIN | perm::EDITOR | perm::AGENT, Frame(0), hand_spawn(i))
            .map_err(|e| format!("admitting member {i}: {e:?}"))?;
    }
    let mut config = crate::genesis::replica_config(&crate::genesis::settings(), rate, clock);
    config.local = Some(me);
    let replica = ReplicaImpl::new(wrap(PeWorld::new(world, DomainId(0))), config).map_err(|e| format!("{e:?}"))?;
    Ok(replica.with_runner(runner))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A player's game doesn't write down what the physics read, unless asked for; its times stay on for the end line.
    #[test]
    fn a_player_s_game_measures_the_replays_times_alone() {
        let times_only = |setting| cost_probe_for(setting).map(|p| p.lock().unwrap().times_only);
        assert_eq!([None, Some("1"), Some("")].map(times_only), [Some(true); 3]);
        assert_eq!([Some("all"), Some(" all ")].map(times_only), [Some(false); 2]);
        assert_eq!(times_only(Some("0")), None);
    }

    /// A job beside the game has the same priority on Windows as the game's own threads: below them it gets no turn on a full machine, and what waits for it
    /// waits for good (a newcomer's first re-run, and with it all settling). Red with `SetThreadPriority(.., -1)` in [`step_back`], as it was.
    #[cfg(windows)]
    #[test]
    fn a_job_beside_the_game_gets_its_turn_on_a_full_machine() {
        unsafe extern "system" {
            fn GetCurrentThread() -> *mut core::ffi::c_void;
            fn GetThreadPriority(thread: *mut core::ffi::c_void) -> i32;
        }
        // SAFETY: the pseudo-handle of the calling thread, which needs no closing; the call only reads its priority.
        let mine = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let game = std::thread::spawn(mine).join().expect("read");
        let job = std::thread::spawn(move || {
            step_back();
            mine()
        });
        assert!(job.join().expect("read") >= game);
    }
}
