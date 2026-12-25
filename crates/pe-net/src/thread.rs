//! The network thread (transport.md 7): it owns the UDP socket and a [`Core`], waits on the socket until the
//! Core's next timeout, feeds it what arrives, and sends what it returns.
//!
//! - **Receiving:** a [`UdpReader`] thread (`pe-net-rx`) blocks on the socket with no timeout and hands datagrams
//!   over; the deadline is its channel's. The socket never has a receive timeout: on Windows one that expired as a
//!   datagram arrived wrote into this thread's stack (udp.rs).
//! - **To and from the simulation thread:** bounded queues. [`NetHandle`] is the simulation thread's end and
//!   implements seam S4's `Transport`; nothing on it blocks. A command the full queue can't take waits in the
//!   handle's own overflow, in order, and goes on the next `send`, `poll` or `events`: a burst (a catch-up) or a
//!   stalled network thread delays a send, never drops it (L3 of the v0.1.3 transport audit). Only a thread that is
//!   gone refuses one, reported as `QueueFull`.
//! - **Waking:** after queueing a command, the handle sends an empty datagram to the thread's socket from a
//!   loopback socket of its own, so the thread doesn't sleep through new work. The Core never sees empty
//!   datagrams.
//! - **Link statistics** come back as messages every `STATS_EVERY`, so no lock is shared.
//! - **The control end:** [`NetHandle::control`] splits off a [`NetControl`] that issues commands and takes the
//!   lifecycle's outcomes (6.3-6.6) on a channel of their own, so the handle itself can live on as the
//!   simulation's `Transport` while the app's network code keeps admission and dialling (app.md 3). Lifecycle
//!   outcomes are not ordered relative to the handle's messages and events. If the control end is dropped,
//!   later outcomes are discarded (`Fault`s too); the thread runs on.
//! - **A bounded lifecycle backlog:** `Refused`, `Fault`, `Introduced`, `Whereabouts` and `Note` are triggered by peers,
//!   so outcomes nobody polls are held up to `queue` beyond the channel, then the oldest of those goes first (a dropped `Introduced`
//!   costs only a held dial, refused at its hold's end; @design-reviewer). Every drop is counted (`lifecycle_dropped`).
//! - **The voice end** (AV1): [`NetHandle::voice`] splits off a [`VoiceEnd`] with channels of its own, so voice never
//!   shares the simulation's command queue or its `Transport`: voice bytes go to every admitted link and arrive only
//!   at the voice end, never at `poll` (voice is presentation, never simulation input). Nothing on it
//!   blocks: a full channel drops the packet and counts it. Until the voice end is taken, arriving voice is dropped
//!   and counted.
//! - **Time** is the app's host clock (seam S5), passed in, so pe-net and the simulation agree on `HostTime`.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

use crate::udp::{Datagram, UdpReader};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

use bytes::Bytes;
use pe_net_crypto::identity::{Invite, Reply};
use pe_seams::{HostTime, Lane, LinkStats, NetEvent, PeerId, Received, Transport};

use crate::core::{Core, Lifecycle, MIN_DGRAM, VoiceReceived, VoiceTier};
use crate::lifecycle::{Refusal, Welcome};

/// How often link statistics come back.
const STATS_EVERY: Duration = Duration::from_millis(100);
/// Datagrams the reader thread holds for this one (udp.rs): about the OS receive buffer's depth before the reader
/// (64 KB, some 50 full-size packets), with room for a burst; past it the socket's own buffer fills as before.
const READ_QUEUE: usize = 128;

/// The longest wait on the socket, so statistics stay fresh.
const MAX_WAIT: Duration = Duration::from_millis(100);
/// Voice packets each way between the voice end and the thread: 24 out (360 ms of one speaker, both tiers), 256 in.
pub const VOICE_OUT_QUEUE: usize = 24;
pub const VOICE_IN_QUEUE: usize = 256;

/// What the simulation thread asks of the network thread.
#[derive(Debug)]
pub enum Command {
    Send {
        to: PeerId,
        lane: Lane,
        bytes: Bytes,
    },
    Dial(Invite),
    TakeReply(Reply),
    /// Answer only a reciprocal tokenless hello on a dial we made. Refuse an incoming link instead.
    WelcomeDial {
        peer: PeerId,
        welcome: Welcome,
        refusal: Refusal,
    },
    Admit {
        peer: PeerId,
        welcome: Welcome,
    },
    Refuse {
        peer: PeerId,
        refusal: Refusal,
    },
    SetMember(bool),
    StartFirstMember {
        epoch_ns: i64,
        rate: pe_seams::SimRate,
    },
    SetClockMembers(Vec<PeerId>),
    /// (The split-on-proof item) The session split from this key: close its links with code 10 and refuse its every
    /// handshake from now on (`Core::split`).
    Split {
        peer: PeerId,
    },
    /// Dial a member with no link to it, without a token, as the welcome's mesh dials do (transport.md 6.7: a new
    /// member connects to any member it was missing). Nothing happens if a connection to it is live or being dialled.
    Connect {
        peer: PeerId,
        addrs: Vec<std::net::SocketAddr>,
    },
    /// (One endpoint) `peer`'s session in this domain has this tag: dials to it name it (`Core::note_tag`).
    SetTag {
        peer: PeerId,
        tag: pe_net_crypto::quinn::Tag,
    },
    /// Tell `peer`'s app something: `Core::send_note`. Nothing without a link that is up.
    Note {
        peer: PeerId,
        bytes: Vec<u8>,
    },
    /// (M3 A8, 1i) `peer`'s game is another now, by agreement: `Core::adopt_game`.
    AdoptGame {
        peer: PeerId,
        tag: Option<pe_net_crypto::quinn::Tag>,
    },
    /// The status card queries are answered with, and the visibility whose sources it answers, or `None` for none
    /// (transport.md 6.8). A card over `status::MAX_CARD` is ignored: the app's encoder keeps within it.
    SetStatus(Option<(Vec<u8>, pe_net_crypto::status::Visibility)>),
    /// (Private) The status card, and whether a status query may get it (`Core::set_status_listed`): a Private
    /// domain's goes only by the authenticated ask.
    SetStatusListed(Option<(Vec<u8>, pe_net_crypto::status::Visibility)>, bool),
    /// (Private) Dial the machine-wide ask (`pe-here/1`) as `conn`, pinning `pin` (`Core::dial_here`).
    DialHere {
        conn: u64,
        addr: std::net::SocketAddr,
        pin: PeerId,
    },
    /// (Q6) Offer the browse connection or stop (`Core::set_browsable`, transport.md 6.9).
    SetBrowsable(bool),
    /// (Q6) Dial a browse connection as `conn`, pinning `pin` (`Core::dial_browse`). Its news comes back as
    /// `Lifecycle::Browse`.
    DialBrowse {
        conn: u64,
        addr: std::net::SocketAddr,
        pin: PeerId,
        /// (One endpoint) The browsed session's tag, from its card: the dial names it.
        tag: Option<pe_net_crypto::quinn::Tag>,
    },
    /// (Q6) A request on a browse connection I dialled (`Core::browse_ask`).
    BrowseAsk {
        conn: u64,
        request: crate::browse::Request,
    },
    /// (Q6) The answer to a request on a browse connection I serve (`Core::browse_answer`).
    BrowseAnswer {
        conn: u64,
        reply: crate::browse::Reply,
    },
    /// (Q6) Close a browse connection (`Core::close_browse`).
    CloseBrowse(u64),
    Stop,
}

/// What comes back on the handle's queue (lifecycle outcomes have their own, see [`NetControl`]).
#[derive(Debug)]
pub enum Output {
    Received(Received),
    Event(NetEvent),
    /// With the bytes the Core had been given for that peer by then, as [`counted_bytes`] has them.
    Stats(PeerId, LinkStats, [u64; 2]),
}

/// The host clock, shared with the simulation (seam S5).
pub type HostClock = Arc<dyn Fn() -> HostTime + Send + Sync>;

/// Called on the network thread when it has queued messages or events for the handle, once per batch, so the
/// simulation thread can wake rather than wait out its frame (app.md 3 step 7). It must be cheap and never block.
pub type Arrival = Arc<dyn Fn() + Send + Sync>;

/// The simulation thread's end.
pub struct NetHandle {
    /// The frame clock the simulation reads without crossing a thread (5.7).
    pub frame_clock: Arc<crate::clock::SharedClock>,
    waker: Waker,
    out: Receiver<Output>,
    /// The lifecycle channel, until [`NetHandle::control`] takes it.
    life: Option<Receiver<Lifecycle>>,
    life_dropped: Arc<AtomicU64>,
    /// The Core's `no_link_drops`, as the thread last saw it.
    no_link: Arc<AtomicU64>,
    join: Option<JoinHandle<io::Result<()>>>,
    events: Vec<NetEvent>,
    /// Commands the full command queue couldn't take yet, oldest first: every later command waits behind them, so
    /// the thread sees them in the order they were given.
    overflow: VecDeque<Command>,
    /// Messages `events` took off the queue, which `poll` serves first: reliable lanes deliver each message once,
    /// so the handle never drops one. A caller that only calls `events` (a join loop) thus takes messages past the
    /// channel's backpressure: this grows at the incoming rate, bounded in practice by the join window and the
    /// peer's link budget (3.3).
    received: VecDeque<Received>,
    stats: BTreeMap<PeerId, LinkStats>,
    /// The bytes given for each peer so far that are counted ([`counted_bytes`]), and how many of them its last statistics know of: the
    /// rest is on its way to the thread, and counts as owed ([`LinkStats::answers_owed`], [`LinkStats::protocol_owed`]).
    counted: BTreeMap<PeerId, [[u64; 2]; 2]>,
    /// The voice end's channels, until [`NetHandle::voice`] takes them.
    voice: Option<(SyncSender<VoiceOut>, Receiver<VoiceReceived>)>,
    voice_shared: Arc<VoiceShared>,
}

/// What the voice end and the thread share.
#[derive(Default)]
struct VoiceShared {
    taken: AtomicBool,
    /// Voice packets that arrived while nobody had the voice end, or with its channel full.
    dropped_in: AtomicU64,
}

/// One voice packet on its way out, with the tier it encodes (voice_tier.rs).
type VoiceOut = (VoiceTier, Bytes);

/// The voice end (AV1), split off the handle by [`NetHandle::voice`]. `Send`, so the voice thread owns it.
pub struct VoiceEnd {
    out: SyncSender<VoiceOut>,
    inbox: Receiver<VoiceReceived>,
    wake: Wake,
    shared: Arc<VoiceShared>,
    /// Packets this end couldn't queue (its channel was full).
    pub dropped_out: u64,
}

impl VoiceEnd {
    /// Send one voice packet of `tier` to every admitted peer whose link carries that tier (voice_tier.rs): the
    /// caller sends both tiers' encodings. Never blocks: `false` (and counted) if the channel is full.
    pub fn send(&mut self, tier: VoiceTier, bytes: Bytes) -> bool {
        match self.out.try_send((tier, bytes)) {
            Ok(()) => {
                self.wake.wake();
                true
            }
            Err(_) => {
                self.dropped_out += 1;
                false
            }
        }
    }

    /// The next voice packet that arrived.
    pub fn poll(&mut self) -> Option<VoiceReceived> {
        self.inbox.try_recv().ok()
    }

    /// Arriving voice packets dropped so far: before this end was taken, or with its channel full.
    pub fn dropped_in(&self) -> u64 {
        self.shared.dropped_in.load(Ordering::Relaxed)
    }
}

/// How the thread is woken: an empty datagram to its own socket from a loopback socket, or, on a mux, an empty
/// datagram on its session's own channel (the mux never routes one from the network).
enum Wake {
    Udp { socket: UdpSocket, to: SocketAddr },
    Chan(SyncSender<Datagram>),
}

impl Wake {
    fn wake(&self) {
        match self {
            Wake::Udp { socket, to } => {
                let _ = socket.send_to(&[], *to);
            }
            Wake::Chan(tx) => {
                let at = std::time::Instant::now();
                let _ = tx.try_send(Datagram { data: Vec::new(), from: SocketAddr::from(([0, 0, 0, 0], 0)), at });
            }
        }
    }

    fn try_clone(&self) -> io::Result<Self> {
        Ok(match self {
            Wake::Udp { socket, to } => Wake::Udp { socket: socket.try_clone()?, to: *to },
            Wake::Chan(tx) => Wake::Chan(tx.clone()),
        })
    }
}

/// Queues a command and wakes the thread.
struct Waker {
    cmd: SyncSender<Command>,
    wake: Wake,
}

impl Waker {
    fn command(&self, c: Command) -> bool {
        self.try_command(c).is_ok()
    }

    /// The error hands the command back, so the handle can keep it (L3): boxing it would cost an allocation per send.
    #[allow(clippy::result_large_err)]
    fn try_command(&self, c: Command) -> Result<(), TrySendError<Command>> {
        self.cmd.try_send(c)?;
        self.wake.wake();
        Ok(())
    }

    fn try_clone(&self) -> io::Result<Self> {
        Ok(Self { cmd: self.cmd.clone(), wake: self.wake.try_clone()? })
    }
}

/// The app's control end of the network thread, split off the handle by [`NetHandle::control`]: it issues
/// commands (dial, admit, refuse, clock members) and takes the lifecycle's outcomes. `Send`, so it can live on
/// whichever thread decides admission.
pub struct NetControl {
    waker: Waker,
    life: Receiver<Lifecycle>,
    life_dropped: Arc<AtomicU64>,
}

impl NetControl {
    /// Queue a command and wake the thread. `false` if the queue is full (a local fault).
    pub fn command(&mut self, c: Command) -> bool {
        self.waker.command(c)
    }

    /// The lifecycle's next outcome (6.3-6.6), if any.
    pub fn poll_lifecycle(&mut self) -> Option<Lifecycle> {
        self.life.try_recv().ok()
    }

    /// Lifecycle outcomes dropped so far because nobody took them (the backlog's cap).
    pub fn lifecycle_dropped(&self) -> u64 {
        self.life_dropped.load(Ordering::Relaxed)
    }
}

/// Hold an outcome for the lifecycle channel, at most `cap` of them: when full, the oldest `Refused` or `Fault`
/// (which any connecting peer can cause) goes first, else the oldest of all. Each drop is counted.
fn hold(backlog: &mut VecDeque<Lifecycle>, l: Lifecycle, cap: usize, dropped: &AtomicU64) {
    if backlog.len() >= cap.max(1) {
        let i = backlog.iter().position(|o| {
            matches!(
                o,
                Lifecycle::Refused { .. }
                    | Lifecycle::Fault { .. }
                    | Lifecycle::Introduced { .. }
                    | Lifecycle::Whereabouts { .. }
                    | Lifecycle::Note { .. }
            )
        });
        backlog.remove(i.unwrap_or(0));
        dropped.fetch_add(1, Ordering::Relaxed);
    }
    backlog.push_back(l);
}

impl NetHandle {
    /// Start the network thread on `socket`. `queue` bounds each direction, in messages (sized for `T_queue` of
    /// traffic, 10).
    pub fn spawn(core: Core, socket: UdpSocket, clock: HostClock, queue: usize) -> io::Result<Self> {
        Self::spawn_with(core, socket, clock, queue, None)
    }

    /// As [`NetHandle::spawn`], calling `arrival` whenever messages or events reach the handle's queue.
    pub fn spawn_with(
        core: Core,
        socket: UdpSocket,
        clock: HostClock,
        queue: usize,
        arrival: Option<Arrival>,
    ) -> io::Result<Self> {
        let wake_to = crate::udp::loopback_to(socket.local_addr()?);
        let waker = UdpSocket::bind(SocketAddr::new(
            if wake_to.is_ipv4() { Ipv4Addr::LOCALHOST.into() } else { Ipv6Addr::LOCALHOST.into() },
            0,
        ))?;
        Self::start(core, Socket::Own(socket), Wake::Udp { socket: waker, to: wake_to }, clock, queue, arrival)
    }

    /// (One endpoint) As [`NetHandle::spawn_with`], for a session on a mux (`crate::mux`): the thread takes the
    /// session's channel instead of a reader of its own, sends on the shared socket, and is woken on the channel.
    /// `core` must have been made with the session's ids (`Config::mux`). The session leaves the mux when the thread
    /// ends.
    pub fn spawn_on(
        core: Core,
        mut session: crate::mux::MuxSession,
        clock: HostClock,
        queue: usize,
        arrival: Option<Arrival>,
    ) -> io::Result<Self> {
        let inbox = session.take_inbox().ok_or_else(|| io::Error::other("the session's channel was taken"))?;
        let wake = Wake::Chan(session.waker());
        Self::start(core, Socket::Mux(session, inbox), wake, clock, queue, arrival)
    }

    fn start(
        core: Core,
        socket: Socket,
        wake: Wake,
        clock: HostClock,
        queue: usize,
        arrival: Option<Arrival>,
    ) -> io::Result<Self> {
        let frame_clock = core.frame_clock();
        let (cmd, cmd_rx) = sync_channel(queue);
        let (out_tx, out) = sync_channel(queue);
        let (life_tx, life) = sync_channel(queue);
        let life_dropped = Arc::new(AtomicU64::new(0));
        let dropped = life_dropped.clone();
        let no_link = Arc::new(AtomicU64::new(0));
        let no_link_core = no_link.clone();
        let (voice_out_tx, voice_out_rx) = sync_channel(VOICE_OUT_QUEUE);
        let (voice_in_tx, voice_in_rx) = sync_channel(VOICE_IN_QUEUE);
        let voice_shared = Arc::new(VoiceShared::default());
        let voice = Voice { out: voice_out_rx, inbox: voice_in_tx, shared: voice_shared.clone() };
        let join = std::thread::Builder::new().name("pe-net".into()).spawn(move || {
            run(core, socket, clock, cmd_rx, (out_tx, arrival), (life_tx, queue, dropped, no_link_core), voice)
        })?;
        Ok(Self {
            frame_clock,
            waker: Waker { cmd, wake },
            out,
            life: Some(life),
            life_dropped,
            no_link,
            join: Some(join),
            events: Vec::new(),
            overflow: VecDeque::new(),
            received: VecDeque::new(),
            stats: BTreeMap::new(),
            counted: BTreeMap::new(),
            voice: Some((voice_out_tx, voice_in_rx)),
            voice_shared,
        })
    }

    /// Split off the voice end (AV1). `None` if it was taken already.
    pub fn voice(&mut self) -> io::Result<Option<VoiceEnd>> {
        let Some((out, inbox)) = self.voice.take() else { return Ok(None) };
        let wake = self.waker.wake.try_clone()?;
        self.voice_shared.taken.store(true, Ordering::Release);
        Ok(Some(VoiceEnd { out, inbox, wake, shared: self.voice_shared.clone(), dropped_out: 0 }))
    }

    /// Queue a command and wake the thread. A full queue keeps it in the handle's overflow, behind any already
    /// there, so it is never lost; `false` only if the thread is gone.
    pub fn command(&mut self, c: Command) -> bool {
        if !self.flush_overflow() {
            return false;
        }
        if !self.overflow.is_empty() {
            self.overflow.push_back(c);
            return true;
        }
        match self.waker.try_command(c) {
            Ok(()) => true,
            Err(TrySendError::Full(c)) => {
                self.overflow.push_back(c);
                true
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    /// Hand the thread what the overflow holds, oldest first, while the queue takes it. `false` if the thread is
    /// gone (the overflow is then cleared: nobody will take it).
    fn flush_overflow(&mut self) -> bool {
        while let Some(c) = self.overflow.pop_front() {
            match self.waker.try_command(c) {
                Ok(()) => {}
                Err(TrySendError::Full(c)) => {
                    self.overflow.push_front(c);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.overflow.clear();
                    return false;
                }
            }
        }
        true
    }

    /// Lane messages the thread's Core dropped because their peer had no connection ([`Core::no_link_drops`]).
    pub fn no_link_drops(&self) -> u64 {
        self.no_link.load(Ordering::Relaxed)
    }

    /// Commands waiting in the handle's overflow for room in the queue.
    pub fn overflow_len(&self) -> usize {
        self.overflow.len()
    }

    /// The lifecycle's next outcome (6.3-6.6), while the handle still has the lifecycle channel; `None` after
    /// [`NetHandle::control`] has taken it.
    pub fn poll_lifecycle(&mut self) -> Option<Lifecycle> {
        self.life.as_ref()?.try_recv().ok()
    }

    /// Split off the control end: commands, and from now on the lifecycle's outcomes. `None` if it was taken
    /// already. The handle keeps its own command path (it still sends) and stays the `Transport`.
    pub fn control(&mut self) -> io::Result<Option<NetControl>> {
        let Some(life) = self.life.take() else { return Ok(None) };
        Ok(Some(NetControl { waker: self.waker.try_clone()?, life, life_dropped: self.life_dropped.clone() }))
    }

    /// Lifecycle outcomes dropped so far because nobody took them (the backlog's cap).
    pub fn lifecycle_dropped(&self) -> u64 {
        self.life_dropped.load(Ordering::Relaxed)
    }

    /// Take outputs off the queue until a message arrives (`until_received`) or none are left. Without
    /// `until_received`, messages are kept, in order, for `poll`.
    fn pump(&mut self, until_received: bool) -> Option<Received> {
        self.flush_overflow();
        if until_received && let Some(r) = self.received.pop_front() {
            return Some(r);
        }
        while let Ok(o) = self.out.try_recv() {
            match o {
                Output::Received(r) if until_received => return Some(r),
                Output::Received(r) => self.received.push_back(r),
                Output::Event(e) => self.events.push(e),
                Output::Stats(p, s, known) => {
                    self.stats.insert(p, s);
                    self.counted.entry(p).or_default()[1] = known;
                }
            }
        }
        None
    }

    /// Whether the thread runs: a guest's on the machine's socket ends by itself when that is given up.
    pub fn running(&self) -> bool {
        self.join.as_ref().is_some_and(|j| !j.is_finished())
    }

    /// Stop the thread and wait for it: it closes every connection first (6.5).
    pub fn stop(mut self) -> io::Result<()> {
        self.stop_thread()
    }

    fn stop_thread(&mut self) -> io::Result<()> {
        let Some(join) = self.join.take() else { return Ok(()) };
        let _ = self.waker.cmd.send(Command::Stop);
        self.waker.wake.wake();
        match join.join() {
            Ok(r) => r,
            Err(_) => Err(io::Error::other("the network thread panicked")),
        }
    }
}

/// A handle dropped without `stop` (pe-app's transport, dropped with the simulation) stops the thread the same way,
/// so its peers see the connections close rather than wait out `T_idle` (the first two-machine run).
impl Drop for NetHandle {
    fn drop(&mut self) {
        let _ = self.stop_thread();
    }
}

impl Transport for NetHandle {
    fn send(&mut self, to: PeerId, lane: Lane, bytes: Bytes) {
        let more = counted_bytes(lane, &bytes);
        if self.command(Command::Send { to, lane, bytes }) {
            let given = &mut self.counted.entry(to).or_default()[0];
            given.iter_mut().zip(more).for_each(|(all, n)| *all += n);
        } else {
            self.events.push(NetEvent::QueueFull { lane });
        }
    }

    fn poll(&mut self) -> Option<Received> {
        self.pump(true)
    }

    /// The latest statistics taken in by `poll` or `events` (they come every `STATS_EVERY`; `link` itself takes
    /// `&self` and can't drain the queue). Only `answers_owed` and `protocol_owed` are up to date: what was given
    /// since counts too.
    fn link(&self, peer: PeerId) -> LinkStats {
        let mut stats = self.stats.get(&peer).cloned().unwrap_or_default();
        let [given, known] = self.counted.get(&peer).copied().unwrap_or_default();
        stats.answers_owed += given[0].saturating_sub(known[0]);
        stats.protocol_owed += given[1].saturating_sub(known[1]);
        stats
    }

    fn events(&mut self) -> Vec<NetEvent> {
        self.pump(false);
        std::mem::take(&mut self.events)
    }
}

/// Close every connection with code 0 (`Left`) and send the closes before the socket goes (6.5), so each peer
/// sees the link go down at once rather than after `T_idle`.
fn shut(core: &mut Core, socket: &UdpSocket, now: HostTime) -> io::Result<()> {
    core.close_all(now);
    while let Some(t) = core.poll_transmit() {
        let _ = socket.send_to(&t.bytes, t.to);
    }
    Ok(())
}

/// The thread's side of the voice end.
struct Voice {
    out: Receiver<VoiceOut>,
    inbox: SyncSender<VoiceReceived>,
    shared: Arc<VoiceShared>,
}

/// The thread's socket: its own, with a reader of its own, or a session's place on a mux.
enum Socket {
    Own(UdpSocket),
    Mux(crate::mux::MuxSession, Receiver<Datagram>),
}

/// Where the thread's datagrams come from: its own reader, or its session's channel on a mux.
enum Inbox<'a> {
    Reader(&'a UdpReader),
    Chan(&'a crate::mux::MuxSession, &'a Receiver<Datagram>),
}

impl Inbox<'_> {
    fn take_waiting(&self, max: usize, mut f: impl FnMut(Datagram)) -> io::Result<usize> {
        match self {
            Inbox::Reader(r) => r.take_waiting(max, f),
            Inbox::Chan(_, rx) => {
                for n in 0..max {
                    match rx.try_recv() {
                        Ok(d) => f(d),
                        Err(TryRecvError::Empty) => return Ok(n),
                        Err(TryRecvError::Disconnected) => return Err(io::Error::other("the mux is gone")),
                    }
                }
                Ok(max)
            }
        }
    }

    fn recv_timeout(&self, wait: Duration) -> io::Result<Datagram> {
        match self {
            Inbox::Reader(r) => r.recv_timeout(wait),
            Inbox::Chan(place, _) if place.must_leave() => Err(io::Error::other("the socket is given up")),
            Inbox::Chan(_, rx) => match rx.recv_timeout(wait) {
                Ok(d) => Ok(d),
                Err(RecvTimeoutError::Timeout) => Err(io::ErrorKind::TimedOut.into()),
                Err(RecvTimeoutError::Disconnected) => Err(io::Error::other("the mux is gone")),
            },
        }
    }

    fn recycle(&self, data: Vec<u8>) {
        if let Inbox::Reader(r) = self {
            r.recycle(data);
        }
    }
}

/// The bytes of a message that count in [`LinkStats::answers_owed`] and in [`LinkStats::protocol_owed`] once the Core has it.
fn counted_bytes(lane: Lane, bytes: &Bytes) -> [u64; 2] {
    [answer_bytes(lane, bytes), if lane == Lane::Protocol { bytes.len() as u64 } else { 0 }]
}

/// The bytes of a message that counts in [`LinkStats::answers_owed`] once the Core has it: an Action message too large for a
/// datagram with others. 0 for any other.
fn answer_bytes(lane: Lane, bytes: &Bytes) -> u64 {
    if lane == Lane::Action && bytes.len() > MIN_DGRAM / 2 { bytes.len() as u64 } else { 0 }
}

fn run(
    core: Core,
    socket: Socket,
    clock: HostClock,
    cmds: Receiver<Command>,
    out: (SyncSender<Output>, Option<Arrival>),
    life: (SyncSender<Lifecycle>, usize, Arc<AtomicU64>, Arc<AtomicU64>),
    voice: Voice,
) -> io::Result<()> {
    match socket {
        Socket::Own(socket) => {
            // No timeout on the socket (udp.rs: on Windows a timed-out receive could write into this thread's stack).
            let socket = Arc::new(socket);
            let reader = UdpReader::spawn(&socket, "pe-net-rx", READ_QUEUE)?;
            let ran = run_on(core, &socket, &Inbox::Reader(&reader), clock, cmds, out, life, voice);
            // A stopped handle leaves no reader thread behind (a session restarted in-game starts a new one).
            let stopped = reader.stop();
            ran?;
            if stopped { Ok(()) } else { Err(io::Error::other("the socket's reader thread didn't stop")) }
        }
        // The session leaves the mux as this returns (its drop).
        Socket::Mux(session, inbox) => {
            let socket = session.socket();
            run_on(core, &socket, &Inbox::Chan(&session, &inbox), clock, cmds, out, life, voice)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_on(
    mut core: Core,
    socket: &UdpSocket,
    reader: &Inbox<'_>,
    clock: HostClock,
    cmds: Receiver<Command>,
    (out, arrival): (SyncSender<Output>, Option<Arrival>),
    (life, life_cap, life_dropped, no_link): (SyncSender<Lifecycle>, usize, Arc<AtomicU64>, Arc<AtomicU64>),
    voice: Voice,
) -> io::Result<()> {
    let mut backlog: VecDeque<Output> = VecDeque::new();
    let mut life_backlog: VecDeque<Lifecycle> = VecDeque::new();
    let mut life_open = true;
    let mut next_stats = clock();
    // The bytes that count ([`counted_bytes`]) the Core has been given for each peer.
    let mut counted: BTreeMap<PeerId, [u64; 2]> = BTreeMap::new();
    // The last time the Core was given: a datagram's time is its receive time but never earlier than this, so the
    // Core's time never goes back.
    let mut given = clock();
    loop {
        // What waited in the reader's queue first, each at its own receive time, so a busy pass doesn't age it
        // (@engine-architect: the wait would inflate quinn's RTT samples and delay its acks). At most a queue's
        // worth: under a flood the reader refills it as fast as this drains, and the commands (Stop among them) and
        // the timers still get their turn every pass.
        reader.take_waiting(READ_QUEUE, |d| feed(&mut core, reader, &clock, &mut given, d))?;
        let now = clock().max(given);
        given = now;
        while let Ok(c) = cmds.try_recv() {
            match c {
                Command::Send { to, lane, bytes } => {
                    let more = counted_bytes(lane, &bytes);
                    counted.entry(to).or_default().iter_mut().zip(more).for_each(|(all, n)| *all += n);
                    core.send(to, lane, bytes);
                }
                Command::Dial(i) => core.dial(now, &i),
                Command::TakeReply(r) => core.take_reply(now, &r),
                Command::WelcomeDial { peer, welcome, refusal } => core.welcome_dial(now, peer, &welcome, refusal),
                Command::Admit { peer, welcome } => core.admit(now, peer, &welcome),
                Command::Refuse { peer, refusal } => core.refuse(now, peer, refusal),
                Command::SetMember(m) => core.set_member(m),
                Command::StartFirstMember { epoch_ns, rate } => core.start_first_member(now, epoch_ns, rate),
                Command::SetClockMembers(m) => core.set_clock_members(m),
                Command::Split { peer } => core.split(now, peer),
                Command::Connect { peer, addrs } => core.dial_member(now, peer, &addrs),
                Command::SetTag { peer, tag } => core.note_tag(peer, tag),
                Command::Note { peer, bytes } => {
                    core.send_note(&peer, &bytes);
                }
                Command::AdoptGame { peer, tag } => core.adopt_game(now, peer, tag),
                Command::SetStatus(card) => {
                    let _ = core.set_status(card);
                }
                Command::SetStatusListed(card, listed) => {
                    let _ = core.set_status_listed(card, listed);
                }
                Command::DialHere { conn, addr, pin } => {
                    let _ = core.dial_here(now, conn, addr, pin);
                }
                Command::SetBrowsable(on) => core.set_browsable(now, on),
                Command::DialBrowse { conn, addr, pin, tag } => {
                    let _ = core.dial_browse(now, conn, addr, pin, tag);
                }
                Command::BrowseAsk { conn, request } => {
                    let _ = core.browse_ask(now, conn, &request);
                }
                Command::BrowseAnswer { conn, reply } => {
                    let _ = core.browse_answer(now, conn, reply);
                }
                Command::CloseBrowse(conn) => core.close_browse(now, conn),
                Command::Stop => return shut(&mut core, socket, now),
            }
        }
        no_link.store(core.no_link_drops(), Ordering::Relaxed);
        // Voice out: each packet to every admitted link (Core::send_voice).
        while let Ok((tier, b)) = voice.out.try_recv() {
            core.send_voice(now, tier, b);
        }
        if core.poll_timeout().is_some_and(|t| t <= now) {
            core.handle_timeout(now);
        }
        while let Some(t) = core.poll_transmit() {
            // A send error (an unreachable address, a full buffer) is a lost packet: QUIC recovers.
            let _ = socket.send_to(&t.bytes, t.to);
        }
        while let Some(r) = core.poll() {
            backlog.push_back(Output::Received(r));
        }
        // Voice in: to the voice end only. A full channel, or no voice end, drops it: voice never waits.
        let taken = voice.shared.taken.load(Ordering::Acquire);
        while let Some(v) = core.poll_voice() {
            if !taken || voice.inbox.try_send(v).is_err() {
                voice.shared.dropped_in.fetch_add(1, Ordering::Relaxed);
            }
        }
        backlog.extend(core.events().into_iter().map(Output::Event));
        while let Some(l) = core.poll_lifecycle() {
            if life_open {
                hold(&mut life_backlog, l, life_cap, &life_dropped);
            }
        }
        // Lifecycle outcomes wait for a full channel; with the control end gone, they are discarded.
        while let Some(l) = life_backlog.pop_front() {
            match life.try_send(l) {
                Ok(()) => {}
                Err(TrySendError::Full(l)) => {
                    life_backlog.push_front(l);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    life_open = false;
                    life_backlog.clear();
                }
            }
        }
        if now >= next_stats {
            next_stats = now.plus(STATS_EVERY);
            for p in core.peers() {
                backlog.push_back(Output::Stats(p, core.link(p), counted.get(&p).copied().unwrap_or_default()));
            }
        }
        // A full outgoing queue waits here: the simulation thread is behind, and nothing is dropped.
        let mut arrived = false;
        while let Some(o) = backlog.pop_front() {
            let news = matches!(o, Output::Received(_) | Output::Event(_));
            match out.try_send(o) {
                Ok(()) => arrived |= news,
                Err(TrySendError::Full(o)) => {
                    backlog.push_front(o);
                    break;
                }
                // The handle is gone without a stop (its `Drop` stops first, so this is a backstop).
                Err(TrySendError::Disconnected(_)) => return shut(&mut core, socket, now),
            }
        }
        if arrived && let Some(a) = &arrival {
            a();
        }
        let wait = core
            .poll_timeout()
            .map_or(MAX_WAIT, |t| Duration::from_nanos(u64::try_from(t.0 - now.0).unwrap_or(0)))
            .clamp(Duration::from_micros(500), MAX_WAIT);
        match reader.recv_timeout(wait) {
            Ok(d) => feed(&mut core, reader, &clock, &mut given, d),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {}
            // The reader thread is gone: nothing more can arrive.
            Err(e) => return Err(e),
        }
    }
}

/// Hand `d` to the Core at its receive time on the host clock, never before `given`, the last time the Core was
/// given, which it then becomes. An empty datagram is a wake-up: nothing for the Core.
fn feed(core: &mut Core, reader: &Inbox<'_>, clock: &HostClock, given: &mut HostTime, d: Datagram) {
    if !d.data.is_empty() {
        let waited = i64::try_from(d.at.elapsed().as_nanos()).unwrap_or(i64::MAX);
        let t = HostTime(clock().0.saturating_sub(waited).max(given.0));
        *given = t;
        core.handle_datagram(t, d.from, &d.data);
    }
    reader.recycle(d.data);
}
