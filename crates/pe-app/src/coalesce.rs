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
//!   (@ticket:primordial-engine/coalescer-a-late-move-holds-the-other-player-s-b, option (c));
//! - a `Move` that, with the others held since the last release, would misplace the body past [`MOVE_MARK_M`] (3 cm):
//!   its commanded velocity's change in world axes, heading and stick yaw included, times how many frames late it came,
//!   each sample counted once (mark (b)). A preview carries the new velocity from its arrival, but the frames the body
//!   already walked on the older one stay walked until the release: a sidestep or a quarter turn at full stick, 100 ms
//!   late, left it 56 cm out held. A steady walk or a smooth curve stays held;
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

/// The most a held `Move` may misplace the other player's body before the change goes at once, in metres (mark (b),
/// @coordinator-opus's ruling after the 100 ms link measurement;
/// @ticket:primordial-engine/coalescer-a-late-move-holds-the-other-player-s-b). A preview can't take back the frames
/// the body already walked on the older input, so a late `Move` misplaces it by the change of its commanded velocity
/// times how late it came. Summed over the held `Move`s since the last release; past this, the change goes at once.
/// Measured [V, release, link 100 ms]: a sidestep or a quarter turn at full stick misplaced the body by up to 56 cm
/// held, 0 with the mark; a smooth curve by 2.9 cm at 65 rollbacks against 59 unmarked and 353 rolled back at once.
pub const MOVE_MARK_M: f64 = 0.03;

/// How long mark (b) remembers a `Move` it counted, in seconds of frames: a few hundred small entries per player.
const MARK_KEEP_S: u64 = 2;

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
    /// Of `urgent`, changes older than `MARK_KEEP_S` (a late lane or a backlog): let go unread.
    pub deep: u64,
    /// Held frames raised to the final cut's.
    pub clamped: u64,
    /// (S2 v1.15) Held frames below the final cut's let go where they are: an entry there that the final cut doesn't
    /// include (pending) would be lost to a raise, since the floor's state lacks it; and every one while a re-run is
    /// under way ([`Coalesce::set_rerun`]), whose copy the floor's state doesn't serve.
    pub unclamped: u64,
    /// Held changes let go early by this member's own grasp edge ([`Coalesce::flush`]).
    pub flushed: u64,
    /// Changes that went at once because the held `Move`s would misplace a body past [`MOVE_MARK_M`] (mark (b));
    /// also counted in `urgent`.
    pub marked: u64,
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
    /// Mark (b): the misplacement the held `Move`s leave, summed since the last release, in full-stick frames (a
    /// full stick's change for one frame late is one), and the limit in the same units ([`MOVE_MARK_M`] at this
    /// world's rate and walk speed, [`Coalesce::with_rate`]).
    mark_err: f64,
    mark_limit: f64,
    /// This world's rate ([`Coalesce::with_rate`]), for pruning `mark_counted` by [`MARK_KEEP_S`].
    hz: u32,
    /// The `Move` entries already counted, with their frames, so each is counted once: kept [`MARK_KEEP_S`] of frames,
    /// and never below the final cut.
    mark_counted: std::collections::BTreeMap<EntryRef, Frame>,
}

impl Default for Coalesce {
    fn default() -> Coalesce {
        Coalesce::new(WINDOW)
    }
}

impl Coalesce {
    /// A coalescer holding changes for at most `window`; zero passes every change through.
    pub fn new(window: Duration) -> Coalesce {
        Coalesce {
            window,
            now: None,
            gap: 0,
            held: None,
            flush: false,
            rerun: false,
            stats: CoalesceStats::default(),
            mark_err: 0.0,
            mark_limit: mark_limit(60),
            hz: 60,
            mark_counted: std::collections::BTreeMap::new(),
        }
    }

    /// This world's rate, which mark (b)'s limit depends on (a frame late is longer at a lower rate). 60 Hz until set.
    pub fn with_rate(mut self, hz: u32) -> Coalesce {
        self.mark_limit = mark_limit(hz);
        self.hz = hz.max(1);
        self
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
        // (Row 5's tick budget, @engine-architect [V, @vdw-physics' split: this filter's scans averaged 2.7 ms a tick,
        // 10.5 ms at most, on a member during a late lane's drain]) A change older than MARK_KEEP_S is no pose
        // rollback this window could gather: a late lane or a backlog, the re-run's work. It goes at once, with
        // whatever is held, unread; the scans below read every frame from the change to the stepped frame.
        let deep = Frame(stepped.0.saturating_sub(u64::from(self.hz) * MARK_KEEP_S));
        if let Some(f) = changed.filter(|f| *f < deep) {
            self.stats.urgent += 1;
            self.stats.deep += 1;
            urgent = Some(f);
        } else if let Some(f) = changed.filter(|f| *f < stepped) {
            // Pruned by frame, so the set doesn't depend on there being final cuts (@engine-architect): kept for
            // MARK_KEEP_S, well past where a late link's spans still reach a sample (a 100 ms link's entry stays inside
            // the next spans for about 16 frames; @fable-reviewer), and never below the final cut, nor (M2 F6 D item 6)
            // below the settled frame `h`: no entry stamped below it arrives, so no span reaches back there. The switch
            // reports no final cut, so `h` is the bound there.
            let mut keep = deep;
            if let Some(c) = source.final_cut() {
                keep = keep.max(c.cut.at.frame);
            }
            if let Some(h) = source.horizon() {
                keep = keep.max(h);
            }
            self.mark_counted.retain(|_, f| *f >= keep);
            let poses = poses_only(source, f, stepped);
            if !poses {
                // The rollback this span starts corrects its Moves too: count them now, so a later report reaching
                // back over them doesn't count them again (@fable-reviewer).
                let _ = move_error(source, f, stepped, &mut self.mark_counted);
            }
            let over = poses && {
                self.mark_err += move_error(source, f, stepped, &mut self.mark_counted);
                self.mark_err > self.mark_limit
            };
            self.stats.marked += u64::from(over);
            if poses && !over {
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
        if urgent.is_some() || due || flush {
            // The release corrects what was held: the misplacement starts again from nothing. What was counted stays
            // counted, so a sample still inside a later span isn't counted again.
            self.mark_err = 0.0;
        }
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

/// Mark (b)'s limit in full-stick frames at `hz`: [`MOVE_MARK_M`] over how far a full stick walks a body in one frame.
/// The walk speed is the player step's constant ([`pe_physics::PLAYER`]); a world or player walking at another speed
/// would need it here too, or the limit in metres drifts (@fable-reviewer).
fn mark_limit(hz: u32) -> f64 {
    MOVE_MARK_M * f64::from(hz.max(1)) / f64::from(pe_physics::PLAYER.max_walk)
}

/// Mark (b): for each `Move` sample stepped in `from..to` not counted yet, the change of its commanded velocity in
/// world axes from the sample before it (stick / 127, turned by heading + stick yaw, as the step walks it) times the
/// frames it is late (`to` less its frame). The first sample's predecessor is the body's newest sample within
/// [`LOOK_BACK`] below `from`, or the one before it in the span.
fn move_error(
    source: &dyn EntrySource,
    from: Frame,
    to: Frame,
    counted: &mut std::collections::BTreeMap<EntryRef, Frame>,
) -> f64 {
    // As pe-replica's player step walks it (players.rs `input`), at a full stick of 1.
    fn vel(s: &pe_world::player::MoveSample) -> [f64; 2] {
        let axis = |v: i8| f32::from(v) / 127.0;
        let w = pe_physics::walk_axes([axis(s.stick[0]), axis(s.stick[1])], s.heading.wrapping_add(s.stick_yaw));
        [f64::from(w[0]), f64::from(w[1])]
    }
    let newest_below = |author: MemberKey, body: ObjectId| -> Option<[f64; 2]> {
        for f in (from.0.saturating_sub(LOOK_BACK)..from.0).rev().map(Frame) {
            let entries = source.entries_at(f)?;
            for e in entries.iter().rev().filter(|e| e.entry.author == author) {
                if let Some(Input::Move { body: b, samples, .. }) = Input::decode(&e.entry.payload)
                    && b == body
                {
                    // The sample stepped at from - 1: a pack's item for that frame, or its last if it has run out
                    // (@engine-architect's nit).
                    let i = (from.0 - 1 - f.0).min(samples.len().saturating_sub(1) as u64) as usize;
                    return samples.get(i).map(vel);
                }
            }
        }
        None
    };
    let mut last: Vec<((MemberKey, ObjectId), [f64; 2])> = Vec::new();
    let mut err = 0.0;
    for f in (from.0..to.0).map(Frame) {
        let Some(entries) = source.entries_at(f) else { continue };
        for e in entries {
            let Some(Input::Move { body, samples, .. }) = Input::decode(&e.entry.payload) else { continue };
            let k = (e.entry.author, body);
            let mut prev = match last.iter().find(|(x, _)| *x == k) {
                Some((_, v)) => Some(*v),
                None => newest_below(k.0, k.1),
            };
            let fresh = !counted.contains_key(&e.id());
            for (i, s) in samples.iter().enumerate() {
                let v = vel(s);
                let at = f.0 + i as u64;
                if fresh
                    && at < to.0
                    && let Some(p) = prev
                {
                    err += ((v[0] - p[0]).powi(2) + (v[1] - p[1]).powi(2)).sqrt() * (to.0 - at) as f64;
                }
                prev = Some(v);
            }
            if fresh {
                counted.insert(e.id(), f);
            }
            match last.iter_mut().find(|(x, _)| *x == k) {
                Some(slot) => slot.1 = prev.unwrap_or([0.0, 0.0]),
                None => last.push((k, prev.unwrap_or([0.0, 0.0]))),
            }
        }
    }
    err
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
    fn voided_on(&self, chain: &pe_seams::ChainId, after: u64, through: u64) -> u64 {
        self.inner.voided_on(chain, after, through)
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
    fn entries_past_from(
        &self,
        reads: &[pe_seams::ChainRead],
        below: Frame,
    ) -> Option<Vec<(pe_seams::MemberKey, pe_seams::ChainId, u64, Frame)>> {
        self.inner.entries_past_from(reads, below)
    }
    fn path_id(&self, chain: &pe_seams::ChainId, author: &pe_seams::MemberKey, seq: u64) -> pe_seams::PathAt {
        self.inner.path_id(chain, author, seq)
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

    /// Member 1's body walking at full stick, one `Move` a frame in `frames`: forward, and full right from `side_from`.
    fn walk(keys: &TestKeys, frames: std::ops::Range<u64>, side_from: u64) -> Src {
        let mut b = EntryBuilder::new(keys, 1);
        let mut src = Src::default();
        for f in frames {
            let sample = pe_world::player::MoveSample {
                stick: if f >= side_from { [127, 0] } else { [0, 127] },
                stick_yaw: 0,
                heading: 0,
                jumps: 0,
                head_pos: [0.0, 1.6, 0.0],
                head_rot: [0.0, 0.0, 0.0, 1.0],
                tracked: true,
            };
            let input = Input::Move { body: ObjectId::from_u128(9), samples: vec![sample], hold: 0 };
            src.frames.entry(f).or_default().push(b.next(Class::Input, Frame(f), Bytes::from(input.encode())));
        }
        src
    }

    /// Mark (b): a held walk stays held, but a sidestep whose lateness would misplace the body past
    /// [`MOVE_MARK_M`] goes at once with what is held, and each sample counts once: once the release has corrected it,
    /// a later report whose span still holds it doesn't count it again.
    #[test]
    fn a_late_sidestep_goes_at_once_and_each_move_counts_once() {
        let keys = TestKeys::new(5, 2);
        let src = walk(&keys, 0..40, 20);
        let mut c = Coalesce::default();
        // A steady walk, 3 frames late: held.
        assert_eq!(at(&mut c, 0, Some(15), 18, &src), None);
        // The sidestep at 20, 2 frames late: sqrt(2) x 2 full-stick frames, past 0.36 (3 cm at 5 m/s and 60 Hz).
        assert_eq!(at(&mut c, 10, Some(20), 22, &src), Some(Frame(15)));
        assert_eq!((c.stats.marked, c.stats.urgent, c.stats.held), (1, 1, 1));
        // Walking right on, late: no change of velocity, held.
        assert_eq!(at(&mut c, 20, Some(21), 23, &src), None);
        // A report from 20 again (its span holds the sidestep): counted already, so still held.
        assert_eq!(at(&mut c, 30, Some(20), 24, &src), None);
        assert_eq!((c.stats.marked, c.stats.held), (1, 3));
        // At 30 Hz the same lateness misplaces twice as far, and a world's limit follows its rate.
        assert!(mark_limit(30) < mark_limit(60));
    }

    /// (M2 F6 D item 6) Mark (b)'s counted samples are pruned at the settled frame `h` too, as at the final cut: the
    /// switch has no final cut, and no span reaches below `h`.
    #[test]
    fn mark_b_forgets_what_it_counted_below_the_settled_frame() {
        let keys = TestKeys::new(5, 2);
        let mut src = walk(&keys, 0..200, u64::MAX);
        let mut c = Coalesce::default();
        at(&mut c, 0, Some(150), 160, &src);
        assert!(c.mark_counted.values().any(|f| f.0 < 158), "counted from 150: {:?}", c.mark_counted.values());
        src.horizon = Some(Frame(158));
        at(&mut c, 10, Some(159), 165, &src);
        let low = c.mark_counted.values().filter(|f| f.0 < 158).count();
        assert_eq!(low, 0, "below h: {:?}", c.mark_counted.values());
        assert!(!c.mark_counted.is_empty(), "what is at or past h stays counted");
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
        assert_eq!(
            c.stats,
            CoalesceStats {
                held: 13,
                released: 2,
                urgent: 0,
                deep: 0,
                clamped: 0,
                unclamped: 0,
                flushed: 0,
                marked: 0
            }
        );
        // A change at or past the stepped frame is no rollback: dropped, and it lets nothing held go.
        assert_eq!(at(&mut c, 220, Some(68), 71, &src), None);
        assert_eq!(at(&mut c, 230, Some(71), 71, &src), None);
        assert_eq!(c.held(), Some(Frame(68)));
    }

    /// (Row 5's tick budget, @engine-architect) A change older than MARK_KEEP_S (2 s at 60 Hz) goes at once, with what
    /// is held, and the filter reads no frame for it: a late lane's change reached 15 s back in row 5, and the scans
    /// read every frame from it to the stepped frame each tick. A pose change inside the 2 s is still held.
    /// Red before: the deep pose change was held, after reading every frame up to the stepped one.
    #[test]
    fn a_change_older_than_the_mark_window_goes_at_once_unread() {
        struct Counting {
            inner: Src,
            reads: std::cell::Cell<u64>,
        }
        impl EntrySource for Counting {
            fn final_cut(&self) -> Option<&FinalCut> {
                self.inner.final_cut()
            }
            fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
                self.reads.set(self.reads.get() + 1);
                self.inner.entries_at(frame)
            }
            fn kept_from(&self) -> Frame {
                Frame(0)
            }
            fn keep_final_from(&mut self, _: Frame, _: Frame) {}
            fn take_changed_from(&mut self) -> Option<Frame> {
                None
            }
            fn horizon(&self) -> Option<Frame> {
                None
            }
        }
        let keys = TestKeys::new(5, 2);
        let src = Counting { inner: poses(&keys, 0..1000, u64::MAX), reads: std::cell::Cell::new(0) };
        let mut c = Coalesce::default();
        c.set_now(HostTime::from_millis(0));
        assert_eq!(c.filter(Some(Frame(100)), Frame(900), &src), Some(Frame(100)), "15 s back: at once");
        assert_eq!(src.reads.get(), 0, "and unread");
        assert_eq!((c.stats.urgent, c.stats.deep), (1, 1));
        c.set_now(HostTime::from_millis(10));
        assert_eq!(c.filter(Some(Frame(850)), Frame(900), &src), None, "a pose change 50 frames back is held");
        assert!(src.reads.get() > 0);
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
