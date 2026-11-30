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
    /// The digest of every stepped entry of this chain, in seq order.
    pub digest: Hash,
}

/// What a state contains: per chain, the entries its history stepped from its base ([module docs](self)).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vector {
    base: Option<Hash>,
    chains: BTreeMap<ChainId, ChainMark>,
}

impl Vector {
    /// The vector of the state an import installed with root `root`: no entry stepped since.
    pub fn based_on(root: Hash) -> Vector {
        Vector { base: Some(root), chains: BTreeMap::new() }
    }

    /// The import root this vector counts from, or `None` from frame 0 of the world.
    pub fn base(&self) -> Option<Hash> {
        self.base
    }

    /// A chain's mark, if the history stepped any of its entries.
    pub fn chain(&self, chain: &ChainId) -> Option<&ChainMark> {
        self.chains.get(chain)
    }

    /// Every chain's mark, by chain id.
    pub fn chains(&self) -> impl Iterator<Item = (&ChainId, &ChainMark)> {
        self.chains.iter()
    }

    /// Fold in the entries stepped at `frame`, as `(chain, seq, id)`, in any order. Frames must be folded in order.
    pub fn fold_frame(&mut self, frame: Frame, mut stepped: Vec<(ChainId, u64, EntryRef)>) {
        stepped.sort_unstable_by_key(|&(chain, seq, _)| (chain, seq));
        for (chain, seq, entry) in stepped {
            let (count, prev) = self.chains.get(&chain).map_or((0, None), |m| (m.count, Some(m.digest)));
            let mut h = Hasher::new(VECTOR);
            h.write_u8(u8::from(prev.is_some()));
            if let Some(prev) = prev {
                h.write_hash(&prev);
            }
            h.write_u64(frame.0).write_u64(seq).write_hash(&entry.0);
            self.chains.insert(chain, ChainMark { seq, entry, count: count + 1, digest: h.finish() });
        }
    }

    /// [`Self::fold_frame`] for the signed entries stepped at `frame`.
    pub fn fold_entries<'a>(&mut self, frame: Frame, entries: impl IntoIterator<Item = &'a SignedEntry>) {
        self.fold_frame(frame, entries.into_iter().map(|e| (e.entry.chain, e.entry.seq, e.id())).collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> EntryRef {
        EntryRef(Hash([n; 32]))
    }

    #[test]
    fn the_same_entries_in_any_order_within_a_frame_give_one_vector() {
        let (a, b) = (ChainId(Hash([1; 32])), ChainId(Hash([2; 32])));
        let mut x = Vector::default();
        x.fold_frame(Frame(4), vec![(b, 1, id(3)), (a, 1, id(1)), (a, 2, id(2))]);
        let mut y = Vector::default();
        y.fold_frame(Frame(4), vec![(a, 2, id(2)), (b, 1, id(3)), (a, 1, id(1))]);
        assert_eq!(x, y);
        assert_eq!(x.chain(&a).map(|m| (m.seq, m.count)), Some((2, 2)));
    }

    #[test]
    fn a_hole_in_a_chain_changes_the_vector_where_head_and_count_would_not() {
        let a = ChainId(Hash([1; 32]));
        let mut x = Vector::default();
        x.fold_frame(Frame(4), vec![(a, 1, id(1)), (a, 2, id(2)), (a, 4, id(4))]);
        let mut y = Vector::default();
        y.fold_frame(Frame(4), vec![(a, 1, id(1)), (a, 3, id(3)), (a, 4, id(4))]);
        let (mx, my) = (x.chain(&a).unwrap(), y.chain(&a).unwrap());
        assert_eq!((mx.seq, mx.entry, mx.count), (my.seq, my.entry, my.count));
        assert_ne!(x, y);
    }

    #[test]
    fn the_same_entries_stepped_at_another_frame_give_another_vector() {
        let a = ChainId(Hash([1; 32]));
        let mut x = Vector::default();
        x.fold_frame(Frame(4), vec![(a, 1, id(1))]);
        let mut y = Vector::default();
        y.fold_frame(Frame(5), vec![(a, 1, id(1))]);
        assert_ne!(x, y);
    }

    #[test]
    fn vectors_on_different_bases_differ() {
        assert_ne!(Vector::default(), Vector::based_on(Hash([9; 32])));
        assert_eq!(Vector::based_on(Hash([9; 32])), Vector::based_on(Hash([9; 32])));
    }
}
