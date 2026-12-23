//! The lanes of one link (transport.md 3), sans-IO: what goes into each datagram and stream, what is delivered.
//!
//! - **Protocol and Action:** numbered per lane; sent once in a datagram, a small one riding in the next `r - 1`
//!   datagrams too; retransmitted after an RTO with backoff; acknowledged by QUIC-style ranges; delivered once,
//!   in any order (3.3). A message over half a datagram goes on its own stream instead.
//! - **Pose:** one slot; a new pose replaces an unsent one; never repeated; an older arrival is dropped (3.4).
//! - **Repair and Bulk:** one stream per message, in that priority (3.5).
//! - **Control records** ride in datagrams: the clock's samples (5.2).
//!
//! Nothing a peer sends can panic this module: a bad datagram is a [`FrameError`].

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use bytes::Bytes;
use pe_seams::{HostTime, Lane};

/// transport.md 10.
#[derive(Clone, Debug)]
pub struct LaneParams {
    /// `T_ack`: longest wait before an acknowledgement-only datagram.
    pub t_ack: Duration,
    /// `N_ack_ranges`: acknowledgement ranges per lane in one datagram.
    pub n_ack_ranges: usize,
    /// `r`: datagrams a small message rides in, the first send included.
    pub r: u8,
    /// `L_redundant`: the largest message that gets redundancy.
    pub l_redundant: usize,
    /// `T_rto_min`: floor of the retransmission timeout's variance term.
    pub t_rto_min: Duration,
    /// `L_msg`: the largest Protocol or Action message.
    pub l_msg: usize,
    /// `L_bulk`: the largest Repair or Bulk message.
    pub l_bulk: usize,
}

impl Default for LaneParams {
    fn default() -> Self {
        Self {
            t_ack: Duration::from_millis(10),
            n_ack_ranges: 32,
            r: 2,
            l_redundant: 128,
            t_rto_min: Duration::from_millis(20),
            l_msg: 2 << 20,
            l_bulk: 64 << 20,
        }
    }
}

/// 2 since the voice lane (AV1): both sides run one build, so a version-1 peer is refused like any other.
const VERSION: u8 = 2;
/// Item kinds in a datagram: the lanes by their number, then control records.
const K_PROTOCOL: u8 = 0;
const K_ACTION: u8 = 1;
const K_POSE: u8 = 2;
/// The voice lane (AV1; voice-design.md 3): pe-net's own, not one of seam S4's lanes, so voice never reaches the
/// simulation's `Transport`. Datagrams only, each packet sent once, never acknowledged or repeated.
const K_VOICE: u8 = 5;
/// The largest voice packet pe-net carries (pe-voice's is 1,286 bytes).
pub const L_VOICE: usize = 1_300;
/// Voice packets queued per link: the oldest is dropped past this (voice-design.md 3).
pub const N_VOICE: usize = 4;
/// A voice packet older than this when its turn comes is dropped: late voice is worthless.
pub const T_VOICE_AGE: Duration = Duration::from_millis(60);
/// The smallest voice packet: pe-voice's version and tag bytes, a 1-byte frame index and 1 Opus byte. A shorter item
/// is a framing fault, as is a datagram with more than `N_VOICE` voice items (this build never sends either), so a
/// peer can't flood the voice end with near-empty items (@shader-lang's Medium 2 on 530aa35f).
pub const L_VOICE_MIN: usize = 4;
/// Voice received per link: one packet per `T_VOICE_IN` on average, with bursts up to `T_VOICE_BURST` ahead (a
/// GCRA bucket). Past it a packet is dropped and counted, so no one link takes the voice end's shared queues from the
/// others. A talker sends one per 20 ms; this allows two.
pub const T_VOICE_IN: Duration = Duration::from_millis(10);
pub const T_VOICE_BURST: Duration = Duration::from_millis(250);
const K_CLOCK_PING: u8 = 0x10;
const K_CLOCK_PONG: u8 = 0x11;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameError {
    Truncated,
    BadVersion(u8),
    BadKind(u8),
    TooLong,
    BadAck,
    /// A varint in a longer form than its value needs: every message has one encoding (found by fuzzing).
    NonMinimal,
    /// A voice item under `L_VOICE_MIN`, or more than `N_VOICE` of them in one datagram.
    BadVoice,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendError {
    /// Larger than `L_msg` (Protocol, Action, Pose) or `L_bulk` (Repair, Bulk).
    TooLarge { lane: Lane, len: usize },
    /// A voice packet over `L_VOICE`, or too large for one datagram.
    VoiceTooLarge { len: usize },
}

/// A clock exchange (transport.md 5.2): `Ping { t1 }` out, `Pong { t1, t2, t3 }` back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    ClockPing { t1: i64 },
    ClockPong { t1: i64, t2: i64, t3: i64 },
}

/// What one datagram delivered.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Incoming {
    pub messages: Vec<(Lane, Bytes)>,
    pub control: Vec<Control>,
    /// Voice packets, for the voice end only (never the simulation's queue).
    pub voice: Vec<Bytes>,
}

// QUIC variable-length integers (RFC 9000 16), up to 2^62 - 1.
pub(crate) fn put_varint(out: &mut Vec<u8>, v: u64) {
    if v < 1 << 6 {
        out.push(v as u8);
    } else if v < 1 << 14 {
        out.extend_from_slice(&((v as u16) | 0x4000).to_be_bytes());
    } else if v < 1 << 30 {
        out.extend_from_slice(&((v as u32) | 0x8000_0000).to_be_bytes());
    } else {
        out.extend_from_slice(&((v & 0x3fff_ffff_ffff_ffff) | 0xc000_0000_0000_0000).to_be_bytes());
    }
}

fn varint_len(v: u64) -> usize {
    match v {
        0..0x40 => 1,
        0x40..0x4000 => 2,
        0x4000..0x4000_0000 => 4,
        _ => 8,
    }
}

pub(crate) struct Reader<'a>(pub(crate) &'a [u8]);

impl Reader<'_> {
    pub(crate) fn u8(&mut self) -> Result<u8, FrameError> {
        let (&b, rest) = self.0.split_first().ok_or(FrameError::Truncated)?;
        self.0 = rest;
        Ok(b)
    }

    pub(crate) fn bytes(&mut self, n: usize) -> Result<&[u8], FrameError> {
        if self.0.len() < n {
            return Err(FrameError::Truncated);
        }
        let (a, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(a)
    }

    pub(crate) fn varint(&mut self) -> Result<u64, FrameError> {
        let first = self.u8()?;
        let len = 1usize << (first >> 6);
        let mut v = u64::from(first & 0x3f);
        for &b in self.bytes(len - 1)? {
            v = (v << 8) | u64::from(b);
        }
        if varint_len(v) != len {
            return Err(FrameError::NonMinimal);
        }
        Ok(v)
    }

    pub(crate) fn i64(&mut self) -> Result<i64, FrameError> {
        let b: [u8; 8] = self.bytes(8)?.try_into().map_err(|_| FrameError::Truncated)?;
        Ok(i64::from_le_bytes(b))
    }
}

/// Which sequence numbers arrived: everything below `next`, plus the ranges `[start, end)` above it (disjoint, never
/// adjacent), so memory and the acknowledgement's cost go with the number of holes, not of messages.
#[derive(Debug, Default)]
struct RecvSet {
    next: u64,
    above: BTreeMap<u64, u64>,
}

impl RecvSet {
    /// `true` if `seq` is new. `window`: a datagram's seq more than this past `next` is dropped unacknowledged, and
    /// its sender repeats it. A stream's has none (`None`): the stream path is never repeated, and a stream already
    /// costs its sender a stream's credit (L4 of the v0.1.3 transport audit).
    fn insert(&mut self, seq: u64, window: Option<u64>) -> bool {
        // Past the largest varint no peer can send one (found by the lane fuzz target once streams had no window).
        if seq >= 1 << 62 || seq < self.next || self.above.range(..=seq).next_back().is_some_and(|(_, e)| *e > seq) {
            return false;
        }
        if window.is_some_and(|w| seq > self.next.saturating_add(w)) {
            return false; // implausibly far ahead: drop it, the sender retransmits
        }
        let start = match self.above.range(..seq).next_back() {
            Some((s, e)) if *e == seq => *s,
            _ => seq,
        };
        let end = self.above.remove(&(seq + 1)).unwrap_or(seq + 1);
        self.above.insert(start, end);
        if let Some(e) = self.above.remove(&self.next) {
            self.next = e;
        }
        true
    }

    /// Up to `n` ranges `[start, end)` above `next`, newest first.
    fn ranges(&self, n: usize) -> Vec<(u64, u64)> {
        self.above.iter().rev().take(n).map(|(s, e)| (*s, *e)).collect()
    }
}

#[derive(Debug)]
struct Pending {
    bytes: Bytes,
    sent_at: Option<HostTime>,
    first_sent: Option<HostTime>,
    rides_left: u8,
    backoff: u32,
}

/// (Q6) The browse gate's fast signal reads the least of this many samples' queues, and none older than
/// `FAST_STALE` (@engine-architect's ruling on slice 4).
pub const FAST_RUN: usize = 3;
pub const FAST_STALE: Duration = Duration::from_millis(500);
/// (Q6) The fast signal's baseline is the least fast average over this window, the members' `W_base` (4.3), kept in
/// buckets of `FAST_BASE_BUCKET`: so a rise in the link's base round trip with no queue (a VPN path moving to a
/// relay, a reroute) stops reading as queue within it, on the same clock as the members' own guard (@design-reviewer's
/// M1 and @engine-architect's condition 1 on slice 4).
pub const FAST_BASE: Duration = Duration::from_secs(30);
pub const FAST_BASE_BUCKET: Duration = Duration::from_secs(1);

/// The lanes of one link.
#[derive(Debug)]
pub struct Link {
    p: LaneParams,
    next_seq: [u64; 5],
    /// Protocol, Action: unacknowledged messages by seq.
    pending: [BTreeMap<u64, Pending>; 2],
    /// Messages for the stream path, per lane, oldest first.
    streams: [VecDeque<(u64, Bytes)>; 5],
    pose: Option<(u64, Bytes)>,
    /// Voice packets to send: (seq, queued at, bytes), oldest first, at most `N_VOICE`.
    voice: VecDeque<(u64, HostTime, Bytes)>,
    voice_seq: u64,
    /// Whether voice may go into datagrams now: the Core closes it on a silent link (6.5).
    voice_gate: bool,
    /// Voice received: the GCRA bucket's theoretical arrival time (`T_VOICE_IN`, `T_VOICE_BURST`).
    voice_tat: Option<HostTime>,
    /// The highest voice seq received and a mask of the 64 below it, to drop duplicates.
    voice_recv: Option<(u64, u64)>,
    recv: [RecvSet; 2],
    last_pose: Option<u64>,
    ack_due: Option<HostTime>,
    control_out: VecDeque<Control>,
    srtt: Duration,
    rttvar: Duration,
    /// (Q6, the browse gate's own signal; transport.md 4.5) A fast average (weight 1/2) of the round trips of
    /// Protocol and Action messages sent once and acknowledged, and the least such average over `FAST_BASE`: their difference is
    /// the queue an Action waits in now, seen a few samples after it builds rather than srtt's many.
    fast_rtt: Option<Duration>,
    /// (bucket start, least fast average in it), oldest first, over the last [`FAST_BASE`].
    fast_base: VecDeque<(i64, Duration)>,
    /// The queue after each of the last [`FAST_RUN`] samples, newest last, and when the last sample came: the signal
    /// is their least (a queue raises every sample, jitter only some), and stale after [`FAST_STALE`].
    fast_run: VecDeque<Duration>,
    fast_at: Option<HostTime>,
    /// Lane traffic may go out (`send`) and be taken in (`recv`). Before the welcome (transport.md 6.4) a link
    /// carries only control records; the Core opens each side as the welcome exchange goes.
    open_send: bool,
    open_recv: bool,
    /// Bytes put on the wire in datagrams, and the message bytes among them (for the 1.5 test, 3.3).
    pub wire_bytes: u64,
    pub payload_bytes: u64,
    /// Wire bytes of Protocol and Action first sends, item framing included: the reliable send rate's input
    /// (transport.md 4.2).
    pub first_sent_wire: u64,
    /// Lane items that arrived while the receive side was closed (the Core treats any as a fault, 6.4).
    pub closed_drops: u64,
    /// Action messages not queued because the same one still waited ([`Link::send`]).
    pub repeats: u64,
    /// Voice packets put in datagrams; dropped from a full queue; dropped as older than `T_VOICE_AGE`; and
    /// received ones dropped as duplicates or too old to tell.
    pub voice_sent: u64,
    pub voice_dropped_full: u64,
    pub voice_dropped_stale: u64,
    pub voice_dropped_dup: u64,
    /// Voice packets refused at send as too large (`SendError::VoiceTooLarge`), and received ones dropped past the
    /// link's voice rate (`T_VOICE_IN`).
    pub voice_dropped_large: u64,
    pub voice_dropped_rate: u64,
}

fn rel(lane: Lane) -> Option<usize> {
    match lane {
        Lane::Protocol => Some(0),
        Lane::Action => Some(1),
        _ => None,
    }
}

impl Link {
    pub fn new(p: LaneParams) -> Self {
        Self {
            p,
            next_seq: [0; 5],
            pending: Default::default(),
            streams: Default::default(),
            pose: None,
            voice: VecDeque::with_capacity(N_VOICE + 1),
            voice_seq: 0,
            voice_gate: true,
            voice_tat: None,
            voice_recv: None,
            recv: Default::default(),
            last_pose: None,
            ack_due: None,
            control_out: VecDeque::new(),
            srtt: Duration::from_millis(100),
            fast_rtt: None,
            fast_base: VecDeque::new(),
            fast_run: VecDeque::new(),
            fast_at: None,
            rttvar: Duration::from_millis(50),
            open_send: true,
            open_recv: true,
            wire_bytes: 0,
            payload_bytes: 0,
            first_sent_wire: 0,
            closed_drops: 0,
            repeats: 0,
            voice_sent: 0,
            voice_dropped_full: 0,
            voice_dropped_stale: 0,
            voice_dropped_dup: 0,
            voice_dropped_large: 0,
            voice_dropped_rate: 0,
        }
    }

    /// Open or close lane traffic each way (6.4). A closed send side keeps what is queued; a closed receive side
    /// drops lane items unacknowledged (the sender repeats them) and keeps only control records.
    pub fn set_open(&mut self, send: bool, recv: bool) {
        self.open_send = send;
        self.open_recv = recv;
    }

    /// The path's round-trip estimate, from QUIC's statistics (transport.md 4.1).
    /// (Q6) The queue an Action waits in now: the fast average of acknowledged messages' round trips less its least,
    /// the least over the last [`FAST_RUN`] samples (@engine-architect: a queue raises every sample, jitter only
    /// some). `None` before the first sample, and once none has come for [`FAST_STALE`] (a quiet lane says nothing).
    pub fn fast_queue(&self, now: HostTime) -> Option<Duration> {
        if self.fast_at.is_none_or(|at| now >= at.plus(FAST_STALE)) || self.fast_run.len() < FAST_RUN {
            return None;
        }
        self.fast_run.iter().min().copied()
    }

    pub fn set_rtt(&mut self, srtt: Duration, rttvar: Duration) {
        self.srtt = srtt;
        self.rttvar = rttvar;
    }

    fn rto(&self, backoff: u32) -> Duration {
        let base = self.srtt + (self.rttvar * 4).max(self.p.t_rto_min);
        base * 2u32.saturating_pow(backoff.min(6))
    }

    /// Queue a message (seam S4's `send`). `max_dgram` is QUIC's current datagram payload size: a Protocol or
    /// Action message over half of it takes the stream path.
    ///
    /// An Action message for the stream path that already waits there, the same to the byte, isn't queued again: it is an
    /// answer with missed entries, and a peer far behind asks again before the first one has gone out. Only what still
    /// waits here counts, so the message goes out in any case, and once it has, the same one is queued like any other.
    pub fn send(&mut self, lane: Lane, bytes: Bytes, max_dgram: usize) -> Result<(), SendError> {
        let limit = if matches!(lane, Lane::Repair | Lane::Bulk) { self.p.l_bulk } else { self.p.l_msg };
        if bytes.len() > limit {
            return Err(SendError::TooLarge { lane, len: bytes.len() });
        }
        let li = lane as usize;
        let streamed = bytes.len() > max_dgram / 2;
        if lane == Lane::Action && streamed && self.streams[li].iter().any(|(_, waits)| *waits == bytes) {
            self.repeats += 1;
            return Ok(());
        }
        let seq = self.next_seq[li];
        self.next_seq[li] += 1;
        match (lane, rel(lane)) {
            (_, Some(_)) if streamed => self.streams[li].push_back((seq, bytes)),
            (_, Some(i)) => {
                let rides = if bytes.len() <= self.p.l_redundant { self.p.r } else { 1 };
                self.pending[i]
                    .insert(seq, Pending { bytes, sent_at: None, first_sent: None, rides_left: rides, backoff: 0 });
            }
            (Lane::Pose, _) => {
                if bytes.len() > max_dgram.saturating_sub(16) {
                    return Err(SendError::TooLarge { lane, len: bytes.len() });
                }
                self.pose = Some((seq, bytes));
            }
            _ => self.streams[li].push_back((seq, bytes)),
        }
        Ok(())
    }

    /// Queue a voice packet (AV1). It goes out after Protocol, Action and the pose, ahead of rides, in a datagram
    /// only. The queue holds `N_VOICE`, dropping the oldest, and a packet still queued `T_VOICE_AGE` after `now` is
    /// dropped when its turn comes. So on a link without room voice thins out and never delays the lanes above it.
    pub fn send_voice(&mut self, now: HostTime, bytes: Bytes, max_dgram: usize) -> Result<(), SendError> {
        if bytes.len() > L_VOICE || bytes.len() > max_dgram.saturating_sub(16) {
            self.voice_dropped_large += 1;
            return Err(SendError::VoiceTooLarge { len: bytes.len() });
        }
        let seq = self.voice_seq;
        self.voice_seq += 1;
        self.voice.push_back((seq, now, bytes));
        if self.voice.len() > N_VOICE {
            self.voice.pop_front();
            self.voice_dropped_full += 1;
        }
        Ok(())
    }

    /// Opens or closes voice into datagrams (the Core: closed on a silent link, 6.5). Queued voice still ages out.
    pub fn set_voice_gate(&mut self, open: bool) {
        self.voice_gate = open;
    }

    /// Whether a voice packet arriving at `now` is within the link's voice rate (GCRA); records it if so.
    fn voice_rate_ok(&mut self, now: HostTime) -> bool {
        let tat = self.voice_tat.filter(|t| *t > now).unwrap_or(now);
        if tat > now.plus(T_VOICE_BURST) {
            return false;
        }
        self.voice_tat = Some(tat.plus(T_VOICE_IN));
        true
    }

    /// Whether `seq` is a voice packet not delivered yet; records it.
    fn voice_new(&mut self, seq: u64) -> bool {
        match self.voice_recv {
            None => {
                self.voice_recv = Some((seq, 0));
                true
            }
            Some((high, mask)) if seq > high => {
                let shift = seq - high;
                let mask =
                    if shift > 64 { 0 } else { mask.checked_shl(shift as u32).unwrap_or(0) | (1 << (shift - 1)) };
                self.voice_recv = Some((seq, mask));
                true
            }
            Some((high, _)) if seq == high => false,
            Some((high, mask)) => {
                let back = high - seq;
                if back > 64 {
                    return false; // too old to tell: dropped, as late voice is worthless anyway
                }
                let bit = 1u64 << (back - 1);
                if mask & bit != 0 {
                    return false;
                }
                self.voice_recv = Some((high, mask | bit));
                true
            }
        }
    }

    /// Queue a control record (it rides in the next datagram, ahead of every lane).
    pub fn send_control(&mut self, c: Control) {
        self.control_out.push_back(c);
    }

    /// The next message for the stream path, in lane priority; `None` when there is none. Repair and Bulk only if
    /// `low_room` (their share of the peer's stream credit, 3.5), and Bulk only if `bulk` too (the delay guard, 4.3,
    /// holds).
    pub fn poll_stream(&mut self, low_room: bool, bulk: bool) -> Option<(Lane, u64, Bytes)> {
        if !self.open_send {
            return None;
        }
        let may = |l: &Lane| match l {
            Lane::Repair => low_room,
            Lane::Bulk => low_room && bulk,
            _ => true,
        };
        for lane in Lane::ALL.into_iter().filter(may) {
            if let Some((seq, b)) = self.streams[lane as usize].pop_front() {
                return Some((lane, seq, b));
            }
        }
        None
    }

    /// When this link next needs a datagram even with nothing new: an acknowledgement or a retransmission.
    pub fn next_timeout(&self) -> Option<HostTime> {
        let rto = self
            .pending
            .iter()
            .flat_map(|m| m.values())
            .filter_map(|p| p.sent_at.map(|s| s.plus(self.rto(p.backoff))))
            .min();
        match (self.ack_due, rto) {
            (Some(a), Some(r)) => Some(a.min(r)),
            (a, r) => a.or(r),
        }
    }

    fn write_acks(&self, out: &mut Vec<u8>) {
        for r in &self.recv {
            put_varint(out, r.next);
            let ranges = r.ranges(self.p.n_ack_ranges);
            put_varint(out, ranges.len() as u64);
            for (s, e) in ranges {
                put_varint(out, s);
                put_varint(out, e - s);
            }
        }
    }

    /// Build the next datagram of at most `max` bytes, or `None` when nothing is due. Order: control records,
    /// then Protocol and Action messages never sent or past their RTO (oldest first), then the pose, then, if
    /// `redundancy` and the datagram is going out anyway, rides of small messages already sent (3.3). The caller
    /// allows redundancy only while the link's budget is well above its reliable send rate (4.2), so rides never
    /// take a thin link's capacity.
    pub fn poll_datagram(&mut self, now: HostTime, max: usize, redundancy: bool) -> Option<Vec<u8>> {
        let mut out = vec![VERSION];
        self.write_acks(&mut out);
        let header = out.len();
        if header + 1 > max {
            return None;
        }
        let mut payload = 0usize;
        while let Some(c) = self.control_out.front() {
            let mut b = Vec::new();
            match *c {
                Control::ClockPing { t1 } => {
                    b.push(K_CLOCK_PING);
                    b.extend_from_slice(&t1.to_le_bytes());
                }
                Control::ClockPong { t1, t2, t3 } => {
                    b.push(K_CLOCK_PONG);
                    for v in [t1, t2, t3] {
                        b.extend_from_slice(&v.to_le_bytes());
                    }
                }
            }
            if out.len() + b.len() > max {
                break;
            }
            out.extend_from_slice(&b);
            self.control_out.pop_front();
        }
        // Pass 1: never sent, or past the RTO.
        for i in (0..2).filter(|_| self.open_send) {
            let kind = i as u8;
            let rto: Vec<(u64, Duration)> = self.pending[i].iter().map(|(s, p)| (*s, self.rto(p.backoff))).collect();
            for (seq, rto) in rto {
                let Some(p) = self.pending[i].get_mut(&seq) else { continue };
                let due = match p.sent_at {
                    None => true,
                    Some(at) => now >= at.plus(rto),
                };
                if !due {
                    continue;
                }
                let need = 1 + varint_len(seq) + varint_len(p.bytes.len() as u64) + p.bytes.len();
                if out.len() + need > max {
                    continue; // a smaller one may still fit
                }
                out.push(kind);
                put_varint(&mut out, seq);
                put_varint(&mut out, p.bytes.len() as u64);
                out.extend_from_slice(&p.bytes);
                payload += p.bytes.len();
                if p.sent_at.is_some() {
                    p.backoff += 1;
                } else {
                    p.first_sent = Some(now);
                    self.first_sent_wire += need as u64;
                }
                p.sent_at = Some(now);
                p.rides_left = p.rides_left.saturating_sub(1);
            }
        }
        if let Some((seq, b)) = self.pose.as_ref().filter(|_| self.open_send) {
            let need = 1 + varint_len(*seq) + varint_len(b.len() as u64) + b.len();
            if out.len() + need <= max {
                out.push(K_POSE);
                put_varint(&mut out, *seq);
                put_varint(&mut out, b.len() as u64);
                out.extend_from_slice(b);
                payload += b.len();
                self.pose = None;
            }
        }
        // Voice, oldest first, after dropping what has waited past `T_VOICE_AGE`, while the Core's gate is open. A
        // packet that doesn't fit stays queued for a later datagram without holding back the smaller ones behind it
        // (@shader-lang's Low 2): one that never fits ages out like any other.
        if self.open_send {
            while self.voice.front().is_some_and(|(_, at, _)| now >= at.plus(T_VOICE_AGE)) {
                self.voice.pop_front();
                self.voice_dropped_stale += 1;
            }
            let mut i = 0;
            while self.voice_gate && i < self.voice.len() {
                let (seq, _, b) = &self.voice[i];
                let need = 1 + varint_len(*seq) + varint_len(b.len() as u64) + b.len();
                if out.len() + need > max {
                    i += 1;
                    continue;
                }
                out.push(K_VOICE);
                put_varint(&mut out, *seq);
                put_varint(&mut out, b.len() as u64);
                out.extend_from_slice(b);
                payload += b.len();
                self.voice.remove(i);
                self.voice_sent += 1;
            }
        }
        // Rides: redundancy for small messages already sent once (3.3), only into a datagram that goes out
        // anyway, and only into space that is left.
        let going = out.len() > header || self.ack_due.is_some_and(|t| now >= t);
        for i in (0..2).filter(|_| redundancy && going && self.open_send) {
            let kind = i as u8;
            for (seq, p) in self.pending[i].iter_mut() {
                if p.sent_at.is_none() || p.sent_at == Some(now) || p.rides_left == 0 {
                    continue;
                }
                let need = 1 + varint_len(*seq) + varint_len(p.bytes.len() as u64) + p.bytes.len();
                if out.len() + need > max {
                    continue;
                }
                out.push(kind);
                put_varint(&mut out, *seq);
                put_varint(&mut out, p.bytes.len() as u64);
                out.extend_from_slice(&p.bytes);
                p.rides_left -= 1;
            }
        }
        let ack_due = self.ack_due.is_some_and(|t| now >= t);
        if out.len() == header && !ack_due {
            return None;
        }
        self.ack_due = None;
        self.wire_bytes += out.len() as u64;
        self.payload_bytes += payload as u64;
        Some(out)
    }

    /// Only a message that has been transmitted can be acknowledged: an ack (replayed, or from a peer acking
    /// ahead) never drops one still queued (found by the sequence fuzz target, @design-reviewer's ask).
    fn apply_acks(&mut self, now: HostTime, i: usize, next: u64, ranges: &[(u64, u64)]) {
        let pend = &mut self.pending[i];
        // (Q6) A round trip from each message sent once (Karn's rule: a resent one can't say which send was acked).
        let samples: Vec<Duration> = pend
            .iter()
            .filter(|(s, _)| *s < &next || ranges.iter().any(|(a, b)| (*a..*b).contains(*s)))
            .filter_map(|(_, p)| p.first_sent.filter(|f| p.sent_at == Some(*f)))
            .filter_map(|f| u64::try_from(now.0 - f.0).ok().map(Duration::from_nanos))
            .collect();
        for rtt in samples {
            let fast = self.fast_rtt.map_or(rtt, |f| (f + rtt) / 2);
            self.fast_rtt = Some(fast);
            // The baseline is the least of the average, not of raw samples: under jitter the least raw sample sits
            // at the jitter's low edge, and every ordinary sample would read as queue.
            // And it ages: the least over the last `FAST_BASE`, in buckets, as `Budget::observe` keeps `base_rtt`.
            let bucket = FAST_BASE_BUCKET.as_nanos() as i64;
            let b = now.0.div_euclid(bucket) * bucket;
            match self.fast_base.back_mut() {
                Some((s, m)) if *s == b => *m = (*m).min(fast),
                _ => self.fast_base.push_back((b, fast)),
            }
            let horizon = now.0 - FAST_BASE.as_nanos() as i64;
            while self.fast_base.front().is_some_and(|(s, _)| *s + bucket <= horizon) {
                self.fast_base.pop_front();
            }
            let least = self.fast_base.iter().map(|(_, m)| *m).min().unwrap_or(fast);
            self.fast_run.push_back(fast.saturating_sub(least));
            if self.fast_run.len() > FAST_RUN {
                self.fast_run.pop_front();
            }
            self.fast_at = Some(now);
        }
        let pend = &mut self.pending[i];
        let acked: Vec<u64> = pend
            .iter()
            .filter(|(s, p)| {
                p.first_sent.is_some() && (**s < next || ranges.iter().any(|(a, b)| (*a..*b).contains(*s)))
            })
            .map(|(s, _)| *s)
            .collect();
        if acked.is_empty() {
            return;
        }
        for s in acked {
            pend.remove(&s);
        }
        // The peer is answering again: every message still pending goes back to the base RTO, as QUIC's probe count
        // resets on an ACK (3.3). Without it a message lost in an outage waits out its doubled timer, up to 64 RTOs,
        // after the link is back.
        for p in self.pending.iter_mut().flat_map(|m| m.values_mut()) {
            p.backoff = 0;
        }
    }

    /// A datagram from the peer.
    pub fn on_datagram(&mut self, now: HostTime, data: &[u8]) -> Result<Incoming, FrameError> {
        let mut r = Reader(data);
        let v = r.u8()?;
        if v != VERSION {
            return Err(FrameError::BadVersion(v));
        }
        let mut acks = Vec::new();
        let mut voice_items = 0usize;
        for _ in 0..2 {
            let next = r.varint()?;
            let n = r.varint()?;
            if n as usize > self.p.n_ack_ranges {
                return Err(FrameError::BadAck);
            }
            let mut ranges = Vec::new();
            for _ in 0..n {
                let s = r.varint()?;
                let len = r.varint()?;
                ranges.push((s, s.checked_add(len).ok_or(FrameError::BadAck)?));
            }
            acks.push((next, ranges));
        }
        let mut inc = Incoming::default();
        let mut wants_ack = false;
        while !r.0.is_empty() {
            match r.u8()? {
                k @ (K_PROTOCOL | K_ACTION | K_POSE) => {
                    let seq = r.varint()?;
                    let len = usize::try_from(r.varint()?).map_err(|_| FrameError::TooLong)?;
                    if len > self.p.l_msg {
                        return Err(FrameError::TooLong);
                    }
                    let b = Bytes::copy_from_slice(r.bytes(len)?);
                    if !self.open_recv {
                        self.closed_drops += 1;
                        continue; // before the welcome: dropped unacknowledged
                    }
                    if k == K_POSE {
                        if self.last_pose.is_none_or(|l| seq > l) {
                            self.last_pose = Some(seq);
                            inc.messages.push((Lane::Pose, b));
                        }
                    } else {
                        wants_ack = true;
                        if self.recv[k as usize].insert(seq, Some(self.p.n_ack_ranges as u64 * 64)) {
                            inc.messages.push((if k == K_PROTOCOL { Lane::Protocol } else { Lane::Action }, b));
                        }
                    }
                }
                K_VOICE => {
                    let seq = r.varint()?;
                    let len = usize::try_from(r.varint()?).map_err(|_| FrameError::TooLong)?;
                    if len > L_VOICE {
                        return Err(FrameError::TooLong);
                    }
                    voice_items += 1;
                    if len < L_VOICE_MIN || voice_items > N_VOICE {
                        return Err(FrameError::BadVoice);
                    }
                    let b = r.bytes(len)?;
                    if !self.open_recv {
                        self.closed_drops += 1;
                        continue;
                    }
                    if !self.voice_new(seq) {
                        self.voice_dropped_dup += 1;
                    } else if !self.voice_rate_ok(now) {
                        self.voice_dropped_rate += 1;
                    } else {
                        inc.voice.push(Bytes::copy_from_slice(b));
                    }
                }
                K_CLOCK_PING => inc.control.push(Control::ClockPing { t1: r.i64()? }),
                K_CLOCK_PONG => inc.control.push(Control::ClockPong { t1: r.i64()?, t2: r.i64()?, t3: r.i64()? }),
                other => return Err(FrameError::BadKind(other)),
            }
        }
        // Only now, with the whole datagram valid, act on its acknowledgements.
        for (i, (next, ranges)) in acks.into_iter().enumerate() {
            self.apply_acks(now, i, next, &ranges);
        }
        if wants_ack && self.ack_due.is_none() {
            self.ack_due = Some(now.plus(self.p.t_ack));
        }
        Ok(inc)
    }

    /// A message that arrived on a stream: delivered once (Protocol and Action are deduplicated by seq). However far
    /// past a hole its seq is: QUIC delivered it, and nothing repeats a stream.
    pub fn on_stream(&mut self, lane: Lane, seq: u64, bytes: Bytes) -> Option<(Lane, Bytes)> {
        if !self.open_recv {
            return None;
        }
        match rel(lane) {
            Some(i) => self.recv[i].insert(seq, None).then_some((lane, bytes)),
            None => Some((lane, bytes)),
        }
    }

    /// Take every lane message this link still owes its peer, with its seq: Protocol and Action messages not yet
    /// acknowledged, and stream messages not yet handed to QUIC. For the connection that replaces this one after a
    /// redial (v0.1.3 transport audit, L2): a message the peer did get, its ack lost, comes again, and is a duplicate
    /// there; pe-agree ignores those.
    pub fn take_outbox(&mut self) -> Vec<(Lane, u64, Bytes)> {
        let mut out = Vec::new();
        for lane in Lane::ALL {
            let li = lane as usize;
            out.extend(self.streams[li].drain(..).map(|(s, b)| (lane, s, b)));
            if let Some(i) = rel(lane) {
                out.extend(std::mem::take(&mut self.pending[i]).into_iter().map(|(s, p)| (lane, s, p.bytes)));
            }
        }
        out
    }

    /// The bytes of `lane`'s messages that wait here for a stream of their own.
    pub fn waiting_for_streams(&self, lane: Lane) -> u64 {
        self.streams[lane as usize].iter().map(|(_, b)| b.len() as u64).sum()
    }

    /// Bytes queued per lane, and the age of the oldest unacknowledged Protocol and Action messages (4.4).
    pub fn queued(&self, now: HostTime) -> ([u64; 5], [Duration; 2]) {
        let mut q = [0u64; 5];
        for (i, m) in self.pending.iter().enumerate() {
            q[i] += m.values().map(|p| p.bytes.len() as u64).sum::<u64>();
        }
        for (i, s) in self.streams.iter().enumerate() {
            q[i] += s.iter().map(|(_, b)| b.len() as u64).sum::<u64>();
        }
        if let Some((_, b)) = &self.pose {
            q[2] += b.len() as u64;
        }
        let age = |m: &BTreeMap<u64, Pending>| {
            m.values()
                .filter_map(|p| p.first_sent)
                .min()
                .map_or(Duration::ZERO, |t| Duration::from_nanos(u64::try_from(now.0 - t.0).unwrap_or(0)))
        };
        (q, [age(&self.pending[0]), age(&self.pending[1])])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: usize = 1162;

    fn ms(n: i64) -> HostTime {
        HostTime::from_millis(n)
    }

    fn deliver(from: &mut Link, to: &mut Link, now: HostTime, drop: bool) -> Vec<(Lane, Bytes)> {
        let mut got = Vec::new();
        while let Some(d) = from.poll_datagram(now, MAX, true) {
            if !drop {
                got.extend(to.on_datagram(now, &d).unwrap().messages);
            }
        }
        got
    }

    #[test]
    fn varints_round_trip() {
        for v in [0u64, 1, 63, 64, 16_383, 16_384, (1 << 30) - 1, 1 << 30, (1 << 62) - 1] {
            let mut b = Vec::new();
            put_varint(&mut b, v);
            assert_eq!(b.len(), varint_len(v));
            assert_eq!(Reader(&b).varint().unwrap(), v);
        }
    }

    #[test]
    fn a_varint_in_a_longer_form_than_needed_is_refused() {
        // Found by the long fuzz run: a hello whose token length 40 was written 0x40 0x28 was accepted.
        for b in [&[0x40u8, 0x28][..], &[0x40, 0x00], &[0x80, 0, 0, 0x3f], &[0xc0, 0, 0, 0, 0x3f, 0xff, 0xff, 0xff]] {
            assert_eq!(Reader(b).varint(), Err(FrameError::NonMinimal), "{b:02x?}");
        }
        assert_eq!(Reader(&[0x80, 0, 0x40, 0]).varint(), Ok(0x4000));
    }

    #[test]
    fn messages_arrive_once_each() {
        let (mut a, mut b) = (Link::new(LaneParams::default()), Link::new(LaneParams::default()));
        for i in 0..20u8 {
            a.send(if i % 3 == 0 { Lane::Protocol } else { Lane::Action }, Bytes::from(vec![i; 40]), MAX).unwrap();
        }
        let got = deliver(&mut a, &mut b, ms(0), false);
        assert_eq!(got.len(), 20);
        // b's acknowledgement clears a's queue.
        let _ = deliver(&mut b, &mut a, ms(20), false);
        assert_eq!(a.queued(ms(20)).0[..2], [0, 0]);
        // Replaying a datagram delivers nothing twice.
        a.send(Lane::Action, Bytes::from_static(b"once"), MAX).unwrap();
        let d = a.poll_datagram(ms(30), MAX, true).unwrap();
        assert_eq!(b.on_datagram(ms(30), &d).unwrap().messages.len(), 1);
        assert_eq!(b.on_datagram(ms(31), &d).unwrap().messages.len(), 0);
    }

    /// Seen in a session: a player far behind asked for what it missed again and again, each time before the last answer had
    /// gone out, so the same 37 KB waited 105 times, and the world it needed stood behind all of them for six minutes.
    /// Red with every repeat queued.
    #[test]
    fn an_answer_that_still_waits_is_not_queued_again() {
        let mut a = Link::new(LaneParams::default());
        let answer = |n: u8| Bytes::from(vec![n; 37_000]);
        for _ in 0..100 {
            a.send(Lane::Action, answer(1), MAX).unwrap();
        }
        a.send(Lane::Action, answer(2), MAX).unwrap();
        a.send(Lane::Action, answer(1), MAX).unwrap();
        a.send(Lane::Repair, Bytes::from_static(b"a world"), MAX).unwrap();
        let next = |a: &mut Link| a.poll_stream(true, true).map(|(lane, seq, b)| (lane, seq, b[0]));
        assert_eq!((next(&mut a), next(&mut a)), (Some((Lane::Action, 0, 1)), Some((Lane::Action, 1, 2))));
        assert_eq!(next(&mut a), Some((Lane::Repair, 0, b'a')), "right behind the two different ones");
        assert_eq!((next(&mut a), a.repeats), (None, 100));
        // It has gone out: whoever asks again is answered again.
        a.send(Lane::Action, answer(1), MAX).unwrap();
        assert_eq!(next(&mut a), Some((Lane::Action, 2, 1)));
        // Neither the other lanes nor small messages are looked at.
        for lane in [Lane::Protocol, Lane::Repair, Lane::Bulk] {
            (0..2).for_each(|_| a.send(lane, answer(3), MAX).unwrap());
            assert_eq!((next(&mut a).map(|m| m.0), next(&mut a).map(|m| m.0)), (Some(lane), Some(lane)));
        }
        (0..2).for_each(|_| a.send(Lane::Action, Bytes::from_static(b"once"), MAX).unwrap());
        assert_eq!((a.pending[1].len(), a.repeats), (2, 100));
        // A link made anew carries on what was owed: each once, with no number left out.
        a.send(Lane::Action, answer(4), MAX).unwrap();
        a.send(Lane::Action, answer(4), MAX).unwrap();
        a.send(Lane::Action, answer(5), MAX).unwrap();
        let mut anew = Link::new(LaneParams::default());
        a.take_outbox().into_iter().for_each(|(lane, _, b)| anew.send(lane, b, MAX).unwrap());
        assert_eq!(anew.next_seq[1], 4, "the two small ones and the two answers");
        assert_eq!((next(&mut anew), next(&mut anew)), (Some((Lane::Action, 0, 4)), Some((Lane::Action, 1, 5))));
    }

    #[test]
    fn an_ack_never_drops_a_message_not_yet_transmitted() {
        // Found by the sequence fuzz target: an ack covering seqs this side has queued but not sent (replayed,
        // or from a peer acking ahead) used to drop them unsent.
        let (mut a, mut b) = (Link::new(LaneParams::default()), Link::new(LaneParams::default()));
        for i in 0..4u8 {
            a.send(Lane::Protocol, Bytes::from(vec![i; 40]), MAX).unwrap();
        }
        assert_eq!(deliver(&mut a, &mut b, ms(0), false).len(), 4);
        let ack = b.poll_datagram(ms(20), MAX, true).expect("b acknowledges seqs 0..4");
        let mut c = Link::new(LaneParams::default());
        c.set_open(false, true); // before the welcome: c queues, sends nothing
        c.send(Lane::Protocol, Bytes::from_static(b"queued"), MAX).unwrap();
        c.on_datagram(ms(21), &ack).unwrap();
        assert_eq!(c.queued(ms(21)).0[0], 6, "the queued message survives an ack of its seq");
        // The same ack still clears a's transmitted messages.
        a.on_datagram(ms(21), &ack).unwrap();
        assert_eq!(a.queued(ms(21)).0[0], 0);
    }

    #[test]
    fn a_lost_small_message_rides_in_the_next_datagram() {
        let (mut a, mut b) = (Link::new(LaneParams::default()), Link::new(LaneParams::default()));
        a.send(Lane::Action, Bytes::from_static(b"first"), MAX).unwrap();
        assert!(deliver(&mut a, &mut b, ms(0), true).is_empty()); // lost
        a.send(Lane::Action, Bytes::from_static(b"second"), MAX).unwrap();
        let got = deliver(&mut a, &mut b, ms(16), false);
        let got: Vec<&[u8]> = got.iter().map(|(_, x)| &x[..]).collect();
        assert_eq!(got, vec![&b"second"[..], &b"first"[..]], "no retransmission round trip");
    }

    #[test]
    fn a_lost_large_message_is_retransmitted_after_the_rto() {
        let mut a = Link::new(LaneParams::default());
        let mut b = Link::new(LaneParams::default());
        a.set_rtt(Duration::from_millis(40), Duration::from_millis(5));
        a.send(Lane::Action, Bytes::from(vec![7u8; 300]), MAX).unwrap(); // over L_redundant: no ride
        assert!(deliver(&mut a, &mut b, ms(0), true).is_empty());
        assert!(a.poll_datagram(ms(10), MAX, true).is_none(), "nothing before the RTO");
        let rto = a.next_timeout().unwrap();
        assert_eq!(rto, ms(60)); // srtt 40 + max(4 * 5, 20)
        assert_eq!(deliver(&mut a, &mut b, rto, false).len(), 1);
    }

    /// Runs `frames` at 60 Hz: one 30-byte action every `every` frames, 1 % loss both ways, a token-bucket budget
    /// of `bps` bytes per second (or none). Returns (delivered, sent, wire/payload).
    fn thin_link(frames: i64, every: i64, bps: Option<u64>) -> (usize, usize, f64) {
        let (mut a, mut b) = (Link::new(LaneParams::default()), Link::new(LaneParams::default()));
        a.set_rtt(Duration::from_millis(80), Duration::from_millis(10));
        let mut seed = 12345u64;
        let mut lost = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33).is_multiple_of(100)
        };
        let (mut delivered, mut sent, mut credit) = (0, 0, 0u64);
        for f in 0..frames {
            let now = HostTime(f * 16_666_667);
            if f % every == 0 {
                a.send(Lane::Action, Bytes::from(vec![f as u8; 30]), MAX).unwrap();
                sent += 1;
            }
            if let Some(bps) = bps {
                credit = (credit + bps / 60).min(MAX as u64);
            }
            loop {
                let max = bps.map_or(MAX, |_| credit as usize);
                // As pe-net's queue decides (4.2): redundancy only while the budget is at least four times the
                // reliable send rate (30 B per message, 60 / every per second).
                let rate = 30 * 60 / every as u64;
                let redundancy = bps.is_none_or(|b| b >= 4 * rate);
                let Some(d) = a.poll_datagram(now, max, redundancy) else { break };
                credit = credit.saturating_sub(d.len() as u64);
                if !lost() {
                    delivered += b.on_datagram(now, &d).unwrap().messages.len();
                }
            }
            while let Some(d) = b.poll_datagram(now, MAX, true) {
                if !lost() {
                    let _ = a.on_datagram(now, &d).unwrap();
                }
            }
        }
        (delivered, sent, a.wire_bytes as f64 / a.payload_bytes as f64)
    }

    #[test]
    fn wire_over_payload_stays_under_1_5_on_a_thin_link() {
        // transport.md 9: 16 kbit/s = 2,000 B/s, 1 % loss. Redundancy only fills spare budget, so on a thin
        // link the wire stays near the payload plus framing and loss.
        let (delivered, sent, ratio) = thin_link(6000, 2, Some(2_000));
        assert!(delivered >= sent - 2, "{delivered} of {sent}");
        assert!(ratio < 1.5, "wire/payload {ratio:.2}");
        // With no budget limit, small messages ride twice (r = 2): about double, by design.
        let (_, _, free) = thin_link(6000, 2, None);
        assert!(free < 2.6, "{free:.2}");
        println!("thin link wire/payload {ratio:.2}; unlimited {free:.2}");
    }

    #[test]
    fn a_closed_link_carries_only_control_records() {
        let (mut a, mut b) = (Link::new(LaneParams::default()), Link::new(LaneParams::default()));
        a.set_open(false, false);
        b.set_open(true, false);
        a.send(Lane::Action, Bytes::from_static(b"act"), MAX).unwrap();
        a.send(Lane::Bulk, Bytes::from_static(b"blob"), MAX).unwrap();
        a.send_control(Control::ClockPing { t1: 7 });
        assert!(a.poll_stream(true, true).is_none());
        let d = a.poll_datagram(ms(0), MAX, true).unwrap();
        let inc = b.on_datagram(ms(0), &d).unwrap();
        assert_eq!(inc.control, vec![Control::ClockPing { t1: 7 }]);
        assert!(inc.messages.is_empty());
        // b sends before a takes anything in: a drops it unacknowledged, and b repeats it after the RTO.
        b.send(Lane::Protocol, Bytes::from_static(b"early"), MAX).unwrap();
        let d = b.poll_datagram(ms(1), MAX, false).unwrap();
        assert!(a.on_datagram(ms(1), &d).unwrap().messages.is_empty());
        a.set_open(true, true);
        let d = b.poll_datagram(ms(1_000), MAX, false).unwrap();
        assert_eq!(
            a.on_datagram(ms(1_000), &d).unwrap().messages,
            vec![(Lane::Protocol, Bytes::from_static(b"early"))]
        );
        // Once open, a's queued action and blob go out.
        assert!(a.poll_stream(true, true).is_some());
        b.set_open(true, true);
        let d = a.poll_datagram(ms(1_001), MAX, true).unwrap();
        assert_eq!(b.on_datagram(ms(1_001), &d).unwrap().messages, vec![(Lane::Action, Bytes::from_static(b"act"))]);
    }

    #[test]
    fn a_stream_message_far_past_a_hole_is_delivered_once() {
        // L4 of the v0.1.3 transport audit: a fetch answer goes on a stream, and nothing repeats a stream. One that
        // arrived more than the datagram window past the lowest hole was discarded after QUIC had delivered it.
        let mut b = Link::new(LaneParams::default());
        let far = LaneParams::default().n_ack_ranges as u64 * 64 + 1_000;
        assert_eq!(
            b.on_stream(Lane::Action, far, Bytes::from_static(b"answer")),
            Some((Lane::Action, Bytes::from_static(b"answer")))
        );
        assert_eq!(b.on_stream(Lane::Action, far, Bytes::from_static(b"answer")), None, "still deduplicated");
        assert_eq!(
            b.on_stream(Lane::Action, 0, Bytes::from_static(b"first")),
            Some((Lane::Action, Bytes::from_static(b"first")))
        );
    }

    #[test]
    fn the_datagram_path_keeps_its_window() {
        // Its sender repeats what is dropped; a stream's sender doesn't.
        let far = LaneParams::default().n_ack_ranges as u64 * 64 + 1_000;
        let mut r = RecvSet::default();
        assert!(!r.insert(far, Some(far - 1)));
        assert!(r.insert(far, None));
        assert!(!r.insert(u64::MAX, None), "past the largest varint");
    }

    #[test]
    fn the_receive_set_matches_a_plain_set() {
        // The ranges map against the obvious model: every seq, `next`, and the acknowledgement ranges newest first.
        let mut r = RecvSet::default();
        let (mut model, mut next) = (std::collections::BTreeSet::new(), 0u64);
        let mut x = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let seq = next.saturating_sub(20) + x % 300;
            let new = seq >= next && !model.contains(&seq);
            assert_eq!(r.insert(seq, None), new, "seq {seq}");
            if new {
                model.insert(seq);
                while model.remove(&next) {
                    next += 1;
                }
            }
            assert_eq!(r.next, next);
            let mut ranges: Vec<(u64, u64)> = Vec::new();
            for &s in &model {
                match ranges.last_mut() {
                    Some(g) if g.1 == s => g.1 = s + 1,
                    _ => ranges.push((s, s + 1)),
                }
            }
            ranges.reverse();
            ranges.truncate(32);
            assert_eq!(r.ranges(32), ranges);
        }
        assert!(next > 2_000, "the walk moved on: {next}");
    }

    #[test]
    fn the_largest_entry_fits_one_action_message() {
        // L5 of the v0.1.3 transport audit: an entry may carry up to `MAX_PAYLOAD`, and a fetch answer or an entry's
        // own broadcast must fit `L_msg` with its envelope, or it is refused and the hole it fills never closes.
        let p = LaneParams::default();
        assert!(p.l_msg >= pe_seams::MAX_PAYLOAD + (64 << 10), "L_msg {} too small", p.l_msg);
        let mut a = Link::new(p);
        a.send(Lane::Action, Bytes::from(vec![7u8; pe_seams::MAX_PAYLOAD + 4_096]), MAX).unwrap();
        assert_eq!(
            a.poll_stream(true, true).map(|(l, s, b)| (l, s, b.len())),
            Some((Lane::Action, 0, pe_seams::MAX_PAYLOAD + 4_096))
        );
    }

    #[test]
    fn a_pose_is_superseded_and_late_ones_dropped() {
        let (mut a, mut b) = (Link::new(LaneParams::default()), Link::new(LaneParams::default()));
        a.send(Lane::Pose, Bytes::from_static(b"p1"), MAX).unwrap();
        a.send(Lane::Pose, Bytes::from_static(b"p2"), MAX).unwrap();
        let d2 = a.poll_datagram(ms(0), MAX, true).unwrap();
        assert!(a.poll_datagram(ms(0), MAX, true).is_none(), "p1 was replaced, never queued");
        a.send(Lane::Pose, Bytes::from_static(b"p3"), MAX).unwrap();
        let d3 = a.poll_datagram(ms(1), MAX, true).unwrap();
        assert_eq!(b.on_datagram(ms(2), &d3).unwrap().messages, vec![(Lane::Pose, Bytes::from_static(b"p3"))]);
        assert!(b.on_datagram(ms(3), &d2).unwrap().messages.is_empty(), "an older pose arriving late is dropped");
    }

    #[test]
    fn protocol_goes_first_when_space_is_short() {
        let mut a = Link::new(LaneParams::default());
        a.send(Lane::Action, Bytes::from(vec![1u8; 200]), MAX).unwrap();
        a.send(Lane::Protocol, Bytes::from(vec![2u8; 200]), MAX).unwrap();
        let d = a.poll_datagram(ms(0), 260, true).unwrap();
        let mut b = Link::new(LaneParams::default());
        assert_eq!(b.on_datagram(ms(0), &d).unwrap().messages[0].0, Lane::Protocol);
    }

    #[test]
    fn large_and_bulk_messages_take_streams_in_priority() {
        let mut a = Link::new(LaneParams::default());
        a.send(Lane::Bulk, Bytes::from(vec![0u8; 10]), MAX).unwrap();
        a.send(Lane::Repair, Bytes::from(vec![0u8; 10]), MAX).unwrap();
        a.send(Lane::Action, Bytes::from(vec![0u8; 900]), MAX).unwrap(); // over half a datagram
        let order: Vec<Lane> = std::iter::from_fn(|| a.poll_stream(true, true).map(|x| x.0)).collect();
        assert_eq!(order, vec![Lane::Action, Lane::Repair, Lane::Bulk]);
        // The delay guard closed holds Bulk only; no room in the low lanes' stream share holds both (4.3, 3.5).
        a.send(Lane::Bulk, Bytes::from(vec![0u8; 10]), MAX).unwrap();
        a.send(Lane::Repair, Bytes::from(vec![0u8; 10]), MAX).unwrap();
        assert!(a.poll_stream(false, true).is_none(), "no room: neither");
        assert_eq!(a.poll_stream(true, false).map(|x| x.0), Some(Lane::Repair), "guard closed: Repair goes");
        assert!(a.poll_stream(true, false).is_none(), "guard closed: Bulk waits");
        assert_eq!(a.poll_stream(true, true).map(|x| x.0), Some(Lane::Bulk));
        let mut b = Link::new(LaneParams::default());
        assert!(b.on_stream(Lane::Action, 0, Bytes::new()).is_some());
        assert!(b.on_stream(Lane::Action, 0, Bytes::new()).is_none(), "once");
        assert_eq!(
            a.send(Lane::Action, Bytes::from(vec![0u8; (2 << 20) + 1]), MAX),
            Err(SendError::TooLarge { lane: Lane::Action, len: (2 << 20) + 1 })
        );
    }

    #[test]
    fn clock_records_ride_ahead() {
        let (mut a, mut b) = (Link::new(LaneParams::default()), Link::new(LaneParams::default()));
        a.send_control(Control::ClockPing { t1: -5 });
        a.send_control(Control::ClockPong { t1: 1, t2: i64::MIN, t3: i64::MAX });
        let d = a.poll_datagram(ms(0), MAX, true).unwrap();
        assert_eq!(
            b.on_datagram(ms(0), &d).unwrap().control,
            vec![Control::ClockPing { t1: -5 }, Control::ClockPong { t1: 1, t2: i64::MIN, t3: i64::MAX }]
        );
    }

    #[test]
    fn malformed_datagrams_are_errors_never_panics() {
        let mut a = Link::new(LaneParams::default());
        for i in 0..10u8 {
            a.send(Lane::Action, Bytes::from(vec![i; 30]), MAX).unwrap();
        }
        a.send(Lane::Pose, Bytes::from_static(b"pose"), MAX).unwrap();
        a.send_control(Control::ClockPing { t1: 9 });
        let d = a.poll_datagram(ms(0), MAX, true).unwrap();
        let mut b = Link::new(LaneParams::default());
        for n in 0..d.len() {
            let _ = b.on_datagram(ms(0), &d[..n]);
        }
        for pos in 0..d.len() {
            for v in [0u8, 1, 0x3f, 0x40, 0x7f, 0x80, 0xbf, 0xc0, 0xff] {
                let mut x = d.clone();
                x[pos] = v;
                let _ = Link::new(LaneParams::default()).on_datagram(ms(0), &x);
            }
        }
        assert_eq!(b.on_datagram(ms(0), &[3]), Err(FrameError::BadVersion(3)));
        // Version 1, before the voice lane: refused, as both sides run one build.
        assert_eq!(b.on_datagram(ms(0), &[1]), Err(FrameError::BadVersion(1)));
        assert_eq!(b.on_datagram(ms(0), &[]), Err(FrameError::Truncated));
    }

    // The voice lane (AV1; voice-design.md 3).

    fn voice_of(inc: &Incoming) -> Vec<&[u8]> {
        inc.voice.iter().map(|b| &b[..]).collect()
    }

    #[test]
    fn voice_goes_once_after_the_pose_and_never_as_a_lane_message() {
        let (mut a, mut b) = (Link::new(LaneParams::default()), Link::new(LaneParams::default()));
        a.send(Lane::Action, Bytes::from_static(b"act"), MAX).unwrap();
        a.send(Lane::Pose, Bytes::from_static(b"pose"), MAX).unwrap();
        a.send_voice(ms(0), Bytes::from_static(b"voc0"), MAX).unwrap();
        a.send_voice(ms(0), Bytes::from_static(b"voc1"), MAX).unwrap();
        let d = a.poll_datagram(ms(0), MAX, false).unwrap();
        // Item order in the datagram: the action, then the pose, then voice.
        let (act, pose, v0) = (find(&d, b"act"), find(&d, b"pose"), find(&d, b"voc0"));
        assert!(act < pose && pose < v0, "{act} {pose} {v0}");
        let inc = b.on_datagram(ms(0), &d).unwrap();
        assert_eq!(voice_of(&inc), [&b"voc0"[..], b"voc1"]);
        assert!(inc.messages.iter().all(|(_, m)| &m[..] != b"voc0" && &m[..] != b"voc1"));
        // Never repeated: the action's RTO brings it back, voice stays gone.
        let d = a.poll_datagram(ms(5_000), MAX, false).unwrap();
        assert!(voice_of(&b.on_datagram(ms(5_000), &d).unwrap()).is_empty());
        assert_eq!(a.voice_sent, 2);
    }

    fn find(hay: &[u8], needle: &[u8]) -> usize {
        hay.windows(needle.len()).position(|w| w == needle).expect("in the datagram")
    }

    #[test]
    fn a_full_voice_queue_drops_its_oldest_and_stale_voice_is_dropped() {
        let mut a = Link::new(LaneParams::default());
        for i in 0..N_VOICE as u8 + 2 {
            a.send_voice(ms(0), Bytes::from(vec![i; 10]), MAX).unwrap();
        }
        assert_eq!(a.voice_dropped_full, 2);
        let mut b = Link::new(LaneParams::default());
        let d = a.poll_datagram(ms(10), MAX, false).unwrap();
        let firsts: Vec<u8> = b.on_datagram(ms(10), &d).unwrap().voice.iter().map(|v| v[0]).collect();
        assert_eq!(firsts, [2, 3, 4, 5], "the newest four");
        // Queued at 0, its turn at 60 ms: dropped, never sent.
        a.send_voice(ms(100), Bytes::from_static(b"late"), MAX).unwrap();
        assert!(a.poll_datagram(ms(100).plus(T_VOICE_AGE), MAX, false).is_none());
        assert_eq!(a.voice_dropped_stale, 1);
    }

    #[test]
    fn voice_never_takes_room_from_protocol_and_action() {
        let mut a = Link::new(LaneParams::default());
        let mut b = Link::new(LaneParams::default());
        // A datagram with room for the action only: voice waits for the next one.
        let max = 120;
        a.send(Lane::Action, Bytes::from(vec![7u8; 80]), max * 2).unwrap();
        a.send_voice(ms(0), Bytes::from(vec![9u8; 60]), MAX).unwrap();
        let d = a.poll_datagram(ms(0), max, false).unwrap();
        let inc = b.on_datagram(ms(0), &d).unwrap();
        assert_eq!(inc.messages.len(), 1);
        assert!(inc.voice.is_empty());
        let d = a.poll_datagram(ms(1), max, false).unwrap();
        assert_eq!(b.on_datagram(ms(1), &d).unwrap().voice.len(), 1);
    }

    #[test]
    fn received_voice_is_deduplicated_and_dropped_on_a_closed_side() {
        let mut a = Link::new(LaneParams::default());
        let mut b = Link::new(LaneParams::default());
        a.send_voice(ms(0), Bytes::from_static(b"once"), MAX).unwrap();
        let d = a.poll_datagram(ms(0), MAX, false).unwrap();
        assert_eq!(b.on_datagram(ms(0), &d).unwrap().voice.len(), 1);
        // A replayed datagram (QUIC refuses those; pe-net checks anyway) delivers nothing twice.
        assert!(b.on_datagram(ms(1), &d).unwrap().voice.is_empty());
        assert_eq!(b.voice_dropped_dup, 1);
        let mut c = Link::new(LaneParams::default());
        c.set_open(true, false);
        assert!(c.on_datagram(ms(0), &d).unwrap().voice.is_empty());
        assert_eq!(c.closed_drops, 1, "the Core treats lane traffic on a closed side as a fault (6.4)");
    }

    #[test]
    fn voice_dedup_keeps_a_window_of_64() {
        let mut l = Link::new(LaneParams::default());
        assert!(l.voice_new(100));
        assert!(l.voice_new(102) && l.voice_new(101) && !l.voice_new(101) && !l.voice_new(102));
        assert!(l.voice_new(102 + 64), "a jump of 64");
        assert!(!l.voice_new(101), "now more than 64 behind: too old to tell");
        assert!(l.voice_new(103), "inside the window, not seen");
        assert!(l.voice_new(u64::MAX >> 2));
        assert!(!l.voice_new(0));
    }

    #[test]
    fn oversized_voice_is_refused_at_send_and_at_receipt() {
        let mut a = Link::new(LaneParams::default());
        assert_eq!(
            a.send_voice(ms(0), Bytes::from(vec![0u8; L_VOICE + 1]), 4_000),
            Err(SendError::VoiceTooLarge { len: L_VOICE + 1 })
        );
        assert!(a.send_voice(ms(0), Bytes::from(vec![0u8; 200]), 100).is_err(), "over one datagram");
        assert_eq!((a.voice_dropped_large, a.voice_dropped_full), (2, 0), "counted as too large, not as a full queue");
        // A peer's item claiming L_VOICE + 1 bytes is a framing fault.
        let mut d = vec![VERSION];
        for _ in 0..2 {
            put_varint(&mut d, 0);
            put_varint(&mut d, 0);
        }
        d.push(K_VOICE);
        put_varint(&mut d, 0);
        put_varint(&mut d, (L_VOICE + 1) as u64);
        d.extend(std::iter::repeat_n(0, L_VOICE + 1));
        assert_eq!(Link::new(LaneParams::default()).on_datagram(ms(0), &d), Err(FrameError::TooLong));
    }

    /// A datagram's empty acks, then `items` voice items of `len` bytes from seq `first` on.
    fn voice_datagram(first: u64, items: usize, len: usize) -> Vec<u8> {
        let mut d = vec![VERSION];
        for _ in 0..2 {
            put_varint(&mut d, 0);
            put_varint(&mut d, 0);
        }
        for i in 0..items as u64 {
            d.push(K_VOICE);
            put_varint(&mut d, first + i);
            put_varint(&mut d, len as u64);
            d.extend(std::iter::repeat_n(7, len));
        }
        d
    }

    /// @shader-lang's Medium 2 on 530aa35f: near-empty items, or more per datagram than this build sends, are framing
    /// faults (the Core closes the link), so a datagram can't carry hundreds of them.
    #[test]
    fn short_voice_items_and_too_many_per_datagram_are_framing_faults() {
        let mut b = Link::new(LaneParams::default());
        assert_eq!(b.on_datagram(ms(0), &voice_datagram(0, 1, L_VOICE_MIN - 1)), Err(FrameError::BadVoice));
        assert_eq!(b.on_datagram(ms(0), &voice_datagram(0, 1, 0)), Err(FrameError::BadVoice));
        assert_eq!(b.on_datagram(ms(0), &voice_datagram(0, N_VOICE + 1, L_VOICE_MIN)), Err(FrameError::BadVoice));
        let mut b = Link::new(LaneParams::default());
        assert_eq!(b.on_datagram(ms(0), &voice_datagram(0, N_VOICE, L_VOICE_MIN)).unwrap().voice.len(), N_VOICE);
        // What this build sends always parses: a full queue goes out as at most N_VOICE items.
        let mut a = Link::new(LaneParams::default());
        for _ in 0..N_VOICE * 2 {
            a.send_voice(ms(0), Bytes::from(vec![1u8; L_VOICE_MIN]), MAX).unwrap();
        }
        let d = a.poll_datagram(ms(0), MAX, false).unwrap();
        assert_eq!(b.on_datagram(ms(0), &d).unwrap().voice.len(), N_VOICE);
    }

    /// Medium 2's other half: one link's voice is held to its rate, so a flood from one peer can't take the voice
    /// end's shared queues from the others. A burst of `T_VOICE_BURST` goes through; past it, one per `T_VOICE_IN`.
    #[test]
    fn voice_past_the_link_rate_is_dropped_and_counted() {
        let mut b = Link::new(LaneParams::default());
        let mut got = 0;
        for k in 0..20u64 {
            got += b.on_datagram(ms(0), &voice_datagram(k * N_VOICE as u64, N_VOICE, 8)).unwrap().voice.len();
        }
        let burst = (T_VOICE_BURST.as_millis() / T_VOICE_IN.as_millis()) as usize + 1;
        assert_eq!(got, burst);
        assert_eq!(b.voice_dropped_rate, (20 * N_VOICE - burst) as u64);
        // A talker's rate (one per 20 ms) always passes once the burst has drained.
        for (seq, t) in (1_000..).zip((1_000..3_000).step_by(20)) {
            assert_eq!(b.on_datagram(ms(t), &voice_datagram(seq, 1, 8)).unwrap().voice.len(), 1, "at {t} ms");
        }
    }

    /// @shader-lang's Low 2: a packet too big for this datagram doesn't hold back the smaller ones behind it; it goes
    /// in a later, emptier datagram.
    #[test]
    fn voice_that_does_not_fit_does_not_hold_back_smaller_packets() {
        let mut a = Link::new(LaneParams::default());
        let mut b = Link::new(LaneParams::default());
        a.send_voice(ms(0), Bytes::from(vec![1u8; 600]), MAX).unwrap();
        a.send_voice(ms(0), Bytes::from(vec![2u8; 40]), MAX).unwrap();
        let d = a.poll_datagram(ms(0), 300, false).unwrap();
        let firsts: Vec<u8> = b.on_datagram(ms(0), &d).unwrap().voice.iter().map(|v| v[0]).collect();
        assert_eq!(firsts, [2]);
        let d = a.poll_datagram(ms(1), MAX, false).unwrap();
        assert_eq!(b.on_datagram(ms(1), &d).unwrap().voice.iter().map(|v| v[0]).collect::<Vec<_>>(), [1]);
    }

    /// @shader-lang's Low 1: with the gate closed (the Core: a silent link, 6.5) no voice goes out, and what was
    /// queued ages out rather than bursting when the link comes back.
    #[test]
    fn a_closed_voice_gate_sends_no_voice_and_queued_voice_ages_out() {
        let mut a = Link::new(LaneParams::default());
        a.set_voice_gate(false);
        a.send_voice(ms(0), Bytes::from(vec![1u8; 40]), MAX).unwrap();
        assert!(a.poll_datagram(ms(1), MAX, false).is_none());
        a.set_voice_gate(true);
        assert!(a.poll_datagram(ms(0).plus(T_VOICE_AGE), MAX, false).is_none());
        assert_eq!((a.voice_sent, a.voice_dropped_stale), (0, 1));
    }
}
