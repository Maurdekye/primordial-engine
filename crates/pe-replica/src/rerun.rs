//! The re-run of a late entry (v0.1.3 part (1), P3; the approved design note's 3.1, `reports/v013-late-rerun-design.md`,
//! with its erratum: a state at frame k holds the entries stepped below k).
//!
//! A [`RerunJob`] owns an off-loop copy ([`OffLoop`]) started from a kept state at or below the late entry's stamp. It
//! steps every entry the live thread feeds it, frame by frame, towards the present, and takes my root for each wanted
//! cut whose set's vector equals the copy's at the cut's frame (engine-architect and fable: the vector decides which
//! line roots a cut; a cut whose set lacks the late entry is the live line's). It is a plain struct whose
//! [`RerunJob::step`] a background thread or a test drives, so its tests don't depend on thread timing (@fable-reviewer).
//!
//! - **Fed frames** replace that frame's set. One for a frame the copy has already stepped restarts the copy from its
//!   own newest kept state at or below it, at once (running on would be wasted), or, with none, answers
//!   [`Fed::Missed`] for the live thread to start a new job.
//! - **Its own kept states:** at each `every` frames it passes, the copy keeps its world save, physics image and
//!   vector, the bases of those restarts (the note's 3.4; fable's point 3) and, handed over with the swap, of later
//!   re-runs: every one of the last few seconds, and fewer the further back ([`thin_states`]).
//! - **The hold** ([`RerunJob::set_hold`]): it never steps past the horizon while a backlog may still arrive below it
//!   (fable's point 4), so it trails the stream rather than overtaking it.
//! - **Parked:** having stepped every fed frame up to the present the live thread last gave, it waits there for the
//!   swap (P4).

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use pe_physics::Keyframe;
use pe_seams::{CutRef, Frame, Hash, SignedEntry};

use crate::offloop::{OffLoop, OffLoopError};
use crate::replica::notes::Close;
use crate::ring::Policy;
use crate::vector::Vector;
use crate::world::{WorldModel, apply_order};

/// How many cut-grid frames the job remembers having passed (vector and root), for a wanted cut that arrives after
/// the copy passed its frame. Older ones are answered `Pending` (counted unmatched).
pub const PASSED_KEPT: usize = 4096;

/// And the newest signature frames whose parts it keeps, as many as the live line has records of.
const PARTS_KEPT: usize = crate::replica::SIG_HEADS_KEPT;

/// The most bytes of moving bodies that the states of a re-run hold beyond its newest ones ([`thin_states`]).
const OLDER_BYTES: usize = 64 << 20;

/// Which of the states kept every `every` frames stay, seen from `at`: every one of the last `window` such steps, and
/// further back two for each doubling of the distance, as the ring keeps its keyframes ([`Policy::keeps`]). So a change that comes
/// late is re-run from at most about one and a half times as far back as it lies, however long ago the last settled frame is.
/// With the newest ones and nothing else, every change older than those went back to the settled frame, and while nothing
/// settled each re-run was longer than the last.
///
/// `pins` stay however old. Past [`OLDER_BYTES`] the oldest of the others beyond the window go.
pub(crate) fn thin_states<S>(
    states: &mut BTreeMap<Frame, S>,
    at: Frame,
    every: u64,
    window: usize,
    pins: [Option<Frame>; 2],
    image: impl Fn(&S) -> &Keyframe,
) {
    let policy = Policy { spacing: every.saturating_mul(2), dense: (window as u64).div_ceil(2) };
    let pinned = |k: Frame| pins.contains(&Some(k));
    states.retain(|&k, _| pinned(k) || policy.keeps(k, at));
    let young = Frame(at.0.saturating_sub(policy.spacing.saturating_mul(policy.dense)));
    let mut held: usize = states.range(..young).map(|(_, s)| image(s).awake_bytes()).sum();
    while held > OLDER_BYTES {
        let Some(k) = states.range(..young).map(|(&k, _)| k).find(|&k| !pinned(k)) else { break };
        held -= states.remove(&k).map_or(0, |s| image(&s).awake_bytes());
    }
}

/// What a fed frame did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fed {
    /// Held for the copy to step: at or above its frame.
    Queued,
    /// For a frame the copy had stepped: it restarted from its own kept state at this frame.
    Restarted(Frame),
    /// For a frame the copy had stepped, with no kept state of its own at or below it: the live thread starts a new
    /// job from a base of its own.
    Missed(Frame),
}

/// Where the job is after a [`RerunJob::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    /// The frame the copy steps next.
    pub frame: Frame,
    /// Frames stepped in this call.
    pub stepped: u64,
    /// At the present the live thread last gave, with every fed frame stepped: waiting for the swap (P4).
    pub parked: bool,
}

/// A re-run job behind a face with no world-model type, so a replica over any world model can hold one; only a
/// replica whose world model is `Clone` starts one ([`crate::ReplicaImpl::with_reruns`]).
pub trait Job: Send {
    fn feed(&mut self, frame: Frame, set: Vec<SignedEntry>, present: Frame) -> Result<Fed, OffLoopError>;
    fn set_present(&mut self, present: Frame);
    fn set_hold(&mut self, hold: Option<Frame>);
    fn want(&mut self, cut: CutRef, set: Vector);
    fn take_roots(&mut self) -> Vec<(CutRef, Hash)>;
    fn step(&mut self, budget: u64) -> Result<Report, OffLoopError>;
    fn frame(&self) -> Frame;
    fn vector(&self) -> Vector;
    /// The root of the latest cut frame the copy reached, with that frame.
    fn root(&self) -> Option<(Frame, Hash)>;
    /// Unmatched wanted cuts, restarts from its own states, frames stepped.
    fn counts(&self) -> (u64, u64, u64);
    /// A fed frame answered [`Fed::Missed`] since the last call (a threaded job answers later than its feed).
    fn take_missed(&mut self) -> Option<Frame> {
        None
    }
    /// The job's dry run's report, once decided (L4 piece 3; [`crate::l4dry`]).
    fn take_dry(&mut self) -> Option<crate::l4dry::DryReport> {
        None
    }
    /// A masked job's report, once its chase ended (handed over at P0, or went whole) (L4 piece 4).
    fn take_masked(&mut self) -> Option<MaskReport> {
        None
    }
    /// Its costs so far (L4's default-on piece 4); zero, the default, for a job that doesn't time itself.
    fn cost(&self) -> JobCost {
        JobCost::default()
    }
    /// Park at the first cut-grid frame within `within` frames of the present and hand over a [`Swap`] (P4); `None`,
    /// never (P3's job, which runs to the present).
    fn set_swap_within(&mut self, within: Option<u64>);
    /// The live floor: a swap below it is stale, so the job parks only at or above it.
    fn set_swap_floor(&mut self, floor: Frame);
    /// The swap, once parked at its frame: a [`Swap`] of the world model's saved type.
    fn take_swap(&mut self) -> Option<Box<dyn std::any::Any + Send>>;
    /// The live line went back to `k`, at or above the copy's frame, so what it was fed at or past `k` may be stale (a
    /// change there withheld since): forget those sets and keep the present at or below `k`, so the copy steps none of
    /// them, nor parks a swap past `k`, until they are fed again. False if this job can't (its copy already past `k`,
    /// or a threaded job, whose thread may have stepped them already): the replica queues the follow-up from `k`
    /// instead (@neon-reviewer's High on 96068a5e2).
    fn rewind_feed(&mut self, _k: Frame) -> bool {
        false
    }
    /// The frame of the swap parked and not taken yet, if one is (A1: the replica takes it only once the live line has
    /// reached it). `None` from a job that can't say: the replica then only waits, uncounted.
    fn parked_swap(&self) -> Option<Frame> {
        None
    }
    /// The swap, if one is parked at or below `max` (the live frame); one parked above it stays parked (A1). A threaded
    /// job reads the parked frame and takes the swap under one outbox lock, so a swap its thread publishes above the
    /// live line after the replica's frame check is never taken there (it was `Stale`, and the job restarted from the
    /// lowest late entry). This default reads [`Job::parked_swap`], then takes, in two calls: a job whose swap is
    /// published from another thread must override it to check and take at once, and a wrapper must forward it.
    fn take_swap_at_or_below(&mut self, max: Frame) -> Option<Box<dyn std::any::Any + Send>> {
        if self.parked_swap().is_some_and(|t| t > max) {
            return None;
        }
        self.take_swap()
    }
    /// B1: keep the newest of its own states at or below `pin` whatever the window, so the swap hands it over as the
    /// next follow-up's base; `None` pins nothing. Ignored by a job that can't.
    fn pin(&mut self, _pin: Option<Frame>) {}
    /// Frees `left`, the world a swap replaced or one that wasn't installed, where the job ran: freeing goes over all of
    /// it. The job is dropped next. Freed here by a job with no thread.
    fn bury(&mut self, left: Box<dyn std::any::Any + Send>) {
        drop(left);
    }
}

/// What builds a job, gathered on the live thread and run where the job steps ([`ThreadedJob`]): the copy's build is
/// O(world), so it runs off the loop too.
pub type Seed = Box<dyn FnOnce(Option<Arc<AtomicBool>>) -> Option<Box<dyn Job>> + Send>;

/// What the live thread sends a [`ThreadedJob`]'s thread.
#[derive(Default)]
struct Inbox {
    feeds: Vec<(Frame, Vec<SignedEntry>, Frame)>,
    wants: Vec<(CutRef, Vector)>,
    present: Option<Frame>,
    hold: Option<Option<Frame>>,
    swap_within: Option<Option<u64>>,
    swap_floor: Option<Frame>,
    pin: Option<Option<Frame>>,
}

/// What a [`ThreadedJob`]'s thread publishes after each frame it steps.
#[derive(Default)]
struct Outbox {
    frame: Frame,
    parked: bool,
    vector: Vector,
    root: Option<(Frame, Hash)>,
    counts: (u64, u64, u64),
    roots: Vec<(CutRef, Hash)>,
    missed: Option<Frame>,
    failed: bool,
    swap: Option<Box<dyn std::any::Any + Send>>,
    dry: Option<crate::l4dry::DryReport>,
    masked: Option<MaskReport>,
    cost: JobCost,
}

#[derive(Default)]
struct Shared {
    inbox: std::sync::Mutex<Inbox>,
    outbox: std::sync::Mutex<Outbox>,
    /// Set when the job is dropped: the thread stops, and a copy waiting for a script module stops waiting.
    stop: Arc<AtomicBool>,
    /// What the thread frees once it stops ([`Job::bury`]).
    left: std::sync::Mutex<Vec<Box<dyn std::any::Any + Send>>>,
}

impl Shared {
    /// At the thread's end: what it was given to free, and a swap nobody took.
    fn free(&self) {
        let left = std::mem::take(&mut *self.left.lock().unwrap_or_else(|e| e.into_inner()));
        let swap = self.outbox.lock().unwrap_or_else(|e| e.into_inner()).swap.take();
        drop((left, swap));
    }
}

/// A job on a thread of its own (P3): it builds its copy from the seed there, then steps one frame at a time, taking
/// what the live thread sent between frames and publishing where it is after each. The live thread never waits on a
/// step: it only queues and reads, under locks held for a copy at most. `on_start` runs first on the new thread (the
/// app lowers its priority there, so the live frame wins when cores are short; pe-replica itself has no OS code).
/// Dropping it stops the thread; with a [`Reaper`] it doesn't wait for it (the thread ends its step, frees the copy and
/// exits by itself, 8 ms for a 180 s history's copy), else it joins it.
pub struct ThreadedJob {
    shared: Arc<Shared>,
    handle: Option<std::thread::JoinHandle<()>>,
    /// When it was spawned (its [`JobCost::wall_ns`]).
    spawned: std::time::Instant,
    reaper: Option<Reaper>,
}

/// A duration in whole nanoseconds, saturating.
fn nanos(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// The most dropped jobs whose threads may still be freeing their copies at once ([`Reaper`]).
pub const MAX_DETACHED: usize = 2;

/// (M2 A4, @engine-architect's (c)) The threads of dropped [`ThreadedJob`]s, still ending their step and freeing their
/// copies. A drop hands its thread here instead of joining it, so neither lands on the live thread; but each holds a
/// full copy until it exits, so at most [`MAX_DETACHED`] are outstanding: a drop that would make one more joins the
/// oldest first, as a drop did before. [`Reaper::join_all`] ends them all (the replica's teardown), so no job thread
/// outlives its session. Without a reaper a drop joins, as before.
#[derive(Clone, Default)]
pub struct Reaper(Arc<std::sync::Mutex<VecDeque<std::thread::JoinHandle<()>>>>);

impl Reaper {
    fn threads(&self) -> std::sync::MutexGuard<'_, VecDeque<std::thread::JoinHandle<()>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes a dropped job's thread: those that have exited go, and the oldest are joined until there is room.
    pub(crate) fn adopt(&self, handle: std::thread::JoinHandle<()>) {
        let mut threads = self.threads();
        threads.retain(|h| !h.is_finished());
        while threads.len() >= MAX_DETACHED {
            if let Some(oldest) = threads.pop_front() {
                let _ = oldest.join();
            }
        }
        threads.push_back(handle);
    }

    /// The dropped jobs' threads still running.
    pub fn outstanding(&self) -> usize {
        let mut threads = self.threads();
        threads.retain(|h| !h.is_finished());
        threads.len()
    }

    /// The threads handed over and not joined yet, ended or not.
    pub fn held(&self) -> usize {
        self.threads().len()
    }

    /// Joins every dropped job's thread.
    pub fn join_all(&self) {
        let threads = std::mem::take(&mut *self.threads());
        for h in threads {
            let _ = h.join();
        }
    }
}

impl ThreadedJob {
    /// `stack`: the native stack the copy's script runner needs, if any (P4b).
    pub fn spawn(
        seed: Seed,
        base: Frame,
        on_start: Option<fn()>,
        stack: Option<usize>,
    ) -> std::io::Result<ThreadedJob> {
        let spawned = std::time::Instant::now();
        let shared = Arc::new(Shared::default());
        shared.outbox.lock().unwrap_or_else(|e| e.into_inner()).frame = base;
        let worker = shared.clone();
        let mut builder = std::thread::Builder::new().name("pe-rerun".into());
        if let Some(bytes) = stack {
            builder = builder.stack_size(bytes);
        }
        let handle = builder.spawn(move || {
            if let Some(f) = on_start {
                f();
            }
            match seed(Some(worker.stop.clone())) {
                Some(job) => run(job, &worker),
                None => worker.outbox.lock().unwrap_or_else(|e| e.into_inner()).failed = true,
            }
            worker.free();
        })?;
        Ok(ThreadedJob { shared, handle: Some(handle), spawned, reaper: None })
    }

    /// Its drop hands its thread to `reaper` instead of joining it.
    pub fn with_reaper(mut self, reaper: Reaper) -> Self {
        self.reaper = Some(reaper);
        self
    }

    fn inbox(&self) -> std::sync::MutexGuard<'_, Inbox> {
        self.shared.inbox.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn outbox(&self) -> std::sync::MutexGuard<'_, Outbox> {
        self.shared.outbox.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The job's thread: between frames, take what the live thread sent; step one frame; publish.
fn run(mut job: Box<dyn Job>, shared: &Shared) {
    use std::sync::atomic::Ordering;
    while !shared.stop.load(Ordering::Acquire) {
        let inbox = std::mem::take(&mut *shared.inbox.lock().unwrap_or_else(|e| e.into_inner()));
        let mut missed = None;
        let mut failed = false;
        for (f, set, present) in inbox.feeds {
            match job.feed(f, set, present) {
                Ok(Fed::Missed(g)) => missed = Some(missed.map_or(g, |m: Frame| m.min(g))),
                Ok(_) => {}
                Err(_) => failed = true,
            }
        }
        for (cut, set) in inbox.wants {
            job.want(cut, set);
        }
        if let Some(p) = inbox.present {
            job.set_present(p);
        }
        if let Some(h) = inbox.hold {
            job.set_hold(h);
        }
        if let Some(w) = inbox.swap_within {
            job.set_swap_within(w);
        }
        if let Some(f) = inbox.swap_floor {
            job.set_swap_floor(f);
        }
        if let Some(p) = inbox.pin {
            job.pin(p);
        }
        let report = job.step(1);
        failed |= report.is_err();
        {
            let mut out = shared.outbox.lock().unwrap_or_else(|e| e.into_inner());
            out.frame = job.frame();
            out.parked = report.as_ref().is_ok_and(|r| r.parked);
            // The whole vector only once parked, where the live thread reads it (@engine-architect's L2).
            if out.parked {
                out.vector = job.vector();
            }
            out.root = job.root();
            out.counts = job.counts();
            out.roots.extend(job.take_roots());
            if let Some(s) = job.take_swap() {
                out.swap = Some(s);
            }
            if let Some(d) = job.take_dry() {
                out.dry = Some(d);
            }
            if let Some(m) = job.take_masked() {
                out.masked = Some(m);
            }
            out.cost = job.cost();
            if let Some(g) = missed {
                out.missed = Some(out.missed.map_or(g, |m| m.min(g)));
            }
            out.failed |= failed;
            if out.failed {
                return;
            }
        }
        if report.is_ok_and(|r| r.stepped == 0) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

impl Drop for ThreadedJob {
    /// Stops the thread. With a [`Reaper`] the thread goes to it, within its bound, instead of being joined here:
    /// nothing reads the job after the stop (row 5's 180 s swap tick spent 9.5 ms joining it). Without one, joins it.
    fn drop(&mut self) {
        self.shared.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(h) = self.handle.take() {
            match &self.reaper {
                Some(reaper) => reaper.adopt(h),
                None => {
                    let _ = h.join();
                }
            }
        }
    }
}

impl Job for ThreadedJob {
    fn feed(&mut self, frame: Frame, set: Vec<SignedEntry>, present: Frame) -> Result<Fed, OffLoopError> {
        self.inbox().feeds.push((frame, set, present));
        Ok(Fed::Queued)
    }
    fn set_present(&mut self, present: Frame) {
        self.inbox().present = Some(present);
    }
    fn set_hold(&mut self, hold: Option<Frame>) {
        self.inbox().hold = Some(hold);
    }
    fn want(&mut self, cut: CutRef, set: Vector) {
        self.inbox().wants.push((cut, set));
    }
    fn take_roots(&mut self) -> Vec<(CutRef, Hash)> {
        std::mem::take(&mut self.outbox().roots)
    }
    /// The thread steps; this only reads where it is.
    fn step(&mut self, _budget: u64) -> Result<Report, OffLoopError> {
        let out = self.outbox();
        if out.failed {
            return Err(OffLoopError::NotStepped(out.frame));
        }
        Ok(Report { frame: out.frame, stepped: 0, parked: out.parked })
    }
    fn frame(&self) -> Frame {
        self.outbox().frame
    }
    fn vector(&self) -> Vector {
        self.outbox().vector.clone()
    }
    fn root(&self) -> Option<(Frame, Hash)> {
        self.outbox().root
    }
    fn counts(&self) -> (u64, u64, u64) {
        self.outbox().counts
    }
    fn take_missed(&mut self) -> Option<Frame> {
        self.outbox().missed.take()
    }
    fn take_dry(&mut self) -> Option<crate::l4dry::DryReport> {
        self.outbox().dry.take()
    }
    fn take_masked(&mut self) -> Option<MaskReport> {
        self.outbox().masked.take()
    }
    /// The thread's last published costs, its wall time to now.
    fn cost(&self) -> JobCost {
        JobCost { wall_ns: nanos(self.spawned.elapsed()), ..self.outbox().cost }
    }
    fn set_swap_within(&mut self, within: Option<u64>) {
        self.inbox().swap_within = Some(within);
    }
    fn set_swap_floor(&mut self, floor: Frame) {
        self.inbox().swap_floor = Some(floor);
    }
    fn take_swap(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        self.outbox().swap.take()
    }
    fn parked_swap(&self) -> Option<Frame> {
        let out = self.outbox();
        out.swap.is_some().then_some(out.frame)
    }
    fn take_swap_at_or_below(&mut self, max: Frame) -> Option<Box<dyn std::any::Any + Send>> {
        // One lock: the thread publishes a swap with its frame under it.
        let mut out = self.outbox();
        if out.frame > max {
            return None;
        }
        out.swap.take()
    }
    fn pin(&mut self, pin: Option<Frame>) {
        self.inbox().pin = Some(pin);
    }
    fn bury(&mut self, left: Box<dyn std::any::Any + Send>) {
        self.shared.left.lock().unwrap_or_else(|e| e.into_inner()).push(left);
    }
}

impl<W: WorldModel + Clone + 'static> Job for RerunJob<W>
where
    W::Saved: 'static,
{
    fn feed(&mut self, frame: Frame, set: Vec<SignedEntry>, present: Frame) -> Result<Fed, OffLoopError> {
        RerunJob::feed(self, frame, set, present)
    }
    fn set_present(&mut self, present: Frame) {
        RerunJob::set_present(self, present)
    }
    fn set_hold(&mut self, hold: Option<Frame>) {
        RerunJob::set_hold(self, hold)
    }
    fn want(&mut self, cut: CutRef, set: Vector) {
        RerunJob::want(self, cut, set)
    }
    fn take_roots(&mut self) -> Vec<(CutRef, Hash)> {
        RerunJob::take_roots(self)
    }
    fn step(&mut self, budget: u64) -> Result<Report, OffLoopError> {
        RerunJob::step(self, budget)
    }
    fn frame(&self) -> Frame {
        RerunJob::frame(self)
    }
    fn vector(&self) -> Vector {
        RerunJob::vector(self).clone()
    }
    fn root(&self) -> Option<(Frame, Hash)> {
        self.copy.root()
    }
    fn counts(&self) -> (u64, u64, u64) {
        (self.unmatched, self.restarts, self.frames)
    }
    fn set_swap_within(&mut self, within: Option<u64>) {
        self.swap_within = within;
    }
    fn set_swap_floor(&mut self, floor: Frame) {
        RerunJob::set_swap_floor(self, floor)
    }
    fn take_swap(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        RerunJob::take_swap(self).map(|s| Box::new(s) as Box<dyn std::any::Any + Send>)
    }
    fn rewind_feed(&mut self, k: Frame) -> bool {
        RerunJob::rewind_feed(self, k)
    }
    fn parked_swap(&self) -> Option<Frame> {
        self.swap.as_ref().map(|s| s.frame)
    }
    fn pin(&mut self, pin: Option<Frame>) {
        self.pin = pin;
    }
    fn take_dry(&mut self) -> Option<crate::l4dry::DryReport> {
        self.dry.as_mut().and_then(crate::l4dry::Dry::take)
    }
    fn cost(&self) -> JobCost {
        RerunJob::cost(self)
    }
    fn take_masked(&mut self) -> Option<MaskReport> {
        // Past a clean handover the check's whole copy still steps beside the copy, comparing physics logs (F3 (ii)):
        // the report waits for the swap or the present.
        let comparing = !self.masked
            && self.twin.is_some()
            && self.swap.is_none()
            && !self.swap_taken
            && self.copy.frame() < self.present;
        if comparing {
            return None;
        }
        self.mask_report.take()
    }
}

/// The parts of a leaf-sourced record a masked copy's `end_frame` may write differently from the replaced history
/// ([`crate::ReplicaConfig::masked_check`]'s guard, L4's default-on piece 3, @engine-architect's ruling (i)): the player
/// row's `moved` and `prev_feet` (from the parked body's K-era `Transform`) and a standing body's ground row in the
/// hand-packs table (tag 3), which lapses in the copy. A hand's local `Transform` may differ too, with its world pose
/// the whole copy's. Section 7 of @engine-architect's L4 design note is the rule of record.
pub const END_FRAME_STALE: [&str; 3] = ["Player.moved", "Player.prev_feet", "table 7 tag 3"];

/// What a masked job's chase did (L4 piece 4): handed over at P0, or went whole at a violation, and, with
/// [`crate::ReplicaConfig::masked_check`], how its roots and P0 state compared with a whole copy beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaskReport {
    pub base: Frame,
    /// The chase's end ([`crate::replica::MaskedEnd`]), or `None` for a violation before P0.
    pub end: Option<crate::replica::MaskedEnd>,
    pub violation: Option<(crate::l4mask::Violation, Frame)>,
    /// Cut roots compared with the whole copy's, and those that differed (the first one's frame). A cut re-stepped
    /// after a rewind is compared again, and counted again.
    pub compared: u64,
    pub mismatches: u64,
    pub first_mismatch: Option<Frame>,
    /// At P0: whether the copy's world root and physics hash equal the whole copy's (`None`: not compared).
    pub p0_equal: Option<bool>,
    /// Why the job didn't chase masked at all (it ran whole from the start), with masked jobs on.
    pub refused: Option<&'static str>,
    /// The first differing root's diagnostic (which part differs).
    pub first_diff: Option<String>,
    /// The seeds the state at K added, by digest and by leaf ([`crate::l4mask::k_seeds`]): 0 while every masked base
    /// is the live history's state at K, so any other count is a finding.
    pub digest_seeds: usize,
    pub leaf_seeds: usize,
    /// L4 (b), ruling E: the objects reached from K because an object-keyed table row of theirs differs there between
    /// the base and the live history ([`crate::l4mask::row_seeds`]); 0 while the base is the live history's state.
    pub row_seeds: usize,
    /// With the check on, the first frame whose physics log (crate::physlog) differs from the whole copy's, from K
    /// and on past the P0 handover (@engine-architect's F3 (ii)): while a masked copy's log may differ, the swap
    /// takes none from it.
    pub first_phys_diff: Option<Frame>,
    /// Its diagnostic: what only the copy logged there, and what only the whole copy did.
    pub first_phys_detail: Option<String>,
    /// Piece 5: each join's frame j, the frame g it rewound to, and the bodies it reached anew (0 for whole from g).
    pub joins: Vec<(Frame, Frame, usize)>,
    /// The frame the job went whole from after a join whose reach the restore wouldn't take masked.
    pub whole_from: Option<Frame>,
    /// Frames stepped again by rewinds.
    pub restepped: u64,
    /// The ring's tail keyframes the change dropped that the job was handed as rewind points
    /// ([`crate::ReplicaConfig::masked_tail_keys`]), and their bytes as the ring counts them.
    pub tail_keys: (usize, usize),
    /// Rewinds that ended the check's comparison: its whole copy kept no state at g.
    pub twin_lost: u64,
    /// Piece 7: whether the job kept the base's whole state at K (handed over with the swap), and, with the check on,
    /// whether it equals the whole copy's state at K (its physics image and vector).
    pub k_state: (bool, Option<bool>),
    /// L4's default-on piece 3, window 2 (@engine-architect's ruling (A)): the leaf-sourced records `end_frame` wrote
    /// with clean inputs ([`crate::replica::MaskedEnd::end_frame_leaf_writes`]).
    pub end_frame_leaf_writes: u64,
    /// With the check on, each of those compared with the whole copy's record right after the same `end_frame`; those
    /// that differed only as [`END_FRAME_STALE`] allows; and the first few that differed otherwise (frame, object,
    /// what differs), which is a finding.
    pub end_frame_compared: u64,
    pub end_frame_stale: u64,
    pub end_frame_differs: Vec<String>,
    /// L4's default-on piece 4: the reached and the leaf-sourced bodies when the chase started at K ((0, 0) for a job
    /// refused at its start).
    pub reach_k: (usize, usize),
    /// The probe's class of that cut: what the live replica held there at the job's start.
    pub row_missing_why: Option<String>,
}

/// One re-run job's costs (L4's default-on piece 4, @engine-architect's plan ruling): wall-clock times taken on the
/// job's own thread, which nothing reads back into the simulation. `setup_ns` is the seed's build where the job runs
/// (the masked copy's, with its mask build, or the whole copy's); `mask_start_ns` the live thread's part of a masked
/// start (`mask_start`, before the seed). Step time is split by what the copy was doing: the masked chase K..P0 (a
/// rewind's re-steps included) and the rest (a whole job, or after the handover); `rebuild_ns` is the whole copy's
/// build at a violation. `windows_ns` are piece 3's two checks over the masked frames (window 1, then window 2's save
/// and check). `wall_ns` runs from the seed's start to the moment the job's cost is read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobCost {
    pub mask_start_ns: u64,
    pub setup_ns: u64,
    pub masked_ns: u64,
    pub masked_frames: u64,
    pub whole_ns: u64,
    pub whole_frames: u64,
    pub rebuild_ns: u64,
    pub windows_ns: [u64; 2],
    pub wall_ns: u64,
}

/// A finished job's record ([`crate::ReplicaImpl::l4_job_costs`]): its base, how it ended (`swap`, `done` or `dropped`),
/// its costs, and its masked report (`None` for a job with masked jobs off).
#[derive(Clone, Debug, PartialEq)]
pub struct JobRecord {
    pub base: Frame,
    pub end: &'static str,
    pub cost: JobCost,
    pub mask: Option<MaskReport>,
}

/// What the replica's re-runs did, for test 8's report (P3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RerunCounts {
    pub started: u64,
    /// Jobs whose copy reached the present (parked; P4 swaps it in, P3 drops it).
    pub done: u64,
    /// New jobs for a change below every kept state of the running job's copy.
    pub missed: u64,
    /// Jobs that failed (a refused build or step); the change then counts the protocol fault it did before P3.
    pub failed: u64,
    /// Changes with no valid base at or below them.
    pub no_base: u64,
    /// Swaps installed (P4), and installs refused: the copy's root at T not the installed state's (C3), or a
    /// refused restore, a fault after which the late cuts go to the repair ladder; or a stale swap (the floor passed
    /// T), after which a new job starts.
    pub swaps: u64,
    pub install_failed: u64,
    /// Held-over entries (P4) given `Unknown`: their frame no longer kept by S3, or past the cap (L1).
    pub held_over_unknown: u64,
    /// Covered cuts whose folded set didn't end at their heads (P6, @engine-architect's L1): answered `Pending`, never
    /// rooted from a wrong set. Nonzero means a source broke a promise the fold leans on (a change not reported, or a
    /// cut naming an entry `entries_at` doesn't give).
    pub set_mismatch: u64,
    /// C: covered cuts whose set vector was folded on from the last covered cut's (`fold_on`) rather than from the
    /// fold's start below the floor.
    pub folded_on: u64,
    pub restarts: u64,
    pub unmatched: u64,
    pub frames: u64,
    /// Jobs whose copy didn't close its gap to the present by a fifth in 5 s (P5's check, the design note's 3.3):
    /// at most ~1.25x real time. Each keeps chasing; nonzero says a faster member's result was wanted.
    pub catchup_stalls: u64,
    /// Catch-up samples taken with the copy at its cap, within a grid step of a live frame that trails the present
    /// (the job reads no frame the live line hasn't stepped): never counted as a stall, as the copy can go no faster
    /// than the live line there. Nonzero says the live line itself trails the present.
    pub catchup_capped: u64,
    /// Each started job's base (L4 design 1.6): a swapped-in copy's state, a derived state, the first state, or a ring
    /// keyframe. (The kept final cuts' two kinds went with the cuts, F6's cut retirement.)
    pub base_swapped: u64,
    pub base_derived: u64,
    pub base_first: u64,
    pub base_ring: u64,
    /// A started job whose base `base_kind` couldn't name: never expected (a debug assertion), counted so a hole shows.
    pub base_unknown: u64,
    /// Runs of covered cuts stranded at C1 or C2 sent to rung 2 (P4's backstop, [`crate::replica::STRANDED_RUN`]):
    /// cuts whose set can't match the swap's line, with nothing running that could change that, and no covered cut
    /// rooting between them. Nonzero is a bug.
    pub stranded: u64,
    /// The fold's restarts at the tail from the tail's own state (no mark there) while a swap's T stands: the case
    /// the mark rule leaves open (@engine-architect). Nonzero is a bug.
    pub fold_fallback_after_swap: u64,
    /// The fold's restarts at a tail it had passed without a mark there.
    pub fold_tail_restarts: u64,
    /// Covered cuts stranded longer than [`crate::replica::STRANDED_ALONE_INTERVALS`] with the run still short: the
    /// backstop's known limit (a hang re-proposing the same cut), counted and never repaired. Nonzero is to
    /// look at, not proof of a bug: a view can last about 10 s on a very bad link.
    pub stranded_alone: u64,
    /// A1: swaps parked above the live frame (after a roll-back, or during a replay) that waited for the live line to
    /// reach them, and the longest such wait in live present frames (the running one included).
    pub parked_waits: u64,
    pub parked_wait_max: u64,
    /// B1: follow-ups started, the frames from their bases to the live frame at their start (what they re-step), and
    /// those that started below the newest handed-over state at or below their change, or with none (the pin missed).
    pub followups: u64,
    pub followup_frames: u64,
    pub followup_unpinned: u64,
    /// C(1): finalizes held back because a cut (below T or at or above it) was rooted by a running job's copy no swap
    /// had handed over, waiting for its swap.
    pub final_waits: u64,
    /// Covered cuts whose head on some chain is below the floor's vector there: the floor's state holds an entry the
    /// cut leaves out, so no line here roots it, and it goes to rung 2 (`Damaged`; glue item, fault 3's guard).
    pub floor_past_cut: u64,
    /// Times the live line was rolled back below a standing T, onto a key outside every replaced interval: none in
    /// normal flow, as every roll-back target is clamped at T and T's key is pinned; a backstop firing shows here.
    pub live_rebased: u64,
    /// Roll-backs refused because every key from the floor's base to the target was in a standing swap's replaced
    /// interval (each also a fault, its change kept as lost): none in normal flow (the roll-back ticket).
    pub rollback_replaced: u64,
    /// Late entries below a standing swap's T, at or above the floor, rolled back onto the last copy's own state there,
    /// T dropping to it, instead of another re-run and swap (the release swap loop).
    pub lowered: u64,
    /// The longest lowering on the live thread, in nanoseconds, and the most frames one left the live line to re-step
    /// (from its copy state's frame to where the live line had reached).
    pub lowered_ns_max: u64,
    pub lowered_frames_max: u64,
    /// Lowerings refused because the restored state's root wasn't the copy's at k; those with no copy root at k to
    /// check against; and those whose roll-back didn't land on k's key (k's key wasn't saved: an older key, or none).
    pub lowered_mismatches: u64,
    pub lowered_unchecked: u64,
    pub lowered_off_key: u64,
    /// (Rule (a) on the lowering) Lowerings not taken because their re-step was predicted to cost more than a swap here:
    /// the change re-ran instead.
    pub lowered_over_swap: u64,
    /// The re-sim frame budget's R2 (replica.md 4.4): changes at or above the floor whose re-simulation was predicted
    /// over the inline budget, sent to a job instead of an inline rollback.
    pub deferred: u64,
    /// R2: asks (votes and finalizes, each call, so a cut asked again counts again) for cuts that hold a deferred
    /// change, sent to the job's line rather than an inline re-step.
    pub deferred_cuts: u64,
    /// R2: deferred changes the live line went back to and stepped itself, as the job that was to bring them failed,
    /// found no base, or had its swap refused.
    pub deferred_put_back: u64,
    /// R2: jobs dropped because an inline roll-back brought back every deferred change they were for.
    pub deferred_dropped: u64,
    /// Started jobs dropped because the live line steps every change they were for: a lowering's ([`Self::lowered`]) or
    /// an inline roll-back's ([`Self::deferred_dropped`], which also counts a change whose job hadn't started). Nothing
    /// is lost with them. Whether a job still runs at that moment depends on the machine's speed.
    pub jobs_covered: u64,
    /// R2's preview counts (@fable-reviewer's condition, @coordinator-opus's ruling (A)): changes that stayed inline
    /// only because a late pose's preview stood (routing refuses under one), by what the live line lacked (hand poses
    /// only, or any other entry among them) and whether the routing would have sent it to a job (over: over the budget
    /// and over what a swap costs here, rule (a)) or not (within: inline anyway).
    pub kept_pose_over: u64,
    pub kept_pose_within: u64,
    pub kept_other_over: u64,
    pub kept_other_within: u64,
    /// (Rule (a)) Late changes over the inline budget kept inline because a swap costs more here.
    pub kept_by_swap_cost: u64,
    /// Roll-backs of the live line to a key above the stamp of an entry a preview had written: the entry isn't stepped
    /// again with them, so nothing the re-step runs names what the preview wrote. Masked re-stepping must add it.
    pub above_preview: u64,
    /// Resting bodies compared with the images the saved states share for them, and those that differed
    /// ([`pe_seams::ResimRouting::resting_wrong`]).
    pub resting_checked: u64,
    pub resting_wrong: u64,
    /// Entries of the kept hash trees and body rows compared, and the wrong ones ([`pe_seams::ResimRouting::leaves_wrong`]).
    pub leaves_checked: u64,
    pub leaves_wrong: u64,
    /// [`crate::world::WorldModel::check_kept`]'s counts ([`pe_seams::ResimRouting::kept_wrong`]).
    pub kept_checked: u64,
    pub kept_wrong: u64,
    /// R2's known limit: frames re-stepped inline by rollbacks for changes below a standing swap's T, which roll the
    /// live line back to T (P3's path, not routed).
    pub below_swap_frames: u64,
    /// (b): swaps that replaced the live history from the first frame their copy stepped differently, and swaps refused
    /// because the copy's ids had a gap there (each also counts in `install_failed`).
    pub copy_lines: u64,
    pub swap_stepped_gap: u64,
    /// Swaps whose handed physics world was built anew from its transfer and compared ([`crate::ReplicaConfig::check_handed`]).
    pub handed_checked: u64,
    /// Changes reported below my last import that the source couldn't show me (neither `entries_at`,
    /// `entries_spilled` nor `entries_held`, S2 v1.28): a refresh missed, counted as a protocol fault too. Nonzero is
    /// a bug to report (the joiner refresh item).
    pub refresh_misses: u64,
    /// Of `no_base`: changes whose valid bases the source could no longer feed (its time cap moved past their frames
    /// since the fold marked them), so no job was started to fail at its first feed (the held-over item, fix (B)).
    pub base_gone: u64,
    /// Jobs whose feed met a frame the source no longer keeps, in memory or on disk, though it fed the job's base when
    /// it started (the held-over item, (B2)): its time cap passed the feed while the job ran, as pe-agree's budgeted
    /// trim does a few ticks after a long backlog goes final. The same cause as `base_gone`, met later: the job is
    /// dropped as a failed one is, its change counted as a protocol fault, but it is not counted in `failed`, so
    /// `started` = `done` + `failed` + `missed` + `feed_gone` + `jobs_covered` + `history_cancelled` + the
    /// jobs otherwise cancelled or still running.
    pub feed_gone: u64,
    /// Re-bases below a standing T that kept the swap's line ((ii)): a cut below T, made before the late entries came,
    /// going final after the swap.
    pub kept_rebases: u64,
    /// Kept re-bases' spans given the swap's records back ((A) on the held-over item): a cut holding what the lacking
    /// cut left out went final on the swap's line, below T from the copy's root (C2) or at or above it from T's held
    /// state (C1).
    pub kept_restores: u64,
    /// Cuts that went final from the swap's line (below T or at or above it) holding held-over entries no job had
    /// started for ((A)): each one a second job no longer re-ran. Counted once per final cut.
    pub held_in_swap: u64,
    /// (M2 A4) History fetches' jobs ([`crate::ReplicaImpl::rerun_from_signed`]): started, swapped in, ended because
    /// the image's root wasn't the signed one (the donor's), and ended otherwise (a failure, a dropped feed, a stale or
    /// refused swap, an import's cancel). `cancel_history` counts none of them, only `history_cancelled`.
    pub history_started: u64,
    /// History jobs successfully wrapped in a threaded job, excluding ordinary re-runs and inline fetches.
    pub history_threaded: u64,
    pub history_swaps: u64,
    pub history_mismatches: u64,
    /// Of those, the ones patched onto a state of mine ([`pe_seams::Replica::rerun_onto_own`]).
    pub history_onto_own_refused: u64,
    pub history_failed: u64,
    /// Running jobs a history job dropped at its start (a re-run job or an earlier history job), never done.
    pub history_superseded: u64,
    /// History jobs the driver cancelled ([`Replica::cancel_history`](pe_seams::Replica::cancel_history)) while they
    /// ran: agreement couldn't re-base onto the image.
    pub history_cancelled: u64,
    /// (M2 A4) Change records history swaps noted for the views: only from where this member's views began (its
    /// import), never the whole history the copy re-stepped (@engine-architect's bound).
    pub history_noted: u64,
    /// (M2 A4) Records a history swap didn't note because they were unchanged: the same entry, frame and outcome the
    /// views were already told (@engine-architect's (b)). `history_noted` counts only the changed ones.
    pub history_unchanged: u64,
    /// (M2 A4) Records a history job's copy handed its swap below `notes_from`: none, as the copy drops them on its
    /// thread (@engine-architect's (a)).
    pub history_handed_below: u64,
    /// (M2 A4, @engine-architect's option (a)) Records of a history swap compared one by one (as they drain, since the
    /// spread notes): only those at frames whose digest differed from what the views were told there. The rest move
    /// unread, so the install's work follows what the swap changes, not the span it re-stepped.
    pub history_walked: u64,
    /// (M2 A4) The same four for every swap, a history job's or not: records noted for the views, unchanged ones not
    /// noted, records walked one by one, and records the copy handed below `notes_from` (@engine-architect's rows on
    /// the install's cost count these rather than time it).
    pub swap_noted: u64,
    pub swap_unchanged: u64,
    pub swap_walked: u64,
    pub swap_handed_below: u64,
    /// (Outcomes floor) Records swaps re-stepped below the replica's outcome floor, told coarsely
    /// ([`pe_seams::UnlistedCorrections`]), not compared or itemised: 0 outside a re-step older than the outcome
    /// window and below the final frame told (a divergence repair's).
    pub swap_below_outcomes_floor: u64,
    /// (Spread notes, @engine-architect's ruling 2026-12-10) A swap's install notes nothing: it queues the records at
    /// frames whose digest differs (`swap_queued`), and advances from its own on note them under a budget
    /// (`crate::replica::NOTE_RECORDS`), read one by one (`swap_walked`). Queued records a newer write of their entry
    /// or a newer re-derivation over their frame superseded before they drained are dropped (`swap_superseded`). Then
    /// the most records queued at once, the advances that drained any, and the most one advance read.
    pub swap_queued: u64,
    pub swap_superseded: u64,
    pub note_peak: u64,
    pub note_ticks: u64,
    pub note_tick_max: u64,
    /// (M2 F6) Rechecks asked ([`crate::ReplicaImpl::recheck`]), and those whose swap changed a root this machine had
    /// recorded: its state had been wrong (a passing fault, design note 4.3 step 1).
    pub rechecks: u64,
    pub rechecks_changed: u64,
    /// The set fold's calls ([`crate::ReplicaImpl`]'s `rerun_fold`), and the most frames one of them folded: at most
    /// 600, and the frames a 2 ms budget allows, so a long history's fold spreads over ticks.
    pub fold_calls: u64,
    pub fold_frames_most: u64,
    /// (S2 v1.34) Chains whose by-chain read restarted at the import's head because the source's predicted path moved
    /// below the read's cursor (its id there changed, or the path no longer reaches it: a fork's switch, a re-base's
    /// relink), or because the import head isn't on this machine's path (once). Nonzero only on an author's fork or
    /// around a re-base (replica.md 6.1a).
    pub lacked_rereads: u64,
    /// Of those, the ones while a history fetch's job ran (agreement re-based down to the fetch's base while the note
    /// still reads below the join's import). One outside a fetch or the 60 s after a world was taken is worth a look.
    pub lacked_rereads_fetch: u64,
    /// (The hostile-hole item) Entries `note_lacked`'s by-chain read put in the lacked set (each once), and those while
    /// a history fetch's job ran: an entry past a hole is noted by the fill's change report, never before.
    pub lacked_noted: u64,
    pub lacked_noted_fetch: u64,
    /// (The bundle-only diff) Pins of my state at a take's image frame (`keep_diff_base`), and those that found it
    /// (a ring key at g my line stepped, or my line trailing g); a swap's diff and set check that came out unknown
    /// anyway (a later swap replaced g, or its job saw no pinned state); and on the tick, the costliest pin's clone
    /// and the costliest swap's compare (nanoseconds).
    pub diff_pins: u64,
    pub diff_pins_known: u64,
    pub diff_unknown: u64,
    pub diff_pin_ns_max: u64,
    pub diff_compare_ns_max: u64,
    /// Roots taken from a kept state on the driver's own thread, which go over the whole world.
    pub key_roots: u64,
    /// With masked jobs on, how each job's masked chase went, by reason (L4's default-on piece 1).
    pub mask: MaskCounts,
}

/// Every reason a job with masked jobs on runs whole from its start (`MaskReport::refused`): the live side's
/// `mask_start` refusals, then the copy's build's. [`MaskCounts::refused`] counts by place here.
pub const MASK_REFUSALS: [&str; 24] = [
    "model_reports_no_writes",
    "model_reports_no_nesting",
    "model_reports_no_reads",
    "model_reports_no_owners",
    "model_reports_no_non_entry_writes",
    "scripted",
    "old_line_keys",
    "logs_short",
    "phys_log_short",
    "no_grouped_key_at_k",
    "no_live_key_at_k",
    "no_p0",
    "statics_changed",
    "no_seed",
    "model_has_no_leaves",
    "model_reports_no_rows",
    "refused",
    "no_copy",
    "whole_key_at_k",
    "too_large",
    "restore_refused",
    "ghost_lifetime",
    "ghost_refused",
    "refuse_all",
];

/// How masked jobs went (L4's default-on piece 1, @engine-architect): every job whose report was taken lands in
/// exactly one of `handed`, `refused` (by [`MASK_REFUSALS`] place, or `refused_other`), `violations` (by
/// [`crate::l4mask::Violation::ALL`] place) and `whole_from`, so they sum to `reports`. A report is taken when its job
/// ends, whether swapped, done, missed, lost or cancelled; a job dropped while still chasing masked gives none, so
/// `started` minus `reports` counts those, jobs started with masked jobs off, and the job still running.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaskCounts {
    pub reports: u64,
    /// Chased masked to P0 and handed over masked (no violation, no whole rewind).
    pub handed: u64,
    /// Ran whole from the start, by reason.
    pub refused: [u64; MASK_REFUSALS.len()],
    /// A reason [`MASK_REFUSALS`] lacks: never expected (a debug assertion), counted so a hole shows.
    pub refused_other: u64,
    /// Went whole from K at a violation, by kind.
    pub violations: [u64; crate::l4mask::Violation::ALL.len()],
    /// Went whole from a join's rewind frame, whose reach the restore wouldn't take masked (`MaskReport::whole_from`).
    pub whole_from: u64,
    /// Not a job count: the leaf-sourced records masked chases' `end_frame` wrote with clean inputs, summed
    /// ([`MaskReport::end_frame_leaf_writes`]; window 2 of L4's default-on piece 3).
    pub end_frame_leaf_writes: u64,
}

impl MaskCounts {
    /// Counts one job's report.
    pub fn count(&mut self, r: &MaskReport) {
        self.reports += 1;
        self.end_frame_leaf_writes += r.end_frame_leaf_writes;
        if let Some(why) = r.refused {
            match MASK_REFUSALS.iter().position(|&w| w == why) {
                Some(i) => self.refused[i] += 1,
                None => {
                    debug_assert!(false, "a masked job refused for a reason MASK_REFUSALS lacks: {why}");
                    self.refused_other += 1;
                }
            }
        } else if let Some((v, _)) = r.violation {
            self.violations[v.index()] += 1;
        } else if r.whole_from.is_some() {
            self.whole_from += 1;
        } else {
            self.handed += 1;
        }
    }

    /// The jobs refused for `why` (0 for a reason [`MASK_REFUSALS`] lacks).
    pub fn refused_for(&self, why: &str) -> u64 {
        MASK_REFUSALS.iter().position(|&w| w == why).map_or(0, |i| self.refused[i])
    }

    /// The jobs that went whole at `v`.
    pub fn went_whole_at(&self, v: crate::l4mask::Violation) -> u64 {
        self.violations[v.index()]
    }

    /// Every nonzero count by name: `handed`, `whole_from`, `refused_other`, each refusal reason, each violation as
    /// `whole_at_<kind>`, and last `end_frame_leaf_writes`, a write count (the harness rows print these).
    pub fn named(&self) -> Vec<(String, u64)> {
        let fixed = [("handed", self.handed), ("whole_from", self.whole_from), ("refused_other", self.refused_other)];
        (fixed.into_iter().map(|(n, c)| (n.to_string(), c)))
            .chain(MASK_REFUSALS.iter().zip(self.refused).map(|(n, c)| (n.to_string(), c)))
            .chain(
                (crate::l4mask::Violation::ALL.iter().zip(self.violations))
                    .map(|(v, c)| (format!("whole_at_{}", v.name()), c)),
            )
            .chain([("end_frame_leaf_writes".to_string(), self.end_frame_leaf_writes)])
            .filter(|&(_, c)| c > 0)
            .collect()
    }
}

/// A job's last state when its copy reached the present (P3; P4 swaps it in instead).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RerunDone {
    /// The base it started from.
    pub base: Frame,
    /// The frame it reached, the vector it had there, and the root of the latest cut frame it reached.
    pub frame: Frame,
    pub vector: Vector,
    pub root: Option<(Frame, Hash)>,
}

/// What a job hands the live replica at the swap (P4; the note's 3.2): its copy's state at the swap frame T, a
/// canonical transfer of it (serialized on the job's thread), its vector and root there, the vector and root at every
/// cut-grid frame it passed (C2: the live replica roots the covered cuts below T from them), and the change records
/// its steps made (S5: installed as a replay's).
pub struct Swap<S> {
    pub(crate) frame: Frame,
    pub(crate) world: S,
    pub(crate) physics: SwapPhysics,
    pub(crate) vector: Vector,
    pub(crate) root: Hash,
    pub(crate) passed: Vec<(Frame, Vector, Hash)>,
    /// (Regions, step 3d) The world's part at each signature frame among them, of which this machine states one.
    pub(crate) parts: BTreeMap<Frame, Arc<dyn pe_seams::Part>>,
    /// The change records its steps made, one per entry, in frame order.
    pub(crate) records: Vec<(pe_seams::StepRecord, crate::replica::Seen)>,
    /// (M2 A4) Each frame's digest of `records` there (crate::outcomes): what the install compares with the outcomes
    /// the live line told there.
    pub(crate) digests: BTreeMap<Frame, crate::outcomes::FrameDigest>,
    /// The activation records its steps made, by frame (P4b: installed as its change records are).
    pub(crate) acts: BTreeMap<Frame, Vec<pe_seams::Activation>>,
    /// P6: the copy's own saved states below the swap frame (world save, physics keyframe, vector), and the copy's
    /// physics registry, which those images are written against: the follow-up's bases.
    pub(crate) states: Vec<(Frame, S, Arc<Keyframe>, Vector)>,
    /// Those of them that stay for whoever fell silent ([`RerunJob::with_close`]).
    pub(crate) close: Vec<(Frame, S, Arc<Keyframe>, Vector)>,
    /// Its states of the newest frames it stated a part of, those that others are given cells from.
    pub(crate) stated: Vec<(Frame, S, Arc<Keyframe>, Vector)>,
    pub(crate) registry: pe_physics::RegistrySnapshot,
    /// With masked jobs on, the copy's entry log below T: the history it re-stepped, which replaces the live log's
    /// there (L4's seeds read the replaced history exactly, @engine-architect's C1).
    pub(crate) entry_log: Option<crate::replica::LiveEntryLog>,
    /// Its root log up to T, T's root included (crate::rootlog), under the same rule.
    pub(crate) root_log: Option<crate::rootlog::RootLog>,
    /// The copy's physics log below T, which replaces the live one there (L4 piece 5, as the entry log).
    pub(crate) phys_log: Option<crate::physlog::PhysLog>,
    /// What the copy wrote down of each frame it stepped, where the live line does ([`crate::replica::notes`]).
    pub(crate) notes: Option<crate::replica::notes::Notes>,
    /// The ids the copy applied at each frame from its base to T, in apply order: where they differ from the live
    /// line's from the floor up, the install replaces the live history from there (the re-sim budget's (b),
    /// @engine-architect, @fable-reviewer).
    pub(crate) stepped: BTreeMap<Frame, Vec<pe_seams::EntryRef>>,
    /// What it found of what comes near whom, from its base to T ([`crate::replica::telling`]).
    pub(crate) telling: Option<crate::replica::telling::Telling>,
}

/// The physics a swap brings.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SwapPhysics {
    /// The copy's own world, which takes the live one's place.
    Handed(Box<Handed>),
    /// Its canonical transfer, written into the live world: a masked job's, whose copy never kept a whole state.
    Written(pe_physics::Transfer),
    /// Taken by the install.
    Gone,
}

/// A copy's physics world at the swap frame, with what the live replica keeps of a state, made on the job's thread
/// ([`crate::ReplicaImpl::hand_over`]).
pub(crate) struct Handed {
    pub(crate) physics: pe_physics::PhysicsWorld,
    /// Its keyframe there, saved last: the marks its next save goes by are relative to it.
    pub(crate) key: Arc<pe_physics::Keyframe>,
    /// Its canonical transfer's bytes, where it can be had whole, and its id-free hash.
    pub(crate) transfer: Option<bytes::Bytes>,
    pub(crate) global: Hash,
    /// What its passes over the bodies found last, in that world.
    pub(crate) passes: crate::hands::Passes,
    /// The state's tree, whose root is the copy's.
    pub(crate) tree: crate::world::OwnedTree,
}

impl<S> Swap<S> {
    /// The swap frame T.
    pub fn frame(&self) -> Frame {
        self.frame
    }

    /// The copy's root at T.
    pub fn root(&self) -> Hash {
        self.root
    }

    /// The copy's vector at T.
    pub fn vector(&self) -> &Vector {
        &self.vector
    }

    /// The cut-grid frames it passed, with its vector and root at each.
    pub fn passed(&self) -> &[(Frame, Vector, Hash)] {
        &self.passed
    }

    /// The change records' frames and entries.
    pub fn record_entries(&self) -> Vec<(Frame, pe_seams::EntryRef)> {
        self.records.iter().map(|(r, _)| (r.frame, r.entry)).collect()
    }
}

/// A state the copy kept as it passed a policy frame: a base for its own restarts.
/// A masked copy's state kept at a frame, and the check's whole copy's state there (piece 5).
type KeptMasked<S> = (crate::replica::MaskedState<S>, Option<CopyState<S>>);

struct CopyState<S> {
    world: S,
    image: Arc<Keyframe>,
    vector: Vector,
}

/// The re-run of one or more late entries ([module docs](self)).
pub struct RerunJob<W: WorldModel + Clone> {
    copy: OffLoop<W>,
    /// The ids it applied at each frame, as the live step records `stepped` ((b): the swap hands them over).
    stepped: BTreeMap<Frame, Vec<pe_seams::EntryRef>>,
    /// The fed frames' sets, from the pinned state's frame or the window's oldest up (a restart steps them again).
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    /// The present the live thread last gave: the copy parks once it has stepped every frame below it.
    present: Frame,
    /// Never step at or past this frame (the horizon hold).
    hold: Option<Frame>,
    /// Policy frames apart, for the copy's own kept states.
    every: u64,
    window: usize,
    states: BTreeMap<Frame, CopyState<W::Saved>>,
    /// Cut-grid frames passed: the copy's vector and root there, the newest [`PASSED_KEPT`].
    passed: BTreeMap<Frame, (Vector, Hash)>,
    /// The parts at those that are signature frames ([`Swap::parts`]).
    parts: BTreeMap<Frame, Arc<dyn pe_seams::Part>>,
    /// Wanted cuts not answered yet, at their frame, with the set's vector: those not reached yet, and those the copy
    /// passed with another vector, which a restart below them (a late frame fed) may still match. The live thread asks
    /// for a cut once per job, so a dropped one stayed `Pending` for good (the 1-in-4 stall at 654 in pe-app's dark
    /// row, 2026-12-01).
    wants: BTreeMap<Frame, Vec<(CutRef, Vector)>>,
    /// Roots taken for wanted cuts, until the live thread takes them.
    roots: Vec<(CutRef, Hash)>,
    /// Park at the first cut-grid frame within this many frames of the present, and the swap made there (P4).
    swap_within: Option<u64>,
    swap_floor: Frame,
    swap: Option<Swap<W::Saved>>,
    swap_taken: bool,
    /// B1: its newest state at or below this frame stays whatever the window ([`Job::pin`]).
    pin: Option<Frame>,
    /// Times a wanted cut's frame was passed with another vector than its set's (it is kept for a restart below it,
    /// until the copy's oldest kept state passes it).
    pub unmatched: u64,
    /// Restarts from its own kept states.
    pub restarts: u64,
    /// Frames stepped in all, restarts included.
    pub frames: u64,
    /// L4 piece 3's dry run ([`crate::l4dry`]), with masked jobs on.
    dry: Option<crate::l4dry::Dry>,
    /// L4 piece 4: while the copy chases masked, the whole copy to rebuild at a violation, the whole copy stepping
    /// beside it in a check, and the report so far.
    whole: Option<Box<dyn FnOnce() -> Option<OffLoop<W>> + Send>>,
    twin: Option<OffLoop<W>>,
    masked: bool,
    /// The copy chased masked at some point: its physics log isn't a whole re-step's, so its swap hands none (F3 (i)).
    chased_masked: bool,
    /// Piece 5: the masked copy's own states at the handed grouped ring-key frames (K first), each with the check's
    /// whole copy's state there.
    mstates: BTreeMap<Frame, KeptMasked<W::Saved>>,
    mask: Option<MaskReport>,
    mask_report: Option<MaskReport>,
    /// L4's default-on piece 4: its costs so far, when its seed started, and the windows' time of a masked copy a
    /// violation replaced.
    cost: JobCost,
    started: Option<std::time::Instant>,
    windows_before: [u64; 2],
    /// Which states it passes the live line keeps for whoever fell silent, whatever a follow-up needs; and those.
    close: Close,
    close_states: BTreeMap<Frame, CopyState<W::Saved>>,
    /// The states of the newest frames it stated a part of ([`Swap::stated`]).
    stated: BTreeMap<Frame, CopyState<W::Saved>>,
}

impl<W: WorldModel + Clone> RerunJob<W> {
    /// A job stepping `copy` on from its frame, keeping a state of its own every `every` frames: the newest `window`, and
    /// fewer the older they are ([`thin_states`]). A masked copy keeps none on its way.
    pub fn new(mut copy: OffLoop<W>, every: u64, window: usize) -> RerunJob<W> {
        copy.keep_records();
        let present = copy.frame();
        let mut job = RerunJob {
            copy,
            stepped: BTreeMap::new(),
            entries: BTreeMap::new(),
            present,
            hold: None,
            every: every.max(1),
            window: window.max(1),
            states: BTreeMap::new(),
            passed: BTreeMap::new(),
            parts: BTreeMap::new(),
            wants: BTreeMap::new(),
            roots: Vec::new(),
            swap_within: None,
            swap_floor: Frame(0),
            swap: None,
            swap_taken: false,
            pin: None,
            unmatched: 0,
            restarts: 0,
            frames: 0,
            dry: None,
            whole: None,
            twin: None,
            masked: false,
            chased_masked: false,
            mstates: BTreeMap::new(),
            mask: None,
            mask_report: None,
            cost: JobCost::default(),
            started: None,
            windows_before: [0; 2],
            close: Close::default(),
            close_states: BTreeMap::new(),
            stated: BTreeMap::new(),
        };
        job.keep_state();
        job
    }

    /// (Regions, step 4) The states that stay for whoever fell silent. Their silence is noticed only after some seconds, and what happened since then is
    /// stepped again here: without these there would be none of just that time (@chunks-reviewer).
    pub(crate) fn with_close(mut self, close: Close) -> Self {
        self.close = close;
        self.keep_first_close_state();
        self
    }

    /// The one it begins at is often the last from before a parting, and it doesn't step past that.
    fn keep_first_close_state(&mut self) {
        let at = self.copy.frame();
        if self.close.stays(at) && self.states.contains_key(&at) {
            self.keep_close_state(at);
        }
    }

    /// Its seed started at `started`, the live thread's mask start took `mask_start_ns`, and the build is done now
    /// (L4's default-on piece 4).
    pub(crate) fn with_setup(mut self, started: std::time::Instant, mask_start_ns: u64) -> Self {
        self.cost.setup_ns = nanos(started.elapsed());
        self.cost.mask_start_ns = mask_start_ns;
        self.started = Some(started);
        self
    }

    /// Its costs so far ([`JobCost`]).
    pub fn cost(&self) -> JobCost {
        let w = self.copy.replica().nonentry_ns();
        JobCost {
            windows_ns: [self.windows_before[0] + w[0], self.windows_before[1] + w[1]],
            wall_ns: self.started.map_or(0, |s| nanos(s.elapsed())),
            ..self.cost
        }
    }

    /// The frame timed since `mark`, into the masked or the whole step time by what the copy was doing then.
    fn close_mark(&mut self, mark: &mut Option<(std::time::Instant, bool)>) {
        if let Some((t, masked)) = mark.take() {
            let ns = nanos(t.elapsed());
            if masked {
                self.cost.masked_ns += ns;
                self.cost.masked_frames += 1;
            } else {
                self.cost.whole_ns += ns;
                self.cost.whole_frames += 1;
            }
        }
    }

    /// The dry run handed at its start (L4 piece 3), begun on the copy at its base.
    pub(crate) fn with_dry(mut self, input: Option<crate::l4dry::DryIn>) -> Self {
        self.dry = input.map(|i| crate::l4dry::Dry::start(i, self.copy.replica().physics()));
        self
    }

    /// [`Self::with_dry`] begun on `base`, the base's physics at K (a masked copy's own is parked at P0).
    pub(crate) fn with_dry_on(mut self, input: Option<crate::l4dry::DryIn>, base: &pe_physics::PhysicsWorld) -> Self {
        self.dry = input.map(|i| crate::l4dry::Dry::start(i, base));
        self
    }

    /// A masked chase (L4 piece 4): the copy chases K..P0 masked; `whole` builds the whole copy at its base, which
    /// takes over at a violation; `twin`, a whole copy stepping beside it, compares every root and P0's state;
    /// `k_seeds` counts the seeds the state at K added, by digest and by leaf.
    pub(crate) fn with_mask(
        mut self,
        whole: Box<dyn FnOnce() -> Option<OffLoop<W>> + Send>,
        twin: Option<OffLoop<W>>,
        k_seeds: (usize, usize, usize),
        tail_keys: (usize, usize),
        (k_state, k_equal): (Option<crate::replica::KState<W>>, Option<bool>),
    ) -> Self {
        let base = self.copy.frame();
        // Piece 7: the base's whole state at K, kept as a whole job keeps its base (the masked copy, parked, saves
        // none below P0): the swap hands it over, so B1's pin holds for a follow-up in [K, P0), and a feed below P0
        // after the handover restarts from it. With the check on, it is compared with the whole copy's at K.
        let k_kept = k_state.is_some();
        if let Some((world, image, vector)) = k_state {
            self.states.insert(base, CopyState { world, image, vector });
        }
        self.whole = Some(whole);
        self.twin = twin;
        self.masked = true;
        self.chased_masked = true;
        let reach_k = self.copy.replica().masked_sizes().unwrap_or_default();
        self.mask = Some(MaskReport {
            base,
            end: None,
            violation: None,
            compared: 0,
            mismatches: 0,
            first_mismatch: None,
            p0_equal: None,
            refused: None,
            first_diff: None,
            digest_seeds: k_seeds.0,
            leaf_seeds: k_seeds.1,
            row_seeds: k_seeds.2,
            first_phys_diff: None,
            first_phys_detail: None,
            joins: Vec::new(),
            whole_from: None,
            restepped: 0,
            tail_keys,
            twin_lost: 0,
            k_state: (k_kept, k_equal),
            end_frame_leaf_writes: 0,
            end_frame_compared: 0,
            end_frame_stale: 0,
            end_frame_differs: Vec::new(),
            reach_k,
            row_missing_why: None,
        });
        self.keep_masked_state();
        self
    }

    /// With masked jobs on, a job that runs whole from the start: why (reported once, as a [`MaskReport`]).
    pub(crate) fn with_mask_refused(mut self, base: Frame, why: Option<&'static str>) -> Self {
        self.mask_report = why.map(|why| MaskReport {
            base,
            end: None,
            violation: None,
            compared: 0,
            mismatches: 0,
            first_mismatch: None,
            p0_equal: None,
            refused: Some(why),
            first_diff: None,
            digest_seeds: 0,
            row_seeds: 0,
            leaf_seeds: 0,
            first_phys_diff: None,
            first_phys_detail: None,
            joins: Vec::new(),
            whole_from: None,
            restepped: 0,
            tail_keys: (0, 0),
            twin_lost: 0,
            k_state: (false, None),
            end_frame_leaf_writes: 0,
            end_frame_compared: 0,
            end_frame_stale: 0,
            end_frame_differs: Vec::new(),
            reach_k: (0, 0),
            row_missing_why: None,
        });
        self
    }

    /// With the check on: what the copy's `end_frame` wrote at `f` to each leaf-sourced record it wrote cleanly (window
    /// 2 of L4's default-on piece 3), against the whole copy's record after the same `end_frame`. The whole copy's is
    /// the new line's, which for a record nothing reached is the replaced history's. @engine-architect's ruling (i):
    /// those writes are stale-derived, and may differ only in [`END_FRAME_STALE`], or in a hand's local `Transform`
    /// whose world pose is the whole copy's (the pack's: `in_reach` reads the world pose). Anything else differing is
    /// a finding.
    fn compare_end_frame(
        copy: &crate::ReplicaImpl<W>,
        whole: &crate::ReplicaImpl<W>,
        f: Frame,
        report: Option<&mut MaskReport>,
    ) {
        let Some(r) = report else { return };
        let Some(before) = copy.end_frame_from() else { return };
        let theirs = whole.world().save();
        for &id in copy.end_frame_last() {
            r.end_frame_compared += 1;
            let diff = copy.world().record_diff(before, &theirs, id);
            let hand = copy.is_hand(id);
            let pose = diff.iter().any(|d| d == "world pose");
            let bad: Vec<&String> = (diff.iter())
                .filter(|d| !END_FRAME_STALE.contains(&d.as_str()) && !(hand && d.starts_with("Transform.") && !pose))
                .collect();
            r.end_frame_stale += u64::from(!diff.is_empty() && bad.is_empty());
            if !bad.is_empty() && r.end_frame_differs.len() < 12 {
                let hand = if hand { " (hand)" } else { "" };
                r.end_frame_differs.push(format!("{f:?} {id:?}{hand}: {}", diff.join("; ")));
            }
        }
    }

    /// The masked chase ends: `violation` sends the job whole from its base, the roots it passed below the
    /// violation's frame standing (they were taken before it).
    fn end_mask(&mut self, violation: Option<(crate::l4mask::Violation, Frame)>) -> Result<(), OffLoopError> {
        self.masked = false;
        let mut report = self.mask.take();
        if let Some(r) = report.as_mut() {
            r.violation = violation;
            r.end = self.copy.replica().masked_end();
            r.end_frame_leaf_writes = self.copy.replica().end_frame_writes();
            r.row_missing_why = self.copy.replica().masked_row_missing_why();
        }
        self.mask_report = report;
        // The kept masked states are done with (@neon-reviewer's L5).
        self.mstates.clear();
        // A clean handover keeps the check's whole copy stepping beside it, comparing physics logs (F3 (ii)), and keeps
        // the unparked copy's state here: the masked chase kept none (a parked copy can't save a whole image), so a
        // feed below the copy's frame restarts from it rather than missing.
        let Some((_, at)) = violation else {
            self.keep_state();
            return Ok(());
        };
        self.twin = None;
        let t = std::time::Instant::now();
        let whole = self.whole.take().and_then(|build| build()).ok_or(OffLoopError::NotStepped(at))?;
        self.cost.rebuild_ns += nanos(t.elapsed());
        let w = self.copy.replica().nonentry_ns();
        self.windows_before = [self.windows_before[0] + w[0], self.windows_before[1] + w[1]];
        self.copy = whole;
        self.copy.keep_records();
        self.passed.retain(|f, _| *f <= at);
        self.parts.retain(|f, _| *f <= at);
        self.states.clear();
        self.close_states.clear();
        self.stated.clear();
        self.restarts += 1;
        self.keep_state();
        self.keep_first_close_state();
        Ok(())
    }

    /// The frame the copy steps next.
    pub fn frame(&self) -> Frame {
        self.copy.frame()
    }

    /// What the copy has stepped so far ([`Vector`]).
    pub fn vector(&self) -> &Vector {
        self.copy.replica().vector()
    }

    /// The copy, for reads (tests, and P4's swap).
    pub fn copy(&self) -> &OffLoop<W> {
        &self.copy
    }

    /// The frames of the copy's own kept states, oldest first.
    pub fn kept_states(&self) -> Vec<Frame> {
        self.states.keys().copied().collect()
    }

    /// The set the live thread holds at `frame`, now ([`Fed`]): what a step would apply there (refused entries
    /// included), in any order. `present` is the live thread's present, which the copy parks at.
    pub fn feed(&mut self, frame: Frame, set: Vec<SignedEntry>, present: Frame) -> Result<Fed, OffLoopError> {
        self.present = self.present.max(present);
        let changed = self.entries.get(&frame).is_none_or(|old| old != &set);
        let fed_from = self.entries.keys().next().copied().unwrap_or(frame);
        self.entries.insert(frame, set);
        if frame >= self.copy.frame() || !changed {
            return Ok(Fed::Queued);
        }
        // Parked with its swap, the copy's state is handed over: it goes back to none of its own.
        if self.swap.is_some() || self.swap_taken {
            return Ok(Fed::Missed(frame));
        }
        if self.masked {
            // L4 piece 4: no rewind in a masked chase yet (piece 6); the job goes whole from its base.
            self.end_mask(Some((crate::l4mask::Violation::FedBelow, frame)))?;
            return Ok(Fed::Restarted(self.copy.frame()));
        }
        match self.states.range(..=frame).next_back().map(|(k, _)| *k) {
            // The older ones are for later re-runs: what was fed from there on isn't kept.
            Some(k) if k >= fed_from => {
                self.restart_at(k)?;
                Ok(Fed::Restarted(k))
            }
            _ => Ok(Fed::Missed(frame)),
        }
    }

    /// [`Job::rewind_feed`]: the sets fed at or past `k` go and the present comes down to `k`, so the copy steps none
    /// of them until they are fed again. False, changing nothing, if the copy is already past `k`.
    pub fn rewind_feed(&mut self, k: Frame) -> bool {
        if self.copy.frame() > k {
            return false;
        }
        drop(self.entries.split_off(&k));
        self.present = self.present.min(k);
        // A swap is parked only at the copy's frame, at or below `k`, from sets below it: it stands.
        true
    }

    /// The live thread's present moved on with nothing new below it.
    pub fn set_present(&mut self, present: Frame) {
        self.present = self.present.max(present);
    }

    /// Never step at or past `hold` (the horizon, while a backlog may still arrive below it); `None` lifts it.
    pub fn set_hold(&mut self, hold: Option<Frame>) {
        self.hold = hold;
    }

    /// My root at `cut` is wanted, and its set's vector at its frame is `set`. Taken when the copy reaches that frame
    /// with that vector, or at once if it passed it so. Passed with another vector, it is counted unmatched and kept:
    /// a frame fed below it restarts the copy, which may pass it again with the set's vector (the late entry the set
    /// holds, fed after the cut was asked for). Otherwise it is the live line's cut, or nobody's.
    pub fn want(&mut self, cut: CutRef, set: Vector) {
        let f = cut.frame;
        if f < self.copy.frame() {
            match self.passed.get(&f) {
                Some((v, root)) if *v == set => {
                    self.roots.push((cut, *root));
                    return;
                }
                _ => self.unmatched += 1,
            }
        }
        self.wants.entry(f).or_default().push((cut, set));
    }

    /// The roots taken for wanted cuts since the last call.
    pub fn take_roots(&mut self) -> Vec<(CutRef, Hash)> {
        std::mem::take(&mut self.roots)
    }

    /// Step at most `budget` frames: every fed frame below the present, never at or past the hold.
    pub fn step(&mut self, budget: u64) -> Result<Report, OffLoopError> {
        let mut stepped = 0;
        // L4's default-on piece 4: each frame's time, from its start to the next frame's (or the call's end), by mode.
        let mut mark = None;
        while stepped < budget && self.swap.is_none() && !self.swap_taken {
            self.close_mark(&mut mark);
            let f = self.copy.frame();
            if f >= self.present || self.hold.is_some_and(|h| f >= h) {
                break;
            }
            let Some(set) = self.entries.get(&f) else { break };
            mark = Some((std::time::Instant::now(), self.masked));
            // The ids it applies at f, as the live step records them (`stepped`); a re-step of f replaces them.
            self.stepped.insert(f, apply_order(set.iter(), W::phase).iter().map(|e| e.id()).collect());
            let t_ent = pe_world::dbgt::t("ALL entries");
            self.copy.steps_next(set.iter());
            for e in apply_order(set.iter(), W::phase) {
                self.copy.apply(e)?;
                if let Some(t) = self.twin.as_mut() {
                    t.apply(e)?;
                }
            }
            drop(t_ent);
            let next = Frame(f.0 + 1);
            self.copy.leave_out_root((!self.reads_root(next)).then_some(next));
            let t_all = pe_world::dbgt::t("ALL end_frame");
            let root = self.copy.end_frame()?;
            drop(t_all);
            if f.0.is_multiple_of(120) {
                let r = self.copy.replica();
                let counts = r.dbg_counts();
                println!(
                    "DBG time of 120 steps to {} (present {}, {} restarts): {counts}: {}",
                    f.0,
                    self.present.0,
                    self.restarts,
                    pe_world::dbgt::take()
                );
            }
            stepped += 1;
            self.frames += 1;
            if !self.masked
                && let Some(t) = self.twin.as_mut()
            {
                // Past the P0 handover: the whole copy steps on beside it for the physics-log comparison.
                t.end_frame()?;
                Self::compare_phys(self.copy.replica(), t.replica(), f, self.mask_report.as_mut());
            }
            if self.masked {
                // Piece 5: a join at or before any violation rewinds (the frames from g on are stepped again).
                let violation = self.copy.replica().masked_violation();
                if let Some((j, joined)) = self.copy.replica().masked_join()
                    && violation.is_none_or(|(_, at)| at >= j)
                {
                    self.rewind(j, &joined, f)?;
                    continue;
                }
                if let Some(v) = violation {
                    self.end_mask(Some(v))?;
                    continue;
                }
                if let Some(t) = self.twin.as_mut() {
                    let whole = t.end_frame()?;
                    Self::compare_phys(self.copy.replica(), t.replica(), f, self.mask.as_mut());
                    Self::compare_end_frame(self.copy.replica(), t.replica(), f, self.mask.as_mut());
                    if let (Some(r), Some(m)) = (root, self.mask.as_mut()) {
                        m.compared += 1;
                        if whole != Some(r) {
                            m.mismatches += 1;
                            if m.first_mismatch.is_none() {
                                m.first_diff = Some(self.copy.replica().masked_diff(t.replica()));
                            }
                            m.first_mismatch = m.first_mismatch.or(Some(f));
                        }
                    }
                }
                if self.copy.replica().masked_end().is_some() {
                    if let (Some(t), Some(m)) = (self.twin.as_ref(), self.mask.as_mut()) {
                        let (a, b) = (self.copy.replica(), t.replica());
                        let physics = a.physics().physics_hash().ok().zip(b.physics().physics_hash().ok());
                        m.p0_equal = Some(a.world().root() == b.world().root() && physics.is_some_and(|(x, y)| x == y));
                    }
                    let end = self.copy.replica().masked_end().and_then(|e| e.violation.map(|v| (v, e.at)));
                    self.end_mask(end)?;
                    if end.is_some() {
                        continue;
                    }
                }
            }
            let at = self.copy.frame();
            if self.masked {
                self.keep_masked_state();
            }
            if let Some(mut root) = root {
                // What is stated of a frame has all that was told for it, as in the live line.
                if at.0.is_multiple_of(self.copy.replica().sig_interval()) {
                    let _t = pe_world::dbgt::t("begin_state");
                    root = self.copy.begin_state().unwrap_or(root);
                }
                self.passed(at, root);
                if self.may_swap_at(at) {
                    self.swap = self.make_swap(at, root);
                    break;
                }
            }
            if at.0.is_multiple_of(self.every) {
                self.keep_state();
            }
            if self.close.stays(at) {
                self.keep_close_state(at);
            }
            if self.parts.contains_key(&at) {
                self.keep_stated(at);
            }
        }
        self.close_mark(&mut mark);
        let frame = self.copy.frame();
        if let Some(d) = self.dry.as_mut() {
            d.reached(frame, self.copy.replica().entry_log());
        }
        let parked = frame >= self.present || self.swap.is_some() || self.swap_taken;
        Ok(Report { frame, stepped, parked })
    }

    /// Whether the copy may park at `at` with its swap: near the present, and strictly above the floor (glue item,
    /// fault 3): at the floor the install would replace the floor's cut-exact key with the copy's state, which may hold
    /// held-over entries the floor's cut leaves out.
    fn may_swap_at(&self, at: Frame) -> bool {
        self.swap_within.is_some_and(|w| self.present.0.saturating_sub(at.0) <= w) && at > self.swap_floor
    }

    /// Whether anything reads the copy's root at cut frame `at`: a signature's record, a frame it may swap at, a wanted
    /// cut, or a state it keeps, whose rows that root writes (the one at or before that state's frame).
    fn reads_root(&self, at: Frame) -> bool {
        let r = self.copy.replica();
        at.0.is_multiple_of(r.sig_interval())
            || self.may_swap_at(at)
            || self.wants.contains_key(&at)
            || at.0.next_multiple_of(self.every) < at.0 + r.cut_every()
    }

    /// The swap at `at` (the copy's frame, a cut-grid frame with root `root`).
    fn make_swap(&mut self, at: Frame, root: Hash) -> Option<Swap<W::Saved>> {
        let world = self.copy.replica().world().save();
        let vector = self.copy.replica().vector().clone();
        // Before its world goes: what the copy holds afterwards is an empty one, of another registry.
        let registry = self.copy.replica().physics().registry_snapshot();
        let physics = if self.chased_masked {
            SwapPhysics::Written(self.copy.replica().physics().save_transfer().ok()?)
        } else {
            // From here the copy has no state: the job steps no more, and answers only what it kept.
            SwapPhysics::Handed(Box::new(self.copy.hand_over(at, root)?))
        };
        let passed = self.passed.iter().map(|(f, (v, h))| (*f, v.clone(), *h)).collect();
        let (mut records, acts) = (self.copy.take_records(), self.copy.take_acts());
        let telling = self.copy.take_telling().filter(|_| !self.chased_masked);
        // (M2 A4, @engine-architect's option (a) on the install's cost) By frame, with each frame's digest, made here
        // on the job's thread: the install compares a digest a frame and walks only the frames that differ.
        records.sort_by_key(|(r, _)| r.frame);
        let digests = crate::outcomes::digests(records.iter().map(|(r, _)| (r.frame, &r.entry, &r.outcome)));
        let states =
            (self.states.range(..at)).map(|(f, s)| (*f, s.world.clone(), s.image.clone(), s.vector.clone())).collect();
        let close = std::mem::take(&mut self.close_states).into_iter().filter(|(f, _)| *f < at);
        let close = close.map(|(f, s)| (f, s.world, s.image, s.vector)).collect();
        let stated = std::mem::take(&mut self.stated).into_iter().filter(|(f, _)| *f < at);
        let stated = stated.map(|(f, s)| (f, s.world, s.image, s.vector)).collect();
        let entry_log = self.copy.replica().entry_log().map(|l| l.slice(Frame(0), at));
        let root_log = self.copy.replica().root_log().map(|l| l.slice(Frame(0), Frame(at.0 + 1)));
        // F3 (i): a copy that chased masked may have logged other couplings than a whole re-step (its restores put
        // back no coupling state), so it hands none; the live logs' coverage then rises to T.
        let phys_log = self.copy.replica().phys_log().filter(|_| !self.chased_masked).map(|l| l.slice(Frame(0), at));
        let stepped = self.stepped.range(..at).map(|(f, ids)| (*f, ids.clone())).collect();
        let notes = self.copy.replica().notes().cloned();
        Some(Swap {
            frame: at,
            world,
            physics,
            vector,
            root,
            passed,
            parts: self.parts.clone(),
            records,
            digests,
            acts,
            states,
            close,
            stated,
            registry,
            entry_log,
            root_log,
            phys_log,
            notes,
            stepped,
            telling,
        })
    }

    /// Park at the first cut-grid frame within `within` frames of the present (P4).
    pub fn set_swap_within(&mut self, within: Option<u64>) {
        self.swap_within = within;
    }

    /// The live floor (P4): park only above it, as a swap below it is stale and one at it would replace the floor's
    /// cut-exact key (fault 3).
    pub fn set_swap_floor(&mut self, floor: Frame) {
        self.swap_floor = self.swap_floor.max(floor);
    }

    /// The swap, once the copy has parked at its frame; the job then steps no more.
    pub fn take_swap(&mut self) -> Option<Swap<W::Saved>> {
        let s = self.swap.take();
        self.swap_taken |= s.is_some();
        s
    }

    /// The copy reached grid frame `at` with root `root`: wanted cuts there whose set's vector is the copy's get it.
    fn passed(&mut self, at: Frame, root: Hash) {
        let vector = self.copy.replica().vector().clone();
        let (matched, other): (Vec<_>, Vec<_>) =
            self.wants.remove(&at).unwrap_or_default().into_iter().partition(|(_, set)| *set == vector);
        self.roots.extend(matched.into_iter().map(|(cut, _)| (cut, root)));
        self.unmatched += other.len() as u64;
        if !other.is_empty() {
            self.wants.insert(at, other);
        }
        // Below the oldest kept state no restart reaches: those cuts stay unanswered.
        if let Some(&oldest) = self.states.keys().next() {
            self.wants = self.wants.split_off(&oldest);
        }
        self.passed.insert(at, (vector, root));
        match self.copy.replica().part_now(at) {
            Some(part) => drop(self.parts.insert(at, part)),
            None => drop(self.parts.remove(&at)),
        }
        while self.parts.len() > PARTS_KEPT {
            self.parts.pop_first();
        }
        while self.passed.len() > PASSED_KEPT {
            self.passed.pop_first();
        }
    }

    fn keep_state(&mut self) {
        let _t = pe_world::dbgt::t("keep_state");
        let Some((world, image)) = self.copy.save_state() else { return };
        let vector = self.copy.replica().vector().clone();
        self.states.insert(self.copy.frame(), CopyState { world, image, vector });
        // The pinned one (B1) stays whatever its age.
        let pinned = self.pin.and_then(|p| self.states.range(..=p).next_back().map(|(k, _)| *k));
        thin_states(&mut self.states, self.copy.frame(), self.every, self.window, [pinned, None], |s| &s.image);
        // What was fed is kept from the oldest state on that the copy itself goes back to: the pinned one, or one in the
        // window. Two minutes of everybody's hands are tens of thousands of entries.
        let window = Frame(self.copy.frame().0.saturating_sub(self.every.saturating_mul(self.window as u64)));
        if let Some(oldest) = self.states.keys().copied().find(|k| Some(*k) == pinned || *k >= window) {
            self.entries.retain(|f, _| *f >= oldest);
            self.copy.keep_near_from(oldest);
        }
    }

    /// The one of the same frame that it keeps for itself, if there is one: a state costs what moved since the last.
    fn keep_close_state(&mut self, at: Frame) {
        let own = self.states.get(&at).map(|s| (s.world.clone(), s.image.clone()));
        let Some((world, image)) = own.or_else(|| self.copy.save_state()) else { return };
        let vector = self.copy.replica().vector().clone();
        self.close_states.insert(at, CopyState { world, image, vector });
    }

    /// The one of a frame that it stated a part of just now, as many as the live line keeps for others.
    fn keep_stated(&mut self, at: Frame) {
        let own = self.states.get(&at).map(|s| (s.world.clone(), s.image.clone()));
        let Some((world, image)) = own.or_else(|| self.copy.save_state()) else { return };
        let vector = self.copy.replica().vector().clone();
        self.stated.insert(at, CopyState { world, image, vector });
        while self.stated.len() > crate::replica::GIVEN {
            self.stated.pop_first();
        }
    }

    /// Piece 5: the masked copy's state at its frame, when the job was handed a grouped ring key there (F1).
    fn keep_masked_state(&mut self) {
        let at = self.copy.frame();
        if self.mstates.contains_key(&at) {
            return;
        }
        if !self.copy.replica().masked_key_at(at) {
            return;
        }
        let Some(state) = self.copy.save_masked_state() else { return };
        let twin = self.twin.as_mut().and_then(|t| {
            let (world, image) = t.save_state()?;
            Some(CopyState { world, image, vector: t.replica().vector().clone() })
        });
        self.mstates.insert(at, (state, twin));
    }

    /// Piece 5: a join of `joined` at `j`, found stepping `f`: rewind to the newest kept masked state at or below `j`
    /// (K at worst), reach the joined bodies there, and step again (masked, or whole from g when the restore won't
    /// take the reach masked). A refusal (a straddle: a missed join) sends the job whole from its base.
    ///
    /// Frames (@engine-architect): a kept state or ring key at `g` is the state entering step `g`, and a physics-log
    /// row at `j` is what step `j` did, so a coupling logged at `j` began inside step `j` and the state at `j` doesn't
    /// hold it. Hence `g <= j`, `g == j` included: the joined bodies are reached at `j` before the step that couples
    /// them.
    fn rewind(
        &mut self,
        j: Frame,
        joined: &std::collections::BTreeSet<pe_core::ids::ObjectId>,
        f: Frame,
    ) -> Result<(), OffLoopError> {
        // The check's whole copy applied frame `f`'s entries beside the masked copy, which found the join stepping
        // `f`: it finishes the frame (a restore is between frames only), and is then taken back to g with the copy.
        if let Some(t) = self.twin.as_mut() {
            t.end_frame()?;
        }
        let Some((&g, _)) = self.mstates.range(..=j).next_back() else {
            return self.end_mask(Some((crate::l4mask::Violation::Refused, j)));
        };
        let (state, twin) = self.mstates.remove(&g).expect("found");
        let rewound = match self.copy.rewind_masked(g, &state, joined) {
            Ok(rewound) => rewound,
            Err(why) => {
                // Only a straddle is a missed join (a bug to report); the rest say what refused (L2).
                use crate::l4mask::Violation;
                let v = match why {
                    "straddle" => Violation::Straddle,
                    "no_grouped_key" => Violation::RewindNoKey,
                    "join_unreached" => Violation::JoinUnreached,
                    _ => Violation::Refused,
                };
                return self.end_mask(Some((v, j)));
            }
        };
        if let (Some(t), Some(s)) = (self.twin.as_mut(), twin.as_ref()) {
            t.restore_state(g, &s.world, &s.image, &s.vector)?;
        } else if self.twin.take().is_some() {
            // The check's whole copy kept no state at g: its comparison ends here, counted (L5).
            self.mask.as_mut().expect("masked").twin_lost += 1;
        }
        self.mstates.retain(|k, _| *k < g);
        self.passed.retain(|k, _| *k <= g);
        self.parts.retain(|k, _| *k <= g);
        self.stated.retain(|k, _| *k < g);
        let m = self.mask.as_mut().expect("masked");
        m.restepped += f.0 + 1 - g.0;
        match rewound {
            crate::replica::Rewound::Masked(n) => {
                m.joins.push((j, g, n));
                drop((state, twin));
                // The grown state at g is kept (the copy is there now), for a later join.
                self.keep_masked_state();
            }
            crate::replica::Rewound::Whole => {
                m.joins.push((j, g, 0));
                m.whole_from = Some(g);
                self.end_mask(None)?;
            }
        }
        Ok(())
    }

    /// The check's comparison of the copy's physics log at `f` with the whole copy's (F3 (ii)): the first frame that
    /// differs goes in the report.
    fn compare_phys(
        copy: &crate::ReplicaImpl<W>,
        twin: &crate::ReplicaImpl<W>,
        f: Frame,
        report: Option<&mut MaskReport>,
    ) {
        let Some(r) = report.filter(|r| r.first_phys_diff.is_none()) else { return };
        let (a, b) = (copy.phys_log().map(|l| l.at(f)), twin.phys_log().map(|l| l.at(f)));
        if a != b {
            r.first_phys_diff = Some(f);
            let empty = crate::physlog::PhysFrame::default();
            let (a, b) = (a.flatten().unwrap_or(&empty), b.flatten().unwrap_or(&empty));
            let only = |x: &crate::physlog::PhysFrame, y: &crate::physlog::PhysFrame| {
                let links: Vec<_> = x.links.iter().filter(|l| !y.links.contains(l)).collect();
                let moves: Vec<_> =
                    x.moves.iter().filter(|m| !y.moves.contains(m)).map(|m| (m.object, m.place)).collect();
                format!("links {links:?} moves {moves:?}")
            };
            r.first_phys_detail = Some(format!("copy only: {}; whole only: {}", only(a, b), only(b, a)));
        }
    }

    /// Back to the copy's own state kept at `k`: what it stepped from there on is replaced.
    fn restart_at(&mut self, k: Frame) -> Result<(), OffLoopError> {
        // The check's whole copy doesn't go back with it: its comparison ends here.
        self.twin = None;
        let state = self.states.get(&k).expect("a kept state");
        self.copy.restore_state(k, &state.world, &state.image, &state.vector)?;
        self.states.retain(|f, _| *f <= k);
        self.close_states.retain(|f, _| *f <= k);
        // Something may have come in at this very frame.
        self.stated.retain(|f, _| *f < k);
        self.passed.retain(|f, _| *f <= k);
        self.parts.retain(|f, _| *f <= k);
        self.restarts += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::l4mask::Violation;

    fn report(
        refused: Option<&'static str>,
        violation: Option<Violation>,
        whole_from: Option<Frame>,
        end: bool,
    ) -> MaskReport {
        MaskReport {
            base: Frame(56),
            end: end.then(crate::replica::MaskedEnd::default),
            violation: violation.map(|v| (v, Frame(100))),
            compared: 0,
            mismatches: 0,
            first_mismatch: None,
            p0_equal: None,
            refused,
            first_diff: None,
            digest_seeds: 0,
            leaf_seeds: 0,
            row_seeds: 0,
            first_phys_diff: None,
            first_phys_detail: None,
            joins: Vec::new(),
            whole_from,
            restepped: 0,
            tail_keys: (0, 0),
            twin_lost: 0,
            k_state: (false, None),
            end_frame_leaf_writes: 0,
            end_frame_compared: 0,
            end_frame_stale: 0,
            end_frame_differs: Vec::new(),
            reach_k: (0, 0),
            row_missing_why: None,
        }
    }

    /// L4's default-on piece 1: each report lands in exactly one count. A refusal by its reason's place, a violation
    /// by its kind's (whether or not the copy reported an end), a rewind's whole by `whole_from`, and a chase through
    /// P0 as `handed`; the named list gives the nonzero ones.
    #[test]
    fn mask_counts_by_outcome() {
        let mut c = MaskCounts::default();
        c.count(&report(Some("statics_changed"), None, None, false));
        c.count(&report(Some("old_line_keys"), None, None, false));
        c.count(&report(Some("old_line_keys"), None, None, false));
        c.count(&report(None, Some(Violation::Created), None, false));
        c.count(&report(None, Some(Violation::Scripted), None, true));
        c.count(&report(None, None, Some(Frame(96)), true));
        c.count(&report(None, None, None, true));
        assert_eq!(c.reports, 7);
        assert_eq!(
            (c.refused_for("statics_changed"), c.refused_for("old_line_keys"), c.refused_for("no_p0")),
            (1, 2, 0)
        );
        assert_eq!(c.refused.iter().sum::<u64>(), 3);
        assert_eq!((c.went_whole_at(Violation::Created), c.went_whole_at(Violation::Scripted)), (1, 1));
        assert_eq!(c.violations.iter().sum::<u64>(), 2);
        assert_eq!((c.whole_from, c.handed, c.refused_other), (1, 1, 0));
        let named: Vec<(String, u64)> = c.named();
        let want = [
            ("handed", 1),
            ("whole_from", 1),
            ("old_line_keys", 2),
            ("statics_changed", 1),
            ("whole_at_created", 1),
            ("whole_at_scripted", 1),
        ];
        assert_eq!(named, want.map(|(n, c)| (n.to_string(), c)).to_vec());
    }

    /// Every reason is named once.
    #[test]
    fn mask_refusals_are_distinct() {
        let names: std::collections::BTreeSet<&str> = MASK_REFUSALS.iter().copied().collect();
        assert_eq!(names.len(), MASK_REFUSALS.len());
    }
}
