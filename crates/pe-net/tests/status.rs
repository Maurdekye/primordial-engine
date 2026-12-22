//! The status query on the session's socket (transport.md 6.8): a visible endpoint answers with its card, an
//! Closed one answers nothing (not even a stateless reset), replies are rate-limited and never larger than the
//! query, and a join over QUIC still works beside it on the same socket.

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pe_net::core::{Config, Core, StatusCounts};
use pe_net::lifecycle::{Hello, Welcome};
use pe_net::status::{Asker, MAX_CARD, QUERY_LEN, decode_reply, encode_query};
use pe_net::thread::{Command, HostClock, NetHandle};
use pe_net_crypto::identity::{Identity, Invite};
use pe_net_crypto::status::Visibility;
use pe_seams::{HostTime, MemberKey, NetEvent, Transport};

fn hello() -> Hello {
    Hello {
        protocol: 1,
        build: b"pe 0.1".to_vec(),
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

fn core(seed: u8) -> Core {
    Core::new(Config::new(hello(), true), Identity::from_seed(&[seed; 32]), [seed; 32]).unwrap()
}

fn ms(n: i64) -> HostTime {
    HostTime(n * 1_000_000)
}

fn addr(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

fn sent(c: &mut Core) -> Vec<(SocketAddr, Vec<u8>)> {
    std::iter::from_fn(|| c.poll_transmit()).map(|t| (t.to, t.bytes)).collect()
}

#[test]
fn a_query_is_answered_with_the_card_while_one_is_set() {
    let mut c = core(1);
    let from = addr("192.168.1.20:50000");
    c.handle_datagram(ms(0), from, &encode_query([7; 8], None));
    assert!(sent(&mut c).is_empty(), "no card, no answer (Closed, B7)");

    assert!(c.set_status(Some((b"the card".to_vec(), Visibility::Internet))));
    c.handle_datagram(ms(1), from, &encode_query([8; 8], None));
    let out = sent(&mut c);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, from);
    assert_eq!(decode_reply(&out[0].1), Some(([8; 8], vec![], &b"the card"[..])));
    assert!(out[0].1.len() < QUERY_LEN, "the reply is smaller than the query");

    assert!(c.set_status(None));
    c.handle_datagram(ms(2), from, &encode_query([9; 8], None));
    assert!(sent(&mut c).is_empty(), "cleared, nothing answers again");
    assert_eq!(c.status_counts(), StatusCounts { answered: 1, limited: 0, dropped: 2 });
}

/// A LAN session answers only LAN and VPN sources (@design-reviewer's H1 on 387d0ab1): a scanner on the Internet
/// gets nothing, not even the ticket, while a query from the LAN or a Tailscale peer gets the card.
#[test]
fn a_lan_card_answers_lan_and_vpn_sources_only() {
    let mut c = core(1);
    assert!(c.set_status(Some((b"card".to_vec(), Visibility::Lan))));
    for (from, answered) in [
        ("203.0.113.9:4000", false),
        ("[2001:db8::7]:4000", false),
        ("192.168.1.20:4000", true),
        ("[fe80::1]:4000", true),
    ] {
        c.handle_datagram(ms(0), addr(from), &encode_query([1; 8], None));
        assert_eq!(sent(&mut c).len(), usize::from(answered), "{from}");
    }
    // A Tailscale peer (RFC 6598's CGNAT block).
    c.handle_datagram(
        ms(0),
        SocketAddr::new(std::net::Ipv4Addr::new(100, 101, 102, 103).into(), 4000),
        &encode_query([1; 8], None),
    );
    assert_eq!(sent(&mut c).len(), 1, "a CGNAT (Tailscale) source");
    assert_eq!(c.status_counts(), StatusCounts { answered: 3, limited: 0, dropped: 2 });
    assert!(c.set_status(Some((b"card".to_vec(), Visibility::Internet))));
    c.handle_datagram(ms(1), addr("203.0.113.9:4000"), &encode_query([2; 8], None));
    assert_eq!(sent(&mut c).len(), 1, "Internet answers anyone");
}

#[test]
fn a_card_over_the_bound_is_refused_and_the_old_one_stays() {
    let mut c = core(1);
    assert!(c.set_status(Some((vec![1; MAX_CARD], Visibility::Internet))));
    assert!(!c.set_status(Some((vec![2; MAX_CARD + 1], Visibility::Internet))));
    c.handle_datagram(ms(0), addr("10.0.0.1:1"), &encode_query([1; 8], None));
    let out = sent(&mut c);
    assert_eq!(decode_reply(&out[0].1).map(|(_, _, card)| card.len()), Some(MAX_CARD));
}

/// pe-net-crypto's largest signed card fits pe-net's bound, so `set_status` never refuses a card the app made.
#[test]
fn the_largest_signed_card_is_taken() {
    use pe_net_crypto::status::{MAX_ADMINS, MAX_BUILD, MAX_LABEL, MAX_NAME, MAX_WHY, StatusCard, Visibility};
    let id = Identity::from_seed(&[1; 32]);
    let card = StatusCard {
        tag: [0xff; 4],
        key: id.public(),
        issued_unix_s: u64::MAX,
        ticket: [0xff; 8],
        ticket_expiry_unix_s: u64::MAX,
        pin: Some(pe_net_crypto::identity::Pin { epoch: u64::MAX, members: [0xff; 32] }),
        visibility: Visibility::Internet,
        players: u16::MAX,
        max_players: u16::MAX,
        not_joinable: Some("w".repeat(MAX_WHY)),
        build: "b".repeat(MAX_BUILD),
        label: "l".repeat(MAX_LABEL),
        admins: vec!["n".repeat(MAX_NAME); MAX_ADMINS],
        present: Some([0xff; 4]),
        line: Some([0xff; 32]),
        browsable: true,
        private: false,
        domain: Some([0xff; 16]),
    };
    let bytes = card.sign(&id).unwrap();
    assert!(core(1).set_status(Some((bytes, Visibility::Internet))));
}

#[test]
fn a_short_query_or_a_stray_reply_draws_nothing_not_even_from_quinn() {
    let mut c = core(1);
    assert!(c.set_status(Some((b"card".to_vec(), Visibility::Internet))));
    let from = addr("203.0.113.9:4000");
    let q = encode_query([1; 8], None);
    // 1199 bytes: an amplifier's query would be short; quinn would have read it as a short-header packet.
    c.handle_datagram(ms(0), from, &q[..QUERY_LEN - 1]);
    let mut reply = pe_net::status::encode_reply([1; 8], &[], b"x").unwrap();
    reply.resize(QUERY_LEN, 0);
    c.handle_datagram(ms(1), from, &reply);
    assert!(sent(&mut c).is_empty());
    assert_eq!(c.status_counts().dropped, 2);
}

#[test]
fn replies_are_rate_limited_per_source_and_in_total() {
    let mut c = core(1);
    assert!(c.set_status(Some((b"card".to_vec(), Visibility::Internet))));
    for i in 0..20u8 {
        c.handle_datagram(ms(i64::from(i)), addr("198.51.100.7:9"), &encode_query([i; 8], None));
    }
    assert_eq!(sent(&mut c).len(), 16, "16 a second to one /24");
    for i in 0..200u8 {
        let from = SocketAddr::new(std::net::Ipv4Addr::new(10, i, 0, 1).into(), 9);
        c.handle_datagram(ms(100), from, &encode_query([i; 8], None));
    }
    assert_eq!(sent(&mut c).len(), 64, "64 a second in all to LAN and VPN sources (10/8 is private)");
    c.handle_datagram(ms(1_100), addr("198.51.100.7:9"), &encode_query([1; 8], None));
    assert_eq!(sent(&mut c).len(), 1, "the next second");
    assert_eq!(c.status_counts().limited, 4 + 136);
    // The Internet's sources have a budget of their own (198.51.100/24 used 16 of it above).
    for i in 0..100u8 {
        let from = SocketAddr::new(std::net::Ipv4Addr::new(203, 0, i, 1).into(), 9);
        c.handle_datagram(ms(1_200), from, &encode_query([i; 8], None));
    }
    assert_eq!(sent(&mut c).len(), 64 - 1);
}

/// Over loopback, on the network thread: an asker's query is answered from the session's socket, and the same
/// socket still takes a QUIC join (quinn's fixed-bit greasing off changes nothing for pe-net peers).
#[test]
fn over_loopback_the_session_s_socket_answers_and_still_takes_a_join() {
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let (ia, ib) = (Identity::from_seed(&[1; 32]), Identity::from_seed(&[2; 32]));
    let (ka, kb) = (MemberKey(ia.public()), MemberKey(ib.public()));
    let sa = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr_a = sa.local_addr().unwrap();
    let sb = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut a =
        NetHandle::spawn(Core::new(Config::new(hello(), true), ia, [1; 32]).unwrap(), sa, clock.clone(), 4096).unwrap();
    let mut b = NetHandle::spawn(Core::new(Config::new(hello(), false), ib, [2; 32]).unwrap(), sb, clock.clone(), 4096)
        .unwrap();

    let asker_socket = std::sync::Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    // No receive timeout on the socket (pe_net::udp).
    let reader = pe_net::udp::UdpReader::spawn(&asker_socket, "asker-rx", 16).unwrap();
    let mut asker = Asker::new(Duration::from_secs(2), 8);
    let ask = |asker: &mut Asker, nonce: u8| {
        let q = asker.ask(clock(), addr_a, [nonce; 8], false);
        asker_socket.send_to(&q, addr_a).unwrap();
        reader.recv_timeout(Duration::from_millis(300)).ok().map(|d| (d.from, d.data))
    };

    assert_eq!(ask(&mut asker, 1), None, "a Closed session answers nothing at all");
    assert!(a.command(Command::SetStatus(Some((b"A's card".to_vec(), Visibility::Lan)))));
    let mut answer = None;
    for nonce in 2..6 {
        if let Some((from, bytes)) = ask(&mut asker, nonce) {
            answer = asker.answer(clock(), from, &bytes);
            break;
        }
    }
    let answer = answer.expect("a reply from A's socket");
    assert_eq!((answer.from, &answer.card[..]), (addr_a, &b"A's card"[..]));
    assert!(answer.rtt < Duration::from_millis(300));

    let invite = Invite { tag: [0; 4], id: [5; 8], key: ka.0, expiry_unix_s: u64::MAX, addrs: vec![addr_a], pin: None };
    assert!(b.command(Command::Dial(invite)));
    let end = Instant::now() + Duration::from_secs(5);
    let mut asked = false;
    while Instant::now() < end && !asked {
        asked = a.events().iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(asked, "B's QUIC dial reaches A on the socket that answers status");
    let welcome = Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: vec![] };
    assert!(a.command(Command::Admit { peer: kb, welcome }));
    let mut welcomed = false;
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end && !welcomed {
        while let Some(l) = b.poll_lifecycle() {
            welcomed |= matches!(l, pe_net::core::Lifecycle::Welcomed { peer, .. } if peer == ka);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(welcomed);
    a.stop().unwrap();
    b.stop().unwrap();
}
