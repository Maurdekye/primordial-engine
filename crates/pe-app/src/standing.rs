//! The standing connections as the app uses them (transport.md 6.12; app.md 4.3 "Who is online"): who gets one, and what
//! goes over it. The connections themselves are pe-net's ([`pe_net::standing`]).
//!
//! - **Who:** each friend of this player's, and each player who added this one and whose line isn't hidden. Someone who
//!   is neither can't open one: they lack the secret that only an addition makes ([`crate::friends::Secret`]).
//! - **What a player is told** is this player's grant and no more (the user, 2026-12-22: "Friends only"): a friend is told
//!   so, which is what "online" means, and which domains they may see here, by the settings of each ([`Presence::here_for`]).
//!   Anyone else is told only that they aren't one. A game that breaks the rules could still take the connection itself
//!   as a sign that this one runs; the user was told.
//! - **Messages between friends** ([`crate::messages`]) are a part of what is said, for as long as they aren't confirmed.
//! - **Looking for someone** ends [`GIVE_UP`] after they were last linked or played with, since whoever has their address
//!   by then would see this machine's. A page that shows people looks for everyone again.
//! - **"Let other players find me"** ([`FIND_ME`]) off means none of this: every connection closes, and nobody who looks
//!   hears anything. The port stays open, since the sessions use it.
//! - **One place:** only on the socket held on the set port ([`Presence::held`]). A second copy of the game, which gets
//!   another port, has none, so the two don't compete.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use pe_net::mux::Mux;
use pe_net::standing::{Handle, Peer};
use pe_net_crypto::identity::Identity;
use pe_net_crypto::status::StatusCard;
use pe_seams::{HostTime, MemberKey};

use crate::address::Presence;
use crate::friends::{Friends, locked, store_of};
use crate::messages::Mail;
use crate::settings::Settings;

/// The setting "Let other players find me".
pub const FIND_ME: &str = "net.find_me";
/// How long after someone was last linked, or played with, they are still looked for (s).
pub const GIVE_UP: u64 = 7 * 24 * 3600;
/// How often what is said and heard is looked at.
const TICK: Duration = Duration::from_millis(500);
/// A friend just taken off the list stays connected this long, to be told so.
const FAREWELL: Duration = Duration::from_secs(5);

/// Someone whose game runs now, as it said itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Online {
    /// The domains they have open that this player may see.
    pub domains: Vec<OpenDomain>,
}

/// One of them, from its card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenDomain {
    pub label: String,
    pub players: u16,
    pub max_players: u16,
    /// Why it can't be joined now, in player words; `None` if it can.
    pub not_joinable: Option<String>,
    pub browsable: bool,
    /// Its line and its lasting id, by which it is known again among the Domains.
    pub line: Option<[u8; 32]>,
    pub domain: Option<[u8; 16]>,
    /// Their machine, and the domain's tag there.
    pub at: SocketAddr,
    pub tag: [u8; 4],
}

impl OpenDomain {
    fn of(card: StatusCard, at: SocketAddr) -> OpenDomain {
        OpenDomain {
            // By the card's own time: its ticket is long over, and a join asks for a fresh one.
            not_joinable: crate::address::not_joinable(&card, card.issued_unix_s),
            label: card.label,
            players: card.players,
            max_players: card.max_players,
            browsable: card.browsable,
            line: card.line,
            domain: card.domain,
            at,
            tag: card.tag,
        }
    }
}

/// What the thread and its owner share.
#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    look: AtomicBool,
    online: Mutex<BTreeMap<MemberKey, Online>>,
    /// Each link: where the other machine is, and whether this one opened it.
    links: Mutex<BTreeMap<MemberKey, (SocketAddr, bool)>>,
    mail: Mail,
}

/// This machine's standing connections, on a thread of their own until [`Standing::stop`].
pub struct Standing {
    shared: Arc<Shared>,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

static INSTALLED: OnceLock<Arc<Standing>> = OnceLock::new();

/// The run's, once [`install`]ed.
pub fn installed() -> Option<Arc<Standing>> {
    INSTALLED.get().cloned()
}

/// Starts the run's standing connections (main, once).
pub fn install(seed: [u8; 32], presence: Arc<Presence>, settings: Settings) -> std::io::Result<Arc<Standing>> {
    let s = Arc::new(Standing::start(seed, presence, settings)?);
    Ok(INSTALLED.get_or_init(|| s).clone())
}

impl Standing {
    pub fn start(seed: [u8; 32], presence: Arc<Presence>, settings: Settings) -> std::io::Result<Standing> {
        let shared = Arc::new(Shared::default());
        let theirs = shared.clone();
        let join = std::thread::Builder::new()
            .name("pe-friends".into())
            .spawn(move || run(seed, &presence, &settings, &theirs))?;
        Ok(Standing { shared, join: Mutex::new(Some(join)) })
    }

    /// Who is online, of those who added this player.
    pub fn online(&self) -> BTreeMap<MemberKey, Online> {
        self.shared.online.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Everyone there is a connection to, and where their packets come from now.
    pub fn links(&self) -> Vec<(MemberKey, SocketAddr)> {
        self.shared.links.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, (at, _))| (*k, *at)).collect()
    }

    /// The messages with friends.
    pub fn mail(&self) -> Mail {
        self.shared.mail.clone()
    }

    /// Look for everyone now, also those given up on: a page that shows people opened.
    pub fn look(&self) {
        self.shared.look.store(true, Ordering::Release);
    }

    /// Say goodbye to everyone and leave the socket (quit, before the port is let go of).
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = j.join();
        }
    }
}

impl Drop for Standing {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The console's `online`, and `online on|off` for "Let other players find me". It names players by key: the console is
/// logged.
pub fn on_command(args: &str, settings: &Settings) -> Result<String, String> {
    match args {
        "" => {
            let s = installed().ok_or("this run has no connections to friends")?;
            let (online, links) = (s.online(), s.shared.links.lock().unwrap_or_else(|e| e.into_inner()).clone());
            let on = if settings.get_bool(FIND_ME).unwrap_or(true) { "on" } else { "off" };
            let mut lines = vec![format!("online: {} (letting other players find me: {on})", online.len())];
            lines.extend(links.iter().map(|(k, (at, mine))| {
                let who = crate::leave::player(*k);
                let by = if *mine { "this game" } else { "theirs" };
                let what = match online.get(k) {
                    Some(o) => format!("online, {} open", o.domains.len()),
                    None => "connected, and hasn't added you".into(),
                };
                format!("  {who} at {at}, opened by {by}: {what}")
            }));
            Ok(lines.join("\n"))
        }
        "on" | "off" => {
            let on = args == "on";
            settings.set(FIND_ME, crate::settings::SettingValue::Bool(on)).map_err(|e| e.to_string())?;
            Ok(if on { "online: friends can find you now" } else { "online: nobody can find you now" }.into())
        }
        _ => Err("say `online`, `online on` or `online off`".into()),
    }
}

fn run(seed: [u8; 32], presence: &Presence, settings: &Settings, shared: &Shared) {
    let me = MemberKey(Identity::from_seed(&seed).public());
    let start = Instant::now();
    let clock: pe_net::thread::HostClock =
        Arc::new(move || HostTime(i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX)));
    let mut net: Option<(Weak<Mux>, Handle)> = None;
    let mut talk = Talk::default();
    let mut said_why = false;
    while !shared.stop.load(Ordering::Acquire) {
        let on = settings.get_bool(FIND_ME).unwrap_or(true);
        let held = if on { presence.held() } else { None };
        let same = |m: &Weak<Mux>| held.as_ref().is_some_and(|h| std::ptr::eq(m.as_ptr(), Arc::as_ptr(h)));
        if net.as_ref().is_some_and(|(m, h)| !h.running() || !same(m)) {
            net = None;
            talk = Talk::default();
        }
        if net.is_none()
            && let Some(mux) = &held
            && let Some(place) = mux.register_standing(Handle::QUEUE)
        {
            match Handle::spawn(Identity::from_seed(&seed), place, clock.clone()) {
                Ok(h) => net = Some((Arc::downgrade(mux), h)),
                Err(e) => {
                    if !std::mem::replace(&mut said_why, true) {
                        crate::err!("friends: no connections to them, so nobody shows as online: {e}");
                    }
                }
            }
        }
        // The socket is the session's and the run's to close, not this thread's.
        drop(held);
        if !shared.mail.loaded()
            && let Some(store) = store_of(me)
        {
            let dir = locked(&store).dir().to_path_buf();
            shared.mail.load(&dir);
        }
        match &net {
            Some((_, h)) => talk.turn(me, h, presence, shared),
            None => {
                shared.online.lock().unwrap_or_else(|e| e.into_inner()).clear();
                shared.links.lock().unwrap_or_else(|e| e.into_inner()).clear();
            }
        }
        shared.mail.flush();
        let until = Instant::now() + TICK;
        while Instant::now() < until && !shared.stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    // What was written since the last turn, just before the game was closed.
    shared.mail.flush();
}

/// What someone is told: the note about the two of them, and the cards they may see.
type Say = (Vec<u8>, Vec<Vec<u8>>);

/// What was told: the note, the messages, what the cards say but for when they were made, and for which address they are.
type Told = (Vec<u8>, Option<Vec<u8>>, Vec<StatusCard>, Option<IpAddr>);

/// What was heard: the bytes as they came, the messages in them, and what the rest means.
type Heard = (Arc<[u8]>, Option<Vec<u8>>, Option<Online>);

/// The thread's own state.
#[derive(Default)]
struct Talk {
    peers: Vec<Peer>,
    /// Friends taken off the list a moment ago, and when.
    leaving: BTreeMap<MemberKey, (Peer, Instant)>,
    /// What each was told last.
    said: BTreeMap<MemberKey, Told>,
    /// What each said last.
    heard: BTreeMap<MemberKey, Heard>,
    /// A page looked for everyone, so nobody is given up on in this run.
    looked: bool,
}

impl Talk {
    /// One look at the friends list, what is open here, and the links.
    fn turn(&mut self, me: MemberKey, net: &Handle, presence: &Presence, shared: &Shared) {
        let look = shared.look.swap(false, Ordering::AcqRel);
        self.looked |= look;
        let Some(store) = store_of(me) else { return };
        let now_unix = crate::net::unix_now();
        let up = net.up();
        let friends = locked(&store).friends().clone();
        let mut peers = who(&friends, crate::recent::find, now_unix, self.looked);
        // Someone taken off the list is told before the connection ends: their game would look for this one for days.
        for p in &self.peers {
            if !peers.iter().any(|x| x.key == p.key) && up.contains_key(&p.key) {
                self.leaving.entry(p.key).or_insert_with(|| (p.clone(), Instant::now()));
            }
        }
        self.leaving.retain(|k, (_, at)| at.elapsed() < FAREWELL && !peers.iter().any(|x| x.key == *k));
        peers.extend(self.leaving.values().map(|(p, _)| p.clone()));
        if peers != self.peers {
            self.said.retain(|k, _| peers.iter().any(|p| p.key == *k));
            net.set_peers(peers.clone());
            self.peers = peers;
        }
        if look {
            net.look();
        }
        self.heard.retain(|k, _| up.contains_key(k));
        for (k, u) in &up {
            {
                let mut s = locked(&store);
                s.seen(*k, now_unix);
                if u.mine {
                    s.reached(*k, u.at);
                }
            }
            let Some(said) = &u.said else { continue };
            // The messages are heard each time: whoever was added a moment ago said theirs before.
            if let Some((before, block, _)) = self.heard.get(k)
                && before == said
            {
                if let Some(b) = block {
                    shared.mail.hear(*k, b, friends.friend(k).is_some(), now_unix);
                }
                continue;
            }
            let Some((note, cards)) = decode(said) else {
                self.heard.insert(*k, (said.clone(), None, None));
                continue;
            };
            let block = cards.iter().find(|c| crate::messages::is_block(c)).cloned();
            if let Some(b) = &block {
                shared.mail.hear(*k, b, friends.friend(k).is_some(), now_unix);
            }
            locked(&store).told(*k, &note);
            let added = locked(&store).friends().is_added_by(k);
            let theirs = |c: &Vec<u8>| StatusCard::verify(c).ok().filter(|c| c.key == k.0);
            let domains = cards.iter().filter_map(theirs).map(|c| OpenDomain::of(c, u.at)).collect();
            self.heard.insert(*k, (said.clone(), block, added.then_some(Online { domains })));
        }
        // Whether each still has this player on their list is known once something was heard on this link: until then nothing
        // goes out, since it couldn't be taken back any more.
        let friends = locked(&store).friends().clone();
        let heard = |k: &MemberKey| up.get(k).is_some_and(|u| u.said.is_some());
        // What waits goes out from here on, and is written down as gone out before it does.
        for k in up.keys().filter(|k| heard(k) && friends.is_added_by(k)) {
            shared.mail.going_out(k);
        }
        shared.mail.flush();
        for p in &self.peers {
            let at = up.get(&p.key).map(|u| u.at);
            let say = say_to(&friends, presence, p.key, at);
            // Only while linked: what is said to someone who isn't goes out later, without another look at the messages.
            let linked = up.contains_key(&p.key).then_some(&p.key);
            let block = linked.and_then(|k| {
                let (friend, added_me) = (friends.friend(k).is_some(), heard(k) && friends.is_added_by(k));
                shared.mail.block(k, friend, added_me)
            });
            // The cards are chosen by where the player is, so they are said for that address only.
            let ip = at.map(|a| a.ip()).filter(|_| !say.1.is_empty());
            let means = (say.0.clone(), block.clone(), say.1.iter().filter_map(|c| meaning(c)).collect(), ip);
            if self.said.get(&p.key) != Some(&means) {
                let (note, cards) = say;
                let anywhere = encode(&fitting(note.clone(), block.clone(), Vec::new()));
                net.say(p.key, anywhere, ip.map(|ip| (ip, encode(&fitting(note, block, cards)))));
                self.said.insert(p.key, means);
            }
        }
        let online = self.heard.iter().filter_map(|(k, (_, _, o))| Some((*k, o.clone()?))).collect();
        *shared.online.lock().unwrap_or_else(|e| e.into_inner()) = online;
        *shared.links.lock().unwrap_or_else(|e| e.into_inner()) =
            up.iter().map(|(k, u)| (*k, (u.at, u.mine))).collect();
    }
}

/// Who gets a connection (module doc): the friends first, then those who added this player, the newest first. Someone not
/// seen for [`GIVE_UP`] is listed without an address unless `all`, so that their own game can still open one.
fn who(
    friends: &Friends,
    recent: impl Fn(MemberKey) -> Option<crate::recent::Player>,
    now_unix: u64,
    all: bool,
) -> Vec<Peer> {
    let looked_for = |seen: u64| all || now_unix.saturating_sub(seen) < GIVE_UP;
    let theirs = |key: &MemberKey| friends.added_me.iter().find(|a| a.key == *key).and_then(|a| a.secret);
    let mut out: Vec<Peer> = (friends.list.iter())
        .map(|f| Peer {
            key: f.key,
            // Theirs first: that they have it is sure, and that they were told this player's isn't.
            secrets: theirs(&f.key).into_iter().chain([f.secret]).map(|s| s.0).collect(),
            addrs: if looked_for(f.seen_unix) { f.known() } else { Vec::new() },
        })
        .collect();
    let others = friends.added_me.iter().rev().filter(|a| !a.hidden && friends.friend(&a.key).is_none());
    out.extend(others.filter_map(|a| {
        let known = recent(a.key).filter(|p| looked_for(p.seen_unix));
        Some(Peer { key: a.key, secrets: vec![a.secret?.0], addrs: known.map(|p| p.known()).unwrap_or_default() })
    }));
    out
}

/// What `key` is told, linked from `at`: whether they are a friend, and to a friend the cards they may see there. Without a
/// link there is no telling what those are, so it is the note alone.
fn say_to(friends: &Friends, presence: &Presence, key: MemberKey, at: Option<SocketAddr>) -> Say {
    let at = at.filter(|_| friends.friend(&key).is_some());
    (friends.note_for(&key), at.map(|a| presence.here_for(key, a)).unwrap_or_default())
}

/// What a card says, whenever it was made: a new one is made every 30 s, and that alone is no news.
fn meaning(card: &[u8]) -> Option<StatusCard> {
    let mut c = StatusCard::verify(card).ok()?;
    (c.issued_unix_s, c.ticket, c.ticket_expiry_unix_s) = (0, [0; 8], 0);
    Some(c)
}

/// The messages and the cards after the note, as much as may be said at once ([`pe_net::standing::MAX_SAY`]): the messages
/// first, then the cards that still fit. Too much would never go out, and nobody would even show as online.
fn fitting(note: Vec<u8>, block: Option<Vec<u8>>, cards: Vec<Vec<u8>>) -> Say {
    let mut room = pe_net::standing::MAX_SAY - 1 - note.len();
    let mut fits = |r: &Vec<u8>| {
        let ok = r.len() + 2 <= room;
        room -= if ok { r.len() + 2 } else { 0 };
        ok
    };
    let rest = block.into_iter().chain(cards).filter(|r| fits(r)).collect();
    (note, rest)
}

/// The note's length (1 byte) and the note, then each card's length (2 bytes, big-endian) and the card.
fn encode((note, cards): &Say) -> Vec<u8> {
    let mut b = vec![u8::try_from(note.len()).unwrap_or(0)];
    b.extend_from_slice(note);
    for c in cards {
        if let Ok(n) = u16::try_from(c.len()) {
            b.extend_from_slice(&n.to_be_bytes());
            b.extend_from_slice(c);
        }
    }
    b
}

fn decode(b: &[u8]) -> Option<Say> {
    let (n, rest) = b.split_first()?;
    let (note, mut rest) = rest.split_at_checked(usize::from(*n))?;
    let mut cards = Vec::new();
    while !rest.is_empty() {
        let (n, r) = rest.split_at_checked(2)?;
        let (card, r) = r.split_at_checked(usize::from(u16::from_be_bytes([n[0], n[1]])))?;
        cards.push(card.to_vec());
        rest = r;
    }
    Some((note.to_vec(), cards))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::friends;
    use pe_net_crypto::status::Visibility;

    fn k(n: u8) -> MemberKey {
        MemberKey([n; 32])
    }

    fn friend(n: u8, secret: u8, seen_unix: u64) -> friends::Friend {
        friends::Friend {
            key: k(n),
            own_name: None,
            name: None,
            secret: friends::Secret([secret; 32]),
            confidant: false,
            addrs: vec!["192.0.2.1:1".parse().unwrap()],
            reached: None,
            seen_unix,
        }
    }

    #[test]
    fn what_is_said_round_trips_and_a_cut_one_is_nothing() {
        for say in [(vec![1, 0], vec![]), (vec![1; 34], vec![vec![7; 300], vec![], vec![9; 3]])] {
            assert_eq!(decode(&encode(&say)), Some(say.clone()));
            let b = encode(&say);
            assert_eq!(decode(&b[..b.len() - 1]), None);
        }
        assert_eq!(decode(&[]), None);
    }

    /// Friends, and those who added this player unless hidden; nobody else. Theirs is the secret said first. Someone not
    /// seen for a week is listed, but not looked for until a page looks.
    #[test]
    fn who_gets_a_connection_and_who_is_looked_for() {
        let at = |s: &str| -> SocketAddr { s.parse().unwrap() };
        let now = 10 * GIVE_UP;
        let mut f =
            Friends { list: vec![friend(2, 102, now - 5), friend(3, 103, now - GIVE_UP)], ..Default::default() };
        let added = |n: u8, secret: bool, hidden: bool| friends::AddedMe {
            key: k(n),
            name: None,
            secret: secret.then_some(friends::Secret([n; 32])),
            hidden,
        };
        f.added_me = vec![added(2, true, false), added(4, true, false), added(5, true, true), added(6, false, true)];
        let recent = |key: MemberKey| {
            Some(crate::recent::Player {
                key,
                name: None,
                addrs: vec![at("192.0.2.9:9")],
                reached: Some(at("203.0.113.9:9")),
                seen_unix: now,
            })
        };
        let peers = who(&f, recent, now, false);
        assert_eq!(peers.iter().map(|p| p.key).collect::<Vec<_>>(), [k(2), k(3), k(4)]);
        assert_eq!(peers[0].secrets, [[2; 32], [102; 32]], "theirs, then this player's");
        assert_eq!(peers.iter().map(|p| p.addrs.len()).collect::<Vec<_>>(), [1, 0, 2]);
        assert_eq!(who(&f, recent, now, true)[1].addrs.len(), 1, "a page looks for everyone");
        assert!(who(&f, |_| None, now, true)[2].addrs.is_empty(), "nowhere to look");
    }

    /// Only a friend is told what is open here, only while linked, and only what the domain's own settings let them see
    /// from where they are. Anyone else is told that they aren't a friend.
    #[test]
    fn only_a_friend_is_told_what_is_open_here() {
        let (presence, near, far) =
            (Presence::default(), "10.0.0.2:1".parse().unwrap(), "192.0.2.1:1".parse().unwrap());
        presence.offer([1; 4], Some((vec![7; 9], Visibility::Lan)), None);
        presence.offer([2; 4], Some((vec![8; 9], Visibility::Internet)), Some(vec![k(9)]));
        let mut f = Friends::default();
        assert_eq!(say_to(&f, &presence, k(2), Some(near)), (vec![1, 0], vec![]), "nobody's friend");
        f.list = vec![friend(2, 5, 0)];
        let note = f.note_for(&k(2));
        assert_eq!(note[..2], [1, 1]);
        assert_eq!(say_to(&f, &presence, k(2), Some(near)), (note.clone(), vec![vec![7; 9]]), "not the private one");
        assert_eq!(say_to(&f, &presence, k(2), Some(far)), (note.clone(), vec![]), "over the Internet, neither");
        assert_eq!(say_to(&f, &presence, k(2), None), (note, vec![]), "not linked");
    }

    /// One machine: its socket, its own list, and its standing connections.
    struct Machine {
        me: MemberKey,
        seed: [u8; 32],
        presence: Arc<Presence>,
        store: Arc<Mutex<friends::Store>>,
        settings: Settings,
        at: SocketAddr,
        /// Last, so that the socket goes after it.
        standing: Arc<Standing>,
    }

    impl Machine {
        fn new(n: u8, dir: &std::path::Path) -> Machine {
            // No other test's key.
            let (mut seed, presence) = ([n; 32], Arc::new(Presence::default()));
            seed[31] = 0xfe;
            let me = MemberKey(Identity::from_seed(&seed).public());
            presence.hold_port();
            let bind = || Mux::bind(([127, 0, 0, 1], 0).into(), pe_net_crypto::random::os()).map(Arc::new);
            let (mux, _) = presence.mux(|| bind().map_err(|e| e.to_string())).unwrap();
            presence.keep(&mux);
            let store = Arc::new(Mutex::new(friends::Store::load(&dir.join(n.to_string()), Some(me))));
            friends::OF.lock().unwrap().insert(me, store.clone());
            let settings = Settings::in_memory();
            let standing = Arc::new(Standing::start(seed, presence.clone(), settings.clone()).unwrap());
            Machine { me, seed, presence, store, settings, at: mux.local_addr().unwrap(), standing }
        }

        /// Adds `other`, whose game is told, as in a domain both are in.
        fn adds(&self, other: &Machine) {
            self.adds_at(other, other.at);
        }

        /// As [`Machine::adds`], having seen them at `at`.
        fn adds_at(&self, other: &Machine, at: SocketAddr) {
            let from = crate::recent::Player {
                key: other.me,
                name: None,
                addrs: vec![at],
                reached: None,
                seen_unix: crate::net::unix_now(),
            };
            friends::add(&self.store, other.me, Some(&from)).unwrap();
            let note = locked(&self.store).friends().note_for(&other.me);
            locked(&other.store).told(self.me, &note);
        }

        /// Opens a domain called `label` on this machine, under tag `n`.
        fn opens(&self, label: &str, n: u8) {
            let card = self.card(label, [n; 4], n);
            self.presence.offer([n; 4], Some((card, Visibility::Lan)), None);
        }

        /// The card of a domain on this machine with that tag, on line `n`.
        fn card(&self, label: &str, tag: [u8; 4], n: u8) -> Vec<u8> {
            self.card_until(crate::net::unix_now() + 3600, label, tag, n)
        }

        /// The same, with a ticket that is good until then.
        fn card_until(&self, until: u64, label: &str, tag: [u8; 4], n: u8) -> Vec<u8> {
            let card = StatusCard {
                key: self.me.0,
                issued_unix_s: crate::net::unix_now(),
                ticket: [1; 8],
                ticket_expiry_unix_s: until,
                pin: None,
                visibility: Visibility::Lan,
                players: 1,
                max_players: 8,
                not_joinable: None,
                build: String::from_utf8_lossy(crate::net::build_id()).into_owned(),
                label: label.into(),
                admins: Vec::new(),
                present: None,
                line: Some([n; 32]),
                browsable: true,
                private: false,
                tag,
                domain: Some([n; 16]),
            };
            card.sign(&Identity::from_seed(&self.seed)).unwrap()
        }

        /// Its ways to others.
        fn way(&self) -> crate::way::Way {
            crate::way::Way::new(Some(self.presence.clone()), Some(self.standing.clone()))
        }

        /// What this machine sees `other` have open; `None` while it doesn't see them online.
        fn sees(&self, other: &Machine) -> Option<Vec<String>> {
            let o = self.standing.online().get(&other.me).cloned()?;
            Some(o.domains.into_iter().map(|d| d.label).collect())
        }
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            self.standing.stop();
            friends::OF.lock().unwrap().remove(&self.me);
        }
    }

    fn until(f: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(30);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// Two machines that aren't in a domain together. Ann adds Bob: Bob sees Ann online and what she has open, though he
    /// added nobody, and Ann sees nothing of him, though it was her game that knew where his is. He adds her back, and she
    /// sees him. She takes hers back: his game is told, and she is gone for him, while she still sees him. He stops
    /// letting others find him: he is gone for her too.
    #[test]
    fn a_friend_sees_who_added_them_online_with_their_open_domains_and_not_the_other_way_round() {
        let dir = std::env::temp_dir().join(format!("pe-standing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (ann, bob) = (Machine::new(241, &dir), Machine::new(242, &dir));
        ann.opens("Ann's garden", 3);
        ann.adds(&bob);
        let garden = Some(vec!["Ann's garden".to_string()]);
        assert!(until(|| bob.sees(&ann) == garden), "Bob sees Ann: {:?}", bob.sees(&ann));
        ann.opens("Ann's roof", 4);
        assert!(until(|| bob.sees(&ann).is_some_and(|d| d.len() == 2)), "a domain opened since: {:?}", bob.sees(&ann));
        assert_eq!(ann.sees(&bob), None, "Bob added nobody, so Ann isn't told he is there");

        friends::remove(&ann.store, bob.me).unwrap();
        assert!(until(|| bob.sees(&ann).is_none()), "Ann took it back");
        assert!(!locked(&bob.store).friends().is_added_by(&ann.me), "and Bob's game was told before the link ended");
        ann.adds(&bob);
        assert!(until(|| bob.sees(&ann).is_some()), "added again");

        bob.adds(&ann);
        assert!(until(|| ann.sees(&bob) == Some(vec![])), "mutual now");
        friends::remove(&ann.store, bob.me).unwrap();
        assert!(until(|| bob.sees(&ann).is_none()), "Ann took hers back");
        assert!(!locked(&bob.store).friends().is_added_by(&ann.me), "and Bob's game was told");
        assert!(until(|| ann.sees(&bob).is_some()), "Bob's grant stands");

        bob.settings.set(FIND_ME, crate::settings::SettingValue::Bool(false)).unwrap();
        assert!(until(|| ann.sees(&bob).is_none()), "Bob let go of everyone");
        bob.settings.set(FIND_ME, crate::settings::SettingValue::Bool(true)).unwrap();
        ann.standing.look();
        assert!(until(|| ann.sees(&bob).is_some()), "and is back");
        drop((ann, bob));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Bob added Ann and is away. What she writes waits, and he reads it once he is there, each once, a later one too while
    /// the link stands and nothing else changed. Hers alone: she hasn't added him, so what he writes waits at his end until
    /// she does, and then she reads it without him saying anything new. After Bob takes her off his list, nothing goes to
    /// him any more.
    /// Red: with only the cards compared, a message written while linked never goes out.
    #[test]
    fn what_a_friend_writes_waits_and_arrives_once() {
        let dir = std::env::temp_dir().join(format!("pe-standing-mail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (ann, bob) = (Machine::new(247, &dir), Machine::new(248, &dir));
        let (to_bob, to_ann) = (ann.standing.mail(), bob.standing.mail());
        let now = crate::net::unix_now();
        let texts = |m: &Mail, k: &MemberKey| -> Vec<String> { m.shown(k).list.into_iter().map(|m| m.text).collect() };
        let waits = |m: &Mail, k: &MemberKey| m.shown(k).list.iter().filter(|m| m.mine && m.waiting).count();
        bob.settings.set(FIND_ME, crate::settings::SettingValue::Bool(false)).unwrap();
        bob.adds(&ann);
        assert!(until(|| to_bob.loaded() && to_ann.loaded()));
        to_bob.send(bob.me, "are you there?", now).unwrap();
        std::thread::sleep(Duration::from_secs(1));
        assert!(to_bob.shown(&bob.me).list[0].held(), "it never went out");
        bob.settings.set(FIND_ME, crate::settings::SettingValue::Bool(true)).unwrap();
        ann.standing.look();
        bob.standing.look();
        assert!(until(|| texts(&to_ann, &ann.me) == ["are you there?"]), "{:?}", ann.standing.links());
        assert!(until(|| waits(&to_bob, &bob.me) == 0), "confirmed");
        to_bob.send(bob.me, "come over", now).unwrap();
        assert!(until(|| texts(&to_ann, &ann.me) == ["are you there?", "come over"]), "while linked");

        to_ann.send(ann.me, "in a minute", now).unwrap();
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!((waits(&to_ann, &ann.me), to_bob.unread().len()), (1, 0), "Ann hasn't added Bob");
        ann.adds(&bob);
        assert!(until(|| texts(&to_bob, &bob.me).last().is_some_and(|t| t == "in a minute")), "added");
        assert!(until(|| waits(&to_ann, &ann.me) == 0 && waits(&to_bob, &bob.me) == 0));

        friends::remove(&bob.store, ann.me).unwrap();
        assert!(until(|| !locked(&ann.store).friends().is_added_by(&bob.me)), "Ann's game was told");
        to_bob.send(bob.me, "still coming?", now).unwrap();
        std::thread::sleep(Duration::from_secs(3));
        assert!(to_bob.shown(&bob.me).list.last().is_some_and(|m| m.held()), "it waits, and can be taken back");
        assert_eq!(texts(&to_ann, &ann.me).len(), 3);
        drop((ann, bob));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A message written at the very end, just before the game is closed, is there when it starts again.
    /// Red: without the last write it is gone, though the page took it.
    #[test]
    fn a_message_written_just_before_quitting_is_kept() {
        let dir = std::env::temp_dir().join(format!("pe-standing-quit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ann = Machine::new(249, &dir);
        let (mail, bob) = (ann.standing.mail(), MemberKey([9; 32]));
        assert!(until(|| mail.loaded()));
        mail.send(bob, "see you", 900).unwrap();
        ann.standing.stop();
        let again = Mail::default();
        again.load(locked(&ann.store).dir());
        assert_eq!(again.shown(&bob).list.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["see you"]);
        drop(ann);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Many domains and a full block of messages: what is said stays within its limit, and cards are left out, not messages.
    /// Red: without the limit nothing is said at all, and this player doesn't even show as online.
    #[test]
    fn messages_go_before_cards_when_there_is_too_much_to_say() {
        let (note, block) = (vec![1; 34], [&b"PEm1"[..], &[7; crate::messages::MAX_BLOCK - 4]].concat());
        let cards = vec![vec![9; 700]; 40];
        let say = fitting(note.clone(), Some(block.clone()), cards);
        let bytes = encode(&say);
        assert!(bytes.len() <= pe_net::standing::MAX_SAY && bytes.len() + 702 > pe_net::standing::MAX_SAY);
        let (heard, rest) = decode(&bytes).unwrap();
        assert_eq!((heard, &rest[0]), (note, &block));
        assert!(rest.len() > 10 && crate::messages::is_block(&rest[0]) && !crate::messages::is_block(&rest[1]));
    }

    /// A home router in front of one machine: it lets in only what comes from where that machine has sent to.
    struct Router {
        /// Where the machine behind it finds the one outside, and where that one sees it.
        inside: SocketAddr,
        outside: SocketAddr,
        blocked: Arc<std::sync::atomic::AtomicUsize>,
        stop: Arc<AtomicBool>,
        joins: Vec<std::thread::JoinHandle<()>>,
    }

    impl Router {
        /// In front of `behind`, whose packets go on to `to`.
        fn new(behind: SocketAddr, to: SocketAddr) -> Router {
            let bind = || Arc::new(std::net::UdpSocket::bind("127.0.0.1:0").unwrap());
            let (ins, out) = (bind(), bind());
            let (inside, outside) = (ins.local_addr().unwrap(), out.local_addr().unwrap());
            let (blocked, stop) = (Arc::new(std::sync::atomic::AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
            let open = Arc::new(AtomicBool::new(false));
            let run = |from: Arc<std::net::UdpSocket>,
                       on: Arc<std::net::UdpSocket>,
                       only: SocketAddr,
                       next: SocketAddr,
                       comes_in: bool| {
                let (blocked, stop, open) = (blocked.clone(), stop.clone(), open.clone());
                std::thread::spawn(move || {
                    let mut buf = [0u8; 65_536];
                    while !stop.load(Ordering::Acquire) {
                        let Ok((n, src)) = from.recv_from(&mut buf) else { continue };
                        if n == 0 {
                            continue;
                        }
                        if src != only || (comes_in && !open.load(Ordering::Acquire)) {
                            blocked.fetch_add(1, Ordering::AcqRel);
                            continue;
                        }
                        open.store(true, Ordering::Release);
                        let _ = on.send_to(&buf[..n], next);
                    }
                })
            };
            let joins = vec![run(ins.clone(), out.clone(), behind, to, false), run(out, ins, to, behind, true)];
            Router { inside, outside, blocked, stop, joins }
        }
    }

    impl Drop for Router {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            let wake = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            for (j, to) in self.joins.drain(..).zip([self.inside, self.outside]) {
                while !j.is_finished() {
                    let _ = wake.send_to(&[], to);
                    std::thread::sleep(Duration::from_millis(2));
                }
                let _ = j.join();
            }
        }
    }

    /// Bob's router lets nobody in, and Ann knows him only at an address where he isn't. He found her, so she finds him:
    /// his domain's card, its objects, and the address to join it at, all from her one port. From any other port of hers
    /// nothing gets to him. Someone else at his old address doesn't pass for him, not even with a copy of his card, be it of
    /// an earlier session, and his other PC, asked by its own address, is the one that answers.
    #[test]
    fn a_friend_nobody_can_reach_is_asked_browsed_and_joined_over_the_way_back() {
        use pe_net::browse::{Body, Entry, Reply};
        use pe_net::core::{BrowseEvent, Config, Core, Lifecycle};
        use pe_net::thread::{Command, NetHandle};

        let dir = std::env::temp_dir().join(format!("pe-standing-router-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (ann, bob) = (Machine::new(245, &dir), Machine::new(246, &dir));
        let router = Router::new(bob.at, ann.at);
        let nobody = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let old = nobody.local_addr().unwrap();
        bob.adds_at(&ann, router.inside);
        ann.adds_at(&bob, old);
        ann.standing.look();
        bob.standing.look();
        assert!(until(|| ann.standing.links() == [(bob.me, router.outside)]), "linked: {:?}", ann.standing.links());

        // Bob's domain, which lists one object.
        let place = bob.presence.held().unwrap().register(256);
        let tag = place.tag();
        let hello = pe_net::lifecycle::Hello {
            protocol: 1,
            build: crate::net::build_id().to_vec(),
            selftest: [0; 32],
            selftest_unix_s: 0,
            line: [6; 32],
            token: Vec::new(),
            addrs: Vec::new(),
            clock_ready: true,
            tag: [0; 4],
            meant: [0; 4],
        };
        let mut cfg = Config::new(hello, true);
        cfg.mux = Some(place.ids());
        let core = Core::new(cfg, Identity::from_seed(&bob.seed), [6; 32]).unwrap();
        let start = Instant::now();
        let clock = Arc::new(move || HostTime(i64::try_from(start.elapsed().as_nanos()).unwrap()));
        let mut cabin = NetHandle::spawn_on(core, place, clock, 256, None).unwrap();
        cabin.command(Command::SetStatus(Some((bob.card("Bob's cabin", tag, 6), Visibility::Lan))));
        cabin.command(Command::SetBrowsable(true));

        // His name for it is asked at the address she has, with nobody there.
        let way = ann.way();
        let found = || crate::address::resolve_by(&way, old, Some(bob.me), None);
        assert!(until(|| found().is_ok()), "{:?}", found().map(|(i, _)| i.addrs));
        let (invite, card) = found().unwrap();
        assert_eq!((invite.addrs, invite.tag, card.card.label.as_str()), (vec![router.outside], tag, "Bob's cabin"));

        let browsing = crate::browsing::Browsing::by(ann.seed, Some(way.clone()));
        let target = crate::address::Target::Session(old, tag);
        let id = browsing.open(target, Some(bob.me), "Bob's cabin".into());
        let chair = Entry {
            id: 5,
            name: "Chair".into(),
            at_cm: [1, 2],
            glyph: 0,
            protected: false,
            placeable: true,
            files: false,
        };
        let state = || browsing.tabs().into_iter().find(|t| t.id == id).map(|t| t.state);
        let end = Instant::now() + Duration::from_secs(30);
        while state() == Some(crate::browsing::State::Opening) && Instant::now() < end {
            while let Some(l) = cabin.poll_lifecycle() {
                if let Lifecycle::Browse(BrowseEvent::Request { conn, request, .. }) = l {
                    let body = Body::List { label: "Bob's cabin".into(), roots: vec![chair.clone()] };
                    cabin.command(Command::BrowseAnswer { conn, reply: Reply { id: request.id, body } });
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(state(), Some(crate::browsing::State::Listed(vec![chair])));
        assert_eq!(router.blocked.load(Ordering::Acquire), 0, "everything left from the one port");
        let other = crate::way::Way::default().query_for(router.outside, Some(tag), Duration::from_secs(1));
        assert!(other.is_err() && router.blocked.load(Ordering::Acquire) > 0, "another port gets nowhere");

        // Someone else is at Bob's old address now, and Bob's second PC at one of its own.
        let machine = |card: &dyn Fn([u8; 4]) -> Vec<u8>| {
            let mux = Mux::bind(([127, 0, 0, 1], 0).into(), pe_net_crypto::random::os()).unwrap();
            let place = mux.register(8);
            assert!(place.set_card(Some((card(place.tag()), Visibility::Lan))));
            (mux.local_addr().unwrap(), place, mux)
        };
        let stranger = machine(&|tag| ann.card("Somebody's", tag, 7));
        let (invite, _) = crate::address::resolve_by(&way, stranger.0, Some(bob.me), None).unwrap();
        assert_eq!(invite.addrs, [router.outside], "Bob, not whoever has his old address");
        let copied = machine(&|_| bob.card("Bob's cabin", tag, 6));
        let (invite, _) = crate::address::resolve_by(&way, copied.0, Some(bob.me), None).unwrap();
        assert_eq!(invite.addrs, [router.outside], "Bob, not whoever shows a copy of his card");
        let earlier = machine(&|_| bob.card_until(crate::net::unix_now() - 1, "Bob's cabin", [9; 4], 6));
        let (invite, _) = crate::address::resolve_by(&way, earlier.0, Some(bob.me), None).unwrap();
        assert_eq!(invite.addrs, [router.outside], "nor of an earlier one");
        let second = machine(&|tag| bob.card("Bob's shed", tag, 8));
        let (_, found) = crate::address::resolve_by(&way, second.0, Some(bob.me), None).unwrap();
        assert_eq!(found.card.label, "Bob's shed", "the address asked goes first");

        browsing.stop();
        cabin.stop().unwrap();
        drop((ann, bob, router, stranger, copied, earlier, second));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Someone who was added and then removed while their game was off isn't told until they come, and hears nothing when
    /// they do: the secret is gone, so nothing answers.
    #[test]
    fn someone_removed_while_away_finds_nobody() {
        let dir = std::env::temp_dir().join(format!("pe-standing-away-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (ann, bob) = (Machine::new(243, &dir), Machine::new(244, &dir));
        bob.settings.set(FIND_ME, crate::settings::SettingValue::Bool(false)).unwrap();
        ann.adds(&bob);
        friends::remove(&ann.store, bob.me).unwrap();
        // Bob knows where Ann is, and asks with the secret he was told.
        bob.adds(&ann);
        assert!(locked(&bob.store).friends().is_added_by(&ann.me), "Bob's game wasn't told");
        locked(&ann.store).told(bob.me, &[1, 0]);
        bob.settings.set(FIND_ME, crate::settings::SettingValue::Bool(true)).unwrap();
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!((bob.sees(&ann), ann.sees(&bob)), (None, None));
        assert!(bob.standing.shared.links.lock().unwrap().is_empty(), "no link at all");
        drop((ann, bob));
        let _ = std::fs::remove_dir_all(dir);
    }
}
