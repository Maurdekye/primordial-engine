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
    /// The addresses its machine last advertised, newest first.
    pub addrs: Vec<SocketAddr>,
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

impl Recent {
    /// The file's text.
    pub fn to_text(&self) -> String {
        let mut t =
            String::from("# Primordial Engine: players you've been in a domain with (the game writes this file).\n");
        for p in &self.list {
            t.push_str("\n[[player]]\n");
            t.push_str(&format!("key = \"{}\"\n", hex32(&p.key.0)));
            let addrs: Vec<String> = p.addrs.iter().map(SocketAddr::to_string).collect();
            t.push_str(&format!("addresses = \"{}\"\n", addrs.join(" ")));
            t.push_str(&format!("seen = {}\n", p.seen_unix));
        }
        t
    }

    /// The players a file's text holds. A table without a key or an address is dropped; at most [`MAX_RECENT`].
    pub fn from_text(text: &str) -> Recent {
        let mut list = Vec::new();
        let mut cur: Option<(Option<MemberKey>, Vec<SocketAddr>, u64)> = None;
        let finish = |cur: &mut Option<(Option<MemberKey>, Vec<SocketAddr>, u64)>, list: &mut Vec<Player>| {
            if let Some((Some(key), addrs, seen_unix)) = cur.take().filter(|c| !c.1.is_empty()) {
                list.push(Player { key, addrs, seen_unix });
            }
        };
        for line in text.lines().map(str::trim) {
            if line == "[[player]]" {
                finish(&mut cur, &mut list);
                cur = Some((None, Vec::new(), 0));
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
                ("key", Some(t)) => c.0 = unhex32(t).map(MemberKey),
                ("addresses", Some(t)) => {
                    c.1 = t.split_whitespace().filter_map(|a| a.parse().ok()).take(MAX_ADDRS).collect();
                }
                ("seen", None) => c.2 = v.parse().unwrap_or(0),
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
            None => Player { key, addrs: Vec::new(), seen_unix: 0 },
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
}

/// Write `store`'s file if anything changed since the last write; a failed write is said and tried again later. The
/// store is locked only to copy it: the simulation thread notes into it, and never waits for the disk.
pub fn save_if_changed(store: &Mutex<Store>, dir: &Path) {
    let recent = {
        let mut s = store.lock().unwrap_or_else(|e| e.into_inner());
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
    let store = STORE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(s, _)| s.clone());
    if let Some(s) = store {
        s.lock().unwrap_or_else(|e| e.into_inner()).note(key, addrs, crate::net::unix_now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn recent_players_round_trip_through_their_file_text() {
        let r = Recent {
            list: vec![
                Player {
                    key: MemberKey([7; 32]),
                    addrs: vec![at("192.168.1.20:24642"), at("[fd7a::1]:24642")],
                    seen_unix: 9,
                },
                Player { key: MemberKey([8; 32]), addrs: vec![at("198.51.100.3:24642")], seen_unix: 3 },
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
        assert_eq!(r.list, vec![Player { key: MemberKey([7; 32]), addrs: vec![at("10.0.0.2:2")], seen_unix: 0 }]);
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
