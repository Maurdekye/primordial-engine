//! The server browser's data (M2 F1; app.md 4.4): favourites, LAN discovery and each domain's live status, for the
//! Gnomon's Sessions page. Players see "domain".
//!
//! - **Favourites** ([`Favourites`]): `favourites.toml` in the data folder beside the identity file, one
//!   `[[favourite]]` table each with its `address` (as typed: a name or an IP, with or without a port), its `label` and
//!   the `key` its card carried when it was saved (64 hex). Written whole to a temporary file and renamed, so a crash
//!   never leaves half a file. Only this subset of TOML is written or read; a line it doesn't know is skipped.
//! - **The poller** ([`Browser`]): a thread of its own, running only while the page is open
//!   ([`Browser::set_open`]): every [`ROUND`] it asks each favourite's address for its card and broadcasts the query
//!   on the LAN (the limited broadcast and each private IPv4 address's /24, on [`crate::address::PORT`]), from one
//!   socket of its own, and takes the replies until the next round. Each row says the domain's label, players, ping,
//!   whether it can be joined, and for a favourite whether its key changed.
//! - **What it can't find:** a session on another port than 24642 is found only as a favourite; Tailscale and other
//!   VPNs carry no broadcast, so a VPN domain is added by address. IPv6 LANs are not searched in M2.
//! - **Recent players** ([`crate::recent`]): every player this machine has been in a session with. The poller asks
//!   each one's addresses too, and a row shows the domain whose card that player's machine answers with (its key the
//!   player's), or "not answering". The browser owns the store: sessions note into it, and its thread writes the file.
//! - **Where the player is present** (M2's B5, `crate::address`, "Present at"): a card naming another port of its
//!   address is followed there, and if the same key answers there, the row shows that card instead (a favourite or
//!   a Recent player at the port of the domain the machine's player is present in, a LAN domain likewise). A row
//!   shows the followed card while it answered within the last two rounds; otherwise the card asked at the row's own
//!   address, which can't be joined there if it names its own domain at the other port (`Present::Here`: it may be
//!   the card keeper's), and says why. A follow's answer is matched by its query's nonce, so it never takes another
//!   query's answer from the same address.
//! - **Off the render thread:** the page reads [`Browser::listing`], a copy, and redraws only when its `version` moved.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pe_net::status::{Asker, Nonce};
use pe_net::udp::UdpReader;
use pe_net_crypto::status::StatusCard;
use pe_seams::{HostTime, MemberKey};

use crate::address::{PORT, not_joinable, parse_address, present_unreached, redirect};

/// How often the poller asks again while the page is open.
pub const ROUND: Duration = Duration::from_secs(3);
/// A LAN domain not heard for this long leaves the list.
pub const LAN_GONE: Duration = Duration::from_secs(10);
/// The most LAN domains listed.
pub const MAX_LAN: usize = 32;
/// The most favourites kept.
pub const MAX_FAVOURITES: usize = 64;
/// The file's name in the data folder.
pub const FILE: &str = "favourites.toml";

/// One saved domain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Favourite {
    /// As the player typed it: `192.168.1.20`, `sam-pc:24642`, `[fd7a::1]:24642`.
    pub address: String,
    pub label: String,
    /// The key its card carried when it was saved: a card with another is flagged ([`Row::key_changed`]).
    pub key: Option<MemberKey>,
}

/// The favourites file (module doc).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Favourites {
    pub list: Vec<Favourite>,
}

fn hex32(k: &[u8; 32]) -> String {
    k.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex32(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(std::str::from_utf8(&b[2 * i..2 * i + 2]).ok()?, 16).ok()?;
    }
    Some(out)
}

/// A TOML basic string.
fn quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A TOML basic string's text, if `s` is exactly one.
fn unquoted(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut it = inner.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => match it.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'u' => {
                    let h: String = (0..4).map(|_| it.next()).collect::<Option<String>>()?;
                    out.push(char::from_u32(u32::from_str_radix(&h, 16).ok()?)?);
                }
                _ => return None,
            },
            '"' => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

impl Favourites {
    /// The file's text.
    pub fn to_text(&self) -> String {
        let mut t = String::from("# Primordial Engine: favourite domains (the Sessions page writes this file).\n");
        for f in &self.list {
            t.push_str("\n[[favourite]]\n");
            t.push_str(&format!("address = {}\n", quoted(&f.address)));
            t.push_str(&format!("label = {}\n", quoted(&f.label)));
            if let Some(k) = f.key {
                t.push_str(&format!("key = {}\n", quoted(&hex32(&k.0))));
            }
        }
        t
    }

    /// The favourites a file's text holds. Lines it doesn't know are skipped; a table without an address is dropped.
    pub fn from_text(text: &str) -> Favourites {
        let mut list = Vec::new();
        let mut cur: Option<Favourite> = None;
        let finish = |cur: &mut Option<Favourite>, list: &mut Vec<Favourite>| {
            if let Some(f) = cur.take().filter(|f| !f.address.is_empty()) {
                list.push(f);
            }
        };
        for line in text.lines().map(str::trim) {
            if line == "[[favourite]]" {
                finish(&mut cur, &mut list);
                cur = Some(Favourite { address: String::new(), label: String::new(), key: None });
                continue;
            }
            // Any other table ends the favourite: its keys aren't a favourite's.
            if line.starts_with('[') {
                finish(&mut cur, &mut list);
                continue;
            }
            let (Some(f), Some((k, v))) = (cur.as_mut(), line.split_once('=')) else { continue };
            let Some(v) = unquoted(v.trim()) else { continue };
            match k.trim() {
                "address" => f.address = v,
                "label" => f.label = v,
                "key" => f.key = unhex32(&v).map(MemberKey),
                _ => {}
            }
        }
        finish(&mut cur, &mut list);
        list.truncate(MAX_FAVOURITES);
        Favourites { list }
    }

    /// The favourites in `dir`'s file; none if there is no file.
    pub fn load(dir: &Path) -> io::Result<Favourites> {
        match std::fs::read_to_string(dir.join(FILE)) {
            Ok(t) => Ok(Favourites::from_text(&t)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Favourites::default()),
            Err(e) => Err(e),
        }
    }

    /// Write them to `dir`'s file: a temporary file, then a rename over the old one.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{FILE}.tmp"));
        std::fs::write(&tmp, self.to_text())?;
        std::fs::rename(&tmp, dir.join(FILE))
    }

    /// Add or update the favourite at `address` (the same text), keeping at most [`MAX_FAVOURITES`].
    pub fn put(&mut self, f: Favourite) {
        if let Some(x) = self.list.iter_mut().find(|x| x.address == f.address) {
            *x = f;
        } else if self.list.len() < MAX_FAVOURITES {
            self.list.push(f);
        }
    }

    /// Remove the favourite at `address`; whether there was one.
    pub fn remove(&mut self, address: &str) -> bool {
        let n = self.list.len();
        self.list.retain(|f| f.address != address);
        self.list.len() != n
    }
}

/// One domain on the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// What the player saved or typed, or the LAN address that answered.
    pub address: String,
    /// Where its card came from (`None` before any answer).
    pub at: Option<SocketAddr>,
    pub label: String,
    pub players: Option<(u16, u16)>,
    pub ping_ms: Option<u32>,
    /// `None` when it can be joined now; otherwise why not ("no answer", "full: …", "another build").
    pub not_joinable: Option<String>,
    pub key: Option<MemberKey>,
    /// A favourite whose card carries another key than the saved one.
    pub key_changed: bool,
    /// (B7) The line its card names: a domain this machine is in already shows as such.
    pub line: Option<[u8; 32]>,
    /// (Q6) Its card says it may be browsed without joining (`StatusCard::browsable`).
    pub browsable: bool,
    pub favourite: bool,
    /// A recent player's row: the player, whose machine answers for it.
    pub player: Option<MemberKey>,
}

/// What the page shows. `version` moves whenever anything in it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub favourites: Vec<Row>,
    /// Each recent player, the most recently seen first ([`crate::recent`]).
    pub recent: Vec<Row>,
    pub lan: Vec<Row>,
    pub version: u64,
}

/// The browser (module doc).
pub struct Browser {
    dir: PathBuf,
    favourites: Arc<Mutex<Favourites>>,
    recent: Arc<Mutex<crate::recent::Store>>,
    listing: Arc<Mutex<Listing>>,
    open: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Browser {
    /// The browser over the favourites in `dir` (the data folder), its poller started but idle until the page opens.
    /// `me`: this machine's key, whose own domain isn't listed on the LAN.
    pub fn start(dir: PathBuf, me: Option<MemberKey>) -> io::Result<Browser> {
        let favs = Favourites::load(&dir).unwrap_or_else(|e| {
            crate::err!("browse: couldn't read {}: {e}; starting with no favourites", dir.join(FILE).display());
            Favourites::default()
        });
        let favourites = Arc::new(Mutex::new(favs));
        let recent = Arc::new(Mutex::new(crate::recent::Store::load(&dir, me)));
        crate::recent::install(recent.clone(), dir.clone());
        let listing = Arc::new(Mutex::new(Listing::default()));
        let (open, stop) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (f, r, l, o, s) = (favourites.clone(), recent.clone(), listing.clone(), open.clone(), stop.clone());
        let d = dir.clone();
        let thread =
            std::thread::Builder::new().name("pe-browse".into()).spawn(move || poll(&f, &r, &l, &o, &s, me, &d))?;
        Ok(Browser { dir, favourites, recent, listing, open, stop, thread: Some(thread) })
    }

    /// The page opened or closed: the poller runs only while it is open.
    pub fn set_open(&self, open: bool) {
        self.open.store(open, Ordering::Release);
    }

    /// The page's copy of what the poller found.
    pub fn listing(&self) -> Listing {
        self.listing.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The recent players as kept.
    pub fn recent(&self) -> crate::recent::Recent {
        self.recent.lock().unwrap_or_else(|e| e.into_inner()).recent.clone()
    }

    /// The favourites as saved.
    pub fn favourites(&self) -> Favourites {
        self.favourites.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Save `row`'s domain as a favourite (its label and key as its card said), or update it; written at once.
    pub fn favourite(&self, row: &Row) -> io::Result<()> {
        let mut f = self.favourites.lock().unwrap_or_else(|e| e.into_inner());
        f.put(Favourite { address: row.address.clone(), label: row.label.clone(), key: row.key });
        f.save(&self.dir)
    }

    /// Add an address the player typed as a favourite, before any answer (its label is the address until one comes).
    pub fn add(&self, address: &str) -> Result<(), String> {
        crate::address::parse_target(address)?;
        let mut f = self.favourites.lock().unwrap_or_else(|e| e.into_inner());
        if !f.list.iter().any(|x| x.address == address.trim()) {
            f.put(Favourite { address: address.trim().into(), label: address.trim().into(), key: None });
        }
        f.save(&self.dir).map_err(|e| format!("couldn't save the favourites: {e}"))
    }

    /// Forget a favourite; written at once.
    pub fn unfavourite(&self, address: &str) -> io::Result<()> {
        let mut f = self.favourites.lock().unwrap_or_else(|e| e.into_inner());
        if f.remove(address) {
            f.save(&self.dir)?;
        }
        Ok(())
    }

    /// Take a favourite's new key (the player chose Join anyway after the key-changed warning).
    pub fn trust_new_key(&self, address: &str, key: MemberKey) -> io::Result<()> {
        let mut f = self.favourites.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(x) = f.list.iter_mut().find(|x| x.address == address) {
            x.key = Some(key);
            f.save(&self.dir)?;
        }
        Ok(())
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        crate::recent::uninstall_if(&self.recent);
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.recent.lock().unwrap_or_else(|e| e.into_inner()).save_if_changed(&self.dir);
    }
}

/// The LAN broadcast addresses on the PE port: the limited broadcast and each private IPv4 route address's /24.
pub fn broadcasts() -> Vec<SocketAddr> {
    let mut out = vec![SocketAddr::new(Ipv4Addr::BROADCAST.into(), PORT)];
    for ip in crate::net::route_addresses(false) {
        if let IpAddr::V4(v4) = ip
            && v4.is_private()
        {
            let o = v4.octets();
            let b = SocketAddr::new(Ipv4Addr::new(o[0], o[1], o[2], 255).into(), PORT);
            if !out.contains(&b) {
                out.push(b);
            }
        }
    }
    out
}

/// What one card says, as a row's fields.
fn fill(row: &mut Row, card: &StatusCard, at: SocketAddr, rtt: Duration, now_unix_s: u64) {
    row.at = Some(at);
    row.label = card.label.clone();
    row.players = Some((card.players, card.max_players));
    row.ping_ms = Some(u32::try_from(rtt.as_millis()).unwrap_or(u32::MAX));
    row.not_joinable = not_joinable(card, now_unix_s);
    row.key = Some(MemberKey(card.key));
    row.line = card.line;
    row.browsable = card.browsable;
}

fn random8() -> [u8; 8] {
    let mut b = [0u8; 8];
    let _ = pe_net_crypto::random::os().fill(&mut b);
    b
}

/// The poller's thread (module doc).
fn poll(
    favourites: &Mutex<Favourites>,
    recent: &Mutex<crate::recent::Store>,
    listing: &Mutex<Listing>,
    open: &AtomicBool,
    stop: &AtomicBool,
    me: Option<MemberKey>,
    dir: &Path,
) {
    let socket =
        match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|s| s.set_broadcast(true).map(|()| Arc::new(s))) {
            Ok(s) => s,
            Err(e) => {
                crate::err!("browse: the Sessions page's socket didn't open ({e}); the page lists nothing");
                return;
            }
        };
    // No receive timeout on the socket (pe_net::udp: on Windows one could write into this thread's stack).
    let reader = match UdpReader::spawn(&socket, "browse-rx", 256) {
        Ok(r) => r,
        Err(e) => {
            crate::err!("browse: the Sessions page's reader didn't start ({e}); the page lists nothing");
            return;
        }
    };
    let start = Instant::now();
    let host = || HostTime(i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX));
    let mut asker = Asker::new(ROUND, 256);
    // LAN domains by the address that answered, with when they last did.
    let mut lan: BTreeMap<SocketAddr, (Row, Instant)> = BTreeMap::new();
    // Favourites' latest answers by their address text, with the round they came in.
    let mut fav: BTreeMap<String, (Row, u64)> = BTreeMap::new();
    // Recent players' latest answers, by player, with the round they came in.
    let mut heard: BTreeMap<MemberKey, (Row, u64)> = BTreeMap::new();
    let mut round = 0u64;
    // Whom each unicast query asked for: favourites by their address text, recent players by key (one address may be
    // both, and is asked once).
    let mut asked_for: BTreeMap<SocketAddr, Vec<Asked>> = BTreeMap::new();
    // (B5) Each follow query by its nonce: whose rows its answer is for, and the key it must carry (by nonce, so a
    // follow never takes another query's answer from the same address, @neon-reviewer's H on 6ba82d7c7).
    // Kept for the round after the one it was sent in, as the asker's own wait is (@neon-reviewer's Low on d17c3953e).
    let mut follows: BTreeMap<Nonce, (Origin, MemberKey, u64)> = BTreeMap::new();
    while !stop.load(Ordering::Acquire) {
        recent.lock().unwrap_or_else(|e| e.into_inner()).save_if_changed(dir);
        if !open.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        round += 1;
        let saved = favourites.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let players = recent.lock().unwrap_or_else(|e| e.into_inner()).recent.list.clone();
        asked_for.clear();
        follows.retain(|_, (_, _, sent)| round.saturating_sub(*sent) < 2);
        let wanted = (saved.list.iter())
            .filter_map(|f| parse_address(&f.address).ok().map(|a| (a, Asked::Favourite(f.address.clone()))))
            .chain(players.iter().flat_map(|p| p.addrs.iter().map(move |a| (*a, Asked::Player(p.key)))));
        for (a, who) in wanted {
            let asks = asked_for.entry(a).or_default();
            if asks.is_empty() {
                let q = asker.ask(host(), a, random8(), false);
                let _ = socket.send_to(&q, a);
            }
            asks.push(who);
        }
        for b in broadcasts() {
            let q = asker.ask(host(), b, random8(), true);
            let _ = socket.send_to(&q, b);
        }
        let until = Instant::now() + ROUND;
        while Instant::now() < until && !stop.load(Ordering::Acquire) {
            let left = until.saturating_duration_since(Instant::now()).min(Duration::from_millis(200));
            let Ok(d) = reader.recv_timeout(left.max(Duration::from_millis(1))) else { continue };
            let from = d.from;
            let nonce = pe_net::status::decode_reply(&d.data).map(|(n, _)| n);
            let answer = asker.answer(host(), from, &d.data);
            reader.recycle(d.data);
            let Some(answer) = answer else { continue };
            let Ok(card) = StatusCard::verify(&answer.card) else { continue };
            let now_unix = crate::net::unix_now();
            let key = MemberKey(card.key);
            // `origin`: whose rows this answer is for; `at`: where it answered (the followed port for a follow's
            // answer, module doc).
            let (origin, at) = match nonce.and_then(|n| follows.remove(&n)) {
                Some((o, k, _)) if k == key => (o, answer.asked),
                // Another key at the followed port: the card asked at the origin stands.
                Some(_) => continue,
                None => {
                    let o = origin_of(&asked_for, answer.asked, from);
                    if let Some(to) = redirect(&card, o.addr())
                        && !(matches!(o, Origin::Lan(_)) && me == Some(key))
                    {
                        let n = random8();
                        let q = asker.ask(host(), to, n, false);
                        let _ = socket.send_to(&q, to);
                        follows.insert(n, (o, key, round));
                    }
                    (o, o.addr())
                }
            };
            let followed = at != origin.addr();
            // Where this answer's card points, if elsewhere: a row showing that port's card keeps it while it answered
            // within two rounds, and a card naming its own domain there can't be joined here (module doc).
            let named = if followed { None } else { redirect(&card, origin.addr()) };
            let unreached = named
                .filter(|_| matches!(card.present, Some(pe_net_crypto::status::Present::Here(_))))
                .map(|to| present_unreached(&card, to));
            let fill = |row: &mut Row, card: &StatusCard, at: SocketAddr, rtt: Duration, now_unix: u64| {
                fill(row, card, at, rtt, now_unix);
                if let Some(why) = &unreached {
                    row.not_joinable = Some(why.clone());
                }
            };
            let keeps = |r: Option<&(Row, u64)>| {
                named.is_some_and(|to| r.is_some_and(|(r, rd)| r.at == Some(to) && round.saturating_sub(*rd) < 2))
            };
            match origin {
                Origin::Unicast(asked) => {
                    for who in asked_for.get(&asked).into_iter().flatten() {
                        match who {
                            Asked::Favourite(address) => {
                                if keeps(fav.get(address)) {
                                    continue;
                                }
                                let mut row = Row { address: address.clone(), favourite: true, ..Row::empty() };
                                fill(&mut row, &card, at, answer.rtt, now_unix);
                                // Pinned on first use (@shader-reviewer's M3 on f4ac4171): a favourite saved by address
                                // has no key until its first verified answer, which then becomes the key a later change
                                // is flagged against.
                                pin_first(favourites, dir, address, key);
                                fav.insert(address.clone(), (row, round));
                            }
                            // Only the player's own machine answers for it: another key at its old address is someone
                            // else's.
                            Asked::Player(k) if *k == key => {
                                if keeps(heard.get(k)) {
                                    continue;
                                }
                                let mut row = Row { address: at.to_string(), player: Some(*k), ..Row::empty() };
                                fill(&mut row, &card, at, answer.rtt, now_unix);
                                heard.insert(*k, (row, round));
                            }
                            Asked::Player(_) => {}
                        }
                    }
                }
                // A LAN domain followed is listed at the followed port instead, while that answers (LAN_GONE).
                Origin::Lan(asked) => {
                    let room = lan.len() < MAX_LAN || lan.contains_key(&at) || (followed && lan.contains_key(&asked));
                    if me != Some(key) && room {
                        if followed {
                            lan.remove(&asked);
                        }
                        if !named.is_some_and(|to| lan.contains_key(&to)) {
                            let mut row = Row { address: at.to_string(), ..Row::empty() };
                            fill(&mut row, &card, at, answer.rtt, now_unix);
                            lan.insert(at, (row, Instant::now()));
                        }
                    }
                }
            }
            publish(listing, &saved, &fav, &players, &heard, &mut lan, round);
        }
        publish(listing, &saved, &fav, &players, &heard, &mut lan, round);
    }
}

/// Whose rows an answer is for (B5): those a unicast query to an address asked for (favourites, recent players), or
/// the LAN domain at the address that answered a broadcast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    Unicast(SocketAddr),
    Lan(SocketAddr),
}

impl Origin {
    fn addr(self) -> SocketAddr {
        match self {
            Origin::Unicast(a) | Origin::Lan(a) => a,
        }
    }
}

/// An answer to the query sent to `asked`, from `from`: a unicast query's when `asked` was asked for a row, else a
/// broadcast's, for the LAN domain at `from`, even when `from` is also asked for (a recent player's old address).
fn origin_of(asked_for: &BTreeMap<SocketAddr, Vec<Asked>>, asked: SocketAddr, from: SocketAddr) -> Origin {
    if asked_for.contains_key(&asked) { Origin::Unicast(asked) } else { Origin::Lan(from) }
}

/// Whom a unicast query asked for.
enum Asked {
    /// A favourite, by its address as saved.
    Favourite(String),
    /// A recent player, by key: only its own machine's card answers for it.
    Player(MemberKey),
}

impl Row {
    /// A row with nothing heard yet.
    fn empty() -> Row {
        Row {
            address: String::new(),
            at: None,
            label: String::new(),
            players: None,
            ping_ms: None,
            not_joinable: None,
            key: None,
            key_changed: false,
            line: None,
            browsable: false,
            favourite: false,
            player: None,
        }
    }
}

/// What a recent player's row says without an answer in the last two rounds.
pub const NOT_ANSWERING: &str = "not answering";

/// A recent player's row: its latest answer if it came within the last two rounds, else [`NOT_ANSWERING`] (offline,
/// or in a domain that takes no joins, which answers nobody).
fn recent_row(p: &crate::recent::Player, answer: Option<&(Row, u64)>, round: u64) -> Row {
    match answer.filter(|(_, r)| round.saturating_sub(*r) < 2) {
        Some((row, _)) => row.clone(),
        None => Row {
            address: p.addrs.first().map(SocketAddr::to_string).unwrap_or_default(),
            not_joinable: Some(NOT_ANSWERING.into()),
            player: Some(p.key),
            ..Row::empty()
        },
    }
}

/// Save `key` as the favourite at `address`'s key if it has none yet (pinned on first use); written at once.
fn pin_first(favourites: &Mutex<Favourites>, dir: &Path, address: &str, key: MemberKey) {
    let mut f = favourites.lock().unwrap_or_else(|e| e.into_inner());
    let Some(x) = f.list.iter_mut().find(|x| x.address == address && x.key.is_none()) else { return };
    x.key = Some(key);
    if let Err(e) = f.save(dir) {
        crate::err!("browse: couldn't save the favourites: {e}");
    }
}

/// The listing from the latest answers: each favourite in its saved order (no answer for two rounds says so), then the
/// LAN's domains heard within [`LAN_GONE`] that aren't favourites. Bumps the version only on a change.
#[allow(clippy::too_many_arguments)]
fn publish(
    listing: &Mutex<Listing>,
    saved: &Favourites,
    fav: &BTreeMap<String, (Row, u64)>,
    players: &[crate::recent::Player],
    heard: &BTreeMap<MemberKey, (Row, u64)>,
    lan: &mut BTreeMap<SocketAddr, (Row, Instant)>,
    round: u64,
) {
    lan.retain(|_, (_, at)| at.elapsed() < LAN_GONE);
    let favourites: Vec<Row> = saved.list.iter().map(|f| favourite_row(f, fav.get(&f.address), round)).collect();
    let recent: Vec<Row> = players.iter().map(|p| recent_row(p, heard.get(&p.key), round)).collect();
    let mut lan_rows: Vec<Row> = lan
        .values()
        .map(|(r, _)| r.clone())
        .filter(|r| !favourites.iter().any(|f| f.at == r.at || (f.key.is_some() && f.key == r.key)))
        .collect();
    // Joinable first, then by label: a host answering from many ports with "AAAA" labels can't push the real domains off
    // the page as easily (@shader-reviewer's Low on f4ac4171).
    lan_rows.sort_by(|a, b| {
        (a.not_joinable.is_some(), &a.label, &a.address).cmp(&(b.not_joinable.is_some(), &b.label, &b.address))
    });
    let mut l = listing.lock().unwrap_or_else(|e| e.into_inner());
    if l.favourites != favourites || l.recent != recent || l.lan != lan_rows {
        l.favourites = favourites;
        l.recent = recent;
        l.lan = lan_rows;
        l.version += 1;
    }
}

/// A favourite's row: its latest answer if it came within the last two rounds, else "no answer".
fn favourite_row(f: &Favourite, answer: Option<&(Row, u64)>, round: u64) -> Row {
    match answer.filter(|(_, r)| round.saturating_sub(*r) < 2) {
        Some((row, _)) => {
            let mut row = row.clone();
            row.key_changed = f.key.is_some() && row.key.is_some() && f.key != row.key;
            if row.key_changed {
                row.not_joinable.get_or_insert_with(|| "it answers with another key than the saved one".into());
            }
            row
        }
        None => Row {
            address: f.address.clone(),
            label: f.label.clone(),
            not_joinable: Some("no answer".into()),
            key: f.key,
            favourite: true,
            ..Row::empty()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favourites_round_trip_through_their_file_text() {
        let f = Favourites {
            list: vec![
                Favourite {
                    address: "192.168.1.20".into(),
                    label: "Sam's \"big\" domain\\".into(),
                    key: Some(MemberKey([7; 32])),
                },
                Favourite { address: "[fd7a::1]:24642".into(), label: "é ☃".into(), key: None },
            ],
        };
        let text = f.to_text();
        assert_eq!(Favourites::from_text(&text), f);
        assert!(text.contains("[[favourite]]\naddress = \"192.168.1.20\""), "{text}");
    }

    #[test]
    fn a_file_with_strange_lines_keeps_what_it_can() {
        let text = "junk\n[[favourite]]\nlabel = \"no address\"\n[[favourite]]\naddress = \"10.0.0.1\"\nkey = \"zz\"\n\
                    colour = \"red\"\nlabel = unquoted\n[other]\naddress = \"x\"\n";
        let f = Favourites::from_text(text);
        assert_eq!(f.list.len(), 1, "{f:?}");
        assert_eq!((f.list[0].address.as_str(), f.list[0].key), ("10.0.0.1", None));
    }

    #[test]
    fn favourites_save_and_load_and_change() {
        let dir = std::env::temp_dir().join(format!("pe-app-browse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(Favourites::load(&dir).unwrap(), Favourites::default(), "no file yet");
        let mut f = Favourites::default();
        f.put(Favourite { address: "10.0.0.1".into(), label: "A".into(), key: None });
        f.put(Favourite { address: "10.0.0.1".into(), label: "A2".into(), key: Some(MemberKey([1; 32])) });
        f.save(&dir).unwrap();
        let back = Favourites::load(&dir).unwrap();
        assert_eq!(back.list.len(), 1);
        assert_eq!(back.list[0].label, "A2");
        assert!(!dir.join(format!("{FILE}.tmp")).exists(), "the temporary file was renamed");
        let mut back = back;
        assert!(back.remove("10.0.0.1") && !back.remove("10.0.0.1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_favourite_with_no_answer_for_two_rounds_says_so_and_a_new_key_is_flagged() {
        let f = Favourite { address: "10.0.0.1".into(), label: "A".into(), key: Some(MemberKey([1; 32])) };
        assert_eq!(favourite_row(&f, None, 5).not_joinable.as_deref(), Some("no answer"));
        let answered = Row {
            address: "10.0.0.1".into(),
            at: Some("10.0.0.1:24642".parse().unwrap()),
            label: "A".into(),
            players: Some((1, 2)),
            ping_ms: Some(3),
            not_joinable: None,
            key: Some(MemberKey([2; 32])),
            key_changed: false,
            line: None,
            browsable: false,
            favourite: true,
            player: None,
        };
        let r = favourite_row(&f, Some(&(answered.clone(), 4)), 5);
        assert!(r.key_changed);
        assert!(r.not_joinable.is_some());
        assert_eq!(favourite_row(&f, Some(&(answered, 3)), 5).not_joinable.as_deref(), Some("no answer"));
    }

    /// A recent player's row (U3 a, 11-30): its own machine's latest answer within two rounds, else "not answering",
    /// at its first address, still naming the player.
    #[test]
    fn a_recent_player_with_no_answer_for_two_rounds_is_not_answering() {
        let at: SocketAddr = "10.0.0.7:24642".parse().unwrap();
        let p = crate::recent::Player { key: MemberKey([7; 32]), addrs: vec![at], seen_unix: 1 };
        let quiet = recent_row(&p, None, 5);
        assert_eq!(
            (quiet.player, quiet.address.as_str(), quiet.not_joinable.as_deref()),
            (Some(p.key), "10.0.0.7:24642", Some(NOT_ANSWERING))
        );
        let answered = Row { label: "Sam's domain".into(), at: Some(at), player: Some(p.key), ..Row::empty() };
        assert_eq!(recent_row(&p, Some(&(answered.clone(), 4)), 5), answered);
        assert_eq!(recent_row(&p, Some(&(answered, 3)), 5).not_joinable.as_deref(), Some(NOT_ANSWERING));
    }

    /// A favourite added by address is pinned to the key of its first verified answer; a later answer with another
    /// key is then flagged (@shader-reviewer's M3 on f4ac4171).
    #[test]
    fn a_favourite_added_by_address_is_pinned_on_first_use() {
        let dir = std::env::temp_dir().join(format!("pe-app-browse-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let favs = Mutex::new(Favourites::default());
        favs.lock().unwrap().put(Favourite { address: "10.0.0.9".into(), label: "10.0.0.9".into(), key: None });
        pin_first(&favs, &dir, "10.0.0.9", MemberKey([1; 32]));
        pin_first(&favs, &dir, "10.0.0.9", MemberKey([2; 32]));
        let saved = favs.lock().unwrap().list[0].clone();
        assert_eq!(saved.key, Some(MemberKey([1; 32])), "the first answer's key, kept");
        assert_eq!(Favourites::load(&dir).unwrap().list[0].key, Some(MemberKey([1; 32])), "and saved");
        let answered_b = Row {
            address: "10.0.0.9".into(),
            at: Some("10.0.0.9:24642".parse().unwrap()),
            label: "X".into(),
            players: Some((1, 2)),
            ping_ms: Some(1),
            not_joinable: None,
            key: Some(MemberKey([2; 32])),
            key_changed: false,
            line: None,
            browsable: false,
            favourite: true,
            player: None,
        };
        assert!(favourite_row(&saved, Some(&(answered_b, 1)), 1).key_changed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (B5) A card signed by machine `seed`, labelled `label`, saying where its player is.
    fn present_card(
        seed: u8,
        label: &str,
        present: pe_net_crypto::status::Present,
    ) -> Option<(Vec<u8>, pe_net_crypto::status::Visibility)> {
        use pe_net_crypto::identity::Identity;
        use pe_net_crypto::status::Visibility as CardVisibility;
        let id = Identity::from_seed(&[seed; 32]);
        let c = StatusCard {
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
            present: Some(present),
            line: None,
            browsable: false,
            private: false,
        };
        Some((c.sign(&id).unwrap(), CardVisibility::Lan))
    }

    /// (B5) A keeper on loopback standing in for a session's socket, answering with what is put in its presence.
    fn stand_in() -> (crate::keeper::Keeper, Arc<crate::address::Presence>) {
        let p = Arc::new(crate::address::Presence::default());
        p.set(Some(1));
        (crate::keeper::Keeper::start(SocketAddr::from(([127, 0, 0, 1], 0)), p.clone()).unwrap(), p)
    }

    /// (B5) A browser over a fresh folder with these favourites, its page open.
    fn browsing(name: &str, favourites: &[SocketAddr]) -> (Browser, PathBuf) {
        let dir = std::env::temp_dir().join(format!("pe-app-browse-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let browser = Browser::start(dir.clone(), None).unwrap();
        for f in favourites {
            browser.add(&f.to_string()).unwrap();
        }
        browser.set_open(true);
        (browser, dir)
    }

    /// (B5) Waits up to 10 s for the listing's favourites to satisfy `f`.
    fn until_favourites(browser: &Browser, f: impl Fn(&[Row]) -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if f(&browser.listing().favourites) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// (B5) A favourite asked at one port whose card names another present port shows the card there, with its
    /// address, while the same key answers there; else the card at its own address, not joinable there when that card
    /// names its own domain at the other port (the keeper's forward).
    #[test]
    fn a_favourite_follows_its_player_to_the_present_port() {
        use pe_net_crypto::status::Present;
        let ((there_k, there_p), (held_k, held_p)) = (stand_in(), stand_in());
        let (there, held) = (there_k.local_addr(), held_k.local_addr());
        there_p.publish(1, present_card(6, "present", Present::Here(there.port())));
        held_p.publish(1, present_card(6, "connected", Present::Elsewhere(there.port())));
        let (browser, dir) = browsing("follow", &[held]);
        let shows = |label: &str, at: SocketAddr| {
            until_favourites(&browser, |f| f.first().is_some_and(|r| r.label == label && r.at == Some(at)))
        };
        assert!(shows("present", there), "{:?}", browser.listing().favourites);
        assert_eq!(browser.listing().favourites[0].address, held.to_string(), "the favourite keeps its address");
        // The present port stops answering: after two rounds the favourite shows the card at its own address.
        assert!(there_k.release());
        assert!(shows("connected", held), "{:?}", browser.listing().favourites);
        // The keeper's forward (the present session's own card) with its port unreachable: shown, not joinable here.
        held_p.publish(1, present_card(6, "present", Present::Here(there.port())));
        assert!(shows("present", held), "{:?}", browser.listing().favourites);
        let row = browser.listing().favourites[0].clone();
        assert!(row.not_joinable.as_deref().is_some_and(|w| w.contains("didn't answer")), "{row:?}");
        drop((browser, held_k));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (B5, @neon-reviewer's H on 6ba82d7c7) Two favourites on one host, the first's card naming the second's port:
    /// both answer, each row its own, whether the second carries the same key (the first then shows it too) or
    /// another (the first keeps its own card). A follow never takes the second's own answer.
    #[test]
    fn two_favourites_on_one_host_where_one_names_the_other_both_answer() {
        use pe_net_crypto::status::Present;
        let ((there_k, there_p), (held_k, held_p)) = (stand_in(), stand_in());
        let (there, held) = (there_k.local_addr(), held_k.local_addr());
        there_p.publish(1, present_card(8, "present", Present::Here(there.port())));
        held_p.publish(1, present_card(8, "connected", Present::Elsewhere(there.port())));
        let (browser, dir) = browsing("two", &[held, there]);
        let row = |f: &[Row], address: SocketAddr| f.iter().find(|r| r.address == address.to_string()).cloned();
        let both = |held_label: &str, held_at: SocketAddr, there_label: &str| {
            until_favourites(&browser, |f| {
                row(f, held).is_some_and(|r| r.label == held_label && r.at == Some(held_at))
                    && row(f, there).is_some_and(|r| r.label == there_label && r.at == Some(there))
            })
        };
        assert!(both("present", there, "present"), "same key: {:?}", browser.listing().favourites);
        // Another machine at the second port: each favourite shows its own card.
        there_p.publish(1, present_card(9, "someone else", Present::Here(there.port())));
        assert!(both("connected", held, "someone else"), "another key: {:?}", browser.listing().favourites);
        drop((browser, held_k, there_k));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (B5, @neon-reviewer's H on 6ba82d7c7) A broadcast's answer is a LAN domain's, even from an address a row asked
    /// for (a recent player's old address, now someone else's); a unicast query's answer is that row's.
    #[test]
    fn a_broadcast_s_answer_is_the_lan_s_even_from_an_address_a_row_asked_for() {
        let player: SocketAddr = "10.0.0.7:24642".parse().unwrap();
        let mut asked_for = BTreeMap::new();
        asked_for.insert(player, vec![Asked::Player(MemberKey([7; 32]))]);
        let broadcast = SocketAddr::new(Ipv4Addr::BROADCAST.into(), PORT);
        assert_eq!(origin_of(&asked_for, broadcast, player), Origin::Lan(player));
        assert_eq!(origin_of(&asked_for, player, player), Origin::Unicast(player));
    }

    #[test]
    fn the_broadcasts_start_with_the_limited_one_on_the_pe_port() {
        let b = broadcasts();
        assert_eq!(b[0], SocketAddr::new(Ipv4Addr::BROADCAST.into(), PORT));
        assert!(b.iter().all(|a| a.port() == PORT));
    }
}
