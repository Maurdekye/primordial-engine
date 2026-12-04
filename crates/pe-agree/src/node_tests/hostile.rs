//! A hostile member (M2 S1 hardening, @item:primordial-engine/m2-s1-s3-agreement-at-3-8-players-open-internet-h):
//! no member's bytes can abort an honest replica, and within the fault model (t = floor((n-1)/3)) the honest members
//! still agree and stay live. The pe-agree analogue of the review's probe-d1, which made pe-session confirm an entry
//! that the chain's order later voided and then abort.
//!
//! The hostile member runs an honest node, but a share of what it sends is altered on the way out: bytes flipped,
//! cut or padded; or decoded, a field set to an edge value (0, `u64::MAX`, off by one, random) and signed again with
//! its own key, so the alteration passes the signature check and reaches the rules behind it. It also signs entries
//! of its own: governance payloads it has no right to (it is not an admin), malformed ones, forks, gaps filled late,
//! stamps at the edges and payloads at the size limit.

use super::*;
use crate::codec::{Wire, decode, encode};
use crate::core::{BlockId, Msg, Qc, epoch_domain, propose_bytes, report_bytes, timeout_bytes, vote_bytes};
use pe_seams::agree::{ChainHead, Outgoing};
use pe_seams::package::PackageId;
use pe_seams::{
    Admit, ChainId, Entry, GovState, LEAVE, MAX_PAYLOAD, ROLE_ADMIN, Remove, RemoveReason, SignedEntry, Signer,
};

/// The hostile member's own crafted chain: entries it signs outside its node, and those it holds back to fill a gap
/// late.
pub(super) struct Hostile {
    pub(super) who: usize,
    /// Per mille of its outgoing messages altered.
    pub(super) rate: u64,
    builder: EntryBuilder,
    held: Vec<SignedEntry>,
    /// When it last crafted (ns): at most every 50 ms. Whether it has sent its payloads at the size limit (once).
    last_craft: i64,
    sent_large: bool,
    /// Errors honest members returned for its bytes (expected: they are faults, never panics).
    pub(super) refused: usize,
    pub(super) altered: usize,
    pub(super) crafted: usize,
    /// Which attacks it makes (diagnosis): bits 0-6 the crafted kinds, bit 7 altering its own messages.
    pub(super) kinds: u32,
    /// The targeted lateness attack, instead of the rest: every `.2` ms it signs one entry of its own stamped `.1`
    /// frames before the present and sends it to the members in `.0` only.
    pub(super) late_to: Option<(Vec<usize>, u64, i64)>,
    /// With `late_to`: it sends only for the first `.0` ms of every `.0 + .1` ms (v0.1.4, @engine-architect's attacker
    /// that pauses for a hold bucket to refill).
    pub(super) late_duty: Option<(i64, i64)>,
    /// With `late_duty`: its cycle starts this many ms later (two attackers taking turns).
    pub(super) late_phase: i64,
    /// With `late_to`: its stamps advance at 1/`.0` of real time from where they start (@fable-reviewer's slow-stamp
    /// attacker), and the stamp they started from.
    pub(super) late_slow: Option<u64>,
    late_s0: Option<u64>,
}

impl Hostile {
    pub(super) fn new(keys: &TestKeys, who: usize, rate: u64) -> Hostile {
        Hostile {
            who,
            rate,
            builder: EntryBuilder::new(keys, who),
            held: Vec::new(),
            last_craft: i64::MIN / 2,
            sent_large: false,
            refused: 0,
            altered: 0,
            crafted: 0,
            kinds: u32::MAX,
            late_to: None,
            late_duty: None,
            late_phase: 0,
            late_slow: None,
            late_s0: None,
        }
    }
}

impl Sim {
    fn wild(&mut self, v: u64) -> u64 {
        match self.rng.next() % 8 {
            0 => 0,
            1 => u64::MAX,
            2 => u64::MAX - 1,
            3 => v.wrapping_add(1),
            4 => v.wrapping_sub(1),
            5 => v.wrapping_add(self.rng.next() % 100_000),
            6 => 1 << 63,
            _ => self.rng.next(),
        }
    }

    fn wild_i(&mut self, v: i64) -> i64 {
        match self.rng.next() % 6 {
            0 => i64::MIN,
            1 => i64::MAX,
            2 => v.wrapping_neg(),
            3 => v.wrapping_add(1),
            4 => 0,
            _ => self.rng.next() as i64,
        }
    }

    fn hash(&mut self) -> Hash {
        let mut h = [0u8; 32];
        for c in h.chunks_mut(8) {
            c.copy_from_slice(&self.rng.next().to_le_bytes());
        }
        Hash(h)
    }

    /// A member's key, a stranger's, or the hostile member's own.
    fn some_key(&mut self) -> MemberKey {
        let n = self.nodes.len() as u64;
        match self.rng.next() % (n + 1) {
            k if k < n => self.keys.key(k as usize),
            _ => MemberKey(self.hash().0),
        }
    }

    fn twist_heads(&mut self, mut heads: Vec<ChainHead>) -> Vec<ChainHead> {
        match self.rng.next() % 6 {
            0 => heads.clear(),
            1 if !heads.is_empty() => {
                let h = heads[0];
                heads.extend(std::iter::repeat_n(h, 3));
            }
            2 => heads.reverse(),
            3 => {
                let line = self.base.line;
                let author = self.some_key();
                let chain = if self.rng.next().is_multiple_of(2) {
                    ChainId::new(line, author, self.hash().0)
                } else {
                    ChainId(self.hash())
                };
                heads.push(ChainHead { chain, author, seq: self.wild(1), entry: EntryRef(self.hash()) });
            }
            _ => {
                if let Some(k) = (!heads.is_empty()).then(|| (self.rng.next() % heads.len() as u64) as usize) {
                    match self.rng.next() % 3 {
                        0 => heads[k].seq = self.wild(heads[k].seq),
                        1 => heads[k].entry = EntryRef(self.hash()),
                        _ => heads[k].author = self.some_key(),
                    }
                }
            }
        }
        heads
    }

    fn twist_cut(&mut self, mut cut: Cut) -> Cut {
        match self.rng.next() % 4 {
            0 => cut.at.frame = Frame(self.wild(cut.at.frame.0)),
            1 => cut.at.height = self.wild(cut.at.height),
            2 => cut.at.line = LineId(self.hash()),
            _ => cut.heads = self.twist_heads(cut.heads),
        }
        cut
    }

    fn twist_qc(&mut self, mut qc: Qc) -> Qc {
        match self.rng.next() % 5 {
            0 => qc.view = self.wild(qc.view),
            1 => qc.block = BlockId(self.hash()),
            2 => qc.root = self.hash(),
            3 => {
                if let Some(v) = qc.votes.first().cloned() {
                    qc.votes.push(v);
                }
            }
            _ => {
                qc.votes.pop();
            }
        }
        qc
    }

    fn twist_selftest(&mut self, at: CutRef) -> SelfTest {
        match self.rng.next() % 3 {
            0 => SelfTest::NotRun,
            1 => SelfTest::Passed { split: at },
            _ => SelfTest::Failed { split: at },
        }
    }

    fn sign_as(&self, i: usize, msg: &[u8]) -> pe_seams::Signature {
        self.keys.signer(i).sign(msg)
    }

    fn twist_msg(&mut self, i: usize, epoch: u64, m: Msg) -> Msg {
        let dom = epoch_domain(self.base.line, epoch);
        match m {
            Msg::Vote(mut v) => {
                match self.rng.next() % 6 {
                    0 => v.view = self.wild(v.view),
                    1 => v.block = BlockId(self.hash()),
                    2 => v.root = self.hash(),
                    3 => v.heads = self.twist_heads(v.heads),
                    4 => {
                        if let Some(l) = v.lateness.first_mut().map(|l| l.frames) {
                            let x = self.wild_i(l);
                            v.lateness[0].frames = x;
                        } else {
                            let author = self.some_key();
                            v.lateness.push(crate::core::Lateness {
                                author,
                                chain: ChainId(self.hash()),
                                frames: self.wild_i(0),
                                seq: self.wild(0),
                            });
                        }
                    }
                    _ => {
                        let at = CutRef { line: self.base.line, height: self.wild(1), frame: Frame(self.wild(1)) };
                        v.self_test = self.twist_selftest(at);
                    }
                }
                v.sig = self.sign_as(i, &vote_bytes(dom, v.view, v.block, v.root));
                Msg::Vote(v)
            }
            Msg::Timeout(mut t) => {
                match self.rng.next() % 3 {
                    0 => t.view = self.wild(t.view),
                    1 => t.high_qc = self.twist_qc(t.high_qc),
                    _ => t.heads = self.twist_heads(t.heads),
                }
                t.sig = self.sign_as(i, &timeout_bytes(dom, t.view, t.high_qc.view));
                Msg::Timeout(t)
            }
            Msg::Propose(mut p) => {
                match self.rng.next() % 5 {
                    0 => p.block.view = self.wild(p.block.view),
                    1 => p.block.parent = BlockId(self.hash()),
                    2 => p.parent_qc = self.twist_qc(p.parent_qc),
                    3 => {
                        if let Some(tc) = p.tc.as_mut() {
                            tc.view = self.rng.next() % (tc.view.saturating_add(3));
                        } else {
                            p.block.cut = self.twist_cut(p.block.cut);
                        }
                    }
                    _ => p.block.cut = self.twist_cut(p.block.cut),
                }
                p.sig = self.sign_as(i, &propose_bytes(dom, p.block.id()));
                Msg::Propose(p)
            }
            Msg::Fetch(_) => Msg::Fetch(BlockId(self.hash())),
            Msg::FetchAfter { after, height } => match self.rng.next() % 2 {
                0 => Msg::FetchAfter { after: BlockId(self.hash()), height },
                _ => Msg::FetchAfter { after, height: self.wild(height) },
            },
            Msg::Blocks { after, mut chain } => {
                // A holder answering a chain that doesn't link, isn't from `after`, or is cut short.
                match self.rng.next() % 3 {
                    0 => Msg::Blocks { after: BlockId(self.hash()), chain },
                    1 => {
                        if let Some(p) = chain.last_mut() {
                            p.block.parent = BlockId(self.hash());
                        }
                        Msg::Blocks { after, chain }
                    }
                    _ => {
                        chain.truncate(1);
                        Msg::Blocks { after, chain }
                    }
                }
            }
            Msg::NotKept { .. } => Msg::NotKept { after: BlockId(self.hash()) },
            Msg::Report(mut r) => {
                match self.rng.next() % 2 {
                    0 => r.cut.frame = Frame(self.wild(r.cut.frame.0)),
                    _ => r.verdict = self.twist_selftest(r.cut),
                }
                r.sig = self.sign_as(i, &report_bytes(r.cut, r.verdict));
                Msg::Report(r)
            }
        }
    }

    fn twist_entry(&mut self, i: usize, e: &SignedEntry) -> SignedEntry {
        let mut x: Entry = e.entry.clone();
        match self.rng.next() % 7 {
            0 => x.stamp = Frame(self.wild(x.stamp.0)),
            1 => x.seq = self.wild(x.seq),
            2 => x.prev = if self.rng.next().is_multiple_of(2) { None } else { Some(EntryRef(self.hash())) },
            3 => x.nonce = Some(self.hash().0),
            4 => x.class = Class::Protocol,
            5 => x.payload = self.gov_payload(),
            _ => x.domain = pe_seams::DomainId(self.wild(x.domain.0)),
        }
        if x.author == self.keys.key(i) { self.builders[i].sign(x) } else { SignedEntry { entry: x, sig: e.sig } }
    }

    /// A governance payload the hostile member has no right to sign, or a malformed one.
    fn gov_payload(&mut self) -> Bytes {
        let key = self.some_key();
        match self.rng.next() % 9 {
            0 => Remove { key, reason: RemoveReason::Admin }.encode(),
            1 => Remove { key, reason: RemoveReason::Silent }.encode(),
            2 => Remove { key, reason: RemoveReason::Departed }.encode(),
            3 => Admit::new(key, ROLE_ADMIN).encode(),
            4 => Admit { key, role: u32::MAX, request: Bytes::from(vec![7; 300]), vouches: vec![Bytes::new(); 40] }
                .encode(),
            5 => {
                // A truncated `Remove` or `Admit`.
                let full = if self.rng.next().is_multiple_of(2) {
                    Remove { key, reason: RemoveReason::Admin }.encode()
                } else {
                    Admit::new(key, 0).encode()
                };
                let n = (self.rng.next() % full.len() as u64) as usize;
                full.slice(..n)
            }
            6 => {
                let mut p = LEAVE.to_vec();
                p.push(0);
                Bytes::from(p)
            }
            7 => Bytes::from(GovState::genesis([(key, ROLE_ADMIN)]).encode()),
            _ => Bytes::from(vec![0xff; (self.rng.next() % 64) as usize]),
        }
    }

    fn twist_wire(&mut self, i: usize, w: Wire) -> Wire {
        match w {
            Wire::Core(m) => match self.rng.next() % 8 {
                0 => {
                    let e = self.wild(1);
                    Wire::Epoch(e, m)
                }
                _ => Wire::Core(self.twist_msg(i, 0, m)),
            },
            Wire::Epoch(e, m) => match self.rng.next() % 6 {
                0 => Wire::Epoch(self.wild(e), m),
                1 => Wire::Core(m),
                _ => Wire::Epoch(e, self.twist_msg(i, e, m)),
            },
            Wire::EpochFinal { epoch } => Wire::EpochFinal { epoch: self.wild(epoch) },
            Wire::FetchEntries(mut v) => {
                match self.rng.next() % 3 {
                    0 => {
                        let r = v.first().copied().unwrap_or(EntryRef(self.hash()));
                        v.extend(std::iter::repeat_n(r, 500));
                    }
                    1 => v.extend((0..50).map(|_| EntryRef(self.hash()))),
                    _ => v.clear(),
                }
                Wire::FetchEntries(v)
            }
            Wire::Entries(v) => {
                let v = v.iter().map(|e| self.twist_entry(i, e)).collect();
                Wire::Entries(v)
            }
            Wire::FetchRange { author, chain, from_seq, count } => match self.rng.next() % 4 {
                0 => Wire::FetchRange { author: self.some_key(), chain, from_seq, count },
                1 => Wire::FetchRange { author, chain: ChainId(self.hash()), from_seq, count },
                2 => Wire::FetchRange { author, chain, from_seq: self.wild(from_seq), count },
                _ => Wire::FetchRange { author, chain, from_seq, count: self.wild(count as u64) as u32 },
            },
            Wire::FetchEpochCert { epoch } => Wire::FetchEpochCert { epoch: self.wild(epoch) },
            Wire::EpochCert { epoch, mut proposals, top } => match self.rng.next() % 4 {
                0 => Wire::EpochCert { epoch: self.wild(epoch), proposals, top },
                1 => {
                    proposals.pop();
                    Wire::EpochCert { epoch, proposals, top }
                }
                2 => {
                    proposals.reverse();
                    Wire::EpochCert { epoch, proposals, top }
                }
                _ => {
                    let top = self.twist_qc(top);
                    Wire::EpochCert { epoch, proposals, top }
                }
            },
            // (v0.1.3 P2-3) A wild next-stamp frame or wild heads under the old signature, or a stale one again.
            Wire::Heads(mut h) => match self.rng.next() % 3 {
                0 => {
                    h.next = Frame(self.wild(h.next.0));
                    Wire::Heads(h)
                }
                1 => {
                    h.chains = self.twist_heads(h.chains);
                    Wire::Heads(h)
                }
                _ => Wire::Heads(h),
            },
            // (M2 F1) Frames off the grid or far away, a stranger's signer, another root under the same revision.
            Wire::FrameSig(mut f) => match self.rng.next() % 4 {
                0 => {
                    f.frame = Frame(self.wild(f.frame.0));
                    Wire::FrameSig(f)
                }
                1 => {
                    f.signer = self.some_key();
                    Wire::FrameSig(f)
                }
                2 => {
                    f.root = self.hash();
                    Wire::FrameSig(f)
                }
                _ => Wire::FrameSig(f),
            },
            Wire::Progress { stepped, heads, mut holds } => match self.rng.next() % 4 {
                0 => Wire::Progress { stepped: Frame(self.wild(stepped.0)), heads, holds },
                1 => {
                    let heads = self.twist_heads(heads);
                    Wire::Progress { stepped, heads, holds }
                }
                // Holder hints (S3 v1.17) for packages that don't exist, and repeats.
                2 => {
                    let n = 1 + self.rng.next() % 64;
                    for _ in 0..n {
                        holds.push(PackageId(self.hash()));
                    }
                    Wire::Progress { stepped, heads, holds }
                }
                _ => {
                    if let Some(&h) = holds.first() {
                        holds.extend(std::iter::repeat_n(h, 16));
                    }
                    Wire::Progress { stepped, heads, holds }
                }
            },
            Wire::FetchPackage { id, from } => match self.rng.next() % 2 {
                0 => Wire::FetchPackage { id, from: self.wild(from as u64) as u32 },
                _ => Wire::FetchPackage { id: PackageId(self.hash()), from },
            },
            Wire::Package { p, from, mut intents } => match self.rng.next() % 3 {
                0 => Wire::Package { p, from: self.wild(from as u64) as u32, intents },
                1 => {
                    intents.pop();
                    Wire::Package { p, from, intents }
                }
                _ => {
                    intents.reverse();
                    Wire::Package { p, from, intents }
                }
            },
            // Scale fix 5.1's relay requests and relayed messages: passed on unchanged (the relay is off here).
            w @ (Wire::RelayFor { .. } | Wire::RelayRefused { .. } | Wire::Relayed { .. }) => w,
        }
    }

    fn twist_bytes(&mut self, i: usize, b: &[u8]) -> Bytes {
        let mut v = b.to_vec();
        match self.rng.next() % 10 {
            0 if !v.is_empty() => {
                let k = (self.rng.next() % v.len() as u64) as usize;
                v[k] ^= 1 << (self.rng.next() % 8);
            }
            1 => v.truncate((self.rng.next() % (v.len() as u64 + 1)) as usize),
            2 => v.extend((0..self.rng.next() % 40).map(|x| x as u8)),
            _ => match decode(b) {
                Ok(w) => v = encode(&self.twist_wire(i, w)),
                Err(_) => v.push(0),
            },
        }
        Bytes::from(v)
    }

    /// An entry the hostile member crafts on its own chain: a governance payload, a fork, a gap filled late, a stamp
    /// at an edge or a payload at the size limit.
    fn craft(&mut self, i: usize) -> Vec<SignedEntry> {
        let present = self.clock.frame_at(HostTime(self.now)).map_or(0, |f| f.0);
        let Some(mut h) = self.hostile.take() else { return Vec::new() };
        if self.now - h.last_craft < 50 * MS {
            self.hostile = Some(h);
            return Vec::new();
        }
        if let Some((_, back, every_ms)) = h.late_to.clone() {
            if self.now - h.last_craft < every_ms * MS {
                self.hostile = Some(h);
                return Vec::new();
            }
            if let Some((on, off)) = h.late_duty
                && (self.now / MS - h.late_phase).rem_euclid(on + off) >= on
            {
                self.hostile = Some(h);
                return Vec::new();
            }
            h.last_craft = self.now;
            let base = present.saturating_sub(back);
            let stamp = match h.late_slow {
                Some(d) => {
                    let s0 = *h.late_s0.get_or_insert(base);
                    s0 + base.saturating_sub(s0) / d.max(1)
                }
                None => base,
            };
            let e = h.builder.next(Class::Input, Frame(stamp), Bytes::from_static(b"late"));
            h.crafted += 1;
            self.hostile = Some(h);
            return vec![e];
        }
        h.last_craft = self.now;
        let mut out = Vec::new();
        let kind = self.rng.next() % 7;
        if h.kinds & (1 << kind) == 0 {
            self.hostile = Some(h);
            return Vec::new();
        }
        match kind {
            0 => {
                let p = self.gov_payload();
                out.push(h.builder.next(Class::Protocol, Frame(present + 2), p));
            }
            1 => {
                // A fork: two entries at the same place in the chain.
                let mut fork = h.builder.clone();
                out.push(h.builder.next(Class::Input, Frame(present + 2), Bytes::from_static(b"a")));
                out.push(fork.next(Class::Input, Frame(present + 2), Bytes::from_static(b"b")));
            }
            2 => {
                // A gap: the next entry is held back and sent later, after the one past it (probe-d1's shape: the
                // held one is back-stamped, so it voids what follows once it arrives).
                let first = h.builder.next(Class::Input, Frame(present + 40), Bytes::from_static(b"held"));
                h.held.push(first);
                out.push(h.builder.next(Class::Input, Frame(present + 2), Bytes::from_static(b"past the gap")));
            }
            3 => out.append(&mut h.held),
            4 => {
                let stamp = match self.rng.next() % 4 {
                    0 => 0,
                    1 => u64::MAX,
                    2 => present + 100_000,
                    _ => present.saturating_sub(600),
                };
                out.push(h.builder.next(Class::Edit, Frame(stamp), Bytes::from_static(b"edge")));
            }
            5 if !h.sent_large => {
                h.sent_large = true;
                for n in [MAX_PAYLOAD, MAX_PAYLOAD + 1] {
                    out.push(h.builder.next(Class::Edit, Frame(present + 2), Bytes::from(vec![3; n])));
                }
            }
            _ => {
                let e = h.builder.next(Class::Input, Frame(present + 2), Bytes::from_static(b"plain"));
                out.push(e);
            }
        }
        h.crafted += out.len();
        self.hostile = Some(h);
        let _ = i;
        out
    }

    /// The hostile member's outgoing messages, altered and padded with what it crafts (`deliver_out`'s hook).
    pub(super) fn corrupt_out(&mut self, i: usize, out: Vec<Outgoing>) -> Vec<Outgoing> {
        let rate = self.hostile.as_ref().map_or(0, |h| if h.kinds & (1 << 7) != 0 { h.rate } else { 0 });
        let mut v = Vec::with_capacity(out.len() + 4);
        let mut altered = 0;
        for o in out {
            if self.rng.next() % 1000 >= rate {
                v.push(o);
                continue;
            }
            altered += 1;
            let bytes = self.twist_bytes(i, &o.bytes);
            v.push(Outgoing { to: o.to, lane: o.lane, bytes });
            // Sometimes the real one goes too: two versions of one message.
            if self.rng.next().is_multiple_of(3) {
                v.push(o);
            }
        }
        {
            let crafted = self.craft(i);
            if !crafted.is_empty() {
                let bytes = Bytes::from(encode(&Wire::Entries(crafted)));
                let only = self.hostile.as_ref().and_then(|h| h.late_to.as_ref().map(|t| t.0.clone()));
                for j in (0..self.nodes.len()).filter(|&j| j != i && only.as_ref().is_none_or(|t| t.contains(&j))) {
                    v.push(Outgoing { to: self.keys.key(j), lane: Lane::Action, bytes: bytes.clone() });
                }
            }
        }
        if let Some(h) = self.hostile.as_mut() {
            h.altered += altered;
        }
        v
    }

    /// The final log the given members report agrees, frame by frame, below their lowest final frame: each one's log
    /// of the lowest member's final cut (`entries_at` also serves pending entries, which members may hold differently).
    fn assert_same_final_log_of(&self, who: &[usize]) -> usize {
        let lowest = *who.iter().min_by_key(|&&i| self.final_frame(i)).unwrap();
        let Some(cut) = self.nodes[lowest].final_cut().map(|c| c.cut.clone()) else { return 0 };
        let low = cut.at.frame;
        let mut count = 0;
        for f in 0..low.0 {
            let ids = |i: usize| {
                self.nodes[i].entries_for_cut(&cut, Frame(f)).map(|v| v.iter().map(|e| e.id()).collect::<Vec<_>>())
            };
            let a = ids(who[0]);
            for &i in &who[1..] {
                assert_eq!(a, ids(i), "members {} and {i} differ at frame {f}", who[0]);
            }
            count += a.map_or(0, |v| v.len());
        }
        count
    }
}

/// A sim of n members where member `h` is hostile at `rate` per mille, and is not an admin.
fn hostile_sim(n: u32, seed: u64, h: usize, rate: u64) -> Sim {
    hostile_sim_with(n, seed, h, rate, |_| {})
}

/// [`hostile_sim`] with each member's config changed by `f` as well.
fn hostile_sim_with(n: u32, seed: u64, h: usize, rate: u64, f: impl Fn(&mut NodeConfig)) -> Sim {
    let keys = TestKeys::new(seed, n);
    let hk = keys.key(h);
    let mut s = Sim::with(n, seed, |c| {
        c.genesis_gov = GovState::genesis(c.members.iter().map(|m| (*m, if *m == hk { 0 } else { ROLE_ADMIN })));
        f(c);
    });
    s.drive_protocol = true;
    s.hostile = Some(Hostile::new(&s.keys, h, rate));
    s
}

fn honest(n: u32, h: usize) -> Vec<usize> {
    (0..n as usize).filter(|&i| i != h).collect()
}

/// Within the fault model: one hostile member at n = 4 and 7. The honest members agree, finalize past 6 s of frames
/// within 30 s, and none of their own entries is voided. Under one hostile member, finality can stand still for 12 s
/// or more (pe-agree-one-hostile-member-at-n-4-can-stall-the; about 4% of seeds are under 6 s of frames at 8 s, on
/// main as on any change that shifts the message count), so the progress bar here is an interim one: a regression in
/// progress shows in [`hostile_progress_over_160_seeds`], not in these six seeds.
#[test]
fn a_hostile_member_cannot_abort_split_or_stall_the_honest_members() {
    for (n, seeds) in [(4u32, 1..=4u64), (7, 1..=2)] {
        for seed in seeds {
            let h = (seed as usize) % n as usize;
            let mut s = hostile_sim(n, seed, h, 300);
            let who = honest(n, h);
            let low = |s: &Sim| who.iter().map(|&i| s.final_frame(i)).min().unwrap();
            // 8 s, then a second at a time up to 30 s until the honest members are final past 6 s of frames.
            let mut until = 8_000;
            s.run(until);
            while low(&s).0 < 60 * 6 && until < 30_000 {
                until += 1_000;
                s.run(until);
            }
            let count = s.assert_same_final_log_of(&who);
            let low = low(&s);
            let hs = s.hostile.as_ref().unwrap();
            println!(
                "n {n} seed {seed} hostile {h}: final frame {low:?} at {until} ms, {count} final entries; altered {} crafted {} \
                 refused {}",
                hs.altered, hs.crafted, hs.refused
            );
            assert!(hs.altered > 100 && hs.refused > 0, "the hostile member hardly acted");
            assert!(low.0 >= 60 * 6, "n {n} seed {seed}: honest final frame only {low:?} after 30 s");
            for &i in &who {
                let mine: Vec<_> = s
                    .voids(i)
                    .into_iter()
                    .filter(|v| s.submitted.iter().enumerate().any(|(j, sub)| j != h && sub.contains(&v.0)))
                    .collect();
                assert!(mine.is_empty(), "n {n} seed {seed}: member {i} voided honest entries: {mine:?}");
            }
        }
    }
}

/// The regression check for progress under one hostile member (until the stall ticket is fixed, a pe-agree change
/// that shifts the message count quotes these numbers against main's): over 160 seeds (n = 4 seeds 1-120, n = 7 seeds
/// 1-40), how many are under 6 s of frames at 8 s, and each seed's longest stand-still of the honest members' final
/// frame within 20 s, sampled every 100 ms from their first final cut. A stand-still still running at 20 s is printed
/// with a `+`: it is a lower bound, not a finished stall. Release: a few minutes.
/// `cargo test --release -p pe-agree --lib -- --ignored --nocapture hostile_progress_over_160_seeds`
#[test]
#[ignore = "a 160-seed sweep for a landing's numbers (release, minutes), not a pass/fail row"]
fn hostile_progress_over_160_seeds() {
    for (n, seeds) in [(4u32, 1..=120u64), (7, 1..=40)] {
        let mut rows = Vec::new();
        for seed in seeds {
            let h = (seed as usize) % n as usize;
            let mut s = hostile_sim(n, seed, h, 300);
            let who = honest(n, h);
            let (mut at_8s, mut last, mut since, mut longest) = (0, 0, None::<i64>, 0i64);
            for t in (100..=20_000i64).step_by(100) {
                s.run(t);
                let low = who.iter().map(|&i| s.final_frame(i).0).min().unwrap();
                if t == 8_000 {
                    at_8s = low;
                }
                if low > last {
                    last = low;
                    since = Some(t);
                } else if let Some(from) = since {
                    longest = longest.max(t - from);
                }
            }
            // Still standing at the window's end: the figure is a floor.
            let open = since.is_some_and(|from| longest > 0 && 20_000 - from == longest);
            rows.push((seed, at_8s, longest, open));
        }
        let under = rows.iter().filter(|(_, at, _, _)| *at < 360).count();
        let ms = |l: i64, open: bool| format!("{l}{}", if open { "+" } else { "" });
        let mut worst: Vec<(i64, u64, bool)> = rows.iter().map(|(seed, _, l, open)| (*l, *seed, *open)).collect();
        worst.sort_unstable_by(|a, b| b.cmp(a));
        let worst: Vec<String> =
            worst[..8].iter().map(|(l, seed, open)| format!("({} ms, {seed})", ms(*l, *open))).collect();
        let rows: Vec<String> =
            rows.iter().map(|(seed, at, l, open)| format!("({seed}, {at}, {})", ms(*l, *open))).collect();
        println!(
            "n {n}: {under} of {} seeds under 360 at 8 s; longest stand-still, worst first: {}",
            rows.len(),
            worst.join(" ")
        );
        println!("n {n}: (seed, final at 8 s, longest stand-still ms) {}", rows.join(" "));
    }
}

/// What the honest members `who` show over `ms`: their lowest final frame's longest stand-still, sampled every 100 ms
/// from 1 s on (a first final cut comes well inside it), so a stall before any final cut counts; that frame at the
/// end; and the p50 and p95 of (present - that frame), in frames, over the same samples.
struct Progress {
    longest_ms: i64,
    last: u64,
    p50: u64,
    p95: u64,
    /// Each member's floored proposals at 2 s (the start: lags begin at `cut_lag_s` before samples come).
    floored_at_2s: Vec<u64>,
    /// The longest stand-still from 6 s on, past the start.
    longest_after_6s: i64,
    /// From 6 s on, the time the lowest final frame had stood still for more than a second, summed (v0.1.4,
    /// @engine-architect's duty bound).
    still_total_after_6s: i64,
    /// The 100 ms steps at which the lowest final frame had stood still for more than a second (ms).
    still_steps: Vec<i64>,
    /// v0.1.4: when the last of the attack's (target, attacker) hold buckets that emptied first did (ms).
    released_at: Option<i64>,
}

impl Progress {
    /// The time stood still past a second after `t0` (ms).
    fn still_after(&self, t0: i64) -> i64 {
        100 * self.still_steps.iter().filter(|&&t| t > t0).count() as i64
    }
}

fn progress(s: &mut Sim, who: &[usize], ms: i64) -> Progress {
    progress_watched(s, who, ms, |_, _| {})
}

/// [`progress`], with `watch` called after every 100 ms step (the sim and the time in ms).
fn progress_watched(s: &mut Sim, who: &[usize], ms: i64, mut watch: impl FnMut(&Sim, i64)) -> Progress {
    let (mut last, mut since, mut longest, mut behind) = (0u64, 1_000i64, 0i64, Vec::new());
    let mut still_steps = Vec::new();
    let mut floored_at_2s = Vec::new();
    let mut after_6s = 0i64;
    let mut still_total = 0i64;
    for t in (100..=ms).step_by(100) {
        s.run(t);
        watch(s, t);
        if t == 2_000 {
            floored_at_2s = s.nodes.iter().map(|n| n.floored()).collect();
        }
        let low = who.iter().map(|&i| s.final_frame(i).0).min().unwrap();
        if low > last {
            last = low;
            since = t.max(1_000);
        } else if t > since {
            longest = longest.max(t - since);
            if t - since > 1_000 {
                still_steps.push(t);
            }
            if t > 6_000 {
                after_6s = after_6s.max(t - since.max(6_000));
                if t - since > 1_000 {
                    still_total += 100;
                }
            }
        }
        if t >= 1_000 {
            let present = s.clock.frame_at(HostTime(s.now)).map_or(0, |f| f.0);
            behind.push(present.saturating_sub(low));
        }
    }
    behind.sort_unstable();
    let at = |q: usize| behind.get((behind.len() * q / 100).min(behind.len().saturating_sub(1))).copied().unwrap_or(0);
    Progress {
        longest_ms: longest,
        last,
        p50: at(50),
        p95: at(95),
        floored_at_2s,
        longest_after_6s: after_6s,
        still_total_after_6s: still_total,
        still_steps,
        released_at: None,
    }
}

/// (v0.1.3) A member's cut lag follows how late the entries it receives arrive, and one author's entries move it. A
/// member that sends entries stamped 1.5 s back to two of the three honest members only, four times a second, held
/// their lag at the 1 s cap while the third stayed near none. Each high-lag leader after a low-lag one then had no cut
/// above the parent and its view timed out; at n = 4 such views alternated with certified ones, and the two-chain rule
/// committed nothing for up to 25 s in a minute (50 s in five) [V]. The leader's cut floor (agreement.md 3): lag moves
/// a cut back no further than the first grid frame above its parent. With no attack the floor is taken only at the start
/// (once a member, while its lag is still `cut_lag_s` before samples come), never after 2 s, and the honest members
/// never stand still past 0.1 s. Under the attack as here (90 frames back), never past 2 s from 6 s on; at 60-75 frames
/// back the backlog cap holds the targets far longer, floor or no floor (agreement.md 3), which this row doesn't cover.
/// Before that, the attacker's stale chain,
/// claimed ahead of what the targets hold, holds their cuts at the backlog cap until its halving memory lets the chain
/// go (agreement.md 3, the outage rule): a wait at the start, 4.4-6.5 s [V], printed and left to that rule. The halving
/// memory lapses after `halving_keep_s` (300 s), so an attacker gets that wait again about once per `halving_keep_s` [I]
/// (@fable-reviewer). Printed beside it
/// (the floor's cost, @engine-architect and @fable-reviewer): floored proposals, floor-spared views, honest entries
/// made final late, and how far finality trails the present.
#[test]
fn stale_stamps_to_some_members_cannot_stall_finality() {
    let (n, h, ms) = (4u32, 2usize, 30_000i64);
    for (attack, seeds) in [(false, vec![1u64, 90]), (true, vec![1, 3, 4, 90])] {
        for seed in seeds {
            let mut s = hostile_sim(n, seed, h, 0);
            {
                let hs = s.hostile.as_mut().unwrap();
                hs.kinds = 0;
                if attack {
                    hs.late_to = Some((vec![0, 1], 90, 250));
                }
            }
            let who = honest(n, h);
            let p = progress(&mut s, &who, ms);
            let lags: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].cut_lag_frames()).collect();
            let floored: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].floored()).collect();
            let spared: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].floor_spared()).collect();
            let late: u64 = who.iter().map(|&a| s.nodes[0].late_finals(&s.keys.key(a))).sum();
            println!(
                "attack {attack} seed {seed}: longest stand-still {} ms ({} ms from 6 s), final {} at {ms} ms, \
                 behind p50 {} p95 {} frames, lags {lags:?}, floored {floored:?}, floor-spared {spared:?}, honest \
                 entries final late at member 0: {late}",
                p.longest_ms, p.longest_after_6s, p.last, p.p50, p.p95
            );
            if attack {
                assert!(lags[0] > 3 * lags[3], "seed {seed}: the attack didn't move member 0's lag: {lags:?}");
            } else {
                assert_eq!(floored, p.floored_at_2s, "seed {seed}: the floor taken after 2 s with no attack");
            }
            // Under the attack the start-up wait is the backlog cap's (the outage rule), printed above, not bounded here.
            if !attack {
                assert!(p.longest_ms <= 2_000, "seed {seed}: stood still {} ms", p.longest_ms);
            }
            assert!(p.longest_after_6s <= 2_000, "attack {attack} seed {seed}: from 6 s, {} ms", p.longest_after_6s);
            assert!(p.last >= 60 * 27, "attack {attack} seed {seed}: final only {} at {ms} ms", p.last);
        }
    }
}

/// The longest the honest members may stand still under the targeted stale-stamp attack (v0.1.4, agreement.md 3, the
/// hold bucket): the measured worst, 8.5 s at back 60 on ~100 ms links, seed 4 [V], plus a margin. A bucket empties
/// after size / (f - refill) of holding, where f is the share of ticks the author holds at the parent: 6 s only at
/// f = 1 (@fable-reviewer).
const BUCKET_STILL_MS: i64 = 10_000;

/// [`progress`] under an attack by `attackers` on `targets`, noting when the last of their (target, attacker) hold buckets
/// that emptied first did ([`Progress::released_at`]; `None` if none did: a pair that never empties never held long).
fn progress_released(s: &mut Sim, who: &[usize], ms: i64, targets: &[usize], attackers: &[usize]) -> Progress {
    let keys: Vec<MemberKey> = attackers.iter().map(|&a| s.keys.key(a)).collect();
    let mut first: BTreeMap<(usize, usize), i64> = BTreeMap::new();
    let mut p = progress_watched(s, who, ms, |s, t| {
        for &i in targets {
            for (j, k) in keys.iter().enumerate() {
                if s.nodes[i].cap_empties(k) > 0 {
                    first.entry((i, j)).or_insert(t);
                }
            }
        }
    });
    p.released_at = first.values().max().copied();
    p
}

/// One cell of the targeted stale-stamp attack (n = 4, member 2 sends one entry stamped `back` frames behind the
/// present to members 0 and 1 only, every 250 ms): `slow` puts every link at about 100 ms, `edit` sets the attacker's
/// other modes. Returns the honest members' progress over `ms`.
fn stale_cell(back: u64, slow: bool, seed: u64, ms: i64, edit: impl FnOnce(&mut Hostile)) -> Progress {
    let (n, h) = (4u32, 2usize);
    let mut s = hostile_sim(n, seed, h, 0);
    {
        let hs = s.hostile.as_mut().unwrap();
        hs.kinds = 0;
        hs.late_to = Some((vec![0, 1], back, 250));
        edit(hs);
    }
    if slow {
        s.delay = vec![(95, 105); n as usize];
    }
    progress_released(&mut s, &honest(n, h), ms, &[0, 1], &[h])
}

/// One bucket's burst and no more: the longest stand-still from the start (the start-up and the one burst) within
/// [`BUCKET_STILL_MS`], and after the attack's buckets have all emptied once (from 6 s if they never do), plus a
/// second, at most a second stood still in all, so a hold regained later shows (@fable-reviewer).
fn assert_one_burst(p: &Progress, what: &str) {
    assert!(p.longest_ms <= BUCKET_STILL_MS, "{what}: stood still {} ms", p.longest_ms);
    let t0 = p.released_at.map_or(6_000, |t| t + 1_000);
    let after = p.still_after(t0);
    assert!(after <= 1_000, "{what}: stood still {after} ms (past 1 s) after {t0} ms (released {:?})", p.released_at);
}

fn print_cell(what: &str, back: u64, slow: bool, seed: u64, p: &Progress) {
    println!(
        "{what} back {back} links {} seed {seed}: longest stand-still {} ms, {} ms from 6 s, {} ms stood still (past \
         1 s) from 6 s, released {:?} ms, final {}",
        if slow { "~100 ms" } else { "default" },
        p.longest_ms,
        p.longest_after_6s,
        p.still_total_after_6s,
        p.released_at,
        p.last
    );
}

/// v0.1.4 (@shader-lang's back-stamp sweep, @fable-reviewer's prediction): the targeted stale-stamp attack at the
/// back-stamps that stalled the honest members longest. Before the hold bucket, the attacker's chain, claimed ahead of
/// what the targets hold, held their backlog cap at the parent for as long as it kept sending: each delivery filled the
/// wait (so no halving), counted as draining, and lifted the chain back within the lag cap of the parent (so the
/// far-below clock was forgotten) [V, world-chunks' trace: 0.2-13.4 s at 120 frames on ~100 ms links]. From 6 s on the
/// honest members stood still 8-24 s at 60-75 frames on the default links, and at 90 frames on ~100 ms links nothing
/// went final at all. Now each author's time holding a leader's cap at the parent comes from a bucket. One hostile
/// author, attacking from the session's start.
#[test]
#[cfg_attr(debug_assertions, ignore = "eight 30 s runs of four members: release (--include-ignored)")]
fn stale_stamps_at_any_back_stamp_hold_a_target_no_longer_than_its_bucket() {
    for (back, slow) in [(60u64, false), (75, false), (90, true), (120, true)] {
        for seed in [1u64, 3] {
            let p = stale_cell(back, slow, seed, 30_000, |_| {});
            print_cell("STALE", back, slow, seed, &p);
            assert_one_burst(&p, &format!("back {back} slow {slow} seed {seed}"));
        }
    }
}

/// The cells the hold bucket alone made worse (the lockout's red): at 20 and 30 frames back the attacker's chain
/// holds at the parent only now and then, so cuts trail without a stall, but those holds drain its bucket. Without the
/// lockout, once a target's bucket refilled after its empty (about 13 s), its claim held the cut below a parent that
/// had passed the stale stamp meanwhile, and the honest members stood still 1.6-6 s at a time (13-28 s), where with no
/// bucket at all nothing stood still [V]. With the lockout, the refilled author holds nothing at the parent.
#[test]
#[cfg_attr(debug_assertions, ignore = "three 30 s runs of four members: release (--include-ignored)")]
fn after_an_empty_a_refilled_bucket_holds_nothing_at_the_parent() {
    for (back, seed) in [(20u64, 1u64), (20, 3), (30, 1)] {
        let p = stale_cell(back, false, seed, 30_000, |_| {});
        print_cell("LOCKOUT", back, false, seed, &p);
        assert_one_burst(&p, &format!("back {back} seed {seed}"));
    }
}

/// The control: without the lockout (`NoLockout`), the refilled bucket's hold stands the honest members still again.
#[cfg(feature = "mutants")]
#[test]
#[ignore = "a 30 s run of four members: release (--include-ignored)"]
fn without_the_lockout_a_refilled_bucket_stalls_finality() {
    let (n, h) = (4u32, 2usize);
    let mut s = hostile_sim_with(n, 1, h, 0, |c| c.mutation = Some(crate::core::Mutation::NoLockout));
    let hs = s.hostile.as_mut().unwrap();
    hs.kinds = 0;
    hs.late_to = Some((vec![0, 1], 20, 250));
    let p = progress_released(&mut s, &honest(n, h), 30_000, &[0, 1], &[h]);
    print_cell("NoLockout", 20, false, 1, &p);
    let t0 = p.released_at.map_or(6_000, |t| t + 1_000);
    assert!(p.still_after(t0) > 1_000, "the control didn't bite: {} ms after {t0} ms", p.still_after(t0));
}

/// The end of a lockout (@fable-reviewer): after `halving_keep_s` the author's claims hold at or below the parent
/// again, with a full bucket, so an attacker that persists gets one episode per `halving_keep_s`, not one in all. An
/// episode is two or three short stand-stills while the resumed hold flaps and the bucket drains to its next empty
/// (1.2-2.1 s each [V]). With `halving_keep_s` set to 10 s, the back-20 attacker for 60 s (the coordinator's bounds):
/// at most one empty per target per lockout period, each stand-still within [`BUCKET_STILL_MS`], and at most 3 s stood
/// still past a second in each lockout period.
#[test]
#[cfg_attr(debug_assertions, ignore = "a 60 s run of four members: release (--include-ignored)")]
fn a_persistent_attacker_gets_one_episode_per_lockout() {
    let (n, h) = (4u32, 2usize);
    let mut s = hostile_sim_with(n, 1, h, 0, |c| c.halving_keep_s = 10.0);
    let hs = s.hostile.as_mut().unwrap();
    hs.kinds = 0;
    hs.late_to = Some((vec![0, 1], 20, 250));
    let a = s.keys.key(h);
    // Each target's empties, at the 100 ms step they happened.
    let mut at: [Vec<i64>; 2] = [Vec::new(), Vec::new()];
    let p = progress_watched(&mut s, &honest(n, h), 60_000, |s, t| {
        for (i, v) in at.iter_mut().enumerate() {
            while (v.len() as u64) < s.nodes[i].cap_empties(&a) {
                v.push(t);
            }
        }
    });
    // Episodes: runs of consecutive 100 ms steps stood still past a second.
    let mut runs: Vec<(i64, i64)> = Vec::new();
    for &t in &p.still_steps {
        match runs.last_mut() {
            Some((_, end)) if t - *end <= 100 => *end = t,
            _ => runs.push((t, t)),
        }
    }
    println!(
        "LOCKOUT END back 20 seed 1, halving_keep_s 10 s, 60 s: longest {} ms; stand-stills past 1 s (from, until ms) \
         {runs:?}; empties at targets 0 and 1 (ms) {at:?}",
        p.longest_ms
    );
    assert!(p.longest_ms <= BUCKET_STILL_MS, "a stand-still of {} ms", p.longest_ms);
    // Lockout periods from the first empty: at most one empty per target in each, and at most 3 s stood still past a
    // second in each.
    // Both targets' buckets must empty, or the check of the time both are locked out below would pass vacuously
    // (@neon-reviewer).
    assert!(at.iter().all(|v| !v.is_empty()), "a target's bucket never emptied: {at:?}");
    let first = at.iter().filter_map(|v| v.first()).copied().max().expect("both targets' buckets empty");
    let periods = (60_000 - first) / 10_000 + 1;
    assert!(at.iter().all(|v| v.len() as i64 <= periods), "empties {at:?} in {periods} lockout periods");
    for k in 0..periods {
        let (from, until) = (first + k * 10_000, first + (k + 1) * 10_000);
        let still = 100 * p.still_steps.iter().filter(|&&t| t > from && t <= until).count() as i64;
        assert!(still <= 3_000, "{still} ms stood still past a second in the lockout period from {from} ms");
    }
    // @fable-reviewer: nothing stands still past a second while both targets are locked out (from a second after the
    // later of two empties to the earlier lockout's end).
    for &e0 in &at[0] {
        for &e1 in &at[1] {
            let (from, until) = (e0.max(e1) + 1_000, (e0 + 10_000).min(e1 + 10_000));
            let inside: Vec<i64> = p.still_steps.iter().copied().filter(|&t| t > from && t <= until).collect();
            assert!(inside.is_empty(), "stood still at {inside:?} ms with both targets locked out ({e0}, {e1} ms)");
        }
    }
}

/// The whole sweep (@shader-lang's back.log): back-stamps 20-120 frames, default and ~100 ms links, four seeds. The
/// integration job runs it.
#[test]
#[ignore = "56 runs of 30 s: run with --include-ignored in release"]
fn stale_stamp_sweep_at_every_back_stamp_and_link() {
    for slow in [false, true] {
        for back in [20u64, 30, 45, 60, 75, 90, 120] {
            for seed in [1u64, 3, 4, 90] {
                let p = stale_cell(back, slow, seed, 30_000, |_| {});
                print_cell("SWEEP", back, slow, seed, &p);
                assert_one_burst(&p, &format!("back {back} slow {slow} seed {seed}"));
            }
        }
    }
}

/// @engine-architect's attacker that pauses for the bucket to refill: it sends for 7 s, goes quiet for 6 s and
/// repeats, for 60 s. It stands the honest members still for one burst at the start and regains no hold after. What
/// it shows is narrower than its design: without the bucket it too stalls only at the start (1.8-2.2 s from 6 s, then
/// nothing [V]), since no attacker in the node sim regains a hold once cuts flow. So it guards the start-up burst and a
/// regained hold, and doesn't test the refill.
#[test]
#[cfg_attr(debug_assertions, ignore = "four 60 s runs of four members: release (--include-ignored)")]
fn an_attacker_that_pauses_and_resumes_regains_no_hold() {
    for (back, slow) in [(75u64, false), (90, true)] {
        for seed in [1u64, 3] {
            let p = stale_cell(back, slow, seed, 60_000, |h| h.late_duty = Some((7_000, 6_000)));
            print_cell("PAUSING", back, slow, seed, &p);
            assert_one_burst(&p, &format!("back {back} slow {slow} seed {seed}"));
        }
    }
}

/// @fable-reviewer's slow-stamp attacker: its stamps start 30 frames back and advance at a half and a tenth of real
/// time, so its chain falls ever further behind. A guard: it stands nobody still with or without the bucket (at most
/// 0.2 s from 6 s [V]).
#[test]
#[cfg_attr(debug_assertions, ignore = "eight 30 s runs of four members: release (--include-ignored)")]
fn stamps_advancing_slower_than_real_time_regain_no_hold() {
    for d in [2u64, 10] {
        for slow in [false, true] {
            for seed in [1u64, 3] {
                let p = stale_cell(30, slow, seed, 30_000, |h| h.late_slow = Some(d));
                print_cell(&format!("SLOW 1/{d}"), 30, slow, seed, &p);
                assert_one_burst(&p, &format!("1/{d} slow {slow} seed {seed}"));
            }
        }
    }
}

/// The hold bucket's unit rows (v0.1.4): the targeted attack at 75 frames back on the default links, seen from member
/// 0, one of its targets.
fn bucket_sim() -> Sim {
    let mut s = hostile_sim(4, 1, 2, 0);
    let hs = s.hostile.as_mut().unwrap();
    hs.kinds = 0;
    hs.late_to = Some((vec![0, 1], 75, 250));
    s
}

/// The bucket drains on every tick its author holds the cut at the parent, whether this member leads or not, so a
/// leader comes into its view with the drain already done (@engine-architect).
#[test]
fn the_hold_bucket_drains_while_this_member_leads_no_view() {
    let mut s = bucket_sim();
    s.run(4_000);
    let (level, _) = s.nodes[0].hold_bucket_for_test(&s.keys.key(2));
    let unled = s.nodes[0].hold_drained_unled_for_test();
    eprintln!("member 0 at 4 s: the attacker's bucket at {level:.2} s; drained {unled:.2} s while leading no view");
    assert!(level < 3.0, "the attacker's bucket never drained: {level} s");
    assert!(unled >= 0.5, "the bucket drained only {unled} s while member 0 led no view");
}

/// Once the bucket empties, the attacker's chains are out of the cap in that same tick, and stay out until the bucket
/// has refilled to full, 6 s at 0.5 a second (@fable-reviewer's resume level: refilling a little doesn't hold again).
#[test]
fn an_empty_hold_bucket_lets_the_author_go_at_once_and_holds_again_only_when_full() {
    let mut s = bucket_sim();
    let a = s.keys.key(2);
    let mut t = 0i64;
    while s.nodes[0].cap_empties(&a) == 0 {
        t += 10;
        assert!(t <= 20_000, "the attacker's bucket never emptied at member 0");
        s.run(t);
    }
    let (level, empty) = s.nodes[0].hold_bucket_for_test(&a);
    eprintln!("member 0: the attacker's bucket emptied at {t} ms");
    assert!(empty && level < 0.05, "emptied: level {level}, empty {empty}");
    assert!(!s.nodes[0].cap_held_by_for_test(&a), "the attacker still made the cap in the tick its bucket emptied");
    for dt in [100i64, 3_000, 5_800] {
        s.run(t + dt);
        let (level, empty) = s.nodes[0].hold_bucket_for_test(&a);
        assert!(empty, "at +{dt} ms the bucket holds again at {level} s, short of full");
        assert!(!s.nodes[0].cap_held_by_for_test(&a), "at +{dt} ms the attacker made the cap");
    }
    s.run(t + 6_200);
    let (level, empty) = s.nodes[0].hold_bucket_for_test(&a);
    assert!(!empty, "at +6.2 s the bucket ({level} s) still hadn't resumed");
}

/// The control: without the hold bucket (`NoHoldBucket`), the attack at 75 frames back stalls the honest members past
/// the bound again.
#[cfg(feature = "mutants")]
#[test]
fn without_the_hold_bucket_stale_stamps_stall_finality() {
    let p = {
        let (n, h) = (4u32, 2usize);
        let mut s = hostile_sim_with(n, 1, h, 0, |c| c.mutation = Some(crate::core::Mutation::NoHoldBucket));
        let hs = s.hostile.as_mut().unwrap();
        hs.kinds = 0;
        hs.late_to = Some((vec![0, 1], 75, 250));
        progress(&mut s, &honest(n, h), 30_000)
    };
    print_cell("NoHoldBucket", 75, false, 1, &p);
    assert!(p.longest_after_6s > BUCKET_STILL_MS, "the control didn't bite: {} ms", p.longest_after_6s);
}

/// Two hostile members at n = 7 (5 and 6, neither an admin), each running the targeted stale-stamp attack at the same
/// targets. With `period` set they take turns: 5 sends for `period` ms and goes quiet for `period` ms, and 6 does the
/// opposite, so each could hold while the other's bucket refills (@fable-reviewer: at a refill of half, two authors
/// could hold the cap between them all the time). Returns the progress over `ms` and, per honest member, each
/// attacker's empties.
fn two_hostile_cell(
    seed: u64,
    targets: &[usize],
    back: u64,
    slow: bool,
    period: Option<i64>,
    ms: i64,
) -> (Progress, Vec<(u64, u64)>) {
    let (n, a, b) = (7u32, 5usize, 6usize);
    let keys = TestKeys::new(seed, n);
    let (ka, kb) = (keys.key(a), keys.key(b));
    let mut s = Sim::with(n, seed, |c| {
        c.genesis_gov =
            GovState::genesis(c.members.iter().map(|m| (*m, if *m == ka || *m == kb { 0 } else { ROLE_ADMIN })));
    });
    s.drive_protocol = true;
    let attacker = |who: usize, phase: i64| {
        let mut h = Hostile::new(&s.keys, who, 0);
        h.kinds = 0;
        h.late_to = Some((targets.to_vec(), back, 250));
        if let Some(p) = period {
            h.late_duty = Some((p, p));
            h.late_phase = phase;
        }
        h
    };
    let (ha, hb) = (attacker(a, 0), attacker(b, period.unwrap_or(0)));
    s.hostile = Some(ha);
    s.hostile2 = Some(hb);
    if slow {
        s.delay = vec![(95, 105); n as usize];
    }
    let who: Vec<usize> = (0..5).collect();
    let p = progress_released(&mut s, &who, ms, targets, &[a, b]);
    let empties = who.iter().map(|&i| (s.nodes[i].cap_empties(&ka), s.nodes[i].cap_empties(&kb))).collect();
    (p, empties)
}

/// Two hostile authors at n = 7, at once or taking turns (6.5 s and 8 s). Most shapes are guards: they don't stall
/// n = 7 without the bucket either (at most 0.2 s from 6 s [V], a scan of 96 shapes). One does: four of the five
/// honest members targeted, 120 frames back on ~100 ms links, seed 4 (15.9 s stood still without the bucket [V]).
#[test]
#[ignore = "n = 7, 60 s runs: release (--include-ignored)"]
fn two_hostile_authors_at_n_7_from_the_start_stand_members_still_one_burst_at_most() {
    let mut worst = 0i64;
    let mut shapes = Vec::new();
    for targets in [&[0usize, 1][..], &[0, 1, 2]] {
        for (back, slow) in [(75u64, false), (90, true)] {
            for seed in [1u64, 3] {
                shapes.push((targets, back, slow, seed));
            }
        }
    }
    shapes.push((&[0, 1, 2, 3], 120, true, 4));
    for (targets, back, slow, seed) in shapes {
        for period in [None, Some(6_500i64), Some(8_000)] {
            let (p, empties) = two_hostile_cell(seed, targets, back, slow, period, 60_000);
            println!(
                "TWO targets {targets:?} back {back} links {} period {period:?} seed {seed}: longest {} ms, {} ms from 6 \
                 s, released {:?} ms, final {}; empties (5, 6) per honest member {empties:?}",
                if slow { "~100 ms" } else { "default" },
                p.longest_ms,
                p.longest_after_6s,
                p.released_at,
                p.last
            );
            assert_one_burst(&p, &format!("targets {targets:?} back {back} period {period:?} seed {seed}"));
            worst = worst.max(p.longest_after_6s);
        }
    }
    println!("TWO worst from 6 s: {worst} ms");
}

/// The control: with the cut floor off, the same attack stalls the honest members again.
#[cfg(feature = "mutants")]
#[test]
fn with_the_cut_floor_off_stale_stamps_stall_finality() {
    let (n, h) = (4u32, 2usize);
    let mut worst = Vec::new();
    for seed in [1u64, 3, 4, 90] {
        let mut s = hostile_sim_with(n, seed, h, 0, |c| c.mutation = Some(crate::core::Mutation::NoCutFloor));
        let hs = s.hostile.as_mut().unwrap();
        hs.kinds = 0;
        hs.late_to = Some((vec![0, 1], 90, 250));
        let p = progress(&mut s, &honest(n, h), 30_000);
        worst.push((seed, p.longest_ms));
    }
    println!("floor off, (seed, longest stand-still ms): {worst:?}");
    // Row 5's before: one member slow to everyone, printed only.
    for seed in [1u64, 2, 3] {
        let mut s = Sim::with(n, seed, |c| c.mutation = Some(crate::core::Mutation::NoCutFloor));
        s.slow_links = (0..3).flat_map(|i| [(3, i, 250, 50), (i, 3, 250, 50)]).collect();
        let who: Vec<usize> = (0..n as usize).collect();
        let p = progress(&mut s, &who, 60_000);
        let late: Vec<u64> = (0..n as usize).map(|a| s.nodes[0].late_finals(&s.keys.key(a))).collect();
        let lags: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].cut_lag_frames()).collect();
        println!(
            "floor off, slow member seed {seed}: longest stand-still {} ms, behind p50 {} p95 {}, lags {lags:?}, \
             late by author {late:?}",
            p.longest_ms, p.p50, p.p95
        );
    }
    // The honest slow-link row's before (@fable-reviewer's red 4), printed only.
    for seed in [1u64, 2, 3] {
        let mut s = Sim::with(n, seed, |c| c.mutation = Some(crate::core::Mutation::NoCutFloor));
        s.slow_links = vec![(2, 0, 900, 100), (2, 1, 900, 100)];
        let who: Vec<usize> = (0..n as usize).collect();
        let p = progress(&mut s, &who, 30_000);
        let late: Vec<u64> = (0..n as usize).map(|a| s.nodes[3].late_finals(&s.keys.key(a))).collect();
        println!(
            "floor off, slow links seed {seed}: longest stand-still {} ms, behind p50 {} p95 {}, late by author {late:?}",
            p.longest_ms, p.p50, p.p95
        );
    }
    assert!(worst.iter().any(|&(_, ms)| ms >= 5_000), "the stall didn't come back: {worst:?}");
}

/// One member slow to everyone, both ways (@fable-reviewer's row 5; the user's mixed connections): member 3's links to
/// and from the other three are 250-300 ms slower. Its lag is genuinely high; when it leads after a low-lag leader the
/// floor has it name a frame just above the parent with heads its whole delay old, so the others' entries in that
/// stretch become final late. Bounded: the stand-still; printed: floored proposals, floor-spared views, entries final
/// late by author, how far finality trails. The floor-off figures are in the mutants control.
#[test]
fn a_member_slow_to_everyone_keeps_finality_moving() {
    let n = 4u32;
    for seed in [1u64, 2, 3] {
        let mut s = Sim::new(n, seed);
        s.slow_links = (0..3).flat_map(|i| [(3, i, 250, 50), (i, 3, 250, 50)]).collect();
        let who: Vec<usize> = (0..n as usize).collect();
        let p = progress(&mut s, &who, 60_000);
        let lags: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].cut_lag_frames()).collect();
        let floored: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].floored()).collect();
        let spared: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].floor_spared()).collect();
        let late: Vec<u64> = (0..n as usize).map(|a| s.nodes[0].late_finals(&s.keys.key(a))).collect();
        println!(
            "slow member seed {seed}: longest stand-still {} ms, final {}, behind p50 {} p95 {} frames, lags \
             {lags:?}, floored {floored:?}, floor-spared {spared:?}, entries final late at member 0 by author {late:?}",
            p.longest_ms, p.last, p.p50, p.p95
        );
        assert!(p.longest_ms <= 2_000, "seed {seed}: stood still {} ms", p.longest_ms);
    }
}

/// Honest slow links into some members only (@fable-reviewer's red 4): no attacker, but member 2's links to members 0
/// and 1 are about a second slow one way. Their lag doesn't rise [V]: member 2's entries reach them sooner by fetch
/// (heads in votes, from member 3), and a fetched entry is no lateness sample. So honest links don't reproduce the
/// attack's alternation here, with or without the floor; the row bounds the stand-still and prints the floor's cost
/// (floored proposals, entries final late, how far finality trails).
#[test]
fn slow_links_to_some_members_cannot_stall_finality() {
    let n = 4u32;
    for seed in [1u64, 2, 3] {
        let mut s = Sim::new(n, seed);
        s.slow_links = vec![(2, 0, 900, 100), (2, 1, 900, 100)];
        let who: Vec<usize> = (0..n as usize).collect();
        let p = progress(&mut s, &who, 30_000);
        let lags: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].cut_lag_frames()).collect();
        let floored: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].floored()).collect();
        let late: Vec<u64> = (0..n as usize).map(|a| s.nodes[3].late_finals(&s.keys.key(a))).collect();
        println!(
            "slow links seed {seed}: longest stand-still {} ms, final {}, behind p50 {} p95 {} frames, lags {lags:?}, \
             floored {floored:?}, entries final late at member 3 by author {late:?}",
            p.longest_ms, p.last, p.p50, p.p95
        );
        assert!(p.longest_ms <= 2_000, "seed {seed}: stood still {} ms", p.longest_ms);
    }
}

/// Outside the fault model (n = 2 and 3, where t = 0): agreement may stop, but no member's bytes abort a replica.
#[test]
fn a_hostile_member_never_aborts_a_replica_at_two_or_three() {
    for n in [2u32, 3] {
        for seed in 1..=3u64 {
            let h = (seed as usize) % n as usize;
            let mut s = hostile_sim(n, seed, h, 500);
            s.run(5_000);
            let hs = s.hostile.as_ref().unwrap();
            println!(
                "n {n} seed {seed} hostile {h}: final frames {:?}; altered {} crafted {} refused {}",
                (0..n as usize).map(|i| s.final_frame(i)).collect::<Vec<_>>(),
                hs.altered,
                hs.crafted,
                hs.refused
            );
            assert!(hs.altered > 50);
        }
    }
}
