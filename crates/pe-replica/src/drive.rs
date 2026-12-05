//! The glue between S2 and S3 that pe-app's simulation tick runs (pe-seams ruling 3; docs/spec/app.md 3,
//! @engine-architect), meant to be the loop the harness's properties check too. pe-harness's `SeamNode` still runs its
//! own copy of it (seamnode.rs), which places no vote holds, until it moves to this driver (@harness-eng).
//!
//! It is written against the seam traits only ([`Replica`] and [`Agreement`]), so it does not depend on how either
//! is built. Messages, local input, S3's `tick` and pe-diverge stay outside it, in pe-app and in the harness. One
//! [`Driver::drive`] call, once per tick:
//! 1. **advances** the replica to `present` (every frame below it is simulated, with the entries held so far);
//! 2. **holds:** reconciles the replica's [`Replica::vote_holds`] with S3's `hold_votes_from` and
//!    `release_votes_from` (S2 v1.7), so S3 holds exactly the frames the replica lists now. It is level-triggered: a
//!    partial advance, a rollback that removed a commit, or a rebuilt replica never leaves a hold behind. No replica
//!    lists a hold today: since F3's C4 the author of a code commit votes on the old code's state instead
//!    (replica.md 5.4). The reconciliation stays for a version whose module a machine lacks at n >= 3 (runner.rs,
//!    replica.md 8.2), which is not built yet (@design-reviewer's nit on C4);
//! 3. **votes:** each cut S3 wants a root for gets `root_at_cut`, then `vote` with the caller's self-test verdict.
//!    A cut is voted on once; a revote after a repair is pe-diverge's, through the caller. A cut at or past a hold
//!    waits, unasked, until the hold is released;
//! 4. **finalizes:** when S3's final cut changed, or was not ready last time, it goes to `finalize`; one below the
//!    replica's last import ([`pe_seams::RerunStatus::below_import`], S2 v1.27) is skipped instead, as a height
//!    `final_cut()` jumps over: below the import no history of the replica's is left to compare (glue item, fault 2);
//! 5. **signs** (M2 F1): the replica's next frame signature due ([`Replica::sig_points_due`]) goes to S3's
//!    `sign_frame`, at most [`SIGNS_PER_SECOND`] a second at the rate in force ([`Driver::set_rate`]), so a member
//!    catching up never outruns the receivers' signature budget (@fable-reviewer's F1b Low and F1c M1).
//!
//! The driver keeps which cuts it voted on, which final cut it last finalized, and which holds it placed. The first
//! two are loop state, not simulation state: dropping them costs at most one repeated vote or `finalize`, which both
//! seams allow. The holds are not disposable: S3 counts them, so a driver must live as long as the agreement it
//! drives, as pe-app's simulation thread keeps both together.

use std::collections::BTreeSet;

use pe_seams::{Advance, Agreement, CutRef, FinalCut, Finalized, Frame, Hash, Replica, RootError, SelfTest, SigPoint};

/// (M2 F1) The most frame signatures this driver passes on a second: below pe-agree's refill for a sender's signature
/// budget, 4 a second (`pe_agree::sigs::SIG_REFILL_NS`), with a margin for arrival jitter, which can bunch two inside
/// one refill period. A member signing a re-run's or a settle's backlog spends its burst once, then keeps under the
/// refill.
pub const SIGNS_PER_SECOND: u64 = 3;

/// (M2 F1) The fewest frames between two frame signatures at `rate_hz`: a third of a second, rounded up (20 at 60 Hz,
/// 40 at 120 Hz, 10 at 30 Hz).
pub fn sign_gap(rate_hz: u32) -> u64 {
    u64::from(rate_hz.max(1)).div_ceil(SIGNS_PER_SECOND)
}

/// What one [`Driver::drive`] call did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DriveReport {
    pub advance: Advance,
    /// The cuts voted on, with the root sent.
    pub votes: Vec<(CutRef, Hash)>,
    /// The cuts S3 wanted a root for that the replica could not give one for yet.
    pub no_root: Vec<(CutRef, RootError)>,
    /// The cuts S3 wanted a root for that wait for a vote hold: at or past the earliest frame the replica holds.
    pub held_back: Vec<CutRef>,
    /// Each final cut passed to `finalize`, with what the replica found.
    pub finalized: Vec<(CutRef, Finalized)>,
    /// (C) The final cut passed to `finalize`, with its root: S3's `final_cut()`, or the older one whose root the
    /// replica still works on, passed again after S3's final cut moved on. Its verdict is compared against this cut's
    /// own root, which `final_cut()` no longer gives.
    pub passed: Option<FinalCut>,
    /// (M2 F1) The frame signature passed to `sign_frame`, if one was due.
    pub signed: Option<SigPoint>,
    /// Final cuts skipped, never passed to `finalize`: below the replica's last import (S2 v1.27, glue item, fault 2),
    /// each named once. Like a height `final_cut()` jumps over, it gets no verdict.
    pub skipped: Vec<CutRef>,
}

/// The loop's memory between ticks.
#[derive(Clone, Debug, Default)]
pub struct Driver {
    /// Cuts voted on and not yet final.
    voted: BTreeSet<CutRef>,
    /// The final cut last finalized with a verdict (not `NotReady`).
    finalized: Option<CutRef>,
    /// The vote holds this driver placed with S3, one per frame: the replica's `vote_holds()` at the last call.
    held: BTreeSet<Frame>,
    /// (M2 F1) The first present at which the next frame signature may be passed on.
    next_sign: Option<Frame>,
    /// (M2 F1) The rate in force ([`Self::set_rate`]); 60 Hz until set.
    rate_hz: Option<u32>,
    /// (C) The final cut last passed that answered `NotReady`: passed again while the replica works on its root.
    waiting: Option<FinalCut>,
}

impl Driver {
    pub fn new() -> Driver {
        Driver::default()
    }

    /// (M2 F1) The world's rate in force, which paces the frame signatures ([`sign_gap`]): the caller sets it before
    /// each call, or once if the rate never changes.
    pub fn set_rate(&mut self, rate_hz: u32) {
        self.rate_hz = Some(rate_hz);
    }

    /// One tick's S2/S3 glue, in the order of this module's doc. `self_test` is the verdict to publish with this
    /// tick's votes: `NotRun` unless pe-diverge asked for a self-test (divergence.md 5, step 2).
    pub fn drive(
        &mut self,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        present: Frame,
        self_test: SelfTest,
    ) -> DriveReport {
        let mut report = DriveReport { advance: replica.advance(present, agree), ..DriveReport::default() };

        // Vote holds, after the advance and before any vote: S3 holds exactly the frames the replica lists now.
        let want: BTreeSet<Frame> = replica.vote_holds().into_iter().collect();
        for &f in want.difference(&self.held) {
            agree.hold_votes_from(f);
        }
        for &f in self.held.difference(&want) {
            agree.release_votes_from(f);
        }
        self.held = want;
        let hold = self.held.first().copied();

        for cut in agree.wants_roots() {
            if self.voted.contains(&cut.at) {
                continue;
            }
            // A cut at or past a hold is not asked yet, and not marked: S3 need not leave it out of `wants_roots`,
            // and a vote refused for the hold would otherwise never be asked again once the hold is released.
            if hold.is_some_and(|h| cut.at.frame >= h) {
                report.held_back.push(cut.at);
                continue;
            }
            match replica.root_at_cut(&cut, agree) {
                Ok(root) => {
                    // A first vote is cast, or not votable (the cut went final meanwhile); either way this cut is
                    // not asked again. A revote after a repair is pe-diverge's, through its actions.
                    let _ = agree.vote(&cut.at, root, self_test);
                    self.voted.insert(cut.at);
                    report.votes.push((cut.at, root));
                }
                Err(e) => report.no_root.push((cut.at, e)),
            }
        }

        // C (v0.1.3, the 5-minute absence; @fable-reviewer): while the replica works on its root at the final cut this
        // driver last passed (`root_working`), that cut is passed again, though S3's final cut has moved on, so its
        // verdict, agreed or diverged, comes out here for `on_final` and the cut log, in order, before the newer cut
        // is asked. A far-behind member steps through the final cuts its work reaches, not a moving target.
        //
        // Fault 2 (glue item): a final cut below the replica's last import has no history of the replica's to compare
        // (its `finalize` answers `Damaged` there), so it is skipped, as a height `final_cut()` jumps over: never passed,
        // never waiting again, no verdict. What was imported is compared at the first final cut at or above it. Each
        // candidate is tested before the target is chosen, so a skipped waiting cut costs no tick (@fable-reviewer).
        let status = replica.rerun_status();
        let below = |fc: &FinalCut| status.below_import.is_some_and(|b| fc.cut.at.frame < b);
        let waiting = self.waiting.take();
        if let Some(w) = waiting.as_ref().filter(|w| below(w)) {
            report.skipped.push(w.cut.at);
        }
        let waiting = waiting.filter(|w| !below(w));
        let newest = match agree.final_cut().cloned() {
            Some(n) if below(&n) => {
                if self.finalized != Some(n.cut.at) && !report.skipped.contains(&n.cut.at) {
                    report.skipped.push(n.cut.at);
                }
                self.finalized = Some(n.cut.at);
                let height = n.cut.at.height;
                self.voted.retain(|c| c.height > height);
                None
            }
            n => n,
        };
        let target = match (waiting, newest) {
            (Some(w), Some(n)) if w.cut.at.height < n.cut.at.height && status.root_working == Some(w.cut.at.frame) => {
                Some(w)
            }
            (_, n) => n,
        };
        if let Some(fc) = target
            && self.finalized != Some(fc.cut.at)
        {
            let verdict = replica.finalize(&fc, agree);
            if verdict != Finalized::NotReady {
                self.finalized = Some(fc.cut.at);
                let height = fc.cut.at.height;
                self.voted.retain(|c| c.height > height);
            } else {
                self.waiting = Some(fc.clone());
            }
            report.finalized.push((fc.cut.at, verdict));
            report.passed = Some(fc);
        }

        if self.next_sign.is_none_or(|n| present >= n)
            && let Some(point) = replica.sig_points_due(agree.horizon(), 1, agree).into_iter().next()
        {
            agree.sign_frame(point);
            report.signed = Some(point);
            self.next_sign = Some(Frame(present.0 + sign_gap(self.rate_hz.unwrap_or(60))));
        }
        report
    }
}
