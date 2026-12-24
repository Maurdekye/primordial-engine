//! The home's file as a running or a closed home writes it: `home.bin` only grows (pe-world's `savelog`), each save
//! adding what changed. This is the part that touches the disk; the bytes are `savelog`'s.
//!
//! - **What is in the file is never written again.** A save that is cut off leaves a part behind the last whole one,
//!   which the next save cuts off, flushed, before it adds anything. So whatever happens, the last whole save opens.
//! - **A failed save is written again from its start,** never only flushed again: after a failed flush, Linux can say of
//!   a second one that all went well although the bytes are gone.
//! - **A new base** ([`Store::new_base`]) goes to a file of its own, is flushed and read back, and then takes the name.
//!   The file before it stays as `home.bin.1`.
//! - **A file put in this one's place while the game runs** (an older copy, say) is copied aside before a new base takes
//!   the name: it is known by its last piece ([`Log::stands`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pe_world::WorldSnapshot;
use pe_world::content::{Content, ContentError};
use pe_world::savelog::{self, At, Change, Changed, State, Tracker};

use super::list::List;
use super::{OLDEST, OPENED, Store, atomic_write};
use crate::mydomain::MapItem;

/// A home whose base is older than this gets a new one at its next opening, if anything was saved since: so a spot that
/// goes bad on the disk costs at most what was written there, or a day.
const BASE_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// A new base is written once the file holds this much that is no longer the home, and more than the home itself: so
/// clearing it costs about as much writing as the changes did, in a home of any size.
pub(super) const STALE: u64 = 64 << 20;

/// A home's file, decoded: in one piece (content format 1 or 2) or growing.
pub(super) struct Found {
    pub content: Content,
    /// The growing file's own reading of it.
    pub log: Option<savelog::Read>,
}

/// Decodes a home's file, whichever form it has.
pub(super) fn decode(bytes: &[u8]) -> Result<Found, ContentError> {
    let read = |b: &[u8]| -> Result<Found, ContentError> {
        let log = savelog::read(b)?;
        Ok(Found { content: log.state.content().0, log: Some(log) })
    };
    if savelog::is_log(bytes) {
        return read(bytes);
    }
    match Content::decode(bytes) {
        Ok(content) => Ok(Found { content, log: None }),
        // A growing file whose first bytes are damaged is still known by its pieces.
        Err(e) => match read(bytes) {
            Ok(f) => Ok(f),
            Err(_) => Err(e),
        },
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn other(e: ContentError) -> io::Error {
    io::Error::other(e.to_string())
}

fn first_file() -> io::Result<At> {
    let mut random = [0; 8];
    getrandom::fill(&mut random).map_err(|_| io::Error::other("no randomness from the OS"))?;
    Ok(At::first(random))
}

/// On Linux a new name is on the disk only once its folder is flushed too.
pub(super) fn sync_folder(path: &Path) {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        // A file system that can't do it says so; the file itself is flushed all the same.
        let _ = fs::File::open(dir).and_then(|d| d.sync_all());
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Whether a save may be added to the file: not to one that is damaged or an older version's, nor to one with scripts that
/// can't be read here, which every opening would say again. Those get a new base.
fn can_grow(r: &savelog::Read) -> bool {
    !r.damaged && !r.old && r.state.unread.is_empty()
}

/// The growing file as a [`Store`] that remembers last read or wrote it, for the writes to a home that isn't running: the
/// whole file is read once, and after that only what was added to it.
#[derive(Debug, Default)]
pub(super) struct Memory {
    file: Mutex<Option<savelog::Read>>,
    /// [`Store::load`] has made this home this version's: the older version's taken over, the courtyard given.
    pub(super) settled: AtomicBool,
    /// That load found damage, which nobody was told yet.
    pub(super) mended: AtomicBool,
    /// How many bytes of the home were read from the disk.
    pub(super) bytes: AtomicU64,
    /// How many of the home's objects were gone over, for whatever reason.
    pub(super) looked_at: AtomicU64,
    /// What `file` holds. Taken after `file`, never before. It stays as it is while the file can't be read.
    pub(super) list: Mutex<List>,
    /// The list's icons again, for the thread that draws: locked only for a moment, never while the disk is read or
    /// written or a place is searched for. Taken last.
    pub(super) icons: Mutex<BTreeMap<u64, MapItem>>,
}

impl Memory {
    pub(super) fn looked(&self, n: usize) {
        self.looked_at.fetch_add(n as u64, Ordering::Relaxed);
    }

    /// Brings the list to `r`, by its objects `changed` if it stands at `was`, else anew. For whoever has `file` locked.
    fn relist(&self, r: &savelog::Read, was: At, changed: &BTreeSet<u64>) {
        let mut l = self.list.lock().unwrap_or_else(|e| e.into_inner());
        if l.at == Some(was) {
            let changed: BTreeSet<u64> = changed.iter().copied().chain(l.arrived(&r.state)).collect();
            if !changed.is_empty() {
                self.looked(l.update(&r.state, &changed));
                let mut icons = self.icons.lock().unwrap_or_else(|e| e.into_inner());
                for n in &changed {
                    match l.tops.get(n) {
                        Some(i) => drop(icons.insert(*n, i.clone())),
                        None => drop(icons.remove(n)),
                    }
                }
            }
            l.at = Some(r.at);
        } else {
            *l = List::of(r);
            self.looked(r.state.objects.len());
            let icons = l.tops.clone();
            *self.icons.lock().unwrap_or_else(|e| e.into_inner()) = icons;
        }
    }
}

impl Store {
    pub(super) fn count(&self, n: usize) {
        if let Some(m) = &self.memory {
            m.bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
    }

    /// One of the home's files, whole.
    pub(super) fn bytes(&self, path: &Path) -> io::Result<Vec<u8>> {
        fs::read(path).inspect(|b| self.count(b.len()))
    }

    /// What `f` makes of the remembered file as it is on the disk now, what was added since read too. `None` when nothing
    /// is remembered, or when another file or a damaged one stands there: then only reading the whole of it helps.
    pub(super) fn followed<T>(&self, f: impl FnOnce(&mut savelog::Read) -> T) -> io::Result<Option<T>> {
        let Some(m) = &self.memory else { return Ok(None) };
        let mut file = m.file.lock().unwrap_or_else(|e| e.into_inner());
        let Some(known) = file.as_mut() else { return Ok(None) };
        let was = known.at;
        let changed = match fs::File::open(self.content_path()) {
            Ok(mut on_disk) => {
                let mut b = Vec::new();
                io::Read::take(&mut on_disk, savelog::NAMED as u64).read_to_end(&mut b)?;
                self.count(b.len());
                let mut same = savelog::file_of(&b) == Some(known.at.file);
                if same && on_disk.metadata()?.len() >= known.good as u64 {
                    b.clear();
                    on_disk.seek(SeekFrom::Start(known.tail.from as u64))?;
                    io::Read::take(&mut on_disk, savelog::TAIL as u64).read_to_end(&mut b)?;
                    self.count(b.len());
                    same = known.tail.is(&b);
                } else {
                    same = false;
                }
                if same {
                    b.clear();
                    on_disk.seek(SeekFrom::Start(known.good as u64))?;
                    on_disk.read_to_end(&mut b)?;
                    self.count(b.len());
                    known.go_on(&b)
                } else {
                    None
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let Some(changed) = changed else {
            *file = None;
            // What stands there now can have the same name and as many pieces, after an older copy was put back.
            m.list.lock().unwrap_or_else(|e| e.into_inner()).at = None;
            return Ok(None);
        };
        m.relist(known, was, &changed);
        Ok(Some(f(known)))
    }

    /// Adds the change `make` gives for the remembered home to its file, without comparing the home with anything: it costs
    /// what changes. `None`, with nothing written, when no growing file is remembered or `make` gives no change; an empty
    /// change writes nothing either.
    pub(super) fn direct(&self, make: impl FnOnce(&State) -> Option<(Change, u64)>) -> io::Result<Option<()>> {
        let wrote = self.followed(|r| -> io::Result<Option<()>> {
            let Some((change, next)) = make(&r.state) else { return Ok(None) };
            if !change.is_empty() {
                let mut log = Log::of(self.content_path(), r);
                log.append(&change, next)?;
                let was = r.at;
                let changed = change.gone.iter().chain(change.put.keys()).copied().collect();
                log.wrote(r, change, next);
                if let Some(m) = &self.memory {
                    m.relist(r, was, &changed);
                }
            }
            Ok(Some(()))
        })?;
        wrote.unwrap_or(Ok(None))
    }

    /// Remembers the file as it was just read or written whole, if this store remembers.
    pub(super) fn remember(&self, r: &savelog::Read) {
        if let Some(m) = &self.memory
            && can_grow(r)
        {
            let mut file = m.file.lock().unwrap_or_else(|e| e.into_inner());
            m.relist(r, r.at, &BTreeSet::new());
            *file = Some(r.clone());
        }
    }
}

/// A growing file that is being written.
pub(super) struct Log {
    path: PathBuf,
    pub(super) at: At,
    /// Its length up to the last whole save.
    good: u64,
    /// The last piece in it.
    tail: savelog::Tail,
}

impl Log {
    fn of(path: PathBuf, r: &savelog::Read) -> Log {
        Log { path, at: r.at, good: r.good as u64, tail: r.tail }
    }

    /// Takes into `r`, this file as it was read, the change that was just added to it.
    fn wrote(&self, r: &mut savelog::Read, change: Change, next: u64) {
        r.gone.extend(&change.gone);
        r.scripts_gone.extend(&change.scripts_gone);
        r.state.apply(change, next);
        (r.at, r.good, r.tail, r.grown) = (self.at, self.good as usize, self.tail, true);
    }

    /// Whether the file is still the one this wrote: there, and with its last piece where that was written. If not, someone
    /// removed or replaced it, and only a base can follow.
    fn stands(&self) -> io::Result<bool> {
        let mut b = Vec::new();
        match fs::File::open(&self.path) {
            Ok(mut f) => {
                let long = f.metadata()?.len() >= self.good;
                io::Read::take(&mut f, savelog::NAMED as u64).read_to_end(&mut b)?;
                let same = savelog::file_of(&b) == Some(self.at.file);
                b.clear();
                f.seek(SeekFrom::Start(self.tail.from as u64))?;
                io::Read::take(&mut f, savelog::TAIL as u64).read_to_end(&mut b)?;
                Ok(long && same && self.tail.is(&b))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Adds one save and flushes it. After an error the file is as it was, or holds a part that no reading takes for a
    /// save.
    fn append(&mut self, change: &Change, next: u64) -> io::Result<usize> {
        let mut at = self.at;
        let bytes = savelog::encode(&mut at, change, next, now_ms(), false);
        if bytes.is_empty() {
            return Ok(0);
        }
        let tail = savelog::sound(&bytes, 0).map_err(other)?;
        // For writing, not for appending only: Windows shortens no file for a handle that may only append.
        let mut f = fs::OpenOptions::new().write(true).open(&self.path)?;
        if f.metadata()?.len() != self.good {
            // What a cut-off save left, on the disk as gone before anything stands behind it.
            f.set_len(self.good)?;
            f.sync_all()?;
        }
        let mut write = || {
            f.seek(SeekFrom::Start(self.good))?;
            f.write_all(&bytes)?;
            f.sync_all()
        };
        if let Err(e) = write() {
            let _ = f.set_len(self.good);
            return Err(e);
        }
        self.at = at;
        self.tail = savelog::Tail { from: self.good as usize + tail.from, ..tail };
        self.good += bytes.len() as u64;
        Ok(bytes.len())
    }
}

impl Store {
    /// Writes the whole home as a new file in `home.bin`'s place. `keep`: the one there now stays as an older file.
    pub(super) fn new_base(&self, mut at: At, all: &Change, next: u64, keep: bool) -> io::Result<Log> {
        let mut bytes = savelog::header();
        bytes.extend(savelog::encode(&mut at, all, next, now_ms(), true));
        let tail = savelog::sound(&bytes, savelog::HEADER).map_err(other)?;
        let path = self.content_path();
        let fresh = path.with_extension("new");
        atomic_write(&fresh, &bytes)?;
        let put = || {
            if fs::read(&fresh)? != bytes {
                return Err(io::Error::other("the disk gave back other bytes than it was given"));
            }
            if keep && path.exists() {
                self.keep_older()?;
            }
            fs::rename(&fresh, &path)
        };
        put().inspect_err(|_| {
            let _ = fs::remove_file(&fresh);
        })?;
        sync_folder(&path);
        Ok(Log { path, at, good: bytes.len() as u64, tail })
    }

    /// Gives `home.bin` the name `home.bin.1` as well. The one that had it becomes `home.bin.2`, unless it is less than a day
    /// old and there is a `home.bin.2`, which then stays: so one of the two is at least a day old, once there is one.
    fn keep_older(&self) -> io::Result<()> {
        let (one, two) = (self.older(1), self.older(2));
        if one.exists() {
            let age = fs::metadata(&one).and_then(|m| m.modified()).map(|t| t.elapsed().unwrap_or(BASE_AGE));
            if two.exists() && age.is_ok_and(|a| a < BASE_AGE) {
                fs::remove_file(&one)?;
            } else {
                fs::rename(&one, &two)?;
            }
        }
        // The same file under two names costs nothing. A drive that can't do that gets a copy.
        let path = self.content_path();
        fs::hard_link(&path, &one).or_else(|_| fs::copy(&path, &one).map(drop))?;
        // Test builds from before the file grew kept more.
        if two.exists() {
            for old in (3..=OLDEST).map(|k| self.older(k)).chain([self.dir().join(OPENED)]) {
                let _ = fs::remove_file(old);
            }
        }
        Ok(())
    }

    /// Makes `content` the saved home. A growing file that is whole gets only what changed; otherwise a new one is
    /// written, and `keep` says whether the one there stays as an older one.
    pub(super) fn put(&self, content: &Content, keep: bool) -> io::Result<Put> {
        fs::create_dir_all(self.dir())?;
        self.not_newer()?;
        let path = self.content_path();
        let there = match self.followed(|r| r.clone())? {
            Some(r) => Some(r),
            None => match self.bytes(&path) {
                Ok(b) => savelog::is_log(&b).then(|| savelog::read(&b).ok()).flatten().filter(can_grow),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            },
        };
        if let Some(mut r) = there {
            let mut log = Log::of(path, &r);
            let age = now_ms().checked_sub(r.base_time).and_then(|a| u64::try_from(a).ok());
            // A base from the future was written while the clock was wrong.
            let old = age.is_none_or(|a| a > BASE_AGE.as_millis() as u64);
            let due = r.grown && (old || !self.older(1).exists());
            if let Some(m) = &self.memory {
                m.looked(r.state.objects.len());
            }
            let Changed { change, next, numbers } = r.state.change_to(content);
            if !change.is_empty() {
                log.append(&change, next)?;
                log.wrote(&mut r, change, next);
            }
            self.remember(&r);
            return Ok(Put { log, state: r.state, numbers, due });
        }
        let mut state = State::default();
        let Changed { change, next, numbers } = state.change_to(content);
        let log = self.new_base(first_file()?, &change, next, keep)?;
        state.apply(change, next);
        let time = now_ms();
        let r = savelog::Read {
            state,
            good: log.good as usize,
            tail: log.tail,
            at: log.at,
            time,
            base_time: time,
            grown: false,
            old: false,
            damaged: false,
            gone: Default::default(),
            scripts_gone: Default::default(),
        };
        self.remember(&r);
        Ok(Put { log, state: r.state, numbers, due: false })
    }
}

/// What [`Store::put`] left.
pub(super) struct Put {
    pub(super) log: Log,
    pub(super) state: State,
    /// Each item's number.
    numbers: Vec<u64>,
    /// The file is owed a new base ([`BASE_AGE`]).
    due: bool,
}

/// A running home's side of its file.
pub(super) struct Running {
    log: Log,
    tracker: Tracker,
    due: bool,
    /// None is tried again in this session after one failed (a full disk): saves go on being added.
    base_failed: bool,
    /// Which object has which number isn't known, so nothing may be added before a new base stands.
    adrift: bool,
}

/// What a save wrote.
pub(super) struct Wrote {
    pub objects: usize,
    pub gone: usize,
    pub bytes: u64,
    pub skipped: usize,
    /// Parts of files not here yet.
    pub missing: usize,
}

impl Running {
    /// For the home a session opened with `content`. Goes over the whole home, as the opening did.
    pub fn open(
        store: &Store,
        content: &Content,
        (line, seed): (pe_seams::LineId, u64),
        exclude: Vec<pe_seams::ObjectId>,
    ) -> io::Result<Running> {
        let put = store.put(content, true)?;
        let ids = pe_world::preset::home::content_ids(line, seed, content);
        Ok(Running::of(put, &ids, exclude))
    }

    /// `ids`: the objects the session made of the content, one for each of its items.
    pub(super) fn of(put: Put, ids: &[pe_seams::ObjectId], exclude: Vec<pe_seams::ObjectId>) -> Running {
        let Put { log, state, numbers, due } = put;
        let adrift = ids.len() != numbers.len();
        if adrift {
            crate::err!("home: {} objects were made of {} saved ones; it is written anew", ids.len(), numbers.len());
        }
        let (ids, numbers) = if adrift { (&[][..], &[][..]) } else { (ids, &numbers[..]) };
        Running { log, tracker: Tracker::open(&state, ids, numbers, exclude), due, base_failed: false, adrift }
    }

    /// Saves what differs between `snap` and the last save; `None` if nothing does. The `last` one of a session has the
    /// domain's steps too, if that is all that differs.
    pub fn save(&mut self, store: &Store, snap: &Arc<WorldSnapshot>, last: bool) -> io::Result<Option<Wrote>> {
        store.not_newer()?;
        let stands = self.log.stands()?;
        let stale = self.log.good.saturating_sub(self.tracker.size());
        let clear = self.due || (stale > STALE && stale > self.tracker.size());
        if !stands || self.adrift || (clear && !self.base_failed) {
            let all = self.tracker.next(snap, true).map_err(other)?;
            if !stands && store.content_path().exists() {
                let aside = store.keep_aside(super::CONTENT, "found")?;
                crate::err!("home: another file was put in its place; kept as {}", aside.display());
            }
            let base = if stands && !self.adrift && all.lost > 0 {
                Err(io::Error::other(format!("{} of its pictures or files are in the old one only", all.lost)))
            } else {
                store.new_base(self.log.at.next_file(), &all.change, all.next, stands)
            };
            match base {
                Ok(log) => {
                    let wrote = wrote(&all, log.good);
                    (self.log, self.due, self.adrift) = (log, false, false);
                    self.tracker.saved(all);
                    return Ok(Some(wrote));
                }
                Err(e) if stands && !self.adrift => {
                    crate::err!("home: its file wasn't written anew, so it goes on growing: {e}");
                    self.base_failed = true;
                }
                Err(e) => return Err(e),
            }
        }
        let mut next = self.tracker.next(snap, false).map_err(other)?;
        if last {
            next.closing();
        }
        if next.missed > 0 {
            crate::err!("home: {} object(s) had changed and nothing said so; saved now", next.missed);
        }
        let bytes = self.log.append(&next.change, next.next)? as u64;
        let wrote = (bytes > 0).then(|| wrote(&next, bytes));
        self.tracker.saved(next);
        Ok(wrote)
    }
}

fn wrote(n: &savelog::Next, bytes: u64) -> Wrote {
    Wrote { objects: n.change.put.len(), gone: n.change.gone.len(), bytes, skipped: n.skipped, missing: n.missing() }
}
