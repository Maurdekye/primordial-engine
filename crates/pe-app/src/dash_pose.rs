//! The dash's pose for others (app.md 4.1c;
//! @ticket:primordial-engine/m2-dash-restyle-style-options-first-bare-minimum).
//! The user's pick D gives other players "a blank outline" of an open dash: they see that a player is in their dash
//! and where it stands, and nothing of what they do in it.
//!
//! - **What goes out:** only where the dash stands against its player's head ([`DashPose`]: the gnomon's foot in the
//!   head's level frame, the player's scale, and the VR or window arrangement), or that it closed. No section, page,
//!   hover or press, so nothing of what its owner does shows.
//! - **How:** on the transport's Pose lane (transport.md 3.4: one superseding slot per peer), display-only, never the
//!   simulation: nothing agreed depends on it, so no machine decides anything for another (no authority). A kit that
//!   predates it counts a Pose-lane message as unrouted and drops it (sim.rs's message loop), so it doesn't break the
//!   wire.
//! - **When:** each [`SEND_EVERY`] while the dash is open, at once when it opens or closes, and a closed one for
//!   [`CLOSED_FOR`] after it closes, since the lane may lose a message. A receiver forgets a dash it hasn't heard of
//!   for [`FORGET_AFTER`], so a lost close or a dropped player leaves no outline behind.
//! - **Where it's drawn:** each receiver composes the pose with the head it shows of that player (the menu's frame),
//!   so the outline stays on the player as this machine sees them, whatever the delay.
//!
//! Times are this machine's host clock ([`HostTime`]); nothing compares them across machines.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use pe_seams::{HostTime, MemberKey};

/// Where an open dash stands, as its owner places it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DashPose {
    /// The gnomon's foot from the head, in the head's level frame, per unit of scale (pe-render's
    /// `Gnomon::rel_of`/`anchor_at`).
    pub rel: [f32; 3],
    /// The owner's scale.
    pub scale: f32,
    /// The window's flat arrangement rather than the headset's.
    pub window: bool,
}

/// The message's first byte: no other Pose-lane message uses it.
const TAG: u8 = 0xD5;
/// The encoding's version: a receiver drops a version it doesn't know.
const VERSION: u8 = 1;
const OPEN: u8 = 1;
const WINDOW: u8 = 2;
/// The farthest a dash stands from its head, per unit of scale, that a receiver draws (a dragged dash stays within
/// arm's reach; this only refuses nonsense).
const MAX_REL: f32 = 4.0;
/// The scales a receiver draws (pe-app's own range is far inside it).
const SCALES: std::ops::RangeInclusive<f32> = 0.001..=1000.0;

/// How often an open dash's pose goes out.
pub const SEND_EVERY: i64 = 100_000_000;
/// How long a closed dash keeps saying so.
pub const CLOSED_FOR: i64 = 1_000_000_000;
/// How long a receiver keeps a dash it hasn't heard of.
pub const FORGET_AFTER: i64 = 1_000_000_000;

impl DashPose {
    /// The Pose-lane message for `pose`, `None` saying the dash closed.
    pub fn encode(pose: Option<&DashPose>) -> Vec<u8> {
        let Some(p) = pose else { return vec![TAG, VERSION, 0] };
        let mut b = vec![TAG, VERSION, OPEN | if p.window { WINDOW } else { 0 }];
        for v in p.rel.iter().chain([&p.scale]) {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b
    }

    /// A Pose-lane message: `None` if it isn't a dash pose this version reads; `Some(None)` for a closed dash.
    pub fn decode(b: &[u8]) -> Option<Option<DashPose>> {
        let (&[TAG, VERSION, flags], rest) = b.split_first_chunk::<3>()? else { return None };
        if flags & OPEN == 0 {
            return rest.is_empty().then_some(None);
        }
        let f: [u8; 16] = rest.try_into().ok()?;
        let at = |i: usize| f32::from_le_bytes([f[i * 4], f[i * 4 + 1], f[i * 4 + 2], f[i * 4 + 3]]);
        let p = DashPose { rel: [at(0), at(1), at(2)], scale: at(3), window: flags & WINDOW != 0 };
        let ok = p.rel.iter().all(|v| v.is_finite() && v.abs() <= MAX_REL) && SCALES.contains(&p.scale);
        ok.then_some(Some(p))
    }
}

#[derive(Default)]
struct Inner {
    /// This player's dash, as the menu last set it.
    mine: Option<DashPose>,
    /// When it last opened or closed.
    flipped: Option<HostTime>,
    /// When it last went out, and whether that said open.
    sent: Option<(HostTime, bool)>,
    /// The other players' open dashes, with when each was last heard of.
    theirs: BTreeMap<MemberKey, (DashPose, HostTime)>,
}

/// What the menu and the simulation share: the menu sets this player's dash and reads the others', the simulation
/// sends and receives them. One per process; each session starts it over ([`DashPoses::clear`]).
#[derive(Clone, Default)]
pub struct DashPoses(Arc<Mutex<Inner>>);

impl DashPoses {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// This player's dash now: `None` while it's closed.
    pub fn set_mine(&self, pose: Option<DashPose>, now: HostTime) {
        let mut s = self.lock();
        if s.mine.is_some() != pose.is_some() {
            s.flipped = Some(now);
        }
        s.mine = pose;
    }

    /// The message to send every other player now, if one is due.
    pub fn due(&self, now: HostTime) -> Option<Vec<u8>> {
        let mut s = self.lock();
        let open = s.mine.is_some();
        let since = |t: Option<HostTime>| t.map_or(i64::MAX, |t| now.0.saturating_sub(t.0));
        let due = match s.sent {
            None => open,
            Some((_, was)) if was != open => true,
            Some((at, _)) => since(Some(at)) >= SEND_EVERY && (open || since(s.flipped) < CLOSED_FOR),
        };
        if !due {
            return None;
        }
        s.sent = Some((now, open));
        Some(DashPose::encode(s.mine.as_ref()))
    }

    /// A Pose-lane message from `from`: false if it isn't a dash pose (another Pose-lane message, or a newer version).
    pub fn receive(&self, from: MemberKey, bytes: &[u8], now: HostTime) -> bool {
        let Some(pose) = DashPose::decode(bytes) else { return false };
        let mut s = self.lock();
        match pose {
            Some(p) => s.theirs.insert(from, (p, now)),
            None => s.theirs.remove(&from),
        };
        true
    }

    /// The other players' open dashes, in key order, forgetting those not heard of for [`FORGET_AFTER`].
    pub fn theirs(&self, now: HostTime) -> Vec<(MemberKey, DashPose)> {
        let mut s = self.lock();
        s.theirs.retain(|_, (_, at)| now.0.saturating_sub(at.0) < FORGET_AFTER);
        s.theirs.iter().map(|(k, (p, _))| (*k, *p)).collect()
    }

    /// A new session: no one's dash, this player's included, carries over; one still open goes out again.
    pub fn clear(&self) {
        let mut s = self.lock();
        s.theirs.clear();
        s.sent = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;

    fn pose() -> DashPose {
        DashPose { rel: [0.0, -0.5, -0.6], scale: 1.0, window: false }
    }

    #[test]
    fn a_dash_pose_reads_back_and_nonsense_is_dropped() {
        for p in [pose(), DashPose { rel: [0.1, -0.02, -0.85], scale: 2.5, window: true }] {
            assert_eq!(DashPose::decode(&DashPose::encode(Some(&p))), Some(Some(p)));
        }
        assert_eq!(DashPose::decode(&DashPose::encode(None)), Some(None));
        let mut far = DashPose::encode(Some(&pose()));
        far[3..7].copy_from_slice(&50.0f32.to_le_bytes());
        let mut nan = DashPose::encode(Some(&pose()));
        nan[15..19].copy_from_slice(&f32::NAN.to_le_bytes());
        let mut newer = DashPose::encode(Some(&pose()));
        newer[1] = VERSION + 1;
        let short = &DashPose::encode(Some(&pose()))[..10];
        for bad in [&far[..], &nan, &newer, short, &[TAG, VERSION, 0, 0], &[0x00, 1, 2], &[]] {
            assert_eq!(DashPose::decode(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn an_open_dash_goes_out_every_100_ms_and_a_closed_one_for_a_second() {
        let d = DashPoses::default();
        let t = |ms: i64| HostTime(ms * MS);
        assert_eq!(d.due(t(0)), None, "never opened: nothing to say");
        d.set_mine(Some(pose()), t(5));
        assert_eq!(d.due(t(5)), Some(DashPose::encode(Some(&pose()))), "at once when it opens");
        assert_eq!(d.due(t(50)), None);
        assert!(d.due(t(105)).is_some());
        d.set_mine(None, t(130));
        assert_eq!(d.due(t(131)), Some(DashPose::encode(None)), "at once when it closes");
        assert_eq!(d.due(t(200)), None);
        assert_eq!(d.due(t(240)), Some(DashPose::encode(None)), "repeated, since the lane may lose it");
        assert!(d.due(t(1_129)).is_some());
        assert_eq!(d.due(t(1_300)), None, "quiet a second after it closed");
        d.set_mine(Some(pose()), t(2_000));
        d.clear();
        assert!(d.due(t(2_001)).is_some(), "a new session hears of a dash still open");
    }

    #[test]
    fn a_receiver_keeps_an_open_dash_until_it_closes_or_goes_unheard_for_a_second() {
        let d = DashPoses::default();
        let (a, b) = (MemberKey([2; 32]), MemberKey([3; 32]));
        let t = |ms: i64| HostTime(ms * MS);
        let open = DashPose::encode(Some(&pose()));
        assert!(d.receive(b, &open, t(0)) && d.receive(a, &open, t(10)));
        assert!(!d.receive(a, &[9, 9, 9], t(10)), "another Pose-lane message isn't a dash's");
        assert_eq!(d.theirs(t(20)), vec![(a, pose()), (b, pose())], "in key order");
        assert!(d.receive(a, &DashPose::encode(None), t(30)));
        assert_eq!(d.theirs(t(40)), vec![(b, pose())], "a closed dash goes at once");
        assert_eq!(d.theirs(t(1_000)), vec![], "an unheard one after a second");
        d.receive(a, &open, t(1_100));
        d.clear();
        assert_eq!(d.theirs(t(1_101)), vec![], "a new session starts with no one's");
    }
}
