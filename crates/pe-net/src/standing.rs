//! Standing connections (transport.md 6.12; @browser-eng's design, @ticket:primordial-engine/symmetric-player-to-player-connections-one-stand):
//! one small connection to each player this machine shares a secret with, for as long as both games run, whichever of the
//! two can be reached. It belongs to the machine and not to a session, so it has a core of its own ([`Standing`]),
//! sans-IO as [`crate::core::Core`] is, on the machine's one socket under the tag [`crate::mux::STANDING`].
//!
//! - **It carries** a hello, and what the app last said to that player ([`Standing::say`]): opaque bytes, of which only
//!   the newest matters. Nothing of any session goes over it, and it decides nothing in one.
//! - **It answers nobody else.** A dial's first packet proves it knows a secret of the pair
//!   (`Cids::initial_dcid_standing`). Anything else is dropped unanswered, before quinn sees it, so a stranger who
//!   knows the key and the address can't tell that the game runs. The keys are then proved as on every connection.
//! - **While it is up, the way back is open.** A home router lets in what comes from an address and port this machine
//!   sends to. Everything here goes through the one socket, so its keep-alives hold that way open for every other
//!   connection the player on the other side opens.
//! - **Looking for a player** who isn't linked: every known address at once, again and again for [`QUICK_FOR`], then
//!   after [`SLOW`], twice that, and so on up to [`SLOWEST`]. When to give up is the app's: it lists no addresses.
//! - **Two connections to one player** ([`Standing::settle`]): each side finds the same one to keep, and closes the
//!   other only once the one it keeps has answered, so a link that is dead without knowing it never wins. Their second
//!   game under the same key waits until the first one's link ends.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::BytesMut;
use pe_net_crypto::Random;
use pe_net_crypto::identity::{AnyPeerKey, Identity, PinnedKey};
use pe_net_crypto::quinn::{Cids, QuicClientConfig, QuicServerConfig};
use pe_net_crypto::status::Visibility;
use pe_seams::{HostTime, MemberKey, PeerId};
use quinn_proto::{
    ClientConfig, Connection, ConnectionError, ConnectionHandle, DatagramEvent, Dir, Endpoint, EndpointConfig, Event,
    IdleTimeout, ServerConfig, StreamEvent, StreamId, TransportConfig, VarInt,
};

use crate::core::{CoreError, Transmit};
use crate::mux::{MuxIds, MuxSession, STANDING};
use crate::thread::HostClock;
use crate::udp::Datagram;

/// The standing connections' own protocol, which two releases that can't play together may still share.
pub const ALPN: &[u8] = b"pe-standing/1";
/// The most players at once: past it, those listed last get no connection.
pub const MAX_PEERS: usize = 96;
/// The longest thing said ([`Standing::say`]): eight status cards and what goes with them.
pub const MAX_SAY: usize = 16 * 1024;
/// A keep-alive after this long with nothing sent: under the 30 s after which some routers forget a quiet path [I].
pub const T_KEEPALIVE: Duration = Duration::from_secs(20);
/// A link nothing came over for this long has ended.
pub const T_IDLE: Duration = Duration::from_secs(90);
/// How long one try to reach a player may take.
pub const T_TRY: Duration = Duration::from_secs(10);
/// How long the connection that would be kept has to answer before the other one is.
pub const T_PROBE: Duration = Duration::from_secs(5);
/// Looking for a player: this often for [`QUICK_FOR`] after the link was lost or the search began; then after
/// [`SLOW`], doubling up to [`SLOWEST`].
pub const QUICK: Duration = Duration::from_secs(15);
pub const QUICK_FOR: Duration = Duration::from_secs(120);
pub const SLOW: Duration = Duration::from_secs(120);
pub const SLOWEST: Duration = Duration::from_secs(3600);
/// The most players looked for at the same moment, and the most addresses tried for one.
pub const MAX_TRIES: usize = 8;
pub const MAX_ADDRS: usize = 6;
/// What is said to a player goes out at most this often, always the newest.
pub const SAY_EVERY: Duration = Duration::from_secs(2);
/// The most records one connection may bring in [`RECORDS_PER`].
const MAX_RECORDS: u32 = 64;
const RECORDS_PER: Duration = Duration::from_secs(10);
/// Connections one player may have open here at once: a second try beside the first, and theirs beside mine.
const MAX_CONNS: usize = 4;
/// The datagrams that wait for the thread.
const QUEUE: usize = 256;
/// The thread looks at its commands at least this often; a wake-up is only a hint.
const MAX_WAIT: Duration = Duration::from_millis(500);

/// A record's kind, then its length (2 bytes, big-endian), then its bytes. An unknown kind is skipped.
const K_HELLO: u8 = 1;
const K_SAY: u8 = 2;
const HEAD: usize = 3;
/// The longest hello a build of any version may send.
const MAX_HELLO: usize = 256;

/// Why a connection closed, as its code.
const LEFT: u32 = 0;
const DOUBLE: u32 = 1;
const OTHER_GAME: u32 = 2;
const FAULT: u32 = 3;

/// Someone to keep a connection with.
#[derive(Clone, PartialEq, Eq)]
pub struct Peer {
    pub key: PeerId,
    /// The secrets the two games share, the likeliest to be taken first. Without one there is no connection.
    pub secrets: Vec<[u8; 32]>,
    /// Where to look for them. With none, only their own dial makes the link.
    pub addrs: Vec<SocketAddr>,
}

/// Never the secrets: logs are shared.
impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Peer({:?}, {} secrets, {:?})", self.key, self.secrets.len(), self.addrs)
    }
}

/// A link that is up, as the app reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Up {
    /// Where their packets come from now: a new connection there gets in while the link is up.
    pub at: SocketAddr,
    /// This machine opened it.
    pub mine: bool,
    /// Where they say they see this machine. Their word only.
    pub seen_at: SocketAddr,
    /// What their app said last; `None` until it has.
    pub said: Option<Arc<[u8]>>,
}

/// The first record on each side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hello {
    /// Drawn at each start of the game: two games under one key differ in it.
    game: [u8; 8],
    /// Nobody from outside its own network has reached this machine since its start.
    unreached: bool,
    /// Where the other side's packets come from.
    you_at: SocketAddr,
}

impl Hello {
    fn encode(&self) -> Vec<u8> {
        let mut b = self.game.to_vec();
        b.push(u8::from(self.unreached));
        match self.you_at.ip() {
            IpAddr::V4(ip) => {
                b.push(4);
                b.extend_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                b.push(6);
                b.extend_from_slice(&ip.octets());
            }
        }
        b.extend_from_slice(&self.you_at.port().to_be_bytes());
        b
    }

    /// Bytes past these are a later build's and are left alone, as are flags this one doesn't know.
    fn decode(b: &[u8]) -> Option<Hello> {
        let game = b.get(..8)?.try_into().ok()?;
        let unreached = b.get(8)? & 1 != 0;
        let (ip, rest): (IpAddr, &[u8]) = match b.get(9)? {
            4 => (<[u8; 4]>::try_from(b.get(10..14)?).ok()?.into(), &b[14..]),
            6 => (<[u8; 16]>::try_from(b.get(10..26)?).ok()?.into(), &b[26..]),
            _ => return None,
        };
        let port = u16::from_be_bytes(rest.get(..2)?.try_into().ok()?);
        Some(Hello { game, unreached, you_at: SocketAddr::new(ip, port) })
    }
}

/// What the app wants a player to have ([`Standing::say`]).
struct Say {
    anywhere: Arc<[u8]>,
    there: Option<(IpAddr, Arc<[u8]>)>,
}

/// One player.
struct PeerState {
    secrets: Vec<[u8; 32]>,
    addrs: Vec<SocketAddr>,
    /// What the app wants them to have.
    say: Option<Say>,
    /// The connection whose word counts and which is up for the app.
    current: Option<ConnectionHandle>,
    /// When to look for them next, since when they have been looked for, and how many times.
    next: HostTime,
    since: Option<HostTime>,
    slow: u32,
    tries: usize,
}

struct Conn {
    q: Connection,
    peer: PeerId,
    /// This machine dialled it.
    mine: bool,
    since: HostTime,
    /// Both keys are proved.
    confirmed: bool,
    hello: Hello,
    theirs: Option<Hello>,
    /// The order in which connections became ready ([`Conn::ready`]).
    order: u64,
    out: Option<StreamId>,
    unsent: BytesMut,
    /// What was last put into `unsent` of what the app says, and when.
    told: Option<Arc<[u8]>>,
    told_at: Option<HostTime>,
    inbound: Option<StreamId>,
    got: Vec<u8>,
    said: Option<Arc<[u8]>>,
    /// The records of the window that began then.
    records: (HostTime, u32),
    /// Asked to answer since then, and the acknowledgements it had by then.
    probe: Option<(HostTime, u64)>,
    closed: bool,
    /// They closed it because another game of this player's is linked to them.
    waits: bool,
}

impl Conn {
    /// Its hello is here, so it can carry what the app says.
    fn ready(&self) -> bool {
        self.theirs.is_some() && !self.closed
    }

    fn close(&mut self, t: Instant, code: u32) {
        if !self.closed {
            self.closed = true;
            self.q.close(t, VarInt::from_u32(code), bytes::Bytes::new());
        }
    }

    fn put(&mut self, kind: u8, b: &[u8]) {
        let Ok(len) = u16::try_from(b.len()) else { return };
        self.unsent.extend_from_slice(&[kind]);
        self.unsent.extend_from_slice(&len.to_be_bytes());
        self.unsent.extend_from_slice(b);
    }
}

fn tls<E: std::fmt::Display>(e: E) -> CoreError {
    CoreError::Tls(e.to_string())
}

/// The standing connections' core (module doc).
pub struct Standing {
    identity: Identity,
    rng: &'static dyn Random,
    ids: MuxIds,
    endpoint: Endpoint,
    transport: Arc<TransportConfig>,
    game: [u8; 8],
    /// Nobody from outside this machine's own network has reached it since its start.
    unreached: bool,
    peers: BTreeMap<PeerId, PeerState>,
    conns: HashMap<ConnectionHandle, Conn>,
    owned: HashMap<ConnectionHandle, Vec<[u8; Cids::LEN]>>,
    out: VecDeque<Transmit>,
    order: u64,
    dropped: u64,
    base: Instant,
    origin: Option<HostTime>,
    now: HostTime,
}

impl Standing {
    /// `ids` are its place's on the socket ([`crate::mux::Mux::register_standing`]); `seed` seeds quinn's own randomness.
    pub fn new(
        identity: Identity,
        ids: MuxIds,
        rng: &'static dyn Random,
        seed: [u8; 32],
    ) -> Result<Standing, CoreError> {
        let mut ecfg = EndpointConfig::new(ids.reset.clone());
        let claim = ids.claim.clone();
        ecfg.cid_generator(move || Box::new(Cids::with_claim(rng, claim.clone())));
        // As the sessions' (core.rs): the status query's prefix relies on QUIC's fixed bit.
        ecfg.grease_quic_bit(false);
        let mut t = TransportConfig::default();
        t.max_concurrent_uni_streams(VarInt::from_u32(1))
            .max_concurrent_bidi_streams(VarInt::from_u32(0))
            .keep_alive_interval(Some(T_KEEPALIVE))
            .max_idle_timeout(IdleTimeout::try_from(T_IDLE).ok())
            .datagram_receive_buffer_size(None)
            .stream_receive_window(VarInt::from_u32(4 * MAX_SAY as u32))
            .receive_window(VarInt::from_u32(4 * MAX_SAY as u32))
            .send_window(4 * MAX_SAY as u64)
            // A few small packets a minute gain nothing from a larger one.
            .mtu_discovery_config(None);
        let transport = Arc::new(t);
        let p = pe_net_crypto::provider_with(rng);
        let ck = identity.certified_key(&p).map_err(tls)?;
        let mut sc = rustls::ServerConfig::builder_with_provider(p)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(tls)?
            .with_client_cert_verifier(Arc::new(AnyPeerKey))
            .with_cert_resolver(Arc::new(rustls::server::AlwaysResolvesServerRawPublicKeys::new(ck)));
        sc.alpn_protocols = vec![ALPN.to_vec()];
        let mut server = ServerConfig::new(Arc::new(QuicServerConfig::new(sc).map_err(tls)?), ids.token.clone());
        server.transport_config(transport.clone());
        let endpoint = Endpoint::new(Arc::new(ecfg), Some(Arc::new(server)), true, Some(seed));
        let mut game = [0; 8];
        rng.as_secure_random().fill(&mut game).map_err(|_| CoreError::Tls("no randomness".into()))?;
        Ok(Standing {
            identity,
            rng,
            ids,
            endpoint,
            transport,
            game,
            unreached: true,
            peers: BTreeMap::new(),
            conns: HashMap::new(),
            owned: HashMap::new(),
            out: VecDeque::new(),
            order: 0,
            dropped: 0,
            base: Instant::now(),
            origin: None,
            now: HostTime(i64::MIN),
        })
    }

    pub fn me(&self) -> PeerId {
        MemberKey(self.identity.public())
    }

    /// Everyone to keep a connection with, from now on, at most [`MAX_PEERS`]. Someone no longer listed is closed as if
    /// this game had stopped.
    pub fn set_peers(&mut self, now: HostTime, peers: Vec<Peer>) {
        let t = self.inst(now);
        let me = self.me();
        let mut next = BTreeMap::new();
        for p in peers.into_iter().filter(|p| p.key != me && !p.secrets.is_empty()) {
            if next.len() >= MAX_PEERS || next.contains_key(&p.key) {
                continue;
            }
            let mut addrs = p.addrs;
            addrs.truncate(MAX_ADDRS);
            let state = match self.peers.remove(&p.key) {
                Some(mut s) => {
                    // Somewhere new to look, or a new secret to say: worth a look now.
                    if addrs.iter().any(|a| !s.addrs.contains(a)) || p.secrets.iter().any(|x| !s.secrets.contains(x)) {
                        (s.next, s.since, s.slow) = (now, None, 0);
                    }
                    (s.addrs, s.secrets) = (addrs, p.secrets);
                    s
                }
                None => PeerState {
                    secrets: p.secrets,
                    addrs,
                    say: None,
                    current: None,
                    next: now,
                    since: None,
                    slow: 0,
                    tries: 0,
                },
            };
            next.insert(p.key, state);
        }
        self.peers = next;
        for c in self.conns.values_mut().filter(|c| !self.peers.contains_key(&c.peer)) {
            c.close(t, LEFT);
        }
        self.drive(now);
    }

    /// What `peer` is to have from now on: the newest goes out when it can, on this link and on every later one. `there` is
    /// what they have instead while their packets come from that address, for what depends on where they are: a link from
    /// elsewhere, or one that moves, gets `anywhere`. `false` if either is over [`MAX_SAY`] or they aren't listed.
    pub fn say(&mut self, now: HostTime, peer: &PeerId, anywhere: Vec<u8>, there: Option<(IpAddr, Vec<u8>)>) -> bool {
        let fits = anywhere.len() <= MAX_SAY && there.as_ref().is_none_or(|(_, b)| b.len() <= MAX_SAY);
        let Some(p) = self.peers.get_mut(peer).filter(|_| fits) else { return false };
        p.say = Some(Say { anywhere: anywhere.into(), there: there.map(|(ip, b)| (ip, b.into())) });
        self.drive(now);
        true
    }

    /// Look for everyone who isn't linked, now (the player opened the page that shows them).
    pub fn look(&mut self, now: HostTime) {
        for p in self.peers.values_mut().filter(|p| p.current.is_none()) {
            (p.next, p.since, p.slow) = (now, None, 0);
        }
        self.drive(now);
    }

    /// The links that are up.
    pub fn up(&self) -> BTreeMap<PeerId, Up> {
        let link = |h: ConnectionHandle| {
            let c = self.conns.get(&h).filter(|c| c.ready())?;
            let seen_at = c.theirs?.you_at;
            Some(Up { at: c.q.remote_address(), mine: c.mine, seen_at, said: c.said.clone() })
        };
        self.peers.iter().filter_map(|(k, p)| Some((*k, link(p.current?)?))).collect()
    }

    /// First packets dropped unanswered, for want of a proof.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// This game stops: every player is told, so nobody waits for [`T_IDLE`]. The packets are in
    /// [`Standing::poll_transmit`] when this returns.
    pub fn close_all(&mut self, now: HostTime) {
        self.set_peers(now, Vec::new());
    }

    fn inst(&mut self, now: HostTime) -> Instant {
        self.now = self.now.max(now);
        let o = *self.origin.get_or_insert(now);
        self.base + Duration::from_nanos(u64::try_from(self.now.0 - o.0).unwrap_or(0))
    }

    fn host(&self, t: Instant) -> HostTime {
        self.origin.unwrap_or(HostTime(0)).plus(t.saturating_duration_since(self.base))
    }

    /// The listed player whose secret `dcid` proves, if one's does.
    fn proved(&self, dcid: &[u8]) -> Option<PeerId> {
        let known = |p: &PeerState| p.secrets.iter().any(|s| Cids::standing_proved(dcid, STANDING, s));
        self.peers.iter().find(|(_, p)| known(p)).map(|(k, _)| *k)
    }

    /// A datagram the socket's reader handed this core.
    pub fn handle_datagram(&mut self, now: HostTime, from: SocketAddr, data: &[u8]) {
        // Who may be answered at all is settled before quinn sees a new connection's packet.
        if let Some(dcid) = first_id(data)
            && self.proved(dcid).is_none()
        {
            self.dropped += 1;
            return;
        }
        let t = self.inst(now);
        let mut buf = Vec::new();
        match self.endpoint.handle(t, from, None, None, BytesMut::from(data), &mut buf) {
            Some(DatagramEvent::NewConnection(inc)) => {
                self.settle_ids(None);
                let peer = self.proved(inc.orig_dst_cid());
                let open = |k: &PeerId| self.conns.values().filter(|c| c.peer == *k && !c.closed).count();
                let Some(peer) = peer.filter(|k| open(k) < MAX_CONNS) else {
                    self.endpoint.ignore(inc);
                    self.settle_ids(None);
                    return;
                };
                match self.endpoint.accept(inc, t, &mut buf, None) {
                    Ok((h, q)) => {
                        self.add(h, q, peer, false, now);
                        self.settle_ids(Some(h));
                    }
                    Err(e) => {
                        if let Some(tx) = e.response {
                            self.out.push_back(Transmit { to: tx.destination, bytes: buf[..tx.size].to_vec() });
                        }
                    }
                }
            }
            Some(DatagramEvent::ConnectionEvent(h, ev)) => {
                if let Some(c) = self.conns.get_mut(&h) {
                    c.q.handle_event(ev);
                }
            }
            Some(DatagramEvent::Response(tx)) => {
                self.out.push_back(Transmit { to: tx.destination, bytes: buf[..tx.size].to_vec() })
            }
            None => {}
        }
        self.settle_ids(None);
        self.drive(now);
    }

    pub fn handle_timeout(&mut self, now: HostTime) {
        let t = self.inst(now);
        for c in self.conns.values_mut() {
            if c.q.poll_timeout().is_some_and(|d| d <= t) {
                c.q.handle_timeout(t);
            }
        }
        self.drive(now);
    }

    pub fn poll_transmit(&mut self) -> Option<Transmit> {
        self.out.pop_front()
    }

    /// When to call [`Standing::handle_timeout`] next.
    pub fn poll_timeout(&mut self) -> Option<HostTime> {
        let quinn = self.conns.values_mut().filter_map(|c| c.q.poll_timeout()).min().map(|t| self.host(t));
        let open = || self.conns.values().filter(|c| !c.closed);
        let tries = open().filter(|c| c.theirs.is_none()).map(|c| c.since.plus(T_TRY)).min();
        let probes = open().filter_map(|c| c.probe).map(|(at, _)| at.plus(T_PROBE)).min();
        let says = open()
            .filter(|c| c.ready() && c.unsent.is_empty() && self.owed(c))
            .filter_map(|c| c.told_at)
            .map(|at| at.plus(SAY_EVERY))
            .min();
        let free = self.looking() < MAX_TRIES;
        let looks = self.peers.iter().filter(|(k, p)| free && self.wanted(k, p)).map(|(_, p)| p.next).min();
        [quinn, tries, probes, says, looks].into_iter().flatten().min()
    }

    /// What the app wants `c`'s player to have, where they are now.
    fn due(&self, c: &Conn) -> Option<&Arc<[u8]>> {
        let say = self.peers.get(&c.peer)?.say.as_ref()?;
        let there = say.there.as_ref().filter(|(ip, _)| *ip == c.q.remote_address().ip());
        Some(there.map_or(&say.anywhere, |(_, b)| b))
    }

    /// Whether that is something `c` hasn't been given.
    fn owed(&self, c: &Conn) -> bool {
        self.due(c).is_some_and(|say| Some(say) != c.told.as_ref())
    }

    /// How many players are being tried now.
    fn looking(&self) -> usize {
        self.peers.keys().filter(|k| self.trying(k)).count()
    }

    fn trying(&self, k: &PeerId) -> bool {
        self.conns.values().any(|c| c.peer == *k && c.mine && c.theirs.is_none() && !c.closed)
    }

    /// Whether `k` is to be looked for: known somewhere, and neither linked nor being tried.
    fn wanted(&self, k: &PeerId, p: &PeerState) -> bool {
        !p.addrs.is_empty() && !self.conns.values().any(|c| c.peer == *k && !c.closed)
    }

    fn add(&mut self, h: ConnectionHandle, q: Connection, peer: PeerId, mine: bool, now: HostTime) {
        let hello = Hello { game: self.game, unreached: self.unreached, you_at: q.remote_address() };
        let c = Conn {
            q,
            peer,
            mine,
            since: now,
            confirmed: false,
            hello,
            theirs: None,
            order: 0,
            out: None,
            unsent: BytesMut::new(),
            told: None,
            told_at: None,
            inbound: None,
            got: Vec::new(),
            said: None,
            records: (now, 0),
            probe: None,
            closed: false,
            waits: false,
        };
        self.conns.insert(h, c);
    }

    /// The ids quinn drew since the last call are `h`'s, or, with none, nobody's (core.rs `settle_ids`).
    fn settle_ids(&mut self, h: Option<ConnectionHandle>) {
        let fresh = self.ids.ledger.take_fresh();
        match h {
            Some(h) if self.conns.contains_key(&h) => self.owned.entry(h).or_default().extend(fresh),
            Some(h) => {
                let mut ids = self.owned.remove(&h).unwrap_or_default();
                ids.extend(fresh);
                self.ids.ledger.release(&ids);
            }
            None => self.ids.ledger.release(&fresh),
        }
    }

    /// Try to reach whoever is due.
    fn look_around(&mut self, now: HostTime) {
        let due: Vec<PeerId> =
            self.peers.iter().filter(|(k, p)| p.next <= now && self.wanted(k, p)).map(|(k, _)| *k).collect();
        for k in due {
            if self.looking() >= MAX_TRIES {
                break;
            }
            let Some(p) = self.peers.get_mut(&k) else { continue };
            // A secret they no longer know fails without a word, so the next try says the next one.
            let secret = p.secrets[p.tries % p.secrets.len()];
            let addrs = p.addrs.clone();
            p.tries = p.tries.wrapping_add(1);
            let since = *p.since.get_or_insert(now);
            p.next = if now < since.plus(QUICK_FOR) {
                now.plus(QUICK)
            } else {
                let wait = SLOW.saturating_mul(1 << p.slow.min(5)).min(SLOWEST);
                p.slow = p.slow.saturating_add(1);
                now.plus(wait)
            };
            for a in addrs {
                self.dial(now, k, a, secret);
            }
        }
    }

    fn dial(&mut self, now: HostTime, peer: PeerId, addr: SocketAddr, secret: [u8; 32]) {
        let t = self.inst(now);
        let cfg = || {
            let p = pe_net_crypto::provider_with(self.rng);
            let ck = self.identity.certified_key(&p).ok()?;
            let mut cc = rustls::ClientConfig::builder_with_provider(p)
                .with_protocol_versions(&[&rustls::version::TLS13])
                .ok()?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(PinnedKey::new(&peer.0).ok()?))
                .with_client_cert_resolver(Arc::new(rustls::client::AlwaysResolvesClientRawPublicKeys::new(ck)));
            cc.alpn_protocols = vec![ALPN.to_vec()];
            let mut cfg = ClientConfig::new(Arc::new(QuicClientConfig::new(cc).ok()?));
            cfg.initial_dst_cid_provider(Cids::initial_dcid_standing(self.rng, STANDING, secret));
            cfg.transport_config(self.transport.clone());
            Some(cfg)
        };
        let Some(cfg) = cfg() else { return };
        match self.endpoint.connect(t, cfg, addr, "pe") {
            Ok((h, q)) => {
                self.add(h, q, peer, true, now);
                self.settle_ids(Some(h));
            }
            Err(_) => self.settle_ids(None),
        }
    }

    fn drive(&mut self, now: HostTime) {
        let t = self.inst(now);
        self.look_around(now);
        // First what came in on each, then which of a player's connections counts, then what goes out.
        for h in self.handles() {
            self.take_in(now, t, h);
            self.settle_ids(Some(h));
        }
        for k in self.peers.keys().copied().collect::<Vec<_>>() {
            self.settle(now, t, k);
        }
        for h in self.handles() {
            self.send_out(now, t, h);
            self.settle_ids(Some(h));
        }
    }

    fn handles(&self) -> Vec<ConnectionHandle> {
        let mut h: Vec<ConnectionHandle> = self.conns.keys().copied().collect();
        h.sort_by_key(|h| h.0);
        h
    }

    /// quinn's own events for a connection, both ways.
    fn relay(endpoint: &mut Endpoint, h: ConnectionHandle, c: &mut Conn) {
        while let Some(ev) = c.q.poll_endpoint_events() {
            if let Some(back) = endpoint.handle_event(h, ev) {
                c.q.handle_event(back);
            }
        }
    }

    fn take_in(&mut self, now: HostTime, t: Instant, h: ConnectionHandle) {
        let Some(c) = self.conns.get_mut(&h) else { return };
        Self::relay(&mut self.endpoint, h, c);
        while let Some(e) = c.q.poll() {
            match e {
                Event::Connected => {
                    // The proof said who dials; the key must say the same. A dial of mine pinned it already.
                    if crate::core::peer_key(&c.q) != Some(c.peer) {
                        c.close(t, FAULT);
                        continue;
                    }
                    c.confirmed = true;
                    if !c.mine && !Visibility::Lan.admits(c.q.remote_address().ip()) {
                        self.unreached = false;
                    }
                    let hello = c.hello.encode();
                    c.put(K_HELLO, &hello);
                }
                Event::ConnectionLost { reason } => {
                    c.closed = true;
                    c.waits = matches!(reason, ConnectionError::ApplicationClosed(a)
                        if a.error_code == VarInt::from_u32(OTHER_GAME));
                }
                Event::Stream(StreamEvent::Opened { dir: Dir::Uni }) => {
                    if let Some(id) = c.q.streams().accept(Dir::Uni) {
                        c.inbound = Some(id);
                    }
                }
                _ => {}
            }
        }
        if c.confirmed && !c.closed && !read_records(c, now, &mut self.order) {
            c.close(t, FAULT);
        }
        // A try that came to nothing. A connection of theirs gets as long.
        if !c.closed && c.theirs.is_none() && now >= c.since.plus(T_TRY) {
            c.close(t, LEFT);
        }
    }

    /// Which of `k`'s connections counts, and what becomes of the others (module doc).
    fn settle(&mut self, now: HostTime, t: Instant, k: PeerId) {
        let mut ready: Vec<(u64, ConnectionHandle)> =
            self.conns.iter().filter(|(_, c)| c.peer == k && c.ready()).map(|(h, c)| (c.order, *h)).collect();
        ready.sort_unstable_by_key(|(o, _)| *o);
        let Some(p) = self.peers.get_mut(&k) else { return };
        let was = p.current;
        let mut current = was.filter(|h| ready.iter().any(|(_, x)| x == h));
        if let Some(h) = was.filter(|_| current.is_none()) {
            // Lost: look again soon, unless this player's other game is linked to them.
            let waits = self.conns.get(&h).is_some_and(|c| c.waits);
            let wait = if waits { SLOW } else { Duration::from_secs(1) };
            (p.next, p.since, p.slow) = (now.plus(wait), None, 0);
        }
        let mut probed = None;
        for (_, h) in ready {
            let Some(cur) = current else {
                current = Some(h);
                continue;
            };
            if h == cur {
                continue;
            }
            let (Some(a), Some(b)) = (self.conns.get(&cur), self.conns.get(&h)) else { continue };
            let same_game = a.theirs.map(|x| x.game) == b.theirs.map(|x| x.game);
            if same_game && !a.mine && !b.mine {
                // Both are theirs: which to close is theirs to say, and they dialled the newer for want of the older.
                current = Some(h);
                continue;
            }
            // Another game waits for the first one's link to end. Of my own two, the first stays.
            let (keep, lose) =
                if !same_game || a.mine == b.mine || prefers(a, b, self.me()) { (cur, h) } else { (h, cur) };
            let code = if same_game { DOUBLE } else { OTHER_GAME };
            let Some(c) = self.conns.get_mut(&keep) else { continue };
            probed = Some(keep);
            let acks = c.q.stats().frame_rx.acks;
            match c.probe {
                None => {
                    c.q.ping();
                    c.probe = Some((now, acks));
                    break;
                }
                Some((_, before)) if acks > before => {
                    c.probe = None;
                    if let Some(l) = self.conns.get_mut(&lose) {
                        l.close(t, code);
                    }
                    current = Some(keep);
                }
                Some((at, _)) if now >= at.plus(T_PROBE) => {
                    c.probe = None;
                    c.close(t, LEFT);
                    current = Some(lose);
                }
                // One question at a time: which of a third one's pair stays may hang on its answer.
                Some(_) => break,
            }
        }
        // A question whose other connection ended by itself has no use left.
        for (h, c) in self.conns.iter_mut().filter(|(_, c)| c.peer == k) {
            if probed != Some(*h) {
                c.probe = None;
            }
        }
        // My other tries to someone who is linked now have nothing left to find.
        if current.is_some() {
            for c in self.conns.values_mut().filter(|c| c.peer == k && c.mine && c.theirs.is_none() && !c.confirmed) {
                c.close(t, LEFT);
            }
        }
        if let Some(p) = self.peers.get_mut(&k) {
            p.current = current;
            if current.is_some() {
                p.since = None;
            }
        }
    }

    fn send_out(&mut self, now: HostTime, t: Instant, h: ConnectionHandle) {
        let owed = self.conns.get(&h).filter(|c| self.owed(c)).and_then(|c| self.due(c)).cloned();
        let Some(c) = self.conns.get_mut(&h) else { return };
        if let Some(say) = owed
            && c.ready()
            && c.unsent.is_empty()
            && c.told_at.is_none_or(|at| now >= at.plus(SAY_EVERY))
        {
            c.put(K_SAY, &say);
            (c.told, c.told_at) = (Some(say), Some(now));
        }
        if c.confirmed && !c.closed && !c.unsent.is_empty() {
            if c.out.is_none() {
                c.out = c.q.streams().open(Dir::Uni);
            }
            if let Some(id) = c.out
                && let Ok(n) = c.q.send_stream(id).write(&c.unsent)
            {
                let _ = c.unsent.split_to(n);
            }
        }
        loop {
            let mut buf = Vec::new();
            match c.q.poll_transmit(t, 1, &mut buf) {
                Some(tx) => self.out.push_back(Transmit { to: tx.destination, bytes: buf[..tx.size].to_vec() }),
                None => break,
            }
        }
        Self::relay(&mut self.endpoint, h, c);
        if c.q.is_drained() {
            self.conns.remove(&h);
        }
    }
}

/// Of one connection each side dialled, whether `a` stays rather than `b`. Both sides have both hellos on both, so they
/// choose alike: when exactly one of the two says nobody has reached it, the one it dialled, since that one survives its
/// router giving it another outside port; else the one dialled by the lower key.
fn prefers(a: &Conn, b: &Conn, me: PeerId) -> bool {
    // A machine may say something else on each: what both said on the one with the lower mark counts.
    let said = if crate::core::dup_tag(&a.q) <= crate::core::dup_tag(&b.q) { a } else { b };
    let (mine, theirs) = (said.hello.unreached, said.theirs.is_some_and(|h| h.unreached));
    let my_dial = if mine != theirs { mine } else { me < a.peer };
    a.mine == my_dial
}

/// The first connection id a client picked, of a packet that may start a connection (RFC 9000 17.2): what the proof is in.
/// Any other packet belongs to a connection this core has, or to none.
fn first_id(data: &[u8]) -> Option<&[u8]> {
    let first = *data.first()?;
    if first & 0x80 == 0 || !matches!((first >> 4) & 0x3, 0 | 1) {
        return None;
    }
    let len = usize::from(*data.get(5)?);
    let id = data.get(6..6 + len)?;
    // An id of this machine's own making: the client goes on with it once the server has answered.
    (id.len() != Cids::LEN).then_some(id)
}

/// Take in what has come on `c`'s one stream: `false` if it breaks a bound.
fn read_records(c: &mut Conn, now: HostTime, order: &mut u64) -> bool {
    let Some(id) = c.inbound else { return true };
    let mut fine = true;
    {
        let mut rs = c.q.recv_stream(id);
        let Ok(mut chunks) = rs.read(true) else { return true };
        loop {
            match chunks.next(usize::MAX) {
                Ok(Some(ch)) => c.got.extend_from_slice(&ch.bytes),
                Err(quinn_proto::ReadError::Blocked) => break,
                // The stream lasts as long as the connection.
                Ok(None) | Err(_) => {
                    fine = false;
                    break;
                }
            }
        }
        let _ = chunks.finalize();
    }
    if !fine {
        return false;
    }
    let mut at = 0;
    loop {
        let Some(head) = c.got.get(at..at + HEAD) else { break };
        let (kind, len) = (head[0], usize::from(u16::from_be_bytes([head[1], head[2]])));
        let most = if c.theirs.is_none() { MAX_HELLO } else { MAX_SAY };
        // The first is the hello, and there is one.
        if len > most || (kind == K_HELLO) != c.theirs.is_none() {
            return false;
        }
        let Some(body) = c.got.get(at + HEAD..at + HEAD + len) else { break };
        if now >= c.records.0.plus(RECORDS_PER) {
            c.records = (now, 0);
        }
        c.records.1 += 1;
        if c.records.1 > MAX_RECORDS {
            return false;
        }
        match kind {
            K_HELLO => {
                let Some(h) = Hello::decode(body) else { return false };
                c.theirs = Some(h);
                *order += 1;
                c.order = *order;
            }
            K_SAY => c.said = Some(body.into()),
            _ => {}
        }
        at += HEAD + len;
    }
    c.got.drain(..at);
    true
}

/// What the app asks of the thread.
enum Cmd {
    Peers(Vec<Peer>),
    Say(PeerId, Vec<u8>, Option<(IpAddr, Vec<u8>)>),
    Look,
}

/// The standing connections on a thread of their own, on the machine's one socket. Dropping it says goodbye to everyone
/// and leaves the socket.
pub struct Handle {
    cmds: Option<Sender<Cmd>>,
    wake: std::sync::mpsc::SyncSender<Datagram>,
    up: Arc<Mutex<BTreeMap<PeerId, Up>>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Handle {
    /// Runs them at `place` ([`crate::mux::Mux::register_standing`]).
    pub fn spawn(identity: Identity, mut place: MuxSession, clock: HostClock) -> std::io::Result<Handle> {
        let rng = pe_net_crypto::random::os();
        let mut seed = [0; 32];
        rng.as_secure_random().fill(&mut seed).map_err(|_| std::io::Error::other("no randomness"))?;
        let core = Standing::new(identity, place.ids(), rng, seed).map_err(std::io::Error::other)?;
        let inbox = place.take_inbox().ok_or_else(|| std::io::Error::other("the place's channel was taken"))?;
        let (cmds, rx) = channel();
        let (up, wake) = (Arc::new(Mutex::new(BTreeMap::new())), place.waker());
        let shown = up.clone();
        let join = std::thread::Builder::new()
            .name("pe-standing".into())
            .spawn(move || run(core, &place, &inbox, &clock, &rx, &shown))?;
        Ok(Handle { cmds: Some(cmds), wake, up, join: Some(join) })
    }

    /// The channel its place needs ([`crate::mux::Mux::register_standing`]).
    pub const QUEUE: usize = QUEUE;

    fn send(&self, c: Cmd) {
        if let Some(tx) = &self.cmds
            && tx.send(c).is_ok()
        {
            self.nudge();
        }
    }

    /// A full channel is a thread that is awake.
    fn nudge(&self) {
        let from = SocketAddr::from(([0, 0, 0, 0], 0));
        let _ = self.wake.try_send(Datagram { data: Vec::new(), from, at: Instant::now() });
    }

    /// [`Standing::set_peers`].
    pub fn set_peers(&self, peers: Vec<Peer>) {
        self.send(Cmd::Peers(peers));
    }

    /// [`Standing::say`].
    pub fn say(&self, peer: PeerId, anywhere: Vec<u8>, there: Option<(IpAddr, Vec<u8>)>) {
        self.send(Cmd::Say(peer, anywhere, there));
    }

    /// [`Standing::look`].
    pub fn look(&self) {
        self.send(Cmd::Look);
    }

    /// The links that are up ([`Standing::up`]).
    pub fn up(&self) -> BTreeMap<PeerId, Up> {
        self.up.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether the thread runs: it ends by itself when its socket is given up ([`crate::mux::Mux::retire`]).
    pub fn running(&self) -> bool {
        self.join.as_ref().is_some_and(|j| !j.is_finished())
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.cmds = None;
        self.nudge();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn run(
    mut core: Standing,
    place: &MuxSession,
    inbox: &Receiver<Datagram>,
    clock: &HostClock,
    cmds: &Receiver<Cmd>,
    shown: &Mutex<BTreeMap<PeerId, Up>>,
) {
    let socket = place.socket();
    let send = |core: &mut Standing| {
        while let Some(t) = core.poll_transmit() {
            // A send that fails is a lost packet.
            let _ = socket.send_to(&t.bytes, t.to);
        }
    };
    let mut last = BTreeMap::new();
    while !place.retired() {
        let now = clock();
        loop {
            match cmds.try_recv() {
                Ok(Cmd::Peers(p)) => core.set_peers(now, p),
                Ok(Cmd::Say(k, b, there)) => {
                    core.say(now, &k, b, there);
                }
                Ok(Cmd::Look) => core.look(now),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    core.close_all(now);
                    send(&mut core);
                    shown.lock().unwrap_or_else(|e| e.into_inner()).clear();
                    return;
                }
            }
        }
        if core.poll_timeout().is_some_and(|t| t <= now) {
            core.handle_timeout(now);
        }
        send(&mut core);
        let up = core.up();
        if up != last {
            *shown.lock().unwrap_or_else(|e| e.into_inner()) = up.clone();
            last = up;
        }
        let until = core
            .poll_timeout()
            .map_or(MAX_WAIT, |t| Duration::from_nanos(u64::try_from(t.0.saturating_sub(now.0)).unwrap_or(0)));
        let mut next = inbox.recv_timeout(until.clamp(Duration::from_millis(1), MAX_WAIT));
        // At most a queue's worth, so a flood leaves the commands their turn.
        for _ in 0..QUEUE {
            match next {
                Ok(d) if d.data.is_empty() => {}
                Ok(d) => core.handle_datagram(clock(), d.from, &d.data),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    shown.lock().unwrap_or_else(|e| e.into_inner()).clear();
                    return;
                }
            }
            next = inbox.try_recv().map_err(|e| match e {
                TryRecvError::Empty => RecvTimeoutError::Timeout,
                TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
            });
        }
    }
    // The socket has gone bad, so there is nobody to say goodbye to.
    shown.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
mod tests;
