//! One UDP socket for every session of a process (transport.md 6.1, "One endpoint"; @browser-eng's one-endpoint
//! design, draft 3): every domain open on this machine is reachable wherever its one port is, a session in the
//! background included.
//!
//! - **The mux** binds the socket and runs its one reader (`pe-net-mux`), which classifies each datagram
//!   ([`classify`]) and hands it to the session it belongs to, on that session's bounded channel. Each session keeps
//!   its own `Core`, connections and network thread; only the socket and its reader are shared.
//! - **A new connection names its session** in the first 4 bytes of the destination connection id its client picks:
//!   the session's [`Tag`] (pe-net-crypto's `Cids::initial_dcid_for`). The client keeps that id on its Initials until
//!   the server answers (RFC 9000 7.2), so every retransmission routes alike. **A tag no session holds is dropped**
//!   (@engine-architect): every session here shares this machine's identity key, so a stale tag (an ended session, an
//!   old Recent row) must not start a handshake with a domain the dialler never meant.
//! - **Everything after that** is routed by exact lookup: each session's `Cids` claims every id it generates in the
//!   mux's table, synchronously, before quinn sends it ([`MuxSession::claim`]). The ids stay random, so migration
//!   stays unlinkable (RFC 9000 9.5). An id of a live connection is never evicted: it would route to the default
//!   session, whose valid stateless reset would kill another session's connection. **Ids leave with their
//!   connection** (@engine-architect's M1 on a7c55f9df): the session's `Core` attributes each fresh claim to the
//!   connection whose endpoint call generated it ([`Ledger`]) and releases them when that connection drains, or at once
//!   when none came of it (a refused or failed Initial). **A cap per session** ([`MAX_IDS`]): past it a new connection's
//!   Initials to that tag are dropped and counted, and existing connections keep working, so a flood of Initials,
//!   spoofed or not, can't grow the table without bound. A session's end removes all its ids.
//! - **An unknown short-header id** goes to the **default session** (the present one), which keeps quinn's own reset
//!   rules in one place; with no default session it is dropped. All sessions share one reset key, so that reset is
//!   the one the issuing session would have sent.
//! - **Status datagrams** (transport.md 6.8) never reach a session: the mux answers them from its card table, each
//!   session's card under its own network level, under one [`Limiter`](crate::status::Limiter) for the socket
//!   ([`answer`]). A tagless query gets the present domain's card if it answers this source, else the oldest open
//!   one's that does, with the **also-here list** of the others that answer it; a tagged one gets that session's
//!   card alone. Every domain open on the machine answers under its own settings (the user's ruling of 2026-12-16
//!   on one endpoint, option "a"), and a card is the same bytes whichever query brought it (@engine-architect's
//!   conditions).
//! - **Tag 0 is reserved** ([`RESERVED`]): no session draws it. A new connection naming it is the machine-wide ask,
//!   "which domains here admit my key?" (`crate::browse::HERE_ALPN`, transport.md 6.10), and goes to the default
//!   session, which offers that ALPN alone on it; with no default session it is dropped.
//! - **Tag 1 is the standing connections'** ([`STANDING`], transport.md 6.12): no session draws it, and
//!   [`Mux::register_standing`] gives it to their one core, which lives beside the sessions' ones and checks each new
//!   connection's proof itself, on its own thread. It is never the default session and has no card.
//! - **A guest** ([`Mux::register_guest`]) is a place for dialling out only, which browsing another domain takes: its
//!   connections leave from the one port, so they reach a machine that only lets in whom it sends to (transport.md
//!   6.12). It has a tag, but no card and never the default place, and like the standing connections it doesn't keep a
//!   bad socket open.
//! - **This machine's own status queries** ([`Mux::asks`]) leave from the one port for the same reason. A reply goes to
//!   whoever sent the query with its nonce, once; any other reply is dropped.
//! - **It never broadcasts:** the socket isn't allowed to, since it also dials addresses that other players name, and one
//!   of those could be a whole network's. Whoever looks around the local network does so from a socket of its own.
//! - **Waking:** a session's handle pushes an empty datagram on the session's own channel ([`MuxSession::waker`]);
//!   the reader never routes an empty datagram, so a wake-up can't come from the network.
//! - **No socket timeout** (udp.rs): the reader blocks with no deadline and is woken at [`Mux::stop`] by an empty
//!   datagram to its own port.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pe_net_crypto::quinn::{Cids, Claim, ResetKey, Tag, TokenKey};
use pe_net_crypto::random::Random;
use quinn_proto::crypto::{HandshakeTokenKey, HmacKey};

use pe_net_crypto::status::Visibility;
use pe_seams::HostTime;

use crate::status::{LimitParams, Limiter, Nonce};
use crate::udp::{Datagram, loopback_to};

/// The tag no session draws: a connection naming it is the Private item's machine-wide ask.
pub const RESERVED: Tag = [0; 4];
/// The standing connections' tag ([`Mux::register_standing`]), which no session draws either.
pub const STANDING: Tag = [0, 0, 0, 1];

/// The most ids one session may hold claimed before new connections' Initials to it are dropped [I]: members (8),
/// browse connections (8) and handshakes in flight, each with its active ids (quinn-proto's limit) and a few retired
/// ones, with room to spare.
pub const MAX_IDS: usize = 1024;

/// The largest UDP payload, the reader's receive buffer.
const MAX_DATAGRAM: usize = 65_536;
/// Receives that fail one after another, about a millisecond apart, before the socket counts as gone bad.
const FAILING: u32 = 1000;
/// A receive that waited this long before it failed is from a socket that works: on Windows each packet sent to a port
/// nobody listens on comes back as one failed receive.
const WAITED: Duration = Duration::from_millis(20);

/// The receives that failed one after another, each at once.
#[derive(Default)]
struct Failures(u32);

impl Failures {
    /// One failed after `waited`: whether the socket counts as gone bad.
    fn failed(&mut self, waited: Duration) -> bool {
        self.0 = if waited < WAITED { self.0.saturating_add(1) } else { 1 };
        self.0 >= FAILING
    }
}
/// How long [`Mux::stop`] keeps waking its reader before it gives up on it.
const STOP_BOUND: Duration = Duration::from_secs(2);

/// What a session's `Core` needs to live on a mux (`core::Config::mux`): the claim its connection ids go through,
/// and the process's one stateless-reset key and one address-validation token key, so a reset or a token is the
/// same whichever session's `Core` makes or checks it (@engine-architect, design draft 2).
#[derive(Clone)]
pub struct MuxIds {
    /// The session's own tag: its hello says it (`Hello::tag`), and a hello that meant another is refused.
    pub tag: Tag,
    pub claim: Claim,
    /// The session's claims not yet attributed to a connection, and the release of a connection's ids.
    pub ledger: Arc<Ledger>,
    pub reset: Arc<dyn HmacKey>,
    pub token: Arc<dyn HandshakeTokenKey>,
}

impl std::fmt::Debug for MuxIds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MuxIds")
    }
}

impl MuxIds {
    /// Ids for a `Core` with no mux behind it (tests of the guards): a table of its own that nothing routes by.
    pub fn standalone(tag: Tag, rng: &'static dyn Random) -> io::Result<MuxIds> {
        let key = |e: rustls::Error| io::Error::other(format!("the keys: {e}"));
        let reset: Arc<dyn HmacKey> = Arc::new(ResetKey::new(rng).map_err(key)?);
        let token: Arc<dyn HandshakeTokenKey> = Arc::new(TokenKey::new(rng).map_err(key)?);
        let ledger = Arc::new(Ledger::new(tag, Arc::new(Table::new())));
        Ok(MuxIds { tag, claim: ledger.claim(), ledger, reset, token })
    }
}

/// One session's ids in its mux's table: what its `Cids` claimed and no connection holds yet, and the release of a
/// connection's ids when it goes (@engine-architect's M1). Single-threaded per session: its `Core` claims (through
/// quinn's generator) and attributes on its own thread.
pub struct Ledger {
    tag: Tag,
    table: Arc<Table>,
    fresh: std::sync::Mutex<Vec<[u8; Cids::LEN]>>,
    /// Retry source ids (@design-reviewer's lockout M): kept routable while a client may come back with the token,
    /// [`RETRY_HOLD`], at most a quarter of the cap; the oldest go first.
    retries: std::sync::Mutex<std::collections::VecDeque<(Instant, [u8; Cids::LEN])>>,
}

/// How long a Retry's source id stays routable: the client's next Initial, with the token, comes one round trip
/// later [I].
pub const RETRY_HOLD: Duration = Duration::from_secs(10);

impl Ledger {
    fn new(tag: Tag, table: Arc<Table>) -> Ledger {
        let (fresh, retries) = (std::sync::Mutex::new(Vec::new()), std::sync::Mutex::new(Default::default()));
        Ledger { tag, table, fresh, retries }
    }

    /// The claim for this session's `Cids::with_claim`: an id no session holds is taken for this one, and noted fresh.
    fn claim(self: &Arc<Self>) -> Claim {
        let me = self.clone();
        Arc::new(move |id: &[u8]| {
            let Ok(id) = <[u8; Cids::LEN]>::try_from(id) else { return false };
            let taken = me.table.ids.write().unwrap_or_else(|e| e.into_inner()).take(id, me.tag);
            if taken {
                me.fresh.lock().unwrap_or_else(|e| e.into_inner()).push(id);
            }
            taken
        })
    }

    /// The ids claimed since the last call: the caller attributes them to the connection its endpoint call was for.
    pub fn take_fresh(&self) -> Vec<[u8; Cids::LEN]> {
        std::mem::take(&mut *self.fresh.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// This session's status card and the level it answers (`None`: no status query gets it), which the mux answers
    /// with (`Core::set_status` on a mux calls this). `false`, and nothing set, if it is over `status::MAX_CARD`
    /// bytes, or if the table has no slot for this tag: a [`MuxIds::standalone`] ledger's, which nothing answers by,
    /// or a session already dropped (@engine-architect's nit on bc85aa468).
    pub fn set_card(&self, card: Option<(Vec<u8>, Visibility)>) -> bool {
        if card.as_ref().is_some_and(|(c, _)| c.len() > crate::status::MAX_CARD) {
            return false;
        }
        let mut s = self.table.status.lock().unwrap_or_else(|e| e.into_inner());
        match s.cards.iter_mut().find(|(t, _)| *t == self.tag) {
            Some(slot) => {
                slot.1 = card;
                true
            }
            None => false,
        }
    }

    /// Whether no claim is waiting to be attributed: true between endpoint calls (@engine-architect's check).
    pub fn settled(&self) -> bool {
        self.fresh.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Whether this session holds at least half its cap of ids: a new connection from an address not yet validated
    /// then gets a Retry, which keeps no state, so a flood of spoofed Initials can't fill the cap and lock joins out
    /// (@design-reviewer's lockout M on c29421cab).
    /// Retry ids past their hold are released first, so a burst of spoofed Initials that has stopped stops counting
    /// (@neon-reviewer's retro low on 92b115db5).
    pub fn under_load(&self) -> bool {
        self.under_load_at(Instant::now())
    }

    fn under_load_at(&self, now: Instant) -> bool {
        self.hold_retry_at(Vec::new(), now);
        let cap = self.table.cap.load(Ordering::Relaxed);
        let held = self.table.ids.read().unwrap_or_else(|e| e.into_inner()).count.get(&self.tag).copied();
        held.unwrap_or(0) * 2 >= cap
    }

    /// A Retry's source ids, just drawn: kept routable for [`RETRY_HOLD`], since the client's next Initial is
    /// addressed to them, then released; at most a quarter of the cap at once, the oldest released first.
    pub fn hold_retry(&self, ids: Vec<[u8; Cids::LEN]>) {
        self.hold_retry_at(ids, Instant::now())
    }

    fn hold_retry_at(&self, ids: Vec<[u8; Cids::LEN]>, now: Instant) {
        let most = (self.table.cap.load(Ordering::Relaxed) / 4).max(1);
        let mut r = self.retries.lock().unwrap_or_else(|e| e.into_inner());
        r.extend(ids.into_iter().map(|id| (now, id)));
        let mut gone = Vec::new();
        while r.front().is_some_and(|(at, _)| now.duration_since(*at) >= RETRY_HOLD) || r.len() > most {
            if let Some((_, id)) = r.pop_front() {
                gone.push(id);
            }
        }
        drop(r);
        // Nothing expired (the usual case, under a flood too): no write lock against the routing readers
        // (@engine-architect's and @neon-reviewer's nit on e14b4ff69).
        if !gone.is_empty() {
            self.release(&gone);
        }
    }

    /// These ids leave the table (their connection drained, or none came of them). Another session's are untouched.
    pub fn release(&self, ids: &[[u8; Cids::LEN]]) {
        let mut t = self.table.ids.write().unwrap_or_else(|e| e.into_inner());
        for id in ids {
            t.release(id, self.tag);
        }
    }
}

/// The claimed ids, and how many each session holds.
#[derive(Default)]
struct Ids {
    by_id: HashMap<[u8; Cids::LEN], Tag>,
    count: HashMap<Tag, usize>,
}

impl Ids {
    /// Takes `id` for `tag`: true if it is free or `tag`'s already.
    fn take(&mut self, id: [u8; Cids::LEN], tag: Tag) -> bool {
        match self.by_id.get(&id) {
            Some(t) => *t == tag,
            None => {
                self.by_id.insert(id, tag);
                *self.count.entry(tag).or_insert(0) += 1;
                true
            }
        }
    }

    fn release(&mut self, id: &[u8; Cids::LEN], tag: Tag) {
        if self.by_id.get(id) == Some(&tag) {
            self.by_id.remove(id);
            if let Some(n) = self.count.get_mut(&tag) {
                *n = n.saturating_sub(1);
            }
        }
    }

    fn drop_tag(&mut self, tag: Tag) {
        self.by_id.retain(|_, t| *t != tag);
        self.count.remove(&tag);
    }
}

/// Where one datagram goes ([`classify`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// A status query or reply (transport.md 6.8).
    Status,
    /// The session with this tag, by an id it claimed.
    Session(Tag),
    /// A new connection's Initial or 0-RTT packet naming this session's tag (subject to its [`MAX_IDS`] cap).
    Initial(Tag),
    /// The default (present) session: an id no session claimed.
    Default,
    /// Nowhere: empty, malformed, or a new connection naming a tag nobody holds.
    Drop,
}

/// Where `data` goes: a status datagram by its prefix; a QUIC packet by its destination connection id, through
/// `lookup` (the claimed ids), else, for a client's Initial or 0-RTT packet, by the tag its first 4 bytes name if
/// `holds` it (dropped otherwise), else to the default session.
pub fn classify(
    data: &[u8],
    lookup: impl Fn(&[u8]) -> Option<Tag>,
    holds: impl Fn(Tag) -> bool,
    proves: impl Fn(&[u8]) -> bool,
) -> Route {
    let Some(&first) = data.first() else { return Route::Drop };
    if crate::status::is_status(data) {
        return Route::Status;
    }
    if first & 0x80 != 0 {
        // A long header: flags, a 4-byte version, the DCID's length, the DCID (RFC 9000 17.2).
        let Some(&len) = data.get(5) else { return Route::Drop };
        let Some(dcid) = data.get(6..6 + usize::from(len)) else { return Route::Drop };
        if let Some(t) = lookup(dcid) {
            return Route::Session(t);
        }
        // Initial (0) and 0-RTT (1) are what a client sends before the server has picked an id of its own.
        let new = matches!((first >> 4) & 0x3, 0 | 1);
        return match Cids::tag_of_initial(dcid).filter(|_| new) {
            Some(t) if holds(t) => Route::Initial(t),
            // (Private) The reserved tag is the machine-wide ask (`pe-here/1`): the one tag no session holds that a
            // new connection may name, and only with the proof that the dialler knows this machine's key
            // (`Cids::here_proved`, @design-reviewer's M1); anything else naming it is dropped, so a prober with only an
            // address hears nothing. The default (present) session takes it and offers that ALPN alone.
            Some(RESERVED) if proves(dcid) => Route::Default,
            Some(_) => Route::Drop,
            None => Route::Default,
        };
    }
    // A short header: the flags, then the DCID at this endpoint's own length.
    match data.get(1..1 + Cids::LEN) {
        Some(dcid) => lookup(dcid).map_or(Route::Default, Route::Session),
        None => Route::Drop,
    }
}

/// The shared state: the claimed ids, each session's channel, and the default session.
struct Table {
    ids: RwLock<Ids>,
    /// The most ids a session holds before new connections to it are dropped ([`MAX_IDS`]).
    cap: std::sync::atomic::AtomicUsize,
    /// New connections' packets dropped at the cap.
    capped: AtomicU64,
    sessions: RwLock<HashMap<Tag, Seat>>,
    default: RwLock<Option<Tag>>,
    /// This machine's own status queries under way: whose each nonce is ([`Asks`]).
    asks: std::sync::Mutex<HashMap<Nonce, SyncSender<Datagram>>>,
    /// (Private) This machine's identity key, which a machine-wide ask's first id proves it knows (`None`: no ask is
    /// taken).
    here_key: RwLock<Option<[u8; 32]>>,
    /// Each session's card and its level, in the order the sessions registered (oldest first), and the socket's one
    /// reply limiter.
    status: std::sync::Mutex<Status>,
    /// Datagrams dropped because their session's channel was full.
    full: AtomicU64,
    /// The reader has got nothing but errors for [`FAILING`] tries.
    failing: AtomicBool,
    /// Whoever holds the socket only for the machine's sake lets go of it ([`Mux::retire`]).
    retired: AtomicBool,
}

/// Who holds a tag: the channel its datagrams go to, and whether it is a guest ([`Mux::register_guest`]) or the standing
/// connections, which don't keep the socket.
#[derive(Clone)]
struct Seat {
    tx: SyncSender<Datagram>,
    guest: bool,
}

/// A session's tag and its card with the network level it answers (`None` while unset).
pub type Card = (Tag, Option<(Vec<u8>, Visibility)>);

/// The mux's status side: the cards, the limiter, and its counts.
struct Status {
    cards: Vec<Card>,
    limiter: Limiter,
    /// The limiter's clock: host time since the mux started.
    start: Instant,
    answered: u64,
    dropped: u64,
    limited: u64,
}

/// The reply to a status query from `from` naming `tag` (`None`: whichever answers), from `cards` (oldest first;
/// each `None` while unset) and the default session `default`: the card's bytes and the also-here list, or `None`
/// when nothing answers this source.
pub fn answer(cards: &[Card], default: Option<Tag>, from: SocketAddr, tag: Option<Tag>) -> Option<(Vec<u8>, Vec<Tag>)> {
    let answers = |t: &Tag| {
        cards.iter().find(|(c, _)| c == t).and_then(|(_, card)| card.as_ref()).filter(|(_, v)| v.admits(from.ip()))
    };
    if let Some(t) = tag {
        return answers(&t).map(|(card, _)| (card.clone(), Vec::new()));
    }
    let open: Vec<Tag> = cards.iter().map(|(t, _)| *t).filter(|t| answers(t).is_some()).collect();
    let first = default.filter(|d| open.contains(d)).or_else(|| open.first().copied())?;
    let also: Vec<Tag> = open.into_iter().filter(|t| *t != first).take(crate::status::MAX_ALSO).collect();
    answers(&first).map(|(card, _)| (card.clone(), also))
}

impl Table {
    fn new() -> Table {
        Table {
            ids: RwLock::new(Ids::default()),
            cap: std::sync::atomic::AtomicUsize::new(MAX_IDS),
            capped: AtomicU64::new(0),
            sessions: RwLock::new(HashMap::new()),
            default: RwLock::new(None),
            asks: std::sync::Mutex::new(HashMap::new()),
            here_key: RwLock::new(None),
            status: std::sync::Mutex::new(Status {
                cards: Vec::new(),
                limiter: Limiter::new(LimitParams::default()),
                start: Instant::now(),
                answered: 0,
                dropped: 0,
                limited: 0,
            }),
            full: AtomicU64::new(0),
            failing: AtomicBool::new(false),
            retired: AtomicBool::new(false),
        }
    }

    fn lookup(&self, dcid: &[u8]) -> Option<Tag> {
        let id: [u8; Cids::LEN] = dcid.try_into().ok()?;
        self.ids.read().unwrap_or_else(|e| e.into_inner()).by_id.get(&id).copied()
    }

    fn holds(&self, tag: Tag) -> bool {
        self.sessions.read().unwrap_or_else(|e| e.into_inner()).contains_key(&tag)
    }

    fn route(&self, data: &[u8]) -> Route {
        let key = *self.here_key.read().unwrap_or_else(|e| e.into_inner());
        classify(data, |d| self.lookup(d), |t| self.holds(t), |d| key.is_some_and(|k| Cids::here_proved(d, &k)))
    }

    /// The channel `route` names; `None` for [`Route::Drop`], or a default or session that isn't there.
    fn channel(&self, route: Route) -> Option<SyncSender<Datagram>> {
        let tag = match route {
            Route::Session(t) => t,
            Route::Initial(t) => {
                let held = self.ids.read().unwrap_or_else(|e| e.into_inner()).count.get(&t).copied().unwrap_or(0);
                if held >= self.cap.load(Ordering::Relaxed) {
                    self.capped.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                t
            }
            Route::Default => (*self.default.read().unwrap_or_else(|e| e.into_inner()))?,
            // The mux answers status itself ([`answer`]).
            Route::Status => return None,
            Route::Drop => return None,
        };
        self.sessions.read().unwrap_or_else(|e| e.into_inner()).get(&tag).map(|s| s.tx.clone())
    }
}

/// One socket for every session of a process (module doc).
pub struct Mux {
    socket: Arc<UdpSocket>,
    /// Draws the sessions' tags: the crate's one randomness source, so a seeded harness run repeats (transport.md 8).
    rng: &'static dyn Random,
    reset: Arc<dyn HmacKey>,
    token: Arc<dyn HandshakeTokenKey>,
    table: Arc<Table>,
    /// The reader, which every registered session keeps alive too: the socket stays open while any session runs,
    /// and closes once the mux and its last session are gone (a manager may hold the mux weakly).
    reader: Arc<Reader>,
}

/// The mux's reader thread; stopped when the last holder drops it.
struct Reader {
    socket: Arc<UdpSocket>,
    stop: Arc<AtomicBool>,
    wake: SocketAddr,
    join: Option<JoinHandle<()>>,
}

impl Reader {
    fn halt(&mut self) -> bool {
        let Some(join) = self.join.take() else { return true };
        self.stop.store(true, Ordering::Release);
        let start = Instant::now();
        while !join.is_finished() && start.elapsed() < STOP_BOUND {
            let _ = self.socket.send_to(&[], self.wake);
            std::thread::sleep(Duration::from_millis(2));
        }
        if join.is_finished() {
            let _ = join.join();
            true
        } else {
            false
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.halt();
    }
}

impl Mux {
    /// Binds `addr` and starts the reader; tags are drawn from `rng`.
    pub fn bind(addr: SocketAddr, rng: &'static dyn Random) -> io::Result<Mux> {
        Mux::on(UdpSocket::bind(addr)?, rng)
    }

    /// The mux over `socket`, already bound.
    pub fn on(socket: UdpSocket, rng: &'static dyn Random) -> io::Result<Mux> {
        let key = |e: rustls::Error| io::Error::other(format!("the mux's keys: {e}"));
        let reset: Arc<dyn HmacKey> = Arc::new(ResetKey::new(rng).map_err(key)?);
        let token: Arc<dyn HandshakeTokenKey> = Arc::new(TokenKey::new(rng).map_err(key)?);
        let socket = Arc::new(socket);
        let wake = loopback_to(socket.local_addr()?);
        let table = Arc::new(Table::new());
        let stop = Arc::new(AtomicBool::new(false));
        let (s, t, h) = (socket.clone(), table.clone(), stop.clone());
        let join = std::thread::Builder::new().name("pe-net-mux".into()).spawn(move || read(&s, &t, &h))?;
        let reader = Arc::new(Reader { socket: socket.clone(), stop, wake, join: Some(join) });
        Ok(Mux { socket, rng, reset, token, table, reader })
    }

    /// The socket's address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// A new session on the socket, with a tag no other session here holds (never [`RESERVED`] or [`STANDING`]) and a
    /// channel of `queue` datagrams. It leaves the socket when dropped.
    pub fn register(&self, queue: usize) -> MuxSession {
        let mut sessions = self.table.sessions.write().unwrap_or_else(|e| e.into_inner());
        let tag = self.draw(&sessions);
        self.table.status.lock().unwrap_or_else(|e| e.into_inner()).cards.push((tag, None));
        self.place(&mut sessions, tag, queue, false)
    }

    /// A guest's place on the socket, for dialling out from the one port (module doc). Its thread leaves by itself when
    /// the socket is given up ([`Mux::retire`]).
    pub fn register_guest(&self, queue: usize) -> MuxSession {
        let mut sessions = self.table.sessions.write().unwrap_or_else(|e| e.into_inner());
        let tag = self.draw(&sessions);
        self.place(&mut sessions, tag, queue, true)
    }

    /// A tag nobody here holds.
    fn draw(&self, sessions: &HashMap<Tag, Seat>) -> Tag {
        loop {
            let mut t = [0u8; 4];
            // On a failed read the tag is 0, reserved: drawn again.
            let _ = self.rng.as_secure_random().fill(&mut t);
            if t != RESERVED && t != STANDING && !sessions.contains_key(&t) {
                return t;
            }
        }
    }

    /// Status queries from the one port, whose replies are waited for up to `wait` each; `queue` replies are held.
    pub fn asks(&self, wait: Duration, queue: usize) -> Asks {
        let (tx, rx) = sync_channel(queue.max(1));
        Asks { socket: self.socket.clone(), table: self.table.clone(), wait, sent: VecDeque::new(), tx, rx }
    }

    /// (Standing connections) The place of their one core on the socket, under [`STANDING`]; `None` while it is taken.
    pub fn register_standing(&self, queue: usize) -> Option<MuxSession> {
        let mut sessions = self.table.sessions.write().unwrap_or_else(|e| e.into_inner());
        (!sessions.contains_key(&STANDING)).then(|| self.place(&mut sessions, STANDING, queue, true))
    }

    fn place(&self, sessions: &mut HashMap<Tag, Seat>, tag: Tag, queue: usize, guest: bool) -> MuxSession {
        let (tx, rx) = sync_channel(queue.max(1));
        sessions.insert(tag, Seat { tx: tx.clone(), guest });
        let (reset, token) = (self.reset.clone(), self.token.clone());
        let ledger = Arc::new(Ledger::new(tag, self.table.clone()));
        let (socket, table, _reader) = (self.socket.clone(), self.table.clone(), self.reader.clone());
        MuxSession { tag, guest, socket, table, rx: Some(rx), tx, reset, token, ledger, _reader }
    }

    /// (Private) This machine's identity key: a machine-wide ask is taken only with the proof that its dialler knows it.
    pub fn set_here_key(&self, key: Option<[u8; 32]>) {
        *self.table.here_key.write().unwrap_or_else(|e| e.into_inner()) = key;
    }

    /// The session that takes status datagrams and unknown ids: the present one (`None`: they are dropped).
    pub fn set_default(&self, tag: Option<Tag>) {
        *self.table.default.write().unwrap_or_else(|e| e.into_inner()) = tag;
    }

    /// The default session's tag.
    pub fn default_tag(&self) -> Option<Tag> {
        *self.table.default.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Status queries answered, dropped (nothing answers that source, or malformed) and limited, so far.
    pub fn status_counts(&self) -> (u64, u64, u64) {
        let s = self.table.status.lock().unwrap_or_else(|e| e.into_inner());
        (s.answered, s.dropped, s.limited)
    }

    /// Datagrams dropped so far because their session's channel was full.
    pub fn dropped_full(&self) -> u64 {
        self.table.full.load(Ordering::Relaxed)
    }

    /// Whether nothing but errors has come from the socket for about a second: the address it was bound to is gone, say (a
    /// VPN that ended).
    pub fn failing(&self) -> bool {
        self.table.failing.load(Ordering::Relaxed)
    }

    /// Whether no session is on the socket; the standing connections and guests don't count.
    pub fn idle(&self) -> bool {
        self.table.sessions.read().unwrap_or_else(|e| e.into_inner()).values().all(|s| s.guest)
    }

    /// Everyone but the sessions leaves the socket, so that it closes with its last session.
    pub fn retire(&self) {
        self.table.retired.store(true, Ordering::Release);
    }

    /// How many ids are claimed now (for tests: a session's end clears its own, a drained connection its own).
    pub fn claimed(&self) -> usize {
        self.table.ids.read().unwrap_or_else(|e| e.into_inner()).by_id.len()
    }

    /// Sets the most ids a session holds before new connections to it are dropped ([`MAX_IDS`] until set).
    pub fn set_cap(&self, cap: usize) {
        self.table.cap.store(cap, Ordering::Relaxed);
    }

    /// New connections' packets dropped so far at a session's cap.
    pub fn capped(&self) -> u64 {
        self.table.capped.load(Ordering::Relaxed)
    }

    /// Stops the reader and waits for it, once no session holds it: `true` once it has ended, `false` while a session
    /// still runs (the reader then stops with the last one).
    pub fn stop(self) -> bool {
        match Arc::try_unwrap(self.reader) {
            Ok(mut r) => r.halt(),
            Err(_) => false,
        }
    }
}

/// One session's place on a [`Mux`]: its tag, its channel, the shared socket to send on, and the claim its `Cids`
/// registers ids with. Dropping it takes the session off the socket and removes its ids.
pub struct MuxSession {
    tag: Tag,
    guest: bool,
    socket: Arc<UdpSocket>,
    table: Arc<Table>,
    rx: Option<Receiver<Datagram>>,
    tx: SyncSender<Datagram>,
    reset: Arc<dyn HmacKey>,
    token: Arc<dyn HandshakeTokenKey>,
    ledger: Arc<Ledger>,
    /// Keeps the mux's reader alive while this session runs.
    _reader: Arc<Reader>,
}

impl MuxSession {
    /// What this session's `Core` takes to live on the mux (`core::Config::mux`).
    pub fn ids(&self) -> MuxIds {
        let (reset, token, ledger) = (self.reset.clone(), self.token.clone(), self.ledger.clone());
        MuxIds { tag: self.tag, claim: self.claim(), ledger, reset, token }
    }

    /// The session's tag: what a dial to it names.
    pub fn tag(&self) -> Tag {
        self.tag
    }

    /// Whether the socket is being given up ([`Mux::retire`]).
    pub fn retired(&self) -> bool {
        self.table.retired.load(Ordering::Acquire)
    }

    /// Whether this is a guest on a socket being given up: it has to leave now.
    pub fn must_leave(&self) -> bool {
        self.guest && self.retired()
    }

    /// The shared socket, for sending.
    pub fn socket(&self) -> Arc<UdpSocket> {
        self.socket.clone()
    }

    /// The session's channel of datagrams, once (its network thread takes it).
    pub fn take_inbox(&mut self) -> Option<Receiver<Datagram>> {
        self.rx.take()
    }

    /// The session's own channel, to wake its thread with an empty datagram.
    pub fn waker(&self) -> SyncSender<Datagram> {
        self.tx.clone()
    }

    /// This session's status card and the network level it answers (`None`: it answers no status query), as
    /// `Core::set_status` takes them on a socket of its own. `false` if over `status::MAX_CARD` bytes (refused) or once
    /// the session's slot is gone ([`Ledger::set_card`]).
    pub fn set_card(&self, card: Option<(Vec<u8>, Visibility)>) -> bool {
        self.ledger.set_card(card)
    }

    /// The claim for this session's `Cids::with_claim`: an id no session holds is taken for this one ([`Ledger`]).
    pub fn claim(&self) -> Claim {
        self.ledger.claim()
    }
}

impl Drop for MuxSession {
    fn drop(&mut self) {
        let tag = self.tag;
        self.table.sessions.write().unwrap_or_else(|e| e.into_inner()).remove(&tag);
        self.table.status.lock().unwrap_or_else(|e| e.into_inner()).cards.retain(|(t, _)| *t != tag);
        self.table.ids.write().unwrap_or_else(|e| e.into_inner()).drop_tag(tag);
        let mut d = self.table.default.write().unwrap_or_else(|e| e.into_inner());
        if *d == Some(tag) {
            *d = None;
        }
    }
}

/// This machine's own status queries from the one port ([`Mux::asks`]). It keeps the socket open, so whoever holds it lets
/// go once it is given up ([`Asks::retired`]).
pub struct Asks {
    socket: Arc<UdpSocket>,
    table: Arc<Table>,
    wait: Duration,
    /// The queries still waited for, oldest first.
    sent: VecDeque<(Instant, Nonce)>,
    tx: SyncSender<Datagram>,
    rx: Receiver<Datagram>,
}

impl Asks {
    /// Sends `query`, which carries `nonce`, to `to`. A send that fails is a lost packet.
    pub fn send(&mut self, nonce: Nonce, query: &[u8], to: SocketAddr) {
        let now = Instant::now();
        {
            let mut asks = self.table.asks.lock().unwrap_or_else(|e| e.into_inner());
            while self.sent.front().is_some_and(|(at, _)| now.duration_since(*at) >= self.wait) {
                if let Some((_, n)) = self.sent.pop_front() {
                    asks.remove(&n);
                }
            }
            asks.insert(nonce, self.tx.clone());
        }
        self.sent.push_back((now, nonce));
        let _ = self.socket.send_to(query, to);
    }

    /// The next reply to one of these queries, waiting up to `wait`.
    pub fn recv_timeout(&self, wait: Duration) -> Option<Datagram> {
        self.rx.recv_timeout(wait).ok()
    }

    /// Whether the socket is being given up ([`Mux::retire`]).
    pub fn retired(&self) -> bool {
        self.table.retired.load(Ordering::Acquire)
    }
}

impl Drop for Asks {
    fn drop(&mut self) {
        let mut asks = self.table.asks.lock().unwrap_or_else(|e| e.into_inner());
        for (_, n) in &self.sent {
            asks.remove(n);
        }
    }
}

/// The reader: receive with no deadline, route, hand on. A full channel drops that datagram and counts it, as a
/// full socket buffer would; one slow session never blocks the others.
fn read(socket: &UdpSocket, table: &Table, stop: &AtomicBool) {
    let mut buf = vec![0u8; MAX_DATAGRAM];
    let mut failures = Failures::default();
    while !stop.load(Ordering::Acquire) {
        let since = Instant::now();
        match socket.recv_from(&mut buf) {
            Ok((n, from)) => {
                let at = Instant::now();
                if failures.0 >= FAILING {
                    table.failing.store(false, Ordering::Relaxed);
                }
                failures = Failures::default();
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let data = &buf[..n];
                let route = table.route(data);
                if route == Route::Status {
                    if !answered(table, from, at, data) {
                        reply(socket, table, from, data);
                    }
                    continue;
                }
                let Some(tx) = table.channel(route) else { continue };
                if let Err(TrySendError::Full(_)) = tx.try_send(Datagram { data: data.to_vec(), from, at }) {
                    table.full.fetch_add(1, Ordering::Relaxed);
                }
            }
            // On Windows an ICMP port-unreachable surfaces here as a reset; an error that repeats mustn't spin.
            Err(_) => {
                table.failing.store(failures.failed(since.elapsed()), Ordering::Relaxed);
                if failures.0 > 8 {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }
}

/// Hands a reply to one of this machine's own queries to whoever sent it ([`Asks`]); `false` if `data` is none.
fn answered(table: &Table, from: SocketAddr, at: Instant, data: &[u8]) -> bool {
    let Some((nonce, ..)) = crate::status::decode_reply(data) else { return false };
    let asked = table.asks.lock().unwrap_or_else(|e| e.into_inner()).remove(&nonce);
    let Some(tx) = asked else { return false };
    if let Err(TrySendError::Full(_)) = tx.try_send(Datagram { data: data.to_vec(), from, at }) {
        table.full.fetch_add(1, Ordering::Relaxed);
    }
    true
}

/// Answers one status datagram from `from`: a query this socket's cards answer, under the limiter; anything else
/// (a reply nobody here waits for, a malformed query, a source no card answers) is dropped and counted.
fn reply(socket: &UdpSocket, table: &Table, from: SocketAddr, data: &[u8]) {
    let default = *table.default.read().unwrap_or_else(|e| e.into_inner());
    let mut s = table.status.lock().unwrap_or_else(|e| e.into_inner());
    let Some((nonce, tag)) = crate::status::decode_query(data) else {
        s.dropped += 1;
        return;
    };
    let Some((card, also)) = answer(&s.cards, default, from, tag) else {
        s.dropped += 1;
        return;
    };
    let now = HostTime(i64::try_from(s.start.elapsed().as_nanos()).unwrap_or(i64::MAX));
    if !s.limiter.allow(now, from) {
        s.limited += 1;
        return;
    }
    match crate::status::encode_reply(nonce, &also, &card) {
        Some(bytes) => {
            s.answered += 1;
            drop(s);
            let _ = socket.send_to(&bytes, from);
        }
        None => s.dropped += 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Tag = [1, 2, 3, 4];
    const B: Tag = [5, 6, 7, 8];
    const ID_A: [u8; 8] = [0xa0; 8];

    fn lookup(d: &[u8]) -> Option<Tag> {
        (d == ID_A).then_some(A)
    }

    fn holds(t: Tag) -> bool {
        t == A || t == B
    }

    /// A long-header packet of `kind` (0 Initial, 1 0-RTT, 2 Handshake, 3 Retry) to `dcid`.
    fn long(kind: u8, dcid: &[u8]) -> Vec<u8> {
        let mut p = vec![0xc0 | (kind << 4), 0, 0, 0, 1, dcid.len() as u8];
        p.extend_from_slice(dcid);
        p.extend_from_slice(&[0; 40]);
        p
    }

    fn short(dcid: &[u8]) -> Vec<u8> {
        let mut p = vec![0x40];
        p.extend_from_slice(dcid);
        p.extend_from_slice(&[0; 30]);
        p
    }

    /// (One endpoint, E2) Every kind of datagram goes where the design says: status by prefix; a claimed id to its
    /// session, long or short; a client's Initial or 0-RTT by its tag, a tag nobody holds dropped; any other unknown
    /// id to the default session; empty and truncated datagrams nowhere.
    #[test]
    fn each_datagram_is_routed_by_its_prefix_its_claimed_id_or_its_tag() {
        let key = [5u8; 32];
        let r = |p: &[u8]| classify(p, lookup, holds, |d| Cids::here_proved(d, &key));
        let tagged = |t: Tag| {
            let mut d = [0x33u8; 20];
            d[..4].copy_from_slice(&t);
            d
        };
        assert_eq!(r(&crate::status::encode_query([7; 8], None)), Route::Status);
        assert_eq!(r(&short(&ID_A)), Route::Session(A), "a claimed id, short header");
        assert_eq!(r(&long(2, &ID_A)), Route::Session(A), "a claimed id, Handshake");
        assert_eq!(r(&long(0, &tagged(B))), Route::Initial(B), "an Initial naming B");
        assert_eq!(r(&long(1, &tagged(A))), Route::Initial(A), "0-RTT naming A");
        assert_eq!(r(&long(0, &tagged([9, 9, 9, 9]))), Route::Drop, "a tag nobody holds");
        assert_eq!(r(&long(0, &tagged(RESERVED))), Route::Drop, "the reserved tag with no proof: silence");
        let ask = Cids::initial_dcid_here(pe_net_crypto::random::os(), key)();
        assert_eq!(r(&long(0, &ask)), Route::Default, "the ask with its proof, to the present session");
        let other = Cids::initial_dcid_here(pe_net_crypto::random::os(), [6; 32])();
        assert_eq!(r(&long(0, &other)), Route::Drop, "a proof for another key: silence");
        assert_eq!(r(&long(2, &tagged(RESERVED))), Route::Default, "a Handshake doesn't name a tag either");
        assert_eq!(r(&long(2, &tagged(B))), Route::Default, "a Handshake doesn't name a tag");
        assert_eq!(r(&long(0, &[0x44; 8])), Route::Default, "a Retry'd Initial's 8-byte id, unclaimed");
        assert_eq!(r(&short(&[0x55; 8])), Route::Default, "an unknown short-header id");
        assert_eq!(r(&[]), Route::Drop);
        assert_eq!(r(&[0xc0, 0, 0]), Route::Drop, "a truncated long header");
        assert_eq!(r(&[0xc0, 0, 0, 0, 1, 20, 1, 2]), Route::Drop, "a DCID past the end");
        assert_eq!(r(&[0x40, 1, 2]), Route::Drop, "a truncated short header");
    }

    /// (One endpoint, E2c; @engine-architect's conditions on the also-here list) The answer to a status query: a
    /// tagless one gets the present domain's card if it answers the source, else the oldest open one's, with the other
    /// open domains that answer the source on the also-here list; a public source asking a machine with one Anyone and
    /// one LAN domain gets the Anyone card and no LAN tag (condition 1); a tagged query gets that domain's card alone,
    /// the same bytes (condition 3); an unset card or a source no card answers gets nothing.
    #[test]
    fn a_status_answer_lists_only_the_domains_that_answer_that_source() {
        let (lan, public) = ("192.168.1.7:5".parse().unwrap(), "203.0.113.9:5".parse().unwrap());
        let card = |c: &[u8], v| Some((c.to_vec(), v));
        let cards =
            vec![(A, card(b"lan A", Visibility::Lan)), (B, card(b"anyone B", Visibility::Internet)), ([9; 4], None)];
        let got = |from, default, tag| answer(&cards, default, from, tag);
        assert_eq!(got(lan, Some(B), None), Some((b"anyone B".to_vec(), vec![A])), "the present one first");
        assert_eq!(got(lan, None, None), Some((b"lan A".to_vec(), vec![B])), "no present: the oldest");
        assert_eq!(got(lan, Some([9; 4]), None), Some((b"lan A".to_vec(), vec![B])), "a present one unset: the oldest");
        assert_eq!(got(public, Some(A), None), Some((b"anyone B".to_vec(), vec![])), "no LAN tag to a public source");
        assert_eq!(got(lan, Some(B), Some(A)), Some((b"lan A".to_vec(), vec![])), "a tagged query: the same bytes");
        assert_eq!(got(public, None, Some(A)), None, "A doesn't answer a public source, tagged or not");
        assert_eq!(got(lan, None, Some([9; 4])), None, "an unset card");
        assert_eq!(answer(&cards[2..], None, lan, None), None, "nothing answers");
    }

    fn recv(rx: &Receiver<Datagram>) -> Option<Vec<u8>> {
        rx.recv_timeout(Duration::from_secs(5)).ok().map(|d| d.data)
    }

    /// (One endpoint, E2) Over loopback: two sessions on one socket each get what names them, a claimed id routes
    /// to its claimer and can't be claimed by the other, unknowns and status go to the default session, a session's
    /// end clears its ids and its tag (its Initials are then dropped), and the mux stops.
    #[test]
    fn two_sessions_share_one_socket_and_each_gets_its_own() {
        let mux = Mux::bind("127.0.0.1:0".parse().unwrap(), &pe_net_crypto::random::OsRandom).unwrap();
        let to = mux.local_addr().unwrap();
        let mut a = mux.register(16);
        let mut b = mux.register(16);
        assert!(a.tag() != b.tag() && a.tag() != RESERVED && b.tag() != RESERVED);
        let (ra, rb) = (a.take_inbox().unwrap(), b.take_inbox().unwrap());
        assert!(a.claim()(&ID_A), "A claims an id");
        assert!(!b.claim()(&ID_A), "B can't take A's");
        assert!(a.claim()(&ID_A), "A's again is A's");
        assert_eq!(mux.claimed(), 1);
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let initial = |t: Tag| long(0, &[&t[..], &[0x11; 16]].concat());
        peer.send_to(&initial(b.tag()), to).unwrap();
        assert_eq!(recv(&rb).map(|d| d[0]), Some(0xc0), "B's Initial reaches B");
        peer.send_to(&short(&ID_A), to).unwrap();
        assert_eq!(recv(&ra).map(|d| d[1..9].to_vec()), Some(ID_A.to_vec()), "A's id reaches A");
        // No default yet: an unknown id is dropped. Then B is the default, and takes them.
        peer.send_to(&short(&[0x66; 8]), to).unwrap();
        // Loopback delivers at once; the reader has read it, and dropped it, well within this.
        std::thread::sleep(Duration::from_millis(200));
        mux.set_default(Some(b.tag()));
        peer.send_to(&short(&[0x77; 8]), to).unwrap();
        assert_eq!(recv(&rb).map(|d| d[1]), Some(0x77), "an unknown id to the default");
        // Status never reaches a session: the mux answers from the cards. None set: nothing answers.
        let ask = |nonce: u8, tag: Option<Tag>| {
            peer.send_to(&crate::status::encode_query([nonce; 8], tag), to).unwrap();
            // No socket timeout anywhere (udp.rs; tests/no_socket_timeouts.rs): poll a non-blocking socket.
            peer.set_nonblocking(true).unwrap();
            let mut buf = [0u8; 2048];
            let end = Instant::now() + Duration::from_millis(300);
            let got = loop {
                match peer.recv_from(&mut buf) {
                    Ok((n, _)) => break Some(buf[..n].to_vec()),
                    Err(_) if Instant::now() < end => std::thread::sleep(Duration::from_millis(2)),
                    Err(_) => break None,
                }
            };
            peer.set_nonblocking(false).unwrap();
            got.and_then(|r| crate::status::decode_reply(&r).map(|(n, also, card)| (n[0], also, card.to_vec())))
        };
        assert_eq!(ask(1, None), None, "no card set");
        assert!(
            a.set_card(Some((b"card A".to_vec(), Visibility::Lan)))
                && b.set_card(Some((b"card B".to_vec(), Visibility::Lan)))
        );
        assert_eq!(ask(2, None), Some((2, vec![a.tag()], b"card B".to_vec())), "the default's card, A also here");
        assert_eq!(ask(3, Some(a.tag())), Some((3, vec![], b"card A".to_vec())), "A's card, the same bytes");
        assert_eq!(ask(4, Some([0xee; 4])), None, "a tag nobody holds");
        assert!(rb.try_recv().is_err() && ra.try_recv().is_err(), "nothing else for either session");
        assert_eq!(mux.status_counts(), (2, 2, 0), "two answered, two dropped");
        // A wake-up is the session's own: an empty datagram on its channel, never from the network.
        a.waker().send(Datagram { data: Vec::new(), from: to, at: Instant::now() }).unwrap();
        assert_eq!(recv(&ra), Some(Vec::new()));
        peer.send_to(&[], to).unwrap();
        // A's end: its id and tag go; an Initial naming it is dropped, its id now unknown (to the default, B).
        let tag_a = a.tag();
        drop(a);
        assert_eq!(mux.claimed(), 0, "A's ids are gone");
        peer.send_to(&initial(tag_a), to).unwrap();
        peer.send_to(&short(&ID_A), to).unwrap();
        assert_eq!(recv(&rb).map(|d| d[1..9].to_vec()), Some(ID_A.to_vec()), "A's old id goes to the default");
        assert!(rb.recv_timeout(Duration::from_millis(200)).is_err(), "and A's Initial went nowhere");
        // B's end clears the default.
        drop(b);
        assert_eq!(mux.default_tag(), None);
        assert!(mux.stop(), "the reader stops");
    }

    /// This machine's own queries leave from the one port. The reply comes back to whoever asked, once; any other reply
    /// goes nowhere, and so does one to somebody who has stopped asking. The port never sends to a whole network.
    #[test]
    fn a_query_from_the_one_port_gets_its_own_reply() {
        let mux = Mux::bind("127.0.0.1:0".parse().unwrap(), &pe_net_crypto::random::OsRandom).unwrap();
        let there = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (here, at) = (mux.local_addr().unwrap(), there.local_addr().unwrap());
        let (mut one, mut two) = (mux.asks(Duration::from_secs(60), 8), mux.asks(Duration::from_secs(60), 8));
        assert!(!mux.socket.broadcast().unwrap(), "an address another player names is never a whole network");
        one.send([1; 8], &crate::status::encode_query([1; 8], None), at);
        let mut buf = [0u8; 2048];
        let (n, from) = there.recv_from(&mut buf).unwrap();
        assert_eq!((crate::status::decode_query(&buf[..n]), from), (Some(([1; 8], None)), here), "from the one port");
        two.send([2; 8], &crate::status::encode_query([2; 8], None), at);
        two.send([4; 8], &crate::status::encode_query([4; 8], None), at);
        let reply = |nonce: u8| {
            let r = crate::status::encode_reply([nonce; 8], &[], &[nonce; 4]).unwrap();
            there.send_to(&r, here).unwrap();
        };
        // Loopback keeps the order, so what comes last shows that nothing else came before it.
        for nonce in [9, 1, 1, 2, 2, 4] {
            reply(nonce);
        }
        let got = |a: &Asks| {
            let d = a.recv_timeout(Duration::from_secs(5))?;
            crate::status::decode_reply(&d.data).map(|(n, _, _)| (n[0], d.from))
        };
        assert_eq!((got(&two), got(&two)), (Some((2, at)), Some((4, at))), "each its own, once");
        assert_eq!(got(&one), Some((1, at)));
        assert!(one.recv_timeout(Duration::from_millis(100)).is_none(), "one query, one answer");
        two.send([5; 8], &crate::status::encode_query([5; 8], None), at);
        drop(two);
        reply(5);
        one.send([3; 8], &crate::status::encode_query([3; 8], None), at);
        reply(3);
        assert_eq!(got(&one), Some((3, at)));
        assert_eq!(mux.table.asks.lock().unwrap().len(), 0, "nothing is left waiting");
    }

    /// A guest dials from the one port and is nobody's domain: it has no card, and it doesn't keep the socket. When that
    /// is given up, its thread leaves by itself, and the port can be opened again.
    #[test]
    fn a_guest_leaves_with_the_socket() {
        let mux = Mux::bind("127.0.0.1:0".parse().unwrap(), &pe_net_crypto::random::OsRandom).unwrap();
        let guest = mux.register_guest(8);
        assert!(mux.idle(), "a guest is no session");
        assert!(!guest.set_card(Some((b"card".to_vec(), Visibility::Lan))), "and has no card");
        let hello = crate::lifecycle::Hello {
            protocol: 1,
            build: b"b".to_vec(),
            selftest: [0; 32],
            selftest_unix_s: 0,
            line: [0; 32],
            token: Vec::new(),
            addrs: Vec::new(),
            clock_ready: false,
            tag: [0; 4],
            meant: [0; 4],
        };
        let mut cfg = crate::core::Config::new(hello, false);
        cfg.mux = Some(guest.ids());
        let id = pe_net_crypto::identity::Identity::from_seed(&[3; 32]);
        let core = crate::core::Core::new(cfg, id, [3; 32]).unwrap();
        let start = Instant::now();
        let clock: crate::thread::HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
        let net = crate::thread::NetHandle::spawn_on(core, guest, clock, 8, None).unwrap();
        assert!(net.running());
        let at = mux.local_addr().unwrap();
        mux.retire();
        drop(mux);
        let end = Instant::now() + Duration::from_secs(20);
        while net.running() || Mux::bind(at, &pe_net_crypto::random::OsRandom).is_err() {
            assert!(Instant::now() < end, "the guest keeps the port");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A friend on the local network whose game is closed sends one failed receive back for each packet: however many of
    /// them come, the socket is fine. One that fails at once, again and again, is not.
    #[test]
    fn only_failures_with_no_wait_between_them_mean_a_bad_socket() {
        let mut f = Failures::default();
        // Eight at a time, every 15 seconds.
        assert!((0..10 * FAILING).all(|i| !f.failed(if i % 8 == 0 {
            Duration::from_secs(15)
        } else {
            Duration::ZERO
        })));
        assert!((0..FAILING - 9).all(|_| !f.failed(Duration::ZERO)));
        assert!(f.failed(Duration::ZERO), "gone bad");
        assert!(!f.failed(Duration::from_secs(1)), "and back");
    }

    /// (@neon-reviewer's retro low on 92b115db5) A Retry's ids count toward the load while held, and once their hold
    /// is past, the load check itself releases them: no further Retry is needed to clear a burst that has stopped.
    #[test]
    fn held_retry_ids_stop_counting_once_their_hold_is_past() {
        let mux = Mux::bind("127.0.0.1:0".parse().unwrap(), &pe_net_crypto::random::OsRandom).unwrap();
        mux.set_cap(8);
        let s = mux.register(4);
        let ids = s.ids();
        // Two ids a connection holds, then a Retry's two (a quarter of the cap, the most held at once).
        for i in 0..4u8 {
            assert!((ids.claim)(&[i + 1; Cids::LEN]), "claim {i}");
            if i == 1 {
                let _held_by_a_connection = ids.ledger.take_fresh();
                assert!(!ids.ledger.under_load(), "two of eight");
            }
        }
        let now = Instant::now();
        ids.ledger.hold_retry_at(ids.ledger.take_fresh(), now);
        assert_eq!(mux.claimed(), 4, "the Retry ids stay routable while held");
        assert!(ids.ledger.under_load_at(now + RETRY_HOLD / 2), "four of eight, two of them held");
        assert_eq!(mux.claimed(), 4);
        assert!(!ids.ledger.under_load_at(now + RETRY_HOLD), "their hold is past: released by the check itself");
        assert_eq!(mux.claimed(), 2, "the connection's two stay");
        drop((ids, s));
        assert!(mux.stop());
    }
}
