//! The member's agreement node: seam S3 ([`Agreement`]) and the replica's [`EntrySource`], over the chains
//! ([`pe_log::ChainLog`]). Since M2 F6 there is no vote: frame signatures ([`crate::sigs`]) show where members' worlds
//! part, and the vote's consensus core, cut rules, epochs and merges are gone (step 5 removed the last of their seam
//! methods; the cut methods on [`EntrySource`] go in a later piece).
//!
//! - **Entries:** a member's own go to every member at once. They are not relayed (scale fix 5.1: a relay copies each
//!   entry onto about n² links); [`NodeConfig::relay`] turns the old fast path back on. Entries a head announcement or
//!   a gap shows that this member lacks are fetched by name, and asked again after a while.
//! - **The log the replica reads:** per frame, every linked entry the member filter serves, at its stamp, however late
//!   it came (S3 v1.20, stamps alone; a back-stamped one is void). Same-frame order, a function of the set alone: the
//!   seeded rank (D37), then the author, chain and seq.
//! - **The history horizon** (S2 v1.15): the lowest, over every present member's chains, of the stamp its contiguous
//!   prefix reaches here. Frames below it are settled.
//! - **Membership** (M2 F4b): `Admit`, `Leave` and kicks are folded by stamp into the present set.
//! - **Retention** (the pe-log trim): each chain keeps in memory what lies above its floor, `keep_s` back from the
//!   present; below it entries are read from the entry log on disk, and a fork stamped below the refork window moves
//!   no prediction ([`REFORK_WINDOW_S`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bytes::Bytes;
use pe_log::{ChainKey, ChainLog, Inserted, Rejected};
use pe_seams::GovTable;
use pe_seams::agree::{AgreeCounts, AgreeEvent, AgreeStats, Agreement, Cut, CutRef, Outgoing, Rebased, SubmitError};
use pe_seams::statement::KeptAside;
use pe_seams::tie_rank;
use pe_seams::told::AboutActs;
use pe_seams::{
    ChainId, Class, EntryRef, EntrySource, Fault, FaultKind, Frame, FrameClock, Hash, Hasher, HostTime, Lane, LineId,
    MemberKey, PeerId, SignedEntry, Signer, Verifier,
};

use crate::codec::{self, MAX_FETCH, Wire};
use crate::core::{self, Timing};
use crate::mutants::Mutation;

mod for_all;
mod gaps;
mod holding;
/// What the log on disk is kept for, and what goes when its drive is nearly full (M3 A8 1f).
mod keeps;
pub(crate) mod log_keep;
pub(crate) mod numbers;
/// An author's announcements before the newest one, while an entry that only the newest names is missing.
mod promises;
mod pruned;
mod stating;
mod telling;
use log_keep::{Moved, PastHead};

/// The NoSignatureCheck mutation's verifier.
struct AcceptAll;

impl Verifier for AcceptAll {
    fn verify(&self, _: &MemberKey, _: &[u8], _: &pe_seams::Signature) -> bool {
        true
    }
}

/// [`Node::with_spoilt_statements`].
#[cfg(any(test, feature = "test-util"))]
pub type Spoils = Box<dyn FnMut(&mut pe_seams::statement::Stated) -> bool + Send>;

/// [`NodeConfig::first_phase`]'s default: an `Input` entry applies first, as in pe-replica's mock world.
pub fn input_class_first(e: &SignedEntry) -> bool {
    e.entry.class == Class::Input
}

/// (M2 F6.) Where a joiner's node starts: the image's frame, the agreed table of roles there (as the world's snapshot
/// gives it), and the heads at that frame, each chain's last entry the image includes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinBase {
    pub frame: Frame,
    pub table: GovTable,
    pub heads: Vec<pe_seams::ChainHead>,
}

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
    /// What the table of roles starts with beside the members: who comes in as what, and what was kept of it. pe-app sets it,
    /// as the world's own table has it; with [`NodeConfig::new`]'s everybody comes in as an admin.
    pub genesis_table: GovTable,
    /// The world model's apply phase (M2 F4b, the member filter): whether an entry applies in its frame's first phase,
    /// before every other entry of the frame, as pe-world's hand inputs do. The filter judges such an entry against
    /// the membership table at its frame, and every other entry against the table just before its place, as the
    /// world does. pe-app sets pe-world's rule; the default is `Class::Input`, as pe-replica's mock world.
    pub first_phase: fn(&SignedEntry) -> bool,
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
    /// (Stamp-ahead item) How far past this member's present an entry's stamp may be and still take effect at once,
    /// seconds. Beyond it the entry links in chain order as any entry does, but is held back: it takes no effect at
    /// its frame until the present comes within this of its stamp ([`Node::release_ahead`]). Local: it only times
    /// when a far-ahead entry takes effect here; every member links it and voids its back-stamped successors alike.
    /// At least [`MIN_STAMP_AHEAD_S`] plus `frame_tolerance_s` ([`NodeConfig::validate`]).
    pub stamp_ahead_s: f64,
    /// How long one unanswered wait halves an author's later waits, seconds (the halving memory, agreement.md 3).
    /// Local: it only chooses how long this member, as leader, waits. Past it the halving lapses, so an honest member
    /// that restarted on new chains, whose old gaps can never fill, is waited for in full again (@fable-reviewer).
    pub halving_keep_s: f64,
    /// Ask again for missing entries after this long, ns.
    pub fetch_retry_ns: i64,
    /// (Row 5's tick budget, @engine-architect) The host time a tick may spend taking in received entries (their
    /// checks, holds and links), ns; the rest wait, in order, for the next tick. A relink's range answers arrive in
    /// bursts, and the serve budget sets its rate anyway, so spreading them costs no drain time. Local. Unlimited by
    /// default; pe-app's nodes take 4 ms ([`INGEST_BUDGET_NS`], its `world_node`). That is for a tick of a 60th of a second:
    /// one that comes later has as much more ([`budget_after`]).
    pub ingest_budget_ns: i64,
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
    /// (M2 F1, S3 v1.26.) `N`: members sign their state every this many frames ([`crate::sigs`]). Counted in frames, so
    /// it means the same at any speed (design note 2.1: 120, a world setting). Members with different intervals sign
    /// different frames and never compare.
    pub sig_every: u64,
    /// (Regions, step 3d) Members state their parts of the world every this many frames ([`crate::statements`]), rounded to
    /// the cut grid as `sig_every` is. 0 where everybody holds the whole world: then nothing is stated.
    pub state_every: u64,
    /// (Regions, step 5) Members send each other only what concerns the one it goes to, so chains have gaps for good, and
    /// linking goes past them (`node/gaps.rs`). Only where members state their parts, as the numbers that tell what is
    /// missing.
    pub parts_only: bool,
    /// A planted defect for the harness's mutation tests (feature `mutants` only).
    #[cfg(feature = "mutants")]
    pub mutation: Option<crate::mutants::Mutation>,
}

/// A start configuration [`NodeConfig::validate`] refuses.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ConfigError {
    /// (M2 F1) `sig_every` is 0.
    SigEvery,
    /// (Stamp-ahead item) `stamp_ahead_s` is below [`MIN_STAMP_AHEAD_S`] plus `frame_tolerance_s`, or NaN.
    StampAhead { stamp_ahead_s: f64 },
    /// (The trim) `keep_s` is below [`REFORK_WINDOW_S`] plus [`REFORK_MARGIN_S`], or NaN.
    KeepBelowRefork { keep_s: f64 },
}

/// (The trim) The refork window and `keep_s`'s margin above it: protocol constants, defined in pe-seams so the replica's
/// outcome window ([`pe_seams::agree::OUTCOMES_WINDOW_S`]) is derived from them (main had no cap).
pub use pe_seams::agree::{REFORK_MARGIN_S, REFORK_WINDOW_S};

/// (Stamp-ahead item) The largest stamp lead an honest driver uses, seconds: pe-app's `LeadConfig::MAX_LEAD`, which
/// pe-app asserts is no larger. `stamp_ahead_s` is at least this plus the frame tolerance.
pub const MIN_STAMP_AHEAD_S: f64 = 3.0;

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
            genesis_table: GovTable::default(),
            first_phase: input_class_first,
            members,
            genesis,
            timing: Timing::default(),
            frame_tolerance_s: 0.1,
            cut_lag_s: 0.25,
            cut_lag_floor_s: 0.05,
            cut_lag_cap_s: 1.0,
            cut_lag_margin_s: 0.05,
            outage_silence_s: 0.3,
            stamp_ahead_s: 10.0,
            halving_keep_s: 300.0,
            fetch_retry_ns: 500_000_000,
            ingest_budget_ns: i64::MAX,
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
            sig_every: 120,
            state_every: 0,
            parts_only: false,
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
    /// entries; also the size of a few per-author buckets (the check budget, an outage's allowance). Not a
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
            // In the world's root at frame 0.
            genesis_table: _,
            // The world model's rule, fixed by the build like the model itself.
            first_phase: _,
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
            // Members with different intervals sign different frames.
            sig_every,
            state_every,
            // Whoever gets only a part and waits for the rest never settles.
            parts_only,
            // Local.
            cut_lag_s: _,
            cut_lag_floor_s: _,
            cut_lag_cap_s: _,
            cut_lag_margin_s: _,
            outage_silence_s: _,
            stamp_ahead_s: _,
            halving_keep_s: _,
            fetch_retry_ns: _,
            ingest_budget_ns: _,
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
        // v23: ready_every_s and ready_age left the set (M2 F6 follow-up): `Ready` entries and the landing went with the
        // vote, so nothing reads them.
        // v24: no new setting, but an announcement names the admission it was made under, not only a return
        // (`codec::Heads::back`), and counts only where that is the author's membership.
        // v25: no new setting, but membership is a table of roles (guest rights): `SetStanding`, `GovReport`, `SetMatrix` and
        // proven claims, new forms of `Admit` and `Return`, and what each does; and how long a domain stays open without an admin.
        // v27 (v26 is taken by a piece that may come later): no new setting, but a `Counts` says below which frame its author states nothing (`states`), a wire change.
        let mut h = Hasher::new("pe.agree.consensus.v27");
        h.write_u64(frame_tolerance_s.to_bits());
        h.write_u64(*entries_per_frame as u64).write_u64(*extra_per_s as u64);
        h.write_u64(budget_slack.to_bits()).write_u64(burst_s.to_bits()).write_u64(backlog_s.to_bits());
        h.write_u64(*min_rate_per_s as u64).write_u64(*min_burst as u64).write_u64(*min_backlog as u64);
        h.write_u64(*defer_bytes as u64).write_u64(cut_interval_s.to_bits());
        h.write_u64(silence_s.to_bits());
        h.write_u64(*voter_rule as u64);
        h.write_u64(merge_window_s.to_bits()).write_u64(*history_budget_bytes);
        h.write_u64(*sig_every);
        // Only where it is on, so a world without it has the hash it had.
        if *state_every > 0 {
            h.write_u64(*state_every);
        }
        if *parts_only {
            h.write_u64(1);
        }
        h.write_u64(timing.cadence_ns as u64)
            .write_u64(timing.min_timeout_ns as u64)
            .write_u64(timing.max_timeout_ns as u64);
        h.finish()
    }

    /// Refuses a start configuration that can't run: a signature interval of 0, a stamp lead below the honest one, or a
    /// kept log shorter than the refork window. pe-app checks it before it starts a node.
    pub fn validate(&self) -> Result<(), ConfigError> {
        // (M2 F1) No signature frame at an interval of 0 (@fable-reviewer's Low).
        if self.sig_every == 0 {
            return Err(ConfigError::SigEvery);
        }
        // (Stamp-ahead item) An honest stamp lead must take effect at once. One positive test, so NaN refuses.
        let ok = self.stamp_ahead_s >= MIN_STAMP_AHEAD_S + self.frame_tolerance_s.max(0.0);
        if !ok {
            return Err(ConfigError::StampAhead { stamp_ahead_s: self.stamp_ahead_s });
        }
        // (The trim) A fork inside the refork window is refolded against the entry in memory. One positive test.
        let ok = self.keep_s >= REFORK_WINDOW_S + REFORK_MARGIN_S;
        if !ok {
            return Err(ConfigError::KeepBelowRefork { keep_s: self.keep_s });
        }
        Ok(())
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

/// Unverified entries waiting for a sender's check budget, each with when it arrived, and their bytes ([`Node::unchecked`]).
type Unchecked = (std::collections::VecDeque<(SignedEntry, HostTime)>, usize);

/// Which of two queues an entry waits in, `true` the backlog's: the one its chain already waits in, so order holds within
/// the chain even when a later silence turns it into backlog midway, else by whether it was `missed` in an absence.
fn queue_of(waiting: Option<&[usize; 2]>, missed: bool) -> bool {
    match waiting {
        Some([_, backlog]) if *backlog > 0 => true,
        Some([new, _]) if *new > 0 => false,
        _ => missed,
    }
}

/// An entry waiting for a later tick's ingest: who sent it, the member it was relayed for, and when it arrived.
type IngestWaiting = (PeerId, Option<MemberKey>, SignedEntry, HostTime);

/// One author's checked entries waiting for its budget, in chain order, with who sent each and when it arrived (the
/// host time pe-net handed to `receive`: the lateness sample is taken there, not at admission). Since v0.1.3 P2-2 an
/// entry waits in memory up to `NodeConfig::defer_bytes`, then on disk ([`crate::defer_store`]).
#[derive(Default)]
struct Deferred {
    entries: BTreeMap<(ChainId, u64, EntryRef), (Waiting, PeerId, HostTime)>,
    /// Bytes of the entries waiting in memory.
    bytes: usize,
}

/// How many of an author's waiting chains are looked through for one that starts above its outage mark
/// ([`Deferred::first_new`]): a player has one a session, and a flooder's many must not cost a walk an entry.
const DEFER_CHAINS: usize = 16;

impl Deferred {
    /// The first waiting entry of a chain with none of an absence's backlog waiting: its lowest is stamped at `mark` or
    /// later.
    fn first_new(&self, mark: Frame) -> Option<(ChainId, u64, EntryRef)> {
        let mut at = self.entries.iter().next();
        for _ in 0..DEFER_CHAINS {
            let (k, (w, _, _)) = at?;
            if w.stamp() >= mark {
                return Some(*k);
            }
            let end = (k.0, u64::MAX, EntryRef(Hash([0xff; 32])));
            at = self.entries.range((std::ops::Bound::Excluded(end), std::ops::Bound::Unbounded)).next();
        }
        None
    }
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

/// Seconds of an author's rate in a sender's check bucket ([`Node::may_verify`]), before doubling: forty, the old pending
/// cap's span, so the bucket is unchanged at the defaults.
const CHECK_BURST_S: f64 = 40.0;
/// (M3 A8, piece 1d) An absence's backlog, the entries stamped below an outage mark, is served to an asker, and checked
/// from a sender, at this many times one author's rate budget, as many as the absence bought ([`Node::fast_checks`]):
/// about 4,000 entries a second at 60 Hz. One chain then comes an answer of [`MAX_FETCH`] entries a round, about 200 ms at
/// a 100 ms round trip with the gap's wait and the read from disk: 1,250 a second. So an hour of one player's hands
/// (432,000 entries) arrives in about 6 min at 2 players, and about 12 at 8, where seven ask for it at once. At 2 x, the
/// ordinary check budget, it took about 13 at 2 players [I, arithmetic; @diverge-eng, @world-chunks].
/// It costs a server about 9 Mbit/s and a receiver about a fifth of a core, which its ingest budget a tick bounds on a
/// slow machine [I]. Local, never consensus.
const BACKLOG_FACTOR: f64 = 16.0;

/// While more bytes of answers with missed entries than this are on their way to a player, its asks go unanswered
/// ([`Agreement::answers_owed`]): it asks again. A whole answer ([`MAX_FETCH`] entries) is about 60 KB, so one or two are on
/// their way at a time. Of 64 KB to 1 MB the least had everything there soonest on nearly every link measured (120 s
/// missed of two players: 30 s at 40 ms and 0.5 % loss, 41 with no limit), and a world asked for meanwhile waits least.
pub(crate) const ANSWERS_OWED_MOST: u64 = 64 << 10;

/// The most frames [`EntrySource::entries_past`] reads back from the log on disk between two ticks, for all chains and
/// questions together: about 25 us each with entries in it. A player with a body has entries nearly every frame, so one or
/// two do for its chain; a donor asks for up to 16 states in one go.
const PAST_READS: u32 = 128;

/// The most frames read back from the log on disk in one tick to find out again what of the chains worlds have stepped
/// ([`Node::judge_served`]): about 1.5 ms. One does for a chain whose author stayed a member.
const SERVED_READS: u32 = 64;

/// What [`Node::served_end`] found.
enum Served {
    /// The last action that counts has this seq.
    Through(u64),
    /// The log on disk doesn't say.
    Unknown,
    /// The reads allowed are used up; on from this frame.
    GoOnAt(Frame),
}

/// The most bytes of unverified entries one sender may have waiting for its check budget (v0.1.3 P2-2): about twice
/// one author's `defer_bytes`. A placeholder [I] until P2-4 measures.
const UNCHECKED_BYTES: usize = 4 << 20;

/// The longest prefix of `es` within [`ENTRIES_MSG_BYTES`], and at least its first entry. What is cut off is asked for
/// again: the range refetch asks from the first seq it lacks, and a fetch by name keeps the rest wanted.
fn within_msg_bytes(es: Vec<SignedEntry>) -> Vec<SignedEntry> {
    within_bytes(es, ENTRIES_MSG_BYTES)
}

/// The same within `most`.
fn within_bytes(mut es: Vec<SignedEntry>, most: usize) -> Vec<SignedEntry> {
    let mut total = 0;
    let keep = es
        .iter()
        .position(|e| {
            total += entry_bytes(e);
            total > most
        })
        .unwrap_or(es.len())
        .max(1);
    es.truncate(keep);
    es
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
    log: ChainLog,
    by_ref: BTreeMap<EntryRef, ChainKey>,
    /// This member's chain: its key and head. `None` before its first entry, and between chains ([`Node::closed`]).
    my_head: Option<(ChainKey, u64, EntryRef)>,
    /// (M3 A8, 1c-2) The chains this member closed since it became a member ([`Agreement::start_chain`]), each at its last
    /// signed entry, never the lower head a re-base leaves. Every announcement names them all: one left out would read as
    /// a broken promise, to a member shown that announcement and one entry of the chain.
    closed: Vec<ClosedChain>,
    out: Vec<Outgoing>,
    events: Vec<AgreeEvent>,

    /// The last cut reported final (the genesis cut before any), and its block.
    final_heads: Cut,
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
    /// (Stamp-ahead item) Linked entries held back: stamped past this member's reach ([`Node::reach`]), so not yet in
    /// effect (not in `predicted`, the fold or the frames' sets). By stamp; [`Node::release_ahead`] puts each in
    /// effect once the present comes within reach, if it is still on its chain's linked path.
    held_ahead: std::collections::BTreeSet<(Frame, ChainKey, EntryRef)>,
    /// (Stamp-ahead item) Per author, the admission its held-back event was raised under: once per author and
    /// admission.
    ahead_raised: BTreeMap<MemberKey, Frame>,
    /// Entries shed (their bytes, not their place: the chain keeps a hole that is asked for again). A diagnostic.
    shed_entries: u64,
    /// (The trim) Entries dropped at intake below their chain's floor ([`Inserted::BelowFloor`]).
    below_floor: u64,
    /// (The trim) Range jobs the tick's spill budget ([`SPILL_FRAMES_PER_TICK`]) stopped, to go on next tick.
    range_capped: u64,
    /// (The trim; @engine-architect's M3) Spilled frames the range jobs read this tick, against
    /// [`SPILL_FRAMES_PER_TICK`]. Reset each tick.
    spill_frames_tick: u64,
    /// (The trim) Open range jobs, per asker, its chains' in turn ([`RangeJob`]). At most one per (asker, chain),
    /// and only for an asker in the present set or a former member.
    range_jobs: BTreeMap<MemberKey, std::collections::VecDeque<RangeJob>>,
    /// (The trim) The asker whose job read last: the next tick's turns start after it.
    range_turn: Option<MemberKey>,
    /// Entries admitted on an outage allowance rather than a token (F3 K8). A diagnostic.
    outage_admitted: u64,
    /// Per (sender, author, whether an absence's backlog): how many more entries this member will check (tokens in
    /// thousandths), and when. A backlog has a budget of its own ([`BACKLOG_FACTOR`]), so it takes nothing from what the
    /// same author does now (M3 A8, 1d; @diverge-eng).
    verify_budget: BTreeMap<(PeerId, MemberKey, bool), (u64, HostTime)>,
    /// Per sender: entries past its check budget, waiting unverified to be checked as the budget refills (v0.1.3 P2-2,
    /// condition 1: they count against the sender, never the author they claim), with when each arrived, and their bytes.
    /// (M3 A8, 1d) Two queues a sender: what is new (`false`, checked first) and an absence's backlog (`true`), so a
    /// player back after an hour is seen acting at once, not once its backlog is through. Order holds within a chain: a new
    /// entry of a chain with some of it waiting goes behind that, in whichever queue that is ([`Node::unchecked_chains`]).
    unchecked: BTreeMap<(PeerId, bool), Unchecked>,
    /// Per (sender, chain): how many of its entries wait in the sender's two queues, the new ones' and the backlog's
    /// ([`queue_of`]).
    unchecked_chains: BTreeMap<(PeerId, ChainKey), [usize; 2]>,
    /// The sender whose waiting backlog, and new entries, were checked first last time: the next in key order goes first
    /// now, so no sender's queue holds up the others' for good (@world-chunks).
    unchecked_turn: [Option<PeerId>; 2],
    /// (M3 A8, 1d; @world-chunks) What absences bought at the backlog's rate ([`BACKLOG_FACTOR`]): an absence buys its own
    /// length at the author's rate, once. Per author, the entries of its that each sender may have checked at that rate in
    /// all, and what each (sender, author) has used; past it the ordinary budget applies. Without a limit the rate would
    /// stand for the rest of the session after any one silence, for whoever sends forged entries.
    fast_checks: BTreeMap<MemberKey, u64>,
    fast_checked: BTreeMap<(PeerId, MemberKey), u64>,
    /// The same for serving: per asker, the entries it may still be served at that rate, every author's over its silence.
    fast_serves: BTreeMap<PeerId, u64>,
    /// Who got that for what is from before they were let in, and for which time they were ([`Node::is_from_before_they_came`]).
    served_anew: BTreeMap<PeerId, Frame>,
    /// Entries shed past a sender's unchecked bound (unverified, so no hole is recorded: a real author's chain still
    /// shows its hole through its head announcements and the range refetch). A diagnostic.
    unchecked_shed: u64,
    /// (M2 F6) Per (member, chain): the entry its latest receipt named at a seq where this member held another one, asked
    /// for by id as another branch of a fork there; one at a time ([`Node::take_progress`]).
    receipt_wants: BTreeMap<(MemberKey, ChainKey), EntryRef>,
    /// (@neon-reviewer's High on the trim) The places (chain, seq) of forks found past the refork cut-off, each raised
    /// and forwarded once: a branch arriving there again is dropped before any check ([`Node::hold_with`]), so the
    /// pair a member forwarded and dropped can't come back from its peers as new and go round again. A place goes
    /// when the chain's floor passes it, and all at a re-base.
    past_forks: BTreeMap<ChainKey, BTreeSet<u64>>,
    /// Branches dropped at such a place before any check (diagnostics).
    past_fork_copies: u64,
    /// (@neon-reviewer's Medium on the trim) Entries that went to the spill but stay held (a GovOp, which the fold
    /// needs, or a chain's head), by chain and seq: the only entry kept at that seq. Another arriving there with a
    /// made-up predecessor (no fork) is dropped before any check (one under the kept entry's own predecessor is a real
    /// fork, raised once past the cut-off and dropped), and one already held goes when the floor passes the
    /// seq, so the kept entry stays alone at its seq and on its linked path ([`Node::on_linked_path`]). A place goes
    /// when the floor passes it, and all at a re-base.
    kept_places: BTreeMap<ChainKey, BTreeMap<u64, EntryRef>>,
    /// Entries dropped at such a place (diagnostics).
    kept_place_copies: u64,
    /// Tests: entries this member forwarded as a fork's branches.
    #[cfg(test)]
    pub(crate) forks_forwarded: u64,
    /// Tests: entries that made two branches under a predecessor this member neither holds nor pruned at its floor,
    /// taken as no fork ([`Node::fork_prev_known`]).
    #[cfg(test)]
    pub(crate) unlinked_forks: u64,
    /// Range answers this member gave that started above the seq asked for (it lacks that seq, or no longer indexes
    /// it; a diagnostic, P2-4).
    range_above: u64,
    /// The bytes of answers on their way to each player, as the driver last said ([`Agreement::answers_owed`]) and with those
    /// given since; `None` from a driver that never says. And how many asks went unanswered for it.
    answers_owed: Option<BTreeMap<MemberKey, u64>>,
    /// The bytes of actions that wait to go out to each player, as the driver last said ([`Agreement::in_line`]) and with those of this tick's answers. `None` with a driver that never says it.
    in_line: Option<BTreeMap<MemberKey, u64>>,
    /// When a question by number was last answered though the line was full, by whose line, ns.
    let_through: BTreeMap<MemberKey, i64>,
    answers_held: u64,
    /// What is left of [`PAST_READS`] until the next tick.
    past_reads: std::cell::Cell<u32>,
    /// The chains whose [`ChainLog::served_floor`] is to be judged again, since who is a member changed below what memory
    /// holds, or the base moved. With the frame to read on at.
    served_unsure: BTreeMap<ChainKey, Option<Frame>>,
    /// [`SERVED_READS`], but in tests.
    served_reads: u32,
    /// Entries inserted that had been asked for by id (`wanted`; a P2-4 diagnostic).
    #[cfg(test)]
    by_id_inserted: u64,
    /// Per chain: the entries held, by seq (the first at a seq), to serve a range refetch.
    by_seq: BTreeMap<ChainKey, BTreeMap<u64, EntryRef>>,
    /// Per chain: the highest seq this member has seen checked (held, waiting or refused). Only the author can raise
    /// it, by signing.
    seen_high: BTreeMap<ChainKey, u64>,
    /// Per chain: the highest seq another member's heads name (a vote's before F6; its `Progress` receipts since,
    /// [`Node::claim_from_receipt`]), and the member that named it. A claim, not evidence: it is forgotten once its
    /// asks run out unanswered (@design-reviewer's Low 1), and each author has at most [`MAX_VOTE_CHAINS`] chains
    /// claimed this way.
    vote_high: BTreeMap<ChainKey, (u64, MemberKey)>,
    /// Per (chain, voter): a voter whose claim on the chain went unanswered, with the seq it claimed and when that was
    /// given up. Its claims on that chain are ignored for [`CLAIM_AGAIN_NS`], or until the chain's checked seq reaches that.
    /// Not for good: an honest voter may have had no room to answer ([`ANSWERS_OWED_MOST`]), and it can be the only one
    /// that holds the end of a chain whose author left.
    vote_ignored: BTreeMap<(ChainKey, MemberKey), (u64, i64)>,
    /// Per chain: a gap seen and not yet asked for (its first missing seq, and since when). A gap is asked for only
    /// once it has lasted [`GAP_WAIT_NS`], so an entry merely reordered in flight isn't fetched twice.
    gap_since: BTreeMap<ChainKey, (u64, i64)>,
    /// When this member's own chain reached each seq, recently: pacing counts only entries older than the grace.
    own_times: std::collections::VecDeque<(i64, u64)>,
    /// Per chain: the range refetch asked (from seq, when, how many times).
    range_asked: BTreeMap<ChainKey, (u64, i64, u32)>,
    /// Per requester: the entries this member will still serve it by range refetch, in thousandths, and when
    /// (@design-reviewer's Medium 2 and later Low 1; row 5's ruling, coordinator): 2 x the sum of the
    /// present members' rate budgets, with one author's burst, so a member re-fetching history catches up. What one of
    /// the two missed of the other's absence (`true`) has a budget of its own ([`BACKLOG_FACTOR`]; M3 A8, 1d).
    serve_budget: BTreeMap<(PeerId, bool), (u64, HostTime)>,
    /// (Row 5's ruling, after @design-reviewer) The same bucket shared by every requester: a donor serves the smaller of
    /// the two, so its total upload by range refetch doesn't grow with n squared.
    serve_total: BTreeMap<bool, (u64, HostTime)>,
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
    /// (M2 F6) Per chain, the highest stamp along it through `pred_head`: an entry linked below it is void
    /// `BackStamped`, judged as it links now that no cut judges it.
    pred_high: BTreeMap<ChainKey, Frame>,
    /// (The hostile-hole item) Per chain, along its predicted path, each linked entry's id and the chain's highest stamp
    /// through it (`pred_high` as it stood after that entry linked, void or served): the high the past reads judge a
    /// back-stamp by ([`back_stamped`]) when its predecessor is on the path, in one lookup. A joiner's chain starts at
    /// its held base head, below which its log holds nothing, so no walk back could answer there (@fable-reviewer).
    /// Set as entries link, seeded at a re-base, cut back where a refork moves the path. A served entry's slot is
    /// dropped when the trim prunes it (the floor's `pruned_high` answers there); a back-stamped entry is never pruned,
    /// so its slot stays as long as the entry, and judges it below the floor.
    ///
    /// (Part 2) The invariant the path-only reads rest on (@engine-architect, @fable-reviewer): a slot at seq s exists
    /// only while its id is the predicted path's entry at s. So it answers "is this entry on the path" and "what is the
    /// path's entry at s" in one lookup ([`Node::on_path`], [`Node::path_at`]); a stale slot would answer "unchanged"
    /// after the path moved, which notes too little. A debug assert checks each answer against `on_linked_path`, and
    /// the test Sim checks the whole map after every run (`check_path_slots`).
    ///
    /// (Case 27, @chunks-reviewer) A slot also stands at the last place of what was passed over ([`gaps::Skip`]), with the id that the next entry names. That entry may be here
    /// all the same, kept without effect (`Node::fill`). It isn't on the path then: whoever asks for one that is here asks [`Self::gaps`] too.
    path_high: BTreeMap<ChainKey, BTreeMap<u64, (pe_seams::EntryRef, Frame)>>,
    /// (Regions, step 5) What linking went past, since it concerns others or is still to come.
    gaps: gaps::Gaps,
    /// What was done before a newcomer's start: this member's own, for them, and what it asks for itself.
    before_starts: for_all::BeforeStarts,
    /// (Regions, step 4) What is here of somebody who is apart from this member, and has no effect yet.
    holding: holding::Holding,
    /// (Tests) To whom an own entry goes ([`Node::goes_to`]).
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) goes_for_test: Option<Box<dyn Fn(&SignedEntry, &MemberKey) -> bool + Send + Sync>>,
    view_by_frame: BTreeMap<Frame, Vec<SignedEntry>>,
    /// The membership fold (M2 F4b) over every membership entry of the unfiltered view (final and predicted), from
    /// the line's start: what the member filter reads. Kept in step frame by frame in [`Node::rebuild_reporting`],
    /// from `gov_at`.
    fold: pe_seams::Membership,
    /// Per frame, the membership entries of the unfiltered view last folded in (to take out what leaves it).
    gov_at: BTreeMap<Frame, Vec<SignedEntry>>,
    /// Per frame, the entries the member filter holds there (each reported [`AgreeEvent::Held`] once).
    held_at: BTreeMap<Frame, Vec<(EntryRef, MemberKey)>>,
    /// The highest horizon given out (S2 v1.15): it never goes back.
    horizon_high: std::cell::Cell<Option<Frame>>,
    /// The tail the replica's history below its floor needs (`keep_from`), forward only.
    keep_tail: Option<Frame>,
    /// (M3 A8 1f) What the log on disk is kept for.
    log_keep: log_keep::LogKeep,
    changed_from: Option<Frame>,
    /// ([`EntrySource::take_changed_before`])
    changed_before: Option<Frame>,
    /// (M3 A8, 1c-1) The lowest frame whose membership entries changed since [`EntrySource::take_members_from`] was read.
    members_from: Option<Frame>,
    kept_from: Frame,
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
    /// Per chain, the highest stamp through its final head (void entries included), for back-stamp verdicts.
    final_high: BTreeMap<ChainKey, Frame>,
    arrived: BTreeMap<EntryRef, HostTime>,
    /// Per entry a final cut voided: its stamp and the reason, kept while its frame is kept (`kept_from`), for
    /// S2's `void_reason`.
    void_reasons: BTreeMap<EntryRef, (Frame, pe_seams::agree::VoidReason)>,
    /// The frame the driver's replica has stepped to (S3's `stepped`); none if the driver never says, which counts as
    /// keeping up with the present (F3 S2).
    stepped: Option<Frame>,
    /// The highest next-stamp frame this node has signed in a head announcement ([`Node::own_heads`]), folded into
    /// [`Node::own_next`] so it never goes back below a promise already made. Never cleared, not by a re-base: a re-base
    /// to an earlier frame, or an earlier `Admit` of this member arriving late, lowers the admission floor
    /// [`Node::opened_at`] reads, while the others keep the announcement (the split-on-proof item, @neon-reviewer's
    /// High).
    announced_next: std::cell::Cell<Frame>,
    /// A joiner's import (agreement.md 3, the lateness samples): set by [`Node::join`], cleared at the first tick its
    /// replica has stepped to E ([`Node::end_import`]). Meanwhile this member samples no lateness, and at the clear
    /// every peer's outage mark rises to the present, so their entries stamped before it go unsampled too. Entries
    /// sent to a joiner while it imports queue behind the import's own traffic: the friend test's joiner (2026-11-26
    /// 18:05Z run) took them about 1 s late and reported that, and the inviter's stamp-ahead lead held its own actions
    /// 0.8 s back for about 4 s.
    pub(crate) importing: bool,
    /// (M2 F6, F5's live join) A joiner's node before its `rebase`: it announces itself, keeps what members send,
    /// serves nothing, refuses `submit`, and its present set is empty.
    awaiting: bool,
    /// (M2 F5 D) The frame the last `rebase` started from (`None` for a genesis node), and per chain the lowest stamp
    /// below it already reported as `BelowBase`.
    base: Option<Frame>,
    /// The frame a joiner's node first started from.
    first_base: Option<Frame>,
    /// ([`Node::let_in_the_old`])
    old_due: bool,
    below_base: BTreeMap<ChainKey, Frame>,
    /// (M3 A8, 1c-4) The chains nothing is asked for of ([`Agreement::hold_fetch`]).
    unasked: BTreeSet<ChainId>,
    /// [`Agreement::hear_of_members`].
    heard_of: Vec<SignedEntry>,
    /// What was linked here past the heads of the last re-base and stamped below it, and is missed by nobody in that world, as
    /// it never had an effect: its author was no member any more, say. By entry, so another branch's at the same seq is told of.
    never_counted: BTreeSet<EntryRef>,
    /// Rebases so far: `present_rev` rises with each.
    rebases: u64,
    /// (M3 A8, 1c-4) How many left every chain linked, and why the others didn't.
    rebased: Rebased,
    /// ([`AgreeCounts::heard`])
    taken_in: u64,
    /// Tests: every re-base takes the whole way.
    #[cfg(test)]
    pub(crate) whole_rebases: bool,
    /// (M2 F6, ticket site 1) Raised whenever the present set (`cfg.members`, from the fold) changes.
    present_changes: u64,
    /// (M2 F6, the keep rule, site 2) Keys whose entries this member takes and links: the genesis members, the
    /// starting table at its base, and every key a linked `Admit` names, on any branch, whatever its effect. Grows
    /// only (memory only: the member filter decides what is served). Others' messages are dropped quietly.
    kept: BTreeSet<MemberKey>,
    /// Keys reported kicked (`AgreeEvent::Kicked`), with the kick's place: one back in without a newer `Admit` is
    /// reported as the kick undone.
    kicked_reported: BTreeMap<MemberKey, (pe_seams::GovPlace, pe_seams::RemoveReason)>,
    /// (M2 F6) The keys reported `Left`, with the closing's place, so a closing that loses its effect is reported
    /// `Left { undone }`.
    left_reported: BTreeMap<MemberKey, pe_seams::GovPlace>,
    /// (M3 A8, 1c-2) By its chain, each `Leave` held here that isn't linked yet, since a chain it names as closed isn't
    /// here to its end: those chains, with their ends ([`pe_seams::leave_ends`]).
    leave_waits: BTreeMap<ChainKey, Vec<(ChainKey, u64)>>,
    /// (M2 F6) While `rebase` folds again: the present set follows the fold without events; `rebase` reports the
    /// change across the re-base once at its end.
    quiet_present: bool,
    /// (M3 A8, 1i) Where each present key's membership opened as this node last told it, and whether by a `Return`: a key
    /// that comes back changes no present set, only this. And the fold's base then: an opening below it was in the
    /// starting table, so it is no news when a re-base below it folds it.
    openings: BTreeMap<MemberKey, pe_seams::Opening>,
    openings_base: Frame,
    /// What each member held when last told of ([`Node::report_roles`]).
    roles_told: BTreeMap<MemberKey, (pe_seams::Held, u32)>,
    /// The entry [`Node::own_right`] found in the fold before the latest re-base, whose table may say it alone.
    given: Option<SignedEntry>,
    /// See [`Node::unproven_claims`].
    unproven_claims: u64,
    /// (M3 A8, 1i) The return this node's game came in by ([`Node::came_back`]): its frame and author, and whether it was
    /// told as undone.
    own_return: Option<(Frame, MemberKey, bool)>,
    /// The `Admit` or `Return` this game was told it came in by, which its announcements name ([`codec::Heads::back`],
    /// [`Node::own_back`]); 0: none, a member since the start.
    came_in: Frame,
    /// The `Admit` it names in its place, where its fold found that one void.
    came_in_by: std::cell::Cell<Option<Frame>>,
    /// (Row 5's history fetch, @engine-architect) After a re-base below what this node held: the present
    /// set from before, each chain's seq linked before, and the relink's progress. Until every chain links through that
    /// seq again, the present set stays as before and nothing is reported: a membership entry above the gap, this
    /// member's own `Admit` say, isn't lost while the gap is fetched, however long that takes.
    relinking: Option<Relink>,
    /// (M2 F6 E, `EntrySource::voided_on`) Per chain, the seqs this node declared void and never serves (back-stamped),
    /// so the replica counts them as filled places in the chain, not holes. Few: one per bad entry.
    void_seqs: BTreeMap<pe_seams::ChainId, BTreeSet<u64>>,
    /// (Regions, step 4) What was read back from disk to see where a chain stood at some frame ([`pruned`]).
    stretches: pruned::Read,
    /// (The full review's recovery finding 1; `EntrySource::held_on`) Per chain, the seqs of the entries on its linked
    /// path the member filter holds as last judged (an author not a member at the entry's place), so the replica counts
    /// them as filled places, not holes, under the chain's later served entries (a readmitted member's). Set and
    /// cleared wherever the filter judges a frame for the replica ([`Node::note_held`]): in memory, linked below
    /// `kept_from` (a long dark member's backlog, or what a base taken while the author was out lies above), and read
    /// back from the spill by a re-run (a late kick below `kept_from` holds entries served and trimmed before; hence
    /// the `RefCell`, as the read is `&self`). Kept past the frame's trim: a chain goes on past them long after.
    ///
    /// A late `Admit` below `kept_from` serves entries whose frames are trimmed: their marks stand until the re-run
    /// reads those frames. That hides nothing: the `Admit` changes the membership from its stamp
    /// ([`EntrySource::take_members_from`]), and the replica signs no record above such a change until its re-run is in,
    /// so by the time it signs again the re-run has read them.
    ///
    /// Cleared with the fold at a re-base, which judges every frame linked past the base's heads again. Ranges, so its
    /// size and a count go by the times an author was out, not by what it wrote meanwhile.
    held_seqs: std::cell::RefCell<BTreeMap<pe_seams::ChainId, SeqRanges>>,
    /// How often one of them was served after all ([`EntrySource::places_back`]).
    held_back: std::cell::Cell<u64>,
    /// (Row 5's tick budget) Received entries past this tick's ingest budget, in arrival order, with their sender
    /// and arrival time: taken in first at the next tick, under its budget.
    /// (M3 A8, 1d; @diverge-eng) Two of them: what is new, taken first, and an absence's backlog, so an action that comes
    /// behind a returner's flush doesn't wait seconds for all of it. Order holds within a chain: an entry of one with some
    /// waiting goes behind that, in whichever queue that is ([`Node::ingest_chains`]).
    ingest_queue: std::collections::VecDeque<IngestWaiting>,
    ingest_backlog: std::collections::VecDeque<IngestWaiting>,
    /// Per chain: how many of its entries wait in `ingest_queue` and in `ingest_backlog` ([`queue_of`]).
    ingest_chains: BTreeMap<ChainKey, [usize; 2]>,
    /// (S1 finding 3) Per chain, the seqs of entries waiting in `ingest_queue`, with how many copies of each wait: held
    /// for range asks (`ask_ranges`, `holes_above`), so an entry already here is never asked for again while it waits.
    /// A seq is held only as long as an entry claiming it waits; a forged one is refused, and faults its sender, when
    /// its turn comes (@engine-architect's note).
    queued_seqs: BTreeMap<ChainKey, BTreeMap<u64, u32>>,
    /// (Row 5's tick budget; diagnostics) Where `receive` spends its time ([`AgreeStats`]'s `receive_*_ns`).
    receive_times: ReceiveTimes,
    /// (Row 5's tick budget) Chains whose linking stopped at this tick's link budget with entries still to link: the
    /// next tick goes on ([`Node::repredict`]). Their held entries aren't asked for again meanwhile (`ask_ranges`
    /// asks only below the first held seq).
    relink_more: BTreeSet<ChainKey>,
    /// (Row 5's tick budget) The lowest frame still to judge again after the fold changed below it
    /// ([`Node::rejudge_above`]): frames from it up are judged again under the tick's budget, and h stays below it.
    rejudge_from: Option<Frame>,
    /// A [`Node::rejudge_step`] is running: a fold change inside it only lowers the cursor.
    rejudging: bool,
    /// (Row 5's tick budget, @engine-architect: one budget for the tick) Host time spent since the last tick ended on
    /// verifying and linking entries, wherever it ran: received entries, the unchecked and waiting queues, the queue
    /// of entries a budget left, and `repredict`'s chunks. Against [`Node::work_budget_ns`], and set to 0 as
    /// [`Agreement::tick`] ends, so pe-app's messages in (step 1) and its agreement tick (step 3) share one budget.
    work_spent_ns: i64,
    /// What may be spent until the next tick ends: [`budget_after`] the time between the last two.
    work_budget_ns: i64,
    /// (Tests) Every entry taken in costs so much of the budget, whatever it takes here.
    #[cfg(test)]
    an_entry_costs: Option<i64>,
    /// The outermost budgeted section running now ([`Node::work_begin`]): one nested in it (linking inside an admitted
    /// entry) is timed by it, not twice.
    work_open: Option<std::time::Instant>,
    /// (Join alignment A2/A3) Per key, when this node last took a message from it on its own clock: direct, or a
    /// relayed head announcement it signed. Local only ([`Agreement::last_heard`]).
    last_heard: BTreeMap<MemberKey, HostTime>,
    /// (Join alignment A1) Per sender outside `kept`, when its last Admit message was taken (host ns): at most one
    /// every [`STRANGER_ADMIT_NS`].
    stranger_admits: BTreeMap<MemberKey, i64>,
    /// (Join alignment A1, C4 (b); @neon-reviewer's finding) The held `Admit`s naming this node's own key, the newest
    /// by stamp of each author (never this node's own): a joiner hands them to donors and members
    /// ([`Agreement::admit_message`]) while it awaits its base, when its fold is empty, and after it starts from a base
    /// above them, when its fold holds only what is above. One per author, so a member without the right can't evict
    /// an admin's with later-stamped forgeries (@neon-reviewer, @fable-reviewer). Any may be one the session voided (a
    /// late `Admit`, an admin's losing fork branch): they go out as an entries message, which the receiver inserts,
    /// links and folds under its own rules, so they are proof the receiver checks, never an admission by themselves
    /// (@engine-architect).
    own_admits: BTreeMap<MemberKey, SignedEntry>,
    /// (Join alignment C3, @engine-architect's narrow (ii)) Keys this node folded out of its present set: the closing
    /// action's stamp and when (host time). A donor answers such a key's image asks at or below that stamp for a
    /// bounded time ([`Agreement::folded_out`]); cleared when the key is present again.
    folded_out: BTreeMap<MemberKey, (Frame, HostTime)>,
    /// Each other member's highest stepped frame, from its `Progress`.
    progress: BTreeMap<MemberKey, Frame>,
    /// When this member last sent its own `Progress` (ns).
    progress_sent: Option<i64>,
    /// (v0.1.3 P2-3) When this member last sent its head announcement to every other member.
    heads_sent: Option<i64>,
    /// (M2 F1) The frame signatures held and the pair states ([`crate::sigs`]).
    sigs: crate::sigs::Sigs,
    /// (Regions, step 3d) Where members state their parts of the world (`node/stating.rs`).
    stating: Option<stating::Stating>,
    #[cfg(any(test, feature = "test-util"))]
    spoils: Option<Spoils>,
    telling: telling::Telling,
    numbers: numbers::Numbers,
    /// (v0.1.3 P2-3) Each other member's latest verified head announcement, its next-stamp frame and its chains' heads,
    /// and when it came (one is checked per [`HEADS_MIN_NS`] per author).
    announced: BTreeMap<MemberKey, (Frame, Vec<pe_seams::ChainHead>, HostTime)>,
    /// (M2 F5 B) The return each of `announced` was made under ([`codec::Heads::back`]) and the author's signature, so this member can pass the announcement on to a joiner
    /// as it was signed ([`Node::announcements`]).
    announced_sigs: BTreeMap<MemberKey, (Frame, pe_seams::Signature)>,
    /// Those before it, while something it names is missing here ([`promises`]).
    older: promises::Older,
    /// (M2 F6, @engine-architect's (a)) Authors whose announcement this member holds an entry against (beyond the
    /// announced head, or on an unnamed chain, stamped below the announced next), with the admission it broke and the
    /// lowest stamp reported for it: their announcements no longer raise h under that admission
    /// ([`Node::member_horizon`]).
    broken_promises: BTreeMap<MemberKey, (Frame, Frame)>,
    /// (M2 F6, @engine-architect on the back-dated scenario) The author's admission frame ([`Node::opened_at`]) when
    /// each of `announced` was taken in: an announcement from before a kick and a new `Admit` counts for nothing.
    announced_opened: BTreeMap<MemberKey, Frame>,
    /// Trim passes (about one per tick: a tick that resumes a trim under way and then publishes a cut runs two) that a
    /// pin stopped while the kept bytes were over `keep_bytes` (the coordinator's ruling C: kept, reported): how long a
    /// pin held over the cap, in ticks, not how many entries it kept.
    pinned_over_cap: u64,
    /// [`TRIM_PER_TICK`] (a test may lower it), what this tick may still trim, and whether a trim stopped on it.
    trim_per_tick: usize,
    trim_budget: usize,
    trim_pending: bool,
    /// Holds that lapsed before the driver released them.
    merges_lapsed: u64,
    /// Votes cast again on a pinned re-proposal.
    recasts: u64,
    /// Proposals whose frame the cut floor raised above the lagged one ([`plan_cut`]).
    floored: u64,
    /// Views spared that the lag alone also stopped (the old rule neither proposed nor spared them), and the last.
    floor_spared: u64,
    /// Per author, its entries made final by a cut after an earlier final cut had passed their stamp (each one a
    /// change below every replica's floor: a late re-run).
    late_finals: BTreeMap<MemberKey, u64>,
    /// Per author: the rate budget's tokens (thousandths of an entry) and when they were last topped up.
    budget: BTreeMap<MemberKey, (u64, HostTime)>,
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
    /// Per author: the samples taken and the arrivals left out (fetched, or a claimed backlog).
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
    /// What came from before the settled frame and changes nothing ([`Node::fill`]), by whose it is and who sent it, since it was last asked for.
    kept_aside: BTreeMap<(MemberKey, PeerId), KeptAside>,
    /// The same ones by their stamp, with who sent each: they go in if what had settled has to settle again ([`Node::fill_again`]).
    kept_at: BTreeMap<Frame, Vec<(ChainKey, EntryRef, PeerId)>>,
    /// The highest frame that had settled when it last went back, in this world.
    had_settled: Option<Frame>,
    /// What stays aside only because it had settled and is older than every state ([`Node::fill`]), and since when there is some ([`Node::let_the_old_in`]).
    old_aside: Vec<(Frame, ChainKey, EntryRef, PeerId)>,
    old_aside_at: Option<Frame>,
    /// The other members' latest reports on this member's own chains: per reporter, the (epoch, view) of the vote or
    /// timeout that carried it (views restart in each epoch), the chain, frames and seq.
    reported: BTreeMap<MemberKey, ((u64, u64), ChainKey, i64, u64)>,
    /// (M2 F6) This member's lateness reports, sent in its `Progress`.
    lateness_out: Vec<crate::codec::Lateness>,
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
    /// (Tests only; the stamp-ahead item's red control, @engine-architect) Park an entry stamped past this member's
    /// reach beside its chain instead of linking it: its successors stay unlinked here, so their verdicts are never
    /// decided here. A test switch rather than a `Mutation`, so the control runs in every test build.
    #[cfg(test)]
    pub(crate) park_beside_chain: bool,
    /// (Tests only, the F6 cleanup) Each entry this member linked with a stamp below the h it had already given out,
    /// with that h: a settled frame passed it while it was in flight (`Sim::passed` reads it). Honest runs link none:
    /// h waits on every member's chains.
    #[cfg(test)]
    pub(crate) linked_below_h: Vec<(EntryRef, Frame)>,
    /// (Tests only, the F6 cleanup's red control) h given out at the present, whatever the chains hold: the regression
    /// `Sim::passed` measures. A test switch rather than a `Mutation`, so the control runs in every test build.
    #[cfg(test)]
    pub(crate) h_at_present: bool,
    /// The current epoch's governance state (agreement.md 8): who may admit.
    gov: GovState,
    /// The entry log on disk (P2-8): every frame `trim` drops from memory, for `entries_spilled`. `None` keeps no log
    /// there (the seam's default answer).
    spill: Option<std::cell::RefCell<Box<dyn crate::spill::SpillLog>>>,
    /// `entries_spilled` asks below `kept_from` with nothing to give (`AgreeStats::spill_misses`).
    spill_misses: std::cell::Cell<u64>,
    /// Members that left in an earlier epoch: their stray messages and entries are dropped without a fault.
    former: Vec<MemberKey>,
    /// This member signed its own `Leave`: it signs nothing after it.
    left: bool,
    /// (M2 F6) This member's own `Leave`: its chain, seq and the host time it was signed (`leave_settled`).
    my_leave: Option<(ChainKey, u64, i64)>,
    /// (M2 F6) Per member, the seq it reports holding through on each chain, from the heads of its `Progress`: the
    /// receipts a leaver waits for.
    receipts: BTreeMap<MemberKey, BTreeMap<ChainKey, u64>>,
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
    /// Arrivals left out as fetched: late by construction.
    pub fetched: u64,
}
/// Samples needed before the lag adapts.
const LATENESS_MIN: usize = 32;
/// The payload of a `Leave` entry, class Protocol (agreement.md 8), the leaver's last entry, and its test. They live in
/// pe-seams, so that S2's replica reads a `Leave` without depending on S3's implementation.
pub use pe_seams::{ADMIT, Admit, GovState, LEAVE, ROLE_ADMIN, is_leave};

/// (M2 F6) How long a leaver waits for every present member's receipt of its `Leave` before it quits anyway (a
/// setting [I]; it only bounds how long a quitting machine lingers).
const LEAVE_SETTLE_LIMIT_NS: i64 = 5_000_000_000;

/// How long nothing has come from a member, forwarded or not, who no longer limits the frame a merged world is asked at
/// ([`Agreement::horizon_but_held`]).
const AWAY_NS: i64 = 3_000_000_000;
/// (Regions, step 4) The same for everybody as long as somebody who was away is heard again and nothing has settled with their return in it ([`Node::is_away`]). While a return is worked out a slow machine
/// stands still for some seconds, also one that never was away and only takes in what the others joined. Counted as another time apart, one return became six, each over a longer history (case 45, 892),
/// and all that hadn't settled since a return was stepped again, for two minutes each time (case 46, `l46-1001b`).
const BACK_NS: i64 = 15_000_000_000;
/// (Regions, step 5) After so long without a word from somebody, the others look whether they left an action that somebody lacks: so long
/// before [`AWAY_NS`] that it is there before anybody settles without them.
const QUIET_NS: i64 = 1_500_000_000;
/// For so long after somebody left or was removed they look for that too.
const OUT_NS: i64 = 10_000_000_000;

/// (S3 v1.20, "Not responding".) Seconds of not hearing a member acting before pe-app says it isn't responding, at
/// least; twice the current view's timeout when that is longer ([`Agreement::not_heard`]).
const NOT_RESPONDING_S: f64 = 5.0;

/// (v0.1.3 P2-3; design note 5.) A member announces its chains' heads to every other member this often, on a timer of
/// its own: cuts stop in a stall, and a lost tail (a burst's last entries lost, the author quiet since) shows nowhere
/// else.
const HEADS_EVERY_NS: i64 = 250_000_000;
/// An author's announcements are checked at most once in this long: an honest one sends one per [`HEADS_EVERY_NS`] and
/// one per link back, and one ignored costs only until the next.
const HEADS_MIN_NS: i64 = 100_000_000;

/// Pacing's ack delay is the least of a member's latest this many samples (one per vote that names a new own entry,
/// so about 3 to 10 s of votes). A count, not a time, so an outage of any length keeps the samples from before it,
/// and the one sampled from the flush (the outage's age) is the only outsized one.
const ACK_SAMPLES: usize = 32;
/// How long the own chain's times are kept for sampling ack delays: longer than any delay pacing needs to allow.
const OWN_TIMES_NS: i64 = 10_000_000_000;

/// At most this many chains per author tracked from other members' heads alone (votes' before F6, `Progress`
/// receipts since): as many as an honest author can have open.
const MAX_VOTE_CHAINS: usize = codec::MAX_ANN_CHAINS;
/// A range refetch claimed only by a vote's heads is given up after this many unanswered asks (the retry doubles,
/// so about 15 s at the default retry).
const RANGE_GIVE_UP: u32 = 5;
/// This long after a claim was given up it counts again, if its voter still makes it, and is asked for anew. A lying voter
/// costs a round of [`RANGE_GIVE_UP`] asks every 25 s or so.
const CLAIM_AGAIN_NS: i64 = 10_000_000_000;
/// How long an ask for what was missed during an absence waits before its first repeat, and [`MISSED_DOUBLINGS`] times
/// twice as long after that. Its answers are many and long, and queue up on the way: asked again after
/// [`NodeConfig::fetch_retry_ns`], the same entries came twice and held up the rest. On a line of 100 KB a second with 150 ms
/// and 1 % loss, 145 s for two minutes missed instead of 227 [V, one run in pe-net's core test]. With [`RANGE_GIVE_UP`] asks
/// a claim there is given up after 18 s.
const MISSED_RETRY_NS: i64 = 2_000_000_000;
const MISSED_DOUBLINGS: u32 = 1;
/// That holds as long as more than this much of a chain is missing, in seconds: for a short hiccup, and for the last piece of
/// a long absence, half a second is as right as in play.
const MISSED_MIN_S: u64 = 5;
/// A gap is asked for by range only once it has lasted this long (a reorder in flight closes sooner).
const GAP_WAIT_NS: i64 = 150_000_000;
/// (Join alignment A1) The least gap between two Admit messages taken from one sender outside the kept keys.
const STRANGER_ADMIT_NS: i64 = 250_000_000;
/// At most this many such senders remembered.
const MAX_STRANGERS: usize = 1024;
/// (Join alignment A1, C4 (b)) The most `Admit`s naming one key an `Admit` message carries when none the fold holds
/// admits it ([`Node::own_admits`]): the session's member cap, as `own_admits` holds at most one per member, so before
/// its base, when a joiner can't tell admins apart, later-stamped forgeries can't push the real one out
/// (@engine-architect).
const OWN_ADMITS: usize = pe_seams::MAX_MEMBERS;
/// (Row 5's tick budget, @engine-architect) The ingest budget a session's node takes ([`NodeConfig::ingest_budget_ns`]):
/// about a quarter of a 60 Hz tick, 4 ms, in a release build. The debug value (40 ms) exists only for the test rows'
/// pace: a debug build checks entries about ten times slower, and at 4 ms a debug pe-app session row's join slipped.
pub const INGEST_BUDGET_NS: i64 = if cfg!(debug_assertions) { 40_000_000 } else { 4_000_000 };
/// The time between ticks that [`NodeConfig::ingest_budget_ns`] is meant for, ns.
const A_TICK: i64 = 1_000_000_000 / 60;
/// The most a late tick has, in budgets: 100 ms at 4 ms.
const MOST_BUDGETS: i64 = 25;

/// What a tick may spend on received entries when the last one was `since` ns ago: the same share of the time, however rarely the
/// ticks come. With the same time for every tick, a slow player took in less than came once their ticks were slow; what waited came in ever later,
/// so more was stepped again, and the ticks stayed slow.
pub(crate) fn budget_after(budget: i64, since: i64) -> i64 {
    let most = budget.saturating_mul(MOST_BUDGETS);
    let share = i128::from(budget) * i128::from(since.max(0)) / i128::from(A_TICK);
    i64::try_from(share).unwrap_or(i64::MAX).clamp(budget, most.max(budget))
}
/// (Join alignment C3) At most this many closing entries sent to a folded-out key at once.
const MAX_CLOSING: usize = 32;
/// (Row 5; @engine-architect's M1 on 33f98dd8e) A relink with no chain advancing for this long is reported stalled
/// (a fault), once per stall. It goes on waiting: a gap that doesn't fill is a desync to repair, never grounds for
/// reporting this member's own removal.
const RELINK_STALL_NS: i64 = 30_000_000_000;

/// How the fault starts that says so ([`Fault::detail`]). Until those chains link, this member's list of who is present
/// stands still.
pub const RELINK_STALLED: &str = "relink stalled";

/// A re-base's relink ([`Node::rebase`]): the present set from before, each short chain's seq linked before, the sum
/// of their linked seqs when last advanced and when (host ns), and whether this stall was reported.
#[derive(Clone, Debug)]
struct Relink {
    before: Vec<MemberKey>,
    short: BTreeMap<ChainKey, u64>,
    linked: u64,
    since: i64,
    stalled: bool,
}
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
/// The same for an author who sends this member nothing but the word they give everybody every 250 ms, as somebody far away does where members send each other only what concerns
/// them: four of those. One that comes late is no reason to ask.
const RELAY_FAR_NS: i64 = 1_000_000_000;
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
/// The same where members send each other only what concerns them: whoever isn't heard at all for [`AWAY_NS`] is gone on without there, and with three players there is no
/// other to ask.
const RELAY_AVOID_PARTS_NS: i64 = 1_000_000_000;
/// (Dead-pair item) A forwarder silent here this long is left for the next best: four of its head announcements'
/// periods ([`HEADS_EVERY_NS`]).
const RELAY_PEER_SILENT_NS: i64 = 1_000_000_000;

/// (Row 5's tick budget) Entries [`Node::repredict`] links between two checks of the tick's link budget.
const LINK_CHUNK: usize = 32;

/// (Row 5's tick budget; diagnostics) Running totals of `receive`'s parts, ns, and its longest single entry.
#[derive(Clone, Copy, Debug, Default)]
struct ReceiveTimes {
    decode: u64,
    entries: u64,
    deferred: u64,
    other: u64,
    longest_entry: u64,
}

/// Nanoseconds since `start`, saturating.
fn nanos_since(start: std::time::Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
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

fn rejected_kind(r: &Rejected) -> FaultKind {
    match r {
        Rejected::Shape(_) => FaultKind::Malformed,
        Rejected::OtherLine => FaultKind::WrongLine,
        Rejected::BadSignature => FaultKind::BadSignature,
    }
}

/// One of this member's own chains it adds nothing more to ([`Node::closed`]): its last entry, and that one's stamp.
#[derive(Clone, Copy, Debug)]
struct ClosedChain {
    key: ChainKey,
    seq: u64,
    id: EntryRef,
    stamp: Frame,
}

impl Node {
    /// The lowest, over every chain of member `m` held here, of the stamp its contiguous prefix reaches, as
    /// [`EntrySource::horizon`] takes it (the horizon is the lowest of these over the present members, held from going
    /// back): this member can count every entry `m` stamped below it as held, and as in effect.
    pub(crate) fn member_horizon(&self, m: &MemberKey) -> Frame {
        let here = self.member_horizon_but(m, &BTreeSet::new());
        self.holding.first(m).map_or(here, |f| here.min(f))
    }

    /// Whether nothing has come from `m`, by whomever, for long enough to go on without them: for [`AWAY_NS`], or for [`BACK_NS`] while somebody's return is on its way. What settles, what is stepped again and
    /// what is held back all go by this one: with two times it was settled without somebody of whom nothing was held back (@chunks-reviewer).
    fn is_away(&self, m: &MemberKey) -> bool {
        self.unheard_ns(m) > if self.holding.may_pause(m) { BACK_NS } else { AWAY_NS }
    }

    /// For how long nothing has come from `m`, by whomever.
    fn unheard_ns(&self, m: &MemberKey) -> i64 {
        let since = self.last_heard.get(m).map(|t| t.0).or(self.started).unwrap_or(self.now.0);
        self.now.0.saturating_sub(since)
    }

    /// (M3 A8, 1c-4) [`Node::member_horizon`] with the chains of `but` left out. A member all of whose chains are left out
    /// limits nothing.
    fn member_horizon_but(&self, m: &MemberKey, but: &BTreeSet<ChainId>) -> Frame {
        let mut low: Option<Frame> = None;
        let keys = self.log.keys();
        if *m == self.me {
            // It stamps none below its next-stamp frame (P2-3), and holds its own but for a gap a re-base left.
            return self.own_held_through();
        }
        if let Some(low) = self.horizon_by_numbers(m, but) {
            return low;
        }
        let (mut any, mut left_out, mut unheld) = (false, false, false);
        let admitted = Some(self.opened_at(m));
        // (M2 F6, @engine-architect's (a)) An author that broke its stamping promise here is counted by its real
        // entries alone.
        // Nor does an announcement from before its current admission.
        let ann = (self.announced.get(m)).filter(|_| {
            self.broken_promises.get(m).map(|b| &b.0) != admitted.as_ref()
                && self.announced_opened.get(m) == admitted.as_ref()
        });
        // An announced next-stamp frame counts at most up to this member's present plus the frame tolerance, and
        // not at all before it has a present.
        let cap = self.present.map(|p| Frame(p.0.saturating_add(self.tolerance_frames())));
        let counted = |next: Frame| cap.map(|c| next.min(c));
        // (Stamp-ahead item) A head stamped far ahead (held back, or imported) counts at most up to this member's
        // present plus the frame tolerance, as an announcement does: its stamp enters no arithmetic here.
        let head = |key: &ChainKey| {
            let fin = self.final_high.get(key).copied();
            let linked = self.pred_head.get(key).and_then(|(_, id)| self.log.get(key, id)).map(|e| e.entry.stamp);
            fin.max(linked).map(|h| h.min(self.stamp_cap()))
        };
        let opened = self.opened_at(m);
        // (The 12-21 test's point 2) A key admitted again plays on a new chain, its Node's own, and its chain from
        // before stays in the log. Once this member holds the new one, the old one counts as any departed author's: the
        // process that wrote it is gone, and no announcement names it, so it would hold h at the admission for good.
        let plays_since = keys.iter().any(|k| k.author == *m && head(k).is_some_and(|h| h >= opened));
        let named = |c: ChainId| ann.is_some_and(|(_, cs, _)| cs.iter().any(|n| n.chain == c));
        for &key in keys.iter().filter(|k| k.author == *m) {
            let Some(h) = head(&key) else { continue };
            if plays_since && h < opened && !named(key.chain) {
                continue;
            }
            if but.contains(&key.chain) {
                left_out = true;
                continue;
            }
            any = true;
            // Nothing of its author stamped below its admission frame has effect, on any chain (S3 v1.20), so an
            // old chain of a key admitted again holds the horizon no lower than that (@fable-reviewer's Low).
            let mut h = admitted.map_or(h, |f| h.max(f));
            // Held through the head its author last announced for it: it stamps nothing there below its
            // next-stamp frame any more (design note 2.3, P2-3). A chain that ended stops counting this way. An
            // announcement that names no chain says its author's Node has signed nothing (pred_head drops an own
            // chain only when this member is removed, and a chain it closed is named for good), and a Node starts only at genesis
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
                // One counted above. The log can hold a chain's old entries and not its head: a joiner is sent what an idle
                // member did before its base, while its world names the end.
                if keys.contains(&key) && head(&key).is_some() {
                    continue;
                }
                if but.contains(&c.chain) {
                    left_out = true;
                    continue;
                }
                if self.linked_seq(&key) >= c.seq
                    && let Some(n) = counted(*next)
                {
                    let h = admitted.map_or(n, |f| f.max(n));
                    low = Some(low.map_or(h, |l| l.min(h)));
                    any = true;
                } else {
                    (any, unheld) = (false, true);
                    break;
                }
            }
        }
        if !any && left_out && !unheld {
            return Frame(u64::MAX);
        }
        if !any {
            // A member with no chain here counts from its admission, or else from the first frame this member
            // knows (the line's first cut, or E for a joiner): never above a stamp it can still send
            // (@fable-reviewer's Low on 67e61e31b: a member that never inputs left the horizon `None`).
            let f = self.opened_at(m);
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
    /// (M3 A8, own-chain) The chains this member signed on since it became a member, each with its last signed entry.
    fn own_signed(&self) -> impl Iterator<Item = (ChainKey, u64, EntryRef)> + '_ {
        // Those it closed since (1c-2), too.
        self.my_head.iter().copied().chain(self.closed.iter().map(|c| (c.key, c.seq, c.id)))
    }

    /// (M3 A8, own-chain) This member's own horizon: its next-stamp frame, but no higher than where one of its own
    /// chains stops linking short of what it signed. A re-base below entries that have left memory leaves such a gap:
    /// were it passed, a re-run would be given those frames as whole and build a world without what this player did.
    /// Only a gap holds it, or a tail the link budget parked: a twin's branch that won a fork of its chain doesn't.
    fn own_held_through(&self) -> Frame {
        let floor = self.opened_at(&self.me);
        let short = self.own_signed().filter_map(|(key, signed, _)| {
            let linked = self.linked_seq(&key);
            if linked >= signed {
                return None;
            }
            let (next, head) = (linked.saturating_add(1), self.pred_head.get(&key).map(|(_, id)| *id));
            if !self.log.ids_at(&key, next).is_empty() && self.log.next_at(&key, next, head).is_empty() {
                return None;
            }
            let at = head.and_then(|id| self.log.get(&key, &id)).map(|e| e.entry.stamp);
            Some(at.map_or(floor, |h| h.max(floor)))
        });
        short.fold(self.own_next(), Frame::min)
    }

    pub fn new(cfg: NodeConfig, signer: Box<dyn Signer>, verifier: Box<dyn Verifier>, now: HostTime) -> Node {
        let mut node = Node::build(cfg, signer, verifier, now);
        // What everybody holds at the start is no news; the first change of it is.
        node.roles_told = roles_held(node.fold.gov_at(node.fold.base()));
        node
    }

    /// (M2 F6, F5's live join; not built yet.) A joiner's node from an image at `base.frame` (F5 step 5): the fold
    /// starts at `Membership::on(base.frame, base.table)` (the imported world's member table, the fold's base rule),
    /// the log holds `base.heads` as its starting heads, h counts from `base.frame`, and every entry at or after it
    /// comes by the hole fetch. `cfg` carries the session's settings; its members are ignored (the table is the
    /// members). A refresh re-bases through the same rule. The body comes with F6's present-set and served-set
    /// commits; @api-eng codes the live join against this signature.
    pub fn join_at(
        cfg: NodeConfig,
        base: JoinBase,
        signer: Box<dyn Signer>,
        verifier: Box<dyn Verifier>,
        now: HostTime,
    ) -> Node {
        let mut node = Node::awaiting_base(cfg, signer, verifier, now);
        node.rebase(base);
        node
    }

    /// (M2 F6, F5's live join; not built yet.) A joiner between its `Admit` and its image (@api-eng's proposal): it
    /// announces itself as an idle author (a signed chainless `Heads`, `next` at its clock's present, every 250 ms) so
    /// h passes it, keeps what members send within the usual pending caps, serves nothing, refuses `submit`, and has an
    /// empty present set. [`Node::rebase`] then starts it from the image.
    pub fn awaiting_base(cfg: NodeConfig, signer: Box<dyn Signer>, verifier: Box<dyn Verifier>, now: HostTime) -> Node {
        // `cfg.members` here are the members the joiner's welcome named: whose messages it takes until its base.
        let mut node = Node::build(cfg, signer, verifier, now);
        node.awaiting = true;
        node
    }

    /// (M2 F6) Start, or start again, from an image at `base.frame`: the fold starts at `Membership::on(base.frame,
    /// base.table)` and takes the membership entries at or above it that it holds, the log takes `base.heads` as its
    /// starting heads, and h counts from `base.frame`. Used at the join and at every re-base (a history fetch to an
    /// earlier frame, a refresh). `base.table` is read from the imported world after its root matched, never from a
    /// donor's offer. The log on disk covers from the base again, also where it had let go of the frames there (M3 A8
    /// 1f), so a gap relinked below `kept_from` reads back from it; the row
    /// `a_gap_relinked_below_kept_from_after_a_rebase_reads_back_from_the_spill` pins it. It keeps them until the
    /// replica next says what its re-run reads (`rerun_reads_from`).
    ///
    /// (M3 A8, own-log) A chain the log on disk holds from the base on stays linked as it is
    /// ([`Node::links_on_disk`]), and then so does the frame memory serves from: below it the log answers.
    ///
    /// (M3 A8, 1c-4) A base at or above `kept_from` is a world taken, now live: every entry above it is in memory, so all of
    /// it links here, whatever the tick's budget, and only frames whose entries differ are reported as changed. A
    /// membership entry stamped below the base that the base's world lacks is reported too, though this node knew it: the
    /// fold forgets it, and nothing in that world's heads names it.
    pub fn rebase(&mut self, base: JoinBase) {
        self.rebase_onto(base, false);
    }

    /// (M3 A8, 1c-4; [`Agreement::rebase_live`]) [`Self::rebase`] onto a world that is live and was fed from here from its
    /// frame up. The re-run that made it may have taken longer than memory reaches back: were its frame then reported as
    /// changed, the whole re-run would start again as it ends (@engine-architect).
    pub fn rebase_live(&mut self, base: JoinBase) {
        self.rebase_onto(base, true);
    }

    fn rebase_onto(&mut self, base: JoinBase, live: bool) {
        // Before anything here changes: it is read from the fold and the log as they are.
        self.given = self.own_right();
        let last = self.base.unwrap_or(Frame(0));
        let ahead = !self.awaiting && (live || base.frame >= self.kept_from.max(last));
        let line = self.cfg.line;
        let mut heads: Vec<pe_seams::ChainHead> = base.heads.clone();
        heads.sort_by_key(|h| h.chain);
        let cut = Cut { at: CutRef { line, height: 0, frame: base.frame }, heads };
        let kicked = self.kicked_in(&base);
        self.never_counted.clear();
        if !self.awaiting {
            // By the members as they were up to now: the new fold knows nothing of the time before its base. With all the reads there
            // are, as a re-base is rare, and what isn't found out counts as missing.
            self.past_reads.set(PAST_READS);
            let past = self.past_chains(&cut.heads, base.frame);
            match self.rebase_in_place(&base, &cut, ahead, &kicked, &past) {
                Ok(()) => return,
                Err(Moved::Fork) => self.rebased.fork += 1,
                Err(Moved::Unread) => self.rebased.unread += 1,
                Err(Moved::Stamps) => self.rebased.stamps += 1,
            }
            let named: BTreeMap<_, _> = cut.heads.iter().map(|h| (h.chain, h.seq)).collect();
            let whole = self.pred_head.keys().filter(|k| !past.contains_key(&k.chain));
            let theirs = whole.flat_map(|k| self.log.after_by_seq(k, named.get(&k.chain).copied().unwrap_or(0)));
            let linked = |e: &&SignedEntry| e.entry.stamp < base.frame && self.on_linked_path(e);
            self.never_counted = theirs.flat_map(|(_, at)| at).filter(linked).map(|e| e.id()).collect();
        }
        let on_disk = self.links_on_disk(&cut);
        self.write_out(base.frame);
        self.note_holes(&cut, |k| on_disk.contains_key(k));
        self.keep_through(base.frame);
        let left = self.leave_branches(&cut, |k| on_disk.contains_key(k));
        if ahead || (!self.awaiting && base.frame >= self.kept_from) {
            self.prune_below(&cut, &left);
        }
        let mut members: Vec<MemberKey> = base.table.members().keys().copied().collect();
        members.sort();
        members.dedup();
        // The present set before: a running node's, or for a joiner awaiting its first base, the base's table.
        let before = if self.awaiting { members.clone() } else { self.cfg.members.clone() };
        if self.awaiting {
            self.first_base = Some(base.frame);
            self.before_starts.begin_anew();
            self.old_due = true;
            self.openings_base = base.frame;
            // The welcome's members were kept until now. One the base's table lacks has left, by a kick the inviter hadn't
            // heard of yet, say, and may have played on: what it did past that had no effect, so the base's heads don't name
            // it, and asked for, it would lie below the base and have the game fetch the whole history for nothing. From
            // here on the keep rule holds for them too: those the table names, and whom an `Admit` held here lets in.
            let log = &self.log;
            let held = self.by_seq.iter().flat_map(|(k, m)| m.values().filter_map(move |id| log.get(k, id)));
            self.kept = held.filter_map(pe_seams::lets_in).chain([self.me]).collect();
        }
        self.kept.extend(members.iter().copied());
        // The same goes for whoever was kicked by an action that only the new base has.
        self.kept.retain(|k| !kicked.contains(k));
        self.cfg.members = members;
        self.cfg.genesis = cut.clone();
        self.final_heads = cut.clone();
        // The fold starts at the imported world's table at the base (the fold's base rule); every membership entry at
        // or above it that this node holds is folded again as its chain is predicted below.
        self.fold = pe_seams::Membership::on(base.frame, base.table.clone());
        let known = std::mem::take(&mut self.gov_at);
        // (The trim) The floors and checkpoints the range jobs read from are re-set below (@engine-architect).
        self.range_jobs.clear();
        self.held_at.clear();
        self.held_seqs.get_mut().clear();
        self.held_back.set(self.held_back.get() + 1);
        self.mark_held_back();
        self.rejudge_from = None;
        let served = std::mem::take(&mut self.view_by_frame);
        let was_kept_from = self.kept_from;
        self.final_by_frame.clear();
        self.final_bytes = 0;
        self.predicted.clear();
        // (Stamp-ahead item, @neon-reviewer's High) With the prediction: the re-link below holds back again what is
        // still out of reach, so an entry is never both held back and in effect.
        self.held_ahead.clear();
        // Each chain's seq linked before the re-base: it relinks through these before the present set may change.
        // One that hasn't since an earlier re-base owes that one's seq still (M3 A8, own-chain).
        // One that ends with what was passed over owes only its last entry.
        let owes = |(k, (seq, id)): (&ChainKey, &(u64, EntryRef))| {
            (*k, self.gaps.ending(k, *seq, id).map_or(*seq, |s| s.from.saturating_sub(1)))
        };
        let mut targets: BTreeMap<ChainKey, u64> = self.pred_head.iter().map(owes).collect();
        for (k, seq) in self.relinking.iter().flat_map(|r| &r.short) {
            let t = targets.entry(*k).or_insert(*seq);
            *t = (*t).max(*seq);
        }
        // Of a branch this node has left, nothing past the base's head: the other one may be shorter.
        for (k, seq) in &left {
            targets.insert(*k, *seq);
        }
        // Nobody else's is ever linked again.
        targets.retain(|k, _| self.kept.contains(&k.author));
        self.pred_head.clear();
        self.leave_waits.clear();
        self.past_forks.clear();
        self.kept_places.retain(|k, _| on_disk.contains_key(k));
        self.pred_high.clear();
        self.path_high.retain(|k, _| on_disk.contains_key(k));
        let passed_over = self.gaps.begin_anew();
        // (The trim) The linked path restarts at the base's heads: each chain's floor comes down below its head there
        // (to 0 for a chain the base doesn't name), so what links above it is taken in again, the head itself included.
        // Its high through the new floor is the base head's stamp, as the re-base's own `pred_high` below; with the
        // head not held, none: the joiner's rule for a head below its base, which main already has (@engine-architect's
        // M1 and condition 3: the pruned high above it no longer counts, and no new judgement is made here).
        for key in self.log.keys() {
            if let Some(link) = on_disk.get(&key) {
                // Linked through its floor, and on from there as `repredict` takes it up below.
                self.pred_head.insert(key, link.floor);
                if let Some(was) = passed_over.get(&key) {
                    self.gaps.keep_below(key, was, link.floor.0);
                }
                self.cut_path_high(&key, link.floor.0);
                if let Some(high) = self.log.pruned_high(&key) {
                    self.pred_high.insert(key, high);
                }
                if let Some((seq, at)) = link.first {
                    // So that nothing of it reads as stamped below the base ([`EntrySource::entries_past`]).
                    self.log.note_pruned(&key, seq, at);
                }
                continue;
            }
            let head = cut.heads.iter().find(|h| h.chain == key.chain && h.author == key.author);
            let at = head.map_or(0, |h| h.seq);
            // (M3 A8, 1c-4; @world-chunks) The base's head is the floor entry itself, on disk, with the next one still in
            // memory: the chain links on from it, and the floor stays where memory begins.
            if ahead && at > 0 && self.log.floor(&key) == at && self.log.floor_id(&key) == head.map(|h| h.entry) {
                if let Some(high) = self.log.pruned_high(&key) {
                    self.pred_high.insert(key, high);
                }
                continue;
            }
            let held = head.and_then(|h| self.log.get(&key, &h.entry));
            let (high, below) = (held.map(|e| e.entry.stamp), held.and_then(|e| e.entry.prev));
            let floor = self.log.floor(&key);
            self.log.lower_floor(&key, at.saturating_sub(1), high, below);
            self.lost_below(key, at, floor, passed_over.get(&key));
        }
        for h in &cut.heads {
            let key = ChainKey { author: h.author, chain: h.chain };
            if let Some(e) = self.log.get(&key, &h.entry).filter(|_| !on_disk.contains_key(&key)) {
                self.pred_high.insert(key, e.entry.stamp);
                self.path_high.entry(key).or_default().insert(h.seq, (h.entry, e.entry.stamp));
            }
        }
        self.started_at = base.frame;
        // It is another world from here on.
        self.is_another_world_from(base.frame);
        self.had_settled = None;
        if on_disk.is_empty() {
            self.kept_from = base.frame;
        }
        self.base = Some(base.frame);
        if let Some(spill) = &self.spill {
            spill.borrow_mut().cover_from(base.frame);
        }
        self.log_keep.rerun = Some(base.frame);
        // (Row 5's history fetch) The world starts again at the base: h, never back otherwise, is taken again from
        // what links from here. During a relink it sits at the lowest point a short chain has relinked to, so a history
        // job reading frames below h reads complete frames, and the replica signs none in the gap.
        self.horizon_high.set(None);
        self.below_base.clear();
        // This member's signature pairs start again from the base (its world was replaced).
        self.sigs.restart_pairs_of(self.me, base.frame);
        self.withdraw_from(Frame(0));
        // What was announced while it waited counted unseen ([`Node::same_membership`]).
        if self.awaiting {
            self.announced.clear();
            self.announced_sigs.clear();
            self.older.clear();
            self.announced_opened.clear();
            // Of whoever came in while it waited nothing was taken: until now it didn't know them ([`NodeConfig::members`]). Nobody has been silent for longer than since they are known, or they'd be held back at once, as if
            // they had been apart, and this member would plan a return from before its own start, for good ([`Node::unheard_ns`]; batch 1105).
            self.started = Some(self.now.0);
        }
        self.awaiting = false;
        self.rebases += 1;
        let reported = self.changed_from.take();
        let reported = if ahead { reported } else { Some(reported.map_or(base.frame, |c| c.min(base.frame))) };
        self.quiet_present = true;
        // (M3 A8, own-log) The membership entries those chains keep below their floors: folded where they were, since
        // linking passes them no more.
        for (f, v) in known.range(base.frame..) {
            let below = |e: &&SignedEntry| on_disk.get(&ChainKey::of(e)).is_some_and(|l| e.entry.seq <= l.floor.0);
            let v: Vec<SignedEntry> = v.iter().filter(below).cloned().collect();
            if !v.is_empty() {
                self.fold_frame(*f, &v);
            }
        }
        for key in self.log.keys() {
            self.repredict(key);
        }
        if ahead {
            self.link_whole();
            // What links below the base changed; from the base on, what isn't served as before.
            let below = self.changed_from.filter(|f| *f < base.frame);
            let frames = served.range(base.frame..).chain(self.view_by_frame.range(base.frame..)).map(|(f, _)| *f);
            let differs = frames.filter(|f| *f >= was_kept_from && served.get(f) != self.view_by_frame.get(f)).min();
            // Below what memory served there is nothing to compare: there it is what links now and never did before.
            let mut fresh = None;
            for (key, m) in self.by_seq.iter().filter(|_| base.frame < was_kept_from) {
                let linked = self.linked_seq(key);
                let from = targets.get(key).copied().unwrap_or(0) + 1;
                if from <= linked {
                    let stamps = m.range(from..=linked).filter_map(|(_, id)| self.log.get(key, id));
                    fresh = stamps.map(|e| e.entry.stamp).filter(|f| *f >= base.frame).chain(fresh).min();
                }
            }
            self.changed_from = [reported, below, differs, fresh].into_iter().flatten().min();
        } else {
            self.changed_from = [reported, self.changed_from].into_iter().flatten().min();
        }
        self.quiet_present = false;
        self.unsure_of_served(Frame(0));
        self.judge_served();
        // (M3 A8, 1c-1; @neon-reviewer) What was folded again is no news, but a membership entry this node held and had
        // never linked is: a joiner's log holds a late kick below its base that the imported world lacks, and nothing in
        // that world's heads shows it.
        // Ahead, any that links below the base is lacked there, and one above it may be gone.
        let new = |f: &Frame, es: &[SignedEntry]| {
            (ahead && *f < base.frame) || es.iter().any(|e| !known.get(f).is_some_and(|k| k.contains(e)))
        };
        let came = self.gov_at.iter().find(|(f, es)| new(f, es)).map(|(f, _)| *f);
        let gone = known.range(base.frame..).find(|(f, es)| ahead && self.gov_at.get(f) != Some(*es)).map(|(f, _)| *f);
        if let Some(f) = [came, gone].into_iter().flatten().min() {
            self.members_from = Some(self.members_from.map_or(f, |c| c.min(f)));
        }
        // (Row 5) Chains that don't link through what they held before: a gap below the old base. The present set
        // stays as before until they do, and their fetch starts at once (no gap wait).
        let short: BTreeMap<ChainKey, u64> = targets.into_iter().filter(|(k, seq)| self.linked_seq(k) < *seq).collect();
        // (A joiner's first base too, @engine-architect) A chain held past a hole above the base's head
        // (entries that came while this node awaited its base, or before a re-base) is asked for at once, with no gap
        // wait: the hole may hold this member's own `Admit`.
        let now_ns = self.now.0;
        let holes: Vec<(ChainKey, u64)> = (self.by_seq.iter())
            .filter_map(|(k, m)| {
                let linked = self.linked_seq(k);
                m.keys().next_back().filter(|high| **high > linked + 1).map(|_| (*k, linked + 1))
            })
            .collect();
        for (k, next) in holes {
            self.gap_since.insert(k, (next, now_ns.saturating_sub(GAP_WAIT_NS)));
        }
        self.cfg.members = before.clone();
        if short.is_empty() {
            self.relinking = None;
            self.end_relink(before);
        } else {
            let now = self.now.0;
            for k in short.keys() {
                let next = self.linked_seq(k) + 1;
                self.gap_since.insert(*k, (next, now.saturating_sub(GAP_WAIT_NS)));
            }
            let linked = short.keys().map(|k| self.linked_seq(k)).sum();
            self.relinking = Some(Relink { before, short, linked, since: now, stalled: false });
        }
    }

    /// (M3 A8, 1c-4) A re-base where every chain held here goes through the base's head on it, whole from there on, or stops
    /// short of it: nothing that is linked changes, so it all stays linked, served and in memory, and leaves by the trim as
    /// ever. (The whole re-base writes out, forgets and links again everything memory holds, in one call: 0.14 s with 3
    /// members, 0.55 s with 8 [V].) What moves is the base: the starting table and heads, the fold, h, this member's
    /// signature pairs, and what is told of as below it. Also for a base further back, a history fetch's, which a re-run is
    /// fed from. Changes nothing and says why if some chain's path would move.
    ///
    /// `kicked`: [`Node::kicked_in`]. `past`: [`Node::past_chains`] of the world, by the members up to now.
    fn rebase_in_place(
        &mut self,
        base: &JoinBase,
        cut: &Cut,
        ahead: bool,
        kicked: &BTreeSet<MemberKey>,
        past: &BTreeMap<ChainId, Frame>,
    ) -> Result<(), Moved> {
        #[cfg(test)]
        if self.whole_rebases {
            return Err(Moved::Fork);
        }
        // (@world-chunks, @design-reviewer) Frames that neither memory nor the log on disk can give, as where that log broke or
        // starts later: the whole re-base says from where the log counts, or the re-run would be fed nothing for them.
        let on_disk = base.frame >= self.started_at && self.log_covers(base.frame);
        if base.frame < self.kept_from && !on_disk {
            return Err(Moved::Unread);
        }
        let named = cut.heads.iter().map(|h| (ChainKey { author: h.author, chain: h.chain }, h.seq));
        let mut seqs: BTreeMap<ChainKey, u64> = self.log.keys().into_iter().map(|k| (k, 0)).collect();
        seqs.extend(named);
        let (mut frames, mut lacked, mut pruned, mut short) =
            (BTreeMap::new(), Vec::new(), Vec::new(), BTreeSet::new());
        for key in seqs.keys() {
            match self.past_head(cut, key, &mut frames)? {
                PastHead::On { lacked: at, read } => {
                    lacked.extend(at.map(|at| (*key, at)));
                    pruned.extend(read.map(|(seq, at)| (*key, seq, at)));
                }
                PastHead::Short => {
                    short.insert(*key);
                }
            }
        }
        self.note_holes(cut, |k| !short.contains(k));
        self.keep_through(base.frame);
        for (key, seq, at) in pruned {
            // So that no more of it reads as stamped below the base than is ([`EntrySource::entries_past`]).
            self.log.note_pruned(&key, seq, at);
        }
        // The fold starts again at the base, so nothing late from below it takes effect in a world that lacks it (the
        // game fetches the history first), with the membership entries from the base up in it again.
        let mut judged = *self.fold.gov_at(base.frame) == base.table;
        let last = self.fold.base();
        self.kept.extend(base.table.members().keys().copied());
        self.kept.retain(|k| !kicked.contains(k));
        // Only what had an effect: not what somebody did once they were taken out.
        lacked = lacked.into_iter().filter_map(|(k, at)| Some((k, at.max(*past.get(&k.chain)?)))).collect();
        self.fold = pe_seams::Membership::on(base.frame, base.table.clone());
        for e in self.gov_at.range(base.frame..).flat_map(|(_, es)| es) {
            self.fold.insert(e);
        }
        // Between a base further back and the last one, frames were judged by the last one's table.
        judged &= self.fold.ops().next().is_none_or(|(place, _)| place.0 >= last);
        self.cfg.genesis = cut.clone();
        self.final_heads = cut.clone();
        self.base = Some(base.frame);
        self.is_another_world_from(base.frame);
        self.log_keep.rerun = Some(base.frame);
        self.horizon_high.set(None);
        self.sigs.restart_pairs_of(self.me, base.frame);
        self.withdraw_from(Frame(0));
        self.rebases += 1;
        self.rebased.in_place += 1;
        if !ahead {
            self.changed_from = Some(self.changed_from.map_or(base.frame, |c| c.min(base.frame)));
        }
        self.unsure_of_served(Frame(0));
        self.judge_served();
        // What is linked past the heads and stamped below the base: the world lacks it, and linking passes it no more.
        self.below_base.clear();
        for (key, at) in lacked {
            self.below_base.insert(key, at);
            self.events.push(AgreeEvent::BelowBase { at, author: key.author, chain: key.chain });
            self.changed_from = Some(self.changed_from.map_or(at, |c| c.min(at)));
        }
        let past = |e: &SignedEntry| e.entry.seq > seqs.get(&ChainKey::of(e)).copied().unwrap_or(0);
        let members = self.gov_at.range(..base.frame).find(|(_, es)| es.iter().any(past)).map(|(f, _)| *f);
        if let Some(f) = members.filter(|_| ahead) {
            self.members_from = Some(self.members_from.map_or(f, |c| c.min(f)));
        }
        if !judged {
            self.rejudge_above(Frame(base.frame.0.saturating_sub(1)));
        }
        // While chains still relink from an earlier re-base, the present set stays as it was before that one.
        if self.relinking.is_none() {
            let before = self.cfg.members.clone();
            self.end_relink(before);
        }
        for key in short {
            let head = cut.heads.iter().find(|h| h.chain == key.chain && h.author == key.author);
            if let Some((h, e)) = head.and_then(|h| self.log.get(&key, &h.entry).map(|e| (h, e))) {
                let at = e.entry.stamp;
                let high = self.pred_high.get(&key).map_or(at, |x| at.max(*x));
                self.pred_high.insert(key, high);
                self.path_high.entry(key).or_default().insert(h.seq, (h.entry, high));
            }
            self.repredict(key);
        }
        Ok(())
    }

    /// (M3 A8, 1c-4) Links every chain on through all it holds, and judges every frame a fold change left, in this call.
    fn link_whole(&mut self) {
        while !self.relink_more.is_empty() || self.rejudge_from.is_some() {
            // At least one chunk, or one frame, a round.
            for key in std::mem::take(&mut self.relink_more) {
                self.repredict(key);
            }
            if self.rejudge_from.is_some() {
                self.rejudge_step();
            }
        }
    }

    /// (Join alignment A7, C3) The change of the present set across a re-base, once, from the present set `before`:
    /// a joiner whose `Admit` is void at the new base (its admitter's late kick, stamped below its old base) is told so
    /// here, from its own fold.
    fn end_relink(&mut self, before: Vec<MemberKey>) {
        let now = self.members_after(&before);
        self.report_present(&before, &now);
        let returned = self.report_returns(&before, &now);
        self.report_roles(&before);
        if now != self.cfg.members || returned {
            self.present_changes += 1;
        }
        self.cfg.members = now;
    }

    /// (Row 5) Each tick after a re-base below what this node held: once every chain links through its seq from before,
    /// the present set follows the fold again. With no chain advancing for [`RELINK_STALL_NS`] the stall is reported
    /// once (a fault), and the present set stays as before.
    fn check_relink(&mut self) {
        let Some(r) = &self.relinking else { return };
        let done = r.short.iter().all(|(k, seq)| self.linked_seq(k) >= *seq);
        if done {
            let r = self.relinking.take().expect("checked above");
            self.end_relink(r.before);
            return;
        }
        let linked: u64 = r.short.keys().map(|k| self.linked_seq(k)).sum();
        let now = self.now.0;
        let me = self.me;
        let r = self.relinking.as_mut().expect("checked above");
        if linked > r.linked {
            (r.linked, r.since, r.stalled) = (linked, now, false);
        } else if !r.stalled && now.saturating_sub(r.since) >= RELINK_STALL_NS {
            r.stalled = true;
            let detail =
                format!("{RELINK_STALLED}: {} chains short of what this member held before its re-base", r.short.len());
            self.events.push(AgreeEvent::Fault(Fault { from: me, author: None, kind: FaultKind::Protocol, detail }));
        }
    }

    fn build(cfg: NodeConfig, signer: Box<dyn Signer>, verifier: Box<dyn Verifier>, now: HostTime) -> Node {
        let me = signer.key();
        let start = cfg.genesis.at.frame;
        Node {
            me,
            signer,
            verifier,
            log: ChainLog::new(cfg.line),
            by_ref: BTreeMap::new(),
            my_head: None,
            closed: Vec::new(),
            out: Vec::new(),
            events: Vec::new(),
            final_heads: cfg.genesis.clone(),
            deferred: BTreeMap::new(),
            defer_store: None,
            shed_from: BTreeMap::new(),
            held_high: BTreeMap::new(),
            held_ahead: std::collections::BTreeSet::new(),
            ahead_raised: BTreeMap::new(),
            shed_entries: 0,
            below_floor: 0,
            range_capped: 0,
            spill_frames_tick: 0,
            range_jobs: BTreeMap::new(),
            range_turn: None,
            outage_admitted: 0,
            verify_budget: BTreeMap::new(),
            unchecked: BTreeMap::new(),
            unchecked_chains: BTreeMap::new(),
            unchecked_turn: [None; 2],
            fast_checks: BTreeMap::new(),
            fast_checked: BTreeMap::new(),
            fast_serves: BTreeMap::new(),
            served_anew: BTreeMap::new(),
            unchecked_shed: 0,
            past_forks: BTreeMap::new(),
            past_fork_copies: 0,
            kept_places: BTreeMap::new(),
            kept_place_copies: 0,
            #[cfg(test)]
            forks_forwarded: 0,
            #[cfg(test)]
            unlinked_forks: 0,
            receipt_wants: BTreeMap::new(),
            range_above: 0,
            answers_owed: None,
            in_line: None,
            let_through: BTreeMap::new(),
            answers_held: 0,
            past_reads: std::cell::Cell::new(PAST_READS),
            served_unsure: BTreeMap::new(),
            served_reads: SERVED_READS,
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
            serve_total: BTreeMap::new(),
            acked: BTreeMap::new(),
            ack_delay: BTreeMap::new(),
            final_by_frame: BTreeMap::new(),
            final_bytes: 0,
            predicted: BTreeMap::new(),
            pred_head: BTreeMap::new(),
            pred_high: BTreeMap::new(),
            path_high: BTreeMap::new(),
            gaps: gaps::Gaps::default(),
            before_starts: for_all::BeforeStarts::default(),
            holding: holding::Holding::default(),
            #[cfg(test)]
            goes_for_test: None,
            view_by_frame: BTreeMap::new(),
            fold: pe_seams::Membership::on(
                cfg.genesis.at.frame,
                cfg.genesis_table.opened(cfg.genesis.at.frame, cfg.genesis_gov.roles()),
            ),
            gov_at: BTreeMap::new(),
            held_at: BTreeMap::new(),
            horizon_high: std::cell::Cell::new(None),
            keep_tail: None,
            log_keep: Default::default(),
            changed_from: None,
            changed_before: None,
            members_from: None,
            kept_from: start,
            started_at: start,
            held_below: [BTreeMap::new(), BTreeMap::new()],
            held_short: [Default::default(), Default::default()],
            held_short_over: [false; 2],
            held_bytes: 0,
            held_cap: HELD_BELOW_BYTES,
            held_dropped: 0,
            wanted: BTreeMap::new(),
            final_high: BTreeMap::new(),
            arrived: BTreeMap::new(),
            void_reasons: BTreeMap::new(),
            stepped: None,
            announced_next: std::cell::Cell::new(Frame(0)),
            importing: false,
            awaiting: false,
            base: None,
            first_base: None,
            old_due: false,
            below_base: BTreeMap::new(),
            unasked: BTreeSet::new(),
            heard_of: Vec::new(),
            never_counted: BTreeSet::new(),
            rebases: 0,
            rebased: Rebased::default(),
            taken_in: 0,
            #[cfg(test)]
            whole_rebases: false,
            present_changes: 0,
            kept: cfg.members.iter().copied().collect(),
            kicked_reported: BTreeMap::new(),
            left_reported: BTreeMap::new(),
            leave_waits: BTreeMap::new(),
            quiet_present: false,
            relinking: None,
            void_seqs: BTreeMap::new(),
            stretches: Default::default(),
            held_seqs: std::cell::RefCell::default(),
            held_back: std::cell::Cell::default(),
            ingest_queue: std::collections::VecDeque::new(),
            ingest_backlog: std::collections::VecDeque::new(),
            ingest_chains: BTreeMap::new(),
            queued_seqs: BTreeMap::new(),
            receive_times: ReceiveTimes::default(),
            relink_more: BTreeSet::new(),
            rejudge_from: None,
            rejudging: false,
            work_spent_ns: 0,
            work_budget_ns: cfg.ingest_budget_ns,
            #[cfg(test)]
            an_entry_costs: None,
            work_open: None,
            last_heard: BTreeMap::new(),
            stranger_admits: BTreeMap::new(),
            own_admits: BTreeMap::new(),
            openings: BTreeMap::new(),
            roles_told: BTreeMap::new(),
            given: None,
            unproven_claims: 0,
            openings_base: Frame(0),
            own_return: None,
            came_in: Frame(0),
            came_in_by: std::cell::Cell::new(None),
            folded_out: BTreeMap::new(),
            progress: BTreeMap::new(),
            progress_sent: None,
            heads_sent: None,
            // (@neon-reviewer's L5 on F1b) Rounded to the cut grid from the start, at the default rate `rate_hz`
            // holds until the first tick sets the session's.
            sigs: crate::sigs::Sigs::new(pe_seams::sig_interval(cfg.sig_every, cfg.cut_every(60))),
            stating: stating::Stating::new(&cfg, me),
            #[cfg(any(test, feature = "test-util"))]
            spoils: None,
            telling: telling::Telling::default(),
            numbers: numbers::Numbers::default(),
            announced: BTreeMap::new(),
            announced_sigs: BTreeMap::new(),
            older: promises::Older::default(),
            broken_promises: BTreeMap::new(),
            announced_opened: BTreeMap::new(),
            // Genesis (or a joiner's E) is a checkpoint (@fable-reviewer's fix 1).
            pinned_over_cap: 0,
            trim_per_tick: TRIM_PER_TICK,
            trim_budget: TRIM_PER_TICK,
            trim_pending: false,
            merges_lapsed: 0,
            recasts: 0,
            floored: 0,
            floor_spared: 0,
            late_finals: BTreeMap::new(),
            budget: BTreeMap::new(),
            lateness: std::collections::VecDeque::new(),
            late_window: std::collections::VecDeque::new(),
            author_late: BTreeMap::new(),
            chain_lateness: BTreeMap::new(),
            lateness_dirty: false,
            lateness_counts: BTreeMap::new(),
            reported: BTreeMap::new(),
            lateness_out: Vec::new(),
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
            kept_aside: BTreeMap::new(),
            kept_at: BTreeMap::new(),
            had_settled: None,
            old_aside: Vec::new(),
            old_aside_at: None,
            implausible: BTreeMap::new(),
            implausible_at: BTreeMap::new(),
            rate_anchor: BTreeMap::new(),
            rate_since: 0,
            vote_claims: BTreeMap::new(),
            seen_stamp: BTreeMap::new(),
            own_tokens: None,
            #[cfg(test)]
            own_unbudgeted: false,
            #[cfg(test)]
            park_beside_chain: false,
            #[cfg(test)]
            linked_below_h: Vec::new(),
            #[cfg(test)]
            h_at_present: false,
            spill: None,
            spill_misses: std::cell::Cell::new(0),
            gov: cfg.genesis_gov.clone(),
            former: Vec::new(),
            left: false,
            my_leave: None,
            receipts: BTreeMap::new(),
            heard_new: BTreeMap::new(),
            acting: BTreeMap::new(),
            joined: BTreeSet::new(),
            now,
            present: None,
            rate_hz: 60,
            ticked: false,
            cfg,
        }
    }

    /// Own claims signed without the entry that gives the right for them, since that was too long to carry.
    pub fn unproven_claims(&self) -> u64 {
        self.unproven_claims
    }

    /// How many votes this member cast again on a pinned re-proposal of a split cut.
    pub fn recasts(&self) -> u64 {
        self.recasts
    }

    fn final_frame(&self) -> Frame {
        self.settled_frame()
    }

    /// (M2 F6, note 3) The settled frame: below it, every present member's announcement says nothing earlier is still
    /// to come (the horizon h). Local, never back. What "final" was read as before F6. Before any announcement, the
    /// node's start frame.
    pub fn settled_frame(&self) -> Frame {
        pe_seams::EntrySource::horizon(self).unwrap_or(self.cfg.genesis.at.frame).max(self.cfg.genesis.at.frame)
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

    /// Whether this node was given planted defect `m` (feature `mutants` only; always `false` without it).
    #[cfg(feature = "mutants")]
    fn mutated(&self, m: crate::mutants::Mutation) -> bool {
        self.cfg.mutation == Some(m)
    }

    #[cfg(not(feature = "mutants"))]
    #[inline(always)]
    fn mutated(&self, _m: crate::mutants::Mutation) -> bool {
        false
    }

    fn tolerance_frames(&self) -> u64 {
        if self.mutated(Mutation::HorizonRuleOff) {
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
        #[cfg(test)]
        if let Some(ns) = self.an_entry_costs {
            self.work_spent_ns = self.work_spent_ns.saturating_add(ns);
        }
        self.hold_with(e, from, at, false)
    }

    /// (@neon-reviewer's High and Medium on the trim) Whether `e` arrives at a remembered place and is dropped there,
    /// counted, before any check; at intake and when the deferred queue admits it (`admit_deferred` inserts directly,
    /// so an entry that waited there would pass the intake's drop; @fable-reviewer and @neon-reviewer).
    /// - A fork already found past the refork cut-off at its (chain, seq): raised and forwarded once already, and past
    ///   the cut-off never kept, so a branch there the log doesn't hold (the forwarded pair coming back) goes.
    /// - The seq of an entry that went to the spill and stays held (a GovOp, a head): the seq is below `kept_from` and
    ///   past the cut-off, so another entry there would never be served, and beside the kept one it would take that one
    ///   off its linked path once the next seq is pruned. A branch under the kept entry's own predecessor is a real
    ///   fork, not dropped here: the fork rule raises it once past the cut-off and drops it (`found_fork`,
    ///   `past_forks`), so every member that receives it raises it, whenever it arrives (@engine-architect's Low).
    fn drop_at_remembered_place(&mut self, key: &ChainKey, e: &SignedEntry) -> bool {
        let (id, seq) = (e.id(), e.entry.seq);
        if self.past_forks.get(key).is_some_and(|q| q.contains(&seq))
            && self.log.get(key, &id).is_none()
            && self.head_at(key, seq) != Some(id)
        {
            self.past_fork_copies += 1;
            return true;
        }
        let Some(kept) = self.kept_places.get(key).and_then(|q| q.get(&seq)).copied() else { return false };
        let real_fork = self
            .log
            .get(key, &kept)
            .is_some_and(|k| k.entry.prev == e.entry.prev && self.fork_prev_known(key, e.entry.prev, seq));
        if kept != id && !real_fork {
            self.kept_place_copies += 1;
            return true;
        }
        false
    }

    /// The entry chain `key` is linked through at `seq`, if that is its head. After a re-base that is the base's head, which
    /// may not be held yet: whatever else was signed at its seq, it is still to be taken in.
    fn head_at(&self, key: &ChainKey, seq: u64) -> Option<EntryRef> {
        self.pred_head.get(key).filter(|(high, _)| *high == seq).map(|(_, id)| *id)
    }

    /// Whether chain `key`'s `seq` is a remembered place ([`Node::drop_at_remembered_place`]): nothing there is asked for.
    fn remembered_place(&self, key: &ChainKey, seq: u64) -> bool {
        let missing = self.head_at(key, seq).is_some_and(|id| self.log.get(key, &id).is_none());
        (self.past_forks.get(key).is_some_and(|q| q.contains(&seq)) && !missing)
            || self.kept_places.get(key).is_some_and(|q| q.contains_key(&seq))
    }

    /// [`Node::hold`], with `paid`: the sender's check budget was already taken for it (an entry from its unchecked
    /// queue).
    fn hold_with(&mut self, e: SignedEntry, from: PeerId, at: HostTime, paid: bool) -> Result<bool, Fault> {
        let id = e.id();
        let author = e.entry.author;
        if self.former.contains(&author) || !self.kept.contains(&author) {
            // Asked for before its author left (a cut of the old epoch named it): never fetched again.
            self.wanted.remove(&id);
        }
        if self.former.contains(&author) {
            // A leaver's entry after its epoch ended: void anyway, and honest stragglers aren't faults.
            return Ok(false);
        }
        if !self.kept.contains(&author) {
            // (M2 F6, the keep rule) A key no held Admit names: dropped quietly, no fault on the peer that relayed it
            // (it may hold an Admit this member doesn't yet). The `Refused` event stays, for admins.
            self.events.push(AgreeEvent::Refused { entry: id, author, kind: FaultKind::NotMember });
            return Ok(false);
        }
        let key = ChainKey::of(&e);
        // (S1 finding 3) An exact copy of an entry the log holds: the same id, which commits to every field of the
        // entry, and the same signature bytes. Nothing in it is new, and those bytes were verified when first taken,
        // so it is a duplicate with no verify. After a one-way outage ~93 % of what a slow machine took in were such
        // copies, and verifying each filled its ingest budget. A copy with other signature bytes is no exact copy: it
        // is verified below, and refused as its sender's fault if bad.
        if self.log.get(&key, &id).is_some_and(|held| held.sig == e.sig) {
            return Ok(false);
        }
        // (The trim; @neon-reviewer's Medium 6) At or below the chain's floor: a copy or a fork of what was pruned,
        // which the log refuses anyway ([`Inserted::BelowFloor`]). Dropped and counted before any signature check, so a
        // replay costs no verify. Two copies there in one message are judged as an equivocation, under the sender's
        // verify budget (`equivocation_below_floor`).
        if self.below_floor(&key, e.entry.seq) {
            self.below_floor += 1;
            self.wanted.remove(&id);
            return Ok(false);
        }
        // (@neon-reviewer's High and Medium on the trim) A branch at a remembered place: dropped before any check.
        if self.drop_at_remembered_place(&key, &e) {
            self.wanted.remove(&id);
            return Ok(false);
        }
        let solicited = self.wanted.contains_key(&id);
        // Behind the sender's waiting unverified entries, first in first out (@fable-reviewer's F4), or past its check
        // budget: it waits unverified in the sender's queue, checked as that budget refills (v0.1.3 P2-2; never dropped
        // unchecked any more).
        // An absence's backlog has a queue and a budget of its own, and what is new goes ahead of it (M3 A8, 1d).
        let missed = self.missed(&e);
        let backlog = queue_of(self.unchecked_chains.get(&(from, key)), missed);
        let behind = self.unchecked.get(&(from, backlog)).is_some_and(|q| !q.0.is_empty());
        if author != self.me
            && !solicited
            && !paid
            && !self.known(&key, &id, e.entry.seq)
            && (behind || !self.may_verify(from, author, missed, at))
        {
            self.wait_unchecked(e, from, backlog, at);
            return Ok(false);
        }
        let unchecked = AcceptAll;
        let skip_sig = self.mutated(Mutation::NoSignatureCheck);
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
        // (Stamp-ahead item, @design-reviewer's L1) The stamp the silence clock reads: at most this member's reach.
        let st = e.entry.stamp.min(self.stamp_cap());
        let seen = self.seen_high.entry(key).or_default();
        if e.entry.seq > *seen {
            // New content signed by the author: its silence clock moves to the entry's stamp ("Silent members").
            let h = self.heard_new.entry(author).or_insert(st);
            *h = (*h).max(st);
            // At most the present (the start frame before the first tick, @neon-reviewer's Medium 3).
            let stamp = e.entry.stamp.min(self.present.unwrap_or(self.started_at));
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
            && !self.known(&key, &id, e.entry.seq)
            && (queued || !self.within_budget(author, solicited, e.entry.stamp, at))
        {
            // Over the budget: delay it, never lose it (coordinator). It waits, checked, in the author's
            // queue, and is admitted (and relayed) in chain order as the budget refills; only an overflow is refused.
            return self.defer(e, from, at);
        }
        self.insert_checked(e, from, at, true)
    }

    /// Queue an entry past `from`'s check budget, unverified, in `from`'s own queue for what is new or its backlog's
    /// (condition 1). Past that queue's bound ([`UNCHECKED_BYTES`]) the newest end is shed: the arrival itself, so what
    /// waits stays a run per chain.
    fn wait_unchecked(&mut self, e: SignedEntry, from: PeerId, backlog: bool, at: HostTime) {
        let size = entry_bytes(&e);
        let q = self.unchecked.entry((from, backlog)).or_default();
        if q.1 + size > UNCHECKED_BYTES {
            self.unchecked_shed += 1;
            // Its author's word alone counts for a place nothing has shown yet.
            if from == e.entry.author {
                self.note_lost(ChainKey::of(&e), e.entry.seq);
            }
            return;
        }
        self.unchecked_chains.entry((from, ChainKey::of(&e))).or_default()[usize::from(backlog)] += 1;
        q.1 += size;
        q.0.push_back((e, at));
    }

    /// Check waiting unverified entries, the new ones' queues or the `backlog`s', each sender's in arrival order while its
    /// check budget allows, the senders in turn (M3 A8, 1d; @world-chunks).
    ///
    /// (Row 5's tick budget) Under the tick's ingest budget, shared with received entries: after an entries message,
    /// none past it, and a backlog none past half of it ([`Node::backlog_over`]); at the tick (`at_least_one`), at least one
    /// entry, so a queue always drains [V: one call took 30 ms of a joiner's 43 ms tick in row 5's 180 s case before the
    /// budget].
    fn check_unchecked(&mut self, at: HostTime, backlog: bool, at_least_one: bool) {
        let work = self.work_begin();
        let mut took = !at_least_one;
        let mut senders: Vec<PeerId> = self
            .unchecked
            .iter()
            .filter(|((_, b), q)| *b == backlog && !q.0.is_empty())
            .map(|((s, _), _)| *s)
            .collect();
        let turn = self.unchecked_turn[usize::from(backlog)];
        let start = turn.map_or(0, |last| senders.partition_point(|s| *s <= last));
        let first = if start < senders.len() { start } else { 0 };
        senders.rotate_left(first);
        // The turn moves on only from a sender served first: a call the budget leaves nothing for (each entries message
        // makes one) would else pass over the same sender every tick (@world-chunks).
        let mut turned = false;
        'senders: for from in senders {
            let queue = (from, backlog);
            while let Some((author, stamp)) =
                self.unchecked.get(&queue).and_then(|q| q.0.front()).map(|(e, _)| (e.entry.author, e.entry.stamp))
            {
                let missed = self.outage_mark.get(&author).is_some_and(|m| stamp < *m);
                if took && (self.work_over() || !at_least_one && backlog && self.backlog_over()) {
                    break 'senders;
                }
                if !self.may_verify(from, author, missed, at) {
                    break;
                }
                took = true;
                if !std::mem::replace(&mut turned, true) {
                    self.unchecked_turn[usize::from(backlog)] = Some(from);
                }
                let Some((e, arrived)) = self.unchecked.get_mut(&queue).and_then(|q| {
                    let x = q.0.pop_front();
                    if let Some((e, _)) = &x {
                        q.1 = q.1.saturating_sub(entry_bytes(e));
                    }
                    x
                }) else {
                    break;
                };
                let chain = (from, ChainKey::of(&e));
                if let Some(n) = self.unchecked_chains.get_mut(&chain) {
                    n[usize::from(backlog)] = n[usize::from(backlog)].saturating_sub(1);
                    if *n == [0, 0] {
                        self.unchecked_chains.remove(&chain);
                    }
                }
                let relay = e.clone();
                if let Ok(true) = self.hold_with(e, from, arrived, true)
                    && from == author
                {
                    self.relay_entry(relay, from);
                }
            }
        }
        self.unchecked.retain(|_, q| !q.0.is_empty());
        self.work_end(work);
    }

    /// (Row 5's tick budget) Opens a budgeted section, unless one is open already (this one is then nested in it and
    /// timed by it): the token [`Node::work_end`] closes it with.
    fn work_begin(&mut self) -> Option<std::time::Instant> {
        if self.work_open.is_some() {
            return None;
        }
        let now = std::time::Instant::now();
        self.work_open = Some(now);
        Some(now)
    }

    /// Closes the section `work_begin` opened (nothing for a nested one), adding its time to the tick's.
    fn work_end(&mut self, token: Option<std::time::Instant>) {
        if token.is_some() {
            self.work_spent_ns = self.work_so_far();
            self.work_open = None;
        }
    }

    /// What of the tick's budget is spent, the open section's time so far included.
    fn work_so_far(&self) -> i64 {
        #[cfg(test)]
        if self.an_entry_costs.is_some() {
            return self.work_spent_ns;
        }
        self.work_spent_ns.saturating_add(self.work_open.map_or(0, |t| nanos_since(t) as i64))
    }

    /// Whether the tick's budget is spent.
    fn work_over(&self) -> bool {
        self.work_so_far() > self.work_budget_ns
    }

    /// Whether an absence's backlog has had its share of the budget between ticks: half. What it leaves, the next tick has
    /// for the new entries that came meanwhile: they go first there, but a budget already spent takes only one of them.
    fn backlog_over(&self) -> bool {
        self.work_so_far() > self.work_budget_ns / 2
    }

    /// Whether `e` is part of an absence's backlog: stamped below its author's outage mark.
    fn missed(&self, e: &SignedEntry) -> bool {
        self.outage_mark.get(&e.entry.author).is_some_and(|m| e.entry.stamp < *m)
    }

    /// An absence of `author`'s, `ns` long, buys that much of its work at the backlog's rate from each sender, once.
    fn grant_fast_checks(&mut self, author: MemberKey, ns: i64) {
        let n = (ns.max(0) as f64 / 1e9 * self.cfg.rate_budget(self.rate_hz).per_s).ceil() as u64;
        let g = self.fast_checks.entry(author).or_insert(0);
        *g = g.saturating_add(n);
    }

    /// Whether `peer`'s unverified queues have room for an answer: each below half its bound (a range ask goes to a target only
    /// then, so the answer isn't shed again; @fable-reviewer's condition on item 3).
    fn unchecked_room(&self, peer: &PeerId) -> bool {
        [false, true].iter().all(|b| self.unchecked.get(&(*peer, *b)).is_none_or(|q| q.1 * 2 < UNCHECKED_BYTES))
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
            self.note_lost(key, e.entry.seq);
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
        let from = self.held_high.get(&author).copied().or_else(|| Some(self.opened_at(&author)));
        // (Stamp-ahead item, @design-reviewer's M1, @engine-architect) The stamp counts at most to this member's reach:
        // a far stamp buys no queue room. Within reach nothing changes (an honest lead is below it); past it, a raw
        // `held_high` above reach makes the span 0, so the author gets its burst. Saturating either way.
        // Before the first tick, from the start frame (@neon-reviewer's Medium 3).
        let to = self.present.unwrap_or(self.started_at).max(stamp.min(self.reach()));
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
        self.note_lost(key, seq);
        let Some(q) = self.deferred.get_mut(&key.author) else { return };
        let lo = (key.chain, seq, EntryRef(Hash([0; 32])));
        let above: Vec<_> = q.entries.range(lo..).take_while(|(k, _)| k.0 == key.chain).map(|(k, _)| *k).collect();
        for k in &above {
            let Some((w, _, _)) = q.entries.remove(k) else { continue };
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
        for k in above {
            self.note_lost(key, k.1);
        }
    }

    /// Admit waiting entries, each author's in chain order, while its budget allows; relay each one admitted that its
    /// author sent.
    ///
    /// (M3 A8, 1d; @diverge-eng) A chain that starts after the author's last absence goes before its backlog's chains: more
    /// of the backlog can wait here than the outage allowance takes (several absences with little delivered between them;
    /// the allowance is the longest one's), and the chains' own order, by id, says nothing of which is newer. Order holds
    /// within a chain, and no more is admitted for it.
    ///
    /// (Row 5's tick budget) Under the tick's ingest budget as [`Node::check_unchecked`] is: what is left waits, in order,
    /// for the next tick.
    fn admit_deferred(&mut self, at: HostTime, at_least_one: bool) {
        let work = self.work_begin();
        let mut took = !at_least_one;
        let authors: Vec<MemberKey> =
            self.deferred.iter().filter(|(_, q)| !q.entries.is_empty()).map(|(a, _)| *a).collect();
        'authors: for a in authors {
            loop {
                if took && self.work_over() {
                    break 'authors;
                }
                took = true;
                let Some(q) = self.deferred.get(&a) else { break };
                let new = self.outage_mark.get(&a).and_then(|m| q.first_new(*m));
                let first = q.entries.keys().next().copied();
                // The first is tried too when the new one finds no token: a backlog's may have allowance left.
                let mut next = None;
                for k in [new, first.filter(|k| Some(*k) != new)].into_iter().flatten() {
                    let Some(v) = self.deferred.get(&a).and_then(|q| q.entries.get(&k)).cloned() else { continue };
                    let held = self.by_ref.contains_key(&k.2);
                    if held || self.within_budget(a, false, v.0.stamp(), at) {
                        next = Some((k, v, held));
                        break;
                    }
                }
                let Some((k, (w, from, arrived), held)) = next else { break };
                if let Some(q) = self.deferred.get_mut(&a) {
                    q.entries.remove(&k);
                    if let Waiting::Mem(e) = &w {
                        q.bytes = q.bytes.saturating_sub(entry_bytes(e));
                    }
                }
                // An entry waiting in memory was checked before it waited; one read back from disk is checked again.
                let verified = matches!(w, Waiting::Mem(_));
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
                // A place remembered since it began to wait: dropped as at intake.
                if self.drop_at_remembered_place(&ChainKey::of(&e), &e) {
                    self.wanted.remove(&e.id());
                    continue;
                }
                // Inserted as of its arrival, not now: this member's own deferral is no lateness of the author's
                // (coordinator; a slow member pays its own excess).
                if let Ok(true) = self.insert_checked(e.clone(), from, arrived, verified)
                    && from == a
                {
                    self.relay_entry(e, from);
                }
            }
        }
        self.deferred.retain(|_, q| !q.entries.is_empty());
        self.work_end(work);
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
    /// anchor doesn't. A pair whose seq gap exceeds the budget for its stamp gap (a stamp gap below 0 counts as 0) is
    /// implausible: counted, and admins see its author named for `halving_keep_s` ([`Agreement::implausible_now`]).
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

    /// How many entries of a chain are in memory.
    #[cfg(test)]
    pub(crate) fn log_entries_for_test(&self, chain: &ChainKey) -> usize {
        self.by_seq.get(chain).map_or(0, BTreeMap::len)
    }

    /// An entry the log holds.
    #[cfg(test)]
    pub(crate) fn entry_for_test(&self, chain: &ChainKey, id: &EntryRef) -> Option<SignedEntry> {
        self.log.get(chain, id).cloned()
    }

    /// Whether it asks for a gap in this chain now.
    #[cfg(test)]
    pub(crate) fn asks_for_gap(&self, chain: &ChainKey) -> bool {
        self.range_asked.contains_key(chain)
    }

    /// (Tests) Whether the fold holds the `Admit` stamped `at` that lets this game in.
    #[cfg(test)]
    pub(crate) fn lets_in_for_test(&self, at: Frame) -> bool {
        self.fold.let_in_at(&self.me, at).is_some()
    }

    /// The stamp of the `Admit` or `Return` that last opened `k`'s membership.
    #[cfg(test)]
    pub(crate) fn opening_admit_for_test(&self, k: &MemberKey) -> Option<Frame> {
        self.fold.opening(k).map(|o| o.at.0)
    }

    /// Implausible pairs found in `author`'s chains (see `implausible`).
    pub fn implausible(&self, author: &MemberKey) -> u64 {
        self.implausible.get(author).copied().unwrap_or(0)
    }

    /// The chain's head in this node's base (genesis, or its last re-base's heads): 0 if the base names none.
    fn base_seq(&self, key: &ChainKey) -> u64 {
        let i = self.final_heads.heads.binary_search_by(|h| h.chain.cmp(&key.chain)).ok();
        i.map(|i| self.final_heads.heads[i]).filter(|h| h.author == key.author).map_or(0, |h| h.seq)
    }

    /// (The hostile-hole item) The chain's highest stamp through `id` at `seq` when that is the predicted path's entry
    /// there ([`Node::path_high`]), else `None` (the past reads then try the floor, then walk the log).
    fn path_high_at(&self, key: &ChainKey, seq: u64, id: &pe_seams::EntryRef) -> Option<Frame> {
        self.path_high.get(key)?.get(&seq).filter(|(x, _)| x == id).map(|(_, h)| *h)
    }

    /// Cuts `path_high` back to `seq`: a refork moved the path above it.
    fn cut_path_high(&mut self, key: &ChainKey, seq: u64) {
        if let Some(m) = self.path_high.get_mut(key) {
            m.split_off(&(seq + 1));
        }
        self.gaps.cut(key, seq);
    }

    /// The past reads' filter: the member filter's served entries (M2 F4b) on the predicted path ([`Node::on_path`]:
    /// a fork's losing copy is never listed, part 2). A back-stamped entry is left out by the walk itself
    /// ([`back_stamped`]), judged on the stamps, so no record the trim drops is needed.
    fn past_keep(&self, e: &SignedEntry) -> bool {
        self.is_served(e) && !self.holding.has(&ChainKey::of(e), e.entry.seq) && self.on_path(e)
    }

    /// Whether the member filter serves `e`: its author is a member at its place (M2 F4b).
    fn is_served(&self, e: &SignedEntry) -> bool {
        self.is_member_for(&self.fold, e)
    }

    /// Whether `e`'s author is a member at its place, by `fold`.
    fn is_member_for(&self, fold: &pe_seams::Membership, e: &SignedEntry) -> bool {
        let place = (!(self.cfg.first_phase)(e)).then(|| pe_seams::gov_place(e));
        fold.is_member_at_place(&e.entry.author, e.entry.stamp, place.as_ref())
    }

    /// Those of [`Agreement::hear_of_members`] that a world with `heads` has.
    fn heard_of_in<'a>(&'a self, heads: &'a [pe_seams::ChainHead]) -> impl Iterator<Item = &'a SignedEntry> {
        self.heard_of.iter().filter(|e| {
            let named = heads.iter().find(|h| h.chain == e.entry.chain && h.author == e.entry.author);
            named.is_some_and(|h| h.seq >= e.entry.seq)
        })
    }

    /// Who was a member when, as far as [`Self::heard_of_in`] and this member's own fold together say; and who is one after such an action
    /// by the own fold alone, with the last action that ends it. `None` if none does.
    fn out_in(&self, heads: &[pe_seams::ChainHead]) -> Option<(pe_seams::Membership, BTreeMap<MemberKey, Frame>)> {
        let mut stamps: Vec<Frame> = self.heard_of_in(heads).map(|e| e.entry.stamp).collect();
        if stamps.is_empty() {
            return None;
        }
        stamps.sort_unstable();
        let (own, mut out) = (&self.fold, BTreeMap::new());
        let fold = own.with(self.heard_of_in(heads));
        for f in stamps {
            let here = own.gov_at(f.next()).members().keys();
            out.extend(here.filter(|k| !fold.is_member_at(k, f.next())).map(|k| (*k, f)));
        }
        Some((fold, out)).filter(|(_, out)| !out.is_empty())
    }

    /// Whom an action takes out that the world of `base` has, and this member only knows from others' word: who isn't in the base's
    /// table for that. Nothing they did after that ever has an effect here, and nobody is asked for it.
    fn kicked_in(&self, base: &JoinBase) -> BTreeSet<MemberKey> {
        let out = self.out_in(&base.heads).map(|(_, out)| out).unwrap_or_default();
        out.into_keys().filter(|k| *k != self.me && !base.table.contains(k)).collect()
    }

    /// The chains of which a world at `frame` with `heads` lacks something that is linked here and counted
    /// ([`EntrySource::entries_past`]), each with the lowest stamp that can have.
    fn past_chains(&self, heads: &[pe_seams::ChainHead], frame: Frame) -> BTreeMap<ChainId, Frame> {
        let mut out: BTreeMap<ChainId, Frame> = BTreeMap::new();
        for (chain, _, at) in self.entries_past(heads, frame).unwrap_or_default() {
            out.entry(chain).and_modify(|low| *low = at.min(*low)).or_insert(at);
        }
        out
    }

    /// Who is a member changed from frame `f` on, below what memory holds: what had left memory from there on was judged by the
    /// membership before. Until it's judged again all of it counts: better no world is given for a moment than one that lacks
    /// something.
    fn unsure_of_served(&mut self, f: Frame) {
        let past = |k: &ChainKey| self.log.pruned_high(k).is_some_and(|high| high >= f);
        let unsure: Vec<ChainKey> = self.log.keys().into_iter().filter(past).collect();
        for key in unsure {
            self.log.set_served_floor(&key, self.log.floor(&key));
            self.served_unsure.insert(key, None);
        }
    }

    /// Brings [`ChainLog::served_floor`] in line with the membership as it is now, for the chains it changed for. A kick by
    /// somebody who was away for longer than memory goes back comes when what its target did after it has left memory, as if it
    /// counted: nobody could be given a world any more.
    fn judge_served(&mut self) {
        if self.awaiting {
            return;
        }
        let mut reads = self.served_reads;
        while let Some((key, at)) = self.served_unsure.pop_first() {
            match self.served_end(&key, at, &mut reads) {
                Served::Through(seq) => self.log.set_served_floor(&key, seq),
                // All of it goes on counting.
                Served::Unknown => {}
                Served::GoOnAt(f) => {
                    self.served_unsure.insert(key, Some(f));
                    return;
                }
            }
        }
    }

    /// The last action of chain `key` out of memory that worlds have stepped, read back from the log on disk from `at` down
    /// (`None`: from the highest). Frames in which the author was no member, or in which it can have done nothing, aren't read.
    /// Below the base it is the base's head.
    fn served_end(&self, key: &ChainKey, at: Option<Frame>, reads: &mut u32) -> Served {
        let base = self.base_seq(key);
        let Some(mut f) = at.or(self.log.pruned_high(key)) else { return Served::Unknown };
        while f >= self.fold.base() {
            let action = self.fold.last_action_by(f);
            if action != Some(f) && !self.fold.is_member_at(&key.author, f) {
                match action {
                    Some(before) => f = before,
                    None => break,
                }
            }
            let Some(last) = self.log.last_pruned_by(key, f) else {
                // Nothing that low is noted: nothing was done there, if the notes go back that far.
                match self.log.first_pruned(key) {
                    Some((first, _)) if first <= base.saturating_add(1) => break,
                    _ => return Served::Unknown,
                }
            };
            f = last;
            if *reads == 0 {
                return Served::GoOnAt(f);
            }
            *reads -= 1;
            let Some(es) = self.spilled_final(f) else { return Served::Unknown };
            let void = self.void_seqs.get(&key.chain);
            let of = es.iter().filter(|e| ChainKey::of(e) == *key && self.is_served(e)).map(|e| e.entry.seq);
            if let Some(seq) = of.filter(|seq| void.is_none_or(|v| !v.contains(seq))).max() {
                return Served::Through(seq);
            }
            match f.0.checked_sub(1) {
                Some(below) => f = Frame(below),
                None => break,
            }
        }
        Served::Through(base)
    }

    /// Whether the log on disk shows that no entry of chain `key` from `seq` on is stamped below `below`: read back from
    /// there, the first frame with an entry of the chain holds only earlier ones, and stamps never go down along a chain. One that
    /// the member filter holds is passed over. Not
    /// known (false) where the log doesn't answer, or once `reads` frames are spent. So it begins at the last frame of which anything
    /// of the chain has left memory: from the present down, somebody who left a while ago would take more reads than there are, and
    /// the world would count as one that lacks something.
    fn none_on_disk(&self, key: &ChainKey, seq: u64, below: Frame, reads: &mut u32) -> bool {
        let low = self.log.low_stamp(key, seq).unwrap_or(Frame(0));
        let below = self.log.pruned_high(key).map_or(below, |high| below.min(high.next()));
        for f in (low.0..below.0).rev() {
            if *reads == 0 {
                return false;
            }
            *reads -= 1;
            let Some(es) = self.spilled_final(Frame(f)) else { return false };
            let of = es.iter().filter(|e| ChainKey::of(e) == *key && self.is_served(e));
            if let Some(last) = of.map(|e| e.entry.seq).max() {
                return last < seq;
            }
        }
        true
    }

    /// (Tests) The log on disk is gone, or gives this many frames a tick to judge what counts.
    #[cfg(test)]
    pub(crate) fn judge_with(&mut self, log: bool, reads: u32) {
        self.spill = self.spill.take().filter(|_| log);
        self.served_reads = reads;
    }

    /// (Tests) The highest seq of chain `key` that has left memory.
    #[cfg(test)]
    pub(crate) fn log_floor_for_test(&self, key: &ChainKey) -> u64 {
        self.log.floor(key)
    }

    /// (Tests) How many entries [`EntrySource::entries_past_from`] reads for `reads` and `below`: the walk's cost.
    #[cfg(test)]
    pub(crate) fn past_from_read_count(&self, reads: &[pe_seams::ChainRead], below: Frame) -> usize {
        let (tip, path) = (|k: &ChainKey| self.linked_seq(k), |k: &ChainKey, s, id: &_| self.path_high_at(k, s, id));
        past_from_counted(&self.log, reads, below, tip, path, |e| self.past_keep(e)).1
    }

    /// (Part 2) Whether `e` is its chain's entry on the predicted path: its `path_high` slot, in one lookup; with no
    /// slot at its seq (below the base, or a slot the trim dropped), [`Node::on_linked_path`]'s walk.
    fn on_path(&self, e: &SignedEntry) -> bool {
        let key = ChainKey::of(e);
        match self.path_high.get(&key).and_then(|m| m.get(&e.entry.seq)) {
            // Kept, and passed over all the same: no re-run may step it, as the live line didn't.
            Some((id, _)) => *id == e.id() && self.gaps.at(&key, e.entry.seq).is_none(),
            None => self.on_linked_path(e),
        }
    }

    /// (Part 2; S2 v1.34's [`EntrySource::path_id`]) What the predicted path holds at `seq` of chain `key`: its
    /// `path_high` slot first (checked against `on_linked_path` in debug builds); else at or below the floor, pruned;
    /// past the tip, beyond; else a walk back from the predicted head.
    pub(crate) fn path_at(&self, key: &ChainKey, seq: u64) -> pe_seams::PathAt {
        use pe_seams::PathAt;
        if seq == 0 {
            return PathAt::Start;
        }
        if let Some((id, _)) = self.path_high.get(key).and_then(|m| m.get(&seq)) {
            if self.gaps.at(key, seq).is_some() && self.log.get(key, id).is_some() {
                return PathAt::Unknown;
            }
            // The base's head is on the path by the base's word: the chain of someone who had left by then isn't predicted
            // from there ([`Node::repredict`]), though a joiner whose welcome still named them can hold that entry.
            let named =
                |h: &pe_seams::ChainHead| (h.chain, h.author, h.seq, h.entry) == (key.chain, key.author, seq, *id);
            debug_assert!(
                self.final_heads.heads.iter().any(named)
                    || self.log.get(key, id).is_none_or(|e| self.on_linked_path(e)),
                "path_high's slot at seq {seq} is off the predicted path"
            );
            return PathAt::Entry(*id);
        }
        if self.gaps.at(key, seq).is_some() {
            return PathAt::Unknown;
        }
        if seq <= self.log.floor(key) {
            return PathAt::Pruned;
        }
        if self.linked_seq(key) < seq {
            return PathAt::Beyond;
        }
        let Some(&(mut at, mut id)) = self.pred_head.get(key) else { return PathAt::Unknown };
        loop {
            if at == seq {
                return PathAt::Entry(id);
            }
            // `seq` was not passed over, so this doesn't go by it.
            if let Some(s) = self.gaps.ending(key, at, &id) {
                (at, id) = (s.from - 1, s.prev);
                continue;
            }
            let Some(e) = self.log.get(key, &id) else { return PathAt::Unknown };
            let Some(p) = e.entry.prev else { return PathAt::Unknown };
            (at, id) = (at - 1, p);
        }
    }

    /// (Part 2, tests) The invariant `path_high` rests on: every entry the log holds above its chain's floor and base
    /// head has a slot with its id, and wasn't passed over, exactly when `on_linked_path` says it is on the path. The first entry that breaks it.
    #[cfg(test)]
    pub(crate) fn check_path_slots(&self) -> Result<(), String> {
        for key in self.log.keys() {
            let base = self.base_seq(&key).max(self.log.floor(&key));
            for (seq, es) in self.log.after_by_seq(&key, base) {
                for e in es {
                    let slot = self.path_high.get(&key).and_then(|m| m.get(&seq)).is_some_and(|(id, _)| *id == e.id())
                        && self.gaps.at(&key, seq).is_none();
                    let on = self.on_linked_path(e);
                    if slot != on {
                        return Err(format!("chain {key:?} seq {seq}: slot {slot}, on the path {on}"));
                    }
                }
            }
        }
        Ok(())
    }

    /// The entry chain `key` links through ([`Node::linked_seq`]).
    fn linked_head(&self, key: &ChainKey) -> Option<EntryRef> {
        if let Some((_, id)) = self.pred_head.get(key) {
            return Some(*id);
        }
        self.final_heads.heads.iter().find(|h| h.chain == key.chain && h.author == key.author).map(|h| h.entry)
    }

    /// The seq this member's chain `key` links through, from the final cut's head on: the tip of the prefix
    /// [`EntrySource::entries_at`] serves along (the predicted path), so also where the past reads stop.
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
    ///
    /// Where members send each other only what concerns them, nobody passes on what they were sent themselves: whoever asked got all of it, and stepped back for each, though its author is
    /// far away from them (`h45-2`: 98 % of W's steps back). The author sends what is for them this way too ([`Node::sends_around`]), and that is passed on ([`Node::take_numbered`]).
    fn relay_entry(&mut self, e: SignedEntry, from: MemberKey) {
        if self.by_parts() {
            return;
        }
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

    /// Whether `m` sends this member something about every step, as whoever is near does: then a short silence is a loss. Of somebody far away only a short word comes now and then.
    fn sends_often(&self, m: &MemberKey) -> bool {
        !self.by_parts() || self.numbers.sends_often(m, self.now.0)
    }

    /// [`Node::link_silent`] by how often `m` sends.
    fn is_unheard(&self, m: &MemberKey) -> bool {
        if self.sends_often(m) { self.link_silent(m) } else { self.silent_ns(m) > RELAY_FAR_NS }
    }

    /// Whether what goes to `m` goes to the others as well, who may pass it on: `m` asked for this member's messages by somebody else, so theirs don't get there directly, or nothing
    /// has come from `m`, for as short as has `m` ask.
    fn sends_around(&self, m: &MemberKey) -> bool {
        let is_quiet = self.by_parts() && self.sends_often(m) && self.silent_ns(m) > RELAY_QUIET_NS;
        is_quiet || self.link_silent(m) || self.numbers.is_asked_around(m, self.now.0)
    }

    /// (A'): whether `author`'s link to this member is silent or lossy, so a hole in its chain is a loss.
    fn degraded(&self, author: &MemberKey) -> bool {
        self.link_silent(author) || self.lossy_until.get(author).is_some_and(|t| *t > self.now.0)
    }

    /// Whether what follows on the part of `key` linked so far was done before this member was let in: its author numbers
    /// only what it stamps from then on.
    fn is_from_before_start(&self, key: &ChainKey) -> bool {
        key.author != self.me && self.is_newcomer() && self.goes_over(key) && !self.asks_by_number(key)
    }

    /// Whether this member's world began with a start somebody gave it, and stands on that start still.
    fn is_newcomer(&self) -> bool {
        self.by_parts() && self.base.is_some() && self.base == self.first_base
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
                // This member's own chains by the receipts, which keep every chain ([`Node::note_vote_head`] skips them).
                let holds = if author == self.me {
                    let key = ChainKey { author, chain };
                    self.receipts.get(m).and_then(|r| r.get(&key)).is_some_and(|s| *s >= seq)
                } else {
                    self.vote_heads.get(&(*m, author)).is_some_and(|(c, s)| *c == chain && *s >= seq)
                };
                (!holds, self.link_rank(m), *m)
            })
            .collect();
        v.sort();
        v.into_iter().map(|x| x.2).collect()
    }

    /// Who a range ask for `key` from `next` goes to on try `tries` ((A')): the author alone while its link is
    /// healthy and something beyond the gap came; else (and on a retry) the author and `ASK_PEERS` holders, the next
    /// ones on each retry.
    ///
    /// (M3 A8, own-chain) A gap in this member's own chain is asked of the holders alone, from the first try.
    fn ask_targets(&self, key: ChainKey, next: u64, tries: u32, vote_only: bool) -> Vec<MemberKey> {
        let own = key.author == self.me;
        // A hole only votes claim asks peers too only while the author is also quiet here: a reachable author's own
        // answer comes from its own-chain serving bucket, while peers serve a requester at one author's rate across
        // every chain it asks them for (@design-reviewer), which after a blackout of everyone drained backlogs too
        // slowly for the leader's cap wait.
        let quiet = self.silent_ns(&key.author) > RELAY_QUIET_NS;
        let mut to = if own { Vec::new() } else { vec![key.author] };
        if own || tries > 0 || (vote_only && quiet) || self.degraded(&key.author) {
            let peers = self.holders_by_link(key.author, key.chain, next);
            if !peers.is_empty() {
                let k = peers.len();
                let start = (tries as usize).saturating_mul(ASK_PEERS) % k;
                to.extend((0..ASK_PEERS.min(k)).map(|i| peers[(start + i) % k]));
            }
        }
        to
    }

    /// Member `holder`'s receipt names `seq` on `key` as held (a vote's heads before F6; `Progress` since): whose
    /// receipts show an author's newest head, for [`Node::holders_by_link`].
    fn note_vote_head(&mut self, holder: MemberKey, key: ChainKey, seq: u64) {
        if holder == self.me || holder == key.author {
            return;
        }
        let e = self.vote_heads.entry((holder, key.author)).or_insert((key.chain, 0));
        if e.0 != key.chain || seq > e.1 {
            *e = (key.chain, seq);
        }
    }

    /// Member `holder`'s receipt names `seq` on `key`: remember the claim, within the bounds (see `vote_high`). As a
    /// vote's heads did before F6.
    fn claim_from_receipt(&mut self, holder: MemberKey, key: ChainKey, seq: u64) {
        let checked = self.seen_high.get(&key).copied().unwrap_or(0);
        // What the start already names tells nothing new, and takes no place from what does: whoever was here more than [`MAX_VOTE_CHAINS`] times has as many chains that ended. With all places taken by those they
        // never heard of the last one, and so not that they had left: they kept the body of that visit, and nobody else had one of theirs.
        if holder == self.me || seq <= checked.max(self.linked_seq(&key)) {
            return;
        }
        match self.vote_ignored.get(&(key, holder)) {
            Some(&(claimed, at)) if checked < claimed && self.now.0.saturating_sub(at) < CLAIM_AGAIN_NS => return,
            Some(_) => {
                self.vote_ignored.remove(&(key, holder));
            }
            None => {}
        }
        match self.vote_high.get_mut(&key) {
            Some(c) => {
                if seq > c.0 {
                    *c = (seq, holder);
                }
            }
            None => {
                let known = self.seen_high.contains_key(&key) || self.by_seq.contains_key(&key);
                // Given-up claims keep their slot, so fabricated chain ids can't cycle through it.
                let claimed: std::collections::BTreeSet<ChainKey> = (self.vote_high.keys())
                    .chain(self.vote_ignored.keys().map(|(k, _)| k))
                    .filter(|k| k.author == key.author)
                    .copied()
                    .collect();
                // One given up for another voter keeps its own.
                if known || claimed.contains(&key) || claimed.len() < MAX_VOTE_CHAINS {
                    self.vote_high.insert(key, (seq, holder));
                }
            }
        }
        // Each member's claim, for corroboration: only on chains `vote_high` tracks, so at most n per such chain.
        if self.vote_high.contains_key(&key) {
            let c = self.vote_claims.entry(key).or_default().entry(holder).or_default();
            *c = (*c).max(seq);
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
        if author == self.me && self.by_parts() {
            self.numbers.asks_around(from, on.then_some(self.now.0));
            return;
        }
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
            && !self.is_unheard(&author)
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
        // The author too, in case only what they send is lost: they can't know.
        let author = self.by_parts().then_some(author);
        for to in [to].into_iter().chain(author) {
            self.out.push(Outgoing { to, lane: Lane::Protocol, bytes: b.clone() });
        }
    }

    fn relay_avoid_ns(&self) -> i64 {
        if self.by_parts() { RELAY_AVOID_PARTS_NS } else { RELAY_AVOID_NS }
    }

    /// Whom this member asked to pass on whose messages, and whom it doesn't ask for now.
    #[cfg(test)]
    pub(crate) fn relays_for_test(&self) -> String {
        let asks: Vec<_> = self.relay_asks.iter().map(|(a, r)| (a.0[0], r.peer.0[0], r.waiting.is_some())).collect();
        format!("{asks:?}, avoided {:?}", self.relay_avoid.keys().map(|(a, p)| (a.0[0], p.0[0])).collect::<Vec<_>>())
    }

    /// (B), each tick: keep this member's relays, as forwarder and as requester.
    fn manage_relays(&mut self) {
        let now = self.now.0;
        self.started.get_or_insert(now);
        let members = self.cfg.members.clone();
        self.relay_avoid.retain(|_, t| *t > now);
        let avoided = now.saturating_add(self.relay_avoid_ns());
        // Forwarder, in either relay mode (a requester may ask one with the old relay on, and it forwards head
        // announcements to its subscribers then too, @neon-reviewer): stop for an author this member no longer hears
        // itself, or one that left, and say so.
        // Where only what concerns somebody is sent, somebody who left is still passed on for as long as they are heard: they end their game for each of the others by itself, and that may come here
        // after they left for this member. Whoever has no link to them would wait for it until they count as silent.
        let is_over = |a: &MemberKey| !members.contains(a) && !self.by_parts();
        let stale: Vec<MemberKey> =
            self.relay_subs.keys().filter(|a| is_over(a) || self.is_unheard(a)).copied().collect();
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
        if self.cfg.relay {
            return;
        }
        // Requester.
        self.relay_asks.retain(|a, r| members.contains(a) && members.contains(&r.peer));
        let lag_ns = (self.cut_lag_frames() as i64).saturating_mul(1_000_000_000) / i64::from(self.rate_hz.max(1));
        let me = self.me;
        for a in members.iter().copied().filter(|a| *a != me) {
            let silent = self.is_unheard(&a);
            let quiet_ns = if self.sends_often(&a) { RELAY_QUIET_NS } else { RELAY_FAR_NS };
            // Only an author that is quiet here, or already relayed, is looked at further: the claims scan is over
            // every voter's heads, so doing it for every author each tick cost O(n³) (measured at n = 32).
            if !self.relay_asks.contains_key(&a) && self.silent_ns(&a) <= quiet_ns {
                continue;
            }
            let ahead = self.claimed_ahead(a);
            let lossy = self.lossy_until.get(&a).is_some_and(|t| *t > now);
            if let Some(mut r) = self.relay_asks.remove(&a) {
                // A forwarder this member no longer hears can't forward, and can't say it won't: leave it for the next
                // best (@neon-reviewer's Low; an idle author's ask has no trailing check to do it). Well above
                // `HEADS_EVERY_NS`, so an idle forwarder's jitter doesn't flap it.
                // Where only what concerns somebody is sent, only if there's another one: whoever has nobody to ask goes on without the author soon.
                let others = members.iter().filter(|p| **p != me && **p != a && **p != r.peer);
                let is_there = |p: &MemberKey| !self.relay_avoid.contains_key(&(a, *p)) && !self.link_silent(p);
                let may_leave = !self.by_parts() || others.copied().any(|p| is_there(&p));
                if may_leave && self.silent_ns(&r.peer) > RELAY_PEER_SILENT_NS {
                    self.relay_avoid.insert((a, r.peer), avoided);
                    self.send_relay_for(r.peer, a, false);
                    continue;
                }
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
                // Where only what concerns this member comes, others have much of the author's that never will: there it is slow if nothing at all comes by it, not even
                // the word four times a second that they are there.
                let slow = match self.by_parts() {
                    true => silent && self.unheard_ns(&a) > RELAY_PEER_SILENT_NS,
                    false => r.waiting.is_some_and(|(.., t)| now.saturating_sub(t) > lag_ns.max(RELAY_TRAIL_MIN_NS)),
                };
                if slow && may_leave && now.saturating_sub(r.began) > RELAY_GRACE_NS {
                    self.relay_avoid.insert((a, r.peer), avoided);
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
            // (Dead-pair item) Or, with nothing of it moving, its link here is silent: an idle author's head
            // announcements then reach this member only forwarded, and without them its horizon holds at the last one.
            // Asked of the best-linked member; one that doesn't hear the author either refuses, and is avoided a while.
            let quiet = silent || self.silent_ns(&a) > quiet_ns;
            if !quiet || (ahead.is_none() && !silent) || self.relay_asks.len() >= members.len().saturating_sub(1) {
                continue;
            }
            let usable = |p: &MemberKey| !self.relay_avoid.contains_key(&(a, *p)) && !self.link_silent(p);
            let peer = match ahead {
                Some((chain, seq)) => self.holders_by_link(a, chain, seq).into_iter().find(usable),
                None => {
                    let mut ps: Vec<MemberKey> = members.iter().copied().filter(|p| *p != me && *p != a).collect();
                    ps.sort_by_key(|p| self.link_rank(p));
                    ps.into_iter().find(usable)
                }
            };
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
        let mut go_over: Vec<ChainKey> = Vec::new();
        let announced = self
            .announced
            .iter()
            .flat_map(|(a, (_, cs, _))| cs.iter().map(|c| ChainKey { author: *a, chain: c.chain }));
        let keys: std::collections::BTreeSet<ChainKey> = self
            .seen_high
            .keys()
            .chain(self.vote_high.keys())
            .copied()
            .chain(
                self.leave_waits.values().flatten().map(|(k, _)| *k).filter(|k| self.cfg.members.contains(&k.author)),
            )
            .chain(announced)
            .collect();
        // Nor for the chain of someone not kept, whose entries are refused.
        let asked = |k: &ChainKey| !self.unasked.contains(&k.chain) && self.kept.contains(&k.author);
        let keys: Vec<ChainKey> = keys.into_iter().filter(asked).collect();
        for key in &keys {
            // (M3 A8, own-chain) Its own chains too: a re-base below what left memory leaves a gap in them, and a key
            // back in a new process holds its old chain only as far as its base names it. In play they have none.
            let checked = self.seen_high.get(key).copied().unwrap_or(0);
            let high = self.range_high(key);
            let mut next = self.linked_seq(key) + 1;
            let for_own_end = self.asks_for_own_end(key);
            if high < next || self.asks_by_number(key) && !for_own_end || self.asks_for_all(key) {
                continue;
            }
            if for_own_end {
                // The leaving is the last one there, however much is missing before it.
                next = next.max((high + 1).saturating_sub(MAX_FETCH as u64));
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
            // (S1 finding 3) An entry waiting in this member's own ingest queue counts as held: asking for it again
            // only adds copies behind it (92 % of a slow machine's range asks after an outage were for such entries).
            let first_queued = self.queued_seqs.get(key).and_then(|m| m.range(next..).next().map(|(s, _)| *s));
            let mut end =
                [first_waiting, first_held, first_queued].into_iter().flatten().min().unwrap_or(high.saturating_add(1));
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
            // Where gaps are passed over, the first of a chain shows whose it is, and of the rest it isn't known yet.
            let most = if next == 1 && self.goes_over(key) { 1 } else { MAX_FETCH as u64 };
            let count = (end - next).min(most).min(room.max(1)) as u32;
            let tries = match self.range_asked.get(key) {
                Some(&(f, at, t)) if f == next => {
                    if now.saturating_sub(at) < self.ask_again_ns(key, t) {
                        continue;
                    }
                    if self.gives_up(key, t + 1) {
                        go_over.push(*key);
                        continue;
                    }
                    // Only a vote claims the gap (no checked entry beyond it), and nobody answered: forget the claim.
                    if t + 1 >= RANGE_GIVE_UP && vote_only {
                        give_up.push(*key);
                        continue;
                    }
                    t + 1
                }
                // What was done before a newcomer came was sent to whom it concerned long ago: it isn't on its way.
                _ if self.is_from_before_start(key) => 0,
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
                let (s, at) = self.vote_ignored.entry((key, voter)).or_default();
                (*s, *at) = ((*s).max(seq), now);
            }
            self.range_asked.remove(&key);
        }
        for key in go_over {
            self.range_asked.remove(&key);
            self.give_up_gaps(key);
        }
        for (key, next) in new_gaps {
            self.gap_since.insert(key, (next, now));
        }
        for (key, next, count, tries, vote_only) in asks {
            // A gap that needed asking for: this author's link to this member drops entries ((A'), scale fix 5.1). Not what a newcomer lacks from before they came, which never was on its way: with that taken for a bad link
            // every player was asked for everybody's, so each piece came three times among four, and what is done now came twice, as somebody was asked to pass it on, too.
            if key.author != self.me && !self.is_from_before_start(&key) {
                self.lossy_until.insert(key.author, now.saturating_add(LOSSY_NS));
            }
            self.gap_since.remove(&key);
            self.range_asked.insert(key, (next, now, tries));
            // The lowest hole, then every other hole above it in the same round (v0.1.3 P2-3): under loss a chain's
            // holes are many and small, and asking only the lowest filled one per round trip, slower than an author
            // makes entries [V: 35-60 entries/s against 250/s after a dark window at 20 % loss].
            let mut ranges = vec![(next, count)];
            // Where gaps are passed over, those further up may be only that.
            if !self.goes_over(&key) {
                let budget = (MAX_FETCH as u64).saturating_sub(u64::from(count));
                ranges.extend(self.holes_above(&key, next + u64::from(count), budget));
            }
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
        let is_done = |k: &&ChainKey| self.range_high(k) <= self.linked_seq(k) || self.asks_by_number(k);
        let done: Vec<ChainKey> = self.range_asked.keys().filter(is_done).copied().collect();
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

    /// How long the ask for `key`'s gap waits for its answer before it is made again, after `tries` repeats.
    fn ask_again_ns(&self, key: &ChainKey, tries: u32) -> i64 {
        // Part of an absence: the author's link was silent, and what is linked of its chain ends well before it was back. With
        // nothing linked of it, it begins no earlier than its author's membership.
        let from = || self.pred_high.get(key).copied().unwrap_or_else(|| self.opened_at(&key.author));
        let least = MISSED_MIN_S * u64::from(self.rate_hz);
        if self.outage_mark.get(&key.author).is_some_and(|mark| from().0.saturating_add(least) < mark.0) {
            return MISSED_RETRY_NS << tries.min(MISSED_DOUBLINGS);
        }
        self.cfg.fetch_retry_ns << tries.min(4)
    }

    /// The holes of `key`'s chain from seq `from` up to its highest known seq (`range_high`): each run of seqs neither
    /// held, nor waiting in the author's queue or this member's ingest queue, as (first seq, count), lowest first, at
    /// most [`MAX_HOLES`] of them and `budget` entries in all.
    fn holes_above(&self, key: &ChainKey, from: u64, budget: u64) -> Vec<(u64, u32)> {
        self.holes_between(key, from, self.range_high(key), budget)
    }

    /// [`Node::holes_above`], up to seq `high`.
    fn holes_between(&self, key: &ChainKey, from: u64, high: u64, budget: u64) -> Vec<(u64, u32)> {
        if from > high || budget == 0 {
            return Vec::new();
        }
        let mut have: std::collections::BTreeSet<u64> =
            self.by_seq.get(key).map(|m| m.range(from..=high).map(|(s, _)| *s).collect()).unwrap_or_default();
        if let Some(q) = self.deferred.get(&key.author) {
            let lo = (key.chain, from, EntryRef(Hash([0; 32])));
            have.extend(q.entries.range(lo..).take_while(|(k, _)| k.0 == key.chain && k.1 <= high).map(|(k, _)| k.1));
        }
        if let Some(m) = self.queued_seqs.get(key) {
            have.extend(m.range(from..=high).map(|(s, _)| *s));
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
        let mut out: Vec<crate::codec::Lateness> = self
            .chain_lateness
            .iter()
            .filter(|(k, w)| k.author != self.me && w.len() >= CHAIN_LATENESS_MIN && !silent(k))
            .map(|(k, w)| {
                let mut v: Vec<(i64, u64)> = w.iter().copied().collect();
                v.sort_unstable();
                let (frames, seq) = v[(v.len() * 95 / 100).min(v.len() - 1)];
                crate::codec::Lateness { author: k.author, chain: k.chain, frames, seq }
            })
            .collect();
        out.sort_unstable_by_key(|l| (l.author, l.chain.0));
        out.truncate(crate::codec::MAX_HEADS);
        self.lateness_out = out;
    }

    /// Per author: how its entries counted toward the lateness samples.
    pub fn lateness_counts(&self) -> HashMap<MemberKey, LatenessCounts> {
        self.lateness_counts.iter().map(|(k, v)| (*k, *v)).collect()
    }

    /// Whether this member will check one more entry `from` sends claiming `author`: twice the author's rate, with a
    /// burst of twice its pending cap plus its burst, so a flush the queue can take is checked whole, and a flood
    /// from one sender overflows the queue (a fault) before it is dropped unchecked. An absence's `backlog` is checked at
    /// [`BACKLOG_FACTOR`] times the rate, apart (M3 A8, 1d): only entries stamped below a mark this member set by its own
    /// measure of the silence, and never past its ingest budget a tick, so a sender that forges some costs it no more
    /// than an honest return does, and each forgery is the sender's fault.
    /// Only as many as the author's absences bought ([`Node::fast_checks`]); past that, on the ordinary budget.
    pub(crate) fn may_verify(&mut self, from: PeerId, author: MemberKey, backlog: bool, at: HostTime) -> bool {
        if self.mutated(Mutation::RateLimitRemoved) {
            return true;
        }
        let bought = self.fast_checks.get(&author).copied().unwrap_or(0);
        let backlog = backlog && self.fast_checked.get(&(from, author)).copied().unwrap_or(0) < bought;
        let b = self.cfg.rate_budget(self.rate_hz);
        // Its own size since v0.1.3 P2-2 (@fable-reviewer), not the old pending cap's: twice CHECK_BURST_S of the rate
        // plus twice the burst, the same as before at the defaults.
        let cap = 2 * ((b.per_s * CHECK_BURST_S) as u64 + b.burst as u64) * 1000;
        let factor = if backlog { BACKLOG_FACTOR } else { 2.0 };
        let rate = (factor * b.per_s * 1000.0).round() as u128;
        let budget = (from, author, backlog);
        let (tokens, last) = self.verify_budget.get(&budget).copied().unwrap_or((cap, at));
        let dt = at.0.saturating_sub(last.0).max(0) as u128;
        let tokens = (tokens as u128 + rate * dt / 1_000_000_000).min(cap as u128) as u64;
        let ok = tokens >= 1000;
        self.verify_budget.insert(budget, (if ok { tokens - 1000 } else { tokens }, at.max(last)));
        if ok && backlog {
            *self.fast_checked.entry((from, author)).or_insert(0) += 1;
        }
        ok
    }

    /// How many entries this member will serve `from` in one range answer, at most `want`, and takes them from its
    /// serving budget (one author's rate and burst per requester, whatever chains it asks for). An answer it can't
    /// give now is simply short; the requester asks again (@design-reviewer's Medium 2). `missed`: the range starts in what
    /// one of the two missed while their link was silent, which goes at [`BACKLOG_FACTOR`] times one author's rate, apart.
    /// Only as many as that silence bought ([`Node::fast_serves`]), then at the ordinary rate.
    pub(crate) fn may_serve(&mut self, from: PeerId, want: usize, missed: bool, at: HostTime) -> usize {
        let bought = self.fast_serves.get(&from).copied().unwrap_or(0);
        let missed = missed && bought > 0;
        let want = if missed { want.min(usize::try_from(bought).unwrap_or(usize::MAX)) } else { want };
        let b = self.cfg.rate_budget(self.rate_hz);
        // A backlog is asked for a whole answer ([`MAX_FETCH`]) a round trip: the ordinary burst is half that,
        // and would hold it well under its rate however fast it refills [V: 2,540 entries a second of 4,080 at an ask
        // each 50 ms].
        let burst = if missed { b.burst.max(4 * MAX_FETCH as u32) } else { b.burst };
        let cap = burst as u64 * 1000;
        // (Row 5's ruling) 2 x the sum of the present members' rate budgets: a re-fetch of every author's history
        // while they go on catches up. Quoted as "2x the rate budget", not production: the budget is about 4x a
        // player's hand rate at the defaults.
        let ordinary = 2.0 * self.cfg.members.len().max(1) as f64;
        let factor = if missed { BACKLOG_FACTOR.max(ordinary) } else { ordinary };
        let rate = (factor * b.per_s * 1000.0).round() as u128;
        let refill = |(tokens, last): (u64, HostTime)| {
            let dt = at.0.saturating_sub(last.0).max(0) as u128;
            ((tokens as u128 + rate * dt / 1_000_000_000).min(cap as u128) as u64, at.max(last))
        };
        let (mine, last) = refill(self.serve_budget.get(&(from, missed)).copied().unwrap_or((cap, at)));
        let (all, all_last) = refill(self.serve_total.get(&missed).copied().unwrap_or((cap, at)));
        let n = ((mine.min(all) / 1000) as usize).min(want);
        self.serve_budget.insert((from, missed), (mine - n as u64 * 1000, last));
        self.serve_total.insert(missed, (all - n as u64 * 1000, all_last));
        if missed {
            self.fast_serves.insert(from, bought - n as u64);
        }
        n
    }

    /// Whether something stamped `s` is from before `to` was let in. For them that is a backlog too, as what somebody missed while they were away is, and each time they are let in they may be served as much of it at
    /// that rate as all can have done since the world began, as they let it in themselves ([`Node::let_in_the_old`]). At the ordinary rate they got half an answer to each question, and slowly caught up with those who
    /// went on meanwhile: 120 to 380 actions a second of a player who does a hundred (`l46-1116a`, `l45-1107d`).
    fn is_from_before_they_came(&mut self, to: PeerId, s: Frame) -> bool {
        let Some(came) = self.fold.opening(&to).map(|o| o.at.0).filter(|came| self.by_parts() && s < *came) else {
            return false;
        };
        if self.served_anew.insert(to, came) != Some(came) {
            let each = self.cfg.rate_budget(self.rate_hz).per_s * came.0 as f64 / f64::from(self.rate_hz.max(1));
            let all = (each * self.cfg.members.len().max(1) as f64).ceil() as u64;
            let g = self.fast_serves.entry(to).or_insert(0);
            *g = g.saturating_add(all);
        }
        true
    }

    /// Insert an entry that passed every check and the budget. `at` is when it arrived from the network, which the
    /// lateness sample and `arrived_at` record, even when it waited in its author's queue since.
    /// Takes in an entry that passed `hold_with`'s checks. `verified`: its signature was verified there (or before it
    /// waited in memory), so the log doesn't verify it again (S1 finding 3: one verify an entry).
    fn insert_checked(&mut self, e: SignedEntry, from: PeerId, at: HostTime, verified: bool) -> Result<bool, Fault> {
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
        let unchecked = AcceptAll;
        let skip_sig = self.mutated(Mutation::NoSignatureCheck);
        // (Regions, step 5) One whose place was passed over is taken in wherever that is.
        let over = self.goes_over(&key);
        let passed_over = self.gaps.at(&key, e_seq).is_some();
        let prev_passed_over = self.gaps.at(&key, e_seq.saturating_sub(1)).is_some();
        let inserted = if verified {
            Ok(if passed_over { self.log.insert_late(e) } else { self.log.insert_checked(e) })
        } else {
            let verifier: &dyn Verifier = if skip_sig { &unchecked } else { self.verifier.as_ref() };
            match self.log.check(&e, verifier) {
                Ok(()) if passed_over => Ok(self.log.insert_late(e)),
                Ok(()) => Ok(self.log.insert_checked(e)),
                Err(r) => Err(r),
            }
        };
        if over && inserted.is_ok() {
            self.gaps.is_back(&key, e_seq);
        }
        match inserted {
            Ok(Inserted::Duplicate) => Ok(false),
            Ok(Inserted::BelowFloor) => {
                // (The trim; agreement.md 5) A copy or a fork below what this member pruned: dropped and counted, no
                // fault. Nothing waits for it, since everything at or below the floor was linked.
                self.below_floor += 1;
                self.wanted.remove(&id);
                Ok(false)
            }
            Ok(Inserted::New) => {
                self.taken_in += u64::from(author != self.me);
                if let Some(e) = self.log.get(&key, &id).cloned() {
                    self.check_promise(author, Some(&e));
                    if author != self.me
                        && pe_seams::lets_in(&e) == Some(self.me)
                        && self.own_admits.get(&author).is_none_or(|o| o.entry.stamp <= e.entry.stamp)
                    {
                        self.own_admits.insert(author, e);
                    }
                }
                // Lateness from unsolicited entries only: a fetched one arrives late by construction.
                // Nor from a claimed backlog (the outage rule): its entries arrive late by construction too. (M2 F6) Not
                // from another member's receipt: receipts come every Progress, so they claim most entries before
                // they arrive here, and the samples would go blind (a stale-stamp attack on some members no longer
                // moved their lag, hostile.rs).
                let stamp_of = self.log.get(&key, &id).map(|e| e.entry.stamp);
                // (M2 F6) Nor from another member's answer to a range ask: at or above the seq a range ask for its chain is
                // out from, an entry another member sends arrives late by construction too (receipts claim gaps since
                // F6, so a member the author never sent to fetches its entries this way; sampled, they read as the
                // author's lateness on this link). The author's own sends stay samples: on a slow link a range ask is
                // nearly always out for its chain.
                // (@engine-architect's L3) A relay colluding with a late author could keep its entries out of samples
                // this way: Byzantine collusion, outside M2's fault model.
                let ranged = from != author && self.range_asked.get(&key).is_some_and(|(f, _, _)| e_seq >= *f);
                let backlog =
                    self.importing || self.outage_mark.get(&author).zip(stamp_of).is_some_and(|(m, st)| st < *m);
                if let Some(p) = self.frame_of(at).filter(|_| author != self.me) {
                    let c = self.lateness_counts.entry(author).or_default();
                    if solicited || ranged {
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
                self.arrived.entry(id).or_insert(at);
                self.wanted.remove(&id);
                // A fetched entry past a hole: fetch the one before it too, so the chain can link. (Row 5) Never below
                // the chain's head in this node's base: history below its base isn't linked through, and fetching it
                // walked a joiner's every chain back to its first entry, one answer at a time. The head itself is
                // fetched: linking needs its entry held [V: without it a joiner's h never passed its base].
                let base_seq = self.base_seq(&key);
                let below_floor = e_seq.saturating_sub(1) <= self.log.floor(&key);
                // (Regions, step 5) Where gaps are passed over, one before it that isn't here is nothing to fetch, unless
                // it stands beside one that is linked.
                let in_order = self.gaps.at(&key, e_seq).is_some_and(|(_, s)| s.from == e_seq && Some(s.prev) == prev);
                let beside_none = prev_passed_over || in_order || e_seq.saturating_sub(1) > self.linked_seq(&key);
                let below_floor = below_floor || over && beside_none;
                if let Some(p) = prev.filter(|p| !self.by_ref.contains_key(p) && e_seq.saturating_sub(1) >= base_seq)
                    && !below_floor
                {
                    // (M2 F6) Or its predecessor is a sibling of the linked path (a fork below the linked seq), which
                    // the range ask, by seq from the linked seq up, never covers: fetched by id.
                    if solicited || e_seq.saturating_sub(1) <= self.linked_seq(&key) {
                        self.want([p]);
                    }
                }
                if self.log.next_at(&key, e_seq, prev).len() > 1 {
                    if self.fork_prev_known(&key, prev, e_seq) {
                        self.found_fork(author, key, prev, e_seq, Some(id));
                    } else {
                        #[cfg(test)]
                        {
                            self.unlinked_forks += 1;
                        }
                    }
                }
                // (M2 F6, the many-forks row) Its successors too: branches of a fork that arrived before their
                // predecessor (a late entry) went unseen, since `next_of` lists nothing after an entry not held.
                if self.log.next_of(&key, Some(id)).len() > 1 {
                    self.found_fork(author, key, Some(id), e_seq + 1, None);
                }
                if over {
                    self.signed_twice(key, e_seq, id);
                }
                let last = over && self.pass_over_the_last(&key, id);
                if !self.fill(key, id, from) || last {
                    self.repredict(key);
                }
                // The allowance starts from the author's linked head, not the newest entry held: a flush arrives out of
                // order, and a high seq taken in first would otherwise shrink the allowance to a burst and shed an
                // honest backlog [V: 507 and 613 of a 9 s flush before this].
                let head = self.pred_head.get(&key).and_then(|(_, h)| self.log.get(&key, h)).map(|e| e.entry.stamp);
                if let Some(st) = head.or_else(|| self.pred_high.get(&key).copied().filter(|_| over)) {
                    // (Stamp-ahead item) Raw: `defer_allowance` counts the span from it to the new entry's stamp,
                    // that stamp at most this member's reach, in saturating arithmetic. Past reach a raw head makes the
                    // span 0 (the burst); an honest author whose clock runs far ahead keeps its allowance.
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

    /// Raises `author`'s outage allowance to `allow`; it only rises. A later, shorter gap (a relay's stall, a fetch
    /// retry, the link's own return) never cancels what is left, and a longer one raises it (@fable-reviewer's and
    /// @neon-reviewer's must-fix on 26744ded6). (S1 finding 1) That holds for a new silence of the link too: a gap just
    /// past `outage_silence_s` right after a return once replaced what was left with its own small allowance, and the
    /// backlog went at the token rate [V: 7,521 replaced with 0 at a 310 ms gap, @shader-lang's one-way-out run]. The
    /// allowance is still at most one silence's length at the author's rate, less the burst, and what is admitted on
    /// it in all at most the sum of the silences at that rate.
    fn set_outage_allow(&mut self, author: MemberKey, allow: u64) {
        let cur = self.outage_allow.entry(author).or_insert(0);
        *cur = (*cur).max(allow);
    }

    /// Whether the author's budget admits one more entry; takes it if so.
    /// `stamp`: the entry's. One stamped below the author's outage mark takes its outage allowance while there is any
    /// (F3 K8), then tokens like any other.
    fn within_budget(&mut self, author: MemberKey, solicited: bool, stamp: Frame, at: HostTime) -> bool {
        if self.mutated(Mutation::RateLimitRemoved) {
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
        // the allowance only rises (`set_outage_allow`). An author that only pauses on a live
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
            self.set_outage_allow(author, allow);
            self.grant_fast_checks(author, gap);
        }
        let dt = at.0.saturating_sub(last.0).max(0) as u128;
        let tokens = (tokens as u128 + rate * dt / 1_000_000_000).min(cap as u128) as u64;
        // (M3 A8, 1d) A backlog takes its allowance first and the tokens only once that is spent, so they are there for what
        // the author does now: taking the tokens first, a returner's new actions waited behind its own backlog. What is
        // admitted in all is never more: a little less, as the full tokens don't refill meanwhile (@diverge-eng).
        if !solicited
            && self.outage_mark.get(&author).is_some_and(|m| stamp < *m)
            && let Some(n) = self.outage_allow.get_mut(&author).filter(|n| **n > 0)
        {
            *n -= 1;
            self.outage_admitted += 1;
            self.budget.insert(author, (tokens, at.max(last)));
            return true;
        }
        // No pending cap (v0.1.3 P2-2): an author's entries beyond the final cut are never held back for their number,
        // so a stall never stops its inputs. Only the tokens pace admission.
        if !solicited && tokens < 1000 {
            self.budget.insert(author, (tokens, at.max(last)));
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

    /// Fetch by id what is wanted (a fetched entry's missing predecessor, a fork's other branch), at most
    /// [`MAX_FETCH`] at once, each again after `fetch_retry_ns`. (M2 F6: run every tick; the vote's pump ran it before.)
    fn ask(&mut self) {
        let now = self.now.0;
        let retry = self.cfg.fetch_retry_ns;
        let due_at = |t: i64| t == i64::MIN || now.saturating_sub(t) >= retry;
        let due: Vec<EntryRef> =
            self.wanted.iter().filter(|(_, t)| due_at(**t)).map(|(id, _)| *id).take(MAX_FETCH).collect();
        if due.is_empty() {
            return;
        }
        for id in &due {
            if let Some(t) = self.wanted.get_mut(id) {
                *t = now;
            }
        }
        self.send_all(Lane::Protocol, &Wire::FetchEntries(due), &[]);
    }

    // ---- the log the replica reads ----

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
            // Not served from memory any more; still a change the replica routes (S2 v1.15). Its membership entries
            // are folded all the same (a kick or an Admit back from a long time dark): the frame's set is what was
            // folded there and is still on its chain's linked path, and what linked there since (M2 F6; row 5's 180 s
            // false withdrawal: a late entry at a joiner's Admit frame once dropped the Admit, as nothing is final).
            let fin: Vec<SignedEntry> =
                self.gov_at.get(&f).into_iter().flatten().filter(|e| self.on_linked_path(e)).cloned().collect();
            let mut v = fin;
            v.extend(self.final_by_frame.get(&f).into_iter().flatten().cloned());
            v.extend(self.predicted.get(&f).into_iter().flatten().map(|(_, e)| e.clone()));
            let mut seen = std::collections::HashSet::new();
            v.retain(|e| seen.insert(e.id()));
            self.order(&mut v);
            let folded = self.fold_frame(f, &v);
            // (Recovery finding 1) What links here is never judged in a view, and a base's re-run never reads below the
            // base: its held places are marked now, by the fold (below the base, the base's own table).
            let (served, held) = members_only(&self.fold, self.cfg.first_phase, f, v);
            self.note_held(&served, &held);
            // Of what others did before a newcomer's start the newcomer's world only notes that it isn't in it.
            let only_noted = !folded && self.is_newcomer() && self.base.is_some_and(|b| f < b);
            let to = if only_noted { &mut self.changed_before } else { &mut self.changed_from };
            if changed || folded {
                *to = Some(to.map_or(f, |c| c.min(f)));
            }
            if folded {
                self.rejudge_above(f);
                self.refresh_present();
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
        let folded = self.fold_frame(f, &v);
        let v = self.member_filter(f, v);
        let old = self.view_by_frame.get(&f);
        if old.map(|o| o.as_slice()) != Some(v.as_slice()) && !(old.is_none() && v.is_empty()) {
            self.changed_from = Some(self.changed_from.map_or(f, |c| c.min(f)));
            if v.is_empty() {
                self.view_by_frame.remove(&f);
            } else {
                self.view_by_frame.insert(f, v);
            }
        }
        if folded {
            self.rejudge_above(f);
            self.refresh_present();
        }
    }

    /// The table changed from `f`: every frame above is judged again (M2 F4b). Their own membership entries are
    /// folded in already, so this changes the fold no further. Below `kept_from` the filter runs on each read.
    /// (M2 F6, site 1) The present set is the fold's table at its end: the keys whose membership is open. It replaces
    /// `cfg.members` (links, prediction, h, the signatures), changes only when a membership entry
    /// is folded in or out, and raises `Joined` / `Left` / `Kicked` (or the kick undone) for each change. (M3 A8, 1i) A
    /// key present before and after whose membership opened anew is a change too (`Returned`).
    fn refresh_present(&mut self) {
        if self.membership_unknown() {
            return;
        }
        let now = self.members_after(&self.cfg.members);
        let old = std::mem::take(&mut self.cfg.members);
        let mut news = now != old;
        if !self.quiet_present {
            if news {
                self.report_present(&old, &now);
            }
            news |= self.report_returns(&old, &now);
            self.report_roles(&old);
        }
        self.cfg.members = now;
        self.present_changes += u64::from(news);
    }

    /// Who is a member by the fold, in order, where `old` were before. This game itself stays one while only the end of this player's last
    /// game is here and not yet the entry that let this one in ([`Node::begins_before_own_end`]): that end says nothing of this game (case 26).
    fn members_after(&self, old: &[MemberKey]) -> Vec<MemberKey> {
        let mut now: Vec<MemberKey> = self.fold.table_at(Frame(u64::MAX)).into_keys().collect();
        if let Err(i) = now.binary_search(&self.me)
            && old.contains(&self.me)
            && self.only_the_last_game_ended()
        {
            now.insert(i, self.me);
        }
        now
    }

    /// Whether this player's membership in the fold ended before this game was let in, and what let it in isn't here yet. Once it is, the
    /// fold says all of it, also that it was void.
    fn only_the_last_game_ended(&self) -> bool {
        use pe_seams::GovOp::{Admit, Return};
        let lets_in = |op: &pe_seams::GovOp| match op {
            Admit { key, .. } | Return { key, .. } => *key == self.me,
            _ => false,
        };
        self.fold.base() < self.came_in
            && !self.fold.is_member_at(&self.me, self.came_in)
            && !self.fold.ops().any(|(p, op)| p.0 == self.came_in && lets_in(op))
    }

    /// The `RoleChanged` events for the members that were in `old` too, and what they hold is kept as told.
    fn report_roles(&mut self, old: &[MemberKey]) {
        let mut now = roles_held(self.fold.gov_at(Frame(u64::MAX)));
        // Between the end of this player's last game and what let this one in, the fold has none for it.
        if let Some(mine) = self.roles_told.get(&self.me).filter(|_| self.only_the_last_game_ended()) {
            now.entry(self.me).or_insert(*mine);
        }
        let was = std::mem::replace(&mut self.roles_told, now);
        for (member, (held, rights)) in &self.roles_told {
            if old.contains(member) && was.get(member).is_some_and(|w| *w != (*held, *rights)) {
                self.events.push(AgreeEvent::RoleChanged { member: *member, held: *held, rights: *rights });
            }
        }
    }

    /// (M3 A8, 1i) The `Returned` events for the keys present in both `old` and `now`: one whose newest opening is a later
    /// `Return` than told before came back, or a later `Admit` that lets in a new game of it ([`Node::let_in_again`]); one
    /// whose told `Return` opens nothing any more is back in its earlier membership. Keeps the openings told. Whether it
    /// raised any. Not while a re-base folds again: `end_relink` compares across the whole of it.
    fn report_returns(&mut self, old: &[MemberKey], now: &[MemberKey]) -> bool {
        let base = self.fold.base();
        let mut openings = BTreeMap::new();
        for k in now {
            if let Some(o) = self.fold.opening(k) {
                openings.insert(*k, o);
            }
        }
        let was = std::mem::replace(&mut self.openings, openings);
        let was_base = std::mem::replace(&mut self.openings_base, base);
        let own = self.judge_own_return();
        let mut raised = Vec::new();
        for k in now.iter().filter(|k| old.contains(k)) {
            let (before, after) = (was.get(k).copied(), self.openings.get(k).copied());
            // What an earlier game of this player's came back by, in a world from before it, says nothing of this one: "came back" would tell it that another game took its place, and it would leave.
            let earlier = |o: &pe_seams::Opening| *k == self.me && o.at.0 < self.came_in;
            if after > before {
                let new = |o: &pe_seams::Opening| !earlier(o) && (o.by_return || self.let_in_again(k, before, o.at.0));
                if let Some(o) = after.filter(|o| o.at.0 >= was_base && new(o)) {
                    raised.push((*k, o.at, false));
                }
            } else if let Some(o) =
                before.filter(|o| before != after && o.by_return && o.at.0 >= base && !earlier(o))
                // This game's own return is told below.
                && !(*k == self.me && own.is_some_and(|(q, _)| q == o.at))
            {
                raised.push((*k, o.at, true));
            }
        }
        if let (Some((p, void)), Some(told)) = (own, self.own_return.as_mut().map(|o| &mut o.2))
            && *told != void
        {
            *told = void;
            // Out altogether is its own news.
            if now.contains(&self.me) && !raised.iter().any(|(k, q, _)| *k == self.me && *q == p) {
                raised.push((self.me, p, void));
            }
        }
        for (k, p, undone) in &raised {
            self.events.push(AgreeEvent::Returned { member: *k, at: p.0, by: p.2, undone: *undone });
            // What its other game announced says nothing of this membership, either way (@engine-architect).
            self.forget_announcement(k);
            if *k != self.me {
                // Nor does what it signed: its pairs are compared afresh from here.
                self.sigs.restart_pairs_of(*k, p.0);
            }
            if *undone {
                // Its new game went on by this return, and learns what undid it from the entries themselves.
                let places = self.closing_places(k, Some(*p));
                self.send_closing(*k, &places);
            } else if let Some(present) = self.present {
                // Its silence counts from now, not from what its old game did.
                self.acting.insert(*k, present);
                self.heard_new.insert(*k, present);
            }
            if !*undone
                && *k != self.me
                && let Some(s) = &mut self.stating
            {
                s.part_ends(*k, p.0);
                // Nobody saw them go, so nobody has passed those on yet, unless they had fallen silent here. Not at once: whom it goes to is being worked out.
                s.pass_on.insert(*k);
            }
        }
        !raised.is_empty()
    }

    /// Whether `k`'s newest `Admit`, at `at`, later than its opening `before` (`None`: a member since the start or the base),
    /// lets in a new game: this member takes in at one step that `k` left, or was removed, and was let in again, as one
    /// does that was away for it. It isn't so where
    /// - this member was let in after that itself, and only its world is from before `k` left: it never met the old game, and
    ///   the link it has is the new one's;
    /// - the `Admit` that opened `k`'s membership before isn't allowed any more, or is gone from the fold: two admins let the
    ///   same game in at once, and it is a member by the other one now. (Gone, on a fork's losing branch, *and* `k` came
    ///   back from a new game all the same: that goes untold.)
    ///
    /// Never this member's own key: its own game's admission can come to it that way, when its world is from before it, and
    /// "came back" would tell it that another game took its place.
    fn let_in_again(&self, k: &MemberKey, before: Option<pe_seams::Opening>, at: Frame) -> bool {
        let stands = |o: pe_seams::Opening| {
            o.by_return || o.at.0 < self.fold.base() || self.fold.let_in_at(k, o.at.0) == Some(true)
        };
        *k != self.me && at > self.came_in && before.is_none_or(stands)
    }

    /// This node's game came in by the `Admit` stamped `at`, as its admitter told it. Its announcements name it: its own fold
    /// starts above, and doesn't show it.
    pub fn let_in(&mut self, at: Frame) {
        if at > self.came_in {
            self.came_in = at;
            self.came_in_by.set(None);
        }
    }

    /// What this game's announcements name in [`codec::Heads::back`]: the `Admit` or `Return` it was told it came in by
    /// ([`Node::let_in`]), or 0 if none, whatever world it takes and whatever its own fold shows. A newer opening there is another
    /// game's: once this one is told its admission, an `Admit` of a member opens nothing, so it was out in between, or came
    /// back from elsewhere. Were a game that still runs, cut off, to name that, its words would count as the new game's, whose
    /// chains it doesn't name, and the player would be taken for a cheater.
    ///
    /// Only where the fold holds the `Admit` it was told and that one isn't allowed any more, its admin kicked just before, it
    /// names the `Admit` by which it is a member all the same (two admins let it in at once): with the void one its
    /// announcements would count for nobody, and nothing would settle. It remembers that for a world that shows neither, and
    /// goes back once its fold has the one it was told allowed. While the membership folds again after another base
    /// ([`Node::membership_unknown`]) it finds nothing out: an admin's own admission can come last, and until then what that
    /// admin wrote looks void. A `Return` undone it goes on naming: its game has no membership then.
    fn own_back(&self) -> Frame {
        let told = self.came_in;
        let opening = self.fold.opening(&self.me).filter(|o| !o.by_return);
        if !self.membership_unknown() {
            match (self.fold.let_in_at(&self.me, told), opening) {
                (Some(true), _) => self.came_in_by.set(None),
                (Some(false), Some(o)) if self.fold.is_member_at(&self.me, Frame(u64::MAX)) => {
                    self.came_in_by.set(Some(o.at.0));
                }
                _ => {}
            }
        }
        self.came_in_by.get().unwrap_or(told)
    }

    /// Whether this player still has to hear of their own leaving, though what was missing before it on that chain is passed over: somebody has the leaving, or they wouldn't have been let in anew. Until it is
    /// here they are in this world from their last visit, without a body (`Sim::in_the_last_visit` in pe-app), so it is asked for without end.
    fn asks_for_own_end(&self, key: &ChainKey) -> bool {
        key.author == self.me
            && self.gaps.is_given_up(key)
            && self.begins_before_own_end()
            && self.fold.is_member_at(&self.me, self.came_in)
    }

    /// Whether this game's world is from before the end of this player's last one: they are a member in it, or came for that one only after it, and were let in later.
    /// While nothing settles whoever leaves and is back at once gets a start from long ago, even from before they came the first time (case 45, 890): without the old
    /// chain they never heard that they had left, stayed a player of that visit without a body, and counted for themselves alone.
    fn begins_before_own_end(&self) -> bool {
        use pe_seams::GovOp::{Admit, Return};
        let base = self.fold.base();
        let lets_in = |op: &pe_seams::GovOp| matches!(op, Admit { key, .. } | Return { key, .. } if *key == self.me);
        base < self.came_in
            && (self.fold.is_member_at(&self.me, base)
                || self.fold.ops().any(|(p, op)| p.0 >= base && p.0 < self.came_in && lets_in(op)))
    }

    /// (M3 A8, 1i) This node's game came in by the `Return` stamped `at` that `by` wrote, as its admitter told it. Its own
    /// fold judges it from now on: without an effect there, this game has no membership of its own, and `Returned {
    /// undone }` says so. The start above the return doesn't show this by itself, nor does a re-base below it, where the
    /// return may never have opened anything (@engine-architect).
    pub fn came_back(&mut self, at: Frame, by: MemberKey) {
        self.let_in(at);
        if self.own_return.is_none_or(|(a, b, _)| (a, b) != (at, by)) {
            self.own_return = Some((at, by, false));
            self.refresh_present();
        }
    }

    /// This game's own return ([`Node::came_back`]) as the fold holds it: its place, and whether it has no effect. `None`
    /// while the fold doesn't hold it (at a base above it, or before it came).
    fn judge_own_return(&self) -> Option<(pe_seams::GovPlace, bool)> {
        let (at, by, _) = self.own_return?;
        let own = |op: &pe_seams::GovOp| matches!(op, pe_seams::GovOp::Return { key, .. } if *key == self.me);
        let (p, _) = self.fold.ops().filter(|(p, op)| p.0 == at && p.2 == by && own(op)).last()?;
        self.fold.action_at(p).map(|(_, does)| (*p, !does.has_effect()))
    }

    /// (M2 F6) The events for a change of the present set from `old` to `now`, each key's by its newest membership
    /// action in the fold: an opening `Joined` (with the `Admit`'s author), a closing `Kicked` or `Left`, and either
    /// undone; an `Admit` that lost its effect is `Joined { undone }`, with `full` when the cap voided it (join
    /// alignment C1). The node's own key included (A7).
    fn report_present(&mut self, old: &[MemberKey], now: &[MemberKey]) {
        let last_of = |fold: &pe_seams::Membership, k: &MemberKey| {
            fold.ops()
                .filter(|(p, op)| match (fold.closes(p), op) {
                    // Whoever it takes out: of a forged claim that is its author, and nobody it names.
                    (Some(out), _) => out == *k,
                    (None, pe_seams::GovOp::Admit { key, .. }) => key == k,
                    // (M3 A8, 1i) Without an effect it neither opened nor closed anything: what did came before it. So for a kick, a
                    // departure or a leave of somebody who was out already.
                    (None, pe_seams::GovOp::Return { key, .. }) => {
                        key == k && fold.action_at(p).is_some_and(|(_, v)| v.has_effect())
                    }
                    (None, _) => false,
                })
                .map(|(p, op)| (*p, op.clone()))
                .last()
        };
        // The newest `Admit` naming `k`: its place.
        let admit_of = |fold: &pe_seams::Membership, k: &MemberKey| {
            fold.ops()
                .filter(|(_, op)| matches!(op, pe_seams::GovOp::Admit { key, .. } if key == k))
                .map(|(p, _)| *p)
                .last()
        };
        for k in now.iter().filter(|k| !old.contains(k)) {
            self.folded_out.remove(k);
            if let Some(s) = &mut self.stating {
                s.is_back(k);
            }
            let at = last_of(&self.fold, k).map_or(Frame(0), |(p, _)| p.0);
            // The newest that let it in: neither a plain member's, nor the second of two admins', which finds it a member.
            let opened = |p: &pe_seams::GovPlace, op: &pe_seams::GovOp| {
                matches!(op, pe_seams::GovOp::Admit { key, .. } if key == k)
                    && self.fold.action_at(p).is_some_and(|(_, v)| v.opens() == Some(*k))
            };
            let admit = self.fold.ops().filter(|(p, op)| opened(p, op)).map(|(p, _)| *p).last();
            // (The 12-21 test's point 2) An `Admit` placed after the closing told of admits the key again: news of its
            // own, the closing stands. Without one, the closing lost its effect.
            let again = |closed: &pe_seams::GovPlace| admit.is_some_and(|a| a > *closed);
            let kicked = self.kicked_reported.remove(k).filter(|(p, _)| !again(p));
            let left = self.left_reported.remove(k).filter(|p| !again(p));
            if let Some((_, reason)) = kicked {
                self.events.push(AgreeEvent::Kicked { member: *k, at, undone: true, reason });
            } else if left.is_some() {
                self.events.push(AgreeEvent::Left { member: *k, at, undone: true });
            } else {
                // Its silence counts from now, not from what it did in an earlier membership.
                if let Some(p) = self.present {
                    self.acting.insert(*k, p);
                    self.heard_new.insert(*k, p);
                }
                let by = admit.map_or(*k, |p| p.2);
                self.events.push(AgreeEvent::Joined { member: *k, at, undone: false, by, full: false });
            }
        }
        let mut closing: Vec<(MemberKey, Vec<pe_seams::GovPlace>)> = Vec::new();
        for k in old.iter().filter(|k| !now.contains(k)) {
            let last = last_of(&self.fold, k);
            let at = last.as_ref().map_or(Frame(0), |(p, _)| p.0);
            self.folded_out.insert(*k, (at, self.now));
            if let Some(s) = &mut self.stating {
                s.is_gone(*k, at, self.now.0);
            }
            closing.push((*k, self.closing_places(k, last.as_ref().map(|(p, _)| *p))));
            match last {
                // Its own forged claim, as by its own `Leave`.
                Some((place, op))
                    if place.2 == *k && op != pe_seams::GovOp::Leave && self.fold.closes(&place) == Some(*k) =>
                {
                    self.left_reported.insert(*k, place);
                    self.events.push(AgreeEvent::Left { member: *k, at, undone: false });
                }
                Some((place, pe_seams::GovOp::Kick { reason, .. })) => {
                    self.kicked_reported.insert(*k, (place, reason));
                    self.events.push(AgreeEvent::Kicked { member: *k, at, undone: false, reason });
                }
                // Kept out by an admin: a kick that lasts.
                Some((place, pe_seams::GovOp::Standing(_))) => {
                    let reason = pe_seams::RemoveReason::Admin;
                    self.kicked_reported.insert(*k, (place, reason));
                    self.events.push(AgreeEvent::Kicked { member: *k, at, undone: false, reason });
                }
                Some((place, pe_seams::GovOp::Leave | pe_seams::GovOp::Departed { .. })) => {
                    self.left_reported.insert(*k, place);
                    self.events.push(AgreeEvent::Left { member: *k, at, undone: false });
                }
                // Its newest action admits it, yet it is out: the opening lost its effect (a late kick of the admin
                // who admitted it, a fork's losing branch, or the cap filled first: `full`).
                _ => {
                    let place = admit_of(&self.fold, k);
                    let by = place.map_or(*k, |p| p.2);
                    let was_full = pe_seams::Verdict::Nothing(pe_seams::Why::Full);
                    let full = place.is_some_and(|p| self.fold.action_at(&p).is_some_and(|(_, v)| v == was_full));
                    self.events.push(AgreeEvent::Joined { member: *k, at, undone: true, by, full });
                }
            }
        }
        // (Join alignment C3, @engine-architect's narrow (ii)) The folded-out key gets the signed entries that closed it,
        // once per change, so its own fold decides why: no machine's word for it is taken.
        for (k, places) in closing {
            self.send_closing(k, &places);
        }
    }

    /// The entries at `places` ([`Node::closing_places`]), to `k` itself.
    fn send_closing(&mut self, k: MemberKey, places: &[pe_seams::GovPlace]) {
        if k == self.me || self.quiet_present {
            return;
        }
        let es: Vec<SignedEntry> = places.iter().filter_map(|p| self.entry_at_place(p)).collect();
        if !es.is_empty() {
            let bytes = Bytes::from(codec::encode(&Wire::Entries(es)));
            self.out.push(Outgoing { to: k, lane: Lane::Action, bytes });
        }
    }

    /// The membership entries that closed `k`, whose newest action naming it is at `last`: that action itself (a kick,
    /// a `Leave`), and for an `Admit` or a `Return` that lost its effect what voided it, which sits before it: the
    /// newest action closing its author's membership (its kick, its `Leave`, a forged claim of its own), and for an
    /// `Admit` (the cap) every `Admit` of another key placed in the 10 s before it. At most [`MAX_CLOSING`].
    fn closing_places(&self, k: &MemberKey, last: Option<pe_seams::GovPlace>) -> Vec<pe_seams::GovPlace> {
        let Some(last) = last else { return Vec::new() };
        let mut out = vec![last];
        // A forged claim that ended its author's own opens nothing, whatever it says.
        let opens = self.fold.action_at(&last).map(|(op, _)| op).filter(|_| self.fold.closes(&last).is_none());
        let is_admit = matches!(opens, Some(pe_seams::GovOp::Admit { .. }));
        if is_admit || matches!(opens, Some(pe_seams::GovOp::Return { .. })) {
            let admitter = last.2;
            // Its row there before the action and gone after it: its own valid admissions close nothing.
            let closes_admitter = |p: &pe_seams::GovPlace| self.fold.closes(p) == Some(admitter);
            let window = Frame(last.0.0.saturating_sub(10 * u64::from(self.rate_hz.max(1))));
            let before: Vec<(pe_seams::GovPlace, pe_seams::GovOp)> =
                self.fold.ops().filter(|(p, _)| **p < last).map(|(p, op)| (*p, op.clone())).collect();
            if let Some((p, _)) = before.iter().rev().find(|(p, _)| closes_admitter(p)) {
                out.push(*p);
            }
            out.extend(
                (before.iter().rev())
                    .filter(|_| is_admit)
                    .filter(|(p, op)| p.0 >= window && matches!(op, pe_seams::GovOp::Admit { key, .. } if key != k))
                    .map(|(p, _)| *p),
            );
        }
        out.sort();
        out.dedup();
        out.truncate(MAX_CLOSING);
        out
    }

    /// An own entry as it is signed: one that gives a player a right to claim something says so, and a claim carries the entry
    /// that gave its author the right for it (pe-seams `gov::with_proof`). Whoever finds that entry void then doesn't take
    /// this player for a forger: they can't have known.
    fn as_a_claim(&mut self, mut entry: pe_seams::Entry) -> pe_seams::Entry {
        let end = Frame(u64::MAX);
        let Some(act) = pe_seams::Act::of_own(&entry) else { return entry };
        if let Some(key) = act.op.about(self.me).filter(|k| *k != self.me).or(act.op.reported()) {
            let mut after = self.fold.gov_at(end).clone();
            if after.step(&act).has_effect() && after.may_admit(&key) {
                entry.payload = pe_seams::gov::giving(&entry.payload).unwrap_or(entry.payload);
            }
        }
        if act.op.is_claim(self.me)
            && let Some(proof) = self.own_right()
        {
            match pe_seams::gov::with_proof(&entry.payload, &proof) {
                Some(p) => entry.payload = p,
                None => self.unproven_claims += 1,
            }
        }
        entry
    }

    /// The entry that gave this player the right to claim something: from the fold, or if they had it where the fold starts,
    /// the one kept from before the re-base there. `None` if they had it from the start, or never. However long ago it was
    /// settled, somebody who was cut off then can still come back with an earlier entry that makes it void.
    fn own_right(&self) -> Option<SignedEntry> {
        let named = |t: &GovTable| t.standing(&self.me).named;
        if named(self.fold.gov_at(self.fold.base())) {
            return self.given.clone();
        }
        let gave = |p: &pe_seams::GovPlace| {
            let next = Frame(p.0.0.saturating_add(1));
            // Of several in one frame, the first by an author who may.
            !named(&self.fold.gov_before(p)) && named(self.fold.gov_at(next)) && self.fold.gov_before(p).may_admit(&p.2)
        };
        let (p, _) = self.fold.ops().find(|(p, op)| op.can_give(&self.me) && p.2 != self.me && gave(p))?;
        self.entry_at_place(p)
    }

    /// The linked entry at a membership place.
    fn entry_at_place(&self, p: &pe_seams::GovPlace) -> Option<SignedEntry> {
        let chain = ChainKey { author: p.2, chain: p.3 };
        let id = *self.by_seq.get(&chain)?.get(&p.4)?;
        self.log.get(&chain, &id).cloned()
    }

    ///
    /// (Row 5's tick budget [V: one linked chunk that folded a membership entry judged 4,215 frames again, 14.6 ms of a
    /// joiner's tick]) Frames are judged again from a cursor, lowest first, under the tick's budget, at least one a
    /// call; the next tick goes on ([`Node::rejudge_step`]). Meanwhile two things wait at the cursor: h (the settled
    /// frame) stays below it, and with it every frame signature above it, so nothing is settled or signed on a frame
    /// judged under the old table. Frames the replica already stepped above it come back as ordinary changes.
    fn rejudge_above(&mut self, f: Frame) {
        // Nothing is above the last frame (a member may stamp up to `u64::MAX`).
        let Some(next) = f.0.checked_add(1).map(Frame) else { return };
        self.rejudge_from = Some(self.rejudge_from.map_or(next, |r| r.min(next)));
        if !self.rejudging {
            self.rejudge_step();
        }
    }

    /// Judges frames again from `rejudge_from` up, while the tick's budget lasts (at least one).
    fn rejudge_step(&mut self) {
        self.rejudging = true;
        let work = self.work_begin();
        let mut took = false;
        while let Some(from) = self.rejudge_from {
            if took && self.work_over() {
                break;
            }
            let g = [
                self.final_by_frame.range(from..).next().map(|(g, _)| *g),
                self.predicted.range(from..).next().map(|(g, _)| *g),
                self.held_at.range(from..).next().map(|(g, _)| *g),
            ]
            .into_iter()
            .flatten()
            .min();
            let Some(g) = g else {
                self.rejudge_from = None;
                break;
            };
            took = true;
            // Past `g` first: a fold change while judging it lowers the cursor again. Past the last frame there is
            // nothing (an entry may be stamped at `u64::MAX`): `g + 1` must not wrap the cursor to frame 0, which would
            // judge every frame again forever.
            self.rejudge_from = g.0.checked_add(1).map(Frame);
            self.rebuild_reporting(g, true);
        }
        self.work_end(work);
        self.rejudging = false;
    }

    /// (Stamp-ahead item) This member's reach for a stamp to take effect at once: its present (its start frame before it
    /// has one) plus `stamp_ahead_s` at the current rate.
    fn reach(&self) -> Frame {
        let from = self.present.unwrap_or(self.started_at);
        Frame(from.0.saturating_add(self.frames(self.cfg.stamp_ahead_s)))
    }

    /// (Stamp-ahead item) The most a linked stamp counts for where it is read as a frame (the horizon, the allowances):
    /// this member's present plus the frame tolerance, as an announcement is capped; its start frame before it has a
    /// present.
    fn stamp_cap(&self) -> Frame {
        self.present.map_or(self.started_at, |p| Frame(p.0.saturating_add(self.tolerance_frames())))
    }

    /// (Stamp-ahead item) Holds back a linked entry stamped past [`Node::reach`], and raises `Refused{StampAhead}` once
    /// per author and admission (for admins: it may be a fast clock, not a fault).
    fn hold_ahead(&mut self, key: ChainKey, e: &SignedEntry) {
        self.held_ahead.insert((e.entry.stamp, key, e.id()));
        // Once per author and admission: a refork that re-links a held entry (or another of the author's) raises
        // nothing again under the same admission.
        let opened = self.opened_at(&key.author);
        if self.ahead_raised.get(&key.author) != Some(&opened) {
            self.ahead_raised.insert(key.author, opened);
            self.events.push(AgreeEvent::Refused { entry: e.id(), author: key.author, kind: FaultKind::StampAhead });
        }
    }

    /// (Stamp-ahead item) Each tick: puts in effect the held-back entries now within reach, each at its stamp, if it is
    /// still on its chain's linked path and not void (a refork voids a losing branch's held-back entries as `Fork`; a
    /// re-base clears the set and re-links).
    fn release_ahead(&mut self) {
        // A departed author's held-back entries stay until they come within reach, then go into `predicted` like any
        // entry, and the member filter decides them at their place, as at a member whose bound already had them in
        // effect: a bound only ever changes timing (@engine-architect, @design-reviewer, @neon-reviewer; a kicked
        // player re-admitted below the stamp is an ordinary rejoin). The set can't grow for a departed author: its
        // entries are refused at intake.
        let reach = self.reach();
        let mut touched = BTreeSet::new();
        while let Some(&(stamp, key, id)) = self.held_ahead.first() {
            if stamp > reach {
                break;
            }
            self.held_ahead.pop_first();
            let Some(e) = self.log.get(&key, &id).cloned() else { continue };
            if !self.kept.contains(&key.author) || self.void_reasons.contains_key(&id) || !self.on_linked_path(&e) {
                continue;
            }
            // Never twice in effect (@neon-reviewer's defence in depth).
            if self.predicted.get(&stamp).is_some_and(|v| v.iter().any(|(x, _)| *x == id)) {
                continue;
            }
            if let Some(b) = self.base
                && stamp < b
                && self.is_for_all(&e)
                && self.below_base.get(&key).is_none_or(|low| stamp < *low)
                && !self.never_counted.contains(&id)
            {
                self.below_base.insert(key, stamp);
                self.events.push(AgreeEvent::BelowBase { at: stamp, author: key.author, chain: key.chain });
            }
            self.predicted.entry(stamp).or_default().push((id, e));
            touched.insert(stamp);
        }
        // Each frame rebuilt once (@neon-reviewer's Low 4).
        for f in touched {
            self.rebuild(f);
        }
    }

    /// (Stamp-ahead item) How many linked entries are held back here, and their bytes.
    pub fn held_ahead(&self) -> (usize, usize) {
        let bytes = (self.held_ahead.iter())
            .filter_map(|(_, k, id)| self.log.get(k, id))
            .map(|e| e.entry.payload.len() + 200)
            .sum();
        (self.held_ahead.len(), bytes)
    }

    /// (M2 F6) Whether `e` is on its chain's linked path, through [`Node::pred_head`]: below `kept_from` a folded
    /// membership entry stays in its frame's set while it is, and leaves it when a refork or a re-base takes its chain
    /// off it. The only entry held at its seq is on the path when the head is at or past it; at a fork the path is
    /// walked back from the head.
    fn on_linked_path(&self, e: &SignedEntry) -> bool {
        let key = ChainKey::of(e);
        let seq = e.entry.seq;
        let Some(&(high, head)) = self.pred_head.get(&key) else { return false };
        if high < seq || self.gaps.at(&key, seq).is_some() {
            return false;
        }
        if let Some((s, at)) = self.log.after_by_seq(&key, seq.saturating_sub(1)).next()
            && s == seq
            && at.len() == 1
        {
            return at[0].id() == e.id();
        }
        let (mut at, mut id) = (high, head);
        loop {
            if let Some(s) = self.gaps.ending(&key, at, &id) {
                (at, id) = (s.from - 1, s.prev);
                continue;
            }
            let Some(x) = self.log.get(&key, &id) else { return false };
            if x.entry.seq <= seq {
                return x.entry.seq == seq && id == e.id();
            }
            let Some(prev) = x.entry.prev else { return false };
            (at, id) = (x.entry.seq - 1, prev);
        }
    }

    /// Brings frame `f`'s membership entries in the fold in step with `v`, the frame's unfiltered set (M2 F4b): at or
    /// above `kept_from` its view, below it what [`Node::rebuild_reporting`] gathers. Whether the fold changed.
    fn fold_frame(&mut self, f: Frame, v: &[SignedEntry]) -> bool {
        let now: Vec<SignedEntry> = v.iter().filter(|e| pe_seams::GovOp::of(e).is_some()).cloned().collect();
        // The keep rule: the key any linked `Admit` or `Return` names is kept from now on, whatever its effect.
        self.kept.extend(now.iter().filter_map(pe_seams::lets_in));
        let was = self.gov_at.remove(&f).unwrap_or_default();
        let mut changed = false;
        // (M3 A8, 1c-1) Reported below the fold's base too, where the fold takes nothing in (a joiner's late kick); not
        // for a re-base, which folds again what is known and reports the rest itself.
        if now != was && !self.quiet_present {
            self.members_from = Some(self.members_from.map_or(f, |c| c.min(f)));
        }
        if now != was {
            for e in was.iter().filter(|e| !now.contains(e)) {
                changed |= self.fold.remove(e).is_some();
            }
            for e in now.iter().filter(|e| !was.contains(e)) {
                changed |= self.fold.insert(e).is_some();
            }
        }
        if !now.is_empty() {
            self.gov_at.insert(f, now);
        }
        if changed && f < self.kept_from {
            self.unsure_of_served(f);
        }
        changed
    }

    /// The member filter (M2 F4b; agreement.md 8): of frame `f`'s view `v`, the entries whose author is a member at
    /// the entry's place in the fold. A first-phase entry ([`NodeConfig::first_phase`]) is judged against the table at
    /// `f`, any other against the table just before its place, as the world applies them. The rest are held, each
    /// reported [`AgreeEvent::Held`] once; one held before and served now is reported [`AgreeEvent::Served`].
    fn member_filter(&mut self, f: Frame, v: Vec<SignedEntry>) -> Vec<SignedEntry> {
        let (served, held) = members_only(&self.fold, self.cfg.first_phase, f, v);
        self.note_held(&served, &held);
        let held: Vec<(EntryRef, MemberKey)> = held.into_iter().map(|(id, author, _, _)| (id, author)).collect();
        let was = self.held_at.remove(&f).unwrap_or_default();
        for (id, author) in &held {
            if !was.iter().any(|(w, _)| w == id) {
                self.events.push(AgreeEvent::Held {
                    entry: *id,
                    author: *author,
                    reason: pe_seams::agree::HoldReason::NotMemberAtPlace,
                });
            }
        }
        for (id, author) in was.iter().filter(|(w, _)| !held.iter().any(|(h, _)| h == w)) {
            if served.iter().any(|e| e.id() == *id) {
                self.events.push(AgreeEvent::Served { entry: *id, author: *author });
            }
        }
        if !held.is_empty() {
            self.held_at.insert(f, held);
        }
        served
    }

    /// (Recovery finding 1) A judgement of the member filter, for `held_on`: a place held now is marked, one served now
    /// is not (judged again: a late `Admit` below it, or another branch's entry served at its seq).
    fn note_held(&self, served: &[SignedEntry], held: &[HeldEntry]) {
        let mut seqs = self.held_seqs.borrow_mut();
        for (_, _, chain, seq) in held {
            seqs.entry(*chain).or_default().insert(*seq);
        }
        if seqs.is_empty() {
            return;
        }
        for e in served {
            if let Some(r) = seqs.get_mut(&e.entry.chain) {
                if r.contains(e.entry.seq) {
                    self.held_back.set(self.held_back.get() + 1);
                }
                r.remove(e.entry.seq);
                if r.is_empty() {
                    seqs.remove(&e.entry.chain);
                }
            }
        }
    }

    /// A fork at `seq` of chain `key`, after `prev` (M2 F4b, the design note's 5.4): if the prediction went down a
    /// branch that isn't the lowest id, take it back from `seq` on, so [`Node::repredict`] follows the winner. A branch
    /// already final stays: while the vote decides, the final log wins.
    fn refork(&mut self, key: ChainKey, prev: Option<EntryRef>, seq: u64) {
        // (The trim; agreement.md 5) No refork past the cut-off ([`Node::past_refork_cutoff`]).
        if self.past_refork_cutoff(&key, seq) || !self.fork_prev_known(&key, prev, seq) {
            return;
        }
        // (The off-path-predecessor item; @engine-architect's guard) A fork under an entry the prediction doesn't link
        // (another branch's, which lost at its own seq) is the author's equivocation, raised and forwarded by
        // `found_fork`, but nothing to refork: the prediction never went under it, and following it would move the
        // prediction onto a branch the fork rule says lost, voiding the real entries at and above `seq`.
        if !self.prev_on_path(&key, prev, seq) {
            return;
        }
        let Some(winner) = self.log.next_at(&key, seq, prev).first().map(|e| e.id()) else { return };
        // (M2 F6, from F4b's reviews) Whether the prediction went down another branch at `seq`: walked back from its
        // head, since the entry there may be one it skipped and doesn't serve (back-stamped). Past what the log
        // holds, the predicted entries tell.
        let over = self.goes_over(&key);
        let slot = self.path_high.get(&key).and_then(|m| m.get(&seq)).map(|(id, _)| *id);
        let on_path = self.pred_head.get(&key).copied().filter(|(hs, _)| *hs >= seq).and_then(|(_, mut id)| {
            // (Regions, step 5) The walk back would stop at what was passed over.
            if over {
                return slot;
            }
            loop {
                let e = self.log.get(&key, &id)?;
                if e.entry.seq == seq {
                    return Some(id);
                }
                id = e.entry.prev?;
            }
        });
        let on_loser = match on_path {
            Some(id) => id != winner,
            None => self.predicted.values().flatten().any(|(id, e)| {
                e.entry.author == key.author && e.entry.chain == key.chain && e.entry.seq == seq && *id != winner
            }),
        };
        if !on_loser {
            return;
        }
        let mut touched: BTreeSet<Frame> = BTreeSet::new();
        let mut lost: Vec<(EntryRef, Frame)> = Vec::new();
        for (f, v) in self.predicted.iter_mut() {
            let before = v.len();
            v.retain(|(id, e)| {
                let gone = e.entry.author == key.author && e.entry.chain == key.chain && e.entry.seq >= seq;
                if gone {
                    lost.push((*id, e.entry.stamp));
                }
                !gone
            });
            if v.len() != before {
                touched.insert(*f);
            }
        }
        // (Stamp-ahead item, @neon-reviewer's High and Medium 2) Held-back entries at or above `seq` go the same way:
        // void as `Fork` like the predicted ones, so members with different bounds void alike; what the winning branch
        // links back is held back again (or put in effect) and its reason cleared, as below.
        let held: Vec<(Frame, ChainKey, EntryRef)> = (self.held_ahead.iter())
            .filter(|(_, k, id)| *k == key && self.log.get(k, id).is_some_and(|e| e.entry.seq >= seq))
            .copied()
            .collect();
        for t in held {
            self.held_ahead.remove(&t);
            lost.push((t.2, t.0));
        }
        lost.extend(self.holding.cut(&key, seq));
        // (M2 F6, the coordinator's ruling on void reasons) What the fork rule took off the prediction is void as
        // `Fork`, not unexplained: a replica that applied it says so (it once fell back to `Late`). What the winning
        // branch serves again at or above `seq` is linked back below, and its reason cleared.
        for (id, stamp) in lost {
            if self.void_reasons.insert(id, (stamp, pe_seams::agree::VoidReason::Fork)).is_none() {
                let reason = pe_seams::agree::VoidReason::Fork;
                let cut = CutRef { line: self.cfg.line, height: 0, frame: stamp };
                self.events.push(AgreeEvent::Voided { entry: id, author: key.author, reason, cut });
            }
        }
        self.predicted.retain(|_, v| !v.is_empty());
        let floor = self.log.floor(&key);
        let held = prev.and_then(|p| self.log.get(&key, &p).map(|e| (e.entry.seq, p)));
        // (The trim; @neon-reviewer's High 3) Its predecessor pruned: the fork sits just above the floor (a fork at or
        // below it is past the cut-off), so the predecessor is the floor entry and the chain's high through it is the
        // pruned entries' high (checked, not assumed: @fable-reviewer).
        let pruned_prev = prev.filter(|p| {
            held.is_none() && floor > 0 && seq.checked_sub(1) == Some(floor) && self.log.floor_id(&key) == Some(*p)
        });
        // (Regions, step 5) Its predecessor passed over, but named by an entry after it.
        let named_prev = prev.and_then(|p| self.gaps.ending(&key, seq - 1, &p).map(|s| (p, s.high())));
        match held {
            None if let Some((p, high)) = named_prev => {
                self.pred_head.insert(key, (seq - 1, p));
                self.cut_path_high(&key, seq - 1);
                match high {
                    Some(high) => {
                        self.pred_high.insert(key, high);
                    }
                    None => {
                        self.pred_high.remove(&key);
                    }
                }
            }
            None if let Some(p) = pruned_prev => {
                self.pred_head.insert(key, (floor, p));
                self.cut_path_high(&key, floor);
                match self.log.pruned_high(&key) {
                    Some(high) => {
                        self.pred_high.insert(key, high);
                    }
                    None => {
                        self.pred_high.remove(&key);
                    }
                }
            }
            Some(h) => {
                self.pred_head.insert(key, h);
                self.cut_path_high(&key, h.0);
                // (M2 F6) The chain's highest stamp through the kept head again, walked to the floor (the trim).
                let slot = self.path_high_at(&key, h.0, &h.1).filter(|_| over);
                match slot.or_else(|| self.log.high_through(&key, h.1)) {
                    Some(high) => {
                        self.pred_high.insert(key, high);
                    }
                    None => {
                        self.pred_high.remove(&key);
                    }
                }
            }
            None => {
                self.pred_head.remove(&key);
                self.pred_high.remove(&key);
                self.path_high.remove(&key);
                self.gaps.cut(&key, 0);
            }
        }
        for f in touched {
            self.rebuild(f);
        }
    }

    /// Extend the prediction along chain `key` from its predicted (or final) head. Never a non-member's chain: a cut
    /// after a leaver's E still lists its chain at its head, and nothing it signed past E is ever judged.
    ///
    /// (Row 5's tick budget, @engine-architect) A long held tail links over ticks under the link budget, a chunk at a
    /// time: until its rest links, the fold doesn't take the rest's membership entries, h doesn't pass it, and no frame
    /// signature is made above its first unlinked entry (the hole rule), so pairs read catching up, never desynced.
    fn repredict(&mut self, key: ChainKey) {
        // A joiner before its base serves nothing: its chains are predicted from the base at `rebase`.
        if self.awaiting {
            return;
        }
        if !self.kept.contains(&key.author) {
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
        let mut changed: BTreeSet<Frame> = BTreeSet::new();
        // (Row 5's tick budget [V: one admitted entry that filled a hole linked a 3-minute held tail, 29 ms of a
        // joiner's tick]) Linked in chunks of LINK_CHUNK, the touched frames rebuilt after each, until this tick's link
        // budget is spent: the rest of the chain goes on at the next tick (`relink_more`). At least one chunk a call.
        self.relink_more.remove(&key);
        let work = self.work_begin();
        let mut linked = 0usize;
        loop {
            if linked > 0 && linked.is_multiple_of(LINK_CHUNK) {
                if let Some(h) = head {
                    self.pred_head.insert(key, h);
                }
                for f in std::mem::take(&mut touched) {
                    self.rebuild_reporting(f, changed.contains(&f));
                }
                if self.work_over() {
                    self.relink_more.insert(key);
                    break;
                }
            }
            // At a fork the lower entry id wins (M2 F4b, the design note's 5.4): `next_of` lists the branches by id, so
            // the prediction follows the first, and the other branch, with everything chained after it, is never
            // served.
            // By seq, so it reads on from a head the trim pruned (a refork back to the floor entry; neon's High 3).
            let next = self.log.next_at(&key, head.map_or(1, |h| h.0.saturating_add(1)), head.map(|h| h.1));
            let Some(e) = next.first().map(|e| (*e).clone()) else {
                // (Regions, step 5) What isn't here may be no business of this member's: on past it.
                match head.and_then(|h| self.pass_over(&key, h)) {
                    Some(h) => {
                        head = Some(h);
                        continue;
                    }
                    None => break,
                }
            };
            // (M3 A8, 1c-2; @world-chunks) A `Leave` comes after all its author did, on the chains it closed too. Linked
            // before they are here, it would take its author out of the members, and h would pass what is still to come.
            let ends: Vec<(ChainKey, u64)> = (pe_seams::leave_ends(&e).into_iter().flatten())
                .map(|h| (ChainKey { author: key.author, chain: h.chain }, h.seq))
                .collect();
            let waits = if self.goes_over(&key) {
                self.leave_must_wait(&key, &e)
            } else {
                ends.iter().any(|(k, seq)| self.linked_seq(k) < *seq)
            };
            if waits {
                self.leave_waits.insert(key, ends);
                break;
            }
            linked += 1;
            let id = e.id();
            // (Tests only, the stamp-ahead item's red control) Parked beside the chain instead of linked.
            #[cfg(test)]
            if self.park_beside_chain && e.entry.stamp > self.reach() {
                self.held_ahead.insert((e.entry.stamp, key, id));
                break;
            }
            head = Some((e.entry.seq, id));
            // (M2 F6) BackStamped, judged in chain order as it links (pe-log's rule): stamped below the chain's highest
            // stamp so far. Never served; the chain goes on past it.
            let high = self.pred_high.get(&key).copied();
            if let Some(h) = high.filter(|h| e.entry.stamp < *h) {
                self.path_high.entry(key).or_default().insert(e.entry.seq, (id, h));
                self.gaps.close(&key, e.entry.seq, h);
                self.void_back_stamped(key, id, &e);
                continue;
            }
            // A chain's served stamps never go down along its seqs: `past_by_chain`'s early stop rests on it.
            debug_assert!(high.is_none_or(|h| e.entry.stamp >= h), "a served stamp below its chain's high");
            let through = high.map_or(e.entry.stamp, |h| h.max(e.entry.stamp));
            self.pred_high.insert(key, through);
            self.path_high.entry(key).or_default().insert(e.entry.seq, (id, through));
            self.gaps.close(&key, e.entry.seq, through);
            #[cfg(test)]
            if let Some(h) = self.horizon_high.get().filter(|h| e.entry.stamp < *h) {
                self.linked_below_h.push((id, h));
            }
            let counts = !self.never_counted.contains(&id);
            let at = self.put_in_effect(key, id, e);
            touched.extend(at);
            changed.extend(at.filter(|_| counts));
        }
        if let Some(h) = head {
            self.pred_head.insert(key, h);
            // (M2 F6, @harness-eng's hostile row, seed 13) Linking stopped at the head while entries are held at the next
            // seq: one that names another predecessor names a sibling of the head, another branch of a fork at the
            // head's seq. Asked for by id, so the fork is found by every member that links this far, whichever entry
            // arrived first (asking only as an entry arrived, a member not yet linked there never asked, and linked
            // on along its own branch of each later fork).
            if !self.relink_more.contains(&key) {
                let siblings: Vec<EntryRef> = (self.log.after_by_seq(&key, h.0).next())
                    .filter(|(s, _)| *s == h.0 + 1)
                    .map(|(_, es)| es.iter().filter_map(|e| e.entry.prev).filter(|p| *p != h.1).collect())
                    .unwrap_or_default();
                let missing: Vec<EntryRef> = siblings.into_iter().filter(|p| !self.by_ref.contains_key(p)).collect();
                self.want(missing);
            }
        }
        for f in touched {
            // What never counted changes no frame, but its places are marked all the same.
            self.rebuild_reporting(f, changed.contains(&f));
        }
        self.work_end(work);
        // (M3 A8, 1c-2) A `Leave` that waited for the end of this chain, or of others too.
        let ready = |(k, ends): (&ChainKey, &Vec<(ChainKey, u64)>)| {
            let done = ends.iter().any(|(c, _)| *c == key) && ends.iter().all(|(c, seq)| self.linked_seq(c) >= *seq);
            done.then_some(*k)
        };
        let ready: Vec<ChainKey> = self.leave_waits.iter().filter_map(ready).collect();
        for k in ready {
            self.leave_waits.remove(&k);
            self.repredict(k);
        }
    }

    /// Entry `id` of chain `key` is linked and stamped below its chain's high: void, never served.
    fn void_back_stamped(&mut self, key: ChainKey, id: EntryRef, e: &SignedEntry) {
        let reason = pe_seams::agree::VoidReason::BackStamped;
        self.void_seqs.entry(key.chain).or_default().insert(e.entry.seq);
        if self.void_reasons.insert(id, (e.entry.stamp, reason)).is_none() {
            // (M2 F6) Decided at link, in chain order, the same on every member; until step 4 reshapes the
            // event, its `cut` names the entry's own frame (no final cut decides it any more).
            let cut = CutRef { line: self.cfg.line, height: 0, frame: e.entry.stamp };
            self.events.push(AgreeEvent::Voided { entry: id, author: e.entry.author, reason, cut });
        }
    }

    /// Entry `id` of chain `key` is linked and takes effect at its stamp: the frame to build again, or `None` while it is
    /// held back.
    fn put_in_effect(&mut self, key: ChainKey, id: EntryRef, e: SignedEntry) -> Option<Frame> {
        // Served again after a fork's choice moved back to its branch: no longer void.
        if matches!(self.void_reasons.get(&id), Some((_, pe_seams::agree::VoidReason::Fork))) {
            self.void_reasons.remove(&id);
        }
        // (Regions, step 4) Linked, and without effect until all that its author did apart from here goes in at once.
        if self.hold_back(&key, id, &e) {
            return None;
        }
        // (Stamp-ahead item) Stamped past this member's reach: linked (its back-stamped successors void as in
        // `repredict`, alike at every member), but held back from effect until the present comes within reach.
        if e.entry.stamp > self.reach() {
            self.hold_ahead(key, &e);
            return None;
        }
        // (M2 F5 D) Below the base: this replica can't apply it; pe-app fetches history. Once per chain and lower
        // stamp; the entry stays predicted, so after a re-base below it it is served at its stamp.
        if let Some(b) = self.base
            && e.entry.stamp < b
            && self.is_for_all(&e)
            && self.below_base.get(&key).is_none_or(|low| e.entry.stamp < *low)
            && !self.never_counted.contains(&id)
        {
            self.below_base.insert(key, e.entry.stamp);
            self.events.push(AgreeEvent::BelowBase { at: e.entry.stamp, author: key.author, chain: key.chain });
        }
        // At any stamp: one below the final frame is pending, and applied at its stamp (S2 v1.15).
        let at = e.entry.stamp;
        self.predicted.entry(at).or_default().push((id, e));
        Some(at)
    }

    // ---- finality ----

    /// (M2 F6, site 4; replaces S3 v1.20's `admitted_at` and `before_admission`) The frame `k`'s current membership
    /// opened at in the fold ([`pe_seams::Membership::opening`]): the stamp of the `Admit` that last made it a member, or
    /// of the `Return` that opened its membership again (a joiner counts in the horizon from there), else the fold's
    /// base (genesis, or this node's re-base). An `Admit` of a key already a member (a role change) opens nothing.
    fn opened_at(&self, k: &MemberKey) -> Frame {
        self.fold.opening(k).map_or(self.fold.base(), |o| o.at.0).max(self.cfg.genesis.at.frame)
    }

    /// Whether this member doesn't know yet since when each of the others is a member: it joins and has no world, or it went to
    /// another base and the entries its present set came from haven't linked again. Until then a player who left and was
    /// let in again looks like a member since the base, and what it did before it left would contradict what it announces
    /// now: an honest player was taken for a cheater and removed for good.
    pub(crate) fn membership_unknown(&self) -> bool {
        self.awaiting || self.relinking.is_some()
    }

    /// Whether `author`'s announcement, made in the game that came in at `back` (0: a member since the start), is of the
    /// membership this fold has for it. An announcement says "in the game I was let into there I sign nothing more below
    /// `next`, beyond these chains' ends", and nothing of an earlier game of the same player. Taken for one of those it is
    /// contradicted by what that game signed, and an honest player is thrown out for good. It counts if
    /// - `back` is where the membership opened here;
    /// - or no opening is known here, and `back` is 0 or below the fold's base, whose table holds it;
    /// - or `back` is an `Admit` in the fold that opened nothing, above where the membership starts here, and nothing held of
    ///   `author` lies between the two on a chain the announcement doesn't name ([`Node::played_before`]). So it is when two
    ///   admins let a player in at once, and it names the later one. Where such an entry is held, the player's leaving
    ///   is still missing here: what it says now is of a game this member doesn't know yet.
    ///
    /// Before the first base the fold tells nothing of anybody: all count, to pick a donor by, nobody is judged
    /// ([`Node::membership_unknown`]), and the base drops them. (M3 A8, 1i) Under a `Return` it is the same: a returning
    /// player's new game announces itself before everyone has folded its return, and after one that was undone (@api-eng's
    /// question, @engine-architect's rule). Two returns of one player at the same frame can't be told apart.
    fn same_membership(&self, author: &MemberKey, back: Frame, named: &[pe_seams::ChainHead]) -> bool {
        if self.awaiting {
            return true;
        }
        // The entry that opens it is here, and held back.
        if let Some(by) = self.let_in_there(author) {
            return by.values().any(|at| *at == back);
        }
        let base = self.fold.base();
        match self.fold.opening(author) {
            Some(o) if back == o.at.0 => true,
            None if back == Frame(0) || back < base => true,
            _ => {
                back > self.opened_at(author)
                    && self.fold.let_in_at(author, back) == Some(true)
                    && !self.played_before(author, back, named)
            }
        }
    }

    /// Whether `author` has acted on a chain not `named` from where its membership starts here up to `back`, by what is held
    /// and by what the trim moved to disk. A game names every chain it signs on, so all of an unnamed one is an earlier
    /// game's: for the entries on disk their highest stamp is enough.
    fn played_before(&self, author: &MemberKey, back: Frame, named: &[pe_seams::ChainHead]) -> bool {
        let start = self.opened_at(author);
        let mut chains = self.log.keys().into_iter().filter(|k| k.author == *author);
        // A chain that ends before the start is skipped unread: the log keeps a player's old ones whole.
        let ends = |key: &ChainKey| {
            let newest =
                self.by_seq.get(key).and_then(|m| m.last_key_value()).and_then(|(_, id)| self.log.get(key, id));
            newest.map(|e| e.entry.stamp)
        };
        chains.any(|key| {
            !named.iter().any(|c| c.chain == key.chain)
                && (self.log.pruned_high(&key).is_some_and(|high| high >= start)
                    || ends(&key).is_none_or(|end| end >= start)
                        && (self.log.after_by_seq(&key, 0).flat_map(|(_, es)| es))
                            .any(|e| e.entry.stamp >= start && e.entry.stamp < back))
        })
    }

    /// Takes every entry held of `author` out of memory, as the trim does with what is on disk; how many.
    #[cfg(test)]
    pub(crate) fn move_to_disk(&mut self, author: &MemberKey) -> usize {
        let keys: Vec<ChainKey> = self.log.keys().into_iter().filter(|k| k.author == *author).collect();
        let mut moved = 0;
        for key in &keys {
            let ids: Vec<EntryRef> = self.log.after_by_seq(key, 0).flat_map(|(_, es)| es).map(|e| e.id()).collect();
            moved += ids.iter().filter(|id| self.log.prune(key, id)).count();
        }
        moved
    }

    // ---- packages and merges (S3 v1.17; agreement.md 8a) ----

    /// Holds on deferred merges that lapsed at their bound before the driver released them (9.2).
    pub fn merges_lapsed(&self) -> u64 {
        self.merges_lapsed
    }

    /// Branches dropped before any check at the place of a fork already found past the refork cut-off (the copies its
    /// peers forwarded back).
    pub fn past_fork_copies(&self) -> u64 {
        self.past_fork_copies
    }

    /// Entries dropped before any check at the seq of a spilled entry that stays held (a GovOp, a head).
    pub fn kept_place_copies(&self) -> u64 {
        self.kept_place_copies
    }

    /// How many trims a history pin stopped while the kept bytes were over the cap (ruling C's report).
    pub fn pinned_over_cap(&self) -> u64 {
        self.pinned_over_cap
    }

    fn trim(&mut self) {
        // (M2 F6) Nothing is final: the served (linked) entries leave memory below the present less `keep_s`, and above
        // it while over `keep_bytes` below the replica's tail, each frame to the spill first. The chain log keeps
        // every entry (spec 5), so this bounds memory only. A silent member holds h still but not this.
        let Some(present) = self.present else { return };
        let window = (self.cfg.keep_s * self.rate_hz as f64).ceil() as u64;
        let cap = Frame(present.0.saturating_sub(window));
        let mut to = cap;
        let tail = self.keep_tail.map(|t| t.max(cap));
        if let Some(spill) = &self.spill {
            // The log covers every frame trimmed from here on, empty ones too (L2 on d8f524ae0).
            spill.borrow_mut().start(self.kept_from);
        }
        let mut stopped = None;
        loop {
            let first = self
                .final_by_frame
                .keys()
                .next()
                .copied()
                .into_iter()
                .chain(self.predicted.keys().next().copied())
                .min();
            match first {
                Some(f) if f < to => {}
                Some(f) if self.final_bytes > self.cfg.keep_bytes && tail.is_none_or(|t| f < t) => {
                    // Saturating: `f` may be an entry's stamp at `u64::MAX`, and `f` is trimmed below either way.
                    to = Frame(f.0.saturating_add(1))
                }
                _ => break,
            }
            let f = first.expect("matched above");
            if self.trim_budget == 0 {
                stopped = Some(f);
                break;
            }
            let mut v = self.final_by_frame.remove(&f).unwrap_or_default();
            v.extend(self.predicted.remove(&f).into_iter().flatten().map(|(_, e)| e));
            self.order(&mut v);
            if f >= self.started_at
                && let Some(spill) = &self.spill
            {
                // On disk before it leaves memory (P2-8): a re-run below `kept_from` reads it back.
                spill.borrow_mut().append(f, &v);
            }
            let covered = f >= self.started_at && self.spill.as_ref().is_some_and(|s| s.borrow().covers(f));
            if covered {
                self.prune_spilled(&v);
            }
            self.final_bytes = self.final_bytes.saturating_sub(v.iter().map(entry_bytes).sum());
            self.trim_budget = self.trim_budget.saturating_sub(v.len().max(1));
            self.held_at.remove(&f);
            if !covered && !v.is_empty() {
                self.hold_below(f, v);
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
            let stale: Vec<Frame> = self.view_by_frame.range(..to).map(|(f, _)| *f).collect();
            for f in stale {
                self.view_by_frame.remove(&f);
            }
            self.prune_by_seq();
            self.void_reasons.retain(|_, (stamp, _)| *stamp >= to);
        }
        self.release_log(present);
    }

    /// A range answer to `to`, asked from `from_seq`.
    fn send_range(&mut self, to: PeerId, from_seq: u64, es: Vec<SignedEntry>) {
        // An answer starting above the asked seq (this member lacks it, or pruned it as final below `kept_from`)
        // still goes: under loss the asker lacks the entries above it too. Answering only from the asked seq
        // (@engine-architect's Low on P2-2 round 4) left a member dark on a 20 % lossy link final at frame 24
        // for good (stamps.rs, seed 71) [V]. Counted, so a hole no range can fill shows in a number
        // (@fable-reviewer).
        if es.first().is_some_and(|e| e.entry.seq != from_seq) {
            self.range_above += 1;
        }
        self.send_answer(to, es);
    }

    /// Entries `to` asked for, as many of them as go in one message. They count as on their way at once: the driver says
    /// what is only after the next tick, with these among it.
    fn send_answer(&mut self, to: PeerId, es: Vec<SignedEntry>) {
        if es.is_empty() {
            return;
        }
        let bytes = Bytes::from(codec::encode(&Wire::Entries(within_msg_bytes(es))));
        if let Some(owed) = &mut self.answers_owed {
            *owed.entry(to).or_default() += bytes.len() as u64;
        }
        self.out.push(Outgoing { to, lane: Lane::Action, bytes });
    }

    /// Whether so much is on its way to `asker` already that it gets no answer now ([`ANSWERS_OWED_MOST`]).
    fn owes_enough(&self, asker: PeerId) -> bool {
        self.answers_owed.as_ref().and_then(|m| m.get(&asker)).is_some_and(|b| *b > ANSWERS_OWED_MOST)
    }

    /// The seq `asker`'s open range job on chain `key` was asked from, if one is open.
    fn range_job_from(&self, asker: PeerId, key: &ChainKey) -> Option<u64> {
        self.range_jobs.get(&asker)?.iter().find(|j| j.key == *key).map(|j| j.from_seq)
    }

    /// (The trim; log-trim-design.md 8) Opens `asker`'s range job on chain `key` from `from_seq` (at or below its
    /// floor), replacing an open one on that chain, which asked from higher up (an ask from at or above an open job's
    /// seq waits for it). `memory`: what the index holds from `from_seq` now.
    fn open_range_job(&mut self, asker: PeerId, key: ChainKey, from_seq: u64, count: usize, memory: Vec<SignedEntry>) {
        let Some(at) = self.log.low_stamp(&key, from_seq) else { return self.send_range(asker, from_seq, memory) };
        let q = self.range_jobs.entry(asker).or_default();
        q.retain(|j| j.key != key);
        let seqs = memory.iter().map(|e| e.entry.seq).collect();
        // No entry has seq 0.
        let missing = from_seq.max(1);
        q.push_back(RangeJob { key, from_seq, count, at, found: BTreeMap::new(), memory, seqs, missing });
    }

    /// (The trim; log-trim-design.md 8) Runs the open range jobs within the tick's [`SPILL_FRAMES_PER_TICK`]: askers in
    /// turn from the one after the last served, [`RANGE_SLICE_FRAMES`] each, an asker's chains in turn; a whole answer
    /// goes at once. A job whose asker isn't in the present set is dropped (@fable-reviewer; @engine-architect: no
    /// honest path has a member that left ask for ranges, and this node never lists one in `former`).
    fn run_range_jobs(&mut self) {
        let members = &self.cfg.members;
        self.range_jobs.retain(|k, q| !q.is_empty() && members.contains(k));
        while self.spill_frames_tick < SPILL_FRAMES_PER_TICK && !self.range_jobs.is_empty() {
            // One with enough on its way waits: its answer is read once there is room.
            let mut askers: Vec<PeerId> = self.range_jobs.keys().copied().filter(|a| !self.owes_enough(*a)).collect();
            if askers.is_empty() {
                break;
            }
            let start = self.range_turn.map_or(0, |a| askers.partition_point(|k| *k <= a));
            askers.rotate_left(start);
            for asker in askers {
                if self.spill_frames_tick >= SPILL_FRAMES_PER_TICK {
                    break;
                }
                let Some(mut job) = self.range_jobs.get_mut(&asker).and_then(|q| q.pop_front()) else { continue };
                self.range_turn = Some(asker);
                if self.step_range_job(&mut job) {
                    let (from_seq, es) = self.finish_range_job(job);
                    self.send_range(asker, from_seq, es);
                } else if let Some(q) = self.range_jobs.get_mut(&asker) {
                    q.push_back(job);
                }
                if self.range_jobs.get(&asker).is_some_and(|q| q.is_empty()) {
                    self.range_jobs.remove(&asker);
                }
            }
        }
        if !self.range_jobs.is_empty() {
            self.range_capped += 1;
        }
    }

    /// Reads up to [`RANGE_SLICE_FRAMES`] of `job`'s spill frames within the tick's budget. True once its answer is
    /// whole: `count` entries read off the spill, no seq missing at or below the floor, or the frames read up to
    /// `kept_from`. Before each frame it skips to the lowest stamp the first missing seq can carry
    /// ([`ChainLog::low_stamp`]), so a chain's silences cost no reads (@engine-architect's M2, neon's High 1). A seq the
    /// log doesn't have (from before a joiner's base, or gone with an old segment) is given up as soon as a later one is
    /// read, since no entry follows one stamped higher (@neon-reviewer), and frames that are gone cost no reads.
    fn step_range_job(&mut self, job: &mut RangeJob) -> bool {
        let mut read = 0;
        loop {
            if job.found.len() >= job.count {
                return true;
            }
            // (@design-reviewer's L1) The first seq still missing, from a cursor: amortized O(1) a frame.
            loop {
                if let Some((to, _)) = self.gaps.at(&job.key, job.missing) {
                    // It never was here.
                    job.missing = to + 1;
                } else if job.seqs.contains(&job.missing) {
                    job.missing += 1;
                } else {
                    break;
                }
            }
            let Some(low) = self.log.low_stamp(&job.key, job.missing) else { return true };
            job.at = self.first_on_disk(job.at.max(low), self.kept_from);
            if job.at >= self.kept_from {
                return true;
            }
            if read >= RANGE_SLICE_FRAMES || self.spill_frames_tick >= SPILL_FRAMES_PER_TICK {
                return false;
            }
            read += 1;
            self.spill_frames_tick += 1;
            let mut last = 0;
            for e in self.spilled_final(job.at).into_iter().flatten().filter(|e| ChainKey::of(e) == job.key) {
                last = last.max(e.entry.seq);
                if e.entry.seq >= job.from_seq {
                    job.seqs.insert(e.entry.seq);
                    job.found.insert((e.entry.seq, e.id()), e);
                }
            }
            // What comes before the last one here isn't at any later frame.
            job.missing = job.missing.max(last);
            job.at = Frame(job.at.0.saturating_add(1));
        }
    }

    /// The first frame from `from` on, and below `to`, that the log on disk covers; `to` if none is. It covers every frame
    /// from its lowest one up.
    fn first_on_disk(&self, from: Frame, to: Frame) -> Frame {
        let (mut lo, mut hi) = (from.0, to.0.max(from.0));
        if self.log_covers(from) {
            return from;
        }
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.log_covers(Frame(mid)) { hi = mid } else { lo = mid + 1 }
        }
        Frame(lo)
    }

    /// A whole range job's answer, as (asked seq, entries): what it read merged with its memory, deduplicated by id,
    /// in seq order, at most `count`.
    fn finish_range_job(&self, job: RangeJob) -> (u64, Vec<SignedEntry>) {
        let RangeJob { key, from_seq, count, mut found, memory, .. } = job;
        for e in memory {
            found.insert((e.entry.seq, e.id()), e);
        }
        // One entry a seq, the linked one: a seq the index holds wins over a spilled copy of another branch.
        let mut out: Vec<SignedEntry> = Vec::new();
        for ((seq, _), e) in found {
            if out.last().is_some_and(|l| l.entry.seq == seq) {
                let linked = self.by_seq.get(&key).and_then(|m| m.get(&seq)).copied();
                if linked == Some(e.id())
                    && let Some(l) = out.last_mut()
                {
                    *l = e;
                }
                continue;
            }
            out.push(e);
            if out.len() >= count {
                break;
            }
        }
        (from_seq, out)
    }

    /// (The trim; agreement.md 5, the coordinator's ruling on log-trim section 4) Two different entries at one (chain,
    /// seq) at or below this member's floor, in one message, both signed by their author: its equivocation, proven by
    /// the message alone, since the log no longer holds the branch it linked there. Neither is kept (both are below the
    /// floor). A lone copy there is only dropped and counted, at intake. Raised, not forwarded: a member that still
    /// held the linked entry forwarded the pair when it found the fork ([`Node::found_fork`]), and one that holds the
    /// proof alone acts on it through the split rule (@fable-reviewer).
    fn equivocation_below_floor(&mut self, es: &[SignedEntry], from: PeerId, at: HostTime) {
        let below = es.iter().filter(|e| {
            let author = e.entry.author;
            self.below_floor(&ChainKey::of(e), e.entry.seq)
                && self.kept.contains(&author)
                && !self.former.contains(&author)
        });
        let mut by_place: BTreeMap<(ChainKey, u64), BTreeMap<EntryRef, &SignedEntry>> = BTreeMap::new();
        for e in below {
            by_place.entry((ChainKey::of(e), e.entry.seq)).or_default().insert(e.id(), e);
        }
        // (@neon-reviewer's Medium 6) One place a message, its copies checked under the sender's verify budget, at most
        // EQUIVOCATION_CHECKS of them. The proof is two distinct copies that each pass every check (shape, line,
        // signature: @fable-reviewer), so a forged copy beside them neither makes nor hides one.
        let Some(((key, seq), copies)) = by_place.into_iter().find(|(_, c)| c.len() >= 2) else { return };
        let mut valid = 0;
        for e in copies.into_values().take(EQUIVOCATION_CHECKS) {
            if !self.may_verify(from, key.author, false, at) {
                return;
            }
            if self.log.check(e, self.verifier.as_ref()).is_ok() {
                valid += 1;
            }
            if valid == 2 {
                self.events.push(AgreeEvent::Equivocation { author: key.author, chain: key.chain, seq });
                return;
            }
        }
    }

    /// Tests: this member's `keep_s` and `keep_bytes` (the trim's rows: members keeping different amounts).
    #[cfg(test)]
    pub(crate) fn set_keep_for_test(&mut self, keep_s: f64, keep_bytes: usize) {
        self.cfg.keep_s = keep_s;
        self.cfg.keep_bytes = keep_bytes;
    }

    /// Tests: this member's `keep_s` and `merge_window_s` (what the log on disk is kept for).
    #[cfg(test)]
    pub(crate) fn set_log_for_test(&mut self, keep_s: f64, merge_window_s: f64) {
        self.cfg.keep_s = keep_s;
        self.cfg.merge_window_s = merge_window_s;
    }

    /// Tests: put a checked entry in its author's deferred queue, as an arrival over the author's budget waits there.
    #[cfg(test)]
    pub(crate) fn defer_for_test(&mut self, e: SignedEntry, from: PeerId, at: HostTime) {
        let _ = self.defer(e, from, at);
    }

    /// Tests: whether `e` is on its chain's linked path ([`Node::on_linked_path`]).
    #[cfg(test)]
    pub(crate) fn is_on_linked_path(&self, e: &SignedEntry) -> bool {
        self.on_linked_path(e)
    }

    /// Tests: chain `key`'s floor in the log (the trim).
    #[cfg(test)]
    pub(crate) fn chain_floor(&self, key: &ChainKey) -> u64 {
        self.log.floor(key)
    }

    /// Whether entry `id` (chain `key`, `seq`) is held, or was pruned with its chain's prefix (the trim): an entry at
    /// or below the floor is a copy or a fork, so intake doesn't charge its author's budget for it, and nothing fetches
    /// it.
    fn known(&self, key: &ChainKey, id: &EntryRef, seq: u64) -> bool {
        self.by_ref.contains_key(id) || self.below_floor(key, seq)
    }

    /// (M3 A8, 1c-4; found by @world-chunks) What a base ahead covers leaves memory, on disk as it is by now: the linked
    /// entries stamped below its frame, under its chains' heads. The trim goes by the prediction, which the re-base starts
    /// again from the base, so it would never see them, and each world taken would leave up to `keep_s` of everyone's
    /// entries in memory for good. What the base lacks stays: it links again. Not of the chains in `left`: what was linked of
    /// those has gone already, and what is held at its places is the other branch ([`Node::leave_branches`]).
    fn prune_below(&mut self, base: &Cut, left: &BTreeMap<ChainKey, u64>) {
        let heads: BTreeMap<ChainKey, u64> =
            base.heads.iter().map(|h| (ChainKey { author: h.author, chain: h.chain }, h.seq)).collect();
        let Some(spill) = &self.spill else { return };
        let on_disk = |f: &Frame| spill.borrow().covers(*f);
        let covered: Vec<Frame> = self.predicted.range(..base.at.frame).map(|(f, _)| *f).filter(on_disk).collect();
        for f in covered {
            let under = |e: &&SignedEntry| {
                let key = ChainKey::of(e);
                !left.contains_key(&key) && heads.get(&key).is_some_and(|seq| e.entry.seq < *seq)
            };
            let v: Vec<SignedEntry> = self.predicted[&f].iter().map(|(_, e)| e).filter(under).cloned().collect();
            self.prune_spilled(&v);
        }
    }

    /// (The trim; agreement.md 5, docs: world-chunks/log-trim-design.md) Frame `v`'s linked entries, just appended to
    /// the spill: they leave memory (the chain log and the per-entry indexes) as they reach the disk, except a chain's
    /// linked head (the next entry links to it, `h` reads its stamp) and membership entries (the fold below `kept_from`
    /// reads them through [`Node::on_linked_path`]). Called only for a frame the spill covers.
    fn prune_spilled(&mut self, v: &[SignedEntry]) {
        for e in v {
            let (id, key) = (e.id(), ChainKey::of(e));
            // (@neon-reviewer's High 4) The other branches at its seq go, a kept GovOp's included: final below
            // `kept_from`, the seq is past the refork cut-off, so they are never served, and the on-path GovOp is then
            // alone at its seq (`on_linked_path`'s fast path), as log-trim-design.md 2 says.
            for other in self.log.ids_at(&key, e.entry.seq).into_iter().filter(|o| *o != id) {
                self.log.remove(&key, &other);
                self.by_ref.remove(&other);
                self.arrived.remove(&other);
                if let Some(m) = self.by_seq.get_mut(&key)
                    && m.get(&e.entry.seq) == Some(&other)
                {
                    m.remove(&e.entry.seq);
                }
            }
            let head = self.pred_head.get(&key).is_some_and(|(_, h)| *h == id)
                || self.my_head.is_some_and(|(_, _, h)| h == id)
                || self.closed.iter().any(|c| c.id == id);
            if head || pe_seams::GovOp::of(e).is_some() {
                // Spilled but held: the only entry kept at its seq from now on (`kept_places`).
                self.kept_places.entry(key).or_default().insert(e.entry.seq, id);
                continue;
            }
            self.is_pruned_at(&key, e.entry.seq);
            // Nor does a world lack one that is void, stamped below its chain's highest.
            let void = self.path_high.get(&key).and_then(|m| m.get(&e.entry.seq));
            let served = self.is_served(e) && void.is_none_or(|(_, high)| *high <= e.entry.stamp);
            if !self.log.prune_as(&key, &id, served) {
                continue;
            }
            if served {
                // The last one that counts, whatever is still to be found out about those before it.
                self.served_unsure.remove(&key);
            }
            if let Some(m) = self.path_high.get_mut(&key)
                && m.get(&e.entry.seq).is_some_and(|x| x.0 == id)
            {
                m.remove(&e.entry.seq);
                // The end of what was passed over right before it has a slot too, but no entry that is pruned.
                let before = e.entry.seq.saturating_sub(1);
                if self.gaps.at(&key, before).is_some() {
                    m.remove(&before);
                }
            }
            self.by_ref.remove(&id);
            self.arrived.remove(&id);
            if let Some(m) = self.by_seq.get_mut(&key)
                && m.get(&e.entry.seq) == Some(&id)
            {
                m.remove(&e.entry.seq);
            }
        }
        self.by_seq.retain(|_, m| !m.is_empty());
        // A past-cutoff fork's place at or below its chain's floor: the floor check drops its copies from now on.
        let log = &self.log;
        self.past_forks.retain(|key, q| {
            let floor = log.floor(key);
            q.retain(|seq| *seq > floor);
            !q.is_empty()
        });
        // A kept entry's place the floor has passed: the floor check drops what arrives there from now on. Anything else
        // still held there goes now (the backstop, behind the drops at intake and at the deferred queue's admission), so
        // the kept entry is alone at its seq.
        let mut passed: Vec<(ChainKey, u64, EntryRef)> = Vec::new();
        for (key, q) in &self.kept_places {
            let floor = self.log.floor(key);
            passed.extend(q.range(..=floor).map(|(seq, id)| (*key, *seq, *id)));
        }
        for (key, seq, kept) in passed {
            for other in self.log.ids_at(&key, seq).into_iter().filter(|o| *o != kept) {
                self.log.remove(&key, &other);
                self.by_ref.remove(&other);
                self.arrived.remove(&other);
                if let Some(m) = self.by_seq.get_mut(&key)
                    && m.get(&seq) == Some(&other)
                {
                    m.remove(&seq);
                }
            }
            if let Some(q) = self.kept_places.get_mut(&key) {
                q.remove(&seq);
                if q.is_empty() {
                    self.kept_places.remove(&key);
                }
            }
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
        // (M3 A8, 1d) What the members did since the base, at the backlog's rate.
        let ns = p.0.saturating_sub(e.0).saturating_mul(1_000_000_000) / u64::from(self.rate_hz.max(1));
        let others: Vec<MemberKey> = self.cfg.members.iter().filter(|m| **m != self.me).copied().collect();
        for m in others {
            let mark = self.outage_mark.entry(m).or_insert(p);
            *mark = (*mark).max(p);
            self.grant_fast_checks(m, i64::try_from(ns).unwrap_or(i64::MAX));
        }
    }

    /// (Case 27) Once, after a start somebody gave this member, where only parts are sent. Whoever gave it may have known a
    /// player far away only up to long before it, so a newcomer lacks minutes of what that one did, and states nothing
    /// before it has it: 23 s at the rate at which anybody may act. So what is stamped before now is a backlog, as after an
    /// outage, and each may have as much of it let in at once as they can have done since the world began.
    fn let_in_the_old(&mut self) {
        let Some(p) = self.present.filter(|_| self.old_due) else { return };
        self.old_due = false;
        if !self.is_newcomer() {
            return;
        }
        let all = self.cfg.rate_budget(self.rate_hz).per_s * p.0 as f64 / f64::from(self.rate_hz.max(1));
        let others: Vec<MemberKey> = self.cfg.members.iter().filter(|m| **m != self.me).copied().collect();
        for m in others {
            let mark = self.outage_mark.entry(m).or_insert(p);
            *mark = (*mark).max(p);
            self.set_outage_allow(m, all as u64);
        }
    }

    /// (`1343p4`) This member came to where `of` is and asked for `most` of their entries stamped in these frames ([`pe_seams::told::Carries::let_in_soon`]). At the rate at which anybody may act they took 8 s while `of` went on
    /// acting, and were seen late for as long. So they are a backlog, as after an outage: as many as were asked for, on top of what is still open of an earlier ask, but never more than `of` may have made meanwhile.
    fn let_in_soon(&mut self, of: &MemberKey, most: u64, (from, to): (Frame, Frame)) {
        let Some(p) = self.present.filter(|_| *of != self.me) else { return };
        let b = self.cfg.rate_budget(self.rate_hz);
        let frames = to.min(p).0.saturating_sub(from.0);
        let made = (b.per_s * frames as f64 / f64::from(self.rate_hz.max(1))).ceil() as u64 + u64::from(b.burst);
        let mark = self.outage_mark.entry(*of).or_insert(to.min(p));
        *mark = (*mark).max(to.min(p));
        let open = self.outage_allow.get(of).copied().unwrap_or(0);
        self.set_outage_allow(*of, open.saturating_add(most).min(made));
    }

    /// This member's stepped frame as `Progress` reports it: the driver's, or the present if the driver never says.
    fn own_stepped(&self) -> Option<Frame> {
        self.stepped.or(self.present)
    }

    /// (v0.1.3 P2-3) The lowest frame this member will stamp an entry at from now on: its current chain's last stamp, or
    /// the frame after a closed one's (M3 A8, 1c-2: at one frame, entries apply in the order of their chains' ids), or the
    /// highest frame its driver said it stepped to (S3 v1.22: the driver never stamps below that), or its admission
    /// frame (the line's first frame if it has none), or the highest it has announced (`announced_next`: the admission
    /// floor can go back at a re-base). Never back.
    pub(crate) fn own_next(&self) -> Frame {
        let last = self.my_head.and_then(|(k, _, id)| self.log.get(&k, &id)).map(|e| e.entry.stamp);
        let closed = self.closed.last().map(|c| Frame(c.stamp.0.saturating_add(1)));
        let floor = self.opened_at(&self.me).max(self.announced_next.get());
        [last, closed, self.stepped].into_iter().flatten().fold(floor, Frame::max)
    }

    /// (v0.1.3 P2-3) This member's head announcement, signed now.
    fn own_heads(&self) -> codec::Heads {
        let mut chains: Vec<pe_seams::ChainHead> = self
            .pred_head
            .iter()
            .filter(|(k, _)| k.author == self.me)
            .map(|(k, (seq, id))| pe_seams::ChainHead { chain: k.chain, author: self.me, seq: *seq, entry: *id })
            .collect();
        // Its chains' heads as signed (@engine-architect's L1), the current one's and those it closed: never below an
        // entry this member stamped, or a receiver held through a lower head would let its horizon pass entries stamped
        // below `next`, and one that holds such an entry would take the promise for broken.
        for (k, seq, id) in self.closed.iter().map(|c| (c.key, c.seq, c.id)).chain(self.my_head) {
            match chains.iter_mut().find(|c| c.chain == k.chain) {
                Some(c) if c.seq < seq => (c.seq, c.entry) = (seq, id),
                Some(_) => {}
                None => chains.push(pe_seams::ChainHead { chain: k.chain, author: self.me, seq, entry: id }),
            }
        }
        // The current chain first, then those closed since it became a member, which fit ([`Agreement::start_chain`]); then
        // the longest of any from before, whose entries the promise doesn't cover.
        let cur = self.my_head.map(|(k, _, _)| k.chain);
        let closed = |c: &pe_seams::ChainHead| self.closed.iter().any(|x| x.key.chain == c.chain);
        chains.sort_by_key(|c| (Some(c.chain) != cur, !closed(c), std::cmp::Reverse(c.seq)));
        chains.truncate(codec::MAX_ANN_CHAINS);
        chains.sort();
        let next = self.own_next();
        self.announced_next.set(next);
        let back = self.own_back();
        let mut h = codec::Heads { author: self.me, next, back, chains, sig: pe_seams::Signature([0; 64]) };
        h.sig = self.signer.sign(&codec::heads_signing_bytes(self.cfg.line, &h));
        h
    }

    /// (M2 F5 B; design note 6.1 step 2) The signed head announcements this member can pass to a joiner, to pick its
    /// donor by ([`crate::donor`]): each other member's latest, as its author signed it, and this member's own, signed
    /// now. A joiner isn't a member, so no announcement reaches it otherwise.
    pub fn announcements(&self) -> Vec<codec::Heads> {
        let mut all: Vec<codec::Heads> = self.announced.keys().filter_map(|author| self.newest_heads(author)).collect();
        all.push(self.own_heads());
        all
    }

    /// (v0.1.3 P2-3) Send this member's head announcement: to `to`, or to every other member (the timer's).
    fn send_heads(&mut self, to: Option<MemberKey>) {
        let heads = self.own_heads();
        let next = heads.next;
        let mut all = vec![Wire::Heads(heads)];
        // (Regions, step 5) How many entries each of them was sent, as of the same moment.
        if self.stating.is_some() {
            all.push(Wire::Counts(self.own_counts(next)));
        }
        if to.is_none() {
            self.heads_sent = Some(self.now.0);
        }
        for w in all {
            match to {
                Some(m) => {
                    let bytes = Bytes::from(codec::encode(&w));
                    self.out.push(Outgoing { to: m, lane: Lane::Protocol, bytes });
                }
                None => self.send_all(Lane::Protocol, &w, &[]),
            }
        }
    }

    /// (v0.1.3 P2-3) A head announcement: only from its author, a member, signed, and never behind the author's last
    /// (its next-stamp frame never goes back). Its heads count as known seqs for the range refetch, so a lost tail is
    /// fetched and asked again until it fills; with them held, the author's chains no longer hold the horizon below
    /// its next-stamp frame.
    /// (M2 F6) A fork of `author`'s chain `key` at `seq`, after `prev`: record it, send its branches to every other
    /// member, and take the fork rule's choice. The branches go to every other member because a member that holds one
    /// only never learns of the other otherwise (cuts naming heads forced it before F6), and the fork rule then picks
    /// differently on the two, which serve different sets for good (@harness-eng's hostile row). Both are the author's
    /// own signatures, so this is its proof as well. Bounded so a fork crosses each link a bounded number of times
    /// (@engine-architect's M2 on b8d714418): the first two branches once, when the fork is found (`new` the entry just
    /// taken in that made it a fork, or `None` when its predecessor came last: then the two lowest ids), and after that
    /// a new branch only when it becomes the rule's choice (the lowest id), the only one a member still needs. pe-log
    /// keeps every branch; the author's check budget bounds how many arrive.
    fn found_fork(
        &mut self,
        author: MemberKey,
        key: ChainKey,
        prev: Option<EntryRef>,
        seq: u64,
        new: Option<EntryRef>,
    ) {
        let branches: Vec<SignedEntry> = self.log.next_at(&key, seq, prev).into_iter().cloned().collect();
        // (The trim; the coordinator's ruling) Past the refork cut-off the fork is raised and its pair forwarded once
        // (below), and the copies are dropped, never kept: a later re-base would otherwise relink through the lowest
        // id (`next_of`) and refork after all. (@neon-reviewer's High) Once: the place is remembered, and a branch
        // taken in there again is only dropped. A second line: intake and the deferred queue's admission already drop
        // such a branch (`drop_at_remembered_place`), so no caller reaches that arm today (@fable-reviewer).
        let past = self.past_refork_cutoff(&key, seq);
        let ids: Vec<EntryRef> = branches.iter().map(|b| b.id()).collect();
        let first = !past || self.past_forks.entry(key).or_default().insert(seq);
        if first {
            self.events.push(AgreeEvent::Equivocation { author, chain: key.chain, seq });
        }
        let send: Vec<SignedEntry> = match new {
            Some(id) if branches.len() > 2 => branches.into_iter().take(1).filter(|w| w.id() == id).collect(),
            _ => branches.into_iter().take(2).collect(),
        };
        #[cfg(test)]
        if first {
            self.forks_forwarded += send.len() as u64;
        }
        if first && !send.is_empty() {
            self.send_all(Lane::Action, &Wire::Entries(send), &[]);
        }
        if past {
            let linked = self.linked_at(&key, seq).map(|(id, _)| id).or_else(|| self.head_at(&key, seq));
            for id in ids.into_iter().filter(|id| Some(*id) != linked) {
                self.drop_held(&key, seq, &id);
            }
            return;
        }
        self.refork(key, prev, seq);
    }

    /// Lets go of entry `id` at chain `key`'s `seq`, a branch that isn't followed: out of the log and every index. Another
    /// entry held at that seq takes its place there.
    fn drop_held(&mut self, key: &ChainKey, seq: u64, id: &EntryRef) {
        self.log.remove(key, id);
        self.by_ref.remove(id);
        self.arrived.remove(id);
        let other = self.log.ids_at(key, seq).into_iter().min();
        if let Some(m) = self.by_seq.get_mut(key).filter(|m| m.get(&seq) == Some(id)) {
            match other {
                Some(other) => drop(m.insert(seq, other)),
                None => drop(m.remove(&seq)),
            }
        }
    }

    /// (The trim; @design-reviewer's and @engine-architect's High on the delta) Whether branches at chain `key`'s `seq`
    /// after `prev` can be a fork: `prev` is held (main's rule, `next_of`), or it is the linked entry at the floor and
    /// `seq` the floor's next. Two entries sharing a predecessor nobody holds are no fork: as a fork they would void
    /// the chain's real entry at `seq`, and differently by `keep_s`.
    fn fork_prev_known(&self, key: &ChainKey, prev: Option<EntryRef>, seq: u64) -> bool {
        match prev {
            None => seq == 1,
            Some(p) => {
                self.log.get(key, &p).is_some()
                    || (self.log.floor_id(key) == Some(p) && seq.checked_sub(1) == Some(self.log.floor(key)))
                    // Passed over, and named by an entry after it.
                    || self.gaps.ending(key, seq.saturating_sub(1), &p).is_some()
            }
        }
    }

    /// (The off-path-predecessor item) Whether `prev` is the entry chain `key`'s prediction links at `seq - 1` (the
    /// chain's start for seq 1), or the linked entry pruned at the floor with `seq` the floor's next
    /// ([`ChainLog::floor_id`]).
    fn prev_on_path(&self, key: &ChainKey, prev: Option<EntryRef>, seq: u64) -> bool {
        match prev {
            None => seq == 1,
            Some(p) => {
                (self.log.floor_id(key) == Some(p) && seq.checked_sub(1) == Some(self.log.floor(key)))
                    || seq.checked_sub(1).and_then(|s| self.linked_at(key, s)).is_some_and(|(id, _)| id == p)
            }
        }
    }

    /// (The trim; the coordinator's ruling on log-trim section 4) Whether a fork at chain `key`'s `seq` is past the
    /// refork cut-off: at or below the chain's floor (pruned), or its linked entry stamped below the later of (present
    /// less [`REFORK_WINDOW_S`]) and this member's kept frame. Two members' cut-offs differ by their presents, and for
    /// one that started from a world, joining or by a take (nothing below its base reforks);
    /// a copy on the boundary may split them, and the ladder cures it. (`keep_bytes` moves no kept frame since F6: nothing adds to `final_bytes`.)
    fn past_refork_cutoff(&self, key: &ChainKey, seq: u64) -> bool {
        if self.below_floor(key, seq) {
            return true;
        }
        let window = (REFORK_WINDOW_S * self.rate_hz as f64).ceil() as u64;
        let cutoff = self.present.map_or(Frame(0), |p| Frame(p.0.saturating_sub(window))).max(self.kept_from);
        // (M3 A8, 1c-4; @engine-architect) What lies below the base is the world's, whatever memory still holds.
        let cutoff = cutoff.max(self.base.unwrap_or(Frame(0)));
        match self.linked_at(key, seq) {
            Some((_, stamp)) => stamp < cutoff,
            // At or below the linked head but not held (a joiner's history below its base): nothing to refork against.
            // Not where it was only passed over.
            None => self.pred_head.get(key).is_some_and(|(high, _)| *high >= seq) && self.gaps.at(key, seq).is_none(),
        }
    }

    /// The entry chain `key`'s prediction links at `seq`, and its stamp: walked back from the linked head.
    fn linked_at(&self, key: &ChainKey, seq: u64) -> Option<(EntryRef, Frame)> {
        let (mut at, mut id) = self.pred_head.get(key).copied()?;
        if at < seq {
            return None;
        }
        loop {
            if let Some(s) = self.gaps.ending(key, at, &id) {
                if at == seq {
                    return Some((id, s.until().or_else(|| self.pred_high.get(key).copied())?));
                }
                if s.from > seq {
                    (at, id) = (s.from - 1, s.prev);
                    continue;
                }
                return None;
            }
            let e = self.log.get(key, &id)?;
            if e.entry.seq == seq {
                return Some((id, e.entry.stamp));
            }
            (at, id) = (e.entry.seq.checked_sub(1)?, e.entry.prev?);
        }
    }

    fn take_heads(&mut self, from: PeerId, h: codec::Heads, at: HostTime) -> Result<(), Fault> {
        if self.relaying.is_some() {
            let detail = "a head announcement inside a relayed batch".to_string();
            return Err(self.fault(from, Some(h.author), FaultKind::Protocol, detail));
        }
        // (Dead-pair item, @engine-architect's ruling) A copy another member forwards (the author's link to this one is
        // dead, and this one asked it for a relay) is taken like the author's own, but only if it moves the author's
        // next-stamp frame forward. The signature stops a forged one and the never-back check a rewound one; requiring
        // a step forward stops a forwarder replaying the last one to keep a gone author looking current. A forwarder
        // can only delay an announcement, as a slow link can.
        let forwarded = h.author != from;
        if h.author == self.me || !self.knows_of(&h.author) {
            return Ok(());
        }
        // (M3 A8, 1i; @engine-architect) Another game's of the author's than the one that is a member here: ignored, before
        // it can stand in for that one's, be passed on, or count as a sign of its life. The one held names the ends of the
        // chains it knew, which tell this member what it lacks.
        if !self.same_membership(&h.author, h.back, &h.chains) {
            return Ok(());
        }
        // (M2 F6) An announcement held from before the author's current admission is dropped, so the never-back
        // check below doesn't hold a re-admitted author to its old next-stamp frame.
        let opened = self.opened_at(&h.author);
        if self.announced_opened.get(&h.author).is_some_and(|f| *f != opened) {
            self.forget_announcement(&h.author);
        }
        // An announcement from below the author's current admission says nothing of it: its Node stamps nothing below its
        // admission frame (`own_next`). One of an older membership is ignored above already (@neon-reviewer's replay).
        if h.next < opened.max(h.back) {
            return Ok(());
        }
        if let Some((next, _, when)) = self.announced.get(&h.author)
            && (h.next < *next || (forwarded && h.next == *next) || at.0.saturating_sub(when.0) < HEADS_MIN_NS)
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
        let author = h.author;
        if forwarded {
            // A life sign of its author's (join alignment A2/A3): it signed a frame newer than any taken here.
            self.last_heard.insert(author, at);
        } else if let Some(subs) = self.relay_subs.get(&author).filter(|s| !s.is_empty()) {
            // Taken first-hand: on to the members this one relays the author for, as its entries go
            // ([`Node::relay_entry`]). Only first-hand copies go on, so a copy is forwarded at most once. In either
            // relay mode: the setting is local, and only a requester's ask puts it in `relay_subs` (@engine-architect's
            // Low).
            let b = Bytes::from(codec::encode(&Wire::Heads(h.clone())));
            for c in subs.iter().filter(|c| **c != from) {
                self.out.push(Outgoing { to: *c, lane: Lane::Protocol, bytes: b.clone() });
            }
        }
        if let Some(was) = self.newest_heads(&author) {
            // One of another game of theirs says nothing of this one.
            let lacks = was.back == h.back && self.lacks_one_of(&h.chains);
            self.older.replaced(was, &h.chains, lacks);
        }
        self.announced_sigs.insert(h.author, (h.back, h.sig));
        self.announced.insert(h.author, (h.next, h.chains, at));
        self.announced_opened.insert(author, opened);
        self.check_promise(author, None);
        Ok(())
    }

    /// (M2 F6, @engine-architect's (a)) Whether `author`'s announcement is contradicted by an entry this member holds:
    /// an announcement promises "nothing more of mine below `next`", so an entry beyond a named chain's head, or on a
    /// chain it didn't name, stamped below its next-stamp frame breaks it (@engine-architect on the back-dated
    /// scenario). Promises are per admission: only entries stamped at or above the author's current admission count,
    /// judged only by an announcement taken in under it (a kick and a new `Admit` is a fresh promise). That makes the
    /// unnamed-chain rule safe with no count: a Node starts only at genesis or behind a new `Admit`, and an honest author
    /// names every chain it signed on since: its current one and each it closed (M3 A8, 1c-2: it starts no other once an
    /// announcement would be full, [`Agreement::start_chain`]); its older chains' entries are all below the admission. Fake
    /// named chains hide nothing. An entry that comes in is held against the announcements before the newest too, as long as they are
    /// kept ([`promises`]). (M3 A8, 1i) A `Return` is a fresh promise in the same way. A new game's announcements name no
    /// chain of the old one's, so they count only where that game is the author's membership ([`Node::same_membership`]),
    /// and they say nothing about what is stamped below the admission they name ([`codec::Heads::back`]): this member may
    /// not know yet that the author left in between. (So a player whom an admin admits once more in play could name that
    /// `Admit`, and what it back-dates to before it is no proof then.) `only`: check just that entry (one just taken in); else
    /// every held entry of the current admission. Raises [`AgreeEvent::BrokenPromise`] once per author and admission, and again for an entry
    /// of it stamped lower than any reported (a relayed proof may name a higher entry than one that arrives later, and
    /// the record keeps the lowest frame the breach reaches).
    ///
    /// Nobody is judged before the membership is known ([`Node::membership_unknown`]). What was taken in meanwhile is held, and
    /// the author's next announcement is checked against it.
    fn check_promise(&mut self, author: MemberKey, only: Option<&SignedEntry>) {
        if author == self.me {
            return;
        }
        let back = self.announced_sigs.get(&author).map_or(Frame(0), |(back, _)| *back);
        // What came in now shows that the announcement held is of a game this member doesn't know yet
        // ([`Node::same_membership`]): it goes, whichever of the two came first.
        if let Some(e) = only.filter(|e| e.entry.stamp < back)
            && e.entry.stamp >= self.opened_at(&author)
            && !self.awaiting
            && (self.announced.get(&author)).is_some_and(|(_, cs, _)| cs.iter().all(|c| c.chain != e.entry.chain))
        {
            self.forget_announcement(&author);
            return;
        }
        if self.membership_unknown() {
            return;
        }
        // Breakers are rare, so reading the admission for each of their entries is cheap.
        let mut below = None;
        if let Some((f, low)) = self.broken_promises.get(&author).copied()
            && f == self.opened_at(&author)
        {
            if only.is_none() {
                return;
            }
            below = Some(low);
        }
        let Some((next, cs, _)) = self.announced.get(&author) else { return };
        let next = *next;
        // An entry that came in while the membership wasn't known yet is held against the newest alone, once it is.
        let mut by_older = None;
        let named = |chain: &ChainId| cs.iter().find(|c| c.chain == *chain).map(|c| c.seq);
        let found = match only {
            // Every entry taken in passes here, so the admission is read only for a candidate.
            Some(e) => {
                let lower = below.is_none_or(|low| e.entry.stamp < low);
                let breaks = promises::denies(next, cs, e) && e.entry.stamp >= self.opened_at(&author).max(back);
                if lower && !breaks && self.older.has(&author) {
                    by_older = self.older.denies(e, self.opened_at(&author)).cloned();
                }
                (lower && (breaks || by_older.is_some())).then(|| e.clone())
            }
            // Once per announcement (at most every `HEADS_MIN_NS`). A chain whose newest entry is below the
            // admission is skipped unread (@engine-architect's perf Low on cf8c224fb): the log keeps a departed
            // author's old chains, and none of their entries can count.
            None => {
                let opened = self.opened_at(&author).max(back);
                let mut found = None;
                for key in self.log.keys().into_iter().filter(|k| k.author == author) {
                    let from = named(&key.chain).unwrap_or(0);
                    let newest = (self.by_seq.get(&key).and_then(|m| m.last_key_value()))
                        .and_then(|(_, id)| self.log.get(&key, id))
                        .map(|e| e.entry.stamp);
                    if named(&key.chain).is_none() && newest.is_some_and(|st| st < opened) {
                        continue;
                    }
                    let mut es = self.log.after_by_seq(&key, from).flat_map(|(_, es)| es);
                    if let Some(e) = es.find(|e| e.entry.stamp < next && e.entry.stamp >= opened) {
                        found = Some(e.clone());
                        break;
                    }
                }
                found
            }
        };
        let Some(e) = found else { return };
        let opened = self.opened_at(&author);
        if self.announced_opened.get(&author) != Some(&opened) {
            // An announcement from before the key's current admission judges none of its entries.
            self.forget_announcement(&author);
            return;
        }
        self.broken_promises.insert(author, (opened, e.entry.stamp));
        let (chain, seq, stamp) = (e.entry.chain, e.entry.seq, e.entry.stamp);
        let next = by_older.as_ref().map_or(next, |h| h.next);
        self.events.push(AgreeEvent::BrokenPromise { author, chain, seq, stamp, next });
        // (The coordinator's ruling) The proof goes to every other member, so each raises the same misbehaviour.
        if let Some(heads) = by_older.or_else(|| self.newest_heads(&author)) {
            self.send_all(Lane::Protocol, &Wire::PromiseProof { heads, entry: e }, &[]);
        }
    }

    /// (M2 F6, the coordinator's ruling on the hole scenario) A relayed proof of a broken stamping promise: both
    /// signatures the author's, the entry its own, and the entry contradicting the announcement as
    /// [`Node::check_promise`] judges it. A valid one raises the same `BrokenPromise` here, goes on once to every other
    /// member, and its entry is taken in like any other (it is served, as ruled). A bad signature is the relayer's
    /// fault. A proof that doesn't contradict proves nothing, since an honest relayer may judge under an admission this
    /// member hasn't folded yet; its entry is taken in all the same.
    ///
    /// An announcement names the game it was made in, so one of another game's of the author's proves nothing here
    /// ([`Node::same_membership`]), and one of the present game's proves nothing about what came before it. For a key with
    /// an opening `Admit` in the fold, a relayed proof still counts only for an entry stamped at least the frame tolerance
    /// above that admission, from when announcements named none. This member's own detection isn't bound so.
    fn take_promise_proof(
        &mut self,
        from: PeerId,
        heads: codec::Heads,
        e: SignedEntry,
        at: HostTime,
    ) -> Result<(), Fault> {
        let author = heads.author;
        if e.entry.author != author {
            let detail = "a promise proof whose entry isn't its announcer's".to_string();
            return Err(self.fault(from, Some(author), FaultKind::Malformed, detail));
        }
        if author == self.me || !self.cfg.members.contains(&author) || self.relaying.is_some() {
            return Ok(());
        }
        // Not judged here, or not yet: the entry is taken in, and the author's next announcement is checked against it.
        if self.membership_unknown() || !self.same_membership(&author, heads.back, &heads.chains) {
            let _ = self.hold(e, from, at);
            return Ok(());
        }
        let opened = self.opened_at(&author);
        // Recorded already at this stamp or lower: the entry is still taken in, as any other.
        if self.broken_promises.get(&author).is_some_and(|(f, low)| *f == opened && *low <= e.entry.stamp) {
            let _ = self.hold(e, from, at);
            return Ok(());
        }
        let skip_sig = self.mutated(Mutation::NoSignatureCheck);
        let heads_ok = self.verifier.verify(&author, &codec::heads_signing_bytes(self.cfg.line, &heads), &heads.sig);
        if !skip_sig && !(heads_ok && e.verify(self.verifier.as_ref())) {
            return Err(self.fault(from, Some(author), FaultKind::BadSignature, "a promise proof".into()));
        }
        let floor = match self.fold.opening(&author) {
            Some(o) if !o.by_return => Frame(opened.0.saturating_add(self.tolerance_frames())),
            _ => opened,
        }
        .max(heads.back);
        let named = heads.chains.iter().find(|c| c.chain == e.entry.chain).map(|c| c.seq);
        let st = e.entry.stamp;
        if !(named.is_none_or(|seq| e.entry.seq > seq) && st < heads.next && st >= floor) {
            let _ = self.hold(e, from, at);
            return Ok(());
        }
        self.broken_promises.insert(author, (opened, st));
        let (chain, seq, next) = (e.entry.chain, e.entry.seq, heads.next);
        self.events.push(AgreeEvent::BrokenPromise { author, chain, seq, stamp: st, next });
        self.send_all(Lane::Protocol, &Wire::PromiseProof { heads, entry: e.clone() }, &[from]);
        let _ = self.hold(e, from, at);
        Ok(())
    }

    fn forget_announcement(&mut self, author: &MemberKey) {
        self.announced.remove(author);
        self.announced_sigs.remove(author);
        self.older.forget(author);
        self.announced_opened.remove(author);
    }

    /// (M2 F1) A frame signature: only from its signer, a member of this epoch, on the signature grid within the window,
    /// within its sender's budget, and signed. A bad signature is a fault, as for a head announcement; anything else
    /// that doesn't count is ignored ([`crate::sigs`]).
    fn take_frame_sig(&mut self, from: PeerId, f: crate::sigs::FrameSig, at: HostTime) -> Result<(), Fault> {
        if f.signer != from || self.relaying.is_some() {
            let detail = "a frame signature not from its signer".to_string();
            return Err(self.fault(from, Some(f.signer), FaultKind::Protocol, detail));
        }
        if f.signer == self.me || !self.signs_at(&f.signer, f.frame) {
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

    /// Take in received entries, each until the budget is spent, and queue the rest ([`Node::queue_ingest`]). The first
    /// fault, if any, of those taken in now. An entry waits behind what waits of its own kind only, new or backlog, and a
    /// backlog takes no more than its share ([`Node::backlog_over`]).
    fn ingest(&mut self, from: PeerId, es: Vec<SignedEntry>, at: HostTime) -> Option<Fault> {
        let work = self.work_begin();
        let mut first_err = None;
        for e in es {
            let author = e.entry.author;
            let backlog = queue_of(self.ingest_chains.get(&ChainKey::of(&e)), self.missed(&e));
            let wait = if backlog {
                !self.ingest_backlog.is_empty() || self.backlog_over()
            } else {
                !self.ingest_queue.is_empty() || self.work_over()
            };
            if wait {
                self.queue_ingest((from, self.relaying, e, at), backlog);
                continue;
            }
            let one = std::time::Instant::now();
            match self.hold(e.clone(), from, at) {
                Ok(true) if from == author => self.relay_entry(e, from),
                Ok(_) => {}
                Err(f) => {
                    first_err.get_or_insert(f);
                }
            }
            self.receive_times.longest_entry = self.receive_times.longest_entry.max(nanos_since(one));
        }
        self.work_end(work);
        first_err
    }

    /// Queue an entry the budget left, behind what is new or behind the `backlog`.
    fn queue_ingest(&mut self, w: IngestWaiting, backlog: bool) {
        let key = ChainKey::of(&w.2);
        *self.queued_seqs.entry(key).or_default().entry(w.2.entry.seq).or_insert(0) += 1;
        self.ingest_chains.entry(key).or_default()[usize::from(backlog)] += 1;
        if backlog { self.ingest_backlog.push_back(w) } else { self.ingest_queue.push_back(w) }
    }

    /// The next entry of those the budget left, new or of the `backlog`.
    fn next_ingest(&mut self, backlog: bool) -> Option<IngestWaiting> {
        let w = if backlog { self.ingest_backlog.pop_front() } else { self.ingest_queue.pop_front() }?;
        let key = ChainKey::of(&w.2);
        if let Some(n) = self.ingest_chains.get_mut(&key) {
            n[usize::from(backlog)] = n[usize::from(backlog)].saturating_sub(1);
            if *n == [0, 0] {
                self.ingest_chains.remove(&key);
            }
        }
        Some(w)
    }

    /// (Row 5's tick budget) At a tick: the entries left from earlier ticks, new or of the `backlog`, in order, under what
    /// is left of the tick's budget, at least one. Their sender's faults are only counted here.
    fn drain_ingest(&mut self, backlog: bool) {
        let work = self.work_begin();
        let mut took = false;
        loop {
            if took && self.work_over() {
                break;
            }
            let Some((from, relaying, e, at)) = self.next_ingest(backlog) else { break };
            self.unqueue(&e);
            took = true;
            let author = e.entry.author;
            // As it arrived: a relayed entry's faults are its forwarder's, and it is never forwarded again.
            self.relaying = relaying;
            let one = std::time::Instant::now();
            let held = self.hold(e.clone(), from, at);
            self.relaying = None;
            if let Ok(true) = held
                && from == author
                && relaying.is_none()
            {
                self.relay_entry(e, from);
            }
            self.receive_times.longest_entry = self.receive_times.longest_entry.max(nanos_since(one));
        }
        self.work_end(work);
    }

    /// (S1 finding 3) `e` left the ingest queue: one fewer copy of its seq waits ([`Node::queued_seqs`]).
    fn unqueue(&mut self, e: &SignedEntry) {
        let key = ChainKey::of(e);
        if let Some(m) = self.queued_seqs.get_mut(&key) {
            if let Some(n) = m.get_mut(&e.entry.seq) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    m.remove(&e.entry.seq);
                }
            }
            if m.is_empty() {
                self.queued_seqs.remove(&key);
            }
        }
    }

    /// (Row 5's tick budget, tests) Entries waiting for a later tick's ingest.
    #[cfg(test)]
    pub(crate) fn ingest_queued(&self) -> usize {
        self.ingest_queue.len() + self.ingest_backlog.len()
    }

    /// (Join alignment A1) Whether an Admit message from `from`, a sender outside the kept keys, may be taken now.
    fn stranger_admit_due(&self, from: MemberKey, at: HostTime) -> bool {
        self.stranger_admits.get(&from).is_none_or(|t| at.0.saturating_sub(*t) >= STRANGER_ADMIT_NS)
    }

    /// (Join alignment A1, C4 (b)) The `Admit` naming `key` (or, M3 A8 1i, the `Return`; the same holds for it below), as
    /// an entries message to a member: the newest the fold
    /// holds that admits it (an admin's, taking effect). Failing that, every candidate: the fold's `Admit`s naming
    /// `key` and, for this node's own key, those it holds ([`Node::own_admits`]); with a table to judge by, only those
    /// whose author is an admin there, if any is (@neon-reviewer). Before its base a joiner has none (its fold is the
    /// genesis table, which may name a demoted founder and not a later admin), so it judges nothing then and sends
    /// them all. At most [`OWN_ADMITS`], newest first with any oversize one last, packed within
    /// [`ENTRIES_MSG_BYTES`], so a bloated forgery neither pushes the message past the lane's limit nor an honest
    /// `Admit` out of it (@neon-reviewer). The receiver judges what it takes.
    fn admit_message_of(&self, key: MemberKey) -> Option<(Lane, Vec<u8>)> {
        let held: Vec<(pe_seams::GovPlace, SignedEntry)> = (self.fold.ops())
            .filter(|(_, op)| {
                matches!(op, pe_seams::GovOp::Admit { key: k, .. } | pe_seams::GovOp::Return { key: k, .. } if *k == key)
            })
            .filter_map(|(p, _)| self.entry_at_place(p).map(|e| (*p, e)))
            .collect();
        // One that admits: a forged claim has an effect too, closing its author's own row.
        let admits = |(p, _): &(pe_seams::GovPlace, SignedEntry)| {
            self.fold.action_at(p).is_some_and(|(_, does)| does.opens() == Some(key))
        };
        if !self.awaiting
            && let Some((_, e)) = held.iter().rev().find(|x| admits(x))
        {
            return Some((Lane::Action, codec::encode(&Wire::Entries(vec![e.clone()]))));
        }
        let mut es: Vec<SignedEntry> = held.into_iter().map(|(_, e)| e).collect();
        if key == self.me {
            let own: Vec<SignedEntry> =
                self.own_admits.values().filter(|o| !es.iter().any(|e| e.id() == o.id())).cloned().collect();
            es.extend(own);
        }
        if !self.awaiting {
            let table = self.fold.table_at(Frame(u64::MAX));
            let admin = |e: &SignedEntry| table.get(&e.entry.author).is_some_and(|r| r & pe_seams::ROLE_ADMIN != 0);
            if es.iter().any(admin) {
                es.retain(admin);
            }
        }
        // Every candidate at or under an eighth of the cap fits together (at most OWN_ADMITS of them), so the pack only
        // ever leaves out an oversize one: an admin's normal-sized `Admit` always goes (@engine-architect).
        let big = ENTRIES_MSG_BYTES / OWN_ADMITS;
        es.sort_by_key(|e| (entry_bytes(e) > big, std::cmp::Reverse(e.entry.stamp)));
        let mut total = 0;
        let mut out = Vec::new();
        for e in es.into_iter().take(OWN_ADMITS) {
            let b = entry_bytes(&e);
            if !out.is_empty() && total + b > ENTRIES_MSG_BYTES {
                break;
            }
            total += b;
            out.push(e);
        }
        (!out.is_empty()).then(|| (Lane::Action, codec::encode(&Wire::Entries(out))))
    }

    /// (M2 F6) Whether `key`'s frame signature for `frame` counts: it is a member at that frame by the fold (a key
    /// kicked at s signs through s), or, while this node awaits its base, one of the members its welcome named.
    fn signs_at(&self, key: &MemberKey, frame: Frame) -> bool {
        if self.awaiting { self.cfg.members.contains(key) } else { self.fold.is_member_at(key, frame) }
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
        if let Some(s) = &mut self.stating {
            s.set_boot(boot);
        }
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

    /// The seq `key`'s author last announced for that chain, or named as its end in a `Leave` that waits for it (0 if
    /// none).
    fn announced_seq(&self, key: &ChainKey) -> u64 {
        self.announced
            .get(&key.author)
            .and_then(|(_, cs, _)| cs.iter().find(|c| c.chain == key.chain))
            .map(|c| c.seq)
            .max(self.leave_waits.values().flatten().filter(|(k, _)| k == key).map(|(_, seq)| *seq).max())
            .unwrap_or(0)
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
        let lateness = self.lateness_out.clone();
        let w = Wire::Progress { stepped, heads, lateness };
        self.send_all(Lane::Protocol, &w, &[]);
        // (M2 F6) A member this node folded out lately (its own `Leave`, say) still gets the receipts: its
        // `leave_settled` waits on this node's receipt for its `Leave`, which this node's present set no longer covers.
        let recent: Vec<MemberKey> = (self.folded_out.iter())
            .filter(|(k, (_, t))| **k != self.me && now.saturating_sub(t.0) < 2 * LEAVE_SETTLE_LIMIT_NS)
            .map(|(k, _)| *k)
            .collect();
        if !recent.is_empty() {
            let bytes = Bytes::from(codec::encode(&w));
            for to in recent {
                self.out.push(Outgoing { to, lane: Lane::Protocol, bytes: bytes.clone() });
            }
        }
    }

    /// (M2 F6) A member's lateness reports on this member's own chain, from its `Progress` (votes carried them
    /// before). Keep the report of the latest `stepped` (a Progress's frame never goes back on one link), not the highest
    /// seq, since the percentile sample's seq can fall from one report to the next.
    fn take_lateness(
        &mut self,
        from: MemberKey,
        stepped: Frame,
        mine: Option<ChainKey>,
        lateness: &[crate::codec::Lateness],
    ) {
        let Some(mine) = mine else { return };
        if from == self.me || !self.cfg.members.contains(&from) {
            return;
        }
        let order = (0, stepped.0);
        for l in lateness.iter().filter(|l| l.author == mine.author && l.chain == mine.chain) {
            let r = self.reported.entry(from).or_insert((order, mine, l.frames, l.seq));
            if r.1 != mine || order >= r.0 {
                *r = (order, mine, l.frames, l.seq);
            }
        }
    }

    /// A member's `Progress`: keep its stepped frame, and take its head on this member's own chain as an
    /// acknowledgement, as a vote's are (the backlog's acks, F3 S2). A stepped frame never moves back.
    fn take_progress(&mut self, from: MemberKey, stepped: Frame, heads: Vec<pe_seams::ChainHead>, at: HostTime) {
        if from == self.me || !self.cfg.members.contains(&from) {
            return;
        }
        let mine = self.my_head.map(|(k, _, _)| k);
        let got = self.receipts.entry(from).or_default();
        for h in &heads {
            let r = got.entry(ChainKey { author: h.author, chain: h.chain }).or_insert(h.seq);
            *r = (*r).max(h.seq);
        }
        // (M2 F6 plan 2.5, the coordinator's go on the flood measurement) The heads a vote carried ride on Progress, and
        // claim gaps as they did: a member that never checked the far end of a chain (shed unverified past a sender's
        // bound, no hole recorded) learns another holds it, and the range refetch asks that member for it. Without
        // this, two honest members that shed different parts of a flood never converged [V: @harness-eng's twin-flood
        // rows, seeds 11 and 13].
        for h in &heads {
            let key = ChainKey { author: h.author, chain: h.chain };
            // What this game signed itself it holds. A chain of an earlier game of this player's (M3 A8, 1i) it holds only as
            // far as its base names it: that game's last second may have reached nobody but `from`, whose receipts are then all
            // that tells of it. A game let in by a new `Admit`, after a kick say, leaves them alone on its first base: the
            // receipts also name what the old game signed past the kick, which has no effect, and asked for, it would lie
            // below that base and have the game fetch the history back to the kick. Once a history fetch has based it lower,
            // the old game's work above the new base is missing here, and it asks like any other (@design-reviewer).
            // Nor on a first base from before that game ended, which whoever is back at once gets (case 26): in that world they
            // still are who they were, and only the old chain has their `Leave`.
            let own = h.author == self.me;
            let as_admitted =
                self.own_return.is_none() && self.base >= self.first_base && !self.begins_before_own_end();
            if own && (as_admitted || self.own_signed().any(|(k, _, _)| k == key))
                || !self.cfg.members.contains(&h.author)
            {
                continue;
            }
            if !own {
                self.note_vote_head(from, key, h.seq);
            }
            // (Regions, step 5) What another has of somebody's says nothing of what this member lacks. Of an earlier game of
            // its own nothing else tells.
            if own || !self.goes_over(&key) {
                self.claim_from_receipt(from, key, h.seq);
            }
            // (M2 F6, the many-forks row) A head another member holds at a seq where this member holds another entry is
            // another branch of a fork there: asked for by id, so a fork at a chain's tip, which no later entry
            // reveals, is found as well.
            // (@engine-architect's L1 on 74a96fdf8) A receipt can name an id that doesn't exist, and `wanted` never
            // expires: at most one such ask is out per (member, chain), the newest replacing the one before.
            // Never at a remembered place (@fable-reviewer): what arrives there is dropped, so the ask would repeat.
            if self.by_seq.get(&key).and_then(|m| m.get(&h.seq)).is_some_and(|held| *held != h.entry)
                && !self.by_ref.contains_key(&h.entry)
                && !self.remembered_place(&key, h.seq)
            {
                if let Some(old) = self.receipt_wants.insert((from, key), h.entry)
                    && old != h.entry
                    && !self.by_ref.contains_key(&old)
                {
                    self.wanted.remove(&old);
                }
                self.want([h.entry]);
            }
        }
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
        // (M2 F6; @api-eng's finding: with no vote, an idle member was "not responding" everywhere after 5 s) Any
        // member's sign of life, idle or not, is its Progress: a first one, or one whose stepped frame advances, on
        // k's own link (`from` is the link's authenticated peer; Progress is never relayed), moves k's acting frame
        // here to this member's present. A member whose replica stops stepping, or whose link goes silent, stops
        // moving it, and `not_heard` reports it past the bound. (Before F6 only a non-voter's counted; votes covered
        // the rest.)
        if before.is_none_or(|b| stepped > b) {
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

    /// The epoch this member is in (agreement.md 8; 0 from genesis).
    /// (M2 F6) No epochs: always 0. Kept until pe-app's last reader goes with F5's live join.
    pub fn epoch(&self) -> u64 {
        0
    }

    /// A frame below `kept_from`: its final entries from the spill, with any made final there since it was spilled,
    /// in `order`. `None` without a spill or where it no longer covers the frame.
    fn spilled_final(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        let on_disk = self.spill.as_ref().and_then(|s| s.borrow_mut().read_placed(frame))?;
        let counts = |(at, e): &(_, SignedEntry)| self.counts_on_disk(&ChainKey::of(e), *at);
        let mut v: Vec<SignedEntry> = on_disk.into_iter().filter(counts).map(|(_, e)| e).collect();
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
    /// there first, and `entries_spilled` and `entries_of_set` read it back. A local setting: members may differ.
    pub fn with_spill(mut self, spill: Box<dyn crate::spill::SpillLog>) -> Node {
        self.spill = Some(std::cell::RefCell::new(spill));
        self
    }

    /// For tests: `spoils` changes each statement of this member's before it is signed; if it says `false` that frame is never stated, and nobody notices here.
    #[cfg(any(test, feature = "test-util"))]
    pub fn with_spoilt_statements(mut self, spoils: Option<Spoils>) -> Node {
        self.spoils = spoils;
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
    /// Tests: the entry `id` on chain `key`, if held.
    pub(crate) fn entry_by_id(&self, key: &ChainKey, id: &EntryRef) -> Option<SignedEntry> {
        self.log.get(key, id).cloned()
    }

    /// Tests: the per-tick ingest budget, ns.
    #[cfg(test)]
    pub(crate) fn set_ingest_budget_for_test(&mut self, ns: i64) {
        self.cfg.ingest_budget_ns = ns;
        self.work_budget_ns = ns;
    }

    /// (Tests) The last place of `key` that came here.
    #[cfg(test)]
    pub(crate) fn newest_seen_for_test(&self, key: &ChainKey) -> u64 {
        self.seen_high.get(key).copied().unwrap_or(0)
    }

    /// (Tests) See [`Node::an_entry_costs`].
    #[cfg(test)]
    pub(crate) fn an_entry_costs_for_test(&mut self, ns: i64) {
        self.an_entry_costs = Some(ns);
    }

    /// (Row 5's tick budget, tests) Chains whose linking waits for a later tick, and the tick's budget spent so far.
    #[cfg(test)]
    pub(crate) fn relink_parked(&self) -> usize {
        self.relink_more.len()
    }

    /// (Tests) The lowest frame still to judge again after a fold change.
    #[cfg(test)]
    pub(crate) fn rejudge_pending(&self) -> Option<Frame> {
        self.rejudge_from
    }

    #[cfg(test)]
    pub(crate) fn work_spent_for_test(&self) -> i64 {
        self.work_spent_ns
    }

    #[cfg(test)]
    pub(crate) fn holds_entry(&self, key: &ChainKey, id: &EntryRef) -> bool {
        self.log.get(key, id).is_some()
    }

    /// Entries shed past an author's honest allowance or the disk cap (their places kept as holes; a diagnostic).
    pub fn shed_entries(&self) -> u64 {
        self.shed_entries
    }

    /// Tests: the log on disk lets go of every whole segment below `below`, as at the free-space floor.
    #[cfg(test)]
    pub(crate) fn let_go_for_test(&mut self, below: Frame) {
        if let Some(s) = &self.spill {
            s.borrow_mut().let_go(below);
        }
    }

    /// The spill's bytes on disk, and whether it broke (diagnostics; `None` without one).
    pub fn spill_state(&self) -> Option<(u64, bool)> {
        self.spill.as_ref().map(|s| {
            let s = s.borrow();
            (s.bytes(), s.broken())
        })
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
        let need = pe_seams::agree::quorum(self.cfg.members.len()).saturating_sub(1);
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

    /// Whether this member's log holds the entry.
    #[cfg(test)]
    pub(crate) fn holds(&self, id: &EntryRef) -> bool {
        self.by_ref.contains_key(id)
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
        // (M2 F6) Linked entries below kept_from (late ones taken in there since), final or predicted.
        self.final_by_frame.range(..self.kept_from).count() + self.predicted.range(..self.kept_from).count()
    }

    /// Tests: every predicted entry keeps its own id, none is also final at its frame, and every predicted entry and
    /// `pred_head` row is a member's. The predicted entries.
    #[cfg(test)]
    pub(crate) fn check_predicted(&self) -> usize {
        let mut n = 0;
        for (f, v) in &self.predicted {
            let finals: std::collections::HashSet<EntryRef> =
                self.final_by_frame.get(f).into_iter().flatten().map(|e| e.id()).collect();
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
}

impl EntrySource for Node {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        if frame < self.kept_from {
            return None;
        }
        Some(self.view_by_frame.get(&frame).map(|v| v.as_slice()).unwrap_or(&[]))
    }

    fn kept_from(&self) -> Frame {
        self.kept_from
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

    fn take_changed_before(&mut self) -> Option<Frame> {
        self.changed_before.take()
    }

    fn take_members_from(&mut self) -> Option<Frame> {
        self.members_from.take()
    }

    /// What each frame's set held of them ([`Node::fold_frame`]), below the fold's base too.
    fn member_changes(&self) -> Option<BTreeSet<(pe_seams::ChainId, u64)>> {
        Some(self.gov_at.values().flatten().map(|e| (e.entry.chain, e.entry.seq)).collect())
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
    fn horizon_holder(&self) -> Option<(MemberKey, Frame)> {
        let (low, key) = self.cfg.members.iter().map(|m| (self.member_horizon(m), *m)).min()?;
        // Not when h is held lower by a frame still to judge again (row 5's tick budget), which is no member's doing.
        if self.rejudge_from.is_some_and(|r| Frame(r.0.saturating_sub(1)) < low) {
            return None;
        }
        // h itself, which never goes back, so may stand above that member's own horizon (@engine-architect's Low).
        Some((key, self.horizon_high.get().map_or(low, |h| h.max(low))))
    }

    fn horizon(&self) -> Option<Frame> {
        let low = self.cfg.members.iter().map(|m| self.member_horizon(m)).min();
        // (Row 5's tick budget) Not past a frame still to judge again under a changed fold.
        let low = match self.rejudge_from {
            Some(r) => low.map(|l| l.min(Frame(r.0.saturating_sub(1)))),
            None => low,
        };
        let h = low.max(self.horizon_high.get());
        #[cfg(test)]
        let h = if self.h_at_present { h.max(self.present) } else { h };
        self.horizon_high.set(h);
        h
    }

    fn horizon_for_joiner(&self, let_in: Frame) -> Option<Frame> {
        // Somebody whose game had closed is let in by a `Return`, with a world to come like any newcomer.
        let back = |m: &MemberKey| self.fold.opening(m).is_some_and(|o| o.by_return && o.at.0 == let_in);
        let joins = |m: &MemberKey| self.fold.let_in_at(m, let_in) == Some(true) || back(m);
        if !self.cfg.members.iter().any(|m| *m != self.me && joins(m)) {
            return None;
        }
        let of = |m: &MemberKey| Some(self.member_horizon(m)).filter(|h| *m == self.me || *h > self.opened_at(m));
        let low = self.cfg.members.iter().filter_map(of).min()?;
        Some(self.rejudge_from.map_or(low, |r| low.min(Frame(r.0.saturating_sub(1)))).max(self.horizon()?))
    }

    /// The tail of the replica's history below its floor (S2 v1.15): entries from it on are kept in memory, down to
    /// the time cap (below it, `entries_spilled` will serve them from disk, P2-8).
    fn keep_from(&mut self, tail: Frame) {
        self.keep_tail = Some(self.keep_tail.map_or(tail, |t| t.max(tail)));
        self.log_keep.tail = Some(tail);
        self.trim();
    }

    /// (S2 v1.38; M3 A8 1f) What a re-run still reads: the log on disk is kept from there (`node/log_keep.rs`).
    fn rerun_reads_from(&mut self, from: Option<Frame>) {
        self.log_keep.rerun = from;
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
        // Served by the member filter, as at or above `kept_from` (M2 F4b): a re-run from here never steps a held one,
        // so its places are marked as the re-run learns of them (recovery finding 1).
        let (served, held) = members_only(&self.fold, self.cfg.first_phase, frame, self.with_pending(frame, v));
        self.note_held(&served, &held);
        Some(served)
    }

    fn keeps(&self, frame: Frame) -> bool {
        frame >= self.kept_from || (frame >= self.started_at && self.log_covers(frame))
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
        // Served by the member filter (M2 F4b), as `entries_spilled`.
        Some(members_only(&self.fold, self.cfg.first_phase, frame, self.with_pending(frame, v)).0)
    }

    /// (S2 v1.29) From the chain log: [`past_by_chain`], less what the member filter holds (M2 F4b). Below a chain's
    /// floor (the trim), one conservative item at the lowest stamp the pruned entries can carry, never `None`. The list
    /// is what an import lacks of the entries this machine stepped before it; a held entry was never stepped, and one
    /// served later comes in as a late entry from its stamp, so listing it would only wait the import for a refresh it
    /// doesn't need.
    ///
    /// (The hostile-hole item) Up to each chain's linked tip ([`Self::linked_seq`]), less back-stamped entries
    /// ([`back_stamped`]): what [`EntrySource::entries_at`] serves or served. An entry past a hole, or
    /// one stamped below its chain's high, isn't served yet (past a hole that never fills: never), so this machine
    /// never stepped it; once its chain links to it, it is served from its stamp as a late entry, and that change's
    /// report reads it.
    fn entries_past(
        &self,
        heads: &[pe_seams::ChainHead],
        below: Frame,
    ) -> Option<Vec<(pe_seams::ChainId, u64, Frame)>> {
        let out = self.out_in(heads);
        let from = |k: &MemberKey| out.as_ref().and_then(|(_, from)| from.get(k)).copied();
        // What somebody did after a kick that the world has and this member lacks isn't missing there.
        let counts = |e: &SignedEntry| out.as_ref().is_none_or(|(fold, _)| self.is_member_for(fold, e));
        let mut past = past_by_chain(
            &self.log,
            heads,
            below,
            |k| self.linked_seq(k),
            |k, s, id| self.path_high_at(k, s, id),
            |e| self.past_keep(e) && counts(e),
        );
        // One item of a chain may stand for what left memory past its head, at the lowest stamp that can have. The log on disk
        // has the real ones: often the head is the last entry below `below`, and there is nothing past it.
        let mut reads = self.past_reads.get();
        for h in heads {
            let key = ChainKey { author: h.author, chain: h.chain };
            // It comes from another player's offer.
            let Some(next) = h.seq.checked_add(1) else { continue };
            let gone = from(&h.author);
            // What only the world this member began with names, one from after the kick, is taken for something done after it, as
            // in [`Self::lost`]: nothing here says when it was.
            let began_after = || gone.is_some_and(|f| next <= self.base_seq(&key) && self.final_heads.at.frame > f);
            if next <= self.log.floor(&key)
                && past.iter().any(|(c, q, _)| *c == h.chain && *q == next)
                && self.log.after_by_seq(&key, h.seq).next().is_none_or(|(s, _)| s != next)
                && (began_after()
                    || self.none_on_disk(&key, next, gone.map_or(below, |f| below.min(f.next())), &mut reads))
            {
                past.retain(|(c, q, _)| *c != h.chain || *q != next);
            }
        }
        self.past_reads.set(reads);
        Some(past)
    }

    /// (S2 v1.33) [`Self::entries_past`] from where the replica's last read stopped: [`past_from`], to the same linked
    /// tip and with the same filter.
    fn entries_past_from(
        &self,
        reads: &[pe_seams::ChainRead],
        below: Frame,
    ) -> Option<Vec<(MemberKey, pe_seams::ChainId, u64, Frame)>> {
        let mut past = past_from(
            &self.log,
            reads,
            below,
            |k| self.linked_seq(k),
            |k, s, id| self.path_high_at(k, s, id),
            |e| self.past_keep(e),
        );
        // As in [`Self::entries_past`]: the one item for what left memory past a read is stamped as low as any of it can be, by up to five seconds too low. The disk says whether any of it is stamped below
        // `below`; where it doesn't, the item stays.
        for r in reads {
            let key = ChainKey { author: r.author, chain: r.chain };
            let floor = self.log.served_floor(&key);
            let is = |(a, c, q, _): &(MemberKey, pe_seams::ChainId, u64, Frame)| {
                (*a, *c, *q) == (key.author, key.chain, floor)
            };
            if r.after < floor
                && past.iter().any(is)
                && self.log.after_by_seq(&key, floor - 1).next().is_none_or(|(s, _)| s != floor)
                && self.none_pruned_below(&key, r.after, below)
            {
                past.retain(|x| !is(x));
            }
        }
        Some(past)
    }

    /// The reason a final cut voided `entry` for, kept as long as its frame (S2 v1.6). `None` for an entry no final
    /// cut voided, or one stamped below `kept_from`.
    fn void_reason(&self, entry: &EntryRef) -> Option<pe_seams::agree::VoidReason> {
        self.void_reasons.get(entry).map(|(_, r)| *r)
    }

    fn voided_on(&self, chain: &pe_seams::ChainId, after: u64, through: u64) -> u64 {
        if through <= after {
            return 0;
        }
        let void = self.void_seqs.get(chain).map_or(0, |s| s.range(after + 1..=through).count() as u64);
        // (Regions, step 5) What was passed over is no hole either: it concerns others, or it comes yet and is told of then.
        void + self.gaps.count(chain, after, through)
    }

    fn held_on(&self, chain: &pe_seams::ChainId, after: u64, through: u64) -> u64 {
        if through <= after {
            return 0;
        }
        let held = self.held_seqs.borrow();
        let Some(held) = held.get(chain) else { return 0 };
        // A place both void and held (an author's fork: one branch's entry back-stamped, the other's held) is one place,
        // counted by `voided_on`.
        let void = self.void_seqs.get(chain).into_iter().flat_map(|v| v.range(after + 1..=through));
        held.count(after + 1, through) - void.filter(|q| held.contains(**q)).count() as u64
    }

    fn places_back(&self) -> Option<u64> {
        Some(self.gaps.back + self.held_back.get())
    }

    fn path_id(&self, chain: &pe_seams::ChainId, author: &MemberKey, seq: u64) -> pe_seams::PathAt {
        self.path_at(&ChainKey { author: *author, chain: *chain }, seq)
    }
}

impl Agreement for Node {
    fn stating(&mut self) -> Option<&mut dyn pe_seams::Stating> {
        self.stating.is_some().then_some(self as &mut dyn pe_seams::Stating)
    }

    fn carries(&mut self) -> Option<&mut dyn pe_seams::told::Carries> {
        self.stating.is_some().then_some(self as &mut dyn pe_seams::told::Carries)
    }

    fn holds_back(&mut self) -> Option<&mut dyn pe_seams::holding::HoldsBack> {
        if self.by_parts() { Some(self) } else { None }
    }

    fn passes_messages_on(&self) -> Vec<(MemberKey, MemberKey)> {
        self.relay_subs.iter().flat_map(|(from, to)| to.iter().map(|t| (*from, *t))).collect()
    }

    fn holders_of_mine(&self, chain: ChainId, seq: u64) -> Vec<MemberKey> {
        const HERE_NS: i64 = 3_000_000_000;
        let key = ChainKey { author: self.me, chain };
        let holds = |m: &&MemberKey| self.receipts.get(*m).and_then(|r| r.get(&key)).is_some_and(|s| *s >= seq);
        // A receipt outlives its member's link: one that has dropped since can't pass anything on.
        self.cfg
            .members
            .iter()
            .filter(|m| **m != self.me && self.silent_ns(m) < HERE_NS)
            .filter(holds)
            .copied()
            .collect()
    }

    fn membership_of(&self, key: MemberKey) -> Option<pe_seams::KnownMembership> {
        let next = self.announced.get(&key).map_or(Frame(0), |(next, _, _)| (*next).min(self.stamp_cap()));
        let known = pe_seams::KnownMembership { opened: self.fold.opening(&key), next };
        self.cfg.members.contains(&key).then_some(known)
    }

    fn own_return(&self) -> Option<(Frame, MemberKey)> {
        self.own_return.map(|(at, by, _)| (at, by))
    }

    fn let_in_anew(&self) -> Option<Frame> {
        (self.came_in > Frame(0) && self.own_return.is_none()).then(|| self.own_back())
    }

    fn implausible_now(&self, author: &MemberKey) -> bool {
        Node::implausible_now(self, author)
    }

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

    fn loads_at(&mut self, frame: Frame) {
        self.is_loading_at(frame);
    }

    fn loads(&self, who: &MemberKey) -> bool {
        self.stating.as_ref().is_some_and(|s| s.load.contains(who))
    }

    /// S3 v1.11: pe-app's inviter reads these, so the defaults (0, `None`) would leave every join unstarted.
    fn epoch(&self) -> u64 {
        Node::epoch(self)
    }

    fn submit(&mut self, entry: pe_seams::Entry) -> Result<SignedEntry, SubmitError> {
        if self.awaiting {
            return Err(SubmitError::NoBase);
        }
        if entry.author != self.me || entry.line != self.cfg.line {
            return Err(SubmitError::NotNext);
        }
        entry.check_shape().map_err(SubmitError::Shape)?;
        let key = ChainKey { author: entry.author, chain: entry.chain };
        match self.my_head {
            None if entry.seq == 1 && self.closed.iter().all(|c| c.key != key) => {}
            Some((k, seq, id)) if k == key && entry.seq == seq + 1 && entry.prev == Some(id) => {}
            _ => return Err(SubmitError::NotNext),
        }
        // Another's entry below the settled frame is applied at its stamp (S3 v1.20); an own entry can't be stamped
        // there, as the settled frame never passes `own_next` (below).
        if self.left {
            return Err(SubmitError::AfterLeave);
        }
        // Never sign an entry below this member's next-stamp frame ([`Node::own_next`]): below its chain's last stamp it
        // would be void as back-stamped (S3 v1.7), and below the frame its driver reported as stepped, or its
        // admission, it would break the promise its announcements make (S3 v1.22), which the others raise as
        // `BrokenPromise`. S3 v1.22 left that to the driver; refused here, an honest member can't break its promise
        // whatever its driver stamps (the split-on-proof item, @engine-architect's precondition: a proof removes its
        // author). Retryable: the caller stamps again at its present.
        if entry.stamp < self.own_next() {
            return Err(SubmitError::BelowOwnStamp);
        }
        // (Stamp-ahead item, @design-reviewer's L4) Never sign an entry the others would hold back: stamped past this
        // member's reach. Retryable at a lower stamp.
        if entry.stamp > self.reach() {
            return Err(SubmitError::StampAhead);
        }
        // Never sign more than the rate allows for the stamps (@fable-reviewer's trap 3): an honest chain then always
        // fits the implausible-pair rule, which allows twice the burst. Retryable at a later stamp.
        #[cfg(test)]
        let unbudgeted = self.own_unbudgeted;
        #[cfg(not(test))]
        let unbudgeted = false;
        let tokens = if unbudgeted || self.mutated(Mutation::RateLimitRemoved) {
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
        let e = self.as_a_claim(entry);
        let e = e.sign(self.signer.as_ref());
        let id = e.id();
        let now = self.now;
        if self.hold(e.clone(), self.me, now).is_err() {
            return Err(SubmitError::NotNext);
        }
        self.my_head = Some((key, e.entry.seq, id));
        if tokens.is_some() {
            self.own_tokens = tokens;
        }
        if is_leave(&e) {
            self.left = true;
            self.my_leave = Some((key, e.entry.seq, self.now.0));
        }
        self.note_own(e.entry.seq);
        self.note_for_all(&e);
        self.note_unsaid(&e);
        // (Regions, step 5) With `parts_only` one that names where it acts goes to nobody yet: who needs it is said next.
        if self.stating.is_some() {
            let to: Vec<MemberKey> = self.cfg.members.iter().filter(|m| self.goes_to(&e, m)).copied().collect();
            self.send_numbered(&e, &to);
        } else {
            self.send_all(Lane::Action, &Wire::Entries(vec![e.clone()]), &[]);
        }
        Ok(e)
    }

    fn hold_fetch(&mut self, chains: BTreeSet<ChainId>) {
        self.unasked = chains;
    }

    fn hear_of_members(&mut self, reported: Vec<SignedEntry>) {
        self.heard_of = reported;
    }

    fn pin_log(&mut self, from: Option<Frame>) {
        Node::pin_log(self, from);
    }

    fn vouched(&self, chain: ChainId, author: MemberKey, seq: u64, named: &BTreeSet<MemberKey>) -> bool {
        let key = ChainKey { author, chain };
        // A member that names it can't vouch for it itself, neither by its receipts nor as its author.
        let besides = |m: &MemberKey| *m != self.me && (named.is_empty() || named.iter().any(|n| n != m));
        let has = |m: &MemberKey| self.receipts.get(m).and_then(|r| r.get(&key)).is_some_and(|s| *s >= seq);
        let ends = self.announced.get(&author).map(|(_, chains, _)| chains.as_slice()).unwrap_or_default();
        let announced = ends.iter().any(|c| c.chain == chain && c.seq >= seq);
        (announced && besides(&author)) || self.cfg.members.iter().any(|m| besides(m) && has(m))
    }

    fn behind(&self, line: &[(ChainId, u64)], below: Frame) -> Vec<pe_seams::ChainBehind> {
        let line: BTreeMap<ChainId, u64> = line.iter().copied().collect();
        let announced = self
            .announced
            .iter()
            .flat_map(|(author, (_, chains, _))| chains.iter().map(|c| ChainKey { author: *author, chain: c.chain }));
        let keys: BTreeSet<ChainKey> =
            self.pred_head.keys().chain(self.seen_high.keys()).copied().chain(announced).collect();
        let mut out = Vec::new();
        for key in keys {
            let has = line.get(&key.chain).copied().unwrap_or(0);
            let have = self.linked_seq(&key);
            // What an author who is no member hasn't sent, nobody waits for.
            let member = self.cfg.members.contains(&key.author) && !self.asks_by_number(&key);
            let last = if member { self.range_high(&key).max(have) } else { have };
            if last <= has || self.voided_on(&key.chain, has, last) + self.held_on(&key.chain, has, last) == last - has
            {
                continue;
            }
            let stamp = |id: &EntryRef| self.log.get(&key, id).map(|e| e.entry.stamp);
            // Here, though maybe over a hole; or it has left memory; or not here yet, and it lies at or above the head.
            let next = self.gaps.at(&key, has + 1).map_or(has + 1, |(to, _)| to + 1);
            let first = self.by_seq.get(&key).and_then(|s| s.get(&next)).and_then(stamp);
            let from = first.unwrap_or_else(|| {
                if has < have {
                    // (@world-chunks) What came late left memory at once, far below what is kept.
                    return self.log.low_stamp(&key, has + 1).unwrap_or(self.kept_from);
                }
                let head = self.pred_head.get(&key).and_then(|(_, id)| stamp(id));
                head.unwrap_or_else(|| self.opened_at(&key.author))
            });
            if from >= below {
                continue;
            }
            // (@world-chunks) From here, not from the fold, which takes in none stamped below its base.
            let lacked = |e: &&SignedEntry| ChainKey::of(e) == key && e.entry.seq > has;
            let members = self.gov_at.values().flatten().filter(lacked).cloned().collect();
            out.push(pe_seams::ChainBehind {
                author: key.author,
                chain: key.chain,
                first: has + 1,
                last,
                have,
                from,
                members,
            });
        }
        out
    }

    fn horizon_but_held(&self, gone: &BTreeSet<MemberKey>) -> Option<Frame> {
        if self.unasked.is_empty() && gone.is_empty() {
            return self.horizon();
        }
        // Nor by a member nothing has come from for a while: another player still away would keep this one from taking the
        // world that is there until they're back. What they did is told of then, like any absence's work.
        let counts = |m: &&MemberKey| (**m == self.me || !self.is_away(m)) && !gone.contains(*m);
        let low = self.cfg.members.iter().filter(counts).map(|m| self.member_horizon_but(m, &self.unasked)).min()?;
        Some(self.rejudge_from.map_or(low, |r| low.min(Frame(r.0.saturating_sub(1)))))
    }

    fn horizon_without(&self, gone: &BTreeSet<MemberKey>) -> Option<Frame> {
        let there = self.cfg.members.iter().filter(|m| !gone.contains(m));
        let low = there.map(|m| self.member_horizon(m)).min()?;
        Some(self.rejudge_from.map_or(low, |r| low.min(Frame(r.0.saturating_sub(1)))))
    }

    fn closed_ends(&self) -> Vec<pe_seams::ChainHead> {
        let end =
            |c: &ClosedChain| pe_seams::ChainHead { chain: c.key.chain, author: self.me, seq: c.seq, entry: c.id };
        self.closed.iter().map(end).collect()
    }

    fn start_chain(&mut self) -> bool {
        // Room for the closed ones, this one and the next in every announcement.
        if self.awaiting || self.left || self.closed.len() + 2 > codec::MAX_ANN_CHAINS {
            return false;
        }
        let Some((key, seq, id)) = self.my_head else { return false };
        let Some(stamp) = self.log.get(&key, &id).map(|e| e.entry.stamp) else { return false };
        self.closed.push(ClosedChain { key, seq, id, stamp });
        self.my_head = None;
        // Pacing counts by seq, on the current chain: with the old one's numbers the new chain would read as held by
        // everyone until it is as long.
        self.own_times.clear();
        self.acked.clear();
        true
    }

    fn receive(&mut self, from: PeerId, lane: Lane, bytes: &[u8], at: HostTime) -> Result<(), Fault> {
        let _ = lane;
        // (M2 F6, the keep rule) A kept key (a member, or one a held Admit names: a joiner) may send; any other's
        // messages are dropped quietly (pe-net refuses its session links, piece A).
        let stranger = !self.kept.contains(&from) && !self.former.contains(&from);
        if stranger && !(self.relaying.is_none() && self.stranger_admit_due(from, at)) {
            return Ok(());
        }
        let decoding = std::time::Instant::now();
        let w = match codec::decode(bytes) {
            Ok(w) => w,
            Err(_) if stranger => return Ok(()),
            Err(_) => return Err(self.fault(from, None, FaultKind::Malformed, "undecodable message".into())),
        };
        self.receive_times.decode += nanos_since(decoding);
        // (Join alignment A1, C4 (b); @engine-architect) From a sender outside the kept keys, only its own `Admit`s,
        // signed by kept authors, at most one message every STRANGER_ADMIT_NS: a joiner hands a donor that hasn't
        // linked its `Admit` yet the entry that makes it a member. Its signature and chain are judged as any entry's.
        let w = match w {
            // Its own `Admit`s only, any other entry in the message left out (a joiner hands out each it holds; one by
            // an author this member doesn't keep mustn't cost it the rest, @neon-reviewer).
            Wire::Entries(es) if stranger => Wire::Entries(
                es.into_iter()
                    .filter(|e| self.kept.contains(&e.entry.author) && pe_seams::lets_in(e) == Some(from))
                    .collect(),
            ),
            w => w,
        };
        if stranger {
            if !matches!(&w, Wire::Entries(es) if !es.is_empty()) {
                return Ok(());
            }
            if self.stranger_admits.len() >= MAX_STRANGERS {
                let oldest = self.stranger_admits.iter().min_by_key(|(_, t)| **t).map(|(k, _)| *k);
                if let Some(k) = oldest {
                    self.stranger_admits.remove(&k);
                }
            }
            self.stranger_admits.insert(from, at.0);
        } else if self.relaying.is_none() {
            self.last_heard.insert(from, at);
        }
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
            // (M2 F6) The author is back: its chains' holes are asked for again at once, not after a backoff that grew
            // while it was silent [V: seed 72 of the lossy dark window, a hole both others lost held h for 11 s, its
            // asks 4 s then 8 s apart and the author's answers lost]. A gap claimed by receipts alone (no entry
            // checked beyond it, none announced) keeps its try count, so it is still given up after `RANGE_GIVE_UP`
            // tries however often the author's link comes back (@engine-architect's M1 on 2f8142ba2: a lying receipt
            // kept every member asking forever); any other gap is never given up, and starts its backoff over.
            let back: Vec<(ChainKey, bool)> = (self.range_asked.iter())
                .filter(|(k, _)| k.author == from)
                .map(|(k, a)| {
                    let claimed_only = self.seen_high.get(k).copied().unwrap_or(0) < a.0 && self.announced_seq(k) < a.0;
                    (*k, claimed_only)
                })
                .collect();
            for (k, claimed_only) in back {
                if let Some(a) = self.range_asked.get_mut(&k) {
                    a.1 = 0;
                    if !claimed_only {
                        a.2 = 0;
                    }
                }
            }
            let b = self.cfg.rate_budget(self.rate_hz);
            // (M3 A8, 1d) What it may be served at the backlog's rate: every member's work over the link's silence.
            let served = ns as f64 / 1e9 * b.per_s * self.cfg.members.len().max(1) as f64;
            let g = self.fast_serves.entry(from).or_insert(0);
            *g = g.saturating_add(served.ceil() as u64);
            // The silence is also the author's budget's: at n >= 3 an author silent on this link but sending through a
            // relay spent its tokens meanwhile (@design-reviewer's Medium). An author with no entry
            // checked against its budget yet gets none (@world-chunks).
            let ns = self.budget.get(&from).map_or(0, |(_, last)| ns.min(at.0.saturating_sub(last.0)));
            // Less the burst: the tokens refill by up to that much over the silence, so the two together admit no
            // more than the silence at the author's rate, however often it goes quiet.
            let allow = (ns as f64 / 1e9 * b.per_s - b.burst as f64).max(0.0).ceil() as u64;
            // If this silence's backlog already came by another path and set the allowance (v0.1.3 B2), the budget's
            // gap reads only the time since those entries: the allowance only rises, so it never cancels what is left.
            self.set_outage_allow(from, allow);
            self.grant_fast_checks(from, ns);
        }
        if self.former.contains(&from) && !matches!(w, Wire::FetchEntries(_) | Wire::FetchRange { .. }) {
            return Ok(());
        }
        let handling = std::time::Instant::now();
        // (Regions, step 5) The numbers are taken, and the entries go on as any.
        let mut numbered = None;
        let w = match w {
            Wire::Numbered { author, to, pair, entries, named } => {
                let these = entries.iter().map(|(n, _)| *n).chain(named.iter().take(MAX_FETCH).map(|n| n.number));
                numbered = Some((author, these.collect::<Vec<_>>()));
                match self.take_numbered(from, (author, to, pair), entries, named)? {
                    es if es.is_empty() => return Ok(()),
                    es => Wire::Entries(es),
                }
            }
            w => w,
        };
        let is_entries = matches!(w, Wire::Entries(_));
        let r = match w {
            Wire::PromiseProof { heads, entry } => self.take_promise_proof(from, heads, entry, at),
            Wire::RelayFor { author, on } => {
                self.serve_relay(from, author, on);
                Ok(())
            }
            Wire::RelayRefused { author } => {
                if self.relay_asks.get(&author).is_some_and(|a| a.peer == from) {
                    self.relay_asks.remove(&author);
                    self.relay_avoid.insert((author, from), self.now.0.saturating_add(self.relay_avoid_ns()));
                }
                Ok(())
            }
            Wire::Heads(h) => self.take_heads(from, h, at),
            Wire::FrameSig(f) => self.take_frame_sig(from, f, at),
            Wire::Statement(s) => self.take_statement(from, s, at),
            Wire::Told { teller, to, anew, part, told } => self.take_told(from, (teller, to), (anew, part), told, at),
            Wire::States(all) => self.take_states(from, all, at),
            Wire::FetchStates(hashes) => self.take_ask(from, hashes, at),
            Wire::Sought(ids) => self.take_sought(from, ids, at),
            Wire::Seen(all) => self.take_seen(from, all, at),
            Wire::Counts(c) => self.take_counts(from, c),
            Wire::FetchActs(ask) => self.take_about_acts(from, AboutActs::Asked { by: from, ask }, at),
            Wire::Acts(there) => self.take_about_acts(from, AboutActs::Answered { by: from, there }, at),
            Wire::FetchNumbers { author, by, pair, ranges } => {
                self.answer_numbers(from, (author, by, pair), ranges, at)
            }
            // Taken above.
            Wire::Numbered { .. } => Ok(()),
            Wire::Progress { stepped, heads, lateness } => {
                let mine = self.my_head.map(|(k, _, _)| k);
                self.take_lateness(from, stepped, mine, &lateness);
                self.take_progress(from, stepped, heads, at);
                Ok(())
            }
            // Before anything is spent on it.
            Wire::FetchEntries(_) | Wire::FetchRange { .. } if self.owes_enough(from) => {
                self.answers_held += 1;
                Ok(())
            }
            Wire::FetchEntries(ids) => {
                let es: Vec<SignedEntry> = ids
                    .iter()
                    .filter_map(|id| self.by_ref.get(id).and_then(|k| self.log.get(k, id)).cloned())
                    .collect();
                self.send_answer(from, es);
                Ok(())
            }
            Wire::FetchForAll { chain, after, before } => {
                self.tell_for_all(from, chain, after, before);
                Ok(())
            }
            Wire::ForAll(said) => {
                self.take_for_all(from, said, at);
                Ok(())
            }
            Wire::FetchRange { author, chain, from_seq, count } => {
                let key = ChainKey { author, chain };
                let below = from_seq <= self.log.floor(&key) && self.log.low_stamp(&key, from_seq).is_some();
                // (The trim) An ask again from the same seq while its job reads joins the job, and spends nothing. So
                // does one from above it: an asker asks its lowest gap and then the holes above it each round
                // (`holes_above`), and a hole's ask replacing the job left the lowest gap unanswered for good while the
                // gap was long (integration run 49787990516). The asker asks for the hole again next round. Only a
                // lower ask replaces the job.
                if below && self.range_job_from(from, &key).is_some_and(|open| from_seq >= open) {
                    return Ok(());
                }
                // (M3 A8, 1d) What the range starts with, against when this link's last silence ended here: a returner
                // asking for what the others did meanwhile, or the others asking the returner.
                let starts = if below {
                    self.log.low_stamp(&key, from_seq)
                } else {
                    let first = self.by_seq.get(&key).and_then(|m| m.range(from_seq..).next());
                    first.and_then(|(_, id)| self.log.get(&key, id)).map(|e| e.entry.stamp)
                };
                let missed = starts.zip(self.outage_mark.get(&from)).is_some_and(|(s, mark)| s < *mark)
                    || starts.is_some_and(|s| self.is_from_before_they_came(from, s));
                let count = self.may_serve(from, count as usize, missed, at);
                let es: Vec<SignedEntry> = self
                    .by_seq
                    .get(&key)
                    .map(|m| {
                        m.range(from_seq..).take(count).filter_map(|(_, id)| self.log.get(&key, id).cloned()).collect()
                    })
                    .unwrap_or_default();
                // (The trim) Below the chain's floor the linked entries are on disk: a job reads them back from the
                // spill over the next ticks, merged with what memory holds now, so the answer is today's.
                if count > 0 && below {
                    self.open_range_job(from, key, from_seq, count, es);
                } else {
                    self.send_range(from, from_seq, es);
                }
                Ok(())
            }
            Wire::Entries(es) => {
                self.equivocation_below_floor(&es, from, at);
                let intake = std::time::Instant::now();
                let first_err = self.ingest(from, es, at);
                self.receive_times.entries += nanos_since(intake);
                let deferring = std::time::Instant::now();
                self.check_unchecked(at, false, false);
                self.check_unchecked(at, true, false);
                self.admit_deferred(at, false);
                self.receive_times.deferred += nanos_since(deferring);
                first_err.map_or(Ok(()), Err)
            }
        };
        if let Some((author, these)) = numbered {
            self.count_these(&author, &these);
        }
        if !is_entries {
            self.receive_times.other += nanos_since(handling);
        }
        r
    }

    fn tick(&mut self, now: HostTime, clock: &dyn FrameClock) -> Vec<Outgoing> {
        let since = if self.ticked { now.0.saturating_sub(self.now.0) } else { 0 };
        self.work_budget_ns = budget_after(self.cfg.ingest_budget_ns, since);
        self.now = now;
        self.spill_frames_tick = 0;
        self.past_reads.set(PAST_READS);
        let rate = clock.rate_hz();
        if rate != self.rate_hz {
            // The fault rule's span check starts again from entries stamped at the new rate.
            self.rate_since = clock.frame_at(now).unwrap_or(self.final_frame()).0;
            self.rate_anchor.clear();
        }
        self.rate_hz = rate;
        // (M2 F1, 4d) The signature interval at this rate: sig_every rounded to the grid.
        self.sigs.set_every(pe_seams::sig_interval(self.cfg.sig_every, self.cfg.cut_every(rate)));
        self.ticked = true;
        self.trim_budget = self.trim_per_tick;
        self.present = clock.frame_at(now);
        self.hold_the_silent();
        self.release_ahead();
        self.drain_ingest(false);
        // (M2 F6) No vote: memory follows the present, so the trim runs every tick.
        self.trim();
        self.judge_served();
        let present = self.sig_present();
        self.sigs.prune(present);
        if let Some(s) = &mut self.stating {
            let kept = pe_seams::statement::ENDS_KEPT * u64::from(rate);
            s.tick(pe_seams::sig_interval(self.cfg.state_every, self.cfg.cut_every(rate)), present, kept);
        }
        let (awaiting, members, fold) = (self.awaiting, &self.cfg.members, &self.fold);
        self.sigs.retain_by(members, |k, f| if awaiting { members.contains(k) } else { fold.is_member_at(k, f) });
        self.end_import();
        self.let_in_the_old();
        self.check_unchecked(now, false, true);
        self.admit_deferred(now, true);
        // (M3 A8, 1d; @world-chunks) The backlogs last, on what is left of the budget: they never hold up what is new.
        self.drain_ingest(true);
        self.check_unchecked(now, true, true);
        // (Row 5's tick budget) Chains whose linking a budget stopped go on, at least one chunk each, and so does
        // judging frames again after a fold change.
        for key in std::mem::take(&mut self.relink_more) {
            self.repredict(key);
        }
        if self.rejudge_from.is_some() {
            self.rejudge_step();
        }
        self.settle_gaps();
        self.run_range_jobs();
        self.pass_over_what_came();
        self.ask_ranges();
        self.ask_lost();
        self.ask();
        self.check_relink();
        self.manage_relays();
        self.ask_missing();
        self.report_lateness();
        self.pass_on_the_gone();
        self.send_progress();
        if self.heads_sent.is_none_or(|t| now.0.saturating_sub(t) >= HEADS_EVERY_NS) {
            self.send_heads(None);
        }
        // A member that left takes its announced chains out of the refetch (@fable-reviewer's Low).
        let known = self.announced.keys().chain(&self.cfg.members).copied().collect::<std::collections::BTreeSet<_>>();
        let members = &known.into_iter().filter(|k| self.knows_of(k)).collect::<Vec<_>>();
        self.announced.retain(|k, _| members.contains(k));
        self.announced_sigs.retain(|k, _| members.contains(k));
        self.older.only_of(members);
        // (@engine-architect's Low on 0f3ee60a4) A promise-breaker that leaves (an admin's kick) is forgotten here: if
        // its key is admitted again, that admission is a fresh promise, and an idle re-admitted key mustn't hold h at
        // its admission frame. The `BrokenPromise` already raised stays in the record.
        self.broken_promises.retain(|k, _| members.contains(k));
        self.announced_opened.retain(|k, _| members.contains(k));
        // (Row 5's tick budget) The next messages in and the next tick share a fresh budget.
        self.work_spent_ns = 0;
        std::mem::take(&mut self.out)
    }

    /// Until F6's present-set commit: the current epoch's members, which change only at an epoch switch.
    fn present(&self) -> Vec<MemberKey> {
        if self.awaiting {
            return Vec::new();
        }
        self.cfg.members.clone()
    }

    fn does(&self, e: &SignedEntry) -> Option<pe_seams::Verdict> {
        self.fold.action_at(&pe_seams::gov_place(e)).map(|(_, v)| v)
    }

    fn present_table(&self) -> GovTable {
        // As `present_roles`: not known before the base.
        if self.awaiting { GovTable::default() } else { self.fold.gov_at(Frame(u64::MAX)).clone() }
    }

    fn present_roles(&self) -> Vec<(MemberKey, u32)> {
        // Not known before the base (@api-eng's doc: empty means "not known").
        if self.awaiting {
            return Vec::new();
        }
        // The fold's table at its end: every membership action held applied. A BTreeMap, so sorted by key.
        self.fold.table_at(Frame(u64::MAX)).into_iter().collect()
    }

    /// Until F6's present-set commit: the epoch, which rises exactly when the epoch's members change.
    fn present_rev(&self) -> u64 {
        self.present_changes + self.rebases
    }

    fn not_heard(&self) -> pe_seams::agree::NotHeard {
        let Some(p) = self.present else { return Default::default() };
        let members = (self.cfg.members.iter())
            .filter(|k| **k != self.me)
            .map(|k| (*k, p.0.saturating_sub(self.acting.get(k).map_or(p.0, |f| f.0))))
            .collect();
        let rate = u64::from(self.rate_hz.max(1));
        let bound_ns = (NOT_RESPONDING_S * 1e9) as u64;
        pe_seams::agree::NotHeard {
            members,
            bound_frames: (bound_ns.saturating_mul(rate)).div_ceil(1_000_000_000),
            joining: self.joined.iter().copied().collect(),
        }
    }

    fn donors(&self, dialled: MemberKey, linked: &[MemberKey], present: Frame) -> Vec<(MemberKey, Option<Frame>)> {
        let heads = self.announcements();
        let limit = Frame(present.0.saturating_add(self.tolerance_frames()));
        let order = crate::donor::donors(self.cfg.line, linked, dialled, &heads, self.verifier.as_ref(), limit);
        let next = |k: &MemberKey| (heads.iter()).filter(|h| h.author == *k && h.next <= limit).map(|h| h.next).max();
        order.into_iter().map(|k| (k, next(&k))).collect()
    }

    fn rebase(
        &mut self,
        frame: Frame,
        table: &GovTable,
        heads: &[pe_seams::ChainHead],
    ) -> Result<(), pe_seams::agree::RebaseError> {
        Node::rebase(self, JoinBase { frame, table: table.clone(), heads: heads.to_vec() });
        Ok(())
    }

    fn rebase_live(
        &mut self,
        frame: Frame,
        table: &GovTable,
        heads: &[pe_seams::ChainHead],
    ) -> Result<(), pe_seams::agree::RebaseError> {
        Node::rebase_live(self, JoinBase { frame, table: table.clone(), heads: heads.to_vec() });
        Ok(())
    }

    fn lost_with(
        &self,
        frame: Frame,
        heads: &[pe_seams::ChainHead],
        has: Option<&[pe_seams::agree::ChainRun]>,
        starts_again: bool,
    ) -> Option<pe_seams::agree::Lost> {
        self.lost(frame, heads, has, starts_again)
    }

    fn folded_out(&self, key: MemberKey) -> Option<(Frame, HostTime)> {
        self.folded_out.get(&key).copied()
    }

    fn last_heard(&self, key: MemberKey) -> Option<HostTime> {
        self.last_heard.get(&key).copied()
    }

    fn newest_stated(&self, key: &MemberKey) -> Option<Frame> {
        self.stating.as_ref()?.statements.newest_frame(key)
    }

    fn admit_message(&self, key: MemberKey) -> Option<(Lane, Vec<u8>)> {
        self.admit_message_of(key)
    }

    fn chain_nonce(&self, chain: pe_seams::ChainId) -> Option<[u8; 32]> {
        let key = self.log.keys().into_iter().find(|k| k.chain == chain)?;
        self.log.nonce(&key)
    }

    fn offer_sig(&mut self, point: pe_seams::SigPoint) -> Option<Vec<u8>> {
        Some(crate::sigs::encode_offered(&self.sign_on_demand(point)))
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

    fn own_signed(&self, below: Frame, n: usize) -> Vec<pe_seams::SigPoint> {
        self.sigs.newest_of(self.me, below, n)
    }

    fn newest_signed(&self, member: MemberKey) -> Option<Frame> {
        self.sigs.newest_signed(member)
    }

    fn give_up_hole(&mut self, low: Frame) {
        let others: Vec<MemberKey> = self.cfg.members.iter().copied().filter(|k| *k != self.me).collect();
        // At this member's present: a frame below it that is compared only from now on is late.
        self.sigs.give_up_pairs_of(self.me, &others, low, self.sig_present());
    }

    fn sig_events(&mut self) -> Vec<pe_seams::SigEvent> {
        self.sigs.take_events()
    }

    fn sig_events_dropped(&self) -> u64 {
        self.sigs.events_dropped()
    }

    /// (M2 F6, fable's gap on the F6 plan) Settled once every present member's `Progress` names this member's chain
    /// at or past its `Leave` (the receipts), or after [`LEAVE_SETTLE_LIMIT_NS`] with someone silent. True when this
    /// member hasn't left. (M3 A8, 1c-2; @world-chunks) That says the chains it closed are there too: a `Leave` links only
    /// after the ends it names ([`Agreement::closed_ends`]).
    ///
    /// Nobody waits for a member that was silent already when the `Leave` went out, once all the others have it: they pass it
    /// on. With nobody else there it is waited for, since the `Leave` would be lost.
    fn leave_settled(&self) -> bool {
        let Some((key, seq, at)) = self.my_leave else { return true };
        let has = |m: &&MemberKey| self.receipts.get(*m).and_then(|r| r.get(&key)).is_some_and(|s| *s >= seq);
        let silent = |m: &&MemberKey| self.last_heard.get(*m).is_none_or(|t| at.saturating_sub(t.0) >= AWAY_NS);
        let (silent, there): (Vec<_>, Vec<_>) = self.cfg.members.iter().filter(|m| **m != self.me).partition(silent);
        let all = if there.is_empty() { silent.iter().all(has) } else { there.iter().all(has) };
        all || self.now.0.saturating_sub(at) >= LEAVE_SETTLE_LIMIT_NS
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

    fn counts(&self) -> AgreeCounts {
        AgreeCounts {
            recasts: self.recasts,
            spill_misses: self.spill_misses.get(),
            defer_store_broken: self.defer_store.as_ref().is_some_and(|st| st.broken()),
            defer_files_leaked: self.defer_store.as_ref().map_or(0, |st| st.leaked()),
            range_answers_above: self.range_above,
            sig_own_off_grid: self.sigs.own_off_grid(),
            rebased: self.rebased,
            heard: self.taken_in,
        }
    }

    fn stats(&self) -> AgreeStats {
        let AgreeCounts {
            recasts,
            spill_misses,
            defer_store_broken,
            defer_files_leaked,
            range_answers_above,
            sig_own_off_grid,
            rebased,
            heard: _,
        } = self.counts();
        AgreeStats {
            members: self.cfg.members.len(),
            quorum: pe_seams::agree::quorum(self.cfg.members.len()),
            final_height: self.final_heads.at.height,
            // No final cut is made (M2 F6; its type went in the cut retirement, 2026-12-17).
            final_frame: None,
            unconfirmed_since: None,
            pending_entries: self.predicted.values().map(|v| v.len()).sum(),
            view: 0,
            recasts,
            implausible: self.implausible.values().sum(),
            spill_misses,
            defer_store_broken,
            defer_files_leaked,
            range_answers_above,
            answers_held: self.answers_held,
            sig_own_off_grid,
            receive_decode_ns: self.receive_times.decode,
            receive_entries_ns: self.receive_times.entries,
            receive_deferred_ns: self.receive_times.deferred,
            receive_other_ns: self.receive_times.other,
            longest_entry_ns: self.receive_times.longest_entry,
            held_ahead: self.held_ahead.len(),
            held_ahead_bytes: self.held_ahead().1,
            log_entries: self.log.held().0,
            log_bytes: self.log.held().1,
            below_floor: self.below_floor,
            range_capped: self.range_capped,
            range_jobs: self.range_jobs.values().map(|q| q.len()).sum(),
            rebased,
            index_entries: self.by_ref.len()
                + self.arrived.len()
                + self.by_seq.values().map(|m| m.len()).sum::<usize>(),
            disk_io: self.disk_io(),
        }
    }

    fn log_notes(&mut self) -> Vec<pe_seams::LogNote> {
        std::mem::take(&mut self.log_keep.notes)
    }

    fn answers_owed(&mut self, owed: BTreeMap<MemberKey, u64>) {
        self.answers_owed = Some(owed);
    }

    fn in_line(&mut self, actions: BTreeMap<MemberKey, u64>) {
        self.in_line = Some(actions);
    }

    fn disk_io(&self) -> pe_seams::DiskIo {
        pe_seams::DiskIo {
            spill: self.spill.as_ref().map(|s| s.borrow().io()).unwrap_or_default(),
            defer: self.defer_store.as_ref().map(|d| d.io()).unwrap_or_default(),
            spill_writer: self.spill.as_ref().map(|s| s.borrow().writer_io()).unwrap_or_default(),
            spill_pending_bytes: self.spill.as_ref().map_or(0, |s| s.borrow().writer_state().0),
            spill_overflows: self.spill.as_ref().map_or(0, |s| s.borrow().writer_state().1),
            spill_bytes: self.spill.as_ref().map_or(0, |s| s.borrow().bytes()),
            spill_free: self.spill.as_ref().and_then(|s| s.borrow().free()),
        }
    }

    fn events(&mut self) -> Vec<AgreeEvent> {
        std::mem::take(&mut self.events)
    }
}

/// One author's lateness samples: the last LATENESS_SAMPLES, and the largest per arrival frame over LATENESS_WINDOW_S.
type LateSamples = (std::collections::VecDeque<u64>, std::collections::VecDeque<(Frame, u64)>);

/// (The trim; @engine-architect's M3) Spilled frames the range jobs may read per tick, all askers together:
/// pe-replica's `RERUN_FEED_SPILLED`, so they add at most about 0.8 ms to a tick [I: 594 frames took 9.36 ms in
/// diverge-eng's measure], beside the replica's own cap on its reads. Not one shared count: the node can't tell the
/// replica's reads through `entries_spilled` from anyone else's. A job the budget stops goes on next tick
/// ([`RangeJob`]).
const SPILL_FRAMES_PER_TICK: u64 = 48;
/// (The trim; @neon-reviewer's Medium 6) Signature checks one message's copies below a floor may cost.
const EQUIVOCATION_CHECKS: usize = 4;
/// (The trim) Spilled frames one asker's job reads before the next asker's turn within a tick (round-robin by asker,
/// @fable-reviewer's and @engine-architect's fairness condition).
const RANGE_SLICE_FRAMES: u64 = 8;

/// (The trim; log-trim-design.md 8) A range ask below a chain's floor, answered from the spill over as many ticks as
/// it takes: the spill's frames are read upward from `at`, [`SPILL_FRAMES_PER_TICK`] a tick for all jobs together,
/// and the answer goes once it is whole. One job per (asker, chain): an ask from the same seq joins it, another
/// replaces it.
struct RangeJob {
    key: ChainKey,
    from_seq: u64,
    /// At most this many entries (the serving budget took them when the job opened).
    count: usize,
    /// The next spill frame to read.
    at: Frame,
    /// The chain's entries from `from_seq` read off the spill so far.
    found: BTreeMap<(u64, EntryRef), SignedEntry>,
    /// What the index held from `from_seq` when the job opened (entries kept below the floor, late-linked ones, the
    /// chain above the floor): an entry pruned while the job runs is still answered.
    memory: Vec<SignedEntry>,
    /// The seqs `found` and `memory` hold, and the first one from `from_seq` they don't: where the read skips to.
    seqs: BTreeSet<u64>,
    missing: u64,
}

/// (S2 v1.29; the rung-2 item) Each chain's entries in `log` past `heads` (from a chain's start where `heads` doesn't
/// name its id) and up to its linked tip `tip` (the hostile-hole item: nothing past it is served yet), read by seq
/// ([`ChainLog::after_by_seq`]) so a fork past the head doesn't stop it, with a stamp below `below`, as (chain, seq,
/// stamp), sorted (@shader-lang's read). A key whose chain id `heads` names under
/// another author is skipped, as a cut skips it (`cuts::build`: it can't link to the real chain's start, so no cut
/// includes those entries), or a forger's entries would be noted as the honest chain's (@shader-lang's review of
/// 0e35326cc). Only the entries `keep` passes: the member filter's served ones (M2 F4b).
///
/// (M2 F6, the donor's history ask, @engine-architect) The read stops at the first seq whose every entry is stamped at
/// or above `below`. It rests on one invariant: a chain's served stamps never go down along its seqs (a back-stamped
/// entry is void and never served; `Node::repredict` asserts it as it records the chain's high stamp). So every served
/// entry past that seq, on any branch, is stamped at or above `below`, and the read costs the answer, not the chain's
/// whole tail. A back-stamped entry past that seq is no longer listed: it was never served. Stopping at `tip` too
/// leaves out only entries not served yet, so the donor's history ask, which shares this read, loses nothing this
/// machine has stepped.
pub(crate) fn past_by_chain(
    log: &ChainLog,
    heads: &[pe_seams::ChainHead],
    below: Frame,
    tip: impl Fn(&ChainKey) -> u64,
    path: impl Fn(&ChainKey, u64, &pe_seams::EntryRef) -> Option<Frame>,
    keep: impl Fn(&SignedEntry) -> bool,
) -> Vec<(pe_seams::ChainId, u64, Frame)> {
    past_by_chain_counted(log, heads, below, tip, path, keep).0
}

/// [`past_by_chain`], with how many entries it read (tests: the read costs the answer).
pub(crate) fn past_by_chain_counted(
    log: &ChainLog,
    heads: &[pe_seams::ChainHead],
    below: Frame,
    tip: impl Fn(&ChainKey) -> u64,
    path: impl Fn(&ChainKey, u64, &pe_seams::EntryRef) -> Option<Frame>,
    keep: impl Fn(&SignedEntry) -> bool,
) -> (Vec<(pe_seams::ChainId, u64, Frame)>, usize) {
    let mut out = Vec::new();
    let mut read = 0usize;
    for key in log.keys() {
        let named = heads.iter().find(|h| h.chain == key.chain);
        if named.is_some_and(|h| h.author != key.author) {
            continue;
        }
        let from = named.map_or(0, |h| h.seq);
        // (The trim; @engine-architect's High on log-trim draft 1) Past a head below the chain's floor, what this
        // machine linked there is on disk, not in the log: one item stands for it, at the lowest stamp any of it can
        // carry (ChainLog::low_stamp; stamps never decrease along a valid chain), so the import errs toward not
        // serving. The entries still held below the floor (GovOps, a linked head) are read on below, by seq: pruned
        // ones left the log's seq index, so the read visits only those (@neon-reviewer's Medium 5). What a member still did after
        // it was taken out isn't lacked by anybody: no world has stepped it.
        if from < log.served_floor(&key)
            && let Some(low) = log.low_stamp(&key, from + 1)
            && low < below
        {
            out.push((key.chain, from + 1, low));
        }
        let top = tip(&key);
        let mut highs = BTreeMap::new();
        for (_, es) in log.after_by_seq(&key, from).take_while(|(s, _)| *s <= top) {
            read += es.len();
            if stamped_past(&key, &es, below, &path) {
                break;
            }
            for e in es {
                let back = back_stamped(log, &key, e, &path, &mut highs);
                if e.entry.stamp < below && !back && keep(e) {
                    out.push((key.chain, e.entry.seq, e.entry.stamp));
                }
            }
        }
    }
    out.sort();
    out.dedup();
    (out, read)
}

/// The walks' stop at one seq (stamps never decrease along a chain): the path's entry there is stamped at or past
/// `below`, judged by the copy whose path slot answers (`path`), or by every copy where none does (no slot: below the
/// base, or a hand-built log). Otherwise a fork's losing copy stamped below `below` carries the read past its seq, and
/// a hostile author signing one at each seq would carry every read on to the chain's tip until the trim drops them
/// (@fable-reviewer's low).
fn stamped_past(
    key: &ChainKey,
    es: &[&SignedEntry],
    below: Frame,
    path: &impl Fn(&ChainKey, u64, &pe_seams::EntryRef) -> Option<Frame>,
) -> bool {
    match es.iter().find(|e| path(key, e.entry.seq, &e.id()).is_some()) {
        Some(on) => on.entry.stamp >= below,
        None => es.iter().all(|e| e.entry.stamp >= below),
    }
}

/// (S2 v1.33) [`past_by_chain`] from per-chain starts: for a chain in `reads`, its entries inside each hole range, then
/// every seq past its `after`; any other chain from its start. A chain is a read's when its id and author both match;
/// one whose id a read names under another author is skipped, as a named head does in [`past_by_chain`]. The same stop:
/// a chain's walk past `after` ends at its first seq whose entries are all stamped at or past `below` (stamps rise with
/// seq on a chain). Nothing past the chain's linked tip `tip` is read, in a hole range or past `after` (the
/// hostile-hole item): it isn't served yet, and the reader's `after` never passes it, so the read after it links finds
/// it.
pub(crate) fn past_from(
    log: &ChainLog,
    reads: &[pe_seams::ChainRead],
    below: Frame,
    tip: impl Fn(&ChainKey) -> u64,
    path: impl Fn(&ChainKey, u64, &pe_seams::EntryRef) -> Option<Frame>,
    keep: impl Fn(&SignedEntry) -> bool,
) -> Vec<(MemberKey, pe_seams::ChainId, u64, Frame)> {
    past_from_counted(log, reads, below, tip, path, keep).0
}

/// [`past_from`], with how many entries it read (tests: the read costs what's new, not the chain).
pub(crate) fn past_from_counted(
    log: &ChainLog,
    reads: &[pe_seams::ChainRead],
    below: Frame,
    tip: impl Fn(&ChainKey) -> u64,
    path: impl Fn(&ChainKey, u64, &pe_seams::EntryRef) -> Option<Frame>,
    keep: impl Fn(&SignedEntry) -> bool,
) -> (Vec<(MemberKey, pe_seams::ChainId, u64, Frame)>, usize) {
    let mut out = Vec::new();
    let mut read = 0usize;
    for key in log.keys() {
        let named = reads.iter().find(|r| r.chain == key.chain && r.author == key.author);
        if named.is_none() && reads.iter().any(|r| r.chain == key.chain) {
            continue;
        }
        let mut groups: Vec<Vec<&SignedEntry>> = Vec::new();
        let top = tip(&key);
        if let Some(r) = named {
            for &(from, to) in &r.holes {
                let inside = log.after_by_seq(&key, from.saturating_sub(1)).take_while(|(s, _)| *s < to && *s <= top);
                groups.extend(inside.filter(|(s, _)| *s >= from).map(|(_, es)| es));
            }
        }
        let from = named.map_or(0, |r| r.after);
        // (The trim) Past a start below the chain's floor, as `past_by_chain`: one item stands for the pruned entries, at
        // the lowest stamp any of them can carry, but at the floor's seq (the highest pruned), so the reader's next
        // start is past them in one read and its note gains one item, not one per pruned seq (@engine-architect).
        let floor = log.served_floor(&key);
        if from < floor
            && let Some(low) = log.low_stamp(&key, from + 1)
            && low < below
        {
            out.push((key.author, key.chain, floor, low));
        }
        for (_, es) in log.after_by_seq(&key, from).take_while(|(s, _)| *s <= top) {
            let done = stamped_past(&key, &es, below, &path);
            groups.push(es);
            if done {
                break;
            }
        }
        let mut highs = BTreeMap::new();
        for es in groups {
            read += es.len();
            for e in es {
                let back = back_stamped(log, &key, e, &path, &mut highs);
                if e.entry.stamp < below && !back && keep(e) {
                    out.push((key.author, key.chain, e.entry.seq, e.entry.stamp));
                }
            }
        }
    }
    out.sort();
    out.dedup();
    (out, read)
}

/// (The hostile-hole item; @design-reviewer's rule, with @fable-reviewer and @engine-architect, 2026-12-17) Whether `e`
/// is back-stamped: stamped below its chain's highest stamp through its predecessor, along its own links
/// ([`ChainLog::high_through`]; where the predecessor is at or below the floor, the pruned entries' high,
/// [`ChainLog::pruned_high`]). Such an entry is void wherever it links, so `entries_at` never serves it, and a copy that
/// never links (a fork's loser) is judged the same way. Judged on the stamps, with no record the trim drops: a void's
/// record (`void_reasons`) goes once the kept frame passes its stamp, while the entry stays at the tip. The predecessor's
/// stamp alone isn't enough (seq n void at 5, then n + 1 at 6 below the high of 10). `highs` holds, for one read, each
/// entry's high through itself. The entry's own slot on the node's path answers first (below). Otherwise the
/// predecessor's high comes from, in turn: that cache; the node's predicted path
/// (`path`, [`Node::path_high`]: one lookup, and the only answer on a joiner, whose log holds nothing below its base
/// head, @fable-reviewer); the floor's pruned high where the predecessor is the floor entry itself (@design-reviewer's
/// Low: not any entry at or below the floor); a walk back along the log, which starts from the pruned high, so an
/// entry held below the floor with a held predecessor off the path is judged against later stamps (the read's
/// stand-in item below the floor covers that range anyway). A high not known answers false: listed, the safe side,
/// and the node, knowing no high either, serves it.
fn back_stamped(
    log: &ChainLog,
    key: &ChainKey,
    e: &SignedEntry,
    path: &impl Fn(&ChainKey, u64, &pe_seams::EntryRef) -> Option<Frame>,
    highs: &mut BTreeMap<pe_seams::EntryRef, Frame>,
) -> bool {
    // The node's slot for the entry itself, when it linked on the path: the high a back-stamp was judged against
    // (above its stamp), or a served entry's high through itself (never above it). A void entry is in no frame's list,
    // so the trim never prunes it: once its served neighbours are pruned it sits below the floor with its predecessor
    // gone, and only this slot still judges it (@fable-reviewer and @engine-architect, 2026-12-17).
    if let Some(h) = path(key, e.entry.seq, &e.id()) {
        highs.insert(e.id(), h.max(e.entry.stamp));
        return e.entry.stamp < h;
    }
    let before = e.entry.prev.and_then(|p| {
        if let Some(h) = highs.get(&p) {
            return Some(*h);
        }
        let seq = e.entry.seq.checked_sub(1)?;
        let at_floor = seq == log.floor(key) && log.floor_id(key) == Some(p);
        let h = path(key, seq, &p)
            .or_else(|| if at_floor { log.pruned_high(key) } else { None })
            .or_else(|| log.high_through(key, p));
        if let Some(h) = h {
            highs.insert(p, h);
        }
        h
    });
    highs.insert(e.id(), before.map_or(e.entry.stamp, |h| h.max(e.entry.stamp)));
    before.is_some_and(|h| e.entry.stamp < h)
}

/// An entry the member filter holds: its id, author, chain and seq.
type HeldEntry = (EntryRef, MemberKey, pe_seams::ChainId, u64);

/// A set of seqs kept as inclusive ranges, by each one's first seq: none touch or overlap.
#[derive(Debug, Default)]
struct SeqRanges(BTreeMap<u64, u64>);

impl SeqRanges {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The range holding `seq`, if one does.
    fn range_of(&self, seq: u64) -> Option<(u64, u64)> {
        self.0.range(..=seq).next_back().map(|(a, b)| (*a, *b)).filter(|(_, b)| seq <= *b)
    }

    fn contains(&self, seq: u64) -> bool {
        self.range_of(seq).is_some()
    }

    fn insert(&mut self, seq: u64) {
        if self.contains(seq) {
            return;
        }
        // Joined with the range ending just below it and the one starting just above it.
        let below = seq.checked_sub(1).and_then(|q| self.range_of(q));
        let above = seq.checked_add(1).and_then(|q| self.0.remove(&q));
        self.0.insert(below.map_or(seq, |(a, _)| a), above.unwrap_or(seq));
    }

    fn remove(&mut self, seq: u64) {
        let Some((a, b)) = self.range_of(seq) else { return };
        self.0.remove(&a);
        if a < seq {
            self.0.insert(a, seq - 1);
        }
        if seq < b {
            self.0.insert(seq + 1, b);
        }
    }

    /// How many of `from..=to` it holds.
    fn count(&self, from: u64, to: u64) -> u64 {
        if to < from {
            return 0;
        }
        let first = self.range_of(from).map_or(from, |(a, _)| a);
        self.0.range(first..=to).map(|(a, b)| (*b).min(to) - (*a).max(from) + 1).sum()
    }
}

/// What each member of `table` holds, with the rights it gives them.
fn roles_held(table: &GovTable) -> BTreeMap<MemberKey, (pe_seams::Held, u32)> {
    table.all_rights().map(|(k, rights)| (k, (table.members()[&k].held, rights))).collect()
}

/// The member filter's judgement (M2 F4b): of frame `f`'s entries `v`, in order, those whose author is a member at
/// the entry's place in `fold` (served), and the ids, authors, chains and seqs of the rest (held). A first-phase entry
/// is judged against the table at `f`, any other against the table just before its place, as the world applies them.
fn members_only(
    fold: &pe_seams::Membership,
    first: fn(&SignedEntry) -> bool,
    f: Frame,
    v: Vec<SignedEntry>,
) -> (Vec<SignedEntry>, Vec<HeldEntry>) {
    let mut held: Vec<HeldEntry> = Vec::new();
    let mut served = Vec::with_capacity(v.len());
    for e in v {
        let author = e.entry.author;
        let place = (!first(&e)).then(|| pe_seams::gov_place(&e));
        let member = fold.is_member_at_place(&author, f, place.as_ref());
        if member {
            served.push(e);
        } else {
            held.push((e.id(), author, e.entry.chain, e.entry.seq));
        }
    }
    (served, held)
}

#[cfg(test)]
mod seq_ranges_tests {
    /// The ranges answer as a plain set does, whatever the order of inserts and removes, and none touch.
    #[test]
    fn seq_ranges_count_as_a_set_does() {
        let mut r = super::SeqRanges::default();
        let mut set = std::collections::BTreeSet::new();
        let mut x = 7u64;
        for _ in 0..4_000 {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let q = 1 + (x >> 33) % 40;
            // Two inserts to a remove, so runs form and split.
            if (x >> 50) % 3 < 2 {
                r.insert(q);
                set.insert(q);
            } else {
                r.remove(q);
                set.remove(&q);
            }
            let (a, b) = (1 + (x >> 40) % 40, 1 + (x >> 45) % 40);
            let want = if a <= b { set.range(a..=b).count() as u64 } else { 0 };
            assert_eq!(r.count(a, b), want, "{a}..={b} of {r:?}");
            assert_eq!((r.contains(a), r.is_empty()), (set.contains(&a), set.is_empty()), "{a} of {r:?}");
            let runs: Vec<(u64, u64)> = r.0.iter().map(|(a, b)| (*a, *b)).collect();
            assert!(runs.iter().all(|(a, b)| a <= b) && runs.windows(2).all(|w| w[0].1 + 1 < w[1].0), "{r:?}");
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
