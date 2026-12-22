//! The browse connection (transport.md 6.9; domain browser M2, Q6) between in-memory Cores: offered only while
//! browsable, never a peer, one request at a time with its bounds both ways, its limits, and the browse gate (4.4).

use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use pe_net::browse::{self, Ask, Body, Entry, Limits, Refused, Reply, Request};
use pe_net::core::{BrowseEvent, Config, Core, Lifecycle, SERVED};
use pe_net::lifecycle::{Hello, Welcome};
use pe_net_crypto::identity::{Identity, Invite};
use pe_net_crypto::status::Visibility;
use pe_seams::{HostTime, Lane, NetEvent, PeerId, Received, Transport};

fn hello() -> Hello {
    Hello {
        protocol: 1,
        build: b"pe 0.2".to_vec(),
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

struct Node {
    core: Core,
    addr: SocketAddr,
    key: PeerId,
    got: Vec<Received>,
    events: Vec<NetEvent>,
    life: Vec<Lifecycle>,
}

struct Net {
    nodes: Vec<Node>,
    now: HostTime,
    delay_ms: i64,
    flight: Vec<(HostTime, SocketAddr, SocketAddr, Vec<u8>)>,
    /// Addresses whose packets, both ways, are lost.
    dark: Vec<SocketAddr>,
    /// (Slice 4) One address's uplink: everything it sends, to anyone, leaves through one serialising queue at
    /// `bytes_per_s` (IP bytes: the UDP payload and 28), dropping past `queue_bytes`.
    uplink: Option<Uplink>,
    /// (Slice 4) Random one-way jitter, up to this many ms either way, on packets between two addresses, and the
    /// generator's state (deterministic).
    jitter: Option<(SocketAddr, SocketAddr, i64)>,
    rng: u64,
    /// (Slice 4) A lasting rise in one-way delay, this many ms, on packets between two addresses, with no queue (a
    /// VPN path moving to a relay).
    extra: Option<(SocketAddr, SocketAddr, i64)>,
}

/// A shared uplink with a drop-tail queue: when each packet not yet gone finishes leaving, and its wire size.
struct Uplink {
    from: SocketAddr,
    bytes_per_s: u64,
    queue_bytes: usize,
    queue: std::collections::VecDeque<(HostTime, usize)>,
    dropped: usize,
    /// Wire bytes sent, by destination.
    sent: std::collections::HashMap<SocketAddr, usize>,
}

impl Uplink {
    fn new(from: SocketAddr, bytes_per_s: u64, queue_bytes: usize) -> Self {
        Self { from, bytes_per_s, queue_bytes, queue: Default::default(), dropped: 0, sent: Default::default() }
    }

    /// When a packet of `len` UDP bytes offered at `now` has left; `None` if the queue is full.
    fn depart(&mut self, now: HostTime, to: SocketAddr, len: usize) -> Option<HostTime> {
        let wire = len + 28;
        while self.queue.front().is_some_and(|(t, _)| *t <= now) {
            self.queue.pop_front();
        }
        if self.queue.iter().map(|(_, b)| b).sum::<usize>() + wire > self.queue_bytes {
            self.dropped += 1;
            return None;
        }
        let start = self.queue.back().map_or(now, |(t, _)| HostTime::max(*t, now));
        let done = start.plus_nanos((wire as u64 * 1_000_000_000).div_ceil(self.bytes_per_s) as i64);
        self.queue.push_back((done, wire));
        *self.sent.entry(to).or_default() += wire;
        Some(done)
    }
}

impl Net {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            now: HostTime(1_000_000_000),
            delay_ms: 10,
            flight: Vec::new(),
            dark: Vec::new(),
            uplink: None,
            jitter: None,
            rng: 0x9e37_79b9_7f4a_7c15,
            extra: None,
        }
    }

    fn add(&mut self, seed: u8, addr: &str, member: bool, limits: Limits) -> usize {
        let id = Identity::from_seed(&[seed; 32]);
        let key = pe_seams::MemberKey(id.public());
        let mut cfg = Config::new(hello(), member);
        cfg.browse = limits;
        let core = Core::new(cfg, id, [seed; 32]).unwrap();
        let addr = addr.parse().unwrap();
        self.nodes.push(Node { core, addr, key, got: Vec::new(), events: Vec::new(), life: Vec::new() });
        self.nodes.len() - 1
    }

    fn run(&mut self, ms: u32) {
        for _ in 0..ms {
            let now = self.now;
            for n in &mut self.nodes {
                if n.core.poll_timeout().is_some_and(|t| t <= now) {
                    n.core.handle_timeout(now);
                }
            }
            let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.flight).into_iter().partition(|f| f.0 <= now);
            self.flight = later;
            for (_, from, to, bytes) in due {
                if let Some(j) = self.nodes.iter().position(|n| n.addr == to) {
                    self.nodes[j].core.handle_datagram(now, from, &bytes);
                }
            }
            let arrive = now.plus_nanos(self.delay_ms * 1_000_000);
            for i in 0..self.nodes.len() {
                let from = self.nodes[i].addr;
                while let Some(tx) = self.nodes[i].core.poll_transmit() {
                    if !self.dark.contains(&from) && !self.dark.contains(&tx.to) {
                        let mut at = arrive;
                        if let Some((x, y, j)) = self.jitter
                            && ((from == x && tx.to == y) || (from == y && tx.to == x))
                        {
                            self.rng ^= self.rng << 13;
                            self.rng ^= self.rng >> 7;
                            self.rng ^= self.rng << 17;
                            let off = (self.rng % (2 * j as u64 + 1)) as i64 - j;
                            at = at.plus_nanos(off * 1_000_000);
                        }
                        if let Some(u) = self.uplink.as_mut().filter(|u| u.from == from) {
                            match u.depart(now, tx.to, tx.bytes.len()) {
                                Some(done) => at = HostTime::max(at, done.plus_nanos(self.delay_ms * 1_000_000)),
                                None => continue,
                            }
                        }
                        if let Some((x, y, ms)) = self.extra
                            && ((from == x && tx.to == y) || (from == y && tx.to == x))
                        {
                            at = at.plus_nanos(ms * 1_000_000);
                        }
                        self.flight.push((at, from, tx.to, tx.bytes));
                    }
                }
            }
            for n in &mut self.nodes {
                while let Some(r) = n.core.poll() {
                    n.got.push(r);
                }
                n.events.extend(n.core.events());
                while let Some(l) = n.core.poll_lifecycle() {
                    n.life.push(l);
                }
            }
            self.now = self.now.plus_nanos(1_000_000);
        }
    }

    /// B joins member A from A's invite.
    fn join(&mut self, a: usize, b: usize) {
        let inv = Invite {
            tag: [0; 4],
            id: [5; 8],
            key: self.nodes[a].key.0,
            expiry_unix_s: u64::MAX,
            addrs: vec![self.nodes[a].addr],
            pin: None,
        };
        let now = self.now;
        self.nodes[b].core.dial(now, &inv);
        self.run(100);
        let reqs: Vec<PeerId> = self.nodes[a]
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
            self.nodes[a].core.admit(now, p, &w);
        }
        self.run(200);
        let kb = self.nodes[b].key;
        assert!(self.nodes[a].events.contains(&NetEvent::LinkUp { peer: kb }), "the member link is up");
    }

    /// Browsable on or off; on, with a card at the network level Anyone (the app sets the card while browsable).
    fn set_browsable(&mut self, i: usize, on: bool) {
        let now = self.now;
        if on {
            self.set_level(i, Some(Visibility::Internet));
        }
        self.nodes[i].core.set_browsable(now, on);
    }

    /// The status card's network level, or no card.
    fn set_level(&mut self, i: usize, level: Option<Visibility>) {
        assert!(self.nodes[i].core.set_status(level.map(|v| (vec![1; 16], v))));
    }

    /// (Private) A node on a mux (a standalone one: its ids routed by nothing), as every pe-app session is: it takes
    /// the machine-wide ask on the reserved tag.
    fn add_on_mux(&mut self, seed: u8, addr: &str, limits: Limits) -> usize {
        let i = self.add(seed, addr, true, limits);
        let id = Identity::from_seed(&[seed; 32]);
        let mut cfg = Config::new(hello(), true);
        cfg.browse = limits;
        cfg.mux = Some(pe_net::mux::MuxIds::standalone([seed, 1, 2, 3], pe_net_crypto::random::os()).unwrap());
        self.nodes[i].core = Core::new(cfg, id, [seed; 32]).unwrap();
        i
    }

    /// (Private) Client `c` dials the machine-wide ask `conn` to `s`, pinning `s`'s key.
    fn dial_here(&mut self, c: usize, conn: u64, s: usize) {
        let (now, addr, pin) = (self.now, self.nodes[s].addr, self.nodes[s].key);
        assert!(self.nodes[c].core.dial_here(now, conn, addr, pin));
    }

    /// Client `c` dials a browse connection `conn` to `s`, pinning `s`'s key.
    fn dial(&mut self, c: usize, conn: u64, s: usize) {
        let (now, addr, pin) = (self.now, self.nodes[s].addr, self.nodes[s].key);
        assert!(self.nodes[c].core.dial_browse(now, conn, addr, pin, None));
    }

    fn ask(&mut self, c: usize, conn: u64, id: u32, ask: Ask) -> bool {
        let now = self.now;
        self.nodes[c].core.browse_ask(now, conn, &Request { build: b"pe 0.2".to_vec(), line: [9; 32], id, ask })
    }

    fn answer(&mut self, s: usize, conn: u64, reply: Reply) -> bool {
        let now = self.now;
        self.nodes[s].core.browse_answer(now, conn, reply)
    }

    /// The browse events node `i` raised, taken.
    fn browse(&mut self, i: usize) -> Vec<BrowseEvent> {
        let mut out = Vec::new();
        self.nodes[i].life.retain(|l| match l {
            Lifecycle::Browse(e) => {
                out.push(e.clone());
                false
            }
            _ => true,
        });
        out
    }

    /// The requests node `i` was asked: (conn, key, request).
    fn requests(&mut self, i: usize) -> Vec<(u64, PeerId, Request)> {
        self.browse(i)
            .into_iter()
            .filter_map(|e| match e {
                BrowseEvent::Request { conn, key, request, .. } => Some((conn, key, request)),
                _ => None,
            })
            .collect()
    }
}

/// A row's action on a client's browse connection.
type Act = Box<dyn Fn(&mut Net, usize, u64)>;

fn opened(evs: &[BrowseEvent], conn: u64) -> bool {
    evs.contains(&BrowseEvent::Open { conn })
}

fn closed(evs: &[BrowseEvent], conn: u64) -> Option<String> {
    evs.iter().find_map(|e| match e {
        BrowseEvent::Closed { conn: c, why } if *c == conn => Some(why.clone()),
        _ => None,
    })
}

fn reply(evs: &[BrowseEvent], conn: u64) -> Option<Reply> {
    evs.iter().find_map(|e| match e {
        BrowseEvent::Reply { conn: c, reply } if *c == conn => Some(reply.clone()),
        _ => None,
    })
}

fn list(id: u32) -> Reply {
    let e = |i: u128| Entry {
        id: i,
        name: format!("Lamp {i}"),
        at_cm: [100, -50],
        glyph: 2,
        protected: i == 2,
        placeable: true,
        files: false,
    };
    Reply { id, body: Body::List { label: "Sam's home".into(), roots: (1..=3).map(e).collect() } }
}

/// A member (A), a joined player (B), and a stranger (C) at another address.
fn three() -> (Net, usize, usize, usize) {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, Limits::default());
    let b = net.add(2, "10.0.0.2:4433", false, Limits::default());
    let c = net.add(3, "10.0.0.3:4433", false, Limits::default());
    net.join(a, b);
    (net, a, b, c)
}

/// While browsable, a stranger dials the member's own socket with the browse ALPN, lists and copies, and is never a
/// peer: no join request, no link, no lane traffic, and the member link carries on (fable's condition 2's other
/// half is the next row).
#[test]
fn a_browsable_member_lists_and_copies_and_the_browser_is_never_a_peer() {
    let (mut net, a, b, c) = three();
    net.set_browsable(a, true);
    net.dial(c, 1, a);
    net.run(100);
    assert!(opened(&net.browse(c), 1), "the browse connection is up");
    assert_eq!(net.nodes[a].core.browse_open(), 1);
    assert!(net.ask(c, 1, 7, Ask::List));
    assert!(!net.ask(c, 1, 8, Ask::List), "one request at a time");
    net.run(50);
    let reqs = net.requests(a);
    assert_eq!(reqs.len(), 1, "{reqs:?}");
    let (conn, key, req) = reqs[0].clone();
    assert!(conn & SERVED != 0);
    assert_eq!((key, req.ask, req.id, req.line), (net.nodes[c].key, Ask::List, 7, [9; 32]), "the requester's TLS key");
    assert!(net.answer(a, conn, list(7)));
    assert!(!net.answer(a, conn, list(7)), "answered once");
    net.run(50);
    assert_eq!(reply(&net.browse(c), 1), Some(list(7)));
    // A copy: 300 KiB, more than one chunk of the gate.
    assert!(net.ask(c, 1, 8, Ask::Object(2)));
    net.run(50);
    let (conn, _, req) = net.requests(a)[0].clone();
    assert_eq!(req.ask, Ask::Object(2));
    let copy = Bytes::from((0..300 * 1024).map(|i| i as u8).collect::<Vec<_>>());
    assert!(net.answer(a, conn, Reply { id: 8, body: Body::Object(copy.clone()) }));
    // Under the gate's cap (a quarter of the member link's rate, at least `RATE_MIN`) and the browse's own rate,
    // which slow-starts from 8 KiB/s: within 4.5 s beside an idle member link (@engine-architect's bar, 4 s, and his
    // allowance of 4.5 s rather than reshaping again; measured 4.2 s).
    let mut ms = 0;
    let got = loop {
        net.run(100);
        ms += 100;
        if let Some(r) = reply(&net.browse(c), 1) {
            break r;
        }
        assert!(ms < 10_000, "never arrived");
    };
    eprintln!("300 KiB copy beside a member link: {ms} ms");
    assert!(ms <= 4_500, "the first copy took {ms} ms");
    assert_eq!(got, Reply { id: 8, body: Body::Object(copy) });
    // Never a peer, either side.
    let kc = net.nodes[c].key;
    assert!(!net.nodes[a].core.peers().contains(&kc));
    assert!(net.nodes[a].events.iter().all(|e| !matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kc)));
    assert!(net.nodes[c].core.peers().is_empty() && net.nodes[c].events.is_empty());
    assert!(net.nodes[a].life.is_empty(), "nothing but browse news: {:?}", net.nodes[a].life);
    // The member link still carries.
    let kb = net.nodes[b].key;
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"still here"));
    net.run(50);
    assert!(net.nodes[b].got.iter().any(|r| r.bytes == Bytes::from_static(b"still here")));
}

/// (Private, transport.md 6.10) The machine-wide ask: a connection naming the reserved tag, with the proof that its
/// dialler knows the machine's key, reaches a session on a mux with `pe-here/1` alone, whether or not its domain is
/// browsable. It is never a peer and carries one ask (the app hears the requester's TLS key and answers with cards):
/// acknowledged, the server closes it (@engine-architect's M1 and M2), so a second ask on it is never answered, and two
/// asks back to back from one address both are. Anything but `Ask::Here` on it is answered `Unavailable` by the Core,
/// unheard. A dial proving another key gets no handshake (@design-reviewer's M1). A browse naming the reserved tag isn't
/// offered the browse ALPN, a browse connection's `Ask::Here` is `Unavailable`, and a Core on a socket of its own (no
/// mux) offers no ask.
#[test]
fn the_machine_wide_ask_is_taken_on_the_reserved_tag_alone() {
    let mut net = Net::new();
    let a = net.add_on_mux(1, "10.0.0.1:4433", Limits::default());
    let plain = net.add(2, "10.0.0.2:4433", true, Limits::default());
    let c = net.add(3, "10.0.0.3:4433", false, Limits::default());
    let here = |id| Request { build: b"pe 0.2".to_vec(), line: [0; 32], id, ask: Ask::Here };
    let cards = |id| Reply { id, body: Body::Here(vec![b"card one".to_vec(), b"card two".to_vec()]) };
    // Not browsable, the ask still opens, and is answered.
    net.dial_here(c, 1, a);
    net.run(100);
    assert!(opened(&net.browse(c), 1), "the ask's connection is up");
    let now = net.now;
    assert!(net.nodes[c].core.browse_ask(now, 1, &here(5)));
    net.run(50);
    let reqs = net.requests(a);
    assert_eq!(reqs.len(), 1, "{reqs:?}");
    let (conn, key, req) = reqs[0].clone();
    assert_eq!((key, req.ask), (net.nodes[c].key, Ask::Here), "the asker's TLS key");
    assert!(net.answer(a, conn, cards(5)));
    net.run(200);
    let evs = net.browse(c);
    assert_eq!(reply(&evs, 1), Some(cards(5)));
    // One answer per connection: acknowledged, the server closes it, and its slot is free at once.
    assert!(closed(&evs, 1).is_some(), "closed once answered: {evs:?}");
    assert_eq!(net.nodes[a].core.browse_open(), 0);
    let now = net.now;
    assert!(!net.nodes[c].core.browse_ask(now, 1, &here(6)), "a second ask on it isn't sent");
    // Two asks back to back from one address: both answered.
    net.dial_here(c, 2, a);
    net.run(100);
    assert!(opened(&net.browse(c), 2), "the next ask from the same address opens at once");
    let now = net.now;
    assert!(net.nodes[c].core.browse_ask(now, 2, &here(7)));
    net.run(50);
    let (conn, _, _) = net.requests(a)[0].clone();
    assert!(net.answer(a, conn, cards(7)));
    net.run(200);
    assert_eq!(reply(&net.browse(c), 2), Some(cards(7)));
    // Anything but the ask on an ask's connection: Unavailable from the Core, and the app hears nothing.
    net.dial_here(c, 3, a);
    net.run(100);
    assert!(opened(&net.browse(c), 3));
    assert!(net.ask(c, 3, 8, Ask::List));
    net.run(50);
    assert!(net.requests(a).is_empty());
    assert_eq!(reply(&net.browse(c), 3), Some(Reply { id: 8, body: Body::Refused(Refused::Unavailable) }));
    let kc = net.nodes[c].key;
    assert!(!net.nodes[a].core.peers().contains(&kc), "never a peer");
    // A dial whose first id proves another key (it pins another machine's): no handshake, nothing heard.
    let (now, addr, wrong) = (net.now, net.nodes[a].addr, net.nodes[plain].key);
    assert!(net.nodes[c].core.dial_here(now, 4, addr, wrong));
    net.run(500);
    assert!(!opened(&net.browse(c), 4), "silence");
    assert!(net.requests(a).is_empty() && net.nodes[a].life.is_empty(), "{:?}", net.nodes[a].life);
    // A browse naming the reserved tag: not offered the browse ALPN, even while browsable.
    net.set_browsable(a, true);
    let (now, addr, pin) = (net.now, net.nodes[a].addr, net.nodes[a].key);
    assert!(net.nodes[c].core.dial_browse(now, 5, addr, pin, Some(pe_net::mux::RESERVED)));
    net.run(200);
    let evs = net.browse(c);
    assert!(!opened(&evs, 5) && closed(&evs, 5).is_some(), "{evs:?}");
    // A browse connection's Ask::Here: Unavailable, unheard.
    net.dial(c, 6, a);
    net.run(100);
    assert!(opened(&net.browse(c), 6));
    let now = net.now;
    assert!(net.nodes[c].core.browse_ask(now, 6, &here(9)));
    net.run(50);
    assert!(net.requests(a).is_empty());
    assert_eq!(reply(&net.browse(c), 6), Some(Reply { id: 9, body: Body::Refused(Refused::Unavailable) }));
    // A Core with no mux takes no ask: silence, and it hears nothing.
    net.dial_here(c, 7, plain);
    net.run(500);
    let evs = net.browse(c);
    assert!(!opened(&evs, 7), "{evs:?}");
    assert!(net.nodes[plain].life.is_empty(), "{:?}", net.nodes[plain].life);
}

/// (Private) The ask's caps (@engine-architect's: 4 a machine, 1 an address, 10 a minute an address; smaller here)
/// count apart from browsing's: past them a connection closes busy, unheard.
#[test]
fn the_ask_s_caps_bind_by_address_and_by_the_minute() {
    let mut net = Net::new();
    let lim = Limits { here_max_conns: 2, here_per_source: 1, here_per_min: 2, ..Limits::default() };
    let a = net.add_on_mux(1, "10.0.0.1:4433", lim);
    let same: Vec<usize> =
        (0..3).map(|i| net.add(10 + i, &format!("10.0.0.9:{}", 5000 + u16::from(i)), false, lim)).collect();
    net.dial_here(same[0], 1, a);
    net.run(100);
    net.dial_here(same[1], 2, a);
    net.run(100);
    assert!(opened(&net.browse(same[0]), 1));
    assert!(closed(&net.browse(same[1]), 2).is_some_and(|w| w.contains("busy")), "one at a time from an address");
    // A browse from that address isn't counted against the ask, nor the ask against it.
    net.set_browsable(a, true);
    net.dial(same[2], 9, a);
    net.run(100);
    assert!(opened(&net.browse(same[2]), 9), "browsing counts apart");
    // Two in all: another address fits, a third doesn't.
    let other: Vec<usize> = (0..2).map(|i| net.add(20 + i, &format!("10.0.1.{}:4433", i + 1), false, lim)).collect();
    net.dial_here(other[0], 3, a);
    net.run(100);
    net.dial_here(other[1], 4, a);
    net.run(100);
    assert!(opened(&net.browse(other[0]), 3));
    assert!(closed(&net.browse(other[1]), 4).is_some_and(|w| w.contains("busy")), "two in all");
    // The first address has taken two this minute (one refused): after its first closes, a third is still busy.
    let now = net.now;
    net.nodes[same[0]].core.close_browse(now, 1);
    net.run(100);
    net.dial_here(same[0], 5, a);
    net.run(100);
    assert!(closed(&net.browse(same[0]), 5).is_some_and(|w| w.contains("busy")), "two a minute");
    assert!(net.requests(a).is_empty(), "nothing raised for a refused one");
}

/// Not browsable, the browse ALPN isn't offered: the handshake fails as at a machine without the feature, and the
/// member hears nothing (fable's condition 2).
#[test]
fn a_machine_that_isn_t_browsable_fails_the_handshake_and_hears_nothing() {
    let (mut net, a, _b, c) = three();
    net.dial(c, 1, a);
    net.run(200);
    let evs = net.browse(c);
    assert!(!opened(&evs, 1));
    assert!(closed(&evs, 1).is_some(), "{evs:?}");
    assert!(net.nodes[a].life.is_empty(), "{:?}", net.nodes[a].life);
    assert_eq!(net.nodes[a].core.browse_open(), 0);
}

/// The config swap leaves member links alone (@engine-architect's row): off and on with the link up, no close and no
/// reconnect, and it carries both ways after. Turning browsable off closes a browse connection I serve.
#[test]
fn turning_browsable_on_and_off_leaves_the_member_link_and_closes_browsing() {
    let (mut net, a, b, c) = three();
    let (ka, kb) = (net.nodes[a].key, net.nodes[b].key);
    let ups = |n: &Node| n.events.iter().filter(|e| matches!(e, NetEvent::LinkUp { .. })).count();
    let before = (ups(&net.nodes[a]), ups(&net.nodes[b]));
    net.set_browsable(a, true);
    net.dial(c, 1, a);
    net.run(100);
    assert!(opened(&net.browse(c), 1));
    net.set_browsable(a, false);
    net.run(100);
    assert!(closed(&net.browse(c), 1).is_some_and(|w| w.contains("not browsable")));
    assert_eq!(net.nodes[a].core.browse_open(), 0);
    net.set_browsable(a, true);
    net.run(50);
    net.set_browsable(a, false);
    net.run(50);
    assert_eq!((ups(&net.nodes[a]), ups(&net.nodes[b])), before, "no reconnect");
    assert!(net.nodes[a].events.iter().chain(&net.nodes[b].events).all(|e| !matches!(e, NetEvent::LinkDown { .. })));
    assert!(
        net.nodes[a]
            .life
            .iter()
            .chain(&net.nodes[b].life)
            .all(|l| !matches!(l, Lifecycle::Refused { .. } | Lifecycle::Lost { .. }))
    );
    net.nodes[a].core.send(kb, Lane::Action, Bytes::from_static(b"a to b"));
    net.nodes[b].core.send(ka, Lane::Action, Bytes::from_static(b"b to a"));
    net.run(50);
    assert!(net.nodes[b].got.iter().any(|r| r.bytes == Bytes::from_static(b"a to b")));
    assert!(net.nodes[a].got.iter().any(|r| r.bytes == Bytes::from_static(b"b to a")));
}

/// A browse pins the card's key: an answer from another key fails the handshake.
#[test]
fn a_browse_pinning_another_key_never_opens() {
    let (mut net, a, b, c) = three();
    net.set_browsable(a, true);
    let (now, addr, wrong) = (net.now, net.nodes[a].addr, net.nodes[b].key);
    assert!(net.nodes[c].core.dial_browse(now, 1, addr, wrong, None));
    net.run(200);
    let evs = net.browse(c);
    assert!(!opened(&evs, 1) && closed(&evs, 1).is_some(), "{evs:?}");
    assert!(net.requests(a).is_empty());
}

/// Limits bind by source address: at most `max_per_source` from one address and `max_conns` in all; past them, the
/// connection closes "browse busy" (code Overloaded) and the server raises nothing for it.
#[test]
fn past_the_connection_limits_a_browse_closes_busy() {
    let mut net = Net::new();
    let lim = Limits { max_conns: 3, max_per_source: 2, ..Limits::default() };
    let a = net.add(1, "10.0.0.1:4433", true, lim);
    net.set_browsable(a, true);
    // Three from one address: the third is busy.
    let same: Vec<usize> =
        (0..3).map(|i| net.add(10 + i, &format!("10.0.0.9:{}", 5000 + u16::from(i)), false, lim)).collect();
    for (k, &c) in same.iter().enumerate() {
        net.dial(c, k as u64 + 1, a);
        net.run(100);
    }
    let evs: Vec<Vec<BrowseEvent>> = same.iter().map(|&c| net.browse(c)).collect();
    assert!(opened(&evs[0], 1) && opened(&evs[1], 2));
    assert!(closed(&evs[2], 3).is_some_and(|w| w.contains("browse busy")), "{:?}", evs[2]);
    assert_eq!(net.nodes[a].core.browse_open(), 2);
    // Two more from other addresses: the first fits (3 in all), the second is busy.
    let other: Vec<usize> = (0..2).map(|i| net.add(20 + i, &format!("10.0.1.{}:4433", i + 1), false, lim)).collect();
    for (k, &c) in other.iter().enumerate() {
        net.dial(c, 10 + k as u64, a);
        net.run(100);
    }
    assert!(opened(&net.browse(other[0]), 10));
    assert!(closed(&net.browse(other[1]), 11).is_some_and(|w| w.contains("browse busy")));
    assert!(net.nodes[a].life.is_empty(), "nothing raised for a refused one: {:?}", net.nodes[a].life);
}

/// `List` requests: at most `lists_per_s` a second per connection, then `Busy` from the Core itself; copies: once a
/// source has been served `copy_bytes_per_min` this minute, `Busy` too.
#[test]
fn the_rate_limits_answer_busy() {
    let mut net = Net::new();
    let lim = Limits { lists_per_s: 2, copy_bytes_per_min: 1000, ..Limits::default() };
    let a = net.add(1, "10.0.0.1:4433", true, lim);
    let c = net.add(3, "10.0.0.3:4433", false, lim);
    net.set_browsable(a, true);
    net.dial(c, 1, a);
    net.run(100);
    assert!(opened(&net.browse(c), 1));
    for id in 1..=3 {
        assert!(net.ask(c, 1, id, Ask::List));
        net.run(40);
        if id < 3 {
            let (conn, _, _) = net.requests(a)[0].clone();
            assert!(net.answer(a, conn, list(id)));
            net.run(40);
            assert_eq!(reply(&net.browse(c), 1), Some(list(id)));
        } else {
            assert!(net.requests(a).is_empty(), "the app never hears of it");
            assert_eq!(reply(&net.browse(c), 1), Some(Reply { id: 3, body: Body::Refused(Refused::Busy) }));
        }
    }
    net.run(1000);
    assert!(net.ask(c, 1, 4, Ask::List), "a second later it lists again");
    net.run(40);
    assert_eq!(net.requests(a).len(), 1);
    let conn = SERVED | 1;
    assert!(net.answer(a, conn, list(4)));
    net.run(40);
    let _ = net.browse(c);
    // 1,200 bytes copied, over this test's 1,000 a minute: the next copy is busy.
    assert!(net.ask(c, 1, 5, Ask::Object(1)));
    net.run(40);
    assert_eq!(net.requests(a).len(), 1);
    assert!(net.answer(a, conn, Reply { id: 5, body: Body::Object(Bytes::from(vec![1; 1200])) }));
    net.run(60);
    assert!(matches!(reply(&net.browse(c), 1), Some(Reply { id: 5, body: Body::Object(_) })));
    assert!(net.ask(c, 1, 6, Ask::Object(1)));
    net.run(40);
    assert!(net.requests(a).is_empty());
    assert_eq!(reply(&net.browse(c), 1), Some(Reply { id: 6, body: Body::Refused(Refused::Busy) }));
}

/// A browse connection idles out after `t_idle` with nothing moving, and ends at `t_life` between replies, both sides
/// told.
#[test]
fn a_browse_idles_out_and_ends_at_its_lifetime() {
    let mut net = Net::new();
    let lim = Limits { t_idle: Duration::from_secs(2), t_life: Duration::from_secs(4), ..Limits::default() };
    let a = net.add(1, "10.0.0.1:4433", true, lim);
    let c = net.add(3, "10.0.0.3:4433", false, lim);
    net.set_browsable(a, true);
    net.dial(c, 1, a);
    net.run(100);
    assert!(opened(&net.browse(c), 1));
    net.run(2100);
    assert!(closed(&net.browse(c), 1).is_some_and(|w| w.contains("idle")));
    assert!(closed(&net.browse(a), SERVED | 1).is_some_and(|w| w.contains("idle")));
    // Busy: a list every 500 ms, still closed at 4 s.
    net.dial(c, 2, a);
    net.run(100);
    assert!(opened(&net.browse(c), 2));
    let mut t = 0;
    let mut id = 0;
    let why = loop {
        id += 1;
        if !net.ask(c, 2, id, Ask::List) {
            break closed(&net.browse(c), 2);
        }
        net.run(30);
        for (conn, _, r) in net.requests(a) {
            net.answer(a, conn, list(r.id));
        }
        net.run(470);
        t += 500;
        assert!(t <= 5000, "never closed");
        let _ = net.browse(a);
    };
    let why = why.or_else(|| closed(&net.browse(c), 2));
    assert!(why.is_some_and(|w| w.contains("lifetime")), "t = {t}");
    assert!((3500..=4500).contains(&t), "t = {t}");
}

/// Faults close the connection, on the server: a second request in flight, a request over its bound or of another
/// version; on the client: a reply over its declared bound, short, with bytes left over, a count over the cap, or a
/// reply to nothing asked.
#[test]
fn every_bound_breaks_as_a_fault_both_ways() {
    let open = |net: &mut Net, a: usize, c: usize, conn: u64| {
        net.dial(c, conn, a);
        net.run(100);
        assert!(opened(&net.browse(c), conn));
    };
    // Server side.
    fn raw_req(v: u8) -> Vec<u8> {
        let mut b = Request { build: b"pe 0.2".to_vec(), line: [9; 32], id: 9, ask: Ask::List }.encode().unwrap();
        b[0] = v;
        b
    }
    let cases: Vec<(&str, Act)> = vec![
        (
            "a second request in flight",
            Box::new(|net: &mut Net, c, conn| {
                assert!(net.ask(c, conn, 1, Ask::List));
                net.run(50);
                let now = net.now;
                net.nodes[c].core.testing_browse_raw(now, conn, raw_req(1));
            }),
        ),
        (
            "over its bound",
            Box::new(|net: &mut Net, c, conn| {
                let now = net.now;
                net.nodes[c].core.testing_browse_raw(now, conn, vec![1; browse::MAX_REQUEST + 1]);
            }),
        ),
        (
            "version 2",
            Box::new(|net: &mut Net, c, conn| {
                let now = net.now;
                net.nodes[c].core.testing_browse_raw(now, conn, raw_req(2));
            }),
        ),
    ];
    for (k, (what, act)) in cases.into_iter().enumerate() {
        let mut net = Net::new();
        let a = net.add(1, "10.0.0.1:4433", true, Limits::default());
        let c = net.add(3, "10.0.0.3:4433", false, Limits::default());
        net.set_browsable(a, true);
        let conn = k as u64 + 1;
        open(&mut net, a, c, conn);
        act(&mut net, c, conn);
        net.run(100);
        let evs = net.browse(a);
        assert!(closed(&evs, SERVED | 1).is_some_and(|w| w.contains(what)), "{what}: {evs:?}");
        assert!(closed(&net.browse(c), conn).is_some(), "{what}: the client is told");
    }
    // Client side: the server sends raw replies to a request in flight (or none).
    let head = |kind: u8, id: u32, len: u32| {
        let mut b = vec![kind];
        b.extend_from_slice(&id.to_le_bytes());
        b.extend_from_slice(&len.to_le_bytes());
        b
    };
    let mut over_count = head(1, 1, 3);
    over_count.extend_from_slice(&[0, 0x01, 0x04]); // label "", count 1025
    let mut short = head(2, 1, 100);
    short.extend_from_slice(&[0; 50]);
    let mut left_over = head(2, 1, 10);
    left_over.extend_from_slice(&[0; 11]);
    let cases: Vec<(&str, Vec<u8>, bool)> = vec![
        ("over its bound", head(2, 1, (browse::MAX_COPY + 1) as u32), true),
        ("over its bound", left_over, true),
        ("short", short, true),
        ("roots, over", over_count, true),
        ("a reply to nothing asked", list(1).encode().unwrap(), false),
    ];
    for (k, (what, bytes, asked)) in cases.into_iter().enumerate() {
        let mut net = Net::new();
        let a = net.add(1, "10.0.0.1:4433", true, Limits::default());
        let c = net.add(3, "10.0.0.3:4433", false, Limits::default());
        net.set_browsable(a, true);
        open(&mut net, a, c, 1);
        if asked {
            assert!(net.ask(c, 1, 1, Ask::List));
            net.run(50);
        }
        let now = net.now;
        net.nodes[a].core.testing_browse_raw(now, SERVED | 1, bytes);
        net.run(100);
        let evs = net.browse(c);
        assert!(closed(&evs, 1).is_some_and(|w| w.contains(what)), "case {k} ({what}): {evs:?}");
        assert!(reply(&evs, 1).is_none());
    }
}

/// The browse gate (4.4): with a member link Degraded, a reply waits, unsent; once the link is back it goes.
#[test]
fn a_reply_waits_while_a_member_link_is_degraded() {
    let (mut net, a, b, c) = three();
    net.set_browsable(a, true);
    net.dial(c, 1, a);
    net.run(100);
    assert!(opened(&net.browse(c), 1));
    assert!(net.ask(c, 1, 1, Ask::Object(1)));
    net.run(50);
    let (conn, _, _) = net.requests(a)[0].clone();
    // B goes dark: A's link to it turns Degraded after `T_degraded`.
    let kb = net.nodes[b].key;
    let bb = net.nodes[b].addr;
    net.dark.push(bb);
    net.run(1200);
    assert!(net.nodes[a].events.contains(&NetEvent::LinkDegraded { peer: kb }));
    let copy = Bytes::from(vec![7; 100 * 1024]);
    assert!(net.answer(a, conn, Reply { id: 1, body: Body::Object(copy.clone()) }));
    net.run(1500);
    assert!(reply(&net.browse(c), 1).is_none(), "held while the member link is degraded");
    net.dark.clear();
    // The rate starts low again after the shut: the copy comes once the link and the rate are back.
    let mut ms = 0;
    let got = loop {
        net.run(100);
        ms += 100;
        if let Some(r) = reply(&net.browse(c), 1) {
            break r;
        }
        assert!(ms < 15_000, "never arrived after the link came back");
    };
    assert_eq!(got, Reply { id: 1, body: Body::Object(copy) });
}

/// The gate's rate cap: with no member link, at most `RATE_ALONE` a second after the first chunk.
#[test]
fn a_reply_keeps_to_the_gate_s_rate_cap() {
    let mut net = Net::new();
    net.delay_ms = 1;
    let a = net.add(1, "10.0.0.1:4433", true, Limits::default());
    let c = net.add(3, "10.0.0.3:4433", false, Limits::default());
    net.set_browsable(a, true);
    net.dial(c, 1, a);
    net.run(50);
    assert!(opened(&net.browse(c), 1));
    assert!(net.ask(c, 1, 1, Ask::Object(1)));
    net.run(10);
    let (conn, _, _) = net.requests(a)[0].clone();
    let n = 576 * 1024; // a chunk at once, then 512 KiB at 1 MiB/s: about 500 ms
    assert!(net.answer(a, conn, Reply { id: 1, body: Body::Object(Bytes::from(vec![3; n])) }));
    let mut ms = 0;
    while reply(&net.browse(c), 1).is_none() {
        net.run(10);
        ms += 10;
        assert!(ms < 3000, "never arrived");
    }
    assert!((450..=800).contains(&ms), "{ms} ms");
}

/// The reach is the Core's (@engine-architect's Medium): with the network level LAN and VPN, a browse from a public
/// source fails on ALPN as at a machine that isn't browsable, and the member hears nothing, while a member's
/// handshake from that source still goes on (the join rule is the app's). A LAN browser is served. Narrowing the
/// level closes a public source's open browse and leaves a LAN one.
#[test]
fn the_network_level_bounds_browsing_at_the_transport() {
    let mut net = Net::new();
    let a = net.add(1, "10.0.0.1:4433", true, Limits::default());
    let lan = net.add(3, "10.0.0.3:4433", false, Limits::default());
    let public = net.add(4, "203.0.113.5:4433", false, Limits::default());
    let joiner = net.add(5, "203.0.113.6:4433", false, Limits::default());
    net.set_browsable(a, true);
    net.set_level(a, Some(Visibility::Lan));
    net.dial(public, 1, a);
    net.dial(lan, 2, a);
    net.run(200);
    let evs = net.browse(public);
    assert!(!opened(&evs, 1) && closed(&evs, 1).is_some(), "refused on ALPN: {evs:?}");
    assert!(opened(&net.browse(lan), 2), "a LAN browser is served");
    assert_eq!(net.nodes[a].core.browse_open(), 1);
    assert!(net.nodes[a].life.is_empty(), "nothing raised for the public source: {:?}", net.nodes[a].life);
    // A member's handshake from a public source still reaches the app's join rule.
    let inv = Invite {
        tag: [0; 4],
        id: [5; 8],
        key: net.nodes[a].key.0,
        expiry_unix_s: u64::MAX,
        addrs: vec![net.nodes[a].addr],
        pin: None,
    };
    let now = net.now;
    net.nodes[joiner].core.dial(now, &inv);
    net.run(200);
    let kj = net.nodes[joiner].key;
    assert!(
        net.nodes[a].events.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kj)),
        "the join handshake went on: {:?}",
        net.nodes[a].events
    );
    // Anyone: the public source browses; narrowed to LAN and VPN again, it is closed and the LAN one stays.
    net.set_level(a, Some(Visibility::Internet));
    net.dial(public, 3, a);
    net.run(200);
    assert!(opened(&net.browse(public), 3));
    assert_eq!(net.nodes[a].core.browse_open(), 2);
    net.set_level(a, Some(Visibility::Lan));
    net.run(100);
    assert!(closed(&net.browse(public), 3).is_some_and(|w| w.contains("not browsable")));
    assert!(closed(&net.browse(lan), 2).is_none());
    assert_eq!(net.nodes[a].core.browse_open(), 1);
    // No card at all (neither joinable nor browsable): nothing is in reach.
    net.set_level(a, None);
    net.run(100);
    assert!(closed(&net.browse(lan), 2).is_some());
}

/// A reply still moving never idles out, on either side (@design-reviewer's High): with `t_idle` 1 s, 2 MiB at
/// `RATE_ALONE` takes about 2 s and arrives; with nothing in flight the connection still idles out. And a reply under
/// way when `t_life` passes finishes, then the connection ends (@engine-architect's call).
#[test]
fn a_reply_under_way_outlives_the_idle_limit_and_the_lifetime() {
    let mut net = Net::new();
    net.delay_ms = 1;
    let lim = Limits { t_idle: Duration::from_secs(1), t_life: Duration::from_secs(2), ..Limits::default() };
    let a = net.add(1, "10.0.0.1:4433", true, lim);
    let c = net.add(3, "10.0.0.3:4433", false, lim);
    net.set_browsable(a, true);
    net.dial(c, 1, a);
    net.run(50);
    assert!(opened(&net.browse(c), 1));
    net.run(900);
    assert!(net.ask(c, 1, 1, Ask::Object(1)));
    net.run(10);
    let (conn, _, _) = net.requests(a)[0].clone();
    let copy = Bytes::from(vec![5; 2 << 20]);
    assert!(net.answer(a, conn, Reply { id: 1, body: Body::Object(copy.clone()) }));
    let mut ms = 0;
    let mut evs = Vec::new();
    let got = loop {
        net.run(50);
        ms += 50;
        evs.extend(net.browse(c));
        if let Some(r) = reply(&evs, 1) {
            break r;
        }
        assert!(closed(&evs, 1).is_none(), "closed at {ms} ms before the reply: {evs:?}");
        assert!(ms < 5000, "never arrived");
    };
    assert!(ms > 1500, "it took longer than t_idle ({ms} ms) and past t_life");
    assert_eq!(got, Reply { id: 1, body: Body::Object(copy) });
    // Past the lifetime with nothing in flight: it ends, after the reply.
    net.run(100);
    evs.extend(net.browse(c));
    let at = |f: &dyn Fn(&BrowseEvent) -> bool| evs.iter().position(f);
    let (r, c_at) = (at(&|e| matches!(e, BrowseEvent::Reply { .. })), at(&|e| matches!(e, BrowseEvent::Closed { .. })));
    assert!(r < c_at, "{r:?} then {c_at:?}");
    assert!(closed(&evs, 1).is_some_and(|w| w.contains("lifetime")), "{:?}", closed(&evs, 1));
    // Idle with nothing in flight: a fresh connection still idles out at t_idle.
    net.dial(c, 2, a);
    net.run(50);
    assert!(opened(&net.browse(c), 2));
    net.run(1100);
    assert!(closed(&net.browse(c), 2).is_some_and(|w| w.contains("idle")));
}

/// The hard end (both reviewers' Low on slice 2): a reply still moving past `t_life` is cut at `t_hard`, so a slow
/// reader can't hold a slot without limit.
#[test]
fn a_reply_still_moving_at_the_hard_end_is_cut() {
    let mut net = Net::new();
    net.delay_ms = 1;
    let lim = Limits {
        t_idle: Duration::from_secs(1),
        t_life: Duration::from_secs(1),
        t_hard: Duration::from_secs(2),
        ..Limits::default()
    };
    let a = net.add(1, "10.0.0.1:4433", true, lim);
    let c = net.add(3, "10.0.0.3:4433", false, lim);
    net.set_browsable(a, true);
    net.dial(c, 1, a);
    net.run(50);
    assert!(opened(&net.browse(c), 1));
    assert!(net.ask(c, 1, 1, Ask::Object(1)));
    net.run(10);
    let (conn, _, _) = net.requests(a)[0].clone();
    // 4 MiB at `RATE_ALONE` takes about 4 s, past the hard end.
    assert!(net.answer(a, conn, Reply { id: 1, body: Body::Object(Bytes::from(vec![6; 4 << 20])) }));
    let mut ms = 0;
    let why = loop {
        net.run(50);
        ms += 50;
        let evs = net.browse(c);
        assert!(reply(&evs, 1).is_none(), "it arrived at {ms} ms");
        if let Some(w) = closed(&evs, 1) {
            break w;
        }
        assert!(ms < 5000, "never cut");
    };
    assert!(why.contains("hard end"), "{why}");
    assert!((1900..=2300).contains(&ms), "cut at {ms} ms");
}

/// (Slice 4; design 4.4, transport.md 4.5) The measured row: a member whose uplink is 4 Mbit/s (500 KB/s) with a 64 KB queue sends
/// a 30-byte Action to its peer every 33 ms for 8 s, with and without a stranger copying a large object from it the
/// whole time. The browse may raise the Action lane's p95 delay by no more than `D_guard` (25 ms); p50 and p95 are
/// reported beside it.
#[test]
fn a_browse_beside_a_member_link_keeps_the_action_lane_within_d_guard() {
    const D_GUARD_MS: i64 = 25;
    let cell = |browse: bool| -> (Vec<i64>, u64) {
        let mut net = Net::new();
        net.delay_ms = 20;
        let a = net.add(1, "10.0.0.1:4433", true, Limits::default());
        let b = net.add(2, "10.0.0.2:4433", false, Limits::default());
        let c = net.add(3, "10.0.0.3:4433", false, Limits::default());
        net.join(a, b);
        let from = net.nodes[a].addr;
        net.uplink = Some(Uplink::new(from, 500_000, 64 * 1024));
        net.run(2_000);
        let kb = net.nodes[b].key;
        let mut copied = 0u64;
        if browse {
            net.set_browsable(a, true);
            net.dial(c, 1, a);
            net.run(200);
            assert!(opened(&net.browse(c), 1));
            assert!(net.ask(c, 1, 1, Ask::Object(1)));
            net.run(100);
            let (conn, _, _) = net.requests(a)[0].clone();
            // Larger than 8 s at the cap: the copy runs the whole time.
            let big = Bytes::from(vec![9; 16 << 20]);
            assert!(net.answer(a, conn, Reply { id: 1, body: Body::Object(big) }));
        }
        let mut sent = Vec::new();
        for t in 0..8_000u32 {
            if t % 33 == 0 {
                let mut m = vec![0u8; 30];
                m[..4].copy_from_slice(&(sent.len() as u32).to_le_bytes());
                let now = net.now;
                net.nodes[a].core.send(kb, Lane::Action, Bytes::from(m));
                sent.push(now);
            }
            net.run(1);
        }
        net.run(2_000);
        let got: Vec<&Received> = net.nodes[b].got.iter().filter(|r| r.lane == Lane::Action).collect();
        assert_eq!(got.len(), sent.len(), "every action arrives");
        let delays = got
            .iter()
            .map(|r| (r.at.0 - sent[u32::from_le_bytes(r.bytes[..4].try_into().unwrap()) as usize].0) / 1_000_000)
            .collect();
        let to_c = net.nodes[c].addr;
        if browse {
            copied = net.uplink.as_ref().map_or(0, |u| u.sent.get(&to_c).copied().unwrap_or(0) as u64);
        }
        (delays, copied)
    };
    let pct = |v: &[i64], p: usize| {
        let mut v = v.to_vec();
        v.sort_unstable();
        v[(v.len() - 1) * p / 100]
    };
    let (quiet, _) = cell(false);
    let (busy, browsed) = cell(true);
    let (q50, q95, b50, b95) = (pct(&quiet, 50), pct(&quiet, 95), pct(&busy, 50), pct(&busy, 95));
    eprintln!(
        "action lane, 4 Mbit/s uplink: quiet p50 {q50} ms / p95 {q95} ms; beside a browse p50 {b50} ms / p95 {b95} ms \
         ({} KiB browsed in 8 s)",
        browsed / 1024
    );
    assert!(browsed >= 256 * 1024, "the browse moved only {browsed} bytes: not a test of the gate");
    assert!(b95 <= q95 + D_GUARD_MS, "a browse raised the Action p95 from {q95} to {b95} ms");
}

/// (Slice 4; engine-architect's and design-reviewer's ask) The gate, not the cap: on an uplink of 400 kbit/s (50 KB/s,
/// a 64 KB queue), thinner than the cap's floor (64 KiB/s), the cap alone would build a standing queue in front of the
/// member link. The gate must close when that link's queueing delay passes `D_guard`, so the Action lane's p95 stays
/// within `D_guard` of quiet while the browse still moves something; and while the gate is shut, the browse's bytes on
/// the wire rise by at most one chunk plus quinn's send window (transport.md 4.5: "at most about one chunk is past the
/// gate when it shuts"). Red with the gate held open and the cap on.
#[test]
fn on_a_thin_uplink_the_gate_closes_and_keeps_the_action_lane_within_d_guard() {
    const D_GUARD_MS: i64 = 25;
    const RATE: u64 = 50_000;
    // What may still leave once the gate shuts: a chunk, quinn's send window (`W_send`), and the packets' overhead.
    const PAST_THE_GATE: usize = (browse::CHUNK as usize + 64 * 1024) * 11 / 10;
    let cell = |browsers: u8| -> (Vec<i64>, usize, usize, u32) {
        let mut net = Net::new();
        net.delay_ms = 20;
        let a = net.add(1, "10.0.0.1:4433", true, Limits::default());
        let b = net.add(2, "10.0.0.2:4433", false, Limits::default());
        // Browsers from different addresses (the limits allow 2 per source; these are 1 each).
        let cs: Vec<usize> = (0..browsers)
            .map(|i| net.add(30 + i, &format!("10.0.0.{}:4433", 30 + i), false, Limits::default()))
            .collect();
        net.join(a, b);
        let from = net.nodes[a].addr;
        let to: Vec<SocketAddr> = cs.iter().map(|&c| net.nodes[c].addr).collect();
        net.uplink = Some(Uplink::new(from, RATE, 64 * 1024));
        net.run(3_000);
        let kb = net.nodes[b].key;
        if !cs.is_empty() {
            net.set_browsable(a, true);
        }
        for (k, &c) in cs.iter().enumerate() {
            net.dial(c, 1, a);
            net.run(300);
            assert!(opened(&net.browse(c), 1), "browser {k}");
            assert!(net.ask(c, 1, 1, Ask::Object(1)));
            net.run(100);
            let (conn, _, _) = net.requests(a)[0].clone();
            assert!(net.answer(a, conn, Reply { id: 1, body: Body::Object(Bytes::from(vec![9; 16 << 20])) }));
        }
        let to_c_now =
            |net: &Net| net.uplink.as_ref().map_or(0, |u| to.iter().map(|t| u.sent.get(t).copied().unwrap_or(0)).sum());
        let (mut sent, mut shut_at, mut worst, mut shuts) = (Vec::new(), None::<usize>, 0usize, 0u32);
        let start = to_c_now(&net);
        for t in 0..10_000u32 {
            if t % 33 == 0 {
                let mut m = vec![0u8; 30];
                m[..4].copy_from_slice(&(sent.len() as u32).to_le_bytes());
                let now = net.now;
                net.nodes[a].core.send(kb, Lane::Action, Bytes::from(m));
                sent.push(now);
            }
            net.run(1);
            // While the gate is shut, the browse's wire bytes may rise by at most what was already past it.
            match (net.nodes[a].core.browse_gate_open(), shut_at) {
                (false, None) => {
                    shut_at = Some(to_c_now(&net));
                    shuts += 1;
                }
                (false, Some(at)) => worst = worst.max(to_c_now(&net) - at),
                (true, Some(_)) => shut_at = None,
                (true, None) => {}
            }
        }
        net.run(3_000);
        let got: Vec<&Received> = net.nodes[b].got.iter().filter(|r| r.lane == Lane::Action).collect();
        assert_eq!(got.len(), sent.len(), "every action arrives");
        let delays = got
            .iter()
            .map(|r| (r.at.0 - sent[u32::from_le_bytes(r.bytes[..4].try_into().unwrap()) as usize].0) / 1_000_000)
            .collect();
        (delays, to_c_now(&net) - start, worst, shuts)
    };
    let pct = |v: &[i64], p: usize| {
        let mut v = v.to_vec();
        v.sort_unstable();
        v[(v.len() - 1) * p / 100]
    };
    let (quiet, _, _, _) = cell(0);
    let (q50, q95) = (pct(&quiet, 50), pct(&quiet, 95));
    // One browser, then two at once (one rate for every served browse: they share it, never doubling the total).
    for n in [1u8, 2] {
        let (busy, browsed, past, shuts) = cell(n);
        let (b50, b95) = (pct(&busy, 50), pct(&busy, 95));
        eprintln!(
            "action lane, 400 kbit/s uplink, {n} browser(s): quiet p50 {q50} ms / p95 {q95} ms; beside p50 {b50} ms / p95 {b95} ms; {} KiB browsed in 10 s; the gate shut {shuts} times, at most {} KiB on the wire while shut",
            browsed / 1024,
            past / 1024
        );
        assert!(shuts > 0, "{n}: the gate never shut: the rate alone held, not a test of the gate");
        assert!(b95 <= q95 + D_GUARD_MS, "{n}: a browse raised the Action p95 from {q95} to {b95} ms");
        assert!(browsed >= 256 * 1024, "{n}: the browse moved only {browsed} bytes");
        assert!(past <= PAST_THE_GATE, "{n}: {past} bytes left while the gate was shut, over {PAST_THE_GATE}");
    }
}

/// (Slice 4; @engine-architect's price check on the fast gate signal) A jittery member link must not starve browsing:
/// on the 4 Mbit/s uplink with up to 10 ms of random one-way jitter on the member link and no congestion, a browse
/// still moves at least 256 KiB in 8 s, and how often the gate shut is reported.
#[test]
fn a_jittery_member_link_doesn_t_starve_browsing() {
    let mut net = Net::new();
    net.delay_ms = 20;
    let a = net.add(1, "10.0.0.1:4433", true, Limits::default());
    let b = net.add(2, "10.0.0.2:4433", false, Limits::default());
    let c = net.add(3, "10.0.0.3:4433", false, Limits::default());
    net.join(a, b);
    let (from, to_b, to_c) = (net.nodes[a].addr, net.nodes[b].addr, net.nodes[c].addr);
    net.uplink = Some(Uplink::new(from, 500_000, 64 * 1024));
    net.jitter = Some((from, to_b, 10));
    net.run(2_000);
    net.set_browsable(a, true);
    net.dial(c, 1, a);
    net.run(300);
    assert!(opened(&net.browse(c), 1));
    assert!(net.ask(c, 1, 1, Ask::Object(1)));
    net.run(100);
    let (conn, _, _) = net.requests(a)[0].clone();
    assert!(net.answer(a, conn, Reply { id: 1, body: Body::Object(Bytes::from(vec![9; 16 << 20])) }));
    let kb = net.nodes[b].key;
    let start = net.uplink.as_ref().map_or(0, |u| u.sent.get(&to_c).copied().unwrap_or(0));
    let (mut shuts, mut was) = (0u32, true);
    for t in 0..8_000u32 {
        if t % 33 == 0 {
            net.nodes[a].core.send(kb, Lane::Action, Bytes::from(vec![0u8; 30]));
        }
        net.run(1);
        let open = net.nodes[a].core.browse_gate_open();
        if was && !open {
            shuts += 1;
        }
        was = open;
    }
    let browsed = net.uplink.as_ref().map_or(0, |u| u.sent.get(&to_c).copied().unwrap_or(0)) - start;
    eprintln!(
        "jittery member link (±10 ms), 4 Mbit/s uplink: {} KiB browsed in 8 s, the gate shut {shuts} times",
        browsed / 1024
    );
    assert!(browsed >= 256 * 1024, "the browse moved only {browsed} bytes: jitter starved it");
}

/// (Slice 4; @engine-architect's stale-signal guard) The fast signal lives on the member's Actions. If the member
/// stops sending them while the signal stands high (here, on the thin uplink, once it reads past `D_guard / 2`), the
/// last value must not hold the gate shut: after 500 ms the gate goes back to the srtt guard alone, and the browse
/// moves.
#[test]
fn a_quiet_member_lane_doesn_t_hold_the_gate() {
    let mut net = Net::new();
    net.delay_ms = 20;
    let a = net.add(1, "10.0.0.1:4433", true, Limits::default());
    let b = net.add(2, "10.0.0.2:4433", false, Limits::default());
    let c = net.add(3, "10.0.0.3:4433", false, Limits::default());
    net.join(a, b);
    let (from, to_c) = (net.nodes[a].addr, net.nodes[c].addr);
    net.uplink = Some(Uplink::new(from, 50_000, 64 * 1024));
    net.run(3_000);
    net.set_browsable(a, true);
    net.dial(c, 1, a);
    net.run(300);
    assert!(opened(&net.browse(c), 1));
    assert!(net.ask(c, 1, 1, Ask::Object(1)));
    net.run(100);
    let (conn, _, _) = net.requests(a)[0].clone();
    assert!(net.answer(a, conn, Reply { id: 1, body: Body::Object(Bytes::from(vec![9; 16 << 20])) }));
    let kb = net.nodes[b].key;
    let sent_c = |net: &Net| net.uplink.as_ref().map_or(0, |u| u.sent.get(&to_c).copied().unwrap_or(0));
    // Actions until the fast signal itself reads past half `D_guard`, then none.
    let mut t = 0u32;
    while net.nodes[a].core.fast_queue_to(&kb).is_none_or(|q| q < Duration::from_micros(12_500)) {
        if t.is_multiple_of(33) {
            net.nodes[a].core.send(kb, Lane::Action, Bytes::from(vec![0u8; 30]));
        }
        net.run(1);
        t += 1;
        assert!(t < 20_000, "the fast signal never read a queue");
    }
    let at_quiet = sent_c(&net);
    let mut open_ms = 0;
    for t in 0..6_000u32 {
        net.run(1);
        if t >= 1_000 && net.nodes[a].core.browse_gate_open() {
            open_ms += 1;
        }
    }
    let browsed = sent_c(&net) - at_quiet;
    eprintln!(
        "quiet member lane from a shut gate: {} KiB browsed in the next 6 s, the gate open {open_ms} of the last 5,000 ms",
        browsed / 1024
    );
    assert!(open_ms >= 4_000, "the gate stayed shut {} ms on a quiet lane", 5_000 - open_ms);
    assert!(browsed >= 64 * 1024, "the browse moved only {browsed} bytes once the member went quiet");
}

/// Runs `ms`, member `a` sending `b` a 30-byte Action every 33 ms, numbered from `first`: what it sent, and when.
fn actions_for(net: &mut Net, a: usize, b: usize, ms: u32, first: u32) -> Vec<(u32, HostTime)> {
    let kb = net.nodes[b].key;
    let mut sent = Vec::new();
    for t in 0..ms {
        if t % 33 == 0 {
            let n = first + sent.len() as u32;
            let mut m = vec![0u8; 30];
            m[..4].copy_from_slice(&n.to_le_bytes());
            sent.push((n, net.now));
            net.nodes[a].core.send(kb, Lane::Action, Bytes::from(m));
        }
        net.run(1);
    }
    sent
}

/// The delays (ms) of the Actions `sent`, as member `b` received them.
fn delays_of(net: &Net, b: usize, sent: &[(u32, HostTime)]) -> Vec<i64> {
    net.nodes[b]
        .got
        .iter()
        .filter(|r| r.lane == Lane::Action && r.bytes.len() == 30)
        .filter_map(|r| {
            let n = u32::from_le_bytes(r.bytes[..4].try_into().unwrap());
            sent.iter().find(|(m, _)| *m == n).map(|(_, at)| (r.at.0 - at.0) / 1_000_000)
        })
        .collect()
}

fn pct(v: &[i64], p: usize) -> i64 {
    let mut v = v.to_vec();
    v.sort_unstable();
    v[(v.len() - 1) * p / 100]
}

/// (Slice 4; @design-reviewer's M1 and @engine-architect's condition 1) The fast signal's baseline ages over `W_base`:
/// on the thin uplink, mid-browse, the member link's one-way delay rises 40 ms with no queue (a VPN path moving to a
/// relay). The signal reads the rise as queue and the gate shuts, but once the old baseline has aged out (`W_base`,
/// 30 s) the gate opens again. The browse it held that long has idled out by then (`T_browse_idle`, also 30 s), so
/// the reader asks again, and that copy moves. Red with a baseline that never forgets: the gate stays shut for good.
#[test]
fn a_rise_in_the_member_link_s_base_delay_shuts_the_gate_only_until_the_baseline_ages() {
    let mut net = Net::new();
    net.delay_ms = 20;
    let a = net.add(1, "10.0.0.1:4433", true, Limits::default());
    let b = net.add(2, "10.0.0.2:4433", false, Limits::default());
    let c = net.add(3, "10.0.0.3:4433", false, Limits::default());
    net.join(a, b);
    let (from, to_b, to_c) = (net.nodes[a].addr, net.nodes[b].addr, net.nodes[c].addr);
    net.uplink = Some(Uplink::new(from, 50_000, 64 * 1024));
    net.run(3_000);
    net.set_browsable(a, true);
    let copy = |net: &mut Net, conn: u64| {
        net.dial(c, conn, a);
        net.run(300);
        assert!(opened(&net.browse(c), conn), "browse {conn} opened");
        assert!(net.ask(c, conn, 1, Ask::Object(1)));
        net.run(100);
        let (served, _, _) = net.requests(a).last().cloned().expect("the ask arrived");
        assert!(net.answer(a, served, Reply { id: 1, body: Body::Object(Bytes::from(vec![9; 16 << 20])) }));
    };
    copy(&mut net, 1);
    let sent_c = |net: &Net| net.uplink.as_ref().map_or(0, |u| u.sent.get(&to_c).copied().unwrap_or(0));
    let mut first = 0;
    let mut actions = |net: &mut Net, ms: u32| {
        first += actions_for(net, a, b, ms, first).len() as u32;
    };
    actions(&mut net, 5_000);
    net.extra = Some((from, to_b, 40));
    // The gate shuts within a second of the rise, and reopens once the old baseline has aged out.
    let mut shut_s = Vec::new();
    for s in 0..40u32 {
        actions(&mut net, 1_000);
        if !net.nodes[a].core.browse_gate_open() {
            shut_s.push(s);
        }
    }
    let reopened = shut_s.last().map_or(0, |s| s + 1);
    // The held browse idled out; the reader asks again.
    if net.nodes[c].core.browse_open() == 0 {
        copy(&mut net, 2);
    }
    let at = sent_c(&net);
    actions(&mut net, 5_000);
    let browsed = sent_c(&net) - at;
    eprintln!(
        "base delay +40 ms one way on the member link, 400 kbit/s uplink: the gate shut {} of 40 s after the rise, open again from +{reopened} s; then {} KiB browsed in 5 s",
        shut_s.len(),
        browsed / 1024
    );
    assert!(!shut_s.is_empty(), "the rise never shut the gate: not a test of the baseline");
    assert!(reopened <= 32, "the gate stayed shut until +{reopened} s, past W_base (30 s) and a bucket");
    assert!(browsed >= 64 * 1024, "the browse moved only {browsed} bytes after the gate reopened");
}

/// (Slice 4; @engine-architect's condition 2) The rate doesn't climb while the browse has nothing to send: on the thin
/// uplink a browse open 10 s with nothing asked (a reader looking at cards), then the 16 MiB copy, starts like a fresh
/// copy: its first 2 s raise the Action lane's p95 no more than a copy asked at once does (within 5 ms), and its first
/// 10 s keep the p95 within `D_guard` of the quiet 10 s before (the thin row's bar). Red with the rate rising whenever
/// the gate is open: the copy starts at the cap.
#[test]
fn an_idle_browse_then_a_copy_starts_like_a_fresh_one() {
    const D_GUARD_MS: i64 = 25;
    // (quiet p95, the first 2 s p95, the first 10 s p95, max, the rate before the copy, bytes browsed)
    let cell = |idle: bool| -> (i64, i64, i64, i64, u64, usize) {
        let mut net = Net::new();
        net.delay_ms = 20;
        let a = net.add(1, "10.0.0.1:4433", true, Limits::default());
        let b = net.add(2, "10.0.0.2:4433", false, Limits::default());
        let c = net.add(3, "10.0.0.3:4433", false, Limits::default());
        net.join(a, b);
        let (from, to_c) = (net.nodes[a].addr, net.nodes[c].addr);
        net.uplink = Some(Uplink::new(from, 50_000, 64 * 1024));
        net.run(3_000);
        net.set_browsable(a, true);
        let open = |net: &mut Net| {
            net.dial(c, 1, a);
            net.run(300);
            assert!(opened(&net.browse(c), 1));
        };
        if idle {
            open(&mut net);
        }
        let quiet = actions_for(&mut net, a, b, 10_000, 0);
        if !idle {
            open(&mut net);
        }
        let rate_before = net.nodes[a].core.browse_rate_now();
        assert!(net.ask(c, 1, 1, Ask::Object(1)));
        net.run(100);
        let (conn, _, _) = net.requests(a)[0].clone();
        assert!(net.answer(a, conn, Reply { id: 1, body: Body::Object(Bytes::from(vec![9; 16 << 20])) }));
        let start = net.uplink.as_ref().map_or(0, |u| u.sent.get(&to_c).copied().unwrap_or(0));
        let busy = actions_for(&mut net, a, b, 10_000, 100_000);
        net.run(3_000);
        let browsed = net.uplink.as_ref().map_or(0, |u| u.sent.get(&to_c).copied().unwrap_or(0)) - start;
        let (q, d) = (delays_of(&net, b, &quiet), delays_of(&net, b, &busy));
        assert_eq!((q.len(), d.len()), (quiet.len(), busy.len()), "every action arrives");
        let early = delays_of(&net, b, &busy[..busy.len() / 5]);
        (pct(&q, 95), pct(&early, 95), pct(&d, 95), pct(&d, 100), rate_before, browsed)
    };
    let (fq, f2, f10, fmax, frate, fb) = cell(false);
    let (iq, i2, i10, imax, irate, ib) = cell(true);
    eprintln!(
        "400 kbit/s uplink, Action p95 quiet / first 2 s / first 10 s, max (the rate before the copy; browsed in 10 s): a copy asked at once {fq}/{f2}/{f10} ms, max {fmax} ms ({} KiB/s; {} KiB); after a browse idle 10 s {iq}/{i2}/{i10} ms, max {imax} ms ({} KiB/s; {} KiB)",
        frate / 1024,
        fb / 1024,
        irate / 1024,
        ib / 1024
    );
    assert!(i2 <= f2 + 5, "after an idle browse the copy's first 2 s p95 is {i2} ms, a fresh copy's {f2} ms");
    assert!(i10 <= iq + D_GUARD_MS, "the copy raised the Action p95 from {iq} to {i10} ms");
}
