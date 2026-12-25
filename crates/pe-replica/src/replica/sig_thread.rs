//! A signature frame's root off the simulation thread. The root covers the whole world, so taking it in the step made
//! one frame every [`ReplicaConfig::sig_every`] as long as the world is large, at rest too.
//!
//! - **The step** takes no root at a signature frame: it keeps the state there and owes it ([`Ring::owe`]), in a first
//!   step and in a re-step alike.
//! - **The floor passes the frame:** no rollback reaches it any more. The kept state goes to a thread, which reads the
//!   physics' hash and rows from it, writes them into a copy of the world and takes the root, as the step did. It is the
//!   same root. No physics is built, and what rested since the last signature isn't hashed again ([`saved_rows`]).
//! - **The next [`ReplicaImpl::sig_points`]** puts the root into the frame's record, which is then signed by the rules it
//!   always was. While its root is under way the frame isn't due.
//! - **A result belongs to a record,** not to a frame: each job has a number, and the record holds the number of the job
//!   it waits for. A swap, an import or a re-step makes the record anew, and the old job's root goes unused.
//! - **One job runs and at most one waits.** A machine too slow for that leaves signature frames out, and keeps the
//!   multiples of [`TENTH`]: two slow machines then still sign frames in common.
//! - **A frame whose root can't be had is dropped and counted** ([`SigCounts::dropped`]), a panicked thread's too. The
//!   simulation thread never takes one instead.
//!
//! **What a statement takes** (regions, step 3d; [`WorldModel::part`]) comes from the same copy, right after its root. So a
//! world of which everybody states a part has to take its roots here: a root filled in elsewhere has none.
//!
//! **The check** ([`ReplicaImpl::with_sig_check`], and every debug build) takes each root in the step as well and compares
//! them. It keeps the state first and takes that root on a clone of the world, so the thread still gets the state a
//! machine without the check gives it, its rows unwritten. Its root takes nothing from an earlier one's making
//! ([`WorldModel::root_anew`]), so a wrong kept node shows as a difference.

use pe_physics::RegistrySnapshot;

use super::walking::ForOthers;
use super::*;

/// So many more or fewer objects than at the last tree are hashed ahead ([`ReplicaImpl::tree_ahead`]).
pub(super) const MANY: usize = 100;

/// Of the signature frames a machine falls behind on, every tenth is kept.
const TENTH: u64 = 10;

/// Where a job runs: on a thread of its own (with what it runs first there), or, `None`, at once on this one.
type Thread = Option<Option<fn()>>;
type Slot<S> = Arc<std::sync::Mutex<Option<Done<S>>>>;
/// A state's root, what a statement of it takes, and what the next job starts from.
type Done<S> = ((Hash, Option<Arc<dyn pe_seams::Part>>), Option<Rooted<S>>);
type Start<W> = fn(Seed<W>, Thread) -> std::io::Result<Started<<W as WorldModel>::Saved>>;

/// What the replica needs `W: Clone + 'static` for.
struct Makings<W: WorldModel> {
    thread: Thread,
    world: fn(&W) -> W,
    start: Start<W>,
    ahead: fn(W, Option<fn()>) -> std::io::Result<std::thread::JoinHandle<()>>,
}

/// A job's makings, `Send`: a clone of the world model, the copy-on-write save and the shared image.
struct Seed<W: WorldModel> {
    job: u64,
    frame: Frame,
    world: W,
    saved: W::Saved,
    image: Arc<Keyframe>,
    /// The last job's state, taken as this one starts.
    last: Option<Rooted<W::Saved>>,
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

struct Started<S> {
    out: Slot<S>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

struct Running<S> {
    job: u64,
    frame: Frame,
    started: Started<S>,
}

/// The signature roots' state in the live replica.
pub(super) struct SigRoots<W: WorldModel> {
    makings: Option<Makings<W>>,
    check: bool,
    /// The last job's number.
    jobs: u64,
    running: Option<Running<W::Saved>>,
    /// What the next job starts from. It holds what changed since in memory twice, and what rests once.
    pub(super) last: Option<Rooted<W::Saved>>,
    waiting: Option<Seed<W>>,
    /// The thread that brings the tree up to date, if one runs, and how many objects there were for the last one.
    ahead: Option<std::thread::JoinHandle<()>>,
    hashed: usize,
    #[cfg(test)]
    pub(super) fault: Option<Fault>,
}

impl<W: WorldModel> SigRoots<W> {
    /// Set up as `of`, with nothing under way.
    pub(super) fn like(&mut self, of: &SigRoots<W>) {
        let same = |m: &Makings<W>| Makings { thread: m.thread, world: m.world, start: m.start, ahead: m.ahead };
        self.makings = of.makings.as_ref().map(same);
        self.check = of.check;
    }

    pub(super) fn new() -> SigRoots<W> {
        SigRoots {
            makings: None,
            check: cfg!(debug_assertions),
            jobs: 0,
            running: None,
            last: None,
            waiting: None,
            ahead: None,
            hashed: 0,
            #[cfg(test)]
            fault: None,
        }
    }

    /// The replica's teardown: a running job stops at its next stage, and `reaper` joins its thread.
    pub(super) fn end(&mut self, reaper: &crate::rerun::Reaper) {
        self.waiting = None;
        if let Some(h) = self.ahead.take() {
            reaper.adopt(h);
        }
        if let Some(r) = self.running.take() {
            r.started.stop.store(true, Ordering::Release);
            if let Some(h) = r.started.handle {
                reaper.adopt(h);
            }
        }
    }
}

impl<W: WorldModel> Seed<W> {
    fn run(mut self, stop: &AtomicBool) -> Option<Done<W::Saved>> {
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
        // From the saved state alone, and only for the bodies that changed since the last signature. A whole keyframe, of a
        // world that mostly moves, has nothing to share.
        let rooted = write_saved_rows(&mut self.world, &self.image, self.last.as_ref());
        if rooted.is_none() {
            let settings = self.world.settings();
            let config = physics_config(self.engine, &settings, settings.rate).ok()?;
            let physics = PhysicsWorld::from_keyframe_with(config, &self.image, &self.registry).ok()?;
            let (rows, part) = live_rows(&physics, &self.world.hands())?;
            self.world.write_physics(&rows, &part);
        }
        (!stop.load(Ordering::Acquire)).then(|| {
            let root = self.world.root();
            ((root, self.world.part()), rooted)
        })
    }
}

fn start<W: WorldModel + 'static>(seed: Seed<W>, thread: Thread) -> std::io::Result<Started<W::Saved>>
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

/// [`ReplicaImpl::tree_ahead`]'s thread.
fn ahead<W: WorldModel + 'static>(world: W, on_start: Option<fn()>) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name("pe-tree".into()).spawn(move || {
        if let Some(f) = on_start {
            f();
        }
        world.root();
    })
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
        self.sig_roots.makings = Some(Makings { thread, world: W::clone, start: start::<W>, ahead: ahead::<W> });
        self
    }

    /// Brings the world's tree up to date on a thread where a full place came or went. Which things lie in a cell is asked of the
    /// tree, by a player who walks over a border or by the next place that comes, and without this the first to ask would hash
    /// everything new in its step: the next signature root may be more than a second away. The tree is shared by all copies of the
    /// world and follows any state, so it doesn't matter when it is ready, nor that the world goes on meanwhile.
    pub(super) fn tree_ahead(&mut self) {
        if let Some(h) = self.sig_roots.ahead.take_if(|h| h.is_finished()) {
            self.faults += u64::from(h.join().is_err());
        }
        let Some(Makings { thread: Some(on_start), world, ahead, .. }) = &self.sig_roots.makings else { return };
        let things = self.world.pe_world().map_or(0, |w| w.store().objects().len());
        if self.sig_roots.ahead.is_some() || things.abs_diff(self.sig_roots.hashed) < MANY {
            return;
        }
        // Without a thread, whoever asks first does it.
        self.sig_roots.ahead = ahead(world(&self.world), *on_start).ok();
        self.sig_roots.hashed = things;
    }

    /// Whether [`Self::with_sig_thread`]'s roots are compared with ones taken in the step: a debug build's default, and a
    /// setting elsewhere, since the step then costs what it did without the thread. The step's root is the one signed
    /// where they differ, and the difference is a fault ([`SigCounts::check_failed`]).
    pub fn with_sig_check(mut self, check: bool) -> Self {
        self.sig_roots.check = check;
        self
    }

    /// Whether each physics world a swap is handed is compared with one built anew ([`ReplicaConfig::check_handed`]).
    pub fn with_handed_check(mut self, check: bool) -> Self {
        self.config.check_handed = check;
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
        let root = live_rows(&self.physics, &world.hands()).map(|(rows, part)| {
            world.write_physics(&rows, &part);
            world.root_anew()
        });
        if let Some(state) = self.sig_heads.get_mut(&at) {
            state.expect = root.map(|root| Expected { root, live: true });
        }
    }

    /// The floor passes signature frame `at`, whose record has no root: its kept state becomes a job. A state that is
    /// gone, a preview's, a replaced line's or another set's makes none, and the record goes.
    pub(super) fn sig_root_job(&mut self, at: Frame) {
        let Some(state) = self.sig_heads.get(&at) else { return };
        let key = (self.ring.get(at).filter(|_| !self.replaced_at(at)))
            .filter(|k| !k.set && state.vector.as_ref().is_some_and(|v| v.same_history(&k.vector)))
            .cloned();
        let (Some(key), Some(makings)) = (key, self.sig_roots.makings.as_ref()) else {
            self.drop_sig_record(at);
            return;
        };
        let (world, expect) = ((makings.world)(&self.world), state.expect);
        if world.in_parts() && self.open_loss().is_none_or(|l| at <= l) {
            self.given.insert(at, ForOthers::new(key.clone(), self.cells.arrivals.came_before(at.next())));
            self.trim_given();
        }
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
            last: None,
            registry: Arc::new(self.physics.registry_snapshot()),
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

    /// Of the states that others are given from the newest stay, [`walking::GIVEN`] of them. And that at the last settled frame, since a player's part
    /// ends no earlier: what they alone have goes on from their last frame that counts. While something late is still to come in, that may be
    /// any up to there.
    pub(super) fn trim_given(&mut self) {
        let (from, low) = (self.given_from.unwrap_or(Frame(u64::MAX)), self.late_low());
        let settled = self.open_since.and_then(|s| self.given.range(..=s).next_back()).map(|(f, _)| *f);
        let open = |f: Frame| settled.is_some_and(|s| f >= s) && low.is_some_and(|l| f <= l);
        let stays = |f: Frame| f >= from || Some(f) == settled || open(f);
        let may_go: Vec<Frame> = self.given.keys().copied().filter(|f| !stays(*f)).collect();
        let n = may_go.len().saturating_sub(walking::GIVEN);
        may_go.iter().take(n).for_each(|f| drop(self.given.remove(f)));
    }

    fn start_sig_job(&mut self, mut seed: Seed<W>) {
        seed.last = self.sig_roots.last.take();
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
        let ended = |r: &mut Running<W::Saved>| r.started.handle.as_ref().is_none_or(|h| h.is_finished());
        let Some(r) = self.sig_roots.running.take_if(ended) else { return };
        let (done, last) = r.started.out.lock().unwrap_or_else(|e| e.into_inner()).take().unzip();
        // After a job that came to nothing the next one starts afresh.
        self.sig_roots.last = last.flatten();
        self.sig_root_done(r.job, r.frame, done);
        if let Some(seed) = self.sig_waiting() {
            self.start_sig_job(seed);
        }
    }

    /// Takes the job that waits, if a record still waits for it. A swap that made the record anew has its own root there.
    fn sig_waiting(&mut self) -> Option<Seed<W>> {
        let seed = self.sig_roots.waiting.take()?;
        self.sig_heads.get(&seed.frame).is_some_and(|s| s.job == Some(seed.job)).then_some(seed)
    }

    fn sig_root_done(&mut self, job: u64, at: Frame, done: Option<(Hash, Option<Arc<dyn pe_seams::Part>>)>) {
        let done = done.map(|(root, part)| (root, self.with_agreed(at, part)));
        let Some(state) = self.sig_heads.get_mut(&at).filter(|s| s.job == Some(job)) else { return };
        let Some((root, part)) = done else {
            self.faults += 1;
            self.drop_sig_record(at);
            return;
        };
        state.part = part;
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

    /// (Tests and tools) Waits for the job that runs and the one that waits, and for the tree.
    #[doc(hidden)]
    pub fn finish_sig_roots(&mut self) {
        if let Some(h) = self.sig_roots.ahead.take() {
            self.faults += u64::from(h.join().is_err());
        }
        while self.sig_roots.running.is_some() {
            self.sig_roots_poll();
            std::thread::yield_now();
        }
    }
}
