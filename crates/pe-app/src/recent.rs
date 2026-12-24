//! Recent players (the domain browser's minimum, v0.1.2 kit; the user's U3 (a), 2026-11-30): every player this machine
//! has been in a session with, kept on this machine in `recent.toml` beside the identity, with the addresses it last
//! knew them at. While the Sessions page is open, its poller asks each of them for its card ([`crate::browse`]), so a
//! row says which domain the player is in now and whether it can be joined, and Join goes there through that player's
//! machine. No member of a session is its host: a player's row is that player's machine, whichever session it is in.
//!
//! - **Who goes in:** every member whose addresses a session's hook learns (its welcome's members, a joiner's hello, a
//!   joiner another member let in), never this machine itself. [`note`] runs on the simulation thread, so it only
//!   changes memory; the browser's thread writes the file ([`save_if_changed`]).
//! - **At most [`MAX_RECENT`]**, the most recently seen first; past it the oldest goes. Each keeps at most
//!   [`MAX_ADDRS`] addresses, as its machine advertised them (its LAN and VPN addresses on the session's port).
//! - **The file** is written whole to a temporary file and renamed, as `favourites.toml` is. Lines it doesn't know are
//!   skipped.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pe_seams::MemberKey;

/// The file's name in the data folder.
pub const FILE: &str = "recent.toml";
/// The most players kept.
pub const MAX_RECENT: usize = 32;
/// The most addresses kept for one player.
pub const MAX_ADDRS: usize = 4;

/// One player this machine has been in a session with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Player {
    pub key: MemberKey,
    /// The name it last went by, if this machine saw one.
    pub name: Option<String>,
    /// The addresses its machine last advertised, newest first.
    pub addrs: Vec<SocketAddr>,
    /// The address this machine last joined it at, if its machine doesn't advertise that one ([`keep_reached`]).
    pub reached: Option<SocketAddr>,
    /// When this machine last learned of it in a session (Unix seconds).
    pub seen_unix: u64,
}

/// The recent players, the most recently seen first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recent {
    pub list: Vec<Player>,
}

pub(crate) fn hex32(k: &[u8; 32]) -> String {
    k.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn unhex32(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// Keep `addr`, where this machine joined a player, unless the player's machine `listed` it. Whether anything changed.
/// Only an address this machine dialled itself comes here: a home router may open the port a player's own dial comes
/// from only for a while (`pe_net::core::Lifecycle::Reached`).
pub(crate) fn keep_reached(kept: &mut Option<SocketAddr>, listed: &[SocketAddr], addr: SocketAddr) -> bool {
    let changed = !listed.contains(&addr) && *kept != Some(addr);
    if changed {
        *kept = Some(addr);
    }
    changed
}

/// Where to look for a player: where this machine last joined it, then the addresses its machine `listed`.
pub(crate) fn known(reached: Option<SocketAddr>, listed: &[SocketAddr]) -> Vec<SocketAddr> {
    reached.into_iter().chain(listed.iter().copied().filter(|a| Some(*a) != reached)).collect()
}

/// The files' line for `reached`, which builds before it skip.
pub(crate) fn reached_line(reached: Option<SocketAddr>) -> String {
    reached.map(|a| format!("reached = \"{a}\"\n")).unwrap_or_default()
}

impl Player {
    /// `key`, with nothing known of it yet.
    fn unknown(key: MemberKey) -> Player {
        Player { key, name: None, addrs: Vec::new(), reached: None, seen_unix: 0 }
    }

    /// Every address to look for it at, the likeliest first.
    pub fn known(&self) -> Vec<SocketAddr> {
        known(self.reached, &self.addrs)
    }
}

impl Recent {
    /// The file's text.
    pub fn to_text(&self) -> String {
        let mut t =
            String::from("# Primordial Engine: players you've been in a domain with (the game writes this file).\n");
        for p in &self.list {
            t.push_str("\n[[player]]\n");
            t.push_str(&format!("key = \"{}\"\n", hex32(&p.key.0)));
            if let Some(n) = &p.name {
                t.push_str(&format!("name = \"{n}\"\n"));
            }
            let addrs: Vec<String> = p.addrs.iter().map(SocketAddr::to_string).collect();
            t.push_str(&format!("addresses = \"{}\"\n", addrs.join(" ")));
            t.push_str(&reached_line(p.reached));
            t.push_str(&format!("seen = {}\n", p.seen_unix));
        }
        t
    }

    /// The players a file's text holds. A table without a key or an address is dropped; at most [`MAX_RECENT`].
    pub fn from_text(text: &str) -> Recent {
        let mut list = Vec::new();
        // A player as read so far, and whether its key was.
        let mut cur: Option<(bool, Player)> = None;
        let finish = |cur: &mut Option<(bool, Player)>, list: &mut Vec<Player>| {
            if let Some((true, p)) = cur.take().filter(|c| !c.1.known().is_empty()) {
                list.push(p);
            }
        };
        for line in text.lines().map(str::trim) {
            if line == "[[player]]" {
                finish(&mut cur, &mut list);
                cur = Some((false, Player::unknown(MemberKey([0; 32]))));
                continue;
            }
            if line.starts_with('[') {
                finish(&mut cur, &mut list);
                continue;
            }
            let (Some(c), Some((k, v))) = (cur.as_mut(), line.split_once('=')) else { continue };
            let v = v.trim();
            let text = v.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
            match (k.trim(), text) {
                ("key", Some(t)) => {
                    let key = unhex32(t);
                    c.0 = key.is_some();
                    c.1.key = MemberKey(key.unwrap_or_default());
                }
                ("addresses", Some(t)) => {
                    c.1.addrs = t.split_whitespace().filter_map(|a| a.parse().ok()).take(MAX_ADDRS).collect();
                }
                ("reached", Some(t)) => c.1.reached = t.parse().ok(),
                ("name", Some(t)) => c.1.name = crate::player_name::clean(t),
                ("seen", None) => c.1.seen_unix = v.parse().unwrap_or(0),
                _ => {}
            }
        }
        finish(&mut cur, &mut list);
        list.truncate(MAX_RECENT);
        Recent { list }
    }

    /// The players in `dir`'s file; none if there is no file.
    pub fn load(dir: &Path) -> io::Result<Recent> {
        match std::fs::read_to_string(dir.join(FILE)) {
            Ok(t) => Ok(Recent::from_text(&t)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Recent::default()),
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

    /// `key` was in a session with this machine at `now_unix`, at `addrs` (its machine's, as it advertised them): it
    /// goes first, with these addresses if any were given. A new player with no address isn't kept, since nothing
    /// could ask it. Whether anything changed.
    pub fn note(&mut self, key: MemberKey, addrs: &[SocketAddr], now_unix: u64) -> bool {
        let addrs: Vec<SocketAddr> = addrs.iter().copied().take(MAX_ADDRS).collect();
        let at = self.list.iter().position(|p| p.key == key);
        let mut p = match at {
            Some(i) => self.list.remove(i),
            None if addrs.is_empty() => return false,
            None => Player::unknown(key),
        };
        let changed = at != Some(0) || (!addrs.is_empty() && p.addrs != addrs) || p.seen_unix != now_unix;
        if !addrs.is_empty() {
            p.addrs = addrs;
        }
        p.seen_unix = now_unix;
        self.list.insert(0, p);
        self.list.truncate(MAX_RECENT);
        changed
    }

    /// This machine joined `key` at `addr`, in a session with it at `now_unix`: kept if its machine doesn't list it, as
    /// one with a forwarded port usually doesn't, so it can be found there again. Whether anything changed.
    pub fn reached(&mut self, key: MemberKey, addr: SocketAddr, now_unix: u64) -> bool {
        if let Some(p) = self.list.iter_mut().find(|p| p.key == key) {
            return keep_reached(&mut p.reached, &p.addrs, addr);
        }
        self.list.insert(0, Player { reached: Some(addr), seen_unix: now_unix, ..Player::unknown(key) });
        self.list.truncate(MAX_RECENT);
        true
    }
}

/// The recent players as the browser keeps them, and whether they changed since the file was last written.
#[derive(Default)]
pub struct Store {
    pub recent: Recent,
    changed: bool,
    me: Option<MemberKey>,
}

impl Store {
    /// The players in `dir`'s file, for this machine `me` (never kept itself).
    pub fn load(dir: &Path, me: Option<MemberKey>) -> Store {
        let recent = Recent::load(dir).unwrap_or_else(|e| {
            crate::err!("recent: couldn't read {}: {e}; starting with no recent players", dir.join(FILE).display());
            Recent::default()
        });
        Store { recent, changed: false, me }
    }

    /// [`Recent::note`], unless `key` is this machine's.
    pub fn note(&mut self, key: MemberKey, addrs: &[SocketAddr], now_unix: u64) {
        if Some(key) != self.me {
            self.changed |= self.recent.note(key, addrs, now_unix);
        }
    }

    /// The names these players go by now, as this run has seen them, kept for the next ones.
    fn names(&mut self, seen: impl Fn(MemberKey) -> Option<String>) {
        for p in &mut self.recent.list {
            if let Some(now) = seen(p.key)
                && p.name.as_ref() != Some(&now)
            {
                p.name = Some(now);
                self.changed = true;
            }
        }
    }

    /// [`Recent::reached`], never for this machine.
    pub fn reached(&mut self, key: MemberKey, addr: SocketAddr, now_unix: u64) {
        if Some(key) != self.me {
            self.changed |= self.recent.reached(key, addr, now_unix);
        }
    }
}

/// Write `store`'s file if anything changed since the last write; a failed write is said and tried again later. The
/// store is locked only to copy it: the simulation thread notes into it, and never waits for the disk.
pub fn save_if_changed(store: &Mutex<Store>, dir: &Path) {
    let recent = {
        let mut s = store.lock().unwrap_or_else(|e| e.into_inner());
        s.names(crate::player_name::seen);
        if !std::mem::take(&mut s.changed) {
            return;
        }
        s.recent.clone()
    };
    if let Err(e) = recent.save(dir) {
        crate::err!("recent: couldn't write {}: {e}", dir.join(FILE).display());
        store.lock().unwrap_or_else(|e| e.into_inner()).changed = true;
    }
}

/// The browser's store, while one runs: sessions note their players into it ([`note`]).
static STORE: Mutex<Option<(Arc<Mutex<Store>>, PathBuf)>> = Mutex::new(None);

/// Sessions note their players into `store` from now on (the browser's start).
pub fn install(store: Arc<Mutex<Store>>, dir: PathBuf) {
    *STORE.lock().unwrap_or_else(|e| e.into_inner()) = Some((store, dir));
}

/// No store from now on, if `store` is the one installed (the browser's end).
pub fn uninstall_if(store: &Arc<Mutex<Store>>) {
    let mut s = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if s.as_ref().is_some_and(|(x, _)| Arc::ptr_eq(x, store)) {
        *s = None;
    }
}

/// A session's hook learned `key`'s addresses: it is a recent player now. Memory only (the simulation thread calls it);
/// nothing without a browser.
pub fn note(key: MemberKey, addrs: &[SocketAddr]) {
    #[cfg(test)]
    tap(key, |r| r.note(key, addrs, 1));
    crate::friends::note(key, addrs);
    let store = STORE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(s, _)| s.clone());
    if let Some(s) = store {
        s.lock().unwrap_or_else(|e| e.into_inner()).note(key, addrs, crate::net::unix_now());
    }
}

/// What the installed store knows of `key`.
pub(crate) fn find(key: MemberKey) -> Option<Player> {
    let store = STORE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(s, _)| s.clone())?;
    let s = store.lock().unwrap_or_else(|e| e.into_inner());
    s.recent.list.iter().find(|p| p.key == key).cloned()
}

/// This machine joined `key` at `addr`, and is in a session with it ([`Recent::reached`]); as [`note`], into the
/// installed store.
pub fn reached(key: MemberKey, addr: SocketAddr) {
    #[cfg(test)]
    tap(key, |r| r.reached(key, addr, 1));
    crate::friends::reached(key, addr);
    let store = STORE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(s, _)| s.clone());
    if let Some(s) = store {
        s.lock().unwrap_or_else(|e| e.into_inner()).reached(key, addr, crate::net::unix_now());
    }
}

/// Test only: what sessions noted of each player, a list for each, since the installed store is the whole process's and
/// parallel tests put their own in its place.
#[cfg(test)]
static NOTED: Mutex<std::collections::BTreeMap<MemberKey, Recent>> = Mutex::new(std::collections::BTreeMap::new());

#[cfg(test)]
fn tap(key: MemberKey, f: impl FnOnce(&mut Recent) -> bool) {
    f(NOTED.lock().unwrap_or_else(|e| e.into_inner()).entry(key).or_default());
}

/// Test only: the file's text for `key` alone, as sessions noted it.
#[cfg(test)]
pub(crate) fn noted(key: MemberKey) -> String {
    NOTED.lock().unwrap_or_else(|e| e.into_inner()).get(&key).map(Recent::to_text).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    /// The address this machine joined a player at stays when its machine later lists others (as when it joins this
    /// one), goes first among those asked, and a listed one never takes its place. A build before it skips its line.
    #[test]
    fn the_address_joined_at_is_kept_beside_the_listed_ones() {
        let (k, home, open) = (MemberKey([7; 32]), at("192.168.1.20:24642"), at("203.0.113.9:24642"));
        let mut r = Recent::default();
        r.note(k, &[home], 1);
        assert!(r.reached(k, open, 1) && !r.reached(k, open, 2), "changed once");
        assert!(!r.reached(k, home, 2), "a listed one is kept already");
        r.note(k, &[home, at("[fd7a::1]:24642")], 3);
        assert_eq!(r.list[0].known(), vec![open, home, at("[fd7a::1]:24642")]);
        let text = r.to_text();
        let older: Vec<&str> = text.lines().filter(|l| !l.starts_with("reached")).collect();
        let older = older.join("\n");
        assert_eq!(Recent::from_text(&older).list[0].known(), vec![home, at("[fd7a::1]:24642")], "an older file");
        // One whose machine lists nothing is kept for that address alone.
        let mut r = Recent::default();
        assert!(!r.note(k, &[], 1) && r.reached(k, open, 1));
        assert_eq!(Recent::from_text(&r.to_text()), r);
    }

    #[test]
    fn recent_players_round_trip_through_their_file_text() {
        let r = Recent {
            list: vec![
                Player {
                    key: MemberKey([7; 32]),
                    name: Some("Ann".into()),
                    addrs: vec![at("192.168.1.20:24642"), at("[fd7a::1]:24642")],
                    reached: Some(at("203.0.113.9:24642")),
                    seen_unix: 9,
                },
                Player {
                    key: MemberKey([8; 32]),
                    name: None,
                    addrs: vec![at("198.51.100.3:24642")],
                    reached: None,
                    seen_unix: 3,
                },
            ],
        };
        let text = r.to_text();
        assert_eq!(Recent::from_text(&text), r);
        assert!(!text.contains("host") && !text.contains("server"), "{text}");
    }

    #[test]
    fn a_file_with_strange_lines_keeps_what_it_can() {
        let k = "07".repeat(32);
        let text = format!(
            "junk\n[[player]]\naddresses = \"10.0.0.1:1\"\n[[player]]\nkey = \"{k}\"\naddresses = \"x 10.0.0.2:2\"\n\
             seen = soon\ncolour = \"red\"\n[[player]]\nkey = \"{k}\"\n[other]\nkey = \"{k}\"\n"
        );
        let r = Recent::from_text(&text);
        assert_eq!(
            r.list,
            vec![Player {
                key: MemberKey([7; 32]),
                name: None,
                addrs: vec![at("10.0.0.2:2")],
                reached: None,
                seen_unix: 0
            }]
        );
    }

    #[test]
    fn a_noted_player_goes_first_keeps_its_last_addresses_and_the_oldest_goes() {
        let mut r = Recent::default();
        assert!(!r.note(MemberKey([1; 32]), &[], 1), "a new player with no address isn't kept");
        for i in 0..MAX_RECENT as u8 + 2 {
            assert!(r.note(MemberKey([i; 32]), &[at(&format!("10.0.0.{i}:24642"))], u64::from(i)));
        }
        assert_eq!(r.list.len(), MAX_RECENT);
        assert_eq!(r.list[0].key, MemberKey([MAX_RECENT as u8 + 1; 32]), "the newest first");
        assert!(!r.list.iter().any(|p| p.key == MemberKey([0; 32]) || p.key == MemberKey([1; 32])), "the oldest went");
        // Seen again with no address: it goes first and keeps its addresses.
        assert!(r.note(MemberKey([5; 32]), &[], 100));
        assert_eq!((r.list[0].key, r.list[0].addrs.clone()), (MemberKey([5; 32]), vec![at("10.0.0.5:24642")]));
        assert!(!r.note(MemberKey([5; 32]), &[], 100), "the same again changes nothing");
    }

    #[test]
    fn the_store_never_keeps_this_machine_and_writes_only_after_a_change() {
        let dir = std::env::temp_dir().join(format!("pe-app-recent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let me = MemberKey([9; 32]);
        let s = Mutex::new(Store::load(&dir, Some(me)));
        s.lock().unwrap().note(me, &[at("10.0.0.9:24642")], 1);
        save_if_changed(&s, &dir);
        assert!(!dir.join(FILE).exists(), "this machine isn't a recent player, so nothing was written");
        s.lock().unwrap().note(MemberKey([2; 32]), &[at("10.0.0.2:24642")], 2);
        save_if_changed(&s, &dir);
        assert_eq!(Recent::load(&dir).unwrap().list.len(), 1);
        // A write that fails (a folder stands where the temporary file goes) is tried again.
        let tmp = dir.join(format!("{FILE}.tmp"));
        std::fs::create_dir_all(&tmp).unwrap();
        s.lock().unwrap().note(MemberKey([3; 32]), &[at("10.0.0.3:24642")], 3);
        save_if_changed(&s, &dir);
        std::fs::remove_dir_all(&tmp).unwrap();
        save_if_changed(&s, &dir);
        assert_eq!(Recent::load(&dir).unwrap().list.len(), 2, "written once it can be");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
