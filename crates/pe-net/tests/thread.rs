//! The network thread over real UDP sockets on loopback (transport.md 7): a joiner dials an invite, is welcomed,
//! and messages go both ways through the simulation thread's handle, which never blocks.

use std::net::UdpSocket;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use pe_net::core::{Config, Core, Lifecycle};
use pe_net::lifecycle::{CloseCode, Hello, Refusal, Welcome};
use pe_net::thread::{Arrival, Command, HostClock, NetHandle};
use pe_net::voice_tier::TIER_START;
use pe_net_crypto::identity::{Identity, Invite};
use pe_seams::{HostTime, Lane, MemberKey, NetEvent, Transport};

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

/// Wait up to 5 s of wall time for `f` to hold.
fn until(mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    false
}

#[test]
fn a_joiner_connects_over_loopback_and_messages_flow() {
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let (ia, ib) = (Identity::from_seed(&[1; 32]), Identity::from_seed(&[2; 32]));
    let (ka, kb) = (MemberKey(ia.public()), MemberKey(ib.public()));
    let sa = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sb = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr_a = sa.local_addr().unwrap();
    let ca = Core::new(Config::new(hello(), true), ia, [1; 32]).unwrap();
    let cb = Core::new(Config::new(hello(), false), ib, [2; 32]).unwrap();
    let mut a = NetHandle::spawn(ca, sa, clock.clone(), 4096).unwrap();
    let mut b = NetHandle::spawn(cb, sb, clock, 4096).unwrap();

    let invite = Invite { tag: [0; 4], id: [5; 8], key: ka.0, expiry_unix_s: u64::MAX, addrs: vec![addr_a], pin: None };
    assert!(b.command(Command::Dial(invite)));
    let mut a_events = Vec::new();
    assert!(until(|| {
        a_events.extend(a.events());
        a_events.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb))
    }));
    let welcome = Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: vec![] };
    assert!(a.command(Command::Admit { peer: kb, welcome }));
    let mut welcomed = false;
    assert!(until(|| {
        while let Some(l) = b.poll_lifecycle() {
            welcomed |= matches!(l, Lifecycle::Welcomed { peer, .. } if peer == ka);
        }
        welcomed
    }));

    let t0 = Instant::now();
    b.send(ka, Lane::Action, Bytes::from_static(b"hello"));
    a.send(kb, Lane::Bulk, Bytes::from(vec![7u8; 200_000]));
    let send_time = t0.elapsed();
    assert!(send_time < Duration::from_millis(5), "send blocked for {send_time:?}");
    let (mut got_a, mut got_b) = (None, None);
    assert!(until(|| {
        got_a = got_a.take().or_else(|| a.poll());
        got_b = got_b.take().or_else(|| b.poll());
        got_a.is_some() && got_b.is_some()
    }));
    assert_eq!(got_a.unwrap().bytes, Bytes::from_static(b"hello"));
    assert_eq!(got_b.unwrap().bytes.len(), 200_000);
    // Statistics arrive with the other outputs: `events` (called every tick) takes them in.
    assert!(until(|| {
        a.events();
        a.link(kb).state == pe_seams::LinkState::Up && a.link(kb).srtt_ns > 0
    }));
    a.stop().unwrap();
    b.stop().unwrap();
}

/// How much of answers is on its way to a peer is right at any time, though the thread's statistics come only every 100 ms:
/// what was given since the last ones counts, each once, and a small live message in none. Red without it: at once after
/// six answers the handle said 0, and pe-agree, told so every tick, went on answering.
#[test]
fn what_was_just_given_counts_as_owed_before_the_next_statistics() {
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let (ia, ib) = (Identity::from_seed(&[1; 32]), Identity::from_seed(&[2; 32]));
    let (ka, kb) = (MemberKey(ia.public()), MemberKey(ib.public()));
    let sa = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sb = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr_a = sa.local_addr().unwrap();
    let ca = Core::new(Config::new(hello(), true), ia, [1; 32]).unwrap();
    let cb = Core::new(Config::new(hello(), false), ib, [2; 32]).unwrap();
    let mut a = NetHandle::spawn(ca, sa, clock.clone(), 4096).unwrap();
    let mut b = NetHandle::spawn(cb, sb, clock, 4096).unwrap();
    let invite = Invite { tag: [0; 4], id: [5; 8], key: ka.0, expiry_unix_s: u64::MAX, addrs: vec![addr_a], pin: None };
    assert!(b.command(Command::Dial(invite)));
    let mut a_events = Vec::new();
    assert!(until(|| {
        a_events.extend(a.events());
        a_events.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb))
    }));
    let welcome = Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: vec![] };
    assert!(a.command(Command::Admit { peer: kb, welcome }));
    assert!(until(|| {
        a.events();
        a.link(kb).state == pe_seams::LinkState::Up
    }));
    a.send(kb, Lane::Action, Bytes::from_static(b"live"));
    assert_eq!(a.link(kb).answers_owed, 0);
    // Six ticks' worth of answers, with nothing taken in between.
    for n in 1..=6u8 {
        a.send(kb, Lane::Action, Bytes::from(vec![n; 40_000]));
        assert_eq!(a.link(kb).answers_owed, u64::from(n) * 40_000);
    }
    // Of the messages that go before the actions every byte counts at once, small ones too: by it what is told is held back.
    let owed = a.link(kb).protocol_owed;
    a.send(kb, Lane::Protocol, Bytes::from(vec![7; 40_000]));
    a.send(kb, Lane::Protocol, Bytes::from_static(b"small"));
    assert_eq!(a.link(kb).protocol_owed, owed + 40_005);
    let mut got = 0;
    assert!(until(|| {
        a.events();
        got += std::iter::from_fn(|| b.poll()).count();
        // Each once, whether the thread has it yet or not, with a few bytes of framing on a stream.
        assert!(a.link(kb).answers_owed < 6 * 40_020, "{}", a.link(kb).answers_owed);
        got == 9 && a.link(kb).answers_owed == 0 && a.link(kb).protocol_owed == 0
    }));
    a.stop().unwrap();
    b.stop().unwrap();
}

#[test]
fn events_never_drop_a_received_message_and_poll_serves_them_in_order() {
    // Reliable lanes deliver each message once (5.1), so `events`, which drains the whole queue, must keep the
    // messages it passes for `poll` (engine-architect's review of net/app-net f7d31a31).
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let (ia, ib) = (Identity::from_seed(&[1; 32]), Identity::from_seed(&[2; 32]));
    let (ka, kb) = (MemberKey(ia.public()), MemberKey(ib.public()));
    let sa = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sb = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr_a = sa.local_addr().unwrap();
    let ca = Core::new(Config::new(hello(), true), ia, [1; 32]).unwrap();
    let cb = Core::new(Config::new(hello(), false), ib, [2; 32]).unwrap();
    let mut a = NetHandle::spawn(ca, sa, clock.clone(), 4096).unwrap();
    let mut b = NetHandle::spawn(cb, sb, clock, 4096).unwrap();
    let invite = Invite { tag: [0; 4], id: [5; 8], key: ka.0, expiry_unix_s: u64::MAX, addrs: vec![addr_a], pin: None };
    assert!(b.command(Command::Dial(invite)));
    let mut a_events = Vec::new();
    assert!(until(|| {
        a_events.extend(a.events());
        a_events.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb))
    }));
    let welcome = Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: vec![] };
    assert!(a.command(Command::Admit { peer: kb, welcome }));
    let mut welcomed = false;
    assert!(until(|| {
        while let Some(l) = b.poll_lifecycle() {
            welcomed |= matches!(l, Lifecycle::Welcomed { peer, .. } if peer == ka);
        }
        welcomed
    }));

    const N: u32 = 50;
    for i in 0..N {
        b.send(ka, Lane::Action, Bytes::from(i.to_le_bytes().to_vec()));
    }
    // `events` runs before every `poll` round, as in the simulation's step 1, so before the fix it drained (and
    // dropped) whatever had arrived while the test slept.
    let mut seen = Vec::new();
    assert!(until(|| {
        a.events();
        while let Some(r) = a.poll() {
            assert_eq!((r.from, r.lane), (kb, Lane::Action));
            seen.push(u32::from_le_bytes(r.bytes[..].try_into().unwrap()));
        }
        seen.len() >= N as usize
    }));
    assert_eq!(seen, (0..N).collect::<Vec<_>>(), "every message, once, in order");
    a.stop().unwrap();
    b.stop().unwrap();
}

#[test]
fn the_control_end_dials_and_admits_while_the_handles_stay_transports() {
    // app.md 3: the handle goes into the simulation as its `Transport`, and the app keeps a control end for
    // dialling, admission and the lifecycle's outcomes, on a thread of its own.
    fn is_send<T: Send>(_: &T) {}
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let (ia, ib) = (Identity::from_seed(&[1; 32]), Identity::from_seed(&[2; 32]));
    let (ka, kb) = (MemberKey(ia.public()), MemberKey(ib.public()));
    let sa = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sb = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr_a = sa.local_addr().unwrap();
    let ca = Core::new(Config::new(hello(), true), ia, [1; 32]).unwrap();
    let cb = Core::new(Config::new(hello(), false), ib, [2; 32]).unwrap();
    let mut a = NetHandle::spawn(ca, sa, clock.clone(), 4096).unwrap();
    let mut b = NetHandle::spawn(cb, sb, clock, 4096).unwrap();
    let mut ctl_a = a.control().unwrap().expect("the first control() splits it off");
    let mut ctl_b = b.control().unwrap().unwrap();
    assert!(a.control().unwrap().is_none(), "only one control end");
    is_send(&ctl_b);

    // The joiner's control end dials and waits for the welcome on another thread.
    let invite = Invite { tag: [0; 4], id: [5; 8], key: ka.0, expiry_unix_s: u64::MAX, addrs: vec![addr_a], pin: None };
    let joiner = std::thread::spawn(move || {
        assert!(ctl_b.command(Command::Dial(invite)));
        let mut welcomed = false;
        assert!(until(|| {
            while let Some(l) = ctl_b.poll_lifecycle() {
                welcomed |= matches!(l, Lifecycle::Welcomed { peer, .. } if peer == ka);
            }
            welcomed
        }));
        ctl_b
    });
    // The member sees the join request as a handle event (what the simulation drains) and admits through its
    // control end.
    let mut a_events = Vec::new();
    assert!(until(|| {
        a_events.extend(a.events());
        a_events.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb))
    }));
    let welcome = Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: vec![] };
    assert!(ctl_a.command(Command::Admit { peer: kb, welcome }));
    let ctl_b = joiner.join().unwrap();
    assert!(b.poll_lifecycle().is_none(), "outcomes go to the control end once it is split off");

    // Dropping a control end discards later outcomes but stops nothing: messages still flow both ways.
    drop(ctl_a);
    drop(ctl_b);
    b.send(ka, Lane::Action, Bytes::from_static(b"after"));
    a.send(kb, Lane::Protocol, Bytes::from_static(b"back"));
    let (mut got_a, mut got_b) = (None, None);
    assert!(until(|| {
        got_a = got_a.take().or_else(|| a.poll());
        got_b = got_b.take().or_else(|| b.poll());
        got_a.is_some() && got_b.is_some()
    }));
    assert_eq!(got_a.unwrap().bytes, Bytes::from_static(b"after"));
    assert_eq!(got_b.unwrap().bytes, Bytes::from_static(b"back"));
    a.stop().unwrap();
    b.stop().unwrap();
}

#[test]
fn unpolled_lifecycle_outcomes_are_capped_and_a_welcome_survives() {
    // @design-reviewer: `Refused` and `Fault` are caused by whoever connects, so a control end nobody polls must
    // not grow without bound. The joiner (queue 4: 4 in the channel, at most 4 held) is refused N times without
    // polling, then welcomed: it keeps at most 8 outcomes, the welcome among them, and counts the rest.
    const N: usize = 16;
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let (ia, ib) = (Identity::from_seed(&[1; 32]), Identity::from_seed(&[2; 32]));
    let (ka, kb) = (MemberKey(ia.public()), MemberKey(ib.public()));
    let sa = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sb = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr_a = sa.local_addr().unwrap();
    let ca = Core::new(Config::new(hello(), true), ia, [1; 32]).unwrap();
    let cb = Core::new(Config::new(hello(), false), ib, [2; 32]).unwrap();
    let mut a = NetHandle::spawn(ca, sa, clock.clone(), 4096).unwrap();
    let mut b = NetHandle::spawn(cb, sb, clock, 4).unwrap();
    let mut ctl_a = a.control().unwrap().unwrap();
    let mut ctl_b = b.control().unwrap().unwrap();
    let invite = Invite { tag: [0; 4], id: [5; 8], key: ka.0, expiry_unix_s: u64::MAX, addrs: vec![addr_a], pin: None };
    for round in 0..=N {
        assert!(ctl_b.command(Command::Dial(invite.clone())), "round {round}");
        assert!(
            until(|| a.events().iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb))),
            "round {round}: no join request"
        );
        let c = if round < N {
            Command::Refuse { peer: kb, refusal: Refusal { code: CloseCode::NotAdmitted, detail: "not yet".into() } }
        } else {
            Command::Admit {
                peer: kb,
                welcome: Welcome {
                    tags: vec![],
                    line: [9; 32],
                    epoch_ns: 0,
                    rate_hz: 60,
                    members: vec![],
                    agree: vec![],
                },
            }
        };
        assert!(ctl_a.command(c));
        // A's own outcome for this round, then time for the close to reach the joiner before it dials again.
        let mut done = false;
        assert!(until(|| {
            while let Some(l) = ctl_a.poll_lifecycle() {
                done |= matches!(l, Lifecycle::Refused { by_me: true, .. });
            }
            done || round == N
        }));
        std::thread::sleep(Duration::from_millis(150));
    }
    assert!(
        until(|| {
            a.events();
            a.link(kb).state == pe_seams::LinkState::Up
        }),
        "the admitted joiner's link is up"
    );
    // Held outcomes move into the channel as it empties, at the thread's next turn (within MAX_WAIT).
    let mut got = Vec::new();
    let quiet = Instant::now() + Duration::from_millis(600);
    while Instant::now() < quiet {
        while let Some(l) = ctl_b.poll_lifecycle() {
            got.push(l);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    eprintln!("kept {} outcomes, dropped {}", got.len(), ctl_b.lifecycle_dropped());
    let welcomed = got.iter().any(|l| matches!(l, Lifecycle::Welcomed { peer, .. } if *peer == ka));
    let refused = got.iter().filter(|l| matches!(l, Lifecycle::Refused { .. })).count();
    assert!(welcomed, "the welcome survives the cap: {got:?}");
    assert!(got.len() <= 8, "{} outcomes kept", got.len());
    assert!(
        ctl_b.lifecycle_dropped() as usize + refused >= N,
        "dropped {} + kept {refused}",
        ctl_b.lifecycle_dropped()
    );
    assert!(ctl_b.lifecycle_dropped() >= (N - 7) as u64);
    a.stop().unwrap();
    b.stop().unwrap();
}

#[test]
fn the_arrival_callback_fires_when_messages_reach_the_handle() {
    // app.md 3 step 7: the network thread wakes the simulation thread when something arrives.
    use std::sync::atomic::{AtomicUsize, Ordering};
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let (ia, ib) = (Identity::from_seed(&[1; 32]), Identity::from_seed(&[2; 32]));
    let (ka, kb) = (MemberKey(ia.public()), MemberKey(ib.public()));
    let sa = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sb = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr_a = sa.local_addr().unwrap();
    let ca = Core::new(Config::new(hello(), true), ia, [1; 32]).unwrap();
    let cb = Core::new(Config::new(hello(), false), ib, [2; 32]).unwrap();
    let woken = Arc::new(AtomicUsize::new(0));
    let w = woken.clone();
    let arrival: Arrival = Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    });
    let mut a = NetHandle::spawn_with(ca, sa, clock.clone(), 4096, Some(arrival)).unwrap();
    let mut b = NetHandle::spawn(cb, sb, clock, 4096).unwrap();
    let invite = Invite { tag: [0; 4], id: [5; 8], key: ka.0, expiry_unix_s: u64::MAX, addrs: vec![addr_a], pin: None };
    assert!(b.command(Command::Dial(invite)));
    // The join request is an event on a's handle: it wakes.
    assert!(until(|| woken.load(Ordering::Relaxed) > 0));
    let mut joined = false;
    assert!(until(|| {
        joined |= a.events().iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb));
        joined
    }));
    let welcome = Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: vec![] };
    assert!(a.command(Command::Admit { peer: kb, welcome }));
    assert!(until(|| matches!(b.poll_lifecycle(), Some(Lifecycle::Welcomed { .. }))));
    // A message wakes it again.
    let before = woken.load(Ordering::Relaxed);
    b.send(ka, Lane::Action, Bytes::from_static(b"wake"));
    assert!(until(|| woken.load(Ordering::Relaxed) > before));
    assert!(until(|| a.poll().is_some_and(|r| r.bytes == Bytes::from_static(b"wake"))));
    a.stop().unwrap();
    b.stop().unwrap();
}

/// A and B over loopback with B welcomed and the link up at A: (A, B, B's key, A's events so far).
#[test]
fn a_burst_past_a_full_command_queue_is_delayed_never_dropped() {
    // L3 of the v0.1.3 transport audit: the handle used to drop a send the full command queue couldn't take, and
    // raise only `QueueFull`. B's queue holds 2 commands here, so a burst overflows it at once.
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let (ia, ib) = (Identity::from_seed(&[1; 32]), Identity::from_seed(&[2; 32]));
    let (ka, kb) = (MemberKey(ia.public()), MemberKey(ib.public()));
    let sa = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sb = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr_a = sa.local_addr().unwrap();
    let ca = Core::new(Config::new(hello(), true), ia, [1; 32]).unwrap();
    let cb = Core::new(Config::new(hello(), false), ib, [2; 32]).unwrap();
    let mut a = NetHandle::spawn(ca, sa, clock.clone(), 4096).unwrap();
    let mut b = NetHandle::spawn(cb, sb, clock, 2).unwrap();
    let invite = Invite { tag: [0; 4], id: [5; 8], key: ka.0, expiry_unix_s: u64::MAX, addrs: vec![addr_a], pin: None };
    assert!(b.command(Command::Dial(invite)));
    let mut a_events = Vec::new();
    assert!(until(|| {
        a_events.extend(a.events());
        a_events.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb))
    }));
    let welcome = Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: vec![] };
    assert!(a.command(Command::Admit { peer: kb, welcome }));
    let mut welcomed = false;
    assert!(until(|| {
        while let Some(l) = b.poll_lifecycle() {
            welcomed |= matches!(l, Lifecycle::Welcomed { peer, .. } if peer == ka);
        }
        welcomed
    }));

    const N: u32 = 3_000;
    for i in 0..N {
        b.send(ka, Lane::Action, Bytes::from(i.to_le_bytes().to_vec()));
    }
    // B's overflow drains only on B's own calls, a queue's worth (2) at a time, so the burst's pace was this loop's: about
    // 2 messages a pass. With `until`'s 2 ms pause and 5 s, a slow runner failed (macOS debug in tier 2: 726 of 3,000;
    // measured here with a 30 ms pass: 618 at 5 s, the other 2,379 still in B's overflow, all 3,000 by 27 s). So the
    // loop pauses only while the overflow is empty, and the wait goes on while messages arrive or the overflow drains,
    // failing only after 5 s without either (60 s at most). A loss would show as the overflow empty and messages missing
    // with no progress; slowness as the overflow still holding the rest. The progress line says which.
    let mut seen = Vec::new();
    let started = Instant::now();
    let (mut last, mut last_at) = ((0, usize::MAX), Instant::now());
    let mut log = Vec::new();
    while seen.len() < N as usize
        && last_at.elapsed() < Duration::from_secs(5)
        && started.elapsed() < Duration::from_secs(60)
    {
        b.events();
        a.events();
        while let Some(r) = a.poll() {
            seen.push(u32::from_le_bytes(r.bytes[..].try_into().unwrap()));
        }
        let now = (seen.len(), b.overflow_len());
        if now != last {
            (last, last_at) = (now, Instant::now());
        }
        if log.len() < started.elapsed().as_secs() as usize {
            log.push(format!("{} s: {} arrived, {} in B's overflow", log.len() + 1, now.0, now.1));
        }
        if now.1 == 0 {
            std::thread::sleep(Duration::from_millis(2));
        } else {
            std::thread::yield_now();
        }
    }
    eprintln!("burst: {} of {N} in {:?}; {}", seen.len(), started.elapsed(), log.join("; "));
    assert_eq!(
        seen.len(),
        N as usize,
        "{} of {N} arrived, {} still in B's overflow, no progress for {:?}: {}",
        seen.len(),
        b.overflow_len(),
        last_at.elapsed(),
        log.join("; ")
    );
    // Action is delivered once, in any order (3.3): a datagram lost on loopback under the burst comes later.
    seen.sort_unstable();
    assert_eq!(seen, (0..N).collect::<Vec<_>>(), "every message, once");
    assert!(!b.events().iter().any(|e| matches!(e, NetEvent::QueueFull { .. })), "nothing refused");
    a.stop().unwrap();
    b.stop().unwrap();
}

#[test]
fn a_send_to_a_peer_with_no_connection_is_counted() {
    // L1 of the v0.1.3 transport audit: a send to a peer with no link was dropped without a trace.
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let ia = Identity::from_seed(&[1; 32]);
    let stranger = MemberKey(Identity::from_seed(&[3; 32]).public());
    let sa = UdpSocket::bind("127.0.0.1:0").unwrap();
    let ca = Core::new(Config::new(hello(), true), ia, [1; 32]).unwrap();
    let mut a = NetHandle::spawn(ca, sa, clock, 4096).unwrap();
    for _ in 0..3 {
        a.send(stranger, Lane::Action, Bytes::from_static(b"lost"));
    }
    assert!(until(|| a.no_link_drops() == 3), "counted {}", a.no_link_drops());
    a.stop().unwrap();
}

fn linked() -> (NetHandle, NetHandle, MemberKey, Vec<NetEvent>) {
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let (ia, ib) = (Identity::from_seed(&[1; 32]), Identity::from_seed(&[2; 32]));
    let (ka, kb) = (MemberKey(ia.public()), MemberKey(ib.public()));
    let sa = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sb = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr_a = sa.local_addr().unwrap();
    let ca = Core::new(Config::new(hello(), true), ia, [1; 32]).unwrap();
    let cb = Core::new(Config::new(hello(), false), ib, [2; 32]).unwrap();
    let mut a = NetHandle::spawn(ca, sa, clock.clone(), 4096).unwrap();
    let mut b = NetHandle::spawn(cb, sb, clock, 4096).unwrap();
    let invite = Invite { tag: [0; 4], id: [5; 8], key: ka.0, expiry_unix_s: u64::MAX, addrs: vec![addr_a], pin: None };
    assert!(b.command(Command::Dial(invite)));
    let mut a_events = Vec::new();
    assert!(until(|| {
        a_events.extend(a.events());
        a_events.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb))
    }));
    let welcome = Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: vec![] };
    assert!(a.command(Command::Admit { peer: kb, welcome }));
    assert!(until(|| {
        a_events.extend(a.events());
        a_events.iter().any(|e| matches!(e, NetEvent::LinkUp { peer } if *peer == kb))
    }));
    (a, b, kb, a_events)
}

/// Voice (AV1) goes through the voice end only: never to `poll`. Until an end is taken, arriving voice is dropped
/// and counted (@shader-reviewer: with and without a `VoiceEnd`).
#[test]
fn voice_reaches_only_the_voice_end_never_the_transport() {
    let (mut a, mut b, kb, _) = linked();
    let mut vb = b.voice().unwrap().unwrap();
    assert!(b.voice().unwrap().is_none(), "one voice end");
    // A has no voice end yet.
    for i in 0..5u8 {
        assert!(vb.send(TIER_START, Bytes::from(vec![i; 60])));
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(a.poll().is_none(), "voice reached the transport");
    let mut va = a.voice().unwrap().unwrap();
    assert_eq!(va.dropped_in(), 5, "dropped and counted while A had no voice end");
    for i in 0..20u8 {
        assert!(vb.send(TIER_START, Bytes::from(vec![i; 60])));
        assert!(va.send(TIER_START, Bytes::from(vec![i; 61])));
        std::thread::sleep(Duration::from_millis(20));
    }
    let (mut at_a, mut at_b) = (Vec::new(), Vec::new());
    assert!(until(|| {
        while let Some(v) = va.poll() {
            at_a.push(v);
        }
        while let Some(v) = vb.poll() {
            at_b.push(v);
        }
        at_a.len() == 20 && at_b.len() == 20
    }));
    assert!(at_a.iter().all(|v| v.from == kb && v.bytes.len() == 60) && at_b.iter().all(|v| v.bytes.len() == 61));
    assert!(a.poll().is_none() && b.poll().is_none(), "voice reached the transport");
    assert!(!a.events().iter().chain(b.events().iter()).any(|e| matches!(e, NetEvent::QueueFull { .. })));
}

/// Whether A sees B's link go down within `until`'s 5 s, printing how long it took.
fn sees_down(a: &mut NetHandle, kb: MemberKey, mut events: Vec<NetEvent>, how: &str) -> bool {
    let stopped = Instant::now();
    let down = until(|| {
        events.extend(a.events());
        events.iter().any(|e| matches!(e, NetEvent::LinkDown { peer } if *peer == kb))
    });
    println!("{how}: A saw B's link go down: {down}, after {:?}", stopped.elapsed());
    down
}

/// A stopping endpoint closes its connections (code 0, `Left`), so its peer sees the link go down at once instead of
/// after `T_idle` (30 s). The first two-machine run: B's exit left A waiting for the idle timeout (@coordinator-opus).
#[test]
fn a_stopped_endpoint_closes_its_connections_and_the_peer_sees_the_link_go_down() {
    let (mut a, b, kb, events) = linked();
    b.stop().unwrap();
    assert!(sees_down(&mut a, kb, events, "stop"), "A saw no LinkDown within 5 s of B's stop");
    a.stop().unwrap();
}

/// The same when the handle is dropped without `stop`, as pe-app's session drops its transport.
#[test]
fn a_dropped_handle_closes_its_connections_and_the_peer_sees_the_link_go_down() {
    let (mut a, b, kb, events) = linked();
    drop(b);
    assert!(sees_down(&mut a, kb, events, "drop"), "A saw no LinkDown within 5 s of dropping B's handle");
    a.stop().unwrap();
}

/// (One endpoint, E2b) Two sessions of one machine (one identity) on one socket, a mux: B dials the second and C the
/// first, each naming its session's tag, through the one port. Each session sees only its own joiner, admits it, and
/// messages flow on both links. A dial naming a tag nobody holds gets nowhere. The sessions' ends clear their ids.
#[test]
fn two_sessions_on_one_mux_are_each_joined_through_the_one_port_by_their_tags() {
    use pe_net::mux::Mux;
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let mux = Mux::bind("127.0.0.1:0".parse().unwrap(), pe_net_crypto::random::os()).unwrap();
    let at = mux.local_addr().unwrap();
    let ka = MemberKey(Identity::from_seed(&[1; 32]).public());
    let on_mux = |s: pe_net::mux::MuxSession| {
        let mut cfg = Config::new(hello(), true);
        cfg.mux = Some(s.ids());
        let core = Core::new(cfg, Identity::from_seed(&[1; 32]), [1; 32]).unwrap();
        NetHandle::spawn_on(core, s, clock.clone(), 4096, None).unwrap()
    };
    let (s1, s2) = (mux.register(128), mux.register(128));
    let (t1, t2) = (s1.tag(), s2.tag());
    let (mut a1, mut a2) = (on_mux(s1), on_mux(s2));
    let joiner = |seed: u8, tag| {
        let id = Identity::from_seed(&[seed; 32]);
        let k = MemberKey(id.public());
        let core = Core::new(Config::new(hello(), false), id, [seed; 32]).unwrap();
        let mut h = NetHandle::spawn(core, UdpSocket::bind("127.0.0.1:0").unwrap(), clock.clone(), 4096).unwrap();
        assert!(h.command(Command::SetTag { peer: ka, tag }));
        let invite = Invite { tag: [0; 4], id: [5; 8], key: ka.0, expiry_unix_s: u64::MAX, addrs: vec![at], pin: None };
        assert!(h.command(Command::Dial(invite)));
        (h, k)
    };
    let (mut b, kb) = joiner(2, t2);
    let (mut c, kc) = joiner(3, t1);
    let (mut e1, mut e2) = (Vec::new(), Vec::new());
    let asked =
        |e: &[NetEvent], k: MemberKey| e.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == k));
    assert!(until(|| {
        e1.extend(a1.events());
        e2.extend(a2.events());
        asked(&e2, kb) && asked(&e1, kc)
    }));
    assert!(!asked(&e1, kb) && !asked(&e2, kc), "each session sees only its own joiner");
    let welcome = Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: vec![] };
    assert!(a2.command(Command::Admit { peer: kb, welcome: welcome.clone() }));
    assert!(a1.command(Command::Admit { peer: kc, welcome }));
    let welcomed = |h: &mut NetHandle| {
        let mut w = false;
        until(|| {
            while let Some(l) = h.poll_lifecycle() {
                w |= matches!(l, Lifecycle::Welcomed { peer, .. } if peer == ka);
            }
            w
        })
    };
    assert!(welcomed(&mut b) && welcomed(&mut c));
    b.send(ka, Lane::Action, Bytes::from_static(b"to two"));
    c.send(ka, Lane::Action, Bytes::from_static(b"to one"));
    let (mut got1, mut got2) = (None, None);
    assert!(until(|| {
        got1 = got1.take().or_else(|| a1.poll());
        got2 = got2.take().or_else(|| a2.poll());
        got1.is_some() && got2.is_some()
    }));
    assert_eq!(
        (got1.unwrap().bytes, got2.unwrap().bytes),
        (Bytes::from_static(b"to one"), Bytes::from_static(b"to two"))
    );
    // A dial naming a tag nobody holds: nothing on either session.
    let (mut d, kd) = joiner(4, [0xee; 4]);
    std::thread::sleep(Duration::from_millis(500));
    e1.extend(a1.events());
    e2.extend(a2.events());
    assert!(!asked(&e1, kd) && !asked(&e2, kd), "an unknown tag reaches no session");
    assert!(mux.claimed() > 0);
    for h in [a1, a2, b, c] {
        h.stop().unwrap();
    }
    d.events();
    d.stop().unwrap();
    assert_eq!(mux.claimed(), 0, "the sessions' ends cleared their ids");
    assert!(mux.stop());
}

/// (One endpoint; @engine-architect's M1 on a7c55f9df) A session's ids leave with their connections, and a cap
/// bounds them: B is linked to A's session on a mux; then 12 strangers from as many sources each dial A's tag with a
/// pin that isn't A's key, so every handshake fails. Their connections' ids leave as they drain, and the table comes
/// back to what B's link holds. At a cap of that, a new stranger's Initials are dropped and counted, and B's link
/// still carries messages.
#[test]
fn a_flood_of_failed_handshakes_to_a_tag_leaves_the_id_table_bounded() {
    use pe_net::mux::Mux;
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let mux = Mux::bind("127.0.0.1:0".parse().unwrap(), pe_net_crypto::random::os()).unwrap();
    let at = mux.local_addr().unwrap();
    let ka = MemberKey(Identity::from_seed(&[1; 32]).public());
    let s = mux.register(256);
    let tag = s.tag();
    let mut cfg = Config::new(hello(), true);
    cfg.mux = Some(s.ids());
    let mut a = NetHandle::spawn_on(
        Core::new(cfg, Identity::from_seed(&[1; 32]), [1; 32]).unwrap(),
        s,
        clock.clone(),
        4096,
        None,
    )
    .unwrap();
    let dial = |seed: u8, pin: MemberKey| {
        let core = Core::new(Config::new(hello(), false), Identity::from_seed(&[seed; 32]), [seed; 32]).unwrap();
        let mut h = NetHandle::spawn(core, UdpSocket::bind("127.0.0.1:0").unwrap(), clock.clone(), 4096).unwrap();
        assert!(h.command(Command::SetTag { peer: pin, tag }));
        let invite =
            Invite { tag: [0; 4], id: [5; 8], key: pin.0, expiry_unix_s: u64::MAX, addrs: vec![at], pin: None };
        assert!(h.command(Command::Dial(invite)));
        h
    };
    let mut b = dial(2, ka);
    let kb = MemberKey(Identity::from_seed(&[2; 32]).public());
    let mut ev = Vec::new();
    assert!(until(|| {
        ev.extend(a.events());
        ev.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb))
    }));
    let welcome = Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: vec![] };
    assert!(a.command(Command::Admit { peer: kb, welcome }));
    assert!(until(|| {
        ev.extend(a.events());
        ev.iter().any(|e| matches!(e, NetEvent::LinkUp { peer } if *peer == kb))
    }));
    std::thread::sleep(Duration::from_millis(300));
    let linked = mux.claimed();
    assert!(linked > 0, "B's link holds ids");
    let wrong = MemberKey(Identity::from_seed(&[99; 32]).public());
    let strangers: Vec<NetHandle> = (10..22).map(|seed| dial(seed, wrong)).collect();
    // Their handshakes claim ids on A first (a connection's drain takes about three probe timeouts).
    assert!(until(|| mux.claimed() >= linked + 12), "the strangers claimed ids: {}", mux.claimed());
    // Each stranger's handshake fails (A's key isn't the one it pins) and its connection on A drains.
    let mut settled = |n: usize| {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            a.events();
            if mux.claimed() <= n {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    };
    assert!(settled(linked + 2), "the strangers' ids left: {} claimed, B's link held {linked}", mux.claimed());
    for h in strangers {
        h.stop().unwrap();
    }
    // At a cap of what B's link holds, a new connection's Initials are dropped and counted.
    mux.set_cap(mux.claimed());
    let late = dial(30, ka);
    assert!(until(|| mux.capped() > 0), "a new connection past the cap is dropped");
    late.stop().unwrap();
    b.send(ka, Lane::Action, Bytes::from_static(b"still here"));
    let mut got = None;
    assert!(until(|| {
        got = got.take().or_else(|| a.poll());
        got.is_some()
    }));
    assert_eq!(got.unwrap().bytes, Bytes::from_static(b"still here"), "B's link carries on");
    a.stop().unwrap();
    b.stop().unwrap();
    assert_eq!(mux.claimed(), 0);
    assert!(mux.stop());
}

/// A session on `mux` with identity seed 1, as a member.
fn on_mux(mux: &pe_net::mux::Mux, clock: &HostClock) -> (NetHandle, [u8; 4]) {
    let s = mux.register(256);
    let tag = s.tag();
    let mut cfg = Config::new(hello(), true);
    cfg.mux = Some(s.ids());
    let core = Core::new(cfg, Identity::from_seed(&[1; 32]), [1; 32]).unwrap();
    (NetHandle::spawn_on(core, s, clock.clone(), 4096, None).unwrap(), tag)
}

/// (One endpoint; @engine-architect's M on c29421cab) A dial's ids are its own from the moment it is made. A, on a
/// mux with no default session (so a misrouted packet goes nowhere), accepts B, then dials C (as a joiner of C's
/// session, two addresses, one dead, so two dials). B leaves and its link on A drains: fewer ids are claimed, and
/// C's link to A still carries messages, which it couldn't if A's dial to C had been credited to B's link.
#[test]
fn a_dial_s_ids_stay_its_own_when_another_link_drains() {
    use pe_net::mux::Mux;
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let mux = Mux::bind("127.0.0.1:0".parse().unwrap(), pe_net_crypto::random::os()).unwrap();
    let at = mux.local_addr().unwrap();
    let (mut a, tag) = on_mux(&mux, &clock);
    let ka = MemberKey(Identity::from_seed(&[1; 32]).public());
    let welcome = || Welcome { tags: vec![], line: [9; 32], epoch_ns: 0, rate_hz: 60, members: vec![], agree: vec![] };
    let mut ea = Vec::new();
    // B joins A.
    let kb = MemberKey(Identity::from_seed(&[2; 32]).public());
    let core = Core::new(Config::new(hello(), false), Identity::from_seed(&[2; 32]), [2; 32]).unwrap();
    let mut b = NetHandle::spawn(core, UdpSocket::bind("127.0.0.1:0").unwrap(), clock.clone(), 4096).unwrap();
    assert!(b.command(Command::SetTag { peer: ka, tag }));
    let invite = Invite { tag: [0; 4], id: [5; 8], key: ka.0, expiry_unix_s: u64::MAX, addrs: vec![at], pin: None };
    assert!(b.command(Command::Dial(invite)));
    assert!(until(|| {
        ea.extend(a.events());
        ea.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb))
    }));
    assert!(a.command(Command::Admit { peer: kb, welcome: welcome() }));
    assert!(until(|| {
        ea.extend(a.events());
        ea.iter().any(|e| matches!(e, NetEvent::LinkUp { peer } if *peer == kb))
    }));
    // A dials C (a member on a socket of its own): a dead address first, then C's.
    let kc = MemberKey(Identity::from_seed(&[3; 32]).public());
    let sc = UdpSocket::bind("127.0.0.1:0").unwrap();
    let c_at = sc.local_addr().unwrap();
    let core = Core::new(Config::new(hello(), true), Identity::from_seed(&[3; 32]), [3; 32]).unwrap();
    let mut c = NetHandle::spawn(core, sc, clock.clone(), 4096).unwrap();
    let dead = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let invite =
        Invite { tag: [0; 4], id: [6; 8], key: kc.0, expiry_unix_s: u64::MAX, addrs: vec![dead, c_at], pin: None };
    assert!(a.command(Command::Dial(invite)));
    let mut ec = Vec::new();
    assert!(until(|| {
        ec.extend(c.events());
        ec.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == ka))
    }));
    assert!(c.command(Command::Admit { peer: ka, welcome: welcome() }));
    // Two members: each admits the other (6.4).
    assert!(until(|| {
        ea.extend(a.events());
        ea.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kc))
    }));
    assert!(a.command(Command::Admit { peer: kc, welcome: welcome() }));
    assert!(until(|| {
        ec.extend(c.events());
        ea.extend(a.events());
        ec.iter().any(|e| matches!(e, NetEvent::LinkUp { peer } if *peer == ka))
            && ea.iter().any(|e| matches!(e, NetEvent::LinkUp { peer } if *peer == kc))
    }));
    std::thread::sleep(Duration::from_millis(300));
    let both = mux.claimed();
    b.stop().unwrap();
    assert!(
        until(|| {
            a.events();
            mux.claimed() < both
        }),
        "B's link drained and its ids left: {} of {both}",
        mux.claimed()
    );
    // Past the drain, C's packets still route to A.
    std::thread::sleep(Duration::from_millis(500));
    c.send(ka, Lane::Action, Bytes::from_static(b"from C"));
    let mut got = None;
    assert!(
        until(|| {
            got = got.take().or_else(|| a.poll());
            got.is_some()
        }),
        "C's link to A carries on"
    );
    assert_eq!(got.unwrap().bytes, Bytes::from_static(b"from C"));
    a.stop().unwrap();
    c.stop().unwrap();
    assert_eq!(mux.claimed(), 0);
}

/// (One endpoint; @design-reviewer's lockout M on c29421cab) Spoofed-looking Initials that never answer can't fill a
/// session's cap: 40 sources each send A's tag a real first Initial (from a client Core) and nothing more. Past half
/// the cap, A answers unvalidated Initials with a Retry, which holds no connection, so the table stays under the cap
/// and nothing is dropped at it; a real dialer then still joins, through the Retry.
#[test]
fn half_open_initials_from_many_sources_never_fill_the_cap_and_a_real_dialer_joins() {
    use pe_net::mux::Mux;
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let mux = Mux::bind("127.0.0.1:0".parse().unwrap(), pe_net_crypto::random::os()).unwrap();
    mux.set_cap(16);
    let at = mux.local_addr().unwrap();
    let (mut a, tag) = on_mux(&mux, &clock);
    let ka = MemberKey(Identity::from_seed(&[1; 32]).public());
    let invite = Invite { tag: [0; 4], id: [5; 8], key: ka.0, expiry_unix_s: u64::MAX, addrs: vec![at], pin: None };
    let mut peak = 0;
    for seed in 10..50u8 {
        let mut core = Core::new(Config::new(hello(), false), Identity::from_seed(&[seed; 32]), [seed; 32]).unwrap();
        core.note_tag(ka, tag);
        core.dial(clock(), &invite);
        let source = UdpSocket::bind("127.0.0.1:0").unwrap();
        while let Some(t) = core.poll_transmit() {
            source.send_to(&t.bytes, t.to).unwrap();
        }
        std::thread::sleep(Duration::from_millis(5));
        a.events();
        peak = peak.max(mux.claimed());
    }
    std::thread::sleep(Duration::from_millis(200));
    a.events();
    peak = peak.max(mux.claimed());
    assert!(peak < 16, "the table stayed under the cap: peak {peak}");
    assert_eq!(mux.capped(), 0, "nothing was dropped at the cap");
    // A real dialer, through the Retry.
    let kb = MemberKey(Identity::from_seed(&[2; 32]).public());
    let core = Core::new(Config::new(hello(), false), Identity::from_seed(&[2; 32]), [2; 32]).unwrap();
    let mut b = NetHandle::spawn(core, UdpSocket::bind("127.0.0.1:0").unwrap(), clock.clone(), 4096).unwrap();
    assert!(b.command(Command::SetTag { peer: ka, tag }));
    assert!(b.command(Command::Dial(invite)));
    let mut ev = Vec::new();
    assert!(
        until(|| {
            ev.extend(a.events());
            ev.iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == kb))
        }),
        "a real dialer still reaches A: {} claimed",
        mux.claimed()
    );
    a.stop().unwrap();
    b.stop().unwrap();
}

/// (Private, transport.md 6.10) An unlisted card (a Private domain's) answers no status query on the mux, tagless or
/// naming its tag; listed again, it answers. The ask (`pe-here/1`) is the only way to it.
#[test]
fn an_unlisted_card_answers_no_status_query_on_the_mux() {
    use pe_net::mux::Mux;
    use pe_net::status::{decode_reply, encode_query};
    use pe_net_crypto::status::Visibility;
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let mux = Mux::bind("127.0.0.1:0".parse().unwrap(), pe_net_crypto::random::os()).unwrap();
    let at = mux.local_addr().unwrap();
    let (mut a, tag) = on_mux(&mux, &clock);
    let asker = UdpSocket::bind("127.0.0.1:0").unwrap();
    asker.set_nonblocking(true).unwrap();
    // No socket timeout anywhere (tests/no_socket_timeouts.rs): a non-blocking socket, polled.
    let answered = |nonce: u8, t: Option<[u8; 4]>| {
        asker.send_to(&encode_query([nonce; 8], t), at).unwrap();
        let end = Instant::now() + Duration::from_millis(300);
        let mut buf = [0u8; 2048];
        while Instant::now() < end {
            if let Ok((n, _)) = asker.recv_from(&mut buf) {
                return decode_reply(&buf[..n]).is_some_and(|(got, _, _)| got == [nonce; 8]);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    };
    let card = Some((b"A's card".to_vec(), Visibility::Lan));
    assert!(a.command(Command::SetStatusListed(card.clone(), false)));
    std::thread::sleep(Duration::from_millis(100));
    assert!(!answered(1, None), "unlisted: no tagless answer");
    assert!(!answered(2, Some(tag)), "unlisted: no answer naming its tag");
    assert!(a.command(Command::SetStatusListed(card, true)));
    assert!(until(|| answered(3, None)), "listed again, it answers");
    a.stop().unwrap();
    assert!(mux.stop());
}

/// (Private, transport.md 6.10; @design-reviewer's M1) Over raw UDP to a real mux with a present session: a client's
/// Initial naming the reserved tag gets no datagram back unless its first id proves the dialler knows this machine's
/// key, so a prober with only an address hears nothing. The same dial pinning the right key is answered.
#[test]
fn a_tag_0_initial_without_the_proof_hears_nothing() {
    use pe_net::mux::Mux;
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let mux = Mux::bind("127.0.0.1:0".parse().unwrap(), pe_net_crypto::random::os()).unwrap();
    let at = mux.local_addr().unwrap();
    let (a, tag) = on_mux(&mux, &clock);
    mux.set_default(Some(tag));
    let key = MemberKey(Identity::from_seed(&[1; 32]).public());
    mux.set_here_key(Some(key.0));
    // The datagrams that come back to a dial of `pin` from a socket of its own, within half a second.
    let answered = |pin: MemberKey, seed: u8| -> usize {
        let mut c = Core::new(Config::new(hello(), false), Identity::from_seed(&[seed; 32]), [seed; 32]).unwrap();
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        s.set_nonblocking(true).unwrap();
        assert!(c.dial_here(clock(), 1, at, pin));
        while let Some(t) = c.poll_transmit() {
            s.send_to(&t.bytes, t.to).unwrap();
        }
        let end = Instant::now() + Duration::from_millis(500);
        let (mut got, mut buf) = (0, [0u8; 2048]);
        while Instant::now() < end {
            if s.recv_from(&mut buf).is_ok() {
                got += 1;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        got
    };
    assert_eq!(answered(MemberKey([9; 32]), 3), 0, "a proof for another key: silence");
    assert!(answered(key, 4) > 0, "the proof for this machine's key: answered");
    mux.set_here_key(None);
    assert_eq!(answered(key, 5), 0, "no key set: no ask is taken");
    a.stop().unwrap();
    assert!(mux.stop());
}
