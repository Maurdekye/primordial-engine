//! Seam S3, agreement: agreed cuts at fixed membership (plan 3.2; models/cuts; divergence.md 11.2; the harness's
//! DESIGN.md 10).
//!
//! Version tags below are S3's. S3 v1.20 has two parts, landed separately: (a) [`Agreement::not_heard`] and
//! [`NotHeard`], for "not responding"; (b) the v0.1.3 no-late text (no entry is late, pending entries applied at their
//! stamp, the admission frame).
//!
//! - **Sans-IO, no hidden inputs:** no wall clock, no unseeded randomness, no iteration order that reaches an
//!   output. Time comes in as [`HostTime`]; the frame comes from pe-net's clock model through [`FrameClock`]; keys and
//!   the seed come in pe-agree's configuration.
//! - **Quorum:** `t = floor((n-1)/3)`, `q = floor((n+t)/2) + 1` ([`quorum`]); Byzantine members are modelled only at
//!   `n >= 4`.
//! - **Votes are over (cut, the voter's own root)**, so a cut is final only with a root that a quorum computed for
//!   itself. A member whose root differs still votes; its vote counts for nothing, and everyone sees it. When no root
//!   can reach a quorum, [`AgreeEvent::RootSplit`]. After a repair the driver votes again ([`Agreement::vote`]).
//! - **Cuts** come on a fixed cadence (a duration, a world setting), carry the line id, and name per author the last
//!   entry they include.
//! - **Dissemination before finality** (S3 v1.1, RULINGS.md): an entry held by any honest member of a log is held by
//!   each honest member of that log before that member reports the first cut that includes it through
//!   [`EntrySource::final_cut`], or reports a verdict on it under that cut ([`AgreeEvent::Voided`]). The promise is
//!   per member, not a barrier: one honest member may report a cut while another is still fetching its entries. So
//!   honest members apply and void the same entries, at the same cut. An entry that only its faulty author holds is
//!   out of scope. pe-agree relays each new entry once (the fast path), and keeps the promise by fetching what a cut
//!   names, from any voter, before it reports the cut.
//! - **Only an included entry can be void** (S3 v1.1): a cut voids the back-stamped entries it includes
//!   ([`VoidReason`]). **No entry is late** (S3 v1.20; the user's stamps-alone ruling, v0.1.3 design note 5): an
//!   entry stamped below a final cut's frame that no final cut includes yet is pending, and applied at its stamp on
//!   every member that holds it ([`EntrySource::entries_at`]), and the first cut whose head passes it makes it final
//!   at its stamp, with no verdict from its lateness. Frames below the final frame therefore change when it arrives;
//!   the replica re-runs them ([`EntrySource::take_changed_from`], [`EntrySource::horizon`]). pe-agree never voids as
//!   [`VoidReason::Late`] and never refuses [`SubmitError::TooLate`]. Two different entries at one seq of a chain are
//!   a fork fault, never two pending entries.
//! - **No cut without its entries** (S3 v1.1): [`Agreement::wants_roots`] and [`EntrySource::final_cut`] never hand
//!   over a cut unless this member holds every entry it newly includes, void ones among them: for each author,
//!   every entry after the head the previous final cut named, up to the head this cut names. The d1 rule is S3's
//!   alone. The replica can't check it, because a cut may include void entries that [`EntrySource::entries_at`]
//!   rightly leaves out, so it relies on this line.
//! - **A cut's root is a function of the cut and its ancestry** (S3 v1.4; @coordinator-opus, after
//!   @harness-eng's pipelined-void repro): for every cut handed over for roots, and every final cut,
//!   [`crate::EntrySource::entries_for_cut`] answers exactly what the final log yields at that cut were it final:
//!   the same entries, verdicts and order, so the root a quorum certifies is the one the final log replays to. (S3
//!   v1.20) With no late verdict, a cut's verdicts depend on its parent only through forks, while a cut's order
//!   still picks between two forked entries. Nothing speculative enters [`crate::EntrySource::entries_at`] or the
//!   pending set; two candidates at one height each get their own answer.
//! - **Retention for rung 1** (S3 v1.2): the replica tells S3 what it still needs
//!   ([`EntrySource::keep_final_from`]): `Cv`'s frame, for rung 1's replay, and its floor, for re-simulation, both
//!   forward only. S3 never trims a final entry at or above the floor except by the time cap: `T_diverge` (one
//!   minute, the user's divergence bound, divergence.md 14) plus `T_keep`, behind the frame of this member's final
//!   cut, in frames at the world's `SimRate`, never a fixed frame count. Below the floor it keeps from `Cv` on,
//!   unless the time cap or a byte limit (so a busy minute can't grow without bound) trimmed past it. It may trim at
//!   any time, a running replay included: the replica copes ([`crate::Replica::advance`]), so S3 never waits for it.
//!   [`EntrySource::kept_from`] reports what is kept, truthfully, and [`EntrySource::entries_at`] answers `None`
//!   below it. The window serves rung 1, and a merge only while it lasts ([`Agreement::final_entries`]); the world
//!   record on disk is separate and not bounded by it. (S3 v1.20) It also keeps from the tail the replica names
//!   ([`EntrySource::keep_from`]) for its history below the floor, and the entries below what it keeps in memory
//!   are read from the entry log on disk ([`EntrySource::entries_spilled`]).
//! - **Membership changes at a final cut** (S3 v1.7; agreement.md 8, `Leave` first): a member leaves by submitting
//!   a `Leave` entry (class Protocol), its last. The members change only when the reconfiguring cut E that makes it
//!   effective is final ([`Agreement::members`] answers the new epoch's from then on), and E is the last cut of the
//!   epoch's final log: its suffix cuts are never reported. Entries of the leaver after its `Leave` are void as
//!   [`VoidReason::AfterLeave`]; the world side (hands, claims, permissions) is the replica's, from the same entry.
//!   A leaver quits once [`Agreement::leave_settled`]: every remaining member has E final.
//! - **Admission** (S3 v1.10; agreement.md 8): an admin admits a key with an `Admit` entry (class Protocol; payload
//!   [`crate::gov::Admit`]), decided by the pure governance fold [`crate::gov::GovState::step`] at its place in the
//!   final log, the same at every member: void as [`VoidReason::NotAuthorized`] or [`VoidReason::NoChange`], or
//!   effective, and then the key is a member from the next epoch on. The joiner starts from the inviter's start record
//!   (pe-agree's epoch certificate), which the inviter's app sends it (app.md 4): S3 v1.11's
//!   [`Agreement::epoch_start`], beside [`Agreement::epoch`], which an invite pins.
//! - **Silent members** (S3 v1.14; agreement.md 8): a member that hears nothing new signed by k for the silence time
//!   signs a vote, `Remove{k, Silent}` ([`crate::gov::Remove`]), offered by [`Agreement::take_protocol`]. The vote that
//!   brings the epoch's tally to a quorum takes k out as an admin's `Remove` does; the world follows by the remaining
//!   members' `Remove{k, Departed}`, effective only while k awaits departure (removed by the tally, no `Departed{k}`
//!   effective since; [`Agreement::awaiting_departure`]). Vote era: gone in M2 F6, where no source offers either, and
//!   another key's `Departed` is an admin's alone (the coordinator's ruling (a) of 2026-12-10).
//! - **A cut's identity is its [`CutRef`]: line, height and frame** (S3 v1.7): heights go on across a membership
//!   change, so the old epoch's suffix cuts and the new epoch's first cuts share heights with different frames.
//!   Never key a cut on its height alone.
//! - **[`Agreement::receive`] never panics** on any bytes: bad bytes are `Err(Fault)` naming the sender, and an event.
//! - **The `mutants` feature** with named mutations lives in pe-agree (and pe-diverge, pe-world for their rules), never
//!   here: inert unless the node's configuration names one, and never in a production build.
//!
//! **Provisional in v0:** everything below quorum (unconfirmed play, the one-minute bound, line divergence) and the
//! merge events are named but their payloads are v1's (WS-model v3, M3). pe-agree's own message codec (proposals,
//! votes, timeouts, certificates) is pe-agree's, not a seam; its test-util export is @world-chunks's call.

use bytes::Bytes;

use crate::entry::{Entry, EntryError, SignedEntry};
use crate::frames::{PairView, SigEvent, SigPoint};
use crate::ids::{ChainId, EntryRef, Frame, Hash, LineId, MemberKey};
use crate::replica::EntrySource;
use crate::time::HostTime;
use crate::transport::{FrameClock, Lane, PeerId};

/// The quorum at `n` members (D80 (b); coordinator ruling 2026-11-10): 2 at n = 2 or 3, 3 at 4, 4 at 5 or 6, 5 at 7.
pub fn quorum(n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let t = (n - 1) / 3;
    (n + t) / 2 + 1
}

/// (The pe-log trim; @coordinator-opus's ruling on log-trim section 4, design note 5.4 draft 4l) How far back a fork
/// still moves a chain's prediction, seconds: no refork for a fork whose linked entry is stamped below the later of
/// (present less this) and the member's kept frame. A protocol constant, so members cut off alike up to their
/// presents, whatever memory each keeps; it also caps how deep a cheater can force everyone to re-run. It lives here
/// so that S2 reads it without depending on S3's implementation; pe-agree re-exports it.
pub const REFORK_WINDOW_S: f64 = 60.0;

/// `keep_s` must be at least [`REFORK_WINDOW_S`] plus this, so an entry inside the window is still in memory.
pub const REFORK_MARGIN_S: f64 = 5.0;

/// (Outcomes floor; @coordinator-opus's ruling on @engine-architect's design, 2026-12-16) How far below its present a
/// replica keeps the outcome it told for each entry, seconds: the refork window plus the margin `keep_s` gets. A late
/// entry the agreement still reforks for is inside it, so its corrections are itemised; a re-step older than it and
/// below the final frame told (a divergence repair's) is told coarsely
/// ([`crate::view::FrameView::unlisted_corrections`]).
pub const OUTCOMES_WINDOW_S: f64 = REFORK_WINDOW_S + REFORK_MARGIN_S;

/// The payload of a member's graceful leave (agreement.md 8): a [`Class::Protocol`](crate::Class::Protocol) entry
/// signed by the leaver, and the last entry of its chain. S2's replica applies its world side live at the entry's
/// stamp, like any entry (pe-world's `World::leave`): a void drops it, and the re-simulation brings the leaver's
/// hands back. Once a final cut includes it, S3 starts the next epoch without the leaver. S3 voids it with
/// [`VoidReason::LastMember`] when it would empty the epoch, and any later entry of the leaver with
/// [`VoidReason::AfterLeave`]. It lives here so that S2 reads it without depending on S3's implementation; pe-agree
/// re-exports it.
pub const LEAVE: &[u8] = b"pe.agree.leave.v1";

/// Whether `e` is a `Leave` ([`LEAVE`]).
pub fn is_leave(e: &SignedEntry) -> bool {
    e.entry.class == crate::entry::Class::Protocol && e.entry.payload[..] == *LEAVE
}

/// Why [`Agreement::rebase`] didn't start from an image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RebaseError {
    /// This source can't start from an image (the default: stand-ins and sources without it).
    Unsupported,
    /// The table doesn't fold (a key twice, or no member).
    Table(String),
    /// The heads don't match the image (a chain twice, or an author the table doesn't name at or before `frame`).
    Heads(String),
    /// This member has already started past `frame`.
    Behind { started: Frame },
}

/// One author's last entry that a cut includes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChainHead {
    pub chain: ChainId,
    pub author: MemberKey,
    pub seq: u64,
    pub entry: EntryRef,
}

/// A cut's address: its line and height, and the frame it closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CutRef {
    pub line: LineId,
    pub height: u64,
    pub frame: Frame,
}

/// A cut: a frame `f`, and for each author the last entry included. It covers the entries stamped below `f` that it
/// includes; an entry it includes that is back-stamped is void ([`VoidReason`]). An entry stamped below a final
/// cut's frame that the cut does not include is not void but pending, until a later cut includes it (S3 v1.1), and
/// applied at its stamp meanwhile (S3 v1.20).
/// The root it is final with is in [`FinalCut`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cut {
    pub at: CutRef,
    /// Sorted by chain id; one head per chain that has entries in the cut or before it.
    pub heads: Vec<ChainHead>,
}

impl Cut {
    /// Whether the cut includes the entry at (chain, seq).
    pub fn includes(&self, chain: &ChainId, seq: u64) -> bool {
        match self.heads.binary_search_by(|h| h.chain.cmp(chain)) {
            Ok(i) => seq <= self.heads[i].seq,
            Err(_) => false,
        }
    }
}

/// A final cut: the cut, the root its quorum voted with, and the quorum's signatures over (cut, root).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinalCut {
    pub cut: Cut,
    pub root: Hash,
    /// The voters whose votes carried `root`, with their signatures, sorted by key.
    pub voters: Vec<(MemberKey, crate::entry::Signature)>,
}

/// A member's last self-test verdict, carried in its votes and self-test reports, so a tie at n = 2 can be broken by
/// the member whose guard passed (divergence.md 5, step 2). A verdict names the split it was run for (S3 v1.3; L4',
/// @coordinator-opus): a verdict from an earlier split episode never counts for this one, and a member
/// picks only once every voter in the split holds a verdict whose [`SelfTest::split`] is that split's cut.
///
/// A member runs the self-test once per split episode, and its verdict is final for that split. A second, different
/// verdict from one member for one split is equivocation ([`FaultKind::Equivocation`]): agreement shows that member
/// as `Failed` and reports the fault, so `Failed` wins whatever order the verdicts arrive in, and every member's
/// pick is the same (@design-reviewer's Medium on S3 v1.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SelfTest {
    #[default]
    NotRun,
    Passed {
        split: CutRef,
    },
    Failed {
        split: CutRef,
    },
}

impl SelfTest {
    /// The split cut the verdict was run for; `None` before any self-test.
    pub fn split(&self) -> Option<CutRef> {
        match *self {
            SelfTest::NotRun => None,
            SelfTest::Passed { split } | SelfTest::Failed { split } => Some(split),
        }
    }
}

/// What became of a vote ([`Agreement::vote`], S3 v1.3; @coordinator-opus).
#[must_use = "the vote may not have been cast in this view"]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VoteResult {
    /// Cast in the cut's current view.
    Voted,
    /// This member already voted in the cut's current view. The new root counts only from the next view; agreement
    /// sends the self-test verdict now as a signed self-test report (a Protocol-lane message naming the split cut, not
    /// a vote: lock and finality do not change). A driver revoting after a repair expects this, and it is no error.
    AlreadyVotedThisView,
    /// Not votable: the cut is final or unknown, is not the current view's proposal, failed its check or still has
    /// entries being fetched, or lies past a vote hold ([`Agreement::hold_votes_from`]).
    NotVotable,
}

/// A message to send, on a lane, to one peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub to: PeerId,
    pub lane: Lane,
    pub bytes: Bytes,
}

/// Why a peer's bytes were refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FaultKind {
    /// Not a well-formed message or entry.
    Malformed,
    /// Over a size or count limit.
    TooLarge,
    /// A signature that does not verify.
    BadSignature,
    /// Signed for another line.
    WrongLine,
    /// From, or naming, a key that is not a member.
    NotMember,
    /// Two different entries at one (chain id, seq), or two different self-test verdicts from one member for one
    /// split ([`SelfTest`]): proof against the author.
    Equivocation,
    /// Beyond the author's entry rate.
    RateExceeded,
    /// Breaks a rule of the cut protocol (a vote for an unchecked cut, a stale view, ...).
    Protocol,
    /// (Stamp-ahead item) Stamped further past this member's present than `stamp_ahead_s`: held back from effect until
    /// the present comes within reach. Only in [`AgreeEvent::Refused`], never a [`Fault`]: a fast clock raises it too.
    StampAhead,
}

/// A peer's bad input. Never a panic; also raised as [`AgreeEvent::Fault`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    pub from: PeerId,
    /// The author it implicates, if not the sender.
    pub author: Option<MemberKey>,
    pub kind: FaultKind,
    pub detail: String,
}

impl Fault {
    pub fn entry(from: PeerId, e: EntryError) -> Fault {
        Fault { from, author: None, kind: FaultKind::Malformed, detail: format!("{e:?}") }
    }
}

/// Why a local entry was not accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitError {
    /// (M2 F6) A joiner's node that has no base yet ([`crate::agree::Agreement`]'s `rebase` hasn't run): it signs
    /// nothing until it starts from its image.
    NoBase,
    /// The envelope is not this member's next entry (wrong author, chain, seq or prev).
    NotNext,
    Shape(EntryError),
    /// Stamped below the newest final cut's frame. (S3 v1.20) pe-agree never returns it: an entry stamped below the
    /// final frame is applied at its stamp. It stays for sources that still void late entries (the lockstep harness,
    /// pe-app's stand-in).
    TooLate,
    /// (S3 v1.7; agreement.md 3, outage item, @api-eng.) Stamped below this member's own chain's last
    /// stamp: `submit` refuses it, so an honest member never signs an entry that would be void as
    /// [`VoidReason::BackStamped`] (its frame clock stepped back). Retryable once this member's present has passed its
    /// chain's last stamp, a frame or so after a clock step back. Since the split-on-proof item, also stamped below the
    /// highest frame the driver reported as stepped, or below this member's admission: the next-stamp frame its
    /// announcements promise (S3 v1.22), so an honest member never signs an entry that breaks that promise.
    BelowOwnStamp,
    /// (Stamp-ahead item) Stamped further past this member's present than its `stamp_ahead_s`: the others would hold it
    /// back. Retryable at a lower stamp.
    StampAhead,
    /// (S3 v1.7; agreement.md 8.) After this member's own `Leave`: `submit` refuses anything after it, which would be
    /// void as [`VoidReason::AfterLeave`]. Not retryable in this epoch.
    AfterLeave,
    /// (S3 v1.18; agreement.md 3, "Implausible chains".) This member has signed its rate's worth of entries for the
    /// stamps so far (the burst, refilled at the rate per frame of stamp): signing more would make its chain
    /// implausible to the others. Retryable at a later stamp, a frame or so on. Since S3 v1.24 (v0.1.3 P2-2) never for
    /// a `Class::Input` entry: a player's input is signed even past the own budget (and the chain may then be found
    /// implausible, which removes nobody); API and script callers, every other class, still get it.
    OverRate,
}

/// Why the member filter holds an entry (M2 F4b; [`AgreeEvent::Held`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HoldReason {
    /// Its author has no row in the membership fold's table at the entry's place: not yet admitted, or out by a
    /// `Leave` or a kick at or before it.
    NotMemberAtPlace,
}

/// What agreement reports. Part of the harness's one trace vocabulary ([`crate::TraceEvent`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgreeEvent {
    /// A proposal for a cut was made or received.
    Proposed { cut: CutRef, proposer: MemberKey },
    /// This member voted, with its root.
    Voted { cut: CutRef, root: Hash, self_test: SelfTest },
    /// A cut is final on the line, with the root a quorum computed for itself, and who voted for it. The replica's
    /// source reports it as its final cut only once this member holds every entry it names, void ones included
    /// ([`EntrySource::final_cut`]).
    CutFinal { cut: CutRef, root: Hash, voters: Vec<MemberKey> },
    /// Votes for one cut split so that no root can reach a quorum; every member sees who holds which root, with each
    /// voter's self-test verdict, for the tie rule at n = 2 (divergence.md 5).
    ///
    /// Emitted again whenever a voter's verdict for this split arrives, by vote or by self-test report, with every
    /// voter's verdict for this split. A verdict is final for its split ([`SelfTest`]); a second, different one from the
    /// same member is equivocation, shown as `Failed`, so every member shows the same verdicts whatever order they
    /// arrive in. The newest `RootSplit` for a cut supersedes the earlier ones (S3 v1.3), so whatever counts splits
    /// counts distinct cuts. A report never changes a vote: roots count only from votes, a report changes only the
    /// verdict shown here, it is signed over (line, the split cut, the verdict), and one from a member that did not
    /// vote on the cut is ignored (@world-chunks).
    RootSplit { cut: CutRef, roots: Vec<(Hash, Vec<(MemberKey, SelfTest)>)> },
    /// A final cut voided an entry (stamped below its author's previous stamp, or a membership rule's no effect).
    /// Queued no later than the call in which [`EntrySource::final_cut`] first reports `cut`, so a driver that acts
    /// when `final_cut` moves has the cut's voids already drained, while a `CutFinal` event may come a tick or more
    /// before them (S3 v1.6; @design-reviewer's Medium on app.md draft 5).
    Voided {
        entry: EntryRef,
        author: MemberKey,
        reason: VoidReason,
        /// The final cut that decided it: a void is decided by a cut, never by arrival, and every member names the same
        /// cut for it (the harness's P4; @harness-eng).
        cut: CutRef,
    },
    /// The member filter (M2 F4b): an entry held here isn't served, since its author is not a member at the entry's
    /// place in the membership fold. Not a void: a late membership entry (an `Admit`, or a kick that loses its effect)
    /// can serve it after all ([`AgreeEvent::Served`]). Each held entry is reported once until it is served.
    Held { entry: EntryRef, author: MemberKey, reason: HoldReason },
    /// An entry reported [`AgreeEvent::Held`] is served after all, and the replica applies it from its stamp.
    Served { entry: EntryRef, author: MemberKey },
    /// An entry was refused before ordering (bad signature, wrong line, rate).
    Refused { entry: EntryRef, author: MemberKey, kind: FaultKind },
    /// `author` signed two entries at one place of its chain `chain`: a fork at `seq`, proof against it. Raised once per
    /// new branch this member takes in at that seq (two branches: once; a third: again, at the same seq), so a reader
    /// counting forks counts the distinct seqs. Since M2 F6 every member that links past a fork records it (its
    /// branches go to every member), takes the fork rule's choice, and its author holds h until an admin kicks it.
    Equivocation { author: MemberKey, chain: ChainId, seq: u64 },
    /// (M2 F6, @engine-architect's (a) on the hole scenario) `author` broke its stamping promise: it announced chain
    /// `chain` held through some seq with next-stamp frame `next` (on its own authenticated link), and this member
    /// holds its entry `seq` beyond that head stamped at `stamp`, below `next`. An honest author never stamps below its
    /// announced next. From then on this member counts none of `author`'s announcements, so h waits on its real
    /// entries. Raised once per author. For admins: a hostile member holds settled until an admin kicks it.
    BrokenPromise { author: MemberKey, chain: ChainId, seq: u64, stamp: Frame, next: Frame },
    /// (M2 F5 D, design note 6.2; raised by pe-agree's node from its `rebase`) This member holds an entry by
    /// `author` stamped at `at`, below its base (the frame its last `rebase` started from), so its replica can't apply
    /// it: pe-app fetches history, an image at or below `at`, and re-bases there. Raised when such an entry links
    /// (served or held), once per (base, author, lowest stamp): a later stamp from the same author still below the
    /// base raises nothing new, a lower one raises again. The entry is kept, not dropped, so after the re-base to
    /// g <= `at` it is served from its stamp like any late entry; membership entries below the base wait the same way.
    /// A genesis node (never re-based) never raises it.
    BelowBase { at: Frame, author: MemberKey },
    /// (M2 F6.) `member`'s membership opened in this member's fold at `at` (its `Admit`'s stamp), or, with `undone`,
    /// an opening reported before lost its effect (a late kick of the admin who admitted it, a fork's losing branch).
    /// `by` is the effective `Admit`'s author (with `undone`, the author of the one that lost its effect): the
    /// admitting admin, who judges a silent joiner first (join alignment, the user's C2 (a)). `full`, with `undone`:
    /// the player-cap rule voided the `Admit` (the user's C1 (a)), so the player is told the session is full.
    Joined { member: MemberKey, at: Frame, undone: bool, by: MemberKey, full: bool },
    /// (M2 F6.) `member`'s membership closed at `at` by its own `Leave` (or its forged admin claim, option A), or,
    /// with `undone`, a closing reported before lost its effect.
    Left { member: MemberKey, at: Frame, undone: bool },
    /// (M2 F6.) An admin's kick closed `member`'s membership at `at`, or, with `undone`, a kick reported before lost
    /// its effect: the display says the member is back. `reason` is the `Remove`'s: [`crate::RemoveReason::Admin`],
    /// or [`crate::RemoveReason::Split`] for an admin's game's automatic removal on a proof, told as a split (the
    /// split-on-proof item).
    Kicked { member: MemberKey, at: Frame, undone: bool, reason: crate::RemoveReason },
    /// No quorum is reachable. Play continues unconfirmed (Q5): this must never stop the simulation.
    QuorumLost { at: Frame },
    /// Play is unconfirmed since this frame (provisional: v1).
    Unconfirmed { since: Frame },
    /// This member lacks committed cuts that every other member says it no longer keeps: it can't catch up in this
    /// session, and nothing it plays from here becomes final (v0.1.3, the block-fetch cliff). Reported once.
    CannotCatchUp,
    /// Below quorum past the one-minute bound: the sides became separate lines (provisional: v1, M3).
    LineDiverged { line: LineId, at: Frame },
    /// (S3 v1.15; package.rs.) A merge entry `M` became final and S3 decided it: every member reports the same
    /// outcome for the same entry. `final_frame` is `F_M`, the frame of the final cut that first includes `M`. An
    /// `Accepted` merge lands at `A`, placed by `Ready` entries ([`AgreeEvent::Landed`], S3 v1.19), or fails
    /// ([`AgreeEvent::MergeFailed`]). An `Accepted` package's intents are fetched by its id ([`Agreement::package`]).
    Merged {
        entry: EntryRef,
        package: crate::package::PackageId,
        segment: crate::package::SegmentId,
        final_frame: Frame,
        outcome: crate::package::MergeOutcome,
    },
    /// (S3 v1.17; divergence.md 9.2, the hold's bound.) A deferred merge's hold ([`Agreement::hold_merge`])
    /// lapsed before the driver released it: at the first final cut past `at`, twice `merge_window_s` (in final-log
    /// frames) past the merge's final cut, alike at every member that held it. The merge layer refuses the merge
    /// then (`MergeLapsed`, @diverge-eng's proposal), and the package and its history may go. The merge layer decides
    /// by `at`, the same at every member, never by when the event arrives (which trim pass first saw it).
    MergeLapsed { package: crate::package::PackageId, at: Frame },
    /// (S3 v1.19; divergence.md 9.2, agreement.md 8a.3.) The accepted merge of `package` lands: `cut` is the first
    /// final cut, in final order, whose heads give one `(M, x, root)` `q_E` distinct signers of the electorate frozen
    /// at `M`'s epoch, and at which the current voters whose heads carry that `Ready` form the current quorum (the
    /// highest such `x` if several do). `A` is `cut.frame`, and the landing is the first thing at `A`: queued after
    /// the cut's `Merged` events and before any later cut's, so with a `Branch` at the same frame the driver installs
    /// `S_A` first (divergence.md 9.3, r12). The next accepted merge's landing opens at this cut.
    Landed { package: crate::package::PackageId, x: CutRef, root: Hash, cut: CutRef },
    /// (S3 v1.19; agreement.md 8a.3.) The accepted merge of `package` can't land, decided at `cut` alike at every
    /// member. The next accepted merge's landing opens at this cut.
    MergeFailed { package: crate::package::PackageId, cut: CutRef, reason: crate::package::MergeFailure },
    /// Play paused. Must never fire (P8): it is in the vocabulary so the harness can prove it never appears.
    Paused { at: Frame },
    /// A peer's bad bytes.
    Fault(Fault),
}

/// Why an entry was voided at a cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VoidReason {
    /// Stamped below the previous final cut's frame. (S3 v1.20) pe-agree never voids as `Late`: such an entry is
    /// applied at its stamp. The reason stays for records made before, and for sources that still void late entries
    /// (the lockstep harness).
    Late,
    /// Stamped below an earlier stamp in its author's chain.
    BackStamped,
    /// (S3 v1.7; agreement.md 8.) An entry of a leaver's key that comes after its `Leave` in the final log's order, in
    /// the epoch of that `Leave`, on any chain. (S3 v1.13) Likewise a removed key's entries after the `Remove`. Only that epoch: a member admitted again in a later epoch starts a new
    /// chain, whose entries this never voids. (v0.1.3) Also, at E, each entry the key signed past E's heads that this
    /// member held and served pending (taken in before it switched epoch), back-stamped below the `Leave`'s place
    /// included: no cut will judge it. Local: only a member that held it records it, so members' voids may differ
    /// there; their final logs don't.
    AfterLeave,
    /// (S3 v1.7; agreement.md 8, @design-reviewer's L1 on e3597563.) A `Leave` that would leave its epoch with no
    /// members: the line keeps its last member, which stays a member. (S3 v1.13) Also a `Remove` that would.
    LastMember,
    /// (S3 v1.10; agreement.md 8.) A membership change its author may not make: an `Admit` by a key that isn't one of
    /// the line's admitters, or by a key that isn't a member. (S3 v1.13) A `Remove` the governance fold denies (by a
    /// non-admin, of the signer's own key, malformed), or by a key that isn't a member. (S3 v1.14) A `Remove{k,
    /// Departed}` of a k that is a current member (so it can never remove one).
    NotAuthorized,
    /// (S3 v1.10; agreement.md 8.) A membership change that changes nothing: an `Admit` of a key that is a member
    /// already, or that an earlier `Admit` in the same epoch admits. (S3 v1.13) A `Remove` of a key that isn't a
    /// member, or that has left or been removed earlier in the epoch. (S3 v1.14) A silence vote (`Remove{k, Silent}`)
    /// for such a k, or stamped at or before k's newest final entry in the epoch, or below the epoch's first cut. A
    /// `Remove{k, Departed}` of a k that doesn't await departure and isn't a member (a duplicate).
    NoChange,
    /// (S3 v1.20; v0.1.3 note 2.3.) Stamped below its author's admission frame: the frame of the reconfiguring cut
    /// that admitted it (the latest, for a key admitted again). Strictly below: an entry stamped at that frame is
    /// effective. A member from the line's genesis has no admission frame. pe-agree leaves such an entry out of the
    /// served view too, so it never applies.
    BeforeAdmission,
    /// (M2 F6, the coordinator's ruling on void reasons) On a fork's losing branch: another entry of its author at the
    /// same place won the fork rule (the lower id), and this one, or the one it chained after, lost. Never served
    /// again; its author is an equivocator (`AgreeEvent::Equivocation`).
    Fork,
    /// (M2 F6) No longer served, for a reason its source didn't record: a replica's fallback where it once said `Late`
    /// (no action is late since F6). A source that serves less should record why; this names none.
    Unserved,
}

/// (S3 v1.8; agreement.md 3, stamp-ahead.) One member's report of how late this member's own entries reach it: the
/// 95th percentile of their arrival lateness, in frames, over a window of this member's current chain's recent
/// entries, negative when they arrive before their stamps (@engine-architect's Medium on 0238ca46), and `seq`, the
/// seq of the entry whose lateness is the percentile. Raw: the reporter can't know the
/// lead the entries were stamped with, so the driver corrects each report by the lead it stamped entry `seq` with
/// (@engine-architect's plan; @design-reviewer's M1 on 0238ca46). Not signed (a hint from an
/// authenticated link): a faulty reporter can inflate it, so the driver clamps the lead it derives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LatenessReport {
    pub reporter: MemberKey,
    pub frames: i64,
    pub seq: u64,
}

/// What the driver reads for statistics and the harness's queries (DESIGN.md 10, S3.6).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgreeStats {
    pub members: usize,
    pub quorum: usize,
    pub final_height: u64,
    pub final_frame: Option<Frame>,
    pub unconfirmed_since: Option<Frame>,
    pub pending_entries: usize,
    /// (S3 v1.9; a diagnostic.) This member's current view in its epoch's consensus (views restart at 1 in each epoch).
    /// A test bounds a recovery in views rather than seconds: a loaded machine's views time out and back off, so they
    /// last longer, but their count doesn't grow with the load.
    pub view: u64,
    /// (S3 v1.12; a diagnostic.) Votes this member cast again on a pinned re-proposal of a split cut (the pin,
    /// divergence.md 5), at most one a view: a split episode's view churn. A vote cast afresh through
    /// [`Agreement::vote`] (pe-diverge's revotes) isn't one. 0 from a source without the pin.
    pub recasts: u64,
    /// (S3 v1.18; agreement.md 3, "Implausible chains".) Implausible pairs this member found in other members' signed
    /// chains, for the admin indicators' "implausible reports". It removes nobody. 0 from a source without it.
    pub implausible: u64,
    /// (S3 v1.21; v0.1.3 P2-8.) How often `EntrySource::entries_spilled` (a late entry's re-run reading below
    /// `kept_from`) had nothing to give: the history it needed is no longer on this machine (past the spill's cap, a
    /// failed disk, or no spill), so the replica repairs from the other members instead. The app tells the player.
    /// Other reads below `kept_from` (`entries_for_cut`) don't count. 0 from a source on the seam's default
    /// `entries_spilled`.
    pub spill_misses: u64,
    /// (S3 v1.24; v0.1.3 P2-2.) Whether the store for entries waiting on disk failed a write or a read: from then on
    /// every waiting entry past memory is shed (its place kept as a hole). The app reports it. False from a source
    /// with no such store.
    pub defer_store_broken: bool,
    /// (S3 v1.25.) Files of that store it couldn't remove once nothing in them waited (on Windows another process, an
    /// antivirus scan or the search indexer, can hold a just-closed file for a moment). The store goes on: the file
    /// leaves its count and stays for the session folder's sweep. 0 from a source with no such store.
    pub defer_files_leaked: u64,
    /// (S3 v1.25.) Range answers this member gave that started above the seq asked for: it lacked that seq, or no
    /// longer indexed it (final here and below `kept_from`). Such an answer still goes, since under loss the asker lacks
    /// the later entries too; a count that keeps rising shows a hole no range fills. 0 from a source with no range
    /// refetch.
    pub range_answers_above: u64,
    /// (S3 v1.28; M2 F1, @fable-reviewer's L3 on F1b.) This member's own frame signatures refused because their frame
    /// is off the signature grid in force: the replica's grid is fixed at its start, so after a rate change it records
    /// the old interval's frames and they are refused here. 0 from a source without frame signatures.
    pub sig_own_off_grid: u64,
    /// (M2 F6, row 5's tick budget; diagnostics, running totals in ns.) Where `receive` spends its time: decoding
    /// messages, the entries' intake (under the ingest budget, which is checked before each entry), the unchecked
    /// and deferred entries an entries message goes on to take (`deferred`, outside the budget), and every other
    /// message (heads, frame signatures, progress, the range answers it serves). `longest_entry_ns` is the longest
    /// single entry taken in, received or drained from the queue: the budget can't split one. 0 from a source without
    /// them.
    pub receive_decode_ns: u64,
    pub receive_entries_ns: u64,
    pub receive_deferred_ns: u64,
    pub receive_other_ns: u64,
    pub longest_entry_ns: u64,
    /// (Stamp-ahead item) Linked entries held back here, stamped past this member's present plus `stamp_ahead_s`, and
    /// their bytes (an estimate: payload plus 200 a record). 0 from a source without them.
    pub held_ahead: usize,
    pub held_ahead_bytes: usize,
    /// The entries the chain log holds in memory, and their bytes (an estimate: the record plus its payload).
    pub log_entries: usize,
    pub log_bytes: usize,
    /// The per-entry indexes beside the chain log, summed: by id, by seq and by arrival time.
    pub index_entries: usize,
    /// (The trim) Entries dropped at intake at or below their chain's floor (a copy or a fork of what was pruned).
    pub below_floor: u64,
    /// (The trim) Ticks that ended with a range job still reading the spill (the per-tick spill budget stopped it).
    pub range_capped: u64,
    /// (The trim) Range asks below a floor still being answered from the spill: at most one per (asker, chain).
    pub range_jobs: usize,
}

/// S3. pe-agree implements it; it is also the replica's [`EntrySource`].
///
/// (M2 F6, the seam commit.) The vote, the cuts and the epochs go in F6 (world-chunks/f6-plan.md, section 2). These
/// methods go with them, and nothing new may call them: `wants_roots`, `vote`, `hold_votes_from`,
/// `release_votes_from`, `final_entries`, `voters`, `package`, `pin_history`, `unpin_history`, `hold_merge`,
/// `release_merge`, `offer_package`, `epoch`, `epoch_start`, `ready_root`, `ready_reset`, `landing`, `would_land`,
/// `awaiting_departure` and `awaited`; on [`EntrySource`], `final_cut`, `entries_for_cut` and `keep_final_from`.
/// They aren't `#[deprecated]`, since the workspace builds with warnings denied and the vote still runs until F6's
/// removal commit. [`Agreement::present`] and [`Agreement::present_rev`] are the membership readers from here on.
pub trait Agreement: EntrySource + Send {
    /// This member's line.
    fn line(&self) -> LineId;

    /// Take a local entry: check that it is this member's next one, sign it with the member key, record it, and queue
    /// it for every member (it goes out from the next [`Agreement::tick`]). The simulation thread calls it with the
    /// payload it built (pe-api's, for an edit); pe-api never calls S3.
    fn submit(&mut self, entry: Entry) -> Result<SignedEntry, SubmitError>;

    /// A message from a peer, as pe-net delivered it.
    fn receive(&mut self, from: PeerId, lane: Lane, bytes: &[u8], at: HostTime) -> Result<(), Fault>;

    /// Advance on local time. The frame comes from `clock`. Returns what to send.
    fn tick(&mut self, now: HostTime, clock: &dyn FrameClock) -> Vec<Outgoing>;

    /// The cuts this member should vote on now: it holds every entry each one names, void ones included (the d1
    /// rule, S3's alone: "No cut without its entries" in [`crate::agree`]). The driver
    /// answers each with [`Agreement::vote`], from [`crate::Replica::root_at_cut`].
    fn wants_roots(&self) -> Vec<Cut> {
        Vec::new()
    }

    /// Vote for a cut with my root. Called again after a repair, with the repaired root (`revote`): in the same view
    /// that answers [`VoteResult::AlreadyVotedThisView`], and the verdict goes out as a self-test report.
    fn vote(&mut self, cut: &CutRef, root: Hash, self_test: SelfTest) -> VoteResult {
        let _ = (cut, root, self_test);
        VoteResult::NotVotable
    }

    /// Do not vote for any cut at or past `frame` until released: a build of newly committed code is pending
    /// (logic.md 6.2, N3). Holds nest by frame; the earliest unreleased one counts.
    fn hold_votes_from(&mut self, frame: Frame) {
        let _ = frame;
    }

    /// Release the hold placed at `frame`.
    fn release_votes_from(&mut self, frame: Frame) {
        let _ = frame;
    }

    /// The final log between two final cuts, in agreed order: the fault bundle and the merge read it here, never from
    /// a node's internals; rung 1's replay reads the same log through [`EntrySource::entries_at`]. (S3 v1.20) By
    /// height: every entry a final cut in `(from, to]` made final, at its stamp, which may lie below `from`'s frame, so
    /// ranges that chain hold each final entry exactly once. A caller that needs `from`'s state as a base checks that
    /// no entry in the range is stamped below `from`'s frame. `None` when the log from `from` is no longer kept whole
    /// ([`EntrySource::kept_from`], S3 v1.2). The window keeps the log since `Cv`
    /// for up to `T_diverge`, which covers a split healed within `T_diverge` (divergence.md 9 and 11.1), unless the
    /// byte limit trimmed it sooner. Where a merge's base and log come from beyond that (the split point's log, or
    /// the world record, M3) is settled with the merge engine (M2); this window promises nothing more.
    fn final_entries(&self, from: &CutRef, to: &CutRef) -> Option<Vec<SignedEntry>> {
        let _ = (from, to);
        None
    }

    /// (M2 F6, design note 5.5 4f.) The present set: the keys whose membership is open in this member's fold at its
    /// end, over everything it is served, sorted by key. Local: two members can differ until they hold the same
    /// membership entries. It changes only when a membership entry arrives or leaves the prediction (a fork's loser, a
    /// late kick that takes an `Admit` away); a replay never changes it. h, the links, pe-net's list and the frame
    /// signatures all read it. Until F6's present-set commit, pe-agree answers with the current epoch's members.
    fn present(&self) -> Vec<MemberKey>;

    /// (M2 F5; @world-chunks) The present set with each key's role bits (`ROLE_ADMIN` and the rest), from
    /// this member's fold at its end, as [`Agreement::present`] reads it: open keys only, sorted by key. Local, as the
    /// present set is. The inviter reads its own admin grant here (@coordinator-opus's ruling: the inviter's own fold
    /// at its present). Interim, until F6's present-set commit: pe-agree's `present()` is still the epoch's members
    /// while this comes from the fold, so the two can differ for a kicked key. Empty in a source without a fold, and
    /// in a node still awaiting its base: an empty answer means "not known".
    fn present_roles(&self) -> Vec<(MemberKey, u32)> {
        Vec::new()
    }

    /// (Join alignment A2/A3, @engine-architect's join-alignment.md) When this member last took any message signed
    /// by `key` (an announcement of its heads included, relayed or direct), on this member's own clock: whether `key`
    /// is alive at all, for the joiner kicks (the user's C2 (a)). Local, and never part of any agreed state; not
    /// `not_heard`, which says whether a member's game is acting. `None` when nothing from `key` was taken, and in a
    /// source that doesn't track it.
    fn last_heard(&self, key: MemberKey) -> Option<HostTime> {
        let _ = key;
        None
    }

    /// (Join alignment C3, @engine-architect's narrow (ii)) If this node folded `key` out of its present set: the
    /// stamp of the action that closed it and when that happened, on this node's clock. A donor answers `key`'s image
    /// asks at or below that stamp for `T_join` from then, so a joiner whose `Admit` turned void can re-base and learn
    /// why from its own fold. Local only.
    fn folded_out(&self, key: MemberKey) -> Option<(Frame, HostTime)> {
        let _ = key;
        None
    }

    /// (Join alignment A1 and C4(b)) The protocol message that carries the `Admit` naming `key`, as this member would
    /// send it to another (its lane and bytes, the signatures included): the newest linked one that admits `key`, or,
    /// failing that, every candidate it holds (for its own key, those held before its base or below it too), an
    /// admin's first. A joiner sends its own to each donor before its image ask, and to its links with its first
    /// actions, so the receiver's own fold judges it like any entry. `None` when this member holds no `Admit` naming
    /// `key`, and in a source without entries.
    fn admit_message(&self, key: MemberKey) -> Option<(Lane, Vec<u8>)> {
        let _ = key;
        None
    }

    /// (M2 F6.) Raised whenever [`Agreement::present`] changes, never lowered: a reader that caches the set compares
    /// this each tick instead of the set. pe-app passes the set to pe-net when it moves. There's no event for it,
    /// since a dropped event would leave a reader stale and a revision is never dropped.
    fn present_rev(&self) -> u64;

    /// (S3 v1.16; agreement.md 8, "Non-voters".) The members of the current epoch that vote, sorted by key: q, the
    /// proposer rotation and timeouts count these only. Every member votes unless a `Voter` entry said otherwise.
    fn voters(&self) -> Vec<MemberKey> {
        self.present()
    }

    /// (S3 v1.15; package.rs.) A package this member holds, verified against its commitment: what merge.rs reads a
    /// merge's intents from. `None` until it has been fetched.
    fn package(
        &self,
        id: &crate::package::PackageId,
    ) -> Option<(crate::package::SignedCommitment, Vec<crate::package::SignedIntent>)> {
        let _ = id;
        None
    }

    /// (S3 v1.17; agreement.md 8a.2; row 4a Part 3.) Keep the final log from `from` on under `key` (the driver's
    /// choice, a segment's hash for example), past the time and byte caps, until [`Agreement::unpin_history`] or
    /// until `from` falls out of the merge window. B pins its base from the trigger; a voter needs no pin of its own
    /// while a member doesn't vote or a merge is pending (S3 pins the window then). A pin below what is already
    /// trimmed keeps from [`EntrySource::kept_from`].
    fn pin_history(&mut self, key: Hash, from: Frame) {
        let _ = (key, from);
    }

    /// (S3 v1.17.) Drop the pin under `key`, once the merge is applied or given up.
    fn unpin_history(&mut self, key: &Hash) {
        let _ = key;
    }

    /// (S3 v1.17; divergence.md 9.2, "A merge across an earlier landing".) Hold an accepted merge's package and the
    /// final log from `base` on past the merge window, while its pass is deferred, until
    /// [`Agreement::release_merge`]. A hold lapses at twice `merge_window_s` past the merge's final cut, and is
    /// counted then, so a driver that never releases can't grow memory. While held, the package is never evicted: a
    /// third package from its author is refused as [`OfferError::Busy`](crate::package::OfferError::Busy), unless
    /// it is needed itself. Returns whether it holds: `false` when the merge's record is no longer in the window here
    /// (not accepted, or already past it), so the merge layer refuses the merge at once rather than finding the
    /// history missing at the deferred pass (@design-reviewer's L1). `false` from a source without holds.
    fn hold_merge(&mut self, package: crate::package::PackageId, base: Frame) -> bool {
        let _ = (package, base);
        false
    }

    /// (S3 v1.17.) Drop the hold on `package`, once the deferred pass ran and its `S_A` is fixed.
    fn release_merge(&mut self, package: &crate::package::PackageId) {
        let _ = package;
    }
    /// (S3 v1.17; agreement.md 8a.) B stores its own sealed package, so it can serve it and submit `M`: B journals
    /// the signed commitment before it submits `M` (pe-app). Verified as a fetched one is.
    fn offer_package(
        &mut self,
        p: crate::package::SignedCommitment,
        intents: Vec<crate::package::SignedIntent>,
    ) -> Result<crate::package::PackageId, crate::package::OfferError> {
        let _ = (p, intents);
        Err(crate::package::OfferError::Unsupported)
    }

    /// (S3 v1.11; agreement.md 8, app.md 4 "Joining from a cut".) The epoch this member is in: 0 from genesis, one
    /// more at each reconfiguring cut. An invite pins it, so the inviter's app can tell whether the session is still in
    /// the epoch its invite names. 0 in a source without epochs.
    fn epoch(&self) -> u64 {
        0
    }

    /// (S3 v1.11; agreement.md 8.) The start record of the current epoch: what a member admitted at its reconfiguring
    /// cut E starts its agreement from (pe-agree's `Node::join`). The inviter's app sends it to the joiner once E is
    /// final here (`JoinStart`, app.md 4). `None` in epoch 0, if this member no longer held E's certified chain when E
    /// became final here, and in a source without epochs.
    fn epoch_start(&self) -> Option<Vec<u8>> {
        None
    }

    /// (S3 v1.7; agreement.md 8, @design-reviewer's M2 on e3597563.) After this member's own `Leave`: whether every
    /// remaining member has told it that the reconfiguring cut E is final there, so quitting now strands no one. The
    /// driver waits for it, with a visible bound, before it quits. `true` when there is nothing to wait for.
    fn leave_settled(&self) -> bool {
        true
    }

    /// (S3 v1.8; agreement.md 3, stamp-ahead.) The other members' latest reports on how late this member's current
    /// chain reaches them, one per reporter that has a full enough window, sorted by reporter. The driver stamps its
    /// own entries ahead from them when they pass the target the receivers' lag absorbs (app.md). Empty when nothing
    /// is reported, and in a source that doesn't measure.
    fn own_lateness(&self) -> Vec<LatenessReport> {
        Vec::new()
    }

    fn stats(&self) -> AgreeStats;

    /// Drain the events since the last call.
    fn events(&mut self) -> Vec<AgreeEvent>;

    /// Whether this member's own entries are backlogged: in pe-agree, more of them unacknowledged by its peers than a
    /// burst's worth (when it is true is S3's to decide; @world-chunks's nit on v1.7). A diagnostic since v0.1.3 P2-2
    /// (S3 v1.24): a driver holds nothing back and thins nothing for it, since no entry is refused or late any more and
    /// a thinned pose can drop a hit the player saw (the coordinator's ruling after @fable-reviewer). A source with no
    /// budget keeps this default (S3 v1.5).
    fn backlogged(&self) -> bool {
        false
    }

    /// The driver's replica has stepped every frame below `frame` (its next frame to step), so it can root a cut at
    /// `frame` or below. Called once per tick; a source may ignore it. pe-agree reports it to its peers in `Progress`
    /// and, as leader, names no cut beyond what a quorum has stepped (F3 S2). A driver that never calls it is taken to
    /// keep up with the present.
    ///
    /// (S3 v1.22; v0.1.3 P2-3.) It is also a promise: the driver stamps no entry of its own below the highest `frame`
    /// it has passed here. pe-agree announces that frame to its peers as the lowest it will stamp at next, which lets
    /// their history horizon pass this member while it makes no entries. Since the split-on-proof item pe-agree keeps
    /// the promise itself: `submit` refuses an entry stamped below it (`SubmitError::BelowOwnStamp`, retryable), as a
    /// broken promise is proof that removes its author. Such an entry, signed past `submit`, could reach the others
    /// below their replica's tail, where a re-run has no base until the entry log on disk serves those frames (P2-8),
    /// and the replica repairs at rung 2 meanwhile. pe-agree counts an announced next-stamp frame at most up to its own
    /// present plus the frame tolerance, which bounds how far one lie moves it (an honest one may be a stamp lead
    /// ahead, and is no fault).
    fn stepped(&mut self, frame: Frame) {
        let _ = frame;
    }

    /// (S3 v1.14; agreement.md 8, "Silent members".) A payload this member's agreement asks the driver to sign as a
    /// class Protocol entry of its own chain, at the frame's stamp, as it writes a `Leave` or an `Admit`: a silence
    /// vote (`Remove{k, Silent}`) once this member has heard nothing new signed by k for the silence time, or a
    /// `Remove{k, Departed}` once the epoch dropped k by the silence tally, for the world to follow. At most one per
    /// call; the driver calls it once per frame while it isn't leaving, and a refused submit is offered again later. A
    /// source with no silence rule keeps this default. (Vote era: since M2 F6 no source offers one.)
    fn take_protocol(&mut self) -> Option<Bytes> {
        None
    }

    /// (S3 v1.19; divergence.md 9.2, agreement.md 8a.3.) The driver's merge pair for the pending merge `package` has
    /// digest `root` at the grid cut `x` (a cut of [`Agreement::landing`]'s `grid`). The source decides what to sign:
    /// the newest grid cut it has a digest for, and each older one inside the age limit that another electorate
    /// member's final `Ready` names, each once, offered through [`Agreement::take_protocol`]. A digest for another
    /// package, or for a cut that isn't a live grid cut, is ignored. A source without merges keeps this default.
    fn ready_root(&mut self, package: crate::package::PackageId, x: CutRef, root: Hash) {
        let _ = (package, x, root);
    }

    /// (S3 v1.19.) The driver restarted its pair for `package` (a rung-1 or rung-2 repair, or a `ReadyMismatch`):
    /// the digests given so far are dropped and nothing more is signed until new ones come. `Ready` entries already
    /// signed stay as they are.
    fn ready_reset(&mut self, package: &crate::package::PackageId) {
        let _ = package;
    }

    /// (S3 v1.19.) The pending merge whose landing is open, as this member's final log has it, or `None`.
    fn landing(&self) -> Option<crate::package::LandingView> {
        None
    }

    /// (S3 v1.19; divergence.md 9.2, @design-reviewer's L1.) The landing `cut` would place if it became the next final
    /// cut after this member's final cut, as `(package, x, root)`; `None` if it wouldn't, or if `cut` isn't a child
    /// of the final cut whose entries this member holds. Under two-chain finality a voter votes on a cut whose parent
    /// is only certified; if that parent would place `A`, the voter roots the cut with `S_A` applied.
    fn would_land(&self, cut: &Cut) -> Option<(crate::package::PackageId, CutRef, Hash)> {
        let _ = cut;
        None
    }

    /// (S3 v1.14; agreement.md 8, "Silent members".) The keys the silence tally removed whose `Remove{k, Departed}`
    /// isn't final here yet. Agreement voids an `Admit` of one as `NoChange` (coordinator), so an
    /// inviter holds its `Admit` back until the key is gone from here: stamped after that, it follows the departure in
    /// the final log. Empty in a source with no silence rule. (Vote era: empty everywhere since M2 F6.)
    fn awaiting_departure(&self) -> Vec<MemberKey> {
        Vec::new()
    }

    /// (M2 F6, @logic-eng's D item 9) Whether `author`'s chain is implausible here now (the fault rule: entries
    /// signed faster than its allowance or stamped implausibly), for the admins' indicator beside its name. Local.
    /// False by default, and in a source that doesn't judge.
    fn implausible_now(&self, author: &MemberKey) -> bool {
        let _ = author;
        false
    }

    /// (S3 v1.20; agreement.md 8, "Not responding".) Who this member hasn't heard acting lately, for pe-app's
    /// "<player> isn't responding" (app.md 4): each other member of the epoch with the frames since the newest frame of
    /// new content it signed that this member holds, and the bound past which pe-app says so. Local by design: each
    /// member judges by what it has heard, on its own clock. Empty in a source with no one to hear.
    fn not_heard(&self) -> NotHeard {
        NotHeard::default()
    }

    /// (S3 v1.23; v0.1.3's join guard, the user's U3 (b).) The present members, this one aside, whose entries stamped
    /// below `frame` this member can't yet count as all held: the stamp their chains' contiguous prefix reaches here,
    /// raised by their head announcements, is below `frame` (the per-member part of [`EntrySource::horizon`]). A
    /// silent member stays in it. An inviter holds its `Admit` while it isn't empty at the frame its joiner became
    /// ready, since v0.1.3 carries no old-epoch entry past an epoch's end; M2's frame signatures remove the guard.
    /// Empty in a source with no announcements.
    fn awaited(&self, frame: Frame) -> Vec<MemberKey> {
        let _ = frame;
        Vec::new()
    }

    /// (M2 F5's live join, on the F6 switch.) A joiner's donors in the order to try them: the highest signed next-stamp
    /// frame first, ties by key (pe-agree's `donor::donors`, piece B, over the head announcements this member holds).
    /// A donor's signed next-stamp frame is the frame below which it has promised to stamp nothing more; it comes with
    /// each donor that announced one. `linked` are the members the joiner is linked to; `dialled` comes last unless its
    /// own announcement ranks it higher (design note 6.1, 4e). An announcement past `present` plus the frame tolerance
    /// is skipped. The default, `[(dialled, None)]`, makes a source without announcements ask the dialled member.
    fn donors(&self, dialled: MemberKey, linked: &[MemberKey], present: Frame) -> Vec<(MemberKey, Option<Frame>)> {
        let _ = (linked, present);
        vec![(dialled, None)]
    }

    /// (M2 F5 / F6.) Start, or start again, from an image at `frame` (pe-agree's `Node::rebase`): the fold's base
    /// becomes `table` at `frame` (@fable-reviewer's point 3 on F4b, which F6 relies on), `heads` are the starting
    /// heads, and h counts from `frame`. `table` is read from the imported world after its root matched, never from a
    /// donor's offer. Used at the join and at every re-base (a history fetch, a refresh). This member's signature
    /// pairs start again (`Unknown`): their comparisons were of the world the image replaced, and a pair left out of
    /// sync would keep its old `since` and hide a new desync (pe-app's history check, @neon-reviewer).
    fn rebase(&mut self, frame: Frame, table: &[(MemberKey, u32)], heads: &[ChainHead]) -> Result<(), RebaseError> {
        let _ = (frame, table, heads);
        Err(RebaseError::Unsupported)
    }

    /// (M2 F5.) The nonce chain `chain`'s id derives from (its first entry's), if this member holds that entry: a
    /// donor sends it with each head of its image, so the joiner can check the head's author.
    fn chain_nonce(&self, chain: ChainId) -> Option<[u8; 32]> {
        let _ = chain;
        None
    }

    /// (M2 F5.) This member's frame signature for `point`, signed on demand (its frame need not be on the signature
    /// grid) and recorded, so signing the same point again gives the same bytes. The bytes are opaque: pe-app carries
    /// them with an image to the joiner, whose agreement checks them as they are. `None` in a source that can't sign.
    fn offer_sig(&mut self, point: SigPoint) -> Option<Vec<u8>> {
        let _ = point;
        None
    }

    /// (S3 v1.26; M2 F1, [`crate::frames`].) Sign this member's own state at `point.frame`, a multiple of the world's
    /// signature interval, and send the signature to every other member. Signing the same frame, digest and root again
    /// sends nothing; a different root for a frame and digest already signed goes out under a higher revision. A frame
    /// off the interval is ignored. A no-op in a source without frame signatures.
    fn sign_frame(&mut self, point: SigPoint) {
        let _ = point;
    }

    /// (M2 F6, @engine-architect's ruling on F5's owed row 3, "no keeper = any desync") This member gave up on the
    /// history it lacks from `low` for good: no member could serve it (the history fetch failed with every holder
    /// refusing). Its frame signatures stay held above the hole, so it can't compare with any other member any more:
    /// each of its pairs with a present member goes [`crate::PairState::Desynced`] from `low`, with no roots compared
    /// (both all zero). The pairs are the one truth every reader takes it from. A pair that compares in step at a frame
    /// past this member's present when it gave up (or after a re-base, once a keeper appears and a fetch succeeds)
    /// leaves it the normal way; a frame below that present, compared only after the give-up, is late and changes
    /// nothing, so the outcome doesn't depend on when a slow member's signatures are compared. A no-op in a source
    /// without frame signatures.
    fn give_up_hole(&mut self, low: Frame) {
        let _ = low;
    }

    /// (S3 v1.26.) Every pair of members this member has compared, by their frame signatures, the lower key first,
    /// ascending. A third party's pairs are included: signatures are signed, so any member can compare any two. Empty
    /// in a source without frame signatures.
    fn pair_states(&self) -> Vec<PairView> {
        Vec::new()
    }

    /// (S3 v1.26.) The frame signatures' events since the last call: pair changes, late matches and misbehaviour.
    fn sig_events(&mut self) -> Vec<SigEvent> {
        Vec::new()
    }

    /// (S3 v1.27; @fable-reviewer's follow-up 1 on F1a.) How many frame-signature events were dropped since the start,
    /// past the queue's bound: whenever it has risen, a reader reads [`Agreement::pair_states`] again, since a dropped
    /// pair change leaves its own view stale. 0 in a source without frame signatures.
    fn sig_events_dropped(&self) -> u64 {
        0
    }
}

/// (S3 v1.20.) [`Agreement::not_heard`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotHeard {
    /// Each other present member, ascending by key, with the frames since this member last heard it acting: the
    /// newest frame of new content it signed that this member holds (an entry's own stamp, so its old entries arriving
    /// late show when it last acted, not now), or the present when its `Progress` last advanced on its own link (M2
    /// F6: a member's replica stepping is its sign of life, so an idle one with no input stays heard; votes and
    /// timeouts counted before F6).
    pub members: Vec<(MemberKey, u64)>,
    /// Frames of that silence past which a member counts as not responding here: 5 s, or twice the current view's
    /// timeout if that is longer, since a healthy member that isn't leading and sends no input signs about one timeout
    /// per view (@fable-reviewer's M1).
    pub bound_frames: u64,
    /// Members admitted that this member hasn't heard acting since their admission: a joiner signs nothing until it has
    /// its start, has fetched the cut's state and has simulated to the present, so pe-app gives it its join time
    /// (`T_join`) before saying it isn't responding (@fable-reviewer's M1 on f96bf00d).
    pub joining: Vec<MemberKey>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quorum_matches_the_ruling() {
        let q: Vec<usize> = (1..=7).map(quorum).collect();
        assert_eq!(q, vec![1, 2, 2, 3, 4, 4, 5]);
    }

    #[test]
    fn a_cut_includes_up_to_each_head() {
        let c1 = ChainId(Hash::of("t", b"1"));
        let c2 = ChainId(Hash::of("t", b"2"));
        let mut heads = vec![
            ChainHead { chain: c1, author: MemberKey([1; 32]), seq: 3, entry: EntryRef(Hash::ZERO) },
            ChainHead { chain: c2, author: MemberKey([2; 32]), seq: 1, entry: EntryRef(Hash::ZERO) },
        ];
        heads.sort();
        let cut = Cut { at: CutRef { line: LineId::origin(), height: 1, frame: Frame(9) }, heads };
        assert!(cut.includes(&c1, 3));
        assert!(!cut.includes(&c1, 4));
        assert!(cut.includes(&c2, 1));
        assert!(!cut.includes(&ChainId(Hash::of("t", b"3")), 1));
    }
}
