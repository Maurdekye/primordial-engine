//! The check during play of masked rollbacks (re-solve step 4): now and then a copy steps whole, on a thread of its own,
//! over everything the live line stepped since the last check, and the two states are compared. A masked rollback that
//! left out an object it should have reached leaves the live state wrong, and nothing else on this machine says so.
//!
//! - **The base** is a keyframe of the live line at the time floor: old enough that a late input rarely goes below it.
//!   Each check steps from the last base, so it covers every masked rollback since, whichever of them went wrong
//!   (@engine-architect). It compares at the keyframe that becomes the next base and at the live line's newest one that
//!   holds no preview: both equal, the next base is proven too. Only keyframes are read, so the live thread copies
//!   nothing for it but the entries.
//! - **What is compared:** the physics hash and the world root, with every body's rows written at that frame on both sides.
//! - **The copy steps what the live line stepped,** not what the source holds: an entry that waits for its rollback is
//!   in neither. Two sides that still hold different entries can't be compared: the check is dropped, never failed.
//! - **A difference** turns masked rollbacks off for this replica's life, and the proven state at the base becomes the
//!   base of an ordinary re-run, whose swap replaces everything since. No entry changed, so a wrong state's vector still
//!   fits: every state kept above the base goes ([`ReplicaImpl::live_check_repair`], [`LiveCheck::repaired`]).
//! - **A recheck that changes this replica's state** ([`ReplicaImpl::recheck`], after a desync) says the same of the masked
//!   rollbacks since its frame, often before the next check: they go off too ([`LiveCheck::corrected`]).
//! - **A change below the base** ends it. The next one is a state no check proved (counted: `rebased`), so an error
//!   from before it shows only in the members' signatures.

use super::*;
use pe_seams::{MaskCheck, MaskCheckFailed};

/// Seconds a base is kept at most, while no check can start (a re-run always in the way) or one doesn't end: the entry
/// history is held from the base up. A check that then finds a difference has no history to put it right with: lost.
const SPAN_S: u64 = 30;
/// The most differing objects a failure names.
const NAMED: usize = 8;
/// The most failures kept for the next report. One turns masked rollbacks off, so there is one in a replica's life.
const FAILURES: usize = 4;

type Slot<S> = Arc<std::sync::Mutex<Option<Verdict<S>>>>;
/// Where a check runs: on a thread of its own (with what it runs first there), or, `None`, at once on this one.
type Thread = Option<Option<fn()>>;
/// Starts a check from the base, past the next base, to the live line's keyframe (where `W` is `Clone + 'static`).
type Start<W> = fn(
    &mut ReplicaImpl<W>,
    Option<&Base<<W as WorldModel>::Saved>>,
    &Base<<W as WorldModel>::Saved>,
    &dyn EntrySource,
    Thread,
) -> Option<Started<<W as WorldModel>::Saved>>;

struct Started<S> {
    out: Slot<S>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// A keyframe a check steps from.
struct Base<S> {
    frame: Frame,
    key: Key<S>,
}

struct Running<S> {
    started: Started<S>,
    /// The base it steps from, and the live line's keyframe it ends at.
    from: Frame,
    to: Frame,
    /// The next base; gone when a change came below it.
    next: Option<Base<S>>,
    /// The live physics epoch when it started: an import since replaced the history it judges.
    epoch: u64,
    /// The base was given up for its age while this ran, and the entries from it with it.
    lapsed: bool,
    /// Its base was a state of a line since replaced ([`LiveCheck::replaced`]): what it finds says nothing.
    void: bool,
}

/// What a check found.
enum Verdict<S> {
    Equal,
    /// The two sides hold different entries at a compared frame.
    Incomparable,
    /// A state that couldn't be built, stepped or read.
    Failed,
    Differs(Box<Difference<S>>),
}

struct Difference<S> {
    report: MaskCheckFailed,
    /// The state at the base, the copy's own: what the re-run starts from.
    base: RerunState<S>,
}

/// The check's state in the live replica.
pub(super) struct LiveCheck<W: WorldModel> {
    /// Set by [`ReplicaImpl::with_live_check`]: how a check runs.
    run: Option<(Thread, Start<W>)>,
    /// Frames between checks, and the most a base may trail by.
    pub(super) every: u64,
    pub(super) span: u64,
    /// A check failed: no rollback here is masked any more.
    off: bool,
    base: Option<Base<W::Saved>>,
    /// Where the last masked rollback ended (0: none since an import), and the newest keyframe a check has proven.
    masked_to: Frame,
    proven: Frame,
    /// The frame the next check is due at.
    due: Frame,
    running: Option<Running<W::Saved>>,
    /// The base a repair re-runs from, until the swap that brings it in.
    repairing: Option<Frame>,
    counts: MaskCheck,
    failures: Vec<MaskCheckFailed>,
}

impl<W: WorldModel> LiveCheck<W> {
    pub(super) fn new(rate: SimRate, every_s: u64) -> LiveCheck<W> {
        let hz = u64::from(rate.hz());
        LiveCheck {
            run: None,
            every: every_s * hz,
            span: SPAN_S * hz,
            off: false,
            base: None,
            masked_to: Frame(0),
            proven: Frame(0),
            due: Frame(0),
            running: None,
            repairing: None,
            counts: MaskCheck::default(),
            failures: Vec::new(),
        }
    }

    /// Whether this replica may mask a rollback: not after a failed check.
    pub(super) fn on(&self) -> bool {
        !self.off
    }

    /// A masked rollback ended, the live line back at `p`: what it holds from there on is to be checked.
    #[allow(dead_code)] // The masked rollback says so; until that lands, only the tests do.
    pub(super) fn masked(&mut self, p: Frame) {
        self.masked_to = self.masked_to.max(p);
    }

    /// A masked rollback stands that no check has covered.
    fn unproven(&self) -> bool {
        self.masked_to > self.proven
    }

    /// A change at `f`: a state kept above it lacks the change.
    pub(super) fn changed(&mut self, f: Frame) {
        self.base = self.base.take().filter(|b| b.frame <= f);
        if let Some(r) = self.running.as_mut() {
            r.next = r.next.take().filter(|b| b.frame <= f);
        }
    }

    /// An import replaced the history: nothing masked is left in it.
    pub(super) fn imported(&mut self) {
        (self.base, self.repairing) = (None, None);
        (self.masked_to, self.proven) = (Frame(0), Frame(0));
        if let Some(r) = self.running.as_mut() {
            r.next = None;
        }
    }

    /// A recheck from `at` found my state wrong, and its swap is going in: if a masked rollback ended above `at`, that is
    /// taken for the cause, and there are no more of them. Before [`LiveCheck::replaced`], which forgets where they were.
    pub(super) fn corrected(&mut self, at: Frame) {
        if self.masked_to <= at {
            return;
        }
        self.off = true;
        self.counts.off = true;
        self.counts.corrected += 1;
        self.counts.corrected_from.get_or_insert(at);
    }

    /// A whole re-step replaces the line above `from`, which may have been wrong, whatever made it so. A base kept of it
    /// goes, or the next check would step on from a wrong state, find the right line to differ, and bring the wrong one
    /// back. A check under way from such a base ends as dropped. And no masked rollback stands above `from` any more.
    pub(super) fn replaced(&mut self, from: Frame) {
        self.changed(from);
        self.masked_to = self.masked_to.min(from);
        if let Some(r) = self.running.as_mut().filter(|r| r.from > from) {
            r.void = true;
            r.started.stop.store(true, Ordering::Release);
        }
    }

    /// The base goes, and the entries from it with it: too old at `here`, or, with no check running from it, the world has
    /// scripts now, where nothing is masked.
    fn lapse(&mut self, here: Frame, scripted: bool) {
        let old = |b: &Base<W::Saved>| here.0.saturating_sub(b.frame.0) > self.span;
        if !self.base.as_ref().is_some_and(|b| old(b) || (scripted && self.running.is_none())) {
            return;
        }
        self.base = None;
        if let Some(r) = self.running.as_mut() {
            (r.lapsed, r.next) = (true, None);
        }
    }

    /// A re-run's swap goes in, with `followup` the lowest change it passed over: the base of the repair it brings in, if
    /// it does. Every state kept above that is the wrong line's, an earlier job's too, whatever its vector.
    pub(super) fn repaired(&mut self, followup: Option<Frame>) -> Option<Frame> {
        self.repairing.take_if(|from| followup.is_none_or(|f| f > *from))
    }

    /// The frame the entry history is held from ([`ReplicaImpl::tail`]): the base's.
    pub(super) fn holds(&self) -> Option<Frame> {
        self.base.as_ref().map(|b| b.frame)
    }

    pub(super) fn counts(&self) -> MaskCheck {
        self.counts
    }

    pub(super) fn take_failures(&mut self) -> Vec<MaskCheckFailed> {
        std::mem::take(&mut self.failures)
    }

    /// The replica's teardown: a running check stops at its next frame, and `reaper` joins its thread.
    pub(super) fn end(&mut self, reaper: &crate::rerun::Reaper) {
        if let Some(r) = self.running.take() {
            r.started.stop.store(true, Ordering::Release);
            if let Some(h) = r.started.handle {
                reaper.adopt(h);
            }
        }
    }
}

/// A check's makings, `Send`: copy-on-write saves, shared images and the entries the live line stepped.
struct Checker<W: WorldModel> {
    base: CopyFrom<W>,
    /// The next base's state, compared as the copy passes its frame.
    next: Option<CopyFrom<W>>,
    /// The live line's newest state the entries give.
    end: CopyFrom<W>,
    /// The entries of each frame from the base's.
    entries: Vec<Vec<SignedEntry>>,
}

/// A state's physics hash and world root, with its rows written there. `None` where the physics can't be read.
fn hashes<W: WorldModel>(r: &mut ReplicaImpl<W>) -> Option<(Hash, Hash)> {
    let root = r.take_root_at(r.frame)?;
    Some((r.last_global?, root))
}

/// The objects whose records or bodies differ, in id order.
fn differing<W: WorldModel>(a: &ReplicaImpl<W>, b: &ReplicaImpl<W>) -> Vec<ObjectId> {
    fn of<K: Ord + Copy, V: PartialEq>(a: BTreeMap<K, V>, b: &BTreeMap<K, V>) -> Vec<K> {
        let gone = b.keys().filter(|k| !a.contains_key(k)).copied();
        a.iter().filter(|(k, v)| b.get(k) != Some(v)).map(|(k, _)| *k).chain(gone).collect()
    }
    let leaves = |r: &ReplicaImpl<W>| -> BTreeMap<ObjectId, Hash> {
        W::leaves_of(&r.world.save()).unwrap_or_default().into_iter().collect()
    };
    let bodies = |r: &ReplicaImpl<W>| {
        (r.physics.body_digests().unwrap_or_default().into_iter()).map(|(id, d)| (id, d.0)).collect::<BTreeMap<_, _>>()
    };
    let all: BTreeSet<ObjectId> = of(leaves(a), &leaves(b)).into_iter().chain(of(bodies(a), &bodies(b))).collect();
    all.into_iter().collect()
}

impl<W: WorldModel> Checker<W> {
    /// Steps the copy from the base to the end, comparing at the next base and at the end. `None` once `stop` is set.
    fn run(self, stop: &Arc<AtomicBool>) -> Option<Verdict<W::Saved>> {
        let Checker { base, mut next, end, entries } = self;
        let (from, to) = (base.frame, end.frame);
        let mut end = Some(end);
        let Some(mut copy) = base.build(Some(stop.clone())) else { return Some(Verdict::Failed) };
        // Its rows are written before it is kept: a re-run's base holds them.
        if hashes(&mut copy).is_none() {
            return Some(Verdict::Failed);
        }
        let Some((world, image)) = copy.save_state() else { return Some(Verdict::Failed) };
        let registry = Arc::new(copy.physics.registry_snapshot());
        let start = RerunState { world, image, vector: copy.vector.clone(), registry };
        let mut entries = entries.into_iter();
        loop {
            let at = copy.frame;
            let live = match next.take_if(|n| n.frame == at) {
                Some(n) => Some(n),
                None => end.take_if(|_| at == to),
            };
            if let Some(live) = live {
                let Some(mut live) = live.build(Some(stop.clone())) else { return Some(Verdict::Failed) };
                if !live.vector.same_history(&copy.vector) {
                    return Some(Verdict::Incomparable);
                }
                let (Some(l), Some(w)) = (hashes(&mut live), hashes(&mut copy)) else { return Some(Verdict::Failed) };
                if l != w {
                    let objects = differing(&live, &copy);
                    let report = MaskCheckFailed {
                        from,
                        at,
                        to,
                        masked: l,
                        whole: w,
                        differ: objects.len() as u64,
                        objects: objects.into_iter().take(NAMED).collect(),
                    };
                    return Some(Verdict::Differs(Box::new(Difference { report, base: start })));
                }
            }
            if at >= to {
                return Some(Verdict::Equal);
            }
            if stop.load(Ordering::Acquire) {
                return None;
            }
            let here = entries.next().unwrap_or_default();
            copy.step(&here.iter().collect::<Vec<_>>(), false);
            copy.clear_scratch_records();
            if copy.frame.0 != at.0 + 1 {
                return Some(Verdict::Failed);
            }
        }
    }
}

fn start<W: WorldModel + Clone + 'static>(
    r: &mut ReplicaImpl<W>,
    next: Option<&Base<W::Saved>>,
    end: &Base<W::Saved>,
    source: &dyn EntrySource,
    thread: Thread,
) -> Option<Started<W::Saved>>
where
    W::Saved: 'static,
{
    let checker = r.live_checker(next, end, source)?;
    let stack = r.runner.as_deref().and_then(|r| r.stack_size());
    let (out, stop) = (Slot::default(), Arc::new(AtomicBool::new(false)));
    let Some(on_start) = thread else {
        *out.lock().unwrap_or_else(|e| e.into_inner()) = checker.run(&stop);
        return Some(Started { out, stop, handle: None });
    };
    let (o, s) = (out.clone(), stop.clone());
    let mut builder = std::thread::Builder::new().name("pe-check".into());
    if let Some(bytes) = stack {
        builder = builder.stack_size(bytes);
    }
    let run = move || {
        if let Some(f) = on_start {
            f();
        }
        let verdict = checker.run(&s);
        *o.lock().unwrap_or_else(|e| e.into_inner()) = verdict;
    };
    Some(Started { out, stop, handle: Some(builder.spawn(run).ok()?) })
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// Check masked rollbacks during play ([`live_check`](self)), each check on a thread of its own, which runs
    /// `on_start` first (to lower its priority).
    pub fn with_live_check(mut self, on_start: Option<fn()>) -> Self
    where
        W: Clone + 'static,
        W::Saved: 'static,
    {
        self.play.run = Some((Some(on_start), start::<W>));
        self
    }

    /// [`Self::with_live_check`] with each check stepped at once where it starts: for tests that tick in lockstep.
    pub fn with_live_check_inline(mut self) -> Self
    where
        W: Clone + 'static,
        W::Saved: 'static,
    {
        self.play.run = Some((None, start::<W>));
        self
    }

    /// What the checks during play found so far.
    pub fn live_checks(&self) -> MaskCheck {
        self.play.counts()
    }

    /// Takes a finished check's verdict: the next base, or, where the two sides differ, masked rollbacks off and a
    /// re-run from the base.
    pub(super) fn live_check_poll(&mut self, source: &dyn EntrySource) {
        let Some(r) = self.play.running.as_ref() else { return };
        // The thread ends without a verdict only by a panic.
        let ended = r.started.handle.as_ref().is_none_or(|h| h.is_finished());
        let verdict = r.started.out.lock().unwrap_or_else(|e| e.into_inner()).take();
        if verdict.is_none() && !ended {
            return;
        }
        let Some(r) = self.play.running.take() else { return };
        if r.void {
            self.play.counts.dropped += 1;
            return;
        }
        if r.epoch != self.epoch {
            // Judged a history an import has replaced. What it found of the masking still stands.
            if let Some(Verdict::Differs(d)) = verdict {
                self.live_check_failed(d.report);
            } else {
                self.play.counts.dropped += 1;
            }
            return;
        }
        match verdict {
            Some(Verdict::Equal) => {
                self.play.counts.passed += 1;
                self.play.proven = r.to;
                if r.next.is_some() {
                    self.play.base = r.next;
                }
            }
            Some(Verdict::Differs(d)) => {
                let Difference { report, base } = *d;
                self.live_check_failed(report);
                self.live_check_repair(r.from, r.lapsed, base, source);
            }
            // The masked rollbacks it was to check stay unproven: the next one covers them.
            Some(Verdict::Incomparable | Verdict::Failed) | None => self.play.counts.dropped += 1,
        }
    }

    fn live_check_failed(&mut self, report: MaskCheckFailed) {
        self.play.off = true;
        self.play.counts.failed += 1;
        self.play.counts.off = true;
        if self.play.failures.len() < FAILURES {
            self.play.failures.push(report);
        }
    }

    /// Everything stepped since `from` is suspect: re-run whole from the proven state there, as for a late input at
    /// `from`. The states kept above `from` go now, and the ones above the floor at the swap ([`LiveCheck::repaired`]).
    ///
    /// A change below `from` since the check started queued a re-run from further down already, which steps whole from a
    /// state the change left in place. (With `masked_jobs` on, off everywhere today, a job that started before the check
    /// failed could be masked, and copy the wrong line's objects: that needs a rule here before it goes on.) A replica
    /// that can't re-run, or whose entries from `from` went with a base too old (`lapsed`), keeps the change as lost, so
    /// its members see it as Desynced.
    fn live_check_repair(&mut self, from: Frame, lapsed: bool, base: RerunState<W::Saved>, source: &dyn EntrySource) {
        let current = self.play.base.as_ref().is_some_and(|b| b.frame == from);
        let lost = lapsed || self.rerun_start.is_none() || self.horizon.is_none();
        if current || lost {
            // While the base still holds the tail there, or the tail's own state would stay.
            self.drop_history_above(from, false);
        }
        self.play.base = None;
        if lost {
            self.lose_rerun(from);
        } else if current {
            self.rerun_states.retain(|f, _| *f < from);
            self.rerun_states.insert(from, base);
            // The live line is wrong from here up to the swap, at the floor too.
            self.rerun_late = true;
            self.play.repairing = Some(from);
            self.rerun_change(from, Brings::Action, source);
        }
        if !lost {
            // The wrong line's states show in no heads, as each holds exactly the entries its heads name: nothing from
            // the re-run's frame up is signed or served until it is in, nor after an earlier job's swap before that.
            self.full_hold = true;
            self.followup_members |= self.rerun_followup.is_some();
        }
    }

    /// Whether the live line stepped every entry the source holds below the floor: none waits for a re-run or its swap,
    /// was lost, or is held back. Above the floor `stepped` says what it did. A loss that was let be counts here too: the source still has
    /// what the line never stepped.
    fn live_check_ready(&self, source: &dyn EntrySource) -> bool {
        let floor = self.floor_frame();
        !self.rerun_late && self.rerun_lost.is_none() && source.held_from().is_none_or(|h| h >= floor)
    }

    /// The live line's newest keyframe that a whole re-step of its entries would give: no preview's.
    fn live_check_end(&self) -> Option<Base<W::Saved>> {
        let mut keys = self.ring.newest_at_or_before(self.frame);
        keys.find(|(f, key)| self.key_current(*f, key)).map(|(frame, key)| Base { frame, key: key.clone() })
    }

    /// The floor's keyframe as a base, if it is a state the entries below it give.
    fn live_check_base(&self) -> Option<Base<W::Saved>> {
        let frame = self.floor_frame();
        let key = self.ring.get(frame)?;
        // Rows that lag from an earlier cut can't be written from this key's physics; its own cut's can.
        (key.rows_ready(frame) && self.key_current(frame, key)).then(|| Base { frame, key: key.clone() })
    }

    /// After an advance's steps: starts the check that is due, or moves the base up where nothing was masked since the
    /// live line was last proven.
    pub(super) fn live_check_tick(&mut self, source: &dyn EntrySource) {
        let Some((thread, start)) = self.play.run else { return };
        // A world with scripts has no masked rollback.
        let (here, scripted) = (self.frame, self.world.scripted());
        self.play.lapse(here, scripted);
        if self.play.off || self.play.running.is_some() || scripted {
            return;
        }
        let every = self.play.every;
        if (self.play.base.is_some() && here < self.play.due) || !self.live_check_ready(source) {
            return;
        }
        let Some(from) = self.play.holds() else {
            self.play.base = self.live_check_base();
            if self.play.base.is_some() {
                self.play.counts.rebased += u64::from(self.play.unproven());
                self.play.due = Frame(here.0 + every);
            }
            return;
        };
        let next = self.live_check_base().filter(|b| b.frame > from);
        if !self.play.unproven() {
            if next.as_ref().is_some_and(|b| b.frame >= self.play.proven) {
                self.play.base = next;
                self.play.due = Frame(here.0 + every);
            }
            return;
        }
        let Some(end) = self.live_check_end().filter(|e| e.frame > from) else { return };
        let next = next.filter(|b| b.frame < end.frame);
        let waited = here.0 - self.play.due.0;
        self.play.due = Frame(here.0 + every);
        match start(self, next.as_ref(), &end, source, thread) {
            Some(started) => {
                self.play.counts.started += 1;
                self.play.counts.waited += waited;
                self.play.counts.waited_max = self.play.counts.waited_max.max(waited);
                let (to, epoch) = (end.frame, self.epoch);
                self.play.running = Some(Running { started, from, to, next, epoch, lapsed: false, void: false });
            }
            None => self.play.counts.dropped += 1,
        }
    }
}

impl<W: WorldModel + Clone> ReplicaImpl<W> {
    /// The makings of a check from the base to `end`.
    fn live_checker(
        &self,
        next: Option<&Base<W::Saved>>,
        end: &Base<W::Saved>,
        source: &dyn EntrySource,
    ) -> Option<Checker<W>> {
        let from = self.play.holds()?;
        let floor = self.floor_frame();
        let mut entries = Vec::new();
        for f in (from.0..end.frame.0).map(Frame) {
            let held = entries_kept(source, f, &self.spill_reads)?;
            entries.push(if f < floor {
                // Nothing here waits for a re-run (`live_check_ready`): the live line stepped them all.
                held.into_owned()
            } else {
                let ids = self.stepped.get(&f).map_or(&[][..], Vec::as_slice);
                let here: Vec<SignedEntry> = held.iter().filter(|e| ids.contains(&e.id())).cloned().collect();
                if here.len() != ids.len() {
                    return None;
                }
                here
            });
        }
        let registry = Arc::new(self.physics.registry_snapshot());
        // The copies roll nothing back: they keep no logs for it.
        let config = ReplicaConfig { masked_jobs: false, ..self.config.clone() };
        let of = |b: &Base<W::Saved>| {
            Some(CopyFrom {
                // Built anew: a world that stands by could hold the very fault the check is there to find.
                spare: spare::Spare::default(),
                // No copy of a check is handed over.
                logs: (false, false),
                notes: false,
                arrivals: self.cells.arrivals.held_from(b.frame),
                laid: self.cells.laid,
                // Nobody is told anything of what a check finds.
                telling: Default::default(),
                world: self.world.clone(),
                config: config.clone(),
                saved: b.key.world.clone(),
                physics: SeedPhysics::Key(b.key.image.clone(), registry.clone()),
                frame: b.frame,
                stale: b.key.stale,
                vector: b.key.vector.clone(),
                runner: self.copy_runner()?,
                #[cfg(test)]
                fault: None,
            })
        };
        let next = match next {
            Some(b) => Some(of(b)?),
            None => None,
        };
        Some(Checker { base: of(self.play.base.as_ref()?)?, next, end: of(end)?, entries })
    }
}

#[cfg(test)]
mod tests;
