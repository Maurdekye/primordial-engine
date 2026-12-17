//! The glue between S2 and S3 that pe-app's simulation tick runs (pe-seams ruling 3; docs/spec/app.md 3,
//! @engine-architect), meant to be the loop the harness's properties check too. pe-harness's `SeamNode` still runs its
//! own copy of it (seamnode.rs), which places no vote holds, until it moves to this driver (@harness-eng).
//!
//! It is written against the seam traits only ([`Replica`] and [`Agreement`]), so it does not depend on how either
//! is built. Messages, local input, S3's `tick` and pe-diverge stay outside it, in pe-app and in the harness. One
//! [`Driver::drive`] call, once per tick:
//! 1. **advances** the replica to `present` (every frame below it is simulated, with the entries held so far);
//! 2. **finalizes:** when S3's final cut changed, or was not ready last time, it goes to `finalize`; one below the
//!    replica's last import ([`pe_seams::RerunStatus::below_import`], S2 v1.27) is skipped instead, as a height
//!    `final_cut()` jumps over: below the import no history of the replica's is left to compare (glue item, fault 2);
//! 3. **signs** (M2 F1): the replica's next frame signature due ([`Replica::sig_points_due`]) goes to S3's
//!    `sign_frame`, at most [`SIGNS_PER_SECOND`] a second at the rate in force ([`Driver::set_rate`]), so a member
//!    catching up never outruns the receivers' signature budget (@fable-reviewer's F1b Low and F1c M1).
//!
//! (M2 F6, step 5) The vote's two steps are gone with the vote: the holds (`Replica::vote_holds` against S3's
//! `hold_votes_from` and `release_votes_from`) and the votes (`wants_roots`, `root_at_cut`, `vote`).
//!
//! The driver keeps which final cut it last finalized: loop state, not simulation state. Dropping it costs at most one
//! repeated `finalize`, which the seam allows.

use pe_seams::{Advance, Agreement, CutRef, FinalCut, Finalized, Frame, Replica, SigPoint};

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
    /// The final cut last finalized with a verdict (not `NotReady`).
    finalized: Option<CutRef>,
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

    /// One tick's S2/S3 glue, in the order of this module's doc.
    pub fn drive(&mut self, replica: &mut dyn Replica, agree: &mut dyn Agreement, present: Frame) -> DriveReport {
        let mut report = DriveReport { advance: replica.advance(present, agree), ..DriveReport::default() };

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
