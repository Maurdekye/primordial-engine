//! The cut protocol's consensus core: views, proposals, votes over (block, root), certificates, timeouts, the lock,
//! two-chain finality and leader reputation. It knows nothing of entries: a block carries a [`Cut`], and whether a cut
//! is acceptable (its entries held, linked, signed and stamped below its frame; its frame in bounds) is the node's
//! check, made before it calls [`Core::vote`]. The core enforces the rules that keep agreement safe whatever the cut.
//!
//! The rules are the checked model's (models/cuts, `on_propose`, `note_cert`, `leader_in`; docs/spec/agreement.md 3):
//!
//! - A member votes at most once per view, never after timing out in it, and only for a proposal of its current view
//!   from that view's leader whose parent is certified.
//! - **The lock:** the proposal extends the previous view's certificate, or carries a timeout certificate for the
//!   previous view and its parent is at least as high (by view) as the highest certificate in it.
//! - **Two-chain finality:** a block is final when its child, proposed in the very next view, is certified. Its
//!   ancestors are final with it.
//! - **Leader reputation** (DiemBFT v4, a window of `n - quorum(n)` leaders, at least one, two at n = 3; agreement.md
//!   3): a seeded rotation, skipping the leaders of the latest views that timed out, derived from the chain the
//!   proposal itself certifies (option (b), @design-reviewer): a view between two consecutive blocks of the parent's
//!   chain, or between the parent's and the proposal's, had no block in that chain, so it timed out (v0.1.3; before,
//!   only the views between the chain's committed blocks counted). Proposer and voters derive the leader from the
//!   same data, whatever each has committed itself.
//! - **The adaptive timeout:** derived from the measured time a view takes, and growing after each timeout until views
//!   succeed again (required at n = 2: model v0.1, bound-n2-early and ctl-early).
//!
//! Where it departs from the model, and why: docs/spec/agreement.md 7. Votes go to every member, so each member
//! forms certificates itself.
//!
//! Sans-IO: time comes in as [`HostTime`], messages as values. Bad input is an `Err(CoreFault)`, never a panic.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use pe_seams::{
    Cut, CutRef, Frame, Hash, Hasher, HostTime, LineId, MemberKey, SelfTest, Signature, Signer, Verifier, quorum,
};

/// A block's name: the hash of its view, parent, proposer and cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockId(pub Hash);

/// A proposed cut, placed in a view on top of a parent block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub view: u64,
    pub parent: BlockId,
    pub proposer: MemberKey,
    pub cut: Cut,
}

impl Block {
    pub fn id(&self) -> BlockId {
        let mut h = Hasher::new("pe.agree.block");
        h.write_u64(self.view).write_hash(&self.parent.0).write(&self.proposer.0);
        write_cut(&mut h, &self.cut);
        BlockId(h.finish())
    }

    pub fn height(&self) -> u64 {
        self.cut.at.height
    }

    pub fn frame(&self) -> Frame {
        self.cut.at.frame
    }
}

fn write_cut(h: &mut Hasher, cut: &Cut) {
    h.write_hash(&cut.at.line.0).write_u64(cut.at.height).write_u64(cut.at.frame.0);
    h.write_u64(cut.heads.len() as u64);
    for x in &cut.heads {
        h.write_hash(&x.chain.0).write(&x.author.0).write_u64(x.seq).write_hash(&x.entry.0);
    }
}

/// A quorum certificate: q votes for one block with one root. The genesis certificate has no votes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Qc {
    pub block: BlockId,
    pub view: u64,
    pub root: Hash,
    /// Sorted by key, distinct.
    pub votes: Vec<(MemberKey, Signature)>,
}

/// A timeout certificate for a view: q members' timeouts, each with the view of its highest certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tc {
    pub view: u64,
    /// (member, view of its highest certificate, signature), sorted by key, distinct.
    pub timeouts: Vec<(MemberKey, u64, Signature)>,
}

impl Tc {
    /// The view of the highest certificate among its timeouts: the lock.
    pub fn high_view(&self) -> u64 {
        self.timeouts.iter().map(|t| t.1).max().unwrap_or(0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    pub block: Block,
    /// Certifies `block.parent`.
    pub parent_qc: Qc,
    /// For the previous view, when it timed out.
    pub tc: Option<Tc>,
    /// The proposer's signature over the block id.
    pub sig: Signature,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vote {
    pub view: u64,
    pub block: BlockId,
    pub root: Hash,
    pub voter: MemberKey,
    /// Not signed: a hint for the tie rule at n = 2 (divergence.md 5), from an authenticated link.
    pub self_test: SelfTest,
    /// Not signed: the voter's chain heads beyond the cut, so the next proposer learns what it lacks and fetches it
    /// (bounded progress, model v0.2). A hint only; a wrong one costs a fetch.
    pub heads: Vec<pe_seams::ChainHead>,
    /// Not signed: how late the other members' entries reach this voter (stamp-ahead, agreement.md 3). A hint only;
    /// a wrong one moves the author's own lead, which pe-app clamps.
    pub lateness: Vec<Lateness>,
    pub sig: Signature,
}

/// How late one chain's entries reach the reporter, as its votes and timeouts carry it (stamp-ahead, agreement.md 3;
/// @engine-architect's plan): the 95th percentile of the arrival lateness over a window of the chain's
/// recent entries, in frames (negative when they arrive before their stamps), and `seq`, the seq of the entry at
/// that percentile. The author reads the reports on its own chain (`Agreement::own_lateness`) and corrects each by
/// the lead it stamped entry `seq` with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lateness {
    pub author: MemberKey,
    pub chain: pe_seams::ChainId,
    pub frames: i64,
    pub seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timeout {
    pub view: u64,
    pub high_qc: Qc,
    pub voter: MemberKey,
    /// Not signed: the member's chain heads beyond the final cut, as a vote's (a hint; a wrong one costs a fetch).
    /// An abstaining member's timeout carries its heads, so the next leader learns what it lacks (agreement.md 3).
    pub heads: Vec<pe_seams::ChainHead>,
    /// Not signed: as a vote's.
    pub lateness: Vec<Lateness>,
    /// Over (line, view, high_qc.view).
    pub sig: Signature,
}

/// A signed self-test verdict for one split cut (S3 v1.3): the only form in which a verdict counts. Relayed once
/// by every member that first records it, so two different verdicts from one member reach every honest member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub cut: CutRef,
    /// Names `cut` as its split.
    pub verdict: SelfTest,
    pub voter: MemberKey,
    /// Over (line, the split cut, the verdict): [`report_bytes`].
    pub sig: Signature,
}

/// A core message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Msg {
    Propose(Proposal),
    Vote(Vote),
    Timeout(Timeout),
    /// Ask for a block by name (a certified ancestor this member lacks).
    Fetch(BlockId),
    /// A self-test report.
    Report(Report),
    /// Ask one holder for the committed blocks after `after`, which is at `height`: oldest first, up to
    /// [`RANGE_BYTES`] (the block-fetch cliff, v0.1.3). A member behind asks from its committed block, then from the
    /// last block it took in.
    FetchAfter {
        after: BlockId,
        height: u64,
    },
    /// The answer: the holder's committed blocks after `after`, oldest first. Empty when the asker is level with or
    /// ahead of the holder, or `after` isn't on the holder's committed chain.
    Blocks {
        after: BlockId,
        chain: Vec<Proposal>,
    },
    /// `after` is older than anything the holder keeps.
    NotKept {
        after: BlockId,
    },
}

impl Msg {
    /// A message another member may forward from its origin (scale fix 5.1): a proposal, vote, timeout or report.
    /// Fetches and their answers go between two members only.
    pub fn forwardable(&self) -> bool {
        matches!(self, Msg::Propose(_) | Msg::Vote(_) | Msg::Timeout(_) | Msg::Report(_))
    }
}

/// Why a message was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoreFault {
    NotMember,
    BadSignature,
    /// A certificate that does not verify (too few votes, a duplicate, a bad signature, mixed roots).
    BadCertificate,
    /// The block breaks a structural rule (line, height, parent, view order).
    BadBlock,
    /// Two different votes, timeouts or proposals from one member in one view.
    Equivocation,
    /// A self-test report that names another split than its cut.
    BadReport,
    /// A vote whose view is not its block's view (or a vote for the genesis).
    BadVote,
}

/// What the core reports to its node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoreEvent {
    Proposed {
        block: BlockId,
        proposer: MemberKey,
    },
    /// A block is final, in chain order, with the certificate that certified it.
    Final {
        block: Block,
        qc: Qc,
    },
    /// Votes for a block split so no root can reach a quorum.
    RootSplit {
        block: BlockId,
        roots: Vec<(Hash, Vec<(MemberKey, SelfTest)>)>,
    },
    /// Two final blocks that do not extend each other: more than t members are faulty. Never expected.
    Conflict {
        block: BlockId,
    },
    /// A member equivocated (votes, timeouts or proposals in one view).
    Equivocation {
        member: MemberKey,
        view: u64,
    },
    /// A member sent two different self-test verdicts for one split: shown as `Failed` from now on.
    VerdictEquivocation {
        member: MemberKey,
        cut: CutRef,
    },
    /// Every other member said it no longer keeps the blocks this member lacks: it can't catch up in this session.
    /// Reported once.
    CannotCatchUp,
}

/// Where a message goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum To {
    All,
    One(MemberKey),
}

/// Timing, every limit a duration (user ruling).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// The least time between a block and its child's proposal: the cut cadence.
    pub cadence_ns: i64,
    /// The view timeout's floor, beyond the cadence.
    pub min_timeout_ns: i64,
    /// Its ceiling.
    pub max_timeout_ns: i64,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing { cadence_ns: 100_000_000, min_timeout_ns: 300_000_000, max_timeout_ns: 10_000_000_000 }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub line: LineId,
    /// Sorted, distinct.
    pub members: Vec<MemberKey>,
    /// The line's first cut (height 0); its frame is where the line starts.
    pub genesis: Cut,
    pub timing: Timing,
    /// The membership epoch (agreement.md 8): 0 from genesis, then one more at each reconfiguring cut, whose cut is
    /// this epoch's `genesis`. Votes, timeouts and proposals are signed under the epoch's domain, so a message of
    /// another epoch counts for nothing in this one.
    pub epoch: u64,
}

/// The domain an epoch's messages are signed under: the line itself in epoch 0 (so its signatures are unchanged), a
/// hash of the line and the epoch after.
pub fn epoch_domain(line: LineId, epoch: u64) -> LineId {
    if epoch == 0 {
        return line;
    }
    let mut h = pe_seams::Hasher::new("pe.agree.epoch");
    h.write(&line.0.0);
    h.write_u64(epoch);
    LineId(h.finish())
}

/// The hash an invite pins an epoch's members by (agreement.md 8; @engine-architect, pe-app's invite): the line, the
/// epoch and the members, sorted and distinct.
pub fn members_hash(line: LineId, epoch: u64, members: &[MemberKey]) -> Hash {
    let mut sorted = members.to_vec();
    sorted.sort();
    sorted.dedup();
    let mut h = pe_seams::Hasher::new("pe.agree.members");
    h.write(&line.0.0);
    h.write_u64(epoch);
    h.write_u64(sorted.len() as u64);
    for m in &sorted {
        h.write(&m.0);
    }
    h.finish()
}

/// The planted defects of the harness's mutation tests, named as the model's controls (docs/spec/agreement.md 6).
/// The names always exist; a node can be given one only with the `mutants` feature, and none is ever in production
/// state: without the feature no field holds one, and every check below is the constant `false`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mutation {
    /// d1: vote without holding and validating each chain in order back to the parent's head.
    VoteWithoutChainValidation,
    /// Vote for the proposer's cut without checking it at all.
    AcceptProposalUnchecked,
    /// A quorum one smaller than `quorum(n)`: split-brain.
    QuorumOneTooSmall,
    /// Vote ignoring the timeout certificate's highest certificate.
    NoLockRule,
    /// Hold entries without checking their author's signature.
    NoSignatureCheck,
    /// Never time out a view: a faulty proposer stalls the line.
    NoTimeouts,
    /// Votes carry no root: a diverged replica confirms without learning it.
    VoteWithoutRoot,
    /// No per-author rate budget (inert until the budget exists).
    RateLimitRemoved,
    /// Accept a cut's frame however far beyond the voter's present.
    HorizonRuleOff,
    /// The outage rule's voter side off: vote for a cut that omits an own entry stamped below its frame.
    NoAbstention,
    /// The outage rule's leader side off: name a cut's frame whatever backlog other members claim.
    NoBacklogCap,
    /// F3 S2's leader side off: name a cut's frame whatever the members report having stepped.
    NoProgressCap,
    /// v0.1.3's cut floor off: a leader's lag may hold its cut at or below the parent's frame, and its view times out.
    NoCutFloor,
    /// Scale fix 5.1's (b) without its bound: the leader's cap holds a chain that keeps advancing for as long as it
    /// does.
    CapWaitUnbounded,
    /// The leader's cap before v0.1.3's far-below-the-parent rule: a chain whose held stamp is more than the lag cap
    /// below the parent frame is waited for as long as any other (the 30 s stand-still after a long dark at n = 3).
    CapHeldBelowParent,
    /// The leader's cap before v0.1.4's hold bucket: an author's time holding the cut at the parent is never budgeted,
    /// so a stale-stamped drip holds it for as long as it goes on.
    NoHoldBucket,
    /// The hold bucket without its lockout: once refilled, an author's claims hold at or below the parent again.
    NoLockout,
    /// [`Mutation::NoProgressCap`] together with the leader rule before v0.1.3 (the gap since the parent folded into
    /// the window of the chain committed within the parent's, and a window of one at n = 3): the stand-still on a
    /// slow link that the near-cap pacing guard's control needs, which the v0.1.3 rule no longer produces.
    NoProgressCapOldLeaders,
}

/// The stored block, with what came with it.
#[derive(Clone, Debug)]
struct Stored {
    proposal: Proposal,
    /// When this member first held it.
    seen: HostTime,
    /// The reputation state of its chain, were it final.
    rep: Rep,
}

/// Most leaders the reputation window holds (`n - quorum(n)` is 2 up to n = 8, 5 at n = 16). The model's
/// `rep_window` has no cap; the two differ only from n = 27 (`n - q` = 9).
const MAX_BAD: usize = 8;

/// The most timed-out views of one gap folded into the reputation window ([`Core::fold_gap`]): a gap is rarely more
/// than a few views; the bound keeps the leader derivation cheap whatever a gap's length.
const MAX_FOLD: u64 = 1024;

/// Leader reputation along a chain of final blocks: the view of the latest, and the member indices of the leaders of
/// the latest views that timed out, newest first: a window of `n - quorum(n)` leaders (at least one), as many as may
/// crash with the rest still a quorum; two at n = 3 (v0.1.3, the seed-71 stall: with one, a dark member and a capped
/// one leave no two certified views in a row). Up to n = 5 otherwise one, the latest timed-out view's leader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Rep {
    prev_view: u64,
    bad: [u16; MAX_BAD],
    bad_len: u8,
}

impl Rep {
    fn bad(&self) -> &[u16] {
        &self.bad[..self.bad_len as usize]
    }
}

/// What the leader derivation needs of a block, kept for committed blocks after their bodies are pruned.
#[derive(Clone, Copy, Debug)]
struct Hdr {
    view: u64,
    rep: Rep,
}

/// How many committed blocks' headers (and proposals) stay after pruning, so a voter that has committed further than a
/// proposal certifies can still derive that proposal's leader, and a member that fell behind can fetch the blocks it
/// missed. Past it, the voter refuses (a timeout, never safety), and a member further behind needs an import (join).
const HEADER_HISTORY: usize = 256;

/// Votes, timeouts and orphan proposals are kept only up to this many views above the current one (a faulty member
/// can't grow them without limit; certificates carried in proposals and timeouts still move a member past it).
const VIEW_WINDOW: u64 = 16;

/// Self-test reports are kept for split cuts from the committed height up to this many heights above it.
const REPORT_WINDOW: u64 = 64;

/// A block still missing is asked for again after this long, doubling to `REFETCH_MAX_NS` while the same gap stays
/// open (a fetch is sent once per block, and one lost would otherwise leave the gap open for good).
const REFETCH_FIRST_NS: i64 = 1_000_000_000;
const REFETCH_MAX_NS: i64 = 8_000_000_000;
/// At most this many gaps asked for again per re-send.
const REFETCH_GAPS: usize = 4;
/// What one requester may be sent in ranged answers per second, in encoded bytes: four full answers. An honest
/// member asks once per answer or per back-off; a member asking every tick gets no more than this (@world-chunks' M2,
/// @fable-reviewer's M3).
pub const RANGE_SERVE_BYTES_PER_S: usize = 4 * RANGE_BYTES;

/// Ranged answers sent per requester in the current second ([`RANGE_SERVE_BYTES_PER_S`]).
#[derive(Clone, Debug, Default)]
pub(crate) struct ServeBudget(BTreeMap<MemberKey, (i64, usize)>);

impl ServeBudget {
    /// How many bytes `who` may be sent at `now_ns`: any answer while nothing is counted this second, else what is
    /// left. A holder checks it before it copies a range (@fable-reviewer's nit), so a flood of asks costs no copies.
    pub(crate) fn room(&self, who: MemberKey, now_ns: i64) -> usize {
        match self.0.get(&who) {
            Some(&(start, used)) if used > 0 && now_ns.saturating_sub(start) < 1_000_000_000 => {
                RANGE_SERVE_BYTES_PER_S.saturating_sub(used)
            }
            _ => usize::MAX,
        }
    }

    /// Whether `who` may be sent `bytes` more at `now_ns`; if so, they are counted.
    pub(crate) fn allow(&mut self, who: MemberKey, bytes: usize, now_ns: i64) -> bool {
        let (start, used) = self.0.entry(who).or_insert((now_ns, 0));
        if now_ns.saturating_sub(*start) >= 1_000_000_000 {
            (*start, *used) = (now_ns, 0);
        }
        if *used > 0 && *used + bytes > RANGE_SERVE_BYTES_PER_S {
            return false;
        }
        *used += bytes;
        true
    }
}

/// A ranged answer's budget, in encoded bytes (at least one block): about 85 blocks at n = 3, 68 at n = 4. Each answer
/// reaches the node as one burst of finals to judge (measured: 338 finals in one step took 0.37 s at 256 KiB), and at a
/// 0.6 s round trip it still fetches over 100 blocks a second against the 10 made.
pub const RANGE_BYTES: usize = 64 << 10;
/// The committed bodies a holder keeps to serve members catching up, in encoded bytes: about 1-2 h at 10 blocks a second
/// at n = 3-8 (@world-chunks' sizes, 764-1,655 B a proposal). Far past `keep_s`.
pub const BODY_BYTES: usize = 64 << 20;

/// A member's ranged catch-up (the block-fetch cliff, v0.1.3): which block it asks from, of which holder, and when.
#[derive(Clone, Debug)]
struct CatchUp {
    /// Ask for the committed blocks after this one (id, height): the committed block, or the last block taken in.
    from: (BlockId, u64),
    /// The holder asked, one at a time.
    holder: MemberKey,
    /// When to ask (again), and the back-off, as `refetch_step`'s.
    due: HostTime,
    backoff: i64,
    /// The holders that said they keep nothing as old as the committed block, since the last progress.
    not_kept: BTreeSet<MemberKey>,
}

/// A holder's answer to `FetchAfter { after, height }` from committed bodies kept in commit order (`order`: id, height,
/// encoded bytes; `bodies` by id), its committed block being `committed` (@world-chunks' rules, @fable-reviewer's
/// "not on my chain"). Shared by the current core and the node's ended epochs. `None` when the blocks to send come to
/// more than `room` (the requester's serve budget left): the range is sized from the kept sizes before any is copied.
pub(crate) fn range_from(
    order: &VecDeque<(BlockId, u64, usize)>,
    bodies: &BTreeMap<BlockId, Proposal>,
    committed: (BlockId, u64),
    after: BlockId,
    height: u64,
    room: usize,
) -> Option<(Msg, usize)> {
    let empty = Some((Msg::Blocks { after, chain: Vec::new() }, 0));
    // Level with this holder, or ahead of it: nothing to give, and no sign the asker can't catch up.
    if after == committed.0 || height >= committed.1 {
        return empty;
    }
    let Some(&(first, lo, _)) = order.front() else { return Some((Msg::NotKept { after }, 0)) };
    let start = if height + 1 == lo && bodies.get(&first).is_some_and(|p| p.block.parent == after) {
        // The block just below the first body kept (an epoch's genesis, when nothing was dropped yet).
        0
    } else if height < lo {
        return Some((Msg::NotKept { after }, 0));
    } else {
        let i = (height - lo) as usize;
        // Not on this holder's committed chain (the asker's last block taken in is only certified): no fault.
        if order.get(i).is_none_or(|(id, h, _)| *id != after || *h != height) {
            return empty;
        }
        i + 1
    };
    // At least two blocks when there are two: the asker feeds all but the last (@fable-reviewer's Low). Sized first,
    // from the kept sizes, then copied only if the budget allows it.
    let (mut count, mut bytes) = (0, 0);
    for (id, _, b) in order.iter().skip(start) {
        if (count >= 2 && bytes + b > RANGE_BYTES) || !bodies.contains_key(id) {
            break;
        }
        bytes += b;
        count += 1;
    }
    if bytes > room {
        return None;
    }
    let chain = order.iter().skip(start).take(count).filter_map(|(id, _, _)| bodies.get(id).cloned()).collect();
    Some((Msg::Blocks { after, chain }, bytes))
}

/// The re-send timer, given its state (the lowest gap it is timing, when it is next due, its back-off), the lowest gap
/// now open and the time: the next state, and whether to send now. The first re-send comes 1 s after a gap is seen,
/// then the back-off doubles to 8 s while the same gap stays lowest. When the lowest gap changes, the back-off starts
/// at 1 s again but the earlier due time is kept, so gaps that keep changing (orphans from a faulty proposer whose
/// parents nobody serves) can't put a re-send off for good (@design-reviewer's L1 on aec278df).
fn refetch_step(
    state: Option<(BlockId, HostTime, i64)>,
    first: BlockId,
    now: HostTime,
) -> ((BlockId, HostTime, i64), bool) {
    let (due, backoff) = match state {
        Some((g, due, backoff)) if g == first => (due, backoff),
        Some((_, due, _)) => (due.min(now.plus_nanos(REFETCH_FIRST_NS)), REFETCH_FIRST_NS),
        None => (now.plus_nanos(REFETCH_FIRST_NS), REFETCH_FIRST_NS),
    };
    if now >= due {
        let backoff =
            if state.is_some_and(|(g, _, _)| g == first) { (backoff * 2).min(REFETCH_MAX_NS) } else { backoff };
        ((first, now.plus_nanos(backoff), backoff), true)
    } else {
        ((first, due, backoff), false)
    }
}
/// At most this many split cuts with a verdict per member (a bound on what a faulty member can make others store).
const REPORTS_PER_MEMBER: usize = 16;

/// A member's verdict for one split: the first signed one, or `Failed` once it sent a second, different one.
#[derive(Clone, Debug)]
struct Verdict {
    shown: SelfTest,
    equivocated: bool,
}

#[derive(Clone, Debug, Default)]
struct VoteSet {
    view: u64,
    by_root: BTreeMap<Hash, Vec<(MemberKey, Signature, SelfTest)>>,
}

/// What a leader needs to propose: the parent and the certificates its proposal carries.
#[derive(Clone, Debug)]
pub struct Lead {
    pub view: u64,
    pub parent: Block,
    pub parent_qc: Qc,
    pub tc: Option<Tc>,
    /// Not before this time (the cadence).
    pub not_before: HostTime,
}

pub struct Core {
    cfg: Config,
    me: MemberKey,
    /// The epoch's members that don't vote (agreement.md 8, "Non-voters"), sorted: their messages are taken (a fetch,
    /// a relayed proposal or report), but nothing they sign counts.
    followers: Vec<MemberKey>,
    q: usize,
    offset: u64,
    genesis: Block,
    genesis_id: BlockId,
    blocks: BTreeMap<BlockId, Stored>,
    /// Certificates by block.
    certs: BTreeMap<BlockId, Qc>,
    /// Proposals waiting for their parent block, per (view, proposer).
    orphans: BTreeMap<(u64, MemberKey), Proposal>,
    /// Blocks taken in after their parent arrived later than they did (a child before its parent).
    orphans_adopted: u64,
    /// Steps the gap walks have taken (`gap_below_in`), for the test of their cost.
    #[cfg(test)]
    gap_steps: std::cell::Cell<u64>,
    shared_cuts: std::cell::Cell<u64>,
    /// Votes for a block not yet held: at most one per voter, the highest view, counted when the block arrives.
    pending_votes: BTreeMap<MemberKey, Vote>,
    requested: BTreeSet<BlockId>,
    /// The re-send of missing blocks' fetches: the lowest gap it is timing, when it is next due, and its back-off.
    refetch: Option<(BlockId, HostTime, i64)>,
    /// Fetches sent again because a gap stayed open (`refetch`).
    refetches: u64,
    /// The block a member proposed in a view, per (view, proposer).
    proposed_in: BTreeMap<(u64, MemberKey), BlockId>,
    // Votes: per view, per voter, the vote; per block, by root.
    votes_by_voter: BTreeMap<(u64, MemberKey), (BlockId, Hash)>,
    votes: BTreeMap<BlockId, VoteSet>,
    split_reported: BTreeSet<BlockId>,
    /// Views abandoned at once, whose timeout does not grow the next one: a root split was seen, this member
    /// abstained (the outage rule, agreement.md 3), or more than n - q members timed out in it, so it can't be
    /// certified.
    quick_views: BTreeSet<u64>,
    /// Views whose timeout doesn't grow the next one, though they run to their timer: this member led them and only
    /// its backlog cap stopped its cut (the outage rule).
    spared_views: BTreeSet<u64>,
    /// The chain heads this member's next timeouts carry (set by the node before each tick).
    timeout_heads: Vec<pe_seams::ChainHead>,
    /// The lateness reports this member's next votes and timeouts carry (set by the node before each tick).
    lateness: Vec<Lateness>,
    timeouts: BTreeMap<u64, BTreeMap<MemberKey, (u64, Signature)>>,
    tcs: BTreeMap<u64, Tc>,

    view: u64,
    view_entered: HostTime,
    high_qc: Qc,
    last_voted: u64,
    timed_out: u64,
    /// This member's timeouts for its current and previous view, re-sent every timeout period, so members that lost
    /// them (an outage past pe-net's idle limit, transport.md 3.2) can still form the certificate: the previous view's
    /// is the one whose certificate moved this member on, which the others may lack.
    recent_timeouts: BTreeMap<u64, Timeout>,
    last_resend: HostTime,
    /// Time out this view at the next tick: t + 1 members timed out in it, so at least one honest member is there.
    join_view: u64,
    proposed_view: u64,
    /// The timeout's backoff: views that timed out, halved at each commit, never reset by a certificate alone. On an
    /// asymmetric link a member can form every other view's certificate early and time out the next before its leader
    /// can propose, so views alternate certified and timed out, and the two-chain rule never commits (finality-stall
    /// item, @coordinator-opus; halving, not zeroing, so a steady slow link doesn't
    /// drop back to a too-short timeout after each commit, @fable-reviewer).
    consecutive_timeouts: u32,
    /// Exponentially weighted time from entering a view to its certificate, ns.
    view_time_ns: i64,
    /// Exponentially weighted time from entering a view to its rightful leader's proposal arriving, ns (None until the
    /// first sample, which is taken whole; a sample of 0, as when the proposal's own certificate starts the view, is a
    /// real sample, @design-reviewer's Low on 3ab9c3be). It includes the cadence the leader waits before proposing,
    /// which the view time leaves out, so the timeout's 2 x wait counts the cadence (0.1 s) twice over: harmless at
    /// that size, and it only lengthens the timeout (the reviewer's nit). Sampled once per view, from another member's proposal that passed the checks (and decayed by a
    /// view this member led and saw certified), clamped at this
    /// view's timeout, and also in a view that timed out before the proposal came (@fable-reviewer):
    /// the view time alone samples only views that succeeded, and misses a member that enters views ahead of its
    /// leader. The clamp means a leader can raise others' timeouts no faster than it already can by proposing late.
    proposal_wait_ns: Option<i64>,
    /// The last view whose proposal wait was sampled.
    wait_sampled: u64,

    committed: BlockId,
    committed_height: u64,
    committed_view: u64,
    /// A block whose finality is known but whose ancestors are still being fetched.
    commit_target: Option<BlockId>,
    /// Headers of recently committed blocks, oldest first (leader derivation below the committed block).
    history: BTreeMap<BlockId, Hdr>,
    history_order: VecDeque<BlockId>,
    /// The proposals of the same recently committed blocks, served to a member that fetches them to catch up.
    history_bodies: BTreeMap<BlockId, Proposal>,
    /// The committed bodies held, in commit order: (id, height, encoded bytes), capped at [`BODY_BYTES`] in all.
    body_order: VecDeque<(BlockId, u64, usize)>,
    body_bytes: usize,
    /// [`BODY_BYTES`] unless the node's config lowers it (`NodeConfig::body_bytes`).
    body_cap: usize,
    catch_up: Option<CatchUp>,
    /// This member was told it can't catch up (`CoreEvent::CannotCatchUp`): once per session.
    catch_up_told: bool,
    range_served: ServeBudget,
    /// Orphans whose parent just arrived, taken in one by one (see `on_proposal`).
    adopting: Vec<Proposal>,
    adopting_now: bool,
    /// While above 0, blocks come in as a batch (orphans adopted, a range taken in): a commit leaves the fetch set's
    /// trim to the batch's end (`trim_due`), which is the same set once the batch is in ([`Core::trim_fetches`]).
    batching: u32,
    trim_due: bool,
    ranges_taken: u64,
    /// Self-test verdicts per split cut and member (S3 v1.3).
    verdicts: BTreeMap<CutRef, BTreeMap<MemberKey, Verdict>>,

    out: Vec<(To, Msg)>,
    events: Vec<CoreEvent>,
    #[cfg(feature = "mutants")]
    mutation: Option<Mutation>,
}

const TC_DOMAIN: &str = "pe.agree.timeout";
const VOTE_DOMAIN: &str = "pe.agree.vote";
const PROPOSE_DOMAIN: &str = "pe.agree.propose";
const REPORT_DOMAIN: &str = "pe.agree.selftest";

/// The bytes a vote signs.
pub fn vote_bytes(line: LineId, view: u64, block: BlockId, root: Hash) -> Vec<u8> {
    let mut h = Hasher::new(VOTE_DOMAIN);
    h.write_hash(&line.0).write_u64(view).write_hash(&block.0).write_hash(&root);
    h.finish().0.to_vec()
}

/// The bytes a timeout signs.
pub fn timeout_bytes(line: LineId, view: u64, high_view: u64) -> Vec<u8> {
    let mut h = Hasher::new(TC_DOMAIN);
    h.write_hash(&line.0).write_u64(view).write_u64(high_view);
    h.finish().0.to_vec()
}

/// The bytes a self-test report signs: (line, the split cut, the verdict).
pub fn report_bytes(cut: CutRef, verdict: SelfTest) -> Vec<u8> {
    let mut h = Hasher::new(REPORT_DOMAIN);
    h.write_hash(&cut.line.0).write_u64(cut.height).write_u64(cut.frame.0).write_u8(match verdict {
        SelfTest::NotRun => 0,
        SelfTest::Passed { .. } => 1,
        SelfTest::Failed { .. } => 2,
    });
    h.finish().0.to_vec()
}

/// The bytes a proposer signs.
pub fn propose_bytes(line: LineId, block: BlockId) -> Vec<u8> {
    let mut h = Hasher::new(PROPOSE_DOMAIN);
    h.write_hash(&line.0).write_hash(&block.0);
    h.finish().0.to_vec()
}

impl Core {
    pub fn new(cfg: Config, me: MemberKey, now: HostTime) -> Core {
        let q = quorum(cfg.members.len());
        let offset = {
            let h = Hash::of("pe.agree.rotation", &epoch_domain(cfg.line, cfg.epoch).0.0);
            u64::from_le_bytes(h.0[..8].try_into().unwrap_or([0; 8]))
        };
        let genesis =
            Block { view: 0, parent: BlockId(Hash::ZERO), proposer: MemberKey([0; 32]), cut: cfg.genesis.clone() };
        let genesis_id = genesis.id();
        let gqc = Qc { block: genesis_id, view: 0, root: Hash::ZERO, votes: Vec::new() };
        let mut certs = BTreeMap::new();
        certs.insert(genesis_id, gqc.clone());
        let base = cfg.timing.min_timeout_ns;
        Core {
            q,
            offset,
            genesis_id,
            blocks: BTreeMap::new(),
            certs,
            orphans: BTreeMap::new(),
            orphans_adopted: 0,
            #[cfg(test)]
            gap_steps: std::cell::Cell::new(0),
            shared_cuts: std::cell::Cell::new(0),
            pending_votes: BTreeMap::new(),
            requested: BTreeSet::new(),
            refetch: None,
            refetches: 0,
            proposed_in: BTreeMap::new(),
            votes_by_voter: BTreeMap::new(),
            votes: BTreeMap::new(),
            split_reported: BTreeSet::new(),
            quick_views: BTreeSet::new(),
            timeout_heads: Vec::new(),
            lateness: Vec::new(),
            spared_views: BTreeSet::new(),
            timeouts: BTreeMap::new(),
            tcs: BTreeMap::new(),
            view: 1,
            view_entered: now,
            high_qc: gqc,
            followers: Vec::new(),
            last_voted: 0,
            timed_out: 0,
            recent_timeouts: BTreeMap::new(),
            last_resend: now,
            join_view: 0,
            proposed_view: 0,
            consecutive_timeouts: 0,
            view_time_ns: base,
            proposal_wait_ns: None,
            wait_sampled: 0,
            committed: genesis_id,
            committed_height: 0,
            committed_view: 0,
            commit_target: None,
            history: BTreeMap::new(),
            history_order: VecDeque::new(),
            history_bodies: BTreeMap::new(),
            body_order: VecDeque::new(),
            body_bytes: 0,
            body_cap: BODY_BYTES,
            catch_up: None,
            catch_up_told: false,
            range_served: ServeBudget::default(),
            adopting: Vec::new(),
            adopting_now: false,
            batching: 0,
            trim_due: false,
            ranges_taken: 0,
            verdicts: BTreeMap::new(),
            out: Vec::new(),
            events: Vec::new(),
            #[cfg(feature = "mutants")]
            mutation: None,
            me,
            genesis,
            cfg,
        }
    }

    /// Plant a defect (feature `mutants` only).
    #[cfg(feature = "mutants")]
    pub fn set_mutation(&mut self, m: Option<Mutation>) {
        self.mutation = m;
        let q = quorum(self.cfg.members.len());
        self.q = if m == Some(Mutation::QuorumOneTooSmall) { q.saturating_sub(1).max(1) } else { q };
    }

    #[cfg(feature = "mutants")]
    pub fn mutated(&self, m: Mutation) -> bool {
        self.mutation == Some(m)
            || (m == Mutation::NoProgressCap && self.mutation == Some(Mutation::NoProgressCapOldLeaders))
    }

    #[cfg(not(feature = "mutants"))]
    #[inline(always)]
    pub fn mutated(&self, _m: Mutation) -> bool {
        false
    }

    /// The domain this epoch's messages are signed under.
    fn domain(&self) -> LineId {
        epoch_domain(self.cfg.line, self.cfg.epoch)
    }

    pub fn epoch(&self) -> u64 {
        self.cfg.epoch
    }

    pub fn view(&self) -> u64 {
        self.view
    }

    /// Whether `voter`'s vote in `view` reached this member (kept while that view is at or above the committed one).
    pub fn voted_in(&self, view: u64, voter: &MemberKey) -> bool {
        self.votes_by_voter.contains_key(&(view, *voter))
    }

    pub fn quorum(&self) -> usize {
        self.q
    }

    pub fn members(&self) -> &[MemberKey] {
        &self.cfg.members
    }

    /// The epoch's genesis block: the line's first cut in epoch 0, the reconfiguring cut E after.
    pub fn genesis(&self) -> &Block {
        &self.genesis
    }

    pub fn high_qc(&self) -> &Qc {
        &self.high_qc
    }

    pub fn committed(&self) -> (BlockId, u64) {
        (self.committed, self.committed_height)
    }

    /// A block this member holds whose cut is `cut`: the votable proposal's first (the block a vote goes to), then the
    /// genesis, then the one held of the highest view. `None` if two held blocks carry the cut under different
    /// parents: the cut's verdicts depend on its ancestry, and the cut doesn't name it (counted in `shared_cuts`).
    /// How many blocks arrived before their parent and were taken in once it came.
    pub fn orphans_adopted(&self) -> u64 {
        self.orphans_adopted
    }

    /// How many fetches were sent again because a missing block stayed missing past the back-off.
    /// Ranged answers taken in (the block-fetch cliff's catch-up).
    pub fn ranges_taken(&self) -> u64 {
        self.ranges_taken
    }

    pub fn refetches(&self) -> u64 {
        self.refetches
    }

    pub fn block_with_cut(&self, cut: &Cut) -> Option<&Block> {
        if let Some(p) = self.votable().filter(|p| p.block.cut == *cut) {
            return Some(&p.block);
        }
        if self.genesis.cut == *cut {
            return Some(&self.genesis);
        }
        let same: Vec<&Block> = self.blocks.values().map(|s| &s.proposal.block).filter(|b| b.cut == *cut).collect();
        if same.iter().any(|b| b.parent != same[0].parent) {
            // One cut under two parents: the answers may differ, and nothing says which block is meant
            // (@design-reviewer, @harness-eng). Counted, and no answer rather than a guess.
            self.shared_cuts.set(self.shared_cuts.get() + 1);
            return None;
        }
        same.into_iter().max_by_key(|b| (b.view, b.id().0.0))
    }

    /// How often a cut other than the votable one was looked up that two held blocks carry under different parents.
    /// It should stay 0; if it fires, `Cut` should come to name its parent or block (a seam change).
    pub fn shared_cuts(&self) -> u64 {
        self.shared_cuts.get()
    }

    /// The shortest certified chain from block `to` up to a block that is final under the two-chain rule, oldest first,
    /// each block with a certificate of it: `to`, then its certified descendants up to the first block whose parent is
    /// in the very previous view (that parent is then final, and `to` with it). `None` if this member holds no such
    /// chain within [`crate::epoch::MAX_CERT_BLOCKS`] blocks. An epoch certificate (crate::epoch).
    pub fn certified_chain(&self, to: BlockId) -> Option<Vec<(Block, Qc)>> {
        let (proposals, top) = self.certified_proposals(to)?;
        Some(crate::epoch::chain_of(&proposals, &top))
    }

    /// The same chain as [`Core::certified_chain`], as the blocks' proposals (each carries its parent's certificate)
    /// and the top's certificate: what a member that missed the epoch's reconfiguring cut takes in
    /// ([`Core::adopt`]).
    ///
    /// Built upward from `to`, over the bodies held (live and committed), breadth first, so it is the shortest. It used
    /// to walk down from the highest certificate, which failed once the core had gone more than `MAX_CERT_BLOCKS`
    /// blocks past `to` (a member whose finality lagged its core when it switched epochs) or when the highest
    /// certified body wasn't held: such a member had no start record to give a joiner (finding A).
    pub fn certified_proposals(&self, to: BlockId) -> Option<(Vec<Proposal>, Qc)> {
        let bodies = || self.blocks.values().map(|s| &s.proposal).chain(self.history_bodies.values());
        let body = |id: &BlockId| self.blocks.get(id).map(|s| &s.proposal).or_else(|| self.history_bodies.get(id));
        let mut children: BTreeMap<BlockId, Vec<&Proposal>> = BTreeMap::new();
        for p in bodies() {
            children.entry(p.block.parent).or_default().push(p);
        }
        // A certificate of `id`: held, the highest one, or carried by a child held.
        let qc_of = |id: &BlockId| {
            self.certs
                .get(id)
                .or_else(|| (self.high_qc.block == *id).then_some(&self.high_qc))
                .or_else(|| children.get(id).and_then(|c| c.iter().map(|p| &p.parent_qc).find(|q| q.block == *id)))
                .cloned()
        };
        let root = body(&to)?;
        // Breadth first over certified children; `from` links each block reached to its parent in the walk.
        let mut from: BTreeMap<BlockId, BlockId> = BTreeMap::new();
        let mut level = vec![root];
        for _ in 1..crate::epoch::MAX_CERT_BLOCKS {
            let mut next = Vec::new();
            for p in level {
                let pid = p.block.id();
                for c in children.get(&pid).into_iter().flatten() {
                    let cid = c.block.id();
                    if from.contains_key(&cid) || c.block.view <= p.block.view || qc_of(&cid).is_none() {
                        continue;
                    }
                    from.insert(cid, pid);
                    if c.block.view == p.block.view + 1 {
                        // `p` is final; the chain ends at `c`, with `c`'s certificate on top.
                        let top = qc_of(&cid)?;
                        let mut out = vec![(*c).clone()];
                        let mut id = pid;
                        while id != to {
                            out.push(body(&id)?.clone());
                            id = *from.get(&id)?;
                        }
                        out.push(root.clone());
                        out.reverse();
                        return Some((out, top));
                    }
                    next.push(*c);
                }
            }
            if next.is_empty() {
                return None;
            }
            level = next;
        }
        None
    }

    /// Take in an epoch certificate (agreement.md 8: a member that missed its epoch's reconfiguring cut E): each
    /// proposal as a block this member fetched, then the top's certificate. The certificates count as any carried
    /// certificate does, so the two-chain rule commits E here, and the ancestors this member lacks are fetched as
    /// usual (`Msg::Fetch`). Every proposal and certificate is checked as on arrival; the first that fails is
    /// returned, and what came before it stays taken in (each is certified, so harmless).
    pub fn adopt(
        &mut self,
        proposals: Vec<Proposal>,
        top: &Qc,
        now: HostTime,
        verifier: &dyn Verifier,
    ) -> Result<(), CoreFault> {
        if proposals.last().is_none_or(|p| p.block.id() != top.block) {
            return Err(CoreFault::BadCertificate);
        }
        self.check_qc(top, verifier)?;
        let lowest = proposals.first().map(|p| p.block.parent);
        for p in proposals {
            let id = p.block.id();
            let marked = !self.blocks.contains_key(&id) && self.requested.insert(id);
            if let Err(f) = self.on_proposal(p, now, verifier) {
                // A forged copy of a real block mustn't stop this member from fetching the real one.
                if marked {
                    self.requested.remove(&id);
                }
                return Err(f);
            }
        }
        self.note_qc(top, now);
        if self.commit_target.is_some() {
            self.advance_commit();
        }
        // Ask again for the gap below E: a fetch is sent once per block, and one lost on a link that has just come back
        // (or before it did) would leave it open for good. Only the gap this certificate needs (@design-reviewer's Low 1
        // on 5d532552: `requested` also holds ids nobody will serve, which must not crowd it out): walk down from E's
        // parent through the orphans held to the first block neither held nor committed. Each certificate taken in
        // follows a fresh answer, so this repeats at the ask's back-off (1 s doubling to 8 s), not more often.
        if let Some(gap) = lowest.and_then(|id| self.gap_below(id)) {
            self.out.push((To::All, Msg::Fetch(gap)));
        }
        Ok(())
    }

    /// The first block below `id` this member lacks: `id` itself if it is neither held, held as an orphan, nor the
    /// committed block or the genesis; else the same walk from the orphan's parent. `None` once the walk reaches a held
    /// block (its ancestry is complete) or the committed one.
    fn gap_below(&self, id: BlockId) -> Option<BlockId> {
        self.gap_below_in(&self.orphan_parents(), &mut HashMap::new(), id)
    }

    /// Each held orphan's parent, by the orphan's id: what [`Core::gap_below_in`] walks through.
    fn orphan_parents(&self) -> HashMap<BlockId, BlockId> {
        self.orphans.values().map(|o| (o.block.id(), o.block.parent)).collect()
    }

    /// [`Core::gap_below`] over `parents` built once, with `memo` holding each orphan a walk has passed and the walk's
    /// answer, so walks that meet share the rest. Orphans hanging off one gap then cost one walk between them, not one
    /// each: S1's slow member held hundreds, and a walk per orphan per tick made each tick quadratic in them
    /// (@shader-lang's profile of S-slow, 2026-12-01).
    fn gap_below_in(
        &self,
        parents: &HashMap<BlockId, BlockId>,
        memo: &mut HashMap<BlockId, Option<BlockId>>,
        mut id: BlockId,
    ) -> Option<BlockId> {
        let mut path = Vec::new();
        let answer = loop {
            #[cfg(test)]
            self.gap_steps.set(self.gap_steps.get() + 1);
            if let Some(a) = memo.get(&id) {
                break *a;
            }
            if id == self.committed || id == self.genesis_id || self.blocks.contains_key(&id) {
                break None;
            }
            match parents.get(&id) {
                // More steps than orphans: a cycle, which honest parents never make.
                Some(_) if path.len() > parents.len() => break None,
                Some(p) => {
                    path.push(id);
                    id = *p;
                }
                None => break Some(id),
            }
        };
        for x in path {
            memo.insert(x, answer);
        }
        answer
    }

    /// The blocks this member still needs and lacks, lowest first: the first missing block below the commit target,
    /// then the first missing block below each orphan held. At most `REFETCH_GAPS`. Over `parents` and `memo`
    /// ([`Core::gap_below_in`]).
    fn gaps_in(
        &self,
        parents: &HashMap<BlockId, BlockId>,
        memo: &mut HashMap<BlockId, Option<BlockId>>,
    ) -> Vec<BlockId> {
        let mut out: Vec<BlockId> = self.target_gap_in(parents, memo).into_iter().collect();
        // Oldest first (orphans are keyed by view): the gaps nearest the commit, and a first gap that a newer orphan
        // can't displace.
        for o in self.orphans.values() {
            if out.len() >= REFETCH_GAPS {
                break;
            }
            if let Some(g) = self.gap_below_in(parents, memo, o.block.parent)
                && !out.contains(&g)
            {
                out.push(g);
            }
        }
        out.truncate(REFETCH_GAPS);
        out
    }

    /// The lowest of [`Core::gaps_in`] without the rest: what the re-send timer follows on every tick.
    fn first_gap_in(
        &self,
        parents: &HashMap<BlockId, BlockId>,
        memo: &mut HashMap<BlockId, Option<BlockId>>,
    ) -> Option<BlockId> {
        self.target_gap_in(parents, memo)
            .or_else(|| self.orphans.values().find_map(|o| self.gap_below_in(parents, memo, o.block.parent)))
    }

    /// The first block below the commit target (or the target itself) that this member lacks: the walk down held blocks
    /// to the committed one, then on through held orphans ([`Core::gap_below_in`], over `parents` and `memo`).
    fn target_gap_in(
        &self,
        parents: &HashMap<BlockId, BlockId>,
        memo: &mut HashMap<BlockId, Option<BlockId>>,
    ) -> Option<BlockId> {
        let mut x = self.commit_target?;
        for _ in 0..=self.blocks.len() {
            if x == self.committed || x == self.genesis_id {
                return None;
            }
            match self.blocks.get(&x) {
                Some(s) => x = s.proposal.block.parent,
                None => return self.gap_below_in(parents, memo, x),
            }
        }
        None
    }

    /// How many steps the gap walks have taken (`gap_below_in`), for the test of their cost.
    #[cfg(test)]
    pub(crate) fn gap_steps(&self) -> u64 {
        self.gap_steps.get()
    }

    /// [`Core::gaps_in`] on its own, for the test of its cost.
    #[cfg(test)]
    pub(crate) fn gaps(&self) -> Vec<BlockId> {
        self.gaps_in(&self.orphan_parents(), &mut HashMap::new())
    }

    /// How many orphans this member holds.
    #[cfg(test)]
    pub(crate) fn orphan_count(&self) -> usize {
        self.orphans.len()
    }

    /// Ask again for the blocks still missing once a gap has stayed open past its back-off (1 s doubling to 8 s; see
    /// `refetch_step`). An honest run fills a gap within a round trip, so it sends nothing extra (`refetches`).
    fn refetch_due(&mut self, now: HostTime) {
        if self.commit_target.is_none() && self.orphans.is_empty() {
            self.refetch = None;
            self.catch_up = None;
            return;
        }
        // Every tick follows the lowest gap; the rest only when a re-send is due (@coordinator-opus).
        let parents = self.orphan_parents();
        let mut memo = HashMap::new();
        let Some(first) = self.first_gap_in(&parents, &mut memo) else {
            self.refetch = None;
            self.catch_up = None;
            return;
        };
        self.catch_up_due(now);
        let (next, send) = refetch_step(self.refetch, first, now);
        self.refetch = Some(next);
        if send {
            for id in self.gaps_in(&parents, &mut memo) {
                self.requested.insert(id);
                self.out.push((To::All, Msg::Fetch(id)));
                self.refetches += 1;
            }
        }
    }

    // ---- the ranged catch-up (the block-fetch cliff, v0.1.3) ----

    /// Keep a committed body for fetches and ranged answers, the oldest dropped past [`BODY_BYTES`].
    fn keep_body(&mut self, id: BlockId, p: Proposal) {
        let height = p.block.height();
        debug_assert!(
            self.body_order.back().is_none_or(|(_, h, _)| *h + 1 == height),
            "committed bodies kept at consecutive heights (range_from indexes by height)"
        );
        let bytes = crate::codec::proposal_len(&p);
        if self.history_bodies.insert(id, p).is_none() {
            self.body_order.push_back((id, height, bytes));
            self.body_bytes += bytes;
        }
        while self.body_bytes > self.body_cap && self.body_order.len() > 1 {
            if let Some((old, _, b)) = self.body_order.pop_front() {
                self.history_bodies.remove(&old);
                self.body_bytes -= b;
            }
        }
    }

    /// A holder's answer to `FetchAfter { after, height }`, from its committed bodies (@world-chunks' rules).
    fn range_after(&self, after: BlockId, height: u64, room: usize) -> Option<(Msg, usize)> {
        range_from(&self.body_order, &self.history_bodies, (self.committed, self.committed_height), after, height, room)
    }

    /// The committed bodies kept, in commit order, with their encoded sizes: an ended epoch's, kept by the node to serve
    /// members still catching up to its end.
    pub fn committed_bodies(&self) -> Vec<(Proposal, usize)> {
        self.body_order.iter().filter_map(|(id, _, b)| self.history_bodies.get(id).map(|p| (p.clone(), *b))).collect()
    }

    /// The encoded bytes of the committed bodies kept.
    pub fn body_bytes(&self) -> usize {
        self.body_bytes
    }

    /// The other members, in key order: the holders a catch-up asks in turn.
    fn next_holder(&self, after: Option<MemberKey>) -> Option<MemberKey> {
        let others: Vec<MemberKey> = self.cfg.members.iter().copied().filter(|k| *k != self.me).collect();
        let i = after.and_then(|a| others.iter().position(|k| *k == a)).map_or(0, |i| i + 1);
        others.get(i % others.len().max(1)).copied()
    }

    /// While a gap stays open: ask one holder for the committed blocks after the catch-up's block, on
    /// `refetch_step`'s back-off (1 s, doubling to 8 s), the next holder each time it goes unanswered.
    fn catch_up_due(&mut self, now: HostTime) {
        let cu = match self.catch_up.take() {
            Some(cu) => cu,
            None => {
                // The last holder in key order, so that the first ask (which moves on) goes to the first.
                let Some(holder) = self.cfg.members.iter().rev().copied().find(|k| *k != self.me) else { return };
                CatchUp {
                    from: (self.committed, self.committed_height),
                    holder,
                    due: now.plus_nanos(REFETCH_FIRST_NS),
                    backoff: REFETCH_FIRST_NS,
                    not_kept: BTreeSet::new(),
                }
            }
        };
        let mut cu = cu;
        if now >= cu.due {
            // The last ask went unanswered (or was answered with nothing): the next holder.
            if let Some(h) = self.next_holder(Some(cu.holder)) {
                cu.holder = h;
            }
            self.ask_range(&mut cu, now);
        }
        self.catch_up = Some(cu);
    }

    fn ask_range(&mut self, cu: &mut CatchUp, now: HostTime) {
        let (after, height) = cu.from;
        self.out.push((To::One(cu.holder), Msg::FetchAfter { after, height }));
        cu.due = now.plus_nanos(cu.backoff);
        cu.backoff = (cu.backoff * 2).min(REFETCH_MAX_NS);
    }

    /// A ranged answer. Taken in only from the holder asked, for the block asked from, and only whole: the chain must
    /// start on that block and link, and each block but the last must be certified by the next one's `parent_qc`. Each
    /// is then fed in oldest first as a fetched block (as [`Core::adopt`] does), all but the last, which nothing in the
    /// answer certifies; its `parent_qc` certifies the one before it. The next ask starts from the last block fed.
    fn take_range(
        &mut self,
        from: MemberKey,
        after: BlockId,
        chain: Vec<Proposal>,
        now: HostTime,
        verifier: &dyn Verifier,
    ) -> Result<(), CoreFault> {
        let Some(mut cu) = self.catch_up.take() else { return Ok(()) };
        if from != cu.holder || after != cu.from.0 {
            self.catch_up = Some(cu);
            return Ok(());
        }
        let fed = match self.check_range(after, cu.from.1, &chain, verifier) {
            Ok(()) if chain.len() >= 2 => chain.len() - 1,
            Ok(()) => 0,
            Err(f) => {
                // Refused whole: nothing taken in. The next holder, on the back-off.
                self.catch_up = Some(cu);
                return Err(f);
            }
        };
        if fed == 0 {
            // Level with this holder, ahead of it, or off its chain: from the committed block, at the next holder.
            cu.from = (self.committed, self.committed_height);
            self.catch_up = Some(cu);
            return Ok(());
        }
        self.ranges_taken += 1;
        let last = &chain[fed - 1];
        let next_from = (last.block.id(), last.block.height());
        let top_qc = chain[fed].parent_qc.clone();
        self.batching += 1;
        for p in chain.into_iter().take(fed) {
            let id = p.block.id();
            if !self.blocks.contains_key(&id) {
                self.requested.insert(id);
            }
            if let Err(f) = self.on_proposal(p, now, verifier) {
                self.end_batch();
                self.catch_up = Some(cu);
                return Err(f);
            }
        }
        self.end_batch();
        self.note_qc(&top_qc, now);
        if self.commit_target.is_some() {
            self.advance_commit();
        }
        // Progress: ask on at once, from the last block fed, of the same holder.
        if next_from.1 > cu.from.1 {
            cu.not_kept.clear();
            cu.backoff = REFETCH_FIRST_NS;
        }
        cu.from = next_from;
        self.ask_range(&mut cu, now);
        self.catch_up = Some(cu);
        Ok(())
    }

    /// A ranged answer's chain starts on `after` (at `height`), links at consecutive heights, and each block but the last is certified by the next one's
    /// `parent_qc` and signed by its proposer, a member, on this line.
    fn check_range(
        &self,
        after: BlockId,
        height: u64,
        chain: &[Proposal],
        verifier: &dyn Verifier,
    ) -> Result<(), CoreFault> {
        let (mut parent, mut h) = (after, height);
        for (i, p) in chain.iter().enumerate() {
            let b = &p.block;
            if b.parent != parent
                || b.height() != h + 1
                || p.parent_qc.block != b.parent
                || b.view <= p.parent_qc.view
                || b.cut.at.line != self.cfg.line
            {
                return Err(CoreFault::BadBlock);
            }
            h = b.height();
            let id = b.id();
            if i + 1 < chain.len() {
                if !self.is_member(&b.proposer) {
                    return Err(CoreFault::NotMember);
                }
                if !verifier.verify(&b.proposer, &propose_bytes(self.domain(), id), &p.sig) {
                    return Err(CoreFault::BadSignature);
                }
                self.check_qc(&chain[i + 1].parent_qc, verifier)?;
                if let Some(tc) = &p.tc {
                    if tc.view.checked_add(1) != Some(b.view) {
                        return Err(CoreFault::BadBlock);
                    }
                    self.check_tc(tc, verifier)?;
                }
            }
            parent = id;
        }
        Ok(())
    }

    /// A holder keeps nothing as old as the block asked from. Once every other member has said so, this member can't
    /// catch up in this session (reported once). Empty answers never count.
    fn not_kept(&mut self, from: MemberKey, after: BlockId) {
        let Some(mut cu) = self.catch_up.take() else { return };
        if from == cu.holder && after == cu.from.0 {
            // Only an ask from the committed block counts: a block taken in but not committed may simply be off this
            // holder's chain (@fable-reviewer's Low).
            if cu.from.0 == self.committed {
                cu.not_kept.insert(from);
                let others = self.cfg.members.iter().filter(|k| **k != self.me).count();
                if !self.catch_up_told && cu.not_kept.len() >= others {
                    self.catch_up_told = true;
                    self.events.push(CoreEvent::CannotCatchUp);
                }
            } else {
                cu.from = (self.committed, self.committed_height);
            }
        }
        self.catch_up = Some(cu);
    }

    pub fn block(&self, id: &BlockId) -> Option<&Block> {
        if *id == self.genesis_id {
            return Some(&self.genesis);
        }
        self.blocks.get(id).map(|s| &s.proposal.block)
    }

    /// Messages to send, and events, since the last call.
    pub fn take_out(&mut self) -> Vec<(To, Msg)> {
        std::mem::take(&mut self.out)
    }

    pub fn take_events(&mut self) -> Vec<CoreEvent> {
        std::mem::take(&mut self.events)
    }

    fn is_member(&self, k: &MemberKey) -> bool {
        self.cfg.members.binary_search(k).is_ok()
    }

    /// Whether this member votes in this epoch (agreement.md 8, "Non-voters"): the core's members are the epoch's
    /// voters. A non-voter's core follows the certificates but never votes, times out, proposes or reports.
    pub fn voting(&self) -> bool {
        self.is_member(&self.me)
    }

    /// The epoch's non-voting members, whose messages are taken but whose signatures never count.
    pub fn set_followers(&mut self, mut followers: Vec<MemberKey>) {
        followers.sort();
        followers.dedup();
        self.followers = followers;
    }

    // ---- leaders ----

    fn rot(&self, v: u64) -> usize {
        let n = self.cfg.members.len() as u64;
        ((v.wrapping_sub(1)).wrapping_add(self.offset) % n) as usize
    }

    /// The reputation window's size at this epoch's n (the `Rep` doc). At n = 3 it is two, not n - q = 1 (v0.1.3,
    /// coordinator after @fable-reviewer): with one, a dark member and an honest one whose views time out (its backlog
    /// cap stops its cut) take turns in the window, so no two views in a row are certified and the two-chain rule
    /// never commits. With two, the third member leads every view while both are in it. Still fewer than n, so
    /// `rep_leader` always finds a leader.
    fn bad_window(&self) -> usize {
        let n = self.cfg.members.len();
        let w = if n == 3 { 2 } else { n - quorum(n) };
        w.clamp(1, MAX_BAD)
    }

    /// The rotation's leader of view `v`, or the next member after it in rotation order that isn't in the window.
    fn rep_leader(&self, v: u64, r: &Rep) -> usize {
        let n = self.cfg.members.len();
        let mut l = self.rot(v);
        // The window holds fewer than n members (n - quorum(n) < n, and 1 < n whenever a view can time out), so
        // this ends; the bound guards a corrupt window.
        for _ in 0..n {
            if !r.bad().contains(&(l as u16)) {
                break;
            }
            l = (l + 1) % n;
        }
        l
    }

    /// The chain's reputation once a block of view `bv` is final on top of `r`: the views between it and the previous
    /// final block timed out, and each one's leader went into the window in turn ([`Core::fold_gap`]), as
    /// [`Core::leader_on`] derived them while the gap lasted, so the window doesn't move again when the gap commits.
    fn rep_step(&self, r: Rep, bv: u64) -> Rep {
        let prev = r.prev_view;
        Rep { prev_view: bv, ..self.fold_gap(r, prev, bv) }
    }

    /// `r` with the leaders of the views strictly between `after` and `until` put into the window in turn, oldest view
    /// first (v0.1.3, ruling (A), stated by the chain): none of them has a block in this chain, so each timed out
    /// (a proposal whose parent isn't from the view before carries that view's timeout certificate). Each view's leader
    /// is derived from the window as it stood before it, so it is never already there; the oldest past the window
    /// drops out. Only the last [`MAX_FOLD`] views of a longer gap are folded (deterministic either way).
    fn fold_gap(&self, mut r: Rep, after: u64, until: u64) -> Rep {
        let from = after.saturating_add(1).max(until.saturating_sub(MAX_FOLD));
        for w in from..until {
            let l = self.rep_leader(w, &r) as u16;
            let keep = (r.bad_len as usize).min(self.bad_window() - 1);
            r.bad.copy_within(0..keep, 1);
            r.bad[0] = l;
            r.bad[keep + 1..].fill(0);
            r.bad_len = (keep + 1) as u8;
        }
        r
    }

    /// A block's header: the genesis, a stored block, or a committed block whose body was pruned.
    fn hdr(&self, id: &BlockId) -> Option<Hdr> {
        if *id == self.genesis_id {
            return Some(Hdr { view: 0, rep: Rep::default() });
        }
        if let Some(s) = self.blocks.get(id) {
            let b = &s.proposal.block;
            return Some(Hdr { view: b.view, rep: s.rep });
        }
        self.history.get(id).copied()
    }

    /// The leader of view `v` for a proposal on `parent`: the parent's own window (every timed-out view along its
    /// certified chain, committed or not; v0.1.3, @fable-reviewer's F1 on cc5cf178) with the views since it folded in,
    /// which have no block in this chain and so timed out: each one's leader is in the window for the next (ruling
    /// (A)). Before v0.1.3 it was the window of the chain committed within the parent's; that left out the gaps in its
    /// uncommitted part, and a dark member plus one capped from the start still stalled n = 3. A function of
    /// (v, parent) alone, so every member derives the same leader.
    pub fn leader_on(&self, v: u64, parent: &BlockId) -> Option<MemberKey> {
        let h = self.hdr(parent)?;
        if self.mutated(Mutation::NoProgressCapOldLeaders) {
            return self.old_leader_on(v, parent);
        }
        let r = self.fold_gap(h.rep, h.view, v);
        Some(self.cfg.members[self.rep_leader(v, &r)])
    }

    /// The leader rule before v0.1.3, for [`Mutation::NoProgressCapOldLeaders`] only: the window of the chain
    /// committed within the parent's (its highest ancestor whose child came in the very next view), with only each
    /// gap's last view entered, the views since the parent left out, and a window of one at n = 3.
    #[cfg(feature = "mutants")]
    fn old_leader_on(&self, v: u64, parent: &BlockId) -> Option<MemberKey> {
        let mut child = self.hdr(parent)?;
        let mut id = *parent;
        let r = loop {
            if child.view == 0 {
                break Rep::default();
            }
            let pid = self
                .blocks
                .get(&id)
                .map(|s| s.proposal.block.parent)
                .or_else(|| self.history_bodies.get(&id).map(|p| p.block.parent))?;
            let x = self.hdr(&pid)?;
            if x.view + 1 == child.view {
                break x.rep;
            }
            (child, id) = (x, pid);
        };
        // The stored reps fold every gap view; the old rule entered only each gap's last, derived from the window as
        // it stood before the gap. With a window of one (n = 2, and n = 3 below) the two are the same for a gap of one
        // view and close to it for longer gaps (@fable-reviewer): enough for a control that reproduces the stand-still.
        let n = self.cfg.members.len();
        let one = Rep { bad_len: r.bad_len.min(1), ..r };
        let r = if n == 3 { one } else { r };
        Some(self.cfg.members[self.rep_leader(v, &r)])
    }

    #[cfg(not(feature = "mutants"))]
    fn old_leader_on(&self, _v: u64, _parent: &BlockId) -> Option<MemberKey> {
        None
    }

    /// The leader of view `v` for a proposal on this member's highest certificate.
    pub fn leader(&self, v: u64) -> Option<MemberKey> {
        self.leader_on(v, &self.high_qc.block)
    }

    // ---- timing ----

    fn timeout_ns(&self) -> i64 {
        let t = self.cfg.timing;
        let mut d = (self.view_time_ns.saturating_mul(3))
            .max(self.proposal_wait_ns.unwrap_or(0).saturating_mul(2))
            .max(t.min_timeout_ns);
        for _ in 0..self.consecutive_timeouts.min(32) {
            d = d.saturating_add(d / 2);
            if d >= t.max_timeout_ns {
                break;
            }
        }
        t.cadence_ns.saturating_add(d.min(t.max_timeout_ns))
    }

    /// The current view's timeout, ns (beyond the cadence included).
    pub fn timeout(&self) -> i64 {
        self.timeout_ns()
    }

    /// The proposal-wait estimate, ns (0 before the first sample).
    pub fn proposal_wait(&self) -> i64 {
        self.proposal_wait_ns.unwrap_or(0)
    }

    /// When this view times out.
    pub fn deadline(&self) -> HostTime {
        self.view_entered.plus_nanos(self.timeout_ns())
    }

    fn enter(&mut self, v: u64, now: HostTime) {
        if v > self.view {
            self.view = v;
            self.view_entered = now;
        }
    }

    // ---- certificates ----

    fn check_qc(&self, qc: &Qc, verifier: &dyn Verifier) -> Result<(), CoreFault> {
        if qc.block == self.genesis_id && qc.view == 0 && qc.votes.is_empty() && qc.root == Hash::ZERO {
            return Ok(());
        }
        if qc.view == 0 || qc.votes.len() < self.q {
            return Err(CoreFault::BadCertificate);
        }
        let msg = vote_bytes(self.domain(), qc.view, qc.block, qc.root);
        for (i, (k, s)) in qc.votes.iter().enumerate() {
            if i > 0 && qc.votes[i - 1].0 >= *k {
                return Err(CoreFault::BadCertificate);
            }
            if !self.is_member(k) || !verifier.verify(k, &msg, s) {
                return Err(CoreFault::BadCertificate);
            }
        }
        Ok(())
    }

    fn check_tc(&self, tc: &Tc, verifier: &dyn Verifier) -> Result<(), CoreFault> {
        if tc.timeouts.len() < self.q {
            return Err(CoreFault::BadCertificate);
        }
        for (i, (k, hv, s)) in tc.timeouts.iter().enumerate() {
            if i > 0 && tc.timeouts[i - 1].0 >= *k {
                return Err(CoreFault::BadCertificate);
            }
            if *hv >= tc.view
                || !self.is_member(k)
                || !verifier.verify(k, &timeout_bytes(self.domain(), tc.view, *hv), s)
            {
                return Err(CoreFault::BadCertificate);
            }
        }
        Ok(())
    }

    /// A verified certificate: the highest one, the view, and the two-chain commit.
    fn note_qc(&mut self, qc: &Qc, now: HostTime) {
        if qc.view > self.high_qc.view {
            self.high_qc = qc.clone();
        }
        self.certs.entry(qc.block).or_insert_with(|| qc.clone());
        if qc.view >= self.view {
            if qc.view == self.view {
                // A view that succeeded: measure it. The backoff resets only at a commit (`consecutive_timeouts`).
                let took = now.0.saturating_sub(self.view_entered.0).saturating_sub(self.cfg.timing.cadence_ns).max(0);
                self.view_time_ns = (self.view_time_ns.saturating_mul(7).saturating_add(took)) / 8;
                // A view this member led and saw certified waited for no one's proposal: the wait estimate decays, so
                // a member that leads every view (the reputation rule at n = 2) doesn't keep a slow link's estimate
                // after the link recovered. Its own view time still covers its certificate's round trip.
                if self.proposed_view == qc.view {
                    self.proposal_wait_ns = self.proposal_wait_ns.map(|w| w.saturating_mul(7) / 8);
                }
            }
            self.enter(qc.view + 1, now);
        }
        self.try_commit_from(qc.block);
    }

    fn note_tc(&mut self, tc: Tc, now: HostTime) {
        let v = tc.view;
        self.tcs.entry(v).or_insert(tc);
        if v >= self.view {
            // A view abandoned at once (a root split, an abstention, or no certificate possible) is no sign of slow
            // links: it doesn't grow the timeout.
            // A spared view counts only if this member didn't propose in it after all (@design-reviewer's L1).
            let spared = self.spared_views.contains(&v) && self.proposed_view != v;
            if !self.quick_views.contains(&v) && !spared {
                self.consecutive_timeouts = self.consecutive_timeouts.saturating_add(1);
            }
            self.enter(v + 1, now);
        }
    }

    /// If block `x` is certified and its parent was proposed in the view just before, the parent is final.
    fn try_commit_from(&mut self, x: BlockId) {
        let Some(xb) = self.block(&x).cloned() else { return };
        if !self.certs.contains_key(&x) {
            return;
        }
        let Some(pb) = self.block(&xb.parent).cloned() else {
            self.request(xb.parent);
            return;
        };
        if pb.height() == 0 || pb.view.checked_add(1) != Some(xb.view) {
            return;
        }
        if pb.height() <= self.committed_height {
            return;
        }
        if self.commit_target.is_none_or(|t| self.block(&t).is_none_or(|tb| tb.height() < pb.height())) {
            self.commit_target = Some(xb.parent);
        }
        self.advance_commit();
    }

    /// Commit the target and its uncommitted ancestors, oldest first, once all of them are held.
    fn advance_commit(&mut self) {
        let Some(target) = self.commit_target else { return };
        let mut chain = Vec::new();
        let mut x = target;
        loop {
            if x == self.committed {
                break;
            }
            let Some(b) = self.block(&x) else {
                self.request(x);
                return;
            };
            if b.height() <= self.committed_height {
                // Reached the committed height on another branch.
                self.events.push(CoreEvent::Conflict { block: target });
                self.commit_target = None;
                return;
            }
            chain.push(x);
            x = b.parent;
        }
        self.commit_target = None;
        let mut decayed = false;
        for id in chain.into_iter().rev() {
            let block = self.block(&id).cloned().expect("walked above");
            let Some(qc) = self.certs.get(&id).cloned() else {
                // Every block but the target is certified by its child's parent_qc; the target by its own child.
                self.request(id);
                return;
            };
            self.committed = id;
            self.committed_height = block.height();
            self.committed_view = block.view;
            if !decayed {
                decayed = true;
                self.consecutive_timeouts /= 2;
            }
            if let Some(h) = self.hdr(&id) {
                self.history.insert(id, h);
                self.history_order.push_back(id);
                while self.history_order.len() > HEADER_HISTORY {
                    if let Some(old) = self.history_order.pop_front() {
                        self.history.remove(&old);
                    }
                }
            }
            if let Some(s) = self.blocks.get(&id) {
                self.keep_body(id, s.proposal.clone());
            }
            self.events.push(CoreEvent::Final { block, qc });
        }
        self.prune();
    }

    fn request(&mut self, id: BlockId) {
        if self.requested.insert(id) {
            self.out.push((To::All, Msg::Fetch(id)));
        }
    }

    fn prune(&mut self) {
        let h = self.committed_height;
        let keep = self.committed;
        self.blocks.retain(|id, s| *id == keep || s.proposal.block.height() > h);
        let cv = self.committed_view;
        self.certs.retain(|id, qc| qc.view >= cv || *id == keep);
        self.votes_by_voter.retain(|(v, _), _| *v >= cv);
        self.votes.retain(|_, s| s.view >= cv);
        let votes = &self.votes;
        self.split_reported.retain(|id| votes.contains_key(id));
        let v = self.view;
        self.timeouts.retain(|tv, _| *tv + 1 >= v && *tv >= cv);
        self.tcs.retain(|tv, _| *tv + 1 >= v);
        self.proposed_in.retain(|(pv, _), _| *pv >= cv);
        self.quick_views.retain(|sv| *sv + 1 >= v);
        self.spared_views.retain(|sv| *sv + 1 >= v);
        self.orphans.retain(|(pv, _), _| *pv >= cv);
        self.pending_votes.retain(|_, pv| pv.view >= cv);
        self.verdicts.retain(|c, _| c.height >= h);
        if self.batching > 0 {
            self.trim_due = true;
        } else {
            self.trim_fetches();
        }
    }

    /// Fetches only while still needed: a gap below the commit target or an orphan, or an orphan itself (a block
    /// fetched whose parent is still missing). The rest (blocks committed meanwhile, ids nobody serves) would only grow
    /// the set. It walks every orphan down to its gap, so a batch runs it once at its end, not once per commit: a run
    /// of orphans adopted at once, each committing, made it quadratic in the run (2,451 orphans, 6.6 s in pe-app after
    /// a 5-minute absence). Within a batch the set may still hold ids a trim would have dropped. Two things read it
    /// then. `on_proposal`'s `wanted`, for the block being fed: a range marks each block just before feeding it, and an
    /// adopted orphan's mark is kept anyway as the gap below the next orphan, but the last block of an adopted run keeps
    /// its mark to the batch's end, so a fetched block is kept where a trim between could have left it unmarked and
    /// dropped it (a view other than the current one). And `request`, which sends a fetch only for an id not in the
    /// set: one dropped and asked for again within a batch waits for the next re-send.
    fn trim_fetches(&mut self) {
        let mut needed: BTreeSet<BlockId> = self.orphans.values().map(|o| o.block.id()).collect();
        let parents = self.orphan_parents();
        let mut memo = HashMap::new();
        needed.extend(self.orphans.values().filter_map(|o| self.gap_below_in(&parents, &mut memo, o.block.parent)));
        needed.extend(self.target_gap_in(&parents, &mut memo));
        self.requested.retain(|id| needed.contains(id));
    }

    /// The end of a batch of blocks (see `batching`): the fetch set's trim, if a commit put it off.
    fn end_batch(&mut self) {
        self.batching -= 1;
        if self.batching == 0 && std::mem::take(&mut self.trim_due) {
            self.trim_fetches();
        }
    }

    // ---- receiving ----

    pub fn receive(
        &mut self,
        from: MemberKey,
        msg: Msg,
        now: HostTime,
        verifier: &dyn Verifier,
    ) -> Result<(), CoreFault> {
        if !self.is_member(&from) && self.followers.binary_search(&from).is_err() {
            return Err(CoreFault::NotMember);
        }
        match msg {
            Msg::Propose(p) => self.on_proposal(p, now, verifier),
            Msg::Vote(v) => {
                if v.voter != from {
                    return Err(CoreFault::BadSignature);
                }
                self.receive_vote(v, now, verifier)
            }
            Msg::Timeout(t) => {
                if t.voter != from {
                    return Err(CoreFault::BadSignature);
                }
                self.on_timeout(t, now, verifier)
            }
            Msg::Fetch(id) => {
                let p = self.blocks.get(&id).map(|s| &s.proposal).or_else(|| self.history_bodies.get(&id));
                if let Some(p) = p {
                    self.out.push((To::One(from), Msg::Propose(p.clone())));
                }
                Ok(())
            }
            Msg::FetchAfter { after, height } => {
                if let Some((answer, bytes)) = self.range_after(after, height, self.range_served.room(from, now.0))
                    && self.range_served.allow(from, bytes, now.0)
                {
                    self.out.push((To::One(from), answer));
                }
                Ok(())
            }
            Msg::Blocks { after, chain } => self.take_range(from, after, chain, now, verifier),
            Msg::NotKept { after } => {
                self.not_kept(from, after);
                Ok(())
            }
            Msg::Report(r) => {
                if !self.is_member(&r.voter) {
                    return Err(CoreFault::NotMember);
                }
                if !verifier.verify(&r.voter, &report_bytes(r.cut, r.verdict), &r.sig) {
                    return Err(CoreFault::BadSignature);
                }
                self.on_report(r)
            }
        }
    }

    // ---- self-test verdicts (S3 v1.3) ----

    /// Record a signed verdict. The first one from a member for a split is final; a second, different one is
    /// equivocation and shows `Failed`. A newly recorded report is relayed once, and every split of that cut is
    /// reported again with the verdicts now shown.
    fn on_report(&mut self, r: Report) -> Result<(), CoreFault> {
        if r.verdict.split() != Some(r.cut) || r.cut.line != self.cfg.line {
            return Err(CoreFault::BadReport);
        }
        if r.cut.height < self.committed_height || r.cut.height > self.committed_height + REPORT_WINDOW {
            // An honest relay can arrive after this member committed past the split, or before it caught up: drop it
            // silently, no fault.
            return Ok(());
        }
        let per_member = self.verdicts.values().filter(|m| m.contains_key(&r.voter)).count();
        let known = self.verdicts.get(&r.cut).and_then(|m| m.get(&r.voter)).cloned();
        match known {
            None => {
                if per_member >= REPORTS_PER_MEMBER {
                    return Err(CoreFault::BadReport);
                }
                self.verdicts
                    .entry(r.cut)
                    .or_default()
                    .insert(r.voter, Verdict { shown: r.verdict, equivocated: false });
            }
            Some(v) if v.equivocated || v.shown == r.verdict => return Ok(()),
            Some(_) => {
                let shown = SelfTest::Failed { split: r.cut };
                self.verdicts.entry(r.cut).or_default().insert(r.voter, Verdict { shown, equivocated: true });
                self.events.push(CoreEvent::VerdictEquivocation { member: r.voter, cut: r.cut });
            }
        }
        self.out.push((To::All, Msg::Report(r.clone())));
        self.reemit_splits(r.cut);
        Ok(())
    }

    /// Send this member's verdict as a signed report, unless it already sent one for that split: its first verdict
    /// is final, and a different second one from its driver is refused. False when nothing was sent.
    pub fn report(&mut self, verdict: SelfTest, signer: &dyn Signer) -> bool {
        let Some(cut) = verdict.split() else { return false };
        if !self.voting() {
            return false;
        }
        if self.verdicts.get(&cut).is_some_and(|m| m.contains_key(&self.me)) {
            return false;
        }
        let r = Report { cut, verdict, voter: self.me, sig: signer.sign(&report_bytes(cut, verdict)) };
        self.on_report(r).is_ok()
    }

    /// The verdict shown for `member` in a split of `cut`: its signed one, else `NotRun`.
    fn shown(&self, cut: &CutRef, member: &MemberKey) -> SelfTest {
        self.verdicts.get(cut).and_then(|m| m.get(member)).map_or(SelfTest::NotRun, |v| v.shown)
    }

    fn split_roots(&self, block: &BlockId, cut: &CutRef) -> Vec<(Hash, Vec<(MemberKey, SelfTest)>)> {
        let Some(set) = self.votes.get(block) else { return Vec::new() };
        set.by_root.iter().map(|(r, l)| (*r, l.iter().map(|x| (x.0, self.shown(cut, &x.0))).collect())).collect()
    }

    /// Report every split block of `cut` again, with the verdicts now shown (a newer RootSplit supersedes).
    fn reemit_splits(&mut self, cut: CutRef) {
        let blocks: Vec<BlockId> =
            self.split_reported.iter().copied().filter(|b| self.cut_ref(b) == Some(cut)).collect();
        for b in blocks {
            let roots = self.split_roots(&b, &cut);
            if !roots.is_empty() {
                self.events.push(CoreEvent::RootSplit { block: b, roots });
            }
        }
    }

    /// Whether this member's latest vote was for a block of `cut`, not yet final: a revote after a repair, whose
    /// view may already have ended (a split ends it at once, a certificate moves it on).
    pub fn last_vote_on(&self, cut: &CutRef) -> bool {
        if cut.height <= self.committed_height {
            return false;
        }
        self.votes_by_voter
            .iter()
            .rev()
            .find(|((_, voter), _)| *voter == self.me)
            .is_some_and(|(_, (b, _))| self.cut_ref(b) == Some(*cut))
    }

    /// Receive a vote whose signature the caller has not checked: verify it first.
    pub fn receive_vote(&mut self, v: Vote, now: HostTime, verifier: &dyn Verifier) -> Result<(), CoreFault> {
        if !self.is_member(&v.voter) {
            return Err(CoreFault::NotMember);
        }
        if !verifier.verify(&v.voter, &vote_bytes(self.domain(), v.view, v.block, v.root), &v.sig) {
            return Err(CoreFault::BadSignature);
        }
        self.on_vote(v, now)
    }

    fn on_proposal(&mut self, p: Proposal, now: HostTime, verifier: &dyn Verifier) -> Result<(), CoreFault> {
        let b = &p.block;
        let id = b.id();
        if !self.is_member(&b.proposer) {
            return Err(CoreFault::NotMember);
        }
        if !verifier.verify(&b.proposer, &propose_bytes(self.domain(), id), &p.sig) {
            return Err(CoreFault::BadSignature);
        }
        if b.cut.at.line != self.cfg.line || p.parent_qc.block != b.parent || b.view <= p.parent_qc.view {
            return Err(CoreFault::BadBlock);
        }
        self.check_qc(&p.parent_qc, verifier)?;
        if let Some(tc) = &p.tc {
            if tc.view.checked_add(1) != Some(b.view) {
                return Err(CoreFault::BadBlock);
            }
            self.check_tc(tc, verifier)?;
        }
        if self.blocks.contains_key(&id) {
            return Ok(());
        }
        let wanted = self.requested.remove(&id);
        // One block per proposer per view (a fetched one excepted: it is certified).
        if self.proposed_in.get(&(b.view, b.proposer)).is_some_and(|prev| *prev != id) && !wanted {
            self.events.push(CoreEvent::Equivocation { member: b.proposer, view: b.view });
            return Err(CoreFault::Equivocation);
        }
        // The certificates it carries count whatever becomes of the block.
        let pqc = p.parent_qc.clone();
        let tc = p.tc.clone();
        self.note_qc(&pqc, now);
        if let Some(tc) = tc {
            self.note_tc(tc, now);
        }
        // A block at or below the committed height is history: neither kept nor a reason to fetch its parent, or one
        // old proposal delivered again would walk fetches down the whole kept history (@fable-reviewer's M1).
        if b.height() <= self.committed_height {
            return Ok(());
        }
        let Some(parent) = self.block(&b.parent).cloned() else {
            if wanted {
                // A block this member fetched, whose parent it lacks too: keep it, still marked as fetched, so the
                // chain fills in one round trip per missing block rather than one walk down the gap per block.
                self.requested.insert(id);
                self.orphans.insert((b.view, b.proposer), p.clone());
            } else if b.view >= self.view && b.view <= self.view + VIEW_WINDOW {
                self.orphans.insert((b.view, b.proposer), p.clone());
            }
            self.request(b.parent);
            return Ok(());
        };
        if b.cut.at.height != parent.height() + 1 || b.view <= parent.view {
            return Err(CoreFault::BadBlock);
        }
        if !wanted && b.view != self.view {
            // Neither this view's proposal nor a block this member asked for.
            return Ok(());
        }
        self.proposed_in.insert((b.view, b.proposer), id);
        // The proposal wait: once per view, from the view's rightful leader (another member), clamped at the timeout.
        // A proposal that comes after this member timed out in the view still counts, at the clamp.
        if b.view == self.view
            && self.wait_sampled < b.view
            && b.proposer != self.me
            && self.leader_on(b.view, &b.parent) == Some(b.proposer)
        {
            self.wait_sampled = b.view;
            let wait = now.0.saturating_sub(self.view_entered.0).clamp(0, self.timeout_ns());
            self.proposal_wait_ns =
                Some(self.proposal_wait_ns.map_or(wait, |w| (w.saturating_mul(7).saturating_add(wait)) / 8));
        }
        // The parent is held (above), so its header is: the default is the genesis's own window.
        let parent_rep = self.hdr(&b.parent).map(|h| h.rep).unwrap_or_default();
        let rep = self.rep_step(parent_rep, b.view);
        self.blocks.insert(id, Stored { proposal: p.clone(), seen: now, rep });
        self.events.push(CoreEvent::Proposed { block: id, proposer: b.proposer });
        // Its parent is certified by the proposal itself.
        self.certs.entry(b.parent).or_insert(pqc);
        // Orphans waiting for this block, and commits that waited for it. Taken in from a work list, not by recursion:
        // a gap filled under a long chain of orphans would otherwise recurse once per block (@fable-reviewer).
        let waiting: Vec<(u64, MemberKey)> =
            self.orphans.iter().filter(|(_, o)| o.block.parent == id).map(|(k, _)| *k).collect();
        for k in waiting {
            if let Some(o) = self.orphans.remove(&k) {
                self.orphans_adopted += 1;
                self.adopting.push(o);
            }
        }
        if !self.adopting_now {
            self.adopting_now = true;
            self.batching += 1;
            while let Some(o) = self.adopting.pop() {
                let _ = self.on_proposal(o, now, verifier);
            }
            self.end_batch();
            self.adopting_now = false;
        }
        // Votes that came before the block.
        let early: Vec<MemberKey> =
            self.pending_votes.iter().filter(|(_, pv)| pv.block == id).map(|(k, _)| *k).collect();
        for k in early {
            if let Some(pv) = self.pending_votes.remove(&k) {
                let _ = self.on_vote(pv, now);
            }
        }
        self.try_commit_from(id);
        if self.commit_target.is_some() {
            self.advance_commit();
        }
        Ok(())
    }

    fn on_vote(&mut self, v: Vote, now: HostTime) -> Result<(), CoreFault> {
        if v.view < self.committed_view || v.view > self.view + VIEW_WINDOW {
            return Ok(());
        }
        match self.votes_by_voter.get(&(v.view, v.voter)) {
            Some(&(b, r)) if b == v.block && r == v.root => return Ok(()),
            Some(_) => {
                self.events.push(CoreEvent::Equivocation { member: v.voter, view: v.view });
                return Err(CoreFault::Equivocation);
            }
            None => {}
        }
        // Equivocation against a counted vote is checked first: both are signed. A vote counts only for a held block,
        // in that block's own view (@design-reviewer's High: a vote signed for another view would otherwise give a
        // certificate whose view is not its block's).
        match self.block(&v.block) {
            None => {
                match self.pending_votes.get(&v.voter) {
                    Some(p) if p.view == v.view && (p.block, p.root) != (v.block, v.root) => {
                        self.events.push(CoreEvent::Equivocation { member: v.voter, view: v.view });
                        return Err(CoreFault::Equivocation);
                    }
                    Some(p) if p.view >= v.view => {}
                    _ => {
                        self.pending_votes.insert(v.voter, v);
                    }
                }
                return Ok(());
            }
            Some(b) if b.view != v.view || v.view == 0 => return Err(CoreFault::BadVote),
            Some(_) => {}
        }
        self.votes_by_voter.insert((v.view, v.voter), (v.block, v.root));
        let set = self.votes.entry(v.block).or_default();
        set.view = v.view;
        let list = set.by_root.entry(v.root).or_default();
        list.push((v.voter, v.sig, v.self_test));
        if list.len() == self.q {
            let mut votes: Vec<(MemberKey, Signature)> = list.iter().map(|x| (x.0, x.1)).collect();
            votes.sort_by_key(|x| x.0);
            let qc = Qc { block: v.block, view: v.view, root: v.root, votes };
            self.note_qc(&qc, now);
            if self.commit_target.is_some() {
                self.advance_commit();
            }
        }
        // RootSplit: no root can reach q any more.
        let by_root = &self.votes[&v.block].by_root;
        let total: usize = by_root.values().map(|l| l.len()).sum();
        let best = by_root.values().map(|l| l.len()).max().unwrap_or(0);
        let n = self.cfg.members.len();
        if best < self.q && best + (n - total.min(n)) < self.q && self.split_reported.insert(v.block) {
            // Verdicts shown are the signed ones for this split (S3 v1.3); a vote's own verdict is only a hint.
            let roots = match self.cut_ref(&v.block) {
                Some(cut) => self.split_roots(&v.block, &cut),
                None => {
                    by_root.iter().map(|(r, l)| (*r, l.iter().map(|x| (x.0, SelfTest::NotRun)).collect())).collect()
                }
            };
            self.events.push(CoreEvent::RootSplit { block: v.block, roots });
            // Abandon the view at once (L4', coordinator): each repair step then costs about a link
            // delay, not a timeout. A timeout is always safe.
            self.quick_views.insert(v.view);
        }
        Ok(())
    }

    fn on_timeout(&mut self, t: Timeout, now: HostTime, verifier: &dyn Verifier) -> Result<(), CoreFault> {
        // Only a voter's counts: a non-voter's own timeout passes the sender check, not this one.
        if !self.is_member(&t.voter) {
            return Err(CoreFault::NotMember);
        }
        if !verifier.verify(&t.voter, &timeout_bytes(self.domain(), t.view, t.high_qc.view), &t.sig) {
            return Err(CoreFault::BadSignature);
        }
        if t.high_qc.view >= t.view {
            return Err(CoreFault::BadCertificate);
        }
        self.check_qc(&t.high_qc, verifier)?;
        self.note_qc(&t.high_qc, now);
        if t.view < self.view || t.view > self.view + VIEW_WINDOW || self.tcs.contains_key(&t.view) {
            return Ok(());
        }
        let set = self.timeouts.entry(t.view).or_default();
        if let Some(&(hv, _)) = set.get(&t.voter) {
            if hv != t.high_qc.view {
                self.events.push(CoreEvent::Equivocation { member: t.voter, view: t.view });
                return Err(CoreFault::Equivocation);
            }
            return Ok(());
        }
        set.insert(t.voter, (t.high_qc.view, t.sig));
        let count = set.len();
        if count >= self.q {
            let timeouts = set.iter().map(|(k, (hv, s))| (*k, *hv, *s)).collect();
            self.note_tc(Tc { view: t.view, timeouts }, now);
        } else if t.view == self.view && count > self.cfg.members.len() - self.q {
            // No certificate is possible in this view any more (a member never votes after timing out): time out at
            // once. A timeout is always safe. At n = 2 that is the other member's single timeout, an abstention.
            self.quick_views.insert(t.view);
        } else if t.view > self.view && count > self.faults_tolerated() {
            // Catch up (a member that missed a certificate while cut off): t + 1 members timed out in a later view,
            // so an honest member is there. Join it and time out at once; that only gives up voting in it.
            self.enter(t.view, now);
            self.join_view = t.view;
        }
        Ok(())
    }

    /// t: how many Byzantine members the quorum tolerates.
    fn faults_tolerated(&self) -> usize {
        (self.cfg.members.len() - 1) / 3
    }

    // ---- acting ----

    /// Advance on time: time out the view when its deadline passes.
    pub fn tick(&mut self, now: HostTime, signer: &dyn Signer) {
        self.refetch_due(now);
        if !self.voting() {
            return;
        }
        let due = now >= self.deadline() || self.quick_views.contains(&self.view) || self.join_view == self.view;
        if self.timed_out < self.view && due && !self.mutated(Mutation::NoTimeouts) {
            self.timed_out = self.view;
            let t = Timeout {
                view: self.view,
                high_qc: self.high_qc.clone(),
                voter: self.me,
                heads: self.timeout_heads.clone(),
                lateness: self.lateness.clone(),
                sig: signer.sign(&timeout_bytes(self.domain(), self.view, self.high_qc.view)),
            };
            self.out.push((To::All, Msg::Timeout(t.clone())));
            self.recent_timeouts.insert(t.view, t.clone());
            self.last_resend = now;
            let _ = self.on_timeout_local(t, now);
        } else if now >= self.last_resend.plus_nanos(self.timeout_ns()) {
            // No certificate for a timeout period: send this member's recent timeouts again (each the same message, so
            // never equivocation).
            let v = self.view;
            self.recent_timeouts.retain(|tv, _| *tv + 1 >= v);
            let again: Vec<Timeout> = self.recent_timeouts.values().cloned().collect();
            for t in again {
                self.out.push((To::All, Msg::Timeout(t)));
            }
            self.last_resend = now;
        }
    }

    fn on_timeout_local(&mut self, t: Timeout, now: HostTime) -> Result<(), CoreFault> {
        let set = self.timeouts.entry(t.view).or_default();
        set.insert(t.voter, (t.high_qc.view, t.sig));
        if set.len() >= self.q && !self.tcs.contains_key(&t.view) {
            let timeouts = set.iter().map(|(k, (hv, s))| (*k, *hv, *s)).collect();
            self.note_tc(Tc { view: t.view, timeouts }, now);
        }
        Ok(())
    }

    /// The chain heads this member's timeouts carry from now on.
    pub fn set_timeout_heads(&mut self, heads: Vec<pe_seams::ChainHead>) {
        self.timeout_heads = heads;
    }

    /// The lateness reports this member's votes and timeouts carry from now on.
    pub fn set_lateness(&mut self, lateness: Vec<Lateness>) {
        self.lateness = lateness;
    }

    /// Abstain in the current view (the outage rule, agreement.md 3): time it out at the next tick, without growing
    /// the timeout. A timeout is always safe.
    pub fn abstain(&mut self) {
        self.quick_views.insert(self.view);
    }

    /// The current view's timeout, if it comes, doesn't grow the next one (a leader whose backlog cap stops its cut:
    /// no cut possible isn't a failed leader).
    pub fn spare_view(&mut self) {
        self.spared_views.insert(self.view);
    }

    /// If this member leads the current view and has not proposed in it: what its proposal builds on.
    pub fn lead(&self) -> Option<Lead> {
        let v = self.view;
        if self.proposed_view >= v || self.timed_out >= v || self.leader(v) != Some(self.me) {
            return None;
        }
        let tc = if self.high_qc.view + 1 == v { None } else { Some(self.tcs.get(&(v - 1))?.clone()) };
        let parent = self.block(&self.high_qc.block)?.clone();
        let seen = if self.high_qc.block == self.genesis_id {
            self.view_entered
        } else {
            self.blocks.get(&self.high_qc.block)?.seen
        };
        let not_before = seen.plus_nanos(self.cfg.timing.cadence_ns).max(self.view_entered);
        Some(Lead { view: v, parent, parent_qc: self.high_qc.clone(), tc, not_before })
    }

    /// The cut of a block on `parent` whose votes split (`RootSplit`), the latest view's if several: the leader
    /// proposes it again unchanged, frame and heads, until the height is certified (L4', the pinned split cut). A
    /// repair's revote is for that cut (pe-diverge revotes the reference's root at the split cut), so a re-proposal at a
    /// newer frame would leave the revote nothing to land on, and every re-proposal would be a new split episode.
    pub fn split_cut_on(&self, parent: &BlockId) -> Option<Cut> {
        self.split_reported
            .iter()
            .filter_map(|id| self.blocks.get(id))
            .map(|s| &s.proposal.block)
            .filter(|b| b.parent == *parent)
            .max_by_key(|b| b.view)
            .map(|b| b.cut.clone())
    }

    /// Propose `cut` as the leader of the current view. The cut's height is the parent's + 1.
    pub fn propose(
        &mut self,
        cut: Cut,
        now: HostTime,
        signer: &dyn Signer,
        verifier: &dyn Verifier,
    ) -> Option<BlockId> {
        let lead = self.lead()?;
        if cut.at.height != lead.parent.height() + 1 || cut.at.line != self.cfg.line {
            return None;
        }
        let block = Block { view: lead.view, parent: lead.parent.id(), proposer: self.me, cut };
        let id = block.id();
        let sig = signer.sign(&propose_bytes(self.domain(), id));
        let p = Proposal { block, parent_qc: lead.parent_qc, tc: lead.tc, sig };
        self.proposed_view = lead.view;
        self.out.push((To::All, Msg::Propose(p.clone())));
        self.on_proposal(p, now, verifier).ok()?;
        Some(id)
    }

    /// The proposal this member may vote for now, by the safety rules: of the current view, from its leader, the
    /// lock satisfied, not yet voted or timed out in this view. The node still checks its cut.
    pub fn votable(&self) -> Option<&Proposal> {
        let v = self.view;
        if self.last_voted >= v || self.timed_out >= v {
            return None;
        }
        // Of the view's proposals (one per proposer), the first from the leader its own parent names.
        let lo = (v, MemberKey([0; 32]));
        let hi = (v, MemberKey([0xff; 32]));
        self.proposed_in.range(lo..=hi).find_map(|((_, proposer), id)| {
            let p = &self.blocks.get(id)?.proposal;
            if self.leader_on(v, &p.block.parent) != Some(*proposer) {
                return None;
            }
            let lock_ok = p.parent_qc.view.checked_add(1) == Some(v)
                || p.tc.as_ref().is_some_and(|tc| p.parent_qc.view >= tc.high_view())
                || self.mutated(Mutation::NoLockRule);
            lock_ok.then_some(p)
        })
    }

    /// Vote for the current view's proposal `block` with `root`. None if the rules no longer allow it.
    pub fn vote(
        &mut self,
        block: BlockId,
        root: Hash,
        self_test: SelfTest,
        heads: Vec<pe_seams::ChainHead>,
        now: HostTime,
        signer: &dyn Signer,
    ) -> Option<Vote> {
        if !self.voting() {
            return None;
        }
        let p = self.votable()?;
        if p.block.id() != block {
            return None;
        }
        let root = if self.mutated(Mutation::VoteWithoutRoot) { Hash::ZERO } else { root };
        let view = self.view;
        self.last_voted = view;
        let v = Vote {
            view,
            block,
            root,
            voter: self.me,
            self_test,
            heads,
            lateness: self.lateness.clone(),
            sig: signer.sign(&vote_bytes(self.domain(), view, block, root)),
        };
        self.out.push((To::All, Msg::Vote(v.clone())));
        let _ = self.on_vote(v.clone(), now);
        Some(v)
    }

    /// Keep at most `bytes` of committed bodies ([`BODY_BYTES`] unless the node's config lowers it).
    pub(crate) fn set_body_cap(&mut self, bytes: usize) {
        self.body_cap = bytes;
    }

    /// The cut reference of a stored block.
    pub fn cut_ref(&self, id: &BlockId) -> Option<CutRef> {
        self.block(id).map(|b| b.cut.at)
    }
}

#[cfg(test)]
impl Core {
    /// The blocks held, each with its id.
    pub(crate) fn held_blocks(&self) -> Vec<(BlockId, Block)> {
        self.blocks.iter().map(|(id, s)| (*id, s.proposal.block.clone())).collect()
    }

    /// As if a second block with `of`'s cut had arrived under `parent` (a different block carrying the same cut).
    pub(crate) fn hold_copy_under(&mut self, of: &BlockId, parent: BlockId) -> BlockId {
        let mut copy = self.blocks.get(of).expect("held").clone();
        copy.proposal.block.parent = parent;
        let id = copy.proposal.block.id();
        self.blocks.insert(id, copy);
        id
    }

    /// The committed block and its height.
    pub(crate) fn committed_ref(&self) -> (BlockId, u64) {
        (self.committed, self.committed_height)
    }

    /// A committed body this member keeps, by height.
    pub(crate) fn kept_body(&self, height: u64) -> Option<Proposal> {
        let (id, _, _) = self.body_order.iter().find(|(_, h, _)| *h == height)?;
        self.history_bodies.get(id).cloned()
    }

    /// What this member answers to `FetchAfter { after, height }`.
    pub(crate) fn answer_range(&self, after: BlockId, height: u64) -> Msg {
        self.range_after(after, height, usize::MAX).expect("no budget").0
    }

    /// As if this member had just asked `holder` for the committed blocks after `after`.
    pub(crate) fn expect_range(&mut self, holder: MemberKey, after: BlockId, height: u64) {
        self.catch_up = Some(CatchUp {
            from: (after, height),
            holder,
            due: HostTime(i64::MAX),
            backoff: REFETCH_FIRST_NS,
            not_kept: BTreeSet::new(),
        });
    }
}

#[cfg(test)]
mod refetch_tests {
    use super::*;

    const S: i64 = 1_000_000_000;

    fn id(b: u8) -> BlockId {
        BlockId(Hash([b; 32]))
    }

    #[test]
    fn the_re_send_backs_off_on_one_gap() {
        let t = |s: i64| HostTime(s * S);
        let (st, send) = refetch_step(None, id(1), t(0));
        assert!(!send);
        let (st, send) = refetch_step(Some(st), id(1), t(1));
        assert!(send, "1 s after the gap is seen");
        let (st, send) = refetch_step(Some(st), id(1), t(2));
        assert!(!send, "then 2 s apart");
        let (st, send) = refetch_step(Some(st), id(1), t(3));
        assert!(send);
        let (st, _) = refetch_step(Some(st), id(1), t(7));
        assert_eq!(st.2, 8 * S, "doubling to 8 s");
        let (st, _) = refetch_step(Some(st), id(1), t(15));
        assert_eq!(st.2, 8 * S, "and no further");
    }

    #[test]
    fn a_changing_lowest_gap_does_not_put_the_re_send_off() {
        // @design-reviewer's L1 on aec278df: a new lowest gap every 100 ms (orphans whose parents nobody serves) must
        // not keep restarting the wait.
        let mut st = None;
        let mut sent = 0;
        for k in 0..30i64 {
            let (next, send) = refetch_step(st, id(k as u8), HostTime(k * S / 10));
            st = Some(next);
            sent += send as u32;
        }
        assert_eq!(sent, 2, "a re-send each second for 3 s of changing gaps");
    }
}
