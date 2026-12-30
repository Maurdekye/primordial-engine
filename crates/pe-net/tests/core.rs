//! pe-net's Core between in-memory peers (transport.md 6, 9.1 and 9.4): joining from an invite, the guards,
//! refusals, a wrong key, staggered dials, two dials at once, and every lane both ways once the link is up.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::SocketAddr;

use bytes::Bytes;
use pe_net::core::{Config, Core, CoreError, Lifecycle, RedialParams, VoiceReceived};
use pe_net::lifecycle::{CloseCode, Hello, HelloError, MAX_BUILD, REMOVED, Refusal, Welcome, encode_rendezvous};
use pe_net::voice_tier::{TIER_START, VoiceTier};
use pe_net_crypto::identity::{Identity, Invite, Reply};
use pe_seams::{FrameClock, HostTime, Lane, LinkState, NetEvent, PeerGame, PeerId, Received, SimRate, Transport};

fn hello(build: &str) -> Hello {
    Hello {
        protocol: 1,
        build: build.as_bytes().to_vec(),
        selftest: [7; 32],
        selftest_unix_s: 1_800_000_000,
        line: [9; 32],
        token: Vec::new(),
        addrs: Vec::new(),
        clock_ready: true,
        tag: [0; 4],
        meant: [0; 4],
    }
}

/// A build id over the hello's bound is refused when the Core is built, with a typed error. Sent, every peer would
/// drop the hello as malformed and the connection would only time out (@iter-bench's finding).
#[test]
fn a_build_id_over_the_hello_s_bound_is_refused_when_the_core_is_built() {
    let core = |build: &str| Core::new(Config::new(hello(build), true), Identity::from_seed(&[9; 32]), [9; 32]);
    let refused = core(&"x".repeat(MAX_BUILD + 1));
    assert!(
        matches!(
            refused,
            Err(CoreError::Hello(HelloError::TooLong { field: "build id", len, max })) if len == MAX_BUILD + 1 && max == MAX_BUILD
        ),
        "{:?}",
        refused.err()
    );
    assert!(core(&"x".repeat(MAX_BUILD)).is_ok(), "a build id at the bound is fine");
}

struct Node {
    core: Core,
    /// This node's host clock minus the network's time, ns.
    skew: i64,
    addr: SocketAddr,
    key: PeerId,
    got: Vec<Received>,
    /// Voice packets (AV1), which never reach `got`.
    voice: Vec<VoiceReceived>,
    events: Vec<NetEvent>,
    life: Vec<Lifecycle>,
}

/// Extra delay, in milliseconds, for a packet: (now, from, to, bytes).
type Extra = Box<dyn Fn(HostTime, SocketAddr, SocketAddr, &[u8]) -> i64>;

/// Where a datagram's 1-RTT (short-header) packet starts, after any coalesced long-header packets (RFC 9000 12.2,
/// 17.2): 0 if it is one, `None` if it has none or doesn't parse.
fn short_tail(b: &[u8]) -> Option<usize> {
    fn varint(b: &[u8]) -> Option<(usize, usize)> {
        let f = *b.first()?;
        let n = 1usize << (f >> 6);
        let v = b.get(1..n)?.iter().fold(u64::from(f & 0x3f), |v, x| (v << 8) | u64::from(*x));
        Some((usize::try_from(v).ok()?, n))
    }
    let mut i = 0;
    while *b.get(i)? & 0x80 != 0 {
        let ty = (b[i] >> 4) & 0x3;
        if ty == 3 {
            return None;
        }
        let mut j = i + 5;
        j += 1 + usize::from(*b.get(j)?);
        j += 1 + usize::from(*b.get(j)?);
        if ty == 0 {
            let (tl, n) = varint(b.get(j..)?)?;
            j += n + tl;
        }
        let (len, n) = varint(b.get(j..)?)?;
        i = j + n + len;
    }
    Some(i)
}

struct Net {
    nodes: Vec<Node>,
    now: HostTime,
    /// Addresses that swallow everything sent to them, and the bytes they swallowed.
    dead: Vec<SocketAddr>,
    swallowed: usize,
    /// One-way delay, in milliseconds, and the packets on their way: (arrival, from, to, bytes).
    delay_ms: i64,
    flight: Vec<(HostTime, SocketAddr, SocketAddr, Vec<u8>)>,
    /// Packets from an address held until a time, so they arrive in one flight.
    hold: Vec<(SocketAddr, HostTime)>,
    /// Extra delay, in milliseconds, for a packet: (now, from, to, bytes).
    extra: Option<Extra>,
    /// (from, to, ms): QUIC's 1-RTT packets from one address to another come `ms` late, split off a datagram that
    /// coalesces them behind long-header packets (a handshake's Finished), so the handshake lands first.
    late_1rtt: Option<(SocketAddr, SocketAddr, i64)>,
    /// Packets sent to an address no node has: (from, to).
    stray: Vec<(SocketAddr, SocketAddr)>,
    /// A bottleneck on every direction, or none (unthrottled).
    shaper: Option<Shaper>,
    /// Addresses behind a home router: a packet gets in only from an address they sent to in the last 30 s.
    nat: Vec<SocketAddr>,
    /// When a node last sent from one address to another: what a router in `nat` remembers.
    sent: BTreeMap<(SocketAddr, SocketAddr), HostTime>,
}

/// A serialising bottleneck with a drop-tail queue, per direction. Rates count IP bytes, as a shaper does
/// (transport.md 9): each UDP payload plus 28 bytes of IPv4 and UDP headers.
struct Shaper {
    bytes_per_s: u64,
    queue_bytes: usize,
    /// Per direction: when each packet not yet gone finishes leaving, and its size.
    queues: BTreeMap<(SocketAddr, SocketAddr), VecDeque<(HostTime, usize)>>,
    dropped: usize,
    sent_bytes: usize,
    /// Shape only packets to or from this address; `None`, every pair.
    only: Option<SocketAddr>,
    /// All that goes to one address waits in one queue, as at its own downlink.
    by_receiver: bool,
}

impl Shaper {
    fn new(bytes_per_s: u64, queue_bytes: usize) -> Self {
        Self {
            bytes_per_s,
            queue_bytes,
            queues: BTreeMap::new(),
            dropped: 0,
            sent_bytes: 0,
            only: None,
            by_receiver: false,
        }
    }

    /// When a packet of `len` UDP bytes from `from` to `to`, offered at `now`, has fully left; `None` if the queue
    /// is full and it is dropped.
    fn depart(&mut self, now: HostTime, from: SocketAddr, to: SocketAddr, len: usize) -> Option<HostTime> {
        let wire = len + 28;
        let q = self.queues.entry((if self.by_receiver { to } else { from }, to)).or_default();
        while q.front().is_some_and(|(t, _)| *t <= now) {
            q.pop_front();
        }
        if q.iter().map(|(_, b)| b).sum::<usize>() + wire > self.queue_bytes {
            self.dropped += 1;
            return None;
        }
        let start = q.back().map_or(now, |(t, _)| HostTime::max(*t, now));
        let done = start.plus_nanos((wire as u64 * 1_000_000_000).div_ceil(self.bytes_per_s) as i64);
        q.push_back((done, wire));
        if from < to {
            self.sent_bytes += wire;
        }
        Some(done)
    }
}

impl Net {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            now: HostTime(1_000_000_000),
            dead: Vec::new(),
            swallowed: 0,
            delay_ms: 10,
            flight: Vec::new(),
            hold: Vec::new(),
            extra: None,
            late_1rtt: None,
            stray: Vec::new(),
            shaper: None,
            nat: Vec::new(),
            sent: BTreeMap::new(),
        }
    }

    fn add(&mut self, seed: u8, addr: &str, member: bool, build: &str) -> usize {
        self.add_with(seed, addr, member, build, |_| {})
    }

    fn add_with(&mut self, seed: u8, addr: &str, member: bool, build: &str, tweak: impl Fn(&mut Config)) -> usize {
        let id = Identity::from_seed(&[seed; 32]);
        let key = pe_seams::MemberKey(id.public());
        let mut cfg = Config::new(hello(build), member);
        tweak(&mut cfg);
        let core = Core::new(cfg, id, [seed; 32]).unwrap();
        self.nodes.push(Node {
            core,
            skew: 0,
            addr: addr.parse().unwrap(),
            key,
            got: Vec::new(),
            voice: Vec::new(),
            events: Vec::new(),
            life: Vec::new(),
        });
        self.nodes.len() - 1
    }

    fn invite(&self, i: usize) -> Invite {
        Invite {
            tag: [0; 4],
            id: [5; 8],
            key: self.nodes[i].key.0,
            expiry_unix_s: u64::MAX,
            addrs: vec![self.nodes[i].addr],
            pin: None,
        }
    }

    /// Step `ms` milliseconds, 1 ms at a time; packets arrive `delay_ms` after they leave.
    fn run(&mut self, ms: u32) {
        for _ in 0..ms {
            let now = self.now;
            for n in &mut self.nodes {
                let local = now.plus_nanos(n.skew);
                if n.core.poll_timeout().is_some_and(|t| t <= local) {
                    n.core.handle_timeout(local);
                }
            }
            let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.flight).into_iter().partition(|f| f.0 <= now);
            self.flight = later;
            for (_, from, to, bytes) in due {
                let open = self.sent.get(&(to, from)).is_some_and(|t| now.0 - t.0 <= 30_000_000_000);
                if self.nat.contains(&to) && !open {
                    continue;
                }
                if let Some(j) = self.nodes.iter().position(|n| n.addr == to) {
                    let local = now.plus_nanos(self.nodes[j].skew);
                    self.nodes[j].core.handle_datagram(local, from, &bytes);
                } else {
                    self.stray.push((from, to));
                }
            }
            let arrive = now.plus_nanos(self.delay_ms * 1_000_000);
            for i in 0..self.nodes.len() {
                while let Some(tx) = self.nodes[i].core.poll_transmit() {
                    self.sent.insert((self.nodes[i].addr, tx.to), now);
                    if self.dead.contains(&tx.to) {
                        self.swallowed += tx.bytes.len();
                    } else {
                        let from = self.nodes[i].addr;
                        let mut at = self.hold.iter().filter(|h| h.0 == from).map(|h| h.1).fold(arrive, HostTime::max);
                        if let Some(f) = &self.extra {
                            at = at.plus_nanos(f(now, from, tx.to, &tx.bytes) * 1_000_000);
                        }
                        if let Some(sh) =
                            self.shaper.as_mut().filter(|sh| sh.only.is_none_or(|o| o == from || o == tx.to))
                        {
                            match sh.depart(now, from, tx.to, tx.bytes.len()) {
                                Some(done) => at = HostTime::max(at, done.plus_nanos(self.delay_ms * 1_000_000)),
                                None => continue,
                            }
                        }
                        if let Some((_, _, ms)) = self.late_1rtt.filter(|l| l.0 == from && l.1 == tx.to) {
                            let late = at.plus_nanos(ms * 1_000_000);
                            match short_tail(&tx.bytes) {
                                Some(0) => self.flight.push((late, from, tx.to, tx.bytes)),
                                Some(i) => {
                                    self.flight.push((at, from, tx.to, tx.bytes[..i].to_vec()));
                                    self.flight.push((late, from, tx.to, tx.bytes[i..].to_vec()));
                                }
                                None => self.flight.push((at, from, tx.to, tx.bytes)),
                            }
                            continue;
                        }
                        self.flight.push((at, from, tx.to, tx.bytes));
                    }
                }
            }
            for n in &mut self.nodes {
                while let Some(r) = n.core.poll() {
                    n.got.push(r);
                }
                while let Some(v) = n.core.poll_voice() {
                    n.voice.push(v);
                }
                n.events.extend(n.core.events());
                while let Some(l) = n.core.poll_lifecycle() {
                    n.life.push(l);
                }
            }
            self.now = self.now.plus_nanos(1_000_000);
        }
    }

    /// Admit every pending join request with a welcome naming the line of `hello()`.
    fn admit_all(&mut self, i: usize) {
        let now = self.now;
        let reqs: Vec<PeerId> = self.nodes[i]
            .events
            .iter()
            .filter_map(|e| match e {
                NetEvent::JoinRequest { peer, .. } => Some(*peer),
                _ => None,
            })
            .collect();
        for p in reqs {
            let w = Welcome {
                tags: vec![],
                line: [9; 32],
                epoch_ns: 0,
                rate_hz: 60,
                members: vec![],
                agree: b"agree".to_vec(),
            };
            self.nodes[i].core.admit(now, p, &w);
        }
        self.nodes[i].events.retain(|e| !matches!(e, NetEvent::JoinRequest { .. }));
    }

    fn up(&self, i: usize, peer: PeerId) -> bool {
        self.nodes[i].events.contains(&NetEvent::LinkUp { peer })
    }
}

fn refused(n: &Node) -> Option<&Refusal> {
    n.life.iter().find_map(|l| match l {
        Lifecycle::Refused { refusal, .. } => Some(refusal),
        _ => None,
    })
}

/// A (member) and B (joiner), with B joined from A's invite.
fn joined() -> (Net, usize, usize) {
    joined_with(|_| {})
}

/// As [`joined`], with both configs tweaked.
fn joined_with(tweak: impl Fn(&mut Config)) -> (Net, usize, usize) {
    let mut net = Net::new();
    let a = net.add_with(1, "10.0.0.1:4433", true, "pe 0.1", &tweak);
    let b = net.add_with(2, "10.0.0.2:4433", false, "pe 0.1", &tweak);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    assert!(net.nodes[a].events.iter().any(|e| matches!(e, NetEvent::JoinRequest { .. })), "no join request");
    net.admit_all(a);
    net.run(100);
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    assert!(net.up(a, kb) && net.up(b, ka), "link not up: {:?} / {:?}", net.nodes[a].events, net.nodes[b].events);
    // Its dial by invite says where it reached A first; then the welcome.
    let news = net.nodes[b].life.iter().find(|l| !matches!(l, Lifecycle::Reached { .. }));
    assert!(matches!(news, Some(Lifecycle::Welcomed { welcome, .. }) if welcome.agree == b"agree"));
    (net, a, b)
}

/// A join request names the address the joiner's handshake came from (transport.md 6.8): what pe-app judges a join
/// by address's visibility by.
#[test]
fn a_join_request_names_the_joiner_s_handshake_address() {
    let mut net = Net::new();
    let a = net.add_with(1, "10.0.0.1:4433", true, "pe 0.1", |_: &mut Config| {});
    let b = net.add_with(2, "192.168.7.9:4433", false, "pe 0.1", |_: &mut Config| {});
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    let kb = net.nodes[b].key;
    let from: Vec<_> = net.nodes[a]
        .events
        .iter()
        .filter_map(|e| match e {
            NetEvent::JoinRequest { peer, from, .. } if *peer == kb => Some(*from),
            _ => None,
        })
        .collect();
    assert_eq!(from, vec![Some("192.168.7.9:4433".parse().unwrap())]);
}

#[test]
fn a_joiner_is_welcomed_and_every_lane_works_both_ways() {
    let (mut net, a, b) = joined();
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let msgs: Vec<(Lane, Bytes)> = vec![
        (Lane::Protocol, Bytes::from_static(b"vote")),
        (Lane::Action, Bytes::from(vec![1u8; 30])),
        (Lane::Pose, Bytes::from_static(b"pose")),
        (Lane::Protocol, Bytes::from(vec![2u8; 2_000])), // over half a datagram: the stream path
        (Lane::Repair, Bytes::from(vec![3u8; 100_000])),
        (Lane::Bulk, Bytes::from(vec![4u8; 300_000])),
    ];
    for (lane, m) in &msgs {
        net.nodes[a].core.send(kb, *lane, m.clone());
        net.nodes[b].core.send(ka, *lane, m.clone());
    }
    net.run(2_000);
    for (i, from) in [(b, ka), (a, kb)] {
        let got: BTreeMap<(Lane, usize), usize> = net.nodes[i].got.iter().fold(BTreeMap::new(), |mut m, r| {
            assert_eq!(r.from, from);
            *m.entry((r.lane, r.bytes.len())).or_default() += 1;
            m
        });
        for (lane, m) in &msgs {
            assert_eq!(got.get(&(*lane, m.len())), Some(&1), "{lane:?} {} B at node {i}: {got:?}", m.len());
        }
        assert_eq!(net.nodes[i].got.len(), msgs.len(), "nothing twice");
    }
    let s = net.nodes[a].core.link(kb);
    assert_eq!(s.state, LinkState::Up);
    assert!((15_000_000..60_000_000).contains(&s.srtt_ns) && s.budget_bps > 0, "{s:?}");
}

/// (The 12-21 test's point 7) A Repair message arrives only whole, so the link's statistics say it is on its way: B's
/// `repair_in` rises while it comes, A's `repair_out` as it leaves, and A's `repair_owed` holds until B has
/// acknowledged all of it. Other lanes count in none. With 64 KiB on the way at most, or the whole message leaves before the first look at it.
#[test]
fn a_repair_message_on_its_way_shows_in_the_link_stats() {
    let (mut net, a, b) = joined_with(fixed);
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    net.nodes[a].core.send(kb, Lane::Bulk, Bytes::from(vec![4u8; 50_000]));
    net.run(1_000);
    let (at_a, at_b) = (net.nodes[a].core.link(kb), net.nodes[b].core.link(ka));
    assert_eq!((at_a.repair_owed, at_a.repair_out, at_b.repair_in), (0, 0, 0), "Bulk counts in none");
    net.shaper = Some(Shaper::new(25_000, 8_000));
    net.nodes[a].core.send(kb, Lane::Repair, Bytes::from(vec![3u8; 100_000]));
    assert!(net.nodes[a].core.link(kb).repair_owed >= 100_000, "queued");
    let (mut last, mut rises, mut left, mut leaves) = (0, 0, 0, 0);
    for _ in 0..40 {
        net.run(500);
        let (at_a, at_b) = (net.nodes[a].core.link(kb), net.nodes[b].core.link(ka));
        if net.nodes[b].got.iter().any(|r| r.lane == Lane::Repair) {
            break;
        }
        assert!(at_a.repair_owed > 0, "still owed while B lacks it: {at_a:?}");
        assert!(at_b.repair_in >= last, "never back: {at_b:?}");
        rises += u32::from(at_b.repair_in > last);
        last = at_b.repair_in;
        assert!(at_a.repair_out >= left, "never back: {at_a:?}");
        leaves += u32::from(at_a.repair_out > left);
        left = at_a.repair_out;
    }
    assert!(net.nodes[b].got.iter().any(|r| r.lane == Lane::Repair), "it arrived");
    assert!(rises >= 3, "it showed while it came: {rises} rises, {last} B");
    assert!(leaves >= 2, "it showed while it left: {leaves} rises, {left} B");
    net.run(1_000);
    let (at_a, at_b) = (net.nodes[a].core.link(kb), net.nodes[b].core.link(ka));
    assert_eq!(at_a.repair_owed, 0, "acknowledged whole");
    assert_eq!(at_a.repair_out, at_b.repair_in, "all that left arrived");
    assert!((100_000..100_020).contains(&at_b.repair_in), "all of it and its framing: {at_b:?}");
}

/// How much of answers with missed entries is on its way to a peer: from the moment one is given, on a stream or before it,
/// until the peer has acknowledged all of it. A small live message counts in none of it, and neither does Repair. Red
/// counting the lane's queue alone, which an answer leaves at once.
#[test]
fn answers_on_their_way_show_in_the_link_stats() {
    let (mut net, a, b) = joined();
    let kb = net.nodes[b].key;
    net.shaper = Some(Shaper::new(25_000, 8_000));
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from(vec![1u8; 30]));
    net.nodes[a].core.send(kb, Lane::Repair, Bytes::from(vec![2u8; 5_000]));
    assert_eq!(net.nodes[a].core.link(kb).answers_owed, 0);
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from(vec![3u8; 40_000]));
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from(vec![4u8; 20_000]));
    let owed = |net: &Net| net.nodes[a].core.link(kb).answers_owed;
    assert_eq!(owed(&net), 60_000);
    net.run(500);
    assert!((60_000..60_020).contains(&owed(&net)), "on streams, with their framing: {}", owed(&net));
    for _ in 0..40 {
        net.run(500);
    }
    assert_eq!(net.nodes[b].got.len(), 4, "all arrived");
    assert_eq!(owed(&net), 0);
}

/// A player far behind on a thin link asks for what it missed again and again, long before the answer is there. The answer
/// crosses the link once, though it left its lane's queue at the first ask, and a world asked for meanwhile comes right after
/// it. Once it has arrived, it is sent again to whoever asks. Red comparing with the lane's queue alone: a stream is free
/// for each of the first 64 copies.
#[test]
fn an_answer_on_its_way_is_not_sent_again() {
    let (mut net, a, b) = joined();
    let kb = net.nodes[b].key;
    let answer = Bytes::from(vec![5u8; 37_000]);
    net.shaper = Some(Shaper::new(25_000, 8_000));
    for _ in 0..50 {
        net.nodes[a].core.send(kb, Lane::Action, answer.clone());
        net.run(20);
    }
    net.nodes[a].core.send(kb, Lane::Repair, Bytes::from(vec![3u8; 10_000]));
    let got = |net: &Net, lane: Lane| net.nodes[b].got.iter().filter(|r| r.lane == lane).count();
    assert_eq!(got(&net, Lane::Action), 0, "still on its way");
    net.run(15_000);
    assert_eq!((got(&net, Lane::Action), got(&net, Lane::Repair)), (1, 1));
    net.nodes[a].core.send(kb, Lane::Action, answer.clone());
    net.run(10_000);
    assert_eq!(got(&net, Lane::Action), 2, "asked for again after it arrived");
}

/// More stream messages than the peer's stream limit (`N_streams_in`, 64) all arrive, each once: a message whose
/// stream quinn can't open yet waits for the peer's credit (3.5), it is never dropped (@engine-architect's finding).
#[test]
fn more_stream_messages_than_the_peer_s_stream_limit_all_arrive_once() {
    let (mut net, a, b) = joined();
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    const N: usize = 200;
    for i in 0..N {
        for (lane, fill) in [(Lane::Repair, 1u8), (Lane::Bulk, 2)] {
            // Each message is distinct by its first bytes, so a duplicate would show.
            let mut m = vec![fill; 64];
            m[..4].copy_from_slice(&(i as u32).to_le_bytes());
            net.nodes[a].core.send(kb, lane, Bytes::from(m.clone()));
            net.nodes[b].core.send(ka, lane, Bytes::from(m));
        }
    }
    net.run(4_000);
    for i in [a, b] {
        let got: BTreeMap<(Lane, Vec<u8>), usize> = net.nodes[i].got.iter().fold(BTreeMap::new(), |mut m, r| {
            *m.entry((r.lane, r.bytes.to_vec())).or_default() += 1;
            m
        });
        for lane in [Lane::Repair, Lane::Bulk] {
            let n = got.iter().filter(|((l, _), _)| *l == lane).count();
            assert_eq!(n, N, "node {i}: {n} distinct {lane:?} messages of {N}");
        }
        assert!(got.values().all(|&c| c == 1), "node {i}: a message arrived twice");
        assert_eq!(net.nodes[i].got.len(), 2 * N, "node {i}");
    }
}

#[test]
fn each_guard_refuses_with_its_reason_and_the_joiner_is_told() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.2");
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(200);
    let r = refused(&net.nodes[b]).expect("the joiner learns why");
    assert_eq!(r.code, CloseCode::Build);
    assert!(r.detail.contains("pe 0.1") && r.detail.contains("pe 0.2"), "{}", r.detail);
    assert!(!net.nodes[a].events.iter().any(|e| matches!(e, NetEvent::JoinRequest { .. })), "no join request");
    assert!(!net.nodes[b].events.iter().any(|e| matches!(e, NetEvent::LinkUp { .. })));
}

#[test]
fn a_refusal_reaches_the_joiner() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    let kb = net.nodes[b].key;
    let now = net.now;
    net.nodes[a].core.refuse(now, kb, Refusal { code: CloseCode::NotAdmitted, detail: "banned".into() });
    net.run(100);
    let r = refused(&net.nodes[b]).expect("refused");
    assert_eq!((r.code, r.detail.as_str()), (CloseCode::NotAdmitted, "banned"));
    assert!(!net.nodes[b].events.iter().any(|e| matches!(e, NetEvent::LinkUp { .. })));
}

#[test]
fn a_wrong_key_fails_and_nothing_is_admitted() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let mut inv = net.invite(a);
    inv.key = Identity::from_seed(&[3; 32]).public();
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(300);
    assert!(refused(&net.nodes[b]).is_some(), "{:?}", net.nodes[b].life);
    assert!(net.nodes[a].events.is_empty() && net.nodes[b].events.is_empty());
}

#[test]
fn staggered_dials_reach_the_address_that_answers() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let mut inv = net.invite(a);
    let dead: SocketAddr = "192.0.2.9:4433".parse().unwrap();
    net.dead.push(dead);
    inv.addrs.insert(0, dead);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(400);
    net.admit_all(a);
    net.run(100);
    assert!(net.up(b, net.nodes[a].key), "{:?}", net.nodes[b].life);
}

#[test]
fn two_dials_at_once_keep_one_connection_on_both_sides() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let inv = net.invite(a);
    let reply = Reply { tag: [0; 4], invite_id: inv.id, key: net.nodes[b].key.0, addrs: vec![net.nodes[b].addr] };
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.nodes[a].core.take_reply(now, &reply);
    net.run(150);
    net.admit_all(a);
    net.run(150);
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let ups = |i: usize, p| net.nodes[i].events.iter().filter(|e| **e == NetEvent::LinkUp { peer: p }).count();
    assert_eq!((ups(a, kb), ups(b, ka)), (1, 1), "{:?} / {:?}", net.nodes[a].events, net.nodes[b].events);
    assert!(!net.nodes[a].events.iter().chain(&net.nodes[b].events).any(|e| matches!(e, NetEvent::LinkDown { .. })));
    net.nodes[b].core.send(ka, Lane::Action, Bytes::from_static(b"hi"));
    net.run(100);
    assert_eq!(net.nodes[a].got.len(), 1);
}

/// (Case 26, batch 522) D has just come in and still takes its world, so its app welcomes only its own dial, to a member its welcome names. That
/// member heard of D at the same time and dials too, and its connection wins the contest since its key is the lower one. By then D's own dial has
/// brought the link up. The two stay linked. Red before: D refused the member's dial, and with it the link went.
#[test]
fn a_dial_that_crosses_the_one_already_welcomed_keeps_the_link() {
    let mut net = Net::new();
    let one = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let two = net.add(2, "10.0.0.2:4433", true, "pe 0.1");
    let (m, d) = if net.nodes[one].key < net.nodes[two].key { (one, two) } else { (two, one) };
    let (km, kd, at_m, at_d) = (net.nodes[m].key, net.nodes[d].key, net.nodes[m].addr, net.nodes[d].addr);
    let start = net.now;
    // The member's dial leaves at once and comes late.
    net.extra =
        Some(Box::new(move |now, from, _, _| if from == at_m && now.0 < start.0 + 8_000_000 { 100 } else { 0 }));
    net.nodes[d].core.dial_member(start, km, &[at_m]);
    net.nodes[m].core.dial_member(start, kd, &[at_d]);
    let welcome =
        Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: b"agree".to_vec() };
    let no = || Refusal { code: CloseCode::NotAdmitted, detail: "not admitted".into() };
    let (mut asked, mut was_up) = (0, false);
    for _ in 0..1_500 {
        net.run(1);
        net.admit_all(m);
        let now = net.now;
        let asks = |e: &NetEvent| matches!(e, NetEvent::JoinRequest { .. });
        let n = net.nodes[d].events.iter().filter(|e| asks(e)).count();
        net.nodes[d].events.retain(|e| !asks(e));
        for _ in 0..n {
            was_up |= asked > 0 && net.up(d, km);
            asked += 1;
            net.nodes[d].core.welcome_dial(now, km, &welcome, no());
        }
    }
    assert!(asked == 2 && was_up, "the dials didn't cross like that, and it tests nothing: {asked}, {was_up}");
    for i in [m, d] {
        assert!(refused(&net.nodes[i]).is_none(), "{:?}", net.nodes[i].life);
    }
    net.nodes[m].core.send(kd, Lane::Action, Bytes::from_static(b"still here"));
    net.nodes[d].core.send(km, Lane::Action, Bytes::from_static(b"so am I"));
    net.run(200);
    assert!(net.nodes[d].got.iter().any(|r| r.from == km), "{:?}", net.nodes[d].events);
    assert!(net.nodes[m].got.iter().any(|r| r.from == kd), "{:?}", net.nodes[m].events);
}

#[test]
fn nothing_moves_on_the_lanes_before_the_welcome() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    net.nodes[b].core.send(ka, Lane::Action, Bytes::from_static(b"early"));
    net.nodes[b].core.send(ka, Lane::Bulk, Bytes::from(vec![1u8; 5_000]));
    net.nodes[a].core.send(kb, Lane::Protocol, Bytes::from_static(b"early too"));
    net.run(500);
    assert!(net.nodes[a].got.is_empty() && net.nodes[b].got.is_empty(), "lane traffic before the welcome");
    net.admit_all(a);
    net.run(500);
    assert_eq!(net.nodes[a].got.len(), 2, "the joiner's queued messages go once it is welcomed");
    assert_eq!(net.nodes[b].got.len(), 1);
}

// The voice lane (AV1; voice-design.md 3).

/// Voice reaches every admitted peer through `poll_voice`, each packet once, and never `Transport::poll`.
#[test]
fn voice_reaches_the_admitted_peer_and_never_the_transport() {
    let (mut net, a, b) = joined();
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    for i in 0..50u8 {
        let now = net.now;
        net.nodes[a].core.send_voice(now, TIER_START, Bytes::from(vec![i; 70]));
        net.nodes[b].core.send_voice(now, TIER_START, Bytes::from(vec![i; 70]));
        net.run(20);
    }
    net.run(100);
    for (i, from) in [(a, kb), (b, ka)] {
        let firsts: Vec<u8> = net.nodes[i].voice.iter().map(|v| v.bytes[0]).collect();
        assert_eq!(firsts, (0..50).collect::<Vec<u8>>(), "node {i}");
        assert!(net.nodes[i].voice.iter().all(|v| v.from == from && v.bytes.len() == 70));
        assert!(net.nodes[i].got.is_empty(), "voice reached the transport: {:?}", net.nodes[i].got);
    }
}

/// Voice sent before the welcome exchange completes goes nowhere: a link carries it only once its send side is
/// open, and nothing queued before is sent later (transport.md 6.4).
#[test]
fn no_voice_crosses_before_the_welcome() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    let now = net.now;
    net.nodes[b].core.send_voice(now, TIER_START, Bytes::from_static(b"early voice"));
    net.nodes[a].core.send_voice(now, TIER_START, Bytes::from_static(b"early voice"));
    net.run(300);
    assert!(net.nodes[a].voice.is_empty() && net.nodes[b].voice.is_empty());
    net.admit_all(a);
    net.run(500);
    assert!(net.nodes[a].voice.is_empty() && net.nodes[b].voice.is_empty(), "queued early voice went later");
    let now = net.now;
    net.nodes[b].core.send_voice(now, TIER_START, Bytes::from_static(b"voice"));
    net.run(100);
    assert_eq!(net.nodes[a].voice.len(), 1);
}

/// One talker's 20 ms frame `frame`, in both tiers as the app sends them (voice_tier.rs): a Normal packet of
/// `normal` bytes each frame, and every third frame a Low packet of 97 bytes holding the last three (12 kbit/s:
/// three 30-byte frames and pe-voice's header). pe-net carries them as opaque bytes, so the test's own header says
/// what each holds: its frame count, then its first frame's index (2 bytes).
fn speak(core: &mut Core, now: HostTime, frame: u16, normal: usize) {
    let packet = |count: u8, first: u16, len: usize| {
        let mut p = vec![0u8; len];
        p[0] = count;
        p[1..3].copy_from_slice(&first.to_le_bytes());
        Bytes::from(p)
    };
    core.send_voice(now, VoiceTier::Normal, packet(1, frame, normal));
    if frame % 3 == 2 {
        core.send_voice(now, VoiceTier::Low, packet(3, frame - 2, 97));
    }
}

/// The distinct 20 ms frames a node heard, from either tier.
fn frames_heard(voice: &[VoiceReceived]) -> usize {
    let mut frames = BTreeSet::new();
    for v in voice {
        let first = u16::from_le_bytes([v.bytes[1], v.bytes[2]]);
        frames.extend((0..u16::from(v.bytes[0])).map(|i| first + i));
    }
    frames.len()
}

/// Repair messages' arrival delay with a speaker talking against without (@shader-reviewer: voice sits ahead of
/// Repair, ruled C3; measure what it costs). On this unthrottled link, voice adds no measurable wait.
#[test]
fn a_talking_speaker_barely_delays_repair() {
    let waits = |talk: bool| -> Vec<i64> {
        let (mut net, a, b) = joined();
        let kb = net.nodes[b].key;
        let mut sent = Vec::new();
        for step in 0..150u32 {
            let now = net.now;
            if talk {
                speak(&mut net.nodes[a].core, now, step as u16, 80);
            }
            if step % 5 == 0 {
                let id = (step / 5) as u8;
                net.nodes[a].core.send(kb, Lane::Repair, Bytes::from(vec![id; 3_000]));
                sent.push(now);
            }
            net.run(20);
        }
        net.run(500);
        let got: Vec<&Received> = net.nodes[b].got.iter().filter(|r| r.lane == Lane::Repair).collect();
        assert_eq!(got.len(), sent.len());
        got.iter().map(|r| (r.at.0 - sent[usize::from(r.bytes[0])].0) / 1_000_000).collect()
    };
    let (quiet, talking) = (waits(false), waits(true));
    let max = |v: &[i64]| *v.iter().max().unwrap();
    println!("repair waits, ms: quiet max {} / talking max {}", max(&quiet), max(&talking));
    assert!(max(&talking) <= max(&quiet) + 5, "quiet {quiet:?}\ntalking {talking:?}");
}

/// One cell for the voice gate (@shader-lang's Medium 1 on 530aa35f; coordinator ruling, 11-28): for 10 s, A sends
/// B a 30-byte action every second frame at 60 Hz, a 2,000-byte Repair message every second, and, if `talk`, one
/// talker at Opus's 24 kbit/s (a 64-byte pe-voice packet every 20 ms). Returns B's action and Repair delays in ms,
/// A's voice counters toward B, B's voice packets received, and the shaper's (dropped, A's wire bytes).
struct Cell {
    actions: Vec<i64>,
    repairs: Vec<i64>,
    voice: [u64; 6],
    /// Distinct 20 ms frames B heard, of the talker's 500.
    heard: usize,
    shaped: (usize, usize),
    /// A's tier toward B at the end, its tier changes and failed probes.
    tier: (VoiceTier, u64, u64),
}

fn voice_cell(shaper: Option<Shaper>, talk: bool) -> Cell {
    voice_cell_with(shaper, talk, false, 1_000, 10_000)
}

/// A and B joined through `shaper` from the first packet, so the link's base RTT is the thin link's own.
fn joined_through(shaper: Option<Shaper>) -> (Net, usize, usize) {
    joined_over(10, shaper, |_| {})
}

/// The same with a one-way delay of `delay_ms`, and with both configs tweaked.
fn joined_over(delay_ms: i64, shaper: Option<Shaper>, tweak: impl Fn(&mut Config)) -> (Net, usize, usize) {
    let mut net = Net::new();
    (net.shaper, net.delay_ms) = (shaper, delay_ms);
    let a = net.add_with(1, "10.0.0.1:4433", true, "pe 0.1", &tweak);
    let b = net.add_with(2, "10.0.0.2:4433", false, "pe 0.1", &tweak);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    for _ in 0..100 {
        net.run(50);
        if net.nodes[a].events.iter().any(|e| matches!(e, NetEvent::JoinRequest { .. })) {
            break;
        }
    }
    net.admit_all(a);
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    for _ in 0..100 {
        net.run(50);
        if net.up(a, kb) && net.up(b, ka) {
            break;
        }
    }
    assert!(net.up(a, kb) && net.up(b, ka), "link not up through the shaper");
    net.run(2_000);
    (net, a, b)
}

/// The cell, with the shaper on from the join (`from_start`) or switched on after it, a Repair message every
/// `repair_ms` (0: none), for `ms`.
fn voice_cell_with(shaper: Option<Shaper>, talk: bool, from_start: bool, repair_ms: u32, ms: u32) -> Cell {
    let (mut net, a, b) = if from_start {
        joined_through(shaper)
    } else {
        let (mut net, a, b) = joined();
        net.shaper = shaper;
        (net, a, b)
    };
    let kb = net.nodes[b].key;
    let (mut actions, mut repairs) = (Vec::new(), Vec::new());
    for t in 0..ms {
        let now = net.now;
        if t % 33 == 0 {
            let mut m = vec![0u8; 30];
            m[..4].copy_from_slice(&(actions.len() as u32).to_le_bytes());
            net.nodes[a].core.send(kb, Lane::Action, Bytes::from(m));
            actions.push(now);
        }
        if talk && t % 20 == 0 {
            speak(&mut net.nodes[a].core, now, (t / 20) as u16, 64);
        }
        if repair_ms > 0 && t % repair_ms == repair_ms / 2 {
            net.nodes[a].core.send(kb, Lane::Repair, Bytes::from(vec![repairs.len() as u8; 2_000]));
            repairs.push(now);
        }
        net.run(1);
    }
    net.run(3_000);
    let delays = |lane: Lane, sent: &[HostTime], id: fn(&[u8]) -> usize| -> Vec<i64> {
        let got: Vec<&Received> = net.nodes[b].got.iter().filter(|r| r.lane == lane).collect();
        assert_eq!(got.len(), sent.len(), "{lane:?}: every message arrives");
        got.iter().map(|r| (r.at.0 - sent[id(&r.bytes)].0) / 1_000_000).collect()
    };
    let actions = delays(Lane::Action, &actions, |m| u32::from_le_bytes(m[..4].try_into().unwrap()) as usize);
    let repairs = delays(Lane::Repair, &repairs, |m| usize::from(m[0]));
    let voice = net.nodes[a].core.voice_counters().into_iter().find(|(p, _)| *p == kb).unwrap().1;
    let shaped = net.shaper.as_ref().map_or((0, 0), |s| (s.dropped, s.sent_bytes));
    let tier =
        net.nodes[a].core.voice_tiers().into_iter().find(|(p, ..)| *p == kb).map(|(_, t, s, f)| (t, s, f)).unwrap();
    Cell { actions, repairs, voice, heard: frames_heard(&net.nodes[b].voice), shaped, tier }
}

fn pct(v: &[i64], p: usize) -> i64 {
    if v.is_empty() {
        return 0;
    }
    let mut v = v.to_vec();
    v.sort_unstable();
    v[(v.len() - 1) * p / 100]
}

fn report(name: &str, c: &Cell) {
    println!(
        "{name}: action p50 {} / p99 {} / max {} ms; repair max {} ms; voice sent {} full {} stale {} large {}, \
         frames heard {}; tier {:?}, {} changes, {} failed probes; shaper dropped {}, A's {} B",
        pct(&c.actions, 50),
        pct(&c.actions, 99),
        pct(&c.actions, 100),
        pct(&c.repairs, 100),
        c.voice[0],
        c.voice[1],
        c.voice[2],
        c.voice[3],
        c.heard,
        c.tier.0,
        c.tier.1,
        c.tier.2,
        c.shaped.0,
        c.shaped.1,
    );
}

/// The ruling's throttled cell: 64 kbit/s (8,000 B/s) with a 4,000-byte drop-tail queue, with and without the
/// talker. Voice goes into a datagram only while quinn's datagram buffer is nearly empty and the link's queueing delay
/// is under `D_VOICE_GUARD`, so it thins out on a link this thin instead of standing ahead of actions and starving
/// Repair. Thresholds (coordinator ruling, 11-28): with a talker, action p99 within 2x of quiet and the slowest Repair
/// within 1.5x. Measured on d5515df4: quiet p99 275 ms, Repair 286 ms; talking p99 372 ms, Repair 329 ms (without the
/// guard: 2,502 and 2,700 ms).
#[test]
fn on_a_64_kbit_link_a_talker_thins_out_and_actions_and_repair_keep_their_time() {
    let quiet = voice_cell(Some(Shaper::new(8_000, 4_000)), false);
    let talking = voice_cell(Some(Shaper::new(8_000, 4_000)), true);
    report("64 kbit/s quiet", &quiet);
    report("64 kbit/s talking", &talking);
    let (qa, ta) = (pct(&quiet.actions, 99), pct(&talking.actions, 99));
    assert!(ta <= 2 * qa, "action p99 with a talker {ta} ms, quiet {qa} ms");
    let (qr, tr) = (pct(&quiet.repairs, 100), pct(&talking.repairs, 100));
    assert!(2 * tr <= 3 * qr, "slowest Repair with a talker {tr} ms, quiet {qr} ms");
    assert!(talking.voice[0] < 500, "voice thins out on a 64 kbit/s link");
}

/// The low-bitrate tier's cell (@ticket:primordial-engine/per-link-low-bitrate-voice-tier-so-voice-is-usab): on a
/// 64 kbit/s link, thin from the join so its base RTT is its own, with the cell's actions and a Repair message every
/// 10 s, for 20 s, most of a talker is heard (AV1's single 24 kbit/s stream got about 7 % through), while actions
/// and Repair keep AV1's thresholds against the same link without the talker. Counted in 20 ms frames heard, of the
/// talker's 1,000.
#[test]
fn on_a_64_kbit_link_most_of_a_talker_is_heard() {
    let cell = |talk| voice_cell_with(Some(Shaper::new(8_000, 4_000)), talk, true, 10_000, 20_000);
    let (quiet, talking) = (cell(false), cell(true));
    report("64 kbit/s quiet, from the join", &quiet);
    report("64 kbit/s talking, from the join", &talking);
    let (qa, ta) = (pct(&quiet.actions, 99), pct(&talking.actions, 99));
    assert!(ta <= 2 * qa, "action p99 with a talker {ta} ms, quiet {qa} ms");
    let (qr, tr) = (pct(&quiet.repairs, 100), pct(&talking.repairs, 100));
    assert!(2 * tr <= 3 * qr, "slowest Repair with a talker {tr} ms, quiet {qr} ms");
    assert!(talking.heard * 100 >= 80 * 1_000, "{} of 1000 frames heard", talking.heard);
}

/// AV1's stress cell (a Repair message every second, the link about nine-tenths full before voice), thin from the
/// join: the tier doesn't make room that isn't there, and the gates still keep actions and Repair within AV1's
/// thresholds. What gets through is printed, not bounded.
#[test]
fn on_a_full_64_kbit_link_the_gates_still_hold_with_the_tier() {
    let cell = |talk| voice_cell_with(Some(Shaper::new(8_000, 4_000)), talk, true, 1_000, 20_000);
    let (quiet, talking) = (cell(false), cell(true));
    report("64 kbit/s full quiet, from the join", &quiet);
    report("64 kbit/s full talking, from the join", &talking);
    let (qa, ta) = (pct(&quiet.actions, 99), pct(&talking.actions, 99));
    assert!(ta <= 2 * qa, "action p99 with a talker {ta} ms, quiet {qa} ms");
    let (qr, tr) = (pct(&quiet.repairs, 100), pct(&talking.repairs, 100));
    assert!(2 * tr <= 3 * qr, "slowest Repair with a talker {tr} ms, quiet {qr} ms");
}

/// Exploration (not a gate): the 64 kbit/s cell thin from the join, with no Repair and with one every 2 s, printed.
#[test]
#[ignore = "exploration: prints the cell's other shapes"]
fn explore_the_64_kbit_cell() {
    for repair_ms in [0, 2_000] {
        for talk in [false, true] {
            let c = voice_cell_with(Some(Shaper::new(8_000, 4_000)), talk, true, repair_ms, 20_000);
            report(&format!("from the join, repair_ms {repair_ms}, talk {talk}"), &c);
        }
    }
}

/// The ruling's unthrottled cell: "nearly empty" must not be too strict for quinn's pacer, and the voice guard must not
/// misfire on a healthy link, so no voice is dropped as stale and every packet is heard (the red control for both).
#[test]
fn on_an_unthrottled_link_no_voice_is_dropped_as_stale() {
    let c = voice_cell(None, true);
    report("unthrottled talking", &c);
    assert_eq!(c.voice[2], 0, "stale-dropped voice");
    assert_eq!(c.heard, 500, "every frame heard, across the move up");
    assert_eq!(c.tier, (VoiceTier::Normal, 1, 0), "one probe up, which held");
}

/// Per link, never one encoder lowered for everyone (coordinator ruling, 11-28): for 20 s A talks to B over a
/// 32 kbit/s link, which the Normal tier's packets overfill, and to C over an unthrottled one. Toward B it stays in
/// Low, toward C it moves up to Normal, and both hear most of A.
#[test]
fn one_talker_runs_low_toward_a_thin_link_and_normal_toward_a_fast_one() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let c = net.add(3, "10.0.0.3:4433", false, "pe 0.1");
    // B's link is thin from its first packet, so its base RTT is its own.
    let mut thin = Shaper::new(4_000, 2_000);
    thin.only = Some(net.nodes[b].addr);
    net.shaper = Some(thin);
    let inv = net.invite(a);
    for j in [b, c] {
        let now = net.now;
        net.nodes[j].core.dial(now, &inv);
    }
    let (kb, kc) = (net.nodes[b].key, net.nodes[c].key);
    for _ in 0..100 {
        net.run(50);
        net.admit_all(a);
        if net.up(a, kb) && net.up(a, kc) {
            break;
        }
    }
    assert!(net.up(a, kb) && net.up(a, kc), "{:?}", net.nodes[a].events);
    net.run(2_000);
    for t in 0..20_000u32 {
        let now = net.now;
        if t % 20 == 0 {
            speak(&mut net.nodes[a].core, now, (t / 20) as u16, 64);
        }
        net.run(1);
    }
    net.run(500);
    let tiers = net.nodes[a].core.voice_tiers();
    let tier = |k: PeerId| *tiers.iter().find(|x| x.0 == k).unwrap();
    let (hb, hc) = (frames_heard(&net.nodes[b].voice), frames_heard(&net.nodes[c].voice));
    let counters = net.nodes[a].core.voice_counters();
    let count = |k: PeerId| counters.iter().find(|x| x.0 == k).unwrap().1;
    let shaped = net.shaper.as_ref().map_or((0, 0), |s| (s.dropped, s.sent_bytes));
    println!(
        "toward B (32 kbit/s): {:?} {:?}, {hb} of 1000 frames heard; toward C: {:?} {:?}, {hc} heard; shaper {shaped:?}",
        tier(kb).1,
        count(kb),
        tier(kc).1,
        count(kc)
    );
    assert_eq!(tier(kb).1, VoiceTier::Low, "the thin link");
    assert_eq!(tier(kc).1, VoiceTier::Normal, "the fast link, at the same time");
    assert!(hc >= 990, "{hc} of 1000 frames heard over the fast link");
    assert!(hb * 100 >= 70 * 1_000, "{hb} of 1000 frames heard over the thin link");
}

#[test]
fn a_member_opens_nothing_before_its_own_admit() {
    // @design-reviewer's Medium on draft 1.6: B, a member, admits A at once, so B's welcome reaches A before A's
    // app has decided. A never admits B and then refuses: not one lane item may cross either way. (An honest peer
    // can't put its hello and welcome in one flight, since its welcome needs our hello, which needs its Finished;
    // the welcome-before-hello path goes through the same member branch.)
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", true, "pe 0.1");
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(150);
    net.admit_all(b); // B admits A as soon as A's hello is in
    net.nodes[a].events.retain(|e| !matches!(e, NetEvent::JoinRequest { .. })); // A's app sits on its request
    net.run(400);
    assert!(
        net.nodes[a].life.iter().any(|l| matches!(l, Lifecycle::Welcomed { .. })),
        "the welcome arrived: {:?}",
        net.nodes[a].life
    );
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"to b"));
    net.nodes[b].core.send(ka, Lane::Action, Bytes::from_static(b"to a"));
    net.nodes[b].core.send(ka, Lane::Bulk, Bytes::from(vec![1u8; 5_000]));
    net.run(300);
    assert!(net.nodes[a].got.is_empty() && net.nodes[b].got.is_empty(), "lane traffic before A's admit");
    assert!(!net.up(a, kb) && !net.up(b, ka));
    let now = net.now;
    net.nodes[a].core.refuse(now, kb, Refusal { code: CloseCode::NotAdmitted, detail: "banned".into() });
    net.run(200);
    assert!(net.nodes[a].got.is_empty() && net.nodes[b].got.is_empty());
    assert_eq!(refused(&net.nodes[b]).map(|r| r.code), Some(CloseCode::NotAdmitted));
}

#[test]
fn two_members_admit_each_other_without_an_up_record() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", true, "pe 0.1");
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(150);
    net.admit_all(b);
    net.run(100);
    assert!(!net.up(a, kb) && !net.up(b, ka), "nobody is up before both have admitted");
    net.admit_all(a);
    net.run(150);
    assert!(net.up(a, kb) && net.up(b, ka), "{:?} / {:?}", net.nodes[a].life, net.nodes[b].life);
    assert!(!net.nodes[a].life.iter().chain(&net.nodes[b].life).any(|l| matches!(l, Lifecycle::Fault { .. })));
    net.nodes[a].core.send(kb, Lane::Protocol, Bytes::from_static(b"x"));
    net.nodes[b].core.send(ka, Lane::Protocol, Bytes::from_static(b"y"));
    net.run(100);
    assert_eq!((net.nodes[a].got.len(), net.nodes[b].got.len()), (1, 1));
}

#[test]
fn a_reply_taken_while_the_joiner_s_closed_connection_drains_still_dials() {
    // @engine-architect's Low 1 on net/app-net f7d31a31: A closes B's early dial (here a refusal; `T_welcome`
    // alike) and takes B's reply at once, while that connection drains. The dial must go out: a closed connection
    // is not "already connected" (6.2).
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    let kb = net.nodes[b].key;
    let requests =
        |n: &Node| n.events.iter().filter(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb)).count();
    assert_eq!(requests(&net.nodes[a]), 1, "B's early dial");
    let now = net.now;
    net.nodes[a].core.refuse(now, kb, Refusal { code: CloseCode::Overloaded, detail: "no decision".into() });
    let reply = Reply { tag: [0; 4], invite_id: inv.id, key: kb.0, addrs: vec!["10.0.0.2:4433".parse().unwrap()] };
    net.nodes[a].core.take_reply(now, &reply);
    net.run(300);
    assert_eq!(requests(&net.nodes[a]), 2, "A's own dial reached B: {:?}", net.nodes[a].events);
}

#[test]
fn t_welcome_closes_a_connection_nobody_decides_on() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(9_000);
    assert!(refused(&net.nodes[a]).is_none() && refused(&net.nodes[b]).is_none(), "not before T_welcome");
    net.run(2_000);
    let r = net.nodes[a].life.iter().find_map(|l| match l {
        Lifecycle::Refused { refusal, by_me: true, .. } => Some(refusal.code),
        _ => None,
    });
    assert!(matches!(r, Some(CloseCode::Overloaded)), "{:?}", net.nodes[a].life);
    assert!(refused(&net.nodes[b]).is_some(), "the joiner is told: {:?}", net.nodes[b].life);
}

/// (Join alignment A5) A joiner welcomed by A, whose welcome also names C at an address that never answers, is ready
/// on A alone well inside `T_ready`: core passes the welcome's sender as the clock's welcomer (@engine-architect's
/// L2: the wiring the user-facing behaviour rests on).
#[test]
fn a_joiner_welcomed_by_one_member_is_ready_with_another_never_reachable() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let kc = pe_seams::MemberKey(Identity::from_seed(&[3; 32]).public());
    let c_addr: SocketAddr = "10.0.0.3:4433".parse().unwrap();
    net.dead.push(c_addr);
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let epoch = net.now.0 + 1_000_000_000;
    let now = net.now;
    net.nodes[a].core.start_first_member(now, epoch, SimRate::DEFAULT);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    let w = Welcome {
        tags: vec![],
        line: [9; 32],
        epoch_ns: epoch,
        rate_hz: 60,
        members: vec![(ka, vec![]), (kc, vec![c_addr])],
        agree: vec![],
    };
    let now = net.now;
    net.nodes[a].core.admit(now, kb, &w);
    net.run(3_000);
    assert!(net.nodes[b].life.contains(&Lifecycle::ClockReady), "ready on A alone: {:?}", net.nodes[b].life);
}

#[test]
fn a_joiner_converges_on_the_first_members_clock() {
    // B's host clock runs 3.7 s ahead of A's. After the welcome and a few sample rounds, both read the same session
    // time and the same frame (5.4); the symmetric 10 ms paths make the offset exact, within a millisecond.
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    net.nodes[b].skew = 3_700_000_000;
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let epoch = net.now.0 + 1_000_000_000;
    let now = net.now;
    net.nodes[a].core.start_first_member(now, epoch, SimRate::DEFAULT);
    let inv = net.invite(a);
    let now_b = net.now.plus_nanos(net.nodes[b].skew);
    net.nodes[b].core.dial(now_b, &inv);
    net.run(100);
    let w = Welcome {
        tags: vec![],
        line: [9; 32],
        epoch_ns: epoch,
        rate_hz: 60,
        members: vec![(ka, vec![])],
        agree: vec![],
    };
    let now = net.now;
    net.nodes[a].core.admit(now, kb, &w);
    net.run(3_000);
    assert!(net.nodes[b].life.contains(&Lifecycle::ClockReady), "{:?}", net.nodes[b].life);
    let (fa, fb) = (net.nodes[a].core.frame_clock(), net.nodes[b].core.frame_clock());
    let (ta, tb) = (net.now, net.now.plus_nanos(3_700_000_000));
    let diff = fa.session_ns(ta) - fb.session_ns(tb);
    assert!(diff.abs() < 1_000_000, "session times differ by {diff} ns");
    assert_eq!(fa.frame_at(ta), fb.frame_at(tb));
    assert!(fa.frame_at(ta).is_some(), "past frame 0");
}

/// Two machines whose host clocks are two days apart, which a loopback test can't show (both ends share one host
/// clock). A opens a world whose genesis lists B, so A's clock counts B as a member from the start, as pe-app's
/// genesis does (`SetClockMembers`), while B's clock still converges. Neither side may report a clock fault, B is
/// clock-ready within `T_ready`, and both then read one session time (the first two-machine run: A reported
/// PeerRate of -5.2e13 ppb and Pinned, B NotReady; @engine-architect).
#[test]
fn a_genesis_member_whose_host_clock_is_days_away_converges_without_a_clock_fault() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let skew = 2 * 86_400 * 1_000_000_000i64;
    net.nodes[b].skew = skew;
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let epoch = net.now.0 + 8_000_000_000;
    let now = net.now;
    net.nodes[a].core.start_first_member(now, epoch, SimRate::DEFAULT);
    let inv = net.invite(a);
    net.nodes[b].core.dial(net.now.plus_nanos(skew), &inv);
    net.run(100);
    net.nodes[a].core.set_clock_members(vec![kb]);
    let w = Welcome {
        tags: vec![],
        line: [9; 32],
        epoch_ns: epoch,
        rate_hz: 60,
        members: vec![(ka, vec![])],
        agree: vec![],
    };
    let now = net.now;
    net.nodes[a].core.admit(now, kb, &w);
    // The clock events of both sides, with the time each was first seen, ms after the welcome.
    let mut timeline: Vec<(u32, &str, Lifecycle)> = Vec::new();
    let mut seen = [0usize; 2];
    let mut ready_ms = None;
    for step in 1..=450u32 {
        net.run(100);
        for (j, (name, i)) in [("A", a), ("B", b)].into_iter().enumerate() {
            for l in &net.nodes[i].life[seen[j]..] {
                if matches!(l, Lifecycle::ClockFault(_) | Lifecycle::ClockReady) {
                    timeline.push((step * 100, name, l.clone()));
                    if name == "B" && *l == Lifecycle::ClockReady {
                        ready_ms.get_or_insert(step * 100);
                    }
                }
            }
            seen[j] = net.nodes[i].life.len();
        }
    }
    // T_ready is 5 s from the welcome. The run lasts 45 s, past W_clock (30 s) and T_pinned (10 s), so a
    // PeerRate or Pinned would have shown.
    let faults = timeline.iter().filter(|e| matches!(e.2, Lifecycle::ClockFault(_))).count();
    println!("B ready at {ready_ms:?} ms; clock events: {timeline:?}");
    assert!(
        ready_ms.is_some_and(|t| t <= 5_000) && faults == 0,
        "B ready at {ready_ms:?} ms; clock events (ms after the welcome, side, event): {timeline:?}"
    );
    let (fa, fb) = (net.nodes[a].core.frame_clock(), net.nodes[b].core.frame_clock());
    let (ta, tb) = (net.now, net.now.plus_nanos(skew));
    let diff = fa.session_ns(ta) - fb.session_ns(tb);
    assert!(diff.abs() < 1_000_000, "session times differ by {diff} ns");
    assert_eq!(fa.frame_at(ta), fb.frame_at(tb));
}

#[test]
fn a_silent_link_is_degraded_and_recovers() {
    let (mut net, a, b) = joined();
    let ka = net.nodes[a].key;
    // B hears nothing: everything sent to B is lost.
    let b_addr = net.nodes[b].addr;
    net.dead.push(b_addr);
    net.run(1_600);
    assert!(net.nodes[b].events.contains(&NetEvent::LinkDegraded { peer: ka }), "{:?}", net.nodes[b].events);
    net.dead.clear();
    net.nodes[b].events.clear();
    net.run(1_000);
    assert!(net.nodes[b].events.contains(&NetEvent::LinkUp { peer: ka }), "{:?}", net.nodes[b].events);
    assert!(!net.nodes[b].events.iter().any(|e| matches!(e, NetEvent::LinkDown { .. })));
}

#[test]
fn a_third_member_is_met_through_a_rendezvous() {
    // C is a member up with A. B joins through A with a welcome that names nobody, so only A's rendezvous
    // records can bring B and C together (6.7); C admits B, and messages flow between them.
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let c = net.add(3, "10.0.0.3:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let (kb, kc) = (net.nodes[b].key, net.nodes[c].key);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[c].core.dial(now, &inv);
    net.run(100);
    net.admit_all(a);
    net.admit_all(c);
    net.run(100);
    assert!(net.up(a, kc) && net.up(c, net.nodes[a].key), "A and C are up");
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    net.admit_all(a);
    net.run(200);
    net.admit_all(c);
    net.run(200);
    assert!(net.up(b, kc) && net.up(c, kb), "B and C met: {:?} / {:?}", net.nodes[b].life, net.nodes[c].events);
    // C's member list doesn't name B: C is told A introduced it (1.16, joins at n >= 3), so its app can take B's dial.
    let ka = net.nodes[a].key;
    let met = |n: usize, k: PeerId| {
        (net.nodes[n].life.iter()).any(
            |l| matches!(l, Lifecycle::Introduced { by, peer, addrs } if *by == ka && *peer == k && !addrs.is_empty()),
        )
    };
    assert!(met(c, kb), "{:?}", net.nodes[c].life);
    // B, the joiner, is told of C with its addresses too: its welcome named nobody.
    assert!(met(b, kc), "{:?}", net.nodes[b].life);
    assert!(!net.nodes[a].life.iter().any(|l| matches!(l, Lifecycle::Introduced { peer, .. } if *peer == kc)));
    net.nodes[b].core.send(kc, Lane::Action, Bytes::from_static(b"hi c"));
    net.run(100);
    assert!(net.nodes[c].got.iter().any(|r| r.from == kb && r.bytes == Bytes::from_static(b"hi c")));
    let downs = net.nodes.iter().flat_map(|n| &n.events).filter(|e| matches!(e, NetEvent::LinkDown { .. })).count();
    assert_eq!(downs, 0, "one connection per pair, none dropped");
}

/// Joiners let in together (6.7, batch joins), each a session with a tag on its machine's socket (6.1). A's introductions
/// name the tag, so their dials to each other reach the right sessions; the connection made while both still join, on
/// which neither may welcome the other, is offered to each app once it is a member, and comes up. Red with no tag in the
/// record: each dial meant no session and was refused (on a real shared socket it gets no answer at all).
#[test]
fn two_joiners_let_in_together_link_up_once_they_are_members() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add_with(2, "10.0.0.2:4433", false, "pe 0.1", |c| c.hello.tag = [2; 4]);
    let d = net.add_with(4, "10.0.0.4:4433", false, "pe 0.1", |c| c.hello.tag = [4; 4]);
    let (kb, kd) = (net.nodes[b].key, net.nodes[d].key);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.nodes[d].core.dial(now, &inv);
    net.run(100);
    net.admit_all(a);
    net.run(300);
    assert!(net.up(a, kb) && net.up(a, kd), "A let both in");
    for i in [b, d] {
        assert!(refused(&net.nodes[i]).is_none(), "{:?}", net.nodes[i].life);
        let asked = net.nodes[i].events.iter().any(|e| matches!(e, NetEvent::JoinRequest { .. }));
        assert!(!asked, "a joiner admits nobody: {:?}", net.nodes[i].events);
    }
    // B is a member first, D a second later.
    net.nodes[b].core.set_member(true);
    net.run(1);
    net.admit_all(b);
    net.run(1_000);
    net.nodes[d].core.set_member(true);
    net.run(1);
    net.admit_all(d);
    net.run(300);
    assert!(net.up(b, kd) && net.up(d, kb), "B and D: {:?} / {:?}", net.nodes[b].life, net.nodes[d].life);
    net.nodes[b].core.send(kd, Lane::Action, Bytes::from_static(b"hi d"));
    net.nodes[d].core.send(kb, Lane::Action, Bytes::from_static(b"hi b"));
    net.run(100);
    assert!(net.nodes[d].got.iter().any(|r| r.from == kb && r.bytes == Bytes::from_static(b"hi d")));
    assert!(net.nodes[b].got.iter().any(|r| r.from == kd && r.bytes == Bytes::from_static(b"hi b")));
}

/// (@shader-lang) Between two members the one that admits second is up at once, and its introductions, on streams of their
/// own, can overtake its welcome. They wait for it: as a fault, they closed the link on one side while the other had it
/// up, and with no mesh running nobody dialled again.
#[test]
fn an_introduction_that_overtakes_the_welcome_is_no_fault() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add_with(2, "10.0.0.2:4433", false, "pe 0.1", |c| c.hello.tag = [2; 4]);
    let d = net.add_with(4, "10.0.0.4:4433", false, "pe 0.1", |c| c.hello.tag = [4; 4]);
    let (kb, kd) = (net.nodes[b].key, net.nodes[d].key);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.nodes[d].core.dial(now, &inv);
    net.run(100);
    net.admit_all(a);
    net.run(300);
    for i in [b, d] {
        net.nodes[i].core.set_member(true);
    }
    net.run(1);
    net.admit_all(b);
    net.run(50); // B's welcome is at D, which hasn't admitted B yet.
    // D's next packet to B carries its welcome: 30 ms late. Its introductions follow on time.
    let (from_d, to_b) = (net.nodes[d].addr, net.nodes[b].addr);
    let first = std::cell::Cell::new(true);
    net.extra = Some(Box::new(move |_, f, t, _| if (f, t) == (from_d, to_b) && first.replace(false) { 30 } else { 0 }));
    net.admit_all(d);
    net.run(300);
    assert!(!faulted(&net.nodes[b], ""), "{:?}", net.nodes[b].life);
    assert!(net.up(b, kd) && net.up(d, kb), "B and D: {:?} / {:?}", net.nodes[b].life, net.nodes[d].life);
}

/// (@shader-lang) A player that C refused joins again in a new session: the member that let it in introduces it with that
/// session's tag, and C dials it there. The connection C closed itself stands in the way of neither.
#[test]
fn a_connection_i_closed_blocks_neither_a_new_session_s_tag_nor_the_dial() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let c = net.add(3, "10.0.0.3:4433", true, "pe 0.1");
    let b = net.add_with(2, "10.0.0.2:4433", true, "pe 0.1", |x| x.hello.tag = [2; 4]);
    let (kb, kc) = (net.nodes[b].key, net.nodes[c].key);
    let (inv_a, inv_c, now) = (net.invite(a), net.invite(c), net.now);
    net.nodes[c].core.dial(now, &inv_a);
    net.nodes[b].core.dial(now, &inv_c);
    net.run(100);
    let no = Refusal { code: CloseCode::NotAdmitted, detail: "not now".into() };
    let now = net.now;
    net.nodes[c].core.refuse(now, kb, no);
    net.nodes[c].events.retain(|e| !matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb));
    net.admit_all(a);
    net.admit_all(c);
    net.run(200);
    assert!(net.up(a, kc), "A and C are up");
    // The same player's next session, at another address.
    let b2 = net.add_with(2, "192.0.2.22:4433", true, "pe 0.1", |x| x.hello.tag = [7; 4]);
    let at = [net.nodes[b2].addr];
    net.nodes[a].core.testing_send_record(&kc, tagged(kb, [7; 4], &at));
    net.run(300);
    let asked = net.nodes[b2].events.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kc));
    assert!(asked, "C never reached its new session: {:?} / {:?}", net.nodes[b2].events, net.nodes[b2].life);
}

/// (@engine-architect) A member that keeps introducing made-up keys can't grow the kept tags without end.
#[test]
fn introductions_of_made_up_keys_keep_a_bounded_number_of_tags() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let c = net.add(3, "10.0.0.3:4433", true, "pe 0.1");
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[c].core.dial(now, &inv);
    net.run(100);
    net.admit_all(a);
    net.admit_all(c);
    net.run(100);
    let ka = net.nodes[a].key;
    for round in 0..6u8 {
        for i in 0..60u8 {
            let mut key = [9; 32];
            key[..2].copy_from_slice(&[round, i]);
            net.nodes[c].core.testing_send_record(&ka, tagged(pe_seams::MemberKey(key), [1; 4], &[]));
            if i % 16 == 15 {
                net.run(30);
            }
        }
        net.run(11_000);
    }
    assert!(!faulted(&net.nodes[a], ""), "{:?}", net.nodes[a].life);
    let kept = net.nodes[a].core.testing_tags();
    assert!((60..=256).contains(&kept), "{kept} tags kept of 360 made-up keys");
}

/// The same with both members at the same moment, before either has welcomed the other.
#[test]
fn two_joiners_that_become_members_at_once_link_up() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add_with(2, "10.0.0.2:4433", false, "pe 0.1", |c| c.hello.tag = [2; 4]);
    let d = net.add_with(4, "10.0.0.4:4433", false, "pe 0.1", |c| c.hello.tag = [4; 4]);
    let (kb, kd) = (net.nodes[b].key, net.nodes[d].key);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.nodes[d].core.dial(now, &inv);
    net.run(100);
    net.admit_all(a);
    net.run(300);
    for i in [b, d] {
        net.nodes[i].core.set_member(true);
    }
    net.run(1);
    net.admit_all(b);
    net.admit_all(d);
    net.run(300);
    assert!(net.up(b, kd) && net.up(d, kb), "B and D: {:?} / {:?}", net.nodes[b].life, net.nodes[d].life);
}

/// C is a member up with A, and B, behind a home router, joins through A. A's welcome names C only at `lan`, as C's own
/// game lists itself: its address at home, which never answers B. pe-app's mesh is stood in for: B dials the missing C
/// at its listed address every 2 s for 60 s (6.7). `c_nat`: C is behind a router of its own. How long after B is in it
/// and C are both up with each other, in milliseconds, within 90 s.
fn a_joiner_meets_a_member_listed_at_home(c_nat: bool) -> Option<u32> {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let c = net.add(3, "10.0.0.3:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    net.nat.push(net.nodes[b].addr);
    if c_nat {
        net.nat.push(net.nodes[c].addr);
    }
    let lan: SocketAddr = "192.168.1.20:4433".parse().unwrap();
    net.dead.push(lan);
    let (ka, kb, kc) = (net.nodes[a].key, net.nodes[b].key, net.nodes[c].key);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[c].core.dial(now, &inv);
    net.run(200);
    net.admit_all(a);
    net.admit_all(c);
    net.run(200);
    assert!(net.up(a, kc) && net.up(c, ka), "A and C are up");
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(200);
    let members = vec![(ka, vec![net.nodes[a].addr]), (kc, vec![lan])];
    let w = Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members, agree: vec![] };
    let now = net.now;
    net.nodes[a].core.admit(now, kb, &w);
    net.run(200);
    assert!(net.up(b, ka), "B is in through A");
    net.nodes[b].core.set_member(true);
    for i in [a, b, c] {
        let others = [ka, kb, kc].into_iter().filter(|k| *k != net.nodes[i].key).collect();
        net.nodes[i].core.set_clock_members(others);
    }
    for step in 0..900u32 {
        if step < 600 && step % 20 == 0 {
            let now = net.now;
            net.nodes[b].core.dial_member(now, kc, &[lan]);
        }
        net.admit_all(b);
        net.admit_all(c);
        net.run(100);
        if net.up(b, kc) && net.up(c, kb) {
            return Some(step * 100);
        }
    }
    None
}

/// (@ticket:primordial-engine/players-in-a-group-can-fail-to-connect-directly-n) A's introduction names C at the address
/// A sees it at, which works for B, while B is already dialling the one C lists. B takes it, so the two link and hear
/// each other, whether C's port is open or both sit behind routers that let answers in. Red before: B dropped it.
#[test]
fn a_joiner_takes_an_introduction_while_it_dials_the_member_s_listed_address() {
    for c_nat in [false, true] {
        let up = a_joiner_meets_a_member_listed_at_home(c_nat);
        println!("C behind a router: {c_nat}; B and C up after {up:?} ms");
        assert!(up.is_some_and(|ms| ms <= 3_000), "C behind a router: {c_nat}: {up:?}");
    }
}

/// Only the side that dialled with an invite hears where it reached the other: the port the other side sees may be one
/// a router opened for a while. Nor does an introduction's dial say so, for the same reason.
#[test]
fn only_a_dial_by_invite_says_where_it_reached_the_peer() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let c = net.add(3, "10.0.0.3:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let inv = net.invite(a);
    for i in [c, b] {
        let now = net.now;
        net.nodes[i].core.dial(now, &inv);
        net.run(100);
        net.admit_all(a);
        net.run(200);
        net.admit_all(c);
        net.run(200);
    }
    assert!(net.up(b, net.nodes[c].key), "B and C met through A's introduction");
    let reached = |i: usize| -> Vec<Lifecycle> {
        net.nodes[i].life.iter().filter(|l| matches!(l, Lifecycle::Reached { .. })).cloned().collect()
    };
    let at_a = vec![Lifecycle::Reached { peer: net.nodes[a].key, addr: net.nodes[a].addr }];
    assert_eq!((reached(b), reached(c), reached(a)), (at_a.clone(), at_a, vec![]));
}

#[test]
fn a_link_degraded_long_after_joining_stays_open() {
    // @design-reviewer's High on v1: `T_welcome` covers only the way to the first Up, so a blip 11 s in leaves the
    // link Degraded and then Up again, with no close and no refusal on either side.
    let (mut net, a, b) = joined();
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    net.run(11_000);
    let b_addr = net.nodes[b].addr;
    net.dead.push(b_addr);
    net.run(1_600);
    assert!(net.nodes[b].events.contains(&NetEvent::LinkDegraded { peer: ka }), "{:?}", net.nodes[b].events);
    net.dead.clear();
    net.nodes[b].events.clear();
    net.run(1_000);
    assert!(net.nodes[b].events.contains(&NetEvent::LinkUp { peer: ka }), "{:?}", net.nodes[b].events);
    for i in [a, b] {
        assert!(refused(&net.nodes[i]).is_none(), "{:?}", net.nodes[i].life);
        assert!(
            !net.nodes[i].events.iter().any(|e| matches!(e, NetEvent::LinkDown { .. })),
            "{:?}",
            net.nodes[i].events
        );
    }
    net.nodes[b].core.send(ka, Lane::Action, Bytes::from_static(b"still here"));
    net.run(100);
    assert!(net.nodes[a].got.iter().any(|r| r.from == kb && r.bytes == Bytes::from_static(b"still here")));
}

/// The notes node `i`'s app was told, in order.
fn notes(net: &Net, i: usize) -> Vec<(PeerId, Vec<u8>)> {
    let note = |l: &Lifecycle| match l {
        Lifecycle::Note { peer, bytes } => Some((*peer, bytes.clone())),
        _ => None,
    };
    net.nodes[i].life.iter().filter_map(note).collect()
}

/// (6.11) Either side's app can tell the other something on a link that is up, whichever let the other in, and a note
/// that overtakes the record that brings the link up for the other waits for it. Without a link there is nothing to tell
/// it on.
#[test]
fn an_app_tells_the_other_side_s_app_a_note_once_the_link_is_up() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    assert!(!net.nodes[b].core.send_note(&ka, b"nobody there"));
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    assert!(!net.nodes[b].core.send_note(&ka, b"not let in"), "nothing before the welcome");
    net.admit_all(a);
    // B is up a trip before A, which waits for B's up record: that comes 30 ms late, and B's note on time.
    let (from_b, to_a) = (net.nodes[b].addr, net.nodes[a].addr);
    let late = std::rc::Rc::new(std::cell::Cell::new(true));
    let l = late.clone();
    net.extra = Some(Box::new(move |_, f, t, _| if (f, t) == (from_b, to_a) && l.get() { 30 } else { 0 }));
    for _ in 0..200 {
        if !net.up(b, ka) {
            net.run(1);
        }
    }
    assert!(net.up(b, ka), "{:?}", net.nodes[b].life);
    net.run(2); // Its up record is on the way.
    late.set(false);
    assert!(net.nodes[b].core.send_note(&ka, b"hello from b"));
    net.run(15);
    assert!(!net.up(a, kb) && notes(&net, a).is_empty(), "the note is there, and the up record isn't");
    net.run(100);
    assert!(net.nodes[a].core.send_note(&kb, &[7; 64]), "the longest");
    assert!(!net.nodes[a].core.send_note(&kb, &[7; 65]), "one byte over");
    net.run(100);
    assert_eq!(notes(&net, a), [(kb, b"hello from b".to_vec())]);
    assert_eq!(notes(&net, b), [(ka, vec![7; 64])]);
    assert!(net.up(a, kb) && net.up(b, ka), "{:?} / {:?}", net.nodes[a].life, net.nodes[b].life);
}

/// (6.11) Streams come in any order: a note that a newer one overtook is dropped, so the last word stands. More than
/// 64 in 10 s, or one over its bound, is a fault.
#[test]
fn an_overtaken_note_is_dropped_and_too_many_are_a_fault() {
    let note = |n: u32, what: &[u8]| [&[0x84u8][..], &n.to_be_bytes(), what].concat();
    let (mut net, a, b) = joined();
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    for (n, what) in [(1, b"one"), (3, b"new"), (2, b"old"), (3, b"dup")] {
        net.nodes[b].core.testing_send_record(&ka, note(n, what));
        net.run(30);
    }
    assert_eq!(notes(&net, a), [(kb, b"one".to_vec()), (kb, b"new".to_vec())]);
    for n in 5..65u32 {
        net.nodes[b].core.testing_send_record(&ka, note(n, b""));
        if n % 16 == 0 {
            net.run(30);
        }
    }
    net.run(300);
    assert!(net.up(a, kb) && !faulted(&net.nodes[a], ""), "64 are taken: {:?}", net.nodes[a].life);
    net.nodes[b].core.testing_send_record(&ka, note(65, b""));
    net.run(100);
    assert!(faulted(&net.nodes[a], "too many notes"), "{:?}", net.nodes[a].life);
    for bad in [note(1, &[0; 65]), vec![0x84, 0, 0]] {
        let (mut net, a, b) = joined();
        let ka = net.nodes[a].key;
        net.nodes[b].core.testing_send_record(&ka, bad);
        net.run(100);
        assert!(faulted(&net.nodes[a], "") && notes(&net, a).is_empty(), "{:?}", net.nodes[a].life);
    }
}

/// `n` addresses nobody answers, in a block of their own.
fn nowhere(block: u8, n: u8) -> Vec<SocketAddr> {
    (1..=n).map(|i| format!("198.51.{block}.{i}:4433").parse().unwrap()).collect()
}

fn rendezvous(key: PeerId, addrs: &[SocketAddr]) -> Vec<u8> {
    tagged(key, [0; 4], addrs)
}

fn tagged(key: PeerId, tag: [u8; 4], addrs: &[SocketAddr]) -> Vec<u8> {
    [&[0x83u8][..], &encode_rendezvous(&key, tag, addrs)].concat()
}

/// Where node `i` sent packets that nobody received.
fn strays(net: &Net, i: usize) -> BTreeSet<SocketAddr> {
    net.stray.iter().filter(|s| s.0 == net.nodes[i].addr).map(|s| s.1).collect()
}

fn faulted(n: &Node, what: &str) -> bool {
    n.life.iter().any(|l| matches!(l, Lifecycle::Fault { what: w, .. } if w.contains(what)))
}

#[test]
fn a_rendezvous_from_a_peer_a_member_does_not_list_dials_nothing_and_keeps_the_link() {
    // @design-reviewer's Medium 1 on v1: only a member introduces (6.7). B, a peer A's list doesn't name (a joiner,
    // or a member whose epoch switch A hasn't applied yet), sends 60 records naming 16 addresses each; A dials none
    // of them. From 1.16 A drops and counts them instead of faulting B, so a real member's link survives a late
    // switch (@shader-lang), and A's app hears of no introduction. Dropped records still count toward R_rdv (64 in
    // T_rdv): 10 more and A faults B (@shader-lang's Low on J).
    let (mut net, a, b) = joined();
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let send = |net: &mut Net, range: std::ops::Range<u8>| {
        for i in range {
            let key = Identity::from_seed(&[100 + i; 32]).public();
            net.nodes[b].core.testing_send_record(&ka, rendezvous(pe_seams::MemberKey(key), &nowhere(i, 16)));
            if i % 16 == 15 {
                net.run(30);
            }
        }
        net.run(300);
    };
    send(&mut net, 0..60);
    assert!(strays(&net, a).is_empty(), "{:?}", strays(&net, a));
    assert!(!faulted(&net.nodes[a], ""), "{:?}", net.nodes[a].life);
    assert_eq!(net.nodes[a].core.rendezvous_dropped(), 60);
    assert!(!net.nodes[a].life.iter().any(|l| matches!(l, Lifecycle::Introduced { .. })), "{:?}", net.nodes[a].life);
    assert!(net.up(a, kb) && net.up(b, ka), "the link stays up under R_rdv");
    send(&mut net, 60..70);
    assert!(faulted(&net.nodes[a], "too many rendezvous records"), "{:?}", net.nodes[a].life);
    assert!(strays(&net, a).is_empty(), "{:?}", strays(&net, a));
}

#[test]
fn a_members_rendezvous_records_dial_one_set_per_key_within_the_bounds() {
    // @design-reviewer's Medium 1 on v1. C, a member up with A, names one key 30 times: A dials its 16 addresses
    // once. Then 70 more keys: A never has more than 64 such dials, and faults C past 64 records in `T_rdv`.
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let c = net.add(3, "10.0.0.3:4433", true, "pe 0.1");
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[c].core.dial(now, &inv);
    net.run(100);
    net.admit_all(a);
    net.admit_all(c);
    net.run(100);
    let ka = net.nodes[a].key;
    assert!(net.up(c, ka), "A and C are up");
    let k = pe_seams::MemberKey(Identity::from_seed(&[99; 32]).public());
    let first = nowhere(1, 16);
    for i in 0..30 {
        net.nodes[c].core.testing_send_record(&ka, rendezvous(k, &first));
        if i % 16 == 15 {
            net.run(30);
        }
    }
    net.run(300);
    let s = strays(&net, a);
    assert!(!s.is_empty() && s.iter().all(|x| first.contains(x)), "{s:?}");
    assert!(!faulted(&net.nodes[a], ""), "{:?}", net.nodes[a].life);
    for i in 0..70u8 {
        let key = Identity::from_seed(&[100 + i; 32]).public();
        net.nodes[c].core.testing_send_record(&ka, rendezvous(pe_seams::MemberKey(key), &nowhere(10 + i, 16)));
        if i % 16 == 15 {
            net.run(30);
        }
    }
    net.run(300);
    let s = strays(&net, a);
    assert!(s.len() <= 64, "{} addresses dialled", s.len());
    assert!(faulted(&net.nodes[a], "too many rendezvous"), "{:?}", net.nodes[a].life);
}

/// C, a member up with A, introduces one key ten times, at 16 new addresses each: A adds the new ones to those it is
/// dialling, and never has more than 64 such dials.
#[test]
fn a_member_naming_one_key_at_ever_new_addresses_stays_within_the_dial_bound() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let c = net.add(3, "10.0.0.3:4433", true, "pe 0.1");
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[c].core.dial(now, &inv);
    net.run(100);
    net.admit_all(a);
    net.admit_all(c);
    net.run(100);
    let ka = net.nodes[a].key;
    let k = pe_seams::MemberKey(Identity::from_seed(&[99; 32]).public());
    for i in 0..10u8 {
        net.nodes[c].core.testing_send_record(&ka, rendezvous(k, &nowhere(1 + i, 16)));
        net.run(30);
    }
    net.run(300);
    let s = strays(&net, a);
    assert!(s.len() > 16 && s.len() <= 64, "{} addresses dialled", s.len());
    assert!(!faulted(&net.nodes[a], ""), "{:?}", net.nodes[a].life);
}

/// A QUIC packet's destination connection ID, and its source ID if it has a long header.
fn cids(b: &[u8], short_len: usize) -> (Vec<u8>, Option<Vec<u8>>) {
    if b[0] & 0x80 == 0 {
        return (b.get(1..1 + short_len).unwrap_or_default().to_vec(), None);
    }
    let dl = usize::from(b[5]);
    let dcid = b[6..6 + dl].to_vec();
    let sl = usize::from(b[6 + dl]);
    (dcid, Some(b[7 + dl..7 + dl + sl].to_vec()))
}

#[test]
fn staggered_dials_confirmed_in_opposite_orders_keep_one_connection() {
    // @design-reviewer's Medium 2 on v1. B dials A twice and completes the first handshake first; its handshake
    // packets on the first connection are held 100 ms, so A completes the second first, and its short-header
    // packets on the second are lost for 300 ms. Both sides keep the same connection: the link comes up once,
    // nothing is refused, nothing goes down. Measured: the old "first confirmed" rule passes this too, because B
    // closes the duplicate it completes second before its Finished leaves, and quinn sends that close in a
    // Handshake packet, so A never completes it. The duplicate tag removes the dependence on that timing.
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let (a_addr, b_addr) = (net.nodes[a].addr, net.nodes[b].addr);
    let inv = net.invite(a);
    let client_cid = |net: &Net| {
        let p = net.flight.iter().rev().find(|f| f.1 == b_addr).expect("B's Initial");
        cids(&p.3, 0).1.expect("a long header")
    };
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(1);
    let c1 = client_cid(&net);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(1);
    let c2 = client_cid(&net);
    assert_ne!(c1, c2);
    let start = net.now;
    // A's connection ID for the second connection, learnt from A's first long header to B on it.
    let s2: std::cell::RefCell<Option<Vec<u8>>> = Default::default();
    net.extra = Some(Box::new(move |now, from, to, bytes| {
        if now.0 > start.0 + 300_000_000 {
            return 0;
        }
        if from == a_addr && to == b_addr {
            if let (d, Some(s)) = cids(bytes, 0)
                && d == c2
                && s2.borrow().is_none()
            {
                *s2.borrow_mut() = Some(s);
            }
            return 0;
        }
        let len = s2.borrow().as_ref().map_or(0, Vec::len);
        let (d, s) = cids(bytes, len);
        if s.as_deref() == Some(&c1[..]) {
            100 // B's handshake packets on the first connection, its Finished among them
        } else if s.is_none() && len > 0 && s2.borrow().as_deref() == Some(&d[..]) {
            10_000 // B's short-header packets on the second connection, a close among them: lost
        } else {
            0
        }
    }));
    net.run(600);
    net.admit_all(a);
    net.run(300);
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let ups = |i: usize, p| net.nodes[i].events.iter().filter(|e| **e == NetEvent::LinkUp { peer: p }).count();
    assert_eq!((ups(a, kb), ups(b, ka)), (1, 1), "{:?} / {:?}", net.nodes[a].events, net.nodes[b].events);
    for i in [a, b] {
        assert!(refused(&net.nodes[i]).is_none(), "{:?}", net.nodes[i].life);
        assert!(
            !net.nodes[i].events.iter().any(|e| matches!(e, NetEvent::LinkDown { .. })),
            "{:?}",
            net.nodes[i].events
        );
    }
    net.nodes[b].core.send(ka, Lane::Action, Bytes::from_static(b"one link"));
    net.run(100);
    assert!(net.nodes[a].got.iter().any(|r| r.from == kb && r.bytes == Bytes::from_static(b"one link")));
}

#[test]
fn a_duplicate_close_on_the_only_connection_is_an_ordinary_loss() {
    // @design-reviewer's Medium on v1b: a close saying "duplicate connection" is quiet only if another connection
    // to that peer stands in for it. A closes its only, up connection to B that way; B gets LinkDown.
    let (mut net, a, b) = joined();
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let now = net.now;
    net.nodes[a].core.refuse(now, kb, Refusal { code: CloseCode::Left, detail: "duplicate connection".into() });
    net.run(200);
    assert!(net.nodes[b].events.contains(&NetEvent::LinkDown { peer: ka }), "{:?}", net.nodes[b].events);
    assert!(!net.nodes[b].core.peers().contains(&ka));
}

/// @ticket:primordial-engine/pe-diverge-repair-fails-under-internet-like-late (K4 R4'): when a link's delay rises
/// mid-session, as a route change or Wi-Fi jitter does, a Repair message still goes out at once and arrives about one
/// one-way delay later. The delay guard held it until `base_rtt`'s window (`W_base`, 30 s) rolled past the faster
/// samples: 30.6 s, while every repair at n = 2 timed out.
#[test]
fn a_repair_message_arrives_about_one_delay_after_the_link_slows() {
    let (mut net, a, b) = joined();
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    // Both sides' hands: an Action message each way every frame.
    let traffic = |net: &mut Net, ms: u32| {
        for _ in 0..ms.div_ceil(16) {
            net.nodes[a].core.send(kb, Lane::Action, Bytes::from(vec![1u8; 120]));
            net.nodes[b].core.send(ka, Lane::Action, Bytes::from(vec![2u8; 120]));
            net.run(16);
        }
    };
    traffic(&mut net, 3_000);
    net.delay_ms = 45;
    let mut waits = Vec::new();
    for _ in 0..20 {
        let before = net.nodes[b].got.iter().filter(|r| r.lane == Lane::Repair).count();
        net.nodes[a].core.send(kb, Lane::Repair, Bytes::from(vec![3u8; 200]));
        let mut waited = 0;
        while net.nodes[b].got.iter().filter(|r| r.lane == Lane::Repair).count() == before && waited < 5_000 {
            traffic(&mut net, 16);
            waited += 16;
        }
        waits.push(waited);
        traffic(&mut net, 240);
    }
    // One way is 45 ms; the traffic loop steps 16 ms at a time, and a lost-and-resent stream packet would cost an RTO.
    assert!(waits.iter().all(|w| *w <= 45 + 2 * 16), "Repair waits after the delay rose, ms: {waits:?}");
}

// The outage probe (transport.md 6.5, pe_net::outage). An outage of L leaves a link dark for up to about 2L under
// quinn's plain Cubic, since its probe wait doubles and resets only on an ACK, and each direction waits for its own
// probe (@engine-architect's K8 on two machines; @fable-reviewer's reading of quinn-proto 0.11.19).

/// One 16 ms tick: with `moving`, each side sends the other an Action message and a Pose, as a session's hands do.
fn tick(net: &mut Net, a: usize, b: usize, moving: bool) {
    if moving {
        let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
        net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"entry from a"));
        net.nodes[a].core.send(kb, Lane::Pose, Bytes::from_static(b"pose from a"));
        net.nodes[b].core.send(ka, Lane::Action, Bytes::from_static(b"entry from b"));
        net.nodes[b].core.send(ka, Lane::Pose, Bytes::from_static(b"pose from b"));
    }
    net.run(16);
}

/// When each side, A then B, first hears the other after an outage, and (moving) when it holds every Action the
/// other sent before the link came back: in ms after the link's return.
#[derive(Debug)]
struct Tail {
    heard: [Option<i64>; 2],
    caught_up: [Option<i64>; 2],
}

/// Both ways dark for `outage_ms`, after 2 s of ticks, then up to 40 s more. Anything received counts as heard,
/// a Received or a LinkUp.
fn dark_tail(tweak: impl Fn(&mut Config), outage_ms: u32, moving: bool) -> (Option<i64>, Option<i64>) {
    let t = tail(tweak, outage_ms, moving);
    (t.heard[0], t.heard[1])
}

fn tail(tweak: impl Fn(&mut Config), outage_ms: u32, moving: bool) -> Tail {
    let (mut net, a, b) = joined_with(tweak);
    for _ in 0..125 {
        tick(&mut net, a, b, moving);
    }
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    for _ in 0..outage_ms / 16 {
        tick(&mut net, a, b, moving);
    }
    net.dead.clear();
    let back = net.now;
    // Every tick so far sent one Action each way: 125 before the outage and outage_ms / 16 in it.
    let owed = if moving { 125 + outage_ms as usize / 16 } else { 0 };
    let actions = |n: &Node| n.got.iter().filter(|r| r.lane == Lane::Action).count();
    let had: Vec<usize> = net.nodes.iter().map(actions).collect();
    for n in &mut net.nodes {
        n.got.clear();
        n.events.clear();
    }
    let mut heard = [None, None];
    let mut caught_up = [None, None];
    for _ in 0..40_000 / 16 {
        tick(&mut net, a, b, moving);
        for (k, i) in [a, b].into_iter().enumerate() {
            let n = &net.nodes[i];
            if heard[k].is_none() {
                let got = n.got.first().map(|r| r.at);
                let up = n.events.iter().any(|e| matches!(e, NetEvent::LinkUp { .. }));
                if got.is_some() || up {
                    heard[k] = Some((got.unwrap_or(net.now).0 - back.0) / 1_000_000);
                }
            }
            // The Actions sent after the return arrive first; caught up once all the earlier ones are in too.
            let after = (net.now.0 - back.0) / 16_000_000;
            if caught_up[k].is_none() && had[i] + actions(n) >= owed + after as usize {
                caught_up[k] = Some((net.now.0 - back.0) / 1_000_000);
            }
        }
        if heard.iter().all(Option::is_some) && caught_up.iter().all(Option::is_some) {
            break;
        }
    }
    for i in [a, b] {
        assert!(
            !net.nodes[i].events.iter().any(|e| matches!(e, NetEvent::LinkDown { .. })),
            "the link stays open: {:?}",
            net.nodes[i].events
        );
    }
    Tail { heard, caught_up }
}

/// What a link lets through is bounded by how much may be on its way unacknowledged (transport.md 4.2). As it was: 64 KiB, whatever the line is like.
fn fixed(c: &mut Config) {
    c.w_send_most = c.w_send;
}

const MIB: usize = 1 << 20;

/// `from` each give `to` so many MiB of a world, with a small action every 33 ms beside it. How much of it is there after each 100 ms of `ms`, and
/// how long each action took, with when it left.
fn gives(net: &mut Net, from: &[usize], to: usize, mib: usize, ms: u32) -> (Vec<usize>, Vec<(i64, i64)>) {
    let (start, key) = (net.now, net.nodes[to].key);
    net.nodes[to].got.clear();
    for &i in from {
        for n in 0..mib {
            net.nodes[i].core.send(key, Lane::Repair, Bytes::from(vec![n as u8; MIB]));
        }
    }
    let mut there = Vec::new();
    for t in 0..ms {
        if t % 33 == 0 {
            let at = net.now.0.to_le_bytes();
            from.iter()
                .for_each(|&i| net.nodes[i].core.send(key, Lane::Action, Bytes::from([&at[..], &[0; 22]].concat())));
        }
        net.run(1);
        if t % 100 == 99 {
            there.push(net.nodes[to].got.iter().filter(|r| r.lane == Lane::Repair).map(|r| r.bytes.len()).sum());
        }
    }
    let sent = |r: &Received| i64::from_le_bytes(r.bytes[..8].try_into().unwrap());
    let actions = net.nodes[to].got.iter().filter(|r| r.lane == Lane::Action);
    let took = actions.map(|r| ((sent(r) - start.0) / 1_000_000, (r.at.0 - sent(r)) / 1_000_000)).collect();
    (there, took)
}

/// (@harness-eng's measurement) Joining a large world took longer the longer the ping was: 12 MiB over 120 ms there and back, at 64 KiB a round trip. The line
/// carries far more. Red with the window fixed.
#[test]
fn a_world_comes_as_fast_as_a_long_line_carries_it() {
    // The old way needs more than half a minute.
    let after = |tweak: fn(&mut Config), ms| {
        let (mut net, a, b) = joined_over(60, None, tweak);
        let (there, _) = gives(&mut net, &[a], b, 12, ms);
        there.iter().position(|n| *n >= 12 * MIB).map(|n| (n + 1) * 100)
    };
    let (was, is) = (after(fixed, 60_000), after(|_| {}, 30_000));
    eprintln!("12 MiB over 120 ms: {was:?} ms with 64 KiB on its way, {is:?} ms now");
    assert!(was.is_some_and(|t| t > 20_000), "it tests nothing: {was:?}");
    assert!(is.is_some_and(|t| t < 5_000), "{is:?}");
}

/// The worst wait of an action sent after `from`, and how much came in the time.
fn worst(there: &[usize], took: &[(i64, i64)], from: i64) -> (i64, usize) {
    (took.iter().filter(|(at, _)| *at >= from).map(|t| t.1).max().unwrap(), *there.last().unwrap())
}

/// (@engine-architect, @design-reviewer) An uplink of 10 Mbit/s whose router keeps half a second of packets. A world goes out over it for 20 s, and the giver's hands
/// aren't noticeably later for it than they were with 64 KiB on the way. The guard sees a queue only a round trip after it began. Red with the window left open
/// whatever the queue, and with it opened at once after each queue: Cubic's own window stays large, since nothing is lost.
#[test]
fn a_world_on_its_way_leaves_the_actions_their_time_on_a_thin_line() {
    let cell = |tweak: fn(&mut Config)| {
        let (mut net, a, b) = joined_over(60, Some(Shaper::new(1_250_000, 625_000)), tweak);
        let (there, took) = gives(&mut net, &[a], b, 40, 22_000);
        eprintln!("the first two seconds: {:?}", worst(&there, &took, 0));
        worst(&there, &took, 2_000)
    };
    let (was, is) = (cell(fixed), cell(|_| {}));
    eprintln!("10 Mbit/s, 120 ms: (worst wait of an action in ms, bytes) {was:?} with 64 KiB, {is:?} now");
    assert!(is.0 <= was.0 + 50, "{is:?} against {was:?}");
    assert!(is.1 * 10 > was.1 * 13, "and it comes faster: {is:?} against {was:?}");
}

/// (@design-reviewer) A world went out over a long line that carries it, so the window is wide. After five quiet seconds something else has filled the line up to
/// 10 Mbit/s, and another world goes out: it starts from the beginning, as on a new link to such a line. Red with the window taken back only once bytes wait: by then the first of it is
/// in quinn, as much as the old window lets in.
#[test]
fn after_a_break_a_world_does_not_go_out_all_at_once() {
    let thin = || Shaper::new(1_250_000, 625_000);
    let (mut net, a, b) = joined_over(60, None, |_| {});
    let (there, _) = gives(&mut net, &[a], b, 24, 6_000);
    assert_eq!(there.last(), Some(&(24 * MIB)), "it tests nothing");
    net.run(5_000);
    net.shaper = Some(thin());
    let (there, took) = gives(&mut net, &[a], b, 10, 10_000);
    let again = worst(&there, &took, 0);
    let (mut net, a, b) = joined_over(60, Some(thin()), |_| {});
    let (there, took) = gives(&mut net, &[a], b, 10, 10_000);
    let new = worst(&there, &took, 0);
    eprintln!(
        "10 Mbit/s, 120 ms, from the start on: (worst wait of an action in ms, bytes) {new:?} on a new link, {again:?} after a break"
    );
    assert!(again.0 <= new.0 + 30, "{again:?} against {new:?}");
}

/// (@design-reviewer) Longer than the guard remembers the line without a queue (`W_base`, 30 s): at 10 Mbit/s and 20 ms, 64 KiB alone keep one standing, and in the end it counts as
/// the line's own delay. What the window builds on top of it stays small all the same.
#[test]
fn a_queue_that_counts_as_the_line_s_own_delay_does_not_grow() {
    let cell = |tweak: fn(&mut Config)| {
        let (mut net, a, b) = joined_over(10, Some(Shaper::new(1_250_000, 625_000)), tweak);
        let (there, took) = gives(&mut net, &[a], b, 64, 45_000);
        worst(&there, &took, 30_000)
    };
    let (was, is) = (cell(fixed), cell(|_| {}));
    eprintln!("10 Mbit/s, 20 ms, after 30 s: (worst wait of an action in ms, bytes) {was:?} with 64 KiB, {is:?} now");
    assert!(is.0 <= was.0 + 50, "{is:?} against {was:?}");
}

/// (@design-reviewer) Somebody who joins gets the world from two at once, over one downlink of 10 Mbit/s. Each giver sees the queue that both build.
#[test]
fn two_who_give_a_world_at_once_share_a_thin_line() {
    let cell = |tweak: fn(&mut Config)| {
        let mut net = Net::new();
        net.delay_ms = 60;
        let a = net.add_with(1, "10.0.0.1:4433", true, "pe 0.1", tweak);
        let c = net.add_with(3, "10.0.0.3:4433", true, "pe 0.1", tweak);
        let b = net.add_with(2, "10.0.0.2:4433", false, "pe 0.1", tweak);
        let inv = net.invite(a);
        for i in [c, b] {
            let now = net.now;
            net.nodes[i].core.dial(now, &inv);
            for _ in 0..20 {
                net.run(100);
                net.admit_all(a);
                net.admit_all(c);
            }
        }
        let (kb, kc) = (net.nodes[b].key, net.nodes[c].key);
        assert!(net.up(a, kb) && net.up(c, kb) && net.up(b, kc), "both are linked to them");
        let only = Some(net.nodes[b].addr);
        net.shaper = Some(Shaper { only, by_receiver: true, ..Shaper::new(1_250_000, 625_000) });
        let (there, took) = gives(&mut net, &[a, c], b, 20, 22_000);
        worst(&there, &took, 2_000)
    };
    let (was, is) = (cell(fixed), cell(|_| {}));
    eprintln!("two givers, 10 Mbit/s, 120 ms: (worst wait of an action in ms, bytes) {was:?} with 64 KiB, {is:?} now");
    assert!(is.0 <= was.0 + 50, "{is:?} against {was:?}");
    assert!(is.1 * 10 >= was.1 * 9, "and it comes no slower: {is:?} against {was:?}");
}

/// A link goes silent while a world is on its way, with far more than 64 KiB in its window: no more of it goes into the outage than did with that (6.5), and all of it arrives
/// once the link is back.
#[test]
fn a_wide_window_puts_no_more_into_an_outage() {
    let into = |tweak: fn(&mut Config)| {
        let (mut net, a, b) = joined_over(60, None, tweak);
        gives(&mut net, &[a], b, 30, 2_500);
        net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
        // Silence is noticed after three round trips: until then it can't know.
        net.run(350);
        let before = net.swallowed;
        net.run(4_650);
        let during = net.swallowed - before;
        net.dead.clear();
        net.run(75_000);
        let there: usize = net.nodes[b].got.iter().filter(|r| r.lane == Lane::Repair).map(|r| r.bytes.len()).sum();
        eprintln!("{before} B before the silence can be noticed");
        (during, there)
    };
    let (was, is) = (into(fixed), into(|_| {}));
    eprintln!("from 0.35 s to 5 s of an outage: (bytes sent, bytes there in the end) {was:?} with 64 KiB, {is:?} now");
    assert!(is.0 <= was.0 + 80 * 1024, "{is:?} against {was:?}");
    // With 64 KiB on the way 80 s aren't enough for it.
    assert_eq!(is.1, 30 * MIB);
}

#[test]
fn quinn_s_plain_backoff_leaves_a_dark_tail_after_an_outage() {
    // The problem, kept as a measurement: with the probe off, a 10 s outage leaves at least one side dark for
    // seconds after the link is back.
    let (ta, tb) = dark_tail(|c| c.t_trip = None, 10_000, true);
    let worst = ta.unwrap_or(i64::MAX).max(tb.unwrap_or(i64::MAX));
    eprintln!("plain Cubic, 10 s outage, moving: dark tail A {ta:?} ms, B {tb:?} ms");
    assert!(worst >= 2_000, "expected a tail of seconds: A {ta:?} ms, B {tb:?} ms");
}

#[test]
fn after_an_outage_both_sides_hear_each_other_within_a_second() {
    // The acceptance of @ticket pe-net-recover-within-1-s-after-a-link-outage-qu, on the default config: dark time
    // within about 1 s of the outage, both ways, for K8's cases (0.5 s and 10 s, hands still and moving) and a
    // 2-3 s drop.
    for (outage, moving) in [(500, true), (2_500, true), (10_000, true), (2_500, false), (10_000, false)] {
        let (ta, tb) = dark_tail(|_| {}, outage, moving);
        eprintln!("outage probe, {outage} ms outage, moving {moving}: dark tail A {ta:?} ms, B {tb:?} ms");
        for t in [ta, tb] {
            assert!(t.is_some_and(|t| t <= 1_000), "{outage} ms, moving {moving}: A {ta:?} ms, B {tb:?} ms");
        }
    }
}

/// The bytes A puts into a 5 s outage over its last 4 s, with ticks both ways, and with `repair` bytes of Repair
/// queued 1 s in; and whether B has the Repair 4 s after the link is back.
fn into_outage(repair: usize) -> (usize, bool) {
    let (mut net, a, b) = joined();
    let kb = net.nodes[b].key;
    for _ in 0..125 {
        tick(&mut net, a, b, true);
    }
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    for _ in 0..60 {
        tick(&mut net, a, b, true);
    }
    let before = net.swallowed;
    if repair > 0 {
        net.nodes[a].core.send(kb, Lane::Repair, Bytes::from(vec![7u8; repair]));
    }
    for _ in 0..250 {
        tick(&mut net, a, b, true);
    }
    let during = net.swallowed - before;
    net.dead.clear();
    for _ in 0..250 {
        tick(&mut net, a, b, true);
    }
    let arrived = net.nodes[b].got.iter().any(|r| r.lane == Lane::Repair && r.bytes.len() == repair);
    (during, arrived)
}

#[test]
fn an_open_window_carries_no_repair_into_an_outage() {
    // @fable-reviewer's rule (via @coordinator-opus): while a link has heard nothing for `T_trip`, it
    // sends no Repair or Bulk, so the probe's open window doesn't pour them into a dead link. 256 KiB of Repair
    // queued 1 s into a 5 s outage add next to nothing to what the ticks put into it, and arrive once it's back.
    let (ticks, _) = into_outage(0);
    let (with, arrived) = into_outage(256 * 1024);
    eprintln!("4 s into a 5 s outage: {ticks} B from the ticks alone, {with} B with 256 KiB of Repair queued");
    assert!(with <= ticks + 4 * 1024, "the Repair went into the outage: {with} B against {ticks} B");
    assert!(arrived, "the Repair arrives once the link is back");
}

#[test]
fn after_an_outage_the_missed_actions_arrive_within_a_second() {
    // The Actions sent into the outage are pe-net's own retransmissions (3.3), each on a timer that doubled through
    // it; an acknowledgement of anything newer sends them back to the base RTO, so they follow the link's return
    // within about a round trip, not up to 64 RTOs later.
    for outage in [2_500, 10_000] {
        let t = tail(|_| {}, outage, true);
        eprintln!("outage probe, {outage} ms outage: {t:?}");
        for c in t.caught_up {
            assert!(c.is_some_and(|c| c <= 1_000), "{outage} ms: {t:?}");
        }
    }
}

#[test]
fn an_idle_link_on_a_long_path_is_never_silent() {
    // @design-reviewer's L1: the silence rule waits `T_trip` = max(0.3 s, 3 x srtt), as the outage probe does. Here
    // 120 ms one way, and the path bunches B's packets to A so they land only on 400 ms boundaries (a jittery
    // internet path): A hears B every 0.4 s, well inside 3 x srtt. With a fixed 0.3 s, A went silent for the last
    // 0.1 s of each cycle and held Repair until the next bunch. Repair sent at staggered times arrives one delay later.
    let (mut net, a, b) = joined();
    let (ka, kb) = (net.nodes[a].addr, net.nodes[b].key);
    net.delay_ms = 120;
    net.extra = Some(Box::new(move |now, _from, to, _bytes| {
        if to == ka {
            let ms = now.0 / 1_000_000 + 120;
            (400 - ms % 400) % 400
        } else {
            0
        }
    }));
    net.run(5_000);
    let mut waits = Vec::new();
    for i in 0..20u32 {
        let before = net.nodes[b].got.iter().filter(|r| r.lane == Lane::Repair).count();
        net.nodes[a].core.send(kb, Lane::Repair, Bytes::from(vec![3u8; 200]));
        let mut waited = 0;
        while net.nodes[b].got.iter().filter(|r| r.lane == Lane::Repair).count() == before && waited < 5_000 {
            net.run(1);
            waited += 1;
        }
        waits.push(waited);
        net.run(400 + 37 * i);
    }
    assert!(waits.iter().all(|w| *w <= 120 + 16), "Repair waits on an idle 120 ms link, ms: {waits:?}");
}

// The redial (transport.md 6.5): a member's link that closed for silence, past `T_idle`, is dialled again by both
// sides until `T_redial`, and comes back up on a new connection.

const T_IDLE_TEST: std::time::Duration = std::time::Duration::from_secs(3);

/// Short settings, so a test's outage outlasts `T_idle` in seconds: `T_idle` 3 s, attempts 0.5 s doubling to 2 s,
/// for `window_ms`.
fn redialling(window_ms: u64) -> impl Fn(&mut Config) {
    move |c: &mut Config| {
        c.t_idle = T_IDLE_TEST;
        c.redial = Some(RedialParams {
            window: Some(std::time::Duration::from_millis(window_ms)),
            first: std::time::Duration::from_millis(500),
            max: std::time::Duration::from_secs(2),
            ..RedialParams::default()
        });
    }
}

/// [`joined_with`], then both are members of one session, as pe-app's join leaves them (`set_member`,
/// `set_clock_members`).
fn members_with(tweak: impl Fn(&mut Config)) -> (Net, usize, usize) {
    let (mut net, a, b) = joined_with(tweak);
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    net.nodes[b].core.set_member(true);
    net.nodes[a].core.set_clock_members(vec![kb]);
    net.nodes[b].core.set_clock_members(vec![ka]);
    (net, a, b)
}

/// Run `ms`, admitting every join request on both sides every 10 ms, as pe-app's hook admits a member.
fn run_admitting(net: &mut Net, a: usize, b: usize, ms: u32) {
    for _ in 0..ms / 10 {
        net.run(10);
        net.admit_all(a);
        net.admit_all(b);
    }
}

fn redialling_events(n: &Node) -> usize {
    n.life.iter().filter(|l| matches!(l, Lifecycle::Redialling { .. })).count()
}

fn lost(n: &Node, peer: PeerId) -> bool {
    n.life.contains(&Lifecycle::Lost { peer })
}

#[test]
fn a_member_s_link_closed_by_silence_is_redialled_and_comes_back_up() {
    let (mut net, a, b) = members_with(redialling(60_000));
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    net.run(10_000);
    for (i, peer) in [(a, kb), (b, ka)] {
        let n = &net.nodes[i];
        assert!(n.events.contains(&NetEvent::LinkDown { peer }), "closed at T_idle: {:?}", n.events);
        assert_eq!(redialling_events(n), 1, "{:?}", n.life);
        assert!(!lost(n, peer), "{:?}", n.life);
    }
    // 7 s dark after the close: attempts at 0, 0.5, 1.5, 3.5, 5.5 s, each a handful of Initials: no tight loop.
    eprintln!("swallowed {} bytes in 10 s dark, 7 s of them redialling", net.swallowed);
    assert!(net.swallowed < 60_000, "{} bytes into the outage", net.swallowed);
    net.dead.clear();
    for n in &mut net.nodes {
        n.events.clear();
    }
    let back = net.now;
    let mut up_at = None;
    for _ in 0..600 {
        run_admitting(&mut net, a, b, 10);
        if up_at.is_none() && net.up(a, kb) && net.up(b, ka) {
            up_at = Some((net.now.0 - back.0) / 1_000_000);
        }
    }
    eprintln!("redial: both up {up_at:?} ms after the path's return");
    // The next attempt is at most `T_redial_max` (2 s) away, then a round trip or two and the welcomes.
    assert!(up_at.is_some_and(|t| t <= 2_500), "up {up_at:?} ms after the return: {:?}", net.nodes[a].events);
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"back"));
    net.nodes[b].core.send(ka, Lane::Action, Bytes::from_static(b"back too"));
    net.run(200);
    assert!(net.nodes[b].got.iter().any(|r| r.from == ka && r.bytes == Bytes::from_static(b"back")));
    assert!(net.nodes[a].got.iter().any(|r| r.from == kb && r.bytes == Bytes::from_static(b"back too")));
    for i in [a, b] {
        assert_eq!(net.nodes[i].core.peers().len(), 1, "one connection per pair");
        assert!(refused(&net.nodes[i]).is_none(), "{:?}", net.nodes[i].life);
        assert_eq!(redialling_events(&net.nodes[i]), 1, "and the redial ended: {:?}", net.nodes[i].life);
    }
    // Ended: nothing more is dialled.
    let before = net.stray.len();
    run_admitting(&mut net, a, b, 3_000);
    assert_eq!(net.stray.len(), before);
}

#[test]
fn a_one_way_outage_past_t_idle_comes_back_within_a_second() {
    // Only one direction dies, the packets to one side X: X hears nothing and closes at T_idle, and starts its
    // redial; the other side Y heard X until then, so it holds the old link, quiet (Degraded) but not closed, when
    // the path returns and X's attempt reaches it. It comes up within a second, long before Y's own T_idle: Y's
    // packets on the old connection reach X, which no longer knows it and answers with a stateless reset, so Y
    // closes it (and redials too) at once. Measured: Y's old link ends that way in both cases, before X's attempt
    // is confirmed; a rule preferring the new connection over a quiet one, tried first, never fired. Both choices
    // of X, as the duplicate rule's keys differ.
    for x_is_a in [true, false] {
        let (mut net, a, b) = members_with(redialling(60_000));
        let (x, y) = if x_is_a { (a, b) } else { (b, a) };
        let (kx, ky) = (net.nodes[x].key, net.nodes[y].key);
        net.dead = vec![net.nodes[x].addr];
        // X closes at about 3 s; Y's link has been quiet since (X sends nothing once closed).
        net.run(3_000 + 1_800);
        assert!(net.nodes[x].events.contains(&NetEvent::LinkDown { peer: ky }), "X closed");
        assert!(!net.nodes[y].events.iter().any(|e| matches!(e, NetEvent::LinkDown { .. })), "Y still holds it");
        net.dead.clear();
        for n in &mut net.nodes {
            n.events.clear();
        }
        let back = net.now;
        let mut up_at = None;
        for _ in 0..300 {
            run_admitting(&mut net, a, b, 10);
            if up_at.is_none() && net.up(x, ky) && net.up(y, kx) {
                up_at = Some((net.now.0 - back.0) / 1_000_000);
            }
        }
        eprintln!(
            "one-way outage, X = {}: up {up_at:?} ms after the return; Y's events {:?}",
            if x_is_a { "A" } else { "B" },
            net.nodes[y].events
        );
        // Y's own T_idle would close the old link about 1.2 s after the return: up before that means Y took X's
        // attempt. (Y's old link may also end sooner by X's stateless reset, once X hears Y's packets for it.)
        assert!(up_at.is_some_and(|t| t < 1_000), "X = A: {x_is_a}, up {up_at:?}: {:?}", net.nodes[y].events);
        assert_eq!(net.nodes[y].core.peers(), vec![kx]);
        net.nodes[y].core.send(kx, Lane::Action, Bytes::from_static(b"on the new one"));
        net.run(200);
        assert!(net.nodes[x].got.iter().any(|r| r.from == ky && r.bytes == Bytes::from_static(b"on the new one")));
    }
}

#[test]
fn what_a_redialled_link_owed_and_what_was_sent_while_down_arrive_on_the_new_one() {
    // L2 of the v0.1.3 transport audit: the connection that replaces a lost one started with an empty link, so the
    // old one's unacknowledged messages, and every send while it was down (L1), were gone.
    let (mut net, a, b) = members_with(redialling(60_000));
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    net.run(1_000);
    let big = Bytes::from(vec![9u8; 5_000]); // the stream path
    for i in 0..20u8 {
        net.nodes[a].core.send(kb, Lane::Action, Bytes::from(vec![i; 30]));
    }
    net.nodes[a].core.send(kb, Lane::Action, big.clone());
    net.run(4_000); // closed at T_idle (3 s), redialling
    assert!(net.nodes[a].events.contains(&NetEvent::LinkDown { peer: kb }));
    for i in 20..30u8 {
        net.nodes[a].core.send(kb, Lane::Action, Bytes::from(vec![i; 30]));
    }
    net.nodes[a].core.send(kb, Lane::Protocol, Bytes::from_static(b"vote while down"));
    net.run(2_000);
    net.dead.clear();
    let mut up = false;
    for _ in 0..400 {
        run_admitting(&mut net, a, b, 10);
        up |= net.up(a, kb) && net.up(b, ka);
    }
    assert!(up, "{:?}", net.nodes[a].events);
    let got: Vec<&Bytes> = net.nodes[b].got.iter().filter(|r| r.from == ka).map(|r| &r.bytes).collect();
    for i in 0..30u8 {
        assert!(got.contains(&&Bytes::from(vec![i; 30])), "message {i} missing: {} arrived", got.len());
    }
    assert!(got.contains(&&big), "the stream message");
    assert!(got.contains(&&Bytes::from_static(b"vote while down")));
}

#[test]
fn what_an_established_link_owed_goes_on_the_duplicate_that_replaces_it() {
    // @engine-architect's M1 on the audit's fixes. A dial skips a peer already connected, so an established link meets a
    // duplicate only on the side that accepts: the one-way outage, where X hears nothing and closes at T_idle and
    // redials, while Y still holds the old link with what it sent X unacknowledged. Y's short-header packets are lost
    // until X's new connection is confirmed at Y, so no stateless reset ends the old link first: Y decides the
    // duplicate contest (6.2). Whichever connection wins, every message Y sent must reach X.
    // Which connection wins, and whether the old link goes down first, varies from run to run (each Core's own
    // randomness): twelve rounds of each, and at least one must go by the contest (about 1 in 4 does, so 24 all missing it is ~0.1 %) [V: without the carry, a round
    // where the new connection won the contest delivered 0 of Y's 21 messages].
    let mut contests = 0;
    for round in 0..24 {
        let x_is_a = round % 2 == 0;
        let (mut net, a, b) = members_with(redialling(60_000));
        let (x, y) = if x_is_a { (a, b) } else { (b, a) };
        let (kx, ky) = (net.nodes[x].key, net.nodes[y].key);
        let x_addr = net.nodes[x].addr;
        net.dead = vec![x_addr];
        net.run(1_000);
        for i in 0..20u8 {
            net.nodes[y].core.send(kx, Lane::Action, Bytes::from(vec![i; 30]));
        }
        let big = Bytes::from(vec![9u8; 5_000]); // the stream path
        net.nodes[y].core.send(kx, Lane::Action, big.clone());
        net.run(3_800); // X closed at T_idle (3 s) and redials; Y still holds the old link
        assert!(net.nodes[x].events.contains(&NetEvent::LinkDown { peer: ky }), "X closed");
        net.dead.clear();
        let y_addr = net.nodes[y].addr;
        net.extra =
            Some(Box::new(
                move |_, from, _, bytes| {
                    if from == y_addr && bytes.first().is_some_and(|b| b & 0x80 == 0) { 1_000_000 } else { 0 }
                },
            ));
        for n in &mut net.nodes {
            n.events.clear();
        }
        run_admitting(&mut net, a, b, 2_500);
        let contested = !net.nodes[y].events.iter().any(|e| matches!(e, NetEvent::LinkDown { .. }));
        contests += usize::from(contested);
        net.extra = None;
        run_admitting(&mut net, a, b, 3_000);
        let got: Vec<&Bytes> = net.nodes[x].got.iter().filter(|r| r.from == ky).map(|r| &r.bytes).collect();
        eprintln!(
            "X = {}: Y's old link {}; {} of Y's messages arrived; Y's events {:?}",
            if x_is_a { "A" } else { "B" },
            if contested { "went by the contest" } else { "went down first" },
            got.len(),
            net.nodes[y].events
        );
        for i in 0..20u8 {
            assert!(got.contains(&&Bytes::from(vec![i; 30])), "X = A: {x_is_a}: message {i} missing");
        }
        assert!(got.contains(&&big), "X = A: {x_is_a}: the stream message");
        assert_eq!(net.nodes[y].core.no_link_drops(), 0);
        assert!(net.up(x, ky) && net.up(y, kx));
    }
    eprintln!("{contests} of 24 rounds went by the duplicate contest");
    assert!(contests > 0, "no round exercised the duplicate contest");
}

/// (Point 24, `l45-1417a`) Two members on a long line dial each other at about the same time: the first connection brings the link up, then the
/// other one takes its place. The first is closed and drains for some seconds more, in which it hears nothing. That says nothing of the link, which
/// is up at both to the end. Red before: a second later the app was told that the link is quiet, and never that it is up again, so it answered
/// nothing that this player asked for, for ten minutes.
#[test]
fn a_link_that_took_another_s_place_isn_t_quiet_with_it() {
    let mut net = Net::new();
    net.delay_ms = 400;
    let one = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let two = net.add(2, "10.0.0.2:4433", true, "pe 0.1");
    // Of two connections the one that the lower key dialled stays.
    let (m, d) = if net.nodes[one].key < net.nodes[two].key { (one, two) } else { (two, one) };
    let (km, kd, at_m, at_d) = (net.nodes[m].key, net.nodes[d].key, net.nodes[m].addr, net.nodes[d].addr);
    let now = net.now;
    net.nodes[d].core.dial_member(now, km, &[at_m]);
    // The first dial is on its way, and not up yet.
    run_admitting(&mut net, m, d, 1_000);
    let now = net.now;
    net.nodes[m].core.dial_member(now, kd, &[at_d]);
    run_admitting(&mut net, m, d, 15_000);
    let of = |i: usize, p: PeerId| -> Vec<&NetEvent> {
        let link = |e: &&NetEvent| {
            [NetEvent::LinkUp { peer: p }, NetEvent::LinkDegraded { peer: p }, NetEvent::LinkDown { peer: p }]
                .contains(e)
        };
        net.nodes[i].events.iter().filter(link).collect()
    };
    let (at_m, at_d) = (of(m, kd), of(d, km));
    let ups = |of: &[&NetEvent]| of.iter().filter(|e| matches!(e, NetEvent::LinkUp { .. })).count();
    assert!(
        ups(&at_m).max(ups(&at_d)) > 1,
        "nothing took the first one's place, so it tests nothing: {at_m:?} / {at_d:?}"
    );
    for (i, peer, events) in [(m, kd, &at_m), (d, km, &at_d)] {
        assert_eq!(net.nodes[i].core.link(peer).state, LinkState::Up, "{events:?}");
        assert_eq!(events.last(), Some(&&NetEvent::LinkUp { peer }), "{events:?}");
    }
}

#[test]
fn what_a_redial_that_gives_up_held_is_counted_dropped() {
    let (mut net, a, b) = members_with(redialling(5_000));
    let kb = net.nodes[b].key;
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    net.run(1_000);
    for i in 0..4u8 {
        net.nodes[a].core.send(kb, Lane::Action, Bytes::from(vec![i; 30]));
    }
    net.run(3_000);
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"while down"));
    net.run(5_000 + 200);
    assert!(lost(&net.nodes[a], kb));
    assert_eq!(net.nodes[a].core.no_link_drops(), 5, "the four owed and the one sent while down");
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"after"));
    assert_eq!(net.nodes[a].core.no_link_drops(), 6);
}

#[test]
fn a_redial_gives_up_after_its_window_and_reports_the_link_lost() {
    let (mut net, a, b) = members_with(redialling(5_000));
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    net.run(3_000 + 5_000 + 200);
    assert!(lost(&net.nodes[a], kb) && lost(&net.nodes[b], ka), "{:?} / {:?}", net.nodes[a].life, net.nodes[b].life);
    net.dead.clear();
    for n in &mut net.nodes {
        n.events.clear();
    }
    run_admitting(&mut net, a, b, 5_000);
    for (i, peer) in [(a, kb), (b, ka)] {
        assert!(!net.up(i, peer), "nothing dials once it gave up: {:?}", net.nodes[i].events);
        assert!(net.nodes[i].core.peers().is_empty());
    }
}

/// (M3 A8, piece 1b) At the default settings a member dark for 10 min comes back by itself: both ends still dial, at most
/// `T_redial_slow` (15 s) apart by then, and neither said the link was lost. Red while `T_redial` was 90 s: `Lost` at
/// 2 min, and nothing dialled again. The cost of dialling into the dark stays small.
#[test]
fn a_member_dark_for_ten_minutes_is_still_redialled_and_comes_back() {
    let (mut net, a, b) = members_with(|_| {});
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    net.run(300_000);
    let at_5_min = net.swallowed;
    net.run(300_000);
    let slow = net.swallowed - at_5_min;
    for (i, peer) in [(a, kb), (b, ka)] {
        assert!(net.nodes[i].events.contains(&NetEvent::LinkDown { peer }), "{:?}", net.nodes[i].events);
        assert!(!lost(&net.nodes[i], peer), "given up: {:?}", net.nodes[i].life);
    }
    eprintln!("10 min dark: {at_5_min} bytes sent into it in the first 5 min, {slow} in the next 5");
    // Fewer attempts, but each goes on 15 s, not 4, and QUIC's own backoff sends more in that time: about 0.6 of the
    // bytes for a quarter of the attempts. What matters is that it stays under 1 KiB/s an end for each address dialled:
    // these hellos list none, so there is one, and a real redial dials every address the peer has.
    assert!(slow * 3 < at_5_min * 2, "the attempts thin out: {at_5_min} then {slow} bytes");
    assert!(slow < 2 * 300 * 1024, "{slow} bytes in 5 min from two ends");
    net.dead.clear();
    for n in &mut net.nodes {
        n.events.clear();
    }
    let (back, mut up_at) = (net.now, None);
    for _ in 0..2_000 {
        run_admitting(&mut net, a, b, 10);
        if net.up(a, kb) && net.up(b, ka) {
            up_at = Some((net.now.0 - back.0) / 1_000_000);
            break;
        }
    }
    eprintln!("both up {up_at:?} ms after the path's return");
    assert!(up_at.is_some_and(|t| t <= 16_000), "up {up_at:?} ms after the return");
    assert_eq!(net.nodes[a].core.peers().len(), 1, "one connection per pair");
}

/// (@shader-lang) A member away long enough to come back at another address, as a machine that slept or changed networks
/// does. It reaches B, which introduces it to C; C is still redialling it, and takes the new address from the record. C's
/// router lets in only replies, so A's own dials to C can't do it: C has to dial A where it is now.
#[test]
fn a_redial_takes_the_address_a_member_introduces_the_peer_at() {
    let mut net = Net::new();
    let idle = |c: &mut Config| c.t_idle = T_IDLE_TEST;
    let a = net.add_with(1, "10.0.0.1:4433", true, "pe 0.1", idle);
    let b = net.add_with(2, "10.0.0.2:4433", true, "pe 0.1", idle);
    let c = net.add_with(3, "10.0.0.3:4433", true, "pe 0.1", idle);
    let all = [a, b, c];
    let key = all.map(|i| net.nodes[i].key);
    let admitting = |net: &mut Net, ms: u32| {
        for _ in 0..ms / 10 {
            net.run(10);
            all.iter().for_each(|i| net.admit_all(*i));
        }
    };
    let (inv, now) = (net.invite(a), net.now);
    net.nodes[b].core.dial(now, &inv);
    net.nodes[c].core.dial(now, &inv);
    admitting(&mut net, 1_000);
    for i in all {
        let others: Vec<PeerId> = key.iter().copied().filter(|k| *k != net.nodes[i].key).collect();
        assert!(others.iter().all(|k| net.up(i, *k)), "{i}: {:?}", net.nodes[i].events);
        net.nodes[i].core.set_clock_members(others);
    }
    // A is dark, then somewhere else. Nothing from its old place arrives any more, nor anything from the new one at C
    // until C has sent something there.
    let (old, new): (SocketAddr, SocketAddr) = (net.nodes[a].addr, "192.0.2.9:4433".parse().unwrap());
    let at_c = net.nodes[c].addr;
    let open = std::cell::Cell::new(false);
    const NEVER: i64 = 10_000_000;
    net.extra = Some(Box::new(move |_, from, to, _| {
        if (from, to) == (at_c, new) {
            open.set(true);
        }
        if from == old || (from, to) == (new, at_c) && !open.get() { NEVER } else { 0 }
    }));
    net.dead = vec![old];
    admitting(&mut net, 15_000);
    assert!(net.nodes[c].events.contains(&NetEvent::LinkDown { peer: key[0] }), "{:?}", net.nodes[c].events);
    all.iter().for_each(|i| net.nodes[*i].events.clear());
    net.nodes[a].addr = new;
    admitting(&mut net, 20_000);
    assert!(net.up(b, key[0]), "A reached B: {:?}", net.nodes[b].life);
    assert!(net.up(c, key[0]) && net.up(a, key[2]), "C never dialled A at its new address: {:?}", net.nodes[c].life);
}

/// An introduction at another session's tag is another game of the player's: a redial goes on in its own session and
/// takes only the addresses named for that one.
#[test]
fn a_redial_takes_no_address_of_another_session() {
    let mut net = Net::new();
    let a = net.add_with(1, "10.0.0.1:4433", true, "pe 0.1", |c| c.t_idle = T_IDLE_TEST);
    let b = net.add_with(2, "10.0.0.2:4433", true, "pe 0.1", |c| c.hello.tag = [2; 4]);
    let c = net.add(3, "10.0.0.3:4433", true, "pe 0.1");
    let (ka, kb, kc) = (net.nodes[a].key, net.nodes[b].key, net.nodes[c].key);
    let (inv, now) = (net.invite(a), net.now);
    net.nodes[b].core.dial(now, &inv);
    net.nodes[c].core.dial(now, &inv);
    for _ in 0..100 {
        net.run(10);
        [a, b, c].iter().for_each(|i| net.admit_all(*i));
    }
    assert!(net.up(a, kb) && net.up(a, kc) && net.up(c, ka), "A's links are up");
    net.nodes[a].core.set_clock_members(vec![kb, kc]);
    net.nodes[c].core.set_clock_members(vec![ka, kb]);
    net.dead = vec![net.nodes[b].addr];
    net.run(15_000);
    assert_eq!(redialling_events(&net.nodes[a]), 1, "{:?}", net.nodes[a].life);
    let (other, own) = (nowhere(100, 1), nowhere(101, 1));
    net.nodes[c].core.testing_send_record(&ka, tagged(kb, [7; 4], &other));
    net.run(20_000);
    assert!(strays(&net, a).is_empty(), "A dialled another session's address: {:?}", strays(&net, a));
    net.nodes[c].core.testing_send_record(&ka, tagged(kb, [2; 4], &own));
    net.run(20_000);
    assert_eq!(strays(&net, a), own.into_iter().collect(), "A takes its own session's address");
}

/// A redial with no end stops when the app's member list drops the peer (a kick, a leave): nothing more is dialled.
#[test]
fn a_redial_with_no_end_stops_once_the_peer_is_no_member() {
    let (mut net, a, b) = members_with(|_| {});
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    net.run(200_000);
    net.nodes[a].core.set_clock_members(vec![]);
    net.nodes[b].core.set_clock_members(vec![]);
    net.run(20_000);
    let before = net.swallowed;
    net.run(60_000);
    assert_eq!(net.swallowed, before, "still dialling a key that is no member");
}

#[test]
fn a_closed_link_is_lost_at_once_and_never_redialled() {
    // A close says the peer meant it (it stopped, or refused): no redial, and the app hears `Lost` at once.
    let (mut net, a, b) = members_with(redialling(60_000));
    let kb = net.nodes[b].key;
    let now = net.now;
    net.nodes[b].core.close_all(now);
    net.run(200);
    assert!(net.nodes[a].events.contains(&NetEvent::LinkDown { peer: kb }));
    assert!(lost(&net.nodes[a], kb), "{:?}", net.nodes[a].life);
    assert_eq!(redialling_events(&net.nodes[a]), 0);
    net.nodes[a].events.clear();
    run_admitting(&mut net, a, b, 3_000);
    assert!(net.nodes[a].core.peers().is_empty());
    assert!(!net.nodes[b].events.iter().any(|e| matches!(e, NetEvent::JoinRequest { .. })), "A dialled nothing");
    assert!(!net.nodes[a].events.iter().any(|e| matches!(e, NetEvent::LinkUp { .. })));
}

#[test]
fn a_peer_that_refuses_a_redial_ends_it() {
    // B's attempt reaches an A that no longer takes B: A refuses, and B stops. Since M2 F6 a key removed from A's list
    // is refused by pe-net itself, at the hello (code 9), so A's app hears no request; the app's own refusal of a
    // key still on the list ends a redial the same way (the second half).
    let (mut net, a, b) = members_with(redialling(60_000));
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    net.run(4_000);
    net.nodes[a].core.set_clock_members(vec![]);
    net.dead.clear();
    let mut requests = 0;
    for _ in 0..300 {
        net.run(10);
        let now = net.now;
        let reqs: Vec<PeerId> = net.nodes[a]
            .events
            .drain(..)
            .filter_map(|e| match e {
                NetEvent::JoinRequest { peer, .. } => Some(peer),
                _ => None,
            })
            .collect();
        for p in reqs {
            requests += 1;
            net.nodes[a].core.refuse(now, p, Refusal { code: CloseCode::NotAdmitted, detail: "not a member".into() });
        }
    }
    assert!(lost(&net.nodes[b], ka), "{:?}", net.nodes[b].life);
    assert!(refused_as_removed(&net.nodes[b], ka, false), "{:?}", net.nodes[b].life);
    assert_eq!(redialling_events(&net.nodes[a]), 1, "A started one too, ended when B stopped being a member");
    assert!(!lost(&net.nodes[a], kb), "a key that is no longer a member isn't reported");
    assert_eq!(requests, 0, "B stopped at pe-net's refusal, before A's app");
    net.run(5_000);
    assert!(net.nodes[b].core.peers().is_empty());
    assert!(!net.nodes[a].events.iter().any(|e| matches!(e, NetEvent::JoinRequest { .. })));

    // The app's own refusal: A still lists B, but its app refuses B's redial.
    let (mut net, a, b) = members_with(redialling(60_000));
    let ka = net.nodes[a].key;
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    net.run(4_000);
    net.dead.clear();
    let mut requests = 0;
    for _ in 0..300 {
        net.run(10);
        let now = net.now;
        let reqs: Vec<PeerId> = net.nodes[a]
            .events
            .drain(..)
            .filter_map(|e| match e {
                NetEvent::JoinRequest { peer, .. } => Some(peer),
                _ => None,
            })
            .collect();
        for p in reqs {
            requests += 1;
            net.nodes[a].core.refuse(now, p, Refusal { code: CloseCode::NotAdmitted, detail: "not a member".into() });
        }
    }
    assert!(lost(&net.nodes[b], ka), "{:?}", net.nodes[b].life);
    assert!(requests >= 1, "A's app heard B's redial");
}

#[test]
fn a_non_member_s_link_is_not_redialled() {
    // pe-net redials only keys the app names as members (`set_clock_members`): a joiner's link to its inviter that
    // closes mid-join isn't, nor one of a peer that was never a member.
    let (mut net, a, b) = joined_with(redialling(60_000));
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    net.run(5_000);
    for i in [a, b] {
        assert_eq!(redialling_events(&net.nodes[i]), 0, "{:?}", net.nodes[i].life);
        assert!(!net.nodes[i].life.iter().any(|l| matches!(l, Lifecycle::Lost { .. })));
    }
}

#[test]
fn a_redial_carries_on_past_the_peer_s_overloaded_close() {
    // @chunks-reviewer's Low on 540eaacf: A's app doesn't decide on B's attempt within T_welcome (busy catching up
    // after the outage), so A closes it `Overloaded`. That isn't a refusal of B: B's redial carries on, and the link
    // comes up once A's app admits it.
    // Only A's T_welcome is short, so A's close reaches B before B's own T_welcome closes the attempt.
    let mut net = Net::new();
    let a = net.add_with(1, "10.0.0.1:4433", true, "pe 0.1", |c: &mut Config| {
        redialling(60_000)(c);
        c.t_welcome = std::time::Duration::from_secs(1);
    });
    let b = net.add_with(2, "10.0.0.2:4433", false, "pe 0.1", redialling(60_000));
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    net.admit_all(a);
    net.run(100);
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    assert!(net.up(a, kb) && net.up(b, ka));
    net.nodes[b].core.set_member(true);
    net.nodes[a].core.set_clock_members(vec![kb]);
    net.nodes[b].core.set_clock_members(vec![ka]);
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    net.run(4_000);
    net.dead.clear();
    for n in &mut net.nodes {
        n.events.clear();
    }
    // 3 s with A's app deciding nothing (only B admits); A's T_welcome closes the attempts it holds.
    for _ in 0..300 {
        net.run(10);
        net.admit_all(b);
    }
    let overloaded = |n: &Node| {
        n.life.iter().any(|l| matches!(l, Lifecycle::Refused { refusal, .. } if refusal.code == CloseCode::Overloaded))
    };
    assert!(overloaded(&net.nodes[b]), "A closed an attempt Overloaded: {:?}", net.nodes[b].life);
    assert!(!lost(&net.nodes[b], ka), "and B's redial carried on: {:?}", net.nodes[b].life);
    run_admitting(&mut net, a, b, 6_000);
    assert!(net.up(a, kb) && net.up(b, ka), "up once A admits: {:?}", net.nodes[b].events);
}

/// A new member's dial to a member it is missing (6.7, 1.19: `Command::Connect`): it carries no token, a refused one
/// can be dialled again and then links, and while the link is live another is a no-op.
#[test]
fn a_member_s_tokenless_dial_after_a_refusal_links_and_is_skipped_while_live() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let d = net.add(4, "10.0.0.4:4433", true, "pe 0.1");
    let (ka, kd, addr_a) = (net.nodes[a].key, net.nodes[d].key, net.nodes[a].addr);
    let requests = |n: &Node| {
        n.events
            .iter()
            .filter_map(|e| match e {
                NetEvent::JoinRequest { peer, hello, .. } => Some((*peer, Hello::decode(hello).unwrap().token)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let now = net.now;
    net.nodes[d].core.dial_member(now, ka, &[addr_a]);
    net.run(100);
    assert_eq!(requests(&net.nodes[a]), vec![(kd, Vec::new())], "one request, with no token");
    let now = net.now;
    net.nodes[a].core.refuse(now, kd, Refusal { code: CloseCode::NotAdmitted, detail: "not admitted".into() });
    net.run(100);
    assert!(refused(&net.nodes[d]).is_some(), "D was refused");
    net.nodes[a].events.clear();
    let now = net.now;
    net.nodes[d].core.dial_member(now, ka, &[addr_a]);
    net.run(100);
    assert_eq!(requests(&net.nodes[a]), vec![(kd, Vec::new())], "dialled again");
    net.admit_all(a);
    net.admit_all(d);
    net.run(200);
    assert!(net.up(a, kd) && net.up(d, ka), "linked: {:?} / {:?}", net.nodes[a].events, net.nodes[d].events);
    net.nodes[a].events.clear();
    let now = net.now;
    net.nodes[d].core.dial_member(now, ka, &[addr_a]);
    net.run(100);
    assert!(requests(&net.nodes[a]).is_empty(), "no dial while the link is live");
}

/// The same where the member lists an address that answers nobody, besides the right one: a player who quits and is back at once is refused
/// until the member knows of it, and its next dial goes out all the same. Red with every dial to the member waiting for the dead one:
/// for 30 s it wasn't dialled again (case 26, @provenance-eng).
#[test]
fn a_dial_that_nobody_answers_holds_up_none_at_the_other_addresses() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let d = net.add(4, "10.0.0.4:4433", true, "pe 0.1");
    let (ka, kd) = (net.nodes[a].key, net.nodes[d].key);
    let nobody: SocketAddr = "192.168.1.20:4433".parse().unwrap();
    net.dead.push(nobody);
    let addrs = [nobody, net.nodes[a].addr];
    let requests = |n: &Node| n.events.iter().filter(|e| matches!(e, NetEvent::JoinRequest { .. })).count();
    let now = net.now;
    net.nodes[d].core.dial_member(now, ka, &addrs);
    net.run(100);
    assert_eq!(requests(&net.nodes[a]), 1);
    let now = net.now;
    net.nodes[a].core.refuse(now, kd, Refusal { code: CloseCode::NotAdmitted, detail: "not yet".into() });
    net.run(1_900);
    assert!(refused(&net.nodes[d]).is_some(), "D was refused");
    net.nodes[a].events.clear();
    let now = net.now;
    net.nodes[d].core.dial_member(now, ka, &addrs);
    net.run(100);
    assert_eq!(requests(&net.nodes[a]), 1, "dialled again where it answers");
    net.admit_all(a);
    net.admit_all(d);
    net.run(200);
    assert!(net.up(a, kd) && net.up(d, ka), "linked: {:?} / {:?}", net.nodes[a].events, net.nodes[d].events);
}

/// A joiner welcomed at once and then refused (9.4): a join by address's link is up before the inviter decides, and
/// "the players changed" closes it. The joiner gets the refusal, named, not only a `LinkDown`.
#[test]
fn a_refusal_after_the_welcome_reaches_the_joiner_named() {
    let (mut net, a, b) = joined();
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    assert!(net.up(b, ka), "B's link is up first");
    let now = net.now;
    let detail = "not admitted: the players changed since the invite was made";
    net.nodes[a].core.refuse(now, kb, Refusal { code: CloseCode::NotAdmitted, detail: detail.into() });
    net.run(200);
    let refused: Vec<_> = net.nodes[b]
        .life
        .iter()
        .filter_map(|l| match l {
            Lifecycle::Refused { peer, refusal, by_me: false } if *peer == ka => Some(refusal.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        refused,
        vec![Refusal { code: CloseCode::NotAdmitted, detail: detail.into() }],
        "{:?}",
        net.nodes[b].life
    );
    assert!(net.nodes[b].events.contains(&NetEvent::LinkDown { peer: ka }), "and the link is down");
}

/// Whether `n` recorded the refusal of a removed key (M2 F6), as `by_me`: code 9 with the detail "removed from this
/// session".
fn refused_as_removed(n: &Node, peer: PeerId, by_me: bool) -> bool {
    n.life.iter().any(|l| {
        matches!(l, Lifecycle::Refused { peer: p, refusal, by_me: b }
        if *p == peer && refusal.code == CloseCode::Removed && refusal.detail == REMOVED && *b == by_me)
    })
}

fn join_requests(n: &Node, peer: PeerId) -> usize {
    n.events.iter().filter(|e| matches!(e, NetEvent::JoinRequest { peer: p, .. } if *p == peer)).count()
}

fn clear(net: &mut Net) {
    for n in &mut net.nodes {
        n.events.clear();
        n.life.clear();
    }
}

/// M2 F6, the present set: A's list drops B (a kick with an effect). A closes the live link with code 9, which B can
/// show as "removed from this session", and refuses B's session handshakes (no invite token) while B is off the list,
/// with the same reason and before A's app hears of them. A never dials B meanwhile.
#[test]
fn a_key_that_leaves_the_member_list_is_closed_and_refused_with_a_reason_it_can_show() {
    let (mut net, a, b) = members_with(redialling(60_000));
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    run_admitting(&mut net, a, b, 300);
    assert!(net.up(a, kb) && net.up(b, ka));
    net.nodes[a].core.set_clock_members(vec![]);
    run_admitting(&mut net, a, b, 300);
    assert!(net.nodes[a].core.removed().any(|k| *k == kb));
    assert!(refused_as_removed(&net.nodes[a], kb, true), "{:?}", net.nodes[a].life);
    assert!(net.nodes[b].events.contains(&NetEvent::LinkDown { peer: ka }), "{:?}", net.nodes[b].events);
    assert!(refused_as_removed(&net.nodes[b], ka, false), "B can show why: {:?}", net.nodes[b].life);
    assert_eq!(redialling_events(&net.nodes[b]), 0, "a close is meant: B doesn't redial");
    // B dials A again, as a mesh dial or a redial does (no token): refused at the hello, with the same reason, and
    // A's app never hears a join request.
    clear(&mut net);
    let (now, addr) = (net.now, net.nodes[a].addr);
    net.nodes[b].core.dial_member(now, ka, &[addr]);
    net.run(1_000);
    assert!(refused_as_removed(&net.nodes[b], ka, false), "{:?}", net.nodes[b].life);
    assert!(refused_as_removed(&net.nodes[a], kb, true), "{:?}", net.nodes[a].life);
    assert_eq!(join_requests(&net.nodes[a], kb), 0, "{:?}", net.nodes[a].events);
    assert!(!net.up(a, kb) && !net.up(b, ka));
    // And A never dials B while it is removed: a member's mesh dial is skipped.
    let (now, baddr) = (net.now, net.nodes[b].addr);
    net.nodes[a].core.dial_member(now, kb, &[baddr]);
    net.run(500);
    assert_eq!(join_requests(&net.nodes[b], ka), 0, "A dialled nothing");
}

/// Every link that was up and ends is told down, once, at the side that closes it too (@harness-eng, @engine-architect): the
/// peer left the member list, the app refused it, the session split from it, it broke the protocol, or this endpoint stops.
/// Red before: only the other side heard of it, and this side's app took the link for up from then on.
#[test]
fn a_link_this_side_closes_is_told_down_here_too() {
    type Close = fn(&mut Net, usize, usize);
    let ways: [(&str, Close); 5] = [
        ("off the list", |net, a, _| net.nodes[a].core.set_clock_members(vec![])),
        ("refused", |net, a, b| {
            let (now, kb) = (net.now, net.nodes[b].key);
            net.nodes[a].core.refuse(now, kb, Refusal { code: CloseCode::NotAdmitted, detail: "out".into() });
        }),
        ("split", |net, a, b| {
            let (now, kb) = (net.now, net.nodes[b].key);
            net.nodes[a].core.split(now, kb);
        }),
        ("a fault", |net, a, b| {
            let ka = net.nodes[a].key;
            net.nodes[b].core.testing_send_record(&ka, vec![0x7f, 0]);
        }),
        ("stopped", |net, a, _| {
            let now = net.now;
            net.nodes[a].core.close_all(now);
        }),
    ];
    for (how, close) in ways {
        let (mut net, a, b) = members_with(redialling(60_000));
        let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
        run_admitting(&mut net, a, b, 300);
        clear(&mut net);
        close(&mut net, a, b);
        // Past the time a closed connection drains.
        net.run(3_000);
        let downs = |i: usize, p| net.nodes[i].events.iter().filter(|e| **e == NetEvent::LinkDown { peer: p }).count();
        assert_eq!(
            (downs(a, kb), downs(b, ka)),
            (1, 1),
            "{how}: {:?} / {:?}",
            net.nodes[a].events,
            net.nodes[b].events
        );
        assert!(!net.up(a, kb) && !net.up(b, ka), "{how}");
    }
}

/// X hears nothing any more, closes and dials again, while Y still holds the old link. X's new connection takes that one's
/// place at Y (6.2) and says nothing of it. Y's app doesn't admit it in time, so Y closes it, for which quinn reports no loss.
/// Y is told that the link is down, once. Red before: Y's app took X's link for up for good, so it never dialled X again.
/// (One that is lost to silence first says so by itself.) Which connection wins the contest varies from run to run, so rounds go
/// on until the new one has.
#[test]
fn a_link_lost_with_the_connection_that_took_its_place_is_told_down() {
    let mut replaced = 0;
    let in_time = |c: &mut Config| {
        redialling(60_000)(c);
        c.t_welcome = std::time::Duration::from_secs(1); // before `T_idle`
    };
    for round in 0..60 {
        let (mut net, a, b) = members_with(in_time);
        let (x, y) = if round % 2 == 0 { (a, b) } else { (b, a) };
        let kx = net.nodes[x].key;
        net.dead = vec![net.nodes[x].addr];
        net.run(4_800); // X closed at T_idle (3 s) and dials; Y still holds the old link
        net.dead.clear();
        let y_addr = net.nodes[y].addr;
        // As in the row above: no stateless reset ends the old link first.
        net.extra =
            Some(Box::new(
                move |_, from, _, bytes| {
                    if from == y_addr && bytes.first().is_some_and(|b| b & 0x80 == 0) { 1_000_000 } else { 0 }
                },
            ));
        clear(&mut net);
        let down = |net: &Net| net.nodes[y].events.iter().filter(|e| **e == NetEvent::LinkDown { peer: kx }).count();
        for _ in 0..200 {
            net.run(10);
            if join_requests(&net.nodes[y], kx) > 0 {
                break;
            }
        }
        if join_requests(&net.nodes[y], kx) == 0 || down(&net) > 0 {
            continue;
        }
        cut_off(&mut net, x);
        net.run(12_000);
        assert_eq!(down(&net), 1, "round {round}: {:?}", net.nodes[y].events);
        assert!(!net.up(y, kx), "round {round}");
        // Only where Y closed it. Else the old link had won, and was lost to silence.
        let closed = |l: &Lifecycle| matches!(l, Lifecycle::Refused { peer, by_me: true, .. } if *peer == kx);
        replaced += usize::from(net.nodes[y].life.iter().any(closed));
        if replaced == 3 {
            break;
        }
    }
    assert!(replaced > 0, "the new connection never took the old link's place");
}

/// Another member introduces a player: A's app hears where it is whether A lists it already or not, and only for one it
/// doesn't list is that an introduction, which may let somebody in. Red before: of a member A heard nothing, so its app went
/// on dialling where that one had been before it came back.
#[test]
fn a_member_introduced_again_is_told_with_where_it_is_now() {
    let (mut net, a, b) = members_with(redialling(60_000));
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let key = |seed: u8| pe_seams::MemberKey(Identity::from_seed(&[seed; 32]).public());
    let (listed, stranger) = (key(31), key(32));
    net.nodes[a].core.set_clock_members(vec![kb, listed]);
    clear(&mut net);
    net.nodes[b].core.testing_send_record(&ka, rendezvous(listed, &nowhere(1, 2)));
    net.nodes[b].core.testing_send_record(&ka, rendezvous(stranger, &nowhere(2, 2)));
    net.run(100);
    let told: Vec<&Lifecycle> = (net.nodes[a].life.iter())
        .filter(|l| matches!(l, Lifecycle::Introduced { .. } | Lifecycle::Whereabouts { .. }))
        .collect();
    let here = Lifecycle::Whereabouts { peer: listed, addrs: nowhere(1, 2) };
    let new = Lifecycle::Introduced { by: kb, peer: stranger, addrs: nowhere(2, 2) };
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told.contains(&&here) && told.contains(&&new), "{told:?}");
}

/// M2 F6: a kick that loses its effect. A's list drops B and then takes it back, and A dials B at once from B's last
/// addresses: the A-B link returns within a few round trips, with one connection, and lanes work both ways.
#[test]
fn a_kick_that_loses_its_effect_brings_the_link_back_at_once() {
    let (mut net, a, b) = members_with(redialling(60_000));
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    run_admitting(&mut net, a, b, 300);
    net.nodes[a].core.set_clock_members(vec![]);
    run_admitting(&mut net, a, b, 300);
    assert!(net.nodes[b].events.contains(&NetEvent::LinkDown { peer: ka }));
    clear(&mut net);
    run_admitting(&mut net, a, b, 1_000);
    assert!(!net.up(a, kb) && !net.up(b, ka), "nobody dials while B is removed");
    net.nodes[a].core.set_clock_members(vec![kb]);
    assert!(net.nodes[a].core.removed().next().is_none(), "back on the list, no longer removed");
    let back = net.now;
    let mut up_at = None;
    for _ in 0..200 {
        run_admitting(&mut net, a, b, 10);
        if up_at.is_none() && net.up(a, kb) && net.up(b, ka) {
            up_at = Some((net.now.0 - back.0) / 1_000_000);
        }
    }
    eprintln!("re-entry: both up {up_at:?} ms after A took B back");
    assert!(up_at.is_some_and(|t| t <= 500), "up {up_at:?} ms after the re-entry: {:?}", net.nodes[a].life);
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"again"));
    net.nodes[b].core.send(ka, Lane::Action, Bytes::from_static(b"again too"));
    net.run(200);
    assert!(net.nodes[b].got.iter().any(|r| r.from == ka && r.bytes == Bytes::from_static(b"again")));
    assert!(net.nodes[a].got.iter().any(|r| r.from == kb && r.bytes == Bytes::from_static(b"again too")));
    for i in [a, b] {
        assert_eq!(net.nodes[i].core.peers().len(), 1, "one connection per pair");
    }
}

/// M2 F6: no backoff is left over. A's redial of B had grown its gap during an outage when A's list dropped B; after
/// the path returns, A takes B back and dials at once, not at the old redial's next gap.
#[test]
fn a_key_back_on_the_list_after_a_redial_carries_no_backoff_over() {
    let (mut net, a, b) = members_with(redialling(60_000));
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    run_admitting(&mut net, a, b, 300);
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    net.run(6_000);
    assert_eq!(redialling_events(&net.nodes[a]), 1, "A's redial of B is running: {:?}", net.nodes[a].life);
    net.nodes[a].core.set_clock_members(vec![]);
    net.dead.clear();
    run_admitting(&mut net, a, b, 2_500);
    clear(&mut net);
    net.nodes[a].core.set_clock_members(vec![kb]);
    let back = net.now;
    let mut up_at = None;
    for _ in 0..300 {
        run_admitting(&mut net, a, b, 10);
        if up_at.is_none() && net.up(a, kb) && net.up(b, ka) {
            up_at = Some((net.now.0 - back.0) / 1_000_000);
        }
    }
    eprintln!("re-entry after a redial: both up {up_at:?} ms after A took B back");
    assert!(up_at.is_some_and(|t| t <= 500), "up {up_at:?} ms: {:?} / {:?}", net.nodes[a].life, net.nodes[b].life);
}

/// After its removal, B asks to join again with an invite's token. Removal is not a ban: A's app hears the join
/// request, as for a newcomer, and admits it; when B's new `Admit` puts it back on A's list, its join's link already
/// covers it, so nothing more is dialled and there is one connection.
fn rejoin_after_removal(net: &mut Net, a: usize, b: usize, how: &str) {
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    assert!(net.nodes[a].core.removed().any(|k| *k == kb), "{how}: B is removed");
    clear(net);
    let (now, inv) = (net.now, net.invite(a));
    net.nodes[b].core.dial(now, &inv);
    net.run(300);
    assert_eq!(join_requests(&net.nodes[a], kb), 1, "{how}: the join reaches A's app: {:?}", net.nodes[a].life);
    assert!(!refused_as_removed(&net.nodes[a], kb, true), "{how}: a join isn't refused as removed");
    run_admitting(net, a, b, 300);
    assert!(net.up(a, kb) && net.up(b, ka), "{how}: {:?} / {:?}", net.nodes[a].events, net.nodes[b].events);
    net.nodes[a].core.set_clock_members(vec![kb]);
    assert!(net.nodes[a].core.removed().next().is_none(), "{how}: back on the list");
    run_admitting(net, a, b, 500);
    for i in [a, b] {
        assert_eq!(net.nodes[i].core.peers().len(), 1, "{how}: one connection per pair");
    }
    net.nodes[b].core.send(ka, Lane::Action, Bytes::from_static(b"back"));
    net.run(200);
    assert!(net.nodes[a].got.iter().any(|r| r.from == kb && r.bytes == Bytes::from_static(b"back")), "{how}");
}

/// M2 F6: rejoining after a kick. A's list drops B while linked (B sees "removed"), then B joins again by invite.
#[test]
fn a_kicked_key_can_rejoin_by_invite() {
    let (mut net, a, b) = members_with(redialling(60_000));
    let ka = net.nodes[a].key;
    run_admitting(&mut net, a, b, 300);
    net.nodes[a].core.set_clock_members(vec![]);
    run_admitting(&mut net, a, b, 300);
    assert!(refused_as_removed(&net.nodes[b], ka, false), "{:?}", net.nodes[b].life);
    rejoin_after_removal(&mut net, a, b, "after a kick");
}

/// M2 F6: rejoining after a `Leave`. B leaves (its links close with `Left`), and its `Leave` then takes it off A's
/// list; later B joins again by invite.
#[test]
fn a_key_that_left_can_rejoin_by_invite() {
    let (mut net, a, b) = members_with(redialling(60_000));
    let kb = net.nodes[b].key;
    run_admitting(&mut net, a, b, 300);
    let now = net.now;
    net.nodes[b].core.close_all(now);
    net.run(200);
    assert!(lost(&net.nodes[a], kb), "{:?}", net.nodes[a].life);
    net.nodes[a].core.set_clock_members(vec![]);
    net.run(200);
    assert!(!refused_as_removed(&net.nodes[a], kb, true), "no link was left to close");
    rejoin_after_removal(&mut net, a, b, "after a Leave");
}

/// A player who left is never told "removed" (@coordinator-opus' ruling): B leaves and at once dials A again with an
/// invite, and B's `Leave` takes it off A's list while that join is still waiting for A's app. The join's connection
/// stays open, no side records a removal, and A's app admits B as a newcomer. Once a welcome has passed, the
/// connection is B's session link: a later removal (a kick after the rejoin) closes it with code 9 (@engine-architect's
/// condition).
#[test]
fn a_join_under_way_when_its_key_leaves_the_list_is_left_to_the_join_rule_and_a_welcomed_one_is_not() {
    let (mut net, a, b) = members_with(redialling(60_000));
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    run_admitting(&mut net, a, b, 300);
    let now = net.now;
    net.nodes[b].core.close_all(now);
    net.run(200);
    assert!(lost(&net.nodes[a], kb), "{:?}", net.nodes[a].life);
    clear(&mut net);
    // B dials again at once; A's list still holds B, and A's app hasn't answered the join yet.
    let (now, inv) = (net.now, net.invite(a));
    net.nodes[b].core.dial(now, &inv);
    net.run(300);
    assert_eq!(join_requests(&net.nodes[a], kb), 1, "the join reaches A's app: {:?}", net.nodes[a].life);
    // B's Leave folds in at A: B leaves A's list while its join waits.
    net.nodes[a].core.set_clock_members(vec![]);
    assert!(net.nodes[a].core.removed().any(|k| *k == kb), "B is removed");
    net.run(100);
    assert!(
        !refused_as_removed(&net.nodes[a], kb, true),
        "A didn't close the join as removed: {:?}",
        net.nodes[a].life
    );
    assert!(!refused_as_removed(&net.nodes[b], ka, false), "B is never told removed: {:?}", net.nodes[b].life);
    // A's app admits B as a newcomer, and B's new Admit puts it back on A's list.
    run_admitting(&mut net, a, b, 300);
    assert!(net.up(a, kb) && net.up(b, ka), "{:?} / {:?}", net.nodes[a].life, net.nodes[b].life);
    net.nodes[a].core.set_clock_members(vec![kb]);
    run_admitting(&mut net, a, b, 300);
    for i in [a, b] {
        assert_eq!(net.nodes[i].core.peers().len(), 1, "one connection per pair");
    }
    assert!(!refused_as_removed(&net.nodes[b], ka, false), "{:?}", net.nodes[b].life);
    // The welcomed connection is B's session link now: a kick closes it, with the reason B can show.
    clear(&mut net);
    net.nodes[a].core.set_clock_members(vec![]);
    run_admitting(&mut net, a, b, 300);
    assert!(refused_as_removed(&net.nodes[a], kb, true), "{:?}", net.nodes[a].life);
    assert!(refused_as_removed(&net.nodes[b], ka, false), "B can show why: {:?}", net.nodes[b].life);
    assert!(net.nodes[b].events.contains(&NetEvent::LinkDown { peer: ka }), "{:?}", net.nodes[b].events);
}

/// @neon-reviewer's Medium: the same race one packet earlier. A accepted B's new connection and knows B's key from
/// TLS, but B's hello (with its token) hasn't arrived when B's `Leave` takes it off A's list. The connection is spared
/// until the hello says what it asks: a join goes to the join rule and is admitted, and a session handshake (no token,
/// as a removed key's stale redial) is refused as removed at the hello.
#[test]
fn a_connection_whose_hello_has_not_come_is_spared_until_it_says_what_it_asks() {
    for join in [true, false] {
        let how = if join { "a join" } else { "a session dial" };
        let (mut net, a, b) = members_with(redialling(60_000));
        let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
        run_admitting(&mut net, a, b, 300);
        let now = net.now;
        net.nodes[b].core.close_all(now);
        net.run(200);
        assert!(lost(&net.nodes[a], kb), "{how}: {:?}", net.nodes[a].life);
        assert!(!net.nodes[a].core.peers().contains(&kb), "{how}: the old link is gone");
        clear(&mut net);
        let (now, addr, baddr) = (net.now, net.nodes[a].addr, net.nodes[b].addr);
        // B's 1-RTT packets to A, its hello among them, come 50 ms late, so A confirms the connection from the
        // handshake before the hello is in.
        net.late_1rtt = Some((baddr, addr, 50));
        if join {
            let inv = net.invite(a);
            net.nodes[b].core.dial(now, &inv);
        } else {
            net.nodes[b].core.dial_member(now, ka, &[addr]);
        }
        // Step until A has confirmed the connection (B's key known) and before B's hello has reached A's app.
        let mut caught = false;
        for _ in 0..500 {
            net.run(1);
            if net.nodes[a].core.peers().contains(&kb) {
                caught = join_requests(&net.nodes[a], kb) == 0 && net.nodes[a].life.is_empty();
                break;
            }
        }
        assert!(caught, "{how}: A confirmed B's connection before its hello: {:?}", net.nodes[a].life);
        net.nodes[a].core.set_clock_members(vec![]);
        net.late_1rtt = None;
        if join {
            net.run(100);
            assert!(!refused_as_removed(&net.nodes[a], kb, true), "{how}: spared: {:?}", net.nodes[a].life);
            assert!(
                !refused_as_removed(&net.nodes[b], ka, false),
                "{how}: B never told removed: {:?}",
                net.nodes[b].life
            );
            assert_eq!(join_requests(&net.nodes[a], kb), 1, "{how}: the join reaches A's app: {:?}", net.nodes[a].life);
            run_admitting(&mut net, a, b, 300);
            assert!(
                net.up(a, kb) && net.up(b, ka),
                "{how}: admitted: {:?} / {:?}",
                net.nodes[a].life,
                net.nodes[b].life
            );
        } else {
            net.run(300);
            assert!(refused_as_removed(&net.nodes[a], kb, true), "{how}: {:?}", net.nodes[a].life);
            assert!(refused_as_removed(&net.nodes[b], ka, false), "{how}: {:?}", net.nodes[b].life);
            assert_eq!(join_requests(&net.nodes[a], kb), 0, "{how}: {:?}", net.nodes[a].events);
        }
    }
}

/// What a Core on a mux takes, without the mux (the guard needs only the session's own tag).
fn mux_ids(tag: [u8; 4]) -> pe_net::mux::MuxIds {
    pe_net::mux::MuxIds::standalone(tag, pe_net_crypto::random::os()).unwrap()
}

/// (One endpoint, E2d; @engine-architect) A dial that reaches a session on a mux while it meant another (a bug or a
/// spoofed tag: here B means A's other session) is refused at the hello with `Session`, naming both tags, before any
/// other guard and before the app hears of it; never admitted.
#[test]
fn a_dial_that_meant_another_session_is_refused_at_the_hello() {
    let mut net = Net::new();
    let a = net.add_with(1, "10.0.0.1:4433", true, "pe 0.1", |c: &mut Config| c.mux = Some(mux_ids([2, 2, 2, 2])));
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let ka = net.nodes[a].key;
    net.nodes[b].core.note_tag(ka, [1, 1, 1, 1]);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(200);
    let r = refused(&net.nodes[a]).expect("A refuses it");
    assert_eq!(r.code, CloseCode::Session);
    assert!(r.detail.contains("02020202") && r.detail.contains("01010101"), "{}", r.detail);
    assert_eq!(refused(&net.nodes[b]).map(|r| r.code), Some(CloseCode::Session), "and B is told");
    assert!(!net.nodes[a].events.iter().any(|e| matches!(e, NetEvent::JoinRequest { .. })), "no join request");
    // The same dial meaning A's session gets through.
    let mut net = Net::new();
    let a = net.add_with(1, "10.0.0.1:4433", true, "pe 0.1", |c: &mut Config| c.mux = Some(mux_ids([2, 2, 2, 2])));
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let ka = net.nodes[a].key;
    net.nodes[b].core.note_tag(ka, [2, 2, 2, 2]);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(200);
    assert!(net.nodes[a].events.iter().any(|e| matches!(e, NetEvent::JoinRequest { .. })), "meant A: asked");
}

/// (One endpoint, E2d) A welcome carries the members' tags as the welcoming session knows them, its own included:
/// the joiner learns A's tag from it, so its redials and mesh dials name A's session.
#[test]
fn a_welcome_names_the_welcoming_session_s_tag() {
    let mut net = Net::new();
    let a = net.add_with(1, "10.0.0.1:4433", true, "pe 0.1", |c: &mut Config| c.mux = Some(mux_ids([3, 3, 3, 3])));
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let ka = net.nodes[a].key;
    net.nodes[b].core.note_tag(ka, [3, 3, 3, 3]);
    let inv = net.invite(a);
    let now = net.now;
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    net.admit_all(a);
    net.run(100);
    let welcome = net.nodes[b].life.iter().find_map(|l| match l {
        Lifecycle::Welcomed { welcome, .. } => Some(welcome.clone()),
        _ => None,
    });
    let welcome = welcome.expect("B is welcomed");
    assert!(welcome.tags.contains(&(ka, [3, 3, 3, 3])), "{:?}", welcome.tags);
    assert_eq!(net.nodes[b].core.hello_of(&ka).map(|h| h.tag), Some([3, 3, 3, 3]), "A's hello says it too");
}

/// A refuses B, whose connection drains, and C's takes its place in quinn's table. When B dials again it is heard as a new
/// connection, and C's link stands: the two never meet in the duplicate contest. That contest falls either way with the
/// connections' tags, so two pairs draw twice.
#[test]
fn a_refused_peer_that_dials_again_never_contests_another_peer_s_link() {
    for (refused, other) in [(2, 3), (3, 2)] {
        let mut net = Net::new();
        let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
        let b = net.add(refused, "10.0.0.2:4433", false, "pe 0.1");
        let c = net.add(other, "10.0.0.3:4433", false, "pe 0.1");
        let (kb, kc) = (net.nodes[b].key, net.nodes[c].key);
        let asked = |net: &Net| {
            net.nodes[a]
                .events
                .iter()
                .filter(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb))
                .count()
        };
        let (inv, now) = (net.invite(a), net.now);
        net.nodes[b].core.dial(now, &inv);
        net.run(100);
        assert_eq!(asked(&net), 1, "B's first dial");
        net.nodes[a].events.clear();
        let now = net.now;
        net.nodes[a].core.refuse(now, kb, Refusal { code: CloseCode::NotAdmitted, detail: "not now".into() });
        net.run(5_000); // drained at both ends
        let now = net.now;
        net.nodes[c].core.dial(now, &inv);
        net.run(100);
        net.admit_all(a);
        net.run(300);
        assert!(net.up(a, kc), "A and C are up");
        let now = net.now;
        net.nodes[b].core.dial(now, &inv);
        net.run(300);
        assert_eq!(asked(&net), 1, "B {refused} wasn't heard again: {:?}", net.nodes[b].life);
        let down = net.nodes[c].events.iter().any(|e| matches!(e, NetEvent::LinkDown { .. }));
        assert!(!down, "C {other}'s link was closed by B's dial: {:?}", net.nodes[c].life);
    }
}

/// (@shader-lang) The same with no new dial: A refuses B once more, as a kick may, and what it does to B stays B's. C's link
/// stands, and nothing sent to B reaches C.
#[test]
fn what_is_meant_for_a_refused_peer_never_reaches_the_next_one() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, "pe 0.1");
    let b = net.add(2, "10.0.0.2:4433", false, "pe 0.1");
    let c = net.add(3, "10.0.0.3:4433", false, "pe 0.1");
    let (ka, kb, kc) = (net.nodes[a].key, net.nodes[b].key, net.nodes[c].key);
    let (inv, now) = (net.invite(a), net.now);
    let no = || Refusal { code: CloseCode::NotAdmitted, detail: "not now".into() };
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    net.nodes[a].events.clear();
    let now = net.now;
    net.nodes[a].core.refuse(now, kb, no());
    net.run(5_000); // drained at both ends
    let now = net.now;
    net.nodes[c].core.dial(now, &inv);
    net.run(100);
    net.admit_all(a);
    net.run(300);
    assert!(net.up(a, kc) && net.up(c, ka), "A and C are up");
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"for B"));
    net.run(300);
    assert!(net.nodes[c].got.is_empty(), "C got what was sent to B: {:?}", net.nodes[c].got);
    let now = net.now;
    net.nodes[a].core.refuse(now, kb, no());
    net.run(300);
    let down = net.nodes[c].events.iter().any(|e| matches!(e, NetEvent::LinkDown { .. }));
    assert!(!down, "C's link was closed by a refusal of B: {:?}", net.nodes[c].life);
}

// A player back from another game (M3 A8, 1i; transport.md 6.5): the old game's link, redial and kept messages stay the
// old game's until the session agrees that the player came back.

const OLD: [u8; 4] = [2; 4];
const NEW: [u8; 4] = [7; 4];

/// A and B, members of one session, B's game of tag [`OLD`]. `flip`: the keys the other way round, so B's is the lower one
/// in one case and A's in the other.
fn with_an_old_game(flip: bool) -> (Net, usize, usize) {
    let mut net = Net::new();
    let (x, y) = if flip { (2, 1) } else { (1, 2) };
    let a = net.add_with(x, "10.0.0.1:4433", true, "pe 0.1", redialling(60_000));
    let b = net.add_with(y, "10.0.0.2:4433", false, "pe 0.1", |c| {
        redialling(60_000)(c);
        c.hello.tag = OLD;
    });
    let (inv, now) = (net.invite(a), net.now);
    net.nodes[b].core.dial(now, &inv);
    net.run(100);
    net.admit_all(a);
    net.run(100);
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    assert!(net.up(a, kb) && net.up(b, ka));
    net.nodes[b].core.set_member(true);
    net.nodes[a].core.set_clock_members(vec![kb]);
    net.nodes[b].core.set_clock_members(vec![ka]);
    (net, a, b)
}

/// B's new game: the same key, elsewhere, of tag [`NEW`].
fn new_game(net: &mut Net, flip: bool, member: bool) -> usize {
    net.add_with(if flip { 1 } else { 2 }, "192.0.2.22:4433", member, "pe 0.1", |c| c.hello.tag = NEW)
}

/// Node `i` is cut off: what is sent to it is lost, and what it sends never arrives (hours late), while another node at
/// another address still gets through to the rest.
fn cut_off(net: &mut Net, i: usize) {
    let gone = net.nodes[i].addr;
    net.dead = vec![gone];
    net.extra = Some(Box::new(move |_, from, _, _| if from == gone { 10_000_000 } else { 0 }));
}

/// What `i` was asked by `peer`, by game, since the last call.
fn asked(net: &mut Net, i: usize, peer: PeerId) -> Vec<PeerGame> {
    let game = |e: &NetEvent| match e {
        NetEvent::JoinRequest { peer: p, game, .. } if *p == peer => Some(*game),
        _ => None,
    };
    let out = net.nodes[i].events.iter().filter_map(game).collect();
    net.nodes[i].events.retain(|e| game(e).is_none());
    out
}

fn dial(net: &mut Net, from: usize, to: usize) {
    let (inv, now) = (net.invite(to), net.now);
    net.nodes[from].core.dial(now, &inv);
}

fn welcome() -> Welcome {
    Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: b"agree".to_vec() }
}

/// (@shader-lang's 1) The new game dials while the old one's link still stands, once with each side holding the lower key.
/// It waits for the app's decision beside that link, which goes on, and neither is a duplicate of the other. Admitted, it
/// takes the link's place, which goes down first. Red with the contest at the handshake: in one case the new game is
/// turned away as a duplicate, in the other the old link goes without a word.
#[test]
fn a_new_game_waits_beside_the_old_one_s_link_and_takes_its_place_once_admitted() {
    for flip in [false, true] {
        let (mut net, a, b) = with_an_old_game(flip);
        let kb = net.nodes[b].key;
        net.nodes[a].events.clear();
        let b2 = new_game(&mut net, flip, false);
        dial(&mut net, b2, a);
        net.run(300);
        assert_eq!(asked(&mut net, a, kb), [PeerGame::Other], "flip {flip}");
        assert!(refused(&net.nodes[b2]).is_none(), "flip {flip}: turned away: {:?}", net.nodes[b2].life);
        assert!(!net.nodes[a].events.contains(&NetEvent::LinkDown { peer: kb }), "flip {flip}: the old link stands");
        net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"to the old game"));
        net.run(100);
        assert!(net.nodes[b].got.iter().any(|r| r.bytes == Bytes::from_static(b"to the old game")), "flip {flip}");
        let now = net.now;
        net.nodes[a].core.admit(now, kb, &welcome());
        net.nodes[a].core.adopt_game(now, kb, Some(NEW));
        net.run(300);
        let links: Vec<_> = (net.nodes[a].events.iter())
            .filter(|e| matches!(e, NetEvent::LinkUp { .. } | NetEvent::LinkDown { .. }))
            .collect();
        assert_eq!(links, [&NetEvent::LinkDown { peer: kb }, &NetEvent::LinkUp { peer: kb }], "flip {flip}");
        net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"to the new game"));
        net.run(100);
        assert!(net.nodes[b2].got.iter().any(|r| r.bytes == Bytes::from_static(b"to the new game")), "flip {flip}");
        assert_eq!(net.nodes[b2].got.len(), 1, "flip {flip}: nothing of the old game's");
    }
}

/// (@shader-lang's 2) Refused twice, the new game is another game both times: a hello that wasn't taken changes nothing. The
/// old link dies meanwhile, and its redial still means the old game, which it reaches when that is back. Red with the tag
/// taken from every hello: the second try reads as a reconnect, and the redial is refused by the old game.
#[test]
fn a_refused_new_game_stays_another_game_and_the_redial_means_the_old_one() {
    let (mut net, a, b) = with_an_old_game(false);
    let kb = net.nodes[b].key;
    let b2 = new_game(&mut net, false, false);
    cut_off(&mut net, b);
    for _ in 0..2 {
        dial(&mut net, b2, a);
        net.run(300);
        assert_eq!(asked(&mut net, a, kb), [PeerGame::Other]);
        let (now, no) = (net.now, Refusal { code: CloseCode::NotAdmitted, detail: "not now".into() });
        net.nodes[a].core.refuse(now, kb, no);
        net.run(300);
    }
    net.run(4_000);
    assert!(net.nodes[a].events.contains(&NetEvent::LinkDown { peer: kb }), "the old link closed at T_idle");
    net.nodes[a].events.clear();
    net.dead.clear();
    net.extra = None;
    run_admitting(&mut net, a, b, 5_000);
    assert!(net.up(a, kb), "the old game is back: {:?}", net.nodes[a].life);
}

/// (@shader-lang's 3) A new game admitted for its join loses its link before the session agrees that it came back: its next
/// try is another game's still, not a reconnect of a member's. After the adoption it is the member's game.
#[test]
fn a_new_game_that_drops_before_it_is_adopted_is_another_game_again() {
    let (mut net, a, b) = with_an_old_game(false);
    let kb = net.nodes[b].key;
    let b2 = new_game(&mut net, false, false);
    for adopted in [false, true] {
        dial(&mut net, b2, a);
        net.run(300);
        assert_eq!(asked(&mut net, a, kb), [PeerGame::Other], "adopted {adopted}");
        let now = net.now;
        net.nodes[a].core.admit(now, kb, &welcome());
        net.run(300);
        if adopted {
            let now = net.now;
            net.nodes[a].core.adopt_game(now, kb, Some(NEW));
        }
        let now = net.now;
        net.nodes[b2].core.close_all(now);
        net.run(300);
    }
    dial(&mut net, b2, a);
    net.run(300);
    assert_eq!(asked(&mut net, a, kb), [PeerGame::Same], "its own now");
}

/// (@shader-lang's 4) What is kept for the old game, or sent while the new one waits, never reaches the new one. Red with
/// what is kept moved to the next connection before its hello is read.
#[test]
fn a_new_game_gets_nothing_that_was_kept_for_the_old_one() {
    let (mut net, a, b) = with_an_old_game(false);
    let kb = net.nodes[b].key;
    cut_off(&mut net, b);
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"owed"));
    net.run(4_000);
    assert!(net.nodes[a].events.contains(&NetEvent::LinkDown { peer: kb }), "redialling");
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"while down"));
    let b2 = new_game(&mut net, false, false);
    dial(&mut net, b2, a);
    for _ in 0..30 {
        net.run(10);
        net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"while it waits"));
    }
    assert_eq!(asked(&mut net, a, kb), [PeerGame::Other]);
    let (now, dropped) = (net.now, net.nodes[a].core.no_link_drops());
    net.nodes[a].core.adopt_game(now, kb, Some(NEW));
    net.nodes[a].core.admit(now, kb, &welcome());
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"yours"));
    net.run(300);
    let got: Vec<&Bytes> = net.nodes[b2].got.iter().map(|r| &r.bytes).collect();
    assert_eq!(got, [&Bytes::from_static(b"yours")]);
    assert!(net.nodes[a].core.no_link_drops() >= dropped + 32, "counted dropped");
}

/// (@shader-lang's 5) The same game back after a dropped link still gets what was kept for it, in order, ahead of what is
/// sent from then on, also while its hello is awaited.
#[test]
fn the_same_game_back_gets_what_was_kept_for_it_first_and_in_order() {
    let (mut net, a, b) = with_an_old_game(false);
    let kb = net.nodes[b].key;
    net.dead = vec![net.nodes[a].addr, net.nodes[b].addr];
    net.run(1_000);
    let mut n = 0u32;
    let mut send = |net: &mut Net| {
        net.nodes[a].core.send(kb, Lane::Action, Bytes::from(n.to_le_bytes().to_vec()));
        n += 1;
    };
    for _ in 0..50 {
        send(&mut net);
    }
    net.run(4_000);
    net.dead.clear();
    for _ in 0..400 {
        send(&mut net);
        run_admitting(&mut net, a, b, 10);
    }
    net.run(500);
    let mut got: Vec<u32> = (net.nodes[b].got.iter())
        .filter(|r| r.lane == Lane::Action)
        .map(|r| u32::from_le_bytes(r.bytes[..].try_into().expect("four bytes")))
        .collect();
    // One it had already got when the link went, its acknowledgement lost, comes again (transport.md 6.2).
    let mut seen = std::collections::BTreeSet::new();
    got.retain(|n| seen.insert(*n));
    assert_eq!(got, (0..450).collect::<Vec<u32>>());
}

/// (@shader-lang's 6) C is introduced to B's new game while its link to the old one still stands: it dials nothing then,
/// and dials the new game once the session adopts it, though no record comes again. Red with the record dropped.
#[test]
fn an_introduction_of_a_new_game_is_kept_until_it_is_adopted() {
    let (mut net, a, b) = with_an_old_game(false);
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let c = net.add(3, "10.0.0.3:4433", true, "pe 0.1");
    let kc = net.nodes[c].key;
    dial(&mut net, c, a);
    net.nodes[b].core.note_tag(kc, [0; 4]);
    let run = |net: &mut Net, ms: u32| {
        for _ in 0..ms / 10 {
            net.run(10);
            [a, b, c].iter().for_each(|i| net.admit_all(*i));
        }
    };
    run(&mut net, 1_000);
    assert!(net.up(c, kb), "C met B's old game: {:?}", net.nodes[c].life);
    net.nodes[c].core.set_clock_members(vec![ka, kb]);
    let b2 = new_game(&mut net, false, true);
    let at = [net.nodes[b2].addr];
    net.nodes[a].core.testing_send_record(&kc, tagged(kb, NEW, &at));
    run(&mut net, 1_000);
    assert!(asked(&mut net, b2, kc).is_empty(), "dialled before the session agreed");
    let now = net.now;
    net.nodes[c].core.adopt_game(now, kb, Some(NEW));
    net.run(300);
    assert_eq!(asked(&mut net, b2, kc).len(), 1, "C never dialled the new game: {:?}", net.nodes[c].life);
}

/// (@ticket:primordial-engine/two-players-never-get-their-direct-link-back-whe) C, out of touch while B left and was let in
/// again, is introduced to B's new game and learns of the leaving and the admission one by one: B's key goes off its list
/// and back on. C dials the new game then, by its tag and where it was introduced, whether the introduction came before
/// the leaving (red before: it went with the leaving, and C dialled the old game, which nothing answers) or after it
/// (red before: C knew the tag, but dialled B's old address). Without one it dials B's last address, as ever.
#[test]
fn a_player_let_in_again_is_dialled_at_the_game_it_was_introduced_with() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Introduced {
        Before,
        After,
        Never,
    }
    for when in [Introduced::Before, Introduced::After, Introduced::Never] {
        let (mut net, a, b) = with_an_old_game(false);
        let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
        let c = net.add(3, "10.0.0.3:4433", true, "pe 0.1");
        let kc = net.nodes[c].key;
        dial(&mut net, c, a);
        net.nodes[b].core.note_tag(kc, [0; 4]);
        for _ in 0..100 {
            net.run(10);
            [a, b, c].iter().for_each(|i| net.admit_all(*i));
        }
        assert!(net.up(c, kb), "C met B's old game: {:?}", net.nodes[c].life);
        net.nodes[c].core.set_clock_members(vec![ka, kb]);
        let b2 = new_game(&mut net, false, true);
        let at = [net.nodes[b2].addr];
        if when != Introduced::Never {
            net.dead = vec![net.nodes[b].addr]; // the old game has ended
        }
        for step in [Introduced::Before, Introduced::After] {
            if when == step {
                net.nodes[a].core.testing_send_record(&kc, tagged(kb, NEW, &at));
            }
            net.run(300);
            for i in [b, b2] {
                assert!(asked(&mut net, i, kc).is_empty(), "{when:?}: dialled before B was let in again");
            }
            net.nodes[c].core.set_clock_members(vec![ka]);
        }
        net.nodes[c].core.set_clock_members(vec![ka, kb]);
        net.run(300);
        let (old, new) = (asked(&mut net, b, kc).len(), asked(&mut net, b2, kc).len());
        let expected = if when == Introduced::Never { (1, 0) } else { (0, 1) };
        assert_eq!((old, new), expected, "{when:?}: {:?}", net.nodes[c].life);
    }
}

/// (@shader-lang) The same with a dial held beside the player's old link, which the app refuses or leaves without an
/// answer until `T_welcome` closes it: its connection drains, C's takes its place in quinn's table, and the new game's
/// next dial is heard while C's link stands, whichever has the lower key. Red, for the one left without an answer, with
/// its entry beside the old link kept: the second dial meets C's link in the contest.
#[test]
fn a_new_game_let_go_undecided_never_contests_another_peer_s_link() {
    for (flip, other, refused) in
        [(false, 0, true), (false, 0, false), (false, 9, false), (true, 0, false), (true, 9, false)]
    {
        let case = format!("flip {flip}, C {other}, refused {refused}");
        let (mut net, a, b) = with_an_old_game(flip);
        let kb = net.nodes[b].key;
        let b2 = new_game(&mut net, flip, false);
        dial(&mut net, b2, a);
        net.run(300);
        assert_eq!(asked(&mut net, a, kb), [PeerGame::Other], "{case}");
        if refused {
            let (now, no) = (net.now, Refusal { code: CloseCode::NotAdmitted, detail: "not now".into() });
            net.nodes[a].core.refuse(now, kb, no);
        } else {
            net.run(11_000); // past T_welcome
            assert!(net.nodes[a].life.iter().any(|l| matches!(l, Lifecycle::Refused { by_me: true, .. })), "{case}");
        }
        net.run(5_000); // drained at both ends
        let c = net.add(other, "10.0.0.3:4433", false, "pe 0.1");
        let kc = net.nodes[c].key;
        dial(&mut net, c, a);
        net.run(100);
        net.admit_all(a);
        net.run(300);
        assert!(net.up(a, kc), "{case}: A and C are up");
        dial(&mut net, b2, a);
        net.run(300);
        assert_eq!(asked(&mut net, a, kb), [PeerGame::Other], "{case}: B wasn't heard again");
        let down = net.nodes[c].events.iter().any(|e| matches!(e, NetEvent::LinkDown { .. }));
        assert!(!down && net.up(a, kc), "{case}: C's link was closed: {:?}", net.nodes[c].life);
        assert!(net.up(a, kb), "{case}: the old game's link stands");
    }
}
