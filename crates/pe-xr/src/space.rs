//! A recentre's space correction (spec 3.2, locomotion L4a.1).
//!
//! When the runtime recentres, re-localises or the chaperone is edited (`XrEventDataReferenceSpaceChangePending`),
//! every pose it locates in pe-xr's reference space jumps, although the player didn't move. pe-xr keeps a
//! correction `C`, a rigid transform of the rig frame applied at the source to every pose it hands on (the eyes for
//! drawing, the head, the hands, the pointers, the joints), so nothing downstream sees the jump.
//!
//! At each change, from its change time on, with `J` the jump (a pose in the new space is `J ∘ p` in the old
//! space), `C ← RotAbout(q, -ψ) ∘ C ∘ J`: `ψ` is the jump's yaw and `q` the corrected head. The yaw goes into the
//! locomotion heading instead (@coordinator-opus, on @fable-reviewer's). The
//! simulation turns the rig about the head, so the head's world pose stays put and the body turns to line up under
//! it. `C` then stays a translation. [`RecentreYaw::Keep`] instead leaves the yaw in `C`, so nothing turns.
//!
//! `J` is the event's `poseInPreviousSpace` when the runtime says it's valid. SteamVR and WiVRn never do, so it is
//! measured from the head: where the head's own motion would have taken it, against where it was located. Every frame
//! is checked for a step that motion doesn't explain ([`HEAD_STEP_M`], [`HEAD_STEP_RAD`]), and a change takes the
//! first such jump among the heads that can be in its new space. Heads are located for the display time, tens of
//! milliseconds ahead, and SteamVR switches the space at once, so those are all the heads timed after the change
//! time, not only the newest. Recentres are about gravity, so `J` keeps only its yaw, and a head-measured `J` no
//! vertical part.
//!
//! The layer's views stay the runtime's own: the compositor needs them in its space. Only the drawn world moves.
//!
//! With no jump there is nothing to correct: WiVRn sends about 3 changes a second and the space doesn't move. With no
//! head to compare, the change goes through uncorrected and the hands mark the frame discontinuous. The event and the
//! poses come from another process, so either can be first. A change the head hasn't jumped at waits [`JUMP_WAIT_NS`]
//! for the jump. A jump whose change hasn't come yet is shown, and the hands mark it; when the change comes, applying
//! the correction jumps back, and they mark that too.

use std::collections::VecDeque;

use pe_render::HandJoints;

use crate::backend::{EyePose, Located};
use crate::hands::Reading;
use crate::locomotion::{MoveReading, yaw_of};
use crate::math::{Quat, Vec3, add, cross, len, qintegrate, qmul, qnormalize, scale, sub};
use crate::pointer::PointerReading;
use crate::seam::{HostTime, RigPose};

/// Where a recentre's yaw goes. The one switch (@coordinator-opus).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecentreYaw {
    /// Into the heading: at a recentre, others see the body turn to line up under the head.
    Heading,
    /// Kept in the correction: nothing turns, and the recentre has no visible effect.
    Keep,
}

/// The ruled choice.
pub const RECENTRE_YAW: RecentreYaw = RecentreYaw::Heading;

/// How far apart two heads may be and still be compared, how long a jump is kept for its change, and how long a change
/// waits for a missing head [I].
pub const MAX_HEAD_GAP_NS: i64 = 500_000_000;

/// How long after it first comes due a change waits for the head to jump [I] (@engine-architect's M1).
pub const JUMP_WAIT_NS: i64 = 50_000_000;

/// The least step that can be a jump [I], both from the last head and from where its motion would have taken it: 5 cm
/// or 3°, for the tracking's noise, and what a head's acceleration can add over the time between the two heads
/// ([`HEAD_ACCEL_M`], [`HEAD_ACCEL_RAD`]). A fast turn is a big step (500°/s is 5.5° at 90 Hz) that its motion
/// explains; a sudden stop is one it doesn't, but a small step. At 90 Hz the bounds come to 6 cm and 4°.
pub const HEAD_STEP_M: f32 = 0.05;
pub const HEAD_STEP_RAD: f32 = 3.0 * std::f32::consts::PI / 180.0;
/// The hardest a head speeds up or stops [I]: 100 m/s² and 10,000°/s².
pub const HEAD_ACCEL_M: f32 = 100.0;
pub const HEAD_ACCEL_RAD: f32 = 10_000.0 * std::f32::consts::PI / 180.0;

/// One reference-space change, as the runtime announced it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpaceChange {
    /// From this time on, poses are located in the new space.
    pub change_time: HostTime,
    /// The new space's origin in the previous space, when the runtime says it's valid.
    pub previous: Option<RigPose>,
}

/// What a frame's changes did, for the caller.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Applied {
    /// Radians to add to the heading (positive turning left, as [`yaw_of`]).
    pub yaw: f64,
    /// The hands' poses jump in this frame, so they mark it: the head jumped and no change took it, a change came due
    /// with no head to measure it, or one was measured from an earlier frame's jump, or moved the floor, which the head
    /// doesn't correct.
    pub mark_hands: bool,
    /// A change applied in this frame, for the log: the first that corrected something, or else the first.
    pub note: Option<ChangeNote>,
}

/// How a change was measured.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Measured {
    ByPose,
    /// By the head's jump: its size, and how long before the change applied it was seen.
    ByHead {
        metres: f32,
        degrees: f32,
        late_ns: i64,
    },
    /// The head didn't jump: the space didn't visibly move, and nothing is done.
    Still,
    /// There was no head to compare.
    NoHead,
}

impl Measured {
    /// Whether the change moved the correction.
    pub fn corrected(&self) -> bool {
        matches!(self, Measured::ByPose | Measured::ByHead { .. })
    }
}

/// One applied change, for `PE_XR_LOG`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChangeNote {
    /// The how-manieth change of the session it is, from 1.
    pub nth: u64,
    /// The frame's display time minus the change time, ns: how late the change applied. A change time the runtime's
    /// clock couldn't convert is 0, so this is then the display time itself.
    pub due_before_ns: i64,
    /// The time between the last two heads: the longer, the larger a step that still counts as motion.
    pub head_gap_ns: i64,
    pub measured: Measured,
}

/// How each change was measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpaceCounters {
    pub by_pose: u64,
    pub by_head: u64,
    pub unmeasured: u64,
    /// Of `unmeasured`, those where the raw head didn't jump: nothing moved, and the hands weren't marked.
    pub unmeasured_still: u64,
    /// Head jumps no change took: tracking glitches, or a runtime that moves its space without saying so in time.
    pub jumps_unannounced: u64,
}

/// A head's motion: metres and radians a second, in the runtime's space.
#[derive(Clone, Copy, Debug)]
struct Motion {
    linear: Vec3,
    angular: Vec3,
}

/// A step of the raw head that its motion doesn't explain.
#[derive(Clone, Copy, Debug)]
struct Jump {
    /// The first head after it.
    at: HostTime,
    /// The new space's origin in the old one, as the two heads give it: level, and yaw only.
    j: RigPose,
    /// What the level correction leaves: the floor itself moved.
    rose: bool,
    metres: f32,
    degrees: f32,
}

#[derive(Clone, Debug)]
pub struct SpaceCorrection {
    c: RigPose,
    /// The changes not applied yet, oldest first, each with the display time it first came due at.
    pending: VecDeque<(SpaceChange, Option<HostTime>)>,
    /// The last raw head located, with its time, and its motion then.
    last_head: Option<(HostTime, RigPose)>,
    head_gap_ns: i64,
    /// Unknown until two heads.
    motion: Option<Motion>,
    /// The newest head that couldn't be judged, for want of the two before it: at the start, and after
    /// [`MAX_HEAD_GAP_NS`] without one.
    alone: Option<HostTime>,
    /// The jumps no change has taken yet, oldest first, for [`MAX_HEAD_GAP_NS`].
    jumps: VecDeque<Jump>,
    /// The latest applied change's time and the correction before it: a reading located before that time (a hand
    /// read at `now`, earlier than the display time) still takes the old correction (@chunks-reviewer's L2). Only the
    /// latest: with two changes due in one frame, a reading between their times gets the correction between them for
    /// that one sample, which takes two recentres within a frame.
    before: Option<(HostTime, RigPose)>,
    mode: RecentreYaw,
    pub counters: SpaceCounters,
}

impl Default for SpaceCorrection {
    fn default() -> Self {
        Self::new(RECENTRE_YAW)
    }
}

impl SpaceCorrection {
    pub fn new(mode: RecentreYaw) -> Self {
        Self {
            c: RigPose::IDENTITY,
            pending: VecDeque::new(),
            last_head: None,
            head_gap_ns: 0,
            motion: None,
            alone: None,
            jumps: VecDeque::new(),
            before: None,
            mode,
            counters: SpaceCounters::default(),
        }
    }

    /// The runtime announced a change.
    pub fn on_change(&mut self, change: SpaceChange) {
        self.pending.push_back((change, None));
    }

    /// Once per frame, before any pose is corrected: applies each change due at `at` (the display time), given the
    /// raw head located at `at`.
    pub fn frame(&mut self, at: HostTime, raw_head: Option<RigPose>) -> Applied {
        let mut out = Applied::default();
        self.see(at, raw_head);
        // A change that brings its pose explains this frame's jump: one without must not correct it again.
        let posed = self.pending.iter().any(|(c, _)| c.previous.is_some() && c.change_time.0 <= at.0);
        let mut next = 0;
        while let Some((ch, due)) = self.pending.get_mut(next) {
            if ch.change_time.0 > at.0 {
                break;
            }
            let (ch, waited) = (*ch, at.0 - due.get_or_insert(at).0);
            // The heads that can be in the new space: a head is located before the time it is for, so none for a time
            // before the change.
            let from = ch.change_time.0.max(at.0 - MAX_HEAD_GAP_NS);
            let (jump, measured) = if let Some(p) = ch.previous {
                self.counters.by_pose += 1;
                // The heads' own jump at it is this one.
                self.drop_jumps(from);
                self.jumps.clear();
                let r = yaw_quat(f64::from(yaw_of(p.orientation)));
                (Some(RigPose { position: p.position, orientation: r }), Measured::ByPose)
            } else if let Some(seen) = self.jumps.iter().find(|j| !posed && j.at.0 >= from).copied() {
                self.drop_jumps(from);
                self.jumps.pop_front();
                self.counters.by_head += 1;
                let late_ns = at.0 - seen.at.0;
                out.mark_hands |= late_ns > 0 || seen.rose;
                (Some(seen.j), Measured::ByHead { metres: seen.metres, degrees: seen.degrees, late_ns })
            } else {
                let recent = |t: HostTime| at.0 - t.0 <= MAX_HEAD_GAP_NS;
                let blind = raw_head.is_none() || self.alone.is_some_and(|t| t.0 >= from);
                // A head missing for a moment shows the jump when it comes back; one that is there may yet jump.
                let wait = match raw_head {
                    None => self.last_head.is_some_and(|(t, _)| recent(t)) && recent(ch.change_time),
                    Some(_) => !blind && waited < JUMP_WAIT_NS,
                };
                if wait {
                    next += 1;
                    continue;
                }
                self.counters.unmeasured += 1;
                if blind {
                    out.mark_hands = true;
                    (None, Measured::NoHead)
                } else {
                    self.counters.unmeasured_still += 1;
                    (None, Measured::Still)
                }
            };
            self.pending.remove(next);
            let (due_before_ns, head_gap_ns) = (at.0 - ch.change_time.0, self.head_gap_ns);
            let nth = self.counters.by_pose + self.counters.by_head + self.counters.unmeasured;
            if out.note.is_none_or(|n| jump.is_some() && !n.measured.corrected()) {
                out.note = Some(ChangeNote { nth, due_before_ns, head_gap_ns, measured });
            }
            let Some(jump) = jump else { continue };
            self.before = Some((ch.change_time, self.c));
            let cj = compose(self.c, jump);
            match self.mode {
                RecentreYaw::Keep => self.c = cj,
                RecentreYaw::Heading => {
                    let psi = f64::from(yaw_of(jump.orientation));
                    // The pivot: the corrected head now, or (not located) the last one.
                    let q = match (raw_head, self.last_head) {
                        (Some(h), _) => compose(cj, h).position,
                        // In which space: a head-measured jump was seen, so the last head is after it.
                        (None, Some((t, h))) if ch.previous.is_none() || t.0 >= ch.change_time.0 => {
                            compose(cj, h).position
                        }
                        (None, Some((_, h))) => compose(self.c, h).position,
                        (None, None) => cj.position,
                    };
                    let r = yaw_quat(-psi);
                    let about = RigPose { position: sub(q, rotate(r, q)), orientation: r };
                    self.c = compose(about, cj);
                    out.yaw += psi;
                }
            }
        }
        // Shown as it is: its change may come next frame, or never.
        out.mark_hands |= self.jumps.back().is_some_and(|j| j.at == at);
        out
    }

    /// Lets go of the jumps before `from`: no change can take them any more.
    fn drop_jumps(&mut self, from: i64) {
        while self.jumps.front().is_some_and(|j| j.at.0 < from) {
            self.jumps.pop_front();
            self.counters.jumps_unannounced += 1;
        }
    }

    /// Takes this frame's raw head, and notes a jump if its motion since the last one doesn't explain where it is.
    fn see(&mut self, at: HostTime, raw_head: Option<RigPose>) {
        self.drop_jumps(at.0 - MAX_HEAD_GAP_NS);
        let Some(h) = raw_head else { return };
        let last = self.last_head.replace((at, h));
        let Some((t0, a)) = last.filter(|(t0, _)| (1..=MAX_HEAD_GAP_NS).contains(&(at.0 - t0.0))) else {
            self.motion = None;
            self.alone = Some(at);
            return;
        };
        self.head_gap_ns = at.0 - t0.0;
        let dt = self.head_gap_ns as f32 * 1e-9;
        let measured = Motion {
            linear: scale(sub(h.position, a.position), 1.0 / dt),
            angular: scale(rotation_vector(qmul(h.orientation, conjugate(a.orientation))), 1.0 / dt),
        };
        let Some(motion) = self.motion.replace(measured) else {
            self.alone = Some(at);
            return;
        };
        let expected = RigPose {
            position: add(a.position, scale(motion.linear, dt)),
            orientation: qintegrate(a.orientation, motion.angular, dt),
        };
        // Both from the last head and from the expected one, along the same measure.
        let step = |f: fn(RigPose, RigPose) -> f32| f(a, h).min(f(expected, h));
        let (metres, turned) = (step(distance), step(angle));
        if metres > HEAD_STEP_M + HEAD_ACCEL_M * dt * dt || turned > HEAD_STEP_RAD + HEAD_ACCEL_RAD * dt * dt {
            let r = yaw_quat(twist(qmul(expected.orientation, conjugate(h.orientation))));
            // Level only: the heads also differ by what the motion didn't predict, and a runtime that truly moves the
            // floor gives its pose (@chunks-reviewer's Low on a7a29b9e).
            let [x, y, z] = sub(expected.position, rotate(r, h.position));
            let j = RigPose { position: [x, 0.0, z], orientation: r };
            let rose = y.abs() > HEAD_STEP_M + HEAD_ACCEL_M * dt * dt;
            self.jumps.push_back(Jump { at, j, rose, metres, degrees: turned.to_degrees() });
            // The same motion, in the new space.
            let back = conjugate(r);
            self.motion = Some(Motion { linear: rotate(back, motion.linear), angular: rotate(back, motion.angular) });
        }
    }

    /// The correction now (identity until a change).
    pub fn correction(&self) -> RigPose {
        self.c
    }

    pub fn pose(&self, p: RigPose) -> RigPose {
        compose(self.c, p)
    }

    pub fn point(&self, p: Vec3) -> Vec3 {
        add(self.c.position, rotate(self.c.orientation, p))
    }

    /// A direction or a velocity: rotated, not moved.
    pub fn vector(&self, v: Vec3) -> Vec3 {
        rotate(self.c.orientation, v)
    }

    /// No change has applied: every pose passes through bit for bit.
    fn identity(&self) -> bool {
        self.c == RigPose::IDENTITY
    }

    /// A hand reading, corrected by the correction that held at its own locate time (`r.at`).
    pub fn reading(&self, r: Reading) -> Reading {
        let c = match self.before {
            Some((t, c0)) if r.at.0 < t.0 => c0,
            _ => self.c,
        };
        if c == RigPose::IDENTITY {
            return r;
        }
        Reading {
            pose: r.pose.map(|p| compose(c, p)),
            linear_velocity: r.linear_velocity.map(|v| rotate(c.orientation, v)),
            angular_velocity: r.angular_velocity.map(|v| rotate(c.orientation, v)),
            ..r
        }
    }

    pub fn pointer(&self, r: PointerReading) -> PointerReading {
        if self.identity() {
            return r;
        }
        PointerReading { aim: r.aim.map(|p| self.pose(p)), ..r }
    }

    pub fn joints(&self, j: Option<HandJoints>) -> Option<HandJoints> {
        if self.identity() {
            return j;
        }
        j.map(|mut j| {
            for joint in &mut j.0 {
                joint.position = self.point(joint.position);
            }
            j
        })
    }

    pub fn move_reading(&self, r: MoveReading) -> MoveReading {
        if self.identity() {
            return r;
        }
        MoveReading { head: r.head.map(|p| self.pose(p)), ..r }
    }

    /// The eyes for drawing. The layer keeps the runtime's own views (the backend stores them).
    pub fn located(&self, l: Located) -> Located {
        if self.identity() || !l.valid {
            return l;
        }
        Located { eyes: l.eyes.map(|e| EyePose { pose: self.pose(e.pose), ..e }), ..l }
    }
}

fn distance(a: RigPose, b: RigPose) -> f32 {
    len(sub(b.position, a.position))
}

/// The angle between two poses' orientations, radians.
fn angle(a: RigPose, b: RigPose) -> f32 {
    len(rotation_vector(qmul(b.orientation, conjugate(a.orientation))))
}

fn conjugate(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

/// The axis of `q` times its angle in radians, the short way round.
fn rotation_vector(q: Quat) -> Vec3 {
    let (v, w) = if q[3] < 0.0 { ([-q[0], -q[1], -q[2]], -q[3]) } else { ([q[0], q[1], q[2]], q[3]) };
    let s = len(v);
    if s < 1e-9 { [0.0; 3] } else { scale(v, 2.0 * s.atan2(w) / s) }
}

/// The turn about +Y in `q`, radians: unlike the difference of two headings, sound when the head looks straight down.
fn twist(q: Quat) -> f64 {
    let psi = 2.0 * f64::from(q[1]).atan2(f64::from(q[3]));
    psi - std::f64::consts::TAU * (psi / std::f64::consts::TAU).round()
}

/// A rotation of `psi` radians about +Y (positive turning left).
pub fn yaw_quat(psi: f64) -> Quat {
    let h = psi / 2.0;
    [0.0, h.sin() as f32, 0.0, h.cos() as f32]
}

/// `v` rotated by the unit quaternion `q`.
pub fn rotate(q: Quat, v: Vec3) -> Vec3 {
    let u = [q[0], q[1], q[2]];
    let t = scale(cross(u, v), 2.0);
    add(add(v, scale(t, q[3])), cross(u, t))
}

/// `a ∘ b`: `b` first, then `a`.
pub fn compose(a: RigPose, b: RigPose) -> RigPose {
    RigPose {
        position: add(a.position, rotate(a.orientation, b.position)),
        orientation: qnormalize(qmul(a.orientation, b.orientation)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One frame at 90 Hz.
    const FRAME_90_NS: i64 = 11_111_111;

    const EPS: f32 = 1e-4;

    fn pose(position: Vec3, yaw_deg: f64) -> RigPose {
        RigPose { position, orientation: yaw_quat(yaw_deg.to_radians()) }
    }

    fn inverse(p: RigPose) -> RigPose {
        let c = [-p.orientation[0], -p.orientation[1], -p.orientation[2], p.orientation[3]];
        RigPose { position: scale(rotate(c, p.position), -1.0), orientation: c }
    }

    fn close(a: Vec3, b: Vec3) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < EPS)
    }

    fn yaw_deg(p: RigPose) -> f64 {
        f64::from(yaw_of(p.orientation)).to_degrees()
    }

    /// The world as the simulation draws it: the heading turns the rig about the corrected head.
    fn world(c: &SpaceCorrection, heading: f64, head_raw: RigPose, p_raw: RigPose) -> RigPose {
        let q = c.pose(head_raw).position;
        let r = yaw_quat(heading);
        let about = RigPose { position: sub(q, rotate(r, q)), orientation: r };
        compose(about, c.pose(p_raw))
    }

    /// The runtime's jump: 90° left and 2 m aside. A pose in the new space is `jump ∘ p` in the old one.
    fn jump() -> RigPose {
        pose([2.0, 0.0, -1.0], 90.0)
    }

    #[test]
    fn a_change_with_its_pose_keeps_the_head_and_hands_where_they_were_and_turns_the_heading() {
        let mut c = SpaceCorrection::new(RecentreYaw::Heading);
        let head_old = pose([0.3, 1.6, 0.2], 20.0);
        let hand_old = pose([0.5, 1.1, -0.3], -10.0);
        assert_eq!(c.frame(HostTime(100), Some(head_old)), Applied::default());
        let before_head = world(&c, 0.0, head_old, head_old);
        let before_hand = world(&c, 0.0, head_old, hand_old);
        c.on_change(SpaceChange { change_time: HostTime(150), previous: Some(jump()) });
        // The same body, located in the new space.
        let to_new = inverse(jump());
        let (head_new, hand_new) = (compose(to_new, head_old), compose(to_new, hand_old));
        let a = c.frame(HostTime(200), Some(head_new));
        assert!((a.yaw.to_degrees() - 90.0).abs() < 1e-3, "the jump's yaw goes into the heading: {}", a.yaw);
        assert!(!a.mark_hands);
        let after_head = world(&c, a.yaw, head_new, head_new);
        let after_hand = world(&c, a.yaw, head_new, hand_new);
        assert!(close(after_head.position, before_head.position), "{after_head:?} vs {before_head:?}");
        assert!(close(after_hand.position, before_hand.position), "{after_hand:?} vs {before_hand:?}");
        assert!((yaw_deg(after_hand) - yaw_deg(before_hand)).abs() < 1e-2);
        assert!(close(c.correction().orientation[..3].try_into().unwrap(), [0.0; 3]), "C stays a translation");
        // The corrected head itself is continuous in the rig frame: only its yaw moved into the heading.
        assert!(close(c.pose(head_new).position, head_old.position));
        assert!((yaw_deg(c.pose(head_new)) - (20.0 - 90.0)).abs() < 1e-2);
        assert_eq!(c.counters, SpaceCounters { by_pose: 1, ..Default::default() });
    }

    #[test]
    fn without_its_pose_the_jump_is_measured_from_the_head_across_the_change_time() {
        let mut c = SpaceCorrection::new(RecentreYaw::Heading);
        let head_old = pose([0.3, 1.6, 0.2], 20.0);
        c.frame(HostTime(100), Some(head_old));
        c.on_change(SpaceChange { change_time: HostTime(300), previous: None });
        // Before its time: nothing applies, and the head is still the old space's.
        assert_eq!(c.frame(HostTime(200), Some(head_old)), Applied::default());
        let head_new = compose(inverse(jump()), head_old);
        let a = c.frame(HostTime(300), Some(head_new));
        assert!((a.yaw.to_degrees() - 90.0).abs() < 1e-3);
        assert!(close(c.pose(head_new).position, head_old.position), "the head's world pose is continuous");
        assert_eq!(c.counters.by_head, 1);
    }

    /// The friend's 13 fps run on WiVRn (20261126T171653Z): a STAGE change with no pose every few frames, each
    /// applying 65 ms after its change time, with the heads 77 ms apart, so the last head is before the change time.
    /// The head walks 10 cm a frame and bobs 3 cm: nothing jumped, so nothing is corrected, and the rig stays put.
    /// A real jump at the same rate is still measured.
    #[test]
    fn at_a_low_frame_rate_a_change_the_head_did_not_jump_at_corrects_nothing() {
        const FRAME_NS: i64 = 77_000_000;
        let mut c = SpaceCorrection::new(RecentreYaw::Heading);
        let head = |i: i64| pose([0.0, 1.6 + if i % 2 == 0 { 0.03 } else { 0.0 }, -0.1 * i as f32], 2.0 * i as f64);
        for i in 0..120i64 {
            let at = HostTime(1_000_000_000 + i * FRAME_NS);
            if i % 3 == 1 {
                c.on_change(SpaceChange { change_time: HostTime(at.0 + FRAME_NS - 65_000_000), previous: None });
            }
            let a = c.frame(at, Some(head(i)));
            assert_eq!(a.yaw, 0.0, "frame {i}");
            assert!(!a.mark_hands, "frame {i}: the hands aren't marked");
        }
        assert_eq!(c.correction(), RigPose::IDENTITY, "no correction applied");
        assert_eq!(c.counters.by_head, 0);
        // The last of the 40 still waits for a jump.
        assert_eq!((c.counters.unmeasured, c.counters.unmeasured_still), (39, 39));
        // A recentre the runtime gives no pose for, at the same rate: the head jumps 2 m and 90°, and is measured.
        let at = HostTime(1_000_000_000 + 120 * FRAME_NS);
        c.on_change(SpaceChange { change_time: HostTime(at.0 - 65_000_000), previous: None });
        let head_new = compose(inverse(jump()), head(120));
        let a = c.frame(at, Some(head_new));
        assert_eq!(c.counters.by_head, 1);
        assert!((a.yaw.to_degrees() - 90.0).abs() < 1e-3);
        assert!(close(c.pose(head_new).position, head(120).position), "the head walks on as it did");
        // Measured from the head, the jump is level: a head that also rose 4 cm across it moves no floor.
        let mut c2 = SpaceCorrection::new(RecentreYaw::Heading);
        c2.frame(HostTime(-FRAME_NS), Some(head(0)));
        c2.frame(HostTime(0), Some(head(0)));
        c2.on_change(SpaceChange { change_time: HostTime(FRAME_NS - 65_000_000), previous: None });
        let risen = RigPose { position: add(head(0).position, [0.0, 0.04, 0.0]), ..head(0) };
        c2.frame(HostTime(FRAME_NS), Some(compose(inverse(jump()), risen)));
        assert_eq!(c2.counters.by_head, 1);
        assert_eq!(c2.correction().position[1], 0.0, "no vertical part: {:?}", c2.correction());
        // The floor itself moved, 80 cm at 13 fps: that part goes through, and the hands mark it.
        let mut c3 = SpaceCorrection::new(RecentreYaw::Heading);
        c3.frame(HostTime(-FRAME_NS), Some(head(0)));
        c3.frame(HostTime(0), Some(head(0)));
        c3.on_change(SpaceChange { change_time: HostTime(FRAME_NS - 65_000_000), previous: None });
        let lifted = RigPose { position: add(head(0).position, [0.0, 0.8, 0.0]), ..head(0) };
        assert!(c3.frame(HostTime(FRAME_NS), Some(lifted)).mark_hands);
    }

    #[test]
    fn keep_leaves_the_yaw_in_the_correction_and_undoes_the_jump_exactly() {
        let mut c = SpaceCorrection::new(RecentreYaw::Keep);
        let hand_old = pose([0.5, 1.1, -0.3], -10.0);
        c.frame(HostTime(100), Some(pose([0.0, 1.6, 0.0], 0.0)));
        c.on_change(SpaceChange { change_time: HostTime(100), previous: Some(jump()) });
        let a = c.frame(HostTime(110), None);
        let note = Some(ChangeNote { nth: 1, due_before_ns: 10, head_gap_ns: 0, measured: Measured::ByPose });
        assert_eq!(a, Applied { yaw: 0.0, mark_hands: false, note });
        let back = c.pose(compose(inverse(jump()), hand_old));
        assert!(close(back.position, hand_old.position));
        assert!((yaw_deg(back) - (-10.0)).abs() < 1e-2);
        assert!(close(c.vector([0.0, 0.0, -1.0]), [-1.0, 0.0, 0.0]), "velocities turn with it");
    }

    #[test]
    fn a_change_with_no_pose_and_no_head_is_counted_unmeasured_and_corrects_nothing() {
        let mut c = SpaceCorrection::default();
        c.on_change(SpaceChange { change_time: HostTime(0), previous: None });
        let a = c.frame(HostTime(10), None);
        assert!(a.mark_hands);
        assert_eq!(c.correction(), RigPose::IDENTITY);
        assert_eq!(c.counters.unmeasured, 1);
    }

    /// WiVRn's STAGE changes (no valid pose, a change time before both heads): with the head only moving, nothing is
    /// done; with the first head only just located, there is nothing to compare, and the hands are marked.
    #[test]
    fn an_unmeasured_change_marks_the_hands_only_without_a_head_to_compare() {
        let head = pose([0.3, 1.6, 0.2], 20.0);
        let walked = pose([0.32, 1.6, 0.2], 21.0); // 2 cm and 1° in a frame: motion
        let mut still = SpaceCorrection::default();
        for f in [-2, -1, 0, 1] {
            still.frame(HostTime(f * FRAME_90_NS), Some(head));
        }
        still.on_change(SpaceChange { change_time: HostTime(0), previous: None });
        // It waits for a jump, then counts as still.
        let mut a = still.frame(HostTime(2 * FRAME_90_NS), Some(walked));
        assert_eq!((a, still.counters), (Applied::default(), SpaceCounters::default()));
        for f in 3..=7 {
            a = still.frame(HostTime(f * FRAME_90_NS), Some(walked));
        }
        assert!(!a.mark_hands);
        let (due_before_ns, head_gap_ns) = (7 * FRAME_90_NS, FRAME_90_NS);
        assert_eq!(a.note, Some(ChangeNote { nth: 1, due_before_ns, head_gap_ns, measured: Measured::Still }));
        assert_eq!(still.counters, SpaceCounters { unmeasured: 1, unmeasured_still: 1, ..Default::default() });
        assert_eq!(still.correction(), RigPose::IDENTITY);

        let mut first = SpaceCorrection::default();
        first.on_change(SpaceChange { change_time: HostTime(0), previous: None });
        let b = first.frame(HostTime(FRAME_90_NS), Some(head));
        assert!(b.mark_hands);
        assert_eq!(b.note.map(|n| n.measured), Some(Measured::NoHead));
        assert_eq!((first.counters.unmeasured, first.counters.unmeasured_still), (1, 0));
    }

    #[test]
    fn a_jump_is_a_step_that_the_heads_motion_does_not_explain() {
        const F: i64 = FRAME_90_NS;
        // Heads as (frame, x in metres, yaw in degrees): whether the last one jumped.
        let jumped = |heads: &[(i64, f32, f64)]| {
            let mut c = SpaceCorrection::default();
            for &(f, x, yaw) in heads {
                c.see(HostTime(f * F), Some(pose([x, 1.6, 0.0], yaw)));
            }
            c.jumps.back().is_some_and(|j| j.at.0 == heads.last().unwrap().0 * F)
        };
        // From rest: 4 cm is motion, 7 cm a jump; 2° is motion, 5° a jump.
        assert!(!jumped(&[(0, 0.0, 0.0), (1, 0.0, 0.0), (2, 0.04, 0.0)]));
        assert!(jumped(&[(0, 0.0, 0.0), (1, 0.0, 0.0), (2, 0.07, 0.0)]));
        assert!(!jumped(&[(0, 0.0, 0.0), (1, 0.0, 0.0), (2, 0.0, 2.0)]));
        assert!(jumped(&[(0, 0.0, 0.0), (1, 0.0, 0.0), (2, 0.0, 5.0)]));
        // Turning at 6° a frame (540°/s): going on is motion, and so is stopping dead; 10° more is a jump.
        assert!(!jumped(&[(0, 0.0, 0.0), (1, 0.0, 2.5), (2, 0.0, 7.0), (3, 0.0, 13.0)]));
        assert!(!jumped(&[(0, 0.0, 0.0), (1, 0.0, 2.5), (2, 0.0, 7.0), (3, 0.0, 7.0)]));
        assert!(jumped(&[(0, 0.0, 0.0), (1, 0.0, 2.5), (2, 0.0, 7.0), (3, 0.0, 23.0)]));
        // Three frames apart (two missed): a head can do more in that time.
        assert!(!jumped(&[(0, 0.0, 0.0), (1, 0.0, 0.0), (4, 0.12, 8.0)]));
        assert!(jumped(&[(0, 0.0, 0.0), (1, 0.0, 0.0), (4, 0.2, 0.0)]));
        // Too old to compare.
        let mut c = SpaceCorrection::default();
        c.see(HostTime(0), Some(pose([0.0, 1.6, 0.0], 0.0)));
        c.see(HostTime(MAX_HEAD_GAP_NS + 1), Some(pose([2.0, 1.6, 0.0], 90.0)));
        assert!(c.jumps.is_empty() && c.alone == Some(HostTime(MAX_HEAD_GAP_NS + 1)));
    }

    #[test]
    fn a_measured_change_notes_how() {
        let mut c = SpaceCorrection::new(RecentreYaw::Keep);
        c.on_change(SpaceChange { change_time: HostTime(10), previous: Some(jump()) });
        let note = ChangeNote { nth: 1, due_before_ns: 5, head_gap_ns: 0, measured: Measured::ByPose };
        assert_eq!(c.frame(HostTime(15), None).note, Some(note));
        assert_eq!(c.frame(HostTime(25), None).note, None, "no change applied this frame");
    }

    #[test]
    fn two_changes_compose() {
        let mut c = SpaceCorrection::new(RecentreYaw::Keep);
        let p = pose([0.4, 1.0, 0.1], 5.0);
        c.on_change(SpaceChange { change_time: HostTime(10), previous: Some(jump()) });
        c.on_change(SpaceChange { change_time: HostTime(20), previous: Some(pose([-1.0, 0.0, 0.5], -30.0)) });
        c.frame(HostTime(15), None);
        let mid = compose(inverse(jump()), p);
        assert!(close(c.pose(mid).position, p.position), "only the first is due");
        c.frame(HostTime(25), None);
        let new = compose(inverse(pose([-1.0, 0.0, 0.5], -30.0)), mid);
        assert!(close(c.pose(new).position, p.position));
    }

    #[test]
    fn a_change_polled_late_is_measured_and_marked_and_one_after_a_long_gap_is_not_measured() {
        let head_old = pose([0.3, 1.6, 0.2], 20.0);
        let head_new = compose(inverse(jump()), head_old);
        // Switched during frame N's wait_frame, polled at N+1 (@chunks-reviewer's M1): the jump is one pair back.
        let f = FRAME_90_NS;
        let mut late = SpaceCorrection::default();
        late.frame(HostTime(-f), Some(head_old));
        late.frame(HostTime(0), Some(head_old));
        late.frame(HostTime(f), Some(head_new));
        late.on_change(SpaceChange { change_time: HostTime(f / 2), previous: None });
        let a = late.frame(HostTime(2 * f), Some(head_new));
        assert!(a.mark_hands, "one frame was shown jumped");
        assert_eq!(late.counters.by_head, 1);
        assert!(close(late.pose(head_new).position, head_old.position));
        // The headset was off for a second: the player may have walked.
        let mut stale = SpaceCorrection::default();
        stale.frame(HostTime(0), Some(head_old));
        let t = MAX_HEAD_GAP_NS + 10;
        stale.on_change(SpaceChange { change_time: HostTime(t), previous: None });
        assert!(stale.frame(HostTime(t + 1), Some(head_new)).mark_hands, "the head before is too old");
        assert_eq!(stale.correction(), RigPose::IDENTITY);
    }

    #[test]
    fn a_reading_located_before_the_change_time_keeps_the_old_correction() {
        let mut c = SpaceCorrection::new(RecentreYaw::Keep);
        c.on_change(SpaceChange { change_time: HostTime(500), previous: Some(jump()) });
        c.frame(HostTime(600), None);
        let hand = pose([0.5, 1.1, -0.3], 0.0);
        let read = |at: i64, p: RigPose| Reading {
            source: crate::seam::HandSource::Controller,
            at: HostTime(at),
            pose: Some(p),
            linear_velocity: None,
            angular_velocity: None,
            grip: None,
            curl: None,
            palm: false,
        };
        // Read at `now` (before the change time): still in the old space, so it passes as it was.
        assert_eq!(c.reading(read(450, hand)).pose, Some(hand));
        // At the display time, past it: in the new space, corrected back.
        let fixed = c.reading(read(600, compose(inverse(jump()), hand))).pose.unwrap();
        assert!(close(fixed.position, hand.position));
    }

    /// SteamVR on the user's PC (the logs of 11-26 to 11-28): 120 Hz, no pose with the change, the space switched at
    /// once, and the change applied about 46 ms after its change time, because heads are located at the display time.
    const STEAMVR_FRAME_NS: i64 = 8_333_333;
    const STEAMVR_LEAD_NS: i64 = 46_000_000;

    /// What the user's recording of 2026-11-28 shows at 464 s: the head all but still, and the view swung about 60°
    /// and moved aside between two frames.
    #[test]
    fn a_steamvr_recentre_is_measured_by_the_head_and_the_view_stays() {
        let jump = pose([1.2, 0.0, -0.7], 60.0);
        // How many frames after the switch the event is polled: 0 is the first frame in the new space, and before it
        // the event came first.
        for polled in -3..=5i64 {
            let mut c = SpaceCorrection::new(RecentreYaw::Heading);
            let head = |i: i64| pose([0.3, 1.6, 0.2], 20.0 + 0.1 * i as f64);
            let switched = 20i64;
            let (mut heading, mut marked) = (0.0, 0);
            for i in 0..40i64 {
                let at = HostTime(1_000_000_000 + i * STEAMVR_FRAME_NS);
                if i == switched + polled {
                    let first = 1_000_000_000 + switched.min(i) * STEAMVR_FRAME_NS;
                    c.on_change(SpaceChange { change_time: HostTime(first - STEAMVR_LEAD_NS), previous: None });
                }
                let raw = if i >= switched { compose(inverse(jump), head(i)) } else { head(i) };
                let a = c.frame(at, Some(raw));
                heading += a.yaw;
                marked += u32::from(a.mark_hands);
                if i < switched || i >= switched + polled {
                    let seen = world(&c, heading, raw, raw);
                    assert!(close(seen.position, head(i).position), "polled {polled}, frame {i}: {seen:?}");
                    let off = (yaw_deg(seen) - yaw_deg(head(i))).abs();
                    assert!(off < 0.05, "polled {polled}, frame {i}: turned {off} degrees");
                }
            }
            assert_eq!((c.counters.by_head, c.counters.unmeasured), (1, 0), "polled {polled}");
            // Shown before the event came: the hands mark the jump, and the correction that jumps back.
            assert_eq!(marked, if polled > 0 { 2 } else { 0 }, "polled {polled}");
        }
    }

    /// Fast but ordinary: the head shakes 60° each way at up to 500°/s while the player runs, with a no-pose change
    /// every third frame that applies 122 ms late, as WiVRn sent them on 2026-12-21. At 120 and 90 Hz, and at the
    /// 30 and 13 fps of a machine that falls behind, nothing is corrected or marked.
    #[test]
    fn a_fast_head_among_wivrns_changes_is_never_taken_for_a_recentre() {
        for frame_ns in [STEAMVR_FRAME_NS, FRAME_90_NS, 33_333_333, 77_000_000] {
            let mut c = SpaceCorrection::new(RecentreYaw::Heading);
            for i in 0..900i64 {
                let t = i as f64 * frame_ns as f64 * 1e-9;
                let x = (0.8 * (4.0 * t).sin()) as f32; // up to 3.2 m/s
                let at = HostTime(1_000_000_000 + i * frame_ns);
                if i % 3 == 1 {
                    c.on_change(SpaceChange { change_time: HostTime(at.0 - 122_000_000), previous: None });
                }
                let a = c.frame(at, Some(pose([x, 1.6, 0.0], 60.0 * (8.3 * t).sin())));
                assert!(a.yaw == 0.0 && (i < 20 || !a.mark_hands), "{frame_ns} ns, frame {i}: {a:?}");
            }
            assert_eq!((c.counters.by_head, c.correction()), (0, RigPose::IDENTITY), "{frame_ns} ns");
        }
    }

    /// The runtime locates no head for a few frames at the recentre: the change waits for it.
    #[test]
    fn a_change_waits_for_a_head_that_comes_back() {
        let mut c = SpaceCorrection::new(RecentreYaw::Heading);
        let head = pose([0.3, 1.6, 0.2], 20.0);
        let mut yaw = 0.0;
        for i in 0..20i64 {
            let at = HostTime(1_000_000_000 + i * STEAMVR_FRAME_NS);
            if i == 10 {
                c.on_change(SpaceChange { change_time: HostTime(at.0 - STEAMVR_LEAD_NS), previous: None });
            }
            let raw = match i {
                0..10 => Some(head),
                10..14 => None,
                _ => Some(compose(inverse(jump()), head)),
            };
            yaw += c.frame(at, raw).yaw;
        }
        assert_eq!((c.counters.by_head, c.counters.unmeasured), (1, 0));
        assert!((yaw.to_degrees() - 90.0).abs() < 0.01, "{yaw}");
        assert!(close(c.pose(compose(inverse(jump()), head)).position, head.position));
    }

    /// The event polled a frame after the jump, in a frame with no head: the correction turns about the last head, which
    /// is already in the new space, so the head is where it was when it comes back.
    #[test]
    fn a_change_that_applies_without_a_head_turns_about_the_last_one() {
        let head = pose([0.3, 1.6, 0.2], 20.0);
        let new = compose(inverse(jump()), head);
        for previous in [None, Some(jump())] {
            let mut c = SpaceCorrection::new(RecentreYaw::Heading);
            let t = |i: i64| HostTime(1_000_000_000 + i * STEAMVR_FRAME_NS);
            for i in 0..10 {
                c.frame(t(i), Some(head));
            }
            c.frame(t(10), Some(new));
            c.on_change(SpaceChange { change_time: HostTime(t(10).0 - STEAMVR_LEAD_NS), previous });
            let a = c.frame(t(11), None);
            assert!((a.yaw.to_degrees() - 90.0).abs() < 0.01, "{previous:?}: {a:?}");
            assert_eq!(c.frame(t(12), Some(new)).yaw, 0.0);
            let back = c.pose(new).position;
            assert!(close(back, head.position), "{previous:?}: {back:?}");
        }
    }

    /// The first head there is, timed exactly at the change: nothing says which space it is in, so the hands mark it.
    #[test]
    fn a_first_head_at_the_change_time_itself_is_no_head_to_compare() {
        let mut c = SpaceCorrection::default();
        c.on_change(SpaceChange { change_time: HostTime(500), previous: None });
        let a = c.frame(HostTime(500), Some(pose([0.3, 1.6, 0.2], 20.0)));
        assert!(a.mark_hands);
        assert_eq!(a.note.map(|n| n.measured), Some(Measured::NoHead));
    }

    /// An empty change runs out of time in the frame a change with its pose applies: the jump is corrected once, by the
    /// pose, and the log gets that change, by its own number. A jump from before both stays unannounced.
    #[test]
    fn a_corrected_change_is_the_one_noted_and_an_older_jump_is_counted() {
        let mut c = SpaceCorrection::new(RecentreYaw::Keep);
        let head = pose([0.3, 1.6, 0.2], 20.0);
        let glitch = compose(inverse(jump()), head);
        let new = compose(inverse(jump()), glitch);
        let t = |i: i64| HostTime(1_000_000_000 + i * STEAMVR_FRAME_NS);
        let mut noted = Vec::new();
        for i in 0..40i64 {
            match i {
                20 => c.on_change(SpaceChange { change_time: t(20), previous: None }),
                27 => c.on_change(SpaceChange { change_time: t(27), previous: Some(jump()) }),
                _ => {}
            }
            let raw = match i {
                0..10 => head,
                10..27 => glitch,
                _ => new,
            };
            noted.extend(c.frame(t(i), Some(raw)).note);
        }
        assert_eq!(noted.iter().map(|n| (n.nth, n.measured)).collect::<Vec<_>>(), [(2, Measured::ByPose)]);
        let k = c.counters;
        assert_eq!((k.by_pose, k.by_head, k.unmeasured_still, k.jumps_unannounced), (1, 0, 1, 1));
        assert!(close(c.pose(new).position, glitch.position), "corrected once");
    }

    /// Two changes 41 ms apart, as SteamVR sent them, with one jump: it is corrected once.
    #[test]
    fn one_jump_is_corrected_once_however_many_changes_announce_it() {
        let mut c = SpaceCorrection::new(RecentreYaw::Heading);
        let head = pose([0.3, 1.6, 0.2], 20.0);
        let new = compose(inverse(jump()), head);
        for i in 0..30i64 {
            let at = HostTime(1_000_000_000 + i * STEAMVR_FRAME_NS);
            if i == 10 || i == 12 || i == 15 {
                c.on_change(SpaceChange { change_time: HostTime(at.0 - STEAMVR_LEAD_NS), previous: None });
            }
            c.frame(at, Some(if i >= 10 { new } else { head }));
        }
        assert_eq!((c.counters.by_head, c.counters.unmeasured, c.counters.unmeasured_still), (1, 2, 2));
        assert!(close(c.pose(new).position, head.position));
    }
}
