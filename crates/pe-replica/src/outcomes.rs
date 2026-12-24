//! The outcome this replica told for each entry, with a digest of each frame's told outcomes kept beside them.
//!
//! A history swap re-steps the whole span from this member's import to its T, and most of its records say what the
//! views were already told. Comparing them one by one cost about 3 µs per frame of the fetch's span on the live thread
//! (@api-eng's split: 20.0 ms of a 25.8 ms swap tick at 180 s). With a digest per frame on both sides, the install
//! compares one digest a frame and walks only the frames that differ, so its work follows what the swap changes, not
//! the span it re-stepped (@engine-architect's option (a), 2026-12-10).
//!
//! The outcomes lag with the views (@engine-architect, 2026-12-10): a swap's changed records are queued and noted over
//! the next advances (`ReplicaImpl::drain_notes`), and each is told here when it is noted, so WorldApi's `outcome` and
//! the views say the same at every tick. Each told outcome carries the write sequence it was told under, and each
//! re-derivation (a swap's install over its span, a live roll-back, a removal) logs its sequence and frames: a queued
//! record is noted only if neither a newer write of its entry nor a newer re-derivation over its frame came after its
//! batch ([`Outcomes::superseded`]).
//!
//! A frame's digest is the wrapping sum of a keyed hash of each `(entry, outcome)` told at it, and their count: equal
//! multisets give equal digests whatever the order they were told in. The hash keys are drawn once per process, so a
//! digest means nothing outside it: it is never saved, sent or compared across processes.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::BuildHasher;
use std::sync::OnceLock;

use pe_seams::{EntryRef, Frame, Outcome};

/// One frame's digest: the wrapping sum of its records' keyed hashes, and how many there are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FrameDigest {
    sum: u64,
    count: u64,
}

impl FrameDigest {
    /// Adds one record's.
    pub(crate) fn add(&mut self, entry: &EntryRef, outcome: &Outcome) {
        self.sum = self.sum.wrapping_add(record_hash(entry, outcome));
        self.count += 1;
    }

    /// Takes one record's out, one [`Self::add`]ed before.
    fn sub(&mut self, entry: &EntryRef, outcome: &Outcome) {
        self.sum = self.sum.wrapping_sub(record_hash(entry, outcome));
        self.count -= 1;
    }
}

/// The keyed hash of one `(entry, outcome)`: the same in every thread of this process.
fn record_hash(entry: &EntryRef, outcome: &Outcome) -> u64 {
    static KEYS: OnceLock<RandomState> = OnceLock::new();
    KEYS.get_or_init(RandomState::new).hash_one((entry, outcome))
}

/// The digests of `records` (`(frame, entry, outcome)` in any order), by frame.
pub(crate) fn digests<'a>(
    records: impl IntoIterator<Item = (Frame, &'a EntryRef, &'a Outcome)>,
) -> BTreeMap<Frame, FrameDigest> {
    let mut by_frame: BTreeMap<Frame, FrameDigest> = BTreeMap::new();
    for (f, entry, outcome) in records {
        by_frame.entry(f).or_default().add(entry, outcome);
    }
    by_frame
}

/// One told outcome and the write sequence it was told under.
#[derive(Clone, Debug)]
struct Told {
    told: (Frame, Outcome),
    seq: u64,
}

/// The outcome told for each entry, at its frame, and each frame's digest of them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Outcomes {
    by_entry: BTreeMap<EntryRef, Told>,
    by_frame: BTreeMap<Frame, FrameDigest>,
    /// Each entry of `by_entry` at the frame it is told at: a roll-back finds those it drops here, without reading the
    /// rest.
    at: BTreeSet<(Frame, EntryRef)>,
    /// The last write sequence handed out ([`Self::stamp`]).
    seq: u64,
    /// The re-derivations since the oldest queued batch: `(sequence, from, to)`, frames `[from, to)`, in sequence
    /// order. Cleared by [`Self::prune_log`] once no batch older than an entry is queued.
    rederived: Vec<(u64, Frame, Frame)>,
}

impl Outcomes {
    /// How many entries' outcomes are held.
    pub(crate) fn len(&self) -> usize {
        self.by_entry.len()
    }

    pub(crate) fn get(&self, entry: &EntryRef) -> Option<&(Frame, Outcome)> {
        self.by_entry.get(entry).map(|t| &t.told)
    }

    /// A new write sequence, newer than every one before.
    pub(crate) fn stamp(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// Tells `entry`'s outcome at `frame` under a new write sequence, replacing the one told before, wherever it was.
    pub(crate) fn insert(&mut self, entry: EntryRef, told: (Frame, Outcome)) {
        let seq = self.stamp();
        self.insert_at(entry, told, seq);
    }

    /// Tells `entry`'s outcome at `frame` under the write sequence `seq` (a queued batch's, as it drains): a later
    /// batch's record of the entry is then still newer than this write.
    pub(crate) fn insert_at(&mut self, entry: EntryRef, (frame, outcome): (Frame, Outcome), seq: u64) {
        if let Some(Told { told: (f, old), .. }) = self.by_entry.get(&entry) {
            if *f == frame && *old == outcome {
                if let Some(t) = self.by_entry.get_mut(&entry) {
                    t.seq = t.seq.max(seq);
                }
                return;
            }
            let (f, old) = (*f, old.clone());
            self.take_digest(f, &entry, &old);
            if f != frame {
                self.at.remove(&(f, entry));
            }
        }
        self.at.insert((frame, entry));
        self.by_frame.entry(frame).or_default().add(&entry, &outcome);
        self.by_entry.insert(entry, Told { told: (frame, outcome), seq });
    }

    /// Logs a re-derivation of frames `[from, to)` under a new write sequence, which it returns: a record queued
    /// before it at a frame there is superseded (@engine-architect's amendment A).
    pub(crate) fn rederive(&mut self, from: Frame, to: Frame) -> u64 {
        let seq = self.stamp();
        if from < to {
            self.rederived.push((seq, from, to));
        }
        seq
    }

    /// Whether a record of `entry` at `frame`, queued under `seq`, was superseded since: the entry written under a
    /// newer sequence (a live step, a settle's Dropped, a later batch), or its frame re-derived under one.
    pub(crate) fn superseded(&self, entry: &EntryRef, frame: Frame, seq: u64) -> bool {
        self.by_entry.get(entry).is_some_and(|t| t.seq > seq)
            || self
                .rederived
                .iter()
                .rev()
                .take_while(|(s, ..)| *s > seq)
                .any(|(_, from, to)| (*from..*to).contains(&frame))
    }

    /// Drops the log's re-derivations no batch queued under `oldest` or later can be superseded by (all of them when
    /// none is queued).
    pub(crate) fn prune_log(&mut self, oldest: Option<u64>) {
        match oldest {
            Some(seq) => self.rederived.retain(|(s, ..)| *s > seq),
            None => self.rederived.clear(),
        }
    }

    fn take_digest(&mut self, f: Frame, entry: &EntryRef, outcome: &Outcome) {
        if let Some(d) = self.by_frame.get_mut(&f) {
            d.sub(entry, outcome);
            if d.count == 0 {
                self.by_frame.remove(&f);
            }
        }
    }

    /// Forgets the outcomes told below `from`. Reads only those.
    fn cut_below(&mut self, from: Frame) {
        while let Some((_, entry)) = self.at.first().copied().filter(|(f, _)| *f < from) {
            self.at.pop_first();
            self.by_entry.remove(&entry);
        }
        while self.by_frame.first_key_value().is_some_and(|(f, _)| *f < from) {
            self.by_frame.pop_first();
        }
    }

    /// Forgets the outcomes told at or above `k`, the history there being re-derived (a roll-back, a re-base). Reads
    /// only those: a roll-back of a few frames costs the same however many are held.
    pub(crate) fn forget_from(&mut self, k: Frame) {
        self.rederive(k, Frame(u64::MAX));
        while let Some((_, entry)) = self.at.last().copied().filter(|(f, _)| *f >= k) {
            self.at.pop_last();
            self.by_entry.remove(&entry);
        }
        while self.by_frame.last_key_value().is_some_and(|(f, _)| *f >= k) {
            self.by_frame.pop_last();
        }
    }

    /// Keeps only the outcomes told at or above `from`.
    pub(crate) fn drop_below(&mut self, from: Frame) {
        self.rederive(Frame(0), from);
        self.cut_below(from);
    }

    /// (Outcomes floor) Forgets the outcomes told below `from`, re-deriving nothing: the caller has no queued record
    /// below it (the replica's `raise_outcomes_floor`).
    pub(crate) fn forget_below(&mut self, from: Frame) {
        self.cut_below(from);
    }

    /// The frames from `from` below `to` with outcomes told, and their digests, in frame order.
    pub(crate) fn digests(&self, from: Frame, to: Frame) -> impl Iterator<Item = (Frame, FrameDigest)> + '_ {
        self.by_frame.range(from..to).map(|(f, d)| (*f, *d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::VoidReason;

    fn entry(n: u8) -> EntryRef {
        EntryRef(pe_seams::Hash([n; 32]))
    }

    fn dropped(r: VoidReason) -> Outcome {
        Outcome::Dropped { reason: r }
    }

    /// A frame's digest is its multiset's, whatever the order its outcomes were told in or how often one was replaced:
    /// it equals the digest of the same records counted afresh.
    #[test]
    fn a_frame_s_digest_is_that_of_the_outcomes_told_there_now() {
        let mut o = Outcomes::default();
        o.insert(entry(1), (Frame(5), dropped(VoidReason::Unserved)));
        o.insert(entry(2), (Frame(5), dropped(VoidReason::Late)));
        o.insert(entry(3), (Frame(7), dropped(VoidReason::Unserved)));
        // Moved to another frame, and changed in place.
        o.insert(entry(3), (Frame(5), dropped(VoidReason::Unserved)));
        o.insert(entry(1), (Frame(5), dropped(VoidReason::Late)));
        let (e1, e2, e3) = (entry(1), entry(2), entry(3));
        let (late, unserved) = (dropped(VoidReason::Late), dropped(VoidReason::Unserved));
        let fresh = digests([(Frame(5), &e3, &unserved), (Frame(5), &e1, &late), (Frame(5), &e2, &late)]);
        let ours: BTreeMap<Frame, FrameDigest> = o.digests(Frame(0), Frame(10)).collect();
        assert_eq!(ours, fresh, "frame 7 emptied out, frame 5 the three now told there");
        let other = digests([(Frame(5), &e3, &unserved), (Frame(5), &e1, &unserved), (Frame(5), &e2, &late)]);
        assert_ne!(ours, other, "one outcome differs: the digest does");
        o.forget_from(Frame(5));
        assert_eq!(o.digests(Frame(0), Frame(10)).count(), 0);
        assert!(o.get(&e1).is_none());
    }

    /// Told, moved, changed and dropped at random, the store holds what one holds that reads every entry at each drop,
    /// with the digests of those counted afresh.
    #[test]
    fn what_is_dropped_by_frame_is_what_going_over_every_entry_drops() {
        let mut n = 1u64;
        let mut upto = |m: u64| {
            n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (n >> 33) % m
        };
        let (mut o, mut plain) = (Outcomes::default(), BTreeMap::<EntryRef, (Frame, Outcome)>::new());
        let (mut moved, mut dropped_some) = (0, 0);
        for step in 0..20_000 {
            let (f, before) = (Frame(upto(40)), plain.len());
            match upto(20) {
                0 => {
                    o.forget_from(f);
                    plain.retain(|_, t| t.0 < f);
                }
                1 => {
                    o.forget_below(f);
                    plain.retain(|_, t| t.0 >= f);
                }
                2 => {
                    o.drop_below(f);
                    plain.retain(|_, t| t.0 >= f);
                }
                _ => {
                    let told = (f, dropped(if upto(2) == 0 { VoidReason::Late } else { VoidReason::Unserved }));
                    let e = entry(upto(60) as u8);
                    o.insert(e, told.clone());
                    moved += usize::from(plain.insert(e, told).is_some_and(|was| was.0 != f));
                }
            }
            dropped_some += usize::from(plain.len() < before);
            let held: BTreeMap<EntryRef, (Frame, Outcome)> =
                o.by_entry.iter().map(|(e, t)| (*e, t.told.clone())).collect();
            assert_eq!(held, plain, "after step {step}");
            assert_eq!(o.by_frame, digests(plain.iter().map(|(e, (f, out))| (*f, e, out))), "after step {step}");
            assert_eq!(o.at, plain.iter().map(|(e, (f, _))| (*f, *e)).collect(), "after step {step}");
        }
        assert!(moved > 1_000 && dropped_some > 500, "{moved} moved, {dropped_some} drops");
    }
}
