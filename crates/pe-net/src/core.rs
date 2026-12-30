//! `Core` (transport.md 7): everything above the socket, sans-IO. It holds quinn-proto's endpoint and
//! connections, each link's lanes, and the connection lifecycle (6). It takes time and bytes in and gives bytes
//! and events out, so the harness drives exactly this code.
//!
//! **Built so far:** dialling an invite's addresses `T_stagger` apart (6.2) and the reply code's dial back; one
//! connection per peer, by the lower-client-key rule (6.2); the hello and its guards on both sides (6.3);
//! admission by the app and the welcome (6.4); the lanes over QUIC DATAGRAM frames and unidirectional streams
//! (3); the close reasons (6.6); seam S4's `Transport`.
//!
//! **The budget** (4): datagrams go to quinn only while its send buffer has room, so priority holds above it
//! (4.2); redundant rides follow the ride gate; Bulk streams start and continue only under the delay guard (4.3),
//! Repair streams whenever their share of the stream credit allows.
//!
//! **The clock** (5): every connected peer gets a clock ping each `T_sample` (`T_sample_fast` while converging),
//! answered with the session time; the answers are the clock's samples, and it ticks at the same cadence. A
//! joiner begins converging on the welcome and starts its frame clock when it is ready.
//!
//! **Link states** (6.5): Degraded after `T_degraded` with nothing received, Up again when traffic resumes.
//!
//! **The mesh** (6.7): a joiner dials every member its welcome names. A member whose link to a peer comes up
//! introduces it to every other peer it is up with, and them to it, with rendezvous records; both sides of each
//! pair then dial at once, and the lower-client-key rule keeps one connection.
//!
//! **Not yet:**
//! Degraded, keep-alive state and address changes (6.5); the rendezvous (6.7).
//!
//! **The browse connection** (6.9; Q6): a connection of the `pe-browse/1` ALPN, offered only while the app says
//! browsable ([`Core::set_browsable`]), is never a peer. At its handshake it leaves `conns` for `browse`, a map of its
//! own with none of a member link's state; requests and replies, their bounds and limits, and the browse gate
//! (4.4) are its whole life.
//!
//! **The welcome exchange** (6.4, 6.5): lane traffic is closed both ways until it completes, and each side opens
//! so that nothing is sent before the other side takes it in:
//! - the role comes from [`Core::set_member`], fixed per connection when it is confirmed, but for a joiner's connections
//!   nobody has welcomed yet, which become a member's with it;
//! - a member opens nothing before its own `admit`: then it sends the welcome and opens its receive side;
//! - a joiner that gets a welcome opens both sides and answers with an "up" record, on which the member opens its
//!   send side. Between two members, each opens its send side once it has both admitted and been welcomed;
//! - a link is Up when both sides are open. `T_welcome` closes a connection that doesn't get there.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use pe_net_crypto::Random;
use pe_net_crypto::identity::{AnyPeerKey, Identity, Invite, PinnedKey, Reply, peer_id_of};
use pe_net_crypto::quinn::{Cids, QuicClientConfig, QuicServerConfig, ResetKey, TokenKey};
use pe_net_crypto::status::Visibility;
use pe_seams::{
    HostTime, Lane, LinkState, LinkStats, MemberKey, NetEvent, PeerGame, PeerId, Received, SimRate, Transport,
};
use quinn_proto::{
    ClientConfig, Connection, ConnectionError, ConnectionHandle, DatagramEvent, Dir, Endpoint, EndpointConfig, Event,
    IdleTimeout, ServerConfig, StreamEvent, StreamId, TransportConfig, VarInt,
};

use crate::browse;
use crate::budget::{Budget, BudgetParams};
use crate::clock::{Clock, ClockEvent, ClockFault, ClockParams, Sample, SharedClock};
use crate::lanes::{Control, LaneParams, Link, Reader, put_varint};
use crate::lifecycle::{
    CloseCode, Hello, MAX_HELLO, MAX_RENDEZVOUS, MAX_WELCOME, Refusal, Welcome, decode_rendezvous, encode_rendezvous,
};
use crate::presence::{Handshake, LinkAction, LinkView, Presence};
use crate::voice_tier::TierChoice;
pub use crate::voice_tier::VoiceTier;
use crate::window::{Line, Window};

const ALPN: &[u8] = b"pe/1";
/// Stream kinds past the lanes (0-4): the lifecycle records.
const K_HELLO: u8 = 0x80;
const K_WELCOME: u8 = 0x81;
const K_UP: u8 = 0x82;
const K_RENDEZVOUS: u8 = 0x83;
const K_NOTE: u8 = 0x84;
/// The datagram payload before quinn reports one (QUIC's minimum path MTU, transport.md 3.6).
pub(crate) const MIN_DGRAM: usize = 1162;

/// `T_idle` for M1 (transport.md 6.5, 10): 30 s, the longest outage a session survives.
pub const T_IDLE_M1: Duration = Duration::from_secs(30);

/// transport.md 10, the parts the Core uses so far.
#[derive(Clone)]
pub struct Config {
    pub lanes: LaneParams,
    pub budget: BudgetParams,
    pub clock: ClockParams,
    /// `T_sample` and `T_sample_fast` (5.2).
    pub t_sample: Duration,
    pub t_sample_fast: Duration,
    /// `T_degraded` (6.5).
    pub t_degraded: Duration,
    /// My hello. Its token is replaced by the invite's id on each dial.
    pub hello: Hello,
    /// Whether I'm a member, so I admit peers (6.3) rather than wait for a welcome.
    pub member: bool,
    /// `T_welcome`: the longest a confirmed connection waits for the welcome exchange (6.4).
    pub t_welcome: Duration,
    /// `T_stagger`: the gap between dials to an invite's addresses.
    pub t_stagger: Duration,
    /// `T_keepalive` and `T_idle` (6.5). `T_idle` is how long a silent link survives: an outage shorter than it
    /// resumes on the same connection; a longer one closes the link, and a member's is then redialled (`redial`).
    pub t_keepalive: Duration,
    pub t_idle: Duration,
    /// The redial (6.5): a member's link that closed for silence is dialled again. `None`: never (M1's behaviour).
    pub redial: Option<RedialParams>,
    /// `T_trip`'s floor (6.5, [`crate::outage`]): the outage probe opens the window after this long with no ACK.
    /// `None`: quinn's plain Cubic, whose probe backoff keeps a link dark for up to twice an outage.
    pub t_trip: Option<Duration>,
    /// `N_streams_in`: incoming streams open at once per peer.
    pub n_streams_in: u32,
    /// `N_dgram_buf`: quinn's datagram send buffer, in datagrams.
    pub n_dgram_buf: usize,
    /// `W_send`: quinn's `send_window`, and on a link between players the least it is ([`crate::window`]).
    pub w_send: u64,
    /// `W_send_most`: the most it is there. The same as `w_send`, it stays fixed.
    pub w_send_most: u64,
    /// The randomness for keys, connection ids and tokens: the OS's, or a seeded one in the harness (8).
    pub random: &'static dyn Random,
    /// (Q6) The limits a browse server keeps (6.9).
    pub browse: browse::Limits,
    /// (One endpoint) The mux this session's socket is (`crate::mux`): its claim and the process's keys. `None`: a
    /// socket of the session's own.
    pub mux: Option<crate::mux::MuxIds>,
}

impl Config {
    pub fn new(hello: Hello, member: bool) -> Self {
        Self {
            lanes: LaneParams::default(),
            budget: BudgetParams::default(),
            clock: ClockParams::default(),
            t_sample: Duration::from_secs(1),
            t_sample_fast: Duration::from_millis(200),
            t_degraded: Duration::from_secs(1),
            hello,
            member,
            t_welcome: Duration::from_secs(10),
            t_stagger: Duration::from_millis(250),
            // 250 ms: during an outage it is the probe of a link with nothing else to send (6.5).
            t_keepalive: Duration::from_millis(250),
            // M1 (@coordinator-opus): 30 s, so Wi-Fi or Tailscale hiccups don't end a session while
            // pe-agree has no return. Shorter again once a member can return (model v1).
            t_idle: T_IDLE_M1,
            redial: Some(RedialParams::default()),
            t_trip: Some(Duration::from_millis(300)),
            n_streams_in: 64,
            n_dgram_buf: 4,
            w_send: 64 * 1024,
            w_send_most: 8 << 20,
            random: pe_net_crypto::random::os(),
            browse: browse::Limits::default(),
            mux: None,
        }
    }
}

/// The redial's settings (transport.md 6.5, 10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RedialParams {
    /// `T_redial`: how long after the close pe-net keeps dialling, before it reports the link lost. `None`: for as long
    /// as the app names the peer a member.
    pub window: Option<Duration>,
    /// `T_redial_first` and `T_redial_max`: the first gap between attempts, doubling up to the last. An attempt still
    /// connecting when the next is due is closed, so a handshake's own backoff into a dead path never sets the pace.
    pub first: Duration,
    pub max: Duration,
    /// `T_redial_slow_after` and `T_redial_slow`: this long after the close, the gap doubles on, up to this.
    pub slow_after: Duration,
    pub slow: Duration,
}

impl Default for RedialParams {
    fn default() -> Self {
        // No end (M3 A8, piece 1b): a member dark for an hour with its game open comes back by itself. It was 90 s, 2 min
        // dark in all, the longest outage whose whole backlog was measured to become final under the vote, which M2 F6
        // removed. 4 s apart at most for the first 5 min: once the path is back, the next attempt reaches it within
        // about 4 s plus a round trip. Then 15 s, and no longer: routers often forget a UDP mapping after about 30 s, and
        // two members behind such routers meet only if both keep dialling within that (@shader-lang) [I].
        Self {
            window: None,
            first: Duration::from_millis(500),
            max: Duration::from_secs(4),
            slow_after: Duration::from_secs(300),
            slow: Duration::from_secs(15),
        }
    }
}

/// A member's link being redialled (6.5).
#[derive(Debug)]
struct Redial {
    /// Its last addresses: the ones its hello listed, and where its packets came from; and, first, those a member it has
    /// come back to introduces it at since ([`Redial::told`]).
    addrs: Vec<SocketAddr>,
    /// `T_redial` after the close, if it ends.
    until: Option<HostTime>,
    /// `T_redial_slow_after` after the close.
    slow_from: HostTime,
    /// The next attempt, and the gap after it.
    next: HostTime,
    gap: Duration,
    /// When an introduction last brought an attempt forward (the close, before the first).
    told: HostTime,
}

impl Redial {
    /// A member introduces the peer: it is back, and perhaps elsewhere, as a machine that slept or changed networks is
    /// (@shader-lang). Its addresses come first from now on, and the next attempt is due at once, at most once in `gap`,
    /// so records never set the pace.
    fn told(&mut self, now: HostTime, addrs: Vec<SocketAddr>, gap: Duration) {
        let old = std::mem::take(&mut self.addrs);
        for a in addrs.into_iter().chain(old) {
            if self.addrs.len() < crate::lifecycle::MAX_ADDRS && !self.addrs.contains(&a) {
                self.addrs.push(a);
            }
        }
        if now >= self.told.plus(gap) {
            self.told = now;
            self.next = self.next.min(now);
        }
    }
}

/// A packet to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transmit {
    pub to: SocketAddr,
    pub bytes: Vec<u8>,
}

/// The lifecycle's outcomes for the app (6.3-6.6), beside seam S4's [`NetEvent`]s.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    /// A member welcomed me (6.4).
    Welcomed { peer: PeerId, welcome: Welcome },
    /// A connection was refused, by me (`by_me`) or by the peer, before or at the welcome. A close before the
    /// welcome counts as a refusal (9.4).
    Refused { peer: PeerId, refusal: Refusal, by_me: bool },
    /// The peer sent bytes pe-net can't accept; the connection is closed with code 6.
    Fault { peer: PeerId, what: String },
    /// My clock converged before frame 0 (5.4): pe-agree's join may proceed.
    ClockReady,
    /// A clock fault (5.6).
    ClockFault(ClockFault),
    /// A member's link closed for silence (`T_idle`, or a stateless reset), with no close from either side: pe-net
    /// dials it again until `until`, or with no end (6.5). A `LinkUp` ends it, and so does the app's member list without
    /// the peer.
    Redialling { peer: PeerId, until: Option<HostTime> },
    /// A member's link is down and pe-net won't dial it again (6.5): it closed with a close, the peer refused a
    /// redial, or its redial ran out of `T_redial`, if it has one.
    Lost { peer: PeerId },
    /// Member `by` introduced `peer`, at `addrs`, with a rendezvous (6.7). On a member: a key the app's member list
    /// doesn't name, a joiner its inviter let in: the app may admit its connection (transport.md 6.7, "A joiner's other
    /// members"). On a joiner: any peer the member that welcomed it is linked to, another joiner among them, whose
    /// addresses its welcome didn't name (6.7, "Joiners let in together"). Raised for every such record, also when a
    /// connection to `peer` is already there.
    Introduced { by: PeerId, peer: PeerId, addrs: Vec<SocketAddr> },
    /// On a member: another member introduced `peer`, a member too, at `addrs` (6.7). Where it is now, for the dials the
    /// app asks for later: it may have come back from elsewhere. It admits nobody.
    Whereabouts { peer: PeerId, addrs: Vec<SocketAddr> },
    /// My dial with an invite's token reached `peer`, its key the pinned one, at `addr`: an address I can find it at
    /// again. Never raised for a link the peer dialled, nor for a dial to an address another machine saw it at (an
    /// introduction, a redial), since its router may have opened that port only for a while.
    Reached { peer: PeerId, addr: SocketAddr },
    /// The peer's app says this now (6.11, [`Core::send_note`]), in place of any note it sent before on this link. At
    /// most [`MAX_NOTE`] bytes, the peer's own word: its key is proven, what it says isn't.
    Note { peer: PeerId, bytes: Vec<u8> },
    /// (Q6) A browse connection's news (6.9).
    Browse(BrowseEvent),
}

/// (Q6) What a browse connection raises (transport.md 6.9), in the lifecycle queue. Connections are named by id: a
/// dialler's own (below [`SERVED`]), or one the Core gives a connection it serves (with [`SERVED`] set).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowseEvent {
    /// A browse connection I dialled is up, the server's key the pinned one: [`Core::browse_ask`] may send.
    Open { conn: u64 },
    /// A request on a connection I serve; answer it with [`Core::browse_answer`]. `key` is the requester's TLS key,
    /// which it can't fake, and `from` the address its handshake came from.
    Request { conn: u64, key: PeerId, from: SocketAddr, request: browse::Request },
    /// The reply to my request.
    Reply { conn: u64, reply: browse::Reply },
    /// The connection ended: closed by either side, timed out, a fault, or (a dial) refused at the handshake, as by
    /// a machine that isn't browsable. Raised once per connection, and not for one I closed by
    /// [`Core::close_browse`].
    Closed { conn: u64, why: String },
}

/// The bit set in the id of a browse connection I serve; a dialler's own ids are below it.
pub const SERVED: u64 = 1 << 63;

/// A browse connection (6.9): only the quinn connection and what browse needs. No hello, lanes, budget or clock, so
/// no peer code path can reach it.
struct BrowseConn {
    id: u64,
    q: Connection,
    /// (Private) A `pe-here/1` connection: one request kind ([`browse::Ask::Here`]), its own limits.
    here: bool,
    /// (Private) Its one ask was taken: a second is a fault, and the answer, once acknowledged, closes it
    /// (@engine-architect's M1 and M2).
    taken: bool,
    /// I accepted it (I serve); otherwise I dialled it.
    serve: bool,
    /// A dialler's pinned key; a server's requester key.
    key: PeerId,
    /// Where the other side's handshake came from (a server's limits count by it).
    from: SocketAddr,
    /// Up: the handshake is done and (a dialler's) the key checked.
    open: bool,
    closed: bool,
    /// Its `Closed` was raised, or is never to be (closed by the app, or refused before it was taken).
    told: bool,
    /// When it came up, and when it last moved a byte of a message, either way.
    since: HostTime,
    last: HostTime,
    /// The request in flight: on a server, asked and not yet answered; on a dialler, sent and not yet replied to.
    asked: Option<u32>,
    /// A server's `List` requests in the last second.
    lists: VecDeque<HostTime>,
    /// The message being read, on its stream.
    inbound: Option<(StreamId, Vec<u8>)>,
    /// The message being sent, its stream once opened, and its bytes quinn hasn't taken yet.
    out: Option<(Option<StreamId>, Bytes)>,
    /// A message all handed to quinn and finished, until the peer has acknowledged it whole: a close before then
    /// would cut its tail.
    unacked: Option<StreamId>,
}

impl BrowseConn {
    /// A message is under way, either way: the lifetime waits for it (only idleness cuts it).
    fn under_way(&self) -> bool {
        self.asked.is_some() || self.out.is_some() || self.unacked.is_some()
    }
}

impl BrowseConn {
    fn new(id: u64, q: Connection, serve: bool, key: PeerId, from: SocketAddr, now: HostTime) -> Self {
        Self {
            id,
            q,
            here: false,
            taken: false,
            serve,
            key,
            from,
            open: false,
            closed: false,
            told: false,
            since: now,
            last: now,
            asked: None,
            lists: VecDeque::new(),
            inbound: None,
            out: None,
            unacked: None,
        }
    }
}

#[derive(Debug)]
enum Role {
    /// I dialled, pinning the peer's key.
    Dialler {
        pin: PeerId,
    },
    Acceptor,
}

struct Conn {
    q: Connection,
    role: Role,
    peer: Option<PeerId>,
    state: LinkState,
    link: Link,
    budget: Budget,
    /// How many stream bytes quinn may hold, once the link carries a player's lanes.
    window: Option<Window>,
    /// Which encoding of the voice this link carries (voice_tier.rs).
    voice_tier: TierChoice,
    /// `link.first_sent_wire` already given to the budget.
    first_sent_seen: u64,
    hello: Hello,
    theirs: Option<Hello>,
    /// My role on this connection, fixed when it was confirmed: a member admits, a joiner waits (6.4).
    member: bool,
    /// When the handshake was confirmed (`T_welcome` runs from here), until the link is first Up.
    confirmed_at: Option<HostTime>,
    /// The peer's address when the handshake completed, which QUIC validated (the peer answered there). quinn takes
    /// a migration to a new address before validating it, so later reads of `remote_address` may name an address
    /// nobody proved (6.8; @design-reviewer's M1 on 387d0ab1). This holds while pe-net never enables 0-RTT: 0-RTT
    /// packets share the data packet-number space, so if it ever comes on, re-check that no migration can happen
    /// before `on_connected` (@design-reviewer's N2 on 74a13fa0).
    validated: Option<SocketAddr>,
    /// I admitted the peer (sent a welcome).
    admitted: bool,
    /// I was welcomed.
    welcomed: bool,
    /// The joiner's up record arrived.
    got_up: bool,
    /// I introduced this peer to my other peers (6.7), once it was up.
    introduced: bool,
    /// Rendezvous records from this peer in the current `T_rdv` window: (window start, count) (6.7).
    rdv: (HostTime, u32),
    /// I closed it (once).
    closed: bool,
    /// quinn's count of datagrams received, and when it last moved (6.5).
    rx_seen: u64,
    heard_at: HostTime,
    open_send: bool,
    open_recv: bool,
    /// Another connection to the same peer won (6.2): this one is closing quietly.
    superseded: bool,
    /// (M3 A8, 1i) It waits for its hello before it contests the link that stands to its peer ([`Core::take_peer`]).
    contests: bool,
    /// Whose game of its peer's it comes from, once its hello is here.
    game: PeerGame,
    /// Incoming streams being read, with the bound their first byte sets.
    inbound: HashMap<StreamId, (Vec<u8>, usize)>,
    /// Bytes read from the peer's Repair streams, unfinished ones among them (`LinkStats::repair_in`).
    repair_in: u64,
    /// Repair stream bytes quinn has taken (`LinkStats::repair_out`).
    repair_out: u64,
    /// Outgoing stream bytes quinn hasn't taken yet, and the stream's priority (`open_stream`): under 2 a low lane
    /// (Repair 1, Bulk 0), which shares half the peer's stream credit; under 1 Bulk, which the delay guard holds too.
    outbound: VecDeque<(StreamId, Bytes, i32)>,
    /// Stream messages quinn can't open yet, the peer's `N_streams_in` credit being used up (3.5), with their
    /// priority: highest first, in order within one priority. They wait for the peer's MAX_STREAMS, which comes in a
    /// packet, so each `drive` retries them. Nothing is dropped.
    unopened: VecDeque<(i32, Bytes)>,
    /// Lane streams opened and not yet acknowledged whole by the peer (QUIC's `Finished`), by id, with their framed
    /// bytes: what a lost connection still owed on streams (L2).
    in_flight: BTreeMap<StreamId, Bytes>,
    /// A welcome that overtook the peer's hello (streams aren't ordered): handled once the hello is in.
    early_welcome: Option<Vec<u8>>,
    /// Rendezvous records that overtook the peer's welcome, held until it comes (6.7): at most [`R_RDV`].
    early_rdv: Vec<Vec<u8>>,
    /// The number of the last note sent to the peer, and of the newest one taken from it (6.11).
    note_out: u32,
    note_in: u32,
    /// When the window its notes are counted in began, and how many came in it ([`R_NOTE`]).
    notes: (HostTime, u32),
    /// `L_msg` and `L_bulk`, the bounds of incoming lane streams.
    limits: (usize, usize),
}

/// The close detail of a duplicate connection (code Left, 6.2).
const DUPLICATE: &str = "duplicate connection";
/// The close detail of the known game's connection once another game of the same player's takes its place (code Left).
const OTHER_GAME: &str = "another game of this player's is here now";

/// (M3 A8, 1i) Whose game a hello naming `tag` comes from ([`PeerGame`]). Zeros (a socket of its own, tests) can't tell a new
/// game, so it reads as the same, a reconnect.
fn game_of(
    games: &HashMap<PeerId, pe_net_crypto::quinn::Tag>,
    members: &BTreeSet<PeerId>,
    peer: &PeerId,
    tag: pe_net_crypto::quinn::Tag,
) -> PeerGame {
    match games.get(peer).filter(|_| members.contains(peer)) {
        _ if tag == [0; 4] => PeerGame::Same,
        Some(known) if *known == tag => PeerGame::Same,
        Some(_) => PeerGame::Other,
        None => PeerGame::Unknown,
    }
}
/// `T_rdv` and `R_rdv`: at most `R_rdv` rendezvous records from one peer per `T_rdv` (6.7).
const T_RDV: Duration = Duration::from_secs(10);
const R_RDV: u32 = 64;
/// The longest note one app gives the other (6.11), and how many a peer may send per [`T_RDV`].
pub const MAX_NOTE: usize = 64;
const R_NOTE: u32 = 64;
/// The mesh and rendezvous dials (addresses) queued or under way past which a rendezvous record adds none (6.7).
const MAX_RDV_DIALS: usize = 64;

/// Session tags kept before a rendezvous record's makes room ([`Core::tags`]): far more than a session has members.
const MAX_TAGS: usize = 256;

/// A voice packet from a peer (AV1): pe-voice's bytes, which pe-net never decodes. It goes to the voice end only,
/// never to the simulation's `Transport::poll` (voice is presentation, never simulation input).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceReceived {
    pub from: PeerId,
    pub bytes: Bytes,
    pub at: HostTime,
}

/// The most bytes of lane messages kept for one peer being redialled (L2), its own share whoever else is dark. About 4 min
/// of one player's entries, so an outage of a few minutes is resent whole, and seven dark peers hold 56 MiB between
/// them. Past it a message is dropped and counted: agreement's range asks fetch the entries again, pe-diverge asks its
/// repairs again and pe-blobs its blobs, each once the link is back, so nothing here has to be delivered (M3 A8, 1b;
/// @shader-lang and @diverge-eng). It was 64 MiB, for a redial of 90 s.
pub const ORPHAN_CAP: usize = 8 << 20;

/// Voice packets held for the voice end: about 1.3 s of 8 speakers. Past it the oldest is dropped and counted.
pub const VOICE_IN_CAP: usize = 512;

/// The sans-IO core.
pub struct Core {
    cfg: Config,
    identity: Identity,
    endpoint: Endpoint,
    /// The server config in use: `server_plain`, or `server_browse` while browsable (Q6). Both share one transport
    /// config and one token key, so a swap leaves every token and link as it was.
    server: Arc<ServerConfig>,
    server_plain: Arc<ServerConfig>,
    server_browse: Arc<ServerConfig>,
    /// (Private) The config a connection naming the reserved tag is accepted with on a mux: `pe-here/1` alone.
    server_here: Arc<ServerConfig>,
    /// (Private) Whether the mux may answer status queries with this session's card: false for a Private domain,
    /// whose card goes only by the authenticated ask (transport.md 6.10). The card stays this Core's for browse reach.
    listed: bool,
    /// (Private) `pe-here/1` asks taken per source this minute, by when.
    here_asks: HashMap<[u8; 16], VecDeque<HostTime>>,
    browsable: bool,
    transport: Arc<TransportConfig>,
    /// (Q6) Browse connections (6.9), never in `conns` once their handshake is done.
    browse: HashMap<ConnectionHandle, BrowseConn>,
    browse_next: u64,
    /// Copy bytes served per source this minute: (the minute's start, bytes).
    copy_bytes: HashMap<[u8; 16], (HostTime, u64)>,
    /// The browse gate's rate cap (4.4).
    bucket: browse::Bucket,
    /// The browse's own rate under the cap while member links are live (transport.md 4.5), one for every served
    /// browse.
    browse_rate: browse::Rate,
    /// A served reply had bytes the rate or the gate held back since the last [`Core::browse_step`] (RFC 7661: the
    /// rate rises only then).
    browse_limited: bool,
    conns: HashMap<ConnectionHandle, Conn>,
    /// (One endpoint) Each peer's session tag in this domain, as last learned: a dial to it names the tag.
    tags: HashMap<PeerId, pe_net_crypto::quinn::Tag>,
    /// (M3 A8, 1i) The session tag of each member's game this session knows: as of the hello I admitted it on or was
    /// welcomed on, or the welcome I joined by. Never set by a refused or undecided hello, by one of another game's, or
    /// by an introduction (a member could name a false tag); [`Core::adopt_game`] changes it.
    games: HashMap<PeerId, pe_net_crypto::quinn::Tag>,
    /// Connections of another game of a member's, its hello read, until the app admits or refuses them: beside the
    /// known game's in `peers`, which they never contest or stand in for (@shader-lang).
    returning: BTreeMap<PeerId, ConnectionHandle>,
    /// The newest other game of a member's a rendezvous record named, and where it is: dialled once it is adopted. The
    /// record isn't repeated, and a router may let in only replies.
    told_games: BTreeMap<PeerId, (pe_net_crypto::quinn::Tag, Vec<SocketAddr>)>,
    /// (One endpoint) On a mux, the ids each connection holds claimed, released when it goes (`settle_ids`).
    owned_ids: HashMap<ConnectionHandle, Vec<[u8; Cids::LEN]>>,
    peers: BTreeMap<PeerId, ConnectionHandle>,
    /// The peers whose link the app was told is up, until it is told that it is down ([`Core::tell_ended`]).
    told_up: BTreeSet<PeerId>,
    /// Whom the app welcomed on my own dial while it took its world ([`Core::welcome_dial`]): their dial, crossing mine, is welcome too.
    reciprocated: BTreeSet<PeerId>,
    /// The session's members, as the app last gave them (`set_clock_members`): whose rendezvous I take (6.7).
    members: BTreeSet<PeerId>,
    /// The member list's removals and re-entries (M2 F6, presence.rs): a key that left it has its links closed and
    /// its session handshakes refused, and is dialled at once when it comes back.
    presence: Presence,
    /// Rendezvous records a member dropped because their sender isn't on its member list yet (6.7).
    rdv_dropped: u64,
    /// Lane messages sent to a peer with no connection (L1 of the v0.1.3 transport audit).
    no_link_drops: u64,
    /// Per peer being redialled, or whose established connection just lost a duplicate contest: the lane messages its
    /// old link still owed, then those sent while it is down, oldest first, with their bytes. They go into the link
    /// of the connection that takes the peer's place (L2), or are dropped and counted if the redial ends without
    /// one. At most `ORPHAN_CAP` bytes each; never a pose.
    orphans: BTreeMap<PeerId, (Vec<(Lane, Bytes)>, usize)>,
    /// Dials not yet made: (when, address, pinned key, token).
    dials: Vec<(HostTime, SocketAddr, PeerId, Vec<u8>)>,
    /// Members' links being redialled (6.5).
    redials: BTreeMap<PeerId, Redial>,
    out: VecDeque<Transmit>,
    received: VecDeque<Received>,
    /// Voice in, for the voice end only.
    voice_in: VecDeque<VoiceReceived>,
    /// Voice packets dropped because nobody took them in time (`VOICE_IN_CAP`).
    pub voice_in_dropped: u64,
    events: Vec<NetEvent>,
    lifecycle: VecDeque<Lifecycle>,
    /// quinn counts time in `Instant`s: `base` stands for `origin`, set by the first call.
    base: Instant,
    origin: Option<HostTime>,
    /// The latest time given.
    now: HostTime,
    /// Something was queued since the last drive: wake at once.
    dirty: bool,
    clock: Clock,
    /// A joiner's frame 0 and rate, from the welcome, for when its clock is ready.
    pending_start: Option<(i64, SimRate)>,
    next_ping: HostTime,
    /// The status card a query is answered with (6.8), and whose queries it answers, while the session is visible;
    /// `None` answers nothing.
    status: Option<(Vec<u8>, Visibility)>,
    limiter: crate::status::Limiter,
    status_counts: StatusCounts,
    /// (One endpoint) Member dials made on a mux with no tag known for the member (@design-reviewer's L2 on
    /// bc85aa468): that member's mux drops them unanswered.
    untagged_dials: u64,
}

/// The status queries this endpoint took (6.8), for the app's log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusCounts {
    /// Queries answered.
    pub answered: u64,
    /// Queries dropped by the rate limit.
    pub limited: u64,
    /// Status datagrams dropped otherwise: no card set (Closed), a source the visibility doesn't admit, a short
    /// or malformed query, or a reply.
    pub dropped: u64,
}

#[derive(Debug)]
pub enum CoreError {
    Tls(String),
    /// The configured hello breaks a bound its peers enforce (6.3): refused here rather than sent and dropped.
    Hello(crate::lifecycle::HelloError),
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CoreError::Tls(e) => write!(f, "TLS configuration: {e}"),
            CoreError::Hello(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CoreError {}

fn tls<E: std::fmt::Display>(e: E) -> CoreError {
    CoreError::Tls(e.to_string())
}

/// A session tag as a log line says it.
fn short_tag(t: &[u8; 4]) -> String {
    t.iter().map(|b| format!("{b:02x}")).collect()
}

fn key(p: &PeerId) -> [u8; 32] {
    p.0
}

impl Core {
    /// `seed` seeds quinn's own randomness (packet numbers, padding); the harness passes a fixed one (8).
    pub fn new(mut cfg: Config, identity: Identity, seed: [u8; 32]) -> Result<Self, CoreError> {
        cfg.hello.check().map_err(CoreError::Hello)?;
        // (One endpoint) On a mux, every hello says this session's tag.
        if let Some(m) = &cfg.mux {
            cfg.hello.tag = m.tag;
        }
        let rng = cfg.random;
        // (One endpoint) On a mux, the process's reset key and a generator that claims each id in the mux's table.
        let mut ecfg = match &cfg.mux {
            Some(m) => EndpointConfig::new(m.reset.clone()),
            None => EndpointConfig::new(Arc::new(ResetKey::new(rng).map_err(tls)?)),
        };
        match cfg.mux.as_ref().map(|m| m.claim.clone()) {
            Some(claim) => ecfg.cid_generator(move || Box::new(Cids::with_claim(rng, claim.clone()))),
            None => ecfg.cid_generator(move || Box::new(Cids::new(rng))),
        };
        // No fixed-bit greasing (RFC 9287), so a datagram with QUIC's fixed bit clear is never QUIC: the status
        // query's prefix relies on it (6.8). Every peer is pe-net, so nothing is lost.
        ecfg.grease_quic_bit(false);
        let mut t = TransportConfig::default();
        t.max_concurrent_uni_streams(VarInt::from_u32(cfg.n_streams_in))
            .max_concurrent_bidi_streams(VarInt::from_u32(0))
            .keep_alive_interval(Some(cfg.t_keepalive))
            .max_idle_timeout(IdleTimeout::try_from(cfg.t_idle).ok())
            .datagram_receive_buffer_size(Some(64 * MIN_DGRAM))
            .datagram_send_buffer_size(cfg.n_dgram_buf * MIN_DGRAM)
            .send_window(cfg.w_send);
        if let Some(quiet) = cfg.t_trip {
            let inner = Arc::new(quinn_proto::congestion::CubicConfig::default());
            t.congestion_controller_factory(Arc::new(crate::outage::OutageConfig { inner, quiet }));
        }
        let transport = Arc::new(t);
        let p = pe_net_crypto::provider_with(rng);
        let ck = identity.certified_key(&p).map_err(tls)?;
        let sc = rustls::ServerConfig::builder_with_provider(p)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(tls)?
            .with_client_cert_verifier(Arc::new(AnyPeerKey))
            .with_cert_resolver(Arc::new(rustls::server::AlwaysResolvesServerRawPublicKeys::new(ck)));
        // (Q6) Two server configs, built once: without and with the browse ALPN, sharing the transport config and
        // the token key, so a swap leaves tokens valid (@engine-architect's clearance).
        let token_key: Arc<dyn quinn_proto::crypto::HandshakeTokenKey> = match &cfg.mux {
            Some(m) => m.token.clone(),
            None => Arc::new(TokenKey::new(rng).map_err(tls)?),
        };
        let server_with = |alpn: Vec<Vec<u8>>| -> Result<Arc<ServerConfig>, CoreError> {
            let mut sc = sc.clone();
            sc.alpn_protocols = alpn;
            let mut server = ServerConfig::new(Arc::new(QuicServerConfig::new(sc).map_err(tls)?), token_key.clone());
            server.transport_config(transport.clone());
            Ok(Arc::new(server))
        };
        let server = server_with(vec![ALPN.to_vec()])?;
        let server_browse = server_with(vec![ALPN.to_vec(), browse::ALPN.to_vec()])?;
        let server_here = server_with(vec![browse::HERE_ALPN.to_vec()])?;
        let endpoint = Endpoint::new(Arc::new(ecfg), Some(server.clone()), true, Some(seed));
        let clock = Clock::idle(cfg.clock.clone());
        Ok(Self {
            cfg,
            identity,
            endpoint,
            server_plain: server.clone(),
            server,
            server_browse,
            server_here,
            listed: true,
            here_asks: HashMap::new(),
            browsable: false,
            transport,
            browse: HashMap::new(),
            browse_next: 0,
            copy_bytes: HashMap::new(),
            bucket: browse::Bucket::default(),
            browse_rate: browse::Rate::default(),
            browse_limited: false,
            conns: HashMap::new(),
            tags: HashMap::new(),
            games: HashMap::new(),
            returning: BTreeMap::new(),
            told_games: BTreeMap::new(),
            owned_ids: HashMap::new(),
            peers: BTreeMap::new(),
            told_up: BTreeSet::new(),
            reciprocated: BTreeSet::new(),
            members: BTreeSet::new(),
            presence: Presence::default(),
            rdv_dropped: 0,
            no_link_drops: 0,
            orphans: BTreeMap::new(),
            redials: BTreeMap::new(),
            dials: Vec::new(),
            out: VecDeque::new(),
            received: VecDeque::new(),
            voice_in: VecDeque::new(),
            voice_in_dropped: 0,
            events: Vec::new(),
            lifecycle: VecDeque::new(),
            base: Instant::now(),
            origin: None,
            now: HostTime(i64::MIN),
            dirty: false,
            clock,
            pending_start: None,
            next_ping: HostTime(i64::MIN),
            status: None,
            limiter: crate::status::Limiter::new(crate::status::LimitParams::default()),
            status_counts: StatusCounts::default(),
            untagged_dials: 0,
        })
    }

    /// The status card queries are answered with (6.8), and the visibility whose sources it answers (a LAN session
    /// answers only queries from LAN and VPN addresses, `Visibility::admits`), or `None` to answer none (an
    /// Closed session). `false`, and nothing changes, if the card is over `status::MAX_CARD`.
    pub fn set_status(&mut self, card: Option<(Vec<u8>, Visibility)>) -> bool {
        self.set_status_listed(card, true)
    }

    /// [`Core::set_status`], saying whether a status query may get the card (`listed`): a Private domain's isn't
    /// (transport.md 6.10). An unlisted card still sets the browse reach, and the app hands it out by the ask.
    pub fn set_status_listed(&mut self, card: Option<(Vec<u8>, Visibility)>, listed: bool) -> bool {
        if card.as_ref().is_some_and(|(c, _)| c.len() > crate::status::MAX_CARD) {
            return false;
        }
        // (One endpoint) On a mux, the mux answers status queries: it takes the card (status never reaches a Core
        // there), unless it is unlisted (Private).
        if let Some(m) = &self.cfg.mux {
            m.ledger.set_card(card.clone().filter(|_| listed));
        }
        self.listed = listed;
        self.status = card;
        // (Q6) A browse connection from a source the level no longer admits closes, as when browsable turns off
        // (@engine-architect's Medium on slice 2).
        let level = self.status.as_ref().map(|(_, v)| *v);
        let outside = |b: &BrowseConn| b.serve && !b.here && !b.closed && !level.is_some_and(|v| v.admits(b.from.ip()));
        if self.browse.values().any(outside) {
            let t = self.inst(self.now);
            for b in self.browse.values_mut().filter(|b| outside(b)) {
                browse_close(b, t, CloseCode::Left, "not browsable", &mut self.lifecycle);
            }
            self.dirty = true;
        }
        true
    }

    /// (Q6) Whether a browse from `a` is in reach: the network level (the status card's visibility, set while the
    /// domain is joinable or browsable) admits it. The reach is the Core's, so a source outside it learns nothing.
    fn browse_admits(&self, a: SocketAddr) -> bool {
        self.status.as_ref().is_some_and(|(_, v)| v.admits(a.ip()))
    }

    /// (One endpoint) Member dials on a mux that named no tag (the member's tag wasn't known yet): a mux there drops
    /// them, so a count that grows names a mesh edge that stays down (@design-reviewer's L2 on bc85aa468).
    pub fn untagged_dials(&self) -> u64 {
        self.untagged_dials
    }

    /// The status queries taken so far.
    pub fn status_counts(&self) -> StatusCounts {
        self.status_counts
    }

    /// A status datagram (6.8) on a socket of its own (no mux: pe-net's tests and a browse dialer's endpoint; on a
    /// mux, the mux answers and status never reaches a Core). One rule answers it either way, [`crate::mux::answer`]
    /// over this session's card alone: a query from a source the visibility admits is answered while a card is set
    /// and the limit allows, with no also-here list; anything else is dropped. Never handed to quinn. A spoofed LAN
    /// source gains nothing: the reply goes to that source, not to the sender.
    fn on_status(&mut self, now: HostTime, from: SocketAddr, data: &[u8]) {
        let own = self.cfg.mux.as_ref().map_or([0; 4], |m| m.tag);
        let answer = crate::status::decode_query(data).and_then(|(nonce, tag)| {
            let cards = [(own, self.status.clone())];
            crate::mux::answer(&cards, None, from, tag).map(|(card, also)| (nonce, card, also))
        });
        let Some((nonce, card, also)) = answer else {
            self.status_counts.dropped += 1;
            return;
        };
        if !self.limiter.allow(now, from) {
            self.status_counts.limited += 1;
            return;
        }
        match crate::status::encode_reply(nonce, &also, &card) {
            Some(bytes) => {
                self.status_counts.answered += 1;
                self.out.push_back(Transmit { to: from, bytes });
            }
            None => self.status_counts.dropped += 1,
        }
    }

    /// (Q6) Offer the browse ALPN on this socket, or stop (6.9): the endpoint's server config becomes the one built
    /// with it or without it, so member links carry on untouched. Off closes every browse connection I serve.
    pub fn set_browsable(&mut self, now: HostTime, on: bool) {
        if on == self.browsable {
            return;
        }
        self.browsable = on;
        self.server = if on { self.server_browse.clone() } else { self.server_plain.clone() };
        self.endpoint.set_server_config(Some(self.server.clone()));
        if !on {
            let t = self.inst(now);
            for b in self.browse.values_mut().filter(|b| b.serve && !b.here) {
                browse_close(b, t, CloseCode::Left, "not browsable", &mut self.lifecycle);
            }
        }
        self.drive(now);
    }

    /// (Q6) Dial a browse connection to `addr`, pinning `pin` (the key on its card), as connection `conn` (a dialler's
    /// own id, below [`SERVED`]). `false` if the id is taken or not a dialler's (nothing raised), or if the dial can't
    /// start (`Closed` raised). Otherwise its `Open` or `Closed` follows.
    pub fn dial_browse(
        &mut self,
        now: HostTime,
        conn: u64,
        addr: SocketAddr,
        pin: PeerId,
        tag: Option<pe_net_crypto::quinn::Tag>,
    ) -> bool {
        if conn & SERVED != 0 || self.browse.values().any(|b| b.id == conn) {
            return false;
        }
        let t = self.inst(now);
        // (One endpoint) The browsed session's own tag: one machine's sessions share its key, so a browse names the
        // one its card came from, not the key's last tag here.
        let Some((h, q)) = self.connect_to(t, addr, &pin, browse::ALPN, tag) else {
            let why = "couldn't dial".into();
            self.lifecycle.push_back(Lifecycle::Browse(BrowseEvent::Closed { conn, why }));
            return false;
        };
        self.browse.insert(h, BrowseConn::new(conn, q, false, pin, addr, now));
        self.drive(now);
        true
    }

    /// (Private) Dial the machine-wide ask (`pe-here/1`, transport.md 6.10) at `addr`, pinning `pin` (the machine's
    /// key, a Recent row's), as connection `conn`: it names the reserved tag, so a mux there hands it to its present
    /// session. Then [`Core::browse_ask`] with [`browse::Ask::Here`] once it is `Open`. As [`Core::dial_browse`]
    /// otherwise.
    pub fn dial_here(&mut self, now: HostTime, conn: u64, addr: SocketAddr, pin: PeerId) -> bool {
        if conn & SERVED != 0 || self.browse.values().any(|b| b.id == conn) {
            return false;
        }
        let t = self.inst(now);
        let Some((h, q)) = self.connect_to(t, addr, &pin, browse::HERE_ALPN, Some(crate::mux::RESERVED)) else {
            let why = "couldn't dial".into();
            self.lifecycle.push_back(Lifecycle::Browse(BrowseEvent::Closed { conn, why }));
            return false;
        };
        let mut b = BrowseConn::new(conn, q, false, pin, addr, now);
        b.here = true;
        self.browse.insert(h, b);
        self.drive(now);
        true
    }

    /// (Q6) Send a request on browse connection `conn`, which I dialled: `false` unless it is open with nothing in
    /// flight (one request at a time), or if the request breaks its bound.
    pub fn browse_ask(&mut self, now: HostTime, conn: u64, request: &browse::Request) -> bool {
        let Some(b) = self.browse.values_mut().find(|b| b.id == conn) else { return false };
        if b.serve || !b.open || b.closed || b.asked.is_some() || b.out.is_some() {
            return false;
        }
        let Some(bytes) = request.encode() else { return false };
        b.asked = Some(request.id);
        b.out = Some((None, bytes.into()));
        self.drive(now);
        true
    }

    /// (Q6) Answer the request in flight on `conn`, which I serve. A reply over its bound goes as `TooLarge`. `false`
    /// if `conn` asked nothing of that id (it closed, say).
    pub fn browse_answer(&mut self, now: HostTime, conn: u64, reply: browse::Reply) -> bool {
        let Some(b) = self.browse.values_mut().find(|b| b.id == conn) else { return false };
        if !b.serve || b.closed || b.asked != Some(reply.id) {
            return false;
        }
        let (bytes, copied) = match reply.encode() {
            Some(bytes) => {
                let copied = if let browse::Body::Object(o) = &reply.body { o.len() as u64 } else { 0 };
                (bytes, copied)
            }
            None => (refusal(reply.id, browse::Refused::TooLarge), 0),
        };
        b.asked = None;
        b.out = Some((None, bytes.into()));
        if copied > 0 {
            // Sources whose minute is over are forgotten, so the map holds only this minute's.
            self.copy_bytes.retain(|_, (at, _)| now < at.plus(Duration::from_secs(60)));
            let e = self.copy_bytes.entry(browse::source(b.from)).or_insert((now, 0));
            if now >= e.0.plus(Duration::from_secs(60)) {
                *e = (now, 0);
            }
            e.1 += copied;
        }
        self.drive(now);
        true
    }

    /// (Q6) Close browse connection `conn` (either side); no `Closed` is raised for it.
    pub fn close_browse(&mut self, now: HostTime, conn: u64) {
        let t = self.inst(now);
        if let Some(b) = self.browse.values_mut().find(|b| b.id == conn) {
            b.told = true;
            browse_close(b, t, CloseCode::Left, "closed", &mut self.lifecycle);
        }
        self.drive(now);
    }

    /// (Q6) Whether the browse gate (transport.md 4.5) lets a reply send now: every live member link Up with its
    /// queueing delay under `D_guard`. For a row or a log; the Core checks it itself.
    pub fn browse_gate_open(&self) -> bool {
        self.browse_gate().0
    }

    /// (Q6) The fast queue signal of the link to `peer` now (lanes.rs `fast_queue`), if there is one: for a row or a
    /// log.
    pub fn fast_queue_to(&self, peer: &PeerId) -> Option<Duration> {
        let c = self.peers.get(peer).and_then(|h| self.conns.get(h))?;
        c.link.fast_queue(self.now)
    }

    /// (Q6) The browse's own rate now (`browse::Rate`), bytes a second: for a row or a log.
    pub fn browse_rate_now(&self) -> u64 {
        self.browse_rate.now()
    }

    /// (Q6) Browse connections open now, mine and served.
    pub fn browse_open(&self) -> usize {
        self.browse.values().filter(|b| b.open && !b.closed).count()
    }

    /// (Q6, tests only) Queue raw bytes as the next browse message on `conn`, past every check: how a row sends what
    /// a well-behaved peer never would.
    #[doc(hidden)]
    pub fn testing_browse_raw(&mut self, now: HostTime, conn: u64, bytes: Vec<u8>) {
        if let Some(b) = self.browse.values_mut().find(|b| b.id == conn)
            && b.out.is_none()
        {
            b.out = Some((None, bytes.into()));
        }
        self.drive(now);
    }

    /// The server config, for a harness that sets a fixed token time source (transport.md 8).
    pub fn server_config(&self) -> &Arc<ServerConfig> {
        &self.server
    }

    /// My key.
    pub fn me(&self) -> PeerId {
        MemberKey(self.identity.public())
    }

    /// The frame clock the simulation thread reads (5.7), the same one for the Core's whole life.
    pub fn frame_clock(&self) -> Arc<SharedClock> {
        self.clock.shared()
    }

    /// I am a world's first member: my clock is ready at once, with frame 0 at `epoch_ns` (5.4).
    pub fn start_first_member(&mut self, now: HostTime, epoch_ns: i64, rate: SimRate) {
        self.clock.begin_first_member(now, epoch_ns, rate);
    }

    /// The members whose clocks count (5.3, 5.4): the start cut's list, then the current members. With M2 F6 this is
    /// the present set, which can shrink and grow back out of order (a kick that later loses its effect). Its changes
    /// go through [`Presence::update`] (presence.rs):
    /// - a key that leaves the list is removed: its links, live or connecting, are closed with [`Refusal::removed`]
    ///   (code 9), which its machine can show; its redial ends, nothing dials it, and its session handshakes are
    ///   refused until it is back. A join with an invite's token still goes to the join rule: removal is not a ban.
    ///   That holds for a join already under way too: a connection still asking to join ([`Conn::asks_to_join`]) is
    ///   left open for the join rule to answer, so a player who left and dialled again at once is admitted or refused
    ///   for a join's own reasons, never told "removed" (@coordinator-opus' ruling, @engine-architect);
    /// - a removed key back on the list is dialled at once from its last known addresses, with no redial state or
    ///   backoff left over, unless something links it already. If it removed me too, it dials as well; the
    ///   lower-client-key rule keeps one connection;
    /// - a key new to the list (a joiner) is the join rule's, as before.
    pub fn set_clock_members(&mut self, members: Vec<PeerId>) {
        let now = self.now;
        let me = self.me();
        let next: BTreeSet<PeerId> = members.iter().copied().collect();
        let mut views: BTreeMap<PeerId, LinkView> =
            self.presence.members().union(&next).map(|k| (*k, self.link_view(k))).collect();
        // (M3 A8, 1i) With a member that leaves the list, its game known here ends. If a member introduced another of its
        // since, that is the one to dial once the key is back: its tag, and its addresses first. No introduction comes
        // again, and a dial that names the ended game's tag is dropped without an answer (6.1).
        for (k, v) in views.iter_mut().filter(|(k, _)| !next.contains(k)) {
            if let Some((tag, told)) = self.told_games.remove(k) {
                self.tags.insert(*k, tag);
                crate::presence::put_first(&mut v.addrs, told);
            }
        }
        let actions = self.presence.update(me, &next, |k| views.get(k).cloned().unwrap_or_default());
        self.members = next;
        let mut moved = false;
        for a in actions {
            match a {
                LinkAction::Close { peer, refusal } => {
                    self.end_redial(now, peer);
                    self.drop_link(now, peer, &refusal);
                }
                LinkAction::Dial { peer, addrs } => {
                    self.end_redial(now, peer);
                    self.dials.extend(addrs.into_iter().map(|a| (now, a, peer, Vec::new())));
                }
            }
            moved = true;
        }
        // A key that is no longer a member isn't redialled (6.5).
        let gone: Vec<PeerId> = self.redials.keys().filter(|k| !self.members.contains(k)).copied().collect();
        for k in gone {
            self.end_redial(now, k);
        }
        // Nor is its game known any more, unless it is a joiner's whose link stands.
        let (members_now, conns) = (&self.members, &self.conns);
        let stands = |k: &PeerId| conns.values().any(|c| c.peer == Some(*k) && !c.closed);
        self.games.retain(|k, _| members_now.contains(k) || stands(k));
        self.told_games.retain(|k, _| members_now.contains(k));
        self.returning.retain(|_, h| conns.get(h).is_some_and(|c| !c.closed));
        self.clock.set_members(members);
        if moved {
            self.drive(now);
        }
    }

    /// Keys removed from the member list and not back on it (M2 F6), in key order.
    pub fn removed(&self) -> impl Iterator<Item = &PeerId> + '_ {
        self.presence.removed()
    }

    /// My links to `k` as [`Presence::update`] reads them: linked if a connection to it is open or opening, or a dial
    /// or redial to it is under way; its addresses from its live link, else its redial's.
    fn link_view(&self, k: &PeerId) -> LinkView {
        let live = self.peers.get(k).and_then(|h| self.conns.get(h)).filter(|c| !c.closed);
        let redial = self.redials.get(k);
        let linked = live.is_some() || redial.is_some() || self.dialling(k);
        let addrs = live.map(addresses).or_else(|| redial.map(|r| r.addrs.clone())).unwrap_or_default();
        LinkView { linked, addrs }
    }

    /// M2 F6's removal: closes `k`'s session links, live or connecting, with `r`, and drops its queued dials. A
    /// connection still asking to join ([`Conn::asks_to_join`]) is left open: the join rule answers it (removal is not
    /// a ban).
    fn drop_link(&mut self, now: HostTime, k: PeerId, r: &Refusal) {
        let t = self.inst(now);
        let mut closed = false;
        for c in self.conns.values_mut() {
            let to_k = c.peer == Some(k) || matches!(&c.role, Role::Dialler { pin } if *pin == k);
            if to_k && !c.closed && !c.asks_to_join() {
                close(c, t, r);
                closed = true;
            }
        }
        // A queued dial with an invite's token is a join of mine, spared like a join's connection (none waits here
        // today: `take_reply` drives them at once).
        self.dials.retain(|d| d.2 != k || !d.3.is_empty());
        if closed {
            self.lifecycle.push_back(Lifecycle::Refused { peer: k, refusal: r.clone(), by_me: true });
        }
    }

    /// Rendezvous records dropped on this member because their sender wasn't on its member list yet (6.7).
    pub fn rendezvous_dropped(&self) -> u64 {
        self.rdv_dropped
    }

    /// Keep lane messages for a peer being redialled (L2), up to `ORPHAN_CAP` bytes; past it, count them dropped.
    fn stash(&mut self, peer: PeerId, msgs: Vec<(Lane, Bytes)>) {
        let (kept, bytes) = self.orphans.entry(peer).or_default();
        for (lane, b) in msgs {
            if *bytes + b.len() > ORPHAN_CAP {
                self.no_link_drops += 1;
                continue;
            }
            *bytes += b.len();
            kept.push((lane, b));
        }
    }

    /// Lane messages sent to a peer with no connection (never connected, down and not redialled, or past
    /// `ORPHAN_CAP` or a redial that ended without a link), which nothing carries. pe-agree's head announcements reveal what they held, and its fetch fills
    /// it (v0.1.3 transport audit, L1).
    pub fn no_link_drops(&self) -> u64 {
        self.no_link_drops
    }

    /// I became a member (pe-agree's join completed): from now on I admit peers. A connection confirmed while I joined
    /// and not welcomed yet is another joiner's, let in beside me (6.7): each of us waited for the other's welcome, which
    /// only a member sends. It is a member's from now on, and its hello, if it is here, goes to the app like any other's.
    ///
    /// It may also be a welcome member's own dial that hasn't welcomed me yet. While the app still takes the world it
    /// refuses a connection it didn't dial ([`Core::welcome_dial`]); its mesh dials that member again within seconds.
    pub fn set_member(&mut self, member: bool) {
        self.cfg.member = member;
        if !member {
            return;
        }
        let (games, members) = (&self.games, &self.members);
        for c in self.conns.values_mut().filter(|c| !c.member && !c.welcomed && !c.closed) {
            let Some(peer) = c.peer else { continue };
            c.member = true;
            if let Some(h) = &c.theirs {
                let from = c.validated.filter(|a| *a == c.q.remote_address());
                c.game = game_of(games, members, &peer, h.tag);
                self.events.push(NetEvent::JoinRequest { peer, hello: h.encode().into(), from, game: c.game });
            }
        }
        // Another game's than the member's I know goes beside it, as one whose hello comes from now on does.
        let others: Vec<(PeerId, ConnectionHandle)> = (self.peers.iter())
            .filter(|(_, h)| self.conns.get(h).is_some_and(|c| !c.closed && !c.admitted && c.game == PeerGame::Other))
            .map(|(p, h)| (*p, *h))
            .collect();
        for (p, h) in others {
            self.peers.remove(&p);
            self.returning.insert(p, h);
        }
    }

    fn inst(&mut self, now: HostTime) -> Instant {
        self.now = self.now.max(now);
        let o = *self.origin.get_or_insert(now);
        self.base + Duration::from_nanos(u64::try_from(now.0 - o.0).unwrap_or(0))
    }

    fn host(&self, t: Instant) -> HostTime {
        let o = self.origin.unwrap_or(HostTime(0));
        o.plus(t.saturating_duration_since(self.base))
    }

    /// Dial an invite: its addresses `T_stagger` apart, all pinning its key (6.2). The app checks the expiry.
    pub fn dial(&mut self, now: HostTime, invite: &Invite) {
        let pin = MemberKey(invite.key);
        // (One endpoint) The invite names its session's tag: the dial names it too.
        if invite.tag != [0; 4] {
            self.note_tag(pin, invite.tag);
        }
        for (i, a) in invite.addrs.iter().enumerate() {
            let at = now.plus(self.cfg.t_stagger * u32::try_from(i).unwrap_or(u32::MAX));
            self.dials.push((at, *a, pin, invite.id.to_vec()));
        }
        self.drive(now);
    }

    /// Dial `peer` at `addrs` with no token, as the welcome's mesh does (6.7): a new member connects to any member it
    /// was missing, such as one that refused its first dial before it knew of the join. Skipped while a connection to
    /// it is live, or an attempt of its redial is out, and at each address where it is being dialled already: one of those that it
    /// lists may answer nobody, and such a dial goes on for `t_idle`. It must not keep the others from being tried again.
    /// (One endpoint) `peer`'s session in this domain has `tag`: a dial to it names it from now on.
    pub fn note_tag(&mut self, peer: PeerId, tag: pe_net_crypto::quinn::Tag) {
        self.tags.insert(peer, tag);
    }

    pub fn dial_member(&mut self, now: HostTime, peer: PeerId, addrs: &[SocketAddr]) {
        let redials = self.redials.contains_key(&peer) && self.dialling(&peer);
        if peer == self.me() || self.live(&peer) || redials || self.presence.is_removed(&peer) {
            return;
        }
        for a in addrs {
            if !self.dialling_at(&peer, *a) {
                self.dials.push((now, *a, peer, Vec::new()));
            }
        }
        self.drive(now);
    }

    /// Take a joiner's reply code (2.4): dial its addresses at once. My Initial packets are the punch packets; the
    /// lower-client-key rule keeps one connection if both dials succeed.
    pub fn take_reply(&mut self, now: HostTime, reply: &Reply) {
        let pin = MemberKey(reply.key);
        // (The split-on-proof item, @neon-reviewer's Low) Nothing dials a key the session split from.
        if self.presence.is_split(&pin) {
            return;
        }
        // (One endpoint) The reply names the joiner's session's tag: the dial back names it.
        if reply.tag != [0; 4] {
            self.note_tag(pin, reply.tag);
        }
        for a in &reply.addrs {
            self.dials.push((now, *a, pin, reply.invite_id.to_vec()));
        }
        self.drive(now);
    }

    /// While taking an image, the app can reciprocate a checked donor's hello only on our own
    /// tokenless dial. Check the live connection here: an incoming dial may have replaced it since
    /// the event was queued. Never act on an unrelated join or a link already admitted.
    ///
    /// Once my own dial to them was welcomed, theirs is as well: the two crossed, and whichever wins the contest (6.2) is the same link to the
    /// same key. Refused, it took the link with it that was up already (case 26, batch 522: 15 s without each other).
    pub fn welcome_dial(&mut self, now: HostTime, peer: PeerId, welcome: &Welcome, refusal: Refusal) {
        let Some(c) = self.peers.get(&peer).and_then(|h| self.conns.get(h)) else { return };
        if c.closed || c.admitted || !c.hello.token.is_empty() || c.theirs.as_ref().is_none_or(|h| !h.token.is_empty())
        {
            return;
        }
        if matches!(c.role, Role::Dialler { pin } if pin == peer) || self.reciprocated.contains(&peer) {
            self.reciprocated.insert(peer);
            self.admit(now, peer, welcome);
        } else {
            self.refuse(now, peer, refusal);
        }
    }

    /// Admit a peer whose `JoinRequest` I raised: send the welcome (6.4).
    ///
    /// (M3 A8, 1i) Another game's of a member's ([`PeerGame::Other`]) takes the known game's place now, whose connection
    /// closes, and whose redial and kept messages end. It is the member's known game only once [`Core::adopt_game`]
    /// says so: a join that fails before the session agrees leaves the next try another game's again (@shader-lang).
    pub fn admit(&mut self, now: HostTime, peer: PeerId, welcome: &Welcome) {
        if let Some(h) = self.returning.remove(&peer)
            && self.conns.get(&h).is_some_and(|c| !c.closed)
        {
            self.drop_known_game(now, peer);
            self.peers.insert(peer, h);
        }
        let Some(h) = self.peers.get(&peer).copied() else { return };
        // (One endpoint) The members' tags as this session knows them, and its own: the joiner's mesh dials name them.
        let mut welcome = welcome.clone();
        let known = welcome.members.iter().filter_map(|(k, _)| self.tags.get(k).map(|t| (*k, *t)));
        let more: Vec<_> = known
            .chain([(self.me(), self.cfg.hello.tag)])
            .filter(|(k, t)| *t != [0; 4] && !welcome.tags.iter().any(|(x, _)| x == k))
            .collect();
        welcome.tags.extend(more);
        if let Some(c) = self.conns.get_mut(&h)
            && c.member
            && c.theirs.is_some()
            && !c.admitted
            && !c.closed
        {
            c.admitted = true;
            // A member's join from a game not known here says nothing yet either.
            let joins = c.theirs.as_ref().is_some_and(|x| !x.token.is_empty()) && self.members.contains(&peer);
            if c.game != PeerGame::Other
                && !joins
                && let Some(tag) = c.theirs.as_ref().map(|x| x.tag).filter(|t| *t != [0; 4])
            {
                self.games.insert(peer, tag);
            }
            c.state = LinkState::Welcomed;
            let mut b = vec![K_WELCOME];
            b.extend_from_slice(&welcome.encode());
            open_stream(c, 10, b.into());
            c.open_recv = true;
            // Between two members, the peer's welcome may already be here, held until now (6.4).
            c.open_send = c.welcomed;
            update_open(c, &mut self.events, &mut self.told_up);
        }
        self.drive(now);
    }

    /// Refuse a peer: close with the reason (6.6).
    /// (M3 A8, 1i) Undecided, another game's of a member's is the one refused, and the known game's link stands, unless the
    /// key itself is out (removed, or split from).
    pub fn refuse(&mut self, now: HostTime, peer: PeerId, refusal: Refusal) {
        let out = matches!(refusal.code, CloseCode::Removed | CloseCode::Split);
        self.reciprocated.remove(&peer);
        let held = self.returning.remove(&peer).filter(|h| self.conns.get(h).is_some_and(|c| !c.closed));
        if let Some(h) = held {
            let t = self.inst(now);
            if let Some(c) = self.conns.get_mut(&h) {
                close(c, t, &refusal);
            }
            self.lifecycle.push_back(Lifecycle::Refused { peer, refusal: refusal.clone(), by_me: true });
        }
        if (held.is_none() || out)
            && let Some(h) = self.peers.get(&peer).copied()
        {
            let t = self.inst(now);
            if let Some(c) = self.conns.get_mut(&h) {
                close(c, t, &refusal);
            }
            self.lifecycle.push_back(Lifecycle::Refused { peer, refusal, by_me: true });
        }
        self.drive(now);
    }

    /// (M3 A8, 1i) The session agreed that `peer` came back from another game: it is the member's from now on. `tag`: that
    /// game's, from its hello, or `None` if none came here. What still stands to the game known before closes, a redial
    /// of it and the messages kept for it end, and the new one is dialled where a member introduced it, unless it is
    /// connected already. The same call again changes nothing.
    pub fn adopt_game(&mut self, now: HostTime, peer: PeerId, tag: Option<pe_net_crypto::quinn::Tag>) {
        let tag = tag.filter(|t| *t != [0; 4]);
        let told = self.told_games.remove(&peer).filter(|(t, _)| tag.is_none_or(|x| x == *t));
        match tag {
            Some(t) => self.games.insert(peer, t),
            None => self.games.remove(&peer),
        };
        // The new game's tag, for every dial to it from now on: with none from a hello, the one it was introduced with.
        if let Some(t) = tag.or(told.as_ref().map(|(t, _)| *t)) {
            self.tags.insert(peer, t);
        }
        let theirs = |h: &ConnectionHandle| {
            self.conns.get(h).filter(|c| !c.closed).and_then(|c| c.theirs.as_ref()).map(|x| x.tag)
        };
        let new = |t: [u8; 4]| tag == Some(t) || t == [0; 4];
        let here = self.peers.get(&peer).and_then(theirs);
        let connected = here.is_some_and(new) || self.returning.get(&peer).and_then(theirs).is_some();
        if here.is_none_or(|t| !new(t)) {
            self.drop_known_game(now, peer);
        }
        if let Some((_, addrs)) =
            told.filter(|_| !connected && !self.dialling(&peer) && !self.presence.is_removed(&peer))
        {
            let room = MAX_RDV_DIALS.saturating_sub(self.pending_dials());
            self.dials.extend(addrs.into_iter().take(room).map(|a| (now, a, peer, Vec::new())));
        }
        self.drive(now);
    }

    /// The game known as `peer`'s gives way to another of its: its connection closes, its redial ends, and what was kept
    /// for it or not sent yet is dropped and counted (what the old game missed is no use to the new one, whose own fetch
    /// asks for what it lacks).
    fn drop_known_game(&mut self, now: HostTime, peer: PeerId) {
        let t = self.inst(now);
        if let Some(h) = self.peers.remove(&peer)
            && let Some(c) = self.conns.get_mut(&h).filter(|c| !c.closed)
        {
            let was_up = matches!(c.state, LinkState::Up | LinkState::Degraded);
            let (msgs, unread) = owed(c);
            self.no_link_drops += unread + msgs.len() as u64;
            c.superseded = true;
            close(c, t, &Refusal { code: CloseCode::Left, detail: OTHER_GAME.into() });
            self.clock.forget(&peer);
            if was_up {
                self.down(peer);
            }
        }
        self.end_redial(now, peer);
    }

    /// (The split-on-proof item) The session split from `peer`: every connection to it, live or connecting, a join's
    /// included, closes with [`Refusal::split`] (code 10), its redial and queued dials end, and from now on every
    /// handshake of it is refused with that code and nothing dials it ([`Presence::split`]). pe-app calls it before it
    /// signs `Remove{peer, Split}`, so with two players that entry never reaches `peer`.
    pub fn split(&mut self, now: HostTime, peer: PeerId) {
        if peer == self.me() || !self.presence.split(peer) {
            return;
        }
        self.end_redial(now, peer);
        let r = Refusal::split();
        let t = self.inst(now);
        let mut closed = false;
        for c in self.conns.values_mut() {
            let to_k = c.peer == Some(peer) || matches!(&c.role, Role::Dialler { pin } if *pin == peer);
            if to_k && !c.closed {
                close(c, t, &r);
                closed = true;
            }
        }
        self.dials.retain(|d| d.2 != peer);
        if closed {
            self.lifecycle.push_back(Lifecycle::Refused { peer, refusal: r, by_me: true });
        }
        self.drive(now);
    }

    /// This endpoint stops: every open connection closes with code 0 (`Left`), so each peer learns at once rather
    /// than after `T_idle` (6.5). The close packets are in `poll_transmit` when this returns.
    pub fn close_all(&mut self, now: HostTime) {
        self.redials.clear();
        let t = self.inst(now);
        for c in self.conns.values_mut().filter(|c| !c.closed) {
            close(c, t, &Refusal { code: CloseCode::Left, detail: "stopped".into() });
        }
        for b in self.browse.values_mut() {
            browse_close(b, t, CloseCode::Left, "stopped", &mut self.lifecycle);
        }
        self.drive(now);
    }

    /// A UDP datagram arrived.
    pub fn handle_datagram(&mut self, now: HostTime, from: SocketAddr, data: &[u8]) {
        if crate::status::is_status(data) {
            return self.on_status(now, from, data);
        }
        let t = self.inst(now);
        let mut buf = Vec::new();
        self.check_settled();
        match self.endpoint.handle(t, from, None, None, BytesMut::from(data), &mut buf) {
            // (Q6) A source the network level doesn't admit is offered no browse ALPN, so its browse fails as at a
            // machine that isn't browsable (6.9); a member's handshake from it goes on as ever.
            // (One endpoint, @design-reviewer's lockout M) On a mux under load, a new connection from an address not
            // yet validated gets a Retry: no state, and its id is held only briefly, so spoofed Initials that never
            // answer can't fill the session's cap. An address that comes back with the token is accepted as ever.
            Some(DatagramEvent::NewConnection(inc))
                if !inc.remote_address_validated()
                    && inc.may_retry()
                    && self.cfg.mux.as_ref().is_some_and(|m| m.ledger.under_load()) =>
            {
                self.settle_ids(None);
                match self.endpoint.retry(inc, &mut buf) {
                    Ok(tx) => self.out.push_back(Transmit { to: tx.destination, bytes: buf[..tx.size].to_vec() }),
                    Err(e) => self.endpoint.ignore(e.into_incoming()),
                }
                if let Some(m) = &self.cfg.mux {
                    m.ledger.hold_retry(m.ledger.take_fresh());
                }
            }
            Some(DatagramEvent::NewConnection(inc)) => {
                // Anything `handle` drew belongs to no connection.
                self.settle_ids(None);
                // (Private) On a mux, a connection whose first id named the reserved tag is the machine-wide ask: it
                // is offered `pe-here/1` alone, always; no other is offered it (transport.md 6.10).
                let named = Cids::tag_of_initial(inc.orig_dst_cid()) == Some(crate::mux::RESERVED);
                // Its first id must prove the dialler knows this machine's key (`Cids::here_proved`; after a Retry, the
                // original id the token carries): otherwise nothing comes back, as the mux already drops it.
                let here =
                    named && self.cfg.mux.is_some() && Cids::here_proved(inc.orig_dst_cid(), &self.identity.public());
                let plain =
                    (self.browsable && !self.browse_admits(inc.remote_address())).then(|| self.server_plain.clone());
                let config = if here { Some(self.server_here.clone()) } else { plain };
                if named && !here {
                    self.endpoint.ignore(inc);
                    self.settle_ids(None);
                    self.drive(now);
                    return;
                }
                match self.endpoint.accept(inc, t, &mut buf, config) {
                    Ok((h, q)) => {
                        let hello = self.cfg.hello.clone();
                        self.conns.insert(
                            h,
                            Conn::new(q, Role::Acceptor, hello, self.cfg.lanes.clone(), self.cfg.budget.clone()),
                        );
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
                } else if let Some(b) = self.browse.get_mut(&h) {
                    b.q.handle_event(ev);
                }
            }
            Some(DatagramEvent::Response(tx)) => {
                self.out.push_back(Transmit { to: tx.destination, bytes: buf[..tx.size].to_vec() })
            }
            None => {}
        }
        // (One endpoint) Ids quinn drew for no connection (a refused Initial's close, a Retry) leave at once.
        self.settle_ids(None);
        self.drive(now);
    }

    /// (One endpoint, @engine-architect's M1 on a7c55f9df) On a mux: the ids this session's generator claimed since
    /// the last call belong to connection `h`, the one whose endpoint call just ran (`None`: none came of them, so
    /// they leave the table now). A connection that is gone (drained, or never kept) releases every id it held. Off a
    /// mux, nothing.
    /// (Debug) No claim waits to be attributed: every endpoint call's ids were settled before the next call, so none
    /// can be credited to another connection (@engine-architect's check).
    fn check_settled(&self) {
        debug_assert!(self.cfg.mux.as_ref().is_none_or(|m| m.ledger.settled()), "connection ids left unattributed");
    }

    /// (Debug) Every connection holding ids is still kept: none leaks toward the cap.
    fn check_owned(&self) {
        debug_assert!(
            self.owned_ids.keys().all(|h| self.conns.contains_key(h) || self.browse.contains_key(h)),
            "ids held for a connection that is gone"
        );
    }

    fn settle_ids(&mut self, h: Option<ConnectionHandle>) {
        let Some(ledger) = self.cfg.mux.as_ref().map(|m| m.ledger.clone()) else { return };
        let fresh = ledger.take_fresh();
        match h {
            Some(h) if self.conns.contains_key(&h) || self.browse.contains_key(&h) => {
                self.owned_ids.entry(h).or_default().extend(fresh);
            }
            Some(h) => {
                let mut ids = self.owned_ids.remove(&h).unwrap_or_default();
                ids.extend(fresh);
                ledger.release(&ids);
            }
            None => ledger.release(&fresh),
        }
    }

    /// Time passed: timers fire.
    pub fn handle_timeout(&mut self, now: HostTime) {
        let t = self.inst(now);
        for c in self.conns.values_mut() {
            if c.q.poll_timeout().is_some_and(|d| d <= t) {
                c.q.handle_timeout(t);
            }
        }
        for b in self.browse.values_mut() {
            if b.q.poll_timeout().is_some_and(|d| d <= t) {
                b.q.handle_timeout(t);
            }
        }
        self.drive(now);
    }

    /// The next packet to send.
    pub fn poll_transmit(&mut self) -> Option<Transmit> {
        self.out.pop_front()
    }

    /// When to call [`Core::handle_timeout`] next.
    /// (`&mut`, as quinn-proto's own `poll_timeout` is.)
    pub fn poll_timeout(&mut self) -> Option<HostTime> {
        if self.dirty {
            return Some(self.now);
        }
        let quinn = self.conns.values_mut().filter_map(|c| c.q.poll_timeout()).min().map(|t| self.host(t));
        let lanes = self.conns.values().filter(|c| c.open_send).filter_map(|c| c.link.next_timeout()).min();
        let dial = self.dials.iter().map(|d| d.0).min();
        let redial = self.redials.values().map(|r| r.until.map_or(r.next, |u| r.next.min(u))).min();
        let ping = (!self.conns.is_empty()).then_some(self.next_ping);
        let t_degraded = self.cfg.t_degraded;
        let up = self.conns.values().filter(|c| !c.closed && c.state == LinkState::Up);
        let degraded = up.map(|c| c.heard_at.plus(t_degraded)).min();
        let t_welcome = self.cfg.t_welcome;
        let welcome = self
            .conns
            .values()
            .filter(|c| !c.closed && c.state != LinkState::Up)
            .filter_map(|c| c.confirmed_at.map(|at| at.plus(t_welcome)))
            .min();
        let browse = self.browse_timeout();
        [quinn, lanes, dial, redial, ping, degraded, welcome, browse].into_iter().flatten().min()
    }

    /// The lifecycle's outcomes since the last call.
    pub fn poll_lifecycle(&mut self) -> Option<Lifecycle> {
        self.lifecycle.pop_front()
    }

    /// The peers with a connection.
    pub fn peers(&self) -> Vec<PeerId> {
        self.peers.keys().copied().collect()
    }

    /// The peer's hello, once it has arrived (the app reads it with a `JoinRequest`).
    pub fn hello_of(&self, peer: &PeerId) -> Option<&Hello> {
        // Another game's of a member's that waits for the app's decision first.
        let conn = |h: &ConnectionHandle| self.conns.get(h).filter(|c| !c.closed);
        let held = self.returning.get(peer).and_then(conn);
        held.or_else(|| self.peers.get(peer).and_then(|h| self.conns.get(h))).and_then(|c| c.theirs.as_ref())
    }

    /// Run everything that is due: dials, quinn's events, the lanes, and the packets out.
    fn drive(&mut self, now: HostTime) {
        self.dirty = false;
        let t = self.inst(now);
        self.redial(now, t);
        let due: Vec<_> = {
            let (due, later): (Vec<_>, Vec<_>) = self.dials.drain(..).partition(|d| d.0 <= now);
            self.dials = later;
            due
        };
        for (_, addr, pin, token) in due {
            // Already connected: the first confirmed dial won (6.2). A connection closed here and still draining
            // (a refusal, `T_welcome`) is not a connection (@engine-architect's Low 1 on net/app-net f7d31a31).
            if self
                .peers
                .get(&pin)
                .and_then(|h| self.conns.get(h))
                .is_some_and(|c| c.state != LinkState::Connecting && !c.closed)
            {
                continue;
            }
            if let Some((h, q)) = self.connect(t, addr, &pin, ALPN) {
                let mut hello = self.cfg.hello.clone();
                hello.token = token;
                // (One endpoint) The session this dial means, which its Initials name too (`connect`).
                hello.meant = self.tags.get(&pin).copied().unwrap_or_default();
                self.conns.insert(
                    h,
                    Conn::new(q, Role::Dialler { pin }, hello, self.cfg.lanes.clone(), self.cfg.budget.clone()),
                );
            }
        }
        if now >= self.next_ping {
            self.clock_round(now);
        }
        let handles: Vec<ConnectionHandle> = self.conns.keys().copied().collect();
        for h in handles {
            self.check_settled();
            self.drive_conn(now, t, h);
            self.settle_ids(Some(h));
        }
        if self.introduce() {
            let handles: Vec<ConnectionHandle> = self.conns.keys().copied().collect();
            for h in handles {
                self.check_settled();
                self.drive_conn(now, t, h);
                self.settle_ids(Some(h));
            }
        }
        if !self.browse.is_empty() {
            let gate = self.browse_step(now);
            let handles: Vec<ConnectionHandle> = self.browse.keys().copied().collect();
            for h in handles {
                self.check_settled();
                self.drive_browse(now, t, h, Vec::new(), None, gate);
                self.settle_ids(Some(h));
            }
        }
        self.tell_ended();
        self.check_owned();
    }

    /// The browse gate (transport.md 4.4): browse replies send only while every live member link lets its low lanes
    /// send (its queueing delay under `D_guard`) and none is Degraded; and at most a quarter of the smallest live
    /// member link's rate, at least `RATE_MIN`, or `RATE_ALONE` with no member link. (open, bytes a second).
    fn browse_gate(&self) -> (bool, u64) {
        let live = |c: &&Conn| !c.closed && c.peer.is_some() && matches!(c.state, LinkState::Up | LinkState::Degraded);
        let mut open = true;
        let mut least: Option<u64> = None;
        // (Q6, @engine-architect's ruling on slice 4) Besides the members' own delay guard, the browse gate shuts at
        // half `D_guard` on the link's fast queue signal (lanes.rs `fast_queue`), which sees a queue a few samples
        // after it builds; on srtt alone a thin uplink filled before the gate shut.
        let half = self.cfg.budget.d_guard / 2;
        for c in self.conns.values().filter(live) {
            open &= c.state == LinkState::Up
                && c.budget.low_lanes_may_send()
                && c.link.fast_queue(self.now).is_none_or(|q| q < half);
            least = Some(least.map_or(c.budget.bps(), |m| m.min(c.budget.bps())));
        }
        (open, least.map_or(browse::RATE_ALONE, |m| (m / 4).max(browse::RATE_MIN)))
    }

    /// The gate now and the browse's rate (transport.md 4.5): with member links live, [`browse::Rate`] under the cap;
    /// with none, the cap (`RATE_ALONE`), since there is no member link to protect, and the rate starts over.
    fn browse_step(&mut self, now: HostTime) -> (bool, u64) {
        let (open, cap) = self.browse_gate();
        let limited = std::mem::take(&mut self.browse_limited);
        if self.browse_alone() {
            self.browse_rate = browse::Rate::default();
            return (open, cap);
        }
        (open, self.browse_rate.step(now, open, cap, limited))
    }

    /// No live member link: the browse has nothing to protect.
    fn browse_alone(&self) -> bool {
        !self
            .conns
            .values()
            .any(|c| !c.closed && c.peer.is_some() && matches!(c.state, LinkState::Up | LinkState::Degraded))
    }

    /// The browse connections' next timer: quinn's, idle and lifetime, and the gate's bucket while it is what a
    /// reply waits for.
    fn browse_timeout(&mut self) -> Option<HostTime> {
        if self.browse.is_empty() {
            return None;
        }
        let quinn: Vec<Instant> = self.browse.values_mut().filter_map(|b| b.q.poll_timeout()).collect();
        let mut at: Vec<HostTime> = quinn.into_iter().map(|i| self.host(i)).collect();
        let (open, cap) = self.browse_gate();
        let rate = if self.browse_alone() { cap } else { self.browse_rate.now() };
        let lim = self.cfg.browse;
        for b in self.browse.values().filter(|b| b.open && !b.closed) {
            let idle = if b.here { lim.here_idle } else { lim.t_idle };
            at.push(b.last.plus(idle).min(b.since.plus(lim.t_hard)));
            if !b.under_way() {
                at.push(b.since.plus(lim.t_life));
            }
            if b.serve
                && open
                && let Some((_, rest)) = &b.out
                && let Some(r) = self.bucket.ready_at(self.now, rate, rest.len() as u64)
            {
                at.push(r);
            }
        }
        at.into_iter().min()
    }

    /// A served connection's handshake is done (its ALPN is browse): it leaves `conns` for `browse`, refused at once
    /// over the limits (6.9), which count by source address since keys are free, or while not browsable.
    fn adopt_browse(
        &mut self,
        now: HostTime,
        t: Instant,
        h: ConnectionHandle,
        readable: Vec<StreamId>,
        lost: Option<ConnectionError>,
        here: bool,
    ) {
        let Some(c) = self.conns.remove(&h) else { return };
        let q = c.q;
        let from = q.remote_address();
        let key = peer_key(&q);
        self.browse_next += 1;
        let mut b = BrowseConn::new(SERVED | self.browse_next, q, true, key.unwrap_or(MemberKey([0; 32])), from, now);
        b.open = true;
        b.here = here;
        let src = browse::source(from);
        let lim = self.cfg.browse;
        // (Private) `pe-here/1` connections count apart from the browse connections, under their own caps.
        let (all, same) = self
            .browse
            .values()
            .filter(|o| o.serve && !o.closed && o.here == here)
            .fold((0, 0), |(a, n), o| (a + 1, n + usize::from(browse::source(o.from) == src)));
        let (max_all, max_same) =
            if here { (lim.here_max_conns, lim.here_per_source) } else { (lim.max_conns, lim.max_per_source) };
        // Nothing was raised for it yet: a refusal here raises nothing either.
        b.told = true;
        if key.is_none() {
            browse_close(&mut b, t, CloseCode::Fault, "no peer key", &mut self.lifecycle);
        } else if here {
            // Asks a minute from one source: counted as they are taken, so a refused one counts too.
            self.here_asks.retain(|_, v| {
                while v.front().is_some_and(|x| now >= x.plus(Duration::from_secs(60))) {
                    v.pop_front();
                }
                !v.is_empty()
            });
            let asks = self.here_asks.entry(src).or_default();
            let minute = asks.len() >= lim.here_per_min;
            if !minute {
                asks.push_back(now);
            }
            if minute || all >= max_all || same >= max_same {
                browse_close(&mut b, t, CloseCode::Overloaded, "busy", &mut self.lifecycle);
            } else {
                b.told = false;
            }
        } else if !self.browsable || !self.browse_admits(from) {
            browse_close(&mut b, t, CloseCode::Left, "not browsable", &mut self.lifecycle);
        } else if all >= max_all || same >= max_same {
            browse_close(&mut b, t, CloseCode::Overloaded, "browse busy", &mut self.lifecycle);
        } else {
            b.told = false;
        }
        self.browse.insert(h, b);
        let gate = self.browse_step(now);
        self.drive_browse(now, t, h, readable, lost, gate);
    }

    /// One browse connection's turn: quinn's events, its message in, its message out (a server's through the gate),
    /// its timers, its packets.
    fn drive_browse(
        &mut self,
        now: HostTime,
        t: Instant,
        h: ConnectionHandle,
        mut readable: Vec<StreamId>,
        mut lost: Option<ConnectionError>,
        (gate_open, rate): (bool, u64),
    ) {
        let lim = self.cfg.browse;
        let Some(b) = self.browse.get_mut(&h) else { return };
        while let Some(ev) = b.q.poll_endpoint_events() {
            if let Some(back) = self.endpoint.handle_event(h, ev) {
                b.q.handle_event(back);
            }
        }
        let mut connected = false;
        while let Some(e) = b.q.poll() {
            match e {
                Event::Connected => connected = true,
                Event::ConnectionLost { reason } => lost = Some(reason),
                Event::Stream(StreamEvent::Opened { dir: Dir::Uni }) => {
                    while let Some(id) = b.q.streams().accept(Dir::Uni) {
                        readable.push(id);
                    }
                }
                Event::Stream(StreamEvent::Readable { id }) => readable.push(id),
                Event::Stream(StreamEvent::Finished { id } | StreamEvent::Stopped { id, .. })
                    if b.unacked == Some(id) =>
                {
                    b.unacked = None;
                    b.last = now;
                    // (Private) An ask's connection carries one answer: acknowledged, it closes, so its slot frees
                    // at once and the minute's cap counts asks (@engine-architect's M1 and M2).
                    if b.serve && b.here {
                        browse_close(b, t, CloseCode::Left, "answered", &mut self.lifecycle);
                    }
                }
                _ => {}
            }
        }
        if connected && !b.serve {
            if peer_key(&b.q) == Some(b.key) {
                b.open = true;
                b.since = now;
                b.last = now;
                self.lifecycle.push_back(Lifecycle::Browse(BrowseEvent::Open { conn: b.id }));
            } else {
                browse_close(b, t, CloseCode::Fault, "not the pinned key", &mut self.lifecycle);
            }
        }
        // In: one message at a time.
        readable.sort();
        readable.dedup();
        for id in readable {
            if b.closed {
                break;
            }
            let msg = match browse_read(b, id, now) {
                Ok(None) => continue,
                Ok(Some(m)) => m,
                Err(what) => {
                    browse_close(b, t, CloseCode::Fault, &what, &mut self.lifecycle);
                    break;
                }
            };
            b.last = now;
            if b.serve {
                let r = match browse::Request::decode(&msg) {
                    Ok(_) if b.asked.is_some() || b.out.is_some() => {
                        browse_close(b, t, CloseCode::Fault, "browse: a second request in flight", &mut self.lifecycle);
                        break;
                    }
                    Ok(_) if b.here && b.taken => {
                        browse_close(b, t, CloseCode::Fault, "pe-here: one ask per connection", &mut self.lifecycle);
                        break;
                    }
                    Ok(r) => r,
                    Err(f) => {
                        browse_close(b, t, CloseCode::Fault, &f.to_string(), &mut self.lifecycle);
                        break;
                    }
                };
                b.taken = true;
                // (Private) A `pe-here/1` connection takes only the ask, and a browse connection never: anything
                // else is answered Unavailable here, before the app hears of it.
                if b.here != matches!(r.ask, browse::Ask::Here) {
                    b.out = Some((None, refusal(r.id, browse::Refused::Unavailable).into()));
                    continue;
                }
                // The rate limits answer Busy here, before the app hears of it.
                let busy = now >= b.since.plus(lim.t_life)
                    || match r.ask {
                        browse::Ask::List => {
                            while b.lists.front().is_some_and(|x| now >= x.plus(Duration::from_secs(1))) {
                                b.lists.pop_front();
                            }
                            let over = b.lists.len() >= lim.lists_per_s;
                            if !over {
                                b.lists.push_back(now);
                            }
                            over
                        }
                        browse::Ask::Object(_) => {
                            self.copy_bytes.get(&browse::source(b.from)).is_some_and(|(at, n)| {
                                now < at.plus(Duration::from_secs(60)) && *n >= lim.copy_bytes_per_min
                            })
                        }
                        // Counted per connection as it was taken (`adopt_browse`).
                        browse::Ask::Here => false,
                    };
                if busy {
                    b.out = Some((None, refusal(r.id, browse::Refused::Busy).into()));
                } else {
                    b.asked = Some(r.id);
                    let ev = BrowseEvent::Request { conn: b.id, key: b.key, from: b.from, request: r };
                    self.lifecycle.push_back(Lifecycle::Browse(ev));
                }
            } else {
                match browse::Reply::decode(&msg) {
                    Ok(r) if b.asked == Some(r.id) => {
                        b.asked = None;
                        self.lifecycle.push_back(Lifecycle::Browse(BrowseEvent::Reply { conn: b.id, reply: r }));
                    }
                    Ok(_) => {
                        browse_close(b, t, CloseCode::Fault, "browse: a reply to nothing asked", &mut self.lifecycle);
                        break;
                    }
                    Err(f) => {
                        browse_close(b, t, CloseCode::Fault, &f.to_string(), &mut self.lifecycle);
                        break;
                    }
                }
            }
        }
        // Out: a server's reply only through the browse gate, in what the bucket allows; quinn's own send window
        // (`W_send`) bounds what it holds unsent, so no more than about a chunk waits in quinn when the gate shuts.
        let mut sent_all = None;
        if b.open
            && !b.closed
            && let Some((sid, rest)) = &mut b.out
        {
            if sid.is_none() {
                *sid = b.q.streams().open(Dir::Uni);
            }
            if let Some(id) = *sid {
                let allow = match (b.serve, gate_open) {
                    (false, _) => usize::MAX,
                    (true, true) => usize::try_from(self.bucket.fill(now, rate)).unwrap_or(usize::MAX),
                    (true, false) => 0,
                };
                let n = rest.len().min(allow);
                // Held back by the rate or the gate, not by quinn's window: the rate may rise (`browse::Rate`).
                if b.serve && n < rest.len() {
                    self.browse_limited = true;
                }
                if n > 0
                    && let Ok(w) = b.q.send_stream(id).write(&rest[..n])
                {
                    let _ = rest.split_to(w);
                    if b.serve {
                        self.bucket.spend(w as u64);
                    }
                    if w > 0 {
                        b.last = now;
                    }
                }
                if rest.is_empty() {
                    let _ = b.q.send_stream(id).finish();
                    sent_all = Some(id);
                }
            }
        }
        if let Some(id) = sent_all {
            b.out = None;
            b.unacked = Some(id);
        }
        // Idle and lifetime (6.9): the Core's own, since the transport config's `T_idle` is the members'.
        if b.open && !b.closed {
            // Idle: nothing moved for `t_idle`, a reply under way included (every chunk read or written moves
            // `last`). The lifetime binds only between replies: a reply under way finishes (@engine-architect).
            if now >= b.last.plus(if b.here { lim.here_idle } else { lim.t_idle }) {
                browse_close(b, t, CloseCode::Left, "browse idle", &mut self.lifecycle);
            } else if !b.under_way() && now >= b.since.plus(lim.t_life) {
                browse_close(b, t, CloseCode::Left, "browse lifetime", &mut self.lifecycle);
            } else if now >= b.since.plus(lim.t_hard) {
                // The hard end: a reply still under way is cut, however it moves.
                browse_close(b, t, CloseCode::Left, "browse hard end", &mut self.lifecycle);
            }
        }
        loop {
            let mut buf = Vec::new();
            match b.q.poll_transmit(t, 1, &mut buf) {
                Some(tx) => self.out.push_back(Transmit { to: tx.destination, bytes: buf[..tx.size].to_vec() }),
                None => break,
            }
        }
        while let Some(ev) = b.q.poll_endpoint_events() {
            if let Some(back) = self.endpoint.handle_event(h, ev) {
                b.q.handle_event(back);
            }
        }
        if let Some(reason) = lost {
            b.closed = true;
            if !b.told {
                b.told = true;
                let why = match reason {
                    ConnectionError::ApplicationClosed(a) => {
                        format!("closed ({}): {}", a.error_code, String::from_utf8_lossy(&a.reason))
                    }
                    other => other.to_string(),
                };
                self.lifecycle.push_back(Lifecycle::Browse(BrowseEvent::Closed { conn: b.id, why }));
            }
        }
        if b.q.is_drained() {
            self.browse.remove(&h);
        }
    }

    /// The redials (6.5). A link up again ends its redial. Past `T_redial`, if there is one, it ends, reported `Lost`.
    /// Otherwise, when an attempt is due, the one still connecting is closed and every address is dialled again, the gap
    /// doubling up to `T_redial_max`, and past `T_redial_slow_after` up to `T_redial_slow`; while a connection to the peer
    /// is confirmed and awaiting its welcome, no new attempt starts.
    fn redial(&mut self, now: HostTime, t: Instant) {
        if self.redials.is_empty() {
            return;
        }
        let (max, slow) = self.cfg.redial.map_or((Duration::ZERO, Duration::ZERO), |p| (p.max, p.slow.max(p.max)));
        let keys: Vec<PeerId> = self.redials.keys().copied().collect();
        for k in keys {
            let held = self.peers.get(&k).and_then(|h| self.conns.get(h)).filter(|c| !c.closed).map(|c| c.state);
            if matches!(held, Some(LinkState::Up | LinkState::Degraded)) {
                self.redials.remove(&k);
                continue;
            }
            let Some(r) = self.redials.get_mut(&k) else { continue };
            let ended = r.until.is_some_and(|u| now >= u);
            if !ended && now < r.next {
                continue;
            }
            r.next = now.plus(r.gap);
            if held.is_some() && !ended {
                continue;
            }
            if ended {
                self.end_redial(now, k);
                self.lifecycle.push_back(Lifecycle::Lost { peer: k });
                continue;
            }
            r.gap = (r.gap * 2).min(if now >= r.slow_from { slow } else { max });
            let addrs = r.addrs.clone();
            self.drop_attempts(t, k);
            self.dials.extend(addrs.into_iter().map(|a| (now, a, k, Vec::new())));
        }
    }

    /// A redial ends without a link: its attempts still connecting are closed, and its dials not yet made dropped.
    fn end_redial(&mut self, now: HostTime, k: PeerId) {
        if let Some((kept, _)) = self.orphans.remove(&k) {
            self.no_link_drops += kept.len() as u64;
        }
        if self.redials.remove(&k).is_some() {
            let t = self.inst(now);
            self.drop_attempts(t, k);
            self.dirty = true;
        }
    }

    /// Close my attempts to `k` that are still connecting, and drop the dials to it no invite or reply asked for.
    fn drop_attempts(&mut self, t: Instant, k: PeerId) {
        let attempt = |c: &Conn| {
            !c.closed && c.state == LinkState::Connecting && matches!(&c.role, Role::Dialler { pin } if *pin == k)
        };
        for c in self.conns.values_mut().filter(|c| attempt(c)) {
            close(c, t, &Refusal { code: CloseCode::Left, detail: "redial".into() });
        }
        self.dials.retain(|d| d.2 != k || !d.3.is_empty());
    }

    /// Tell the app of `peer` something, at most [`MAX_NOTE`] bytes, in place of what was said before (6.11). Only on a
    /// link that is up: the app says it again when one comes up. Whether it was sent.
    pub fn send_note(&mut self, peer: &PeerId, bytes: &[u8]) -> bool {
        let Some(c) = self.peers.get(peer).and_then(|h| self.conns.get_mut(h)) else { return false };
        if c.closed || !(c.open_send && c.open_recv) || bytes.len() > MAX_NOTE {
            return false;
        }
        c.note_out += 1;
        let mut b = vec![K_NOTE];
        b.extend_from_slice(&c.note_out.to_be_bytes());
        b.extend_from_slice(bytes);
        open_stream(c, 2, b.into());
        self.dirty = true;
        true
    }

    /// A member introduces each newly up peer to its other up peers, and them to it (6.7). `true` if it did.
    fn introduce(&mut self) -> bool {
        let up = |c: &Conn| c.state == LinkState::Up && !c.closed && c.peer.is_some();
        let new: Vec<ConnectionHandle> =
            self.conns.iter().filter(|(_, c)| c.member && up(c) && !c.introduced).map(|(h, _)| *h).collect();
        if new.is_empty() {
            return false;
        }
        let all: Vec<(ConnectionHandle, PeerId, Vec<SocketAddr>)> = self
            .conns
            .iter()
            .filter(|(_, c)| up(c))
            .filter_map(|(h, c)| c.peer.map(|p| (*h, p, addresses(c))))
            .collect();
        let theirs = |c: &Conn| c.theirs.as_ref().map_or([0; 4], |x| x.tag);
        let tags: HashMap<ConnectionHandle, [u8; 4]> = self.conns.iter().map(|(h, c)| (*h, theirs(c))).collect();
        for h in new {
            let Some((_, p, pa)) = all.iter().find(|x| x.0 == h).cloned() else { continue };
            // Its own hello's, not the map's: a returning game is up here before the session adopts it (@shader-lang).
            let tag = |h: &ConnectionHandle| tags.get(h).copied().unwrap_or_default();
            let p_tag = tag(&h);
            for (oh, op, oa) in all.iter().filter(|x| x.0 != h) {
                let op_tag = tag(oh);
                if let Some(c) = self.conns.get_mut(&h) {
                    let mut b = vec![K_RENDEZVOUS];
                    b.extend_from_slice(&encode_rendezvous(op, op_tag, oa));
                    open_stream(c, 10, b.into());
                }
                if let Some(o) = self.conns.get_mut(oh) {
                    let mut b = vec![K_RENDEZVOUS];
                    b.extend_from_slice(&encode_rendezvous(&p, p_tag, &pa));
                    open_stream(o, 10, b.into());
                }
            }
            if let Some(c) = self.conns.get_mut(&h) {
                c.introduced = true;
            }
        }
        true
    }

    /// One clock round (5.2-5.6): ping every connected peer, tick, act on what the clock reports.
    fn clock_round(&mut self, now: HostTime) {
        for c in self.conns.values_mut().filter(|c| c.peer.is_some() && !c.closed) {
            c.link.send_control(Control::ClockPing { t1: now.0 });
        }
        self.clock.tick(now);
        for e in self.clock.events() {
            match e {
                ClockEvent::Ready => {
                    if let Some((epoch, rate)) = self.pending_start.take() {
                        self.clock.start(now, epoch, rate);
                    }
                    self.lifecycle.push_back(Lifecycle::ClockReady);
                }
                ClockEvent::Fault(f) => self.lifecycle.push_back(Lifecycle::ClockFault(f)),
            }
        }
        let every = if self.clock.is_ready() { self.cfg.t_sample } else { self.cfg.t_sample_fast };
        self.next_ping = now.plus(every);
    }

    fn connect(
        &mut self,
        t: Instant,
        addr: SocketAddr,
        pin: &PeerId,
        alpn: &[u8],
    ) -> Option<(ConnectionHandle, Connection)> {
        let tag = self.tags.get(pin).copied();
        if tag.is_none() && self.cfg.mux.is_some() {
            self.untagged_dials += 1;
        }
        self.connect_to(t, addr, pin, alpn, tag)
    }

    /// [`Core::connect`] naming `tag` (`None`: none, a socket of its own).
    fn connect_to(
        &mut self,
        t: Instant,
        addr: SocketAddr,
        pin: &PeerId,
        alpn: &[u8],
        tag: Option<pe_net_crypto::quinn::Tag>,
    ) -> Option<(ConnectionHandle, Connection)> {
        let rng = self.cfg.random;
        let p = pe_net_crypto::provider_with(rng);
        let ck = self.identity.certified_key(&p).ok()?;
        let mut cc = rustls::ClientConfig::builder_with_provider(p)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .ok()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedKey::new(&key(pin)).ok()?))
            .with_client_cert_resolver(Arc::new(rustls::client::AlwaysResolvesClientRawPublicKeys::new(ck)));
        cc.alpn_protocols = vec![alpn.to_vec()];
        let mut cfg = ClientConfig::new(Arc::new(QuicClientConfig::new(cc).ok()?));
        // (One endpoint) A dial to a session whose tag is known names it, so a mux there routes it to that session.
        match tag {
            // (Private) The machine-wide ask: tag 0 with the proof that this dialler knows the pinned key.
            Some(tag) if tag == crate::mux::RESERVED => {
                cfg.initial_dst_cid_provider(Cids::initial_dcid_here(rng, pin.0))
            }
            Some(tag) => cfg.initial_dst_cid_provider(Cids::initial_dcid_for(rng, tag)),
            None => cfg.initial_dst_cid_provider(Cids::initial_dcid(rng)),
        };
        cfg.transport_config(self.transport.clone());
        self.check_settled();
        let made = self.endpoint.connect(t, cfg, addr, "pe").ok();
        // (@engine-architect's M on c29421cab) The new connection's ids are its own at once, whichever map the caller
        // keeps it in; a failed dial's leave now.
        match (&made, self.cfg.mux.as_ref().map(|m| m.ledger.clone())) {
            (Some((h, _)), Some(ledger)) => self.owned_ids.entry(*h).or_default().extend(ledger.take_fresh()),
            (None, _) => self.settle_ids(None),
            (Some(_), None) => {}
        }
        made
    }

    fn drive_conn(&mut self, now: HostTime, t: Instant, h: ConnectionHandle) {
        let me = self.me();
        let Some(c) = self.conns.get_mut(&h) else { return };
        // quinn's own events, both ways with the endpoint.
        while let Some(ev) = c.q.poll_endpoint_events() {
            if let Some(back) = self.endpoint.handle_event(h, ev) {
                c.q.handle_event(back);
            }
        }
        let mut connected = false;
        let mut lost = None;
        let mut readable = Vec::new();
        while let Some(e) = c.q.poll() {
            match e {
                Event::Connected => connected = true,
                Event::ConnectionLost { reason } => lost = Some(reason),
                Event::Stream(StreamEvent::Opened { dir: Dir::Uni }) => {
                    while let Some(id) = c.q.streams().accept(Dir::Uni) {
                        readable.push(id);
                    }
                }
                Event::Stream(StreamEvent::Readable { id }) => readable.push(id),
                // Acknowledged whole, or stopped by the peer (it refused the stream): either way never carried.
                Event::Stream(StreamEvent::Finished { id } | StreamEvent::Stopped { id, .. }) => {
                    c.in_flight.remove(&id);
                }
                _ => {}
            }
        }
        if connected && alpn(&c.q).as_deref() == Some(browse::ALPN) {
            return self.adopt_browse(now, t, h, readable, lost, false);
        }
        if connected && alpn(&c.q).as_deref() == Some(browse::HERE_ALPN) {
            return self.adopt_browse(now, t, h, readable, lost, true);
        }
        if connected {
            self.on_connected(now, t, h, me);
        }
        let Some(c) = self.conns.get_mut(&h) else { return };
        let peer = c.peer;
        // Datagrams in.
        while let Some(d) = c.q.datagrams().recv() {
            match c.link.on_datagram(now, &d) {
                Ok(_) if c.link.closed_drops > 0 => {
                    fault(c, t, peer, &mut self.lifecycle, "lane traffic before the welcome".into());
                    break;
                }
                Ok(inc) => {
                    if let Some(from) = peer {
                        for (lane, bytes) in inc.messages {
                            self.received.push_back(Received { from, lane, bytes, at: now });
                        }
                        for bytes in inc.voice {
                            if self.voice_in.len() >= VOICE_IN_CAP {
                                self.voice_in.pop_front();
                                self.voice_in_dropped += 1;
                            }
                            self.voice_in.push_back(VoiceReceived { from, bytes, at: now });
                        }
                        for ctl in inc.control {
                            match ctl {
                                // Only a ready clock answers (5.2): a converging one's session time is still
                                // its host clock, which would pull a member's target and its rate estimate.
                                Control::ClockPing { t1 } if self.clock.is_ready() => {
                                    let s = self.clock.session_ns(now);
                                    c.link.send_control(Control::ClockPong { t1, t2: s, t3: s });
                                }
                                Control::ClockPing { .. } => {}
                                Control::ClockPong { t1, t2, t3 } => {
                                    self.clock.on_sample(from, Sample { t1: HostTime(t1), t2, t3, t4: now });
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    fault(c, t, peer, &mut self.lifecycle, format!("bad datagram: {e:?}"));
                    break;
                }
            }
        }
        // Streams in.
        for id in readable {
            let Some(c) = self.conns.get_mut(&h) else { return };
            if let Some(done) = read_stream(c, id) {
                match done {
                    Ok(bytes) => self.on_stream(now, t, h, bytes),
                    Err(what) => fault(c, t, peer, &mut self.lifecycle, what),
                }
            }
        }
        let Some(c) = self.conns.get_mut(&h) else { return };
        // Link states (6.5): anything received keeps a link Up; `T_degraded` of silence makes it Degraded. One that is closed says
        // nothing more: while it drains, another may have taken its place (6.2), and its silence would pass for that one's. That one
        // is up and stays so, so nothing took it back, and the app counted the player as unheard for as long as the link stood.
        let rx = c.q.stats().udp_rx.datagrams;
        if rx != c.rx_seen && !c.closed {
            c.rx_seen = rx;
            c.heard_at = now;
            if c.state == LinkState::Degraded
                && let Some(peer) = c.peer
            {
                c.state = LinkState::Up;
                self.events.push(NetEvent::LinkUp { peer });
            }
        } else if c.state == LinkState::Up
            && !c.closed
            && now >= c.heard_at.plus(self.cfg.t_degraded)
            && let Some(peer) = c.peer
        {
            c.state = LinkState::Degraded;
            self.events.push(NetEvent::LinkDegraded { peer });
        }
        // `T_welcome` (6.4): a connection left between confirmation and Up is closed.
        let t_welcome = self.cfg.t_welcome;
        if !c.closed
            && c.state != LinkState::Up
            && c.confirmed_at.is_some_and(|at| now >= at.plus(t_welcome))
            && let Some(peer) = c.peer
        {
            let refusal = if c.member && !c.admitted {
                Refusal { code: CloseCode::Overloaded, detail: "no admission decision in time".into() }
            } else {
                Refusal { code: CloseCode::NotAdmitted, detail: "not admitted in time".into() }
            };
            close(c, t, &refusal);
            self.lifecycle.push_back(Lifecycle::Refused { peer, refusal, by_me: true });
        }
        // The budget reads quinn's path (4.1), and the lanes its RTT. The window is the congestion controller's own
        // (its metrics): the outage probe's open window lifts only quinn's gate (6.5).
        let st = c.q.stats().path;
        let cwnd = c.q.congestion_state().metrics().congestion_window;
        c.budget.observe(now, st.rtt, st.rtt, cwnd);
        c.link.set_rtt(st.rtt, st.rtt.saturating_sub(st.min_rtt).max(st.rtt / 8));
        // A link that has heard nothing for `T_trip` = max(t_trip, 3 x srtt), the outage probe's own wait, may be out
        // (6.5): it sends no Repair, Bulk, rides or voice, whatever the budget says, so an outage probe's open window
        // carries only Protocol, Action, Pose and PINGs into it.
        let silent = self.cfg.t_trip.is_some_and(|t| now >= c.heard_at.plus(t.max(st.rtt * 3)));
        // The delay guard (4.3), for Bulk.
        let low = c.budget.low_lanes_may_send() && !silent;
        // How many stream bytes quinn may hold (4.2): more while they wait for room and no queue stands. The fast signal
        // (4.5) sees one before srtt does.
        if c.open_send {
            let fast = c.link.fast_queue(now).is_none_or(|q| q < self.cfg.budget.d_guard);
            let line = Line { srtt: st.rtt, cwnd, open: low && fast, full: !c.outbound.is_empty() };
            let window = c.window.get_or_insert_with(|| Window::new(self.cfg.w_send, self.cfg.w_send_most));
            c.q.set_send_window(window.step(now, line));
        }
        // Streams that waited for the peer's credit first (3.5).
        open_waiting(c);
        // Lanes out: datagrams while quinn has room (4.2), then streams.
        if c.open_send {
            let max_size = c.q.datagrams().max_size().unwrap_or(MIN_DGRAM);
            loop {
                let space = c.q.datagrams().send_buffer_space();
                let max = max_size.min(space);
                if max < 64 {
                    break;
                }
                let rides = c.budget.rides_on(now) && !silent;
                // Voice goes in only while quinn's datagram buffer holds less than one datagram, so voice already
                // handed to quinn never stands ahead of a newer Action, and stream frames (Repair) aren't starved by
                // a buffer kept full of voice: quinn's buffer is a FIFO and it writes datagrams before streams
                // (@shader-lang's Medium 1; coordinator ruling, 11-28). None on a silent link either (6.5, Low 1);
                // what is queued ages out (`T_voice_age`).
                // The voice guard (budget.rs) also pauses it while the link holds a standing queue: on a thin link the
                // queue builds in the network, past quinn's buffer, where the gate above can't see it.
                let held = (self.cfg.n_dgram_buf * MIN_DGRAM).saturating_sub(space);
                let guard_open = c.budget.voice_on();
                // The link's voice tier follows what its queue drops and the guard (voice_tier.rs): only voice's own
                // ask changes.
                let (dropped, delay) =
                    (c.link.voice_dropped_full + c.link.voice_dropped_stale, c.budget.queueing_delay());
                c.voice_tier.update(now, dropped, guard_open, delay);
                c.link.set_voice_gate(!silent && held < max_size && guard_open);
                let Some(d) = c.link.poll_datagram(now, max, rides) else { break };
                let first = c.link.first_sent_wire - c.first_sent_seen;
                if first > 0 {
                    c.first_sent_seen = c.link.first_sent_wire;
                    c.budget.on_first_send(now, first);
                }
                if c.q.datagrams().send(Bytes::from(d), false).is_err() {
                    break;
                }
            }
            // A lane message leaves its lane's queue only once nothing waits for a stream, so at most one is outside
            // it, and the lane order and the delay guard still apply to the rest (3.5). Repair and Bulk streams not
            // yet fully handed to quinn (the delay guard holds Bulk mid-write) keep at most half the peer's stream
            // credit, so Protocol and Action always have the other half (both sides run one build, so the peer's
            // `N_streams_in` is ours; @design-reviewer's Low 1 on 9e71ac4c). Repair is not under the delay guard
            // (4.3): a guard that held it for `W_base` after a rise in delay failed every repair at n = 2 (K4 R4').
            let low_cap = (self.cfg.n_streams_in / 2).max(1) as usize; // at least 1, or a limit of 0-1 never sends low
            while c.unopened.is_empty()
                && let Some((lane, seq, bytes)) =
                    c.link.poll_stream(!silent && c.outbound.iter().filter(|o| o.2 < 2).count() < low_cap, low)
            {
                let mut b = vec![lane as u8];
                put_varint(&mut b, seq);
                b.extend_from_slice(&bytes);
                open_stream(c, 4 - lane as i32, b.into());
            }
        } else if let Some(d) = c.link.poll_datagram(now, MIN_DGRAM, false) {
            let _ = c.q.datagrams().send(Bytes::from(d), false); // control records only (6.4)
        }
        flush_streams(c, low, silent);
        // Packets out.
        loop {
            let mut buf = Vec::new();
            match c.q.poll_transmit(t, 1, &mut buf) {
                Some(tx) => self.out.push_back(Transmit { to: tx.destination, bytes: buf[..tx.size].to_vec() }),
                None => break,
            }
        }
        while let Some(ev) = c.q.poll_endpoint_events() {
            if let Some(back) = self.endpoint.handle_event(h, ev) {
                c.q.handle_event(back);
            }
        }
        if let Some(reason) = lost {
            self.on_lost(h, reason);
        }
        if self.conns.get(&h).is_some_and(|c| c.q.is_drained())
            && let Some(peer) = self.conns.remove(&h).and_then(|c| c.peer)
        {
            // One I closed myself had kept its entry (quinn reports no loss for a local close). quinn gives the handle to
            // the next connection, whoever's: left here, the entry would name that one, and `peer`'s next connection
            // would lose the duplicate contest to a stranger's, or end it. So would another game's of a member's, let go
            // undecided (`returning`).
            for map in [&mut self.peers, &mut self.returning] {
                if map.get(&peer) == Some(&h) {
                    map.remove(&peer);
                }
            }
        }
    }

    /// The handshake is confirmed: learn the peer's key, keep one connection per peer, send my hello.
    fn on_connected(&mut self, now: HostTime, t: Instant, h: ConnectionHandle, me: PeerId) {
        let member = self.cfg.member;
        let Some(c) = self.conns.get_mut(&h) else { return };
        let Some(peer) = peer_key(&c.q) else {
            close(c, t, &Refusal { code: CloseCode::Fault, detail: "no peer key".into() });
            return;
        };
        if let Role::Dialler { pin } = &c.role
            && *pin != peer
        {
            close(c, t, &Refusal { code: CloseCode::Fault, detail: "not the pinned key".into() });
            return;
        }
        c.peer = Some(peer);
        c.state = LinkState::Confirmed;
        c.member = member;
        c.confirmed_at = Some(now);
        c.validated = Some(c.q.remote_address());
        // Raised even if this connection loses the contest below: the address answered as `peer` all the same.
        if matches!(c.role, Role::Dialler { .. }) && !c.hello.token.is_empty() {
            self.lifecycle.push_back(Lifecycle::Reached { peer, addr: c.q.remote_address() });
        }
        // (M3 A8, 1i; @shader-lang) With a link to the peer's game established, this one may be another game's: it waits
        // for its hello before it contests that link. The contest's rule is the same at both ends whenever each runs it.
        let known = self.games.contains_key(&peer) && self.members.contains(&peer);
        let established = self.peers.get(&peer).and_then(|o| self.conns.get(o));
        let waits = known && established.is_some_and(|o| !o.closed && o.theirs.is_some());
        if !waits && !self.take_peer(t, h, peer, me) {
            return;
        }
        let Some(c) = self.conns.get_mut(&h) else { return };
        c.contests = waits;
        let mut b = vec![K_HELLO];
        b.extend_from_slice(&c.hello.encode());
        open_stream(c, 10, b.into());
    }

    /// Whether connection `h` to `peer` wins over `other` (6.2): the one whose client has the lower key. With the same
    /// client (staggered dials), the lower duplicate tag, a TLS exporter value both sides derive alike; "the first
    /// confirmed" could differ between the sides (@design-reviewer's Medium 2 on v1).
    fn beats(&self, h: ConnectionHandle, other: ConnectionHandle, peer: PeerId, me: PeerId) -> bool {
        let (Some(c), Some(o)) = (self.conns.get(&h), self.conns.get(&other)) else { return true };
        let client = |c: &Conn| if c.q.side().is_client() { key(&me) } else { key(&peer) };
        let (mine, theirs) = (client(c), client(o));
        if mine == theirs { dup_tag(&c.q) < dup_tag(&o.q) } else { mine < theirs }
    }

    /// `h` becomes the connection to `peer`, unless it loses the contest to the one that stands. Whether it did.
    fn take_peer(&mut self, t: Instant, h: ConnectionHandle, peer: PeerId, me: PeerId) -> bool {
        // A connection I've closed (a refusal, `T_welcome`, a guard) stands for nothing: a fresh one from the same
        // peer must never lose the contest to it, or it would be left neither refused nor welcomed.
        if let Some(&other) = self.peers.get(&peer)
            && other != h
            && self.conns.get(&other).is_some_and(|o| !o.closed)
        {
            // Two connections to one peer (6.2): one is kept.
            let (keep, drop) = if self.beats(h, other, peer, me) { (h, other) } else { (other, h) };
            // The established connection loses to the new one: what its link still owed goes on the new one (L2,
            // @engine-architect's M1 on 29608c46f), not with it.
            let mut carried = None;
            if let Some(d) = self.conns.get_mut(&drop) {
                if drop == other {
                    carried = Some(owed(d));
                }
                d.superseded = true;
                close(d, t, &Refusal { code: CloseCode::Left, detail: DUPLICATE.into() });
            }
            if let Some((msgs, unread)) = carried {
                self.no_link_drops += unread;
                self.stash(peer, msgs);
            }
            if keep == other {
                return false;
            }
        }
        self.peers.insert(peer, h);
        // Until its hello says whose game it is, what is kept for a known one stays kept, and what is sent to it is
        // too ([`Core::send`]).
        if !self.games.contains_key(&peer) {
            self.carry(h, peer);
        }
        true
    }

    /// What a lost or superseded link owed the peer, and what was sent to it meanwhile, goes into this one's link now,
    /// ahead of anything sent from here on; it leaves once the link opens both ways (L2).
    fn carry(&mut self, h: ConnectionHandle, peer: PeerId) {
        if let Some((kept, _)) = self.orphans.remove(&peer)
            && let Some(c) = self.conns.get_mut(&h)
        {
            let max = c.q.datagrams().max_size().unwrap_or(MIN_DGRAM);
            for (lane, b) in kept {
                if c.link.send(lane, b, max).is_err() {
                    self.no_link_drops += 1;
                }
            }
        }
    }

    /// Another game's connection of a member's, its hello read: beside the known game's, until the app decides
    /// ([`Core::returning`]). Two of the same game contest each other; a newer game's takes an older one's place. Whether
    /// it stands.
    fn set_beside(&mut self, t: Instant, h: ConnectionHandle, peer: PeerId, me: PeerId) -> bool {
        // It was the only one until its hello came, perhaps.
        if self.peers.get(&peer) == Some(&h) {
            self.peers.remove(&peer);
        }
        let tag = |h: &ConnectionHandle| self.conns.get(h).and_then(|c| c.theirs.as_ref()).map(|x| x.tag);
        let other = self.returning.get(&peer).copied().filter(|o| *o != h);
        if let Some(other) = other.filter(|o| self.conns.get(o).is_some_and(|c| !c.closed)) {
            let stays = tag(&other) == tag(&h) && !self.beats(h, other, peer, me);
            if let Some(d) = self.conns.get_mut(if stays { &h } else { &other }) {
                d.superseded = true;
                close(d, t, &Refusal { code: CloseCode::Left, detail: DUPLICATE.into() });
            }
            if stays {
                return false;
            }
        }
        self.returning.insert(peer, h);
        true
    }

    fn on_stream(&mut self, now: HostTime, t: Instant, h: ConnectionHandle, bytes: Vec<u8>) {
        let me = self.me();
        let Some(c) = self.conns.get_mut(&h) else { return };
        let Some(peer) = c.peer else { return };
        let member = c.member;
        let Some((&kind, body)) = bytes.split_first() else { return };
        match kind {
            K_HELLO => {
                if c.theirs.is_some() {
                    return fault(c, t, Some(peer), &mut self.lifecycle, "a second hello".into());
                }
                let theirs = match Hello::decode(body) {
                    Ok(x) => x,
                    Err(e) => return fault(c, t, Some(peer), &mut self.lifecycle, format!("bad hello: {e:?}")),
                };
                // A removed key's session handshake (no invite token) is refused before the app hears of it (M2 F6);
                // its join goes on to the join rule like a newcomer's.
                // (One endpoint) A dial that reached this session while it meant another on this machine's mux is
                // refused first (the guard after the line, @engine-architect): the pinned key can't tell sessions
                // apart, since they share it.
                let wrong = (matches!(c.role, Role::Acceptor) && c.hello.tag != [0; 4] && theirs.meant != c.hello.tag)
                    .then(|| Refusal {
                        code: CloseCode::Session,
                        detail: format!(
                            "session: this is {}, the dial meant {}",
                            short_tag(&c.hello.tag),
                            short_tag(&theirs.meant)
                        ),
                    });
                if let Some(refusal) = wrong
                    .or_else(|| c.hello.guard(&theirs))
                    .or_else(|| self.presence.refusal(&peer, Handshake::of(&theirs)))
                {
                    close(c, t, &refusal);
                    self.lifecycle.push_back(Lifecycle::Refused { peer, refusal, by_me: true });
                    return;
                }
                let tag = theirs.tag;
                let game = if member { game_of(&self.games, &self.members, &peer, tag) } else { PeerGame::Unknown };
                c.game = game;
                c.theirs = Some(theirs);
                let contests = std::mem::take(&mut c.contests);
                if game == PeerGame::Other {
                    if !self.set_beside(t, h, peer, me) {
                        return;
                    }
                } else {
                    // (One endpoint) Its session's tag: a redial to it names it. Not another game's until that is adopted: a
                    // redial of the known one would reach the wrong game (@shader-lang).
                    if tag != [0; 4] {
                        self.tags.insert(peer, tag);
                    }
                    if contests && !self.take_peer(t, h, peer, me) {
                        return;
                    }
                    if self.peers.get(&peer) == Some(&h) {
                        self.carry(h, peer);
                    }
                }
                let Some(c) = self.conns.get_mut(&h) else { return };
                if member {
                    // Only the handshake's address, while the connection is still on it (6.8).
                    let from = c.validated.filter(|a| *a == c.q.remote_address());
                    self.events.push(NetEvent::JoinRequest { peer, hello: Bytes::copy_from_slice(body), from, game });
                }
                if let Some(w) = c.early_welcome.take() {
                    self.on_stream(now, t, h, w);
                }
            }
            K_WELCOME if c.theirs.is_none() && c.early_welcome.is_none() => c.early_welcome = Some(bytes),
            K_WELCOME => {
                let w = match Welcome::decode(body) {
                    Ok(w) if c.theirs.is_some() && !c.welcomed => w,
                    Ok(_) => return fault(c, t, Some(peer), &mut self.lifecycle, "an unexpected welcome".into()),
                    Err(e) => return fault(c, t, Some(peer), &mut self.lifecycle, format!("bad welcome: {e:?}")),
                };
                if w.line != c.hello.line {
                    let refusal = Refusal { code: CloseCode::Line, detail: "the welcome names another line".into() };
                    close(c, t, &refusal);
                    self.lifecycle.push_back(Lifecycle::Refused { peer, refusal, by_me: true });
                    return;
                }
                c.welcomed = true;
                let mut mesh = Vec::new();
                // It takes me for its session's: the game I know as its (M3 A8, 1i).
                if c.game != PeerGame::Other
                    && let Some(tag) = c.theirs.as_ref().map(|x| x.tag).filter(|t| *t != [0; 4])
                {
                    self.games.insert(peer, tag);
                }
                if member {
                    // Between two members: my send side opens with my own admit, never before it (6.4,
                    // @design-reviewer's Medium on draft 1.6). A welcome before it is held.
                    c.open_send = c.admitted;
                } else {
                    // A joiner trusts the member that welcomed it: take its traffic in, and say so.
                    let Some(rate) = SimRate::new(w.rate_hz) else {
                        return fault(c, t, Some(peer), &mut self.lifecycle, "a welcome with a bad rate".into());
                    };
                    c.open_send = true;
                    c.open_recv = true;
                    open_stream(c, 10, Bytes::from_static(&[K_UP]));
                    // (One endpoint) The members' session tags it names: the mesh dials below name them.
                    for (k, tag) in w.tags.iter().filter(|(_, t)| *t != [0; 4]) {
                        self.tags.insert(*k, *tag);
                        self.games.insert(*k, *tag);
                    }
                    // Converge on the members it names, until the start cut's list replaces them (5.4, 6.4).
                    // The mesh (6.7): dial every member the welcome names, as one would dial an invite.
                    mesh.extend(w.members.iter().filter(|(k, _)| *k != peer && *k != me).cloned());
                    if !self.clock.is_running() && self.pending_start.is_none() {
                        self.pending_start = Some((w.epoch_ns, rate));
                        // (A5) Ready on the welcoming member alone; the rest count as their links come up.
                        self.clock.begin_joining(now, w.members.iter().map(|m| m.0).collect(), Some(peer));
                        self.next_ping = now;
                        self.dirty = true;
                    }
                }
                update_open(c, &mut self.events, &mut self.told_up);
                let early = std::mem::take(&mut c.early_rdv);
                for (k, addrs) in mesh {
                    if !self.live(&k) {
                        self.dials.extend(addrs.into_iter().map(|a| (now, a, k, Vec::new())));
                    }
                }
                self.lifecycle.push_back(Lifecycle::Welcomed { peer, welcome: w });
                for r in early {
                    self.on_stream(now, t, h, r);
                }
            }
            K_UP => {
                // Only a joiner sends one, once, to the member that admitted it; joiners never send welcomes.
                if !member || !c.admitted || c.welcomed || c.got_up || !body.is_empty() {
                    return fault(c, t, Some(peer), &mut self.lifecycle, "an unexpected up record".into());
                }
                c.got_up = true;
                c.open_send = true;
                update_open(c, &mut self.events, &mut self.told_up);
                // A joiner that is a member by now may have introduced peers behind its up record.
                for r in std::mem::take(&mut c.early_rdv) {
                    self.on_stream(now, t, h, r);
                }
            }
            K_NOTE => {
                // As an introduction, it may overtake the welcome or the up record it follows.
                if c.member && c.admitted && !c.welcomed && !c.open_send && c.early_rdv.len() < R_RDV as usize {
                    c.early_rdv.push(bytes);
                    return;
                }
                if !(c.open_send && c.open_recv) {
                    return fault(c, t, Some(peer), &mut self.lifecycle, "a note before the welcome".into());
                }
                if now >= c.notes.0.plus(T_RDV) {
                    c.notes = (now, 0);
                }
                c.notes.1 += 1;
                if c.notes.1 > R_NOTE {
                    return fault(c, t, Some(peer), &mut self.lifecycle, "too many notes".into());
                }
                let Some((n, said)) = body.split_first_chunk::<4>() else {
                    return fault(c, t, Some(peer), &mut self.lifecycle, "a note without its number".into());
                };
                // Streams aren't ordered: one that a newer note overtook says nothing any more.
                let n = u32::from_be_bytes(*n);
                if n > c.note_in {
                    c.note_in = n;
                    self.lifecycle.push_back(Lifecycle::Note { peer, bytes: said.to_vec() });
                }
            }
            K_RENDEZVOUS => {
                // Only a member introduces (6.7), and only once the link is up: its word is what starts a dial.
                // A peer is a member if it welcomed me (only members send welcomes) or the app lists it.
                // Between two members, the one that admits second is up at once: its introductions follow its welcome on
                // streams of their own, so a welcome lost or reordered comes after them. They wait for it
                // (@shader-lang); a fault here closed a link the other side already had up.
                // Only until the link is open: a joiner I admitted never welcomes me, its up record opens it instead.
                if c.member && c.admitted && !c.welcomed && !c.open_send && c.early_rdv.len() < R_RDV as usize {
                    c.early_rdv.push(bytes);
                    return;
                }
                if !(c.open_send && c.open_recv) {
                    return fault(c, t, Some(peer), &mut self.lifecycle, "a rendezvous before the welcome".into());
                }
                // R_RDV counts every record, dropped ones too, so a peer that isn't listed can't send them forever
                // (a real lagging member never sends R_RDV in T_RDV; @shader-lang).
                if now >= c.rdv.0.plus(T_RDV) {
                    c.rdv = (now, 0);
                }
                c.rdv.1 += 1;
                if c.rdv.1 > R_RDV {
                    return fault(c, t, Some(peer), &mut self.lifecycle, "too many rendezvous records".into());
                }
                if !(c.welcomed || self.members.contains(&peer)) {
                    // On a member, the peer is one it admitted and is Up with: a member whose epoch switch this machine
                    // hasn't applied yet (machines see a final cut at different times), so its record is dropped and
                    // counted, never a fault that would close a real member's link (@shader-lang). A joiner takes
                    // records only from members that welcomed it (6.7).
                    if self.cfg.member {
                        self.rdv_dropped += 1;
                        return;
                    }
                    return fault(c, t, Some(peer), &mut self.lifecycle, "a rendezvous from a non-member".into());
                }
                let (key, tag, addrs) = match decode_rendezvous(body) {
                    Ok(x) => x,
                    Err(e) => return fault(c, t, Some(peer), &mut self.lifecycle, format!("bad rendezvous: {e:?}")),
                };
                // A member told of a non-member: a joiner its inviter let in. Its dial may be here already (it dials the
                // welcome's members at once), held undecided by the app, so the app hears of every such record.
                // A joiner has no such list: it is told of every peer, and its app keeps the addresses for the keys that
                // become members (another joiner let in beside it is in no welcome of either).
                if key != me {
                    let addrs = addrs.clone();
                    self.lifecycle.push_back(if self.cfg.member && self.members.contains(&key) {
                        Lifecycle::Whereabouts { peer: key, addrs }
                    } else {
                        Lifecycle::Introduced { by: peer, peer: key, addrs }
                    });
                }
                // (M3 A8, 1i) A member's other game: the session hasn't agreed that it came back, or it is a false word. Where
                // it is, is kept for then ([`Core::adopt_game`]); the known game's link, redial and tag stay as they are.
                if tag != [0; 4]
                    && self.members.contains(&key)
                    && self.games.get(&key).is_some_and(|known| *known != tag)
                {
                    let mut addrs = addrs;
                    addrs.truncate(crate::lifecycle::MAX_ADDRS);
                    self.told_games.insert(key, (tag, addrs));
                    return;
                }
                // (One endpoint) Its session's tag, for every dial to it from now on, the app's included. Never over that
                // of a peer I'm connected to or redialling, whose own hello named it.
                if key != me && tag != [0; 4] && !self.live(&key) && !self.redials.contains_key(&key) {
                    // Made-up keys can't grow the map without end: once it is full, the tags of keys that are nobody
                    // here go first (@engine-architect).
                    if self.tags.len() >= MAX_TAGS && !self.tags.contains_key(&key) {
                        let (peers, redials, members, dials) = (&self.peers, &self.redials, &self.members, &self.dials);
                        self.tags.retain(|k, _| {
                            peers.contains_key(k)
                                || redials.contains_key(k)
                                || members.contains(k)
                                || dials.iter().any(|d| d.2 == *k)
                        });
                    }
                    self.tags.insert(key, tag);
                }
                // A member I'm redialling, back at another member: the redial takes the addresses it is at now (6.5).
                // Only at the session it is redialled in: another game's record ended above.
                if let Some(r) = self.redials.get_mut(&key) {
                    r.told(now, addrs, self.cfg.redial.map_or(Duration::ZERO, |p| p.first));
                    self.dirty = true;
                    return;
                }
                // A key I'm connected to is skipped (two members may both introduce the same pair, so it isn't a fault),
                // and so is an address I'm already dialling it at. Not the others: a joiner is always dialling what its
                // welcome lists, which may be only the member's addresses at home, and the introduction names the one
                // that works. At most `MAX_RDV_DIALS` dials wait at once.
                // A removed key isn't dialled, but where it is now is kept for its return.
                if self.presence.is_removed(&key) {
                    self.presence.told(&key, addrs);
                    return;
                }
                if key == me || self.live(&key) {
                    return;
                }
                let room = MAX_RDV_DIALS.saturating_sub(self.pending_dials());
                let new: Vec<SocketAddr> =
                    addrs.into_iter().filter(|a| !self.dialling_at(&key, *a)).take(room).collect();
                self.dials.extend(new.into_iter().map(|a| (now, a, key, Vec::new())));
                self.dirty = true;
            }
            lane @ 0..=4 => {
                let mut r = Reader(body);
                let seq = match r.varint() {
                    Ok(s) => s,
                    Err(_) => return fault(c, t, Some(peer), &mut self.lifecycle, "a truncated stream".into()),
                };
                let Some(&lane) = Lane::ALL.get(usize::from(lane)) else { return };
                if lane == Lane::Pose {
                    return fault(c, t, Some(peer), &mut self.lifecycle, "a pose on a stream".into());
                }
                if !c.open_recv {
                    return fault(c, t, Some(peer), &mut self.lifecycle, "lane traffic before the welcome".into());
                }
                if let Some((lane, bytes)) = c.link.on_stream(lane, seq, Bytes::copy_from_slice(r.0)) {
                    self.received.push_back(Received { from: peer, lane, bytes, at: now });
                }
            }
            k => fault(c, t, Some(peer), &mut self.lifecycle, format!("unknown stream kind {k}")),
        }
    }

    /// Queue one voice packet of `tier` for every link whose send side is open and which carries that tier: every
    /// admitted peer, never one still in the welcome exchange (6.4). The app sends both tiers' encodings of the same
    /// voice, and each link takes only its own (voice_tier.rs); its own queue then decides what fits (lanes.rs
    /// `send_voice`). A packet too large for a link's datagrams is dropped for that link and counted there
    /// (`voice_dropped_large`).
    pub fn send_voice(&mut self, now: HostTime, tier: VoiceTier, bytes: Bytes) {
        for c in self.conns.values_mut().filter(|c| c.peer.is_some() && c.open_send) {
            if !c.voice_tier.takes(tier, now) {
                continue;
            }
            let max = c.q.datagrams().max_size().unwrap_or(MIN_DGRAM);
            if c.link.send_voice(now, bytes.clone(), max).is_ok() {
                c.voice_tier.on_offered();
            }
        }
        self.dirty = true;
    }

    /// Per peer: the voice tier its link carries, its tier changes so far and its failed probes up.
    pub fn voice_tiers(&self) -> Vec<(PeerId, VoiceTier, u64, u64)> {
        self.conns
            .values()
            .filter_map(|c| Some((c.peer?, c.voice_tier.tier(), c.voice_tier.switches, c.voice_tier.failed_probes)))
            .collect()
    }

    /// The next voice packet that arrived, for the voice end.
    pub fn poll_voice(&mut self) -> Option<VoiceReceived> {
        self.voice_in.pop_front()
    }

    /// Per peer: voice packets sent, dropped from a full queue, dropped as stale, refused as too large; received
    /// duplicates, and received ones dropped past the link's voice rate.
    pub fn voice_counters(&self) -> Vec<(PeerId, [u64; 6])> {
        self.conns
            .values()
            .filter_map(|c| {
                let l = &c.link;
                let n = [
                    l.voice_sent,
                    l.voice_dropped_full,
                    l.voice_dropped_stale,
                    l.voice_dropped_large,
                    l.voice_dropped_dup,
                    l.voice_dropped_rate,
                ];
                Some((c.peer?, n))
            })
            .collect()
    }

    /// Test and fuzz hook (feature `testing`): send `record`, a stream kind byte and its body, to `peer` as is.
    #[cfg(feature = "testing")]
    pub fn testing_send_record(&mut self, peer: &PeerId, record: Vec<u8>) {
        if let Some(c) = self.peers.get(peer).and_then(|h| self.conns.get_mut(h)) {
            open_stream(c, 10, record.into());
            self.dirty = true;
        }
    }

    /// Whether a connection to `key` stands. Not whether [`Core::peers`] has an entry: one I closed myself keeps it, as
    /// quinn reports no loss for a local close, and must block neither a dial nor a new session's tag (@shader-lang).
    fn live(&self, key: &PeerId) -> bool {
        self.peers.get(key).and_then(|h| self.conns.get(h)).is_some_and(|c| !c.closed)
    }

    /// Test hook (feature `testing`): how many session tags are kept.
    #[cfg(feature = "testing")]
    pub fn testing_tags(&self) -> usize {
        self.tags.len()
    }

    /// A dial to `key` is queued or under way.
    fn dialling(&self, key: &PeerId) -> bool {
        self.dials.iter().any(|d| d.2 == *key)
            || self
                .conns
                .values()
                .any(|c| !c.closed && c.peer.is_none() && matches!(&c.role, Role::Dialler { pin } if pin == key))
    }

    /// A dial to `key` at `addr` is queued or under way.
    fn dialling_at(&self, key: &PeerId, addr: SocketAddr) -> bool {
        self.dials.iter().any(|d| d.2 == *key && d.1 == addr)
            || self.conns.values().any(|c| {
                !c.closed
                    && c.peer.is_none()
                    && matches!(&c.role, Role::Dialler { pin } if pin == key)
                    && c.q.remote_address() == addr
            })
    }

    /// Dials that have no invite or reply behind them (the mesh and rendezvous), queued or under way.
    fn pending_dials(&self) -> usize {
        self.dials.iter().filter(|d| d.3.is_empty()).count()
            + self
                .conns
                .values()
                .filter(|c| {
                    !c.closed && c.peer.is_none() && c.hello.token.is_empty() && matches!(c.role, Role::Dialler { .. })
                })
                .count()
    }

    fn on_lost(&mut self, h: ConnectionHandle, reason: ConnectionError) {
        let now = self.now;
        let Some(c) = self.conns.get_mut(&h) else { return };
        let was = c.state;
        // A Degraded link was up: its loss is a loss, not a refusal.
        let was_up = matches!(was, LinkState::Up | LinkState::Degraded);
        let addrs = addresses(c);
        c.state = LinkState::Down;
        if c.superseded {
            return;
        }
        let peer = c.peer.or(match &c.role {
            Role::Dialler { pin } => Some(*pin),
            Role::Acceptor => None,
        });
        let Some(peer) = peer else { return };
        // Another game's of a member's, undecided: the known game's link, redial and kept messages are untouched, and the
        // app hears of the game again when it dials again.
        if self.returning.get(&peer) == Some(&h) {
            self.returning.remove(&peer);
            return;
        }
        // Quiet only if another connection to the peer stands in for this one (6.2): it already holds my map entry,
        // or this one never did and another is live. A peer's close saying "duplicate" proves nothing on its own
        // (@design-reviewer's Medium on v1b): with no other connection it is an ordinary loss.
        let primary = self.peers.get(&peer) == Some(&h);
        let other_live = self.conns.iter().any(|(oh, o)| {
            *oh != h && !o.closed && (o.peer == Some(peer) || matches!(&o.role, Role::Dialler { pin } if *pin == peer))
        });
        if !primary && (other_live || self.peers.contains_key(&peer)) {
            return;
        }
        if primary {
            self.peers.remove(&peer);
            self.clock.forget(&peer);
            // What the lost link still owed: kept for a redial below, or counted dropped (L2).
            if let Some(c) = self.conns.get_mut(&h) {
                let (msgs, unread) = owed(c);
                self.no_link_drops += unread;
                self.stash(peer, msgs);
            }
        }
        // The peer kept another connection that is still opening here: its duplicate close is not a refusal.
        let duplicate = matches!(&reason, ConnectionError::ApplicationClosed(a)
            if a.error_code.into_inner() == CloseCode::Left as u64 && a.reason.as_ref() == DUPLICATE.as_bytes());
        // A member's link that was up (6.5): closed for silence, with no close from either side, it is redialled;
        // closed any other way, it is lost. A peer's close of a redial attempt (a refusal, not a duplicate and not
        // `Overloaded`) ends the redial: its app no longer takes this key.
        if primary && was_up && self.members.contains(&peer) {
            // A duplicate close of the only link isn't meant to end it either: the peer holds another connection
            // to me, which comes up or is lost in turn.
            let silent = duplicate || matches!(reason, ConnectionError::TimedOut | ConnectionError::Reset);
            match self.cfg.redial.filter(|_| silent && self.cfg.member) {
                Some(p) => {
                    let r = Redial {
                        addrs,
                        until: p.window.map(|w| now.plus(w)),
                        slow_from: now.plus(p.slow_after),
                        next: now,
                        gap: p.first,
                        told: now,
                    };
                    self.lifecycle.push_back(Lifecycle::Redialling { peer, until: r.until });
                    self.redials.insert(peer, r);
                    self.dirty = true;
                }
                None => {
                    self.end_redial(now, peer);
                    self.lifecycle.push_back(Lifecycle::Lost { peer });
                }
            }
        } else if matches!(&reason, ConnectionError::ApplicationClosed(a)
                if a.error_code.into_inner() != CloseCode::Overloaded as u64)
            && !duplicate
            && self.redials.contains_key(&peer)
        {
            // `Overloaded` isn't a refusal of this key: the peer's app didn't decide within `T_welcome`, as when it is
            // busy catching up after the outage, so the redial carries on at its next gap (@chunks-reviewer's Low).
            self.end_redial(now, peer);
            self.lifecycle.push_back(Lifecycle::Lost { peer });
        }
        // A link that was up, closed by the peer refusing admission (9.4): a joiner its inviter welcomed at once, as a
        // join by address is, and then refused, such as "the players changed" when a member left. It is
        // a refusal too, so the joiner names it, not only its `LinkDown`.
        if was_up
            && primary
            && let ConnectionError::ApplicationClosed(a) = &reason
            && let Some(code @ (CloseCode::NotAdmitted | CloseCode::Removed | CloseCode::Split)) =
                CloseCode::from_u64(a.error_code.into_inner())
        {
            // A removal (M2 F6) is said the same way: the removed machine shows it. So is a split (the split-on-proof
            // item): the other side's app reads it to split in turn.
            let refusal = Refusal { code, detail: String::from_utf8_lossy(&a.reason).into_owned() };
            self.lifecycle.push_back(Lifecycle::Refused { peer, refusal, by_me: false });
        }
        if !was_up && !(duplicate && other_live) {
            // A close before the link was up counts as a refusal (9.4), unless I closed it myself (and said so).
            let refusal = match reason {
                ConnectionError::ApplicationClosed(a) => Some(Refusal {
                    code: CloseCode::from_u64(a.error_code.into_inner()).unwrap_or(CloseCode::Fault),
                    detail: String::from_utf8_lossy(&a.reason).into_owned(),
                }),
                ConnectionError::LocallyClosed => None,
                other => Some(Refusal { code: CloseCode::Fault, detail: other.to_string() }),
            };
            if let Some(refusal) = refusal {
                self.lifecycle.push_back(Lifecycle::Refused { peer, refusal, by_me: false });
            }
        }
        // Nothing will carry what the link owed unless a redial is on (L2).
        if !self.redials.contains_key(&peer)
            && let Some((kept, _)) = self.orphans.remove(&peer)
        {
            self.no_link_drops += kept.len() as u64;
        }
        if was != LinkState::Connecting {
            self.down(peer);
        }
    }

    /// The app hears that `peer`'s link is down.
    fn down(&mut self, peer: PeerId) {
        self.told_up.remove(&peer);
        self.events.push(NetEvent::LinkDown { peer });
    }

    /// Every link the app was told is up and that no longer stands is down, whoever ended it: quinn reports no loss for a
    /// connection closed here: a member that left or was removed, a refusal, a fault, or one that took the place of a link that
    /// was up and wasn't admitted in time. One that is still coming up in its place says nothing yet.
    fn tell_ended(&mut self) {
        let ended: Vec<PeerId> = self.told_up.iter().filter(|k| !self.live(k)).copied().collect();
        for peer in ended {
            self.down(peer);
        }
    }
}

impl Conn {
    /// Whether this connection may still be a join under way, so a removal leaves it to the join rule: no welcome has
    /// passed either way yet, and either a hello, mine or the peer's, carries an invite's token ([`Handshake::Join`]),
    /// or I accepted it and the peer's hello hasn't come yet (its key known from TLS, its ask not). The hello's
    /// presence check then refuses a session handshake from a removed key as removed, and `T_welcome` ends one whose
    /// hello never comes (@neon-reviewer's Medium). Once a welcome has passed, it is the joiner's session link and
    /// counts as one, so a later removal (a kick after the rejoin, or a second leave) closes it (@engine-architect's
    /// condition).
    fn asks_to_join(&self) -> bool {
        let token = !self.hello.token.is_empty() || self.theirs.as_ref().is_some_and(|h| !h.token.is_empty());
        let unheard = matches!(self.role, Role::Acceptor) && self.theirs.is_none();
        (token || unheard) && !self.admitted && !self.welcomed
    }

    fn new(q: Connection, role: Role, hello: Hello, lanes: LaneParams, budget: BudgetParams) -> Self {
        let mut link = Link::new(lanes.clone());
        link.set_open(false, false);
        Self {
            q,
            role,
            peer: None,
            state: LinkState::Connecting,
            link,
            budget: Budget::new(budget),
            window: None,
            voice_tier: TierChoice::new(HostTime(i64::MIN), 0),
            first_sent_seen: 0,
            hello,
            theirs: None,
            member: false,
            confirmed_at: None,
            validated: None,
            admitted: false,
            welcomed: false,
            got_up: false,
            introduced: false,
            rdv: (HostTime(i64::MIN), 0),
            closed: false,
            rx_seen: 0,
            heard_at: HostTime(i64::MIN),
            open_send: false,
            open_recv: false,
            superseded: false,
            contests: false,
            game: PeerGame::Unknown,
            inbound: HashMap::new(),
            repair_in: 0,
            repair_out: 0,
            outbound: VecDeque::new(),
            unopened: VecDeque::new(),
            in_flight: BTreeMap::new(),
            early_welcome: None,
            early_rdv: Vec::new(),
            note_out: 0,
            note_in: 0,
            notes: (HostTime(0), 0),
            limits: (lanes.l_msg, lanes.l_bulk),
        }
    }
}

/// A peer's addresses for a rendezvous: what its hello lists, and where its packets come from.
fn addresses(c: &Conn) -> Vec<SocketAddr> {
    let mut v = c.theirs.as_ref().map(|h| h.addrs.clone()).unwrap_or_default();
    let seen = c.q.remote_address();
    if !v.contains(&seen) {
        v.insert(0, seen);
    }
    v.truncate(crate::lifecycle::MAX_ADDRS);
    v
}

/// The duplicate tag (6.2): a TLS exporter value, the same on both sides of a connection and unique to it.
pub(crate) fn dup_tag(q: &Connection) -> [u8; 16] {
    let mut o = [0xff; 16];
    // rustls exports from any TLS 1.3 session once the handshake is complete, which it is here. Were it ever to
    // fail, both tags would be all-ones and the rule would fall back to keeping the connection already held.
    let ok = q.crypto_session().export_keying_material(&mut o, b"pe-net duplicate", b"").is_ok();
    debug_assert!(ok, "TLS exporter failed");
    o
}

pub(crate) fn peer_key(q: &Connection) -> Option<PeerId> {
    let certs =
        q.crypto_session().peer_identity()?.downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>().ok()?;
    peer_id_of(certs.first()?.as_ref()).map(MemberKey)
}

/// The negotiated ALPN, once the handshake has it.
fn alpn(q: &Connection) -> Option<Vec<u8>> {
    q.crypto_session().handshake_data()?.downcast::<pe_net_crypto::quinn::HandshakeData>().ok()?.protocol
}

/// A refusal's bytes (a reply that can't break a bound).
fn refusal(id: u32, r: browse::Refused) -> Vec<u8> {
    browse::Reply { id, body: browse::Body::Refused(r) }.encode().unwrap_or_default()
}

/// Close a browse connection (once), raising its `Closed` unless it was told already.
fn browse_close(b: &mut BrowseConn, t: Instant, code: CloseCode, why: &str, out: &mut VecDeque<Lifecycle>) {
    if !b.closed {
        b.closed = true;
        b.q.close(t, VarInt::from_u32(code as u32), Bytes::from(why.as_bytes().to_vec()));
    }
    if !b.told {
        b.told = true;
        out.push_back(Lifecycle::Browse(BrowseEvent::Closed { conn: b.id, why: why.into() }));
    }
}

/// Read what has arrived of a browse message: `Some` when its stream has finished, an error when it breaks a bound
/// (a request over `MAX_REQUEST`; a reply over what its header declares, the header checked first) or a second
/// stream comes while one is read.
fn browse_read(b: &mut BrowseConn, id: StreamId, now: HostTime) -> Result<Option<Vec<u8>>, String> {
    if b.inbound.as_ref().is_some_and(|(s, _)| *s != id) {
        return Err("browse: a second stream at once".into());
    }
    let serve = b.serve;
    let mut buf = b.inbound.take().map(|(_, v)| v).unwrap_or_default();
    let mut out = Ok(None);
    {
        let mut rs = b.q.recv_stream(id);
        let Ok(mut chunks) = rs.read(true) else {
            // A stream already read to its end (a late Readable): nothing.
            if !buf.is_empty() {
                b.inbound = Some((id, buf));
            }
            return Ok(None);
        };
        loop {
            match chunks.next(usize::MAX) {
                Ok(Some(ch)) => {
                    // Every chunk moves `last`, so a reply still arriving never idles out (@design-reviewer's High).
                    b.last = now;
                    buf.extend_from_slice(&ch.bytes);
                    let bound = if serve {
                        browse::MAX_REQUEST
                    } else if buf.len() >= browse::HEAD {
                        let mut head = [0u8; browse::HEAD];
                        head.copy_from_slice(&buf[..browse::HEAD]);
                        match browse::Head::read(&head) {
                            Ok(h) => browse::HEAD + h.len,
                            Err(f) => {
                                out = Err(f.to_string());
                                break;
                            }
                        }
                    } else {
                        browse::HEAD
                    };
                    if buf.len() > bound {
                        out = Err(browse::Fault::TooLong.to_string());
                        break;
                    }
                }
                Ok(None) => {
                    out = Ok(Some(std::mem::take(&mut buf)));
                    break;
                }
                Err(quinn_proto::ReadError::Blocked) => break,
                Err(e) => {
                    out = Err(format!("browse: stream reset: {e}"));
                    break;
                }
            }
        }
        let _ = chunks.finalize();
    }
    if matches!(out, Ok(None)) {
        b.inbound = Some((id, buf));
    }
    out
}

fn close(c: &mut Conn, t: Instant, r: &Refusal) {
    c.closed = true;
    c.q.close(t, VarInt::from_u32(r.code as u32), Bytes::from(r.detail.clone().into_bytes()));
}

fn fault(c: &mut Conn, t: Instant, peer: Option<PeerId>, out: &mut VecDeque<Lifecycle>, what: String) {
    close(c, t, &Refusal { code: CloseCode::Fault, detail: what.clone() });
    if let Some(peer) = peer {
        out.push_back(Lifecycle::Fault { peer, what });
    }
}

fn update_open(c: &mut Conn, events: &mut Vec<NetEvent>, told_up: &mut BTreeSet<PeerId>) {
    c.link.set_open(c.open_send, c.open_recv);
    if c.open_send && c.open_recv && c.state != LinkState::Up {
        c.state = LinkState::Up;
        // `T_welcome` covers only the way to the first Up: a later Degraded is not a failed welcome (6.4, 6.5;
        // @design-reviewer's High on v1).
        c.confirmed_at = None;
        if let Some(peer) = c.peer {
            told_up.insert(peer);
            events.push(NetEvent::LinkUp { peer });
        }
    }
}

/// Open a stream at `priority`: the lanes at `4 - lane` (Protocol highest), the lifecycle records at 10. At the
/// peer's stream limit the message waits in `unopened`, behind every message of the same or a higher priority.
fn open_stream(c: &mut Conn, priority: i32, bytes: Bytes) {
    let at = c.unopened.iter().position(|(p, _)| *p < priority).unwrap_or(c.unopened.len());
    c.unopened.insert(at, (priority, bytes));
    open_waiting(c);
}

/// Whether the same Action message, to the byte, has left its lane's queue and the peer hasn't acknowledged all of it: it
/// waits for a stream or is on one, and either way reaches the peer or goes on to its next connection ([`owed`]). What is
/// still in the lane's queue [`Link::send`] compares with itself.
fn under_way(c: &Conn, bytes: &Bytes) -> bool {
    let same = |b: &Bytes| {
        let Some((&k, body)) = b.split_first() else { return false };
        let mut r = Reader(body);
        k == Lane::Action as u8 && body.len() > bytes.len() && r.varint().is_ok() && r.0 == &bytes[..]
    };
    c.in_flight.values().chain(c.unopened.iter().map(|(_, b)| b)).any(same)
}

/// Every lane message a connection still owes its peer (L2), in lane order and, within a lane, by seq: what its link
/// holds, the lane streams waiting for credit, and those opened and not yet acknowledged whole. Never a pose (3.4:
/// newest-only). With it, the count of frames it couldn't read back, which our own framing never makes (counted, so
/// one would never be a silent loss).
fn owed(c: &mut Conn) -> (Vec<(Lane, Bytes)>, u64) {
    let mut out = c.link.take_outbox();
    let mut unread = 0;
    let framed = c.unopened.drain(..).map(|(_, b)| b).chain(std::mem::take(&mut c.in_flight).into_values());
    for b in framed {
        let Some((&k, body)) = b.split_first() else { continue };
        if k > 4 {
            continue; // a control stream: hello, welcome, up, rendezvous
        }
        let lane = Lane::ALL[usize::from(k)];
        let mut r = Reader(body);
        let Ok(seq) = r.varint() else {
            debug_assert!(false, "an unreadable lane stream of our own");
            unread += 1;
            continue;
        };
        let at = b.len() - r.0.len();
        out.push((lane, seq, b.slice(at..)));
    }
    c.outbound.clear();
    out.retain(|(lane, _, _)| *lane != Lane::Pose);
    out.sort_by_key(|(lane, seq, _)| (*lane as u8, *seq));
    out.dedup_by_key(|(lane, seq, _)| (*lane as u8, *seq));
    (out.into_iter().map(|(lane, _, b)| (lane, b)).collect(), unread)
}

/// Open streams for the waiting messages, in order, while the peer's stream credit lasts.
fn open_waiting(c: &mut Conn) {
    while let Some((priority, bytes)) = c.unopened.pop_front() {
        let Some(id) = c.q.streams().open(Dir::Uni) else {
            c.unopened.push_front((priority, bytes));
            break;
        };
        let _ = c.q.send_stream(id).set_priority(priority);
        if bytes.first().is_some_and(|k| *k <= 4) {
            c.in_flight.insert(id, bytes.clone());
        }
        c.outbound.push_back((id, bytes, priority));
    }
}

/// Hand quinn what it takes now; finish each stream when its bytes are all in. Bulk streams wait while the delay
/// guard is closed (`low` false), even halfway through; Repair's don't (4.3). Both wait on a silent link (6.5).
fn flush_streams(c: &mut Conn, low: bool, silent: bool) {
    let mut i = 0;
    while i < c.outbound.len() {
        let (id, rest, priority) = &mut c.outbound[i];
        if (*priority < 1 && !low) || (*priority < 2 && silent) {
            i += 1;
            continue;
        }
        let mut s = c.q.send_stream(*id);
        match s.write(rest) {
            Ok(n) => {
                let _ = rest.split_to(n);
                if *priority == 4 - Lane::Repair as i32 {
                    c.repair_out += n as u64;
                }
            }
            Err(_) => {
                i += 1;
                continue;
            }
        }
        if rest.is_empty() {
            let _ = s.finish();
            c.outbound.remove(i);
        } else {
            i += 1;
        }
    }
}

/// Read what has arrived on a stream: `Some` when it is finished (or broke a rule).
fn read_stream(c: &mut Conn, id: StreamId) -> Option<Result<Vec<u8>, String>> {
    let lanes_msg = c.limits;
    let (buf, limit) = c.inbound.entry(id).or_insert_with(|| (Vec::new(), usize::MAX));
    let mut rs = c.q.recv_stream(id);
    let mut chunks = rs.read(true).ok()?;
    let mut done = None;
    loop {
        match chunks.next(usize::MAX) {
            Ok(Some(ch)) => {
                buf.extend_from_slice(&ch.bytes);
                if *limit == usize::MAX && !buf.is_empty() {
                    *limit = match buf[0] {
                        K_HELLO => 1 + MAX_HELLO,
                        K_WELCOME => 1 + MAX_WELCOME,
                        K_UP => 1,
                        K_RENDEZVOUS => 1 + MAX_RENDEZVOUS,
                        K_NOTE => 1 + 4 + MAX_NOTE,
                        0 | 1 => 1 + 8 + lanes_msg.0,
                        3 | 4 => 1 + 8 + lanes_msg.1,
                        k => {
                            done = Some(Err(format!("unknown stream kind {k}")));
                            break;
                        }
                    };
                }
                if buf.len() > *limit {
                    done = Some(Err("a stream over its bound".into()));
                    break;
                }
                if buf.first() == Some(&(Lane::Repair as u8)) {
                    c.repair_in += ch.bytes.len() as u64;
                }
            }
            Ok(None) => {
                done = Some(Ok(std::mem::take(buf)));
                break;
            }
            Err(quinn_proto::ReadError::Blocked) => break,
            Err(e) => {
                done = Some(Err(format!("stream reset: {e}")));
                break;
            }
        }
    }
    let _ = chunks.finalize();
    if done.is_some() {
        c.inbound.remove(&id);
    }
    done
}

impl Transport for Core {
    /// Queue a message. A link that isn't there drops it, as a down link does (S4), and counts it
    /// ([`Core::no_link_drops`]).
    fn send(&mut self, to: PeerId, lane: Lane, bytes: Bytes) {
        // (M3 A8, 1i) One whose hello hasn't come may be another game's of a member whose game is known: what is sent
        // meanwhile is kept, behind what was kept before.
        let unread = |c: &Conn| c.theirs.is_none() && !c.closed;
        let waits = self.games.contains_key(&to)
            && self.members.contains(&to)
            && self.peers.get(&to).and_then(|h| self.conns.get(h)).is_some_and(unread);
        let Some(c) = self.peers.get(&to).filter(|_| !waits).and_then(|h| self.conns.get_mut(h)) else {
            // A pose is newest-only (3.4): never kept, never counted.
            if lane == Lane::Pose {
                return;
            }
            if waits || self.redials.contains_key(&to) {
                self.stash(to, vec![(lane, bytes)]);
            } else {
                self.no_link_drops += 1;
            }
            return;
        };
        let max = c.q.datagrams().max_size().unwrap_or(MIN_DGRAM);
        if lane == Lane::Action && under_way(c, &bytes) {
            c.link.repeats += 1;
            return;
        }
        if c.link.send(lane, bytes, max).is_err() {
            self.events.push(NetEvent::QueueFull { lane });
        }
        self.dirty = true;
    }

    fn poll(&mut self) -> Option<Received> {
        self.received.pop_front()
    }

    fn link(&self, peer: PeerId) -> LinkStats {
        let Some(c) = self.peers.get(&peer).and_then(|h| self.conns.get(h)) else { return LinkStats::default() };
        let s = c.q.stats();
        let srtt = s.path.rtt.as_nanos() as u64;
        let (queued, oldest) = c.link.queued(self.now);
        // Every message on a stream is in one of the two, however much of it quinn has taken.
        let on_streams = |lane: Lane| -> u64 {
            let all = c.in_flight.values().chain(c.unopened.iter().map(|(_, b)| b));
            all.filter(|b| b.first() == Some(&(lane as u8))).map(|b| b.len() as u64).sum()
        };
        LinkStats {
            state: c.state,
            srtt_ns: srtt,
            min_rtt_ns: s.path.min_rtt.as_nanos() as u64,
            budget_bps: c.budget.bps(),
            loss: if s.path.sent_packets == 0 { 0.0 } else { s.path.lost_packets as f32 / s.path.sent_packets as f32 },
            queued,
            oldest_unacked_ns: oldest.map(|d| d.as_nanos() as u64),
            repair_in: c.repair_in,
            repair_out: c.repair_out,
            line_in: s.udp_rx.bytes,
            line_out: s.udp_tx.bytes,
            repair_owed: queued[Lane::Repair as usize] + on_streams(Lane::Repair),
            protocol_owed: queued[Lane::Protocol as usize] + on_streams(Lane::Protocol),
            answers_owed: c.link.waiting_for_streams(Lane::Action) + on_streams(Lane::Action),
        }
    }

    fn events(&mut self) -> Vec<NetEvent> {
        std::mem::take(&mut self.events)
    }
}
