//! (`103-saved-to-merge-later.md`, 3) What is done while somebody is apart, on the disk while it goes on: a crash or a power cut costs what was done in the last two seconds, and nothing before that.
//!
//! - **A folder for each parting,** `domains/apart/<pid>-<nanos>/`, made once it has lasted ten seconds ([`super::apart::KEPT_AFTER_S`]) or there is a megabyte of actions. It goes once nobody is apart any more, or this
//!   player's version has all of it. Whatever else ends the game leaves it there, for a merge later: nothing sweeps it.
//! - **[`LOG`] is only ever added to,** each part with its own hash. A damaged part costs that part, and one that was cut off as it was written costs nothing that [`NEWEST`] doesn't have.
//! - **[`NEWEST`] is written anew every two seconds,** next to the old one and then renamed: what may still change, and what isn't a whole piece yet. It says how many parts the log has, so
//!   that one that is missing shows.
//! - **A full disk loses nothing while the game runs:** what doesn't fit stays in memory, packed, and is tried again.
//! - **All of it on a thread of its own.** The tick only hands over.
//!
//! **The world that went on without somebody** goes on being written after they went out, as [`Shared::over`] says: a merge needs all of it up to the day it is done.
//! - **Every admin's PC in the domain does,** each for itself. A guest's does as long as they are in it, and nothing of it stays with them.
//! - **An admin's next session of that domain writes on,** in another folder: another line, and other frames. It begins from the state that it is opened with ([`open_for`]).
//!
//! **What was done far away** from an admin is fetched for it ([`super::far`]).
//!
//! **Files:** those that an action since the parting names, and the last common state doesn't, are in it. What that names was everybody's, and others have it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use bytes::Bytes;
use pe_seams::holding::Holds;
use pe_seams::returning::Common;
use pe_seams::{Frame, Hash, LineId, MemberKey};
use pe_world::WorldSnapshot;

use super::apart::{self, Apart, Files, Gets, Unread};

/// The names of the two, in the folder of the parting.
pub const LOG: &str = "log.bin";
pub const NEWEST: &str = "newest.bin";
/// The keys of those it was kept for who have nothing left to put together, 32 bytes each, in an admin's log that nobody writes any more.
const DONE: &str = "done.bin";
/// Of whom an admin's PC knows that all of a game of theirs is in: one entry each of [`GONE_LEN`] bytes, in `domains/`.
const GONE: &str = "all-in.bin";
const GONE_LEN: usize = 16 + 32 + 32 + 8;
const MAGIC: [u8; 4] = *b"PEKL";
/// Another one only if whoever knows this one alone would merge it wrongly.
const FORMAT: u32 = 1;
/// A part's kind, its length, and a check of both.
const HEAD: usize = 1 + 8 + 8;
/// With less than this free on the drive nothing more is written: the domain's own saves go first.
const LEAST_FREE: u64 = 5 << 29;
/// The same for a world that is kept as it goes on without somebody: other admins may have it too.
const LEAST_FREE_OF_SHARED: u64 = 5 << 30;
/// How soon it is tried again after that, or after an error.
const AGAIN: Duration = Duration::from_secs(10);

/// What may still change, as of now.
pub struct Newest {
    /// Without its actions, its common state and what else the log has.
    pub about: Apart,
    /// The actions that aren't in a piece yet, as they came.
    pub acts: Vec<u8>,
    pub world: Arc<WorldSnapshot>,
}

enum ToDisk {
    /// This piece, as it came, under this number.
    Put(u64, Vec<u8>, Option<Arc<WorldSnapshot>>),
    /// The one with this number, packed.
    Get(u64, Sender<io::Result<Vec<u8>>>),
    /// What a replay starts from.
    Head(Common, Holds),
    /// It is written once something names it.
    Module(Hash, Bytes),
    Newest(Box<Newest>),
    /// What somebody sent of what was done far away, for under this number, and the world as it is now, for the files that it names.
    Far(u64, Box<super::far::ToLookAt>, Option<Arc<WorldSnapshot>>),
    /// How some places really were, as they are written, under this number.
    Real(u64, Vec<u8>),
    /// Nobody needs it any more.
    Over,
}

/// How much is free on the drive, if that can be read.
type Free = Box<dyn FnMut() -> Option<u64> + Send>;

/// The folder they are in, which a thread of its own packs for, writes and reads one after the other. It is closed with the last who has it.
pub struct OnDisk {
    to: Option<Sender<ToDisk>>,
    /// The number of the next piece, whoever puts it there: two copies go on in the same file.
    next: std::sync::atomic::AtomicU64,
    /// Something waits in memory, since the drive is full or doesn't work.
    waits: Arc<AtomicBool>,
}

impl OnDisk {
    pub fn new((dir, lock): (PathBuf, crate::net::SpillLock)) -> io::Result<OnDisk> {
        let of = dir.clone();
        OnDisk::with((dir, lock), Box::new(move || pe_agree::store::Fs::free(&mut pe_agree::store::StdFs, &of).ok()))
    }

    fn with((dir, lock): (PathBuf, crate::net::SpillLock), free: Free) -> io::Result<OnDisk> {
        let mut log = Log::new(dir.clone(), free)?;
        let (to, told) = channel();
        let waits = Arc::clone(&log.told);
        let run = move || {
            crate::world::step_back();
            told.into_iter().for_each(|what| log.does(what));
            let over = log.over;
            // Before that nobody else can take the folder for one that a crash left.
            if !over {
                log.last_try();
            }
            drop(log);
            if over {
                let _ = std::fs::remove_file(dir.join(LOG));
                let _ = std::fs::remove_file(dir.join(NEWEST));
            }
            drop(lock);
            if over {
                let _ = std::fs::remove_dir(&dir);
            }
        };
        // It ends once nobody can tell it anything any more. The game doesn't wait for that.
        drop(std::thread::Builder::new().name("since-the-parting".into()).spawn(run)?);
        Ok(OnDisk { to: Some(to), next: Default::default(), waits })
    }

    /// If its thread is gone, whoever asks for a piece hears that.
    fn tell(&self, what: ToDisk) {
        if let Some(to) = &self.to {
            drop(to.send(what));
        }
    }

    /// Its number. `world`: as it is now, for the files that the actions name.
    pub fn put(&self, piece: Vec<u8>, world: Option<Arc<WorldSnapshot>>) -> u64 {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        self.tell(ToDisk::Put(n, piece, world));
        n
    }

    /// The piece with this number, packed. Not in the tick.
    pub fn get(&self, n: u64) -> io::Result<Vec<u8>> {
        let gone = || io::Error::other("nobody writes it any more");
        let (says, said) = channel();
        self.to.as_ref().ok_or_else(gone)?.send(ToDisk::Get(n, says)).map_err(|_| gone())?;
        said.recv().map_err(|_| gone())?
    }

    pub fn head(&self, common: &Common, began: &Holds) {
        self.tell(ToDisk::Head(common.clone(), began.clone()));
    }

    pub fn module(&self, hash: Hash, module: Bytes) {
        self.tell(ToDisk::Module(hash, module));
    }

    pub fn newest(&self, newest: Newest) {
        self.tell(ToDisk::Newest(Box::new(newest)));
    }

    /// It is looked at first. If it is right it gets a number, which its [`super::far::Asks`] hears.
    pub fn far(&self, what: super::far::ToLookAt, world: Option<Arc<WorldSnapshot>>) {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        self.tell(ToDisk::Far(n, Box::new(what), world));
    }

    /// How some places really were ([`apart::real_bytes`]). Its number, as [`Self::put`] has it.
    pub fn real(&self, real: Vec<u8>) -> u64 {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        self.tell(ToDisk::Real(n, real));
        n
    }

    /// Whether a crash would lose what was done since the drive got full.
    pub fn waits(&self) -> bool {
        self.waits.load(Ordering::Relaxed)
    }

    /// The folder goes as soon as nobody has it any more.
    pub fn is_over(&self) {
        self.tell(ToDisk::Over);
    }
}

/// One that is still to be written.
struct Waits {
    kind: u8,
    body: Vec<u8>,
    /// The piece's, if it is one.
    n: Option<u64>,
}

/// What the thread has.
struct Log {
    dir: PathBuf,
    file: std::fs::File,
    end: u64,
    /// How many parts are in it.
    parts: u64,
    /// Where each piece lies, and how long it is.
    lies: BTreeMap<u64, (u64, usize)>,
    waits: VecDeque<Waits>,
    /// When something couldn't be written last.
    failed: Option<Instant>,
    /// That is said once until it goes again.
    told: Arc<AtomicBool>,
    /// With less than this free nothing is written.
    least: u64,
    free: Free,
    files: Option<Named>,
    /// Those that are here and that nothing names yet.
    modules: BTreeMap<Hash, Bytes>,
    over: bool,
}

/// The files that an action since the parting names, and the last common state doesn't.
struct Named {
    then: Arc<WorldSnapshot>,
    before: BTreeMap<[u8; 32], pe_world::BlobRef>,
    named: BTreeMap<[u8; 32], pe_world::BlobRef>,
    written: BTreeSet<[u8; 32]>,
    /// The scripts' modules that something names, and which of them are in the log.
    modules: apart::Modules,
    wrote: BTreeSet<Hash>,
}

impl Named {
    /// The contents of those that are here and weren't written yet.
    fn by(&mut self, acts: &[super::packed::Run], now: &WorldSnapshot) -> Vec<Bytes> {
        let had = (std::mem::take(&mut self.before), std::mem::take(&mut self.named));
        let mut of = Files::going_on(&self.then, now, had.0, had.1, std::mem::take(&mut self.modules));
        acts.iter().flat_map(|r| &r.entries).for_each(|e| of.named_by(e));
        let mut out = Vec::new();
        for (hash, r) in of.are_new() {
            if !self.written.contains(hash)
                && let Some(bytes) = now.blob_store().get(r)
            {
                self.written.insert(*hash);
                out.push(Bytes::copy_from_slice(&bytes));
            }
        }
        (self.before, self.named, self.modules) = of.done();
        out
    }

    fn lacks(&self) -> Vec<[u8; 32]> {
        let is_new = |h: &&[u8; 32]| !self.before.contains_key(*h) && !self.written.contains(*h);
        self.named.keys().filter(is_new).copied().collect()
    }

    fn unbuilt(&self) -> Vec<apart::Unbuilt> {
        self.modules.values().filter(|u| !self.wrote.contains(&u.module)).copied().collect()
    }
}

fn check(kind: u8, len: u64) -> [u8; 8] {
    let hash = Hash::plain(&[&[kind][..], &len.to_le_bytes()].concat());
    hash.0[..8].try_into().expect("8 of 32")
}

impl Log {
    fn new(dir: PathBuf, free: Free) -> io::Result<Log> {
        let mut file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(dir.join(LOG))?;
        file.write_all(&[&MAGIC[..], &FORMAT.to_le_bytes()].concat())?;
        Ok(Log {
            dir,
            file,
            end: 8,
            parts: 0,
            lies: BTreeMap::new(),
            waits: VecDeque::new(),
            failed: None,
            told: Arc::default(),
            least: LEAST_FREE,
            free,
            files: None,
            modules: BTreeMap::new(),
            over: false,
        })
    }

    fn does(&mut self, what: ToDisk) {
        match what {
            ToDisk::Put(n, piece, world) => {
                let packed = super::packed::pack(&piece);
                drop(piece);
                self.add_files(&packed, world.as_deref());
                self.add(apart::ACTS, packed, Some(n));
            }
            ToDisk::Get(n, says) => drop(says.send(self.piece(n))),
            ToDisk::Head(common, began) => self.head(&common, &began),
            ToDisk::Module(h, m) => {
                self.modules.insert(h, m);
                self.add_modules();
            }
            ToDisk::Newest(newest) => self.newest(*newest),
            ToDisk::Far(n, what, world) => match what.is_right() {
                Some(runs) => {
                    let piece = what.answer.piece.clone();
                    self.add_files(&piece, world.as_deref());
                    self.add(apart::ACTS, piece, Some(n));
                    what.is_done(&runs, Some(n));
                }
                None => what.is_done(&[], None),
            },
            ToDisk::Real(n, real) => self.add(apart::REAL, real, Some(n)),
            ToDisk::Over => self.over = true,
        }
    }

    fn head(&mut self, common: &Common, began: &Holds) {
        let (Some(state), Ok(then)) = ((common.pack)(), Arc::clone(&common.world).downcast::<WorldSnapshot>()) else {
            return crate::err!(
                "regions: the last common state can't be packed, so what is done since the parting isn't kept"
            );
        };
        let (_, before, modules) = Files::of(&then, &then).done();
        let (named, written, wrote) = Default::default();
        self.files = Some(Named { then, before, named, written, modules, wrote });
        self.add(apart::BEGAN, apart::holds_bytes(began), None);
        self.add(apart::OLD, apart::old_bytes(&common.old), None);
        self.add(apart::BASE, apart::base_bytes(common.at, &state), None);
        // What came before that.
        for n in self.lies.keys().copied().collect::<Vec<_>>() {
            let Ok(piece) = self.piece(n) else { continue };
            self.add_files(&piece, None);
        }
        crate::out!("regions: what is done since the parting is kept in {}", self.dir.display());
    }

    fn add_files(&mut self, piece: &[u8], now: Option<&WorldSnapshot>) {
        let Some(mut files) = self.files.take() else { return };
        let then = Arc::clone(&files.then);
        let runs = super::packed::read(piece).unwrap_or_default();
        for bytes in files.by(&runs, now.unwrap_or(&then)) {
            self.add(apart::FILE_BYTES, bytes.to_vec(), None);
        }
        self.files = Some(files);
        self.add_modules();
    }

    /// Those that something names by now.
    fn add_modules(&mut self) {
        let Some(files) = &mut self.files else { return };
        let is_named = |h: &Hash, _: &mut Bytes| files.modules.contains_key(h);
        let new: Vec<(Hash, Bytes)> = self.modules.extract_if(.., is_named).collect();
        files.wrote.extend(new.iter().map(|m| m.0));
        new.into_iter().for_each(|(h, m)| self.add(apart::MODULE, [&h.0[..], &m].concat(), None));
    }

    fn add(&mut self, kind: u8, body: Vec<u8>, n: Option<u64>) {
        self.waits.push_back(Waits { kind, body, n });
        self.write();
    }

    /// Whether anything may be written now.
    fn may(&mut self) -> bool {
        if self.failed.is_some_and(|at| at.elapsed() < AGAIN) {
            return false;
        }
        match (self.free)() {
            Some(n) if n < self.least => {
                self.has_failed(format!("only {:.1} GB are free on the drive", n as f64 / f64::from(1 << 30)));
                false
            }
            _ => true,
        }
    }

    fn has_failed(&mut self, why: String) {
        self.failed = Some(Instant::now());
        if !self.told.swap(true, Ordering::Relaxed) {
            crate::err!(
                "regions: what is done since the parting stays in memory for now, and a crash would lose it: {why}"
            );
        }
    }

    /// Whatever waits, one after the other. The first that can't be written ends it, and nothing of it counts.
    fn write(&mut self) {
        if self.waits.is_empty() || !self.may() {
            return;
        }
        while let Some(w) = self.waits.front() {
            let len = w.body.len();
            let head = [&[w.kind][..], &(len as u64).to_le_bytes(), &check(w.kind, len as u64)].concat();
            let hash = blake3::Hasher::new().update(&head).update(&w.body).finalize();
            let mut put = || {
                self.file.seek(io::SeekFrom::Start(self.end))?;
                self.file.write_all(&head)?;
                self.file.write_all(&w.body)?;
                self.file.write_all(hash.as_bytes())?;
                self.file.sync_data()
            };
            if let Err(e) = put() {
                return self.has_failed(e.to_string());
            }
            if let Some(n) = w.n {
                self.lies.insert(n, (self.end + HEAD as u64, len));
            }
            self.end += (HEAD + len + 32) as u64;
            self.parts += 1;
            self.waits.pop_front();
        }
        self.failed = None;
        self.told.store(false, Ordering::Relaxed);
    }

    fn last_try(&mut self) {
        self.failed = None;
        self.write();
    }

    fn piece(&mut self, n: u64) -> io::Result<Vec<u8>> {
        if let Some(w) = self.waits.iter().find(|w| w.n == Some(n)) {
            return Ok(w.body.clone());
        }
        let (from, len) = *self.lies.get(&n).ok_or_else(|| io::Error::other("no such piece"))?;
        let mut b = vec![0; len];
        self.file.seek(io::SeekFrom::Start(from))?;
        self.file.read_exact(&mut b)?;
        Ok(b)
    }

    fn newest(&mut self, newest: Newest) {
        self.least = match &newest.about.shared {
            Some(s) if s.over => LEAST_FREE_OF_SHARED,
            _ => LEAST_FREE,
        };
        let packed = super::packed::pack(&newest.acts);
        self.add_files(&packed, Some(&newest.world));
        self.write();
        let lacks = self.files.as_ref().map(Named::lacks).unwrap_or_default();
        let unbuilt = self.files.as_ref().map(Named::unbuilt).unwrap_or_default();
        let parts = self.parts + self.waits.len() as u64;
        // An older one is better than none.
        if !self.may() {
            return;
        }
        let wrote = apart::newest_bytes(&newest.about, &packed, (&lacks, &unbuilt), parts)
            .and_then(|b| super::atomic_write(&self.dir.join(NEWEST), &b));
        match wrote {
            Err(e) => self.has_failed(e.to_string()),
            // Else it would be said again only once a whole piece has been written.
            Ok(()) if self.waits.is_empty() => {
                self.failed = None;
                self.told.store(false, Ordering::Relaxed);
            }
            Ok(()) => {}
        }
    }
}

/// The parts of a log one after the other, each with what it says if that is as it was written. It ends where one isn't whole.
fn parts(mut b: &[u8]) -> impl Iterator<Item = (u8, Option<&[u8]>)> {
    std::iter::from_fn(move || {
        let (head, rest) = b.split_first_chunk::<HEAD>()?;
        let (kind, len) = (head[0], u64::from_le_bytes(head[1..9].try_into().ok()?));
        if head[9..] != check(kind, len) {
            return None;
        }
        let (body, rest) = rest.split_at_checked(usize::try_from(len).ok()?)?;
        let (hash, rest) = rest.split_first_chunk::<32>()?;
        b = rest;
        let is = blake3::Hasher::new().update(head).update(body).finalize();
        Some((kind, (is.as_bytes() == hash).then_some(body)))
    })
}

/// What a crash left in this folder, or somebody who went while they were apart. If a part of it is damaged or missing, it says so ([`Apart::missing_from`]), and the rest is there.
pub fn read(dir: &Path) -> Result<Apart, Unread> {
    let there = |name: &str| std::fs::read(dir.join(name)).map_err(|_| Unread::Damaged);
    let log = there(LOG)?;
    let (head, rest) = log.split_first_chunk::<8>().ok_or(Unread::Damaged)?;
    let format = u32::from_le_bytes(head[4..].try_into().expect("4 of 8"));
    if head[..4] != MAGIC || format < FORMAT {
        return Err(Unread::Damaged);
    }
    if format > FORMAT {
        return Err(Unread::Newer(format));
    }
    let (mut gets, mut n) = (Gets::default(), 0);
    for (kind, body) in parts(rest) {
        // What can't be read counts as missing.
        if body.is_some_and(|b| gets.part(kind, b).is_some()) {
            n += 1;
        }
    }
    let parts = gets.all_of(&there(NEWEST)?)?;
    let mut a = gets.done().ok_or(Unread::Damaged)?;
    if parts.is_none_or(|p| n < p) {
        a.missing_from = Some(a.base.0);
    }
    Ok(a)
}

/// The folder that all of them are in, beside the versions'.
fn all_in(data: &Path) -> PathBuf {
    data.join("domains").join("apart")
}

/// A new one, held as long as somebody writes it.
pub fn folder(data: &Path) -> io::Result<(PathBuf, crate::net::SpillLock)> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = all_in(data).join(format!("{}-{nanos}", std::process::id()));
    crate::net::SpillLock::take(&dir).map(|lock| (dir, lock))
}

/// What the newest seconds of a log say of it.
fn newest_of(dir: &Path) -> Option<Gets> {
    let mut gets = Gets::default();
    gets.all_of(&std::fs::read(dir.join(NEWEST)).ok()?).ok()?;
    Some(gets)
}

/// The folders of an admin's logs of this domain that nobody writes, each with whether that time apart was over there, and with those who may still have something to put together with it.
fn admins(data: &Path, domain: &[u8; 16]) -> Vec<(PathBuf, bool, BTreeSet<MemberKey>)> {
    let of = |d: PathBuf| {
        let gets = newest_of(&d)?;
        let (shared, record) = gets.whose().filter(|(s, _)| s.admin)?;
        crate::genesis::Genesis::decode(record).ok().filter(|r| r.domain == *domain)?;
        let done = std::fs::read(d.join(DONE)).unwrap_or_default();
        let is_done = |k: &MemberKey| done.as_chunks::<32>().0.contains(&k.0);
        let out = shared.out.iter().filter(|k| !is_done(k)).copied().collect();
        Some((d, shared.over, out))
    };
    left(data).into_iter().filter_map(of).collect()
}

/// For whom an admin's log of this domain is still kept here, so that their next session of it writes on.
pub fn open_for(data: &Path, domain: &[u8; 16]) -> Vec<MemberKey> {
    admins(data, domain).into_iter().flat_map(|a| a.2).collect::<BTreeSet<_>>().into_iter().collect()
}

/// These have nothing left to put together with this domain, as their games say. What was kept for nobody else goes. One that was written while its player was still apart may be of their own side, and stays.
pub fn have_nothing(data: &Path, domain: &[u8; 16], who: &BTreeSet<MemberKey>) {
    for (dir, over, out) in admins(data, domain) {
        let done: Vec<u8> = out.intersection(who).flat_map(|k| k.0).collect();
        if done.is_empty() {
            continue;
        }
        if over && out.is_subset(who) {
            crate::out!("regions: nobody needs {} any more, so it goes", dir.display());
            take_away(&dir);
            continue;
        }
        let wrote = std::fs::OpenOptions::new().append(true).create(true).open(dir.join(DONE));
        if let Err(e) = wrote.and_then(|mut f| f.write_all(&done)) {
            crate::err!("regions: {} stays for somebody who doesn't need it: {e}", dir.display());
        }
    }
}

/// All that `who` did in this session up to that frame, their last action that came here, is in the domain, also what they did while they were apart. They went after that, and what lies on their own PC of it is nothing to merge
/// any more. What they did later may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllOf {
    pub line: LineId,
    pub who: MemberKey,
    pub to: Frame,
}

fn gone_file(data: &Path) -> PathBuf {
    data.join("domains").join(GONE)
}

/// Writes that down for good: it is small, and whoever has such a log may come back at any time.
pub fn has_all_of(data: &Path, domain: &[u8; 16], who: &[AllOf]) {
    // One after the other: each reads what is there and writes all of it.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let file = gone_file(data);
    let mut all = match std::fs::read(&file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            return crate::err!("regions: {} can't be read, so nothing is added to it: {e}", file.display());
        }
        all => all.unwrap_or_default(),
    };
    // Behind half an entry nothing could be read.
    all.truncate(all.len() - all.len() % GONE_LEN);
    for a in who {
        all.extend_from_slice(domain);
        all.extend_from_slice(&a.line.0.0);
        all.extend_from_slice(&a.who.0);
        all.extend_from_slice(&a.to.0.to_le_bytes());
    }
    let wrote = std::fs::create_dir_all(data.join("domains")).and_then(|()| super::atomic_write(&file, &all));
    if let Err(e) = wrote {
        crate::err!("regions: it isn't written down that all is in of somebody who left: {e}");
    }
}

/// What this PC knows of that, for whoever merges.
pub fn all_of(data: &Path, domain: &[u8; 16]) -> Vec<AllOf> {
    let all = std::fs::read(gone_file(data)).unwrap_or_default();
    let of = |b: &[u8; GONE_LEN]| {
        let (d, b) = b.split_first_chunk::<16>()?;
        let (line, b) = b.split_first_chunk::<32>()?;
        let (who, to) = b.split_first_chunk::<32>()?;
        let to = Frame(u64::from_le_bytes(to.try_into().ok()?));
        (d == domain).then_some(AllOf { line: LineId(Hash(*line)), who: MemberKey(*who), to })
    };
    all.as_chunks::<GONE_LEN>().0.iter().filter_map(of).collect()
}

/// Something of a player's that was never put together with the others' world, as their game says it to every other one ([`crate::join::AppMsg::Unmerged`]): then those go on keeping that world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unmerged {
    pub line: LineId,
    /// The first frame that the two don't share.
    pub parted: Frame,
    /// The version that was saved of it. `None` if their game ended while they were apart.
    pub version: Option<[u8; 16]>,
}

/// What this PC has of `domain` that was never put together with the others' world, each with whose it is.
pub fn unmerged(data: &Path, domain: &[u8; 16]) -> Vec<(MemberKey, Unmerged)> {
    let of = |gets: &Gets, version: Option<[u8; 16]>| {
        let (who, line, parted, record) = gets.of_whom()?;
        let is_it = crate::genesis::Genesis::decode(record).is_ok_and(|r| r.domain == *domain);
        is_it.then_some((who, Unmerged { line, parted, version }))
    };
    let logs = left(data).into_iter().filter_map(|d| {
        let gets = newest_of(&d)?;
        of(&gets, None).filter(|_| gets.whose().is_none_or(|(s, _)| !s.over))
    });
    let versions = super::versions::Versions::beside(&data.join("identity"));
    let saved = versions.of_domain(domain).into_iter();
    let saved = saved.filter_map(|(id, dir)| of(&apart::about_of(&dir.join(apart::FILE))?, Some(id)));
    logs.chain(saved).collect()
}

/// Takes away what is in a folder that nobody holds.
fn take_away(dir: &Path) {
    for name in [LOG, NEWEST, DONE, crate::net::SPILL_LOCK] {
        let _ = std::fs::remove_file(dir.join(name));
    }
    let _ = std::fs::remove_dir(dir);
}

/// Why a log is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Its end can't be read, so nobody knows.
    Unreadable,
    /// This player's own game ended while they were cut off from every admin.
    Own,
    /// It is an admin's, and somebody was cut off from them as their game ended.
    Open,
    /// The world went on without somebody.
    Over,
}

/// A log as Domains lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub why: Why,
    pub dir: PathBuf,
    /// The domain's name, as somebody else's is called.
    pub label: String,
    /// Whoever was cut off, with [`Why::Open`] and [`Why::Over`].
    pub out: Vec<MemberKey>,
    pub bytes: u64,
    /// A game writes it now, so it can't be deleted.
    pub written: bool,
}

/// All of them that are for a merge later. One whose end can't be read is listed too: only a person takes it away.
pub fn list(data: &Path) -> Vec<Listed> {
    let left = left(data);
    let mut out = Vec::new();
    for dir in std::fs::read_dir(all_in(data)).into_iter().flatten().flatten().map(|d| d.path()) {
        let written = !left.contains(&dir);
        let gets = newest_of(&dir);
        let shared = gets.as_ref().and_then(|g| g.whose()).map(|(s, _)| s.clone()).unwrap_or_default();
        // While it lasts nobody needs to know of it, and a guest's goes with their game.
        if written && !(shared.over && shared.admin) {
            continue;
        }
        let why = match (&gets, shared.over, shared.admin && !shared.out.is_empty()) {
            (None, ..) => Why::Unreadable,
            (_, true, _) => Why::Over,
            (_, _, true) => Why::Open,
            _ => Why::Own,
        };
        let record = gets.as_ref().and_then(|g| crate::genesis::Genesis::decode(g.of_whom()?.3).ok());
        out.push(Listed {
            label: record.as_ref().map(crate::net::domain_label).unwrap_or_default(),
            why,
            out: if matches!(why, Why::Open | Why::Over) { shared.out } else { Vec::new() },
            bytes: bytes_in(&dir),
            written,
            dir,
        });
    }
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    out
}

fn bytes_in(dir: &Path) -> u64 {
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten();
    files.filter_map(|f| Some(f.metadata().ok()?.len())).sum()
}

/// Deletes one of [`list`], if no game writes it.
pub fn delete(data: &Path, dir: &Path) {
    if left(data).iter().any(|d| d == dir) {
        take_away(dir);
    }
}

/// Those that no running game writes: what a crash left, or somebody who went while they were apart. One without a common state, from its first seconds, can't be merged from, and goes. So does a guest's
/// of a world that went on without somebody else, or with an admin on their side, who has it too.
pub fn left(data: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for d in std::fs::read_dir(all_in(data)).into_iter().flatten().flatten().map(|d| d.path()) {
        let lock = d.join(crate::net::SPILL_LOCK);
        let is_held = match std::fs::File::open(&lock) {
            Ok(f) => f.try_lock().is_err(),
            Err(e) => e.kind() != io::ErrorKind::NotFound,
        };
        if is_held {
            continue;
        }
        let is_guests = |g: &Gets| g.whose().is_some_and(|(s, _)| !s.admin && (s.over || s.with_admin));
        let goes = match d.join(NEWEST).exists() {
            true => newest_of(&d).as_ref().is_some_and(is_guests),
            false => is_without_a_start(&d.join(LOG)),
        };
        if goes { take_away(&d) } else { out.push(d) }
    }
    out.sort();
    out
}

/// Whether a log can be read to its end and has no common state. By the parts' heads alone: it may be long.
fn is_without_a_start(log: &Path) -> bool {
    let look = || -> io::Result<bool> {
        let mut f = std::fs::File::open(log)?;
        let end = f.metadata()?.len();
        let mut at = 8;
        while at + HEAD as u64 <= end {
            let mut head = [0; HEAD];
            f.seek(io::SeekFrom::Start(at))?;
            f.read_exact(&mut head)?;
            let len = u64::from_le_bytes(head[1..9].try_into().expect("8 of 17"));
            if head[9..] != check(head[0], len) || head[0] == apart::BASE {
                return Ok(false);
            }
            at = at.saturating_add(len).saturating_add((HEAD + 32) as u64);
        }
        Ok(true)
    };
    look().unwrap_or(false)
}

/// Says on the console what is left. Not all of it is read: it may be long, and nothing is done with it yet.
pub fn tells_what_is_left(data: &Path) {
    for d in left(data) {
        let mb = bytes_in(&d) as f64 / 1e6;
        let of = newest_of(&d).and_then(|g| Some((g.spans()?, g.whose().map_or(0, |(s, _)| s.out.len()))));
        match of {
            Some(((from, to), out)) => crate::out!(
                "regions: what was done apart from others, frames {} to {}, was never put together with theirs and is kept for {out} of them: {} ({mb:.1} MB)",
                from.0,
                to.0,
                d.display()
            ),
            None => crate::err!(
                "regions: what was done apart from others was never put together with theirs, and its end can't be read: {} ({mb:.1} MB)",
                d.display()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;

    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{Class, SignedEntry};

    use super::super::apart::Shared;
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pe-kept-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn raw(acts: &[SignedEntry]) -> Vec<u8> {
        let mut out = Vec::new();
        acts.iter().for_each(|e| super::super::packed::put(&mut out, e));
        out
    }

    fn world() -> Arc<WorldSnapshot> {
        pe_world::World::new(1, pe_world::BlobStore::default()).snapshot(Frame(1))
    }

    /// Waits until it has done all that it was told.
    fn done(d: &OnDisk) {
        let _ = d.get(u64::MAX);
    }

    struct Made {
        data: PathBuf,
        dir: PathBuf,
        disk: OnDisk,
        acts: Vec<SignedEntry>,
        /// How much the drive says is free.
        free: Arc<AtomicU64>,
    }

    /// Two whole pieces, and the rest as of now.
    fn made(name: &str, free: u64) -> Made {
        let data = temp(name);
        let keys = TestKeys::new(5, 2);
        let mut b = EntryBuilder::new(&keys, 0);
        // One of them puts a script in, and the last one another.
        let puts_in = |n: u8| {
            use pe_world::edit::{Actor, AssetTarget, Op, Transaction};
            let [toolchain, sdk, module] = [2, 3, n].map(|b| Hash([b; 32]));
            let source = Bytes::from(vec![n; 8]);
            let op = Op::commit_script(AssetTarget::New(0), None, source, toolchain, sdk, module, 0);
            let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
            Transaction { inline, actor: Actor::Person, label: None, preconditions, ops: vec![op], blobs }.encode()
        };
        let act = |n: u64| match n {
            15 => (Class::Edit, puts_in(6).into()),
            29 => (Class::Edit, puts_in(8).into()),
            _ => (Class::Input, Bytes::from(vec![n as u8; 5])),
        };
        let acts: Vec<SignedEntry> = (0..30)
            .map(|n| {
                let (class, what) = act(n);
                b.next(class, Frame(900 + n), what)
            })
            .collect();
        assert!([15, 29].iter().all(|n| pe_world::branch::decode_edit(&acts[*n]).is_some()), "it tests nothing");
        let (dir, lock) = folder(&data).expect("a folder");
        let free = Arc::new(AtomicU64::new(free));
        let says = Arc::clone(&free);
        let disk = OnDisk::with((dir.clone(), lock), Box::new(move || Some(says.load(Ordering::Relaxed)))).unwrap();
        // One is there before the start is.
        assert_eq!(disk.put(raw(&acts[..10]), None), 0);
        let common = Common {
            at: Frame(896),
            old: apart::tests::some().old.into(),
            old_from: Frame(896),
            pack: Arc::new(|| Some(vec![9; 50])),
            world: world(),
        };
        disk.head(&common, &Holds::default());
        disk.module(Hash([6; 32]), Bytes::from_static(b"a module"));
        disk.module(Hash([7; 32]), Bytes::from_static(b"nobody names it"));
        assert_eq!(disk.put(raw(&acts[10..20]), Some(world())), 1);
        let about = Apart { missing_from: None, ..apart::tests::some() };
        disk.newest(Newest { about, acts: raw(&acts[20..]), world: world() });
        done(&disk);
        Made { data, dir, disk, acts, free }
    }

    /// As a crash leaves it: the files as they are at this moment, with nobody who holds them.
    fn crashed(m: &Made) -> PathBuf {
        let to = all_in(&m.data).join("1-1");
        std::fs::create_dir_all(&to).unwrap();
        for f in std::fs::read_dir(&m.dir).unwrap().flatten().filter(|f| f.file_name() != crate::net::SPILL_LOCK) {
            std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
        }
        to
    }

    fn seqs(a: &Apart) -> Vec<u64> {
        let mut all: Vec<u64> = a.acts().map(|e| e.seq).collect();
        all.sort_unstable();
        all
    }

    fn all(of: &[SignedEntry]) -> Vec<u64> {
        of.iter().map(|e| e.entry.seq).collect()
    }

    /// The game ends in the middle of it, and all of it is there: the pieces, those from before the first minute too, what replays start from, and the newest seconds. While a game writes it, nobody takes it for one that was left. Red
    /// with the newest seconds not written.
    #[test]
    fn a_crash_leaves_all_of_it() {
        let m = made("crash", u64::MAX);
        assert_eq!(left(&m.data), Vec::<PathBuf>::new(), "a running game has it");
        let dir = crashed(&m);
        assert_eq!(left(&m.data), vec![dir.clone()]);
        let is = read(&dir).expect("it reads");
        let of = apart::tests::some();
        assert_eq!(seqs(&is), all(&m.acts));
        assert_eq!((is.base.clone(), is.missing_from), ((Frame(896), vec![9; 50]), None));
        assert_eq!((is.who, is.to, &is.holds, &is.record), (of.who, of.to, &of.holds, &of.record));
        // Red with all that are here written, and with only those of the scripts that run now.
        assert_eq!(is.modules, vec![(Hash([6; 32]), Bytes::from_static(b"a module"))]);
        let [module, toolchain, sdk] = [8, 2, 3].map(|b| Hash([b; 32]));
        assert_eq!(is.unbuilt, vec![apart::Unbuilt { module, toolchain, sdk }]);
        // Whoever goes while they are apart leaves it as well, and once it is over it's gone.
        let dir = m.dir.clone();
        drop(m.disk);
        let until =
            |is: &dyn Fn() -> bool| (0..1_000).any(|_| is() || (std::thread::sleep(Duration::from_millis(5)), false).1);
        assert!(until(&|| left(&m.data).contains(&dir)));
        assert_eq!(seqs(&read(&dir).expect("it reads")), all(&m.acts));
        let m = made("over", u64::MAX);
        m.disk.is_over();
        assert!(m.dir.exists(), "somebody has it still");
        drop(m.disk);
        assert!(until(&|| !m.dir.exists()));
    }

    /// A damaged piece costs that piece, one that was cut off costs itself, and both are said. A crash as a piece is written, before the newest seconds were written anew, costs nothing. None of them makes it panic. Red with a log that
    /// is refused as a whole, and with the number of its parts not looked at.
    #[test]
    fn a_damaged_part_costs_that_part_and_is_said() {
        let m = made("damaged", u64::MAX);
        let dir = crashed(&m);
        let whole = std::fs::read(dir.join(LOG)).unwrap();
        let put = |b: &[u8]| std::fs::write(dir.join(LOG), b).unwrap();
        // In what the first piece says.
        let mut b = whole.clone();
        b[8 + HEAD + 4] ^= 1;
        put(&b);
        let is = read(&dir).expect("the rest reads");
        assert_eq!((seqs(&is), is.missing_from), (all(&m.acts[10..]), Some(Frame(896))));
        put(&whole[..whole.len() - 1]);
        let is = read(&dir).expect("the rest reads");
        assert_eq!((seqs(&is).len(), is.missing_from), (20, Some(Frame(896))));
        // A piece was begun.
        put(&[&whole[..], &whole[8..40]].concat());
        let is = read(&dir).expect("it reads");
        assert_eq!((seqs(&is), is.missing_from), (all(&m.acts), None));
        for n in (0..whole.len()).step_by(7) {
            put(&whole[..n]);
            let _ = read(&dir);
            let mut b = whole.clone();
            b[n] ^= 1;
            put(&b);
            if let Ok(a) = read(&dir) {
                assert!(a.missing_from.is_some(), "bit at {n}: it isn't said");
            }
        }
        put(&whole);
        let newest = std::fs::read(dir.join(NEWEST)).unwrap();
        std::fs::write(dir.join(NEWEST), &newest[..newest.len() - 1]).unwrap();
        assert_eq!(read(&dir), Err(Unread::Damaged));
    }

    /// With the disk full, nothing is lost while the game runs, and nothing is written. Once there is room, all of it goes there. Red with a piece dropped that couldn't be written.
    #[test]
    fn on_a_full_disk_it_waits_in_memory() {
        let m = made("full", LEAST_FREE - 1);
        assert_eq!(std::fs::metadata(m.dir.join(LOG)).unwrap().len(), 8, "nothing was written");
        assert!(!m.dir.join(NEWEST).exists());
        assert!(m.disk.waits());
        for (n, of) in [(0, &m.acts[..10]), (1, &m.acts[10..20])] {
            assert_eq!(m.disk.get(n).expect("it is there"), super::super::packed::pack(&raw(of)));
        }
        m.free.store(u64::MAX, Ordering::Relaxed);
        // It is tried again as it ends, and what was put in later too.
        m.disk.put(raw(&m.acts[20..]), Some(world()));
        let dir = m.dir.clone();
        drop(m.disk);
        let log = || std::fs::read(dir.join(LOG)).unwrap_or_default();
        let kinds =
            |b: &[u8]| parts(b.get(8..).unwrap_or_default()).map(|(k, _)| k).filter(|k| *k == apart::ACTS).count();
        let there = (0..1_000).any(|_| {
            std::thread::sleep(Duration::from_millis(5));
            kinds(&log()) == 3
        });
        assert!(there, "{} pieces", kinds(&log()));
    }

    /// What is written down of whoever left with all of theirs in is there for good, each domain's by itself, and an entry that was cut off costs only that one.
    #[test]
    fn it_stays_written_down_of_whom_all_is_in() {
        let data = std::env::temp_dir().join(format!("pe-all-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let of = |n: u8, to| AllOf { line: pe_world::preset::m1_line(), who: MemberKey([n; 32]), to: Frame(to) };
        assert_eq!(all_of(&data, &[7; 16]), []);
        has_all_of(&data, &[7; 16], &[of(1, 500), of(2, 600)]);
        has_all_of(&data, &[8; 16], &[of(3, 700)]);
        assert_eq!(all_of(&data, &[7; 16]), [of(1, 500), of(2, 600)]);
        assert_eq!(all_of(&data, &[8; 16]), [of(3, 700)]);
        let whole = std::fs::read(gone_file(&data)).unwrap();
        std::fs::write(gone_file(&data), &whole[..whole.len() - 5]).unwrap();
        assert_eq!((all_of(&data, &[7; 16]).len(), all_of(&data, &[8; 16]).len()), (2, 0));
        has_all_of(&data, &[8; 16], &[of(4, 800)]);
        assert_eq!((all_of(&data, &[7; 16]).len(), all_of(&data, &[8; 16])), (2, vec![of(4, 800)]));
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Whoever goes on without somebody writes on for them the next time they open that domain, and no other one, if they are an admin. What a guest had goes. Red with a guest's kept, and with another domain's
    /// taken for this one.
    #[test]
    fn an_admins_log_goes_on_and_a_guests_goes() {
        let m = made("shared", u64::MAX);
        let keys = TestKeys::new(5, 3);
        let record = crate::genesis::tests::a_record();
        let put = |name: &str, shared: Shared| {
            let dir = all_in(&m.data).join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::copy(m.dir.join(LOG), dir.join(LOG)).unwrap();
            let about = Apart { shared: Some(shared), record: record.encode(), ..apart::tests::some() };
            std::fs::write(
                dir.join(NEWEST),
                apart::newest_bytes(&about, &super::super::packed::pack(&[]), (&[], &[]), 0).unwrap(),
            )
            .unwrap();
            dir
        };
        let of = |admin: bool, over: bool, n: usize| Shared { admin, with_admin: false, over, out: vec![keys.key(n)] };
        let mine = put("1-1", of(true, true, 1));
        let crashed = put("1-2", of(true, false, 2));
        // They were apart themselves as their game ended.
        let own = put("1-3", of(false, false, 0));
        let guests = put("1-4", of(false, true, 1));
        // An admin was on their side, and has it.
        let not_theirs = put("1-5", Shared { with_admin: true, ..of(false, false, 1) });
        assert_eq!(left(&m.data), vec![mine.clone(), crashed.clone(), own]);
        assert!(!guests.exists() && !not_theirs.exists());
        let mut both = vec![keys.key(1), keys.key(2)];
        both.sort();
        assert_eq!(open_for(&m.data, &record.domain), both);
        assert_eq!(open_for(&m.data, &[77; 16]), vec![]);
        // Domains lists each with whom it is for, and not what a running game has of a parting that isn't over.
        let listed = list(&m.data);
        assert_eq!(
            listed.iter().map(|l| (l.dir.clone(), l.why, l.out.clone(), l.written)).collect::<Vec<_>>(),
            vec![
                (mine.clone(), Why::Over, vec![keys.key(1)], false),
                (crashed.clone(), Why::Open, vec![keys.key(2)], false),
                (all_in(&m.data).join("1-3"), Why::Own, vec![], false)
            ]
        );
        assert!(listed.iter().all(|l| l.bytes > 0 && !l.label.is_empty()));
        delete(&m.data, &m.dir);
        assert!(m.dir.join(LOG).exists(), "a game writes it");
        // Whoever has nothing is waited for no longer, and what was kept for them alone goes.
        let nobody = |n: usize| have_nothing(&m.data, &record.domain, &[keys.key(n)].into());
        nobody(2);
        assert_eq!(open_for(&m.data, &record.domain), vec![keys.key(1)]);
        assert!(crashed.exists(), "it may be of their own side");
        nobody(1);
        assert!(!mine.exists() && open_for(&m.data, &record.domain).is_empty());
        // Of their own they have what wasn't over yet as a game ended, and a version with its file.
        let saved = m
            .data
            .join("domains")
            .join("saved")
            .join(super::super::versions::hex(&record.domain))
            .join("05".repeat(16));
        std::fs::create_dir_all(&saved).unwrap();
        let of = apart::tests::some();
        std::fs::write(saved.join(apart::FILE), Apart { record: record.encode(), ..of.clone() }.to_bytes()).unwrap();
        let one = |version| (of.who, Unmerged { line: of.line, parted: of.parted, version });
        assert_eq!(unmerged(&m.data, &record.domain), vec![one(None), one(None), one(Some([5; 16]))]);
        assert_eq!(unmerged(&m.data, &[77; 16]), vec![]);
    }

    /// What a crash left of a parting's first seconds has nothing to start from and goes. One that can't be read stays, for a person to look at.
    #[test]
    fn a_log_with_no_start_is_taken_away() {
        let data = temp("no-start");
        let with = |name: &str, bytes: &[u8]| {
            let dir = all_in(&data).join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(LOG), bytes).unwrap();
            dir
        };
        let (dir, lock) = folder(&data).unwrap();
        let mut log = Log::new(dir.clone(), Box::new(|| None)).unwrap();
        log.add(apart::ACTS, vec![1; 100], Some(0));
        let short = std::fs::read(dir.join(LOG)).unwrap();
        log.add(apart::BASE, vec![1; 100], None);
        let started = std::fs::read(dir.join(LOG)).unwrap();
        drop((log, lock));
        std::fs::remove_dir_all(&dir).unwrap();
        let mut damaged = short.clone();
        damaged[10] ^= 1;
        let (a, b, c) = (with("1-1", &short), with("1-2", &started), with("1-3", &damaged));
        assert_eq!(left(&data), vec![b, c]);
        assert!(!a.exists());
        let _ = std::fs::remove_dir_all(data);
    }
}
