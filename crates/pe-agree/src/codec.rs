//! pe-agree's wire messages (Lane::Protocol) and their codec. Little-endian, length-checked, bounded counts: decoding
//! never panics, and refuses anything over the limits. Entries travel as `SignedEntry::encode` bytes.

use pe_seams::{
    ChainHead, ChainId, Cut, CutRef, EntryRef, Frame, Hash, LineId, MemberKey, SelfTest, Signature, SignedEntry,
};

use pe_seams::package::{PackageId, SignedCommitment, SignedIntent};

use crate::core::{Block, BlockId, Lateness, Msg, Proposal, Qc, Report, Tc, Timeout, Vote};
use crate::sigs::FrameSig;

/// Most heads in a cut: one per chain, and a member has one chain per line (a few more over restarts).
pub const MAX_HEADS: usize = 1024;
/// Most signatures in a certificate.
pub const MAX_SIGNERS: usize = 256;
/// Most entries named in one fetch, or carried in one reply.
pub const MAX_FETCH: usize = 256;
/// Most package ids in one `Progress` hint (the coordinator's ruling B).
pub const MAX_HOLDS: usize = 8;
/// The most blocks one ranged answer may carry (its byte budget, `core::RANGE_BYTES`, holds far fewer).
pub const MAX_RANGE_BLOCKS: usize = 4096;

/// Most chains one head announcement names (v0.1.3 P2-3): the author's current chain and its latest few before it.
pub const MAX_ANN_CHAINS: usize = 4;

/// (v0.1.3 P2-3; design note 2.3 and 5.) A head announcement, signed by its author: the head of each of its chains,
/// and `next`, the lowest frame it will stamp an entry at from now on. Sent every 250 ms and to a peer heard after a
/// silence, independent of cuts, which stop in a stall: it reveals a lost tail (the last entries of a burst lost, the
/// author quiet since), and lets the horizon pass an idle author.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heads {
    pub author: MemberKey,
    pub next: Frame,
    /// At most [`MAX_ANN_CHAINS`], each `author`'s.
    pub chains: Vec<ChainHead>,
    pub sig: Signature,
}

/// What a [`Heads`]' author signs: a domain tag, the line, then the announcement without its signature.
pub fn heads_signing_bytes(line: LineId, h: &Heads) -> Vec<u8> {
    let mut w = W(b"pe.agree.heads.v1".to_vec());
    w.b32(&line.0.0);
    w.b32(&h.author.0);
    w.u64(h.next.0);
    w.u32(h.chains.len() as u32);
    for c in &h.chains {
        w.head(c);
    }
    w.0
}

/// What a [`FrameSig`]'s signer signs (M2 F1): a domain tag, the line, then the signature's fields but its own.
pub fn frame_sig_signing_bytes(line: LineId, s: &FrameSig) -> Vec<u8> {
    let mut w = W(b"pe.agree.framesig.v1".to_vec());
    w.b32(&line.0.0);
    w.b32(&s.signer.0);
    w.u64(s.frame.0);
    w.b32(&s.digest.0);
    w.b32(&s.root.0);
    w.u64(s.revision);
    w.0
}

/// Everything pe-agree sends.
#[allow(clippy::large_enum_variant)] // decoded one at a time, never stored in bulk
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wire {
    /// A core message of epoch 0 (agreement.md 8).
    Core(Msg),
    /// A core message of a later epoch: the epoch, then the message as [`Wire::Core`] encodes it.
    Epoch(u64, Msg),
    /// Unsigned, to former members (agreement.md 8): the sender has the reconfiguring cut that starts `epoch` final. A
    /// leaver quits once every remaining member has sent it; a forged one can only make a leaver quit early.
    EpochFinal { epoch: u64 },
    /// Ask for entries by name.
    FetchEntries(Vec<EntryRef>),
    /// Entries: the author's own, a relay, or a fetch's answer.
    Entries(Vec<SignedEntry>),
    /// Ask for an author's chain from `from_seq`, at most `count` entries (at most [`MAX_FETCH`]): the range refetch
    /// that heals holes after a stall or a loss (coordinator).
    FetchRange { author: MemberKey, chain: ChainId, from_seq: u64, count: u32 },
    /// Ask for the certificate that ended `epoch` (agreement.md 8): sent by a member still in `epoch` to a member whose
    /// messages are of a later one.
    FetchEpochCert { epoch: u64 },
    /// The answer: the proposals of the reconfiguring cut E that ended `epoch` and its certified suffix, oldest first,
    /// and the top's certificate ([`crate::epoch::chain_of`]). Checked against `epoch`'s members before it counts.
    EpochCert { epoch: u64, proposals: Vec<Proposal>, top: Qc },
    /// Unsigned, once a cut interval (F3 S2): the frame the sender's replica has stepped to, and the linked chain heads
    /// it holds beyond its final cut. The link authenticates the sender; a member that lies can only slow the cuts it
    /// could already stall by not voting. (S3 v1.17) `holds`: the packages the sender holds, at most [`MAX_HOLDS`]; an
    /// unsigned hint that only a current voter's counts (the coordinator's ruling B).
    Progress { stepped: Frame, heads: Vec<ChainHead>, holds: Vec<PackageId> },
    /// (S3 v1.17) Ask for a package's intents from `from` on (agreement.md 8a).
    FetchPackage { id: PackageId, from: u32 },
    /// (S3 v1.17) A package's signed commitment and its intents from `from` on, at most [`MAX_FETCH`]: an answer to a
    /// fetch. Checked against the commitment once complete, whoever served it.
    Package { p: SignedCommitment, from: u32, intents: Vec<SignedIntent> },
    /// (scale fix 5.1) Ask the receiver to forward what it gets first-hand from `author` to the sender (`on`), or to
    /// stop (`!on`): the sender hears nothing directly from `author`. Entries come as [`Wire::Entries`], core
    /// messages as [`Wire::Relayed`].
    RelayFor { author: MemberKey, on: bool },
    /// (scale fix 5.1) The receiver of a `RelayFor{author, on}` won't, or no longer will, forward `author`'s messages.
    RelayRefused { author: MemberKey },
    /// (scale fix 5.1) A core message (a proposal, vote, timeout or self-test report) that `origin` sent the
    /// forwarder, as [`encode`] gave it, possibly in its epoch envelope. Signed by its own signer, so a forwarder can
    /// only withhold or delay it. Never nested, and never a block fetch.
    Relayed { origin: MemberKey, inner: Vec<u8> },
    /// (v0.1.3 P2-3) A head announcement, sent by its author to every other member.
    Heads(Heads),
    /// (M2 F1) A frame signature, sent by its signer to every other member ([`crate::sigs`]).
    FrameSig(FrameSig),
}

/// The most bytes a [`Wire::Relayed`] message carries (a proposal with every head is about 110 kB).
pub const MAX_RELAYED: usize = 4 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError;

const T_PROPOSE: u8 = 1;
const T_VOTE: u8 = 2;
const T_TIMEOUT: u8 = 3;
const T_FETCH_BLOCK: u8 = 4;
const T_FETCH_ENTRIES: u8 = 5;
const T_ENTRIES: u8 = 6;
const T_REPORT: u8 = 7;
const T_FETCH_RANGE: u8 = 8;
const T_EPOCH: u8 = 9;
const T_EPOCH_FINAL: u8 = 10;
const T_FETCH_EPOCH_CERT: u8 = 11;
const T_EPOCH_CERT: u8 = 12;
const T_PROGRESS: u8 = 13;
const T_FETCH_PACKAGE: u8 = 14;
const T_PACKAGE: u8 = 15;
const T_RELAY_FOR: u8 = 16;
const T_RELAY_REFUSED: u8 = 17;
const T_RELAYED: u8 = 18;
const T_FETCH_AFTER: u8 = 19;
const T_BLOCKS: u8 = 20;
const T_NOT_KEPT: u8 = 21;
/// 22: 19-21 are the ranged catch-up's (the block-fetch cliff, agree/block-cliff).
const T_HEADS: u8 = 22;
const T_FRAME_SIG: u8 = 23;

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn b32(&mut self, v: &[u8; 32]) {
        self.0.extend_from_slice(v);
    }
    fn sig(&mut self, s: &Signature) {
        self.0.extend_from_slice(&s.0);
    }
    fn cut(&mut self, c: &Cut) {
        self.b32(&c.at.line.0.0);
        self.u64(c.at.height);
        self.u64(c.at.frame.0);
        self.u32(c.heads.len() as u32);
        for h in &c.heads {
            self.head(h);
        }
    }
    fn head(&mut self, h: &ChainHead) {
        self.b32(&h.chain.0.0);
        self.b32(&h.author.0);
        self.u64(h.seq);
        self.b32(&h.entry.0.0);
    }
    /// Frames as i32 (saturating): a lateness past 2^31 frames either way is no different from one at it.
    fn lateness(&mut self, ls: &[Lateness]) {
        self.u32(ls.len() as u32);
        for l in ls {
            self.b32(&l.author.0);
            self.b32(&l.chain.0.0);
            self.u32(l.frames.clamp(i32::MIN as i64, i32::MAX as i64) as i32 as u32);
            self.u64(l.seq);
        }
    }
    fn qc(&mut self, q: &Qc) {
        self.b32(&q.block.0.0);
        self.u64(q.view);
        self.b32(&q.root.0);
        self.u32(q.votes.len() as u32);
        for (k, s) in &q.votes {
            self.b32(&k.0);
            self.sig(s);
        }
    }
    fn proposal(&mut self, p: &Proposal) {
        self.u64(p.block.view);
        self.b32(&p.block.parent.0.0);
        self.b32(&p.block.proposer.0);
        self.cut(&p.block.cut);
        self.qc(&p.parent_qc);
        match &p.tc {
            Some(t) => {
                self.u8(1);
                self.tc(t);
            }
            None => self.u8(0),
        }
        self.sig(&p.sig);
    }
    fn tc(&mut self, t: &Tc) {
        self.u64(t.view);
        self.u32(t.timeouts.len() as u32);
        for (k, hv, s) in &t.timeouts {
            self.b32(&k.0);
            self.u64(*hv);
            self.sig(s);
        }
    }
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.0.len() < n {
            return Err(DecodeError);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().map_err(|_| DecodeError)?))
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().map_err(|_| DecodeError)?))
    }
    fn b32(&mut self) -> Result<[u8; 32], DecodeError> {
        self.take(32)?.try_into().map_err(|_| DecodeError)
    }
    fn hash(&mut self) -> Result<Hash, DecodeError> {
        Ok(Hash(self.b32()?))
    }
    fn sig(&mut self) -> Result<Signature, DecodeError> {
        Ok(Signature(self.take(64)?.try_into().map_err(|_| DecodeError)?))
    }
    fn count(&mut self, max: usize) -> Result<usize, DecodeError> {
        let n = self.u32()? as usize;
        if n > max { Err(DecodeError) } else { Ok(n) }
    }
    fn cut(&mut self) -> Result<Cut, DecodeError> {
        let line = LineId(self.hash()?);
        let height = self.u64()?;
        let frame = Frame(self.u64()?);
        let n = self.count(MAX_HEADS)?;
        let mut heads = Vec::with_capacity(n);
        for _ in 0..n {
            heads.push(self.head()?);
        }
        Ok(Cut { at: CutRef { line, height, frame }, heads })
    }
    fn head(&mut self) -> Result<ChainHead, DecodeError> {
        Ok(ChainHead {
            chain: ChainId(self.hash()?),
            author: MemberKey(self.b32()?),
            seq: self.u64()?,
            entry: EntryRef(self.hash()?),
        })
    }
    fn lateness(&mut self) -> Result<Vec<Lateness>, DecodeError> {
        let n = self.count(MAX_HEADS)?;
        let mut ls = Vec::with_capacity(n);
        for _ in 0..n {
            ls.push(Lateness {
                author: MemberKey(self.b32()?),
                chain: ChainId(self.hash()?),
                frames: self.u32()? as i32 as i64,
                seq: self.u64()?,
            });
        }
        Ok(ls)
    }
    fn qc(&mut self) -> Result<Qc, DecodeError> {
        let block = BlockId(self.hash()?);
        let view = self.u64()?;
        let root = self.hash()?;
        let n = self.count(MAX_SIGNERS)?;
        let mut votes = Vec::with_capacity(n);
        for _ in 0..n {
            votes.push((MemberKey(self.b32()?), self.sig()?));
        }
        Ok(Qc { block, view, root, votes })
    }
    fn self_test(&mut self) -> Result<SelfTest, DecodeError> {
        let tag = self.u8()?;
        if tag == 0 {
            return Ok(SelfTest::NotRun);
        }
        let split = CutRef { line: LineId(self.hash()?), height: self.u64()?, frame: Frame(self.u64()?) };
        match tag {
            1 => Ok(SelfTest::Passed { split }),
            2 => Ok(SelfTest::Failed { split }),
            _ => Err(DecodeError),
        }
    }
    fn proposal(&mut self) -> Result<Proposal, DecodeError> {
        let view = self.u64()?;
        let parent = BlockId(self.hash()?);
        let proposer = MemberKey(self.b32()?);
        let cut = self.cut()?;
        let parent_qc = self.qc()?;
        let tc = match self.u8()? {
            0 => None,
            1 => Some(self.tc()?),
            _ => return Err(DecodeError),
        };
        let sig = self.sig()?;
        Ok(Proposal { block: Block { view, parent, proposer, cut }, parent_qc, tc, sig })
    }
    fn tc(&mut self) -> Result<Tc, DecodeError> {
        let view = self.u64()?;
        let n = self.count(MAX_SIGNERS)?;
        let mut timeouts = Vec::with_capacity(n);
        for _ in 0..n {
            timeouts.push((MemberKey(self.b32()?), self.u64()?, self.sig()?));
        }
        Ok(Tc { view, timeouts })
    }
}

impl W {
    /// A verdict: 0, or 1 / 2 followed by its split cut (line, height, frame).
    fn self_test(&mut self, s: SelfTest) {
        let (tag, split) = match s {
            SelfTest::NotRun => (0, None),
            SelfTest::Passed { split } => (1, Some(split)),
            SelfTest::Failed { split } => (2, Some(split)),
        };
        self.u8(tag);
        if let Some(c) = split {
            self.b32(&c.line.0.0);
            self.u64(c.height);
            self.u64(c.frame.0);
        }
    }
}

/// The tag a start record begins with, and its version.
const START_TAG: &[u8] = b"pe.agree.start";
/// 2 (S3 v1.14): the keys awaiting departure follow `final_high`. 3 (S3 v1.16): the non-voters. 4 (S3 v1.17): the
/// merge records (checkpoints, the running byte count at E, the accepted packages). 5 (S3 v1.19): the landing rules'
/// state (grid cuts, the landing queue, the previous verdict). 6 (S3 v1.20): each member's latest admission.
const START_VERSION: u8 = 6;

/// A joiner's start record ([`crate::epoch::EpochStart`]): tag, version, the epoch, the certificate (count, then each
/// block as a proposal encodes it, and its certificate), the members, the governance state, the head entries and the
/// final stamps.
pub fn encode_start(s: &crate::epoch::EpochStart) -> Vec<u8> {
    let mut w = W(Vec::with_capacity(1024));
    w.0.extend_from_slice(START_TAG);
    w.u8(START_VERSION);
    w.u64(s.epoch);
    w.u32(s.chain.len() as u32);
    for (b, q) in &s.chain {
        w.u64(b.view);
        w.b32(&b.parent.0.0);
        w.b32(&b.proposer.0);
        w.cut(&b.cut);
        w.qc(q);
    }
    w.u32(s.members.len() as u32);
    for m in &s.members {
        w.b32(&m.0);
    }
    let gov = s.gov.encode();
    w.u32(gov.len() as u32);
    w.0.extend_from_slice(&gov);
    w.u32(s.heads.len() as u32);
    for e in &s.heads {
        let b = e.encode();
        w.u32(b.len() as u32);
        w.0.extend_from_slice(&b);
    }
    w.u32(s.final_high.len() as u32);
    for (k, f) in &s.final_high {
        w.b32(&k.author.0);
        w.b32(&k.chain.0.0);
        w.u64(f.0);
    }
    // decode_start refuses more, so a joiner couldn't start (@design-reviewer's L3 on 544655cf). The set is bounded
    // in practice: every member offers a `Departed` for each key in it, and one final `Departed` takes the key out.
    assert!(s.awaiting.len() <= MAX_SIGNERS, "{} keys awaiting departure, over MAX_SIGNERS", s.awaiting.len());
    w.u32(s.awaiting.len() as u32);
    for k in &s.awaiting {
        w.b32(&k.0);
    }
    w.u32(s.non_voters.len() as u32);
    for k in &s.non_voters {
        w.b32(&k.0);
    }
    assert!(s.checkpoints.len() <= crate::epoch::MAX_CHECKPOINTS, "{} checkpoint rows", s.checkpoints.len());
    w.u32(s.checkpoints.len() as u32);
    for (height, frame, total) in &s.checkpoints {
        w.u64(*height);
        w.u64(frame.0);
        w.u64(*total);
    }
    w.u64(s.total);
    assert!(s.merged.len() <= crate::epoch::MAX_MERGED, "{} accepted packages", s.merged.len());
    w.u32(s.merged.len() as u32);
    for (id, seg, f) in &s.merged {
        w.b32(&id.0.0);
        w.b32(&seg.0);
        w.u64(f.0);
    }
    w.landings(&s.landings);
    assert!(s.admitted.len() <= MAX_SIGNERS, "{} admissions, over MAX_SIGNERS", s.admitted.len());
    w.u32(s.admitted.len() as u32);
    for (k, f) in &s.admitted {
        w.b32(&k.0);
        w.u64(f.0);
    }
    w.0
}

/// [`encode_start`]'s inverse.
pub fn decode_start(bytes: &[u8]) -> Result<crate::epoch::EpochStart, DecodeError> {
    let rest = bytes.strip_prefix(START_TAG).ok_or(DecodeError)?;
    let mut r = R(rest);
    if r.u8()? != START_VERSION {
        return Err(DecodeError);
    }
    let epoch = r.u64()?;
    let n = r.count(crate::epoch::MAX_CERT_BLOCKS)?;
    let mut chain = Vec::with_capacity(n);
    for _ in 0..n {
        let view = r.u64()?;
        let parent = BlockId(r.hash()?);
        let proposer = MemberKey(r.b32()?);
        let cut = r.cut()?;
        let q = r.qc()?;
        chain.push((Block { view, parent, proposer, cut }, q));
    }
    let n = r.count(MAX_SIGNERS)?;
    let mut members = Vec::with_capacity(n);
    for _ in 0..n {
        members.push(MemberKey(r.b32()?));
    }
    let len = r.count(MAX_SIGNERS * 36 + 4)?;
    let gov = pe_seams::GovState::decode(r.take(len)?).ok_or(DecodeError)?;
    let n = r.count(MAX_HEADS)?;
    let mut heads = Vec::with_capacity(n);
    for _ in 0..n {
        let len = r.u32()? as usize;
        heads.push(SignedEntry::decode(r.take(len)?).map_err(|_| DecodeError)?);
    }
    let n = r.count(MAX_HEADS)?;
    let mut final_high = Vec::with_capacity(n);
    for _ in 0..n {
        let author = MemberKey(r.b32()?);
        let chain = ChainId(r.hash()?);
        final_high.push((pe_log::ChainKey { author, chain }, Frame(r.u64()?)));
    }
    let n = r.count(MAX_SIGNERS)?;
    let mut awaiting = Vec::with_capacity(n);
    for _ in 0..n {
        awaiting.push(MemberKey(r.b32()?));
    }
    let n = r.count(MAX_SIGNERS)?;
    let mut non_voters = Vec::with_capacity(n);
    for _ in 0..n {
        non_voters.push(MemberKey(r.b32()?));
    }
    let n = r.count(crate::epoch::MAX_CHECKPOINTS)?;
    let mut checkpoints = Vec::with_capacity(n);
    for _ in 0..n {
        checkpoints.push((r.u64()?, Frame(r.u64()?), r.u64()?));
    }
    let total = r.u64()?;
    let n = r.count(crate::epoch::MAX_MERGED)?;
    let mut merged = Vec::with_capacity(n);
    for _ in 0..n {
        merged.push((PackageId(r.hash()?), r.hash()?, Frame(r.u64()?)));
    }
    let landings = r.landings()?;
    let n = r.count(MAX_SIGNERS)?;
    let mut admitted = Vec::with_capacity(n);
    for _ in 0..n {
        admitted.push((MemberKey(r.b32()?), Frame(r.u64()?)));
    }
    // Sorted, distinct, members only, and at least one voter left: else no core could run. Rows by height, packages
    // by id.
    if !r.0.is_empty()
        || checkpoints.windows(2).any(|w| w[0].0 >= w[1].0)
        || merged.windows(2).any(|w| w[0].0 >= w[1].0)
        || non_voters.windows(2).any(|w| w[0] >= w[1])
        || non_voters.iter().any(|k| !members.contains(k))
        || non_voters.len() >= members.len()
        || admitted.windows(2).any(|w| w[0].0 >= w[1].0)
        || admitted.iter().any(|(k, _)| !members.contains(k))
    {
        return Err(DecodeError);
    }
    Ok(crate::epoch::EpochStart {
        epoch,
        chain,
        members,
        gov,
        heads,
        final_high,
        awaiting,
        non_voters,
        checkpoints,
        total,
        merged,
        landings,
        admitted,
    })
}

impl W {
    fn cut_ref(&mut self, c: &CutRef) {
        self.b32(&c.line.0.0);
        self.u64(c.height);
        self.u64(c.frame.0);
    }

    fn keys(&mut self, ks: &[MemberKey]) {
        assert!(ks.len() <= MAX_SIGNERS, "{} keys, over MAX_SIGNERS", ks.len());
        self.u32(ks.len() as u32);
        for k in ks {
            self.b32(&k.0);
        }
    }

    /// The landing rules' state (start v5): the grid, the queue, the previous verdict. Own digests stay local.
    fn landings(&mut self, l: &crate::ready::Landings) {
        use crate::epoch::{MAX_GRID, MAX_MERGED};
        self.u64(l.g);
        self.u64(l.last_verdict);
        assert!(l.grid.len() <= MAX_GRID && l.queue.len() <= MAX_MERGED, "landing state over its bounds");
        self.u32(l.grid.len() as u32);
        for c in &l.grid {
            self.u64(c.g);
            self.cut_ref(&c.cut);
        }
        self.u32(l.queue.len() as u32);
        for p in &l.queue {
            self.b32(&p.package.0.0);
            self.cut_ref(&p.m_cut);
            self.keys(&p.electorate);
            assert!(p.sigs.len() <= MAX_GRID && p.cuts.len() <= MAX_GRID && p.run.len() <= MAX_GRID);
            self.u32(p.sigs.len() as u32);
            for ((g, root), ks) in &p.sigs {
                self.u64(*g);
                self.b32(&root.0);
                self.keys(&ks.iter().copied().collect::<Vec<_>>());
            }
            self.u32(p.cuts.len() as u32);
            for (g, c) in &p.cuts {
                self.u64(*g);
                self.cut_ref(c);
            }
            self.keys(&p.equivocators.iter().copied().collect::<Vec<_>>());
            self.u32(p.run.len() as u32);
            for c in &p.run {
                self.cut_ref(c);
            }
        }
    }
}

impl R<'_> {
    fn cut_ref(&mut self) -> Result<CutRef, DecodeError> {
        Ok(CutRef { line: LineId(self.hash()?), height: self.u64()?, frame: Frame(self.u64()?) })
    }

    fn keys(&mut self) -> Result<Vec<MemberKey>, DecodeError> {
        let n = self.count(MAX_SIGNERS)?;
        (0..n).map(|_| Ok(MemberKey(self.b32()?))).collect()
    }

    /// [`W::landings`]'s inverse; the record's age limit is the joiner's own (consensus-hashed).
    fn landings(&mut self) -> Result<crate::ready::Landings, DecodeError> {
        use crate::epoch::{MAX_GRID, MAX_MERGED};
        use std::collections::{BTreeMap, BTreeSet, VecDeque};
        let g = self.u64()?;
        let last_verdict = self.u64()?;
        let n = self.count(MAX_GRID)?;
        let mut grid = VecDeque::with_capacity(n);
        for _ in 0..n {
            grid.push_back(crate::ready::GridCut { g: self.u64()?, cut: self.cut_ref()? });
        }
        let n = self.count(MAX_MERGED)?;
        let mut queue = VecDeque::with_capacity(n);
        for _ in 0..n {
            let package = PackageId(self.hash()?);
            let m_cut = self.cut_ref()?;
            let electorate = self.keys()?;
            let mut sigs = BTreeMap::new();
            let mut by_key: BTreeMap<MemberKey, BTreeMap<u64, Hash>> = BTreeMap::new();
            for _ in 0..self.count(MAX_GRID)? {
                let (gx, root) = (self.u64()?, self.hash()?);
                let ks: BTreeSet<MemberKey> = self.keys()?.into_iter().collect();
                for k in &ks {
                    by_key.entry(*k).or_default().insert(gx, root);
                }
                sigs.insert((gx, root), ks);
            }
            let mut cuts = BTreeMap::new();
            for _ in 0..self.count(MAX_GRID)? {
                cuts.insert(self.u64()?, self.cut_ref()?);
            }
            let equivocators = self.keys()?.into_iter().collect();
            let mut run = Vec::new();
            for _ in 0..self.count(MAX_GRID)? {
                run.push(self.cut_ref()?);
            }
            if electorate.windows(2).any(|w| w[0] >= w[1]) {
                return Err(DecodeError);
            }
            queue.push_back(crate::ready::Pending {
                package,
                m_cut,
                electorate,
                sigs,
                by_key,
                cuts,
                equivocators,
                run,
            });
        }
        Ok(crate::ready::Landings::restore(0, g, grid, queue, last_verdict))
    }
}

/// A proposal's encoded length, as in a `Propose` message less its tag: what a holder's body budget counts.
pub fn proposal_len(p: &Proposal) -> usize {
    let mut w = W(Vec::with_capacity(1024));
    w.proposal(p);
    w.0.len()
}

pub fn encode(m: &Wire) -> Vec<u8> {
    if let Wire::Epoch(epoch, msg) = m {
        let inner = encode(&Wire::Core(msg.clone()));
        let mut w = W(Vec::with_capacity(inner.len() + 9));
        w.u8(T_EPOCH);
        w.u64(*epoch);
        w.0.extend_from_slice(&inner);
        return w.0;
    }
    let mut w = W(Vec::with_capacity(256));
    match m {
        Wire::Core(Msg::Propose(p)) => {
            w.u8(T_PROPOSE);
            w.proposal(p);
        }
        Wire::Core(Msg::Vote(v)) => {
            w.u8(T_VOTE);
            w.u64(v.view);
            w.b32(&v.block.0.0);
            w.b32(&v.root.0);
            w.b32(&v.voter.0);
            w.self_test(v.self_test);
            w.u32(v.heads.len() as u32);
            for h in &v.heads {
                w.head(h);
            }
            w.lateness(&v.lateness);
            w.sig(&v.sig);
        }
        Wire::Core(Msg::Timeout(t)) => {
            w.u8(T_TIMEOUT);
            w.u64(t.view);
            w.qc(&t.high_qc);
            w.b32(&t.voter.0);
            w.u32(t.heads.len() as u32);
            for h in &t.heads {
                w.head(h);
            }
            w.lateness(&t.lateness);
            w.sig(&t.sig);
        }
        Wire::Core(Msg::Report(rp)) => {
            w.u8(T_REPORT);
            w.self_test(rp.verdict);
            w.b32(&rp.voter.0);
            w.sig(&rp.sig);
        }
        Wire::Core(Msg::Fetch(id)) => {
            w.u8(T_FETCH_BLOCK);
            w.b32(&id.0.0);
        }
        Wire::Core(Msg::FetchAfter { after, height }) => {
            w.u8(T_FETCH_AFTER);
            w.b32(&after.0.0);
            w.u64(*height);
        }
        Wire::Core(Msg::Blocks { after, chain }) => {
            w.u8(T_BLOCKS);
            w.b32(&after.0.0);
            w.u32(chain.len() as u32);
            for p in chain {
                w.proposal(p);
            }
        }
        Wire::Core(Msg::NotKept { after }) => {
            w.u8(T_NOT_KEPT);
            w.b32(&after.0.0);
        }
        Wire::FetchEntries(ids) => {
            w.u8(T_FETCH_ENTRIES);
            w.u32(ids.len() as u32);
            for id in ids {
                w.b32(&id.0.0);
            }
        }
        // Encoded above, as an envelope around the plain core message.
        Wire::Epoch(..) => {}
        Wire::EpochFinal { epoch } => {
            w.u8(T_EPOCH_FINAL);
            w.u64(*epoch);
        }
        Wire::FetchEpochCert { epoch } => {
            w.u8(T_FETCH_EPOCH_CERT);
            w.u64(*epoch);
        }
        Wire::Progress { stepped, heads, holds } => {
            w.u8(T_PROGRESS);
            w.u64(stepped.0);
            w.u32(heads.len() as u32);
            for h in heads {
                w.head(h);
            }
            w.u32(holds.len() as u32);
            for id in holds {
                w.b32(&id.0.0);
            }
        }
        Wire::FetchPackage { id, from } => {
            w.u8(T_FETCH_PACKAGE);
            w.b32(&id.0.0);
            w.u32(*from);
        }
        Wire::Package { p, from, intents } => {
            w.u8(T_PACKAGE);
            let b = p.encode();
            w.u32(b.len() as u32);
            w.0.extend_from_slice(&b);
            w.u32(*from);
            w.u32(intents.len() as u32);
            for i in intents {
                let b = i.encode();
                w.u32(b.len() as u32);
                w.0.extend_from_slice(&b);
            }
        }
        Wire::EpochCert { epoch, proposals, top } => {
            w.u8(T_EPOCH_CERT);
            w.u64(*epoch);
            w.u32(proposals.len() as u32);
            for p in proposals {
                w.proposal(p);
            }
            w.qc(top);
        }
        Wire::FetchRange { author, chain, from_seq, count } => {
            w.u8(T_FETCH_RANGE);
            w.b32(&author.0);
            w.b32(&chain.0.0);
            w.u64(*from_seq);
            w.u32(*count);
        }
        Wire::RelayFor { author, on } => {
            w.u8(T_RELAY_FOR);
            w.b32(&author.0);
            w.u8(u8::from(*on));
        }
        Wire::RelayRefused { author } => {
            w.u8(T_RELAY_REFUSED);
            w.b32(&author.0);
        }
        Wire::Heads(h) => {
            w.u8(T_HEADS);
            w.b32(&h.author.0);
            w.u64(h.next.0);
            w.u32(h.chains.len() as u32);
            for c in &h.chains {
                w.head(c);
            }
            w.sig(&h.sig);
        }
        Wire::FrameSig(f) => {
            w.u8(T_FRAME_SIG);
            w.b32(&f.signer.0);
            w.u64(f.frame.0);
            w.b32(&f.digest.0);
            w.b32(&f.root.0);
            w.u64(f.revision);
            w.sig(&f.sig);
        }
        Wire::Relayed { origin, inner } => {
            w.u8(T_RELAYED);
            w.b32(&origin.0);
            w.u32(inner.len() as u32);
            w.0.extend_from_slice(inner);
        }
        Wire::Entries(es) => {
            w.u8(T_ENTRIES);
            w.u32(es.len() as u32);
            for e in es {
                let b = e.encode();
                w.u32(b.len() as u32);
                w.0.extend_from_slice(&b);
            }
        }
    }
    w.0
}

pub fn decode(bytes: &[u8]) -> Result<Wire, DecodeError> {
    if bytes.first() == Some(&T_EPOCH) {
        let mut r = R(&bytes[1..]);
        let epoch = r.u64()?;
        // Epoch 0 travels as a plain core message, and an envelope never nests.
        return match decode(r.0)? {
            Wire::Core(m) if epoch > 0 => Ok(Wire::Epoch(epoch, m)),
            _ => Err(DecodeError),
        };
    }
    let mut r = R(bytes);
    let m = match r.u8()? {
        T_PROPOSE => Wire::Core(Msg::Propose(r.proposal()?)),
        T_VOTE => {
            let view = r.u64()?;
            let block = BlockId(r.hash()?);
            let root = r.hash()?;
            let voter = MemberKey(r.b32()?);
            let self_test = r.self_test()?;
            let n = r.count(MAX_HEADS)?;
            let mut heads = Vec::with_capacity(n);
            for _ in 0..n {
                heads.push(r.head()?);
            }
            let lateness = r.lateness()?;
            let sig = r.sig()?;
            Wire::Core(Msg::Vote(Vote { view, block, root, voter, self_test, heads, lateness, sig }))
        }
        T_TIMEOUT => {
            let view = r.u64()?;
            let high_qc = r.qc()?;
            let voter = MemberKey(r.b32()?);
            let n = r.count(MAX_HEADS)?;
            let mut heads = Vec::with_capacity(n);
            for _ in 0..n {
                heads.push(r.head()?);
            }
            let lateness = r.lateness()?;
            let sig = r.sig()?;
            Wire::Core(Msg::Timeout(Timeout { view, high_qc, voter, heads, lateness, sig }))
        }
        T_REPORT => {
            let verdict = r.self_test()?;
            let cut = verdict.split().ok_or(DecodeError)?;
            let voter = MemberKey(r.b32()?);
            let sig = r.sig()?;
            Wire::Core(Msg::Report(Report { cut, verdict, voter, sig }))
        }
        T_FETCH_BLOCK => Wire::Core(Msg::Fetch(BlockId(r.hash()?))),
        T_FETCH_AFTER => {
            let after = BlockId(r.hash()?);
            Wire::Core(Msg::FetchAfter { after, height: r.u64()? })
        }
        T_BLOCKS => {
            let after = BlockId(r.hash()?);
            let n = r.count(MAX_RANGE_BLOCKS)?;
            let mut chain = Vec::with_capacity(n.min(64));
            for _ in 0..n {
                chain.push(r.proposal()?);
            }
            Wire::Core(Msg::Blocks { after, chain })
        }
        T_NOT_KEPT => Wire::Core(Msg::NotKept { after: BlockId(r.hash()?) }),
        T_EPOCH_FINAL => Wire::EpochFinal { epoch: r.u64()? },
        T_FETCH_EPOCH_CERT => Wire::FetchEpochCert { epoch: r.u64()? },
        T_PROGRESS => {
            let stepped = Frame(r.u64()?);
            let n = r.count(MAX_HEADS)?;
            let mut heads = Vec::with_capacity(n);
            for _ in 0..n {
                heads.push(r.head()?);
            }
            let n = r.count(MAX_HOLDS)?;
            let mut holds = Vec::with_capacity(n);
            for _ in 0..n {
                holds.push(PackageId(r.hash()?));
            }
            Wire::Progress { stepped, heads, holds }
        }
        T_FETCH_PACKAGE => {
            let id = PackageId(r.hash()?);
            let from = r.u32()?;
            Wire::FetchPackage { id, from }
        }
        T_PACKAGE => {
            let len = r.u32()? as usize;
            let p = match SignedCommitment::decode(r.take(len)?) {
                Some((p, [])) => p,
                _ => return Err(DecodeError),
            };
            let from = r.u32()?;
            let n = r.count(MAX_FETCH)?;
            let mut intents = Vec::with_capacity(n);
            for _ in 0..n {
                let len = r.u32()? as usize;
                match SignedIntent::decode(r.take(len)?) {
                    Some((i, [])) => intents.push(i),
                    _ => return Err(DecodeError),
                }
            }
            Wire::Package { p, from, intents }
        }
        T_EPOCH_CERT => {
            let epoch = r.u64()?;
            let n = r.count(crate::epoch::MAX_CERT_BLOCKS)?;
            if n == 0 {
                return Err(DecodeError);
            }
            let mut proposals = Vec::with_capacity(n);
            for _ in 0..n {
                proposals.push(r.proposal()?);
            }
            let top = r.qc()?;
            Wire::EpochCert { epoch, proposals, top }
        }
        T_FETCH_ENTRIES => {
            let n = r.count(MAX_FETCH)?;
            let mut ids = Vec::with_capacity(n);
            for _ in 0..n {
                ids.push(EntryRef(r.hash()?));
            }
            Wire::FetchEntries(ids)
        }
        T_FETCH_RANGE => {
            let author = MemberKey(r.b32()?);
            let chain = ChainId(r.hash()?);
            let from_seq = r.u64()?;
            let count = r.u32()?;
            if count == 0 || count as usize > MAX_FETCH {
                return Err(DecodeError);
            }
            Wire::FetchRange { author, chain, from_seq, count }
        }
        T_ENTRIES => {
            let n = r.count(MAX_FETCH)?;
            let mut es = Vec::with_capacity(n);
            for _ in 0..n {
                let len = r.u32()? as usize;
                let b = r.take(len)?;
                es.push(SignedEntry::decode(b).map_err(|_| DecodeError)?);
            }
            Wire::Entries(es)
        }
        T_RELAY_FOR => {
            let author = MemberKey(r.b32()?);
            let on = match r.u8()? {
                0 => false,
                1 => true,
                _ => return Err(DecodeError),
            };
            Wire::RelayFor { author, on }
        }
        T_RELAY_REFUSED => Wire::RelayRefused { author: MemberKey(r.b32()?) },
        T_HEADS => {
            let author = MemberKey(r.b32()?);
            let next = Frame(r.u64()?);
            let n = r.count(MAX_ANN_CHAINS)?;
            let mut chains = Vec::with_capacity(n);
            for _ in 0..n {
                let c = r.head()?;
                if c.author != author {
                    return Err(DecodeError);
                }
                chains.push(c);
            }
            Wire::Heads(Heads { author, next, chains, sig: r.sig()? })
        }
        T_FRAME_SIG => Wire::FrameSig(FrameSig {
            signer: MemberKey(r.b32()?),
            frame: Frame(r.u64()?),
            digest: r.hash()?,
            root: r.hash()?,
            revision: r.u64()?,
            sig: r.sig()?,
        }),
        T_RELAYED => {
            let origin = MemberKey(r.b32()?);
            let len = r.u32()? as usize;
            if len > MAX_RELAYED {
                return Err(DecodeError);
            }
            let inner = r.take(len)?.to_vec();
            // Only a forwardable core message: a proposal, vote, timeout or report, maybe in its epoch envelope.
            let core = match decode(&inner)? {
                Wire::Core(m) | Wire::Epoch(_, m) => m,
                _ => return Err(DecodeError),
            };
            if !core.forwardable() {
                return Err(DecodeError);
            }
            Wire::Relayed { origin, inner }
        }
        _ => return Err(DecodeError),
    };
    if !r.0.is_empty() {
        return Err(DecodeError);
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::package::{Commitment, PackageIntent, SegmentId};

    fn sample_commitment() -> SignedCommitment {
        let segment = SegmentId {
            author: MemberKey([2; 32]),
            line: LineId(Hash::of("l", b"")),
            base: CutRef { line: LineId(Hash::of("l", b"")), height: 4, frame: Frame(60) },
            generation: 1,
            pred: None,
        };
        let p = Commitment { segment, head: None, count: 1, top: Frame(70), intents: Hash::of("i", b"") };
        SignedCommitment { p, sig: Signature([3; 64]) }
    }

    fn sample_intent() -> SignedIntent {
        SignedIntent {
            intent: PackageIntent {
                segment: sample_commitment().p.segment.hash(),
                seq: 0,
                stamp: Frame(70),
                class: pe_seams::Class::Input,
                payload: bytes::Bytes::from_static(b"act"),
            },
            sig: Signature([4; 64]),
        }
    }

    fn start_awaiting(n: usize) -> crate::epoch::EpochStart {
        crate::epoch::EpochStart {
            epoch: 1,
            chain: Vec::new(),
            members: vec![MemberKey([1; 32])],
            gov: pe_seams::GovState::genesis([(MemberKey([1; 32]), 0)]),
            heads: Vec::new(),
            final_high: Vec::new(),
            awaiting: (0..n).map(|i| MemberKey(Hash::of("k", &(i as u64).to_le_bytes()).0)).collect(),
            non_voters: Vec::new(),
            checkpoints: vec![(0, Frame(0), 0), (4, Frame(60), 900)],
            total: 900,
            merged: vec![(PackageId(Hash::of("p", b"")), Hash::of("s", b""), Frame(60))],
            landings: start_landings(),
            admitted: Vec::new(),
        }
    }

    /// A landing state with one grid cut signed by two keys, an equivocator and a differing run (start v5). Its age
    /// is 0, as a decoded record's is (the joiner sets its own).
    fn start_landings() -> crate::ready::Landings {
        use pe_seams::agree::CutRef;
        let line = pe_seams::LineId::origin();
        let at = |h: u64| CutRef { line, height: h, frame: Frame(h * 60) };
        let mut l = crate::ready::Landings::new(0);
        l.on_cut(&at(1), Frame(0), 60);
        l.accept(
            PackageId(Hash::of("p", b"")),
            at(1),
            vec![MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32])],
        );
        l.on_cut(&at(2), Frame(60), 60);
        let mut l = crate::ready::Landings::restore(5, l.g, l.grid.clone(), l.queue.clone(), 0);
        l.on_cut(&at(3), Frame(120), 60);
        let r = |root: u8| pe_seams::package::ReadyPayload {
            package: PackageId(Hash::of("p", b"")),
            x: at(2),
            root: Hash([root; 32]),
        };
        let voters = [MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32])];
        l.ready(MemberKey([1; 32]), &r(7), &at(3), &voters).unwrap();
        l.ready(MemberKey([2; 32]), &r(7), &at(3), &voters).unwrap();
        l.ready(MemberKey([3; 32]), &r(7), &at(3), &voters).unwrap();
        assert!(l.ready(MemberKey([3; 32]), &r(8), &at(3), &voters).is_err());
        l.queue[0].run.push(at(1));
        crate::ready::Landings::restore(0, l.g, l.grid.clone(), l.queue.clone(), 2)
    }

    #[test]
    fn a_start_record_keeps_the_landing_state() {
        let s = start_awaiting(0);
        let got = decode_start(&encode_start(&s)).unwrap();
        assert_eq!(got.landings, s.landings);
        let p = &got.landings.queue[0];
        assert_eq!(p.sigs.values().next().map(|k| k.len()), Some(2), "the equivocator's signature is gone");
        assert_eq!(p.equivocators.len(), 1);
        assert_eq!(p.by_key.len(), 2, "rebuilt from the signatures");
    }

    #[test]
    fn a_start_record_keeps_its_non_voters_and_refuses_a_bad_set() {
        let (a, b, c) = (MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32]));
        let mut s = start_awaiting(0);
        s.members = vec![a, b, c];
        s.non_voters = vec![b, c];
        assert_eq!(decode_start(&encode_start(&s)).unwrap().non_voters, vec![b, c]);
        // Unsorted, not a member, or no voter left.
        for bad in [vec![c, b], vec![MemberKey([9; 32])], vec![a, b, c]] {
            s.non_voters = bad;
            assert_eq!(decode_start(&encode_start(&s)), Err(DecodeError));
        }
    }

    /// Start v6: each member's latest admission frame round-trips; an unsorted set or a non-member is refused.
    #[test]
    fn a_start_record_keeps_its_admissions_and_refuses_a_bad_set() {
        let (a, b, c) = (MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32]));
        let mut s = start_awaiting(0);
        s.members = vec![a, b, c];
        let good = vec![(b, Frame(60)), (c, Frame(120))];
        s.admitted = good.clone();
        assert_eq!(decode_start(&encode_start(&s)).unwrap().admitted, good);
        for bad in [vec![good[1], good[0]], vec![(MemberKey([9; 32]), Frame(60))]] {
            s.admitted = bad;
            assert_eq!(decode_start(&encode_start(&s)), Err(DecodeError));
        }
    }

    #[test]
    fn a_start_record_round_trips_at_the_awaiting_cap() {
        let s = start_awaiting(MAX_SIGNERS);
        assert_eq!(decode_start(&encode_start(&s)).unwrap().awaiting, s.awaiting);
    }

    /// @design-reviewer's L3 on 544655cf: a start record decode_start would refuse is never encoded.
    #[test]
    #[should_panic(expected = "over MAX_SIGNERS")]
    fn a_start_record_over_the_awaiting_cap_is_never_encoded() {
        encode_start(&start_awaiting(MAX_SIGNERS + 1));
    }

    fn sample() -> Vec<Wire> {
        let line = LineId::origin();
        let h = |s: &[u8]| Hash::of("t", s);
        let cut = Cut {
            at: CutRef { line, height: 3, frame: Frame(77) },
            heads: vec![ChainHead {
                chain: ChainId(h(b"c")),
                author: MemberKey([4; 32]),
                seq: 9,
                entry: EntryRef(h(b"e")),
            }],
        };
        let qc = Qc {
            block: BlockId(h(b"b")),
            view: 5,
            root: h(b"r"),
            votes: vec![(MemberKey([1; 32]), Signature([7; 64]))],
        };
        let tc = Tc { view: 6, timeouts: vec![(MemberKey([2; 32]), 5, Signature([8; 64]))] };
        let block = Block { view: 7, parent: BlockId(h(b"b")), proposer: MemberKey([3; 32]), cut };
        let mut v = vec![
            Wire::Core(Msg::Propose(Proposal {
                block: block.clone(),
                parent_qc: qc.clone(),
                tc: Some(tc.clone()),
                sig: Signature([9; 64]),
            })),
            Wire::Core(Msg::Propose(Proposal {
                block: block.clone(),
                parent_qc: qc.clone(),
                tc: None,
                sig: Signature([9; 64]),
            })),
            Wire::FetchEpochCert { epoch: 2 },
            Wire::EpochCert {
                epoch: 2,
                proposals: vec![
                    Proposal {
                        block: block.clone(),
                        parent_qc: qc.clone(),
                        tc: Some(tc.clone()),
                        sig: Signature([9; 64]),
                    },
                    Proposal { block, parent_qc: qc.clone(), tc: None, sig: Signature([4; 64]) },
                ],
                top: qc.clone(),
            },
            Wire::Core(Msg::Vote(Vote {
                view: 7,
                block: BlockId(h(b"x")),
                root: h(b"r"),
                voter: MemberKey([5; 32]),
                self_test: SelfTest::Passed { split: CutRef { line: LineId(h(b"l")), height: 3, frame: Frame(70) } },
                heads: vec![ChainHead {
                    chain: ChainId(h(b"c")),
                    author: MemberKey([4; 32]),
                    seq: 2,
                    entry: EntryRef(h(b"z")),
                }],
                lateness: vec![Lateness { author: MemberKey([4; 32]), chain: ChainId(h(b"c")), frames: 144, seq: 2 }],
                sig: Signature([1; 64]),
            })),
            Wire::Core(Msg::Report(Report {
                cut: CutRef { line: LineId(h(b"l")), height: 3, frame: Frame(70) },
                verdict: SelfTest::Failed { split: CutRef { line: LineId(h(b"l")), height: 3, frame: Frame(70) } },
                voter: MemberKey([6; 32]),
                sig: Signature([2; 64]),
            })),
            Wire::Core(Msg::Timeout(Timeout {
                view: 8,
                high_qc: qc,
                voter: MemberKey([6; 32]),
                heads: vec![ChainHead {
                    chain: ChainId(h(b"d")),
                    author: MemberKey([4; 32]),
                    seq: 9,
                    entry: EntryRef(h(b"y")),
                }],
                lateness: vec![Lateness { author: MemberKey([4; 32]), chain: ChainId(h(b"d")), frames: -3, seq: 9 }],
                sig: Signature([2; 64]),
            })),
            Wire::Core(Msg::Fetch(BlockId(h(b"f")))),
            Wire::Epoch(3, Msg::Fetch(BlockId(h(b"g")))),
            Wire::EpochFinal { epoch: 4 },
            Wire::Progress {
                stepped: Frame(1234),
                heads: vec![ChainHead {
                    chain: ChainId(h(b"c")),
                    author: MemberKey([5; 32]),
                    seq: 9,
                    entry: EntryRef(h(b"e")),
                }],
                holds: vec![PackageId(h(b"p"))],
            },
            Wire::Heads(Heads {
                author: MemberKey([5; 32]),
                next: Frame(77),
                chains: vec![ChainHead {
                    chain: ChainId(h(b"c")),
                    author: MemberKey([5; 32]),
                    seq: 9,
                    entry: EntryRef(h(b"e")),
                }],
                sig: Signature([3; 64]),
            }),
            Wire::FrameSig(FrameSig {
                signer: MemberKey([6; 32]),
                frame: Frame(240),
                digest: h(b"d"),
                root: h(b"r"),
                revision: (2 << 32) | 7,
                sig: Signature([4; 64]),
            }),
            Wire::FetchPackage { id: PackageId(h(b"p")), from: 3 },
            Wire::Package { p: sample_commitment(), from: 0, intents: vec![sample_intent()] },
            Wire::Package { p: sample_commitment(), from: 5, intents: Vec::new() },
            Wire::FetchEntries(vec![EntryRef(h(b"1")), EntryRef(h(b"2"))]),
            Wire::Entries(Vec::new()),
            Wire::FetchRange { author: MemberKey([3; 32]), chain: ChainId(h(b"c")), from_seq: 7, count: 12 },
            Wire::RelayFor { author: MemberKey([3; 32]), on: true },
            Wire::RelayFor { author: MemberKey([4; 32]), on: false },
            Wire::RelayRefused { author: MemberKey([5; 32]) },
        ];
        // A relayed vote and a relayed proposal of a later epoch (scale fix 5.1).
        let vote = v.iter().find(|w| matches!(w, Wire::Core(Msg::Vote(_)))).cloned().unwrap();
        let prop = match v.iter().find(|w| matches!(w, Wire::Core(Msg::Propose(_)))).cloned().unwrap() {
            Wire::Core(m) => Wire::Epoch(2, m),
            _ => unreachable!(),
        };
        for inner in [vote, prop] {
            v.push(Wire::Relayed { origin: MemberKey([6; 32]), inner: encode(&inner) });
        }
        v
    }

    #[test]
    fn every_message_round_trips() {
        for m in sample() {
            assert_eq!(decode(&encode(&m)), Ok(m));
        }
    }

    #[test]
    fn truncated_or_padded_bytes_are_refused_without_panic() {
        for m in sample() {
            let b = encode(&m);
            for n in 0..b.len() {
                assert_eq!(decode(&b[..n]), Err(DecodeError));
            }
            let mut long = b.clone();
            long.push(0);
            assert_eq!(decode(&long), Err(DecodeError));
        }
        // A count beyond the limit is refused before anything is allocated.
        let mut b = vec![T_FETCH_ENTRIES];
        b.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode(&b), Err(DecodeError));
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        let mut x = 0x1234_5678_9abc_def0u64;
        for len in 0..400 {
            let mut b = Vec::with_capacity(len);
            for _ in 0..len {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                b.push(x as u8);
            }
            if let Some(t) = b.first_mut() {
                *t = (len % 7) as u8;
            }
            let _ = decode(&b);
        }
    }
}
