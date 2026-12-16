//! The card keeper (M2's domain browser B5, option (a) on one condition: @coordinator-opus's revision 2 of
//! browser-eng's plan, the rules @engine-architect's). A machine's first session binds [`crate::address::PORT`] and a
//! later one a port of the OS's choice, so the session holding the well-known port can end while others stay
//! connected. The keeper then holds that port for the process and answers status queries there with the present
//! session's card, which names the present port (`crate::address`, "Present at"), so a join by address and a Recent
//! row still find the player.
//!
//! 1. **Its visibility follows the present session's:** it answers with the card the present session last set
//!    ([`Presence::card`]), to the sources that card's visibility takes, and answers nothing while that session has
//!    no card (Closed), so where the player is stays unsaid. A join still meets the present session's own inviter.
//! 2. **It never signs:** it forwards the present session's signed bytes as they are, ticket and pin included, so a
//!    card it answers with is at most as old as the one that session set, and its ticket's 2 minutes hold.
//! 3. **It lets go at once** ([`Keeper::release`]): when a new session is to bind the port, the manager releases the
//!    keeper, and the port is free when that returns (UDP: no wait).
//! 4. **It handles no QUIC:** status answering is plain functions (`pe_net::status`), so no endpoint runs here.
//!    Anything that isn't a whole status query, such as the ended session's peers' QUIC packets, is dropped
//!    unanswered (no stateless reset, as pe-net's Core never sends one for a status datagram).
//!
//! Its replies are limited as a session's are (`pe_net::status::Limiter`, transport.md 6.8).

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pe_net::status::{LimitParams, Limiter, decode_query, encode_reply};
use pe_net::udp::UdpReader;
use pe_net_crypto::status::Visibility as CardVisibility;
use pe_seams::HostTime;

use crate::address::Presence;

/// How long the keeper's thread waits for a datagram before it looks at its stop flag again.
const POLL: Duration = Duration::from_millis(100);

/// What the keeper did with the datagrams it got.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Queries answered with the present session's card.
    pub answered: u64,
    /// Queries over the reply limits.
    pub limited: u64,
    /// Everything else: not a query (QUIC included), no card, or a source the card's visibility doesn't take.
    pub dropped: u64,
}

/// The keeper on its port (module doc).
pub struct Keeper {
    local: SocketAddr,
    stop: Arc<AtomicBool>,
    counts: Arc<Mutex<Counts>>,
    thread: Option<JoinHandle<bool>>,
}

impl Keeper {
    /// Bind `listen` and answer there for `presence`'s present session, on a thread of its own.
    pub fn start(listen: SocketAddr, presence: Arc<Presence>) -> io::Result<Keeper> {
        let socket = Arc::new(UdpSocket::bind(listen)?);
        let local = socket.local_addr()?;
        // No receive timeout on the socket (pe_net::udp: on Windows one could write into this thread's stack).
        let reader = UdpReader::spawn(&socket, "keeper-rx", 64)?;
        let stop = Arc::new(AtomicBool::new(false));
        let counts = Arc::new(Mutex::new(Counts::default()));
        let (s, c) = (stop.clone(), counts.clone());
        let thread = std::thread::Builder::new()
            .name("pe-card-keeper".into())
            .spawn(move || serve(&socket, reader, &presence, &s, &c))?;
        crate::out!("keeper: holding {local} for the present session's card");
        Ok(Keeper { local, stop, counts, thread: Some(thread) })
    }

    /// The address it holds.
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// What it did so far.
    pub fn counts(&self) -> Counts {
        *self.counts.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stop it and let go of its port (rule 3): `true` once its thread ended and the port is free.
    pub fn release(mut self) -> bool {
        self.halt()
    }

    fn halt(&mut self) -> bool {
        let Some(t) = self.thread.take() else { return true };
        self.stop.store(true, Ordering::Release);
        let ended = t.join().unwrap_or(false);
        crate::out!("keeper: let go of {}{}", self.local, if ended { "" } else { " (its reader still runs)" });
        ended
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.halt();
    }
}

/// The thread: each datagram answered or dropped ([`answer`]), until the stop; then its reader stops, and the socket
/// goes with this thread's last reference to it.
/// `true` once its reader has ended too (`UdpReader::stop`), so the socket is closed when this thread returns.
fn serve(
    socket: &UdpSocket,
    reader: UdpReader,
    presence: &Presence,
    stop: &AtomicBool,
    counts: &Mutex<Counts>,
) -> bool {
    let start = Instant::now();
    let mut limiter = Limiter::new(LimitParams::default());
    while !stop.load(Ordering::Acquire) {
        let Ok(d) = reader.recv_timeout(POLL) else { continue };
        if stop.load(Ordering::Acquire) {
            break;
        }
        let now = HostTime(i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX));
        let mut c = counts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(reply) = answer(&mut limiter, &mut c, now, d.from, &d.data, presence.card()) {
            let _ = socket.send_to(&reply, d.from);
        }
        drop(c);
        reader.recycle(d.data);
    }
    reader.stop()
}

/// The reply to `data` from `from` (module doc, rules 1, 2 and 4): the present session's `card` as it is, to a whole
/// query from a source its visibility takes, within the limits; `None` for anything else, counted.
fn answer(
    limiter: &mut Limiter,
    counts: &mut Counts,
    now: HostTime,
    from: SocketAddr,
    data: &[u8],
    card: Option<(Vec<u8>, CardVisibility)>,
) -> Option<Vec<u8>> {
    let reply = match (card, decode_query(data)) {
        (Some((card, vis)), Some(nonce)) if vis.admits(from.ip()) => {
            if !limiter.allow(now, from) {
                counts.limited += 1;
                return None;
            }
            encode_reply(nonce, &card)
        }
        _ => None,
    };
    match &reply {
        Some(_) => counts.answered += 1,
        None => counts.dropped += 1,
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::{Found, Opener, query};
    use pe_net::status::{decode_reply, encode_query};
    use pe_net_crypto::identity::Identity;
    use pe_net_crypto::status::{Present, StatusCard};
    use pe_seams::{LineId, MemberKey};
    use pe_world::components::Visibility;

    const WAIT: Duration = Duration::from_millis(400);

    fn loopback() -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 0))
    }

    /// A machine's session on `port`, present in `presence`'s view or not, with its card at `vis` set (its opener's
    /// tick) and published.
    fn session(seed: u8, presence: &Arc<Presence>, port: u16, vis: Visibility) -> (Opener, MemberKey) {
        let s = [seed; 32];
        let me = MemberKey(Identity::from_seed(&s).public());
        let mut o = Opener::new(s, me, LineId::origin(), format!("domain on {port}"));
        o.set_presence(presence.clone(), port);
        let facts = crate::address::Facts {
            visibility: vis,
            reach: vis.split().0,
            browsable: false,
            members: vec![me],
            admins: vec![me],
            epoch: 0,
            joining: false,
        };
        o.tick(HostTime(0), crate::net::unix_now(), facts);
        (o, me)
    }

    fn card_at(at: SocketAddr) -> Option<StatusCard> {
        query(at, WAIT).ok().map(|f: Found| f.card)
    }

    /// Rules 1 and 2: the keeper answers with the present session's signed bytes as they are, follows its next card,
    /// and answers nothing while it has none (Closed, or no session present).
    #[test]
    fn the_keeper_answers_with_the_present_session_s_own_card_and_nothing_without_one() {
        let presence = Arc::new(Presence::default());
        let keeper = Keeper::start(loopback(), presence.clone()).unwrap();
        let at = keeper.local_addr();
        assert_eq!(card_at(at), None, "no session present: nothing answers");
        // The present session, on its own port off 24642: its card names that port.
        presence.set(Some(50_001));
        let (mut o, me) = session(1, &presence, 50_001, Visibility::Lan);
        let (bytes, vis) = presence.card().expect("the present session's card");
        assert_eq!(vis, CardVisibility::Lan);
        let got = card_at(at).expect("the keeper answers");
        assert_eq!(got, StatusCard::verify(&bytes).unwrap(), "the same signed card, never re-signed");
        assert_eq!((MemberKey(got.key), got.present), (me, Some(Present::Here(50_001))));
        // Closed: the present session's card goes, and the keeper says nothing.
        let closed = crate::address::Facts {
            visibility: Visibility::Closed,
            reach: pe_world::components::Reach::Lan,
            browsable: false,
            members: vec![me],
            admins: vec![me],
            epoch: 0,
            joining: false,
        };
        o.tick(HostTime(2_000_000_000), crate::net::unix_now(), closed);
        assert_eq!(presence.card(), None);
        assert_eq!(card_at(at), None, "Closed: the keeper answers nothing");
        assert!(keeper.counts().answered >= 1 && keeper.counts().dropped >= 1, "{:?}", keeper.counts());
        assert!(keeper.release());
    }

    /// Rule 1, by source: a LAN card goes to LAN and VPN sources only, as a session's own does.
    #[test]
    fn the_keeper_answers_only_the_sources_the_card_s_visibility_takes() {
        let mut limiter = Limiter::new(LimitParams::default());
        let mut counts = Counts::default();
        let q = encode_query([5; 8]);
        let card = |v| Some((b"card".to_vec(), v));
        let lan: SocketAddr = "192.168.1.20:4000".parse().unwrap();
        let wan: SocketAddr = "8.8.8.8:4000".parse().unwrap();
        let r = answer(&mut limiter, &mut counts, HostTime(0), lan, &q, card(CardVisibility::Lan)).unwrap();
        assert_eq!(decode_reply(&r), Some(([5; 8], &b"card"[..])));
        assert_eq!(answer(&mut limiter, &mut counts, HostTime(0), wan, &q, card(CardVisibility::Lan)), None);
        assert!(answer(&mut limiter, &mut counts, HostTime(0), wan, &q, card(CardVisibility::Internet)).is_some());
        assert_eq!(counts, Counts { answered: 2, limited: 0, dropped: 1 });
    }

    /// Rule 3: once released, its port binds at once.
    #[test]
    fn the_keeper_lets_go_of_its_port_at_once() {
        let keeper = Keeper::start(loopback(), Arc::new(Presence::default())).unwrap();
        let at = keeper.local_addr();
        assert!(UdpSocket::bind(at).is_err(), "the keeper holds its port");
        assert!(keeper.release());
        assert!(UdpSocket::bind(at).is_ok(), "free once released");
    }

    /// Rule 4: QUIC packets (the ended session's peers'), replies and short queries at the keeper are dropped
    /// unanswered, and its replies to queries go on.
    #[test]
    fn stray_quic_at_the_keeper_is_dropped_and_its_replies_go_on() {
        let presence = Arc::new(Presence::default());
        presence.set(Some(50_002));
        session(2, &presence, 50_002, Visibility::Lan);
        let keeper = Keeper::start(loopback(), presence).unwrap();
        let at = keeper.local_addr();
        let peer = UdpSocket::bind(loopback()).unwrap();
        let mut long = vec![0xc0u8; 1200];
        long[1..5].copy_from_slice(&1u32.to_be_bytes());
        let short = [0x40u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20];
        let reply = encode_reply([1; 8], b"not a query").unwrap();
        let cut = encode_query([2; 8])[..600].to_vec();
        let strays: [&[u8]; 4] = [&long, &short, &reply, &cut];
        for _ in 0..5 {
            for s in strays {
                peer.send_to(s, at).unwrap();
            }
        }
        let started = Instant::now();
        while keeper.counts().dropped < 20 && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(keeper.counts().dropped, 20, "every stray dropped");
        assert!(card_at(at).is_some(), "and a query still answered");
        assert_eq!(keeper.counts().answered, 1);
        assert!(keeper.release());
    }

    /// A card signed by machine `seed`, labelled `label`, saying where its player is present.
    fn signed(seed: u8, label: &str, present: Option<Present>) -> Vec<u8> {
        let id = Identity::from_seed(&[seed; 32]);
        let card = StatusCard {
            key: id.public(),
            issued_unix_s: crate::net::unix_now(),
            ticket: [seed; 8],
            ticket_expiry_unix_s: crate::net::unix_now() + 120,
            pin: None,
            visibility: CardVisibility::Lan,
            players: 1,
            max_players: 8,
            not_joinable: None,
            build: String::new(),
            label: label.into(),
            admins: vec![],
            present,
            line: None,
            browsable: false,
            private: false,
        };
        card.sign(&id).unwrap()
    }

    /// A keeper on loopback answering with whatever card is put in its presence.
    fn stand_in() -> (Keeper, Arc<Presence>) {
        let presence = Arc::new(Presence::default());
        presence.set(Some(1));
        (Keeper::start(loopback(), presence.clone()).unwrap(), presence)
    }

    /// The redirect (`crate::address::follow`): a card at one port naming another present port is followed there when
    /// the same key answers. Otherwise a connected session's card (the player elsewhere) keeps its own domain where it
    /// answered, and the present session's own card (`Here`: perhaps the keeper's forward, which takes no connection)
    /// is no join at all, saying why, and never a dial to where it answered (@engine-architect's M on 6ba82d7c7).
    #[test]
    fn a_join_asked_at_one_port_follows_the_player_to_the_present_one() {
        use crate::address::follow;
        let (there_k, there_p) = stand_in();
        let there = there_k.local_addr();
        there_p.publish(1, Some((signed(3, "present", Some(Present::Here(there.port()))), CardVisibility::Lan)));
        let (held_k, held_p) = stand_in();
        let held = held_k.local_addr();
        let connected = signed(3, "connected", Some(Present::Elsewhere(there.port())));
        held_p.publish(1, Some((connected.clone(), CardVisibility::Lan)));
        let first = query(held, WAIT).unwrap();
        assert_eq!(crate::address::redirect(&first.card, held), Some(there));
        let (to, found) = follow(held, first.clone(), WAIT).unwrap();
        assert_eq!((to, found.card.label.as_str()), (there, "present"));
        // At the present port, its card names that port: nothing more to follow.
        assert_eq!(crate::address::redirect(&found.card, there), None);
        // Another machine's key at the present port: the connected domain stands.
        there_p.publish(1, Some((signed(4, "someone else", Some(Present::Here(there.port()))), CardVisibility::Lan)));
        let (to, found) = follow(held, first.clone(), WAIT).unwrap();
        assert_eq!((to, found.card.label.as_str()), (held, "connected"));
        // Nothing at the present port: the connected domain stands.
        assert!(there_k.release());
        let (to, found) = follow(held, first, WAIT).unwrap();
        assert_eq!((to, found.card.label.as_str()), (held, "connected"));
        // The keeper's forward (the present session's own card) with its port unreachable: no join, and why.
        held_p.publish(1, Some((signed(3, "present", Some(Present::Here(there.port()))), CardVisibility::Lan)));
        let forward = query(held, WAIT).unwrap();
        let why = follow(held, forward, WAIT).expect_err("never a dial to the keeper");
        assert!(why.contains(&format!("on port {}, which didn't answer", there.port())), "{why}");
        assert!(held_k.release());
    }
}
