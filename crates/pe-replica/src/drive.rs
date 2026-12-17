//! The glue between S2 and S3 that pe-app's simulation tick runs (pe-seams ruling 3; docs/spec/app.md 3,
//! @engine-architect), meant to be the loop the harness's properties check too. pe-harness's `SeamNode` still runs its
//! own copy of it (seamnode.rs), which places no vote holds, until it moves to this driver (@harness-eng).
//!
//! It is written against the seam traits only ([`Replica`] and [`Agreement`]), so it does not depend on how either
//! is built. Messages, local input, S3's `tick` and pe-diverge stay outside it, in pe-app and in the harness. One
//! [`Driver::drive`] call, once per tick:
//! 1. **advances** the replica to `present` (every frame below it is simulated, with the entries held so far);
//! 2. **signs** (M2 F1): the replica's next frame signature due ([`Replica::sig_points_due`]) goes to S3's
//!    `sign_frame`, at most [`SIGNS_PER_SECOND`] a second at the rate in force ([`Driver::set_rate`]), so a member
//!    catching up never outruns the receivers' signature budget (@fable-reviewer's F1b Low and F1c M1).
//!
//! (M2 F6, step 5) The vote's two steps are gone with the vote: the holds (`Replica::vote_holds` against S3's
//! `hold_votes_from` and `release_votes_from`) and the votes (`wants_roots`, `root_at_cut`, `vote`). (F6's cut
//! retirement, slice 1) The finalize step went too: no source gives a final cut (`final_cut()` is `None` in every
//! live one), so it never passed one.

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
    /// F6: always empty, since no final cut is passed any more (the cut retirement's slice 1). Goes with pe-app's
    /// readers in slice 3, as do `passed` and `skipped`.
    pub finalized: Vec<(CutRef, Finalized)>,
    pub passed: Option<FinalCut>,
    /// (M2 F1) The frame signature passed to `sign_frame`, if one was due.
    pub signed: Option<SigPoint>,
    pub skipped: Vec<CutRef>,
}

/// The loop's memory between ticks.
#[derive(Clone, Debug, Default)]
pub struct Driver {
    /// (M2 F1) The first present at which the next frame signature may be passed on.
    next_sign: Option<Frame>,
    /// (M2 F1) The rate in force ([`Self::set_rate`]); 60 Hz until set.
    rate_hz: Option<u32>,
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
