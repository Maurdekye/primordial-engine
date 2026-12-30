//! pe-agree's wire messages (Lane::Protocol) and their codec. Little-endian, length-checked, bounded counts: decoding
//! never panics, and refuses anything over the limits. Entries travel as `SignedEntry::encode` bytes.

use pe_seams::acting::{ActAt, ActPlaces, ActsOf, ActsThere, AskActs, MAX_ACT_RUNS};
use pe_seams::statement::{Lack, MAX_LACKS, MAX_THINGS, Short, Stated, With, are_places};
use pe_seams::told::{Cause, Leap, MAX_ASKED, MAX_SOUGHT, MAX_STATE, MAX_TOLD, Said, Seen, State, Told};
use pe_seams::{
    CellKey, ChainHead, ChainId, Class, EntryRef, Frame, Hash, LineId, MAX_MEMBERS, MemberKey, ObjectId, Signature,
    SignedEntry,
};

use crate::sigs::FrameSig;
use crate::statements::Statement;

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

/// What a [`Statement`]'s signer signs: a domain tag, the line, then the statement without its signature.
pub fn statement_signing_bytes(line: LineId, s: &Statement) -> Vec<u8> {
    let mut w = W(b"pe.agree.statement.v2".to_vec());
    w.b32(&line.0.0);
    w.statement(s);
    w.0
}

/// (Regions, step 5) How many entries of `author`'s own went to each of the others so far ([`crate::node`]'s `numbers`), and the
/// frame below which it stamps none any more. Signed, so that another may pass it on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counts {
    pub author: MemberKey,
    /// As [`Heads::back`].
    pub back: Frame,
    /// As [`Heads::next`], of the same moment.
    pub next: Frame,
    /// Below which frame the author states nothing ([`crate::statements::Statements::states_from`]): the one after `next` for as long as they load the domain, and from then on it stays.
    pub states: Frame,
    /// To whom, the frame at which they came in, and how many. At most [`MAX_COUNTED`].
    pub sent: Vec<(MemberKey, Frame, u64)>,
    pub sig: Signature,
}

/// The most receivers in one [`Counts`].
pub const MAX_COUNTED: usize = 64;

/// What a [`Counts`]' author signs: a domain tag, the line, then the counts without their signature.
pub fn counts_signing_bytes(line: LineId, c: &Counts) -> Vec<u8> {
    let mut w = W(b"pe.agree.counts.v2".to_vec());
    w.b32(&line.0.0);
    w.counts(c);
    w.0
}

/// Which games numbers are between: the author's and the receiver's, each by the frame it came in at, as its own announcements
/// say ([`Heads::back`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pair {
    pub author: Frame,
    pub to: Frame,
}

/// The most ranges of numbers in one ask.
pub const MAX_RANGES: usize = 64;

/// The entry at `seq` of its author's `chain` has this number, for whoever it went to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Named {
    pub number: u64,
    pub chain: ChainId,
    pub seq: u64,
}

/// Which part of all that is told anew a message has ([`Wire::Told`]): the `nr`th from 0 on, of `of`. `id` is the same in all of them, and another one each time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    pub id: u32,
    pub nr: u32,
    pub of: u32,
}

/// The most parts of one: with about 64 KB each, more than anybody may send at once.
pub const MAX_PARTS: u32 = 1 << 12;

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
    FetchRange {
        author: MemberKey,
        chain: ChainId,
        from_seq: u64,
        count: u32,
    },
    /// Unsigned, once a cut interval (F3 S2): the frame the sender's replica has stepped to, and the linked chain heads
    /// it holds beyond its final cut. The link authenticates the sender; a member that lies can only slow the cuts it
    /// could already stall by not voting. (S3 v1.17) `holds`: the packages the sender holds, at most [`MAX_HOLDS`]; an
    /// unsigned hint that only a current voter's counts (the coordinator's ruling B).
    /// (M2 F6) `heads`: the sender's receipts, the head it holds of each present member's current chain (what a
    /// leaver's `leave_settled` reads); `lateness`: its lateness reports, which votes carried before.
    Progress {
        stepped: Frame,
        heads: Vec<ChainHead>,
        lateness: Vec<Lateness>,
    },
    /// (scale fix 5.1) Ask the receiver to forward what it gets first-hand from `author` to the sender (`on`), or to
    /// stop (`!on`): the sender hears nothing directly from `author`. Entries come as [`Wire::Entries`], core
    /// messages as [`Wire::Relayed`].
    RelayFor {
        author: MemberKey,
        on: bool,
    },
    /// (scale fix 5.1) The receiver of a `RelayFor{author, on}` won't, or no longer will, forward `author`'s messages.
    RelayRefused {
        author: MemberKey,
    },
    /// (v0.1.3 P2-3) A head announcement, sent by its author to every other member.
    Heads(Heads),
    /// (M2 F1) A frame signature, sent by its signer to every other member ([`crate::sigs`]).
    FrameSig(FrameSig),
    /// (M2 F6, the coordinator's ruling on the hole scenario) Proof that `heads`' author broke its stamping promise:
    /// its signed announcement and its signed `entry` that contradicts it (beyond a named chain's head, or on a chain
    /// it didn't name, stamped below its next). Relayed like an equivocation, so every member raises the same
    /// `BrokenPromise`, not only the ones that hold the entry. Both signatures are the author's, so a relayer can only
    /// withhold it.
    PromiseProof {
        heads: Heads,
        entry: SignedEntry,
    },
    /// (Regions, step 3d) A member's statement about its part of the world, from its signer or passed on by another
    /// ([`crate::statements`]).
    Statement(Statement),
    /// (Regions, step 3) What `teller` tells `to` of things that come near them ([`crate::node`]'s `telling`). Unsigned: it is
    /// taken from its teller, or from whom the receiver asked to pass on what is theirs, and what was told is in the
    /// teller's signed statements. `anew`: all of it from that frame on, in place of what was told before; `part`: this is
    /// one part of that, and it counts once all of them are here.
    Told {
        teller: MemberKey,
        to: MemberKey,
        anew: Option<Frame>,
        part: Option<Part>,
        told: Vec<Told>,
    },
    /// (Regions, step 3) Ask for states by their hashes ([`pe_seams::told::state_hash`]), at most [`MAX_ASKED`].
    FetchStates(Vec<Hash>),
    /// (Regions, step 3) The answer: those the sender has.
    States(Vec<State>),
    /// (Regions, step R) Ask where the receiver last saw these things, at most [`MAX_SOUGHT`].
    Sought(Vec<ObjectId>),
    /// (Regions, step R) The answer, `None` for what the sender knows nothing of. A hint, so unsigned.
    Seen(Vec<(ObjectId, Option<Seen>)>),
    /// (Regions, step 5) Entries of `author`'s own for `to`, each with its number among all that went to them. `named`: what is
    /// under other numbers asked for, no longer in its memory. From its author, or from whom the receiver asked to pass on what
    /// is theirs.
    Numbered {
        author: MemberKey,
        to: MemberKey,
        pair: Pair,
        entries: Vec<(u64, SignedEntry)>,
        named: Vec<Named>,
    },
    /// (Regions, step 5) Asks `author` for the entries under these numbers for `by`, from the first to the last of each.
    FetchNumbers {
        author: MemberKey,
        by: MemberKey,
        pair: Pair,
        ranges: Vec<(u64, u64)>,
    },
    Counts(Counts),
    /// (Regions, step 5) Asks which entries act where both were: the sender's statements and the receiver's don't fit.
    FetchActs(AskActs),
    /// (Regions, step 5) The answer. Only names: what is new to whoever asked, they ask for by [`Wire::FetchRange`].
    Acts(ActsThere),
    /// (Every player holds the whole domain) Whoever joins asks the receiver what of its own `chain` past `after`, stamped before `before`, is for everybody ([`crate::node`]'s
    /// `for_all`).
    FetchForAll {
        chain: ChainId,
        after: u64,
        before: Frame,
    },
    ForAll(ForAll),
}

/// What of its sender's `chain` past `after` is for everybody, up to `through` (a place and the id of what is there): there is nothing else. `None` if the sender can't say. `more`: the next is asked for
/// from there. Unsigned: it is taken from the chain's author alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForAll {
    pub chain: ChainId,
    pub after: u64,
    pub through: Option<(u64, EntryRef)>,
    pub more: bool,
    pub entries: Vec<SignedEntry>,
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
const T_STATEMENT: u8 = 25;
// 26 and 27 are pe-diverge's to name for asking by place (regions, `_teams` note 12).
const T_TOLD: u8 = 28;
const T_STATES: u8 = 29;
const T_FETCH_STATES: u8 = 30;
const T_FETCH_NUMBERS: u8 = 31;
const T_SOUGHT: u8 = 32;
const T_SEEN: u8 = 33;
const T_NUMBERED: u8 = 34;
const T_COUNTS: u8 = 35;
const T_FETCH_ACTS: u8 = 36;
const T_ACTS: u8 = 37;
const T_FETCH_FOR_ALL: u8 = 38;
const T_FOR_ALL: u8 = 39;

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
    /// Seven bits a byte, the lowest first, the top bit on all but the last.
    fn var(&mut self, mut v: u128) {
        while v >= 0x80 {
            self.u8(v as u8 | 0x80);
            v >>= 7;
        }
        self.u8(v as u8);
    }
    fn signed_var(&mut self, v: i128) {
        self.var(((v << 1) ^ (v >> 127)) as u128);
    }
    fn short(&mut self, s: &Short) {
        self.0.extend_from_slice(&s.0);
    }
    fn things(&mut self, ids: &[ObjectId]) {
        self.var(ids.len() as u128);
        for id in ids {
            self.0.extend_from_slice(&id.to_u128().to_le_bytes());
        }
    }
    /// Places as steps from one to the next: those that miss much miss it around themselves.
    fn places(&mut self, all: &[Lack]) {
        self.var(all.len() as u128);
        let mut at = CellKey { level: 0, c: [0; 3] };
        for Lack { cell, within } in all {
            self.signed_var((i128::from(cell.level - at.level) << 1) | i128::from(*within));
            for (new, old) in cell.c.iter().zip(at.c) {
                self.signed_var(new - old);
            }
            at = *cell;
        }
    }
    fn statement(&mut self, s: &Statement) {
        let Stated { frame, settled, from, actions, common, with, lacks, open, more, vouched, copies } = &s.stated;
        self.b32(&s.signer.0);
        self.u64(s.number);
        self.u64(frame.0);
        self.var(u128::from(frame.0.saturating_sub(settled.0)));
        self.var(u128::from(frame.0.saturating_sub(from.0)));
        self.b32(&actions.0);
        self.short(common);
        self.u8(with.len() as u8);
        for With { member, both, left, told, got, acts, since } in with {
            self.b32(&member.0);
            for h in [both, left, told, got, acts] {
                self.short(h);
            }
            self.var(u128::from(since.0));
        }
        self.places(lacks);
        self.things(open);
        self.u8(u8::from(*more));
        self.things(vouched);
        self.var(copies.len() as u128);
        for (x, right) in copies {
            self.thing(x);
            self.var(u128::from(frame.0.saturating_sub(right.0)));
        }
    }
    fn thing(&mut self, x: &ObjectId) {
        self.0.extend_from_slice(&x.to_u128().to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    /// Frames as steps from one to the next: what is told together is of a few neighbouring ones.
    fn told(&mut self, all: &[Told]) {
        self.var(all.len() as u128);
        let mut last = 0;
        for Told { at, what, said, state, leap, apart } in all {
            self.signed_var(i128::from(at.0) - last);
            last = i128::from(at.0);
            self.thing(what);
            let Some(Said { hash, open, large }) = said else {
                self.u8(u8::from(*apart) << 5);
                continue;
            };
            let [open, has, leaps, large, apart] =
                [*open, state.is_some(), leap.is_some(), *large, *apart].map(u8::from);
            self.u8(1 | open << 1 | has << 2 | leaps << 3 | large << 4 | apart << 5);
            self.b32(&hash.0);
            if let Some(b) = state {
                self.bytes(b);
            }
            if let Some(Leap { from, cause }) = leap {
                self.signed_var(i128::from(from.level));
                from.c.iter().for_each(|c| self.signed_var(*c));
                match cause {
                    Cause::Script => self.u8(0),
                    Cause::Act { at, by } => {
                        self.u8(1);
                        self.b32(&at.author.0);
                        self.b32(&at.chain.0.0);
                        self.u64(at.seq);
                        self.thing(by);
                    }
                }
            }
        }
    }
    fn pair(&mut self, p: &Pair) {
        self.u64(p.author.0);
        self.u64(p.to.0);
    }
    /// All of it but the signature.
    fn counts(&mut self, c: &Counts) {
        self.b32(&c.author.0);
        self.u64(c.back.0);
        self.u64(c.next.0);
        self.u64(c.states.0);
        self.u32(c.sent.len() as u32);
        for (to, came_in, sent) in &c.sent {
            self.b32(&to.0);
            self.u64(came_in.0);
            self.u64(*sent);
        }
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
    /// Refuses one that is longer than it need be, so each number has one form.
    fn var(&mut self) -> Result<u128, DecodeError> {
        let mut v = 0u128;
        for shift in (0..128).step_by(7) {
            let b = self.u8()?;
            let part = u128::from(b & 0x7f);
            if (part << shift) >> shift != part {
                return Err(DecodeError);
            }
            v |= part << shift;
            if b < 0x80 {
                return if b == 0 && shift > 0 { Err(DecodeError) } else { Ok(v) };
            }
        }
        Err(DecodeError)
    }
    fn signed_var(&mut self) -> Result<i128, DecodeError> {
        let v = self.var()?;
        Ok((v >> 1) as i128 ^ -((v & 1) as i128))
    }
    fn var_count(&mut self, max: usize) -> Result<usize, DecodeError> {
        usize::try_from(self.var()?).ok().filter(|n| *n <= max).ok_or(DecodeError)
    }
    fn flag(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError),
        }
    }
    fn short(&mut self) -> Result<Short, DecodeError> {
        Ok(Short(self.take(16)?.try_into().map_err(|_| DecodeError)?))
    }
    fn things(&mut self) -> Result<Vec<ObjectId>, DecodeError> {
        let n = self.var_count(MAX_THINGS)?;
        let id = |r: &mut Self| {
            let b: [u8; 16] = r.take(16)?.try_into().map_err(|_| DecodeError)?;
            Ok(ObjectId::from_u128(u128::from_le_bytes(b)))
        };
        (0..n).map(|_| id(self)).collect()
    }
    fn places(&mut self) -> Result<Vec<Lack>, DecodeError> {
        let n = self.var_count(MAX_LACKS)?;
        let mut all = Vec::with_capacity(n);
        let mut at = CellKey { level: 0, c: [0; 3] };
        for _ in 0..n {
            let step = self.signed_var()?;
            let up = i32::try_from(step >> 1).map_err(|_| DecodeError)?;
            at.level = at.level.checked_add(up).ok_or(DecodeError)?;
            for c in &mut at.c {
                *c = c.checked_add(self.signed_var()?).ok_or(DecodeError)?;
            }
            all.push(Lack { cell: at, within: step & 1 == 1 });
        }
        Ok(all)
    }
    fn statement(&mut self) -> Result<Statement, DecodeError> {
        let (signer, number, frame) = (MemberKey(self.b32()?), self.u64()?, Frame(self.u64()?));
        let earlier = |r: &mut Self| -> Result<Frame, DecodeError> {
            let behind = u64::try_from(r.var()?).map_err(|_| DecodeError)?;
            Ok(Frame(frame.0.checked_sub(behind).ok_or(DecodeError)?))
        };
        let (settled, from) = (earlier(self)?, earlier(self)?);
        let (actions, common) = (self.hash()?, self.short()?);
        let n = usize::from(self.u8()?);
        if n >= MAX_MEMBERS {
            return Err(DecodeError);
        }
        let one = |r: &mut Self| {
            let member = MemberKey(r.b32()?);
            let [both, left, told, got, acts] = [r.short()?, r.short()?, r.short()?, r.short()?, r.short()?];
            let since = Frame(u64::try_from(r.var()?).map_err(|_| DecodeError)?);
            Ok(With { member, both, left, told, got, acts, since })
        };
        let with = (0..n).map(|_| one(self)).collect::<Result<_, _>>()?;
        let lacks = self.places()?;
        let (open, more, vouched) = (self.things()?, self.flag()?, self.things()?);
        let n = self.var_count(MAX_THINGS)?;
        let copies = (0..n).map(|_| Ok((self.thing()?, earlier(self)?))).collect::<Result<_, DecodeError>>()?;
        let stated = Stated { frame, settled, from, actions, common, with, lacks, open, more, vouched, copies };
        if !stated.is_well_formed(&signer) {
            return Err(DecodeError);
        }
        Ok(Statement { signer, number, stated, sig: self.sig()? })
    }
    fn thing(&mut self) -> Result<ObjectId, DecodeError> {
        let b: [u8; 16] = self.take(16)?.try_into().map_err(|_| DecodeError)?;
        Ok(ObjectId::from_u128(u128::from_le_bytes(b)))
    }
    fn state(&mut self) -> Result<std::sync::Arc<[u8]>, DecodeError> {
        let n = self.count(MAX_STATE)?;
        Ok(self.take(n)?.into())
    }
    fn leap(&mut self) -> Result<Leap, DecodeError> {
        let level = i32::try_from(self.signed_var()?).map_err(|_| DecodeError)?;
        let from = CellKey { level, c: [self.signed_var()?, self.signed_var()?, self.signed_var()?] };
        // What is reckoned with it later goes by that.
        let from = Some(from).filter(pe_seams::cubes::is_cube).ok_or(DecodeError)?;
        let cause = match self.u8()? {
            0 => Cause::Script,
            1 => {
                let at = ActAt { author: MemberKey(self.b32()?), chain: ChainId(self.hash()?), seq: self.u64()? };
                Cause::Act { at, by: self.thing()? }
            }
            _ => return Err(DecodeError),
        };
        Ok(Leap { from, cause })
    }
    fn told(&mut self) -> Result<Vec<Told>, DecodeError> {
        let n = self.var_count(MAX_TOLD)?;
        let mut last = 0i128;
        let mut one = |r: &mut Self| {
            last = last.checked_add(r.signed_var()?).ok_or(DecodeError)?;
            let (at, what) = (Frame(u64::try_from(last).map_err(|_| DecodeError)?), r.thing()?);
            let kind = r.u8()?;
            // What is too large to be sent isn't.
            if kind > 63 || kind & 31 != 0 && kind & 1 == 0 || kind & 20 == 20 {
                return Err(DecodeError);
            }
            let said = if kind & 1 == 0 {
                None
            } else {
                Some(Said { hash: r.hash()?, open: kind & 2 != 0, large: kind & 16 != 0 })
            };
            let state = if kind & 4 == 0 { None } else { Some(r.state()?) };
            let leap = if kind & 8 == 0 { None } else { Some(r.leap()?) };
            Ok(Told { at, what, said, state, leap, apart: kind & 32 != 0 })
        };
        (0..n).map(|_| one(self)).collect()
    }
    fn pair(&mut self) -> Result<Pair, DecodeError> {
        Ok(Pair { author: Frame(self.u64()?), to: Frame(self.u64()?) })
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
        Wire::Statement(s) => {
            w.u8(T_STATEMENT);
            w.statement(s);
            w.sig(&s.sig);
        }
        Wire::Told { teller, to, anew, part, told } => {
            w.u8(T_TOLD);
            w.b32(&teller.0);
            w.b32(&to.0);
            let part = part.filter(|_| anew.is_some());
            w.u8(u8::from(anew.is_some()) + u8::from(part.is_some()));
            if let Some(f) = anew {
                w.u64(f.0);
            }
            if let Some(p) = part {
                [p.id, p.nr, p.of].iter().for_each(|n| w.u32(*n));
            }
            w.told(told);
        }
        Wire::FetchStates(hashes) => {
            w.u8(T_FETCH_STATES);
            w.u32(hashes.len() as u32);
            hashes.iter().for_each(|h| w.b32(&h.0));
        }
        Wire::Sought(ids) => {
            w.u8(T_SOUGHT);
            w.things(ids);
        }
        Wire::Seen(all) => {
            w.u8(T_SEEN);
            w.var(all.len() as u128);
            for (id, seen) in all {
                w.thing(id);
                w.u8(u8::from(seen.is_some()));
                if let Some(Seen { cell, at }) = seen {
                    w.u8(cell.level as i8 as u8);
                    cell.c.iter().for_each(|c| w.signed_var(*c));
                    w.u64(at.0);
                }
            }
        }
        Wire::States(all) => {
            w.u8(T_STATES);
            w.u32(all.len() as u32);
            for State { at, what, bytes } in all {
                w.u64(at.0);
                w.thing(what);
                w.bytes(bytes);
            }
        }
        Wire::Numbered { author, to, pair, entries, named } => {
            w.u8(T_NUMBERED);
            w.b32(&author.0);
            w.b32(&to.0);
            w.pair(pair);
            w.u32(entries.len() as u32);
            for (n, e) in entries {
                w.u64(*n);
                let b = e.encode();
                w.u32(b.len() as u32);
                w.0.extend_from_slice(&b);
            }
            w.u32(named.len() as u32);
            for n in named {
                w.u64(n.number);
                w.b32(&n.chain.0.0);
                w.u64(n.seq);
            }
        }
        Wire::FetchNumbers { author, by, pair, ranges } => {
            w.u8(T_FETCH_NUMBERS);
            w.b32(&author.0);
            w.b32(&by.0);
            w.pair(pair);
            w.u32(ranges.len() as u32);
            for (a, b) in ranges {
                w.u64(*a);
                w.u64(*b);
            }
        }
        Wire::Counts(c) => {
            w.u8(T_COUNTS);
            w.counts(c);
            w.sig(&c.sig);
        }
        Wire::FetchActs(a) => {
            w.u8(T_FETCH_ACTS);
            w.u32(a.nr);
            w.u64(a.from.0);
            w.u64(a.to.0);
            match &a.places {
                ActPlaces::Both { wide } => w.u8(u8::from(*wide)),
                ActPlaces::In(cells) => {
                    w.u8(2);
                    w.places(cells);
                }
            }
        }
        Wire::FetchForAll { chain, after, before } => {
            w.u8(T_FETCH_FOR_ALL);
            w.b32(&chain.0.0);
            w.u64(*after);
            w.u64(before.0);
        }
        Wire::ForAll(ForAll { chain, after, through, more, entries }) => {
            w.u8(T_FOR_ALL);
            w.b32(&chain.0.0);
            w.u64(*after);
            // 0: they can't say. 1: that is all. 2: there is more.
            w.u8(through.map_or(0, |_| 1 + u8::from(*more)));
            if let Some((seq, id)) = through {
                w.u64(*seq);
                w.b32(&id.0.0);
            }
            w.u32(entries.len() as u32);
            for e in entries {
                let b = e.encode();
                w.u32(b.len() as u32);
                w.0.extend_from_slice(&b);
            }
        }
        Wire::Acts(ActsThere { nr, upto, acts }) => {
            w.u8(T_ACTS);
            w.u32(*nr);
            w.u64(upto.0);
            w.u32(acts.len() as u32);
            for ActsOf { author, chain, runs } in acts {
                w.b32(&author.0);
                w.b32(&chain.0.0);
                w.u32(runs.len() as u32);
                for (a, b) in runs {
                    w.u64(*a);
                    w.u64(*b);
                }
            }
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

/// A message's bytes by what they are for ([`weigh`]). Together they are the whole message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Weight {
    /// Agreement's own: how far everybody is, signatures, what is missing.
    pub statements: u64,
    /// Entries of players' inputs, which are hands nearly always.
    pub hands: u64,
    /// Every other entry: edits, roles, joins and leaves.
    pub actions: u64,
}

/// What an encoded message's bytes are for, without decoding it: nothing here is checked, and bytes that aren't one of
/// pe-agree's messages count as statements.
pub fn weigh(bytes: &[u8]) -> Weight {
    let mut w = Weight::default();
    let mut left = bytes.len() as u64;
    if bytes.first() == Some(&T_ENTRIES) {
        // The tag and the count go with the first entry.
        let (mut r, mut head) = (bytes.get(5..).unwrap_or_default(), 5);
        while let Some((len, rest)) = r.split_first_chunk::<4>() {
            let len = u32::from_le_bytes(*len) as usize;
            let Some((entry, rest)) = rest.split_at_checked(len) else { break };
            let to = if SignedEntry::class_of(entry) == Some(Class::Input) { &mut w.hands } else { &mut w.actions };
            let n = head + 4 + len as u64;
            *to += n;
            left -= n;
            (r, head) = (rest, 0);
        }
    }
    w.statements = left;
    w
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
        T_NUMBERED => {
            let (author, to, pair) = (MemberKey(r.b32()?), MemberKey(r.b32()?), r.pair()?);
            let n = r.count(MAX_FETCH)?;
            let mut entries = Vec::with_capacity(n);
            for _ in 0..n {
                let (number, len) = (r.u64()?, r.u32()? as usize);
                entries.push((number, SignedEntry::decode(r.take(len)?).map_err(|_| DecodeError)?));
            }
            let n = r.count(MAX_FETCH)?;
            let one = |r: &mut R| Ok(Named { number: r.u64()?, chain: ChainId(r.hash()?), seq: r.u64()? });
            let named = (0..n).map(|_| one(&mut r)).collect::<Result<_, DecodeError>>()?;
            Wire::Numbered { author, to, pair, entries, named }
        }
        T_FETCH_NUMBERS => {
            let (author, by, pair) = (MemberKey(r.b32()?), MemberKey(r.b32()?), r.pair()?);
            let n = r.count(MAX_RANGES)?;
            let ranges = (0..n).map(|_| Ok((r.u64()?, r.u64()?))).collect::<Result<_, DecodeError>>()?;
            Wire::FetchNumbers { author, by, pair, ranges }
        }
        T_COUNTS => {
            let (author, back, next) = (MemberKey(r.b32()?), Frame(r.u64()?), Frame(r.u64()?));
            let states = Frame(r.u64()?);
            let n = r.count(MAX_COUNTED)?;
            let one = |r: &mut R| Ok((MemberKey(r.b32()?), Frame(r.u64()?), r.u64()?));
            let sent = (0..n).map(|_| one(&mut r)).collect::<Result<_, DecodeError>>()?;
            Wire::Counts(Counts { author, back, next, states, sent, sig: r.sig()? })
        }
        T_FETCH_ACTS => {
            let (nr, from, to) = (r.u32()?, Frame(r.u64()?), Frame(r.u64()?));
            let places = match r.u8()? {
                wide @ (0 | 1) => ActPlaces::Both { wide: wide == 1 },
                2 => {
                    let cells = r.places()?;
                    if !are_places(&cells) {
                        return Err(DecodeError);
                    }
                    ActPlaces::In(cells)
                }
                _ => return Err(DecodeError),
            };
            Wire::FetchActs(AskActs { nr, from, to, places })
        }
        T_FETCH_FOR_ALL => Wire::FetchForAll { chain: ChainId(r.hash()?), after: r.u64()?, before: Frame(r.u64()?) },
        T_FOR_ALL => {
            let (chain, after) = (ChainId(r.hash()?), r.u64()?);
            let says = r.u8()?;
            let through = match says {
                0 => None,
                1 | 2 => Some((r.u64()?, EntryRef(r.hash()?))),
                _ => return Err(DecodeError),
            };
            let n = r.count(MAX_FETCH)?;
            // Whoever can't say sends nothing, and nobody says that there is less than was asked after.
            if through.map_or(n > 0, |(seq, _)| seq < after) {
                return Err(DecodeError);
            }
            let mut entries = Vec::with_capacity(n);
            for _ in 0..n {
                let len = r.u32()? as usize;
                entries.push(SignedEntry::decode(r.take(len)?).map_err(|_| DecodeError)?);
            }
            Wire::ForAll(ForAll { chain, after, through, more: says == 2, entries })
        }
        T_ACTS => {
            let (nr, upto) = (r.u32()?, Frame(r.u64()?));
            // As many runs in all as in one answer, however they are spread over the chains.
            let mut left = MAX_ACT_RUNS;
            let mut all = Vec::new();
            for _ in 0..r.count(MAX_ACT_RUNS)? {
                let (author, chain) = (MemberKey(r.b32()?), ChainId(r.hash()?));
                let n = r.count(left)?;
                left -= n;
                let runs = (0..n).map(|_| Ok((r.u64()?, r.u64()?))).collect::<Result<_, DecodeError>>()?;
                all.push(ActsOf { author, chain, runs });
            }
            let there = ActsThere { nr, upto, acts: all };
            // A run is two numbers however many entries it names, and each of them is looked up: no answer names more than that.
            let backwards = there.acts.iter().flat_map(|a| &a.runs).any(|(first, last)| first > last);
            if backwards || there.named() > MAX_ACT_RUNS as u64 {
                return Err(DecodeError);
            }
            Wire::Acts(there)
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
        T_STATEMENT => Wire::Statement(r.statement()?),
        T_TOLD => {
            let (teller, to) = (MemberKey(r.b32()?), MemberKey(r.b32()?));
            let kind = r.u8()?;
            let anew = match kind {
                0 => None,
                1 | 2 => Some(Frame(r.u64()?)),
                _ => return Err(DecodeError),
            };
            let part = if kind == 2 { Some(Part { id: r.u32()?, nr: r.u32()?, of: r.u32()? }) } else { None };
            if part.is_some_and(|p| p.nr >= p.of || !(2..=MAX_PARTS).contains(&p.of)) {
                return Err(DecodeError);
            }
            Wire::Told { teller, to, anew, part, told: r.told()? }
        }
        T_FETCH_STATES => {
            let n = r.count(MAX_ASKED)?;
            Wire::FetchStates((0..n).map(|_| r.hash()).collect::<Result<_, _>>()?)
        }
        T_SOUGHT => {
            let n = r.var_count(MAX_SOUGHT)?;
            Wire::Sought((0..n).map(|_| r.thing()).collect::<Result<_, _>>()?)
        }
        T_SEEN => {
            let n = r.var_count(MAX_SOUGHT)?;
            let seen = |r: &mut R| {
                let level = i32::from(r.u8()? as i8);
                let cell = CellKey { level, c: [r.signed_var()?, r.signed_var()?, r.signed_var()?] };
                let there = cell != pe_seams::cubes::EVERYTHING && pe_seams::cubes::is_cube(&cell);
                if there { Ok(Seen { cell, at: Frame(r.u64()?) }) } else { Err(DecodeError) }
            };
            let one = |r: &mut R| Ok((r.thing()?, if r.flag()? { Some(seen(r)?) } else { None }));
            Wire::Seen((0..n).map(|_| one(&mut r)).collect::<Result<_, DecodeError>>()?)
        }
        T_STATES => {
            let n = r.count(MAX_ASKED)?;
            let one = |r: &mut R| Ok(State { at: Frame(r.u64()?), what: r.thing()?, bytes: r.state()? });
            Wire::States((0..n).map(|_| one(&mut r)).collect::<Result<_, DecodeError>>()?)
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

    fn statement() -> Statement {
        let lack = |level, c, within| Lack { cell: CellKey { level, c }, within };
        let with = |n: u8| With {
            member: MemberKey([n; 32]),
            both: Short([n; 16]),
            left: Short([n + 4; 16]),
            told: Short([n + 1; 16]),
            got: Short([n + 2; 16]),
            acts: Short([n + 3; 16]),
            since: Frame(u64::from(n) / 8 * 300),
        };
        let stated = Stated {
            frame: Frame(360),
            settled: Frame(300),
            from: Frame(180),
            actions: Hash::of("t", b"a"),
            common: Short([9; 16]),
            with: vec![with(1), with(8)],
            lacks: pe_seams::statement::outermost([
                lack(-5, [3, -1, 1 << 40], true),
                lack(-5, [4, -1, 1 << 40], false),
                lack(2, [-9, 0, 77], true),
                lack(-40, [-(1 << 80), 5, 0], false),
            ]),
            open: vec![ObjectId::from_u128(5), ObjectId::from_u128(u128::MAX)],
            more: true,
            vouched: vec![ObjectId::from_u128(6)],
            copies: vec![(ObjectId::from_u128(7), Frame(311)), (ObjectId::from_u128(9), Frame(0))],
        };
        Statement { signer: MemberKey([5; 32]), number: (3 << 32) | 4, stated, sig: Signature([8; 64]) }
    }

    /// A line signs what it says and where: another line, signer, number or frame is signed anew.
    #[test]
    fn a_statement_s_signed_bytes_name_all_of_it() {
        let line = LineId(Hash::of("t", b"line"));
        let first = statement_signing_bytes(line, &statement());
        type Change = fn(&mut Statement);
        let changes: [Change; 14] = [
            |s| s.signer = MemberKey([6; 32]),
            |s| s.number += 1,
            |s| s.stated.frame = Frame(378),
            |s| s.stated.settled = Frame(301),
            |s| s.stated.from = Frame(198),
            |s| s.stated.with[1].got = Short([0; 16]),
            |s| s.stated.with[1].acts = Short([0; 16]),
            |s| s.stated.with[1].left = Short([0; 16]),
            |s| s.stated.with[1].since = Frame(299),
            |s| s.stated.lacks[0].within ^= true,
            |s| s.stated.more = false,
            |s| s.stated.vouched.clear(),
            |s| s.stated.copies.clear(),
            |s| s.stated.copies[0].1 = Frame(312),
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut s = statement();
            change(&mut s);
            assert_ne!(statement_signing_bytes(line, &s), first, "change {i}");
        }
        assert_ne!(statement_signing_bytes(LineId(Hash::of("t", b"other")), &statement()), first);
        let mut s = statement();
        s.sig = Signature([1; 64]);
        assert_eq!(statement_signing_bytes(line, &s), first);
    }

    /// Somebody who has just come somewhere names the cells of every level around them, and that stays small.
    #[test]
    fn many_places_take_few_bytes() {
        let mut lacks = Vec::new();
        for level in -9i32..-5 {
            let c = |x: i128| (1i128 << 30 << (-5 - level)) + x;
            lacks.extend(
                (0..125)
                    .map(|n| Lack { cell: CellKey { level, c: [c(n % 5), c(n / 5 % 5), c(n / 25)] }, within: false }),
            );
        }
        let mut s = statement();
        s.stated.lacks = pe_seams::statement::outermost(lacks);
        assert_eq!(s.stated.lacks.len(), 500);
        let bytes = encode(&Wire::Statement(s.clone())).len() - encode(&Wire::Statement(statement())).len();
        assert!(bytes < 500 * 5, "{bytes} bytes");
        assert_eq!(decode(&encode(&Wire::Statement(s.clone()))), Ok(Wire::Statement(s)));
    }

    /// (@engine-architect) A statement with as many guesses as there may be, as many vouched for and as many copies goes there and back, and takes a fifth of the largest message.
    #[test]
    fn a_statement_with_all_the_things_it_may_name_fits() {
        let all = |from: u128| (from..).take(MAX_THINGS).map(|n| ObjectId::from_u128(n << 64)).collect::<Vec<_>>();
        let mut s = statement();
        (s.stated.open, s.stated.vouched) = (all(1), all(9_000));
        s.stated.copies = all(18_000).into_iter().map(|x| (x, Frame(0))).collect();
        let bytes = encode(&Wire::Statement(s.clone()));
        println!("{} bytes", bytes.len());
        assert!(bytes.len() < pe_seams::MAX_PAYLOAD / 5, "{} bytes", bytes.len());
        assert_eq!(decode(&bytes), Ok(Wire::Statement(s.clone())));
        s.stated.open.push(ObjectId::from_u128(u128::MAX));
        assert_eq!(decode(&encode(&Wire::Statement(s))), Err(DecodeError), "one too many");
    }

    #[test]
    fn a_number_has_one_form() {
        for v in [0, 1, -1, 63, 64, -65, i128::from(i64::MAX), i128::MAX, i128::MIN] {
            let mut w = W(Vec::new());
            w.signed_var(v);
            assert_eq!(R(&w.0).signed_var(), Ok(v));
        }
        assert_eq!(R(&[0x80, 0]).var(), Err(DecodeError), "longer than it need be");
        assert_eq!(R(&[0xff; 19]).var(), Err(DecodeError), "larger than there is");
    }

    /// With a frame before the one before it, a guess, and one taken back.
    fn told() -> Vec<Told> {
        let one = |at, what, said, state: Option<&[u8]>| Told {
            at: Frame(at),
            what: ObjectId::from_u128(what),
            said,
            state: state.map(Into::into),
            leap: None,
            apart: false,
        };
        let from = CellKey { level: -3, c: [-1, 0, i128::from(i64::MAX)] };
        let at = ActAt { author: MemberKey([5; 32]), chain: ChainId(Hash([6; 32])), seq: 1 << 40 };
        let leaps = |cause, t| Told { leap: Some(Leap { from, cause }), ..t };
        let said = |n: u8, open| Some(Said { hash: Hash([n; 32]), open, large: n == 2 });
        vec![
            one(700, 1, said(1, false), Some(&[7; 9])),
            one(701, 2, said(2, true), None),
            one(699, u128::MAX, None, None),
            one(u64::MAX, 3, said(3, true), Some(&[])),
            leaps(Cause::Script, one(5, 4, said(4, false), None)),
            leaps(Cause::Act { at, by: ObjectId::from_u128(9) }, one(5, 5, said(5, true), Some(&[1]))),
            Told { apart: true, ..one(6, 6, said(6, false), Some(&[7])) },
            Told { apart: true, ..one(6, 7, None, None) },
        ]
    }

    /// A leap from a cell there can't be is refused: what is reckoned with it would overflow.
    #[test]
    fn a_leap_comes_from_a_cell_there_is() {
        let told = |level, x| {
            let leap = Some(Leap { from: CellKey { level, c: [x, 0, 0] }, cause: Cause::Script });
            let said = Some(Said { hash: Hash([1; 32]), open: false, large: false });
            let one = Told { at: Frame(1), what: ObjectId::from_u128(1), said, state: None, leap, apart: false };
            encode(&Wire::Told {
                teller: MemberKey([1; 32]),
                to: MemberKey([2; 32]),
                anew: None,
                part: None,
                told: vec![one],
            })
        };
        assert!(decode(&told(5, -7)).is_ok());
        for (level, x) in [(5, i128::MAX), (5, i128::MIN), (i32::MAX, 0), (i32::MIN, 0)] {
            assert_eq!(decode(&told(level, x)), Err(DecodeError), "{level} {x}");
        }
    }

    /// Kinds that say something twice are refused: open or with a state, and yet taken back; too large, and yet with a state.
    #[test]
    fn what_is_taken_back_says_nothing_else() {
        let one =
            Told { at: Frame(1), what: ObjectId::from_u128(1), said: None, state: None, leap: None, apart: false };
        let (a, b) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let mut bytes = encode(&Wire::Told { teller: a, to: b, anew: None, part: None, told: vec![one] });
        assert_eq!(bytes.pop(), Some(0));
        for kind in [2, 4, 6, 8, 16, 21, 34, 40, 64] {
            let bad = [&bytes[..], &[kind], &[0; 40]].concat();
            assert_eq!(decode(&bad), Err(DecodeError), "{kind}");
        }
        for large in [false, true] {
            let said = Some(Said { hash: Hash([1; 32]), open: false, large });
            let state = Some([7; 9][..].into());
            let one = Told { at: Frame(1), what: ObjectId::from_u128(1), said, state, leap: None, apart: false };
            let got = decode(&encode(&Wire::Told { teller: a, to: b, anew: None, part: None, told: vec![one] }));
            assert_eq!(got.is_err(), large, "a state of something that is said to be too large: {large}");
        }
    }

    fn counts() -> Counts {
        let sent = vec![(MemberKey([1; 32]), Frame(0), 12), (MemberKey([2; 32]), Frame(640), 0)];
        Counts {
            author: MemberKey([3; 32]),
            back: Frame(7),
            next: Frame(900),
            states: Frame(30),
            sent,
            sig: Signature([8; 64]),
        }
    }

    #[test]
    fn the_signed_bytes_of_counts_name_all_of_them() {
        let line = LineId(Hash::of("t", b"line"));
        let first = counts_signing_bytes(line, &counts());
        type Change = fn(&mut Counts);
        let changes: [Change; 7] = [
            |c| c.author = MemberKey([4; 32]),
            |c| c.back = Frame(8),
            |c| c.next = Frame(901),
            |c| c.states = Frame(31),
            |c| c.sent[0].2 += 1,
            |c| c.sent[1].1 = Frame(0),
            |c| c.sent.truncate(1),
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut c = counts();
            change(&mut c);
            assert_ne!(counts_signing_bytes(line, &c), first, "change {i}");
        }
        assert_ne!(counts_signing_bytes(LineId(Hash::of("t", b"other")), &counts()), first);
    }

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
            Wire::FetchForAll { chain: ChainId(h(b"c")), after: 7, before: Frame(12) },
            Wire::ForAll(ForAll {
                chain: ChainId(h(b"c")),
                after: 7,
                through: Some((9, EntryRef(h(b"e")))),
                more: true,
                entries: Vec::new(),
            }),
            Wire::ForAll(ForAll { chain: ChainId(h(b"c")), after: 7, through: None, more: false, entries: Vec::new() }),
            Wire::RelayFor { author: MemberKey([3; 32]), on: true },
            Wire::RelayFor { author: MemberKey([4; 32]), on: false },
            Wire::RelayRefused { author: MemberKey([5; 32]) },
            Wire::Statement(statement()),
            Wire::Told {
                teller: MemberKey([1; 32]),
                to: MemberKey([2; 32]),
                anew: Some(Frame(3)),
                part: None,
                told: told(),
            },
            Wire::Told {
                teller: MemberKey([1; 32]),
                to: MemberKey([2; 32]),
                anew: Some(Frame(3)),
                part: Some(Part { id: u32::MAX, nr: 2, of: 3 }),
                told: told(),
            },
            Wire::Told { teller: MemberKey([1; 32]), to: MemberKey([2; 32]), anew: None, part: None, told: Vec::new() },
            Wire::FetchStates(vec![h(b"3"), h(b"4")]),
            Wire::Sought(vec![ObjectId::from_u128(5), ObjectId::from_u128(3)]),
            Wire::Seen(vec![
                (ObjectId::from_u128(5), None),
                (
                    ObjectId::from_u128(3),
                    Some(Seen { cell: CellKey { level: -5, c: [-7, 0, 1 << 40] }, at: Frame(77) }),
                ),
            ]),
            Wire::FetchNumbers {
                author: MemberKey([1; 32]),
                by: MemberKey([2; 32]),
                pair: Pair { author: Frame(3), to: Frame(4) },
                ranges: vec![(5, 5), (7, u64::MAX)],
            },
            Wire::Counts(counts()),
            Wire::FetchActs(AskActs { nr: 7, from: Frame(3), to: Frame(9), places: ActPlaces::Both { wide: true } }),
            Wire::FetchActs(AskActs {
                nr: u32::MAX,
                from: Frame(3),
                to: Frame(u64::MAX),
                places: ActPlaces::In(pe_seams::statement::outermost([
                    Lack { cell: CellKey { level: -5, c: [3, -1, 0] }, within: true },
                    Lack { cell: CellKey { level: -7, c: [-40, 2, 9] }, within: false },
                ])),
            }),
            Wire::Acts(ActsThere {
                nr: 7,
                upto: Frame(9),
                acts: vec![
                    ActsOf { author: MemberKey([1; 32]), chain: ChainId(h(b"c")), runs: vec![(1, 4), (7, 7)] },
                    ActsOf { author: MemberKey([2; 32]), chain: ChainId(h(b"d")), runs: vec![] },
                ],
            }),
            {
                let keys = pe_seams::test_util::TestKeys::new(1, 1);
                let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 0);
                let entry = b.next(pe_seams::Class::Input, Frame(5), bytes::Bytes::from_static(b"x"));
                let (author, to, pair) = (keys.key(0), MemberKey([2; 32]), Pair::default());
                let named = vec![Named { number: 9, chain: b.chain(), seq: 3 }];
                Wire::Numbered { author, to, pair, entries: vec![(8, entry)], named }
            },
            Wire::States(vec![State { at: Frame(9), what: ObjectId::from_u128(5), bytes: [1, 2, 3][..].into() }]),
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

    /// Every byte of a message is counted once, an entry's by its class whatever its place in the chain.
    #[test]
    fn a_message_is_weighed_by_what_it_is_for() {
        let keys = pe_seams::test_util::TestKeys::new(1, 1);
        let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 0);
        let mut next = |c, n: usize| b.next(c, Frame(5), bytes::Bytes::from(vec![7; n]));
        let entries =
            [next(Class::Edit, 90), next(Class::Input, 20), next(Class::Governance, 3), next(Class::Input, 0)];
        let size = |i: usize| entries[i].encode().len() as u64 + 4;
        let whole = encode(&Wire::Entries(entries.to_vec()));
        let w = weigh(&whole);
        assert_eq!((w.statements, w.hands), (0, size(1) + size(3)));
        assert_eq!(w.actions, 5 + size(0) + size(2), "the tag and the count go with the first");
        for m in sample().iter().map(encode).chain([whole]) {
            for n in 0..=m.len() {
                let w = weigh(&m[..n]);
                assert_eq!(w.statements + w.hands + w.actions, n as u64);
            }
            if m[0] != T_ENTRIES {
                assert_eq!(weigh(&m).statements, m.len() as u64);
            }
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

    /// A few bytes can't have somebody look for any number of entries: an answer names as many as one can hold, in all.
    #[test]
    fn an_answer_that_names_more_entries_than_one_holds_is_refused() {
        let most = MAX_ACT_RUNS as u64;
        let takes = |all: &[&[(u64, u64)]]| {
            let of = |runs: &&[(u64, u64)]| {
                let (author, chain) = (MemberKey([1; 32]), ChainId(Hash([2; 32])));
                ActsOf { author, chain, runs: runs.to_vec() }
            };
            let w = Wire::Acts(ActsThere { nr: u32::MAX, upto: Frame(9), acts: all.iter().map(of).collect() });
            decode(&encode(&w)).is_ok()
        };
        assert!(takes(&[&[(5, most + 4)]]) && takes(&[&[(1, 96)], &[(1, 1), (3, most - 95)]]));
        assert!(!takes(&[&[(5, most + 5)]]) && !takes(&[&[(1, 97)], &[(1, 1), (3, most - 95)]]));
        assert!(!takes(&[&[(0, u64::MAX)]]) && !takes(&[&[(1, u64::MAX), (1, u64::MAX)]]), "too many to count");
        assert!(!takes(&[&[(3, 2)]]), "backwards");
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
