//! pe-agree's wire messages (Lane::Protocol) and their codec. Little-endian, length-checked, bounded counts: decoding
//! never panics, and refuses anything over the limits. Entries travel as `SignedEntry::encode` bytes.

use pe_seams::{ChainHead, ChainId, EntryRef, Frame, Hash, LineId, MemberKey, Signature, SignedEntry};

use crate::sigs::FrameSig;

/// Most heads in a cut: one per chain, and a member has a few (one more at each restart or long gap).
pub const MAX_HEADS: usize = 1024;
/// Most signatures in a certificate.
pub const MAX_SIGNERS: usize = 256;
/// Most entries named in one fetch, or carried in one reply.
pub const MAX_FETCH: usize = 256;
/// How late one chain's entries reach the reporter, as its `Progress` carries it (M2 F6; votes and timeouts carried it before) (stamp-ahead, agreement.md 3;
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

/// Most package ids in one `Progress` hint (the coordinator's ruling B).
pub const MAX_HOLDS: usize = 8;
/// The most blocks one ranged answer may carry (its byte budget, `core::RANGE_BYTES`, holds far fewer).
pub const MAX_RANGE_BLOCKS: usize = 4096;

/// Most chains one head announcement names (v0.1.3 P2-3): the author's current chain and every one it closed since it
/// became a member (M3 A8, 1c-2; @engine-architect: 8, from 4), so a member closes at most 7. Each named chain costs each
/// link about 0.3 kB/s [I].
pub const MAX_ANN_CHAINS: usize = 8;

/// (v0.1.3 P2-3; design note 2.3 and 5.) A head announcement, signed by its author: the head of each of its chains,
/// and `next`, the lowest frame it will stamp an entry at from now on. Sent every 250 ms and to a peer heard after a
/// silence, independent of cuts, which stop in a stall: it reveals a lost tail (the last entries of a burst lost, the
/// author quiet since), and lets the horizon pass an idle author.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heads {
    pub author: MemberKey,
    pub next: Frame,
    /// The stamp of the `Admit` or `Return` this game of the author's came in by; 0 for a member since the start. Until that
    /// is folded, a new game is a member by its old game's membership, and this keeps its announcement from being read as
    /// the old game's, whose chains it doesn't name (`Node::same_membership`). A false one gets its own author's
    /// announcements ignored, which sending none does as well.
    pub back: Frame,
    /// At most [`MAX_ANN_CHAINS`], each `author`'s.
    pub chains: Vec<ChainHead>,
    pub sig: Signature,
}

/// What a [`Heads`]' author signs: a domain tag, the line, then the announcement without its signature.
pub fn heads_signing_bytes(line: LineId, h: &Heads) -> Vec<u8> {
    let mut w = W(b"pe.agree.heads.v2".to_vec());
    w.b32(&line.0.0);
    w.b32(&h.author.0);
    w.u64(h.next.0);
    w.u64(h.back.0);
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
    /// Ask for entries by name.
    FetchEntries(Vec<EntryRef>),
    /// Entries: the author's own, a relay, or a fetch's answer.
    Entries(Vec<SignedEntry>),
    /// Ask for an author's chain from `from_seq`, at most `count` entries (at most [`MAX_FETCH`]): the range refetch
    /// that heals holes after a stall or a loss (coordinator).
    FetchRange { author: MemberKey, chain: ChainId, from_seq: u64, count: u32 },
    /// Unsigned, once a cut interval (F3 S2): the frame the sender's replica has stepped to, and the linked chain heads
    /// it holds beyond its final cut. The link authenticates the sender; a member that lies can only slow the cuts it
    /// could already stall by not voting. (S3 v1.17) `holds`: the packages the sender holds, at most [`MAX_HOLDS`]; an
    /// unsigned hint that only a current voter's counts (the coordinator's ruling B).
    /// (M2 F6) `heads`: the sender's receipts, the head it holds of each present member's current chain (what a
    /// leaver's `leave_settled` reads); `lateness`: its lateness reports, which votes carried before.
    Progress { stepped: Frame, heads: Vec<ChainHead>, lateness: Vec<Lateness> },
    /// (scale fix 5.1) Ask the receiver to forward what it gets first-hand from `author` to the sender (`on`), or to
    /// stop (`!on`): the sender hears nothing directly from `author`. Entries come as [`Wire::Entries`], core
    /// messages as [`Wire::Relayed`].
    RelayFor { author: MemberKey, on: bool },
    /// (scale fix 5.1) The receiver of a `RelayFor{author, on}` won't, or no longer will, forward `author`'s messages.
    RelayRefused { author: MemberKey },
    /// (v0.1.3 P2-3) A head announcement, sent by its author to every other member.
    Heads(Heads),
    /// (M2 F1) A frame signature, sent by its signer to every other member ([`crate::sigs`]).
    FrameSig(FrameSig),
    /// (M2 F6, the coordinator's ruling on the hole scenario) Proof that `heads`' author broke its stamping promise:
    /// its signed announcement and its signed `entry` that contradicts it (beyond a named chain's head, or on a chain
    /// it didn't name, stamped below its next). Relayed like an equivocation, so every member raises the same
    /// `BrokenPromise`, not only the ones that hold the entry. Both signatures are the author's, so a relayer can only
    /// withhold it.
    PromiseProof { heads: Heads, entry: SignedEntry },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError;

// (M2 F6) Tags 1-4, 7, 9-12, 14, 15 and 18-21 were the vote's, its epochs', its packages' and the ranged block
// catch-up's messages: never reused.
const T_FETCH_ENTRIES: u8 = 5;
const T_ENTRIES: u8 = 6;
const T_FETCH_RANGE: u8 = 8;
const T_PROGRESS: u8 = 13;
const T_RELAY_FOR: u8 = 16;
const T_RELAY_REFUSED: u8 = 17;
/// 22: 19-21 are the ranged catch-up's (the block-fetch cliff, agree/block-cliff).
const T_HEADS: u8 = 22;
const T_FRAME_SIG: u8 = 23;
const T_PROMISE_PROOF: u8 = 24;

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
}

pub fn encode(m: &Wire) -> Vec<u8> {
    let mut w = W(Vec::with_capacity(256));
    match m {
        Wire::FetchEntries(ids) => {
            w.u8(T_FETCH_ENTRIES);
            w.u32(ids.len() as u32);
            for id in ids {
                w.b32(&id.0.0);
            }
        }
        Wire::Progress { stepped, heads, lateness } => {
            w.u8(T_PROGRESS);
            w.u64(stepped.0);
            w.u32(heads.len() as u32);
            for h in heads {
                w.head(h);
            }
            w.lateness(lateness);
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
            w.u64(h.back.0);
            w.u32(h.chains.len() as u32);
            for c in &h.chains {
                w.head(c);
            }
            w.sig(&h.sig);
        }
        Wire::PromiseProof { heads: h, entry } => {
            w.u8(T_PROMISE_PROOF);
            w.b32(&h.author.0);
            w.u64(h.next.0);
            w.u64(h.back.0);
            w.u32(h.chains.len() as u32);
            for c in &h.chains {
                w.head(c);
            }
            w.sig(&h.sig);
            let b = entry.encode();
            w.u32(b.len() as u32);
            w.0.extend_from_slice(&b);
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
    let mut r = R(bytes);
    let m = match r.u8()? {
        T_PROGRESS => {
            let stepped = Frame(r.u64()?);
            let n = r.count(MAX_HEADS)?;
            let mut heads = Vec::with_capacity(n);
            for _ in 0..n {
                heads.push(r.head()?);
            }
            let lateness = r.lateness()?;
            Wire::Progress { stepped, heads, lateness }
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
            let back = Frame(r.u64()?);
            let n = r.count(MAX_ANN_CHAINS)?;
            let mut chains = Vec::with_capacity(n);
            for _ in 0..n {
                let c = r.head()?;
                if c.author != author {
                    return Err(DecodeError);
                }
                chains.push(c);
            }
            Wire::Heads(Heads { author, next, back, chains, sig: r.sig()? })
        }
        T_PROMISE_PROOF => {
            let author = MemberKey(r.b32()?);
            let next = Frame(r.u64()?);
            let back = Frame(r.u64()?);
            let n = r.count(MAX_ANN_CHAINS)?;
            let mut chains = Vec::with_capacity(n);
            for _ in 0..n {
                let c = r.head()?;
                if c.author != author {
                    return Err(DecodeError);
                }
                chains.push(c);
            }
            let heads = Heads { author, next, back, chains, sig: r.sig()? };
            let len = r.u32()? as usize;
            let entry = SignedEntry::decode(r.take(len)?).map_err(|_| DecodeError)?;
            Wire::PromiseProof { heads, entry }
        }
        T_FRAME_SIG => Wire::FrameSig(FrameSig {
            signer: MemberKey(r.b32()?),
            frame: Frame(r.u64()?),
            digest: r.hash()?,
            root: r.hash()?,
            revision: r.u64()?,
            sig: r.sig()?,
        }),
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

    fn sample() -> Vec<Wire> {
        let h = |s: &[u8]| Hash::of("t", s);
        vec![
            Wire::Progress {
                stepped: Frame(1234),
                heads: vec![ChainHead {
                    chain: ChainId(h(b"c")),
                    author: MemberKey([5; 32]),
                    seq: 9,
                    entry: EntryRef(h(b"e")),
                }],
                lateness: vec![Lateness { author: MemberKey([4; 32]), chain: ChainId(h(b"l")), frames: 7, seq: 3 }],
            },
            Wire::Heads(Heads {
                author: MemberKey([5; 32]),
                next: Frame(77),
                back: Frame(70),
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
            Wire::FetchEntries(vec![EntryRef(h(b"1")), EntryRef(h(b"2"))]),
            Wire::Entries(Vec::new()),
            Wire::FetchRange { author: MemberKey([3; 32]), chain: ChainId(h(b"c")), from_seq: 7, count: 12 },
            Wire::RelayFor { author: MemberKey([3; 32]), on: true },
            Wire::RelayFor { author: MemberKey([4; 32]), on: false },
            Wire::RelayRefused { author: MemberKey([5; 32]) },
            {
                let keys = pe_seams::test_util::TestKeys::new(1, 1);
                let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 0);
                let entry = b.next(pe_seams::Class::Input, Frame(5), bytes::Bytes::from_static(b"x"));
                let author = keys.key(0);
                let chains = vec![ChainHead { chain: b.chain(), author, seq: 0, entry: EntryRef(h(b"e")) }];
                Wire::PromiseProof {
                    heads: Heads { author, next: Frame(9), back: Frame(0), chains, sig: Signature([7; 64]) },
                    entry,
                }
            },
        ]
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
