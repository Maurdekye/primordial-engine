//! The member's agreement node: seam S3 ([`Agreement`]) and the replica's [`EntrySource`], over the consensus core
//! ([`crate::core`]), the cut rules ([`crate::cuts`]) and the chains ([`pe_log::ChainLog`]).
//!
//! - **Entries:** a member's own go to every member at once. They are not relayed (scale fix 5.1: a relay copies each
//!   entry onto about n² links); [`NodeConfig::relay`] turns the old fast path back on. Entries a cut names, or that a
//!   vote's heads or a gap show, that this member lacks are fetched by name from every member, and asked again after a
//!   while.
//! - **Voting:** the core says which proposal its rules allow; the node checks the cut (entries held and linked, the
//!   frame above the parent's and at most its present plus the tolerance) and offers it through
//!   [`Agreement::wants_roots`], unless a hold covers its frame. The driver answers with [`Agreement::vote`].
//! - **Finality:** the core reports final blocks in chain order. The node reports each through
//!   [`EntrySource::final_cut`] only once it holds every entry the cut newly includes and the chains before them, and
//!   then gives each its verdict (pe-log's `judge`): back-stamped entries are void ([`AgreeEvent::Voided`], naming the
//!   deciding cut); the rest are final at their stamps, however late they came (S3 v1.20, stamps alone).
//! - **The log the replica reads:** per frame, the final entries and the predicted rest: every linked entry beyond the
//!   final cut, at any stamp. One stamped below the final frame that no final cut includes yet is pending, and served
//!   at its stamp like any other (S2 v1.15). Same-frame order, a function of the set alone: the seeded rank (D37), then
//!   the author, chain and seq.
//! - **The history horizon** (S2 v1.15): the lowest, over every present member's chains, of the stamp its contiguous
//!   prefix reaches here.
//! - **Retention:** final entries are kept from the later of the replica's `Cv` and the time cap (`keep_s` behind the
//!   final frame), and below the replica's floor also within a byte limit.
//!
//! - **Self-test reports** (S3 v1.3): only signed verdicts count, relayed once; see [`crate::core`].
//!
//! Not yet: the idle pause, `Remove` and `Rechain` (docs/spec/agreement.md 8; `Leave` and `Admit` are built).
//! Back-stamp verdicts read only the new segment (the node keeps each chain's highest final stamp), so pe-log may
//! later prune final chains.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use bytes::Bytes;
use pe_log::{ChainKey, ChainLog, Inserted, Rejected, Verdict};
use pe_seams::agree::{AgreeEvent, AgreeStats, Agreement, Cut, CutRef, FinalCut, Outgoing, SubmitError};
use pe_seams::{
    ChainId, Class, EntryRef, EntrySource, Fault, FaultKind, Frame, FrameClock, Hash, Hasher, HostTime, Lane, LineId,
    MemberKey, PeerId, SelfTest, SignedEntry, Signer, Verifier, VoteResult,
};

use crate::codec::{self, MAX_FETCH, MAX_HOLDS, Wire};
use crate::core::{self, Block, BlockId, Config as CoreConfig, Core, CoreEvent, CoreFault, Mutation, Qc, Timing, To};
use pe_seams::package::{
    LandingView, MergeOutcome, MergePayload, MergeRefusal, OfferError, PackageId, ReadyPayload, SegmentId,
    SignedCommitment, SignedIntent,
};

/// The NoSignatureCheck mutation's verifier.
struct AcceptAll;

impl Verifier for AcceptAll {
    fn verify(&self, _: &MemberKey, _: &[u8], _: &pe_seams::Signature) -> bool {
        true
    }
}
use crate::cuts::{self, Check};

#[derive(Clone, Debug)]
pub struct NodeConfig {
    pub line: LineId,
    /// Sorted, distinct.
    pub members: Vec<MemberKey>,
    /// The line's first cut.
    pub genesis: Cut,
    /// The governance state the line starts with (agreement.md 8; pe-seams' gov): every genesis member's role bits, so
    /// who may admit. pe-app sets it from the genesis record's member roles; [`NodeConfig::new`] makes every genesis
    /// member an admin. Like `genesis`, it is
    /// only the start: the node keeps the current epoch's state, which each epoch's changes update.
    pub genesis_gov: pe_seams::GovState,
    pub timing: Timing,
    /// How far beyond its present frame a voter accepts a cut's frame, in seconds (a world setting).
    pub frame_tolerance_s: f64,
    /// How far behind its present frame a leader names its cut's frame, in seconds, until it has measured enough
    /// entries: an honest entry still in flight when the cut passes its stamp would be late (coordinator:
    /// 0.25 s).
    pub cut_lag_s: f64,
    /// The adaptive lag (world settings): a high percentile of how late other members' entries arrive here (arrival
    /// against stamp), plus a margin, clamped between a floor and a cap. Members need not agree on it: the cut carries
    /// its frame.
    pub cut_lag_floor_s: f64,
    pub cut_lag_cap_s: f64,
    pub cut_lag_margin_s: f64,
    /// Silence from a peer longer than this sets its outage mark (see `Node::outage_mark`), seconds. Local: it only
    /// chooses which arrivals the lateness reports and the adaptive lag sample. 0.3 s is three cut intervals with
    /// nothing from the peer on any lane (coordinator; agreement.md 3 has the measurements). Clamped
    /// to 0.05-10 s where it's used; NaN reads as 0.3 s.
    pub outage_silence_s: f64,
    /// How long one unanswered wait halves an author's later waits, seconds (the halving memory, agreement.md 3).
    /// Local: it only chooses how long this member, as leader, waits. Past it the halving lapses, so an honest member
    /// that restarted on new chains, whose old gaps can never fill, is waited for in full again (@fable-reviewer).
    pub halving_keep_s: f64,
    /// The backlog cap's hold bucket (v0.1.4, agreement.md 3): how long one author's chains may hold this member's cut
    /// at its parent from a full bucket, seconds, and how fast the bucket refills, seconds of hold per second. Local:
    /// it only chooses how long this member, as leader, waits. 3 s and 0.5: no honest row measured empties it, and a
    /// sustained hold lasts at most 3 / (1 - 0.5) = 6 s. A `cap_hold_s` of 0 means no author's claims hold the cap at
    /// all, above the parent too, and nothing is counted.
    pub cap_hold_s: f64,
    pub cap_hold_refill: f64,
    /// Ask again for missing entries after this long, ns.
    pub fetch_retry_ns: i64,
    /// The time cap on final entries kept behind the final frame: `T_diverge` plus `T_keep`, seconds.
    pub keep_s: f64,
    /// The byte limit on final entries kept below the replica's floor.
    pub keep_bytes: usize,
    /// The byte limit on committed block bodies this member keeps to serve other members' catch-ups, the current epoch's
    /// and the ended epochs' together ([`core::BODY_BYTES`] by default). Local: it only decides how far back this
    /// member can answer. Lowered in tests to hold a member past what the others keep (told it can't catch up).
    pub body_bytes: usize,
    /// Relay each entry first received from its author once to every other member (the old fast path). Off by default
    /// (scale fix 5.1): each entry then crosses n - 1 links instead of about n², and one an author's link to this
    /// member doesn't carry comes by fetch (heads in votes, gaps, the cuts). Local: members may differ.
    pub relay: bool,
    /// The per-author rate budget (world settings; see [`NodeConfig::rate_budget`]): it follows the world's frame
    /// rate, so an honest player's per-frame inputs pass at any rate. Entries this member asked for (a cut names them)
    /// always pass, or it could never finalize that cut; they still count.
    ///
    /// Entries an author makes per frame: two hands plus one for poses and other per-frame inputs.
    pub entries_per_frame: u32,
    /// Entries per second on top of the per-frame ones, for edits and governance.
    pub extra_per_s: u32,
    /// Headroom on the per-frame entries, for jitter and bursts.
    pub budget_slack: f64,
    /// The burst, and the leader's backlog cap ([`RateBudget::backlog`]), as seconds of the rate.
    pub burst_s: f64,
    pub backlog_s: f64,
    /// Floors on the rate (per second), the burst and the backlog cap, whatever the frame rate.
    pub min_rate_per_s: u32,
    pub min_burst: u32,
    pub min_backlog: usize,
    /// The cut interval (world settings), seconds: every cut's frame is a multiple of it in frames at the world's rate
    /// ([`NodeConfig::cut_every`]), so a replica's live root and keyframes, kept on the same grid, serve every vote
    /// without re-stepping (@engine-architect). Voters refuse a cut off the grid.
    pub cut_interval_s: f64,
    /// The byte limit on one author's entries waiting for its budget (they are delayed, never lost, up to this and to
    /// the pending cap in entries).
    pub defer_bytes: usize,
    /// How long a member hears nothing new signed by another before it votes to remove it (agreement.md 8, "Silent
    /// members"; the user's ruling), seconds. A world setting: every member must match.
    pub silence_s: f64,
    /// (S3 v1.16; agreement.md 8, "Non-voters".) The members that don't vote, sorted, distinct, all among `members`:
    /// q, the proposer rotation and timeouts count the others only. Empty at genesis but for a line that starts with
    /// one (a `Branch`'s L', row 4a Part 4); carried like the members.
    pub non_voters: Vec<MemberKey>,
    /// Who may sign a `Voter` entry (a world setting): the seam the coordinator's ruling A plugs into.
    pub voter_rule: VoterRule,
    /// (S3 v1.17; agreement.md 8a; the coordinator's ruling on the merge window.) How far back a merge's base may lie,
    /// seconds: an `M` whose final cut is more than this past its base is refused (`BaseNotKept`), and an `M` never
    /// included stops holding its author's chain this long after the base (L2). A world setting, fixed at genesis.
    pub merge_window_s: f64,
    /// (S3 v1.17; the coordinator's ruling C.) The most bytes of final entries from a merge's base to its final cut
    /// (each entry counts its payload plus 200): over it, `M` is refused (`HistoryBudget`). Must match.
    pub history_budget_bytes: u64,
    /// (S3 v1.19; agreement.md 8a.3.) `R_ready`, seconds: a grid cut is the first final cut at or above each multiple
    /// of this many seconds' frames, and a `Ready` names one. Members with different grids would never match.
    pub ready_every_s: f64,
    /// (S3 v1.19; the coordinator's ruling of 2026-11-28.) The age limit `N`, in grid steps: a `Ready` counts only if
    /// the final cut that includes it is at most this many grid cuts past its `X`. [`NodeConfig::validate`] refuses
    /// `ready_age * ready_every_s` at or above `keep_s` less [`READY_FETCH_MARGIN_S`].
    pub ready_age: u32,
    /// (M2 F1, S3 v1.26.) `N`: members sign their state every this many frames ([`crate::sigs`]). Counted in frames, so
    /// it means the same at any speed (design note 2.1: 120, a world setting). Members with different intervals sign
    /// different frames and never compare.
    pub sig_every: u64,
    /// A planted defect for the harness's mutation tests (feature `mutants` only).
    #[cfg(feature = "mutants")]
    pub mutation: Option<core::Mutation>,
}

/// (S3 v1.19.) The least time [`NodeConfig::validate`] leaves between the `Ready` age limit and `keep_s` for a
/// catch-up's fetch and stepping, seconds [I]. The defaults leave 40 s (70 s kept, 30 s of age).
pub const READY_FETCH_MARGIN_S: f64 = 30.0;

/// A start configuration [`NodeConfig::validate`] refuses.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ConfigError {
    /// `ready_age * ready_every_s` (`span_s`) is at or above `keep_s` less [`READY_FETCH_MARGIN_S`], or a `Ready`
    /// setting is zero.
    ReadyAge { span_s: f64, keep_s: f64 },
    /// (M2 F1) `sig_every` is 0.
    SigEvery,
}

/// Who may sign a `Voter` entry (S3 v1.16; agreement.md 8, "Non-voters"). A promotion (`Voter{k, true}`) is any
/// current voter's under every rule; the rules differ on demotions (`Voter{k, false}`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VoterRule {
    /// k's own demotion takes effect at once. Another voter's counts in the epoch's tally, and the one that brings
    /// it to q(n) of the epoch's n voters, none of them k, takes k out of the voters (the coordinator's ruling A;
    /// @design-reviewer's M1 on row 4a plan r1: q of the old voters, so the demotion is decided by as many voters
    /// as any certificate of the epoch).
    #[default]
    SelfOrTally,
    /// Only k's own.
    SelfOnly,
    /// Any voter's, at once (a control: one faulty voter can then demote an honest one).
    AnyVoter,
}

impl NodeConfig {
    /// The members that vote, sorted.
    pub fn voters(&self) -> Vec<MemberKey> {
        self.members.iter().filter(|m| !self.non_voters.contains(m)).copied().collect()
    }

    pub fn new(line: LineId, members: Vec<MemberKey>, genesis: Cut) -> NodeConfig {
        NodeConfig {
            line,
            genesis_gov: pe_seams::GovState::genesis(members.iter().map(|m| (*m, pe_seams::ROLE_ADMIN))),
            members,
            genesis,
            timing: Timing::default(),
            frame_tolerance_s: 0.1,
            cut_lag_s: 0.25,
            cut_lag_floor_s: 0.05,
            cut_lag_cap_s: 1.0,
            cut_lag_margin_s: 0.05,
            outage_silence_s: 0.3,
            halving_keep_s: 300.0,
            cap_hold_s: 3.0,
            cap_hold_refill: 0.5,
            fetch_retry_ns: 500_000_000,
            keep_s: 60.0 + 10.0,
            keep_bytes: 64 << 20,
            body_bytes: core::BODY_BYTES,
            relay: false,
            entries_per_frame: 3,
            extra_per_s: 30,
            budget_slack: 1.25,
            burst_s: 0.5,
            // Forty seconds, not four: the friend test's stopgap (@coordinator-opus, agreed with
            // @world-chunks). Two tracked hands' 120 entries a second then fill an author's cap only
            // past keep_s's 70 s, so a member that falls behind keeps applying the other's actions (K4's R3').
            backlog_s: 40.0,
            min_rate_per_s: 150,
            min_burst: 60,
            min_backlog: 600,
            defer_bytes: 2 << 20,
            cut_interval_s: 0.1,
            silence_s: 30.0,
            non_voters: Vec::new(),
            voter_rule: VoterRule::default(),
            merge_window_s: 600.0,
            // [I] Above 8 members x 255 entries a second at 60 Hz x (600 s + the checkpoint's 1 s of rounding) x about
            // 264 bytes each (a 64-byte payload plus 200): about 324 MB.
            history_budget_bytes: 512 << 20,
            ready_every_s: 1.0,
            ready_age: 30,
            sig_every: 120,
            #[cfg(feature = "mutants")]
            mutation: None,
        }
    }
}

/// The per-author rate budget at one frame rate (see [`NodeConfig::rate_budget`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateBudget {
    /// Entries per second.
    pub per_s: f64,
    /// Entries an author may send at once.
    pub burst: u32,
    /// The backlog an author's claims may hold a leader's cut for (agreement.md 3, the leader's backlog cap), in
    /// entries; also the size of a few per-author buckets (the check budget, an outage's allowance, fetch hints). Not a
    /// cap on what is admitted: since v0.1.3 P2-2 no entry is refused or dropped for its author's backlog.
    pub backlog: usize,
}

impl NodeConfig {
    /// A hash of the settings every member must share, or some would refuse an honest member's entries, votes or
    /// cuts: `frame_tolerance_s`, the rate budget and `Timing`. For the M1 interim's genesis record, which a joining
    /// machine checks against its own `NodeConfig` (coordinator). The line, the members and the
    /// genesis cut are left out: the record carries them itself, and the line derives from the record
    /// (@engine-architect). The quorum rule is fixed in code. Local settings (the cut lag, fetch retry,
    /// retention, relay) are left out too: members may differ there.
    pub fn consensus_hash(&self) -> Hash {
        // Every field named, none skipped with `..`: a new field doesn't compile until it is classified as
        // must-match (hashed) or local (@design-reviewer). Add it to the test's lists too.
        let NodeConfig {
            // Carried by the genesis record itself; the line derives from it.
            line: _,
            members: _,
            non_voters: _,
            genesis: _,
            genesis_gov: _,
            // Must match.
            timing,
            frame_tolerance_s,
            entries_per_frame,
            extra_per_s,
            budget_slack,
            burst_s,
            backlog_s,
            min_rate_per_s,
            min_burst,
            min_backlog,
            // Two members with different queue sizes disagree on whether an honest author's flush is a fault.
            defer_bytes,
            // Members with different grids refuse each other's cuts.
            cut_interval_s,
            // Members with different silence times vote at different times; the tally itself is the final log's.
            silence_s,
            // Members with different rules make different demotions effective.
            voter_rule,
            // Members with different windows or budgets reach different merge verdicts.
            merge_window_s,
            history_budget_bytes,
            // Members with different grids or age limits count different `Ready` entries.
            ready_every_s,
            ready_age,
            // Members with different intervals sign different frames.
            sig_every,
            // Local.
            cut_lag_s: _,
            cut_lag_floor_s: _,
            cut_lag_cap_s: _,
            cut_lag_margin_s: _,
            outage_silence_s: _,
            halving_keep_s: _,
            cap_hold_s: _,
            cap_hold_refill: _,
            fetch_retry_ns: _,
            keep_s: _,
            keep_bytes: _,
            body_bytes: _,
            relay: _,
            #[cfg(feature = "mutants")]
                mutation: _,
        } = self;
        // v2: defer_bytes joined the set (the stall fix); v3: cut_interval_s (the cut grid); v4: no new setting, but
        // timeouts carry heads (the outage rule), a wire change, so builds before and after refuse each other at start.
        // v5: membership by epochs (Leave): AfterLeave and LastMember voids, members-only cuts, Wire::Epoch.
        // v6: no new setting, but votes and timeouts carry lateness reports (stamp-ahead), a wire change.
        // v7: membership by epochs (Admit): the governance fold's NotAuthorized and NoChange voids, epochs that admit.
        // v8: no new setting, but a member that missed its epoch's end fetches the epoch certificate (Wire::FetchEpochCert,
        // Wire::EpochCert), a wire change.
        // v9: no new setting, but members send `Progress` (Wire::Progress, F3 S2), a wire change.
        // v10: no new setting, but the leader rule changes at n >= 6: the reputation window holds n - quorum(n)
        // leaders (agreement.md 3), and a voter refuses a proposal from any other leader.
        // v11: membership by epochs (Remove, S3 v1.13): an admin's Remove takes a member out; its NotAuthorized,
        // NoChange and LastMember voids.
        // v12: silence_s joined the set; silent members (S3 v1.14): the silence tally, Remove{k, Departed}.
        // v13: voter_rule joined the set; non-voters (S3 v1.16): the voter bit, `Voter` entries, start v3.
        // v14: merge_window_s and history_budget_bytes joined the set; packages and `M` (S3 v1.17): the merge
        // verdicts, checkpoint cuts, Wire::FetchPackage and Wire::Package, holder hints on Progress, start v4.
        // v15: no new setting, but entries aren't relayed by default and a dead pair is bridged by RelayFor
        // (Wire::RelayFor, Wire::RelayRefused, Wire::Relayed; scale fix 5.1), a wire change.
        // v16: ready_every_s and ready_age joined the set; `Ready` entries and the landing (S3 v1.19): grid cuts, the
        // landing queue, start v5.
        // v17: no new setting, but the leader rule changes (v0.1.3, the seed-71 stall): a view's leader counts the
        // timed-out views since its parent (each one's leader goes into the window in turn), and the window holds two
        // at n = 3 (agreement.md 3).
        // v18: no new setting, but no entry is late (S3 v1.20, v0.1.3 P2-1): a pending entry is final at its stamp
        // where builds before it voided it as `Late`, and a merge's expiry is judged at the cut's frame.
        // v19: no new setting, but members announce their chains' heads (Wire::Heads, v0.1.3 P2-3), a wire change.
        // v20: no new setting (pending_s and min_pending renamed backlog_s and min_backlog, same values), but
        // admission never refuses or drops a signed entry (v0.1.3 P2-2): a flood waits within the author's allowance
        // and is shed as holes past it, never refused as a fault.
        // v22: no new setting, but a wire change (v0.1.3, the block-fetch cliff): FetchAfter, Blocks and NotKept, the
        // ranged catch-up from a member's committed block, and committed bodies kept by bytes.
        // v21: sig_every joined the set; members sign their state every `sig_every` frames (Wire::FrameSig, M2 F1,
        // S3 v1.26), a wire change.
        let mut h = Hasher::new("pe.agree.consensus.v22");
        h.write_u64(frame_tolerance_s.to_bits());
        h.write_u64(*entries_per_frame as u64).write_u64(*extra_per_s as u64);
        h.write_u64(budget_slack.to_bits()).write_u64(burst_s.to_bits()).write_u64(backlog_s.to_bits());
        h.write_u64(*min_rate_per_s as u64).write_u64(*min_burst as u64).write_u64(*min_backlog as u64);
        h.write_u64(*defer_bytes as u64).write_u64(cut_interval_s.to_bits());
        h.write_u64(silence_s.to_bits());
        h.write_u64(*voter_rule as u64);
        h.write_u64(merge_window_s.to_bits()).write_u64(*history_budget_bytes);
        h.write_u64(ready_every_s.to_bits()).write_u64(*ready_age as u64);
        h.write_u64(*sig_every);
        h.write_u64(timing.cadence_ns as u64)
            .write_u64(timing.min_timeout_ns as u64)
            .write_u64(timing.max_timeout_ns as u64);
        h.finish()
    }

    /// (S3 v1.19; divergence.md 9.2.) Refuses a start configuration whose `Ready` age limit outlasts the kept final
    /// log: a member catching up from a signed `X` fetches the final entries from `X` on from other members' memory
    /// (`keep_s`), so `ready_age * ready_every_s` must stay below `keep_s` less the fetch margin. pe-app checks it
    /// before it starts a node.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let span = self.ready_age as f64 * self.ready_every_s;
        // Written as one positive test so that a NaN anywhere refuses.
        let ok = self.ready_every_s > 0.0 && self.ready_age > 0 && span < self.keep_s - READY_FETCH_MARGIN_S;
        if !ok {
            return Err(ConfigError::ReadyAge { span_s: span, keep_s: self.keep_s });
        }
        // (M2 F1) No signature frame at an interval of 0 (@fable-reviewer's Low).
        if self.sig_every == 0 {
            return Err(ConfigError::SigEvery);
        }
        Ok(())
    }

    /// The grid step for `Ready` at `rate` frames a second: at least 1.
    pub fn ready_every(&self, rate: u32) -> u64 {
        ((self.ready_every_s.max(0.0) * rate.max(1) as f64).round() as u64).max(1)
    }

    /// The cut grid at the world's frame rate: every cut's frame is a multiple of this many frames (at least 1). The
    /// replica takes live roots and keeps keyframes on the same grid. 6 frames at 60 Hz, 9 at 90, 12 at 120 with the
    /// default 0.1 s.
    pub fn cut_every(&self, rate_hz: u32) -> u64 {
        (self.cut_interval_s * rate_hz as f64).round().max(1.0) as u64
    }

    /// The budget at the world's frame rate: `entries_per_frame × rate_hz × budget_slack + extra_per_s` entries per
    /// second, a burst of `burst_s` of that and a backlog cap of `backlog_s`, each at least its floor. With the
    /// defaults: 255/s, 127 and 10,200 at 60 Hz; 480/s, 240 and 19,200 at 120 Hz; at 30 Hz the rate's floor applies:
    /// 150/s, a burst of 75 and a backlog of 6,000.
    /// Every member must use the same settings, or some would refuse an honest member's entries.
    pub fn rate_budget(&self, rate_hz: u32) -> RateBudget {
        let per_frame = self.entries_per_frame as f64 * rate_hz as f64 * self.budget_slack;
        let per_s = (per_frame + self.extra_per_s as f64).max(self.min_rate_per_s as f64);
        RateBudget {
            per_s,
            burst: ((per_s * self.burst_s) as u32).max(self.min_burst),
            backlog: ((per_s * self.backlog_s) as usize).max(self.min_backlog),
        }
    }
}

/// One author's checked entries waiting for its budget, in chain order, with who sent each and when it arrived (the
/// host time pe-net handed to `receive`: the lateness sample is taken there, not at admission). Since v0.1.3 P2-2 an
/// entry waits in memory up to `NodeConfig::defer_bytes`, then on disk ([`crate::defer_store`]).
#[derive(Default)]
struct Deferred {
    entries: BTreeMap<(ChainId, u64, EntryRef), (Waiting, PeerId, HostTime)>,
    /// Bytes of the entries waiting in memory.
    bytes: usize,
}

/// Where a waiting entry is.
#[derive(Clone)]
enum Waiting {
    Mem(Box<SignedEntry>),
    /// On disk at a slot of the deferred store, with its stamp.
    Disk {
        slot: u64,
        stamp: Frame,
    },
}

impl Waiting {
    fn stamp(&self) -> Frame {
        match self {
            Waiting::Mem(e) => e.entry.stamp,
            Waiting::Disk { stamp, .. } => *stamp,
        }
    }
}

fn entry_bytes(e: &SignedEntry) -> usize {
    e.entry.payload.len() + 200
}

/// The most entry bytes one `Wire::Entries` message carries (v0.1.3 P2-2; @shader-lang's pe-net audit L5): well below
/// pe-net's `L_msg` (2 MiB), which refuses a larger Action message as too large, so an answer past it would be refused
/// and asked for again for good. One entry always goes, since a single entry fits `L_msg` (`MAX_PAYLOAD` is 1 MiB + 4 KiB).
const ENTRIES_MSG_BYTES: usize = 1 << 20;

/// How many final entries [`Node::trim`] moves out of memory per tick, at most (v0.1.3, the on-time ticks after a long
/// return: one final cut of a 5-minute backlog trimmed 46,694 entries over 16,975 frames in one call, 68-69 ms with the
/// log on disk [V]). The rest goes on the next ticks; until then `kept_from` stays at the first frame still in memory,
/// so every read is served as before.
const TRIM_PER_TICK: usize = 5_000;

/// How many judged entries [`Node::finalize`] reads out of the log per tick, at most, before it publishes a final cut
/// (v0.1.3 (i-2), the on-time ticks after a long return: one cut of a 5-minute backlog judged 55,094 entries, and its
/// finalize took ~110 ms in one tick [V]). The judge walk is one call per cut. The final queue's cuts that can be judged
/// are read out in order and published together, all at once, in the tick the last read-out completes, as one call
/// published them all before. Until then they stay in the final queue: the state a cut waiting for an entry is in, so
/// nothing reads a part of them.
const APPLY_PER_TICK: usize = 5_000;

/// A cut of the final queue, judged and being read out of the log over several ticks ([`APPLY_PER_TICK`]). What it
/// gathers takes effect only when it's published, in the order finalize has always used.
struct Applying {
    block: BlockId,
    /// Tests: the `finalize` call that judged it (a batch whose read-out began in an earlier call was read out over
    /// ticks).
    #[cfg(test)]
    began: u64,
    verdicts: Vec<(ChainKey, EntryRef, Verdict)>,
    highs: Vec<(ChainKey, Frame)>,
    /// The verdicts read out so far.
    next: usize,
    /// In verdict order: the effective entries, and those void as back-stamped.
    effective: Vec<SignedEntry>,
    back_stamped: Vec<SignedEntry>,
    /// Per stamp, each judged entry: its place, id, whether it is a fork (never final), and whether it is effective
    /// before the membership and merge rules (final unless they void it).
    judged: BTreeMap<Frame, Vec<(ChainPlace, EntryRef, bool, bool)>>,
    /// Per author, its entries judged (no longer pending once published).
    pending: BTreeMap<MemberKey, usize>,
    /// The effective entries again, per stamp, each with its key in [`Node::order`]'s order (tie ranks hashed here,
    /// once per stamp and author), so the publish puts a frame in order without hashing.
    groups: BTreeMap<Frame, Vec<(OrderKey, SignedEntry)>>,
    ranks: HashMap<(Frame, MemberKey), u64>,
}

/// An entry's key in a frame's order ([`Node::order`]): its tie rank, author, chain and seq.
type OrderKey = (u64, MemberKey, pe_seams::ChainId, u64);

/// Seconds of an author's rate in a sender's check bucket ([`Node::may_verify`]), before doubling: forty, the old pending
/// cap's span, so the bucket is unchanged at the defaults.
const CHECK_BURST_S: f64 = 40.0;

/// The most bytes of unverified entries one sender may have waiting for its check budget (v0.1.3 P2-2): about twice
/// one author's `defer_bytes`. A placeholder [I] until P2-4 measures.
const UNCHECKED_BYTES: usize = 4 << 20;

/// The longest prefix of `es` within [`ENTRIES_MSG_BYTES`], and at least its first entry. What is cut off is asked for
/// again: the range refetch asks from the first seq it lacks, and a fetch by name keeps the rest wanted.
fn within_msg_bytes(mut es: Vec<SignedEntry>) -> Vec<SignedEntry> {
    let mut total = 0;
    let keep = es
        .iter()
        .position(|e| {
            total += entry_bytes(e);
            total > ENTRIES_MSG_BYTES
        })
        .unwrap_or(es.len())
        .max(1);
    es.truncate(keep);
    es
}

/// [`EntrySource::entries_for_cut`]'s verdicts for one cut, valid while the final block and the cut's ancestry are
/// the ones it was built from. Built only from a complete ancestry, whose verdicts later entries can't change: an
/// entry's verdict depends on its segment's entries and the final block's state, and a fork adds only a void for the
/// fork (@shader-lang, @fable-reviewer, 2026-12-04). So it isn't dropped when an entry arrives (at two players with
/// nothing final for minutes, that rebuilt the whole unconfirmed span on every entry, and pe-replica's walk read
/// about a frame a tick: the 5-minute absence, v0.1.3).
struct RootCache {
    /// What the fold reads besides the blocks: the final block it starts from, the epoch, and the grid's rate
    /// (`silence_frames` is in frames). Any change empties the memo.
    final_block: BlockId,
    epoch: u64,
    rate_hz: u32,
    /// The last ancestry folded, oldest first: the block above `final_block`, then each child. A block's id commits to
    /// its parent and its cut, so a later ancestry with the same ids up to some block folds the same up to there.
    blocks: Vec<FoldBlock>,
    /// The kept blocks' effective entries (after the membership rules), by stamp, each with its block's index in
    /// `blocks`, in block order: one map read answers a frame for any prefix of the ancestry.
    by_frame: BTreeMap<Frame, Vec<(usize, SignedEntry)>>,
}

/// Tests: [`Node::fold_both`]'s answer: the reconfiguring cut or the missing ids, from the memo and afresh; the blocks
/// the memo keeps after it; the ancestry's length; the blocks the memo's fold judged.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct FoldBoth {
    pub memo: Result<Option<Cut>, Vec<EntryRef>>,
    pub fresh: Result<Option<Cut>, Vec<EntryRef>>,
    /// Per block of the ancestry, the effective entries served, as ids by stamp (empty on an error).
    pub memo_entries: Vec<BTreeMap<Frame, Vec<EntryRef>>>,
    pub fresh_entries: Vec<BTreeMap<Frame, Vec<EntryRef>>>,
    pub kept: usize,
    pub len: usize,
    pub judged: u64,
    /// Before the fold: the memo's blocks still valid (same final block, epoch and rate), and how many of them lead
    /// the ancestry (the fork point; blocks past it are truncated).
    pub had: usize,
    pub prefix: usize,
}

/// One block of the effective-set fold ([`Node::fold`]), fully judged (no entry missing).
struct FoldBlock {
    id: BlockId,
    /// The stamps of its effective entries in the memo's `by_frame` (to drop them when the block is).
    frames: Vec<Frame>,
    /// Whether the membership changes grew in it (the epoch's reconfiguring cut E is the first such block).
    reconfig: bool,
    /// The fold's state after it.
    after: FoldState,
}

/// The fold's running state: per chain, the highest stamp through the heads so far; the membership changes; the
/// silence tally.
#[derive(Clone)]
struct FoldState {
    highs: BTreeMap<ChainKey, Frame>,
    changes: Changes,
    tally: Tally,
}

/// (S2 v1.28) The bytes of trimmed final frames no spill covers that a node holds for its replica's note of what its
/// import lacks ([`Node::hold_below`]), over two report periods. A joiner's replica doesn't advance while it imports,
/// so every frame trimmed then is held at once; the pe-app refresh row measures that against this cap.
pub(crate) const HELD_BELOW_BYTES: usize = 4 << 20;
/// The frames one slot of [`Node::held_short`] records before its overflow flag stands for the rest (the held_short
/// bound item, @fable-reviewer's Low 1 on 57f74a198): a node nobody takes changes from drops a frame at every trim.
const HELD_SHORT_FRAMES: usize = 1024;

pub struct Node {
    cfg: NodeConfig,
    me: MemberKey,
    signer: Box<dyn Signer>,
    verifier: Box<dyn Verifier>,
    core: Core,
    log: ChainLog,
    by_ref: BTreeMap<EntryRef, ChainKey>,
    /// This member's chain: its key and head.
    my_head: Option<(ChainKey, u64, EntryRef)>,
    out: Vec<Outgoing>,
    events: Vec<AgreeEvent>,

    /// Final by the core, waiting for their entries.
    final_queue: Vec<(Block, Qc)>,
    final_cut: Option<FinalCut>,
    /// The last cut reported final (the genesis cut before any), and its block.
    final_heads: Cut,
    final_block: BlockId,
    /// The effective-set fold's per-block memo ([`Node::fold`]), read by `entries_for_cut`, the candidate check and the
    /// leader's reconfiguring-cut check.
    root_cache: std::cell::RefCell<Option<RootCache>>,
    /// How many folds judged at least one block (tests: the memo survives inserts).
    root_cache_builds: std::cell::Cell<u64>,
    /// How many blocks the fold judged (tests: a waiting block is judged once).
    fold_blocks_judged: std::cell::Cell<u64>,
    /// How many folds dropped kept blocks above a fork point (tests).
    fold_truncations: std::cell::Cell<u64>,
    /// The last kept check of the votable proposal ([`Node::checked_candidate`]): an `Ok`, a reject that held entries
    /// can't undo (M1 redo F4), or a `Missing` until every entry it names has arrived.
    check_cache: std::cell::RefCell<Option<CheckMemo>>,
    /// How many times the votable proposal was checked afresh (a diagnostic, for F4's test).
    candidate_checks: std::cell::Cell<u64>,
    /// Per author: checked entries over its budget, admitted as it refills.
    deferred: BTreeMap<MemberKey, Deferred>,
    /// Waiting entries on disk past memory (v0.1.3 P2-2; `None`: memory only, then shed).
    defer_store: Option<Box<dyn crate::defer_store::DeferStore>>,
    /// Per chain: the lowest seq whose bytes were shed past its author's honest allowance or the disk cap (v0.1.3 P2-2,
    /// the coordinator's ruling (c)). Arrivals at or above it are dropped while it is set; the range refetch asks for it
    /// again only once the author's queue has room ([`Node::ask_ranges`]).
    shed_from: BTreeMap<ChainKey, u64>,
    /// Per author: the highest stamp of its linked heads (the start of its honest allowance).
    held_high: BTreeMap<MemberKey, Frame>,
    /// Entries shed (their bytes, not their place: the chain keeps a hole that is asked for again). A diagnostic.
    shed_entries: u64,
    /// Entries admitted on an outage allowance rather than a token (F3 K8). A diagnostic.
    outage_admitted: u64,
    /// Per (sender, author): how many more entries this member will check (tokens in thousandths), and when.
    verify_budget: BTreeMap<(PeerId, MemberKey), (u64, HostTime)>,
    /// Per sender: entries past its check budget, waiting unverified to be checked as the budget refills (v0.1.3 P2-2,
    /// condition 1: they count against the sender, never the author they claim), with when each arrived, and their bytes.
    unchecked: BTreeMap<PeerId, (std::collections::VecDeque<(SignedEntry, HostTime)>, usize)>,
    /// Entries shed past a sender's unchecked bound (unverified, so no hole is recorded: a real author's chain still
    /// shows its hole through its head announcements and the range refetch). A diagnostic.
    unchecked_shed: u64,
    /// Range answers this member gave that started above the seq asked for (it lacks that seq, or no longer indexes
    /// it; a diagnostic, P2-4).
    range_above: u64,
    /// Entries inserted that had been asked for by id (`wanted`; a P2-4 diagnostic).
    #[cfg(test)]
    by_id_inserted: u64,
    /// Per chain: the entries held, by seq (the first at a seq), to serve a range refetch.
    by_seq: BTreeMap<ChainKey, BTreeMap<u64, EntryRef>>,
    /// Per chain: the highest seq this member has seen checked (held, waiting or refused). Only the author can raise
    /// it, by signing.
    seen_high: BTreeMap<ChainKey, u64>,
    /// Per chain: the highest seq a verified vote's heads name, and the voter that named it. A claim, not evidence:
    /// it is forgotten once its asks run out unanswered (@design-reviewer's Low 1), and each author has at most
    /// [`MAX_VOTE_CHAINS`] chains claimed this way.
    vote_high: BTreeMap<ChainKey, (u64, MemberKey)>,
    /// Per (chain, voter): a voter whose claim on the chain went unanswered, with the seq it claimed. Its claims on
    /// that chain are ignored until the chain's checked seq reaches that (an honest voter's claim is answered by the
    /// voter itself, so only an unreachable or lying voter is ignored, and its entries still come by relay and cuts).
    vote_ignored: BTreeMap<(ChainKey, MemberKey), u64>,
    /// Per chain: a gap seen and not yet asked for (its first missing seq, and since when). A gap is asked for only
    /// once it has lasted [`GAP_WAIT_NS`], so an entry merely reordered in flight isn't fetched twice.
    gap_since: BTreeMap<ChainKey, (u64, i64)>,
    /// When this member's own chain reached each seq, recently: pacing counts only entries older than the grace.
    own_times: std::collections::VecDeque<(i64, u64)>,
    /// Per chain: the range refetch asked (from seq, when, how many times).
    range_asked: BTreeMap<ChainKey, (u64, i64, u32)>,
    /// Per requester: the entries this member will still serve it by range refetch, in thousandths, and when
    /// (@design-reviewer's Medium 2 and later Low 1): one author's rate and burst across all authors, so a requester
    /// can't make this member upload more than about one author's stream.
    serve_budget: BTreeMap<PeerId, (u64, HostTime)>,
    /// Per other member: the highest seq of this member's own chain its verified votes name as held, for pacing.
    acked: BTreeMap<MemberKey, u64>,
    /// Per other member: how long its votes take to name this member's entries (from the entry to the vote naming it),
    /// in ns, its latest [`ACK_SAMPLES`] samples. Pacing allows each member the least of them, so a slow link that
    /// keeps flowing isn't read as a backlog; a stall takes no samples, and its flush's outsized one is outvoted.
    ack_delay: BTreeMap<MemberKey, std::collections::VecDeque<i64>>,
    final_by_frame: BTreeMap<Frame, Vec<SignedEntry>>,
    final_bytes: usize,
    /// Per stamp, the linked entries beyond the final cut, each with its id (hashed once, when predicted; finalize
    /// takes the judged ones out by id, with no hashing).
    predicted: BTreeMap<Frame, Vec<(EntryRef, SignedEntry)>>,
    pred_head: BTreeMap<ChainKey, (u64, EntryRef)>,
    view_by_frame: BTreeMap<Frame, Vec<SignedEntry>>,
    /// The highest horizon given out (S2 v1.15): it never goes back.
    horizon_high: std::cell::Cell<Option<Frame>>,
    /// Per member admitted at a reconfiguring cut, that cut's frame (its latest admission; S3 v1.20): from this
    /// member's own epoch switches, and a joiner's start record. Its entries stamped below it have no effect
    /// (`BeforeAdmission`), so it counts in the horizon from there until its chain says more.
    admitted_at: BTreeMap<MemberKey, Frame>,
    /// The tail the replica's history below its floor needs (`keep_from`), forward only.
    keep_tail: Option<Frame>,
    /// Per final entry kept: the height of the cut that made it final (`final_entries` between two cuts, S3 v1.20). Keyed
    /// by the entry's place on its chain (author, chain, seq): only one entry is final there (a fork of it is void), so
    /// no entry is hashed to find it.
    final_at: HashMap<ChainPlace, u64>,
    /// Per final cut that made an entry final below its parent's frame: the cut's frame and the lowest such stamp, by
    /// height. `final_entries` reads it to know how far below `from` its range reaches. Kept for cuts at or above
    /// `kept_from`.
    late_low: BTreeMap<u64, (Frame, Frame)>,
    changed_from: Option<Frame>,
    kept_from: Frame,
    keep_cv: Frame,
    keep_floor: Frame,
    /// The frame this node started from (genesis, or a joiner's join cut E), for good: below it no spill serves.
    started_at: Frame,
    /// (S2 v1.28, the joiner refresh item; @shader-lang's two-slot shape) Every final frame the trim removes that no
    /// spill read covers afterwards (no spill, a broken one, a frame below its `low`, or below `started_at`, where a
    /// joiner's spill never reaches), kept whole for [`EntrySource::entries_held`] until the replica's advance that
    /// hears of it has read it. Finalize reports a late entry's frame and its own trim can remove it in the same call,
    /// before any advance, whether the entry was filed below `kept_from` or the trim raised `kept_from` past it
    /// (@shader-lang's two edges on 0e04bef6c). Two slots, the current and the previous, rotated by
    /// `take_changed_from` (the advance takes the change, then reads).
    held_below: [BTreeMap<Frame, Vec<SignedEntry>>; 2],
    /// Per slot, the frames the byte cap dropped an entry of: [`EntrySource::entries_held`] answers `None` there until
    /// the rotation clears them, never part of a frame (@fable-reviewer's point 1).
    pub(crate) held_short: [std::collections::BTreeSet<Frame>; 2],
    /// Per slot, whether the cap dropped a frame past [`HELD_SHORT_FRAMES`] unrecorded: while either is set,
    /// [`EntrySource::entries_held`] answers `None` for every frame, as any could be one of them.
    pub(crate) held_short_over: [bool; 2],
    pub(crate) held_bytes: usize,
    /// The hold's byte cap: [`HELD_BELOW_BYTES`] (a row lowers it).
    pub(crate) held_cap: usize,
    /// Entries `held_below` dropped at its byte cap ([`HELD_BELOW_BYTES`]).
    held_dropped: u64,

    wanted: BTreeMap<EntryRef, i64>,
    /// Entries a verified vote's heads name, not held: (author, the voter that named it, since, last asked). Not
    /// solicited.
    hinted: BTreeMap<EntryRef, (MemberKey, MemberKey, i64, i64)>,
    /// Per chain, the highest stamp through its final head (void entries included), for back-stamp verdicts.
    final_high: BTreeMap<ChainKey, Frame>,
    arrived: BTreeMap<EntryRef, HostTime>,
    /// Per entry a final cut voided: its stamp and the reason, kept while its frame is kept (`kept_from`), for
    /// S2's `void_reason`.
    void_reasons: BTreeMap<EntryRef, (Frame, pe_seams::agree::VoidReason)>,
    holds: BTreeMap<Frame, u32>,
    /// This member's newest root and verdict for each cut it was asked to vote on (by a vote or a revote answered
    /// `AlreadyVotedThisView`), above the final height: cast again on a pinned re-proposal of the cut (L4'), whose
    /// driver votes each cut once (agreement.md 3).
    pinned_roots: BTreeMap<CutRef, (Hash, SelfTest)>,
    /// The frame the driver's replica has stepped to (S3's `stepped`); none if the driver never says, which counts as
    /// keeping up with the present (F3 S2).
    stepped: Option<Frame>,
    /// A joiner's import (agreement.md 3, the lateness samples): set by [`Node::join`], cleared at the first tick its
    /// replica has stepped to E ([`Node::end_import`]). Meanwhile this member samples no lateness, and at the clear
    /// every peer's outage mark rises to the present, so their entries stamped before it go unsampled too. Entries
    /// sent to a joiner while it imports queue behind the import's own traffic: the friend test's joiner (2026-11-26
    /// 18:05Z run) took them about 1 s late and reported that, and the inviter's stamp-ahead lead held its own actions
    /// 0.8 s back for about 4 s.
    pub(crate) importing: bool,
    /// Each other member's highest stepped frame, from its `Progress`.
    progress: BTreeMap<MemberKey, Frame>,
    /// When this member last sent its own `Progress` (ns).
    progress_sent: Option<i64>,
    /// (v0.1.3 P2-3) When this member last sent its head announcement to every other member.
    heads_sent: Option<i64>,
    /// (M2 F1) The frame signatures held and the pair states ([`crate::sigs`]).
    sigs: crate::sigs::Sigs,
    /// (v0.1.3 P2-3) Each other member's latest verified head announcement, its next-stamp frame and its chains' heads,
    /// and when it came (one is checked per [`HEADS_MIN_NS`] per author).
    announced: BTreeMap<MemberKey, (Frame, Vec<pe_seams::ChainHead>, HostTime)>,
    /// (M2 F5 B) The author's signature on each of `announced`, so this member can pass the announcement on to a joiner
    /// as it was signed ([`Node::announcements`]).
    announced_sigs: BTreeMap<MemberKey, pe_seams::Signature>,
    /// (S3 v1.17; agreement.md 8a) The packages this member holds or is fetching.
    packages: crate::packages::Packages,
    /// Each other member's latest holder hint (ruling B): counted only while that member votes.
    holder_hints: BTreeMap<MemberKey, Vec<PackageId>>,
    /// Merge entries in the log that aren't final yet, by chain and seq.
    pending_m: BTreeMap<(ChainKey, u64), PendingM>,
    /// Packages accepted within the merge window: each id's segment hash and `F_M`.
    merged: BTreeMap<PackageId, (Hash, Frame)>,
    /// The accepted package of each segment within the window.
    merged_segments: BTreeMap<Hash, PackageId>,
    /// Checkpoint cuts within the window, by height: each one's frame and the running byte count through it.
    checkpoints: BTreeMap<u64, (Frame, u64)>,
    /// The running byte count of effective final entries through the final cut (each its payload plus 200).
    final_total: u64,
    /// (S3 v1.19; agreement.md 8a.3) Grid cuts, the landing queue and this member's own `Ready` signing.
    pub(crate) landings: crate::ready::Landings,
    /// (S3 v1.17, Part 3) The driver's history pins: each key's first kept frame.
    pins: BTreeMap<Hash, Frame>,
    /// Trim passes (about one per tick: a tick that resumes a trim under way and then publishes a cut runs two) that a
    /// pin stopped while the kept bytes were over `keep_bytes` (the coordinator's ruling C: kept, reported): how long a
    /// pin held over the cap, in ticks, not how many entries it kept.
    pinned_over_cap: u64,
    /// [`TRIM_PER_TICK`] (a test may lower it), what this tick may still trim, and whether a trim stopped on it.
    trim_per_tick: usize,
    trim_budget: usize,
    trim_pending: bool,
    /// [`APPLY_PER_TICK`] (a setting), what this tick may still read out, the read-outs of the final queue's first cuts
    /// (in queue order), and the most read out in one tick so far.
    apply_per_tick: usize,
    apply_budget: usize,
    applying: Vec<Applying>,
    applied_this_tick: usize,
    max_applied_per_tick: usize,
    /// How many queued cuts the batch being read out takes: those queued when its read-out began.
    batch_cuts: usize,
    /// Tests: `finalize` calls so far, the cuts the current one published, whether it stopped at a cut naming an entry
    /// not held, and whether cuts that went final after its batch's read-out began waited for the next batch.
    #[cfg(test)]
    finalize_calls: u64,
    #[cfg(test)]
    published_in_call: u64,
    #[cfg(test)]
    head_lacks_entries: bool,
    #[cfg(test)]
    deferred_in_call: bool,
    /// Tests: `finalize` calls that published a cut while a cut of its batch it could judge waited (none); calls that
    /// published two cuts or more, one read out over ticks; cuts left for the next batch; and cuts read out behind a cut
    /// that ended the epoch, dropped unpublished.
    #[cfg(test)]
    published_apart: u64,
    #[cfg(test)]
    batches_over_ticks: u64,
    #[cfg(test)]
    deferred_to_next_batch: u64,
    #[cfg(test)]
    dropped_behind_switch: u64,
    /// (9.2, a deferred merge) The driver's held merges: each package's base, and the final frame past which the hold
    /// lapses (twice the window past the merge's final cut).
    held_merges: BTreeMap<PackageId, (Frame, Frame)>,
    /// Holds that lapsed before the driver released them.
    merges_lapsed: u64,
    /// The packages whose `M` this member's own proposal included, and the view it proposed in (ruling B).
    led_m: BTreeMap<PackageId, u64>,
    /// Voters whose hint for a package this member ignores, until when (ns): they hinted it, but offered no root for
    /// this member's cut that included its `M` (ruling B).
    distrust: BTreeMap<(PackageId, MemberKey), i64>,
    /// (S3 v1.17) This member's own packages offered by the driver, each with when `take_protocol` last offered its
    /// `M` (None: not yet): `M` is offered only once q voters hold the package, and again a second later while no `M`
    /// of it is in the log (the driver may not have signed it), until one is.
    own_offers: BTreeMap<PackageId, Option<i64>>,
    /// Own offered packages with an `M` in the log that is neither decided nor void: not offered again meanwhile (M1).
    own_in_log: std::collections::BTreeSet<PackageId>,
    /// When each own offered package's first chunk last went to the voters: again every second until q hold it.
    offer_pushed: BTreeMap<PackageId, i64>,
    /// Votes cast again on a pinned re-proposal.
    recasts: u64,
    /// Proposals whose frame the cut floor raised above the lagged one ([`plan_cut`]).
    floored: u64,
    /// Views spared that the lag alone also stopped (the old rule neither proposed nor spared them), and the last.
    floor_spared: u64,
    floor_spared_view: u64,
    /// Per author, its entries made final by a cut after an earlier final cut had passed their stamp (each one a
    /// change below every replica's floor: a late re-run).
    late_finals: BTreeMap<MemberKey, u64>,
    /// Per author: the rate budget's tokens (thousandths of an entry) and when they were last topped up, and how many
    /// of its entries are held beyond the final cut.
    budget: BTreeMap<MemberKey, (u64, HostTime)>,
    pending_by_author: BTreeMap<MemberKey, usize>,
    /// How late other members' entries arrived, in frames: the last LATENESS_SAMPLES.
    lateness: std::collections::VecDeque<u64>,
    /// The largest lateness sampled at each arrival frame over the last LATENESS_WINDOW_S, oldest first: one pair
    /// per frame, so at most the window's frames however many members send (`Node::cut_lag_frames`).
    late_window: std::collections::VecDeque<(Frame, u64)>,
    /// The same samples per author (its last LATENESS_SAMPLES and its LATENESS_WINDOW_S window), for the quorum lag
    /// that bounds the cut floor ([`Node::quorum_lag_frames`]).
    author_late: BTreeMap<MemberKey, LateSamples>,
    /// The same samples per chain, signed (negative when an entry arrived before its stamp), with each entry's seq:
    /// the last CHAIN_LATENESS_SAMPLES of each other member's chain, which this member's votes and timeouts report
    /// (stamp-ahead, agreement.md 3).
    chain_lateness: BTreeMap<ChainKey, std::collections::VecDeque<(i64, u64)>>,
    /// Whether a sample came since the reports were last built.
    lateness_dirty: bool,
    /// Per author: the samples taken and the arrivals left out (fetched or hinted, or a claimed backlog).
    lateness_counts: BTreeMap<MemberKey, LatenessCounts>,
    /// When this member last received anything from each peer (directly: a forwarded message counts for its
    /// forwarder, not its origin).
    heard: BTreeMap<MemberKey, HostTime>,
    /// When this member first ticked (host ns): a peer never heard from counts as silent since then (scale fix 5.1).
    started: Option<i64>,
    /// (A'), scale fix 5.1: per author, until when its link to this member counts as lossy (host ns).
    lossy_until: BTreeMap<MemberKey, i64>,
    /// (B), scale fix 5.1: per voter and author, the chain and highest seq of the author's that the voter's latest
    /// verified vote or timeout names as held: whose votes show an author's newest head.
    vote_heads: BTreeMap<(MemberKey, MemberKey), (ChainId, u64)>,
    /// (B): the relays this member forwards for: per author, the members it sends what it gets first-hand from the
    /// author to.
    relay_subs: BTreeMap<MemberKey, std::collections::BTreeSet<MemberKey>>,
    /// (B): the relays this member holds: per author it hears nothing directly from, the peer forwarding to it.
    relay_asks: BTreeMap<MemberKey, RelayAsk>,
    /// (B): per (author, peer), until when that peer isn't asked to relay the author (host ns).
    relay_avoid: BTreeMap<(MemberKey, MemberKey), i64>,
    /// (B): while a forwarded core message is processed, its forwarder: faults are charged to it, never to the
    /// message's origin, and the origin's link isn't marked heard.
    relaying: Option<MemberKey>,
    /// Per author, the outage mark: this member's present frame at the first arrival after silence from that peer
    /// longer than `NodeConfig::outage_silence_s`, or at the first of its entries to come by another path while that
    /// peer's link is silent so long (v0.1.3 B2, `within_budget`). Its entries stamped below the mark waited out the outage, so they are an outage's
    /// backlog and go unsampled, whatever order they come in (@design-reviewer: a transport that queues
    /// through a dark path flushes the backlog, and the author's votes and timeouts from the outage with it, before any
    /// fresh claim; it was sampled with its whole outage age). Stamps rise, so once the backlog has drained no entry
    /// falls below the mark.
    outage_mark: BTreeMap<MemberKey, Frame>,
    /// Per author, its outage allowance (F3 K8, @coordinator-opus): how many more of its entries stamped
    /// below its outage mark this member admits without a token. Set at the mark from this member's own measure of the
    /// silence, never the author's claim: the silence's length at the author's rate (`per_s`) less the burst (which
    /// the tokens refill over it), at most the pending cap. So a member that goes quiet and then floods gets no more
    /// than it could have sent at its rate meanwhile, however often it does it.
    outage_allow: BTreeMap<MemberKey, u64>,
    /// Per author, when its outage allowance was last set (host ns). Within one silence of the author's own link (an
    /// allowance set after that link was last heard) the allowance only rises: see [`Node::set_outage_allow`]
    /// (v0.1.3 B2).
    outage_allow_at: BTreeMap<MemberKey, i64>,
    /// The other members' latest reports on this member's own chains: per reporter, the (epoch, view) of the vote or
    /// timeout that carried it (views restart in each epoch), the chain, frames and seq.
    reported: BTreeMap<MemberKey, ((u64, u64), ChainKey, i64, u64)>,
    /// The outage rule's voter side (agreement.md 3): the views this member abstained in, per own entry.
    abstained: AbstainBook,
    /// The outage rule's leader side: per chain whose claimed head is ahead of what this member holds, when it began
    /// capping its cuts for it and how long it waits. Kept once the wait runs out, so a chain is waited for once,
    /// until it reaches its claim.
    /// (b), scale fix 5.1: also the linked seq last seen and when it last advanced, so the wait runs on while the
    /// chain drains.
    cap_wait: BTreeMap<ChainKey, CapWait>,
    /// Since when each chain claimed ahead of what is held has had its held stamp more than the lag cap below the
    /// parent frame (host ns; v0.1.3's far-below-the-parent rule in `backlog_cap`).
    cap_below: BTreeMap<ChainKey, i64>,
    /// Per author, the backlog cap's hold bucket (v0.1.4, agreement.md 3; @fable-reviewer's direction): the time its
    /// chains may still hold this member's cut at the parent. Every other rule of the cap judges how the chain looks,
    /// which its author steers; this one budgets the harm. Kept across epochs, joins and leaves: a member that leaves
    /// keeps its bucket here until it has refilled and its lockout has run out.
    hold_bucket: BTreeMap<MemberKey, HoldBucket>,
    /// Every bucket's empties, a running total (`AgreeStats::cap_empties`): it keeps counting past a pruned bucket.
    cap_empties_total: u64,
    /// When `backlog_cap` last ran (host ns): the buckets drain and refill over the time since.
    hold_last: Option<i64>,
    /// (Tests only) time the buckets drained while this member led no view, ns: the drain counts every tick.
    #[cfg(test)]
    hold_drained_unled: i64,
    /// (Tests only) the authors whose chains made the last cap.
    #[cfg(test)]
    cap_last_authors: Vec<MemberKey>,
    /// (Tests only) the lowest level any hold bucket reached, ns (the honest rows' margin).
    #[cfg(test)]
    hold_low: i64,
    /// Abstentions noted (a diagnostic: v0.1.3's far-below measurement).
    abstentions: u64,
    /// Per author, the halving memory (coordinator, after @fable-reviewer): its chains whose last wait ended with the
    /// gap unfilled and that haven't reached that claim since. Each halves the author's next wait, down to none at
    /// [`MAX_HALVINGS`]; such a chain reaching its claim undoes its halving. A fill on another chain undoes nothing: an
    /// author's live chain starts and fills a short wait at nearly every cut (votes name its heads before they arrive),
    /// which would otherwise restore the full wait at once. So the total a hostile author can hold cuts back by
    /// unanswered claims is about twice its first wait. At most [`MAX_HALVINGS`] chains are kept per author, each with
    /// the host time its wait ran out; one lapses `NodeConfig::halving_keep_s` after that (a chain that can never
    /// reach its claim, an honest member's before a restart, would otherwise keep its halving for good).
    wait_halvings: BTreeMap<MemberKey, BTreeMap<ChainKey, i64>>,
    /// Per author: implausible pairs found in its signed chains (agreement.md 3, "Implausible chains"): two entries of
    /// one chain whose seq gap exceeds the rate budget for their stamp gap. Signed data only, so every member that holds
    /// the pair reaches the same verdict. It removes nobody (admins remove): it is counted, shows in the stats (the
    /// admin indicators' "implausible reports"), and the leader no longer waits for that author's claims while the
    /// flag in `implausible_at` holds.
    implausible: BTreeMap<MemberKey, u64>,
    /// Per author: the host time of its latest implausible pair. The flag lapses `NodeConfig::halving_keep_s` after
    /// that, as a halving does: the verdict depends on the judge's world rate as well as the session's budget, so an
    /// honest member misjudged at a rate change isn't left without waits for good. A hostile one is flagged again by
    /// its next implausible pair.
    implausible_at: BTreeMap<MemberKey, i64>,
    /// Per chain: the lowest seq (and its signed stamp) this member checked among the chain's entries stamped at or
    /// after `rate_since`, the far end of the fault rule's span check. Since the world rate last changed, so the span
    /// is judged at one rate: a signer charges its own bucket at the rate it had, and an honest chain signed at the
    /// full budget at 60 Hz would otherwise drift over the 90 Hz allowance after about 37 s (@chunks-reviewer).
    rate_anchor: BTreeMap<ChainKey, (u64, Frame)>,
    /// The frame at which this member last saw the world rate change (0 until it does).
    rate_since: u64,
    /// Per chain claimed by votes: each voter's highest claim, for the corroboration rule (a claim counts from the
    /// chain's author, or once t + 1 voters claim it). Only chains `vote_high` holds.
    vote_claims: BTreeMap<ChainKey, BTreeMap<MemberKey, u64>>,
    /// Per chain: the signed stamp of the entry at `seen_high`'s seq, clamped at the claim horizon as it stood when
    /// that entry was first seen, which bounds what a seen-beyond-a-hole claim counts for. Clamped then, not at each
    /// cut, so an unfilled claim stamped in the far future can't grow with time (@chunks-reviewer: after an
    /// implausible flag lapses it would otherwise be worth the whole pending cap).
    seen_stamp: BTreeMap<ChainKey, Frame>,
    /// This member's own budget on its stamps (thousandths of an entry, and the stamp it was last charged at):
    /// `submit` never signs more than the rate allows for its stamps, so an honest member's chain is never implausible
    /// (@fable-reviewer's trap 3: an agent's burst, a post-outage re-send).
    own_tokens: Option<(u64, Frame)>,
    /// (Tests only) `submit` signs past the own budget: the sim's flooder.
    #[cfg(test)]
    pub(crate) own_unbudgeted: bool,
    /// The epoch before this one, while it may still be needed (agreement.md 8).
    old_epoch: Option<OldEpoch>,
    /// The current epoch's governance state (agreement.md 8): who may admit.
    gov: GovState,
    /// The start record of the epoch this member is in, if it began at a reconfiguring cut: what a joiner admitted at
    /// it starts from ([`Node::epoch_start`]).
    start: Option<Vec<u8>>,
    /// The entry log on disk (P2-8): every frame `trim` drops from memory, for `entries_spilled`. `None` keeps no log
    /// there (the seam's default answer).
    spill: Option<std::cell::RefCell<Box<dyn crate::spill::SpillLog>>>,
    /// `entries_spilled` asks below `kept_from` with nothing to give (`AgreeStats::spill_misses`).
    spill_misses: std::cell::Cell<u64>,
    /// A joiner's: the world's root at E, certified by the start it joined from.
    start_root: Option<Hash>,
    /// A joiner's: the members that left at the E it started from, told that it has E final (as a remaining member
    /// tells them, `Wire::EpochFinal`), every [`EPOCH_FINAL_EVERY_NS`] until the deadline, ns: (to, until, last told).
    greet: Option<(Vec<MemberKey>, i64, i64)>,
    /// Members that left in an earlier epoch: their stray messages and entries are dropped without a fault.
    former: Vec<MemberKey>,
    /// This member signed its own `Leave`: it signs nothing after it.
    left: bool,
    /// The epoch's silence tally (agreement.md 8, "Silent members"), from the final log.
    tally: Tally,
    /// The silence clock: per member, the newest frame of new content signed by it that this member holds (an entry's
    /// stamp, or the present for a current vote or timeout). Set to the present when first looked at.
    heard_new: BTreeMap<MemberKey, Frame>,
    /// (S3 v1.20, "Not responding".) Per member, the newest frame it was heard acting, for [`Agreement::not_heard`]:
    /// an entry's own stamp (never past the present), or the present for a vote or timeout in this member's current
    /// view or the one before, or a non-voter's advancing `Progress`. Stricter than `heard_new`, whose vote window is
    /// [`SILENCE_VIEWS`], so a relayed vote from a few views back doesn't hide a frozen member. Set to the present when
    /// a member is first seen at a tick.
    acting: BTreeMap<MemberKey, Frame>,
    /// (S3 v1.20.) Members admitted that this member hasn't heard acting since their admission: [`pe_seams::agree::NotHeard::joining`].
    joined: BTreeSet<MemberKey>,
    /// Per member, when this member's next silence vote against it may be offered in this epoch (host ns): `silence_s`
    /// after one it signed, or [`SILENCE_RETRY_NS`] after an offer the driver didn't sign (@chunks-reviewer's Low 2 on
    /// 544655cf).
    voted: BTreeMap<MemberKey, i64>,
    /// Per key awaiting departure (the tally's `awaiting`), when this member last offered its `Remove{k, Departed}`
    /// (host ns). Created lazily, so a member admitted or restarted after the drop offers one too (@chunks-reviewer's
    /// Low 1 on 544655cf).
    departed_due: BTreeMap<MemberKey, i64>,
    /// Per epoch: the members that told this one the reconfiguring cut starting it is final there.
    settled: BTreeMap<u64, std::collections::BTreeSet<MemberKey>>,
    /// The epochs this member ended, newest last, at most [`RETIRED_EPOCHS`]: each one's certificate and committed
    /// blocks, served to a member that missed its reconfiguring cut (agreement.md 8).
    retired: std::collections::VecDeque<Retired>,
    /// Per member whose messages are of a later epoch: this member's ask for the certificate ending its own epoch
    /// (the epoch asked for, when it may ask again, the back-off), ns.
    epoch_asks: BTreeMap<MemberKey, (u64, i64, i64)>,
    /// Per (requester, epoch): when this member last sent it that epoch's certificate, ns.
    epoch_served: BTreeMap<(PeerId, u64), i64>,
    /// Ranged answers from ended epochs sent per requester this second (core::RANGE_SERVE_BYTES_PER_S).
    range_served: core::ServeBudget,
    /// Core messages of later epochs, the latest [`LATER_KEPT`]: replayed once this member reaches their epoch.
    later: std::collections::VecDeque<(PeerId, u64, core::Msg, HostTime)>,
    now: HostTime,
    present: Option<Frame>,
    rate_hz: u32,
    /// Whether `tick` has run: until then `rate_hz` is a default, not the session's rate, so no final cut is
    /// processed (the `Ready` grid, the merge window and the checkpoints count frames at the rate;
    /// @chunks-reviewer's Low 1 on 4a-2).
    ticked: bool,
}

const LATENESS_SAMPLES: usize = 256;
/// The window the adaptive cut lag takes its largest lateness over, seconds (`Node::cut_lag_frames`): as long as
/// stamp-ahead's window was (stamp.rs `LeadConfig::WINDOW`), so a spike keeps the cuts back as long as it kept the
/// lead up.
const LATENESS_WINDOW_S: f64 = 3.0;
/// `NodeConfig::outage_silence_s` in ns, clamped to 0.05-10 s (@design-reviewer's Low on 117d17d8: 0, a negative
/// value or NaN would mark every gap, and nothing would ever be sampled); NaN reads as the default 0.3 s.
fn outage_silence_ns(s: f64) -> i64 {
    let s = if s.is_nan() { 0.3 } else { s.clamp(0.05, 10.0) };
    (s * 1e9) as i64
}

/// Per chain, the samples a lateness report covers.
pub(crate) const CHAIN_LATENESS_SAMPLES: usize = 128;
/// Samples of a chain needed before this member reports on it.
const CHAIN_LATENESS_MIN: usize = 16;
/// A chain whose highest final stamp is this far below the final frame is silent: votes carry no report on it until a
/// newer entry of it is final (scale fix 5.3). From the final record, so every member drops and restores it at the
/// same final cut [I: 1 s].
const LATENESS_SILENT_S: f64 = 1.0;

/// How one author's entries counted toward the lateness samples (@design-reviewer's Low on stamp-ahead: on a jittery
/// slow link a vote's claim can overtake the entries it names, which then count as backlog and go unsampled).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatenessCounts {
    /// Arrivals sampled.
    pub sampled: u64,
    /// Arrivals left out as a claimed backlog (a vote or timeout had named them first).
    pub backlog: u64,
    /// Arrivals left out as fetched or hinted: late by construction.
    pub fetched: u64,
}
/// At most this many entries fetched on a vote's hint at once.
const MAX_HINTS: usize = 256;
/// A hinted fetch is dropped after this long if the entry hasn't come (no cut named it).
const HINT_TTL_NS: i64 = 5_000_000_000;
/// Samples needed before the lag adapts.
const LATENESS_MIN: usize = 32;
/// The payload of a `Leave` entry, class Protocol (agreement.md 8), the leaver's last entry, and its test. They live in
/// pe-seams, so that S2's replica reads a `Leave` without depending on S3's implementation.
pub use pe_seams::{ADMIT, Admit, GovState, GovVerdict, LEAVE, ROLE_ADMIN, is_leave};

/// An entry's place in the final log's order: stamp, tie rank, author, chain, seq (the membership rules' sort key).
/// A removed key's entries are compared with its `Remove`'s place by the whole key, so "after the `Remove`" is after
/// it in the log (@chunks-reviewer's Low on b5343f29); for a `Leave` the author is the leaver, and it orders as
/// (stamp, chain, seq) did.
type Place = (Frame, u64, MemberKey, pe_seams::ChainId, u64);

/// The membership changes made effective in an epoch so far (agreement.md 8), each key to its change's place in the
/// final log's order ([`Place`]).
#[derive(Clone, Default)]
struct Changes {
    leaves: BTreeMap<MemberKey, Place>,
    /// Each admitted key's place and the role its verdict names.
    admits: BTreeMap<MemberKey, (Place, u32)>,
    /// The keys among `leaves` that the silence tally removed: the world follows them by `Remove{k, Departed}`.
    silent: std::collections::BTreeSet<MemberKey>,
    /// (S3 v1.16) Members whose vote changes at the next epoch: each key's place and whether it then votes.
    voters: BTreeMap<MemberKey, (Place, bool)>,
}

/// A merge entry in the log, not final yet.
#[derive(Clone, Copy, Debug)]
struct PendingM {
    id: PackageId,
    /// Its segment's base frame: the merge window counts from it (L2).
    base: Frame,
}

/// One epoch's silence tally (agreement.md 8, "Silent members"), folded from the final log alone, so every member
/// counts the same.
#[derive(Clone, Default)]
struct Tally {
    /// The epoch's first cut's frame: a vote stamped below it is void (`NoChange`), so no vote combines across epochs.
    from: Frame,
    /// Each member's newest final entry's stamp in this epoch.
    newest: BTreeMap<MemberKey, Frame>,
    /// Each member with counted votes against it: each voter and its vote's stamp, always above `newest`.
    votes: BTreeMap<MemberKey, BTreeMap<MemberKey, Frame>>,
    /// Keys the tally removed whose `Remove{k, Departed}` isn't final yet ("awaiting departure"; coordinator): an `Admit` of one is void as `NoChange`, and a `Departed` is effective only for one. Unlike the
    /// rest it carries over epochs, and a joiner takes it from its `EpochStart`.
    awaiting: std::collections::BTreeSet<MemberKey>,
    /// (S3 v1.16) Each voter with counted demotions of it by other voters, this epoch: each voter that signed one and
    /// its newest such vote's stamp, always above `newest`. Like `votes`, a vote goes stale once k has a final entry
    /// stamped at or after it (k caught up; @design-reviewer's M1 on Part 1).
    demote: BTreeMap<MemberKey, BTreeMap<MemberKey, Frame>>,
}

impl Tally {
    fn new(from: Frame) -> Tally {
        Tally { from, ..Tally::default() }
    }

    /// The next epoch's tally, from its first cut's frame: empty but for the keys still awaiting departure.
    fn next(&mut self, from: Frame, removed: impl IntoIterator<Item = MemberKey>) -> Tally {
        let mut awaiting = std::mem::take(&mut self.awaiting);
        awaiting.extend(removed);
        Tally { from, awaiting, ..Tally::default() }
    }

    /// An entry of `k` stamped `stamp` became final: a vote against k stamped at or before it no longer counts (k was
    /// heard then).
    fn heard(&mut self, k: MemberKey, stamp: Frame) {
        let n = self.newest.entry(k).or_insert(stamp);
        if stamp <= *n && !self.votes.contains_key(&k) && !self.demote.contains_key(&k) {
            return;
        }
        *n = (*n).max(stamp);
        for map in [&mut self.votes, &mut self.demote] {
            if let Some(v) = map.get_mut(&k) {
                v.retain(|_, f| *f > stamp);
                if v.is_empty() {
                    map.remove(&k);
                }
            }
        }
    }

    /// Whether a vote against `k` stamped `stamp` is stale: below the epoch's first cut, or at or below k's newest final
    /// entry (k was alive at that frame, so a tie goes to k staying; @design-reviewer's L2 on 544655cf).
    fn stale(&self, k: &MemberKey, stamp: Frame) -> bool {
        stamp < self.from || self.newest.get(k).is_some_and(|n| stamp <= *n)
    }

    /// Count `voter`'s vote against `k`; the distinct voters now counted.
    fn count(&mut self, k: MemberKey, voter: MemberKey, stamp: Frame) -> usize {
        let v = self.votes.entry(k).or_default();
        let f = v.entry(voter).or_insert(stamp);
        *f = (*f).max(stamp);
        v.len()
    }

    /// Count `voter`'s silence vote against `k`, a non-voter, keeping only the votes stamped within `window` frames of
    /// the newest counted one; the distinct voters now counted (S3 v1.17, the coordinator's ruling on case 1). A
    /// non-voter in package mode has no final entries to make votes stale, so without the window votes from separate
    /// link blips, minutes apart, would add up to q (@design-reviewer's (a)).
    fn count_within(&mut self, k: MemberKey, voter: MemberKey, stamp: Frame, window: u64) -> usize {
        let v = self.votes.entry(k).or_default();
        let f = v.entry(voter).or_insert(stamp);
        *f = (*f).max(stamp);
        let newest = v.values().copied().max().unwrap_or(stamp);
        v.retain(|_, f| f.0.saturating_add(window) >= newest.0);
        v.len()
    }

    /// Count `voter`'s demotion of `k` (S3 v1.16); the distinct voters now counted. The caller checks `stale` first.
    fn count_demote(&mut self, k: MemberKey, voter: MemberKey, stamp: Frame) -> usize {
        let v = self.demote.entry(k).or_default();
        let f = v.entry(voter).or_insert(stamp);
        *f = (*f).max(stamp);
        v.len()
    }
}

impl Changes {
    fn len(&self) -> usize {
        self.leaves.len() + self.admits.len() + self.voters.len()
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// How long a member keeps its previous epoch's core after its reconfiguring cut E became final there, so members that
/// missed E's finality can still finish it (agreement.md 8: a member that missed it fetches it like a committed block).
const OLD_EPOCH_KEEP_NS: i64 = 30_000_000_000;

/// A vote or timeout for a view at least this far below this member's own is old content: it doesn't reset its
/// signer's silence clock ("Silent members").
const SILENCE_VIEWS: u64 = 4;

/// (S3 v1.20, "Not responding".) Seconds of not hearing a member acting before pe-app says it isn't responding, at
/// least; twice the current view's timeout when that is longer ([`Agreement::not_heard`]).
const NOT_RESPONDING_S: f64 = 5.0;

/// How soon a silence vote the driver didn't sign is offered again (host ns).
const SILENCE_RETRY_NS: i64 = 1_000_000_000;

/// How often a member offers a `Remove{k, Departed}` again while none is final (host ns).
const DEPARTED_EVERY_NS: i64 = 1_000_000_000;

/// How often a member that switched epochs tells the leavers that E is final here, while its old core is kept.
const EPOCH_FINAL_EVERY_NS: i64 = 1_000_000_000;

/// The epoch that ended at E: its core, kept for [`OLD_EPOCH_KEEP_NS`] to finish E's suffix with members that lag.
struct OldEpoch {
    core: Core,
    members: Vec<MemberKey>,
    until: i64,
    /// E's cut, which every suffix cut repeats, and its root.
    cut: Cut,
    root: Hash,
    /// The members that left at E, told that E is final here every [`EPOCH_FINAL_EVERY_NS`].
    leavers: Vec<MemberKey>,
    told: i64,
}

/// An epoch this member ended (agreement.md 8): the certificate that proves its reconfiguring cut E final, and the
/// proposals of the committed blocks the core still held (E and its ancestors, at most the core's 256), served to a
/// member that missed E: it takes the certificate in, and fetches E's ancestors it lacks block by block.
struct Retired {
    epoch: u64,
    /// E and its certified suffix, oldest first, and the top's certificate ([`crate::epoch::chain_of`]).
    proposals: Vec<core::Proposal>,
    top: Qc,
    bodies: BTreeMap<BlockId, core::Proposal>,
    /// The epoch's committed bodies in commit order (id, height, encoded bytes), served to ranged catch-ups and
    /// trimmed oldest first so that these and the current core's stay within one [`core::BODY_BYTES`].
    order: std::collections::VecDeque<(BlockId, u64, usize)>,
    bytes: usize,
}

/// (v0.1.3 P2-3; design note 5.) A member announces its chains' heads to every other member this often, on a timer of
/// its own: cuts stop in a stall, and a lost tail (a burst's last entries lost, the author quiet since) shows nowhere
/// else.
const HEADS_EVERY_NS: i64 = 250_000_000;
/// An author's announcements are checked at most once in this long: an honest one sends one per [`HEADS_EVERY_NS`] and
/// one per link back, and one ignored costs only until the next.
const HEADS_MIN_NS: i64 = 100_000_000;

/// How many ended epochs a member keeps to serve members that missed them (each at most 256 committed blocks).
const RETIRED_EPOCHS: usize = 8;
// (Each keeps the committed bodies its core kept, within one byte budget with the current core's: `trim_retired`.)
/// A member still in an ended epoch asks again for its certificate after this, doubling up to [`EPOCH_ASK_MAX_NS`].
const EPOCH_ASK_FIRST_NS: i64 = 1_000_000_000;
const EPOCH_ASK_MAX_NS: i64 = 8_000_000_000;
/// A member sends one requester one epoch's certificate at most this often.
const EPOCH_SERVE_EVERY_NS: i64 = 500_000_000;
/// How many core messages of later epochs a member keeps to replay once it reaches their epoch.
const LATER_KEPT: usize = 64;

/// A member abstains for one own entry in at most this many views, then votes (the outage rule's bound).
const ABSTAIN_VIEWS: usize = 2;
/// The outage rule's bounds (agreement.md 3). By progress (coordinator, @fable-reviewer's concern): at
/// most [`ABSTAIN_VIEWS`] abstentions between two final cuts, so a link that keeps every cut a fresh entry short
/// (a sustained one-way delay above the lag) can't stop finality. Per entry (@design-reviewer's L1): the highest own
/// seq whose abstentions are used up, never abstained for again, nor anything below it.
#[derive(Default)]
pub(crate) struct AbstainBook {
    spent: u64,
    views: BTreeMap<u64, Vec<u64>>,
    since_final: usize,
}

impl AbstainBook {
    /// Whether this member abstains in `view` for its own entry `seq`.
    pub(crate) fn abstains(&self, seq: u64, view: u64) -> bool {
        if self.views.get(&seq).is_some_and(|v| v.contains(&view)) {
            return true;
        }
        if seq <= self.spent || self.since_final >= ABSTAIN_VIEWS {
            return false;
        }
        self.views.get(&seq).is_none_or(|v| v.len() < ABSTAIN_VIEWS)
    }

    /// A cut became final, covering this member's own chain through `own_final`: abstaining is allowed again
    /// (within the per-entry bound), and entries it covers are forgotten.
    pub(crate) fn progressed(&mut self, own_final: u64) {
        self.since_final = 0;
        self.views.retain(|s, _| *s > own_final);
    }

    /// Record an abstention in `view` for `seq`: false if it was recorded already.
    pub(crate) fn note(&mut self, seq: u64, view: u64) -> bool {
        let v = self.views.entry(seq).or_default();
        if v.contains(&view) {
            return false;
        }
        v.push(view);
        self.since_final += 1;
        if v.len() >= ABSTAIN_VIEWS {
            self.spent = self.spent.max(seq);
            let spent = self.spent;
            self.views.retain(|s, _| *s > spent);
        }
        true
    }
}

/// Pacing's ack delay is the least of a member's latest this many samples (one per vote that names a new own entry,
/// so about 3 to 10 s of votes). A count, not a time, so an outage of any length keeps the samples from before it,
/// and the one sampled from the flush (the outage's age) is the only outsized one.
const ACK_SAMPLES: usize = 32;
/// How long the own chain's times are kept for sampling ack delays: longer than any delay pacing needs to allow.
const OWN_TIMES_NS: i64 = 10_000_000_000;

/// The leader's wait for a claimed backlog: its entries at the author's rate, plus this; and the longest it waits for a
/// chain whose held stamp is more than the lag cap below its parent frame (v0.1.3).
const CAP_WAIT_EXTRA_NS: i64 = 1_000_000_000;

/// The most one tick drains an author's hold bucket (v0.1.4, @fable-reviewer): a few ticks' worth, so a member that
/// didn't tick for seconds charges no author for the gap.
const HOLD_DRAIN_MAX_NS: i64 = 250_000_000;

/// After this many unanswered waits in a row, an author's claims are waited for no more (the halving memory).
const MAX_HALVINGS: u32 = 6;

/// At most this many own entries pushed when abstaining (the rest come by the range refetch the heads start).
const ABSTAIN_PUSH: usize = 256;
/// At most this many chains per author tracked from votes' heads alone.
const MAX_VOTE_CHAINS: usize = 4;
/// A range refetch claimed only by a vote's heads is given up after this many unanswered asks (the retry doubles,
/// so about 15 s at the default retry).
const RANGE_GIVE_UP: u32 = 5;
/// A gap is asked for by range only once it has lasted this long (a reorder in flight closes sooner).
const GAP_WAIT_NS: i64 = 150_000_000;
/// At most this many holes of one chain asked for in one round of the range refetch (v0.1.3 P2-3).
const MAX_HOLES: usize = 32;
/// (A'), scale fix 5.1: the gap wait for an author whose link to this member is silent or lossy. Nothing relays its
/// entries, so a hole there is a loss, not a reorder.
const GAP_WAIT_DEGRADED_NS: i64 = 40_000_000;
/// (A'): an author's link counts as lossy for this long after a gap on one of its chains needed a range ask.
const LOSSY_NS: i64 = 5_000_000_000;
/// (A'): the peers asked besides the author on each try for a degraded author's gap.
const ASK_PEERS: usize = 3;
/// (B), scale fix 5.1: the most (author, requester) pairs this member forwards for at once; past it, it refuses.
const RELAY_SERVE_MAX: usize = 16;
/// (B): an author others' votes show sending, and that has sent this member nothing for this long, gets a relay:
/// more than one cut interval (0.1 s), so a gap between its votes doesn't, and less than `outage_silence_s` (0.3 s), so
/// an outage's first entries aren't cut past (measured at n = 3: 38 of them void as late with 0.3 s).
const RELAY_QUIET_NS: i64 = 120_000_000;
/// (B): a requester repeats its `RelayFor{on}` this often while it holds the relay (it is idempotent).
const RELAY_RESEND_NS: i64 = 1_000_000_000;
/// (B): the direct link must deliver cleanly (heard, no gap) this long before the relay is turned off.
const RELAY_OFF_CLEAN_NS: i64 = 3_000_000_000;
/// (B): a new relay isn't judged for trailing until it has run this long: its first claim includes the hole from
/// before it started, which comes by range ask.
const RELAY_GRACE_NS: i64 = 1_000_000_000;
/// (B): the least a relay may trail a claimed head before it's left (about one cut lag, at least this).
const RELAY_TRAIL_MIN_NS: i64 = 500_000_000;
/// (B): a peer that refused, or was left for trailing, isn't asked again for that author for this long.
const RELAY_AVOID_NS: i64 = 10_000_000_000;

/// The leader's wait for one chain's claimed backlog (agreement.md 3, "The leader caps its cut"; (b), scale fix 5.1).
#[derive(Clone, Copy, Debug)]
struct CapWait {
    /// When it began, and its sized length (the claimed backlog at the author's rate, plus the extra, halved per
    /// the author's halving memory), host ns.
    since: i64,
    wait: i64,
    /// The chain's linked seq when last looked at, and when it last advanced (host ns).
    linked: u64,
    advanced: i64,
    /// The claim it waits for, as bounded when it began: reached, the gap was filled.
    claim: u64,
    /// It stopped holding with the gap unfilled (counted once in the author's halving memory).
    lapsed: bool,
}

impl CapWait {
    /// Whether the cap still holds for its chain at `now`: within its sized wait; past it while the chain keeps
    /// advancing (it moved in the last `CAP_WAIT_EXTRA_NS`), up to `bound` from the wait's start, the pending cap's
    /// worth at the author's rate plus the extra ((b), scale fix 5.1: without the relay a backlog drains by fetch,
    /// slower than the author's rate after a blackout of everyone; a drip-feeding author holds cuts back no longer than
    /// the bound already allowed). `unbounded` is the `CapWaitUnbounded` mutant.
    fn holds(&self, now: i64, bound: i64, unbounded: bool) -> bool {
        let age = now.saturating_sub(self.since);
        let draining = now.saturating_sub(self.advanced) <= CAP_WAIT_EXTRA_NS;
        (age <= bound || unbounded) && (age <= self.wait || draining)
    }

    /// [`CapWait::holds`] for a chain whose held stamp is more than the lag cap below the leader's parent frame: at
    /// most `CAP_WAIT_EXTRA_NS` from `since`, when it was first seen there, and never longer than otherwise. The
    /// parent already passed what the chain lacks up to it, so a long wait there only stalls (v0.1.3: @shader-lang's
    /// 30 s stand-still at n = 3 after a member's 60 s dark).
    fn holds_below(&self, now: i64, since: i64, bound: i64, unbounded: bool) -> bool {
        now.saturating_sub(since) <= CAP_WAIT_EXTRA_NS && self.holds(now, bound, unbounded)
    }
}

/// One author's hold bucket (v0.1.4, [`Node::backlog_cap`]): its level (ns), whether it emptied and waits to refill to
/// full, how often it emptied, and when it last did (host ns): for `halving_keep_s` after an empty, the author's
/// claims hold nothing at or below the parent (the lockout).
#[derive(Clone, Copy, Debug)]
struct HoldBucket {
    level: i64,
    empty: bool,
    empties: u64,
    last_empty: i64,
}

/// (B), scale fix 5.1: a relay this member holds for an author it hears nothing directly from.
#[derive(Clone, Debug)]
struct RelayAsk {
    /// The member forwarding the author's messages to this one.
    peer: MemberKey,
    /// When this relay was asked for (host ns).
    began: i64,
    /// When `RelayFor{on}` was last sent to it (host ns).
    sent: i64,
    /// Since when the direct link has delivered cleanly (host ns), if it has.
    clean_since: Option<i64>,
    /// A head of the author's that others' votes claim and this member hasn't linked yet, and since when.
    waiting: Option<(ChainId, u64, i64)>,
}

/// An entry's place on its chain: (author, chain, seq). Only one entry is final at a place; forks share it.
type ChainPlace = (MemberKey, pe_seams::ChainId, u64);

fn place_of(e: &SignedEntry) -> ChainPlace {
    (e.entry.author, e.entry.chain, e.entry.seq)
}

fn tie_rank(line: LineId, frame: Frame, author: &MemberKey) -> u64 {
    let mut h = Hasher::new("pe.log.tie");
    h.write_hash(&line.0).write_u64(frame.0).write(&author.0);
    let b = h.finish().0;
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

fn rejected_kind(r: &Rejected) -> FaultKind {
    match r {
        Rejected::Shape(_) => FaultKind::Malformed,
        Rejected::OtherLine => FaultKind::WrongLine,
        Rejected::BadSignature => FaultKind::BadSignature,
    }
}

fn fault_kind(f: &CoreFault) -> FaultKind {
    match f {
        CoreFault::NotMember => FaultKind::NotMember,
        CoreFault::BadSignature => FaultKind::BadSignature,
        CoreFault::Equivocation => FaultKind::Equivocation,
        CoreFault::BadCertificate | CoreFault::BadBlock | CoreFault::BadReport | CoreFault::BadVote => {
            FaultKind::Protocol
        }
    }
}

impl Node {
    /// The lowest, over every chain of member `m` held here, of the stamp its contiguous prefix reaches, as
    /// [`EntrySource::horizon`] takes it (the horizon is the lowest of these over the present members, held from going
    /// back): this member can count every entry `m` stamped below it as held.
    fn member_horizon(&self, m: &MemberKey) -> Frame {
        let mut low: Option<Frame> = None;
        let keys = self.log.keys();
        if *m == self.me {
            // This member's own entries are all here, and it stamps none below its next-stamp frame (P2-3).
            return self.own_next();
        }
        let mut any = false;
        let admitted = self.admitted_at.get(m).copied();
        let ann = self.announced.get(m);
        // An announced next-stamp frame counts at most up to this member's present plus the frame tolerance, and
        // not at all before it has a present.
        let cap = self.present.map(|p| Frame(p.0.saturating_add(self.tolerance_frames())));
        let counted = |next: Frame| cap.map(|c| next.min(c));
        for &key in keys.iter().filter(|k| k.author == *m) {
            let fin = self.final_high.get(&key).copied();
            let linked = self.pred_head.get(&key).and_then(|(_, id)| self.log.get(&key, id)).map(|e| e.entry.stamp);
            let Some(h) = fin.max(linked) else { continue };
            any = true;
            // Nothing of its author stamped below its admission frame has effect, on any chain (S3 v1.20), so an
            // old chain of a key admitted again holds the horizon no lower than that (@fable-reviewer's Low).
            let mut h = admitted.map_or(h, |f| h.max(f));
            // Held through the head its author last announced for it: it stamps nothing there below its
            // next-stamp frame any more (design note 2.3, P2-3). A chain that ended stops counting this way. An
            // announcement that names no chain says its author's Node has signed nothing (pred_head drops an own
            // chain only when this member is removed, and my_head is never reset), and a Node starts only at genesis
            // or behind a new Admit, so every chain held for it here predates its admission: it counts from the
            // next-stamp frame too. The log keeps a departed author's chains, so without this an idle player rejoined
            // under the same key held the horizon at its admission and was awaited by every later join
            // (@engine-architect's Low on P2-6' a43667c26).
            if let Some((next, cs, _)) = ann
                && (cs.is_empty() || cs.iter().any(|c| c.chain == key.chain && self.linked_seq(&key) >= c.seq))
                && let Some(n) = counted(*next)
            {
                h = h.max(n);
            }
            low = Some(low.map_or(h, |l| l.min(h)));
        }
        // A chain its author announced that this member's log doesn't hold. Held through the announced seq all the
        // same (a joiner's import holds an idle member's chain only as a final head, @engine-architect's L2), it
        // counts from the next-stamp frame; otherwise none of it is held through, and it counts from the author's
        // admission, as a member with no chain does.
        if let Some((next, cs, _)) = ann {
            for c in cs {
                let key = ChainKey { author: *m, chain: c.chain };
                if keys.contains(&key) {
                    continue;
                }
                if self.linked_seq(&key) >= c.seq
                    && let Some(n) = counted(*next)
                {
                    let h = admitted.map_or(n, |f| f.max(n));
                    low = Some(low.map_or(h, |l| l.min(h)));
                    any = true;
                } else {
                    any = false;
                    break;
                }
            }
        }
        if !any {
            // A member with no chain here counts from its admission, or else from the first frame this member
            // knows (the line's first cut, or E for a joiner): never above a stamp it can still send
            // (@fable-reviewer's Low on 67e61e31b: a member that never inputs left the horizon `None`).
            let f = self.admitted_at.get(m).copied().unwrap_or(self.cfg.genesis.at.frame);
            // An author that announced no chain at all has signed nothing it hasn't sent: it counts from its
            // next-stamp frame, as an idle author's held chain does, so a member that never inputs doesn't hold the
            // horizon at its admission (@fable-reviewer's M3 on P2-6' 7a8443a6c: a live member who had made no entry
            // was awaited for good by a join).
            let f = match ann {
                Some((next, cs, _)) if cs.is_empty() => counted(*next).map_or(f, |n| f.max(n)),
                _ => f,
            };
            low = Some(low.map_or(f, |l| l.min(f)));
        }
        low.unwrap_or(self.cfg.genesis.at.frame)
    }
}

impl Node {
    pub fn new(cfg: NodeConfig, signer: Box<dyn Signer>, verifier: Box<dyn Verifier>, now: HostTime) -> Node {
        Node::build(cfg, signer, verifier, now, 0)
    }

    /// A joiner's node (agreement.md 8), from the start record its inviter sent ([`Node::epoch_start`]), checked
    /// against the epoch its invite pins (`pinned`, with `pinned_members`). `cfg` is the line's configuration as at
    /// genesis (line and settings); its members, genesis and governance state are replaced by the start's. The node
    /// starts in epoch `pinned + 1` with E as its genesis. The world's root at E, which the joiner's import must match,
    /// is [`Node::start_root`].
    pub fn join(
        mut cfg: NodeConfig,
        start: &[u8],
        pinned: u64,
        pinned_members: &[MemberKey],
        signer: Box<dyn Signer>,
        verifier: Box<dyn Verifier>,
        now: HostTime,
    ) -> Result<Node, crate::epoch::StartError> {
        use crate::epoch::StartError;
        let start = codec::decode_start(start).map_err(|_| StartError::Malformed)?;
        // Sorted and distinct, as `verify` expects (@design-reviewer's Low 2 on b84295a2).
        let mut pinned_members = pinned_members.to_vec();
        pinned_members.sort();
        pinned_members.dedup();
        let pinned_members = &pinned_members[..];
        let e = start.verify(cfg.line, pinned, pinned_members, signer.key(), verifier.as_ref())?.clone();
        let (_, eqc) = start.chain[0].clone();
        cfg.members = start.members.clone();
        cfg.non_voters = start.non_voters.clone();
        cfg.genesis = e.clone();
        cfg.genesis_gov = start.gov.clone();
        let mut node = Node::build(cfg, signer, verifier, now, pinned + 1);
        node.former = pinned_members.iter().filter(|m| !start.members.contains(m)).copied().collect();
        for h in start.heads {
            let _ = node.log.insert(h, node.verifier.as_ref());
        }
        node.final_high = start.final_high.into_iter().collect();
        node.admitted_at = start.admitted.into_iter().collect();
        node.tally.awaiting = start.awaiting.into_iter().collect();
        // The merge records at E (start v4): E's own row is the record's, with its running byte count.
        node.checkpoints = start.checkpoints.iter().map(|(h, f, t)| (*h, (*f, *t))).collect();
        node.checkpoints.insert(node.final_heads.at.height, (node.final_heads.at.frame, start.total));
        node.final_total = start.total;
        node.landings = crate::ready::Landings::restore(
            node.cfg.ready_age as u64,
            start.landings.g,
            start.landings.grid,
            start.landings.queue,
            start.landings.last_verdict,
        );
        for (id, seg, f) in start.merged {
            node.merged.insert(id, (seg, f));
            node.merged_segments.insert(seg, id);
        }
        node.sync_kept();
        node.final_cut = Some(FinalCut { cut: e, root: eqc.root, voters: eqc.votes });
        node.start_root = Some(eqc.root);
        node.importing = true;
        if !node.former.is_empty() {
            node.greet = Some((node.former.clone(), now.0 + OLD_EPOCH_KEEP_NS, i64::MIN));
        }
        Ok(node)
    }

    fn build(cfg: NodeConfig, signer: Box<dyn Signer>, verifier: Box<dyn Verifier>, now: HostTime, epoch: u64) -> Node {
        let me = signer.key();
        let core = Core::new(
            CoreConfig {
                line: cfg.line,
                // The core runs over the voters only: q, the rotation and timeouts count them (agreement.md 8).
                members: cfg.voters(),
                genesis: cfg.genesis.clone(),
                timing: cfg.timing,
                epoch,
            },
            me,
            now,
        );
        let mut core = core;
        core.set_followers(cfg.non_voters.clone());
        core.set_body_cap(cfg.body_bytes);
        #[cfg(feature = "mutants")]
        let core = {
            let mut core = core;
            core.set_mutation(cfg.mutation);
            core
        };
        let start = cfg.genesis.at.frame;
        let start_height = cfg.genesis.at.height;
        let final_block = core.committed().0;
        Node {
            me,
            signer,
            verifier,
            core,
            log: ChainLog::new(cfg.line),
            by_ref: BTreeMap::new(),
            my_head: None,
            out: Vec::new(),
            events: Vec::new(),
            final_queue: Vec::new(),
            final_cut: None,
            final_heads: cfg.genesis.clone(),
            final_block,
            root_cache: std::cell::RefCell::new(None),
            root_cache_builds: std::cell::Cell::new(0),
            fold_blocks_judged: std::cell::Cell::new(0),
            fold_truncations: std::cell::Cell::new(0),
            check_cache: std::cell::RefCell::new(None),
            candidate_checks: std::cell::Cell::new(0),
            deferred: BTreeMap::new(),
            defer_store: None,
            shed_from: BTreeMap::new(),
            held_high: BTreeMap::new(),
            shed_entries: 0,
            outage_admitted: 0,
            verify_budget: BTreeMap::new(),
            unchecked: BTreeMap::new(),
            unchecked_shed: 0,
            range_above: 0,
            #[cfg(test)]
            by_id_inserted: 0,
            by_seq: BTreeMap::new(),
            seen_high: BTreeMap::new(),
            vote_high: BTreeMap::new(),
            vote_ignored: BTreeMap::new(),
            gap_since: BTreeMap::new(),
            own_times: std::collections::VecDeque::new(),
            range_asked: BTreeMap::new(),
            serve_budget: BTreeMap::new(),
            acked: BTreeMap::new(),
            ack_delay: BTreeMap::new(),
            final_by_frame: BTreeMap::new(),
            final_bytes: 0,
            predicted: BTreeMap::new(),
            pred_head: BTreeMap::new(),
            view_by_frame: BTreeMap::new(),
            horizon_high: std::cell::Cell::new(None),
            admitted_at: BTreeMap::new(),
            keep_tail: None,
            final_at: HashMap::new(),
            late_low: BTreeMap::new(),
            changed_from: None,
            kept_from: start,
            keep_cv: start,
            keep_floor: start,
            started_at: start,
            held_below: [BTreeMap::new(), BTreeMap::new()],
            held_short: [Default::default(), Default::default()],
            held_short_over: [false; 2],
            held_bytes: 0,
            held_cap: HELD_BELOW_BYTES,
            held_dropped: 0,
            wanted: BTreeMap::new(),
            hinted: BTreeMap::new(),
            final_high: BTreeMap::new(),
            arrived: BTreeMap::new(),
            void_reasons: BTreeMap::new(),
            holds: BTreeMap::new(),
            pinned_roots: BTreeMap::new(),
            stepped: None,
            importing: false,
            progress: BTreeMap::new(),
            progress_sent: None,
            heads_sent: None,
            // (@neon-reviewer's L5 on F1b) Rounded to the cut grid from the start, at the default rate `rate_hz`
            // holds until the first tick sets the session's.
            sigs: crate::sigs::Sigs::new(pe_seams::sig_interval(cfg.sig_every, cfg.cut_every(60))),
            announced: BTreeMap::new(),
            announced_sigs: BTreeMap::new(),
            packages: crate::packages::Packages::default(),
            holder_hints: BTreeMap::new(),
            pending_m: BTreeMap::new(),
            merged: BTreeMap::new(),
            merged_segments: BTreeMap::new(),
            // Genesis (or a joiner's E) is a checkpoint (@fable-reviewer's fix 1).
            checkpoints: BTreeMap::from([(start_height, (start, 0))]),
            final_total: 0,
            landings: crate::ready::Landings::new(cfg.ready_age as u64),
            pins: BTreeMap::new(),
            pinned_over_cap: 0,
            trim_per_tick: TRIM_PER_TICK,
            trim_budget: TRIM_PER_TICK,
            trim_pending: false,
            apply_per_tick: APPLY_PER_TICK,
            apply_budget: APPLY_PER_TICK,
            applying: Vec::new(),
            applied_this_tick: 0,
            max_applied_per_tick: 0,
            batch_cuts: 0,
            #[cfg(test)]
            finalize_calls: 0,
            #[cfg(test)]
            published_in_call: 0,
            #[cfg(test)]
            head_lacks_entries: false,
            #[cfg(test)]
            deferred_in_call: false,
            #[cfg(test)]
            published_apart: 0,
            #[cfg(test)]
            batches_over_ticks: 0,
            #[cfg(test)]
            deferred_to_next_batch: 0,
            #[cfg(test)]
            dropped_behind_switch: 0,
            held_merges: BTreeMap::new(),
            merges_lapsed: 0,
            led_m: BTreeMap::new(),
            distrust: BTreeMap::new(),
            own_offers: BTreeMap::new(),
            own_in_log: std::collections::BTreeSet::new(),
            offer_pushed: BTreeMap::new(),
            recasts: 0,
            floored: 0,
            floor_spared: 0,
            floor_spared_view: 0,
            late_finals: BTreeMap::new(),
            budget: BTreeMap::new(),
            pending_by_author: BTreeMap::new(),
            lateness: std::collections::VecDeque::new(),
            late_window: std::collections::VecDeque::new(),
            author_late: BTreeMap::new(),
            chain_lateness: BTreeMap::new(),
            lateness_dirty: false,
            lateness_counts: BTreeMap::new(),
            reported: BTreeMap::new(),
            heard: BTreeMap::new(),
            started: None,
            lossy_until: BTreeMap::new(),
            vote_heads: BTreeMap::new(),
            relay_subs: BTreeMap::new(),
            relay_asks: BTreeMap::new(),
            relay_avoid: BTreeMap::new(),
            relaying: None,
            outage_mark: BTreeMap::new(),
            outage_allow: BTreeMap::new(),
            outage_allow_at: BTreeMap::new(),
            abstained: AbstainBook::default(),
            cap_wait: BTreeMap::new(),
            cap_below: BTreeMap::new(),
            hold_bucket: BTreeMap::new(),
            cap_empties_total: 0,
            hold_last: None,
            #[cfg(test)]
            hold_drained_unled: 0,
            #[cfg(test)]
            cap_last_authors: Vec::new(),
            #[cfg(test)]
            hold_low: i64::MAX,
            abstentions: 0,
            wait_halvings: BTreeMap::new(),
            implausible: BTreeMap::new(),
            implausible_at: BTreeMap::new(),
            rate_anchor: BTreeMap::new(),
            rate_since: 0,
            vote_claims: BTreeMap::new(),
            seen_stamp: BTreeMap::new(),
            own_tokens: None,
            #[cfg(test)]
            own_unbudgeted: false,
            old_epoch: None,
            start: None,
            spill: None,
            spill_misses: std::cell::Cell::new(0),
            start_root: None,
            greet: None,
            gov: cfg.genesis_gov.clone(),
            former: Vec::new(),
            left: false,
            tally: Tally::new(start),
            heard_new: BTreeMap::new(),
            acting: BTreeMap::new(),
            joined: BTreeSet::new(),
            voted: BTreeMap::new(),
            departed_due: BTreeMap::new(),
            settled: BTreeMap::new(),
            retired: std::collections::VecDeque::new(),
            epoch_asks: BTreeMap::new(),
            epoch_served: BTreeMap::new(),
            range_served: core::ServeBudget::default(),
            later: std::collections::VecDeque::new(),
            now,
            present: None,
            rate_hz: 60,
            ticked: false,
            cfg,
        }
    }

    /// How many votes this member cast again on a pinned re-proposal of a split cut.
    pub fn recasts(&self) -> u64 {
        self.recasts
    }

    /// How many times this member checked the votable proposal afresh, walking from the final cut to its cut.
    pub fn candidate_checks(&self) -> u64 {
        self.candidate_checks.get()
    }

    /// Cast this member's newest root again when the current view re-proposes a split cut it was asked to vote on (the
    /// pin, L4'): a driver votes each cut once, and a revote after a repair counts only from the next view, so without
    /// this nobody would vote in the pinned views. Never sends a self-test report (the report went out with the
    /// verdict's own vote), so a long repair doesn't walk into the per-member report bound.
    fn recast_pinned(&mut self) {
        let committed = self.core.committed().1;
        self.pinned_roots.retain(|c, _| c.height > committed);
        let Some((p, Check::Ok)) = self.candidate() else { return };
        let (id, parent, cut) = (p.block.id(), p.block.parent, p.block.cut.clone());
        if self.held(cut.at.frame) || self.core.split_cut_on(&parent).as_ref() != Some(&cut) {
            return;
        }
        let Some(&(root, self_test)) = self.pinned_roots.get(&cut.at) else { return };
        let heads = self.heads_beyond(&cut.at);
        if self.core.vote(id, root, self_test, heads, self.now, self.signer.as_ref()).is_some() {
            self.recasts += 1;
            self.events.push(AgreeEvent::Voted { cut: cut.at, root, self_test });
        }
    }

    pub fn core(&self) -> &Core {
        &self.core
    }

    #[cfg(test)]
    pub(crate) fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn final_frame(&self) -> Frame {
        self.final_heads.at.frame
    }

    fn frames(&self, s: f64) -> u64 {
        (s * self.rate_hz as f64).ceil().max(0.0) as u64
    }

    /// How many of this member's proposals the cut floor raised above the lagged frame ([`plan_cut`]).
    pub fn floored(&self) -> u64 {
        self.floored
    }

    /// How many views this member spared for a cap that its lag alone also stopped (spared since the cut floor; before
    /// it, such a view was neither proposed nor spared).
    pub fn floor_spared(&self) -> u64 {
        self.floor_spared
    }

    /// How many of `author`'s entries became final below an earlier final cut's frame (late, applied by re-run).
    pub fn late_finals(&self, author: &MemberKey) -> u64 {
        self.late_finals.get(author).copied().unwrap_or(0)
    }

    /// How far behind its present this member, as leader, names a cut's frame.
    pub fn cut_lag_frames(&self) -> u64 {
        self.lag_from(&self.lateness, &self.late_window)
    }

    /// The lag from one set of samples ([`Node::cut_lag_frames`]'s rule): `cut_lag_s` until there are LATENESS_MIN.
    fn lag_from(
        &self,
        lateness: &std::collections::VecDeque<u64>,
        late_window: &std::collections::VecDeque<(Frame, u64)>,
    ) -> u64 {
        if lateness.len() < LATENESS_MIN {
            return self.frames(self.cfg.cut_lag_s);
        }
        // The larger of the 95th percentile of the kept samples and the largest lateness sampled over the last
        // LATENESS_WINDOW_S before the present (v0.1.2, option A, @coordinator-opus, 2026-11-30). With no stamp-ahead
        // (input delay 0 by default, app.md 3.2) every entry arrives late by its whole delay: once a spike's first late
        // entry arrives, the cuts stay back for the window, however many members send. Never lower than the 95th
        // percentile alone, which also remembers a jittery link across a pause.
        let mut v: Vec<u64> = lateness.iter().copied().collect();
        v.sort_unstable();
        let p95 = v[(v.len() * 95 / 100).min(v.len() - 1)];
        let window = self.frames(LATENESS_WINDOW_S);
        let recent = self
            .present
            .map(|now| {
                late_window.iter().filter(|w| w.0.0.saturating_add(window) >= now.0).map(|w| w.1).max().unwrap_or(0)
            })
            .unwrap_or(0);
        let p = p95.max(recent);
        let lag = p + self.frames(self.cfg.cut_lag_margin_s);
        lag.clamp(self.frames(self.cfg.cut_lag_floor_s), self.frames(self.cfg.cut_lag_cap_s))
    }

    /// The quorum lag (v0.1.3, bounding the cut floor): each other voter's lag from its own entries' lateness, by
    /// [`Node::cut_lag_frames`]'s rule, and the q-1-th smallest of them, so that with this member's own entries a quorum
    /// of authors' entries is in by then. One author's stale stamps move [`Node::cut_lag_frames`] but not this; at n = 2
    /// it is the other member's lag, the same as `cut_lag_frames`, so the floor never moves a cut there.
    pub fn quorum_lag_frames(&self) -> u64 {
        let q = self.core.quorum();
        let empty: LateSamples = (std::collections::VecDeque::new(), std::collections::VecDeque::new());
        let mut lags: Vec<u64> = self
            .cfg
            .members
            .iter()
            .filter(|m| **m != self.me && !self.cfg.non_voters.contains(m))
            .map(|m| {
                let (samples, win) = self.author_late.get(m).unwrap_or(&empty);
                self.lag_from(samples, win)
            })
            .collect();
        lags.sort_unstable();
        match q.checked_sub(2) {
            Some(i) => lags.get(i).copied().unwrap_or_else(|| self.cut_lag_frames()),
            None => self.frames(self.cfg.cut_lag_floor_s),
        }
    }

    fn tolerance_frames(&self) -> u64 {
        if self.core.mutated(Mutation::HorizonRuleOff) {
            return u64::MAX / 2;
        }
        (self.cfg.frame_tolerance_s * self.rate_hz as f64).ceil().max(0.0) as u64
    }

    fn send_all(&mut self, lane: Lane, w: &Wire, except: &[MemberKey]) {
        let bytes = Bytes::from(codec::encode(w));
        for m in &self.cfg.members {
            if *m != self.me && !except.contains(m) {
                self.out.push(Outgoing { to: *m, lane, bytes: bytes.clone() });
            }
        }
    }

    fn fault(&mut self, from: PeerId, author: Option<MemberKey>, kind: FaultKind, detail: String) -> Fault {
        // A forwarded message's fault is its forwarder's (scale fix 5.1): a relay can't get its origin blamed.
        let from = self.relaying.unwrap_or(from);
        let f = Fault { from, author, kind, detail };
        self.events.push(AgreeEvent::Fault(f.clone()));
        f
    }

    // ---- entries ----

    /// Hold an entry. Returns whether it is new.
    fn hold(&mut self, e: SignedEntry, from: PeerId, at: HostTime) -> Result<bool, Fault> {
        self.hold_with(e, from, at, false)
    }

    /// [`Node::hold`], with `paid`: the sender's check budget was already taken for it (an entry from its unchecked
    /// queue).
    fn hold_with(&mut self, e: SignedEntry, from: PeerId, at: HostTime, paid: bool) -> Result<bool, Fault> {
        let id = e.id();
        let author = e.entry.author;
        if self.former.contains(&author) || !self.cfg.members.contains(&author) {
            // Asked for before its author left (a cut of the old epoch named it): never fetched again.
            self.wanted.remove(&id);
            self.hinted.remove(&id);
        }
        if self.former.contains(&author) {
            // A leaver's entry after its epoch ended: void anyway, and honest stragglers aren't faults.
            return Ok(false);
        }
        if !self.cfg.members.contains(&author) {
            self.events.push(AgreeEvent::Refused { entry: id, author, kind: FaultKind::NotMember });
            return Err(self.fault(from, Some(author), FaultKind::NotMember, "entry by a non-member".into()));
        }
        let key = ChainKey::of(&e);
        let solicited = self.wanted.contains_key(&id);
        // Behind the sender's waiting unverified entries, first in first out (@fable-reviewer's F4), or past its check
        // budget: it waits unverified in the sender's queue, checked as that budget refills (v0.1.3 P2-2; never dropped
        // unchecked any more).
        let behind = self.unchecked.get(&from).is_some_and(|q| !q.0.is_empty());
        if author != self.me
            && !solicited
            && !paid
            && !self.by_ref.contains_key(&id)
            && (behind || !self.may_verify(from, author, at))
        {
            self.wait_unchecked(e, from, at);
            return Ok(false);
        }
        let unchecked = AcceptAll;
        let skip_sig = self.core.mutated(Mutation::NoSignatureCheck);
        let checked = {
            let verifier: &dyn Verifier = if skip_sig { &unchecked } else { self.verifier.as_ref() };
            self.log.check(&e, verifier)
        };
        // Spec 2's order: shape, line, member, signature, then the budget (@design-reviewer's Medium 1). An entry that
        // fails a check is the sending peer's fault: the author it claims never signed it.
        if let Err(r) = checked {
            let kind = rejected_kind(&r);
            self.events.push(AgreeEvent::Refused { entry: id, author, kind });
            return Err(self.fault(from, None, kind, format!("{r:?} (claims author {author:?})")));
        }
        let horizon = Frame(self.claim_horizon());
        let seen = self.seen_high.entry(key).or_default();
        if e.entry.seq > *seen {
            // New content signed by the author: its silence clock moves to the entry's stamp ("Silent members").
            let h = self.heard_new.entry(author).or_insert(e.entry.stamp);
            *h = (*h).max(e.entry.stamp);
            let stamp = self.present.map_or(e.entry.stamp, |p| e.entry.stamp.min(p));
            let a = self.acting.entry(author).or_insert(stamp);
            *a = (*a).max(stamp);
            self.joined.remove(&author);
            *seen = e.entry.seq;
            self.seen_stamp.insert(key, e.entry.stamp.min(horizon));
        }
        // While the author has entries waiting, a new one waits behind them, in chain order, rather than taking the
        // budget first.
        let queued = !solicited && self.deferred.get(&author).is_some_and(|q| !q.entries.is_empty());
        if author != self.me
            && !self.by_ref.contains_key(&id)
            && (queued || !self.within_budget(author, solicited, e.entry.stamp, at))
        {
            // Over the budget: delay it, never lose it (coordinator). It waits, checked, in the author's
            // queue, and is admitted (and relayed) in chain order as the budget refills; only an overflow is refused.
            return self.defer(e, from, at);
        }
        self.insert_checked(e, from, at)
    }

    /// Queue an entry past `from`'s check budget, unverified, in `from`'s own queue (condition 1). Past the sender's bound
    /// ([`UNCHECKED_BYTES`]) the newest end is shed: the arrival itself, so what waits stays a run per chain.
    fn wait_unchecked(&mut self, e: SignedEntry, from: PeerId, at: HostTime) {
        let size = entry_bytes(&e);
        let q = self.unchecked.entry(from).or_default();
        if q.1 + size > UNCHECKED_BYTES {
            self.unchecked_shed += 1;
            return;
        }
        q.1 += size;
        q.0.push_back((e, at));
    }

    /// Check waiting unverified entries, each sender's in arrival order, while its check budget allows.
    fn check_unchecked(&mut self, at: HostTime) {
        let senders: Vec<PeerId> = self.unchecked.iter().filter(|(_, q)| !q.0.is_empty()).map(|(s, _)| *s).collect();
        for from in senders {
            while let Some(author) = self.unchecked.get(&from).and_then(|q| q.0.front()).map(|(e, _)| e.entry.author) {
                if !self.may_verify(from, author, at) {
                    break;
                }
                let Some((e, arrived)) = self.unchecked.get_mut(&from).and_then(|q| {
                    let x = q.0.pop_front();
                    if let Some((e, _)) = &x {
                        q.1 = q.1.saturating_sub(entry_bytes(e));
                    }
                    x
                }) else {
                    break;
                };
                let relay = e.clone();
                if let Ok(true) = self.hold_with(e, from, arrived, true)
                    && from == author
                {
                    self.relay_entry(relay, from);
                }
            }
        }
        self.unchecked.retain(|_, q| !q.0.is_empty());
    }

    /// Whether `peer`'s unverified queue has room for an answer: below half its bound (a range ask goes to a target only
    /// then, so the answer isn't shed again; @fable-reviewer's condition on item 3).
    fn unchecked_room(&self, peer: &PeerId) -> bool {
        self.unchecked.get(peer).is_none_or(|q| q.1 * 2 < UNCHECKED_BYTES)
    }

    /// Queue a checked entry over its author's budget, with its arrival time `at`. Never refused or dropped as an action
    /// (v0.1.3 P2-2, hard condition 1a): it waits in memory, then on disk, up to its author's honest allowance
    /// ([`Node::defer_allowance`]); past that, or past the session's disk cap, the newest end of the queue is shed, and
    /// its chain keeps the lowest shed seq as a hole that the range refetch asks for again once there is room (the
    /// coordinator's ruling (c), with @fable-reviewer's conditions).
    fn defer(&mut self, e: SignedEntry, from: PeerId, at: HostTime) -> Result<bool, Fault> {
        let id = e.id();
        let author = e.entry.author;
        let key = ChainKey::of(&e);
        let k = (e.entry.chain, e.entry.seq, id);
        if self.shed_from.get(&key).is_some_and(|s| e.entry.seq >= *s) {
            // Its place is kept as a hole, asked for again once the queue has room.
            self.shed_entries += 1;
            return Ok(false);
        }
        if self.deferred.get(&author).is_some_and(|q| q.entries.contains_key(&k)) {
            return Ok(false);
        }
        let allowance = self.defer_allowance(author, e.entry.stamp);
        let len = self.deferred.get(&author).map_or(0, |q| q.entries.len());
        if len >= allowance {
            let later =
                self.deferred.get(&author).and_then(|q| q.entries.last_key_value()).is_some_and(|(l, _)| *l > k);
            if !later || !self.shed_last(author) {
                self.shed(key, e.entry.seq);
                return Ok(false);
            }
        }
        let size = entry_bytes(&e);
        let in_mem = self.deferred.get(&author).map_or(0, |q| q.bytes) + size <= self.cfg.defer_bytes;
        let waiting = if in_mem {
            Waiting::Mem(Box::new(e))
        } else {
            let mut slot = self.defer_store.as_mut().and_then(|st| st.put(&e));
            // The session's disk cap: the author furthest over its allowance sheds first (condition 3), its newest
            // entries, until the write fits (a segment's file goes with its last record) or it has nothing left.
            while slot.is_none() && self.defer_store.as_ref().is_some_and(|st| !st.broken()) {
                let Some(worst) = self.furthest_over(e.entry.stamp).filter(|w| *w != author) else { break };
                if !self.shed_last(worst) {
                    break;
                }
                slot = self.defer_store.as_mut().and_then(|st| st.put(&e));
            }
            match slot {
                Some(slot) => Waiting::Disk { slot, stamp: e.entry.stamp },
                None => {
                    self.shed(key, e.entry.seq);
                    return Ok(false);
                }
            }
        };
        let q = self.deferred.entry(author).or_default();
        if let Waiting::Mem(_) = waiting {
            q.bytes += size;
        }
        q.entries.insert(k, (waiting, from, at));
        Ok(false)
    }

    /// An author's honest allowance of waiting entries (condition 4, in stamps): what it can have made since its newest
    /// entry admitted here (or its admission), at the per-frame rate, plus a burst, up to the later of this member's
    /// present and `stamp`. Not capped by the history kept: an honest member back from minutes dark brings minutes of
    /// entries.
    fn defer_allowance(&self, author: MemberKey, stamp: Frame) -> usize {
        let b = self.cfg.rate_budget(self.rate_hz);
        let from = self.held_high.get(&author).copied().or_else(|| self.admitted_at.get(&author).copied());
        let to = self.present.map_or(stamp, |p| p.max(stamp));
        let frames = from.map_or(to.0, |f| to.0.saturating_sub(f.0));
        let per_frame = b.per_s / f64::from(self.rate_hz.max(1));
        (b.burst as f64 + per_frame * frames as f64).min((usize::MAX / 2) as f64) as usize
    }

    /// The author furthest over its allowance: one that has already gone past it (it holds a shed hole) before one that
    /// hasn't, then by waiting entries over allowance. By the ratio alone an honest author's growing backlog could rank
    /// above a flooder whose queue the cap already trimmed, and shed first [V: the disk-cap row, at entry 281 of 300].
    fn furthest_over(&self, stamp: Frame) -> Option<MemberKey> {
        self.deferred
            .iter()
            .filter(|(_, q)| !q.entries.is_empty())
            .map(|(a, q)| {
                let over = self.shed_from.keys().any(|k| k.author == *a);
                (*a, over, q.entries.len() as f64 / self.defer_allowance(*a, stamp).max(1) as f64)
            })
            .max_by(|x, y| x.1.cmp(&y.1).then(x.2.total_cmp(&y.2)))
            .map(|(a, _, _)| a)
    }

    /// Shed the newest waiting entry of `author` (its chain-order last), keeping its place as a hole; false if none
    /// waits.
    fn shed_last(&mut self, author: MemberKey) -> bool {
        let Some((chain, seq)) =
            self.deferred.get(&author).and_then(|q| q.entries.last_key_value()).map(|(k, _)| (k.0, k.1))
        else {
            return false;
        };
        self.shed(ChainKey { author, chain }, seq);
        true
    }

    /// Shed `seq` on chain `key` and everything of that chain waiting above it, keeping the lowest shed seq as the
    /// chain's hole, so one seq per chain is enough.
    fn shed(&mut self, key: ChainKey, seq: u64) {
        let s = self.shed_from.entry(key).or_insert(seq);
        *s = (*s).min(seq);
        self.shed_entries += 1;
        let Some(q) = self.deferred.get_mut(&key.author) else { return };
        let lo = (key.chain, seq, EntryRef(Hash([0; 32])));
        let above: Vec<_> = q.entries.range(lo..).take_while(|(k, _)| k.0 == key.chain).map(|(k, _)| *k).collect();
        for k in above {
            let Some((w, _, _)) = q.entries.remove(&k) else { continue };
            match w {
                Waiting::Mem(e) => q.bytes = q.bytes.saturating_sub(entry_bytes(&e)),
                Waiting::Disk { slot, .. } => {
                    if let Some(st) = self.defer_store.as_mut() {
                        st.forget(slot);
                    }
                }
            }
            if k.1 != seq {
                self.shed_entries += 1;
            }
        }
    }

    /// Admit waiting entries, each author's in chain order, while its budget allows; relay each one admitted that its
    /// author sent.
    fn admit_deferred(&mut self, at: HostTime) {
        let authors: Vec<MemberKey> =
            self.deferred.iter().filter(|(_, q)| !q.entries.is_empty()).map(|(a, _)| *a).collect();
        for a in authors {
            loop {
                let Some((k, (w, from, arrived))) =
                    self.deferred.get(&a).and_then(|q| q.entries.iter().next().map(|(k, v)| (*k, v.clone())))
                else {
                    break;
                };
                let held = self.by_ref.contains_key(&k.2);
                if !held && !self.within_budget(a, false, w.stamp(), at) {
                    break;
                }
                if let Some(q) = self.deferred.get_mut(&a) {
                    q.entries.remove(&k);
                    if let Waiting::Mem(e) = &w {
                        q.bytes = q.bytes.saturating_sub(entry_bytes(e));
                    }
                }
                let e = match w {
                    Waiting::Mem(e) => Some(*e),
                    Waiting::Disk { slot, .. } if held => {
                        if let Some(st) = self.defer_store.as_mut() {
                            st.forget(slot);
                        }
                        None
                    }
                    Waiting::Disk { slot, .. } => self.defer_store.as_mut().and_then(|st| st.take(slot)),
                };
                if held {
                    continue;
                }
                let Some(e) = e else {
                    // A read failed: its place becomes a hole, asked for again.
                    self.shed(ChainKey { author: a, chain: k.0 }, k.1);
                    continue;
                };
                // Inserted as of its arrival, not now: this member's own deferral is no lateness of the author's
                // (coordinator; a slow member pays its own excess).
                if let Ok(true) = self.insert_checked(e.clone(), from, arrived)
                    && from == a
                {
                    self.relay_entry(e, from);
                }
            }
        }
        self.deferred.retain(|_, q| !q.entries.is_empty());
    }

    /// Whether an entry at `seq` on chain `key` extends the linked head while entries beyond it are already held: it
    /// fills a hole. Exempting only these from the pending cap keeps an author's held entries within about twice the
    /// cap (a hole can be filled only once), while a cap full of entries behind a hole can always drain.
    /// The rate budget a chain's signed entries must fit (agreement.md 3, "Implausible chains"): per frame of stamps,
    /// and the burst. It errs loose (@fable-reviewer's trap 7): twice the burst, against `submit`'s once, so a pair an
    /// honest member signed at another rate still fits.
    fn plausible_budget(&self) -> (f64, u64) {
        let b = self.cfg.rate_budget(self.rate_hz);
        (b.per_s.max(1.0) / self.rate_hz.max(1) as f64, 2 * b.burst as u64)
    }

    /// Whether `gap` entries fit the budget over `span` frames of stamps.
    fn fits_budget(&self, gap: u64, span: u64) -> bool {
        let (per_frame, burst) = self.plausible_budget();
        gap as f64 <= per_frame * span as f64 + burst as f64
    }

    /// The fault rule (@fable-reviewer's trap 5): a newly checked entry at `seq`, stamped `stamp`, against the nearest
    /// held entries of its chain below and above it, and against the chain's anchor (`rate_anchor`). The anchor
    /// catches a chain with no hole that runs faster than the budget: each neighbour pair fits, but the span since the
    /// anchor doesn't, so a flood this member meters into a growing backlog can't hold its cuts back. A pair whose seq
    /// gap exceeds the budget for its stamp gap (a stamp gap below 0 counts as 0) is implausible: counted, and that
    /// author's waits end at once, for `halving_keep_s`.
    fn check_plausible(&mut self, key: &ChainKey, seq: u64, stamp: Frame) {
        let Some(m) = self.by_seq.get(key) else { return };
        let stamp_of = |id: &EntryRef| self.log.get(key, id).map(|e| e.entry.stamp);
        let below = m.range(..seq).next_back().and_then(|(s, id)| Some((*s, stamp_of(id)?)));
        let above = m.range(seq.saturating_add(1)..).next().and_then(|(s, id)| Some((*s, stamp_of(id)?)));
        let anchor = self.rate_anchor.get(key).copied().filter(|(s, _)| *s < seq);
        let mut bad = false;
        if let Some((s0, f0)) = anchor.filter(|a| Some(*a) != below) {
            bad |= !self.fits_budget(seq - s0, stamp.0.saturating_sub(f0.0));
        }
        if let Some((s0, f0)) = below {
            bad |= !self.fits_budget(seq - s0, stamp.0.saturating_sub(f0.0));
        }
        if let Some((s1, f1)) = above {
            bad |= !self.fits_budget(s1 - seq, f1.0.saturating_sub(stamp.0));
        }
        if bad {
            *self.implausible.entry(key.author).or_default() += 1;
            self.implausible_at.insert(key.author, self.now.0);
        }
        if stamp.0 >= self.rate_since {
            let a = self.rate_anchor.entry(*key).or_insert((seq, stamp));
            if seq < a.0 {
                *a = (seq, stamp);
            }
        }
    }

    /// How far ahead a claim may count: this member's present (or its final frame) plus the lag cap.
    fn claim_horizon(&self) -> u64 {
        self.present.unwrap_or(self.final_frame()).0.saturating_add(self.frames(self.cfg.cut_lag_cap_s))
    }

    /// Whether `author` is flagged implausible now: its latest implausible pair is at most `halving_keep_s` old.
    pub fn implausible_now(&self, author: &MemberKey) -> bool {
        let keep = (self.cfg.halving_keep_s.max(0.0) * 1e9) as i64;
        self.implausible_at.get(author).is_some_and(|at| self.now.0.saturating_sub(*at) <= keep)
    }

    /// How often `author`'s hold bucket emptied (see `backlog_cap`), while its bucket is kept: a non-member's goes once
    /// it has refilled and its lockout has run out, and the running total (`stats().cap_empties`) keeps it.
    pub fn cap_empties(&self, author: &MemberKey) -> u64 {
        self.hold_bucket.get(author).map_or(0, |b| b.empties)
    }

    /// The hold bucket's level for `author` (seconds) and whether it is empty, waiting to refill to full.
    #[cfg(test)]
    pub(crate) fn hold_bucket_for_test(&self, author: &MemberKey) -> (f64, bool) {
        self.hold_bucket.get(author).map_or((self.cfg.cap_hold_s, false), |b| (b.level as f64 / 1e9, b.empty))
    }

    /// Whether a chain of `author` made this member's last cap.
    #[cfg(test)]
    pub(crate) fn cap_held_by_for_test(&self, author: &MemberKey) -> bool {
        self.cap_last_authors.contains(author)
    }

    /// The lowest level any hold bucket reached (s), or `None` if none ever drained.
    #[cfg(test)]
    pub(crate) fn hold_low_for_test(&self) -> Option<f64> {
        (self.hold_low < i64::MAX).then(|| self.hold_low as f64 / 1e9)
    }

    /// Time the hold buckets drained while this member led no view (s).
    #[cfg(test)]
    pub(crate) fn hold_drained_unled_for_test(&self) -> f64 {
        self.hold_drained_unled as f64 / 1e9
    }

    /// Implausible pairs found in `author`'s chains (see `implausible`).
    pub fn implausible(&self, author: &MemberKey) -> u64 {
        self.implausible.get(author).copied().unwrap_or(0)
    }

    /// The halving memory's count for `author` (see `wait_halvings`).
    pub fn wait_halvings(&self, author: &MemberKey) -> u32 {
        self.wait_halvings.get(author).map_or(0, |c| c.len() as u32)
    }

    /// The halving memory, less what has lapsed.
    fn expire_halvings(&mut self) {
        let keep = (self.cfg.halving_keep_s.max(0.0) * 1e9) as i64;
        let now = self.now.0;
        for c in self.wait_halvings.values_mut() {
            c.retain(|_, at| now.saturating_sub(*at) <= keep);
        }
        self.wait_halvings.retain(|_, c| !c.is_empty());
        self.implausible_at.retain(|_, at| now.saturating_sub(*at) <= keep);
    }

    /// The seq this member's chain `key` links through, from the final cut's head on.
    pub(crate) fn linked_seq(&self, key: &ChainKey) -> u64 {
        if let Some((seq, _)) = self.pred_head.get(key) {
            return *seq;
        }
        let i = self.final_heads.heads.binary_search_by(|h| h.chain.cmp(&key.chain)).ok();
        i.map(|i| self.final_heads.heads[i]).filter(|h| h.author == key.author).map_or(0, |h| h.seq)
    }

    // ---- dissemination without a relay (scale fix 5.1) ----

    /// An entry this member just held first-hand from its author: forward it to the members it relays that author
    /// for ((B)), or to everyone with the old relay on.
    fn relay_entry(&mut self, e: SignedEntry, from: MemberKey) {
        if self.cfg.relay {
            self.send_all(Lane::Action, &Wire::Entries(vec![e]), &[from]);
            return;
        }
        let Some(subs) = self.relay_subs.get(&from).filter(|s| !s.is_empty()) else { return };
        let b = Bytes::from(codec::encode(&Wire::Entries(vec![e])));
        for c in subs.iter().filter(|c| **c != from) {
            self.out.push(Outgoing { to: *c, lane: Lane::Action, bytes: b.clone() });
        }
    }

    /// How long nothing has come directly from `m`, ns: since this member started if never.
    fn silent_ns(&self, m: &MemberKey) -> i64 {
        let since = self.heard.get(m).map(|t| t.0).or(self.started).unwrap_or(self.now.0);
        self.now.0.saturating_sub(since)
    }

    /// Whether `m`'s link to this member is silent past `outage_silence_s` (0.3 s by default).
    fn link_silent(&self, m: &MemberKey) -> bool {
        self.silent_ns(m) > outage_silence_ns(self.cfg.outage_silence_s)
    }

    /// (A'): whether `author`'s link to this member is silent or lossy, so a hole in its chain is a loss.
    fn degraded(&self, author: &MemberKey) -> bool {
        self.link_silent(author) || self.lossy_until.get(author).is_some_and(|t| *t > self.now.0)
    }

    /// The wait before a gap is asked for: short when the author's link is degraded, or when only a vote claims the
    /// gap (`vote_only`: nothing beyond it has come from anyone, so the author's own stream isn't reaching this member).
    fn gap_wait_ns(&self, author: MemberKey, vote_only: bool) -> i64 {
        if vote_only || self.degraded(&author) { GAP_WAIT_DEGRADED_NS } else { GAP_WAIT_NS }
    }

    /// A peer's link quality, lower is better: the least of its recent ack delays (how long its votes take to name
    /// this member's entries), unknown last.
    fn link_rank(&self, m: &MemberKey) -> i64 {
        self.ack_delay.get(m).and_then(|d| d.iter().min().copied()).unwrap_or(i64::MAX / 2)
    }

    /// The other members but `author`, those whose latest votes hold `author`'s `chain` up to `seq` first, best
    /// linked first within each group.
    fn holders_by_link(&self, author: MemberKey, chain: ChainId, seq: u64) -> Vec<MemberKey> {
        let mut v: Vec<(bool, i64, MemberKey)> = self
            .cfg
            .members
            .iter()
            .filter(|m| **m != self.me && **m != author)
            .map(|m| {
                let holds = self.vote_heads.get(&(*m, author)).is_some_and(|(c, s)| *c == chain && *s >= seq);
                (!holds, self.link_rank(m), *m)
            })
            .collect();
        v.sort();
        v.into_iter().map(|x| x.2).collect()
    }

    /// Who a range ask for `key` from `next` goes to on try `tries` ((A')): the author alone while its link is
    /// healthy and something beyond the gap came; else (and on a retry) the author and `ASK_PEERS` holders, the next
    /// ones on each retry.
    fn ask_targets(&self, key: ChainKey, next: u64, tries: u32, vote_only: bool) -> Vec<MemberKey> {
        // A hole only votes claim asks peers too only while the author is also quiet here: a reachable author's own
        // answer comes from its own-chain serving bucket, while peers serve a requester at one author's rate across
        // every chain it asks them for (@design-reviewer), which after a blackout of everyone drained backlogs too
        // slowly for the leader's cap wait.
        let quiet = self.silent_ns(&key.author) > RELAY_QUIET_NS;
        let mut to = vec![key.author];
        if tries > 0 || (vote_only && quiet) || self.degraded(&key.author) {
            let peers = self.holders_by_link(key.author, key.chain, next);
            if !peers.is_empty() {
                let k = peers.len();
                let start = (tries as usize).saturating_mul(ASK_PEERS) % k;
                to.extend((0..ASK_PEERS.min(k)).map(|i| peers[(start + i) % k]));
            }
        }
        to
    }

    /// A verified vote or timeout of `voter` names `seq` on `key` as held: whose votes show an author's newest head.
    fn note_vote_head(&mut self, voter: MemberKey, key: ChainKey, seq: u64) {
        if voter == self.me || voter == key.author {
            return;
        }
        let e = self.vote_heads.entry((voter, key.author)).or_insert((key.chain, 0));
        if e.0 != key.chain || seq > e.1 {
            *e = (key.chain, seq);
        }
    }

    /// The newest head of `author`'s that another member's votes show, if beyond what this member has linked:
    /// (chain, seq).
    fn claimed_ahead(&self, author: MemberKey) -> Option<(ChainId, u64)> {
        self.vote_heads
            .iter()
            .filter(|((v, a), _)| *a == author && *v != self.me)
            .map(|(_, h)| *h)
            .filter(|(c, s)| *s > self.linked_seq(&ChainKey { author, chain: *c }))
            .max_by_key(|(_, s)| *s)
    }

    /// (B), the forwarder's side: `from` asks this member to forward `author`'s messages to it, or to stop.
    fn serve_relay(&mut self, from: MemberKey, author: MemberKey, on: bool) {
        if !on {
            if let Some(s) = self.relay_subs.get_mut(&author) {
                s.remove(&from);
            }
            self.relay_subs.retain(|_, s| !s.is_empty());
            return;
        }
        if self.relay_subs.get(&author).is_some_and(|s| s.contains(&from)) {
            return;
        }
        let total: usize = self.relay_subs.values().map(|s| s.len()).sum();
        let ok = author != from
            && author != self.me
            && self.cfg.members.contains(&author)
            && !self.link_silent(&author)
            && total < RELAY_SERVE_MAX;
        if ok {
            self.relay_subs.entry(author).or_default().insert(from);
        } else {
            let b = Bytes::from(codec::encode(&Wire::RelayRefused { author }));
            self.out.push(Outgoing { to: from, lane: Lane::Protocol, bytes: b });
        }
    }

    fn send_relay_for(&mut self, to: MemberKey, author: MemberKey, on: bool) {
        let b = Bytes::from(codec::encode(&Wire::RelayFor { author, on }));
        self.out.push(Outgoing { to, lane: Lane::Protocol, bytes: b });
    }

    /// (B), each tick: keep this member's relays, as forwarder and as requester.
    fn manage_relays(&mut self) {
        let now = self.now.0;
        self.started.get_or_insert(now);
        if self.cfg.relay {
            return;
        }
        let members = self.cfg.members.clone();
        self.relay_avoid.retain(|_, t| *t > now);
        // Forwarder: stop for an author this member no longer hears itself, or one that left, and say so.
        let stale: Vec<MemberKey> =
            self.relay_subs.keys().filter(|a| !members.contains(a) || self.link_silent(a)).copied().collect();
        for a in stale {
            for c in self.relay_subs.remove(&a).unwrap_or_default() {
                if members.contains(&c) {
                    let b = Bytes::from(codec::encode(&Wire::RelayRefused { author: a }));
                    self.out.push(Outgoing { to: c, lane: Lane::Protocol, bytes: b });
                }
            }
        }
        for s in self.relay_subs.values_mut() {
            s.retain(|c| members.contains(c));
        }
        self.relay_subs.retain(|_, s| !s.is_empty());
        // Requester.
        self.relay_asks.retain(|a, r| members.contains(a) && members.contains(&r.peer));
        let lag_ns = (self.cut_lag_frames() as i64).saturating_mul(1_000_000_000) / i64::from(self.rate_hz.max(1));
        let me = self.me;
        for a in members.iter().copied().filter(|a| *a != me) {
            let silent = self.link_silent(&a);
            // Only an author that is quiet here, or already relayed, is looked at further: the claims scan is over
            // every voter's heads, so doing it for every author each tick cost O(n³) (measured at n = 32).
            if !self.relay_asks.contains_key(&a) && self.silent_ns(&a) <= RELAY_QUIET_NS {
                continue;
            }
            let ahead = self.claimed_ahead(a);
            let lossy = self.lossy_until.get(&a).is_some_and(|t| *t > now);
            if let Some(mut r) = self.relay_asks.remove(&a) {
                // Off only once the direct link has delivered cleanly for a while.
                if silent || lossy {
                    r.clean_since = None;
                } else if now.saturating_sub(*r.clean_since.get_or_insert(now)) >= RELAY_OFF_CLEAN_NS {
                    self.send_relay_for(r.peer, a, false);
                    continue;
                }
                // Trailing: a head others' votes claim, not linked within about one cut lag while the direct link is
                // silent, means the relay is slow: leave it for the next best.
                let reached =
                    r.waiting.is_some_and(|(c, s, _)| self.linked_seq(&ChainKey { author: a, chain: c }) >= s);
                if reached || !silent {
                    r.waiting = None;
                }
                if let Some((_, _, since)) = r.waiting
                    && now.saturating_sub(r.began) > RELAY_GRACE_NS
                    && now.saturating_sub(since) > lag_ns.max(RELAY_TRAIL_MIN_NS)
                {
                    self.relay_avoid.insert((a, r.peer), now.saturating_add(RELAY_AVOID_NS));
                    self.send_relay_for(r.peer, a, false);
                    continue;
                }
                if r.waiting.is_none() && silent {
                    r.waiting = ahead.map(|(c, s)| (c, s, now));
                }
                if now.saturating_sub(r.sent) >= RELAY_RESEND_NS {
                    r.sent = now;
                    self.send_relay_for(r.peer, a, true);
                }
                self.relay_asks.insert(a, r);
                continue;
            }
            // A new relay: the author is quiet here while its chain moves in others' votes. Quiet is a shorter silence
            // than the outage mark's, since others' votes show it is sending (`RELAY_QUIET_NS`).
            let Some((chain, seq)) = ahead else { continue };
            let quiet = silent || self.silent_ns(&a) > RELAY_QUIET_NS;
            if !quiet || self.relay_asks.len() >= members.len().saturating_sub(1) {
                continue;
            }
            let peer = self
                .holders_by_link(a, chain, seq)
                .into_iter()
                .find(|p| !self.relay_avoid.contains_key(&(a, *p)) && !self.link_silent(p));
            let Some(peer) = peer else { continue };
            self.relay_asks.insert(a, RelayAsk { peer, began: now, sent: now, clean_since: None, waiting: None });
            self.send_relay_for(peer, a, true);
        }
    }

    /// The range refetch (coordinator): for each chain with a hole (a seq beyond its linked head seen,
    /// the next one neither held nor waiting), ask for just the gap, the author first and everyone on a retry, with
    /// the retry doubling. The answer is charged to the author's budget like any entry (it waits if over), so a
    /// refusal, an unchecked drop and a network loss all heal the same way, a gap per round trip.
    fn ask_ranges(&mut self) {
        let now = self.now.0;
        let mut asks: Vec<(ChainKey, u64, u32, u32, bool)> = Vec::new();
        let mut give_up: Vec<ChainKey> = Vec::new();
        let mut new_gaps: Vec<(ChainKey, u64)> = Vec::new();
        let announced = self
            .announced
            .iter()
            .flat_map(|(a, (_, cs, _))| cs.iter().map(|c| ChainKey { author: *a, chain: c.chain }));
        let keys: std::collections::BTreeSet<ChainKey> =
            self.seen_high.keys().chain(self.vote_high.keys()).copied().chain(announced).collect();
        for key in &keys {
            if key.author == self.me {
                continue;
            }
            let checked = self.seen_high.get(key).copied().unwrap_or(0);
            let high = self.range_high(key);
            let next = self.linked_seq(key) + 1;
            if high < next {
                continue;
            }
            // Only votes claim the gap: no entry checked beyond it, and its author didn't announce it (P2-3). A gap the
            // author signed for is asked for until it fills.
            let vote_only = checked < next && self.announced_seq(key) < next;
            let held = self.by_seq.get(key);
            let waiting = self.deferred.get(&key.author);
            let lo = (key.chain, next, EntryRef(Hash([0; 32])));
            let first_waiting =
                waiting.and_then(|q| q.entries.range(lo..).next().filter(|(k, _)| k.0 == key.chain).map(|(k, _)| k.1));
            let first_held = held.and_then(|m| m.range(next..).next().map(|(s, _)| *s));
            let mut end = [first_waiting, first_held].into_iter().flatten().min().unwrap_or(high.saturating_add(1));
            // A shed hole (v0.1.3 P2-2) is the chain's head for this ask: the holes below it are asked as ever, and the
            // shed part only once its author's queue has room, at most that much (never on the timer alone, which
            // would fetch bytes there is no room for and shed them again; @fable-reviewer's conditions).
            let mut room = MAX_FETCH as u64;
            if let Some(&shed) = self.shed_from.get(key) {
                if next < shed {
                    end = end.min(shed);
                } else {
                    let waiting_n = waiting.map_or(0, |q| q.entries.len());
                    let allowance = self.defer_allowance(key.author, Frame(0));
                    if waiting_n * 2 >= allowance {
                        continue;
                    }
                    room = (allowance - waiting_n) as u64;
                    self.shed_from.remove(key);
                }
            }
            if end == next {
                continue;
            }
            let count = (end - next).min(MAX_FETCH as u64).min(room.max(1)) as u32;
            let tries = match self.range_asked.get(key) {
                Some(&(f, at, t)) if f == next => {
                    if now.saturating_sub(at) < self.cfg.fetch_retry_ns << t.min(4) {
                        continue;
                    }
                    // Only a vote claims the gap (no checked entry beyond it), and nobody answered: forget the claim.
                    if t + 1 >= RANGE_GIVE_UP && vote_only {
                        give_up.push(*key);
                        continue;
                    }
                    t + 1
                }
                _ => match self.gap_since.get(key) {
                    Some(&(f, since))
                        if f == next && now.saturating_sub(since) >= self.gap_wait_ns(key.author, vote_only) =>
                    {
                        0
                    }
                    Some(&(f, _)) if f == next => continue,
                    _ => {
                        new_gaps.push((*key, next));
                        continue;
                    }
                },
            };
            asks.push((*key, next, count, tries, vote_only));
        }
        for key in give_up {
            if let Some((seq, voter)) = self.vote_high.remove(&key) {
                let s = self.vote_ignored.entry((key, voter)).or_default();
                *s = (*s).max(seq);
            }
            self.range_asked.remove(&key);
        }
        for (key, next) in new_gaps {
            self.gap_since.insert(key, (next, now));
        }
        for (key, next, count, tries, vote_only) in asks {
            // A gap that needed asking for: this author's link to this member drops entries ((A'), scale fix 5.1).
            self.lossy_until.insert(key.author, now.saturating_add(LOSSY_NS));
            self.gap_since.remove(&key);
            self.range_asked.insert(key, (next, now, tries));
            // The lowest hole, then every other hole above it in the same round (v0.1.3 P2-3): under loss a chain's
            // holes are many and small, and asking only the lowest filled one per round trip, slower than an author
            // makes entries [V: 35-60 entries/s against 250/s after a dark window at 20 % loss].
            let mut ranges = vec![(next, count)];
            let budget = (MAX_FETCH as u64).saturating_sub(u64::from(count));
            ranges.extend(self.holes_above(&key, next + u64::from(count), budget));
            // (A'), scale fix 5.1: the author alone first, unless its link to this member is silent or lossy; then
            // the author and the best-linked peers whose votes hold the gap, a few more on each retry. Never everyone:
            // a congested downlink would get n - 1 answers.
            let mut targets = self.ask_targets(key, next, tries, vote_only);
            targets.retain(|t| self.unchecked_room(t));
            for (from_seq, count) in ranges {
                let w = Wire::FetchRange { author: key.author, chain: key.chain, from_seq, count };
                let b = Bytes::from(codec::encode(&w));
                for to in &targets {
                    self.out.push(Outgoing { to: *to, lane: Lane::Protocol, bytes: b.clone() });
                }
            }
        }
        let done: Vec<ChainKey> =
            self.range_asked.keys().filter(|k| self.range_high(k) <= self.linked_seq(k)).copied().collect();
        for k in done {
            self.range_asked.remove(&k);
        }
        let closed: Vec<ChainKey> =
            self.gap_since.iter().filter(|(k, (f, _))| self.linked_seq(k) + 1 != *f).map(|(k, _)| *k).collect();
        for k in closed {
            self.gap_since.remove(&k);
        }
        let linked: Vec<(ChainKey, u64)> = self.vote_high.keys().map(|k| (*k, self.linked_seq(k))).collect();
        for (k, l) in linked {
            if self.vote_high.get(&k).is_some_and(|(s, _)| *s <= l) {
                self.vote_high.remove(&k);
            }
        }
    }

    /// The holes of `key`'s chain from seq `from` up to its highest known seq (`range_high`): each run of seqs neither
    /// held nor waiting in the author's queue, as (first seq, count), lowest first, at most [`MAX_HOLES`] of them and
    /// `budget` entries in all.
    fn holes_above(&self, key: &ChainKey, from: u64, budget: u64) -> Vec<(u64, u32)> {
        let high = self.range_high(key);
        if from > high || budget == 0 {
            return Vec::new();
        }
        let mut have: std::collections::BTreeSet<u64> =
            self.by_seq.get(key).map(|m| m.range(from..=high).map(|(s, _)| *s).collect()).unwrap_or_default();
        if let Some(q) = self.deferred.get(&key.author) {
            let lo = (key.chain, from, EntryRef(Hash([0; 32])));
            have.extend(q.entries.range(lo..).take_while(|(k, _)| k.0 == key.chain && k.1 <= high).map(|(k, _)| k.1));
        }
        let mut out = Vec::new();
        let mut left = budget;
        let mut s = from;
        while s <= high && left > 0 && out.len() < MAX_HOLES {
            match have.range(s..).next() {
                Some(&h) if h == s => match s.checked_add(1) {
                    Some(t) => s = t,
                    None => break,
                },
                next => {
                    // Saturating: `high` may be an announced seq, signed as high as an author likes (@fable-reviewer's
                    // M1 on 0abe2c891).
                    let end = next.copied().unwrap_or(high.saturating_add(1));
                    if end == s {
                        break;
                    }
                    let n = (end - s).min(left).min(MAX_FETCH as u64);
                    out.push((s, n as u32));
                    left -= n;
                    s = end;
                }
            }
        }
        out
    }

    /// The highest seq known on a chain: checked, or claimed by a vote not yet given up.
    fn range_high(&self, key: &ChainKey) -> u64 {
        let checked = self.seen_high.get(key).copied().unwrap_or(0);
        let high = self.vote_high.get(key).map_or(checked, |(s, _)| checked.max(*s));
        high.max(self.announced_seq(key))
    }

    /// Build the lateness reports this member's votes and timeouts carry, when a sample or a final cut came since the
    /// last build: per other member's chain with CHAIN_LATENESS_MIN samples that isn't silent (a chain is silent when
    /// its highest final stamp lies more than LATENESS_SILENT_S below the final frame; scale fix 5.3), the 95th
    /// percentile sample's lateness and seq. The percentile sample's own seq, not the window's highest
    /// (@design-reviewer's M1 on 0238ca46): the author corrects a report by the lead that very entry was stamped with,
    /// so a rising lead never reads as a longer delay.
    fn report_lateness(&mut self) {
        if !self.lateness_dirty {
            return;
        }
        self.lateness_dirty = false;
        let members = &self.cfg.members;
        self.chain_lateness.retain(|k, _| members.contains(&k.author));
        self.author_late.retain(|k, _| members.contains(k));
        let silent_frames = (LATENESS_SILENT_S * self.rate_hz.max(1) as f64).ceil() as u64;
        let ff = self.final_frame().0;
        let final_high = &self.final_high;
        let silent = |k: &ChainKey| final_high.get(k).is_some_and(|f| ff.saturating_sub(f.0) > silent_frames);
        let mut out: Vec<crate::core::Lateness> = self
            .chain_lateness
            .iter()
            .filter(|(k, w)| k.author != self.me && w.len() >= CHAIN_LATENESS_MIN && !silent(k))
            .map(|(k, w)| {
                let mut v: Vec<(i64, u64)> = w.iter().copied().collect();
                v.sort_unstable();
                let (frames, seq) = v[(v.len() * 95 / 100).min(v.len() - 1)];
                crate::core::Lateness { author: k.author, chain: k.chain, frames, seq }
            })
            .collect();
        out.sort_unstable_by_key(|l| (l.author, l.chain.0));
        out.truncate(crate::codec::MAX_HEADS);
        self.core.set_lateness(out);
    }

    /// A verified vote's or timeout's lateness reports: keep the voter's latest on this member's own chain.
    fn take_lateness(
        &mut self,
        voter: MemberKey,
        view: u64,
        mine: Option<ChainKey>,
        lateness: &[crate::core::Lateness],
    ) {
        let Some(mine) = mine else { return };
        if voter == self.me || !self.cfg.members.contains(&voter) {
            return;
        }
        // Only the current epoch's messages reach here (older ones go to the old core), and its views restart at 1:
        // compare (epoch, view), so a stale report from a high view of the old epoch can't win (@engine-architect).
        let view = (self.core.epoch(), view);
        for l in lateness.iter().filter(|l| l.author == mine.author && l.chain == mine.chain) {
            let r = self.reported.entry(voter).or_insert((view, mine, l.frames, l.seq));
            // Messages can arrive out of order: keep the report of the latest (epoch, view). Not the highest seq, since the
            // percentile sample's seq can fall from one report to the next.
            if r.1 != mine || view >= r.0 {
                *r = (view, mine, l.frames, l.seq);
            }
        }
    }

    /// Per author: how its entries counted toward the lateness samples.
    pub fn lateness_counts(&self) -> HashMap<MemberKey, LatenessCounts> {
        self.lateness_counts.iter().map(|(k, v)| (*k, *v)).collect()
    }

    /// A verified vote's heads name `seq` on `key`: remember the claim, within the bounds (see `vote_high`).
    fn claim_from_vote(&mut self, voter: MemberKey, key: ChainKey, seq: u64) {
        let checked = self.seen_high.get(&key).copied().unwrap_or(0);
        if seq <= checked {
            return;
        }
        match self.vote_ignored.get(&(key, voter)) {
            Some(&claimed) if checked < claimed => return,
            Some(_) => {
                self.vote_ignored.remove(&(key, voter));
            }
            None => {}
        }
        match self.vote_high.get_mut(&key) {
            Some(c) => {
                if seq > c.0 {
                    *c = (seq, voter);
                }
            }
            None => {
                let known = self.seen_high.contains_key(&key) || self.by_seq.contains_key(&key);
                // Given-up claims keep their slot, so fabricated chain ids can't cycle through it.
                let claimed: std::collections::BTreeSet<ChainKey> = self
                    .vote_high
                    .keys()
                    .chain(self.vote_ignored.keys().map(|(k, _)| k))
                    .filter(|k| k.author == key.author)
                    .copied()
                    .collect();
                let claimed = claimed.len();
                if known || claimed < MAX_VOTE_CHAINS {
                    self.vote_high.insert(key, (seq, voter));
                }
            }
        }
        // Each voter's claim, for corroboration: only on chains `vote_high` tracks, so at most n per such chain.
        if self.vote_high.contains_key(&key) {
            let c = self.vote_claims.entry(key).or_default().entry(voter).or_default();
            *c = (*c).max(seq);
        }
    }

    /// Whether this member will check one more entry `from` sends claiming `author`: twice the author's rate, with a
    /// burst of twice its pending cap plus its burst, so a flush the queue can take is checked whole, and a flood
    /// from one sender overflows the queue (a fault) before it is dropped unchecked.
    fn may_verify(&mut self, from: PeerId, author: MemberKey, at: HostTime) -> bool {
        if self.core.mutated(Mutation::RateLimitRemoved) {
            return true;
        }
        let b = self.cfg.rate_budget(self.rate_hz);
        // Its own size since v0.1.3 P2-2 (@fable-reviewer), not the old pending cap's: twice CHECK_BURST_S of the rate
        // plus twice the burst, the same as before at the defaults.
        let cap = 2 * ((b.per_s * CHECK_BURST_S) as u64 + b.burst as u64) * 1000;
        let rate = (2.0 * b.per_s * 1000.0).round() as u128;
        let (tokens, last) = self.verify_budget.get(&(from, author)).copied().unwrap_or((cap, at));
        let dt = at.0.saturating_sub(last.0).max(0) as u128;
        let tokens = (tokens as u128 + rate * dt / 1_000_000_000).min(cap as u128) as u64;
        let ok = tokens >= 1000;
        self.verify_budget.insert((from, author), (if ok { tokens - 1000 } else { tokens }, at.max(last)));
        ok
    }

    /// How many entries this member will serve `from` in one range answer, at most `want`, and takes them from its
    /// serving budget (one author's rate and burst per requester, whatever chains it asks for). An answer it can't
    /// give now is simply short; the requester asks again (@design-reviewer's Medium 2).
    fn may_serve(&mut self, from: PeerId, want: usize, at: HostTime) -> usize {
        let b = self.cfg.rate_budget(self.rate_hz);
        let cap = b.burst as u64 * 1000;
        let rate = (b.per_s * 1000.0).round() as u128;
        let (tokens, last) = self.serve_budget.get(&from).copied().unwrap_or((cap, at));
        let dt = at.0.saturating_sub(last.0).max(0) as u128;
        let tokens = (tokens as u128 + rate * dt / 1_000_000_000).min(cap as u128) as u64;
        let n = ((tokens / 1000) as usize).min(want);
        self.serve_budget.insert(from, (tokens - n as u64 * 1000, at.max(last)));
        n
    }

    /// Insert an entry that passed every check and the budget. `at` is when it arrived from the network, which the
    /// lateness sample and `arrived_at` record, even when it waited in its author's queue since.
    fn insert_checked(&mut self, e: SignedEntry, from: PeerId, at: HostTime) -> Result<bool, Fault> {
        let id = e.id();
        let author = e.entry.author;
        let key = ChainKey::of(&e);
        let prev = e.entry.prev;
        let e_seq = e.entry.seq;
        let solicited = self.wanted.contains_key(&id);
        #[cfg(test)]
        if solicited {
            self.by_id_inserted += 1;
        }
        let hinted_by = self.hinted.get(&id).map(|h| h.1);
        let hinted = hinted_by.is_some();
        let unchecked = AcceptAll;
        let skip_sig = self.core.mutated(Mutation::NoSignatureCheck);
        let inserted = {
            let verifier: &dyn Verifier = if skip_sig { &unchecked } else { self.verifier.as_ref() };
            self.log.insert(e, verifier)
        };
        match inserted {
            Ok(Inserted::Duplicate) => Ok(false),
            Ok(Inserted::New) => {
                if let Some(m) = self.check_cache.get_mut() {
                    m.absent.remove(&id);
                }
                // Lateness from unsolicited entries only: a fetched one arrives late by construction.
                // Nor from a claimed backlog (the outage rule): its entries arrive late by construction too.
                let stamp_of = self.log.get(&key, &id).map(|e| e.entry.stamp);
                let backlog = self.importing
                    || self.vote_high.get(&key).is_some_and(|(s, _)| *s >= e_seq)
                    || self.outage_mark.get(&author).zip(stamp_of).is_some_and(|(m, st)| st < *m);
                if let Some(p) = self.frame_of(at).filter(|_| author != self.me) {
                    let c = self.lateness_counts.entry(author).or_default();
                    if solicited || hinted {
                        c.fetched += 1;
                    } else if backlog {
                        c.backlog += 1;
                    } else {
                        c.sampled += 1;
                        let stamp = self.log.get(&key, &id).map_or(p, |e| e.entry.stamp);
                        // Signed for the reports (@engine-architect's Medium on 0238ca46): an entry stamped ahead by
                        // more than its delay arrives early, and a report clamped at 0 would hide a lead that is too
                        // large. The lag counts an early one as on time.
                        // Saturating: a member may stamp anything up to u64::MAX (the hostile-member test).
                        let late =
                            (i128::from(p.0) - i128::from(stamp.0)).clamp(i64::MIN.into(), i64::MAX.into()) as i64;
                        if self.lateness.len() == LATENESS_SAMPLES {
                            self.lateness.pop_front();
                        }
                        let late_u = late.max(0) as u64;
                        self.lateness.push_back(late_u);
                        match self.late_window.back_mut() {
                            Some(last) if last.0 == p => last.1 = last.1.max(late_u),
                            _ => self.late_window.push_back((p, late_u)),
                        }
                        let window = self.frames(LATENESS_WINDOW_S);
                        while self.late_window.front().is_some_and(|w| w.0.0.saturating_add(window) < p.0) {
                            self.late_window.pop_front();
                        }
                        let (samples, win) = self.author_late.entry(author).or_default();
                        if samples.len() == LATENESS_SAMPLES {
                            samples.pop_front();
                        }
                        samples.push_back(late_u);
                        match win.back_mut() {
                            Some(last) if last.0 == p => last.1 = last.1.max(late_u),
                            _ => win.push_back((p, late_u)),
                        }
                        while win.front().is_some_and(|w| w.0.0.saturating_add(window) < p.0) {
                            win.pop_front();
                        }
                        let w = self.chain_lateness.entry(key).or_default();
                        if w.len() == CHAIN_LATENESS_SAMPLES {
                            w.pop_front();
                        }
                        w.push_back((late, e_seq));
                        self.lateness_dirty = true;
                    }
                }
                // Once per entry, when it is first stored: the fault rule against its chain's neighbours.
                if key.author != self.me
                    && let Some(stamp) = self.log.get(&key, &id).map(|x| x.entry.stamp)
                {
                    self.check_plausible(&key, e_seq, stamp);
                }
                self.by_ref.insert(id, key);
                self.by_seq.entry(key).or_default().entry(e_seq).or_insert(id);
                self.note_merge(&key, &id);
                self.arrived.entry(id).or_insert(at);
                self.wanted.remove(&id);
                self.hinted.remove(&id);
                *self.pending_by_author.entry(author).or_default() += 1;
                // A fetched entry past a hole: fetch the one before it too, so the chain can link.
                if let Some(p) = prev.filter(|p| !self.by_ref.contains_key(p)) {
                    if solicited {
                        self.want([p]);
                    } else if let Some(voter) = hinted_by {
                        self.hint(voter, author, p);
                    }
                }
                if self.log.next_of(&key, prev).len() > 1 {
                    let seq = self.log.get(&key, &id).map(|e| e.entry.seq).unwrap_or(0);
                    self.events.push(AgreeEvent::Equivocation { author, chain: key.chain, seq });
                }
                self.repredict(key);
                // The allowance starts from the author's linked head, not the newest entry held: a flush arrives out of
                // order, and a high seq taken in first would otherwise shrink the allowance to a burst and shed an
                // honest backlog [V: 507 and 613 of a 9 s flush before this].
                if let Some(st) =
                    self.pred_head.get(&key).and_then(|(_, h)| self.log.get(&key, h)).map(|e| e.entry.stamp)
                {
                    let h = self.held_high.entry(author).or_insert(st);
                    *h = (*h).max(st);
                }
                Ok(true)
            }
            Err(r) => {
                let kind = rejected_kind(&r);
                self.events.push(AgreeEvent::Refused { entry: id, author, kind });
                Err(self.fault(from, None, kind, format!("{r:?}")))
            }
        }
    }

    /// The frame of host time `at` on the clock as of the last tick (its present at its `now`, at its rate): the frame
    /// an entry arrived in, for the lateness sample. Not the present: an entry that waited in its author's queue, or in
    /// this member's mail while it was slow to read it, arrived earlier than it was taken in (coordinator). `None` before the first tick.
    fn frame_of(&self, at: HostTime) -> Option<Frame> {
        let p = self.present?;
        let ns = i128::from(at.0) - i128::from(self.now.0);
        let df = (ns * i128::from(self.rate_hz.max(1))).div_euclid(1_000_000_000);
        Some(Frame((i128::from(p.0) + df).max(0) as u64))
    }

    /// Sets `author`'s outage allowance to `allow`, measured at `at` (host ns). Within one silence of its own link (an
    /// allowance already set after `link_since`, when that link was last heard) it only rises: a later, shorter gap in
    /// the same silence (a relay's stall, a fetch retry, the link's own return) never cancels what is left, and a
    /// longer one raises it (@fable-reviewer's and @neon-reviewer's must-fix on 26744ded6). A new silence replaces it,
    /// as before. Either way the allowance is at most one silence's length at the author's rate, less the burst.
    fn set_outage_allow(&mut self, author: MemberKey, allow: u64, at: i64, link_since: i64) {
        let same_silence = self.outage_allow_at.get(&author).is_some_and(|t| *t > link_since);
        if same_silence && self.outage_allow.get(&author).is_some_and(|cur| *cur >= allow) {
            return;
        }
        self.outage_allow.insert(author, allow);
        self.outage_allow_at.insert(author, at);
    }

    /// Whether the author's budget admits one more entry; takes it if so.
    /// `stamp`: the entry's. One stamped below the author's outage mark takes its outage allowance when the tokens are
    /// out (F3 K8).
    fn within_budget(&mut self, author: MemberKey, solicited: bool, stamp: Frame, at: HostTime) -> bool {
        if self.core.mutated(Mutation::RateLimitRemoved) {
            return true;
        }
        // Tokens in thousandths of an entry; the rate in thousandths of an entry per second.
        let budget = self.cfg.rate_budget(self.rate_hz);
        let cap = budget.burst as u64 * 1000;
        let rate = (budget.per_s * 1000.0).round() as u128;
        let (tokens, last) = self.budget.get(&author).copied().unwrap_or((cap, at));
        // An outage's backlog that comes first by another path (v0.1.3 B2): an entry of the author's, relayed or
        // fetched, while its direct link is silent past `outage_silence_s`, and the first of its entries checked here
        // for that long. Its mark and allowance are set as the link rule sets them when that link comes back, and
        // within that silence the allowance only rises (`set_outage_allow`). An author that only pauses on a live
        // link gets neither: its link carries its votes and progress, so it isn't silent, and its entries are sampled
        // as ever (@fable-reviewer).
        let quiet = outage_silence_ns(self.cfg.outage_silence_s);
        let link_since = self.heard.get(&author).map(|t| t.0).or(self.started).unwrap_or(at.0);
        if author != self.me
            && self.budget.contains_key(&author)
            && at.0.saturating_sub(last.0) > quiet
            && at.0.saturating_sub(link_since) > quiet
            && let Some(p) = self.frame_of(at)
        {
            let m = self.outage_mark.entry(author).or_insert(p);
            *m = (*m).max(p);
            let gap = at.0.saturating_sub(last.0);
            let allow = (gap as f64 / 1e9 * budget.per_s - budget.burst as f64).max(0.0).ceil() as u64;
            self.set_outage_allow(author, allow, at.0, link_since);
        }
        let dt = at.0.saturating_sub(last.0).max(0) as u128;
        let tokens = (tokens as u128 + rate * dt / 1_000_000_000).min(cap as u128) as u64;
        // No pending cap (v0.1.3 P2-2): an author's entries beyond the final cut are never held back for their number,
        // so a stall never stops its inputs. Only the tokens pace admission.
        if !solicited && tokens < 1000 {
            self.budget.insert(author, (tokens, at.max(last)));
            let backlog = self.outage_mark.get(&author).is_some_and(|m| stamp < *m);
            if backlog && let Some(n) = self.outage_allow.get_mut(&author).filter(|n| **n > 0) {
                *n -= 1;
                self.outage_admitted += 1;
                return true;
            }
            return false;
        }
        self.budget.insert(author, (tokens.saturating_sub(1000), at.max(last)));
        true
    }

    fn want(&mut self, ids: impl IntoIterator<Item = EntryRef>) {
        for id in ids {
            self.wanted.entry(id).or_insert(i64::MIN);
        }
    }

    /// Fetch an entry a vote's heads name, as a hint: at most one per author's free pending slot, each voter at most
    /// its share of [`MAX_HINTS`] (so a flooding voter can't crowd out an honest one's hints), and dropped after
    /// [`HINT_TTL_NS`] if it hasn't come.
    fn hint(&mut self, voter: MemberKey, author: MemberKey, id: EntryRef) {
        if self.wanted.contains_key(&id) || self.hinted.contains_key(&id) {
            return;
        }
        let share = (MAX_HINTS / self.cfg.members.len().max(1)).max(1);
        if self.hinted.values().filter(|(_, v, _, _)| *v == voter).count() >= share {
            return;
        }
        let pending = self.pending_by_author.get(&author).copied().unwrap_or(0);
        let hinted = self.hinted.values().filter(|(a, _, _, _)| *a == author).count();
        if pending + hinted >= self.cfg.rate_budget(self.rate_hz).backlog {
            return;
        }
        self.hinted.insert(id, (author, voter, self.now.0, i64::MIN));
    }

    fn ask(&mut self) {
        let now = self.now.0;
        self.hinted.retain(|_, (_, _, since, _)| now.saturating_sub(*since) < HINT_TTL_NS);
        let retry = self.cfg.fetch_retry_ns;
        let due_at = |t: i64| t == i64::MIN || now.saturating_sub(t) >= retry;
        let mut due: Vec<EntryRef> =
            self.wanted.iter().filter(|(_, t)| due_at(**t)).map(|(id, _)| *id).take(MAX_FETCH).collect();
        let room = MAX_FETCH - due.len();
        due.extend(self.hinted.iter().filter(|(_, (_, _, _, t))| due_at(*t)).map(|(id, _)| *id).take(room));
        if due.is_empty() {
            return;
        }
        for id in &due {
            if let Some(t) = self.wanted.get_mut(id) {
                *t = now;
            } else if let Some(h) = self.hinted.get_mut(id) {
                h.3 = now;
            }
        }
        self.send_all(Lane::Protocol, &Wire::FetchEntries(due), &[]);
    }

    // ---- the log the replica reads ----

    /// Tests: per final entry kept here, the height of the final cut that made it final (one pass, each entry hashed
    /// once: `final_at` is keyed by place).
    #[cfg(test)]
    pub(crate) fn final_heights(&self) -> HashMap<EntryRef, u64> {
        let kept = self.final_by_frame.values().flatten();
        kept.filter_map(|e| Some((e.id(), *self.final_at.get(&place_of(e))?))).collect()
    }

    fn order(&self, v: &mut [SignedEntry]) {
        if v.len() < 2 {
            return;
        }
        let line = self.cfg.line;
        // tie_rank depends on the stamp and the author alone: one hash per pair, not per entry. A frame holds a few
        // authors, so the pairs seen sit in a short list (no map built per call: a long return's publish orders
        // thousands of frames).
        let mut ranks: Vec<((Frame, MemberKey), u64)> = Vec::new();
        v.sort_by_cached_key(|e| {
            let (f, a) = (e.entry.stamp, e.entry.author);
            let r = match ranks.iter().find(|(k, _)| *k == (f, a)) {
                Some((_, r)) => *r,
                None => {
                    let r = tie_rank(line, f, &a);
                    ranks.push(((f, a), r));
                    r
                }
            };
            (r, a, e.entry.chain, e.entry.seq)
        });
    }

    fn rebuild(&mut self, f: Frame) {
        self.rebuild_reporting(f, true);
    }

    /// [`Node::rebuild`]; below `kept_from`, where no view is kept to compare, the frame is reported as changed only
    /// if `changed`.
    fn rebuild_reporting(&mut self, f: Frame, changed: bool) {
        if let Some(mut fv) = self.final_by_frame.remove(&f) {
            self.order(&mut fv);
            self.final_by_frame.insert(f, fv);
        }
        if f < self.kept_from {
            // Not served from memory any more; still a change the replica routes (S2 v1.15).
            if changed {
                self.changed_from = Some(self.changed_from.map_or(f, |c| c.min(f)));
            }
            return;
        }
        // Final and predicted alike, in one order that depends on the set alone (S2 v1.15): what is final here
        // never reorders a frame.
        let mut v: Vec<SignedEntry> = self.final_by_frame.get(&f).cloned().unwrap_or_default();
        if let Some(p) = self.predicted.get(&f) {
            v.extend(p.iter().map(|(_, e)| e.clone()));
        }
        self.order(&mut v);
        let old = self.view_by_frame.get(&f);
        if old.map(|o| o.as_slice()) != Some(v.as_slice()) && !(old.is_none() && v.is_empty()) {
            self.changed_from = Some(self.changed_from.map_or(f, |c| c.min(f)));
            if v.is_empty() {
                self.view_by_frame.remove(&f);
            } else {
                self.view_by_frame.insert(f, v);
            }
        }
    }

    /// Extend the prediction along chain `key` from its predicted (or final) head. Never a non-member's chain: a cut
    /// after a leaver's E still lists its chain at its head, and nothing it signed past E is ever judged.
    fn repredict(&mut self, key: ChainKey) {
        if !self.cfg.members.contains(&key.author) {
            return;
        }
        let fin = self
            .final_heads
            .heads
            .binary_search_by(|h| h.chain.cmp(&key.chain))
            .ok()
            .map(|i| self.final_heads.heads[i]);
        let fin = fin.filter(|h| h.author == key.author).map(|h| (h.seq, h.entry));
        let mut head = match (self.pred_head.get(&key).copied(), fin) {
            (Some(p), Some(f)) if p.0 < f.0 => Some(f),
            (Some(p), _) => Some(p),
            (None, f) => f,
        };
        let mut touched = Vec::new();
        loop {
            let next = self.log.next_of(&key, head.map(|h| h.1));
            if next.len() != 1 {
                break;
            }
            let e = next[0].clone();
            let id = e.id();
            head = Some((e.entry.seq, id));
            if self.before_admission(&e) {
                // Void at its cut whatever comes (S3 v1.20): never served, so never applied and then taken back
                // (@fable-reviewer's point 1 on the M3 plan).
                continue;
            }
            // At any stamp: one below the final frame is pending, and applied at its stamp (S2 v1.15).
            touched.push(e.entry.stamp);
            self.predicted.entry(e.entry.stamp).or_default().push((id, e));
        }
        if let Some(h) = head {
            self.pred_head.insert(key, h);
        }
        for f in touched {
            self.rebuild(f);
        }
    }

    // ---- finality ----

    /// The judge walk of `block`, the cut at `i` in the final queue ([`Applying`]), from the cut before it: the final
    /// heads, or the queued cut at `i - 1`, with the chain highs the read-outs before it gather (a publish moves only
    /// those two of what the judge reads; the log isn't trimmed). `None` while an entry it names isn't held (asked
    /// for), or for a chain that doesn't link (a fault).
    fn judge_final(&mut self, block: &Block, i: usize) -> Option<Applying> {
        let parent = if i == 0 { self.final_heads.clone() } else { self.final_queue[i - 1].0.cut.clone() };
        let mut verdicts: Vec<(ChainKey, EntryRef, Verdict)> = Vec::new();
        let mut highs: Vec<(ChainKey, Frame)> = Vec::new();
        let mut missing = Vec::new();
        for h in &block.cut.heads {
            let key = ChainKey { author: h.author, chain: h.chain };
            let from = parent.heads.binary_search_by(|p| p.chain.cmp(&h.chain)).ok().map(|i| parent.heads[i].entry);
            if from == Some(h.entry) {
                continue;
            }
            let high = self.applying[..i]
                .iter()
                .rev()
                .find_map(|a| a.highs.iter().rev().find(|(k, _)| *k == key).map(|(_, f)| *f))
                .or_else(|| self.final_high.get(&key).copied());
            match self.log.judge(&key, from, h.entry, high) {
                Ok((v, high)) => {
                    verdicts.extend(v.into_iter().map(|(id, v)| (key, id, v)));
                    if let Some(f) = high {
                        highs.push((key, f));
                    }
                }
                Err(pe_log::SegmentError::Missing(x)) => missing.push(x),
                Err(_) => {
                    // A certified cut this member can't walk: more than t faulty voters. Never expected.
                    self.events.push(AgreeEvent::Fault(Fault {
                        from: block.proposer,
                        author: Some(h.author),
                        kind: FaultKind::Protocol,
                        detail: "a final cut's chain does not link".into(),
                    }));
                    return None;
                }
            }
        }
        if !missing.is_empty() {
            self.want(missing);
            return None;
        }
        Some(Applying {
            block: block.id(),
            #[cfg(test)]
            began: self.finalize_calls,
            verdicts,
            highs,
            next: 0,
            effective: Vec::new(),
            back_stamped: Vec::new(),
            judged: BTreeMap::new(),
            pending: BTreeMap::new(),
            groups: BTreeMap::new(),
            ranks: HashMap::new(),
        })
    }

    /// Report the core's final blocks whose entries are all held, in order: each judged, read out of the log over as
    /// many ticks as [`APPLY_PER_TICK`] needs, then published at once.
    fn finalize(&mut self) {
        #[cfg(test)]
        {
            self.finalize_calls += 1;
            self.published_in_call = 0;
            self.head_lacks_entries = false;
            self.deferred_in_call = false;
        }
        self.finalize_queue();
        // A cut that waits for entries it names, or went final after the batch's read-out began, was never published
        // with the ones before it.
        #[cfg(test)]
        if self.published_in_call > 0
            && !self.final_queue.is_empty()
            && !self.head_lacks_entries
            && !self.deferred_in_call
        {
            self.published_apart += 1;
        }
    }

    fn finalize_queue(&mut self) {
        if !self.ticked {
            return;
        }
        // The read-outs follow the queue from its head: one the queue no longer holds there goes, with those after it.
        let keep = self.applying.iter().zip(&self.final_queue).take_while(|(a, (b, _))| a.block == b.id()).count();
        self.applying.truncate(keep);
        // The batch: every cut queued when its read-out begins that can be judged, read out in order under this tick's
        // allowance, none published until all are. That is what one call published before reading out, so the cuts
        // that went final together reach the replica together: pe-replica's driver finalizes the newest final cut, and
        // handed the first of them alone, it re-based on it and the next started a held-over re-run of the whole
        // backlog (condition 1 on (i-2), @fable-reviewer's main unit). Cuts that go final meanwhile form the next
        // batch, so finality lags under a flood of cuts but never stops (@fable-reviewer's Low 1).
        if self.applying.is_empty() {
            self.batch_cuts = self.final_queue.len();
        }
        let cuts = self.final_queue.len().min(self.batch_cuts);
        let mut ready = 0;
        while ready < cuts {
            if ready == self.applying.len() {
                if self.apply_budget == 0 {
                    // This tick's allowance is spent: the cuts wait for the next tick.
                    return;
                }
                let block = self.final_queue[ready].0.clone();
                let Some(a) = self.judge_final(&block, ready) else {
                    // It names an entry not held (asked for): the cuts before it are published, as before.
                    #[cfg(test)]
                    {
                        self.head_lacks_entries = true;
                    }
                    break;
                };
                self.apply_budget = self.apply_budget.saturating_sub(a.verdicts.len());
                self.applying.push(a);
            }
            if !self.read_out(ready) {
                return;
            }
            ready += 1;
        }
        #[cfg(test)]
        {
            if ready > 1 && self.applying[..ready].iter().any(|a| a.began < self.finalize_calls) {
                self.batches_over_ticks += 1;
            }
            if self.final_queue.len() > cuts {
                self.deferred_in_call = true;
                self.deferred_to_next_batch += (self.final_queue.len() - cuts) as u64;
            }
        }
        // Published together, in order.
        for _ in 0..ready {
            let Some((block, qc)) = self.final_queue.first().cloned() else { break };
            if self.applying.first().is_none_or(|a| a.block != block.id()) {
                break;
            }
            let a = self.applying.remove(0);
            self.publish(block, qc, a);
        }
        // A cut that ends the epoch clears the queue, and what was read out behind it goes unpublished. A defence: the
        // core never queues a cut behind one that ends the epoch (the cuts after E carry E's heads and aren't
        // reported), so it never fires in the rows.
        #[cfg(test)]
        {
            self.dropped_behind_switch += self.applying.len() as u64;
        }
        self.applying.clear();
    }

    /// Read the judged cut at `i` in the queue out of the log, under this tick's allowance: whether it is read out.
    fn read_out(&mut self, i: usize) -> bool {
        let mut a = self.applying.remove(i);
        let done = loop {
            if a.next >= a.verdicts.len() {
                break true;
            }
            if self.apply_budget == 0 {
                break false;
            }
            let (key, id, v) = a.verdicts[a.next];
            a.next += 1;
            self.apply_budget -= 1;
            self.applied_this_tick += 1;
            self.max_applied_per_tick = self.max_applied_per_tick.max(self.applied_this_tick);
            let Some(e) = self.log.get(&key, &id).cloned() else { continue };
            let fork = v == Verdict::Void(pe_log::VoidReason::Fork);
            let candidate = v == Verdict::Effective;
            a.judged.entry(e.entry.stamp).or_default().push((place_of(&e), id, fork, candidate));
            *a.pending.entry(key.author).or_default() += 1;
            match v {
                Verdict::Effective => {
                    let (f, author) = (e.entry.stamp, e.entry.author);
                    let line = self.cfg.line;
                    let rank = *a.ranks.entry((f, author)).or_insert_with(|| tie_rank(line, f, &author));
                    a.groups.entry(f).or_default().push(((rank, author, e.entry.chain, e.entry.seq), e.clone()));
                    a.effective.push(e)
                }
                Verdict::Void(pe_log::VoidReason::BackStamped) => a.back_stamped.push(e),
                // A fork of an included entry: the equivocation was reported when it arrived; it never applies.
                Verdict::Void(pe_log::VoidReason::Fork) => {}
            }
        };
        self.applying.insert(i, a);
        done
    }

    /// Publish a read-out cut, all at once, in the order finalize has always used.
    fn publish(&mut self, block: Block, qc: Qc, a: Applying) {
        let Applying { highs, effective, back_stamped, judged, pending, groups, .. } = a;
        let old_ff = self.final_heads.at.frame;
        self.final_queue.remove(0);
        #[cfg(test)]
        {
            self.published_in_call += 1;
        }
        self.final_high.extend(highs);
        // A final cut can make a chain silent, or restore it: rebuild the reports (scale fix 5.3).
        self.lateness_dirty = true;
        let at = block.cut.at;
        for (author, n) in pending {
            if let Some(c) = self.pending_by_author.get_mut(&author) {
                *c = c.saturating_sub(n);
            }
        }
        for e in &back_stamped {
            self.voided(e, pe_seams::agree::VoidReason::BackStamped, at);
        }
        let mut touched: Vec<Frame> = Vec::new();
        // The epoch's final log has no earlier change: the epoch ends at the first cut with one.
        let mut changes = Changes::default();
        let mut tally = std::mem::take(&mut self.tally);
        let (effective, mut after) = self.membership_rules(effective, &mut changes, &mut tally);
        self.tally = tally;
        let effective = self.merge_rules(effective, &mut after, &block.cut, old_ff, !changes.is_empty());
        // The rules split their input between what they keep and `after`: a judged entry is final iff it was
        // effective before them and isn't among the places they voided.
        let voided: HashSet<ChainPlace> = after.iter().map(|(e, _)| place_of(e)).collect();
        self.final_at.reserve(effective.len());
        // Late ones (below the previous final frame): per author, and the lowest stamp.
        let mut late: Vec<(MemberKey, u64)> = Vec::new();
        let mut late_low: Option<Frame> = None;
        for e in effective {
            if let Some(Some(pe_seams::Remove { key, reason: pe_seams::RemoveReason::Departed })) =
                pe_seams::Remove::of(&e)
            {
                // The world follows k's departure from this entry on: no member need sign another.
                self.departed_due.remove(&key);
            }
            // Its stamp is a judged one: `touched` takes it with the judged stamps below.
            self.final_bytes += e.entry.payload.len() + 200;
            self.final_at.insert(place_of(&e), at.height);
            if e.entry.stamp < old_ff {
                match late.iter_mut().find(|(a, _)| *a == e.entry.author) {
                    Some((_, n)) => *n += 1,
                    None => late.push((e.entry.author, 1)),
                }
                late_low = Some(late_low.map_or(e.entry.stamp, |l| l.min(e.entry.stamp)));
            }
        }
        // Into final_by_frame, a frame at a time: a frame with no final entries yet takes its group in order (by the
        // keys the read-out made: no hashing), and needs no ordering below; one with some is put in order below.
        let mut in_order: HashSet<Frame> = HashSet::new();
        for (f, mut g) in groups {
            if !voided.is_empty() {
                g.retain(|(_, e)| !voided.contains(&place_of(e)));
            }
            if g.is_empty() {
                continue;
            }
            g.sort_by_key(|x| x.0);
            let fv = self.final_by_frame.entry(f).or_default();
            if fv.is_empty() {
                in_order.insert(f);
            }
            fv.extend(g.into_iter().map(|(_, e)| e));
        }
        for (a, n) in late {
            *self.late_finals.entry(a).or_default() += n;
        }
        if let Some(low) = late_low {
            let row = self.late_low.entry(at.height).or_insert((at.frame, low));
            row.1 = row.1.min(low);
        }
        for (e, reason) in after {
            if reason == pe_seams::agree::VoidReason::LastMember && e.entry.author == self.me {
                // This member's Leave didn't apply: it stays, and may sign again.
                self.left = false;
            }
            self.voided(&e, reason, at);
        }
        if changes.leaves.contains_key(&self.me) {
            // This member departs at this cut: its own Leave, or another's Remove of it (@chunks-reviewer's
            // Medium on b5343f29). From here `submit` refuses as after a Leave, and `leave_settled` waits for the
            // remaining members' word that E is final, as a leaver's does. Its app sees `members()` without it.
            self.left = true;
        }
        self.final_heads = block.cut.clone();
        let own_final = self.my_head.map_or(0, |(key, _, _)| {
            let i = self.final_heads.heads.binary_search_by(|h| h.chain.cmp(&key.chain)).ok();
            i.map(|i| self.final_heads.heads[i]).filter(|h| h.author == key.author).map_or(0, |h| h.seq)
        });
        self.abstained.progressed(own_final);
        self.final_block = block.id();
        self.final_cut = Some(FinalCut { cut: block.cut.clone(), root: qc.root, voters: qc.votes.clone() });
        // The entries this cut judged leave the prediction: final now, or void. The rest stay predicted at their
        // stamps, pending ones below the new final frame included (S2 v1.15). Below `kept_from` no view is kept to
        // compare, so a frame is reported only if its set changed: an entry served and now final, or never served
        // and now void, changes nothing (@fable-reviewer's M1 on 67e61e31b: it was reported on arrival and again here).
        // A frame's view (final and predicted, in an order that depends on the set alone) changes only where a
        // judged entry was served and isn't final, or is final and wasn't served; elsewhere a predicted entry became
        // final, so only the frame's final entries are put in order. One pass per stamp, by the ids the prediction
        // keeps: nothing is hashed here.
        let mut changed_below: HashSet<Frame> = HashSet::new();
        for (stamp, js) in judged {
            // A stamp's judged entries are usually a handful: a short scan, no set built per stamp (a set past 16,
            // so a burst at one stamp stays linear).
            let mut served: Vec<EntryRef> = Vec::new();
            if let Some(v) = self.predicted.get_mut(&stamp) {
                let big: Option<HashSet<EntryRef>> = (js.len() > 16).then(|| js.iter().map(|j| j.1).collect());
                let judged_id = |id: &EntryRef| match &big {
                    Some(set) => set.contains(id),
                    None => js.iter().any(|j| j.1 == *id),
                };
                v.retain(|(id, _)| {
                    if judged_id(id) {
                        served.push(*id);
                        return false;
                    }
                    true
                });
                if v.is_empty() {
                    self.predicted.remove(&stamp);
                }
            }
            let served_set: Option<HashSet<EntryRef>> = (served.len() > 16).then(|| served.iter().copied().collect());
            let was_served = |id: &EntryRef| match &served_set {
                Some(set) => set.contains(id),
                None => served.contains(id),
            };
            if js.iter().any(|(place, id, _, candidate)| was_served(id) != (*candidate && !voided.contains(place))) {
                changed_below.insert(stamp);
            }
            touched.push(stamp);
        }
        touched.sort();
        touched.dedup();
        for f in touched {
            if changed_below.contains(&f) {
                self.rebuild_reporting(f, true);
            } else if in_order.contains(&f) {
                // Put in order as it went in.
            } else if let Some(mut fv) = self.final_by_frame.remove(&f) {
                self.order(&mut fv);
                self.final_by_frame.insert(f, fv);
            }
        }
        let keys: Vec<ChainKey> =
            block.cut.heads.iter().map(|h| ChainKey { author: h.author, chain: h.chain }).collect();
        for k in keys {
            self.repredict(k);
        }
        self.trim();
        if !changes.is_empty() {
            self.switch_epoch(&block, qc.root, changes);
        }
    }

    /// The membership rules over one cut's newly effective entries (agreement.md 8), with `changes` the changes made
    /// effective earlier in this epoch. First, an entry stamped below its author's latest admission frame is void as
    /// `BeforeAdmission` (S3 v1.20). Then, in the final log's order:
    /// - an entry of a key after its `Leave` is void as `AfterLeave`;
    /// - a member's first `Leave` takes effect, unless it would leave the epoch with no members (void as `LastMember`,
    ///   @design-reviewer's L1), counting the admits made effective before it;
    /// - an `Admit` takes effect if its author is a member and the epoch's governance fold allows it
    ///   ([`GovState::step`]; else void as `NotAuthorized`), and its key is neither a member nor admitted earlier in the
    ///   epoch (else void as `NoChange`);
    /// - a `Remove` (S3 v1.13) takes effect if its author is a member and the fold allows it (else `NotAuthorized`), its
    ///   key is a member that hasn't left or been removed earlier in the epoch (else `NoChange`), and it wouldn't leave
    ///   the epoch with no members (else `LastMember`). The key then departs as a leaver does, from the `Remove`'s place:
    ///   its later entries are void as `AfterLeave`, and the next epoch starts without it.
    /// - a silence vote, `Remove{k, Silent}` (S3 v1.14, "Silent members"), by a member about another counts in the
    ///   epoch's `tally`, unless k isn't a member or is departing already, or the vote is stamped before k's newest
    ///   final entry in the epoch or below its first cut (void as `NoChange`). Each entry of k that becomes final
    ///   drops the counted votes stamped before it, and k's entries in a cut count before the votes in it. The vote that brings the distinct voters to `quorum(n)` (n the
    ///   epoch's members, k included) takes k out as a `Remove` does (`LastMember` as there);
    /// - a `Remove{k, Departed}` (S3 v1.14) by a member is effective only if the tally removed k and no `Departed{k}`
    ///   was effective since (k awaits departure); void as `NotAuthorized` if k is a current member, else as
    ///   `NoChange` (a duplicate, or a key never removed). It changes no membership: it is the world's;
    /// - an `Admit` of a key awaiting departure is void as `NoChange`: k comes back once the world has followed.
    ///
    /// Returns the effective entries and the voided ones with their reasons.
    fn membership_rules(
        &self,
        mut es: Vec<SignedEntry>,
        changes: &mut Changes,
        tally: &mut Tally,
    ) -> (Vec<SignedEntry>, Vec<(SignedEntry, pe_seams::agree::VoidReason)>) {
        // Before anything else: an entry stamped below its author's admission frame has no effect at all (S3 v1.20),
        // so it is neither a change nor heard by the tally.
        let mut before = Vec::new();
        if !self.admitted_at.is_empty() {
            let (b, rest): (Vec<_>, Vec<_>) = es.into_iter().partition(|e| self.before_admission(e));
            before = b.into_iter().map(|e| (e, pe_seams::agree::VoidReason::BeforeAdmission)).collect();
            es = rest;
        }
        let (eff, mut after) = self.membership_rules_admitted(es, changes, tally);
        after.extend(before);
        (eff, after)
    }

    /// Whether `e` is stamped below its author's latest admission frame (S3 v1.20; v0.1.3 note 2.3): void as
    /// `BeforeAdmission`, and never served. Strictly below: an entry stamped at the frame is effective. On any chain:
    /// an honest key that left has every entry before its `Leave` final by then (a cut includes a chain's prefix), so
    /// on a chain from before only a removed key's unsent entries, or ones signed after leaving, meet this.
    fn before_admission(&self, e: &SignedEntry) -> bool {
        self.admitted_at.get(&e.entry.author).is_some_and(|f| e.entry.stamp < *f)
    }

    /// [`Node::membership_rules`] over entries past the admission rule.
    fn membership_rules_admitted(
        &self,
        mut es: Vec<SignedEntry>,
        changes: &mut Changes,
        tally: &mut Tally,
    ) -> (Vec<SignedEntry>, Vec<(SignedEntry, pe_seams::agree::VoidReason)>) {
        if changes.leaves.is_empty()
            && !es.iter().any(|e| {
                is_leave(e)
                    || Admit::of(e).is_some()
                    || pe_seams::Remove::of(e).is_some()
                    || pe_seams::Voter::of(e).is_some()
            })
        {
            for e in &es {
                tally.heard(e.entry.author, e.entry.stamp);
            }
            return (es, Vec::new());
        }
        // k's entries in this cut count before any vote in it: an entry of k stamped after a vote outweighs it
        // whatever their order, so votes made before k came back never decide in the cut that shows it back.
        for e in &es {
            if !changes.leaves.contains_key(&e.entry.author) {
                tally.heard(e.entry.author, e.entry.stamp);
            }
        }
        let line = self.cfg.line;
        es.sort_by_cached_key(|e| {
            (e.entry.stamp, tie_rank(line, e.entry.stamp, &e.entry.author), e.entry.author, e.entry.chain, e.entry.seq)
        });
        let (mut eff, mut after) = (Vec::new(), Vec::new());
        for e in es {
            let author = e.entry.author;
            let place = (e.entry.stamp, tie_rank(line, e.entry.stamp, &author), author, e.entry.chain, e.entry.seq);
            if changes.leaves.get(&author).is_some_and(|l| place > *l) {
                after.push((e, pe_seams::agree::VoidReason::AfterLeave));
                continue;
            }
            if is_leave(&e) && self.cfg.members.contains(&author) && !changes.leaves.contains_key(&author) {
                if changes.leaves.len() + 1 >= self.cfg.members.len() + changes.admits.len()
                    || self.voters_after(changes, Some(author)) == 0
                {
                    after.push((e, pe_seams::agree::VoidReason::LastMember));
                    continue;
                }
                changes.leaves.insert(author, place);
            }
            match self.gov.step(&e) {
                None => {}
                Some(GovVerdict::Admit { key, role }) if self.cfg.members.contains(&author) => {
                    // A key the tally removed comes back only once the world has followed (coordinator).
                    if self.cfg.members.contains(&key)
                        || changes.admits.contains_key(&key)
                        || tally.awaiting.contains(&key)
                    {
                        after.push((e, pe_seams::agree::VoidReason::NoChange));
                        continue;
                    }
                    changes.admits.insert(key, (place, role));
                }
                Some(GovVerdict::Remove { key }) if self.cfg.members.contains(&author) => {
                    if !self.cfg.members.contains(&key) || changes.leaves.contains_key(&key) {
                        after.push((e, pe_seams::agree::VoidReason::NoChange));
                        continue;
                    }
                    if changes.leaves.len() + 1 >= self.cfg.members.len() + changes.admits.len()
                        || self.voters_after(changes, Some(key)) == 0
                    {
                        after.push((e, pe_seams::agree::VoidReason::LastMember));
                        continue;
                    }
                    changes.leaves.insert(key, place);
                }
                Some(GovVerdict::Silent { key }) if self.cfg.members.contains(&author) => {
                    // Only voters count (S3 v1.16): the quorum is the epoch's, over its voters.
                    if self.cfg.non_voters.contains(&author) {
                        after.push((e, pe_seams::agree::VoidReason::NotAuthorized));
                        continue;
                    }
                    if !self.cfg.members.contains(&key)
                        || changes.leaves.contains_key(&key)
                        || tally.stale(&key, e.entry.stamp)
                    {
                        after.push((e, pe_seams::agree::VoidReason::NoChange));
                        continue;
                    }
                    let voters = if self.cfg.non_voters.contains(&key) {
                        tally.count_within(key, author, e.entry.stamp, self.silence_frames())
                    } else {
                        tally.count(key, author, e.entry.stamp)
                    };
                    if voters >= pe_seams::agree::quorum(self.cfg.voters().len()) {
                        if changes.leaves.len() + 1 >= self.cfg.members.len() + changes.admits.len()
                            || self.voters_after(changes, Some(key)) == 0
                        {
                            after.push((e, pe_seams::agree::VoidReason::LastMember));
                            continue;
                        }
                        changes.leaves.insert(key, place);
                        changes.silent.insert(key);
                    }
                }
                Some(GovVerdict::Departed { key }) if self.cfg.members.contains(&author) => {
                    // Decided by the awaiting set, which a joiner holds too (its `former` holds only its start's
                    // leavers): a current member's is never effective; once the first is, the rest change nothing.
                    if self.cfg.members.contains(&key) {
                        after.push((e, pe_seams::agree::VoidReason::NotAuthorized));
                        continue;
                    }
                    if !tally.awaiting.remove(&key) {
                        after.push((e, pe_seams::agree::VoidReason::NoChange));
                        continue;
                    }
                }
                Some(GovVerdict::Voter { key, votes }) if self.cfg.members.contains(&author) => {
                    match self.voter_change(&e, key, votes, changes, tally) {
                        Ok(true) => {
                            changes.voters.insert(key, (place, votes));
                        }
                        Ok(false) => {}
                        Err(reason) => {
                            after.push((e, reason));
                            continue;
                        }
                    }
                }
                Some(_) => {
                    after.push((e, pe_seams::agree::VoidReason::NotAuthorized));
                    continue;
                }
            }
            eff.push(e);
        }
        (eff, after)
    }

    // ---- packages and merges (S3 v1.17; agreement.md 8a) ----

    /// The merge window in frames at the world's rate.
    fn merge_window_frames(&self) -> u64 {
        (self.cfg.merge_window_s.max(0.0) * self.rate_hz.max(1) as f64).ceil() as u64
    }

    /// An entry just inserted: a well-formed merge entry waits in `pending_m` until a cut passes it, and its package
    /// is fetched unless held (rule 7's pre-fetch), from its author and from the members that hint they hold it.
    fn note_merge(&mut self, key: &ChainKey, id: &EntryRef) {
        let Some(e) = self.log.get(key, id) else { return };
        if e.entry.author == self.me
            && let Some(Some(r)) = ReadyPayload::of(e)
        {
            // Not offered again while it is pending; again if it goes late.
            self.landings.own(&r, true);
            return;
        }
        let Some(Some(m)) = MergePayload::of(e) else { return };
        let c = m.commitment;
        let (author, seq) = (e.entry.author, e.entry.seq);
        if c.p.segment.author != author {
            return;
        }
        let pid = c.id();
        if author == self.me && self.own_offers.contains_key(&pid) {
            // Not offered again while this `M` is pending; again if it goes void (M1).
            self.own_in_log.insert(pid);
        }
        self.pending_m.insert((*key, seq), PendingM { id: pid, base: c.p.segment.base.frame });
        self.want_pending(pid, author);
        self.sync_kept();
    }

    /// Fetch `pid`, which a pending `M` by `author` names, unless held: from the author, then from the members that
    /// hint they hold it.
    fn want_pending(&mut self, pid: PackageId, author: MemberKey) {
        if !self.packages.holds(&pid) {
            let holders: Vec<MemberKey> =
                self.holder_hints.iter().filter(|(_, ids)| ids.contains(&pid)).map(|(k, _)| *k).collect();
            self.packages.want(pid, author, &holders);
            self.packages.needed(&pid);
        }
    }

    /// The packages a pending `M`, or an accepted one within the window, needs: the store never evicts them (H1).
    fn sync_kept(&mut self) {
        let kept = self
            .pending_m
            .values()
            .map(|m| m.id)
            .chain(self.merged.keys().copied())
            .chain(self.held_merges.keys().copied())
            .collect();
        self.packages.set_kept(kept);
    }

    /// Past the merge window from its base, an `M` no longer holds its author's chain, nor a voter's root (L2): it is
    /// then included, and refused as `BaseNotKept`. Judged at `frame`, the frame of the cut a leader builds or a voter
    /// roots: `merge_verdict` refuses by the including cut's frame, so a cut that could still accept `M` (its frame
    /// within the window) is held to rule 7 and the vote gate whatever the present. Judged by the present, a cut that
    /// lags it could include `M` with no holder quorum and accept it (seen once v1.20 stopped voiding a delayed `M`).
    fn merge_expired_at(&self, m: &PendingM, frame: Frame) -> bool {
        frame.0 > m.base.0.saturating_add(self.merge_window_frames())
    }

    /// Whether q voters hold `id`, this member included (ruling B: only current voters' hints count).
    fn quorum_holds(&self, id: &PackageId) -> bool {
        let voters = self.cfg.voters();
        let n = voters
            .iter()
            .filter(|v| {
                if **v == self.me {
                    self.packages.holds(id)
                } else {
                    self.holder_hints.get(v).is_some_and(|h| h.contains(id))
                        && self.distrust.get(&(*id, **v)).is_none_or(|until| *until <= self.now.0)
                }
            })
            .count();
        n >= pe_seams::agree::quorum(voters.len())
    }

    /// Push the first chunk of each own offered package that q voters don't hold yet to the voters that don't hint
    /// it, at most once a second (a push lost to a dark link goes again).
    fn push_offers(&mut self, now: HostTime) {
        self.offer_pushed.retain(|id, _| self.own_offers.contains_key(id));
        let due: Vec<PackageId> = self
            .own_offers
            .keys()
            .copied()
            .filter(|id| {
                !self.quorum_holds(id)
                    && self.offer_pushed.get(id).is_none_or(|t| now.0.saturating_sub(*t) >= SILENCE_RETRY_NS)
            })
            .collect();
        for id in due {
            self.offer_pushed.insert(id, now.0);
            let Some((p, chunk)) = self.packages.chunk(&id, 0, MAX_FETCH) else { continue };
            let b = Bytes::from(codec::encode(&Wire::Package { p, from: 0, intents: chunk }));
            for v in self.cfg.voters() {
                if v != self.me && !self.holder_hints.get(&v).is_some_and(|h| h.contains(&id)) {
                    self.out.push(Outgoing { to: v, lane: Lane::Action, bytes: b.clone() });
                }
            }
        }
    }

    /// The `M` due now for one of this member's own offered packages, if any: once q voters hold it (so a leader
    /// includes `M` at the next cut, and it never waits past one and goes late), at most once a second, until an `M`
    /// of it is in the log. Packages no longer held are dropped.
    fn merge_due(&mut self) -> Option<Bytes> {
        let now = self.now.0;
        let held: Vec<PackageId> = self.own_offers.keys().copied().filter(|id| self.packages.holds(id)).collect();
        self.own_offers.retain(|id, _| held.contains(id));
        self.own_in_log.retain(|id| held.contains(id));
        let id = held.into_iter().filter(|id| !self.own_in_log.contains(id)).find(|id| {
            self.quorum_holds(id) && self.own_offers[id].is_none_or(|t| now.saturating_sub(t) >= SILENCE_RETRY_NS)
        })?;
        self.own_offers.insert(id, Some(now));
        let (commitment, _) = self.packages.get(&id)?;
        Some(MergePayload { commitment }.encode())
    }

    /// The merge entries a leader's cut stops before (rule 7, amendment 1): unexpired, and not yet known to be held by
    /// q voters. Only their authors' chains wait.
    fn merges_waiting(&self, frame: Frame) -> std::collections::BTreeSet<(ChainKey, u64)> {
        self.pending_m
            .iter()
            .filter(|(_, m)| !self.merge_expired_at(m, frame) && !self.quorum_holds(&m.id))
            .map(|(k, _)| *k)
            .collect()
    }

    /// Whether `cut` includes an unexpired merge entry whose package this member doesn't hold: a voter then offers no
    /// root for it (the vote gate, rule 7; L5), so a final cut with `M` means q voters hold its package (rule 8).
    fn lacks_package(&self, cut: &Cut) -> bool {
        if self.pending_m.is_empty() {
            return false;
        }
        self.pending_m.iter().any(|((key, seq), m)| {
            !self.packages.holds(&m.id)
                && !self.merge_expired_at(m, cut.at.frame)
                && cut
                    .heads
                    .binary_search_by(|h| h.chain.cmp(&key.chain))
                    .ok()
                    .map(|i| cut.heads[i])
                    .is_some_and(|h| h.author == key.author && h.seq >= *seq)
        })
    }

    /// A member's holder hint on `Progress` (ruling B): unsigned, link-authenticated, at most [`MAX_HOLDS`] ids. Kept
    /// for any member, counted only while it votes; a wanted package is also fetched from it.
    fn take_hint(&mut self, from: MemberKey, mut holds: Vec<PackageId>) {
        if from == self.me || !self.cfg.members.contains(&from) {
            return;
        }
        holds.truncate(MAX_HOLDS);
        for id in &holds {
            if self.packages.is_wanted(id) {
                self.packages.want(*id, from, &[from]);
            }
        }
        self.holder_hints.insert(from, holds);
    }

    /// A cut this member proposes: note the pending merge entries it includes, with the view (ruling B).
    fn note_led(&mut self, cut: &Cut) {
        if self.pending_m.is_empty() {
            return;
        }
        let view = self.core.view();
        for ((key, seq), m) in &self.pending_m {
            let i = cut.heads.binary_search_by(|h| h.chain.cmp(&key.chain)).ok();
            if i.map(|i| cut.heads[i]).is_some_and(|h| h.author == key.author && h.seq >= *seq) {
                self.led_m.insert(m.id, view);
            }
        }
    }

    /// Once the view of this member's cut with `M` has passed while `M` is still pending (the cut timed out), the
    /// voters that hinted its package but offered no root in that view are ignored for that package for the longest
    /// timeout (the coordinator's ruling B; how long is this build's choice [I]).
    fn judge_led(&mut self) {
        if self.led_m.is_empty() {
            return;
        }
        let view = self.core.view();
        let pending: std::collections::BTreeSet<PackageId> = self.pending_m.values().map(|m| m.id).collect();
        let until = self.now.0.saturating_add(self.cfg.timing.max_timeout_ns);
        let mut out = Vec::new();
        self.led_m.retain(|id, v| {
            if !pending.contains(id) {
                return false;
            }
            if *v >= view {
                return true;
            }
            out.push((*id, *v));
            false
        });
        for (id, v) in out {
            let silent: Vec<MemberKey> = self
                .holder_hints
                .iter()
                .filter(|(k, ids)| ids.contains(&id) && !self.core.voted_in(v, k))
                .map(|(k, _)| *k)
                .collect();
            for k in silent {
                self.distrust.insert((id, k), until);
            }
        }
        let now = self.now.0;
        self.distrust.retain(|_, until| *until > now);
    }

    /// The first frame the history pins keep (S3 v1.17, Part 3; agreement.md 8a.2), if any: the lowest of the
    /// driver's pins, and the merge window's start while a member doesn't vote or a merge entry is pending (the
    /// oldest base a later `M` can name and still be accepted, @design-reviewer's M2), never below the window's start.
    /// Pins that fell out of the window are dropped.
    fn pin_floor(&mut self) -> Option<Frame> {
        let start = Frame(self.final_frame().0.saturating_sub(self.merge_window_frames()));
        self.pins.retain(|_, f| *f >= start);
        let auto = (!self.cfg.non_voters.is_empty() || !self.pending_m.is_empty()).then_some(start);
        let windowed = self.pins.values().copied().chain(auto).min().map(|f| f.max(start));
        // A held merge keeps from its base past the window, until released or its bound passes (counted).
        let ff = self.final_frame();
        let lapsed: Vec<(PackageId, Frame)> =
            self.held_merges.iter().filter(|(_, (_, until))| *until < ff).map(|(id, (_, u))| (*id, *u)).collect();
        if !lapsed.is_empty() {
            for (package, at) in lapsed {
                self.held_merges.remove(&package);
                self.merges_lapsed += 1;
                self.events.push(AgreeEvent::MergeLapsed { package, at });
            }
            self.sync_kept();
        }
        let held = self.held_merges.values().map(|(base, _)| *base).min();
        match (windowed, held) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Holds on deferred merges that lapsed at their bound before the driver released them (9.2).
    pub fn merges_lapsed(&self) -> u64 {
        self.merges_lapsed
    }

    /// How many trims a history pin stopped while the kept bytes were over the cap (ruling C's report).
    pub fn pinned_over_cap(&self) -> u64 {
        self.pinned_over_cap
    }

    /// The package fetches due now. A pending `M`'s package that is neither held nor wanted (its fetch lapsed, or it
    /// was forgotten) is wanted again first, so a gap heals on its own (H1).
    fn ask_packages(&mut self, now: HostTime) {
        let lost: Vec<(PackageId, MemberKey)> = self
            .pending_m
            .iter()
            .filter(|(_, m)| {
                let present = self.present.unwrap_or(Frame(0));
                !self.merge_expired_at(m, present) && !self.packages.holds(&m.id) && !self.packages.is_wanted(&m.id)
            })
            .map(|((key, _), m)| (m.id, key.author))
            .collect();
        for (id, author) in lost {
            self.want_pending(id, author);
        }
        for (to, id, from) in self.packages.due(now) {
            if to == self.me {
                continue;
            }
            let b = Bytes::from(codec::encode(&Wire::FetchPackage { id, from }));
            self.out.push(Outgoing { to, lane: Lane::Protocol, bytes: b });
        }
    }

    /// (Tests.) The highest certified cut, if its parent is this member's final cut: what a voter under two-chain
    /// finality would ask `would_land` about.
    #[cfg(test)]
    pub(crate) fn certified_child_of_final(&self) -> Option<Cut> {
        let b = self.core.block(&self.core.high_qc().block)?;
        (b.parent == self.final_block).then(|| b.cut.clone())
    }

    /// The landing `cut` would place if it were the next final cut (S3's `would_land`): the final-cut path's rules
    /// for `Ready` (the chain verdicts, the membership rules, then the landing rules) run on copies. `None` unless
    /// `cut` is the child of this member's final cut and every entry it covers is held.
    fn landing_at(&self, cut: &Cut) -> Option<(PackageId, CutRef, Hash)> {
        // Before the first tick the grid's rate isn't known (as `finalize`; @chunks-reviewer's nit).
        if !self.ticked {
            return None;
        }
        let parent = &self.final_heads;
        if cut.at.line != self.cfg.line || cut.at.height != parent.at.height + 1 || self.landings.queue.is_empty() {
            return None;
        }
        if !self.final_queue.is_empty() {
            return None;
        }
        let mut effective = Vec::new();
        for h in &cut.heads {
            let key = ChainKey { author: h.author, chain: h.chain };
            let from = parent.heads.binary_search_by(|p| p.chain.cmp(&h.chain)).ok().map(|i| parent.heads[i].entry);
            if from == Some(h.entry) {
                continue;
            }
            let (v, _) = self.log.judge(&key, from, h.entry, self.final_high.get(&key).copied()).ok()?;
            for (id, v) in v {
                if v == Verdict::Effective {
                    effective.push(self.log.get(&key, &id)?.clone());
                }
            }
        }
        let mut tally = self.tally.clone();
        let (effective, _) = self.membership_rules(effective, &mut Changes::default(), &mut tally);
        let line = self.cfg.line;
        let mut readies: Vec<(Place, MemberKey, ReadyPayload)> = effective
            .iter()
            .filter_map(|e| {
                let r = ReadyPayload::of(e)??;
                let a = e.entry.author;
                Some(((e.entry.stamp, tie_rank(line, e.entry.stamp, &a), a, e.entry.chain, e.entry.seq), a, r))
            })
            .collect();
        readies.sort_by_key(|r| r.0);
        let mut l = self.landings.clone();
        let is_grid = l.on_cut(&cut.at, parent.at.frame, self.cfg.ready_every(self.rate_hz));
        let voters = self.cfg.voters();
        for (_, a, r) in readies {
            let _ = l.ready(a, &r, &cut.at, &voters);
        }
        match l.verdict(&cut.at, is_grid, &self.cfg.members, &voters)? {
            AgreeEvent::Landed { package, x, root, .. } => Some((package, x, root)),
            _ => None,
        }
    }

    /// The merge rules over one final cut's effective entries, after the membership rules (agreement.md 8a):
    /// - a malformed merge entry is void as `NotAuthorized`;
    /// - the running byte count takes the cut's entries, and the cut becomes a checkpoint if it is the first final cut
    ///   in its 1 s bucket of frames or a reconfiguring cut (the ruling, with @fable-reviewer's fixes 1 and 2);
    /// - each well-formed `M`, in the final log's order, gets its verdict ([`Node::merge_verdict`]) as
    ///   [`AgreeEvent::Merged`], and stays effective whatever the verdict.
    ///
    /// Returns the entries that stay effective.
    fn merge_rules(
        &mut self,
        effective: Vec<SignedEntry>,
        after: &mut Vec<(SignedEntry, pe_seams::agree::VoidReason)>,
        cut: &Cut,
        old_ff: Frame,
        reconfig: bool,
    ) -> Vec<SignedEntry> {
        let line = self.cfg.line;
        let is_grid = self.landings.on_cut(&cut.at, old_ff, self.cfg.ready_every(self.rate_hz));
        let (members, voters) = (self.cfg.members.clone(), self.cfg.voters());
        // `Ready` entries, in the final log's order, before this cut's `M` verdicts (agreement.md 8a.3): a `Ready`
        // never names a merge accepted at its own cut, whose `X` would have to lie below it.
        let mut readies: Vec<(Place, EntryRef, MemberKey, ReadyPayload)> = Vec::new();
        let mut ready_void: BTreeMap<EntryRef, pe_seams::agree::VoidReason> = BTreeMap::new();
        for e in &effective {
            match ReadyPayload::of(e) {
                None => {}
                Some(None) => {
                    ready_void.insert(e.id(), pe_seams::agree::VoidReason::NotAuthorized);
                }
                Some(Some(r)) => {
                    let a = e.entry.author;
                    let place = (e.entry.stamp, tie_rank(line, e.entry.stamp, &a), a, e.entry.chain, e.entry.seq);
                    readies.push((place, e.id(), a, r));
                }
            }
        }
        readies.sort_by_key(|r| r.0);
        for (_, id, author, r) in readies {
            if let Err(reason) = self.landings.ready(author, &r, &cut.at, &voters) {
                ready_void.insert(id, reason);
            }
        }
        let mut keep = Vec::with_capacity(effective.len());
        let mut ms: Vec<(Place, SignedEntry, MergePayload)> = Vec::new();
        for e in effective {
            if let Some(reason) = (!ready_void.is_empty()).then(|| ready_void.get(&e.id())).flatten() {
                after.push((e, *reason));
                continue;
            }
            match MergePayload::of(&e) {
                None => keep.push(e),
                Some(None) => after.push((e, pe_seams::agree::VoidReason::NotAuthorized)),
                Some(Some(m)) => {
                    let a = e.entry.author;
                    let place = (e.entry.stamp, tie_rank(line, e.entry.stamp, &a), a, e.entry.chain, e.entry.seq);
                    ms.push((place, e.clone(), m));
                    keep.push(e);
                }
            }
        }
        self.final_total =
            self.final_total.saturating_add(keep.iter().map(|e| e.entry.payload.len() as u64 + 200).sum::<u64>());
        let rate = self.rate_hz.max(1) as u64;
        if reconfig || cut.at.frame.0 / rate > old_ff.0 / rate {
            self.checkpoints.insert(cut.at.height, (cut.at.frame, self.final_total));
        }
        ms.sort_by_key(|a| a.0);
        for (_, e, m) in ms {
            let outcome = self.merge_verdict(&e, &m, cut);
            let package = m.commitment.id();
            if outcome != MergeOutcome::Accepted && !self.packages.holds(&package) {
                // Nothing will apply it: stop fetching.
                self.packages.forget(&package);
            }
            if outcome == MergeOutcome::Accepted {
                self.landings.accept(package, cut.at, voters.clone());
            }
            let segment: SegmentId = m.commitment.p.segment;
            if segment.author == self.me {
                self.own_offers.remove(&package);
                self.own_in_log.remove(&package);
            }
            self.events.push(AgreeEvent::Merged {
                entry: e.id(),
                package,
                segment,
                final_frame: cut.at.frame,
                outcome,
            });
        }
        // The open merge's verdict at this cut, after its `Merged` events (r12: `S_A` before a `Branch` at `A`).
        if let Some(ev) = self.landings.verdict(&cut.at, is_grid, &members, &voters) {
            self.events.push(ev);
        }
        let heads = &cut.heads;
        self.pending_m.retain(|(key, seq), _| {
            heads
                .binary_search_by(|h| h.chain.cmp(&key.chain))
                .ok()
                .map(|i| heads[i])
                .is_none_or(|h| h.author != key.author || h.seq < *seq)
        });
        // The window: no later `M` can name a base, or retry a package, older than this (age is judged first).
        let floor = Frame(cut.at.frame.0.saturating_sub(self.merge_window_frames()));
        self.merged.retain(|_, (_, f)| *f >= floor);
        let merged = &self.merged;
        self.merged_segments.retain(|_, id| merged.contains_key(id));
        self.checkpoints.retain(|_, (f, _)| *f >= floor);
        self.sync_kept();
        keep
    }

    /// S3's verdict on a well-formed merge entry `e` at its final cut (rules 1-5; agreement.md 8a), decided from the
    /// final log, the window's records and `M` alone, so every member reaches the same one. In order:
    /// `NotAuthorized`, `AlreadyMerged`, `MBelowIntents`, `SecondPackage`, `PredecessorNotMerged`, `BaseNotKept`
    /// (age first, then: the base is a checkpoint of this line), `HistoryBudget`, else `Accepted`.
    fn merge_verdict(&mut self, e: &SignedEntry, m: &MergePayload, cut: &Cut) -> MergeOutcome {
        use MergeRefusal::*;
        let c = &m.commitment;
        let seg = &c.p.segment;
        let id = c.id();
        // The id doesn't cover the signature, so the signature is checked here (@design-reviewer's L1 on Part 0).
        if seg.author != e.entry.author
            || c.p.head.is_some_and(|h| h.author != seg.author)
            || !self.cfg.members.contains(&e.entry.author)
            || !c.verify(self.verifier.as_ref())
        {
            return MergeOutcome::Refused(NotAuthorized);
        }
        if self.merged.contains_key(&id) {
            return MergeOutcome::AlreadyMerged;
        }
        if e.entry.stamp <= c.p.top {
            return MergeOutcome::Refused(MBelowIntents);
        }
        let sh = seg.hash();
        if self.merged_segments.contains_key(&sh) {
            return MergeOutcome::Refused(SecondPackage);
        }
        if seg.pred.is_some_and(|p| !self.merged.contains_key(&p)) {
            return MergeOutcome::Refused(PredecessorNotMerged);
        }
        let window = self.merge_window_frames();
        if seg.line != self.cfg.line
            || seg.base.line != self.cfg.line
            || seg.base.frame > cut.at.frame
            || cut.at.frame.0 - seg.base.frame.0 > window
        {
            return MergeOutcome::Refused(BaseNotKept);
        }
        let total = match self.checkpoints.get(&seg.base.height) {
            Some(&(frame, total)) if frame == seg.base.frame => total,
            _ => return MergeOutcome::Refused(BaseNotKept),
        };
        if self.final_total.saturating_sub(total) > self.cfg.history_budget_bytes {
            return MergeOutcome::Refused(HistoryBudget);
        }
        self.merged.insert(id, (sh, cut.at.frame));
        self.merged_segments.insert(sh, id);
        MergeOutcome::Accepted
    }

    /// The voters the next epoch would have with `changes`, and without `less` too if given.
    fn voters_after(&self, changes: &Changes, less: Option<MemberKey>) -> usize {
        let votes = |k: &MemberKey| match changes.voters.get(k) {
            Some((_, v)) => *v,
            None => !self.cfg.non_voters.contains(k),
        };
        let kept = self
            .cfg
            .members
            .iter()
            .filter(|k| !changes.leaves.contains_key(k) && Some(**k) != less && votes(k))
            .count();
        kept + changes.admits.keys().filter(|k| Some(**k) != less).count()
    }

    /// A `Voter{key, votes}` by `e`'s author, a member (S3 v1.16; agreement.md 8, "Non-voters"): `Ok(true)` if it
    /// takes effect at this epoch's end, `Ok(false)` if it is counted in the demotion tally without deciding yet, or
    /// the void's reason.
    /// - A promotion is k's own only (@design-reviewer's H1 on Part 1): a voter's promotion of another would turn that
    ///   member's crash into a voter fault, so one faulty voter could stall a session within t. k signing it is the
    ///   evidence that k is alive; pe-app's dwell decides when k asks. A demotion follows `voter_rule` (ruling A).
    /// - A demotion by the tally is stale (`NoChange`) when stamped at or below k's newest final entry, and drops from
    ///   the tally once k has a final entry stamped at or after it (M1 on Part 1).
    /// - `NoChange`: `key` isn't a member, is leaving, or already votes as asked; or this epoch's end already changes
    ///   its vote (a second valid one is a no-op).
    /// - `LastMember`: the demotion would leave the next epoch with no voter.
    fn voter_change(
        &self,
        e: &SignedEntry,
        key: MemberKey,
        votes: bool,
        changes: &Changes,
        tally: &mut Tally,
    ) -> Result<bool, pe_seams::agree::VoidReason> {
        use pe_seams::agree::VoidReason;
        let author = e.entry.author;
        let author_votes = !self.cfg.non_voters.contains(&author);
        if votes && author != key {
            return Err(VoidReason::NotAuthorized);
        }
        if !self.cfg.members.contains(&key)
            || changes.leaves.contains_key(&key)
            || changes.voters.contains_key(&key)
            || self.cfg.non_voters.contains(&key) != votes
        {
            return Err(VoidReason::NoChange);
        }
        if votes {
            return Ok(true);
        }
        if self.voters_after(changes, Some(key)) == 0 {
            return Err(VoidReason::LastMember);
        }
        match self.cfg.voter_rule {
            _ if author == key => Ok(true),
            VoterRule::SelfOnly => Err(VoidReason::NotAuthorized),
            VoterRule::AnyVoter => {
                if author_votes {
                    Ok(true)
                } else {
                    Err(VoidReason::NotAuthorized)
                }
            }
            VoterRule::SelfOrTally => {
                if !author_votes {
                    return Err(VoidReason::NotAuthorized);
                }
                if tally.stale(&key, e.entry.stamp) {
                    return Err(VoidReason::NoChange);
                }
                // q of the epoch's voters, none of them k (@design-reviewer's M1 on the plan); stamped, so a vote from
                // k's old lag goes once k catches up (M1 on Part 1).
                let signed = tally.count_demote(key, author, e.entry.stamp);
                Ok(signed >= pe_seams::agree::quorum(self.cfg.voters().len()))
            }
        }
    }

    /// E, the reconfiguring cut, became final with `changes`: the epoch ends at it, and the next starts from it with the
    /// members less the leavers and with the admitted keys (agreement.md 8). The old core is kept a while to finish E's
    /// suffix with members that lag.
    /// At an epoch switch (E at `at`): what a leaver signed past E and this member took in before it switched (a
    /// member that had switched refuses it as NotMember) leaves the prediction, as it would have at a member that
    /// switched first, and its chain leaves `pred_head`, so this member's vote and timeout heads (`heads_beyond`) claim
    /// nothing a switched member can hold. No cut will ever judge such an entry, so each is void as `AfterLeave` at E:
    /// only here, where it was held and served (local: a member that never held it records nothing). Each frame that
    /// lost one is reported changed.
    fn sweep_non_members(&mut self, at: CutRef) {
        let members = &self.cfg.members;
        let mut swept: Vec<SignedEntry> = Vec::new();
        let mut frames: Vec<Frame> = Vec::new();
        for (f, v) in self.predicted.iter_mut() {
            let before = v.len();
            v.retain(|(_, e)| {
                let keep = members.contains(&e.entry.author);
                if !keep {
                    swept.push(e.clone());
                }
                keep
            });
            if v.len() != before {
                frames.push(*f);
            }
        }
        self.predicted.retain(|_, v| !v.is_empty());
        self.pred_head.retain(|k, _| members.contains(&k.author));
        self.hinted.retain(|_, (author, _, _, _)| members.contains(author));
        for e in &swept {
            self.voided(e, pe_seams::agree::VoidReason::AfterLeave, at);
        }
        for f in frames {
            self.rebuild_reporting(f, true);
        }
    }

    fn switch_epoch(&mut self, e: &Block, root: Hash, changes: Changes) {
        let old_members = self.cfg.members.clone();
        // The tally is per epoch; the world follows the silence tally's removals by `Remove{k, Departed}`, which every
        // member offers while k awaits departure (`take_protocol`; duplicates are harmless).
        self.tally = self.tally.next(e.cut.at.frame, changes.silent.iter().copied());
        self.voted.clear();
        let leavers: Vec<MemberKey> = changes.leaves.into_keys().collect();
        for k in &leavers {
            self.heard_new.remove(k);
            self.acting.remove(k);
            self.joined.remove(k);
            // Its entries past E are never judged, so its count would never come down.
            self.pending_by_author.remove(k);
        }
        let admitted_roles: Vec<(MemberKey, u32)> = changes.admits.into_iter().map(|(k, (_, r))| (k, r)).collect();
        let admitted: Vec<MemberKey> = admitted_roles.iter().map(|(k, _)| *k).collect();
        // Its entries stamped below E's frame have no effect (S3 v1.20), and the horizon counts it from E's frame until
        // its chain says more (S2 v1.15). Leavers first, so a key in both would keep its admission (not reachable: an
        // `Admit` of a current member is `NoChange`; @fable-reviewer's Low on 390fcb0e1).
        for k in &leavers {
            self.admitted_at.remove(k);
        }
        for k in &admitted {
            self.admitted_at.insert(*k, e.cut.at.frame);
        }
        self.gov = self.gov.next(&admitted_roles, &leavers);
        // Not heard acting yet: the joiner's clock starts at the next tick, and pe-app gives it `T_join` (S3 v1.20).
        self.joined.extend(admitted.iter().copied().filter(|k| *k != self.me));
        self.cfg.members.retain(|m| !leavers.contains(m));
        self.cfg.members.extend(admitted.iter().copied());
        self.cfg.members.sort();
        // The voter bit (S3 v1.16): a leaver's goes with it; an admitted key votes.
        for (k, (_, votes)) in &changes.voters {
            if *votes {
                self.cfg.non_voters.retain(|m| m != k);
            } else if !self.cfg.non_voters.contains(k) {
                self.cfg.non_voters.push(*k);
            }
        }
        let members = self.cfg.members.clone();
        self.cfg.non_voters.retain(|m| members.contains(m));
        self.cfg.non_voters.sort();
        self.former.extend(leavers.iter().copied());
        self.former.retain(|m| !admitted.contains(m));
        self.sweep_non_members(e.cut.at);
        self.start = self.core.certified_chain(e.id()).map(|chain| {
            let heads = e
                .cut
                .heads
                .iter()
                .filter_map(|h| self.log.get(&ChainKey { author: h.author, chain: h.chain }, &h.entry).cloned())
                .collect();
            let final_high = e
                .cut
                .heads
                .iter()
                .map(|h| ChainKey { author: h.author, chain: h.chain })
                .filter_map(|k| self.final_high.get(&k).map(|f| (k, *f)))
                .collect();
            codec::encode_start(&crate::epoch::EpochStart {
                epoch: self.core.epoch(),
                chain,
                members: self.cfg.members.clone(),
                gov: self.gov.clone(),
                heads,
                final_high,
                awaiting: self.tally.awaiting.iter().copied().collect(),
                non_voters: self.cfg.non_voters.clone(),
                checkpoints: self.checkpoints.iter().map(|(h, (f, t))| (*h, *f, *t)).collect(),
                total: self.final_total,
                merged: self.merged.iter().map(|(id, (seg, f))| (*id, *seg, *f)).collect(),
                landings: self.landings.for_start(),
                admitted: self.admitted_at.iter().map(|(k, f)| (*k, *f)).collect(),
            })
        });
        // Kept to serve a member that misses E once the old core is gone (agreement.md 8).
        if let Some((proposals, top)) = self.core.certified_proposals(e.id()) {
            let mut bodies = BTreeMap::new();
            let mut order = std::collections::VecDeque::new();
            let mut bytes = 0;
            for (p, b) in self.core.committed_bodies() {
                let id = p.block.id();
                order.push_back((id, p.block.height(), b));
                bytes += b;
                bodies.insert(id, p);
            }
            bodies.extend(proposals.iter().map(|p| (p.block.id(), p.clone())));
            self.retired.push_back(Retired { epoch: self.core.epoch(), proposals, top, bodies, order, bytes });
            while self.retired.len() > RETIRED_EPOCHS {
                self.retired.pop_front();
            }
            let kept: Vec<u64> = self.retired.iter().map(|r| r.epoch).collect();
            self.epoch_served.retain(|(_, e), _| kept.contains(e));
        }
        #[allow(unused_mut)]
        let mut core = Core::new(
            CoreConfig {
                line: self.cfg.line,
                members: self.cfg.voters(),
                genesis: e.cut.clone(),
                timing: self.cfg.timing,
                epoch: self.core.epoch() + 1,
            },
            self.me,
            self.now,
        );
        core.set_followers(self.cfg.non_voters.clone());
        core.set_body_cap(self.cfg.body_bytes);
        #[cfg(feature = "mutants")]
        core.set_mutation(self.cfg.mutation);
        let old = std::mem::replace(&mut self.core, core);
        self.final_block = self.core.committed().0;
        self.final_queue.clear();
        self.abstained = AbstainBook::default();
        self.old_epoch = Some(OldEpoch {
            core: old,
            members: old_members,
            until: self.now.0 + OLD_EPOCH_KEEP_NS,
            cut: e.cut.clone(),
            root,
            leavers,
            told: i64::MIN,
        });
        self.tell_leavers();
    }

    /// Tell the members that left at E that E is final here (agreement.md 8: a leaver quits once every remaining
    /// member has), every [`EPOCH_FINAL_EVERY_NS`] while the old core is kept.
    fn tell_leavers(&mut self) {
        let now = self.now.0;
        let epoch = self.core.epoch();
        if !self.cfg.members.contains(&self.me) {
            return;
        }
        let Some(old) = self.old_epoch.as_mut() else { return };
        if now.saturating_sub(old.told) < EPOCH_FINAL_EVERY_NS {
            return;
        }
        old.told = now;
        let bytes = Bytes::from(codec::encode(&Wire::EpochFinal { epoch }));
        for m in old.leavers.clone() {
            self.out.push(Outgoing { to: m, lane: Lane::Protocol, bytes: bytes.clone() });
        }
    }

    /// A joiner: tell the members that left at its E that it has started from E (see `greet`).
    fn greet_former(&mut self) {
        let now = self.now.0;
        let epoch = self.core.epoch();
        let Some((to, until, told)) = self.greet.as_mut() else { return };
        if now > *until {
            self.greet = None;
            return;
        }
        if now.saturating_sub(*told) < EPOCH_FINAL_EVERY_NS {
            return;
        }
        *told = now;
        let bytes = Bytes::from(codec::encode(&Wire::EpochFinal { epoch }));
        for m in to.clone() {
            self.out.push(Outgoing { to: m, lane: Lane::Protocol, bytes: bytes.clone() });
        }
    }

    /// A core message of a later epoch `e` from `from`, a member of this one (see `later`): keep it, and ask `from`
    /// for the certificate that ended this member's epoch.
    fn note_later(&mut self, from: PeerId, e: u64, m: core::Msg, at: HostTime) {
        if self.later.len() >= LATER_KEPT {
            self.later.pop_front();
        }
        self.later.push_back((from, e, m, at));
        let cur = self.core.epoch();
        let ask = self.epoch_asks.entry(from).or_insert((cur, at.0, 0));
        if ask.0 != cur {
            *ask = (cur, at.0, 0);
        }
        self.ask_epoch_certs(at.0);
    }

    /// Ask, of each member seen in a later epoch, for the certificate that ended this member's epoch: at once, then
    /// again after [`EPOCH_ASK_FIRST_NS`], doubling up to [`EPOCH_ASK_MAX_NS`], until this member is past it.
    fn ask_epoch_certs(&mut self, now: i64) {
        let cur = self.core.epoch();
        self.epoch_asks.retain(|_, (e, _, _)| *e == cur);
        let bytes = Bytes::from(codec::encode(&Wire::FetchEpochCert { epoch: cur }));
        for (m, (_, next, gap)) in self.epoch_asks.iter_mut() {
            if now >= *next {
                *gap = (*gap * 2).clamp(EPOCH_ASK_FIRST_NS, EPOCH_ASK_MAX_NS);
                *next = now.saturating_add(*gap);
                self.out.push(Outgoing { to: *m, lane: Lane::Protocol, bytes: bytes.clone() });
            }
        }
    }

    /// Replay the kept core messages of the epoch this member has now reached; drop those of earlier ones.
    fn replay_later(&mut self) {
        let cur = self.core.epoch();
        if !self.later.iter().any(|(_, e, _, _)| *e <= cur) {
            return;
        }
        let (due, keep): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.later).into_iter().partition(|(_, e, _, _)| *e <= cur);
        self.later = keep.into();
        for (from, e, m, at) in due {
            if e == cur && self.cfg.members.contains(&from) {
                let _ = self.core.receive(from, m, at, self.verifier.as_ref());
            }
        }
        // Members still ahead (several epochs missed): ask them for the certificate ending this epoch too.
        let now = self.now.0;
        let ahead: Vec<PeerId> =
            self.later.iter().map(|(f, _, _, _)| *f).filter(|f| self.cfg.members.contains(f)).collect();
        for f in ahead {
            let ask = self.epoch_asks.entry(f).or_insert((cur, now, 0));
            if ask.0 != cur {
                *ask = (cur, now, 0);
            }
        }
    }

    /// The certificate that ended `epoch`, as this member serves it (tests).
    #[cfg(test)]
    pub(crate) fn retired_cert(&self, epoch: u64) -> Option<(Vec<core::Proposal>, Qc)> {
        self.retired.iter().find(|r| r.epoch == epoch).map(|r| (r.proposals.clone(), r.top.clone()))
    }

    /// An epoch certificate for this member's own epoch (agreement.md 8: it missed the reconfiguring cut E): check it
    /// against the epoch's members, then take it into the core, which commits E by the two-chain rule and fetches the
    /// ancestors this member lacks. E's entries come by fetch as any final cut's, and the switch to the next epoch is
    /// this member's own, from E's changes. A certificate for another epoch is stale or early: dropped.
    fn take_epoch_cert(
        &mut self,
        from: PeerId,
        epoch: u64,
        proposals: Vec<core::Proposal>,
        top: Qc,
        at: HostTime,
    ) -> Result<(), Fault> {
        if epoch != self.core.epoch() {
            return Ok(());
        }
        let mut members = self.cfg.members.clone();
        members.sort();
        members.dedup();
        let chain = crate::epoch::chain_of(&proposals, &top);
        if let Err(why) =
            crate::epoch::verify_certificate(&chain, self.cfg.line, epoch, &members, self.verifier.as_ref())
        {
            return Err(self.fault(from, None, FaultKind::Protocol, format!("an epoch certificate refused: {why}")));
        }
        match self.core.adopt(proposals, &top, at, self.verifier.as_ref()) {
            Ok(()) => Ok(()),
            Err(f) => Err(self.fault(from, None, fault_kind(&f), format!("an epoch certificate refused: {f:?}"))),
        }
    }

    /// The previous epoch's core, while kept: time it out, propose and vote suffix cuts (E's frame and heads, with
    /// E's root), and send what it says to the old members.
    /// One byte budget for committed bodies (@fable-reviewer): the ended epochs' are dropped oldest first while they and
    /// the current core's exceed `body_bytes` ([`core::BODY_BYTES`] by default). An ended epoch's certificate and E's
    /// suffix stay.
    fn trim_retired(&mut self) {
        let mut total = self.core.body_bytes() + self.retired.iter().map(|r| r.bytes).sum::<usize>();
        for r in self.retired.iter_mut() {
            while total > self.cfg.body_bytes {
                let Some((id, _, b)) = r.order.pop_front() else { break };
                if !r.proposals.iter().any(|p| p.block.id() == id) {
                    r.bodies.remove(&id);
                }
                r.bytes -= b;
                total -= b;
            }
        }
    }

    fn tick_old_epoch(&mut self) {
        let now = self.now;
        let Some(old) = self.old_epoch.as_mut() else { return };
        if now.0 > old.until {
            self.old_epoch = None;
            return;
        }
        self.tell_leavers();
        let Some(old) = self.old_epoch.as_mut() else { return };
        old.core.tick(now, self.signer.as_ref());
        if let Some(lead) = old.core.lead()
            && now >= lead.not_before
        {
            let cut = Cut {
                at: CutRef { line: old.cut.at.line, height: lead.parent.height() + 1, frame: old.cut.at.frame },
                heads: old.cut.heads.clone(),
            };
            old.core.propose(cut, now, self.signer.as_ref(), self.verifier.as_ref());
        }
        let suffix = old
            .core
            .votable()
            .filter(|p| p.block.cut.at.frame == old.cut.at.frame && p.block.cut.heads == old.cut.heads)
            .map(|p| p.block.id());
        if let Some(id) = suffix {
            old.core.vote(id, old.root, SelfTest::NotRun, Vec::new(), now, self.signer.as_ref());
        }
        let epoch = old.core.epoch();
        let members = old.members.clone();
        let out = old.core.take_out();
        let _ = old.core.take_events();
        for (to, msg) in out {
            let w = if epoch == 0 { Wire::Core(msg) } else { Wire::Epoch(epoch, msg) };
            let bytes = Bytes::from(codec::encode(&w));
            match to {
                To::All => {
                    for m in members.iter().filter(|m| **m != self.me) {
                        self.out.push(Outgoing { to: *m, lane: Lane::Protocol, bytes: bytes.clone() });
                    }
                }
                To::One(k) => self.out.push(Outgoing { to: k, lane: Lane::Protocol, bytes }),
            }
        }
    }

    /// E, the epoch's reconfiguring cut, if `cut`'s ancestry from the final cut (itself included) has one: the first
    /// block that makes a membership change (a `Leave` or an `Admit`) effective. Its descendants in this epoch must be
    /// suffix cuts.
    fn reconfig_of(&self, cut: &Cut) -> Result<Option<Cut>, Vec<EntryRef>> {
        let Some((chain, ids)) = self.ancestry_ids(cut) else { return Ok(None) };
        let at = self.fold(&chain, &ids)?;
        Ok(at.map(|i| chain[i].cut.clone()))
    }

    /// A final cut at `cut` voided `e`: report it, and keep the reason for `void_reason`.
    fn voided(&mut self, e: &SignedEntry, reason: pe_seams::agree::VoidReason, cut: CutRef) {
        self.void_reasons.insert(e.id(), (e.entry.stamp, reason));
        self.events.push(AgreeEvent::Voided { entry: e.id(), author: e.entry.author, reason, cut });
    }

    fn trim(&mut self) {
        let window = (self.cfg.keep_s * self.rate_hz as f64).ceil() as u64;
        let cap = Frame(self.final_frame().0.saturating_sub(window));
        let pin = self.pin_floor();
        let mut to = self.keep_cv.max(cap).min(self.final_frame());
        if let Some(p) = pin {
            to = to.min(p);
        }
        // The replica's tail (S2 v1.15) pins down to the time cap only.
        let tail = self.keep_tail.map(|t| t.max(cap));
        if let Some(t) = tail {
            to = to.min(t);
        }
        if let Some(spill) = &self.spill {
            // The log covers every frame trimmed from here on, empty ones too (L2 on d8f524ae0).
            spill.borrow_mut().start(self.kept_from);
        }
        // The first frame left in memory for want of this tick's allowance.
        let mut stopped = None;
        loop {
            let first = self.final_by_frame.keys().next().copied();
            match first {
                Some(f) if f < to => {}
                Some(f)
                    if self.final_bytes > self.cfg.keep_bytes && f < self.keep_floor && tail.is_none_or(|t| f < t) =>
                {
                    if pin.is_some_and(|p| f >= p) {
                        // Kept over the cap (ruling C): the merge window bounds how long.
                        self.pinned_over_cap += 1;
                        break;
                    }
                    to = Frame(f.0 + 1)
                }
                _ => break,
            }
            let f = first.expect("matched above");
            if self.trim_budget == 0 {
                stopped = Some(f);
                break;
            }
            // Not below the node's start frame: no spill reads there (a joiner's starts at E), so it goes to the hold.
            if f >= self.started_at
                && let (Some(v), Some(spill)) = (self.final_by_frame.get(&f), &self.spill)
            {
                // On disk before it leaves memory (P2-8): a re-run below `kept_from` reads it back.
                spill.borrow_mut().append(f, v);
            }
            // No spill read covers it afterwards: held for the replica's next note (S2 v1.28).
            let covered = f >= self.started_at && self.spill.as_ref().is_some_and(|s| s.borrow().covers(f));
            if let Some(v) = self.final_by_frame.remove(&f) {
                self.final_bytes = self.final_bytes.saturating_sub(v.iter().map(entry_bytes).sum());
                for e in &v {
                    self.final_at.remove(&place_of(e));
                }
                self.trim_budget = self.trim_budget.saturating_sub(v.len().max(1));
                if !covered {
                    self.hold_below(f, v);
                }
            }
            self.view_by_frame.remove(&f);
        }
        // Stopped by the allowance: frames from the first one left are still served from memory.
        let to = match stopped {
            Some(f) => to.min(f),
            None => to,
        };
        self.trim_pending = stopped.is_some();
        if to > self.kept_from {
            self.kept_from = to;
            self.late_low.retain(|_, (f, _)| *f >= to);
            let stale: Vec<Frame> = self.view_by_frame.range(..to).map(|(f, _)| *f).collect();
            for f in stale {
                self.view_by_frame.remove(&f);
            }
            self.prune_by_seq();
            self.void_reasons.retain(|_, (stamp, _)| *stamp >= to);
        }
    }

    /// Drop the range index's rows for final entries stamped below the kept frames (@design-reviewer's Low 2). Each
    /// chain's prefix only, so the index stays a contiguous run of a chain's tail; the log itself is not pruned yet
    /// (spec 5). Only final ones, at or below the chain's head in this member's final cut: since P2-1 nothing is late,
    /// so an entry not final yet is asked for by range however old its stamp (an honest member back from a long dark
    /// spell), and an index without it would answer from a higher seq, so the hole would never fill (P2-4's honest
    /// flush stalled for good that way).
    fn prune_by_seq(&mut self) {
        let to = self.kept_from;
        for (key, m) in self.by_seq.iter_mut() {
            let i = self.final_heads.heads.binary_search_by(|h| h.chain.cmp(&key.chain)).ok();
            let final_seq =
                i.map(|i| self.final_heads.heads[i]).filter(|h| h.author == key.author).map_or(0, |h| h.seq);
            while let Some((&seq, id)) = m.iter().next() {
                if seq > final_seq || self.log.get(key, id).is_some_and(|e| e.entry.stamp >= to) {
                    break;
                }
                m.remove(&seq);
            }
        }
        self.by_seq.retain(|_, m| !m.is_empty());
        self.rate_anchor.retain(|k, _| self.by_seq.contains_key(k));
    }

    // ---- the core's output ----

    fn pump(&mut self) {
        let epoch = self.core.epoch();
        for (to, msg) in self.core.take_out() {
            let w = if epoch == 0 { Wire::Core(msg) } else { Wire::Epoch(epoch, msg) };
            match to {
                To::All => self.send_all(Lane::Protocol, &w, &[]),
                To::One(k) => {
                    self.out.push(Outgoing { to: k, lane: Lane::Protocol, bytes: Bytes::from(codec::encode(&w)) })
                }
            }
        }
        for e in self.core.take_events() {
            match e {
                CoreEvent::Proposed { block, proposer } => {
                    if let Some(cut) = self.core.cut_ref(&block) {
                        self.events.push(AgreeEvent::Proposed { cut, proposer });
                    }
                }
                CoreEvent::Final { block, qc } => {
                    // A suffix cut (its parent's frame and heads) is never reported: the epoch's final log ends at E.
                    let parent = self.core.block(&block.parent).map(|p| p.cut.clone());
                    if parent.is_some_and(|p| p.at.frame == block.cut.at.frame && p.heads == block.cut.heads) {
                        continue;
                    }
                    self.events.push(AgreeEvent::CutFinal {
                        cut: block.cut.at,
                        root: qc.root,
                        voters: qc.votes.iter().map(|v| v.0).collect(),
                    });
                    self.final_queue.push((block, qc));
                }
                CoreEvent::RootSplit { block, roots } => {
                    if let Some(cut) = self.core.cut_ref(&block) {
                        self.events.push(AgreeEvent::RootSplit { cut, roots });
                    }
                }
                CoreEvent::Conflict { block } => {
                    self.events.push(AgreeEvent::Fault(Fault {
                        from: self.me,
                        author: None,
                        kind: FaultKind::Protocol,
                        detail: format!("conflicting final block {:?}: more than t faulty", block),
                    }));
                }
                CoreEvent::Equivocation { member, view } => {
                    self.events.push(AgreeEvent::Fault(Fault {
                        from: member,
                        author: Some(member),
                        kind: FaultKind::Equivocation,
                        detail: format!("two messages in view {view}"),
                    }));
                }
                CoreEvent::VerdictEquivocation { member, cut } => {
                    self.events.push(AgreeEvent::Fault(Fault {
                        from: member,
                        author: Some(member),
                        kind: FaultKind::Equivocation,
                        detail: format!("two self-test verdicts for the split at height {}", cut.height),
                    }));
                }
                CoreEvent::CannotCatchUp => self.events.push(AgreeEvent::CannotCatchUp),
            }
        }
        self.finalize();
        self.ask();
    }

    fn cast(&mut self, cut: &CutRef, root: Hash, self_test: SelfTest) -> VoteResult {
        // The current view's proposal for this cut, if this member may still vote for it; else a revote of the cut its
        // latest vote went to (the new root counts from the next view; the verdict went out as a report).
        let id = match self.candidate() {
            Some((p, Check::Ok)) if p.block.cut.at == *cut && !self.held(cut.frame) => p.block.id(),
            _ if self.core.last_vote_on(cut) => return VoteResult::AlreadyVotedThisView,
            _ => return VoteResult::NotVotable,
        };
        let heads = self.heads_beyond(cut);
        if self.core.vote(id, root, self_test, heads, self.now, self.signer.as_ref()).is_some() {
            self.events.push(AgreeEvent::Voted { cut: *cut, root, self_test });
            VoteResult::Voted
        } else {
            VoteResult::NotVotable
        }
    }

    /// The proposal the core allows a vote for, with the node's check of its cut; none while this member abstains
    /// from it (the outage rule).
    fn candidate(&self) -> Option<(&core::Proposal, Check)> {
        let (p, c) = self.checked_candidate()?;
        if matches!(c, Check::Ok) && self.abstains(p).is_some() {
            return None;
        }
        Some((p, c))
    }

    /// The own entry's seq this member abstains from `p` for (agreement.md 3, coordinator): the lowest
    /// one the cut omits, stamped at or above the parent's frame and below the cut's, while its bound allows
    /// ([`AbstainBook`]).
    fn abstains(&self, p: &core::Proposal) -> Option<u64> {
        if self.core.mutated(Mutation::NoAbstention) {
            return None;
        }
        let parent = self.core.block(&p.block.parent)?;
        let seq = self.omitted_own(&parent.cut, &p.block.cut).first().map(|e| e.entry.seq)?;
        self.abstained.abstains(seq, p.block.view).then_some(seq)
    }

    /// This member's own entries `cut` omits, stamped at or above `parent`'s frame and below `cut`'s, oldest first
    /// (at most [`ABSTAIN_PUSH`]). An own chain's stamps never fall, so they are the first ones above the cut's head.
    fn omitted_own(&self, parent: &Cut, cut: &Cut) -> Vec<SignedEntry> {
        let Some((key, _, _)) = self.my_head else { return Vec::new() };
        let from = cut.heads.iter().find(|h| h.chain == key.chain && h.author == key.author).map_or(0, |h| h.seq);
        let Some(seqs) = self.by_seq.get(&key) else { return Vec::new() };
        let mut out = Vec::new();
        for id in seqs.range(from.saturating_add(1)..).map(|(_, id)| id) {
            let Some(e) = self.log.get(&key, id) else { break };
            if e.entry.stamp >= cut.at.frame || out.len() >= ABSTAIN_PUSH {
                break;
            }
            if e.entry.stamp >= parent.at.frame {
                out.push(e.clone());
            }
        }
        out
    }

    /// Record an abstention from the current proposal, if this member abstains from it: time out its view at once,
    /// carrying this member's heads, and push the omitted entries (lost in the outage, or still in flight).
    fn note_abstention(&mut self) {
        let Some((p, Check::Ok)) = self.checked_candidate() else { return };
        let Some(seq) = self.abstains(p) else { return };
        let view = p.block.view;
        let parent = self.core.block(&p.block.parent).map(|b| b.cut.clone());
        let cut = p.block.cut.clone();
        if !self.abstained.note(seq, view) {
            return;
        }
        self.abstentions += 1;
        if view == self.core.view() {
            self.core.abstain();
        }
        let push = parent.map(|parent| self.omitted_own(&parent, &cut)).unwrap_or_default();
        if !push.is_empty() {
            self.send_all(Lane::Action, &Wire::Entries(within_msg_bytes(push)), &[]);
        }
    }

    /// The proposal the core allows a vote for, with the node's check of its cut (before the outage rule).
    ///
    /// The check walks every entry from the final cut to the cut. It runs for each message received (the outage rule
    /// and the pinned re-cast ask for it) and a few times a tick, so a member that votes late, because its replica steps
    /// behind or it is back from a long dark, would pay for its whole finality lag each time (M1 redo F4; about 20 ms a
    /// walk and 2,000 walks a tick after a 5-minute absence). So an answer is kept while the epoch and the final block
    /// stay the same:
    /// - an `Ok`, or a reject other than `FrameInFuture` (which the present can lift), for the same proposal: arriving
    ///   entries can't change it;
    /// - a `Missing`, while any entry it names is still absent, for the same proposal or one descending from it
    ///   ([`Node::missing_carries`]): the cut needs every named entry (the walk names, per chain segment, the first one
    ///   it can't find going back from the head), so it can't be `Ok` without them. Each arrival strikes its name
    ///   ([`Node::insert_checked`]), so the answer names a shrinking set; once every name has arrived, the cut is
    ///   checked afresh, which may name the next gap down a segment. A kept `Missing` can hide a reject: if some named
    ///   entries arrive and a fresh walk would now refuse the cut, this member answers `Missing` until the rest arrive or
    ///   the proposal moves to another branch. That only delays a refusal; nothing unchecked is voted for, since a vote
    ///   needs an `Ok`.
    ///
    /// `None` is checked again each time: before the walk it is cheap (no parent block or no present yet), and after it
    /// (the fold answering an empty error) a certified chain doesn't link, which takes more than t faulty voters.
    /// A kept `Ok` assumes the present never moves back past the frame tolerance: pe-net's clock is steered gradually,
    /// and the cut was checked once at an honest present (@chunks-reviewer's note on 02bdd909).
    fn checked_candidate(&self) -> Option<(&core::Proposal, Check)> {
        let p = self.core.votable()?;
        let key = (self.core.epoch(), self.final_block, p.block.id());
        let carries =
            self.check_cache.borrow().as_ref().is_some_and(|m| !m.absent.is_empty() && self.missing_carries(m, p));
        if let Some(m) = self.check_cache.borrow_mut().as_mut() {
            if carries && let Check::Missing(ids) = &m.check {
                if m.absent.len() < ids.len() {
                    m.check = Check::Missing(ids.iter().filter(|id| m.absent.contains(id)).copied().collect());
                }
                (m.key, m.height) = (key, p.block.height());
                return Some((p, m.check.clone()));
            }
            if m.key == key && !matches!(m.check, Check::Missing(_)) {
                return Some((p, m.check.clone()));
            }
        }
        let (p, c) = self.check_candidate(p)?;
        let absent = match &c {
            Check::Ok => HashSet::new(),
            Check::Reject(r) if *r != cuts::Reject::FrameInFuture => HashSet::new(),
            Check::Missing(ids) if !ids.is_empty() => ids.iter().copied().collect(),
            _ => return Some((p, c)),
        };
        *self.check_cache.borrow_mut() =
            Some(CheckMemo { key, height: p.block.height(), check: c.clone(), absent, walked: self.now });
        Some((p, c))
    }

    /// Whether the `Missing` kept in `m` is for the votable proposal `p` or one of its ancestors, with the same epoch and
    /// final block. A descendant's check walks every block from the final cut to its cut, the kept proposal's
    /// included, so it needs every entry the kept one named: while one is absent, `p` can't be `Ok` either. (A returner
    /// takes in a run of new proposals as it catches up: checked afresh, each would walk its whole lag again.)
    fn missing_carries(&self, m: &CheckMemo, p: &core::Proposal) -> bool {
        if !matches!(m.check, Check::Missing(_)) || m.key.0 != self.core.epoch() || m.key.1 != self.final_block {
            return false;
        }
        let mut x = p.block.id();
        loop {
            if x == m.key.2 {
                return true;
            }
            let Some(b) = self.core.block(&x) else { return false };
            if b.height() <= m.height {
                return false;
            }
            x = b.parent;
        }
    }

    /// Whether `receive`'s per-message abstention and re-cast may take the votable proposal as not `Ok` with no walk and no
    /// copy of the names: a `Missing` kept for it or an ancestor ([`Node::missing_carries`]) that still names an
    /// absent entry, or any `Missing` walked since this tick began. The second bounds a returner's walks on this path
    /// to one a tick: as it catches up, each message can bring the one entry the last walk named, or move its final
    /// block (which ends a carry), and each walk costs its whole lag (about 56 walks a tick after a 5-minute absence,
    /// each about 17 ms). Both callers act only on `Ok`, so this only puts off an abstention or a re-cast on a proposal
    /// that became `Ok` within the tick to the tick's own call, which checks afresh; the vote is never gated.
    fn kept_missing(&self) -> bool {
        let Some(p) = self.core.votable() else { return false };
        self.check_cache.borrow().as_ref().is_some_and(|m| {
            let walked_now = m.walked == self.now && matches!(m.check, Check::Missing(_));
            walked_now || (!m.absent.is_empty() && self.missing_carries(m, p))
        })
    }

    /// [`Node::checked_candidate`]'s check of the votable proposal `p`, done afresh.
    fn check_candidate<'a>(&self, p: &'a core::Proposal) -> Option<(&'a core::Proposal, Check)> {
        self.candidate_checks.set(self.candidate_checks.get() + 1);
        let parent = self.core.block(&p.block.parent)?;
        let present = self.present?;
        if self.core.mutated(Mutation::AcceptProposalUnchecked) {
            return Some((p, Check::Ok));
        }
        // Past the epoch's reconfiguring cut E, only a suffix cut: E's frame and heads (agreement.md 8).
        match self.reconfig_of(&parent.cut) {
            Ok(Some(e)) => {
                let suffix = p.block.cut.at.frame == e.at.frame
                    && p.block.cut.heads == e.heads
                    && p.block.cut.at.height == parent.cut.at.height + 1;
                return Some((p, if suffix { Check::Ok } else { Check::Reject(cuts::Reject::AfterReconfig) }));
            }
            Err(missing) if !missing.is_empty() => return Some((p, Check::Missing(missing))),
            _ => {}
        }
        let mut c = if !p.block.cut.at.frame.0.is_multiple_of(self.cfg.cut_every(self.rate_hz)) {
            Check::Reject(cuts::Reject::OffGrid)
        } else {
            cuts::check(&self.log, &parent.cut, &p.block.cut, present, self.tolerance_frames(), &self.cfg.members)
        };
        // The d1 rule counts from the previous final cut, not the parent: every entry the cut's uncommitted ancestry
        // includes must be held too, or the root can't be the final log's (the pipelined-void fix).
        if matches!(c, Check::Ok) {
            let (chain, ids) = self.ancestry_ids(&p.block.cut)?;
            if let Err(missing) = self.fold(&chain, &ids) {
                if missing.is_empty() {
                    return None;
                }
                c = Check::Missing(missing);
            }
        }
        if self.core.mutated(Mutation::VoteWithoutChainValidation) && matches!(c, Check::Missing(_)) {
            return Some((p, Check::Ok));
        }
        Some((p, c))
    }

    /// This member's linked chain heads beyond its final cut (for its timeouts).
    fn heads_beyond_final(&self) -> Vec<pe_seams::ChainHead> {
        let fin = &self.final_heads;
        let mut out: Vec<pe_seams::ChainHead> = self
            .pred_head
            .iter()
            .filter(|(k, (seq, _))| {
                let i = fin.heads.binary_search_by(|h| h.chain.cmp(&k.chain)).ok();
                i.map(|i| fin.heads[i]).filter(|h| h.author == k.author).is_none_or(|h| h.seq < *seq)
            })
            .map(|(k, (seq, id))| pe_seams::ChainHead { chain: k.chain, author: k.author, seq: *seq, entry: *id })
            .collect();
        out.sort();
        out.truncate(crate::codec::MAX_HEADS);
        out
    }

    /// A joiner whose replica has stepped to E has imported (see `importing`): from now on it samples, and each peer's
    /// entries stamped before the present are its import's backlog, as after an outage. The mark brings no outage
    /// allowance: those entries take tokens as before. A driver that never reports its stepped frame counts as
    /// imported at its first tick.
    fn end_import(&mut self) {
        let Some(p) = self.present.filter(|_| self.importing) else { return };
        let e = self.cfg.genesis.at.frame;
        if self.own_stepped().is_none_or(|s| s < e) {
            return;
        }
        self.importing = false;
        for m in self.cfg.members.iter().filter(|m| **m != self.me) {
            let mark = self.outage_mark.entry(*m).or_insert(p);
            *mark = (*mark).max(p);
        }
    }

    /// This member's stepped frame as `Progress` reports it: the driver's, or the present if the driver never says.
    fn own_stepped(&self) -> Option<Frame> {
        self.stepped.or(self.present)
    }

    /// (v0.1.3 P2-3) The lowest frame this member will stamp an entry at from now on: its current chain's last stamp, or
    /// the highest frame its driver said it stepped to (S3 v1.22: the driver never stamps below that), or its admission
    /// frame (the line's first frame if it has none). Never back.
    pub(crate) fn own_next(&self) -> Frame {
        let last = self.my_head.and_then(|(k, _, id)| self.log.get(&k, &id)).map(|e| e.entry.stamp);
        let floor = self.admitted_at.get(&self.me).copied().unwrap_or(self.cfg.genesis.at.frame);
        [last, self.stepped].into_iter().flatten().fold(floor, Frame::max)
    }

    /// (v0.1.3 P2-3) This member's head announcement, signed now.
    fn own_heads(&self) -> codec::Heads {
        let mut chains: Vec<pe_seams::ChainHead> = self
            .pred_head
            .iter()
            .filter(|(k, _)| k.author == self.me)
            .map(|(k, (seq, id))| pe_seams::ChainHead { chain: k.chain, author: self.me, seq: *seq, entry: *id })
            .collect();
        // The current chain's head as signed (@engine-architect's L1): never below an entry this member stamped, or a
        // receiver held through a lower head would let its horizon pass entries stamped below `next`.
        if let Some((k, seq, id)) = self.my_head {
            match chains.iter_mut().find(|c| c.chain == k.chain) {
                Some(c) if c.seq < seq => (c.seq, c.entry) = (seq, id),
                Some(_) => {}
                None => chains.push(pe_seams::ChainHead { chain: k.chain, author: self.me, seq, entry: id }),
            }
        }
        // The current chain first, then the longest: a member past `MAX_ANN_CHAINS` chains names its latest.
        let cur = self.my_head.map(|(k, _, _)| k.chain);
        chains.sort_by_key(|c| (Some(c.chain) != cur, std::cmp::Reverse(c.seq)));
        chains.truncate(codec::MAX_ANN_CHAINS);
        chains.sort();
        let mut h = codec::Heads { author: self.me, next: self.own_next(), chains, sig: pe_seams::Signature([0; 64]) };
        h.sig = self.signer.sign(&codec::heads_signing_bytes(self.cfg.line, &h));
        h
    }

    /// (M2 F5 B; design note 6.1 step 2) The signed head announcements this member can pass to a joiner, to pick its
    /// donor by ([`crate::donor`]): each other member's latest, as its author signed it, and this member's own, signed
    /// now. A joiner isn't a member, so no announcement reaches it otherwise.
    pub fn announcements(&self) -> Vec<codec::Heads> {
        let mut all: Vec<codec::Heads> = self
            .announced
            .iter()
            .filter_map(|(author, (next, chains, _))| {
                let sig = *self.announced_sigs.get(author)?;
                Some(codec::Heads { author: *author, next: *next, chains: chains.clone(), sig })
            })
            .collect();
        all.push(self.own_heads());
        all
    }

    /// (v0.1.3 P2-3) Send this member's head announcement: to `to`, or to every other member (the timer's).
    fn send_heads(&mut self, to: Option<MemberKey>) {
        let w = Wire::Heads(self.own_heads());
        match to {
            Some(m) => {
                let bytes = Bytes::from(codec::encode(&w));
                self.out.push(Outgoing { to: m, lane: Lane::Protocol, bytes });
            }
            None => {
                self.heads_sent = Some(self.now.0);
                self.send_all(Lane::Protocol, &w, &[]);
            }
        }
    }

    /// (v0.1.3 P2-3) A head announcement: only from its author, a member, signed, and never behind the author's last
    /// (its next-stamp frame never goes back). Its heads count as known seqs for the range refetch, so a lost tail is
    /// fetched and asked again until it fills; with them held, the author's chains no longer hold the horizon below
    /// its next-stamp frame.
    fn take_heads(&mut self, from: PeerId, h: codec::Heads, at: HostTime) -> Result<(), Fault> {
        if h.author != from || self.relaying.is_some() {
            let detail = "a head announcement not from its author".to_string();
            return Err(self.fault(from, Some(h.author), FaultKind::Protocol, detail));
        }
        if h.author == self.me || !self.cfg.members.contains(&h.author) {
            return Ok(());
        }
        if let Some((next, _, when)) = self.announced.get(&h.author)
            && (h.next < *next || at.0.saturating_sub(when.0) < HEADS_MIN_NS)
        {
            return Ok(());
        }
        if !self.verifier.verify(&h.author, &codec::heads_signing_bytes(self.cfg.line, &h), &h.sig) {
            return Err(self.fault(from, Some(h.author), FaultKind::BadSignature, "a head announcement".into()));
        }
        // The signed next-stamp frame is kept as is, so the never-back check compares signed values. An honest one may
        // be a stamp lead (up to 3 s) past this member's present, so it is no fault: the horizon clamps it where it
        // counts it, at the present plus the frame tolerance, as `Progress` is clamped, so one lie moves the horizon no
        // further than that (@fable-reviewer and @engine-architect on e69000341).
        self.announced_sigs.insert(h.author, h.sig);
        self.announced.insert(h.author, (h.next, h.chains, at));
        Ok(())
    }

    /// (M2 F1) A frame signature: only from its signer, a member of this epoch, on the signature grid within the window,
    /// within its sender's budget, and signed. A bad signature is a fault, as for a head announcement; anything else
    /// that doesn't count is ignored ([`crate::sigs`]).
    fn take_frame_sig(&mut self, from: PeerId, f: crate::sigs::FrameSig, at: HostTime) -> Result<(), Fault> {
        if f.signer != from || self.relaying.is_some() {
            let detail = "a frame signature not from its signer".to_string();
            return Err(self.fault(from, Some(f.signer), FaultKind::Protocol, detail));
        }
        if f.signer == self.me || !self.cfg.members.contains(&f.signer) {
            return Ok(());
        }
        let present = self.sig_present();
        if !self.sigs.in_window(f.frame, present) {
            return Ok(());
        }
        // The budget before the check (@fable-reviewer's M1): the sender is the signer, so nobody spends another
        // member's budget, and past it nothing costs this member a signature check.
        if !self.sigs.charge(f.signer, at.0) {
            return Ok(());
        }
        if !self.verifier.verify(&f.signer, &codec::frame_sig_signing_bytes(self.cfg.line, &f), &f.sig) {
            return Err(self.fault(from, Some(f.signer), FaultKind::BadSignature, "a frame signature".into()));
        }
        self.sigs.take(&f, present);
        Ok(())
    }

    /// The present frame the frame signatures' window counts from: the world clock's, else the frame the replica has
    /// stepped to.
    fn sig_present(&self) -> Frame {
        self.present.or(self.stepped).unwrap_or(self.cfg.genesis.at.frame)
    }

    /// (M2 F1) The durable start counter this member's frame signatures carry in their revisions: the driver raises
    /// it at each start and keeps it durable, so a restarted member never signs two roots under one revision (design
    /// note 2.3, engine-architect's L5). 0 until set.
    pub fn set_sig_boot(&mut self, boot: u32) {
        self.sigs.set_boot(boot);
    }

    /// (M2 F1; @api-eng's first call, for F5's donor) This member's frame signature of `point`, for one asker: signed
    /// now, or the one given before for the same frame, digest and root, identical. Not sent, not kept among the shared
    /// signatures and not compared; the caller sends it with the state it serves. `point.frame` may be off the grid.
    pub fn sign_on_demand(&mut self, point: pe_seams::SigPoint) -> crate::sigs::FrameSig {
        let (revision, _) = self.sigs.on_demand(point);
        let mut f = crate::sigs::FrameSig {
            signer: self.me,
            frame: point.frame,
            digest: point.digest,
            root: point.root,
            revision,
            sig: pe_seams::Signature([0; 64]),
        };
        f.sig = self.signer.sign(&codec::frame_sig_signing_bytes(self.cfg.line, &f));
        f
    }

    /// The seq `key`'s author last announced for that chain (0 if none).
    fn announced_seq(&self, key: &ChainKey) -> u64 {
        self.announced
            .get(&key.author)
            .and_then(|(_, cs, _)| cs.iter().find(|c| c.chain == key.chain))
            .map_or(0, |c| c.seq)
    }

    /// Send this member's `Progress` once a cut interval (F3 S2): its stepped frame and its linked heads beyond its
    /// final cut, to every other member of its epoch.
    fn send_progress(&mut self) {
        let now = self.now.0;
        if self.progress_sent.is_some_and(|t| now.saturating_sub(t) < self.cfg.timing.cadence_ns) {
            return;
        }
        let Some(stepped) = self.own_stepped() else { return };
        self.progress_sent = Some(now);
        let heads = self.heads_beyond_final();
        let holds = self.packages.held_ids(MAX_HOLDS);
        self.send_all(Lane::Protocol, &Wire::Progress { stepped, heads, holds }, &[]);
    }

    /// A member's `Progress`: keep its stepped frame, and take its head on this member's own chain as an
    /// acknowledgement, as a vote's are (the backlog's acks, F3 S2). A stepped frame never moves back.
    fn take_progress(&mut self, from: MemberKey, stepped: Frame, heads: Vec<pe_seams::ChainHead>, at: HostTime) {
        if from == self.me || !self.cfg.members.contains(&from) {
            return;
        }
        let mine = self.my_head.map(|(k, _, _)| k);
        for h in &heads {
            if Some(ChainKey { author: h.author, chain: h.chain }) == mine {
                let a = self.acked.entry(from).or_default();
                if h.seq > *a {
                    *a = h.seq;
                    self.sample_ack_delay(from, h.seq, at.0);
                }
            }
        }
        // No member can have stepped past this member's present plus the frame tolerance (a cut beyond that isn't
        // votable here anyway), so a report above it is clamped there: a wild one (a bug, u64::MAX) would otherwise
        // stay, since reports never move back (@chunks-reviewer's low note on 53d11e39). Before this member has a
        // present there is nothing to clamp to, so the report is dropped: Progress repeats every cadence.
        let Some(p) = self.present else { return };
        let stepped = stepped.min(Frame(p.0.saturating_add(self.tolerance_frames())));
        let before = self.progress.get(&from).copied();
        let s = self.progress.entry(from).or_insert(stepped);
        *s = (*s).max(stepped);
        // (S3 v1.17, the coordinator's ruling on case 1) A non-voter in package mode signs no chain entries and no
        // votes, so its sign of life is its Progress: one whose frame advances, on k's own link (`from` is the link's
        // authenticated peer; Progress is never relayed), moves k's silence clock here. This member then signs no
        // `Remove{k, Silent}` while k is heard so; once it stops, `silence_s` applies as for anyone. Voter side only:
        // the tally is unchanged.
        if self.cfg.non_voters.contains(&from) && before.is_some_and(|b| stepped > b) {
            let h = self.heard_new.entry(from).or_insert(p);
            *h = (*h).max(p);
            let a = self.acting.entry(from).or_insert(p);
            *a = (*a).max(p);
            self.joined.remove(&from);
        }
    }

    /// `member`'s stepped frame as its latest `Progress` reported it (after the clamp), if any.
    pub fn reported_stepped(&self, member: &MemberKey) -> Option<Frame> {
        self.progress.get(member).copied()
    }

    /// The progress cap (F3 S2): the highest frame a cut may name so that a quorum can root and vote it without
    /// waiting, the q-th highest stepped frame among the members (this one included). The q-th member, not the slowest:
    /// a healthy quorum never waits on its slowest member. None until q members have reported (this one counts).
    ///
    /// The cap is on the frame only. A second clause, below the stamp of each chain's first entry fewer than q members
    /// report holding, stalled a slow link: B's `Progress` reaches A a one-way delay late, so A's cuts fell below the
    /// B-led parent and A's views timed out (9.1 s stand-still on B -> A +1.2 s [V]). A voter that lacks an entry a cut
    /// names fetches it, as before; a solicited fetch is exempt from the pending cap.
    fn progress_cap(&self) -> Option<Frame> {
        if self.core.mutated(Mutation::NoProgressCap) {
            return None;
        }
        let q = self.core.quorum();
        let mut stepped: Vec<Frame> = self
            .progress
            .iter()
            .filter(|(m, _)| self.cfg.members.contains(m) && !self.cfg.non_voters.contains(m) && **m != self.me)
            .map(|(_, s)| *s)
            .collect();
        // A non-voter's own stepped frame holds no cut back either (S3 v1.16).
        if self.core.voting() {
            stepped.push(self.own_stepped()?);
        }
        if q == 0 || stepped.len() < q {
            return None;
        }
        stepped.sort_unstable_by(|a, b| b.cmp(a));
        Some(stepped[q - 1])
    }

    /// The outage rule's leader side (agreement.md 3, @fable-reviewer's form in coordinator): the
    /// highest frame a cut may name, the lowest last-held stamp among other members' chains whose claimed head is
    /// ahead of what this member holds, so their backlog isn't void as late when it arrives. Each such chain is waited
    /// for once, for its claimed backlog at the author's rate plus a second, until it reaches its claim.
    ///
    /// The claim counts only as far as it is plausible (the coordinator's ruling, options 1 and 3):
    /// - one seen checked beyond a hole, up to the author's budget from the held head's stamp to the seen entry's own
    ///   signed stamp, clamped at this member's present plus the lag cap (a far-future stamp buys nothing);
    /// - one from votes only if the author itself claims it or t + 1 voters do, up to the budget from the held head's
    ///   stamp to the present plus the lag cap (the margin for an honest vote that saw the entry before it reached us).
    ///
    /// A wait that ends with the gap unfilled halves the author's next one, down to none (the halving memory), and an
    /// author found implausible is waited for no more while the flag holds (`halving_keep_s`).
    ///
    /// Far below the parent (v0.1.3, after @fable-reviewer's (b')): a chain whose held stamp is more than the lag cap
    /// (`cut_lag_cap_s`) below `parent` (the frame of the block this member's highest certificate names, which a
    /// proposal of its builds on) is waited for at most `CAP_WAIT_EXTRA_NS` from when it is first seen there. The
    /// parent already passed what the chain lacks up to it, so a long wait to link it only stalls (a member back from a
    /// long dark while a quorum went on). The halving memory counts a wait as anywhere else, once the wait itself stops
    /// holding.
    /// Within the lag cap (in flight, a slow link, a blackout of everyone, whose backlog lies above the parent) the
    /// wait is as before. Leader-local: no wire or hashed setting changes.
    ///
    /// The hold bucket (v0.1.4, @fable-reviewer's direction, agreement.md 3): each author's time holding this member's
    /// cut at the parent (its chain's cap alone stops the proposal) drains a bucket of `cap_hold_s`, which refills at
    /// `cap_hold_refill` a second. Once it is empty, that author's claims hold nothing until it is full again. Every
    /// other bound here can be renewed by the author (a filled wait starts afresh, a drip counts as draining, a chain
    /// back within the lag cap forgets its time far below); this one can't.
    fn backlog_cap(&mut self, parent: Frame) -> Option<Frame> {
        if self.core.mutated(Mutation::NoBacklogCap) {
            return None;
        }
        let now = self.now.0;
        let dt = self.hold_last.map_or(0, |t| now.saturating_sub(t).max(0));
        self.hold_last = Some(now);
        self.refill_buckets(dt);
        let budget = self.cfg.rate_budget(self.rate_hz);
        let per_s = budget.per_s.max(1.0);
        let (per_frame, burst) = self.plausible_budget();
        let horizon = self.claim_horizon();
        let far = self.frames(self.cfg.cut_lag_cap_s);
        let n = self.cfg.members.len();
        let t = n.saturating_sub(1) / 3;
        let plausible = |held: u64, from: u64, to: u64| -> u64 {
            let more = (per_frame * to.saturating_sub(from) as f64).ceil() as u64;
            held.saturating_add(more).saturating_add(burst)
        };
        // Claimed by a vote's or timeout's heads, or seen checked beyond a hole: either way not yet linked here.
        let keys: std::collections::BTreeSet<ChainKey> =
            self.vote_high.keys().chain(self.seen_high.keys()).copied().collect();
        self.vote_claims.retain(|k, _| self.vote_high.contains_key(k));
        let mut claims: Vec<(ChainKey, u64, u64, Frame)> = Vec::new();
        for key in keys {
            if key.author == self.me || !self.cfg.members.contains(&key.author) {
                continue;
            }
            let held = self.linked_seq(&key);
            let stamp = match self.pred_head.get(&key) {
                Some((_, id)) => self.log.get(&key, id).map(|e| e.entry.stamp),
                None => self.final_high.get(&key).copied(),
            }
            .unwrap_or(self.final_frame());
            let seen = match (self.seen_high.get(&key), self.seen_stamp.get(&key)) {
                (Some(&s), Some(f)) => s.min(plausible(held, stamp.0, f.0.min(horizon))),
                _ => 0,
            };
            let voted = self.vote_claims.get(&key).map_or(0, |by| {
                let own = by.get(&key.author).copied().unwrap_or(0);
                let mut all: Vec<u64> =
                    by.iter().filter(|(v, _)| self.cfg.members.contains(v)).map(|(_, s)| *s).collect();
                all.sort_unstable_by(|a, b| b.cmp(a));
                own.max(all.get(t).copied().unwrap_or(0))
            });
            let voted = voted.min(plausible(held, stamp.0, horizon));
            claims.push((key, seen.max(voted), held, stamp));
        }
        // A wait ends when its chain reaches the claim it waited for (filled in time, even if the claim has grown
        // since: a fresh wait starts for the rest), or when the chain leaves the claims unreached (unanswered).
        let ended: Vec<(ChainKey, CapWait)> = self
            .cap_wait
            .iter()
            .filter(|(k, w)| {
                self.linked_seq(k) >= w.claim || !claims.iter().any(|(c, claim, held, _)| c == *k && claim > held)
            })
            .map(|(k, w)| (*k, *w))
            .collect();
        for (key, w) in ended {
            self.cap_wait.remove(&key);
            let filled = self.linked_seq(&key) >= w.claim;
            // A lapsed wait was counted unanswered when it ran out; its chain reaching the claim later undoes that.
            if !w.lapsed || filled {
                self.note_wait_end(key, filled);
            }
        }
        self.expire_halvings();
        // A chain's time far below the parent counts from when it was first seen there, across waits; it is forgotten
        // once the chain is within the lag cap of the parent or no longer claimed ahead of what is held.
        let below_now: std::collections::BTreeSet<ChainKey> = claims
            .iter()
            .filter(|(_, claim, held, stamp)| claim > held && parent.0.saturating_sub(stamp.0) > far)
            .map(|(key, ..)| *key)
            .collect();
        self.cap_below.retain(|key, _| below_now.contains(key));
        let k = self.cfg.cut_every(self.rate_hz).max(1);
        let mut holding: Vec<(ChainKey, Frame)> = Vec::new();
        for (key, claim, held, stamp) in claims {
            if claim <= held || self.implausible_now(&key.author) || self.bucket_empty(&key.author) {
                continue;
            }
            let halvings = self.wait_halvings(&key.author);
            if halvings >= MAX_HALVINGS && !self.cap_wait.contains_key(&key) {
                continue;
            }
            // The wait is sized once, from the backlog claimed when it begins, at most the author's pending cap: a
            // growing or inflated claim can't stretch it.
            let backlog = ((claim - held) as usize).min(budget.backlog);
            let full = (backlog as f64 / per_s * 1e9) as i64 + CAP_WAIT_EXTRA_NS;
            let w = self.cap_wait.entry(key).or_insert(CapWait {
                since: now,
                wait: full >> halvings.min(62),
                linked: held,
                advanced: now,
                claim,
                lapsed: false,
            });
            if held > w.linked {
                w.linked = held;
                w.advanced = now;
            }
            let w = *w;
            let below = parent.0.saturating_sub(stamp.0) > far && !self.core.mutated(Mutation::CapHeldBelowParent);
            let since = if below { Some(*self.cap_below.entry(key).or_insert(now)) } else { None };
            let bound = (budget.backlog as f64 / per_s * 1e9) as i64 + CAP_WAIT_EXTRA_NS;
            let unbounded = self.core.mutated(Mutation::CapWaitUnbounded);
            let base = w.holds(now, bound, unbounded);
            let holds = since.map_or(base, |since| w.holds_below(now, since, bound, unbounded));
            if !holds {
                // The halving is counted as anywhere else, once the wait itself stops holding: far below the parent
                // only shortens how long the cap holds. A return still draining keeps `base` while it advances, so it
                // isn't counted; a chain that advanced once and stopped is (@neon-reviewer, @fable-reviewer).
                if !base && !w.lapsed {
                    if let Some(c) = self.cap_wait.get_mut(&key) {
                        c.lapsed = true;
                    }
                    self.note_wait_end(key, false);
                }
                continue;
            }
            holding.push((key, stamp));
        }
        // Each author whose chain alone stops a proposal (its stamp on the grid at or below the parent) drains its
        // bucket by the time since the last look, on every tick, whether this member leads or not: the parent counts
        // across views. An author whose bucket this empties holds nothing from this tick on.
        // The lockout (@fable-reviewer, the coordinator): an author whose bucket emptied within `halving_keep_s` holds
        // nothing at or below the parent, even once its bucket has refilled. A resumed hold there would cap the cut
        // below a parent that passed its stale stamp while it was out, and stop every proposal (at 20-30 frames back
        // the bucket alone stood the honest members still 1.6-6 s at a time after each refill, where without it
        // nothing stood still [V]). Its claims above the parent still hold: they stop no proposal and drain nothing.
        let (now_ns, keep) = (self.now.0, self.lockout_ns());
        let bucket = &self.hold_bucket;
        let lockout = !self.core.mutated(Mutation::NoLockout);
        holding.retain(|(key, stamp)| {
            !(lockout
                && stamp.0 / k * k <= parent.0
                && bucket.get(&key.author).is_some_and(|b| Self::locked(b, now_ns, keep)))
        });
        let at_parent: std::collections::BTreeSet<MemberKey> =
            holding.iter().filter(|(_, stamp)| stamp.0 / k * k <= parent.0).map(|(key, _)| key.author).collect();
        for author in at_parent {
            self.drain_bucket(author, dt);
        }
        let mut cap: Option<Frame> = None;
        #[cfg(test)]
        self.cap_last_authors.clear();
        for (key, stamp) in holding {
            if !self.bucket_empty(&key.author) {
                cap = Some(cap.map_or(stamp, |c: Frame| c.min(stamp)));
                #[cfg(test)]
                self.cap_last_authors.push(key.author);
            }
        }
        cap
    }

    /// The hold buckets refill by `dt` (ns) at `cap_hold_refill`; an empty one holds again once full. A bucket of an
    /// author no longer a member goes once it is full and its lockout has run out (a fresh one is the same).
    fn refill_buckets(&mut self, dt: i64) {
        let full = self.hold_full();
        let rate = if self.cfg.cap_hold_refill.is_finite() { self.cfg.cap_hold_refill.max(0.0) } else { 0.5 };
        let more = (dt as f64 * rate) as i64;
        for b in self.hold_bucket.values_mut() {
            b.level = b.level.saturating_add(more).min(full);
            if b.empty && b.level >= full {
                b.empty = false;
            }
        }
        let members = &self.cfg.members;
        let (now, keep) = (self.now.0, self.lockout_ns());
        self.hold_bucket.retain(|a, b| members.contains(a) || b.level < full || b.empty || Self::locked(b, now, keep));
    }

    /// `author`'s bucket drains by `dt` (ns) of holding at the parent, at most [`HOLD_DRAIN_MAX_NS`] a tick; at zero it
    /// is empty (counted).
    fn drain_bucket(&mut self, author: MemberKey, dt: i64) {
        if self.core.mutated(Mutation::NoHoldBucket) || self.hold_full() == 0 {
            return;
        }
        // Time this member wasn't looking (a hitch, a debugger, a laptop resuming) isn't time the author held it
        // (@fable-reviewer): on the first tick back, every author with a backlog towards it is claimed ahead.
        let dt = dt.min(HOLD_DRAIN_MAX_NS);
        #[cfg(test)]
        if self.core.lead().is_none() {
            self.hold_drained_unled += dt;
        }
        let full = self.hold_full();
        let b = self.hold_bucket.entry(author).or_insert(HoldBucket {
            level: full,
            empty: false,
            empties: 0,
            last_empty: i64::MIN / 2,
        });
        b.level = b.level.saturating_sub(dt);
        #[cfg(test)]
        {
            self.hold_low = self.hold_low.min(b.level.max(0));
        }
        if b.level <= 0 && !b.empty {
            b.level = 0;
            b.empty = true;
            b.empties += 1;
            b.last_empty = self.now.0;
            self.cap_empties_total += 1;
        }
    }

    /// How long an empty locks its author's claims out of holding at or below the parent: `halving_keep_s`, ns.
    fn lockout_ns(&self) -> i64 {
        let s = if self.cfg.halving_keep_s.is_finite() { self.cfg.halving_keep_s.max(0.0) } else { 300.0 };
        (s * 1e9) as i64
    }

    /// Whether `b`'s author is locked out at `now`: it emptied within `keep` ns.
    fn locked(b: &HoldBucket, now: i64, keep: i64) -> bool {
        b.empties > 0 && now.saturating_sub(b.last_empty) <= keep
    }

    /// Whether `author`'s hold bucket is empty, waiting to refill to full (always, for a bucket of 0 s).
    fn bucket_empty(&self, author: &MemberKey) -> bool {
        self.hold_full() == 0 || self.hold_bucket.get(author).is_some_and(|b| b.empty)
    }

    /// A full hold bucket, ns.
    fn hold_full(&self) -> i64 {
        let s = if self.cfg.cap_hold_s.is_finite() { self.cfg.cap_hold_s.max(0.0) } else { 3.0 };
        (s * 1e9) as i64
    }

    /// The frame a proposal of this member's would build on: its highest certificate's block's (as `Core::lead`'s
    /// parent), whether or not it leads now, so a chain's time below it counts across views.
    fn cap_parent(&self) -> Frame {
        let qc = self.core.high_qc();
        self.core.block(&qc.block).map_or(Frame(0), |b| b.frame())
    }

    /// The halving memory: a wait for chain `key` ended, its gap filled or not.
    fn note_wait_end(&mut self, key: ChainKey, filled: bool) {
        if filled {
            if let Some(c) = self.wait_halvings.get_mut(&key.author) {
                c.remove(&key);
                if c.is_empty() {
                    self.wait_halvings.remove(&key.author);
                }
            }
        } else {
            let now = self.now.0;
            let c = self.wait_halvings.entry(key.author).or_default();
            if c.len() < MAX_HALVINGS as usize || c.contains_key(&key) {
                c.insert(key, now);
            }
        }
    }

    /// This member's linked chain heads beyond the cut `at` names (for its vote).
    fn heads_beyond(&self, at: &CutRef) -> Vec<pe_seams::ChainHead> {
        let cut = self.core.votable().map(|p| &p.block.cut).filter(|c| c.at == *at);
        let mut out: Vec<pe_seams::ChainHead> = self
            .pred_head
            .iter()
            .filter(|(k, (seq, _))| {
                let in_cut = cut.and_then(|c| c.heads.iter().find(|h| h.chain == k.chain && h.author == k.author));
                in_cut.is_none_or(|h| h.seq < *seq)
            })
            .map(|(k, (seq, id))| pe_seams::ChainHead { chain: k.chain, author: k.author, seq: *seq, entry: *id })
            .collect();
        out.sort();
        out.truncate(crate::codec::MAX_HEADS);
        out
    }

    /// The effective-set fold over `chain` (an ancestry from [`Node::ancestry_refs`], oldest first): each block's
    /// effective entries above its parent, with the `Leave` rules applied block by block. Returns the index of the first
    /// block that makes a membership change effective (the epoch's reconfiguring cut E), if any, or the entries missing
    /// to judge the ancestry (empty: a certified chain that doesn't link, more than t faulty voters).
    ///
    /// Each fully judged block is kept in `root_cache` with the fold's state after it, so a later fold over an ancestry
    /// with the same blocks up to some point resumes there: a big block waiting above the final one is judged once,
    /// whichever cut above it is asked about. From the first block with a missing entry on, nothing is kept, but the
    /// missing ids of every block above it are still collected, as a full fold does.
    fn fold(&self, chain: &[&Block], ids: &[BlockId]) -> Result<Option<usize>, Vec<EntryRef>> {
        debug_assert_eq!(chain.len(), ids.len());
        // Held across `judge` and `membership_rules`: neither reads the memo, and nothing they call may (a second
        // borrow would panic).
        let mut memo = self.root_cache.borrow_mut();
        let (epoch, rate_hz) = (self.core.epoch(), self.rate_hz);
        if !memo.as_ref().is_some_and(|m| m.final_block == self.final_block && m.epoch == epoch && m.rate_hz == rate_hz)
        {
            *memo = Some(RootCache {
                final_block: self.final_block,
                epoch,
                rate_hz,
                blocks: Vec::new(),
                by_frame: BTreeMap::new(),
            });
        }
        let memo = memo.as_mut().expect("set above");
        let kept = memo.blocks.iter().zip(ids).take_while(|(m, id)| m.id == **id).count();
        let reconfig_in = |blocks: &[FoldBlock]| blocks.iter().position(|b| b.reconfig);
        if kept == chain.len() {
            return Ok(reconfig_in(&memo.blocks[..kept]));
        }
        if kept < memo.blocks.len() {
            self.fold_truncations.set(self.fold_truncations.get() + 1);
            let mut frames: Vec<Frame> = memo.blocks[kept..].iter().flat_map(|b| b.frames.iter().copied()).collect();
            frames.sort();
            frames.dedup();
            for f in frames {
                if let Some(v) = memo.by_frame.get_mut(&f) {
                    v.retain(|(i, _)| *i < kept);
                    if v.is_empty() {
                        memo.by_frame.remove(&f);
                    }
                }
            }
            memo.blocks.truncate(kept);
        }
        let mut st = match memo.blocks.last() {
            Some(b) => b.after.clone(),
            None => {
                FoldState { highs: self.final_high.clone(), changes: Changes::default(), tally: self.tally.clone() }
            }
        };
        let mut parent = if kept == 0 { &self.final_heads } else { &chain[kept - 1].cut };
        let mut missing = Vec::new();
        self.root_cache_builds.set(self.root_cache_builds.get() + 1);
        for (b, id) in chain[kept..].iter().zip(&ids[kept..]) {
            self.fold_blocks_judged.set(self.fold_blocks_judged.get() + 1);
            let mut block_out = Vec::new();
            for h in &b.cut.heads {
                let key = ChainKey { author: h.author, chain: h.chain };
                let from = parent.heads.binary_search_by(|p| p.chain.cmp(&h.chain)).ok().map(|i| parent.heads[i].entry);
                if from == Some(h.entry) {
                    continue;
                }
                match self.log.judge(&key, from, h.entry, st.highs.get(&key).copied()) {
                    Ok((verdicts, high)) => {
                        if let Some(f) = high {
                            st.highs.insert(key, f);
                        }
                        if missing.is_empty() {
                            for (id, v) in verdicts {
                                if v == Verdict::Effective {
                                    block_out.extend(self.log.get(&key, &id).cloned());
                                }
                            }
                        }
                    }
                    Err(pe_log::SegmentError::Missing(x)) => missing.push(x),
                    // A certified chain that doesn't link: more than t faulty voters; never rooted.
                    Err(_) => return Err(Vec::new()),
                }
            }
            parent = &b.cut;
            if !missing.is_empty() {
                // Partial: neither kept nor folded on; only the missing ids above it matter now.
                continue;
            }
            let had = st.changes.len();
            let (eff, _) = self.membership_rules(block_out, &mut st.changes, &mut st.tally);
            let index = memo.blocks.len();
            let mut frames = Vec::new();
            for e in eff {
                frames.push(e.entry.stamp);
                memo.by_frame.entry(e.entry.stamp).or_default().push((index, e));
            }
            frames.dedup();
            let reconfig = st.changes.len() > had;
            memo.blocks.push(FoldBlock { id: *id, frames, reconfig, after: st.clone() });
        }
        if missing.is_empty() { Ok(reconfig_in(&memo.blocks[..chain.len()])) } else { Err(missing) }
    }

    /// The epoch this member is in (agreement.md 8; 0 from genesis).
    pub fn epoch(&self) -> u64 {
        self.core.epoch()
    }

    /// A frame below `kept_from`: its final entries from the spill, with any made final there since it was spilled,
    /// in `order`. `None` without a spill or where it no longer covers the frame.
    fn spilled_final(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        let mut v = self.spill.as_ref().and_then(|s| s.borrow_mut().read(frame))?;
        v.extend(self.final_by_frame.get(&frame).into_iter().flatten().cloned());
        let mut seen = std::collections::HashSet::new();
        v.retain(|e| seen.insert(e.id()));
        self.order(&mut v);
        Some(v)
    }

    /// A final frame the trim removed that no spill covers: held whole for the replica's next read of what its import
    /// lacks (S2 v1.28), up to `held_cap`. Past it the frame is marked short and answers `None` until the rotation
    /// clears it, never part of itself. The short set records up to [`HELD_SHORT_FRAMES`]; past them the slot's
    /// overflow flag stands for the rest, so a node whose replica never takes stays bounded.
    fn hold_below(&mut self, f: Frame, v: Vec<SignedEntry>) {
        let bytes: usize = v.iter().map(entry_bytes).sum();
        if self.held_bytes + bytes > self.held_cap {
            self.held_dropped += v.len() as u64;
            if self.held_short[0].len() < HELD_SHORT_FRAMES {
                self.held_short[0].insert(f);
            } else if !self.held_short[0].contains(&f) {
                self.held_short_over[0] = true;
            }
            return;
        }
        self.held_bytes += bytes;
        self.held_below[0].entry(f).or_default().extend(v);
    }

    /// Entries the hold dropped at its byte cap (S2 v1.28): a long import with a big backlog, or a node whose replica
    /// never takes a change. Each drop leaves its frame answering `None`, so a note across it counts a miss.
    pub fn held_below_dropped(&self) -> u64 {
        self.held_dropped
    }

    /// `final_v` (a spilled frame's final entries) with the pending ones served at `frame`, in `entries_at`'s order.
    fn with_pending(&self, frame: Frame, mut v: Vec<SignedEntry>) -> Vec<SignedEntry> {
        // The final ones first, so a pending entry that is also final here is served once (the predicted ones carry
        // their ids: only the final ones are hashed).
        let mut seen = std::collections::HashSet::new();
        v.retain(|e| seen.insert(e.id()));
        for (id, e) in self.predicted.get(&frame).into_iter().flatten() {
            if seen.insert(*id) {
                v.push(e.clone());
            }
        }
        self.order(&mut v);
        v
    }

    /// Keep the entry log on disk in `spill` (v0.1.3 P2-8): each frame of final entries leaving memory is appended
    /// there first, and `entries_spilled` and `entries_for_cut` read it back. A local setting: members may differ.
    pub fn with_spill(mut self, spill: Box<dyn crate::spill::SpillLog>) -> Node {
        self.spill = Some(std::cell::RefCell::new(spill));
        self
    }

    /// Keep waiting entries on disk past memory in `store` (v0.1.3 P2-2). A local setting: members may differ.
    pub fn with_defer_store(mut self, store: Box<dyn crate::defer_store::DeferStore>) -> Node {
        self.defer_store = Some(store);
        self
    }

    /// The deferred store's bytes on disk (a diagnostic; `None` without one).
    pub fn defer_disk_bytes(&self) -> Option<u64> {
        self.defer_store.as_ref().map(|st| st.bytes())
    }

    /// Entries waiting unverified for their senders' check budgets, and entries shed past a sender's bound (diagnostics).
    pub fn unchecked_state(&self) -> (usize, u64) {
        (self.unchecked.values().map(|q| q.0.len()).sum(), self.unchecked_shed)
    }

    /// The authors with a shed hole on some chain (a test of who shed).
    #[cfg(test)]
    pub(crate) fn shed_authors(&self) -> std::collections::BTreeSet<MemberKey> {
        self.shed_from.keys().map(|k| k.author).collect()
    }

    /// Whether this member holds entry `id` of chain `key` (P2-4's horizon check).
    #[cfg(test)]
    pub(crate) fn holds_entry(&self, key: &ChainKey, id: &EntryRef) -> bool {
        self.log.get(key, id).is_some()
    }

    /// Entries shed past an author's honest allowance or the disk cap (their places kept as holes; a diagnostic).
    pub fn shed_entries(&self) -> u64 {
        self.shed_entries
    }

    /// The spill's bytes on disk, and whether it broke (diagnostics; `None` without one).
    pub fn spill_state(&self) -> Option<(u64, bool)> {
        self.spill.as_ref().map(|s| {
            let s = s.borrow();
            (s.bytes(), s.broken())
        })
    }

    /// The start record of the epoch this member is in (agreement.md 8): what a member admitted at its reconfiguring
    /// cut E starts from with [`Node::join`]. The inviter's app sends it to the joiner (app.md 4). `None` in epoch 0,
    /// and if this member no longer held E's certified chain when E became final here.
    pub fn epoch_start(&self) -> Option<&[u8]> {
        self.start.as_deref()
    }

    /// A joiner's: the world's root at E that its start certified, which its import at E must match.
    pub fn start_root(&self) -> Option<Hash> {
        self.start_root
    }

    /// The current epoch's governance state (agreement.md 8).
    pub fn gov(&self) -> &GovState {
        &self.gov
    }

    /// How many of this member's own entries are beyond the final cut (a diagnostic). It grows with the cut lag, so
    /// pacing uses [`Node::backlog`] instead.
    pub fn unfinal_own(&self) -> usize {
        let Some((key, seq, _)) = self.my_head else { return 0 };
        let i = self.final_heads.heads.binary_search_by(|h| h.chain.cmp(&key.chain)).ok();
        let fin = i.map(|i| self.final_heads.heads[i]).filter(|h| h.author == key.author).map_or(0, |h| h.seq);
        seq.saturating_sub(fin) as usize
    }

    /// The burst at the world's current rate: the backlog over which a driver stops making hand entries.
    pub fn burst(&self) -> usize {
        self.cfg.rate_budget(self.rate_hz).burst as usize
    }

    /// This member's unacknowledged backlog: its own entries beyond what a quorum holds, counting itself and, for each
    /// other member, the head its latest verified vote names (at least the final cut's). Unlike
    /// [`Node::unfinal_own`], it doesn't grow with the cut lag: peers name heads beyond the cut they vote on
    /// (@design-reviewer's Medium 1). It grows when this member's entries stop reaching peers, which is what pacing is
    /// for. With no votes at all (a view change), it counts from the final cut.
    pub fn backlog(&self) -> usize {
        let Some((key, _, _)) = self.my_head else { return 0 };
        // Until a quorum's worth of peers have named this member's chain in a vote (the session's first cut lag)
        // there is nothing to count against.
        let need = self.core.quorum().saturating_sub(1);
        if self.acked.len() < need {
            return 0;
        }
        // Entries younger than the grace can't be named by a vote yet; counting them would pace on the vote cadence.
        // Each member is also allowed its own ack delay: on a slow link its votes name this member's entries a round
        // trip late, which is no backlog while they keep coming.
        let grace = self.cfg.timing.cadence_ns + self.cfg.timing.min_timeout_ns;
        let i = self.final_heads.heads.binary_search_by(|h| h.chain.cmp(&key.chain)).ok();
        let fin = i.map(|i| self.final_heads.heads[i]).filter(|h| h.author == key.author).map_or(0, |h| h.seq);
        let mut missing: Vec<u64> = self
            .cfg
            .members
            .iter()
            .filter(|m| **m != self.me)
            .map(|m| {
                let before = self.now.0.saturating_sub(grace + self.ack_delay_of(m));
                let seq = self.own_times.iter().rev().find(|(t, _)| *t <= before).map_or(0, |(_, s)| *s);
                seq.saturating_sub(self.acked.get(m).copied().unwrap_or(0).max(fin))
            })
            .collect();
        missing.sort_unstable();
        // The quorum counts this member; the (q - 1)th least missing of the others is the quorum's backlog.
        need.checked_sub(1).and_then(|k| missing.get(k)).map_or(0, |&m| m as usize)
    }

    /// A member's ack delay allowed by pacing (ns): the least of its latest samples, less how late it reports this
    /// member's entries reach it against their stamps (its latest lateness report on the own chain, at least 0), or 0
    /// before the first sample. What is left is the return path and the vote cadence: a slow link back from the
    /// member is no backlog, but entries that reach it late are, and pacing them keeps cuts moving past the lag cap.
    fn ack_delay_of(&self, m: &MemberKey) -> i64 {
        let Some(ack) = self.ack_delay.get(m).and_then(|d| d.iter().min().copied()) else { return 0 };
        let mine = self.my_head.map(|(k, _, _)| k);
        let late = self
            .reported
            .get(m)
            .filter(|r| Some(r.1) == mine)
            .map_or(0, |r| r.2.max(0).saturating_mul(1_000_000_000) / i64::from(self.rate_hz.max(1)));
        ack.saturating_sub(late).max(0)
    }

    /// A vote of `voter` first named this member's own entry `seq`: sample how long that took.
    fn sample_ack_delay(&mut self, voter: MemberKey, seq: u64, now: i64) {
        // When the own chain reached `seq` (the oldest record at or past it; none kept: no sample).
        // (The first record kept may have reached it from an earlier seq no longer known: then the time isn't known.)
        let Some(k) = self.own_times.iter().position(|(_, s)| *s >= seq) else { return };
        if k == 0 && self.own_times.len() > 1 && self.own_times[0].1 > seq {
            return;
        }
        let made = self.own_times[k].0;
        let delay = now.saturating_sub(made).max(0);
        let d = self.ack_delay.entry(voter).or_default();
        d.push_back(delay);
        if d.len() > ACK_SAMPLES {
            d.pop_front();
        }
    }

    /// Record when the own chain reached `seq`, keeping a little over the pacing grace of history.
    /// A vote or timeout signed by `voter` for `view` passed the core's checks: new content if the view is current
    /// (within [`SILENCE_VIEWS`] of this member's), so `voter`'s silence clock moves to the present. A replayed old
    /// vote, relayed by anyone, moves nothing ("Silent members").
    fn heard_vote(&mut self, voter: MemberKey, view: u64) {
        // `acting` (S3 v1.20): a vote or timeout in this view or the one before moves it to the present, a relayed
        // duplicate included. While views move on that is bounded by a view, and the bound is at least two view
        // timeouts, so it can't hide a frozen member. Only something re-delivering k's last vote again and again within
        // a stuck view could, and nothing does (@world-chunks' Low on f96bf00d).
        if let Some(p) = self.present
            && view.saturating_add(1) >= self.core.view()
        {
            let a = self.acting.entry(voter).or_insert(p);
            *a = (*a).max(p);
            self.joined.remove(&voter);
        }
        if view.saturating_add(SILENCE_VIEWS) < self.core.view() {
            return;
        }
        if let Some(p) = self.present {
            let h = self.heard_new.entry(voter).or_insert(p);
            *h = (*h).max(p);
        }
    }

    /// `silence_s` in frames at the world's rate; `u64::MAX` when silence never removes (not finite, or not above 0).
    /// It is also the window within which silence votes against a non-voter count together (S3 v1.17).
    fn silence_frames(&self) -> u64 {
        let s = self.cfg.silence_s;
        if s.is_finite() && s > 0.0 { (s * self.rate_hz.max(1) as f64).ceil() as u64 } else { u64::MAX }
    }

    /// The silence vote due now, if any ("Silent members"): a member other than this one that this member has heard
    /// nothing new signed by for `silence_s`, at most once per `silence_s` per member and epoch. None at n <= 2, where
    /// a quorum needs the silent member's own vote, after this member's leave, or before the present is known.
    fn silence_vote_due(&mut self) -> Option<MemberKey> {
        let p = self.present?;
        let n = self.cfg.voters().len();
        if self.left || !self.core.voting() || n.saturating_sub(1) < pe_seams::agree::quorum(n) {
            return None;
        }
        let frames = self.silence_frames();
        if frames == u64::MAX {
            return None;
        }
        let now = self.now.0;
        for k in self.cfg.members.clone() {
            if k == self.me {
                continue;
            }
            let h = *self.heard_new.entry(k).or_insert(p);
            let silent = p.0.saturating_sub(h.0) >= frames;
            let due = self.voted.get(&k).is_none_or(|t| now >= *t);
            if silent && due {
                // Until the driver signs it (`submit` then defers the next one by `silence_s`).
                self.voted.insert(k, now.saturating_add(SILENCE_RETRY_NS));
                return Some(k);
            }
        }
        None
    }

    fn note_own(&mut self, seq: u64) {
        let now = self.now.0;
        // Long enough to look up an ack's delay over a slow link as well as the pacing grace.
        let keep = (2 * (self.cfg.timing.cadence_ns + self.cfg.timing.min_timeout_ns)).max(OWN_TIMES_NS);
        match self.own_times.back_mut() {
            Some((t, s)) if *t == now => *s = seq,
            _ => self.own_times.push_back((now, seq)),
        }
        while self.own_times.len() > 2 && self.own_times.get(1).is_some_and(|(t, _)| now.saturating_sub(*t) > keep) {
            self.own_times.pop_front();
        }
    }

    /// Whether the unacknowledged backlog is over the burst (a diagnostic since v0.1.3 P2-2: the driver holds and thins
    /// nothing for it, see the seam's `backlogged`).
    pub fn backlogged(&self) -> bool {
        // No pending cap since v0.1.3 P2-2, so no receiver defers an author's entries for their number beyond the
        // final cut: the half of this gate that watched it went with it.
        self.backlog() > self.burst()
    }

    /// Entries held in the log, and entries waiting for their author's budget (diagnostics).
    pub fn held_entries(&self) -> usize {
        self.by_ref.len()
    }

    pub fn config(&self) -> &NodeConfig {
        &self.cfg
    }

    /// This member's own chain and its head seq (diagnostics).
    pub fn own_head(&self) -> Option<(ChainKey, u64)> {
        self.my_head.map(|(k, s, _)| (k, s))
    }

    /// The live vote claim on a chain, if any (a test).
    #[cfg(test)]
    pub(crate) fn vote_claim(&self, key: &ChainKey) -> Option<u64> {
        self.vote_high.get(key).map(|c| c.0)
    }

    /// Chains claimed by votes alone, live or given up (a test of their bound).
    #[cfg(test)]
    pub(crate) fn vote_claims(&self) -> (usize, usize) {
        (self.vote_high.len(), self.vote_ignored.len())
    }

    /// As a verified vote from `voter` naming `seq` on `key` would (a test of a Byzantine voter's heads).
    #[cfg(test)]
    pub(crate) fn claim_for_test(&mut self, voter: MemberKey, key: ChainKey, seq: u64) {
        self.claim_from_vote(voter, key, seq);
    }

    /// Whether the leader's cap holds for chain `key` now (scale fix 5.1's (b); a test of the wait).
    #[cfg(test)]
    pub(crate) fn cap_holds_for_test(&mut self, key: ChainKey) -> bool {
        let _ = self.backlog_cap(self.cap_parent());
        let budget = self.cfg.rate_budget(self.rate_hz);
        let per_s = budget.per_s.max(1.0);
        let bound = (budget.backlog as f64 / per_s * 1e9) as i64 + CAP_WAIT_EXTRA_NS;
        let unbounded = self.core.mutated(Mutation::CapWaitUnbounded);
        let now = self.now.0;
        self.range_high(&key) > self.linked_seq(&key)
            && !self.bucket_empty(&key.author)
            && self.cap_wait.get(&key).is_some_and(|w| match self.cap_below.get(&key) {
                Some(&since) => w.holds_below(now, since, bound, unbounded),
                None => w.holds(now, bound, unbounded),
            })
    }

    /// Abstentions noted (a diagnostic; read only by a measurement row behind the `mutants` feature).
    #[cfg(all(test, feature = "mutants"))]
    pub(crate) fn abstentions(&self) -> u64 {
        self.abstentions
    }

    /// Entries admitted on an outage allowance rather than a token (F3 K8; a diagnostic).
    pub fn outage_admitted(&self) -> u64 {
        self.outage_admitted
    }

    /// Entries inserted that had been asked for by id (P2-4's deaf-member measurement).
    #[cfg(test)]
    pub(crate) fn by_id_inserted(&self) -> u64 {
        self.by_id_inserted
    }

    /// Range answers that started above the seq asked for (P2-4's diagnostic).
    pub fn range_answers_above(&self) -> u64 {
        self.range_above
    }

    pub fn deferred_entries(&self) -> usize {
        self.deferred.values().map(|q| q.entries.len()).sum()
    }

    /// Waiting entries on disk (P2-4's pinned-vs-live measurement).
    #[cfg(test)]
    pub(crate) fn deferred_on_disk(&self) -> usize {
        self.deferred.values().map(|q| q.entries.values().filter(|w| matches!(w.0, Waiting::Disk { .. })).count()).sum()
    }

    /// How many blocks from just above the final cut up to `cut`'s, if it descends from the final cut (a diagnostic:
    /// 1 is a cut on the final cut, 2 or more a pipeline).
    pub fn rooting_depth(&self, cut: &Cut) -> Option<usize> {
        self.ancestry(cut).map(|c| c.len())
    }

    /// The blocks from just above this member's final cut up to the one carrying `cut`, oldest first: the core's
    /// blocks, then, below the core's committed block (it prunes there), the final blocks still waiting here for
    /// their entries. `None` if `cut` doesn't descend from the final cut, or a block between is not held.
    fn ancestry(&self, cut: &Cut) -> Option<Vec<Block>> {
        self.ancestry_refs(cut).map(|chain| chain.into_iter().cloned().collect())
    }

    /// [`Node::ancestry`], borrowed.
    fn ancestry_refs(&self, cut: &Cut) -> Option<Vec<&Block>> {
        self.ancestry_ids(cut).map(|(chain, _)| chain)
    }

    /// [`Node::ancestry_refs`] with each block's id, as the walk finds them: a held block's id is its child's
    /// `parent`, the queued ones' are hashed for the lookup anyway, and only the cut's own block is hashed for this.
    fn ancestry_ids(&self, cut: &Cut) -> Option<(Vec<&Block>, Vec<BlockId>)> {
        let fin = &self.final_heads;
        if *cut == *fin {
            return Some((Vec::new(), Vec::new()));
        }
        let queued: Vec<BlockId> = self.final_queue.iter().map(|(b, _)| b.id()).collect();
        let top = self.core.block_with_cut(cut)?;
        let (mut chain, mut ids) = (vec![top], vec![top.id()]);
        loop {
            let b = chain.last().expect("never empty");
            if b.cut.at.height <= fin.at.height + 1 {
                break;
            }
            let parent = b.parent;
            if let Some(i) = queued.iter().position(|id| *id == parent) {
                chain.extend(self.final_queue[..=i].iter().rev().map(|(b, _)| b));
                ids.extend(queued[..=i].iter().rev());
                break;
            }
            chain.push(self.core.block(&parent)?);
            ids.push(parent);
        }
        let oldest = chain.last().expect("never empty");
        if oldest.cut.at.height != fin.at.height + 1 {
            return None;
        }
        if oldest.parent != self.final_block {
            return None;
        }
        chain.reverse();
        ids.reverse();
        Some((chain, ids))
    }

    /// Tests: how many times the root cache was built, and the cut it holds.
    #[cfg(test)]
    pub(crate) fn root_cache_builds(&self) -> u64 {
        self.root_cache_builds.get()
    }

    #[cfg(test)]
    pub(crate) fn root_cache_cut(&self) -> Option<Cut> {
        let id = self.root_cache.borrow().as_ref()?.blocks.last()?.id;
        self.core.block(&id).map(|b| b.cut.clone())
    }

    #[cfg(test)]
    pub(crate) fn fold_blocks_judged(&self) -> u64 {
        self.fold_blocks_judged.get()
    }

    /// Tests: the fold over `cut`'s ancestry as the memo answers it, then afresh (the memo left as the first left it).
    /// `None` where `cut` has no ancestry.
    #[cfg(test)]
    pub(crate) fn fold_both(&self, cut: &Cut) -> Option<FoldBoth> {
        let (chain, ids) = self.ancestry_ids(cut)?;
        let as_cut = |r: Result<Option<usize>, Vec<EntryRef>>| r.map(|at| at.map(|i| chain[i].cut.clone()));
        // Per block of the ancestry, its effective entries as the memo serves them, as ids by stamp.
        let served = |n: &Node| -> Vec<BTreeMap<Frame, Vec<EntryRef>>> {
            let memo = n.root_cache.borrow();
            let mut out = vec![BTreeMap::new(); chain.len()];
            for (f, v) in memo.as_ref().map(|m| &m.by_frame).into_iter().flatten() {
                for (i, e) in v.iter().filter(|(i, _)| *i < chain.len()) {
                    out[*i].entry(*f).or_insert_with(Vec::new).push(e.id());
                }
            }
            out
        };
        let (had, prefix) = self
            .root_cache
            .borrow()
            .as_ref()
            .filter(|m| m.final_block == self.final_block && m.epoch == self.core.epoch() && m.rate_hz == self.rate_hz)
            .map_or((0, 0), |m| (m.blocks.len(), m.blocks.iter().zip(&ids).take_while(|(b, id)| b.id == **id).count()));
        let judged = self.fold_blocks_judged.get();
        let memo = as_cut(self.fold(&chain, &ids));
        let judged = self.fold_blocks_judged.get() - judged;
        let kept = self.root_cache.borrow().as_ref().map_or(0, |m| m.blocks.len());
        let memo_entries = if memo.is_ok() { served(self) } else { Vec::new() };
        let (fresh, fresh_entries) = self.with_fresh_root_cache(|n| {
            let r = as_cut(n.fold(&chain, &ids));
            let e = if r.is_ok() { served(n) } else { Vec::new() };
            (r, e)
        });
        Some(FoldBoth { memo, fresh, memo_entries, fresh_entries, kept, len: chain.len(), judged, had, prefix })
    }

    #[cfg(test)]
    pub(crate) fn fold_truncations(&self) -> u64 {
        self.fold_truncations.get()
    }

    /// How many judged entries finalize reads out of the log a tick, at most ([`APPLY_PER_TICK`]), from the next tick
    /// on: a setting for tests (1 reads a final cut out over as many ticks as it has entries), not for tuning.
    pub fn set_apply_per_tick(&mut self, n: usize) {
        self.apply_per_tick = n.max(1);
    }

    /// The most judged entries finalize read out in one tick so far (the judge walk itself not counted).
    pub fn max_applied_per_tick(&self) -> usize {
        self.max_applied_per_tick
    }

    /// Tests: `finalize` calls that published a cut while a cut of its batch it could judge waited (none), calls that
    /// published a batch read out over ticks, cuts left for the next batch, and cuts dropped behind a cut that ended the
    /// epoch.
    #[cfg(test)]
    pub(crate) fn batch_counts(&self) -> (u64, u64, u64, u64) {
        (self.published_apart, self.batches_over_ticks, self.deferred_to_next_batch, self.dropped_behind_switch)
    }

    /// Tests: whether a final cut is being read out (judged, not yet published).
    #[cfg(test)]
    pub(crate) fn applying(&self) -> bool {
        !self.applying.is_empty()
    }

    /// Tests: how many final entries a tick may trim ([`TRIM_PER_TICK`]), from now on.
    #[cfg(test)]
    pub(crate) fn set_trim_per_tick(&mut self, n: usize) {
        self.trim_per_tick = n;
        self.trim_budget = n;
    }

    /// Tests: whether a trim stopped on the tick's allowance and goes on next tick.
    #[cfg(test)]
    pub(crate) fn trim_pending(&self) -> bool {
        self.trim_pending
    }

    /// Tests: how many frames below `kept_from` hold final entries in memory (made final there since the frame was
    /// spilled: a reader gets them from memory and the rest from the spill).
    #[cfg(test)]
    pub(crate) fn final_in_memory_below_kept(&self) -> usize {
        self.final_by_frame.range(..self.kept_from).count()
    }

    /// Tests: the entries asked for (`wanted`) and the hinted ones not yet held.
    #[cfg(test)]
    pub(crate) fn fetches_open(&self) -> (usize, usize) {
        (self.wanted.len(), self.hinted.len())
    }

    /// Tests: every predicted entry keeps its own id, none is also final at its frame, and every predicted entry and
    /// `pred_head` row is a member's. The predicted entries.
    #[cfg(test)]
    pub(crate) fn check_predicted(&self) -> usize {
        let mut n = 0;
        for (f, v) in &self.predicted {
            let finals: HashSet<EntryRef> = self.final_by_frame.get(f).into_iter().flatten().map(|e| e.id()).collect();
            for (id, e) in v {
                assert_eq!(*id, e.id(), "frame {f:?}: a predicted entry keeps another id");
                assert!(!finals.contains(id), "frame {f:?}: an entry both final and predicted");
                assert!(self.cfg.members.contains(&e.entry.author), "frame {f:?}: a non-member's entry predicted");
                n += 1;
            }
        }
        for k in self.pred_head.keys() {
            assert!(self.cfg.members.contains(&k.author), "a non-member's chain in pred_head");
        }
        n
    }

    /// Tests: empty the fold's memo (its answers are a cache: a fresh fold gives the same).
    #[cfg(test)]
    pub(crate) fn clear_fold_memo(&self) {
        self.root_cache.take();
    }

    /// Tests: the grid's rate as if the clock had changed it (no tick).
    #[cfg(test)]
    pub(crate) fn set_rate_hz(&mut self, rate: u32) {
        self.rate_hz = rate;
    }

    /// Tests: `f` run with nothing cached, as a fresh build sees it; the cache and its count are then put back.
    #[cfg(test)]
    pub(crate) fn with_fresh_root_cache<T>(&self, f: impl FnOnce(&Self) -> T) -> T {
        let (saved, builds, judged, cuts) = (
            self.root_cache.take(),
            self.root_cache_builds.get(),
            self.fold_blocks_judged.get(),
            self.fold_truncations.get(),
        );
        let out = f(self);
        *self.root_cache.borrow_mut() = saved;
        self.root_cache_builds.set(builds);
        self.fold_blocks_judged.set(judged);
        self.fold_truncations.set(cuts);
        out
    }

    fn held(&self, frame: Frame) -> bool {
        self.holds.keys().next().is_some_and(|h| frame >= *h)
    }
}

impl EntrySource for Node {
    fn final_cut(&self) -> Option<&FinalCut> {
        self.final_cut.as_ref()
    }

    /// A cut's own final log (pe-seams v1.6; the pipelined-void fix, coordinator): exactly what the final
    /// log would hold at `frame` were `cut` final, with the same entries, verdicts and order. Computed from the cut's
    /// own ancestry, never from local in-flight state: each block from just above the final cut up to the cut's is
    /// judged against its parent, as at finalization. The verdicts are computed once per cut, and kept while the final
    /// block and the cut's ancestry stand (pe-replica asks for every frame up to the cut; @design-reviewer): each call
    /// walks the ancestry again, which judges nothing, and an entry arriving keeps them ([`RootCache`]).
    /// (S2 v1.15) Below the cut's frame, at any depth: the final entries the cut includes (for the final cut or an
    /// older one, those its heads include, so an entry made final only by a later cut is not in an older cut's log),
    /// plus, for a cut above the final one, the entries its blocks make effective. `None` below `kept_from`, or for a
    /// cut that doesn't descend from the final cut or whose entries aren't all held (`wants_roots` never hands such a
    /// cut out).
    fn entries_for_cut(&self, cut: &Cut, frame: Frame) -> Option<Vec<SignedEntry>> {
        // Below `kept_from` the frame's final entries come from the entry log on disk (P2-8), or there are none to give.
        let spilled = if frame < self.kept_from { Some(self.spilled_final(frame)?) } else { None };
        if frame >= cut.at.frame {
            return match spilled {
                Some(v) => Some(self.with_pending(frame, v)),
                None => self.entries_at(frame).map(|v| v.to_vec()),
            };
        }
        let fin: Option<&Vec<SignedEntry>> = match &spilled {
            Some(v) => Some(v),
            None => self.final_by_frame.get(&frame),
        };
        if cut.at.height <= self.final_heads.at.height {
            // The final cut or an older final one: its final log is the final entries its heads include.
            let all = fin.map(|v| v.as_slice()).unwrap_or(&[]);
            return Some(all.iter().filter(|e| cut.includes(&e.entry.chain, e.entry.seq)).cloned().collect());
        }
        // The ancestry, as a fresh build would take it: `None` here is `None` there (a cut under two parents, or one
        // whose branch a commit abandoned).
        let (chain, ids) = self.ancestry_ids(cut)?;
        self.fold(&chain, &ids).ok()?;
        let memo = self.root_cache.borrow();
        let more = memo.as_ref().expect("the fold keeps it").by_frame.get(&frame).into_iter().flatten();
        let more = more.filter(|(i, _)| *i < chain.len()).map(|(_, e)| e);
        let mut out: Vec<SignedEntry> = fin.into_iter().flatten().chain(more).cloned().collect();
        self.order(&mut out);
        Some(out)
    }

    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        if frame < self.kept_from {
            return None;
        }
        Some(self.view_by_frame.get(&frame).map(|v| v.as_slice()).unwrap_or(&[]))
    }

    fn kept_from(&self) -> Frame {
        self.kept_from
    }

    fn keep_final_from(&mut self, cv: Frame, floor: Frame) {
        self.keep_cv = self.keep_cv.max(cv);
        self.keep_floor = self.keep_floor.max(floor);
        self.trim();
    }

    fn take_changed_from(&mut self) -> Option<Frame> {
        // The held frames rotate (S2 v1.28), with their short sets and overflow flags: what the trim held since the
        // previous take is read by the advance taking this change; what it held before that, which that advance read,
        // goes.
        let old = std::mem::take(&mut self.held_below[1]);
        self.held_bytes = self.held_bytes.saturating_sub(old.values().flatten().map(entry_bytes).sum());
        self.held_below[1] = std::mem::take(&mut self.held_below[0]);
        self.held_short[1] = std::mem::take(&mut self.held_short[0]);
        self.held_short_over = [false, self.held_short_over[0]];
        self.changed_from.take()
    }

    /// The lowest, over every present member and every chain of it held here, of the stamp its contiguous prefix
    /// reaches (S2 v1.15): the highest stamp through the final head or the linked head beyond it. A member with no
    /// chain held counts from its admission frame, or from the first frame this member knows if it has none (its
    /// entries below it are void, `BeforeAdmission`). `None` only with no members; never back.
    ///
    /// Every chain counts, an old one too: a member that started a new chain (a restart from its save) leaves its old
    /// chain's last stamp holding the horizon there (@engine-architect's L2). That's bounded: `keep_from` keeps entries
    /// only down to the time cap, and below it the replica's last resort applies. P2-3's announcements let it stop: a
    /// chain held through the head its author last announced counts from the announcement's next-stamp frame, which
    /// also lets the horizon pass an idle author. A chain announced but not held at all counts from the admission
    /// frame, and this member's own chains from its own next-stamp frame.
    fn horizon(&self) -> Option<Frame> {
        let low = self.cfg.members.iter().map(|m| self.member_horizon(m)).min();
        let h = low.max(self.horizon_high.get());
        self.horizon_high.set(h);
        h
    }

    /// The tail of the replica's history below its floor (S2 v1.15): entries from it on are kept in memory, down to
    /// the time cap (below it, `entries_spilled` will serve them from disk, P2-8).
    fn keep_from(&mut self, tail: Frame) {
        self.keep_tail = Some(self.keep_tail.map_or(tail, |t| t.max(tail)));
        self.trim();
    }

    /// The network arrival, also for an entry that then waited in its author's queue: such an entry first reaches
    /// the replica at its admission, possibly seconds later, so a recency check on arrival would mute its effects
    /// (@design-reviewer's N2 on 57c9b27b).
    fn arrived_at(&self, entry: &EntryRef) -> Option<HostTime> {
        self.arrived.get(entry).copied()
    }

    /// (S2 v1.15, P2-8.) Below `kept_from`: the frame's final entries from the spill, with any still in memory there
    /// (made final since the frame was spilled) and the pending ones served at it, in `entries_at`'s order. `None`
    /// without a spill, at or above `kept_from`, or for a frame the spill no longer covers; below `kept_from` that
    /// counts in `spill_misses` (only here: this is the late re-run's read, @fable-reviewer's M1 on d8f524ae0).
    fn entries_spilled(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        // Below the node's start frame no spill ever covers (a joiner's below E): no miss (@fable-reviewer's Low).
        if frame >= self.kept_from || frame < self.started_at {
            return None;
        }
        let Some(v) = self.spilled_final(frame) else {
            self.spill_misses.set(self.spill_misses.get() + 1);
            return None;
        };
        Some(self.with_pending(frame, v))
    }

    /// (S2 v1.28) Below `kept_from`: the frame's entries still in memory, final ones not trimmed yet, those the hold
    /// keeps (`held_below`, through the take that reports them) and the pending ones served at it, in `entries_at`'s
    /// order; `None` for a frame the hold's cap cut short (any frame, once the short set overflowed), or one a spill
    /// no longer covers. Not the frame's set (a joiner never received the log below its join cut): only the replica's
    /// note of entries its import lacks reads it (@fable-reviewer's proposal, the joiner refresh item). `None` at or
    /// above `kept_from`.
    fn entries_held(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        if frame >= self.kept_from {
            return None;
        }
        // A frame the cap cut short answers None, never part of it; past the short set's bound, every frame does.
        if self.held_short_over.contains(&true) || self.held_short.iter().any(|s| s.contains(&frame)) {
            return None;
        }
        // A frame a spill held and no longer covers (below its `low` since, or broken), not in the hold: its final
        // entries may be gone, so None, never part of it (@fable-reviewer's Medium on 0e04bef6c).
        let held = self.held_below.iter().any(|slot| slot.contains_key(&frame));
        if !held && frame >= self.started_at && self.spill.as_ref().is_some_and(|s| !s.borrow().covers(frame)) {
            return None;
        }
        // Final ones in memory, then the held ones (rotated by `take_changed_from`), then the pending ones.
        let mut v = self.final_by_frame.get(&frame).cloned().unwrap_or_default();
        for slot in &self.held_below {
            v.extend(slot.get(&frame).into_iter().flatten().cloned());
        }
        Some(self.with_pending(frame, v))
    }

    /// (S2 v1.29) From the chain log, which nothing prunes, so it always answers: [`past_by_chain`].
    fn entries_past(
        &self,
        heads: &[pe_seams::ChainHead],
        below: Frame,
    ) -> Option<Vec<(pe_seams::ChainId, u64, Frame)>> {
        Some(past_by_chain(&self.log, heads, below))
    }

    /// The reason a final cut voided `entry` for, kept as long as its frame (S2 v1.6). `None` for an entry no final
    /// cut voided, or one stamped below `kept_from`.
    fn void_reason(&self, entry: &EntryRef) -> Option<pe_seams::agree::VoidReason> {
        self.void_reasons.get(entry).map(|(_, r)| *r)
    }
}

impl Agreement for Node {
    fn line(&self) -> LineId {
        self.cfg.line
    }

    /// pe-app paces hand entries on this (S3 v1.5). The provided default is `false`, so without this override pe-app
    /// would never pace (gate item 3 for the first two-machine run).
    fn backlogged(&self) -> bool {
        Node::backlogged(self)
    }

    fn stepped(&mut self, frame: Frame) {
        self.stepped = Some(self.stepped.map_or(frame, |s| s.max(frame)));
    }

    /// S3 v1.11: pe-app's inviter reads these, so the defaults (0, `None`) would leave every join unstarted.
    fn epoch(&self) -> u64 {
        Node::epoch(self)
    }

    fn epoch_start(&self) -> Option<Vec<u8>> {
        Node::epoch_start(self).map(<[u8]>::to_vec)
    }

    fn submit(&mut self, entry: pe_seams::Entry) -> Result<SignedEntry, SubmitError> {
        if entry.author != self.me || entry.line != self.cfg.line {
            return Err(SubmitError::NotNext);
        }
        entry.check_shape().map_err(SubmitError::Shape)?;
        let key = ChainKey { author: entry.author, chain: entry.chain };
        match self.my_head {
            None if entry.seq == 1 => {}
            Some((k, seq, id)) if k == key && entry.seq == seq + 1 && entry.prev == Some(id) => {}
            _ => return Err(SubmitError::NotNext),
        }
        // Stamped below the final frame is no refusal (S3 v1.20): it is applied at its stamp.
        if self.left {
            return Err(SubmitError::AfterLeave);
        }
        // Never sign an entry that would be void as back-stamped (S3 v1.7): the caller re-stamps at its present.
        if let Some((k, _, id)) = self.my_head
            && self.log.get(&k, &id).is_some_and(|h| entry.stamp < h.entry.stamp)
        {
            return Err(SubmitError::BelowOwnStamp);
        }
        // Never sign more than the rate allows for the stamps (@fable-reviewer's trap 3): an honest chain then always
        // fits the implausible-pair rule, which allows twice the burst. Retryable at a later stamp.
        #[cfg(test)]
        let unbudgeted = self.own_unbudgeted;
        #[cfg(not(test))]
        let unbudgeted = false;
        let tokens = if unbudgeted || self.core.mutated(Mutation::RateLimitRemoved) {
            None
        } else {
            let b = self.cfg.rate_budget(self.rate_hz);
            let cap = b.burst as u64 * 1000;
            let per_frame = (b.per_s.max(1.0) * 1000.0 / self.rate_hz.max(1) as f64) as u64;
            let (t, last) = self.own_tokens.unwrap_or((cap, entry.stamp));
            let t = t.saturating_add(per_frame.saturating_mul(entry.stamp.0.saturating_sub(last.0))).min(cap);
            // A player's input is never refused or delayed by the own budget (v0.1.3 P2-2, coordinator 11-30 after
            // @fable-reviewer): a machine at a third of full speed stamps several inputs a frame. It is signed and counts,
            // the tokens bottoming out at zero. API and script callers (every other class) keep OverRate, "not signed
            // yet, try again".
            if t < 1000 && entry.class != Class::Input {
                return Err(SubmitError::OverRate);
            }
            Some((t.saturating_sub(1000), entry.stamp.max(last)))
        };
        let e = entry.sign(self.signer.as_ref());
        let id = e.id();
        let now = self.now;
        if self.hold(e.clone(), self.me, now).is_err() {
            return Err(SubmitError::NotNext);
        }
        self.my_head = Some((key, e.entry.seq, id));
        if tokens.is_some() {
            self.own_tokens = tokens;
        }
        self.left |= is_leave(&e);
        self.note_own(e.entry.seq);
        if let Some(Some(pe_seams::Remove { key, reason: pe_seams::RemoveReason::Silent })) = pe_seams::Remove::of(&e) {
            // A signed silence vote: the next one against `key` is due `silence_s` from now.
            let ns = (self.cfg.silence_s.max(0.0) * 1e9) as i64;
            self.voted.insert(key, self.now.0.saturating_add(ns));
        }
        self.send_all(Lane::Action, &Wire::Entries(vec![e.clone()]), &[]);
        Ok(e)
    }

    fn receive(&mut self, from: PeerId, lane: Lane, bytes: &[u8], at: HostTime) -> Result<(), Fault> {
        let _ = lane;
        if !self.cfg.members.contains(&from) && !self.former.contains(&from) {
            return Err(self.fault(from, None, FaultKind::NotMember, "not a member".into()));
        }
        let w = match codec::decode(bytes) {
            Ok(w) => w,
            Err(_) => return Err(self.fault(from, None, FaultKind::Malformed, "undecodable message".into())),
        };
        // After silence from this peer, its entries stamped before now are an outage's backlog. They are admitted
        // without a token up to the silence's length at the author's rate (F3 K8): a flush taken at the token rate
        // spread over seconds, and each tick's batch rolled the replica back by the outage's length (6.2-6.6 s
        // without a view after a 10 s blackout at 500 balls, @engine-architect).
        // A forwarded message says nothing of its origin's link to this member (scale fix 5.1).
        let silence =
            if self.relaying.is_some() { None } else { self.heard.insert(from, at).map(|t| at.0.saturating_sub(t.0)) };
        // A peer heard first, or again after a silence (its link back, say): it hears this member's heads at once, as
        // sends to a lost connection were dropped (@shader-lang's pe-net audit, L1/L2; v0.1.3 P2-3).
        if self.relaying.is_none()
            && from != self.me
            && self.cfg.members.contains(&from)
            && silence.is_none_or(|ns| ns > outage_silence_ns(self.cfg.outage_silence_s))
        {
            self.send_heads(Some(from));
        }
        if let Some(ns) = silence.filter(|ns| *ns > outage_silence_ns(self.cfg.outage_silence_s))
            && let Some(p) = self.frame_of(at)
        {
            // At the arrival's frame, as the lateness sample is (@design-reviewer's N1 on 57c9b27b): on a late read
            // the present would count entries that arrived on time as backlog.
            self.outage_mark.insert(from, p);
            let b = self.cfg.rate_budget(self.rate_hz);
            // The silence is also the author's budget's: at n >= 3 an author silent on this link but sending through a
            // relay spent its tokens meanwhile (@design-reviewer's Medium). An author with no entry
            // checked against its budget yet gets none (@world-chunks).
            let ns = self.budget.get(&from).map_or(0, |(_, last)| ns.min(at.0.saturating_sub(last.0)));
            // Less the burst: the tokens refill by up to that much over the silence, so the two together admit no
            // more than the silence at the author's rate, however often it goes quiet.
            let allow = (ns as f64 / 1e9 * b.per_s - b.burst as f64).max(0.0).ceil() as u64;
            // If this silence's backlog already came by another path and set the allowance (v0.1.3 B2), the budget's
            // gap reads only the time since those entries: the allowance then only rises, never cancels what is left.
            let since = at.0.saturating_sub(silence.unwrap_or(0));
            self.set_outage_allow(from, allow, at.0, since);
        }
        // (B), scale fix 5.1: a core message another member forwarded from its origin, processed as the origin's (its
        // signature is checked as ever), once: a forwarded message is never forwarded again.
        if let Wire::Relayed { origin, inner } = w {
            if self.relaying.is_some() || origin == from || origin == self.me || !self.cfg.members.contains(&origin) {
                return Ok(());
            }
            self.relaying = Some(from);
            let r = self.receive(origin, lane, &inner, at);
            self.relaying = None;
            return r;
        }
        // (B): what this member gets first-hand from a member others hear nothing from goes on to them. Core messages
        // here, entries once held (`relay_entry`).
        if self.relaying.is_none()
            && let Some(subs) = self.relay_subs.get(&from).filter(|s| !s.is_empty())
            && let Wire::Core(m) | Wire::Epoch(_, m) = &w
            && m.forwardable()
        {
            let b = Bytes::from(codec::encode(&Wire::Relayed { origin: from, inner: bytes.to_vec() }));
            for c in subs.iter().filter(|c| **c != from) {
                self.out.push(Outgoing { to: *c, lane: Lane::Protocol, bytes: b.clone() });
            }
        }
        // A core message counts only in its own epoch (agreement.md 8): the current one, or the previous one while its
        // core is kept to finish E's suffix. Any other epoch's is dropped, without a fault: honest members lag.
        let (epoch, w) = match w {
            Wire::Epoch(e, m) => (Some(e), Wire::Core(m)),
            Wire::Core(m) => (Some(0), Wire::Core(m)),
            other => (None, other),
        };
        if let (Some(e), Wire::Core(m)) = (epoch, &w)
            && e != self.core.epoch()
        {
            if let Some(old) = self.old_epoch.as_mut().filter(|o| o.core.epoch() == e) {
                let _ = old.core.receive(from, m.clone(), at, self.verifier.as_ref());
                self.tick_old_epoch();
            } else if e > self.core.epoch() && self.cfg.members.contains(&from) {
                // A member of this epoch is in a later one: this member missed the reconfiguring cut that ended its
                // own. It asks that member for the certificate (agreement.md 8), and keeps the message to replay.
                self.note_later(from, e, m.clone(), at);
            } else if let core::Msg::Fetch(id) = m
                && let Some(p) = self.retired.iter().find(|r| r.epoch == e).and_then(|r| r.bodies.get(id))
            {
                // A block of an epoch this member ended, for a member that is catching up to its end.
                let m = core::Msg::Propose(p.clone());
                let w = if e == 0 { Wire::Core(m) } else { Wire::Epoch(e, m) };
                self.out.push(Outgoing { to: from, lane: Lane::Protocol, bytes: Bytes::from(codec::encode(&w)) });
            } else if let core::Msg::FetchAfter { after, height } = m
                && e < self.core.epoch()
            {
                // The same ranged catch-up through an ended epoch (@fable-reviewer): from its committed bodies, or
                // NotKept once they're gone (dropped past RETIRED_EPOCHS, or trimmed), so the asker can be told.
                let room = self.range_served.room(from, self.now.0);
                let answer = match self.retired.iter().find(|r| r.epoch == e) {
                    Some(r) if !r.order.is_empty() => {
                        let &(top, top_h, _) = r.order.back().expect("not empty");
                        core::range_from(&r.order, &r.bodies, (top, top_h), *after, *height, room)
                    }
                    _ => Some((core::Msg::NotKept { after: *after }, 0)),
                };
                if let Some((m, bytes)) = answer
                    && self.range_served.allow(from, bytes, self.now.0)
                {
                    let w = if e == 0 { Wire::Core(m) } else { Wire::Epoch(e, m) };
                    self.out.push(Outgoing { to: from, lane: Lane::Protocol, bytes: Bytes::from(codec::encode(&w)) });
                }
            }
            return Ok(());
        }
        if self.former.contains(&from) && !matches!(w, Wire::FetchEntries(_) | Wire::FetchRange { .. }) {
            return Ok(());
        }
        let r = match w {
            Wire::Core(m) => {
                // Heads beyond the cut in a vote, once the core has verified the vote: fetch what this member lacks, so
                // as leader it can include them. A hint only (@design-reviewer's Medium 2): such entries are not
                // solicited, so they pass the author's budget like any other, and the hint expires.
                // A timeout's heads count the same (the outage rule: an abstaining member's timeout carries them).
                let heads = match &m {
                    core::Msg::Vote(v) => (v.voter, v.heads.clone(), v.view, v.lateness.clone()),
                    core::Msg::Timeout(t) => (t.voter, t.heads.clone(), t.view, t.lateness.clone()),
                    _ => (from, Vec::new(), 0, Vec::new()),
                };
                let signed_by = matches!(m, core::Msg::Vote(_) | core::Msg::Timeout(_)).then_some((heads.0, heads.2));
                match self.core.receive(from, m, at, self.verifier.as_ref()) {
                    Ok(()) => {
                        let (voter, heads, view, lateness) = heads;
                        if let Some((voter, view)) = signed_by {
                            self.heard_vote(voter, view);
                        }
                        let mine = self.my_head.map(|(k, _, _)| k);
                        self.take_lateness(voter, view, mine, &lateness);
                        for h in heads {
                            let key = ChainKey { author: h.author, chain: h.chain };
                            if Some(key) == mine && voter != self.me {
                                let a = self.acked.entry(voter).or_default();
                                if h.seq > *a {
                                    *a = h.seq;
                                    self.sample_ack_delay(voter, h.seq, at.0);
                                }
                            }
                            if self.cfg.members.contains(&h.author) && h.author != self.me {
                                self.claim_from_vote(voter, key, h.seq);
                                self.note_vote_head(voter, key, h.seq);
                            }
                            if self.cfg.members.contains(&h.author) && !self.by_ref.contains_key(&h.entry) {
                                self.hint(voter, h.author, h.entry);
                            }
                        }
                        Ok(())
                    }
                    Err(f) => Err(self.fault(from, None, fault_kind(&f), format!("{f:?}"))),
                }
            }
            // Routed above: never reaches here.
            Wire::Epoch(..) | Wire::Relayed { .. } => Ok(()),
            Wire::RelayFor { author, on } => {
                self.serve_relay(from, author, on);
                Ok(())
            }
            Wire::RelayRefused { author } => {
                if self.relay_asks.get(&author).is_some_and(|a| a.peer == from) {
                    self.relay_asks.remove(&author);
                    self.relay_avoid.insert((author, from), self.now.0.saturating_add(RELAY_AVOID_NS));
                }
                Ok(())
            }
            Wire::EpochFinal { epoch } => {
                // Kept for a few epochs at most: a stray or forged one costs nothing more.
                if epoch > self.core.epoch().saturating_sub(1) && epoch <= self.core.epoch() + 4 {
                    self.settled.entry(epoch).or_default().insert(from);
                }
                Ok(())
            }
            Wire::FetchEpochCert { epoch } => {
                let due = self
                    .epoch_served
                    .get(&(from, epoch))
                    .is_none_or(|t| at.0.saturating_sub(*t) >= EPOCH_SERVE_EVERY_NS);
                if due && let Some(r) = self.retired.iter().find(|r| r.epoch == epoch) {
                    let w = Wire::EpochCert { epoch, proposals: r.proposals.clone(), top: r.top.clone() };
                    self.epoch_served.insert((from, epoch), at.0);
                    self.out.push(Outgoing { to: from, lane: Lane::Protocol, bytes: Bytes::from(codec::encode(&w)) });
                }
                Ok(())
            }
            Wire::EpochCert { epoch, proposals, top } => self.take_epoch_cert(from, epoch, proposals, top, at),
            Wire::Heads(h) => self.take_heads(from, h, at),
            Wire::FrameSig(f) => self.take_frame_sig(from, f, at),
            Wire::Progress { stepped, heads, holds } => {
                self.take_hint(from, holds);
                self.take_progress(from, stepped, heads, at);
                Ok(())
            }
            Wire::FetchPackage { id, from: start } => {
                let n = self.may_serve(from, MAX_FETCH, at);
                if let Some((p, intents)) = self.packages.chunk(&id, start, n) {
                    let w = Wire::Package { p, from: start, intents };
                    self.out.push(Outgoing { to: from, lane: Lane::Action, bytes: Bytes::from(codec::encode(&w)) });
                }
                Ok(())
            }
            Wire::Package { p, from: start, intents } => {
                let members = self.cfg.members.clone();
                if start == 0 && !self.packages.is_wanted(&p.id()) {
                    self.packages.on_offer(from, p, intents, at, &members, self.verifier.as_ref());
                } else {
                    self.packages.on_chunk(from, p, start, intents, at, &members, self.verifier.as_ref());
                }
                Ok(())
            }
            Wire::FetchEntries(ids) => {
                let es: Vec<SignedEntry> = ids
                    .iter()
                    .filter_map(|id| self.by_ref.get(id).and_then(|k| self.log.get(k, id)).cloned())
                    .collect();
                if !es.is_empty() {
                    let b = Bytes::from(codec::encode(&Wire::Entries(within_msg_bytes(es))));
                    self.out.push(Outgoing { to: from, lane: Lane::Action, bytes: b });
                }
                Ok(())
            }
            Wire::FetchRange { author, chain, from_seq, count } => {
                let key = ChainKey { author, chain };
                let count = self.may_serve(from, count as usize, at);
                let es: Vec<SignedEntry> = self
                    .by_seq
                    .get(&key)
                    .map(|m| {
                        m.range(from_seq..).take(count).filter_map(|(_, id)| self.log.get(&key, id).cloned()).collect()
                    })
                    .unwrap_or_default();
                // An answer starting above the asked seq (this member lacks it, or pruned it as final below `kept_from`)
                // still goes: under loss the asker lacks the entries above it too. Answering only from the asked seq
                // (@engine-architect's Low on P2-2 round 4) left a member dark on a 20 % lossy link final at frame 24
                // for good (stamps.rs, seed 71) [V]. Counted, so a hole no range can fill shows in a number
                // (@fable-reviewer).
                if es.first().is_some_and(|e| e.entry.seq != from_seq) {
                    self.range_above += 1;
                }
                if !es.is_empty() {
                    let b = Bytes::from(codec::encode(&Wire::Entries(within_msg_bytes(es))));
                    self.out.push(Outgoing { to: from, lane: Lane::Action, bytes: b });
                }
                Ok(())
            }
            Wire::Entries(es) => {
                let mut first_err = None;
                for e in es {
                    let author = e.entry.author;
                    match self.hold(e.clone(), from, at) {
                        Ok(true) if from == author => {
                            self.relay_entry(e, from);
                        }
                        Ok(_) => {}
                        Err(f) => {
                            first_err.get_or_insert(f);
                        }
                    }
                }
                self.check_unchecked(at);
                self.admit_deferred(at);
                first_err.map_or(Ok(()), Err)
            }
        };
        // Both act only on an `Ok` check: while a kept `Missing` holds (`kept_missing`) they are skipped here, with no
        // walk and no copy (a returner takes in about 1,000 messages a tick in pe-app); the tick's own calls check
        // afresh. Running them per message, not once a tick, keeps the outage rule's reaction: once a tick, the hostile
        // fuzzer's worst stand-still at n = 4 went from 2.0 to 2.7 s.
        if self.kept_missing() {
            let committed = self.core.committed().1;
            self.pinned_roots.retain(|c, _| c.height > committed);
        } else {
            self.note_abstention();
            self.recast_pinned();
        }
        self.pump();
        r
    }

    fn tick(&mut self, now: HostTime, clock: &dyn FrameClock) -> Vec<Outgoing> {
        self.now = now;
        let rate = clock.rate_hz();
        if rate != self.rate_hz {
            // The fault rule's span check starts again from entries stamped at the new rate.
            self.rate_since = clock.frame_at(now).unwrap_or(self.final_frame()).0;
            self.rate_anchor.clear();
        }
        self.rate_hz = rate;
        // (M2 F1, 4d) The signature interval at this rate: sig_every rounded to the cut grid.
        self.sigs.set_every(pe_seams::sig_interval(self.cfg.sig_every, self.cfg.cut_every(rate)));
        self.ticked = true;
        self.trim_budget = self.trim_per_tick;
        self.apply_budget = self.apply_per_tick;
        self.applied_this_tick = 0;
        if self.trim_pending {
            self.trim();
        }
        self.present = clock.frame_at(now);
        if let Some(p) = self.present {
            for k in &self.cfg.members {
                if *k != self.me {
                    self.acting.entry(*k).or_insert(p);
                }
            }
        }
        let present = self.sig_present();
        self.sigs.prune(present);
        // A pair with a member that left this epoch goes (@fable-reviewer's Low; F4 makes it "a member at the frame").
        self.sigs.retain_members(&self.cfg.members);
        self.end_import();
        self.check_unchecked(now);
        self.admit_deferred(now);
        self.ask_ranges();
        self.manage_relays();
        self.note_abstention();
        let heads = self.heads_beyond_final();
        self.core.set_timeout_heads(heads);
        self.report_lateness();
        self.core.tick(now, self.signer.as_ref());
        let lag = self.cut_lag_frames();
        let cap = match (self.backlog_cap(self.cap_parent()), self.progress_cap()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.send_progress();
        if self.heads_sent.is_none_or(|t| now.0.saturating_sub(t) >= HEADS_EVERY_NS) {
            self.send_heads(None);
        }
        // A member that left takes its announced chains out of the refetch (@fable-reviewer's Low).
        let members = &self.cfg.members;
        self.announced.retain(|k, _| members.contains(k));
        self.announced_sigs.retain(|k, _| members.contains(k));
        self.judge_led();
        self.ask_packages(now);
        self.push_offers(now);
        self.tick_old_epoch();
        self.trim_retired();
        self.greet_former();
        self.replay_later();
        self.ask_epoch_certs(now.0);
        let lead = self.core.lead();
        let reconfig = lead.as_ref().and_then(|l| self.reconfig_of(&l.parent.cut).ok().flatten());
        if let (Some(lead), Some(e)) = (&lead, reconfig) {
            // Past E: only suffix cuts, E's frame and heads, until E is final (agreement.md 8).
            if now >= lead.not_before {
                let cut = Cut {
                    at: CutRef { line: e.at.line, height: lead.parent.height() + 1, frame: e.at.frame },
                    heads: e.heads.clone(),
                };
                self.core.propose(cut, now, self.signer.as_ref(), self.verifier.as_ref());
            }
        } else if let Some(cut) = lead.as_ref().and_then(|l| self.core.split_cut_on(&l.parent.id())) {
            // A root split at this height: the same cut again, until the height is certified (L4', coordinator). The repair's revote is for that cut, and the episode stays one.
            if lead.as_ref().is_some_and(|l| now >= l.not_before) {
                self.core.propose(cut, now, self.signer.as_ref(), self.verifier.as_ref());
            }
        } else if let (Some(lead), Some(present)) = (lead, self.present) {
            // On the grid: the latest grid frame at or below the present less the lag, but not below the first grid
            // frame above the parent (the cut floor), and at or below the backlog cap (the outage rule) and the
            // progress cap (F3 S2). A cap at or below the parent's frame proposes nothing yet ([`plan_cut`]).
            let plan = plan_cut(
                present,
                lag,
                self.frames(self.cfg.cut_lag_floor_s).max(self.quorum_lag_frames().min(lag)),
                lead.parent.frame(),
                self.cfg.cut_every(self.rate_hz),
                cap,
                // At n < 4 (t = 0) the floor defends nothing and, at n = 3, moved cuts with one lossy member for mixed
                // results (@engine-architect's condition): only where a faulty member is in the fault model.
                !self.core.mutated(Mutation::NoCutFloor) && self.cfg.voters().len().saturating_sub(1) / 3 >= 1,
            );
            if let (true, CutPlan::Propose { frame, floored }) = (now >= lead.not_before, plan) {
                let waiting = self.merges_waiting(frame);
                let cut = cuts::build_until(&self.log, &lead.parent.cut, frame, &self.cfg.members, &|e| {
                    !waiting.is_empty() && waiting.contains(&(ChainKey::of(e), e.entry.seq))
                });
                self.note_led(&cut);
                if self.core.propose(cut, now, self.signer.as_ref(), self.verifier.as_ref()).is_some() && floored {
                    self.floored += 1;
                }
            } else if now >= lead.not_before && plan == CutPlan::Spare {
                // Only the cap stops a cut (coordinator: "no cut possible" isn't a failed leader): if the
                // view times out, its timeout doesn't grow the next one. The view isn't given up at once: the backlog
                // may arrive within it, and then this member proposes (measured: giving it up at once tripled the
                // final frame's longest stand-still on a 1.2 s one-way link).
                self.core.spare_view();
                // Counted when the lag alone would also have stopped it: before the floor such a view was neither
                // proposed nor spared (@fable-reviewer's 4b).
                let k = self.cfg.cut_every(self.rate_hz).max(1);
                let view = self.core.view();
                if present.0.saturating_sub(lag) / k * k <= lead.parent.frame().0 && self.floor_spared_view != view {
                    self.floor_spared_view = view;
                    self.floor_spared += 1;
                }
            }
        }
        self.recast_pinned();
        let missing = match self.candidate() {
            Some((_, Check::Missing(ids))) => ids,
            _ => Vec::new(),
        };
        self.want(missing);
        self.pump();
        std::mem::take(&mut self.out)
    }

    fn wants_roots(&self) -> Vec<Cut> {
        match self.candidate() {
            Some((p, Check::Ok)) if !self.held(p.block.frame()) && !self.lacks_package(&p.block.cut) => {
                vec![p.block.cut.clone()]
            }
            _ => Vec::new(),
        }
    }

    fn vote(&mut self, cut: &CutRef, root: Hash, self_test: SelfTest) -> VoteResult {
        // A verdict naming a split goes out signed, whatever becomes of the vote (S3 v1.3): only signed verdicts
        // count, so every member shows the same ones.
        if self_test.split().is_some() {
            self.core.report(self_test, self.signer.as_ref());
        }
        let result = self.cast(cut, root, self_test);
        if matches!(result, VoteResult::Voted | VoteResult::AlreadyVotedThisView)
            && cut.height > self.core.committed().1
        {
            self.pinned_roots.insert(*cut, (root, self_test));
        }
        self.pump();
        result
    }

    fn hold_votes_from(&mut self, frame: Frame) {
        *self.holds.entry(frame).or_default() += 1;
    }

    fn release_votes_from(&mut self, frame: Frame) {
        if let Some(n) = self.holds.get_mut(&frame) {
            *n -= 1;
            if *n == 0 {
                self.holds.remove(&frame);
            }
        }
    }

    /// By height (S3 v1.20, @fable-reviewer on 67e61e31b): every entry a final cut in `(from, to]` made final, at its
    /// stamp, which may lie below `from`'s frame. Ranges that chain cover each final entry exactly once.
    fn final_entries(&self, from: &CutRef, to: &CutRef) -> Option<Vec<SignedEntry>> {
        // The whole range must be kept and final: never a partial log.
        if from.frame < self.kept_from
            || to.height < from.height
            || to.frame < from.frame
            || to.frame > self.final_heads.at.frame
        {
            return None;
        }
        // How far below `from` the range reaches: an entry stamped below what is kept is served from disk (P2-8), so
        // the range isn't kept whole.
        let low = self.late_low.range(from.height + 1..=to.height).map(|(_, (_, l))| *l).min();
        if low.is_some_and(|l| l < self.kept_from) {
            return None;
        }
        let low = low.map_or(from.frame, |l| l.min(from.frame));
        let in_range =
            |e: &&SignedEntry| self.final_at.get(&place_of(e)).is_some_and(|h| *h > from.height && *h <= to.height);
        Some(self.final_by_frame.range(low..to.frame).flat_map(|(_, v)| v.iter().filter(in_range).cloned()).collect())
    }

    fn members(&self) -> Vec<MemberKey> {
        self.cfg.members.clone()
    }

    fn voters(&self) -> Vec<MemberKey> {
        self.cfg.voters()
    }

    fn package(&self, id: &PackageId) -> Option<(SignedCommitment, Vec<SignedIntent>)> {
        self.packages.get(id)
    }

    fn pin_history(&mut self, key: Hash, from: Frame) {
        self.pins.insert(key, from);
    }

    fn unpin_history(&mut self, key: &Hash) {
        self.pins.remove(key);
    }

    fn hold_merge(&mut self, package: PackageId, base: Frame) -> bool {
        // The bound counts in final-log frames from the merge's own final cut, so every member lapses alike. With no
        // record of the merge here (not accepted, or already out of the window) there is nothing to hold.
        let Some(&(_, accepted)) = self.merged.get(&package) else { return false };
        let until = Frame(accepted.0.saturating_add(2 * self.merge_window_frames()));
        self.held_merges.insert(package, (base, until));
        self.sync_kept();
        true
    }

    fn release_merge(&mut self, package: &PackageId) {
        if self.held_merges.remove(package).is_some() {
            self.sync_kept();
        }
    }
    fn offer_package(&mut self, p: SignedCommitment, intents: Vec<SignedIntent>) -> Result<PackageId, OfferError> {
        if p.p.segment.author != self.me {
            return Err(OfferError::NotMine);
        }
        let members = self.cfg.members.clone();
        let id = self.packages.insert(p, intents, &members, self.verifier.as_ref())?;
        // The voters fetch it now, before `M` exists: the next tick pushes the first chunk to each, unasked
        // (`push_offers`), and they ask for the rest. `M` follows from `take_protocol` once q voters hold it.
        self.own_offers.entry(id).or_insert(None);
        Ok(id)
    }

    fn awaiting_departure(&self) -> Vec<MemberKey> {
        self.tally.awaiting.iter().copied().collect()
    }

    fn not_heard(&self) -> pe_seams::agree::NotHeard {
        let Some(p) = self.present else { return Default::default() };
        let members = (self.cfg.members.iter())
            .filter(|k| **k != self.me)
            .map(|k| (*k, p.0.saturating_sub(self.acting.get(k).map_or(p.0, |f| f.0))))
            .collect();
        let rate = u64::from(self.rate_hz.max(1));
        let view_timeout = u64::try_from(self.core.timeout()).unwrap_or(0);
        let bound_ns = (NOT_RESPONDING_S * 1e9) as u64;
        let bound_ns = bound_ns.max(view_timeout.saturating_mul(2));
        pe_seams::agree::NotHeard {
            members,
            bound_frames: (bound_ns.saturating_mul(rate)).div_ceil(1_000_000_000),
            joining: self.joined.iter().copied().collect(),
        }
    }

    fn sign_frame(&mut self, point: pe_seams::SigPoint) {
        if !self.cfg.members.contains(&self.me) {
            return;
        }
        let Some(revision) = self.sigs.own(self.me, point) else { return };
        let mut f = crate::sigs::FrameSig {
            signer: self.me,
            frame: point.frame,
            digest: point.digest,
            root: point.root,
            revision,
            sig: pe_seams::Signature([0; 64]),
        };
        f.sig = self.signer.sign(&codec::frame_sig_signing_bytes(self.cfg.line, &f));
        self.send_all(Lane::Protocol, &Wire::FrameSig(f), &[]);
    }

    fn pair_states(&self) -> Vec<pe_seams::PairView> {
        self.sigs.pair_states()
    }

    fn sig_events(&mut self) -> Vec<pe_seams::SigEvent> {
        self.sigs.take_events()
    }

    fn sig_events_dropped(&self) -> u64 {
        self.sigs.events_dropped()
    }

    fn awaited(&self, frame: Frame) -> Vec<MemberKey> {
        self.cfg.members.iter().filter(|m| **m != self.me && self.member_horizon(m) < frame).copied().collect()
    }

    fn ready_root(&mut self, package: PackageId, x: CutRef, root: Hash) {
        self.landings.digest(package, x, root);
    }

    fn ready_reset(&mut self, package: &PackageId) {
        self.landings.reset(package);
    }

    fn landing(&self) -> Option<LandingView> {
        self.landings.view(&self.cfg.members, &self.cfg.voters())
    }

    fn would_land(&self, cut: &Cut) -> Option<(PackageId, CutRef, Hash)> {
        self.landing_at(cut)
    }

    fn take_protocol(&mut self) -> Option<Bytes> {
        if self.left || !self.cfg.members.contains(&self.me) {
            return None;
        }
        let now = self.now.0;
        // Every member offers a `Departed` for each key awaiting departure, whenever it joined the line.
        let awaiting = &self.tally.awaiting;
        self.departed_due.retain(|k, _| awaiting.contains(k));
        if let Some(k) = awaiting
            .iter()
            .find(|k| self.departed_due.get(*k).is_none_or(|t| now.saturating_sub(*t) >= DEPARTED_EVERY_NS))
            .copied()
        {
            self.departed_due.insert(k, now);
            return Some(pe_seams::Remove { key: k, reason: pe_seams::RemoveReason::Departed }.encode());
        }
        if let Some(k) = self.silence_vote_due() {
            return Some(pe_seams::Remove { key: k, reason: pe_seams::RemoveReason::Silent }.encode());
        }
        if let Some(m) = self.merge_due() {
            return Some(m);
        }
        self.landings.due(self.me, now).map(|r| r.encode())
    }

    fn leave_settled(&self) -> bool {
        if !self.left {
            return true;
        }
        // Left, and every remaining member has E final: they all told this one so for the epoch it ended. A member
        // admitted at the same E tells it once it has started from E (`Node::join`), so a leaver never hands the line
        // to a joiner that hasn't started (@design-reviewer's Low 1 on b84295a2).
        self.former.contains(&self.me)
            && self.settled.get(&self.core.epoch()).is_some_and(|s| self.cfg.members.iter().all(|m| s.contains(m)))
    }

    fn own_lateness(&self) -> Vec<pe_seams::LatenessReport> {
        let Some((mine, _, _)) = self.my_head else { return Vec::new() };
        let mut out: Vec<pe_seams::LatenessReport> = self
            .reported
            .iter()
            .filter(|(r, (_, k, _, _))| *k == mine && self.cfg.members.contains(r))
            .map(|(r, (_, _, frames, seq))| pe_seams::LatenessReport { reporter: *r, frames: *frames, seq: *seq })
            .collect();
        out.sort_unstable_by_key(|l| l.reporter);
        out
    }

    fn stats(&self) -> AgreeStats {
        AgreeStats {
            members: self.cfg.members.len(),
            quorum: self.core.quorum(),
            final_height: self.final_heads.at.height,
            final_frame: self.final_cut.as_ref().map(|c| c.cut.at.frame),
            unconfirmed_since: None,
            pending_entries: self.predicted.values().map(|v| v.len()).sum(),
            view: self.core.view(),
            recasts: self.recasts,
            implausible: self.implausible.values().sum(),
            cap_empties: self.cap_empties_total,
            cap_locked: {
                let (now, keep) = (self.now.0, self.lockout_ns());
                self.hold_bucket.values().filter(|b| Self::locked(b, now, keep)).count() as u64
            },
            spill_misses: self.spill_misses.get(),
            defer_store_broken: self.defer_store.as_ref().is_some_and(|st| st.broken()),
            defer_files_leaked: self.defer_store.as_ref().map_or(0, |st| st.leaked()),
            range_answers_above: self.range_above,
            sig_own_off_grid: self.sigs.own_off_grid(),
        }
    }

    fn events(&mut self) -> Vec<AgreeEvent> {
        std::mem::take(&mut self.events)
    }
}

/// One author's lateness samples: the last LATENESS_SAMPLES, and the largest per arrival frame over LATENESS_WINDOW_S.
type LateSamples = (std::collections::VecDeque<u64>, std::collections::VecDeque<(Frame, u64)>);

/// What a leader does with its view on the grid ([`plan_cut`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CutPlan {
    /// Propose a cut at `frame`; `floored` when the cut floor raised it above the lagged frame.
    Propose { frame: Frame, floored: bool },
    /// Only a cap stops the cut: the view's timeout, if it comes, doesn't grow the next one.
    Spare,
    /// No cut above the parent yet, and no cap to blame: wait within the view.
    Wait,
}

/// A leader's cut on the grid (`k` frames), on a parent at `parent`, at `present` with lag `lag`, under `cap` (the lower
/// of the backlog and progress caps). `floor_lag` (frames) is how far behind the present the floor stays: the floor
/// lag, or the quorum lag where that is more ([`Node::quorum_lag_frames`]).
///
/// The target is the present less the lag, on the grid. The lag follows how late entries reach this member, and one
/// author's entries move it, so a member fed stale stamps by one author, or on a slow link, led views with no target
/// above a low-lag leader's parent; its view timed out, and at n = 4 such views alternated with certified ones, so the
/// two-chain rule committed nothing for up to 50 s [V, pe-agree-one-hostile-member-at-n-4-can-stall-the]. So the
/// target is never below the first grid frame above the parent (the cut floor, v0.1.3), as long as that is at least
/// `floor_lag` behind the present; until it is, the leader waits. With the quorum lag in `floor_lag`, the floor only
/// overrides the lag that a minority of authors set: at n = 2 the floor never applies (two members on lossy links
/// finalized later with it [V, pe-app's lossy rows]), and under one author's stale stamps it does. Entries stamped
/// between the parent and the floor that haven't arrived go into a later cut. The caps apply after the floor: a cap at
/// or below the parent proposes nothing and spares the view, as before (the outage rule's backlog cap, 10c8cd1ea; F3
/// S2).
pub(crate) fn plan_cut(
    present: Frame,
    lag: u64,
    floor_lag: u64,
    parent: Frame,
    k: u64,
    cap: Option<Frame>,
    floor_on: bool,
) -> CutPlan {
    let k = k.max(1);
    let lagged = present.0.saturating_sub(lag) / k * k;
    let above = (parent.0 / k + 1) * k;
    let (target, floored) = if lagged > parent.0 || !floor_on {
        (lagged, false)
    } else if above <= present.0.saturating_sub(floor_lag) {
        (above, true)
    } else {
        (lagged, false)
    };
    let frame = cap.map_or(target, |c| c.0.min(target)) / k * k;
    if frame > parent.0 {
        CutPlan::Propose { frame: Frame(frame), floored: floored && frame == target }
    } else if target > parent.0 {
        CutPlan::Spare
    } else {
        CutPlan::Wait
    }
}

#[cfg(test)]
mod cut_floor_tests {
    use super::{CutPlan, Frame, plan_cut};

    // 60 Hz: the cut grid is 6 frames, the floor lag 3. A low-lag leader's parent at 438; this leader's lag is the 1 s
    // cap (60), so its lagged target, (present - 60) on the grid, is below the parent (@engine-architect's rows a-d).
    const K: u64 = 6;
    const FLOOR: u64 = 3;
    const PARENT: Frame = Frame(438);

    #[test]
    fn a_lagged_target_below_the_parent_proposes_the_first_grid_frame_above_it() {
        // (a) caps above the floor, the floor reachable: the floor, marked floored.
        for cap in [None, Some(Frame(450)), Some(Frame(1_000))] {
            assert_eq!(
                plan_cut(Frame(450), 60, FLOOR, PARENT, K, cap, true),
                CutPlan::Propose { frame: Frame(444), floored: true },
                "cap {cap:?}"
            );
        }
        // A lag that leaves the target above the parent is unchanged by the floor.
        assert_eq!(
            plan_cut(Frame(460), 4, FLOOR, PARENT, K, None, true),
            CutPlan::Propose { frame: Frame(456), floored: false }
        );
        // The floor off (the mutation, and the rule before v0.1.3): the view waits and times out.
        assert_eq!(plan_cut(Frame(450), 60, FLOOR, PARENT, K, None, false), CutPlan::Wait);
        // A quorum lag as high as the lag (n = 2, or most authors late): the floor stays that far back, so no floor.
        assert_eq!(plan_cut(Frame(450), 60, 60, PARENT, K, None, true), CutPlan::Wait);
        // A quorum lag between: the floor once it is that far behind the present.
        assert_eq!(plan_cut(Frame(450), 60, 10, PARENT, K, None, true), CutPlan::Wait);
        assert_eq!(
            plan_cut(Frame(454), 60, 10, PARENT, K, None, true),
            CutPlan::Propose { frame: Frame(444), floored: true }
        );
    }

    #[test]
    fn a_cap_at_or_below_the_parent_still_proposes_nothing_and_spares_the_view() {
        // (b) the backlog cap and (c) the progress cap reach `plan_cut` as their lower one; either at or below the
        // parent proposes nothing and spares the view, as before the floor (10c8cd1ea; F3 S2). The floor never lifts
        // a cut above a cap.
        for cap in [Frame(438), Frame(400), Frame(0)] {
            assert_eq!(plan_cut(Frame(450), 60, FLOOR, PARENT, K, Some(cap), true), CutPlan::Spare, "cap {cap:?}");
        }
        // A cap between the parent and the floor rounds down to the grid: at most the parent, so spared too.
        assert_eq!(plan_cut(Frame(450), 60, FLOOR, PARENT, K, Some(Frame(443)), true), CutPlan::Spare);
        // The lower of the two caps binds (here the progress cap below, the backlog cap above).
        let (backlog, progress) = (Frame(1_000), Frame(438));
        assert_eq!(plan_cut(Frame(450), 60, FLOOR, PARENT, K, Some(backlog.min(progress)), true), CutPlan::Spare);
    }

    #[test]
    fn a_floor_not_yet_reachable_waits_one_grid_step_well_inside_the_view() {
        // (d) present - floor lag below the floor: no proposal and no spare; a grid step later, the floor.
        assert_eq!(plan_cut(Frame(446), 60, FLOOR, PARENT, K, None, true), CutPlan::Wait);
        assert_eq!(
            plan_cut(Frame(447), 60, FLOOR, PARENT, K, None, true),
            CutPlan::Propose { frame: Frame(444), floored: true }
        );
        // With the floor lag alone, the longest such wait is a grid step plus the floor lag from the parent's frame,
        // well inside the shortest view timeout (the cadence plus the minimum timeout) at every rate, as below. With a
        // quorum lag above the floor lag (`floor_lag` is the larger), it is a grid step plus the quorum lag: near the
        // lag cap that can pass the view's timeout, and the view times out as it did before the floor, no worse
        // (@engine-architect's Low).
        let t = crate::core::Timing::default();
        for rate in [60u32, 72, 90, 120] {
            let line = pe_seams::LineId::origin();
            let genesis = pe_seams::agree::Cut {
                at: pe_seams::agree::CutRef { line, height: 0, frame: Frame(0) },
                heads: Vec::new(),
            };
            let c = super::NodeConfig::new(line, Vec::new(), genesis);
            let frames = c.cut_every(rate) + (c.cut_lag_floor_s * f64::from(rate)).ceil() as u64;
            let wait_ns = frames as i64 * 1_000_000_000 / i64::from(rate);
            assert!(wait_ns * 2 < t.cadence_ns + t.min_timeout_ns, "{rate} Hz: {wait_ns} ns");
        }
    }
}

#[cfg(test)]
mod outage_silence_tests {
    #[test]
    fn the_outage_silence_is_clamped() {
        use super::outage_silence_ns as f;
        assert_eq!(f(0.3), 300_000_000);
        assert_eq!(f(0.0), 50_000_000);
        assert_eq!(f(-1.0), 50_000_000);
        assert_eq!(f(f64::NAN), 300_000_000);
        assert_eq!(f(f64::INFINITY), 10_000_000_000);
    }
}

#[cfg(test)]
mod tally_tests {
    use super::*;

    /// @design-reviewer's L2 on 544655cf: k was alive at the frame of its newest final entry, so a vote stamped at that
    /// frame is stale (the tie goes to k staying), and an entry of k drops the votes stamped at or before it.
    #[test]
    fn a_vote_stamped_at_ks_newest_entry_is_stale() {
        let (k, v) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let mut t = Tally::new(Frame(10));
        assert!(t.stale(&k, Frame(9)), "below the epoch's first cut");
        t.heard(k, Frame(20));
        assert!(t.stale(&k, Frame(20)), "stamped at k's newest entry");
        assert!(!t.stale(&k, Frame(21)));
        assert_eq!(t.count(k, v, Frame(21)), 1);
        t.heard(k, Frame(21));
        assert!(!t.votes.contains_key(&k), "an entry of k at the vote's frame keeps it");
    }

    /// The coordinator's ruling on case 1: silence votes against a non-voter count together only within the window.
    #[test]
    fn silence_votes_against_a_non_voter_count_only_within_the_window() {
        let k = MemberKey([1; 32]);
        let v: Vec<MemberKey> = (2..6).map(|b| MemberKey([b; 32])).collect();
        let mut t = Tally::new(Frame(0));
        assert_eq!(t.count_within(k, v[0], Frame(100), 120), 1);
        assert_eq!(t.count_within(k, v[1], Frame(400), 120), 1, "a vote 300 frames older still counted");
        assert_eq!(t.count_within(k, v[2], Frame(500), 120), 2);
        assert_eq!(t.count_within(k, v[0], Frame(520), 120), 3, "a fresh vote by the first voter counts again");
        assert_eq!(t.count_within(k, v[3], Frame(300), 120), 3, "an old vote counts nothing");
    }

    /// @design-reviewer's M1 on Part 1: a demotion from k's old lag no longer counts once k is heard after it, so later
    /// votes reaching q don't demote a k that caught up.
    #[test]
    fn a_demotion_vote_goes_stale_once_k_is_heard_after_it() {
        let k = MemberKey([1; 32]);
        let v: Vec<MemberKey> = (2..6).map(|b| MemberKey([b; 32])).collect();
        let mut t = Tally::new(Frame(10));
        t.heard(k, Frame(20));
        assert!(t.stale(&k, Frame(20)));
        assert_eq!(t.count_demote(k, v[0], Frame(100)), 1);
        t.heard(k, Frame(100));
        assert!(!t.demote.contains_key(&k), "k caught up to the vote's frame");
        assert!(t.stale(&k, Frame(100)), "a vote at k's newest entry is stale");
        assert_eq!(t.count_demote(k, v[1], Frame(200)), 1, "the old vote still counted");
        assert_eq!(t.count_demote(k, v[2], Frame(201)), 2);
        t.heard(k, Frame(200));
        assert_eq!(t.demote[&k].len(), 1, "only the vote after k's newest entry is left");
    }
}

#[cfg(test)]
impl Node {
    /// Keep at most `bytes` of committed bodies, as `NodeConfig::body_bytes` would.
    pub(crate) fn set_body_cap(&mut self, bytes: usize) {
        self.cfg.body_bytes = bytes;
        self.core.set_body_cap(bytes);
    }

    /// As if this member's ended epochs had been trimmed to nothing (`drop` false) or dropped past
    /// `RETIRED_EPOCHS` (`drop` true).
    pub(crate) fn forget_retired(&mut self, drop: bool) {
        if drop {
            self.retired.clear();
        } else {
            for r in self.retired.iter_mut() {
                r.order.clear();
                r.bytes = 0;
            }
        }
    }
}

/// [`Node::checked_candidate`]'s kept answer: the check of proposal `key.2` with the final block `key.1` in epoch
/// `key.0`, and, for a `Missing`, the names it gave that are still absent.
struct CheckMemo {
    key: (u64, BlockId, BlockId),
    /// The proposal's height.
    height: u64,
    /// When the check was walked (the tick's host time).
    walked: HostTime,
    check: Check,
    absent: HashSet<EntryRef>,
}

/// (S2 v1.29; the rung-2 item) Each chain's entries in `log` past `heads` (from a chain's start where `heads` doesn't
/// name its id), ranged by seq ([`ChainLog::after`]) so a fork or a hole past the head doesn't stop it, filtered on a
/// stamp below `below` along the whole chain (a back-stamped one can follow a higher stamp), as (chain, seq, stamp),
/// sorted (@shader-lang's read). A key whose chain id `heads` names under another author is skipped, as a cut skips it
/// (`cuts::build`: it can't link to the real chain's start, so no cut includes those entries), or a forger's entries
/// would be noted as the honest chain's (@shader-lang's review of 0e35326cc).
pub(crate) fn past_by_chain(
    log: &ChainLog,
    heads: &[pe_seams::ChainHead],
    below: Frame,
) -> Vec<(pe_seams::ChainId, u64, Frame)> {
    let mut out = Vec::new();
    for key in log.keys() {
        let named = heads.iter().find(|h| h.chain == key.chain);
        if named.is_some_and(|h| h.author != key.author) {
            continue;
        }
        let from = named.map_or(0, |h| h.seq);
        let past = log.after(&key, from).into_iter().filter(|e| e.entry.stamp < below);
        out.extend(past.map(|e| (key.chain, e.entry.seq, e.entry.stamp)));
    }
    out.sort();
    out.dedup();
    out
}
