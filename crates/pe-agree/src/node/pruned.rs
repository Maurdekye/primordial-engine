//! (Regions, step 4; case 44, found by @provenance-eng) Where a chain stood at some frame, also when its entries from about then have left memory.
//!
//! Ordinary entries leave memory after a while and are on disk then. Admissions, kicks and what is held back stay. So what memory still has of a chain below its floor is no run of it, and the last one of
//! those before a frame isn't the last one of the chain: whoever took it for that had all that came after it for missing, and the world that a return had put together never stated a frame.
//!
//! The chain log knows the stamps of some of what it pruned ([`pe_log::ChainLog::checkpoint_at`]), never more than [`CHECKPOINT_SPAN`] frames apart. So a place is found with the few frames after one of
//! those read from disk, and mostly without.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use pe_log::{CHECKPOINT_SPAN, ChainKey};
use pe_seams::{EntryRef, Frame};

use super::Node;

/// An entry: its place, itself, its stamp.
pub(super) type Placed = (u64, EntryRef, Frame);

/// How many stretches are remembered. A plan asks for the same few of each chain again and again.
const STRETCHES: usize = 64;

/// What was read from disk: by chain, a stretch from one kept stamp up to the next, given by its first place and the first one after it.
#[derive(Default)]
pub(super) struct Stretches {
    /// [`super::gaps::Gaps::back`], as of when they were read: from another base a chain may go another way.
    back: u64,
    of: BTreeMap<(ChainKey, u64, u64), Arc<Vec<Placed>>>,
}

/// Which place of what a chain has pruned was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pruned {
    /// Here.
    At(u64),
    /// None of them.
    Not,
    /// None from here on. What was before that was never here.
    Before(u64),
    /// Nothing here can say: it isn't on disk any more.
    Unknown,
}

impl Node {
    /// The last of `key`'s pruned places past `above` and up to `to` that has an effect and is stamped below `before`.
    pub(super) fn last_pruned(
        &self,
        key: &ChainKey,
        (above, to): (u64, u64),
        before: Option<Frame>,
        effect: impl Fn(u64) -> bool,
    ) -> Pruned {
        let floor = self.log.floor(key);
        let mut to = to.min(floor);
        while to > above {
            let Some(from) = self.log.checkpoint_at(key, to, before) else {
                return Pruned::Before(
                    self.log.checkpoint_after(key, 0).map_or(floor, |(seq, _)| seq.saturating_sub(1)),
                );
            };
            let next = self.log.checkpoint_after(key, from.0);
            let last = next.map_or(floor, |(seq, _)| seq.saturating_sub(1)).min(to);
            // All of them are stamped before that frame, wherever they are by now.
            let all = before.is_none_or(|b| Self::latest(from.1, next) < b);
            let found = match all {
                true => (from.0.max(above + 1)..=last).rev().find(|seq| effect(*seq)),
                false => {
                    let Some(there) = self.stretch(key, from) else { return Pruned::Unknown };
                    let is = |(seq, _, stamp): &&Placed| {
                        *seq > above && *seq <= last && before.is_none_or(|b| *stamp < b) && effect(*seq)
                    };
                    there.iter().rev().find(is).map(|(seq, ..)| *seq)
                }
            };
            if let Some(seq) = found {
                return Pruned::At(seq);
            }
            to = from.0.saturating_sub(1);
        }
        Pruned::Not
    }

    /// The first of `key`'s pruned entries from `seq` on. `None` if there is none, or it isn't on disk any more.
    pub(super) fn first_pruned(&self, key: &ChainKey, seq: u64) -> Option<Placed> {
        let first = |from| self.stretch(key, from)?.iter().find(|(at, ..)| *at >= seq).copied();
        let here = self.log.checkpoint_at(key, seq, None).and_then(first);
        here.or_else(|| self.log.checkpoint_after(key, seq).and_then(first))
    }

    /// No entry of the stretch that begins at a kept stamp is stamped later. The next kept one may be long after it, and what lies between is empty then.
    fn latest(from: Frame, next: Option<(u64, Frame)>) -> Frame {
        // Twice as far as the rule goes, as one that came late can have moved the first stamp down.
        let far = Frame(from.0.saturating_add(2 * CHECKPOINT_SPAN));
        next.map_or(far, |(_, at)| at.min(far))
    }

    /// `key`'s entries from the kept stamp `from` up to the next one, by place. `None` if they aren't on disk any more.
    fn stretch(&self, key: &ChainKey, from: (u64, Frame)) -> Option<Arc<Vec<Placed>>> {
        let next = self.log.checkpoint_after(key, from.0);
        let end = next.map_or(self.log.floor(key).saturating_add(1), |(seq, _)| seq);
        let mut known = self.stretches.borrow_mut();
        if known.back != self.gaps.back {
            *known = Stretches { back: self.gaps.back, ..Stretches::default() };
        }
        if let Some(there) = known.of.get(&(*key, from.0, end)) {
            return Some(there.clone());
        }
        if from.1 < self.on_disk_from(key) {
            return None;
        }
        let mut there: BTreeMap<u64, (EntryRef, Frame)> = BTreeMap::new();
        for f in (from.1.0..=Self::latest(from.1, next).0).map(Frame) {
            let all = self.spilled_final(f)?;
            let of = all.iter().filter(|e| ChainKey::of(e) == *key && (from.0..end).contains(&e.entry.seq));
            there.extend(of.map(|e| (e.entry.seq, (e.id(), e.entry.stamp))));
        }
        let there = Arc::new(there.into_iter().map(|(seq, (id, at))| (seq, id, at)).collect::<Vec<_>>());
        if known.of.len() >= STRETCHES {
            known.of.clear();
        }
        known.of.insert((*key, from.0, end), there.clone());
        Some(there)
    }

    /// An entry of `key` at `seq` leaves memory. If it came late, a stretch may have been read without it.
    pub(super) fn is_pruned_at(&mut self, key: &ChainKey, seq: u64) {
        if seq <= self.log.floor(key) {
            self.stretches.get_mut().of.retain(|(k, ..), _| k != key);
        }
    }
}

/// The field's type in [`Node`].
pub(super) type Read = RefCell<Stretches>;
