//! Seam S4, transport: lanes and delivery (transport.md 3, 4.4, 5.7; @shader-lang's shape).
//!
//! - pe-agree, pe-diverge and pe-world give pe-net opaque bytes and never see QUIC. pe-net never decodes a payload.
//! - **No order** between messages on any lane; receivers order by what the bytes say. **Once:** duplicates are
//!   dropped. **Per link:** one connection, one budget, one set of queues per peer.
//! - A link that goes down drops what is queued for it, and the caller gets [`NetEvent::LinkDown`]. pe-net only
//!   reports a slow link; it removes and demotes nobody.
//! - **The frame clock** ([`FrameClock`]) is pe-net's: a small model the simulation thread reads without crossing a
//!   thread (transport.md 5.7). Sans-IO cores get it as an argument.
//!
//! **Provisional in v0:** [`LinkStats`]' fields and [`NetEvent`]'s join request (its hello and welcome types are
//! pe-net's until WS-app and WS-gov need them at a seam).

use bytes::Bytes;

use crate::ids::{Frame, MemberKey};
use crate::time::HostTime;

/// A peer on the network: its Ed25519 public key, which is the member's signing key (transport.md 2.2).
pub type PeerId = MemberKey;

/// The five lanes, in priority order (transport.md 3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Lane {
    /// pe-agree's messages: proposals, votes, cuts, joins and leaves. Reliable, each once, any order.
    Protocol = 0,
    /// Signed entries: inputs, hand entries, edits, governance. Reliable, each once, any order.
    Action = 1,
    /// Display-only poses that are not entries. Newest only: an unsent pose is superseded, never queued.
    Pose = 2,
    /// pe-diverge's four repair messages. Reliable, each once, any order.
    Repair = 3,
    /// Blobs fetched by hash; state for a newcomer. Reliable, lowest priority.
    Bulk = 4,
}

impl Lane {
    pub const ALL: [Lane; 5] = [Lane::Protocol, Lane::Action, Lane::Pose, Lane::Repair, Lane::Bulk];
}

/// A delivered message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Received {
    pub from: PeerId,
    pub lane: Lane,
    pub bytes: Bytes,
    /// When it arrived, on this machine's clock.
    pub at: HostTime,
}

/// A link's state (transport.md 6.5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LinkState {
    #[default]
    Connecting,
    /// The handshake is confirmed.
    Confirmed,
    Welcomed,
    Up,
    /// Nothing heard for `T_degraded`.
    Degraded,
    Down,
}

/// Per peer: what pe-net knows of the link (transport.md 4.4).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LinkStats {
    pub state: LinkState,
    /// Smoothed round-trip time, in nanoseconds.
    pub srtt_ns: u64,
    pub min_rtt_ns: u64,
    /// The rate budget, in bytes per second.
    pub budget_bps: u64,
    /// The fraction of packets lost, 0 to 1.
    pub loss: f32,
    /// Bytes queued per lane, in [`Lane`] order.
    pub queued: [u64; 5],
    /// The age of the oldest unacknowledged Protocol and Action messages, in nanoseconds.
    pub oldest_unacked_ns: [u64; 2],
    /// Repair-lane bytes read from the peer on this connection so far, those of a message not yet whole among them: a
    /// large reply arrives as one message, and this says it is on its way. Counts from 0 again on a new connection.
    pub repair_in: u64,
    /// Repair-lane bytes that have left this machine's queues for the peer on this connection so far. At most a send
    /// window of them is unacknowledged, so on a slow link this rises as the peer gets them.
    pub repair_out: u64,
    /// Repair-lane bytes given for the peer, by message, that it hasn't acknowledged whole yet.
    pub repair_owed: u64,
    /// The same of the Action lane, of its large messages alone: the answers with what the peer missed. A live action is
    /// small and counts in none of it.
    pub answers_owed: u64,
    /// The same of the Protocol lane, of all its messages, large and small.
    pub protocol_owed: u64,
    /// Every byte this connection has taken in and sent so far, with what the line adds to the messages: repeats,
    /// encryption, acknowledgements. Counts from 0 again on a new connection.
    pub line_in: u64,
    pub line_out: u64,
}

/// What pe-net reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetEvent {
    LinkUp {
        peer: PeerId,
    },
    LinkDegraded {
        peer: PeerId,
    },
    /// The link went down, whichever side ended it; what was queued for it is dropped. Every link that came up ends in one,
    /// unless another connection to the peer takes its place.
    LinkDown {
        peer: PeerId,
    },
    /// The oldest unacknowledged Action message is older than `T_saturated`.
    LinkSaturated {
        peer: PeerId,
    },
    /// Saturation cleared.
    LinkOk {
        peer: PeerId,
    },
    /// A connecting peer asks to be admitted; the app decides from the agreed governance (transport.md 6.3). The
    /// hello's bytes are pe-net's. `from` is the connection's remote address, which the handshake validated (QUIC
    /// address validation), so the app can judge a join by address by where it comes from (transport.md 6.8; M2's
    /// visibility); `None` from a transport with no addresses.
    JoinRequest {
        peer: PeerId,
        hello: Bytes,
        from: Option<std::net::SocketAddr>,
        /// (M3 A8, 1i) Whether it comes from the game of that member's this machine knows.
        game: PeerGame,
    },
    /// A local queue was full: a local fault, reported, never a stall.
    QueueFull {
        lane: Lane,
    },
}

/// (M3 A8, 1i) Which game of a member's a connection comes from: its hello's session tag against the one of the game this
/// machine knows as the member's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerGame {
    /// The same game: its link dropped and it is back. So is one that names no tag.
    Same,
    /// Another game of the same player's: the old one closed, or both run.
    Other,
    /// This machine never had a link to a game of that member's, or the peer is no member.
    Unknown,
}

/// S4. pe-net implements it over QUIC; the harness over its in-process network.
pub trait Transport {
    /// Never blocks. What each lane promises is in [`Lane`].
    fn send(&mut self, to: PeerId, lane: Lane, bytes: Bytes);
    fn poll(&mut self) -> Option<Received>;
    fn link(&self, peer: PeerId) -> LinkStats;
    /// Drain the events since the last call.
    fn events(&mut self) -> Vec<NetEvent>;
}

/// The session's frame clock: pe-net's clock model (transport.md 5.1, 5.7), steered gradually and published for
/// lock-free reads. The harness gives its own, driven by each node's local clock with an offset and a drift.
pub trait FrameClock: Send + Sync {
    /// The world's simulation rate, in frames per second: always a valid [`crate::SimRate`] (30 to 120 Hz, 60 by
    /// default). Fixed for the session in M1, and independent of the display rate.
    fn rate_hz(&self) -> u32;
    /// The session frame at this machine's host time; `None` before frame 0 (the clock is converging).
    fn frame_at(&self, now: HostTime) -> Option<Frame>;
    /// The host time at which `frame` starts on this machine.
    fn host_time_of(&self, frame: Frame) -> HostTime;
}
