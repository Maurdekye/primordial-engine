//! What a state contains: its vector (v0.1.3 design note 2.1, `reports/v013-late-rerun-design.md`).
//!
//! A state "at frame k" has stepped frames below k, so it holds exactly the entries stamped below k that its history
//! stepped. Its vector says which ones, per chain: the last entry it stepped (seq and id), how many it stepped, and a
//! digest of them all in chain order. Stamps are monotonic per chain, so stepping frames in order meets a chain's
//! entries in seq order; within one frame they are folded by (chain, seq), whatever their apply order. The digest
//! makes two vectors equal exactly when the two states stepped the same entries at the same frames, even where a chain
//! has a hole (an entry an older S3 voided as late): the head and the count alone would not tell `{1, 2, 4}` from
//! `{1, 3, 4}`. The frame an entry was stepped at is in the digest too: the source decides it
//! ([`pe_seams::EntrySource::entries_at`]), and nothing here assumes it is always the entry's stamp
//! (@fable-reviewer).
//!
//! A vector is relative to its history's start: frame 0 of the world (`base: None`), or the state a rung-2 import or
//! a join installed, named by its root, whose own entries the replica never stepped. Two vectors with different bases
//! are never equal, which costs only a re-run from further back.
//!
//! **The base rule:** a kept state at frame k is a valid base for computing the world from an entry set X if X, cut
//! back to stamps below k, has the state's vector ([`crate::ReplicaImpl::valid_base`]).

use std::collections::BTreeMap;

use pe_seams::{ChainId, EntryRef, Frame, Hash, Hasher, SignedEntry};

use crate::runs::Runs;

/// The digest's context (pe-core's `Hasher`).
const VECTOR: &str = "pe-replica.vector";

/// One chain's part of a [`Vector`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainMark {
    /// The seq of the last entry stepped on this chain.
    pub seq: u64,
    /// That entry's id.
    pub entry: EntryRef,
    /// How many entries of this chain were stepped: `seq` when none is missing below it (relative to the base).
    pub count: u64,
    /// The seq of the first entry stepped on this chain (relative to the base): the seqs from the base's head up to it
    /// were not stepped.
    pub first: u64,
    /// The entry the first one stepped names before it (`prev`): the base's head where none is missing between them.
    pub first_prev: Option<EntryRef>,
    /// (M3 A8, 1c-1) Whether each stepped entry whose seq follows the one stepped before it also names it (`prev`). False
    /// once two branches of a fork were stepped under one chain: a state no source serves as a set.
    pub linked: bool,
    /// The digest of every stepped entry of this chain, in seq order.
    pub digest: Hash,
}

/// What a state contains: per chain, the entries its history stepped from its base ([module docs](self)).
///
/// Two are equal if the entries are. What else its history was stepped with goes along beside that ([`Self::came`]): for whether
/// one state may stand for another, ask [`Self::same_history`].
#[derive(Clone, Debug, Default)]
pub struct Vector {
    base: Option<Hash>,
    chains: BTreeMap<ChainId, ChainMark>,
    /// (The full review's recovery finding 1) Per chain, the seqs skipped between two stepped entries, as inclusive
    /// ranges in seq order: exactly which places a hole leaves out, so the replica can ask the source about each one
    /// (void, or held by the member filter) rather than trade one place for another by count. (Regions, step 5) What concerns only
    /// others isn't sent, so these grow for as long as a world goes on: copies share them.
    gaps: BTreeMap<ChainId, Runs<(u64, u64)>>,
    /// (M3 A8, 1c-1) Per chain, the last entry stepped before each gap: with the head, one entry of each unbroken run, so
    /// where they lie on the source's path says whether every stepped entry does (a chain is hash-linked).
    ends: BTreeMap<ChainId, Runs<(u64, EntryRef)>>,
    came: u64,
}

impl PartialEq for Vector {
    fn eq(&self, o: &Vector) -> bool {
        (self.base, &self.chains, &self.gaps, &self.ends) == (o.base, &o.chains, &o.gaps, &o.ends)
    }
}

impl Eq for Vector {}

/// An entry as a vector folds it.
#[derive(Clone, Copy, Debug)]
pub struct Stepped {
    pub chain: ChainId,
    pub seq: u64,
    pub entry: EntryRef,
    /// The entry before it on its chain, as it names it: `None` for the chain's first.
    pub prev: Option<EntryRef>,
}

impl Stepped {
    pub fn of(e: &SignedEntry) -> Stepped {
        Stepped { chain: e.entry.chain, seq: e.entry.seq, entry: e.id(), prev: e.entry.prev }
    }
}

impl Vector {
    /// The vector of the state an import installed with root `root`: no entry stepped since.
    pub fn based_on(root: Hash) -> Vector {
        Vector { base: Some(root), ..Vector::default() }
    }

    /// (Regions) A sum over all else that changed what its history was stepped with, no entry of anybody's: cells and things
    /// that came in, a member's end, who is silent ([`crate::replica::cells`]). 0 where there is none.
    pub fn came(&self) -> u64 {
        self.came
    }

    /// Whether two states of one frame were stepped with the same: entries, and all else.
    pub fn same_history(&self, o: &Vector) -> bool {
        self == o && self.came == o.came
    }

    /// Puts one more in, or takes it out again.
    pub(crate) fn add_came(&mut self, tag: u64) {
        self.came ^= tag;
    }

    pub(crate) fn with_came(self, came: u64) -> Vector {
        Vector { came, ..self }
    }

    /// The import root this vector counts from, or `None` from frame 0 of the world.
    pub fn base(&self) -> Option<Hash> {
        self.base
    }

    /// A chain's mark, if the history stepped any of its entries.
    pub fn chain(&self, chain: &ChainId) -> Option<&ChainMark> {
        self.chains.get(chain)
    }

    /// The seqs skipped between `chain`'s stepped entries, as inclusive ranges in seq order (not those below its first
    /// stepped entry: [`ChainMark::first`]).
    pub fn gaps(&self, chain: &ChainId) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.gaps.get(chain).into_iter().flat_map(Runs::iter).copied()
    }

    /// [`Self::gaps`] as a list that shares what is the same with those of other states.
    pub(crate) fn gap_runs(&self, chain: &ChainId) -> Runs<(u64, u64)> {
        self.gaps.get(chain).cloned().unwrap_or_default()
    }

    /// The last entry stepped before each of `chain`'s gaps, in seq order.
    pub fn ends(&self, chain: &ChainId) -> impl Iterator<Item = (u64, EntryRef)> + '_ {
        self.ends.get(chain).into_iter().flat_map(Runs::iter).copied()
    }

    /// Every chain's mark, by chain id.
    pub fn chains(&self) -> impl Iterator<Item = (&ChainId, &ChainMark)> {
        self.chains.iter()
    }

    /// Fold in the entries stepped at `frame`, in any order. Frames must be folded in order.
    pub fn fold_frame(&mut self, frame: Frame, mut stepped: Vec<Stepped>) {
        stepped.sort_unstable_by_key(|e| (e.chain, e.seq));
        for Stepped { chain, seq, entry, prev: names } in stepped {
            let last = self.chains.get(&chain).copied();
            let (count, prev) = last.map_or((0, None), |m| (m.count, Some(m.digest)));
            let mut linked = last.is_none_or(|m| m.linked);
            if let Some(m) = last {
                if seq > m.seq.saturating_add(1) {
                    self.gaps.entry(chain).or_default().push((m.seq + 1, seq - 1));
                    self.ends.entry(chain).or_default().push((m.seq, m.entry));
                } else {
                    linked &= names == Some(m.entry);
                }
            }
            let (first, first_prev) = last.map_or((seq, names), |m| (m.first, m.first_prev));
            let mut h = Hasher::new(VECTOR);
            h.write_u8(u8::from(prev.is_some()));
            if let Some(prev) = prev {
                h.write_hash(&prev);
            }
            h.write_u64(frame.0).write_u64(seq).write_hash(&entry.0);
            let digest = h.finish();
            self.chains.insert(chain, ChainMark { seq, entry, count: count + 1, first, first_prev, linked, digest });
        }
    }

    /// [`Self::fold_frame`] for the signed entries stepped at `frame`.
    pub fn fold_entries<'a>(&mut self, frame: Frame, entries: impl IntoIterator<Item = &'a SignedEntry>) {
        self.fold_frame(frame, entries.into_iter().map(Stepped::of).collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> EntryRef {
        EntryRef(Hash([n; 32]))
    }

    /// Entries as `(chain, seq, id)`, each naming the entry of the seq before it as [`id`] numbers them.
    fn steps(of: &[(ChainId, u64, EntryRef)]) -> Vec<Stepped> {
        let prev = |e: &EntryRef| e.0.0[0].checked_sub(1).filter(|n| *n > 0).map(id);
        of.iter().map(|(chain, seq, e)| Stepped { chain: *chain, seq: *seq, entry: *e, prev: prev(e) }).collect()
    }

    #[test]
    fn the_same_entries_in_any_order_within_a_frame_give_one_vector() {
        let (a, b) = (ChainId(Hash([1; 32])), ChainId(Hash([2; 32])));
        let mut x = Vector::default();
        x.fold_frame(Frame(4), steps(&[(b, 1, id(3)), (a, 1, id(1)), (a, 2, id(2))]));
        let mut y = Vector::default();
        y.fold_frame(Frame(4), steps(&[(a, 2, id(2)), (b, 1, id(3)), (a, 1, id(1))]));
        assert_eq!(x, y);
        assert_eq!(x.chain(&a).map(|m| (m.seq, m.count)), Some((2, 2)));
    }

    /// (Recovery finding 1) The places a hole leaves out are known exactly: below the first stepped entry, and between
    /// stepped ones.
    #[test]
    fn a_vector_knows_which_seqs_its_holes_leave_out() {
        let (a, b) = (ChainId(Hash([1; 32])), ChainId(Hash([2; 32])));
        let mut x = Vector::default();
        x.fold_frame(Frame(4), steps(&[(a, 2, id(2)), (a, 3, id(3)), (b, 1, id(9))]));
        x.fold_frame(Frame(9), steps(&[(a, 6, id(6))]));
        x.fold_frame(Frame(12), steps(&[(a, 8, id(8)), (b, 2, id(10))]));
        let m = x.chain(&a).unwrap();
        assert_eq!((m.first, m.seq, m.count), (2, 8, 4));
        assert!(x.gaps(&a).eq([(4, 5), (7, 7)]));
        assert_eq!(x.gaps(&b).count(), 0);
    }

    /// (M3 A8, 1c-1) A vector knows the run ends that pin its chains' branches: the entry before each gap; and it knows
    /// when an entry doesn't follow the one stepped before it (a fork's other branch), which its head and count hide.
    #[test]
    fn a_vector_knows_its_runs_ends_and_a_switched_branch() {
        let a = ChainId(Hash([1; 32]));
        let mut x = Vector::default();
        x.fold_frame(Frame(4), steps(&[(a, 1, id(1)), (a, 2, id(2))]));
        x.fold_frame(Frame(9), steps(&[(a, 5, id(5)), (a, 6, id(6))]));
        assert!(x.ends(&a).eq([(2, id(2))]));
        assert!(x.chain(&a).unwrap().linked);
        // The winning branch's 7 follows another 6 than the one stepped.
        x.fold_frame(Frame(12), vec![Stepped { chain: a, seq: 7, entry: id(7), prev: Some(id(66)) }]);
        x.fold_frame(Frame(13), steps(&[(a, 8, id(8))]));
        let m = x.chain(&a).unwrap();
        assert_eq!((m.linked, m.seq, m.count), (false, 8, 6), "once broken, it stays so");
    }

    #[test]
    fn a_hole_in_a_chain_changes_the_vector_where_head_and_count_would_not() {
        let a = ChainId(Hash([1; 32]));
        let mut x = Vector::default();
        x.fold_frame(Frame(4), steps(&[(a, 1, id(1)), (a, 2, id(2)), (a, 4, id(4))]));
        let mut y = Vector::default();
        y.fold_frame(Frame(4), steps(&[(a, 1, id(1)), (a, 3, id(3)), (a, 4, id(4))]));
        let (mx, my) = (x.chain(&a).unwrap(), y.chain(&a).unwrap());
        assert_eq!((mx.seq, mx.entry, mx.count), (my.seq, my.entry, my.count));
        assert_ne!(x, y);
    }

    #[test]
    fn the_same_entries_stepped_at_another_frame_give_another_vector() {
        let a = ChainId(Hash([1; 32]));
        let mut x = Vector::default();
        x.fold_frame(Frame(4), steps(&[(a, 1, id(1))]));
        let mut y = Vector::default();
        y.fold_frame(Frame(5), steps(&[(a, 1, id(1))]));
        assert_ne!(x, y);
    }

    #[test]
    fn vectors_on_different_bases_differ() {
        assert_ne!(Vector::default(), Vector::based_on(Hash([9; 32])));
        assert_eq!(Vector::based_on(Hash([9; 32])), Vector::based_on(Hash([9; 32])));
    }
}
