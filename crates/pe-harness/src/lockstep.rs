//! `LockstepAgreement`: the lockstep mock behind S3's [`Agreement`] and [`EntrySource`] (DESIGN.md 12, M0 step 2; M2
//! F6 H, no vote).
//!
//! It exists only to test the harness and the node driver over the real seam traits, and is never a reference for
//! pe-agree. Since M2 F6 there is no vote and nothing is final: a frame is **settled** below h.
//! - **Entries** are S1's signed entries, verified with test_util's [`TestKeys`]. Two different entries at one
//!   (chain, seq) are an equivocation. An entry stamped below an earlier stamp of its chain is predicted absent, and
//!   reported void (`BackStamped`) once the frame it would apply in settles.
//! - **Dissemination** (S3's line, coordinator): each new valid entry is relayed once (the fast path),
//!   and a member that lacks an entry a known mark names fetches it by name from the others (the guarantee).
//! - **Settling, unanimous on purpose:** every `cadence_ns` (a duration, converted at the clock's rate) each member
//!   sends a signed mark naming the last entry stamped below the grid frame `f` in the contiguous held prefix of its
//!   own chain. Once every member's mark for `f` is known and every entry they name is held, `f` settles: h moves to
//!   `f` ([`EntrySource::horizon`]). One silent member stops it, so P8 still bites: the mock reports `Paused` once
//!   the settled frame lags its clock by more than the old 2 s window.
//! - **Served:** an entry stamped below the settled frame that no settled mark covers (it reached the author's
//!   chain after the mark) is held and never served, with no event: it can't change a settled frame.
//! - **Frame signatures** ([`Agreement::sign_frame`]): a member signs its state at a signature frame and sends it to
//!   the others. Each pair of members is compared on the frames both signed: with equal digests, equal roots are in
//!   step and different roots are desynced; digests that differ for [`CATCHING_UP_PERIODS`] frames are catching up.
//!   Pair changes are [`SigEvent::Pair`]s; [`Agreement::pair_states`] answers the current states.
//! - **Wire:** a tag byte, then an entry (S1's encoding), a mark, a fetch or a frame signature. Marks and signatures
//!   are signed by their author and must come from it. A fault blames the sender, except an equivocation, which the
//!   two signed entries prove against their author. `receive` never panics; bad bytes are a [`Fault`] and an event.
//! - **The vote's seam methods** (`wants_roots`, `vote`, `final_cut`, `final_entries` and the rest the seam commit
//!   names) answer nothing until F6's removal commit deletes them.

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use pe_seams::test_util::{TestKeys, TestSigner};
use pe_seams::{
    AgreeEvent, AgreeStats, Agreement, CATCHING_UP_PERIODS, ChainHead, ChainId, Cut, CutRef, Entry, EntryRef,
    EntrySource, Fault, FaultKind, FinalCut, Frame, FrameClock, Hash, HostTime, Lane, LineId, MemberKey, Outgoing,
    PairState, PairView, PeerId, SelfTest, SigEvent, SigPoint, Signature, SignedEntry, Signer, SubmitError, Verifier,
    VoidReason, VoteResult, is_sig_frame,
};

/// The final frame lagging the clock by more than this makes the mock pause: the old 2 s window.
pub const WINDOW_NS: i64 = 2_000_000_000;

/// The signature interval the lockstep harness uses unless told otherwise: every 24 frames, above the driver's
/// signing gap at 60 Hz (`pe_replica::drive::sign_gap`, 20 frames), so signatures keep up with the settled frame.
pub const SIG_EVERY: u64 = 24;

const TAG_ENTRY: u8 = 1;
const TAG_MARK: u8 = 2;
const TAG_FETCH: u8 = 4;
const TAG_SIG: u8 = 5;
const SIG_CONTEXT: &[u8] = b"pe.mock.lockstep\0";

type Head = Option<(ChainId, u64, EntryRef)>;

pub struct LockstepAgreement {
    /// Relay each new entry once (the default). Off, the mock has no way to bring an entry to a member its author
    /// skipped: probe-d1's relay-off run uses that to test pe-agree's fetch path (coordinator).
    pub relay: bool,
    /// Fetch what a known cut names and this member lacks (the default). Off together with `relay`, the mock cannot
    /// disseminate at all: probe-d1's control that the probe sees the stall.
    pub fetch: bool,
    /// The mock's planted defect for P15s's control: settle a frame without holding what its marks name (the d1
    /// defect's shape). Off by default.
    pub settle_without_holding: bool,
    /// Retention. Off by default: every frame is kept. On, every frame below the newest signature frame the replica
    /// signed is trimmed ([`Agreement::sign_frame`]): below it nothing is read again.
    pub trim_below_signed: bool,
    /// Retention's time cap, in frames: at each tick, frames older than `now - cap` are trimmed, the floor or not.
    pub trim_cap: Option<u64>,
    /// The planted defect for the retention control: `kept_from` answers frame 0 whatever was trimmed. Off by default.
    pub kept_from_lies: bool,
    /// The signature interval (`pe_seams::is_sig_frame`): a signature off it is ignored.
    pub sig_interval: u64,
    /// A second retention defect: this one frame is no longer kept, whatever `kept_from` says. Off by default.
    pub drop_frame: Option<u64>,
    /// Frames below this are no longer kept.
    kept: u64,
    keys: TestKeys,
    signer: TestSigner,
    me: MemberKey,
    members: Vec<MemberKey>,
    line: LineId,
    cadence_ns: i64,
    /// Frames per cut, fixed at the first tick from the clock's rate.
    k: u64,
    /// My chain: its id and its last (seq, id).
    own: Option<(ChainId, u64, EntryRef)>,
    held: BTreeMap<(ChainId, u64), SignedEntry>,
    /// Entries predicted absent: back-stamped in their chain.
    absent: BTreeSet<EntryRef>,
    /// Voids already reported.
    reported: BTreeSet<EntryRef>,
    /// The reason each voided entry was voided for, as `AgreeEvent::Voided` gave it: `void_reason`'s answer (S2 v1.5).
    /// Kept for the whole session (a test's), so it answers below `kept_from` too.
    void_reasons: BTreeMap<EntryRef, VoidReason>,
    /// Uncovered entries stamped below the settled frame: held, never served, not void.
    parked: BTreeSet<EntryRef>,
    /// When each missing (chain, seq) was last asked for, in frames.
    asked: BTreeMap<(ChainId, u64), u64>,
    at: BTreeMap<u64, Vec<SignedEntry>>,
    arrived: BTreeMap<EntryRef, HostTime>,
    marks: BTreeMap<u64, BTreeMap<MemberKey, Head>>,
    /// The frame of the last cut I marked (0: none).
    marked: u64,
    /// The settled frame (h) and the newest settled cut (every member's mark there).
    settled: u64,
    settled_cut: Option<Cut>,
    /// Frame signatures: each frame's (digest, root) by signer.
    sigs: BTreeMap<u64, BTreeMap<MemberKey, (Hash, Hash)>>,
    /// The newest frame I signed.
    signed: Option<u64>,
    /// Each pair's state as last reported (the lower key first).
    pairs: BTreeMap<(MemberKey, MemberKey), PairState>,
    sig_events: Vec<SigEvent>,
    outbox: Vec<Outgoing>,
    changed: Option<u64>,
    events: Vec<AgreeEvent>,
    now_frame: u64,
    rate_hz: u32,
    paused: bool,
}

impl LockstepAgreement {
    /// Member `i` of `keys` (an index into `keys`, not the sorted order), on the origin line.
    pub fn new(keys: &TestKeys, i: usize, cadence_ns: i64) -> Self {
        Self {
            relay: true,
            fetch: true,
            settle_without_holding: false,
            trim_below_signed: false,
            trim_cap: None,
            kept_from_lies: false,
            sig_interval: SIG_EVERY,
            drop_frame: None,
            kept: 0,
            keys: keys.clone(),
            signer: keys.signer(i),
            me: keys.key(i),
            members: keys.sorted_keys(),
            line: LineId::origin(),
            cadence_ns: cadence_ns.max(1),
            k: 0,
            own: None,
            held: BTreeMap::new(),
            absent: BTreeSet::new(),
            reported: BTreeSet::new(),
            void_reasons: BTreeMap::new(),
            parked: BTreeSet::new(),
            asked: BTreeMap::new(),
            at: BTreeMap::new(),
            arrived: BTreeMap::new(),
            marks: BTreeMap::new(),
            marked: 0,
            settled: 0,
            settled_cut: None,
            sigs: BTreeMap::new(),
            signed: None,
            pairs: BTreeMap::new(),
            sig_events: Vec::new(),
            outbox: Vec::new(),
            changed: None,
            events: Vec::new(),
            now_frame: 0,
            rate_hz: 60,
            paused: false,
        }
    }

    /// The message that carries `e`: what an adversary sends to deliver an entry it built itself (the mock's side of
    /// pe-agree's test-util codec).
    pub fn entry_message(e: &SignedEntry) -> Vec<u8> {
        let mut bytes = vec![TAG_ENTRY];
        bytes.extend(e.encode());
        bytes
    }

    /// The entry an `entry_message` carries, if `bytes` is one: the recorder's view of what a member holds.
    pub fn decode_entry_message(bytes: &[u8]) -> Option<SignedEntry> {
        match bytes.split_first() {
            Some((&TAG_ENTRY, body)) => SignedEntry::decode(body).ok(),
            _ => None,
        }
    }

    /// The genesis cut's address: height 0, frame 0, nothing included.
    pub fn genesis(&self) -> CutRef {
        CutRef { line: self.line, height: 0, frame: Frame(0) }
    }

    /// The settled frame: h. Every entry stamped below it that will ever be served here is held and served.
    pub fn settled_frame(&self) -> Frame {
        Frame(self.settled)
    }

    fn touch(&mut self, frame: u64) {
        self.changed = Some(self.changed.map_or(frame, |c| c.min(frame)));
    }

    fn broadcast(&mut self, lane: Lane, bytes: Bytes) {
        for &m in &self.members {
            if m != self.me {
                self.outbox.push(Outgoing { to: m, lane, bytes: bytes.clone() });
            }
        }
    }

    fn sign(&self, body: &[u8]) -> Signature {
        let mut msg = SIG_CONTEXT.to_vec();
        msg.extend_from_slice(body);
        self.signer.sign(&msg)
    }

    fn verify(&self, author: &MemberKey, body: &[u8], sig: &Signature) -> bool {
        let mut msg = SIG_CONTEXT.to_vec();
        msg.extend_from_slice(body);
        self.keys.verify(author, &msg, sig)
    }

    fn present(&mut self, e: &SignedEntry) {
        let id = e.id();
        let row = self.at.entry(e.entry.stamp.0).or_default();
        if !row.iter().any(|x| x.id() == id) {
            row.push(e.clone());
            row.sort_by_key(|x| (x.entry.author, x.entry.seq));
            self.touch(e.entry.stamp.0);
        }
    }

    fn hide(&mut self, e: &SignedEntry) {
        let id = e.id();
        if let Some(row) = self.at.get_mut(&e.entry.stamp.0)
            && let Some(i) = row.iter().position(|x| x.id() == id)
        {
            row.remove(i);
            self.touch(e.entry.stamp.0);
        }
    }

    /// Recompute which of a chain's entries are back-stamped, over its contiguous held prefix, and show or hide each.
    fn recheck_chain(&mut self, chain: ChainId) {
        let entries: Vec<SignedEntry> =
            self.held.range((chain, 0)..=(chain, u64::MAX)).map(|(_, e)| e.clone()).collect();
        let mut max_stamp = 0u64;
        let mut expect = 1u64;
        let mut gap = false;
        for e in entries {
            let id = e.id();
            gap |= e.entry.seq != expect;
            expect = e.entry.seq + 1;
            // Past a gap the chain's earlier stamps are unknown: the entry is predicted present for now.
            let back = !gap && e.entry.stamp.0 < max_stamp;
            if !gap {
                max_stamp = max_stamp.max(e.entry.stamp.0);
            }
            if self.reported.contains(&id) {
                continue;
            }
            if back {
                self.absent.insert(id);
            } else {
                self.absent.remove(&id);
            }
            if back || self.parked.contains(&id) {
                self.hide(&e);
            } else {
                self.present(&e);
            }
        }
    }

    /// Takes a verified, well-formed entry; `Ok(true)` if it is new here. `Err` is an equivocation.
    fn insert(&mut self, e: SignedEntry) -> Result<bool, FaultKind> {
        let key = (e.entry.chain, e.entry.seq);
        if let Some(old) = self.held.get(&key) {
            return if old.id() == e.id() { Ok(false) } else { Err(FaultKind::Equivocation) };
        }
        self.held.insert(key, e.clone());
        // Stamped below the settled frame and not covered there: held, never served.
        if let Some(last) = &self.settled_cut
            && e.entry.stamp < last.at.frame
            && !last.includes(&e.entry.chain, e.entry.seq)
        {
            self.parked.insert(e.id());
        }
        self.recheck_chain(e.entry.chain);
        Ok(true)
    }

    fn void(&mut self, e: &SignedEntry, reason: VoidReason, cut: CutRef) {
        let id = e.id();
        if self.reported.insert(id) {
            self.absent.insert(id);
            self.void_reasons.insert(id, reason);
            self.hide(e);
            self.events.push(AgreeEvent::Voided { entry: id, author: e.entry.author, reason, cut });
        }
    }

    fn cut_at(&self, f: u64) -> Option<Cut> {
        let marks = self.marks.get(&f)?;
        if self.k == 0 || marks.len() < self.members.len() {
            return None;
        }
        let mut heads: Vec<ChainHead> = marks
            .iter()
            .filter_map(|(&author, h)| h.map(|(chain, seq, entry)| ChainHead { chain, author, seq, entry }))
            .collect();
        heads.sort_by_key(|h| h.chain);
        Some(Cut { at: CutRef { line: self.line, height: f / self.k, frame: Frame(f) }, heads })
    }

    fn holds_all(&self, cut: &Cut) -> bool {
        cut.heads.iter().all(|h| {
            (1..=h.seq).all(|s| self.held.contains_key(&(h.chain, s)))
                && self.held.get(&(h.chain, h.seq)).is_some_and(|e| e.id() == h.entry)
        })
    }

    /// Trim every frame below `f`, forward only. Held entries stay held (the agreement still knows them); only the
    /// frames' rows go.
    fn trim_to(&mut self, f: u64) {
        if f > self.kept {
            self.kept = f;
            self.at = self.at.split_off(&f);
        }
    }

    /// The last entry stamped below `f` in the contiguous held prefix of my chain: the one I submit to, or else the
    /// first chain of mine I hold (an adversary's script may build it for me).
    fn my_head_below(&self, f: u64) -> Head {
        let chain = match self.own {
            Some((chain, _, _)) => chain,
            None => self.held.values().find(|e| e.entry.author == self.me)?.entry.chain,
        };
        let mut head = None;
        for (s, (_, e)) in (1u64..).zip(self.held.range((chain, 0)..=(chain, u64::MAX))) {
            if e.entry.seq != s {
                break;
            }
            if e.entry.stamp.0 < f {
                head = Some((chain, s, e.id()));
            }
        }
        head
    }

    /// Ask every other member for the entries a known, not yet settled mark names and I lack; again after a span.
    fn fetch_missing(&mut self) {
        if !self.fetch || self.k == 0 {
            return;
        }
        let mut want = Vec::new();
        let mut f = self.settled + self.k;
        while let Some(cut) = self.cut_at(f) {
            for h in &cut.heads {
                for s in 1..=h.seq {
                    if !self.held.contains_key(&(h.chain, s)) {
                        want.push((h.chain, s));
                    }
                }
            }
            f += self.k;
        }
        for key in want {
            if self.asked.get(&key).is_some_and(|&t| self.now_frame < t + self.k) {
                continue;
            }
            self.asked.insert(key, self.now_frame);
            let mut bytes = vec![TAG_FETCH];
            bytes.extend(key.0.0.0);
            bytes.extend(key.1.to_le_bytes());
            self.broadcast(Lane::Protocol, Bytes::from(bytes));
        }
    }

    fn mark_body(f: u64, author: &MemberKey, head: &Head) -> Vec<u8> {
        let mut b = Vec::with_capacity(8 + 32 + 1 + 72);
        b.extend(f.to_le_bytes());
        b.extend(author.0);
        match head {
            Some((chain, seq, entry)) => {
                b.push(1);
                b.extend(chain.0.0);
                b.extend(seq.to_le_bytes());
                b.extend(entry.0.0);
            }
            None => b.push(0),
        }
        b
    }

    /// Settle what the marks allow, in order: a frame settles once every member's mark for it is known and every
    /// entry the marks name is held.
    fn progress(&mut self) {
        while self.k > 0 {
            let f = self.settled + self.k;
            let Some(cut) = self.cut_at(f) else { return };
            if !(self.settle_without_holding || self.holds_all(&cut)) {
                return;
            }
            let prev = self.settled_cut.take();
            // Covered here for the first time: a back-stamped entry is reported void now, alike on every member, held
            // back or not. A held-back entry that isn't back-stamped stays held back, with no event (no `Late` in F6).
            let newly: Vec<SignedEntry> = self
                .held
                .values()
                .filter(|e| {
                    cut.includes(&e.entry.chain, e.entry.seq)
                        && !prev.as_ref().is_some_and(|p| p.includes(&e.entry.chain, e.entry.seq))
                })
                .cloned()
                .collect();
            for e in newly {
                if self.absent.contains(&e.id()) {
                    self.void(&e, VoidReason::BackStamped, cut.at);
                }
            }
            // Uncovered and stamped below the frame: held, never served, not void.
            let park: Vec<SignedEntry> = self
                .held
                .values()
                .filter(|e| {
                    e.entry.stamp.0 < f
                        && !cut.includes(&e.entry.chain, e.entry.seq)
                        && !self.reported.contains(&e.id())
                        && !self.parked.contains(&e.id())
                })
                .cloned()
                .collect();
            for e in park {
                self.parked.insert(e.id());
                self.hide(&e);
            }
            self.settled = f;
            self.settled_cut = Some(cut);
        }
    }

    fn sig_body(f: u64, author: &MemberKey, digest: &Hash, root: &Hash) -> Vec<u8> {
        let mut b = Vec::with_capacity(8 + 32 + 64);
        b.extend(f.to_le_bytes());
        b.extend(author.0);
        b.extend(digest.0);
        b.extend(root.0);
        b
    }

    /// A pair's state from the frames both signed (module doc), as `a` < `b`.
    fn pair_state(&self, a: MemberKey, b: MemberKey) -> PairState {
        let mut last_in_step = None;
        let mut desync: Option<(u64, [Hash; 2])> = None;
        let mut unmatched = 0u64;
        let mut any = false;
        for (&f, row) in &self.sigs {
            let (Some(&(da, ra)), Some(&(db, rb))) = (row.get(&a), row.get(&b)) else { continue };
            any = true;
            if da != db {
                unmatched += 1;
                continue;
            }
            unmatched = 0;
            if ra == rb {
                last_in_step = Some(Frame(f));
                desync = None;
            } else if desync.is_none() {
                desync = Some((f, [ra, rb]));
            } else if let Some(d) = &mut desync {
                d.1 = [ra, rb];
            }
        }
        match (desync, last_in_step) {
            (Some((since, roots)), last_in_step) => PairState::Desynced { since: Frame(since), roots, last_in_step },
            (None, last) if unmatched >= CATCHING_UP_PERIODS => PairState::CatchingUp { last_in_step: last },
            (None, Some(at)) => PairState::InStep { at },
            (None, None) if any => PairState::CatchingUp { last_in_step: None },
            (None, None) => PairState::Unknown,
        }
    }

    /// Recompute every pair's state and report each change.
    fn compare(&mut self) {
        for (x, &a) in self.members.iter().enumerate() {
            for &b in &self.members[x + 1..] {
                let state = self.pair_state(a, b);
                if self.pairs.get(&(a, b)) != Some(&state) {
                    self.pairs.insert((a, b), state);
                    self.sig_events.push(SigEvent::Pair(PairView { a, b, state }));
                }
            }
        }
    }

    fn fault(&mut self, from: PeerId, author: Option<MemberKey>, kind: FaultKind, detail: &str) -> Fault {
        let f = Fault { from, author, kind, detail: detail.into() };
        self.events.push(AgreeEvent::Fault(f.clone()));
        f
    }

    fn receive_inner(
        &mut self,
        from: PeerId,
        bytes: &[u8],
        at: HostTime,
    ) -> Result<(), (Option<MemberKey>, FaultKind, &'static str)> {
        let (&tag, body) = bytes.split_first().ok_or((None, FaultKind::Malformed, "empty"))?;
        match tag {
            TAG_ENTRY => {
                let e = SignedEntry::decode(body).map_err(|_| (None, FaultKind::Malformed, "entry bytes"))?;
                let author = Some(e.entry.author);
                if e.entry.line != self.line {
                    return Err((None, FaultKind::WrongLine, "entry for another line"));
                }
                if self.members.binary_search(&e.entry.author).is_err() {
                    return Err((None, FaultKind::NotMember, "entry author"));
                }
                if !e.verify(&self.keys) {
                    return Err((None, FaultKind::BadSignature, "entry signature"));
                }
                e.entry.check_shape().map_err(|_| (None, FaultKind::Malformed, "chain shape"))?;
                let (id, chain, seq, who) = (e.id(), e.entry.chain, e.entry.seq, e.entry.author);
                let message = Self::entry_message(&e);
                let new = self.insert(e).map_err(|k| {
                    self.events.push(AgreeEvent::Equivocation { author: who, chain, seq });
                    (author, k, "two entries at one position")
                })?;
                self.arrived.entry(id).or_insert(at);
                if new && self.relay {
                    // Relay each new entry once, so every member comes to hold every valid entry and the void sets
                    // can be equal (P4), even for an entry its author sent to one member alone (probe-d1).
                    self.broadcast(Lane::Action, Bytes::from(message));
                }
                Ok(())
            }
            TAG_MARK | TAG_SIG => {
                let fixed = if tag == TAG_MARK { 8 + 32 + 1 } else { 8 + 32 + 64 };
                if body.len() < fixed + 64 {
                    return Err((None, FaultKind::Malformed, "short"));
                }
                let (msg, sig) = body.split_at(body.len() - 64);
                let sig = Signature(sig.try_into().map_err(|_| (None, FaultKind::Malformed, "sig"))?);
                let f = u64::from_le_bytes(msg[..8].try_into().unwrap_or_default());
                let author = MemberKey(msg[8..40].try_into().unwrap_or_default());
                if author != from {
                    return Err((None, FaultKind::Protocol, "names another author"));
                }
                if self.members.binary_search(&author).is_err() {
                    return Err((Some(author), FaultKind::NotMember, "not a member"));
                }
                if !self.verify(&author, msg, &sig) {
                    return Err((Some(author), FaultKind::BadSignature, "signature"));
                }
                if tag == TAG_MARK {
                    let head = match (msg[40], msg.len()) {
                        (0, 41) => None,
                        (1, 113) => Some((
                            ChainId(Hash(msg[41..73].try_into().unwrap_or_default())),
                            u64::from_le_bytes(msg[73..81].try_into().unwrap_or_default()),
                            EntryRef(Hash(msg[81..113].try_into().unwrap_or_default())),
                        )),
                        _ => return Err((Some(author), FaultKind::Malformed, "mark")),
                    };
                    let row = self.marks.entry(f).or_default();
                    match row.get(&author) {
                        Some(h) if *h != head => return Err((Some(author), FaultKind::Protocol, "two marks")),
                        _ => {
                            row.insert(author, head);
                        }
                    }
                } else {
                    if msg.len() != fixed {
                        return Err((Some(author), FaultKind::Malformed, "frame signature"));
                    }
                    if !is_sig_frame(Frame(f), self.sig_interval) {
                        return Ok(());
                    }
                    let digest = Hash(msg[40..72].try_into().unwrap_or_default());
                    let root = Hash(msg[72..104].try_into().unwrap_or_default());
                    // A later signature of the frame replaces an earlier one (a re-sign after a repair).
                    self.sigs.entry(f).or_default().insert(author, (digest, root));
                    self.compare();
                }
                Ok(())
            }
            TAG_FETCH => {
                if body.len() != 40 {
                    return Err((None, FaultKind::Malformed, "fetch"));
                }
                let chain = ChainId(Hash(body[..32].try_into().unwrap_or_default()));
                let seq = u64::from_le_bytes(body[32..].try_into().unwrap_or_default());
                if let Some(e) = self.held.get(&(chain, seq)) {
                    let bytes = Bytes::from(Self::entry_message(e));
                    self.outbox.push(Outgoing { to: from, lane: Lane::Action, bytes });
                }
                Ok(())
            }
            _ => Err((None, FaultKind::Malformed, "tag")),
        }
    }
}

impl EntrySource for LockstepAgreement {
    /// Nothing is final (M2 F6): goes with F6's removal commit.
    fn final_cut(&self) -> Option<&FinalCut> {
        None
    }

    /// The reason `entry` was reported void for (`BackStamped`, once its frame settled); `None` otherwise. The mock
    /// keeps every reason for its whole session, so this answers below `kept_from` as well.
    fn void_reason(&self, entry: &EntryRef) -> Option<VoidReason> {
        self.void_reasons.get(entry).copied()
    }

    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        if frame.0 < self.kept || self.drop_frame == Some(frame.0) {
            return None;
        }
        Some(self.at.get(&frame.0).map_or(&[], |v| v.as_slice()))
    }

    /// Frame 0 unless a trim is switched on. P15's span needs no narrowing either way: the recorder counts what a
    /// member holds itself, not through the source.
    fn kept_from(&self) -> Frame {
        Frame(if self.kept_from_lies { 0 } else { self.kept })
    }

    /// Goes with F6's removal commit; retention follows the signed frames ([`LockstepAgreement::trim_below_signed`]).
    fn keep_final_from(&mut self, _cv: Frame, _floor: Frame) {}

    /// h: the settled frame (module doc). Every entry stamped below it that will be served here is held.
    fn horizon(&self) -> Option<Frame> {
        Some(Frame(self.settled))
    }

    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take().map(Frame)
    }

    fn arrived_at(&self, entry: &EntryRef) -> Option<HostTime> {
        self.arrived.get(entry).copied()
    }
}

impl Agreement for LockstepAgreement {
    fn line(&self) -> LineId {
        self.line
    }

    fn submit(&mut self, entry: Entry) -> Result<SignedEntry, SubmitError> {
        let (next_seq, prev, chain) = match self.own {
            Some((chain, seq, id)) => (seq + 1, Some(id), Some(chain)),
            None => (1, None, None),
        };
        if entry.author != self.me
            || entry.line != self.line
            || entry.seq != next_seq
            || entry.prev != prev
            || chain.is_some_and(|c| c != entry.chain)
        {
            return Err(SubmitError::NotNext);
        }
        entry.check_shape().map_err(SubmitError::Shape)?;
        if entry.stamp.0 < self.marked.max(self.settled) {
            return Err(SubmitError::TooLate);
        }
        let signed = entry.sign(&self.signer);
        self.own = Some((signed.entry.chain, signed.entry.seq, signed.id()));
        self.held.insert((signed.entry.chain, signed.entry.seq), signed.clone());
        self.recheck_chain(signed.entry.chain);
        self.broadcast(Lane::Action, Bytes::from(Self::entry_message(&signed)));
        Ok(signed)
    }

    fn receive(&mut self, from: PeerId, _lane: Lane, bytes: &[u8], at: HostTime) -> Result<(), Fault> {
        let r = self.receive_inner(from, bytes, at);
        self.progress();
        r.map_err(|(author, kind, detail)| self.fault(from, author, kind, detail))
    }

    fn tick(&mut self, now: HostTime, clock: &dyn FrameClock) -> Vec<Outgoing> {
        self.rate_hz = clock.rate_hz().max(1);
        if self.k == 0 {
            let k = i128::from(self.cadence_ns) * i128::from(self.rate_hz) / 1_000_000_000;
            self.k = k.max(1) as u64;
        }
        self.now_frame = clock.frame_at(now).map_or(0, |f| f.0);
        if let Some(cap) = self.trim_cap {
            self.trim_to(self.now_frame.saturating_sub(cap));
        }
        while self.marked + self.k <= self.now_frame {
            let f = self.marked + self.k;
            let head = self.my_head_below(f);
            let body = Self::mark_body(f, &self.me, &head);
            let sig = self.sign(&body);
            self.marks.entry(f).or_default().insert(self.me, head);
            let mut bytes = vec![TAG_MARK];
            bytes.extend(body);
            bytes.extend(sig.0);
            self.broadcast(Lane::Protocol, Bytes::from(bytes));
            self.marked = f;
        }
        self.progress();
        self.fetch_missing();
        let behind = self.now_frame.saturating_sub(self.settled);
        let behind_ns = i128::from(behind) * 1_000_000_000 / i128::from(self.rate_hz);
        if behind_ns > i128::from(WINDOW_NS) {
            if !self.paused {
                self.paused = true;
                self.events.push(AgreeEvent::Paused { at: Frame(self.now_frame) });
            }
        } else {
            self.paused = false;
        }
        std::mem::take(&mut self.outbox)
    }

    /// Goes with F6's removal commit: there is no vote.
    fn wants_roots(&self) -> Vec<Cut> {
        Vec::new()
    }

    /// Goes with F6's removal commit: there is no vote.
    fn vote(&mut self, _cut: &CutRef, _root: Hash, _self_test: SelfTest) -> VoteResult {
        VoteResult::NotVotable
    }

    fn hold_votes_from(&mut self, _frame: Frame) {}

    fn release_votes_from(&mut self, _frame: Frame) {}

    /// Goes with F6's removal commit: nothing is final.
    fn final_entries(&self, _from: &CutRef, _to: &CutRef) -> Option<Vec<SignedEntry>> {
        None
    }

    /// Signs my state at `point.frame` and sends it to the others (module doc). A frame off the interval is ignored;
    /// the same frame again replaces my earlier signature (a re-sign after a repair).
    fn sign_frame(&mut self, point: SigPoint) {
        let f = point.frame.0;
        if !is_sig_frame(point.frame, self.sig_interval) {
            return;
        }
        let body = Self::sig_body(f, &self.me, &point.digest, &point.root);
        let sig = self.sign(&body);
        self.sigs.entry(f).or_default().insert(self.me, (point.digest, point.root));
        self.signed = Some(self.signed.map_or(f, |s| s.max(f)));
        if self.trim_below_signed {
            self.trim_to(f);
        }
        let mut bytes = vec![TAG_SIG];
        bytes.extend(body);
        bytes.extend(sig.0);
        self.broadcast(Lane::Protocol, Bytes::from(bytes));
        self.compare();
    }

    fn pair_states(&self) -> Vec<PairView> {
        self.pairs.iter().map(|(&(a, b), &state)| PairView { a, b, state }).collect()
    }

    fn sig_events(&mut self) -> Vec<SigEvent> {
        std::mem::take(&mut self.sig_events)
    }

    fn present(&self) -> Vec<MemberKey> {
        self.members.clone()
    }

    /// The lockstep harness's members never change.
    fn present_rev(&self) -> u64 {
        0
    }

    fn stats(&self) -> AgreeStats {
        let ff = self.settled;
        AgreeStats {
            members: self.members.len(),
            quorum: self.members.len(),
            final_height: 0,
            // The settled frame, until F8 renames the field.
            final_frame: Some(Frame(self.settled)),
            unconfirmed_since: None,
            pending_entries: self.held.values().filter(|e| e.entry.stamp.0 >= ff).count(),
            view: 0,
            recasts: 0,
            implausible: 0,
            spill_misses: 0,
            defer_store_broken: false,
            defer_files_leaked: 0,
            range_answers_above: 0,
            sig_own_off_grid: 0,
            cap_empties: 0,
            cap_locked: 0,
            ..AgreeStats::default()
        }
    }

    fn events(&mut self) -> Vec<AgreeEvent> {
        std::mem::take(&mut self.events)
    }
}
