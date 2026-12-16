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
}

impl Net {
    fn new() -> Self {
        Self { nodes: Vec::new(), now: HostTime(1_000_000_000), delay_ms: 10, flight: Vec::new(), dark: Vec::new() }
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
                        self.flight.push((arrive, from, tx.to, tx.bytes));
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
            let w = Welcome { line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: b"agree".to_vec() };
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

    /// Client `c` dials a browse connection `conn` to `s`, pinning `s`'s key.
    fn dial(&mut self, c: usize, conn: u64, s: usize) {
        let (now, addr, pin) = (self.now, self.nodes[s].addr, self.nodes[s].key);
        assert!(self.nodes[c].core.dial_browse(now, conn, addr, pin));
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
    // Under the gate's cap: a quarter of the member link's rate, at least `RATE_FLOOR`.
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
    assert!(net.nodes[c].core.dial_browse(now, 1, addr, wrong));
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
    net.run(1500);
    assert_eq!(reply(&net.browse(c), 1), Some(Reply { id: 1, body: Body::Object(copy) }));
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
