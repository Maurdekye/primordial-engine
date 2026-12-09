//! Coalesced pose rollbacks (@item:primordial-engine/friend-test-re-simulation-load-under-constant-co; @coordinator-opus, with @astra-deliberator's and @fable-reviewer's conditions).
//!
//! In the friend test's 18:01Z VR-to-VR run, the other player's hand poses reached each machine about a frame behind
//! its present. Under B (app.md 3, [`crate::shown`]), each replica had already stepped four frames past the present,
//! so almost every tick rolled back 5-9 frames: 56 rollbacks a second, and re-simulation at 5.6 times real time.
//!
//! A change agreement reports ([`EntrySource::take_changed_from`]) is held when every entry in the re-stepped span is
//! a pose that changes no grip, no jump and no walk's start or stop. A change at or past the replica's frame is no rollback and is dropped.
//! This member's own entries count like anyone's, so its own edits (a spawn) still roll back at once. Held changes are let go together, from the earliest
//! frame any of them changed, at the last tick within [`WINDOW`] of host time from the FIRST held one
//! (@ticket:primordial-engine/v0-1-1-batch-the-other-player-s-late-hand-poses-o: three ticks, ~22 ms, still left the
//! host of the 11-28 live test re-simulating 82 % of its stepping, at ~36 rollbacks a second). So a steady stream of
//! poses can't put the correction off, and the other player's hand pushes land at most [`WINDOW`] later here. Anything
//! else rolls back at once, from the earliest of its frame and every held one, the held poses included:
//! - an entry of another class (an edit, governance, protocol);
//! - an `Input` that is no pose (grab, release, throw, push, hand mode);
//! - a hand pose whose engaged flag differs from that hand's pose before it, or one with no pose before it in reach;
//! - a `Move` whose jump count differs from the one before it, or that starts or stops a walk: its stick at rest where
//!   the one before it moved, or the other way round. A held `Move` is previewed (pe-replica's `preview_move`), which
//!   carries a steady walk, a turn or a stick ramp, but a stop previewed only brakes the body from its arrival on, so it
//!   walks on past the stop until the release and snaps back
//!   (@ticket:primordial-engine/coalescer-a-late-move-holds-the-other-player-s-b, option (c)). The mark is the stick's
//!   rest, not its size or direction, so no threshold decides it;
//! - this member's own grasp edge, a close or an open, in the tick ([`Coalesce::flush`]), so its grab, release or throw
//!   is stepped on the corrected world.
//!
//! Only re-simulation waits. Agreement keeps every entry, so frames the replica steps for the first time already
//! have them. Roots don't depend on it: a vote or finalize compares the live history's entries with the cut's frame by
//! frame and re-steps from a keyframe where they differ (pe-replica's `walk` and `first_difference`). So machines can
//! batch differently and still agree. A final cut that lands inside the window moves the replica's floor. Finalize
//! rebases the live history on it when that history was stepped without a held pose. The held frame is therefore
//! raised to the final cut's, never let below the floor, where the replica would count a protocol fault. Never while
//! the replica's re-run of a late entry is under way ([`Coalesce::set_rerun`]): a copy that already read the held
//! frame would hear only of the raised one and lack the pose for good, so the held frame goes as it is, and the
//! replica routes it (the raise check, 2026-12-03).

use pe_seams::{Class, Cut, EntryRef, EntrySource, FinalCut, Frame, HostTime, MemberKey, ObjectId, SignedEntry};
use pe_world::input::Input;
use std::time::Duration;

/// The longest a change is held, in host time from the first held one: at most one coalesced pose rollback in that
/// time, unless something urgent comes.
pub const WINDOW: Duration = Duration::from_millis(100);

/// How far before a changed span a pose's predecessor is looked for, in frames. Poses come every frame while a hand
/// is tracked; none in reach counts as a grip edge, and rolls back at once.
const LOOK_BACK: u64 = 8;

/// What the coalescer did, over a run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoalesceStats {
    /// Changes held for a later tick.
    pub held: u64,
    /// Coalesced rollbacks let go at their deadline.
    pub released: u64,
    /// Changes that rolled back at once, with whatever was held.
    pub urgent: u64,
    /// Held frames raised to the final cut's.
    pub clamped: u64,
    /// (S2 v1.15) Held frames below the final cut's let go where they are: an entry there that the final cut doesn't
    /// include (pending) would be lost to a raise, since the floor's state lacks it; and every one while a re-run is
    /// under way ([`Coalesce::set_rerun`]), whose copy the floor's state doesn't serve.
    pub unclamped: u64,
    /// Held changes let go early by this member's own grasp edge ([`Coalesce::flush`]).
    pub flushed: u64,
}

/// The coalescer's state across ticks.
#[derive(Clone, Debug)]
pub struct Coalesce {
    /// The window; zero turns coalescing off.
    window: Duration,
    /// This tick's host time ([`Coalesce::set_now`]) and the gap from the tick before it, the next tick's estimate.
    now: Option<HostTime>,
    gap: u64,
    /// The earliest held frame and the host time of the first held change.
    held: Option<(Frame, HostTime)>,
    /// Let the held go at the next filter ([`Coalesce::flush`]).
    flush: bool,
    /// The replica's re-run of a late entry is under way ([`Coalesce::set_rerun`]): no held frame is raised.
    rerun: bool,
    pub stats: CoalesceStats,
}

impl Default for Coalesce {
    fn default() -> Coalesce {
        Coalesce::new(WINDOW)
    }
}

impl Coalesce {
    /// A coalescer holding changes for at most `window`; zero passes every change through.
    pub fn new(window: Duration) -> Coalesce {
        Coalesce { window, now: None, gap: 0, held: None, flush: false, rerun: false, stats: CoalesceStats::default() }
    }

    /// The window (zero: off). The budget's keep-up floor covers the needs of this much time's calls
    /// ([`crate::sim::Budget::set_need_span`]).
    pub fn window(&self) -> Duration {
        self.window
    }

    /// Whether the replica's re-run of a late entry is under way (`RerunStatus::under_way`, S2 v1.21), set before each
    /// filter. While it is, a held frame below the final cut's is let go as it is, never raised: the job's copy may
    /// have read that frame already, and only a change at it reaches the copy.
    pub fn set_rerun(&mut self, under_way: bool) {
        self.rerun = under_way;
    }

    /// The host time of the tick whose advance comes next. A tick at the same time as the last, or before it, keeps
    /// the last as the reference.
    pub fn set_now(&mut self, now: HostTime) {
        if let Some(last) = self.now {
            if now.0 <= last.0 {
                return;
            }
            self.gap = u64::try_from(now.0 - last.0).unwrap_or(u64::MAX);
        }
        self.now = Some(now);
    }

    /// The frame held, if any.
    pub fn held(&self) -> Option<Frame> {
        self.held.map(|(f, _)| f)
    }

    /// Lets what is held go at the next [`Coalesce::filter`], as an urgent change would: this member's own grasp edge.
    pub fn flush(&mut self) {
        self.flush = true;
    }

    /// One advance's change: `changed`, what the source reported; `stepped`, the replica's frame before the advance
    /// (frames below it were stepped). Returns the change for the replica to act on now. Call [`Coalesce::set_now`]
    /// first, each tick: without a time a hold never comes due, and only an urgent change or a flush lets it go.
    pub fn filter(&mut self, changed: Option<Frame>, stepped: Frame, source: &dyn EntrySource) -> Option<Frame> {
        if self.window.is_zero() {
            return changed;
        }
        let now = self.now.unwrap_or(HostTime(0));
        // At or past the stepped frame, a change is no rollback: the replica will step those frames with it anyway.
        let mut urgent = None;
        if let Some(f) = changed.filter(|f| *f < stepped) {
            if poses_only(source, f, stepped) {
                self.held = Some(self.held.map_or((f, now), |(h, t)| (h.min(f), t)));
                self.stats.held += 1;
            } else {
                self.stats.urgent += 1;
                urgent = Some(f);
            }
        }
        let flush = std::mem::take(&mut self.flush);
        // Due at the last tick within the window: the next tick, a gap later, would hold past it.
        let window = u64::try_from(self.window.as_nanos()).unwrap_or(u64::MAX);
        let due = self.held.is_some_and(|(_, t)| {
            let held_for = u64::try_from(now.0.saturating_sub(t.0)).unwrap_or(0);
            held_for.saturating_add(self.gap) > window
        });
        let held = if urgent.is_some() || due || flush { self.held.take().map(|(f, _)| f) } else { None };
        if held.is_some() && urgent.is_none() {
            if due {
                self.stats.released += 1;
            } else {
                self.stats.flushed += 1;
            }
        }
        let held = held.map(|f| match source.final_cut() {
            // With a history below the floor (S2 v1.15, @diverge-eng's rule), raise only when the final cut includes
            // every entry from `f` up to its frame: then the floor's state holds them all. Otherwise let go at the
            // lowest frame with one it doesn't include, for the replica's re-run.
            Some(c) if f < c.cut.at.frame && self.rerun => {
                // No re-run runs without a horizon (@engine-architect): the replica routes `f` below its floor, never
                // below its tail, which a running re-run holds below the late entry.
                debug_assert!(source.horizon().is_some(), "a re-run under way with no history horizon");
                self.stats.unclamped += 1;
                f
            }
            Some(c) if f < c.cut.at.frame => match source.horizon().and_then(|_| not_included(source, &c.cut, f)) {
                Some(g) => {
                    self.stats.unclamped += 1;
                    g
                }
                None => {
                    self.stats.clamped += 1;
                    c.cut.at.frame
                }
            },
            _ => f,
        });
        match (urgent, held) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

/// The lowest frame in `from..cut`'s frame holding an entry `cut` doesn't include, or one no longer kept (nothing
/// proves it included). `None` when the cut includes everything there.
fn not_included(source: &dyn EntrySource, cut: &Cut, from: Frame) -> Option<Frame> {
    (from.0..cut.at.frame.0).map(Frame).find(|&f| match source.entries_at(f) {
        Some(v) => v.iter().any(|e| !cut.includes(&e.entry.chain, e.entry.seq)),
        None => true,
    })
}

/// Whether every entry stepped in `from..to` is a pose that changes no grip, no jump and no walk's start or stop.
fn poses_only(source: &dyn EntrySource, from: Frame, to: Frame) -> bool {
    // (author, hand or body) -> the engaged flag or jump count of its newest pose so far, in frame order.
    let mut last: Vec<((MemberKey, Key), u64)> = Vec::new();
    for f in (from.0..to.0).map(Frame) {
        let Some(entries) = source.entries_at(f) else { return false };
        for e in entries {
            let Some(marks) = marks_of(e) else { return false };
            for (key, mark) in marks {
                let k = (e.entry.author, key);
                let before = match last.iter().position(|(x, _)| *x == k) {
                    Some(i) => Some(last[i].1),
                    None => before_span(source, from, k),
                };
                if before != Some(mark) {
                    return false;
                }
                match last.iter_mut().find(|(x, _)| *x == k) {
                    Some(slot) => slot.1 = mark,
                    None => last.push((k, mark)),
                }
            }
        }
    }
    true
}

/// What a pose is keyed by: a hand, or a player body's moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Hand(ObjectId),
    Body(ObjectId),
}

/// A pose entry's marks in order, one per pose: the engaged flag (0 or 1) for a hand; for a move, the jump count and
/// whether the stick is off rest. `None` for anything that isn't a pose.
fn marks_of(e: &SignedEntry) -> Option<Vec<(Key, u64)>> {
    if e.entry.class != Class::Input {
        return None;
    }
    match Input::decode(&e.entry.payload)? {
        Input::Hand { hand, poses, .. } => {
            Some(poses.iter().map(|p| (Key::Hand(hand), u64::from(p.engaged))).collect())
        }
        Input::BodyHand { hand, poses, .. } => {
            Some(poses.iter().map(|p| (Key::Hand(hand), u64::from(p.engaged))).collect())
        }
        Input::Move { body, samples, .. } => Some(samples.iter().map(|s| (Key::Body(body), move_mark(s))).collect()),
        _ => None,
    }
}

/// A move sample's mark: its jump count, and whether its stick is off rest (after the dead zone, so exactly zero at
/// rest).
fn move_mark(s: &pe_world::player::MoveSample) -> u64 {
    (u64::from(s.jumps) << 1) | u64::from(s.stick != [0, 0])
}

/// The mark of `k`'s newest pose below `from`, within [`LOOK_BACK`] frames.
fn before_span(source: &dyn EntrySource, from: Frame, k: (MemberKey, Key)) -> Option<u64> {
    let low = from.0.saturating_sub(LOOK_BACK);
    for f in (low..from.0).rev().map(Frame) {
        let entries = source.entries_at(f)?;
        let found = entries
            .iter()
            .filter(|e| e.entry.author == k.0)
            .filter_map(marks_of)
            .filter_map(|m| m.into_iter().rev().find(|(key, _)| *key == k.1))
            .last();
        if let Some((_, mark)) = found {
            return Some(mark);
        }
    }
    None
}

/// The source the replica reads through while a [`Coalesce`] filters its changes.
pub struct Coalesced<'a> {
    pub inner: &'a mut dyn EntrySource,
    pub coalesce: &'a mut Coalesce,
    pub stepped: Frame,
}

impl EntrySource for Coalesced<'_> {
    fn final_cut(&self) -> Option<&FinalCut> {
        self.inner.final_cut()
    }
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        self.inner.entries_at(frame)
    }
    fn entries_for_cut(&self, cut: &Cut, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.inner.entries_for_cut(cut, frame)
    }
    fn kept_from(&self) -> Frame {
        self.inner.kept_from()
    }
    fn keep_final_from(&mut self, cv: Frame, floor: Frame) {
        self.inner.keep_final_from(cv, floor)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        let changed = self.inner.take_changed_from();
        self.coalesce.filter(changed, self.stepped, &*self.inner)
    }
    fn void_reason(&self, entry: &EntryRef) -> Option<pe_seams::VoidReason> {
        self.inner.void_reason(entry)
    }
    // The history below the floor (S2 v1.15): forwarded, or the replica would see the provided defaults. Never above
    // a change held back: the horizon says every entry below it is known, and the replica keeps history from its tail
    // only, so a horizon that passed a held change would let the tail pass it before the replica hears of it, and the
    // change would arrive below the tail, never re-run (P2-1's red, 2026-12-01).
    fn horizon(&self) -> Option<Frame> {
        let h = self.inner.horizon()?;
        Some(self.coalesce.held.map_or(h, |(f, _)| h.min(f)))
    }
    fn keep_from(&mut self, tail: Frame) {
        self.inner.keep_from(tail)
    }
    fn entries_spilled(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.inner.entries_spilled(frame)
    }
    fn entries_held(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.inner.entries_held(frame)
    }
    fn entries_past(
        &self,
        heads: &[pe_seams::ChainHead],
        below: Frame,
    ) -> Option<Vec<(pe_seams::ChainId, u64, Frame)>> {
        self.inner.entries_past(heads, below)
    }
    fn arrived_at(&self, entry: &EntryRef) -> Option<HostTime> {
        self.inner.arrived_at(entry)
    }
    fn held_from(&self) -> Option<Frame> {
        self.coalesce.held()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use pe_seams::agree::CutRef;
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{Hash, LineId, Pos};
    use pe_world::input::HandPose;
    use std::collections::BTreeMap;

    /// Entries by frame and a final cut, with no change of its own (the filter is handed one).
    #[derive(Default)]
    struct Src {
        frames: BTreeMap<u64, Vec<SignedEntry>>,
        fin: Option<FinalCut>,
        horizon: Option<Frame>,
    }

    impl EntrySource for Src {
        fn final_cut(&self) -> Option<&FinalCut> {
            self.fin.as_ref()
        }
        fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
            Some(self.frames.get(&frame.0).map_or(&[][..], |v| v.as_slice()))
        }
        fn kept_from(&self) -> Frame {
            Frame(0)
        }
        fn keep_final_from(&mut self, _: Frame, _: Frame) {}
        fn take_changed_from(&mut self) -> Option<Frame> {
            None
        }
        fn horizon(&self) -> Option<Frame> {
            self.horizon
        }
    }

    const HAND: u128 = 7;

    fn hand(engaged: bool) -> Bytes {
        hand_with(engaged, None)
    }

    fn hand_with(engaged: bool, fingers: Option<pe_world::fingers::FingerSet>) -> Bytes {
        let pose = HandPose { pos: Pos::ORIGIN, rot: [0.0, 0.0, 0.0, 1.0], grip: 0.0, engaged, fingers };
        Bytes::from(Input::Hand { hand: ObjectId::from_u128(HAND), poses: vec![pose], hold: 0 }.encode())
    }

    /// Member 1's hand at every frame of `frames`, engaged from `engaged_from` on.
    fn poses(keys: &TestKeys, frames: std::ops::Range<u64>, engaged_from: u64) -> Src {
        let mut b = EntryBuilder::new(keys, 1);
        let mut src = Src::default();
        for f in frames {
            src.frames.entry(f).or_default().push(b.next(Class::Input, Frame(f), hand(f >= engaged_from)));
        }
        src
    }

    fn final_at(frame: u64) -> FinalCut {
        let at = CutRef { line: LineId::origin(), height: 1, frame: Frame(frame) };
        FinalCut { cut: Cut { at, heads: Vec::new() }, root: Hash::of("pe-app.test", b"final"), voters: Vec::new() }
    }

    /// One tick at `ms` milliseconds of host time.
    fn at(c: &mut Coalesce, ms: i64, changed: Option<u64>, stepped: u64, src: &Src) -> Option<Frame> {
        c.set_now(HostTime::from_millis(ms));
        c.filter(changed.map(Frame), Frame(stepped), src)
    }

    #[test]
    fn poses_are_held_and_let_go_together_at_the_last_tick_inside_the_window() {
        let keys = TestKeys::new(5, 2);
        let src = poses(&keys, 0..200, u64::MAX);
        let mut c = Coalesce::default();
        // Ticks every 10 ms. 0 ms holds frame 50, 10 ms holds 48 (the earliest); nothing goes while the next tick still
        // falls within 100 ms of the first hold. At 100 ms the next tick (110 ms) would not: 48 goes, though nothing
        // changed in that tick.
        assert_eq!(at(&mut c, 0, Some(50), 55, &src), None);
        assert_eq!(at(&mut c, 10, Some(48), 56, &src), None);
        assert_eq!(c.held(), Some(Frame(48)));
        for ms in (20..100).step_by(10) {
            assert_eq!(at(&mut c, ms, None, 57, &src), None, "{ms} ms");
        }
        assert_eq!(at(&mut c, 100, None, 57, &src), Some(Frame(48)));
        assert_eq!(c.held(), None);
        // A steady stream can't put it off: held from 110 ms, let go at 210 ms whatever comes in between.
        for ms in (110..210).step_by(10) {
            assert_eq!(at(&mut c, ms, Some(53 + (ms as u64 - 110) / 10), 70, &src), None, "{ms} ms");
        }
        assert_eq!(at(&mut c, 210, Some(60), 70, &src), Some(Frame(53)));
        assert_eq!(c.stats, CoalesceStats { held: 13, released: 2, urgent: 0, clamped: 0, unclamped: 0, flushed: 0 });
        // A change at or past the stepped frame is no rollback: dropped, and it lets nothing held go.
        assert_eq!(at(&mut c, 220, Some(68), 71, &src), None);
        assert_eq!(at(&mut c, 230, Some(71), 71, &src), None);
        assert_eq!(c.held(), Some(Frame(68)));
    }

    /// Recorded fingers (tag 9) are hand poses to the coalescer (@fable-reviewer's F3): the same stream with a new
    /// finger set at every frame is held and let go tick for tick as the stream without, so fingers moving don't
    /// turn the held rollbacks back into one per frame.
    #[test]
    fn finger_entries_are_held_and_let_go_as_plain_hand_poses_are() {
        let keys = TestKeys::new(5, 2);
        let plain = poses(&keys, 0..200, u64::MAX);
        let mut fingered = Src::default();
        let mut b = EntryBuilder::new(&keys, 1);
        for f in 0..200u64 {
            let e = b.next(Class::Input, Frame(f), hand_with(false, Some([(f % 200) as u8; 15])));
            fingered.frames.entry(f).or_default().push(e);
        }
        let ticks = |src: &Src| {
            let mut c = Coalesce::default();
            let mut out = Vec::new();
            for k in 0..40i64 {
                let changed = (k % 3 == 0).then_some(50 + k as u64 / 2);
                out.push(at(&mut c, k * 10, changed, 60 + k as u64, src));
            }
            (out, c.stats)
        };
        let (a, b) = (ticks(&plain), ticks(&fingered));
        assert_eq!(a, b);
        assert!(a.1.held > 0 && a.1.urgent == 0, "the stream is held, not rolled back at once: {:?}", a.1);
    }

    #[test]
    fn the_window_follows_the_tick_gap_and_a_long_tick_lets_the_held_go_at_the_next() {
        let keys = TestKeys::new(5, 2);
        let src = poses(&keys, 0..200, u64::MAX);
        let mut c = Coalesce::default();
        // 60 Hz ticks (16.67 ms): held at the first, let go at the seventh (100 ms, the last one inside the window).
        let tick = |k: i64| HostTime(k * 1_000_000_000 / 60);
        let mut out = Vec::new();
        for k in 0..8 {
            c.set_now(tick(k));
            out.push(c.filter((k == 0).then_some(Frame(50)), Frame(60 + k as u64), &src));
        }
        assert_eq!(out, [None, None, None, None, None, None, Some(Frame(50)), None]);
        // A 150 ms tick: the next tick is expected as far away, past the window, so what is held now goes at once.
        c.set_now(HostTime(tick(7).0 + 150_000_000));
        assert_eq!(c.filter(Some(Frame(70)), Frame(80), &src), Some(Frame(70)));
        assert_eq!(c.stats.released, 2);
    }

    #[test]
    fn a_grip_edge_a_grab_or_a_pose_with_nothing_before_it_rolls_back_at_once_with_what_is_held() {
        let keys = TestKeys::new(5, 2);
        // The hand engages at frame 52: a change from 50 spans the edge.
        let src = poses(&keys, 0..100, 52);
        let mut c = Coalesce::default();
        assert_eq!(c.filter(Some(Frame(45)), Frame(50), &src), None, "45..50 is poses only");
        assert_eq!(c.filter(Some(Frame(50)), Frame(55), &src), Some(Frame(45)), "the edge, with the held 45");
        // A grab in the span.
        let mut src = poses(&keys, 0..100, u64::MAX);
        let grab = Input::Grab { object: ObjectId::from_u128(9), hand: Some(ObjectId::from_u128(HAND)) }.encode();
        let mut b = EntryBuilder::new(&keys, 1);
        src.frames.entry(70).or_default().push(b.next(Class::Input, Frame(70), Bytes::from(grab)));
        assert_eq!(c.filter(Some(Frame(70)), Frame(74), &src), Some(Frame(70)));
        // An edit.
        let mut src = poses(&keys, 0..100, u64::MAX);
        src.frames.entry(80).or_default().push(b.next(Class::Edit, Frame(80), Bytes::from_static(b"edit")));
        assert_eq!(c.filter(Some(Frame(80)), Frame(84), &src), Some(Frame(80)));
        // A hand whose first pose is in the span: no pose before it within reach, so it could be an edge.
        let src = poses(&keys, 60..100, u64::MAX);
        assert_eq!(c.filter(Some(Frame(60)), Frame(64), &src), Some(Frame(60)));
        assert_eq!(c.stats.urgent, 4);
        // This member's own edit counts too: a spawn behind the shown present rolls back at once.
        let mut src = poses(&keys, 0..100, u64::MAX);
        let mut mine = EntryBuilder::new(&keys, 0);
        src.frames.entry(90).or_default().push(mine.next(Class::Edit, Frame(90), Bytes::from_static(b"spawn")));
        assert_eq!(c.filter(Some(Frame(90)), Frame(93), &src), Some(Frame(90)));
    }

    #[test]
    fn a_final_cut_inside_the_window_raises_the_held_frame_to_its_own() {
        // @fable-reviewer point 3: the replica's floor follows the final cut, so a held frame below it
        // would be a below-base report (a protocol fault there). It is let go at the cut's frame instead, where the
        // finalize's rebase has re-stepped what lies below.
        let keys = TestKeys::new(5, 2);
        let mut src = poses(&keys, 0..100, u64::MAX);
        let mut c = Coalesce::default();
        assert_eq!(at(&mut c, 0, Some(40), 46, &src), None);
        src.fin = Some(final_at(43));
        assert_eq!(at(&mut c, 50, None, 47, &src), None);
        assert_eq!(at(&mut c, 100, None, 48, &src), Some(Frame(43)), "the next tick (150 ms) is past the window");
        assert_eq!(c.stats.clamped, 1);
        // A source's own urgent change below the final cut passes as it is: the replica judges that one.
        let edge = Src { fin: Some(final_at(43)), ..poses(&keys, 0..100, 42) };
        assert_eq!(c.filter(Some(Frame(41)), Frame(48), &edge), Some(Frame(41)));
    }

    /// A final cut at `frame` that includes member 1's chain up to `seq`.
    fn final_including(frame: u64, src: &Src, seq: u64) -> FinalCut {
        let mut fc = final_at(frame);
        let e = src.frames.values().flatten().find(|e| e.entry.seq == seq).expect("an entry at that seq");
        fc.cut.heads =
            vec![pe_seams::agree::ChainHead { author: e.entry.author, chain: e.entry.chain, seq, entry: e.id() }];
        fc
    }

    #[test]
    fn a_pending_pose_below_the_final_cut_is_let_go_where_it_is() {
        // S2 v1.15 (@diverge-eng's rule): with a history horizon, a held change below the final cut's frame is raised
        // to the cut's frame only when the cut includes every entry from it up; a pending one (stamped below the
        // final frame, not in the cut) is let go at its own frame, or it would be lost.
        let keys = TestKeys::new(5, 2);
        let mut src = poses(&keys, 0..100, u64::MAX);
        src.horizon = Some(Frame(10));
        // Member 1's poses are seqs 1.. at frames 0..; the cut at 43 includes seqs up to 39 (frames 0..=38): the poses
        // at 39..43 are pending.
        src.fin = Some(final_including(43, &src, 39));
        let mut c = Coalesce::default();
        assert_eq!(at(&mut c, 0, Some(36), 46, &src), None);
        assert_eq!(at(&mut c, 100, None, 48, &src), Some(Frame(39)), "let go at the first pending pose");
        assert_eq!((c.stats.clamped, c.stats.unclamped), (0, 1));
        // A cut that includes every pose below it: raised as before.
        src.fin = Some(final_including(43, &src, 43));
        assert_eq!(at(&mut c, 200, Some(36), 50, &src), None);
        assert_eq!(at(&mut c, 300, None, 51, &src), Some(Frame(43)));
        assert_eq!((c.stats.clamped, c.stats.unclamped), (1, 1));
        // With no horizon (a source with no history below its floor): raised as before.
        src.horizon = None;
        src.fin = Some(final_including(43, &src, 39));
        assert_eq!(at(&mut c, 400, Some(36), 52, &src), None);
        assert_eq!(at(&mut c, 500, None, 53, &src), Some(Frame(43)));
        assert_eq!((c.stats.clamped, c.stats.unclamped), (2, 1));
    }

    #[test]
    fn while_a_re_run_is_under_way_a_held_pose_below_the_final_cut_is_let_go_where_it_is() {
        // The raise check (2026-12-03): a re-run job's copy may have read the held frame already, and a raise to the
        // final cut's frame would leave it without the pose for good. While the replica says a re-run is under way,
        // the held frame goes as it is, even when the final cut includes every entry from it up.
        let keys = TestKeys::new(5, 2);
        let mut src = poses(&keys, 0..100, u64::MAX);
        src.horizon = Some(Frame(10));
        src.fin = Some(final_including(43, &src, 43));
        let mut c = Coalesce::default();
        c.set_rerun(true);
        assert_eq!(at(&mut c, 0, Some(36), 46, &src), None);
        assert_eq!(at(&mut c, 100, None, 48, &src), Some(Frame(36)), "let go at its own frame");
        assert_eq!((c.stats.clamped, c.stats.unclamped), (0, 1));
        // Once the re-run is over, the same case is raised as before.
        c.set_rerun(false);
        assert_eq!(at(&mut c, 200, Some(36), 50, &src), None);
        assert_eq!(at(&mut c, 300, None, 51, &src), Some(Frame(43)));
        assert_eq!((c.stats.clamped, c.stats.unclamped), (1, 1));
    }

    #[test]
    fn an_own_grasp_edge_lets_the_held_go_and_a_zero_window_holds_nothing() {
        let keys = TestKeys::new(5, 2);
        let src = poses(&keys, 0..100, u64::MAX);
        let mut c = Coalesce::default();
        assert_eq!(c.filter(Some(Frame(50)), Frame(55), &src), None);
        c.flush();
        assert_eq!(c.filter(None, Frame(56), &src), Some(Frame(50)));
        assert_eq!(c.filter(None, Frame(57), &src), None, "a flush is for one filter");
        assert_eq!(c.stats.flushed, 1);
        let mut off = Coalesce::new(Duration::ZERO);
        assert_eq!(off.filter(Some(Frame(50)), Frame(55), &src), Some(Frame(50)));
        assert_eq!(off.stats, CoalesceStats::default());
    }
}
