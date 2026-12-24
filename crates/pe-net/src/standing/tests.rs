use std::collections::BTreeSet;

use pe_net_crypto::random::os;

use super::*;

/// One game: its core, where it is, and whether its home router lets in only what it asked for.
struct Game {
    core: Standing,
    addr: SocketAddr,
    /// A packet gets in only from an address this game sent to in the last 30 s.
    router: bool,
    /// Its packets go nowhere: a crash, or a cable pulled out.
    gone: bool,
}

struct Net {
    games: Vec<Game>,
    now: HostTime,
    flight: Vec<(HostTime, SocketAddr, SocketAddr, Vec<u8>)>,
    /// When a game last sent from one address to another.
    sent: BTreeMap<(SocketAddr, SocketAddr), HostTime>,
    /// Every packet sent, by its ends.
    count: BTreeMap<(SocketAddr, SocketAddr), usize>,
}

const DELAY: Duration = Duration::from_millis(20);
const ROUTER: Duration = Duration::from_secs(30);
const AB: [u8; 32] = [0xab; 32];

fn at(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

impl Net {
    fn new() -> Net {
        Net {
            games: vec![],
            now: HostTime(1_000_000_000),
            flight: vec![],
            sent: BTreeMap::new(),
            count: BTreeMap::new(),
        }
    }

    fn core(seed: u8) -> Standing {
        let ids = MuxIds::standalone(STANDING, os()).unwrap();
        Standing::new(Identity::from_seed(&[seed; 32]), ids, os(), [seed; 32]).unwrap()
    }

    fn add(&mut self, seed: u8, addr: &str) -> usize {
        self.games.push(Game { core: Net::core(seed), addr: at(addr), router: false, gone: false });
        self.games.len() - 1
    }

    fn key(&self, i: usize) -> PeerId {
        self.games[i].core.me()
    }

    /// `i` keeps a connection with each of `with` over `secret`, knowing where they are if `finds`.
    fn know(&mut self, i: usize, with: &[usize], secret: [u8; 32], finds: bool) {
        let peers = with.iter().map(|j| Peer {
            key: self.key(*j),
            secrets: vec![secret],
            addrs: if finds { vec![self.games[*j].addr] } else { vec![] },
        });
        let peers = peers.collect();
        let now = self.now;
        self.games[i].core.set_peers(now, peers);
    }

    fn up(&self, i: usize, j: usize) -> Option<Up> {
        self.games[i].core.up().get(&self.key(j)).cloned()
    }

    fn open(&self, i: usize) -> usize {
        self.games[i].core.conns.values().filter(|c| !c.closed).count()
    }

    fn say(&mut self, i: usize, j: usize, what: &str) {
        let (now, k) = (self.now, self.key(j));
        assert!(self.games[i].core.say(now, &k, what.as_bytes().to_vec(), None));
    }

    fn heard(&self, i: usize, j: usize) -> Option<String> {
        Some(String::from_utf8_lossy(&self.up(i, j)?.said?).into_owned())
    }

    /// Run for `d`, from one thing that happens to the next.
    fn run(&mut self, d: Duration) {
        let end = self.now.plus(d);
        loop {
            for g in &mut self.games {
                while let Some(t) = g.core.poll_transmit() {
                    if !g.gone {
                        self.sent.insert((g.addr, t.to), self.now);
                        *self.count.entry((g.addr, t.to)).or_default() += 1;
                        self.flight.push((self.now.plus(DELAY), g.addr, t.to, t.bytes));
                    }
                }
            }
            let next = self.games.iter_mut().filter(|g| !g.gone).filter_map(|g| g.core.poll_timeout());
            let next = next.chain(self.flight.iter().map(|f| f.0)).min().unwrap_or(end);
            if next > end {
                self.now = end;
                return;
            }
            // Never twice at one moment, so a core that asks for the past can't stop the clock.
            self.now = next.max(self.now.plus(Duration::from_micros(100)));
            let now = self.now;
            for g in self.games.iter_mut().filter(|g| !g.gone) {
                if g.core.poll_timeout().is_some_and(|t| t <= now) {
                    g.core.handle_timeout(now);
                }
            }
            let (due, later) = std::mem::take(&mut self.flight).into_iter().partition::<Vec<_>, _>(|f| f.0 <= now);
            self.flight = later;
            for (_, from, to, bytes) in due {
                let let_in = self.lets_in(to, from);
                if let Some(g) = self.games.iter_mut().find(|g| g.addr == to && !g.gone)
                    && let_in
                {
                    g.core.handle_datagram(now, from, &bytes);
                }
            }
        }
    }

    /// Whether what `from` sends to `to` now gets past `to`'s router.
    fn lets_in(&self, to: SocketAddr, from: SocketAddr) -> bool {
        !self.games.iter().any(|g| g.addr == to && g.router)
            || self.sent.get(&(to, from)).is_some_and(|t| self.now < t.plus(ROUTER))
    }
}

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

/// A and B, each with the other's address, over [`AB`].
fn two() -> (Net, usize, usize) {
    let mut n = Net::new();
    let (a, b) = (n.add(1, "192.0.2.1:24642"), n.add(2, "198.51.100.2:24642"));
    n.know(a, &[b], AB, true);
    n.know(b, &[a], AB, true);
    (n, a, b)
}

/// Both look for each other at once: one connection is left, the same one for both, and each has what the other said
/// last, also what was said before the link was up.
#[test]
fn two_games_that_find_each_other_keep_one_connection_and_the_last_word_of_each() {
    let (mut n, a, b) = two();
    n.say(a, b, "one");
    n.run(secs(3));
    let (ab, ba) = (n.up(a, b).expect("A's link"), n.up(b, a).expect("B's link"));
    assert_eq!((n.open(a), n.open(b)), (1, 1), "one connection");
    assert_ne!(ab.mine, ba.mine, "and it is the same one");
    assert_eq!((ab.at, ab.seen_at, ba.seen_at), (n.games[b].addr, n.games[a].addr, n.games[b].addr));
    assert_eq!((n.heard(b, a).as_deref(), n.heard(a, b)), (Some("one"), None));
    for w in ["two", "three", "four"] {
        n.say(a, b, w);
    }
    n.say(b, a, "yes");
    n.run(secs(3));
    assert_eq!((n.heard(b, a).as_deref(), n.heard(a, b).as_deref()), (Some("four"), Some("yes")));
    let too_long = vec![0; MAX_SAY + 1];
    let (now, k) = (n.now, n.key(b));
    assert!(!n.games[a].core.say(now, &k, too_long.clone(), None), "over the bound");
    let ip = n.games[b].addr.ip();
    assert!(!n.games[a].core.say(now, &k, vec![], Some((ip, too_long))), "over the bound");
}

/// What A says for B's address stays there: once B is on another network, whether its link moves along or it dials again
/// while A still thinks the old link is up, B is told what holds anywhere, and never the rest.
#[test]
fn what_is_said_for_an_address_goes_nowhere_else() {
    for redials in [true, false] {
        let (mut n, a, b) = two();
        // B's dial is the link, so it is the one that can move.
        n.know(a, &[b], AB, false);
        let (now, k, ip) = (n.now, n.key(b), n.games[b].addr.ip());
        assert!(n.games[a].core.say(now, &k, b"anywhere".to_vec(), Some((ip, b"at home".to_vec()))));
        n.run(secs(3));
        assert_eq!(n.heard(b, a).as_deref(), Some("at home"));
        n.games[b].addr = at("203.0.113.77:24642");
        if redials {
            let game = n.games[b].core.game;
            n.games[b].core = Net::core(2);
            n.games[b].core.game = game;
            n.know(b, &[a], AB, true);
        }
        let mut heard = BTreeSet::new();
        for _ in 0..600 {
            n.run(Duration::from_millis(100));
            heard.extend(n.heard(b, a));
        }
        assert_eq!(n.heard(b, a).as_deref(), Some("anywhere"), "redials {redials}");
        assert!(!redials || !heard.contains("at home"), "the new link was told what was meant for the old address");
    }
}

/// Someone who knows the key and the address, but no secret of the pair, hears nothing at all: not a packet.
#[test]
fn a_game_answers_nobody_without_a_secret_of_the_pair() {
    let (mut n, a, b) = two();
    n.run(secs(3));
    let c = n.add(3, "203.0.113.3:24642");
    for secret in [[0; 32], [0xcd; 32]] {
        n.know(c, &[a], secret, true);
        n.run(secs(60));
    }
    assert!(n.count[&(n.games[c].addr, n.games[a].addr)] > 4, "C asked");
    assert_eq!(n.count.get(&(n.games[a].addr, n.games[c].addr)), None, "and A said nothing");
    assert!(n.games[a].core.dropped() > 0);
    // Someone with the pair's secret but another key is told apart by the key.
    n.know(c, &[a], AB, true);
    n.run(secs(60));
    assert!(n.up(a, c).is_none() && n.up(c, a).is_none());
    assert!(n.up(a, b).is_some(), "B's link stands");
    // A garbled first packet of a connection isn't answered either.
    let (now, from) = (n.now, n.games[c].addr);
    let mut junk = vec![0xc0, 0, 0, 0, 1, 20];
    junk.extend_from_slice(&STANDING);
    junk.resize(1200, 7);
    n.games[a].core.handle_datagram(now, from, &junk);
    assert!(n.games[a].core.poll_transmit().is_none());
}

/// B sits behind a router that lets in only what it asked for, and A can't find B. B's link keeps the way back open:
/// after an hour in which nobody said anything, A's packets still reach B, from any connection of A's socket.
#[test]
fn a_quiet_link_keeps_the_way_back_through_a_router_open() {
    let (mut n, a, b) = two();
    n.games[b].router = true;
    n.run(secs(3));
    for _ in 0..360 {
        n.run(secs(10));
        assert!(n.lets_in(n.games[b].addr, n.games[a].addr), "the router forgot the way");
    }
    n.say(a, b, "come over");
    n.run(secs(3));
    assert_eq!(n.heard(b, a).as_deref(), Some("come over"));
    let (out, back) = (n.count[&(n.games[b].addr, n.games[a].addr)], n.count[&(n.games[a].addr, n.games[b].addr)]);
    assert!(out + back < 1200, "an idle hour is cheap: {out} + {back} packets");
}

/// The one behind the router dials and the other can only wait: the link comes all the same, and the one it dialled is
/// the one that stays when both can dial, since nobody has reached that machine.
#[test]
fn the_link_dialled_by_the_one_nobody_can_reach_is_kept() {
    // The rule by key alone would keep the lower key's, so each player is tried on both sides.
    for (open, hidden) in [(1, 2), (2, 1)] {
        let mut n = Net::new();
        let (a, b) = (n.add(open, "192.0.2.1:24642"), n.add(hidden, "198.51.100.2:24642"));
        // Someone reached A from outside before, so A knows it can be.
        let c = n.add(3, "203.0.113.3:24642");
        n.know(a, &[c], [1; 32], false);
        n.know(c, &[a], [1; 32], true);
        n.run(secs(3));
        assert!(n.up(a, c).is_some_and(|u| !u.mine));
        n.know(a, &[b], AB, true);
        n.know(b, &[a], AB, true);
        n.run(secs(3));
        assert_eq!((n.open(b), n.up(b, a).map(|u| u.mine)), (1, Some(true)), "B's own dial stays");
        assert_eq!(n.up(a, b).map(|u| u.mine), Some(false));
    }
}

/// A's game crashes and starts again: B still thinks the old link is up, yet has the new one within seconds, not after
/// the 90 s in which the old one would end. The same when A's network drops it and the same game dials again.
#[test]
fn a_link_that_is_dead_without_knowing_it_gives_way_to_the_new_one() {
    for restarted in [true, false] {
        let (mut n, a, b) = two();
        n.run(secs(3));
        n.say(b, a, "hello");
        n.games[a].gone = true;
        n.run(secs(5));
        assert!(n.up(b, a).is_some(), "B can't know yet");
        let core = Net::core(1);
        let game = n.games[a].core.game;
        n.games[a] = Game { core, addr: at("192.0.2.9:24642"), router: false, gone: false };
        if !restarted {
            n.games[a].core.game = game;
        }
        n.know(a, &[b], AB, true);
        n.run(T_PROBE + secs(3));
        assert_eq!(n.up(b, a).map(|u| u.at), Some(n.games[a].addr), "restarted {restarted}: the new link counts");
        assert_eq!((n.open(a), n.heard(a, b).as_deref()), (1, Some("hello")), "and has the last word");
    }
}

/// The same player's second game (another PC, or a second copy) waits while the first one is linked, and is linked once
/// that one stops. The first one's link never flickers.
#[test]
fn a_second_game_under_the_same_key_waits_for_the_first_one_s_link_to_end() {
    let (mut n, a, b) = two();
    // Both games find B, and B finds neither, so nothing but the game tells their connections apart.
    n.know(b, &[a], AB, false);
    n.run(secs(3));
    let a2 = n.add(1, "203.0.113.1:24642");
    n.know(a2, &[b], AB, true);
    for _ in 0..100 {
        n.run(secs(1));
        assert_eq!(n.up(b, a).map(|u| u.at), Some(n.games[a].addr), "the first one stays");
    }
    assert!(n.up(a2, b).is_none());
    let now = n.now;
    n.games[a].core.close_all(now);
    n.run(secs(1));
    assert!(n.up(b, a).is_none(), "goodbye is heard at once");
    n.run(SLOW + secs(30));
    assert_eq!(n.up(b, a2).map(|u| u.at), Some(n.games[a2].addr));
}

/// Taken off the list, a player is told goodbye like anyone when a game stops, and hears nothing from then on.
#[test]
fn someone_taken_off_the_list_hears_goodbye_and_then_nothing() {
    let (mut n, a, b) = two();
    n.run(secs(3));
    n.know(a, &[], AB, true);
    n.run(secs(1));
    assert!(n.up(b, a).is_none() && n.open(a) == 0);
    n.run(secs(10));
    let before = n.count[&(n.games[a].addr, n.games[b].addr)];
    n.run(secs(600));
    assert_eq!(n.count[&(n.games[a].addr, n.games[b].addr)], before, "silence");
    assert!(n.count[&(n.games[b].addr, n.games[a].addr)] > 10, "though B went on looking");
}

/// A friend who isn't there costs little: tries every 15 s for two minutes, then ever fewer, one an hour at last. The
/// page that shows them makes one try at once.
#[test]
fn someone_who_isnt_there_is_looked_for_ever_less_often() {
    let mut n = Net::new();
    let (a, b) = (n.add(1, "192.0.2.1:24642"), n.add(2, "198.51.100.2:24642"));
    n.games[b].gone = true;
    n.know(a, &[b], AB, true);
    let tries = |n: &mut Net, d: Duration| {
        let mut seen = BTreeSet::new();
        let end = n.now.plus(d);
        while n.now < end {
            n.run(secs(1));
            seen.extend(n.games[a].core.conns.iter().filter(|(_, c)| !c.closed).map(|(_, c)| c.since));
        }
        seen.len()
    };
    let first = tries(&mut n, QUICK_FOR);
    assert!((7..=9).contains(&first), "{first} tries in the first two minutes");
    let hour = tries(&mut n, secs(3600));
    assert!((3..=6).contains(&hour), "{hour} in the hour after");
    let later = tries(&mut n, secs(5 * 3600));
    assert!((4..=6).contains(&later), "{later} in the five hours after that");
    let now = n.now;
    n.games[a].core.look(now);
    assert_eq!(tries(&mut n, secs(2)), 1, "asked to look, it looks");
}

/// Of the secrets a pair may share, one the other side has forgotten isn't the end: the next try says the next one.
#[test]
fn a_forgotten_secret_is_followed_by_the_other_one() {
    let mut n = Net::new();
    let (a, b) = (n.add(1, "192.0.2.1:24642"), n.add(2, "198.51.100.2:24642"));
    let peer = Peer { key: n.key(b), secrets: vec![[9; 32], AB], addrs: vec![n.games[b].addr] };
    assert!(format!("{peer:?}").contains("2 secrets"), "only how many there are is ever printed");
    let now = n.now;
    n.games[a].core.set_peers(now, vec![peer]);
    n.know(b, &[a], AB, false);
    n.run(secs(5));
    assert!(n.up(a, b).is_none());
    n.run(QUICK);
    assert!(n.up(a, b).is_some() && n.up(b, a).is_some());
}

/// The hello round-trips for both kinds of address, takes a later build's extra bytes, and a short one is a fault.
#[test]
fn a_hello_round_trips() {
    for a in ["192.0.2.1:24642", "[2001:db8::1]:9"] {
        let h = Hello { game: [3; 8], unreached: true, you_at: at(a) };
        let mut b = h.encode();
        assert_eq!(Hello::decode(&b), Some(h));
        for i in 0..b.len() {
            assert_eq!(Hello::decode(&b[..i]), None, "{i} bytes");
        }
        b.push(9);
        assert_eq!(Hello::decode(&b), Some(h));
    }
}

/// On a real socket: there is one place for these connections, it doesn't count as a session, and when the socket is given
/// up the thread leaves by itself, so that the same port can be opened again.
#[test]
fn a_socket_that_is_given_up_is_let_go_of() {
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    let mux = crate::mux::Mux::bind(at("127.0.0.1:0"), os()).unwrap();
    let place = mux.register_standing(Handle::QUEUE).expect("the one place");
    let h = Handle::spawn(Identity::from_seed(&[7; 32]), place, clock).unwrap();
    assert!(mux.register_standing(1).is_none(), "taken");
    let session = mux.register(4);
    assert!(!mux.idle() && h.running());
    drop(session);
    assert!(mux.idle(), "nobody but the standing connections");
    let addr = mux.local_addr().unwrap();
    mux.retire();
    drop(mux);
    let end = Instant::now() + secs(20);
    while crate::mux::Mux::bind(addr, os()).is_err() {
        assert!(Instant::now() < end, "the port is still taken");
        std::thread::sleep(Duration::from_millis(20));
    }
}
