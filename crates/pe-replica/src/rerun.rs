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
//!   vector, the bases of those restarts (the note's 3.4; fable's point 3).
//! - **The hold** ([`RerunJob::set_hold`]): it never steps past the horizon while a backlog may still arrive below it
//!   (fable's point 4), so it trails the stream rather than overtaking it.
//! - **Parked:** having stepped every fed frame up to the present the live thread last gave, it waits there for the
//!   swap (P4).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use pe_physics::WorldImage;
use pe_seams::{CutRef, Frame, Hash, SignedEntry};

use crate::offloop::{OffLoop, OffLoopError};
use crate::vector::Vector;
use crate::world::{WorldModel, apply_order};

/// How many cut-grid frames the job remembers having passed (vector and root), for a wanted cut that arrives after
/// the copy passed its frame. Older ones are answered `Pending` (counted unmatched).
pub const PASSED_KEPT: usize = 4096;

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
    /// B1: keep the newest of its own states at or below `pin` whatever the window, so the swap hands it over as the
    /// next follow-up's base; `None` pins nothing. Ignored by a job that can't.
    fn pin(&mut self, _pin: Option<Frame>) {}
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
}

#[derive(Default)]
struct Shared {
    inbox: std::sync::Mutex<Inbox>,
    outbox: std::sync::Mutex<Outbox>,
    /// Set when the job is dropped: the thread stops, and a copy waiting for a script module stops waiting.
    stop: Arc<AtomicBool>,
}

/// A job on a thread of its own (P3): it builds its copy from the seed there, then steps one frame at a time, taking
/// what the live thread sent between frames and publishing where it is after each. The live thread never waits on a
/// step: it only queues and reads, under locks held for a copy at most. `on_start` runs first on the new thread (the
/// app lowers its priority there, so the live frame wins when cores are short; pe-replica itself has no OS code).
/// Dropping it stops the thread and joins it.
pub struct ThreadedJob {
    shared: Arc<Shared>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ThreadedJob {
    /// `stack`: the native stack the copy's script runner needs, if any (P4b).
    pub fn spawn(
        seed: Seed,
        base: Frame,
        on_start: Option<fn()>,
        stack: Option<usize>,
    ) -> std::io::Result<ThreadedJob> {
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
        })?;
        Ok(ThreadedJob { shared, handle: Some(handle) })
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
    fn drop(&mut self) {
        self.shared.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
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
    fn pin(&mut self, pin: Option<Frame>) {
        self.inbox().pin = Some(pin);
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
    /// Rung-1 replays refused because `Cv`'s held state lacks an entry the repaired cut includes stamped below it
    /// (v0.1.3's base rule, the design note's 4): rung 2 imports instead. Counted apart from rung 2's other causes, so
    /// trials show how often a kept cut below `Cv` would have served (@engine-architect).
    pub rung1_no_base: u64,
    /// Runs of covered cuts stranded at C1 or C2 sent to rung 2 (P4's backstop, [`crate::replica::STRANDED_RUN`]):
    /// cuts whose set can't match the swap's line, with nothing running that could change that, and no covered cut
    /// rooting between them. Nonzero is a bug.
    pub stranded: u64,
    /// The fold's restarts at the tail from the tail's own state (no mark there) while a swap's T stands: the case
    /// the mark rule leaves open (@engine-architect). Nonzero is a bug.
    pub fold_fallback_after_swap: u64,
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
    pub(crate) transfer: pe_physics::Transfer,
    pub(crate) vector: Vector,
    pub(crate) root: Hash,
    pub(crate) passed: Vec<(Frame, Vector, Hash)>,
    pub(crate) records: Vec<(pe_seams::StepRecord, crate::replica::Seen)>,
    /// The activation records its steps made, by frame (P4b: installed as its change records are).
    pub(crate) acts: BTreeMap<Frame, Vec<pe_seams::Activation>>,
    /// P6: the copy's own saved states below the swap frame (world save, physics image, vector), and the copy's
    /// physics registry, which those images are written against: the follow-up's bases.
    pub(crate) states: Vec<(Frame, S, Arc<WorldImage>, Vector)>,
    pub(crate) registry: pe_physics::RegistrySnapshot,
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
struct CopyState<S> {
    world: S,
    image: Arc<WorldImage>,
    vector: Vector,
}

/// The re-run of one or more late entries ([module docs](self)).
pub struct RerunJob<W: WorldModel + Clone> {
    copy: OffLoop<W>,
    /// The fed frames' sets, from the oldest kept state's frame up (a restart steps them again).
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
}

impl<W: WorldModel + Clone> RerunJob<W> {
    /// A job stepping `copy` on from its frame, keeping a state of its own every `every` frames, the newest `window`.
    pub fn new(mut copy: OffLoop<W>, every: u64, window: usize) -> RerunJob<W> {
        copy.keep_records();
        let present = copy.frame();
        let mut job = RerunJob {
            copy,
            entries: BTreeMap::new(),
            present,
            hold: None,
            every: every.max(1),
            window: window.max(1),
            states: BTreeMap::new(),
            passed: BTreeMap::new(),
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
        };
        job.keep_state();
        job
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
        self.entries.insert(frame, set);
        if frame >= self.copy.frame() || !changed {
            return Ok(Fed::Queued);
        }
        match self.states.range(..=frame).next_back().map(|(k, _)| *k) {
            Some(k) => {
                self.restart_at(k)?;
                Ok(Fed::Restarted(k))
            }
            None => Ok(Fed::Missed(frame)),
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
        while stepped < budget && self.swap.is_none() && !self.swap_taken {
            let f = self.copy.frame();
            if f >= self.present || self.hold.is_some_and(|h| f >= h) {
                break;
            }
            let Some(set) = self.entries.get(&f) else { break };
            for e in apply_order(set.iter(), W::phase) {
                self.copy.apply(e)?;
            }
            let root = self.copy.end_frame()?;
            stepped += 1;
            self.frames += 1;
            let at = self.copy.frame();
            if let Some(root) = root {
                self.passed(at, root);
                let near = self.swap_within.is_some_and(|w| self.present.0.saturating_sub(at.0) <= w);
                if near && at >= self.swap_floor {
                    self.swap = self.make_swap(at, root);
                    break;
                }
            }
            if at.0.is_multiple_of(self.every) {
                self.keep_state();
            }
        }
        let frame = self.copy.frame();
        let parked = frame >= self.present || self.swap.is_some() || self.swap_taken;
        Ok(Report { frame, stepped, parked })
    }

    /// The swap at `at` (the copy's frame, a cut-grid frame with root `root`).
    fn make_swap(&mut self, at: Frame, root: Hash) -> Option<Swap<W::Saved>> {
        let transfer = self.copy.replica().physics().save_transfer().ok()?;
        let world = self.copy.replica().world().save();
        let vector = self.copy.replica().vector().clone();
        let passed = self.passed.iter().map(|(f, (v, h))| (*f, v.clone(), *h)).collect();
        let (records, acts) = (self.copy.take_records(), self.copy.take_acts());
        let states =
            (self.states.range(..at)).map(|(f, s)| (*f, s.world.clone(), s.image.clone(), s.vector.clone())).collect();
        let registry = self.copy.replica().physics().registry_snapshot();
        Some(Swap { frame: at, world, transfer, vector, root, passed, records, acts, states, registry })
    }

    /// Park at the first cut-grid frame within `within` frames of the present (P4).
    pub fn set_swap_within(&mut self, within: Option<u64>) {
        self.swap_within = within;
    }

    /// The live floor (P4): park only at or above it, as a swap below it is stale.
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
        while self.passed.len() > PASSED_KEPT {
            self.passed.pop_first();
        }
    }

    fn keep_state(&mut self) {
        let Some((world, image)) = self.copy.save_state() else { return };
        let vector = self.copy.replica().vector().clone();
        self.states.insert(self.copy.frame(), CopyState { world, image: Arc::new(image), vector });
        // The window's newest states, and the pinned one (B1) whatever its age.
        let pinned = self.pin.and_then(|p| self.states.range(..=p).next_back().map(|(k, _)| *k));
        let window = self.window + usize::from(pinned.is_some_and(|k| self.states.range(k..).count() > self.window));
        while self.states.len() > window {
            let Some(k) = self.states.keys().copied().find(|k| Some(*k) != pinned) else { break };
            self.states.remove(&k);
        }
        if let Some(&oldest) = self.states.keys().next() {
            self.entries.retain(|f, _| *f >= oldest);
        }
    }

    /// Back to the copy's own state kept at `k`: what it stepped from there on is replaced.
    fn restart_at(&mut self, k: Frame) -> Result<(), OffLoopError> {
        let state = self.states.get(&k).expect("a kept state");
        self.copy.restore_state(k, &state.world, &state.image, &state.vector)?;
        self.states.retain(|f, _| *f <= k);
        self.passed.retain(|f, _| *f <= k);
        self.restarts += 1;
        Ok(())
    }
}
