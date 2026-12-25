//! The home's file as a running or a closed home writes it: `home.bin` only grows (pe-world's `savelog`), each save
//! adding what changed. This is the part that touches the disk; the bytes are `savelog`'s.
//!
//! - **What is in the file is never written again.** A save that is cut off leaves a part behind the last whole one,
//!   which the next save cuts off, flushed, before it adds anything. So whatever happens, the last whole save opens.
//! - **A failed save is written again from its start,** never only flushed again: after a failed flush, Linux can say of
//!   a second one that all went well although the bytes are gone.
//! - **A new base** ([`Store::new_base`]) goes to a file of its own, is flushed and read back, and then takes the name.
//!   The file before it stays as `home.bin.1`. One of another form is also copied to a file that stays
//!   for good ([`BEFORE_UPDATE`]).
//! - **A table of contents** can be in the file too, for reading one place without the rest (pe-world's
//!   `savelog::by_place`). Only a store that is told to writes one ([`Store::with_tables`]), and the game's isn't yet. It
//!   is worked out from the saves, so one that can't be written costs no save.
//! - **A file put in this one's place while the game runs** (an older copy, say) is copied aside before a new base takes
//!   the name: it is known by its last piece ([`Log::stands`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pe_physics::{GroupedImage, Keyframe};
use pe_seams::presence::walking::Zone;
use pe_seams::{CellIs, CellKey, Hash, Offset, Pos};
use pe_world::content::{Content, ContentError};
use pe_world::piles::{Rows, Since};
use pe_world::savelog::by_place::Since as Unlisted;
use pe_world::savelog::table::TableError;
use pe_world::savelog::{
    self, At, Change, Changed, Contents, FromFar, InPart, Note, Past, SavedPlace, State, Tail, Told, Tracker, Until,
    clear,
};
use pe_world::{BlobRef, WorldSnapshot};

use super::files::{self, OnDisk, Shift};
use super::list::List;
use super::places::Unread;
use super::{BEFORE_UPDATE, OLDEST, OPENED, Store, atomic_write};
use crate::mydomain::MapItem;

/// A home whose base is older than this gets a new one at its next opening, if anything was saved since: so a spot that
/// goes bad on the disk costs at most what was written there, or a day.
const BASE_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Beside the home: which of its files this machine wrote ([`Store::is_own`]).
const OWN: &str = "home.own";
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
        Ok(Found { content: log.content(), log: Some(log) })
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

/// The part of the home in the file at `path` that is there for a player who arrives in it: `zone` says which cells those are, by the
/// place. `None` if this file can't be opened in part, as one that isn't this machine's `own` never is.
pub(super) fn open_part(
    path: &Path,
    own: impl FnOnce([u8; 16]) -> bool,
    zone: &dyn Fn(Pos) -> Option<Zone>,
) -> io::Result<Option<Content>> {
    let disk = OnDisk::open(path)?;
    if !disk.file().is_some_and(own) {
        return Ok(None);
    }
    let bad = |e| match e {
        TableError::Io(e) => e,
        TableError::Bad => io::Error::other("its table of contents doesn't fit it"),
    };
    // One of an earlier form, or with a save behind the table that only the whole can follow.
    let mut f = match disk.by_place(disk.len) {
        Ok(f) => f,
        Err(TableError::Bad) => return Ok(None),
        Err(e) => return Err(bad(e)),
    };
    let Some(wide) = f.wide().map_err(bad)? else { return Ok(None) };
    let at = match wide.arrival {
        None => Pos::ORIGIN,
        Some(marker) => {
            let there = f.those(&[marker]).map_err(bad)?;
            let row = there.objects.values().find(|e| e.id == marker);
            let row = row.and_then(|e| e.rows.iter().find(|r| r.0 == pe_sim::ComponentId::TRANSFORM));
            let t = row.and_then(|r| bytemuck::try_pod_read_unaligned::<pe_sim::Transform>(&r.1).ok());
            let Some(at) = t.and_then(|t| Pos::ORIGIN.checked_add(Offset(t.pos)).ok()) else { return Ok(None) };
            at
        }
    };
    let Some(zone) = zone(at) else { return Ok(None) };
    InPart::read(&mut f, Arc::new(move |c: &CellKey| zone.holds(c))).map_err(bad)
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

    /// The home whose last file is at `path`, decoded. The inner error is one of its bytes.
    pub(super) fn found(&self, path: &Path) -> io::Result<Result<Found, ContentError>> {
        let mut head = Vec::new();
        io::Read::take(fs::File::open(path)?, savelog::FOLLOWS as u64).read_to_end(&mut head)?;
        if savelog::Follows::of(&head).is_none() {
            return Ok(decode(&self.bytes(path)?));
        }
        Ok(self.whole_at(path)?.map(|log| Found { content: log.content(), log: Some(log) }))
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
                // If the home goes on in a new file by now, that doesn't have what was read last: all of it is read again.
                let shift = Shift::of(&b);
                let from =
                    shift.in_file(known.tail.from as u64).filter(|_| savelog::file_of(&b) == Some(known.at.file));
                let good = shift.in_file(known.good as u64).unwrap_or(u64::MAX);
                let mut same = false;
                if let Some(from) = from
                    && on_disk.metadata()?.len() >= good
                {
                    b.clear();
                    on_disk.seek(SeekFrom::Start(from))?;
                    io::Read::take(&mut on_disk, savelog::TAIL as u64).read_to_end(&mut b)?;
                    self.count(b.len());
                    same = known.tail.is(&b);
                }
                if same {
                    b.clear();
                    on_disk.seek(SeekFrom::Start(good))?;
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
            let Some((mut change, next)) = make(&r.state) else { return Ok(None) };
            // Which objects a group takes along when it moves is only known where the home runs.
            change.elsewhere = true;
            if !change.is_empty() {
                let mut log = Log::of(self, r)?;
                log.append(self, &change, next)?;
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
    /// Where the last whole save ends: its length up to there, with that of the files before it.
    good: u64,
    /// The last piece in it.
    tail: savelog::Tail,
    /// Where in the home it starts, if it isn't its only file.
    shift: Shift,
}

impl Log {
    fn of(store: &Store, r: &savelog::Read) -> io::Result<Log> {
        Log::at(store, r.at, r.good as u64, r.tail)
    }

    fn at(store: &Store, at: At, good: u64, tail: Tail) -> io::Result<Log> {
        let path = store.content_path();
        let mut head = Vec::new();
        io::Read::take(fs::File::open(&path)?, savelog::NAMED as u64).read_to_end(&mut head)?;
        Ok(Log { path, at, good, tail, shift: Shift::of(&head) })
    }

    /// Byte `at` of the home in this file. Its last piece always is in it.
    fn in_file(&self, at: u64) -> io::Result<u64> {
        self.shift.in_file(at).ok_or_else(|| io::Error::other("the home's last file isn't the one it was"))
    }

    /// The home goes on in a new file, with `bytes`, whole pieces up to `at` with the last at `tail`.
    fn next_file(&mut self, store: &Store, bytes: &[u8], at: At, tail: Tail) -> io::Result<()> {
        let f = files::follows(self.good, self.at.seq, self.tail);
        let start = self.shift.in_home(0);
        // What a cut-off save left there would stand between the two.
        let file = fs::OpenOptions::new().write(true).open(&self.path)?;
        if file.metadata()?.len() != self.in_file(self.good)? {
            file.set_len(self.in_file(self.good)?)?;
        }
        file.sync_all()?;
        drop(file);
        store.next_part(f, start, bytes)?;
        (self.shift, self.at, self.tail) = (Shift::of(&f.to_bytes()), at, tail);
        self.good += bytes.len() as u64;
        Ok(())
    }

    /// Takes into `r`, this file as it was read, the change that was just added to it.
    fn wrote(&self, r: &mut savelog::Read, change: Change, next: u64) {
        r.gone.extend(&change.gone);
        r.scripts_gone.extend(&change.scripts_gone);
        r.state.apply(change, next);
        (r.at, r.good, r.tail, r.grown) = (self.at, self.good as usize, self.tail, true);
    }

    /// What the file holds that its table doesn't have yet. An error if it is one without tables, or can't be read by them.
    pub(super) fn unlisted(&self) -> Result<Unlisted, TableError> {
        Unlisted::of(&OnDisk::open(&self.path)?, self.good, &self.at)
    }

    /// Whether the file is still the one this wrote: there, and with its last piece where that was written. If not, someone
    /// removed or replaced it, and only a base can follow.
    fn stands(&self) -> io::Result<bool> {
        let mut b = Vec::new();
        match fs::File::open(&self.path) {
            Ok(mut f) => {
                let long = f.metadata()?.len() >= self.in_file(self.good)?;
                io::Read::take(&mut f, savelog::NAMED as u64).read_to_end(&mut b)?;
                let same = savelog::file_of(&b) == Some(self.at.file);
                b.clear();
                f.seek(SeekFrom::Start(self.in_file(self.tail.from as u64)?))?;
                io::Read::take(&mut f, savelog::TAIL as u64).read_to_end(&mut b)?;
                Ok(long && same && self.tail.is(&b))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Adds one save and flushes it. After an error the file is as it was, or holds a part that no reading takes for a
    /// save.
    fn append(&mut self, store: &Store, change: &Change, next: u64) -> io::Result<Vec<u8>> {
        let mut at = self.at;
        let bytes = savelog::encode(&mut at, change, next, now_ms(), false);
        if bytes.is_empty() {
            return Ok(bytes);
        }
        let tail = savelog::sound(&bytes, 0).map_err(other)?;
        self.add(store, &bytes, at, Tail { from: self.good as usize + tail.from, ..tail })?;
        Ok(bytes)
    }

    /// Adds the table that `make` gives for the file as it is, and flushes it. After an error the file is as [`Log::append`]
    /// says.
    pub(super) fn table(
        &mut self,
        store: &Store,
        make: impl FnOnce(&OnDisk, u64, &mut At) -> Result<(Vec<u8>, Tail), TableError>,
    ) -> Result<u64, TableError> {
        let mut at = self.at;
        let (bytes, tail) = make(&OnDisk::open(&self.path)?, self.good, &mut at)?;
        self.add(store, &bytes, at, tail)?;
        Ok(bytes.len() as u64)
    }

    /// Adds `bytes`, whole pieces up to `at` with the last at `tail`, and flushes them.
    fn add(&mut self, store: &Store, bytes: &[u8], at: At, tail: Tail) -> io::Result<()> {
        // Only a home with tables can do without its beginning.
        if at.table.is_some() && self.in_file(self.good)? >= store.part {
            match self.next_file(store, bytes, at, tail) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    crate::err!("home: it couldn't go on in a new file, so {} goes on growing: {e}", super::CONTENT);
                    store.name_newest()?;
                }
            }
        }
        let good = self.in_file(self.good)?;
        // For writing, not for appending only: Windows shortens no file for a handle that may only append.
        let mut f = fs::OpenOptions::new().write(true).open(&self.path)?;
        if f.metadata()?.len() != good {
            // What a cut-off save left, on the disk as gone before anything stands behind it.
            f.set_len(good)?;
            f.sync_all()?;
        }
        let mut write = || {
            f.seek(SeekFrom::Start(good))?;
            f.write_all(bytes)?;
            f.sync_all()
        };
        if let Err(e) = write() {
            let _ = f.set_len(good);
            return Err(e);
        }
        self.at = at;
        self.tail = tail;
        self.good += bytes.len() as u64;
        Ok(())
    }
}

impl Store {
    /// Writes the whole home as a new file in `home.bin`'s place. `keep`: the one there now stays as an older file.
    pub(super) fn new_base(&self, at: At, all: &Change, next: u64, keep: bool) -> io::Result<Log> {
        self.new_base_in(at, all, next, keep, &[])
    }

    /// [`Store::new_base`] with the objects `order` names first and in that order ([`savelog::encode_base`]).
    fn new_base_in(&self, at: At, all: &Change, next: u64, keep: bool, order: &[u64]) -> io::Result<Log> {
        let mut at = if self.tables { at.with_tables() } else { at };
        let mut bytes = at.header();
        bytes.extend(savelog::encode_base(&mut at, all, next, now_ms(), order));
        let tail = savelog::sound(&bytes, savelog::HEADER).map_err(other)?;
        if self.tables {
            self.note_own(at.file)?;
        }
        let path = self.content_path();
        let fresh = path.with_extension("new");
        atomic_write(&fresh, &bytes)?;
        let put = || {
            if fs::read(&fresh)? != bytes {
                return Err(io::Error::other("the disk gave back other bytes than it was given"));
            }
            if keep && path.exists() {
                self.keep_before_update(&bytes)?;
                self.keep_older()?;
            }
            fs::rename(&fresh, &path)
        };
        put().inspect_err(|_| {
            let _ = fs::remove_file(&fresh);
        })?;
        sync_folder(&path);
        Ok(Log { path, at, good: bytes.len() as u64, tail, shift: Shift::default() })
    }

    /// The files whose tables this machine wrote itself, by their names ([`At::file`]), the newest last: only those are believed
    /// (pe-world's `savelog::by_place`). A home that came from elsewhere is read whole and gets a new base.
    fn own(&self) -> Vec<[u8; 16]> {
        let text = fs::read_to_string(self.dir().join(OWN)).unwrap_or_default();
        text.lines().filter_map(super::unhex16).collect()
    }

    pub(super) fn is_own(&self, file: [u8; 16]) -> bool {
        self.own().contains(&file)
    }

    /// Before the file itself is there. The ones before it stay noted: a failure in between leaves one of them.
    fn note_own(&self, file: [u8; 16]) -> io::Result<()> {
        let mut all = self.own();
        if all.last() == Some(&file) {
            return Ok(());
        }
        all.push(file);
        let hex = |f: &[u8; 16]| f.iter().map(|b| format!("{b:02x}")).chain(["\n".into()]).collect::<String>();
        let text: String = all.iter().skip(all.len().saturating_sub(4)).map(hex).collect();
        fs::create_dir_all(self.dir())?;
        atomic_write(&self.dir().join(OWN), text.as_bytes())
    }

    /// Before a file of another form takes its name, `home.bin` is copied to one that no save ever replaces ([`BEFORE_UPDATE`]): earlier
    /// versions of the game can't read the new form, and the older files are gone after two more bases. If it can't be copied, the
    /// home stays in the form it has. `new`: the first bytes of the new file.
    fn keep_before_update(&self, new: &[u8]) -> io::Result<()> {
        let mut head = Vec::new();
        fs::File::open(self.content_path())?.take(savelog::NAMED as u64).read_to_end(&mut head)?;
        if savelog::form(&head).is_some_and(|had| Some(had) != savelog::form(new)) {
            let kept = self.keep_aside(super::CONTENT, BEFORE_UPDATE)?;
            crate::err!("home: its file gets a new form; for earlier versions it is kept as {}", kept.display());
        }
        Ok(())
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
        self.name_newest()?;
        let path = self.content_path();
        let there = match self.followed(|r| r.clone())? {
            Some(r) => Some(r),
            None => match self.found(&path) {
                Ok(f) => f.ok().and_then(|f| f.log).filter(can_grow),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            },
        };
        if let Some(mut r) = there {
            let mut log = Log::of(self, &r)?;
            let age = now_ms().checked_sub(r.base_time).and_then(|a| u64::try_from(a).ok());
            // A base from the future was written while the clock was wrong.
            let old = age.is_none_or(|a| a > BASE_AGE.as_millis() as u64);
            // Written anew, a large home would cost all of it each day; its old parts are kept for one.
            let due = r.grown && log.shift == Shift::default() && (old || !self.older(1).exists());
            if let Some(m) = &self.memory {
                m.looked(r.state.objects.len());
            }
            let mut changed = r.state.change_to(content);
            if self.tables {
                changed.mark_new(&r.state);
            }
            let Changed { mut change, next, numbers } = changed;
            if !change.is_empty() {
                change.elsewhere = true;
                log.append(self, &change, next)?;
                log.wrote(&mut r, change, next);
            }
            self.remember(&r);
            let own = r.at.table.is_none() || self.is_own(r.at.file);
            return Ok(Put { log, state: r.state, numbers, due: due || !own, own });
        }
        let mut state = State::default();
        let mut changed = state.change_to(content);
        if self.tables {
            changed.mark_new(&state);
        }
        let Changed { change, next, numbers } = changed;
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
        Ok(Put { log, state: r.state, numbers, due: false, own: true })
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
    /// Its table can be believed.
    own: bool,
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
    /// The physics whose piles the file has; `None` until this session's first save, which compares every pile.
    physics: Option<Arc<Keyframe>>,
    /// For the file's table of contents, if it is one with tables.
    contents: Option<Contents>,
    ground: [f64; 2],
    /// The last save left something out that isn't here yet: a part of a file, or a script's row.
    left_out: bool,
    /// Cells that others have newer than this machine, as of the next save.
    old: BTreeSet<CellKey>,
    /// Cells that others had written here, each with the domain's step at which it was known that they are old in this machine's world.
    fetched: BTreeMap<CellKey, u64>,
    /// The session began with a part, and the file doesn't say yet in which cells time runs because of it.
    begins: bool,
    /// Why no table is tried now, though the file has one that stands.
    rest: Option<Rest>,
    /// What comes of the next table instead of it.
    #[cfg(test)]
    no_table: Option<TableError>,
    /// The next table is due whatever was saved.
    now: bool,
    /// The home's oldest part stays until it is this long.
    no_clearing: Option<u64>,
    /// The places that were read for the running world and that no save has had in it yet.
    on_its_way: OnItsWay,
    /// When a place was first asked for that no save could say yet.
    asked_first: Option<Instant>,
}

/// Cells of which the running world was given the file's copy, each alone or with all in it, and how many saves were without them
/// since. Until they are in it, nothing says that the file must not get somebody else's state of them: the running world would go on
/// from the older one, and what only the other had would come back in a later session.
#[derive(Default)]
struct OnItsWay(BTreeMap<CellKey, (bool, u8)>);

impl OnItsWay {
    fn read(&mut self, cells: impl IntoIterator<Item = (CellKey, bool)>) {
        self.0.extend(cells.into_iter().map(|(c, within)| (c, (within, 0))));
    }

    fn holds(&self, c: &CellKey) -> bool {
        // Up from it: there are fewer sizes than places.
        let mut at = *c;
        loop {
            if self.0.get(&at).is_some_and(|(within, _)| *within || at == *c) {
                return true;
            }
            if self.0.is_empty() || at.level >= pe_seams::cubes::TOP_LEVEL - 1 {
                return false;
            }
            at = at.parent();
        }
    }

    /// A save of a world that has the cells for which `here` holds: those are here, and what wasn't in two of them never came.
    fn saved(&mut self, here: impl Fn(&CellKey) -> bool) {
        self.0.retain(|c, (_, without)| {
            *without += 1;
            *without < 2 && !here(c)
        });
    }
}

/// After a table that couldn't be written or read. Until then every save says that only the whole file can be read, which costs
/// nothing, while each try would go over everything there is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rest {
    /// It is wrong in the file, or by other rules, and stays so.
    UntilABase,
    /// The disk said no: until the file is this long, or then.
    Until(u64, Instant),
}

impl Rest {
    fn after(e: &TableError, good: u64) -> Rest {
        match e {
            TableError::Bad => Rest::UntilABase,
            TableError::Io(_) => Rest::Until(good + (256 << 10), Instant::now() + Duration::from_secs(60)),
        }
    }

    fn is_over(self, good: u64) -> bool {
        matches!(self, Rest::Until(long, then) if good >= long || Instant::now() >= then)
    }
}

/// What a save wrote.
pub struct Wrote {
    pub objects: usize,
    pub gone: usize,
    pub piles: usize,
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
        let ids = pe_world::preset::home::content_ids(line, seed, content);
        // What a day has passed for, or a stop left there.
        if let Err(e) = store.tidy() {
            crate::err!("home: parts of it that aren't needed any more stay: {e}");
        }
        if let Some(part) = &content.part {
            return Running::open_part(store, part, &ids, exclude);
        }
        let put = store.put(content, true)?;
        let ground = [pe_world::preset::home::ground_y(content), pe_world::preset::home::floor_top(content)];
        Ok(Running::of(put, &ids, exclude, ground))
    }

    /// For a session that began with a part of the home: it goes on writing the file that `part` was read from.
    fn open_part(
        store: &Store,
        part: &InPart,
        ids: &[pe_seams::ObjectId],
        exclude: Vec<pe_seams::ObjectId>,
    ) -> io::Result<Running> {
        let (at, good, tail) = part.end;
        let log = Log::at(store, at, good, tail)?;
        let unlisted = log.unlisted().ok().filter(|_| log.stands().is_ok_and(|s| s));
        let unlisted = unlisted.ok_or_else(|| io::Error::other("the home's file is another one than was opened"))?;
        let mut tracker = Tracker::open(&part.part.state, ids, &part.numbers, exclude);
        tracker.keep_part(part.wide.clone(), &part.stood, part.part.state.steps);
        tracker.learn_part(&part.part, part.lost());
        Ok(Running {
            contents: Some(Contents::new(unlisted)),
            log,
            tracker,
            ground: part.wide.ground,
            due: false,
            base_failed: false,
            adrift: false,
            physics: None,
            left_out: false,
            old: BTreeSet::new(),
            fetched: BTreeMap::new(),
            begins: true,
            rest: None,
            #[cfg(test)]
            no_table: None,
            now: false,
            no_clearing: None,
            on_its_way: OnItsWay::default(),
            asked_first: None,
        })
    }

    /// For a world that no file holds yet: the first save has all of it. `line`: as for [`Running::open`].
    pub(super) fn new(store: &Store, line: (pe_seams::LineId, u64)) -> io::Result<Running> {
        let scenery = pe_world::preset::home::scenery_ids().to_vec();
        Running::open(store, &Content::default(), line, scenery)
    }

    /// Its folder has another name now: `store`'s.
    pub(super) fn follow(&mut self, store: &Store) {
        self.log.path = store.content_path();
    }

    /// `ids`: the objects the session made of the content, one for each of its items.
    /// `ground`: its heights ([`savelog::Wide::ground`]).
    pub(super) fn of(
        put: Put,
        ids: &[pe_seams::ObjectId],
        exclude: Vec<pe_seams::ObjectId>,
        ground: [f64; 2],
    ) -> Running {
        let Put { log, state, numbers, due, own } = put;
        let adrift = ids.len() != numbers.len();
        if adrift {
            crate::err!("home: {} objects were made of {} saved ones; it is written anew", ids.len(), numbers.len());
        }
        let (ids, numbers) = if adrift { (&[][..], &[][..]) } else { (ids, &numbers[..]) };
        // One without a table has none to go on from; a table that can't be read, is by other rules or by another machine
        // needs a new base.
        let (contents, rest) = match log.at.table.map(|_| log.unlisted()) {
            None => (None, None),
            Some(_) if !own => (None, Some(Rest::UntilABase)),
            Some(Ok(since)) => (Some(Contents::new(since)), None),
            Some(Err(e)) => (None, Some(Rest::after(&e, log.good))),
        };
        let due = due || rest == Some(Rest::UntilABase);
        let mut tracker = Tracker::open(&state, ids, numbers, exclude);
        if own && log.at.table.is_some() {
            tracker.keep_wide(&state, ground);
        }
        Running {
            contents,
            log,
            tracker,
            ground,
            due,
            base_failed: false,
            adrift,
            physics: None,
            left_out: false,
            old: BTreeSet::new(),
            fetched: BTreeMap::new(),
            begins: false,
            rest,
            #[cfg(test)]
            no_table: None,
            now: false,
            no_clearing: None,
            on_its_way: OnItsWay::default(),
            asked_first: None,
        }
    }

    /// What came from other players may be in the file already, though this session hasn't had it here yet.
    fn learn(&mut self, snap: &WorldSnapshot) -> io::Result<()> {
        let ids = self.tracker.unknown(snap);
        if ids.is_empty() {
            return Ok(());
        }
        let disk = OnDisk::open(&self.log.path)?;
        let known = match disk.by_place(self.log.good).and_then(|mut f| f.those(&ids)) {
            Ok(known) => known,
            Err(TableError::Io(e)) => return Err(e),
            // Without a table, all of the file says it.
            Err(TableError::Bad) => savelog::read(&fs::read(&self.log.path)?).map_err(other)?.state.only(&ids),
        };
        self.tracker.learn(&known);
        Ok(())
    }

    /// Whether places can be read from the file by themselves ([`Running::place`]).
    pub fn gives_places(&self) -> bool {
        !self.adrift && self.contents.is_some() && self.log.at.table.is_some_and(|t| t > 0)
    }

    /// Whether the file has all there was at the last save.
    pub fn has_all(&self) -> bool {
        !self.left_out
    }

    /// Notes for the next save from when or until when time runs in some cells. Only a file with tables has them.
    pub fn note(&mut self, notes: &[Note]) {
        if self.contents.is_some() {
            notes.iter().for_each(|n| self.tracker.note(*n));
        }
    }

    /// With the next save these cells are left out: others have them newer than this machine.
    pub fn leave_out(&mut self, cells: &BTreeSet<CellKey>) {
        self.old.clone_from(cells);
    }

    /// Cells of the home as they were saved last, for the world `now` to take in: `cells` are cubes, each alone or with every
    /// smaller cell in it that `holds` says yes to. An error says why they can't be read by themselves. From then on they are known here by
    /// the numbers the file has them under.
    pub fn place(
        &mut self,
        now: &WorldSnapshot,
        cells: &[(CellKey, bool)],
        holds: &dyn Fn(&CellKey) -> bool,
    ) -> Result<SavedPlace, Unread> {
        if self.adrift || self.contents.is_none() {
            return Err(Unread::now("the home's file has no table of contents"));
        }
        if self.log.at.table == Some(0) {
            let why = "nothing was saved in the home's file yet";
            // If no save ever works, nobody waits for it for good.
            let soon = self.asked_first.get_or_insert_with(Instant::now).elapsed() < 2 * super::SAVE_EVERY;
            return Err(if soon { Unread::not_yet(why) } else { Unread::now(why) });
        }
        let disk = OnDisk::open(&self.log.path).map_err(Unread::now)?;
        let part = disk.by_place(self.log.good).and_then(|mut f| f.near_in(cells, holds));
        let part = part.map_err(|e| match e {
            TableError::Io(e) => Unread::now(e),
            TableError::Bad => Unread::for_good("its table of contents is damaged"),
        })?;
        let place = now.place_of(&part, cells, holds);
        let place = place.map_err(|e| Unread::for_good(format!("it can't be opened by itself: {e:?}")))?;
        // One that was called back can be here by now, where it is.
        let lost = part.lost(&place.world).into_iter().filter(|x| !now.store().exists(*x));
        self.tracker.learn_part(&part, lost);
        self.on_its_way.read(place.cells.iter().map(|(c, k)| (*c, k.within)));
        Ok(place)
    }

    /// The file with its table up to date, to compare far cells with. An error says why there is none now.
    fn tabled(&mut self, store: &Store) -> Result<OnDisk, String> {
        if self.adrift || self.contents.is_none() || !self.log.stands().map_err(|e| e.to_string())? {
            return Err("the home's file has no table of contents".into());
        }
        let is_tabled = |disk: &OnDisk, good| disk.by_place(good).map(|f| f.is_tabled());
        let disk = OnDisk::open(&self.log.path).map_err(|e| e.to_string())?;
        // One that moved something without saying where can't be read before its table is written either.
        if matches!(is_tabled(&disk, self.log.good), Ok(true)) {
            return Ok(disk);
        }
        // Windows lets nobody else write a file that is open.
        drop(disk);
        self.now = true;
        self.table(store);
        let disk = OnDisk::open(&self.log.path).map_err(|e| e.to_string())?;
        match is_tabled(&disk, self.log.good) {
            Ok(true) => Ok(disk),
            _ => Err("the home's table of contents isn't up to date".into()),
        }
    }

    /// Which of these cells, as somebody far away has them, the file has otherwise.
    pub fn differs(&mut self, store: &Store, cells: &[CellIs]) -> Result<Vec<bool>, String> {
        let disk = self.tabled(store)?;
        disk.by_place(self.log.good).and_then(|f| f.differs(cells)).map_err(|e| format!("{e:?}"))
    }

    /// The cells for which `holds` that hold anything in the file.
    pub fn held_in(&mut self, store: &Store, holds: &dyn Fn(&CellKey) -> bool) -> Result<Vec<CellKey>, String> {
        let disk = self.tabled(store)?;
        disk.by_place(self.log.good).and_then(|f| f.held_in(holds)).map_err(|e| format!("{e:?}"))
    }

    /// (`47-storing-far-places.md` 3) Writes the cells `told`, of which `given` has what somebody else has there. Those that are in the file
    /// now as they are there come back, each with its hash. The running world knows nothing of it: what it has there is old. `asked`: the
    /// domain's step at which that was known. Those that it was given from the file and doesn't have yet are left out: neither stored nor
    /// older.
    pub fn far(&mut self, store: &Store, given: &FromFar, told: &[Told], asked: u64) -> Result<FarWrote, String> {
        let told: Vec<Told> = told.iter().filter(|t| !self.on_its_way.holds(&t.cell)).cloned().collect();
        if told.is_empty() {
            return Ok(FarWrote::default());
        }
        let cells: BTreeSet<CellKey> = told.iter().map(|t| t.cell).collect();
        self.tracker.take_out(&cells).map_err(|e| format!("{e:?}"))?;
        self.fetched.extend(cells.into_iter().map(|c| (c, asked)));
        let disk = self.tabled(store)?;
        let far = {
            let mut f = disk.by_place(self.log.good).map_err(|e| format!("{e:?}"))?;
            self.tracker.far(&mut f, &given.world, &given.piles, &told).map_err(|e| format!("{e:?}"))?
        };
        drop(disk);
        let cells = || told.iter().map(|t| t.cell);
        let Some(far) = far else { return Ok(FarWrote { older: cells().collect(), ..FarWrote::default() }) };
        let from = self.log.good;
        let written: BTreeSet<CellKey> = far.next.change.stood.iter().map(|n| n.cell).collect();
        // What isn't here yet isn't there either, and keeps its cell from counting as stored.
        let lacks = far.next.skipped + far.next.missing();
        let all = far.kept_out.is_empty() && lacks == 0;
        let bytes = self.log.append(store, &far.next.change, far.next.next).map_err(|e| e.to_string())?;
        let older = cells().filter(|c| !written.contains(c)).collect();
        let mut out = FarWrote {
            bytes: bytes.len() as u64,
            kept_out: far.kept_out.len(),
            lacks,
            files: far.next.lacks().collect(),
            older,
            stored: Vec::new(),
        };
        if all {
            out.stored = given.world.hash_of_each(&written).into_iter().collect();
        }
        if let Some(c) = &mut self.contents {
            c.far_saved(&far);
            if let Err(e) = c.saved(&bytes, from) {
                self.no_table_now(&e);
            }
        }
        self.tracker.far_saved(far);
        self.now = true;
        out.bytes += self.table(store);
        self.clear(store);
        Ok(out)
    }

    /// The running world contains these returns by now.
    pub fn set_past(&mut self, past: &Past) {
        self.tracker.set_past(past);
    }

    /// No table can be written for now, or read. One that is wrong for good goes with the whole file.
    fn no_table_now(&mut self, e: &TableError) {
        self.contents = None;
        let rest = Rest::after(e, self.log.good);
        self.due |= rest == Rest::UntilABase;
        self.rest = Some(rest);
    }

    /// The next save tries a table, and that is what comes of it.
    #[cfg(test)]
    pub(super) fn fails_a_table(&mut self, e: TableError) {
        (self.no_table, self.now) = (Some(e), true);
    }

    /// Whether no table is tried now, and then it is again.
    #[cfg(test)]
    pub(super) fn wakes(&mut self) -> bool {
        self.rest.take().is_some()
    }

    /// A new base is due with the next save, though one couldn't be written before.
    #[cfg(test)]
    pub(super) fn owes_a_base(&mut self) {
        (self.due, self.base_failed) = (true, false);
    }

    /// Saves what differs between `snap` and the last save; `None` if nothing does. The `last` one of a session has the
    /// domain's steps too, if that is all that differs.
    /// `physics` are of `snap`'s frame. Without them the file's piles stay as they are, and a new base that only tidies up
    /// waits for the next save that has them. One that has to be written, since the file is gone or doesn't fit, has no
    /// piles then: they come with that next save.
    pub fn save(
        &mut self,
        store: &Store,
        snap: &Arc<WorldSnapshot>,
        physics: Option<&Arc<Keyframe>>,
        last: bool,
    ) -> io::Result<Option<Wrote>> {
        store.not_newer()?;
        let stands = self.log.stands()?;
        // Of a state from before a cell was fetched from others that cell counts for nothing either.
        self.fetched.retain(|_, step| *step > snap.steps());
        let old: BTreeSet<CellKey> = self.old.iter().chain(self.fetched.keys()).copied().collect();
        let raw = snap;
        let snap = &if old.is_empty() || raw.is_whole() {
            raw.clone()
        } else {
            raw.without(&old).map_err(|e| io::Error::other(format!("without the old cells: {e:?}")))?
        };
        let stale = self.log.good.saturating_sub(self.tracker.size());
        let tables = store.tables && self.log.at.table.is_none();
        if self.contents.is_none() && self.log.at.table.is_some() && self.rest.is_none_or(|r| r.is_over(self.log.good))
        {
            // The next table starts from all there is.
            match self.log.unlisted() {
                Ok(since) => (self.contents, self.rest) = (Some(Contents::new(since)), None),
                Err(e) => self.no_table_now(&e),
            }
        }
        // One with a table lets its oldest part go instead ([`Running::clear`]).
        let stale = self.log.at.table.is_none() && stale > STALE && stale > self.tracker.size();
        let clear = self.due || tables || stale;
        let whole = !self.tracker.has_piles() || physics.is_some_and(|k| by_group(k).is_some());
        self.tracker.look(snap);
        if std::mem::take(&mut self.begins) {
            let runs = |(cell, within)| Note::new(cell, Until::Last, within);
            self.tracker.begins(raw.cells_here().map(runs));
        }
        self.learn(snap)?;
        // One that is here and old has arrived too: from then on `old` keeps it out of the file.
        self.on_its_way.saved(|c| raw.cell_since(c).is_some() && !self.old.contains(c));
        // A new base holds what is here. Where that isn't all, the file only grows; and if it is gone, nothing can be saved. A file without a
        // table has nothing from others yet, so all that this machine has is right for it. Whoever holds the whole domain has a map of it too.
        let mut anew = snap.clone();
        let must = !stands || self.adrift;
        let may = must || clear && !self.base_failed;
        // Adrift, the tracker doesn't know what the file has: then only the word that all of it is here counts. Whoever holds the whole domain leaves nothing
        // out as old (`to_save_of`). If that changes, a file that is gone couldn't be written anew here while anybody else is somewhere, and a save after a late
        // answer (`Job`) would take old places for right.
        let all = must && raw.holds_all().is_some() || !self.adrift && self.tracker.has_all(raw);
        if may && !snap.is_whole() && (tables || old.is_empty()) && all {
            anew = raw.as_whole();
        }
        let (all_here, whole_snap) = (anew.is_whole(), anew);
        if must || (clear && whole && all_here && !self.base_failed) {
            // A new file's table is made with it, also where the old one's couldn't be gone on from.
            let anew = self.contents.is_none() && (tables || self.log.at.table.is_some());
            if anew && !self.tracker.keeps_wide() {
                self.tracker.keep_wide(&State::default(), self.ground);
            }
            let (part, snap) = (snap, &whole_snap);
            let mut all = self.tracker.next(snap, true).map_err(other)?;
            self.add_piles(&mut all, physics, None);
            if anew {
                self.contents = Some(Contents::default());
            }
            let order = self.contents.as_mut().map(|c| {
                c.prepare(snap, &self.tracker, &mut all);
                c.order(&all)
            });
            if !stands && store.content_path().exists() {
                let aside = store.keep_aside(super::CONTENT, "found")?;
                crate::err!("home: another file was put in its place; kept as {}", aside.display());
            }
            let base = if stands && !self.adrift && all.lost > 0 {
                Err(io::Error::other(format!("{} of its pictures or files are in the old one only", all.lost)))
            } else {
                store.new_base_in(self.log.at.next_file(), &all.change, all.next, stands, &order.unwrap_or_default())
            };
            if anew && base.is_err() {
                self.contents = None;
            }
            match base {
                Ok(log) => {
                    let mut wrote = wrote(&all, log.good);
                    self.left_out = wrote.skipped + wrote.missing > 0;
                    (self.log, self.due, self.adrift) = (log, false, false);
                    self.tracker.saved(all);
                    // Written as if everything were here; from here on it is again what this machine has right, or nothing newer that others
                    // have would count for the cells that aren't.
                    self.tracker.has_only(part);
                    self.physics = physics.cloned();
                    self.rest = None;
                    match (self.log.unlisted(), &mut self.contents) {
                        (Ok(since), Some(c)) => c.new_file(since),
                        _ => self.contents = None,
                    }
                    wrote.bytes += self.table(store);
                    // A new file whose table is wrong at once isn't helped by yet another one.
                    self.due = false;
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
        self.add_piles(&mut next, physics, self.physics.as_deref());
        match &mut self.contents {
            Some(c) => c.prepare(snap, &self.tracker, &mut next),
            // Nobody follows what moves, so the table in the file can't be believed from here on.
            None => next.change.elsewhere = self.log.at.table.is_some(),
        }
        if last {
            next.closing();
        }
        if let Some(one) = next.missed.first() {
            let n = next.missed.len();
            crate::err!("home: {n} object(s) had changed and nothing said so, {one:?} the first; saved now");
        }
        let from = self.log.good;
        let bytes = self.log.append(store, &next.change, next.next)?;
        self.left_out = next.skipped + next.missing() > 0;
        let mut wrote = (!bytes.is_empty()).then(|| wrote(&next, bytes.len() as u64));
        self.tracker.saved(next);
        if let Some(c) = &mut self.contents {
            c.written();
        }
        if let (Some(w), Some(c)) = (&mut wrote, &mut self.contents) {
            if let Err(e) = c.saved(&bytes, from) {
                self.no_table_now(&e);
            }
            w.bytes += self.table(store);
        } else {
            // Also with nothing to write, if it has none yet or is owed one: places go from memory from here on, and only by the table are they
            // found in the file again.
            self.table(store);
        }
        if wrote.is_some() {
            self.clear(store);
        }
        if let Some(p) = physics {
            self.physics = Some(p.clone());
        }
        Ok(wrote)
    }

    /// Brings the file's table up to date if that is due, and gives how many bytes it took. One that can't be written is no
    /// fault of the save: the file is read whole from then on, until a table can be written again.
    fn table(&mut self, store: &Store) -> u64 {
        // Before the session's first save there is nothing to make one from. It isn't damaged for that.
        if self.contents.as_ref().is_some_and(|c| !c.follows()) {
            return 0;
        }
        // A file of the form without tables stays one until its next base.
        let due = std::mem::take(&mut self.now);
        // A file that has none yet gets one with the next save, whatever that writes.
        let none_yet = self.log.at.table == Some(0);
        let is_due = |c: &&mut Contents| (due || none_yet || c.due()) && self.log.at.table.is_some();
        let Some(c) = self.contents.as_mut().filter(is_due) else { return 0 };
        let table = |disk: &OnDisk, len: u64, at: &mut At| c.table(disk, len, at, &self.tracker, now_ms());
        #[cfg(test)]
        let table = |disk: &OnDisk, len: u64, at: &mut At| match self.no_table.take() {
            Some(e) => Err(e),
            None => table(disk, len, at),
        };
        match self.log.table(store, table) {
            Ok(n) => {
                c.tabled();
                n
            }
            Err(e) => {
                crate::err!("home: its table of contents wasn't written, so it opens whole: {e:?}");
                self.no_table_now(&e);
                0
            }
        }
    }

    /// Lets the oldest part of a home in several files go if enough of the home is out of date ([`clear::due`]). It costs that
    /// part and a reading of the home, and no save fails for it.
    fn clear(&mut self, store: &Store) {
        // With nothing waiting for a table: that has to follow what is saved again.
        if self.contents.is_none() || self.rest.is_some() {
            return;
        }
        if let Err(e) = self.cleared(store) {
            crate::err!("home: its oldest part stays: {e:?}");
            // Whatever it was, it isn't tried with every save.
            self.no_clearing = Some(self.log.good + store.part);
        }
    }

    fn cleared(&mut self, store: &Store) -> Result<(), TableError> {
        let begin = self.log.at.begin;
        if self.no_clearing.is_some_and(|n| self.log.good < n) || self.log.shift == Shift::default() {
            return Ok(());
        }
        let disk = OnDisk::open(&self.log.path)?;
        let Some((from, cut)) = disk.oldest(begin) else { return Ok(()) };
        let end = self.log.good;
        let to = match clear::due(&disk, &self.log.at, begin, end, store.part)? {
            clear::Due::Nothing => return Ok(()),
            clear::Due::Look => begin,
            clear::Due::Clear => cut,
        };
        let counts = clear::still_counts(&disk, from, to, end)?;
        // The next save may begin a new file, and Windows puts none in the place of one that is open.
        drop(disk);
        if to > begin {
            let bytes = self.log.append(store, &counts.again, counts.next)?;
            if let Some(c) = &mut self.contents {
                c.saved(&bytes, end)?;
            }
            // The table leads to it from now on, and then to nothing in the oldest part.
            self.now = true;
            self.table(store);
            if self.contents.is_none() {
                return Ok(());
            }
        }
        self.log.table(store, |disk, len, at| clear::table_from(disk, len, at, to, &counts, now_ms()))?;
        self.tracker.forget(&counts.dropped);
        if to > begin {
            store.tidy()?;
        }
        Ok(())
    }

    /// Adds to `next` the piles that changed between `before`, whose piles the file has, and `now`; all there are without
    /// `before`. Costs those that differ.
    fn add_piles(&self, next: &mut savelog::Next, now: Option<&Arc<Keyframe>>, before: Option<&Keyframe>) {
        let Some(now) = now.and_then(|k| by_group(k)) else { return };
        let before = before.and_then(by_group);
        let since = now.piles_since(before, self.tracker.keeps(next));
        let rows = since.rows.into_iter().map(|r| Rows { members: r.members, on: r.statics, bytes: r.bytes });
        let since = Since { all: before.is_none(), gone: since.gone.into_iter().collect(), rows: rows.collect() };
        self.tracker.add_piles(next, since);
    }
}

/// What came of writing far cells.
#[derive(Debug, Default)]
pub struct FarWrote {
    pub bytes: u64,
    /// The cells that are in the file as their giver has them. None if anything of them isn't.
    pub stored: Vec<(CellKey, Hash)>,
    /// The cells of which the file has a newer state, so nothing of them was written.
    pub older: Vec<CellKey>,
    /// Things that stay in another cell for now ([`savelog::Far::kept_out`]).
    pub kept_out: usize,
    /// Files and scripts that aren't here.
    pub lacks: usize,
    /// The files among them, each with whether it is a manifest, for whoever fetches them ([`crate::storing::Rounds::take_files`]).
    pub files: Vec<(BlobRef, bool)>,
}

/// The piles can be told from a keyframe by group alone.
fn by_group(k: &Keyframe) -> Option<&GroupedImage> {
    match k {
        Keyframe::Grouped(g) => Some(g),
        Keyframe::Whole { .. } => None,
    }
}

fn wrote(n: &savelog::Next, bytes: u64) -> Wrote {
    Wrote {
        objects: n.change.put.len(),
        gone: n.change.gone.len(),
        piles: n.change.piles.len(),
        bytes,
        skipped: n.skipped,
        missing: n.missing(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (@chunks-reviewer) What the running world was given from the file isn't written over with somebody else's state of it: not the cell, not
    /// what lies in one that was given whole. Until a save has it, which says so itself, or until two were without it. Red with
    /// nothing noted, and with it noted for good.
    #[test]
    fn a_place_that_is_on_its_way_is_left_alone() {
        let cell = |level: i32, x: i128| CellKey { level, c: [x, 0, 0] };
        let mut o = OnItsWay::default();
        assert!(!o.holds(&cell(-5, 3)));
        o.read([(cell(-5, 3), false), (cell(-4, 8), true)]);
        let holds =
            |o: &OnItsWay| [cell(-5, 3), cell(-6, 6), cell(-4, 8), cell(-6, 35), cell(-3, 4)].map(|c| o.holds(&c));
        assert_eq!(holds(&o), [true, false, true, true, false]);
        o.saved(|c| *c == cell(-5, 3));
        assert_eq!(holds(&o), [false, false, true, true, false], "one is here by now");
        o.saved(|_| false);
        assert_eq!(holds(&o), [false; 5], "the other never came");
    }
}
