//! The simulation thread (app.md 1, 3): one tick per frame. It never waits on rendering, the network or the API.
//!
//! [`Sim::tick`] runs app.md 3's steps in order: step 1 (the network inbox into agreement, once a transport is
//! wired: pe-net's runner through S4), step 2 (the local player's hands as pe-world inputs), step 3 (agreement's
//! time; its messages go out through the transport), step 4 (pe-replica's [`Driver::drive`], within the replica's
//! [`Budget`]), the draining half of step 5 (S3's events, counted until pe-diverge takes them) and step 6 (the
//! publish). Step 2's edit queue (pe-api), the Repair and Bulk lanes, and the rest of step 5 (pe-diverge's ordered
//! list and its actions) join as those crates land.
//!
//! [`spawn`] runs the loop on a thread of its own and does step 7: between ticks it waits until the next frame starts,
//! or until a [`Waker`] wakes it (the network inbox and the edit queue will hold one).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pe_api::queue::Receipt;
use pe_render::present::FrameSlot;
use pe_replica::{DriveReport, Driver};
use pe_seams::world_api::TxId;
use pe_seams::{
    Advance, AgreeEvent, Agreement, ChainId, Class, Cut, CutRef, EntryRef, Frame, FrameClock, FrameView, Hand,
    HandFeed, Health, HostTime, Lane, MemberKey, MoveFeed, MoveInput, NetEvent, ObjectId, Outcome, Pos, Replica,
    SelfTest, SimRate, SubmitError, Transport, ViewFlags, VoidReason,
};

use crate::clock::HostClock;
use crate::leave::{LeaveStatus, Leaving, ViewTime};
use crate::local::{self, Chain};
use crate::phases::{self, PhaseTimes, Timed};
use crate::stall;

/// The budget's need span ([`Budget::set_need_span`]) for the coalescer's window at `rate_hz`: the window in frames,
/// rounded up, plus a frame of slack for a tick that lands a frame late (@engine-architect's L1). Zero for no window.
fn need_span(window: Duration, rate_hz: u32) -> u64 {
    if window.is_zero() {
        return 0;
    }
    let ns = window.as_nanos().saturating_mul(u128::from(rate_hz));
    u64::try_from(ns.div_ceil(1_000_000_000)).unwrap_or(u64::MAX).saturating_add(1)
}

/// A swap's time on the simulation thread that counts as long ([`SimStats::swaps_long`]): two thirds of a 60 Hz frame.
pub const SWAP_LONG: Duration = Duration::from_micros(11_100);

/// (@ticket:primordial-engine/pe-app-don-t-tell-a-player-another-player-s-conn, @coordinator-opus's ruling 2026-12-12)
/// How long a member whose link dropped or went quiet must also go unheard on every path before the console says it
/// dropped: nothing signed by it taken directly, and none of its head announcements relayed by another member
/// (`Agreement::last_heard`; an author announces every 250 ms, so a member whose direct link is down but that still
/// plays through the others is heard at that pace). Four announcement periods, so one lost or late relayed
/// announcement says nothing; a real drop is told about 1 s later than the link event.
pub(crate) const DROP_GRACE: Duration = Duration::from_secs(1);

/// The replica's per-call budget (app.md 3; S2 v1.1), in simulated time. It is a local setting: it changes how fast the
/// replica catches up, never what it computes. It is the largest of:
/// - two frames at the world's rate (S2's floor): real time adds a frame per tick, and a budget of one frame never
///   catches up;
/// - the keep-up floor ([`Budget::at_present`]): the whole of what the last call needed to reach its present, rollback
///   included ([`Budget::called`]), plus the frames the frame clock's present advanced since, plus one
///   (@coordinator-opus, which replaced's advance plus one). The advance covers
///   ticks dearer than a frame period: a tick also takes messages in, signs the hand inputs and runs agreement, and
///   when that alone outlasts a period, real time gains several frames on each tick. Sized from stepping alone, the
///   budget then let a replica fall further behind every tick, though its frames were five times cheaper than real
///   time (@engine-architect's debug measurement). The last call's need covers late entries: a member whose entries
///   arrive `L` frames late on every frame rolls the replica back about `L` frames every tick, and a budget under
///   `L + 1` never reached the present again, so the view held for good (a 300 ms link froze it for a whole run,
///   @engine-architect's measurement, <notes>). The keep-up floor is capped at
///   [`Budget::KEEP_UP_CAP`] of stepping at the measured cost of a frame, and at [`Budget::MAX`]: a machine that
///   steps slower than real time, one back from a long stall, or one re-stepping more than that every tick, holds
///   and reports it, rather than making each tick longer than the last. With coalesced pose rollbacks
///   ([`crate::coalesce`]) the need is the largest of the calls whose present lies within the window's frames
///   ([`Budget::set_need_span`]): held changes go together once a window, so a tick's need is a frame or two and then
///   the whole held span, and the last call's alone would leave the release tick short of the present
///   (`late_entries_on_every_frame_...`);
/// - what the measured cost of a frame fits into a share of a frame period ([`Budget::observe`]), up to `MAX`.
#[derive(Clone, Debug)]
pub struct Budget {
    rate: SimRate,
    /// The share of a frame period one call may spend; 0 keeps this part of the budget at the floor.
    share: f64,
    /// The measured wall time of one frame, in nanoseconds, smoothed.
    cost_ns: Option<f64>,
    /// What the measured cost fits into the share, between S2's floor and `MAX`.
    fit: u64,
    /// The frame clock's present at the latest tick, the greatest seen ([`Budget::at_present`]).
    present: Option<Frame>,
    /// The keep-up floor before the cap ([`Budget::at_present`]); 0 before any tick.
    keep_up: u64,
    /// What the last call needed to reach its present, rollback included: the frames it stepped and re-stepped plus
    /// those it left short ([`Budget::called`]); 0 before any call.
    need: u64,
    /// The needs of the calls whose present lies within `need_span` frames of the newest, newest last, each with the
    /// present of its tick; at most [`Budget::NEEDS_KEPT`].
    needs: std::collections::VecDeque<(u64, Option<Frame>)>,
    need_span: u64,
    frames: u64,
    /// A test's fixed cost of one frame, which [`Budget::observe`] records in place of the wall time it is given
    /// ([`Budget::with_fixed_cost`]); `None` measures.
    fixed_cost: Option<Duration>,
}

impl Budget {
    /// S2's floor.
    pub const FLOOR_FRAMES: u64 = 2;
    /// Half a frame period: the tick also runs agreement, pe-diverge and the publish.
    pub const DEFAULT_SHARE: f64 = 0.5;
    /// The most simulated time one call is given, however cheap a frame is: twice `W_fg`.
    pub const MAX: Duration = Duration::from_secs(4);
    /// The most stepping the keep-up floor asks of one call, at the measured cost of a frame (@coordinator-opus): uncapped, a 10 s stall would become one 600-frame tick that sends no votes or timeouts.
    pub const KEEP_UP_CAP: Duration = Duration::from_millis(100);
    /// The most calls' needs kept for the need span, whatever the tick rate.
    pub const NEEDS_KEPT: usize = 256;

    /// The fixed cost a frame this budget charges, if any ([`Budget::with_fixed_cost`]).
    pub fn fixed_cost(&self) -> Option<Duration> {
        self.fixed_cost
    }

    pub fn new(rate: SimRate) -> Budget {
        Budget::with_share(rate, Budget::DEFAULT_SHARE)
    }

    pub fn with_share(rate: SimRate, share: f64) -> Budget {
        let floor = Budget::FLOOR_FRAMES;
        let share = share.max(0.0);
        Budget {
            rate,
            share,
            cost_ns: None,
            fit: floor,
            present: None,
            keep_up: 0,
            need: 0,
            needs: std::collections::VecDeque::new(),
            need_span: 0,
            frames: floor,
            fixed_cost: None,
        }
    }

    /// Use a fixed cost per frame so a test can exercise the budget independently of machine load.
    #[cfg(test)]
    pub fn with_fixed_cost(mut self, per_frame: Duration) -> Budget {
        self.fixed_cost = Some(per_frame);
        self
    }

    /// The keep-up floor takes the largest need of the calls whose tick's present lies within `frames` of the newest
    /// (0: the calls at the newest present, the last call's alone at one tick a frame): the coalescer's window in
    /// frames ([`crate::coalesce`]), whose held rollbacks come due together once a window.
    pub fn set_need_span(&mut self, frames: u64) {
        self.need_span = frames;
        self.trim_needs();
    }

    fn trim_needs(&mut self) {
        let newest = self.present.map_or(0, |p| p.0);
        let low = newest.saturating_sub(self.need_span);
        while self.needs.len() > Budget::NEEDS_KEPT
            || self.needs.front().is_some_and(|&(_, at)| at.is_some_and(|f| f.0 < low))
        {
            self.needs.pop_front();
        }
    }

    /// The budget in frames.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// The measured wall time of one frame, smoothed; `None` until a call has stepped a frame. A frame period over it
    /// is stepping's margin over real time: below 1, a replica that falls behind never catches up.
    pub fn cost(&self) -> Option<Duration> {
        self.cost_ns.map(|ns| Duration::from_nanos(ns as u64))
    }

    /// The budget in simulated time, rounded down to the nanosecond, so that `SimRate::frames` gives back
    /// [`Budget::frames`] exactly.
    pub fn current(&self) -> Duration {
        let ns = u128::from(self.frames) * 1_000_000_000 / u128::from(self.rate.hz());
        Duration::from_nanos(u64::try_from(ns).unwrap_or(u64::MAX))
    }

    /// Records that `frames` frames took `spent` of wall time. Returns the new budget when it changed.
    pub fn observe(&mut self, frames: u64, spent: Duration) -> Option<Duration> {
        if frames == 0 {
            return None;
        }
        let spent = self.fixed_cost.map_or(spent, |c| c * u32::try_from(frames).unwrap_or(u32::MAX));
        let per = spent.as_nanos() as f64 / frames as f64;
        let cost = self.cost_ns.map_or(per, |c| c + (per - c) / 8.0);
        self.cost_ns = Some(cost);
        let period_ns = 1e9 / f64::from(self.rate.hz());
        // A float-to-integer cast saturates, so a frame that costs nothing gives the most.
        let fit = (self.share * period_ns / cost.max(1.0)) as u64;
        self.fit = fit.clamp(Budget::FLOOR_FRAMES, self.max_frames());
        self.settle()
    }

    /// Records the frame clock's present at a tick, before the replica is driven (app.md 3). The budget is then at
    /// least the whole of what the last call needed ([`Budget::called`]) plus the frames present advanced since, plus
    /// one: a replica whose frames are cheaper than a period then gains at least a frame on real time every tick,
    /// whatever else the tick costs, and late entries, which roll a replica back about as far on every tick, never
    /// keep it from the present. What the last call needed bounds what is left of it, so this asks for no less than
    /// reaching the present takes, and the replica stops there. The first tick, and a present that moved backwards,
    /// count as no advance. Returns the new budget when it changed.
    pub fn at_present(&mut self, present: Frame) -> Option<Duration> {
        let advanced = |at: Option<Frame>| at.map_or(0, |last| present.0.saturating_sub(last.0));
        // Each call of the window with the frames present advanced since its tick: a release a whole window ago has
        // a window's frames more to re-step now. With a window of one, the last call's need and the advance since.
        let window = self.needs.iter().map(|&(need, at)| need.saturating_add(advanced(at))).max();
        let need = window.unwrap_or(0).max(self.need.saturating_add(advanced(self.present)));
        self.present = Some(self.present.map_or(present, |last| last.max(present)));
        self.keep_up = need.saturating_add(1);
        self.settle()
    }

    /// Records what a call did, after the replica is driven: `frames` stepped and re-stepped, and `short` of its
    /// present still to step (S2's `frame()` is the re-simulation frontier, so after a partial re-simulation that is
    /// what is left of it). The next tick's keep-up floor asks for at least their sum again ([`Budget::at_present`]).
    pub fn called(&mut self, frames: u64, short: u64) {
        self.need = frames.saturating_add(short);
        self.needs.push_back((self.need, self.present));
        self.trim_needs();
    }

    /// The keep-up floor's cap in frames: [`Budget::KEEP_UP_CAP`] of stepping at the measured cost, between S2's floor
    /// and `MAX`. With no frame measured yet there is no cost to size it by, so it stays at S2's floor.
    pub fn keep_up_cap(&self) -> u64 {
        let Some(cost) = self.cost_ns else { return Budget::FLOOR_FRAMES };
        // A float-to-integer cast saturates, so a frame that costs nothing gives the most.
        let fit = (Budget::KEEP_UP_CAP.as_nanos() as f64 / cost.max(1.0)) as u64;
        fit.clamp(Budget::FLOOR_FRAMES, self.max_frames())
    }

    fn max_frames(&self) -> u64 {
        self.rate.frames(Budget::MAX)
    }

    fn settle(&mut self) -> Option<Duration> {
        let keep_up = self.keep_up.min(self.keep_up_cap());
        let frames = self.fit.max(keep_up).clamp(Budget::FLOOR_FRAMES, self.max_frames());
        (frames != self.frames).then(|| {
            self.frames = frames;
            self.current()
        })
    }
}

/// What the simulation thread counts. [`SimThread::stop`] returns it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimStats {
    pub ticks: u64,
    /// Ticks before frame 0, while the clock converges.
    pub before_frame_0: u64,
    /// Frame views published. A tick that left the replica's view as it was publishes nothing.
    pub published: u64,
    /// Times the replica fell behind the present (`Advance::caught_up` false). Meanwhile the view is the newest frame
    /// it completed (S2 v1.10).
    pub holds: u64,
    /// The longest hold, in ticks.
    pub longest_hold: u64,
    /// (M2 F6) Desync episodes (pe-diverge's: from this machine's first pair out of step by frame signatures until it
    /// has none, divergence.md 3-5), and those that ended; copied from pe-diverge each tick.
    pub desync_episodes: u64,
    pub desync_episodes_ended: u64,
    /// pe-agree's re-cast votes (S3's `AgreeStats::recasts`).
    pub recasts: u64,
    /// Messages from the network that agreement took (step 1).
    pub received: u64,
    /// Messages agreement refused as a peer's fault (step 1): counted, never fatal.
    pub refused: u64,
    /// Messages on lanes this loop does not route: Pose (the display), and Repair when no pe-diverge runs
    /// ([`Sim::with_diverge`]).
    pub unrouted: u64,
    /// Bulk-lane messages the blob transport took, and those it refused as a peer's fault (step 1; blobs.md 4):
    /// counted, never fatal. `blobs` is its own count, read at each tick's end.
    pub bulk_in: u64,
    pub bulk_refused: u64,
    pub blobs: pe_blobs::Stats,
    /// Protocol-lane messages the network hook took as pe-app's own, the join's (step 1; [`NetHook::claim`]).
    pub app_in: u64,
    /// The hook's entries (the inviter's `Admit`) agreement took into this member's chain, and those it refused
    /// (step 2; [`NetHook::take_entry`]).
    pub hook_entries: u64,
    pub hook_entries_refused: u64,
    /// (M2 F5 D) History fetches started and finished, and the longest one, ns, from its start to its re-run's swap.
    /// The world keeps reacting meanwhile (A4, the user's C5 (b)); F6's row 5 reads the span and the ticks here.
    pub history_fetches: u64,
    pub history_done: u64,
    pub history_longest_ns: u64,
    /// (M2 F5) Image asks this member took as a donor (row 5 reads the ticks that took one: a hold's job starts there).
    pub image_asks: u64,
    /// (M2 F6 E) Image asks this member answered, served or refused (row 5 reads these ticks too: a pending hold's
    /// answer is served there).
    pub image_answers: u64,
    /// (S1) Of those, the asks answered `NotYet` (the backup-import red: a donor that can't serve yet said so).
    pub image_not_yets: u64,
    /// (M2 F5) The frame of the signed image this member's join imported (row 5 reads it).
    pub join_image_at: Option<Frame>,
    /// (Join alignment A1, C4 (b)) This joiner's own `Admit` sent: with its image asks, and to each linked member
    /// with its first actions (@fable-reviewer's guard on the wiring).
    pub own_admits_sent: u64,
    /// Repair-lane messages pe-diverge took, and those it refused as a peer's fault (step 1): counted, never fatal.
    pub repair_in: u64,
    pub repair_refused: u64,
    /// Repair-lane messages pe-diverge made that went to the transport (step 5); with no transport they count in
    /// `unsent`.
    pub repair_out: u64,
    /// pe-diverge's self-tests (step 5): run, and those whose digest differed from start-up's.
    pub self_tests: u64,
    pub self_tests_failed: u64,
    /// Self-tests, the start-up one included, that found this thread's floating-point mode other than the default and
    /// reset it first (pe-physics `SelfTestDigest::mode_reset`): their digests are still the default mode's.
    pub self_test_mode_resets: u64,
    /// Self-tests reported `Failed` because `--inject-fault-at`'s fault fired here ([`crate::fault`]), whatever their
    /// digest: those with a different digest also count in `self_tests_failed`.
    pub self_tests_injected: u64,
    /// Fault bundles handed to the I/O thread, and those dropped because its queue was full or there is no writer.
    pub bundles: u64,
    pub bundles_dropped: u64,
    /// (M2 F6) Worlds pe-diverge asked to take (a desync's step 2 or 3), fetched as history: started, and those whose
    /// fetch failed with every member asked.
    pub takes: u64,
    pub takes_failed: u64,
    /// (M2 S1) Catch-ups ([`Sim::catch_up`]): a late entry's re-run stalled (its copy at most 1.25x real time), so a
    /// signed image above its copy was taken as its base: started, and those whose fetch or re-run failed.
    pub catchups: u64,
    pub catchups_failed: u64,
    /// (S1) Frame signatures two members signed differently below a newer frame they agree on
    /// (`crate::desync::Desync::late_mismatches`). Should be 0: S1's checker fails a run where it isn't.
    pub sig_late_mismatches: u64,
    /// pe-diverge's own counters (divergence.md 7), copied in when the simulation thread ends, so its exit line
    /// carries them ([`Sim::diverge_counters`] reads them live); default while none runs.
    pub diverge: pe_diverge::Counters,
    /// The transport's events (links, join requests), each passed to the net-event hook if one is set.
    pub net_events: u64,
    /// Links that went down (S4's `LinkDown`), and links pe-net lost for good (its `Lost`, transport.md 6.5: a close,
    /// or a redial that ran out).
    pub links_down: u64,
    pub links_lost: u64,
    /// Messages agreement made that went to the transport (step 3).
    pub sent: u64,
    /// Messages agreement made that had nowhere to go: no transport is wired (a world alone).
    pub unsent: u64,
    /// S3's events, drained each tick (step 5).
    pub events: u64,
    /// The local player's hand inputs agreement took, and those it refused (step 2).
    pub inputs: u64,
    pub inputs_refused: u64,
    /// The local player's locomotion samples step 2 read from the move feed ([`Sim::with_moves`]), one per frame it
    /// read the hands at, and the frames the feed had none (no headset and no desktop movement). Both 0 without a
    /// feed. The Move entry (locomotion L3) is made from the sample.
    pub moves_sampled: u64,
    pub moves_absent: u64,
    /// (Domain browser M2, B3) The `Away` entries agreement took: one each time this member stops being present here
    /// (Travel, or a domain connected in the background from its start), once it has a body.
    pub aways: u64,
    /// The local player's `Move` entries (locomotion L3): those agreement took, those it refused, and the frames a
    /// backlog or a standing stamp thinned one with no jump pressed since the last sent.
    pub moves_sent: u64,
    pub moves_refused: u64,
    pub moves_thinned: u64,
    /// Frames whose hand inputs step 2 held back. Always 0 since F3's S1 (hands are never held); kept so logs from
    /// before it compare.
    pub hands_paced: u64,
    /// Frames whose pose-only hand entries step 2 left out while agreement reported this member backlogged. Always 0
    /// since v0.1.3 P2-2 (every frame's poses are signed); kept so logs from before it compare.
    pub hands_floor_thinned: u64,
    /// A member that can't keep real time (divergence.md 4.6, [`crate::slow`]): resyncs started, the time spent
    /// slow, and the largest lag behind the clock, in ms. The lag is the shown world's age.
    pub resyncs_started: u64,
    pub slow_ms: u64,
    pub lag_max_ms: u64,
    /// The same two for where the replica is stepping, the present less its frame, as the slow watch measured before
    /// divergence.md 4.6 took the shown world's age: a rollback's re-simulation counts here. A diagnostic: the outage
    /// tests' lead allowances are fitted to it (K4's A/B of 20 blackouts; @coordinator-opus).
    pub stepping_slow_ms: u64,
    pub stepping_lag_max_ms: u64,
    /// Late-entry re-runs (replica.md, P5): jobs whose copy ran at most 1.25x real time (the status line says so
    /// while it runs, and a catch-up takes a newer image as its base, `catchups`), and the longest a job has run so
    /// far, in ms of live frames.
    pub rerun_stalls: u64,
    pub rerun_age_max_ms: u64,
    /// Catch-up samples taken with a job's copy held at a live line that trails the present (`RerunStatus::capped`):
    /// never counted as stalls; nonzero says this machine's live line trails the present.
    pub rerun_capped: u64,
    /// The re-runs' backstop counts (replica.md, P4): cuts stranded at the swap's check and sent to rung 2, and the
    /// fold's restarts from a tail state with no mark after a swap. Each nonzero one is a bug to report.
    pub rerun_stranded: u64,
    pub rerun_fold_fallbacks: u64,
    /// Cuts stranded about 4 s with the run still short (`RerunStatus::stranded_alone`): to look at if nonzero.
    pub rerun_stranded_alone: u64,
    /// The re-sim frame budget's swaps (replica.md 4.4): re-run jobs' swaps installed, the longest one's time on the
    /// simulation thread in microseconds, and those over [`SWAP_LONG`] (the trigger for moving the swap's check off
    /// this thread, @ticket:primordial-engine/re-sim-swap-check-rows-write-and-root-off-the-li).
    pub swaps: u64,
    pub swap_us_max: u64,
    pub swaps_long: u64,
    /// (M2 F1) Frame signatures this member passed to agreement, and what kept its own signature frames from being
    /// signed (S2 v1.22's `sig_counts`): frames passed without a record, records dropped for a root that can't be had,
    /// set roots refused. The three counts are 0 in an ordinary session; a nonzero one is a finding to report.
    pub sig_signed: u64,
    pub sig_unrecorded: u64,
    pub sig_dropped: u64,
    pub sig_wrong_set: u64,
    /// Entries agreement voided (`AgreeEvent::Voided`, any reason): this member's own, actions it made that never
    /// happen, and the other members'. A void of an entry already out of the view changes nothing on screen and writes
    /// no rollback line, so these and the log's `voids:` line are its only trace (@diverge-eng, K4's
    /// R3').
    pub voided_own: u64,
    pub voided_others: u64,
    /// `HandMode` entries step 2 sent for the console's `hand-mode` ([`crate::handfeel`]), and those agreement
    /// refused.
    pub hand_modes: u64,
    pub hand_modes_refused: u64,
    /// Edits step 2 took from pe-api's queue that agreement took, and those it refused (app.md 3.1).
    pub edits: u64,
    pub edits_refused: u64,
    pub votes: u64,
    pub finalized: u64,
    /// (M2 F6) The settled frame at the latest tick: agreement's horizon h, every frame below it holding every present
    /// member's entries (no vote any more; it replaces `finalized` as "the session confirms").
    pub settled: Option<Frame>,
    /// Final cuts the driver skipped below this replica's last import (S2 v1.27, glue item, fault 2): no history of
    /// this machine's there to compare, so no verdict, as for a height `final_cut()` jumps over.
    pub finals_skipped: u64,
    /// This member's `Leave` submissions agreement refused (app.md 4): each is tried again at the next tick.
    pub leave_refused: u64,
    /// (@engine-architect's ruling 2026-12-10) The departures this member's inviter wrote for admitted joiners that
    /// cancelled ([`crate::join::AppMsg::JoinCancelled`]), as the network hook counts them.
    pub join_departures: u64,
    /// Stamp-ahead's lead at the latest tick, in frames (app.md 3.2).
    pub lead: u64,
    /// The largest lead so far, and the longest drain of a surplus, in frames (@coordinator-opus).
    pub largest_lead: u64,
    pub longest_drain: u64,
    /// Hand poses not sent because the frame's stamp stood still while the lead shed (app.md 3.2).
    pub poses_thinned: u64,
    /// Hand poses not sent because the hand was past its body's reach (`local::body_pose`, 4 m on an axis): seconds of
    /// a tracked hand with no entry that aren't a hold (friend-test K4; the trace's `out_of_reach=`).
    pub hands_out_of_reach: u64,
    /// The deliberate slowdown (`--slow-frame`, crate::slowframe) at the latest tick, ms a frame (0 when stopped or not
    /// armed), and the simulated frames that waited it out so far, on every thread that simulates (a `replay` run with
    /// the slowdown on adds its own): a run slowed on purpose says so in its end line.
    pub slow_frame_ms: u32,
    pub slowed_frames: u64,
    /// Frames stamp-ahead's speed test found a hand moving, so the lead shed at most one frame in 11 (app.md 3.2).
    pub moving_frames: u64,
    /// B's shown present (app.md 3, [`crate::shown`]): how far ahead of the present it ran at the latest tick, and the
    /// most, in frames; and the ticks it ran ahead at all (an XR session drawing).
    pub shown_ahead: u64,
    pub largest_shown_ahead: u64,
    pub ticks_shown_ahead: u64,
    /// Where the thread's time went, step by step ([`crate::phases`]): wall time on this machine.
    pub phases: PhaseTimes,
    /// The coalesced pose rollbacks ([`crate::coalesce`]): changes held, let go together, rolled back at once, and
    /// raised to a final cut.
    pub coalesce: crate::coalesce::CoalesceStats,
    /// What the replica's replays cost (pe_replica::costs), at the run's end, if the probe was armed
    /// ([`crate::world::arm_cost_probe`], or [`Sim::with_cost_probe`]).
    pub replay_costs: Option<pe_replica::ReplayCostSummary>,
    /// The local player's grasps, left hand then right (app.md 3.1 step 2).
    pub hands: [HandStats; 2],
    /// Rollbacks whose cause step 5 noted ([`Sim::note_rollback`]): one line each in the cut log (1.11).
    pub rollback_lines: u64,
    /// The deepest rollback of the run, in frames: the most any published view's `counters.deepest_rollback` read
    /// (the plan's "measured and reported": the deepest rollback).
    pub deepest_rollback: u64,
    /// The finality lag at the end of each tick once a cut is final: the clock's present frame minus the final cut's
    /// frame.
    /// About how long an action taken now takes to become final (the plan's "how long before an action is final").
    pub final_lag: FinalLag,
}

/// A distribution of the finality lag, in frames ([`SimStats::final_lag`]): exact below [`FinalLag::EXACT`] frames,
/// one bucket above. Its `Debug` prints the summary the end line needs, not the buckets.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct FinalLag {
    n: u64,
    sum: u64,
    max: u64,
    counts: Vec<u64>,
}

impl FinalLag {
    /// Lags counted one by one; anything larger shares the top bucket.
    pub const EXACT: u64 = 1024;

    pub fn record(&mut self, lag: u64) {
        if self.counts.is_empty() {
            self.counts = vec![0; Self::EXACT as usize + 1];
        }
        self.n += 1;
        self.sum = self.sum.saturating_add(lag);
        self.max = self.max.max(lag);
        self.counts[lag.min(Self::EXACT) as usize] += 1;
    }

    /// Ticks sampled.
    pub fn samples(&self) -> u64 {
        self.n
    }

    pub fn mean(&self) -> f64 {
        if self.n == 0 { 0.0 } else { self.sum as f64 / self.n as f64 }
    }

    pub fn max(&self) -> u64 {
        self.max
    }

    /// The smallest lag at or below which a fraction `q` of the samples lie; [`FinalLag::EXACT`] stands for any lag at
    /// or above it. 0 with no samples.
    pub fn quantile(&self, q: f64) -> u64 {
        let need = (q.clamp(0.0, 1.0) * self.n as f64).ceil() as u64;
        let mut seen = 0;
        for (lag, c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= need.max(1) {
                return lag as u64;
            }
        }
        0
    }
}

impl std::fmt::Debug for FinalLag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "FinalLag {{ ticks: {}, mean: {:.1}, p99: {}, max: {} }}",
            self.n,
            self.mean(),
            self.quantile(0.99),
            self.max
        )
    }
}

/// One hand's grasps (app.md 3.1 step 2; @coordinator-opus's ruling on the pick): its `engaged` edges as sent, the
/// grabs and releases they sent, and the grabs' outcomes as the newest view tells them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HandStats {
    /// `engaged` edges sent: false to true (a close), true to false (an open).
    pub closes: u64,
    pub opens: u64,
    /// `Grab`s agreement took at a close, and `Release`s at an open; of those, the `Throw`s, which carried the velocity
    /// the hand gave the object at the real opening (world-model.md 8.1).
    pub grabs: u64,
    pub releases: u64,
    pub throws: u64,
    /// Objects this hand handed over at its open to the other, still-closed hand (two-hand holds), by a `Grab` that
    /// hand made instead of a release; those grabs are counted in the other hand's `grabs`.
    pub handovers: u64,
    /// The grabs applied, and those that weren't, by reason: a refusal's `Reason` (`Held`, `OutOfReach`, `Cooldown`,
    /// ...), or `Dropped` or `Unknown` for a voided entry or an unknown verdict. A grab no view has stepped yet is in
    /// neither.
    pub grabs_applied: u64,
    pub grabs_refused: BTreeMap<String, u64>,
}

/// Step 2's grasp questions (app.md 3.1), answered from the replica's present world: pe-world's pick and claims.
struct WorldGrasps<'a> {
    replica: &'a dyn Replica,
    /// A test's pinned picks ([`PickPins`]).
    #[cfg(test)]
    pins: Option<&'a PickPins>,
    /// A test's skewed picks ([`Sim::with_pick_skew`]).
    #[cfg(test)]
    skew: bool,
}

impl local::Grasps for WorldGrasps<'_> {
    fn pick(&self, author: MemberKey, hand: ObjectId, target: Pos, now: Frame) -> Option<ObjectId> {
        let pick = || {
            let world = crate::api::snapshot_of(self.replica)?;
            let pick = world.pick_grab(now, author, hand, target);
            // A skewed pick chooses another object in reach (5 cm aside), or nothing: the slower run of a contended
            // machine, made the same every time (`physics_workers_trial`'s red control).
            #[cfg(test)]
            if self.skew {
                let aside =
                    [[0.05, 0.0, 0.0], [-0.05, 0.0, 0.0], [0.0, 0.0, 0.05], [0.0, 0.0, -0.05], [0.0, -0.05, 0.0]];
                let other = (aside.iter())
                    .filter_map(|d| target.checked_add(pe_seams::Offset(*d)).ok())
                    .filter_map(|t| world.pick_grab(now, author, hand, t))
                    .find(|o| Some(*o) != pick);
                println!("SKEW pick at frame {}: {pick:?} -> {other:?}", now.0);
                return other;
            }
            pick
        };
        #[cfg(test)]
        if let Some(pins) = self.pins {
            return pins.pick(author, hand, now, pick);
        }
        pick()
    }

    fn held(&self, hand: ObjectId, now: Frame) -> Vec<ObjectId> {
        crate::api::snapshot_of(self.replica).map_or_else(Vec::new, |s| s.held_by_hand(hand, now))
    }
}

/// A test's picks, recorded on a first run and repeated on the next ones (`physics_workers_trial`). A pick reads the
/// replica's present world, how far it has stepped, so a slower run can pick from another prediction. In a session
/// that is fine: the pick becomes a `Grab` entry that every member applies. A test that compares runs needs every run
/// to send the same entries, so it pins the first run's picks.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct PickPins {
    /// Set after the first run: picks repeat what it recorded.
    pub(crate) repeat: AtomicBool,
    /// Each pick by (author, hand, frame).
    pub(crate) picks: std::sync::Mutex<BTreeMap<(MemberKey, ObjectId, u64), Option<ObjectId>>>,
}

#[cfg(test)]
impl PickPins {
    fn pick(
        &self,
        author: MemberKey,
        hand: ObjectId,
        now: Frame,
        pick: impl FnOnce() -> Option<ObjectId>,
    ) -> Option<ObjectId> {
        let key = (author, hand, now.0);
        let mut picks = self.picks.lock().expect("the pinned picks");
        if self.repeat.load(Ordering::SeqCst) {
            // A pick the first run never made (its close came at another frame) grabs nothing here either.
            picks.get(&key).copied().flatten()
        } else {
            *picks.entry(key).or_insert_with(pick)
        }
    }
}

/// How a `Grab` fared in a view's record: `None` if applied, else the reason's name.
fn grab_fate(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Applied { .. } => None,
        Outcome::Refused { reason, .. } => {
            let name = format!("{reason:?}");
            Some(name.split([' ', '{', '(']).next().unwrap_or_default().to_string())
        }
        Outcome::Dropped { .. } => Some("Dropped".into()),
        Outcome::Unknown { .. } => Some("Unknown".into()),
    }
}

/// `view` with each of `objects` (sorted) marked `RELEASED_LOCAL`.
fn released_local(view: &FrameView, objects: &[ObjectId]) -> FrameView {
    let mut v = view.clone();
    for o in &mut v.objects {
        if objects.binary_search(&o.id).is_ok() {
            o.flags = o.flags.with(ViewFlags::RELEASED_LOCAL);
        }
    }
    v
}

/// The time since `mark`, which moves to now: one step's share of a tick.
fn lap(mark: &mut Instant) -> u64 {
    let now = Instant::now();
    let d = phases::nanos(now - *mark);
    *mark = now;
    d
}

/// (S1 finding 3; texts @coordinator-opus's, 2026-12-15) What the player is told, and what the status line keeps up,
/// while this machine catches up from another player's copy of the world because its replica lost a late action's
/// re-run (`RerunStatus::lost_since`: the action reached further back than this machine keeps, in memory or on disk,
/// or its re-run failed). Its world lacks that action, so it takes a signed image that holds it
/// ([`Sim::catch_up_lost`]).
pub const LOST_NOTICE: &str =
    "A late action from another player couldn't be replayed here. Catching up from another player's copy of the world.";
pub const LOST_STATUS: &str = "Catching up from another player's copy of the world";
/// (S1 finding 3) Why this machine's pairs go out of sync once [`LOST_TAKES`] catch-ups failed: said with the desync's
/// notice ([`crate::desync::Desync::set_reason`]), and pe-diverge repairs it from there.
pub const LOST_GAVE_UP: &str = "couldn't catch up from another player's copy of the world. Repairing it as out of sync";
/// (S1 finding 3) Told once when a re-run is lost with no other member present: nobody holds a world to catch up
/// from, so this machine's world goes on without that action.
pub const LOST_ALONE: &str = concat!(
    "A late action from another player couldn't be replayed here, and no one else is here to catch up from, ",
    "so it's lost."
);
/// How long a lost re-run's catch-up may take before the player is told ([`LOST_NOTICE`]): a quick one says nothing
/// (@engine-architect).
const LOST_SHOWN_AFTER_NS: i64 = 3_000_000_000;
/// (S1 finding 3; @engine-architect's bound, ruled by @coordinator-opus) Failed catch-ups for a lost re-run before this
/// machine gives that frame up (`Agreement::give_up_hole`): its pairs then read out of sync, and pe-diverge repairs it.
/// One take already asks every present holder in turn, so this is three rounds, about 20-30 s with the back-off.
pub const LOST_TAKES: u32 = 3;
/// (S1 finding 3) A lost re-run's catch-up asks for an image only once the settled frame h is within this of the
/// present: below that, h is still climbing through a backlog, and its frame is past what a donor serves. A donor
/// serves images only from its replica's tail, a few seconds back (its keyframe ring and `T_keep`), never from as far
/// back as agreement's `keep_s`; just after a return both donors refused such an ask `NotHeld` (@neon-reviewer's
/// trace).
const LOST_ASK_TRAIL: Duration = Duration::from_secs(5);
/// (S1 finding 3, @engine-architect's Medium) The longest a lost re-run's catch-up waits for h to come within
/// [`LOST_ASK_TRAIL`]: past it, it asks at the plain bound anyway, so a settled frame a thin link holds back can't keep
/// it from trying (refusals then count as tries, and [`LOST_TAKES`] gives up to pe-diverge).
const LOST_ASK_WAIT: Duration = Duration::from_secs(30);

pub const SPILL_NOTICE: &str = "A late action reached further back than this machine still keeps, so this game may need to re-sync with the other players.";

/// `view` published again with only its health changed: a publication with nothing new since the last (S5): no
/// changes, effects, retractions, activations, hits or counters, and no object marked `CORRECTED`, since those were
/// the last publication's (@engine-architect's and @design-reviewer's Lows on 785ab327).
fn health_only(view: &FrameView, health: Health) -> FrameView {
    let mut v = FrameView {
        health,
        changes: Vec::new(),
        effects: Vec::new(),
        retracted: Vec::new(),
        activations: Vec::new(),
        activations_retracted: Vec::new(),
        hits: Vec::new(),
        hits_from: None,
        heads: Vec::new(),
        counters: pe_seams::ViewCounters::default(),
        ..view.clone()
    };
    for o in &mut v.objects {
        o.flags = pe_seams::ViewFlags(o.flags.0 & !pe_seams::ViewFlags::CORRECTED.0);
    }
    v
}

/// The simulation thread's state: agreement, the replica and the loop around them.
pub struct Sim {
    agree: Box<dyn Agreement>,
    replica: Box<dyn Replica>,
    clock: Arc<dyn FrameClock>,
    slot: Arc<FrameSlot>,
    driver: Driver,
    /// The coalesced pose rollbacks ([`crate::coalesce`]).
    coalesce: crate::coalesce::Coalesce,
    /// The replay-cost probe its replica measures into, if any (`SimStats::replay_costs`).
    cost_probe: Option<pe_replica::CostProbe>,
    budget: Budget,
    /// The verdict this tick's votes carry: `NotRun` until pe-diverge asks for a self-test.
    self_test: SelfTest,
    /// pe-diverge (step 5, [`Sim::with_diverge`]): detection and repair. `None` runs none, so a desync stands.
    diverge: Option<crate::diverge::DivergeLoop>,
    /// (M2 F6) A world pe-diverge asked to take, waiting for the rollback floor to pass the desync's frame
    /// ([`Sim::take_bound`]): the members to ask, and that frame.
    take_waiting: Option<crate::diverge::Take>,
    /// (M2 S1) No catch-up starts before this: a failed one's back-off ([`CATCHUP_RETRY`]).
    catchup_retry: Option<HostTime>,
    /// (S1 finding 3) A lost re-run's catch-up ([`Sim::catch_up_lost`]).
    lost_catchup: Option<LostCatchup>,
    published: Option<Arc<FrameView>>,
    /// The time and local rig of the view published before `published` (locomotion L3): a throw adds the rig's motion
    /// at the hand between the two.
    rig_before: Option<(HostTime, pe_seams::RigTransform)>,
    /// What each active script does here, as last logged (crate::scripts). In a cell: pe-api's feed reads the sim
    /// behind a shared borrow.
    scripts: std::cell::RefCell<crate::scripts::ScriptWatch>,
    /// The replica's view behind `published`: `published` is a copy with the composed health while a split is open.
    source_view: Option<Arc<FrameView>>,
    /// Ticks into the current hold.
    hold: Option<u64>,
    stats: SimStats,
    /// The local player: this member's chain, and the hands step 2 reads. `None` runs no local input.
    local: Option<Local>,
    /// The frame step 2 last submitted the local player's inputs for.
    input_frame: Option<Frame>,
    /// The stamp of the last frame's inputs: a frame whose stamp equals it thins its poses (app.md 3.2).
    input_stamp: Option<Frame>,
    /// Stamp-ahead (app.md 3.2, [`crate::stamp`]): the lead this member's own entries are stamped ahead by, fed each
    /// tick from the other members' lateness reports (S3 v1.8). `None` stamps them at the present.
    lead: Option<crate::stamp::StampLead>,
    /// Stamp-ahead's speed test (app.md 3.2): whether a hand moves, which slows the lead's shedding.
    motion: crate::stamp::Motion,
    /// B (app.md 3, [`crate::shown`]): the display times the XR thread records. The shown present runs to the last
    /// frame that ends by the newest (capped against a spike), less the session's delay. `None` (the default) and an
    /// empty record keep it at the present.
    shown: Option<Arc<crate::shown::DisplayLead>>,
    /// The last shown present: the next is never below it, so this member's own entries never land in a frame already
    /// simulated (@item:primordial-engine/remove-the-hand-pose-lookahead-and-avoid-solo-ro).
    shown_floor: Frame,
    /// The session's delay (the genesis record's `display_delay_ms`; the user's "one per session"), 0 by default.
    display_delay: Duration,
    /// The network (S4): pe-net's handle, or a test's in-process network. `None` is a world alone.
    net: Option<Box<dyn Transport + Send>>,
    net_hook: Option<Box<dyn NetHook>>,

    /// The members whose links were up before the simulation started ([`Sim::with_linked`]).
    linked: Vec<MemberKey>,
    /// The members whose link came up since ([`Sim::links_now`]).
    came_up: std::collections::BTreeSet<MemberKey>,
    /// S3's events, kept for a test or a diagnostic (`with_event_log`); otherwise only counted.
    event_log: Option<Arc<std::sync::Mutex<Vec<AgreeEvent>>>>,
    /// A test's pinned picks ([`Sim::with_pick_pins`]).
    #[cfg(test)]
    pick_pins: Option<Arc<PickPins>>,
    /// A test's skewed picks ([`Sim::with_pick_skew`]).
    #[cfg(test)]
    pick_skew: bool,
    /// A test's copy of the final log ([`Sim::with_final_entries`]).
    #[cfg(test)]
    final_entries: Option<Arc<std::sync::Mutex<crate::replay::FinalEntries>>>,
    /// pe-api's ports (app.md 3.1), with what this loop keeps for them.
    api: Option<ApiLoop>,
    /// The blob transport (W7, blobs.md): fetches by hash the blobs the world names and the store lacks.
    blobs: crate::blobs::BlobLoop,
    /// The graceful quit (app.md 4, [`crate::leave`]).
    leaving: Leaving,
    /// The stamp of this member's newest script commit step 2 submitted: until the replica has stepped it, the
    /// `Admit`'s check counts it as scripts the world holds (app.md 4; @engine-architect's M1 on 1.6).
    script_stamp: Option<Frame>,
    /// The smoothed view time the quit's bound follows, from S3's proposals.
    view_time: ViewTime,
    /// The quit's bound, if set locally ([`Sim::with_leave_wait`]); otherwise it follows the view time.
    leave_wait: Option<Duration>,
    /// (@engine-architect's ruling 2026-12-10) Why agreement last refused this member's `Leave`: the console says the
    /// first refusal and each change of reason, so a quit that ends `NotSent` says why.
    leave_refused_why: Option<String>,
    /// The members whose link is down (S4's `LinkDown`, until a `LinkUp`).
    down: std::collections::BTreeSet<MemberKey>,
    /// The members whose link went quiet (S4's `LinkDegraded`) or closed with no `Leave`, until a `LinkUp` or pe-net's
    /// `Lost`. Each, and each `closed` member, is in exactly one of `drop_pending` and `drop_told`.
    quiet: std::collections::BTreeSet<MemberKey>,
    /// The `quiet` and `closed` members not said to have dropped or closed (yet), with when their link went quiet,
    /// down or lost, or when they were last said to be back: told once unheard on every path for [`DROP_GRACE`]
    /// ([`Sim::tell_drops`]).
    drop_pending: std::collections::BTreeMap<MemberKey, HostTime>,
    /// The `quiet` members said to have dropped and the `closed` ones said closed, with when: back once heard again by
    /// any path, or on a `LinkUp`.
    drop_told: std::collections::BTreeMap<MemberKey, HostTime>,
    /// The members whose link pe-net lost for good with no `Leave` (`Lost`): nobody comes back into this session
    /// unless the other side's redial still reaches this one, so the console says nothing more about their link
    /// until then (@chunks-reviewer's Low).
    closed: std::collections::BTreeSet<MemberKey>,
    /// The members whose link went down with their `Leave` in hand before it took effect ([`crate::leave::stranded`]),
    /// until a `LinkUp`, like the `closed` ones ([`Sim::rest`]).
    stranded: std::collections::BTreeSet<MemberKey>,
    /// The member the menu's lost-link note names, the latest whose link was lost: the note follows the others' links
    /// as they drop and come back ([`Sim::refresh_lost_note`]).
    lost_note: Option<MemberKey>,
    /// Every key this machine has seen among its session's members, and the present set's revision it last looked at
    /// (`Agreement::present_rev`): a link that goes down for a key never among them is a joiner that never got in (a
    /// member takes an introduced joiner's link, J), not a player who left. Refreshed once per revision at a tick, so
    /// a key admitted and gone again within one tick gets no notice (@world-chunks' Low): it had no time to play.
    was_member: (std::collections::BTreeSet<MemberKey>, Option<u64>),
    /// The menu's note about a member's link ([`Sim::with_link_notes`]), and whether this machine opened the session.
    link_notes: Option<(crate::leave::LinkNotes, bool)>,
    /// The dashes' poses for others ([`Sim::with_dash_poses`]): sent and received on the Pose lane.
    dash_poses: Option<crate::dash_pose::DashPoses>,
    /// A standing desync's notice and choice ([`Sim::with_desync_choice`]): the dash's view out, the player's takes in.
    desync_choice: Option<(crate::desync_choice::DesyncChoice, crate::desync_choice::Tracker)>,
    /// What the console should say (app.md 4), drained by [`Sim::take_notices`].
    notices: Vec<String>,
    /// Membership news for the console (M2 F6 piece D): the fold's kicks and undone changes, and the notes on applied
    /// protocol entries.
    news: crate::news::News,
    /// Admitted joiners not yet in step with this machine: shown as joining, not as not responding (M2 F5's signal).
    joiners: crate::responding::Joining,
    /// Who holds the settled frame (crate::settling; M2 F6 D item 9).
    settling: crate::settling::Settling,
    /// The status line's part about settling (crate::settling).
    status_settling: Option<String>,
    /// (S1, M2) When the cut log last got a `settled` line, and the state it last wrote for each of this machine's
    /// pairs, by the other member (crate::cutlog).
    cut_log_settled: Option<HostTime>,
    cut_log_pairs: std::collections::BTreeMap<MemberKey, &'static str>,
    /// `--inject-fault-at`'s fault ([`crate::fault`]): this process's armed one, which its replica injects. The loop
    /// prints its announcement and fails the self-test once it has fired.
    fault: Option<Arc<crate::fault::Fault>>,
    /// Whether this simulation's domain is the present one (domain browser M2, B1): only then does it take the
    /// console's asks and beat the stall watch's [`crate::stall::SIM`]. A domain connected in the background beats
    /// [`crate::stall::AWAY`], which nothing watches.
    present: bool,
    /// (B3) This member's body shows idle here: its `Away` went since it last stopped being present (or since its start,
    /// for a domain connected in the background), and agreement hasn't voided it.
    away_sent: bool,
    /// (B3) The entry of that `Away`, watched for a void ([`Sim::count_voids`]).
    away_entry: Option<EntryRef>,
    /// `--check-replay`'s final log ([`crate::replay`]): kept each tick, replayed on the console's `replay`.
    replay: Option<crate::replay::ReplayLog>,
    /// A replay running on its own thread: joined when the simulation thread ends, so it never outlives its session
    /// (app.md 4.1).
    replaying: Option<std::thread::JoinHandle<crate::replay::Verdict>>,
    /// A joiner's import (app.md 4; M2 F5): the inviter, while the joiner takes the world from a signed image. The
    /// replica is empty meanwhile, so nothing drives it, no edit goes in and no view goes out
    /// ([`Sim::join_from_image`]).
    joining: Option<MemberKey>,
    /// (M2 F5 on the switch) A joiner's take of the world from a signed image ([`Sim::join_from_image`]), or a
    /// history fetch (D).
    image_join: Option<ImageJoin>,
    /// (D) The lowest entry below this member's base reported while a fetch ran (`AgreeEvent::BelowBase`): fetched
    /// after it, so an author can't keep restarting one.
    below: Option<(Frame, MemberKey)>,
    /// (D) The check of the last history image, until it passes.
    history_check: Option<HistoryCheck>,
    /// (M2 F6 E, @engine-architect's ruling on the donor's hitch) The askers waiting on the replica's pending hold,
    /// whose re-step runs off the simulation thread (`HoldAt::Pending`): `None` while none runs. One job at a time; an
    /// ask that comes while it runs waits for its answer ([`Sim::drive_hold`]).
    hold_waiters: Option<Vec<MemberKey>>,
    /// The running hold job's own bounds (`at_or_below`, `at_least`): its "nothing" or "not yet" answers only the
    /// waiters they cover ([`crate::image::hold_step`]).
    hold_bounds: (Frame, Option<Frame>),
    /// Per asker told `NotYet`, the term last logged as its cause ([`not_yet_term`]): said again only when it changes,
    /// and forgotten once the asker is answered otherwise.
    not_yet_said: BTreeMap<MemberKey, String>,
    /// The cut grid's step in frames (`NodeConfig::cut_every`): a join's image bound rounds up to it (fix (a),
    /// [`Sim::with_cut_every`]). 0.1 s at the clock's rate until the session sets its own.
    cut_every: u64,
    /// What checks a donor's signature on an offered image (crate::image::check_offer): the members' identity
    /// scheme, `StrictVerifier` unless a test's members sign with test keys ([`Sim::with_image_verifier`]).
    image_verifier: Arc<dyn pe_seams::Verifier>,
    /// (A7) Why this machine's own fold ended its own membership, once it has.
    removed: Option<crate::join::OwnEnd>,
    on_removed: Option<Box<dyn FnOnce(crate::join::OwnEnd, String) + Send>>,
    /// (D) When the history fetch whose image is in started, until the re-run reaches the present: the freeze.
    history_rerun: Option<HostTime>,
    /// The nonces of the heads of every image this member re-based on, each checked against its chain: what it needs
    /// to serve images of chains whose first entry it doesn't hold ([`Agreement::chain_nonce`] answers the rest).
    chain_nonces: BTreeMap<pe_seams::ChainId, pe_diverge::Nonce>,
    /// Why the join failed, once it has: the joiner then quits ([`Sim::join_failed`]).
    join_failed: Option<String>,
    /// Called once when the join fails, with why: the binary's quit, or the session manager's fallback to a session
    /// of this machine's own ([`Sim::with_on_join_failed`]; app.md 4.1).
    on_join_failed: Option<Box<dyn FnOnce(String) + Send>>,
    /// The window's status line ([`Sim::with_status`]): "Joining: catching up…" from a join's start until the
    /// replica first reaches the present.
    status: Option<Arc<pe_render::notices::StatusLine>>,
    /// The status this simulation put up ([`Sim::set_status`]): it takes the line over the hand-feel pair.
    status_own: Option<String>,
    /// Agreement said this member can't catch up (`AgreeEvent::CannotCatchUp`): the line says so for the rest of the
    /// session ([`cant_catch_up_status`]).
    cant_catch_up: bool,
    /// Who isn't responding here ([`crate::responding`]), and the status line's part about them, after this machine's
    /// own state.
    responding: crate::responding::Responding,
    status_others: Option<String>,
    /// The not-responding list pe-api last got (S6 v1.16).
    quiet_published: Vec<(MemberKey, u32)>,
    /// Pairs out of sync by frame signatures ([`crate::desync`], M2 F2), the status line's part about them, after
    /// the others-not-responding part, and when the pairs are next read (once a second).
    desync: crate::desync::Desync,
    status_desync: Option<String>,
    desync_due: Option<Instant>,
    /// The replica's first frame this machine can't vouch for (`Replica::first_unvouched`) as last said on the console:
    /// its final reads stay below it (F5 owed row 1, @engine-architect's ruling).
    unvouched_said: Option<(Frame, bool)>,
    /// (@engine-architect's ruling on row 1, part 3) The module last said to have arrived too late to apply to past
    /// frames (`RerunStatus::late_module`): said once each.
    late_module_said: Option<pe_seams::Hash>,
    /// The pairs pe-api last got (S6 v1.18).
    pairs_published: Vec<pe_seams::PairView>,
    /// The lag readout's figures ([`Sim::with_lag`], [`crate::lag`]), sampled at each tick's end.
    lag: Option<crate::lag::LagSink>,
    /// The group-tint debug view's groups ([`Sim::with_groups`], pe_render::groups), read at each new view while on.
    groups: Option<(Arc<pe_render::groups::GroupSlot>, &'static AtomicBool)>,
    /// The re-sim debug display's feed (crate::resimview), from the replica's `resim_report` each tick.
    resim: Option<crate::resimview::ResimSink>,
    /// The Drift graph's newest stamps per member and the frame they were read at: read again at most four times a
    /// second (@engine-architect's L2 on Part 1: the read walks about 4 s of entries).
    drift_read: Option<(Frame, Vec<(MemberKey, u64)>)>,
    /// The re-sim frame budget's routing (replica.md 4.4, R2): each tick the replica is told the most a rollback may
    /// take on this thread, half a frame period ([`Budget::DEFAULT_SHARE`]); a longer one goes to a re-run job. Off
    /// (every rollback inline) unless [`Sim::with_inline_budget`] turns it on: the prediction is this machine's own
    /// measured costs, so a test that wants the same rollbacks on every machine leaves it off.
    inline_budget: bool,
    /// A fixed inline budget in place of half a frame period ([`Sim::with_inline_budget_of`]).
    inline_fixed: Option<Duration>,
    /// A line shown for a while when no own status is up: a player joined (the user's ruling).
    status_flash: Option<(String, Instant)>,
    /// How long it shows: [`STATUS_FLASH`], shorter in tests.
    status_flash_for: Duration,
    /// The console's hand-feel switch ([`Sim::with_hand_feel`], [`crate::handfeel`]), and the pair's version last
    /// shown.
    hand_feel: Option<Arc<crate::handfeel::HandFeel>>,
    hand_feel_shown: u64,
    /// This process's deliberate slowdown, if `--slow-frame` armed one ([`Sim::with_slow_frame`]), and its wait last
    /// shown on the status line, ms a frame (0 for none).
    slow_frame: Option<Arc<crate::slowframe::SlowFrame>>,
    slow_frame_shown: u32,
    /// The renderer's meshes read this world's blobs through it ([`Sim::with_mesh_store`]), re-pointed at the next
    /// publication when `mesh_store_due`: at the first, and after an import (a join's or a resync's), the only times
    /// the replica's world is replaced. Today an import keeps the same store, so this is conservative.
    mesh_store: Option<crate::look::MeshStore>,
    mesh_store_due: bool,
    /// The status line's message last logged, its numbers blanked ([`status_kind`]); `None` while it is down.
    status_logged: Option<String>,
    /// The tick trace's `others_*`: every frame up to this one is counted ([`Sim::others_due`]).
    others_counted: u64,
    /// The local player's locomotion ([`Sim::with_moves`]), and its newest sample with the stamp it was read for.
    moves: Option<Arc<dyn MoveFeed>>,
    last_move: Option<(Frame, MoveInput)>,
    /// The status line shows the join's catch-up.
    catching_up: bool,
    /// The tick trace, when `PE_TICK_TRACE` names a file ([`Sim::with_tick_trace`], [`crate::trace`]).
    trace: Option<crate::trace::TickTrace>,
    /// How far behind the clock this member is, and when it must freeze and resync (divergence.md 4.6).
    slow: crate::slow::SlowWatch,
    /// The same watch over where the replica is stepping, for [`SimStats::stepping_slow_ms`] only: it tells nobody.
    stepping: crate::slow::SlowWatch,
    /// A resync's import is under way ([`Sim::resyncing`]): frozen, nothing steps, nothing is appended.
    resyncing: bool,
    /// Slow past the freeze at `n = 2`, where no resync is possible: told once per slow stint.
    cant_resync: bool,
    /// Agreement's `spill_misses` last seen, and when the player was last told of one (P2-8).
    spill_told: (u64, Option<HostTime>),
    /// Whether the player was told this machine catches up from another player's copy of the world ([`LOST_NOTICE`]);
    /// while told, [`LOST_STATUS`] stays on the status line.
    lost_shown: bool,
    /// Whether the log has said that agreement's store for waiting entries failed (P2-2).
    defer_broken_told: bool,
    /// Leaked files of the waiting-entry store already noted (the first is logged).
    defer_leaked_told: u64,
    /// Range answers from a higher seq already logged, and when (logged on change, at most once a minute).
    range_above_told: (u64, Option<HostTime>),
    /// (M2 F1, L3) Own frame signatures refused off the grid, as last told, and when: once a minute at most, as the
    /// range answers above (@neon-reviewer's L6 on F1c).
    off_grid_told: (u64, Option<HostTime>),
    /// The highest frame passed to agreement's `stepped`: no entry is stamped below it (S3 v1.22, the next-stamp frame
    /// pe-agree announces, v0.1.3 P2-3), even after a resync puts the replica back.
    stamp_floor: Frame,
    /// Each tick that stamps: this member's chain head seq and the stamp floor before its entries, and the replica's
    /// frame (a test of S3 v1.22's promise, @fable-reviewer's M2 on P2-3).
    #[cfg(test)]
    stamp_trace: Vec<(u64, Frame, Frame)>,
    /// (The split-on-proof item, @engine-architect's condition on row (b)) Events a test plants in the next tick's batch
    /// from agreement, handed on exactly as agreement's own are.
    #[cfg(test)]
    planted: Vec<AgreeEvent>,
    /// The cut log, when `PE_CUT_LOG` names a file ([`Sim::with_cut_log`], [`crate::cutlog`]).
    cut_log: Option<crate::cutlog::CutLog>,
    /// (M2 F6, tests) Every frame signature the driver passed, in order.
    #[cfg(test)]
    signed_points: Vec<pe_seams::SigPoint>,
    /// The move log, when `PE_MOVE_LOG` names a file ([`Sim::with_move_log`], [`crate::movelog`]).
    move_log: Option<crate::movelog::MoveLog>,
}

/// pe-api's ports and the loop's own state for them (app.md 3.1).
struct ApiLoop {
    ports: crate::api::Ports,
    /// The frame step 2 last took an edit for: one a frame.
    edit_frame: Option<Frame>,
    /// The entries of the `Voided` events drained since the last `confirm_cut`, with their reasons (pe-api's re-send
    /// backstop re-sends a late one, api.md 9.4).
    voided: Vec<(EntryRef, VoidReason)>,
    /// The final cut the change log last confirmed.
    confirmed: Option<CutRef>,
    /// (M2 F6) The settled frame's cut the change log confirms instead of a final one: each chain's highest seq served
    /// below the settled frame h, and the frame up to which they were read.
    settled_heads: BTreeMap<ChainId, pe_seams::ChainHead>,
    settled_read: Frame,
}

/// One session test's (donor, asker) whose image request must be answered NotHeld.
#[cfg(test)]
pub(crate) static REFUSE_IMAGE: std::sync::Mutex<Option<(MemberKey, MemberKey)>> = std::sync::Mutex::new(None);

/// What net.rs does on the simulation thread (@shader-lang). Admission is decided from the agreed
/// governance, which lives here with agreement, and carried out through pe-net's control end, which the hook owns.
/// What the network hook may ask of the world (app.md 4: a join's M1 limit, and what this machine can serve).
pub trait WorldFacts {
    /// Whether the present world holds a script version, or a commit pending and not voided.
    fn holds_scripts(&self) -> bool;
    /// Every script version the present world holds (active, or a pending commit not voided), each once, with its
    /// source archive: what a joiner builds before it is admitted (app.md 4). A version whose archive this machine
    /// lacks is left out, and said.
    fn join_scripts(&self) -> Vec<crate::join::JoinScript>;
    /// Whether a script commit of this member's is stamped ahead of what the world has stepped, so
    /// [`WorldFacts::join_scripts`] can't list it yet.
    fn unstepped_script(&self) -> bool {
        false
    }
    /// Who may join by address (M2), and the world's admins (permission bit ADMIN), from the AGREED world (the
    /// replica's `agreed_snapshot`, its settled state), never the predicted one: a predicted edit that agreement later
    /// voids must not open the session even for a moment (@design-reviewer's M1 on f4ac4171). `None` while there is
    /// no agreed world: unknown, never Closed. A member that has just joined has none until its settled frame passes
    /// its image's, and loses it again while a late entry holds that frame below the image's; the caller keeps the
    /// last agreed value then (the session-row flake, @engine-architect).
    fn access(&self) -> Option<(pe_world::components::Visibility, Vec<MemberKey>)> {
        None
    }
    /// The agreed world's admins as [`WorldFacts::access`] reads them, or `None` while there is no agreed world yet,
    /// so who is an admin can't be told: a member that has just joined has none until its first verified cut.
    fn admins(&self) -> Option<Vec<MemberKey>> {
        self.access().map(|(_, admins)| admins)
    }

    /// The stamp an entry the hook hands over this tick would carry ([`NetHook::take_entry`]); `None` when not asked
    /// for one.
    fn stamp(&self) -> Option<Frame> {
        None
    }
}

/// (M2 S1) How long a failed catch-up ([`Sim::catch_up`]) waits before a still-stalled re-run tries another.
const CATCHUP_RETRY: Duration = Duration::from_secs(10);

/// (S1 finding 3) A late action's re-run the replica lost (`RerunStatus::lost`), and its catch-up from another
/// player's copy of the world ([`Sim::catch_up_lost`]). It lasts while the replica's loss stands (a running job,
/// pe-diverge's recheck included, leaves it standing) and, after a world taken is in, until that world's check ends.
#[derive(Debug)]
struct LostCatchup {
    /// The lowest frame lost.
    since: Frame,
    /// When this machine first saw it lost: the notice's clock ([`LOST_SHOWN_AFTER_NS`]).
    seen: HostTime,
    /// A catch-up take for it runs.
    taking: bool,
    /// Its failed catch-ups: takes nobody served.
    failed: u32,
    /// A world taken is in, from this donor at about this frame, at this time: waiting for the first comparison with
    /// another member (the history fetch's verdict, [`history_verdict`]), at most [`crate::join::T_JOIN`].
    verify: Option<(MemberKey, Frame, HostTime)>,
    /// Since when a take has waited for h to come within [`LOST_ASK_TRAIL`] ([`LOST_ASK_WAIT`]).
    waiting: Option<HostTime>,
    /// [`LOST_TAKES`] failed: given up to pe-diverge.
    gave_up: bool,
    /// Alone when it was lost: [`LOST_ALONE`] said.
    alone_told: bool,
}

/// (M2 F6) The frame a world taken is asked at or below: my live frame, so the image's re-run starts from a state the
/// live line has passed (`rerun_from_signed`'s own bound). Never agreement's settled frame: a take re-bases nothing
/// (a desync is the same set), and a silent or flooding member can hold h below the desync's frame for as long as it
/// stays (@neon-reviewer's Medium). `None` while the live frame is below `at_least` (the desync's frame): the image
/// must be at or above it (@fable-reviewer), so the take waits.
fn take_bound(live: Frame, at_least: Option<Frame>) -> Option<Frame> {
    at_least.is_none_or(|k| live >= k).then_some(live)
}

/// (M2 F6) A standing desync episode, as [`Sim::desync_standing`] gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesyncStanding {
    pub why: pe_diverge::Standing,
    /// For `Standing::Module`: the script's label, if the world names it.
    pub script: Option<String>,
    pub with: Vec<MemberKey>,
    pub takers: Vec<MemberKey>,
    pub groups: Vec<Vec<MemberKey>>,
    /// The members this episode's world was last asked of, in order (empty with no take).
    pub took_from: Vec<MemberKey>,
    /// Those whose ask for this machine's world was refused while it took one itself: both pressed at once.
    pub refused_while_taking: Vec<MemberKey>,
}

/// The label of the script whose module is `module` in `replica`'s world (active or pending): its asset id's first
/// four bytes in hex, as [`ReplicaFacts::join_scripts`] names scripts.
fn script_label(replica: &dyn Replica, module: &pe_seams::Hash) -> Option<String> {
    let s = crate::api::snapshot_of(replica)?;
    let active = s.modules().iter().map(|(a, m)| (*a, m.author_module));
    let pending = s.pending().iter().filter(|(_, p)| p.void.is_none()).map(|(a, p)| (*a, p.author_module));
    let (asset, _) = active.chain(pending).find(|(_, m)| m == module)?;
    Some(asset.iter().take(4).map(|b| format!("{b:02x}")).collect())
}

/// The replica's present world, as the hook asks it: pe-world's snapshot, read only when asked.
struct ReplicaFacts<'a>(&'a dyn Replica);

impl WorldFacts for ReplicaFacts<'_> {
    fn holds_scripts(&self) -> bool {
        crate::api::snapshot_of(self.0)
            .is_some_and(|s| !s.modules().is_empty() || s.pending().values().any(|c| c.void.is_none()))
    }

    fn join_scripts(&self) -> Vec<crate::join::JoinScript> {
        let Some(s) = crate::api::snapshot_of(self.0) else { return Vec::new() };
        let active = s.modules().iter().map(|(a, m)| (a, m.v(), m.author_module, m.source));
        let pending = s.pending().iter().filter(|(_, p)| p.void.is_none());
        let mut out: BTreeMap<pe_seams::Hash, crate::join::JoinScript> = BTreeMap::new();
        for (asset, v, module, source) in active.chain(pending.map(|(a, p)| (a, p.v(), p.author_module, p.source))) {
            let label: String = asset.iter().take(4).map(|b| format!("{b:02x}")).collect();
            match s.blob(&source) {
                Some(archive) => {
                    out.entry(v).or_insert(crate::join::JoinScript { v, module, label, archive });
                }
                None => crate::err!("pe-app: script {label}'s source isn't held here, so a joiner can't build it"),
            }
        }
        out.into_values().collect()
    }

    fn access(&self) -> Option<(pe_world::components::Visibility, Vec<MemberKey>)> {
        let s = crate::api::agreed_of(self.0)?;
        Some((s.visibility(), s.members().filter(|(_, p)| p & pe_world::perm::ADMIN != 0).map(|(k, _)| k).collect()))
    }

    fn admins(&self) -> Option<Vec<MemberKey>> {
        self.access().map(|(_, admins)| admins)
    }
}

/// The `Admit`'s facts: the replica's, and whether this member's own script commit is stamped ahead of what the
/// replica has stepped, so the check that the world holds no scripts can't miss it (app.md 4).
/// The world as [`NetHook::take_entry`] asks it: whether a script commit of this member's is unstepped, and the
/// frame's stamp.
struct AdmitFacts<'a>(ReplicaFacts<'a>, bool, Frame);

impl WorldFacts for AdmitFacts<'_> {
    fn holds_scripts(&self) -> bool {
        self.1 || self.0.holds_scripts()
    }

    fn join_scripts(&self) -> Vec<crate::join::JoinScript> {
        self.0.join_scripts()
    }

    fn unstepped_script(&self) -> bool {
        self.1
    }

    // The agreed world's, as the tick reads them (piece A): the trait's defaults would answer "no admins".
    fn access(&self) -> Option<(pe_world::components::Visibility, Vec<MemberKey>)> {
        self.0.access()
    }

    fn admins(&self) -> Option<Vec<MemberKey>> {
        self.0.admins()
    }

    fn stamp(&self) -> Option<Frame> {
        Some(self.2)
    }
}

/// Why a donor answered an image ask `NotYet`, for the log: every term at or below the ask's `bound` that holds its
/// image bound there (pe-replica's `image_bound` takes their minimum, so each must clear before the ask is served): an
/// entry it holds that its world lacks (`lacked_from`, the no-keeper serve guard: until its history fetch's swap, or
/// for good once it gave that up), a change it couldn't apply (`unapplied`: a lost re-run or a late module), and a
/// re-run under way (`RerunStatus::under_way`: its late entries, or a swap not yet final). With none, the bound's grid
/// frame is under the joiner's `Admit`, or a hold RerunStatus doesn't show (a preview or a module's) stands.
fn not_yet_term(bound: Frame, lacked_from: Option<Frame>, unapplied: Option<Frame>, rerun: bool) -> String {
    let mut terms = Vec::new();
    if let Some(f) = lacked_from.filter(|f| *f <= bound) {
        terms.push(format!("it lacks entries from frame {} (until its history fetch brings them in)", f.0));
    }
    if let Some(f) = unapplied.filter(|f| *f <= bound) {
        terms.push(format!("its world lacks a change from frame {} (a lost re-run or a late module)", f.0));
    }
    if rerun {
        terms.push("a re-run is under way (its late entries, or a swap not yet final)".to_string());
    }
    if terms.is_empty() {
        terms.push(
            "its newest grid frame in the ask is under the joiner's admission (or a preview or module hold, not shown)"
                .to_string(),
        );
    }
    terms.join("; ")
}

pub trait NetHook: Send {
    /// The initial image join has ended (including cancellation or failure). Forget its temporary dial targets.
    fn end_image_join(&mut self) {}
    /// Each of the transport's events, after step 1 counts it. `world` answers the join's M1 limit.
    fn on_event(&mut self, event: &NetEvent, agree: &mut dyn Agreement, world: &dyn WorldFacts);
    /// Once a tick, after step 1's messages and events: for what reaches the hook other than as an event, such as
    /// the lifecycle outcomes on pe-net's control end, which would otherwise wait for an unrelated event
    /// (@design-reviewer's Low on 5ca43067).
    fn on_tick(&mut self, now: HostTime, agree: &mut dyn Agreement, world: &dyn WorldFacts) {
        let _ = (now, agree, world);
    }
    /// Once a tick, after agreement's events are drained (step 5): the events, agreement, the present frame and the
    /// rate, for what the hook keeps from them (the backup kick of a joiner that never caught up, crate::join).
    fn on_agree_events(
        &mut self,
        events: &[AgreeEvent],
        agree: &dyn Agreement,
        present: Frame,
        rate_hz: u64,
        now: HostTime,
    ) {
        let _ = (events, agree, present, rate_hz, now);
    }
    /// A Protocol-lane message, offered before agreement sees it: `true` if it is pe-app's own (the join's messages,
    /// crate::join's tag) and the hook took it. Agreement never sees a message the hook took.
    fn claim(&mut self, from: MemberKey, bytes: &[u8], now: HostTime, agree: &dyn Agreement) -> bool {
        let _ = (from, bytes, now, agree);
        false
    }
    /// A Protocol entry this member's chain is to carry, taken once: the inviter's `Admit` (app.md 4). Step 2 writes
    /// it first in the frame, at the frame's stamp, and reports with [`NetHook::entry_written`]. Never asked once this
    /// member's `Leave` is asked for. `world` answers the join's M1 limit, checked again in this tick.
    fn take_entry(&mut self, world: &dyn WorldFacts, agree: &dyn Agreement, now: HostTime) -> Option<Vec<u8>> {
        let _ = (world, agree, now);
        None
    }
    /// Whether this member's `Leave` must wait: the inviter never writes it while a join it admitted is in flight
    /// (app.md 4, "A quit during a join"). The quit's bound still holds.
    fn holds_leave(&self) -> bool {
        false
    }
    /// The departures this member's inviter wrote for joiners that cancelled after their `Admit`
    /// ([`SimStats::join_departures`]).
    fn join_departures(&self) -> u64 {
        0
    }
    /// This member's `Leave` went out (app.md 4): from here on the other members take it off their lists, and pe-net
    /// closes its links with code 9 (transport.md 6.6), which is its own leave, not a removal to show.
    fn left(&mut self) {}
    /// The members that closed their link with code 9 since this member's `Leave` went out: each has taken it off its
    /// list, so the leave took effect there, as its confirmation would say (M2 F6 A). The quit's wait counts them.
    fn left_confirmed(&self) -> Vec<MemberKey> {
        Vec::new()
    }
    /// Whether a join this member admits holds script commits back ([`crate::join::Inviter::holds_script_commits`]): pe-api
    /// refuses them `unavailable` meanwhile (app.md 4).
    fn holds_script_commits(&self) -> bool {
        false
    }
    /// What became of the entry [`NetHook::take_entry`] handed over: agreement took it into this member's chain, or
    /// refused it.
    fn entry_written(&mut self, written: Result<(), SubmitError>, now: HostTime, agree: &dyn Agreement) {
        let _ = (written, now, agree);
    }
    /// What the console should say since the last call (the join's lines, app.md 4).
    fn take_notices(&mut self) -> Vec<String> {
        Vec::new()
    }
    /// The members whose links the transport lost for good since the last call: closed with a close, or redialled
    /// for `T_redial` in vain (pe-net's `Lost`, transport.md 6.5). Asked once a tick, after [`NetHook::on_tick`].
    fn take_lost(&mut self) -> Vec<MemberKey> {
        Vec::new()
    }
}

/// (M2 F5 on the switch) A joiner's take of the world from a signed image (crate::image): admitted by `inviter`, its
/// donors asked once [`DONOR_GRACE`] has passed (so the head announcements of the members it links to
/// have come), each step bounded by `T_join` from `step_at`.
struct ImageJoin {
    /// The join's inviter, told `JoinImported`; `None` for a history fetch.
    inviter: Option<MemberKey>,
    /// (Fix (a)) A join's `Admit` stamp: its image must be at or above it. `None` for a history fetch.
    admit: Option<Frame>,
    started: HostTime,
    step_at: HostTime,
    joiner: Option<crate::image::Joiner>,
}

/// (M2 F5 D) A history image's check after its re-run (@fable-reviewer): the first comparison of this member's frame
/// signature at or above `base`, the image's frame, with a member other than `donor` must be in step, or the history
/// is refused and fetched again at `at` from a holder not yet refused. `Agreement::rebase` starts this member's pairs
/// again from the base and drops its own held signatures, so any comparison at or above it is one the re-run made,
/// never one from before the fetch; and the re-run signs its oldest due frames first, so the first mismatch of a bad
/// image lands between the base and the present, which counting from the present would miss for good (pe-agree keeps
/// a pair's first `since` while it stays out of sync; @neon-reviewer's and @fable-reviewer's findings).
struct HistoryCheck {
    donor: MemberKey,
    /// The image's frame, where this member re-based; `None` while the image is still being fetched.
    base: Option<Frame>,
    at: Frame,
    author: MemberKey,
    /// The holders whose history was refused, `donor`'s included once it is: never asked again for this entry.
    skip: Vec<MemberKey>,
    /// (A4) The replica's `history_swaps`, `history_failed` and `history_mismatches` when the fetch started: the
    /// check waits for the first to move (the history is in the live line; `None` once it has), the second moving is
    /// the no-keeper outcome, and the third is a wrong image, the donor's fault (the next holder is asked).
    swaps: Option<u64>,
    failed: u64,
    mismatches: u64,
    /// (A4) The image's frame, heads and nonces once pe-diverge based the job on it: agreement re-bases there when the
    /// job reports the image's root checked (`HistoryJob::checked`), reading the table from the checked image.
    pending: Option<PendingBase>,
    /// Whether the console was told the history is in but this machine isn't counted present yet (once).
    told_absent: bool,
    /// (M2 F6) A world pe-diverge asked to take: the members to ask, and the frame its image must be at or above. Its
    /// end goes back to pe-diverge ([`pe_diverge::Diverge::world_taken`]), and a holder that failed is skipped among
    /// these only.
    take: Option<crate::diverge::Take>,
    /// (M2 S1) The take is a catch-up of this machine's own ([`Sim::catch_up`]), not pe-diverge's: its end is counted
    /// here and never told to pe-diverge.
    catchup: bool,
}

/// (A4) A history image's frame, heads and their nonces, waiting for its root's check before agreement re-bases.
type PendingBase = (Frame, Vec<pe_seams::ChainHead>, Vec<(pe_seams::ChainId, pe_diverge::Nonce)>);

/// A history image's verdict from the pair states ([`HistoryCheck`]): `Some(true)` once a pair of `me`'s with a
/// member other than `donor` is in step at or above `base`, `Some(false)` once one desynced there, `None` until then.
/// This relies on `Agreement::rebase` starting this member's pairs again from the base (@neon-reviewer's finding):
/// a pair below it would be from the replaced world, and an old `since` would hide a new desync.
fn history_verdict(pairs: &[pe_seams::PairView], me: MemberKey, donor: MemberKey, base: Frame) -> Option<bool> {
    let mine = pairs.iter().filter(|v| (v.a == me || v.b == me) && v.a != donor && v.b != donor);
    let (mut in_step, mut out) = (false, false);
    for v in mine {
        match v.state {
            pe_seams::PairState::InStep { at } if at >= base => in_step = true,
            pe_seams::PairState::Desynced { since, .. } if since >= base => out = true,
            _ => {}
        }
    }
    if in_step {
        Some(true)
    } else if out {
        Some(false)
    } else {
        None
    }
}

/// How long a joiner waits after its `JoinAdmitted` before it orders its donors: a few head announcements (one every
/// 250 ms) from each member it is linked to.
pub const DONOR_GRACE: Duration = Duration::from_secs(1);

/// How long a player's joining or joined line stays on the status line.
const STATUS_FLASH: Duration = Duration::from_secs(10);

/// The most messages step 1 takes from the network in one tick, so a flood cannot stall the tick: the rest wait
/// in the transport's bounded queue for the next one.
pub const MAX_IN_PER_TICK: usize = 1024;

/// What the status line says once agreement reports `AgreeEvent::CannotCatchUp` (the block-fetch cliff, v0.1.3;
/// wording approved by @coordinator-opus): what happened, what it means, and what the player can do.
pub(crate) fn cant_catch_up_status() -> String {
    "Your game fell too far behind to catch up: the other players no longer keep the part you missed, so your game can't confirm it matches theirs. Leave and join again to keep playing with them."
        .to_string()
}

/// The voids among `events`: this member's own (`me`'s) by reason, and how many of the other members'. With no local
/// member, every void is another's.
fn voids_by_author(events: &[AgreeEvent], me: Option<MemberKey>) -> (std::collections::BTreeMap<String, u64>, u64) {
    let mut own = std::collections::BTreeMap::new();
    let mut others = 0;
    for e in events {
        if let AgreeEvent::Voided { author, reason, .. } = e {
            if Some(*author) == me {
                *own.entry(format!("{reason:?}")).or_default() += 1;
            } else {
                others += 1;
            }
        }
    }
    (own, others)
}

/// A status line's message with each number blanked to `#`, so "Behind by 3.2 s" and "Behind by 12.0 s" are one
/// message: the log gets a line only when the message changes ([`Sim::show_status`]).
fn status_kind(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_number = false;
    for c in text.chars() {
        if c.is_ascii_digit() || (in_number && c == '.') {
            if !in_number {
                out.push('#');
                in_number = true;
            }
        } else {
            in_number = false;
            out.push(c);
        }
    }
    out
}

/// The hand pose rate F3 S1 thinned to while agreement reported this member backlogged. Since v0.1.3 P2-2 nothing is
/// thinned for a backlog (every frame's poses are signed); tests still use it as a lower bound on hand inputs.
pub const HAND_FLOOR_HZ: u64 = 30;

/// How long a `Move`'s sample is held past its frame, s (locomotion L3): a thinned or late frame then doesn't stop the
/// body, and a lost link stops it within this [I, to tune in L6].
pub const MOVE_HOLD_S: f64 = 0.1;

/// A `Move`'s `hold` at `rate_hz`: [`MOVE_HOLD_S`] of frames, at least one. (It also covered the backlog's thinning
/// gap until v0.1.3 P2-2 removed that thinning.)
fn move_hold(rate_hz: u32) -> u8 {
    let frames = (MOVE_HOLD_S * f64::from(rate_hz)).ceil() as u64;
    frames.clamp(1, u64::from(u8::MAX)) as u8
}

/// The host time of `t`, a present in fractional frames (stamp-ahead's pose clock): between its frame's start and the
/// next's, in proportion.
fn host_time_at(clock: &dyn FrameClock, t: f64) -> HostTime {
    let f = t.max(0.0).floor();
    let (a, b) = (clock.host_time_of(Frame(f as u64)), clock.host_time_of(Frame(f as u64 + 1)));
    // A float-to-integer cast saturates, and the fraction is in [0, 1), so this stays between the two.
    HostTime(a.0 + ((b.0 - a.0) as f64 * (t - f)) as i64)
}

/// The local player's chain and hand feed (app.md 3, step 2).
struct Local {
    chain: Chain,
    hands: Arc<dyn HandFeed>,
    /// Each hand's grasp as last sent, left then right (`local::submit_hands`).
    grasp: local::Grasp,
    /// This member's `Grab`s: the hand each came from, and how the newest view that stepped it says it fared (`None`
    /// before any has, `Some(None)` applied, `Some(Some(reason))` not), for [`HandStats`].
    grabs: BTreeMap<EntryRef, (usize, Option<Option<String>>)>,
    /// This member's `Release`s not yet behind a final frame: the object each names, its stamp, and whether a view's
    /// records have applied it. Each publication marks the objects of applied ones `RELEASED_LOCAL` (render.md 8, D4's
    /// hand-off), so a view the display loses in a gap doesn't lose the mark (@design-reviewer's L1 on bb23fc58).
    released: BTreeMap<EntryRef, (ObjectId, Frame, bool)>,
    /// The last `Move` sample agreement took (locomotion L3): its heading and head are the frame a later hand pose goes
    /// in while no newer sample is sent, and its press count tells a thinned frame whether it must still go.
    moved: Option<pe_world::MoveSample>,
}

/// How long past its stamp a `Release`'s mark lasts at most ([`Local::let_go`]): far longer than a gap in the views
/// (over 250 ms lost, render.md 3), so the view after one still carries it.
const RELEASED_KEPT: Duration = Duration::from_secs(2);

impl Local {
    /// The objects this member's own `Release`s have let go of, for `view`'s publication, sorted: each `Release` an
    /// applied record in `view`'s or an earlier publication's changes names, until a final frame passes its stamp or
    /// [`RELEASED_KEPT`] has, whichever is first (a world alone never finalizes). One the view shows held by this
    /// member again is forgotten, so a later hold end isn't read as this release. A record that says otherwise (a
    /// re-simulation that dropped it) clears it.
    fn let_go(&mut self, view: &FrameView, rate_hz: u32) -> Vec<ObjectId> {
        for r in &view.changes {
            if let Some((_, _, applied)) = self.released.get_mut(&r.entry) {
                *applied = matches!(r.outcome, Outcome::Applied { .. });
            }
        }
        if let Some(f) = view.final_frame {
            self.released.retain(|_, &mut (_, at, _)| at > f);
        }
        let kept = (RELEASED_KEPT.as_nanos() * u128::from(rate_hz) / 1_000_000_000) as u64;
        self.released.retain(|_, &mut (_, at, _)| at.0.saturating_add(kept) > view.frame.0);
        // Held by this member again after the release applied: that release is over, and its mark must not come back
        // at the next hold end, whatever ends it (@design-reviewer's L1 on dc6a7a9b). Before it applies the object
        // is still held in every view up to its stamp (a lead stamps it ahead of the present), so a release that
        // hasn't applied is kept (@design-reviewer's M1 on 5277241c).
        let held_again = |o: ObjectId| view.object(o).is_some_and(|x| x.flags.contains(ViewFlags::HELD_LOCAL));
        self.released.retain(|_, &mut (o, _, applied)| !(applied && held_again(o)));
        let mut out: Vec<ObjectId> =
            self.released.values().filter(|&&(_, _, applied)| applied).map(|&(o, _, _)| o).collect();
        out.sort();
        out.dedup();
        out
    }

    /// Takes the fates of this member's grabs from `changes`, and recounts each hand's tally if one changed.
    fn grab_fates(&mut self, changes: &[pe_seams::StepRecord], hands: &mut [HandStats; 2]) {
        let mut changed = false;
        for r in changes {
            if let Some((_, fate)) = self.grabs.get_mut(&r.entry) {
                let now = Some(grab_fate(&r.outcome));
                changed |= *fate != now;
                *fate = now;
            }
        }
        if changed {
            for h in hands.iter_mut() {
                h.grabs_applied = 0;
                h.grabs_refused.clear();
            }
            for (i, fate) in self.grabs.values() {
                match fate {
                    Some(None) => hands[*i].grabs_applied += 1,
                    Some(Some(reason)) => *hands[*i].grabs_refused.entry(reason.clone()).or_default() += 1,
                    None => {}
                }
            }
        }
    }
}

impl Sim {
    /// `budget` is set on the replica at once.
    pub fn new(
        agree: Box<dyn Agreement>,
        mut replica: Box<dyn Replica>,
        clock: Arc<dyn FrameClock>,
        slot: Arc<FrameSlot>,
        budget: Budget,
    ) -> Sim {
        replica.set_budget(budget.current());
        // The cut grid's default: `NodeConfig`'s 0.1 s, until the session sets its own (`Sim::with_cut_every`).
        let cut_every = (u64::from(clock.rate_hz()) / 10).max(1);
        // One cost model per run: a fixed cost a live frame is the root's re-step's too (C).
        replica.set_root_cost(budget.fixed_cost());
        // The world's input delay (app.md 3.2): 0 frames until the session's record says otherwise
        // ([`Sim::with_input_delay`]), and no lateness report moves it.
        let lead =
            SimRate::new(clock.rate_hz()).map(|r| crate::stamp::StampLead::pinned(crate::stamp::LeadConfig::m1(r), 0));
        let motion = crate::stamp::Motion::new(crate::stamp::MotionConfig::m1(clock.rate_hz()));
        let hz = clock.rate_hz();
        let span = need_span(crate::coalesce::WINDOW, hz);
        Sim {
            agree,
            replica,
            clock,
            slot,
            driver: Driver::new(),
            coalesce: crate::coalesce::Coalesce::default().with_rate(hz),
            cost_probe: crate::world::cost_probe(),
            budget: {
                let mut budget = budget;
                budget.set_need_span(span);
                budget
            },
            self_test: SelfTest::NotRun,
            diverge: None,
            take_waiting: None,
            catchup_retry: None,
            lost_catchup: None,
            published: None,
            rig_before: None,
            scripts: Default::default(),
            source_view: None,
            hold: None,
            stats: SimStats::default(),
            local: None,
            input_frame: None,
            input_stamp: None,
            lead,
            motion,
            shown: None,
            shown_floor: Frame(0),
            display_delay: Duration::ZERO,
            net: None,
            net_hook: None,
            linked: Vec::new(),
            came_up: std::collections::BTreeSet::new(),
            event_log: None,
            #[cfg(test)]
            pick_pins: None,
            #[cfg(test)]
            pick_skew: false,
            #[cfg(test)]
            final_entries: None,
            api: None,
            blobs: crate::blobs::BlobLoop::new(pe_blobs::Params::default()),
            leaving: Leaving::Staying,
            script_stamp: None,
            view_time: ViewTime::default(),
            leave_wait: None,
            leave_refused_why: None,
            down: std::collections::BTreeSet::new(),
            quiet: std::collections::BTreeSet::new(),
            drop_pending: std::collections::BTreeMap::new(),
            drop_told: std::collections::BTreeMap::new(),
            closed: std::collections::BTreeSet::new(),
            stranded: std::collections::BTreeSet::new(),
            lost_note: None,
            was_member: (std::collections::BTreeSet::new(), None),
            link_notes: None,
            dash_poses: None,
            desync_choice: None,
            notices: Vec::new(),
            news: crate::news::News::default(),
            joiners: crate::responding::Joining::default(),
            settling: crate::settling::Settling::default(),
            status_settling: None,
            cut_log_settled: None,
            cut_log_pairs: std::collections::BTreeMap::new(),
            fault: crate::fault::armed(),
            present: true,
            away_sent: false,
            away_entry: None,
            replay: None,
            replaying: None,
            joining: None,
            image_join: None,
            below: None,
            history_check: None,
            hold_waiters: None,
            hold_bounds: (Frame(0), None),
            not_yet_said: BTreeMap::new(),
            cut_every,
            image_verifier: Arc::new(pe_net_crypto::identity::StrictVerifier),
            removed: None,
            on_removed: None,
            history_rerun: None,
            chain_nonces: BTreeMap::new(),
            join_failed: None,
            on_join_failed: None,
            status: None,
            lag: None,
            groups: None,
            resim: None,
            drift_read: None,
            inline_budget: false,
            inline_fixed: None,
            status_own: None,
            cant_catch_up: false,
            responding: Default::default(),
            status_others: None,
            quiet_published: Vec::new(),
            desync: Default::default(),
            status_desync: None,
            desync_due: None,
            unvouched_said: None,
            late_module_said: None,
            pairs_published: Vec::new(),
            status_flash: None,
            status_flash_for: STATUS_FLASH,
            hand_feel: None,
            hand_feel_shown: 0,
            slow_frame: None,
            mesh_store: None,
            mesh_store_due: true,
            slow_frame_shown: 0,
            status_logged: None,
            others_counted: 0,
            moves: None,
            last_move: None,
            catching_up: false,
            trace: None,
            slow: crate::slow::SlowWatch::default(),
            stepping: crate::slow::SlowWatch::default(),
            resyncing: false,
            cant_resync: false,
            spill_told: (0, None),
            lost_shown: false,
            defer_broken_told: false,
            defer_leaked_told: 0,
            range_above_told: (0, None),
            off_grid_told: (0, None),
            stamp_floor: Frame(0),
            #[cfg(test)]
            stamp_trace: Vec::new(),
            #[cfg(test)]
            planted: Vec::new(),
            cut_log: None,
            #[cfg(test)]
            signed_points: Vec::new(),
            move_log: None,
        }
    }

    /// pe-api's ports over this simulation (app.md 3.1), from its replica's present world as the frame-0 snapshot, its
    /// agreement's line, its clock's rate and its local member; `wake` wakes the simulation thread when an edit is
    /// queued. `None` unless the replica is a pe-world replica and there is a local player (`with_local` first): an
    /// edit goes on the member's chain, so a machine with no member has no edit port (@design-reviewer's Low on
    /// slice 1). Call before the first tick, then [`Sim::with_api`].
    pub fn ports(&self, world_name: &str, wake: impl Fn() + Send + Sync + 'static) -> Option<crate::api::Ports> {
        let genesis = crate::api::snapshot_of(&*self.replica)?;
        let facts = crate::api::Facts {
            world_name: world_name.into(),
            line: self.agree.line(),
            rate: SimRate::new(self.clock.rate_hz())?,
            me: Some(self.local.as_ref()?.chain.me()),
        };
        Some(crate::api::Ports::new(genesis, facts, wake))
    }

    /// pe-api's ports (app.md 3.1): step 2 drains `ports.queue` one edit a frame, the change log follows the views and
    /// agreement's final cut, and the shared state `ApiWorld` reads follows the replica.
    ///
    /// # Panics
    ///
    /// Without a local player (`with_local` first): its queued edits could never be submitted, and their callers would
    /// wait out pe-api's timeout with no reason given.
    pub fn with_api(mut self, ports: crate::api::Ports) -> Sim {
        assert!(self.local.is_some(), "pe-api's edit port needs this machine's member: with_local first");
        self.api = Some(ApiLoop {
            ports,
            edit_frame: None,
            voided: Vec::new(),
            confirmed: None,
            settled_heads: BTreeMap::new(),
            settled_read: Frame(0),
        });
        self.seed_here();
        self
    }

    /// The network (app.md 2): step 1 drains `net` into agreement and step 3 sends agreement's messages through it.
    /// `hook` gets each of its events after they are counted, and a call once a tick; without it events are only
    /// counted.
    /// Replace the network hook, for tests that drive one themselves.
    #[cfg(test)]
    pub(crate) fn set_net_hook(&mut self, hook: Box<dyn NetHook>) {
        self.net_hook = Some(hook);
    }

    pub fn with_transport(mut self, net: Box<dyn Transport + Send>, hook: Option<Box<dyn NetHook>>) -> Sim {
        self.net = Some(net);
        self.net_hook = hook;
        self
    }

    /// B (app.md 3, [`crate::shown`]): run the shown present to the last frame that ends by `lead`'s newest display
    /// time (the newest hand sample's), less the session's delay, whenever the XR thread records one.
    pub fn with_shown(mut self, lead: Arc<crate::shown::DisplayLead>) -> Sim {
        self.shown = Some(lead);
        self
    }

    /// The session's delay (the genesis record's `display_delay_ms`, or the option alone): how much of the display
    /// lead the shown present leaves uncovered. The VR presenter draws the world that long before the moment shown.
    pub fn with_display_delay(mut self, delay: Duration) -> Sim {
        self.display_delay = delay;
        self
    }

    /// The session's delay ([`Sim::with_display_delay`]).
    pub fn display_delay(&self) -> Duration {
        self.display_delay
    }

    /// The members whose links were already up when the simulation started: the M1 interim's setup takes their
    /// `LinkUp` itself (net.rs), so step 1 never sees it. pe-api's `here` (session_info) starts from them, and later
    /// `LinkUp` and `LinkDown` events keep it current.
    pub fn with_linked(mut self, linked: Vec<MemberKey>) -> Sim {
        self.linked = linked;
        self.seed_here();
        self
    }

    /// pe-api's `here` for [`Sim::with_linked`]'s members, once both it and pe-api's ports are in place. pe-net's
    /// link statistics can't stand in: they arrive every `STATS_EVERY`, so at startup they often say nothing yet.
    fn seed_here(&self) {
        let Some(api) = &self.api else { return };
        for m in &self.linked {
            api.ports.shared.link(*m, true);
        }
    }

    /// The quit's bound, set locally (app.md 4): `None` follows the link ([`crate::leave::bound`]).
    pub fn with_leave_wait(mut self, wait: Option<Duration>) -> Sim {
        self.leave_wait = wait;
        self
    }

    /// Asks this member to leave (app.md 4): step 2 submits its `Leave` at the next tick, and nothing local after it.
    /// A machine with no member has nothing to leave.
    pub fn leave(&mut self) {
        if self.leaving == Leaving::Staying && self.local.is_some() {
            self.leaving = Leaving::Asked;
        }
    }

    /// Where the quit's wait stands ([`LeaveStatus`]).
    pub fn leave_status(&self) -> LeaveStatus {
        if let Leaving::JoinCancelled { inviter } = self.leaving {
            return if self.down.contains(&inviter) { LeaveStatus::Cancelled } else { LeaveStatus::Cancelling };
        }
        if !matches!(self.leaving, Leaving::Left { .. }) {
            return LeaveStatus::Pending;
        }
        if self.agree.leave_settled() {
            return LeaveStatus::Settled;
        }
        let me = self.local_member();
        let others: Vec<MemberKey> = self.agree.present().into_iter().filter(|m| Some(*m) != me).collect();
        // A member that closed its link with code 9 after this `Leave` has taken it off its list (M2 F6 A): the leave
        // took effect there, which is what its confirmation says.
        let confirmed = self.net_hook.as_ref().map(|h| h.left_confirmed()).unwrap_or_default();
        LeaveStatus::once_left(false, &others, &confirmed, &self.down)
    }

    /// The quit's bound: the local setting, or [`crate::leave::VIEWS`] smoothed view times between 5 and 15 s.
    pub fn leave_bound(&self) -> Duration {
        self.leave_wait.unwrap_or_else(|| crate::leave::bound(self.view_time.get()))
    }

    /// The other members of this member's epoch: those its `Leave` waits for.
    pub fn other_members(&self) -> Vec<MemberKey> {
        let me = self.local_member();
        self.agree.present().into_iter().filter(|m| Some(*m) != me).collect()
    }

    /// (The split-on-proof item) Plants `e` in the next tick's batch of agreement's events, which every consumer then
    /// reads as agreement's own (the network hook, news, settling): a test's way to hand this machine a proof an honest
    /// game can't produce.
    #[cfg(test)]
    pub(crate) fn plant_event(&mut self, e: AgreeEvent) {
        self.planted.push(e);
    }

    /// What the console should say since the last call (app.md 4: the leave's messages, and the network hook's, the
    /// join's).
    pub fn take_notices(&mut self) -> Vec<String> {
        if let Some(hook) = &mut self.net_hook {
            self.notices.extend(hook.take_notices());
        }
        let joined = self.notices.iter().rev().find(|n| crate::join::is_join_news(n)).cloned();
        if let Some(line) = joined {
            self.status_flash = Some((line, Instant::now() + self.status_flash_for));
            self.show_status();
        }
        std::mem::take(&mut self.notices)
    }

    /// Whether this machine holds a signed `Leave` by `m` that isn't final yet: S3's entries from a little below the
    /// final frame to past the present by stamp-ahead's largest lead, read only when a link drops.
    fn holds_leave_of(&self, m: MemberKey, present: Frame) -> bool {
        // (M2 F6) From a little below the settled frame (no final cut any more).
        let final_frame = self.settled_frame().map_or(0, |f| f.0);
        let ahead = (u64::try_from(crate::leave::SCAN.as_millis()).unwrap_or(u64::MAX))
            .saturating_mul(u64::from(self.clock.rate_hz()))
            .div_ceil(1000);
        (final_frame.saturating_sub(ahead)..present.0.saturating_add(ahead)).any(|f| {
            self.agree
                .entries_at(Frame(f))
                .is_some_and(|es| es.iter().any(|e| e.entry.author == m && pe_seams::is_leave(e)))
        })
    }

    /// A link went down (S4): the console says why, at once (app.md 4). A member still in this epoch whose `Leave` is
    /// in hand left before the session confirmed it; one already out of the epoch left as it should. One with no
    /// `Leave` dropped: pe-net dials it again (transport.md 6.5), so it may still come back, and the console and the
    /// menu say it dropped (as [`Sim::link_quiet`] does, if it hadn't already) until it is back or
    /// [`Sim::link_lost`].
    fn link_down(&mut self, peer: MemberKey, present: Frame, now: HostTime) {
        self.stats.links_down += 1;
        // A member that is leaving itself says only how its own quit ended (`SimThread::leave_and_stop`).
        if !self.down.insert(peer) || self.local_member() == Some(peer) || self.leaving != Leaving::Staying {
            self.unquiet(peer);
            return;
        }
        let notice = if !self.agree.present().contains(&peer) {
            if !self.was_member.0.contains(&peer) {
                // A joiner's link this member took before agreement named it (J), whose join then failed: it never
                // got in, so it didn't leave (the S1 harness's two joins by address at once).
                self.unquiet(peer);
                return;
            }
            // (M2 F6) The fold had it out first: crate::news told its leave from agreement's `Left` already, or tells it
            // here at once if that line still waits for its frame to settle (once either way).
            if self.news.left_was_told(peer) {
                self.unquiet(peer);
                self.set_link_note(None);
                self.refresh_lost_note();
                return;
            }
            self.news.left_told(peer);
            crate::leave::left(peer)
        } else if self.holds_leave_of(peer, present) {
            // At 3 players or more the rest confirm the `Leave` without it while they make the quorum (sim-rules 1.9).
            self.stranded.insert(peer);
            // Told here, so the fold's `Left` that follows says nothing more (crate::news).
            self.news.left_told(peer);
            if self.rest() == crate::leave::Rest::Ends {
                crate::leave::stranded(peer)
            } else {
                crate::leave::left(peer)
            }
        } else {
            // Said only once it is unheard on every path too ([`Sim::tell_drops`]): with the direct link down it may
            // still play through the others (@coordinator-opus's ruling, 2026-12-12).
            if !self.closed.contains(&peer) && self.quiet.insert(peer) {
                self.drop_pending.insert(peer, now);
            }
            return;
        };
        self.unquiet(peer);
        self.notices.push(notice);
        self.set_link_note(None);
        self.refresh_lost_note();
    }

    /// The transport lost a member's link for good (pe-net's `Lost`: it closed with a close, or its redial ran out
    /// of `T_redial`). With no `Leave` from it in hand, it stays a member; since M2 F6 it holds no join (crate::leave's
    /// `gone`). It is said closed only once unheard on every path too, and back when heard again or when its redial
    /// still reaches this one ([`Sim::link_up`]); a restarted process can't rechain yet (agreement.md 8). At n = 2
    /// every cut needs its vote, so the session can't go on: either player starts a new one (app.md 4, step 3). At 3
    /// or more the rest play on while they still make the quorum ([`Sim::rest`]; sim-rules 1.10).
    fn link_lost(&mut self, peer: MemberKey, present: Frame, now: HostTime) {
        self.stats.links_lost += 1;
        if self.closed.contains(&peer)
            || self.local_member() == Some(peer)
            || self.leaving != Leaving::Staying
            || !self.agree.present().contains(&peer)
            || self.holds_leave_of(peer, present)
        {
            return;
        }
        // (@ticket:primordial-engine/pe-app-after-a-dead-link-outlasts-t-redial-90-s-a, @engine-architect's design
        // read) A closed link is the transport's state, "no direct path to this member", not news about it: one
        // already said to have dropped is said closed at once; one still heard (by relay) only once it is unheard on
        // every path too ([`Sim::tell_drops`]).
        let told = self.unquiet(peer);
        self.closed.insert(peer);
        if told {
            self.tell_closed(peer, now);
        } else {
            self.drop_pending.insert(peer, now);
        }
    }

    /// Says `peer`'s link closed (crate::leave::gone), and puts up its lost note: it counts as out ([`Sim::rest`]).
    fn tell_closed(&mut self, peer: MemberKey, now: HostTime) {
        self.drop_told.insert(peer, now);
        let (opener, rest) = (self.link_notes.as_ref().is_some_and(|(_, o)| *o), self.rest());
        self.notices.push(crate::leave::gone(peer, opener, &rest));
        self.lost_note = Some(peer);
        self.set_link_note(Some(crate::leave::LinkNote::gone(peer, opener, &rest)));
    }

    /// What the rest of the session can do, as this machine sees it (sim-rules 1.10, @engine-architect): members out
    /// for good (links lost, or down with their `Leave` in hand) decide whether it ends; members said to have dropped
    /// (link quiet or down and unheard on every path, [`Sim::tell_drops`]), or that this machine shows as not
    /// responding with their link up (crate::responding), may still come back, and decide whether the rest wait for
    /// them first (@engine-architect's Low). A member whose link is quiet or down but that is still heard, so not said
    /// to have dropped, isn't waited for (@engine-architect's review of the relay-news ticket). `leaving`: this member is
    /// leaving itself, so it is out too.
    fn rest_with(&self, leaving: bool) -> crate::leave::Rest {
        let (mut members, me) = (self.agree.present(), self.local_member());
        // (M2 F6) A leaver's own `Leave` takes effect here as soon as it is folded, so the present set no longer holds
        // it: it still counts among the members its leave is judged against, out.
        if leaving
            && let Some(me) = me
            && !members.contains(&me)
        {
            members.push(me);
        }
        let (mut out, mut dropped) = (usize::from(leaving), Vec::new());
        for m in members.iter().copied().filter(|m| Some(*m) != me) {
            if (self.closed.contains(&m) && self.drop_told.contains_key(&m)) || self.stranded.contains(&m) {
                out += 1;
            } else if (self.down.contains(&m) && !self.drop_pending.contains_key(&m))
                || self.drop_told.contains_key(&m)
                || self.quiet_published.iter().any(|(k, _)| *k == m)
            {
                dropped.push(m);
            }
        }
        crate::leave::rest(members.len(), out, &dropped)
    }

    /// [`Sim::rest_with`] for a member that stays.
    fn rest(&self) -> crate::leave::Rest {
        self.rest_with(false)
    }

    /// The menu's lost-link note again, after another member's link dropped or came back: whether the rest play on,
    /// wait for a dropped member, or can't go on may have changed. Nothing if no link is lost.
    fn refresh_lost_note(&mut self) {
        let said = |m: &MemberKey| self.closed.contains(m) && self.drop_told.contains_key(m);
        let Some(peer) = self.lost_note.filter(said).or_else(|| self.closed.iter().rev().find(|m| said(m)).copied())
        else {
            return;
        };
        let (opener, rest) = (self.link_notes.as_ref().is_some_and(|(_, o)| *o), self.rest());
        self.lost_note = Some(peer);
        self.set_link_note(Some(crate::leave::LinkNote::gone(peer, opener, &rest)));
    }

    /// A member's link went quiet (S4's `LinkDegraded`): once it is unheard on every path too ([`Sim::tell_drops`]),
    /// the console and the menu say it dropped, and for how long it may come back (app.md 4, step 3).
    fn link_quiet(&mut self, peer: MemberKey, now: HostTime) {
        if self.down.contains(&peer)
            || self.closed.contains(&peer)
            || self.local_member() == Some(peer)
            || self.leaving != Leaving::Staying
            || !self.agree.present().contains(&peer)
            || !self.quiet.insert(peer)
        {
            return;
        }
        self.drop_pending.insert(peer, now);
    }

    /// Takes `peer` out of `quiet`, and out of its dropped line's state; whether it was said to have dropped.
    fn unquiet(&mut self, peer: MemberKey) -> bool {
        self.quiet.remove(&peer);
        self.drop_pending.remove(&peer);
        self.drop_told.remove(&peer).is_some()
    }

    /// (@ticket:primordial-engine/pe-app-don-t-tell-a-player-another-player-s-conn) The dropped and back lines of the
    /// `quiet` members, by whether they are heard on any path (`Agreement::last_heard`): one unheard for [`DROP_GRACE`]
    /// since its link went quiet or down and since it was last heard is said to have dropped; one said to have dropped
    /// and heard again since is said to be back, though its own link may still be down (it plays through the others).
    /// The link's own clocks (pe-net's redial, `Lost`) are unchanged: this is only what the player is told.
    fn tell_drops(&mut self, now: HostTime) {
        if self.leaving != Leaving::Staying {
            return;
        }
        let grace = i64::try_from(DROP_GRACE.as_nanos()).unwrap_or(i64::MAX);
        let present = self.agree.present();
        // Empty means "not known" (pe-agree while it awaits a base, as after an import's re-base): nothing is told
        // then, and nobody is taken out as a former member (@engine-architect's check on 323c8412b).
        if present.is_empty() {
            return;
        }
        // A member no longer present (its leave or a kick folded) is told by crate::news, never dropped or back
        // (@neon-reviewer's Low 1 on db48b58d8).
        let former: Vec<MemberKey> = (self.quiet.iter().chain(self.drop_pending.keys()).chain(self.drop_told.keys()))
            .filter(|m| !present.contains(m))
            .copied()
            .collect();
        let mut told_out = false;
        for m in former {
            told_out |= self.unquiet(m);
        }
        if told_out {
            // Its dropped note mustn't stay on the menu (@neon-reviewer's Low on 323c8412b).
            self.notes_after_back();
        }
        let agree = &*self.agree;
        let heard = |m: MemberKey| agree.last_heard(m).map(|t| t.0);
        let due: Vec<MemberKey> = (self.drop_pending.iter())
            .filter(|(m, since)| {
                let last = heard(**m).map_or(since.0, |t| t.max(since.0));
                present.contains(*m) && now.0.saturating_sub(last) >= grace
            })
            .map(|(m, _)| *m)
            .collect();
        let back: Vec<MemberKey> = (self.drop_told.iter())
            .filter(|(m, told)| present.contains(*m) && heard(**m).is_some_and(|t| t > told.0))
            .map(|(m, _)| *m)
            .collect();
        for m in due {
            self.drop_pending.remove(&m);
            if self.closed.contains(&m) {
                self.tell_closed(m, now);
                continue;
            }
            self.drop_told.insert(m, now);
            self.notices.push(crate::leave::dropped(m));
            self.set_link_note(Some(crate::leave::LinkNote::dropped(m)));
            self.refresh_lost_note();
        }
        for m in back {
            self.drop_told.remove(&m);
            self.drop_pending.insert(m, now);
            self.notices.push(crate::leave::back(m));
            self.notes_after_back();
        }
    }

    /// A member's link came up (S4's `LinkUp`): after [`Sim::link_quiet`] or [`Sim::link_down`], on the same
    /// connection or a redialled one, it is back. After [`Sim::link_lost`] too, if the other side's redial still
    /// reached this one: the note that it can't rejoin comes down.
    fn link_up(&mut self, peer: MemberKey) {
        self.came_up.insert(peer);
        self.down.remove(&peer);
        self.stranded.remove(&peer);
        self.closed.remove(&peer);
        // A member never said to have dropped or closed (still heard on another path) isn't said to be back either.
        if self.unquiet(peer) {
            self.notices.push(crate::leave::back(peer));
            self.notes_after_back();
        }
    }

    /// The menu's note after a member is back: a dropped one's, if any is still said to have dropped, while no link
    /// is lost; the lost one's otherwise.
    fn notes_after_back(&mut self) {
        if !self.drop_told.keys().any(|m| self.closed.contains(m)) {
            // No member is said closed any more: the note is a dropped one's, if any is still said dropped.
            self.lost_note = None;
            self.clear_link_note();
            let dropped = self.drop_told.keys().rev().find(|m| !self.closed.contains(m)).copied();
            if let Some(m) = dropped {
                self.set_link_note(Some(crate::leave::LinkNote::dropped(m)));
            }
        } else {
            self.refresh_lost_note();
        }
    }

    /// The members whose link is up now: up before the start or since, and not dropped, quiet or lost. A join's
    /// donors and a history's holders are asked among these only (@fable-reviewer): an announcement relayed by the
    /// dialled member names members this machine may have no link to. At a joiner's start, `linked` is the welcome's
    /// whole list whether or not each link has come up yet; [`crate::image::ASK_LIMIT`] bounds what such a member
    /// costs the join (@fable-reviewer).
    fn links_now(&self) -> Vec<MemberKey> {
        let (down, quiet, closed) = (&self.down, &self.quiet, &self.closed);
        let mut up: Vec<MemberKey> = (self.linked.iter().chain(&self.came_up))
            .copied()
            .filter(|k| !down.contains(k) && !quiet.contains(k) && !closed.contains(k))
            .collect();
        up.sort();
        up.dedup();
        up
    }

    /// The menu's note comes down, a lost link's too.
    fn clear_link_note(&mut self) {
        if let Some((notes, _)) = &self.link_notes {
            let mut n = notes.lock().unwrap_or_else(|e| e.into_inner());
            if n.is_some() {
                *n = None;
            }
        }
    }

    fn set_link_note(&mut self, note: Option<crate::leave::LinkNote>) {
        if let Some((notes, _)) = &self.link_notes {
            let mut n = notes.lock().unwrap_or_else(|e| e.into_inner());
            // A closed link's note stays: that player doesn't come back into this session. Only another closed link's
            // note replaces it (at 3 players or more, whether the rest play on changes). Set only on a change: each
            // new line redraws the menu's panel (@xr-eng).
            let keep = n.as_ref().is_some_and(|n| n.gone) && !note.as_ref().is_some_and(|x| x.gone);
            if !keep && *n != note {
                *n = note;
            }
        }
    }

    /// The menu's note about members' links (app.md 4.1): set on a link that drops, comes back or closes. `opener`:
    /// this machine opened the session, so a closed link's note says to make a new one.
    pub fn with_link_notes(mut self, notes: crate::leave::LinkNotes, opener: bool) -> Sim {
        self.link_notes = Some((notes, opener));
        self
    }

    /// The dash's pose for others (crate::dash_pose): this player's goes to every other member with a link up, on the
    /// Pose lane, and theirs come back into `poses` for the menu to draw. Display-only: the simulation never reads it.
    pub fn with_dash_poses(mut self, poses: crate::dash_pose::DashPoses) -> Sim {
        self.dash_poses = Some(poses);
        self
    }

    /// A standing desync told and chosen (crate::desync_choice): once a second the episode is read into notices and
    /// the dash's view, and the takes the player held on the People page are started here.
    pub fn with_desync_choice(mut self, shared: crate::desync_choice::DesyncChoice) -> Sim {
        self.desync_choice = Some((shared, Default::default()));
        self
    }

    /// The world's input delay, in frames (genesis.rs `input_delay_frames`, at most `MAX_INPUT_DELAY_FRAMES`): every
    /// own entry is stamped that far ahead of the shown present, the same on every action.
    pub fn with_input_delay(self, frames: u8) -> Sim {
        let frames = frames.min(crate::genesis::MAX_INPUT_DELAY_FRAMES);
        let lead = SimRate::new(self.clock.rate_hz())
            .map(|r| crate::stamp::StampLead::pinned(crate::stamp::LeadConfig::m1(r), frames));
        self.with_stamp_lead(lead)
    }

    /// The world's two delays as its genesis record carries them: B's display delay and the input delay. The opener
    /// and a joiner both take them from the record, so every member runs the same ones.
    pub fn with_record_delays(self, record: &crate::genesis::Genesis) -> Sim {
        self.with_display_delay(Duration::from_millis(u64::from(record.display_delay_ms)))
            .with_input_delay(record.input_delay_frames)
            // The session's cut grid (this build's settings, as its agreement's): a join's image bound rounds to it.
            .with_cut_every(crate::genesis::settings().cut_every(record.rate.hz()))
    }

    /// The lead controller (app.md 3.2), the world's fixed input delay of 0 by default ([`Sim::with_input_delay`]):
    /// `None` stamps this member's entries at the present, as a test of the receivers' side does; `Some` replaces the
    /// controller, for the retired adaptive one ([`crate::stamp::StampLead::new`]) or another fixed lead.
    pub fn with_stamp_lead(mut self, lead: Option<crate::stamp::StampLead>) -> Sim {
        self.lead = lead;
        self
    }

    /// The coalesced pose rollbacks' window in host time ([`crate::coalesce`]; default [`crate::coalesce::WINDOW`]):
    /// zero rolls back for every change at once.
    pub fn with_coalesce_window(mut self, window: Duration) -> Sim {
        self.coalesce = crate::coalesce::Coalesce::new(window).with_rate(self.clock.rate_hz());
        self.budget.set_need_span(need_span(window, self.clock.rate_hz()));
        self
    }

    /// Read the replay costs from `probe`: the one the replica was given (`ReplicaImpl::with_cost_probe`). A process
    /// that armed its own ([`crate::world::arm_cost_probe`]) needs none.
    pub fn with_cost_probe(mut self, probe: pe_replica::CostProbe) -> Sim {
        self.cost_probe = Some(probe);
        self
    }

    /// The replay costs so far, if the probe is armed.
    pub fn replay_costs(&self) -> Option<pe_replica::ReplayCostSummary> {
        let p = self.cost_probe.as_ref()?;
        Some(p.lock().unwrap_or_else(std::sync::PoisonError::into_inner).summary())
    }

    /// The cut grid's step in frames, `NodeConfig::cut_every` at the session's rate (fix (a): a join's image bound
    /// rounds up to a grid frame, so the window above its `Admit` always holds one).
    pub fn with_cut_every(mut self, frames: u64) -> Sim {
        self.cut_every = frames.max(1);
        self
    }

    /// Keep S3's events in `log` as well as counting them (a test's, or a diagnostic's: it grows without a bound).
    pub fn with_event_log(mut self, log: Arc<std::sync::Mutex<Vec<AgreeEvent>>>) -> Sim {
        self.event_log = Some(log);
        self
    }

    /// A test's picks: recorded, or repeated ([`PickPins`]).
    #[cfg(test)]
    pub(crate) fn with_pick_pins(mut self, pins: Arc<PickPins>) -> Sim {
        self.pick_pins = Some(pins);
        self
    }

    /// A test's skewed picks: each pick this member makes chooses another object in reach, or nothing
    /// (`physics_workers_trial`'s red control: pinned picks repeat the first run's, so they don't skew).
    #[cfg(test)]
    pub(crate) fn with_pick_skew(mut self) -> Sim {
        self.pick_skew = true;
        self
    }

    /// A test's copy of the final log, taken at each finalize ([`crate::replay::FinalEntries`]).
    #[cfg(test)]
    pub(crate) fn with_final_entries(mut self, entries: Arc<std::sync::Mutex<crate::replay::FinalEntries>>) -> Sim {
        self.final_entries = Some(entries);
        self
    }

    /// Keeps this session's final log for `--check-replay` ([`crate::replay`]): the opener's, whose history starts at
    /// frame 0. The console's `replay` then replays it from frame 0 on a thread of its own.
    pub fn with_replay_check(mut self, log: crate::replay::ReplayLog) -> Sim {
        self.replay = Some(log);
        self
    }

    /// A replay of the final log kept so far ([`Sim::with_replay_check`]), on its own thread, as the console's `replay`
    /// starts one; `None` without `--check-replay`.
    pub fn start_replay(&mut self) -> Option<std::io::Result<std::thread::JoinHandle<crate::replay::Verdict>>> {
        let log = self.replay.as_ref()?;
        let job = log.job(&*self.replica);
        let stack = crate::replay::MIN_STACK.max(crate::net::runner_settings().0.thread_stack());
        self.notices.push(format!("replay: replaying {} final cuts from frame 0 on a thread of its own", log.cuts()));
        Some(crate::replay::spawn(job, stack))
    }

    /// `fault` in place of this process's armed one ([`crate::fault::armed`]): a test gives one member a fault, which
    /// its replica injects too (`crate::world::ball_pit_replica_with`).
    #[cfg(test)]
    pub(crate) fn with_fault(mut self, fault: Arc<crate::fault::Fault>) -> Sim {
        self.fault = Some(fault);
        self
    }

    /// Runs pe-diverge for the local member (after [`Sim::with_local`]): step 1 routes the Repair lane to it, and
    /// step 5 hands it S3's events with the finalize results and routes its actions (app.md 3). It takes the physics
    /// self-test's start-up digest at its first step, on the simulation thread ([`crate::diverge`]). Fault bundles
    /// are written under `bundles` by a `pe-io` thread; `None` writes none. Without a local member, or if the thread
    /// cannot start, an error.
    pub fn with_diverge(
        mut self,
        cfg: pe_diverge::Config,
        bundles: Option<std::path::PathBuf>,
    ) -> std::io::Result<Sim> {
        let me = self.local_member().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "pe-diverge needs the local member (with_local)")
        })?;
        self.diverge = Some(crate::diverge::DivergeLoop::new(me, cfg, bundles)?);
        Ok(self)
    }

    /// (M2 F5 on the switch; api-eng/f5-live-plan.md) A joiner's start after its `JoinAdmitted` (`inviter` stamped
    /// its `Admit` at `stamp`): its agreement is `Node::awaiting_base`, announcing and keeping what members send; its
    /// replica is empty. Once [`DONOR_GRACE`] has passed it asks its donors in order for a signed image about 10 s
    /// back (crate::image), imports the first good one through pe-diverge, reads the member table from the imported
    /// world, starts agreement there (`Agreement::rebase`) and tells the inviter (`JoinImported`). Until then nothing
    /// drives the replica: no hand entry or edit goes in and no view goes out. A failed join is [`Sim::join_failed`].
    pub fn join_from_image(&mut self, inviter: MemberKey, stamp: Frame, now: HostTime) -> Result<(), String> {
        if self.diverge.is_none() {
            return Err("a join needs pe-diverge (with_diverge)".into());
        }
        self.image_join =
            Some(ImageJoin { inviter: Some(inviter), admit: Some(stamp), started: now, step_at: now, joiner: None });
        // Nothing of this machine's goes in below its own `Admit`, whose stamp may lead its present (@neon-reviewer).
        self.stamp_floor = self.stamp_floor.max(stamp);
        self.joining = Some(inviter);
        self.notices.push(crate::join::joining_here());
        self.catching_up = true;
        self.set_status(Some(crate::join::catching_up_status()));
        Ok(())
    }

    /// Each tick after pe-diverge's step (M2 F5): every member answers the image asks it gets (the donor's half,
    /// crate::image::serve), and a joiner drives its take of the world ([`Sim::join_from_image`]). `downs` are the
    /// links that dropped this tick.
    fn drive_images(&mut self, p: Frame, downs: &[MemberKey], now: HostTime) {
        let Some(d) = self.diverge.as_mut() else { return };
        let line = self.agree.line();
        let events = d.d.image_events();
        for ev in &events {
            if let pe_diverge::ImageEvent::Asked { asker, line: asked, at_or_below, at_least } = ev {
                self.stats.image_asks += 1;
                #[cfg(test)]
                if let Some(me) = self.local_member()
                    && *REFUSE_IMAGE.lock().unwrap_or_else(|e| e.into_inner()) == Some((me, *asker))
                {
                    crate::out!("image: forcing the inviter to answer NotHeld");
                    self.answer_ask(*asker, None);
                    continue;
                }
                if *asked != line {
                    self.answer_ask(*asker, None);
                } else if let Some(w) = &mut self.hold_waiters {
                    // A job runs: this ask waits for its answer (one at a time; @engine-architect).
                    if !w.contains(asker) {
                        w.push(*asker);
                    }
                } else {
                    self.hold_for(vec![*asker], *at_or_below, *at_least);
                }
            }
        }
        self.drive_hold();
        let mut acts = Vec::new();
        let up = self.links_now();
        let Some(run) = &mut self.image_join else { return };
        if let (None, Some(inviter)) = (&run.joiner, run.inviter)
            && now.secs_since(run.started) >= DONOR_GRACE.as_secs_f64()
        {
            let order = self.agree.donors(inviter, &up, p);
            let rate = u64::from(self.clock.rate_hz());
            // (Fix (a), @engine-architect) The image at or above this machine's `Admit`, with its hands in it.
            let (j, first) = match run.admit {
                Some(admit) => crate::image::Joiner::start_above(line, rate, order, admit, self.cut_every, p),
                None => crate::image::Joiner::start(line, rate, order, p),
            };
            run.joiner = Some(j);
            run.step_at = now;
            acts.extend(first);
        }
        // Only a world taken for pe-diverge checks its offer against the entries held here (@fable-reviewer's
        // condition): a first join holds none, and a history fetch's late entries below the image wait for its next
        // fetch (`below`).
        let taking = self.history_check.as_ref().is_some_and(|c| c.take.is_some());
        if let Some(j) = &mut run.joiner {
            let verifier = &*self.image_verifier;
            for ev in &events {
                let mut step = j.on_event(ev, verifier, p);
                // (M2 F6, @fable-reviewer's question 9) An image whose heads leave out an entry this machine holds
                // stamped below its frame would lack it for good: the job is fed only from the image's frame up, and a
                // recheck re-runs only my own history from there. It is refused, and the next member asked.
                let accepted = step.iter().find_map(|a| match a {
                    crate::image::JoinerAct::Accept { donor } => Some(*donor),
                    _ => None,
                });
                if let (true, Some(donor), Some(c)) = (taking, accepted, j.taken())
                    && let Some(n) = crate::image::lacks_held(c, &*self.agree)
                {
                    let why = format!(
                        "its image at frame {} leaves out {n} entries this machine holds below that frame",
                        c.frame.0
                    );
                    step = j.refuse_taken(donor, why, p);
                }
                if !step.is_empty() {
                    run.step_at = now;
                }
                acts.extend(step);
            }
            for k in downs {
                let step = j.on_link_down(*k, p);
                if !step.is_empty() {
                    run.step_at = now;
                }
                acts.extend(step);
            }
            let step = j.tick(p);
            if !step.is_empty() {
                run.step_at = now;
            }
            acts.extend(step);
        }
        let t_join = crate::join::T_JOIN.as_secs_f64();
        // (A2; the user's C2 (a)) A slow import that is still alive isn't given up on: while an image imports,
        // pe-diverge says when its donor stops serving (`ImageEvent::Lost`), and asks have their own limit, so this
        // bound only catches a join that has nothing under way at all.
        let importing = run.joiner.as_ref().is_some_and(|j| j.state() == crate::image::JoinerState::Importing);
        if acts.is_empty() && !importing && now.secs_since(run.step_at) > t_join {
            acts.push(crate::image::JoinerAct::Failed(format!("the join took no step for {} s", t_join as u64)));
        }
        for act in acts {
            self.join_act(act, line, now);
        }
    }

    /// One of the joiner's acts ([`Sim::drive_images`]).
    fn join_act(&mut self, act: crate::image::JoinerAct, line: pe_seams::LineId, now: HostTime) {
        use crate::image::JoinerAct;
        let me = self.local_member();
        let links = self.links_now();
        let history = self.image_join.as_ref().is_some_and(|r| r.inviter.is_none());
        let Some(d) = self.diverge.as_mut() else { return };
        match act {
            JoinerAct::Ask { from, at_or_below, at_least } => {
                // (Join alignment A1) A joiner's ask goes after its own `Admit`, so the donor's fold judges it and
                // counts this machine present before it answers: no wait on the donor having received it some other
                // way. The donor's keep rule takes exactly this from a sender it doesn't keep yet (@world-chunks).
                if self.joining.is_some()
                    && let Some(me) = me
                    && let Some((lane, bytes)) = self.agree.admit_message(me)
                    && let Some(net) = &mut self.net
                {
                    net.send(from, lane, bytes.into());
                    self.stats.own_admits_sent += 1;
                }
                d.d.ask_image(from, line, at_or_below, at_least, now)
            }
            // (A4; C5 (b)) A history image becomes a re-run job's base beside the live world; a join's is imported.
            JoinerAct::Accept { donor } if history => d.d.accept_history(donor, &mut *self.replica, now),
            JoinerAct::Accept { donor } => d.d.accept_offer(donor, &mut *self.replica, now),
            JoinerAct::Refuse { donor } => d.d.refuse_offer(donor),
            JoinerAct::Rebase { frame, heads, nonces } if history => {
                // (A4) The job is based on the image: agreement re-bases once its root is checked (off the simulation
                // thread), now if it already is. The replica feeds the job from the first advance after it sees the
                // check, which may come before this tick's `Sim::check_history` (row 5: the job read the image's frame
                // while agreement still kept from the old base, and the feed was gone).
                let donor = self.image_join.take().and_then(|r| r.joiner).and_then(|j| j.asked());
                if let Some(c) = &mut self.history_check {
                    c.donor = donor.unwrap_or(c.donor);
                    c.pending = Some((frame, heads, nonces));
                }
                self.rebase_history();
            }
            JoinerAct::Rebase { frame, heads, nonces } => {
                // The member table at the image's frame, read from the imported world, whose root matched the
                // signed one (never from the offer: @fable-reviewer).
                let Some(table) = crate::api::snapshot_of(&*self.replica).map(|w| w.members().collect::<Vec<_>>())
                else {
                    return self.fail_join("the imported world has no member table".into(), now);
                };
                if let Err(e) = self.agree.rebase(frame, &table, &heads) {
                    return self.fail_join(format!("agreement couldn't start from the image ({e:?})"), now);
                }
                self.stats.join_image_at = Some(frame);
                // Each head's nonce, checked against its chain: this member then serves images whose heads are
                // chains it holds no first entry of (@neon-reviewer).
                self.chain_nonces.extend(nonces);
                let Some(run) = self.image_join.take() else { return };
                self.mesh_store_due = true;
                // A history fetch's image re-bases through `Sim::check_history` instead.
                if let Some(inviter) = run.inviter {
                    self.joining = None;
                    if let Some(net) = &mut self.net {
                        net.send(inviter, Lane::Protocol, crate::join::AppMsg::JoinImported.encode().into());
                        // (Join alignment C4 (b), the user's choice) This machine's `Admit` goes to every member
                        // it links to with its first actions, so most hold both together and none drops the
                        // actions for want of it.
                        if let Some(me) = me
                            && let Some((lane, bytes)) = self.agree.admit_message(me)
                        {
                            let bytes = bytes::Bytes::from(bytes);
                            for k in links.iter().filter(|k| **k != me) {
                                net.send(*k, lane, bytes.clone());
                                self.stats.own_admits_sent += 1;
                            }
                        }
                    }
                    self.notices.push(crate::join::imported_here());
                }
            }
            JoinerAct::Failed(why) => {
                // Every donor's reason, for the log: the menu's line names only the last (the session-row flake, where
                // a NotHeld from one donor and T_join on the other read as T_join alone).
                if let Some(j) = self.image_join.as_ref().and_then(|r| r.joiner.as_ref()) {
                    let each: Vec<String> =
                        j.refused.iter().map(|(k, w)| format!("{}: {w}", crate::leave::player(*k))).collect();
                    crate::out!("image: no member gave the world; each one's reason: {}", each.join("; "));
                }
                self.fail_join(why, now)
            }
        }
    }

    /// (M2 F6 E) Hold a state at or below `at_or_below` for `askers`: one held at once answers them now; a re-step off
    /// the simulation thread (`HoldAt::Pending`) makes them the job's waiters ([`Sim::drive_hold`]); none refuses them.
    fn hold_for(&mut self, askers: Vec<MemberKey>, at_or_below: Frame, at_least: Option<Frame>) {
        let r = self.replica.hold_at(at_or_below, at_least, &*self.agree);
        match r {
            // (Fix (a)) Nothing at or above the joiner's `Admit` within this donor's bound yet: not yet, with the
            // donor's estimate of when its bound passes it (at least 100 ms; @engine-architect).
            pe_seams::HoldAt::NotYet { retry_after_frames } => self.not_yet(askers, retry_after_frames),
            // (S1) Held below what this world lacks: not yet while what brings it in is in flight, else NotHeld.
            pe_seams::HoldAt::Lacking { why, .. } => match self.lacking_wait(why) {
                Some(retry_after_frames) => self.not_yet(askers, retry_after_frames),
                None => {
                    for a in askers {
                        self.answer_ask(a, None);
                    }
                }
            },
            pe_seams::HoldAt::Held(f, root, heads) => {
                for a in askers {
                    self.answer_ask(a, Some((f, root, heads.clone())));
                }
            }
            pe_seams::HoldAt::Pending => {
                self.hold_waiters = Some(askers);
                self.hold_bounds = (at_or_below, at_least);
            }
            pe_seams::HoldAt::Nothing => {
                for a in askers {
                    self.answer_ask(a, None);
                }
            }
        }
    }

    /// (M2 F6 E, @engine-architect's ruling and precisions) Each tick: the pending hold's answer, once its job is done.
    /// Every waiter whose ask still stands at or above the held frame is served first, so no new hold releases the
    /// state before a serve names it; then a waiter whose ask fell below it gets a fresh hold at its own bound. A job
    /// that held nothing, or not yet, refuses only the waiters its bounds cover (a hold of theirs would fail the same
    /// way); the rest get holds of their own (@neon-reviewer's High 2). A job whose waiters' asks all went (answered,
    /// or the asker gone) is cancelled.
    fn drive_hold(&mut self) {
        use crate::image::HoldStep;
        let Some(waiters) = self.hold_waiters.take() else { return };
        let Some(d) = self.diverge.as_ref() else { return };
        let open: Vec<(MemberKey, Frame, Option<Frame>)> =
            waiters.iter().filter_map(|k| d.d.image_ask(*k).map(|(b, least)| (*k, b, least))).collect();
        let done = self.replica.hold_done();
        // (@design-reviewer's M1) The replica keeps a `NotYet` out of a pending hold (`hold_done`'s `HoldAt`), and the
        // askers it covers are told so, never `NotHeld`.
        let step = done.as_ref().map(|r| match r {
            pe_seams::HoldAt::Held(f, _, _) => crate::image::HoldDone::Held(*f),
            pe_seams::HoldAt::NotYet { retry_after_frames } => {
                crate::image::HoldDone::NotYet { retry_after_frames: *retry_after_frames }
            }
            pe_seams::HoldAt::Lacking { why, .. } => match self.lacking_wait(*why) {
                Some(retry_after_frames) => crate::image::HoldDone::NotYet { retry_after_frames },
                None => crate::image::HoldDone::Nothing,
            },
            pe_seams::HoldAt::Nothing | pe_seams::HoldAt::Pending => crate::image::HoldDone::Nothing,
        });
        match crate::image::hold_step(step, self.hold_bounds, open) {
            HoldStep::Wait(w) => self.hold_waiters = Some(w),
            HoldStep::Cancel => self.replica.cancel_hold(),
            HoldStep::Done { serve, refuse, not_yet, retry_after_frames, fresh } => {
                let held = match done {
                    Some(pe_seams::HoldAt::Held(f, root, heads)) => Some((f, root, heads)),
                    _ => None,
                };
                for k in serve {
                    self.answer_ask(k, held.clone());
                }
                for k in refuse {
                    self.answer_ask(k, None);
                }
                self.not_yet(not_yet, retry_after_frames);
                for (k, b, least) in fresh {
                    match &mut self.hold_waiters {
                        Some(w) => w.push(k),
                        None => self.hold_for(vec![k], b, least),
                    }
                }
            }
        }
    }

    /// (S1, tier 2 run 49638189118; the settled shape) A donor held below what its world lacks (`HoldAt::Lacking`):
    /// the frames until it is asked again ([`crate::image::FETCH_WAIT`]) while what brings that in is in flight, `None`
    /// (`NotHeld`) otherwise ([`crate::image::lacking_answer`]). Read at the answer, after this tick's agreement
    /// events: a history fetch, or a world taken, that hasn't swapped yet, or a fetch queued behind one (`below`); a
    /// lost re-run's catch-up still trying.
    fn lacking_wait(&self, why: pe_seams::Lacking) -> Option<u64> {
        let flight = crate::image::InFlight {
            fetch: self.history_check.as_ref().is_some_and(|c| c.swaps.is_some()) || self.below.is_some(),
            catchup: self.lost_catchup.as_ref().is_some_and(|l| !l.gave_up),
        };
        let wait = crate::image::lacking_answer(why, flight)?;
        let rate = u64::from(self.clock.rate_hz()).max(1);
        Some(u64::try_from(wait.as_micros()).unwrap_or(u64::MAX).saturating_mul(rate).div_ceil(1_000_000))
    }

    /// (Fix (a)) Refuse `askers` `NotYet`: nothing at or above their `Admit` within this donor's bound yet, with the
    /// donor's estimate of when its bound passes it (at least 100 ms; @engine-architect).
    /// Each asker's first `NotYet`, and each change of its cause, is logged with the term behind it
    /// ([`not_yet_term`]).
    fn not_yet(&mut self, askers: Vec<MemberKey>, retry_after_frames: u64) {
        let rate = u64::from(self.clock.rate_hz()).max(1);
        let retry_after_us = (retry_after_frames.saturating_mul(1_000_000) / rate).max(100_000);
        let status = self.replica.rerun_status();
        let unapplied = [status.unapplied_from, status.lost].into_iter().flatten().min();
        if let Some(d) = self.diverge.as_mut() {
            for a in askers {
                if let Some((bound, least)) = d.d.image_ask(a) {
                    let term = not_yet_term(bound, status.lacked_from, unapplied, status.under_way);
                    if self.not_yet_said.get(&a) != Some(&term) {
                        let least = least.map_or_else(|| "-".to_string(), |l| l.0.to_string());
                        crate::out!(
                            "image: {} told not yet (ask {least}..={}, again in {} ms): {term}",
                            crate::leave::player(a),
                            bound.0,
                            retry_after_us / 1000
                        );
                        self.not_yet_said.insert(a, term);
                    }
                }
                self.stats.image_answers += 1;
                self.stats.image_not_yets += 1;
                d.d.refuse_image(a, pe_diverge::ImageRefusal::NotYet { retry_after_us });
            }
        }
    }

    /// (M2 F5) Answer `asker`'s image ask as a donor with the state held (`None`: refused): the heads' chain nonces
    /// from agreement or the images this member re-based on, the frame signed (crate::image::serve).
    fn answer_ask(&mut self, asker: MemberKey, held: Option<(Frame, pe_seams::Hash, Vec<pe_seams::ChainHead>)>) {
        self.stats.image_answers += 1;
        self.not_yet_said.remove(&asker);
        let nonces: BTreeMap<pe_seams::ChainId, pe_diverge::Nonce> = (held.iter())
            .flat_map(|(_, _, heads)| heads.iter())
            .filter_map(|h| {
                let n = self.agree.chain_nonce(h.chain).or_else(|| self.chain_nonces.get(&h.chain).copied());
                n.map(|n| (h.chain, n))
            })
            .collect();
        let Some(d) = self.diverge.as_mut() else { return };
        let agree = &mut *self.agree;
        match crate::image::serve(held, |c| nonces.get(&c).copied(), |pt| agree.offer_sig(pt)) {
            Ok((frame, root, sig, heads)) => d.d.serve_image(asker, frame, root, sig, heads, &mut *self.replica),
            Err(why) => d.d.refuse_image(asker, why),
        }
    }

    /// (A4) The history image's root checked: agreement re-bases at its frame, the table read from the checked image,
    /// before the replica's next advance feeds the job (called where the image is based and each tick).
    fn rebase_history(&mut self) {
        let status = self.replica.rerun_status();
        let checked = |frame: Frame| status.history.is_some_and(|h| h.checked && h.base == frame);
        let Some(c) = &mut self.history_check else { return };
        if !c.pending.as_ref().is_some_and(|(frame, _, _)| checked(*frame)) {
            return;
        }
        let Some((frame, heads, nonces)) = c.pending.take() else { return };
        if c.take.is_some() {
            // (M2 F6) A world taken lacks no entry: a desync is one set digest with two roots, so this member holds
            // every action the image applied, and agreement keeps them. It is not re-based (a re-base above a frame the
            // live line still steps or rolls back to would strand it); the job is fed from agreement as it stands.
            c.base = Some(frame);
            return;
        }
        let table = (self.replica.history_base_snapshot())
            .and_then(|(_, s)| s.downcast::<pe_world::WorldSnapshot>().ok())
            .map(|w| w.members().collect::<Vec<_>>());
        let rebased = table.map(|t| self.agree.rebase(frame, &t, &heads));
        if let Some(Ok(())) = rebased {
            self.chain_nonces.extend(nonces);
            if let Some(c) = &mut self.history_check {
                c.base = Some(frame);
            }
            // An entry reported during the fetch at or above the image's frame is in the actions from there: no
            // second fetch for it (@fable-reviewer).
            if self.below.is_some_and(|(f, _)| f >= frame) {
                self.below = None;
            }
        } else {
            // The job must not swap in a history agreement never re-based onto (@engine-architect's M1).
            self.replica.cancel_history();
            crate::out!(
                "history: agreement couldn't start from the fetched history ({rebased:?}): this machine's world \
                 parts from the others'"
            );
            self.history_check = None;
            self.history_rerun = None;
        }
    }

    /// (M2 F5 D; design note 6.2, @coordinator-opus's ruling A) Each tick after agreement's events: an entry below
    /// this member's base (`AgreeEvent::BelowBase`) starts a history fetch, its author asked first, then the other
    /// present members; one reported while a fetch runs waits for it (the lowest kept). While it runs the replica
    /// isn't driven: the player's world stands still ([`SimStats::history_longest_ns`]). Then the history's check:
    /// the first comparison of this member's signature at or above the new base with a member other than the donor
    /// must be in step, or the history is refused and fetched again from another holder.
    fn check_history(&mut self, events: &[AgreeEvent], p: Frame, now: HostTime) {
        for e in events {
            if let AgreeEvent::BelowBase { at, author } = e
                && self.below.is_none_or(|(f, _)| *at < f)
            {
                self.below = Some((*at, *author));
            }
        }
        // (A4) The job based on the history image: once it swapped, the history is in the live line (the fetch's span
        // ends there); once it failed, the history can't be had here, which is any desync (the coordinator's ruling).
        let status = self.replica.rerun_status();
        // A wrong image (its root isn't the signed one): the donor's fault, so the next holder is asked.
        if let Some(c) = &self.history_check
            && c.swaps.is_some()
            && status.history_mismatches > c.mismatches
        {
            let (donor, at, author, take, catchup) = (c.donor, c.at, c.author, c.take.clone(), c.catchup);
            let mut skip = c.skip.clone();
            skip.push(donor);
            crate::out!(
                "history: {}'s image wasn't the one it signed; asking another player",
                crate::leave::player(donor)
            );
            self.history_check = None;
            match take {
                Some((from, at_least)) => {
                    let from = from.into_iter().filter(|k| !skip.contains(k)).collect();
                    self.start_take(from, at_least, p, now, catchup);
                }
                None => self.start_history(at, author, &skip, p, now),
            }
            return;
        }
        self.rebase_history();
        if let Some(c) = &mut self.history_check
            && let Some(at_base) = c.swaps
        {
            if status.history_failed > c.failed {
                let took = c.take.is_some().then_some(c.catchup);
                self.history_check = None;
                self.history_rerun = None;
                crate::out!(
                    "history: the re-run from the fetched history failed: this machine's world parts from the others'"
                );
                if let Some(catchup) = took {
                    self.take_ended(catchup, false, now);
                }
            } else if status.history_swaps > at_base {
                c.swaps = None;
                let (catchup, donor) = (c.catchup, c.donor);
                if c.take.take().is_some() {
                    // A world taken is in once its re-run swapped in: the pairs say the rest (pe-diverge). A lost
                    // re-run's catch-up waits for its first comparison with another member ([`Sim::catch_up_lost`]).
                    self.history_check = None;
                    if let Some(l) = self.lost_catchup.as_mut().filter(|l| catchup && l.taking) {
                        l.verify = Some((donor, p, now));
                    }
                    self.take_ended(catchup, true, now);
                }
            }
        }
        // The fetch's cost runs until the history is in the live line and agreement's chains link through it again:
        // this member counts itself present (@engine-architect: a re-base below the base isn't done until then).
        let present = self.local_member().is_some_and(|me| self.agree.present().contains(&me));
        if let Some(c) = &mut self.history_check
            && c.swaps.is_none()
            && c.base.is_some()
            && !present
            && !c.told_absent
            && self.history_rerun.is_some_and(|s| now.secs_since(s) > crate::join::T_JOIN.as_secs_f64())
        {
            c.told_absent = true;
            crate::out!(
                "history: the history is in, but this machine isn't counted present yet (its chains still relink)"
            );
        }
        if self.history_check.as_ref().is_some_and(|c| c.swaps.is_none() && c.base.is_some())
            && present
            && let Some(started) = self.history_rerun.take()
        {
            let took = u64::try_from(now.0.saturating_sub(started.0)).unwrap_or(0);
            self.stats.history_done += 1;
            self.stats.history_longest_ns = self.stats.history_longest_ns.max(took);
        }
        if let Some(c) = &self.history_check
            && let Some(base) = c.base
            && c.swaps.is_none()
            && self.image_join.is_none()
            && let Some(me) = self.local_member()
        {
            let verdict = history_verdict(&self.agree.pair_states(), me, c.donor, base);
            if verdict == Some(true) {
                self.history_check = None;
            } else if verdict == Some(false) {
                let (donor, at, author) = (c.donor, c.at, c.author);
                let mut skip = c.skip.clone();
                skip.push(donor);
                self.notices.push(format!(
                    "history: the image from {} put this machine out of step; fetching it from another player",
                    crate::leave::player(donor)
                ));
                self.history_check = None;
                self.start_history(at, author, &skip, p, now);
            }
        }
        // One fetch at a time: another waits while one's job hasn't swapped (the lowest entry kept for it).
        if self.image_join.is_none()
            && self.history_check.as_ref().is_none_or(|c| c.swaps.is_none())
            && let Some((at, author)) = self.below.take()
        {
            self.start_history(at, author, &[], p, now);
        }
    }

    /// (M2 F6) Take a world for pe-diverge ([`pe_diverge::Action::TakeWorld`]): a history fetch of a signed image from
    /// the first of `from` that serves one, at or above `at_least` when set; its image becomes a re-run job's base, so
    /// the player never freezes. One fetch at a time: while one runs, pe-diverge is told this one failed, and asks
    /// again after its settling.
    /// A catch-up's take (`catchup`, [`Self::catch_up`]) is the same fetch, its end kept from pe-diverge.
    fn start_take(&mut self, from: Vec<MemberKey>, at_least: Option<Frame>, p: Frame, now: HostTime, catchup: bool) {
        let me = self.local_member();
        // A member whose link is down, quiet or closed isn't asked; one with no link news is (a take names members that
        // signed lately).
        let (down, quiet, closed) = (&self.down, &self.quiet, &self.closed);
        let gone = |k: &MemberKey| down.contains(k) || quiet.contains(k) || closed.contains(k);
        let holders: Vec<MemberKey> = from.iter().copied().filter(|k| Some(*k) != me && !gone(k)).collect();
        if holders.is_empty()
            || self.image_join.is_some()
            || self.history_check.as_ref().is_some_and(|c| c.swaps.is_some())
        {
            self.take_ended(catchup, false, now);
            return;
        }
        let line = self.agree.line();
        let rate = u64::from(self.clock.rate_hz());
        let grid = self.cut_every;
        let bound = if catchup { self.catchup_bound(at_least) } else { self.take_bound(at_least) };
        let Some(bound) = bound else {
            // The rollback floor hasn't passed the desync's frame yet: asked again each tick until it has. A catch-up
            // whose settled frame isn't above the copy yet fails and backs off: the stalled gap grows a frame a frame,
            // and the settled frame keeps up with the present, so a later one gets past it.
            if catchup {
                self.take_ended(catchup, false, now);
            } else {
                self.take_waiting = Some((from, at_least));
            }
            return;
        };
        let (j, acts) = crate::image::Joiner::take(line, rate, holders, at_least, grid, bound, p);
        let donor = j.asked().unwrap_or(from[0]);
        self.image_join = Some(ImageJoin { inviter: None, admit: None, started: now, step_at: now, joiner: Some(j) });
        let s = self.replica.rerun_status();
        self.history_check = Some(HistoryCheck {
            donor,
            base: None,
            at: at_least.unwrap_or(p),
            author: donor,
            skip: Vec::new(),
            swaps: Some(s.history_swaps),
            failed: s.history_failed,
            mismatches: s.history_mismatches,
            pending: None,
            told_absent: false,
            take: Some((from, at_least)),
            catchup,
        });
        if !catchup {
            self.stats.takes += 1;
        }
        // No fetch span (`history_rerun`): a take is no history fetch, and nothing reads one for it, so none is left
        // behind on any of its exits (@api-eng's and @neon-reviewer's Lows).
        for act in acts {
            self.join_act(act, line, now);
        }
    }

    /// The frame a world taken is asked at or below ([`take_bound`]).
    fn take_bound(&self, at_least: Option<Frame>) -> Option<Frame> {
        take_bound(self.replica.frame(), at_least)
    }

    /// (M2 S1, @engine-architect's Medium) The frame a catch-up's image is asked at or below: the live frame, capped
    /// at the settled frame h. Below h every present member's entries are held here, so no entry stamped below the
    /// image's frame can arrive after it (a signer's heads naming one not yet here, or one no signer included, either
    /// of which would step this machine back below the image onto the old line's keyframes, which lack the stalled
    /// job's entry). A take needs two things of what this machine holds (S1 finding 3, @engine-architect): every entry
    /// below the image's frame named in the chain log, which nothing prunes (the heads check, `image::lacks_held`),
    /// and the entries from that frame up in memory for its job's feed, so a lost re-run's catch-up asks at or above
    /// `kept_from` too. `None` with no settled frame, or one not above `at_least` (the copy's frame).
    fn catchup_bound(&self, at_least: Option<Frame>) -> Option<Frame> {
        let h = self.settled_frame()?;
        take_bound(self.replica.frame().min(h), at_least)
    }

    /// A take ended: pe-diverge's goes back to it ([`Self::took`]); a catch-up's is counted, and a failed one backs
    /// off [`CATCHUP_RETRY`] before a still-stalled re-run tries again.
    fn take_ended(&mut self, catchup: bool, ok: bool, now: HostTime) {
        if !catchup {
            self.took(ok, now);
            return;
        }
        if !ok {
            self.stats.catchups_failed += 1;
            self.catchup_retry = Some(now.plus(CATCHUP_RETRY));
        }
        if let Some(l) = self.lost_catchup.as_mut().filter(|l| l.taking) {
            l.taking = false;
            if !ok {
                l.failed += 1;
                self.lost_failed();
            }
        }
    }

    /// (S1 finding 3) A lost re-run's catch-up failed: past [`LOST_TAKES`], this machine gives the lost frame up
    /// (`Agreement::give_up_hole`), so its pairs read out of sync with the reason said ([`LOST_GAVE_UP`]), and
    /// pe-diverge repairs it. No catch-up of its own follows for this loss: one taker at a time (@diverge-eng).
    fn lost_failed(&mut self) {
        let Some(l) = self.lost_catchup.as_mut().filter(|l| !l.gave_up && l.failed >= LOST_TAKES) else { return };
        l.gave_up = true;
        let since = l.since;
        crate::out!(
            "re-run: no other player's copy of the world could be caught up from after {LOST_TAKES} tries: repairing \
             it as out of sync from frame {}",
            since.0
        );
        self.desync.set_reason(Some(LOST_GAVE_UP.to_string()));
        self.agree.give_up_hole(since);
        if self.lost_shown {
            self.lost_shown = false;
            self.show_status();
        }
    }

    /// (S1 finding 3; @coordinator-opus's rulings on the shape @engine-architect, @diverge-eng and @fable-reviewer
    /// agreed) The replica lost a late action's re-run (`RerunStatus::lost`): its world lacks that action, and with it
    /// every frame from there, so no other member signs a world like it. This machine takes a signed image that holds
    /// the action, as a stalled re-run's catch-up does ([`Self::catch_up`]): any present member may serve it, at or
    /// below the settled frame h ([`Self::catchup_bound`]) and above the frame lost. Its pairs read "catching up"
    /// meanwhile, which is what this machine is.
    /// - The take needs two things of what this machine holds: every entry below the image's frame named in the chain
    ///   log, which nothing prunes, and the entries from that frame up in memory for its job's feed. So the image is
    ///   asked at or above `kept_from` too (@engine-architect).
    /// - A world taken is checked as a history fetch's is ([`history_verdict`]): its first comparison with a member
    ///   other than its donor. In step, or no such member present (at two players the swap is the check: the image
    ///   matched the donor's signature and this machine's heads), or none compared within [`crate::join::T_JOIN`]:
    ///   done.
    ///   Out of step: that pair reads out of sync, so pe-diverge's repair takes over (one taker), and this ends.
    /// - [`LOST_TAKES`] takes nobody served give the frame up to pe-diverge ([`Self::lost_failed`]). Never while a pair
    ///   of this machine's reads out of sync, or pe-diverge takes: then pe-diverge's repair is the one taker.
    /// - Alone, nobody holds a world to take: the player is told once ([`LOST_ALONE`]), and a member who comes later is
    ///   asked then.
    fn catch_up_lost(&mut self, p: Frame, now: HostTime) {
        let s = self.replica.rerun_status();
        match (s.lost, self.lost_catchup.as_mut()) {
            (Some(f), Some(l)) => l.since = l.since.min(f),
            (Some(f), None) => {
                self.lost_catchup = Some(LostCatchup {
                    since: f,
                    seen: now,
                    taking: false,
                    failed: 0,
                    verify: None,
                    waiting: None,
                    gave_up: false,
                    alone_told: false,
                });
            }
            (None, _) => {}
        }
        let me = self.local_member();
        let pairs = self.agree.pair_states();
        let present = self.agree.present();
        let Some(l) = self.lost_catchup.as_mut() else { return };
        if let Some((donor, base, at)) = l.verify
            && let Some(me) = me
        {
            let third = present.iter().any(|k| *k != me && *k != donor);
            let verdict = if third { history_verdict(&pairs, me, donor, base) } else { Some(true) };
            match verdict {
                None if now.0.saturating_sub(at.0)
                    < i64::try_from(crate::join::T_JOIN.as_nanos()).unwrap_or(i64::MAX) =>
                {
                    return;
                }
                // Done: a loss standing now is a new one, and starts afresh next tick (@engine-architect's Low 1).
                None | Some(true) => {
                    self.lost_catchup = None;
                    return;
                }
                Some(false) => {
                    // The status line comes down here, so `check_lost` never reads this end as caught up
                    // (@neon-reviewer's Medium 2b).
                    if self.lost_shown {
                        self.lost_shown = false;
                        self.show_status();
                    }
                    crate::out!(
                        "re-run: the copy of the world from {} put this machine out of step; pe-diverge repairs it",
                        crate::leave::player(donor)
                    );
                    self.lost_catchup = None;
                    return;
                }
            }
        }
        if l.taking {
            return;
        }
        // The loss is gone (a world taken is in, or pe-diverge's repair brought it in): the catch-up is over.
        if s.lost.is_none() {
            self.lost_catchup = None;
            return;
        }
        // While a job runs (pe-diverge's recheck included) nothing is taken; the loss stands meanwhile.
        let Some(lost) = s.lost_since else { return };
        if l.gave_up {
            return;
        }
        let desynced = me.is_some_and(|me| {
            pairs.iter().any(|v| (v.a == me || v.b == me) && matches!(v.state, pe_seams::PairState::Desynced { .. }))
        });
        if s.history.is_some()
            || s.job.is_some()
            || desynced
            || self.image_join.is_some()
            || self.history_check.is_some()
            || self.take_waiting.is_some()
            || self.diverge.as_ref().is_none_or(|d| d.d.taking())
            || self.catchup_retry.is_some_and(|t| now < t)
        {
            return;
        }
        let from: Vec<MemberKey> = present.into_iter().filter(|k| Some(*k) != me).collect();
        let at_least = Frame(lost.0.saturating_add(1)).max(self.agree.kept_from());
        // Until the settled frame passes the image's lowest frame (just after a return, h still climbs through the
        // backlog), no image can be asked; and for up to LOST_ASK_WAIT none is asked until h is within LOST_ASK_TRAIL
        // of the present, below which no donor serves one. Waiting costs no try.
        let trail = u64::try_from(LOST_ASK_TRAIL.as_nanos()).unwrap_or(u64::MAX) * u64::from(self.clock.rate_hz())
            / 1_000_000_000;
        let bound = self.catchup_bound(Some(at_least));
        let near = bound.is_some_and(|b| b.0.saturating_add(trail) >= p.0);
        let Some(l) = self.lost_catchup.as_mut() else { return };
        if from.is_empty() {
            if !l.alone_told {
                l.alone_told = true;
                self.notices.push(LOST_ALONE.to_string());
            }
            return;
        }
        // A member came after the alone notice: the catch-up is told as usual (@engine-architect's Low 2).
        l.alone_told = false;
        if bound.is_none() {
            return;
        }
        let waited = l.waiting.get_or_insert(now);
        let wait = i64::try_from(LOST_ASK_WAIT.as_nanos()).unwrap_or(i64::MAX);
        if !near && now.0.saturating_sub(waited.0) < wait {
            return;
        }
        l.waiting = None;
        l.taking = true;
        self.stats.catchups += 1;
        crate::out!(
            "re-run: a late action from frame {} couldn't be replayed here; taking another player's copy of the world",
            lost.0
        );
        self.start_take(from, Some(at_least), p, now, true);
    }

    /// (M2 S1; the user's slow-player rulings: the world never freezes, catch-up is always automatic) A late entry's
    /// re-run whose copy can't beat real time (stalled: at most 1.25x over 5 s, replica.md P5) would chase the present
    /// for good. The others have signed states past its copy, and this machine holds every entry they applied, so it
    /// takes a signed image above the copy as a world taken (no agreement re-base; its heads checked against the
    /// entries held here), whose job supersedes the stalled one and swaps in. Any present member may serve it. One at
    /// a time, never during a history fetch or a world pe-diverge takes; a failed one is tried again after
    /// [`CATCHUP_RETRY`] if the re-run is still stalled.
    fn catch_up(&mut self, p: Frame, now: HostTime) {
        let s = self.replica.rerun_status();
        let Some(job) = s.job.filter(|j| j.stalled) else { return };
        // A desync's own take goes first (@api-eng's Low 2): its world re-bases the job anyway. Without pe-diverge,
        // which carries the image asks, none is made (@neon-reviewer's Low 3).
        if s.history.is_some()
            || self.image_join.is_some()
            || self.history_check.is_some()
            || self.take_waiting.is_some()
            || self.diverge.as_ref().is_none_or(|d| d.d.taking())
            || self.catchup_retry.is_some_and(|t| now < t)
        {
            return;
        }
        // The copy trails the present by the job's gap: the image must be above it to save any re-stepping.
        let copy = p.0.saturating_sub(job.gap);
        let me = self.local_member();
        let from: Vec<MemberKey> = self.agree.present().into_iter().filter(|k| Some(*k) != me).collect();
        // Alone, nobody has signed past the copy: it keeps chasing.
        if from.is_empty() {
            return;
        }
        self.stats.catchups += 1;
        crate::out!("re-run: stalled {} frames behind the present; taking a newer signed image as its base", job.gap);
        self.start_take(from, Some(Frame(copy + 1)), p, now, true);
    }

    /// A world taken for pe-diverge ended: in (`ok`), or every member asked failed.
    fn took(&mut self, ok: bool, now: HostTime) {
        if !ok {
            self.stats.takes_failed += 1;
        }
        if let Some(d) = self.diverge.as_mut() {
            d.d.world_taken(ok, now);
        }
    }

    /// Start a history fetch at `at` (D), `author` asked first, then the other present members, not `skip`.
    fn start_history(&mut self, at: Frame, author: MemberKey, skip: &[MemberKey], p: Frame, now: HostTime) {
        let me = self.local_member();
        let mut holders = vec![author];
        holders.extend(self.agree.present().into_iter().filter(|k| *k != author));
        let up = self.links_now();
        holders.retain(|k| Some(*k) != me && !skip.contains(k) && up.contains(k));
        let line = self.agree.line();
        let (j, acts) = crate::image::Joiner::history(line, u64::from(self.clock.rate_hz()), holders, at, p);
        let donor = j.asked().unwrap_or(author);
        self.image_join = Some(ImageJoin { inviter: None, admit: None, started: now, step_at: now, joiner: Some(j) });
        let s = self.replica.rerun_status();
        self.history_check = Some(HistoryCheck {
            donor,
            base: None,
            at,
            author,
            skip: skip.to_vec(),
            swaps: Some(s.history_swaps),
            failed: s.history_failed,
            mismatches: s.history_mismatches,
            pending: None,
            told_absent: false,
            take: None,
            catchup: false,
        });
        self.stats.history_fetches += 1;
        // (A4; C5 (b)) The world keeps reacting meanwhile: no freeze and no catching-up status. The fetch's span runs
        // from here to its re-run's swap ([`SimStats::history_longest_ns`]).
        if self.history_rerun.is_none() {
            self.history_rerun = Some(now);
        }
        for act in acts {
            self.join_act(act, line, now);
        }
    }

    /// The join failed, saying why: the joiner quits (app.md 4). A history fetch (D) that fails isn't a failed join,
    /// and gets no message of its own (@coordinator-opus's ruling, 2026-12-09): it is any desync. The entry stays in
    /// this member's set but not in its world, so at the next signature frames its digest matches the others' and its
    /// root doesn't [I]: its pairs go out of sync, and the player gets the status and remedy of an out-of-sync world
    /// (crate::desync). The console says why, for developers.
    fn fail_join(&mut self, why: String, now: HostTime) {
        if let Some(catchup) = self.history_check.as_ref().filter(|c| c.take.is_some()).map(|c| c.catchup) {
            // (M2 S1) A world taken that nobody served changes nothing: this machine lacks no entry, so it is no
            // missing history (never the no-keeper desync below, which gives up from its frame for good and tells the
            // player history is missing). A catch-up's stalled job keeps chasing and another waits out the back-off;
            // pe-diverge hears its take failed (@engine-architect: the no-keeper branch is the history fetch's alone).
            self.image_join = None;
            self.history_check = None;
            self.history_rerun = None;
            if catchup {
                crate::out!("re-run: no member gave a newer signed image ({why}); the re-run keeps chasing");
            } else {
                crate::out!("desync: no member gave its world ({why})");
            }
            self.take_ended(catchup, false, now);
            return;
        }
        if self.image_join.as_ref().is_some_and(|r| r.inviter.is_none()) {
            // (F5 owed row 3, @engine-architect's ruling: no keeper is any desync) The hole's low frame, the lowest
            // entry below the base this fetch was for: from there this member gives up for good, and its pairs read
            // Desynced (pe-agree). The history check closes first, so it doesn't read that desync as the image's fault
            // and ask another holder (@world-chunks).
            let low = self.history_check.as_ref().map(|c| c.at).or(self.below.map(|(f, _)| f));
            self.image_join = None;
            self.history_check = None;
            self.history_rerun = None;
            self.catching_up = false;
            self.set_status(None);
            crate::out!(
                "history: couldn't fetch the history this machine lacks ({why}): its world parts from the others'"
            );
            // (F5 owed row 3, @engine-architect's ruling) No keeper is any desync: the pairs read Desynced from the
            // hole, and the player is told so, with why.
            self.desync.set_reason(Some(crate::join::NO_HISTORY_KEEPER.to_string()));
            if let Some(low) = low {
                self.agree.give_up_hole(low);
            }
            return;
        }
        self.image_join = None;
        self.joining = None;
        self.notices.push(crate::join::couldnt_join_here(&why));
        self.join_failed = Some(why);
        self.catching_up = false;
        self.set_status(None);
        if let Some(f) = self.on_join_failed.take() {
            f(self.join_failed.clone().unwrap_or_default());
        }
    }

    /// The status line the window shows (pe-render's [`pe_render::present::Presenter::set_status`]): a join puts up
    /// [`crate::join::catching_up_status`] from its start until the replica first reaches the present.
    pub fn with_status(mut self, status: Arc<pe_render::notices::StatusLine>) -> Sim {
        self.status = Some(status);
        self
    }

    /// While the group-tint debug view is on, write the live physics groups to `slot` at each new view, read at the
    /// view's own frame (pe_render::groups; display only). The slot's frames from an earlier session are dropped.
    pub fn with_groups(mut self, slot: Arc<pe_render::groups::GroupSlot>) -> Sim {
        slot.clear();
        self.groups = Some((slot, pe_render::groups::shown()));
        self
    }

    /// Whether this simulation's domain is the present one (its `present` field; B1).
    pub fn with_present(mut self, present: bool) -> Sim {
        self.present = present;
        self
    }

    /// (B3, release at travel) What this member's hands hold is let go by its own `Release` entries as it stops being
    /// present, stamped at its last input's frame, before the display lead changes (@engine-architect), so nothing
    /// stays held by a hand that no longer moves. Its grasp starts open when it comes back.
    fn release_held(&mut self) {
        let domain = self.replica.domain();
        let stamp = self.leave_stamp();
        let Some(l) = &mut self.local else { return };
        for i in 0..2 {
            let Some(object) = l.grasp.grabbed[i].take() else { continue };
            match local::release(&mut l.chain, &mut *self.agree, domain, stamp, object) {
                Some(_) => self.stats.hands[i].releases += 1,
                None => self.notices.push(format!("pe-app: couldn't let go of {object:?} on leaving this domain")),
            }
        }
        l.grasp.sent = [false; 2];
    }

    /// The stamp of the entries that go as this member stops being present here: its last input's frame, never below
    /// this chain's own last stamp (its edits, hand modes and admin entries move it without touching `input_stamp`, and
    /// agreement refuses an entry below it, `BelowOwnStamp`; @neon-reviewer), the replica's frame or the stamp floor.
    fn leave_stamp(&self) -> Frame {
        let last = self.local.as_ref().and_then(|l| l.chain.last_stamp());
        [self.input_stamp, last, Some(self.replica.frame()), Some(self.stamp_floor)]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(Frame(0))
    }

    /// (B3) Shows this member's body idle here as it is present elsewhere: one `Away` entry for the body its own head
    /// names in the latest view (world-model.md 8.2), at [`Sim::leave_stamp`]. The world lets go of what the body's
    /// hands hold, so the grasp starts open when it comes back. Whether it went: not before the body is in the view,
    /// nor if agreement refused it.
    fn send_away(&mut self) -> bool {
        let Some(body) = self.published.as_ref().and_then(|v| v.heads.iter().find(|h| h.own).map(|h| h.body)) else {
            return false;
        };
        let stamp = self.leave_stamp();
        let domain = self.replica.domain();
        let Some(l) = &mut self.local else { return false };
        let Some(entry) = local::away(&mut l.chain, &mut *self.agree, domain, stamp, body) else {
            return false;
        };
        self.away_entry = Some(entry);
        l.grasp.grabbed = [None; 2];
        l.grasp.sent = [false; 2];
        self.stats.aways += 1;
        self.away_sent = true;
        true
    }

    /// (B2) Show itself to `p` from now on, between ticks: the slot it publishes to, the feeds it reads, the display
    /// lead, the status line, the dash's state, the mesh store and the readouts. The dash state it moves to starts
    /// empty, as a new session's does. The next tick publishes even if the replica's view hasn't moved, so the new
    /// slot and mesh store get this world at once, and the status line is shown again from its parts
    /// (@engine-architect's read). Leaving presence lets go of what the hands hold first ([`Sim::release_held`]).
    fn take_presentation(&mut self, p: Presentation) {
        // Leaving presence: the body shows idle here, which lets go of what its hands hold (B3); without a body yet
        // (or with the Away refused), the hands' own Releases let go instead.
        if self.present && !p.present {
            self.away_sent = false;
            if !self.send_away() {
                self.release_held();
            }
        }
        *p.link_notes.lock().unwrap_or_else(|e| e.into_inner()) = None;
        p.dash_poses.clear();
        p.desync_choice.clear();
        self.slot = p.slot;
        if let Some(l) = &mut self.local {
            l.hands = p.hands;
        }
        self.moves = Some(p.moves);
        self.shown = Some(p.shown);
        self.status = Some(p.status);
        let opener = self.link_notes.as_ref().is_some_and(|(_, o)| *o);
        self.link_notes = Some((p.link_notes, opener));
        self.dash_poses = Some(p.dash_poses);
        let local = self.desync_choice.take().map(|(_, l)| l).unwrap_or_default();
        self.desync_choice = Some((p.desync_choice, local));
        self.mesh_store = Some(p.meshes);
        self.mesh_store_due = true;
        self.lag = p.lag.map(crate::lag::LagSink::new);
        self.groups = p.groups.map(|g| {
            g.clear();
            (g, pe_render::groups::shown())
        });
        self.resim = p.resim.map(crate::resimview::ResimSink::new);
        self.slow_frame = p.slow_frame;
        // B8's measurement only: a connected domain's simulation keeps normal priority in the app.
        #[cfg(test)]
        if self.present != p.present {
            crate::world::test_background_priority(!p.present);
        }
        self.present = p.present;
        self.source_view = None;
        self.status_logged = None;
        self.show_status();
    }

    /// The stall watch's beat this loop keeps: [`crate::stall::SIM`] for the present domain, else one nothing watches.
    fn beat(&self) -> &'static stall::Beat {
        if self.present { &stall::SIM } else { &stall::AWAY }
    }

    /// Write the lag readout's figures to `readout` once a second ([`crate::lag`]; display only).
    pub fn with_lag(mut self, readout: Arc<crate::lag::LagReadout>) -> Sim {
        self.lag = Some(crate::lag::LagSink::new(readout));
        self
    }

    /// Feed the re-sim debug display's board (crate::resimview) each tick.
    pub fn with_resim(mut self, board: Arc<crate::resimview::ResimBoard>) -> Sim {
        self.resim = Some(crate::resimview::ResimSink::new(board));
        self
    }

    /// [`Self::newest_stamps`], read again only once a quarter second has passed since the last read (or the live frame
    /// went back): the graph moves a little later, and the walk of about 4 s of entries no longer runs every tick.
    fn newest_stamps_throttled(&mut self, p: Frame) -> Vec<(MemberKey, u64)> {
        let every = u64::from(self.clock.rate_hz()).div_ceil(4).max(1);
        match &self.drift_read {
            Some((at, newest)) if p >= *at && p.0 < at.0 + every => newest.clone(),
            _ => {
                let newest = self.newest_stamps(p);
                self.drift_read = Some((p, newest.clone()));
                newest
            }
        }
    }

    /// Each member's newest stamp received, within two seconds of `p` either way: the player drift graph's
    /// (crate::resimview), read only while it is shown.
    fn newest_stamps(&self, p: Frame) -> Vec<(MemberKey, u64)> {
        let span = 2 * u64::from(self.clock.rate_hz());
        let mut newest = std::collections::BTreeMap::new();
        for f in p.0.saturating_sub(span)..=p.0 + span {
            for e in self.agree.entries_at(Frame(f)).unwrap_or_default() {
                newest.insert(e.entry.author, f);
            }
        }
        newest.into_iter().collect()
    }

    /// The deliberate slowdown its replica waits by (`--slow-frame`, [`crate::slowframe::armed`]): the status line
    /// says so while it is on, and [`SimStats`] carries its wait and the frames that paid it. The replica waits by
    /// it whether or not this is given ([`crate::fault::FaultWorld`]); this only tells.
    pub fn with_slow_frame(mut self, slow: Option<Arc<crate::slowframe::SlowFrame>>) -> Sim {
        self.slow_frame = slow;
        self
    }

    /// Point `meshes` at this world's blob store from the first view published, and again after an import, so the
    /// renderer draws its mesh shapes (render.md 6). Display only.
    pub fn with_mesh_store(mut self, meshes: crate::look::MeshStore) -> Sim {
        self.mesh_store = Some(meshes);
        self
    }

    /// A rollback's cause, as far as this tick shows it (1.11; @coordinator-opus): the keyframe restored
    /// (`to`), how far the replica had stepped past it, the two causes S2 v1.11 reports (the frame whose entries
    /// changed, and the commit frame of my own code commit whose prediction ended), the entries agreement now holds at
    /// the changed frame, and the voids this tick reported (@design-reviewer's M1 on 6408fdbe). It goes to the cut log
    /// ([`crate::cutlog`]) for the self-test checker; a member alone also says it on the console, since nothing from
    /// another machine should ever roll it back.
    fn note_rollback(
        &mut self,
        advance: &Advance,
        stepped: Frame,
        present: Frame,
        now: HostTime,
        events: &[AgreeEvent],
    ) {
        let Some(to) = advance.rolled_back_to else { return };
        self.stats.rollback_lines += 1;
        // (Row 5's tick budget) The line's strings are built only for a reader: the cut log or the alone notice. A
        // drain's tick can carry thousands of Held and Served events, and building them took 4.2 ms of B's tick
        // in the 180 s row.
        let alone = self.agree.present().len() <= 1;
        if self.cut_log.is_none() && !alone {
            return;
        }
        let short = |m: &MemberKey| m.0[..4].iter().map(|b| format!("{b:02x}")).collect::<String>();
        let me = self.local_member();
        let at: Vec<String> = (advance.changed_from.and_then(|f| self.agree.entries_at(f)).unwrap_or(&[]).iter())
            .map(|e| {
                let mine = if Some(e.entry.author) == me { "*" } else { "" };
                format!("{mine}{}:{:?}:{}", short(&e.entry.author), e.entry.class, e.entry.seq)
            })
            .collect();
        let voided: Vec<String> = (events.iter())
            .filter_map(|e| match e {
                AgreeEvent::Voided { author, reason, .. } => Some(format!("{}:{reason:?}", short(author))),
                // The member filter's hold (M2 F4b) isn't a void: a later `Served` takes it back, and both are only
                // logged here. Nothing else in the app reads them: a held entry never reaches the replica, and one
                // served later applies from its stamp like any late entry.
                AgreeEvent::Held { author, reason, .. } => Some(format!("{}:Held({reason:?})", short(author))),
                AgreeEvent::Served { author, .. } => Some(format!("{}:Served", short(author))),
                _ => None,
            })
            .collect();
        let line = crate::cutlog::RollbackLine {
            to: to.0,
            depth: stepped.0.saturating_sub(to.0),
            present: present.0,
            changed: advance.changed_from.map(|f| f.0),
            replay: advance.replay_from.map(|f| f.0),
            at,
            voided,
        };
        if let Some(log) = &mut self.cut_log {
            log.rollback(now, &line);
        }
        if alone {
            let frame = |f: Option<u64>| f.map_or_else(|| "-".to_string(), |f| f.to_string());
            self.notices.push(format!(
                "rollback: alone, stepped again from frame {}, {} frames back (present {}); entries changed at {} [{}], \
                 my commit's prediction ended at {}, voided this tick [{}]",
                line.to,
                line.depth,
                line.present,
                frame(line.changed),
                line.at.join(", "),
                frame(line.replay),
                line.voided.join(", ")
            ));
        }
    }

    /// Sends the console's `hand-mode` for this member's hands, and shows the `hand-mode` and `draw` pair on the status
    /// line once either was given (the pull-ahead plan's 1.10, [`crate::handfeel`]).
    pub fn with_hand_feel(mut self, feel: Arc<crate::handfeel::HandFeel>) -> Sim {
        self.hand_feel = Some(feel);
        self
    }

    /// The local player's locomotion (friend-test locomotion, L4b): step 2 reads it once a frame, at the host time it
    /// reads the hands at, so a frame's Move and its hand entries share one moment (@engine-architect:
    /// a hand's body-frame pose uses that frame's heading). [`Sim::last_move`] keeps the newest sample.
    pub fn with_moves(mut self, moves: Arc<dyn MoveFeed>) -> Sim {
        self.moves = Some(moves);
        self
    }

    /// The newest locomotion sample step 2 read, with the stamp of the frame it was read for (the Move entry's, L3).
    pub fn last_move(&self) -> Option<(Frame, MoveInput)> {
        self.last_move
    }

    /// Puts this simulation's own status up, or takes it down with `None`. Below it, the line shows the hand-feel
    /// pair once a command gave one.
    fn set_status(&mut self, text: Option<String>) {
        self.status_own = text;
        self.show_status();
    }

    fn show_status(&mut self) {
        // (B6) A domain connected in the background shows no line: its own status line has no reader.
        if !self.present {
            return;
        }
        let Some(status) = self.status.clone() else { return };
        self.hand_feel_shown = self.hand_feel.as_ref().map_or(0, |f| f.version());
        if self.status_flash.as_ref().is_some_and(|(_, until)| Instant::now() >= *until) {
            self.status_flash = None;
        }
        let line = self
            .status_own
            .clone()
            .or_else(|| self.status_flash.as_ref().map(|(l, _)| l.clone()))
            .or_else(|| self.hand_feel.as_ref().and_then(|f| f.status()));
        // Others not responding (crate::responding), after this machine's own state.
        let line = crate::responding::compose(line, self.status_others.as_deref());
        // Pairs out of sync (crate::desync), after them.
        let line = crate::responding::compose(line, self.status_desync.as_deref());
        // Who holds the settled frame (crate::settling), after them.
        let line = crate::responding::compose(line, self.status_settling.as_deref());
        // A late action this machine can't re-run stays on the line for as long as it lasts (check_lost).
        let line = match (self.lost_shown, line) {
            (true, Some(line)) => Some(format!("{LOST_STATUS} · {line}")),
            (true, None) => Some(LOST_STATUS.to_string()),
            (false, line) => line,
        };
        // A deliberate slowdown is always on the line while it is on (crate::slowframe), so a recorded run is never
        // taken for a really slow machine.
        self.slow_frame_shown = self.slow_frame.as_ref().map_or(0, |f| f.ms());
        let line = match (crate::slowframe::status(self.slow_frame_shown), line) {
            (Some(slowed), Some(line)) => Some(format!("{slowed} · {line}")),
            (slowed, line) => slowed.or(line),
        };
        // The log gets the line as it shows, turns to another message and comes down, so a headless run carries what
        // the window shows. A number changing in it, such as how far behind, is the same message (@coordinator-opus, after K4's R3').
        let kind = line.as_deref().map(status_kind);
        if kind != self.status_logged {
            self.notices
                .push(line.as_ref().map_or_else(|| "status: hidden".to_string(), |t| format!("status: shown: {t}")));
            self.status_logged = kind;
        }
        status.set(line);
    }

    /// Tests only: a join's line on the status line for `d` instead of [`STATUS_FLASH`].
    #[cfg(test)]
    pub(crate) fn with_status_flash_for(mut self, d: Duration) -> Sim {
        self.status_flash_for = d;
        self
    }

    /// Tests only: freeze and resync after `secs` slow instead of a minute ([`crate::slow::FREEZE_AFTER_S`]).
    #[cfg(test)]
    pub(crate) fn with_freeze_after(mut self, secs: f64) -> Sim {
        self.slow.freeze_after_s = Some(secs);
        self
    }

    /// Records every tick in `trace` ([`crate::trace`]): off unless the binary was given `PE_TICK_TRACE`.
    pub fn with_tick_trace(mut self, trace: crate::trace::TickTrace) -> Sim {
        self.trace = Some(trace);
        self
    }

    /// Records this player's own `Move` sample each frame to `log` (`PE_MOVE_LOG`, [`crate::movelog`]).
    pub fn with_move_log(mut self, log: crate::movelog::MoveLog) -> Sim {
        self.move_log = Some(log);
        self
    }

    /// Writes each final cut's root and this machine's result there to `log` ([`crate::cutlog`]): off unless the binary
    /// was given `PE_CUT_LOG`.
    pub fn with_cut_log(mut self, log: crate::cutlog::CutLog) -> Sim {
        self.cut_log = Some(log);
        self
    }

    /// What a failed join does besides its console line, once: the binary quits.
    pub fn with_on_join_failed(mut self, f: Box<dyn FnOnce(String) + Send>) -> Sim {
        self.on_join_failed = Some(f);
        self
    }

    /// Whether a join's import is under way ([`Sim::join_from_image`]).
    pub fn joining(&self) -> bool {
        self.joining.is_some()
    }

    /// Whether the replica holds no state of its own yet: a join's import is under way, or failed (the joiner quits,
    /// and its empty replica is never driven).
    fn importing(&self) -> bool {
        self.joining.is_some()
            || self.join_failed.is_some()
            || self.resyncing
            // (A4; the user's C5 (b)) a history fetch runs beside the live world, never holding it
            || self.image_join.as_ref().is_some_and(|r| r.inviter.is_some())
            || self.removed.is_some()
    }

    /// (Join alignment A7; the user's C3 (b), 2026-12-09) This machine's own fold ended its own membership: a kick, its
    /// `Admit` undone, or a closing it didn't ask for (its own leave is expected and says nothing here). The player is
    /// told once, the replica stops (its actions after the end would be dropped everywhere), and the session's manager
    /// gets the ending and its line ([`Sim::with_on_removed`]): back to a session of its own, offered to ask to join
    /// again at once only after a void `Admit` (C3 (b); never after a kick, @coordinator-opus). `removed` latches: a
    /// kick reported here that later loses its effect (its kicker voided late) leaves this machine gone, by design
    /// (@engine-architect's L2).
    fn check_own_removal(&mut self, events: &[AgreeEvent]) {
        let Some(me) = self.local_member() else { return };
        if self.removed.is_some() {
            return;
        }
        // The event that decides it is the one the diagnostic below names (@neon-reviewer's Low 4).
        let found = events.iter().find_map(|e| match *e {
            AgreeEvent::Kicked { member, undone: false, reason, .. } if member == me => {
                let split = reason == pe_seams::RemoveReason::Split;
                Some((if split { crate::join::OwnEnd::Split } else { crate::join::OwnEnd::Kicked }, e))
            }
            AgreeEvent::Joined { member, undone: true, full, .. } if member == me => {
                Some((if full { crate::join::OwnEnd::Full } else { crate::join::OwnEnd::AdmissionVoid }, e))
            }
            AgreeEvent::Left { member, undone: false, .. } if member == me && self.leaving == Leaving::Staying => {
                Some((crate::join::OwnEnd::Closed, e))
            }
            _ => None,
        });
        let Some((why, ev)) = found else { return };
        // (A7, @engine-architect: defensive, not the fix) Why this machine's fold ended its own membership: the event,
        // the entries voided in the same batch with their reasons, the fold's present roles of the admitter, where
        // agreement keeps and settles, and whether a history fetch's relink was open. A false "withdrawn" then shows
        // its cause in the next run's log.
        let ev = Some(ev);
        let by = match ev {
            Some(AgreeEvent::Joined { by, .. }) => Some(*by),
            _ => None,
        };
        let voided: Vec<String> = (events.iter())
            .filter_map(|e| match e {
                AgreeEvent::Voided { entry, reason, .. } => Some(format!("{entry:?}: {reason:?}")),
                _ => None,
            })
            .collect();
        let roles = self.agree.present_roles();
        let admitter = by.map(|b| roles.iter().find(|(k, _)| *k == b).map(|(_, r)| *r));
        crate::out!(
            "session: own removal {why:?} from {ev:?}; voided this batch {voided:?}; the admitter's present roles \
             {admitter:?}; kept from {:?}, h {:?}; history relink open {}",
            self.agree.kept_from(),
            self.agree.horizon(),
            self.history_check.as_ref().is_some_and(|c| c.swaps.is_some())
        );
        self.removed = Some(why);
        let line = crate::join::removed_here(why);
        crate::out!("session: {line}");
        self.notices.push(line.clone());
        self.image_join = None;
        self.history_check = None;
        self.catching_up = false;
        self.set_status(Some(line.clone()));
        if let Some(f) = self.on_removed.take() {
            f(why, line);
        }
    }

    /// The verifier of offered images' signatures: a test whose members sign with test keys passes those keys.
    pub fn with_image_verifier(mut self, verifier: Arc<dyn pe_seams::Verifier>) -> Sim {
        self.image_verifier = verifier;
        self
    }

    /// Why this machine's own fold ended its own membership, if it has ([`Sim::check_own_removal`]).
    pub fn removed(&self) -> Option<crate::join::OwnEnd> {
        self.removed
    }

    /// What an end of this machine's own membership does besides its notice, once: the session's manager goes back to
    /// a session of this machine's own, offering to join again.
    pub fn with_on_removed(mut self, f: Box<dyn FnOnce(crate::join::OwnEnd, String) + Send>) -> Sim {
        self.on_removed = Some(f);
        self
    }

    /// The hold-until-held seam (blobs.md 5): of `refs`, the blobs this machine's store still lacks, each of them
    /// now wanted from the other members. A caller that must not go on without them (a joiner, with the script
    /// archives its imported state names) asks each tick until this is empty.
    pub fn blobs_missing(&mut self, refs: &[pe_world::BlobRef]) -> Vec<pe_world::BlobRef> {
        self.blobs.missing(refs, &*self.replica)
    }

    #[cfg(test)]
    pub(crate) fn replica_for_tests(&self) -> &dyn Replica {
        &*self.replica
    }

    /// A recheck of the blob transport's wanted set now, due or not (blobs.md 4).
    #[cfg(test)]
    pub(crate) fn recheck_blobs(&mut self, now: HostTime) {
        self.blobs.recheck(&*self.replica, now);
    }

    /// The blob transport (W7): its counts, what is wanted, what arrived.
    pub fn blobs(&mut self) -> &mut crate::blobs::BlobLoop {
        &mut self.blobs
    }

    /// Whether a resync's import is under way (divergence.md 4.6): the member is frozen.
    pub fn resyncing(&self) -> bool {
        self.resyncing
    }

    /// After step 4: how far behind the clock this member is (divergence.md 4.6). The status line says so while it is
    /// behind by half a second or more; slow for a minute, it freezes and resyncs at the newest final cut, which at
    /// `n` >= 3 the others certified without it. At `n = 2` every cut needs this member's own vote, so no newer
    /// final cut exists: it says so and keeps trying to catch up.
    /// Who isn't responding here (crate::responding): pe-agree's `not_heard`, for every member not said to have
    /// dropped or closed, linked or heard by relay. One said to have dropped or closed has those lines instead
    /// ([`Sim::tell_drops`]).
    fn watch_responding(&mut self) {
        let not_heard = if self.leaving == Leaving::Staying { self.agree.not_heard() } else { Default::default() };
        // (@engine-architect's Q2 on the closed-news ticket) Every present member not said to have dropped or
        // closed, whether its link is up or it is heard by relay: one line per member state.
        let told = &self.drop_told;
        let linked = |k: MemberKey| !told.contains_key(&k);
        let catching_up = self.joiners.keys(Instant::now());
        let reading = crate::responding::Reading {
            not_heard: &not_heard,
            rate_hz: self.clock.rate_hz(),
            linked: &linked,
            members: self.agree.present().len(),
            started: self.link_notes.as_ref().is_some_and(|(_, o)| *o),
            join_grace_frames: crate::join::T_JOIN.as_secs() * u64::from(self.clock.rate_hz()),
            catching_up: &catching_up,
        };
        let said = self.responding.observe(&reading);
        self.notices.extend(said.notices);
        if said.quiet != self.quiet_published {
            if let Some(api) = &self.api {
                api.ports.shared.not_responding(said.quiet.clone());
            }
            let keys = |q: &[(MemberKey, u32)]| q.iter().map(|(k, _)| *k).collect::<Vec<_>>();
            let changed = keys(&said.quiet) != keys(&self.quiet_published);
            self.quiet_published = said.quiet;
            // Whether the rest play on or wait may have changed (Sim::rest_with).
            if changed {
                self.refresh_lost_note();
            }
        }
        if said.status != self.status_others {
            self.status_others = said.status;
            self.show_status();
        }
    }

    /// Pairs out of sync by frame signatures (crate::desync; M2 F2): every tick the signature events are drained (so
    /// pe-agree's bound is never reached between readings), and once a second the pair states are read into the
    /// status line, the console, the notices, the lag readout's rows and pe-api's session (S6 v1.18). Admin is this
    /// machine's member's role in the agreed world (C2), as `access` reads it.
    fn watch_desync(&mut self, p: Frame, host_now: HostTime) {
        let events = self.agree.sig_events();
        self.desync.note_events(&events);
        self.stats.sig_late_mismatches = self.desync.late_mismatches();
        let now = Instant::now();
        if self.desync_due.is_some_and(|due| now < due) {
            // Between readings, only the player's presses and a take's start or end (crate::desync_choice).
            self.watch_desync_choice(host_now, false);
            return;
        }
        self.desync_due = Some(now + Duration::from_secs(1));
        let me = self.local_member();
        let admin = self.is_admin(me);
        let pairs = self.agree.pair_states();
        self.joiners.pairs(me, &pairs);
        let reading = crate::desync::Reading {
            pairs: &pairs,
            events_dropped: self.agree.sig_events_dropped(),
            me,
            admin,
            present: p,
            rate_hz: self.clock.rate_hz(),
        };
        let said = self.desync.observe(&reading);
        for line in &said.console {
            crate::out!("{line}");
        }
        self.notices.extend(said.notices);
        self.watch_desync_choice(host_now, true);
        if let Some(lag) = &self.lag {
            lag.set_rows(said.rows);
        }
        if pairs != self.pairs_published {
            if let Some(api) = &self.api {
                api.ports.shared.pairs(pairs.clone());
            }
            self.pairs_published = pairs;
        }
        if said.status != self.status_desync {
            self.status_desync = said.status;
            self.show_status();
        }
    }

    /// (crate::kick) A test harness's admin kick: the one present member whose key starts with `short` (hex), kicked by
    /// this member with the same `Remove{key, Admin}` an admin's kick writes, at `stamp` on this member's chain.
    /// Refused unless this member is an admin; a prefix naming no other present member, or more than one, is refused.
    fn harness_kick(&mut self, short: &str, stamp: Frame) -> Result<String, String> {
        let me = self.local_member().ok_or("`kick` needs a session with a member")?;
        if !self.is_admin(Some(me)) {
            return Err("`kick` is refused: this member isn't an admin".into());
        }
        let hex = |k: &MemberKey| k.0.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let named: Vec<MemberKey> =
            self.agree.present().into_iter().filter(|k| *k != me && hex(k).starts_with(short)).collect();
        let key = match named[..] {
            [k] => k,
            [] => return Err(format!("`kick`: no other present member's key starts with {short}")),
            _ => {
                return Err(format!(
                    "`kick`: {} present members' keys start with {short}; give more of it",
                    named.len()
                ));
            }
        };
        let l = self.local.as_mut().ok_or("`kick` needs a session with a member")?;
        let payload = pe_seams::Remove { key, reason: pe_seams::RemoveReason::Admin }.encode();
        let entry = l.chain.entry(self.replica.domain(), stamp, Class::Protocol, payload.to_vec());
        let signed = self.agree.submit(entry).map_err(|e| format!("`kick`: the Remove wasn't signed: {e:?}"))?;
        l.chain.took(&signed);
        Ok(format!("kick: wrote the Remove of {} at frame {}", crate::leave::player(key), stamp.0))
    }

    /// Whether `me` holds the admin grant in the agreed world (C2), as `access` reads it.
    fn is_admin(&self, me: Option<MemberKey>) -> bool {
        me.is_some_and(|m| {
            crate::api::agreed_of(&*self.replica)
                .is_some_and(|s| s.members().any(|(k, perms)| k == m && perms & pe_world::perm::ADMIN != 0))
        })
    }

    /// Who holds the settled frame (crate::settling; M2 F6 D item 9): "Changes aren't settling: waiting on <player>."
    /// on the status line once the present is 2 s past h, and for admins the remedy and the implausible indicator.
    fn watch_settling(&mut self, p: Frame, now: HostTime) {
        // Nothing to read while none is named and `h` isn't held long: the holder, the grant and the sets cost a pass
        // over the members each (@fable-reviewer).
        let horizon = self.agree.horizon();
        if !self.settling.showing() && !crate::settling::held_long(p, horizon, self.clock.rate_hz()) {
            return;
        }
        let me = self.local_member();
        let quiet: std::collections::BTreeSet<MemberKey> = self.quiet_published.iter().map(|(k, _)| *k).collect();
        let catching_up = self.joiners.keys(Instant::now());
        let agree = &*self.agree;
        let implausible = |k: MemberKey| agree.implausible_now(&k);
        let reading = crate::settling::Reading {
            present: p,
            horizon,
            holder: agree.horizon_holder(),
            rate_hz: self.clock.rate_hz(),
            me,
            admin: self.is_admin(me),
            quiet: &quiet,
            catching_up: &catching_up,
            implausible: &implausible,
        };
        let said = self.settling.observe(&reading);
        for line in &said.console {
            crate::out!("{line}");
        }
        if said.status != self.status_settling {
            // (S1, M2) The cut log's `note`, so a checker reads when the line showed (crate::cutlog).
            if let Some(log) = &mut self.cut_log {
                log.note(now, said.status.as_deref());
            }
            self.status_settling = said.status;
            self.show_status();
        }
    }

    /// The standing desync's notice and choice (crate::desync_choice), after crate::desync's own lines: the player's
    /// held takes start first, so the reading sees them. Every tick it takes the presses, and reads the episode when
    /// `reading` (once a second) or when the tracker asks (`Tracker::due`: a take started or ended, a new taker), so
    /// a take within a second isn't missed.
    fn watch_desync_choice(&mut self, now: HostTime, reading: bool) {
        let Some((shared, _)) = &self.desync_choice else { return };
        let presses = shared.take_presses();
        let pressed = !presses.is_empty();
        for who in presses {
            if self.take_world(who, now) {
                crate::out!("desync: this player chose to take {}'s world", crate::people_page::name(&who));
                if let Some((_, t)) = self.desync_choice.as_mut() {
                    t.pressed(who);
                }
            } else {
                // The episode moved on since the dash last read it (pe-diverge turned the take down).
                let line = "Nothing to take now: the worlds' state changed.".to_string();
                crate::out!("{line}");
                self.notices.push(line);
            }
        }
        if !reading && !pressed {
            let Some(d) = self.diverge.as_ref().map(|d| &d.d) else { return };
            let due = self.desync_choice.as_ref().is_some_and(|(_, t)| t.due(d.taking(), &d.takers()));
            if !due {
                return;
            }
        }
        let seen = self.desync_seen();
        let Some((shared, tracker)) = self.desync_choice.as_mut() else { return };
        let (notices, view) = tracker.observe(&seen);
        shared.set_view(view);
        for line in &notices {
            crate::out!("{line}");
        }
        self.notices.extend(notices);
    }

    /// What crate::desync_choice reads of the episode now: empty with no episode or no pe-diverge.
    pub fn desync_seen(&self) -> crate::desync_choice::Seen {
        let Some(d) = self.diverge.as_ref().map(|d| &d.d) else { return Default::default() };
        let standing = self.desync_standing();
        crate::desync_choice::Seen {
            script: standing.as_ref().and_then(|s| s.script.clone()),
            standing: standing.map(|s| s.why),
            with: d.desynced_with().into_iter().map(|(k, _)| k).collect(),
            takers: d.takers(),
            groups: d.groups(),
            taking: d.taking(),
            took_from: d.took_from(),
            refused: d.refused_while_taking(),
        }
    }

    fn watch_lag(&mut self, p: Frame, now: HostTime) {
        use crate::slow::Verdict;
        let rate = f64::from(self.clock.rate_hz().max(1));
        // The lag is the age of the world this member shows: the present less the newest frame its live history has
        // completed, the published view's (S5). A rollback's re-simulation doesn't count, since the shown world stays
        // at its newest frame meanwhile, and a replica that really trails real time publishes its newest frame, which
        // ages with it (divergence.md 4.6; @coordinator-opus, after K4's R3': a 124-frame rollback
        // re-stepped within 4 ticks read as 2 s behind). The same lag drives the indicator and the 2 s slow test.
        // (M2 A4 S2; the user's "the whole time there's an indicator of how far behind they are") A background
        // catch-up counts too: while a re-run job's or a history job's copy trails the present, the live world shows
        // the present without what it is still applying, so this member is as far behind as that copy.
        let reruns = self.replica.rerun_status();
        let shown = (p.0 + 1).saturating_sub(self.replica.view().frame.0);
        // A re-run job counts once it has trailed for the indicator's own threshold: a routine late entry a second
        // deep, re-run within a few frames, puts nobody behind (@engine-architect's M1 on c225c54a2). A history job
        // is long by nature and counts from its start.
        let show_frames = (crate::slow::SHOW_S * rate).ceil() as u64;
        let job_gap = reruns.job.filter(|j| j.age >= show_frames).map_or(0, |j| j.gap);
        let applying = job_gap.max(reruns.history.map_or(0, |h| h.behind));
        let lag_s = shown.max(applying) as f64 / rate;
        let verdict = self.slow.observe(now, lag_s);
        self.stats.lag_max_ms = (self.slow.lag_max_s * 1000.0) as u64;
        self.stats.slow_ms = self.slow.slow_ns / 1_000_000;
        // Where the replica is stepping, the earlier measure, kept as a diagnostic ([`SimStats::stepping_slow_ms`]).
        let stepping_s = (p.0 + 1).saturating_sub(self.replica.frame().0) as f64 / rate;
        let _ = self.stepping.observe(now, stepping_s);
        self.stats.stepping_lag_max_ms = (self.stepping.lag_max_s * 1000.0) as u64;
        self.stats.stepping_slow_ms = self.stepping.slow_ns / 1_000_000;
        if let Some(s) = &self.slow_frame {
            self.stats.slow_frame_ms = s.ms();
            self.stats.slowed_frames = s.frames();
        }
        if !self.slow.slow() {
            self.cant_resync = false;
        }
        (self.stats.rerun_stalls, self.stats.rerun_capped) = (reruns.stalls, reruns.capped);
        (self.stats.rerun_stranded, self.stats.rerun_fold_fallbacks) = (reruns.stranded, reruns.fold_fallbacks);
        self.stats.rerun_stranded_alone = reruns.stranded_alone;
        let sigs = self.replica.sig_counts();
        (self.stats.sig_unrecorded, self.stats.sig_dropped, self.stats.sig_wrong_set) =
            (sigs.unrecorded, sigs.dropped, sigs.wrong_set);
        let age_ms = reruns.job.map_or(0, |j| (j.age as f64 * 1000.0 / rate) as u64);
        self.stats.rerun_age_max_ms = self.stats.rerun_age_max_ms.max(age_ms);
        match verdict {
            Verdict::Run { behind_s } if !self.catching_up => {
                let text = match reruns.job.filter(|j| j.stalled) {
                    Some(job) => Some(crate::slow::rerun_stalled_status(job.gap as f64 / rate)),
                    // While the indicator waits to come down (`slow::HIDE_AFTER_S`), a lag that reads 0.0 says nothing
                    // true: a background job that just ended drops its lag at once.
                    None => behind_s.filter(|b| *b >= 0.05).map(crate::slow::behind_status),
                };
                // Can't catch up stays on the line: nothing else this member shows matters as much.
                self.set_status(if self.cant_catch_up { Some(cant_catch_up_status()) } else { text });
            }
            Verdict::Run { .. } => {}
            Verdict::Freeze { behind_s } => self.start_resync(behind_s, now),
        }
    }

    /// A minute slow (F3): nobody freezes, at any `n` (the user's rulings, "players should never have
    /// their actions interrupted", and; @coordinator-opus). The member keeps playing and
    /// is told once per slow stint, in words with no votes or confirmations (M2 A4 S2: F6 has neither). Its status
    /// line says how far behind it is the whole time. A re-run's rebase on a newer signed image, when it can't beat
    /// real time, is S1's (@diverge-eng).
    fn start_resync(&mut self, behind_s: f64, now: HostTime) {
        self.slow.resync_ended(now);
        if self.cant_resync {
            return;
        }
        self.cant_resync = true;
        self.notices.push(format!(
            "slow: this machine has been {behind_s:.0} s behind for a minute. It keeps playing and catches up on its own"
        ));
    }

    /// (S1 finding 3) While a lost re-run's catch-up ([`Self::catch_up_lost`]) has gone on [`LOST_SHOWN_AFTER_NS`]
    /// without its world in, the player is told ([`LOST_NOTICE`]), and [`LOST_STATUS`] stays on the status line until
    /// it ends or gives up to pe-diverge (whose desync notice says why).
    fn check_lost(&mut self, now: HostTime) {
        let catching = self.lost_catchup.as_ref().filter(|l| !l.gave_up && !l.alone_told);
        let due = catching.is_some_and(|l| l.verify.is_none() && now.0.saturating_sub(l.seen.0) >= LOST_SHOWN_AFTER_NS);
        if catching.is_none() && self.lost_shown {
            self.lost_shown = false;
            if self.lost_catchup.is_none() {
                crate::out!("caught up from another player's copy of the world");
            }
            self.show_status();
        } else if due && !self.lost_shown {
            self.lost_shown = true;
            self.notices.push(LOST_NOTICE.to_string());
            self.show_status();
        }
    }

    /// P2-8 (@coordinator-opus): a late action's re-run needed history this machine no longer keeps (past the spill's
    /// disk cap, a failed disk, or no spill), so the replica repairs from the other players. The player is told, at
    /// most once a minute, not only the log ([`SPILL_NOTICE`]).
    fn check_spill(&mut self, now: HostTime) {
        let stats = self.agree.stats();
        // v0.1.3 P2-2 (@fable-reviewer): a store for waiting entries that failed sheds everything past memory from then
        // on; said once in the log, not silently.
        if stats.defer_store_broken && !self.defer_broken_told {
            self.defer_broken_told = true;
            crate::out!("the disk store for waiting entries failed: entries past memory now wait for a re-fetch");
        }
        if stats.defer_files_leaked > self.defer_leaked_told {
            if self.defer_leaked_told == 0 {
                crate::out!(
                    "a file of waiting entries couldn't be removed; it stays until the session's folder is swept"
                );
            }
            self.defer_leaked_told = stats.defer_files_leaked;
        }
        if stats.range_answers_above > self.range_above_told.0
            && self.range_above_told.1.is_none_or(|t| now.0.saturating_sub(t.0) >= 60_000_000_000)
        {
            crate::out!(
                "agreement answered {} range asks from a higher seq (a hole no range fills shows as a count that keeps rising)",
                stats.range_answers_above - self.range_above_told.0
            );
            self.range_above_told = (stats.range_answers_above, Some(now));
        }
        if stats.sig_own_off_grid > self.off_grid_told.0
            && self.off_grid_told.1.is_none_or(|t| now.0.saturating_sub(t.0) >= 60_000_000_000)
        {
            crate::out!(
                "{} of this member's frame signatures were off the signature grid and not sent (the rate changed since the start)",
                stats.sig_own_off_grid - self.off_grid_told.0
            );
            self.off_grid_told = (stats.sig_own_off_grid, Some(now));
        }
        let misses = stats.spill_misses;
        if misses <= self.spill_told.0 {
            return;
        }
        self.spill_told.0 = misses;
        if self.spill_told.1.is_some_and(|t| now.0.saturating_sub(t.0) < 60_000_000_000) {
            return;
        }
        self.spill_told.1 = Some(now);
        self.notices.push(SPILL_NOTICE.to_string());
    }

    /// Why the join failed, if it did: the joiner quits.
    pub fn join_failed(&self) -> Option<&str> {
        self.join_failed.as_deref()
    }

    /// pe-diverge's counters (divergence.md 7), if it runs.
    pub fn diverge_counters(&self) -> Option<&pe_diverge::Counters> {
        self.diverge.as_ref().map(|d| d.counters())
    }

    /// (M2 F6) A desync episode standing, for its notice and the player's choice (@gnosarium-ux's design, ruled by
    /// @coordinator-opus): why it stands, the script's label for `Standing::Module` (its asset id's first four bytes,
    /// as the join's console names a script), the members it is desynced with, those taking this machine's world now
    /// (an observed fact, granting nothing), and the present members grouped as step 2 groups them, this machine's
    /// group first. `None` with no standing episode or no pe-diverge.
    pub fn desync_standing(&self) -> Option<DesyncStanding> {
        let d = &self.diverge.as_ref()?.d;
        let why = d.standing()?.clone();
        let script = match &why {
            pe_diverge::Standing::Module { module, .. } => script_label(&*self.replica, module),
            _ => None,
        };
        Some(DesyncStanding {
            why,
            script,
            with: d.desynced_with().into_iter().map(|(k, _)| k).collect(),
            takers: d.takers(),
            groups: d.groups(),
            took_from: d.took_from(),
            refused_while_taking: d.refused_while_taking(),
        })
    }

    /// (M2 F6) A player's choice to take `peer`'s world while the episode stands with the choice open (`Choice`,
    /// `Tied`, or after a failed take): whether it started. The take itself runs as any other (`Sim::start_take`).
    pub fn take_world(&mut self, peer: MemberKey, now: HostTime) -> bool {
        self.diverge.as_mut().is_some_and(|d| d.d.take_world(peer, now))
    }

    /// The verdict the next votes carry (`NotRun` until a root split asks for a self-test).
    pub fn self_test(&self) -> SelfTest {
        self.self_test
    }

    /// This machine's member, if there is a local player.
    pub fn local_member(&self) -> Option<MemberKey> {
        self.local.as_ref().map(|l| l.chain.me())
    }

    /// Agreement's voids this tick, by author ([`SimStats::voided_own`]), and a console line when there are any, so a
    /// run's log shows the actions that never happen even where no rollback line does.
    fn count_voids(&mut self, events: &[AgreeEvent]) {
        // (B3) A voided `Away` (late on a bad link, or a fork) left the body walking and holding here: while still away,
        // the tick sends another, at a new stamp (@engine-architect).
        if let Some(away) = self.away_entry
            && events.iter().any(|e| matches!(e, AgreeEvent::Voided { entry, .. } if *entry == away))
        {
            self.away_entry = None;
            self.away_sent = false;
        }
        let (own, others) = voids_by_author(events, self.local_member());
        let mine: u64 = own.values().sum();
        if mine + others == 0 {
            return;
        }
        self.stats.voided_own += mine;
        self.stats.voided_others += others;
        let reasons: Vec<String> = own.iter().map(|(r, n)| format!("{r} x{n}")).collect();
        let why = if reasons.is_empty() { String::new() } else { format!(" ({})", reasons.join(", ")) };
        self.notices.push(format!(
            "voids: {mine} of this machine's entries{why} and {others} of the other members' are void: their actions \
             don't happen"
        ));
    }

    /// For the tick trace: the other members' entries agreement holds, by class, at each frame not counted yet that
    /// is final or a second old, whichever comes first (each frame once). A final frame's entries are its cut's, so
    /// none is in flight; a second on, an entry in flight has arrived. So a frame short of another member's entries is
    /// one this member hadn't admitted by then: deferred at its pending cap, fetched late, or never sent
    /// ([`crate::trace`]). Called before the tick's finalize, which lets agreement trim the frames below the newest
    /// agreed cut (@design-reviewer's M1 on 34372233), and from what agreement still keeps, so a joiner starts at its
    /// import, not at frame 1.
    /// And the largest receive lateness among them, in ns: an entry's arrival (`EntrySource::arrived_at`) less its
    /// stamp's host time (@diverge-eng, transport.md 9's action latency).
    fn others_due(&mut self, p: Frame) -> ([u64; 4], Option<i64>) {
        let a_second_old = p.0.saturating_sub(u64::from(self.clock.rate_hz().max(1)));
        // (M2 F6) The settled frame h holds every entry stamped below it.
        let final_below = self.settled_frame().map_or(0, |f| f.0.saturating_sub(1));
        let upto = a_second_old.max(final_below);
        self.others_counted = self.others_counted.max(self.agree.kept_from().0.saturating_sub(1));
        let me = self.local_member();
        let (mut n, mut late_max) = ([0u64; 4], None::<i64>);
        for f in self.others_counted + 1..=upto {
            let stamped = self.clock.host_time_of(Frame(f));
            for e in self.agree.entries_at(Frame(f)).unwrap_or(&[]).iter().filter(|e| Some(e.entry.author) != me) {
                n[e.entry.class as usize] += 1;
                if let Some(at) = self.agree.arrived_at(&e.id()) {
                    late_max = late_max.max(Some(at.0 - stamped.0));
                }
            }
        }
        self.others_counted = self.others_counted.max(upto);
        (n, late_max)
    }

    /// The local player's chain and the seq of its last entry agreement took, if there is a local player.
    pub fn local_head(&self) -> Option<(ChainId, u64)> {
        self.local.as_ref().map(|l| l.chain.head())
    }

    /// (M2 F6) The settled frame: agreement's horizon h (`EntrySource::horizon`). Every frame below it holds every
    /// present member's entries; it stands still while a present member is silent (note 3).
    pub fn settled_frame(&self) -> Option<Frame> {
        self.agree.horizon()
    }

    /// (M2 F6) Agreement's frame-signature pair states: each pair of members compared, in step or not.
    pub fn pair_states(&self) -> Vec<pe_seams::PairView> {
        self.agree.pair_states()
    }

    /// (M2 F6, tests) Whether `chain`'s entry at `seq`, or a later one of it, is served below the settled frame: what
    /// "the final cut includes it" was under the vote.
    #[cfg(test)]
    pub(crate) fn settled_through(&self, chain: &ChainId, seq: u64) -> bool {
        let Some(h) = self.settled_frame() else { return false };
        let from = self.agree.kept_from();
        (from.0..h.0).rev().any(|f| {
            self.agree
                .entries_at(Frame(f))
                .is_some_and(|v| v.iter().any(|e| e.entry.chain == *chain && e.entry.seq >= seq))
        })
    }

    /// (M2 F6, tests) The frame signatures this machine's driver passed, in order.
    #[cfg(test)]
    pub(crate) fn signed_points(&self) -> &[pe_seams::SigPoint] {
        &self.signed_points
    }

    /// Agreement's final cut, once one is (S3's `EntrySource::final_cut`).
    pub fn final_cut(&self) -> Option<Cut> {
        self.agree.final_cut().map(|f| f.cut.clone())
    }

    /// The re-sim frame budget's routing on or off ([`Sim::inline_budget`]); off by default.
    pub fn with_inline_budget(mut self, on: bool) -> Sim {
        self.inline_budget = on;
        if !on {
            self.replica.set_inline_budget(None);
        }
        self
    }

    /// The routing on with a fixed budget (a test's: zero sends every rollback whose cost is known to a job).
    pub fn with_inline_budget_of(mut self, budget: Duration) -> Sim {
        self.inline_budget = true;
        self.inline_fixed = Some(budget);
        self
    }

    /// The most a rollback may take on this thread at the rate in force: half a frame period.
    fn inline_budget(&self) -> Option<Duration> {
        let hz = f64::from(self.clock.rate_hz().max(1));
        let half = || self.inline_fixed.unwrap_or_else(|| Duration::from_secs_f64(Budget::DEFAULT_SHARE / hz));
        self.inline_budget.then(half)
    }

    /// The local player `me`: a new chain on agreement's line from `nonce` (`local::chain_nonce`), and the hands
    /// whose inputs step 2 submits each tick. A restart makes a new chain under the same key, which pe-agree v0 does
    /// not take yet (agreement.md 8): the first restart test against pe-agree meets it (@design-reviewer's nit).
    pub fn with_local(mut self, me: MemberKey, nonce: [u8; 32], hands: Arc<dyn HandFeed>) -> Sim {
        self.local = Some(Local {
            chain: Chain::new(self.agree.line(), me, nonce),
            hands,
            grasp: local::Grasp::default(),
            grabs: BTreeMap::new(),
            released: BTreeMap::new(),
            moved: None,
        });
        self
    }

    pub fn stats(&self) -> &SimStats {
        &self.stats
    }

    /// Agreement's own statistics (S3's `stats`).
    pub fn agree_stats(&self) -> pe_seams::AgreeStats {
        self.agree.stats()
    }

    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    /// Agreement's final cut's root (S3's `final_cut`), for tests.
    #[cfg(test)]
    pub(crate) fn final_root(&self) -> Option<pe_seams::Hash> {
        self.agree.final_cut().map(|fc| fc.root)
    }

    /// The replica's present world as pe-world's snapshot, for tests.
    #[cfg(test)]
    pub(crate) fn world(&self) -> Option<Arc<pe_world::WorldSnapshot>> {
        crate::api::snapshot_of(&*self.replica)
    }

    /// The newest view this simulation published, for tests.
    #[cfg(test)]
    pub(crate) fn published(&self) -> Option<Arc<FrameView>> {
        self.published.clone()
    }

    /// The replica's root at `frame`, a frame of its cut grid it still keeps, through S2's `root_at_cut` on a cut with
    /// no entries: the keep-up floor's test compares it (the floor changes how fast, never what is computed).
    #[cfg(test)]
    pub(crate) fn root_at(&mut self, frame: Frame) -> Result<pe_seams::Hash, pe_seams::RootError> {
        let cut = Cut { at: CutRef { line: self.agree.line(), height: 1, frame }, heads: Vec::new() };
        self.replica.root_at_cut(&cut, &mut *self.agree)
    }

    /// One tick at host time `now` (app.md 3): the frame it ticked and what the driver did, or `None` before frame 0.
    pub fn tick(&mut self, now: HostTime) -> Option<(Frame, DriveReport)> {
        // The stall watch's beat at each step (crate::stall): two relaxed stores, no other effect.
        self.beat().enter(stall::sim_phase::INGEST);
        self.stats.ticks += 1;
        let Some(p) = self.clock.frame_at(now) else {
            self.stats.before_frame_0 += 1;
            return None;
        };
        // B (app.md 3, [`crate::shown`]): the shown present, the moment the headset shows plus two periods while an XR
        // session draws, else the present. The hands, stamps and the replica's target go there; agreement, the links
        // and pe-diverge stay on the present, the group's clock.
        let ps = self.shown_present(p, now);
        let tick_start = Instant::now();
        let mut mark = tick_start;
        // The tick trace's counters at the start (crate::trace); nothing at all without one.
        let traced = self.trace.as_ref().map(|_| crate::trace::Before::take(&self.stats.phases, self.stats.received));
        // 1. Messages in. Protocol and Action go to agreement, Repair to pe-diverge; a refusal is a peer's fault,
        // counted and never fatal. Bulk goes to the blob transport (blobs.md); Pose is display-only.
        let mut links = Vec::new();
        let mut lost = Vec::new();
        if let Some(net) = &mut self.net {
            for _ in 0..MAX_IN_PER_TICK {
                let Some(r) = net.poll() else { break };
                // pe-app's own messages (the join's) ride the Protocol lane under their own tag: the hook takes them
                // before agreement could count them as a peer's bad bytes.
                let part = Instant::now();
                if r.lane == Lane::Protocol
                    && let Some(hook) = &mut self.net_hook
                    && hook.claim(r.from, &r.bytes, now, &*self.agree)
                {
                    self.stats.app_in += 1;
                    self.stats.phases.ingest_hook_ns += phases::since(part);
                    continue;
                }
                self.stats.phases.ingest_hook_ns += phases::since(part);
                let part = Instant::now();
                match r.lane {
                    Lane::Protocol | Lane::Action => {
                        match self.agree.receive(r.from, r.lane, &r.bytes, r.at) {
                            Ok(()) => self.stats.received += 1,
                            Err(_) => self.stats.refused += 1,
                        }
                        self.stats.phases.ingest_agree_ns += phases::since(part);
                    }
                    Lane::Repair if self.diverge.is_some() => {
                        let d = self.diverge.as_mut().expect("checked above");
                        match d.receive(r.from, &r.bytes, &mut *self.replica, &mut *self.agree, now, &*self.clock) {
                            Ok(()) => self.stats.repair_in += 1,
                            Err(_) => self.stats.repair_refused += 1,
                        }
                        self.stats.phases.ingest_repair_ns += phases::since(part);
                    }
                    Lane::Bulk => {
                        match self.blobs.receive(r.from, &r.bytes, &*self.replica, now) {
                            true => self.stats.bulk_in += 1,
                            false => self.stats.bulk_refused += 1,
                        }
                        self.stats.phases.ingest_bulk_ns += phases::since(part);
                    }
                    // A dash's pose (crate::dash_pose), for the menu to draw; anything else on Pose is unrouted.
                    Lane::Pose if self.dash_poses.as_ref().is_some_and(|d| d.receive(r.from, &r.bytes, now)) => {}
                    _ => self.stats.unrouted += 1,
                }
            }
            // Before any hello is judged, including the tick a leave cancels a join.
            if (self.leaving != Leaving::Staying || self.image_join.as_ref().is_none_or(|r| r.inviter.is_none()))
                && let Some(hook) = &mut self.net_hook
            {
                hook.end_image_join();
            }
            for e in net.events() {
                self.stats.net_events += 1;
                if let (Some(api), NetEvent::LinkUp { peer } | NetEvent::LinkDown { peer }) = (&self.api, &e) {
                    api.ports.shared.link(*peer, matches!(e, NetEvent::LinkUp { .. }));
                }
                if let Some(hook) = &mut self.net_hook {
                    let part = Instant::now();
                    hook.on_event(&e, &mut *self.agree, &ReplicaFacts(&*self.replica));
                    self.stats.phases.ingest_hook_ns += phases::since(part);
                }
                match e {
                    NetEvent::LinkUp { peer } => links.push((peer, Some(true))),
                    NetEvent::LinkDegraded { peer } => links.push((peer, None)),
                    NetEvent::LinkDown { peer } => links.push((peer, Some(false))),
                    _ => {}
                }
            }
            if let Some(hook) = &mut self.net_hook {
                let part = Instant::now();
                hook.on_tick(now, &mut *self.agree, &ReplicaFacts(&*self.replica));
                lost = hook.take_lost();
                self.stats.phases.ingest_hook_ns += phases::since(part);
            }
        }
        let downs: Vec<MemberKey> = links.iter().filter(|(_, up)| *up == Some(false)).map(|(k, _)| *k).collect();
        let rev = self.agree.present_rev();
        if self.was_member.1 != Some(rev) {
            self.was_member.1 = Some(rev);
            self.was_member.0.extend(self.agree.present());
            // Only a leave of a member this machine knew is news (crate::news; @engine-architect's condition 1).
            self.news.know(self.agree.present());
        }
        for (peer, up) in links {
            match up {
                Some(true) => self.link_up(peer),
                None => self.link_quiet(peer, now),
                Some(false) => self.link_down(peer, p, now),
            }
        }
        for peer in lost {
            self.link_lost(peer, p, now);
        }
        self.tell_drops(now);
        self.stats.phases.ingest_ns += lap(&mut mark);
        self.beat().enter(stall::sim_phase::INPUTS);
        // 2. Local input: both hands at frame `p`'s host time, through the newest view's rig, one input entry each.
        // Before the first view the hands' objects are not known yet, so nothing goes in. Once per frame: a wake (step
        // 7) ticks again within a frame, and that tick takes in messages and re-simulates but adds no second set of
        // inputs for the frame, which would count against the rate budget.
        // Hands are never held or thinned for a backlog (F3 S1; v0.1.3 P2-2, the coordinator's ruling after
        // @fable-reviewer: a thinned pose can drop a hit the player saw, against the user's "no dropping inputs"). Every
        // frame's poses are signed however far behind finality is. Edits never come through here.
        // The frame's edit goes first, before its hand entries, so that a dry run made while pe-api's queue was empty
        // names the seq the edit gets (app.md 3.1). One a frame, never paced: an edit is never void as late for
        // being held back, and the queue's wake (step 7) brings its frame's tick.
        // Stamp-ahead (app.md 3.2): the lead follows the other members' reports, and the frame's entries go that far
        // ahead of the present, never below the chain's last stamp. The speed test reads both hands at `p`'s host time
        // once a frame: while either moves, the lead sheds at most one frame in 11. The pose clock then says which
        // moment the frame's poses carry, so a shed is spread over the stamps up to the next. A member that is leaving
        // sends no more hands, so it reads none.
        // A member frozen for a resync makes no hand entries (divergence.md 4.6), nor one frozen for a history fetch:
        // its view's rig stands still while the player may move, so a pose read against it would be wrong
        // (@neon-reviewer's Low; F5 D).
        let fresh = self.leaving == Leaving::Staying && !self.importing() && self.input_frame.is_none_or(|f| ps > f);
        if let (true, Some(_), Some(l), Some(view)) = (fresh, &self.lead, &self.local, &self.published) {
            // A frame's view is the state at its end (the replica's frame after the step), so the hands go in at the
            // end of the frame they are stamped for: the simulated hand is then where the real one is at that moment.
            let at = self.clock.host_time_of(Frame(ps.0 + 1));
            for (i, side) in [Hand::Left, Hand::Right].into_iter().enumerate() {
                let pose = l
                    .hands
                    .hand_at(side, at)
                    .filter(|h| h.tracked)
                    .and_then(|h| local::world_pose(&view.local_rig, &h).map(|w| (w.pos, w.rot, h.discontinuity)));
                self.motion.observe(ps, i, pose);
            }
            self.stats.moving_frames += u64::from(self.motion.moving());
        }
        let moving = self.motion.moving();
        let (stamp, pose_time) = match (&mut self.lead, &self.local) {
            (Some(lead), Some(l)) => {
                let reports: Vec<(i64, u64)> = self.agree.own_lateness().iter().map(|r| (r.frames, r.seq)).collect();
                self.stats.lead = lead.update(ps, &reports, l.chain.head().1 + 1, moving);
                (self.stats.largest_lead, self.stats.longest_drain) = (lead.largest(), lead.longest_drain());
                let stamp = lead.stamp(ps, l.chain.last_stamp());
                (stamp, fresh.then(|| lead.pose_time(ps, stamp, moving)))
            }
            _ => (ps, None),
        };
        // Never into a frame already stepped: while the shown present holds (the present moved on as the lead shrank by
        // a frame) an edit, a `Leave` or an `Admit` stamped at it would be stepped again, a rollback with no one else's
        // input (the 11-27 host's solo ones). Hand entries wait for a new shown present instead (`fresh`).
        #[cfg(test)]
        if let Some(l) = &self.local {
            self.stamp_trace.push((l.chain.head().1, self.stamp_floor, self.replica.frame()));
        }
        let stamp = stamp.max(self.replica.frame()).max(self.stamp_floor);
        // The graceful quit (app.md 4): once asked, this member's `Leave` goes out first in the frame, at the frame's
        // stamp (never below the chain's last, which a lead may hold above the present), and it is the chain's last
        // entry. No edit or hand entry follows it, and an edit still queued is refused as agreement would refuse it.
        // (@engine-architect's ruling 2026-12-10) Asked before this joiner's import: agreement can't take a `Leave`
        // before the world is in (the quit row's `NotSent`), so the join is cancelled instead. The member it dialled
        // ends it, with a kick once it admitted this one, at once rather than at `T_join`.
        if self.leaving == Leaving::Asked
            && let Some(inviter) = self.image_join.as_ref().and_then(|r| r.inviter)
        {
            if let Some(net) = &mut self.net {
                net.send(inviter, Lane::Protocol, crate::join::AppMsg::JoinCancelled.encode().into());
            }
            self.image_join = None;
            self.joining = None;
            self.catching_up = false;
            self.set_status(None);
            self.leaving = Leaving::JoinCancelled { inviter };
        }
        if self.leaving == Leaving::Asked
            && !self.net_hook.as_ref().is_some_and(|h| h.holds_leave())
            && let Some(l) = &mut self.local
        {
            let leave = l.chain.entry(self.replica.domain(), stamp, Class::Protocol, pe_seams::LEAVE.to_vec());
            match self.agree.submit(leave) {
                Ok(signed) => {
                    l.chain.took(&signed);
                    self.leaving = Leaving::Left { stamp };
                    if let Some(h) = &mut self.net_hook {
                        h.left();
                    }
                }
                Err(e) => {
                    self.stats.leave_refused += 1;
                    let why = format!("{e:?}");
                    if self.leave_refused_why.as_ref() != Some(&why) {
                        self.notices
                            .push(format!("leave: agreement refused this machine's Leave ({why}); trying again"));
                        self.leave_refused_why = Some(why);
                    }
                }
            }
        }
        let leaving = self.leaving != Leaving::Staying;
        // What agreement asks this member to sign (S3 v1.14, agreement.md 8 "Silent members"): a silence vote against a
        // member it has heard nothing new from for the silence time, or a removed member's departure for the world to
        // follow. One at most per frame, at the frame's stamp, never after this member's `Leave`. A refusal is offered
        // again later by agreement.
        if !leaving
            && let Some(l) = &mut self.local
            && let Some(payload) = self.agree.take_protocol()
        {
            let entry = l.chain.entry(self.replica.domain(), stamp, Class::Protocol, payload.to_vec());
            if let Ok(signed) = self.agree.submit(entry) {
                l.chain.took(&signed);
            }
        }
        // A join this member admits holds script commits back from the joiner's ready (app.md 4). Read after step 1,
        // which may have just made the joiner ready, so pe-api's check and this frame's drain below agree with the
        // `Admit` written next.
        let holds_commits = self.net_hook.as_ref().is_some_and(|h| h.holds_script_commits());
        if let Some(api) = &self.api {
            api.ports.shared.joining(holds_commits);
        }
        // The network hook's entry (the inviter's `Admit`, app.md 4), first after a `Leave` would be and never with
        // one: at the frame's stamp, a class Protocol entry of this member's chain. Its check that the world holds no
        // scripts also counts this member's own script commit stamped ahead and not yet stepped.
        let unstepped_script = self.script_stamp.is_some_and(|f| f >= self.replica.frame());
        if !leaving
            && let (Some(hook), Some(l)) = (&mut self.net_hook, &mut self.local)
            && let Some(payload) =
                hook.take_entry(&AdmitFacts(ReplicaFacts(&*self.replica), unstepped_script, stamp), &*self.agree, now)
        {
            let entry = l.chain.entry(self.replica.domain(), stamp, Class::Protocol, payload.to_vec());
            let written = self.agree.submit(entry).map(|signed| l.chain.took(&signed));
            match written {
                Ok(()) => self.stats.hook_entries += 1,
                Err(_) => self.stats.hook_entries_refused += 1,
            }
            hook.entry_written(written, now, &*self.agree);
        }
        // A test harness's admin kick (crate::kick): the console's ask, taken at this frame.
        if !leaving
            && self.present
            && crate::kick::armed()
            && let Some(short) = crate::kick::take_asked()
        {
            match self.harness_kick(&short, stamp) {
                Ok(said) => crate::out!("{said}"),
                Err(e) => crate::err!("pe-app: {e}"),
            }
        }
        if leaving && let Some(api) = &mut self.api {
            for (ticket, _) in api.ports.queue.drain(usize::MAX) {
                api.ports.queue.settle(ticket, Receipt::Refused(pe_seams::agree::SubmitError::AfterLeave));
            }
        }
        if let (false, false, Some(l), Some(api)) = (leaving, self.importing(), &mut self.local, &mut self.api)
            && api.edit_frame.is_none_or(|f| p > f)
        {
            api.edit_frame = Some(p);
            for (ticket, mut sub) in api.ports.queue.drain(1) {
                let script = sub.tx.ops.iter().any(|o| matches!(o, pe_world::edit::Op::CommitScript { .. }));
                // pe-api checks the window too, but a commit it checked before the joiner's ready can reach this
                // drain after it: held back here, nothing sent (app.md 4).
                if script && holds_commits {
                    api.ports.queue.settle(ticket, Receipt::Unavailable(pe_api::api::JOINING.into()));
                    continue;
                }
                // A code commit's `activate_at` is the frame its entry is stamped at, which only this machine knows:
                // the present plus the lead. pe-api leaves it at 0, and pe-world refuses a commit whose `activate_at`
                // is not its stamp (api.md 7.1, world-model.md 7.9).
                sub.tx.set_activation(stamp);
                let payload = sub.tx.encode();
                let bytes = payload.len();
                let entry = l.chain.entry(self.replica.domain(), stamp, Class::Edit, payload);
                let receipt = match self.agree.submit(entry) {
                    Ok(signed) => {
                        l.chain.took(&signed);
                        self.stats.edits += 1;
                        if script {
                            self.script_stamp = Some(stamp);
                        }
                        // Indexed now, not only when a view's record names it, so `edit()` answers for this machine's
                        // own change at once (@api-eng's Low on slice 1).
                        api.ports.shared.index_edit(signed.id(), Arc::new(sub.tx), bytes);
                        let (chain, seq) = l.chain.head();
                        Receipt::Submitted { change: TxId::from(signed.id()), frame: stamp.0, chain, seq }
                    }
                    Err(e) => {
                        self.stats.edits_refused += 1;
                        Receipt::Refused(e)
                    }
                };
                api.ports.queue.settle(ticket, receipt);
            }
        }
        // (B3) Away here and not yet shown so (a domain connected in the background from its start, whose body comes
        // with its join, or an Away refused at travel): the body shows idle as soon as it is in the view.
        if fresh && !self.present && !self.away_sent {
            self.send_away();
        }
        if let (true, Some(l), Some(view)) = (fresh, &mut self.local, &self.published) {
            {
                // At the end of the stamped frame, as the speed test above reads them.
                let at = pose_time
                    .map_or_else(|| self.clock.host_time_of(Frame(ps.0 + 1)), |t| host_time_at(&*self.clock, t + 1.0));
                let domain = self.replica.domain();
                // While the lead sheds, a frame's stamp can stand still: its poses would only replace the last frame's at
                // the same stamp, so they don't go (lossless; a grip's change still goes).
                let thin = self.input_stamp == Some(stamp);
                // The player's locomotion at the same moment as the hands (L4b), kept for the frame's Move entry, and
                // read first: a hand's body-frame pose uses this frame's heading and head (locomotion L3).
                if let Some(moves) = &self.moves {
                    match moves.move_at(at) {
                        Some(m) => {
                            self.stats.moves_sampled += 1;
                            self.last_move = Some((stamp, m));
                        }
                        None => self.stats.moves_absent += 1,
                    }
                }
                // With a body (S5 v1.12's own head names it), the frame's Move goes first, at the hands' stamp. A thinned
                // frame sends none unless a jump was pressed since the last sent: the heading and the press count are
                // cumulative, so the next Move heals what a thinned one would have carried.
                let body = view.heads.iter().find(|h| h.own).map(|h| h.body);
                if let (Some(body), Some((st, m))) = (body, self.last_move)
                    && st == stamp
                {
                    let sample = local::move_sample(&m);
                    let thinned = thin && l.moved.is_some_and(|last| last.jumps == sample.jumps);
                    if let Some(log) = &mut self.move_log {
                        log.record(now, stamp, !thinned, &sample);
                    }
                    if thinned {
                        self.stats.moves_thinned += 1;
                    } else {
                        let hold = move_hold(self.clock.rate_hz());
                        match local::submit_move(&mut l.chain, &mut *self.agree, domain, stamp, body, sample, hold) {
                            Some(_) => {
                                self.stats.moves_sent += 1;
                                l.moved = Some(sample);
                            }
                            None => self.stats.moves_refused += 1,
                        }
                    }
                }
                let frame = body.map(|body| {
                    let (heading, head) = l.moved.map_or((0, [0.0; 3]), |m| (m.heading, m.head_pos));
                    local::BodyFrame { body, heading, head }
                });
                let sent = local::submit_hands(
                    &mut l.chain,
                    &mut l.grasp,
                    &*l.hands,
                    &WorldGrasps {
                        replica: &*self.replica,
                        #[cfg(test)]
                        pins: self.pick_pins.as_deref(),
                        #[cfg(test)]
                        skew: self.pick_skew,
                    },
                    view,
                    at,
                    now,
                    stamp,
                    domain,
                    &mut *self.agree,
                    thin,
                    frame.as_ref(),
                    self.rig_before,
                );
                self.stats.inputs += u64::from(sent.took);
                self.stats.inputs_refused += u64::from(sent.refused);
                self.stats.poses_thinned += u64::from(sent.thinned);
                self.stats.hands_out_of_reach += u64::from(sent.out_of_reach);
                // A grasp's edge of this member's own lets the held pose changes go in this tick's advance, so its
                // grab, release or throw is stepped on the corrected world (@astra-deliberator).
                if sent.closes.iter().chain(&sent.opens).any(|&n| n > 0) {
                    self.coalesce.flush();
                }
                for (i, h) in self.stats.hands.iter_mut().enumerate() {
                    h.closes += u64::from(sent.closes[i]);
                    h.opens += u64::from(sent.opens[i]);
                    h.releases += u64::from(sent.releases[i]);
                    h.throws += u64::from(sent.throws[i]);
                    h.handovers += u64::from(sent.handovers[i]);
                }
                // Each throw, with the velocity it carries and the fastest the object moved with the hand over the
                // 50 ms up to the opening (the weak-throw fix): a window can be tuned from these with no format change.
                for t in &sent.thrown {
                    let speed = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
                    crate::out!(
                        "throw: {} hand, object {:?}, {:.2} m/s (peak {:.2} m/s over 50 ms), spin {:.1} rad/s, stamp {}",
                        ["left", "right"][t.hand],
                        t.object,
                        speed(t.linear),
                        t.peak,
                        speed(t.angular),
                        stamp.0
                    );
                }
                for (i, id) in sent.grabs {
                    self.stats.hands[i].grabs += 1;
                    l.grabs.insert(id, (i, None));
                }
                for (id, object) in sent.released {
                    l.released.insert(id, (object, stamp, false));
                }
            }
            self.input_frame = Some(ps);
            self.input_stamp = Some(stamp);
        }
        // The console's `hand-mode` (the pull-ahead plan's 1.10, crate::handfeel): the mode asked for, for both of this
        // member's hands, at the frame's stamp. It waits while no hand of this member is in the view yet, and goes
        // again, to both hands, at the next tick if agreement refused either (`TooLate` on a member behind, or
        // `BelowOwnStamp`): sending the mode again to a hand that has it changes nothing (@design-reviewer's L1). A
        // member that is leaving sends none.
        // The console's hand feel is the present domain's: a connected one leaves the ask for it (B2).
        if let (false, true, Some(feel), Some(l), Some(view)) =
            (leaving, self.present, &self.hand_feel, &mut self.local, &self.published)
            && let Some(mode) = feel.take_pending()
        {
            let sent =
                local::submit_hand_mode(&mut l.chain, view, mode, stamp, self.replica.domain(), &mut *self.agree);
            if sent.took == 0 || sent.refused > 0 {
                feel.put_back(mode);
            }
            self.stats.hand_modes += u64::from(sent.took);
            self.stats.hand_modes_refused += u64::from(sent.refused);
        }
        if self.hand_feel.as_ref().is_some_and(|f| f.version() != self.hand_feel_shown) {
            self.show_status();
        }
        // The console's `slow <ms>` changed the deliberate slowdown: the line says so at once, even while joining.
        if self.slow_frame.as_ref().is_some_and(|s| s.ms() != self.slow_frame_shown) {
            self.show_status();
        }
        if let (Some(l), Some(api)) = (&self.local, &self.api) {
            let (chain, last) = l.chain.head();
            api.ports.shared.draft(chain, last + 1);
        }
        self.stats.phases.inputs_ns += lap(&mut mark);
        self.beat().enter(stall::sim_phase::AGREE);
        // 3. Agreement's time. Its messages go to the network's outbox; a full queue is pe-net's local fault, never
        // a stall (transport.md 7). A world alone has nowhere to send them. First the replica's stepped frame, which
        // agreement reports to its peers and leads by (F3 S2): a slow replica's votes then come for cuts it can root.
        let stepped = self.replica.frame();
        self.stamp_floor = self.stamp_floor.max(stepped);
        self.agree.stepped(stepped);
        let out = self.agree.tick(now, &*self.clock);
        match &mut self.net {
            Some(net) => {
                self.stats.sent += out.len() as u64;
                for o in out {
                    net.send(o.to, o.lane, o.bytes);
                }
            }
            None => self.stats.unsent += out.len() as u64,
        }
        self.stats.phases.agree_ns += lap(&mut mark);
        self.beat().enter(stall::sim_phase::DRIVE);
        // 4. The replica, through pe-replica's driver. `present` is exclusive, so frame `p` is simulated. First the
        // budget's keep-up floor: what the last call needed to reach its present, rollback included, plus the frames
        // `p` advanced since the previous tick, plus one, capped (`Budget`). A joiner's replica is empty until its import
        // ends, so nothing drives it then (`join_from_image`).
        // The console's typed `fault` (`--arm-fault`, crate::fault): it fires at the next frame the replica steps.
        if !self.importing()
            && let Some(at) = self.fault.as_ref().and_then(|f| f.take_request(self.replica.frame()))
        {
            self.notices.push(format!("FAULT: the test fault fires at the end of frame {} (--arm-fault)", at.0));
        }
        let stepped_before = self.replica.frame();
        // The trace's `others_*`, before drive: its finalize lets agreement trim the frames below the agreed cut.
        let (others, others_late_max_ns) =
            if traced.is_some() && !self.importing() { self.others_due(p) } else { ([0; 4], None) };
        self.coalesce.set_now(now);
        let report = if self.importing() { DriveReport::default() } else { self.drive(ps) };
        // A join's line comes down on time even while nothing else touches the status line (catching up, frozen;
        // @design-reviewer's L1 on e7dff1eb).
        if self.status_flash.as_ref().is_some_and(|(_, until)| Instant::now() >= *until) {
            self.show_status();
        }
        if !self.importing() {
            self.watch_lag(p, now);
            self.watch_responding();
            self.watch_desync(p, now);
        }
        // `PE_CUT_LOG` (crate::cutlog): each finalize result with the root its cut is final with: the final cut the
        // driver passed (`final_cut()`, or an older one whose root the replica still worked on, C). The poll flushes
        // within a second even when no cut follows.
        #[cfg(test)]
        if let Some(point) = &report.signed {
            self.signed_points.push(*point);
        }
        let me = self.local_member();
        if let Some(log) = &mut self.cut_log {
            if let Some(fc) = &report.passed {
                for (cut, f) in report.finalized.iter().filter(|(c, _)| *c == fc.cut.at) {
                    log.record(now, cut, &fc.root, f);
                }
            }
            // (M2 F6) The frame signature passed this tick, with its root.
            if let Some(point) = &report.signed {
                log.record_signed(now, self.agree.line(), point.frame, &point.root);
            }
            // (S1, M2) The settled frame once a second, and each of this machine's pairs when its state changes.
            if self.cut_log_settled.is_none_or(|t| now.0.saturating_sub(t.0) >= 1_000_000_000) {
                self.cut_log_settled = Some(now);
                if let Some(h) = self.agree.horizon() {
                    log.settled(now, h, p);
                }
            }
            if let Some(me) = me {
                for v in self.agree.pair_states() {
                    let peer = if v.a == me {
                        v.b
                    } else if v.b == me {
                        v.a
                    } else {
                        continue;
                    };
                    let state = pair_state_name(&v.state);
                    if self.cut_log_pairs.get(&peer).is_none_or(|s| *s != state) {
                        log.pair(now, &peer, state);
                        self.cut_log_pairs.insert(peer, state);
                    }
                }
            }
            log.poll(now);
        }
        self.stats.phases.drive_ns += lap(&mut mark);
        self.beat().enter(stall::sim_phase::EVENTS);
        if let Some(line) = self.fault.as_ref().and_then(|f| f.take_announcement()) {
            self.notices.push(line);
        }
        // 5. S3's events, and pe-diverge: one drain after `drive` gives the spec's ordered list (S3's queue keeps its
        // order), with each finalize result placed after its cut's `CutFinal` ([`crate::diverge`]). Its actions are
        // routed in this tick, and its Repair-lane messages go to the outbox.
        let part = Instant::now();
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut events = self.agree.events();
        #[cfg(test)]
        events.append(&mut self.planted);
        self.stats.phases.events_drain_ns += phases::since(part);
        let part = Instant::now();
        if let Some(hook) = &mut self.net_hook {
            hook.on_agree_events(&events, &*self.agree, p, u64::from(self.clock.rate_hz()), now);
        }
        self.stats.phases.events_hook_ns += phases::since(part);
        let part = Instant::now();
        self.check_history(&events, p, now);
        self.stats.phases.events_history_ns += phases::since(part);
        let part = Instant::now();
        self.check_own_removal(&events);
        self.stats.events += events.len() as u64;
        if !self.cant_catch_up && events.iter().any(|e| matches!(e, AgreeEvent::CannotCatchUp)) {
            self.cant_catch_up = true;
            self.set_status(Some(cant_catch_up_status()));
        }
        self.count_voids(&events);
        let me = self.local_member();
        let shown_at = Instant::now();
        self.news.present(self.agree.present().len());
        self.news.events(&events, me, shown_at);
        let lines = self.news.take_due(self.agree.horizon(), shown_at);
        self.notices.extend(lines);
        self.joiners.events(&events, me, shown_at);
        self.settling.events(&events);
        // After this tick's events, so a joiner admitted in it is already shown as joining (@neon-reviewer).
        if !self.importing() {
            self.watch_settling(p, now);
        }
        self.stats.phases.events_counts_ns += phases::since(part);
        let part = Instant::now();
        self.note_rollback(&report.advance, stepped_before, p, now, &events);
        self.stats.phases.events_rollback_ns += phases::since(part);
        self.stats.recasts = self.agree.stats().recasts;
        self.stats.join_departures = self.net_hook.as_ref().map_or(0, |h| h.join_departures());
        self.stats.phases.events_ns += lap(&mut mark);
        self.beat().enter(stall::sim_phase::DIVERGE);
        let mut take = None;
        if let Some(d) = &mut self.diverge {
            let pairs = self.agree.pair_states();
            let may_hold = self.hold_waiters.is_none();
            let (out, asked) = d.step(
                &pairs,
                &mut *self.replica,
                &mut *self.agree,
                now,
                &*self.clock,
                self.fault.as_deref(),
                may_hold,
                &mut self.stats,
                &mut self.notices,
            );
            take = asked;
            match &mut self.net {
                Some(net) => {
                    self.stats.repair_out += out.len() as u64;
                    for o in out {
                        net.send(o.to, o.lane, o.bytes);
                    }
                }
                None => self.stats.unsent += out.len() as u64,
            }
        }
        // A take waiting for its bound goes once pe-diverge no longer takes (the episode ended or moved on: @fable-
        // reviewer's item 6).
        let taking = self.diverge.as_ref().is_some_and(|d| d.d.taking());
        let waiting = self.take_waiting.take().filter(|_| taking);
        if let Some((from, at_least)) = take.or(waiting) {
            self.start_take(from, at_least, p, now, false);
        }
        self.catch_up(p, now);
        self.catch_up_lost(p, now);
        let images = Instant::now();
        self.drive_images(p, &downs, now);
        self.stats.phases.images_ns += u64::try_from(images.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.check_spill(now);
        self.check_lost(now);
        // `--check-replay` (crate::replay): a replay the console asked for.
        if self.replay.is_some() && crate::replay::take_request() {
            match self.start_replay() {
                Some(Ok(h)) => {
                    if let Some(old) = self.replaying.replace(h) {
                        let _ = old.join();
                    }
                }
                Some(Err(e)) => self.notices.push(format!("replay: couldn't start the replay's thread: {e}")),
                None => {}
            }
        }
        self.stats.phases.diverge_ns += lap(&mut mark);
        self.beat().enter(stall::sim_phase::EVENTS);
        // A proposal opens each view: the quit's bound follows the smoothed interval between them (app.md 4).
        for _ in events.iter().filter(|e| matches!(e, AgreeEvent::Proposed { .. })) {
            self.view_time.proposed(now);
        }
        let part = Instant::now();
        if let Some(api) = &mut self.api {
            api.voided.extend(events.iter().filter_map(|e| match e {
                AgreeEvent::Voided { entry, reason, .. } => Some((*entry, *reason)),
                _ => None,
            }));
            // (M2 F6) No vote: the change log confirms what settled, the entries below the settled frame h. Its cut is
            // h with each chain's highest seq served below it, read frame by frame as h rises (a re-base reads again
            // from its base). Voids are reported as entries link, before h passes them, so they are in hand here.
            // At the view's `final_frame`, the frame the settled records use (E: `records_settled`, h held below a
            // running preview of this machine's code; @engine-architect): the change log and the view
            // never disagree, and with no `final_frame` (before any h) nothing is confirmed.
            if let Some(h) = self.replica.view().final_frame {
                let from = api.settled_read.max(self.agree.kept_from());
                let from = if h < api.settled_read { self.agree.kept_from() } else { from };
                for f in from.0..h.0 {
                    for e in self.agree.entries_at(Frame(f)).unwrap_or(&[]) {
                        let head = api.settled_heads.entry(e.entry.chain).or_insert(pe_seams::ChainHead {
                            chain: e.entry.chain,
                            author: e.entry.author,
                            seq: 0,
                            entry: e.id(),
                        });
                        if e.entry.seq >= head.seq {
                            (head.seq, head.entry) = (e.entry.seq, e.id());
                        }
                    }
                }
                api.settled_read = h;
                let at = CutRef { line: self.agree.line(), height: h.0, frame: h };
                if api.confirmed.as_ref() != Some(&at) {
                    let cut = Cut { at, heads: api.settled_heads.values().copied().collect() };
                    api.ports.log.confirm_cut(&cut, &api.voided);
                    api.voided.clear();
                    api.confirmed = Some(at);
                }
            }
        }
        self.stats.phases.events_log_ns += phases::since(part);
        if let Some(log) = &self.event_log {
            log.lock().expect("the event log").extend(events);
        }
        self.stats.phases.events_ns += lap(&mut mark);
        self.beat().enter(stall::sim_phase::PUBLISH);
        // 6. The replica's newest view, at the newest frame it completed (S2 v1.10). While it re-simulates the view
        // holds, so nothing new goes out. It carries the composed health, so pe-render's "resyncing" line and
        // session_info read one value (@design-reviewer's Low): while a root split is open, a copy of the view with
        // it. When only the health changed (a split opened or closed while the replica's view held), the copy is a
        // publication with nothing new since the last ([`health_only`]): readers that take each publication's records
        // in order see none twice.
        let view = self.replica.view();
        let health = self.health_of(&view);
        let same_view = self.source_view.as_ref().is_some_and(|v| Arc::ptr_eq(v, &view));
        // Its rollbacks since the view before it: the run's deepest (G9).
        self.stats.deepest_rollback = self.stats.deepest_rollback.max(view.counters.deepest_rollback);
        // A joiner's empty replica has nothing to show until its import ends (app.md 4).
        let showing = !self.importing();
        self.blobs.importing(!showing);
        if showing && (!same_view || self.published.as_ref().is_some_and(|v| v.health != health)) {
            let mut out = if same_view {
                Arc::new(health_only(&view, health))
            } else if view.health == health {
                view.clone()
            } else {
                Arc::new(FrameView { health, ..(*view).clone() })
            };
            // (F5 owed row 1) When the replica can't vouch for its state from a frame (a module it lacks, a lost
            // change), its final reads stay below it, so a joiner's log shows the hold. A frame's signature lags the
            // present by a few frames in any healthy run, so a hold is said only once it has stood for a second (the
            // replica's own frames), and its end only after it was said: not twice a frame (row 2's log had 3,233).
            // (@engine-architect's ruling on row 1, part 3) A module counted gone here that arrived later runs from its
            // arrival on and is never applied to past frames: this machine is knowingly out of step from its
            // activation, and the player is told which script, not "can't confirm the game".
            let late = self.replica.rerun_status().late_module;
            if let Some((module, from)) = late
                && self.late_module_said != Some(module)
            {
                self.late_module_said = Some(module);
                let id = (crate::api::snapshot_of(&*self.replica))
                    .and_then(|s| s.modules().iter().find(|(_, r)| r.author_module == module).map(|(a, _)| *a))
                    .map_or_else(|| "?".to_string(), |a| crate::scripts::short(&a));
                crate::out!(
                    "scripts: script {id} arrived too late to apply to past frames (active from frame {}): it runs here from now on, and this machine's world differs from the others' from that frame",
                    from.0
                );
                self.notices.push(format!(
                    "Script {id} arrived too late to apply to past frames: this machine's world differs from the others' from frame {}.",
                    from.0
                ));
            }
            let unvouched = self.replica.first_unvouched();
            let here = self.replica.frame();
            match (unvouched, self.unvouched_said) {
                (Some(_), None) => self.unvouched_said = Some((here, false)),
                (Some(f), Some((since, false))) if here.0 >= since.0 + u64::from(self.clock.rate_hz()) => {
                    crate::out!("replica: final reads held below frame {} (not vouched for here yet)", f.0);
                    self.unvouched_said = Some((since, true));
                }
                (None, Some((_, said))) => {
                    if said {
                        crate::out!("replica: final reads no longer held");
                    }
                    self.unvouched_said = None;
                }
                _ => {}
            }
            if let Some(api) = &self.api {
                self.feed_api(api, &out);
                // A module whose build failed here, which a rung-2 repair may wait on (divergence.md 4.2): pe-diverge
                // ends that wait at once (build asymmetry), by the module's hash, the row's `author_module`.
                if let Some(d) = self.diverge.as_mut() {
                    let failed = api.ports.shared.builds_failed_here();
                    // Level-triggered: a script that builds later leaves the list (@fable-reviewer's nit). With no
                    // snapshot to read the rows from, the last list stands.
                    if failed.is_empty() {
                        d.d.set_builds_failed(&[]);
                    } else if let Some(s) = crate::api::snapshot_of(&*self.replica) {
                        let modules: Vec<pe_seams::Hash> =
                            failed.iter().filter_map(|a| s.modules().get(a).map(|row| row.author_module)).collect();
                        d.d.set_builds_failed(&modules);
                    }
                }
            }
            if self.net.is_some() {
                self.blobs.on_view(&out, &*self.replica, &*self.agree);
            }
            // A local display: the grant in this machine's world as stepped, not the agreed one (@world-chunks; the
            // fold at the present is only for an inviter's own `Admit`). Read only when a record carries a note.
            let me = self.local_member();
            let replica = &*self.replica;
            let admin = || {
                me.is_some_and(|m| {
                    crate::api::snapshot_of(replica)
                        .is_some_and(|s| s.members().any(|(k, perms)| k == m && perms & pe_world::perm::ADMIN != 0))
                })
            };
            self.news.view(&out.changes, me, admin, Instant::now());
            if let Some(l) = &mut self.local {
                l.grab_fates(&out.changes, &mut self.stats.hands);
                // What this member's own `Release`s let go of in these steps: the display hands it off rather than
                // correcting it (render.md 8, D4).
                let let_go = l.let_go(&out, self.clock.rate_hz());
                if !let_go.is_empty() {
                    out = Arc::new(released_local(&out, &let_go));
                }
            }
            // (B6) A domain connected in the background draws nothing: what it would put in its own slot, mesh store
            // and groups nobody reads, so it skips them (@engine-architect). Travel forces the next publication.
            if self.present {
                if self.mesh_store_due
                    && let Some(m) = &self.mesh_store
                    && let Some(snap) = crate::api::snapshot_of(&*self.replica)
                {
                    m.follow(snap.blob_store());
                    self.mesh_store_due = false;
                }
                // The group tint's groups go up before the view, so the presenter finds them with it. Only a reading
                // at the view's own frame is kept (S2 v1.18).
                if let Some((slot, on)) = &self.groups
                    && on.load(Ordering::Relaxed)
                    && let Some(g) = self.replica.physics_groups().filter(|g| g.frame == out.frame)
                {
                    slot.push(g);
                }
                self.slot.publish(out.clone());
            }
            if let Some(p) = self.published.as_ref().filter(|p| p.frame < out.frame) {
                self.rig_before = Some((p.sim_time, p.local_rig));
            }
            self.published = Some(out);
            self.source_view = Some(view);
            self.stats.published += 1;
        }
        if let Some(net) = &mut self.net {
            let me = self.local.as_ref().map(|l| l.chain.me());
            // A member with no link up yet (admitted, not yet dialed) would drop an ask unsent (@engine-architect L2).
            let up = |m: &pe_seams::PeerId| net.link(*m).state == pe_seams::LinkState::Up;
            let peers: std::collections::BTreeSet<_> = self
                .agree
                .present()
                .into_iter()
                .filter(|m| Some(*m) != me && !self.down.contains(m) && up(m))
                .collect();
            // This player's dash pose, to the same members (crate::dash_pose).
            if let Some(bytes) = self.dash_poses.as_ref().and_then(|d| d.due(now)) {
                let bytes = bytes::Bytes::from(bytes);
                for to in &peers {
                    net.send(*to, Lane::Pose, bytes.clone());
                }
            }
            self.blobs.peers(peers);
            for (to, bytes) in self.blobs.poll(now, &*self.replica) {
                net.send(to, Lane::Bulk, bytes);
            }
        }
        self.stats.blobs = self.blobs.stats();
        self.stats.phases.publish_ns += lap(&mut mark);
        self.beat().enter(stall::sim_phase::AFTER);
        // How far finality trails the present at the end of this tick (G9): about how long an action taken now takes
        // to become final. Not while a joiner imports: it has no history to finalize yet.
        // (M2 F6) The settled frame's lag: how long an action taken now takes to settle.
        let settled = self.settled_frame();
        self.stats.settled = settled;
        if !self.importing()
            && let Some(h) = settled
        {
            self.stats.final_lag.record(p.0.saturating_sub(h.0));
        }
        let tick = phases::since(tick_start);
        self.stats.phases.tick_ns += tick;
        self.stats.phases.longest_tick_ns = self.stats.phases.longest_tick_ns.max(tick);
        if let Some(sink) = &mut self.lag {
            sink.tick(crate::lag::TickMeasures {
                now,
                rate_hz: self.clock.rate_hz(),
                present: p.0,
                shown: self.replica.view().frame.0,
                tick_ns: tick,
                lead: self.stats.lead,
                final_frame: self.agree.horizon().map(|f| f.0),
            });
        }
        // Drained every tick, display or not: the swaps' times go to the stats too (R3's trigger).
        let resims = self.replica.resim_report();
        let mut swap_max_us = 0;
        for took in &resims.swaps {
            let us = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
            swap_max_us = swap_max_us.max(us);
            self.stats.swaps += 1;
            self.stats.swap_us_max = self.stats.swap_us_max.max(us);
            self.stats.swaps_long += u64::from(*took > SWAP_LONG);
        }
        if self.resim.is_some() {
            let drift = crate::resimview::shown(crate::resimview::Part::Drift);
            let newest = if drift { self.newest_stamps_throttled(p) } else { Vec::new() };
            let rt = crate::resimview::ResimTick {
                now,
                rate_hz: self.clock.rate_hz(),
                tick_ns: tick,
                shown: self.replica.view().frame.0,
                report: resims,
                newest,
                me: self.local_member(),
            };
            if let Some(sink) = &mut self.resim {
                sink.tick(rt);
            }
        }
        let pending = if traced.is_some() { self.agree.stats().pending_entries } else { 0 };
        if let (Some(t), Some(before)) = (self.trace.as_mut(), traced) {
            let at_end = crate::trace::Tick {
                p,
                ps,
                now,
                tick_ns: tick,
                rolled_back_to: report.advance.rolled_back_to,
                caught_up: report.advance.caught_up,
                frame: self.replica.frame(),
                final_frame: self.agree.horizon(),
                budget: self.budget.frames(),
                cost_ns: self.budget.cost().map(|c| u64::try_from(c.as_nanos()).unwrap_or(u64::MAX)),
                backlogged: self.agree.backlogged(),
                holds: self.stats.holds,
                inputs: self.stats.inputs,
                refused: self.stats.inputs_refused,
                thinned: self.stats.hands_floor_thinned,
                published: self.stats.published,
                out_of_reach: self.stats.hands_out_of_reach,
                others,
                pending,
                others_late_max_ns,
                lead: self.lead.as_ref().map_or(0, |l| l.lead()),
                swaps: self.stats.swaps,
                swap_max_us,
            };
            t.record(&before, &self.stats.phases, self.stats.received, at_end);
        }
        Some((p, report))
    }

    /// B's shown present for the present `p` at `now` (app.md 3, [`crate::shown`]): the last frame that ends at or
    /// before the newest hand sample (less the delay setting), so its hands are read inside the ring and never
    /// forecast; `p` itself without an XR session, and never below either.
    fn shown_present(&mut self, p: Frame, now: HostTime) -> Frame {
        let newest = self.shown.as_ref().and_then(|lead| lead.newest(now));
        let ps = newest
            .map(|t| crate::shown::shown_target(t, self.display_delay))
            .and_then(|t| self.clock.frame_at(t))
            .map_or(p, |f| Frame(f.0.saturating_sub(1)).max(p));
        // Never back below the last: a falling lead would put this member's next entries (an edit while the hands are
        // still) into frames already stepped, a rollback with no one else's input (the 11-27 host's solo ones).
        let ps = ps.max(self.shown_floor);
        self.shown_floor = ps;
        self.stats.shown_ahead = ps.0 - p.0;
        self.stats.largest_shown_ahead = self.stats.largest_shown_ahead.max(self.stats.shown_ahead);
        self.stats.ticks_shown_ahead += u64::from(ps > p);
        ps
    }

    /// Step 4: the replica through pe-replica's driver, to `p` included.
    fn drive(&mut self, p: Frame) -> DriveReport {
        if let Some(b) = self.budget.at_present(p) {
            self.replica.set_budget(b);
        }
        if self.inline_budget {
            let b = self.inline_budget();
            self.replica.set_inline_budget(b);
        }
        let started = Instant::now();
        let report = {
            // Times the replica's calls into `phases`, and passes each through unchanged.
            let log = self.replay.as_mut();
            let coalesce = Some(&mut self.coalesce);
            let mut timed = Timed {
                inner: &mut *self.replica,
                times: &mut self.stats.phases,
                log,
                coalesce,
                #[cfg(test)]
                entries: self.final_entries.as_deref(),
            };
            // (M2 F1) Frame signatures are paced at the rate in force.
            self.driver.set_rate(self.clock.rate_hz());
            self.driver.drive(&mut timed, &mut *self.agree, Frame(p.0 + 1), self.self_test)
        };
        self.stats.coalesce = self.coalesce.stats;
        self.stats.sig_signed += u64::from(report.signed.is_some());
        let frames = report.advance.resimulated + report.advance.stepped;
        if let Some(b) = self.budget.observe(frames, started.elapsed()) {
            self.replica.set_budget(b);
        }
        // The next keep-up floor: what reaching the present asked of this call, rollback included.
        self.budget.called(frames, (p.0 + 1).saturating_sub(self.replica.frame().0));
        self.stats.votes += report.votes.len() as u64;
        self.stats.finalized += report.finalized.len() as u64;
        self.stats.finals_skipped += report.skipped.len() as u64;
        if let Some(api) = &self.api {
            // A swap's corrections reach below the frame it rolled back to (P6): pe-api's kept snapshots go from there.
            let back = report.advance.rolled_back_to.into_iter().chain(report.advance.corrected_from).min();
            if let Some(k) = back {
                api.ports.shared.rolled_back(k);
            }
            api.ports.shared.caught_up(report.advance.caught_up);
        }
        self.count_hold(report.advance.caught_up);
        if self.catching_up && self.joining.is_none() && report.advance.caught_up {
            self.catching_up = false;
            let now = self.clock.host_time_of(p);
            self.slow.caught_up(now);
            self.set_status(None);
        }
        report
    }

    /// The health this machine reports (session_info's): the replica's, and `Repairing` from the desync's frame while
    /// a pe-diverge rung runs ([`pe_diverge::Diverge::open_since`]). A desync that stands with nothing running is shown
    /// by the pair states, and its health stays the replica's, so settled reads go on as this machine's own vouched
    /// state (@coordinator-opus's ruling (a), 2026-12-10).
    fn health_of(&self, view: &FrameView) -> Health {
        let open = self.diverge.as_ref().and_then(|d| d.d.open_since());
        match (view.health, open) {
            (h, None) => h,
            (Health::Agreed, Some(s)) => Health::Repairing { since: s },
            (Health::Repairing { since }, Some(s)) => Health::Repairing { since: since.min(s) },
        }
    }

    /// The health of the newest view published ([`Sim::health_of`] its replica's view), `Agreed` before the first.
    pub fn health(&self) -> Health {
        self.published.as_deref().map_or(Health::Agreed, |v| v.health)
    }

    /// Step 6 for pe-api (app.md 3.1): the view's change records, the present world, the world at `Cv`, and the
    /// transactions of the edit entries the records name, each decoded once.
    fn feed_api(&self, api: &ApiLoop, view: &FrameView) {
        let shared = &api.ports.shared;
        // Activations first: the publication's final frame then tells those it passes (api.md 7).
        api.ports.log.activations(&view.activations, &view.activations_retracted);
        api.ports.log.publish(&view.changes, view.final_frame.map(|f| f.0), view.health);
        if let Some(s) = crate::api::snapshot_of(&*self.replica) {
            // What each active script does here, logged on a change and given to pe-api (crate::scripts, F5).
            let mut watch = self.scripts.borrow_mut();
            let notes = self.replica.script_notes();
            // The order's cycles and the world's pins, for the console's `cycles` (crate::cycles).
            // The dash's cycles list is the present domain's (B4).
            if self.present {
                crate::cycles::refresh(&s, &notes.cycles);
            }
            for line in watch.update(&s, &notes) {
                match line {
                    crate::scripts::Line::Out(l) => crate::out!("{l}"),
                    crate::scripts::Line::Err(l) => crate::err!("{l}"),
                }
            }
            shared.runner_not_running(watch.not_running());
            shared.order_inputs(notes.order);
            shared.keep(s);
        }
        if let Some(s) = crate::api::agreed_of(&*self.replica) {
            shared.agreed(s);
        }
        for r in view.changes.iter().filter(|r| r.class == Class::Edit && !shared.has_edit(&r.entry)) {
            let signed = self.agree.entries_at(r.frame).and_then(|es| es.iter().find(|e| e.id() == r.entry));
            if let Some(e) = signed
                && let Some(tx) = pe_world::edit::Transaction::decode(&e.entry.payload)
            {
                shared.index_edit(r.entry, Arc::new(tx), e.entry.payload.len());
            }
        }
    }

    fn count_hold(&mut self, caught_up: bool) {
        self.hold = match (caught_up, self.hold) {
            (true, _) => None,
            (false, None) => {
                self.stats.holds += 1;
                Some(1)
            }
            (false, Some(n)) => Some(n + 1),
        };
        if let Some(n) = self.hold {
            self.stats.longest_hold = self.stats.longest_hold.max(n);
        }
    }

    /// When the next tick is due: the start of the frame after `ticked`, or of frame 0, but never sooner than one
    /// frame period from `now` while the clock has no frame yet. With pe-net's clock model, `host_time_of(Frame(0))`
    /// means nothing until the clock converges (transport.md 5.4), so a shorter floor would wake the thread many
    /// times a frame for the whole convergence. Once pe-net's runner is wired, it ends the wait early through the
    /// thread's [`Waker`] when the clock converges.
    fn next_due(&self, ticked: Option<Frame>, now: HostTime) -> HostTime {
        match ticked {
            Some(p) => self.clock.host_time_of(Frame(p.0 + 1)),
            None => {
                let period = Duration::from_nanos(1_000_000_000 / u64::from(self.clock.rate_hz()));
                self.clock.host_time_of(Frame(0)).max(now.plus(period))
            }
        }
    }
}

/// Wakes the simulation thread before its next frame is due. The network inbox and the edit queue call it when they
/// push (app.md 3, step 7). A wake that comes while the thread is busy is kept for its next wait, so none is lost.
#[derive(Clone, Debug)]
pub struct Waker(thread::Thread);

impl Waker {
    pub fn wake(&self) {
        self.0.unpark();
    }
}

/// The running simulation thread.
pub struct SimThread {
    join: JoinHandle<SimStats>,
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
}

/// What a simulation shows itself to and reads its player from (domain browser M2, B2): the frame slot and status
/// line it publishes to, the hand and locomotion feeds, the display lead, the dash's state, the mesh store, and the
/// process's readouts, which only the present domain has. A session's `Kept` makes one
/// (`session::Kept::presentation`); Travel hands a running simulation another ([`SimThread::present`]).
pub struct Presentation {
    pub present: bool,
    pub slot: Arc<FrameSlot>,
    pub hands: Arc<dyn HandFeed>,
    pub moves: Arc<dyn MoveFeed>,
    pub shown: Arc<crate::shown::DisplayLead>,
    pub status: Arc<pe_render::notices::StatusLine>,
    pub link_notes: crate::leave::LinkNotes,
    pub dash_poses: crate::dash_pose::DashPoses,
    pub desync_choice: crate::desync_choice::DesyncChoice,
    pub meshes: crate::look::MeshStore,
    pub lag: Option<Arc<crate::lag::LagReadout>>,
    pub groups: Option<Arc<pe_render::groups::GroupSlot>>,
    pub resim: Option<Arc<crate::resimview::ResimBoard>>,
    pub slow_frame: Option<Arc<crate::slowframe::SlowFrame>>,
}

/// What the simulation thread and its owner share beyond the stop flag: the graceful quit (app.md 4).
#[derive(Default)]
struct Shared {
    /// The owner asks this member to leave.
    leave: AtomicBool,
    /// The loop has ticked since the request, so `bound_ms` is the quit's bound.
    asked: AtomicBool,
    /// The quit's [`LeaveStatus`], as [`LeaveStatus::code`], after the latest tick.
    status: std::sync::atomic::AtomicU8,
    /// The quit's bound in milliseconds after the latest tick; 0 before the first.
    bound_ms: std::sync::atomic::AtomicU64,
    /// The other members of this member's epoch, after the latest tick.
    others: std::sync::Mutex<Vec<MemberKey>>,
    /// Whether they go on without this leaving member, as it sees them ([`Sim::rest_with`]), after the latest tick.
    rest: std::sync::Mutex<Option<crate::leave::Rest>>,
    /// (B2) A presentation the owner hands over, taken at the start of the loop's next pass.
    swap: std::sync::Mutex<Option<Presentation>>,
    /// How many handed-over presentations the loop has taken.
    swapped: std::sync::atomic::AtomicU64,
    /// Whether the replica still imports (a joiner's), as of the latest tick.
    importing: AtomicBool,
}

/// How a graceful quit ended (app.md 4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaveOutcome {
    /// Every remaining member confirmed it, after `after`.
    Settled { after: Duration },
    /// No other member was connected.
    Alone,
    /// The bound passed first: these members hadn't confirmed it.
    Unconfirmed { others: Vec<MemberKey> },
    /// The bound passed before agreement ever took the `Leave` (each try refused): the others see a dropped link.
    NotSent { others: Vec<MemberKey> },
    /// (@engine-architect's ruling 2026-12-10) The quit came before this joiner's import, so the join was cancelled
    /// instead ([`crate::leave::Leaving::JoinCancelled`]); a cancel that is lost leaves the inviter's `T_join` kick.
    JoinCancelled,
}

impl SimThread {
    pub fn waker(&self) -> Waker {
        Waker(self.join.thread().clone())
    }

    /// Whether its replica still imports (a joiner's world isn't in yet), as of its latest tick (B2: Travel waits).
    pub fn importing(&self) -> bool {
        self.shared.importing.load(Ordering::Acquire)
    }

    /// (B2) Hands the loop `p`, which it takes at the start of its next pass, and waits until it has: `Err` only if it
    /// never took it within `within` (taken back, so nothing changed) or the loop ended. One taken once the bound
    /// passed is still waited for: the loop acks within its pass, and undoing a take under way would race it
    /// (@engine-architect's read).
    pub fn present(&self, p: Presentation, within: Duration) -> Result<(), String> {
        let before = self.shared.swapped.load(Ordering::Acquire);
        *self.shared.swap.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
        self.join.thread().unpark();
        let start = Instant::now();
        loop {
            if self.shared.swapped.load(Ordering::Acquire) > before {
                return Ok(());
            }
            if self.join.is_finished() {
                return Err("its simulation has ended".into());
            }
            if start.elapsed() >= within && self.shared.swap.lock().unwrap_or_else(|e| e.into_inner()).take().is_some()
            {
                return Err(format!("its simulation didn't take it within {} s", within.as_secs()));
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Stops the loop after its current tick, and returns what it counted.
    pub fn stop(self) -> thread::Result<SimStats> {
        self.stop.store(true, Ordering::Release);
        self.join.thread().unpark();
        self.join.join()
    }

    /// [`SimThread::stop`], waiting at most `within` for the thread (a session change's bound, app.md 4.1): `None` if
    /// it was left behind, to end by itself, or panicked.
    pub fn stop_within(self, within: Duration) -> Option<SimStats> {
        self.stop.store(true, Ordering::Release);
        self.join.thread().unpark();
        let until = Instant::now() + within;
        while !self.join.is_finished() {
            if Instant::now() >= until {
                return None;
            }
            thread::sleep(Duration::from_millis(5));
        }
        self.join.join().ok()
    }

    /// The graceful quit (app.md 4): asks the loop to submit this member's `Leave`, which then goes on ticking, so
    /// this member still votes E's suffix. Waits until every remaining member has confirmed E (S3's
    /// `leave_settled`), until no other member is connected, or until the quit's bound passes, then stops the loop.
    /// `say` takes the console's lines: "leaving…" first. Ctrl-C ends the process at once, which is how a second quit
    /// request ends the wait.
    pub fn leave_and_stop(self, say: &mut dyn FnMut(&str)) -> (LeaveOutcome, thread::Result<SimStats>) {
        let outcome = self.leave_wait(say, None);
        (outcome, self.stop())
    }

    /// [`SimThread::leave_and_stop`] for a session change (app.md 4.1): `cut_short` (a Cancel or a Quit during it)
    /// ends the leave's wait at once, as its bound passing would, and the thread is waited for at most `within` after.
    pub fn leave_and_stop_within(
        self,
        say: &mut dyn FnMut(&str),
        cut_short: &AtomicBool,
        within: Duration,
    ) -> (LeaveOutcome, Option<SimStats>) {
        let outcome = self.leave_wait(say, Some(cut_short));
        (outcome, self.stop_within(within))
    }

    /// The graceful quit's wait ([`SimThread::leave_and_stop`]), ended early by `cut_short` once it is set.
    fn leave_wait(&self, say: &mut dyn FnMut(&str), cut_short: Option<&AtomicBool>) -> LeaveOutcome {
        self.shared.leave.store(true, Ordering::Release);
        self.join.thread().unpark();
        say("leaving the session…");
        let started = Instant::now();
        // The bound is taken from the first tick after the request, so slower views during the wait don't stretch
        // it; until that tick, the shortest.
        let mut bound = None;
        let outcome = loop {
            let status = LeaveStatus::from_code(self.shared.status.load(Ordering::Acquire));
            match status {
                LeaveStatus::Settled => break LeaveOutcome::Settled { after: started.elapsed() },
                LeaveStatus::Alone => break LeaveOutcome::Alone,
                LeaveStatus::Cancelled => break LeaveOutcome::JoinCancelled,
                LeaveStatus::Pending | LeaveStatus::Waiting | LeaveStatus::Cancelling => {}
            }
            if bound.is_none() && self.shared.asked.load(Ordering::Acquire) {
                bound = Some(Duration::from_millis(self.shared.bound_ms.load(Ordering::Acquire)));
            }
            let cut = cut_short.is_some_and(|c| c.load(Ordering::Acquire));
            if cut || started.elapsed() >= bound.unwrap_or(crate::leave::MIN_WAIT) {
                let others = self.shared.others.lock().unwrap_or_else(|e| e.into_inner()).clone();
                // Still pending: agreement refused every try, so no `Leave` ever went out (@design-reviewer's Low 1).
                // A cancel that no refusal answered within the bound went out all the same; if it was lost, the
                // inviter's `T_join` kick ends the join.
                break if status == LeaveStatus::Cancelling {
                    LeaveOutcome::JoinCancelled
                } else if status == LeaveStatus::Pending {
                    LeaveOutcome::NotSent { others }
                } else {
                    LeaveOutcome::Unconfirmed { others }
                };
            }
            thread::sleep(Duration::from_millis(20));
        };
        match &outcome {
            LeaveOutcome::Settled { .. } | LeaveOutcome::Alone => say("left the session."),
            LeaveOutcome::JoinCancelled => say(crate::join::JOIN_WAS_CANCELLED),
            LeaveOutcome::Unconfirmed { others } => {
                let seen = self.shared.rest.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let rest = seen.unwrap_or_else(|| crate::leave::rest(others.len() + 1, 1, &[]));
                say(&crate::leave::left_unconfirmed(others, &rest))
            }
            LeaveOutcome::NotSent { others } => say(&crate::leave::leave_not_sent(others)),
        }
        outcome
    }
}

/// Starts the simulation thread on a stack of `stack` bytes (app.md 1: pe-logic's `Settings::thread_stack()`, since
/// it runs wasm guests), reading the time from `host`.
pub fn spawn(sim: Sim, host: HostClock, stack: usize) -> std::io::Result<SimThread> {
    let stop = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(Shared::default());
    shared.importing.store(sim.importing(), Ordering::Release);
    let (flag, inner) = (stop.clone(), shared.clone());
    let join =
        thread::Builder::new().name("pe-sim".into()).stack_size(stack).spawn(move || run(sim, &host, &flag, &inner))?;
    Ok(SimThread { join, stop, shared })
}

fn run(mut sim: Sim, host: &HostClock, stop: &AtomicBool, shared: &Shared) -> SimStats {
    // (B8) A domain connected in the background keeps normal priority, as the present one: its own players wait on it.
    // Only B8's measurement sets another level, through a test knob.
    #[cfg(test)]
    if !sim.present {
        crate::world::test_background_priority(true);
    }
    // When the loop's planned wait ended: a tick that ends the stall watch's `STUCK_AFTER` or more after that was
    // stuck, and its player is told how long once it resumes (crate::responding).
    let mut wait_ended: Option<Instant> = None;
    while !stop.load(Ordering::Acquire) {
        if shared.leave.load(Ordering::Acquire) {
            sim.leave();
        }
        // (B2) Travel: another presentation, taken here, before the tick, so no tick sees half of each.
        let handed = shared.swap.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(p) = handed {
            sim.take_presentation(p);
            shared.swapped.fetch_add(1, Ordering::AcqRel);
        }
        let now = host();
        let ticked = sim.tick(now).map(|(p, _)| p);
        shared.importing.store(sim.importing(), Ordering::Release);
        if let Some(gap) = crate::responding::stuck_for(wait_ended, Instant::now()) {
            sim.notices.push(crate::responding::was_stuck(gap.as_secs_f64()));
        }
        // The tick trace times the loop's own work after the tick (crate::trace); no clock read without one.
        let tick_end = sim.trace.is_some().then(|| host());
        // The graceful quit's standing for the owner's wait, and the console's lines (app.md 4).
        shared.status.store(sim.leave_status().code(), Ordering::Release);
        shared.bound_ms.store(u64::try_from(sim.leave_bound().as_millis()).unwrap_or(u64::MAX), Ordering::Release);
        if sim.leaving != Leaving::Staying {
            *shared.others.lock().unwrap_or_else(|e| e.into_inner()) = sim.other_members();
            *shared.rest.lock().unwrap_or_else(|e| e.into_inner()) = Some(sim.rest_with(true));
            shared.asked.store(true, Ordering::Release);
        }
        for line in sim.take_notices() {
            crate::out!("{line}");
        }
        // 7. Wait for the next frame or a wake. A tick that ran long leaves no wait, and the next one jumps ahead.
        let due = sim.next_due(ticked, now);
        let wait_from = host();
        if let (Some(t), Some(end)) = (&mut sim.trace, tick_end) {
            t.wait(end, wait_from, due);
        }
        let left = due.0.saturating_sub(wait_from.0);
        // A wait planned past the stall watch's threshold (before frame 0) is on purpose: not watched.
        if Duration::from_nanos(left.max(0) as u64) < stall::STUCK_AFTER {
            sim.beat().enter(stall::sim_phase::WAIT);
        } else {
            sim.beat().off();
        }
        let planned = Duration::from_nanos(left.max(0) as u64);
        // A wait planned past the threshold is on purpose, as above: nothing to tell after it.
        wait_ended = (planned < stall::STUCK_AFTER).then(|| Instant::now() + planned);
        if left > 0 {
            let start = Instant::now();
            thread::park_timeout(Duration::from_nanos(left as u64));
            sim.stats.phases.idle_ns += phases::since(start);
        }
    }
    sim.beat().off();
    if let Some(c) = sim.diverge_counters() {
        sim.stats.diverge = c.clone();
    }
    sim.stats.replay_costs = sim.replay_costs();
    if let Some(r) = sim.replaying.take() {
        let _ = r.join();
    }
    sim.stats
}

/// (S1, M2) A pair state's name in the cut log's `pair` line: `InStep`, `CatchingUp`, `Desynced` or `Unknown`.
fn pair_state_name(s: &pe_seams::PairState) -> &'static str {
    match s {
        pe_seams::PairState::Unknown => "Unknown",
        pe_seams::PairState::InStep { .. } => "InStep",
        pe_seams::PairState::CatchingUp { .. } => "CatchingUp",
        pe_seams::PairState::Desynced { .. } => "Desynced",
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// (A4; @engine-architect's M1) A history job whose root checked out, where agreement can't re-base (here: no
    /// member table to read), is cancelled at once, so it can never swap in a history agreement isn't based on; the
    /// check ends as the no-keeper desync, and nothing swaps.
    #[test]
    fn a_history_job_agreement_can_t_re_base_onto_is_cancelled() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
        let inner = crate::world::ball_pit_replica(world, &[me], me, RATE, clock.clone(), runner()).expect("a replica");
        let mut replica = counted(inner);
        let base = Frame(30);
        replica.checked_history = Some(base);
        let cancels = replica.history_cancels.clone();
        let agree = Box::new(SoloAgreement::new(LineId::origin()));
        let mut s = Sim::new(agree, Box::new(replica), clock, Arc::new(FrameSlot::new()), Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])));
        s.history_check = Some(HistoryCheck {
            donor: MemberKey([2; 32]),
            base: None,
            at: base,
            author: MemberKey([2; 32]),
            skip: Vec::new(),
            swaps: Some(0),
            failed: 0,
            mismatches: 0,
            pending: Some((base, Vec::new(), Vec::new())),
            told_absent: false,
            take: None,
            catchup: false,
        });
        s.history_rerun = Some(HostTime(0));
        s.check_history(&[], Frame(60), HostTime(1_000_000_000));
        assert_eq!(cancels.load(std::sync::atomic::Ordering::Relaxed), 1, "the job is cancelled");
        assert!(s.history_check.is_none() && s.history_rerun.is_none(), "the check ends: the no-keeper desync");
        assert_eq!(s.replica.rerun_status().history_swaps, 0, "nothing swapped");
    }

    /// (Join alignment A7; the user's C3 (b)) This machine's own fold ending its own membership: a kick, an `Admit`
    /// undone, or a closing it didn't ask for tells the player once, stops the replica (its later actions would be
    /// dropped everywhere) and hands the manager the reason. Another member's end, and this member's own leave, say
    /// nothing here.
    #[test]
    fn this_machine_s_own_removal_is_told_and_ends_its_session() {
        use crate::join::{OwnEnd, removed_here};
        let fresh = || {
            let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
            let me = crate::world::DEV_MEMBER;
            let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
            let agree = Box::new(SoloAgreement::new(LineId::origin()));
            let got = Arc::new(std::sync::Mutex::new(Vec::new()));
            let into = got.clone();
            let s = Sim::new(agree, replica, clock, Arc::new(FrameSlot::new()), Budget::new(RATE))
                .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
                .with_on_removed(Box::new(move |_, why| into.lock().unwrap().push(why)));
            (s, me, got)
        };
        let other = MemberKey([0x5a; 32]);
        let at = Frame(100);
        let (mut s, me, got) = fresh();
        s.leaving = Leaving::Left { stamp: Frame(90) };
        s.check_own_removal(&[
            AgreeEvent::Kicked { member: other, at, undone: false, reason: pe_seams::RemoveReason::Admin },
            AgreeEvent::Left { member: me, at, undone: false },
        ]);
        assert_eq!((s.removed(), got.lock().unwrap().len()), (None, 0), "another's kick, my own leave");
        for (event, why) in [
            (
                AgreeEvent::Kicked { member: me, at, undone: false, reason: pe_seams::RemoveReason::Admin },
                OwnEnd::Kicked,
            ),
            // (The split-on-proof item) A split is told as one: "Your session split: ...".
            (
                AgreeEvent::Kicked { member: me, at, undone: false, reason: pe_seams::RemoveReason::Split },
                OwnEnd::Split,
            ),
            (AgreeEvent::Joined { member: me, at, undone: true, by: other, full: false }, OwnEnd::AdmissionVoid),
            (AgreeEvent::Joined { member: me, at, undone: true, by: other, full: true }, OwnEnd::Full),
            (AgreeEvent::Left { member: me, at, undone: false }, OwnEnd::Closed),
        ] {
            let (mut s, _, got) = fresh();
            s.check_own_removal(&[event.clone(), event.clone()]);
            s.check_own_removal(std::slice::from_ref(&event));
            assert_eq!(s.removed(), Some(why), "{event:?}");
            assert!(s.importing(), "the replica stops: {event:?}");
            assert_eq!(*got.lock().unwrap(), vec![removed_here(why)], "the manager told once: {event:?}");
            assert_eq!(s.take_notices().iter().filter(|n| **n == removed_here(why)).count(), 1, "{event:?}");
        }
    }

    /// (M2 F5 D) The history check counts comparisons at or above the image's frame, where this member's pairs
    /// started again: one below it decides nothing; the donor's pairs never do; a bad image's first mismatch, made by
    /// the re-run between the base and the present, is caught (@neon-reviewer's and @fable-reviewer's findings).
    #[test]
    fn the_history_check_counts_only_comparisons_the_re_run_made() {
        use pe_seams::{PairState, PairView};
        let (me, donor, c, d) = (MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32]), MemberKey([4; 32]));
        let base = Frame(10_000);
        let pair = |b: MemberKey, state: PairState| PairView { a: me, b, state };
        let roots = [pe_seams::Hash([7; 32]), pe_seams::Hash([8; 32])];
        let old_in = pair(c, PairState::InStep { at: Frame(9_900) });
        let old_out = pair(d, PairState::Desynced { since: Frame(9_000), roots, last_in_step: None });
        assert_eq!(history_verdict(&[old_in, old_out], me, donor, base), None, "both from before the fetch");
        let donors = pair(donor, PairState::InStep { at: Frame(10_200) });
        assert_eq!(history_verdict(&[old_in, donors], me, donor, base), None, "the donor's pair never counts");
        let new_in = pair(c, PairState::InStep { at: Frame(10_000) });
        assert_eq!(history_verdict(&[new_in, old_out], me, donor, base), Some(true));
        let new_out = pair(d, PairState::Desynced { since: Frame(10_120), roots, last_in_step: Some(Frame(9_000)) });
        assert_eq!(history_verdict(&[old_in, new_out], me, donor, base), Some(false));
        let others = PairView { a: c, b: d, state: PairState::InStep { at: Frame(10_500) } };
        assert_eq!(history_verdict(&[others], me, donor, base), None, "not this member's pair");
        // The re-run signs its oldest due frames first: a bad image's first mismatch is just above the base, well
        // below the present (say 12_000) when it re-based, and stays its `since` while the pair stays out of sync.
        let first_out = pair(d, PairState::Desynced { since: Frame(10_120), roots, last_in_step: None });
        assert_eq!(history_verdict(&[first_out], me, donor, base), Some(false), "below the present, above the base");
    }
    use crate::clock::{self, LocalClock};
    use crate::standin::{EmptyReplica, SoloAgreement};
    use pe_replica::mock::MockWorld;
    use pe_replica::{ReplicaConfig, ReplicaImpl};
    use pe_seams::{DomainId, LineId, LinkStats, Received};

    pub(crate) const RATE: SimRate = SimRate::DEFAULT;
    /// [`DROP_GRACE`] in frames at [`RATE`] (60 Hz), plus one: long enough for a dropped member unheard on every path to
    /// be said to have dropped.
    const GRACE_FRAMES: u64 = 61;

    type MakeSim = fn(Arc<dyn FrameClock>, Budget) -> (Sim, Arc<FrameSlot>);

    fn sim(clock: Arc<dyn FrameClock>, budget: Budget) -> (Sim, Arc<FrameSlot>) {
        let replica = EmptyReplica::new(clock.clone(), Frame(0));
        with_replica(Box::new(replica), clock, budget)
    }

    /// pe-replica's `ReplicaImpl` over its small world model, until pe-world implements `WorldModel`. The replica
    /// takes the frame clock, so the view's `sim_time` is on the shared time base (S5), as the renderer reads it.
    fn real(clock: Arc<dyn FrameClock>, budget: Budget) -> (Sim, Arc<FrameSlot>) {
        let config = ReplicaConfig::new(RATE, Duration::from_millis(133), clock.clone());
        let replica = ReplicaImpl::new(MockWorld::new(DomainId(0), RATE), config).expect("a replica");
        with_replica(Box::new(replica), clock, budget)
    }

    /// pe-logic's runner, as the binary hands it to each replica it builds.
    pub(crate) fn runner() -> Box<dyn pe_replica::ScriptRunner> {
        let (settings, run) = crate::net::runner_settings();
        Box::new(pe_replica::logic::LogicRunner::new(settings, run).expect("a runner"))
    }

    /// pe-replica's replica over a new, empty pe-world world, as the binary opens it.
    fn on_pe_world(clock: Arc<dyn FrameClock>, budget: Budget) -> (Sim, Arc<FrameSlot>) {
        let replica = crate::world::open_new(0, RATE, clock.clone(), runner()).expect("a replica");
        with_replica(replica, clock, budget)
    }

    fn in_the_ball_pit(clock: Arc<dyn FrameClock>, budget: Budget) -> (Sim, Arc<FrameSlot>) {
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
        with_replica(replica, clock, budget)
    }

    /// M1's ball pit opens with this machine's member admitted: the first view draws every ball as a sphere, and the
    /// member's two hands marked as the local player's (`OWN_HAND`), so VR draws them where the headset tracks them.
    #[test]
    fn the_ball_pit_opens_with_its_balls_and_my_hands() {
        use pe_seams::{Hand, Shape, ViewFlags};
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (mut s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        s.tick(clock.host_time_of(Frame(1))).expect("ticked");
        let v = slot.newest().expect("published");
        let ball = Some(Shape::Sphere { radius: pe_world::preset::BALL_R as f32 });
        assert_eq!(v.objects.iter().filter(|o| o.shape == ball).count(), pe_world::preset::BALLS);
        let me = crate::world::DEV_MEMBER;
        let hands: Vec<_> =
            v.objects.iter().filter(|o| o.flags.contains(ViewFlags::OWN_HAND)).map(|o| o.hand_of).collect();
        assert_eq!(hands.len(), 2, "{hands:?}");
        assert!(hands.contains(&Some((me, Hand::Left))) && hands.contains(&Some((me, Hand::Right))), "{hands:?}");
    }

    /// The group tint's groups (pe_render::groups): while on, each published view's frame has a reading taken at that
    /// frame, and every ball the view draws is in a group; while off, nothing is read.
    #[test]
    fn the_group_tint_reads_the_groups_at_each_published_view_s_frame_while_on() {
        use pe_seams::Shape;
        static ON: AtomicBool = AtomicBool::new(false);
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (mut s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let groups = Arc::new(pe_render::groups::GroupSlot::default());
        s.groups = Some((groups.clone(), &ON));
        s.tick(clock.host_time_of(Frame(1))).expect("ticked");
        let v = slot.newest().expect("published");
        assert!(groups.at(v.frame).is_none(), "off: nothing read");
        ON.store(true, Ordering::Relaxed);
        let ball = Some(Shape::Sphere { radius: pe_world::preset::BALL_R as f32 });
        let mut checked = 0;
        for f in 2..40 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
            let v = slot.newest().expect("published");
            let g = groups.at(v.frame).expect("a reading at the view's own frame");
            assert_eq!(g.frame, v.frame);
            let grouped: std::collections::BTreeSet<_> = g.groups.iter().flat_map(|g| g.members.iter()).collect();
            let balls: Vec<_> = v.objects.iter().filter(|o| o.shape == ball).map(|o| o.id).collect();
            assert_eq!(balls.len(), pe_world::preset::BALLS);
            assert!(balls.iter().all(|b| grouped.contains(b)), "every ball in a group at frame {:?}", v.frame);
            checked += 1;
        }
        assert!(checked > 30);
    }

    /// Both of the local player's hands, tracked and open, at fixed rig-frame poses either side of `centre`.
    pub(crate) struct StillHands(pub(crate) [f32; 3]);

    impl pe_seams::HandFeed for StillHands {
        fn hand_at(&self, hand: pe_seams::Hand, at: HostTime) -> Option<pe_seams::HandInput> {
            let x = if hand == pe_seams::Hand::Left { -0.2 } else { 0.2 };
            Some(pe_seams::HandInput {
                hand,
                source: pe_seams::HandSource::Tracked,
                sampled_at: at,
                tracked: true,
                pose: pe_seams::RigPose {
                    position: [self.0[0] + x, self.0[1], self.0[2]],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                },
                linear_velocity: None,
                angular_velocity: None,
                grip: 0.0,
                closed: false,
                discontinuity: 0,
                fingers: None,
            })
        }
    }

    /// Step 2 (app.md 3; xr.md 5.2): with the local player's hands fed, each tick submits one input entry per tracked
    /// hand on this member's chain, and the hand objects move to the fed poses in the world, through the rig (at the
    /// origin for now), which is where a second machine sees them.
    #[test]
    fn the_local_players_hands_move_to_their_fed_poses() {
        use pe_seams::{Hand, Offset, Pos};
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let (s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let mut s = s.with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])));
        for f in 1..=4 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        assert_eq!((s.stats().inputs, s.stats().inputs_refused), (6, 0), "two a tick once the first view is out");
        let v = slot.newest().expect("published");
        for (side, x) in [(Hand::Left, -0.2), (Hand::Right, 0.2)] {
            let o = v.objects.iter().find(|o| o.hand_of == Some((me, side))).expect("the hand");
            let want = Pos::ORIGIN.checked_add(Offset([x, 1.0, -0.4])).expect("in range");
            let d = (o.pos - want).0;
            assert!(d.iter().all(|c| c.abs() < 1e-4), "{side:?} is {d:?} off");
        }
    }

    /// (A4; the user's C5 (b), @engine-architect's ruling) A history fetch runs beside the live world: while one is
    /// under way (its check open, its take of the history image driven), the hand gate stays open and this member's
    /// hands go out every tick, two entries a frame, as without one. Only a join's first import and a resync freeze
    /// the rig.
    #[test]
    fn this_member_s_hands_go_out_every_tick_of_a_history_fetch() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let (s, _slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let mut s = s.with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])));
        s.tick(clock.host_time_of(Frame(1))).expect("ticked");
        let now = clock.host_time_of(Frame(1));
        s.image_join = Some(ImageJoin { inviter: None, admit: None, started: now, step_at: now, joiner: None });
        s.history_check = Some(HistoryCheck {
            donor: MemberKey([2; 32]),
            base: None,
            at: Frame(0),
            author: MemberKey([3; 32]),
            skip: vec![],
            swaps: Some(0),
            failed: 0,
            mismatches: 0,
            pending: None,
            told_absent: false,
            take: None,
            catchup: false,
        });
        assert!(!s.importing(), "a history fetch holds nothing");
        let before = s.stats().inputs;
        for f in 2..=11 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        assert!(s.history_check.is_some(), "the fetch is still under way");
        assert_eq!((s.stats().inputs - before, s.stats().inputs_refused), (20, 0), "two hand entries a frame");
    }

    /// A wake ticks again within a frame (step 7): that tick takes in messages and re-simulates, but submits no second
    /// set of hand inputs for the frame, or every wake would add a frame's inputs against the rate budget.
    #[test]
    fn a_second_tick_in_one_frame_submits_no_second_input() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, _slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let mut s = s.with_local(crate::world::DEV_MEMBER, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])));
        let half = Duration::from_nanos(1_000_000_000 / u64::from(RATE.hz()) / 2);
        let f2 = clock.host_time_of(Frame(2));
        for at in [clock.host_time_of(Frame(1)), f2, f2.plus(half), clock.host_time_of(Frame(3))] {
            s.tick(at).expect("ticked");
        }
        assert_eq!(s.stats().ticks, 4);
        assert_eq!(s.stats().inputs, 4, "two at frame 2 and two at frame 3, none from the second tick at frame 2");
    }

    /// An edit through pe-api's queue (app.md 3.1): step 2 submits it first in its frame and settles its ticket, the
    /// world steps it, the change log records it, and `ApiWorld` shows the new object and answers `edit()` for it.
    #[test]
    fn an_edit_from_pe_api_s_queue_is_submitted_stepped_and_recorded() {
        use crate::api::{ApiWorld, Facts, Ports};
        use pe_api::api::WorldSource;
        use pe_api::queue::Submission;
        use pe_seams::world_api::Wait;
        use pe_world::edit::{Actor, Op, Target, Transaction};
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
        let genesis = crate::api::snapshot_of(&*replica).expect("a pe-world replica");
        let objects = genesis.all().len();
        let facts = Facts { world_name: "Pit".into(), line: LineId::origin(), rate: RATE, me: Some(me) };
        let ports = Ports::new(genesis, facts, || {});
        let (s, _slot) = with_replica(replica, clock.clone(), Budget::new(RATE));
        let mut s = s.with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4]))).with_api(ports.clone());
        let world = ApiWorld(ports.shared.clone());
        s.tick(clock.host_time_of(Frame(1))).expect("ticked");
        let draft = world.draft_for(me.into());
        let create = Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] };
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![create],
            blobs: vec![],
        };
        let ticket = ports.queue.submit(Submission { tx: tx.clone(), base: 1 }).expect("room in the queue");
        s.tick(clock.host_time_of(Frame(2))).expect("ticked");
        let Some(Receipt::Submitted { change, frame, seq, .. }) = ports.queue.receipt(ticket, Instant::now()) else {
            panic!("not submitted");
        };
        assert_eq!((frame, seq), (2, draft.seq), "stamped at its frame, and first in it: the seq the draft named");
        for f in 3..=5 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        let fate = ports.log.wait(change, Wait::Local, Instant::now()).expect("stepped here");
        assert_eq!(fate.frame, Some(2));
        assert!(matches!(fate.outcome, Some(pe_seams::Outcome::Applied { .. })), "{fate:?}");
        assert_eq!(world.latest().all().len(), objects + 1, "the new object is in the newest snapshot");
        assert_eq!(world.edit(change.into()).as_deref(), Some(&tx), "and its transaction in the index");
        assert_eq!((s.stats().edits, s.stats().edits_refused), (1, 0));
    }

    /// A code commit through pe-api's queue (api.md 7.1), made with stamp-ahead's `lead` (none: at the present):
    /// pe-api leaves `activate_at` at 0, and step 2 sets it to the frame it stamps the entry at, so pe-world takes the
    /// commit rather than refusing it `Invalid` (world-model.md 7.9). Returns the receipt's frame and the indexed
    /// transaction's `activate_at`.
    fn code_commit_through_the_queue(lead: Option<u64>) -> (u64, Option<u64>) {
        use crate::api::{ApiWorld, Facts, Ports};
        use crate::stamp::{LeadConfig, StampLead};
        use pe_api::api::WorldSource;
        use pe_api::queue::Submission;
        use pe_seams::Hash;
        use pe_seams::world_api::Wait;
        use pe_world::edit::{Actor, AssetTarget, Op, Transaction};
        use pe_world::script::{pack_source, tag_desc};
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
        let genesis = crate::api::snapshot_of(&*replica).expect("a pe-world replica");
        let facts = Facts { world_name: "Pit".into(), line: LineId::origin(), rate: RATE, me: Some(me) };
        let ports = Ports::new(genesis, facts, || {});
        let (s, _slot) = with_replica(replica, clock.clone(), Budget::new(RATE));
        let s = s.with_stamp_lead(lead.map(|n| StampLead::fixed(LeadConfig::m1(RATE), n)));
        let mut s = s.with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4]))).with_api(ports.clone());
        let world = ApiWorld(ports.shared.clone());
        s.tick(clock.host_time_of(Frame(1))).expect("ticked");
        let archive: bytes::Bytes = pack_source(&[("src/lib.rs", b"// a script\n".as_slice())]).expect("one").into();
        let v = Hash(pe_world::BlobRef::of(&archive).hash);
        let ops = vec![
            Op::Register { components: vec![tag_desc(&v)], modes: vec![] },
            Op::commit_script(AssetTarget::New(0), None, archive, Hash([1; 32]), Hash([2; 32]), Hash([3; 32]), 0),
        ];
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let ticket = ports.queue.submit(Submission { tx, base: 1 }).expect("room in the queue");
        s.tick(clock.host_time_of(Frame(2))).expect("ticked");
        let Some(Receipt::Submitted { change, frame, .. }) = ports.queue.receipt(ticket, Instant::now()) else {
            panic!("not submitted");
        };
        for f in 3..=frame + 2 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        let fate = ports.log.wait(change, Wait::Local, Instant::now()).expect("stepped here");
        assert_eq!(fate.frame, Some(frame), "stepped at its stamp");
        assert!(matches!(fate.outcome, Some(pe_seams::Outcome::Applied { .. })), "taken, not refused: {fate:?}");
        let indexed = world.edit(change.into()).expect("in the index");
        let activate_at = indexed.ops.iter().find_map(|op| match op {
            Op::CommitScript { activate_at, .. } => Some(*activate_at),
            _ => None,
        });
        (frame, activate_at)
    }

    /// A hook that stands for an inviter (app.md 4): it holds script commits back while `hold` is set, and records
    /// what the `Admit`'s check would see each tick, writing no `Admit`.
    struct ScriptWindow {
        hold: Arc<std::sync::atomic::AtomicBool>,
        seen: Arc<std::sync::Mutex<Vec<bool>>>,
    }

    impl NetHook for ScriptWindow {
        fn on_event(&mut self, _: &NetEvent, _: &mut dyn Agreement, _: &dyn WorldFacts) {}
        fn take_entry(&mut self, world: &dyn WorldFacts, _: &dyn Agreement, _: HostTime) -> Option<Vec<u8>> {
            self.seen.lock().expect("seen").push(world.holds_scripts());
            None
        }
        fn holds_script_commits(&self) -> bool {
            self.hold.load(Ordering::SeqCst)
        }
    }

    /// A pit with pe-api's ports and a [`ScriptWindow`] hook, stamping ahead by `lead`; and a script commit's tx.
    fn script_window(
        lead: Option<u64>,
    ) -> (Sim, crate::api::Ports, Arc<dyn FrameClock>, ScriptWindow, pe_world::edit::Transaction) {
        use crate::api::{Facts, Ports};
        use crate::stamp::{LeadConfig, StampLead};
        use pe_seams::Hash;
        use pe_world::edit::{Actor, AssetTarget, Op, Transaction};
        use pe_world::script::{pack_source, tag_desc};
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
        let genesis = crate::api::snapshot_of(&*replica).expect("a pe-world replica");
        let facts = Facts { world_name: "Pit".into(), line: LineId::origin(), rate: RATE, me: Some(me) };
        let ports = Ports::new(genesis, facts, || {});
        let (s, _slot) = with_replica(replica, clock.clone(), Budget::new(RATE));
        let s = s.with_stamp_lead(lead.map(|n| StampLead::fixed(LeadConfig::m1(RATE), n)));
        let hook = ScriptWindow { hold: Default::default(), seen: Default::default() };
        let mine = ScriptWindow { hold: hook.hold.clone(), seen: hook.seen.clone() };
        let s = s
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
            .with_api(ports.clone())
            .with_transport(Box::new(Port::new(me, Hub::default())), Some(Box::new(hook)));
        let archive: bytes::Bytes = pack_source(&[(
            "src/lib.rs",
            b"// a script
"
            .as_slice(),
        )])
        .expect("one")
        .into();
        let v = Hash(pe_world::BlobRef::of(&archive).hash);
        let ops = vec![
            Op::Register { components: vec![tag_desc(&v)], modes: vec![] },
            Op::commit_script(AssetTarget::New(0), None, archive, Hash([1; 32]), Hash([2; 32]), Hash([3; 32]), 0),
        ];
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        (s, ports, clock, mine, tx)
    }

    /// app.md 4, path 1 of @engine-architect's M1 on 1.6: a script commit pe-api queued before the joiner's ready
    /// reaches step 2's drain in the ready tick. The drain holds it back as `Unavailable`, sending nothing, while other
    /// edits go ahead; pe-api's flag is set in the same tick; once the window closes the commit is submitted.
    #[test]
    fn a_script_commit_drained_while_a_join_holds_commits_is_held_back() {
        use crate::api::ApiWorld;
        use pe_api::api::WorldSource;
        use pe_api::queue::Submission;
        use pe_world::edit::{Op, Target};
        let (mut s, ports, clock, w, tx) = script_window(None);
        let world = ApiWorld(ports.shared.clone());
        s.tick(clock.host_time_of(Frame(1))).expect("ticked");
        assert!(!world.session().joining);
        let commit = ports.queue.submit(Submission { tx: tx.clone(), base: 1 }).expect("room");
        w.hold.store(true, Ordering::SeqCst);
        s.tick(clock.host_time_of(Frame(2))).expect("ticked");
        assert!(world.session().joining, "set in the tick the window opened");
        assert_eq!(
            ports.queue.receipt(commit, Instant::now()),
            Some(Receipt::Unavailable(pe_api::api::JOINING.into()))
        );
        assert_eq!(s.stats().edits, 0, "nothing sent");
        let mut create = tx.clone();
        create.ops = vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }];
        let other = ports.queue.submit(Submission { tx: create, base: 2 }).expect("room");
        s.tick(clock.host_time_of(Frame(3))).expect("ticked");
        assert!(
            matches!(ports.queue.receipt(other, Instant::now()), Some(Receipt::Submitted { .. })),
            "only scripts wait"
        );
        w.hold.store(false, Ordering::SeqCst);
        let again = ports.queue.submit(Submission { tx, base: 3 }).expect("room");
        s.tick(clock.host_time_of(Frame(4))).expect("ticked");
        assert!(!world.session().joining);
        assert!(matches!(ports.queue.receipt(again, Instant::now()), Some(Receipt::Submitted { .. })));
    }

    /// app.md 4, path 2 of the same M1: a script commit drained before the joiner's ready, stamped ahead by a lead and
    /// not yet stepped, is counted by the `Admit`'s check that the world holds no scripts, which then refuses the join.
    #[test]
    fn the_admit_s_check_counts_a_script_commit_stamped_ahead_and_not_yet_stepped() {
        use pe_api::queue::Submission;
        let (mut s, ports, clock, w, tx) = script_window(Some(5));
        s.tick(clock.host_time_of(Frame(1))).expect("ticked");
        let commit = ports.queue.submit(Submission { tx, base: 1 }).expect("room");
        s.tick(clock.host_time_of(Frame(2))).expect("ticked");
        let Some(Receipt::Submitted { frame, .. }) = ports.queue.receipt(commit, Instant::now()) else {
            panic!("not submitted");
        };
        assert_eq!(frame, 7, "stamped ahead of the present");
        s.tick(clock.host_time_of(Frame(3))).expect("ticked");
        let seen = w.seen.lock().expect("seen").clone();
        assert_eq!(seen.first(), Some(&false), "an empty world at first: {seen:?}");
        assert_eq!(seen.last(), Some(&true), "stamped at 7, unstepped at 3, and counted: {seen:?}");
    }

    /// At the present, the commit's `activate_at` is the frame the receipt names.
    #[test]
    fn a_code_commit_from_pe_api_s_queue_carries_its_own_stamp_as_activate_at() {
        let (frame, activate_at) = code_commit_through_the_queue(None);
        assert_eq!((frame, activate_at), (2, Some(2)), "the frame step 2 stamped the entry at");
    }

    /// Stamped ahead by a lead of 5 frames, the commit's `activate_at` is its stamp, not the present it was made at.
    #[test]
    fn a_code_commit_stamped_ahead_carries_its_stamp_as_activate_at() {
        let (frame, activate_at) = code_commit_through_the_queue(Some(5));
        assert_eq!((frame, activate_at), (7, Some(7)), "the present 2 plus the lead");
    }

    /// A machine with no member has no edit port: no ports, and `with_api` refuses to attach any (@design-reviewer's
    /// Low on slice 1), so no queued edit can wait unanswered.
    #[test]
    #[should_panic(expected = "with_local first")]
    fn a_machine_with_no_member_has_no_edit_port() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, _slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        assert!(s.ports("Pit", || {}).is_none(), "no ports without a local player");
        let local = s.with_local(crate::world::DEV_MEMBER, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])));
        let ports = local.ports("Pit", || {}).expect("ports with one");
        let (bare, _slot) = in_the_ball_pit(clock, Budget::new(RATE));
        let _ = bare.with_api(ports);
    }

    /// (M2 F6) A desync pe-agree's pair states report opens pe-diverge's episode, and the health this machine reports,
    /// in the published view and to pe-api, follows @coordinator-opus's ruling (a): `Repairing` only while a rung runs.
    /// Here the replica keeps no history to recheck (step 1, due on the tick that sees the desync, finds no kept
    /// state), the members are one against one, and the self-test passes, so the desync stands with nothing running:
    /// the health is `Agreed` again and settled reads go on, while pe-diverge stands it for a player's choice. The
    /// episode ends once the pair compares in step at a later frame, not when it only starts again.
    #[test]
    fn a_desync_with_the_self_check_passing_stands_with_the_health_agreed() {
        use pe_seams::{Hash, Health, PairState, PairView};
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let agree = SoloAgreement::new(LineId::origin());
        let script = agree.script.clone();
        let replica = EmptyReplica::new(clock.clone(), Frame(0));
        let slot = Arc::new(FrameSlot::new());
        let me = crate::world::DEV_MEMBER;
        let other = MemberKey([0xee; 32]);
        let mut s = Sim::new(Box::new(agree), Box::new(replica), clock.clone(), slot.clone(), Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
            .with_diverge(pe_diverge::Config::default(), None)
            .expect("pe-diverge");
        let (a, b) = (me.min(other), me.max(other));
        script.lock().unwrap().present = vec![a, b];
        let mut f = 0;
        let mut tick = |s: &mut Sim| {
            f += 1;
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
            // One value for both readers: the view the display takes, and what `health` (and pe-api) report.
            assert_eq!(slot.newest().expect("published").health, s.health());
            s.health()
        };
        for _ in 0..4 {
            assert_eq!(tick(&mut s), Health::Agreed);
        }
        let desynced = PairState::Desynced {
            since: Frame(120),
            roots: [Hash([1; 32]), Hash([2; 32])],
            last_in_step: Some(Frame(0)),
        };
        script.lock().unwrap().pairs = vec![PairView { a, b, state: desynced }];
        // The tick that sees it: step 1 is due, a rung starting.
        assert_eq!(tick(&mut s), Health::Repairing { since: Frame(120) });
        for _ in 0..4 {
            assert_eq!(tick(&mut s), Health::Agreed, "nothing runs, so the health is the replica's");
        }
        let d = s.diverge.as_ref().expect("pe-diverge");
        assert_eq!(d.d.standing(), Some(&pe_diverge::Standing::Choice), "it stands for a player's choice");
        assert_eq!((s.stats().self_tests, s.stats().self_tests_failed), (1, 0));
        assert_eq!((s.stats().desync_episodes, s.stats().desync_episodes_ended), (1, 0));
        // Only starting again (a re-base) keeps the episode; in step at a later frame ends it.
        script.lock().unwrap().pairs = vec![PairView { a, b, state: PairState::Unknown }];
        tick(&mut s);
        assert_eq!((s.stats().desync_episodes, s.stats().desync_episodes_ended), (1, 0));
        script.lock().unwrap().pairs = vec![PairView { a, b, state: PairState::InStep { at: Frame(240) } }];
        assert_eq!(tick(&mut s), Health::Agreed);
        assert_eq!((s.stats().desync_episodes, s.stats().desync_episodes_ended), (1, 1));
    }

    /// A standing one-against-one desync reaches the dash (crate::desync_choice): the notice says why it stands, the
    /// People row offers Take their world, and the player's held take starts here, moving only this machine's world.
    #[test]
    fn a_standing_desync_is_told_and_a_held_take_starts_it() {
        use pe_seams::{Hash, PairState, PairView};
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let agree = SoloAgreement::new(LineId::origin());
        let script = agree.script.clone();
        let replica = EmptyReplica::new(clock.clone(), Frame(0));
        let slot = Arc::new(FrameSlot::new());
        let me = crate::world::DEV_MEMBER;
        let other = MemberKey([0xee; 32]);
        let choice = crate::desync_choice::DesyncChoice::default();
        let mut s = Sim::new(Box::new(agree), Box::new(replica), clock.clone(), slot, Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
            .with_diverge(pe_diverge::Config::default(), None)
            .expect("pe-diverge")
            .with_desync_choice(choice.clone());
        let (a, b) = (me.min(other), me.max(other));
        script.lock().unwrap().present = vec![a, b];
        let mut f = 0;
        let mut tick = |s: &mut Sim| {
            f += 1;
            let now = clock.host_time_of(Frame(f));
            s.tick(now).expect("ticked");
            now
        };
        for _ in 0..4 {
            tick(&mut s);
        }
        let desynced = PairState::Desynced {
            since: Frame(120),
            roots: [Hash([1; 32]), Hash([2; 32])],
            last_in_step: Some(Frame(0)),
        };
        script.lock().unwrap().pairs = vec![PairView { a, b, state: desynced }];
        let mut now = HostTime(0);
        for _ in 0..6 {
            now = tick(&mut s);
        }
        assert_eq!(s.desync_seen().standing, Some(pe_diverge::Standing::Choice));
        s.take_notices();
        s.watch_desync_choice(now, true);
        let told = s.take_notices();
        assert!(told.iter().any(|l| l.contains("neither machine found a fault in itself")), "{told:?}");
        let view = choice.view();
        assert!(view.alert);
        assert_eq!(
            view.rows,
            vec![crate::desync_choice::Row { who: other, detail: "Worlds split".into(), take: true }]
        );
        // The player held Take their world: the take starts, and the row says so.
        choice.press(other);
        s.watch_desync_choice(now, true);
        assert!(s.desync_seen().taking, "the take runs");
        assert_eq!(choice.view().rows[0].detail, "Taking their world…");
        assert!(!choice.view().rows[0].take);
        // A press pe-diverge turns down (the episode moved on: here the take already runs) is answered, not dropped.
        s.take_notices();
        choice.press(other);
        s.watch_desync_choice(now, false);
        assert_eq!(s.take_notices(), vec!["Nothing to take now: the worlds' state changed.".to_string()]);
    }

    /// A health-only republish is a publication with nothing new: the last publication's records and corrections
    /// aren't carried twice (@engine-architect's and @design-reviewer's Lows on 785ab327).
    #[test]
    fn a_health_only_republish_carries_nothing_new() {
        use pe_seams::ViewFlags;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (mut s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        s.tick(clock.host_time_of(Frame(1))).expect("ticked");
        let mut v = (*slot.newest().expect("published")).clone();
        for o in &mut v.objects {
            o.flags = o.flags.with(ViewFlags::CORRECTED);
        }
        let h = Health::Repairing { since: Frame(1) };
        let out = health_only(&v, h);
        assert_eq!(out.health, h);
        assert!(out.changes.is_empty() && out.effects.is_empty() && out.retracted.is_empty());
        assert!(out.activations.is_empty() && out.activations_retracted.is_empty());
        assert_eq!(
            out.counters,
            pe_seams::ViewCounters::default(),
            "the last publication's counters aren't counted twice"
        );
        assert!(out.objects.iter().all(|o| !o.flags.contains(ViewFlags::CORRECTED)), "CORRECTED cleared");
        let own = |w: &FrameView| w.objects.iter().filter(|o| o.flags.contains(ViewFlags::OWN_HAND)).count();
        assert_eq!(own(&out), 2, "the other flags kept");
        assert_eq!((out.frame, out.objects.len(), out.final_frame), (v.frame, v.objects.len(), v.final_frame));
    }

    /// While agreement reports this member backlogged (S3 v1.5), step 2 neither holds nor thins its hands (F3 S1; v0.1.3
    /// P2-2, the coordinator's ruling after @fable-reviewer): both hands' entries go every frame. Red before P2-2: thinned
    /// to [`HAND_FLOOR_HZ`], one frame's in `rate / 30`.
    #[test]
    fn hand_inputs_go_every_frame_while_agreement_reports_a_backlog() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
        let agree = SoloAgreement::new(LineId::origin());
        let backlog = agree.backlog.clone();
        let slot = Arc::new(FrameSlot::new());
        let mut s = Sim::new(Box::new(agree), replica, clock.clone(), slot, Budget::new(RATE)).with_local(
            me,
            [7; 32],
            Arc::new(StillHands([0.0, 1.0, -0.4])),
        );
        s.tick(clock.host_time_of(Frame(1))).expect("ticked");
        let before = s.stats().inputs;
        backlog.store(true, Ordering::Relaxed);
        let frames = 4 * (u64::from(RATE.hz()) / HAND_FLOOR_HZ).max(1);
        for f in 2..2 + frames {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        let inputs = s.stats().inputs - before;
        assert_eq!(s.stats().hands_paced, 0, "never held");
        assert_eq!(s.stats().hands_floor_thinned, 0, "never thinned");
        assert_eq!(inputs, 2 * frames, "both hands every frame while backlogged: {inputs} over {frames} frames");
    }

    /// Locomotion L4b: with a move feed, step 2 reads the player's locomotion once a frame at the very host time it
    /// reads the hands at, keeps the newest sample with the frame's stamp, and counts the frames the feed had none.
    #[test]
    fn the_move_feed_is_read_once_a_frame_at_the_hands_moment() {
        use std::sync::Mutex;
        struct Asked(Mutex<Vec<HostTime>>, StillHands);
        impl pe_seams::HandFeed for Asked {
            fn hand_at(&self, hand: pe_seams::Hand, at: HostTime) -> Option<pe_seams::HandInput> {
                if hand == pe_seams::Hand::Left {
                    self.0.lock().unwrap().push(at);
                }
                self.1.hand_at(hand, at)
            }
        }
        // A stick pushed forward, the heading turning a little each sample; none from the sixth ask on.
        struct Moves(Mutex<Vec<HostTime>>);
        impl pe_seams::MoveFeed for Moves {
            fn move_at(&self, at: HostTime) -> Option<MoveInput> {
                let mut asked = self.0.lock().unwrap();
                asked.push(at);
                let n = asked.len() as u32;
                (n <= 5).then_some(MoveInput {
                    sampled_at: at,
                    stick: [0.0, 1.0],
                    stick_yaw: 0.0,
                    heading: n * 1000,
                    jumps: 0,
                    head: pe_seams::RigPose { position: [0.0, 1.6, 0.0], orientation: [0.0, 0.0, 0.0, 1.0] },
                    tracked: true,
                })
            }
        }
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
        let slot = Arc::new(FrameSlot::new());
        let hands = Arc::new(Asked(Mutex::new(Vec::new()), StillHands([0.0, 1.0, -0.4])));
        let moves = Arc::new(Moves(Mutex::new(Vec::new())));
        let agree = Box::new(SoloAgreement::new(LineId::origin()));
        let mut s = Sim::new(agree, replica, clock.clone(), slot, Budget::new(RATE))
            .with_local(me, [7; 32], hands.clone())
            .with_moves(moves.clone());
        assert_eq!(s.last_move(), None);
        for f in 1..=8 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        let (h, m) = (hands.0.lock().unwrap().clone(), moves.0.lock().unwrap().clone());
        assert!(!m.is_empty(), "the feed was read");
        // Step 2 reads the hands twice a frame (the speed test and the entries), both at the stamped frame's end
        // while the lead holds; the move feed is read with the entries, once a frame.
        assert!(m.iter().all(|t| h.contains(t)), "at a moment the hands were read: {m:?} vs {h:?}");
        assert!(m.windows(2).all(|w| w[0] < w[1]), "once a frame: {m:?}");
        assert!(m.len() <= 8, "at most one a tick: {m:?}");
        assert_eq!((s.stats().moves_sampled, s.stats().moves_absent), (5, m.len() as u64 - 5));
        let (stamp, last) = s.last_move().expect("a sample");
        assert_eq!((last.heading, last.sampled_at), (5000, m[4]), "the newest the feed gave");
        assert!(stamp.0 >= 1 && stamp.0 <= 8, "keyed by its frame's stamp: {stamp:?}");
    }

    /// Locomotion L3 on the plane, a member alone: with a body and a move feed, each frame sends one `Move` beside the
    /// hands, stamped with them, and the hands go in the body's frame from the same sample. The body walks where the
    /// stick points turned by the heading, the view's rig follows the body with the tracked head over the feet, and
    /// each own hand is at its body-frame place (the rig-frame pose less the head's offset over the floor, turned).
    #[test]
    fn a_body_s_move_goes_with_its_hands_and_walks_it() {
        struct Walk;
        impl pe_seams::MoveFeed for Walk {
            fn move_at(&self, at: HostTime) -> Option<MoveInput> {
                Some(MoveInput {
                    sampled_at: at,
                    stick: [0.0, 1.0],
                    stick_yaw: 0.0,
                    heading: 1 << 30, // a quarter turn left: forward is -X
                    jumps: 3,
                    head: pe_seams::RigPose { position: [0.2, 1.6, -0.1], orientation: [0.0, 0.0, 0.0, 1.0] },
                    tracked: true,
                })
            }
        }
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let mut world =
            pe_world::preset::plane_on(pe_world::preset::m1_line(), 7, pe_world::BlobStore::default(), Pos::ORIGIN);
        let spawn = world.join_spawn();
        let all = pe_world::perm::ADMIN | pe_world::perm::EDIT | pe_world::perm::AGENT;
        world.admit(pe_world::preset::m1_line(), me, all, Frame(0), spawn).expect("admitted");
        let body = world.body_of(me).expect("the plane gives me a body");
        let mut config = crate::genesis::replica_config(&crate::genesis::settings(), RATE, clock.clone());
        config.local = Some(me);
        let pw = crate::fault::FaultWorld::new(pe_replica::PeWorld::new(world, pe_seams::DomainId(0)), None);
        let replica = pe_replica::ReplicaImpl::new(pw, config).expect("a replica").with_runner(runner());
        let slot = Arc::new(FrameSlot::new());
        let hands = Arc::new(StillHands([0.0, 1.2, -0.4]));
        let agree = Box::new(SoloAgreement::new(LineId::origin()));
        let mut s = Sim::new(agree, Box::new(replica), clock.clone(), slot.clone(), Budget::new(RATE))
            .with_local(me, [7; 32], hands)
            .with_moves(Arc::new(Walk));
        for f in 1..=90 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        let st = s.stats().clone();
        assert!(st.moves_sent >= 80 && st.moves_refused == 0, "a Move a frame: {st:?}");
        assert!(st.inputs >= 2 * 80 && st.inputs_refused == 0, "and the two hands beside it: {st:?}");
        let v = slot.newest().expect("a view");
        let w = s.world().expect("the world");
        let feet = w.world_transform(body).expect("placed").pos;
        let walked = (feet - spawn).0;
        assert!(walked[0] < -2.0 && walked[2].abs() < 0.05, "toward -X after the quarter turn: {walked:?}");
        // The rig: the head's rig-frame pose lands over the feet.
        let head = [0.2f64, 1.6, -0.1];
        let turned = |p: [f64; 3]| pe_seams::Offset(pe_replica::players::turned(1 << 30, p));
        let at = |p: [f64; 3]| v.local_rig.pos.checked_add(turned(p)).unwrap();
        let over = (at(head) - feet).0;
        assert!(over[0].abs() < 1e-4 && over[2].abs() < 1e-4 && (over[1] - 1.6).abs() < 1e-4, "{over:?}");
        // Each own hand is at its body-frame place: tracked at (+-0.2, 1.2, -0.4) in the rig frame.
        for o in v.objects.iter().filter(|o| o.hand_of.is_some_and(|h| h.0 == me)) {
            let x = if o.hand_of.unwrap().1 == pe_seams::Hand::Left { -0.2 } else { 0.2 };
            let want = at([x, 1.2, -0.4]);
            let gap = (o.pos - want).0;
            assert!(gap.iter().all(|c| c.abs() < 1e-3), "{:?} hand off its place by {gap:?}", o.hand_of);
        }
        assert!(v.heads.iter().any(|h| h.own && h.body == body), "my head names my body: {:?}", v.heads);
        assert_eq!((st.deepest_rollback, v.counters.frames_resimulated), (0, 0), "alone, nothing corrects my body");
    }

    /// The move log (`PE_MOVE_LOG`, [`crate::movelog`]): a member alone walking on the plane writes one line a frame
    /// with its own Move sample, the stick and heading it sends.
    #[test]
    fn the_move_log_records_this_players_own_sample_each_frame() {
        struct Walk;
        impl pe_seams::MoveFeed for Walk {
            fn move_at(&self, at: HostTime) -> Option<MoveInput> {
                Some(MoveInput {
                    sampled_at: at,
                    stick: [0.0, 1.0],
                    stick_yaw: 0.0,
                    heading: 1 << 30,
                    jumps: 1,
                    head: pe_seams::RigPose { position: [0.2, 1.6, -0.1], orientation: [0.0, 0.0, 0.0, 1.0] },
                    tracked: true,
                })
            }
        }
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let mut world =
            pe_world::preset::plane_on(pe_world::preset::m1_line(), 7, pe_world::BlobStore::default(), Pos::ORIGIN);
        let spawn = world.join_spawn();
        let all = pe_world::perm::ADMIN | pe_world::perm::EDIT | pe_world::perm::AGENT;
        world.admit(pe_world::preset::m1_line(), me, all, Frame(0), spawn).expect("admitted");
        let mut config = crate::genesis::replica_config(&crate::genesis::settings(), RATE, clock.clone());
        config.local = Some(me);
        let pw = crate::fault::FaultWorld::new(pe_replica::PeWorld::new(world, pe_seams::DomainId(0)), None);
        let replica = pe_replica::ReplicaImpl::new(pw, config).expect("a replica").with_runner(runner());
        let buf = crate::cutlog::test_util::Shared::default();
        let log = crate::movelog::MoveLog::to_writer(Box::new(buf.clone()), HostTime(0)).expect("a move log");
        let agree = Box::new(SoloAgreement::new(LineId::origin()));
        let mut s = Sim::new(agree, Box::new(replica), clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.2, -0.4])))
            .with_moves(Arc::new(Walk))
            .with_move_log(log);
        for f in 1..=60 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        let st = s.stats().clone();
        drop(s);
        let text = buf.text();
        let lines: Vec<&str> = text.lines().filter(|l| l.starts_with("move ")).collect();
        assert_eq!(lines.len() as u64, st.moves_sent + st.moves_thinned, "a line a frame with a body: {st:?}");
        assert!(lines.len() >= 50, "{} lines", lines.len());
        for l in &lines {
            assert!(
                l.contains(" stick=0,127 ") && l.contains(" heading=1073741824 ") && l.contains(" tracked=1"),
                "{l}"
            );
            assert!(l.contains(" head=0.2000,1.6000,-0.1000 "), "{l}");
        }
    }

    /// The console's `hand-mode` (the pull-ahead plan's 1.10, [`crate::handfeel`]): a member alone sends `HandMode` for
    /// both its hands at the next frame, and the world then has both in that mode; `closed` sets them back. Once a
    /// command was given, the status line shows the pair.
    #[test]
    fn the_console_s_hand_mode_reaches_both_hands_in_the_world() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
        let slot = Arc::new(FrameSlot::new());
        let feel = Arc::new(crate::handfeel::HandFeel::default());
        let status = Arc::new(pe_render::notices::StatusLine::default());
        let agree = Box::new(SoloAgreement::new(LineId::origin()));
        let mut s = Sim::new(agree, replica, clock.clone(), slot.clone(), Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
            .with_status(status.clone())
            .with_hand_feel(feel.clone());
        // Each of this member's hands' `Hand.mode`, as the world has it now.
        let modes = |s: &Sim| -> Vec<u64> {
            let world = crate::api::snapshot_of(&*s.replica).expect("a world");
            let view = slot.newest().expect("published");
            (view.objects.iter().filter(|o| o.hand_of.is_some_and(|(m, _)| m == me)))
                .map(|o| match world.fields(o.id, "Hand").expect("a hand row").into_iter().find(|(n, _)| n == "mode") {
                    Some((_, pe_world::Value::U(m))) => m,
                    other => panic!("{other:?}"),
                })
                .collect()
        };
        let mut f = 0;
        let mut run = |s: &mut Sim, n: u64| {
            for _ in 0..n {
                f += 1;
                s.tick(clock.host_time_of(Frame(f))).expect("ticked");
            }
        };
        run(&mut s, 3);
        assert_eq!(modes(&s), vec![0, 0], "closed hand, the default");
        assert_eq!(status.get(), None, "no pair before a command");
        assert!(feel.command("hand-mode reach").expect("ours").is_ok());
        run(&mut s, 3);
        assert_eq!(s.stats().hand_modes, 2, "one for each hand");
        assert_eq!(modes(&s), vec![1, 1], "always within reach");
        assert_eq!(status.get().as_deref(), Some("Hands: always within reach · drawn at the tracked pose"));
        assert!(feel.command("hand-mode closed").expect("ours").is_ok());
        run(&mut s, 3);
        assert_eq!((s.stats().hand_modes, s.stats().hand_modes_refused), (4, 0));
        assert_eq!(modes(&s), vec![0, 0], "back to closed hand");
        assert_eq!(status.get().as_deref(), Some("Hands: closed hand · drawn at the tracked pose"));
    }

    /// "X joined the session." shows on the status line, and comes down after its time at the next tick
    /// (@design-reviewer's L1 on e7dff1eb).
    #[test]
    fn a_join_s_line_shows_on_the_status_line_and_comes_down_on_time() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let world = pe_world::preset::ball_pit(7, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN);
        let replica = crate::world::ball_pit_replica_over(world, &[me], me, RATE, clock.clone(), runner(), |w| {
            crate::fault::FaultWorld::new(w, None)
        })
        .expect("pit");
        let status = Arc::new(pe_render::notices::StatusLine::default());
        let agree = Box::new(SoloAgreement::new(LineId::origin()));
        let mut s = Sim::new(agree, Box::new(replica), clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
            .with_status(status.clone())
            .with_status_flash_for(Duration::from_millis(200));
        s.tick(clock.host_time_of(Frame(1))).expect("ticked");
        let line = crate::join::joined(pe_seams::MemberKey([0x0b; 32]));
        s.notices.push(line.clone());
        let _ = s.take_notices();
        assert_eq!(status.get().as_deref(), Some(line.as_str()), "up at once");
        s.tick(clock.host_time_of(Frame(2))).expect("ticked");
        assert_eq!(status.get().as_deref(), Some(line.as_str()), "still up within its time");
        std::thread::sleep(Duration::from_millis(300));
        s.tick(clock.host_time_of(Frame(3))).expect("ticked");
        assert_eq!(status.get(), None, "down after it");
    }

    /// `--slow-frame` ([`crate::slowframe`]) is on the status line while it is on, ahead of any other status, and in
    /// [`SimStats`] (the end line): its wait and the frames that paid it. `slow 0` takes it down at the next tick.
    #[test]
    fn a_slowdown_is_on_the_status_line_and_in_the_stats_while_it_is_on() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let slow = crate::slowframe::SlowFrame::new(1).expect("1 ms");
        let world = pe_world::preset::ball_pit(7, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN);
        let replica = crate::world::ball_pit_replica_over(world, &[me], me, RATE, clock.clone(), runner(), |w| {
            crate::fault::FaultWorld::new(w, None).with_slow(Some(slow.clone()))
        })
        .expect("pit");
        let feel = Arc::new(crate::handfeel::HandFeel::default());
        let status = Arc::new(pe_render::notices::StatusLine::default());
        let agree = Box::new(SoloAgreement::new(LineId::origin()));
        let mut s = Sim::new(agree, Box::new(replica), clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
            .with_status(status.clone())
            .with_hand_feel(feel.clone())
            .with_slow_frame(Some(slow.clone()));
        let mut f = 0;
        let mut run = |s: &mut Sim, n: u64| {
            for _ in 0..n {
                f += 1;
                s.tick(clock.host_time_of(Frame(f))).expect("ticked");
            }
        };
        run(&mut s, 3);
        let on = "Slowed on purpose: 1 ms a simulated frame (--slow-frame)";
        assert_eq!(status.get().as_deref(), Some(on), "on the line from the first ticks");
        let st = s.stats();
        assert_eq!(st.slow_frame_ms, 1);
        assert!(st.slowed_frames > 0 && st.slowed_frames <= slow.frames(), "{} of {}", st.slowed_frames, slow.frames());
        assert!(feel.command("hand-mode reach").expect("ours").is_ok());
        run(&mut s, 3);
        assert_eq!(status.get(), Some(format!("{on} · Hands: always within reach · drawn at the tracked pose")));
        assert!(crate::slowframe::on_command(Some(&slow), "0").is_ok());
        let waited = slow.frames();
        run(&mut s, 3);
        assert_eq!(
            status.get().as_deref(),
            Some("Hands: always within reach · drawn at the tracked pose"),
            "taken down"
        );
        let st = s.stats();
        assert_eq!((st.slow_frame_ms, st.slowed_frames, slow.frames()), (0, waited, waited), "stopped: no frame waits");
        // And the log has the line each time it turned to another message.
        let logged: Vec<String> = s.take_notices().into_iter().filter(|n| n.starts_with("status: ")).collect();
        assert_eq!(
            logged,
            [
                format!("status: shown: {on}"),
                format!("status: shown: {on} · Hands: always within reach · drawn at the tracked pose"),
                "status: shown: Hands: always within reach · drawn at the tracked pose".to_string(),
            ]
        );
    }

    /// Voids are counted by author and, this member's own, by reason (SimStats' voided_own and voided_others).
    #[test]
    fn voids_are_counted_by_author_and_reason() {
        use pe_seams::VoidReason;
        let keys = pe_seams::test_util::TestKeys::new(3, 2);
        let (me, other) = (keys.key(0), keys.key(1));
        let cut = CutRef { line: LineId::origin(), height: 1, frame: Frame(6) };
        let void = |author, reason| AgreeEvent::Voided { entry: EntryRef::default(), author, reason, cut };
        let events = vec![
            void(me, VoidReason::Late),
            void(other, VoidReason::Late),
            void(me, VoidReason::Late),
            void(me, VoidReason::BackStamped),
        ];
        let (own, others) = voids_by_author(&events, Some(me));
        assert_eq!(own, std::collections::BTreeMap::from([("BackStamped".to_string(), 1), ("Late".to_string(), 2)]));
        assert_eq!(others, 1);
        assert_eq!(voids_by_author(&events, None), (std::collections::BTreeMap::new(), 4), "no local member");
        assert_eq!(voids_by_author(&[], Some(me)), (std::collections::BTreeMap::new(), 0));
    }

    /// The status line in the log (@coordinator-opus, after K4's R3'): a line when it shows, none while
    /// only a number in it changes, one when it turns to another message, and `status: hidden` when it comes down.
    #[test]
    fn the_status_line_is_logged_as_it_shows_changes_message_and_comes_down() {
        assert_eq!(status_kind("Behind by 12.5 s — confirming 12 s late"), "Behind by # s — confirming # s late");
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
        let slow = crate::slowframe::SlowFrame::new(0).expect("0 ms");
        let status = Arc::new(pe_render::notices::StatusLine::default());
        let agree = Box::new(SoloAgreement::new(LineId::origin()));
        let mut s = Sim::new(agree, replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
            .with_status(status.clone())
            .with_slow_frame(Some(slow.clone()));
        let mut f = 0;
        let mut run = |s: &mut Sim| {
            for _ in 0..3 {
                f += 1;
                s.tick(clock.host_time_of(Frame(f))).expect("ticked");
            }
            s.take_notices().into_iter().filter(|n| n.starts_with("status: ")).collect::<Vec<_>>()
        };
        assert_eq!(run(&mut s), Vec::<String>::new(), "nothing while the line is down");
        slow.set(1).expect("1 ms");
        assert_eq!(run(&mut s), ["status: shown: Slowed on purpose: 1 ms a simulated frame (--slow-frame)"]);
        slow.set(2).expect("2 ms");
        assert_eq!(run(&mut s), Vec::<String>::new(), "only a number changed");
        assert_eq!(status.get().as_deref(), Some("Slowed on purpose: 2 ms a simulated frame (--slow-frame)"));
        slow.set(0).expect("stopped");
        assert_eq!(run(&mut s), ["status: hidden"]);
        assert_eq!(status.get(), None);
    }

    /// The block-fetch cliff's told state (v0.1.3): once agreement reports that this member can't catch up, the
    /// status line says so, with what to do, it is logged once, and it stays up.
    #[test]
    fn a_member_that_cannot_catch_up_is_told_on_the_status_line_and_it_stays() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
        let status = Arc::new(pe_render::notices::StatusLine::default());
        let agree = SoloAgreement::new(LineId::origin());
        let script = agree.script.clone();
        let mut s = Sim::new(Box::new(agree), replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
            .with_status(status.clone());
        let mut f = 0;
        let mut run = |s: &mut Sim, n: u64| {
            for _ in 0..n {
                f += 1;
                s.tick(clock.host_time_of(Frame(f))).expect("ticked");
            }
            s.take_notices().into_iter().filter(|n| n.starts_with("status: ")).collect::<Vec<_>>()
        };
        assert_eq!(run(&mut s, 3), Vec::<String>::new());
        script.lock().expect("the script").events.push(AgreeEvent::CannotCatchUp);
        let text = cant_catch_up_status();
        assert_eq!(
            text,
            "Your game fell too far behind to catch up: the other players no longer keep the part you missed, so your game can't confirm it matches theirs. Leave and join again to keep playing with them.",
            "the approved wording, word for word"
        );
        assert!(!text.contains("  "), "no double space");
        assert_eq!(run(&mut s, 3), [format!("status: shown: {text}")]);
        assert_eq!(run(&mut s, 120), Vec::<String>::new(), "logged once");
        assert_eq!(status.get().as_deref(), Some(text.as_str()), "it stays up");
    }

    /// (M2 F6, @engine-architect's Low on the change log) pe-api's change log confirms at the view's `final_frame` only:
    /// with none (the replica has settled no record), it confirms nothing, though agreement's h is ahead. The same
    /// run with the view's own `final_frame` confirms. Red before: the change log fell back to h with no `final_frame`.
    #[test]
    fn with_no_final_frame_the_change_log_confirms_nothing_though_h_is_ahead() {
        let run = |no_final: bool| {
            let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
            let me = crate::world::DEV_MEMBER;
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let inner = crate::world::ball_pit_replica(world, &[me], me, RATE, clock.clone(), runner()).expect("pit");
            let genesis = crate::api::snapshot_of(&inner).expect("a pe-world replica");
            let facts =
                crate::api::Facts { world_name: "Pit".into(), line: LineId::origin(), rate: RATE, me: Some(me) };
            let ports = crate::api::Ports::new(genesis, facts, || {});
            let replica = Box::new(Damaged {
                inner,
                at: None,
                damaged: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                half_from: None,
                half_base: None,
                rewind: None,
                budget_frames: None,
                hold_final_below: None,
                stalled: None,
                short_job: None,
                bad_root: None,
                seen: None,
                checked_history: None,
                history_cancels: Arc::default(),
                hold_script: None,
                hold_scripted: None,
                refuse_history: false,
                bad_history_roots: 0,
                no_final,
            });
            let agree = SoloAgreement::new(LineId::origin());
            let horizon = agree.horizon.clone();
            let mut s =
                Sim::new(Box::new(agree), replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
                    .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
                    .with_api(ports);
            for f in 1..=120u64 {
                // h a little behind the present, as agreement's settled frame is.
                *horizon.lock().unwrap() = Some(Frame(f.saturating_sub(5)));
                s.tick(clock.host_time_of(Frame(f))).expect("ticked");
            }
            let h = s.agree.horizon();
            let final_frame = s.replica.view().final_frame;
            let confirmed = s.api.as_ref().expect("api").confirmed;
            (h, final_frame, confirmed)
        };
        let (h, final_frame, confirmed) = run(true);
        assert!(h.is_some_and(|h| h.0 > 100), "h is ahead: {h:?}");
        assert_eq!(final_frame, None);
        assert_eq!(confirmed, None, "nothing confirmed with no final frame, though h is at {h:?}");
        let (_, final_frame, confirmed) = run(false);
        assert!(final_frame.is_some(), "the control's view has a final frame");
        assert_eq!(confirmed.map(|c| c.frame), final_frame, "the control confirms at the view's final frame");
    }

    /// P5: while a late entry's re-run is stalled (its copy at most 1.25x real time), the status line says how far
    /// behind it is and that it isn't catching up; the line goes once the job ends. The stall is counted in the stats.
    #[test]
    fn a_stalled_re_run_shows_on_the_status_line_until_it_ends() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
        let inner = crate::world::ball_pit_replica(world, &[me], me, RATE, clock.clone(), runner()).expect("pit");
        let gap = 12 * u64::from(clock.rate_hz());
        let replica = Box::new(Damaged {
            inner,
            at: None,
            damaged: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            half_from: None,
            half_base: None,
            rewind: None,
            budget_frames: None,
            hold_final_below: None,
            stalled: Some((60..120, gap)),
            short_job: None,
            bad_root: None,
            seen: None,
            checked_history: None,
            history_cancels: Arc::default(),
            hold_script: None,
            hold_scripted: None,
            refuse_history: false,
            bad_history_roots: 0,
            no_final: false,
        });
        let status = Arc::new(pe_render::notices::StatusLine::default());
        let agree = Box::new(SoloAgreement::new(LineId::origin()));
        let mut s = Sim::new(agree, replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
            .with_status(status.clone());
        let mut seen = Vec::new();
        for f in 1..=180u64 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
            if seen.last() != Some(&status.get()) {
                seen.push(status.get());
            }
        }
        let line = Some("Late actions: this machine is 12 s behind applying them and isn't catching up".to_string());
        assert_eq!(seen, [None, line, None], "shown while stalled, gone after");
        assert_eq!((s.stats().rerun_stalls, s.stats().rerun_age_max_ms), (1, 10_000), "{:?}", s.stats());
    }

    /// (M2 A4 S2, @engine-architect's M1 on c225c54a2) A routine late entry, about a second deep, whose re-run job ends
    /// within half a second never raises "Behind by": nobody is behind. The same job trailing for a second and a half
    /// does, since then its copy really lags the present.
    #[test]
    fn a_short_late_entry_re_run_never_shows_behind_and_a_long_one_does() {
        let shown = |during: std::ops::Range<u64>| {
            let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
            let me = crate::world::DEV_MEMBER;
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let inner = crate::world::ball_pit_replica(world, &[me], me, RATE, clock.clone(), runner()).expect("pit");
            let gap = u64::from(clock.rate_hz());
            let replica = Box::new(Damaged { short_job: Some((during, gap)), ..counted(inner) });
            let status = Arc::new(pe_render::notices::StatusLine::default());
            let agree = Box::new(SoloAgreement::new(LineId::origin()));
            let mut s = Sim::new(agree, replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
                .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
                .with_status(status.clone());
            let mut behind = 0u64;
            for f in 1..=300u64 {
                s.tick(clock.host_time_of(Frame(f))).expect("ticked");
                behind += u64::from(status.get().is_some_and(|t| t.starts_with("Behind by")));
            }
            behind
        };
        let hz = u64::from(RATE.hz());
        assert_eq!(shown(60..60 + hz / 3), 0, "a third of a second's re-run raised 'Behind by'");
        assert!(shown(60..60 + 3 * hz / 2) > 0, "a re-run trailing a second for 1.5 s never showed 'Behind by'");
    }

    /// The slow watch's lag is the age of the world this member shows, not where its replica is stepping
    /// (@coordinator-opus, after K4's R3': a 124-frame rollback re-stepped within 4 ticks read as 2 s
    /// behind). A rollback 200 frames deep, re-stepped 60 frames a call, leaves the replica more than 2 s behind the
    /// present at a tick's end, but the shown world is never more than a few frames old: the member is never slow, and
    /// its status line never says "Behind by". Members that really trail real time still are (the half-speed tests).
    #[test]
    fn a_rollback_re_stepped_over_a_few_ticks_is_not_behind_real_time() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
        let mut inner = crate::world::ball_pit_replica(world, &[me], me, RATE, clock.clone(), runner()).expect("pit");
        // M2 F6 E: a 200-frame inline rollback needs the time floor that far back (under the vote, finality held below
        // 360 did it): the on-loop window as wide as the rewind. In production (W = 60) a late entry 200 frames back
        // goes through a threaded re-run job instead, so this row pins the inline path's timing for a wide window only.
        inner.set_on_loop_cap(400);
        let replica = Box::new(Damaged {
            inner,
            at: None,
            damaged: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            half_from: None,
            half_base: None,
            rewind: Some((Frame(300), 200)),
            budget_frames: Some(60),
            hold_final_below: Some(Frame(360)),
            stalled: None,
            short_job: None,
            bad_root: None,
            seen: None,
            checked_history: None,
            history_cancels: Arc::default(),
            hold_script: None,
            hold_scripted: None,
            refuse_history: false,
            bad_history_roots: 0,
            no_final: false,
        });
        let status = Arc::new(pe_render::notices::StatusLine::default());
        let agree = Box::new(SoloAgreement::new(LineId::origin()));
        let mut s = Sim::new(agree, replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
            .with_status(status.clone());
        let (mut stepping_behind, mut shown_behind) = (0u64, 0u64);
        for f in 1..=420u64 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
            stepping_behind = stepping_behind.max((f + 1).saturating_sub(s.replica.frame().0));
            shown_behind += u64::from(status.get().is_some_and(|t| t.starts_with("Behind by")));
        }
        let st = s.stats();
        println!("stepping {stepping_behind} frames behind at most; {st:?}");
        assert!(st.deepest_rollback >= 190, "the rollback went deep: {}", st.deepest_rollback);
        assert!(stepping_behind > 120, "the replica stepped only {stepping_behind} frames behind the present");
        assert!(st.lag_max_ms < 500, "the shown world was {} ms old", st.lag_max_ms);
        assert_eq!((st.slow_ms, shown_behind), (0, 0), "never slow, never 'Behind by'");
        assert!(st.stepping_lag_max_ms > 2000 && st.stepping_slow_ms > 0, "the stepping measure counted it: {st:?}");
    }

    /// Hands that are never tracked: step 2 sends no pose for them, so a test sees only the other entries.
    struct UntrackedHands;

    impl pe_seams::HandFeed for UntrackedHands {
        fn hand_at(&self, _: pe_seams::Hand, _: HostTime) -> Option<pe_seams::HandInput> {
            None
        }
    }

    /// A refused `HandMode` isn't lost (@design-reviewer's L1 on 9057acd0): agreement refuses the first one, the left
    /// hand's, and the next tick sends the mode to both hands again, so both end in it.
    #[test]
    fn a_refused_hand_mode_goes_again_at_the_next_tick() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
        let slot = Arc::new(FrameSlot::new());
        let feel = Arc::new(crate::handfeel::HandFeel::default());
        let agree = SoloAgreement::new(LineId::origin());
        let refuse = agree.refuse_inputs.clone();
        let mut s = Sim::new(Box::new(agree), replica, clock.clone(), slot.clone(), Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(UntrackedHands))
            .with_hand_feel(feel.clone());
        for f in 1..=3 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        refuse.store(1, Ordering::Relaxed);
        assert!(feel.command("hand-mode reach").expect("ours").is_ok());
        s.tick(clock.host_time_of(Frame(4))).expect("ticked");
        assert_eq!((s.stats().hand_modes, s.stats().hand_modes_refused), (1, 1), "the left refused, the right taken");
        assert_eq!(feel.take_pending(), Some(pe_world::components::hand_mode::WITHIN_REACH), "put back");
        feel.put_back(pe_world::components::hand_mode::WITHIN_REACH);
        for f in 5..=6 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        assert_eq!((s.stats().hand_modes, s.stats().hand_modes_refused), (3, 1), "both again, once");
        assert_eq!(feel.take_pending(), None, "nothing left to send");
        let world = crate::api::snapshot_of(&*s.replica).expect("a world");
        let view = slot.newest().expect("published");
        let hands: Vec<_> = view.objects.iter().filter(|o| o.hand_of.is_some_and(|(m, _)| m == me)).collect();
        assert_eq!(hands.len(), 2);
        for o in hands {
            let mode = world.fields(o.id, "Hand").expect("a hand row").into_iter().find(|(n, _)| n == "mode");
            assert!(matches!(mode, Some((_, pe_world::Value::U(1)))), "{:?}: {mode:?}", o.hand_of);
        }
    }

    /// Both hands tracked and closed up to frame `.1`, then lost and open: pe-xr's release of a lost hand that held.
    struct LostAfter(Arc<dyn FrameClock>, u64);

    impl pe_seams::HandFeed for LostAfter {
        fn hand_at(&self, hand: pe_seams::Hand, at: HostTime) -> Option<pe_seams::HandInput> {
            let tracked = self.0.frame_at(at).is_some_and(|f| f.0 <= self.1);
            let held = StillHands([0.0, 1.0, -0.4]).hand_at(hand, at)?;
            Some(pe_seams::HandInput { tracked, closed: tracked, grip: if tracked { 1.0 } else { 0.0 }, ..held })
        }
    }

    /// A lost hand that held something releases once (@xr-eng's Medium on cc8d0a96): tracked and closed it sends
    /// `engaged`; lost and open it sends one release at its held pose; lost and still open it sends nothing more.
    #[test]
    fn a_lost_hand_sends_its_release_once_and_then_nothing() {
        use pe_world::input::Input;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, _slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        // Tracked for the entries stamped through frame 2: each samples its hands at its frame's end (app.md 3).
        let mut s = s.with_local(crate::world::DEV_MEMBER, [7; 32], Arc::new(LostAfter(clock.clone(), 3)));
        for f in 1..=5 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        let engaged = |f: u64| -> Vec<bool> {
            (s.agree.entries_at(Frame(f)).unwrap_or(&[]).iter())
                .map(|e| match Input::decode(&e.entry.payload) {
                    Some(Input::Hand { poses, .. }) => poses[0].engaged,
                    other => panic!("not a hand input: {other:?}"),
                })
                .collect()
        };
        assert_eq!(engaged(2), vec![true, true], "tracked and closed");
        assert_eq!(engaged(3), vec![false, false], "lost: one release each");
        assert_eq!((engaged(4), engaged(5)), (vec![], vec![]), "lost and open: nothing more");
        assert_eq!(s.stats().inputs, 4);
    }

    /// Hands the test moves, left then right: each tracked at a rig position, closed or open, as the test last set it.
    /// A hand never set gives no input.
    #[derive(Clone, Default)]
    pub(crate) struct Puppet(Arc<std::sync::Mutex<[Option<PuppetHand>; 2]>>);

    /// A puppet hand's rig position, and whether it is closed.
    type PuppetHand = ([f32; 3], bool);

    impl Puppet {
        /// The right hand.
        pub(crate) fn set(&self, at: [f32; 3], closed: bool) {
            self.set_hand(1, at, closed);
        }

        /// Hand `i`: 0 left, 1 right.
        fn set_hand(&self, i: usize, at: [f32; 3], closed: bool) {
            self.0.lock().expect("the puppet")[i] = Some((at, closed));
        }
    }

    impl pe_seams::HandFeed for Puppet {
        fn hand_at(&self, hand: pe_seams::Hand, at: HostTime) -> Option<pe_seams::HandInput> {
            let (position, closed) = self.0.lock().expect("the puppet")[usize::from(hand == pe_seams::Hand::Right)]?;
            Some(pe_seams::HandInput {
                hand,
                source: pe_seams::HandSource::Tracked,
                sampled_at: at,
                tracked: true,
                pose: pe_seams::RigPose { position, orientation: [0.0, 0.0, 0.0, 1.0] },
                linear_velocity: None,
                angular_velocity: None,
                grip: if closed { 1.0 } else { 0.0 },
                closed,
                discontinuity: 0,
                fingers: None,
            })
        }
    }

    /// Ticks `s` through the next `n` frames after `*f`.
    fn run_frames(s: &mut Sim, clock: &Arc<dyn FrameClock>, f: &mut u64, n: u64) {
        for _ in 0..n {
            *f += 1;
            s.tick(clock.host_time_of(Frame(*f))).expect("ticked");
        }
    }

    /// `o`'s place as a rig position, the rig being the identity at the origin, as the development member's is.
    fn rig_at(v: &FrameView, o: ObjectId) -> [f32; 3] {
        assert_eq!(
            (v.local_rig.pos, v.local_rig.rotation, v.local_rig.scale),
            (Pos::ORIGIN, [0.0, 0.0, 0.0, 1.0], 1.0)
        );
        let p = v.objects.iter().find(|x| x.id == o).expect("the object").pos;
        (p - Pos::ORIGIN).0.map(|c| c as f32)
    }

    /// The highest ball in the view: one with nothing on top of it.
    fn top_ball(v: &FrameView) -> ObjectId {
        let balls =
            v.objects.iter().filter(|o| o.hand_of.is_none() && matches!(o.shape, Some(pe_seams::Shape::Sphere { .. })));
        balls.max_by(|a, b| (a.pos - Pos::ORIGIN).0[1].total_cmp(&(b.pos - Pos::ORIGIN).0[1])).expect("a ball").id
    }

    /// The grab, end to end on one machine (app.md 3.1 step 2; @coordinator-opus): a hand that closes on
    /// a ball sends a `Grab` with its hand input, the world's claim names that hand, the ball rises with the hand, and
    /// opening sends the `Release` that ends the claim; the end line's counts say so.
    #[test]
    fn a_closing_hand_picks_up_the_ball_in_reach_carries_it_and_lets_it_go() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let puppet = Puppet::default();
        puppet.set([0.0, 3.0, 0.0], false);
        let me = crate::world::DEV_MEMBER;
        let mut s = s.with_local(me, [7; 32], Arc::new(puppet.clone()));
        let mut f = 0;
        run_frames(&mut s, &clock, &mut f, 120);
        let v = slot.newest().expect("published");
        let ball = top_ball(&v);
        let hand = v.objects.iter().find(|o| o.hand_of == Some((me, pe_seams::Hand::Right))).expect("my hand").id;
        let at = rig_at(&v, ball);
        puppet.set(at, false);
        run_frames(&mut s, &clock, &mut f, 3);
        assert_eq!(s.stats().hands[1], HandStats::default(), "open: no edge yet");
        puppet.set(at, true);
        run_frames(&mut s, &clock, &mut f, 1);
        assert_eq!((s.stats().hands[1].closes, s.stats().hands[1].grabs), (1, 1), "the close sent one grab");
        run_frames(&mut s, &clock, &mut f, 10);
        let claim = crate::api::snapshot_of(&*s.replica).expect("a world").claim(ball).expect("claimed");
        assert_eq!((claim.member, claim.hand), (me, hand));
        let v = slot.newest().expect("published");
        let held = v.objects.iter().find(|o| o.id == ball).expect("the ball").held_by;
        assert_eq!(held, Some(pe_seams::Holder { member: me, hand }));
        assert_eq!(s.stats().hands[1].grabs_applied, 1);
        // Carried 0.3 m up at 0.6 m/s, then held still.
        for k in 1..=30 {
            puppet.set([at[0], at[1] + 0.01 * k as f32, at[2]], true);
            run_frames(&mut s, &clock, &mut f, 1);
        }
        run_frames(&mut s, &clock, &mut f, 20);
        let lifted = rig_at(&slot.newest().expect("published"), ball);
        let off: Vec<f32> = (0..3).map(|i| lifted[i] - [at[0], at[1] + 0.3, at[2]][i]).collect();
        assert!(off.iter().all(|d| d.abs() < 0.08), "the ball follows the hand: {off:?} off its place");
        // Opened: the release ends the claim, and the ball falls.
        puppet.set([at[0], at[1] + 0.3, at[2]], false);
        run_frames(&mut s, &clock, &mut f, 1);
        assert_eq!((s.stats().hands[1].opens, s.stats().hands[1].releases), (1, 1), "the open sent one release");
        run_frames(&mut s, &clock, &mut f, 30);
        assert_eq!(crate::api::snapshot_of(&*s.replica).expect("a world").claim(ball), None, "released");
        let v = slot.newest().expect("published");
        assert_eq!(v.objects.iter().find(|o| o.id == ball).expect("the ball").held_by, None);
        assert!(rig_at(&v, ball)[1] < lifted[1] - 0.1, "and it falls");
        let h = &s.stats().hands[1];
        assert_eq!((h.closes, h.opens, h.grabs, h.grabs_applied, h.releases), (1, 1, 1, 1, 1), "{h:?}");
        assert!(h.grabs_refused.is_empty(), "{h:?}");
        assert_eq!(s.stats().hands[0], HandStats::default(), "the left hand did nothing");
    }

    /// The scripted hands (scripted.rs, the pull-ahead's T1) through the simulation: `grab` takes the top ball, lifts
    /// it and lets it go from a still hand, and `throw` sends it off fast; each closes once, grabs once and opens once.
    /// Scripted hands carry their velocity, as VR's do, so each open goes out as a `Throw` (world-model.md 8.1): the
    /// ball leaves at the hand's speed, about 0 from `grab`'s still hand.
    /// A two-hand hold (@coordinator-opus; the user's): the right hand takes the ball the
    /// left closed on, and when the right lets go while the left is still closed, the ball stays held, now by the left,
    /// by a `Grab` from it instead of a release; it is let go only when the left opens too.
    #[test]
    fn a_ball_held_in_both_hands_stays_in_the_one_still_closed() {
        struct NoDesktop;
        impl pe_seams::HandFeed for NoDesktop {
            fn hand_at(&self, _: pe_seams::Hand, _: HostTime) -> Option<pe_seams::HandInput> {
                None
            }
        }
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let hands = Arc::new(crate::scripted::ScriptedHands::new(slot.clone(), Arc::new(NoDesktop)));
        let me = crate::world::DEV_MEMBER;
        let mut s = s.with_local(me, [7; 32], hands.clone());
        let mut f = 0;
        run_frames(&mut s, &clock, &mut f, 120);
        let ball = top_ball(&slot.newest().expect("published"));
        hands.start(crate::scripted::load("twohand").expect("a routine"));
        let hz = u64::from(RATE.hz());
        // (seconds into the routine, the hand holding the ball)
        let mut holders: Vec<(f64, Option<ObjectId>)> = Vec::new();
        for k in 0..(7 * hz) {
            run_frames(&mut s, &clock, &mut f, 1);
            let v = slot.newest().expect("published");
            let b = v.objects.iter().find(|o| o.id == ball).expect("the ball");
            holders.push(((k + 1) as f64 / hz as f64, b.held_by.as_ref().map(|h| h.hand)));
        }
        let hand_of = |side: pe_seams::Hand| {
            let v = slot.newest().expect("published");
            v.objects.iter().find(|o| o.hand_of == Some((me, side))).map(|o| o.id).expect("the hand")
        };
        let (left, right) = (Some(hand_of(pe_seams::Hand::Left)), Some(hand_of(pe_seams::Hand::Right)));
        let at = |t: f64| holders.iter().find(|(s, _)| *s >= t).map(|(_, h)| *h).expect("a view then");
        assert_eq!(at(2.0), right, "the right's later grab took the hold: {holders:?}");
        assert_eq!(at(4.0), left, "after the right let go, the left holds it: {holders:?}");
        assert_eq!(at(6.0), None, "let go when both are open");
        let [l, r] = &s.stats().hands;
        assert_eq!((r.handovers, r.releases, r.throws), (1, 0, 0), "the right handed it over: {r:?}");
        assert_eq!((l.grabs, l.grabs_applied, l.handovers, l.releases), (2, 2, 0, 1), "the left: {l:?}");
        assert!(l.grabs_refused.is_empty() && r.grabs_refused.is_empty(), "{l:?} {r:?}");
    }

    /// @vdw-physics's review of the desktop throw cap (dacec91e5): a `Throw` is a velocity the grip reaches towards
    /// (pe-replica hands.rs), and a held light ball moves at its hand's speed, so capping only the throw still lets a
    /// mouse flick launch a pit ball at about 200 m/s. With the desktop hand paced at [`local::DESKTOP_THROW_CAP`]
    /// (local.rs `pace_desktop`), a ball held through a 150 m/s flick of 10 frames, then thrown, leaves at the cap
    /// across, and never moves much faster while held.
    #[test]
    fn a_ball_held_through_a_desktop_flick_leaves_at_the_desktop_cap() {
        /// The right hand, from the desktop: its rig position, whether it's closed, and its velocity.
        /// Its rig position, whether it's closed, and its velocity.
        type Pose = ([f32; 3], bool, [f32; 3]);
        #[derive(Clone, Default)]
        struct Desk(Arc<std::sync::Mutex<Option<Pose>>>);
        impl pe_seams::HandFeed for Desk {
            fn hand_at(&self, hand: pe_seams::Hand, at: HostTime) -> Option<pe_seams::HandInput> {
                let (position, closed, v) =
                    (*self.0.lock().expect("the hand")).filter(|_| hand == pe_seams::Hand::Right)?;
                Some(pe_seams::HandInput {
                    hand,
                    source: pe_seams::HandSource::Desktop,
                    sampled_at: at,
                    tracked: true,
                    pose: pe_seams::RigPose { position, orientation: [0.0, 0.0, 0.0, 1.0] },
                    linear_velocity: Some(v),
                    angular_velocity: None,
                    grip: if closed { 1.0 } else { 0.0 },
                    closed,
                    discontinuity: 0,
                    fingers: None,
                })
            }
        }
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let desk = Desk::default();
        let set = |p: [f32; 3], closed: bool, v: [f32; 3]| *desk.0.lock().expect("the hand") = Some((p, closed, v));
        let me = crate::world::DEV_MEMBER;
        let mut s = s.with_local(me, [7; 32], Arc::new(desk.clone()));
        let mut f = 0;
        set([0.0, 3.0, 0.0], false, [0.0; 3]);
        run_frames(&mut s, &clock, &mut f, 120);
        let ball = top_ball(&slot.newest().expect("published"));
        let at = rig_at(&slot.newest().expect("published"), ball);
        // Brought to the ball from where it was (a discontinuity-free move, so paced: give it time), closed, held.
        set(at, false, [0.0; 3]);
        run_frames(&mut s, &clock, &mut f, 30);
        set(at, true, [0.0; 3]);
        run_frames(&mut s, &clock, &mut f, 20);
        assert_eq!(s.stats().hands[1].grabs_applied, 1, "held: {:?}", s.stats().hands[1]);
        // Speeds from the ball's displacement between published frames (a held ball is driven by its grip, so its
        // published velocity isn't the measure). The flick goes straight up, so no pit wall stops the ball.
        let place = |v: &FrameView| {
            let b = v.objects.iter().find(|o| o.id == ball).expect("the ball");
            (rig_at(v, ball), b.held_by.is_some())
        };
        let hz = RATE.hz() as f32;
        let speed = |a: [f32; 3], b: [f32; 3]| (0..3).map(|i| (b[i] - a[i]).powi(2)).sum::<f32>().sqrt() * hz;
        // The flick: 150 m/s upwards for 10 frames, still closed, then open while still moving.
        const FLICK: f32 = 150.0;
        let mut held_max = 0.0f32;
        let mut last = at;
        for k in 1..=11u32 {
            set([at[0], at[1] + FLICK * k as f32 / hz, at[2]], k <= 10, [0.0, FLICK, 0.0]);
            run_frames(&mut s, &clock, &mut f, 1);
            let (p, held) = place(&slot.newest().expect("published"));
            if held {
                held_max = held_max.max(speed(last, p));
            }
            last = p;
        }
        // Once let go, the fastest it flies over the next frames (gravity only slows it).
        let mut left = 0.0f32;
        for _ in 0..10 {
            run_frames(&mut s, &clock, &mut f, 1);
            let (p, held) = place(&slot.newest().expect("published"));
            assert!(!held, "let go");
            left = left.max(speed(last, p));
            last = p;
        }
        let h = &s.stats().hands[1];
        assert_eq!((h.opens, h.throws), (1, 1), "{h:?}");
        let cap = local::DESKTOP_THROW_CAP;
        assert!(held_max > cap * 0.5, "the flick moved the held ball: up to {held_max} m/s");
        assert!(left > cap * 0.5, "the throw sent it off: {left} m/s");
        assert!(left <= cap + 1.0, "the ball left at {left} m/s (held at up to {held_max})");
        assert!(held_max <= cap * 1.25, "held, the ball moved at up to {held_max} m/s");
    }

    #[test]
    fn the_scripted_routines_grab_lift_and_throw_a_ball() {
        struct NoDesktop;
        impl pe_seams::HandFeed for NoDesktop {
            fn hand_at(&self, _: pe_seams::Hand, _: HostTime) -> Option<pe_seams::HandInput> {
                None
            }
        }
        for routine in ["grab", "throw"] {
            let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
            let (s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
            let hands = Arc::new(crate::scripted::ScriptedHands::new(slot.clone(), Arc::new(NoDesktop)));
            let me = crate::world::DEV_MEMBER;
            let mut s = s.with_local(me, [7; 32], hands.clone());
            let mut f = 0;
            run_frames(&mut s, &clock, &mut f, 120);
            let ball = top_ball(&slot.newest().expect("published"));
            hands.start(crate::scripted::load(routine).expect("a routine"));
            // The routine's close comes 1.2 s in: watch the ball's top speed once it's let go.
            let hz = u64::from(RATE.hz());
            let (mut held, mut released_at) = (false, None::<f32>);
            for _ in 0..(7 * hz) {
                run_frames(&mut s, &clock, &mut f, 1);
                let v = slot.newest().expect("published");
                let b = v.objects.iter().find(|o| o.id == ball).expect("the ball");
                held |= b.held_by.is_some();
                if held && b.held_by.is_none() && released_at.is_none() {
                    // Across the floor: by the first view without the hold, gravity has already pulled for a frame or more.
                    let [vx, _, vz] = b.linear_velocity;
                    released_at = Some((vx * vx + vz * vz).sqrt());
                }
            }
            let h = &s.stats().hands[1];
            assert!(held, "{routine}: the top ball was held");
            assert_eq!((h.closes, h.opens, h.grabs, h.grabs_applied), (1, 1, 1, 1), "{routine}: {h:?}");
            assert!(h.grabs_refused.is_empty(), "{routine}: {h:?}");
            assert_eq!((h.releases, h.throws), (1, 1), "{routine}: one open, carrying the hand's velocity: {h:?}");
            let speed = released_at.expect("the ball was let go");
            match routine {
                "grab" => assert!(speed < 0.3, "grab: the ball left a still hand at {speed} m/s across"),
                _ => assert!(speed > 2.5, "throw: the ball left at {speed} m/s across"),
            }
            assert_eq!(s.stats().hands[0], HandStats::default(), "{routine}: the left hand did nothing");
        }
    }

    /// D4's hand-off (render.md 8; @item:primordial-engine/letting-go-in-vr-the-ball-flies-at-once-with-no-g): the
    /// publication whose steps apply this member's own `Release` marks the ball `RELEASED_LOCAL`, and it is the one in
    /// which the ball stops being held. No earlier publication marks anything; later ones mark only the ball, until
    /// the release is behind a final frame or 2 s old.
    #[test]
    fn the_view_that_steps_my_release_marks_the_ball_released_local() {
        the_view_that_steps_my_release_marks_it(None);
    }

    /// The same with this member's entries stamped 4 frames ahead of the present (stamp-ahead's lead, app.md 3.2): the
    /// views before the release's frame still show the ball held, and its mark outlasts them (@design-reviewer's M1
    /// on 5277241c: a mark forgotten at the first view that showed the ball held left nothing to mark when the release
    /// applied, so the display blended the hand-off as a correction, the ghost).
    #[test]
    fn a_release_stamped_ahead_is_marked_in_the_view_that_steps_it() {
        the_view_that_steps_my_release_marks_it(Some(4));
    }

    /// The release-mark test, with a fixed stamp-ahead lead of `lead` frames if given, else stamping at the present.
    fn the_view_that_steps_my_release_marks_it(lead: Option<u64>) {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let puppet = Puppet::default();
        puppet.set([0.0, 3.0, 0.0], false);
        let me = crate::world::DEV_MEMBER;
        let mut s = s.with_local(me, [7; 32], Arc::new(puppet.clone()));
        if let Some(lead) = lead {
            let fixed = crate::stamp::StampLead::fixed(crate::stamp::LeadConfig::m1(RATE), lead);
            s = s.with_stamp_lead(Some(fixed));
        }
        let mut f = 0;
        run_frames(&mut s, &clock, &mut f, 120);
        let ball = top_ball(&slot.newest().expect("published"));
        let at = rig_at(&slot.newest().expect("published"), ball);
        puppet.set(at, false);
        run_frames(&mut s, &clock, &mut f, 3);
        let marked = |v: &FrameView| {
            v.objects.iter().filter(|o| o.flags.contains(ViewFlags::RELEASED_LOCAL)).map(|o| o.id).collect::<Vec<_>>()
        };
        let mut views = Vec::new();
        puppet.set(at, true);
        for _ in 0..20 {
            run_frames(&mut s, &clock, &mut f, 1);
            views.extend(slot.take().views);
        }
        assert!(slot.newest().and_then(|v| v.object(ball).and_then(|o| o.held_by)).is_some(), "held");
        puppet.set(at, false);
        let opened = views.len();
        for _ in 0..10 {
            run_frames(&mut s, &clock, &mut f, 1);
            views.extend(slot.take().views);
        }
        assert_eq!(s.stats().hands[1].releases, 1);
        if let Some(lead) = lead {
            assert_eq!(s.stats().lead, lead, "the lead held");
        }
        let free = views[opened..]
            .iter()
            .position(|v| v.object(ball).is_some_and(|o| o.held_by.is_none()))
            .map(|k| opened + k)
            .expect("let go");
        assert_eq!(marked(&views[free]), vec![ball], "the publication that ends the hold marks the ball");
        let before: Vec<usize> = (0..free).filter(|&k| !marked(&views[k]).is_empty()).collect();
        assert!(before.is_empty(), "no publication before it marks anything: {before:?} (free at {free})");
        // It stays marked until the release is behind a final frame, or 2 s (a view lost in a gap mustn't lose the
        // mark, @design-reviewer's L1 on bb23fc58), and nothing else is.
        assert!(views[free..].iter().all(|v| marked(v).iter().all(|&o| o == ball)), "only the ball");
        // The stand-in agreement here never finalizes: the mark ends 2 s after the release's stamp.
        run_frames(&mut s, &clock, &mut f, 120);
        assert!(marked(&slot.newest().expect("published")).is_empty(), "no mark 2 s on");
    }

    /// A re-grab ends a release's mark (@design-reviewer's L1 on dc6a7a9b): the ball let go, grabbed again, then lost
    /// with no `Release` (the hand vanishes and the claim lapses), all within the mark's 2 s. The publication in which
    /// that hold ends marks nothing, so the display treats it as the correction it is, not as a hand-off.
    #[test]
    fn a_hold_that_lapses_after_a_re_grab_is_not_marked_as_a_release() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let puppet = Puppet::default();
        puppet.set([0.0, 3.0, 0.0], false);
        let mut s = s.with_local(crate::world::DEV_MEMBER, [7; 32], Arc::new(puppet.clone()));
        let mut f = 0;
        run_frames(&mut s, &clock, &mut f, 120);
        let ball = top_ball(&slot.newest().expect("published"));
        let at = rig_at(&slot.newest().expect("published"), ball);
        let held = |v: &FrameView| v.object(ball).is_some_and(|o| o.held_by.is_some());
        let marked = |v: &FrameView| v.object(ball).is_some_and(|o| o.flags.contains(ViewFlags::RELEASED_LOCAL));
        puppet.set(at, false);
        run_frames(&mut s, &clock, &mut f, 3);
        puppet.set(at, true);
        run_frames(&mut s, &clock, &mut f, 20);
        assert!(held(&slot.newest().expect("published")), "held");
        // Let go: the mark, as before.
        puppet.set(at, false);
        run_frames(&mut s, &clock, &mut f, 5);
        let v = slot.newest().expect("published");
        assert!(!held(&v) && marked(&v), "let go and marked");
        // Grabbed again where it lies.
        let again = rig_at(&v, ball);
        puppet.set(again, true);
        run_frames(&mut s, &clock, &mut f, 20);
        assert!(held(&slot.newest().expect("published")), "held again");
        // The hand vanishes: no input, no `Release`; the claim lapses after `claim_ms` (0.5 s).
        puppet.0.lock().expect("the puppet")[1] = None;
        let _ = slot.take();
        let mut views = Vec::new();
        for _ in 0..60 {
            run_frames(&mut s, &clock, &mut f, 1);
            views.extend(slot.take().views);
        }
        let lapsed = views.iter().find(|v| !held(v)).expect("the claim lapsed");
        assert!(!marked(lapsed), "a lapse after a re-grab is not marked as the first release");
        assert_eq!(s.stats().hands[1].releases, 1, "only the first open sent a Release");
    }

    /// (Domain browser M2, B3) A member holding a ball stops being present (Travel): its hand lets go at once by its
    /// own `Release`, long before the claim would lapse (0.5 s), and its grasp starts open. The ball pit gives it no
    /// body, so this is the fallback: a member with one shows away instead, which lets go in the world
    /// (`travel_away_shows_the_body_idle_and_coming_back_clears_it`). Red with
    /// `take_presentation` not calling `release_held`: the ball stays held until the lease runs out.
    #[test]
    fn leaving_presence_lets_go_of_what_the_hands_hold() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let puppet = Puppet::default();
        puppet.set([0.0, 3.0, 0.0], false);
        let mut s = s.with_local(crate::world::DEV_MEMBER, [7; 32], Arc::new(puppet.clone()));
        let mut f = 0;
        run_frames(&mut s, &clock, &mut f, 120);
        let ball = top_ball(&slot.newest().expect("published"));
        let at = rig_at(&slot.newest().expect("published"), ball);
        let held = |v: &FrameView| v.object(ball).is_some_and(|o| o.held_by.is_some());
        puppet.set(at, false);
        run_frames(&mut s, &clock, &mut f, 3);
        puppet.set(at, true);
        run_frames(&mut s, &clock, &mut f, 20);
        assert!(held(&slot.newest().expect("published")), "held");
        let releases = s.stats().hands[1].releases;
        // Away: a slot of its own, no hands; the puppet's hand stays closed where it was, as a frozen hand would.
        let away = Arc::new(FrameSlot::new());
        s.take_presentation(Presentation {
            present: false,
            slot: away.clone(),
            hands: Arc::new(Puppet::default()),
            moves: Arc::new(pe_render::desktop_move::DesktopMoveFeed::default()),
            shown: Arc::new(crate::shown::DisplayLead::default()),
            status: Arc::new(pe_render::notices::StatusLine::default()),
            link_notes: Default::default(),
            dash_poses: Default::default(),
            desync_choice: Default::default(),
            meshes: Default::default(),
            lag: None,
            groups: None,
            resim: None,
            slow_frame: None,
        });
        assert_eq!(s.stats().hands[1].releases, releases + 1, "its own Release went out");
        let grasp = &s.local.as_ref().expect("local").grasp;
        assert_eq!((grasp.sent, grasp.grabbed), ([false; 2], [None; 2]), "the grasp starts open");
        run_frames(&mut s, &clock, &mut f, 5);
        assert!(away.newest().is_none(), "an away domain draws nothing");
        let latest = s.published.clone().expect("the sim's own latest view");
        assert!(!held(&latest), "let go within 5 frames, not at the lease's end");
    }

    /// No hands and no locomotion, as a domain connected in the background has ([`crate::session`]'s `Absent`).
    struct Gone;

    impl pe_seams::HandFeed for Gone {
        fn hand_at(&self, _: pe_seams::Hand, _: HostTime) -> Option<pe_seams::HandInput> {
            None
        }
    }

    impl pe_seams::MoveFeed for Gone {
        fn move_at(&self, _: HostTime) -> Option<MoveInput> {
            None
        }
    }

    /// Standing still on the plane, tracked: a Move a frame.
    struct Stand;

    impl pe_seams::MoveFeed for Stand {
        fn move_at(&self, at: HostTime) -> Option<MoveInput> {
            Some(MoveInput {
                sampled_at: at,
                stick: [0.0, 0.0],
                stick_yaw: 0.0,
                heading: 0,
                jumps: 0,
                head: pe_seams::RigPose { position: [0.0, 1.6, 0.0], orientation: [0.0, 0.0, 0.0, 1.0] },
                tracked: true,
            })
        }
    }

    /// A member alone on the plane, with a body: its sim (present as `present` says, fed `hands` and `moves`), its
    /// frame slot, its body and the clock.
    fn on_the_plane_with_a_body(
        present: bool,
        hands: Arc<dyn pe_seams::HandFeed>,
        moves: Arc<dyn pe_seams::MoveFeed>,
    ) -> (Sim, Arc<FrameSlot>, ObjectId, Arc<dyn FrameClock>) {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let mut world =
            pe_world::preset::plane_on(pe_world::preset::m1_line(), 7, pe_world::BlobStore::default(), Pos::ORIGIN);
        let spawn = world.join_spawn();
        let all = pe_world::perm::ADMIN | pe_world::perm::EDIT | pe_world::perm::AGENT;
        world.admit(pe_world::preset::m1_line(), me, all, Frame(0), spawn).expect("admitted");
        let body = world.body_of(me).expect("the plane gives me a body");
        let mut config = crate::genesis::replica_config(&crate::genesis::settings(), RATE, clock.clone());
        config.local = Some(me);
        let pw = crate::fault::FaultWorld::new(pe_replica::PeWorld::new(world, pe_seams::DomainId(0)), None);
        let replica = pe_replica::ReplicaImpl::new(pw, config).expect("a replica").with_runner(runner());
        let slot = Arc::new(FrameSlot::new());
        let agree = Box::new(SoloAgreement::new(LineId::origin()));
        let s = Sim::new(agree, Box::new(replica), clock.clone(), slot.clone(), Budget::new(RATE))
            .with_local(me, [7; 32], hands)
            .with_moves(moves)
            .with_present(present);
        (s, slot, body, clock)
    }

    /// Whether `body`'s `Player.away` is set in `s`'s world (world-model.md 8.2).
    fn shows_away(s: &Sim, body: ObjectId) -> bool {
        let w = s.world().expect("the world");
        let away = w.fields(body, "Player").and_then(|f| f.into_iter().find(|(k, _)| k == "away"));
        matches!(away, Some((_, pe_world::Value::Bool(true))))
    }

    /// A presentation as the session's manager makes it: `present`, fed `hands` and `moves`, drawing into `slot`.
    fn presentation_of(
        present: bool,
        slot: Arc<FrameSlot>,
        hands: Arc<dyn pe_seams::HandFeed>,
        moves: Arc<dyn pe_seams::MoveFeed>,
    ) -> Presentation {
        Presentation {
            present,
            slot,
            hands,
            moves,
            shown: Arc::new(crate::shown::DisplayLead::default()),
            status: Arc::new(pe_render::notices::StatusLine::default()),
            link_notes: Default::default(),
            dash_poses: Default::default(),
            desync_choice: Default::default(),
            meshes: Default::default(),
            lag: None,
            groups: None,
            resim: None,
            slow_frame: None,
        }
    }

    /// (Domain browser M2, B3) Travel shows this member's body idle where it travelled from (`Input::Away`, one entry,
    /// world-model.md 8.2), and coming back clears it with the first Move. Red with no `Away` sent: the body never
    /// shows away.
    #[test]
    fn travel_away_shows_the_body_idle_and_coming_back_clears_it() {
        let hands: Arc<dyn pe_seams::HandFeed> = Arc::new(StillHands([0.0, 1.2, -0.4]));
        let (mut s, slot, body, clock) = on_the_plane_with_a_body(true, hands.clone(), Arc::new(Stand));
        let mut f = 0;
        run_frames(&mut s, &clock, &mut f, 60);
        assert!(!shows_away(&s, body), "present: not away");
        s.take_presentation(presentation_of(false, Arc::new(FrameSlot::new()), Arc::new(Gone), Arc::new(Gone)));
        run_frames(&mut s, &clock, &mut f, 10);
        assert!(shows_away(&s, body), "away: the body shows idle");
        assert_eq!(s.stats().aways, 1, "one Away entry");
        run_frames(&mut s, &clock, &mut f, 60);
        assert_eq!(s.stats().aways, 1, "and only one while away");
        assert!(shows_away(&s, body), "and it stays idle");
        s.take_presentation(presentation_of(true, slot, hands, Arc::new(Stand)));
        run_frames(&mut s, &clock, &mut f, 10);
        assert!(!shows_away(&s, body), "back: the first Move clears it");
    }

    /// (B3; @engine-architect's Low) An `Away` agreement voids (late on a bad link, or a fork) goes again while the
    /// member is still away, at a new stamp: the body shows idle again. Red with the void ignored: no second `Away`.
    #[test]
    fn a_voided_away_goes_again() {
        let (mut s, _slot, body, clock) = on_the_plane_with_a_body(false, Arc::new(Gone), Arc::new(Gone));
        let mut f = 0;
        run_frames(&mut s, &clock, &mut f, 60);
        assert_eq!(s.stats().aways, 1, "one Away entry");
        let entry = s.away_entry.expect("its entry");
        let cut = CutRef { line: LineId::origin(), height: 1, frame: Frame(f) };
        let me = s.local_member().expect("a local member");
        s.count_voids(&[AgreeEvent::Voided { entry, author: me, reason: pe_seams::VoidReason::Late, cut }]);
        run_frames(&mut s, &clock, &mut f, 10);
        assert_eq!(s.stats().aways, 2, "the Away went again");
        assert_ne!(s.away_entry, Some(entry), "as a new entry");
        assert!(shows_away(&s, body), "the body shows idle");
    }

    /// (B3) A domain connected in the background from its start (a Connect) shows this member's body idle there once
    /// it has one, with one `Away` entry. Red with no `Away` sent.
    #[test]
    fn a_domain_connected_in_the_background_shows_the_body_idle_from_its_start() {
        let (mut s, _slot, body, clock) = on_the_plane_with_a_body(false, Arc::new(Gone), Arc::new(Gone));
        let mut f = 0;
        run_frames(&mut s, &clock, &mut f, 60);
        assert!(shows_away(&s, body), "the body shows idle");
        assert_eq!(s.stats().aways, 1, "one Away entry");
    }

    /// (Domain browser M2, B8) Travel causes no rollback, alone in a domain: a member drawn at a 46 ms display lead
    /// (its stamps a frame ahead) travels away, where no lead is recorded and its stamps fall back to the present, and
    /// then back, where the lead steps them ahead again; edits go in every third frame throughout. No stamp steps down
    /// and nothing rolls back (plan B2's stamping: `shown_floor` holds the stamp as the lead goes, and becoming present
    /// only moves it ahead).
    #[test]
    fn travel_away_and_back_alone_never_rolls_back() {
        use crate::api::{Facts, Ports};
        use pe_api::queue::Submission;
        use pe_world::edit::{Actor, Op, Target, Transaction};
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
        let genesis = crate::api::snapshot_of(&*replica).expect("a pe-world replica");
        let facts = Facts { world_name: "Pit".into(), line: LineId::origin(), rate: RATE, me: Some(me) };
        let ports = Ports::new(genesis, facts, || {});
        let (s, slot) = with_replica(replica, clock.clone(), Budget::new(RATE));
        let lead = Arc::new(crate::shown::DisplayLead::default());
        let hands: Arc<dyn pe_seams::HandFeed> = Arc::new(StillHands([0.0, 1.0, -0.4]));
        let mut s = s.with_local(me, [7; 32], hands.clone()).with_api(ports.clone()).with_shown(lead.clone());
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }],
            blobs: vec![],
        };
        let presentation = |present: bool, slot: Arc<FrameSlot>, shown: Arc<crate::shown::DisplayLead>| Presentation {
            present,
            slot,
            hands: hands.clone(),
            moves: Arc::new(pe_render::desktop_move::DesktopMoveFeed::default()),
            shown,
            status: Arc::new(pe_render::notices::StatusLine::default()),
            link_notes: Default::default(),
            dash_poses: Default::default(),
            desync_choice: Default::default(),
            meshes: Default::default(),
            lag: None,
            groups: None,
            resim: None,
            slow_frame: None,
        };
        let mut f = 0;
        let mut stamps = Vec::new();
        let mut run = |s: &mut Sim, f: &mut u64, frames: u64, record: bool| {
            for k in 0..frames {
                if record {
                    lead.record(clock.host_time_of(Frame(*f + 1)), 46_000_000);
                }
                if k % 3 == 0 {
                    let _ = ports.queue.submit(Submission { tx: tx.clone(), base: *f });
                }
                run_frames(s, &clock, f, 1);
                stamps.push(s.local.as_ref().expect("local").chain.last_stamp());
            }
        };
        run_frames(&mut s, &clock, &mut f, 30);
        run(&mut s, &mut f, 120, true);
        assert_eq!(s.stats().shown_ahead, 1, "drawn a frame ahead");
        // Away: no display lead is recorded there.
        s.take_presentation(presentation(false, Arc::new(FrameSlot::new()), Arc::new(Default::default())));
        run(&mut s, &mut f, 240, false);
        assert_eq!(s.stats().shown_ahead, 0, "away, at the present");
        // Back: the same lead again.
        s.take_presentation(presentation(true, slot.clone(), lead.clone()));
        run(&mut s, &mut f, 120, true);
        assert_eq!(s.stats().shown_ahead, 1, "drawn a frame ahead again");
        assert!(stamps.windows(2).all(|w| w[0] <= w[1]), "stamps never step down: {stamps:?}");
        assert!(s.stats().edits >= 100, "the edits went in: {}", s.stats().edits);
        assert_eq!(s.stats().phases.rollbacks, 0, "alone, travel never rolls back: {:?}", s.stats().phases);
    }

    /// B's shown present (app.md 3, [`crate::shown`]): while the XR thread records display times, the replica runs to
    /// the last frame that ends by the newest (the newest hand sample's time), and this member's hand entries are
    /// stamped there. With none for two seconds it falls back to the present, and no stamp ever steps down.
    #[test]
    fn a_display_lead_runs_the_shown_present_ahead_and_stamps_there() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let puppet = Puppet::default();
        puppet.set([0.0, 3.0, 0.0], false);
        let lead = Arc::new(crate::shown::DisplayLead::default());
        let mut s = s.with_local(crate::world::DEV_MEMBER, [7; 32], Arc::new(puppet)).with_shown(lead.clone());
        let mut f = 0;
        run_frames(&mut s, &clock, &mut f, 60);
        let behind = f as i64 - slot.newest().expect("published").frame.0 as i64;
        assert_eq!(s.stats().shown_ahead, 0, "no headset: the present");
        let mut stamps = Vec::new();
        for _ in 0..60 {
            lead.record(clock.host_time_of(Frame(f + 1)), 46_000_000);
            run_frames(&mut s, &clock, &mut f, 1);
            stamps.push(s.local.as_ref().expect("local").chain.last_stamp());
        }
        // The newest sample is 46 ms past the tick's frame start, 2.76 periods at 60 Hz: frame p + 1 is the last that
        // ends by it (p + 2's start is 33.3 ms in), so the shown present is one frame ahead, with no hand forecast.
        assert_eq!((s.stats().shown_ahead, s.stats().largest_shown_ahead), (1, 1));
        let v = slot.newest().expect("published");
        assert_eq!(f as i64 - v.frame.0 as i64, behind - 1, "the replica runs 1 frame further ahead");
        assert_eq!(stamps.last().copied().flatten(), Some(Frame(f + 1)), "and the hands are stamped there");
        // The headset off: no lead after two seconds, the present again, and the stamps never step down.
        for _ in 0..150 {
            run_frames(&mut s, &clock, &mut f, 1);
            stamps.push(s.local.as_ref().expect("local").chain.last_stamp());
        }
        assert_eq!(s.stats().shown_ahead, 0);
        assert!(stamps.windows(2).all(|w| w[0] <= w[1]), "stamps never step down: {stamps:?}");
        assert_eq!(stamps.last().copied().flatten(), Some(Frame(f)), "back at the present");
    }

    /// Solo, nothing rolls back (@item:primordial-engine/remove-the-hand-pose-lookahead-and-avoid-solo-ro; the user's
    /// direction of 2026-11-27): while the display lead falls and jitters, the shown present holds or steps back, and an
    /// edit made then never lands in a frame already simulated. The host's solo stretch of 11-27 rolled back "alone,
    /// stepped again 1-4 frames back", each for its own edit; here the lead drops from 46 ms to 5 ms, then jitters,
    /// with an edit every third frame. On the code before, one rollback.
    #[test]
    fn solo_a_falling_display_lead_never_rolls_back() {
        use crate::api::{Facts, Ports};
        use pe_api::queue::Submission;
        use pe_world::edit::{Actor, Op, Target, Transaction};
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, clock.clone(), runner()).expect("pit");
        let genesis = crate::api::snapshot_of(&*replica).expect("a pe-world replica");
        let facts = Facts { world_name: "Pit".into(), line: LineId::origin(), rate: RATE, me: Some(me) };
        let ports = Ports::new(genesis, facts, || {});
        let (s, _slot) = with_replica(replica, clock.clone(), Budget::new(RATE));
        let lead = Arc::new(crate::shown::DisplayLead::default());
        // Still hands, as while pressing a menu button: the spawns of 11-27 were each an Edit with the hands' Inputs.
        let mut s = s
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
            .with_api(ports.clone())
            .with_shown(lead.clone());
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }],
            blobs: vec![],
        };
        let mut f = 0;
        run_frames(&mut s, &clock, &mut f, 30);
        for k in 0..600u64 {
            let ms = match k {
                0..200 => 46,
                200..400 => 5,
                _ => [5, 30, 12, 46, 8][(k % 5) as usize],
            };
            lead.record(clock.host_time_of(Frame(f + 1)), ms * 1_000_000);
            if k % 3 == 0 {
                let _ = ports.queue.submit(Submission { tx: tx.clone(), base: f });
            }
            run_frames(&mut s, &clock, &mut f, 1);
            for line in s.take_notices().iter().filter(|l| l.starts_with("rollback")) {
                println!("k {k}, lead {ms} ms, shown ahead {}: {line}", s.stats().shown_ahead);
            }
        }
        assert!(s.stats().largest_shown_ahead >= 1, "it did run ahead: {}", s.stats().largest_shown_ahead);
        assert!(s.stats().edits >= 100, "the edits went in: {}", s.stats().edits);
        assert_eq!(s.stats().phases.rollbacks, 0, "solo, never a rollback: {:?}", s.stats().phases);
    }

    /// B's acceptance test (@item:primordial-engine/vr-run-the-local-simulation-at-the-moment-the-he; the user's: "ideally ... zero jumps in a singleplayer session"): one member in the ball pit, its hand forecast
    /// perfectly (the pose at any time from the script) and its grasp read at the real present only, never ahead; the
    /// display drawn at a 46 ms display lead under Shown, at 144 Hz. The hand picks up the top ball, lifts it, swings it
    /// at 4 m/s (25 m/s² up and down) and opens at the peak. The simulation runs only to the newest hand sample, so the
    /// display draws up to about a simulation period and a display period past the newest view, extrapolating there
    /// (@item:primordial-engine/remove-the-hand-pose-lookahead-and-avoid-solo-ro): still no correction, no
    /// extrapolation miss and no cue, and the ball leaves the drawn hand within 4 cm (3.2 cm measured at the launch's
    /// 3.8 m/s; 17 cm before B). Printed: the launch speed against the hand's peak and against its speed when the
    /// simulation let go, which is the shown lead after the real opening (a grasp is never predicted).
    #[test]
    fn solo_play_on_the_shown_present_never_corrects_or_cues() {
        use std::sync::atomic::AtomicI64;
        type Path = dyn Fn(f64) -> [f32; 3] + Send + Sync;
        #[derive(Clone)]
        struct Scripted {
            path: Arc<Path>,
            velocity: Arc<Path>,
            closed: Arc<dyn Fn(f64) -> bool + Send + Sync>,
            now: Arc<AtomicI64>,
        }
        impl pe_seams::HandFeed for Scripted {
            fn hand_at(&self, hand: pe_seams::Hand, at: HostTime) -> Option<pe_seams::HandInput> {
                if hand != pe_seams::Hand::Right {
                    return None;
                }
                let closed = (self.closed)(self.now.load(Ordering::Relaxed) as f64 / 1e9);
                Some(pe_seams::HandInput {
                    hand,
                    source: pe_seams::HandSource::Tracked,
                    sampled_at: at,
                    tracked: true,
                    pose: pe_seams::RigPose {
                        position: (self.path)(at.0 as f64 / 1e9),
                        orientation: [0.0, 0.0, 0.0, 1.0],
                    },
                    linear_velocity: Some((self.velocity)(at.0 as f64 / 1e9)),
                    angular_velocity: Some([0.0; 3]),
                    grip: if closed { 1.0 } else { 0.0 },
                    closed,
                    discontinuity: 0,
                    fingers: None,
                })
            }
        }
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        // Settle the pit with no hand, then script the throw from the top ball.
        let mut sim = s;
        let mut f = 0;
        run_frames(&mut sim, &clock, &mut f, 120);
        let v = slot.newest().expect("published");
        let ball = top_ball(&v);
        let at = rig_at(&v, ball);
        let t0 = clock.host_time_of(Frame(f)).0 as f64 / 1e9;
        let (t_grab, t_lift, t_swing) = (t0 + 0.3, t0 + 0.6, t0 + 1.0);
        let (a, ramp) = (25.0_f64, 0.16_f64);
        let dir: f32 = if at[0] > 0.0 { -1.0 } else { 1.0 };
        let t_open = t_swing + ramp;
        let along = move |t: f64| -> f64 {
            let u = (t - t_swing).clamp(0.0, 2.0 * ramp);
            if u < ramp {
                0.5 * a * u * u
            } else {
                0.5 * a * ramp * ramp + a * ramp * (u - ramp) - 0.5 * a * (u - ramp).powi(2)
            }
        };
        let hand_speed = move |t: f64| -> f64 {
            let u = (t - t_swing).clamp(0.0, 2.0 * ramp);
            if u < ramp { a * u } else { a * (2.0 * ramp - u) }
        };
        let path: Arc<Path> = Arc::new(move |t: f64| {
            let lift = 0.4 * ((t - t_lift) / 0.4).clamp(0.0, 1.0) as f32;
            [at[0] + dir * along(t) as f32, at[1] + lift, at[2]]
        });
        let velocity: Arc<Path> = Arc::new(move |t: f64| {
            let lifting = if (t_lift..t_lift + 0.4).contains(&t) { 1.0 } else { 0.0 };
            [dir * hand_speed(t) as f32, lifting, 0.0]
        });
        let now = Arc::new(AtomicI64::new(0));
        let hand = Scripted {
            path: path.clone(),
            velocity,
            closed: Arc::new(move |t| t >= t_grab && t < t_open),
            now: now.clone(),
        };
        let lead = Arc::new(crate::shown::DisplayLead::default());
        let mut sim = sim.with_local(crate::world::DEV_MEMBER, [7; 32], Arc::new(hand)).with_shown(lead.clone());
        let mut layer = pe_render::display::DisplayLayer::new(pe_render::display::DisplaySettings {
            drawn_time: pe_render::drawn_time::DrawnTime::shown(Duration::ZERO, RATE.hz()),
            ..Default::default()
        });
        let display_lead = 46_000_000_i64;
        let (mut released, mut launched) = (None::<f64>, None::<f64>);
        let mut next_tick = clock.host_time_of(Frame(f + 1));
        let start = clock.host_time_of(Frame(f));
        for k in 0..(2.4 * 144.0) as i64 {
            let t = HostTime(start.0 + k * 1_000_000_000 / 144);
            while next_tick <= t {
                now.store(next_tick.0, Ordering::Relaxed);
                f += 1;
                sim.tick(next_tick).expect("ticked");
                next_tick = clock.host_time_of(Frame(f + 1));
            }
            lead.record(t, display_lead);
            let batch = slot.take();
            let Some(newest) = batch.views.last().cloned().or_else(|| slot.newest()) else { continue };
            for v in batch.views.iter().take(batch.views.len().saturating_sub(1)) {
                layer.take(v, HostTime(t.0 + display_lead), &[]);
            }
            for v in &batch.views {
                if let Some(o) = v.object(ball)
                    && released.is_none()
                    && v.frame.0 > 0
                    && o.held_by.is_none()
                    && o.flags.contains(ViewFlags::RELEASED_LOCAL)
                {
                    released = Some(clock.host_time_of(v.frame).0 as f64 / 1e9);
                    let [x, y, z] = o.linear_velocity;
                    launched = Some(f64::from((x * x + y * y + z * z).sqrt()));
                }
            }
            let shown = HostTime(t.0 + display_lead);
            let drawn_hand = pe_render::DisplayHand {
                pose: pe_seams::RigPose { position: path(shown.0 as f64 / 1e9), orientation: [0.0, 0.0, 0.0, 1.0] },
                joints: None,
                grip: None,
            };
            let local = pe_render::LocalPresentation { display_time: shown, hands: [None, Some(drawn_hand)] };
            layer.frame(pe_render::display::FrameInput {
                view: &newest,
                display_time: shown,
                volumes: &[],
                local: &local,
            });
            if k == 36 {
                // The first quarter second: the headset's first frames, drawn before the simulation has their lead and
                // runs ahead (the start of any XR session). From here on every frame counts.
                let _ = layer.take_counters();
            }
        }
        let c = layer.counters();
        let (released, launched) = (released.expect("let go"), launched.expect("a launch speed"));
        println!(
            "B solo: corrections {}, extrapolation misses {}, cues {}, past the newest {}, hand-offs {}, gap {:.4} m; \
             launch {launched:.2} m/s against a {:.2} m/s peak and {:.2} m/s where the simulation let go, {:.0} ms \
             after the real opening",
            c.corrections,
            c.extrapolation_misses,
            c.cues,
            c.drawn_past_newest,
            c.hand_offs,
            c.hand_off_gap_max,
            hand_speed(t_open),
            hand_speed(released),
            (released - t_open) * 1e3
        );
        assert_eq!((c.corrections, c.extrapolation_misses, c.cues), (0, 0, 0), "{c:?}");
        assert!(c.drawn_past_newest > 0, "drawn past the newest view, by design now: {c:?}");
        assert_eq!(c.hand_offs, 1, "{c:?}");
        assert!(c.hand_off_gap_max < 0.04, "the ball leaves the drawn hand near it: {} m", c.hand_off_gap_max);
        // The grasp is read now, never forecast, so the simulation lets go the shown lead after the real opening, on a
        // hand already slowing. The throw carries the velocity the hand had at the opening, read at the first tick
        // after it (the weak-throw fix, world-model.md 8.1), so the ball leaves at that speed, within a few percent
        // (one frame's gravity on top), not at the slowed hand's.
        let opened = (t_open * 60.0).ceil() / 60.0;
        assert!(
            (launched - hand_speed(opened)).abs() < 0.03 * hand_speed(t_open),
            "left at the opening's {:.2} m/s: {launched}",
            hand_speed(opened)
        );
        assert_eq!(sim.stats().hands[1].throws, 1, "the opening went as a throw");
    }

    /// The hard stop, solo (@item:primordial-engine/remove-the-hand-pose-lookahead-and-avoid-solo-ro): the headset puts
    /// each hand sample in pe-xr's ring at its display time, 46 ms ahead, as the XR thread does. A hand sweeps at 3 m/s
    /// and stops dead. The simulation reads every hand inside the ring, never past its newest sample, so pe-xr never
    /// forecasts a pose, nothing rolls back, and the simulated hand doesn't overshoot the stop (with the old run-ahead
    /// it read about 40 ms past the newest sample and overshot by that times the speed).
    #[test]
    fn solo_a_hard_stop_reads_no_forecast_hand_and_does_not_overshoot() {
        use pe_seams::{Hand, HandInput, HandSource, RigPose};
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (sim, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let ring = Arc::new(pe_xr::ring::HandRing::new(pe_xr::ring::DEFAULT_WINDOW_NS, 1_000_000_000 / 144));
        let lead = Arc::new(crate::shown::DisplayLead::default());
        let me = crate::world::DEV_MEMBER;
        let mut sim = sim.with_local(me, [7; 32], ring.clone()).with_shown(lead.clone());
        let display_lead = 46_000_000_i64;
        let (speed, t_start, t_stop) = (3.0_f64, 0.5_f64, 0.7_f64);
        let x_at = move |t: f64| -0.6 + speed * (t.clamp(t_start, t_stop) - t_start);
        let push = |at: HostTime| {
            let t = at.0 as f64 / 1e9;
            let moving = (t_start..t_stop).contains(&t);
            for (hand, dx) in [(Hand::Left, -0.3_f32), (Hand::Right, 0.0)] {
                ring.push(HandInput {
                    hand,
                    source: HandSource::Tracked,
                    sampled_at: at,
                    tracked: true,
                    pose: RigPose { position: [x_at(t) as f32 + dx, 2.0, -0.4], orientation: [0.0, 0.0, 0.0, 1.0] },
                    linear_velocity: Some([if moving { speed as f32 } else { 0.0 }, 0.0, 0.0]),
                    angular_velocity: Some([0.0; 3]),
                    grip: 0.0,
                    closed: false,
                    discontinuity: 0,
                    fingers: None,
                });
            }
        };
        let mut f = 0;
        let mut next_tick = clock.host_time_of(Frame(1));
        let mut right = None;
        let mut most_x = f32::MIN;
        for k in 0..(1.2 * 144.0) as i64 {
            let t = HostTime(k * 1_000_000_000 / 144);
            // The XR thread: locate both hands for the display time, then record that time (vr.rs's order).
            push(HostTime(t.0 + display_lead));
            lead.record(t, display_lead);
            while next_tick <= t {
                f += 1;
                sim.tick(next_tick).expect("ticked");
                next_tick = clock.host_time_of(Frame(f + 1));
            }
            for v in slot.take().views {
                let id = *right.get_or_insert_with(|| {
                    v.objects.iter().find(|o| o.hand_of == Some((me, Hand::Right))).expect("my right hand").id
                });
                if clock.host_time_of(v.frame).0 as f64 / 1e9 > t_stop {
                    most_x = most_x.max(rig_at(&v, id)[0]);
                }
            }
        }
        let c = &ring.counters;
        let (extrapolated, clamped) =
            (c.extrapolated.load(Ordering::Relaxed), c.extrapolation_clamped.load(Ordering::Relaxed));
        let overshoot = most_x - x_at(t_stop) as f32;
        println!(
            "hard stop: {} ring reads, {extrapolated} extrapolated ({clamped} clamped), largest shown ahead {}, rollbacks {}, overshoot {:.1} cm",
            c.sample_age.count(),
            sim.stats().largest_shown_ahead,
            sim.stats().phases.rollbacks,
            overshoot * 100.0
        );
        assert_eq!(extrapolated, 0, "every hand read lies inside the ring");
        assert_eq!(sim.stats().phases.rollbacks, 0, "solo, never a rollback");
        assert!(sim.stats().largest_shown_ahead >= 1, "it did run ahead of the present");
        assert!(overshoot < 0.02, "the simulated hand stops where the real one did: {:.1} cm past", overshoot * 100.0);
    }

    /// A ball passed from the left hand to the right stays in the right when the left opens at once (@design-reviewer's
    /// Medium on 82644261). pe-world's `Release` ends the member's claim whichever hand holds it, so the left's open
    /// must not release what the right just took, though the present world may not show the pass yet.
    #[test]
    fn a_ball_passed_from_hand_to_hand_stays_held_when_the_first_hand_opens() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let puppet = Puppet::default();
        puppet.set_hand(0, [0.0, 3.0, 0.0], false);
        puppet.set_hand(1, [0.3, 3.0, 0.0], false);
        let me = crate::world::DEV_MEMBER;
        let mut s = s.with_local(me, [7; 32], Arc::new(puppet.clone()));
        let mut f = 0;
        run_frames(&mut s, &clock, &mut f, 120);
        let v = slot.newest().expect("published");
        let ball = top_ball(&v);
        let hand_of = |side| v.objects.iter().find(|o| o.hand_of == Some((me, side))).expect("my hand").id;
        let (left, right) = (hand_of(pe_seams::Hand::Left), hand_of(pe_seams::Hand::Right));
        let at = rig_at(&v, ball);
        puppet.set_hand(0, at, false);
        run_frames(&mut s, &clock, &mut f, 3);
        puppet.set_hand(0, at, true);
        run_frames(&mut s, &clock, &mut f, 10);
        let claim = |s: &Sim| crate::api::snapshot_of(&*s.replica).expect("a world").claim(ball);
        assert_eq!(claim(&s).map(|c| c.hand), Some(left), "the left hand holds it");
        for k in 1..=30 {
            puppet.set_hand(0, [at[0], at[1] + 0.01 * k as f32, at[2]], true);
            run_frames(&mut s, &clock, &mut f, 1);
        }
        run_frames(&mut s, &clock, &mut f, 10);
        let up = [at[0], at[1] + 0.3, at[2]];
        // The right hand comes to the ball and closes on it, and the left opens on the next frame.
        puppet.set_hand(1, up, false);
        run_frames(&mut s, &clock, &mut f, 2);
        puppet.set_hand(1, up, true);
        run_frames(&mut s, &clock, &mut f, 1);
        puppet.set_hand(0, up, false);
        run_frames(&mut s, &clock, &mut f, 30);
        assert_eq!(claim(&s).map(|c| c.hand), Some(right), "the right hand holds it");
        let now = rig_at(&slot.newest().expect("published"), ball);
        let off: Vec<f32> = (0..3).map(|i| now[i] - up[i]).collect();
        assert!(off.iter().all(|d| d.abs() < 0.08), "still in the hand, not dropped: {off:?} off");
        let (l, r) = (&s.stats().hands[0], &s.stats().hands[1]);
        assert_eq!((l.closes, l.opens, l.grabs, l.releases), (1, 1, 1, 0), "the left's open released nothing: {l:?}");
        assert_eq!((r.closes, r.grabs, r.grabs_applied), (1, 1, 1), "{r:?}");
    }

    /// Two members close on one ball in the same frame, over the in-process network (world-model.md 7.2: the first in
    /// the agreed order wins): neither machine's pick can see the other's grab yet, so both send one. One is applied
    /// and the other refused `Held` by the winner, both machines agree who holds the ball, and the loser's end line
    /// counts the refusal by its reason.
    #[test]
    fn two_members_closing_on_one_ball_in_one_frame_one_holds_it_and_the_other_is_refused_held() {
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let mut sims = Vec::new();
        for i in 0..2 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let slot = Arc::new(FrameSlot::new());
            let puppet = Puppet::default();
            puppet.set([0.0, 3.0, 0.4 * i as f32], false);
            let sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), Arc::new(puppet.clone()))
                .with_transport(Box::new(Port::new(me, hub.clone())), None);
            sims.push((sim, slot, me, puppet));
        }
        let mut f = 0;
        let mut run = |sims: &mut Vec<(Sim, Arc<FrameSlot>, MemberKey, Puppet)>, n: u64| {
            for _ in 0..n {
                f += 1;
                let now = clock.host_time_of(Frame(f));
                hub.now.store(now.0, Ordering::SeqCst);
                for (s, ..) in sims.iter_mut() {
                    s.tick(now).expect("ticked");
                }
            }
        };
        run(&mut sims, 120);
        let v = sims[0].1.newest().expect("published");
        let ball = top_ball(&v);
        let at = rig_at(&v, ball);
        assert_eq!(top_ball(&sims[1].1.newest().expect("published")), ball, "one world");
        for (.., puppet) in &sims {
            puppet.set(at, false);
        }
        run(&mut sims, 3);
        for (.., puppet) in &sims {
            puppet.set(at, true);
        }
        run(&mut sims, 120);
        let claims: Vec<_> = sims
            .iter()
            .map(|(s, ..)| crate::api::snapshot_of(&*s.replica).expect("a world").claim(ball).map(|c| c.member))
            .collect();
        let winner = claims[0].expect("held");
        assert_eq!(claims[1], Some(winner), "both machines agree who holds it");
        for (s, slot, me, _) in &sims {
            let h = &s.stats().hands[1];
            assert_eq!((h.closes, h.grabs), (1, 1), "{me:?}: one close, one grab sent: {h:?}");
            let held = slot.newest().expect("published").objects.iter().find(|o| o.id == ball).expect("ball").held_by;
            assert_eq!(held.map(|h| h.member), Some(winner), "{me:?} sees the winner holding it");
            if *me == winner {
                assert_eq!((h.grabs_applied, h.grabs_refused.len()), (1, 0), "the winner's: {h:?}");
            } else {
                assert_eq!(h.grabs_applied, 0, "the loser's: {h:?}");
                assert_eq!(h.grabs_refused.get("Held"), Some(&1), "the loser's, refused Held: {h:?}");
            }
        }
    }

    /// The dash's pose for others (crate::dash_pose): one member's open dash reaches the other on the Pose lane,
    /// routed rather than counted unrouted, and its close takes it away there.
    #[test]
    fn an_open_dash_s_pose_reaches_the_other_member_and_its_close_takes_it_away() {
        use crate::dash_pose::{DashPose, DashPoses};
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let mut sims = Vec::new();
        for i in 0..2 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let poses = DashPoses::default();
            let sim = Sim::new(Box::new(node), replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), Arc::new(Puppet::default()))
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_dash_poses(poses.clone());
            sims.push((sim, poses, me));
        }
        let mut f = 0;
        let mut run = |sims: &mut Vec<(Sim, DashPoses, MemberKey)>, n: u64| {
            let mut now = HostTime(0);
            for _ in 0..n {
                f += 1;
                now = clock.host_time_of(Frame(f));
                hub.now.store(now.0, Ordering::SeqCst);
                for (s, ..) in sims.iter_mut() {
                    s.tick(now).expect("ticked");
                }
            }
            now
        };
        let now = run(&mut sims, 30);
        let open = DashPose {
            at: Pos::ORIGIN.checked_add(pe_seams::Offset([0.0, 1.1, -0.6])).unwrap(),
            yaw: 0.0,
            window: false,
        };
        sims[0].1.set_mine(Some(open), now);
        let now = run(&mut sims, 5);
        let a = sims[0].2;
        assert_eq!(sims[1].1.theirs(now), vec![(a, open)], "the other member has it");
        assert_eq!(sims[0].1.theirs(now), vec![], "and no one else's");
        assert_eq!(sims[1].0.stats().unrouted, 0, "routed, not dropped");
        sims[0].1.set_mine(None, now);
        let now = run(&mut sims, 5);
        assert_eq!(sims[1].1.theirs(now), vec![], "closed");
    }

    /// B with mixed leads (@item:primordial-engine/vr-run-the-local-simulation-at-the-moment-the-he; the user accepts
    /// the asymmetry, to be measured): two members on a 20 ms one-way link close on one ball at the same
    /// real moment, with neither, one (VR beside a desktop) or both running the shown present 46 ms ahead. Each time
    /// both machines agree who holds it and on the world. Printed per mix: the winner, and each member's deepest
    /// rollback and frames re-simulated, which show who pays for the lead.
    #[test]
    fn mixed_display_leads_agree_on_the_race_and_the_world() {
        type Member = (Sim, Arc<FrameSlot>, MemberKey, Puppet, Arc<crate::shown::DisplayLead>);
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        for leads in [[false, false], [true, false], [true, true]] {
            let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
            let keys = TestKeys::new(11, 2);
            let members = keys.sorted_keys();
            let line = pe_world::preset::m1_line();
            let hub = Hub::default();
            {
                let mut d = hub.delay.lock().expect("the delays");
                d.insert((keys.key(0), keys.key(1)), 20_000_000);
                d.insert((keys.key(1), keys.key(0)), 20_000_000);
            }
            let mut sims = Vec::new();
            for i in 0..2 {
                let me = keys.key(i);
                let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
                let config = crate::genesis::world_node(line, members.clone(), genesis);
                let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
                let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
                let replica =
                    crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
                let slot = Arc::new(FrameSlot::new());
                let puppet = Puppet::default();
                puppet.set([0.0, 3.0, 0.4 * i as f32], false);
                let lead = Arc::new(crate::shown::DisplayLead::default());
                let sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), Budget::new(RATE))
                    .with_local(me, keys.nonce(i, 0), Arc::new(puppet.clone()))
                    .with_transport(Box::new(Port::new(me, hub.clone())), None)
                    .with_shown(lead.clone());
                sims.push((sim, slot, me, puppet, lead));
            }
            let mut f = 0;
            let mut run = |sims: &mut Vec<Member>, n: u64| {
                for _ in 0..n {
                    f += 1;
                    let now = clock.host_time_of(Frame(f));
                    hub.now.store(now.0, Ordering::SeqCst);
                    for (k, (s, .., lead)) in sims.iter_mut().enumerate() {
                        if leads[k] {
                            lead.record(now, 46_000_000);
                        }
                        s.tick(now).expect("ticked");
                    }
                }
            };
            run(&mut sims, 120);
            let v = sims[0].1.newest().expect("published");
            let ball = top_ball(&v);
            let at = rig_at(&v, ball);
            for (.., puppet, _) in &sims {
                puppet.set(at, false);
            }
            run(&mut sims, 3);
            for (.., puppet, _) in &sims {
                puppet.set(at, true);
            }
            run(&mut sims, 120);
            let claims: Vec<_> = sims
                .iter()
                .map(|(s, ..)| crate::api::snapshot_of(&*s.replica).expect("a world").claim(ball).map(|c| c.member))
                .collect();
            let winner = claims[0].expect("held");
            assert_eq!(claims[1], Some(winner), "{leads:?}: both machines agree who holds it");
            let roots: Vec<_> = sims.iter().map(|(_, slot, ..)| slot.newest().expect("published")).collect();
            // One world: agreement compares both machines' roots at every cut, and both finalized with no split.
            for (s, ..) in &sims {
                let st = s.stats();
                assert!(
                    st.settled.is_some_and(|h| h.0 > 0) && st.desync_episodes == 0,
                    "{leads:?}: settled {:?}, desync episodes {}",
                    st.settled,
                    st.desync_episodes
                );
            }
            // The run's deepest rollback (a view's own is since the view before it) and the frames re-simulated.
            let counters: Vec<_> = sims
                .iter()
                .zip(&roots)
                .map(|((s, ..), v)| (s.stats().deepest_rollback, v.counters.frames_resimulated))
                .collect();
            println!(
                "leads {leads:?} (true = 46 ms ahead): winner member {} (the {}); deepest rollback / frames re-simulated: \
                 member 0 {:?}, member 1 {:?}; shown ahead {} and {} frames",
                usize::from(winner == sims[1].2),
                if leads[0] != leads[1] {
                    if (winner == sims[0].2) == leads[0] { "member ahead" } else { "member at the present" }
                } else {
                    "tie broken by agreement's order"
                },
                counters[0],
                counters[1],
                sims[0].0.stats().largest_shown_ahead,
                sims[1].0.stats().largest_shown_ahead
            );
        }
    }

    /// Each final cut a run saw, by height: its frame, a digest of its heads and its root.
    type FinalCuts = BTreeMap<u64, (Frame, u64, pe_seams::Hash)>;

    /// Two runs' roots where both finalized the same cut (frame and heads) at a height. A different cut roots different
    /// entries, so its root may differ (two runs timed differently can cut differently), and isn't compared. `Ok`: how
    /// many were compared; `Err`: the first height whose same cut has two roots.
    fn same_cut_roots(a: &FinalCuts, b: &FinalCuts) -> Result<usize, u64> {
        let mut compared = 0;
        for (h, (frame, heads, root)) in a {
            let Some((f, d, r)) = b.get(h) else { continue };
            if (frame, heads) != (f, d) {
                continue;
            }
            if root != r {
                return Err(*h);
            }
            compared += 1;
        }
        Ok(compared)
    }

    /// The coalescer row's comparison: the same cut with two roots fails it; a different cut at a height, with another
    /// root, is left out, and so is a height only one run finalized.
    #[test]
    fn same_cut_roots_fails_only_on_the_same_cut_with_two_roots() {
        let (r1, r2) = (pe_seams::Hash([1; 32]), pe_seams::Hash([2; 32]));
        let a: FinalCuts = [(3, (Frame(30), 7, r1)), (4, (Frame(42), 8, r1)), (5, (Frame(54), 9, r1))].into();
        let same: FinalCuts = [(3, (Frame(30), 7, r1)), (4, (Frame(42), 8, r1))].into();
        assert_eq!(same_cut_roots(&a, &same), Ok(2));
        let other_cut: FinalCuts = [(3, (Frame(36), 7, r2)), (4, (Frame(42), 6, r2)), (5, (Frame(54), 9, r1))].into();
        assert_eq!(same_cut_roots(&a, &other_cut), Ok(1));
        let two_roots: FinalCuts = [(3, (Frame(30), 7, r1)), (4, (Frame(42), 8, r2))].into();
        assert_eq!(same_cut_roots(&a, &two_roots), Err(4));
    }

    /// The coalesced pose rollbacks on the friend test's 18:01Z pattern
    /// (@item:primordial-engine/friend-test-re-simulation-load-under-constant-co): two members on a 90 ms one-way link,
    /// both running the shown present 46 ms ahead (B), each moving a hand every frame. Member 0 grabs the top ball,
    /// member 1's hand sweeps through it, and member 0 throws it. Run with the window off (1) and on (3). Both runs
    /// must finalize with no split and agree on the root at every final height they share: batching only changes when
    /// a prediction is redone, never a cut's root (votes and finalize re-step the cut's exact entries from a keyframe
    /// where the live history differs). Printed per run: rollbacks, frames re-simulated, the coalescer's counts and the
    /// replica's advance time.
    ///
    /// The window-on run also measures its replay costs (pe_replica::costs): its roots equal to the unmeasured run's say
    /// the probe changes no state. An open hand has no body, so a replay for one finds nothing new for the physics; one
    /// for member 0's hand while it holds the ball does.
    #[test]
    fn coalesced_pose_rollbacks_re_simulate_less_and_change_no_root() {
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        type Run = (Vec<SimStats>, FinalCuts);
        type Events = Arc<std::sync::Mutex<Vec<AgreeEvent>>>;
        type Member = (Sim, Arc<FrameSlot>, Puppet, Arc<crate::shown::DisplayLead>, Events);
        // `jitter`: each way's one-way delay drawn from the range (ms), links kept in order as pe-net's reliable
        // streams are; else 90 ms each way.
        let run = |window: Duration, jitter: Option<(i64, i64)>| -> Run {
            let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
            let keys = TestKeys::new(11, 2);
            let members = keys.sorted_keys();
            let line = pe_world::preset::m1_line();
            let hub = Hub::default();
            let (k0, k1) = (keys.key(0), keys.key(1));
            match jitter {
                Some((lo, hi)) => {
                    let range = (lo * 1_000_000, hi * 1_000_000);
                    hub.jitter.lock().expect("the jitter").extend([((k0, k1), range), ((k1, k0), range)]);
                    hub.in_order.lock().expect("the in-order links").extend([((k0, k1), 0), ((k1, k0), 0)]);
                }
                None => hub.delay.lock().expect("the delays").extend([((k0, k1), 90_000_000), ((k1, k0), 90_000_000)]),
            }
            let window_ms = window.as_millis();
            let mut sims: Vec<Member> = Vec::new();
            for i in 0..2 {
                let me = keys.key(i);
                let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
                let config = crate::genesis::world_node(line, members.clone(), genesis);
                let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
                let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
                let replica = crate::world::ball_pit_replica(world, &members, me, RATE, clock.clone(), runner())
                    .expect("a replica");
                let probe = (!window.is_zero() && jitter.is_none()).then(pe_replica::costs::probe);
                let replica: Box<dyn Replica> = match &probe {
                    Some(p) => Box::new(replica.with_cost_probe(p.clone())),
                    None => Box::new(replica),
                };
                let slot = Arc::new(FrameSlot::new());
                let puppet = Puppet::default();
                puppet.set([0.0, 3.0, 0.4 * i as f32], false);
                let feed: Arc<dyn pe_seams::HandFeed> = Arc::new(Moving(puppet.clone(), [2.0, 0.0, 0.0]));
                let lead = Arc::new(crate::shown::DisplayLead::default());
                let events = Arc::new(std::sync::Mutex::new(Vec::new()));
                // A fixed cost a frame: the budget, and so how far each tick steps, how votes go and which cuts go
                // final at which heights, as on an unloaded machine, whatever the load.
                let budget = Budget::new(RATE).with_fixed_cost(Duration::from_millis(4));
                let sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), budget)
                    .with_local(me, keys.nonce(i, 0), feed)
                    .with_transport(Box::new(Port::new(me, hub.clone())), None)
                    .with_shown(lead.clone())
                    .with_event_log(events.clone())
                    .with_coalesce_window(window);
                let sim = match probe {
                    Some(p) => sim.with_cost_probe(p),
                    None => sim,
                };
                sims.push((sim, slot, puppet, lead, events));
            }
            let mut f = 0u64;
            // Each frame: both leads recorded, each hand where `at` puts it, then both ticks.
            let mut step = |sims: &mut Vec<Member>, n: u64, at: &dyn Fn(usize, u64) -> Option<([f32; 3], bool)>| {
                for _ in 0..n {
                    f += 1;
                    let now = clock.host_time_of(Frame(f));
                    hub.now.store(now.0, Ordering::SeqCst);
                    for (k, (s, _, puppet, lead, _)) in sims.iter_mut().enumerate() {
                        lead.record(now, 46_000_000);
                        if let Some((p, closed)) = at(k, f) {
                            puppet.set(p, closed);
                        }
                        s.tick(now).expect("ticked");
                    }
                }
            };
            // A hand that sways 10 cm about `c`, a frame at a time: a pose that changes every frame.
            let sway = |c: [f32; 3], f: u64, k: usize| {
                let a = (f as f32 + 17.0 * k as f32) * 0.21;
                [c[0] + 0.1 * a.sin(), c[1] + 0.05 * a.cos(), c[2]]
            };
            step(&mut sims, 120, &|k, f| Some((sway([0.0, 3.0, 0.4 * k as f32], f, k), false)));
            let v = sims[0].1.newest().expect("published");
            let ball = top_ball(&v);
            let at = rig_at(&v, ball);
            // Member 0 closes on the ball and holds it; member 1 keeps swaying.
            step(&mut sims, 3, &|k, f| (k == 1).then(|| (sway([0.0, 3.0, 0.4], f, 1), false)).or(Some((at, false))));
            step(&mut sims, 60, &|k, f| Some(if k == 0 { (at, true) } else { (sway([0.0, 3.0, 0.4], f, 1), false) }));
            // Member 1's hand sweeps through the held ball over a second; member 0 then opens: a throw at 2 m/s.
            step(&mut sims, 60, &|k, f| {
                Some(if k == 0 { (at, true) } else { ([at[0] - 0.5 + (f % 60) as f32 / 60.0, at[1], at[2]], false) })
            });
            step(&mut sims, 1, &|k, f| Some(if k == 0 { (at, false) } else { (sway([0.0, 3.0, 0.4], f, 1), false) }));
            // (M2 F6) Long enough to sign past the time floor: signatures stay below it.
            step(&mut sims, 960, &|k, f| Some((sway([0.0, 3.0, 0.4 * k as f32], f, k), false)));
            let stats: Vec<SimStats> =
                sims.iter().map(|(s, ..)| SimStats { replay_costs: s.replay_costs(), ..s.stats().clone() }).collect();
            // (M2 F6) The roots the members signed, by signature frame, with the digest of the entries signed: what
            // the final cuts and their heads were under the vote. Within a run the two members must sign one root
            // per (frame, digest).
            let mut finals: FinalCuts = BTreeMap::new();
            for (i, (s, ..)) in sims.iter().enumerate() {
                for p in s.signed_points() {
                    let digest = u64::from_le_bytes(p.digest.0[..8].try_into().expect("8 bytes"));
                    let d = (p.frame, digest, p.root);
                    if let Some(w) = finals.get(&p.frame.0).filter(|w| (w.0, w.1) == (d.0, d.1)) {
                        assert_eq!(w.2, d.2, "window {window_ms} ms: member {i}'s root at {:?}", p.frame);
                    }
                    finals.insert(p.frame.0, d);
                }
            }
            for (i, st) in stats.iter().enumerate() {
                assert!(
                    st.settled.is_some_and(|h| h.0 > 30) && st.desync_episodes == 0,
                    "window {window_ms} ms, member {i}: {st:?}"
                );
                assert_eq!(st.diverge.desyncs, 0, "window {window_ms} ms, member {i}");
                assert!(st.hands[1].throws + st.hands[1].releases >= u64::from(i == 0), "member {i}: {:?}", st.hands);
            }
            for (i, st) in stats.iter().enumerate() {
                let Some(c) = st.replay_costs else {
                    assert!(window.is_zero() || jitter.is_some(), "member {i}: a probe gives costs");
                    continue;
                };
                assert!(c.replays > 0 && c.replays <= st.phases.rollbacks, "member {i}: {c:?}; {:?}", st.phases);
                assert_eq!(c.frames_replayed, st.phases.resimulated, "member {i}: every re-step is a replay's: {c:?}");
                assert!(c.frames_before_change < c.frames_replayed, "member {i}: {c:?}");
                // E3 (pe-replica's skip_replay_roots): no root in a replay of this unscripted world but at a signature
                // frame (M2 F1c), which a replay this short crosses at most once.
                // (M2 F6) No vote or finalize roots a cut any more, so none is re-stepped from scratch (`root_scratch_us`).
                assert!(c.roots_replayed <= c.replays, "member {i}: {c:?}");
                assert!(c.root_live_us > 0 && c.scan_live_us >= c.scan_replayed_us, "member {i}: {c:?}");
                assert!(c.replays_compared > 0 && c.replays_compared <= c.replays, "member {i}: {c:?}");
            }
            // Member 1's hand never closes, and an open hand has no body, its sweep included: member 0's replays find
            // nothing new for the physics. Member 0's hand holds the ball for two seconds: some of member 1's replays
            // find its held hand's poses, and the rest its open hand's.
            if let (Some(c0), Some(c1)) = (stats[0].replay_costs, stats[1].replay_costs) {
                assert!(c0.replays_unread > 0, "member 1's open hand has no body: {c0:?}");
                assert!(c1.replays_unread > 0, "member 0's hand is open for most of the run: {c1:?}");
                // Its grasp edges alone are two reads (the digest without hand rows: 198 of 200 unread); the held hand's
                // moves are most of 41 [V, 2026-11-27 01:20Z].
                let read = c1.replays_compared - c1.replays_unread;
                assert!(read >= 10, "member 0's held hand is read, beyond its grasp edges: {read} ({c1:?})");
            }
            (stats, finals)
        };
        let (off, off_cuts) = run(Duration::ZERO, None);
        let (on, on_cuts) = run(crate::coalesce::WINDOW, None);
        let shared = same_cut_roots(&off_cuts, &on_cuts)
            .unwrap_or_else(|h| panic!("the root at height {h} with the window off and on: the same cut, two roots"));
        // (M2 F6) Signature frames both runs signed over the same entries (frame and digest), with one root.
        assert!(shared >= 3, "{shared} signature frames in common");
        for (name, st) in [("off", &off), ("on", &on)] {
            for (i, s) in st.iter().enumerate() {
                println!(
                    "window {name}, member {i}: rollbacks {}, re-simulated {} for {} stepped ({:.2}x), deepest {}, \
                     advance {:.0} ms; coalesce {:?}; replay costs {:?}",
                    s.phases.rollbacks,
                    s.phases.resimulated,
                    s.phases.stepped,
                    s.phases.resimulated as f64 / s.phases.stepped.max(1) as f64,
                    s.deepest_rollback,
                    s.phases.advance_ns as f64 / 1e6,
                    s.coalesce,
                    s.replay_costs
                );
            }
        }
        let resim = |st: &[SimStats]| st.iter().map(|s| s.phases.resimulated).sum::<u64>() as f64;
        let ratio = resim(&off) / resim(&on).max(1.0);
        println!("re-simulated frames, window off over on: {ratio:.2}x over {shared} shared final cuts");
        assert!(ratio >= 1.5, "coalescing saved only {ratio:.2}x");
        // The conditions' own case (@design-reviewer's L1 on daf1e85f): member 0's close or open came while member 1's
        // poses were held, and let them go in that tick's advance. After the ratio, so a run without the coalescer
        // fails on the saving.
        assert!(on[0].coalesce.flushed >= 1, "member 0's grasp edges found nothing held: {:?}", on[0].coalesce);

        // The v0.1.1 window (@ticket:primordial-engine/v0-1-1-batch-the-other-player-s-late-hand-poses-o): a partner
        // 55-150 ms late, with the window off, at three ticks' worth (34 ms at these 60 Hz ticks, the window before
        // v0.1.1) and at 100 ms. Batching changes no root, and the 100 ms window rolls back at most half as often as
        // three ticks did.
        let late = Some((55, 150));
        let runs = [Duration::ZERO, Duration::from_millis(34), crate::coalesce::WINDOW].map(|w| (w, run(w, late)));
        let secs = 1204.0 / 60.0; // the run's frames at 60 Hz (M2 F6: longer, to sign past the time floor)
        for (w, (st, cuts)) in &runs {
            let shared = same_cut_roots(&runs[0].1.1, cuts).unwrap_or_else(|h| {
                panic!("window {} ms: the root at height {h}: the same cut, two roots", w.as_millis())
            });
            assert!(
                shared >= 3,
                "window {} ms: {shared} signature frames in common with the window off",
                w.as_millis()
            );
            for (i, s) in st.iter().enumerate() {
                println!(
                    "late 55-150 ms, window {} ms, member {i}: {:.1} rollbacks/s, {:.0} re-simulated frames/s, \
                     deepest {}; coalesce {:?}",
                    w.as_millis(),
                    s.phases.rollbacks as f64 / secs,
                    s.phases.resimulated as f64 / secs,
                    s.deepest_rollback,
                    s.coalesce
                );
            }
        }
        // [V, b472147b + this assert, debug build]: 29 rollbacks/s off, 16 at three ticks, 8.4 at 100 ms; re-simulated
        // frames 238/s, 164/s and 114/s; the deepest rollback 12, 14 and 17 frames.
        let rollbacks = |st: &[SimStats]| st.iter().map(|s| s.phases.rollbacks).sum::<u64>();
        let (off, ticks3, wide) = (rollbacks(&runs[0].1.0), rollbacks(&runs[1].1.0), rollbacks(&runs[2].1.0));
        assert!(5 * wide <= 3 * ticks3, "rollbacks at 100 ms {wide}, at three ticks {ticks3}: not 40 % fewer");
        assert!(3 * wide <= off, "rollbacks at 100 ms {wide}, off {off}: not a third");
    }

    /// The re-solve ladder's E2 trial, no headset (@coordinator-opus; fable-reviewer's resolve-cost-joint
    /// 3, E2): two members on a 90 ms link, member 1's closed hand stirring the pit and member 0 holding a ball, at
    /// each physics worker count. Prints each member's own tick time (members tick in turn on this thread, in virtual
    /// time, so they don't compete for cores) and the ticks over 11.1 ms (90 Hz) and 16.7 ms (60 Hz); asserts the roots
    /// are equal at every count. A tick over budget here is CPU per tick, not a missed compositor frame: the headset
    /// half measures those. `PE_TRIAL_BALLS` (default 500, at most the preset's 500), `PE_TRIAL_WORKERS` (default
    /// "1,2,4,8"), `PE_TRIAL_E3` ("1", "0" or "1,0": E3 on, off, or each in turn; default "1") and `PE_TRIAL_SECS`
    /// (default 20) set the run. Physics workers starve at idle priority
    /// (docs/parallel-physics.md 7.1): run it at normal priority for figures.
    #[test]
    #[ignore = "a timing trial: run alone, release, normal priority"]
    fn physics_workers_trial() {
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        type Member = (Sim, Arc<FrameSlot>, Puppet, Arc<crate::shown::DisplayLead>);
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let balls: usize = var("PE_TRIAL_BALLS").and_then(|v| v.trim().parse().ok()).unwrap_or(500);
        let secs: u64 = var("PE_TRIAL_SECS").and_then(|v| v.trim().parse().ok()).unwrap_or(20);
        let counts: Vec<i32> = var("PE_TRIAL_WORKERS")
            .unwrap_or_else(|| "1,2,4,8".into())
            .split(',')
            .filter_map(|c| c.trim().parse().ok())
            .collect();
        let e3s: Vec<bool> = var("PE_TRIAL_E3")
            .unwrap_or_else(|| "1".into())
            .split(',')
            .filter_map(|c| match c.trim() {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            })
            .collect();
        let runs: Vec<(bool, i32)> = e3s.iter().flat_map(|&e| counts.iter().map(move |&w| (e, w))).collect();
        let frames = secs * u64::from(RATE.hz());
        let warm = 2 * u64::from(RATE.hz());
        let q = |v: &mut Vec<u64>, p: f64| -> f64 {
            v.sort_unstable();
            let i = ((p * v.len() as f64).ceil() as usize).clamp(1, v.len().max(1)) - 1;
            v.get(i).copied().unwrap_or(0) as f64 / 1e6
        };
        // (M2 F6) Roots by the (frame, digest) the members signed them at ([`crate::resolve_cost::SigRoots`]). Which
        // view member 0 reads at frame 90 follows the wall time each tick took (the replay budget is measured in wall
        // time), so views can differ between runs of the same build: a root is compared only at a frame both runs
        // signed over the same entries, and every run grabs the point the first run read.
        let mut all_roots: Vec<(String, crate::resolve_cost::SigRoots)> = Vec::new();
        // Each run's final log as (stamp, entry), member 0's: the runs must feed the world the same entries, or their
        // roots may rightly differ.
        // An entry as the trial compares it: its stamp, its author's index, its class and its id.
        type Logged = (u64, usize, String, EntryRef);
        let mut all_inputs: Vec<(u64, Vec<Logged>)> = Vec::new();
        let mut first_held: Option<[f32; 3]> = None;
        // The first run's picks, repeated by every later run ([`PickPins`]): a pick reads the replica's present, which a
        // slower run has stepped less far.
        let pins = Arc::new(PickPins::default());
        // PE_TRIAL_SLOW: the worker counts whose runs keep the replay budget at its floor, as on a slow machine but the
        // same every time (a diagnostic: in measurements the replica still kept up with the present, so picks matched).
        let slow: Vec<i32> =
            var("PE_TRIAL_SLOW").unwrap_or_default().split(',').filter_map(|c| c.trim().parse().ok()).collect();
        // PE_TRIAL_SKEW: the worker counts whose runs skew member 0's picks (another ball, [`Sim::with_pick_skew`]), as a
        // slower run's pick from another prediction would: the red control. The entries check fails on it without the
        // pins and passes with them (the pins repeat the first run's picks). Never the first run's count.
        let skew: Vec<i32> =
            var("PE_TRIAL_SKEW").unwrap_or_default().split(',').filter_map(|c| c.trim().parse().ok()).collect();
        assert!(!skew.contains(&runs[0].1), "PE_TRIAL_SKEW can't skew the first run, whose picks are pinned");
        for &(e3, workers) in &runs {
            crate::genesis::set_skip_replay_roots(e3);
            let e3_name = if e3 { "on" } else { "off" };
            assert_eq!(crate::genesis::set_physics_workers(workers), workers, "a count within 1..=32");
            let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
            let keys = TestKeys::new(11, 2);
            let members = keys.sorted_keys();
            let line = pe_world::preset::m1_line();
            let hub = Hub::default();
            {
                let mut d = hub.delay.lock().expect("the delays");
                d.insert((keys.key(0), keys.key(1)), 90_000_000);
                d.insert((keys.key(1), keys.key(0)), 90_000_000);
            }
            let log = Arc::new(std::sync::Mutex::new(crate::replay::FinalEntries::default()));
            let mut sims: Vec<Member> = Vec::new();
            for i in 0..2 {
                let me = keys.key(i);
                let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
                let config = crate::genesis::world_node(line, members.clone(), genesis);
                let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
                let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, balls);
                let probe = pe_replica::costs::probe();
                let replica = crate::world::ball_pit_replica(world, &members, me, RATE, clock.clone(), runner())
                    .expect("a replica")
                    .with_cost_probe(probe.clone());
                let slot = Arc::new(FrameSlot::new());
                let puppet = Puppet::default();
                puppet.set([0.0, 3.0, 0.4 * i as f32], false);
                let feed: Arc<dyn pe_seams::HandFeed> = Arc::new(Moving(puppet.clone(), [0.0; 3]));
                let lead = Arc::new(crate::shown::DisplayLead::default());
                let budget = if slow.contains(&workers) { Budget::with_share(RATE, 0.0) } else { Budget::new(RATE) };
                let sim = Sim::new(Box::new(node), Box::new(replica), clock.clone(), slot.clone(), budget)
                    .with_local(me, keys.nonce(i, 0), feed)
                    .with_transport(Box::new(Port::new(me, hub.clone())), None)
                    .with_shown(lead.clone())
                    .with_cost_probe(probe)
                    .with_pick_pins(pins.clone());
                // Member 0's final log: the runs must send the same entries.
                let sim = if i == 0 { sim.with_final_entries(log.clone()) } else { sim };
                let sim = if i == 0 && skew.contains(&workers) { sim.with_pick_skew() } else { sim };
                sims.push((sim, slot, puppet, lead));
            }
            let mut ticks: [Vec<u64>; 2] = [Vec::new(), Vec::new()];
            let started = Instant::now();
            let mut held: Option<[f32; 3]> = None;
            for f in 1..=frames {
                let now = clock.host_time_of(Frame(f));
                hub.now.store(now.0, Ordering::SeqCst);
                if f == 90 {
                    held = Some(*first_held.get_or_insert_with(|| {
                        let v = sims[0].1.newest().expect("published");
                        rig_at(&v, top_ball(&v))
                    }));
                }
                let a = f as f32 / RATE.hz() as f32 * std::f32::consts::PI;
                for (k, (s, _, puppet, lead)) in sims.iter_mut().enumerate() {
                    lead.record(now, 46_000_000);
                    match (k, held) {
                        // Member 0 sways above the pit, then closes on the top ball at frame 90, lifts it 20 cm and
                        // holds it there, swaying.
                        (0, None) => puppet.set([0.1 * a.sin(), 1.0, 0.0], false),
                        (0, Some(b)) => {
                            let up = if f > 100 { 0.2 } else { 0.0 };
                            puppet.set([b[0] + 0.05 * a.sin(), b[1] + up, b[2]], true)
                        }
                        // Member 1's closed hand stirs the pit: a 0.8 m circle at the balls' height, every 2 s.
                        _ => puppet.set([0.8 * a.cos(), 0.15, 0.8 * a.sin()], true),
                    }
                    let t = Instant::now();
                    s.tick(now).expect("ticked");
                    if f > warm {
                        ticks[k].push(u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX));
                    }
                }
            }
            pins.repeat.store(true, Ordering::SeqCst);
            let wall = started.elapsed();
            let signed: Vec<Vec<pe_seams::SigPoint>> = sims.iter().map(|(s, ..)| s.signed_points().to_vec()).collect();
            let roots = crate::resolve_cost::agreed_sig_roots(&signed)
                .unwrap_or_else(|e| panic!("e3 {e3_name}, workers {workers}: {e}"));
            for (i, (s, ..)) in sims.iter().enumerate() {
                let st = s.stats();
                assert!(
                    st.settled.is_some_and(|h| h.0 > secs) && st.desync_episodes == 0,
                    "e3 {e3_name}, workers {workers}, member {i}: {st:?}"
                );
                let v = &mut ticks[i];
                let n = v.len();
                let over = |v: &[u64], ms: f64| v.iter().filter(|&&t| t as f64 / 1e6 > ms).count();
                let (o90, o60) = (over(v, 1000.0 / 90.0), over(v, 1000.0 / 60.0));
                let mean = v.iter().sum::<u64>() as f64 / n.max(1) as f64 / 1e6;
                let (p50, p95, p99, max) = (q(v, 0.5), q(v, 0.95), q(v, 0.99), q(v, 1.0));
                println!(
                    "trial balls {balls} e3 {e3_name} workers {workers} member {i}: ticks {n}, mean {mean:.2} ms, p50 {p50:.2}, \
                     p95 {p95:.2}, p99 {p99:.2}, max {max:.2}; over 11.1 ms {o90}, over 16.7 ms {o60}; rollbacks {}, \
                     re-simulated {} for {} stepped, deepest {}; replay costs {:?}",
                    st.phases.rollbacks,
                    st.phases.resimulated,
                    st.phases.stepped,
                    st.deepest_rollback,
                    s.replay_costs(),
                );
            }
            let w = wall.as_secs_f64();
            println!("trial balls {balls} e3 {e3_name} workers {workers}: {frames} frames in {w:.1} s wall");
            all_roots.push((format!("e3 {e3_name}, {workers} workers"), roots));
            let log = log.lock().expect("the final entries");
            assert!(
                log.gap.is_none() && log.last.0 > 100,
                "e3 {e3_name}, workers {workers}: member 0's final log was taken only to frame {} (gap {:?})",
                log.last.0,
                log.gap
            );
            let inputs = (log.entries.iter())
                .map(|e| {
                    let author = members.iter().position(|m| *m == e.entry.author).unwrap_or(usize::MAX);
                    (e.entry.stamp.0, author, format!("{:?}", e.entry.class), e.id())
                })
                .collect();
            all_inputs.push((log.last.0, inputs));
        }
        crate::genesis::set_physics_workers(1);
        crate::genesis::set_skip_replay_roots(true);
        let (w0, first) = &all_roots[0];
        // (M2 F6) At least half the signature frames the run passed: 10 in a 20 s run at 60 Hz.
        let enough = (frames / crate::resolve_cost::sig_interval() / 2).max(1);
        for ((w, roots), inputs) in all_roots[1..].iter().zip(&all_inputs[1..]) {
            let shared: Vec<&(Frame, pe_seams::Hash)> = first.keys().filter(|k| roots.contains_key(k)).collect();
            assert!(shared.len() as u64 >= enough, "{w0} and {w}: {} signed points in common", shared.len());
            for k in shared {
                let f = &k.0.0;
                let upto = |log: &[Logged]| log.iter().filter(|(stamp, ..)| stamp <= f).cloned().collect::<Vec<_>>();
                let (a, b) = (upto(&all_inputs[0].1), upto(&inputs.1));
                // The logs cover the entries stamped before each run's last read cut.
                if *f < all_inputs[0].0.min(inputs.0) && a != b {
                    let i = a.iter().zip(&b).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len()));
                    panic!(
                        "the entries stamped up to frame {f} with {w0} and {w} differ (every run must send the same): {} and {} entries, first difference at {i}: {:?} and {:?}",
                        a.len(),
                        b.len(),
                        a.get(i),
                        b.get(i)
                    );
                }
                assert_eq!(first[k], roots[k], "the root at frame {f} with {w0} and {w}");
            }
        }
    }

    /// A puppet hand that also reports a velocity, the same at every moment: a hand moving steadily, for a throw.
    #[derive(Clone)]
    struct Moving(Puppet, [f32; 3]);

    impl pe_seams::HandFeed for Moving {
        fn hand_at(&self, hand: pe_seams::Hand, at: HostTime) -> Option<pe_seams::HandInput> {
            let h = self.0.hand_at(hand, at)?;
            Some(pe_seams::HandInput { linear_velocity: Some(self.1), angular_velocity: Some([0.0; 3]), ..h })
        }
    }

    /// The weak-throw fix between two members (world-model.md 8.1;
    /// @item:primordial-engine/throws-leave-at-the-hand-s-speed-letting-go-carr): one picks up the top ball and opens a
    /// hand moving at 2 m/s, so its opening goes as a `Throw`. Both machines agree on the world (agreement compares
    /// their roots at every cut: finalized, no split), and on both the ball has flown off along the throw.
    #[test]
    fn a_throw_by_one_member_lands_the_same_on_both() {
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        {
            let mut d = hub.delay.lock().expect("the delays");
            d.insert((keys.key(0), keys.key(1)), 20_000_000);
            d.insert((keys.key(1), keys.key(0)), 20_000_000);
        }
        let thrower = Puppet::default();
        thrower.set([0.0, 3.0, 0.0], false);
        let idle = Puppet::default();
        idle.set([0.0, 3.0, 0.4], false);
        let feeds: [Arc<dyn pe_seams::HandFeed>; 2] =
            [Arc::new(Moving(thrower.clone(), [2.0, 0.0, 0.0])), Arc::new(idle)];
        let mut sims = Vec::new();
        for (i, feed) in feeds.into_iter().enumerate() {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let slot = Arc::new(FrameSlot::new());
            let sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), feed)
                .with_transport(Box::new(Port::new(me, hub.clone())), None);
            sims.push((sim, slot));
        }
        let mut f = 0;
        let mut run = |sims: &mut Vec<(Sim, Arc<FrameSlot>)>, n: u64| {
            for _ in 0..n {
                f += 1;
                let now = clock.host_time_of(Frame(f));
                hub.now.store(now.0, Ordering::SeqCst);
                for (s, _) in sims.iter_mut() {
                    s.tick(now).expect("ticked");
                }
            }
        };
        run(&mut sims, 120);
        let v = sims[0].1.newest().expect("published");
        let ball = top_ball(&v);
        let at = rig_at(&v, ball);
        thrower.set(at, false);
        run(&mut sims, 3);
        thrower.set(at, true);
        run(&mut sims, 30);
        thrower.set(at, false);
        run(&mut sims, 120);
        assert_eq!(sims[0].0.stats().hands[1].throws, 1, "the opening went as a throw");
        for (s, slot) in &sims {
            let st = s.stats();
            assert!(
                st.settled.is_some_and(|h| h.0 > 0) && st.desync_episodes == 0,
                "settled {:?}, desync episodes {}",
                st.settled,
                st.desync_episodes
            );
            let now = rig_at(&slot.newest().expect("published"), ball);
            assert!(now[0] - at[0] > 0.2, "the ball flew off along the throw: from {at:?} to {now:?}");
        }
    }

    /// A test hub's setting per one-way link, by (from, to).
    type ByLink<T> = Arc<std::sync::Mutex<std::collections::BTreeMap<(MemberKey, MemberKey), T>>>;

    /// An in-process network (S4) for `Sim`s in one test: what one sends, the addressee polls, stamped with the host
    /// time the test last set, plus the one-way delay from the sender to it (none unless set).
    #[derive(Clone, Default)]
    pub(crate) struct Hub {
        boxes: Arc<std::sync::Mutex<std::collections::BTreeMap<MemberKey, std::collections::VecDeque<Received>>>>,
        pub(crate) now: Arc<std::sync::atomic::AtomicI64>,
        /// One-way delays in host nanoseconds by (from, to): a message is polled once the test's time reaches its
        /// arrival. Each box is kept in arrival order, those arriving together in the order sent.
        pub(crate) delay: ByLink<i64>,
        /// Jittered one-way delays by (from, to), in place of `delay`: each message's is drawn uniformly from the
        /// range, inclusive, by a fixed sequence, so a run repeats.
        pub(crate) jitter: ByLink<(i64, i64)>,
        /// Extra delay by (from, to) for a repair-lane physics image (pe-diverge's `PhysicsReply`), on top of the
        /// link's: an image slower than the rest of the repair lane, as a large one from a busy source is (F1).
        image_late: ByLink<i64>,
        /// A dark window by (from, to), host nanoseconds [from, until): a message sent in it, or due to arrive in it,
        /// arrives when it ends (or later, if its delay says so), in the order sent, as pe-net's reliable streams
        /// deliver what waited once a dark path returns.
        pub(crate) dark: ByLink<(i64, i64)>,
        /// Links kept first in, first out, as pe-net's reliable streams are, by (from, to), each with its latest arrival
        /// so far: a message on one arrives no earlier than the one sent before it. Other links deliver by arrival
        /// time, as the jittered slow-member runs want.
        pub(crate) in_order: ByLink<i64>,
        /// A sender's hold by (from, to), host nanoseconds [from, until): a message sent in it leaves at `until` and
        /// then takes its usual delay, as packets a sender held and released together would (the E1 harness's burst
        /// mode, crate::resolve_cost). Unlike `dark`, nothing sent after `until` waits.
        pub(crate) hold: ByLink<(i64, i64)>,
        /// If set, `hold` applies to this lane only: a member whose entry stream (Action) backs up while its small
        /// protocol messages still pass, as pe-net's separate per-lane streams allow (the joiner refresh row).
        pub(crate) hold_lane: Arc<std::sync::Mutex<Option<Lane>>>,
        /// v0.1.3 P2-4's lossy links, by (from, to), per mille: a message is lost with the first chance, and one that
        /// isn't arrives a second time, with its own delay, with the second. pe-net's streams never lose a message;
        /// these model the guarantee not resting on the transport (v0.1.3 design note 5).
        pub(crate) loss_dup: ByLink<(u64, u64)>,
        /// If set, `loss_dup` applies to this lane only (P2-4's measurement of which lane's loss sets finality's
        /// trail).
        pub(crate) loss_lane: Arc<std::sync::Mutex<Option<Lane>>>,
        /// Delay spikes by (from, to): (period, length, extra), host nanoseconds. A message sent in the first `length`
        /// of each period arrives `extra` later.
        pub(crate) spike: ByLink<(i64, i64, i64)>,
        /// Messages sent, for the jitter's sequence.
        sent: Arc<std::sync::atomic::AtomicU64>,
    }

    impl Hub {
        /// The next draw of the hub's fixed sequence (splitmix64 over the count of draws), so a run repeats.
        fn draw(&self) -> u64 {
            let mut z = self.sent.fetch_add(1, Ordering::SeqCst).wrapping_add(0x9e37_79b9_7f4a_7c15);
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        /// A one-way delay on `(from, to)`: jittered if set, else fixed (none unless set).
        fn delay_of(&self, from: MemberKey, to: MemberKey) -> i64 {
            match self.jitter.lock().expect("the jitter").get(&(from, to)).copied() {
                Some((lo, hi)) => lo + (self.draw() % (hi - lo + 1) as u64) as i64,
                None => self.delay.lock().expect("the delays").get(&(from, to)).copied().unwrap_or(0),
            }
        }
    }

    pub(crate) struct Port {
        me: MemberKey,
        hub: Hub,
        events: Arc<std::sync::Mutex<Vec<NetEvent>>>,
    }

    impl Port {
        pub(crate) fn new(me: MemberKey, hub: Hub) -> Port {
            Port { me, hub, events: Arc::default() }
        }

        /// One copy of a message onto the hub, with the link's delay, holds, dark windows and spikes.
        fn send_once(&mut self, to: MemberKey, lane: Lane, bytes: bytes::Bytes) {
            let d = self.hub.delay_of(self.me, to);
            let late = self.hub.image_late.lock().expect("the image delays").get(&(self.me, to)).copied();
            let image =
                |b: &[u8]| matches!(pe_diverge::msg::Msg::decode(b), Ok(pe_diverge::msg::Msg::PhysicsReply { .. }));
            let d = match late {
                Some(late) if matches!(lane, Lane::Repair) && image(&bytes) => d + late,
                _ => d,
            };
            let now = self.hub.now.load(Ordering::SeqCst);
            let held = self.hub.hold.lock().expect("the holds").get(&(self.me, to)).copied();
            let held = match *self.hub.hold_lane.lock().expect("the hold lane") {
                Some(l) if l != lane => None,
                _ => held,
            };
            let leaves = match held {
                Some((from, until)) if from <= now && now < until => until,
                _ => now,
            };
            let mut at = leaves + d;
            if let Some((period, len, extra)) = self.hub.spike.lock().expect("the spikes").get(&(self.me, to)).copied()
                && now.rem_euclid(period) < len
            {
                at += extra;
            }
            if let Some((from, until)) = self.hub.dark.lock().expect("the dark windows").get(&(self.me, to)).copied()
                && now < until
                && at >= from
            {
                at = at.max(until);
            }
            if let Some(last) = self.hub.in_order.lock().expect("the in-order links").get_mut(&(self.me, to)) {
                at = at.max(*last);
                *last = at;
            }
            let at = HostTime(at);
            let r = Received { from: self.me, lane, bytes, at };
            let mut boxes = self.hub.boxes.lock().expect("the hub");
            let q = boxes.entry(to).or_default();
            let i = q.partition_point(|m| m.at <= at);
            q.insert(i, r);
        }
    }

    impl Transport for Port {
        fn send(&mut self, to: MemberKey, lane: Lane, bytes: bytes::Bytes) {
            let (loss, dup) =
                self.hub.loss_dup.lock().expect("the losses").get(&(self.me, to)).copied().unwrap_or((0, 0));
            let (loss, dup) = match *self.hub.loss_lane.lock().expect("the loss lane") {
                Some(l) if l != lane => (0, 0),
                _ => (loss, dup),
            };
            if loss > 0 && self.hub.draw() % 1000 < loss {
                return;
            }
            let copies = if dup > 0 && self.hub.draw() % 1000 < dup { 2 } else { 1 };
            for _ in 0..copies {
                self.send_once(to, lane, bytes.clone());
            }
        }
        fn poll(&mut self) -> Option<Received> {
            let now = self.hub.now.load(Ordering::SeqCst);
            let mut boxes = self.hub.boxes.lock().expect("the hub");
            let q = boxes.get_mut(&self.me)?;
            if q.front()?.at.0 <= now { q.pop_front() } else { None }
        }
        /// Every link is up: the hub delivers to any member (its dark windows only delay).
        fn link(&self, _: MemberKey) -> LinkStats {
            LinkStats { state: pe_seams::LinkState::Up, ..LinkStats::default() }
        }
        fn events(&mut self) -> Vec<NetEvent> {
            std::mem::take(&mut *self.events.lock().expect("the events"))
        }
    }

    /// Counts what net.rs's hook would get: link-up events, and calls once a tick.
    struct CountingHook(Arc<std::sync::Mutex<(u64, u64)>>);

    impl NetHook for CountingHook {
        fn on_event(&mut self, event: &NetEvent, _: &mut dyn Agreement, _: &dyn WorldFacts) {
            if matches!(event, NetEvent::LinkUp { .. }) {
                self.0.lock().expect("the counts").0 += 1;
            }
        }
        fn on_tick(&mut self, _: HostTime, _: &mut dyn Agreement, _: &dyn WorldFacts) {
            self.0.lock().expect("the counts").1 += 1;
        }
    }

    /// The hook gets each event once, and runs once a tick even when no event came, so net.rs can poll pe-net's
    /// control end for lifecycle outcomes (@design-reviewer's Low on 5ca43067).
    #[test]
    fn the_net_hook_gets_each_event_and_runs_once_a_tick() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (s, _slot) = sim(clock.clone(), Budget::new(RATE));
        let port = Port::new(MemberKey([1; 32]), Hub::default());
        let events = port.events.clone();
        let counts = Arc::new(std::sync::Mutex::new((0, 0)));
        let mut s = s.with_transport(Box::new(port), Some(Box::new(CountingHook(counts.clone()))));
        s.tick(clock.host_time_of(Frame(1))).expect("ticked");
        events.lock().expect("the events").push(NetEvent::LinkUp { peer: MemberKey([2; 32]) });
        for f in 2..=4 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        assert_eq!(*counts.lock().expect("the counts"), (1, 4), "one event, four ticks");
        assert_eq!(s.stats().net_events, 1);
    }

    /// Two members over an in-process network, each with its own pe-agree node and its own replica of a small ball
    /// pit with both admitted at genesis (pe-agree M1's fixed membership). Steps 1 and 3 carry agreement's
    /// messages, so each machine's view shows the other's hands where the other put them, and cuts become final with
    /// both members' votes.
    #[test]
    fn two_members_see_each_others_hands_and_finalize_over_a_network() {
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        use pe_seams::{Hand, Offset, Pos};
        const FRAMES: u64 = 180;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let at = [[-0.5, 1.0, -0.4], [0.5, 1.1, -0.3]];
        let mut sims = Vec::new();
        for (i, feed) in at.iter().enumerate() {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let slot = Arc::new(FrameSlot::new());
            let sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), Arc::new(StillHands(*feed)))
                .with_transport(Box::new(Port::new(me, hub.clone())), None);
            sims.push((sim, slot, me));
        }
        for f in 1..=FRAMES {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            for (s, _, _) in &mut sims {
                s.tick(now).expect("ticked");
            }
        }
        for (i, (s, slot, _)) in sims.iter().enumerate() {
            let (them, feed) = (sims[1 - i].2, at[1 - i]);
            let v = slot.newest().expect("published");
            for (side, dx) in [(Hand::Left, -0.2f64), (Hand::Right, 0.2)] {
                let o = v.objects.iter().find(|o| o.hand_of == Some((them, side))).expect("their hand");
                let [x, y, z] = feed.map(f64::from);
                let want = Pos::ORIGIN.checked_add(Offset([x + dx, y, z])).expect("in range");
                let d = (o.pos - want).0;
                assert!(d.iter().all(|c| c.abs() < 1e-4), "member {i} sees their {side:?} {d:?} off");
            }
            let st = s.stats();
            println!("member {i}: final {:?} at frame {:?}; {st:?}", v.final_frame, v.frame);
            // Final within a second of the present: the cut lag (0.25 s at first) plus two members' votes.
            assert!(v.final_frame.is_some_and(|f| f.0 + 60 >= FRAMES), "member {i}: final frame {:?}", v.final_frame);
            assert!(st.received > 0 && st.sent > 0 && st.settled.is_some_and(|h| h.0 > 0), "member {i}: {st:?}");
            assert_eq!((st.refused, st.unrouted, st.unsent, st.inputs_refused), (0, 0, 0, 0), "member {i}: {st:?}");
        }
    }

    /// The cut log (`PE_CUT_LOG`, [`crate::cutlog`]; the pull-ahead plan's 1.2): two members over the hub, each with
    /// its own log. Each logs every cut it finalizes once, with the root the cut is final with and `agreed`, and both
    /// logs name the same root at every cut both reached. The run also reports its finality lag and deepest rollback
    /// (G9).
    #[test]
    fn both_members_log_the_same_root_at_every_final_cut() {
        use crate::cutlog::{CutLog, parse, test_util::Shared};
        use pe_agree::Node;
        use pe_seams::Pos;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        // (M2 F6) Long enough to sign past the time floor: signatures stay below it.
        const FRAMES: u64 = 1200;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let at = [[-0.5, 1.0, -0.4], [0.5, 1.1, -0.3]];
        let mut sims = Vec::new();
        let mut logs = Vec::new();
        for (i, feed) in at.iter().enumerate() {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let buf = Shared::default();
            let log = CutLog::to_writer(Box::new(buf.clone()), HostTime(0)).expect("a cut log");
            logs.push(buf);
            let sim = Sim::new(Box::new(node), replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), Arc::new(StillHands(*feed)))
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_cut_log(log);
            sims.push(sim);
        }
        for f in 1..=FRAMES {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            for s in &mut sims {
                s.tick(now).expect("ticked");
            }
        }
        let stats: Vec<SimStats> = sims.iter().map(|s| s.stats().clone()).collect();
        // Dropping each simulation drops its log, which flushes it.
        drop(sims);
        let cuts: Vec<_> = logs.iter().map(|b| parse(&b.text())).collect();
        for (i, (c, st)) in cuts.iter().zip(&stats).enumerate() {
            println!(
                "member {i}: {} cut lines, signed {}, final lag {:?}, deepest rollback {}",
                c.len(),
                st.sig_signed,
                st.final_lag,
                st.deepest_rollback
            );
            // (M2 F6) One line per frame signature passed (no final cut any more).
            assert!(c.len() >= 5 && c.len() as u64 <= st.sig_signed, "member {i}: {} lines, {st:?}", c.len());
            assert!(c.iter().all(|l| l.result == "signed" && l.mine.is_none()), "member {i}: {c:?}");
            assert!(c.windows(2).all(|w| w[0].height < w[1].height), "member {i}: each cut once, in order");
            // Final within a second of the present, as the network test above.
            assert!(st.final_lag.samples() > 0 && st.final_lag.max() <= 60, "member {i}: {:?}", st.final_lag);
            // M2 F1 (@fable-reviewer's F1c ask; runs in debug, so tier 1 sees it): each member signs (its driver's
            // frame signatures reach agreement through pe-app's replica wrapper), and no signature frame goes
            // unrecorded, is dropped for want of a root, or has its set root refused.
            assert!(st.sig_signed > 0, "member {i} passed no frame signature to agreement: {st:?}");
            assert_eq!(
                (st.sig_unrecorded, st.sig_dropped, st.sig_wrong_set),
                (0, 0, 0),
                "member {i}'s signature counts"
            );
        }
        let key = |l: &crate::cutlog::CutLine| (l.line.clone(), l.height, l.frame);
        let theirs: BTreeMap<_, _> = cuts[1].iter().map(|l| (key(l), l.root.clone())).collect();
        let both: Vec<_> = cuts[0].iter().filter_map(|l| theirs.get(&key(l)).map(|r| (l, r))).collect();
        // Each finalizes at its own tick, so the newest cut or two may be on one side only.
        let lens: Vec<usize> = cuts.iter().map(Vec::len).collect();
        assert!(both.len() + 2 >= lens[0].max(lens[1]), "{} cuts in both logs, of {lens:?}", both.len());
        for (l, r) in both {
            assert_eq!(&l.root, r, "cut {} at frame {}: the two machines logged different roots", l.height, l.frame);
        }
        // (S1, M2) A `settled` line about once a second, each within a second of its present, and the pair with the
        // other member logged, ending in step (crate::cutlog's settled and pair lines).
        for (i, b) in logs.iter().enumerate() {
            let text = b.text();
            let settled: Vec<(u64, u64)> = (text.lines())
                .filter_map(|l| l.strip_prefix("settled "))
                .map(|l| {
                    let field = |k: &str| {
                        l.split(' ').find_map(|w| w.strip_prefix(k)).and_then(|v| v.parse::<u64>().ok()).unwrap()
                    };
                    (field("frame="), field("present="))
                })
                .collect();
            let secs = FRAMES / u64::from(RATE.hz());
            assert!(settled.len() as u64 + 2 >= secs, "member {i}: {} settled lines in {secs} s", settled.len());
            let last = settled.last().copied().expect("a settled line");
            assert!(last.0 + u64::from(RATE.hz()) >= last.1, "member {i}: settled {last:?} more than 1 s behind");
            let other: String = keys.key(1 - i).0[..8].iter().map(|b| format!("{b:02x}")).collect();
            let pairs: Vec<&str> = text.lines().filter(|l| l.starts_with("pair ")).collect();
            let mine = pairs.iter().rev().find(|l| l.contains(&format!("peer={other}")));
            assert!(mine.is_some_and(|l| l.ends_with("state=InStep")), "member {i}: pair lines {pairs:?}");
        }
    }

    /// (S1 harness, crate::kick) The console's `kick <short key>`, as the simulation thread carries it out: three members
    /// over the hub, member 0 an admin, member 1 not. Member 1's kick of member 2 is refused ("isn't an admin") and
    /// writes nothing; a prefix naming nobody is refused; member 0's kick writes the `Remove{key, Admin}` an admin's kick
    /// writes, and every member then has member 2 out of its present set.
    #[test]
    fn the_harness_kick_writes_an_admin_s_remove_and_refuses_a_non_admin() {
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(31, 3);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let mut sims = Vec::new();
        for i in 0..3 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let mut world =
                pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            // Member 1 may edit but isn't an admin; the others are admins, as the ball pit seats them.
            for (j, m) in members.iter().enumerate() {
                let perms = if *m == keys.key(1) {
                    pe_world::perm::EDIT | pe_world::perm::AGENT
                } else {
                    pe_world::perm::ADMIN | pe_world::perm::EDIT | pe_world::perm::AGENT
                };
                world.admit(line, *m, perms, Frame(0), crate::world::hand_spawn(j)).expect("admitted");
            }
            let mut rc = crate::genesis::replica_config(&crate::genesis::settings(), RATE, clock.clone());
            rc.local = Some(me);
            let pw = crate::fault::FaultWorld::new(pe_replica::PeWorld::new(world, pe_seams::DomainId(0)), None);
            let replica = pe_replica::ReplicaImpl::new(pw, rc).expect("a replica").with_runner(runner());
            let sim = Sim::new(
                Box::new(node),
                Box::new(replica),
                clock.clone(),
                Arc::new(FrameSlot::new()),
                Budget::new(RATE),
            )
            .with_local(me, keys.nonce(i, 0), Arc::new(StillHands([0.0, 1.0, -0.4 + 0.3 * i as f32])))
            .with_transport(Box::new(Port::new(me, hub.clone())), None);
            sims.push(sim);
        }
        let run = |sims: &mut Vec<Sim>, from: u64, to: u64| {
            for f in from..=to {
                let now = clock.host_time_of(Frame(f));
                hub.now.store(now.0, Ordering::SeqCst);
                for s in sims.iter_mut() {
                    s.tick(now).expect("ticked");
                }
            }
        };
        run(&mut sims, 1, 120);
        let target = keys.key(2);
        let short: String = target.0[..4].iter().map(|b| format!("{b:02x}")).collect();
        // A second ahead of the present: past any stamp lead the hands used, within `stamp_ahead_s`.
        let stamp = Frame(120 + 60);
        let refused = sims[1].harness_kick(&short, stamp).expect_err("member 1 isn't an admin");
        assert_eq!(refused, "`kick` is refused: this member isn't an admin");
        let nobody = sims[0].harness_kick("ffffffffffff", stamp).expect_err("no such member");
        assert!(nobody.contains("no other present member"), "{nobody}");
        let said = sims[0].harness_kick(&short, stamp).expect("member 0 is an admin");
        assert!(said.starts_with("kick: wrote the Remove of "), "{said}");
        run(&mut sims, 121, 360);
        for (i, s) in sims.iter().enumerate().take(2) {
            assert!(!s.agree.present().contains(&target), "member {i}: member 2 still present after the kick");
        }
    }

    /// [`FinalLag`]'s summary: exact below 1024 frames, one bucket above, and the `Debug` the end line prints.
    #[test]
    fn the_final_lag_summarizes_its_samples() {
        let mut l = FinalLag::default();
        assert_eq!((l.samples(), l.mean(), l.quantile(0.99), l.max()), (0, 0.0, 0, 0));
        for lag in 1..=100 {
            l.record(lag);
        }
        assert_eq!((l.samples(), l.max()), (100, 100));
        assert!((l.mean() - 50.5).abs() < 1e-9);
        assert_eq!((l.quantile(0.5), l.quantile(0.99), l.quantile(1.0)), (50, 99, 100));
        l.record(5000);
        assert_eq!((l.max(), l.quantile(1.0)), (5000, FinalLag::EXACT));
        assert_eq!(format!("{l:?}"), "FinalLag { ticks: 101, mean: 99.5, p99: 100, max: 5000 }");
    }

    /// A replica that damages the pit's balls once: after the first `advance` that reaches `at` or later, every
    /// moving ball's velocity gains 1 cm/s along x in the live physics world (pe-replica's test-only `damage_body`), as
    /// a machine's whose physics computed wrongly for a moment. Its saved states before that are untouched, so a
    /// replay from the last verified cut computes the honest state (rung 1, as pe-diverge's tests/kinds.rs). `at` is
    /// off the cut grid: a cut frame's live root is taken before the damage could reach it. Everything else is the
    /// replica's.
    struct Damaged {
        inner: ReplicaImpl<crate::fault::FaultWorld>,
        at: Option<Frame>,
        damaged: Arc<std::sync::atomic::AtomicU64>,
        /// From this frame on, the replica steps at half the clock's rate: a machine at half speed (F3, divergence.md
        /// 4.6). `half_base` is (its frame, the present) when the half rate started, moved up after an import jumps it.
        half_from: Option<Frame>,
        half_base: Option<(Frame, Frame)>,
        /// At this frame, once, agreement reports the entries `.1` frames back changed, as a late entry would
        /// (`EntrySource::take_changed_from`): the replica rolls back that deep and re-steps the same entries.
        rewind: Option<(Frame, u64)>,
        /// The most simulated time one call may step, in frames, whatever the Sim's budget: a deep rollback then
        /// takes a few ticks.
        budget_frames: Option<u64>,
        /// Below this frame the replica finalizes nothing (`NotReady`), so its floor stays at frame 0 and a rollback
        /// can go deep.
        hold_final_below: Option<Frame>,
        /// While the replica's frame is in this range, it reports a stalled late-entry re-run whose copy trails the
        /// present by `.1` frames (P5's status line).
        stalled: Option<(std::ops::Range<u64>, u64)>,
        /// While the replica's frame is in this range, it reports a re-run job that isn't stalled, started at the
        /// range's start, whose copy trails the present by `.1` frames (S2's short late-entry job).
        short_job: Option<(std::ops::Range<u64>, u64)>,
        /// If set, the replica's protocol faults and re-run counts (`refresh_misses` among them), written after each
        /// advance and finalize: a test reads what pe-replica counts but the seam doesn't carry.
        seen: Option<Seen>,
        /// (A4) If set, a history job based at this frame reports its root checked, with no base snapshot to read:
        /// a re-base that can't happen. `cancel_history` ends it and counts in `history_cancels`.
        checked_history: Option<Frame>,
        history_cancels: Arc<std::sync::atomic::AtomicU64>,
        /// The frame signature at this frame goes to `sign_frame` with one bit of its root flipped: a machine that signs
        /// a wrong root there while its state is right (M2 F6's signing row).
        bad_root: Option<Frame>,
        /// (@design-reviewer's M1) If set, the next `hold_at` answers `Pending` and the job's `hold_done` then gives
        /// this answer (`hold_scripted` while it runs): a donor whose ask first waited and then came back not yet.
        hold_script: Option<pe_seams::HoldAt>,
        hold_scripted: Option<pe_seams::HoldAt>,
        /// (F5 owed row 3) A history ask (no `at_least`) finds nothing held here: a member that keeps no history.
        refuse_history: bool,
        /// (F5 owed row 2) The next this many history images are checked against a root with one bit flipped: what
        /// this member sees of a donor whose image doesn't build the root it signed.
        bad_history_roots: u32,
        /// (EA's Low on the change log) The view's `final_frame` is always `None`: the replica has settled no record,
        /// whatever agreement's h.
        no_final: bool,
    }

    impl Damaged {
        /// Whether a running job, if one ran before `call`, was cancelled by it: it stopped neither done, failed,
        /// missed nor fed past a frame the source dropped, and no job runs after, or another started in its place.
        fn cancels<T>(&mut self, call: impl FnOnce(&mut Self) -> T) -> (T, bool) {
            let counts = |d: &Self| {
                let r = d.inner.reruns();
                (r.started, r.done + r.failed + r.missed + r.feed_gone)
            };
            let (had, before) = (Replica::rerun_status(&self.inner).job.is_some(), counts(self));
            let out = call(self);
            let after = counts(self);
            let gone = Replica::rerun_status(&self.inner).job.is_none() || after.0 > before.0;
            (out, had && after.1 == before.1 && gone)
        }

        fn note_seen(&self) {
            if let Some(seen) = &self.seen {
                let mut c = seen.lock().expect("the counts");
                (c.faults, c.reruns) = (self.inner.faults(), self.inner.reruns());
                c.rollbacks_above_reached = self.inner.rollbacks_above_reached();
                c.swap_window = (self.inner.t_line_from(), self.inner.rerun_floor());
            }
        }
    }

    /// The Sim's entry source, with a change reported at `from` once ([`Damaged::rewind`]).
    struct Rewound<'a> {
        inner: &'a mut dyn pe_seams::EntrySource,
        from: Option<Frame>,
    }

    impl pe_seams::EntrySource for Rewound<'_> {
        fn final_cut(&self) -> Option<&pe_seams::FinalCut> {
            self.inner.final_cut()
        }
        fn entries_at(&self, frame: Frame) -> Option<&[pe_seams::SignedEntry]> {
            self.inner.entries_at(frame)
        }
        fn entries_for_cut(&self, cut: &Cut, frame: Frame) -> Option<Vec<pe_seams::SignedEntry>> {
            self.inner.entries_for_cut(cut, frame)
        }
        fn kept_from(&self) -> Frame {
            self.inner.kept_from()
        }
        fn keep_final_from(&mut self, cv: Frame, floor: Frame) {
            self.inner.keep_final_from(cv, floor)
        }
        fn take_changed_from(&mut self) -> Option<Frame> {
            match (self.inner.take_changed_from(), self.from.take()) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        }
        fn void_reason(&self, entry: &EntryRef) -> Option<pe_seams::VoidReason> {
            self.inner.void_reason(entry)
        }
        fn voided_on(&self, chain: &pe_seams::ChainId, after: u64, through: u64) -> u64 {
            self.inner.voided_on(chain, after, through)
        }
        fn horizon(&self) -> Option<Frame> {
            self.inner.horizon()
        }
        fn keep_from(&mut self, tail: Frame) {
            self.inner.keep_from(tail)
        }
        fn held_from(&self) -> Option<Frame> {
            self.inner.held_from()
        }
        fn arrived_at(&self, entry: &EntryRef) -> Option<HostTime> {
            self.inner.arrived_at(entry)
        }
        fn entries_spilled(&self, frame: Frame) -> Option<Vec<pe_seams::SignedEntry>> {
            self.inner.entries_spilled(frame)
        }
        fn entries_held(&self, frame: Frame) -> Option<Vec<pe_seams::SignedEntry>> {
            self.inner.entries_held(frame)
        }
        fn entries_past(
            &self,
            heads: &[pe_seams::ChainHead],
            below: Frame,
        ) -> Option<Vec<(pe_seams::ChainId, u64, Frame)>> {
            self.inner.entries_past(heads, below)
        }
    }

    /// The rewound source forwards every read, and the two calls that change the source, to the Sim's (piece (a) of
    /// the pe-app refresh row ruling; @fable-reviewer's Medium on the joiner refresh item). It didn't forward the
    /// horizon, `keep_from` or `held_from` before this row: the replica under [`Damaged`] saw no horizon.
    #[test]
    fn the_rewound_source_forwards_every_read_to_the_sim_s() {
        use pe_seams::EntrySource;
        let mut w = crate::witness::Witness::new();
        let mut s = Rewound { inner: &mut w, from: Some(Frame(7)) };
        assert_eq!(crate::witness::differences(&s), Vec::<&str>::new(), "every read forwarded");
        assert_eq!(s.take_changed_from(), Some(Frame(7)), "the rewind, once");
        s.keep_final_from(Frame(3), Frame(1));
        s.keep_from(Frame(2));
        assert_eq!((w.kept_final, w.kept_tail), (Some((Frame(3), Frame(1))), Some(Frame(2))));
    }

    impl Replica for Damaged {
        fn domain(&self) -> DomainId {
            self.inner.domain()
        }
        fn physics_groups(&self) -> Option<pe_seams::PhysicsGroups> {
            self.inner.physics_groups()
        }
        fn frame(&self) -> Frame {
            self.inner.frame()
        }
        fn set_budget(&mut self, simulated: Duration) {
            let cap = self.budget_frames.map(|n| Duration::from_secs_f64(n as f64 / f64::from(RATE.hz())));
            self.inner.set_budget(cap.map_or(simulated, |c| simulated.min(c)))
        }
        fn set_root_cost(&mut self, cost: Option<Duration>) {
            self.inner.set_root_cost(cost)
        }
        fn advance(&mut self, present: Frame, source: &mut dyn pe_seams::EntrySource) -> pe_seams::Advance {
            let mut present = present;
            if self.half_from.is_some_and(|h| present >= h) {
                let mine = self.inner.frame();
                let (bf, bp) = *self.half_base.get_or_insert((mine, present));
                let allowed = Frame(bf.0 + present.0.saturating_sub(bp.0) / 2);
                if mine > allowed {
                    // A resync's import jumped the replica ahead: the half rate starts again from there.
                    self.half_base = Some((mine, present));
                }
                present = present.min(allowed.max(mine));
            }
            let a = match self.rewind.filter(|(at, _)| present >= *at) {
                Some((_, depth)) => {
                    self.rewind = None;
                    let from = Some(Frame(present.0.saturating_sub(depth)));
                    self.inner.advance(present, &mut Rewound { inner: source, from })
                }
                None => self.inner.advance(present, source),
            };
            if self.at.is_some_and(|at| self.inner.frame() >= at) {
                self.at = None;
                let ids: Vec<_> =
                    self.inner.view().objects.iter().filter(|o| o.hand_of.is_none()).map(|o| o.id).collect();
                let n = ids.into_iter().filter(|id| self.inner.damage_body(*id, [0.01, 0.0, 0.0])).count();
                self.damaged.fetch_add(n as u64, Ordering::SeqCst);
            }
            self.note_seen();
            a
        }
        fn outcome(&self, entry: &EntryRef) -> Option<(Frame, pe_seams::Outcome)> {
            self.inner.outcome(entry)
        }
        fn root_at_cut(
            &mut self,
            cut: &Cut,
            source: &mut dyn pe_seams::EntrySource,
        ) -> Result<pe_seams::Hash, pe_seams::RootError> {
            self.inner.root_at_cut(cut, source)
        }
        fn root_at(
            &mut self,
            frame: Frame,
            source: &mut dyn pe_seams::EntrySource,
        ) -> Result<pe_seams::Hash, pe_seams::RootError> {
            self.inner.root_at(frame, source)
        }
        fn finalize(
            &mut self,
            cut: &pe_seams::FinalCut,
            source: &mut dyn pe_seams::EntrySource,
        ) -> pe_seams::Finalized {
            if self.hold_final_below.is_some_and(|f| self.inner.frame() < f) {
                return pe_seams::Finalized::NotReady;
            }
            let f = self.inner.finalize(cut, source);
            self.note_seen();
            f
        }
        fn replay_to(
            &mut self,
            cut: &Cut,
            source: &mut dyn pe_seams::EntrySource,
        ) -> Result<pe_seams::Hash, pe_seams::RootError> {
            let (out, cancelled) = self.cancels(|d| d.inner.replay_to(cut, source));
            if cancelled && let Some(seen) = &self.seen {
                seen.lock().expect("the counts").replay_cancelled += 1;
            }
            self.note_seen();
            out
        }
        fn tree(&self, root: &pe_seams::Hash) -> Option<Box<dyn pe_seams::Tree + '_>> {
            self.inner.tree(root)
        }
        fn physics_image(&self, root: &pe_seams::Hash) -> Option<pe_seams::PhysicsImage> {
            self.inner.physics_image(root)
        }
        fn set_served(&mut self, roots: &[pe_seams::Hash]) {
            self.inner.set_served(roots)
        }
        fn import_at_cut(
            &mut self,
            group: &pe_seams::GroupSel,
            import: pe_seams::CutImport,
            source: &mut dyn pe_seams::EntrySource,
        ) -> Result<pe_seams::Hash, pe_seams::ImportError> {
            let (out, cancelled) = self.cancels(|d| d.inner.import_at_cut(group, import, source));
            if cancelled && let Some(seen) = &self.seen {
                seen.lock().expect("the counts").import_cancelled += 1;
            }
            self.note_seen();
            out
        }
        // (M2 F5) The signed-image path, forwarded as the cut path is: without these the defaults answered, so every
        // donor in this wrapper refused `NotHeld` and every import failed (@diverge-eng's trace of F6 row 5).
        fn hold_at(
            &mut self,
            at_or_below: Frame,
            at_least: Option<Frame>,
            source: &dyn pe_seams::EntrySource,
        ) -> pe_seams::HoldAt {
            if let Some(answer) = self.hold_script.take() {
                self.hold_scripted = Some(answer);
                return pe_seams::HoldAt::Pending;
            }
            if self.refuse_history && at_least.is_none() {
                return pe_seams::HoldAt::Nothing;
            }
            Replica::hold_at(&mut self.inner, at_or_below, at_least, source)
        }
        fn hold_done(&mut self) -> Option<pe_seams::HoldAt> {
            if let Some(answer) = self.hold_scripted.take() {
                return Some(answer);
            }
            self.inner.hold_done()
        }
        fn cancel_hold(&mut self) {
            self.hold_scripted = None;
            self.inner.cancel_hold()
        }
        fn first_unvouched(&self) -> Option<Frame> {
            pe_seams::Replica::first_unvouched(&self.inner)
        }
        fn rerun_from_signed(
            &mut self,
            frame: Frame,
            root: pe_seams::Hash,
            import: pe_seams::CutImport,
            source: &mut dyn pe_seams::EntrySource,
        ) -> Result<pe_seams::Hash, pe_seams::ImportError> {
            let mut root = root;
            if self.bad_history_roots > 0 {
                self.bad_history_roots -= 1;
                root.0[0] ^= 1;
            }
            self.inner.rerun_from_signed(frame, root, import, source)
        }
        fn history_base_snapshot(&self) -> Option<(Frame, Arc<dyn std::any::Any + Send + Sync>)> {
            if self.checked_history.is_some() {
                return None;
            }
            self.inner.history_base_snapshot()
        }
        fn cancel_history(&mut self) {
            if self.checked_history.take().is_some() {
                self.history_cancels.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            self.inner.cancel_history()
        }
        fn recheck(&mut self, from: Frame, source: &dyn pe_seams::EntrySource) -> Result<(), pe_seams::RootError> {
            self.inner.recheck(from, source)
        }
        fn import_signed(
            &mut self,
            frame: Frame,
            root: pe_seams::Hash,
            import: pe_seams::CutImport,
            source: &mut dyn pe_seams::EntrySource,
        ) -> Result<pe_seams::Hash, pe_seams::ImportError> {
            let (out, cancelled) = self.cancels(|d| d.inner.import_signed(frame, root, import, source));
            if cancelled && let Some(seen) = &self.seen {
                seen.lock().expect("the counts").import_cancelled += 1;
            }
            self.note_seen();
            out
        }
        fn view(&self) -> Arc<FrameView> {
            let v = self.inner.view();
            if !self.no_final {
                return v;
            }
            let mut v = (*v).clone();
            v.final_frame = None;
            Arc::new(v)
        }
        fn world_snapshot(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
            self.inner.world_snapshot()
        }
        fn agreed_snapshot(&self) -> Option<(Frame, Arc<dyn std::any::Any + Send + Sync>)> {
            self.inner.agreed_snapshot()
        }
        fn saved_at_cut(&self, cut: &pe_seams::Cut) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
            self.inner.saved_at_cut(cut)
        }
        fn vote_holds(&self) -> Vec<Frame> {
            self.inner.vote_holds()
        }
        fn refresh_wanted(&self) -> Option<pe_seams::Cut> {
            self.inner.refresh_wanted()
        }
        fn module_sources(&self) -> Vec<(pe_seams::Hash, u64)> {
            self.inner.module_sources()
        }
        fn set_inline_budget(&mut self, budget: Option<std::time::Duration>) {
            self.inner.set_inline_budget(budget)
        }

        fn resim_report(&mut self) -> pe_seams::ResimReport {
            self.inner.resim_report()
        }

        fn rerun_status(&self) -> pe_seams::RerunStatus {
            if let Some(base) = self.checked_history {
                let history = Some(pe_seams::HistoryJob { base, checked: true, behind: 0 });
                return pe_seams::RerunStatus { history, ..self.inner.rerun_status() };
            }
            if let Some((during, gap)) = &self.short_job {
                let f = self.inner.frame().0;
                let job = during.contains(&f).then(|| pe_seams::RerunJob {
                    age: f - during.start,
                    gap: *gap,
                    stalled: false,
                });
                return pe_seams::RerunStatus { job, ..self.inner.rerun_status() };
            }
            let Some((during, gap)) = &self.stalled else { return self.inner.rerun_status() };
            let f = self.inner.frame().0;
            let job = during.contains(&f).then_some(pe_seams::RerunJob { age: 600, gap: *gap, stalled: true });
            pe_seams::RerunStatus { job, stalls: u64::from(f >= during.start), ..self.inner.rerun_status() }
        }
        fn runner_identity(&self) -> Option<pe_seams::RunnerIdentity> {
            self.inner.runner_identity()
        }
        fn sig_points_due(
            &mut self,
            horizon: Option<Frame>,
            max: usize,
            source: &dyn pe_seams::EntrySource,
        ) -> Vec<pe_seams::SigPoint> {
            let mut points = self.inner.sig_points_due(horizon, max, source);
            for p in points.iter_mut().filter(|p| Some(p.frame) == self.bad_root) {
                p.root.0[0] ^= 1;
            }
            points
        }
        fn sig_counts(&self) -> pe_seams::SigCounts {
            self.inner.sig_counts()
        }
        fn module(&self, hash: &pe_seams::Hash) -> Option<bytes::Bytes> {
            self.inner.module(hash)
        }

        fn script_notes(&self) -> pe_seams::replica::ScriptNotes {
            self.inner.script_notes()
        }
    }

    /// `n` members on one hub, each with pe-diverge and a 3 s freeze delay; the last one at half speed from frame 60,
    /// with `status` as its status line (F3's T2 and its n = 2 variant).
    #[allow(clippy::type_complexity)]
    fn half_speed_session(
        n: usize,
        clock: &Arc<dyn FrameClock>,
        hub: &Hub,
        status: &Arc<pe_render::notices::StatusLine>,
    ) -> Vec<(Sim, Arc<FrameSlot>, Vec<String>)> {
        hub_session(n, clock, hub, status, Some(Frame(60)))
    }

    /// [`half_speed_session`] with the last member at half speed from `half_from`, or at full speed with `None`.
    #[allow(clippy::type_complexity)]
    fn hub_session(
        n: usize,
        clock: &Arc<dyn FrameClock>,
        hub: &Hub,
        status: &Arc<pe_render::notices::StatusLine>,
        half_from: Option<Frame>,
    ) -> Vec<(Sim, Arc<FrameSlot>, Vec<String>)> {
        use pe_agree::Node;
        use pe_seams::test_util::TestKeys;
        let keys = TestKeys::new(11, n as u32);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let at = [[-0.5, 1.0, -0.4], [0.5, 1.1, -0.3], [0.0, 1.0, 0.5]];
        let mut sims = Vec::new();
        for (i, feed) in at.iter().take(n).enumerate() {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let inner =
                crate::world::ball_pit_replica(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let damaged = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let half_from = half_from.filter(|_| i == n - 1);
            let replica = Box::new(Damaged {
                inner,
                at: None,
                damaged,
                half_from,
                half_base: None,
                rewind: None,
                budget_frames: None,
                hold_final_below: None,
                stalled: None,
                short_job: None,
                bad_root: None,
                seen: None,
                checked_history: None,
                history_cancels: Arc::default(),
                hold_script: None,
                hold_scripted: None,
                refuse_history: false,
                bad_history_roots: 0,
                no_final: false,
            });
            let slot = Arc::new(FrameSlot::new());
            let mut sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), Arc::new(StillHands(*feed)))
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_diverge(pe_diverge::Config::default(), None)
                .expect("pe-diverge")
                .with_freeze_after(3.0);
            if i == n - 1 {
                sim = sim.with_status(status.clone());
            }
            sims.push((sim, slot, Vec::new()));
        }
        sims
    }

    /// The inviter's network hook in [`join_refresh_run`]: from `at` on, it writes one `Admit` of `joiner` (app.md 4's
    /// inviter, without its messages; M2 F5 on the switch: no join guard, no start record). `written_at` is when it
    /// went and the frame it was stamped at, which net.rs's inviter sends the joiner (`JoinAdmitted`).
    struct AdmitOnce {
        joiner: MemberKey,
        at: HostTime,
        written_at: Arc<std::sync::Mutex<Option<(HostTime, Frame)>>>,
    }

    impl NetHook for AdmitOnce {
        fn on_event(&mut self, _: &NetEvent, _: &mut dyn Agreement, _: &dyn WorldFacts) {}
        /// pe-app's own messages (the joiner's `JoinImported`) are the hook's, as net.rs's hook takes them.
        fn claim(&mut self, _: MemberKey, bytes: &[u8], _: HostTime, _: &dyn Agreement) -> bool {
            crate::join::AppMsg::decode(bytes).is_some()
        }
        fn take_entry(&mut self, world: &dyn WorldFacts, _: &dyn Agreement, now: HostTime) -> Option<Vec<u8>> {
            let mut written = self.written_at.lock().expect("the Admit's time");
            if written.is_some() || now < self.at {
                return None;
            }
            *written = Some((now, world.stamp().expect("take_entry's world names the stamp")));
            Some(pe_seams::Admit::new(self.joiner, crate::genesis::Role::Joiner.perms()).encode().to_vec())
        }
    }

    /// What D's backup hook saw in [`join_refresh_run_with`]'s `backup_on_d`: the first frame its `Inviter` would kick
    /// someone, the kicks it wrote, and the first frame B counted as signed there.
    #[derive(Clone, Debug, Default)]
    struct BackupSeen {
        kick_waiting_at: Option<Frame>,
        kicks_written: u64,
        b_signed_at: Option<Frame>,
    }

    /// Where [`join_refresh_run_with`] hands back D's backup counts (row 5), once D's hook is made.
    type BackupOut = Arc<std::sync::Mutex<Option<Arc<std::sync::Mutex<BackupSeen>>>>>;

    /// D's network hook in the backup row (F5 owed row 5): pe-app's own `Inviter`, driven as net.rs's `MemberHook`
    /// drives it for the backup kick (`note_joined` on each `Joined`, `backup_tick` each tick with the same `signed`
    /// and `last_heard` inputs), on a known admin grant. The admitter, A, reads as never heard here: from D's side A is
    /// gone, so the judgement of B is D's to make (the backup's case).
    struct BackupOnly {
        inv: crate::join::Inviter,
        admitter: MemberKey,
        joiner: MemberKey,
        /// D holds no frame signature from the joiner (its signatures lag far behind, held above its hole): only its
        /// signs of life (`last_heard`) can keep it in.
        unsigned: bool,
        seen: Arc<std::sync::Mutex<BackupSeen>>,
    }

    impl BackupOnly {
        fn new(
            me: MemberKey,
            line: LineId,
            admitter: MemberKey,
            joiner: MemberKey,
            unsigned: bool,
        ) -> (BackupOnly, Arc<std::sync::Mutex<BackupSeen>>) {
            let invite = pe_net_crypto::identity::Invite {
                id: [9; 8],
                key: me.0,
                expiry_unix_s: crate::net::unix_now() + 600,
                addrs: vec!["127.0.0.1:1".parse().expect("an address")],
                pin: None,
            };
            let (_, replies) = std::sync::mpsc::channel();
            let inv = crate::join::Inviter::new(me, line, invite, replies, crate::join::T_JOIN).with_start_grant(true);
            let seen = Arc::new(std::sync::Mutex::new(BackupSeen::default()));
            (BackupOnly { inv, admitter, joiner, unsigned, seen: seen.clone() }, seen)
        }
    }

    impl NetHook for BackupOnly {
        fn on_event(&mut self, _: &NetEvent, _: &mut dyn Agreement, _: &dyn WorldFacts) {}
        fn claim(&mut self, _: MemberKey, bytes: &[u8], _: HostTime, _: &dyn Agreement) -> bool {
            crate::join::AppMsg::decode(bytes).is_some()
        }
        fn on_agree_events(
            &mut self,
            events: &[AgreeEvent],
            agree: &dyn Agreement,
            present: Frame,
            rate_hz: u64,
            now: HostTime,
        ) {
            for e in events {
                if let AgreeEvent::Joined { member, at, undone, by, .. } = e {
                    self.inv.note_joined(*member, *at, *undone, Some(*by), now);
                }
            }
            let pairs = agree.pair_states();
            let (joiner, unsigned) = (self.joiner, self.unsigned);
            let signed = |k: MemberKey| {
                use pe_seams::PairState::{CatchingUp, Unknown};
                !(unsigned && k == joiner)
                    && (pairs.iter()).any(|p| {
                        (p.a == k || p.b == k) && !matches!(p.state, Unknown | CatchingUp { last_in_step: None })
                    })
            };
            let admitter = self.admitter;
            let heard = |k: MemberKey| if k == admitter { None } else { agree.last_heard(k) };
            self.inv.backup_tick(&agree.present(), &signed, &heard, present, rate_hz, now);
            let mut seen = self.seen.lock().expect("the backup's counts");
            if seen.b_signed_at.is_none() && signed(self.joiner) {
                seen.b_signed_at = Some(present);
            }
            if seen.kick_waiting_at.is_none() && self.inv.kick_waiting() {
                seen.kick_waiting_at = Some(present);
            }
        }
        fn take_entry(&mut self, world: &dyn WorldFacts, _: &dyn Agreement, now: HostTime) -> Option<Vec<u8>> {
            if !self.inv.kick_waiting() {
                return None;
            }
            let stamp = world.stamp()?;
            self.inv.take_entry(&[], false, stamp, now)
        }
        fn entry_written(&mut self, written: Result<(), SubmitError>, now: HostTime, agree: &dyn Agreement) {
            if written.is_ok() {
                self.seen.lock().expect("the backup's counts").kicks_written += 1;
            }
            self.inv.entry_written(written, &agree.present(), now);
        }
    }

    /// A member's replica counts in [`join_refresh_run`] ([`Damaged::seen`]): pe-replica's protocol faults and re-run
    /// counts, and the running jobs an import or a rung-1 replay cancelled (pe-replica's `cancel_rerun`, which counts
    /// none), each counted in the wrapper around the call that cancels.
    #[derive(Clone, Copy, Debug, Default)]
    struct SeenCounts {
        faults: u64,
        reruns: pe_replica::rerun::RerunCounts,
        import_cancelled: u64,
        replay_cancelled: u64,
        /// pe-replica's roll-backs to a key above `reached` (`rollbacks_above_reached`): nonzero means the live frame
        /// passed `reached`, a bug ([`assert_no_rollback_above_reached`]).
        rollbacks_above_reached: u64,
        /// (F5 owed row 2) A standing swap's window, as pe-replica holds it now: its lowest late entry L
        /// (`t_line_from`) and its frame T (`rerun_floor`). A donor refuses history asks in (L, T).
        swap_window: (Option<Frame>, Option<Frame>),
    }

    type Seen = Arc<std::sync::Mutex<SeenCounts>>;

    /// [`Damaged`] over `inner` with no damage, its counts kept ([`Damaged::seen`]): the replica as `ball_pit` makes
    /// it, and a row reads what pe-replica counts but the seam doesn't carry.
    fn counted(inner: ReplicaImpl<crate::fault::FaultWorld>) -> Damaged {
        Damaged {
            inner,
            at: None,
            damaged: Arc::default(),
            half_from: None,
            half_base: None,
            rewind: None,
            budget_frames: None,
            hold_final_below: None,
            stalled: None,
            short_job: None,
            bad_root: None,
            seen: Some(Seen::default()),
            checked_history: None,
            history_cancels: Arc::default(),
            hold_script: None,
            hold_scripted: None,
            refuse_history: false,
            bad_history_roots: 0,
            no_final: false,
        }
    }

    /// The tripwire for the live frame passing `reached` (the macOS overflow of pe-replica's roll-back depth, ticket
    /// pe-replica-rebase-on-floor-roll-back-returns-a-f): pe-replica clamps such a roll-back's depth to 0 and counts
    /// it, and a row that reads the count fails on any, in every build, so a red run points at the ticket.
    fn assert_no_rollback_above_reached(who: &str, n: u64, seen: &str) {
        assert_eq!(
            n, 0,
            "{who} rolled back to a key above `reached` {n} time(s): the live frame passed `reached` (pe-replica's \
             rollbacks_above_reached; ticket pe-replica-rebase-on-floor-roll-back-returns-a-f): {seen}"
        );
    }

    /// A member of [`join_refresh_run`]: its Sim, its replica's counts and its agreement's events.
    type JoinSim = (Sim, Seen, Arc<std::sync::Mutex<Vec<AgreeEvent>>>);

    /// What one member of [`join_refresh_run`] saw.
    #[derive(Debug, Default)]
    struct JoinMember {
        diverge: pe_diverge::Counters,
        /// pe-replica's protocol faults and re-run counts ([`Damaged::seen`]).
        replica_faults: u64,
        reruns: pe_replica::rerun::RerunCounts,
        /// Agreement's faults, as it reported them.
        agree_faults: Vec<String>,
        /// Running jobs an import, and a rung-1 replay, cancelled ([`SeenCounts`]).
        import_cancelled: u64,
        replay_cancelled: u64,
        /// Whether a re-run job still ran at the end.
        job_open: bool,
        final_frame: Option<Frame>,
        /// Roll-backs to a key above `reached` ([`SeenCounts`]).
        rollbacks_above_reached: u64,
    }

    /// What [`join_refresh_run`] saw.
    #[derive(Debug, Default)]
    struct JoinSeen {
        /// The frame A's `Admit` of B was stamped at.
        e: Frame,
        /// B's history fetches (M2 F5 D): started, done, and the longest, ns, on the run's scripted host time.
        history: (u64, u64, u64),
        /// The longest fetch's real time: the sum of B's measured tick times from the fetch's start to its re-run's
        /// swap. Scripted time moves one frame a tick while a tick may step up to the keep-up cap in real time.
        history_real: Duration,
        /// (A4; C5 (b)) B's longest single tick while a fetch ran, and the frames it signed hand entries in then: the
        /// world keeps reacting, so ticks stay short and the hands keep going.
        history_tick_max: Duration,
        /// Every such tick's time, in order: [`assert_ticks`] bounds their median, so one tick a busy machine preempted
        /// doesn't decide the row.
        history_ticks: Vec<Duration>,
        history_hand_frames: (u64, u64),
        /// (M2 A4 S2) B's ticks with a history job open, and those whose status said how far behind it is (the
        /// user's indicator during a background catch-up).
        history_behind_shown: (u64, u64),
        /// When B's import ended (`Sim::joining` false), in frames after E; `None` if it hadn't by the end.
        joined_after: Option<u64>,
        a: JoinMember,
        c: JoinMember,
        /// D, in the three-founder run.
        d: Option<JoinMember>,
        b: JoinMember,
        /// The most entries, and bytes as pe-agree's hold counts them (payload + 200), B's agreement held below E at
        /// once (S2 v1.28's `entries_held`, read over the 4 s below E after each tick).
        held_most: (usize, usize),
        /// B's join failure, if it failed, its present set's size at the end, and its notices about joining and
        /// history (the row's diagnosis when no fetch ran).
        b_failed: Option<String>,
        b_present: usize,
        /// A's pairs in step on a frame in the run's last 4 s, of all its pairs.
        pairs_in_step: (usize, usize),
        /// (A7) Whether B's own fold ended its membership: a history re-base far below its base must say nothing
        /// (@world-chunks' re-base guard keeps the present set until every chain relinks).
        b_removed: Option<crate::join::OwnEnd>,
        /// (M2 F6 D item 9, @fable-reviewer) Founder ticks where B, shown there as joining, held `h` 2 s
        /// or more, and those whose settling line named B then.
        joiner_held: (u64, u64),
        /// Each founder's longest tick among those that took an image ask (as a donor: a hold's job starts there, or a
        /// state held at once is served), and among those that answered one (a pending hold's answer is served
        /// there), by founder (@engine-architect: both under one frame period once the re-step is off the thread).
        donor_ask_tick_max: [Duration; 3],
        donor_answer_tick_max: [Duration; 3],
        /// The phases of each founder's longest tick that took or answered an image ask, ms.
        donor_tick_phases: [String; 3],
        /// (A4) The phases of B's longest tick while a fetch ran, ms (@engine-architect: which phase, if it's over a
        /// frame period).
        history_tick_phases: String,
        /// (A4) The frame of B's history job's swap, and that tick's time (apart from `history_tick_max`).
        history_swap: (u64, Duration),
        /// (A4) The last frame at which B's h was more than 2 s behind A's: B's relink had drained by the next one
        /// (the drain time for f6-plan.md; @engine-architect).
        b_behind_until: u64,
        /// (Fix (a)) B's ticks from the tick after its import, and those its chain grew in (its hands go out every
        /// tick); B's chain head last seen.
        b_hands_after_import: (u64, u64),
        b_head: u64,
        /// The frame of the image B's join imported, and the history fetches B started in its first 10 s from the
        /// `Admit`'s stamp (fix (a): a base about 1 s above the `Admit` meets an entry still in flight only when a
        /// member's link is slow; with none slow, 0).
        b_image_at: Option<Frame>,
        early_fetches: u64,
        /// B's own `Admit` sent with its image asks and with its first actions (A1, C4 (b)).
        b_admits_sent: u64,
        /// (@engine-architect's checks on B's missing hands) The first frame B's agreement held A's `Admit` at its
        /// stamp (`entries_at(E)`), the first frame B's own world held B's two hands, and B's `kept_from` / horizon
        /// every 2 s from its import.
        b_admit_linked: Option<u64>,
        b_own_hands_from: Option<u64>,
        b_link_trace: Vec<String>,
        /// (A4) Ticks from B's first history fetch on in which B didn't count itself present (@world-chunks' re-base
        /// guard keeps the present set through the relink: none).
        b_absent_ticks: u64,
        /// A's pairs not in step on a frame in the run's last 4 s, each with its state.
        out_pairs: Vec<String>,
        /// Each member (by index: founders, then B) whose world, 2 s past the `Admit`'s stamp, didn't hold B's two
        /// hands, with the first frame it was seen so: an `Admit` the fold takes makes the hands in every world
        /// (@engine-architect: the fold and the world agree on members).
        b_hands_missing: Vec<(usize, u64)>,
        /// Whether B counts itself in its own present set at the end (its chains relinked after a history re-base).
        b_self_present: bool,
        /// B's history fetch as last seen: its joiner's state, the holder asked, and why each refused holder was
        /// passed over; and whether a history check was still open at the end.
        b_history: String,
        /// (F5 owed row 2) Each holder B's history fetch asked, when, and every founder's swap window (L, T) then.
        history_asks: Vec<String>,
        /// History images B checks against a flipped root (row 2's planted mismatch): any other is a finding.
        planted_mismatches: u64,
        b_notices: Vec<String>,
        /// Whether B's status still said it was catching up at the end (row 3: never, once its fetch gave up).
        b_catching_up_at_end: bool,
        /// (S1, the no-keeper serve guard) With `probe_b`: from 2 s after B's pairs first read out of sync, or
        /// after its history fetch's swap, A asks B for an image of the last 5 s every 5 s to the run's end; B's
        /// donor counters' change since the first ask: (images offered, asks refused).
        b_probe: Option<(u64, u64)>,
        /// (S1, fable-reviewer's (c)) With `probe_b` and a keeper: while B's history fetch runs (it lacks entries, the
        /// fetch hasn't swapped), A asks B every 1.5 s as a joiner would, at or above a second back. A's asks then, and
        /// what B answered by the swap: offered, refused, and of those `NotYet`.
        b_mid_fetch: Option<(u64, u64, u64, u64)>,
        /// (S1, @engine-architect's lifetime check) With `probe_b`: the lowest stamp B's world lacked
        /// (`RerunStatus::lacked_from`) seen before its history fetch's swap, and what it read 2 s after the swap.
        b_lacked: (Option<Frame>, Option<Option<Frame>>),
        /// B's own pairs not in step at the end, as B's agreement reads them.
        b_out_pairs: Vec<String>,
        /// B's tick time while it held entries below E, and otherwise: (ticks, mean, longest), wall time.
        tick_holding: (u64, Duration, Duration),
        tick_rest: (u64, Duration, Duration),
        /// Each member's final frame (A, C, B) at each whole second.
        finality: Vec<(u64, [Option<u64>; 3])>,
        /// When A's `Admit` went (the join guard may hold it past 3 s), and the run's last frame.
        admit_at: Option<HostTime>,
        last_frame: u64,
    }

    impl JoinSeen {
        /// Every member, named.
        fn members(&self) -> Vec<(&'static str, &JoinMember)> {
            let mut v = vec![("A", &self.a), ("C", &self.c)];
            v.extend(self.d.as_ref().map(|d| ("D", d)));
            v.push(("B", &self.b));
            v
        }

        /// Each member's longest stand-still of finality once B is in, in whole seconds (A, C, B).
        fn longest_still(&self) -> [u64; 3] {
            let after: Vec<_> = self.finality.iter().filter(|(_, ff)| ff[2].is_some()).collect();
            std::array::from_fn(|i| {
                let (mut run, mut most) = (0, 0);
                for w in after.windows(2) {
                    run = if w[1].1[i] == w[0].1[i] { run + 1 } else { 0 };
                    most = most.max(run);
                }
                most
            })
        }

        /// The time at quantile `q` (0 to 1) of B's ticks while a fetch ran, its swap's apart; zero if none ran.
        fn history_tick_at(&self, q: f64) -> Duration {
            let mut t = self.history_ticks.clone();
            t.sort_unstable();
            let i = ((t.len().saturating_sub(1)) as f64 * q).round() as usize;
            t.get(i).copied().unwrap_or_default()
        }

        /// How many of B's ticks while a fetch ran took over `frames` frame periods, its swap's apart.
        fn history_ticks_over(&self, frames: u32) -> usize {
            let frame = Duration::from_nanos(1_000_000_000 / u64::from(RATE.hz()));
            self.history_ticks.iter().filter(|t| **t > frame * frames).count()
        }
    }

    impl std::fmt::Display for JoinSeen {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            writeln!(
                f,
                "Admit at {:?} s stamped at frame {}, B's import ended {:?} frames after it; last frame {}",
                self.admit_at.map(|t| t.0 as f64 / 1e9),
                self.e.0,
                self.joined_after,
                self.last_frame
            )?;
            for (who, m) in self.members() {
                let (d, r) = (&m.diverge, &m.reruns);
                writeln!(
                    f,
                    "{who}: final {:?}; desyncs {} (episodes {}), rechecks {} (changed {}), takes {} (failed {}), rung \
                     failures {}, images imported {} (failed {}); \
                     replica faults {}, roll-backs above reached {}, refresh misses {}; re-runs started {}, done {}, \
                     missed {}, failed {}, no base {}, feed gone {}, cancelled by an import {} or a replay {}, open at \
                     the end {}; agreement faults {:?}",
                    m.final_frame.map(|f| f.0),
                    d.desyncs,
                    d.episodes,
                    d.rechecks,
                    d.rechecks_changed,
                    d.takes,
                    d.takes_failed,
                    d.rung_failures,
                    d.images_imported,
                    d.image_failures,
                    m.replica_faults,
                    m.rollbacks_above_reached,
                    r.refresh_misses,
                    r.started,
                    r.done,
                    r.missed,
                    r.failed,
                    r.no_base,
                    r.feed_gone,
                    m.import_cancelled,
                    m.replay_cancelled,
                    m.job_open,
                    m.agree_faults
                )?;
            }
            writeln!(
                f,
                "B's history fetches: {} started, {} done; the longest {:.3} s on scripted host time, {:.3} s of B's \
                 real tick time; while one ran, B's ticks took a median {:.2} ms and a 99th percentile {:.2} ms, {} of {} over a frame and {} over three, its \
                 longest {:.1} ms ({}), its swap's tick {:.1} ms at frame {}, and its chain grew in {} of {} ticks; \
                 ticks B didn't count itself present from its first fetch on: {}",
                self.history.0,
                self.history.1,
                self.history.2 as f64 / 1e9,
                self.history_real.as_secs_f64(),
                self.history_tick_at(0.5).as_secs_f64() * 1e3,
                self.history_tick_at(0.99).as_secs_f64() * 1e3,
                self.history_ticks_over(1),
                self.history_ticks.len(),
                self.history_ticks_over(3),
                self.history_tick_max.as_secs_f64() * 1e3,
                self.history_tick_phases,
                self.history_swap.1.as_secs_f64() * 1e3,
                self.history_swap.0,
                self.history_hand_frames.1,
                self.history_hand_frames.0,
                self.b_absent_ticks
            )?;
            writeln!(f, "B held below E at most {} entries, {} bytes (cap 4 MiB)", self.held_most.0, self.held_most.1)?;
            writeln!(f, "B's join failed: {:?}; B's present set at the end: {}", self.b_failed, self.b_present)?;
            writeln!(
                f,
                "A's pairs in step at the end: {} of {}; out: {:?}",
                self.pairs_in_step.0, self.pairs_in_step.1, self.out_pairs
            )?;
            writeln!(
                f,
                "Each founder's longest tick (frame period 16.7 ms) that took an image ask: {:?}; that answered one: \
                 {:?}; the longer's phases: {:?}; B's join imported the image at {:?}; B's history fetches in its \
                 first 10 s: {}; B's own Admit sent {} times; hold makings read in over advances (asks deferred, \
                 most advances): {:?}",
                self.donor_ask_tick_max,
                self.donor_answer_tick_max,
                self.donor_tick_phases,
                self.b_image_at,
                self.early_fetches,
                self.b_admits_sent,
                (self.members().into_iter())
                    .map(|(who, m)| (who, m.reruns.hold_preps_deferred, m.reruns.hold_prep_advances_most))
                    .collect::<Vec<_>>()
            )?;
            writeln!(
                f,
                "B removed by its own fold: {:?}; B counts itself present: {}",
                self.b_removed, self.b_self_present
            )?;
            writeln!(f, "B's history fetch, last seen: {}", self.b_history)?;
            writeln!(
                f,
                "B's h last more than 2 s behind A's at frame {} ({:.1} s after the Admit)",
                self.b_behind_until,
                self.b_behind_until.saturating_sub(self.e.0) as f64 / f64::from(RATE.hz())
            )?;
            writeln!(
                f,
                "Members (founders, then B) without B's two hands 2 s past the Admit: {:?}",
                self.b_hands_missing
            )?;
            writeln!(
                f,
                "B: A's Admit first held at its stamp at frame {:?}; B's own hands first in its world at {:?}; \
                 B's chain grew in {} of {} ticks from its import; trace {:?}",
                self.b_admit_linked,
                self.b_own_hands_from,
                self.b_hands_after_import.1,
                self.b_hands_after_import.0,
                self.b_link_trace
            )?;
            writeln!(f, "B's notices on joining and history: {:?}", self.b_notices)?;
            writeln!(
                f,
                "B's ticks while holding (n, mean, max) {:?}, otherwise {:?}",
                self.tick_holding, self.tick_rest
            )?;
            writeln!(f, "longest finality stand-still once B is in, s (A, C, B): {:?}", self.longest_still())?;
            write!(f, "final frames by second (A, C, B): {:?}", self.finality)
        }
    }

    /// A row's entry log on disk (P2-8's spill on SimFs), as the app gives every session node.
    fn spill_log() -> pe_agree::spill::Spill<pe_agree::store::SimFs> {
        pe_agree::spill::Spill::create(
            pe_agree::store::SimFs::new(),
            std::path::Path::new("spill"),
            pe_agree::spill::DEFAULT_CAP_BYTES,
        )
        .expect("a spill")
    }

    /// One tick of a [`join_refresh_run`] member, timed (wall time).
    fn timed_tick(sim: &mut Sim, now: HostTime) -> Duration {
        let t = Instant::now();
        sim.tick(now);
        t.elapsed()
    }

    /// (M2 F5 D on the switch; F6's row 5, the freeze @coordinator-opus asked measured, ruling A 2026-12-09) A and a
    /// slow C (and D, `with_d`) over the test Hub on scripted host time, then joiner B, started as net.rs starts one
    /// (agreement awaiting its base, an empty replica, `Sim::join_from_image`). A's `Admit` goes at `age_s` + 10 s.
    /// C's whole link is held from 10 s until 5 s after the `Admit` (the Hub's `hold` on every lane: an outage, as
    /// pe-net's connection stalls its lanes together; @engine-architect, 2026-12-09). B starts unlinked to C, so its
    /// image comes from A or D: B's base, about 10 s behind its donor, is then above entries C stamped up to `age_s`
    /// seconds before it, which reach B only after its import. B's agreement raises `BelowBase` for them, and B
    /// fetches history from a holder: the image becomes a re-run job's base beside the live world, which keeps
    /// reacting (A4, the user's C5 (b)). Every node keeps its entry log on disk, as the app's do. Links take 25 ms.
    /// Runs `after_s` seconds past B's start. Every member's re-run jobs and a donor's hold run on threads of their own,
    /// as a build runs them (`crate::world::threaded`; @engine-architect: the row's tick budgets are judged on that
    /// wiring, which `cfg!(test)` would otherwise keep on the simulation thread).
    fn join_refresh_run(age_s: f64, with_d: bool, after_s: u64, held_lane: Option<Lane>) -> JoinSeen {
        join_refresh_run_with(age_s, with_d, after_s, held_lane, false, None, false, false)
    }

    /// [`join_refresh_run`] with D running the backup kick (row 5): what D's backup saw, with the run's.
    fn join_refresh_run_backup(age_s: f64, after_s: u64) -> (JoinSeen, BackupSeen) {
        let backup = Arc::new(std::sync::Mutex::new(None));
        let seen = join_refresh_run_with(age_s, true, after_s, None, false, Some(backup.clone()), false, false);
        let b = backup
            .lock()
            .expect("the backup")
            .take()
            .map(|s: Arc<std::sync::Mutex<BackupSeen>>| s.lock().expect("the backup's counts").clone());
        (seen, b.expect("D's backup ran"))
    }

    /// [`join_refresh_run`]; with `no_keeper`, no founder holds a history image (each answers a history ask `NotHeld`,
    /// as a member keeps none that old), while the join's own image is served as usual.
    #[allow(clippy::too_many_arguments)]
    fn join_refresh_run_with(
        age_s: f64,
        with_d: bool,
        after_s: u64,
        held_lane: Option<Lane>,
        no_keeper: bool,
        backup: Option<BackupOut>,
        bad_first_history: bool,
        probe_b: bool,
    ) -> JoinSeen {
        use pe_agree::Node;
        use pe_seams::test_util::TestKeys;
        const LINK_NS: i64 = 25_000_000;
        let hz = u64::from(RATE.hz());
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(23, 4);
        let (a, c, b, d) = (keys.key(0), keys.key(1), keys.key(2), keys.key(3));
        let founders: Vec<usize> = if with_d { vec![0, 1, 3] } else { vec![0, 1] };
        let nf = founders.len();
        let mut members: Vec<MemberKey> = founders.iter().map(|&i| keys.key(i)).collect();
        members.sort();
        let line = pe_world::preset::m1_line();
        let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
        let hub = Hub::default();
        for from in [a, b, c, d] {
            for to in [a, b, c, d] {
                if from != to {
                    hub.delay.lock().expect("the delays").insert((from, to), LINK_NS);
                    if from != c {
                        hub.in_order.lock().expect("the in-order links").insert((from, to), 0);
                    }
                }
            }
        }
        let damaged =
            |inner: ReplicaImpl<crate::fault::FaultWorld>| Damaged { refuse_history: no_keeper, ..counted(inner) };
        // C's whole link is held from 10 s until 5 s after the Admit, every lane, as a real outage stalls them all
        // together (@engine-architect's ruling: the outage allowance is for a silent link, @fable-reviewer's rule);
        // or only `held_lane` (a thin link: pe-net sends by strict lane priority, so Action lags while Protocol keeps
        // the link heard; @coordinator-opus's second case).
        *hub.hold_lane.lock().expect("the hold lane") = held_lane;
        let admit_ns = ((age_s + 10.0) * 1e9) as i64;
        // An age of 0 holds nothing: no member is slow (the no-delay case, @engine-architect's measure under fix (a)).
        for to in [a, b, d].into_iter().filter(|_| age_s > 0.0) {
            hub.hold.lock().expect("the holds").insert((c, to), (10_000_000_000, admit_ns + 5_000_000_000));
        }
        let written_at = Arc::new(std::sync::Mutex::new(None));
        let mut sims: Vec<JoinSim> = Vec::new();
        for &i in &founders {
            let me = keys.key(i);
            // Every session node keeps its entry log on disk, as the app gives it one (net::with_spill): keep_s
            // bounds memory only (@coordinator-opus's ruling, 2026-12-09).
            let node = Node::new(
                crate::genesis::world_node(line, members.clone(), genesis.clone()),
                Box::new(keys.signer(i)),
                Box::new(keys.clone()),
                HostTime(0),
            )
            .with_spill(Box::new(spill_log()));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            // Jobs on threads of their own, as a build runs them (@engine-architect: every tick budget is judged on
            // that wiring; `cfg!(test)` would keep them on the simulation thread).
            let inner =
                crate::world::ball_pit_threaded(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let replica = damaged(inner);
            let counts = replica.seen.clone().expect("counted");
            let log = Arc::new(std::sync::Mutex::new(Vec::new()));
            let mut hook: Option<Box<dyn NetHook>> = (me == a).then(|| {
                Box::new(AdmitOnce { joiner: b, at: HostTime(admit_ns), written_at: written_at.clone() })
                    as Box<dyn NetHook>
            });
            if me == d
                && let Some(out) = &backup
            {
                let (h, seen) = BackupOnly::new(d, line, a, b, true);
                *out.lock().expect("the backup") = Some(seen);
                hook = Some(Box::new(h));
            }
            let slot = Arc::new(FrameSlot::new());
            let sim = Sim::new(Box::new(node), Box::new(replica), clock.clone(), slot, Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), Arc::new(SweepHands::until(HostTime(i64::MAX))))
                .with_transport(Box::new(Port::new(me, hub.clone())), hook)
                // The test Hub reports no link events: the links are up from the start, as the session's are
                // (session.rs gives `with_linked`); a history fetch asks only members whose link is up.
                .with_linked(members.iter().copied().filter(|k| *k != me).collect())
                .with_event_log(log.clone())
                .with_diverge(pe_diverge::Config::default(), None)
                .expect("pe-diverge");
            sims.push((sim, counts, log));
        }
        let mut seen = JoinSeen { planted_mismatches: u64::from(bad_first_history), ..JoinSeen::default() };
        let mut joined_at = None;
        let (mut holding, mut rest) = (Vec::new(), Vec::new());
        let mut end = None;
        // B's fetches seen started and done, whether one runs, and its real time so far.
        let (mut fetches, mut done, mut fetching, mut real) = (0u64, 0u64, false, Duration::ZERO);
        let mut last_head = 0u64;
        let mut last_asked: Option<MemberKey> = None;
        let mut history_swaps = 0u64;
        // (S1) The probe: from 2 s after B's pairs first read out of sync, or after its history fetch's swap, A asks B
        // for an image every 5 s to the run's end; B's donor counters at the first ask.
        let mut probe_from: Option<(u64, u64)> = None;
        let mut probe_due: Option<u64> = None;
        // (S1) The mid-fetch probe: B's counters at A's first ask, and the frame of A's next one.
        let mut mid_from: Option<(u64, u64, u64)> = None;
        let mut mid_due = 0;
        for f in 1.. {
            let now = clock.host_time_of(Frame(f));
            if probe_b
                && sims.len() > nf
                && let Some(bk) = sims[nf].0.local_member()
            {
                let out = (sims[nf].0.agree.pair_states().iter())
                    .any(|v| (v.a == bk || v.b == bk) && matches!(v.state, pe_seams::PairState::Desynced { .. }));
                // Or once its history came: a fetch's swap is the cure (@engine-architect's lifetime check).
                let cured = sims[nf].0.stats().history_done > 0;
                let lacked = sims[nf].0.replica.rerun_status().lacked_from;
                if !cured && let Some(l) = lacked {
                    seen.b_lacked.0 = Some(seen.b_lacked.0.map_or(l, |m| m.min(l)));
                }
                let fetching = sims[nf].0.history_check.as_ref().is_some_and(|c| c.swaps.is_some());
                let d = sims[nf].0.diverge_counters().cloned().unwrap_or_default();
                let not_yets = sims[nf].0.stats().image_not_yets;
                if !no_keeper && !cured && lacked.is_some() && fetching && f >= mid_due {
                    let (offered, refused, _) = *mid_from.get_or_insert((d.images_offered, d.image_refused, not_yets));
                    let asks = seen.b_mid_fetch.map_or(0, |m| m.0) + 1;
                    seen.b_mid_fetch = Some((asks, d.images_offered - offered, d.image_refused - refused, 0));
                    let line = sims[0].0.agree.line();
                    let ask = sims[0].0.diverge.as_mut().expect("pe-diverge");
                    // A joiner's ask: no image below a second back (its `Admit`), none above the present.
                    ask.d.ask_image(bk, line, Frame(f), Some(Frame(f - hz)), now);
                    mid_due = f + 3 * hz / 2;
                }
                // What B answered, read until its swap (an answer pending then is counted at the swap).
                if let (Some((offered, refused, ny)), Some(m)) = (mid_from, seen.b_mid_fetch.as_mut())
                    && !cured
                {
                    *m = (m.0, d.images_offered - offered, d.image_refused - refused, not_yets - ny);
                }
                if (out || cured) && probe_due.is_none() {
                    probe_due = Some(f + 2 * hz);
                }
                let d = sims[nf].0.diverge_counters().cloned().unwrap_or_default();
                if probe_due.is_some_and(|due| f >= due) {
                    probe_from.get_or_insert((d.images_offered, d.image_refused));
                    if cured && seen.b_lacked.1.is_none() {
                        seen.b_lacked.1 = Some(lacked);
                    }
                    let line = sims[0].0.agree.line();
                    let ask = sims[0].0.diverge.as_mut().expect("pe-diverge");
                    // A lower bound 5 s back: the no-keeper wrapper refuses every ask without one (a history fetch's),
                    // and B's lacking world is the one above its given-up hole.
                    ask.d.ask_image(bk, line, Frame(f), Some(Frame(f - 5 * hz)), now);
                    probe_due = Some(f + 5 * hz);
                }
                if let Some((offered, refused)) = probe_from {
                    seen.b_probe = Some((d.images_offered - offered, d.image_refused - refused));
                }
            }
            hub.now.store(now.0, Ordering::SeqCst);
            for (i, (sim, _, _)) in sims.iter_mut().take(nf).enumerate() {
                let (asks, answers) = (sim.stats().image_asks, sim.stats().image_answers);
                let phases = sim.stats().phases.clone();
                let took = timed_tick(sim, now);
                let asked = sim.stats().image_asks > asks || sim.stats().image_answers > answers;
                if asked && took > seen.donor_ask_tick_max[i].max(seen.donor_answer_tick_max[i]) {
                    seen.donor_tick_phases[i] = phase_ms(&sim.stats().phases, &phases);
                }
                // A donor's tick that took an image ask (a hold's driver-side part, or a state held at once served)
                // and one that answered it (a pending hold's answer served): both under one frame period
                // (@engine-architect: the re-step runs off the simulation thread).
                if sim.stats().image_asks > asks {
                    seen.donor_ask_tick_max[i] = seen.donor_ask_tick_max[i].max(took);
                }
                if sim.stats().image_answers > answers {
                    seen.donor_answer_tick_max[i] = seen.donor_answer_tick_max[i].max(took);
                }
            }
            // (M2 F6 D item 9) B holds `h` at its `Admit` until it has its world: no founder names it while showing it
            // as joining.
            if let Some(b) = sims.get(nf).and_then(|(s, _, _)| s.local_member()) {
                for (sim, _, _) in sims.iter().take(nf) {
                    let held = sim.agree.horizon_holder().is_some_and(|(k, _)| k == b)
                        && crate::settling::held_long(Frame(f), sim.agree.horizon(), RATE.hz());
                    if held && sim.joiners.keys(Instant::now()).contains(&b) {
                        seen.joiner_held.0 += 1;
                        // B's key in hex, as every wording names it (@fable-reviewer: not `player()`,
                        // whose lowercase "player" the status line capitalizes).
                        let hex: String = b.0[..4].iter().map(|x| format!("{x:02x}")).collect();
                        let named = |t: &Option<String>| t.as_deref().is_some_and(|t| t.contains(&hex));
                        seen.joiner_held.1 += u64::from(named(&sim.status_settling));
                    }
                }
            }
            if let (None, Some((t, _))) = (seen.admit_at, *written_at.lock().expect("the Admit's time")) {
                seen.admit_at = Some(t);
            }
            // B's hands in each member's world from 2 s past the Admit's stamp on (the view's lag allowed).
            if sims.len() > nf && f > seen.e.0 + 2 * hz {
                let b = sims[nf].0.local_member();
                for (i, (sim, _, _)) in sims.iter().enumerate() {
                    let hands = (sim.published.as_ref()).map_or(0, |v| {
                        v.objects.iter().filter(|o| o.hand_of.is_some_and(|(k, _)| Some(k) == b)).count()
                    });
                    // B's own world from the tick after its import (fix (a): the image holds its hands).
                    let due = i < nf || joined_at.is_some_and(|j| f > j + 1);
                    if due && hands != 2 && !seen.b_hands_missing.iter().any(|(j, _)| *j == i) {
                        seen.b_hands_missing.push((i, f));
                    }
                }
            }
            if sims.len() > nf {
                let a_key = sims[0].0.local_member();
                let bs = &sims[nf].0;
                let admit = bs.agree.entries_at(seen.e).is_some_and(|es| {
                    es.iter().any(|e| e.entry.class == pe_seams::Class::Protocol && Some(e.entry.author) == a_key)
                });
                if admit && seen.b_admit_linked.is_none() {
                    seen.b_admit_linked = Some(f);
                }
                let me = bs.local_member();
                let own = (bs.published.as_ref())
                    .map_or(0, |v| v.objects.iter().filter(|o| o.hand_of.is_some_and(|(k, _)| Some(k) == me)).count());
                if own == 2 && seen.b_own_hands_from.is_none() {
                    seen.b_own_hands_from = Some(f);
                }
                if bs.stats().join_image_at.is_some() && f % (2 * hz) == 0 && seen.b_link_trace.len() < 16 {
                    seen.b_link_trace.push(format!(
                        "{f}: kept_from {}, h {:?}, Admit held {admit}, own hands {own}",
                        bs.agree.kept_from().0,
                        bs.agree.horizon().map(|h| h.0)
                    ));
                }
            }
            if sims.len() > nf {
                let phases = sims[nf].0.stats().phases.clone();
                let took = timed_tick(&mut sims[nf].0, now);
                let bs = &sims[nf].0;
                let st = bs.stats();
                // From the tick after B's import on (fix (a): its `Admit` is in its image), and through a history
                // fetch's relink (the guard keeps the present set).
                let imported = joined_at.is_some_and(|j| f > j + 1);
                if imported && !bs.local_member().is_some_and(|me| bs.agree.present().contains(&me)) {
                    seen.b_absent_ticks += 1;
                }
                // B's hands go out every tick from the tick after its import (fix (a), @engine-architect's row).
                if imported {
                    let head = bs.local.as_ref().map_or(0, |l| l.chain.head().1);
                    seen.b_hands_after_import.0 += 1;
                    seen.b_hands_after_import.1 += u64::from(head > seen.b_head);
                    seen.b_head = head;
                }
                // (Fix (a), @engine-architect) The history fetches a fresh joiner starts in its first 10 s.
                if f == seen.e.0 + 10 * hz {
                    seen.early_fetches = st.history_fetches;
                    seen.b_admits_sent = st.own_admits_sent;
                }
                if st.history_fetches > fetches {
                    fetches = st.history_fetches;
                    if !fetching {
                        (fetching, real) = (true, Duration::ZERO);
                    }
                }
                if let Some(j) = bs.image_join.as_ref().filter(|r| r.inviter.is_none()).and_then(|r| r.joiner.as_ref())
                {
                    let asked = j.asked();
                    if asked.is_some() && asked != last_asked {
                        let windows: Vec<String> = (sims[..nf].iter())
                            .map(|(s, c, _)| {
                                let (l, t) = c.lock().expect("the counts").swap_window;
                                let who = s.local_member().map(crate::leave::player).unwrap_or_default();
                                format!("{who}: L {:?} T {:?}", l.map(|f| f.0), t.map(|f| f.0))
                            })
                            .collect();
                        seen.history_asks.push(format!(
                            "frame {f}: asking {:?}; windows {windows:?}",
                            asked.map(crate::leave::player)
                        ));
                    }
                    last_asked = asked;
                    seen.b_history = format!(
                        "frame {f}: {:?}, asking {:?}, refused {:?}; check open {}",
                        j.state(),
                        j.asked().map(crate::leave::player),
                        j.refused.iter().map(|(k, w)| (crate::leave::player(*k), w.clone())).collect::<Vec<_>>(),
                        bs.history_check.is_some()
                    );
                }
                let swaps = bs.replica.rerun_status().history_swaps;
                let (ha, hb) = (sims[0].0.agree.horizon(), bs.agree.horizon());
                if fetches > 0 && hb.is_none_or(|b| ha.is_some_and(|a| b.0 + 2 * hz < a.0)) {
                    seen.b_behind_until = f;
                }
                if fetching && swaps > history_swaps {
                    // The history job's swap, timed apart (its allowance, [`assert_ticks`]).
                    real += took;
                    seen.history_swap = (f, seen.history_swap.1.max(took));
                } else if fetching {
                    real += took;
                    // (A4) The world keeps reacting: each tick stays short, and the hands keep signing.
                    if took > seen.history_tick_max {
                        seen.history_tick_phases = phase_ms(&st.phases, &phases);
                    }
                    seen.history_tick_max = seen.history_tick_max.max(took);
                    seen.history_ticks.push(took);
                    let head = bs.local.as_ref().map_or(0, |l| l.chain.head().1);
                    seen.history_hand_frames.0 += 1;
                    seen.history_hand_frames.1 += u64::from(head > last_head);
                    last_head = head;
                } else {
                    last_head = bs.local.as_ref().map_or(0, |l| l.chain.head().1);
                }
                history_swaps = swaps;
                if bs.replica.rerun_status().history.is_some() {
                    seen.history_behind_shown.0 += 1;
                    seen.history_behind_shown.1 +=
                        u64::from(bs.status_own.as_deref().is_some_and(|t| t.starts_with("Behind by")));
                }
                if st.history_done > done {
                    done = st.history_done;
                    fetching = false;
                    seen.history_real = seen.history_real.max(real);
                }
                let below = seen.e.0.saturating_sub(4 * hz)..seen.e.0;
                let held: Vec<_> = below.flat_map(|g| bs.agree.entries_held(Frame(g)).unwrap_or_default()).collect();
                let bytes = held.iter().map(|e| e.entry.payload.len() + 200).sum::<usize>();
                seen.held_most = (seen.held_most.0.max(held.len()), seen.held_most.1.max(bytes));
                if held.is_empty() {
                    rest.push(took);
                } else {
                    holding.push(took);
                }
                if joined_at.is_none() && !bs.joining() {
                    joined_at = Some(f);
                }
            } else if let Some((_, stamp)) = *written_at.lock().expect("the Admit's time") {
                // A wrote the Admit: B waits for its base and takes the world from a signed image, as net.rs's joiner
                // does after `JoinAdmitted` (M2 F5 on the switch).
                let node = Node::awaiting_base(
                    crate::genesis::world_node(line, members.clone(), genesis.clone()),
                    Box::new(keys.signer(2)),
                    Box::new(keys.clone()),
                    now,
                )
                .with_spill(Box::new(spill_log()));
                let mut world = pe_world::World::new(0, pe_world::BlobStore::default());
                world.set_rate(RATE);
                let mut config = crate::genesis::replica_config(&crate::genesis::settings(), RATE, clock.clone());
                config.local = Some(b);
                let inner = ReplicaImpl::new(
                    crate::fault::FaultWorld::new(pe_replica::PeWorld::new(world, DomainId(0)), None),
                    config,
                )
                .expect("B's empty replica")
                .with_runner(runner());
                let replica = Damaged {
                    bad_history_roots: u32::from(bad_first_history),
                    ..damaged(crate::world::threaded(inner))
                };
                let counts = replica.seen.clone().expect("counted");
                let log = Arc::new(std::sync::Mutex::new(Vec::new()));
                let slot = Arc::new(FrameSlot::new());
                let mut sim = Sim::new(Box::new(node), Box::new(replica), clock.clone(), slot, Budget::new(RATE))
                    .with_local(b, keys.nonce(2, 0), Arc::new(StillHands([0.0, 1.0, 0.5])))
                    .with_image_verifier(Arc::new(keys.clone()))
                    .with_transport(Box::new(Port::new(b, hub.clone())), None)
                    // B starts unlinked to C, so its image comes from A or D, who lack C's held entries: those then
                    // reach B below its base (the row's case). Taken from C, the image would already hold them.
                    .with_linked(members.iter().copied().filter(|k| *k != c).collect())
                    .with_event_log(log.clone())
                    .with_diverge(pe_diverge::Config::default(), None)
                    .expect("B's pe-diverge");
                seen.e = stamp;
                sim.join_from_image(a, stamp, now).expect("B's join starts");
                end = Some(f + after_s * hz);
                sims.push((sim, counts, log));
            }
            if f % hz == 0 {
                let ff = |i: usize| sims.get(i).and_then(|s| s.0.agree.final_cut()).map(|c| c.cut.at.frame.0);
                seen.finality.push((f / hz, [ff(0), ff(1), ff(nf)]));
            }
            assert!(f < (age_s as u64 + 40) * hz || end.is_some(), "A never admitted B");
            // Each tick while a member's re-run job or B's history fetch is open is paced ([`pace_while_open`]); past
            // `after_s`, on until they have ended (at most 30 s more), so the end state holds no job still running.
            let open_now = sims.iter().any(|(sim, _, _)| sim.replica.rerun_status().job.is_some())
                || sims.get(nf).is_some_and(|(b, _, _)| {
                    b.image_join.as_ref().is_some_and(|r| r.inviter.is_none())
                        || b.replica.rerun_status().history.is_some()
                });
            let probed = !probe_b || end.is_some_and(|e| f >= e + 90 * hz);
            if probed && end.is_some_and(|e| f >= e && (f >= e + 30 * hz || !open_now)) {
                seen.last_frame = f;
                break;
            }
            if open_now {
                pace_while_open();
            }
        }
        let stats = |v: &[Duration]| {
            let n = v.len() as u32;
            let mean = if n == 0 { Duration::ZERO } else { v.iter().sum::<Duration>() / n };
            (u64::from(n), mean, v.iter().max().copied().unwrap_or_default())
        };
        seen.tick_holding = stats(&holding);
        seen.tick_rest = stats(&rest);
        seen.joined_after = joined_at.map(|f: u64| f.saturating_sub(seen.e.0));
        let member = |(sim, counts, log): &JoinSim| {
            let c = *counts.lock().expect("the counts");
            JoinMember {
                diverge: sim.diverge_counters().cloned().unwrap_or_default(),
                replica_faults: c.faults,
                reruns: c.reruns,
                agree_faults: log
                    .lock()
                    .expect("the log")
                    .iter()
                    .filter(|e| matches!(e, AgreeEvent::Fault(_)))
                    .map(|e| format!("{e:?}"))
                    .collect(),
                // F6: the settled frame, h (no final cuts any more).
                final_frame: sim.agree.horizon(),
                import_cancelled: c.import_cancelled,
                replay_cancelled: c.replay_cancelled,
                job_open: sim.replica.rerun_status().job.is_some(),
                rollbacks_above_reached: c.rollbacks_above_reached,
            }
        };
        seen.a = member(&sims[0]);
        seen.c = member(&sims[1]);
        seen.d = with_d.then(|| member(&sims[2]));
        seen.b = member(&sims[nf]);
        let bs = sims[nf].0.stats();
        seen.history = (bs.history_fetches, bs.history_done, bs.history_longest_ns);
        seen.b_failed = sims[nf].0.join_failed().map(str::to_string);
        seen.b_removed = sims[nf].0.removed();
        seen.b_catching_up_at_end = sims[nf].0.catching_up;
        seen.b_out_pairs = (sims[nf].0.agree.pair_states().iter())
            .filter(|p| !matches!(p.state, pe_seams::PairState::InStep { .. }))
            .map(|p| format!("{}-{}: {:?}", crate::leave::player(p.a), crate::leave::player(p.b), p.state))
            .collect();
        seen.b_image_at = bs.join_image_at;
        seen.b_self_present = sims[nf].0.local_member().is_some_and(|me| sims[nf].0.agree.present().contains(&me));
        // Every pair of the members compared in step on a frame in the run's last 4 s: they hold the same world, so no
        // entry of anyone's was shed on the way.
        let recent = seen.last_frame.saturating_sub(4 * hz);
        let pairs = sims[0].0.agree.pair_states();
        let recent_in =
            |v: &pe_seams::PairView| matches!(v.state, pe_seams::PairState::InStep { at } if at.0 >= recent);
        seen.pairs_in_step = (pairs.iter())
            .filter(|v| v.a != v.b)
            .fold((0, 0), |(ok, all), v| (ok + usize::from(recent_in(v)), all + 1));
        seen.out_pairs = (pairs.iter())
            .filter(|v| v.a != v.b && !recent_in(v))
            .map(|v| format!("{}-{}: {:?}", crate::leave::player(v.a), crate::leave::player(v.b), v.state))
            .collect();
        seen.b_present = sims[nf].0.agree.present().len();
        let notices = sims[nf].0.take_notices();
        seen.b_notices = (notices.into_iter())
            .filter(|n| {
                let n = n.to_lowercase();
                n.contains("join") || n.contains("history") || n.contains("world")
            })
            .take(12)
            .collect();
        seen
    }

    /// The phases one tick took, ms: `after` less `before` ([`PhaseTimes`]'s totals).
    fn phase_ms(after: &crate::phases::PhaseTimes, before: &crate::phases::PhaseTimes) -> String {
        let ms = |a: u64, b: u64| a.saturating_sub(b) as f64 / 1e6;
        let (p, q) = (after, before);
        format!(
            "ingest {:.1}, inputs {:.1}, agree {:.1}, drive {:.1} (advance {:.1}, roots {:.1}, finalize {:.1}), \
             events {:.1} (drain {:.1}, hook {:.1}, history {:.1}, counts {:.1}, rollback {:.1}, log {:.1}), \
             diverge {:.1} (images {:.1}), publish {:.1} ms",
            ms(p.ingest_ns, q.ingest_ns),
            ms(p.inputs_ns, q.inputs_ns),
            ms(p.agree_ns, q.agree_ns),
            ms(p.drive_ns, q.drive_ns),
            ms(p.advance_ns, q.advance_ns),
            ms(p.roots_ns, q.roots_ns),
            ms(p.finalize_ns, q.finalize_ns),
            ms(p.events_ns, q.events_ns),
            ms(p.events_drain_ns, q.events_drain_ns),
            ms(p.events_hook_ns, q.events_hook_ns),
            ms(p.events_history_ns, q.events_history_ns),
            ms(p.events_counts_ns, q.events_counts_ns),
            ms(p.events_rollback_ns, q.events_rollback_ns),
            ms(p.events_log_ns, q.events_log_ns),
            ms(p.diverge_ns, q.diverge_ns),
            ms(p.images_ns, q.images_ns),
            ms(p.publish_ns, q.publish_ns),
        )
    }

    /// Every member of a [`join_refresh_run`] (D too, in the three-founder run) counts no damage, divergence, split,
    /// failed rung or fault, of its replica or its agreement, and ends with its final frame within 2 s of the run's
    /// last frame: the end state, not each second, since re-runs step on threads of their own in wall time and a
    /// loaded machine can hold finality for a scripted second (@fable-reviewer's Medium 2). Every member's re-run
    /// jobs all ended (the run goes on until none runs): each done, missed (a lower late entry replaced it), or
    /// cancelled by its member's own import, none failed, none without a base, none cancelled by a rung-1 replay. B
    /// joined once and missed no refresh, and no refresh of B's failed or found nobody to serve it. The Node's
    /// `held_below_dropped` (a held entry dropped at the hold's cap) can't be read through the seam here; its
    /// consequence, a late entry the replica can't see, counts in `refresh_misses`.
    fn assert_clean(seen: &JoinSeen) {
        assert!(seen.joined_after.is_some(), "B's join never ended: {seen}");
        // (A7) A history re-base far below B's base says nothing: no false "withdrawn" (@world-chunks' re-base guard).
        assert_eq!(seen.b_removed, None, "B's own fold ended its membership: {seen}");
        // (M2 F6 D item 9) No founder says B holds the settled frame while it shows B as joining.
        assert_eq!(seen.joiner_held.1, 0, "a founder named joining B as holding h ({:?}): {seen}", seen.joiner_held);
        // The fold admitted B, so every world holds B's two hands (@engine-architect: the two judgments agree).
        assert!(seen.b_hands_missing.is_empty(), "a world without B's hands: {seen}");
        // ... and B counts itself present at the end: its chains relinked (a "relink stalled" fault is an agreement
        // fault, which the loop below refuses for every member; @engine-architect on @world-chunks' f505c83ff).
        assert!(seen.b_self_present, "B doesn't count itself present at the end: {seen}");
        // ... and all along from its first history fetch (the guard keeps its present set through the relink).
        assert_eq!(seen.b_absent_ticks, 0, "B didn't count itself present in some ticks of its fetch: {seen}");
        // (Fix (a)) From the tick after its import, B's chain grows in at least 95% of the ticks.
        let (ticks, grew) = seen.b_hands_after_import;
        assert!(
            20 * grew >= 19 * ticks && ticks > 0,
            "B's chain grew in {grew} of {ticks} ticks from its import: {seen}"
        );
        // (A4; the user's C5 (b), @engine-architect's ruling) B's hands go out throughout a history fetch: its chain
        // grows in at least 95% of the fetch's ticks.
        let (ticks, grew) = seen.history_hand_frames;
        assert!(20 * grew >= 19 * ticks, "B's chain grew in {grew} of {ticks} ticks of its fetch: {seen}");
        let hz = u64::from(RATE.hz());
        for (who, m) in seen.members() {
            let d = &m.diverge;
            assert_eq!((d.desyncs, d.episodes, d.rung_failures), (0, 0, 0), "{who} desynced or failed a rung: {seen}");
            assert_eq!((m.replica_faults, m.agree_faults.len()), (0, 0), "{who} counted a fault: {seen}");
            assert_no_rollback_above_reached(who, m.rollbacks_above_reached, &seen.to_string());
            assert!(
                m.final_frame.is_some_and(|f| f.0 + 2 * hz >= seen.last_frame),
                "{who}'s settled frame (h) ended more than 2 s behind: {seen}"
            );
            let r = &m.reruns;
            assert_eq!(
                (r.failed, r.no_base, r.feed_gone, m.replay_cancelled, m.job_open, r.started),
                // A job a history job dropped at its start is put back, not lost (@diverge-eng's 136039c2b). A history
                // job whose image wasn't the signed one ends at its root check, the donor's fault (row 2).
                (
                    0,
                    0,
                    0,
                    0,
                    false,
                    r.done + r.missed + m.import_cancelled + r.history_superseded + r.history_mismatches
                ),
                "{who}'s re-run jobs failed, had no base, were fed past a dropped frame, were cancelled by a replay or \
                 didn't all end: {seen}"
            );
        }
        // Only a planted history mismatch (row 2): a donor serving a state whose root isn't the signed one is a finding.
        assert_eq!(
            seen.b.reruns.history_mismatches, seen.planted_mismatches,
            "a history image that wasn't the one its donor signed: {seen}"
        );
        let d = &seen.b.diverge;
        assert_eq!(
            // An M2 join imports a signed image (`images_imported`; a history fetch's image is a job's base, not an
            // import).
            (
                d.images_imported.min(1),
                // A history image refused at its root check is pe-diverge's image failure too (row 2's donor).
                d.image_failures.saturating_sub(seen.b.reruns.history_mismatches),
                seen.b.reruns.refresh_misses
            ),
            (1, 0, 0),
            "B's join or refresh went wrong: {seen}"
        );
    }

    /// The row's tick budgets, asserted after [`assert_clean`] (so a slow tick doesn't hide another finding):
    /// - every founder's tick that took or answered an image ask is under one frame period: the donor's re-step runs
    ///   off the simulation thread (@engine-architect's acceptance for the donor's hold);
    /// - B's ticks while its history fetch runs stay short: their median is under half a frame period, at most 1 in 100
    ///   goes over one, and none reaches 15 (250 ms: a stall). These bound the ticks as a whole, not each tick under a
    ///   frame: that is a wall-clock bound one preempted tick breaks (the 180 s row's longest was 20.8 ms on hosted
    ///   linux-x64 twice, runs 48784822826 and 48794454233; Windows passed), and with other builds running here single
    ///   ticks took 64 and 134 ms while at most 0.28 % went over a frame (diverge-eng's rk/ftm3, ftm4). Each bound
    ///   fails when a stall is put on B's tick while its history job runs (reds at the job's step site: 20 ms on every
    ///   25th tick, 9 ms on every tick, 300 ms once). Moving the history job itself onto B's tick doesn't stall B in
    ///   these rows, whether it steps 8 frames a tick or all it can: its feed paces it, and the in-fetch ticks then
    ///   look like the threaded job's (0.24-0.74 % over a frame, longest 60-172 ms);
    /// - the tick of the history job's swap takes under 1.5 frame periods: an R2 swap takes about a frame by design
    ///   (@engine-architect's swap allowance).
    ///
    /// B's bounds come first, so a stall on B's tick fails on them rather than on a donor's.
    fn assert_ticks(seen: &JoinSeen) {
        let frame = Duration::from_nanos(1_000_000_000 / u64::from(RATE.hz()));
        let median = seen.history_tick_at(0.5);
        assert!(median < frame / 2, "B's ticks during its fetch took a median {median:?}, over half a frame: {seen}");
        let (over, of) = (seen.history_ticks_over(1), seen.history_ticks.len());
        assert!(over * 100 <= of, "{over} of B's {of} ticks during its fetch took over a frame, past 1 in 100: {seen}");
        assert!(seen.history_tick_max < frame * 15, "a tick of B's during its fetch took over 250 ms: {seen}");
        assert!(seen.history_swap.1 < frame * 3 / 2, "B's history swap tick took over 1.5 frames: {seen}");
        for (i, (took, answered)) in seen.donor_ask_tick_max.iter().zip(&seen.donor_answer_tick_max).enumerate() {
            assert!(
                *took < frame && *answered < frame,
                "founder {i}'s tick with an image ask took over a frame: {seen}"
            );
        }
    }

    /// (F5 owed row 5, @fable-reviewer: the backup kick against a slow joiner the inviter counted as joined) The 180 s
    /// case's joiner is slow: its history fetch runs for well over `T_join` + the backup margin, its signatures held
    /// above the hole. D runs the backup kick with its admitter read as gone. B, alive (its hands go out every tick)
    /// and counted joined, must never be kicked: no kick waits at D and none is written, and B ends present and in
    /// step.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only: four ball pits on scripted time (run with --release)")]
    fn the_backup_admin_never_kicks_a_slow_joiner_that_is_alive() {
        let (seen, backup) = join_refresh_run_backup(180.0, 330);
        println!("backup row, 180 s: {seen}\nD's backup: {backup:?}");
        assert_clean(&seen);
        assert!(seen.history.1 > 0, "B fetched no history: the row doesn't test a slow joiner: {seen}");
        // B was slow for longer than the backup waits: its history fetch ran past T_join + the margin, with no
        // signature of B's at D all along (`BackupOnly::unsigned`).
        let wait = crate::join::T_JOIN + crate::join::BACKUP_MARGIN;
        assert!(seen.history.2 > wait.as_nanos() as u64, "B's fetch ended within the backup's wait: {seen}");
        assert_eq!(backup.b_signed_at, None, "D counted a signature of B's: {backup:?}");
        assert_eq!(backup.kicks_written, 0, "D kicked the slow joiner: {backup:?}");
        assert_eq!(backup.kick_waiting_at, None, "a kick of B waited at D: {backup:?}");
        assert!(seen.b_self_present, "B doesn't count itself present: {seen}");
        assert_eq!(seen.pairs_in_step.0, seen.pairs_in_step.1, "every pair in step at the end: {seen}");
    }

    /// (F5 owed row 5, the other half) A joiner that never comes: A admits B and then reads as gone at D (never
    /// heard), and B's machine never runs, so D holds no signature from it and never hears it. D, the backup admin,
    /// kicks B once `T_join` + the backup margin has passed since it held the `Admit`, and every founder then counts
    /// B gone.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only: three ball pits on scripted time (run with --release)")]
    fn the_backup_admin_kicks_a_joiner_that_never_came() {
        use pe_agree::Node;
        use pe_seams::test_util::TestKeys;
        let hz = u64::from(RATE.hz());
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(31, 4);
        let (a, c, b, d) = (keys.key(0), keys.key(1), keys.key(2), keys.key(3));
        let mut members = vec![a, c, d];
        members.sort();
        let line = pe_world::preset::m1_line();
        let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
        let hub = Hub::default();
        for from in [a, c, d] {
            for to in [a, c, d] {
                if from != to {
                    hub.delay.lock().expect("the delays").insert((from, to), 25_000_000);
                    hub.in_order.lock().expect("the in-order links").insert((from, to), 0);
                }
            }
        }
        let admit_at = HostTime(5_000_000_000);
        let admit = pe_seams::Admit::new(b, crate::genesis::Role::Joiner.perms()).encode().to_vec();
        let written = Arc::new(std::sync::Mutex::new(Vec::new()));
        let plan = [(admit_at, admit)].into_iter().collect();
        let mut a_hook = Some(Box::new(Planned { plan, written: written.clone() }) as Box<dyn NetHook>);
        let (d_hook, backup) = BackupOnly::new(d, line, a, b, false);
        let mut d_hook = Some(Box::new(d_hook) as Box<dyn NetHook>);
        let mut sims = Vec::new();
        for (i, me) in [(0, a), (1, c), (3, d)] {
            let node = Node::new(
                crate::genesis::world_node(line, members.clone(), genesis.clone()),
                Box::new(keys.signer(i)),
                Box::new(keys.clone()),
                HostTime(0),
            )
            .with_spill(Box::new(spill_log()));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let inner =
                crate::world::ball_pit_threaded(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let hook = if me == a {
                a_hook.take()
            } else if me == d {
                d_hook.take()
            } else {
                None
            };
            let sim = Sim::new(
                Box::new(node),
                Box::new(counted(inner)),
                clock.clone(),
                Arc::new(FrameSlot::new()),
                Budget::new(RATE),
            )
            .with_local(me, keys.nonce(i, 0), Arc::new(SweepHands::until(HostTime(i64::MAX))))
            .with_transport(Box::new(Port::new(me, hub.clone())), hook)
            .with_linked(members.iter().copied().filter(|k| *k != me).collect())
            .with_diverge(pe_diverge::Config::default(), None)
            .expect("pe-diverge");
            sims.push((me, sim));
        }
        let wait = crate::join::T_JOIN + crate::join::BACKUP_MARGIN;
        let end = (5 + wait.as_secs() + 15) * hz;
        let mut b_in_at = None;
        let mut b_gone_at = None;
        // (M2 F6 D item 9) Founder ticks where B, shown there as joining, held `h` 2 s or more, and those whose
        // settling line named B then (by its key's hex, as every wording names it).
        let mut joiner_held = (0u64, 0u64);
        let hex: String = b.0[..4].iter().map(|x| format!("{x:02x}")).collect();
        for f in 1..=end {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            for (_, sim) in &mut sims {
                sim.tick(now).expect("ticked");
            }
            for (_, sim) in &sims {
                let held = sim.agree.horizon_holder().is_some_and(|(k, _)| k == b)
                    && crate::settling::held_long(Frame(f), sim.agree.horizon(), RATE.hz());
                if held && sim.joiners.keys(Instant::now()).contains(&b) {
                    joiner_held.0 += 1;
                    joiner_held.1 += u64::from(sim.status_settling.as_deref().is_some_and(|t| t.contains(&hex)));
                }
            }
            let counted_in = sims.iter().all(|(_, s)| s.agree.present().contains(&b));
            if b_in_at.is_none() && counted_in {
                b_in_at = Some(f);
            }
            if b_in_at.is_some() && b_gone_at.is_none() && sims.iter().all(|(_, s)| !s.agree.present().contains(&b)) {
                b_gone_at = Some(f);
            }
        }
        let seen = backup.lock().expect("the backup's counts").clone();
        println!(
            "dead joiner row: Admit written {:?}; B in at {b_in_at:?}, gone at {b_gone_at:?}; D's backup {seen:?}",
            written.lock().expect("the written entries")
        );
        assert_eq!(written.lock().expect("the written entries").len(), 1, "A wrote the Admit");
        assert!(b_in_at.is_some(), "the founders never counted B present after its Admit");
        // (M2 F6 D item 9) B never comes, so it holds `h` at its Admit: no founder names it while showing it as
        // joining, and the row reaches that case.
        assert!(joiner_held.0 > 0, "B never held h 2 s while shown as joining: {joiner_held:?}");
        assert_eq!(joiner_held.1, 0, "a founder named joining B as holding h: {joiner_held:?}");
        assert_eq!(seen.b_signed_at, None, "D held a signature from a B that never ran: {seen:?}");
        let waited = seen.kick_waiting_at.expect("D's backup never kicked the joiner that never came");
        // Not before the wait: T_join + the margin past the Admit (5 s).
        assert!(waited.0 >= (5 + wait.as_secs()) * hz, "D kicked B before the wait was up: {seen:?}");
        assert_eq!(seen.kicks_written, 1, "D wrote one kick: {seen:?}");
        assert!(b_gone_at.is_some(), "a founder still counts B present at the end: {seen:?}");
        for (who, sim) in sims.iter().map(|(k, s)| (crate::leave::player(*k), s)) {
            let pairs = sim.agree.pair_states();
            let out: Vec<_> = (pairs.iter())
                .filter(|p| p.a != b && p.b != b && !matches!(p.state, pe_seams::PairState::InStep { .. }))
                .collect();
            assert!(out.is_empty(), "{who}'s founder pairs not in step at the end: {out:?}");
        }
    }

    /// (F5 owed row 2, @fable-reviewer) The first holder's history image isn't the one it signed: B's first history
    /// job finds the image's root isn't the signed root (`history_mismatches`), so B skips that holder, asks the next
    /// one, and completes. Nothing else parts: B ends present and every pair in step. (The fault is put in on B's
    /// side: the root B checks its first history image against has one bit flipped, which is what B sees of a donor
    /// whose image doesn't build its signed root.)
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only: four ball pits on scripted time (run with --release)")]
    fn a_wrong_first_history_image_is_fetched_again_from_the_next_holder() {
        let seen = join_refresh_run_with(30.0, true, 60, None, false, None, true, false);
        println!("wrong first history image, 30 s: {seen}");
        // Each holder asked, and every founder's swap window (L, T) then: a donor refuses only asks in (L, T)
        // (@engine-architect's ruling, vdw-physics' fffbdbefd).
        for ask in &seen.history_asks {
            println!("history ask: {ask}");
        }
        assert_clean(&seen);
        let r = &seen.b.reruns;
        // Exactly the planted one (B's first image, at the first ask's donor), and pe-diverge's image failure is that
        // one too: any other mismatch is a real finding (@vdw-physics, @engine-architect).
        assert_eq!(r.history_mismatches, 1, "not exactly the planted mismatch: {seen}");
        assert_eq!(seen.b.diverge.image_failures, 1, "an image failure besides the planted mismatch: {seen}");
        assert!(r.history_swaps >= 1, "no history image from the next holder swapped in: {seen}");
        assert!(seen.history.0 >= 2, "B didn't fetch the history again: {seen}");
        assert!(seen.history.1 >= 1, "B's second history fetch didn't complete: {seen}");
        assert!(seen.b_self_present, "B doesn't count itself present: {seen}");
        assert_eq!(seen.pairs_in_step.0, seen.pairs_in_step.1, "every pair in step at the end: {seen}");
    }

    /// (F5 owed row 3, @fable-reviewer; @coordinator-opus' ruling: no keeper is any desync) No member keeps the history
    /// B's fetch needs: every holder answers NotHeld. B's fetch then fails, its console says its world parts from the
    /// others', and its pairs don't end in step. The joiner isn't removed and its agreement doesn't fault: what the
    /// player sees is the desync.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only: four ball pits on scripted time (run with --release)")]
    fn a_history_no_member_keeps_ends_as_a_desync_the_player_is_told_of() {
        let seen = join_refresh_run_with(30.0, true, 60, None, true, None, false, false);
        println!("no keeper row, 30 s: {seen}");
        assert!(seen.history.0 > 0, "B started no history fetch: the row doesn't test the case: {seen}");
        assert_eq!(seen.history.1, 0, "a fetch was done though no member keeps the history: {seen}");
        assert!(seen.b_removed.is_none(), "B was removed: {seen}");
        assert!(seen.pairs_in_step.0 < seen.pairs_in_step.1, "every pair in step though B lacks the history: {seen}");
        // (@engine-architect's ruling) The pairs are the one truth: B's pairs with the founders read Desynced, the
        // player is told why, and B isn't left at "catching up".
        assert!(!seen.b_out_pairs.is_empty(), "none of B's pairs out at the end: {seen}");
        assert!(
            seen.b_out_pairs.iter().all(|p| p.contains("Desynced")),
            "B's pairs end catching up, not desynced: {:?}",
            seen.b_out_pairs
        );
        let told = seen.b_notices.iter().any(|n| n.contains("Out of sync") && n.contains("no member holds it"));
        assert!(told, "B's player wasn't told why its world parts: {:?}", seen.b_notices);
        assert!(!seen.b_catching_up_at_end, "B's status still says it is catching up: {seen}");
    }

    /// (S1; @fable-reviewer's row (a) on @ticket:primordial-engine/pe-diverge-pe-app-a-member-that-gave-up-a-hole-n,
    /// ruled by @coordinator-opus) A member that gave up history no member keeps knows its world lacks it (the
    /// replica's `lacked` entries), so it serves no image of that world. In the no-keeper row, from 2 s after B's pairs
    /// first read out of sync, A asks B for an image of the last 5 s every 5 s to the run's end. Red before: B's hold
    /// refused its states only while it still held entries past their heads; once agreement no longer showed it those
    /// (about 30 s on), B offered its lacking world to every ask (23 of 29). Now B refuses every one.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only: four ball pits on scripted time (run with --release)")]
    fn a_member_that_gave_up_history_serves_no_image_of_its_lacking_world() {
        let seen = join_refresh_run_with(30.0, true, 60, None, true, None, false, true);
        println!("no keeper, B asked for an image: {:?}", seen.b_probe);
        assert!(
            seen.history.0 > 0 && seen.history.1 == 0,
            "B never gave up its history: the row tests nothing: {seen}"
        );
        let (offered, refused) = seen.b_probe.expect("B's pairs never read out of sync, so A never asked it");
        assert_eq!(offered, 0, "B offered an image of the world it knows lacks history: {seen}");
        assert!(refused >= 1, "B didn't refuse A's ask: {seen}");
    }

    /// (S1; @engine-architect's lifetime check on the no-keeper serve guard) What a joiner's world lacked comes in with
    /// its history fetch's swap, so the guard ends there: in the join-refresh row with a keeper, B's world lacks the
    /// late entries below its import until the swap (`RerunStatus::lacked_from` set), and 2 s after the swap it lacks
    /// none. Red with a guard that outlives the cure: the swap left the entries noted lacked as they were, and a cured
    /// member refused images for good.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only: four ball pits on scripted time (run with --release)")]
    fn a_member_whose_history_came_lacks_nothing_after_the_swap() {
        let seen = join_refresh_run_with(30.0, true, 60, None, false, None, false, true);
        println!("history came, B lacked {:?}; asked for an image: {:?}", seen.b_lacked, seen.b_probe);
        assert!(seen.history.1 > 0, "B's history fetch never swapped in: the row tests nothing: {seen}");
        assert!(seen.b_lacked.0.is_some(), "B's world lacked nothing before its history came: the row tests nothing");
        assert_eq!(seen.b_lacked.1, Some(None), "B's world still lacked entries after its history came: {seen}");
    }

    /// (S1; @fable-reviewer's (c), @coordinator-opus's ruling) A member whose history fetch is in flight
    /// will serve within seconds, so it tells a joiner not yet, never no: in the join-refresh row with a keeper, while
    /// B's fetch runs (its world lacks entries, the fetch hasn't swapped), A asks B as a joiner would, every 1.5 s. Each
    /// refusal is `NotYet`; after the swap B serves. Red on main: pe-diverge refused each ask `NotHeld` before pe-app's
    /// hold (`at_least` at or above `lacked_from`), and a joiner drops a `NotHeld` donor for good.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only: four ball pits on scripted time (run with --release)")]
    fn a_member_mid_history_fetch_tells_a_joiner_not_yet() {
        let seen = join_refresh_run_with(30.0, true, 60, None, false, None, false, true);
        println!("B mid-fetch, asked as a joiner (asks, offered, refused, not yet): {:?}", seen.b_mid_fetch);
        println!("after its swap: {:?}", seen.b_probe);
        assert!(seen.history.1 > 0, "B's history fetch never swapped in: the row tests nothing: {seen}");
        let (asks, offered, refused, not_yets) =
            seen.b_mid_fetch.expect("A never asked B while its fetch ran: the row tests nothing");
        assert!(asks >= 1 && refused >= 1, "B answered none of A's asks during its fetch: {seen}");
        assert_eq!(offered, 0, "B offered an image of a world that lacks entries: {seen}");
        assert_eq!(refused, not_yets, "B refused a joiner NotHeld mid-fetch, though its fetch brings them in: {seen}");
        let (served, _) = seen.b_probe.expect("A never asked B after its swap");
        assert!(served >= 1, "B served nothing after its swap: {seen}");
    }

    /// The inviter's hook in [`a_kicked_joiner_joins_again_and_plays`]: writes each planned membership entry once its
    /// time has come, first in the frame, and records when it went and the frame it was stamped at.
    struct Planned {
        plan: std::collections::VecDeque<(HostTime, Vec<u8>)>,
        written: Arc<std::sync::Mutex<Vec<(HostTime, Frame)>>>,
    }

    impl NetHook for Planned {
        fn on_event(&mut self, _: &NetEvent, _: &mut dyn Agreement, _: &dyn WorldFacts) {}
        fn claim(&mut self, _: MemberKey, bytes: &[u8], _: HostTime, _: &dyn Agreement) -> bool {
            crate::join::AppMsg::decode(bytes).is_some()
        }
        fn take_entry(&mut self, world: &dyn WorldFacts, _: &dyn Agreement, now: HostTime) -> Option<Vec<u8>> {
            if self.plan.front().is_none_or(|(at, _)| now < *at) {
                return None;
            }
            let (_, entry) = self.plan.pop_front()?;
            let stamp = world.stamp().expect("take_entry's world names the stamp");
            self.written.lock().expect("the written entries").push((now, stamp));
            Some(entry)
        }
    }

    /// (F5 owed row 4, @fable-reviewer) A kick isn't a ban (@coordinator-opus's ruling 2026-12-09, condition 2): B
    /// joins A and C by A's `Admit` and plays; A kicks it (`Remove`, reason Admin); B's own fold ends its membership as
    /// kicked; later A admits the same key again and B, a fresh machine on that key, joins from a signed image and
    /// plays. At the end every member counts B present, B counts itself present, A's world holds B's two hands, and
    /// every pair is in step.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only: three ball pits on scripted time (run with --release)")]
    fn a_kicked_joiner_joins_again_and_plays() {
        use pe_agree::Node;
        use pe_seams::test_util::TestKeys;
        let hz = u64::from(RATE.hz());
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(29, 3);
        let (a, c, b) = (keys.key(0), keys.key(1), keys.key(2));
        let mut members = vec![a, c];
        members.sort();
        let line = pe_world::preset::m1_line();
        let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
        let hub = Hub::default();
        for from in [a, b, c] {
            for to in [a, b, c] {
                if from != to {
                    hub.delay.lock().expect("the delays").insert((from, to), 25_000_000);
                    hub.in_order.lock().expect("the in-order links").insert((from, to), 0);
                }
            }
        }
        let s = |secs: i64| HostTime(secs * 1_000_000_000);
        let admit = pe_seams::Admit::new(b, crate::genesis::Role::Joiner.perms()).encode().to_vec();
        let kick = pe_seams::Remove { key: b, reason: pe_seams::RemoveReason::Admin }.encode().to_vec();
        let written = Arc::new(std::sync::Mutex::new(Vec::new()));
        let plan = [(s(5), admit.clone()), (s(20), kick), (s(30), admit)].into_iter().collect();
        let mut hook = Some(Box::new(Planned { plan, written: written.clone() }) as Box<dyn NetHook>);
        let mut founders = Vec::new();
        for (i, me) in [(0, a), (1, c)] {
            let node = Node::new(
                crate::genesis::world_node(line, members.clone(), genesis.clone()),
                Box::new(keys.signer(i)),
                Box::new(keys.clone()),
                HostTime(0),
            )
            .with_spill(Box::new(spill_log()));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let inner =
                crate::world::ball_pit_threaded(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let sim = Sim::new(
                Box::new(node),
                Box::new(counted(inner)),
                clock.clone(),
                Arc::new(FrameSlot::new()),
                Budget::new(RATE),
            )
            .with_local(me, keys.nonce(i, 0), Arc::new(SweepHands::until(HostTime(i64::MAX))))
            .with_transport(Box::new(Port::new(me, hub.clone())), if me == a { hook.take() } else { None })
            .with_linked(members.iter().copied().filter(|k| *k != me).collect())
            .with_diverge(pe_diverge::Config::default(), None)
            .expect("pe-diverge");
            founders.push(sim);
        }
        // B on its key, a fresh machine each time (its chain's nonce `restart`), taking the world from a signed image
        // after A's `Admit` stamped at `stamp`, as net.rs's joiner does after `JoinAdmitted`.
        let joiner = |restart: u32, stamp: Frame, now: HostTime| {
            let node = Node::awaiting_base(
                crate::genesis::world_node(line, members.clone(), genesis.clone()),
                Box::new(keys.signer(2)),
                Box::new(keys.clone()),
                now,
            )
            .with_spill(Box::new(spill_log()));
            let mut world = pe_world::World::new(0, pe_world::BlobStore::default());
            world.set_rate(RATE);
            let mut config = crate::genesis::replica_config(&crate::genesis::settings(), RATE, clock.clone());
            config.local = Some(b);
            let inner = ReplicaImpl::new(
                crate::fault::FaultWorld::new(pe_replica::PeWorld::new(world, DomainId(0)), None),
                config,
            )
            .expect("B's empty replica")
            .with_runner(runner());
            let mut sim = Sim::new(
                Box::new(node),
                Box::new(counted(crate::world::threaded(inner))),
                clock.clone(),
                Arc::new(FrameSlot::new()),
                Budget::new(RATE),
            )
            .with_local(b, keys.nonce(2, restart), Arc::new(StillHands([0.0, 1.0, 0.5])))
            .with_image_verifier(Arc::new(keys.clone()))
            .with_transport(Box::new(Port::new(b, hub.clone())), None)
            .with_linked(members.clone())
            .with_diverge(pe_diverge::Config::default(), None)
            .expect("B's pe-diverge");
            sim.join_from_image(a, stamp, now).expect("B's join starts");
            sim
        };
        let hands_of = |sim: &Sim, k: MemberKey| {
            sim.published().map_or(0, |v| v.objects.iter().filter(|o| o.hand_of.is_some_and(|(m, _)| m == k)).count())
        };
        let mut b_sim: Option<Sim> = None;
        let (mut first_in, mut kicked, mut second) = (None, None, false);
        let end = 50 * hz;
        for f in 1..=end {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            for sim in &mut founders {
                sim.tick(now).expect("ticked");
            }
            let w = written.lock().expect("the written entries").clone();
            if let Some(bs) = &mut b_sim {
                let _ = bs.tick(now);
                if first_in.is_none() && !second && hands_of(&founders[0], b) == 2 && !bs.joining() {
                    first_in = Some(f);
                }
                if kicked.is_none() && bs.removed().is_some() {
                    kicked = Some((f, bs.removed()));
                }
            }
            if b_sim.is_none() && w.len() == 1 {
                b_sim = Some(joiner(0, w[0].1, now));
            } else if !second && w.len() == 3 {
                // The kicked machine is gone; a fresh one on B's key joins again. What its link still held for the
                // old one is dropped first.
                drop(b_sim.take());
                let mut old = Port::new(b, hub.clone());
                while pe_seams::Transport::poll(&mut old).is_some() {}
                b_sim = Some(joiner(1, w[2].1, now));
                second = true;
            }
        }
        let w = written.lock().expect("the written entries").clone();
        println!("kicked rejoin row: entries written {w:?}; B first in at {first_in:?}; kicked {kicked:?}");
        assert_eq!(w.len(), 3, "A wrote the Admit, the kick and the second Admit");
        assert!(first_in.is_some(), "B played after its first Admit");
        assert!(
            matches!(kicked, Some((_, Some(crate::join::OwnEnd::Kicked)))),
            "B's own fold ended its membership as kicked: {kicked:?}"
        );
        let bs = b_sim.expect("B again");
        assert_eq!(bs.join_failed(), None, "B's second join failed");
        assert!(bs.agree.present().contains(&b), "B counts itself present after joining again");
        for (who, sim) in [("A", &founders[0]), ("C", &founders[1])] {
            assert!(sim.agree.present().contains(&b), "{who} counts B present again");
            assert_eq!(hands_of(sim, b), 2, "{who}'s world holds B's two hands again");
        }
        for (who, sim) in [("A", &founders[0]), ("C", &founders[1]), ("B", &bs)] {
            let pairs = sim.agree.pair_states();
            let out: Vec<_> = pairs.iter().filter(|p| !matches!(p.state, pe_seams::PairState::InStep { .. })).collect();
            assert!(out.is_empty(), "{who}'s pairs not in step at the end: {out:?}");
        }
    }

    /// The rows that bound B's and the donors' ticks in wall time ([`assert_ticks`]): a donor's tick a frame period, B's
    /// in-fetch ticks a median of half a frame, 1 in 100 over a frame and none over 250 ms, a swap tick 1.5.
    /// Wall time grows with machine load, so they run alone (@coordinator-opus's ruling, 2026-12-10): the parallel
    /// pe-app pass skips `sim::tests::timed::`, and a step of their own runs it with `--test-threads=1`
    /// (scripts/candidate_checks.sh).
    mod timed {
        use super::*;

        /// (M2 F5 D; F6 row 5) [`join_refresh_run`] with three founders, A, a slow C and D: C's entries reach joiner B
        /// about 30 s older than its base, after its import. B fetches history from a holder, re-bases, and ends with
        /// nothing damaged or diverged and no fault. Prints the freeze B's player sees (@coordinator-opus's ruling A:
        /// past about 1 s here, the background re-run comes before the next user test).
        #[test]
        #[cfg_attr(debug_assertions, ignore = "release only: four ball pits on scripted time (run with --release)")]
        fn a_slow_member_s_entries_30_s_older_than_the_joiner_s_base_reach_it_by_a_history_fetch() {
            // Long enough for the relink to drain (@engine-architect): B's h then ends within 2 s, and its pairs, which
            // sign nothing above a hole while the gap fills, are in step again.
            let seen = join_refresh_run(30.0, true, 60, None);
            println!(
                "history fetch row, 30 s: {seen}; B's indicator while its history job ran {:?}",
                seen.history_behind_shown
            );
            assert_clean(&seen);
            assert!(seen.history.1 > 0, "B fetched no history: the row doesn't test D: {seen}");
            // (M2 A4 S2) The whole time B applies the history in the background, its status says how far behind it is.
            let (open, shown) = seen.history_behind_shown;
            assert!(
                open > 0 && shown > 0,
                "no 'Behind by' while B's history job ran: {open} ticks open, {shown} shown"
            );
            assert_eq!(seen.pairs_in_step.0, seen.pairs_in_step.1, "every pair in step at the end: {seen}");
            assert_ticks(&seen);
        }
        /// (Fix (a), @engine-architect's measure) No member slow: B's image is at or above its `Admit`, so it is
        /// present, holds its hands and plays from its import, and starts no history fetch in its first 10 s. It sends
        /// its own `Admit` with its ask and with its first actions (A1, C4 (b); @fable-reviewer's guard).
        #[test]
        #[cfg_attr(debug_assertions, ignore = "release only: four ball pits on scripted time (run with --release)")]
        fn a_joiner_with_no_slow_member_plays_from_its_import_and_fetches_no_history() {
            let seen = join_refresh_run(0.0, true, 20, None);
            println!("join row, no member slow: {seen}");
            assert_clean(&seen);
            assert_eq!(seen.early_fetches, 0, "a history fetch with no member slow: {seen}");
            // (A1, C4 (b); @fable-reviewer's guard) B sent its own `Admit` with its ask and its first actions: a
            // joiner's `admit_message` gave nothing before (@neon-reviewer's finding).
            assert!(seen.b_admits_sent >= 2, "B's own Admit sent {} times: {seen}", seen.b_admits_sent);
            assert_eq!(seen.pairs_in_step.0, seen.pairs_in_step.1, "every pair in step at the end: {seen}");
            assert_ticks(&seen);
        }
        /// The same with C's entries about three minutes older than B's base: the freeze at "a few minutes".
        #[test]
        #[cfg_attr(debug_assertions, ignore = "release only: four ball pits on scripted time (run with --release)")]
        fn a_slow_member_s_entries_three_minutes_older_than_the_joiner_s_base_reach_it_by_a_history_fetch() {
            // About 3 min of C's chain relinks at a net catch-up of about 90 frames in 120: about 250 s
            // (@engine-architect, f5a1's trace); the run goes on until it drains.
            let seen = join_refresh_run(180.0, true, 330, None);
            // Feed pacing can hide an inline job from the tick budgets. Check B's history workers directly.
            let r = &seen.b.reruns;
            assert!(r.history_started > 0, "B started no history job");
            assert_eq!(r.history_threaded, r.history_started, "B ran a history job on its tick");
            println!("history fetch row, 180 s: {seen}");
            assert_clean(&seen);
            assert!(seen.history.1 > 0, "B fetched no history: the row doesn't test D: {seen}");
            assert_eq!(seen.pairs_in_step.0, seen.pairs_in_step.1, "every pair in step at the end: {seen}");
            assert_ticks(&seen);
        }
        /// (F6 row 5, @coordinator-opus's second case) A thin link: only C's Action lane is held, for 45 s, while its
        /// Protocol lane keeps the link heard, so the outage allowance doesn't apply and C's backlog drains at the rate
        /// budget (about 2.1x real time [I]: a stall takes about 0.9x its length more to drain). Run long enough to
        /// drain: every member ends in step with every other (no entry shed), and B's history fetch completes.
        #[test]
        #[cfg_attr(debug_assertions, ignore = "release only: four ball pits on scripted time (run with --release)")]
        fn a_slow_member_s_action_lane_held_45_s_drains_and_the_joiner_s_history_fetch_completes() {
            let seen = join_refresh_run(40.0, true, 90, Some(Lane::Action));
            println!("history fetch row, Action lane held 45 s: {seen}");
            assert_clean(&seen);
            assert!(seen.history.1 > 0, "B's history fetch didn't complete: {seen}");
            assert_eq!(seen.pairs_in_step.0, seen.pairs_in_step.1, "every pair in step at the end: {seen}");
            assert_ticks(&seen);
        }
    }

    /// F3 at n = 2 (@engine-architect's L2 on fc24bc9c; F3 S5, the user's ruling "2"): member 1 at half speed. Past the
    /// freeze delay (3 s here) it doesn't freeze. It says so once, its status says how far behind it is and never
    /// speaks of confirming (M2 A4 S2: F6 has no votes), and member 0's hands are never held.
    #[test]
    fn at_n_2_a_member_at_half_speed_never_freezes_and_shows_how_far_behind_it_is() {
        const FRAMES: u64 = 900;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let status = Arc::new(pe_render::notices::StatusLine::default());
        let mut sims = half_speed_session(2, &clock, &hub, &status);
        let (mut shown_late, mut shown_behind) = (0u64, 0u64);
        for f in 1..=FRAMES {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            for (s, _, notices) in sims.iter_mut() {
                s.tick(now).expect("ticked");
                notices.extend(s.take_notices());
                assert!(!s.resyncing(), "nobody freezes at n = 2");
            }
            match status.get() {
                Some(t) if t.contains("confirming") => shown_late += 1,
                Some(t) if t.starts_with("Behind by") => shown_behind += 1,
                _ => {}
            }
        }
        let (slow, fast) = (&sims[1], &sims[0]);
        println!(
            "late {shown_late} behind {shown_behind}; slow {:?}; notices {:?}; fast inputs {}",
            slow.0.stats(),
            slow.2,
            fast.0.stats().inputs
        );
        assert_eq!(slow.0.stats().resyncs_started, 0, "no resync at n = 2");
        assert!(slow.0.stats().lag_max_ms >= 2000, "it fell behind: {:?}", slow.0.stats());
        assert_eq!(slow.2.iter().filter(|n| n.starts_with("slow:")).count(), 1, "told once: {:?}", slow.2);
        assert!(
            slow.2.iter().any(|n| n.starts_with("status: shown: Behind by")),
            "the log carries the indicator: {:?}",
            slow.2
        );
        assert!(
            shown_behind > 0 && shown_late == 0,
            "behind, never 'confirming late' (no votes): {shown_behind} {shown_late}"
        );
        // Never held (@engine-architect's nit on fe61d5f1: `hands_paced` is 0 since S1, so count what went in): both
        // hands at the floor at least, every frame from the first.
        let fs = fast.0.stats();
        let gap = (u64::from(RATE.hz()) / HAND_FLOOR_HZ).max(1);
        assert!(
            fs.inputs + fs.inputs_refused >= 2 * (FRAMES / gap) - 4,
            "the other member's hands went in at the floor: {} + {}",
            fs.inputs,
            fs.inputs_refused
        );
        for (i, (s, _, _)) in sims.iter().enumerate() {
            let d = s.diverge_counters().expect("pe-diverge");
            assert_eq!((d.episodes, d.desyncs), (0, 0), "member {i}: {d:?}");
        }
    }

    /// F3 (@item:primordial-engine/a-member-that-can-t-simulate-in-real-time-freeze; divergence.md 4.6): three members,
    /// member 2 at half speed from frame 60. It falls behind and says so on its status line. Past the freeze delay (3 s
    /// here, a minute in play) it never freezes (the user's; @coordinator-opus): it is
    /// told once, keeps playing and stepping, and starts no resync. The other two finalize throughout without it, and
    /// nobody's roots ever split.
    #[test]
    fn a_member_at_half_speed_among_three_never_freezes_and_the_others_finalize_without_it() {
        const FRAMES: u64 = 1500;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let status = Arc::new(pe_render::notices::StatusLine::default());
        let mut sims = half_speed_session(3, &clock, &hub, &status);
        let (mut shown_behind, mut shown_late, mut frozen_ticks) = (0u64, 0u64, 0u64);
        let mut final_gap_max = [0u64; 2];
        for f in 1..=FRAMES {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            for (i, (s, slot, notices)) in sims.iter_mut().enumerate() {
                s.tick(now).expect("ticked");
                notices.extend(s.take_notices());
                if i == 2 {
                    frozen_ticks += u64::from(s.resyncing());
                } else if f > 120 {
                    let fin = slot.newest().and_then(|v| v.final_frame).map_or(0, |fr| fr.0);
                    final_gap_max[i] = final_gap_max[i].max(f.saturating_sub(fin));
                }
            }
            match status.get() {
                Some(t) if t.contains("confirming") => shown_late += 1,
                Some(t) if t.starts_with("Behind by") => shown_behind += 1,
                _ => {}
            }
        }
        for (i, (s, slot, notices)) in sims.iter().enumerate() {
            let v = slot.newest().expect("published");
            println!(
                "member {i}: final {:?} at frame {:?}; diverge {:?}; {:?}; notices {notices:?}",
                v.final_frame,
                v.frame,
                s.diverge_counters(),
                s.stats()
            );
        }
        let slow = &sims[2].0;
        assert_eq!(frozen_ticks, 0, "it never froze");
        assert_eq!(slow.stats().resyncs_started, 0, "and started no resync");
        assert!(slow.stats().lag_max_ms >= 2000, "it fell behind: {:?}", slow.stats());
        assert!(
            shown_behind > 0 && shown_late == 0,
            "behind, never 'confirming late' at n = 3: {shown_behind} {shown_late}"
        );
        let notices = &sims[2].2;
        assert_eq!(notices.iter().filter(|n| n.starts_with("slow:")).count(), 1, "told once: {notices:?}");
        for (i, (s, _, _)) in sims.iter().enumerate() {
            let d = s.diverge_counters().expect("pe-diverge");
            assert_eq!((d.episodes, d.desyncs, d.rung_failures), (0, 0, 0), "member {i}: {d:?}");
        }
        // The other two finalize throughout: within 2 s of the present after the start.
        assert!(final_gap_max.iter().all(|g| *g <= 2 * u64::from(RATE.hz())), "{final_gap_max:?}");
    }

    /// What [`split_run`] saw on one member.
    #[derive(Debug)]
    struct SplitSide {
        stats: SimStats,
        final_frame: Option<Frame>,
        /// Ticks whose published health read `Repairing`.
        repairing_ticks: u64,
        health: Health,
        /// pe-diverge's desync episodes started and ended, and the frame of one with a rung still running.
        episodes: (u64, u64),
        open: Option<Frame>,
        damaged: u64,
        /// pe-diverge's counters at the end, and whether a pair this member is in was still desynced then.
        diverge: pe_diverge::Counters,
        desynced: bool,
    }

    /// Two members over sim.rs's hub, each with a pe-agree node and the ball pit, as in
    /// [`two_members_see_each_others_hands_and_finalize_over_a_network`]. Member 1's replica damages its balls at
    /// frame 121 in its live physics world only (its kept states below stay honest), so the two sign different roots
    /// under one set digest from the next signature frame: the pair is desynced (M2 F6). `wired` runs pe-diverge on
    /// both; member 1's start-up digest is made to differ, so a self-test there would fail.
    fn split_run(wired: bool) -> (Vec<SplitSide>, u64) {
        use pe_agree::Node;
        use pe_seams::test_util::TestKeys;
        const FRAMES: u64 = 720;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let at = [[-0.5, 1.0, -0.4], [0.5, 1.1, -0.3]];
        let mut sims = Vec::new();
        let mut counts = Vec::new();
        for (i, feed) in at.iter().enumerate() {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let inner =
                crate::world::ball_pit_replica(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let damaged = Arc::new(std::sync::atomic::AtomicU64::new(0));
            counts.push(damaged.clone());
            let replica = Box::new(Damaged {
                inner,
                at: (i == 1).then_some(Frame(121)),
                damaged,
                half_from: None,
                half_base: None,
                rewind: None,
                budget_frames: None,
                hold_final_below: None,
                stalled: None,
                short_job: None,
                bad_root: None,
                seen: None,
                checked_history: None,
                history_cancels: Arc::default(),
                hold_script: None,
                hold_scripted: None,
                refuse_history: false,
                bad_history_roots: 0,
                no_final: false,
            });
            let slot = Arc::new(FrameSlot::new());
            let mut sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), Arc::new(StillHands(*feed)))
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_image_verifier(Arc::new(keys.clone()));
            if wired {
                sim = sim.with_diverge(pe_diverge::Config::default(), None).expect("pe-diverge");
                if i == 1 {
                    sim.diverge.as_mut().expect("wired").set_startup_digest(Err("a different machine".into()));
                }
            }
            sims.push((sim, slot, 0u64));
        }
        for f in 1..=FRAMES {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            for (s, _, repairing) in &mut sims {
                s.tick(now).expect("ticked");
                *repairing += u64::from(matches!(s.health(), Health::Repairing { .. }));
            }
        }
        let sides = sims
            .into_iter()
            .zip(counts)
            .map(|((s, slot, repairing_ticks), damaged)| SplitSide {
                final_frame: slot.newest().expect("published").final_frame,
                health: s.health(),
                episodes: s.diverge_counters().map_or((0, 0), |c| (c.episodes, c.episodes_ended)),
                open: s.diverge.as_ref().and_then(|d| d.d.open_since()),
                stats: s.stats().clone(),
                repairing_ticks,
                damaged: damaged.load(Ordering::SeqCst),
                diverge: s.diverge_counters().cloned().unwrap_or_default(),
                desynced: s.agree.pair_states().iter().any(|p| matches!(p.state, pe_seams::PairState::Desynced { .. })),
            })
            .collect();
        (sides, FRAMES)
    }

    /// (M2 F6) @item:primordial-engine/pe-app-runs-pe-diverge-app-md-step-5-and-health-r's acceptance, on frame
    /// signatures: member 1's live state goes wrong at frame 121, the pair desyncs at the next signature frame, and
    /// pe-diverge's step 1 heals it (design note 4.3, U1 (a)): member 1's recheck from its kept state at or below the
    /// last frame in step computes the honest state, its swap changes the roots it had recorded, the corrected
    /// signatures go out, and the pair compares in step again. Health reads `Repairing` while the rung runs, `Agreed`
    /// after; the settled frame never stops. Member 1 never needs its self-test (it would fail).
    #[test]
    fn a_desync_opens_an_episode_and_the_recheck_heals_it() {
        let (sides, frames) = split_run(true);
        for (i, side) in sides.iter().enumerate() {
            println!("member {i}: {side:?}");
        }
        assert!(sides[1].damaged > 0, "the damage ran");
        assert!(sides.iter().all(|s| s.stats.desync_episodes >= 1), "a desync opened on both");
        assert!(sides[1].repairing_ticks > 0, "member 1's health read Repairing while its recheck ran");
        assert!(sides.iter().all(|s| s.episodes.1 == s.episodes.0 && s.open.is_none()), "the episodes ended");
        let (d0, d1) = (&sides[0].diverge, &sides[1].diverge);
        assert!(d1.rechecks_changed >= 1 && d1.cured_by_rung[0] >= 1, "member 1 cured by rung 1: {d1:?}");
        assert_eq!((d0.rechecks_changed, d0.takes, d1.takes), (0, 0, 0), "nobody took a world: {d0:?} {d1:?}");
        assert_eq!(sides[1].stats.self_tests, 0, "member 1 never needed its self-test");
        assert_eq!(sides[0].stats.self_tests_failed, 0, "member 0's self-test, if it ran, passed");
        for (i, s) in sides.iter().enumerate() {
            assert!(!s.desynced, "member {i}: in step at the end");
            assert_eq!(s.health, Health::Agreed, "member {i}: agreed again");
            assert!(s.final_frame.is_some_and(|f| f.0 + 300 >= frames), "member {i}: final {:?}", s.final_frame);
            assert_eq!(s.stats.repair_refused, 0, "member {i}");
        }
    }

    /// The red half: the same desync with no pe-diverge stays for good. Nothing repairs it; the pair stays desynced
    /// and is shown, while each member's settled frame goes on (@coordinator-opus's ruling (a), 2026-12-10).
    #[test]
    fn without_pe_diverge_a_desync_never_heals() {
        let (sides, frames) = split_run(false);
        for (i, s) in sides.iter().enumerate() {
            println!("member {i}: {s:?}");
            assert!(s.desynced, "member {i}: still desynced at the end");
            assert_eq!(s.health, Health::Agreed, "member {i}: no repair runs, so health is the replica's");
            assert!(s.final_frame.is_some_and(|f| f.0 + 300 >= frames), "member {i}: final {:?}", s.final_frame);
        }
    }

    /// What [`fault_run`] saw on one member.
    #[derive(Debug)]
    struct FaultSide {
        me: MemberKey,
        stats: SimStats,
        /// pe-diverge's counters at the end (`stats.diverge` is filled only for the end line).
        diverge: pe_diverge::Counters,
        final_frame: Option<Frame>,
        health: Health,
        /// pe-diverge's cures by rung, rung 1 first.
        cured: [u64; 5],
        /// pe-diverge's desync episodes started.
        episodes: u64,
        /// The radius this member's views drew the fault's ball at: the largest seen, and the last.
        radius_max: f32,
        radius_last: Option<f32>,
        /// Every notice it printed.
        notices: Vec<String>,
        /// Its frame-signature pairs at the end (pe-agree's `pair_states`), and the status line's part about pairs
        /// out of sync ([`crate::desync`], M2 F2).
        pairs: Vec<pe_seams::PairView>,
        status_desync: Option<String>,
        /// Each bundle it wrote: its rung and its `build` line.
        bundles: Vec<(u8, String)>,
        /// (M2 F6) The signature frame of the first desync pe-diverge reported here (its `Desynced` event), if any.
        desync_at: Option<Frame>,
        /// In a [`FaultCase::hold`] run, who holds the held ball at the end, as this member's world says.
        held: Option<(MemberKey, ObjectId)>,
        /// Its cut log (`PE_CUT_LOG`, [`crate::cutlog`]), read back: the cuts, and the rollbacks' lines (1.11).
        cuts: CutLines,
        rollbacks: RollbackLines,
        /// S3 v1.22's promise (@fable-reviewer's M2 on P2-3): own entries checked against the stamp floor in force
        /// when each was signed, those stamped below it, and the ticks the replica's frame stood below the floor.
        floor: (usize, Vec<String>, usize),
        /// In a [`FaultCase::fail_first_take`] run, member 1's desync reason right after its first take failed.
        failed_take: Option<Option<String>>,
    }

    /// A member's rollback lines, read back; its `Debug` gives the count.
    struct RollbackLines(Vec<crate::cutlog::RollbackLine>);

    impl std::fmt::Debug for RollbackLines {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{} rollback lines", self.0.len())
        }
    }

    /// A member's cut log, read back; its `Debug` counts the lines by result instead of printing each.
    struct CutLines(Vec<crate::cutlog::CutLine>);

    impl std::fmt::Debug for CutLines {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let n = |r: &str| self.0.iter().filter(|l| l.result == r).count();
            let (agreed, diverged, damaged) = (n("agreed"), n("diverged"), n("damaged"));
            write!(f, "{} lines ({agreed} agreed, {diverged} diverged, {damaged} damaged)", self.0.len())
        }
    }

    /// How [`fault_run_with`]'s two members are linked, and what member 0's hands do.
    #[derive(Clone, Copy, Debug, Default)]
    struct FaultCase {
        /// Each message between the two members this late, both ways, in host nanoseconds.
        delay_ns: i64,
        /// Member 0's physics images to member 1 this much later again ([`Hub::image_late`]).
        image_late_ns: i64,
        /// Member 0's left hand closes on the highest ball at frame 93 and lifts it 5 mm a frame from frame 104 to
        /// 160, through the split (the fault fires at 121), its step-1 replay and the repair; it holds it to the end.
        hold: bool,
        /// Member 1's frame at this fixed cost ([`Budget::with_fixed_cost`]), so its catch-up after the repair spans
        /// ticks whatever the machine and the build profile; `None` measures.
        slow_ns: Option<u64>,
        /// Member 1's first world taken for pe-diverge fails as if no holder served it (`Sim::fail_join`).
        fail_first_take: bool,
    }

    /// The fault's ball's radius in `view`, if it is drawn as a sphere.
    fn ball_radius(view: &FrameView, ball: pe_seams::ObjectId) -> Option<f32> {
        view.objects.iter().find(|o| o.id == ball).and_then(|o| match o.shape {
            Some(pe_seams::Shape::Sphere { radius }) => Some(radius),
            _ => None,
        })
    }

    /// Two members over sim.rs's hub, each with a pe-agree node, the ball pit and pe-diverge, as [`split_run`]. Member 1
    /// runs `fault` ([`crate::fault`]): its replica doubles the highest ball's radius at the end of the fault's frame,
    /// each time it steps that frame, and from the first firing its self-test reports `Failed` by injection. With
    /// `typed`, the console's `fault` is typed for it before the tick of that host frame. Each member writes its
    /// bundles to a folder of its own, which the run reads back and removes.
    fn fault_run(fault: &Arc<crate::fault::Fault>, typed: Option<u64>) -> (Vec<FaultSide>, u64) {
        fault_run_over(fault, typed, 0)
    }

    /// [`fault_run`] with each message between the two members `delay_ns` late, both ways.
    fn fault_run_over(fault: &Arc<crate::fault::Fault>, typed: Option<u64>, delay_ns: i64) -> (Vec<FaultSide>, u64) {
        fault_run_with(fault, typed, FaultCase { delay_ns, ..FaultCase::default() })
    }

    /// [`fault_run`] as `case` says.
    fn fault_run_with(fault: &Arc<crate::fault::Fault>, typed: Option<u64>, case: FaultCase) -> (Vec<FaultSide>, u64) {
        use pe_agree::Node;
        use pe_seams::test_util::TestKeys;
        // (M2 F6) A take spans several signature periods: the desync is compared about 2 s after its frame, the recheck
        // and the self-check run, the image is pulled, the re-run swaps in, and the pair compares in step at a later
        // signature frame.
        const FRAMES: u64 = 1_200;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        if case.delay_ns > 0 {
            let mut d = hub.delay.lock().expect("the delays");
            d.insert((members[0], members[1]), case.delay_ns);
            d.insert((members[1], members[0]), case.delay_ns);
        }
        if case.image_late_ns > 0 {
            hub.image_late.lock().expect("the image delays").insert((keys.key(0), keys.key(1)), case.image_late_ns);
        }
        let puppet = Puppet::default();
        let at = [[-0.5, 1.0, -0.4], [0.5, 1.1, -0.3]];
        // A folder of this run's own, beside the test executable: the fault tests run in parallel in one process.
        static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let run = RUNS.fetch_add(1, Ordering::SeqCst);
        let exe = std::env::current_exe().expect("the test executable");
        let base = exe.parent().expect("its folder").join(format!("pe-app-fault-run-{}-{run}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mut sims = Vec::new();
        for (i, feed) in at.iter().enumerate() {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let mine = (i == 1).then(|| fault.clone());
            let replica =
                crate::world::ball_pit_replica_with(world, &members, me, RATE, clock.clone(), runner(), mine.clone())
                    .expect("a replica");
            let slot = Arc::new(FrameSlot::new());
            let hands: Arc<dyn pe_seams::HandFeed> = if case.hold && i == 0 {
                // Both hands tracked and open where `StillHands` would put them, until the left takes the ball.
                puppet.set_hand(0, [feed[0] - 0.2, feed[1], feed[2]], false);
                puppet.set_hand(1, [feed[0] + 0.2, feed[1], feed[2]], false);
                Arc::new(puppet.clone())
            } else {
                Arc::new(StillHands(*feed))
            };
            let events = Arc::new(std::sync::Mutex::new(Vec::new()));
            let cut_log = crate::cutlog::test_util::Shared::default();
            let log = crate::cutlog::CutLog::to_writer(Box::new(cut_log.clone()), HostTime(0)).expect("a cut log");
            let budget = match case.slow_ns.filter(|_| i == 1) {
                Some(ns) => Budget::new(RATE).with_fixed_cost(Duration::from_nanos(ns)),
                None => Budget::new(RATE),
            };
            let mut sim = Sim::new(Box::new(node), Box::new(replica), clock.clone(), slot.clone(), budget)
                .with_local(me, keys.nonce(i, 0), hands)
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_image_verifier(Arc::new(keys.clone()))
                .with_event_log(events.clone())
                .with_cut_log(log)
                .with_diverge(pe_diverge::Config::default(), Some(base.join(format!("member{i}"))))
                .expect("pe-diverge");
            if let Some(f) = mine {
                sim = sim.with_fault(f);
            }
            sims.push((sim, slot, Vec::new(), 0f32, events, cut_log));
        }
        let mut held: Option<(ObjectId, [f32; 3])> = None;
        let mut failed_take: Option<Option<String>> = None;
        for f in 1..=FRAMES {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            let s = &mut sims[1].0;
            if case.fail_first_take
                && failed_take.is_none()
                && s.image_join.is_some()
                && s.history_check.as_ref().is_some_and(|c| c.take.is_some() && !c.catchup)
            {
                s.fail_join("no member served it (the row's stand-in)".to_string(), now);
                failed_take = Some(s.desync.reason().map(str::to_string));
            }
            if typed == Some(f) {
                println!("typed: {}", crate::fault::on_command(Some(fault)).expect("`fault` goes in"));
            }
            for (s, slot, notices, radius_max, _, _) in &mut sims {
                s.tick(now).expect("ticked");
                notices.extend(s.take_notices());
                let drawn = fault.ball().zip(slot.newest()).and_then(|(b, v)| ball_radius(&v, b));
                *radius_max = radius_max.max(drawn.unwrap_or(0.0));
            }
            // The hold, as the grab test's: to the ball open, closed three frames later, lifted after ten more.
            match (case.hold, f, held) {
                (true, 90, _) => {
                    let v = sims[0].1.newest().expect("published");
                    let ball = top_ball(&v);
                    let at = rig_at(&v, ball);
                    puppet.set_hand(0, at, false);
                    held = Some((ball, at));
                }
                (true, 93, Some((_, at))) => puppet.set_hand(0, at, true),
                (true, 104..=160, Some((_, at))) => {
                    puppet.set_hand(0, [at[0], at[1] + 0.005 * (f - 103) as f32, at[2]], true);
                }
                _ => {}
            }
        }
        let sides: Vec<FaultSide> = (sims.into_iter().enumerate())
            .map(|(i, (s, slot, notices, radius_max, events, cut_log))| {
                let view = slot.newest().expect("published");
                let (stats, health) = (s.stats().clone(), s.health());
                let (pairs, status_desync) = (s.agree.pair_states(), s.status_desync.clone());
                let cured = s.diverge_counters().map_or([0; 5], |c| c.cured_by_rung);
                let episodes = s.diverge_counters().map_or(0, |c| c.episodes);
                let diverge = s.diverge_counters().cloned().unwrap_or_default();
                let claim = |ball| crate::api::snapshot_of(&*s.replica).expect("a world").claim(ball);
                let held = held.and_then(|(ball, _)| claim(ball)).map(|c| (c.member, c.hand));
                let _ = events;
                let desync_at = (notices.iter())
                    .find_map(|n| {
                        n.strip_prefix("divergence: Desynced {")?
                            .split("at: Frame(")
                            .nth(1)?
                            .split(')')
                            .next()?
                            .parse()
                            .ok()
                    })
                    .map(Frame);
                let floor = {
                    let me = keys.key(i);
                    let mut own: Vec<(u64, Frame)> = Vec::new();
                    for f in s.agree.kept_from().0..s.replica.frame().0 + 600 {
                        for e in s.agree.entries_at(Frame(f)).into_iter().flatten() {
                            if e.entry.author == me {
                                own.push((e.entry.seq, e.entry.stamp));
                            }
                        }
                    }
                    let trace = &s.stamp_trace;
                    let below: Vec<String> = own
                        .iter()
                        .filter_map(|&(seq, stamp)| {
                            let floor = trace.iter().rev().find(|t| t.0 < seq).map_or(Frame(0), |t| t.1);
                            (stamp < floor).then(|| format!("seq {seq} stamped {stamp:?} below the floor {floor:?}"))
                        })
                        .collect();
                    (own.len(), below, trace.iter().filter(|t| t.2 < t.1).count())
                };
                // Dropping the simulation closes its I/O thread, which first writes every queued bundle, and
                // flushes its cut log.
                drop(s);
                let cuts = CutLines(crate::cutlog::parse(&cut_log.text()));
                let rollbacks = RollbackLines(crate::cutlog::parse_rollbacks(&cut_log.text()));
                let dir = base.join(format!("member{i}"));
                let mut bundles: Vec<(u8, String)> = (std::fs::read_dir(&dir).into_iter().flatten().flatten())
                    .map(|e| std::fs::read(e.path()).expect("a bundle"))
                    .map(|bytes| pe_diverge::FaultBundle::decode(&bytes).expect("a bundle decodes"))
                    .map(|b| (b.rung, b.build))
                    .collect();
                bundles.sort();
                FaultSide {
                    me: keys.key(i),
                    stats,
                    diverge,
                    final_frame: view.final_frame,
                    health,
                    cured,
                    episodes,
                    radius_max,
                    radius_last: fault.ball().and_then(|b| ball_radius(&view, b)),
                    notices,
                    pairs,
                    status_desync,
                    bundles,
                    desync_at,
                    held,
                    cuts,
                    rollbacks,
                    floor,
                    failed_take: if i == 1 { failed_take.clone() } else { None },
                }
            })
            .collect();
        let _ = std::fs::remove_dir_all(&base);
        for (i, s) in sides.iter().enumerate() {
            println!("member {i}: {s:?}");
        }
        println!("fault: {fault:?}");
        (sides, FRAMES)
    }

    /// (M2 F6) The cut logs through a desync and its repair (`PE_CUT_LOG`, the pull-ahead plan's 1.2), at n = 2: each
    /// log holds one `signed` line per signature frame it signed (and one more per corrected signature). Member 1's
    /// lines from the desync until it took member 0's world carry other roots than member 0's; from a later frame on,
    /// both logs name the same root at every frame both signed, and they go on signing after the repair.
    #[test]
    fn both_cut_logs_carry_equal_signed_roots_after_the_desync_is_repaired() {
        let fault = crate::fault::Fault::new(Frame(121));
        let (sides, frames) = fault_run(&fault, None);
        let at = sides[1].desync_at.expect("member 1 saw the desync");
        for (i, s) in sides.iter().enumerate() {
            let lines = &s.cuts.0;
            let other: Vec<_> = lines.iter().filter(|l| l.result != "signed").collect();
            assert!(other.is_empty(), "member {i}: {other:?}");
            let last = lines.last().map(|l| l.frame);
            assert!(last.is_some_and(|f| f + 600 >= frames), "member {i}: signing went on? last {last:?}");
        }
        // The newest root each member signed at each frame (a corrected signature replaces the first).
        let newest =
            |s: &FaultSide| -> BTreeMap<u64, String> { s.cuts.0.iter().map(|l| (l.frame, l.root.clone())).collect() };
        let (a, b) = (newest(&sides[0]), newest(&sides[1]));
        assert_ne!(a.get(&at.0), b.get(&at.0), "the two signed other roots at the desync's frame {at:?}");
        let both: Vec<_> =
            a.iter().filter(|(f, _)| **f > at.0).filter_map(|(f, r)| b.get(f).map(|q| (*f, r, q))).collect();
        let first_equal = both.iter().position(|(_, r, q)| r == q).expect("a frame both signed alike after the desync");
        let after = &both[first_equal..];
        assert!(after.len() >= 2, "{} frames both signed after the repair", after.len());
        for (f, r, q) in after {
            assert_eq!(r, q, "frame {f}: the two machines signed different roots after the repair");
        }
    }

    /// The rollback-cause line (1.11; @coordinator-opus; @design-reviewer's M1 on 6408fdbe): two members
    /// 30 ms apart each way, the fault never firing. Each rolls back for the other's late entries and writes one line
    /// per rollback in its cut log. Each line names the changed frame, at or above the keyframe restored, and the
    /// other member's entries there. Keyframes are 4 frames apart at 60 Hz, so many changes fall between two, and
    /// there `to` alone would point at the wrong frame. No code commit runs, so no line names a prediction's end.
    #[test]
    fn each_rollback_s_line_names_the_entries_it_stepped_again_for() {
        let fault = crate::fault::Fault::new(Frame(1_000_000));
        let (sides, _) = fault_run_over(&fault, None, 30_000_000);
        for (i, s) in sides.iter().enumerate() {
            let rb = &s.rollbacks.0;
            let between = rb.iter().filter(|r| r.changed.is_some_and(|f| f > r.to)).count();
            println!(
                "member {i}: {} rollbacks, {} lines, {between} changed above the keyframe; first {:?}",
                s.stats.phases.rollbacks,
                rb.len(),
                rb.first()
            );
            assert!(!rb.is_empty(), "member {i} rolled back over the slow link");
            assert_eq!((rb.len() as u64, s.stats.rollback_lines), (s.stats.phases.rollbacks, s.stats.phases.rollbacks));
            assert!(rb.iter().all(|r| r.depth >= 1 && r.to < r.present + 60), "member {i}: {rb:?}");
            // Every line has its cause: a change at or above the keyframe, and no prediction.
            let bad: Vec<_> = rb.iter().filter(|r| r.replay.is_some() || r.changed.is_none_or(|f| f < r.to)).collect();
            assert!(bad.is_empty(), "member {i}: {bad:?}");
            assert!(between > 0, "member {i}: some change fell between two keyframes");
            // What changed there: the other member's entry at the changed frame, or a void.
            let explained =
                |r: &&crate::cutlog::RollbackLine| r.at.iter().any(|e| !e.starts_with('*')) || !r.voided.is_empty();
            let unexplained: Vec<_> = rb.iter().filter(|r| !explained(r)).collect();
            assert!(unexplained.is_empty(), "member {i}: {} of {}: {unexplained:?}", unexplained.len(), rb.len());
        }
    }

    /// @item:primordial-engine/pe-app-inject-fault-at-a-runtime-flag-that-alter (M1 demo step 7; @coordinator-opus), on
    /// frame signatures (M2 F6): the fault on member 1 makes its roots differ from the next signature frame, a desync
    /// at n = 2. Member 1's recheck can't cure it, since its re-run steps frame 121 again; with no majority each
    /// machine's self-check runs (design note 4.3 step 3). Member 1's fails by injection, so it takes member 0's world,
    /// which restores the ball; member 0's passes, and it does nothing. Both write bundles, member 1's saying the
    /// failure was injected, and both go on signing equal roots.
    #[test]
    fn an_injected_fault_is_found_and_rung_2_restores_the_ball() {
        let fault = crate::fault::Fault::new(Frame(121));
        let (sides, frames) = fault_run(&fault, None);
        a_fault_was_found_and_rung_2_restored_the_ball(&sides, &fault, frames);
    }

    /// S3 v1.22 (@fable-reviewer's M2 on P2-3): no entry of a member is stamped below the highest frame it passed to
    /// agreement's `stepped`, the next-stamp frame its announcements promise, through member 1's rung-2 repair (a world
    /// taken), whose swap moves its replica's frame. Member 1 runs at a fixed 2 ms a frame, so its catch-up after the
    /// repair spans ticks: on the re-run stack a release build caught up within one tick, and the replica was never
    /// seen below its floor (@integrator-1's batch B run, Linux and Windows).
    #[test]
    fn no_own_entry_is_stamped_below_the_stepped_floor_through_a_rung_2_repair() {
        let fault = crate::fault::Fault::new(Frame(121));
        let (sides, _) = fault_run_with(&fault, None, FaultCase { slow_ns: Some(2_000_000), ..FaultCase::default() });
        for (i, s) in sides.iter().enumerate() {
            let (checked, below, back) = &s.floor;
            println!(
                "member {i}: {checked} own entries checked, {} below the floor, {back} ticks behind it",
                below.len()
            );
            assert!(*checked > 50, "member {i}: {checked} own entries checked");
            assert!(below.is_empty(), "member {i}: {below:?}");
        }
        assert!(sides[1].floor.2 > 0, "member 1's replica never stood below its stepped floor: the premise is gone");
    }

    /// The same with `--arm-fault` (@coordinator-opus): the console's `fault`, typed before the tick of
    /// host frame 121, fires at the next frame the replica steps, which the console names, and the repair is the same.
    #[test]
    fn a_typed_fault_fires_at_the_next_frame_and_rung_2_restores_the_ball() {
        let fault = crate::fault::Fault::typed();
        assert!(crate::fault::on_command(None).is_err(), "refused without --arm-fault");
        let (sides, frames) = fault_run(&fault, Some(121));
        let at = fault.at().expect("the frame was set");
        assert!((119..=123).contains(&at.0), "the next frame: {at:?}");
        let told = format!("FAULT: the test fault fires at the end of frame {} (--arm-fault)", at.0);
        assert!(sides[1].notices.contains(&told), "{told}: {:?}", sides[1].notices);
        assert!(crate::fault::on_command(Some(&fault)).is_err(), "refused once its frame is set");
        a_fault_was_found_and_rung_2_restored_the_ball(&sides, &fault, frames);
    }

    /// What `replay_run` adds to the two members' plain run.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Case {
        Plain,
        /// The control: one of B's entries dropped from A's kept log.
        Dropped,
        /// The forged pair (`replay_run`).
        Void,
        /// Its control: the pair, with seq 2 put back into A's kept log.
        VoidKept,
        /// M1's demo step 8: B leaves at frame 300, and once its `Leave` has settled, B stops and A goes on alone.
        Leave,
    }

    /// What `replay_run` saw.
    struct Ran {
        verdict: crate::replay::Verdict,
        /// The final cuts A kept.
        cuts: usize,
        /// The forged pair's fate on A, in the void cases.
        forged: Forged,
        /// The frame B's `Leave` had settled by, in [`Case::Leave`].
        settled: Option<u64>,
    }

    /// What became of `replay_run`'s forged pair on A.
    #[derive(Debug, Default)]
    struct Forged {
        /// The pair's void events on A: the entry's index in the pair (0 for seq 1), the reason and the deciding cut.
        voided: Vec<(usize, pe_seams::agree::VoidReason, pe_seams::agree::CutRef)>,
        /// Seq 1's last outcome on A: the frame, and whether it applied (so the final state has its object).
        applied: Option<(Frame, bool)>,
        /// Whether A's replica ever stepped seq 2 before the cut voided it, which its predicted log decides.
        stepped: bool,
    }

    /// A joiner's Sim runs the world's input delay as the record it was admitted with carries it, not this
    /// machine's own setting (app.md 3.2): the record goes over the wire, and the joiner's Sim takes both delays from
    /// what it decodes (session.rs's join, [`Sim::with_record_delays`]).
    #[test]
    fn a_joiner_runs_the_input_delay_its_record_carries() {
        use pe_seams::test_util::TestKeys;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(17, 2);
        let (a, b) = (keys.key(0), keys.key(1));
        let params = crate::genesis::Params {
            home: None,
            nonce: [7; 32],
            build: b"pe test build".to_vec(),
            opener: a,
            joiner: Some(b),
            rate: RATE,
            display_delay_ms: 20,
            input_delay_frames: 3,
            gravity: pe_world::GRAVITY,
            seed: 5,
            preset: pe_world::preset::Preset::BallPit { balls: 8 },
            origin: pe_seams::Pos::ORIGIN,
            epoch_ns: 0,
        };
        let (genesis, ..) = crate::genesis::Genesis::ball_pit(&params, clock.clone(), runner()).expect("A's record");
        let record = crate::genesis::Genesis::decode(&genesis.encode()).expect("B decodes the record");
        let (replica, config) = record.build(b, clock.clone(), runner()).expect("B's replica");
        let node = pe_agree::Node::new(config, Box::new(keys.signer(1)), Box::new(keys.clone()), HostTime(0));
        let sim = Sim::new(Box::new(node), replica, clock, Arc::new(FrameSlot::new()), Budget::new(RATE))
            .with_local(b, keys.nonce(1, 0), Arc::new(StillHands([0.5, 1.1, -0.3])))
            .with_record_delays(&record);
        assert_eq!(sim.lead.as_ref().map(|l| l.lead()), Some(3), "the record's 3 frames, on every action");
        assert_eq!(sim.display_delay(), Duration::from_millis(20));
    }

    /// Two members from the M1 interim's two-member genesis record over sim.rs's hub, B's closed hands sweeping through
    /// the pit's balls, and A keeping its final log for `--check-replay` ([`crate::replay`]). After 600 frames, A
    /// replays its session from frame 0 ([`Case`] says what else happens).
    ///
    /// The void cases: at frame 300 both members receive two edits, each creating an object, on a second chain of B's
    /// that B's sim never made, signed by B, as a faulty B's entries would come. Seq 1 is stamped 2 frames after a grid
    /// frame `g` 6 cuts past A's final frame, and seq 2 one frame after `g`: below seq 1's, so back-stamped. B's own
    /// agreement refuses to submit an entry like seq 2 (`BelowOwnStamp`). No grid frame lies between `g` and either
    /// stamp, so the first final cut past the pair includes both, on a parent at or below `g`: seq 1 is effective, and
    /// seq 2 void as back-stamped (S3 v1.1). A's log records the deciding cut's own frames, `g` and up, when that cut is
    /// final, so a final log that kept seq 2 would make the replay differ. A late entry can't show that: it is stamped
    /// below its deciding cut's parent, and A recorded those frames before the entry came.
    fn replay_run(case: Case) -> Ran {
        use pe_agree::Node;
        use pe_seams::test_util::TestKeys;
        const FRAMES: u64 = 600;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(17, 2);
        let (a, b) = (keys.key(0), keys.key(1));
        let params = crate::genesis::Params {
            home: None,
            nonce: [7; 32],
            build: b"pe test build".to_vec(),
            opener: a,
            joiner: Some(b),
            rate: RATE,
            display_delay_ms: 0,
            input_delay_frames: 0,
            gravity: pe_world::GRAVITY,
            seed: 5,
            preset: pe_world::preset::Preset::BallPit { balls: 8 },
            origin: pe_seams::Pos::ORIGIN,
            epoch_ns: 0,
        };
        let (genesis, replica_a, config_a) =
            crate::genesis::Genesis::ball_pit(&params, clock.clone(), runner()).expect("A's record");
        let every = config_a.cut_every(RATE.hz());
        assert!(every >= 3, "the pair's two stamps fit between grid frames");
        let (replica_b, config_b) = genesis.build(b, clock.clone(), runner()).expect("B's replica");
        let hub = Hub::default();
        let sweep = clock.host_time_of(Frame(FRAMES - 120));
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut sims = Vec::new();
        for (i, (me, replica, config)) in [(a, replica_a, config_a), (b, replica_b, config_b)].into_iter().enumerate() {
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let hands: Arc<dyn pe_seams::HandFeed> =
                if i == 1 { Arc::new(SweepHands::until(sweep)) } else { Arc::new(StillHands([-0.5, 1.0, -0.4])) };
            let mut sim =
                Sim::new(Box::new(node), replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
                    .with_local(me, keys.nonce(i, 0), hands)
                    .with_transport(Box::new(Port::new(me, hub.clone())), None);
            if i == 0 {
                sim = sim
                    .with_replay_check(crate::replay::ReplayLog::new(genesis.clone()))
                    .with_event_log(events.clone());
            }
            sims.push(sim);
        }
        let mut pair: Vec<pe_seams::EntryRef> = Vec::new();
        let mut void_entry = None;
        let mut forged = Forged::default();
        let mut settled = None;
        for f in 1..=FRAMES {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            // Once its leave has settled, B has quit.
            let running = if settled.is_some() { 1 } else { 2 };
            for s in &mut sims[..running] {
                s.tick(now).expect("ticked");
            }
            if case == Case::Leave && f == 300 {
                assert_eq!(sims[1].leave_status(), LeaveStatus::Pending);
                sims[1].leave();
            } else if case == Case::Leave && f > 300 && settled.is_none() {
                settled = (sims[1].leave_status() == LeaveStatus::Settled).then_some(f);
            }
            if matches!(case, Case::Void | Case::VoidKept) && f == 300 {
                use pe_world::edit::{Actor, Op, Target, Transaction};
                let create = || {
                    let op = Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] };
                    let tx = Transaction {
                        inline: vec![],
                        actor: Actor::Person,
                        label: None,
                        preconditions: vec![],
                        ops: vec![op],
                        blobs: vec![],
                    };
                    tx.encode()
                };
                let g = sims[0].settled_frame().expect("A has a settled frame").0 + 6 * every;
                let mut chain = crate::local::Chain::new(sims[0].agree.line(), b, keys.nonce(1, 1));
                let mut signed = Vec::new();
                // (M2 F6 E) Seq 3 links past the void seq 2: the replica sees a hole there unless the source declares it
                // void (`voided_on`).
                for stamp in [g + 2, g + 1, g + 4] {
                    let e = chain
                        .entry(sims[0].replica.domain(), Frame(stamp), pe_seams::Class::Edit, create())
                        .sign(&keys.signer(1));
                    chain.took(&e);
                    signed.push(e);
                }
                pair = signed.iter().map(|e| e.id()).collect();
                void_entry = Some(signed[1].clone());
                let bytes = bytes::Bytes::from(pe_agree::codec::encode(&pe_agree::codec::Wire::Entries(signed)));
                let mut boxes = hub.boxes.lock().expect("the hub");
                // A has them from B, and B's node from A, as if relayed: B's sim never made this chain.
                for (to, from) in [(a, b), (b, a)] {
                    let q = boxes.entry(to).or_default();
                    let i = q.partition_point(|m| m.at <= now);
                    q.insert(i, Received { from, lane: pe_seams::Lane::Action, bytes: bytes.clone(), at: now });
                }
            }
            if let [seq1, seq2, ..] = pair[..] {
                // The replica keeps outcomes only for a while: the last one seen is the final cut's.
                if let Some((at, outcome)) = sims[0].replica.outcome(&seq1) {
                    forged.applied = Some((at, matches!(outcome, pe_seams::Outcome::Applied { .. })));
                }
                forged.stepped |= sims[0].replica.outcome(&seq2).is_some();
            }
        }
        if case == Case::Leave {
            assert!(settled.is_some(), "B's leave settled");
            assert_eq!(sims[0].other_members(), Vec::<MemberKey>::new(), "A's epoch is A alone");
        }
        let a_sim = &mut sims[0];
        forged.voided = events
            .lock()
            .expect("the events")
            .iter()
            .filter_map(|e| match e {
                AgreeEvent::Voided { entry, reason, cut, .. } => {
                    pair.iter().position(|x| x == entry).map(|i| (i, *reason, *cut))
                }
                _ => None,
            })
            .collect();
        let log = a_sim.replay.as_mut().expect("A keeps its log");
        match case {
            Case::Dropped => assert!(log.drop_entry(|e| e.entry.author != b), "one of B's entries to drop"),
            Case::VoidKept => log.add_entry(void_entry.expect("the pair")),
            Case::Plain | Case::Void | Case::Leave => {}
        }
        let cuts = log.cuts();
        let replay = a_sim.start_replay().expect("armed").expect("the replay's thread");
        Ran { verdict: replay.join().expect("the replay ends"), cuts, forged, settled }
    }

    /// @item:primordial-engine/m1-acceptance-the-live-run-equals-the-replay-a-r: A's replay of its session from frame 0
    /// reaches every final cut's root, B's hand entries and the pit's contacts included.
    #[test]
    fn the_openers_replay_from_frame_0_reaches_every_final_cuts_root() {
        let Ran { verdict, cuts, .. } = replay_run(Case::Plain);
        println!("{}", verdict.line());
        // (M2 F6) The signature frames A signed: below the time floor (400 frames), 4 in this 600-frame run. Any number
        // above a few shows the replay ran and compared.
        assert!(cuts >= 3, "A kept {cuts} signature frames");
        assert!(
            matches!(verdict, crate::replay::Verdict::Equal { cuts: n, last, modules: 0 } if n == cuts && last.0 >= 300),
            "{verdict:?}"
        );
    }

    /// The control: a log missing one of B's entries replays to another root, and the replay names the first final cut
    /// whose root differs.
    #[test]
    fn a_replay_of_a_log_missing_an_entry_differs() {
        let verdict = replay_run(Case::Dropped).verdict;
        println!("{}", verdict.line());
        assert!(matches!(verdict, crate::replay::Verdict::Differs { .. }), "{verdict:?}");
    }

    /// @design-reviewer's L1 on cbd81a02: a void entry inside its deciding cut's frames. The cut
    /// voids seq 2 of `replay_run`'s forged pair as back-stamped and makes seq 1 effective, and S3's final log, which A
    /// kept, has seq 1 and not seq 2. The replay steps exactly that log, and reaches every final cut's root: the agreed
    /// roots were taken with the cut's effective entries only (`Replica::root_at_cut`).
    #[test]
    fn the_replay_equals_the_live_run_with_a_void_entry() {
        use pe_seams::agree::VoidReason;
        let Ran { verdict, cuts, forged, .. } = replay_run(Case::Void);
        println!("{} ({forged:?})", verdict.line());
        assert!(matches!(forged.voided[..], [(1, VoidReason::BackStamped, _)]), "only seq 2 void, as back-stamped");
        assert!(matches!(forged.applied, Some((_, true))), "seq 1 applied on A, so the replay has to step it");
        // (M2 F6 E, @engine-architect) The void is a filled place in B's chain (`EntrySource::voided_on`), not a hole:
        // A signs on above it, and the replay, the oracle, reaches the same roots there.
        let void_at = forged.applied.map(|(f, _)| f).expect("seq 1 applied");
        assert!(
            matches!(verdict, crate::replay::Verdict::Equal { cuts: n, last, .. }
                if n == cuts && cuts >= 3 && last.0 > void_at.0 + 60),
            "A signed nothing well above the void at {void_at:?}: {verdict:?}"
        );
    }

    /// The void case's control: A's kept log with seq 2 put back, as a final log that kept the void entry would be,
    /// replays to another root at the first signature frame above it (M2 F6: a void is decided at link, at its own
    /// frame, which the `Voided` event names).
    #[test]
    fn a_replay_of_a_log_that_kept_a_void_entry_differs() {
        use pe_seams::agree::VoidReason;
        let Ran { verdict, forged, .. } = replay_run(Case::VoidKept);
        println!("{} ({forged:?})", verdict.line());
        let [(1, VoidReason::BackStamped, decided)] = forged.voided[..] else {
            panic!("only seq 2 void, as back-stamped: {forged:?}");
        };
        assert!(
            matches!(verdict, crate::replay::Verdict::Differs { cut, .. } if cut.frame > decided.frame),
            "{verdict:?}"
        );
    }

    /// M1's demo step 9 after step 8 (@coordinator-opus): B leaves at frame 300, and once its `Leave` has
    /// settled B quits, and A goes on alone, in an epoch of A alone. A's replay then reaches every final cut's root, from
    /// frame 0 through the epoch change to A's cuts alone.
    #[test]
    fn the_replay_equals_the_live_run_after_a_member_leaves() {
        let Ran { verdict, cuts, settled, .. } = replay_run(Case::Leave);
        let settled = settled.expect("B's leave settled");
        println!("{} (B's leave settled by frame {settled})", verdict.line());
        assert!(
            matches!(verdict, crate::replay::Verdict::Equal { cuts: n, last, .. } if n == cuts && last.0 >= settled + 60),
            "{verdict:?}"
        );
    }

    /// M2 F2 (crate::desync) with F6's repair: the fault doubles a ball on member 1 at frame 121, and the pair desyncs
    /// at the next signature frame. Member 1 takes member 0's world, the pair compares in step again, and at the end
    /// neither status line names it: a repaired desync isn't left shown. (The display reads the pairs once a wall-clock
    /// second, so a hub run this short shows nothing meanwhile; desync.rs's own rows test what it shows.)
    #[test]
    fn a_repaired_desync_is_not_left_shown() {
        let fault = crate::fault::Fault::new(Frame(121));
        let (sides, _) = fault_run_with(&fault, None, FaultCase::default());
        for (i, s) in sides.iter().enumerate() {
            assert_eq!(s.episodes, 1, "member {i}: the fault desynced once and was repaired");
            assert!(s.stats.sig_signed >= 4, "member {i} signed {}", s.stats.sig_signed);
            assert_eq!(s.status_desync, None, "member {i}");
            let (a, b) = (s.me.min(sides[1 - i].me), s.me.max(sides[1 - i].me));
            let pair = s.pairs.iter().find(|p| (p.a, p.b) == (a, b)).map(|p| p.state);
            assert!(matches!(pair, Some(pe_seams::PairState::InStep { .. })), "member {i}: {:?}", s.pairs);
        }
    }

    thread_local! {
        /// Re-run jobs [`first_job_throttled`] wrapped on this thread: pe-app's unit rows step their jobs on the test's
        /// own thread ([`crate::world::with_reruns`]).
        static JOBS_WRAPPED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// A row's tick while work on its own thread is open (a re-run job, a history fetch whose donor answers off its
    /// simulation thread): waits one frame period of real time, as the paced live loop does. An unpaced loop on a
    /// loaded machine starves those threads and outruns them in scripted time: a row then ends with that work still
    /// open, or reads states the live loop never would (a 5 s ask timed out, a member's late entries not yet re-run so
    /// its pairs never read in step; seen on GitHub's Windows runner and on one or two pinned cores).
    fn pace_while_open() {
        std::thread::sleep(Duration::from_secs(1) / RATE.hz());
    }

    /// The first re-run job a replica starts on this thread steps at most one frame a call, one call a tick: never
    /// faster than real time, so it can't catch up. Later jobs (a catch-up's) step as usual.
    fn first_job_throttled(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
        let on = JOBS_WRAPPED.with(|n| {
            n.set(n.get() + 1);
            n.get() == 1
        });
        Box::new(Throttled { job, on })
    }

    /// A re-run job stepped at most one frame a call while `on` ([`first_job_throttled`]); otherwise the job itself.
    struct Throttled {
        job: Box<dyn pe_replica::rerun::Job>,
        on: bool,
    }

    impl pe_replica::rerun::Job for Throttled {
        fn feed(
            &mut self,
            frame: Frame,
            set: Vec<pe_seams::SignedEntry>,
            present: Frame,
        ) -> Result<pe_replica::rerun::Fed, pe_replica::offloop::OffLoopError> {
            self.job.feed(frame, set, present)
        }
        fn set_present(&mut self, present: Frame) {
            self.job.set_present(present);
        }
        fn set_hold(&mut self, hold: Option<Frame>) {
            self.job.set_hold(hold);
        }
        fn want(&mut self, cut: CutRef, set: pe_replica::vector::Vector) {
            self.job.want(cut, set);
        }
        fn take_roots(&mut self) -> Vec<(CutRef, pe_seams::Hash)> {
            self.job.take_roots()
        }
        fn step(&mut self, budget: u64) -> Result<pe_replica::rerun::Report, pe_replica::offloop::OffLoopError> {
            self.job.step(if self.on { budget.min(1) } else { budget })
        }
        fn frame(&self) -> Frame {
            self.job.frame()
        }
        fn vector(&self) -> pe_replica::vector::Vector {
            self.job.vector()
        }
        fn root(&self) -> Option<(Frame, pe_seams::Hash)> {
            self.job.root()
        }
        fn counts(&self) -> (u64, u64, u64) {
            self.job.counts()
        }
        fn take_missed(&mut self) -> Option<Frame> {
            self.job.take_missed()
        }
        fn take_dry(&mut self) -> Option<pe_replica::l4dry::DryReport> {
            self.job.take_dry()
        }
        fn take_masked(&mut self) -> Option<pe_replica::rerun::MaskReport> {
            self.job.take_masked()
        }
        fn cost(&self) -> pe_replica::rerun::JobCost {
            self.job.cost()
        }
        fn set_swap_within(&mut self, within: Option<u64>) {
            self.job.set_swap_within(within);
        }
        fn set_swap_floor(&mut self, floor: Frame) {
            self.job.set_swap_floor(floor);
        }
        fn take_swap(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
            self.job.take_swap()
        }
        fn rewind_feed(&mut self, k: Frame) -> bool {
            self.job.rewind_feed(k)
        }
        fn parked_swap(&self) -> Option<Frame> {
            self.job.parked_swap()
        }
        fn take_swap_at_or_below(&mut self, max: Frame) -> Option<Box<dyn std::any::Any + Send>> {
            self.job.take_swap_at_or_below(max)
        }
        fn pin(&mut self, pin: Option<Frame>) {
            self.job.pin(pin);
        }
    }

    /// (M2 S1; the user's slow-player rulings: the world never freezes, catch-up is always automatic) A member whose
    /// late-entry re-run can't beat real time catches up through a newer signed image. Member 0's link to member 1 goes
    /// dark for 3 s while member 0's hand moves, so member 1 gets those entries late, below its floor: a re-run job.
    /// Member 1's first job steps no faster than real time ([`first_job_throttled`]), so it stalls (P5), and before S1
    /// it chased the present for good. Member 1 takes member 0's signed image above its copy as the job's base
    /// (`Sim::catch_up`), and that job swaps in: the run ends with no job open, one catch-up, and the pair in step.
    /// Red without the trigger: the throttled job is still open at the end.
    #[test]
    fn a_re_run_slower_than_real_time_catches_up_through_a_newer_signed_image() {
        let run = catch_up_run(false);
        let (st, r) = (run.sims[1].stats(), run.sims[1].replica.rerun_status());
        assert_eq!((st.catchups, st.catchups_failed), (1, 0), "one catch-up, not failed");
        assert!(r.history_swaps >= 1, "the catch-up's job swapped in: {r:?}");
    }

    /// (M2 S1) A catch-up no member serves changes nothing: the first one here fails as every holder refusing would
    /// (`Sim::fail_join`), and member 1 neither gives up a hole nor reads out of sync (the no-keeper desync is for
    /// history it lacks, and it lacks none). Its job keeps chasing, and the next catch-up, after the back-off, swaps
    /// in. Red before the fix: the failed take went down the no-keeper path, so member 1 gave its pairs up from the
    /// copy's frame and they read out of sync until the next catch-up's swap.
    #[test]
    fn a_catch_up_nobody_serves_changes_nothing_and_the_next_one_swaps_in() {
        let run = catch_up_run(true);
        let st = run.sims[1].stats();
        assert_eq!((st.catchups, st.catchups_failed), (2, 1), "one failed, the next in");
    }

    /// A [`catch_up_run`]'s members at its end.
    struct CatchUpRun {
        sims: Vec<Sim>,
    }

    /// Two members as [`two_sims_sign_in_step_and_a_bad_root_shows_desynced_on_both`] with member 1's first re-run job
    /// held to real time ([`first_job_throttled`]). Member 0's link to member 1 goes dark for 3 s while member 0's hand
    /// moves, so member 1 gets those entries late, below its floor: a job, which stalls. With `fail_first`, its first
    /// catch-up fails as if no holder served it. Checks what both rows share: the job stalled, no re-run is open at the
    /// end, no world was taken for pe-diverge, and the pair ends in step.
    fn catch_up_run(fail_first: bool) -> CatchUpRun {
        use pe_agree::Node;
        use pe_seams::PairState;
        use pe_seams::test_util::TestKeys;
        const FRAMES: u64 = 1_500;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(14, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let dark = (clock.host_time_of(Frame(120)).0, clock.host_time_of(Frame(300)).0);
        hub.dark.lock().expect("the dark windows").insert((keys.key(0), keys.key(1)), dark);
        // Member 0's messages reach member 1 a quarter second late, so member 1's settled frame trails its live one by
        // more than a cut-grid step: an image bounded by the live frame alone could land above it (@engine-architect's
        // condition on the cap's red).
        hub.delay.lock().expect("the delays").insert((keys.key(0), keys.key(1)), 250_000_000);
        let puppet = Puppet::default();
        let at = [[-0.5, 1.0, -0.4], [0.5, 1.1, -0.3]];
        let mut sims = Vec::new();
        for (i, feed) in at.iter().enumerate() {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let replica = crate::world::ball_pit_replica_with(world, &members, me, RATE, clock.clone(), runner(), None)
                .expect("a replica");
            let replica = if i == 1 { replica.with_job_wrapper(first_job_throttled) } else { replica };
            let hands: Arc<dyn pe_seams::HandFeed> = if i == 0 {
                puppet.set_hand(0, [feed[0] - 0.2, feed[1], feed[2]], false);
                puppet.set_hand(1, [feed[0] + 0.2, feed[1], feed[2]], false);
                Arc::new(puppet.clone())
            } else {
                Arc::new(StillHands(*feed))
            };
            let budget = Budget::new(RATE);
            let sim = Sim::new(Box::new(node), Box::new(replica), clock.clone(), Arc::new(FrameSlot::new()), budget)
                .with_local(me, keys.nonce(i, 0), hands)
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_image_verifier(Arc::new(keys.clone()))
                .with_diverge(pe_diverge::Config::default(), None)
                .expect("pe-diverge");
            sims.push(sim);
        }
        let key = (members[0].min(members[1]), members[0].max(members[1]));
        let pair_of = |s: &Sim| (s.agree.pair_states().into_iter()).find(|p| (p.a, p.b) == key).map(|p| p.state);
        let (mut stalled, mut caught_up, mut desynced) = (None, None, None);
        // Each catch-up's settled frame as it started (it only rises, so the take's own bound was at or below it), and
        // each image job's base with the settled frame of the catch-up it came from.
        let (mut settled_at_take, mut bases) = (None, Vec::<(Frame, Option<Frame>)>::new());
        // The most the live frame led the settled one at a catch-up's start.
        let mut widest = 0;
        for f in 1.. {
            // Past FRAMES, on until member 1's re-run job and history job have ended (at most 30 s more, paced:
            // [`pace_while_open`]).
            if f > FRAMES {
                let r = sims[1].replica.rerun_status();
                if f > FRAMES + 30 * u64::from(RATE.hz()) || (r.job.is_none() && r.history.is_none()) {
                    break;
                }
                pace_while_open();
            }
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            let catchups = sims[1].stats().catchups;
            if (130..290).contains(&f) {
                let x = at[0][0] - 0.2 + 0.002 * (f - 130) as f32;
                puppet.set_hand(0, [x, at[0][1], at[0][2]], false);
            }
            for s in &mut sims {
                s.tick(now).expect("ticked");
            }
            if fail_first && sims[1].stats().catchups == 1 && sims[1].image_join.is_some() {
                sims[1].fail_join("no member served it (the row's stand-in)".to_string(), now);
            }
            if desynced.is_none() && matches!(pair_of(&sims[1]), Some(PairState::Desynced { .. })) {
                desynced = Some(f);
            }
            if sims[1].stats().catchups > catchups {
                settled_at_take = sims[1].settled_frame();
                let live = sims[1].replica.frame().0;
                widest = widest.max(live.saturating_sub(settled_at_take.map_or(live, |h| h.0)));
            }
            let r = sims[1].replica.rerun_status();
            if let Some(h) = r.history.filter(|h| bases.last().is_none_or(|(b, _)| *b != h.base)) {
                bases.push((h.base, settled_at_take));
            }
            if stalled.is_none() && r.job.is_some_and(|j| j.stalled) {
                stalled = Some((f, r.job));
            }
            if caught_up.is_none() && sims[1].stats().catchups > 0 && r.job.is_none() && r.history.is_none() {
                caught_up = Some(f);
            }
        }
        let st = sims[1].stats();
        let r = sims[1].replica.rerun_status();
        println!("member 1: stalled {stalled:?}, caught up at {caught_up:?}; {r:?}");
        println!("member 1: image bases, with the settled frame at their catch-up: {bases:?}; widest lead {widest}");
        println!(
            "member 1: catch-ups {} (failed {}), takes {}, history fetches {}, frame {:?}",
            st.catchups,
            st.catchups_failed,
            st.takes,
            st.history_fetches,
            sims[1].replica.frame()
        );
        assert!(stalled.is_some(), "member 1's throttled re-run never stalled: {r:?}");
        assert!(r.job.is_none() && r.history.is_none(), "a re-run is still open at the end: {r:?}");
        assert_eq!(st.takes, 0, "no world taken for pe-diverge");
        assert_eq!(desynced, None, "member 1's pair never read out of sync (nothing differs)");
        // (@engine-architect's Medium) Each image at or below the settled frame: no entry stamped below it can come
        // after it.
        assert!(!bases.is_empty(), "an image job ran");
        let grid = sims[1].cut_every;
        assert!(
            widest >= grid,
            "the live frame led the settled one by {widest} frames at most, under a grid step {grid}"
        );
        for (base, h) in &bases {
            assert!(h.is_some_and(|h| *base <= h), "image at {base:?} above the settled frame {h:?}");
        }
        for (i, s) in sims.iter().enumerate() {
            let pair = pair_of(s);
            assert!(matches!(pair, Some(PairState::InStep { .. })), "member {i}: in step at the end: {pair:?}");
        }
        CatchUpRun { sims }
    }

    /// M2 F6's signing row (@engine-architect; the vote's replacement, frame signatures, as main signs today: pe-replica's
    /// Driver step 5). Two members on the Hub stand-in, still hands, no fault: each signs its state at every signature
    /// frame once settled, and compares the other's signature there. Member 1 signs a root with one bit flipped at the
    /// second signature frame, its state untouched (`Damaged::bad_root`). So both machines compare their pair as in step
    /// at the first signature frame, both as desynced since the second, and as in step again at a later one, where
    /// member 1 signs its right root. Red: the Driver signs nothing (the pair stays `Unknown`).
    #[test]
    fn two_sims_sign_in_step_and_a_bad_root_shows_desynced_on_both() {
        use pe_agree::Node;
        use pe_seams::PairState;
        use pe_seams::test_util::TestKeys;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(12, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let mut sims = Vec::new();
        let mut interval = 0;
        for (i, feed) in [[-0.5, 1.0, -0.4], [0.5, 1.1, -0.3]].iter().enumerate() {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let replica = crate::world::ball_pit_replica_with(world, &members, me, RATE, clock.clone(), runner(), None)
                .expect("a replica");
            // The replica's own interval: pe-app's replica config takes `sig_every` and the cut spacing from these.
            let settings = crate::genesis::settings();
            interval = pe_seams::sig_interval(settings.sig_every, settings.cut_every(RATE.hz()));
            let bad = (i == 1).then_some(Frame(2 * interval));
            let replica = Box::new(Damaged { bad_root: bad, ..counted(replica) });
            let sim = Sim::new(Box::new(node), replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), Arc::new(StillHands(*feed)))
                .with_transport(Box::new(Port::new(me, hub.clone())), None);
            sims.push(sim);
        }
        let (first, bad) = (Frame(interval), Frame(2 * interval));
        let key = (members[0].min(members[1]), members[0].max(members[1]));
        // Every state each machine's pair passed through, in order (consecutive repeats dropped).
        let mut seen: Vec<Vec<PairState>> = vec![Vec::new(); 2];
        for f in 1..=(5 * interval + interval / 2) {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            for (s, states) in sims.iter_mut().zip(&mut seen) {
                s.tick(now).expect("ticked");
                let state = (s.agree.pair_states().into_iter())
                    .find(|p| (p.a, p.b) == key)
                    .map_or(PairState::Unknown, |p| p.state);
                if states.last() != Some(&state) {
                    states.push(state);
                }
            }
        }
        for (i, (s, states)) in sims.iter().zip(&seen).enumerate() {
            println!("member {i}: signed {}, pair states {states:?}", s.stats().sig_signed);
            assert!(states.contains(&PairState::InStep { at: first }), "member {i} in step at {first:?}: {states:?}");
            let desynced = states.iter().position(|p| matches!(p, PairState::Desynced { since, .. } if *since == bad));
            assert!(desynced.is_some(), "member {i} desynced since {bad:?}: {states:?}");
            let again =
                states.iter().skip(desynced.unwrap_or(0)).any(|p| matches!(p, PairState::InStep { at } if *at > bad));
            assert!(again, "member {i} in step again past {bad:?}: {states:?}");
        }
    }

    /// (@design-reviewer's M1, @coordinator-opus' ruling) A donor's hold that waited (`Pending`) and then came back
    /// not yet (its bound below the ask's `at_least`) answers the joiner `NotYet`, so it asks again: never `NotHeld`,
    /// which drops the donor for good (at n = 2 the join would fail). The replica half (`hold_done` keeping `NotYet`)
    /// is pe-replica's row `a_waiting_ask_whose_bound_falls_below_at_least_answers_not_yet`; this is the driver's.
    #[test]
    fn a_donor_s_waited_hold_that_comes_back_not_yet_answers_not_yet() {
        use pe_agree::Node;
        use pe_seams::test_util::TestKeys;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(13, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let mut sims = Vec::new();
        for (i, feed) in [[-0.5, 1.0, -0.4], [0.5, 1.1, -0.3]].iter().enumerate() {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let replica = crate::world::ball_pit_replica_with(world, &members, me, RATE, clock.clone(), runner(), None)
                .expect("a replica");
            let script = (i == 0).then_some(pe_seams::HoldAt::NotYet { retry_after_frames: 30 });
            let replica = Box::new(Damaged { hold_script: script, ..counted(replica) });
            let sim = Sim::new(Box::new(node), replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), Arc::new(StillHands(*feed)))
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_diverge(pe_diverge::Config::default(), None)
                .expect("pe-diverge");
            sims.push(sim);
        }
        let (a, b) = (keys.key(0), keys.key(1));
        let mut f = 0;
        let tick = |sims: &mut Vec<Sim>, which: &[usize], f: &mut u64| {
            *f += 1;
            let now = clock.host_time_of(Frame(*f));
            hub.now.store(now.0, Ordering::SeqCst);
            for &i in which {
                sims[i].tick(now).expect("ticked");
            }
        };
        for _ in 0..120 {
            tick(&mut sims, &[0, 1], &mut f);
        }
        // B asks A for its image at or below 118, at least 110 (a join's `Admit`), then sends it. pe-diverge passes it
        // (the bounds are in order); A's replica waits on it, then finds its grid bound still below 110.
        let now = clock.host_time_of(Frame(f));
        sims[1].diverge.as_mut().expect("B's pe-diverge").d.ask_image(a, line, Frame(118), Some(Frame(110)), now);
        tick(&mut sims, &[0, 1], &mut f);
        // From here only A ticks: its answer stays in B's box, where the row reads it.
        let asks = sims[0].stats().image_asks;
        for _ in 0..30 {
            tick(&mut sims, &[0], &mut f);
        }
        assert!(sims[0].stats().image_asks > asks, "A took B's ask");
        let mut b_box = Port::new(b, hub.clone());
        let mut refusals = Vec::new();
        while let Some(r) = b_box.poll() {
            if let Ok(pe_diverge::msg::Msg::ImageRefused { why, .. }) = pe_diverge::msg::Msg::decode(&r.bytes) {
                refusals.push(why);
            }
        }
        assert!(
            matches!(refusals.as_slice(), [pe_diverge::ImageRefusal::NotYet { .. }]),
            "A's answer after its hold waited and came back not yet: {refusals:?}"
        );
    }

    /// M2 F2 end to end (@fable-reviewer's r1, the end-to-end row): three members, and member 2 runs the fault with no
    /// pe-diverge, so its split stays open and its state stays different. Members 0 and 1 keep cuts final by quorum.
    /// From the first signature frame after the fault, every machine compares member 2's signatures with the others'
    /// and finds the roots differ: members 0 and 1 are told member 2 is out of sync, member 2 that it is out of sync
    /// with both, and the pair 0-1 stays in step. The watch reads once a wall-clock second, so the run ends with one
    /// more reading on each machine.
    #[test]
    fn a_member_left_diverged_is_shown_out_of_sync_on_every_machine() {
        use pe_agree::Node;
        use pe_seams::test_util::TestKeys;
        const FRAMES: u64 = 600;
        let fault = crate::fault::Fault::new(Frame(121));
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(11, 3);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let at = [[-0.5, 1.0, -0.4], [0.5, 1.1, -0.3], [0.0, 1.0, 0.4]];
        let mut sims = Vec::new();
        for (i, feed) in at.iter().enumerate() {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let mine = (i == 2).then(|| fault.clone());
            let replica =
                crate::world::ball_pit_replica_with(world, &members, me, RATE, clock.clone(), runner(), mine.clone())
                    .expect("a replica");
            let slot = Arc::new(FrameSlot::new());
            let mut sim = Sim::new(Box::new(node), Box::new(replica), clock.clone(), slot, Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), Arc::new(StillHands(*feed)))
                .with_transport(Box::new(Port::new(me, hub.clone())), None);
            if let Some(f) = mine {
                sim = sim.with_fault(f);
            }
            sims.push((sim, Vec::<String>::new()));
        }
        for f in 1..=FRAMES {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            for (s, notices) in &mut sims {
                s.tick(now).expect("ticked");
                notices.extend(s.take_notices());
            }
        }
        for (s, notices) in &mut sims {
            s.desync_due = None;
            s.watch_desync(Frame(FRAMES), clock.host_time_of(Frame(FRAMES)));
            notices.extend(s.take_notices());
        }
        let bad = keys.key(2);
        let key = |x: MemberKey, y: MemberKey| (x.min(y), x.max(y));
        let state = |s: &Sim, k: (MemberKey, MemberKey)| s.agree.pair_states().into_iter().find(|p| (p.a, p.b) == k);
        for (i, (s, notices)) in sims.iter().enumerate() {
            let sync: Vec<String> = notices.iter().filter(|n| n.contains("sync")).cloned().collect();
            println!(
                "member {i}: notices {sync:?}; status {:?}; pairs {:?}; signed {}",
                s.status_desync,
                s.agree.pair_states(),
                s.stats().sig_signed
            );
        }
        for (i, (s, notices)) in sims.iter().enumerate() {
            let me = keys.key(i);
            let told: Vec<String> =
                (notices.iter()).filter(|n| n.to_lowercase().contains("out of sync")).cloned().collect();
            if i == 2 {
                assert!(told.iter().any(|n| n.starts_with("Out of sync with ")), "member 2: {told:?}");
                let pairs = [key(bad, keys.key(0)), key(bad, keys.key(1))];
                for k in pairs {
                    let st = state(s, k).map(|p| p.state);
                    assert!(matches!(st, Some(pe_seams::PairState::Desynced { .. })), "member 2, pair {k:?}: {st:?}");
                }
            } else {
                let name = crate::leave::player(bad);
                assert!(told.iter().any(|n| n.to_lowercase().contains(&name)), "member {i}: {told:?}");
                let st = state(s, key(me, bad)).map(|p| p.state);
                assert!(matches!(st, Some(pe_seams::PairState::Desynced { .. })), "member {i}: {st:?}");
                let healthy = state(s, key(keys.key(0), keys.key(1))).map(|p| p.state);
                assert!(
                    matches!(healthy, Some(pe_seams::PairState::InStep { .. })),
                    "member {i}, pair 0-1: {healthy:?}"
                );
            }
            assert!(s.status_desync.as_deref().is_some_and(|l| l.to_lowercase().contains("out of sync")), "member {i}");
        }
    }

    /// @item:primordial-engine/at-n-2-a-root-split-s-first-rung-2-repair-fails-t's acceptance (@coordinator-opus), on
    /// frame signatures: over a link 50 ms late each way, member 1's take of member 0's world outlasts several
    /// signature periods. It still ends in step, in one episode on each member.
    #[test]
    fn a_fault_over_a_slow_link_heals_in_one_episode() {
        let fault = crate::fault::Fault::new(Frame(121));
        let (sides, frames) = fault_run_over(&fault, None, 50_000_000);
        for (i, s) in sides.iter().enumerate() {
            assert_eq!(s.episodes, 1, "member {i}: one desync episode: {s:?}");
        }
        a_fault_was_found_and_rung_2_restored_the_ball(&sides, &fault, frames);
    }

    /// @item:primordial-engine/m1-redo-f1-a-s-replay-didn-t-reproduce-its-live-r (the M1 redo's step 7, 2026-11-20): at
    /// n = 2 the donor's physics image reaches member 1 400 ms after the rest of the repair lane, as a large image from
    /// a busy reference did in the redo. Member 1's take still cures the desync in one episode.
    ///
    /// Before F1's fix the split never ended [V, red on 74314c81]. Member 1 gave up on the image after `t_peer`
    /// (250 ms) and asked again, and member 0 answered every new ask within `t_join_peer` (5 s) of a served image
    /// `NotHeld`, as flooding, which fails the rung on its only source. In this run [I, from its counters and the
    /// ball drawn at its own size again] the late image from the first ask reached the second one and was imported,
    /// and the `NotHeld` that followed still failed the rung. Member 1 held the reference's state but never voted
    /// it, so the cut stayed split.
    #[test]
    fn a_physics_image_slower_than_t_peer_still_heals_the_desync() {
        let fault = crate::fault::Fault::new(Frame(121));
        let case = FaultCase { image_late_ns: 400_000_000, ..FaultCase::default() };
        let (sides, frames) = fault_run_with(&fault, None, case);
        one_desync_healed_by_member_1_s_take(&sides);
        a_fault_was_found_and_rung_2_restored_the_ball(&sides, &fault, frames);
    }

    /// (M2 S1, @engine-architect on S1's open question) A world taken for pe-diverge that no member serves misses no
    /// history: `Sim::fail_join` tells pe-diverge its take failed and sets no desync reason (never the history fetch's
    /// no-keeper "couldn't fetch the history this machine lacks", nor its hole given up). The fault run's member 1 has
    /// its first take fail as if every holder refused. Red before: the take went down the no-keeper path.
    #[test]
    fn a_world_taken_that_nobody_serves_is_a_failed_take_not_missing_history() {
        let fault = crate::fault::Fault::new(Frame(121));
        let (sides, _) = fault_run_with(&fault, None, FaultCase { fail_first_take: true, ..FaultCase::default() });
        let b = &sides[1];
        assert_eq!(b.failed_take, Some(None), "the first take failed, and no desync reason was set");
        assert_eq!(b.stats.takes_failed, 1, "one failed take: {:?}", b.diverge);
        assert!(b.diverge.takes_failed >= 1, "pe-diverge heard it failed: {:?}", b.diverge);
        let keeper = crate::join::NO_HISTORY_KEEPER;
        assert!(!b.notices.iter().any(|n| n.contains(keeper)), "no missing-history notice: {:?}", b.notices);
    }

    /// The same with member 0's hand holding a ball through the desync and the repair, lifting it as it goes: the
    /// redo's A held objects in its hands, which the dry runs never did. The ball is the highest, so it is also the one
    /// the fault doubles on member 1. Member 1's take cures it, and both members agree that hand still holds the ball.
    /// Before F1's fix it failed as the redo did [V, red on 74314c81]: 40 rung failures, 38 of them member 0's
    /// `NotHeld`.
    #[test]
    fn a_desync_with_a_held_ball_heals_to_the_donor_s_world() {
        let fault = crate::fault::Fault::new(Frame(121));
        let case = FaultCase { image_late_ns: 400_000_000, hold: true, ..FaultCase::default() };
        let (sides, frames) = fault_run_with(&fault, None, case);
        one_desync_healed_by_member_1_s_take(&sides);
        a_fault_was_found_and_rung_2_restored_the_ball(&sides, &fault, frames);
        let held = (sides[0].held, sides[1].held);
        assert!(held.0.is_some_and(|(m, _)| m == sides[0].me) && held.0 == held.1, "held: {held:?}");
        assert_eq!(
            sides[0].stats.hands[0].grabs_applied, 1,
            "member 0's left hand took it: {:?}",
            sides[0].stats.hands
        );
    }

    /// (M2 F6) Both members saw one desync episode, from the same signature frame, and member 1 healed it by taking
    /// member 0's world once; member 0 took none.
    fn one_desync_healed_by_member_1_s_take(sides: &[FaultSide]) {
        let (a, b) = (&sides[0], &sides[1]);
        for (i, s) in sides.iter().enumerate() {
            let d = &s.diverge;
            println!(
                "member {i}: rung_failures {} source_faults {} stale_replies {} serve_refused {} repair_bytes {} \
                 takes {}",
                d.rung_failures, d.source_faults, d.stale_replies, d.serve_refused, d.repair_bytes, d.takes
            );
        }
        for (i, s) in sides.iter().enumerate() {
            assert_eq!(s.episodes, 1, "member {i}: one desync episode: {s:?}");
        }
        assert!(a.desync_at.is_some() && a.desync_at == b.desync_at, "one desync: {:?} {:?}", a.desync_at, b.desync_at);
        assert_eq!((a.diverge.takes, b.diverge.takes), (0, 1), "member 1 took member 0's world once");
    }

    /// What both fault tests assert of a run.
    fn a_fault_was_found_and_rung_2_restored_the_ball(sides: &[FaultSide], fault: &crate::fault::Fault, frames: u64) {
        let ball = fault.ball().expect("the fault fired");
        let (a, b) = (&sides[0], &sides[1]);
        let original = pe_world::preset::BALL_R as f32;
        assert!((b.radius_max - 2.0 * original).abs() < 1e-6, "member 1 drew ball {ball:?} doubled: {b:?}");
        assert!((a.radius_max - original).abs() < 1e-6, "member 0 never drew it changed: {a:?}");
        assert_eq!((a.radius_last, b.radius_last), (Some(original), Some(original)), "restored on member 1");
        for (i, s) in sides.iter().enumerate() {
            assert!(s.stats.desync_episodes >= 1, "member {i}: a desync");
            assert_eq!(s.stats.desync_episodes, s.stats.desync_episodes_ended, "member {i}: every episode ended");
            assert_eq!(s.health, Health::Agreed, "member {i}: agreed again");
            assert!(s.final_frame.is_some_and(|f| f.0 + 300 >= frames), "member {i}: final {:?}", s.final_frame);
            assert_eq!(s.stats.repair_refused, 0, "member {i}");
            assert_eq!(s.stats.self_tests_failed, 0, "member {i}: the real self-test passed");
        }
        assert!(
            b.cured[1] >= 1 && a.cured[1] == 0,
            "member 1 cured by rung 2 (a world taken), member 0 not repaired: {:?} {:?}",
            a.cured,
            b.cured
        );
        assert!(a.stats.self_tests >= 1 && a.stats.self_tests_injected == 0, "member 0's self-test: {:?}", a.stats);
        assert!(b.stats.self_tests_injected >= 1, "member 1's self-test failed by injection");
        let said = |s: &FaultSide, what: &str| s.notices.iter().any(|n| n.contains(what));
        let (fired, failed) =
            (format!("FAULT INJECTED ({})", fault.source()), format!("BY INJECTION ({}", fault.source()));
        assert!(said(b, &fired) && said(b, &failed), "{fired} and {failed}: {b:?}");
        assert!(!said(a, "INJECT"), "member 0 says nothing of it: {:?}", a.notices);
        assert!(!a.bundles.is_empty() && a.bundles.iter().all(|(_, build)| !build.contains("INJECTION")), "{a:?}");
        assert!(b.bundles.iter().any(|(rung, _)| *rung == 2), "member 1's rung-2 bundle: {:?}", b.bundles);
        let bundled = format!("BY INJECTION: {} changed ball", fault.source());
        assert!(b.bundles.iter().all(|(_, build)| build.contains(&bundled)), "{bundled}: {b:?}");
        // Step 1's recheck, or a root's re-step, stepped the fault's frame again with the fault.
        assert!(fault.steps() >= 2, "the fault's frame was stepped again with the fault: {}", fault.steps());
    }

    /// What one member of [`cliff_dark_run`] shows at the end (the cliff's copy of @world-chunks' P2-1 helper, with a
    /// stagger and the frame agreement reported final).
    #[derive(Debug)]
    struct CliffSeen {
        /// (M2 F6) Every pair it compares by frame signatures reads in step at the end.
        in_step: bool,
        /// Its published final frame.
        final_frame: u64,
        diverged: u64,
        damaged: u64,
        /// pe-diverge's cures by a world taken (rung 2): images imported that cured a desync.
        cured_by_take: u64,
        rung_failures: u64,
        voids: usize,
        /// The highest cut agreement reported final to it (`CutFinal`), whatever the replica published.
        agreed_frame: u64,
        /// pe-diverge's episodes left standing.
        stuck: u64,
        /// Its replica's re-run readings at the end (S2 v1.23 included).
        rerun: pe_seams::RerunStatus,
        /// Roll-backs to a key above `reached` ([`SeenCounts`]).
        rollbacks_above_reached: u64,
        /// Its agreement's pending entries at the end of each whole second (index 0 is second 1).
        pending: Vec<usize>,
        /// Its agreement's reads below `kept_from` with nothing to give (`AgreeStats::spill_misses`), and how often
        /// the player was told a late action reached further back than this machine keeps ([`SPILL_NOTICE`]).
        spill_misses: u64,
        spill_told: usize,
        /// How often the player was told this machine can't confirm the game ([`LOST_NOTICE`]).
        lost_told: usize,
        /// The longest wall time of one of its ticks from the return to the end: a hitch while the backlog re-runs
        /// (the user refused one after a long silence).
        tick_max_after: Duration,
        /// How many times agreement told it it can't catch up (`CannotCatchUp`).
        told: usize,
        /// (S1, @engine-architect's truth check) Its root at the signature frame 10 s before the run's end: equal to a
        /// reference run's, every entry made is in its world. `None` if it couldn't be had.
        check_root: Option<pe_seams::Hash>,
        /// (S1 finding 3) Its own catch-ups: images taken because a re-run stalled or was lost, and those that failed.
        catchups: u64,
        catchups_failed: u64,
        /// (S1 finding 3) Whether its replica's re-run was ever lost during the run (`RerunStatus::lost_since`).
        ever_lost: bool,
        /// (S1 finding 3) Every notice it was told, in order.
        notices: Vec<String>,
        /// (S1 finding 3) Whether the catch-up's status line ([`LOST_STATUS`]) is still up at the end.
        lost_shown: bool,
    }

    /// What a [`cliff_dark_run`] saw over the run, besides each member's end.
    #[derive(Debug)]
    struct CliffRun {
        members: Vec<CliffSeen>,
        /// The longest stretch, in frames, over which member 0's agreed final frame didn't move, and where it began
        /// (the tick's frame): an on-time member's stand-still while another's backlog is re-run.
        still: (u64, u64),
        /// The frame from which member 0's agreed final frame trails the present by at most [`NORMAL_TRAIL`] to the end
        /// of the run, counted from the return (the dark member's first link back); `None` if it still trails more at
        /// the end. Unlike [`CliffRun::still`], it moves the right way when a fix ends the wait sooner with a longer
        /// single stand-still in it (@fable-reviewer on B2).
        back: Option<u64>,
        /// The frames after the return in which member 0's agreed final frame trailed the present by more than
        /// [`NORMAL_TRAIL`]: the confirmations' whole wait, however many stand-stills it is made of.
        trailing: u64,
        /// The return's frame: the end of the dark window, when member 2's link to member 0 comes back.
        returned: u64,
        /// Member 0's longest trail behind the present from 1 s until the dark window, in frames: what's normal here.
        calm_trail: u64,
        /// For each member, the frames after the return until its own published final frame trailed the present by
        /// at most [`NORMAL_TRAIL`] to the end (0 if it never trailed more; `None` if it still did at the end): the
        /// returner's own confirmations' wait (C's root at a cut far above its floor).
        own_back: Vec<Option<u64>>,
        /// (M2 F6) Over the dark window from 2 s in, summed over the members never dark: the frames in which pe-agree
        /// named the dark member as the one holding `h` ([`pe_seams::EntrySource::horizon_holder`]), and the frames
        /// looked at. A silent member holds `h` until it's removed (@engine-architect's F6 rule (a)).
        held: (u64, u64),
        /// (M2 F6) The furthest, in frames, any member never dark let its live frame trail the present while the dark
        /// member was silent, and the frame it did so at: the world keeps being predicted while `h` stands still.
        live_trail: (u64, u64),
    }

    /// The trail behind the present, in frames, within which the cliff rows count member 0's confirmations as back to
    /// normal after the return: 1 s, against a calm trail of a few cuts here ([`CliffRun::calm_trail`]).
    const NORMAL_TRAIL: u64 = 60;

    /// Three members of the ball pit on scripted time, 25 ms apart each way: member 2 is dark both ways over
    /// [`dark.0`, `dark.1`) seconds while it keeps sweeping its hands, with pe-agree's `keep_s` set to `keep_s` and,
    /// given `body_bytes`, every member keeping only that many bytes of committed blocks for others' catch-ups, each
    /// member's step cost fixed at `cost` if given ([`Budget::with_fixed_cost`]; measured otherwise). What each member
    /// shows after `frames` frames, and member 0's longest stand-still.
    fn cliff_dark_run(
        keep_s: f64,
        body_bytes: Option<usize>,
        dark: (f64, f64),
        stagger_s: f64,
        frames: u64,
        cost: Option<Duration>,
    ) -> CliffRun {
        let a = Absence {
            n: 3,
            keep_s,
            dark,
            stagger_s,
            frames,
            cost,
            spill: vec![true; 3],
            body_bytes,
            link_ms: 25,
            in_only: false,
            refuse_catchups: false,
            into_dark_ms: None,
            again: None,
        };
        absence_run(&a)
    }

    /// An absence run's shape ([`absence_run`]).
    #[derive(Debug, Clone)]
    struct Absence {
        /// Members: 2 or 3. The last one goes dark.
        n: usize,
        keep_s: f64,
        dark: (f64, f64),
        /// At n = 3, the dark member's link to member 1 comes back this long after its link to member 0.
        stagger_s: f64,
        frames: u64,
        cost: Option<Duration>,
        /// Which nodes keep an entry log on disk (P2-8's spill, on SimFs), as the app does (`net::with_spill`), by
        /// member; a member past the end keeps none.
        spill: Vec<bool>,
        /// Given, every member keeps only that many bytes of committed blocks for others' catch-ups.
        body_bytes: Option<usize>,
        /// Every link's one-way delay, in ms (25 in the absence rows).
        link_ms: u64,
        /// (S1) Only the dark member's receives go dark: it can't hear the others, and they still hear it.
        in_only: bool,
        /// (S1 finding 3) Given, the links into the dark member take this many ms one way instead of `link_ms`: its
        /// entries from the others come late, as a laptop's did after a long outage.
        into_dark_ms: Option<u64>,
        /// (S1 finding 3) Every catch-up the dark member starts fails as if no member served it (`Sim::fail_join`);
        /// pe-diverge's takes are left alone.
        refuse_catchups: bool,
        /// (S1 finding 3) Given, the dark member goes dark a second time over this window, the same way.
        again: Option<(f64, f64)>,
    }

    /// [`cliff_dark_run`]'s run for any [`Absence`]: `n` members of the ball pit on scripted time, 25 ms apart each
    /// way, the last one dark both ways over `dark` while it keeps sweeping its hands.
    fn absence_run(a: &Absence) -> CliffRun {
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        let link_ns = a.link_ms as i64 * 1_000_000;
        let ns = |s: f64| (s * 1e9) as i64;
        let Absence {
            n,
            keep_s,
            dark,
            stagger_s,
            frames,
            cost,
            spill,
            body_bytes,
            in_only,
            refuse_catchups,
            into_dark_ms,
            again,
            ..
        } = a.clone();
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(13, n as u32);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let k: Vec<MemberKey> = (0..n).map(|i| keys.key(i)).collect();
        for a in 0..n {
            for b in (0..n).filter(|&b| b != a) {
                let ns = match into_dark_ms {
                    Some(ms) if b == n - 1 => ms as i64 * 1_000_000,
                    _ => link_ns,
                };
                hub.delay.lock().expect("the delays").insert((k[a], k[b]), ns);
                hub.in_order.lock().expect("the in-order links").insert((k[a], k[b]), 0);
            }
        }
        // The dark member's link to member 1 comes back `stagger_s` after its link to member 0 (at n = 3): links don't
        // return together.
        let d = n - 1;
        for a in 0..d {
            let w = (ns(dark.0), ns(dark.1 + if a == 1 { stagger_s } else { 0.0 }));
            let mut dark = hub.dark.lock().expect("the dark windows");
            dark.insert((k[a], k[d]), w);
            if !in_only {
                dark.insert((k[d], k[a]), w);
            }
        }
        let mut sims = Vec::new();
        let mut counts: Vec<Seen> = Vec::new();
        for i in 0..n {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let mut config = crate::genesis::world_node(line, members.clone(), genesis);
            config.keep_s = keep_s;
            if let Some(bytes) = body_bytes {
                config.body_bytes = bytes;
            }
            // v0.1.3: a silent machine is never dropped (the 30 s silence tally is off; coordinator, 2026-12-01). With
            // it on, member 2 is removed 30 s into a longer dark window, which isn't what these rows measure.
            config.silence_s = f64::INFINITY;
            let mut node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            if spill.get(i).copied().unwrap_or(false) {
                let log = pe_agree::spill::Spill::create(
                    pe_agree::store::SimFs::new(),
                    std::path::Path::new("spill"),
                    pe_agree::spill::DEFAULT_CAP_BYTES,
                )
                .expect("a spill");
                node = node.with_spill(Box::new(log));
            }
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let replica = counted(
                crate::world::ball_pit_replica(world, &members, me, RATE, clock.clone(), runner()).expect("a replica"),
            );
            counts.push(replica.seen.clone().expect("counted"));
            let replica: Box<dyn Replica> = Box::new(replica);
            let slot = Arc::new(FrameSlot::new());
            let log = Arc::new(std::sync::Mutex::new(Vec::new()));
            let budget = cost.map_or(Budget::new(RATE), |c| Budget::new(RATE).with_fixed_cost(c));
            let sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), budget)
                .with_local(me, keys.nonce(i, 0), Arc::new(SweepHands::until(HostTime(i64::MAX))))
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_event_log(log.clone())
                // The members sign with test keys: without it every image offered (a history fetch, a world taken)
                // fails its signature check.
                .with_image_verifier(Arc::new(keys.clone()))
                .with_diverge(pe_diverge::Config::default(), None)
                .expect("pe-diverge");
            sims.push((sim, slot, log));
        }
        let (mut still, mut agreed, mut since) = ((0, 0), None, 0);
        let returned = (dark.1 * 60.0).ceil() as u64;
        let (mut last_over, mut trailing, mut calm_trail) = (None, 0, 0);
        let mut pending: Vec<Vec<usize>> = vec![Vec::new(); n];
        let (mut spill_told, mut lost_told, mut tick_max_after) = (vec![0; n], vec![0; n], vec![Duration::ZERO; n]);
        let mut ever_lost = vec![false; n];
        let mut notices: Vec<Vec<String>> = vec![Vec::new(); n];
        // Each member's own published final frame: the last frame after the return at which it trailed more than
        // NORMAL_TRAIL (C's root wait: a returner's confirmations wait for its root at a cut far above its floor).
        let mut own_over: Vec<Option<u64>> = vec![None; n];
        // Each member's votes cast, and its own final frame's longest trail behind the present after the first 20 s
        // (the slow-link rows, @fable-reviewer's review 1).
        let (mut votes, mut own_trail) = (vec![0u64; n], vec![0u64; n]);
        let (mut held, mut live_trail) = ((0u64, 0u64), (0u64, 0u64));
        let held_from = ((dark.0 + 2.0) * 60.0).ceil() as u64;
        for f in 1..=frames {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            // The second dark window replaces the first once that one is over.
            if let Some(w) = again
                && f == (dark.1 * 60.0).ceil() as u64 + 1
            {
                let w = (ns(w.0), ns(w.1));
                let mut windows = hub.dark.lock().expect("the dark windows");
                for a in 0..n - 1 {
                    windows.insert((k[a], k[n - 1]), w);
                    if !in_only {
                        windows.insert((k[n - 1], k[a]), w);
                    }
                }
            }
            for (i, (sim, _, _)) in sims.iter_mut().enumerate() {
                let t = std::time::Instant::now();
                if let Some((_, r)) = sim.tick(now) {
                    votes[i] += r.votes.len() as u64;
                }
                if f >= returned {
                    tick_max_after[i] = tick_max_after[i].max(t.elapsed());
                }
                if refuse_catchups
                    && i == d
                    && sim.image_join.is_some()
                    && sim.history_check.as_ref().is_some_and(|c| c.catchup && c.take.is_some())
                {
                    sim.fail_join("no member served it (the row's stand-in)".to_string(), now);
                }
                let said = sim.take_notices();
                ever_lost[i] |= sim.replica.rerun_status().lost_since.is_some();
                notices[i].extend(said.iter().cloned());
                spill_told[i] += said.iter().filter(|l| *l == SPILL_NOTICE).count();
                lost_told[i] += said.iter().filter(|l| *l == LOST_NOTICE).count();
                let own = sim.replica.view().final_frame.map_or(0, |x| x.0);
                if f >= 20 * 60 {
                    own_trail[i] = own_trail[i].max(f.saturating_sub(own));
                }
                if f >= returned && f.saturating_sub(own) > NORMAL_TRAIL {
                    own_over[i] = Some(f);
                }
            }
            for (sim, _, _) in sims.iter().take(d) {
                let silent = f >= (dark.0 * 60.0) as u64 && f < (dark.1 * 60.0) as u64;
                let trail = f.saturating_sub(sim.replica.frame().0);
                if silent && trail > live_trail.0 {
                    live_trail = (trail, f);
                }
                if f >= held_from && f < (dark.1 * 60.0) as u64 {
                    held.1 += 1;
                    held.0 += u64::from(sim.agree.horizon_holder().is_some_and(|(h, _)| h == k[d]));
                }
            }
            // (M2 F6) Agreement's settled frame (no final cut any more).
            let a = sims[0].0.settled_frame();
            if a != agreed {
                (agreed, since) = (a, f);
            }
            if f - since > still.0 {
                still = (f - since, since);
            }
            let trail = f.saturating_sub(a.map_or(0, |a| a.0));
            if f >= 60 && (f as f64) < dark.0 * 60.0 {
                calm_trail = calm_trail.max(trail);
            }
            if f >= returned && trail > NORMAL_TRAIL {
                (last_over, trailing) = (Some(f), trailing + 1);
            }
            if f % 60 == 0 {
                for (i, (sim, _, _)) in sims.iter().enumerate() {
                    pending[i].push(sim.agree_stats().pending_entries);
                }
            }
        }
        for (i, (sim, _, _)) in sims.iter().enumerate() {
            let r = sim.replica.rerun_status();
            println!(
                "member {i}: own confirmations back within {NORMAL_TRAIL} frames {:?} frames after the return; roots                  worked across calls: {} slices, {} frames, longest slice {:?} ({} frames), longest walk {:?}, {}                  dropped ({} walking, {} frames of re-step lost), {} carried",
                own_over[i].map_or(Some(0), |f| (f + 1 < frames).then(|| f + 1 - returned)),
                r.root_slices,
                r.root_slice_frames,
                Duration::from_nanos(r.root_longest_slice_ns),
                r.root_longest_slice_frames,
                Duration::from_nanos(r.root_longest_walk_ns),
                r.root_dropped,
                r.root_dropped_walking,
                r.root_dropped_frames,
                r.root_carried
            );
            // Each drop names itself, beside the splits and replays that can start one (@fable-reviewer's review 1).
            let d = sim.diverge_counters().cloned().unwrap_or_default();
            println!(
                "member {i}: root drops {:?}; desync episodes {}, desyncs {}, worlds taken {}, rung 1 cures {}, \
                 rung failures {}; votes cast {}, own trail at most {} frames after 20 s",
                r.root_drops,
                d.episodes,
                d.desyncs,
                d.takes,
                d.cured_by_rung[0],
                d.rung_failures,
                votes[i],
                own_trail[i]
            );
            assert_eq!(
                {
                    let k = r.root_drops;
                    k.unasked + k.lineage + k.epoch + k.replay + k.displaced + k.base_moved + k.changed_below + k.error
                },
                r.root_dropped,
                "member {i}: every drop has its reason"
            );
        }
        // (S1, @engine-architect's truth check) Each member's root at the signature frame 10 s before the end: equal to
        // a reference run's, every entry made is in the final world.
        let n_sig = 120u64;
        let check_frame = frames.saturating_sub(10 * 60) / n_sig * n_sig;
        let mut check_roots: Vec<Option<pe_seams::Hash>> = Vec::new();
        for (sim, _, _) in sims.iter_mut() {
            let mut root = None;
            for _ in 0..200 {
                match sim.replica.root_at(Frame(check_frame), &mut *sim.agree) {
                    Ok(h) => {
                        root = Some(h);
                        break;
                    }
                    Err(pe_seams::RootError::Pending) => continue,
                    Err(_) => break,
                }
            }
            check_roots.push(root);
        }
        let mut check_roots = check_roots.into_iter();
        let mut members: Vec<CliffSeen> = sims
            .iter()
            .zip(pending)
            .zip(spill_told.into_iter().zip(lost_told).zip(tick_max_after))
            .enumerate()
            .map(|(i, (((sim, slot, log), pending), ((spill_told, lost_told), tick_max_after)))| {
                let d = sim.diverge_counters().expect("pe-diverge");
                let voids =
                    log.lock().expect("the log").iter().filter(|e| matches!(e, AgreeEvent::Voided { .. })).count();
                // (M2 F6) The settled frame at the end, and whether every pair this member compares reads in step.
                let agreed_frame = sim.settled_frame().map_or(0, |f| f.0);
                let pairs = sim.pair_states();
                let in_step =
                    !pairs.is_empty() && pairs.iter().all(|p| matches!(p.state, pe_seams::PairState::InStep { .. }));
                let told =
                    log.lock().expect("the log").iter().filter(|e| matches!(e, AgreeEvent::CannotCatchUp)).count();
                CliffSeen {
                    final_frame: slot.newest().and_then(|v| v.final_frame).map_or(0, |f| f.0),
                    diverged: d.desyncs,
                    damaged: d.takes,
                    cured_by_take: d.cured_by_rung[1],
                    rung_failures: d.rung_failures,
                    voids,
                    agreed_frame,
                    stuck: d.standing,
                    rerun: sim.replica.rerun_status(),
                    pending,
                    spill_misses: sim.agree.stats().spill_misses,
                    spill_told,
                    lost_told,
                    tick_max_after,
                    told,
                    check_root: check_roots.next().flatten(),
                    rollbacks_above_reached: 0,
                    in_step,
                    catchups: sim.stats.catchups,
                    catchups_failed: sim.stats.catchups_failed,
                    ever_lost: ever_lost[i],
                    notices: std::mem::take(&mut notices[i]),
                    lost_shown: sim.lost_shown,
                }
            })
            .collect();
        for (i, (m, c)) in members.iter_mut().zip(&counts).enumerate() {
            m.rollbacks_above_reached = c.lock().expect("the counts").rollbacks_above_reached;
            assert_no_rollback_above_reached(
                &format!("member {i}"),
                m.rollbacks_above_reached,
                &format!("{a:?}: {m:#?}"),
            );
        }
        let back = match last_over {
            None => Some(returned),
            Some(f) if f < frames => Some(f + 1),
            Some(_) => None,
        };
        let own_back =
            own_over.iter().map(|o| o.map_or(Some(0), |f| (f + 1 < frames).then(|| f + 1 - returned))).collect();
        println!(
            "members never dark: the dark member held h in {} of {} frames; while it was silent their live frame \
             trailed at most {} frames (at frame {})",
            held.0, held.1, live_trail.0, live_trail.1
        );
        // pe-diverge's whole tally, by member: what each desync, rung and world taken came to.
        for (i, (sim, _, _)) in sims.iter().enumerate() {
            let d = sim.diverge_counters().cloned().unwrap_or_default();
            println!(
                "member {i}: pe-diverge: desyncs {} (ended {}), episodes {} (ended {}), rechecks {} (changed {}), \
                 takes {} (failed {}, retried {}), self-checks {} (failed {}), standing {}, cured by rung {:?}, rung \
                 failures {}, source faults {}, images imported {} (failed {}), refused {}",
                d.desyncs,
                d.desyncs_ended,
                d.episodes,
                d.episodes_ended,
                d.rechecks,
                d.rechecks_changed,
                d.takes,
                d.takes_failed,
                d.take_retries,
                d.self_checks,
                d.self_checks_failed,
                d.standing,
                d.cured_by_rung,
                d.rung_failures,
                d.source_faults,
                d.images_imported,
                d.image_failures,
                d.image_refused
            );
        }
        CliffRun { members, still, back, trailing, returned, calm_trail, own_back, held, live_trail }
    }

    /// The cliff row's run: member 2 dark both ways from 3 s to 43 s at the default `keep_s`, 90 s in all: with the
    /// re-run fold fix, member 1 repairs and is back at the present by about 73 s [V, release].
    fn cliff_40s_run() -> (u64, Vec<CliffSeen>) {
        let (frames, run) = cliff_40s_run_at(None);
        (frames, run.members)
    }

    /// [`cliff_40s_run`] with each member's step cost fixed at `cost`, and member 0's longest stand-still.
    fn cliff_40s_run_at(cost: Option<Duration>) -> (u64, CliffRun) {
        cliff_away_run_at(40.0, 90 * 60, cost)
    }

    /// The cliff row's run with member 2 dark both ways for `away_s` from 3 s, `frames` frames in all, each member's step
    /// cost fixed at `cost`: what each member shows, member 0's longest stand-still and when its confirmations are back.
    fn cliff_away_run_at(away_s: f64, frames: u64, cost: Option<Duration>) -> (u64, CliffRun) {
        let a = Absence {
            n: 3,
            keep_s: default_keep_s(),
            dark: (3.0, 3.0 + away_s),
            stagger_s: 2.0,
            frames,
            cost,
            spill: vec![true; 3],
            body_bytes: None,
            link_ms: 25,
            in_only: false,
            refuse_catchups: false,
            into_dark_ms: None,
            again: None,
        };
        (frames, absence_reported(&a))
    }

    /// pe-agree's default `keep_s` (70 s).
    fn default_keep_s() -> f64 {
        crate::genesis::world_node(
            pe_world::preset::m1_line(),
            Vec::new(),
            pe_seams::agree::Cut {
                at: pe_seams::agree::CutRef { line: pe_world::preset::m1_line(), height: 0, frame: Frame(0) },
                heads: Vec::new(),
            },
        )
        .keep_s
    }

    /// [`absence_run`], with what each member and member 0's confirmations show printed.
    fn absence_reported(a: &Absence) -> CliffRun {
        let run = absence_run(a);
        let frames = a.frames;
        println!("{a:?}: {run:#?}");
        for (i, m) in run.members.iter().enumerate() {
            let r = &m.rerun;
            println!(
                "member {i}: final frame {} of {frames} (agreement's {}), {} voids; re-runs: {} parked waits \
                 (longest {} frames), {} follow-ups ({} frames, {} unpinned), {} final waits, stranded {}",
                m.final_frame,
                m.agreed_frame,
                m.voids,
                r.parked_waits,
                r.parked_wait_max,
                r.followups,
                r.followup_frames,
                r.followup_unpinned,
                r.final_waits,
                r.stranded
            );
            println!(
                "member {i}: diverged {}, damaged {}, rung failures {}; frames read from the log on disk {}, spill \
                 misses {}, told {}; votes refused with a lost re-run {} (lost since {:?}), told {}; longest tick after \
                 the return {:?}",
                m.diverged,
                m.damaged,
                m.rung_failures,
                m.rerun.spill_reads,
                m.spill_misses,
                m.spill_told,
                m.rerun.lost_refused,
                m.rerun.lost_since,
                m.lost_told,
                m.tick_max_after
            );
        }
        println!("member 0's agreed frame stood still {} frames at most, from frame {}", run.still.0, run.still.1);
        println!(
            "member 0's confirmations: calm trail {} frames; after the return at frame {}, {} frames trailing more than {} \
             frames, back within it from frame {:?} ({:?} frames after the return)",
            run.calm_trail,
            run.returned,
            run.trailing,
            NORMAL_TRAIL,
            run.back,
            run.back.map(|b| b - run.returned)
        );
        run
    }

    /// An absence past what the on-time members keep in memory
    /// (@ticket:primordial-engine/v0-1-3-blocker-after-a-5-minute-absence-finality): every member reaches the present
    /// and publishes what agreement made final, with no divergence, failed rung, void or stranded run, nobody but the
    /// returner repaired (once at most), and member 0's confirmations back within [`NORMAL_TRAIL`] before the end.
    /// Every action is applied at its stamp (user, 2026-11-30), so the on-time members re-run the whole absence from
    /// the entry log on disk (P2-8's replica side): with `from_disk`, every on-time member must have read frames from
    /// it. What's wrong, if anything.
    fn absence_faults(a: &Absence, from_disk: bool) -> Vec<String> {
        let run = absence_reported(a);
        let mut out = Vec::new();
        for (i, m) in run.members.iter().enumerate() {
            let at = format!("{a:?}, member {i}: {m:?}");
            if from_disk && i + 1 < a.n && m.rerun.spill_reads == 0 {
                out.push(format!("{at}: read nothing from the entry log on disk"));
            }
            if m.agreed_frame + 60 < a.frames {
                out.push(format!("{at}: agreement didn't reach the present"));
            }
            // The returner (and at n = 2 both, each with its floor where the dark began) re-steps the absence to root
            // a final cut far above its floor, within its quarter of each tick (C): its own confirmations are back
            // within [`returner_wait_bound`]. The others publish what agreement made final.
            if i + 1 == a.n || a.n == 2 {
                let bound = returner_wait_bound(a);
                if run.own_back[i].is_none_or(|b| b > bound) {
                    out.push(format!(
                        "{at}: own confirmations back {:?} frames after the return, past {bound}",
                        run.own_back[i]
                    ));
                }
            } else if m.final_frame + 120 < m.agreed_frame {
                out.push(format!("{at}: published 2 s or more behind agreement"));
            }
            if (m.diverged, m.rung_failures, m.voids) != (0, 0, 0) || m.damaged > u64::from(i == a.n - 1) {
                out.push(format!("{at}: diverged, failed a rung, voided or repaired"));
            }
            if m.rerun.stranded != 0 || m.rerun.horizon_violations != 0 {
                out.push(format!("{at}: a stranded run or a change below the tail"));
            }
            if m.rerun.lost_refused != 0 || m.lost_told != 0 {
                out.push(format!("{at}: refused votes with a lost re-run"));
            }
            // (M2 F6) No cut verdicts any more: every pair this member compares by frame signatures is in step at the
            // end, and no repair stopped. (pe-diverge's own counts follow its rekey on pair states.)
            if !m.in_step || m.stuck != 0 {
                out.push(format!("{at}: pairs in step at the end {}, {} desyncs left standing", m.in_step, m.stuck));
            }
        }
        if run.back.is_none() {
            out.push(format!("{a:?}: member 0's confirmations still trail more than {NORMAL_TRAIL} frames at the end"));
        }
        out
    }

    /// The block-fetch cliff in pe-app (v0.1.3; coordinator's gate): three ball-pit members on scripted time, member 2
    /// dark both ways from 3 s to 43 s while it plays on, at the default `keep_s`. Before the ranged catch-up, holders
    /// kept 256 committed blocks (about 25.6 s), so member 2's finality never came back. Every member must finalize to
    /// the present with no divergence; members 0 and 2 also with no failed rung (member 2 may be damaged once: it
    /// imports at rung 2). Member 1, never dark, is left free here;
    /// [`a_member_dark_for_40_s_leaves_every_member_unrepaired`] holds the strict form, which binds it too. Since P2-1
    /// no entry voids as `Late`, but voids aren't counted here.
    #[test]
    #[ignore = "release only: 90 s of three ball-pit members"]
    fn a_member_dark_for_40_s_at_the_default_keep_s_finalizes_to_the_present_and_never_diverges() {
        let (frames, seen) = cliff_40s_run();
        for (i, m) in seen.iter().enumerate() {
            assert!(m.final_frame + 60 >= frames, "member {i}: finality didn't reach the present: {m:?}");
            assert!(m.diverged == 0, "member {i}: diverged: {m:?}");
            if i != 1 {
                assert!(
                    m.rung_failures == 0 && m.damaged <= u64::from(i == 2),
                    "member {i}: failed a rung or was damaged: {m:?}"
                );
            }
        }
    }

    /// B2 of the 40 s dark member (v0.1.3): both members that were never dark take the returning member's backlog in
    /// within a few seconds of each other. Member 2's link to member 1 comes back 2 s after its link to member 0, so
    /// member 1 gets the backlog relayed by member 0 first. Within 3 s of member 0's intake (43-44 s) member 1's
    /// agreement holds as many pending entries as member 0's, within 2 %. Red before [V]: member 1 took it at the token
    /// rate, its queue for member 2 holding 4,328 entries at 46 s and draining until 70 s.
    #[test]
    #[ignore = "release only: 48 s of three ball-pit members"]
    fn both_on_time_members_take_in_a_40_s_dark_members_backlog_within_3_s() {
        let keep_s = crate::genesis::world_node(
            pe_world::preset::m1_line(),
            Vec::new(),
            pe_seams::agree::Cut {
                at: pe_seams::agree::CutRef { line: pe_world::preset::m1_line(), height: 0, frame: Frame(0) },
                heads: Vec::new(),
            },
        )
        .keep_s;
        let seen = cliff_dark_run(keep_s, None, (3.0, 43.0), 2.0, 48 * 60, None).members;
        let (m0, m1) = (&seen[0].pending, &seen[1].pending);
        println!("pending at 42-48 s: member 0 {:?}, member 1 {:?}", &m0[41..48], &m1[41..48]);
        // Second 46 is index 45 (3 s after member 0's intake at 43 s).
        assert!(m0[45] > 4_000, "member 0 didn't take in member 2's backlog: {:?}", &m0[41..48]);
        assert!(
            m1[45] * 100 >= m0[45] * 98,
            "member 1 hadn't taken member 2's backlog in 3 s after member 0: member 1 {} pending, member 0 {}",
            m1[45],
            m0[45]
        );
    }

    /// The cliff row's strict form: no member but the dark one is damaged and none fails a rung. Member 1, never dark,
    /// takes member 2's backlog in chunks; it was damaged before the re-run tail rested only on a valid base and the
    /// re-run job stopped reading past a slow live line (both on main now), and must not be any more.
    #[test]
    #[ignore = "release only: 90 s of three ball-pit members"]
    fn a_member_dark_for_40_s_leaves_every_member_unrepaired() {
        let (frames, seen) = cliff_40s_run();
        for (i, m) in seen.iter().enumerate() {
            assert!(m.final_frame + 60 >= frames, "member {i}: finality didn't reach the present: {m:?}");
            assert!(
                m.diverged == 0 && m.rung_failures == 0 && m.damaged <= u64::from(i == 2),
                "member {i}: diverged, failed a rung or was damaged: {m:?}"
            );
        }
    }

    /// The cliff row at a fixed 4 ms a frame
    /// (@ticket:primordial-engine/v0-1-3-a-member-returning-from-40-s-dark-freezes): member 1, taking member 2's
    /// backlog in pieces, kept rolling its live line back to the floor, its copy parked a swap above the live line, and
    /// each such swap was thrown away as stale and re-run from the backlog's start; later a cut a follow-up's copy
    /// rooted went final with no state for its floor, and member 1 published 2574 for good against agreement's 5376.
    /// Every member's published final frame must end within 2 s of what agreement settled, at the present, with no
    /// divergence, failed rung or stranded run. (M2 F6) While member 2 is silent it holds `h`, so nothing settles,
    /// the others keep predicting and name it as the holder ([`assert_the_silent_member_holds_h`]); the v0.1.3 bound
    /// on member 0's stand-still while the others finalized without it is gone with the final cuts.
    #[test]
    #[ignore = "release only: 90 s of three ball-pit members"]
    fn at_4_ms_a_frame_a_40_s_dark_member_holds_h_and_then_every_member_publishes_what_agreement_settled() {
        let (frames, run) = cliff_40s_run_at(Some(Duration::from_millis(4)));
        for (i, m) in run.members.iter().enumerate() {
            assert!(m.agreed_frame + 60 >= frames, "member {i}: agreement didn't reach the present: {m:?}");
            assert!(m.final_frame + 120 >= m.agreed_frame, "member {i}: published 2 s or more behind agreement: {m:?}");
            assert!(!m.rerun.under_way, "member {i}: a re-run still under way at the end: {m:?}");
            assert!(
                m.diverged == 0 && m.rung_failures == 0 && m.damaged == 0,
                "member {i}: diverged, failed a rung or was repaired: {m:?}"
            );
            assert!(m.rerun.stranded == 0 && m.rerun.horizon_violations == 0, "member {i}: {m:?}");
            assert!(m.rerun.parked_wait_max <= 120, "member {i}: a swap waited for the live line 2 s or more: {m:?}");
            // 40 s is within what everyone keeps in memory: nothing is read from the log on disk.
            assert!(m.rerun.spill_reads == 0 && m.rerun.lost_refused == 0, "member {i}: {m:?}");
        }
        assert_the_silent_member_holds_h(&run, (3.0, 43.0));
        let back = run.back.map(|b| b - run.returned);
        assert!(
            back.is_some_and(|b| b <= BACK_GUARD),
            "member 0's confirmations back {back:?} frames after the return"
        );
    }

    /// (M2 F6, @engine-architect's rule (a)) What a member dark both ways over `dark` (seconds) does to the others: it
    /// holds `h` until it is removed, so their settled frame stands still while it is silent and no longer. The two
    /// members never dark name it as the holder in every frame from 2 s into the silence, keep predicting the world
    /// (their live frame within [`LIVE_TRAIL_GUARD`] of the present), and member 0's longest stand-still begins within
    /// a second of the silence's start and ends within a second of the return. The v0.1.3 rows bounded the stand-still
    /// at 15-20 s while the others finalized without it; on M2 it is the silence, and [`BACK_GUARD`] bounds the rest.
    fn assert_the_silent_member_holds_h(run: &CliffRun, dark: (f64, f64)) {
        let (from, to) = ((dark.0 * 60.0) as u64, (dark.1 * 60.0) as u64);
        assert!(
            run.held.1 > 0 && run.held.0 == run.held.1,
            "the dark member held h in {} of {} frames",
            run.held.0,
            run.held.1
        );
        assert!(
            run.live_trail.0 <= LIVE_TRAIL_GUARD,
            "a member never dark let its live frame trail {} frames at frame {}",
            run.live_trail.0,
            run.live_trail.1
        );
        let end = run.still.1 + run.still.0;
        assert!(
            run.still.1 + 60 >= from && run.still.1 <= from + 60 && end + 60 >= to && end <= to + 60,
            "member 0's settled frame stood still {} frames from {} (to {end}); the silence is [{from}, {to})",
            run.still.0,
            run.still.1
        );
    }

    /// How far, in frames, a member never dark may let its live frame trail the present while another holds `h`
    /// ([`assert_the_silent_member_holds_h`]): 1 s. Measured 0 in the three rows that use it [V, release, switch
    /// e7c5eba7b]; the 53 frames seen over a whole run come after the return, as the backlog goes in.
    const LIVE_TRAIL_GUARD: u64 = 60;

    /// The regression guard on how long after the return member 0's confirmations take to come back within
    /// [`NORMAL_TRAIL`] of the present in the 4 ms cliff row, in frames ([`CliffRun::back`]): 760 with B2 [V, main
    /// c1f16fe54], rounded up to 20 s.
    const BACK_GUARD: u64 = 20 * 60;

    /// C, the slow-link rows (@fable-reviewer's review 1, finding 4): two players 2 s apart each way, no absence, at a
    /// fixed 4 ms a frame and at the measured cost, for 120 s: each member's votes cast, root works dropped (walking,
    /// by reason) and its own final frame's longest trail behind the present. Once finality trails more than 6 s, a
    /// vote's root is worked on across calls and every finalize moves the floor, which drops a vote's work in progress.
    /// A measurement: it prints.
    #[test]
    #[ignore = "a measurement: two players over a 2 s link"]
    fn measure_two_players_over_a_2_s_link() {
        for cost in [Some(Duration::from_millis(4)), None] {
            let a = Absence {
                n: 2,
                dark: (1.0, 1.0),
                stagger_s: 0.0,
                frames: 120 * 60,
                cost,
                spill: vec![true; 2],
                link_ms: 2_000,
                ..spilled_absence(0.0, 1.0, 0.0)
            };
            println!("SLOW LINK 2 s one-way, cost {cost:?}:");
            let run = absence_run(&a);
            for (i, m) in run.members.iter().enumerate() {
                println!(
                    "SLOW LINK member {i}: final frame {} of {}, diverged {}, damaged {}, voids {}",
                    m.final_frame, a.frames, m.diverged, m.damaged, m.voids
                );
            }
        }
    }

    /// [`absence_faults`] at 4 ms a frame with the entry log on disk on every node, as the app keeps it: member 2 (of
    /// three) dark both ways for `away_s` from `from_s`, at the default `keep_s` (70 s), and `after_s` more after its
    /// return.
    fn spilled_absence(away_s: f64, from_s: f64, after_s: f64) -> Absence {
        let dark = (from_s, from_s + away_s);
        let mut a = Absence {
            n: 3,
            keep_s: default_keep_s(),
            dark,
            stagger_s: 2.0,
            frames: 0,
            cost: Some(Duration::from_millis(4)),
            spill: vec![true; 3],
            body_bytes: None,
            link_ms: 25,
            in_only: false,
            refuse_catchups: false,
            into_dark_ms: None,
            again: None,
        };
        // Long enough after the return to see the returner's own confirmations back within the bound.
        let after_s = after_s.max(returner_wait_bound(&a) as f64 / 60.0 + 20.0);
        a.frames = ((from_s + away_s + after_s) * 60.0) as u64;
        a
    }

    /// C: the frames after the return within which a returner's own confirmations must be back: the absence's frames
    /// re-stepped at the run's cost a frame (the fixed cost, or 0.07 ms, the ball pit's measured scratch frame), in
    /// its quarter of each frame period, with a quarter more and 20 s of margin (@fable-reviewer: wait ~ frames x
    /// frame cost / the root's share; a throughput regression still fails).
    fn returner_wait_bound(a: &Absence) -> u64 {
        let away = (a.dark.1 - a.dark.0) * 60.0;
        let cost_ns = a.cost.map_or(70_000.0, |c| c.as_nanos() as f64);
        let share_ns = 1e9 / f64::from(RATE.hz()) / 4.0;
        (away * cost_ns / share_ns * 1.25) as u64 + 20 * 60
    }

    /// 70 s away, just past what the on-time members keep in memory (the edge is near 67 s here: the final frame at
    /// the return less the tail's, past `keep_s`). Red on main c1f16fe54 [see the ticket].
    #[test]
    #[ignore = "release only: 2.5 min of three ball-pit members"]
    fn a_member_back_after_70_s_away_is_re_run_from_the_entry_log_and_everyone_confirms_again() {
        let faults = absence_faults(&spilled_absence(70.0, 3.0, 80.0), false);
        assert!(faults.is_empty(), "{faults:#?}");
    }

    /// 120 s away after 90 s of play, so the on-time members' tail rests on a kept or derived state held for the whole
    /// absence, not on the world's first state (@fable-reviewer).
    #[test]
    #[ignore = "release only: 5 min of three ball-pit members"]
    fn a_member_back_after_120_s_away_from_90_s_in_is_re_run_from_the_entry_log_and_everyone_confirms_again() {
        let faults = absence_faults(&spilled_absence(120.0, 90.0, 90.0), true);
        assert!(faults.is_empty(), "{faults:#?}");
    }

    /// Five minutes away (the B3 ruling's measure; the user accepted a wait that grows with time away until M2,
    /// 2026-12-03). [V, main c1f16fe54 without the spill] finality stopped for good on all three at 18162.
    #[test]
    #[ignore = "release only: 8 min of three ball-pit members"]
    fn a_member_back_after_5_min_away_is_re_run_from_the_entry_log_and_everyone_confirms_again() {
        let faults = absence_faults(&spilled_absence(300.0, 3.0, 150.0), true);
        assert!(faults.is_empty(), "{faults:#?}");
    }

    /// C's wait, measured for the limit statement (@coordinator-opus): the returner's own confirmations after 120 s
    /// and 5 min away, with every cost measured (this machine's ~0.07 ms scratch frame), against the rows' 4 ms fixed
    /// cost. Prints each member's wait; asserts only that it came.
    #[test]
    #[ignore = "a measurement, in release: the returner's wait at the measured cost"]
    fn measure_the_returner_s_wait_at_the_measured_cost() {
        for (away, from, n) in [(120.0, 90.0, 3), (300.0, 3.0, 3), (300.0, 3.0, 2)] {
            let mut a = Absence { n, cost: None, ..spilled_absence(away, from, 0.0) };
            // At least 150 s after the return: the on-time members take in a 5-minute backlog in ~90 s.
            a.frames = ((from + away) * 60.0) as u64 + returner_wait_bound(&a).max(150 * 60) + 20 * 60;
            let run = absence_reported(&a);
            println!(
                "WAIT {away} s away from {from} s, n = {n}, measured costs: own back {:?} frames after the return",
                run.own_back
            );
            assert!(run.own_back.iter().all(Option::is_some), "{a:?}: {:?}", run.own_back);
        }
    }

    /// C, a machine near its limit (@fable-reviewer's fourth row): at 12 ms a frame a tick steps about one and a half
    /// frames, so the live line takes almost all of it and the root has its 2-frame floor, ~1/6 of the tick past the
    /// budget. Says what happens to a returner after 120 s away: printed (its own wait, or that it never came within
    /// the run), not asserted, for the limit statement.
    #[test]
    #[ignore = "a measurement, in release: the returner on a machine near its limit"]
    fn measure_the_returner_on_a_machine_near_its_limit() {
        let mut a = Absence { cost: Some(Duration::from_millis(12)), ..spilled_absence(120.0, 90.0, 0.0) };
        a.frames = ((90.0 + 120.0) * 60.0) as u64 + returner_wait_bound(&a).min(600 * 60) + 20 * 60;
        let run = absence_reported(&a);
        println!(
            "NEAR LIMIT 12 ms a frame, 120 s away: own back {:?} frames after the return (run {} frames past it);              members' final frames {:?}",
            run.own_back,
            a.frames - run.returned,
            run.members.iter().map(|m| (m.final_frame, m.agreed_frame)).collect::<Vec<_>>()
        );
    }

    /// Five minutes away at two players (the first kits'): with one of two dark nothing goes final, so the time cap
    /// doesn't trim and the backlog is re-run from memory [I, @fable-reviewer]; this row confirms it.
    #[test]
    #[ignore = "release only: 8 min of two ball-pit members"]
    fn at_two_players_a_member_back_after_5_min_away_and_both_confirm_again() {
        let a = Absence { n: 2, ..spilled_absence(300.0, 3.0, 150.0) };
        let faults = absence_faults(&a, false);
        assert!(faults.is_empty(), "{faults:#?}");
    }

    /// The state the entry log can't cure (@fable-reviewer's (C)), on M2. Neither on-time member keeps a log on disk,
    /// so after 120 s away, past `keep_s`, neither can re-run member 2's entries from before what it keeps. On v0.1.3
    /// no cut holding them went final and confirmations stopped for the session. On M2 member 2 holds `h` while it is
    /// silent ([`assert_the_silent_member_holds_h`]), and after the return members 0 and 1 lack history no member
    /// keeps: that is any desync (@engine-architect's F6 ruling, "no keeper is any desync"). Each reads both its pairs
    /// out of sync, and pe-diverge takes member 2's world for it. Every member ends in step, publishing to the present,
    /// with nothing voided or lost; member 2, which lacks nothing, takes no world. Before the harness gave the members'
    /// image verifier ([`absence_run`]), every image offered failed its signature check and members 0 and 1 stayed at
    /// 179. [V, release, switch e7c5eba7b] Each of members 0 and 1: a recheck that changed nothing and a self-check
    /// that failed (it knows it lacks entries), then three takes of member 2's world, the first two refused `NotHeld`
    /// while member 2 was still re-running its own 120 s from its entry log (its confirmations back 2,313 frames after
    /// the return), each followed by a standing back-off, and the third imported: rung 2's cure. In step again by
    /// frame 11,640.
    #[test]
    #[ignore = "release only: 5 min of three ball-pit members"]
    fn with_no_entry_log_on_the_on_time_members_120_s_away_is_a_desync_cured_by_the_returner_s_world() {
        let a = Absence { spill: vec![false, false, true], ..spilled_absence(120.0, 3.0, 60.0) };
        let run = absence_reported(&a);
        assert_the_silent_member_holds_h(&run, a.dark);
        for (i, m) in run.members.iter().enumerate() {
            assert!(m.in_step && m.voids == 0, "member {i}: out of step or voided at the end: {m:?}");
            assert!(
                m.agreed_frame + 60 >= a.frames && m.final_frame + 120 >= m.agreed_frame,
                "member {i}: didn't settle and publish to the present: {m:?}"
            );
            assert!(m.rerun.lost_since.is_none() && !m.rerun.under_way, "member {i}: {m:?}");
            if i < 2 {
                assert!(
                    m.diverged == 2 && m.cured_by_take >= 1,
                    "member {i}: both pairs desynced, cured by a world taken: {m:?}"
                );
            } else {
                assert!(m.damaged == 0, "member 2 lacks nothing, so it takes no world: {m:?}");
            }
        }
        assert!(run.back.is_some(), "member 0's settling never came back: {run:?}");
    }

    /// S1 (@engine-architect's truth check, ruled by @coordinator-opus): in the no-entry-log 120 s row,
    /// every member's world must hold member 2's dark-period actions. Each member's root 10 s before the end must equal
    /// the root of a reference run where every member keeps its entry log (nothing lost). Prints who took a world.
    #[test]
    #[ignore = "release only: 5 min of three ball-pit members, twice"]
    fn with_no_entry_log_120_s_away_every_world_holds_the_returner_s_actions() {
        let lossy = Absence { spill: vec![false, false, true], ..spilled_absence(120.0, 3.0, 60.0) };
        let reference = Absence { spill: vec![true, true, true], ..lossy.clone() };
        let want = absence_reported(&reference).members.iter().map(|m| m.check_root).collect::<Vec<_>>();
        assert!(want.iter().all(|r| r.is_some() && *r == want[0]), "the reference run's roots: {want:?}");
        let run = absence_reported(&lossy);
        for (i, m) in run.members.iter().enumerate() {
            println!(
                "TRUTH member {i}: root {:?} (reference {:?}), damaged {}, cured_by_take {}, diverged {}, in step {}",
                m.check_root, want[0], m.damaged, m.cured_by_take, m.diverged, m.in_step
            );
        }
        for (i, m) in run.members.iter().enumerate() {
            assert_eq!(m.check_root, want[0], "member {i}'s world lacks entries the reference holds: {m:?}");
        }
    }

    /// The v0.1.3 told row on M2 (F6, @engine-architect's rule (a)). Every member keeps only 16 KiB of committed blocks
    /// (about 1-2 s' worth, 10-21 proposals: `NodeConfig::body_bytes`), and member 2 is dark both ways from 3 s to
    /// 43 s. On v0.1.3 members 0 and 1, a quorum at n = 3, finalized without it, so what it missed went out of what
    /// they kept: it was told it couldn't catch up and stayed behind. On M2 a silent member holds `h` until it's
    /// removed: nothing settles while it is dark ([`assert_the_silent_member_holds_h`]), so it is never told, and after
    /// the return every member, member 2 included, settles and publishes to the present with no divergence, damage,
    /// failed rung or void.
    #[test]
    #[ignore = "release only: 90 s of three ball-pit members"]
    fn with_16_kib_kept_a_member_40_s_dark_holds_h_and_every_member_then_settles_to_the_present() {
        let keep_s = crate::genesis::world_node(
            pe_world::preset::m1_line(),
            Vec::new(),
            pe_seams::agree::Cut {
                at: pe_seams::agree::CutRef { line: pe_world::preset::m1_line(), height: 0, frame: Frame(0) },
                heads: Vec::new(),
            },
        )
        .keep_s;
        let frames: u64 = 90 * 60;
        // Measured, and at the fixed step costs where the v0.1.3 re-run freeze showed (4 and 9 ms).
        for cost in [None, Some(Duration::from_millis(4)), Some(Duration::from_millis(9))] {
            let run = cliff_dark_run(keep_s, Some(16 << 10), (3.0, 43.0), 2.0, frames, cost);
            let seen = &run.members;
            println!("body_bytes 16 KiB, dark 3-43 s, {frames} frames, cost {cost:?}: {seen:#?}");
            let back = run.back.map(|b| b - run.returned);
            println!(
                "16 KiB cost {cost:?}: member 0 stood still {} frames from {}, back {back:?} frames after the return",
                run.still.0, run.still.1
            );
            assert_the_silent_member_holds_h(&run, (3.0, 43.0));
            assert!(back.is_some_and(|b| b <= BACK_GUARD), "member 0's settling back {back:?} frames after the return");
            for (i, m) in seen.iter().enumerate() {
                assert!(m.final_frame + 60 >= frames, "member {i} didn't publish to the present: {m:?}");
                assert!(m.told == 0, "member {i} was told it can't catch up: {m:?}");
                assert!(
                    m.diverged == 0 && m.rung_failures == 0 && m.damaged == 0 && m.voids == 0,
                    "member {i}: diverged, failed a rung, was damaged or voided: {m:?}"
                );
            }
        }
    }

    /// B's hands, closed (physical under the default `CLOSED_HAND` mode), circling 0.3 m around half a turn apart, a
    /// turn every `period` seconds (3 s: 0.63 m/s), the left one through the front row of the pit's balls, until
    /// `until`, then still where they were. With `spin`, each also turns about its forearm (x) at that many rad/s.
    /// `offset` shifts the whole motion in time, in seconds.
    struct SweepHands {
        until: HostTime,
        period: f64,
        spin: f64,
        offset: f64,
    }

    impl SweepHands {
        /// The sweep at 0.63 m/s until `until`, with no turn.
        fn until(until: HostTime) -> SweepHands {
            SweepHands { until, period: 3.0, spin: 0.0, offset: 0.0 }
        }

        /// The rig-frame position of `hand` at host time `at` (the rig is at the origin).
        fn at(&self, hand: pe_seams::Hand, at: HostTime) -> [f64; 3] {
            let t = self.t(at);
            let (cx, phase) = if hand == pe_seams::Hand::Left { (-0.45, 0.0) } else { (0.45, std::f64::consts::PI) };
            let a = std::f64::consts::TAU * t / self.period + phase;
            [cx + 0.3 * a.cos(), 0.08, -0.85 + 0.3 * a.sin()]
        }

        /// The motion's time at host time `at`, in seconds.
        fn t(&self, at: HostTime) -> f64 {
            at.min(self.until).0 as f64 * 1e-9 + self.offset
        }

        /// The tracking speed of a hand's origin, in m/s.
        fn speed(&self) -> f64 {
            std::f64::consts::TAU * 0.3 / self.period
        }
    }

    impl pe_seams::HandFeed for SweepHands {
        fn hand_at(&self, hand: pe_seams::Hand, at: HostTime) -> Option<pe_seams::HandInput> {
            let [x, y, z] = self.at(hand, at);
            let h = self.spin * self.t(at) / 2.0;
            let orientation = [h.sin() as f32, 0.0, 0.0, h.cos() as f32];
            Some(pe_seams::HandInput {
                hand,
                source: pe_seams::HandSource::Tracked,
                sampled_at: at,
                tracked: true,
                pose: pe_seams::RigPose { position: [x as f32, y as f32, z as f32], orientation },
                linear_velocity: None,
                angular_velocity: None,
                grip: 1.0,
                closed: true,
                discontinuity: 0,
                fingers: None,
            })
        }
    }

    /// @coordinator-opus, tests 1 and 3, with two pe-world members: B's messages reach A 300 ms late and
    /// A's reach B in 25 ms, and B's closed hands sweep through the balls, so every frame brings A an entry 18 frames
    /// behind its present. Both budgets have no share (the floors alone), so the result doesn't depend on how fast
    /// this build steps. Before the keep-up floor covered the last call's need, A's view held from the first late
    /// entry on. Now it is at the present on nearly every tick; both members finalize cuts that cover the sweep, so
    /// they computed the same roots there (q = 2 of 2); and once B's hands are still, both show the same objects at
    /// the same frame.
    #[test]
    fn late_entries_on_every_frame_no_longer_hold_a_two_member_view() {
        use pe_agree::Node;
        use pe_seams::Pos;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        const FRAMES: u64 = 240;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let still = clock.host_time_of(Frame(150));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let (a, b) = (keys.key(0), keys.key(1));
        {
            let mut d = hub.delay.lock().expect("the delays");
            d.insert((b, a), 300_000_000);
            d.insert((a, b), 25_000_000);
        }
        let mut sims = Vec::new();
        for i in 0..2 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let slot = Arc::new(FrameSlot::new());
            let hands: Arc<dyn pe_seams::HandFeed> =
                if i == 0 { Arc::new(StillHands([-0.5, 1.0, -0.4])) } else { Arc::new(SweepHands::until(still)) };
            // No stamp-ahead: this test is the receivers' side, every frame bringing A an entry 18 frames late.
            // A fixed 1 ms a frame: the keep-up cap is then 100 frames on any machine. Measured, a loaded machine's
            // dearer frames can cap the floor below the work needed to replay the late entries.
            let budget = Budget::with_share(RATE, 0.0).with_fixed_cost(Duration::from_millis(1));
            let sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), budget)
                .with_local(me, keys.nonce(i, 0), hands)
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_stamp_lead(None);
            sims.push((sim, slot));
        }
        let (mut current, mut most) = (0u64, 0u64);
        for f in 1..=FRAMES {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            let (_, report) = sims[0].0.tick(now).expect("ticked");
            sims[1].0.tick(now);
            most = most.max(report.advance.resimulated + report.advance.stepped);
            if f > 60 && sims[0].1.newest().is_some_and(|v| v.frame == Frame(f + 1)) {
                current += 1;
            }
        }
        assert!(most > 18, "A's largest call stepped {most} frames: the late frames were re-stepped");
        let after = FRAMES - 60;
        let budget = sims[0].0.budget();
        assert!(
            current >= after * 9 / 10,
            "A's view was at the present on {current} of {after} ticks (budget {} frames, cost {:?}, keep-up cap {})",
            budget.frames(),
            budget.cost(),
            budget.keep_up_cap()
        );
        let (va, vb) = (sims[0].1.newest().expect("A's view"), sims[1].1.newest().expect("B's view"));
        for (i, v) in [&va, &vb].into_iter().enumerate() {
            assert!(v.final_frame.is_some_and(|f| f.0 >= 150), "member {i}: final frame {:?}", v.final_frame);
        }
        // B's hands have been still for 1.5 s, five times the 300 ms that A's view of them trails by.
        assert_eq!(va.frame, vb.frame);
        let state = |v: &FrameView| {
            v.objects
                .iter()
                .map(|o| (o.id, o.pos, o.rotation, o.linear_velocity, o.angular_velocity))
                .collect::<Vec<_>>()
        };
        assert_eq!(state(&va), state(&vb));
    }

    /// The re-sim frame budget's routing (replica.md 4.4, R2) in a two-member session: B's messages reach A 300 ms
    /// late and B's closed hands sweep the balls, so every frame brings A an entry 18 frames behind its present (the
    /// setting of `late_entries_on_every_frame_no_longer_hold_a_two_member_view`), with no coalescing, so no late pose
    /// is held and previewed. Run twice: every rollback inline, and with A's inline budget at zero, so each rollback
    /// whose cost A has measured goes to a re-run job instead. Routed, A re-steps fewer frames on its own thread (what
    /// is left is mostly the roll-backs to a standing swap's T for changes below it, P3's path), both members still
    /// finalize the sweep (so they computed the same roots there), and once B's hands are still both show the same
    /// objects at the same frame. A third run, coalesced as in a session, routes nothing: each change comes under a
    /// late pose's preview, and is counted as kept inline under it, over budget (the ruling's condition).
    #[test]
    fn rollbacks_routed_to_the_job_re_step_less_inline_and_end_where_inline_ones_do() {
        use pe_agree::Node;
        use pe_seams::Pos;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        const FRAMES: u64 = 240;
        let run = |routed: bool, window: Duration| {
            let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
            let still = clock.host_time_of(Frame(150));
            let keys = TestKeys::new(11, 2);
            let members = keys.sorted_keys();
            let line = pe_world::preset::m1_line();
            let hub = Hub::default();
            let (a, b) = (keys.key(0), keys.key(1));
            {
                let mut d = hub.delay.lock().expect("the delays");
                d.insert((b, a), 300_000_000);
                d.insert((a, b), 25_000_000);
            }
            let mut sims = Vec::new();
            for i in 0..2 {
                let me = keys.key(i);
                let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
                let config = crate::genesis::world_node(line, members.clone(), genesis);
                let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
                let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
                let replica =
                    crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
                let slot = Arc::new(FrameSlot::new());
                let hands: Arc<dyn pe_seams::HandFeed> =
                    if i == 0 { Arc::new(StillHands([-0.5, 1.0, -0.4])) } else { Arc::new(SweepHands::until(still)) };
                let budget = Budget::with_share(RATE, 0.0).with_fixed_cost(Duration::from_millis(1));
                let mut sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), budget)
                    .with_coalesce_window(window)
                    .with_local(me, keys.nonce(i, 0), hands)
                    .with_transport(Box::new(Port::new(me, hub.clone())), None)
                    .with_stamp_lead(None);
                if routed && i == 0 {
                    sim = sim.with_inline_budget_of(Duration::ZERO);
                }
                sims.push((sim, slot));
            }
            let mut resimulated = 0u64;
            for f in 1..=FRAMES {
                let now = clock.host_time_of(Frame(f));
                hub.now.store(now.0, Ordering::SeqCst);
                let (_, report) = sims[0].0.tick(now).expect("ticked");
                sims[1].0.tick(now);
                resimulated += report.advance.resimulated;
            }
            // A replica publishes a view only from an advance that ends back at `reached`: a tick whose roll-back the
            // frame budget leaves unfinished publishes none, and A's newest view stays a frame behind B's until the
            // next. Which roll-backs stay inline moves with when A's jobs start, which the base fold's wall-clock
            // budget paces, so on a slow runner the run's last tick can be such a tick (A at 240, B at 241, the same
            // world, linux-x64 debug, run 48916705995). The world is still from frame 150: tick on until both show
            // the same frame.
            let mut f = FRAMES;
            let views = |sims: &[(Sim, Arc<FrameSlot>)]| {
                (sims[0].1.newest().expect("A's view"), sims[1].1.newest().expect("B's view"))
            };
            while views(&sims).0.frame != views(&sims).1.frame && f < FRAMES + 60 {
                f += 1;
                let now = clock.host_time_of(Frame(f));
                hub.now.store(now.0, Ordering::SeqCst);
                sims[0].0.tick(now).expect("ticked");
                sims[1].0.tick(now);
            }
            let (va, vb) = views(&sims);
            let routing = sims[0].0.replica.resim_report().routing;
            // The swaps' times reach the stats (R3's trigger), one per swap the replica counted.
            assert_eq!(sims[0].0.stats().swaps, routing.swaps, "{routing:?}");
            (resimulated, va, vb, routing)
        };
        let state = |v: &FrameView| {
            v.objects
                .iter()
                .map(|o| (o.id, o.pos, o.rotation, o.linear_velocity, o.angular_velocity))
                .collect::<Vec<_>>()
        };
        let (inline, ia, ib, _) = run(false, Duration::ZERO);
        let (routed, ra, rb, g) = run(true, Duration::ZERO);
        let (_, _, _, coalesced) = run(true, crate::coalesce::WINDOW);
        println!("A re-stepped {inline} frames inline with every rollback inline, {routed} routed ({g:?})");
        println!("coalesced: {coalesced:?}");
        assert!(g.deferred > 0 && g.swaps > 0 && g.swap_ns_max > 0, "{g:?}");
        println!(
            "routed: {} of the {routed} frames re-stepped inline were rollbacks to a standing swap",
            g.below_swap_frames
        );
        assert!(inline > 0 && routed * 4 < inline * 3, "inline {inline}, routed {routed}");
        assert_eq!(coalesced.deferred, 0, "{coalesced:?}");
        assert!(coalesced.kept_pose_over > 0, "{coalesced:?}");
        for (name, v) in [("inline A", &ia), ("inline B", &ib), ("routed A", &ra), ("routed B", &rb)] {
            assert!(v.final_frame.is_some_and(|f| f.0 >= 150), "{name}: final frame {:?}", v.final_frame);
        }
        assert_eq!((ra.frame, state(&ra)), (rb.frame, state(&rb)), "routed: both show the same world");
        // The runs may end a tick apart (above); the world is still, so they show the same objects.
        assert!(ra.frame.0 > FRAMES && ia.frame.0 > FRAMES, "routed at {:?}, inline at {:?}", ra.frame, ia.frame);
        assert_eq!(state(&ra), state(&ia), "routed and inline end at the same world");
    }

    /// (A), the re-run threading fix: the routing row's two members paced at 60 Hz of wall time, A with every rollback
    /// routed to a job and each job on a thread of its own, as a build runs it (`crate::world::ball_pit_threaded`), not
    /// on the simulation thread where pe-app's lockstep rows keep it. A's jobs run on their threads; their swaps go in;
    /// both members finalize past B's sweep and show the same world. A wall-clock row, so release only (timing
    /// assertions stay release, integration-queue.md): in a debug build under the suite's parallel load A's job thread
    /// fell behind for the whole 20 s cap on both CI runners (A final at 90 and 24, run 48357218396). A build's
    /// threaded wiring is guarded in both profiles by `tests/fault_world.rs`'s
    /// `a_build_s_replica_runs_its_re_run_jobs_on_a_thread_of_their_own`.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "a wall-clock row: release only (run with --release)")]
    fn paced_at_the_rate_threaded_jobs_swap_in_and_both_members_end_at_the_same_world() {
        use pe_agree::Node;
        use pe_seams::Pos;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        const FRAMES: u64 = 240;
        const MAX_FRAMES: u64 = 1200;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let still = clock.host_time_of(Frame(150));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let (a, b) = (keys.key(0), keys.key(1));
        {
            let mut d = hub.delay.lock().expect("the delays");
            d.insert((b, a), 300_000_000);
            d.insert((a, b), 25_000_000);
        }
        let mut sims = Vec::new();
        for i in 0..2 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
            let replica: Box<dyn Replica> = if i == 0 {
                Box::new(
                    crate::world::ball_pit_threaded(world, &members, me, RATE, clock.clone(), runner())
                        .expect("a replica"),
                )
            } else {
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica")
            };
            let slot = Arc::new(FrameSlot::new());
            let hands: Arc<dyn pe_seams::HandFeed> =
                if i == 0 { Arc::new(StillHands([-0.5, 1.0, -0.4])) } else { Arc::new(SweepHands::until(still)) };
            let budget = Budget::with_share(RATE, 0.0).with_fixed_cost(Duration::from_millis(1));
            let mut sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), budget)
                .with_coalesce_window(Duration::ZERO)
                .with_local(me, keys.nonce(i, 0), hands)
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_stamp_lead(None);
            if i == 0 {
                sim = sim.with_inline_budget_of(Duration::ZERO);
            }
            sims.push((sim, slot));
        }
        let period = Duration::from_secs(1) / RATE.hz();
        let start = std::time::Instant::now();
        let (mut on_thread, mut on_sim) = (0u64, 0u64);
        let state = |v: &FrameView| {
            v.objects
                .iter()
                .map(|o| (o.id, o.pos, o.rotation, o.linear_velocity, o.angular_velocity))
                .collect::<Vec<_>>()
        };
        // Past `FRAMES`, on until both members finalize past B's sweep and show the same world, for at most
        // `MAX_FRAMES` (20 s): in the whole suite the other rows' threads run at normal priority, above a job's, and
        // can hold A's jobs back for seconds (A final at frame 24 after 240 frames, 2026-12-09; alone, past 150).
        let settled = |a: &FrameSlot, b: &FrameSlot| {
            let (Some(va), Some(vb)) = (a.newest(), b.newest()) else { return false };
            [&va, &vb].iter().all(|v| v.final_frame.is_some_and(|f| f.0 >= 150))
                && (va.frame, state(&va)) == (vb.frame, state(&vb))
        };
        let mut f = 0;
        while f < FRAMES || (f < MAX_FRAMES && !settled(&sims[0].1, &sims[1].1)) {
            f += 1;
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            sims[0].0.tick(now).expect("ticked");
            sims[1].0.tick(now);
            // `Sim` drained the report in its tick; what runs now is still listed.
            for r in sims[0].0.replica.resim_report().running {
                if r.on_thread {
                    on_thread += 1;
                } else {
                    on_sim += 1;
                }
            }
            if let Some(wait) =
                (start + period * u32::try_from(f).expect("frames")).checked_duration_since(std::time::Instant::now())
            {
                std::thread::sleep(wait);
            }
        }
        let (va, vb) = (sims[0].1.newest().expect("A's view"), sims[1].1.newest().expect("B's view"));
        let routing = sims[0].0.replica.resim_report().routing;
        let swaps = sims[0].0.stats().swaps;
        println!(
            "A: {f} frames, ticks with a job on its thread {on_thread}, on the simulation thread {on_sim}; {routing:?}"
        );
        assert!(routing.deferred > 0 && swaps > 0, "routed and swapped in: {swaps} swaps, {routing:?}");
        // A job on the simulation thread lists as not on a thread; so does an inline rollback to a standing swap
        // (`below_swap_frames`, the routing's known limit), which `on_sim` counts too.
        assert!(on_thread > 0, "A's jobs on their own threads: {on_thread} ticks, {on_sim} not");
        for (name, v) in [("A", &va), ("B", &vb)] {
            assert!(v.final_frame.is_some_and(|f| f.0 >= 150), "{name}: final frame {:?}", v.final_frame);
        }
        assert_eq!((va.frame, state(&va)), (vb.frame, state(&vb)), "both show the same world");
    }

    /// The re-run threading fix (@coordinator-opus): A's simulation thread's tick time while re-run jobs run.
    /// The routing row's two members, A with every rollback routed to the job (a zero inline budget), B sweeping its
    /// hands 300 ms late, at `PE_MEASURE_BALLS` balls (default 200), paced at 60 Hz of wall time so a job's own thread
    /// gets the time a session gives it. Prints A's tick times (mean, 95th percentile, max) over the ticks a job ran
    /// and over the others, the swaps and the frames routed. `PE_MEASURE_WIRING` picks A's re-run wiring: `threaded`
    /// (the default, each job on a thread of its own as a build runs it) or `sim` (each job stepped on the simulation
    /// thread, as v0.1.3 and v0.1.4 ran it), so one binary measures both sides, interleaved.
    #[test]
    #[ignore = "a timing measurement: run alone, release, normal priority"]
    fn measure_tick_time_while_re_runs_run() {
        use pe_agree::Node;
        use pe_seams::Pos;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        let balls: usize = std::env::var("PE_MEASURE_BALLS").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
        let frames: u64 = std::env::var("PE_MEASURE_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(600);
        let threaded = std::env::var("PE_MEASURE_WIRING").as_deref() != Ok("sim");
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let still = clock.host_time_of(Frame(frames.saturating_sub(90)));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let (a, b) = (keys.key(0), keys.key(1));
        {
            let mut d = hub.delay.lock().expect("the delays");
            d.insert((b, a), 300_000_000);
            d.insert((a, b), 25_000_000);
        }
        let mut sims = Vec::new();
        for i in 0..2 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, balls);
            let replica: Box<dyn Replica> = if i == 0 && threaded {
                Box::new(
                    crate::world::ball_pit_threaded(world, &members, me, RATE, clock.clone(), runner())
                        .expect("a replica"),
                )
            } else {
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica")
            };
            let slot = Arc::new(FrameSlot::new());
            let hands: Arc<dyn pe_seams::HandFeed> =
                if i == 0 { Arc::new(StillHands([-0.5, 1.0, -0.4])) } else { Arc::new(SweepHands::until(still)) };
            let budget = Budget::with_share(RATE, 0.0).with_fixed_cost(Duration::from_millis(1));
            let mut sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), budget)
                .with_coalesce_window(Duration::ZERO)
                .with_local(me, keys.nonce(i, 0), hands)
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_stamp_lead(None);
            if i == 0 {
                sim = sim.with_inline_budget_of(Duration::ZERO);
            }
            sims.push((sim, slot));
        }
        let period = Duration::from_secs(1) / RATE.hz();
        let start = std::time::Instant::now();
        let (mut busy, mut quiet) = (Vec::new(), Vec::new());
        for f in 1..=frames {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            let running = sims[0].0.replica.rerun_status().under_way;
            let t = std::time::Instant::now();
            sims[0].0.tick(now).expect("ticked");
            let took = t.elapsed();
            if running || sims[0].0.replica.rerun_status().under_way {
                busy.push(took);
            } else {
                quiet.push(took);
            }
            sims[1].0.tick(now);
            // Paced at the rate: the job's own thread gets the wall time a session would give it.
            if let Some(wait) =
                (start + period * u32::try_from(f).expect("frames")).checked_duration_since(std::time::Instant::now())
            {
                std::thread::sleep(wait);
            }
        }
        let routing = sims[0].0.replica.resim_report().routing;
        let line_of = |name: &str, v: &mut Vec<Duration>| {
            v.sort();
            let ms = |d: Duration| d.as_secs_f64() * 1e3;
            let n = v.len();
            if n == 0 {
                return format!("{name}: no ticks");
            }
            let mean = v.iter().sum::<Duration>() / u32::try_from(n).expect("ticks");
            format!(
                "{name}: {n} ticks, mean {:.2} ms, p95 {:.2} ms, max {:.2} ms",
                ms(mean),
                ms(v[(n * 95 / 100).min(n - 1)]),
                ms(v[n - 1])
            )
        };
        println!(
            "MEASURED {balls} balls, {frames} frames, re-runs {}: {}; {}; deferred {}, swaps {}, swap max {:.2} ms",
            if threaded { "each on its own thread" } else { "on the simulation thread" },
            line_of("while a job ran", &mut busy),
            line_of("otherwise", &mut quiet),
            routing.deferred,
            routing.swaps,
            routing.swap_ns_max as f64 / 1e6
        );
    }

    /// Stamp-ahead's acceptance (@item:primordial-engine/pe-app-stamps-a-slow-member-s-entries-ahead-by-i; app.md
    /// 3.2): B's messages reach A `lo_ms..=hi_ms` late (uniform, delivered in arrival order), A's reach B in 25 ms;
    /// B's closed hands sweep the balls and B makes an edit every 10 frames, with M1's stamp-ahead settings. Returns
    /// B's lead at the end, B's entries voided as late over the whole run (@design-reviewer counted none there
    /// either), the share of ticks past 6 s at which A's view was at the present, both final frames, and the edits B
    /// made.
    /// The run's lead, late voids, current share, final frames and edits, the most any member's re-run backstop
    /// counted (`SimStats::rerun_stranded`, `rerun_fold_fallbacks` and `rerun_stranded_alone` together; 0 here,
    /// as a bug for the first two and to look at for the last), and the frame signatures (M2 F1): the fewest any
    /// member passed to agreement, and the most any member's three signature counts add to (`SimStats::sig_unrecorded`,
    /// `sig_dropped`, `sig_wrong_set`; 0 in an ordinary run).
    #[allow(clippy::type_complexity)]
    fn a_slow_member_run(
        lo_ms: i64,
        hi_ms: i64,
        stamp_ahead: bool,
    ) -> (u64, usize, f64, [u64; 2], u64, u64, (u64, u64)) {
        use crate::api::{Facts, Ports};
        use pe_agree::Node;
        use pe_api::queue::Submission;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        use pe_seams::{Pos, VoidReason};
        use pe_world::edit::{Actor, Op, Target, Transaction};
        const FRAMES: u64 = 720;
        // (M2 F1c, @fable-reviewer's ask) A replay-cost probe of this run's own, on both replicas, so the run reports the
        // roots its re-steps took (now at signature frames). Never the process's armed one, which every later replica
        // in the test binary would take (@neon-reviewer's H2 on F1c).
        let probe = pe_replica::costs::probe();
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let (a, b) = (keys.key(0), keys.key(1));
        hub.jitter.lock().expect("the jitter").insert((b, a), (lo_ms * 1_000_000, hi_ms * 1_000_000));
        hub.delay.lock().expect("the delays").insert((a, b), 25_000_000);
        let mut sims = Vec::new();
        let mut b_ports = None;
        for i in 0..2 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
            let replica: Box<dyn Replica> = Box::new(
                crate::world::ball_pit_replica(world, &members, me, RATE, clock.clone(), runner())
                    .expect("a replica")
                    .with_cost_probe(probe.clone()),
            );
            let slot = Arc::new(FrameSlot::new());
            let log = Arc::new(std::sync::Mutex::new(Vec::new()));
            let hands: Arc<dyn pe_seams::HandFeed> = if i == 0 {
                Arc::new(StillHands([-0.5, 1.0, -0.4]))
            } else {
                Arc::new(SweepHands::until(HostTime(i64::MAX)))
            };
            let ports = (i == 1).then(|| {
                let snapshot = crate::api::snapshot_of(&*replica).expect("a pe-world replica");
                let facts = Facts { world_name: "Pit".into(), line, rate: RATE, me: Some(me) };
                Ports::new(snapshot, facts, || {})
            });
            let mut sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), hands)
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_event_log(log.clone());
            if let Some(p) = &ports {
                sim = sim.with_api(p.clone());
            }
            // The product's lead is the world's fixed input delay (app.md 3.2). These runs measure the adaptive
            // controller that rule replaced, whose code stays until v0.1.3, so they set it explicitly.
            if stamp_ahead {
                sim = sim.with_stamp_lead(Some(crate::stamp::StampLead::new(crate::stamp::LeadConfig::m1(RATE))));
            }
            if i == 1 && !stamp_ahead {
                sim = sim.with_stamp_lead(None);
            }
            b_ports = b_ports.or(ports);
            sims.push((sim, slot, log));
        }
        let ports = b_ports.expect("B's ports");
        let (mut current, mut counted) = (0u64, 0u64);
        for f in 1..=FRAMES {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            if f % 10 == 0 {
                let create = Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] };
                let tx = Transaction {
                    inline: vec![],
                    actor: Actor::Person,
                    label: None,
                    preconditions: vec![],
                    ops: vec![create],
                    blobs: vec![],
                };
                ports.queue.submit(Submission { tx, base: 1 }).expect("room in the queue");
            }
            sims[0].0.tick(now);
            sims[1].0.tick(now);
            if f > 360 {
                counted += 1;
                current += u64::from(sims[0].1.newest().is_some_and(|v| v.frame == Frame(f + 1)));
            }
        }
        let late = sims
            .iter()
            .map(|(_, _, log)| {
                let log = log.lock().expect("the log");
                let late = |e: &&AgreeEvent| {
                    matches!(e, AgreeEvent::Voided { author, reason: VoidReason::Late, .. } if *author == b)
                };
                log.iter().filter(late).count()
            })
            .max()
            .unwrap_or(0);
        // SimStats counts every void the events carry, by author (K4's R3'; the control voids B's entries).
        for (i, (sim, _, log)) in sims.iter().enumerate() {
            let me = keys.key(i);
            let log = log.lock().expect("the log");
            let of = |mine: bool| {
                let voids =
                    log.iter().filter(|e| matches!(e, AgreeEvent::Voided { author, .. } if (*author == me) == mine));
                voids.count() as u64
            };
            let st = sim.stats();
            assert_eq!((st.voided_own, st.voided_others), (of(true), of(false)), "machine {i}'s voids");
        }
        let fin = |i: usize| sims[i].1.newest().and_then(|v| v.final_frame).map_or(0, |f| f.0);
        let lead = sims[1].0.stats().lead;
        let backstop = (sims.iter())
            .map(|(sim, _, _)| {
                sim.stats().rerun_stranded + sim.stats().rerun_fold_fallbacks + sim.stats().rerun_stranded_alone
            })
            .max();
        let edits = sims[1].0.stats().edits;
        for (i, (sim, _, _)) in sims.iter().enumerate() {
            let st = sim.stats();
            println!(
                "MEASURED frame_sigs slow member {lo_ms}-{hi_ms} ms, machine {i}: signed {}, unrecorded {}, dropped {}, wrong_set {}",
                st.sig_signed, st.sig_unrecorded, st.sig_dropped, st.sig_wrong_set
            );
        }
        let costs = probe.lock().unwrap_or_else(std::sync::PoisonError::into_inner).summary();
        println!(
            "MEASURED frame_sigs slow member {lo_ms}-{hi_ms} ms: roots taken in re-steps {} over {} replays (both machines)",
            costs.roots_replayed, costs.replays
        );
        let signed = (sims.iter()).map(|(sim, _, _)| sim.stats().sig_signed).min().unwrap_or(0);
        let counts = (sims.iter())
            .map(|(sim, _, _)| sim.stats().sig_unrecorded + sim.stats().sig_dropped + sim.stats().sig_wrong_set)
            .max()
            .unwrap_or(0);
        (lead, late, current as f64 / counted as f64, [fin(0), fin(1)], edits, backstop.unwrap_or(0), (signed, counts))
    }

    /// The acceptance on a fixed 1.2 s link: B's lead settles at the excess (72 - 6 + 3 = 69 frames, give or take the
    /// p95's rounding), none of B's entries, hands or edits, is voided as late, from the start, A's view stays at the
    /// present, and both members keep finalizing.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "12 s of two members in the ball pit: release (--include-ignored)")]
    fn a_slow_member_stamps_ahead_and_none_of_its_entries_is_void_on_a_fixed_link() {
        let (lead, late, current, fin, edits, backstop, (signed, sig_counts)) = a_slow_member_run(1200, 1200, true);
        assert_eq!(backstop, 0, "a re-run backstop fired");
        // M2 F1 (@fable-reviewer's F1c 3): an ordinary two-member run signs, and no signature frame of either member
        // goes unrecorded, is dropped for want of a root, or has its set root refused.
        assert!(signed > 0, "each member passed frame signatures to agreement");
        assert_eq!(sig_counts, 0, "a member's signature counts");
        println!(
            "fixed 1.2 s: lead {lead}, late voids {late}, A at present {current:.3}, finals {fin:?}, edits {edits}"
        );
        assert!((66..=72).contains(&lead), "B's lead {lead}");
        assert_eq!(late, 0, "B's entries voided as late");
        assert!(current >= 0.9, "A's view at the present on {current:.3} of the ticks");
        // Still finalizing past the first 6 s: cuts that name stamped-ahead entries become final. A's final frame
        // trails by about 3.6 s here (B's votes take 1.2 s each way round), which the acceptance doesn't bound.
        assert!(fin.iter().all(|&f| f > 360), "final frames {fin:?}");
        assert!(edits >= 70, "B's edits {edits}");
    }

    /// The acceptance on a jittered 0.9-1.5 s link: the lead follows the p95, so nothing of B's is voided as late.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "12 s of two members in the ball pit: release (--include-ignored)")]
    fn a_slow_member_stamps_ahead_and_none_of_its_entries_is_void_on_a_jittered_link() {
        let (lead, late, current, fin, edits, backstop, _) = a_slow_member_run(900, 1500, true);
        assert_eq!(backstop, 0, "a re-run backstop fired");
        println!("0.9-1.5 s: lead {lead}, late voids {late}, A at present {current:.3}, finals {fin:?}, edits {edits}");
        assert!((70..=93).contains(&lead), "B's lead {lead}");
        assert_eq!(late, 0, "B's entries voided as late");
        assert!(current >= 0.8, "A's view at the present on {current:.3} of the ticks");
        assert!(fin.iter().all(|&f| f > 360), "final frames {fin:?}");
        assert!(edits >= 70, "B's edits {edits}");
    }

    // ---- outages on scripted time (@item:primordial-engine/pe-app-a-scripted-clock-hub-dark-window-test-of-s) ----

    /// What `outage_run` saw of each member, A first.
    #[derive(Debug)]
    struct OutageSeen {
        /// Stamp-ahead's largest lead over the run and its lead at the end, in frames.
        largest_lead: [u64; 2],
        lead_at_end: [u64; 2],
        /// The last frame at which each member's lead was over 12, if it ever was.
        last_over_12: [Option<u64>; 2],
        /// Entries voided, by the most any one member counted.
        voids: usize,
        /// Frames between each member's final frame and the present at the end.
        final_behind: [u64; 2],
        backlog_final: Option<[bool; 2]>,
        faults_or_pauses: usize,
    }

    /// Two members of a small ball pit over the test Hub on scripted host time, so the machine's load can't move what
    /// they see (the net tests' outages run in real time): both sweep their hands, two hand entries a frame each, 25 ms
    /// apart each way, for `frames` frames. `dark` darkens both directions over [from, until) seconds; `slow` makes
    /// B's messages to A `ms` later over [from, until) seconds, as a machine re-stepping a backlog sends its entries
    /// late; `outage_silence_s` replaces pe-agree's outage mark (0.3 s) on both members. Both links are first in,
    /// first out (@design-reviewer's L1 on c655b845): what B sends once the late stretch ends waits behind what it sent
    /// late, so its lateness ramps down, as from a real late sender or queue.
    ///
    /// What these runs don't cover (@design-reviewer), so they don't replace net.rs's real-time outage
    /// tests: a loaded receiver's lateness (main 01c77bfa samples at the network's arrival for that), and entries sent
    /// just after a dark window queueing behind its flush on the same stream (here each arrives at its own delay; a
    /// link rate in bytes a second would model it).
    fn outage_run(
        frames: u64,
        dark: Option<(f64, f64)>,
        slow: Option<(f64, f64, i64)>,
        outage_silence_s: Option<f64>,
    ) -> OutageSeen {
        use pe_agree::Node;
        use pe_api::queue::{Receipt, Submission};
        use pe_seams::Pos;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        use pe_seams::world_api::Status;
        use pe_world::edit::{Actor, Op, Target, Transaction};
        const LINK_NS: i64 = 25_000_000;
        let ns = |s: f64| (s * 1e9) as i64;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let (a, b) = (keys.key(0), keys.key(1));
        hub.delay.lock().expect("the delays").extend([((a, b), LINK_NS), ((b, a), LINK_NS)]);
        hub.in_order.lock().expect("the in-order links").extend([((a, b), 0), ((b, a), 0)]);
        if let Some((from, until)) = dark {
            let w = (ns(from), ns(until));
            hub.dark.lock().expect("the dark windows").extend([((a, b), w), ((b, a), w)]);
        }
        let edit_at = dark.and_then(|(from, until)| (until > from + 3.0).then_some(ns(from + 3.0)));
        let mut sims = Vec::new();
        let mut ports = Vec::new();
        for i in 0..2 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let mut config = crate::genesis::world_node(line, members.clone(), genesis);
            if let Some(s) = outage_silence_s {
                config.outage_silence_s = s;
            }
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let slot = Arc::new(FrameSlot::new());
            let log = Arc::new(std::sync::Mutex::new(Vec::new()));
            // The adaptive controller the world's fixed input delay replaced (app.md 3.2), set explicitly: these
            // runs measure its rises and drains, and its code stays until v0.1.3. Model the frame cost as well as the
            // clock, so replay gets the same keep-up cap in every run.
            let budget = Budget::new(RATE).with_fixed_cost(Duration::from_millis(1));
            let mut sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), budget)
                .with_local(me, keys.nonce(i, 0), Arc::new(SweepHands::until(HostTime(i64::MAX))))
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_event_log(log.clone())
                .with_stamp_lead(Some(crate::stamp::StampLead::new(crate::stamp::LeadConfig::m1(RATE))));
            if edit_at.is_some() {
                let port = sim.ports("Pit", || {}).expect("the local API");
                sim = sim.with_api(port.clone());
                ports.push(port);
            }
            sims.push((sim, slot, log));
        }
        let mut last_over_12 = [None; 2];
        let mut tickets = Vec::new();
        let mut edits = [None; 2];
        // (M2 F6) The frame the blackout ended at: its backlog is final once a member's settled frame passes it plus
        // the stamp-ahead lead bound (12), since every entry signed by then is stamped below that (no final cut any
        // more to name the heads).
        let mut blackout_end = None;
        for f in 1..=frames {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            if let Some((_, until)) = dark
                && now.0 >= ns(until)
                && blackout_end.is_none()
            {
                blackout_end = Some(f);
            }
            if edit_at.is_some_and(|at| now.0 >= at) && tickets.is_empty() {
                for port in &ports {
                    let tx = Transaction {
                        inline: vec![],
                        actor: Actor::Person,
                        label: None,
                        preconditions: vec![],
                        ops: vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }],
                        blobs: vec![],
                    };
                    tickets.push(Some(port.queue.submit(Submission { tx, base: f }).expect("room in the API queue")));
                }
            }
            if let Some((from, until, ms)) = slow {
                let d = if (ns(from)..ns(until)).contains(&now.0) { LINK_NS + ms * 1_000_000 } else { LINK_NS };
                hub.delay.lock().expect("the delays").insert((b, a), d);
            }
            for (i, (sim, _, _)) in sims.iter_mut().enumerate() {
                sim.tick(now);
                if sim.stats().lead > 12 {
                    last_over_12[i] = Some(f);
                }
            }
            for (i, (port, pending)) in ports.iter().zip(&mut tickets).enumerate() {
                let Some(ticket) = *pending else { continue };
                match port.queue.receipt(ticket, Instant::now()) {
                    Some(Receipt::Submitted { change, .. }) => {
                        edits[i] = Some(change);
                        *pending = None;
                    }
                    Some(other) => panic!("member {i}'s blackout edit was not submitted: {other:?}"),
                    None => assert!(
                        edit_at.is_some_and(|at| now.0 < at + ns(1.0)),
                        "member {i}'s blackout edit was still pending after one simulated second"
                    ),
                }
            }
        }
        for (i, port) in ports.iter().enumerate() {
            for (j, change) in edits.iter().enumerate() {
                let change = change.expect("the edit was submitted during the blackout");
                let fate = port.log.get(change);
                // The member's own log confirms its edit. The remote log can still show Accepted after both
                // final cuts cover the blackout-end heads, which include these submitted edits.
                let applied = |status| status == Status::Settled || (i != j && status == Status::Accepted);
                assert!(
                    fate.as_ref().is_some_and(|f| {
                        applied(f.status) && matches!(f.outcome, Some(pe_seams::Outcome::Applied { .. }))
                    }),
                    "member {i}: member {j}'s blackout edit was not applied: {fate:?}"
                );
            }
        }
        let voids = |log: &Arc<std::sync::Mutex<Vec<AgreeEvent>>>| {
            log.lock().expect("the log").iter().filter(|e| matches!(e, AgreeEvent::Voided { .. })).count()
        };
        let stat = |g: fn(&SimStats) -> u64| [g(sims[0].0.stats()), g(sims[1].0.stats())];
        let behind =
            |i: usize| (frames + 1).saturating_sub(sims[i].1.newest().and_then(|v| v.final_frame).map_or(0, |x| x.0));
        OutageSeen {
            largest_lead: stat(|s| s.largest_lead),
            lead_at_end: stat(|s| s.lead),
            last_over_12,
            voids: sims.iter().map(|(_, _, log)| voids(log)).max().unwrap_or(0),
            final_behind: [behind(0), behind(1)],
            backlog_final: blackout_end
                .map(|end| std::array::from_fn(|i| sims[i].0.settled_frame().is_some_and(|h| h.0 > end + 12))),
            faults_or_pauses: sims
                .iter()
                .map(|(_, _, log)| {
                    log.lock()
                        .expect("the log")
                        .iter()
                        .filter(|e| matches!(e, AgreeEvent::Fault(_) | AgreeEvent::Paused { .. }))
                        .count()
                })
                .sum(),
        }
    }

    /// A 0.5 s dropout and a 10 s blackout, both ways, on scripted time: neither member's stamp-ahead lead rises past
    /// 12 frames (the net tests' bound), finality comes back to the present, and nothing is voided. The deterministic
    /// form of net.rs's outage tests, which machine load moves (@item:primordial-engine/pe-app-s-outage-tests-the-
    /// stamp-ahead-lead-bound). For the 10 s blackout, both API edits and the remaining blackout backlog must
    /// also become final on both sides.
    /// (M2 F6, @neon-reviewer's Medium) A take is bounded by the live frame, never agreement's settled frame: with h
    /// held at 100 by a silent member and the desync at 240, the take asks at or below the live 600 at once; it waits
    /// only while the live frame is below the desync's.
    #[test]
    fn a_take_s_bound_is_the_live_frame_whatever_h_says() {
        assert_eq!(super::take_bound(Frame(600), Some(Frame(240))), Some(Frame(600)));
        assert_eq!(super::take_bound(Frame(600), None), Some(Frame(600)));
        assert_eq!(super::take_bound(Frame(200), Some(Frame(240))), None, "waits below the desync's frame");
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "seconds of two members in the ball pit: release (--include-ignored)")]
    fn an_outage_on_scripted_time_leaves_both_stamp_leads_at_or_near_0() {
        for (dark_s, frames) in [(0.5, 9 * 60), (10.0, 25 * 60)] {
            let seen = outage_run(frames, Some((3.0, 3.0 + dark_s)), None, None);
            println!("dark {dark_s} s: {seen:?}");
            for i in 0..2 {
                assert!(seen.largest_lead[i] <= 12, "dark {dark_s} s, member {i}: {seen:?}");
                assert!(seen.final_behind[i] <= 120, "dark {dark_s} s, member {i}'s finality didn't return: {seen:?}");
            }
            assert_eq!(seen.voids, 0, "dark {dark_s} s: {seen:?}");
            assert_eq!(seen.faults_or_pauses, 0, "dark {dark_s} s: {seen:?}");
            assert_eq!(seen.backlog_final, Some([true; 2]), "dark {dark_s} s: {seen:?}");
        }
    }

    /// The control: with pe-agree's outage mark at 1 s, as before @coordinator-opus, a 0.5 s dropout's
    /// backlog is sampled as lateness and raises a lead past 12, so the test above bites. [V, release] Both leads 24,
    /// still 13-14 at the end, 5.5 s later (the old 1 s mark left 20-23 after a 0.3 s blackout in real time).
    #[test]
    #[cfg_attr(debug_assertions, ignore = "seconds of two members in the ball pit: release (--include-ignored)")]
    fn without_the_outage_mark_a_dropout_raises_a_stamp_lead() {
        let seen = outage_run(9 * 60, Some((3.0, 3.5)), None, Some(1.0));
        println!("dark 0.5 s, mark 1 s: {seen:?}");
        assert!(seen.largest_lead.iter().any(|&l| l > 12), "{seen:?}");
    }

    /// What one member of [`dark_member_run_at`] shows at the end (its voids: none since P2-1, 560 as `Late` before).
    #[derive(Debug)]
    struct DarkSeen {
        /// Its published final frame.
        final_frame: u64,
        diverged: u64,
        damaged: u64,
        rung_failures: u64,
        voids: usize,
        /// The replica's backstop counts ([`SimStats::rerun_stranded`] and the rest): 0 here; nonzero stranded or
        /// fold fallbacks is a bug, nonzero stranded alone is to look at.
        stranded: u64,
        fold_fallbacks: u64,
        stranded_alone: u64,
        /// Its re-runs' catch-up readings (replica.md, P5): stalls, and samples taken with the copy at the cap (the live
        /// frame, trailing the present); printed, not asserted.
        stalls: u64,
        capped: u64,
        /// Changes reported below the replica's tail (`RerunStatus::horizon_violations`): 0, or a bug.
        horizon_violations: u64,
        /// (M2 F1) Frame signatures passed to agreement, then the three signature counts (`SimStats::sig_*`):
        /// reported here, not asserted, since a dark member is no ordinary run (@fable-reviewer's F1c 3).
        sigs: [u64; 4],
    }

    /// Three members of the ball pit on scripted time, 25 ms apart each way: member 2 is dark both ways over
    /// [`dark.0`, `dark.1`) seconds while it keeps sweeping its hands, with pe-agree's `keep_s` set to `keep_s`.
    /// What each member shows after `frames` frames. Each member's stepping budget measures `cost` a frame when given
    /// (a slow machine: fewer frames a tick, so the others' cuts lag member 2's entries), its wall time otherwise.
    fn dark_member_run_at(keep_s: f64, dark: (f64, f64), frames: u64, cost: Option<Duration>) -> Vec<DarkSeen> {
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        const LINK_NS: i64 = 25_000_000;
        let ns = |s: f64| (s * 1e9) as i64;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(13, 3);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let k: Vec<MemberKey> = (0..3).map(|i| keys.key(i)).collect();
        for a in 0..3 {
            for b in (0..3).filter(|&b| b != a) {
                hub.delay.lock().expect("the delays").insert((k[a], k[b]), LINK_NS);
                hub.in_order.lock().expect("the in-order links").insert((k[a], k[b]), 0);
            }
        }
        let w = (ns(dark.0), ns(dark.1));
        for a in 0..2 {
            hub.dark.lock().expect("the dark windows").extend([((k[a], k[2]), w), ((k[2], k[a]), w)]);
        }
        let mut sims = Vec::new();
        for i in 0..3 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let mut config = crate::genesis::world_node(line, members.clone(), genesis);
            config.keep_s = keep_s;
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let slot = Arc::new(FrameSlot::new());
            let log = Arc::new(std::sync::Mutex::new(Vec::new()));
            let budget = cost.map_or(Budget::new(RATE), |c| Budget::new(RATE).with_fixed_cost(c));
            let sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), budget)
                .with_local(me, keys.nonce(i, 0), Arc::new(SweepHands::until(HostTime(i64::MAX))))
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_event_log(log.clone())
                .with_diverge(pe_diverge::Config::default(), None)
                .expect("pe-diverge");
            sims.push((sim, slot, log));
        }
        for f in 1..=frames {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            for (sim, _, _) in sims.iter_mut() {
                sim.tick(now);
            }
        }
        sims.iter()
            .map(|(sim, slot, log)| {
                let d = sim.diverge_counters().expect("pe-diverge");
                let voids =
                    log.lock().expect("the log").iter().filter(|e| matches!(e, AgreeEvent::Voided { .. })).count();
                let reruns = sim.replica.rerun_status();
                DarkSeen {
                    final_frame: slot.newest().and_then(|v| v.final_frame).map_or(0, |f| f.0),
                    diverged: d.desyncs,
                    damaged: d.takes,
                    rung_failures: d.rung_failures,
                    voids,
                    stranded: reruns.stranded,
                    fold_fallbacks: reruns.fold_fallbacks,
                    stranded_alone: reruns.stranded_alone,
                    stalls: reruns.stalls,
                    capped: reruns.capped,
                    horizon_violations: reruns.horizon_violations,
                    sigs: {
                        let st = sim.stats();
                        [st.sig_signed, st.sig_unrecorded, st.sig_dropped, st.sig_wrong_set]
                    },
                }
            })
            .collect()
    }

    /// What's wrong with a [`dark_member_run_at`]'s outcome, if anything. Every member's finality should reach the
    /// present (within the cut lag), with no divergence, no failed rung and no void; only member 2 may be damaged, once
    /// (more than `keep_s` behind its final cut, it imports at rung 2).
    fn dark_member_faults(keep_s: f64, dark: (f64, f64), frames: u64) -> Vec<String> {
        dark_member_faults_at(keep_s, dark, frames, None)
    }

    /// [`dark_member_faults`] on [`dark_member_run_at`].
    fn dark_member_faults_at(keep_s: f64, dark: (f64, f64), frames: u64, cost: Option<Duration>) -> Vec<String> {
        let seen = dark_member_run_at(keep_s, dark, frames, cost);
        println!("keep_s {keep_s}, dark {dark:?}, cost {cost:?}: {seen:?}");
        let mut out = Vec::new();
        for (i, m) in seen.iter().enumerate() {
            println!("member {i}: re-run stalls {}, capped samples {}", m.stalls, m.capped);
            let [signed, unrecorded, dropped, wrong_set] = m.sigs;
            println!(
                "MEASURED frame_sigs dark {dark:?} keep_s {keep_s}, member {i}: signed {signed}, unrecorded {unrecorded}, dropped {dropped}, wrong_set {wrong_set}"
            );
            let at = format!("keep_s {keep_s}, dark {dark:?}, member {i}: {m:?}");
            if m.final_frame + 60 < frames {
                out.push(format!("{at}: finality didn't reach the present"));
            }
            if (m.diverged, m.rung_failures, m.voids) != (0, 0, 0) || m.damaged > u64::from(i == 2) {
                out.push(format!("{at}: diverged, failed a rung, voided or damaged"));
            }
            if (m.stranded, m.fold_fallbacks, m.stranded_alone) != (0, 0, 0) {
                out.push(format!("{at}: a re-run backstop fired (a stranded cut or a fold fallback)"));
            }
            if m.horizon_violations != 0 {
                out.push(format!("{at}: a change came below the replica's tail"));
            }
        }
        out
    }

    // ---- v0.1.3 P2-4: delivery over lossy links (design note 7, test 2) ----

    /// What [`lossy_link_run`] saw of each member.
    #[derive(Debug)]
    struct LossySeen {
        final_frame: u64,
        /// While the links were lossy: how far its final frame trailed the present, the largest and the 95th
        /// percentile over every frame, in seconds (design note 8's "finality's trail behind the present").
        trail_max_s: f64,
        trail_p95_s: f64,
        /// Per chain (by author index), how many entries its final log holds, and whether their seqs run from 1 with
        /// no gap up to a seq this member's final cut includes.
        final_seqs: Vec<(usize, u64, bool)>,
        /// Entries of its final log at a frame other than their stamp.
        off_stamp: usize,
        voids: usize,
        root_splits: u64,
        diverged: u64,
        damaged: u64,
        rung_failures: u64,
        /// The replica's re-run backstop counts (`SimStats::rerun_stranded`, `rerun_fold_fallbacks`,
        /// `rerun_stranded_alone`): 0 here; the first two nonzero is a bug, the last is to look at.
        backstop: [u64; 3],
    }

    /// Two members of the ball pit on scripted time, sweeping their hands to the end (`secs`), on links that lose 10 %
    /// of messages, duplicate 5 %, reorder within 200 ms (a 25-225 ms jittered delay) and add 1 s to what is sent in the
    /// first second of every 10 (v0.1.3 design note 7, test 2), until `heal_s`; after it every link is a plain 25 ms. Each node spills
    /// (P2-8, on SimFs), so at the end each member's whole final log is read back, from memory and the spill: a late
    /// entry is final at its stamp below frames already final, so the log can't be read frame by frame as it goes.
    /// Returns what each member saw, whether the members' final logs are the same, and whether the final cut's agreed
    /// root equals an oracle's: a fresh replica stepped from genesis over the final log of the member whose final cut is
    /// the lower, then finalized at that cut.
    fn lossy_link_run(heal_s: f64, secs: u64, seed: u64) -> (Vec<LossySeen>, bool, Option<(Frame, bool)>) {
        lossy_link_run_with(LossyLinks::DESIGN, heal_s, secs, seed)
    }

    /// One link profile of [`lossy_link_run_with`], each way.
    #[derive(Clone, Copy, Debug)]
    struct LossyLinks {
        /// Lost and duplicated, per mille.
        loss_dup: (u64, u64),
        /// The one-way delay's range, ns (a fixed 25 ms when both ends are equal).
        jitter: (i64, i64),
        /// A 1 s spike in the first second of every 10.
        spikes: bool,
        /// Loss and duplication on this lane only (every lane if none).
        lane: Option<Lane>,
    }

    impl LossyLinks {
        /// The design note's test 2.
        const DESIGN: LossyLinks =
            LossyLinks { loss_dup: (100, 50), jitter: (25_000_000, 225_000_000), spikes: true, lane: None };
        const CLEAN: LossyLinks =
            LossyLinks { loss_dup: (0, 0), jitter: (25_000_000, 25_000_000), spikes: false, lane: None };
    }

    /// The lossy runs' fixed cost of a frame ([`Budget::with_fixed_cost`]), so the machine's load can't move a run. At
    /// 300 us member 0's final cut ends ahead of member 1's (7182 against 7176 on main f7fca2462, as 200-400 us do), so
    /// the oracle replays member 1's cut: the case an oracle of member 0's alone skipped.
    const LOSSY_FRAME_COST: Duration = Duration::from_micros(300);

    /// [`lossy_link_run`] on `links` until `heal_s`.
    fn lossy_link_run_with(
        links: LossyLinks,
        heal_s: f64,
        secs: u64,
        seed: u64,
    ) -> (Vec<LossySeen>, bool, Option<(Frame, bool)>) {
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        let ns = |s: f64| (s * 1e9) as i64;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(seed, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        hub.sent.store(seed, Ordering::SeqCst);
        let k = [keys.key(0), keys.key(1)];
        for (a, b) in [(0, 1), (1, 0)] {
            hub.jitter.lock().expect("the jitter").insert((k[a], k[b]), links.jitter);
            hub.loss_dup.lock().expect("the losses").insert((k[a], k[b]), links.loss_dup);
            *hub.loss_lane.lock().expect("the loss lane") = links.lane;
            if links.spikes {
                hub.spike.lock().expect("the spikes").insert((k[a], k[b]), (ns(10.0), ns(1.0), ns(1.0)));
            }
        }
        let world = || pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
        let mut sims = Vec::new();
        for i in 0..2 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let spill = pe_agree::spill::Spill::create(
                pe_agree::store::SimFs::new(),
                std::path::Path::new("spill"),
                pe_agree::spill::DEFAULT_CAP_BYTES,
            )
            .expect("a spill");
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0))
                .with_spill(Box::new(spill));
            let replica =
                crate::world::ball_pit(world(), &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let log = Arc::new(std::sync::Mutex::new(Vec::new()));
            // The stepping budget at a fixed cost a frame, not the measured wall time: a measured budget makes how far
            // each tick steps, and so when each vote goes, depend on the machine's load, and the run with it.
            let budget = Budget::new(RATE).with_fixed_cost(LOSSY_FRAME_COST);
            let sim = Sim::new(Box::new(node), replica, clock.clone(), Arc::new(FrameSlot::new()), budget)
                .with_local(me, keys.nonce(i, 0), Arc::new(SweepHands::until(HostTime(i64::MAX))))
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_event_log(log.clone())
                .with_diverge(pe_diverge::Config::default(), None)
                .expect("pe-diverge");
            sims.push((sim, log));
        }
        let frames = secs * RATE.hz() as u64;
        let heal = (heal_s * RATE.hz() as f64) as u64;
        let mut trails: [Vec<u64>; 2] = [Vec::new(), Vec::new()];
        for f in 1..=frames {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            if f == heal {
                hub.jitter.lock().expect("the jitter").clear();
                hub.loss_dup.lock().expect("the losses").clear();
                hub.spike.lock().expect("the spikes").clear();
                hub.delay.lock().expect("the delays").extend([((k[0], k[1]), 25_000_000), ((k[1], k[0]), 25_000_000)]);
            }
            for (i, (sim, _)) in sims.iter_mut().enumerate() {
                sim.tick(now);
                if f < heal {
                    trails[i].push(f.saturating_sub(sim.agree.horizon().map_or(0, |h| h.0)));
                }
            }
        }
        let hz = RATE.hz() as f64;
        let trail = |i: usize| {
            let mut t = trails[i].clone();
            t.sort_unstable();
            let p95 = t.get(t.len() * 95 / 100).copied().unwrap_or(0);
            (t.last().copied().unwrap_or(0) as f64 / hz, p95 as f64 / hz)
        };
        // Each member's settled log below the lower settled frame of the two (M2 F6: h, no final cut any more), frame
        // by frame, from memory or the spill.
        let low = sims.iter().map(|(sim, _)| sim.agree.horizon().map_or(0, |h| h.0)).min().unwrap_or(0);
        let logs: Vec<Vec<Vec<pe_seams::SignedEntry>>> = sims
            .iter()
            .map(|(sim, _)| {
                (0..low)
                    .map(|f| {
                        let f = Frame(f);
                        sim.agree
                            .entries_at(f)
                            .map(<[_]>::to_vec)
                            .or_else(|| sim.agree.entries_spilled(f))
                            .expect("a final frame in memory or the spill")
                    })
                    .collect()
            })
            .collect();
        let ids = |log: &Vec<Vec<pe_seams::SignedEntry>>| -> Vec<Vec<pe_seams::EntryRef>> {
            log.iter().map(|v| v.iter().map(|e| e.id()).collect()).collect()
        };
        let same_logs = ids(&logs[0]) == ids(&logs[1]);
        // The oracle (M2 F6, no final cut to replay to): a fresh replica stepped from genesis over member 0's settled
        // log has member 0's live root at a grid frame below the lower settled frame. Signed points aren't the
        // oracle: on lossy links a signature covers the set at signing, and late entries change it after [V: the two
        // members' signed points agreed at 18 of 104 common frames here].
        let at = (low / 120).saturating_sub(1) * 120;
        let oracle = (at > 0).then(|| {
            let mut fresh = crate::world::ball_pit(world(), &members, keys.key(0), RATE, clock.clone(), runner())
                .expect("a replica");
            let mut source = FinalLog { low: Frame(low), frames: logs[0].clone() };
            fresh.set_budget(Duration::from_secs(3_600));
            for _ in 0..1_000 {
                let _ = fresh.advance(Frame(low), &mut source);
            }
            let replayed = fresh.root_at(Frame(at), &mut source).ok();
            let s0 = &mut sims[0].0;
            let live = s0.replica.root_at(Frame(at), &mut *s0.agree).ok();
            println!("oracle at {at}: live {live:?}, replayed {replayed:?}");
            (Frame(at), live.is_some() && live == replayed)
        });
        let author = |key: MemberKey| (0..2).find(|&i| keys.key(i) == key).expect("a member");
        let seen = sims
            .iter()
            .enumerate()
            .map(|(i, (sim, log))| {
                let d = sim.diverge_counters().expect("pe-diverge");
                let voids =
                    log.lock().expect("the log").iter().filter(|e| matches!(e, AgreeEvent::Voided { .. })).count();
                let mut seqs: BTreeMap<(MemberKey, pe_seams::ChainId), Vec<u64>> = BTreeMap::new();
                let mut off_stamp = 0;
                for (f, v) in logs[i].iter().enumerate() {
                    for e in v {
                        seqs.entry((e.entry.author, e.entry.chain)).or_default().push(e.entry.seq);
                        off_stamp += usize::from(e.entry.stamp.0 != f as u64);
                    }
                }
                // Gap-free from 1 (M2 F6: settled, since the log is read below the lower settled frame).
                let final_seqs = seqs
                    .iter()
                    .map(|((a, chain), v)| {
                        let mut v = v.clone();
                        v.sort_unstable();
                        let _ = chain;
                        let whole = v.iter().enumerate().all(|(n, &q)| q == n as u64 + 1);
                        (author(*a), v.len() as u64, whole)
                    })
                    .collect();
                LossySeen {
                    final_frame: sim.agree.horizon().map_or(0, |h| h.0),
                    trail_max_s: trail(i).0,
                    trail_p95_s: trail(i).1,
                    final_seqs,
                    off_stamp,
                    voids,
                    root_splits: sim.stats().desync_episodes,
                    diverged: d.desyncs,
                    damaged: d.takes,
                    rung_failures: d.rung_failures,
                    backstop: [
                        sim.stats().rerun_stranded,
                        sim.stats().rerun_fold_fallbacks,
                        sim.stats().rerun_stranded_alone,
                    ],
                }
            })
            .collect();
        (seen, same_logs, oracle)
    }

    /// P2-4's measurement (not a gate): finality's trail behind the present on each part of test 2's links alone, and
    /// on all of them, for 60 s of two members sweeping their hands (healed at 50 s), to show what makes test 2's trail.
    #[test]
    #[ignore = "a measurement, in release: finality's trail behind the present per link impairment"]
    fn finality_s_trail_on_each_impairment_of_the_lossy_links() {
        let d = LossyLinks::DESIGN;
        let c = LossyLinks::CLEAN;
        let cases = [
            ("clean 25 ms", c),
            ("10 % loss, 5 % dup", LossyLinks { loss_dup: d.loss_dup, ..c }),
            (
                "10 % loss, 5 % dup, protocol lane only (votes, proposals, asks)",
                LossyLinks { loss_dup: d.loss_dup, lane: Some(Lane::Protocol), ..c },
            ),
            (
                "10 % loss, 5 % dup, action lane only (entries and answers)",
                LossyLinks { loss_dup: d.loss_dup, lane: Some(Lane::Action), ..c },
            ),
            ("25-225 ms jitter", LossyLinks { jitter: d.jitter, ..c }),
            ("1 s spike every 10 s", LossyLinks { spikes: true, ..c }),
            ("all (test 2)", d),
        ];
        for (what, links) in cases {
            let (seen, same, oracle) = lossy_link_run_with(links, 50.0, 60, 2431);
            let t: Vec<(f64, f64)> = seen.iter().map(|m| (m.trail_p95_s, m.trail_max_s)).collect();
            println!("{what}: trail (p95 s, max s) per member {t:?}; same logs {same}; oracle {oracle:?}");
        }
    }

    /// A recorded settled log as an entry source for the oracle's replay: everything below `low`, settled there (its
    /// h), kept from genesis, never trimmed or changed.
    struct FinalLog {
        low: Frame,
        frames: Vec<Vec<pe_seams::SignedEntry>>,
    }

    impl pe_seams::EntrySource for FinalLog {
        fn horizon(&self) -> Option<Frame> {
            Some(self.low)
        }
        fn entries_at(&self, frame: Frame) -> Option<&[pe_seams::SignedEntry]> {
            Some(self.frames.get(frame.0 as usize).map_or(&[], |v| v.as_slice()))
        }
        fn kept_from(&self) -> Frame {
            Frame(0)
        }
        fn keep_final_from(&mut self, _: Frame, _: Frame) {}
        fn take_changed_from(&mut self) -> Option<Frame> {
            None
        }
    }

    /// v0.1.3 P2-4, test 2 (the user's hard condition 1a): two members sweep their hands for 120 s on links that lose
    /// 10 %, duplicate 5 %, reorder within 200 ms and spike by 1 s every 10 s, healed at 110 s. Every entry either
    /// signed is final at both at its stamp, with the same final log at both, in chain order with no gap (nothing shed
    /// or lost), nothing void, finality back within 1 s of the present by the end, the members never split or diverge,
    /// and the final cut's root is a fresh replica's, stepped from genesis over the final log. Prints finality's trail
    /// behind the present while the links were lossy.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "120 s of two members in the ball pit: release (--include-ignored)")]
    fn every_entry_is_final_at_its_stamp_over_lossy_links_and_matches_a_replay_from_genesis() {
        let (seen, same_logs, oracle) = lossy_link_run(110.0, 120, 2431);
        println!("lossy links: {seen:#?}; same final logs {same_logs}; oracle {oracle:?}");
        for (i, m) in seen.iter().enumerate() {
            assert!(
                m.final_frame + RATE.hz() as u64 >= 120 * RATE.hz() as u64,
                "member {i}: finality fell behind: {m:?}"
            );
            assert!(m.final_seqs.len() >= 2 && m.final_seqs.iter().all(|c| c.2), "member {i}: a gap: {m:?}");
            assert_eq!((m.voids, m.off_stamp), (0, 0), "member {i}: void, or final off its stamp: {m:?}");
            assert_eq!((m.root_splits, m.diverged, m.damaged, m.rung_failures), (0, 0, 0, 0), "member {i}: {m:?}");
            assert_eq!(m.backstop, [0, 0, 0], "member {i}: a re-run backstop fired: {m:?}");
        }
        assert!(same_logs, "the members' final logs differ");
        assert_eq!(oracle.map(|o| o.1), Some(true), "the final root isn't the oracle's: {oracle:?}");
    }

    /// The spill notice's text, as ruled (@coordinator-opus), with no run of spaces (@fable-reviewer's
    /// M1 on d8f524ae0: a joined line continuation had put one in).
    #[test]
    fn the_spill_notice_says_what_was_ruled() {
        assert_eq!(
            SPILL_NOTICE,
            "A late action reached further back than this machine still keeps, so this game may need to re-sync with the other players."
        );
        assert!(!SPILL_NOTICE.contains("  "), "{SPILL_NOTICE:?}");
    }

    /// @fable-reviewer's M1 on d8f524ae0: three members of the ball pit, all on time, with `keep_s` 2 and each node
    /// spilling (on SimFs), for 20 s. Memory is trimmed (kept_from rises past 15 s) and frames go to the spill, but no
    /// late action reaches below what is kept, so no miss is counted and the player is never told.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "seconds of three members in the ball pit: release (--include-ignored)")]
    fn a_long_ordinary_run_with_trimming_tells_the_player_nothing_of_the_spill() {
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(17, 3);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let k: Vec<MemberKey> = (0..3).map(|i| keys.key(i)).collect();
        for a in 0..3 {
            for b in (0..3).filter(|&b| b != a) {
                hub.delay.lock().expect("the delays").insert((k[a], k[b]), 25_000_000);
                hub.in_order.lock().expect("the in-order links").insert((k[a], k[b]), 0);
            }
        }
        let mut sims = Vec::new();
        for i in 0..3 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let mut config = crate::genesis::world_node(line, members.clone(), genesis);
            config.keep_s = 2.0;
            let spill = pe_agree::spill::Spill::create(
                pe_agree::store::SimFs::new(),
                std::path::Path::new("spill"),
                pe_agree::spill::DEFAULT_CAP_BYTES,
            )
            .expect("a spill");
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0))
                .with_spill(Box::new(spill));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let sim = Sim::new(Box::new(node), replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), Arc::new(SweepHands::until(HostTime(i64::MAX))))
                .with_transport(Box::new(Port::new(me, hub.clone())), None);
            sims.push(sim);
        }
        let mut notices = vec![Vec::new(); 3];
        for f in 1..=20 * 60u64 {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            for (i, sim) in sims.iter_mut().enumerate() {
                sim.tick(now);
                notices[i].extend(sim.take_notices());
            }
        }
        for (i, sim) in sims.iter().enumerate() {
            let kept = sim.agree.kept_from();
            let misses = sim.agree.stats().spill_misses;
            println!("member {i}: kept_from {kept:?}, spill misses {misses}");
            assert!(kept.0 > 15 * 60, "member {i}: memory wasn't trimmed (kept_from {kept:?})");
            assert_eq!(misses, 0, "member {i}");
            assert!(!notices[i].iter().any(|n| n == SPILL_NOTICE), "member {i}: {:?}", notices[i]);
        }
    }

    /// @fable-reviewer's M1 on 67e61e31b (P2-1): a member dark for a while, playing on, then back, with every frame
    /// still kept in memory (`keep_s` 70): 0.5 s, and 8 s (a long background re-run from memory, the case players hit
    /// most). The gate for P2-1 with pe-app's re-runs (@coordinator-opus, after @fable-reviewer): every member
    /// finalizes to the present with no divergence.
    ///
    /// Red at P2-1 [V, release, measured on 87c0122e2], while pe-app ran its replica without re-runs: a change below
    /// the replica's floor counted a fault, and each member diverged once after the window. Green with pe-app's
    /// re-runs (@diverge-eng, replica/p21-reruns) [V, release: 522/516/522 of 540 and 1182 each of 1200, no
    /// divergence], once three faults in the re-runs were fixed: every cut at or above a swap was `Pending` for good
    /// where both lines agree at the floor (the freeze at 204); a re-run that couldn't start left its cuts `Pending`
    /// (they go to rung 2 now); and the replica's tail passed the late change before its re-run started, as the
    /// horizon its arrival raised came first (through the coalescer, which forwarded it while holding the change, and
    /// in the replica's own order), and as the job started, so the late entries were never re-run.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "seconds of three members in the ball pit: release (--include-ignored)")]
    fn a_member_dark_for_a_while_then_back_finalizes_with_the_others_and_never_diverges() {
        let mut faults = dark_member_faults(70.0, (3.0, 3.5), 9 * 60);
        faults.extend(dark_member_faults(70.0, (3.0, 11.0), 20 * 60));
        assert!(faults.is_empty(), "{faults:#?}");
    }

    /// The same 8 s dark window on slow machines: each member's budget measures 2 ms, then 3 ms, a frame, so the
    /// others step fewer frames a tick and their cuts lag member 2's entries. Member 2's first cuts after its return
    /// leave out its own dark entries (held over), while its horizon passes them (they are its own). Red at cfa6ab412
    /// [V, release]: member 2's tail passed them, the source dropped their frames, the later cuts that included them
    /// started no re-run, and its finality stopped at 654 in every run (6 of 12 failed on a loaded machine without a
    /// fixed cost). A held-over entry now holds the tail at or below its frame (pe-replica).
    #[test]
    #[cfg_attr(debug_assertions, ignore = "seconds of three members in the ball pit: release (--include-ignored)")]
    fn a_member_dark_for_a_while_then_back_finalizes_on_a_slow_machine() {
        let mut faults = Vec::new();
        for ms in [2, 3] {
            faults.extend(dark_member_faults_at(70.0, (3.0, 11.0), 20 * 60, Some(Duration::from_millis(ms))));
        }
        assert!(faults.is_empty(), "{faults:#?}");
    }

    /// The same 8 s dark window on a loaded machine: each member's budget measures 9, 12, then 16 ms a frame, about
    /// half a frame or more, so each live line ends a tick below the present (@logic-eng's red,
    /// @ticket:primordial-engine/finality-stops-for-good-after-an-8-s-dark-member). Red at 5eb97d9e0 [V, release]:
    /// finality stopped at 642 on all three for good. The re-run job read frames past the live line, the coalescer
    /// drops a change at or past the replica's frame, so an entry landing there never reached the copy; two members
    /// swapped in a copy without it, and every cut holding it was stranded at C1 on both, so none went final. The job
    /// now reads no frame the live line hasn't stepped (pe-replica's cap). The backstop counts stay 0 (asserted by
    /// [`dark_member_faults_at`]); each member's stall and capped counts are printed.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "seconds of three members in the ball pit: release (--include-ignored)")]
    fn a_member_dark_for_a_while_then_back_finalizes_on_a_loaded_machine() {
        let mut faults = Vec::new();
        for ms in [9, 12, 16] {
            faults.extend(dark_member_faults_at(70.0, (3.0, 11.0), 20 * 60, Some(Duration::from_millis(ms))));
        }
        assert!(faults.is_empty(), "{faults:#?}");
    }

    /// P2-8's gate row (agreement.md 5; @fable-reviewer's M1 on 67e61e31b; release rule: no kit from a main where
    /// this row doesn't run green): member 2 dark for 8 s with `keep_s` 4, playing on, then back, every node keeping
    /// the entry log on disk as the app does. Its dark entries reach the others stamped below what they keep in
    /// memory, and the on-time members re-run them from the log. Every member must reach the present with no
    /// divergence and no void.
    ///
    /// Before the replica read the log [V, release, replica/p21-reruns, without the spill]: finality stalled at frame
    /// 636 on every member (member 2 damaged once), every cut holding member 2's entries went to rung 2, and no donor
    /// held them (@coordinator-opus's ruling, 2026-12-01: stalling was right until P2-8; agreeing without them would
    /// drop member 2's actions).
    #[test]
    #[cfg_attr(debug_assertions, ignore = "seconds of three members in the ball pit: release (--include-ignored)")]
    fn p2_8_a_member_dark_past_keep_s_then_back_finalizes_with_the_others() {
        let a = Absence {
            n: 3,
            keep_s: 4.0,
            dark: (3.0, 11.0),
            stagger_s: 0.0,
            frames: 20 * 60,
            cost: None,
            spill: vec![true; 3],
            body_bytes: None,
            link_ms: 25,
            in_only: false,
            refuse_catchups: false,
            into_dark_ms: None,
            again: None,
        };
        let run = absence_reported(&a);
        for (i, m) in run.members.iter().enumerate() {
            assert_eq!((m.diverged, m.voids), (0, 0), "member {i}: {m:?}");
            assert!(m.final_frame + 60 >= a.frames, "member {i}: finality didn't reach the present: {m:?}");
        }
    }

    /// S1 finding 3's run: three members, `keep_s` 30 s, member 2 (no entry log on disk) can't receive for 34 s from
    /// 3 s, 90 s in all. Links take 25 ms one way, and those into member 2 `into_dark_ms`. The first of the backlog
    /// lies below what member 2 keeps when it arrives, so its replica loses that re-run (`RerunStatus::lost_since`).
    fn lost_re_run(into_dark_ms: u64, refuse_catchups: bool) -> (Absence, CliffRun) {
        let a = Absence {
            n: 3,
            keep_s: 30.0,
            dark: (3.0, 37.0),
            stagger_s: 0.0,
            frames: 90 * 60,
            cost: None,
            spill: vec![true, true, false],
            body_bytes: None,
            link_ms: 25,
            in_only: true,
            refuse_catchups,
            into_dark_ms: Some(into_dark_ms),
            again: None,
        };
        let run = absence_reported(&a);
        for (i, m) in run.members.iter().enumerate() {
            println!(
                "LOST into member 2 {into_dark_ms} ms, member {i}: in step {}, ever lost {}, lost since {:?}, \
                 catch-ups {} (failed {}), desyncs {}, worlds taken {} (cured {}), standing {}, rung failures {}, \
                 final {}, settled {}, notices {:?}",
                m.in_step,
                m.ever_lost,
                m.rerun.lost_since,
                m.catchups,
                m.catchups_failed,
                m.diverged,
                m.damaged,
                m.cured_by_take,
                m.stuck,
                m.rung_failures,
                m.final_frame,
                m.agreed_frame,
                m.notices
            );
        }
        assert!(run.members[2].ever_lost, "member 2's re-run was never lost, so the row tests nothing: {run:?}");
        (a, run)
    }

    /// What every lost-re-run row asks at the end: every member in step with every other, no re-run lost, nothing
    /// voided, no desync left standing, and its published frame within 2 s of the present (and the slow links' delay).
    fn assert_all_caught_up(a: &Absence, run: &CliffRun) {
        let slack = 120 + a.into_dark_ms.unwrap_or(0) * u64::from(RATE.hz()) / 1_000;
        for (i, m) in run.members.iter().enumerate() {
            assert!(m.in_step, "member {i}: not in step with every other member at the end: {m:?}");
            assert!(m.rerun.lost_since.is_none(), "member {i}: a re-run still lost at the end: {m:?}");
            assert_eq!((m.voids, m.stuck), (0, 0), "member {i}: a void or a desync left standing: {m:?}");
            assert!(m.final_frame + slack >= a.frames, "member {i}: its published frame is behind the present: {m:?}");
        }
    }

    /// S1 finding 3 (@shader-lang's PC + laptop run, 2026-12-15, a 60 s one-way outage): a member whose re-run is lost
    /// while late entries keep coming (links 1.7 s one way, as the laptop's entries arrived then) lacks the action for
    /// good, and every frame after: no member signs a world with its set, so its pairs read only "catching up", never
    /// out of sync, and nothing repairs it. Now it catches up from another player's copy of the world, quietly: no
    /// member reads it out of sync, and the action it lost is in its world again.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "seconds of three members in the ball pit: release (--include-ignored)")]
    fn a_member_whose_re_run_is_lost_catches_up_from_another_player_s_copy_and_never_parts_silently() {
        let (a, run) = lost_re_run(1_700, false);
        assert_all_caught_up(&a, &run);
        let m2 = &run.members[2];
        assert!(m2.catchups >= 1, "member 2 caught up from another player's copy of the world: {m2:?}");
        for (i, m) in run.members.iter().enumerate() {
            assert_eq!(m.diverged, 0, "member {i}: a catch-up is no desync: {m:?}");
        }
    }

    /// At two players (@engine-architect's and @neon-reviewer's Highs on 6dae99a23): the only other member is the
    /// donor, so no third member compares the world taken. The swap is the check there, and a second loss later
    /// catches up too. Member 1 (no entry log on disk) can't receive for 34 s from 3 s and again from 80 s, its
    /// incoming links 1.7 s. It ends in step with nothing lost, nobody read out of sync, and the catch-up's status
    /// line is down.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "seconds of two members in the ball pit: release (--include-ignored)")]
    fn at_two_players_each_lost_re_run_catches_up_and_the_status_line_clears() {
        let a = Absence {
            n: 2,
            keep_s: 30.0,
            dark: (3.0, 37.0),
            stagger_s: 0.0,
            frames: 170 * 60,
            cost: None,
            spill: vec![true, false],
            body_bytes: None,
            link_ms: 25,
            in_only: true,
            refuse_catchups: false,
            into_dark_ms: Some(1_700),
            again: Some((80.0, 114.0)),
        };
        let run = absence_reported(&a);
        for (i, m) in run.members.iter().enumerate() {
            println!(
                "TWO member {i}: in step {}, ever lost {}, lost since {:?}, catch-ups {} (failed {}), desyncs {}, \
                 final {}, status up {}, notices {:?}",
                m.in_step,
                m.ever_lost,
                m.rerun.lost_since,
                m.catchups,
                m.catchups_failed,
                m.diverged,
                m.final_frame,
                m.lost_shown,
                m.notices
            );
        }
        let m1 = &run.members[1];
        assert!(m1.ever_lost, "member 1's re-run was never lost, so the row tests nothing: {m1:?}");
        assert!(m1.catchups - m1.catchups_failed >= 2, "member 1 caught up after each loss: {m1:?}");
        assert!(!m1.lost_shown, "member 1's catch-up status line is still up: {m1:?}");
        assert_all_caught_up(&a, &run);
        for (i, m) in run.members.iter().enumerate() {
            assert_eq!(m.diverged, 0, "member {i}: a catch-up is no desync: {m:?}");
        }
    }

    /// The give-up (@engine-architect's bound, ruled by @coordinator-opus): when no member serves a lost re-run's
    /// catch-up (the row fails each one), after 3 tries (`LOST_TAKES`) member 2 gives the frame up, its pairs read out
    /// of sync with the reason said, and pe-diverge repairs it by a world taken. No catch-up starts after the give-up,
    /// so there is only ever one taker (@diverge-eng). Before the fix nothing was ever tried and member 2 parted
    /// silently.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "seconds of three members in the ball pit: release (--include-ignored)")]
    fn a_lost_re_run_no_member_serves_gives_up_to_a_repair_after_three_tries() {
        let (a, run) = lost_re_run(1_700, true);
        let m2 = &run.members[2];
        assert_eq!(
            (m2.catchups, m2.catchups_failed),
            (3, 3),
            "member 2: 3 catch-ups, all failed, none after the give-up: {m2:?}"
        );
        assert!(
            m2.diverged >= 1 && m2.cured_by_take >= 1,
            "member 2: out of sync, then cured by a world taken: {m2:?}"
        );
        let said = "Couldn't catch up from another player's copy of the world. Repairing it as out of sync.";
        assert!(m2.notices.iter().any(|n| n.contains(said)), "member 2 was told why ({said:?}): {:?}", m2.notices);
        assert!(m2.lost_told <= 1 && !m2.lost_shown, "member 2: one catch-up notice, its status line down: {m2:?}");
        assert_all_caught_up(&a, &run);
    }

    /// A machine that sends late for a while, as one re-stepping a backlog does: B's messages reach A 1.2 s late for
    /// 6 s, from 3 s. B's lead rises by about the excess, as stamp-ahead is designed to (1.225 s is 73.5 frames, less
    /// the 6-frame margin, plus 3: the fixed-link acceptance's 66-72 at 1.2 s), A's stays 0, and nothing is voided.
    /// Once B's messages are on time again its lead drains. The last late message lands the stretch's delay after its
    /// end and its lateness reaches B a round trip later; then the window ages the late samples out, and the surplus
    /// sheds one frame in `moving_every` (11) while a hand moves (@design-reviewer), plus a 1 s margin.
    /// [V, release] B's lead 70; over 12 until 882 frames after the late stretch (873 before the links kept their
    /// order), against a bound of 955; 5 at the end.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "seconds of two members in the ball pit: release (--include-ignored)")]
    fn a_late_stretch_raises_the_lead_by_the_excess_and_it_drains_after() {
        let lead = crate::stamp::LeadConfig::m1(RATE);
        let seen = outage_run(25 * 60, None, Some((3.0, 9.0, 1_200)), None);
        println!("B 1.2 s late for 6 s: {seen:?}");
        assert!((66..=74).contains(&seen.largest_lead[1]), "B's lead: {seen:?}");
        assert_eq!(seen.largest_lead[0], 0, "A's lead: {seen:?}");
        assert_eq!(seen.voids, 0, "{seen:?}");
        let hz = u64::from(RATE.hz());
        let end = 9 * hz;
        let flight = (1.225 * hz as f64).ceil() as u64 + (2 * 25 * hz).div_ceil(1_000);
        let bound = flight + lead.window + (seen.largest_lead[1] - 12) * lead.moving_every + hz;
        let drained = seen.last_over_12[1].expect("B's lead rose past 12") - end;
        assert!(drained <= bound, "B's lead over 12 until {drained} frames after the stretch, bound {bound}: {seen:?}");
        assert!(seen.lead_at_end[1] <= 12, "B's lead hadn't drained by the end: {seen:?}");
    }

    /// A member that isn't responding (app.md 4; crate::responding): two members of a small ball pit over the test Hub
    /// on scripted time, as `outage_run`; B's whole simulation stops from 3 s to 33 s (its network link stays up: the
    /// Hub never reports it down), then runs again. A's status line says B isn't responding once pe-agree's bound has
    /// passed (5 s: at n = 2 a lone member forms no timeout certificate, so its view timeout doesn't back off), with
    /// the n = 2 advice from 30 s; A's console says when it starts and when B is heard again; nobody is removed. The
    /// red control is this test on its base: A says nothing. [V, release] Shown 5.0 s after B stopped, the advice at
    /// 30 s, down within a frame of B's return.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "40 s of two members in the ball pit: release (--include-ignored)")]
    fn a_member_whose_simulation_stops_with_its_link_up_is_shown_as_not_responding() {
        use pe_agree::Node;
        use pe_seams::Pos;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(12, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let (a, b) = (keys.key(0), keys.key(1));
        hub.delay.lock().expect("the delays").extend([((a, b), 25_000_000), ((b, a), 25_000_000)]);
        let status = Arc::new(pe_render::notices::StatusLine::default());
        let mut sims = Vec::new();
        for i in 0..2 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let mut config = crate::genesis::world_node(line, members.clone(), genesis);
            config.silence_s = f64::INFINITY;
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let mut sim =
                Sim::new(Box::new(node), replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
                    .with_local(me, keys.nonce(i, 0), Arc::new(SweepHands::until(HostTime(i64::MAX))))
                    .with_transport(Box::new(Port::new(me, hub.clone())), None);
            if i == 0 {
                sim = sim.with_status(status.clone());
            }
            sims.push(sim);
        }
        let hz = u64::from(RATE.hz());
        let (stop, resume, end) = (3 * hz, 33 * hz, 40 * hz);
        let (mut shown_at, mut advice_at, mut cleared_at) = (None, None, None);
        let mut lines = Vec::new();
        for f in 1..=end {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            sims[0].tick(now);
            if !(stop..resume).contains(&f) {
                sims[1].tick(now);
            }
            lines.extend(
                sims[0].take_notices().into_iter().filter(|l| l.contains("responding") && !l.starts_with("status:")),
            );
            let line = status.get().unwrap_or_default();
            if line.contains("isn't responding") {
                shown_at.get_or_insert(f);
                if line.contains("you can keep playing") {
                    advice_at.get_or_insert(f);
                }
            } else if shown_at.is_some() {
                cleared_at.get_or_insert(f);
            }
        }
        let secs = |f: Option<u64>| f.map(|f| f as f64 / hz as f64);
        println!(
            "shown {:?} s, advice {:?} s, cleared {:?} s; lines {lines:?}",
            secs(shown_at),
            secs(advice_at),
            secs(cleared_at)
        );
        let shown = shown_at.expect("A's status line never said B isn't responding");
        assert!(shown >= stop + 4 * hz && shown <= stop + 7 * hz, "shown at {} s", secs(Some(shown)).unwrap());
        let advice = advice_at.expect("no n = 2 advice from 30 s");
        assert!(advice >= stop + 30 * hz - hz && advice < resume, "advice at {} s", secs(Some(advice)).unwrap());
        let cleared = cleared_at.expect("the line didn't come down after B resumed");
        assert!(cleared >= resume && cleared <= resume + 2 * hz, "cleared at {} s", secs(Some(cleared)).unwrap());
        let player = crate::leave::capitalized(crate::leave::player(b));
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains(&player) && lines[0].ends_with("isn't responding."), "{lines:?}");
        assert!(lines[1].contains(&player) && lines[1].contains("is responding again, after"), "{lines:?}");
        assert_eq!(sims[0].agree.present().len(), 2, "nobody is removed");
    }

    fn with_replica(replica: Box<dyn Replica>, clock: Arc<dyn FrameClock>, budget: Budget) -> (Sim, Arc<FrameSlot>) {
        let slot = Arc::new(FrameSlot::new());
        let sim = Sim::new(Box::new(SoloAgreement::new(LineId::origin())), replica, clock, slot.clone(), budget);
        (sim, slot)
    }

    #[test]
    fn the_budget_starts_at_the_floor_and_never_goes_below_it() {
        let mut b = Budget::new(RATE);
        assert_eq!(b.frames(), Budget::FLOOR_FRAMES);
        assert_eq!(RATE.frames(b.current()), 2, "the duration gives back the frames");
        // A frame costing a whole period fits less than one frame in half a period: the floor holds.
        assert_eq!(b.observe(10, Duration::from_millis(167)), None);
        assert_eq!(b.frames(), 2);
        // Cheap frames raise it, up to MAX.
        let mut cheap = Budget::new(RATE);
        let raised = cheap.observe(100, Duration::from_nanos(100)).expect("raised");
        assert_eq!(cheap.frames(), RATE.frames(Budget::MAX));
        assert_eq!(RATE.frames(raised), cheap.frames());
        // A share of 0 keeps it at the floor whatever the cost.
        let mut pinned = Budget::with_share(RATE, 0.0);
        assert_eq!(pinned.observe(100, Duration::from_nanos(100)), None);
        assert_eq!(pinned.frames(), 2);
    }

    #[test]
    fn the_budget_follows_the_measured_cost() {
        let mut b = Budget::new(RATE);
        // 1 ms a frame at 60 Hz: half of a 16.67 ms period fits 8 frames.
        b.observe(4, Duration::from_millis(4));
        assert_eq!(b.frames(), 8);
        // The cost is smoothed: one slow call moves it only part of the way.
        b.observe(1, Duration::from_millis(9));
        assert!(b.frames() < 8 && b.frames() >= Budget::FLOOR_FRAMES, "{}", b.frames());
    }

    #[test]
    fn the_need_span_is_the_coalescing_window_in_frames_rounded_up_plus_one() {
        assert_eq!(need_span(crate::coalesce::WINDOW, 60), 7);
        assert_eq!(need_span(Duration::from_millis(34), 60), 4);
        assert_eq!(need_span(Duration::from_millis(100), 90), 10);
        assert_eq!(need_span(Duration::ZERO, 60), 0);
    }

    #[test]
    fn the_keep_up_floor_covers_the_largest_need_of_the_coalescing_window() {
        // Cheap frames and no share: the keep-up floor alone sizes the budget.
        let mut b = Budget::with_share(RATE, 0.0);
        b.observe(100, Duration::from_micros(10));
        b.at_present(Frame(0));
        // Held pose rollbacks come due once a window: needs of 2, 2 and then the whole held span, 21.
        let needs = [2, 2, 21, 2, 2, 21, 2];
        let mut floors = Vec::new();
        for (i, n) in needs.into_iter().enumerate() {
            b.called(n, 0);
            b.at_present(Frame(i as u64 + 1));
            floors.push(b.frames());
        }
        assert_eq!(floors, [4, 4, 23, 4, 4, 23, 4], "the last call's need alone: the release tick gets 4");
        let mut b3 = Budget::with_share(RATE, 0.0);
        b3.observe(100, Duration::from_micros(10));
        b3.set_need_span(2);
        b3.at_present(Frame(0));
        let mut floors = Vec::new();
        for (i, n) in needs.into_iter().enumerate() {
            b3.called(n, 0);
            b3.at_present(Frame(i as u64 + 1));
            floors.push(b3.frames());
        }
        // A tick a frame and a span of 2 frames: the last three calls. 21 at the third call, then 21 plus the frames
        // since, until the next release: the release ticks get 24.
        assert_eq!(floors, [4, 5, 23, 24, 25, 23, 24], "every tick, the release tick included, covers 21");
    }

    #[test]
    fn the_keep_up_floor_follows_the_present_and_is_capped() {
        // The first tick is no advance, and with no frame measured the cap is S2's floor.
        let mut fresh = Budget::new(RATE);
        assert_eq!(fresh.at_present(Frame(10)), None);
        assert_eq!(fresh.at_present(Frame(40)), None, "no cost yet: capped at the floor");
        assert_eq!(fresh.frames(), Budget::FLOOR_FRAMES);
        // 1 ms a frame: the share fits 8, the cap is 100 ms of stepping.
        let mut b = Budget::new(RATE);
        b.observe(10, Duration::from_millis(10));
        assert_eq!((b.frames(), b.keep_up_cap()), (8, 100));
        assert_eq!(b.at_present(Frame(40)), None);
        // One frame since the last tick asks for 2: the share's 8 stands.
        assert_eq!(b.at_present(Frame(41)), None);
        assert_eq!(b.frames(), 8);
        // 20 frames since the last tick ask for 21.
        let raised = b.at_present(Frame(61)).expect("raised");
        assert_eq!((b.frames(), RATE.frames(raised)), (21, 21));
        // A 10 s stall asks for 601, capped at 100 ms of stepping.
        b.at_present(Frame(661));
        assert_eq!(b.frames(), 100);
        // A present that moved backwards is no advance, and the greatest present seen stays the reference.
        b.at_present(Frame(650));
        assert_eq!(b.frames(), 8);
        b.at_present(Frame(662));
        assert_eq!(b.frames(), 8, "one frame past 661, not twelve past 650");
        // Cheap frames: the cap is MAX.
        let mut cheap = Budget::with_share(RATE, 0.0);
        cheap.observe(100, Duration::from_micros(10));
        cheap.at_present(Frame(0));
        cheap.at_present(Frame(600));
        assert_eq!(cheap.frames(), RATE.frames(Budget::MAX));
    }

    /// The simulation thread's loop as a model in simulated wall time: each tick costs `fixed` (taking messages in,
    /// signing, agreement), then `cost` for each frame stepped, and a replica that caught up waits for its next frame,
    /// as `run` does. It starts `behind` frames behind, and real time jumps by `stall` before tick `stall_at`. With
    /// `late`, another member's entries arrive that many frames behind the present on every tick, so each tick first
    /// rolls the replica back there. Returns each tick's frames stepped and whether the replica caught up (a tick that
    /// didn't is a hold, `count_hold`). `keep_up` false never calls `at_present` or `called`: the budget sized from
    /// stepping alone, as before the keep-up floor.
    fn model(
        cost: Duration,
        fixed: Duration,
        behind: u64,
        stall: (usize, Duration),
        ticks: usize,
        keep_up: bool,
        late: u64,
    ) -> Vec<(u64, bool)> {
        let period = 1e9 / f64::from(RATE.hz());
        let mut b = Budget::new(RATE);
        let mut t = behind as f64 * period;
        let mut next = 0u64;
        let mut out = Vec::new();
        for i in 0..ticks {
            if i == stall.0 {
                t += stall.1.as_nanos() as f64;
            }
            let present = (t / period) as u64;
            if keep_up {
                b.at_present(Frame(present));
            }
            if late > 0 {
                next = next.min(present.saturating_sub(late));
            }
            let steps = (present + 1).saturating_sub(next).min(b.frames());
            next += steps;
            if steps > 0 {
                b.observe(steps, cost * steps as u32);
            }
            if keep_up {
                b.called(steps, (present + 1).saturating_sub(next));
            }
            t += fixed.as_nanos() as f64 + cost.as_nanos() as f64 * steps as f64;
            let caught_up = next > present;
            if caught_up {
                t = t.max((present + 1) as f64 * period);
            }
            out.push((steps, caught_up));
        }
        out
    }

    /// @coordinator-opus, test 1: a tick that costs 100 ms besides stepping (a debug build's crypto on
    /// a loaded machine) still catches up when a frame costs less than a period, 3 ms here. Sized from stepping
    /// alone, the budget (2 frames) falls further behind every tick.
    #[test]
    fn a_fixed_100_ms_a_tick_still_catches_up() {
        let (cost, fixed, never) = (Duration::from_millis(3), Duration::from_millis(100), (usize::MAX, Duration::ZERO));
        let with = model(cost, fixed, 120, never, 400, true, 0);
        let first = with.iter().position(|&(_, up)| up).expect("the keep-up floor catches up");
        assert!(with[first..].iter().all(|&(_, up)| up), "and stays caught up");
        let without = model(cost, fixed, 120, never, 400, false, 0);
        assert!(without.iter().all(|&(_, up)| !up), "the budget from stepping alone never catches up");
    }

    /// Test 2: a 10 s stall never gives a tick more than `KEEP_UP_CAP` of stepping, or more than `MAX`, and the
    /// replica still catches up after it. After the stall's first, capped tick the floor is what real time adds plus
    /// one, so with dear frames (3 ms, where the share fits only S2's floor) it gains about a frame a tick, and the
    /// 600 frames take several hundred short ticks.
    #[test]
    fn a_ten_second_stall_never_gives_a_tick_longer_than_the_cap() {
        for cost in [Duration::from_micros(300), Duration::from_millis(3)] {
            let ticks = model(cost, Duration::from_millis(2), 0, (50, Duration::from_secs(10)), 1500, true, 0);
            for (i, &(steps, _)) in ticks.iter().enumerate() {
                assert!(cost * steps as u32 <= Budget::KEEP_UP_CAP, "tick {i} at {cost:?}: {steps} frames");
                assert!(steps <= RATE.frames(Budget::MAX), "tick {i} at {cost:?}: {steps} frames");
            }
            assert!(!ticks[50].1, "the stall leaves it behind at {cost:?}");
            assert!(ticks[50..].iter().any(|&(_, up)| up), "and it catches up at {cost:?}");
        }
    }

    /// Test 3: frames dearer than a period (30 ms at 60 Hz) keep every tick's stepping within the cap, and the
    /// replica holds: it falls behind for good, and each tick that leaves it behind is a hold (`count_hold`).
    #[test]
    fn frames_dearer_than_a_period_keep_ticks_bounded_and_hold() {
        let cost = Duration::from_millis(30);
        let ticks = model(cost, Duration::from_millis(1), 0, (usize::MAX, Duration::ZERO), 200, true, 0);
        let cap = (Budget::KEEP_UP_CAP.as_nanos() / cost.as_nanos()) as u64;
        assert!(ticks.iter().all(|&(steps, _)| steps <= cap.max(Budget::FLOOR_FRAMES)), "{ticks:?}");
        assert!(ticks[10..].iter().all(|&(_, up)| !up), "it holds: {:?}", &ticks[..20]);
    }

    /// @coordinator-opus, test 1: another member's entries arriving 300 ms (18 frames) late on every
    /// frame roll the replica back 18 frames on every tick. With frames at 1 ms the share fits 8, so before the floor
    /// covered the last call's need the replica never reached the present again and its view held for good. Now it
    /// catches up on every tick after the first few, each within the cap.
    #[test]
    fn entries_late_on_every_frame_no_longer_hold_the_view() {
        let (cost, fixed, never) = (Duration::from_millis(1), Duration::from_millis(1), (usize::MAX, Duration::ZERO));
        let ticks = model(cost, fixed, 0, never, 600, true, 18);
        let cap = (Budget::KEEP_UP_CAP.as_nanos() / cost.as_nanos()) as u64;
        assert!(ticks.iter().all(|&(steps, _)| steps <= cap), "within the cap");
        // Past the first 40 ticks, while the present is under 18 and the late entries roll back to frame 0.
        assert!(ticks[40..].iter().all(|&(_, up)| up), "caught up on every tick: {:?}", &ticks[30..60]);
        assert!(ticks[40..].iter().all(|&(steps, _)| steps >= 19), "each re-stepping the 18 frames");
    }

    /// Test 2: with entries late on every frame as well, a 10 s stall still never gives a tick more than
    /// `KEEP_UP_CAP` of stepping, and the replica catches up after it.
    #[test]
    fn a_stall_with_late_entries_never_gives_a_tick_longer_than_the_cap() {
        for cost in [Duration::from_micros(300), Duration::from_millis(1)] {
            let ticks = model(cost, Duration::from_millis(2), 0, (50, Duration::from_secs(10)), 3000, true, 18);
            for (i, &(steps, _)) in ticks.iter().enumerate() {
                assert!(cost * steps as u32 <= Budget::KEEP_UP_CAP, "tick {i} at {cost:?}: {steps} frames");
            }
            assert!(!ticks[50].1, "the stall leaves it behind at {cost:?}");
            assert!(ticks[2900..].iter().all(|&(_, up)| up), "and it catches up for good at {cost:?}");
        }
    }

    /// Test 4: the keep-up floor changes how fast a replica catches up, never what it computes. A pe-world replica
    /// that comes back from a quarter-second stall in larger steps publishes the same objects at the same frame as one
    /// ticked every frame. Kept short: a ball-pit frame costs about 20 ms in a debug build, so the cap allows a few
    /// frames a tick there, and the replica then gains about one frame a tick. The budgets count that 20 ms a frame
    /// whatever the machine measures, so a loaded machine's dearer frames don't shrink the cap to S2's floor.
    #[test]
    fn the_keep_up_floor_gives_the_same_state_as_stepping_every_frame() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let budget = || Budget::new(RATE).with_fixed_cost(Duration::from_millis(20));
        let (mut steady, steady_slot) = in_the_ball_pit(clock.clone(), budget());
        let (mut stalled, stalled_slot) = in_the_ball_pit(clock.clone(), budget());
        let end = 70u64;
        for f in 1..=end {
            steady.tick(clock.host_time_of(Frame(f)));
        }
        for f in 1..=10 {
            stalled.tick(clock.host_time_of(Frame(f)));
        }
        let mut most = 0;
        for f in 25..=end {
            let (_, report) = stalled.tick(clock.host_time_of(Frame(f))).expect("ticked");
            most = most.max(report.advance.stepped + report.advance.resimulated);
        }
        assert!(most > Budget::FLOOR_FRAMES, "the keep-up floor stepped {most} frames in its largest tick");
        assert!(most <= RATE.frames(Budget::MAX), "{most}");
        let (a, b) = (steady_slot.newest().expect("a view"), stalled_slot.newest().expect("a view"));
        assert_eq!(a.frame, Frame(end + 1));
        assert_eq!(b.frame, a.frame, "caught up by frame {end}");
        assert_eq!(b.objects, a.objects);
        // And the same root at a frame of the 6-frame grid both keep (@design-reviewer's nit on da7f4947).
        let (r_steady, r_stalled) = (steady.root_at(Frame(66)), stalled.root_at(Frame(66)));
        assert!(r_steady.is_ok(), "{r_steady:?}");
        assert_eq!(r_stalled, r_steady);
    }

    /// The tick trace (crate::trace) records the simulation's own ticks: a `sec` line for each second of the frame
    /// clock and, with a threshold of 0, a `long` line for every tick, each with the replica's frame after it.
    #[test]
    fn a_tick_trace_records_the_simulation_s_ticks() {
        let exe = std::env::current_exe().expect("the test executable");
        let path = exe.parent().expect("its folder").join(format!("pe-sim-tick-trace-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (sim, _slot) = in_the_ball_pit(clock.clone(), Budget::new(RATE));
        let trace = crate::trace::TickTrace::create(&path, 0, RATE.hz()).expect("a trace");
        let mut sim = sim.with_tick_trace(trace);
        for f in 0..=70 {
            sim.tick(clock.host_time_of(Frame(f)));
        }
        drop(sim);
        let text = std::fs::read_to_string(&path).expect("the trace");
        let _ = std::fs::remove_file(&path);
        assert_eq!(text.lines().filter(|l| l.starts_with("sec ")).count(), 2, "frames 0-59 and 60-70: {text}");
        assert_eq!(text.lines().filter(|l| l.starts_with("long ")).count(), 71, "{text}");
        let last = text.lines().rfind(|l| l.starts_with("long ")).expect("a long line");
        assert!(last.contains(" p=70 ") && last.contains(" frame=71 "), "{last}");
        for sec in text.lines().filter(|l| l.starts_with("sec ")) {
            assert!(sec.contains(" others_input=0 others_edit=0 others_other=0 "), "alone, no other member: {sec}");
        }
    }

    /// The trace's `others_*` at n = 2 (crate::trace): member 0's world holds member 1's hand entries, counted once
    /// each, with both members at full speed (finality well under a second behind, so a frame is counted at its
    /// finality, before agreement trims it: @design-reviewer's M1 on 34372233) and with member 1 at half speed
    /// (finality more than a second behind, so a frame is counted a second on). That it never counts its own is the
    /// solo trace test's.
    #[test]
    fn a_tick_trace_counts_the_other_member_s_entries_at_full_and_half_speed() {
        for half_from in [None, Some(Frame(60))] {
            let exe = std::env::current_exe().expect("the test executable");
            let name = format!("pe-sim-trace-others-{}-{}.txt", std::process::id(), half_from.is_some());
            let path = exe.parent().expect("its folder").join(name);
            let _ = std::fs::remove_file(&path);
            let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
            let hub = Hub::default();
            let status = Arc::new(pe_render::notices::StatusLine::default());
            let mut sims = hub_session(2, &clock, &hub, &status, half_from);
            let (s0, slot0, n0) = sims.remove(0);
            let trace = crate::trace::TickTrace::create(&path, 1_000_000, RATE.hz()).expect("a trace");
            sims.insert(0, (s0.with_tick_trace(trace), slot0, n0));
            for f in 1..240u64 {
                let now = clock.host_time_of(Frame(f));
                hub.now.store(now.0, Ordering::SeqCst);
                for (s, _, _) in sims.iter_mut() {
                    s.tick(now).expect("ticked");
                }
            }
            let theirs = sims[1].0.stats().inputs;
            drop(sims);
            let text = std::fs::read_to_string(&path).expect("the trace");
            let _ = std::fs::remove_file(&path);
            let field = |l: &str, k: &str| -> u64 {
                let at = l.find(&format!(" {k}=")).unwrap_or_else(|| panic!("{k} in {l}")) + k.len() + 2;
                l[at..].split(' ').next().and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("{k} in {l}"))
            };
            let secs: Vec<&str> = text.lines().filter(|l| l.starts_with("sec ")).collect();
            assert_eq!(secs.len(), 4, "{half_from:?}: {text}");
            for sec in &secs[2..] {
                println!("{half_from:?}: {sec}");
                assert!(field(sec, "others_input") > 0, "{half_from:?}: member 1's hand entries: {sec}");
                // The hub delivers at once, so an entry arrives within about a frame of its stamp, or before it when
                // stamped ahead: never seconds late.
                let late: f64 = sec
                    .rsplit("others_late_max_ms=")
                    .next()
                    .and_then(|v| v.split_whitespace().next())
                    .and_then(|v| v.parse().ok())
                    .expect(sec);
                assert!(late.abs() < 1000.0, "{half_from:?}: receive lateness {late} ms: {sec}");
                assert!(field(sec, "inputs") > 0 && field(sec, "pending") > 0, "{half_from:?}: {sec}");
            }
            // Each frame once: never more of member 1's Input entries than it made.
            let counted: u64 = secs.iter().map(|l| field(l, "others_input")).sum();
            assert!(counted <= theirs, "{half_from:?}: counted {counted}, member 1 made {theirs}");
            // And most of them: all but the frames not yet final or a second old at the end (about the last second).
            assert!(2 * counted >= theirs, "{half_from:?}: counted only {counted} of member 1's {theirs}");
        }
    }

    #[test]
    fn no_tick_before_frame_0() {
        let epoch = HostTime(5_000_000_000);
        let (mut s, slot) = sim(Arc::new(LocalClock::new(epoch, RATE)), Budget::new(RATE));
        assert!(s.tick(HostTime(epoch.0 - 1)).is_none());
        assert_eq!(s.stats().before_frame_0, 1);
        assert!(slot.newest().is_none(), "nothing published before frame 0");
        // The next tick is due at frame 0, but never sooner than one frame period away.
        let period = 1_000_000_000 / i64::from(RATE.hz());
        assert_eq!(s.next_due(None, HostTime(epoch.0 - 2_000_000_000)), epoch);
        assert_eq!(s.next_due(None, HostTime(epoch.0 - 1)), HostTime(epoch.0 - 1 + period));
    }

    /// A clock still converging: no frame yet, and a frame 0 that would already have started.
    struct Converging;

    impl FrameClock for Converging {
        fn rate_hz(&self) -> u32 {
            RATE.hz()
        }
        fn frame_at(&self, _: HostTime) -> Option<Frame> {
            None
        }
        fn host_time_of(&self, _: Frame) -> HostTime {
            HostTime(0)
        }
    }

    /// design-reviewer's Low on slice 1: while the clock converges, the thread waits a frame period between ticks,
    /// not a millisecond.
    #[test]
    fn a_converging_clock_ticks_once_a_period() {
        let (mut s, slot) = sim(Arc::new(Converging), Budget::new(RATE));
        let now = HostTime(9_000_000_000);
        assert!(s.tick(now).is_none());
        assert_eq!(s.next_due(None, now), HostTime(now.0 + 1_000_000_000 / i64::from(RATE.hz())));
        assert!(slot.newest().is_none());
    }

    #[test]
    fn a_tick_simulates_its_frame_and_publishes_the_view() {
        ticks_and_publishes(sim);
    }

    #[test]
    fn a_tick_simulates_its_frame_and_publishes_the_view_on_the_real_replica() {
        ticks_and_publishes(real);
    }

    #[test]
    fn a_tick_simulates_its_frame_and_publishes_the_view_on_pe_world() {
        ticks_and_publishes(on_pe_world);
    }

    fn ticks_and_publishes(make: MakeSim) {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (mut s, slot) = make(clock.clone(), Budget::new(RATE));
        let (p, report) = s.tick(clock.host_time_of(Frame(1))).expect("ticked");
        assert_eq!(p, Frame(1));
        assert!(report.advance.caught_up);
        assert_eq!(report.advance.stepped, 2, "frames 0 and 1");
        let v = slot.newest().expect("published");
        assert_eq!(v.frame, Frame(2), "the state after frame 1");
        assert_eq!(v.sim_time, clock.host_time_of(Frame(2)));
        // A second tick in the same frame has nothing to step and publishes nothing new.
        s.tick(clock.host_time_of(Frame(1)).plus_nanos(1));
        assert_eq!(s.stats().published, 1);
        assert_eq!(s.next_due(Some(p), clock.host_time_of(Frame(1))), clock.host_time_of(Frame(2)));
    }

    /// The phase timers ([`crate::phases`]): the steps' shares add up to no more than the ticks, the replica's calls
    /// to no more than the driver's, and `advance`'s frames are counted.
    #[test]
    fn the_phase_timers_split_the_ticks() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (mut s, _slot) = on_pe_world(clock.clone(), Budget::new(RATE));
        for f in 1..=30 {
            s.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        let t = &s.stats().phases;
        assert_eq!((t.stepped, t.resimulated, t.rollbacks), (31, 0, 0), "frames 0 to 30, alone: {t:?}");
        assert!(t.advance_ns > 0 && t.longest_tick_ns > 0, "{t:?}");
        let steps = t.ingest_ns + t.inputs_ns + t.agree_ns + t.drive_ns + t.events_ns + t.diverge_ns + t.publish_ns;
        assert!(steps <= t.tick_ns && t.longest_tick_ns <= t.tick_ns, "{t:?}");
        assert!(t.advance_ns + t.roots_ns + t.finalize_ns <= t.drive_ns, "{t:?}");
        assert!(t.ingest_agree_ns + t.ingest_repair_ns + t.ingest_bulk_ns + t.ingest_hook_ns <= t.ingest_ns, "{t:?}");
    }

    /// app.md 7, no stall: a backlog of `W_fg` (2 s) at the floor budget. Every tick still ticks agreement and the
    /// driver, the view moves on to the newest frame the replica completed at every tick while it catches up (S2
    /// v1.10, F3's S5), and it catches up within `W_fg` plus two ticks.
    #[test]
    fn a_backlog_of_w_fg_at_the_floor_catches_up_within_w_fg() {
        catches_up(sim);
    }

    #[test]
    fn a_backlog_of_w_fg_at_the_floor_catches_up_within_w_fg_on_the_real_replica() {
        catches_up(real);
    }

    #[test]
    fn a_backlog_of_w_fg_at_the_floor_catches_up_within_w_fg_on_pe_world() {
        catches_up(on_pe_world);
    }

    fn catches_up(make: MakeSim) {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let (mut s, slot) = make(clock.clone(), Budget::with_share(RATE, 0.0));
        let w_fg = RATE.frames(Duration::from_secs(2));
        let (mut ticks, mut completed) = (0u64, 0u64);
        loop {
            let (_, report) = s.tick(clock.host_time_of(Frame(w_fg + ticks))).expect("ticked");
            ticks += 1;
            completed += report.advance.stepped;
            if report.advance.caught_up {
                break;
            }
            // Behind the present, the view is the newest frame the replica completed (S2 v1.10), never frame 0.
            assert_eq!(slot.newest().map(|v| v.frame), Some(Frame(completed)), "the view moves on at tick {ticks}");
            assert!(ticks <= w_fg + 2, "still behind after {ticks} ticks");
        }
        assert!(ticks <= w_fg + 2, "{ticks} ticks");
        assert_eq!(s.stats().holds, 1);
        assert_eq!(s.stats().longest_hold, ticks - 1);
        assert_eq!(s.stats().ticks, ticks);
        let v = slot.newest().expect("published");
        assert_eq!(v.frame, Frame(w_fg + ticks), "the view resumes at the present");
    }

    /// app.md 7, no waiting: nothing draws, so nothing reads the frame slot, and the simulation keeps ticking.
    #[test]
    fn the_simulation_keeps_ticking_with_nobody_drawing() {
        let host = clock::shared();
        let rate = SimRate::new(120).unwrap();
        let frames: Arc<dyn FrameClock> = Arc::new(LocalClock::new(host(), rate));
        let (s, slot) = sim(frames, Budget::new(rate));
        let t = spawn(s, host, 1 << 20).expect("spawned");
        t.waker().wake();
        // Watched, not timed: a fixed 250 ms gave a thread on a loaded machine too few ticks. `newest` is an atomic
        // load, which neither draws nor takes a view, so the slot still has no reader. Until 3 views have been seen,
        // each a publish of its own tick, or the hang guard: a thread that waits for a draw never gets there.
        let (guard, mut seen) = (Instant::now() + Duration::from_secs(30), Vec::new());
        while seen.len() < 3 && Instant::now() < guard {
            if let Some(f) = slot.newest().map(|v| v.frame)
                && seen.last() != Some(&f)
            {
                seen.push(f);
            }
            thread::sleep(Duration::from_millis(5));
        }
        let stats = t.stop().expect("joined");
        assert!(stats.ticks >= 3 && stats.published >= 3, "views seen {seen:?}: {stats:?}");
        assert!(slot.newest().is_some_and(|v| v.frame.0 >= 3));
    }

    // ---- the graceful quit (app.md 4; @item:primordial-engine/pe-app-m1-leave-a-graceful-quit-submits-leave-ke) ----

    /// A pair of members (A first, then B) of a small ball pit over the in-process network, each with its own pe-agree
    /// node, as in `two_members_see_each_others_hands_and_finalize_over_a_network`, with each port's event queue.
    #[allow(clippy::type_complexity)]
    fn agreeing_pair(
        clock: &Arc<dyn FrameClock>,
        hub: &Hub,
    ) -> Vec<(Sim, Arc<FrameSlot>, MemberKey, Arc<std::sync::Mutex<Vec<NetEvent>>>)> {
        agreeing_pair_with(clock, hub, |_| {})
    }

    /// [`agreeing_pair`] with each member's agreement settings changed by `f`.
    #[allow(clippy::type_complexity)]
    fn agreeing_pair_with(
        clock: &Arc<dyn FrameClock>,
        hub: &Hub,
        f: impl Fn(&mut pe_agree::NodeConfig),
    ) -> Vec<(Sim, Arc<FrameSlot>, MemberKey, Arc<std::sync::Mutex<Vec<NetEvent>>>)> {
        agreeing(2, clock, hub, f)
    }

    /// [`agreeing_pair_with`] at `n` members (up to 4), each with its hands still at its own place.
    #[allow(clippy::type_complexity)]
    fn agreeing(
        n: usize,
        clock: &Arc<dyn FrameClock>,
        hub: &Hub,
        f: impl Fn(&mut pe_agree::NodeConfig),
    ) -> Vec<(Sim, Arc<FrameSlot>, MemberKey, Arc<std::sync::Mutex<Vec<NetEvent>>>)> {
        use pe_agree::Node;
        use pe_seams::Pos;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        let keys = TestKeys::new(11, u32::try_from(n).expect("a few members"));
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let at = [[-0.5, 1.0, -0.4], [0.5, 1.1, -0.3], [0.0, 1.2, 0.5], [0.9, 1.0, 0.4]];
        let mut pair = Vec::new();
        for (i, feed) in at.iter().take(n).enumerate() {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let mut config = crate::genesis::world_node(line, members.clone(), genesis);
            f(&mut config);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let slot = Arc::new(FrameSlot::new());
            let port = Port::new(me, hub.clone());
            let events = port.events.clone();
            let sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), Budget::new(RATE))
                .with_local(me, keys.nonce(i, 0), Arc::new(StillHands(*feed)))
                .with_transport(Box::new(port), None);
            pair.push((sim, slot, me, events));
        }
        pair
    }

    /// A hook that only reports the links a test says pe-net lost (`Lost`, transport.md 6.5).
    struct LostHook(Arc<std::sync::Mutex<Vec<MemberKey>>>);

    impl NetHook for LostHook {
        fn on_event(&mut self, _: &NetEvent, _: &mut dyn Agreement, _: &dyn WorldFacts) {}
        fn take_lost(&mut self) -> Vec<MemberKey> {
            std::mem::take(&mut *self.0.lock().expect("the lost links"))
        }
    }

    /// Ticks the members `who` of `pair` at frame `f`'s host time, with the network's time set to it.
    #[allow(clippy::type_complexity)]
    fn tick_at(
        pair: &mut [(Sim, Arc<FrameSlot>, MemberKey, Arc<std::sync::Mutex<Vec<NetEvent>>>)],
        clock: &Arc<dyn FrameClock>,
        hub: &Hub,
        who: &[usize],
        f: u64,
    ) {
        let now = clock.host_time_of(Frame(f));
        hub.now.store(now.0, Ordering::SeqCst);
        for &i in who {
            pair[i].0.tick(now).expect("ticked");
        }
    }

    /// M1's demo step 8 (app.md 4): after 3 s together, B leaves. Its `Leave` is its last entry, it keeps ticking, and
    /// its wait ends once A has confirmed E (S3's `leave_settled`). Then B stops, and A goes on alone: its epoch is A
    /// alone, it finalizes on its own, B's hands are gone from its view, and when B's link drops A's console says B
    /// left the session.
    #[test]
    fn a_member_leaves_and_the_other_finalizes_alone() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let mut pair = agreeing_pair(&clock, &hub);
        let mut f = 0;
        for _ in 0..180 {
            f += 1;
            tick_at(&mut pair, &clock, &hub, &[0, 1], f);
        }
        assert_eq!(pair[1].0.leave_status(), LeaveStatus::Pending);
        pair[1].0.leave();
        let (left_at, inputs) = (f, pair[1].0.stats().inputs);
        let settled = (0..600).find(|_| {
            f += 1;
            tick_at(&mut pair, &clock, &hub, &[0, 1], f);
            pair[1].0.leave_status() == LeaveStatus::Settled
        });
        assert!(settled.is_some(), "B's leave settles within 10 s");
        println!("B's leave settled after {} frames", f - left_at);
        assert_eq!(pair[1].0.stats().inputs, inputs, "no hand entry after the Leave");
        assert_eq!(pair[1].0.stats().leave_refused, 0);
        for _ in 0..300 {
            f += 1;
            tick_at(&mut pair, &clock, &hub, &[0], f);
        }
        let (a, b) = (&pair[0], pair[1].2);
        assert_eq!(a.0.other_members(), Vec::<MemberKey>::new(), "A's epoch is A alone");
        let v = a.1.newest().expect("published");
        assert!(v.objects.iter().all(|o| o.hand_of.is_none_or(|(m, _)| m != b)), "B's hands are gone");
        assert!(v.final_frame.is_some_and(|ff| ff.0 + 60 >= f), "A finalizes alone: final {:?} at {f}", v.final_frame);
        pair[0].3.lock().expect("the events").push(NetEvent::LinkDown { peer: b });
        f += 1;
        tick_at(&mut pair, &clock, &hub, &[0], f);
        // (M2 F6) B's `Leave` changes A's member filter at its stamp, so A re-runs from there; alone, it logs that
        // rollback as a console line. Only the leave's line is the row's.
        let notices: Vec<String> =
            pair[0].0.take_notices().into_iter().filter(|n| !n.starts_with("rollback:")).collect();
        assert_eq!(notices, vec![crate::leave::left(b)]);
        // A joiner's link A took before agreement named it (J), whose join then failed: it never got in, so nothing
        // says it left (the S1 harness's two joins by address at once).
        let never = MemberKey([0x5a; 32]);
        pair[0].3.lock().expect("the events").push(NetEvent::LinkUp { peer: never });
        pair[0].3.lock().expect("the events").push(NetEvent::LinkDown { peer: never });
        f += 1;
        tick_at(&mut pair, &clock, &hub, &[0], f);
        assert_eq!(pair[0].0.take_notices(), Vec::<String>::new(), "no leave for a key that was never a member");
    }

    /// The remaining member is told at once why the other went (app.md 4, @coordinator-opus). B signs its
    /// `Leave` and vanishes: (M2 F6) A holds it, so its fold has B out at once (no epoch waits on a confirmation), and
    /// when B's link drops A says B left, and pe-net's `Lost` adds nothing. Without a `Leave` in hand, a closed link
    /// says B dropped, once B is unheard on every path for [`DROP_GRACE`] too, and may be back (pe-net redials it, transport.md 6.5), and only `Lost` says nobody can come back
    /// into this session (@coordinator-opus).
    #[test]
    fn the_remaining_member_hears_at_once_why_the_other_went() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        for leaves in [true, false] {
            let hub = Hub::default();
            let mut pair = agreeing_pair(&clock, &hub);
            let mut f = 0;
            for _ in 0..120 {
                f += 1;
                tick_at(&mut pair, &clock, &hub, &[0, 1], f);
            }
            if leaves {
                pair[1].0.leave();
            }
            f += 1;
            tick_at(&mut pair, &clock, &hub, &[0, 1], f);
            for _ in 0..30 {
                f += 1;
                tick_at(&mut pair, &clock, &hub, &[0], f);
            }
            let b = pair[1].2;
            let others = if leaves { vec![] } else { vec![b] };
            assert_eq!(pair[0].0.other_members(), others, "with a Leave in hand {leaves}: A's present set");
            let lost: Arc<std::sync::Mutex<Vec<MemberKey>>> = Default::default();
            pair[0].0.set_net_hook(Box::new(LostHook(lost.clone())));
            pair[0].3.lock().expect("the events").push(NetEvent::LinkDown { peer: b });
            // Without a `Leave` in hand, once B is unheard on every path for the grace period too (the relay-news
            // ticket).
            let mut notices = Vec::new();
            for _ in 0..if leaves { 1 } else { GRACE_FRAMES } {
                f += 1;
                tick_at(&mut pair, &clock, &hub, &[0], f);
                notices.extend(pair[0].0.take_notices().into_iter().filter(|n| !n.starts_with("rollback:")));
            }
            let want = if leaves { crate::leave::left(b) } else { crate::leave::dropped(b) };
            assert_eq!(notices, vec![want], "with a Leave in hand: {leaves}");
            lost.lock().expect("the lost links").push(b);
            f += 1;
            tick_at(&mut pair, &clock, &hub, &[0], f);
            let want = if leaves { vec![] } else { vec![crate::leave::gone(b, false, &crate::leave::Rest::Ends)] };
            assert_eq!(pair[0].0.take_notices(), want, "lost, with a Leave in hand: {leaves}");
        }
    }

    /// @ticket:primordial-engine/pe-app-can-t-go-on-and-won-t-be-shared-link-mess (@engine-architect's sim-rules
    /// 1.9-1.10): at 3 players a lost link leaves the rest playing on, since 2 of 3 still make the quorum, and the
    /// console and menu say so (since M2 F6 a closed link holds no join). Another member whose link merely dropped
    /// makes the rest wait for it, and once it is back they play on again. A second lost link ends the session, and
    /// only then New session comes first.
    #[test]
    fn at_three_players_a_lost_link_lets_the_rest_play_on_and_a_second_ends_it() {
        use crate::leave::{LinkNote, Rest};
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let mut trio = agreeing(3, &clock, &hub, |_| {});
        let notes: crate::leave::LinkNotes = Default::default();
        let (sim, slot, key, events) = trio.remove(0);
        trio.insert(0, (sim.with_link_notes(notes.clone(), true), slot, key, events));
        let note = || notes.lock().unwrap().clone();
        let mut f = 0;
        for _ in 0..120 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
        }
        let (b, c) = (trio[1].2, trio[2].2);
        let _ = trio[0].0.take_notices();
        let lost: Arc<std::sync::Mutex<Vec<MemberKey>>> = Default::default();
        trio[0].0.set_net_hook(Box::new(LostHook(lost.clone())));
        type Trio = Vec<(Sim, Arc<FrameSlot>, MemberKey, Arc<std::sync::Mutex<Vec<NetEvent>>>)>;
        // A link going quiet or down is said once the member is unheard for the grace period too (the relay-news
        // ticket): B and C don't tick here, so they are unheard on every path.
        let push = |p: &mut Trio, e: Option<NetEvent>, f: &mut u64| {
            let n = if matches!(e, Some(NetEvent::LinkDown { .. } | NetEvent::LinkDegraded { .. })) {
                GRACE_FRAMES
            } else {
                1
            };
            if let Some(e) = e {
                p[0].3.lock().expect("the events").push(e);
            }
            let mut said = Vec::new();
            for _ in 0..n {
                *f += 1;
                tick_at(p, &clock, &hub, &[0], *f);
                said.extend(p[0].0.take_notices().into_iter().filter(|n| !n.starts_with("status:")));
            }
            said
        };
        assert_eq!(push(&mut trio, Some(NetEvent::LinkDown { peer: c }), &mut f), vec![crate::leave::dropped(c)]);
        lost.lock().expect("the lost links").push(c);
        assert_eq!(push(&mut trio, None, &mut f), vec![crate::leave::gone(c, true, &Rest::On)], "C lost: play on");
        let mut bc = vec![b, c];
        bc.sort();
        assert_eq!(trio[0].0.other_members(), bc, "C stays a member");
        assert_eq!(note(), Some(LinkNote::gone(c, true, &Rest::On)));
        assert!(!note().unwrap().ends, "New session doesn't come first");
        // B drops too: the rest wait for B, and the note says so; the console says B dropped.
        assert_eq!(push(&mut trio, Some(NetEvent::LinkDegraded { peer: b }), &mut f), vec![crate::leave::dropped(b)]);
        let waiting = Rest::Waiting { need: 1, dropped: vec![b] };
        assert_eq!(note(), Some(LinkNote::gone(c, true, &waiting)));
        assert_eq!(push(&mut trio, Some(NetEvent::LinkUp { peer: b }), &mut f), vec![crate::leave::back(b)]);
        assert_eq!(note(), Some(LinkNote::gone(c, true, &Rest::On)), "B back: play on");
        // B lost as well: only 1 of 3 is left, short of the quorum, so this session can't go on. B, back and never
        // said to have dropped since, is said closed once unheard for the grace period (the closed-news ticket); C
        // above was said to have dropped already, so its lost link was said closed at once.
        lost.lock().expect("the lost links").push(b);
        let said: Vec<String> = (0..GRACE_FRAMES).flat_map(|_| push(&mut trio, None, &mut f)).collect();
        assert_eq!(said, vec![crate::leave::gone(b, true, &Rest::Ends)]);
        assert_eq!(note(), Some(LinkNote::gone(b, true, &Rest::Ends)));
        assert!(note().unwrap().ends, "now New session comes first");
        // C's redial still reaches A: B's note stays, now that 2 of 3 play on.
        assert_eq!(push(&mut trio, Some(NetEvent::LinkUp { peer: c }), &mut f), vec![crate::leave::back(c)]);
        assert_eq!(note(), Some(LinkNote::gone(b, true, &Rest::On)));
        // C's link is up but C sends nothing: once A shows it as not responding, it doesn't vote either, so the rest
        // wait for it (@engine-architect's Low; crate::responding).
        for _ in 0..7 * u64::from(RATE.hz()) {
            push(&mut trio, None, &mut f);
        }
        assert_eq!(note(), Some(LinkNote::gone(b, true, &Rest::Waiting { need: 1, dropped: vec![c] })));
    }

    /// The same at 3 players for a member whose `Leave` A holds when its link drops (sim-rules 1.9). (M2 F6) No vote
    /// makes it final: it takes effect at A once linked, whether or not B's link is lost, so A says C left either way,
    /// never that changes won't be shared.
    #[test]
    fn at_three_players_a_leaver_whose_link_drops_has_left_whether_or_not_b_s_link_is_lost() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        for b_lost in [false, true] {
            let hub = Hub::default();
            let mut trio = agreeing(3, &clock, &hub, |_| {});
            let mut f = 0;
            for _ in 0..120 {
                f += 1;
                tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
            }
            let (b, c) = (trio[1].2, trio[2].2);
            let lost: Arc<std::sync::Mutex<Vec<MemberKey>>> = Default::default();
            trio[0].0.set_net_hook(Box::new(LostHook(lost.clone())));
            if b_lost {
                lost.lock().expect("the lost links").push(b);
            }
            trio[2].0.leave();
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 2], f);
            for _ in 0..30 {
                f += 1;
                tick_at(&mut trio, &clock, &hub, &[0], f);
            }
            assert_eq!(
                trio[0].0.other_members(),
                vec![b],
                "C's Leave takes effect at A once linked (B lost: {b_lost})"
            );
            trio[0].3.lock().expect("the events").push(NetEvent::LinkDown { peer: c });
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0], f);
            let notices: Vec<String> =
                trio[0].0.take_notices().into_iter().filter(|n| !n.starts_with("status:")).collect();
            assert!(notices.contains(&crate::leave::left(c)), "A says C left (B lost: {b_lost}): {notices:?}");
            assert!(!notices.contains(&crate::leave::stranded(c)), "never stranded (B lost: {b_lost}): {notices:?}");
        }
    }

    /// (M2 F6; S1's S-leave, @shader-lang) At 3 players C leaves and no link goes down here: since F6 the fold takes C
    /// out at once and pe-net refuses C's link itself, so no LinkDown may ever come. A and B still say C left, once
    /// each, from the fold's `Left` once it settles (crate::news), and a LinkDown that comes later adds nothing.
    #[test]
    fn at_three_players_a_leave_is_told_once_with_no_link_going_down() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let mut trio = agreeing(3, &clock, &hub, |_| {});
        let mut f = 0;
        for _ in 0..120 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
        }
        let c = trio[2].2;
        for s in trio.iter_mut() {
            let _ = s.0.take_notices();
        }
        trio[2].0.leave();
        f += 1;
        tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
        for _ in 0..240 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1], f);
        }
        let told = |s: &mut Sim| s.take_notices().into_iter().filter(|n| *n == crate::leave::left(c)).count();
        for i in 0..2 {
            assert_eq!(trio[i].0.other_members(), vec![trio[1 - i].2], "member {i}: C is out");
            assert_eq!(told(&mut trio[i].0), 1, "member {i} says C left, once");
        }
        trio[0].3.lock().expect("the events").push(NetEvent::LinkDown { peer: c });
        f += 1;
        tick_at(&mut trio, &clock, &hub, &[0, 1], f);
        assert_eq!(told(&mut trio[0].0), 0, "the link going down later says nothing more");
    }

    /// @ticket:primordial-engine/pe-app-don-t-tell-a-player-another-player-s-conn (@coordinator-opus's ruling,
    /// 2026-12-12): at 3 players, A's link to C goes down while C is still heard (here directly; in a session, by
    /// relayed head announcements through B, which `Agreement::last_heard` counts). C never left, so A's console says
    /// nothing about C's connection. This row shows pe-app's half with direct delivery standing in for the relay;
    /// pe-agree's half, relayed head announcements setting `last_heard`, is no_relay.rs's
    /// `a_forwarded_head_announcement_is_taken_only_if_signed_and_moving_forward` and
    /// `an_announcement_from_before_the_current_admission_is_not_taken_forwarded`, end to end
    /// `an_idle_member_across_a_dead_link_doesnt_hold_the_settled_frame` (@engine-architect, @neon-reviewer's Low 3).
    #[test]
    fn a_member_whose_link_drops_but_is_still_heard_is_not_said_to_have_dropped() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let mut trio = agreeing(3, &clock, &hub, |_| {});
        let mut f = 0;
        for _ in 0..120 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
        }
        let c = trio[2].2;
        let _ = trio[0].0.take_notices();
        trio[0].3.lock().expect("the events").push(NetEvent::LinkDown { peer: c });
        let mut said = Vec::new();
        for _ in 0..300 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
            said.extend(trio[0].0.take_notices());
        }
        assert!(!said.contains(&crate::leave::dropped(c)), "A said C dropped while C was heard: {said:?}");
    }

    /// @ticket:primordial-engine/pe-app-after-a-dead-link-outlasts-t-redial-90-s-a (@engine-architect's design read,
    /// 2026-12-12): at 3 players pe-net loses A's link to C for good (`Lost`, as after T_redial) while C is still
    /// heard (here directly; in a session, by relay). A closed link is the transport's state, not news about C: A says
    /// nothing about C's connection, and the rest don't count C out.
    #[test]
    fn a_member_whose_link_is_lost_but_is_still_heard_is_not_said_closed_or_counted_out() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let mut trio = agreeing(3, &clock, &hub, |_| {});
        let mut f = 0;
        for _ in 0..120 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
        }
        let c = trio[2].2;
        let _ = trio[0].0.take_notices();
        let lost: Arc<std::sync::Mutex<Vec<MemberKey>>> = Default::default();
        trio[0].0.set_net_hook(Box::new(LostHook(lost.clone())));
        lost.lock().expect("the lost links").push(c);
        let mut said = Vec::new();
        for _ in 0..120 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
            said.extend(trio[0].0.take_notices().into_iter().filter(|n| !n.starts_with("status:")));
        }
        assert!(said.iter().all(|n| !n.contains("connection")), "A said something of C's connection: {said:?}");
        // As A leaving sees the rest (A out): with C counted out too, 1 of 3 would be left, short of the quorum. At
        // n = 3, `rest()` alone reads `On` either way (@neon-reviewer's Medium on 2dbdfb5d7).
        assert_eq!(trio[0].0.rest_with(true), crate::leave::Rest::On, "C, heard, isn't counted out");
    }

    /// The same ticket's other half: A's link to C is lost and C goes unheard on every path (it stops). A says C's
    /// connection closed only after [`DROP_GRACE`], once, and that C is back once C is heard again.
    #[test]
    fn a_member_whose_link_is_lost_and_is_unheard_is_said_closed_after_the_grace_period_and_back_when_heard() {
        use crate::leave::Rest;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let mut trio = agreeing(3, &clock, &hub, |_| {});
        let notes: crate::leave::LinkNotes = Default::default();
        let (sim, slot, key, events) = trio.remove(0);
        trio.insert(0, (sim.with_link_notes(notes.clone(), true), slot, key, events));
        let note = || notes.lock().unwrap().clone();
        let mut f = 0;
        for _ in 0..120 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
        }
        let c = trio[2].2;
        let _ = trio[0].0.take_notices();
        let lost: Arc<std::sync::Mutex<Vec<MemberKey>>> = Default::default();
        trio[0].0.set_net_hook(Box::new(LostHook(lost.clone())));
        lost.lock().expect("the lost links").push(c);
        let closed = |said: &[String]| said.iter().filter(|n| n.contains("connection closed")).count();
        let mut said = Vec::new();
        for _ in 0..30 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1], f);
            said.extend(trio[0].0.take_notices());
        }
        assert_eq!(closed(&said), 0, "said before the grace period ran out: {said:?}");
        for _ in 0..90 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1], f);
            said.extend(trio[0].0.take_notices());
        }
        assert_eq!(said.iter().filter(|n| **n == crate::leave::gone(c, true, &Rest::On)).count(), 1, "{said:?}");
        assert_eq!(note(), Some(crate::leave::LinkNote::gone(c, true, &Rest::On)), "the lost note is up");
        said.clear();
        for _ in 0..60 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
            said.extend(trio[0].0.take_notices());
        }
        assert_eq!(said.iter().filter(|n| **n == crate::leave::back(c)).count(), 1, "back, once: {said:?}");
        assert_eq!(note(), None, "C heard again, its link still lost: the lost note comes down (@neon-reviewer's Low)");
        assert_eq!(closed(&said), 0, "{said:?}");
    }

    /// The same ticket, @engine-architect's Q2: "not responding" is judged for every present member not said to have
    /// dropped or closed, linked or relayed. At 3 players A's direct link to C is dark and down, so A hears C only
    /// through B, which pe-agree has forward C's head announcements; C's entries (its game's acting content) are held
    /// everywhere. A says C isn't responding, once, and never that C dropped.
    #[test]
    fn a_relayed_member_whose_game_stalls_is_shown_as_not_responding_not_dropped() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let mut trio = agreeing(3, &clock, &hub, |_| {});
        let (a, b, c) = (trio[0].2, trio[1].2, trio[2].2);
        let mut f = 0;
        for _ in 0..120 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
        }
        let _ = trio[0].0.take_notices();
        let now = clock.host_time_of(Frame(f)).0;
        hub.dark.lock().expect("the dark windows").extend([((a, c), (now, i64::MAX)), ((c, a), (now, i64::MAX))]);
        *hub.hold_lane.lock().expect("the hold lane") = Some(Lane::Action);
        hub.hold.lock().expect("the holds").extend([((c, a), (now, i64::MAX)), ((c, b), (now, i64::MAX))]);
        trio[0].3.lock().expect("the events").push(NetEvent::LinkDown { peer: c });
        let mut said = Vec::new();
        for _ in 0..(12 * 60) {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
            said.extend(trio[0].0.take_notices().into_iter().filter(|n| !n.starts_with("status:")));
        }
        let player = crate::leave::capitalized(crate::leave::player(c));
        let not_responding = format!("{player} isn't responding.");
        assert_eq!(said.iter().filter(|n| **n == not_responding).count(), 1, "once: {said:?}");
        assert!(!said.contains(&crate::leave::dropped(c)), "C is heard by relay: {said:?}");
    }

    /// The same ticket (@neon-reviewer's Low 1 on db48b58d8): C is said to have dropped, then comes back only to
    /// leave. Its leave is told; it isn't also said to be back, since it is no longer a member when it is heard, and
    /// its dropped note comes down from the menu.
    #[test]
    fn a_member_said_to_have_dropped_that_comes_back_to_leave_is_told_left_not_back() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let mut trio = agreeing(3, &clock, &hub, |_| {});
        let notes: crate::leave::LinkNotes = Default::default();
        let (sim, slot, key, events) = trio.remove(0);
        trio.insert(0, (sim.with_link_notes(notes.clone(), true), slot, key, events));
        let mut f = 0;
        for _ in 0..120 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
        }
        let c = trio[2].2;
        let _ = trio[0].0.take_notices();
        trio[0].3.lock().expect("the events").push(NetEvent::LinkDown { peer: c });
        for _ in 0..GRACE_FRAMES {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1], f);
        }
        assert!(trio[0].0.take_notices().contains(&crate::leave::dropped(c)), "C said to have dropped");
        trio[2].0.leave();
        let mut said = Vec::new();
        for _ in 0..240 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
            said.extend(trio[0].0.take_notices());
        }
        assert!(said.contains(&crate::leave::left(c)), "C's leave is told: {said:?}");
        assert!(!said.contains(&crate::leave::back(c)), "C, out, isn't said to be back: {said:?}");
        assert_eq!(*notes.lock().unwrap(), None, "C's dropped note comes down (@neon-reviewer's Low on 323c8412b)");
    }

    /// The same ticket, for the rest of the session (@engine-architect's review of b91bce3ad): at 3 players C's link is
    /// lost, and B's link goes quiet while B is still heard. B isn't said to have dropped, so what A says of the rest
    /// doesn't wait for B either: they play on.
    #[test]
    fn the_rest_doesn_t_wait_for_a_member_still_heard() {
        use crate::leave::Rest;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let mut trio = agreeing(3, &clock, &hub, |_| {});
        let mut f = 0;
        for _ in 0..120 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
        }
        let (b, c) = (trio[1].2, trio[2].2);
        let lost: Arc<std::sync::Mutex<Vec<MemberKey>>> = Default::default();
        trio[0].0.set_net_hook(Box::new(LostHook(lost.clone())));
        lost.lock().expect("the lost links").push(c);
        f += 1;
        tick_at(&mut trio, &clock, &hub, &[0, 1], f);
        assert_eq!(trio[0].0.rest(), Rest::On, "C lost: play on");
        trio[0].3.lock().expect("the events").push(NetEvent::LinkDegraded { peer: b });
        for _ in 0..GRACE_FRAMES {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1], f);
        }
        let said = trio[0].0.take_notices();
        assert!(!said.contains(&crate::leave::dropped(b)), "B is heard: {said:?}");
        assert_eq!(trio[0].0.rest(), Rest::On, "the rest don't wait for B, who is heard");
    }

    /// The same ticket's other half: A's link to C goes down and C goes unheard on every path (it stops). A says C
    /// dropped only after the grace period ([`DROP_GRACE`]), once, and that C is back once C is heard again.
    #[test]
    fn a_member_unheard_on_every_path_is_said_to_have_dropped_after_the_grace_period_and_back_when_heard() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let mut trio = agreeing(3, &clock, &hub, |_| {});
        let mut f = 0;
        for _ in 0..120 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
        }
        let c = trio[2].2;
        let _ = trio[0].0.take_notices();
        trio[0].3.lock().expect("the events").push(NetEvent::LinkDown { peer: c });
        let dropped = |said: &[String]| said.iter().filter(|n| **n == crate::leave::dropped(c)).count();
        let mut said = Vec::new();
        // Half the grace period: nothing yet.
        for _ in 0..30 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1], f);
            said.extend(trio[0].0.take_notices());
        }
        assert_eq!(dropped(&said), 0, "said before the grace period ran out: {said:?}");
        for _ in 0..90 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1], f);
            said.extend(trio[0].0.take_notices());
        }
        assert_eq!(dropped(&said), 1, "A says C dropped, once, within 2 s: {said:?}");
        said.clear();
        for _ in 0..60 {
            f += 1;
            tick_at(&mut trio, &clock, &hub, &[0, 1, 2], f);
            said.extend(trio[0].0.take_notices());
        }
        assert_eq!(
            said.iter().filter(|n| **n == crate::leave::back(c)).count(),
            1,
            "A says C is back, once, when C is heard again: {said:?}"
        );
        assert_eq!(dropped(&said), 0, "nothing more about a drop: {said:?}");
    }

    /// @ticket:primordial-engine/friend-test-rejoining-after-a-drop-is-refused-wi (@coordinator-opus), with
    /// the redial (@ticket:primordial-engine/pe-net-pe-app-redial-a-member-s-link-after-an-ou): at n = 2 a member that
    /// drops without a `Leave` comes back if its link does, on the same connection or a redialled one, and can't once
    /// pe-net has lost it. The opener's console and menu say so as it happens: a quiet link "dropped" with the time it
    /// has to come back, "back" if it does, nothing new when the link closes and pe-net redials it, "back" again on
    /// the redialled link, and once pe-net loses it, that the other can't rejoin and New session makes a new invite.
    /// That note stays, unless the other side's redial still reaches this one.
    #[test]
    fn a_dropped_member_is_told_on_the_console_and_the_menu_and_a_lost_link_says_to_start_a_new_session() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let mut pair = agreeing_pair(&clock, &hub);
        let notes: crate::leave::LinkNotes = Default::default();
        let (sim, slot, key, events) = pair.remove(0);
        pair.insert(0, (sim.with_link_notes(notes.clone(), true), slot, key, events));
        let note = || notes.lock().unwrap().clone();
        let mut f = 0;
        for _ in 0..120 {
            f += 1;
            tick_at(&mut pair, &clock, &hub, &[0, 1], f);
        }
        let b = pair[1].2;
        let _ = pair[0].0.take_notices();
        let lost: Arc<std::sync::Mutex<Vec<MemberKey>>> = Default::default();
        pair[0].0.set_net_hook(Box::new(LostHook(lost.clone())));
        type Pair = Vec<(Sim, Arc<FrameSlot>, MemberKey, Arc<std::sync::Mutex<Vec<NetEvent>>>)>;
        // A link going quiet or down is said once B is unheard for the grace period too (the relay-news ticket): B
        // doesn't tick here, so it is unheard on every path. The waits take this row past 5 s of B's silence, so once
        // B's link is up again crate::responding also says B isn't responding, which this row doesn't check.
        let push = |p: &mut Pair, e: NetEvent, f: &mut u64| {
            let n =
                if matches!(e, NetEvent::LinkDown { .. } | NetEvent::LinkDegraded { .. }) { GRACE_FRAMES } else { 1 };
            p[0].3.lock().expect("the events").push(e);
            let mut said = Vec::new();
            for _ in 0..n {
                *f += 1;
                tick_at(p, &clock, &hub, &[0], *f);
                let shown = p[0].0.take_notices().into_iter();
                said.extend(shown.filter(|n| !n.starts_with("status:") && !n.ends_with("isn't responding.")));
            }
            said
        };
        let dropped = crate::leave::dropped(b);
        assert_eq!(push(&mut pair, NetEvent::LinkDegraded { peer: b }, &mut f), vec![dropped.clone()]);
        assert_eq!(note(), Some(crate::leave::LinkNote::dropped(b)));
        assert_eq!(push(&mut pair, NetEvent::LinkUp { peer: b }, &mut f), vec![crate::leave::back(b)]);
        assert_eq!(note(), None, "back: the note comes down");
        assert_eq!(push(&mut pair, NetEvent::LinkDegraded { peer: b }, &mut f), vec![dropped.clone()]);
        assert!(
            push(&mut pair, NetEvent::LinkDown { peer: b }, &mut f).is_empty(),
            "closed and redialled: still dropped"
        );
        assert_eq!(note(), Some(crate::leave::LinkNote::dropped(b)));
        assert_eq!(push(&mut pair, NetEvent::LinkUp { peer: b }, &mut f), vec![crate::leave::back(b)], "redialled");
        assert_eq!(note(), None);
        // A close with no quiet before it (a stateless reset) says it dropped too.
        assert_eq!(push(&mut pair, NetEvent::LinkDown { peer: b }, &mut f), vec![dropped]);
        lost.lock().expect("the lost links").push(b);
        let gone = crate::leave::gone(b, true, &crate::leave::Rest::Ends);
        assert_eq!(push(&mut pair, NetEvent::LinkDegraded { peer: b }, &mut f), vec![gone], "lost: can't rejoin");
        assert_eq!(note(), Some(crate::leave::LinkNote::gone(b, true, &crate::leave::Rest::Ends)));
        assert!(push(&mut pair, NetEvent::LinkDegraded { peer: b }, &mut f).is_empty(), "nor does it drop again");
        assert_eq!(
            note(),
            Some(crate::leave::LinkNote::gone(b, true, &crate::leave::Rest::Ends)),
            "the lost link's note stays"
        );
        assert_eq!(push(&mut pair, NetEvent::LinkUp { peer: b }, &mut f), vec![crate::leave::back(b)], "B's redial");
        assert_eq!(note(), None, "the note comes down");
    }

    /// F3 S1 (@engine-architect's M1 on fc24bc9c): at n = 2, B stalls for 20 s, past the receivers' pending cap for A's
    /// entries (about 15 s of A's hands at the floor), then runs again. A's hands go in at the floor throughout, never
    /// held, and once B is back, finality resumes on equal roots within a few seconds: the stand-still doesn't feed
    /// itself. B, behind for the freeze delay (3 s here), says so, and at n = 2 it doesn't freeze (F3 S5, ruling "2"):
    /// the notice comes once, the status says the session confirms late, and it comes down once B has caught up.
    /// Sized for pe-agree's four-second pending cap, its default until the friend test's stopgap raised it to forty
    /// (@coordinator-opus), so it pins that: a 20 s stall stays far inside the forty seconds' 10,200.
    #[test]
    fn a_member_stalled_past_the_pending_cap_comes_back_and_finality_resumes() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let hub = Hub::default();
        let mut pair = agreeing_pair_with(&clock, &hub, |c| c.backlog_s = 4.0);
        let status = Arc::new(pe_render::notices::StatusLine::default());
        for i in 0..2 {
            let (s, slot, me, events) = pair.remove(i);
            let mut s = s.with_diverge(pe_diverge::Config::default(), None).expect("pe-diverge").with_freeze_after(3.0);
            if i == 1 {
                s = s.with_status(status.clone());
            }
            pair.insert(i, (s, slot, me, events));
        }
        let hz = u64::from(RATE.hz());
        let mut f = 0;
        for _ in 0..2 * hz {
            f += 1;
            tick_at(&mut pair, &clock, &hub, &[0, 1], f);
        }
        let (inputs, refused) = (pair[0].0.stats().inputs, pair[0].0.stats().inputs_refused);
        let stall = 20 * hz;
        for _ in 0..stall {
            f += 1;
            tick_at(&mut pair, &clock, &hub, &[0], f);
        }
        let a = pair[0].0.stats();
        let (inputs, refused) = (a.inputs - inputs, a.inputs_refused - refused);
        let gap = (hz / HAND_FLOOR_HZ).max(1);
        println!(
            "stall of {stall} frames: A sent {inputs} hand inputs ({refused} refused), {} paced, {} thinned; A \
             backlogged: {}",
            a.hands_paced,
            a.hands_floor_thinned,
            pair[0].0.agree.backlogged()
        );
        assert_eq!(a.hands_paced, 0, "A's hands are never held");
        assert!(inputs + refused >= 2 * (stall / gap) - 4, "A's hands went in at the floor: {inputs} + {refused}");
        let (mut resumed, mut shown_late, mut longest_tick) = (None, 0u64, 0u64);
        let back = f;
        for _ in 0..30 * hz {
            f += 1;
            tick_at(&mut pair, &clock, &hub, &[0, 1], f);
            let fin = pair[0].1.newest().and_then(|v| v.final_frame).map_or(0, |x| x.0);
            if resumed.is_none() && fin + hz >= f {
                resumed = Some(f - back);
            }
            if status.get().is_some_and(|t| t.contains("confirming")) {
                shown_late += 1;
            }
            longest_tick = longest_tick.max(pair[0].0.stats().phases.longest_tick_ns);
        }
        let notices = pair[1].0.take_notices();
        println!(
            "finality back within 1 s of the present {resumed:?} frames after B came back; A's longest tick {} ms; B \
             showed 'confirming late' on {shown_late} frames; notices {notices:?}",
            longest_tick / 1_000_000
        );
        assert!(resumed.is_some_and(|r| r <= 10 * hz), "finality resumes within 10 s of B's return: {resumed:?}");
        for (i, (s, _, _, _)) in pair.iter().enumerate() {
            let d = s.diverge_counters().expect("pe-diverge");
            assert_eq!((d.episodes, d.desyncs), (0, 0), "member {i}: {d:?}");
        }
        assert!(
            notices.iter().filter(|n| n.starts_with("slow:")).count() <= 1,
            "one notice per slow stint: {notices:?}"
        );
        assert!(!status.get().is_some_and(|t| t.contains("confirming")), "no vote wording (M2 A4 S2)");
        assert!(!status.get().is_some_and(|t| t.starts_with("Behind by")), "the status came down once B caught up");
    }

    /// M1 redo F2 (@item:primordial-engine/m1-redo-f2-an-unconfirmed-leave-kept-a-s-hands-h): B signs its `Leave`
    /// and its link drops before A confirms E. B stays in A's epoch, so A finalizes nothing more, and pe-agree's backlog
    /// pacing counts B as a member that never acknowledges A's entries. A was told it can keep playing, so its hands
    /// keep going in. Since F3's S1 no member's hands are ever held, whether B left unconfirmed or only dropped (it may
    /// come back), and since v0.1.3 P2-2 none are thinned either: both hands go every frame.
    #[test]
    fn a_member_left_alone_by_an_unconfirmed_leave_keeps_its_hands() {
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        for leaves in [true, false] {
            let hub = Hub::default();
            let mut pair = agreeing_pair(&clock, &hub);
            let mut f = 0;
            for _ in 0..120 {
                f += 1;
                tick_at(&mut pair, &clock, &hub, &[0, 1], f);
            }
            if leaves {
                pair[1].0.leave();
            }
            f += 1;
            tick_at(&mut pair, &clock, &hub, &[0, 1], f);
            let b = pair[1].2;
            pair[0].3.lock().expect("the events").push(NetEvent::LinkDown { peer: b });
            let (inputs, paced) = (pair[0].0.stats().inputs, pair[0].0.stats().hands_paced);
            for _ in 0..600 {
                f += 1;
                tick_at(&mut pair, &clock, &hub, &[0], f);
            }
            // (M2 F6) A held B's `Leave`: its fold has B out at once. Without one, B stays present.
            let others = if leaves { vec![] } else { vec![b] };
            assert_eq!(pair[0].0.other_members(), others, "with a Leave in hand {leaves}: A's present set");
            let (inputs, paced) = (pair[0].0.stats().inputs - inputs, pair[0].0.stats().hands_paced - paced);
            let (refused, thinned) = (pair[0].0.stats().inputs_refused, pair[0].0.stats().hands_floor_thinned);
            println!(
                "with a Leave in hand {leaves}: {inputs} hand inputs ({refused} refused), {paced} frames paced, {thinned} thinned in 600"
            );
            let gap = (u64::from(RATE.hz()) / HAND_FLOOR_HZ).max(1);
            assert_eq!(paced, 0, "A's hands are never held (F3 S1)");
            assert!(inputs >= 2 * (590 / gap), "A's hands keep going in, at the floor or better: {inputs}");
            assert_eq!(refused, 0, "and agreement takes them");
        }
    }

    /// The quit on the simulation thread (app.md 4). A world alone has nobody to wait for: its `Leave` settles at once.
    /// A member whose peer never answers waits for its bound (set short here), then says the peer hadn't confirmed it.
    #[test]
    fn the_quit_waits_for_the_confirmation_or_its_bound() {
        let host = clock::shared();
        let frames: Arc<dyn FrameClock> = Arc::new(LocalClock::new(host(), RATE));
        let (s, _slot) = in_the_ball_pit(frames.clone(), Budget::new(RATE));
        let s = s.with_local(crate::world::DEV_MEMBER, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])));
        let t = spawn(s, host.clone(), 16 << 20).expect("spawned");
        thread::sleep(Duration::from_millis(100));
        let mut lines = Vec::new();
        let (outcome, stats) = t.leave_and_stop(&mut |l| lines.push(l.to_string()));
        assert!(matches!(outcome, LeaveOutcome::Settled { .. }), "{outcome:?}");
        assert_eq!(lines, ["leaving the session…", "left the session."]);
        assert_eq!(stats.expect("joined").leave_refused, 0);

        let hub = Hub::default();
        let mut pair = agreeing_pair(&frames, &hub);
        let (b, a) = (pair.pop().expect("B"), pair[0].2);
        let t = spawn(b.0.with_leave_wait(Some(Duration::from_millis(300))), host.clone(), 16 << 20).expect("spawned");
        thread::sleep(Duration::from_millis(100));
        let mut lines = Vec::new();
        let started = Instant::now();
        let (outcome, stats) = t.leave_and_stop(&mut |l| lines.push(l.to_string()));
        assert_eq!(outcome, LeaveOutcome::Unconfirmed { others: vec![a] });
        assert!(started.elapsed() >= Duration::from_millis(300), "{:?}", started.elapsed());
        let unconfirmed = crate::leave::left_unconfirmed(&[a], &crate::leave::Rest::Ends);
        assert_eq!(lines, ["leaving the session…".to_string(), unconfirmed]);
        stats.expect("joined");

        // At 3 players the other two confirm it without the leaver and go on (sim-rules 1.9, @engine-architect).
        let hub = Hub::default();
        let mut trio = agreeing(3, &frames, &hub, |_| {});
        let (c, mut others) = (trio.pop().expect("C"), vec![trio[0].2, trio[1].2]);
        others.sort();
        let t = spawn(c.0.with_leave_wait(Some(Duration::from_millis(300))), host, 16 << 20).expect("spawned");
        thread::sleep(Duration::from_millis(100));
        let mut lines = Vec::new();
        let (outcome, stats) = t.leave_and_stop(&mut |l| lines.push(l.to_string()));
        assert_eq!(outcome, LeaveOutcome::Unconfirmed { others: others.clone() });
        let on = crate::leave::left_unconfirmed(&others, &crate::leave::Rest::On);
        assert_eq!(lines, ["leaving the session…".to_string(), on]);
        stats.expect("joined");
    }

    /// A `Leave` that agreement refuses every time never goes out, so the quit doesn't claim it left unconfirmed: it
    /// says the leave couldn't be sent and the others will see a dropped connection (@design-reviewer's Low 1).
    #[test]
    fn a_leave_that_never_goes_out_says_so() {
        let host = clock::shared();
        let frames: Arc<dyn FrameClock> = Arc::new(LocalClock::new(host(), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, frames.clone(), runner()).expect("pit");
        let agree = SoloAgreement::new(LineId::origin());
        agree.refuse_protocol.store(true, Ordering::Relaxed);
        let slot = Arc::new(FrameSlot::new());
        let s = Sim::new(Box::new(agree), replica, frames, slot, Budget::new(RATE))
            .with_local(me, [7; 32], Arc::new(StillHands([0.0, 1.0, -0.4])))
            .with_leave_wait(Some(Duration::from_millis(300)));
        let t = spawn(s, host, 16 << 20).expect("spawned");
        thread::sleep(Duration::from_millis(100));
        let mut lines = Vec::new();
        let (outcome, stats) = t.leave_and_stop(&mut |l| lines.push(l.to_string()));
        assert_eq!(outcome, LeaveOutcome::NotSent { others: Vec::new() });
        assert_eq!(lines, ["leaving the session…".to_string(), crate::leave::leave_not_sent(&[])]);
        assert!(stats.expect("joined").leave_refused > 0, "each tick tried again");
    }

    /// (@engine-architect's GO 2, @neon-reviewer's Low 5) A `Leave` agreement refuses says why on the console once per
    /// reason, not once a tick: many refusals of the same kind give one line.
    #[test]
    fn a_refused_leave_says_why_once_per_reason() {
        let host = clock::shared();
        let frames: Arc<dyn FrameClock> = Arc::new(LocalClock::new(host(), RATE));
        let me = crate::world::DEV_MEMBER;
        let replica = crate::world::open_ball_pit(7, me, RATE, frames.clone(), runner()).expect("pit");
        let agree = SoloAgreement::new(LineId::origin());
        agree.refuse_protocol.store(true, Ordering::Relaxed);
        let slot = Arc::new(FrameSlot::new());
        let mut s = Sim::new(Box::new(agree), replica, frames, slot, Budget::new(RATE)).with_local(
            me,
            [7; 32],
            Arc::new(StillHands([0.0, 1.0, -0.4])),
        );
        s.leave();
        let mut notices = Vec::new();
        for _ in 0..8 {
            thread::sleep(Duration::from_millis(20));
            let _ = s.tick(host());
            notices.extend(s.take_notices());
        }
        let refused: Vec<&String> = notices.iter().filter(|n| n.starts_with("leave: agreement refused")).collect();
        assert_eq!(refused.len(), 1, "{notices:?}");
        assert!(s.stats().leave_refused >= 2, "refused {} times", s.stats().leave_refused);
    }

    /// One frame of A's view in a drain run: its frame, B's faster hand's speed, the fastest ball's speed in it and
    /// each ball's speed.
    #[derive(Clone, Debug)]
    struct DrainFrame {
        frame: u64,
        hand: f32,
        ball: f32,
        /// Each ball's speed, by id, in the view's order.
        balls: Vec<(pe_seams::ObjectId, f32)>,
        /// The gap between B's hands and the nearest ball, surface to surface, in m.
        near: f64,
    }

    /// A drain run: each frame A's view advanced by, B's lead after each present frame's tick, and B's stats.
    struct DrainRun {
        view: Vec<DrainFrame>,
        /// From present frame 1.
        leads: Vec<u64>,
        stats: SimStats,
    }

    impl DrainRun {
        /// The stamp of B's entries at the present `f` (from 1): a stamp that stands still is the same either way.
        fn stamp(&self, f: u64) -> u64 {
            f + self.leads[(f - 1) as usize]
        }

        /// The present frames at which B shed a frame of lead.
        fn sheds(&self) -> Vec<u64> {
            (2..=self.leads.len() as u64).filter(|&f| self.leads[f as usize - 1] < self.leads[f as usize - 2]).collect()
        }

        /// The shortest gap between two sheds, in frames.
        fn shortest_shed(&self) -> Option<u64> {
            self.sheds().windows(2).map(|w| w[1] - w[0]).min()
        }

        /// The first present frame with no lead.
        fn gone(&self) -> Option<u64> {
            self.leads.iter().position(|&l| l == 0).map(|i| i as u64 + 1)
        }

        /// The view frames at which A plays what B stamped at the presents `from..=to`: A plays stamp `s` at its view
        /// frame `s + 1`.
        fn played(&self, from: u64, to: u64) -> std::ops::RangeInclusive<u64> {
            self.stamp(from) + 1..=self.stamp(to) + 1
        }

        /// B's faster hand's speeds at A over the view frames `frames`.
        fn hand(&self, frames: &std::ops::RangeInclusive<u64>) -> Vec<f32> {
            self.view.iter().filter(|d| frames.contains(&d.frame)).map(|d| d.hand).collect()
        }

        /// The fastest ball A sees over the view frames `frames`.
        fn ball(&self, frames: &std::ops::RangeInclusive<u64>) -> f32 {
            self.view.iter().filter(|d| frames.contains(&d.frame)).map(|d| d.ball).fold(0.0, f32::max)
        }

        /// The fastest any one ball moves over three view frames running within `frames`, as the mean of its three
        /// speeds, with the view frame in the middle: a strike's effect, the speed it leaves a ball at across the
        /// contact, without the one-frame spikes of the contact solve (@engine-architect). Only three consecutive
        /// frames count: a window across a frame the view skipped is passed over (@fable-reviewer).
        fn ball3(&self, frames: &std::ops::RangeInclusive<u64>) -> (f32, u64) {
            let run: Vec<&DrainFrame> = self.view.iter().filter(|d| frames.contains(&d.frame)).collect();
            let speed = |d: &DrainFrame, i: usize, id| match d.balls.get(i) {
                Some(&(j, v)) if j == id => Some(v),
                _ => d.balls.iter().find(|b| b.0 == id).map(|b| b.1),
            };
            let mut top = (0.0f32, 0);
            for w in run.windows(3).filter(|w| w[2].frame == w[0].frame + 2) {
                for (i, &(id, v)) in w[1].balls.iter().enumerate() {
                    if let (Some(a), Some(c)) = (speed(w[0], i, id), speed(w[2], i, id))
                        && (a + v + c) / 3.0 > top.0
                    {
                        top = ((a + v + c) / 3.0, w[1].frame);
                    }
                }
            }
            top
        }
    }

    /// Two pe-agree members on a fast link (25 ms each way) for `frames` frames: A still, B's hands fed by `hands`. B
    /// starts with `lead` frames of lead (`None`: stamp-ahead off), which the reports, finding no delay, soon drain.
    fn drain_run(lead: Option<u64>, hands: Arc<dyn pe_seams::HandFeed>, frames: u64) -> DrainRun {
        drain_run_with(lead, hands, frames, None, None)
    }

    /// [`drain_run`] with each member's frame cost fixed at `cost` (`None`: measured), as on a loaded machine but the
    /// same every run, and the coalescer's window at `window` (`None`: [`crate::coalesce::WINDOW`]).
    fn drain_run_with(
        lead: Option<u64>,
        hands: Arc<dyn pe_seams::HandFeed>,
        frames: u64,
        cost: Option<Duration>,
        window: Option<Duration>,
    ) -> DrainRun {
        use crate::stamp::{LeadConfig, StampLead};
        use pe_agree::Node;
        use pe_seams::Pos;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let (a, b) = (keys.key(0), keys.key(1));
        hub.delay.lock().expect("the delays").insert((a, b), 25_000_000);
        hub.delay.lock().expect("the delays").insert((b, a), 25_000_000);
        let mut sims = Vec::new();
        for i in 0..2 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let world = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), Pos::ORIGIN, 8);
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let slot = Arc::new(FrameSlot::new());
            let feed: Arc<dyn pe_seams::HandFeed> =
                if i == 0 { Arc::new(StillHands([-0.5, 1.0, -0.4])) } else { hands.clone() };
            let budget = cost.map_or_else(|| Budget::new(RATE), |c| Budget::new(RATE).with_fixed_cost(c));
            let mut sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), budget)
                .with_coalesce_window(window.unwrap_or(crate::coalesce::WINDOW))
                .with_local(me, keys.nonce(i, 0), feed)
                .with_transport(Box::new(Port::new(me, hub.clone())), None);
            if i == 1 {
                sim = sim.with_stamp_lead(lead.map(|n| StampLead::fixed(LeadConfig::m1(RATE), n)));
            }
            sims.push((sim, slot));
        }
        let speed = |v: [f32; 3]| v.iter().map(|c| c * c).sum::<f32>().sqrt();
        let (mut view, mut leads, mut last) = (Vec::new(), Vec::new(), None);
        for f in 1..=frames {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            sims[0].0.tick(now);
            sims[1].0.tick(now);
            leads.push(sims[1].0.stats().lead);
            let Some(v) = sims[0].1.newest() else { continue };
            if last == Some(v.frame) {
                continue;
            }
            last = Some(v.frame);
            let hands = v.objects.iter().filter(|o| o.hand_of.is_some_and(|(m, _)| m == b));
            let balls: Vec<(pe_seams::ObjectId, f32)> =
                v.objects.iter().filter(|o| o.hand_of.is_none()).map(|o| (o.id, speed(o.linear_velocity))).collect();
            let near = v
                .objects
                .iter()
                .filter(|o| o.hand_of.is_some_and(|(m, _)| m == b))
                .flat_map(|h| {
                    v.objects.iter().filter(|o| o.hand_of.is_none() && o.radius < 0.1).map(move |o| {
                        let d: f64 = (o.pos - h.pos).0.iter().map(|c| c * c).sum::<f64>().sqrt();
                        d - f64::from(o.radius) - f64::from(h.radius)
                    })
                })
                .fold(f64::INFINITY, f64::min);
            view.push(DrainFrame {
                frame: v.frame.0,
                hand: hands.map(|o| speed(o.linear_velocity)).fold(0.0, f32::max),
                ball: balls.iter().map(|b| b.1).fold(0.0, f32::max),
                balls,
                near,
            });
        }
        DrainRun { view, leads, stats: sims[1].0.stats().clone() }
    }

    fn median(mut v: Vec<f32>) -> f32 {
        v.sort_by(f32::total_cmp);
        v.get(v.len() / 2).copied().unwrap_or(0.0)
    }

    /// The other player's hand moves at a loaded machine as it does when every late pose rolls back at once
    /// (@ticket:primordial-engine/pe-app-drain-strike-test-fails-on-a-loaded-machi; @coordinator-opus, after
    /// @fable-reviewer). Once B's lead is gone, its poses reach A about 1.5 frames late, and the coalescer holds each
    /// such rollback for up to [`crate::coalesce::WINDOW`]. Each member's frame cost is fixed at 1 ms, as on a loaded
    /// machine, which brings the drain's last sheds inside the window.
    ///
    /// Red [V, release, on batch A 9ef05953a and main 24df04b91]: B's hand at A stepped in 100 ms steps, still for
    /// five or six ticks and then 6x its tracking speed for one (fastest 4.147 against 0.691 m/s with the window at 0).
    #[test]
    #[cfg_attr(debug_assertions, ignore = "two 36 s runs of two members in the ball pit: release (--include-ignored)")]
    fn a_held_late_pose_moves_the_other_players_hand_as_one_rolled_back_at_once_on_a_loaded_machine() {
        let sweep = || SweepHands::until(HostTime(i64::MAX));
        let frames = 36 * 60;
        let cost = Some(Duration::from_millis(1));
        let held = drain_run_with(Some(180), Arc::new(sweep()), frames, cost, None);
        let each = drain_run_with(Some(180), Arc::new(sweep()), frames, cost, Some(Duration::ZERO));
        let gone = held.gone().expect("the lead drained");
        let draining = held.played(held.sheds().first().copied().expect("a shed"), gone - 1);
        let after = held.played(gone, frames - 1);
        let fastest = |r: &DrainRun, f: &std::ops::RangeInclusive<u64>| r.hand(f).into_iter().fold(0.0f32, f32::max);
        let first = |r: &DrainRun| r.ball(&r.played(1, 180));
        let rows = [
            ("while draining", fastest(&held, &draining), fastest(&each, &draining)),
            ("after the drain", fastest(&held, &after), fastest(&each, &after)),
            ("the first turn's fastest ball", first(&held), first(&each)),
        ];
        println!(
            "held against rolled back at once (window 0), 1 ms frames: {rows:.3?}; held stats {:?}",
            held.stats.coalesce
        );
        assert!(held.stats.coalesce.held > 0, "the coalescer held nothing: {:?}", held.stats.coalesce);
        for (what, h, e) in rows {
            assert!((h - e).abs() <= 1e-3, "{what}: {h:.3} m/s held, {e:.3} rolled back at once");
        }
    }

    /// A hand that stops dead beside a ball while its late poses are held doesn't knock it (@fable-reviewer's row for
    /// the coalescer's hand set). B's hands sweep through the pit; they stop at the first present after the drain at
    /// which A, with every late pose rolled back at once, sees a hand within 3 cm of a ball and closing, or at one of the
    /// five presents before it (every phase of the coalescer's window, the longest hold included). A body that
    /// coasted on for the whole window (100 ms, about 6 cm at the sweep's speed) would reach it; held, the newest pose
    /// is written at each tick, so the body coasts past the last pose only for the lateness, as rolled back at once.
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "thirteen 36 s runs of two members in the ball pit: release (--include-ignored)"
    )]
    fn a_hand_that_stops_dead_beside_a_ball_while_its_late_poses_are_held_does_not_knock_it() {
        let clock = LocalClock::new(HostTime(0), RATE);
        let frames = 36 * 60;
        let cost = Some(Duration::from_millis(1));
        let probe = drain_run_with(
            Some(180),
            Arc::new(SweepHands::until(HostTime(i64::MAX))),
            frames,
            cost,
            Some(Duration::ZERO),
        );
        let gone = probe.gone().expect("the lead drained");
        let closing = probe
            .view
            .windows(2)
            .find(|w| w[0].frame > gone + 2 && w[0].frame + 60 < frames && w[0].near < 0.03 && w[1].near < w[0].near);
        let Some(at) = closing.map(|w| &w[0]) else { panic!("no hand closed on a ball after the drain") };
        // A plays B's present p at its view frame p + 1. The stop at each of six presents before it, one per phase of the
        // coalescer's window (6 frames at 60 Hz): one of them comes just after a release, where the hold is longest.
        for k in 0..6 {
            let stop = at.frame - 1 - k;
            let sweep = || SweepHands::until(clock.host_time_of(Frame(stop)));
            let held = drain_run_with(Some(180), Arc::new(sweep()), frames, cost, None);
            let each = drain_run_with(Some(180), Arc::new(sweep()), frames, cost, Some(Duration::ZERO));
            let after = held.played(stop, (stop + 60).min(frames - 1));
            let nearest = |r: &DrainRun| {
                r.view.iter().filter(|v| after.contains(&v.frame)).map(|v| v.near).fold(f64::INFINITY, f64::min)
            };
            let (ball, gap) = ((held.ball(&after), each.ball(&after)), (nearest(&held), nearest(&each)));
            println!(
                "B's hands stop at {stop}; over view frames {after:?}: fastest ball {:.3} held, {:.3} rolled back at once; 
                 nearest gap {:.4} held, {:.4} rolled back at once",
                ball.0, ball.1, gap.0, gap.1
            );
            assert!(
                ball.0 <= ball.1 + 1e-3,
                "stop at {stop}, a knock: {:.3} m/s held, {:.3} rolled back at once",
                ball.0,
                ball.1
            );
            assert!(
                (gap.0 - gap.1).abs() <= 1e-3,
                "stop at {stop}: nearest gap {:.4} held, {:.4} rolled back at once",
                gap.0,
                gap.1
            );
        }
    }

    /// What B does in a walk run ([`walk_run_with`]).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Walk {
        /// Walks forward at full stick, and stops at the plan's `stop`.
        Stop,
        /// Walks a curve, never stopping: the stick sways left and right and its strength varies, while the heading
        /// turns steadily.
        Steer,
        /// Room-scale: the stick at rest, the head walks 1 m/s along rig x until `stop`.
        Room,
        /// Stands, the stick at rest, the head swaying 3 cm at 0.5 Hz.
        Sway,
        /// Walks forward at full stick, then at the plan's `stop` full right, in one sample (WASD's W to D).
        Sidestep,
        /// Walks forward at full stick, and at the plan's `stop` the heading steps a quarter turn in one sample.
        Turn,
    }

    /// A walk run's plan: what B does, when it stops, and a jump press, if any.
    #[derive(Clone, Copy, Debug)]
    struct WalkPlan {
        walk: Walk,
        stop: Frame,
        jump: Option<Frame>,
        /// The link's one-way delay, ms (25 by default).
        link_ms: i64,
    }

    impl WalkPlan {
        fn new(walk: Walk) -> WalkPlan {
            WalkPlan { walk, stop: Frame(240), jump: None, link_ms: 25 }
        }
    }

    /// B walks on the plane (a player body, `Move` and `BodyHand` inputs every frame) for 4 s, then stops, on a fast
    /// link with no stamp-ahead, so its inputs reach A late and the coalescer holds them. Each view frame: how fast
    /// A draws B's body parts and hands moving, from their places in consecutive views. B follows `plan`; also A's
    /// rollbacks over the run.
    fn walk_run_with(
        window: Option<Duration>,
        cost: Option<Duration>,
        frames: u64,
        plan: WalkPlan,
    ) -> (Vec<(u64, f32, f32)>, u64) {
        let (out, rollbacks, _, _) = walk_run_full(window, cost, frames, plan);
        (out, rollbacks)
    }

    /// A walk run's drawn speeds per view frame (body, hands), A's rollbacks, B's body root's place per view, and A's
    /// coalescer's counts.
    type WalkRun = (Vec<(u64, f32, f32)>, u64, Vec<(u64, Pos)>, crate::coalesce::CoalesceStats);

    /// [`walk_run_with`], plus B's body root's place in each of A's views (its lowest id).
    fn walk_run_full(window: Option<Duration>, cost: Option<Duration>, frames: u64, plan: WalkPlan) -> WalkRun {
        use pe_agree::Node;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        struct Feed {
            plan: WalkPlan,
            stop: HostTime,
            jump: Option<HostTime>,
        }
        impl pe_seams::MoveFeed for Feed {
            fn move_at(&self, at: HostTime) -> Option<MoveInput> {
                let t = at.0 as f64 * 1e-9;
                let head_x = match self.plan.walk {
                    Walk::Room => t.min(self.stop.0 as f64 * 1e-9),
                    Walk::Sway => 0.03 * (t * std::f64::consts::PI).sin(),
                    Walk::Stop | Walk::Steer | Walk::Sidestep | Walk::Turn => 0.0,
                } as f32;
                let stick = match self.plan.walk {
                    Walk::Stop if at < self.stop => [0.0, 1.0],
                    Walk::Sidestep if at >= self.stop => [1.0, 0.0],
                    Walk::Sidestep | Walk::Turn => [0.0, 1.0],
                    Walk::Steer => [(0.4 * (t * 1.3).sin()) as f32, (0.8 + 0.2 * (t * 0.7).sin()) as f32],
                    _ => [0.0, 0.0],
                };
                let heading = match self.plan.walk {
                    Walk::Steer => (t * 0.5 / std::f64::consts::TAU * 4_294_967_296.0) as u64 as u32,
                    Walk::Turn if at >= self.stop => 1 << 30,
                    _ => 0,
                };
                Some(MoveInput {
                    sampled_at: at,
                    stick,
                    stick_yaw: 0.0,
                    heading,
                    jumps: u32::from(self.jump.is_some_and(|j| at >= j)),
                    head: pe_seams::RigPose { position: [head_x, 1.6, 0.0], orientation: [0.0, 0.0, 0.0, 1.0] },
                    tracked: true,
                })
            }
        }
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(11, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let (a, b) = (keys.key(0), keys.key(1));
        hub.delay.lock().expect("the delays").insert((a, b), plan.link_ms * 1_000_000);
        hub.delay.lock().expect("the delays").insert((b, a), plan.link_ms * 1_000_000);
        let mut world = pe_world::preset::plane_on(line, 7, pe_world::BlobStore::default(), Pos::ORIGIN);
        let all = pe_world::perm::ADMIN | pe_world::perm::EDIT | pe_world::perm::AGENT;
        for &m in &members {
            let spawn = world.join_spawn();
            world.admit(line, m, all, Frame(0), spawn).expect("admitted");
        }
        let mut sims = Vec::new();
        for i in 0..2 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let node = Node::new(
                crate::genesis::world_node(line, members.clone(), genesis),
                Box::new(keys.signer(i)),
                Box::new(keys.clone()),
                HostTime(0),
            );
            let replica =
                crate::world::ball_pit(world.clone(), &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let slot = Arc::new(FrameSlot::new());
            let budget = cost.map_or_else(|| Budget::new(RATE), |c| Budget::new(RATE).with_fixed_cost(c));
            let mut sim = Sim::new(Box::new(node), replica, clock.clone(), slot.clone(), budget)
                .with_coalesce_window(window.unwrap_or(crate::coalesce::WINDOW))
                .with_local(me, keys.nonce(i, 0), Arc::new(StillHands([0.2, 1.2, -0.4])))
                .with_transport(Box::new(Port::new(me, hub.clone())), None);
            if i == 1 {
                let feed =
                    Feed { plan, stop: clock.host_time_of(plan.stop), jump: plan.jump.map(|j| clock.host_time_of(j)) };
                sim = sim.with_moves(Arc::new(feed));
            }
            sims.push((sim, slot));
        }
        // Drawn speeds: how far B's body (its root) and its hands moved between A's views, per second.
        type Places = (Frame, Vec<(ObjectId, Pos)>);
        let (mut out, mut last): (Vec<(u64, f32, f32)>, Option<Places>) = (Vec::new(), None);
        let mut roots: Vec<(u64, Pos)> = Vec::new();
        for f in 1..=frames {
            let now = clock.host_time_of(Frame(f));
            hub.now.store(now.0, Ordering::SeqCst);
            sims[0].0.tick(now).expect("ticked");
            sims[1].0.tick(now).expect("ticked");
            let Some(v) = sims[0].1.newest() else { continue };
            if last.as_ref().is_some_and(|(lf, _)| *lf == v.frame) {
                continue;
            }
            let now_at: Vec<(ObjectId, Pos, bool)> = v
                .objects
                .iter()
                .filter(|o| o.hand_of.is_some_and(|(m, _)| m == b) || (o.body_of == Some(b) && o.hand_of.is_none()))
                .map(|o| (o.id, o.pos, o.hand_of.is_some()))
                .collect();
            if let Some(r) = now_at.iter().filter(|x| !x.2).min_by_key(|x| x.0) {
                roots.push((v.frame.0, r.1));
            }
            if let Some((lf, before)) = &last {
                let per_s = 60.0 / (v.frame.0 - lf.0) as f64;
                let moved = |hand: bool| {
                    now_at
                        .iter()
                        .filter(|x| x.2 == hand)
                        .filter_map(|x| before.iter().find(|y| y.0 == x.0).map(|y| (x.1 - y.1).0))
                        .map(|d| (d.iter().map(|c| c * c).sum::<f64>().sqrt() * per_s) as f32)
                        .fold(0.0, f32::max)
                };
                out.push((v.frame.0, moved(false), moved(true)));
            }
            last = Some((v.frame, now_at.iter().map(|x| (x.0, x.1)).collect()));
        }
        let stats = sims[0].0.stats();
        (out, stats.phases.rollbacks, roots, stats.coalesce)
    }

    /// The fastest drawn speed in `from..to` of a walk run's body (`k` 0) or hands (1).
    fn fastest(r: &[(u64, f32, f32)], from: u64, to: u64, k: usize) -> f32 {
        r.iter().filter(|x| (from..to).contains(&x.0)).map(|x| if k == 0 { x.1 } else { x.2 }).fold(0.0f32, f32::max)
    }

    /// The other player's body and its hands at a loaded machine while its late `Move` and `BodyHand` inputs are held,
    /// against every late input rolled back at once (@coordinator-opus's check for the coalescer's hand set;
    /// @ticket:primordial-engine/coalescer-a-late-move-holds-the-other-player-s-b).
    ///
    /// Was red [V, release, 1 ms frames]: a held `Move` kept its last stick sample, so A walked B's body on past its stop
    /// for up to the window and the release snapped it back: drawn at 13.0 m/s after the stop (5.0 rolled back at
    /// once), and 5.667 while walking (5.0), where a held move's own hold ran out before its release. Now a held `Move`
    /// is previewed before the advance's steps (pe-replica's `preview_late_moves`), and a walk's start or stop rolls
    /// back at once (coalesce.rs's mark), so both read as rolled back at once, at a sixth of the rollbacks.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "two 8 s runs of two members on the plane: release (--include-ignored)")]
    fn a_walking_body_and_its_hands_move_while_held_as_rolled_back_at_once() {
        let cost = Some(Duration::from_millis(1));
        let frames = 8 * 60;
        let (held, rb_held) = walk_run_with(None, cost, frames, WalkPlan::new(Walk::Stop));
        let (each, rb_each) = walk_run_with(Some(Duration::ZERO), cost, frames, WalkPlan::new(Walk::Stop));
        let rows = [
            ("body while walking", fastest(&held, 60, 240, 0), fastest(&each, 60, 240, 0)),
            ("hands while walking", fastest(&held, 60, 240, 1), fastest(&each, 60, 240, 1)),
            ("body after the stop", fastest(&held, 240, frames, 0), fastest(&each, 240, frames, 0)),
            ("hands after the stop", fastest(&held, 240, frames, 1), fastest(&each, 240, frames, 1)),
        ];
        println!("held against rolled back at once, 1 ms frames: {rows:.3?}; A's rollbacks {rb_held} / {rb_each}");
        for (what, h, e) in rows {
            assert!((h - e).abs() <= 1e-3, "{what}: {h:.3} m/s held, {e:.3} rolled back at once");
        }
        assert!(rb_held * 4 <= rb_each, "the coalescer's saving: {rb_held} rollbacks held, {rb_each} at once");
    }

    /// The same check for a walk that never starts or stops, so nothing in it rolls back at once: a curve (the stick
    /// sways and the heading turns), a room-scale walk (the stick at rest, the head walking 1 m/s), and a standing
    /// sway (the head 3 cm). Each previewed move is written at its stamp and the release corrects what the preview
    /// couldn't know, so the fastest drawn speed of B's body stays within a tenth of rolled back at once [V, release,
    /// 1 ms frames: steering 5.185 against 5.044 before the stop frame; room-scale 1.0 and sway 0.094, equal], at a
    /// quarter of the rollbacks or fewer. With the preview after the advance's steps they read room-scale 2.0 and sway
    /// 0.186 (each release added a frame's step).
    #[test]
    #[cfg_attr(debug_assertions, ignore = "six 8 s runs of two members on the plane: release (--include-ignored)")]
    fn a_held_walk_that_steers_walks_in_the_room_or_sways_draws_the_body_as_rolled_back_at_once() {
        let cost = Some(Duration::from_millis(1));
        let frames = 8 * 60;
        for walk in [Walk::Steer, Walk::Room, Walk::Sway] {
            let (held, rb_held) = walk_run_with(None, cost, frames, WalkPlan::new(walk));
            let (each, rb_each) = walk_run_with(Some(Duration::ZERO), cost, frames, WalkPlan::new(walk));
            let (h, e) = (fastest(&held, 60, frames, 0), fastest(&each, 60, frames, 0));
            println!("{walk:?}: body {h:.3} m/s held, {e:.3} at once; A's rollbacks {rb_held} / {rb_each}");
            assert!((h - e).abs() <= 0.1 * e, "{walk:?}: body {h:.3} m/s held, {e:.3} rolled back at once");
            assert!(rb_held * 4 <= rb_each, "{walk:?}: {rb_held} rollbacks held, {rb_each} at once");
        }
    }

    /// A stop and a jump at every phase of the coalescer's window (six frames of 100 ms at 60 Hz): each starts its own
    /// rollback at once, with whatever is held, so B's body is drawn as rolled back at once around both. The jump is a
    /// press while walking, 90 frames before the stop.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "twelve 6 s runs of two members on the plane: release (--include-ignored)")]
    fn a_held_walk_stops_or_jumps_at_every_phase_of_the_window_as_rolled_back_at_once() {
        let cost = Some(Duration::from_millis(1));
        let frames = 6 * 60;
        for phase in 0..6u64 {
            let plan =
                WalkPlan { walk: Walk::Stop, stop: Frame(240 + phase), jump: Some(Frame(150 + phase)), link_ms: 25 };
            let (held, _) = walk_run_with(None, cost, frames, plan);
            let (each, _) = walk_run_with(Some(Duration::ZERO), cost, frames, plan);
            let rows = [
                ("around the jump", fastest(&held, 140, 230, 0), fastest(&each, 140, 230, 0)),
                ("after the stop", fastest(&held, 230, frames, 0), fastest(&each, 230, frames, 0)),
            ];
            println!("phase {phase}: {rows:.3?}");
            for (what, h, e) in rows {
                assert!((h - e).abs() <= 1e-3, "phase {phase}, {what}: body {h:.3} m/s held, {e:.3} at once");
            }
        }
    }

    /// A held walk that changes direction at full stick, or curves, with the link 100 ms late (the 11-28 friend test's
    /// 5-9 frames), against every late input rolled back at once
    /// (@ticket:primordial-engine/coalescer-a-late-move-holds-the-other-player-s-b, mark (b)). A sidestep in one sample
    /// (W to D) and a quarter turn in one sample, at each phase of the window, and a smooth curve: B's body as A draws
    /// it held is never more than [`crate::coalesce::MOVE_MARK_M`] from where it is drawn rolled back at once, in the
    /// same view frame, at most a quarter of the rollbacks. The curve reads 2.9 cm against the 3.1 cm bound: the run is
    /// deterministic, but a change to the plan's curve may trip it (@fable-reviewer). Without the mark [V, DIAG]: the sidestep and the
    /// turn 56 cm at worst.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "26 runs of 6 s of two members on the plane: release (--include-ignored)")]
    fn a_held_walk_that_changes_direction_or_curves_100_ms_late_stays_within_the_mark() {
        let cost = Some(Duration::from_millis(1));
        let frames = 6 * 60;
        let gap = |h: &[(u64, Pos)], e: &[(u64, Pos)]| {
            h.iter()
                .filter_map(|x| e.iter().find(|y| y.0 == x.0).map(|y| (x.1 - y.1).0))
                .map(|d| (d[0] * d[0] + d[2] * d[2]).sqrt())
                .fold(0.0f64, f64::max)
        };
        for walk in [Walk::Steer, Walk::Sidestep, Walk::Turn] {
            let phases = if walk == Walk::Steer { 0..1u64 } else { 0..6u64 };
            for phase in phases {
                let plan = WalkPlan { walk, stop: Frame(240 + phase), jump: None, link_ms: 100 };
                let (_, held_rb, held, counts) = walk_run_full(None, cost, frames, plan);
                let (_, each_rb, each, _) = walk_run_full(Some(Duration::ZERO), cost, frames, plan);
                let out = gap(&held, &each);
                let marked = counts.marked;
                println!(
                    "{walk:?} {phase}: held {out:.3} m off at once; rollbacks {held_rb}/{each_rb}; mark (b) fired {marked}"
                );
                if walk != Walk::Steer {
                    // The one change of direction, counted once end to end (@fable-reviewer).
                    assert_eq!(counts.marked, 1, "{walk:?} phase {phase}: mark (b) fired {} times", counts.marked);
                }
                assert!(out <= crate::coalesce::MOVE_MARK_M + 1e-3, "{walk:?} phase {phase}: {out:.3} m");
                assert!(held_rb * 4 <= each_rb, "{walk:?} phase {phase}: rollbacks {held_rb} held, {each_rb} at once");
            }
        }
    }

    /// A strike through a drain (@coordinator-opus, test 1). B's closed hands sweep at 0.63 m/s, above
    /// the speed test's threshold all run, while its 3 s lead drains. In M1 a player sends only hand inputs, so a strike
    /// is a closed hand pushing balls.
    ///
    /// - A sees B's hands at most 1.1 times their tracking speed while the lead drains, and never paused: the pose
    ///   clock spreads each shed frame over the next ten stamps (without it, one stamp in eleven carried two frames).
    /// - The sweep's first turn, through the pit's resting balls, strikes them like the hands played 10% faster, not
    ///   harder: its strike is at most 1.05 times the hardest the same turn strikes with no lead and the hands 10%
    ///   faster, over four sub-frame phases (a strike's speed depends on where the contact falls between frames). A
    ///   strike is measured as the fastest any one ball moves over three view frames running, the mean of its three
    ///   speeds ([`DrainRun::ball3`]): one frame's speed is the contact solve's jitter, which reaches a third over its
    ///   neighbours (@engine-architect). The drained side is a single run at one phase; the other side is the most over
    ///   the four phases. The ruling (@coordinator-opus, after @fable-reviewer and @engine-architect, 2026-12-10): the
    ///   bound used to be 1.1 times the same turn with no lead at the hands' own speed, on one frame's fastest ball;
    ///   but the drain plays the hands 1.1 times as fast, so that ratio sat on its bound, and the earlier drain onset
    ///   of lateness on `Progress` (F6 core 9) moved its one-frame sample onto a contact spike, 1.131x [V, release:
    ///   0.836 between 0.649 and 0.644]. Over three frames it reads 0.722 against 0.720 [V, release], 1.003x.
    /// - Each side's fastest one-frame ball is printed beside it as MEASURED, so a drift stays visible.
    /// - Later turns meet balls the earlier ones scattered, which differ from run to run, so the fastest ball over the
    ///   whole drain is printed for each run, not compared.
    /// - The no-lead runs' first-turn strikes stay below 1 m/s, over three frames and in any one frame. Until the
    ///   coalescer's hand set (@ticket:primordial-engine/pe-app-drain-strike-test-fails-on-a-loaded-machi), a held
    ///   late pose let B's hand body coast on for the whole window and snap back, striking those balls at about
    ///   3.5 m/s; since then they reach about 0.7. A ratio's baseline hid that snap, so a ceiling on it keeps the next
    ///   one from hiding the same way (@engine-architect; @fable-reviewer). The snap is a short spike, which the
    ///   three-frame mean softens, so the one-frame ceiling stays too (@fable-reviewer). Red [V, release, with
    ///   pe-replica's late-pose preview and body target off]: the no-lead strikes over three frames 1.163 to 1.427,
    ///   and 1.310 to 1.513 10% faster (3.5 to 4.4 in one frame), while the ratio reads 0.478x; the hand's 1.1x check
    ///   fails first.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "nine 36 s runs of two members in the ball pit: release (--include-ignored)")]
    fn a_strike_through_a_drain_lands_at_most_about_10_percent_harder() {
        let sweep = || SweepHands::until(HostTime(i64::MAX));
        let tracking = sweep().speed() as f32;
        let frames = 36 * 60;
        let drained = drain_run(Some(180), Arc::new(sweep()), frames);
        let gone = drained.gone().expect("the lead drained");
        let draining = drained.played(drained.sheds().first().copied().expect("a shed"), gone - 1);
        let hand = drained.hand(&draining);
        let (fastest, slowest) = hand.iter().fold((0.0f32, f32::INFINITY), |(a, b), &h| (a.max(h), b.min(h)));
        // The first turn of the sweep, B's presents 1 to 180, as each run's A plays them: the strike over three frames,
        // and the fastest ball in one frame (MEASURED).
        let turn = |r: &DrainRun| r.played(1, 180);
        let first = |r: &DrainRun| r.ball3(&turn(r)).0;
        let one = |r: &DrainRun| r.ball(&turn(r));
        let phased = |period: f64| -> Vec<DrainRun> {
            (0..4)
                .map(|k| {
                    let hands = SweepHands { period, offset: f64::from(k) / 240.0, ..sweep() };
                    drain_run(None, Arc::new(hands), frames)
                })
                .collect()
        };
        let (phases, faster) = (phased(sweep().period), phased(sweep().period / 1.1));
        let most = |runs: &[DrainRun], f: &dyn Fn(&DrainRun) -> f32| runs.iter().map(f).fold(0.0f32, f32::max);
        let (no_lead, quick): (Vec<f32>, Vec<f32>) =
            (phases.iter().map(first).collect(), faster.iter().map(first).collect());
        let (base, at_most) = (most(&phases, &first), most(&faster, &first));
        let (strike, at) = drained.ball3(&turn(&drained));
        println!(
            "B's hands at A while draining (view frames {draining:?}): median {:.3}, fastest {fastest:.3}, slowest \
             {slowest:.3} m/s against tracking {tracking:.3}. The first turn's strike over three frames: \
             {strike:.3} m/s (view frame {at}), against {quick:.3?} with no lead and the hands 10% faster at phases 0, \
             1/4, 1/2 and 3/4 of a frame ({:.3}x their most), and {no_lead:.3?} with no lead ({:.3}x their most). \
             MEASURED, one frame's fastest ball: {:.3} drained, {:.3?} 10% faster, {:.3?} no lead. Over the whole \
             drain: {:.3} m/s, against {:.3?} and {:.3?}. B's stats {:?}",
            median(hand.clone()),
            strike / at_most.max(1e-6),
            strike / base.max(1e-6),
            one(&drained),
            faster.iter().map(one).collect::<Vec<_>>(),
            phases.iter().map(one).collect::<Vec<_>>(),
            drained.ball(&draining),
            faster.iter().map(|r| r.ball(&draining)).collect::<Vec<_>>(),
            phases.iter().map(|r| r.ball(&draining)).collect::<Vec<_>>(),
            drained.stats
        );
        assert!(hand.len() > 600, "a drain of {} view frames", hand.len());
        assert!(fastest <= 1.1 * tracking * 1.01, "the hand at {:.3}x its tracking speed", fastest / tracking);
        assert!(slowest >= 0.95 * tracking, "a pause: {slowest:.3} m/s");
        assert!(base > 0.2, "the first turn strikes: {no_lead:?}");
        assert!(base.max(at_most) <= 1.0, "the no-lead first turn strikes at most 1 m/s: {no_lead:?}, {quick:?}");
        // And in any one frame: the snap is a short spike, which the three-frame mean softens (@fable-reviewer).
        let spike = most(&phases, &one).max(most(&faster, &one));
        assert!(spike <= 1.0, "the no-lead first turn's fastest ball in one frame: {spike:.3} m/s");
        assert!(strike <= 1.05 * at_most, "the first turn's strike {:.3}x the 10%-faster maximum", strike / at_most);
    }

    /// A wrist flick with a nearly still origin (@coordinator-opus, test 2). B's closed hands circle at
    /// 0.08 m/s, below the speed test's thresholds, each turning about its forearm at 6 rad/s, so its farthest point
    /// moves at 0.08 + 6 x 0.09 = 0.62 m/s: the speed test finds them moving, and B's 1 s lead sheds one frame in 11 at
    /// most. Without the turn the same hands are slow and the lead sheds up to one frame in 2. In M1 a hand's collider
    /// is a sphere about its pose's origin, so the turn itself strikes nothing; what the shed may not do is play the
    /// origin faster than 1.1 times its tracking speed.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "two 8 s runs of two members in the ball pit: release (--include-ignored)")]
    fn a_wrist_flick_with_a_nearly_still_origin_sheds_one_frame_in_11_at_most() {
        let frames = 8 * 60;
        let flick = || SweepHands { period: 24.0, spin: 6.0, ..SweepHands::until(HostTime(i64::MAX)) };
        let tracking = flick().speed() as f32;
        let flicked = drain_run(Some(60), Arc::new(flick()), frames);
        let still = drain_run(Some(60), Arc::new(SweepHands { spin: 0.0, ..flick() }), frames);
        let draining = flicked.played(flicked.sheds().first().copied().expect("a shed"), frames);
        let fastest = flicked.hand(&draining).into_iter().fold(0.0f32, f32::max);
        println!(
            "with the flick: moving on {} frames, shortest gap between sheds {:?}, lead {} at the end, the origin at A \
             {fastest:.3} m/s against {tracking:.3}; without: moving on {} frames, shortest gap {:?}, lead gone at \
             frame {:?}",
            flicked.stats.moving_frames,
            flicked.shortest_shed(),
            flicked.leads.last().copied().unwrap_or(0),
            still.stats.moving_frames,
            still.shortest_shed(),
            still.gone()
        );
        assert!(flicked.stats.moving_frames + 10 >= frames, "moving on {} frames", flicked.stats.moving_frames);
        assert!(flicked.shortest_shed().is_some_and(|g| g >= 11), "{:?}", flicked.shortest_shed());
        assert!(fastest <= 1.1 * tracking * 1.01, "the origin at {:.3}x its tracking speed", fastest / tracking);
        assert!(still.stats.moving_frames <= 5, "without the turn: moving on {} frames", still.stats.moving_frames);
        assert_eq!(still.shortest_shed(), Some(2), "without the turn the lead sheds at the slow hands' rate");
        assert!(still.gone().is_some_and(|f| f < frames), "and is gone within the run");
    }

    /// A player who never pauses (@coordinator-opus, test 3): B's hands sweep at 0.63 m/s all run, so the
    /// speed test finds them moving on every frame, and B's 3 s lead sheds one frame in 11 at most. It is gone within
    /// 35 s. From the first report, its first 175 frames go at one in 11 and its last 5 at the small surplus's slower
    /// rate (12, 15, 20, 30 and 30 frames): 33.7 s. A's view stays at the present.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "a 36 s run of two members in the ball pit: release (--include-ignored)")]
    fn a_player_who_never_pauses_sheds_a_3_s_lead_within_35_s() {
        let frames = 36 * 60;
        let run = drain_run(Some(180), Arc::new(SweepHands::until(HostTime(i64::MAX))), frames);
        let behind = run.view.last().map_or(u64::MAX, |d| frames.saturating_sub(d.frame));
        println!(
            "moving on {} of {frames} frames, shortest gap between sheds {:?}, first shed at {:?}, lead gone at frame \
             {:?} ({:.1} s), longest drain {} frames, A's view {behind} frames behind at the end",
            run.stats.moving_frames,
            run.shortest_shed(),
            run.sheds().first(),
            run.gone(),
            run.gone().unwrap_or(0) as f64 / 60.0,
            run.stats.longest_drain
        );
        assert!(run.stats.moving_frames + 10 >= frames, "moving on {} frames", run.stats.moving_frames);
        assert!(run.shortest_shed().is_some_and(|g| g >= 11), "{:?}", run.shortest_shed());
        assert!(run.gone().is_some_and(|f| f <= 35 * 60), "gone at frame {:?}", run.gone());
        assert!(behind <= 2, "A's view {behind} frames behind");
    }

    /// The causes a donor logs for a `NotYet`: every term at or below the ask's bound (the image bound is their
    /// minimum, so each must clear), and the grid only when none stands.
    #[test]
    fn a_not_yet_names_the_terms_that_hold_the_image_bound() {
        let t = |lacked: Option<u64>, unapplied: Option<u64>, rerun: bool| {
            not_yet_term(Frame(900), lacked.map(Frame), unapplied.map(Frame), rerun)
        };
        let all = t(Some(700), Some(600), true);
        assert!(all.contains("lacks entries from frame 700") && all.contains("lacks a change from frame 600"), "{all}");
        assert!(all.contains("re-run is under way") && !all.contains("grid frame"), "{all}");
        let above = t(Some(950), Some(901), false);
        assert!(above.contains("grid frame") && !above.contains("lacks"), "{above}");
        assert!(t(None, Some(901), true).starts_with("a re-run is under way"));
    }
}
