//! pe-log (WS-agree, @world-chunks). The entry log: authors' chains, their validation in order, and the verdicts a
//! final cut gives the entries it covers.
//!
//! Specification: docs/spec/agreement.md (branch agree/spec). The rules follow the checked model, models/cuts
//! (`Cuts::segment`, `cut_ok` and `verdicts_at`):
//!
//! - A chain is keyed by (author, chain id). An entry signed by another key that claims a chain id lands in a chain of
//!   its own, which can never link to the real one's first entry.
//! - Every well-formed, correctly signed entry for this line is kept, forks included. Nothing takes effect here; a
//!   final cut decides (S3 v1.1: only an included entry can be void).
//! - A cut names, per chain, its head. [`ChainLog::segment`] walks from that head back along `prev` to the parent cut's
//!   head, and reports the first entry it lacks, so the member can fetch it by name before voting or finalizing.
//! - [`ChainLog::judge`] gives the verdicts on a final cut's newly covered segment: an entry stamped below the parent
//!   cut's frame is late; one stamped below any earlier stamp in its chain is back-stamped (an equal stamp is valid,
//!   ordered by seq); an entry the member holds at the same (chain, seq) as a covered one is a fork. Each is void.
//!   The rest take effect.

use std::collections::{BTreeMap, HashMap};

use pe_seams::{ChainId, EntryError, EntryRef, Frame, LineId, MemberKey, SignedEntry, Verifier};

/// A chain's identity: its author and its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChainKey {
    pub author: MemberKey,
    pub chain: ChainId,
}

impl ChainKey {
    pub fn of(e: &SignedEntry) -> ChainKey {
        ChainKey { author: e.entry.author, chain: e.entry.chain }
    }
}

/// Why an entry is not kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rejected {
    /// It breaks the chain rules S1 checks alone.
    Shape(EntryError),
    /// It was made on another line.
    OtherLine,
    /// The signature is not its author's.
    BadSignature,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inserted {
    New,
    /// Already held: the same id.
    Duplicate,
    /// (The trim) Not kept: its seq is at or below the chain's floor, the highest seq pruned. Entries link in seq
    /// order, so the linked set is a prefix of the chain and everything pruned was linked: an entry there is a copy or
    /// a fork, never a hole's filler (@engine-architect).
    BelowFloor,
}

/// Why a cut's segment can't be walked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegmentError {
    /// An entry the walk needs is not held: fetch it by name and try again.
    Missing(EntryRef),
    /// The walk from the head does not reach the parent's head (it reached seq 1, or a seq that doesn't follow).
    NotLinked,
    /// The named head belongs to another chain than the one the cut names it for.
    WrongChain,
}

/// Why a proposal's segment gets no vote, beyond what [`SegmentError`] covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CutError {
    Segment(SegmentError),
    /// An entry is stamped at or beyond the cut's frame.
    BeyondFrame(EntryRef),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Effective,
    Void(VoidReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoidReason {
    /// Stamped below an earlier entry's stamp in its chain. (No verdict comes from lateness: an entry stamped below
    /// the parent cut's frame is applied at its stamp, v0.1.3 design note 5.)
    BackStamped,
    /// Another entry at the same (chain, seq) is the one a final cut covers.
    Fork,
}

#[derive(Default)]
struct Chain {
    /// A B-tree, not a hash map (M2, the 180 s history-fetch row's ingest spikes): a hash map holding the entries by
    /// value moves every entry of the chain each time it grows, on the live thread, in one insert: 15-18 ms at a
    /// chain's 57,345th entry, doubling with each doubling of its length. A B-tree never rehashes, so no single
    /// insert costs more than a few node hops at any length. Nothing iterates it.
    by_id: BTreeMap<EntryRef, SignedEntry>,
    by_seq: BTreeMap<u64, Vec<EntryRef>>,
    /// (The trim) The highest seq pruned ([`ChainLog::prune`]), 0 before any.
    floor: u64,
    /// [`ChainLog::served_floor`].
    served_floor: u64,
    /// Seq 1's nonce, kept once seq 1 is pruned ([`ChainLog::nonce`]).
    nonce: Option<[u8; 32]>,
    /// The highest stamp among the pruned entries ([`ChainLog::high_through`]).
    pruned_high: Option<Frame>,
    /// Pruned entries' stamps: the first pruned, each at a seq that's a multiple of [`CHECKPOINT_EVERY`], each after a
    /// stamp gap over [`CHECKPOINT_GAP`], and each over [`CHECKPOINT_SPAN`] frames past the last
    /// ([`ChainLog::low_stamp`]).
    checkpoints: BTreeMap<u64, Frame>,
    /// The last pruned entry's stamp (the gap rule).
    last_pruned: Option<Frame>,
    /// The linked entry pruned at the floor's seq, or the one a re-base's head links to: a fork just above the floor
    /// is a fork only under it (@engine-architect's and @design-reviewer's High on the delta).
    floor_id: Option<EntryRef>,
}

impl Chain {
    /// One at `seq`, at or below the floor, is held and will be pruned like any. None from there on is stamped lower, so
    /// [`ChainLog::low_stamp`] stays true then.
    fn lies_below(&mut self, seq: u64, stamp: Frame) {
        let after = self.checkpoints.range(seq..).next().map_or(stamp, |(_, at)| *at);
        self.checkpoints.entry(seq).or_insert(stamp.min(after));
    }
}

/// (The trim) How often a pruned entry's (seq, stamp) is kept: every this many seqs.
pub const CHECKPOINT_EVERY: u64 = 256;

/// (The trim; @engine-architect's M2) A pruned entry stamped more than this many frames after the chain's previously
/// pruned one is checkpointed too, so a read from a checkpoint never crosses an idle gap to reach the next entry.
pub const CHECKPOINT_GAP: u64 = 60;

/// (The trim; @neon-reviewer's High 1) A pruned entry stamped more than this many frames after the chain's last
/// checkpoint is checkpointed too: a slow author with no single gap still has one every 5 s at 60 Hz, so a read from a
/// checkpoint to any pruned entry crosses at most this many frames.
pub const CHECKPOINT_SPAN: u64 = 300;

/// An entry's bytes as [`ChainLog::held`] counts them: its record and its payload.
fn entry_bytes(e: &SignedEntry) -> usize {
    std::mem::size_of::<SignedEntry>() + e.entry.payload.len()
}

/// Every author's chains on one line.
pub struct ChainLog {
    line: LineId,
    chains: HashMap<ChainKey, Chain>,
    /// The entries held, and their bytes ([`ChainLog::held`]).
    held: (usize, usize),
}

/// [`ChainLog::judge`]'s answer: each entry's verdict, and the highest stamp through the head.
pub type Judged = (Vec<(EntryRef, Verdict)>, Option<Frame>);

impl ChainLog {
    pub fn new(line: LineId) -> ChainLog {
        ChainLog { line, chains: HashMap::new(), held: (0, 0) }
    }

    pub fn line(&self) -> LineId {
        self.line
    }

    /// Keep a received entry if it is well formed, for this line and signed by its author.
    /// The acceptance checks without inserting: shape, line, signature (spec 2). The node runs them before it charges
    /// the author's rate budget, so a forged entry never spends an honest author's tokens.
    pub fn check(&self, e: &SignedEntry, verifier: &dyn Verifier) -> Result<(), Rejected> {
        e.entry.check_shape().map_err(Rejected::Shape)?;
        if e.entry.line != self.line {
            return Err(Rejected::OtherLine);
        }
        if !e.verify(verifier) {
            return Err(Rejected::BadSignature);
        }
        Ok(())
    }

    pub fn insert(&mut self, e: SignedEntry, verifier: &dyn Verifier) -> Result<Inserted, Rejected> {
        self.check(&e, verifier)?;
        Ok(self.insert_unverified(e))
    }

    /// (S1 finding 3) [`ChainLog::insert`] for an entry the caller has just passed through [`ChainLog::check`]: its
    /// signature isn't verified again (the costly part of taking an entry in). Never for an entry the caller hasn't
    /// checked itself.
    pub fn insert_checked(&mut self, e: SignedEntry) -> Inserted {
        self.insert_unverified(e)
    }

    /// (Regions, step 5) [`ChainLog::insert_checked`] for an entry whose place its chain was linked past without it: kept at or
    /// below the floor too, which only says that nothing further down is still to come.
    pub fn insert_late(&mut self, e: SignedEntry) -> Inserted {
        self.keep(e, true)
    }

    fn insert_unverified(&mut self, e: SignedEntry) -> Inserted {
        self.keep(e, false)
    }

    fn keep(&mut self, e: SignedEntry, late: bool) -> Inserted {
        let id = e.id();
        let chain = self.chains.entry(ChainKey::of(&e)).or_default();
        if chain.by_id.contains_key(&id) {
            return Inserted::Duplicate;
        }
        if e.entry.seq <= chain.floor {
            if !late {
                return Inserted::BelowFloor;
            }
            chain.lies_below(e.entry.seq, e.entry.stamp);
        }
        chain.by_seq.entry(e.entry.seq).or_default().push(id);
        self.held.0 += 1;
        self.held.1 += entry_bytes(&e);
        chain.by_id.insert(id, e);
        Inserted::New
    }

    /// (Regions, step 4) Entry `id` stayed in memory while the floor went past it, and leaves it with the next that do.
    pub fn takes_part_late(&mut self, key: &ChainKey, id: &EntryRef) {
        let Some(chain) = self.chains.get_mut(key) else { return };
        let Some((seq, stamp)) = chain.by_id.get(id).map(|e| (e.entry.seq, e.entry.stamp)) else { return };
        if seq <= chain.floor {
            chain.lies_below(seq, stamp);
        }
    }

    /// The entries held in memory, and their bytes: each entry's record and payload ([`entry_bytes`]), not the maps'
    /// own overhead.
    pub fn held(&self) -> (usize, usize) {
        self.held
    }

    /// Every chain held, sorted.
    pub fn keys(&self) -> Vec<ChainKey> {
        let mut k: Vec<ChainKey> = self.chains.keys().copied().collect();
        k.sort();
        k
    }

    /// Every held entry of chain `key` with a seq above `seq`, whatever links them: each branch of a fork, and the
    /// entries above a hole or a head this log doesn't hold, which [`ChainLog::next_of`] stops at. In (seq, id) order.
    pub fn after(&self, key: &ChainKey, seq: u64) -> Vec<&SignedEntry> {
        let (Some(chain), Some(from)) = (self.chains.get(key), seq.checked_add(1)) else { return Vec::new() };
        let mut out = Vec::new();
        for ids in chain.by_seq.range(from..).map(|(_, ids)| ids) {
            let mut es: Vec<&SignedEntry> = ids.iter().map(|id| &chain.by_id[id]).collect();
            es.sort_by_key(|e| e.id());
            out.extend(es);
        }
        out
    }

    /// [`ChainLog::after`], lazily and a seq at a time: each seq above `seq` with its held entries sorted by id. A caller
    /// that stops early pays only for the seqs it reads.
    pub fn after_by_seq<'a>(
        &'a self,
        key: &ChainKey,
        seq: u64,
    ) -> impl Iterator<Item = (u64, Vec<&'a SignedEntry>)> + 'a {
        let chain = self.chains.get(key);
        let from = seq.checked_add(1);
        chain.zip(from).into_iter().flat_map(|(chain, from)| {
            chain.by_seq.range(from..).map(move |(s, ids)| {
                let mut es: Vec<&SignedEntry> = ids.iter().map(|id| &chain.by_id[id]).collect();
                es.sort_by_key(|e| e.id());
                (*s, es)
            })
        })
    }

    /// The held entries that directly follow `after` in chain `key` (the chain's first entries when `after` is
    /// None): one normally, more at a fork, none at a hole or the chain's end. Sorted by id. Empty when `after` isn't
    /// held (pruned included): [`ChainLog::next_at`] reads past a pruned `after`.
    pub fn next_of(&self, key: &ChainKey, after: Option<EntryRef>) -> Vec<&SignedEntry> {
        let seq = match after {
            None => 1,
            Some(a) => match self.get(key, &a).and_then(|e| e.entry.seq.checked_add(1)) {
                Some(s) => s,
                None => return Vec::new(),
            },
        };
        self.next_at(key, seq, after)
    }

    /// (The trim; @neon-reviewer's High 3) The held entries at `seq` of chain `key` whose prev is `after`, sorted by
    /// id: [`ChainLog::next_of`] read by seq, so it finds a fork at the floor's next seq after its predecessor was
    /// pruned.
    pub fn next_at(&self, key: &ChainKey, seq: u64, after: Option<EntryRef>) -> Vec<&SignedEntry> {
        let Some(chain) = self.chains.get(key) else { return Vec::new() };
        let mut out: Vec<&SignedEntry> = (chain.by_seq.get(&seq).into_iter().flatten())
            .map(|id| &chain.by_id[id])
            .filter(|e| e.entry.prev == after)
            .collect();
        out.sort_by_key(|e| e.id());
        out
    }

    pub fn get(&self, key: &ChainKey, id: &EntryRef) -> Option<&SignedEntry> {
        self.chains.get(key)?.by_id.get(id)
    }

    /// (The trim; docs/spec/agreement.md 5) Drop entry `id` of chain `key` from memory. The caller prunes only entries
    /// that are linked and on disk (the spill), never a chain's linked head. Raises the chain's floor to its seq and
    /// keeps what later reads need below it: seq 1's nonce, the highest stamp, and a checkpoint of (seq, stamp). False
    /// if it isn't held.
    pub fn prune(&mut self, key: &ChainKey, id: &EntryRef) -> bool {
        self.prune_as(key, id, true)
    }

    /// [`ChainLog::prune`]; `served` is false for an entry that no world has stepped, since its author was no member any
    /// more. [`ChainLog::served_floor`] doesn't count it.
    pub fn prune_as(&mut self, key: &ChainKey, id: &EntryRef, served: bool) -> bool {
        let Some(chain) = self.chains.get_mut(key) else { return false };
        let Some(e) = chain.by_id.remove(id) else { return false };
        let (seq, stamp) = (e.entry.seq, e.entry.stamp);
        if let Some(ids) = chain.by_seq.get_mut(&seq) {
            ids.retain(|x| x != id);
            if ids.is_empty() {
                chain.by_seq.remove(&seq);
            }
        }
        if seq >= chain.floor {
            chain.floor_id = Some(*id);
        }
        chain.floor = chain.floor.max(seq);
        if served {
            chain.served_floor = chain.served_floor.max(seq);
        }
        if let Some(n) = e.entry.nonce {
            chain.nonce = Some(n);
        }
        chain.pruned_high = Some(chain.pruned_high.map_or(stamp, |h| h.max(stamp)));
        let gap = chain.last_pruned.is_some_and(|l| stamp.0 > l.0.saturating_add(CHECKPOINT_GAP));
        // From the last one at or below it: what was held back is pruned long after what came later (@chunks-reviewer).
        let below = chain.checkpoints.range(..=seq).next_back();
        let span = below.is_none_or(|(_, c)| stamp.0 > c.0.saturating_add(CHECKPOINT_SPAN));
        chain.last_pruned = Some(chain.last_pruned.map_or(stamp, |l| l.max(stamp)));
        if chain.checkpoints.is_empty() || seq.is_multiple_of(CHECKPOINT_EVERY) || gap || span {
            let at = chain.checkpoints.entry(seq).or_insert(stamp);
            *at = (*at).min(stamp);
        }
        self.held.0 -= 1;
        self.held.1 -= entry_bytes(&e);
        true
    }

    /// (The trim) A re-base moves the linked path to a base's heads: entries above `seq` link again, so the floor comes
    /// down to it (never up). What was pruned above it is on disk, and an entry there is taken in again.
    ///
    /// `high` is the chain's highest stamp through `seq` (the re-base knows it from its base head): what was pruned
    /// above it no longer counts toward the back-stamp rule, nor do its checkpoints (@engine-architect's M1). None when
    /// the base head isn't held (the joiner's rule). `id`: the entry at `seq` the base head links to, if known.
    pub fn lower_floor(&mut self, key: &ChainKey, seq: u64, high: Option<Frame>, id: Option<EntryRef>) {
        if let Some(c) = self.chains.get_mut(key)
            && seq < c.floor
        {
            c.floor = seq;
            c.served_floor = c.served_floor.min(seq);
            c.floor_id = id;
            c.pruned_high = high;
            c.checkpoints.retain(|s, _| *s <= seq);
            c.last_pruned = c.checkpoints.values().next_back().copied();
        }
    }

    /// The ids held at chain `key`'s `seq`, every branch's.
    pub fn ids_at(&self, key: &ChainKey, seq: u64) -> Vec<EntryRef> {
        self.chains.get(key).and_then(|c| c.by_seq.get(&seq)).cloned().unwrap_or_default()
    }

    /// Drop entry `id` of chain `key` from memory without moving the floor: a fork copy past the refork cut-off, which
    /// is never kept (docs/spec/agreement.md 5). Its entry, if it was held.
    pub fn remove(&mut self, key: &ChainKey, id: &EntryRef) -> Option<SignedEntry> {
        let chain = self.chains.get_mut(key)?;
        let e = chain.by_id.remove(id)?;
        if let Some(ids) = chain.by_seq.get_mut(&e.entry.seq) {
            ids.retain(|x| x != id);
            if ids.is_empty() {
                chain.by_seq.remove(&e.entry.seq);
            }
        }
        self.held.0 -= 1;
        self.held.1 -= entry_bytes(&e);
        Some(e)
    }

    /// The chain's floor: the highest seq pruned, 0 before any.
    pub fn floor(&self, key: &ChainKey) -> u64 {
        self.chains.get(key).map_or(0, |c| c.floor)
    }

    /// The highest seq pruned of an entry that worlds have stepped ([`ChainLog::prune_as`]), 0 before any: a world whose head is
    /// here lacks nothing of what was pruned, however far the floor lies above it.
    pub fn served_floor(&self, key: &ChainKey) -> u64 {
        self.chains.get(key).map_or(0, |c| c.served_floor)
    }

    /// The author's membership below what memory holds is another now: `seq` is the highest pruned one that worlds have stepped.
    pub fn set_served_floor(&mut self, key: &ChainKey, seq: u64) {
        if let Some(c) = self.chains.get_mut(key) {
            c.served_floor = seq.min(c.floor);
        }
    }

    /// The first entry pruned of the chain that is still noted, and its stamp.
    pub fn first_pruned(&self, key: &ChainKey) -> Option<(u64, Frame)> {
        self.chains.get(key)?.checkpoints.first_key_value().map(|(seq, at)| (*seq, *at))
    }

    /// The highest frame the last pruned entry stamped at or below `at` can have: at most [`CHECKPOINT_SPAN`] past the
    /// checkpoint before it. `None` where none is noted that low.
    pub fn last_pruned_by(&self, key: &ChainKey, at: Frame) -> Option<Frame> {
        let noted = self.chains.get(key)?.checkpoints.values().rev().find(|c| **c <= at)?;
        Some(at.min(Frame(noted.0.saturating_add(CHECKPOINT_SPAN))))
    }

    /// The linked entry at the chain's floor ([`ChainLog::lower_floor`]'s or the last pruned one), if known.
    pub fn floor_id(&self, key: &ChainKey) -> Option<EntryRef> {
        self.chains.get(key)?.floor_id
    }

    /// The highest stamp among the chain's pruned entries (through its floor), or the one a re-base set: what a chain
    /// linked from its floor entry starts its high from.
    pub fn pruned_high(&self, key: &ChainKey) -> Option<Frame> {
        self.chains.get(key)?.pruned_high
    }

    /// The chain's nonce (on its seq 1 entry), held or kept after the prune.
    pub fn nonce(&self, key: &ChainKey) -> Option<[u8; 32]> {
        let c = self.chains.get(key)?;
        c.nonce.or_else(|| {
            c.by_seq.get(&1).into_iter().flatten().filter_map(|id| c.by_id.get(id)).find_map(|e| e.entry.nonce)
        })
    }

    /// (The trim) A lower bound on the stamp of every stepped entry of chain `key` at or above `seq`, where `seq` is at
    /// or below the floor: the newest checkpoint at or below it, else the first pruned one. Stamps never decrease along
    /// a valid chain (a lower one is back-stamped, so void and never stepped), so no such entry is stamped lower.
    /// `None` above the floor, or with nothing pruned.
    pub fn low_stamp(&self, key: &ChainKey, seq: u64) -> Option<Frame> {
        let c = self.chains.get(key)?;
        if seq > c.floor {
            return None;
        }
        (c.checkpoints.range(..=seq).next_back()).or_else(|| c.checkpoints.iter().next()).map(|(_, f)| *f)
    }

    /// The last pruned entry of chain `key` up to `seq` whose stamp is kept and lies below `before`: its seq and stamp.
    pub fn checkpoint_at(&self, key: &ChainKey, seq: u64, before: Option<Frame>) -> Option<(u64, Frame)> {
        let kept = self.chains.get(key)?.checkpoints.range(..=seq).rev();
        kept.map(|(s, f)| (*s, *f)).find(|(_, f)| before.is_none_or(|b| *f < b))
    }

    /// The first one past `seq` whose stamp is kept.
    pub fn checkpoint_after(&self, key: &ChainKey, seq: u64) -> Option<(u64, Frame)> {
        let kept = &self.chains.get(key)?.checkpoints;
        kept.range(seq.saturating_add(1)..).next().map(|(s, f)| (*s, *f))
    }

    /// (M3 A8, own-log) Pruned entry `seq` of chain `key` is stamped `at`, as read back from disk:
    /// [`ChainLog::low_stamp`] answers for it exactly from now on.
    pub fn note_pruned(&mut self, key: &ChainKey, seq: u64, at: Frame) {
        if let Some(c) = self.chains.get_mut(key).filter(|c| seq <= c.floor) {
            c.checkpoints.entry(seq).or_insert(at);
        }
    }

    /// The highest stamp on chain `key` through `head`, along its links (void entries included): walked back from
    /// `head` to the floor, with the pruned entries' highest below it. `None` if a link above the floor isn't held.
    pub fn high_through(&self, key: &ChainKey, head: EntryRef) -> Option<Frame> {
        let c = self.chains.get(key)?;
        let mut high = c.pruned_high;
        let mut x = head;
        loop {
            let e = c.by_id.get(&x)?;
            high = Some(high.map_or(e.entry.stamp, |h| h.max(e.entry.stamp)));
            match e.entry.prev {
                Some(p) if e.entry.seq > c.floor + 1 => x = p,
                _ => return high,
            }
        }
    }

    /// The entries a cut adds to chain `key`: from `head` back to, not including, `from` (the parent cut's head, or
    /// None from the chain's start), in chain order.
    pub fn segment(
        &self,
        key: &ChainKey,
        from: Option<EntryRef>,
        head: EntryRef,
    ) -> Result<Vec<EntryRef>, SegmentError> {
        let chain = self.chains.get(key).ok_or(SegmentError::Missing(head))?;
        let mut seg = Vec::new();
        let mut x = head;
        let mut want_seq: Option<u64> = None;
        loop {
            if Some(x) == from {
                break;
            }
            let e = chain.by_id.get(&x).ok_or(SegmentError::Missing(x))?;
            if ChainKey::of(e) != *key {
                return Err(SegmentError::WrongChain);
            }
            if want_seq.is_some_and(|s| s != e.entry.seq) {
                return Err(SegmentError::NotLinked);
            }
            seg.push(x);
            match e.entry.prev {
                Some(p) => {
                    want_seq = Some(e.entry.seq - 1);
                    x = p;
                }
                None if from.is_none() => break,
                None => return Err(SegmentError::NotLinked),
            }
        }
        seg.reverse();
        Ok(seg)
    }

    /// The vote check on one chain of a proposal: the segment walks, and every entry in it is stamped below the
    /// cut's frame. Signatures and the line were checked at insert.
    pub fn check_cut(
        &self,
        key: &ChainKey,
        from: Option<EntryRef>,
        head: EntryRef,
        frame: Frame,
    ) -> Result<Vec<EntryRef>, CutError> {
        let seg = self.segment(key, from, head).map_err(CutError::Segment)?;
        for x in &seg {
            if self.chains[key].by_id[x].entry.stamp >= frame {
                return Err(CutError::BeyondFrame(*x));
            }
        }
        Ok(seg)
    }

    /// The verdicts a final cut gives on chain `key`: on each entry it newly covers (`from` back from `head`), and on
    /// every held fork of one. `high_before` is the highest stamp on the chain through `from` (void entries included),
    /// which the caller keeps per chain, so only the new segment is walked: a stamp below it is back-stamped. Returns
    /// the verdicts and the highest stamp through `head`. Stamps alone decide: an entry stamped below the parent cut's
    /// frame is effective like any other.
    pub fn judge(
        &self,
        key: &ChainKey,
        from: Option<EntryRef>,
        head: EntryRef,
        high_before: Option<Frame>,
    ) -> Result<Judged, SegmentError> {
        let seg = self.segment(key, from, head)?;
        let chain = &self.chains[key];
        let mut high = high_before;
        let mut out = Vec::new();
        for x in seg {
            let e = &chain.by_id[&x].entry;
            let v = if high.is_some_and(|h| e.stamp < h) {
                Verdict::Void(VoidReason::BackStamped)
            } else {
                Verdict::Effective
            };
            high = Some(high.map_or(e.stamp, |h| h.max(e.stamp)));
            out.push((x, v));
            for f in chain.by_seq.get(&e.seq).into_iter().flatten() {
                if *f != x {
                    out.push((*f, Verdict::Void(VoidReason::Fork)));
                }
            }
        }
        Ok((out, high))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use pe_seams::Class;
    use pe_seams::test_util::{EntryBuilder, TestKeys};

    fn setup() -> (TestKeys, EntryBuilder, ChainLog) {
        let keys = TestKeys::new(7, 3);
        let b = EntryBuilder::new(&keys, 1);
        (keys, b, ChainLog::new(LineId::origin()))
    }

    fn next(b: &mut EntryBuilder, stamp: u64) -> SignedEntry {
        b.next(Class::Input, Frame(stamp), Bytes::from_static(b"x"))
    }

    #[test]
    fn segment_walks_in_order_and_reports_a_hole() {
        let (keys, mut b, mut log) = setup();
        let (e1, e2, e3) = (next(&mut b, 1), next(&mut b, 2), next(&mut b, 3));
        let key = ChainKey::of(&e1);
        log.insert(e1.clone(), &keys).unwrap();
        log.insert(e3.clone(), &keys).unwrap();
        assert_eq!(log.segment(&key, None, e3.id()), Err(SegmentError::Missing(e2.id())));
        log.insert(e2.clone(), &keys).unwrap();
        assert_eq!(log.segment(&key, None, e3.id()), Ok(vec![e1.id(), e2.id(), e3.id()]));
        assert_eq!(log.segment(&key, Some(e1.id()), e3.id()), Ok(vec![e2.id(), e3.id()]));
        assert_eq!(log.insert(e2, &keys), Ok(Inserted::Duplicate));
    }

    /// `after` (S2 v1.29's by-chain read, the rung-2 item): every held entry above a seq, whatever links them: a
    /// missing head (a joiner's log holds nothing below its join cut, where `next_of` finds nothing), a hole, and
    /// each branch of a fork, in (seq, id) order.
    #[test]
    fn after_ranges_over_seqs_past_a_missing_head_a_hole_and_a_fork() {
        let (keys, mut b, mut log) = setup();
        let (e1, e2, e3, e4, e5) =
            (next(&mut b, 1), next(&mut b, 2), next(&mut b, 3), next(&mut b, 4), next(&mut b, 5));
        let key = ChainKey::of(&e1);
        // The head, seq 2, is not held; seq 4 is a hole; seq 5 has a fork.
        let mut fork = e5.entry.clone();
        fork.payload = Bytes::from_static(b"y");
        let fork = b.sign(fork);
        for e in [&e3, &e5, &fork] {
            log.insert((*e).clone(), &keys).unwrap();
        }
        assert!(log.next_of(&key, Some(e2.id())).is_empty(), "next_of finds nothing from a head it doesn't hold");
        let ids: Vec<EntryRef> = log.after(&key, 2).into_iter().map(|e| e.id()).collect();
        let mut five = vec![e5.id(), fork.id()];
        five.sort();
        assert_eq!(ids, [vec![e3.id()], five].concat(), "seq 3, then both branches of seq 5 past the hole at 4");
        assert!(log.after(&key, 5).is_empty() && log.after(&key, u64::MAX).is_empty());
        let _ = (e1, e4);
    }

    #[test]
    fn insert_rejects_another_line_and_a_bad_signature() {
        let (keys, mut b, mut log) = setup();
        let e1 = next(&mut b, 1);
        let mut other = ChainLog::new(LineId(pe_seams::Hash([9; 32])));
        assert_eq!(other.insert(e1.clone(), &keys), Err(Rejected::OtherLine));
        let mut forged = e1.clone();
        forged.sig.0[0] ^= 1;
        assert_eq!(log.insert(forged, &keys), Err(Rejected::BadSignature));
    }

    #[test]
    fn a_forged_chain_claim_never_links() {
        // Member 2 signs an entry claiming member 1's chain id: it lands in (member 2, that id) and can't walk.
        let (keys, mut b1, mut log) = setup();
        let e1 = next(&mut b1, 1);
        log.insert(e1.clone(), &keys).unwrap();
        let mut b2 = EntryBuilder::new(&keys, 2);
        let mut fake = b2.next_unsigned(Class::Input, Frame(2), Bytes::new());
        fake = pe_seams::Entry { chain: e1.entry.chain, seq: 2, prev: Some(e1.id()), nonce: None, ..fake };
        let fake = b2.sign(fake);
        log.insert(fake.clone(), &keys).unwrap();
        let real = ChainKey::of(&e1);
        assert_eq!(log.segment(&real, None, fake.id()), Err(SegmentError::Missing(fake.id())));
        assert_eq!(log.segment(&ChainKey::of(&fake), None, fake.id()), Err(SegmentError::Missing(e1.id())));
    }

    #[test]
    fn check_cut_refuses_an_entry_at_the_frame() {
        let (keys, mut b, mut log) = setup();
        let (e1, e2) = (next(&mut b, 1), next(&mut b, 3));
        let key = ChainKey::of(&e1);
        log.insert(e1.clone(), &keys).unwrap();
        log.insert(e2.clone(), &keys).unwrap();
        assert_eq!(log.check_cut(&key, None, e2.id(), Frame(3)), Err(CutError::BeyondFrame(e2.id())));
        assert!(log.check_cut(&key, None, e2.id(), Frame(4)).is_ok());
    }

    #[test]
    fn judge_voids_back_stamped_and_forks_never_late() {
        let (keys, mut b, mut log) = setup();
        // seq 1 at 5, seq 2 back-stamped at 4, seq 3 at 5 (equal to the earlier high: valid).
        let e1 = next(&mut b, 5);
        let e2 = next(&mut b, 4);
        let e3 = next(&mut b, 5);
        let key = ChainKey::of(&e1);
        for e in [&e1, &e2, &e3] {
            log.insert(e.clone(), &keys).unwrap();
        }
        let v = log.judge(&key, None, e3.id(), None).unwrap().0;
        assert_eq!(
            v,
            vec![
                (e1.id(), Verdict::Effective),
                (e2.id(), Verdict::Void(VoidReason::BackStamped)),
                (e3.id(), Verdict::Effective)
            ]
        );
        // Covered after a cut whose frame is 6, above all three stamps: the same verdicts (stamps alone decide).
        // A fork of seq 3 that the member holds is void once seq 3 is covered.
        let mut fork = e3.entry.clone();
        fork.payload = Bytes::from_static(b"y");
        let fork = b.sign(fork);
        log.insert(fork.clone(), &keys).unwrap();
        let high = log.judge(&key, None, e2.id(), None).unwrap().1;
        let v = log.judge(&key, Some(e2.id()), e3.id(), high).unwrap().0;
        assert_eq!(v, vec![(e3.id(), Verdict::Effective), (fork.id(), Verdict::Void(VoidReason::Fork))]);
    }

    #[test]
    fn judge_needs_the_earlier_chain() {
        // The d1 case: an entry past a hole is never judged alone.
        let (keys, mut b, mut log) = setup();
        let (e1, e2) = (next(&mut b, 2), next(&mut b, 1));
        let key = ChainKey::of(&e1);
        log.insert(e2.clone(), &keys).unwrap();
        assert_eq!(log.judge(&key, None, e2.id(), None), Err(SegmentError::Missing(e1.id())));
        log.insert(e1, &keys).unwrap();
        assert_eq!(log.judge(&key, None, e2.id(), None).unwrap().0[1].1, Verdict::Void(VoidReason::BackStamped));
    }

    /// (The trim) Pruning a chain's prefix keeps what later reads need below the floor: the nonce, the highest stamp, a
    /// lower bound on the pruned stamps, and the count; an entry at or below the floor is refused at intake, and a
    /// re-base's lower floor takes one in again.
    #[test]
    fn a_pruned_prefix_keeps_the_nonce_the_high_and_a_lower_bound_and_refuses_copies_below_the_floor() {
        let (keys, mut b, mut log) = setup();
        let es: Vec<SignedEntry> = (1..=600).map(|s| next(&mut b, 10 + s)).collect();
        let key = ChainKey::of(&es[0]);
        let nonce = es[0].entry.nonce;
        for e in &es {
            log.insert(e.clone(), &keys).unwrap();
        }
        let (n, bytes) = log.held();
        assert_eq!(n, 600);
        // Seqs 1..=520 pruned: the floor, the nonce, the high through the head, the counts.
        for e in &es[..520] {
            assert!(log.prune(&key, &e.id()));
        }
        assert_eq!(log.floor(&key), 520);
        assert_eq!(log.floor_id(&key), Some(es[519].id()));
        assert_eq!(log.nonce(&key), nonce);
        assert_eq!(log.held().0, 80);
        assert!(log.held().1 < bytes);
        assert_eq!(log.high_through(&key, es[599].id()), Some(Frame(610)));
        // The lower bound: the newest checkpoint at or below the seq (1, 256, 512), never above the true stamp.
        assert_eq!(log.low_stamp(&key, 1), Some(Frame(11)));
        assert_eq!(log.low_stamp(&key, 300), Some(Frame(266)));
        assert!(log.low_stamp(&key, 515).is_some_and(|f| f <= es[514].entry.stamp));
        assert_eq!(log.low_stamp(&key, 521), None, "above the floor");
        // A copy below the floor is refused; above it, a duplicate is a duplicate.
        assert_eq!(log.insert(es[100].clone(), &keys), Ok(Inserted::BelowFloor));
        assert_eq!(log.insert(es[550].clone(), &keys), Ok(Inserted::Duplicate));
        // The next entry links to the kept head.
        let e601 = next(&mut b, 611);
        log.insert(e601.clone(), &keys).unwrap();
        assert_eq!(log.next_of(&key, Some(es[599].id())).first().map(|e| e.id()), Some(e601.id()));
        // A re-base to seq 300's head: the floor comes down, and seq 301 is taken in again.
        log.lower_floor(&key, 300, Some(es[299].entry.stamp), Some(es[299].id()));
        assert_eq!(log.floor_id(&key), Some(es[299].id()));
        assert_eq!(log.high_through(&key, es[599].id()), None, "seqs 301..520 aren't held again yet");
        assert_eq!(log.low_stamp(&key, 300), Some(Frame(266)), "checkpoints above the floor are gone, 256's stays");
        assert_eq!(log.floor(&key), 300);
        assert_eq!(log.insert(es[300].clone(), &keys), Ok(Inserted::New));
        // (@engine-architect's M1, @neon-reviewer's High 2) Relinked through seq 400, the chain's high is seq 400's
        // stamp, not the one pruned at seq 520 before the re-base: a valid entry stamped between them isn't
        // back-stamped.
        for e in &es[301..400] {
            log.insert(e.clone(), &keys).unwrap();
        }
        assert_eq!(log.high_through(&key, es[399].id()), Some(es[399].entry.stamp));
        assert_eq!(log.pruned_high(&key), Some(es[299].entry.stamp));
        // With the base head not held, a re-base sets no high, as a joiner judges a head below its base.
        log.lower_floor(&key, 200, None, None);
        assert_eq!(log.pruned_high(&key), None);
    }

    /// (Regions, step 5) An entry whose place was linked past is taken in below the floor, once, and the floor stays. What
    /// is read from there on begins no later than its stamp.
    #[test]
    fn one_that_was_passed_over_is_taken_in_below_the_floor() {
        let (keys, mut b, mut log) = setup();
        let es: Vec<SignedEntry> = (1..=9).map(|s| next(&mut b, 100 * s)).collect();
        let key = ChainKey::of(&es[0]);
        for e in &es[4..] {
            log.insert(e.clone(), &keys).unwrap();
        }
        for e in &es[4..7] {
            assert!(log.prune(&key, &e.id()));
        }
        assert_eq!(log.low_stamp(&key, 3), Some(Frame(500)), "the first that was pruned");
        assert_eq!(log.insert(es[2].clone(), &keys), Ok(Inserted::BelowFloor));
        assert_eq!(log.insert_late(es[2].clone()), Inserted::New);
        assert_eq!(log.insert_late(es[2].clone()), Inserted::Duplicate);
        assert_eq!((log.floor(&key), log.get(&key, &es[2].id())), (7, Some(&es[2])));
        assert!(log.prune(&key, &es[2].id()));
        assert_eq!((log.floor(&key), log.floor_id(&key)), (7, Some(es[6].id())));
        assert_eq!((log.low_stamp(&key, 3), log.pruned_high(&key)), (Some(Frame(300)), Some(Frame(700))));
    }

    /// (The trim; @engine-architect's edge) A seq below the first pruned one (a re-base started this log above it)
    /// reads the first pruned entry's stamp.
    #[test]
    fn below_the_first_pruned_seq_the_lower_bound_is_the_first_pruned_stamp() {
        let (keys, mut b, mut log) = setup();
        let es: Vec<SignedEntry> = (1..=20).map(|s| next(&mut b, 100 + s)).collect();
        let key = ChainKey::of(&es[0]);
        for e in &es[9..] {
            log.insert(e.clone(), &keys).unwrap();
        }
        for e in &es[9..15] {
            assert!(log.prune(&key, &e.id()));
        }
        assert_eq!(log.low_stamp(&key, 3), Some(es[9].entry.stamp));
    }
    /// (The trim; @engine-architect's M2, @neon-reviewer's High 1) Every pruned entry's stamp is within a bounded read
    /// of the checkpoint below it: across a 2-minute silence the first entry after it is a checkpoint itself, and a
    /// slow author with no single gap still has one every CHECKPOINT_SPAN frames.
    #[test]
    fn a_read_from_a_checkpoint_to_any_pruned_entry_crosses_no_silence_and_at_most_the_span() {
        let (keys, mut b, mut log) = setup();
        // A burst of 50 (a frame apart), 7,200 frames of silence, a burst of 50, then 200 entries 50 frames apart.
        let mut stamps: Vec<u64> = (1..=50).collect();
        stamps.extend((1..=50).map(|i| 7_250 + i));
        stamps.extend((1..=200).map(|i| 7_300 + 50 * i));
        let es: Vec<SignedEntry> = stamps.iter().map(|s| next(&mut b, *s)).collect();
        let key = ChainKey::of(&es[0]);
        for e in &es {
            log.insert(e.clone(), &keys).unwrap();
        }
        for e in &es[..299] {
            assert!(log.prune(&key, &e.id()));
        }
        assert_eq!(log.low_stamp(&key, 51), Some(es[50].entry.stamp), "the first entry after the silence");
        for e in &es[..299] {
            let low = log.low_stamp(&key, e.entry.seq).unwrap();
            assert!(low <= e.entry.stamp, "a lower bound at seq {}", e.entry.seq);
            assert!(
                e.entry.stamp.0 - low.0 <= CHECKPOINT_SPAN + 50,
                "seq {}: read {}",
                e.entry.seq,
                e.entry.stamp.0 - low.0
            );
        }
    }

    /// (The trim; @neon-reviewer's High 3) A fork just above the floor is found by seq after its predecessor was
    /// pruned, where `next_of` from the pruned predecessor sees nothing.
    #[test]
    fn a_fork_above_a_pruned_predecessor_is_found_by_seq() {
        let (keys, mut b, mut log) = setup();
        let es: Vec<SignedEntry> = (1..=3).map(|s| next(&mut b, 10 * s)).collect();
        let key = ChainKey::of(&es[0]);
        for e in &es {
            log.insert(e.clone(), &keys).unwrap();
        }
        // A second branch at seq 3 after seq 2: the same author's signature over another payload.
        let mut twin = es[2].entry.clone();
        twin.payload = vec![9u8; 3].into();
        let twin = b.sign(twin);
        log.insert(twin.clone(), &keys).unwrap();
        assert!(log.prune(&key, &es[0].id()) && log.prune(&key, &es[1].id()));
        assert!(log.next_of(&key, Some(es[1].id())).is_empty(), "next_of needs its predecessor held");
        let mut both = vec![es[2].id(), twin.id()];
        both.sort();
        let at: Vec<EntryRef> = log.next_at(&key, 3, Some(es[1].id())).iter().map(|e| e.id()).collect();
        assert_eq!(at, both);
        assert_eq!(log.pruned_high(&key), Some(es[1].entry.stamp));
    }
}
