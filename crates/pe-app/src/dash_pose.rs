//! The dash's pose for others (app.md 4.1c;
//! @ticket:primordial-engine/m2-dash-restyle-style-options-first-bare-minimum).
//! The user's pick D gives other players "a blank outline" of an open dash: they see that a player is in their dash
//! and where it stands, and nothing of what they do in it.
//!
//! - **What goes out:** only where the dash stands in the world ([`DashPose`]: the gnomon's foot, its heading, and the
//!   VR or window arrangement), or that it closed. No section, page, hover or press, so nothing of what its owner
//!   does shows. While its owner types in VR also where the in-game keyboard stands ([`BoardPose`]): others see that
//!   they type, never a key or a letter. The world place, not one relative to the head: an open dash stays put while its owner looks around,
//!   so a place that turned with the head would swing between messages (@fable-reviewer). It tells others nothing
//!   they can't already work out from the player's head.
//! - **How:** on the transport's Pose lane (transport.md 3.4: one superseding slot per peer), display-only, never the
//!   simulation: nothing agreed depends on it, so no machine decides anything for another (no authority). A kit that
//!   predates it counts a Pose-lane message as unrouted and drops it (sim.rs's message loop), so it doesn't break the
//!   wire.
//! - **When:** each [`SEND_EVERY`] while the dash is open, at once when it opens or closes, and a closed one for
//!   [`CLOSED_FOR`] after it closes, since the lane may lose a message. A receiver forgets a dash it hasn't heard of
//!   for [`FORGET_AFTER`], so a lost close or a dropped player leaves no outline behind.
//! - **What a receiver draws** (crate::menu's `outlines`): the outline at the place sent, at the scale this machine
//!   shows for that player, never a size the message claims (every player is at scale 1 today, pe-replica's
//!   players.rs), only for a player it shows, and only within [`MAX_FROM_PLAYER`] of their head or a hand as it shows
//!   them. So a modified client can't stand a huge outline, or one far from itself, in anyone's view, nor can a peer
//!   that is linked but was never admitted.
//!
//! Times are this machine's host clock ([`HostTime`]); nothing compares them across machines.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use pe_render::pose::WorldPose;
use pe_seams::{HostTime, MemberKey, Pos};

/// Where an open dash stands, as its owner places it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DashPose {
    /// The gnomon's foot (pe-render's `Gnomon::anchor`).
    pub at: Pos,
    /// Its heading: radians about +Y from facing -Z (the anchor's level turn).
    pub yaw: f32,
    /// The window's flat arrangement rather than the headset's.
    pub window: bool,
    /// The in-game keyboard, while a text field is typed with it.
    pub board: Option<BoardPose>,
}

/// Where the in-game keyboard stands: its sides are always level, so two angles say how it is turned.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoardPose {
    /// Its middle.
    pub at: Pos,
    /// Radians about +Y from facing +Z, then about its own +X.
    pub yaw: f32,
    pub pitch: f32,
}

impl BoardPose {
    pub fn of(pose: &WorldPose) -> BoardPose {
        let face = pose.rot * glam::DVec3::Z;
        BoardPose { at: pose.pos, yaw: face.x.atan2(face.z) as f32, pitch: (-face.y).clamp(-1.0, 1.0).asin() as f32 }
    }

    pub fn pose(&self) -> WorldPose {
        let (yaw, pitch) = (f64::from(self.yaw), f64::from(self.pitch));
        WorldPose { pos: self.at, rot: glam::DQuat::from_rotation_y(yaw) * glam::DQuat::from_rotation_x(pitch) }
    }
}

/// The message's first byte: no other Pose-lane message uses it.
const TAG: u8 = 0xD5;
/// The encoding's version: a receiver drops a version it doesn't know.
const VERSION: u8 = 1;
const OPEN: u8 = 1;
const WINDOW: u8 = 2;
const BOARD: u8 = 4;

/// The farthest from its owner's head or a hand, as a receiver shows them, that it draws a dash, in metres at scale 1
/// (crate::menu's `OTHERS_SCALE`; it follows the player's shown scale once rigs get one): an honest dash stands under
/// a metre ahead at opening. A physical step can leave the dash behind. Suppress remote outlines outside
/// this reach even for a large playspace. The pose and the owner's body can arrive with different delays.
pub const MAX_FROM_PLAYER: f64 = 3.0;

/// How often an open dash's pose goes out.
pub const SEND_EVERY: i64 = 100_000_000;
/// How long a closed dash keeps saying so.
pub const CLOSED_FOR: i64 = 1_000_000_000;
/// How long a receiver keeps a dash it hasn't heard of.
pub const FORGET_AFTER: i64 = 1_000_000_000;

impl DashPose {
    /// The Pose-lane message for `pose`, `None` saying the dash closed: the tag, the version, the flags, then for an
    /// open dash the place's canonical encoding (pe-core's `Pos::encode`) and the heading as a little-endian f32, and
    /// for a keyboard its place and its two angles in the same way. Players of one session run the same build (the
    /// hello's build id), so every one of them reads it.
    pub fn encode(pose: Option<&DashPose>) -> Vec<u8> {
        let Some(p) = pose else { return vec![TAG, VERSION, 0] };
        let flags = OPEN | if p.window { WINDOW } else { 0 } | if p.board.is_some() { BOARD } else { 0 };
        let mut b = vec![TAG, VERSION, flags];
        p.at.encode(&mut b);
        b.extend_from_slice(&p.yaw.to_le_bytes());
        if let Some(k) = &p.board {
            k.at.encode(&mut b);
            b.extend_from_slice(&k.yaw.to_le_bytes());
            b.extend_from_slice(&k.pitch.to_le_bytes());
        }
        b
    }

    /// A Pose-lane message: `None` if it isn't a dash pose this version reads; `Some(None)` for a closed dash.
    pub fn decode(b: &[u8]) -> Option<Option<DashPose>> {
        let (&[TAG, VERSION, flags], rest) = b.split_first_chunk::<3>()? else { return None };
        if flags & OPEN == 0 {
            return rest.is_empty().then_some(None);
        }
        let mut rest = rest;
        let (at, yaw) = (place(&mut rest)?, angle(&mut rest)?);
        let board = if flags & BOARD != 0 {
            Some(BoardPose { at: place(&mut rest)?, yaw: angle(&mut rest)?, pitch: angle(&mut rest)? })
        } else {
            None
        };
        rest.is_empty().then_some(Some(DashPose { at, yaw, window: flags & WINDOW != 0, board }))
    }
}

/// Takes a place off the front of `rest`.
fn place(rest: &mut &[u8]) -> Option<Pos> {
    let (at, n) = Pos::decode(rest).ok()?;
    *rest = rest.get(n..)?;
    Some(at)
}

/// Takes an angle off the front of `rest`: finite and within a turn.
fn angle(rest: &mut &[u8]) -> Option<f32> {
    let (a, left) = rest.split_first_chunk::<4>()?;
    *rest = left;
    let a = f32::from_le_bytes(*a);
    (a.is_finite() && a.abs() <= 2.0 * std::f32::consts::PI).then_some(a)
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
        DashPose {
            at: Pos::ORIGIN.checked_add(pe_seams::Offset([1.0, 1.1, -0.6])).unwrap(),
            yaw: 0.3,
            window: false,
            board: None,
        }
    }

    fn typing() -> DashPose {
        let at = Pos::ORIGIN.checked_add(pe_seams::Offset([1.0, 0.95, -0.4])).unwrap();
        DashPose { board: Some(BoardPose { at, yaw: 0.2, pitch: -0.7 }), ..pose() }
    }

    #[test]
    fn a_dash_pose_reads_back_and_nonsense_is_dropped() {
        let far = Pos::ORIGIN.checked_add(pe_seams::Offset([-5.0e6, 2.0, 7.5e5])).unwrap();
        for p in [pose(), DashPose { at: far, yaw: -3.0, window: true, board: None }, typing()] {
            assert_eq!(DashPose::decode(&DashPose::encode(Some(&p))), Some(Some(p)));
        }
        assert_eq!(DashPose::decode(&DashPose::encode(None)), Some(None));
        let open = DashPose::encode(Some(&pose()));
        let n = open.len();
        let mut nan = open.clone();
        nan[n - 4..].copy_from_slice(&f32::NAN.to_le_bytes());
        let mut spun = open.clone();
        spun[n - 4..].copy_from_slice(&100.0f32.to_le_bytes());
        let mut newer = open.clone();
        newer[1] = VERSION + 1;
        let mut longer = open.clone();
        longer.push(0);
        let mut bad_place = open.clone();
        bad_place[3] = 0x80; // a non-minimal varint
        let short = &open[..n - 1];
        let board = DashPose::encode(Some(&typing()));
        let mut spun_board = board.clone();
        let at = board.len() - 4;
        spun_board[at..].copy_from_slice(&100.0f32.to_le_bytes());
        let mut none = open.clone();
        none[2] |= BOARD;
        for bad in [&board[..at], &spun_board, &none] {
            assert_eq!(DashPose::decode(bad), None, "{bad:?}");
        }
        for bad in [&nan[..], &spun, &newer, &longer, &bad_place, short, &[TAG, VERSION, 0, 0], &[0x00, 1, 2], &[]] {
            assert_eq!(DashPose::decode(bad), None, "{bad:?}");
        }
    }

    /// Two angles carry the keyboard's turn, wherever a handle left it.
    #[test]
    fn a_keyboard_s_turn_survives_its_two_angles() {
        let anchor = WorldPose { pos: pose().at, rot: glam::DQuat::from_rotation_y(2.5) };
        for lean in [0.0, 0.9, -0.8] {
            let mut p = pe_render::keyboard::below(&anchor, 1.0);
            p = p.with_rot(p.rot * glam::DQuat::from_rotation_x(lean));
            let back = BoardPose::of(&p).pose();
            assert!(back.pos == p.pos && back.rot.dot(p.rot).abs() > 1.0 - 1e-9, "{lean}: {back:?} {p:?}");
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
