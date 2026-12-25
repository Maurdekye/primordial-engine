//! (Regions) The places of others' chains that this world has nothing of, and never will, though their entries may be here: what somebody did before this world's start, and whoever
//! gave the start hadn't heard of, since it was no business of theirs ([`super::ReplicaImpl::leave_out_places`]). Such a place is no gap in what this world holds: whoever waited for
//! it to close would never state a frame, nor give one.

use std::collections::BTreeMap;

use pe_seams::ChainId;

/// By chain, in runs: the first place of each with its last. No two of a chain touch.
#[derive(Clone, Debug, Default)]
pub(super) struct LetBe(BTreeMap<ChainId, BTreeMap<u64, u64>>);

impl LetBe {
    pub(super) fn insert(&mut self, chain: ChainId, seq: u64) {
        let runs = self.0.entry(chain).or_default();
        let before = runs.range(..=seq).next_back().map(|(a, b)| (*a, *b)).filter(|(_, b)| b.saturating_add(1) >= seq);
        if before.is_some_and(|(_, b)| b >= seq) {
            return;
        }
        let to = seq.checked_add(1).and_then(|next| runs.remove(&next)).unwrap_or(seq);
        runs.insert(before.map_or(seq, |(a, _)| a), to);
    }

    /// How many places of `chain` past `after` up to `through` are among them.
    pub(super) fn count(&self, chain: &ChainId, after: u64, through: u64) -> u64 {
        let Some(runs) = self.0.get(chain).filter(|_| after < through) else { return 0 };
        let runs = runs.range(..=through).rev().take_while(|(_, b)| **b > after);
        runs.map(|(a, b)| (*b).min(through) - (*a).max(after + 1) + 1).sum()
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::Hash;

    use super::*;

    /// Places come in any order, some twice. Red with a run that isn't joined to the one before or after it counted twice or not at all.
    #[test]
    fn places_are_counted_once_in_any_order() {
        let [c, other] = [1, 2].map(|n| ChainId(Hash([n; 32])));
        let mut l = LetBe::default();
        for seq in [5, 7, 6, 6, 4, 10, 12, 5, u64::MAX] {
            l.insert(c, seq);
        }
        assert_eq!(l.0[&c], BTreeMap::from([(4, 7), (10, 10), (12, 12), (u64::MAX, u64::MAX)]));
        let of = |after, through| l.count(&c, after, through);
        assert_eq!([of(3, 7), of(4, 6), of(0, 11), of(7, 9), of(9, 12), of(6, 6), of(7, 3)], [4, 2, 5, 0, 2, 0, 0]);
        assert_eq!(l.count(&other, 0, 20), 0);
        l.clear();
        assert_eq!(l.count(&c, 0, 20), 0);
    }
}
