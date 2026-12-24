//! An author's announcements before the newest one. An announcement says: "I stamp nothing below `next` any more, beyond these chains'
//! ends" ([`codec::Heads`]). All of them hold, so an entry that comes in is held against those before the newest too, as long as something
//! that the newest names is missing here ([`Node::check_promise`]).
//!
//! No honest player can be caught by it: they stamp nothing below what any announcement of theirs said, however late or in whatever order
//! their entries come.

use std::collections::{BTreeMap, VecDeque};

use pe_seams::{ChainHead, Frame, MemberKey, SignedEntry};

use super::Node;
use crate::codec::Heads;

/// How many are kept of each author, about 32 KB at most. Each names no more than the ones after it, so the oldest is held against the most
/// entries, and the newest promises the highest frame: of the others the one goes whose promise lies closest above the one before it
/// (@engine-architect). So they stay spread over the whole time.
const KEPT: usize = 32;

/// Whether an announcement up to `next`, with these ends of its author's chains, says that there is no such entry as `e`.
pub(super) fn denies(next: Frame, chains: &[ChainHead], e: &SignedEntry) -> bool {
    let named = chains.iter().find(|c| c.chain == e.entry.chain).map(|c| c.seq);
    e.entry.stamp < next && named.is_none_or(|seq| e.entry.seq > seq)
}

#[derive(Default)]
pub(super) struct Older(BTreeMap<MemberKey, VecDeque<Heads>>);

impl Older {
    /// `was` was an author's newest announcement until now, before one with the ends `now`. `lacks`: something that the new one of the same
    /// game names isn't here. One with the same ends as the next promises less than that and says nothing more, so it goes.
    pub(super) fn replaced(&mut self, was: Heads, now: &[ChainHead], lacks: bool) {
        if !lacks {
            self.0.remove(&was.author);
            return;
        }
        if was.chains == now {
            return;
        }
        let of = self.0.entry(was.author).or_default();
        of.push_back(was);
        if of.len() > KEPT {
            let above = |i: &usize| of[*i].next.0.saturating_sub(of[*i - 1].next.0);
            let closest = (1..of.len() - 1).min_by_key(above);
            closest.map(|i| of.remove(i));
        }
    }

    pub(super) fn has(&self, author: &MemberKey) -> bool {
        self.0.contains_key(author)
    }

    /// The newest one that says that there is no such entry as `e`. Only entries from `opened` on count, and from where the
    /// announcement's game came in.
    pub(super) fn denies(&self, e: &SignedEntry, opened: Frame) -> Option<&Heads> {
        let of = self.0.get(&e.entry.author)?;
        of.iter().rev().find(|h| e.entry.stamp >= opened.max(h.back) && denies(h.next, &h.chains, e))
    }

    pub(super) fn forget(&mut self, author: &MemberKey) {
        self.0.remove(author);
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn only_of(&mut self, members: &[MemberKey]) {
        self.0.retain(|k, _| members.contains(k));
    }
}

impl Node {
    /// `author`'s newest announcement, as they signed it.
    pub(super) fn newest_heads(&self, author: &MemberKey) -> Option<Heads> {
        let (next, chains, _) = self.announced.get(author)?;
        let (back, sig) = *self.announced_sigs.get(author)?;
        Some(Heads { author: *author, next: *next, back, chains: chains.clone(), sig })
    }

    /// Whether an entry that one of these names isn't here, or something before it.
    pub(super) fn lacks_one_of(&self, chains: &[ChainHead]) -> bool {
        chains.iter().any(|c| self.linked_seq(&pe_log::ChainKey { author: c.author, chain: c.chain }) < c.seq)
    }

    /// For how many authors older announcements are kept.
    #[cfg(test)]
    pub(crate) fn authors_with_older_announcements(&self) -> usize {
        self.older.0.len()
    }

    /// How many of `author`'s older announcements are kept.
    #[cfg(test)]
    pub(crate) fn older_announcements_of(&self, author: &MemberKey) -> usize {
        self.older.0.get(author).map_or(0, VecDeque::len)
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::{ChainId, EntryRef, Hash, Signature};

    use super::*;

    const WHO: MemberKey = MemberKey([3; 32]);

    fn ends(seq: u64) -> Vec<ChainHead> {
        vec![ChainHead { chain: ChainId(Hash([1; 32])), author: WHO, seq, entry: EntryRef(Hash([7; 32])) }]
    }

    fn says(next: u64, seq: u64) -> Heads {
        Heads { author: WHO, next: Frame(next), back: Frame(0), chains: ends(seq), sig: Signature([0; 64]) }
    }

    fn kept(o: &Older) -> Vec<u64> {
        o.0.get(&WHO).into_iter().flatten().map(|h| h.next.0).collect()
    }

    /// However many there were, the first and the newest are kept, and the others lie spread over the time between. Red if always the one
    /// after the first goes: all from between the two are missing then.
    #[test]
    fn those_that_are_kept_lie_spread_over_the_whole_time() {
        for n in [20, 40, 64, 1_000] {
            let mut o = Older::default();
            (0..n).for_each(|i| o.replaced(says(10 * i, i), &ends(i + 1), true));
            let k = kept(&o);
            assert_eq!((k.len(), k.first(), k.last()), (KEPT.min(n as usize), Some(&0), Some(&(10 * (n - 1)))));
            let gap = k.windows(2).map(|w| w[1] - w[0]).max().expect("some");
            assert!(gap * KEPT as u64 <= 25 * n.max(KEPT as u64), "{n}: {gap} frames between two of {k:?}");
        }
    }

    /// One with the same ends as the next takes up no place. Once nothing is missing, none is kept.
    #[test]
    fn one_that_says_nothing_more_takes_up_no_place() {
        let mut o = Older::default();
        for (next, seq, now) in [(10, 1, 1), (20, 1, 1), (30, 1, 2), (40, 2, 2), (50, 2, 3)] {
            o.replaced(says(next, seq), &ends(now), true);
        }
        assert_eq!(kept(&o), [30, 50]);
        o.replaced(says(60, 3), &ends(3), false);
        assert!(!o.has(&WHO));
    }
}
