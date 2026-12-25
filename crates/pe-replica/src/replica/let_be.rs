//! (Regions) The places of others' chains that this world has nothing of, and never will, though their entries may be here: what somebody did before this world's start, and whoever
//! gave the start hadn't heard of, since it was no business of theirs ([`super::ReplicaImpl::leave_out_places`]). Such a place is no gap in what this world holds: whoever waited for
//! it to close would never state a frame, nor give one.

use std::collections::BTreeMap;

use pe_seams::{ChainId, EntrySource};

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

    /// Those of `chain` past `after` up to `through`.
    fn runs(&self, chain: &ChainId, after: u64, through: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
        let runs = self.0.get(chain).filter(|_| after < through);
        let runs = runs.into_iter().flat_map(move |r| r.range(..=through).rev().take_while(move |(_, b)| **b > after));
        runs.map(move |(a, b)| ((*a).max(after + 1), (*b).min(through)))
    }

    /// How many places of `chain` past `after` up to `through` have nothing that belongs into this world: void or held back, as `source` has it, or among these. One that is both
    /// counts once: somebody may be taken out later, as of before they did it.
    pub(super) fn out(&self, source: &dyn EntrySource, chain: &ChainId, after: u64, through: u64) -> u64 {
        let of_source =
            |after, through| source.voided_on(chain, after, through) + source.held_on(chain, after, through);
        let own = self.runs(chain, after, through).map(|(a, b)| (b - a + 1).saturating_sub(of_source(a - 1, b)));
        own.sum::<u64>() + of_source(after, through)
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::{Frame, Hash, SignedEntry};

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
        let of = |after, through| l.out(&Nothing, &c, after, through);
        assert_eq!([of(3, 7), of(4, 6), of(0, 11), of(7, 9), of(9, 12), of(6, 6), of(7, 3)], [4, 2, 5, 0, 2, 0, 0]);
        assert_eq!(l.out(&Nothing, &other, 0, 20), 0);
        // (@chunks-reviewer) Places 6 to 8 are held back since, and 12 is void: 6, 7 and 12 are among these as well. Red with those counted twice.
        let of = |after, through| l.out(&Held, &c, after, through);
        assert_eq!([of(3, 7), of(3, 8), of(5, 8), of(0, 12)], [4, 5, 3, 7]);
        l.clear();
        assert_eq!((l.out(&Nothing, &c, 0, 20), l.out(&Held, &c, 0, 20)), (0, 4));
    }

    struct Nothing;
    struct Held;

    macro_rules! nothing_here {
        () => {
            fn entries_at(&self, _: Frame) -> Option<&[SignedEntry]> {
                None
            }
            fn kept_from(&self) -> Frame {
                Frame(0)
            }
            fn take_changed_from(&mut self) -> Option<Frame> {
                None
            }
        };
    }

    impl EntrySource for Nothing {
        nothing_here!();
    }

    impl EntrySource for Held {
        nothing_here!();
        fn voided_on(&self, _: &ChainId, after: u64, through: u64) -> u64 {
            u64::from((after + 1..=through).contains(&12))
        }
        fn held_on(&self, _: &ChainId, after: u64, through: u64) -> u64 {
            (after + 1..=through).filter(|q| (6..=8).contains(q)).count() as u64
        }
    }
}
