//! The S2/S3 glue (src/drive.rs): the order of one call, one vote per cut with the caller's self-test, roots not yet
//! available, one `finalize` per final cut (again after `NotReady`), and the replica's vote holds reconciled with
//! S3's. With fakes that log every call; no physics.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pe_replica::{DriveReport, Driver};
use pe_seams::{
    Advance, AgreeEvent, AgreeStats, Agreement, Cut, CutImport, CutRef, DomainId, Entry, EntryRef, EntrySource, Fault,
    FinalCut, Finalized, Frame, FrameClock, FrameView, GroupSel, Hash, HostTime, ImportError, Lane, LineId, MemberKey,
    Outcome, Outgoing, PeerId, PhysicsImage, Pos, Replica, RigTransform, RootError, SelfTest, Signature, SignedEntry,
    SubmitError, Tree, ViewCounters, VoteResult,
};

type Log = Arc<Mutex<Vec<String>>>;

fn note(log: &Log, s: impl Into<String>) {
    log.lock().unwrap().push(s.into());
}

fn cut(height: u64, frame: u64) -> Cut {
    Cut { at: CutRef { line: LineId::default(), height, frame: Frame(frame) }, heads: Vec::new() }
}

fn final_cut(height: u64, frame: u64) -> FinalCut {
    FinalCut { cut: cut(height, frame), root: Hash([9; 32]), voters: Vec::new() }
}

struct Agree {
    log: Log,
    final_cut: Option<FinalCut>,
    wants: Vec<Cut>,
    none: Vec<SignedEntry>,
}

impl EntrySource for Agree {
    fn final_cut(&self) -> Option<&FinalCut> {
        self.final_cut.as_ref()
    }
    fn entries_at(&self, _: Frame) -> Option<&[SignedEntry]> {
        Some(&self.none)
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn keep_final_from(&mut self, _: Frame, _: Frame) {}
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

impl Agreement for Agree {
    fn sign_frame(&mut self, point: pe_seams::SigPoint) {
        note(&self.log, format!("agree.sign_frame {}", point.frame.0));
    }
    fn line(&self) -> LineId {
        LineId::default()
    }
    fn submit(&mut self, entry: Entry) -> Result<SignedEntry, SubmitError> {
        note(&self.log, "agree.submit");
        Ok(SignedEntry { entry, sig: Signature([0; 64]) })
    }
    fn receive(&mut self, _: PeerId, lane: Lane, _: &[u8], _: HostTime) -> Result<(), Fault> {
        note(&self.log, format!("agree.receive {lane:?}"));
        Ok(())
    }
    fn tick(&mut self, _: HostTime, _: &dyn FrameClock) -> Vec<Outgoing> {
        note(&self.log, "agree.tick");
        Vec::new()
    }
    fn wants_roots(&self) -> Vec<Cut> {
        self.wants.clone()
    }
    fn vote(&mut self, cut: &CutRef, _: Hash, self_test: SelfTest) -> VoteResult {
        let verdict = match self_test {
            SelfTest::NotRun => "NotRun".to_string(),
            SelfTest::Passed { split } => format!("Passed@h{}", split.height),
            SelfTest::Failed { split } => format!("Failed@h{}", split.height),
        };
        note(&self.log, format!("agree.vote h{} {verdict}", cut.height));
        VoteResult::Voted
    }
    fn hold_votes_from(&mut self, frame: Frame) {
        note(&self.log, format!("agree.hold {}", frame.0));
    }
    fn release_votes_from(&mut self, frame: Frame) {
        note(&self.log, format!("agree.release {}", frame.0));
    }
    fn final_entries(&self, _: &CutRef, _: &CutRef) -> Option<Vec<SignedEntry>> {
        None
    }
    fn present(&self) -> Vec<MemberKey> {
        Vec::new()
    }
    fn present_rev(&self) -> u64 {
        0
    }
    fn stats(&self) -> AgreeStats {
        AgreeStats::default()
    }
    fn events(&mut self) -> Vec<AgreeEvent> {
        note(&self.log, "agree.events");
        Vec::new()
    }
}

/// A replica that has simulated every frame below the last `present` it was advanced to. `pending` roots answer
/// `RootError::Pending` once each, as a replica whose budget ran out does (S2 v1.1).
struct Rep {
    log: Log,
    present: u64,
    verdicts: VecDeque<Finalized>,
    pending: Vec<u64>,
    view: Arc<FrameView>,
    /// What `vote_holds` answers (S2 v1.7).
    holds: Vec<Frame>,
    /// (M2 F1) The frame signatures due, oldest first: `sig_points_due` hands out the first `max`.
    due: VecDeque<pe_seams::SigPoint>,
    /// (C) The frame of the final cut whose root this replica works on across calls (`rerun_status().root_working`).
    working: Option<u64>,
}

impl Replica for Rep {
    fn sig_points_due(&mut self, _: Option<Frame>, max: usize, _: &dyn EntrySource) -> Vec<pe_seams::SigPoint> {
        let n = max.min(self.due.len());
        let points: Vec<_> = self.due.drain(..n).collect();
        for p in &points {
            note(&self.log, format!("replica.sig_points_due {}", p.frame.0));
        }
        points
    }
    fn domain(&self) -> DomainId {
        DomainId(0)
    }
    fn frame(&self) -> Frame {
        Frame(self.present)
    }
    fn set_budget(&mut self, _: Duration) {}
    fn advance(&mut self, present: Frame, _: &mut dyn EntrySource) -> Advance {
        note(&self.log, format!("replica.advance {}", present.0));
        let stepped = present.0.saturating_sub(self.present);
        self.present = self.present.max(present.0);
        Advance { stepped, caught_up: true, ..Advance::default() }
    }
    fn outcome(&self, _: &EntryRef) -> Option<(Frame, Outcome)> {
        None
    }
    fn root_at_cut(&mut self, cut: &Cut, _: &mut dyn EntrySource) -> Result<Hash, RootError> {
        note(&self.log, format!("replica.root_at_cut h{}", cut.at.height));
        if cut.at.frame.0 > self.present {
            return Err(RootError::NotYetSimulated);
        }
        if let Some(i) = self.pending.iter().position(|&h| h == cut.at.height) {
            self.pending.remove(i);
            return Err(RootError::Pending);
        }
        Ok(Hash([cut.at.height as u8; 32]))
    }
    fn finalize(&mut self, cut: &FinalCut, _: &mut dyn EntrySource) -> Finalized {
        note(&self.log, format!("replica.finalize h{}", cut.cut.at.height));
        self.verdicts.pop_front().unwrap_or(Finalized::Agreed)
    }
    fn replay_to(&mut self, _: &Cut, _: &mut dyn EntrySource) -> Result<Hash, RootError> {
        Err(RootError::NotKept)
    }
    fn tree(&self, _: &Hash) -> Option<Box<dyn Tree + '_>> {
        None
    }
    fn physics_image(&self, _: &Hash) -> Option<PhysicsImage> {
        None
    }
    fn import_at_cut(&mut self, _: &GroupSel, _: CutImport, _: &mut dyn EntrySource) -> Result<Hash, ImportError> {
        Err(ImportError::NotKept)
    }
    fn view(&self) -> Arc<FrameView> {
        self.view.clone()
    }
    fn vote_holds(&self) -> Vec<Frame> {
        self.holds.clone()
    }
    fn rerun_status(&self) -> pe_seams::RerunStatus {
        pe_seams::RerunStatus { root_working: self.working.map(Frame), ..Default::default() }
    }
}

struct Node {
    log: Log,
    agree: Agree,
    replica: Rep,
    driver: Driver,
}

fn node() -> Node {
    let log: Log = Arc::default();
    let view = Arc::new(FrameView {
        frame: Frame(0),
        domain: DomainId(0),
        sim_time: HostTime(0),
        final_frame: None,
        health: pe_seams::Health::Agreed,
        local_rig: RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
        objects: Vec::new(),
        effects: Vec::new(),
        retracted: Vec::new(),
        counters: ViewCounters::default(),
        changes: Vec::new(),
        activations: Vec::new(),
        activations_retracted: Vec::new(),
        hits: Vec::new(),
        hits_from: None,
        unlisted_corrections: None,
        heads: Vec::new(),
    });
    Node {
        agree: Agree { log: log.clone(), final_cut: None, wants: Vec::new(), none: Vec::new() },
        replica: Rep {
            log: log.clone(),
            present: 0,
            verdicts: VecDeque::new(),
            pending: Vec::new(),
            view,
            holds: Vec::new(),
            due: VecDeque::new(),
            working: None,
        },
        driver: Driver::new(),
        log,
    }
}

impl Node {
    fn tick(&mut self, present: u64, self_test: SelfTest) -> DriveReport {
        self.log.lock().unwrap().clear();
        self.driver.drive(&mut self.replica, &mut self.agree, Frame(present), self_test)
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

#[test]
fn one_call_advances_then_votes_then_finalizes() {
    let mut n = node();
    n.agree.wants = vec![cut(1, 8)];
    n.agree.final_cut = Some(final_cut(0, 4));

    let r = n.tick(8, SelfTest::NotRun);

    assert_eq!(
        n.log(),
        ["replica.advance 8", "replica.root_at_cut h1", "agree.vote h1 NotRun", "replica.finalize h0"],
        "advance, then the votes, then finalize; messages, input, S3's tick and its events stay outside"
    );
    assert_eq!(r.advance.stepped, 8);
    assert_eq!(r.votes, [(cut(1, 8).at, Hash([1; 32]))]);
    assert!(r.no_root.is_empty());
    assert_eq!(r.finalized, [(cut(0, 4).at, Finalized::Agreed)]);
}

#[test]
fn votes_once_per_cut_and_finalizes_once_per_final_cut() {
    let mut n = node();

    // A cut past the simulated frames has no root yet: no vote, and it is reported.
    n.agree.wants = vec![cut(1, 8)];
    let r = n.tick(4, SelfTest::NotRun);
    assert!(r.votes.is_empty());
    assert_eq!(r.no_root, [(cut(1, 8).at, RootError::NotYetSimulated)]);

    // Once simulated, it is voted on, with the caller's self-test verdict.
    let r = n.tick(8, SelfTest::Failed { split: cut(1, 8).at });
    assert_eq!(r.votes, [(cut(1, 8).at, Hash([1; 32]))]);
    assert!(n.log().contains(&"agree.vote h1 Failed@h1".to_string()));

    // Wanted again: no second vote (a revote is pe-diverge's, through the caller).
    let r = n.tick(9, SelfTest::NotRun);
    assert!(r.votes.is_empty());
    assert!(!n.log().iter().any(|l| l.starts_with("replica.root_at_cut")));

    // The cut is final but not ready here: finalize is tried again at the next tick, and agrees.
    n.agree.wants.clear();
    n.agree.final_cut = Some(final_cut(1, 8));
    n.replica.verdicts = VecDeque::from([Finalized::NotReady]);
    let r = n.tick(10, SelfTest::NotRun);
    assert_eq!(r.finalized, [(cut(1, 8).at, Finalized::NotReady)]);
    let r = n.tick(11, SelfTest::NotRun);
    assert_eq!(r.finalized, [(cut(1, 8).at, Finalized::Agreed)]);

    // Not a third time for the same cut; a new final cut is finalized.
    let r = n.tick(12, SelfTest::NotRun);
    assert!(r.finalized.is_empty());
    n.agree.final_cut = Some(final_cut(2, 12));
    let r = n.tick(13, SelfTest::NotRun);
    assert_eq!(r.finalized, [(cut(2, 12).at, Finalized::Agreed)]);
}

#[test]
fn a_diverged_verdict_is_reported_and_not_retried_by_the_driver() {
    let mut n = node();
    let mine = Hash([7; 32]);
    n.agree.final_cut = Some(final_cut(3, 24));
    n.replica.verdicts = VecDeque::from([Finalized::Diverged { mine }]);
    let r = n.tick(24, SelfTest::NotRun);
    assert_eq!(r.finalized, [(cut(3, 24).at, Finalized::Diverged { mine })]);
    // The repair, and finalize again for the same cut after it, are pe-diverge's (S2 v1).
    let r = n.tick(25, SelfTest::NotRun);
    assert!(r.finalized.is_empty());
}

/// S2 v1.1: a replica whose budget ran out answers `Pending`; the driver asks again on the next call.
#[test]
fn a_pending_root_is_asked_for_again() {
    let mut n = node();
    n.agree.wants = vec![cut(1, 8)];
    n.replica.pending = vec![1];
    let r = n.tick(8, SelfTest::NotRun);
    assert!(r.votes.is_empty());
    assert_eq!(r.no_root, [(cut(1, 8).at, RootError::Pending)]);
    let r = n.tick(9, SelfTest::NotRun);
    assert_eq!(r.votes, [(cut(1, 8).at, Hash([1; 32]))]);
}

/// S2 v1.7: the driver holds what the replica lists, after the advance and before any vote, and a cut at or past the
/// hold is not asked for a root until the hold is released; then it is voted as usual.
#[test]
fn a_hold_is_placed_before_the_vote_and_the_held_cut_is_voted_once_released() {
    let mut n = node();
    n.replica.holds = vec![Frame(10)];
    n.agree.wants = vec![cut(1, 12)];
    let r = n.tick(20, SelfTest::NotRun);
    assert_eq!(n.log(), ["replica.advance 20", "agree.hold 10"]);
    assert!(r.votes.is_empty());
    assert_eq!(r.held_back, [cut(1, 12).at]);
    // Still listed: nothing is placed twice, and the cut still waits.
    let r = n.tick(21, SelfTest::NotRun);
    assert_eq!(n.log(), ["replica.advance 21"]);
    assert_eq!(r.held_back, [cut(1, 12).at]);
    // Released: S3 hears it before the vote, and the cut is voted.
    n.replica.holds.clear();
    let r = n.tick(22, SelfTest::NotRun);
    assert_eq!(n.log(), ["replica.advance 22", "agree.release 10", "replica.root_at_cut h1", "agree.vote h1 NotRun"]);
    assert_eq!(r.votes.len(), 1);
    assert!(r.held_back.is_empty());
}

/// Holds nest by frame, and the earliest counts: a cut below every hold is voted, one at or past the earliest waits.
/// Each frame is held once and released once, whatever order the replica lists them in.
#[test]
fn holds_nest_by_frame_and_the_earliest_counts() {
    let mut n = node();
    n.replica.holds = vec![Frame(20), Frame(10)];
    n.agree.wants = vec![cut(1, 8), cut(2, 15)];
    let r = n.tick(30, SelfTest::NotRun);
    assert_eq!(
        n.log(),
        ["replica.advance 30", "agree.hold 10", "agree.hold 20", "replica.root_at_cut h1", "agree.vote h1 NotRun"]
    );
    assert_eq!(r.held_back, [cut(2, 15).at]);
    // The earlier hold goes: the cut at 15 is below the one left, at 20.
    n.replica.holds = vec![Frame(20)];
    n.agree.wants = vec![cut(2, 15), cut(3, 25)];
    let r = n.tick(31, SelfTest::NotRun);
    assert_eq!(n.log(), ["replica.advance 31", "agree.release 10", "replica.root_at_cut h2", "agree.vote h2 NotRun"]);
    assert_eq!(r.held_back, [cut(3, 25).at]);
}

/// Level-triggered: a rollback that removed the commit empties the replica's list, and the driver releases what it
/// placed; a rebuilt replica that lists other frames gets exactly those held.
#[test]
fn a_rollback_or_a_rebuilt_replica_never_leaves_a_hold_behind() {
    let mut n = node();
    n.replica.holds = vec![Frame(10)];
    n.tick(20, SelfTest::NotRun);
    n.replica.holds.clear();
    n.tick(21, SelfTest::NotRun);
    assert_eq!(n.log(), ["replica.advance 21", "agree.release 10"]);
    n.replica.holds = vec![Frame(40), Frame(30)];
    n.tick(22, SelfTest::NotRun);
    assert_eq!(n.log(), ["replica.advance 22", "agree.hold 30", "agree.hold 40"]);
    n.replica.holds = vec![Frame(30), Frame(50)];
    n.tick(23, SelfTest::NotRun);
    assert_eq!(n.log(), ["replica.advance 23", "agree.hold 50", "agree.release 40"]);
}

/// M2 F1: after the votes and `finalize`, the replica's next frame signature due goes to S3's `sign_frame`, one at a
/// time and at most `SIGNS_PER_SECOND` a second at the rate in force, so a backlog (a re-run's, a settle's) is spread
/// out within the receivers' signature budget (@fable-reviewer's F1b Low and F1c M1): every 20 frames at 60 Hz, every
/// 40 at 120 Hz.
#[test]
fn frame_signatures_are_signed_after_finalize_three_a_second_at_the_rate_in_force() {
    for (rate, gap) in [(None, 20), (Some(60), 20), (Some(120), 40), (Some(30), 10)] {
        let mut n = node();
        if let Some(hz) = rate {
            n.driver.set_rate(hz);
        }
        assert_eq!(gap, pe_replica::drive::sign_gap(rate.unwrap_or(60)));
        let point = |f: u64| pe_seams::SigPoint { frame: Frame(f), digest: Hash([f as u8; 32]), root: Hash([1; 32]) };
        n.replica.due = (1..=3).map(|i| point(120 * i)).collect();
        n.agree.final_cut = Some(final_cut(0, 4));
        let r = n.tick(8, SelfTest::NotRun);
        assert_eq!(
            n.log(),
            ["replica.advance 8", "replica.finalize h0", "replica.sig_points_due 120", "agree.sign_frame 120"]
        );
        assert_eq!(r.signed, Some(point(120)));
        for present in 9..8 + gap {
            assert_eq!(n.tick(present, SelfTest::NotRun).signed, None, "{rate:?}: at {present}, within {gap} frames");
        }
        assert_eq!(n.tick(8 + gap, SelfTest::NotRun).signed, Some(point(240)));
        assert_eq!(n.tick(8 + 2 * gap, SelfTest::NotRun).signed, Some(point(360)));
        assert_eq!(n.tick(8 + 3 * gap, SelfTest::NotRun).signed, None, "nothing left due");
    }
}

/// C (v0.1.3, the 5-minute absence; @fable-reviewer): while the replica works on its root at the final cut the driver
/// last passed, the driver passes that cut again though S3's final cut moved on, so its verdict comes out for
/// `on_final` and the cut log, in order, before the newer cut is asked. A mismatch there is reported at that cut.
#[test]
fn a_final_cut_whose_root_is_worked_on_is_passed_again_until_its_verdict_then_the_newer_one() {
    for verdict in [Finalized::Agreed, Finalized::Diverged { mine: Hash([7; 32]) }] {
        let mut n = node();
        n.agree.final_cut = Some(final_cut(5, 100));
        n.replica.verdicts = VecDeque::from([Finalized::NotReady, Finalized::NotReady, verdict]);
        n.replica.working = Some(100);
        let r = n.tick(120, SelfTest::NotRun);
        assert_eq!(r.finalized, [(cut(5, 100).at, Finalized::NotReady)]);
        // S3's final cut moves on; the replica still works on the older one's root: the older one is passed again.
        n.agree.final_cut = Some(final_cut(6, 200));
        let r = n.tick(220, SelfTest::NotRun);
        assert_eq!(r.finalized, [(cut(5, 100).at, Finalized::NotReady)]);
        assert!(n.log().contains(&"replica.finalize h5".to_string()));
        // Its verdict, whichever it is, is reported at that cut. It comes in the call whose slice ends the work, so the
        // work still stands when the driver picks the cut (a mock that ended it before this tick passed the newer
        // cut: the row was red from its first commit).
        let r = n.tick(221, SelfTest::NotRun);
        assert_eq!(r.finalized, [(cut(5, 100).at, verdict)]);
        n.replica.working = None;
        // The report carries that cut with its own root, for pe-diverge's comparison and the cut log.
        assert_eq!(r.passed, Some(final_cut(5, 100)), "the older cut passed, with its root");
        // Then the newer one.
        let r = n.tick(222, SelfTest::NotRun);
        assert_eq!(r.finalized, [(cut(6, 200).at, Finalized::Agreed)]);
        assert_eq!(r.passed, Some(final_cut(6, 200)));
    }
}

/// C: without root work in progress the driver passes S3's newest final cut, as before (a member one cut behind skips
/// to it).
#[test]
fn without_root_work_the_newest_final_cut_is_passed() {
    let mut n = node();
    n.agree.final_cut = Some(final_cut(5, 100));
    n.replica.verdicts = VecDeque::from([Finalized::NotReady]);
    let r = n.tick(120, SelfTest::NotRun);
    assert_eq!(r.finalized, [(cut(5, 100).at, Finalized::NotReady)]);
    n.agree.final_cut = Some(final_cut(6, 200));
    let r = n.tick(220, SelfTest::NotRun);
    assert_eq!(r.finalized, [(cut(6, 200).at, Finalized::Agreed)]);
}
