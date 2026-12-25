//! Keyframes (replica.md 4.1): saved states at the start of frames, for rollback, rung 1 and the held roots.
//!
//! The ring's policy is local: it decides only how far back a re-simulation starts, never a result. It is the old
//! loop's `Log(k)`, with its spacing set in time: a keyframe every `rate / 15` frames (4 at 60 Hz, about 67 ms) for
//! the newest `k` spacings, then about two per doubling of age, so memory grows with the logarithm of the unconfirmed
//! span. The floor's and `Cv`'s keyframes are pinned and never trimmed.
//!
//! Below the floor (v0.1.3 part (1), P2): while the source gives a history horizon, the same age-based policy keeps a
//! tail of keyframes from `tail` (the newest kept state at or below the horizon) up to the floor, for the background
//! re-run of a late entry. Nothing on the loop rolls back to them: the live rollback stays clamped at the floor.
//!
//! Held roots are not keyframes. A held root is the state with exactly its set's entries (`root_of_set`'s re-step),
//! which the history's keyframe at that frame need not share, and a rollback below it must not take it away. The
//! replica keeps each as its own snapshot, by root (replica.md 8: `save() -> Saved`).

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::Frame;

/// The ring's policy, in frames at the world's rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    /// Frames between keyframes while they are young.
    pub spacing: u64,
    /// How many spacings count as young.
    pub dense: u64,
}

impl Policy {
    /// `Log(4)` at `rate_hz`: every `rate / 15` frames (at least 1) for the newest 4 spacings.
    pub fn log4(rate_hz: u32) -> Policy {
        Policy { spacing: u64::from(rate_hz / 15).max(1), dense: 4 }
    }

    /// Whether a keyframe should be taken at the start of `frame`.
    pub fn takes(&self, frame: Frame) -> bool {
        frame.0.is_multiple_of(self.spacing)
    }

    /// Whether a saved state at `frame` stays at `present`: every one while young (the newest `dense` spacings);
    /// past that, one in band `b` (age in `[young * 2^b, young * 2^(b+1))`) stays only if its frame is a multiple of
    /// `spacing * 2^(b+1)`: two per band when `dense` is 4. That alignment only tightens as a frame ages, so applying
    /// it at every frame keeps exactly what applying it once would (counting the newest of each band instead thinned
    /// the old ones far below two per band when applied at every frame).
    pub fn keeps(&self, frame: Frame, present: Frame) -> bool {
        let young = self.spacing.saturating_mul(self.dense).max(1);
        let age = present.0.saturating_sub(frame.0);
        if age <= young {
            return true;
        }
        let band = (age / young).ilog2();
        let step = 1u64.checked_shl(band + 1).and_then(|p| self.spacing.checked_mul(p)).unwrap_or(u64::MAX);
        frame.0.is_multiple_of(step)
    }
}

/// Saved states by frame.
#[derive(Clone, Debug)]
pub struct Ring<K> {
    keys: BTreeMap<Frame, K>,
    pinned: BTreeSet<Frame>,
    /// Frames somebody asked for ([`Ring::ask`]): their keyframes stay down to the tail, whatever the policy says.
    asked: BTreeSet<Frame>,
    /// The same of the newest few that are stated ([`Ring::ask_newest`]).
    stated: BTreeSet<Frame>,
    /// Cut frames whose root a re-step left for a vote to take from the keyframe there ([`Ring::owe`]), with that
    /// keyframe's bytes.
    owed: BTreeMap<Frame, usize>,
    /// For a keyframe whose world model lacks a grid frame's rows (E3), that grid frame: its keyframe stays while this
    /// one does ([`Ring::depend`]).
    deps: BTreeMap<Frame, Frame>,
}

impl<K> Default for Ring<K> {
    fn default() -> Self {
        Ring {
            keys: BTreeMap::new(),
            pinned: BTreeSet::new(),
            asked: BTreeSet::new(),
            stated: BTreeSet::new(),
            owed: BTreeMap::new(),
            deps: BTreeMap::new(),
        }
    }
}

impl<K> Ring<K> {
    pub fn new() -> Ring<K> {
        Ring::default()
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn frames(&self) -> impl Iterator<Item = Frame> + '_ {
        self.keys.keys().copied()
    }

    /// The keyframes kept, oldest first.
    pub fn keys(&self) -> impl Iterator<Item = &K> + '_ {
        self.keys.values()
    }

    /// Keep `key` as the state at the start of `frame`, replacing any older one there.
    pub fn insert(&mut self, frame: Frame, key: K) {
        self.keys.insert(frame, key);
        self.deps.remove(&frame);
    }

    /// The keyframe at `frame` needs the one at `on` (`on <= frame`) while it is kept: a re-step left `on`'s rows
    /// unwritten, and a step from `frame` writes them from `on`'s keyframe before a script reads them (E3).
    pub fn depend(&mut self, frame: Frame, on: Frame) {
        if on < frame {
            self.deps.insert(frame, on);
        }
    }

    pub fn get(&self, frame: Frame) -> Option<&K> {
        self.keys.get(&frame)
    }

    /// A test's write access to the keyframe at `frame` (replica.rs `f6e_tests`).
    #[cfg(test)]
    pub fn get_mut(&mut self, frame: Frame) -> Option<&mut K> {
        self.keys.get_mut(&frame)
    }

    /// The keyframes before `frame`.
    pub fn before_mut(&mut self, frame: Frame) -> impl Iterator<Item = &mut K> + '_ {
        self.keys.range_mut(..frame).map(|(_, k)| k)
    }

    /// The keyframes from `frame` on.
    pub fn from_mut(&mut self, frame: Frame) -> impl Iterator<Item = &mut K> + '_ {
        self.keys.range_mut(frame..).map(|(_, k)| k)
    }

    /// The newest keyframe at or before `frame`: where a re-simulation of `frame` starts.
    pub fn at_or_before(&self, frame: Frame) -> Option<(Frame, &K)> {
        self.keys.range(..=frame).next_back().map(|(f, k)| (*f, k))
    }

    /// The keyframes at or before `frame`, newest first.
    pub fn newest_at_or_before(&self, frame: Frame) -> impl Iterator<Item = (Frame, &K)> + '_ {
        self.keys.range(..=frame).rev().map(|(f, k)| (*f, k))
    }

    /// Drop every keyframe after `frame`: they belong to a history a re-simulation is replacing. Pinned frames stay,
    /// as everywhere. They are the floor and `Cv`, both at or below the floor, and a re-simulation never starts below
    /// the floor (4.2), so in use no pinned frame is ever after `frame`.
    pub fn truncate_after(&mut self, frame: Frame) {
        debug_assert!(
            self.pinned.iter().all(|&p| p <= frame),
            "a rollback to {frame:?} below a pinned frame: rung 1 uses rewind_to"
        );
        let pinned = &self.pinned;
        self.keys.retain(|f, _| *f <= frame || pinned.contains(f));
        self.owed.retain(|f, _| *f <= frame);
        self.deps.retain(|f, _| *f <= frame);
    }

    /// Rung 1 (replica.md 6.1): the history after `frame` is rebuilt from `Cv`, which can be below the floor, so every
    /// keyframe after it goes, pinned ones included, and those frames are no longer pinned. The next `finalize` pins
    /// the floor again, in the rebuilt history.
    pub fn rewind_to(&mut self, frame: Frame) {
        self.keys.retain(|f, _| *f <= frame);
        self.pinned.retain(|f| *f <= frame);
        self.owed.retain(|f, _| *f <= frame);
        self.deps.retain(|f, _| *f <= frame);
    }

    /// Keep the keyframe at cut frame `frame` (of `bytes`) past the policy until [`Ring::settle`], the floor passes
    /// it, or newer owed frames push it out past `max` frames or `max_bytes` in all: a re-step took no root there, and
    /// a vote or finalize roots the cut from this keyframe without re-stepping (E3, re-solve step 2). Past either bound
    /// a vote re-steps from an older keyframe: the same root, at more cost.
    ///
    /// `last` names the frames let go last, whatever their age: a signature frame, whose root nothing re-steps for once
    /// the floor passes it, so that it would go unsigned (@engine-architect).
    pub fn owe(&mut self, frame: Frame, bytes: usize, max: usize, max_bytes: usize, last: impl Fn(Frame) -> bool) {
        self.owed.insert(frame, bytes);
        while self.owed.len() > max || (self.owed.len() > 1 && self.owed.values().sum::<usize>() > max_bytes) {
            let first = self.owed.keys().copied().find(|f| !last(*f)).or(self.owed.keys().next().copied());
            first.map(|f| self.owed.remove(&f));
        }
    }

    /// The cut at `frame` has its root: its keyframe goes back to the policy.
    pub fn settle(&mut self, frame: Frame) {
        self.owed.remove(&frame);
    }

    /// Every owed keyframe at or below `frame` goes back to the policy (the floor passed them).
    pub fn settle_through(&mut self, frame: Frame) {
        self.owed.retain(|f, _| *f > frame);
    }

    /// Whether a re-step left the root at `frame` to the keyframe there ([`Ring::owe`]).
    pub fn is_owed(&self, frame: Frame) -> bool {
        self.owed.contains_key(&frame)
    }

    /// The owed keyframes' bytes in all ([`Ring::owe`]).
    pub fn owed_bytes(&self) -> usize {
        self.owed.values().sum()
    }

    /// How many cut frames' keyframes are kept for a vote ([`Ring::owe`]).
    pub fn owed(&self) -> usize {
        self.owed.len()
    }

    /// The pinned frames, oldest first.
    pub fn pinned(&self) -> Vec<Frame> {
        self.pinned.iter().copied().collect()
    }

    /// Never trim these frames' keyframes (the floor and `Cv`, 4.1); the set replaces the previous one.
    pub fn pin(&mut self, frames: impl IntoIterator<Item = Frame>) {
        self.pinned = frames.into_iter().collect();
    }

    /// Keep a keyframe at `frame`, on whatever line, until the tail is past it. One that a re-step replaces goes with the
    /// others and is taken again.
    pub fn ask(&mut self, frame: Frame) {
        self.asked.insert(frame);
    }

    /// The same for a frame that is stated, but only for the newest `most` of these.
    pub fn ask_newest(&mut self, frame: Frame, most: usize) {
        self.stated.insert(frame);
        while self.stated.len() > most {
            self.stated.pop_first();
        }
    }

    pub fn is_asked(&self, frame: Frame) -> bool {
        self.asked.contains(&frame) || self.stated.contains(&frame)
    }

    /// Apply the policy at `present` ([`Policy::keeps`]) from `tail` up, and drop everything below `tail.min(floor)`
    /// that is not pinned. The newest keyframe at or below the floor is kept too, so a re-simulation can always start
    /// at or below any frame above it, and so is the one at `tail`. With `tail` at the floor this is the trim the
    /// replica had before P2. Returns the keyframes dropped, oldest first, for the replica's derived states.
    pub fn trim(&mut self, policy: Policy, present: Frame, floor: Frame, tail: Frame) -> Vec<(Frame, K)> {
        let base = self.at_or_before(floor).map(|(f, _)| f);
        let low = tail.min(floor);
        self.owed.retain(|f, _| *f >= floor);
        self.asked = self.asked.split_off(&low);
        self.stated = self.stated.split_off(&low);
        let (pinned, asked, stated, owed) = (&self.pinned, &self.asked, &self.stated, &self.owed);
        let keep = |f: Frame| {
            pinned.contains(&f)
                || owed.contains_key(&f)
                || Some(f) == base
                || f == tail
                || (f >= low && (asked.contains(&f) || stated.contains(&f) || policy.keeps(f, present)))
        };
        let mut kept: BTreeSet<Frame> = self.keys.keys().copied().filter(|&f| keep(f)).collect();
        // A kept keyframe keeps the one it depends on (`depend`): one level, since that one depends on none.
        let deps: Vec<Frame> = kept.iter().filter_map(|f| self.deps.get(f).copied()).collect();
        kept.extend(deps);
        let mut dropped = Vec::new();
        for (f, k) in std::mem::take(&mut self.keys) {
            if kept.contains(&f) {
                self.keys.insert(f, k);
            } else {
                dropped.push((f, k));
            }
        }
        let keys = &self.keys;
        self.deps.retain(|f, _| keys.contains_key(f));
        dropped
    }

    /// Drop the keyframes in `[from, to)` that are not pinned: the tail below the floor that a change at a lower frame,
    /// or the end of my own prediction, made stale (P2).
    pub fn drop_range(&mut self, from: Frame, to: Frame) {
        if from >= to {
            return;
        }
        let pinned = &self.pinned;
        self.keys.retain(|f, _| !(from..to).contains(f) || pinned.contains(f));
        self.owed.retain(|f, _| !(from..to).contains(f));
        let keys = &self.keys;
        self.deps.retain(|f, _| keys.contains_key(f));
    }

    /// Drop the keyframes in `[from, to)` that `drop` names and are not pinned: those a late pose's preview wrote,
    /// when a swap ends the preview below it.
    pub fn drop_if(&mut self, from: Frame, to: Frame, drop: impl Fn(&K) -> bool) {
        if from >= to {
            return;
        }
        let gone: Vec<Frame> =
            self.keys.range(from..to).filter(|(f, k)| !self.pinned.contains(f) && drop(k)).map(|(f, _)| *f).collect();
        for f in &gone {
            self.keys.remove(f);
            self.owed.remove(f);
        }
        let keys = &self.keys;
        self.deps.retain(|f, _| keys.contains_key(f));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(policy: Policy, to: u64) -> Ring<u64> {
        let mut r = Ring::new();
        for f in 0..to {
            if policy.takes(Frame(f)) {
                r.insert(Frame(f), f);
            }
        }
        r
    }

    #[test]
    fn spacing_follows_the_rate() {
        assert_eq!(Policy::log4(60).spacing, 4);
        assert_eq!(Policy::log4(30).spacing, 2);
        assert_eq!(Policy::log4(90).spacing, 6);
        assert_eq!(Policy::log4(120).spacing, 8);
        assert_eq!(Policy::log4(14).spacing, 1);
    }

    #[test]
    fn young_keyframes_stay_and_old_ones_thin_logarithmically() {
        let p = Policy::log4(60);
        let mut r = filled(p, 4000);
        r.trim(p, Frame(4000), Frame(0), Frame(0));
        let frames: Vec<u64> = r.frames().map(|f| f.0).collect();
        // Everything in the newest 16 frames is kept.
        for f in (4000 - 16..4000).filter(|f| f % 4 == 0) {
            assert!(frames.contains(&f), "young keyframe {f} kept");
        }
        // Past that, at most two per doubling of age: about 2 * log2(4000 / 16) + the young ones + the base.
        assert!(frames.len() <= 4 + 2 * 8 + 2, "{} keyframes: {frames:?}", frames.len());
        assert!(frames.len() >= 4 + 8, "{} keyframes: {frames:?}", frames.len());
        // Frame 0, the newest at or below the floor, is kept: a re-simulation can always start.
        assert_eq!(frames[0], 0);
    }

    /// Trimming at every frame keeps exactly what one trim at the end keeps, and old bands keep two each.
    #[test]
    fn trimming_every_frame_equals_trimming_once() {
        let p = Policy::log4(60);
        let (mut each, mut once) = (Ring::new(), filled(p, 1000));
        for f in 0..1000 {
            if p.takes(Frame(f)) {
                each.insert(Frame(f), f);
            }
            each.trim(p, Frame(f + 1), Frame(0), Frame(0));
        }
        once.trim(p, Frame(1000), Frame(0), Frame(0));
        let frames: Vec<u64> = each.frames().map(|f| f.0).collect();
        assert_eq!(frames, once.frames().map(|f| f.0).collect::<Vec<_>>());
        // Band 2 (ages 64 to 127, frames 873 to 936) keeps the multiples of 32 there: 896 and 928.
        let band2 = frames.iter().filter(|&&f| (1000 - f) >= 64 && (1000 - f) < 128).count();
        assert_eq!(band2, 2, "{frames:?}");
    }

    #[test]
    fn the_floor_and_pinned_frames_bound_what_goes() {
        let p = Policy::log4(60);
        let mut r = filled(p, 400);
        r.pin([Frame(100), Frame(7)]);
        r.insert(Frame(7), 7);
        r.trim(p, Frame(400), Frame(200), Frame(200));
        let frames: Vec<u64> = r.frames().map(|f| f.0).collect();
        assert!(frames.contains(&7) && frames.contains(&100), "pinned frames stay: {frames:?}");
        assert!(frames.contains(&200), "the floor's keyframe stays: {frames:?}");
        assert!(!frames.iter().any(|&f| f < 200 && f != 7 && f != 100), "below the floor only pinned: {frames:?}");
        assert_eq!(r.at_or_before(Frame(250)).map(|(f, _)| f.0), frames.iter().copied().filter(|&f| f <= 250).max());
    }

    #[test]
    fn a_resimulation_replaces_the_newer_keyframes() {
        let p = Policy::log4(60);
        let mut r = filled(p, 40);
        r.truncate_after(Frame(20));
        assert_eq!(r.frames().last(), Some(Frame(20)));
        assert_eq!(r.at_or_before(Frame(39)).map(|(f, _)| f), Some(Frame(20)));
    }

    /// A rollback never goes below a pinned frame (the floor and `Cv`), and keeps them.
    #[test]
    fn an_asked_frame_stays_until_the_tail_is_past_it() {
        let p = Policy::log4(60);
        let mut r = filled(p, 1000);
        r.ask(Frame(884));
        assert!(!p.keeps(Frame(884), Frame(1000)));
        r.trim(p, Frame(1000), Frame(900), Frame(800));
        assert!(r.get(Frame(884)).is_some() && r.get(Frame(888)).is_none());
        r.trim(p, Frame(1000), Frame(900), Frame(885));
        assert!(r.get(Frame(884)).is_none() && !r.is_asked(Frame(884)));
    }

    /// Of the frames that are stated the newest few stay as well, however old they are; not one that the tail is past.
    #[test]
    fn the_newest_stated_frames_stay_too() {
        let p = Policy::log4(60);
        let mut r = filled(p, 1000);
        [120, 360, 600, 840].into_iter().for_each(|f| r.ask_newest(Frame(f), 3));
        assert!([360, 600, 840].iter().all(|f| r.is_asked(Frame(*f)) && !p.keeps(Frame(*f), Frame(1000))));
        r.trim(p, Frame(1000), Frame(900), Frame(100));
        assert_eq!([120, 360, 600, 840].map(|f| r.get(Frame(f)).is_some()), [false, true, true, true]);
        r.trim(p, Frame(1000), Frame(900), Frame(500));
        assert_eq!([360, 600, 840].map(|f| r.get(Frame(f)).is_some()), [false, true, true]);
    }

    #[test]
    fn a_rollback_keeps_pinned_frames() {
        let p = Policy::log4(60);
        let mut r = filled(p, 40);
        r.pin([Frame(8), Frame(16)]);
        r.truncate_after(Frame(20));
        let frames: Vec<u64> = r.frames().map(|f| f.0).collect();
        assert_eq!(&frames[frames.len() - 3..], [12, 16, 20]);
    }

    /// Past either cap the oldest owed frame goes, and a signature frame's only when nothing else is left.
    #[test]
    fn a_signature_frame_s_owed_state_is_let_go_last() {
        let sig = |f: Frame| f.0.is_multiple_of(120);
        let mut r: Ring<u64> = Ring::new();
        for f in [120, 126, 132, 138, 144] {
            r.insert(Frame(f), f);
            r.owe(Frame(f), 10, 3, 1 << 20, sig);
        }
        assert!(r.is_owed(Frame(120)), "the signature frame, the oldest, stays");
        assert_eq!((r.owed(), r.is_owed(Frame(138)), r.is_owed(Frame(144))), (3, true, true), "with the newest two");
        r.owe(Frame(150), 100, 8, 105, sig);
        assert_eq!((r.owed(), r.is_owed(Frame(120))), (1, true), "past the bytes too, even for a newer cut's state");
        r.owe(Frame(240), 100, 8, 105, sig);
        assert_eq!((r.owed(), r.is_owed(Frame(240))), (1, true), "of two signature frames the newest stays");
    }

    /// A swap's drop of a preview's keys (`drop_if`): only the named, unpinned keys in the range go, with their owed
    /// entries; a pinned one and one outside the range stay (@fable-reviewer).
    #[test]
    fn drop_if_takes_only_the_named_unpinned_keys_in_range() {
        let mut r: Ring<(u64, bool)> = Ring::new();
        for (f, set) in [(4, false), (8, true), (12, true), (16, true)] {
            r.insert(Frame(f), (f, set));
        }
        r.owe(Frame(8), 10, 8, 1 << 20, |_| false);
        r.owe(Frame(4), 10, 8, 1 << 20, |_| false);
        r.pin([Frame(12)]);
        r.drop_if(Frame(4), Frame(16), |k| k.1);
        let frames: Vec<u64> = r.frames().map(|f| f.0).collect();
        assert_eq!(frames, [4, 12, 16], "8 goes; 4 isn't named, 12 is pinned, 16 is past the range");
        assert!(!r.is_owed(Frame(8)) && r.is_owed(Frame(4)), "8's owed entry went with it, 4's stayed");
    }

    /// Rung 1 rewinds below the floor: the pinned floor's keyframe belongs to the replaced history and goes too.
    #[test]
    fn a_rewind_drops_and_unpins_what_it_replaces() {
        let p = Policy::log4(60);
        let mut r = filled(p, 40);
        r.pin([Frame(8), Frame(32)]);
        r.rewind_to(Frame(8));
        assert_eq!(r.frames().last(), Some(Frame(8)));
        // Frame 32 is no longer pinned: a later rollback past it is not refused.
        r.insert(Frame(32), 32);
        r.truncate_after(Frame(12));
        assert_eq!(r.frames().last(), Some(Frame(8)));
    }
}
