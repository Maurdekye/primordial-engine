//! The S2/S3 glue (src/drive.rs): the frame signatures' pacing. With fakes that log every call; no physics. (M2 F6
//! step 5: the votes and the vote holds went with the vote, and their rows with them. F6's cut retirement, slice 1:
//! the finalize step went too, and its rows with it.)

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pe_replica::{DriveReport, Driver};
use pe_seams::{
    Advance, AgreeEvent, AgreeStats, Agreement, Cut, CutImport, DomainId, Entry, EntryRef, EntrySource, Fault,
    FinalCut, Finalized, Frame, FrameClock, FrameView, GroupSel, Hash, HostTime, ImportError, Lane, LineId, MemberKey,
    Outcome, Outgoing, PeerId, PhysicsImage, Pos, Replica, RigTransform, RootError, Signature, SignedEntry,
    SubmitError, Tree, ViewCounters,
};

type Log = Arc<Mutex<Vec<String>>>;

fn note(log: &Log, s: impl Into<String>) {
    log.lock().unwrap().push(s.into());
}

struct Agree {
    log: Log,
    none: Vec<SignedEntry>,
}

impl EntrySource for Agree {
    fn entries_at(&self, _: Frame) -> Option<&[SignedEntry]> {
        Some(&self.none)
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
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
    pending: Vec<u64>,
    view: Arc<FrameView>,
    /// (M2 F1) The frame signatures due, oldest first: `sig_points_due` hands out the first `max`.
    due: VecDeque<pe_seams::SigPoint>,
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
        Finalized::Agreed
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
        agree: Agree { log: log.clone(), none: Vec::new() },
        replica: Rep { log: log.clone(), present: 0, pending: Vec::new(), view, due: VecDeque::new() },
        driver: Driver::new(),
        log,
    }
}

impl Node {
    fn tick(&mut self, present: u64) -> DriveReport {
        self.log.lock().unwrap().clear();
        self.driver.drive(&mut self.replica, &mut self.agree, Frame(present))
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

/// M2 F1: after `advance`, the replica's next frame signature due goes to S3's `sign_frame`, one at a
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
        let r = n.tick(8);
        assert_eq!(n.log(), ["replica.advance 8", "replica.sig_points_due 120", "agree.sign_frame 120"]);
        assert_eq!(r.signed, Some(point(120)));
        for present in 9..8 + gap {
            assert_eq!(n.tick(present).signed, None, "{rate:?}: at {present}, within {gap} frames");
        }
        assert_eq!(n.tick(8 + gap).signed, Some(point(240)));
        assert_eq!(n.tick(8 + 2 * gap).signed, Some(point(360)));
        assert_eq!(n.tick(8 + 3 * gap).signed, None, "nothing left due");
    }
}
