//! A signature frame's root off the simulation thread. The root covers the whole world, so taking it in the step made
//! one frame every [`ReplicaConfig::sig_every`] as long as the world is large, at rest too.
//!
//! - **The step** takes no root at a signature frame: it keeps the state there and owes it ([`Ring::owe`]), in a first
//!   step and in a re-step alike.
//! - **The floor passes the frame:** no rollback reaches it any more. The kept state goes to a thread, which builds the
//!   physics and the world from it, writes the rows there and takes the root, as the step did. It is the same root.
//! - **The next [`ReplicaImpl::sig_points`]** puts the root into the frame's record, which is then signed by the rules it
//!   always was. While its root is under way the frame isn't due.
//! - **A result belongs to a record,** not to a frame: each job has a number, and the record holds the number of the job
//!   it waits for. A swap, an import or a re-step makes the record anew, and the old job's root goes unused.
//! - **One job runs and at most one waits.** A machine too slow for that leaves signature frames out, and keeps the
//!   multiples of [`TENTH`]: two slow machines then still sign frames in common.
//! - **A frame whose root can't be had is dropped and counted** ([`SigCounts::dropped`]), a panicked thread's too. The
//!   simulation thread never takes one instead.
//!
//! **The check** ([`ReplicaImpl::with_sig_check`], and every debug build) takes each root in the step as well and compares
//! them. It keeps the state first and takes that root on a clone of the world, so the thread still gets the state a
//! machine without the check gives it, its rows unwritten.

use pe_physics::RegistrySnapshot;

use super::*;

/// Of the signature frames a machine falls behind on, every tenth is kept.
const TENTH: u64 = 10;

/// Where a job runs: on a thread of its own (with what it runs first there), or, `None`, at once on this one.
type Thread = Option<Option<fn()>>;
type Slot = Arc<std::sync::Mutex<Option<Hash>>>;

/// What the replica needs `W: Clone + 'static` for.
struct Makings<W: WorldModel> {
    thread: Thread,
    world: fn(&W) -> W,
    start: fn(Seed<W>, Thread) -> std::io::Result<Started>,
}

/// A job's makings, `Send`: a clone of the world model, the copy-on-write save and the shared image.
struct Seed<W: WorldModel> {
    job: u64,
    frame: Frame,
    world: W,
    saved: W::Saved,
    image: Arc<Keyframe>,
    registry: Arc<RegistrySnapshot>,
    engine: PhysicsConfig,
    #[cfg(test)]
    fault: Option<Fault>,
}

/// (Tests) What a job does instead of its work.
#[cfg(test)]
#[derive(Clone, Debug)]
pub(super) enum Fault {
    Panic,
    /// It waits until the flag is set.
    Wait(Arc<AtomicBool>),
}

/// The root the check expects of a job, and whether it is the live state's own or, where the step had no whole one,
/// taken from the kept state.
#[derive(Clone, Copy, Debug)]
pub(super) struct Expected {
    root: Hash,
    live: bool,
}

struct Started {
    out: Slot,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

struct Running {
    job: u64,
    frame: Frame,
    started: Started,
}

/// The signature roots' state in the live replica.
pub(super) struct SigRoots<W: WorldModel> {
    makings: Option<Makings<W>>,
    check: bool,
    /// The last job's number.
    jobs: u64,
    running: Option<Running>,
    waiting: Option<Seed<W>>,
    /// The physics world's geometry as last copied, with the epoch and the length it had then: it only grows.
    registry: Option<(u64, usize, Arc<RegistrySnapshot>)>,
    #[cfg(test)]
    pub(super) fault: Option<Fault>,
}

impl<W: WorldModel> SigRoots<W> {
    pub(super) fn new() -> SigRoots<W> {
        SigRoots {
            makings: None,
            check: cfg!(debug_assertions),
            jobs: 0,
            running: None,
            waiting: None,
            registry: None,
            #[cfg(test)]
            fault: None,
        }
    }

    /// The replica's teardown: a running job stops at its next stage, and `reaper` joins its thread.
    pub(super) fn end(&mut self, reaper: &crate::rerun::Reaper) {
        self.waiting = None;
        if let Some(r) = self.running.take() {
            r.started.stop.store(true, Ordering::Release);
            if let Some(h) = r.started.handle {
                reaper.adopt(h);
            }
        }
    }
}

/// `world`'s root with the rows of `physics` written, as a cut's step takes it ([`ReplicaImpl::take_root_at`]). `None`
/// where the physics can't be read, or once `stop` is set.
fn root_of<W: WorldModel>(world: &mut W, physics: &PhysicsWorld, stop: &AtomicBool) -> Option<Hash> {
    let stopped = || stop.load(Ordering::Acquire);
    let rows = body_rows(physics, &world.hands()).ok().filter(|_| !stopped())?;
    let global = Hash(physics.physics_hash().ok()?);
    world.write_physics(&rows, global);
    (!stopped()).then(|| world.root())
}

impl<W: WorldModel> Seed<W> {
    fn run(mut self, stop: &AtomicBool) -> Option<Hash> {
        #[cfg(test)]
        match self.fault.take() {
            Some(Fault::Panic) => panic!("a test's job"),
            Some(Fault::Wait(go)) => {
                while !go.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
            }
            None => {}
        }
        if stop.load(Ordering::Acquire) {
            return None;
        }
        self.world.restore(&self.saved);
        let settings = self.world.settings();
        let config = physics_config(self.engine, &settings, settings.rate).ok()?;
        let physics = PhysicsWorld::from_keyframe_with(config, &self.image, &self.registry).ok()?;
        root_of(&mut self.world, &physics, stop)
    }
}

fn start<W: WorldModel + 'static>(seed: Seed<W>, thread: Thread) -> std::io::Result<Started>
where
    W::Saved: 'static,
{
    let (out, stop) = (Slot::default(), Arc::new(AtomicBool::new(false)));
    let Some(on_start) = thread else {
        *out.lock().unwrap_or_else(|e| e.into_inner()) = seed.run(&stop);
        return Ok(Started { out, stop, handle: None });
    };
    let (o, s) = (out.clone(), stop.clone());
    let handle = std::thread::Builder::new().name("pe-sig".into()).spawn(move || {
        if let Some(f) = on_start {
            f();
        }
        let root = seed.run(&s);
        *o.lock().unwrap_or_else(|e| e.into_inner()) = root;
    })?;
    Ok(Started { out, stop, handle: Some(handle) })
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// Take each signature frame's root on a thread of its own ([`sig_thread`](self)), which runs `on_start` first (to
    /// lower its priority). It needs [`ReplicaConfig::skip_unsigned_roots`], and does nothing with
    /// [`ReplicaConfig::masked_jobs`].
    pub fn with_sig_thread(self, on_start: Option<fn()>) -> Self
    where
        W: Clone + 'static,
        W::Saved: 'static,
    {
        self.with_sig_roots(Some(on_start))
    }

    /// [`Self::with_sig_thread`] with each root taken at once where its job starts: for tests that tick in lockstep.
    pub fn with_sig_thread_inline(self) -> Self
    where
        W: Clone + 'static,
        W::Saved: 'static,
    {
        self.with_sig_roots(None)
    }

    fn with_sig_roots(mut self, thread: Thread) -> Self
    where
        W: Clone + 'static,
        W::Saved: 'static,
    {
        self.sig_roots.makings = Some(Makings { thread, world: W::clone, start: start::<W> });
        self
    }

    /// Whether [`Self::with_sig_thread`]'s roots are compared with ones taken in the step: a debug build's default, and a
    /// setting elsewhere, since the step then costs what it did without the thread. The step's root is the one signed
    /// where they differ, and the difference is a fault ([`SigCounts::check_failed`]).
    pub fn with_sig_check(mut self, check: bool) -> Self {
        self.sig_roots.check = check;
        self
    }

    /// Whether signature frames' roots are taken off the step.
    pub(super) fn sig_roots_on(&self) -> bool {
        self.sig_roots.makings.is_some() && self.config.skip_unsigned_roots && !self.config.masked_jobs
    }

    /// The check: the live state's root, taken now on a clone of the world. For the record just made at `at`, once its
    /// state is kept.
    pub(super) fn sig_expect(&mut self, at: Frame) {
        let Some(makings) = self.sig_roots.makings.as_ref().filter(|_| self.sig_roots.check) else { return };
        let mut world = (makings.world)(&self.world);
        let root = root_of(&mut world, &self.physics, &AtomicBool::new(false));
        if let Some(state) = self.sig_heads.get_mut(&at) {
            state.expect = root.map(|root| Expected { root, live: true });
        }
    }

    /// The floor passes signature frame `at`, whose record has no root: its kept state becomes a job. A state that is
    /// gone, a preview's, a replaced line's or another set's makes none, and the record goes.
    pub(super) fn sig_root_job(&mut self, at: Frame) {
        let Some(state) = self.sig_heads.get(&at) else { return };
        let key = (self.ring.get(at).filter(|_| !self.replaced_at(at)))
            .filter(|k| !k.set && state.vector.as_ref() == Some(&k.vector))
            .cloned();
        let (Some(key), Some(makings)) = (key, self.sig_roots.makings.as_ref()) else {
            self.drop_sig_record(at);
            return;
        };
        let (world, expect) = ((makings.world)(&self.world), state.expect);
        // A state the step had no whole root of is compared with one taken from it here: that checks the thread alone.
        let expect = match expect {
            None if self.sig_roots.check => self.key_root(at).map(|root| Expected { root, live: false }),
            e => e,
        };
        let seed = Seed {
            job: self.sig_roots.jobs + 1,
            frame: at,
            world,
            saved: key.world,
            image: key.image,
            registry: self.sig_registry(),
            engine: self.config.physics,
            #[cfg(test)]
            fault: self.sig_roots.fault.clone(),
        };
        self.sig_roots.jobs = seed.job;
        if let Some(state) = self.sig_heads.get_mut(&at) {
            (state.job, state.expect) = (Some(seed.job), expect);
        }
        if self.sig_roots.running.is_none() {
            self.start_sig_job(seed);
            return;
        }
        let tenth = TENTH * self.sig_interval();
        let gone = match self.sig_waiting() {
            None => {
                self.sig_roots.waiting = Some(seed);
                return;
            }
            Some(old) => {
                let (kept, gone) = if old.frame.0.is_multiple_of(tenth) { (old, seed) } else { (seed, old) };
                self.sig_roots.waiting = Some(kept);
                gone
            }
        };
        if self.sig_heads.get(&gone.frame).is_some_and(|s| s.job == Some(gone.job)) {
            self.drop_sig_record(gone.frame);
        }
    }

    /// The physics world's geometry, copied again only once it has grown or an import has replaced it.
    fn sig_registry(&mut self) -> Arc<RegistrySnapshot> {
        let now = (self.epoch, self.physics.registry_len());
        if let Some((epoch, len, registry)) = &self.sig_roots.registry
            && (*epoch, *len) == now
        {
            return registry.clone();
        }
        let registry = Arc::new(self.physics.registry_snapshot());
        self.sig_roots.registry = Some((now.0, now.1, registry.clone()));
        registry
    }

    fn start_sig_job(&mut self, seed: Seed<W>) {
        let Some((start, thread)) = self.sig_roots.makings.as_ref().map(|m| (m.start, m.thread)) else { return };
        let (job, frame) = (seed.job, seed.frame);
        match start(seed, thread) {
            Ok(started) => self.sig_roots.running = Some(Running { job, frame, started }),
            Err(_) => self.sig_root_done(job, frame, None),
        }
        if thread.is_none() {
            self.sig_roots_poll();
        }
    }

    /// Takes a finished job's root, and starts the one that waits.
    pub(super) fn sig_roots_poll(&mut self) {
        // Only an ended thread is taken, so nothing here waits for one; one without a root couldn't have it, or panicked.
        let ended = |r: &mut Running| r.started.handle.as_ref().is_none_or(|h| h.is_finished());
        let Some(r) = self.sig_roots.running.take_if(ended) else { return };
        let root = r.started.out.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.sig_root_done(r.job, r.frame, root);
        if let Some(seed) = self.sig_waiting() {
            self.start_sig_job(seed);
        }
    }

    /// Takes the job that waits, if a record still waits for it. A swap that made the record anew has its own root there.
    fn sig_waiting(&mut self) -> Option<Seed<W>> {
        let seed = self.sig_roots.waiting.take()?;
        self.sig_heads.get(&seed.frame).is_some_and(|s| s.job == Some(seed.job)).then_some(seed)
    }

    fn sig_root_done(&mut self, job: u64, at: Frame, root: Option<Hash>) {
        let Some(state) = self.sig_heads.get_mut(&at).filter(|s| s.job == Some(job)) else { return };
        let Some(root) = root else {
            self.faults += 1;
            self.drop_sig_record(at);
            return;
        };
        state.root = Some(state.expect.map_or(root, |e| e.root));
        if let Some(expect) = state.expect {
            *(if expect.live { &mut self.sig_counts.checked } else { &mut self.sig_counts.checked_kept }) += 1;
            if expect.root != root {
                self.sig_counts.check_failed += 1;
                self.sig_counts.check_failed_at.get_or_insert(at);
                self.faults += 1;
            }
        }
    }

    /// No root of the record at `at` will come.
    fn drop_sig_record(&mut self, at: Frame) {
        self.sig_heads.remove(&at);
        self.sig_counts.dropped += 1;
    }

    /// (Tests and tools) Waits for the job that runs and the one that waits.
    #[doc(hidden)]
    pub fn finish_sig_roots(&mut self) {
        while self.sig_roots.running.is_some() {
            self.sig_roots_poll();
            std::thread::yield_now();
        }
    }
}
