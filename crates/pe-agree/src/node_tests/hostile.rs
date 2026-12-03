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
                for j in (0..self.nodes.len()).filter(|&j| j != i) {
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
    let keys = TestKeys::new(seed, n);
    let hk = keys.key(h);
    let mut s = Sim::with(n, seed, |c| {
        c.genesis_gov = GovState::genesis(c.members.iter().map(|m| (*m, if *m == hk { 0 } else { ROLE_ADMIN })));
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
