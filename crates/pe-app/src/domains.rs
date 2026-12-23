//! Remembered domains (the user's 2026-12-19 ruling, "friends domain in domains"; plan in the remembered-domains
//! ticket): every domain this machine has been admitted to, by its lasting id (`genesis::Genesis::domain`, the same
//! on every session, fork and timeline of one world), kept in `domains.toml` beside `recent.toml`, with the people
//! this machine saw in it. The Domains list shows each one, and the poller ([`crate::browse`]) asks its people's
//! machines whether one of its sessions is open: a session counts for a remembered domain only if its card is signed
//! by one of those people (an id is a name, not a proof: @engine-architect's rule).
//!
//! - **Who goes in:** a domain when this machine is admitted to a session of it (it opens a saved one, its home, or a
//!   welcome lets it in), and each member a session's hook learns there ([`note`]), never this machine itself. A world
//!   this machine opens that isn't saved (the built-ins, a preset) goes in only once someone else has been in it
//!   ([`How::Fresh`]): alone, it could never be opened again. Someone an admin kicked, or whom the game split from, is
//!   no longer one of its people ([`removed`]). Membership changes while this machine is away aren't learned; the next
//!   admission refreshes the people.
//! - **A domain saved here** (the home) learns its people, its name and its line only in the sessions this machine opens
//!   from that save. In any other session of its id, which may be a stranger's copy, nobody counts, and nothing changes.
//! - **At most [`MAX_DOMAINS`]**, the most recently admitted first; past it one that isn't saved here and has no people
//!   goes first, else the oldest, and [`Domains::forget`] drops one. Each keeps at most [`MAX_PEOPLE`] people, the most recently seen first, each with at most
//!   [`crate::recent::MAX_ADDRS`] addresses.
//! - **The file** is written whole to a temporary file and renamed, as `recent.toml` is, by the browser's thread
//!   ([`save_if_changed`]). Lines it doesn't know are skipped.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};

use pe_seams::MemberKey;

use crate::recent::{MAX_ADDRS, hex32, keep_reached, known, reached_line, unhex32};

/// The file's name in the data folder.
pub const FILE: &str = "domains.toml";
/// The most domains kept.
pub const MAX_DOMAINS: usize = 32;
/// The most people kept for one domain.
pub const MAX_PEOPLE: usize = 8;
/// The longest label kept, in bytes (a card's bound).
pub const MAX_LABEL: usize = pe_net_crypto::status::MAX_LABEL;

/// A domain's lasting id.
pub type DomainId = [u8; 16];

/// Someone this machine saw in a domain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub key: MemberKey,
    /// The addresses its machine last advertised, newest first.
    pub addrs: Vec<SocketAddr>,
    /// The address this machine last joined it at, if its machine doesn't advertise that one (as
    /// [`crate::recent::Player`]'s).
    pub reached: Option<SocketAddr>,
    /// When this machine last saw it in a session of the domain (Unix seconds).
    pub seen_unix: u64,
}

impl Person {
    /// `key`, with nothing known of it yet.
    fn unknown(key: MemberKey) -> Person {
        Person { key, addrs: Vec::new(), reached: None, seen_unix: 0 }
    }

    /// Every address to look for it at, the likeliest first.
    pub fn known(&self) -> Vec<SocketAddr> {
        known(self.reached, &self.addrs)
    }
}

/// One remembered domain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Domain {
    pub id: DomainId,
    /// Its label when this machine was last in it.
    pub label: String,
    /// When this machine was last admitted to a session of it (Unix seconds).
    pub admitted_unix: u64,
    /// The line of the session it was last in (a timeline's own; display only).
    pub line: Option<[u8; 32]>,
    /// Its content is this machine's own save (its home): never among the first to go.
    pub saved: bool,
    /// Its people, the most recently seen first.
    pub people: Vec<Person>,
}

/// How this machine came to be in a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// It opened its own saved world (its home).
    Saved,
    /// It opened a world that starts here and isn't saved (the built-ins, a preset).
    Fresh,
    /// A welcome let it in.
    Welcomed,
}

/// The remembered domains, the most recently admitted first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Domains {
    pub list: Vec<Domain>,
}

fn hex16(k: &DomainId) -> String {
    k.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex16(s: &str) -> Option<DomainId> {
    let b = s.as_bytes();
    if b.len() != 32 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// A label as a TOML basic string (quotes and backslashes escaped, control characters dropped).
fn quoted(s: &str) -> String {
    let mut q = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => q.push_str("\\\""),
            '\\' => q.push_str("\\\\"),
            c if c.is_control() => {}
            c => q.push(c),
        }
    }
    q.push('"');
    q
}

/// A basic string's text, if `v` is exactly one.
fn unquoted(v: &str) -> Option<String> {
    let inner = v.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut it = inner.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => out.push(it.next()?),
            '"' => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// `s` cut to at most `max` bytes, on a character boundary.
fn bounded(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].chars().filter(|c| !c.is_control()).collect()
}

impl Domains {
    /// The file's text: a `[[domain]]` table each, its people as `[[domain.person]]` tables after it.
    pub fn to_text(&self) -> String {
        let mut t = String::from(
            "# Primordial Engine: domains you've been in, and who you saw there (the game writes this file).\n",
        );
        for d in &self.list {
            t.push_str("\n[[domain]]\n");
            t.push_str(&format!("id = \"{}\"\n", hex16(&d.id)));
            t.push_str(&format!("label = {}\n", quoted(&d.label)));
            t.push_str(&format!("admitted = {}\n", d.admitted_unix));
            if d.saved {
                t.push_str("saved = true\n");
            }
            if let Some(l) = &d.line {
                t.push_str(&format!("line = \"{}\"\n", hex32(l)));
            }
            for p in &d.people {
                t.push_str("[[domain.person]]\n");
                t.push_str(&format!("key = \"{}\"\n", hex32(&p.key.0)));
                let addrs: Vec<String> = p.addrs.iter().map(SocketAddr::to_string).collect();
                t.push_str(&format!("addresses = \"{}\"\n", addrs.join(" ")));
                t.push_str(&reached_line(p.reached));
                t.push_str(&format!("seen = {}\n", p.seen_unix));
            }
        }
        t
    }

    /// The domains a file's text holds. A domain without an id is dropped, and a person without a key or an address;
    /// at most [`MAX_DOMAINS`], each with at most [`MAX_PEOPLE`].
    pub fn from_text(text: &str) -> Domains {
        enum At {
            Nothing,
            Domain,
            Person,
        }
        let mut list: Vec<Domain> = Vec::new();
        let mut cur: Option<(Option<DomainId>, Domain)> = None;
        // A person as read so far, and whether its key was.
        let mut person: Option<(bool, Person)> = None;
        let mut at = At::Nothing;
        let empty = || Domain {
            id: [0; 16],
            label: String::new(),
            admitted_unix: 0,
            line: None,
            saved: false,
            people: Vec::new(),
        };
        fn end_person(person: &mut Option<(bool, Person)>, d: Option<&mut Domain>) {
            if let (Some((true, new)), Some(d)) = (person.take(), d)
                && !new.known().is_empty()
                && d.people.len() < MAX_PEOPLE
                && !d.people.iter().any(|p| p.key == new.key)
            {
                d.people.push(new);
            }
        }
        let end_domain = |cur: &mut Option<(Option<DomainId>, Domain)>, list: &mut Vec<Domain>| {
            if let Some((Some(id), mut d)) = cur.take()
                && !list.iter().any(|x| x.id == id)
            {
                d.id = id;
                list.push(d);
            }
        };
        for line in text.lines().map(str::trim) {
            match line {
                "[[domain]]" => {
                    end_person(&mut person, cur.as_mut().map(|c| &mut c.1));
                    end_domain(&mut cur, &mut list);
                    cur = Some((None, empty()));
                    at = At::Domain;
                    continue;
                }
                "[[domain.person]]" => {
                    end_person(&mut person, cur.as_mut().map(|c| &mut c.1));
                    person = cur.is_some().then(|| (false, Person::unknown(MemberKey([0; 32]))));
                    at = if cur.is_some() { At::Person } else { At::Nothing };
                    continue;
                }
                l if l.starts_with('[') => {
                    end_person(&mut person, cur.as_mut().map(|c| &mut c.1));
                    end_domain(&mut cur, &mut list);
                    at = At::Nothing;
                    continue;
                }
                _ => {}
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            let text = v.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
            match at {
                At::Domain => {
                    let Some(c) = cur.as_mut() else { continue };
                    match (k, text) {
                        ("id", Some(t)) => c.0 = unhex16(t),
                        ("label", Some(_)) => {
                            c.1.label = unquoted(v).map(|l| bounded(&l, MAX_LABEL)).unwrap_or_default()
                        }
                        ("saved", None) => c.1.saved = v == "true",
                        ("admitted", None) => c.1.admitted_unix = v.parse().unwrap_or(0),
                        ("line", Some(t)) => c.1.line = unhex32(t),
                        _ => {}
                    }
                }
                At::Person => {
                    let Some(p) = person.as_mut() else { continue };
                    match (k, text) {
                        ("key", Some(t)) => {
                            let key = unhex32(t);
                            p.0 = key.is_some();
                            p.1.key = MemberKey(key.unwrap_or_default());
                        }
                        ("reached", Some(t)) => p.1.reached = t.parse().ok(),
                        ("addresses", Some(t)) => {
                            p.1.addrs = t.split_whitespace().filter_map(|a| a.parse().ok()).take(MAX_ADDRS).collect();
                        }
                        ("seen", None) => p.1.seen_unix = v.parse().unwrap_or(0),
                        _ => {}
                    }
                }
                At::Nothing => {}
            }
        }
        end_person(&mut person, cur.as_mut().map(|c| &mut c.1));
        end_domain(&mut cur, &mut list);
        list.truncate(MAX_DOMAINS);
        Domains { list }
    }

    /// The domains in `dir`'s file; none if there is no file.
    pub fn load(dir: &Path) -> io::Result<Domains> {
        match std::fs::read_to_string(dir.join(FILE)) {
            Ok(t) => Ok(Domains::from_text(&t)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Domains::default()),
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

    /// The domain with this id, if remembered.
    pub fn get(&self, id: &DomainId) -> Option<&Domain> {
        self.list.iter().find(|d| d.id == *id)
    }

    /// This machine was admitted to a session of `id` (labelled `label`, on `line`) at `now_unix`: it goes first,
    /// keeping its people; `saved`: it is this machine's own save, which no other session of its id changes. Past [`MAX_DOMAINS`] the oldest other one that isn't
    /// saved and has no people goes (nothing could ask for it), else the oldest. Whether anything changed.
    pub fn admitted(&mut self, id: DomainId, label: &str, line: Option<[u8; 32]>, saved: bool, now_unix: u64) -> bool {
        // Not from the save here: it may be anybody's copy.
        if !saved && self.get(&id).is_some_and(|d| d.saved) {
            return false;
        }
        let label = bounded(label, MAX_LABEL);
        let at = self.list.iter().position(|d| d.id == id);
        let mut d = match at {
            Some(i) => self.list.remove(i),
            None => Domain { id, label: String::new(), admitted_unix: 0, line: None, saved, people: Vec::new() },
        };
        let changed =
            at != Some(0) || d.label != label || d.line != line || d.admitted_unix != now_unix || (saved && !d.saved);
        (d.label, d.line, d.admitted_unix) = (label, line, now_unix);
        d.saved |= saved;
        self.list.insert(0, d);
        if self.list.len() > MAX_DOMAINS {
            let empty = self.list.iter().skip(1).rposition(|d| !d.saved && d.people.is_empty());
            self.list.remove(empty.map_or(self.list.len() - 1, |i| i + 1));
        }
        changed
    }

    /// `key` was in a session of `id` with this machine at `now_unix`, at `addrs` (as its machine advertised them): it
    /// goes first among that domain's people, with these addresses if any were given. A new person with no address
    /// isn't kept (nothing could ask it), nor anyone in a domain not remembered. Past [`MAX_PEOPLE`] the one seen
    /// longest ago goes. Whether anything changed.
    pub fn note(&mut self, id: &DomainId, key: MemberKey, addrs: &[SocketAddr], now_unix: u64) -> bool {
        let Some(d) = self.list.iter_mut().find(|d| d.id == *id) else { return false };
        let addrs: Vec<SocketAddr> = addrs.iter().copied().take(MAX_ADDRS).collect();
        let at = d.people.iter().position(|p| p.key == key);
        let mut p = match at {
            Some(i) => d.people.remove(i),
            None if addrs.is_empty() => return false,
            None => Person::unknown(key),
        };
        let changed = at != Some(0) || (!addrs.is_empty() && p.addrs != addrs) || p.seen_unix != now_unix;
        if !addrs.is_empty() {
            p.addrs = addrs;
        }
        p.seen_unix = now_unix;
        d.people.insert(0, p);
        d.people.truncate(MAX_PEOPLE);
        changed
    }

    /// This machine joined `key` at `addr`, in a session of `id` ([`crate::recent::Recent::reached`]): kept if `id` is
    /// here and its machine doesn't list it. Whether anything changed.
    pub fn reached(&mut self, id: &DomainId, key: MemberKey, addr: SocketAddr, now_unix: u64) -> bool {
        let Some(d) = self.list.iter_mut().find(|d| d.id == *id) else { return false };
        if let Some(p) = d.people.iter_mut().find(|p| p.key == key) {
            return keep_reached(&mut p.reached, &p.addrs, addr);
        }
        d.people.insert(0, Person { reached: Some(addr), seen_unix: now_unix, ..Person::unknown(key) });
        d.people.truncate(MAX_PEOPLE);
        true
    }

    /// `key` was removed from `id` for cause (an admin's kick, the game's split): it is no longer one of its people, so
    /// its cards don't stand for the domain, until it is noted there again. Whether anything changed.
    pub fn removed(&mut self, id: &DomainId, key: MemberKey) -> bool {
        let Some(d) = self.list.iter_mut().find(|d| d.id == *id) else { return false };
        let n = d.people.len();
        d.people.retain(|p| p.key != key);
        d.people.len() != n
    }

    /// Drop `id` (the Domains list's Forget). Whether it was there.
    pub fn forget(&mut self, id: &DomainId) -> bool {
        let n = self.list.len();
        self.list.retain(|d| d.id != *id);
        self.list.len() != n
    }

    /// Whether what a session of `id` says of who is in it counts here, `how` being how this machine came into it: for a
    /// domain saved here only if it was opened from that save. An id is a claim that anyone who has seen a card can copy.
    fn counts(&self, id: &DomainId, how: How) -> bool {
        how == How::Saved || self.get(id).is_none_or(|d| !d.saved)
    }

    /// Whether `key` is one of `id`'s people: the only signer whose card may stand for a session of that remembered
    /// domain (@engine-architect's rule).
    pub fn vouches(&self, id: &DomainId, key: MemberKey) -> bool {
        self.get(id).is_some_and(|d| d.people.iter().any(|p| p.key == key))
    }
}

/// The remembered domains as the browser keeps them, and whether they changed since the file was last written.
#[derive(Default)]
pub struct Store {
    pub domains: Domains,
    changed: bool,
    me: Option<MemberKey>,
}

impl Store {
    /// The domains in `dir`'s file, for this machine `me` (never kept among a domain's people).
    pub fn load(dir: &Path, me: Option<MemberKey>) -> Store {
        let domains = Domains::load(dir).unwrap_or_else(|e| {
            crate::err!("domains: couldn't read {}: {e}; starting with none remembered", dir.join(FILE).display());
            Domains::default()
        });
        Store { domains, changed: false, me }
    }

    /// [`Domains::admitted`].
    pub fn admitted(&mut self, id: DomainId, label: &str, line: Option<[u8; 32]>, saved: bool, now_unix: u64) {
        self.changed |= self.domains.admitted(id, label, line, saved, now_unix);
    }

    /// [`Domains::note`], unless `key` is this machine's or the session doesn't count ([`Domains::counts`]).
    pub fn note(&mut self, id: &DomainId, key: MemberKey, addrs: &[SocketAddr], how: How, now_unix: u64) {
        if Some(key) != self.me && self.domains.counts(id, how) {
            self.changed |= self.domains.note(id, key, addrs, now_unix);
        }
    }

    /// [`Domains::reached`], as [`Store::note`].
    pub fn reached(&mut self, id: &DomainId, key: MemberKey, addr: SocketAddr, how: How, now_unix: u64) {
        if Some(key) != self.me && self.domains.counts(id, how) {
            self.changed |= self.domains.reached(id, key, addr, now_unix);
        }
    }

    /// Take in what sessions noted before this store was installed: each domain as admitted then, and its people.
    fn take_in(&mut self, early: Domains) {
        for d in early.list.into_iter().rev() {
            self.admitted(d.id, &d.label, d.line, d.saved, d.admitted_unix);
            let how = if d.saved { How::Saved } else { How::Welcomed };
            for p in d.people.iter().rev() {
                self.note(&d.id, p.key, &p.addrs, how, p.seen_unix);
                if let Some(a) = p.reached {
                    self.reached(&d.id, p.key, a, how, p.seen_unix);
                }
            }
        }
    }

    /// A UI confirmation expires if this world was saved or revisited.
    pub(crate) fn forget_visit(&mut self, id: DomainId, then: u64) -> bool {
        if self.domains.get(&id).is_none_or(|d| d.saved || d.admitted_unix != then) {
            return false;
        }
        self.forget(&id);
        true
    }

    /// [`Domains::forget`].
    pub fn forget(&mut self, id: &DomainId) {
        self.changed |= self.domains.forget(id);
    }
}

/// Write `store`'s file if anything changed since the last write; a failed write is said and tried again later. The
/// store is locked only to copy it: the simulation thread notes into it, and never waits for the disk.
pub fn save_if_changed(store: &Mutex<Store>, dir: &Path) {
    let domains = {
        let mut s = store.lock().unwrap_or_else(|e| e.into_inner());
        if !std::mem::take(&mut s.changed) {
            return;
        }
        s.domains.clone()
    };
    if let Err(e) = domains.save(dir) {
        crate::err!("domains: couldn't write {}: {e}", dir.join(FILE).display());
        store.lock().unwrap_or_else(|e| e.into_inner()).changed = true;
    }
}

/// Where sessions note: the browser's store while one runs. Until then `early` holds what they said, and the browser's
/// start takes it in: the first session (the home, or a joined invite) starts before the browser does. `fresh`: the
/// worlds opened here that aren't saved and that nobody else has been in yet.
struct Kept {
    store: Option<Arc<Mutex<Store>>>,
    early: Domains,
    fresh: Domains,
}

impl Kept {
    const fn new() -> Kept {
        Kept { store: None, early: Domains { list: Vec::new() }, fresh: Domains { list: Vec::new() } }
    }

    fn install(&mut self, store: Arc<Mutex<Store>>) {
        let early = std::mem::take(&mut self.early);
        store.lock().unwrap_or_else(|e| e.into_inner()).take_in(early);
        self.store = Some(store);
    }

    fn admitted(&mut self, id: DomainId, label: &str, line: Option<[u8; 32]>, how: How, now_unix: u64) {
        let saved = how == How::Saved;
        if how == How::Fresh {
            self.fresh.admitted(id, label, line, saved, now_unix);
            return;
        }
        match &self.store {
            Some(s) => s.lock().unwrap_or_else(|e| e.into_inner()).admitted(id, label, line, saved, now_unix),
            None => {
                self.early.admitted(id, label, line, saved, now_unix);
            }
        }
    }

    fn note(&mut self, id: &DomainId, key: MemberKey, addrs: &[SocketAddr], how: How, now_unix: u64) {
        let me = self.store.as_ref().and_then(|s| s.lock().unwrap_or_else(|e| e.into_inner()).me);
        if me == Some(key) {
            return;
        }
        // Someone else is in a world opened here that isn't saved: remembered from now on.
        if !addrs.is_empty()
            && let Some(i) = self.fresh.list.iter().position(|d| d.id == *id)
        {
            let d = self.fresh.list.remove(i);
            self.admitted(d.id, &d.label, d.line, How::Welcomed, d.admitted_unix);
        }
        match &self.store {
            Some(s) => s.lock().unwrap_or_else(|e| e.into_inner()).note(id, key, addrs, how, now_unix),
            None if self.early.counts(id, how) => {
                self.early.note(id, key, addrs, now_unix);
            }
            None => {}
        }
    }

    fn reached(&mut self, id: &DomainId, key: MemberKey, addr: SocketAddr, how: How, now_unix: u64) {
        match &self.store {
            Some(s) => s.lock().unwrap_or_else(|e| e.into_inner()).reached(id, key, addr, how, now_unix),
            None if self.early.counts(id, how) => {
                self.early.reached(id, key, addr, now_unix);
            }
            None => {}
        }
    }

    fn removed(&mut self, id: &DomainId, key: MemberKey, how: How) {
        match &self.store {
            Some(s) => {
                let mut s = s.lock().unwrap_or_else(|e| e.into_inner());
                if s.domains.counts(id, how) {
                    s.changed |= s.domains.removed(id, key);
                }
            }
            None if self.early.counts(id, how) => {
                self.early.removed(id, key);
            }
            None => {}
        }
    }
}

static KEPT: Mutex<Kept> = Mutex::new(Kept::new());

fn kept() -> std::sync::MutexGuard<'static, Kept> {
    KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Sessions note into `store` from now on (the browser's start), which takes in what they noted before.
pub fn install(store: Arc<Mutex<Store>>) {
    kept().install(store);
}

/// No store from now on, if `store` is the one installed (the browser's end).
pub fn uninstall_if(store: &Arc<Mutex<Store>>) {
    let mut k = kept();
    if k.store.as_ref().is_some_and(|x| Arc::ptr_eq(x, store)) {
        k.store = None;
    }
}

/// This machine is in a session of `id`, having come in by `how`. Memory only.
pub fn admitted(id: DomainId, label: &str, line: Option<[u8; 32]>, how: How) {
    kept().admitted(id, label, line, how, crate::net::unix_now());
}

/// `key` was removed from the session of `id` this machine is in, by `how`, for cause ([`Domains::removed`]). Memory only.
pub fn removed(id: &DomainId, key: MemberKey, how: How) {
    kept().removed(id, key, how);
}

/// The hook of a session of `id`, which this machine came into by `how`, learned `key`'s addresses: one of its people
/// now, if that session counts ([`Domains::counts`]). Memory only (the simulation thread calls it).
pub fn note(id: &DomainId, key: MemberKey, addrs: &[SocketAddr], how: How) {
    kept().note(id, key, addrs, how, crate::net::unix_now());
}

/// This machine joined `key` at `addr`, and is in a session of `id` with it, having come in by `how`
/// ([`Domains::reached`], as [`note`]).
pub fn reached(id: &DomainId, key: MemberKey, addr: SocketAddr, how: How) {
    kept().reached(id, key, addr, how, crate::net::unix_now());
}

type Registration = (DomainId, Option<[u8; 32]>);

/// The domains this machine is in now (a session of each runs here), with how many of its sessions: the Domains
/// list's "joined now".
static JOINED: Mutex<BTreeMap<Registration, usize>> = Mutex::new(BTreeMap::new());

/// While held, a session of this domain runs on this machine ([`joined`]); dropped with the session.
#[derive(Debug)]
pub struct Joined(Registration);

impl Drop for Joined {
    fn drop(&mut self) {
        let mut j = JOINED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = j.get_mut(&self.0) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                j.remove(&self.0);
            }
        }
    }
}

/// A session of `id` runs on this machine until the guard drops.
pub fn joined(id: DomainId) -> Joined {
    register((id, None))
}

pub(crate) fn joined_on(id: DomainId, line: [u8; 32]) -> Joined {
    register((id, Some(line)))
}

fn register(key: Registration) -> Joined {
    *JOINED.lock().unwrap_or_else(|e| e.into_inner()).entry(key).or_default() += 1;
    Joined(key)
}

/// Resolve only lines for sessions actually running here. A card's claim alone
/// cannot establish membership, or tell us which session is our home.
pub(crate) fn on_line(line: [u8; 32]) -> Option<DomainId> {
    let guard = JOINED.lock().unwrap_or_else(|e| e.into_inner());
    let mut ids = guard.keys().filter_map(|&(id, l)| (l == Some(line)).then_some(id));
    let id = ids.next()?;
    ids.next().is_none().then_some(id)
}

/// The domains a session of which runs on this machine now.
pub fn joined_now() -> BTreeSet<DomainId> {
    JOINED.lock().unwrap_or_else(|e| e.into_inner()).keys().map(|&(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn person(k: u8, a: &str, seen: u64) -> Person {
        Person { key: MemberKey([k; 32]), addrs: vec![at(a)], reached: None, seen_unix: seen }
    }

    #[test]
    fn remembered_domains_round_trip_through_their_file_text() {
        let d = Domains {
            list: vec![
                Domain {
                    id: [1; 16],
                    label: "Sam's \"place\" \\ home".into(),
                    admitted_unix: 9,
                    line: Some([5; 32]),
                    saved: false,
                    people: vec![
                        Person {
                            key: MemberKey([7; 32]),
                            addrs: vec![at("192.168.1.20:24642"), at("[fd7a::1]:24642")],
                            reached: Some(at("203.0.113.9:24642")),
                            seen_unix: 9,
                        },
                        person(8, "198.51.100.3:24642", 3),
                    ],
                },
                Domain { id: [2; 16], label: String::new(), admitted_unix: 4, line: None, saved: true, people: vec![] },
            ],
        };
        let text = d.to_text();
        assert_eq!(Domains::from_text(&text), d);
        assert!(!text.contains("host") && !text.contains("server"), "{text}");
    }

    #[test]
    fn a_file_with_strange_lines_keeps_what_it_can() {
        let (id, k) = ("01".repeat(16), "07".repeat(32));
        let text = format!(
            "junk\n[[domain.person]]\nkey = \"{k}\"\naddresses = \"10.0.0.9:9\"\n\
             [[domain]]\nlabel = \"no id\"\n\
             [[domain]]\nid = \"{id}\"\nlabel = \"A\"\nadmitted = soon\ncolour = \"red\"\n\
             [[domain.person]]\naddresses = \"10.0.0.1:1\"\n\
             [[domain.person]]\nkey = \"{k}\"\naddresses = \"x 10.0.0.2:2\"\n\
             [[domain.person]]\nkey = \"{k}\"\naddresses = \"10.0.0.3:3\"\n\
             [[domain]]\nid = \"{id}\"\nlabel = \"again\"\n[other]\nid = \"{id}\"\n"
        );
        let d = Domains::from_text(&text);
        let want = Domain {
            id: [1; 16],
            label: "A".into(),
            admitted_unix: 0,
            line: None,
            saved: false,
            people: vec![Person {
                key: MemberKey([7; 32]),
                addrs: vec![at("10.0.0.2:2")],
                reached: None,
                seen_unix: 0,
            }],
        };
        assert_eq!(d.list, vec![want], "no id dropped, no key dropped, a person and a domain kept once");
    }

    #[test]
    fn an_admitted_domain_goes_first_keeps_its_people_and_the_oldest_goes() {
        let mut d = Domains::default();
        for i in 0..MAX_DOMAINS as u8 + 2 {
            assert!(d.admitted([i; 16], &format!("D{i}"), None, false, u64::from(i)));
        }
        assert_eq!(d.list.len(), MAX_DOMAINS);
        assert_eq!(d.list[0].id, [MAX_DOMAINS as u8 + 1; 16], "the newest first");
        assert!(d.get(&[0; 16]).is_none() && d.get(&[1; 16]).is_none(), "the oldest went");
        assert!(d.note(&[5; 16], MemberKey([1; 32]), &[at("10.0.0.1:1")], 50));
        assert!(d.admitted([5; 16], "D5 renamed", Some([3; 32]), false, 60));
        assert_eq!(d.list[0].label, "D5 renamed");
        assert_eq!(d.list[0].people.len(), 1, "readmitted, it keeps its people");
        assert!(!d.admitted([5; 16], "D5 renamed", Some([3; 32]), false, 60), "the same again changes nothing");
        assert!(d.forget(&[5; 16]) && !d.forget(&[5; 16]));
        assert!(d.get(&[5; 16]).is_none());
        let long = "é".repeat(MAX_LABEL);
        d.admitted([9; 16], &long, None, false, 70);
        assert!(d.list[0].label.len() <= MAX_LABEL, "a label is bounded on a character boundary");
    }

    #[test]
    fn a_domain_keeps_its_eight_most_recently_seen_people_and_vouches_for_them_only() {
        let mut d = Domains::default();
        let id = [1; 16];
        assert!(!d.note(&id, MemberKey([1; 32]), &[at("10.0.0.1:1")], 1), "not remembered: nobody kept");
        d.admitted(id, "A", None, false, 1);
        assert!(!d.note(&id, MemberKey([1; 32]), &[], 1), "a new person with no address isn't kept");
        for i in 0..MAX_PEOPLE as u8 + 2 {
            assert!(d.note(&id, MemberKey([i; 32]), &[at(&format!("10.0.0.{i}:24642"))], u64::from(i)));
        }
        let people = &d.get(&id).unwrap().people;
        assert_eq!(people.len(), MAX_PEOPLE);
        assert_eq!(people[0].key, MemberKey([MAX_PEOPLE as u8 + 1; 32]), "the most recently seen first");
        assert!(d.vouches(&id, MemberKey([5; 32])));
        assert!(!d.vouches(&id, MemberKey([0; 32])) && !d.vouches(&id, MemberKey([1; 32])), "the longest unseen went");
        assert!(!d.vouches(&[2; 16], MemberKey([5; 32])), "another domain's people aren't this one's");
        // Seen again with no address: it goes first and keeps its addresses.
        assert!(d.note(&id, MemberKey([5; 32]), &[], 100));
        let p = &d.get(&id).unwrap().people[0];
        assert_eq!((p.key, p.addrs.clone()), (MemberKey([5; 32]), vec![at("10.0.0.5:24642")]));
    }

    /// Where this machine joined one of a domain's people is kept with them, also when noted before the browser's start,
    /// and never makes a domain or this machine one of the list.
    #[test]
    fn the_address_joined_at_is_kept_with_the_domain_s_person() {
        let (id, k, me) = ([1; 16], MemberKey([5; 32]), MemberKey([9; 32]));
        let (home, open) = (at("10.0.0.5:24642"), at("203.0.113.9:24642"));
        let mut early = Kept::new();
        early.reached(&id, k, open, How::Welcomed, 1);
        assert!(early.early.list.is_empty(), "no domain, nothing kept");
        early.admitted(id, "Sam's home", None, How::Welcomed, 1);
        early.note(&id, k, &[home], How::Welcomed, 1);
        early.reached(&id, k, open, How::Welcomed, 1);
        early.reached(&id, me, open, How::Welcomed, 1);
        let store = Arc::new(Mutex::new(Store { me: Some(me), ..Store::default() }));
        early.install(store.clone());
        early.note(&id, k, &[home], How::Welcomed, 2);
        let s = store.lock().unwrap();
        let people = &s.domains.get(&id).expect("the domain").people;
        assert_eq!(people.len(), 1, "{people:?}");
        assert_eq!(people[0].known(), vec![open, home]);
        assert_eq!(Domains::from_text(&s.domains.to_text()), s.domains);
    }

    /// (@engine-architect's High on b0d1fed41) A world opened here that isn't saved is remembered only once someone else
    /// has been in it, so visits to the built-ins never push a friend's domain out. Red with it remembered at once.
    #[test]
    fn an_unsaved_world_is_remembered_only_once_someone_else_has_been_in_it() {
        let friend = [0xf0; 16];
        let me = MemberKey([9; 32]);
        let store = Arc::new(Mutex::new(Store { me: Some(me), ..Store::default() }));
        let mut kept = Kept::new();
        kept.install(store.clone());
        kept.admitted(friend, "Sam's domain", None, How::Welcomed, 1);
        kept.note(&friend, MemberKey([5; 32]), &[at("10.0.0.5:1")], How::Welcomed, 1);
        for i in 0..MAX_DOMAINS as u8 {
            kept.admitted([i; 16], "Ana's domain", None, How::Fresh, 10 + u64::from(i));
        }
        let ids = || store.lock().unwrap().domains.list.iter().map(|d| d.id).collect::<Vec<_>>();
        assert_eq!(ids(), [friend], "32 visits to the built-ins leave only the friend's domain");
        kept.note(&[3; 16], me, &[at("10.0.0.9:1")], How::Welcomed, 98);
        assert_eq!(ids(), [friend], "this machine itself is nobody else");
        kept.note(&[3; 16], MemberKey([6; 32]), &[at("192.0.2.6:1")], How::Welcomed, 99);
        assert_eq!(ids(), [[3; 16], friend], "one someone else came into is remembered");
        assert!(store.lock().unwrap().domains.vouches(&[3; 16], MemberKey([6; 32])));
    }

    /// Full, a domain that isn't saved here and has no people goes first; else the oldest. Never the one just admitted.
    #[test]
    fn a_full_list_drops_an_empty_domain_before_one_with_people() {
        let mut d = Domains::default();
        for i in 0..MAX_DOMAINS as u8 {
            d.admitted([i; 16], "D", None, i == 1, u64::from(i));
            if i != 1 && i != 7 {
                d.note(&[i; 16], MemberKey([i; 32]), &[at("10.0.0.1:1")], u64::from(i));
            }
        }
        d.admitted([90; 16], "new", None, false, 90);
        assert!(d.get(&[7; 16]).is_none() && d.get(&[0; 16]).is_some(), "the empty one, not the oldest");
        assert!(d.get(&[1; 16]).is_some(), "the home, empty too, stays");
        d.note(&[90; 16], MemberKey([1; 32]), &[at("10.0.0.1:1")], 90);
        d.admitted([91; 16], "newer", None, false, 91);
        assert!(d.get(&[0; 16]).is_none() && d.list[0].id == [91; 16], "then the oldest, never the new one");
        assert_eq!(d.list.len(), MAX_DOMAINS);
    }

    /// (@engine-architect's Medium 1) Someone removed for cause no longer vouches for the domain, until noted again.
    #[test]
    fn a_person_removed_for_cause_no_longer_vouches() {
        let (id, sam) = ([1; 16], MemberKey([5; 32]));
        let mut kept = Kept::new();
        kept.admitted(id, "A", None, How::Welcomed, 1);
        kept.note(&id, sam, &[at("10.0.0.5:1")], How::Welcomed, 1);
        kept.removed(&id, sam, How::Welcomed);
        assert!(!kept.early.vouches(&id, sam), "before the browser starts");
        kept.note(&id, sam, &[at("10.0.0.5:1")], How::Welcomed, 2);
        let store = Arc::new(Mutex::new(Store::default()));
        kept.install(store.clone());
        assert!(store.lock().unwrap().domains.vouches(&id, sam), "let in again");
        store.lock().unwrap().changed = false;
        kept.removed(&id, sam, How::Welcomed);
        let s = store.lock().unwrap();
        assert!(!s.domains.vouches(&id, sam) && s.changed, "and after, and the file is written again");
        assert!(s.domains.get(&id).is_some(), "the domain itself stays");
    }

    /// Whoever has seen the home's card can open a domain with its id. In such a copy nobody becomes one of the home's
    /// people, nobody stops being one, and the home keeps its name and line: also when the copy is the first session of a
    /// run, before the browser starts. A visitor to the home itself counts. Red before: the stranger's card stood under
    /// the home without a warning, for good.
    #[test]
    fn a_player_met_only_in_a_copy_of_the_home_isnt_one_of_its_people() {
        let (home, visitor, stranger) = ([1; 16], MemberKey([5; 32]), MemberKey([6; 32]));
        let copy = |kept: &mut Kept| {
            kept.admitted(home, "Mallory's", Some([9; 32]), How::Welcomed, 60);
            kept.note(&home, stranger, &[at("192.0.2.6:1")], How::Welcomed, 60);
            kept.reached(&home, stranger, at("203.0.113.6:1"), How::Welcomed, 60);
            kept.removed(&home, visitor, How::Welcomed);
        };
        let own = |kept: &mut Kept| {
            kept.admitted(home, "Home", Some([3; 32]), How::Saved, 50);
            kept.note(&home, visitor, &[at("192.0.2.5:1")], How::Saved, 50);
        };
        let right = |d: &Domains, when: &str| {
            let h = d.get(&home).expect(when);
            assert_eq!((h.label.as_str(), h.line), ("Home", Some([3; 32])), "{when}");
            assert!(d.vouches(&home, visitor) && !d.vouches(&home, stranger), "{when}: {:?}", h.people);
        };
        let mut kept = Kept::new();
        own(&mut kept);
        copy(&mut kept);
        right(&kept.early, "before the browser starts");
        let store = Arc::new(Mutex::new(Store::default()));
        kept.install(store.clone());
        copy(&mut kept);
        right(&store.lock().unwrap().domains, "after");
        // The next run starts in the copy.
        let mut next = Kept::new();
        copy(&mut next);
        next.install(store.clone());
        right(&store.lock().unwrap().domains, "the next run");
        // Someone who comes to the home later counts from then on.
        next.note(&home, stranger, &[at("192.0.2.6:1")], How::Saved, 70);
        assert!(store.lock().unwrap().domains.vouches(&home, stranger));
    }

    /// The first session opens before the browser starts: what it noted by then is in the store once the browser
    /// installs it, beside what the file held, and later notes go straight in. Red with nothing held: the home a
    /// player opens the game into would never be remembered, nor anyone who joined it.
    #[test]
    fn what_sessions_noted_before_the_browser_started_is_kept() {
        let at = |n: u8| -> Vec<SocketAddr> { vec![format!("10.0.0.{n}:1").parse().unwrap()] };
        let (home, old) = ([1; 16], [2; 16]);
        let me = MemberKey([9; 32]);
        let mut kept = Kept::new();
        kept.admitted(home, "Home", Some([3; 32]), How::Saved, 50);
        kept.note(&home, MemberKey([5; 32]), &at(5), How::Saved, 51);
        kept.note(&home, me, &at(9), How::Saved, 52);
        let mut store = Store { me: Some(me), ..Store::default() };
        store.domains.admitted(old, "Old", None, false, 10);
        store.domains.admitted(home, "Home", None, false, 5);
        store.domains.note(&home, MemberKey([4; 32]), &at(4), 6);
        let store = Arc::new(Mutex::new(store));
        kept.install(store.clone());
        kept.note(&home, MemberKey([6; 32]), &at(6), How::Saved, 60);
        let s = store.lock().unwrap();
        assert_eq!(s.domains.list.iter().map(|d| (d.id, d.admitted_unix)).collect::<Vec<_>>(), [(home, 50), (old, 10)]);
        let people: Vec<u8> = s.domains.get(&home).unwrap().people.iter().map(|p| p.key.0[0]).collect();
        assert_eq!(people, [6, 5, 4], "later, early and the file's own; never this machine (9)");
        assert!(s.changed, "so the browser writes it");
        assert!(kept.early.list.is_empty());
    }

    #[test]
    fn atlas_can_only_forget_the_same_unsaved_visit() {
        let mut store = Store::default();
        store.admitted([1; 16], "One", None, true, 100);
        store.admitted([2; 16], "Two", None, false, 200);
        assert!(!store.forget_visit([1; 16], 100));
        assert!(!store.forget_visit([2; 16], 199));
        assert!(store.forget_visit([2; 16], 200));
        assert!(store.domains.get(&[1; 16]).is_some());
        assert!(store.domains.get(&[2; 16]).is_none());
    }

    #[test]
    fn atlas_tracks_each_line_until_its_last_guard_drops() {
        let id = [0xe5; 16];
        let line = [0xf7; 32];
        let a = joined_on(id, line);
        let b = joined_on(id, line);
        let _other = joined_on(id, [0xf8; 32]);
        let ambiguous = joined_on([0x62; 16], line);
        assert_eq!(on_line(line), None);
        drop(ambiguous);
        drop(a);
        assert_eq!(on_line(line), Some(id));
        drop(b);
        assert_eq!(on_line(line), None);
        assert!(joined_now().contains(&id));
    }

    /// A domain is joined while any of its sessions' guards is held here.
    #[test]
    fn a_domain_is_joined_while_one_of_its_sessions_runs() {
        let id = [0xd1; 16];
        let a = joined(id);
        let b = joined(id);
        assert!(joined_now().contains(&id));
        drop(a);
        assert!(joined_now().contains(&id), "one session still runs");
        drop(b);
        assert!(!joined_now().contains(&id));
    }

    #[test]
    fn the_store_never_keeps_this_machine_and_writes_only_after_a_change() {
        let dir = std::env::temp_dir().join(format!("pe-app-domains-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let me = MemberKey([9; 32]);
        let s = Mutex::new(Store::load(&dir, Some(me)));
        save_if_changed(&s, &dir);
        assert!(!dir.join(FILE).exists(), "nothing changed, nothing written");
        s.lock().unwrap().admitted([1; 16], "A", None, false, 1);
        s.lock().unwrap().note(&[1; 16], me, &[at("10.0.0.9:24642")], How::Welcomed, 1);
        s.lock().unwrap().note(&[1; 16], MemberKey([2; 32]), &[at("10.0.0.2:24642")], How::Welcomed, 2);
        save_if_changed(&s, &dir);
        let back = Domains::load(&dir).unwrap();
        assert_eq!(back.list.len(), 1);
        assert_eq!(back.list[0].people.iter().map(|p| p.key).collect::<Vec<_>>(), [MemberKey([2; 32])], "not me");
        // A write that fails (a folder stands where the temporary file goes) is tried again.
        let tmp = dir.join(format!("{FILE}.tmp"));
        std::fs::create_dir_all(&tmp).unwrap();
        s.lock().unwrap().note(&[1; 16], MemberKey([3; 32]), &[at("10.0.0.3:24642")], How::Welcomed, 3);
        save_if_changed(&s, &dir);
        std::fs::remove_dir_all(&tmp).unwrap();
        save_if_changed(&s, &dir);
        assert_eq!(Domains::load(&dir).unwrap().list[0].people.len(), 2, "written once it can be");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
