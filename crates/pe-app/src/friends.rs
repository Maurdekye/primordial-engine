//! The friends list (the user, 2026-12-22): adding someone is a one-way grant. It takes effect at once, with nothing for
//! the other to accept, and either player can take their own back at any time. What a grant allows is asked of the list
//! of the player who gave it, on their own machine: there is no server, and no list is ever shared.
//!
//! - **The file:** `friends.toml` beside the identity, this machine's own. It holds the friends, each with a name of the
//!   player's own for them, and the players who said they added this one. A file that can't be read, or that isn't whole,
//!   is never written over; nobody is told anything, and the list can't be changed until it can be read.
//! - **The secret:** adding someone draws a random secret for the two of them, and their game is told it, so that later
//!   it can show it was added before anything answers it. Removing them forgets it.
//! - **Telling the other game:** while the two are in a domain together, each game tells the other, over the link
//!   between them, whether its player has added the other ([`note_for`](Friends::note_for), [`Friends::told`];
//!   transport.md 6.11). Until then neither can know. It is the other's own word: it only ever gives this machine
//!   something to try, and gives them nothing here.
//! - **Someone adding you** shows as a line in Kin, which can be hidden. Someone removing you just takes the line away.
//! - **Mutual** is both at once. Nothing needs it.
//! - **A confidant** is a friend this player marks as one, on this machine alone. A domain can give them another role than a
//!   friend (guest rights): in one where both are, this machine's entry then names them as this player's friend or confidant
//!   ([`relation`]), and every game there can read it, theirs too. Taking them off the list takes the mark away.
//!
//! The simulation thread only changes memory here; the browser's thread writes what it learned ([`save_if_changed`]). A
//! change the player makes is written before it counts.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pe_seams::MemberKey;

use crate::player_name::clean;
use crate::recent::{MAX_ADDRS, hex32, keep_reached, known, reached_line, unhex32};

/// The file's name in the data folder.
pub const FILE: &str = "friends.toml";
/// The most friends (the user was told, 2026-12-22).
pub const MAX_FRIENDS: usize = 64;
/// The most players kept who added this one, besides this player's own friends and the lines they hid.
pub const MAX_ADDED_ME: usize = 32;
/// The most hidden lines kept. Only this player hides one, so a crowd of strangers can't push them out.
pub const MAX_HIDDEN: usize = 256;

/// How the file's first line begins, and its last line: one without both isn't whole (a power cut, a full disk).
const HEAD: &str = "# Primordial Engine: your friends";
const END: &str = "# The end of the list.";

/// [`Friend::seen_unix`] moves at most this often (s), so a long evening together doesn't keep writing the file.
const SEEN_EVERY: u64 = 6 * 3600;

/// What two games share once one player added the other.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Secret(pub [u8; 32]);

/// Never its bytes: logs are shared.
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl Secret {
    fn random() -> Result<Secret, String> {
        let mut b = [0; 32];
        pe_net_crypto::random::os().fill(&mut b).map_err(|_| "this PC gave no random numbers".to_string())?;
        Ok(Secret(b))
    }
}

/// A player this one added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Friend {
    pub key: MemberKey,
    /// This player's own name for them, never sent.
    pub own_name: Option<String>,
    /// The name they last went by.
    pub name: Option<String>,
    pub secret: Secret,
    /// This player's confidant (module doc).
    pub confidant: bool,
    /// The addresses their machine last listed, and where this machine last joined them, as [`crate::recent::Player`]'s.
    pub addrs: Vec<SocketAddr>,
    pub reached: Option<SocketAddr>,
    /// When this machine last had a link to theirs, or added them (unix s), give or take [`SEEN_EVERY`].
    pub seen_unix: u64,
}

/// A player who said they added this one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddedMe {
    pub key: MemberKey,
    pub name: Option<String>,
    /// `None`: they took it back. Kept only while `hidden`, so adding again doesn't bring the line back.
    pub secret: Option<Secret>,
    /// This player hid the line.
    pub hidden: bool,
}

/// The list (module doc).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Friends {
    /// The friends, the newest last.
    pub list: Vec<Friend>,
    /// Who added this player, the newest last.
    pub added_me: Vec<AddedMe>,
}

/// One person as Kin shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub key: MemberKey,
    /// What to call them: this player's own name for them, else the one they go by, else "Player 3fa2c1d0".
    pub shown: String,
    /// The name they go by, if known, to show beside this player's own name for them.
    pub name: Option<String>,
    pub own_name: Option<String>,
    /// This player added them.
    pub friend: bool,
    /// ... and made them a confidant.
    pub confidant: bool,
    /// They added this player, as far as this machine was told. With `friend`: mutual.
    pub added_me: bool,
    /// The "Added you" line shows: they added this player, who hasn't added them nor hidden it.
    pub says_added: bool,
    /// Their game runs now, as far as this machine sees (crate::standing), and what they have open. Only of someone who
    /// added this player, whether or not this player added them.
    pub online: Option<crate::standing::Online>,
}

/// The people Kin lists besides those in the present domain.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kin {
    /// By name.
    pub friends: Vec<Person>,
    /// The others this player has been in a domain with: those whose "Added you" line shows, then the most recently
    /// seen.
    pub recent: Vec<Person>,
}

/// A note's first byte: what it is about, in this form.
const NOTE_FRIEND: u8 = 1;

impl Friends {
    pub fn friend(&self, key: &MemberKey) -> Option<&Friend> {
        self.list.iter().find(|f| f.key == *key)
    }

    /// Whether `key` said they added this player, and hasn't taken it back.
    pub fn is_added_by(&self, key: &MemberKey) -> bool {
        self.added_me.iter().any(|a| a.key == *key && a.secret.is_some())
    }

    /// Add `key`, with where to find them if this machine knows. Already a friend: nothing changes.
    fn add(&mut self, key: MemberKey, secret: Secret, from: Option<&crate::recent::Player>) -> Result<(), String> {
        if self.friend(&key).is_some() {
            return Ok(());
        }
        if self.list.len() >= MAX_FRIENDS {
            return Err(format!("your friends list is full ({MAX_FRIENDS}): remove someone first"));
        }
        self.list.push(Friend {
            key,
            own_name: None,
            name: from.and_then(|p| p.name.clone()),
            secret,
            confidant: false,
            addrs: from.map(|p| p.addrs.clone()).unwrap_or_default(),
            reached: from.and_then(|p| p.reached),
            seen_unix: crate::net::unix_now(),
        });
        Ok(())
    }

    /// What to tell `key`'s game now: that this player added them, with the secret, or that they haven't. Everyone in the
    /// domain is told one of the two, so a removal is said to whoever it concerns, and to nobody as one.
    pub fn note_for(&self, key: &MemberKey) -> Vec<u8> {
        match self.friend(key) {
            Some(f) => [&[NOTE_FRIEND, 1][..], &f.secret.0].concat(),
            None => vec![NOTE_FRIEND, 0],
        }
    }

    /// `from`'s game said `note` ([`Friends::note_for`]). One this build can't read is nothing. Whether anything changed.
    fn told(&mut self, from: MemberKey, note: &[u8]) -> bool {
        let secret = match note {
            [NOTE_FRIEND, 0] => None,
            [NOTE_FRIEND, 1, secret @ ..] => match <[u8; 32]>::try_from(secret) {
                Ok(s) => Some(Secret(s)),
                Err(_) => return false,
            },
            _ => return false,
        };
        let at = self.added_me.iter().position(|a| a.key == from);
        match (at, secret) {
            (Some(i), None) if self.added_me[i].hidden => std::mem::take(&mut self.added_me[i].secret).is_some(),
            (Some(i), None) => {
                self.added_me.remove(i);
                true
            }
            (Some(i), secret) => std::mem::replace(&mut self.added_me[i].secret, secret) != secret,
            (None, None) => false,
            (None, secret) => {
                self.added_me.push(AddedMe { key: from, name: None, secret, hidden: false });
                self.trim();
                true
            }
        }
    }

    /// At most [`MAX_ADDED_ME`] besides the friends, whose word a crowd of strangers can't push out, nor the lines this
    /// player hid (at most [`MAX_HIDDEN`]): the oldest go.
    fn trim(&mut self) {
        let friends: std::collections::BTreeSet<MemberKey> = self.list.iter().map(|f| f.key).collect();
        for (hidden, most) in [(false, MAX_ADDED_ME), (true, MAX_HIDDEN)] {
            let counts = |a: &AddedMe| a.hidden == hidden && !friends.contains(&a.key);
            let mut over = self.added_me.iter().filter(|a| counts(a)).count().saturating_sub(most);
            self.added_me.retain(|a| {
                let goes = over > 0 && counts(a);
                over -= usize::from(goes);
                !goes
            });
        }
    }

    /// Hide that `key` added this player. It moves to the end, so that [`Friends::trim`] lets go of the one hidden first,
    /// not of the one who added this player first.
    fn hide(&mut self, key: MemberKey) {
        if let Some(i) = self.added_me.iter().position(|a| a.key == key && !a.hidden) {
            let mut a = self.added_me.remove(i);
            a.hidden = true;
            self.added_me.push(a);
            self.trim();
        }
    }

    /// The people Kin lists, with `recent`.
    pub fn kin(&self, recent: &crate::recent::Recent) -> Kin {
        let person = |key: MemberKey, own_name: Option<&String>, kept: Option<&String>| {
            let name = crate::player_name::known(key).or_else(|| kept.cloned());
            let added = self.added_me.iter().find(|a| a.key == key && a.secret.is_some());
            let friend = self.friend(&key);
            let (confidant, friend) = (friend.is_some_and(|f| f.confidant), friend.is_some());
            Person {
                key,
                shown: own_name
                    .or(name.as_ref())
                    .cloned()
                    .unwrap_or_else(|| crate::leave::capitalized(crate::leave::player(key))),
                name,
                own_name: own_name.cloned(),
                friend,
                confidant,
                added_me: added.is_some(),
                says_added: !friend && added.is_some_and(|a| !a.hidden),
                online: None,
            }
        };
        let mut friends: Vec<Person> =
            self.list.iter().map(|f| person(f.key, f.own_name.as_ref(), f.name.as_ref())).collect();
        friends.sort_by_cached_key(|p| (p.shown.to_lowercase(), p.key));
        // Someone who added this player and has dropped off the recent players since is still a person to add back.
        let added = self.added_me.iter().rev().filter(|a| a.secret.is_some()).map(|a| (a.key, a.name.as_ref()));
        let seen = recent.list.iter().map(|p| (p.key, p.name.as_ref()));
        let mut others: Vec<Person> = Vec::new();
        for (key, name) in seen.chain(added) {
            if self.friend(&key).is_none() && !others.iter().any(|p| p.key == key) {
                others.push(person(key, None, name));
            }
        }
        others.sort_by_key(|p| !p.says_added);
        Kin { friends, recent: others }
    }

    /// The file's text.
    pub fn to_text(&self) -> String {
        let name = |k: &str, n: &Option<String>| n.as_ref().map(|n| format!("{k} = \"{n}\"\n")).unwrap_or_default();
        let mut t = format!(
            "{HEAD}, and who added you (the game writes this file). Keep it to yourself: the secrets in it let a game show \
             whose friend it is.\n",
        );
        for f in &self.list {
            let addrs: Vec<String> = f.addrs.iter().map(SocketAddr::to_string).collect();
            t.push_str(&format!(
                "\n[[friend]]\nkey = \"{}\"\nsecret = \"{}\"\n{}{}{}addresses = \"{}\"\n{}seen = {}\n",
                hex32(&f.key.0),
                hex32(&f.secret.0),
                if f.confidant { "confidant = true\n" } else { "" },
                name("own_name", &f.own_name),
                name("name", &f.name),
                addrs.join(" "),
                reached_line(f.reached),
                f.seen_unix,
            ));
        }
        for a in &self.added_me {
            t.push_str(&format!(
                "\n[[added_me]]\nkey = \"{}\"\n{}{}{}",
                hex32(&a.key.0),
                a.secret.map(|s| format!("secret = \"{}\"\n", hex32(&s.0))).unwrap_or_default(),
                name("name", &a.name),
                if a.hidden { "hidden = true\n" } else { "" },
            ));
        }
        t.push_str(&format!("\n{END}\n"));
        t
    }

    /// The list a file's text holds; an error if it isn't whole: without its first or last line, or with a player who has
    /// no valid key, or a friend no valid secret. What is lost would otherwise count as removed: their games would be told
    /// so, and the file written over. A table or a line this build doesn't know is dropped.
    pub fn from_text(text: &str) -> Result<Friends, String> {
        let damaged = || {
            format!(
                "{FILE} is damaged; to start a new list, move it out of the game's data folder and start the game again"
            )
        };
        if !text.starts_with(HEAD) || text.lines().rfind(|l| !l.trim().is_empty()).map(str::trim) != Some(END) {
            return Err(damaged());
        }
        let mut out = Friends::default();
        let mut tables: Vec<(&str, std::collections::BTreeMap<&str, &str>)> = Vec::new();
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                tables.push((line, Default::default()));
            } else if let (Some((_, t)), Some((k, v))) = (tables.last_mut(), line.split_once('=')) {
                let v = v.trim();
                t.insert(k.trim(), v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(v));
            }
        }
        for (what, t) in &tables {
            if !matches!(*what, "[[friend]]" | "[[added_me]]") {
                continue;
            }
            let hex = |k: &str| t.get(k).map(|v| unhex32(v).ok_or_else(damaged)).transpose();
            let name = |k: &str| t.get(k).and_then(|v| clean(v));
            let key = MemberKey(hex("key")?.ok_or_else(damaged)?);
            let secret = hex("secret")?.map(Secret);
            match (*what, secret) {
                ("[[friend]]", None) => return Err(damaged()),
                ("[[friend]]", Some(secret)) if out.friend(&key).is_none() => {
                    let addrs = t.get("addresses").copied().unwrap_or_default();
                    out.list.push(Friend {
                        key,
                        own_name: name("own_name"),
                        name: name("name"),
                        secret,
                        confidant: t.get("confidant") == Some(&"true"),
                        addrs: addrs.split_whitespace().filter_map(|a| a.parse().ok()).take(MAX_ADDRS).collect(),
                        reached: t.get("reached").and_then(|a| a.parse().ok()),
                        seen_unix: t.get("seen").and_then(|s| s.parse().ok()).unwrap_or(0),
                    });
                }
                ("[[added_me]]", secret) if !out.added_me.iter().any(|a| a.key == key) => {
                    let hidden = t.get("hidden") == Some(&"true");
                    if secret.is_some() || hidden {
                        out.added_me.push(AddedMe { key, name: name("name"), secret, hidden });
                    }
                }
                _ => {}
            }
        }
        out.trim();
        Ok(out)
    }

    /// The list in `dir`'s file; empty if there is no file.
    pub fn load(dir: &Path) -> Result<Friends, String> {
        match std::fs::read_to_string(dir.join(FILE)) {
            Ok(t) => Friends::from_text(&t),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Friends::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Write it to `dir`'s file: a temporary file, on the disk before it is renamed over the old one, so a power cut leaves
    /// one of the two whole. On Unix only its owner can read it, as the identity.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{FILE}.tmp"));
        // One left by an earlier run would keep the rights it was made with.
        let _ = std::fs::remove_file(&tmp);
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o.open(&tmp)?;
        io::Write::write_all(&mut f, self.to_text().as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, dir.join(FILE))
    }
}

impl Friend {
    /// Every address to look for them at, the likeliest first.
    pub fn known(&self) -> Vec<SocketAddr> {
        known(self.reached, &self.addrs)
    }
}

/// The list as this machine keeps it.
pub struct Store {
    friends: Friends,
    dir: PathBuf,
    /// This machine, never its own friend.
    me: Option<MemberKey>,
    /// Something learned isn't in the file yet.
    changed: bool,
    /// Why the file couldn't be read, so it is never written over.
    unreadable: Option<String>,
}

/// Moves with every change of whom this player has added, and with the store installed, so a session's hook knows when to
/// tell the others again without taking the store's lock.
static REVISION: AtomicU64 = AtomicU64::new(1);

/// See [`REVISION`].
pub fn revision() -> u64 {
    REVISION.load(Ordering::Acquire)
}

impl Store {
    /// The list in `dir`'s file, for this machine `me`.
    pub fn load(dir: &Path, me: Option<MemberKey>) -> Store {
        let (friends, unreadable) = match Friends::load(dir) {
            Ok(f) => (f, None),
            Err(e) => {
                crate::err!("friends: couldn't read {}: {e}. It is left as it is", dir.join(FILE).display());
                (Friends::default(), Some(format!("your friends list couldn't be read: {e}")))
            }
        };
        Store { friends, dir: dir.into(), me, changed: false, unreadable }
    }

    pub fn friends(&self) -> &Friends {
        &self.friends
    }

    /// The folder its file is in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Why the list is empty and can't be changed, if its file couldn't be read.
    pub fn unreadable(&self) -> Option<&str> {
        self.unreadable.as_deref()
    }

    /// [`Friends::told`]: memory only, never of this machine itself.
    pub fn told(&mut self, from: MemberKey, note: &[u8]) {
        if Some(from) != self.me && self.unreadable.is_none() {
            self.changed |= self.friends.told(from, note);
        }
    }

    /// A session learned `key`'s addresses; kept if they are a friend. Memory only.
    fn note(&mut self, key: MemberKey, addrs: &[SocketAddr]) {
        self.seen(key, crate::net::unix_now());
        let Some(f) = self.friends.list.iter_mut().find(|f| f.key == key) else { return };
        let addrs: Vec<SocketAddr> = addrs.iter().copied().take(MAX_ADDRS).collect();
        if !addrs.is_empty() && f.addrs != addrs {
            f.addrs = addrs;
            self.changed = true;
        }
    }

    /// This machine joined `key` at `addr`; kept if they are a friend. Memory only.
    pub(crate) fn reached(&mut self, key: MemberKey, addr: SocketAddr) {
        if let Some(f) = self.friends.list.iter_mut().find(|f| f.key == key) {
            self.changed |= keep_reached(&mut f.reached, &f.addrs, addr);
        }
    }

    /// This machine has a link to `key`'s; kept if they are a friend. Memory only.
    pub(crate) fn seen(&mut self, key: MemberKey, now_unix: u64) {
        if let Some(f) = self.friends.list.iter_mut().find(|f| f.key == key)
            && now_unix.abs_diff(f.seen_unix) >= SEEN_EVERY
        {
            (f.seen_unix, self.changed) = (now_unix, true);
        }
    }

    /// The names these players go by now, as this run has seen them, kept for the next ones.
    fn names(&mut self, seen: impl Fn(MemberKey) -> Option<String>) {
        let friends = self.friends.list.iter_mut().map(|f| (f.key, &mut f.name));
        let added = self.friends.added_me.iter_mut().map(|a| (a.key, &mut a.name));
        for (key, name) in friends.chain(added) {
            if let Some(now) = seen(key)
                && name.as_ref() != Some(&now)
            {
                *name = Some(now);
                self.changed = true;
            }
        }
    }
}

/// Held while the file is written, and never taken with a store's lock held: a player's change and what sessions learned
/// don't write over each other, and the simulation thread, which only takes the store's, never waits for the disk.
static WRITING: Mutex<()> = Mutex::new(());

pub(crate) fn locked(store: &Mutex<Store>) -> std::sync::MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(|e| e.into_inner())
}

/// A change of the player's: written first, and only then the list's. `f` runs on a copy, then on the list as it is by
/// then, which may have learned something meanwhile.
fn change(store: &Mutex<Store>, f: impl Fn(&mut Friends) -> Result<(), String>) -> Result<(), String> {
    let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let (now, dir) = {
        let s = locked(store);
        if let Some(why) = &s.unreadable {
            return Err(why.clone());
        }
        (s.friends.clone(), s.dir.clone())
    };
    let mut next = now.clone();
    f(&mut next)?;
    if next != now {
        next.save(&dir).map_err(|e| format!("your friends list couldn't be saved: {e}"))?;
        f(&mut locked(store).friends)?;
    }
    Ok(())
}

/// Add `key` as a friend: they may do what a grant allows from now on (module doc). `from`: what this machine knows of
/// them as a recent player.
pub fn add(store: &Mutex<Store>, key: MemberKey, from: Option<&crate::recent::Player>) -> Result<(), String> {
    if Some(key) == locked(store).me {
        return Err("that's you".into());
    }
    let secret = Secret::random()?;
    change(store, |f| f.add(key, secret, from))?;
    REVISION.fetch_add(1, Ordering::AcqRel);
    Ok(())
}

/// Take `key` off the list: the grant and its secret are gone. Whether they added this player is theirs, and stays.
pub fn remove(store: &Mutex<Store>, key: MemberKey) -> Result<(), String> {
    change(store, |f| {
        f.list.retain(|x| x.key != key);
        f.trim();
        Ok(())
    })?;
    REVISION.fetch_add(1, Ordering::AcqRel);
    Ok(())
}

/// This player's own name for a friend, never sent; nothing readable in `name` takes it off.
pub fn own_name(store: &Mutex<Store>, key: MemberKey, name: &str) -> Result<(), String> {
    change(store, |f| {
        let x = f.list.iter_mut().find(|x| x.key == key).ok_or("only a friend can have a name of yours")?;
        x.own_name = clean(name);
        Ok(())
    })
}

/// Make a friend this player's confidant, or no longer one. It counts wherever their role is looked up next.
pub fn confide(store: &Mutex<Store>, key: MemberKey, on: bool) -> Result<(), String> {
    change(store, |f| {
        let x = f.list.iter_mut().find(|x| x.key == key).ok_or("only a friend can be a confidant: add them first")?;
        x.confidant = on;
        Ok(())
    })?;
    REVISION.fetch_add(1, Ordering::AcqRel);
    Ok(())
}

/// Hide the line that says `key` added this player, for good (among the last [`MAX_HIDDEN`]).
pub fn hide(store: &Mutex<Store>, key: MemberKey) -> Result<(), String> {
    change(store, |f| {
        f.hide(key);
        Ok(())
    })
}

/// Write what the store learned since the last write, names included; a failed write is said and tried again later. The
/// store is locked only to copy it: the simulation thread notes into it, and never waits for the disk.
pub fn save_if_changed(store: &Mutex<Store>) {
    let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let (friends, dir) = {
        let mut s = locked(store);
        s.names(crate::player_name::seen);
        if s.unreadable.is_some() || !std::mem::take(&mut s.changed) {
            return;
        }
        (s.friends.clone(), s.dir.clone())
    };
    if let Err(e) = friends.save(&dir) {
        crate::err!("friends: couldn't write {}: {e}", dir.join(FILE).display());
        locked(store).changed = true;
    }
}

/// The browser's store, while one runs.
static STORE: Mutex<Option<Arc<Mutex<Store>>>> = Mutex::new(None);

/// Sessions read and note into `store` from now on (the browser's start).
pub fn install(store: Arc<Mutex<Store>>) {
    *STORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(store);
    REVISION.fetch_add(1, Ordering::AcqRel);
}

/// No store from now on, if `store` is the one installed (the browser's end).
pub fn uninstall_if(store: &Arc<Mutex<Store>>) {
    let mut s = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if s.as_ref().is_some_and(|x| Arc::ptr_eq(x, store)) {
        *s = None;
    }
}

/// The installed store.
pub fn installed() -> Option<Arc<Mutex<Store>>> {
    STORE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Test only: each machine's own store, since one process runs several.
#[cfg(test)]
pub(crate) static OF: Mutex<std::collections::BTreeMap<MemberKey, Arc<Mutex<Store>>>> =
    Mutex::new(std::collections::BTreeMap::new());

/// The store of this process's machine `me`.
pub(crate) fn store_of(me: MemberKey) -> Option<Arc<Mutex<Store>>> {
    #[cfg(test)]
    if let Some(s) = OF.lock().unwrap_or_else(|e| e.into_inner()).get(&me) {
        return Some(s.clone());
    }
    let _ = me;
    installed()
}

/// `from`'s game told this one, `me`, whether its player added this one. Memory only.
pub fn told(me: MemberKey, from: MemberKey, note: &[u8]) {
    if let Some(s) = store_of(me) {
        locked(&s).told(from, note);
    }
}

/// What `key` is to `me`'s player by their own list: the relation this machine's entries name (guest rights). A stranger
/// while the list can't be read.
pub fn relation(me: MemberKey, key: MemberKey) -> pe_seams::Relation {
    use pe_seams::Relation;
    store_of(me).map_or(Relation::Stranger, |s| match locked(&s).friends.friend(&key) {
        None => Relation::Stranger,
        Some(f) if f.confidant => Relation::Confidant,
        Some(_) => Relation::Friend,
    })
}

/// What `me` tells each of `to` now ([`Friends::note_for`]); nothing without a store.
pub fn notes_for(me: MemberKey, to: impl IntoIterator<Item = MemberKey>) -> Vec<(MemberKey, Vec<u8>)> {
    let Some(s) = store_of(me) else { return Vec::new() };
    let s = locked(&s);
    if s.unreadable.is_some() {
        return Vec::new();
    }
    to.into_iter().filter(|k| *k != me).map(|k| (k, s.friends.note_for(&k))).collect()
}

/// Whom `me`'s player has added; nobody without a store.
pub fn added(me: MemberKey) -> Vec<MemberKey> {
    store_of(me).map(|s| locked(&s).friends.list.iter().map(|f| f.key).collect()).unwrap_or_default()
}

fn with(f: impl FnOnce(&mut Store)) {
    if let Some(s) = installed() {
        f(&mut locked(&s));
    }
}

/// A session's hook learned `key`'s addresses ([`crate::recent::note`] passes it on).
pub(crate) fn note(key: MemberKey, addrs: &[SocketAddr]) {
    with(|s| s.note(key, addrs));
}

/// This machine joined `key` at `addr` ([`crate::recent::reached`] passes it on).
pub(crate) fn reached(key: MemberKey, addr: SocketAddr) {
    with(|s| s.reached(key, addr));
}

/// The console's `friends` (`args` is "s") and `friend add|remove|hide|confide|unconfide <key>`, `friend name <key> <name>`, the key by at
/// least 4 hex digits that match one friend, one player who added this one, or one recent player. It names players by
/// key, never by name: the console is logged.
pub fn on_command(args: &str, data: &Path) -> Result<String, String> {
    const USAGE: &str = "say `friends`, `friend add|remove|hide|confide|unconfide <key>` or `friend name <key> <name>`";
    let store = installed().ok_or("this run keeps no friends list (it has no menu)")?;
    let recent = crate::recent::Recent::load(data).unwrap_or_default();
    let friends = locked(&store).friends.clone();
    if args == "s" {
        if let Some(why) = &locked(&store).unreadable {
            return Err(why.clone());
        }
        let kin = friends.kin(&recent);
        let mut lines = vec![format!("friends: {} of {MAX_FRIENDS}", kin.friends.len())];
        lines.extend(kin.friends.iter().map(|p| {
            let marks = [(p.added_me, "mutual"), (p.confidant, "confidant")];
            let marks: Vec<&str> = marks.iter().filter(|(on, _)| *on).map(|(_, m)| *m).collect();
            let sep = if marks.is_empty() { "" } else { ": " };
            format!("  {}{sep}{}", crate::leave::player(p.key), marks.join(", "))
        }));
        lines.extend(
            kin.recent.iter().filter(|p| p.says_added).map(|p| format!("  {} added you", crate::leave::player(p.key))),
        );
        return Ok(lines.join("\n"));
    }
    let (what, rest) = args.split_once(' ').ok_or(USAGE)?;
    let (who, name) = rest.trim().split_once(' ').unwrap_or((rest.trim(), ""));
    let known: Vec<MemberKey> = (friends.list.iter().map(|f| f.key))
        .chain(friends.added_me.iter().map(|a| a.key))
        .chain(recent.list.iter().map(|p| p.key))
        .collect();
    let key = crate::invite::pick(who, &known)?;
    let player = crate::leave::player(key);
    match what {
        "add" => {
            add(&store, key, recent.list.iter().find(|p| p.key == key))?;
            Ok(format!("friends: {player} added; their game is told while you're in a domain together"))
        }
        "remove" => remove(&store, key).map(|()| format!("friends: {player} removed")),
        "confide" => confide(&store, key, true).map(|()| format!("friends: {player} is a confidant")),
        "unconfide" => confide(&store, key, false).map(|()| format!("friends: {player} is no longer a confidant")),
        "hide" => hide(&store, key).map(|()| format!("friends: {player} adding you is hidden")),
        "name" => own_name(&store, key, name).map(|()| format!("friends: your name for {player} is set")),
        _ => Err(USAGE.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recent::{Player, Recent};

    fn k(n: u8) -> MemberKey {
        MemberKey([n; 32])
    }

    fn store(name: &str) -> (Mutex<Store>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("pe-friends-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Mutex::new(Store::load(&dir, Some(k(1)))), dir)
    }

    fn seen(key: MemberKey, name: Option<&str>) -> Player {
        let addrs = vec!["192.0.2.7:24642".parse().unwrap()];
        Player { key, name: name.map(Into::into), addrs, reached: None, seen_unix: 1 }
    }

    /// The grant is one way: what each game says to the other gives the listener something and the speaker nothing. Added,
    /// told, mutual, and taken back, on two machines' lists.
    #[test]
    fn adding_someone_is_a_one_way_grant_that_the_other_game_is_told_of() {
        let ((ann, dir_a), (bob, dir_b)) = (store("one-way-a"), store("one-way-b"));
        locked(&bob).me = Some(k(2));
        let says = |from: &Mutex<Store>, to: &Mutex<Store>| {
            let (f, t) = (locked(from).me.unwrap(), locked(to).me.unwrap());
            let note = locked(from).friends.note_for(&t);
            locked(to).told(f, &note);
        };
        let sees = |s: &Mutex<Store>, who: MemberKey| {
            let kin = locked(s).friends.kin(&Recent { list: vec![seen(who, None)] });
            let p = kin.friends.iter().chain(&kin.recent).find(|p| p.key == who).cloned().expect("listed");
            (p.friend, p.added_me, p.says_added)
        };
        says(&ann, &bob);
        assert_eq!(sees(&bob, k(1)), (false, false, false), "neither has added the other");
        add(&ann, k(2), None).unwrap();
        says(&ann, &bob);
        says(&bob, &ann);
        assert_eq!(sees(&ann, k(2)), (true, false, false), "Ann gave; she got nothing for it");
        assert_eq!(sees(&bob, k(1)), (false, true, true), "Bob is told, and has granted nothing");
        let hers = locked(&ann).friends.friend(&k(2)).unwrap().secret;
        assert_eq!(locked(&bob).friends.added_me[0].secret, Some(hers), "both hold the secret of Ann's grant");
        add(&bob, k(1), None).unwrap();
        says(&bob, &ann);
        assert_eq!((sees(&ann, k(2)), sees(&bob, k(1))), ((true, true, false), (true, true, false)), "mutual");
        remove(&ann, k(2)).unwrap();
        says(&ann, &bob);
        assert_eq!(sees(&bob, k(1)), (true, false, false), "Ann took hers back; Bob's stands");
        assert_eq!(sees(&ann, k(2)), (false, true, true));
        add(&ann, k(2), None).unwrap();
        assert_ne!(locked(&ann).friends.friend(&k(2)).unwrap().secret, hers, "a new grant has a new secret");
        for d in [dir_a, dir_b] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// The mark goes with the friend: only one on the list can have it, it lasts with the file, and it goes when they are
    /// taken off, so adding them again starts without it. Nobody is told of the mark itself.
    #[test]
    fn a_confidant_is_a_friend_with_a_mark_of_this_player_s_own() {
        let (s, dir) = store("confidant");
        assert!(confide(&s, k(2), true).unwrap_err().contains("only a friend"));
        add(&s, k(2), None).expect("added");
        add(&s, k(3), None).expect("added");
        let note = locked(&s).friends.note_for(&k(2));
        let rev = revision();
        confide(&s, k(2), true).expect("marked");
        assert_ne!(revision(), rev, "whoever looks at the list looks again");
        assert_eq!(locked(&s).friends.note_for(&k(2)), note, "the same note as to any friend");
        let marked = |s: &Mutex<Store>| -> Vec<MemberKey> {
            let kin = locked(s).friends.kin(&Recent::default());
            kin.friends.iter().filter(|p| p.confidant).map(|p| p.key).collect()
        };
        assert_eq!(marked(&s), [k(2)]);
        assert_eq!(marked(&Mutex::new(Store::load(&dir, Some(k(1))))), [k(2)], "read back from the file");
        remove(&s, k(2)).expect("removed");
        add(&s, k(2), None).expect("added again");
        assert!(marked(&s).is_empty());
        confide(&s, k(3), true).expect("marked");
        confide(&s, k(3), false).expect("taken back");
        assert!(marked(&s).is_empty() && marked(&Mutex::new(Store::load(&dir, Some(k(1))))).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The list comes back as it was, names with quotes and all; and a file that can't be read is never written over, nor
    /// the list changed.
    #[test]
    fn the_list_lasts_and_an_unreadable_file_is_left_alone() {
        let (s, dir) = store("file");
        add(&s, k(2), Some(&seen(k(2), Some("An \"Ann\" = 1")))).unwrap();
        add(&s, k(3), None).unwrap();
        own_name(&s, k(2), "  my\u{202e}   sister \n").unwrap();
        assert!(own_name(&s, k(9), "nobody").is_err(), "only a friend");
        locked(&s).told(k(3), &[&[1u8, 1][..], &[7; 32]].concat());
        locked(&s).told(k(4), &[&[1u8, 1][..], &[8; 32]].concat());
        locked(&s).reached(k(2), "203.0.113.9:24642".parse().unwrap());
        hide(&s, k(4)).unwrap();
        save_if_changed(&s);
        let was = locked(&s).friends.clone();
        assert_eq!(was.list[0].own_name.as_deref(), Some("my sister"));
        assert_eq!(was.list[0].known().len(), 2, "where this machine joined them, and what theirs lists");
        assert_eq!(Friends::load(&dir).unwrap(), was);
        assert!(add(&s, k(1), None).is_err(), "never oneself");

        std::fs::remove_file(dir.join(FILE)).unwrap();
        std::fs::create_dir(dir.join(FILE)).unwrap();
        let s = Mutex::new(Store::load(&dir, Some(k(1))));
        assert!(add(&s, k(2), None).is_err_and(|e| e.contains("couldn't be read")));
        locked(&s).told(k(3), &[&[1u8, 1][..], &[7; 32]].concat());
        save_if_changed(&s);
        assert!(dir.join(FILE).is_dir() && *locked(&s).friends() == Friends::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A file a power cut left empty, full of zeros or cut off isn't an empty or a shorter list: it stays as it is, no
    /// friend is told they were removed, and nothing learned or asked for is written over it. Red before: every friend's
    /// game was told so, and the file was written over.
    #[test]
    fn a_damaged_file_is_left_alone_and_no_friend_is_told_anything() {
        let (s, dir) = store("damaged");
        add(&s, k(2), Some(&seen(k(2), Some("Ann")))).unwrap();
        add(&s, k(3), None).unwrap();
        locked(&s).told(k(3), &[&[1u8, 1][..], &[7; 32]].concat());
        save_if_changed(&s);
        let (file, whole) = (dir.join(FILE), std::fs::read_to_string(dir.join(FILE)).unwrap());
        assert_eq!(Friends::from_text(&whole).as_ref(), Ok(locked(&s).friends()));
        let at = |what: &str, n: usize| whole.match_indices(what).nth(n).expect(what).0;
        let cut = |i: usize| whole[..i].to_string();
        for (what, text) in [
            ("empty", String::new()),
            ("zeros", "\0".repeat(whole.len())),
            ("no first line", whole[at("[[friend]]", 0)..].to_string()),
            ("between two friends", cut(at("[[friend]]", 1))),
            ("in the second one's secret", cut(at("secret = ", 1) + 20)),
            ("before the last line", cut(at(END, 0))),
            ("a friend without a secret", whole.replacen("secret = ", "secre = ", 1)),
            ("a key that isn't one", whole.replacen("key = \"0", "key = \"x", 1)),
        ] {
            std::fs::write(&file, &text).unwrap();
            let s = Arc::new(Mutex::new(Store::load(&dir, Some(k(1)))));
            let why = locked(&s).unreadable().map(str::to_string).unwrap_or_default();
            assert!(why.contains("damaged"), "{what}: {why:?}");
            // A machine of its own for the hook's question, as the simulation asks it.
            OF.lock().unwrap().insert(k(201), s.clone());
            let told = notes_for(k(201), [k(2), k(3)]);
            OF.lock().unwrap().remove(&k(201));
            assert!(told.is_empty(), "{what}: nobody is told they aren't a friend");
            assert!(add(&s, k(4), None).is_err() && remove(&s, k(2)).is_err(), "{what}");
            locked(&s).told(k(5), &[&[1u8, 1][..], &[5; 32]].concat());
            save_if_changed(&s);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text, "{what}: the file is as it was");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The secrets in the file are its owner's alone, also when an earlier run left a temporary file anyone could read.
    #[cfg(unix)]
    #[test]
    fn only_its_owner_can_read_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let (s, dir) = store("mode");
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join(format!("{FILE}.tmp"));
        std::fs::write(&tmp, "").unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
        add(&s, k(2), None).unwrap();
        assert_eq!(std::fs::metadata(dir.join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A change that can't be written isn't made, so the list never shows a friend the next start won't have.
    #[test]
    fn a_change_that_cant_be_saved_isnt_made() {
        let (s, dir) = store("unsaved");
        add(&s, k(2), None).unwrap();
        // The temporary file's place is taken by a folder.
        std::fs::create_dir(dir.join(format!("{FILE}.tmp"))).unwrap();
        assert!(add(&s, k(3), None).is_err_and(|e| e.contains("couldn't be saved")));
        assert!(remove(&s, k(2)).is_err());
        assert_eq!(locked(&s).friends.list.iter().map(|f| f.key).collect::<Vec<_>>(), [k(2)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Strangers can't do more than put a line in Kin: a crowd of them pushes out no friend's word, a hidden one can't
    /// bring its line back by adding again, and what a note can't mean is nothing.
    #[test]
    fn a_stranger_who_adds_you_can_only_show_a_line_you_can_hide() {
        let (s, dir) = store("strangers");
        let added = |n: u8| [&[1u8, 1][..], &[n; 32]].concat();
        add(&s, k(2), None).unwrap();
        locked(&s).told(k(2), &added(2));
        for n in 10..60 {
            locked(&s).told(k(n), &added(n));
        }
        let f = locked(&s).friends.clone();
        assert!(f.is_added_by(&k(2)), "the friend's word stays");
        assert_eq!(f.added_me.len(), 1 + MAX_ADDED_ME);
        assert!(!f.is_added_by(&k(10)) && f.is_added_by(&k(59)), "the oldest went");
        let line = |n| locked(&s).friends.kin(&Recent::default()).recent.iter().any(|p| p.key == k(n) && p.says_added);
        assert!(line(59));
        hide(&s, k(59)).unwrap();
        assert!(!line(59) && locked(&s).friends.is_added_by(&k(59)), "hidden, and still true");
        for note in [vec![1, 0], added(3)] {
            locked(&s).told(k(59), &note);
            assert!(!line(59), "still hidden");
        }
        for n in 100..150 {
            locked(&s).told(k(n), &added(n));
        }
        assert!(line(149) && !line(58), "the newest are kept");
        locked(&s).told(k(59), &added(4));
        assert!(!line(59), "a crowd doesn't push out what was hidden");
        locked(&s).changed = false;
        for bad in [&[][..], &[2, 1], &[1, 2], &[1, 1, 5], &[1, 0, 0]] {
            locked(&s).told(k(149), bad);
        }
        assert!(!locked(&s).changed, "nothing this build can read, so nothing changed");
        assert!(line(149));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The line hidden last stays hidden, however long ago that player added this one: the line hidden first goes. Red
    /// before: with [`MAX_HIDDEN`] hidden, hiding the oldest line forgot it at once, and it came back when they added
    /// this player again.
    #[test]
    fn the_line_hidden_first_is_the_first_forgotten() {
        let (s, dir) = store("hidden");
        let key = |n: usize| MemberKey(std::array::from_fn(|i| [2, n as u8, (n >> 8) as u8][i.min(2)]));
        let added = [&[1u8, 1][..], &[5; 32]].concat();
        locked(&s).told(key(0), &added);
        for n in 1..=MAX_HIDDEN {
            locked(&s).told(key(n), &added);
            locked(&s).friends.hide(key(n));
        }
        locked(&s).friends.hide(key(0));
        for n in [0, 1, 2] {
            locked(&s).told(key(n), &added);
        }
        let kin = locked(&s).friends.kin(&Recent::default());
        let shown: Vec<_> = kin.recent.iter().filter(|p| p.says_added).map(|p| p.key).collect();
        assert_eq!(shown, [key(1)], "only the one hidden first");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The list holds [`MAX_FRIENDS`]; Kin puts friends by name and those who just added this player first among the
    /// others, each once.
    #[test]
    fn kin_lists_each_person_once_and_the_list_has_an_end() {
        let (s, dir) = store("kin");
        for (n, name) in [(3, "zoe"), (2, "Adam")] {
            add(&s, k(n), Some(&seen(k(n), Some(name)))).unwrap();
        }
        locked(&s).told(k(5), &[&[1u8, 1][..], &[5; 32]].concat());
        let recent = Recent { list: [4, 3, 5].map(|n| seen(k(n), None)).into() };
        let kin = locked(&s).friends.kin(&recent);
        let of = |l: &[Person]| l.iter().map(|p| p.key).collect::<Vec<_>>();
        assert_eq!((of(&kin.friends), of(&kin.recent)), (vec![k(2), k(3)], vec![k(5), k(4)]));
        own_name(&s, k(2), "zz Adam").unwrap();
        let kin = locked(&s).friends.kin(&recent);
        assert_eq!(of(&kin.friends), [k(3), k(2)], "by what they are called");
        assert_eq!((kin.friends[1].shown.as_str(), kin.friends[1].name.as_deref()), ("zz Adam", Some("Adam")));
        for n in 0..MAX_FRIENDS - 2 {
            add(&s, k(100 + n as u8), None).unwrap();
        }
        assert!(add(&s, k(99), None).is_err_and(|e| e.contains("full")));
        add(&s, k(2), None).expect("already on it");
        remove(&s, k(3)).unwrap();
        add(&s, k(99), None).expect("room again");
        let _ = std::fs::remove_dir_all(dir);
    }
}
