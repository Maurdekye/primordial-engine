//! Seam S3, agreement: agreed cuts at fixed membership (plan 3.2; models/cuts; divergence.md 11.2; the harness's
//! DESIGN.md 10).
//!
//! (M2 F6) Frame signatures replaced the vote (divergence.md 3; the frame-signature design note). The list below is
//! the v0.1.4 record of S3 under the vote: its quorum, votes, root splits, epochs and merges are gone, and the vote's
//! methods with them (step 5, see [`Agreement`]). What still holds: sans-IO, the no-late rule, the signed chains and
//! admission by `Admit`, now folded by stamp. The cut methods on [`EntrySource`] and the final cut's type went in F6's
//! cut retirement (2026-12-17); the set-exact read is [`EntrySource::entries_of_set`].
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
//!   can reach a quorum, `AgreeEvent::RootSplit`. After a repair the driver votes again (`Agreement::vote`).
//! - **Cuts** come on a fixed cadence (a duration, a world setting), carry the line id, and name per author the last
//!   entry they include.
//! - **Dissemination before finality** (S3 v1.1, RULINGS.md): an entry held by any honest member of a log is held by
//!   each honest member of that log before that member reports the first cut that includes it through
//!   `EntrySource::final_cut`, or reports a verdict on it under that cut ([`AgreeEvent::Voided`]). The promise is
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
//! - **No cut without its entries** (S3 v1.1): `Agreement::wants_roots` and `EntrySource::final_cut` never hand
//!   over a cut unless this member holds every entry it newly includes, void ones among them: for each author,
//!   every entry after the head the previous final cut named, up to the head this cut names. The d1 rule is S3's
//!   alone. The replica can't check it, because a cut may include void entries that [`EntrySource::entries_at`]
//!   rightly leaves out, so it relies on this line.
//! - **A cut's root is a function of the cut and its ancestry** (S3 v1.4; @coordinator-opus, after
//!   @harness-eng's pipelined-void repro): for every cut handed over for roots, and every final cut,
//!   [`crate::EntrySource::entries_of_set`] answers exactly what the final log yields at that cut were it final:
//!   the same entries, verdicts and order, so the root a quorum certifies is the one the final log replays to. (S3
//!   v1.20) With no late verdict, a cut's verdicts depend on its parent only through forks, while a cut's order
//!   still picks between two forked entries. Nothing speculative enters [`crate::EntrySource::entries_at`] or the
//!   pending set; two candidates at one height each get their own answer.
//! - **Retention for rung 1** (S3 v1.2): the replica tells S3 what it still needs (its retention call, gone in F6's cut
//!   retirement): `Cv`'s frame, for rung 1's replay, and its floor, for re-simulation, both forward only. S3 never
//!   trims a final entry at or above the floor except by the time cap: `T_diverge` (one minute, the user's divergence
//!   bound, divergence.md 14) plus `T_keep`, behind the frame of this member's final cut, in frames at the world's
//!   `SimRate`, never a fixed frame count. Below the floor it keeps from `Cv` on, unless the time cap or a byte limit
//!   (so a busy minute can't grow without bound) trimmed past it. It may trim at any time, a running replay included:
//!   the replica copes ([`crate::Replica::advance`]), so S3 never waits for it. [`EntrySource::kept_from`] reports what
//!   is kept, truthfully, and [`EntrySource::entries_at`] answers `None` below it. The window serves rung 1, and a
//!   merge only while it lasts (`Agreement::final_entries`); the world record on disk is separate and not bounded by
//!   it. (S3 v1.20) It also keeps from the tail the replica names ([`EntrySource::keep_from`]) for its history below
//!   the floor, and the entries below what it keeps in memory are read from the entry log on disk
//!   ([`EntrySource::entries_spilled`]).
//! - **Membership changes at a final cut** (S3 v1.7; agreement.md 8, `Leave` first): a member leaves by submitting
//!   a `Leave` entry (class Protocol), its last. The members change only when the reconfiguring cut E that makes it
//!   effective is final (`Agreement::members` answered the new epoch's from then on), and E is the last cut of the
//!   epoch's final log: its suffix cuts are never reported. Entries of the leaver after its `Leave` are void as
//!   [`VoidReason::AfterLeave`]; the world side (hands, claims, permissions) is the replica's, from the same entry.
//!   A leaver quits once [`Agreement::leave_settled`]: every remaining member has E final.
//! - **Admission** (S3 v1.10; agreement.md 8): an admin admits a key with an `Admit` entry (class Protocol; payload
//!   [`crate::gov::Admit`]), decided by the pure governance fold ([`crate::GovTable::step`]) at its place in the
//!   final log, the same at every member: void as [`VoidReason::NotAuthorized`] or [`VoidReason::NoChange`], or
//!   effective, and then the key is a member from the next epoch on. The joiner starts from the inviter's start record
//!   (pe-agree's epoch certificate), which the inviter's app sends it (app.md 4): S3 v1.11's
//!   `Agreement::epoch_start`, beside [`Agreement::epoch`], which an invite pins.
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
use crate::table::{GovTable, Held, Verdict};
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
///
/// (M3 A8, 1c-2) After it, the ends of the chains the leaver closed since it became a member, if any ([`leave_payload`]).
/// They count as the `Leave`'s predecessors: S3 links it only once they are here, so what a leaver did on a closed chain is
/// never passed by, whoever hears of the `Leave` and when.
pub const LEAVE: &[u8] = b"pe.agree.leave.v1";

/// The most closed chains a `Leave` names: what a member's announcement can name beside its current chain.
pub const MAX_LEAVE_ENDS: usize = 7;
/// A closed chain's end in a `Leave`: its chain id, its last seq (little-endian) and that entry's id.
const LEAVE_END: usize = 32 + 8 + 32;

/// Comes last in a `Leave` of somebody who goes by the clock ([`leave_payload_out`]).
const OUT: u8 = 1;

/// (Regions, step 4; divergence.md 4.5s) The payload of a `Leave` of somebody whose return never got in, and who goes on in the others' world: what they did apart is saved as their own version, and from here
/// on it waits for an admin's word ([`crate::holding::HeldBack::out`]).
pub fn leave_payload_out(closed: &[ChainHead]) -> Vec<u8> {
    let mut out = leave_payload(closed);
    out.push(OUT);
    out
}

/// Whether `e` is a `Leave` of that kind.
pub fn is_out(e: &SignedEntry) -> bool {
    is_leave(e) && (e.entry.payload.len() - LEAVE.len()) % LEAVE_END == 1
}

/// The payload of a `Leave` whose author closed the chains with these last entries ([`Agreement::closed_ends`]).
pub fn leave_payload(closed: &[ChainHead]) -> Vec<u8> {
    let mut out = LEAVE.to_vec();
    for h in closed {
        out.extend_from_slice(&h.chain.0.0);
        out.extend_from_slice(&h.seq.to_le_bytes());
        out.extend_from_slice(&h.entry.0.0);
    }
    out
}

/// Whether `e` is a `Leave` ([`LEAVE`]).
pub fn is_leave(e: &SignedEntry) -> bool {
    e.entry.class == crate::entry::Class::Protocol && is_leave_payload(&e.entry.payload)
}

/// Whether a Protocol entry with this payload is a `Leave`.
pub(crate) fn is_leave_payload(payload: &[u8]) -> bool {
    let Some(b) = payload.strip_prefix(LEAVE) else { return false };
    let ends = b.strip_suffix(&[OUT]).filter(|_| b.len() % LEAVE_END == 1).unwrap_or(b);
    ends.len().is_multiple_of(LEAVE_END) && ends.len() / LEAVE_END <= MAX_LEAVE_ENDS
}

/// The ends of the closed chains the `Leave` `e` names; `None` if it isn't one.
pub fn leave_ends(e: &SignedEntry) -> Option<Vec<ChainHead>> {
    if !is_leave(e) {
        return None;
    }
    let bytes = |b: &[u8]| -> Option<Hash> { Some(Hash(b.try_into().ok()?)) };
    let ends = e.entry.payload[LEAVE.len()..].as_chunks::<LEAVE_END>().0.iter().filter_map(|b| {
        let (chain, rest) = b.split_at(32);
        let (seq, entry) = rest.split_at(8);
        let seq = u64::from_le_bytes(seq.try_into().ok()?);
        Some(ChainHead { chain: ChainId(bytes(chain)?), author: e.entry.author, seq, entry: EntryRef(bytes(entry)?) })
    });
    Some(ends.collect())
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

/// (S3 v1.33; M3 A8, 1c-4) A chain a world lacks part of ([`Agreement::behind`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainBehind {
    pub author: MemberKey,
    pub chain: ChainId,
    /// The first action number the world lacks, and the last one known of.
    pub first: u64,
    pub last: u64,
    /// The highest action number up to which the chain is here without a hole.
    pub have: u64,
    /// The stamp of the first one, or, where it isn't here, a frame at or below it.
    pub from: Frame,
    /// The membership entries among those lacked, as signed, lowest stamp first.
    pub members: Vec<SignedEntry>,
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
/// (Under the vote, the root it was final with came with it; that type went in F6's cut retirement, 2026-12-17.)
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
    /// A cut is final on the line, with the root a quorum computed for itself, and who voted for it. The replica's
    /// source reports it as its final cut only once this member holds every entry it names, void ones included
    /// (`EntrySource::final_cut`, gone in F6's cut retirement).
    CutFinal { cut: CutRef, root: Hash, voters: Vec<MemberKey> },
    /// A final cut voided an entry (stamped below its author's previous stamp, or a membership rule's no effect).
    /// Queued no later than the call in which `EntrySource::final_cut` first reported `cut`, so a driver that acts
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
    /// (served or held), once per (base, chain, lowest stamp): a later stamp on the same chain still below the
    /// base raises nothing new, a lower one raises again (per chain since M3 A8, 1c-4: an author back from an absence has
    /// several, and pe-app may wait for one of them, [`Agreement::hold_fetch`]). The entry is kept, not dropped, so after the re-base to
    /// g <= `at` it is served from its stamp like any late entry; membership entries below the base wait the same way.
    /// A genesis node (never re-based) never raises it.
    BelowBase { at: Frame, author: MemberKey, chain: ChainId },
    /// (M2 F6.) `member`'s membership opened in this member's fold at `at` (its `Admit`'s stamp), or, with `undone`,
    /// an opening reported before lost its effect (a late kick of the admin who admitted it, a fork's losing branch).
    /// `by` is the effective `Admit`'s author (with `undone`, the author of the one that lost its effect): the
    /// admitting admin, who judges a silent joiner first (join alignment, the user's C2 (a)). `full`, with `undone`:
    /// the player-cap rule voided the `Admit` (the user's C1 (a)), so the player is told the session is full.
    Joined { member: MemberKey, at: Frame, undone: bool, by: MemberKey, full: bool },
    /// (M3 A8, 1i) `member`, present before and after, came back from a new game: `by`'s `Return` at `at` closed its
    /// membership and opened it again, or this member, in the session since before that, learned at one step that it
    /// had left or been removed and that `by`'s `Admit` at `at` let it in again (another member's key only). With
    /// `undone`, that return lost its effect (a late kick of `by`, a fork's losing branch) while the member stays
    /// present by its earlier membership. A return the member's own kick or departure voids is
    /// told as that kick or departure instead. For this member's own key: another game of this player took over, unless
    /// it is the return this game came in by (`Node::came_back`); that one `undone` ends this game's membership.
    Returned { member: MemberKey, at: Frame, by: MemberKey, undone: bool },
    /// The member `member`, here before and after, has another role or other rights than told before, by whatever changed it: an
    /// admin's choice, a changed role, a report, or one of them that lost its effect ([`crate::table`]). Never when it comes in.
    RoleChanged { member: MemberKey, held: Held, rights: u32 },
    /// (M2 F6.) `member`'s membership closed at `at` by its own `Leave` (or its forged admin claim, option A), or,
    /// with `undone`, a closing reported before lost its effect.
    Left { member: MemberKey, at: Frame, undone: bool },
    /// (M2 F6.) An admin's kick closed `member`'s membership at `at`, or, with `undone`, a kick reported before lost
    /// its effect: the display says the member is back. `reason` is the `Remove`'s: [`crate::RemoveReason::Admin`],
    /// or [`crate::RemoveReason::Split`] for an admin's game's automatic removal on a proof, told as a split (the
    /// split-on-proof item).
    Kicked { member: MemberKey, at: Frame, undone: bool, reason: crate::RemoveReason },
    /// Play is unconfirmed since this frame (provisional: v1).
    Unconfirmed { since: Frame },
    /// This member lacks committed cuts that every other member says it no longer keeps: it can't catch up in this
    /// session, and nothing it plays from here becomes final (v0.1.3, the block-fetch cliff). Reported once.
    CannotCatchUp,
    /// Play paused. Must never fire (P8): it is in the vocabulary so the harness can prove it never appears.
    Paused { at: Frame },
    /// A peer's bad bytes.
    Fault(Fault),
}

/// (M3 A8, 1i) What an admin's game judges a member's return by ([`Agreement::membership_of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnownMembership {
    /// How its membership opened; `None`: at this member's own start.
    pub opened: Option<crate::Opening>,
    /// The frame its game last announced it stamps nothing below, at most this member's reach: a return is stamped at or
    /// above it, or the old game's entries could lie past the return and read as the new one's.
    pub next: Frame,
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

/// (S3 v1.34; M3 A8, 1c-4; a diagnostic) The re-bases after the first, onto a world taken or a history fetched: those
/// that left every chain linked as it was, and those that forgot everything in memory and linked it again, by why. That call takes 0.14 s
/// with 3 members and 0.55 s with 8, so it has to stay rare.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rebased {
    pub in_place: u64,
    /// The base's head is on another branch of a fork.
    pub fork: u64,
    /// The chain has a hole past the head, or the head has left memory and the log on disk doesn't show it on the path.
    pub unread: u64,
    /// Linked short of the head, yet with entries stamped at or above the base.
    pub stamps: u64,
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
    /// `Agreement::vote` (pe-diverge's revotes) isn't one. 0 from a source without the pin.
    pub recasts: u64,
    /// (S3 v1.18; agreement.md 3, "Implausible chains".) Implausible pairs this member found in other members' signed
    /// chains, for the admin indicators' "implausible reports". It removes nobody. 0 from a source without it.
    pub implausible: u64,
    /// (S3 v1.21; v0.1.3 P2-8.) How often `EntrySource::entries_spilled` (a late entry's re-run reading below
    /// `kept_from`) had nothing to give: the history it needed is no longer on this machine (past the spill's cap, a
    /// failed disk, or no spill), so the replica repairs from the other members instead. The app tells the player.
    /// Other reads below `kept_from` (`entries_of_set`) don't count. 0 from a source on the seam's default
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
    /// Asks for missed entries this member left unanswered because too much was on its way to the asker already
    /// ([`Agreement::answers_owed`]). The asker asks again.
    pub answers_held: u64,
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
    /// (S3 v1.34) The re-bases after the first, by how much they had to link again.
    pub rebased: Rebased,
    /// (The trim) Entries dropped at intake at or below their chain's floor (a copy or a fork of what was pruned).
    pub below_floor: u64,
    /// (The trim) Ticks that ended with a range job still reading the spill (the per-tick spill budget stopped it).
    pub range_capped: u64,
    /// (The trim) Range asks below a floor still being answered from the spill: at most one per (asker, chain).
    pub range_jobs: usize,
    /// (S3 v1.30; a diagnostic, the agreement-tick stalls item.) The time this member's disk stores spent in their file
    /// calls: the spill (the entry log below `kept_from`) and the deferred entries' store on the simulation thread, and
    /// a threaded spill's writer thread apart. All zero from a source with neither.
    pub disk_io: DiskIo,
}

/// The few numbers of [`AgreeStats`] that the driver reads every tick ([`Agreement::counts`]). The source keeps each of
/// them anyway, so reading them costs the same however much the session's last minutes hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AgreeCounts {
    pub recasts: u64,
    pub spill_misses: u64,
    pub defer_store_broken: bool,
    pub defer_files_leaked: u64,
    pub range_answers_above: u64,
    pub sig_own_off_grid: u64,
    pub rebased: Rebased,
    /// How many actions of others were taken in so far. It never falls, though they leave memory once they are on disk.
    pub heard: u64,
}

/// (S3 v1.30; a diagnostic.) One kind of file call's running totals: how many, their time, how many took over 5 ms,
/// and the longest. Measured around the call with the monotonic clock, so a call the disk held (an antivirus scan of a
/// new file, writes throttled while the system's dirty pages pile up) shows as its wall time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskOp {
    pub count: u64,
    pub ns: u64,
    pub over_5ms: u64,
    pub max_ns: u64,
}

impl DiskOp {
    /// Count one call that took `ns`.
    pub fn add(&mut self, ns: u64) {
        self.count += 1;
        self.ns += ns;
        self.over_5ms += u64::from(ns > 5_000_000);
        self.max_ns = self.max_ns.max(ns);
    }
}

/// (S3 v1.30.) One store's file calls by kind: appends, file creations, removals, and reads (an open for reading
/// counts with its read).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreIo {
    pub write: DiskOp,
    pub create: DiskOp,
    pub remove: DiskOp,
    pub read: DiskOp,
}

impl StoreIo {
    /// Every kind's time, ns.
    pub fn ns(&self) -> u64 {
        self.write.ns + self.create.ns + self.remove.ns + self.read.ns
    }

    /// Every kind's calls over 5 ms.
    pub fn over_5ms(&self) -> u64 {
        self.write.over_5ms + self.create.over_5ms + self.remove.over_5ms + self.read.over_5ms
    }
}

/// (S3 v1.31; M3 A8 1f) What the driver tells the player about the entry log on this machine's disk
/// ([`Agreement::log_notes`]). Each is about this machine's own disk alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogNote {
    /// The log kept for `member`'s absence, past what is always kept, reached `bytes`: at 1 GiB, then at each
    /// doubling.
    Growing { member: MemberKey, bytes: u64 },
    /// The drive is nearly full, and what this member did that nobody has received yet goes next.
    OwnGoesNext,
    /// The drive was full to the floor, so `member`'s absence went: its work can no longer merge on this machine.
    LetGo { member: MemberKey },
    /// This member's own work that nobody had received went with it ([`LogNote::OwnGoesNext`] came before).
    OwnLetGo,
}

/// (S3 v1.30.) [`Agreement::disk_io`]: the spill's and the deferred store's file calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskIo {
    pub spill: StoreIo,
    pub defer: StoreIo,
    /// A threaded spill's writer thread (the agreement-tick stalls item, step 2): its creates, appends and removes,
    /// off the simulation thread, so not in [`DiskIo::ns`].
    pub spill_writer: StoreIo,
    /// A threaded spill's bytes appended and not yet written, as last retired, and its appends refused past its pending
    /// cap (the spill broke there; a slow disk, told apart from a failed call).
    pub spill_pending_bytes: u64,
    pub spill_overflows: u64,
    /// (S3 v1.31) The spill's bytes on disk (and pending), and the free bytes on its drive as last read, if they could
    /// be.
    pub spill_bytes: u64,
    pub spill_free: Option<u64>,
}

impl DiskIo {
    /// Both stores' time in file calls on the simulation thread, ns.
    pub fn ns(&self) -> u64 {
        self.spill.ns() + self.defer.ns()
    }

    /// Both stores' calls over 5 ms.
    pub fn over_5ms(&self) -> u64 {
        self.spill.over_5ms() + self.defer.over_5ms()
    }
}

/// S3. pe-agree implements it; it is also the replica's [`EntrySource`].
///
/// (M2 F6) The vote, the cuts and the epochs went in F6 (world-chunks/f6-plan.md, section 2). Step 5 removed the vote's
/// methods here: `wants_roots`, `vote`, `hold_votes_from`, `release_votes_from`, `final_entries`, `voters`, `package`,
/// `pin_history`, `unpin_history`, `hold_merge`, `release_merge`, `offer_package`, `epoch_start`, `ready_root`,
/// `ready_reset`, `landing`, `would_land` and `awaited`. Still here, going in a later piece: `epoch` and
/// `awaiting_departure`. Nothing new may call them. On [`EntrySource`], F6's cut retirement (slice 4, 2026-12-17)
/// removed `final_cut` and its retention call, and renamed the set read [`EntrySource::entries_of_set`].
/// [`Agreement::present`] and [`Agreement::present_rev`] are the membership readers.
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

    /// The agreed table of roles as it is now, whole ([`crate::table`]): each present player's role, the matrix, and what an
    /// admin chose. A source without membership has an empty one.
    fn present_table(&self) -> GovTable {
        GovTable::default()
    }

    /// What the membership entry `e` does at its place, as this member knows it now: another that arrives late can change
    /// it. `None` for one it doesn't hold.
    fn does(&self, e: &SignedEntry) -> Option<Verdict> {
        let _ = e;
        None
    }

    /// The pairs of members whose messages this member passes on now, `(from, to)`: `to` asked for it because it doesn't
    /// hear `from` directly, and takes it back once it does. Only read, for the question before a player leaves. Empty in a
    /// source that passes nothing on.
    fn passes_messages_on(&self) -> Vec<(MemberKey, MemberKey)> {
        Vec::new()
    }

    /// (M3 A8, 1i) What this member knows of the membership of `key`, a present member, for its return from a new game
    /// ([`KnownMembership`]). `None` for a key that is no member, and in a source that doesn't track it.
    fn membership_of(&self, key: MemberKey) -> Option<KnownMembership> {
        let _ = key;
        None
    }

    /// (M3 A8, 1i) The return this machine's game came in by: its stamp and the admin who wrote it. `None` for a game that
    /// joined as a new member or began the session.
    fn own_return(&self) -> Option<(Frame, MemberKey)> {
        None
    }

    /// The `Admit` that let this game in, if it wasn't a `Return` nor the start of the session: then the player has no body yet, whoever has one of an earlier
    /// game of theirs. A world in which they are a member since before that has them from an earlier visit, and that one's end is still to come there.
    fn let_in_anew(&self) -> Option<Frame> {
        None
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

    /// (Regions) The newest frame of which `key` has stated its part of the world, as far as it came here: it has a world since then. `None` where nobody states parts.
    fn newest_stated(&self, key: &MemberKey) -> Option<Frame> {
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

    /// (S3 v1.11; agreement.md 8, app.md 4 "Joining from a cut".) The epoch this member is in: 0 from genesis, one
    /// more at each reconfiguring cut. An invite pins it, so the inviter's app can tell whether the session is still in
    /// the epoch its invite names. 0 in a source without epochs.
    fn epoch(&self) -> u64 {
        0
    }

    /// (S3 v1.7; agreement.md 8, @design-reviewer's M2 on e3597563.) After this member's own `Leave`: whether every
    /// remaining member has told it that the reconfiguring cut E is final there, so quitting now strands no one. The
    /// driver waits for it, with a visible bound, before it quits. `true` when there is nothing to wait for.
    fn leave_settled(&self) -> bool {
        true
    }

    /// Who holds this member's own `chain` up to `seq`, by their receipts, of the members here that it heard within the last
    /// few seconds. Only read, for the question before a player leaves. Empty in a source without receipts.
    fn holders_of_mine(&self, chain: ChainId, seq: u64) -> Vec<MemberKey> {
        let _ = (chain, seq);
        Vec::new()
    }

    /// (S3 v1.32; M3 A8, 1c-2) Close this member's chain: nothing more goes on it, and the next entry submitted is the
    /// first of a chain with a nonce of its own. For a member back after a long gap: the others link what it does from now
    /// on at once, while what it did meanwhile, on the closed chain, is still on its way. `false`, and nothing changes,
    /// when it has no entry yet, can't submit, or has closed as many as its announcements can name (7 since it became a
    /// member): it goes on on the chain it has.
    fn start_chain(&mut self) -> bool {
        false
    }

    /// (S3 v1.33; M3 A8, 1c-4) From now on, ask nobody for what is missing of `chains`, until the next call says otherwise:
    /// another member is merging them, and this one waits to take its world. What comes of them unasked is taken in as
    /// ever.
    fn hold_fetch(&mut self, chains: std::collections::BTreeSet<ChainId>) {
        let _ = chains;
    }

    /// Actions that let members in or take them out, which this member lacks and others report, their signatures checked. Until the
    /// next call. They count for nobody here. But where a world's heads have one that takes somebody out, nobody lacks what
    /// that one did afterwards: [`EntrySource::entries_past`] and [`Agreement::lost_with`] leave it out. Else whoever holds it could
    /// never take the world that has the kick.
    fn hear_of_members(&mut self, reported: Vec<SignedEntry>) {
        let _ = reported;
    }

    /// (S3 v1.33; M3 A8, 1c-4) The chains a world with `line` ([`crate::LiveLine::heads`]; a chain it doesn't name counts
    /// from its start) lacks part of, from an action stamped below `below` on: what is here past the head, and what isn't
    /// here yet. Not a place left out on purpose (void, or held by the member filter), and of an author who is no member
    /// only what is here. For the report of a merge to the others. Empty by default.
    fn behind(&self, line: &[(ChainId, u64)], below: Frame) -> Vec<ChainBehind> {
        let _ = (line, below);
        Vec::new()
    }

    /// (S3 v1.33; M3 A8 1f and 1c-4) Keep the entry log on disk from `from` up, whatever else it is kept for: a member is
    /// starting again from an image served at that frame, and asks for the entries from there on. `None` ends it.
    fn pin_log(&mut self, from: Option<Frame>) {
        let _ = from;
    }

    /// (S3 v1.33; M3 A8, 1c-4) Whether someone besides the members of `named`, who say so, tells of `author`'s action `seq` on
    /// `chain`: its author, who is a present member, announced it, or a present member's receipts reach it that isn't the
    /// only one of `named`. `false` where nothing is known.
    fn vouched(
        &self,
        chain: ChainId,
        author: MemberKey,
        seq: u64,
        named: &std::collections::BTreeSet<MemberKey>,
    ) -> bool {
        let _ = (chain, author, seq, named);
        false
    }

    /// (S3 v1.33; M3 A8, 1c-4) The settled frame with the held chains ([`Self::hold_fetch`]) left out, and the members
    /// nothing has come from for a while: how far this member has everything but them. So are those who are `gone`: others
    /// report that they were taken out by an action this member lacks. They sign nothing more, and would hold it where they
    /// stopped. Only an upper bound to ask a world at; nothing is signed or final by it.
    fn horizon_but_held(&self, gone: &std::collections::BTreeSet<MemberKey>) -> Option<Frame> {
        let _ = gone;
        self.horizon()
    }

    /// (`regions/101`) The settled frame as if `gone` weren't here, whose part of the world has ended: how far this member has what all the others did. Once all began anew it is by that that they tell each
    /// other how their places are, or one who only fell silent would hold it up for as long as they are a member. What still comes from them is an edit that came late, like any other.
    fn horizon_without(&self, gone: &std::collections::BTreeSet<MemberKey>) -> Option<Frame> {
        let _ = gone;
        self.horizon()
    }

    /// (S3 v1.32; M3 A8, 1c-2) The last entries of the chains this member closed ([`Self::start_chain`]), for its `Leave`
    /// to name ([`leave_payload`]).
    fn closed_ends(&self) -> Vec<ChainHead> {
        Vec::new()
    }

    /// (S3 v1.8; agreement.md 3, stamp-ahead.) The other members' latest reports on how late this member's current
    /// chain reaches them, one per reporter that has a full enough window, sorted by reporter. The driver stamps its
    /// own entries ahead from them when they pass the target the receivers' lag absorbs (app.md). Empty when nothing
    /// is reported, and in a source that doesn't measure.
    fn own_lateness(&self) -> Vec<LatenessReport> {
        Vec::new()
    }

    /// (S3 v1.35) How many bytes of answers with missed entries are on their way to each player, over every link there is
    /// ([`crate::LinkStats::answers_owed`]); each call replaces the last, and a player it doesn't name has none. While there are
    /// many, that player's asks go unanswered: it asks again. Without that, a player far behind asked for the same entries
    /// again before the answer was there, each time cut differently, and the queue to it only grew. The driver calls it
    /// after each [`Agreement::tick`], once what that returned is sent; in a source never told, every ask is answered.
    fn answers_owed(&mut self, owed: std::collections::BTreeMap<MemberKey, u64>) {
        let _ = owed;
    }

    /// How many bytes of actions of any size wait to go out to each player ([`crate::LinkStats::queued`]), said together with [`Agreement::answers_owed`]. How many entries went to somebody is said to them before those
    /// entries are out, so whatever is still in line counts there as missing and is asked for. While there is much in line, such a question goes unanswered. Without that it was all lined up again with every question, and what
    /// waited for a player who had been cut off grew to 36 MB (case 49 without a limit).
    fn in_line(&mut self, actions: std::collections::BTreeMap<MemberKey, u64>) {
        let _ = actions;
    }

    /// All of it, for what is shown or logged now and then: some of it is summed over every frame that isn't settled yet, so
    /// no tick reads it ([`Agreement::counts`]).
    fn stats(&self) -> AgreeStats;

    /// The part of [`Agreement::stats`] that a tick reads. It has no default, which would quietly add everything up again.
    fn counts(&self) -> AgreeCounts;

    /// (S3 v1.30; a diagnostic.) [`AgreeStats::disk_io`] alone, cheap enough to read every tick: the driver's tick
    /// trace takes its change over a tick. Zero in a source without disk stores.
    fn disk_io(&self) -> DiskIo {
        DiskIo::default()
    }

    /// (S3 v1.31) Drain what the driver tells the player about the entry log on disk. Empty in a source without one.
    fn log_notes(&mut self) -> Vec<LogNote> {
        Vec::new()
    }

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

    /// (Regions; agreement.md 3b) At `frame` this player still loads the domain, or works out what was done since it was given. The driver stamps nothing below that any more, though it has stepped less far, and states
    /// nothing up to it either. Both are announced and hold for good, so the others settle on meanwhile; without it they would settle nothing from the frame that let this player in until they are in.
    /// Nothing in a world that isn't stated in parts.
    fn loads_at(&mut self, frame: Frame) {
        let _ = frame;
    }

    /// Whether `who` still loads the domain, by their own last word ([`Self::loads_at`]): then they can give it to nobody.
    fn loads(&self, who: &MemberKey) -> bool {
        let _ = who;
        false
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
    fn rebase(&mut self, frame: Frame, table: &GovTable, heads: &[ChainHead]) -> Result<(), RebaseError> {
        let _ = (frame, table, heads);
        Err(RebaseError::Unsupported)
    }

    /// (S3 v1.33; M3 A8, 1c-4) [`Agreement::rebase`] onto a world that went live a moment ago, fed from this source from `frame` to
    /// its present: only what differs from what was served counts as changed, also when `frame` has left memory since the
    /// world was asked for (@engine-architect).
    fn rebase_live(&mut self, frame: Frame, table: &GovTable, heads: &[ChainHead]) -> Result<(), RebaseError> {
        self.rebase(frame, table, heads)
    }

    /// What this member's game would lose with its world replaced by one at `frame` with `heads`: the first actions of what its
    /// running world `has` ([`crate::Replica::world_has`]) that the other hasn't, and that aren't both here, linked and
    /// readable, and stamped from `frame` on, so that this source feeds them to the re-run that makes the world. `None`: none.
    /// Asked before every such replacement, of whatever kind (pe-app's `Sim::would_lose`): after a `None` nothing has to
    /// come from anybody any more, so nobody who leaves can take it along. An action that has no effect any more (a late
    /// kick) is no loss. With `has` unknown, this member's own base and what it linked stand for it. `starts_again`: this
    /// source is to start again there before the world is made ([`Agreement::rebase`]), so each chain has to link from the
    /// other world's head on, too. Default: nothing (a source that keeps all it ever had).
    fn lost_with(
        &self,
        frame: Frame,
        heads: &[ChainHead],
        has: Option<&[ChainRun]>,
        starts_again: bool,
    ) -> Option<Lost> {
        let _ = (frame, heads, has, starts_again);
        None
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

    /// (Regions, step 3d; agreement.md 3b) The members' statements about their parts of the world, instead of frame
    /// signatures; `None`, the default, where everybody has all of it.
    fn stating(&mut self) -> Option<&mut dyn crate::statement::Stating> {
        None
    }

    /// (Regions, step 3) The way for what members tell each other of things that come near them; `None`, the default, where
    /// everybody has all of the world.
    fn carries(&mut self) -> Option<&mut dyn crate::told::Carries> {
        None
    }

    /// (Regions, step 4; agreement.md 3c) What somebody did apart from this member and what has no effect here yet; `None`,
    /// the default, where everything goes in as it comes.
    fn holds_back(&mut self) -> Option<&mut dyn crate::holding::HoldsBack> {
        None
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

    /// What this member has signed of its own state at each of its last `n` signature frames below `below`, newest
    /// first: as it stands now, so a re-run that changed one shows the new root. Empty in a source without frame
    /// signatures.
    fn own_signed(&self, _below: Frame, _n: usize) -> Vec<SigPoint> {
        Vec::new()
    }

    /// (S3 v1.36; regions, step 2) The newest frame `member` signed, as far as this one has it: only whoever has a whole world
    /// signs. `None` without one, and in a source without frame signatures.
    fn newest_signed(&self, member: MemberKey) -> Option<Frame> {
        let _ = member;
        None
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

/// Actions of one chain a world has, one after the other: the chain, and the first and the last seq.
pub type ChainRun = (ChainId, u64, u64);

/// Actions a game would lose with another world ([`Agreement::lost_with`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lost {
    pub chain: ChainId,
    /// Whose they are, if this member knows.
    pub author: Option<MemberKey>,
    /// The first of them, and the last this member's world has of the chain.
    pub first: u64,
    pub last: u64,
    /// The last the other world has.
    pub theirs: u64,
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

    /// A leaving says whether its player goes since their return never got in, with the ends of closed chains or without. Anything else behind them is none.
    #[test]
    fn a_leaving_says_whether_its_player_goes_out() {
        let end = |n: u8| ChainHead {
            chain: ChainId(Hash([n; 32])),
            author: MemberKey([7; 32]),
            seq: u64::from(n),
            entry: EntryRef(Hash([n + 1; 32])),
        };
        let leave = |payload: Vec<u8>| SignedEntry {
            entry: Entry {
                line: LineId::default(),
                author: MemberKey([7; 32]),
                chain: ChainId::default(),
                seq: 1,
                prev: None,
                nonce: None,
                domain: crate::DomainId::default(),
                stamp: Frame(5),
                class: crate::Class::Protocol,
                payload: payload.into(),
                places: Vec::new(),
            },
            sig: crate::Signature([0; 64]),
        };
        let most: Vec<ChainHead> = (0..MAX_LEAVE_ENDS as u8).map(end).collect();
        for ends in [&most[..0], &most[..1], &most[..]] {
            let (plain, out) = (leave(leave_payload(ends)), leave(leave_payload_out(ends)));
            assert_eq!((is_leave(&plain), is_out(&plain), is_leave(&out), is_out(&out)), (true, false, true, true));
            assert_eq!((leave_ends(&plain).as_deref(), leave_ends(&out).as_deref()), (Some(ends), Some(ends)));
            let more = |b: &[u8]| leave([&leave_payload(ends)[..], b].concat());
            assert!([&[0u8][..], &[1, 1], &[2]].iter().all(|b| !is_leave(&more(b)) && !is_out(&more(b))));
        }
    }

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
