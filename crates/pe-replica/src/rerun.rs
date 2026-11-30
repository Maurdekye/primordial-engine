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

use pe_physics::WorldImage;
use pe_seams::{CutRef, Frame, Hash, SignedEntry};

use crate::offloop::{OffLoop, OffLoopError};
use crate::vector::Vector;
use crate::world::{WorldModel, apply_order};

/// How many cut-grid frames the job remembers having passed (vector and root), for a wanted cut that arrives after
/// the copy passed its frame. Older ones are answered `Pending` (counted unmatched).
pub const PASSED_KEPT: usize = 64;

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
}

/// What builds a job, gathered on the live thread and run where the job steps ([`ThreadedJob`]): the copy's build is
/// O(world), so it runs off the loop too.
pub type Seed = Box<dyn FnOnce() -> Option<Box<dyn Job>> + Send>;

/// What the live thread sends a [`ThreadedJob`]'s thread.
#[derive(Default)]
struct Inbox {
    feeds: Vec<(Frame, Vec<SignedEntry>, Frame)>,
    wants: Vec<(CutRef, Vector)>,
    present: Option<Frame>,
    hold: Option<Option<Frame>>,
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
}

#[derive(Default)]
struct Shared {
    inbox: std::sync::Mutex<Inbox>,
    outbox: std::sync::Mutex<Outbox>,
    stop: std::sync::atomic::AtomicBool,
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
    pub fn spawn(seed: Seed, base: Frame, on_start: Option<fn()>) -> std::io::Result<ThreadedJob> {
        let shared = Arc::new(Shared::default());
        shared.outbox.lock().unwrap_or_else(|e| e.into_inner()).frame = base;
        let worker = shared.clone();
        let handle = std::thread::Builder::new().name("pe-rerun".into()).spawn(move || {
            if let Some(f) = on_start {
                f();
            }
            match seed() {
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
}

impl<W: WorldModel + Clone> Job for RerunJob<W> {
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
    pub restarts: u64,
    pub unmatched: u64,
    pub frames: u64,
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
    /// Wanted cuts not reached yet: at their frame, the set's vector.
    wants: BTreeMap<Frame, Vec<(CutRef, Vector)>>,
    /// Roots taken for wanted cuts, until the live thread takes them.
    roots: Vec<(CutRef, Hash)>,
    /// Wanted cuts neither the copy matched nor will (its frame passed with another vector, or too long ago).
    pub unmatched: u64,
    /// Restarts from its own kept states.
    pub restarts: u64,
    /// Frames stepped in all, restarts included.
    pub frames: u64,
}

impl<W: WorldModel + Clone> RerunJob<W> {
    /// A job stepping `copy` on from its frame, keeping a state of its own every `every` frames, the newest `window`.
    pub fn new(copy: OffLoop<W>, every: u64, window: usize) -> RerunJob<W> {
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

    /// The live thread's present moved on with nothing new below it.
    pub fn set_present(&mut self, present: Frame) {
        self.present = self.present.max(present);
    }

    /// Never step at or past `hold` (the horizon, while a backlog may still arrive below it); `None` lifts it.
    pub fn set_hold(&mut self, hold: Option<Frame>) {
        self.hold = hold;
    }

    /// My root at `cut` is wanted, and its set's vector at its frame is `set`. Taken when the copy reaches that frame
    /// with that vector, or at once if it passed it so; otherwise never (counted unmatched: the live line, or nobody).
    pub fn want(&mut self, cut: CutRef, set: Vector) {
        let f = cut.frame;
        if f < self.copy.frame() {
            match self.passed.get(&f) {
                Some((v, root)) if *v == set => self.roots.push((cut, *root)),
                _ => self.unmatched += 1,
            }
            return;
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
        while stepped < budget {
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
            }
            if at.0.is_multiple_of(self.every) {
                self.keep_state();
            }
        }
        let frame = self.copy.frame();
        Ok(Report { frame, stepped, parked: frame >= self.present })
    }

    /// The copy reached grid frame `at` with root `root`: wanted cuts there whose set's vector is the copy's get it.
    fn passed(&mut self, at: Frame, root: Hash) {
        let vector = self.copy.replica().vector().clone();
        for (cut, set) in self.wants.remove(&at).unwrap_or_default() {
            if set == vector {
                self.roots.push((cut, root));
            } else {
                self.unmatched += 1;
            }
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
        while self.states.len() > self.window {
            if let Some((k, _)) = self.states.pop_first() {
                self.entries.retain(|f, _| *f >= k);
            }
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
