//! Where the simulation thread's time goes (@coordinator-opus, after the first two-machine run): totals
//! for each step of the tick (app.md 3) and, inside step 4, for each call pe-replica's driver makes, through
//! [`Timed`], a replica wrapper that times. Apart from the coalesced pose rollbacks it carries ([`crate::coalesce`]),
//! it changes nothing the replica or agreement does. The numbers are wall
//! time on this machine, so they compare phases with each other, never one machine's run with another's.

use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use pe_seams::{
    Advance, CutImport, DomainId, EntryRef, EntrySource, Frame, FrameView, Hash, ImportError, Outcome, PhysicsImage,
    Replica, RootError, RunnerIdentity, Tree,
};

/// Totals over a run, in nanoseconds unless named otherwise. Steps 1 to 6 are the tick's (app.md 3); `advance_ns`,
/// `roots_ns` and `finalize_ns` are the parts of step 4 spent in those replica calls, and the rest of `drive_ns` is the
/// driver's own work (vote holds, votes into agreement).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhaseTimes {
    /// Step 1: messages into agreement, the network's events and the hook's tick.
    pub ingest_ns: u64,
    /// (Row 5's tick budget, @engine-architect) Of `ingest_ns`: agreement's `receive` (Protocol and Action: decode,
    /// the budgeted entry intake, heads, signatures, progress and the range answers it serves), pe-diverge's `receive`
    /// (the Repair lane), the blob transport's (Bulk), and pe-app's own hook (its claims, link events and tick). The
    /// rest is the poll and the link bookkeeping.
    pub ingest_agree_ns: u64,
    pub ingest_repair_ns: u64,
    pub ingest_bulk_ns: u64,
    pub ingest_hook_ns: u64,
    /// Step 2: the local hands and edits into agreement.
    pub inputs_ns: u64,
    /// Step 3: agreement's tick and handing its messages to the network.
    pub agree_ns: u64,
    /// Step 4, the whole driver call.
    pub drive_ns: u64,
    /// The replica's `advance`: new frames stepped and frames simulated again after a rollback.
    pub advance_ns: u64,
    /// `root_at`, the roots at the signature frames this member signs (the lazy hashing, world-model.md 6), and how
    /// many calls.
    pub roots_ns: u64,
    pub roots: u64,
    /// Was `finalize` on final cuts; nothing adds to it since F6's cut retirement (2026-12-17), so it stays 0.
    pub finalize_ns: u64,
    /// Step 5: S3's events and the confirmed-cut log.
    pub events_ns: u64,
    /// (Row 5's tick budget) Of `events_ns`: agreement's `events` drain, the net hook's `on_agree_events`,
    /// `check_history` (the history fetch's checks), the void and split counts (with `check_own_removal`), the
    /// roll-back note, and pe-api's change log reading the entries below h and confirming its cut.
    pub events_drain_ns: u64,
    pub events_hook_ns: u64,
    pub events_history_ns: u64,
    pub events_counts_ns: u64,
    pub events_rollback_ns: u64,
    pub events_log_ns: u64,
    /// Step 5's pe-diverge (`Diverge::step`: its events, repairs, self-test and the Repair lane's sends). Step 1's
    /// Repair-lane messages to pe-diverge stay in `ingest_ns`.
    pub diverge_ns: u64,
    /// Of `diverge_ns`, the image asks and joins (`Sim::drive_images`: a donor's `Replica::hold_at` and serve, a
    /// joiner's acts), so a donor's hold cost reads apart from pe-diverge's step.
    pub images_ns: u64,
    /// Step 6: the view, pe-api's feed and the publish.
    pub publish_ns: u64,
    /// The ticks from frame 0 on, end to end, and the longest one.
    pub tick_ns: u64,
    pub longest_tick_ns: u64,
    /// Step 7: the thread's wait for the next frame or a wake.
    pub idle_ns: u64,
    /// What `advance` did: frames stepped new, frames simulated again below the previous present, and the calls that
    /// rolled back.
    pub stepped: u64,
    pub resimulated: u64,
    pub rollbacks: u64,
}

/// Nanoseconds since `start`, saturating.
pub fn since(start: Instant) -> u64 {
    nanos(start.elapsed())
}

pub fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// A replica that times `advance` and `root_at` into `times` and passes every call through unchanged, the provided
/// methods included, so the driver sees the replica it wraps. With `log`, each frame signature the driver signs is
/// recorded in `--check-replay`'s log (crate::replay), while agreement still keeps the entries below it (the final
/// cuts it once recorded at each finalize went in F6's cut retirement).
pub struct Timed<'a> {
    pub inner: &'a mut dyn Replica,
    pub times: &'a mut PhaseTimes,
    pub log: Option<&'a mut crate::replay::ReplayLog>,
    /// The coalesced pose rollbacks ([`crate::coalesce`]): `advance` reads its source through them. The one place
    /// `Timed` changes what the replica sees: when it re-simulates, never what it steps.
    pub coalesce: Option<&'a mut crate::coalesce::Coalesce>,
    /// A test's copy of the final log ([`crate::replay::FinalEntries`]), taken where `log` is.
    #[cfg(test)]
    pub(crate) entries: Option<&'a std::sync::Mutex<crate::replay::FinalEntries>>,
}

impl Replica for Timed<'_> {
    fn domain(&self) -> DomainId {
        self.inner.domain()
    }

    fn frame(&self) -> Frame {
        self.inner.frame()
    }

    fn set_budget(&mut self, simulated: Duration) {
        self.inner.set_budget(simulated)
    }

    fn advance(&mut self, present: Frame, source: &mut dyn EntrySource) -> Advance {
        let start = Instant::now();
        let a = match &mut self.coalesce {
            Some(coalesce) => {
                let stepped = self.inner.frame();
                let mut source = crate::coalesce::Coalesced { inner: source, coalesce, stepped };
                self.inner.advance(present, &mut source)
            }
            None => self.inner.advance(present, source),
        };
        self.times.advance_ns += since(start);
        self.times.stepped += a.stepped;
        self.times.resimulated += a.resimulated;
        self.times.rollbacks += u64::from(a.rolled_back_to.is_some());
        a
    }

    fn outcome(&self, entry: &EntryRef) -> Option<(Frame, Outcome)> {
        self.inner.outcome(entry)
    }

    fn outcomes_held(&self) -> usize {
        self.inner.outcomes_held()
    }

    fn root_at(&mut self, frame: Frame, source: &mut dyn EntrySource) -> Result<Hash, RootError> {
        let start = Instant::now();
        let r = self.inner.root_at(frame, source);
        self.times.roots_ns += since(start);
        self.times.roots += 1;
        r
    }

    fn tree(&self, root: &Hash) -> Option<Box<dyn Tree + '_>> {
        self.inner.tree(root)
    }

    fn physics_image(&self, root: &Hash) -> Option<PhysicsImage> {
        self.inner.physics_image(root)
    }

    fn differing_at(&self, frame: Frame) -> pe_seams::DiffAt {
        self.inner.differing_at(frame)
    }

    fn keep_diff_base(&mut self, at: Option<Frame>) {
        self.inner.keep_diff_base(at)
    }

    fn set_served(&mut self, roots: &[Hash]) {
        self.inner.set_served(roots)
    }

    fn hold_at(&mut self, at_or_below: Frame, at_least: Option<Frame>, source: &dyn EntrySource) -> pe_seams::HoldAt {
        self.inner.hold_at(at_or_below, at_least, source)
    }

    fn hold_done(&mut self) -> Option<pe_seams::HoldAt> {
        self.inner.hold_done()
    }

    fn state_makings(&mut self, at_or_below: Frame, source: &dyn EntrySource) -> Option<pe_seams::StateMakings> {
        self.inner.state_makings(at_or_below, source)
    }

    fn cancel_hold(&mut self) {
        self.inner.cancel_hold()
    }

    fn is_part(&self) -> bool {
        self.inner.is_part()
    }

    fn first_unvouched(&self) -> Option<Frame> {
        self.inner.first_unvouched()
    }

    fn first_withheld(&self) -> Option<Frame> {
        self.inner.first_withheld()
    }

    fn import_signed(
        &mut self,
        frame: Frame,
        root: Hash,
        import: CutImport,
        source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        self.inner.import_signed(frame, root, import, source)
    }

    fn import_again(&mut self, frame: Frame, root: Hash, source: &mut dyn EntrySource) -> Result<Hash, ImportError> {
        self.inner.import_again(frame, root, source)
    }

    fn start_over(&mut self, source: &dyn EntrySource) -> Result<pe_seams::StartedOver, pe_seams::StartOverRefused> {
        self.inner.start_over(source)
    }

    fn rerun_from_signed(
        &mut self,
        frame: Frame,
        root: Hash,
        import: CutImport,
        source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        self.inner.rerun_from_signed(frame, root, import, source)
    }

    fn with_tree(&self, root: &Hash, job: pe_seams::TreeJob) -> bool {
        self.inner.with_tree(root, job)
    }

    fn pull_base(&mut self, at: Option<Frame>) -> pe_seams::PullBase {
        self.inner.pull_base(at)
    }

    fn pull_base_tree(&self) -> Option<&dyn pe_seams::Tree> {
        self.inner.pull_base_tree()
    }

    fn physics_part(&self, root: &Hash, ids: &[pe_seams::ObjectId]) -> Option<std::sync::mpsc::Receiver<bytes::Bytes>> {
        self.inner.physics_part(root, ids)
    }

    fn take_portion(&mut self, portion: pe_seams::Portion, source: &mut dyn EntrySource) {
        self.inner.take_portion(portion, source)
    }

    fn start_in_part(
        &mut self,
        came: &pe_seams::presence::walking::Came<'_>,
        of: (pe_seams::LineId, Hash),
        source: &mut dyn EntrySource,
    ) -> Result<pe_seams::Started, pe_seams::presence::walking::NotTaken> {
        self.inner.start_in_part(came, of, source)
    }

    fn start_beside(
        &mut self,
        came: &pe_seams::presence::walking::Came<'_>,
        of: (pe_seams::LineId, Hash),
        source: &mut dyn EntrySource,
    ) -> Result<pe_seams::Started, pe_seams::presence::walking::NotTaken> {
        self.inner.start_beside(came, of, source)
    }

    fn start_to_look(
        &mut self,
        came: &pe_seams::presence::walking::Came<'_>,
        of: (pe_seams::LineId, Hash),
        source: &mut dyn EntrySource,
    ) -> Result<pe_seams::Started, pe_seams::presence::walking::NotTaken> {
        self.inner.start_to_look(came, of, source)
    }

    fn look_beside(&mut self, on: bool) {
        self.inner.look_beside(on)
    }

    fn looked_at(&self) -> Option<&dyn Replica> {
        self.inner.looked_at()
    }

    fn beside(&mut self) -> Option<&mut dyn Replica> {
        self.inner.beside()
    }

    fn lacks_from_before(&self) -> bool {
        self.inner.lacks_from_before()
    }
    fn let_loss_be(&mut self) -> bool {
        self.inner.let_loss_be()
    }
    fn lacks_a_member_change(&self) -> bool {
        self.inner.lacks_a_member_change()
    }

    fn leave_beside(&mut self) {
        self.inner.leave_beside()
    }

    fn go_over_beside(&mut self) -> bool {
        self.inner.go_over_beside()
    }

    fn keep_stated_from(&mut self, from: Option<Frame>) {
        self.inner.keep_stated_from(from)
    }

    fn portion(&mut self, source: &mut dyn EntrySource) -> pe_seams::PortionState {
        self.inner.portion(source)
    }

    fn take_groups(&mut self, global: Hash, part: bytes::Bytes) {
        self.inner.take_groups(global, part)
    }

    fn groups_taken(&mut self) -> pe_seams::GroupsTaken {
        self.inner.groups_taken()
    }

    fn rerun_onto_own(
        &mut self,
        frame: Frame,
        root: Hash,
        import: CutImport,
        source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        self.inner.rerun_onto_own(frame, root, import, source)
    }

    fn history_base_snapshot(&self) -> Option<(Frame, Arc<dyn Any + Send + Sync>)> {
        self.inner.history_base_snapshot()
    }

    fn recheck(&mut self, from: Frame, source: &dyn EntrySource) -> Result<(), pe_seams::RootError> {
        self.inner.recheck(from, source)
    }

    fn history_is_taken(&mut self) {
        self.inner.history_is_taken()
    }

    fn cancel_history(&mut self) {
        self.inner.cancel_history()
    }

    fn view(&self) -> Arc<FrameView> {
        self.inner.view()
    }

    fn world_snapshot(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        self.inner.world_snapshot()
    }

    fn agreed_snapshot(&self) -> Option<(Frame, Arc<dyn Any + Send + Sync>)> {
        self.inner.agreed_snapshot()
    }

    fn set_inline_budget(&mut self, budget: Option<std::time::Duration>) {
        self.inner.set_inline_budget(budget)
    }

    fn fix_routing_costs(
        &mut self,
        resim: Option<(std::time::Duration, std::time::Duration)>,
        swap: Option<std::time::Duration>,
    ) {
        self.inner.fix_routing_costs(resim, swap)
    }

    fn resim_report(&mut self) -> pe_seams::ResimReport {
        self.inner.resim_report()
    }

    fn rerun_status(&self) -> pe_seams::RerunStatus {
        self.inner.rerun_status()
    }

    fn live_line(&self, source: &dyn EntrySource) -> Option<pe_seams::LiveLine> {
        self.inner.live_line(source)
    }

    fn world_has(&self) -> Option<Vec<pe_seams::agree::ChainRun>> {
        self.inner.world_has()
    }

    fn hold_members_from(&mut self, from: Option<Frame>) {
        self.inner.hold_members_from(from)
    }

    fn sig_points_due(
        &mut self,
        horizon: Option<pe_seams::Frame>,
        max: usize,
        source: &dyn pe_seams::EntrySource,
    ) -> Vec<pe_seams::SigPoint> {
        let points = self.inner.sig_points_due(horizon, max, source);
        // (M2 F6) `--check-replay`'s log takes each signature frame the driver signs (no final cut any more).
        for p in &points {
            if let Some(log) = &mut self.log {
                log.record_signed(p, source);
            }
            #[cfg(test)]
            if let Some(entries) = self.entries {
                entries.lock().expect("the final entries").record_signed(p, source);
            }
        }
        points
    }

    fn in_parts(&self) -> bool {
        self.inner.in_parts()
    }

    fn walks(&mut self) -> Option<&mut dyn pe_seams::presence::walking::Walks> {
        self.inner.walks()
    }

    fn states_as(&mut self, me: pe_seams::MemberKey, every: u64, settled: Option<Frame>) {
        self.inner.states_as(me, every, settled);
    }

    fn tells(&mut self) -> Option<&mut dyn pe_seams::told::Tells> {
        self.inner.tells()
    }

    fn returns(&mut self) -> Option<&mut dyn pe_seams::returning::Returns> {
        self.inner.returns()
    }

    fn passed(&self) -> Option<&dyn pe_seams::Passed> {
        self.inner.passed()
    }

    fn parts_held(&self) -> Vec<(pe_seams::Frame, pe_seams::Hash)> {
        self.inner.parts_held()
    }

    fn part_at(&self, frame: pe_seams::Frame) -> Option<(pe_seams::Hash, Arc<dyn pe_seams::Part>)> {
        self.inner.part_at(frame)
    }

    fn go_on_without(&mut self, silent: &[pe_seams::Silent]) {
        self.inner.go_on_without(silent)
    }

    fn open_parts(&self) -> Option<pe_seams::OpenParts> {
        self.inner.open_parts()
    }

    fn ends(&self) -> pe_seams::statement::Ends {
        self.inner.ends()
    }

    fn part_ended_at(&self, who: &pe_seams::MemberKey) -> Option<Frame> {
        self.inner.part_ended_at(who)
    }

    fn part_ends(&self, me: &pe_seams::MemberKey) -> bool {
        self.inner.part_ends(me)
    }

    fn has_of(&self, who: &pe_seams::MemberKey, begun: Frame) -> Option<pe_seams::statement::Words> {
        self.inner.has_of(who, begun)
    }

    fn asked_of(&self, me: &pe_seams::MemberKey) -> Vec<pe_seams::statement::Asked> {
        self.inner.asked_of(me)
    }

    fn sig_counts(&self) -> pe_seams::SigCounts {
        self.inner.sig_counts()
    }

    fn pushed_out(&self) -> u64 {
        self.inner.pushed_out()
    }

    fn physical_players(&self) -> bool {
        self.inner.physical_players()
    }

    fn own_feet(&self) -> pe_seams::OwnFeet {
        self.inner.own_feet()
    }

    fn module_sources(&self) -> Vec<(Hash, u64)> {
        self.inner.module_sources()
    }

    fn runner_identity(&self) -> Option<RunnerIdentity> {
        self.inner.runner_identity()
    }

    fn module(&self, hash: &Hash) -> Option<Bytes> {
        self.inner.module(hash)
    }

    fn script_notes(&self) -> pe_seams::replica::ScriptNotes {
        self.inner.script_notes()
    }

    fn physics_groups(&self) -> Option<pe_seams::PhysicsGroups> {
        self.inner.physics_groups()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_replica::mock::{MockClock, MockWorld};
    use pe_replica::{ReplicaConfig, ReplicaImpl};
    use pe_seams::SimRate;

    /// `Timed` passes the provided methods through as well (S2's wrapper rule): here `set_served`, a donor's served
    /// roots (S2 v1.9), whose default would let a resync's snapshot be released while the slow member fetches it.
    #[test]
    fn timed_passes_set_served_through() {
        let rate = SimRate::DEFAULT;
        let config = ReplicaConfig::new(rate, Duration::from_millis(100), Arc::new(MockClock::new(rate)));
        let mut inner = ReplicaImpl::new(MockWorld::new(DomainId(0), rate), config).expect("a replica");
        let mut times = PhaseTimes::default();
        let served = [Hash::of("pe-app.test", b"served")];
        Timed { inner: &mut inner, times: &mut times, log: None, coalesce: None, entries: None }.set_served(&served);
        assert_eq!(inner.served(), served);
        assert_eq!(times, PhaseTimes::default(), "nothing to time");
    }

    /// And the signed-image pair (M2 F5): `hold_at`'s default `None` would make every donor refuse `NotHeld`, and
    /// `import_signed`'s default refuses every import (@diverge-eng's finding). An empty replica holds nothing to
    /// serve and has nothing to import, so both answers must be the replica's own, not the defaults'.
    #[test]
    fn timed_passes_the_signed_image_pair_through() {
        let rate = SimRate::DEFAULT;
        let config = ReplicaConfig::new(rate, Duration::from_millis(100), Arc::new(MockClock::new(rate)));
        let mut inner = ReplicaImpl::new(MockWorld::new(DomainId(0), rate), config).expect("a replica");
        let source = crate::standin::SoloAgreement::new(pe_seams::LineId::origin());
        let direct = Replica::hold_at(&mut inner, Frame(0), None, &source);
        let mut times = PhaseTimes::default();
        let mut timed = Timed { inner: &mut inner, times: &mut times, log: None, coalesce: None, entries: None };
        assert_eq!(timed.hold_at(Frame(0), None, &source), direct, "hold_at is the replica's");
    }

    /// And `physics_groups` (S2 v1.18): its default `None` would leave the group-tint debug view blank.
    #[test]
    fn timed_passes_physics_groups_through() {
        let rate = SimRate::DEFAULT;
        let config = ReplicaConfig::new(rate, Duration::from_millis(100), Arc::new(MockClock::new(rate)));
        let mut inner = ReplicaImpl::new(MockWorld::new(DomainId(0), rate), config).expect("a replica");
        let direct = inner.physics_groups();
        assert!(direct.is_some(), "pe-replica answers");
        let mut times = PhaseTimes::default();
        let timed = Timed { inner: &mut inner, times: &mut times, log: None, coalesce: None, entries: None };
        assert_eq!(timed.physics_groups(), direct);
    }
}

/// (Diagnosis, never lands) How long some parts of a tick took, counted from the start on.
pub mod spans {
    use std::fmt::Write;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::Instant;

    const NAMES: [&str; 10] = ["walk", "walk_step", "look", "give_own", "exchange", "feed_api", "settle_own", "on_view", "blobs_poll", "renew"];
    static NS: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
    static TIMES: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];

    const COUNTS: [&str; 8] = ["asked", "named", "same", "fetched", "bytes", "not_had", "wrong", "turned_down"];
    static HAS: [AtomicU64; COUNTS.len()] = [const { AtomicU64::new(0) }; COUNTS.len()];
    static WHY: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());

    pub fn exchanged(c: &crate::exchange::ExchangeCounts) {
        for (n, is) in HAS.iter().zip([c.asked, c.named, c.same, c.fetched, c.bytes, c.not_had, c.wrong]) {
            n.store(is, Relaxed);
        }
        HAS[COUNTS.len() - 1].store(c.refused.iter().sum(), Relaxed);
    }

    /// The first time for each reason, and then at 10, 100 and so on, it is in the console.
    pub fn turned_down(why: &str, a: &pe_seams::far::Answer) {
        HAS[COUNTS.len() - 1].fetch_add(1, Relaxed);
        let mut all = WHY.lock().expect("nobody panics with it");
        let n = all.entry(why.to_owned()).or_default();
        *n += 1;
        if (0..9).any(|e| 10u64.pow(e) == *n) {
            let (of, at, places, first) = (a.from, a.at.0, a.places.len(), a.places.first());
            eprintln!("exchange: turned down {n} times: {why}; from {of:?} as of frame {at}, {places} places, the first {first:?}");
        }
    }

    /// A word that names no place, turned down: the one before said the same already (@engine-architect).
    static EMPTY: AtomicU64 = AtomicU64::new(0);

    pub fn refused(empty: bool) {
        EMPTY.fetch_add(u64::from(empty), Relaxed);
    }

    pub struct Span(usize, Instant);

    impl Span {
        pub fn new(of: usize) -> Span {
            Span(of, Instant::now())
        }
    }

    impl Drop for Span {
        fn drop(&mut self) {
            NS[self.0].fetch_add(super::since(self.1), Relaxed);
            TIMES[self.0].fetch_add(1, Relaxed);
        }
    }

    pub fn line() -> String {
        let mut out = String::new();
        for (i, name) in NAMES.iter().enumerate() {
            let (us, n) = (NS[i].load(Relaxed) / 1000, TIMES[i].load(Relaxed));
            write!(out, " u_{name}={us} n_{name}={n}").expect("a string takes it");
        }
        for (name, us, n) in pe_seams::clocks::all() {
            write!(out, " u_{name}={us} n_{name}={n}").expect("a string takes it");
        }
        for (name, n) in pe_seams::clocks::WROTE.iter().zip(&pe_seams::clocks::HAS_WRITTEN) {
            write!(out, " n_wk_{name}={}", n.load(Relaxed)).expect("a string takes it");
        }
        write!(out, " x_open={}", pe_seams::clocks::OPEN.load(Relaxed)).expect("a string takes it");
        for (name, n) in pe_seams::clocks::HELD.iter().zip(&pe_seams::clocks::HAS) {
            write!(out, " x_{name}={}", n.load(Relaxed)).expect("a string takes it");
        }
        for (name, n) in COUNTS.iter().zip(&HAS) {
            write!(out, " x_{name}={}", n.load(Relaxed)).expect("a string takes it");
        }
        write!(out, " x_without_places={}", EMPTY.load(Relaxed)).expect("a string takes it");
        write!(out, " g_right={}", pe_replica::RIGHT_AS_OF.load(Relaxed)).expect("a string takes it");
        out
    }
}
