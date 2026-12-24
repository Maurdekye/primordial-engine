//! How this machine reaches another's to ask for a card, to browse and to join (transport.md 6.12, "The way back").
//!
//! - **From the one port:** a player whose router lets nobody in can still be reached by whoever has a connection to them,
//!   and only from the address and port that connection uses. So a status query and a browse leave from the machine's one
//!   socket while the run holds it ([`Presence::held`]), as a join always does. A machine that holds none (no session
//!   yet, or a second copy of the game) asks from a socket of its own, as does an address of the other family.
//! - **At the address they are at now:** a player with a standing connection is asked there too ([`Way::card`]), since the
//!   address a row or a favourite has may be old, or one that lets nobody in.
//! - **Broadcasts** never leave from the one port, which other players' addresses are dialled from ([`Around`]).

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use pe_net::mux::{Asks, Mux, MuxSession};
use pe_net::status::{Asker, Nonce};
use pe_net::udp::{Datagram, UdpReader};
use pe_net_crypto::status::{StatusCard, Tag};
use pe_seams::{HostTime, MemberKey};

use crate::address::{Found, Presence, RETRY};
use crate::standing::Standing;

/// An answer from where the player is linked waits this long for one from the address asked: together they say which of the
/// two is meant ([`Way::card`]).
const PATIENCE: Duration = Duration::from_millis(400);

/// How often whoever waits on the one socket looks whether it is being given up.
const LOOK: Duration = Duration::from_millis(100);

/// This machine's ways to others (module doc).
#[derive(Clone, Default)]
pub struct Way {
    presence: Option<Arc<Presence>>,
    standing: Option<Arc<Standing>>,
}

static RUN: OnceLock<Arc<Presence>> = OnceLock::new();

/// The run's one port is `presence`'s (main, once).
pub fn install(presence: Arc<Presence>) {
    let _ = RUN.set(presence);
}

impl Way {
    pub fn new(presence: Option<Arc<Presence>>, standing: Option<Arc<Standing>>) -> Way {
        Way { presence, standing }
    }

    /// The run's.
    pub fn run() -> Way {
        Way { presence: RUN.get().cloned(), standing: crate::standing::installed() }
    }

    /// The machine's one socket, if the run holds it and it sends to addresses like `to`. Never while holding an
    /// [`Asking`] on it: this may wait for a new socket, which waits for the old one to close.
    fn port(&self, to: SocketAddr) -> Option<Arc<Mux>> {
        self.presence.as_ref()?.held().filter(|m| m.local_addr().is_ok_and(|a| a.is_ipv4() == to.is_ipv4()))
    }

    /// Whether the run holds the one socket, and it sends to addresses like `to`.
    pub fn has_port(&self, to: SocketAddr) -> bool {
        self.port(to).is_some()
    }

    /// A place on the one socket to dial IPv4 addresses from, with a channel of `queue` datagrams.
    pub fn guest(&self, queue: usize) -> Option<MuxSession> {
        Some(self.port((Ipv4Addr::UNSPECIFIED, 0).into())?.register_guest(queue))
    }

    /// Where `key`'s machine is, if there is a standing connection to it.
    pub fn link(&self, key: MemberKey) -> Option<SocketAddr> {
        self.links().into_iter().find(|(k, _)| *k == key).map(|(_, at)| at)
    }

    /// Everyone there is a standing connection to, and where they are.
    pub fn links(&self) -> Vec<(MemberKey, SocketAddr)> {
        self.standing.as_ref().map(|s| s.links()).unwrap_or_default()
    }

    /// Somewhere to send status queries to addresses like `to` from, each waited for up to `wait`.
    pub fn asking(&self, to: SocketAddr, wait: Duration, queue: usize) -> std::io::Result<Asking> {
        if let Some(mux) = self.port(to) {
            return Ok(Asking::Port(mux.asks(wait, queue)));
        }
        let any: SocketAddr =
            if to.is_ipv4() { (Ipv4Addr::UNSPECIFIED, 0).into() } else { (Ipv6Addr::UNSPECIFIED, 0).into() };
        let socket = Arc::new(UdpSocket::bind(any)?);
        // No receive timeout on the socket (pe_net::udp: on Windows one could write into this thread's stack).
        let reader = UdpReader::spawn(&socket, "query-rx", queue)?;
        Ok(Asking::Own(socket, reader))
    }

    /// Asks each of `to` (one family) for its card, naming the session with `tag` (`None`: whichever answers), until
    /// `pick` takes one of the answers so far, given how long ago the first came; after `wait`, any. [`Missed::Nobody`]
    /// if none came at all, for the log to say.
    fn ask_each(
        &self,
        to: &[SocketAddr],
        tag: Option<Tag>,
        wait: Duration,
        pick: impl Fn(&[Option<Found>], Duration) -> Option<usize>,
    ) -> Result<(usize, Found), Missed> {
        let Some(&addr) = to.first() else { return Err(Missed::Why("no address to ask".into())) };
        let mut asking =
            self.asking(addr, wait, 16).map_err(|e| format!("couldn't open a socket to ask {addr}: {e}"))?;
        let start = Instant::now();
        let host =
            |t: Instant| HostTime(i64::try_from(t.saturating_duration_since(start).as_nanos()).unwrap_or(i64::MAX));
        let mut asker = Asker::new(wait, 4 * to.len());
        let mut got: Vec<Option<Found>> = vec![None; to.len()];
        let (mut first, mut bad, mut next_send) = (None::<Instant>, None, Duration::ZERO);
        while start.elapsed() < wait && !asking.over() {
            if start.elapsed() >= next_send {
                for (a, _) in to.iter().zip(&got).filter(|(_, g)| g.is_none()) {
                    let n = random8();
                    let q = asker.ask_for(host(Instant::now()), *a, n, false, tag);
                    asking.send(n, &q, *a);
                }
                next_send = start.elapsed() + RETRY;
            }
            let left = wait.min(next_send).saturating_sub(start.elapsed());
            if let Some(d) = asking.recv_timeout(left.clamp(Duration::from_millis(1), LOOK))
                && let Some(a) = asker.answer(host(d.at), d.from, &d.data)
                && let Some(i) = to.iter().position(|x| *x == a.asked)
            {
                match StatusCard::verify(&a.card) {
                    Ok(card) => {
                        got[i] = Some(Found { card, from: a.from, rtt: a.rtt, also: a.also });
                        first.get_or_insert(d.at);
                    }
                    Err(e) => bad = Some(format!("{} answered with a bad card: {e}", a.asked)),
                }
            }
            if let Some(at) = first
                && let Some(i) = pick(&got, at.elapsed())
                && let Some(f) = got[i].take()
            {
                return Ok((i, f));
            }
        }
        if let Some(i) = pick(&got, Duration::MAX).or_else(|| got.iter().position(Option::is_some))
            && let Some(f) = got[i].take()
        {
            return Ok((i, f));
        }
        if asking.over() {
            return Err(Missed::Why("the game's network port is being opened again: try again in a moment".into()));
        }
        Err(bad.map_or_else(
            || {
                Missed::Nobody(format!(
                    "nothing answered at {addr}: the domain may be closed or behind a firewall (its port is {})",
                    addr.port()
                ))
            },
            Missed::Why,
        ))
    }

    /// [`crate::address::query_for`].
    pub fn query_for(&self, addr: SocketAddr, tag: Option<Tag>, wait: Duration) -> Result<Found, String> {
        self.ask_each(&[addr], tag, wait, |got, _| got[0].is_some().then_some(0)).map(|(_, f)| f).map_err(String::from)
    }

    /// The card of the machine at `addr`, whose key is `key` if it is known, and the address it was asked at: of the
    /// session with `tag` if one is named. A known player with a standing connection is asked where that is, too:
    ///
    /// - **The same session at both:** where the connection is, which is surely theirs. A card is public, so whoever has
    ///   their old address may show a copy of it, and the dial would end there.
    /// - **Another session of theirs at `addr`:** `addr`. One player's two PCs share a key, and the address says which was
    ///   meant. Not if that card is an old one ([`fresh`]), which a copy could be too.
    /// - **Anybody else at `addr`, or nobody:** where the connection is.
    /// - **Only `addr` has answered so far:** the connection's answer is waited for as long as any. Its question or answer
    ///   may be lost and sent again, and a copy would win meanwhile.
    ///
    /// When no status query is answered, a known key asks the machine which of its domains admit this one (a Private
    /// one's card goes only that way, transport.md 6.10), at both addresses at once: an ask takes seconds to give up.
    pub fn card(
        &self,
        addr: SocketAddr,
        key: Option<MemberKey>,
        tag: Option<Tag>,
        wait: Duration,
    ) -> Result<(SocketAddr, Found), Missed> {
        let like = |l: &SocketAddr| *l != addr && l.is_ipv4() == addr.is_ipv4();
        let to: Vec<SocketAddr> = [addr].into_iter().chain(key.and_then(|k| self.link(k)).filter(like)).collect();
        let seen = |f: &Option<Found>| {
            f.as_ref().map(|f| Seen {
                // By its key, so that whoever has the player's old address now doesn't stand in for them.
                theirs: key.is_none_or(|k| k.0 == f.card.key),
                fresh: fresh(&f.card, crate::net::unix_now()),
                tag: f.card.tag,
            })
        };
        let picked = self.ask_each(&to, tag, wait, |got, since| match got {
            [asked, link] => which(seen(asked), seen(link), since),
            [Some(_)] => Some(0),
            _ => None,
        });
        let why = match picked {
            Ok((i, f)) => return Ok((to[i], f)),
            Err(Missed::Nobody(why)) => {
                crate::out!("address: {why}");
                Missed::nobody(key)
            }
            Err(e) => e,
        };
        let Some(k) = key else { return Err(why) };
        let (tx, rx) = std::sync::mpsc::channel();
        for a in to {
            let tx = tx.clone();
            let ask = move || {
                let _ = tx.send(crate::address::here_card(a, k, tag).map(|f| (a, f)));
            };
            let _ = std::thread::Builder::new().name("pe-way-here".into()).spawn(ask);
        }
        drop(tx);
        rx.iter().find_map(Result::ok).ok_or(why)
    }
}

/// What an answer's card says for the choice between the two addresses ([`which`]).
#[derive(Clone, Copy, Debug)]
struct Seen {
    /// It carries the key of the player asked for.
    theirs: bool,
    /// Its session can run now ([`fresh`]).
    fresh: bool,
    tag: Tag,
}

/// Which answer is taken, that of the address asked (0) or of where the player is linked (1), `since` the first came;
/// `Duration::MAX` once no more is waited for ([`Way::card`]).
fn which(asked: Option<Seen>, link: Option<Seen>, since: Duration) -> Option<usize> {
    match (asked, link) {
        (Some(a), Some(l)) if l.theirs && a.tag == l.tag => Some(1),
        (Some(a), Some(_)) if a.theirs && a.fresh => Some(0),
        (Some(_), Some(l)) if l.theirs => Some(1),
        (Some(a), Some(_)) if a.theirs => Some(0),
        (None, Some(l)) if l.theirs && since >= PATIENCE => Some(1),
        (Some(a), None) if a.theirs && since == Duration::MAX => Some(0),
        _ => None,
    }
}

/// Why there is no card to join by ([`Way::card`], [`crate::address::resolve`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Missed {
    /// Nothing this player may join answered: a sentence of its own, shown as it is. Whether the player there is
    /// offline or lets nobody like this one in can't be told apart, and isn't said to be: only friends see each other
    /// online (the user, 2026-12-22).
    Nobody(String),
    /// Why else, to go after what was tried ("Couldn't join: ...").
    Why(String),
}

impl Missed {
    /// Nothing answered for `key`, or, with none known, at the address asked (@gnosarium-ux's words).
    fn nobody(key: Option<MemberKey>) -> Missed {
        Missed::Nobody(match key {
            Some(k) => {
                format!(
                    "You can't join {} now. They may be offline, or have no domain open to you.",
                    crate::leave::player(k)
                )
            }
            None => "No domain you can join answered at this address. It may be offline, or not open to you.".into(),
        })
    }
}

impl std::fmt::Display for Missed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Missed::Nobody(why) | Missed::Why(why)) = self;
        f.write_str(why)
    }
}

impl From<String> for Missed {
    fn from(why: String) -> Missed {
        Missed::Why(why)
    }
}

impl From<Missed> for String {
    fn from(m: Missed) -> String {
        m.to_string()
    }
}

/// Whether `card` can be of a session that runs now: its ticket is still good, or, where nobody may join, it was made no
/// longer ago than a ticket lasts.
fn fresh(card: &StatusCard, now_unix_s: u64) -> bool {
    let until = match card.not_joinable {
        Some(_) => card.issued_unix_s.saturating_add(crate::address::TICKET_VALID.as_secs()),
        None => card.ticket_expiry_unix_s,
    };
    now_unix_s < until
}

/// Where status queries go out from, and their replies come back to ([`Way::asking`]).
pub enum Asking {
    /// The machine's one socket.
    Port(Asks),
    /// One of its own.
    Own(Arc<UdpSocket>, UdpReader),
}

impl Asking {
    /// Sends `query`, which carries `nonce`, to `to`.
    pub fn send(&mut self, nonce: Nonce, query: &[u8], to: SocketAddr) {
        match self {
            Asking::Port(asks) => asks.send(nonce, query, to),
            Asking::Own(socket, _) => {
                let _ = socket.send_to(query, to);
            }
        }
    }

    /// The next datagram, waiting up to `wait`.
    pub fn recv_timeout(&self, wait: Duration) -> Option<Datagram> {
        match self {
            Asking::Port(asks) => asks.recv_timeout(wait),
            Asking::Own(_, reader) => reader.recv_timeout(wait).ok(),
        }
    }

    /// The one socket is being given up: whoever holds this lets go of it now.
    pub fn over(&self) -> bool {
        matches!(self, Asking::Port(asks) if asks.retired())
    }

    /// Whether this is the one socket.
    pub fn is_port(&self) -> bool {
        matches!(self, Asking::Port(_))
    }
}

/// A socket of its own to look around the local network from (module doc); only IPv4 has broadcasts.
pub struct Around(Arc<UdpSocket>, UdpReader);

impl Around {
    pub fn new(queue: usize) -> std::io::Result<Around> {
        let socket = Arc::new(UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?);
        socket.set_broadcast(true)?;
        let reader = UdpReader::spawn(&socket, "around-rx", queue)?;
        Ok(Around(socket, reader))
    }

    /// Sends `query` to everyone at `to`, a broadcast address.
    pub fn send(&self, query: &[u8], to: SocketAddr) {
        let _ = self.0.send_to(query, to);
    }

    /// The next answer, if one has come.
    pub fn try_recv(&self) -> Option<Datagram> {
        self.1.try_recv().ok().flatten()
    }
}

pub(crate) fn random8() -> [u8; 8] {
    let mut b = [0u8; 8];
    let _ = pe_net_crypto::random::os().fill(&mut b);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (@gnosarium-ux) A copy of a friend's card at their old address answers at once, and the friend's own answer over the
    /// connection comes after its question was lost and sent again. The copy doesn't win meanwhile. Red before: it did after
    /// 400 ms, and the join went to an address where the friend isn't.
    #[test]
    fn a_copy_of_a_friend_s_card_doesn_t_win_while_their_own_answer_is_on_its_way() {
        let card = |theirs, fresh, tag: u8| Some(Seen { theirs, fresh, tag: [tag; 4] });
        let (now, late, end) = (Duration::ZERO, RETRY + PATIENCE, Duration::MAX);
        let (bob, copy, old_copy) = (card(true, true, 1), card(true, true, 1), card(true, false, 2));
        let (second, stranger) = (card(true, true, 3), card(false, true, 4));
        for asked in [copy, old_copy, second, stranger] {
            assert_eq!(which(asked, None, late), None, "{asked:?}: the connection's answer may still come");
        }
        // It comes: Bob's, unless the address asked is another PC of his.
        for (asked, takes) in [(copy, 1), (old_copy, 1), (stranger, 1), (second, 0)] {
            assert_eq!(which(asked, bob, late), Some(takes), "{asked:?}");
        }
        // It never comes: the address asked, if the player is there by its key.
        for asked in [copy, old_copy, second] {
            assert_eq!(which(asked, None, end), Some(0), "{asked:?}: better than nothing");
        }
        assert_eq!(which(stranger, None, end), None);
        // Bob's own answers first: whoever else is at the address asked gets a moment, no more.
        assert_eq!((which(None, bob, now), which(None, bob, PATIENCE)), (None, Some(1)));
        assert_eq!(which(None, stranger, end), None);
        assert_eq!(which(old_copy, stranger, now), Some(0));
    }
}
