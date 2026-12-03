//! The reach of a change: which bodies a replay must re-step (re-solve step 4, L2 of its design note,
//! @item:primordial-engine/re-solve-step-4-design-replay-only-what-a-change; approved by @design-reviewer).
//!
//! A late or changed input at frame `f` reaches some bodies. A replay that re-steps only those, and takes every other
//! body's state from the live history, gives exactly a full replay's result when three things hold:
//! - the physics is history-free between groups (the fork's canonical rules, L0);
//! - the reach is **seeded from both versions** of every changed input: the prediction the live history stepped, and
//!   the new entry, at every frame whose entries changed;
//! - a body joins the reach at the first frame it is **coupled with a reached body in either history**, the live one
//!   being replaced or the re-step, and is re-stepped from its state just before that frame.
//!
//! "Coupled" is a broad-phase pair (fat boxes) or an island link: a joint, a grab or a mover's support. Growth is never
//! built from broad-phase pairs alone (@design-reviewer's L2).
//!
//! An island link **ends when its island splits**, not when its last contact ends: Box3D splits islands lazily and
//! sleeps an island whole, so bodies sharing an island stay coupled until the split. With links ended that way, the
//! closure [`Reach::grow`] takes within a frame is exactly the island (design d2 revision 1, L2; @vdw-physics's
//! write-back spike 120682af, where a contact-closed group diverged at once).
//!
//! The live history's couplings are kept here as **begin and end events**, not per-frame snapshots, so the record's
//! memory follows churn, not islands times frames (@design-reviewer's L1). The re-step's couplings are reported to
//! [`Reach::grow`] as the replica steps.
//!
//! Nothing here is agreed state. The reach only decides what this machine re-steps; the result must equal a full
//! replay's, and the replica's debug mode checks that it does.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::Frame;

/// A coupling between two bodies, stored with the lower key first.
pub type Pair<K> = (K, K);

fn ordered<K: Ord>(a: K, b: K) -> Pair<K> {
    if a <= b { (a, b) } else { (b, a) }
}

/// One frame's coupling changes in the live history: the pairs and links that began and ended in that frame's step.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Changes<K: Ord> {
    began: BTreeSet<Pair<K>>,
    ended: BTreeSet<Pair<K>>,
}

/// The live history's couplings across the replay window, as events.
///
/// It holds the couplings active before its first frame and, for each later frame, the couplings that began and ended
/// in that frame's step, and the one-frame reads (a player's move) made in it. A coupling is active at the end of frame
/// `t` if it was active before the log's start or began at some frame up to `t`, and has not ended since. A rollback to
/// `f` drops the record of frames from `f` on, since the re-step replaces them; a trim moves the start up.
///
/// A physics restore starts the physics' own coupling log over, from the world as it is: every contact and joint, and
/// each island as a whole (pe-physics `set_couplings`). [`CouplingLog::reset_before`] takes that set as the state
/// before the restored frame. It can differ pair by pair from what the log had there, but its closure is the same
/// islands, which is all the reach reads.
#[derive(Clone, Debug)]
pub struct CouplingLog<K: Ord + Copy> {
    /// The active set before frame `k`, for the log's start and for each restore since: the first key is the start.
    before: BTreeMap<Frame, BTreeSet<Pair<K>>>,
    events: BTreeMap<Frame, Changes<K>>,
    reads: BTreeMap<Frame, BTreeSet<Pair<K>>>,
}

impl<K: Ord + Copy> CouplingLog<K> {
    /// A log whose history starts at `base`, with the couplings active at the end of that frame: its first recorded
    /// frame is `base + 1`.
    pub fn new(base: Frame, active: impl IntoIterator<Item = Pair<K>>) -> Self {
        Self::starting(Frame(base.0 + 1), active)
    }

    /// A log whose first recorded frame is `k`, with the couplings active before it.
    pub fn starting(k: Frame, active: impl IntoIterator<Item = Pair<K>>) -> Self {
        let set = active.into_iter().map(|(a, b)| ordered(a, b)).collect();
        CouplingLog { before: BTreeMap::from([(k, set)]), events: BTreeMap::new(), reads: BTreeMap::new() }
    }

    /// The frame whose end the log starts at (its first recorded frame less one).
    pub fn base(&self) -> Frame {
        Frame(self.start().0.saturating_sub(1))
    }

    pub fn start(&self) -> Frame {
        *self.before.keys().next().expect("a log has a start")
    }

    /// The couplings that began and ended in frame `frame`'s step. Frames must be recorded in order, from the log's
    /// start or its last reset on; an earlier frame's record is refused (`false`), since the re-step must first
    /// [`truncate_from`] or [`reset_before`] it.
    ///
    /// [`truncate_from`]: CouplingLog::truncate_from
    /// [`reset_before`]: CouplingLog::reset_before
    pub fn record(&mut self, frame: Frame, began: &[Pair<K>], ended: &[Pair<K>]) -> bool {
        let last_reset = *self.before.keys().next_back().expect("a log has a start");
        if frame < last_reset || self.events.keys().next_back().is_some_and(|&last| frame <= last) {
            return false;
        }
        let began: BTreeSet<_> = began.iter().map(|&(a, b)| ordered(a, b)).collect();
        let ended: BTreeSet<_> = ended.iter().map(|&(a, b)| ordered(a, b)).collect();
        if !began.is_empty() || !ended.is_empty() {
            self.events.insert(frame, Changes { began, ended });
        }
        true
    }

    /// The one-frame reads made in frame `frame`'s step (a player's move): coupled for that frame only.
    pub fn record_reads(&mut self, frame: Frame, reads: &[Pair<K>]) {
        if reads.is_empty() {
            self.reads.remove(&frame);
        } else {
            self.reads.insert(frame, reads.iter().map(|&(a, b)| ordered(a, b)).collect());
        }
    }

    /// The couplings active before frame `k`'s step (at the end of `k - 1`). Before the log's start, its start's.
    pub fn active_before(&self, k: Frame) -> BTreeSet<Pair<K>> {
        let (&from, set) =
            self.before.range(..=k).next_back().unwrap_or_else(|| self.before.iter().next().expect("start"));
        let mut active = set.clone();
        if k <= from {
            return active;
        }
        for (_, c) in self.events.range(from..k) {
            // Within one frame's step a pair can both end and begin again; its state at the frame's end is what counts,
            // so ends apply before begins.
            for p in &c.ended {
                active.remove(p);
            }
            active.extend(c.began.iter().copied());
        }
        active
    }

    /// The couplings active at the end of frame `t`, in key order.
    pub fn active_at(&self, t: Frame) -> BTreeSet<Pair<K>> {
        self.active_before(Frame(t.0 + 1))
    }

    /// Every coupling that tied two bodies at any time during frame `t`'s step: those active before it, those that
    /// began in it (even if they ended in it too), and its one-frame reads.
    pub fn during(&self, t: Frame) -> BTreeSet<Pair<K>> {
        let mut out = self.active_before(t);
        if let Some(c) = self.events.get(&t) {
            out.extend(c.began.iter().copied());
        }
        if let Some(r) = self.reads.get(&t) {
            out.extend(r.iter().copied());
        }
        out
    }

    /// Drops the record of frames from `f` on: a rollback to `f` re-steps them, and the re-step records them again.
    pub fn truncate_from(&mut self, f: Frame) {
        let _ = self.events.split_off(&f);
        let _ = self.reads.split_off(&f);
        let start = self.start();
        let _ = self.before.split_off(&Frame(f.0.max(start.0) + 1));
    }

    /// A restore at frame `k`: the record from `k` on goes, and `active` is the state before `k`.
    pub fn reset_before(&mut self, k: Frame, active: impl IntoIterator<Item = Pair<K>>) {
        self.truncate_from(k);
        let set: BTreeSet<_> = active.into_iter().map(|(a, b)| ordered(a, b)).collect();
        if k <= self.start() {
            self.before.clear();
        }
        self.before.insert(k, set);
    }

    /// Moves the base up to `to`, folding the events up to it into the start's active set (a finalize or a trim of the
    /// window). A `to` at or below the base changes nothing.
    pub fn trim_to(&mut self, to: Frame) {
        if to <= self.base() {
            return;
        }
        let k = Frame(to.0 + 1);
        let set = self.active_before(k);
        let mut later = self.before.split_off(&k);
        later.entry(k).or_insert(set);
        self.before = later;
        self.events = self.events.split_off(&k);
        self.reads = self.reads.split_off(&k);
    }

    /// The number of pairs held, in its sets and events, for the memory the slider accounts (section 4).
    pub fn len(&self) -> usize {
        self.before.values().map(BTreeSet::len).sum::<usize>()
            + self.events.values().map(|c| c.began.len() + c.ended.len()).sum::<usize>()
            + self.reads.values().map(BTreeSet::len).sum::<usize>()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The couplings that began, and the reads made, in frames `from..=to`.
    fn began_or_read(&self, from: Frame, to: Frame) -> impl Iterator<Item = &Pair<K>> {
        let began = self.events.range(from..=to).flat_map(|(_, c)| c.began.iter());
        began.chain(self.reads.range(from..=to).flat_map(|(_, r)| r.iter()))
    }
}

/// One applied entry in a history: what it was, how it came out, and the bodies its effects touched.
///
/// `outcome` must capture everything the entry did to the bodies it touched, not only whether it applied: a push or a
/// grab whose values changed (a hand pose the push was taken from) with the same touched set is a changed entry. The
/// replica uses its effects' hash for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied<E, O, K: Ord> {
    pub entry: E,
    pub outcome: O,
    /// Sorted, without repeats (a sorted list: the live entry log keeps one per applied entry, @engine-architect's
    /// lever on L4's live cost).
    pub touched: Vec<K>,
}

/// The live history's applied entries across the replay window, per frame, for seeding the reach from **both versions**
/// of every changed input (@design-reviewer's H1) and for comparing entry outcomes (H2).
///
/// Every entry in the window is re-applied in the re-step. An entry whose record (outcome and touched bodies) is the
/// same in both histories, and touches nothing reached, needs nothing: its effects on unreached bodies are the live
/// history's. Any other entry seeds the reach at its frame with the bodies it touched in **either** history: one new
/// in the re-step, one gone from it (voided, moved or reordered away), or one whose outcome or touches changed.
#[derive(Clone, Debug)]
pub struct EntryLog<E, O, K: Ord> {
    frames: BTreeMap<Frame, Vec<Applied<E, O, K>>>,
}

impl<E, O, K: Ord> Default for EntryLog<E, O, K> {
    fn default() -> Self {
        EntryLog { frames: BTreeMap::new() }
    }
}

impl<E: Eq + Clone, O: Eq + Clone, K: Ord + Copy> EntryLog<E, O, K> {
    /// The live history applied these entries at `frame`, in its order. A later record of the same frame replaces it.
    pub fn record(&mut self, frame: Frame, applied: Vec<Applied<E, O, K>>) {
        if applied.is_empty() {
            self.frames.remove(&frame);
        } else {
            self.frames.insert(frame, applied);
        }
    }

    /// What the live history applied at `frame`.
    pub fn at(&self, frame: Frame) -> &[Applied<E, O, K>] {
        self.frames.get(&frame).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Drops frames from `f` on: the re-step records them again.
    pub fn truncate_from(&mut self, f: Frame) {
        let _ = self.frames.split_off(&f);
    }

    /// Drops frames below `to` (a finalize or a trim of the window).
    pub fn trim_below(&mut self, to: Frame) {
        self.frames = self.frames.split_off(&to);
    }

    /// The oldest frame with a record.
    pub fn first_frame(&self) -> Option<Frame> {
        self.frames.keys().next().copied()
    }

    /// The records and their touched bodies, in all (for a byte charge).
    pub fn sizes(&self) -> (usize, usize) {
        let entries = self.frames.values().map(Vec::len).sum();
        let touched = self.frames.values().flatten().map(|a| a.touched.len()).sum();
        (entries, touched)
    }

    /// The frames in `[from, to)` become `other`'s there (a swapped-in copy's re-step replaced that history).
    pub fn splice(&mut self, from: Frame, to: Frame, other: &Self)
    where
        K: Clone,
    {
        let mut above = self.frames.split_off(&from);
        let rest = above.split_off(&to);
        self.frames.extend(other.frames.range(from..to).map(|(f, a)| (*f, a.clone())));
        self.frames.extend(rest);
    }

    /// A copy of the frames in `[from, to)`: what a re-run job is handed (L4, it reads no live state).
    pub fn slice(&self, from: Frame, to: Frame) -> Self
    where
        K: Clone,
    {
        EntryLog { frames: self.frames.range(from..to).map(|(f, a)| (*f, a.clone())).collect() }
    }

    /// The bodies the reach must take at `frame`, comparing the live history's record there with the re-step's
    /// `restep`. The result is every body touched, in either history, by an entry that is new, gone, or changed in
    /// outcome or touches. Entries are matched by identity, not position, so an entry reordered within the frame
    /// matches itself; its touches may still differ, which seeds them.
    pub fn changed_touches(&self, frame: Frame, restep: &[Applied<E, O, K>]) -> BTreeSet<K> {
        let live = self.at(frame);
        let mut seeds = BTreeSet::new();
        for a in live {
            if !restep.iter().any(|b| b == a) {
                seeds.extend(a.touched.iter().copied());
            }
        }
        for b in restep {
            if !live.iter().any(|a| a == b) {
                seeds.extend(b.touched.iter().copied());
            }
        }
        seeds
    }

    /// [`Self::changed_touches`] without H2's comparison of outcomes and touches: only an entry that is new or gone
    /// by identity seeds. The observer's red control for H2 (an entry that applies in both histories with a different
    /// outcome then seeds nothing).
    pub fn new_or_gone_touches(&self, frame: Frame, restep: &[Applied<E, O, K>]) -> BTreeSet<K> {
        let live = self.at(frame);
        let mut seeds = BTreeSet::new();
        for a in live {
            if !restep.iter().any(|b| b.entry == a.entry) {
                seeds.extend(a.touched.iter().copied());
            }
        }
        for b in restep {
            if !live.iter().any(|a| a.entry == b.entry) {
                seeds.extend(b.touched.iter().copied());
            }
        }
        seeds
    }
}

/// Why a replay went whole rather than per group: each full replay counts its reason (L2's fallback).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FullBecause {
    /// The reach passed the fallback fraction of the world's awake bodies.
    TooLarge,
    /// A script commit or a schema change: it reaches the whole world.
    ScriptCommit,
    /// A script that reads beyond its bound set (`reads_other`) has a bound object (M2's rule; H2).
    ReadsOther,
    /// A joining body's state just before it joined isn't held, and its closure couldn't be bounded.
    StateNotHeld,
    /// Growth by boxes found no box record of the replaced history for a re-stepped frame (stepped before the record
    /// began), so a group replay couldn't run its box test there.
    NoBoxRecord,
    /// A re-stepped frame lies below what the observer kept of the replaced history (its record was trimmed), so
    /// neither seeds nor growth could be taken there. Never expected: the record is kept from `Cv` on.
    NoRecord,
}

/// The bodies a replay re-steps, each with the frame it joined at. A body seeded at the change's frame joined there; a
/// body that grew in joined at the first frame it was coupled with a reached one, and is re-stepped from its state
/// just before that frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reach<K: Ord + Copy> {
    joined: BTreeMap<K, Frame>,
}

impl<K: Ord + Copy> Default for Reach<K> {
    fn default() -> Self {
        Reach { joined: BTreeMap::new() }
    }
}

impl<K: Ord + Copy> Reach<K> {
    /// Seeds the bodies a changed input touches at `frame`, in either of its versions. A body already in the reach
    /// keeps its earlier frame.
    pub fn seed(&mut self, frame: Frame, bodies: impl IntoIterator<Item = K>) {
        for b in bodies {
            self.joined.entry(b).or_insert(frame);
        }
    }

    pub fn contains(&self, b: &K) -> bool {
        self.joined.contains_key(b)
    }

    /// The frame `b` joined at, if it is in the reach.
    pub fn joined_at(&self, b: &K) -> Option<Frame> {
        self.joined.get(b).copied()
    }

    pub fn len(&self) -> usize {
        self.joined.len()
    }

    pub fn is_empty(&self) -> bool {
        self.joined.is_empty()
    }

    /// The bodies in key order, with their frames.
    pub fn bodies(&self) -> impl Iterator<Item = (K, Frame)> + '_ {
        self.joined.iter().map(|(&k, &f)| (k, f))
    }

    /// Grows the reach at frame `t` from the couplings active there **in either history**: `live`, the live history's
    /// (from [`CouplingLog::active_at`]), and `restep`, the re-step's at `t`. Any body coupled, directly or through a
    /// chain of couplings active at `t`, with a body already reached at or before `t`, joins at `t`. Returns the bodies
    /// that joined, in key order.
    ///
    /// The closure is taken within the frame: a chain A–B–C with A reached brings in B and C at `t`, since one frame's
    /// step couples a whole island.
    pub fn grow<'a>(
        &mut self,
        t: Frame,
        live: impl IntoIterator<Item = &'a Pair<K>>,
        restep: impl IntoIterator<Item = &'a Pair<K>>,
    ) -> Vec<K>
    where
        K: 'a,
    {
        let pairs: Vec<Pair<K>> = live.into_iter().chain(restep).map(|&(a, b)| ordered(a, b)).collect();
        let mut adjacent: BTreeMap<K, Vec<K>> = BTreeMap::new();
        for &(a, b) in &pairs {
            if a != b {
                adjacent.entry(a).or_default().push(b);
                adjacent.entry(b).or_default().push(a);
            }
        }
        // Breadth-first from every body already reached at or before t, over the couplings active at t.
        let mut frontier: Vec<K> = self
            .joined
            .iter()
            .filter(|&(_, &f)| f <= t)
            .map(|(&k, _)| k)
            .filter(|k| adjacent.contains_key(k))
            .collect();
        let mut joined = Vec::new();
        while let Some(k) = frontier.pop() {
            for &n in adjacent.get(&k).map(Vec::as_slice).unwrap_or(&[]) {
                if let std::collections::btree_map::Entry::Vacant(e) = self.joined.entry(n) {
                    e.insert(t);
                    joined.push(n);
                    frontier.push(n);
                }
            }
        }
        joined.sort();
        joined
    }

    /// The joiner's closure (L2): a body that joins at `g` but whose state at `g - 1` isn't held is re-stepped from an
    /// older keyframe `k`. Then every body it was coupled with in the live history over `k..=g`, recursively, is
    /// re-stepped from `k` too, or their influence on it is lost. Moves each such body's frame back to `k` (bringing in
    /// the ones not yet reached), and returns the bodies whose frame moved, in key order.
    pub fn close_from(&mut self, joiner: K, k: Frame, g: Frame, live: &CouplingLog<K>) -> Vec<K> {
        let mut moved = Vec::new();
        let mut frontier = vec![joiner];
        let mut seen = BTreeSet::new();
        // The couplings active at any frame of k..=g. The restore re-runs frame k's own step, so its first frame takes
        // every coupling of k's step (`during`: one that ended or began and ended in it too), then every one that
        // began or was read in the rest of the span (@design-reviewer's L1).
        let mut span: BTreeSet<Pair<K>> = live.during(k.max(live.base()));
        if g > k {
            span.extend(live.began_or_read(Frame(k.0 + 1), g).copied());
        }
        while let Some(b) = frontier.pop() {
            if !seen.insert(b) {
                continue;
            }
            if self.joined.get(&b).is_none_or(|&f| f > k) {
                self.joined.insert(b, k);
                moved.push(b);
            }
            for &(x, y) in &span {
                if x == b && !seen.contains(&y) {
                    frontier.push(y);
                } else if y == b && !seen.contains(&x) {
                    frontier.push(x);
                }
            }
        }
        moved.sort();
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(n: u64) -> Frame {
        Frame(n)
    }

    #[test]
    fn the_log_gives_the_couplings_active_at_each_frame() {
        let mut log = CouplingLog::new(f(10), [(2u32, 1u32)]);
        assert!(log.record(f(11), &[(3, 4)], &[]));
        assert!(log.record(f(13), &[], &[(1, 2)]));
        assert!(log.record(f(14), &[(1, 2)], &[(4, 3)]));
        assert_eq!(log.active_at(f(10)), [(1, 2)].into());
        assert_eq!(log.active_at(f(12)), [(1, 2), (3, 4)].into());
        assert_eq!(log.active_at(f(13)), [(3, 4)].into());
        assert_eq!(log.active_at(f(14)), [(1, 2)].into());
        // Out of order, or at the base, is refused.
        assert!(!log.record(f(14), &[], &[]));
        assert!(!log.record(f(10), &[], &[]));
    }

    #[test]
    fn a_pair_that_ends_and_begins_in_one_step_is_active_after_it() {
        let mut log = CouplingLog::new(f(0), [(1u32, 2u32)]);
        assert!(log.record(f(1), &[(1, 2)], &[(1, 2)]));
        assert_eq!(log.active_at(f(1)), [(1, 2)].into());
    }

    #[test]
    fn a_rollback_drops_the_replaced_frames_and_a_trim_folds_the_base() {
        let mut log = CouplingLog::new(f(0), []);
        log.record(f(1), &[(1u32, 2u32)], &[]);
        log.record(f(3), &[(2, 3)], &[]);
        log.record(f(5), &[], &[(1, 2)]);
        log.truncate_from(f(3));
        assert_eq!(log.active_at(f(9)), [(1, 2)].into(), "frames 3 and 5 were replaced");
        assert!(log.record(f(3), &[(3, 4)], &[]), "the re-step records them again");
        log.trim_to(f(2));
        assert_eq!(log.base(), f(2));
        assert_eq!(log.active_at(f(2)), [(1, 2)].into());
        assert_eq!(log.active_at(f(3)), [(1, 2), (3, 4)].into());
        assert_eq!(log.len(), 2, "one at the base, one event");
    }

    #[test]
    fn growth_takes_the_whole_chain_at_its_frame_from_either_history() {
        let mut reach = Reach::default();
        reach.seed(f(5), [1u32]);
        // At frame 6 the live history coupled 1-2 and the re-step coupled 2-3: both join at 6, through the chain.
        let live = [(1u32, 2u32)];
        let restep = [(3u32, 2u32)];
        assert_eq!(reach.grow(f(6), &live, &restep), vec![2, 3]);
        assert_eq!(reach.joined_at(&3), Some(f(6)));
        // A coupling between two unreached bodies brings in neither.
        assert!(reach.grow(f(7), &[(8, 9)], &[]).is_empty());
        assert!(!reach.contains(&8));
    }

    #[test]
    fn a_body_coupled_only_in_the_replaced_history_still_joins() {
        // @design-reviewer's H1: the old trajectory touched 7 at frame 4, the new one doesn't. 7 must join, or its
        // live state from 4 on keeps the old touch.
        let mut reach = Reach::default();
        reach.seed(f(2), [1u32]);
        assert_eq!(reach.grow(f(4), &[(1, 7)], &[]), vec![7]);
    }

    #[test]
    fn a_body_reached_later_doesnt_pull_in_earlier_couplings() {
        let mut reach = Reach::default();
        reach.seed(f(8), [1u32]);
        // At frame 5, 1 isn't reached yet (it is seeded at 8): its coupling there brings in nothing.
        assert!(reach.grow(f(5), &[(1, 2)], &[]).is_empty());
    }

    fn ap(entry: u8, outcome: u8, touched: &[u32]) -> Applied<u8, u8, u32> {
        let mut touched = touched.to_vec();
        touched.sort_unstable();
        touched.dedup();
        Applied { entry, outcome, touched }
    }

    #[test]
    fn an_unchanged_entry_seeds_nothing_and_a_changed_one_seeds_both_histories_touches() {
        let mut log = EntryLog::default();
        log.record(f(4), vec![ap(1, 0, &[10]), ap(2, 0, &[20, 21]), ap(3, 0, &[30])]);
        // The re-step at 4: entry 1 as before; entry 2 now refused, touching only 20; entry 3 gone; entry 4 new.
        let restep = [ap(1, 0, &[10]), ap(2, 1, &[20]), ap(4, 0, &[40])];
        assert_eq!(log.changed_touches(f(4), &restep), [20, 21, 30, 40].into());
        // Reordered within the frame, unchanged: nothing.
        let reordered = [ap(3, 0, &[30]), ap(2, 0, &[20, 21]), ap(1, 0, &[10])];
        assert!(log.changed_touches(f(4), &reordered).is_empty());
        // A frame the live history applied nothing at: every re-step entry seeds.
        assert_eq!(log.changed_touches(f(5), &[ap(9, 0, &[90])]), [90].into());
    }

    #[test]
    fn the_entry_log_drops_replaced_and_trimmed_frames() {
        let mut log = EntryLog::default();
        log.record(f(1), vec![ap(1, 0, &[1])]);
        log.record(f(3), vec![ap(3, 0, &[3])]);
        log.truncate_from(f(3));
        assert!(log.at(f(3)).is_empty());
        log.trim_below(f(2));
        assert!(log.at(f(1)).is_empty());
    }

    #[test]
    fn the_joiners_closure_takes_what_it_touched_since_the_keyframe() {
        // 5 joins at 9, but only the keyframe at 4 is held. In the live history, 5 touched 6 from 5 to 7, and 6 touched
        // 7 at 6: all three are re-stepped from 4.
        let mut log = CouplingLog::new(f(4), []);
        log.record(f(5), &[(5u32, 6u32)], &[]);
        log.record(f(6), &[(6, 7)], &[]);
        log.record(f(7), &[], &[(5, 6), (6, 7)]);
        let mut reach = Reach::default();
        reach.seed(f(9), [5u32]);
        assert_eq!(reach.close_from(5, f(4), f(9), &log), vec![5, 6, 7]);
        assert_eq!(reach.joined_at(&7), Some(f(4)));
        // Untouched bodies stay out.
        assert!(!reach.contains(&8));
    }

    #[test]
    fn the_joiners_closure_takes_a_coupling_that_ended_during_the_keyframe_s_own_step() {
        // 5 and 8 are coupled before frame 4, and the pair ends in frame 4's step. A restore at the keyframe 4 re-runs
        // that step, so 5 still meets 8 there: 8 is re-stepped from 4 with it (`during`, not the state at 4's end).
        let mut log = CouplingLog::new(f(4), [(5u32, 8u32)]);
        log.record(f(4), &[], &[(5, 8)]);
        let mut reach = Reach::default();
        reach.seed(f(9), [5u32]);
        assert_eq!(reach.close_from(5, f(4), f(9), &log), vec![5, 8]);
    }
}
