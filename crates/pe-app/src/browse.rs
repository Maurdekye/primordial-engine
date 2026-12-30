//! The server browser's data (M2 F1; app.md 4.4): favourites, LAN discovery and each domain's live status, for the
//! Gnomon's Sessions page. Players see "domain".
//!
//! - **Favourites** ([`Favourites`]): `favourites.toml` in the data folder beside the identity file, one
//!   `[[favourite]]` table each with its `address` (as typed: a name or an IP, with or without a port), its `label` and
//!   the `key` its card carried when it was saved (64 hex). Written whole to a temporary file and renamed, so a crash
//!   never leaves half a file. Only this subset of TOML is written or read; a line it doesn't know is skipped.
//! - **The poller** ([`Browser`]): a thread of its own, running only while the page is open
//!   ([`Browser::set_open`]): every [`ROUND`] it asks each favourite's address for its card and broadcasts the query
//!   on the LAN (the limited broadcast and each private IPv4 address's /24, on [`crate::address::PORT`]). It asks
//!   from the machine's one port and broadcasts from a socket of its own ([`crate::way`]), and takes the replies until the
//!   next round. Names are looked up on a thread of their own ([`Names`]), and a favourite whose player is connected is
//!   asked for there too. Each row says the domain's label, players, ping,
//!   whether it can be joined, and for a favourite whether its key changed.
//! - **What it can't find:** a machine on another port than 24642 is found only as a favourite; Tailscale and other
//!   VPNs carry no broadcast, so a VPN domain is added by address. IPv6 LANs are not searched in M2.
//! - **Several domains on one machine** (one endpoint; the user's ruling of 2026-12-16 on one endpoint, option "a"): a broadcast's answer is
//!   one card and the machine's other domains that answer this asker (its also-here list); the poller asks each of
//!   those by its tag, so every domain the machine has open, under its own settings, gets a row. LAN rows are keyed by
//!   the machine's key and the session's tag, never by address (@fable-reviewer's condition).
//! - **Recent players** ([`crate::recent`]): every player this machine has been in a session with. The poller asks
//!   each one's addresses too, and a row shows the domain whose card that player's machine answers with (its key the
//!   player's), or "not answering". The browser owns the store: sessions note into it, and its thread writes the file.
//! - **Where the player is present** (`crate::address`, "Present at"): a favourite's or a Recent player's card naming
//!   another session as the present one is followed with a query naming that session's tag, and if the same key
//!   answers, the row shows that card instead, while it answered within the last two rounds. A follow's answer is
//!   matched by its query's nonce, so it never takes another query's answer from the same address.
//! - **Remembered domains** ([`crate::domains`]; the user's 2026-12-19 and 12-20 rulings): [`Listing::domains`] has one
//!   [`DomainRow`] per domain id, with independent flags (saved locally, joined now, read-only, open via a friend) and
//!   every live session of it a friend's machine answered for (several are timelines; none is picked). The people of
//!   remembered domains are asked as recent players are, each key once, the most recently admitted domain's first, at
//!   most [`MAX_ASKS`] addresses a round (past that, each answering person's own address keeps its place every round,
//!   so its rows stay, and the rest take turns), and their machines' also-here domains are followed.
//!   An id is a name, not a proof (@engine-architect): a session is listed under a remembered domain only if its card
//!   is signed by one of that domain's people; any other card naming the id is an unremembered row of its own. The
//!   machine-wide ask goes to at most [`HERE_PER_WINDOW`] silent people per [`HERE_EVERY`]. No LAN-only rows.
//! - **Off the render thread:** the page reads [`Browser::listing`], a copy, and redraws only when its `version` moved.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pe_net::status::{Asker, Nonce};
use pe_net_crypto::status::StatusCard;
use pe_seams::{HostTime, MemberKey};

use crate::address::{PORT, Target, not_joinable, parse_target};
use crate::way::{Around, Asking, Way, random8};
use pe_net_crypto::status::Tag;

/// How often the poller asks again while the page is open.
pub const ROUND: Duration = Duration::from_secs(3);
/// (The Private item) A recent player whose machine answers no status query is asked by the machine-wide ask once when
/// the page opens, and again at most this often while it stays open (@fable-reviewer's Q2).
pub const HERE_EVERY: Duration = Duration::from_secs(60);
/// (Remembered domains) The most addresses of people (remembered domains' people and recent players) asked in one round;
/// past it they take turns ([`turns`]), starting again from the most recent when the page opens.
pub const MAX_ASKS: usize = 64;
/// (Remembered domains) The most machine-wide asks sent within one [`HERE_EVERY`], in turns ([`turns`]), the most recent
/// people first (@engine-architect: today's one per silent player had no cap).
pub const HERE_PER_WINDOW: usize = 8;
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
pub(crate) fn quoted(s: &str) -> String {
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
pub(crate) fn unquoted(s: &str) -> Option<String> {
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
    /// (One endpoint) Its card's session tag: what a join or a browse of this row names.
    pub tag: Option<Tag>,
    /// (The Private item) A recent player's card that came by the machine-wide ask, not a status query: its domain
    /// admits this machine ("Private (you're invited)").
    pub invited: bool,
    /// (Remembered domains) The lasting id of the world its card is a session of (`StatusCard::domain`).
    pub domain: Option<crate::domains::DomainId>,
}

/// (Remembered domains) One live session of a domain, as a friend's machine answered for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveSession {
    /// The machine that answered, whose signed card it is: for a remembered row, one of the domain's people.
    pub via: MemberKey,
    /// What its card says: its line (a timeline's own), where and by which tag to join it, players, ping, joinable,
    /// browsable, and whether it came by the machine-wide ask (Private, this machine invited).
    pub row: Row,
}

/// (Remembered domains) One domain of the Domains list: independent flags, never a category (the user's 12-20 ruling).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomainRow {
    pub id: crate::domains::DomainId,
    pub label: String,
    /// This machine was admitted to it (or it is the home): its sessions are only those its people's machines sign.
    /// `false`: a domain a friend has open that this machine was never admitted to, or a session naming a remembered
    /// id signed by someone who isn't one of its people.
    pub remembered: bool,
    /// When this machine was last admitted to it (Unix seconds).
    pub admitted_unix: Option<u64>,
    /// Its content is saved on this machine: the home, or a version of it ([`Listing::saved`]).
    pub saved_locally: bool,
    /// A session of it runs on this machine now.
    pub joined_now: bool,
    /// This machine is in a read-only temporary copy of it. Nothing supplies that state yet: always `false`.
    pub read_only: bool,
    /// Its live sessions a friend's machine answered for, one per line, joinable first.
    pub sessions: Vec<LiveSession>,
}

impl DomainRow {
    /// A friend's machine has a session of it open.
    pub fn open_via_friend(&self) -> bool {
        !self.sessions.is_empty()
    }
}

/// What the page shows. `version` moves whenever anything in it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub favourites: Vec<Row>,
    /// Each recent player, the most recently seen first ([`crate::recent`]).
    pub recent: Vec<Row>,
    pub lan: Vec<Row>,
    /// (Remembered domains) The Domains list: the remembered domains (the home among them), the most recently admitted
    /// first, then the unremembered ones friends have open, by label.
    pub domains: Vec<DomainRow>,
    /// The saved versions of domains on this machine, newest first ([`crate::home::versions`]).
    pub saved: Vec<crate::home::versions::Listed>,
    /// What is kept on this PC for a merge later beside those ([`crate::home::kept`]).
    pub logs: Vec<crate::home::kept::Listed>,
    /// One that couldn't be deleted, and why.
    pub kept: Option<(crate::home::versions::Version, String)>,
    pub version: u64,
}

/// The browser (module doc).
pub struct Browser {
    dir: PathBuf,
    favourites: Arc<Mutex<Favourites>>,
    recent: Arc<Mutex<crate::recent::Store>>,
    /// The friends list (crate::friends).
    friends: Arc<Mutex<crate::friends::Store>>,
    /// (Remembered domains) The domains this machine was admitted to, and their people (crate::domains).
    domains: Arc<Mutex<crate::domains::Store>>,
    listing: Arc<Mutex<Listing>>,
    /// Saved versions to delete, for the poller's thread: a large one takes a while.
    deletes: Arc<Mutex<Vec<crate::home::versions::Version>>>,
    /// The same of [`Listing::logs`].
    drops: Arc<Mutex<Vec<PathBuf>>>,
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
        let friends = Arc::new(Mutex::new(crate::friends::Store::load(&dir, me)));
        {
            // Players of earlier runs go by the names they had then, until this run sees them.
            let (r, f) =
                (recent.lock().unwrap_or_else(|e| e.into_inner()), friends.lock().unwrap_or_else(|e| e.into_inner()));
            let f = f.friends();
            let kept = (r.recent.list.iter().map(|p| (p.key, &p.name)))
                .chain(f.list.iter().map(|p| (p.key, &p.name)))
                .chain(f.added_me.iter().map(|p| (p.key, &p.name)));
            crate::player_name::remember(kept.filter_map(|(k, n)| Some((k, n.clone()?))));
        }
        crate::recent::install(recent.clone(), dir.clone());
        crate::friends::install(friends.clone());
        let domains = Arc::new(Mutex::new(crate::domains::Store::load(&dir, me)));
        crate::domains::install(domains.clone());
        let listing = Arc::new(Mutex::new(Listing::default()));
        let (open, stop) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (f, r, l, o, s) = (favourites.clone(), recent.clone(), listing.clone(), open.clone(), stop.clone());
        let (d, m, p) = (dir.clone(), domains.clone(), friends.clone());
        let deletes = Arc::new(Mutex::new(Vec::new()));
        let del = deletes.clone();
        let drops = Arc::new(Mutex::new(Vec::new()));
        let dr = drops.clone();
        let thread = std::thread::Builder::new().name("pe-browse".into()).spawn(move || {
            let versions = crate::home::versions::Versions::in_data(&d);
            let versions = Saved { versions, deletes: del, data: d.clone(), drops: dr };
            poll(&f, &r, &p, &m, &l, &o, &s, me, &d, &versions)
        })?;
        Ok(Browser {
            dir,
            favourites,
            recent,
            friends,
            domains,
            listing,
            deletes,
            drops,
            open,
            stop,
            thread: Some(thread),
        })
    }

    /// The page opened or closed: the poller runs only while it is open.
    pub fn set_open(&self, open: bool) {
        let was = self.open.swap(open, Ordering::AcqRel);
        if open
            && !was
            && let Some(s) = crate::standing::installed()
        {
            s.look();
        }
    }

    /// The page's copy of what the poller found.
    pub fn listing(&self) -> Listing {
        self.listing.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The recent players as kept.
    pub fn recent(&self) -> crate::recent::Recent {
        self.recent.lock().unwrap_or_else(|e| e.into_inner()).recent.clone()
    }

    /// The people Kin lists besides those in the present domain: the friends, and the others this player has been with,
    /// each with whether they are online and what they have open, if they added this player (crate::standing).
    /// `Err`: why the friends list couldn't be read.
    pub fn kin(&self) -> (crate::friends::Kin, Result<(), String>) {
        let recent = self.recent();
        let (mut kin, read) = {
            let f = self.friends.lock().unwrap_or_else(|e| e.into_inner());
            (f.friends().kin(&recent), f.unreadable().map_or(Ok(()), |e| Err(e.into())))
        };
        let online = crate::standing::installed().map(|s| s.online()).unwrap_or_default();
        for p in kin.friends.iter_mut().chain(&mut kin.recent) {
            p.online = online.get(&p.key).cloned();
        }
        (kin, read)
    }

    /// Add a player as a friend, at once and one way (crate::friends); written before it counts. `Err`: why not, for the
    /// page. This and the next four wait for the disk (some ms): not for a frame's thread.
    pub fn add_friend(&self, key: MemberKey) -> Result<(), String> {
        let recent = self.recent();
        crate::friends::add(&self.friends, key, recent.list.iter().find(|p| p.key == key))
    }

    /// Take a friend off the list: the grant ends.
    pub fn remove_friend(&self, key: MemberKey) -> Result<(), String> {
        crate::friends::remove(&self.friends, key)
    }

    /// This player's own name for a friend; an empty one takes it off.
    pub fn name_friend(&self, key: MemberKey, name: &str) -> Result<(), String> {
        crate::friends::own_name(&self.friends, key, name)
    }

    /// Make a friend this player's confidant, or no longer one.
    pub fn confide(&self, key: MemberKey, on: bool) -> Result<(), String> {
        crate::friends::confide(&self.friends, key, on)
    }

    /// Hide the line that says `key` added this player.
    pub fn hide_added(&self, key: MemberKey) -> Result<(), String> {
        crate::friends::hide(&self.friends, key)
    }

    /// (Remembered domains) The remembered domains as kept.
    pub fn domains(&self) -> crate::domains::Domains {
        self.domains.lock().unwrap_or_else(|e| e.into_inner()).domains.clone()
    }

    /// (Remembered domains) Forget a remembered domain (the Domains list's Forget); written by the poller's thread.
    pub fn forget_domain(&self, id: &crate::domains::DomainId) {
        self.domains.lock().unwrap_or_else(|e| e.into_inner()).forget(id);
    }

    /// Delete a saved version for good, on the poller's thread. The listing says so if it can't be ([`Listing::kept`]).
    pub fn delete_saved(&self, v: crate::home::versions::Version) {
        self.deletes.lock().unwrap_or_else(|e| e.into_inner()).push(v);
    }

    /// Delete a log that is kept for a merge, on the poller's thread.
    pub fn delete_log(&self, dir: PathBuf) {
        self.drops.lock().unwrap_or_else(|e| e.into_inner()).push(dir);
    }

    /// Recheck the visit before forgetting it. A new admission can reach
    /// the store before the next listing is published.
    pub(crate) fn forget_offline_visit(&self, id: crate::domains::DomainId, visit: u64) -> bool {
        let offline = self.listing.lock().unwrap_or_else(|e| e.into_inner()).domains.iter().any(|d| {
            d.id == id
                && d.remembered
                && d.admitted_unix == Some(visit)
                && !d.saved_locally
                && !d.joined_now
                && d.sessions.is_empty()
        });
        if !offline || crate::domains::joined_now().contains(&id) {
            return false;
        }
        self.domains.lock().unwrap_or_else(|e| e.into_inner()).forget_visit(id, visit)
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
        crate::friends::uninstall_if(&self.friends);
        crate::domains::uninstall_if(&self.domains);
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        crate::recent::save_if_changed(&self.recent, &self.dir);
        crate::friends::save_if_changed(&self.friends);
        crate::domains::save_if_changed(&self.domains, &self.dir);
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
    row.tag = Some(card.tag);
    row.domain = card.domain;
}

/// The saved versions, for the poller.
struct Saved {
    versions: crate::home::versions::Versions,
    deletes: Arc<Mutex<Vec<crate::home::versions::Version>>>,
    data: PathBuf,
    drops: Arc<Mutex<Vec<PathBuf>>>,
}

impl Saved {
    /// Deletes what was asked for, and brings `listing` to what is there.
    fn look(&self, listing: &Mutex<Listing>) {
        let mut kept = None;
        for v in std::mem::take(&mut *self.deletes.lock().unwrap_or_else(|e| e.into_inner())) {
            kept = Some(self.versions.delete(&v).err().map(|e| (v, e.to_string())));
        }
        for dir in std::mem::take(&mut *self.drops.lock().unwrap_or_else(|e| e.into_inner())) {
            crate::home::kept::delete(&self.data, &dir);
        }
        let (list, logs) = (self.versions.list(), crate::home::kept::list(&self.data));
        let mut l = listing.lock().unwrap_or_else(|e| e.into_inner());
        let kept = kept.unwrap_or_else(|| l.kept.clone());
        // A folder that can't be read just now says nothing of what is in it.
        let list = list.unwrap_or_else(|_| l.saved.clone());
        if l.saved != list || l.kept != kept || l.logs != logs {
            (l.saved, l.kept, l.logs) = (list, kept, logs);
            l.version += 1;
        }
    }
}

/// The poller's thread (module doc).
#[allow(clippy::too_many_arguments)]
fn poll(
    favourites: &Mutex<Favourites>,
    recent: &Mutex<crate::recent::Store>,
    friends: &Mutex<crate::friends::Store>,
    domains: &Mutex<crate::domains::Store>,
    listing: &Mutex<Listing>,
    open: &AtomicBool,
    stop: &AtomicBool,
    me: Option<MemberKey>,
    dir: &Path,
    versions: &Saved,
) {
    if let Err(e) = versions.versions.tidy() {
        crate::err!("versions: what a crash left couldn't be removed: {e}");
    }
    // Where the queries leave from, and the broadcasts, while the page is open.
    let mut asking: Option<Asking> = None;
    let mut around: Option<Around> = None;
    let mut names = Names::new(Target::lookup);
    let mut said_why = false;
    let start = Instant::now();
    let host_at =
        |t: Instant| HostTime(i64::try_from(t.saturating_duration_since(start).as_nanos()).unwrap_or(i64::MAX));
    let host = || host_at(Instant::now());
    let mut asker = Asker::new(ROUND, 256);
    // LAN domains by their machine's key and their session's tag (never by address), with when they last answered.
    let mut lan: BTreeMap<(MemberKey, Tag), (Row, Instant)> = BTreeMap::new();
    // Favourites' latest answers by their address text, with the round they came in.
    let mut fav: BTreeMap<String, (Row, u64)> = BTreeMap::new();
    // Recent players' latest answers, by player, with the round they came in.
    let mut heard: BTreeMap<MemberKey, (Row, u64)> = BTreeMap::new();
    // (The Private item) Recent players' cards by the machine-wide ask, when each was last asked, and the answers
    // coming back from the asks' own threads (an ask takes seconds).
    let mut invited: BTreeMap<MemberKey, Row> = BTreeMap::new();
    let mut asked_here: BTreeMap<MemberKey, Instant> = BTreeMap::new();
    let (here_tx, here_rx) =
        std::sync::mpsc::channel::<(MemberKey, SocketAddr, Result<crate::address::Found, String>)>();
    let mut was_open = false;
    let mut round = 0u64;
    // Whom each unicast query asked for: favourites by their address text, recent players by key (one address may be
    // both, and is asked once).
    let mut asked_for: BTreeMap<SocketAddr, Vec<Asked>> = BTreeMap::new();
    // (B5) Each follow query by its nonce: whose rows its answer is for, and the key it must carry (by nonce, so a
    // follow never takes another query's answer from the same address, @neon-reviewer's H on 6ba82d7c7).
    // Kept for the round after the one it was sent in, as the asker's own wait is (@neon-reviewer's Low on d17c3953e).
    // A follow is for a row's present domain (`Follow`), or for one of a LAN machine's also-here domains (`Also`).
    let mut follows: BTreeMap<Nonce, (Origin, MemberKey, u64, Follow)> = BTreeMap::new();
    // (Remembered domains) Every card a person's machine answered with (directly, by a follow, or for one of its
    // also-here domains), by key and tag, with the round it came in; the address each person last answered at, and
    // when; the round each person's address was last asked in since the page opened; and when each machine-wide ask in
    // the last HERE_EVERY went.
    let mut live: BTreeMap<(MemberKey, Tag), (Row, u64)> = BTreeMap::new();
    let mut answers_at: BTreeMap<MemberKey, (SocketAddr, u64)> = BTreeMap::new();
    let mut asked_in: BTreeMap<(SocketAddr, MemberKey), u64> = BTreeMap::new();
    let mut here_sent: Vec<Instant> = Vec::new();
    while !stop.load(Ordering::Acquire) {
        crate::recent::save_if_changed(recent, dir);
        crate::friends::save_if_changed(friends);
        crate::domains::save_if_changed(domains, dir);
        if !open.load(Ordering::Acquire) {
            (was_open, asking, around) = (false, None, None);
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        // (The Private item) A page just opened asks each recent player again.
        if !was_open {
            asked_here.clear();
            asked_in.clear();
            was_open = true;
        }
        // What is on this PC needs no network.
        versions.look(listing);
        // From the machine's one port as soon as there is one, and never from one that is being given up.
        let way = Way::run();
        let any: SocketAddr = (Ipv4Addr::UNSPECIFIED, 0).into();
        if asking.as_ref().is_some_and(|a| a.over() || (!a.is_port() && way.has_port(any))) {
            asking = None;
        }
        if asking.is_none() {
            match way.asking(any, ROUND, 256) {
                Ok(a) => asking = Some(a),
                Err(e) => {
                    if !std::mem::replace(&mut said_why, true) {
                        crate::err!("browse: the Sessions page's socket didn't open ({e}); the page lists nothing");
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }
        if around.is_none() {
            match Around::new(256) {
                Ok(a) => around = Some(a),
                Err(e) if !std::mem::replace(&mut said_why, true) => {
                    crate::err!(
                        "browse: the socket to look around the network with didn't open ({e}); it lists nobody"
                    );
                }
                Err(_) => {}
            }
        }
        let Some(out) = asking.as_mut() else { continue };
        round += 1;
        let saved = favourites.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let players = recent.lock().unwrap_or_else(|e| e.into_inner()).recent.list.clone();
        let remembered = domains.lock().unwrap_or_else(|e| e.into_inner()).domains.clone();
        let (joined, home) = (crate::domains::joined_now(), home_domain(dir));
        let kept_here: BTreeSet<crate::domains::DomainId> =
            listing.lock().unwrap_or_else(|e| e.into_inner()).saved.iter().map(|v| v.version.domain).collect();
        // The Domains list from the live cards (those of this round and the last) and the machine-wide ask's.
        let rows = |live: &BTreeMap<(MemberKey, Tag), (Row, u64)>, invited: &BTreeMap<MemberKey, Row>| {
            let now: Vec<(MemberKey, Row)> = (live.iter())
                .filter(|(_, (_, r))| round.saturating_sub(*r) < 2)
                .map(|((k, _), (row, _))| (*k, row.clone()))
                .chain(invited.iter().map(|(k, r)| (*k, r.clone())))
                .collect();
            let mut rows = domain_rows(&remembered, &now, &joined, home.clone());
            rows.iter_mut().for_each(|r| r.saved_locally |= kept_here.contains(&r.id));
            rows
        };
        asked_for.clear();
        follows.retain(|_, (_, _, sent, _)| round.saturating_sub(*sent) < 2);
        live.retain(|_, (_, r)| round.saturating_sub(*r) < 2);
        // (Remembered domains) The people asked: remembered domains' people, the most recent domain's first, then the
        // recent players, each key once; at most MAX_ASKS of their addresses this round, in turns.
        let links = way.links();
        let people = people_to_ask(&remembered, &players, &links, me);
        let addrs: Vec<(SocketAddr, MemberKey)> =
            people.iter().flat_map(|(k, a)| a.iter().map(move |x| (*x, *k))).collect();
        let answering =
            |(a, k): &(SocketAddr, MemberKey)| answers_at.get(k).is_some_and(|(x, r)| x == a && round - r <= 2);
        let this_round = turns(&addrs, MAX_ASKS, answering, |x| asked_in.get(x).copied());
        asked_in.retain(|x, _| addrs.contains(x));
        asked_in.extend(this_round.iter().map(|x| (*x, round)));
        names.look(&saved);
        let wanted = favourites_to_ask(&saved, &names, &links)
            .into_iter()
            .chain(this_round.into_iter().map(|(a, k)| (a, Asked::Player(k))));
        for (a, who) in wanted {
            ask_at(a, who, &mut asked_for, &mut asker, out, host());
        }
        if let Some(around) = &around {
            for b in broadcasts() {
                around.send(&asker.ask(host(), b, random8(), true), b);
            }
        }
        // (The Private item) The machine-wide ask's answers, then new asks: a recent player that answered no status
        // query for two rounds, once when the page opened and at most every HERE_EVERY after. Never for the LAN.
        while let Ok((key, at, found)) = here_rx.try_recv() {
            match found {
                Ok(f) => {
                    let mut row = Row { address: at.to_string(), player: Some(key), invited: true, ..Row::empty() };
                    fill(&mut row, &f.card, at, f.rtt, crate::net::unix_now());
                    invited.insert(key, row);
                }
                Err(_) => {
                    invited.remove(&key);
                }
            }
        }
        if crate::browsing::installed().is_some() {
            // (Remembered domains) At most HERE_PER_WINDOW asks within one HERE_EVERY, in turns: a person whose Private
            // domain is listed keeps being asked, so the row goes when it closes.
            here_sent.retain(|t| t.elapsed() < HERE_EVERY);
            let due = |k: &MemberKey| {
                heard.get(k).is_none_or(|(_, r)| round.saturating_sub(*r) >= 2)
                    && asked_here.get(k).is_none_or(|at| at.elapsed() >= HERE_EVERY)
            };
            let due: Vec<MemberKey> = people.iter().map(|(k, _)| *k).filter(due).collect();
            let budget = HERE_PER_WINDOW.saturating_sub(here_sent.len());
            for key in turns(&due, budget, |k| invited.contains_key(k), |k| asked_here.get(k).copied()) {
                let Some(&at) = people.iter().find(|(k, _)| *k == key).and_then(|(_, a)| a.first()) else { continue };
                asked_here.insert(key, Instant::now());
                here_sent.push(Instant::now());
                let tx = here_tx.clone();
                let _ = std::thread::Builder::new().name("pe-browse-here".into()).spawn(move || {
                    let _ = tx.send((key, at, crate::address::here_card(at, key, None)));
                });
            }
        }
        let until = Instant::now() + ROUND;
        while Instant::now() < until && !stop.load(Ordering::Acquire) && !out.over() {
            // A name found just now is asked for in this round.
            while let Some((address, at)) = names.news() {
                if saved.list.iter().any(|f| f.address == address) {
                    ask_at(at, Asked::Favourite(address), &mut asked_for, &mut asker, out, host());
                }
            }
            // The local network's answers wait behind this machine's own: anybody there can send many.
            let left = until.saturating_duration_since(Instant::now());
            let next = out.recv_timeout(Duration::ZERO).or_else(|| around.as_ref()?.try_recv());
            let wait = left.clamp(Duration::from_millis(1), Duration::from_millis(20));
            let Some(d) = next.or_else(|| out.recv_timeout(wait)) else { continue };
            let from = d.from;
            let nonce = pe_net::status::decode_reply(&d.data).map(|(n, _, _)| n);
            let answer = asker.answer(host_at(d.at), from, &d.data);
            let Some(answer) = answer else { continue };
            let Ok(card) = StatusCard::verify(&answer.card) else { continue };
            let now_unix = crate::net::unix_now();
            let key = MemberKey(card.key);
            // `origin`: whose rows this answer is for; `follow`: a follow's answer, and which kind.
            let (origin, follow) = match nonce.and_then(|n| follows.remove(&n)) {
                Some((o, k, _, f)) if k == key => (o, Some(f)),
                // Another key answering a follow: the card asked first stands.
                Some(_) => continue,
                None => (origin_of(&asked_for, answer.asked, from), None),
            };
            let mut ask_tag = |tag: Tag, kind: Follow| {
                let n = random8();
                let q = asker.ask_for(host(), origin.addr(), n, false, Some(tag));
                out.send(n, &q, origin.addr());
                follows.insert(n, (origin, key, round, kind));
            };
            let at = origin.addr();
            match origin {
                Origin::Unicast(asked) => {
                    // A card naming another session as the present one: that one is asked for by its tag, and a row
                    // showing it keeps it while it answered within two rounds (module doc).
                    let named = if follow.is_some() { None } else { card.present };
                    if let Some(t) = named {
                        ask_tag(t, Follow::Present);
                    }
                    // (Remembered domains) A person's own machine: its card is live, and its other domains that answer
                    // this machine (its also-here list) are asked for by their tags. An also-here answer is live only:
                    // the person's own row keeps the card it answered with. A follow's answer may come in the round after,
                    // which needn't ask this address again: the person is known by where it last answered, too.
                    let person = answers_at.get(&key).is_some_and(|(x, r)| *x == asked && round - r < 2)
                        || (asked_for.get(&asked).into_iter().flatten())
                            .any(|w| matches!(w, Asked::Player(k) if *k == key));
                    if person {
                        let mut row = Row { address: at.to_string(), player: Some(key), ..Row::empty() };
                        fill(&mut row, &card, at, answer.rtt, now_unix);
                        live.insert((key, card.tag), (row, round));
                        if follow.is_none() {
                            answers_at.insert(key, (asked, round));
                            for t in answer.also.iter().copied().filter(|t| Some(*t) != named) {
                                ask_tag(t, Follow::Also);
                            }
                        }
                    }
                    if follow == Some(Follow::Also) {
                        publish(
                            listing,
                            &saved,
                            &fav,
                            &players,
                            &heard,
                            &invited,
                            &mut lan,
                            round,
                            rows(&live, &invited),
                        );
                        continue;
                    }
                    let keeps = |r: Option<&(Row, u64)>| {
                        named
                            .is_some_and(|t| r.is_some_and(|(r, rd)| r.tag == Some(t) && round.saturating_sub(*rd) < 2))
                    };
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
                            // Where its player is connected stands in while nobody answers at its own address.
                            Asked::Linked(address, k) if *k == key => {
                                let row = fav.get(address);
                                if keeps(row) || row.is_some_and(|r| answers_itself(r, at, round)) {
                                    continue;
                                }
                                let mut row = Row { address: address.clone(), favourite: true, ..Row::empty() };
                                fill(&mut row, &card, at, answer.rtt, now_unix);
                                fav.insert(address.clone(), (row, round));
                            }
                            Asked::Linked(..) => {}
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
                // Each domain of a LAN machine is a row of its own, by key and tag; a broadcast's answer asks for the
                // machine's other domains on its also-here list.
                Origin::Lan(_) if me != Some(key) => {
                    if follow.is_none() {
                        for t in answer.also.iter().copied() {
                            ask_tag(t, Follow::Also);
                        }
                    }
                    let id = (key, card.tag);
                    if lan.len() < MAX_LAN || lan.contains_key(&id) {
                        let mut row = Row { address: at.to_string(), ..Row::empty() };
                        fill(&mut row, &card, at, answer.rtt, now_unix);
                        lan.insert(id, (row, Instant::now()));
                    }
                }
                Origin::Lan(_) => {}
            }
            publish(listing, &saved, &fav, &players, &heard, &invited, &mut lan, round, rows(&live, &invited));
        }
        publish(listing, &saved, &fav, &players, &heard, &invited, &mut lan, round, rows(&live, &invited));
    }
}

/// What a tagged follow-up query is for: a row's present domain, or a LAN machine's other domain (its also-here list).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Follow {
    Present,
    Also,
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

/// Whether a favourite's `row` is from an address other than `linked`, where its player is connected, and still counts.
fn answers_itself((row, r): &(Row, u64), linked: SocketAddr, round: u64) -> bool {
    row.at != Some(linked) && round.saturating_sub(*r) < 2
}

/// Where the favourites are asked for: at their own addresses, as far as their names are known, and where their players
/// have a standing connection (`links`).
fn favourites_to_ask(saved: &Favourites, names: &Names, links: &[(MemberKey, SocketAddr)]) -> Vec<(SocketAddr, Asked)> {
    let mut out = Vec::new();
    for f in &saved.list {
        let own = names.of(&f.address);
        out.extend(own.map(|a| (a, Asked::Favourite(f.address.clone()))));
        if let Some(k) = f.key
            && let Some((_, at)) = links.iter().find(|(x, at)| *x == k && Some(*at) != own)
        {
            out.push((*at, Asked::Linked(f.address.clone(), k)));
        }
    }
    out
}

/// Asks `a` on behalf of `who`, once a round however many want to know.
fn ask_at(
    a: SocketAddr,
    who: Asked,
    asked_for: &mut BTreeMap<SocketAddr, Vec<Asked>>,
    asker: &mut Asker,
    out: &mut Asking,
    now: HostTime,
) {
    let asks = asked_for.entry(a).or_default();
    if asks.is_empty() {
        let n = random8();
        out.send(n, &asker.ask(now, a, n, false), a);
    }
    asks.push(who);
}

/// The favourites' names, looked up on a thread of their own: a lookup can take seconds, and whoever waits for one while
/// holding the machine's one port keeps the next session from opening it again.
struct Names {
    find: fn(&Target) -> Result<SocketAddr, String>,
    /// Where each was found, by the favourite's address as saved.
    at: BTreeMap<String, SocketAddr>,
    /// The look under way: each name's answer as it comes.
    coming: Option<std::sync::mpsc::Receiver<(String, Option<SocketAddr>)>>,
}

impl Names {
    fn new(find: fn(&Target) -> Result<SocketAddr, String>) -> Names {
        Names { find, at: BTreeMap::new(), coming: None }
    }

    /// Looks every name of `saved` up again, unless the last look is still under way.
    fn look(&mut self, saved: &Favourites) {
        self.at.retain(|n, _| saved.list.iter().any(|f| f.address == *n));
        if self.coming.is_some() {
            return;
        }
        let named = |f: &Favourite| match parse_target(&f.address) {
            Ok(t @ Target::Name(_)) => Some((f.address.clone(), t)),
            _ => None,
        };
        let names: Vec<(String, Target)> = saved.list.iter().filter_map(named).collect();
        if names.is_empty() {
            return;
        }
        let ((tx, rx), find) = (std::sync::mpsc::channel(), self.find);
        let look = move || {
            for (address, t) in names {
                if tx.send((address, find(&t).ok())).is_err() {
                    return;
                }
            }
        };
        if std::thread::Builder::new().name("pe-browse-names".into()).spawn(look).is_ok() {
            self.coming = Some(rx);
        }
    }

    /// The next name that was found where it wasn't known to be; never waits.
    fn news(&mut self) -> Option<(String, SocketAddr)> {
        use std::sync::mpsc::TryRecvError;
        loop {
            match self.coming.as_ref()?.try_recv() {
                Ok((address, Some(at))) => {
                    if self.at.insert(address.clone(), at) != Some(at) {
                        return Some((address, at));
                    }
                }
                Ok((address, None)) => {
                    self.at.remove(&address);
                }
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.coming = None;
                    return None;
                }
            }
        }
    }

    /// Where a favourite's own address is: a name's as last found.
    fn of(&self, address: &str) -> Option<SocketAddr> {
        match parse_target(address).ok()? {
            Target::Name(_) => self.at.get(address).copied(),
            Target::At(a) | Target::Session(a, _) => Some(a),
        }
    }
}

/// Whom a unicast query asked for.
enum Asked {
    /// A favourite, by its address as saved.
    Favourite(String),
    /// A favourite, by its address as saved, where its player (the saved key) has a standing connection.
    Linked(String, MemberKey),
    /// A recent player, by key: only its own machine's card answers for it.
    Player(MemberKey),
}

impl Row {
    /// Its card is of a domain that takes no joins and may be browsed (`crate::address`: such a card counts no players
    /// and no room for any): nobody may join it, so it is no domain a friend has open for this player.
    pub fn browse_only(&self) -> bool {
        self.browsable && self.players == Some((0, 0))
    }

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
            tag: None,
            invited: false,
            domain: None,
        }
    }
}

/// What a recent player's row says without an answer in the last two rounds.
pub const NOT_ANSWERING: &str = "not answering";

/// A recent player's row: its latest answer if it came within the last two rounds, else [`NOT_ANSWERING`] (offline,
/// or in a domain that takes no joins, which answers nobody).
fn recent_row(p: &crate::recent::Player, answer: Option<&(Row, u64)>, invited: Option<&Row>, round: u64) -> Row {
    match answer.filter(|(_, r)| round.saturating_sub(*r) < 2) {
        Some((row, _)) => row.clone(),
        // (The Private item) No status answer, but the machine-wide ask found a domain that admits this machine.
        None if let Some(row) = invited => row.clone(),
        None => Row {
            address: p.known().first().map(SocketAddr::to_string).unwrap_or_default(),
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
    invited: &BTreeMap<MemberKey, Row>,
    lan: &mut BTreeMap<(MemberKey, Tag), (Row, Instant)>,
    round: u64,
    domains: Vec<DomainRow>,
) {
    lan.retain(|_, (_, at)| at.elapsed() < LAN_GONE);
    let favourites: Vec<Row> = saved.list.iter().map(|f| favourite_row(f, fav.get(&f.address), round)).collect();
    let recent: Vec<Row> =
        players.iter().map(|p| recent_row(p, heard.get(&p.key), invited.get(&p.key), round)).collect();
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
    if l.favourites != favourites || l.recent != recent || l.lan != lan_rows || l.domains != domains {
        l.favourites = favourites;
        l.recent = recent;
        l.lan = lan_rows;
        l.domains = domains;
        l.version += 1;
    }
}

/// (Remembered domains) Whose machines are asked, in order: the remembered domains' people, the most recently admitted
/// domain's first, then the recent players, then whoever else has a standing connection (`links`); each key once (never
/// this machine's), with every address known for it, the first being where that connection says they are.
fn people_to_ask(
    domains: &crate::domains::Domains,
    players: &[crate::recent::Player],
    links: &[(MemberKey, SocketAddr)],
    me: Option<MemberKey>,
) -> Vec<(MemberKey, Vec<SocketAddr>)> {
    let mut out: Vec<(MemberKey, Vec<SocketAddr>)> = Vec::new();
    let people = domains.list.iter().flat_map(|d| d.people.iter().map(|p| (p.key, p.known())));
    for (k, addrs) in people.chain(players.iter().map(|p| (p.key, p.known()))) {
        if me == Some(k) {
            continue;
        }
        match out.iter_mut().find(|(x, _)| *x == k) {
            Some((_, a)) => a.extend(addrs.iter().filter(|x| !a.contains(x)).copied().collect::<Vec<_>>()),
            None => out.push((k, addrs)),
        }
    }
    for (k, at) in links.iter().filter(|(k, _)| me != Some(*k)) {
        match out.iter_mut().find(|(x, _)| x == k) {
            Some((_, a)) => {
                a.retain(|x| x != at);
                a.insert(0, *at);
            }
            None => out.push((*k, vec![*at])),
        }
    }
    out
}

/// Whose turn it is: at most `most` of `all` (all of them, in order, when there are no more). The `kept` ones go first,
/// for at most three quarters of the places, so the rest always move on; then whoever was asked longest ago (`last`;
/// never asked first), in `all`'s order.
fn turns<T: Copy, L: Ord>(all: &[T], most: usize, kept: impl Fn(&T) -> bool, last: impl Fn(&T) -> Option<L>) -> Vec<T> {
    if all.len() <= most {
        return all.to_vec();
    }
    let (mut out, mut rest): (Vec<T>, Vec<T>) = all.iter().copied().partition(|x| kept(x));
    out.sort_by_key(&last);
    rest.extend(out.split_off(out.len().min(most * 3 / 4)));
    rest.sort_by_key(&last);
    rest.truncate(most - out.len());
    out.extend(rest);
    out
}

/// (Remembered domains) The home's lasting id and label, from its `domain.toml` in the data folder `dir`, if it has an
/// id yet (read only: the home's own load makes one).
fn home_domain(dir: &Path) -> Option<(crate::domains::DomainId, String)> {
    let path = crate::home::DIR.iter().fold(dir.to_path_buf(), |p, d| p.join(d)).join(crate::home::SETTINGS);
    let s = crate::home::Settings::decode(&std::fs::read_to_string(path).ok()?);
    s.domain.map(|d| (d, s.label))
}

/// (Remembered domains) The Domains list (module doc): each remembered domain (the home among them, first if never
/// admitted), with every live session one of its people's machines signed, one per line; then a row per other id the
/// live cards name (a friend's domain never admitted to, or a session of a remembered id that none of its people
/// signed a card for), by label. A card naming no id (an older build's) isn't listed, nor is one of a domain that can
/// only be browsed ([`Row::browse_only`]): that is the Browse button's, on the row of the player it came from.
fn domain_rows(
    remembered: &crate::domains::Domains,
    live: &[(MemberKey, Row)],
    joined: &BTreeSet<crate::domains::DomainId>,
    home: Option<(crate::domains::DomainId, String)>,
) -> Vec<DomainRow> {
    let home_id = home.as_ref().map(|(id, _)| *id);
    let row = |id, label: &str, remembered: bool, admitted_unix| DomainRow {
        id,
        label: label.to_owned(),
        remembered,
        admitted_unix,
        saved_locally: remembered && home_id == Some(id),
        joined_now: remembered && joined.contains(&id),
        read_only: false,
        sessions: Vec::new(),
    };
    let mut rows: Vec<DomainRow> =
        remembered.list.iter().map(|d| row(d.id, &d.label, true, Some(d.admitted_unix))).collect();
    if let Some((id, label)) = &home
        && remembered.get(id).is_none()
    {
        rows.insert(0, row(*id, label, true, None));
    }
    let mut others: Vec<DomainRow> = Vec::new();
    for (via, r) in live {
        // Only what this player may join, now or once there is room (the user, 2026-12-22: "if theyre set to public").
        if r.browse_only() {
            continue;
        }
        let Some(id) = r.domain else { continue };
        let session = LiveSession { via: *via, row: r.clone() };
        let target = if remembered.vouches(&id, *via) {
            rows.iter_mut().find(|d| d.id == id)
        } else {
            if !others.iter().any(|d| d.id == id) {
                others.push(row(id, &r.label, false, None));
            }
            others.iter_mut().find(|d| d.id == id)
        };
        let Some(d) = target else { continue };
        // One session per line (a timeline's own): the joinable answer, else the lower ping, stands.
        let rank = |r: &Row| (r.not_joinable.is_some(), r.ping_ms.unwrap_or(u32::MAX));
        let better = |a: &Row, b: &Row| rank(a) < rank(b);
        match d.sessions.iter_mut().find(|s| s.row.line == r.line) {
            Some(s) if better(r, &s.row) => *s = session,
            Some(_) => {}
            None => d.sessions.push(session),
        }
    }
    // One session, one row (@engine-architect's Medium 2): a card nobody of the domain signed adds nothing when one of
    // its people signed one for the same session (a member who came while this machine was away, or past the people
    // kept). After every card is placed, so their order doesn't matter.
    for o in &mut others {
        let Some(d) = rows.iter().find(|d| d.id == o.id) else { continue };
        o.sessions.retain(|s| s.row.line.is_none() || !d.sessions.iter().any(|x| x.row.line == s.row.line));
    }
    others.retain(|o| !o.sessions.is_empty());
    others.sort_by(|a, b| (&a.label, a.id).cmp(&(&b.label, b.id)));
    for d in rows.iter_mut().chain(others.iter_mut()) {
        d.sessions.sort_by(|a, b| {
            (a.row.not_joinable.is_some(), a.row.line).cmp(&(b.row.not_joinable.is_some(), b.row.line))
        });
    }
    rows.extend(others);
    rows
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
            tag: None,
            invited: false,
            domain: None,
        };
        let r = favourite_row(&f, Some(&(answered.clone(), 4)), 5);
        assert!(r.key_changed);
        assert!(r.not_joinable.is_some());
        assert_eq!(favourite_row(&f, Some(&(answered, 3)), 5).not_joinable.as_deref(), Some("no answer"));
    }

    /// A recent player's row (U3 a, 11-30): its own machine's latest answer within two rounds, else (the Private item)
    /// the card the machine-wide ask found, else "not answering", at its first address, still naming the player.
    #[test]
    fn a_recent_player_with_no_answer_for_two_rounds_is_not_answering() {
        let at: SocketAddr = "10.0.0.7:24642".parse().unwrap();
        let p =
            crate::recent::Player { key: MemberKey([7; 32]), name: None, addrs: vec![at], reached: None, seen_unix: 1 };
        let quiet = recent_row(&p, None, None, 5);
        assert_eq!(
            (quiet.player, quiet.address.as_str(), quiet.not_joinable.as_deref()),
            (Some(p.key), "10.0.0.7:24642", Some(NOT_ANSWERING))
        );
        let answered = Row { label: "Sam's domain".into(), at: Some(at), player: Some(p.key), ..Row::empty() };
        assert_eq!(recent_row(&p, Some(&(answered.clone(), 4)), None, 5), answered);
        assert_eq!(recent_row(&p, Some(&(answered.clone(), 3)), None, 5).not_joinable.as_deref(), Some(NOT_ANSWERING));
        let private = Row { label: "Sam's home".into(), invited: true, ..answered.clone() };
        assert_eq!(recent_row(&p, Some(&(answered.clone(), 3)), Some(&private), 5), private, "the ask's card");
        assert_eq!(recent_row(&p, Some(&(answered.clone(), 4)), Some(&private), 5), answered, "a status answer first");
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
            tag: None,
            invited: false,
            domain: None,
        };
        assert!(favourite_row(&saved, Some(&(answered_b, 1)), 1).key_changed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A card signed by machine `seed`, labelled `label`, of the session with `tag`, naming `present` as where its
    /// player is.
    fn present_card(
        seed: u8,
        label: &str,
        tag: Tag,
        present: Option<Tag>,
    ) -> Option<(Vec<u8>, pe_net_crypto::status::Visibility)> {
        use pe_net_crypto::identity::Identity;
        use pe_net_crypto::status::Visibility as CardVisibility;
        let id = Identity::from_seed(&[seed; 32]);
        let c = StatusCard {
            tag,
            key: id.public(),
            issued_unix_s: crate::net::unix_now(),
            ticket: [seed; 8],
            ticket_expiry_unix_s: crate::net::unix_now() + 120,
            pin: None,
            visibility: CardVisibility::Lan,
            players: 1,
            max_players: 8,
            not_joinable: None,
            // This build's, so a join of it can be resolved.
            build: String::from_utf8_lossy(crate::net::build_id())
                .chars()
                .take(pe_net_crypto::status::MAX_BUILD)
                .collect(),
            label: label.into(),
            admins: vec![],
            present,
            line: None,
            browsable: false,
            private: false,
            domain: None,
        };
        Some((c.sign(&id).unwrap(), CardVisibility::Lan))
    }

    /// (One endpoint) A machine on loopback with two sessions on its one socket: the mux answers status queries with
    /// the cards set on its sessions (no Core needed), the first registered answering a tagless query.
    fn machine() -> (pe_net::mux::Mux, pe_net::mux::MuxSession, pe_net::mux::MuxSession) {
        let mux = pe_net::mux::Mux::bind(SocketAddr::from(([127, 0, 0, 1], 0)), pe_net_crypto::random::os()).unwrap();
        let (connected, present) = (mux.register(4), mux.register(4));
        (mux, connected, present)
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

    /// (One endpoint) A favourite whose card names another session of its machine as the present one shows that
    /// session's card, asked by its tag at the same address, while the same key answers for it; else the card it was
    /// answered with. Another key answering for the tag doesn't take the row.
    #[test]
    fn a_favourite_follows_its_player_to_the_present_domain_by_its_tag() {
        let (mux, connected, present) = machine();
        let at = mux.local_addr().unwrap();
        let (c, p) = (connected.tag(), present.tag());
        assert!(present.set_card(present_card(6, "present", p, None)));
        assert!(connected.set_card(present_card(6, "connected", c, Some(p))));
        // A tagless query gets the first registered (no default set): the connected one, naming the present one.
        let (browser, dir) = browsing("follow", &[at]);
        let shows = |label: &str| until_favourites(&browser, |f| f.first().is_some_and(|r| r.label == label));
        assert!(shows("present"), "{:?}", browser.listing().favourites);
        let row = browser.listing().favourites[0].clone();
        assert_eq!((row.address, row.at, row.tag), (at.to_string(), Some(at), Some(p)), "its address, the present tag");
        // The present session stops answering: after two rounds the favourite shows the card it was answered with.
        assert!(present.set_card(None));
        assert!(shows("connected"), "{:?}", browser.listing().favourites);
        // Another key answers for the present tag: the card it was answered with stands.
        assert!(present.set_card(present_card(9, "someone else", p, None)));
        std::thread::sleep(2 * ROUND);
        assert_eq!(browser.listing().favourites[0].label, "connected");
        drop((browser, connected, present));
        assert!(mux.stop());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (One endpoint) A join asked of a LAN row's session (`Target::Session`) takes that session's card, asked by its
    /// tag, and never follows it to where the player is; a join asked of the address follows the player there.
    #[test]
    fn a_join_of_a_row_s_session_takes_its_card_and_never_follows_it() {
        let (mux, connected, present) = machine();
        let at = mux.local_addr().unwrap();
        let (c, p) = (connected.tag(), present.tag());
        assert!(present.set_card(present_card(7, "present", p, None)));
        assert!(connected.set_card(present_card(7, "connected", c, Some(p))));
        let (invite, found) = crate::address::resolve(at, None).expect("a join asked of the address");
        assert_eq!((invite.tag, found.card.label.as_str()), (p, "present"), "followed to the player");
        let target = crate::address::Target::session(at, Some(c));
        let (invite, found) =
            crate::address::resolve_in(target.lookup().unwrap(), None, target.tag()).expect("a join of the row");
        assert_eq!((invite.tag, invite.addrs, found.card.label.as_str()), (c, vec![at], "connected"), "not followed");
        drop((connected, present));
        assert!(mux.stop());
    }

    /// (One endpoint; @fable-reviewer's condition) A machine with two domains open answers a tagless query with one
    /// card and names the other on its also-here list; asked by that tag, it answers with that domain's card. (The
    /// poller asks each also-here tag of a broadcast's answer this way, one LAN row per key and tag.)
    #[test]
    fn a_machine_names_its_other_domain_and_answers_for_it_by_its_tag() {
        let (mux, one, two) = machine();
        assert!(one.set_card(present_card(10, "one", one.tag(), None)));
        assert!(two.set_card(present_card(10, "two", two.tag(), None)));
        let at = mux.local_addr().unwrap();
        let answer = crate::address::query(at, Duration::from_secs(2)).unwrap();
        assert_eq!((answer.card.label.as_str(), answer.also.clone()), ("one", vec![two.tag()]), "one, two also here");
        let there = crate::address::query_for(at, Some(two.tag()), Duration::from_secs(2)).unwrap();
        assert_eq!((there.card.label.as_str(), there.card.tag), ("two", two.tag()), "asked by its tag");
        drop((one, two));
        assert!(mux.stop());
    }

    /// A name's lookup may take seconds; the poller, which holds the machine's one port, never waits for it, and asks as
    /// soon as the name is found. Red before: it waited, and a session that opened the port again meanwhile gave up after
    /// 2 s and took another one.
    #[test]
    fn a_slow_name_doesnt_hold_the_one_port() {
        static FOUND: AtomicBool = AtomicBool::new(false);
        fn slow(t: &Target) -> Result<SocketAddr, String> {
            let end = Instant::now() + Duration::from_secs(20);
            while !FOUND.load(Ordering::Acquire) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            match t {
                Target::Name(n) if n.starts_with("sam-pc") => Ok("192.0.2.7:24642".parse().unwrap()),
                _ => Err("no such name".into()),
            }
        }
        let sa = |s: &str| s.parse::<SocketAddr>().unwrap();
        let k = MemberKey([7; 32]);
        let f = |address: &str, key| Favourite { address: address.into(), label: String::new(), key };
        let saved = Favourites { list: vec![f("sam-pc", Some(k)), f("nobody", None), f("192.0.2.8", Some(k))] };
        let links = [(MemberKey([9; 32]), sa("192.0.2.9:1")), (k, sa("203.0.113.7:5"))];
        let asked = |names: &Names| -> Vec<(SocketAddr, String)> {
            let who = |w| match w {
                Asked::Favourite(a) => a,
                Asked::Linked(a, _) => format!("{a} where they are"),
                Asked::Player(_) => unreachable!(),
            };
            favourites_to_ask(&saved, names, &links).into_iter().map(|(a, w)| (a, who(w))).collect()
        };
        let mut names = Names::new(slow);
        let start = Instant::now();
        names.look(&saved);
        names.look(&saved);
        assert!(names.news().is_none() && start.elapsed() < Duration::from_secs(5), "nobody waits for it");
        let linked = |a: &str| (sa("203.0.113.7:5"), format!("{a} where they are"));
        let known = [linked("sam-pc"), (sa("192.0.2.8:24642"), "192.0.2.8".into()), linked("192.0.2.8")];
        assert_eq!(asked(&names), known, "an address needs no lookup");
        FOUND.store(true, Ordering::Release);
        let mut found = None;
        while found.is_none() && start.elapsed() < Duration::from_secs(20) {
            found = names.news();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(found, Some(("sam-pc".into(), sa("192.0.2.7:24642"))));
        assert_eq!(asked(&names)[0], (sa("192.0.2.7:24642"), "sam-pc".into()));
        while names.coming.is_some() && start.elapsed() < Duration::from_secs(20) {
            assert!(names.news().is_none(), "nobody is nowhere");
        }
        names.look(&saved);
        while names.coming.is_some() && start.elapsed() < Duration::from_secs(20) {
            assert!(names.news().is_none(), "still where it was");
        }
        assert_eq!(asked(&names).len(), 4);
    }

    /// A favourite's own address goes before the place where its player is connected, for as long as it answers.
    #[test]
    fn a_favourite_s_own_address_goes_first() {
        let (own, linked) = ("192.0.2.8:1".parse().unwrap(), "203.0.113.7:5".parse().unwrap());
        let row = |at: SocketAddr, round: u64| (Row { at: Some(at), ..Row::empty() }, round);
        assert!(answers_itself(&row(own, 4), linked, 5) && !answers_itself(&row(own, 3), linked, 5));
        assert!(!answers_itself(&row(linked, 5), linked, 5), "a fresh answer from there renews its own");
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

    fn sa(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn k(n: u8) -> MemberKey {
        MemberKey([n; 32])
    }

    /// Remembered domains with their people: `(id byte, [(person byte, address)])`, the most recent first.
    fn remembered(list: &[(u8, &[(u8, &str)])]) -> crate::domains::Domains {
        let mut d = crate::domains::Domains::default();
        for (id, people) in list.iter().rev() {
            d.admitted([*id; 16], &format!("D{id}"), None, false, u64::from(*id));
            for (p, a) in people.iter().rev() {
                d.note(&[*id; 16], k(*p), &[sa(a)], 1);
            }
        }
        d
    }

    /// (Remembered domains) The people asked: remembered domains' people, the most recent domain's first, then the
    /// recent players; each key once with every address known for it, never this machine.
    #[test]
    fn people_are_asked_most_recent_domain_first_each_once() {
        let d = remembered(&[
            (2, &[(5, "10.0.0.5:1"), (9, "10.0.0.9:1")]),
            (1, &[(6, "192.0.2.6:1"), (5, "192.0.2.55:1")]),
        ]);
        let players = vec![
            crate::recent::Player { key: k(7), name: None, addrs: vec![sa("10.0.0.7:1")], reached: None, seen_unix: 1 },
            crate::recent::Player {
                key: k(6),
                name: None,
                addrs: vec![sa("192.0.2.66:1")],
                reached: None,
                seen_unix: 1,
            },
        ];
        let people = people_to_ask(&d, &players, &[], Some(k(9)));
        let keys: Vec<MemberKey> = people.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, [k(5), k(6), k(7)], "domain 2's people, domain 1's, then recent players; not me (9)");
        assert_eq!(people[0].1, [sa("10.0.0.5:1"), sa("192.0.2.55:1")], "every address known for a key");
        assert_eq!(people[1].1, [sa("192.0.2.6:1"), sa("192.0.2.66:1")]);
        // Where a standing connection says someone is comes first, and whoever else has one is asked too.
        let links = [(k(6), sa("192.0.2.66:1")), (k(9), sa("10.0.0.9:9")), (k(8), sa("203.0.113.8:1"))];
        let people = people_to_ask(&d, &players, &links, Some(k(9)));
        assert_eq!(people[1], (k(6), vec![sa("192.0.2.66:1"), sa("192.0.2.6:1")]));
        assert_eq!(people[3..], [(k(8), vec![sa("203.0.113.8:1")])], "never this machine");
    }

    /// (Remembered domains) Past the most asked at once, everyone gets a turn, longest-waiting first; the kept ones
    /// (people answering now) are asked every round, but never take more than three quarters of the places.
    #[test]
    fn past_the_bound_people_take_turns_and_those_answering_are_asked_every_round() {
        let all: Vec<u32> = (0..200).collect();
        assert_eq!(turns(&all[..64], 64, |_| true, |_| Some(1)), all[..64].to_vec(), "no more than the bound: all");
        let mut last: BTreeMap<u32, u64> = BTreeMap::new();
        let answering = |x: &u32| *x == 7 || *x == 150;
        for round in 1..=4u64 {
            let now = turns(&all, MAX_ASKS, answering, |x| last.get(x).copied());
            assert_eq!(now.len(), MAX_ASKS);
            assert!(now.contains(&7) && now.contains(&150), "round {round}: the answering ones keep their places");
            if round == 1 {
                assert_eq!(now.iter().filter(|x| **x < 64).count(), 63, "the most recent first");
            }
            last.extend(now.iter().map(|x| (*x, round)));
        }
        assert_eq!(last.len(), 200, "everyone asked within ceil(198 / 62) = 4 rounds");
        let many = turns(&all, MAX_ASKS, |x| *x < 100, |x| (*x < 100).then_some(1));
        assert_eq!(many.iter().filter(|x| **x >= 100).count(), 16, "a quarter is left for the rest");
        // The machine-wide ask's budget: 20 silent people, 8 a window: nobody waits past the third.
        let (people, mut asked) = ((0..20u32).collect::<Vec<_>>(), BTreeMap::new());
        for window in 1..=3u64 {
            let now = turns(&people, HERE_PER_WINDOW, |_| false, |x| asked.get(x).copied());
            assert_eq!(now.len(), HERE_PER_WINDOW);
            asked.extend(now.into_iter().map(|x| (x, window)));
        }
        assert_eq!(asked.len(), 20);
        assert!(turns(&people, 0, |_| true, |_| Some(1)).is_empty(), "no budget left this window");
    }

    fn live(via: u8, id: Option<u8>, line: u8, joinable: bool, ping: u32) -> (MemberKey, Row) {
        let row = Row {
            label: format!("L{via}"),
            line: Some([line; 32]),
            domain: id.map(|i| [i; 16]),
            not_joinable: (!joinable).then(|| "full".into()),
            ping_ms: Some(ping),
            key: Some(k(via)),
            ..Row::empty()
        };
        (k(via), row)
    }

    /// (Remembered domains) The Domains list: a session counts for a remembered domain only if one of its people
    /// signed its card (@engine-architect's rule), per timeline; any other card naming an id is an unremembered row;
    /// one session per line, the joinable or nearer answer standing; the home is saved locally (and listed even if
    /// never admitted); joined now from the running sessions; read-only never set; a card naming no id isn't listed.
    #[test]
    fn the_domains_list_takes_a_session_only_from_the_domain_s_people() {
        let d = remembered(&[(2, &[(5, "10.0.0.5:1")]), (1, &[(6, "192.0.2.6:1")])]);
        let cards = vec![
            live(5, Some(2), 20, true, 40),  // domain 2's person: its session, line 20
            live(5, Some(2), 21, false, 10), // another timeline of domain 2, full
            live(6, Some(2), 23, true, 5),   // domain 1's person naming domain 2: not one of its people
            live(6, Some(1), 10, false, 30), // domain 1's person, line 10, full ...
            live(6, Some(1), 10, true, 90),  // ... and the same line joinable: this one stands
            (k(6), Row { ping_ms: None, ..live(6, Some(1), 10, true, 0).1 }), // ... and never timed: no better
            live(7, Some(3), 30, true, 9),   // a friend's domain never admitted to
            live(7, None, 40, true, 9),      // an older build's card: no id, not listed
        ];
        let joined: BTreeSet<_> = [[1; 16]].into();
        let rows = domain_rows(&d, &cards, &joined, Some(([1; 16], "Home".into())));
        let ids: Vec<(u8, bool)> = rows.iter().map(|r| (r.id[0], r.remembered)).collect();
        assert_eq!(
            ids,
            [(2, true), (1, true), (2, false), (3, false)],
            "remembered by recency, then the others by label"
        );
        let lines = |r: &DomainRow| r.sessions.iter().map(|s| (s.via.0[0], s.row.line.unwrap()[0])).collect::<Vec<_>>();
        assert_eq!(lines(&rows[0]), [(5, 20), (5, 21)], "both of domain 2's timelines by its person, joinable first");
        assert_eq!(lines(&rows[2]), [(6, 23)], "the card nobody of domain 2 signed is a row of its own");
        assert_eq!(lines(&rows[1]), [(6, 10)]);
        assert_eq!(rows[1].sessions[0].row.not_joinable, None, "the joinable answer for line 10 stands");
        assert_eq!(rows[1].sessions[0].row.ping_ms, Some(90), "over one with no ping measured");
        assert!(rows[1].saved_locally && rows[1].joined_now && rows[1].open_via_friend());
        assert!(!rows[0].saved_locally && !rows[0].joined_now && rows[0].open_via_friend());
        assert!(!rows[2].saved_locally && !rows[2].joined_now, "an unremembered row has no local flags");
        assert_eq!((rows[3].label.as_str(), rows[3].admitted_unix), ("L7", None));
        assert!(rows.iter().all(|r| !r.read_only));
        // One session of domain 2 answered for by its person (5) and by someone not known there (6): one row, whichever
        // card came first. Another timeline that only 6 answers for keeps a row of its own.
        for cards in [
            vec![live(6, Some(2), 20, true, 1), live(5, Some(2), 20, true, 40)],
            vec![live(5, Some(2), 20, true, 40), live(6, Some(2), 20, true, 1), live(6, Some(2), 22, true, 1)],
        ] {
            let rows = domain_rows(&d, &cards, &BTreeSet::new(), None);
            assert_eq!(lines(rows.iter().find(|r| r.remembered && r.id == [2; 16]).unwrap()), [(5, 20)]);
            let own: Vec<_> = rows.iter().filter(|r| !r.remembered).flat_map(lines).collect();
            assert_eq!(own, if cards.len() == 2 { vec![] } else { vec![(6, 22)] });
        }
        // A domain that can only be browsed is nobody's open domain: a remembered one stays, not open, and one never
        // admitted to isn't listed. A full one stays, saying so.
        let shut = |(via, r): (MemberKey, Row)| {
            (
                via,
                Row {
                    browsable: true,
                    players: Some((0, 0)),
                    not_joinable: Some(crate::address::NOT_OPEN.into()),
                    ..r
                },
            )
        };
        let cards = [
            shut(live(5, Some(2), 20, false, 1)),
            shut(live(7, Some(3), 30, false, 1)),
            live(5, Some(4), 41, false, 1),
        ];
        let rows = domain_rows(&d, &cards, &BTreeSet::new(), None);
        assert_eq!(
            rows.iter().map(|r| (r.id[0], r.open_via_friend())).collect::<Vec<_>>(),
            [(2, false), (1, false), (4, true)]
        );
        assert_eq!(rows[2].sessions[0].row.not_joinable.as_deref(), Some("full"));
        // The home is listed even if never admitted, first; with no live card a remembered row is not open.
        let rows = domain_rows(&d, &[], &BTreeSet::new(), Some(([8; 16], "Home".into())));
        assert_eq!(rows.iter().map(|r| r.id[0]).collect::<Vec<_>>(), [8, 2, 1]);
        assert!(rows[0].saved_locally && rows[0].remembered && !rows[0].open_via_friend());
        assert!(rows.iter().all(|r| r.sessions.is_empty()));
    }
}
