//! The entry log on disk (v0.1.3 part 2, P2-8; S2 v1.15's `EntrySource::entries_spilled`, design note 2.3's last
//! resort).
//!
//! The node keeps final entries in memory down to `kept_from` (the time cap, `keep_s`). Below it, a late entry's
//! re-run job still needs the frames it reads, so every frame `Node::trim` drops from memory is first appended here
//! (in the spill: pending or on disk, for a threaded one), and the replica reads it back through `entries_spilled`
//! and `entries_of_set`. A cache, not a record: nothing is synced, and a crash loses it with the session, so it never
//! needs recovering. A new spill starts in a folder of its own, and dropping it removes its files and the folder. A
//! crash leaves them, for the app's start-up sweep.
//!
//! - **Records:** (frame, length, `SignedEntry::encode`) appended to segment files `spill-<n>.log`, each up to
//!   [`SEGMENT_BYTES`]. One append (a frame's entries from one trim) is one write, and its records sit together: a
//!   run.
//! - **The index** is in memory: one row of 24 bytes (the frame, then the run: segment, offset, bytes, records) per
//!   frame with records, sorted by frame, plus a further run for each frame appended again (entries made final there
//!   after it was spilled, rare). Frames without records take no row, so the index follows the bytes on disk, not the
//!   session's length (@engine-architect's and @fable-reviewer's Low on 50112afd6): at most one row per record, and
//!   about 2-6 % of the disk's bytes while frames carry a few hand entries of about 200 bytes (about 60 MB at the
//!   1 GiB cap [I]). A frame is read with one read per run, through a handle per segment kept open.
//! - **What it covers:** every frame from [`SpillLog::start`] (where the first trim began: `kept_from` then) up to
//!   `kept_from`, except below `low`. A frame with no record there is covered and empty. Past the byte cap (the
//!   user's "just as long as it doesn't break the disk"), the oldest segment goes, and `low` rises past every frame it
//!   held, so `read` answers `None` there, never a partial frame. A late run spilled into a newer segment at a frame
//!   below `low` is unreachable with it.
//! - **A failed write or read** stops the spill for good (`broken`): `read` answers `None`, which the replica treats
//!   as its job failing (and goes to repair), never as an empty frame.
//! - **Threaded** ([`Spill::create_threaded`], what pe-app uses; the agreement-tick stalls item): the simulation thread
//!   keeps the index and places each run itself (segment and offset, by the same roll-over rule), and a writer thread
//!   of the spill's own makes the file calls in order: create a segment (and the next one ahead, so a new file's first
//!   open, where an antivirus scan holds it, is off the simulation thread), append, remove a shed segment. The two
//!   share only atomics (the last append written, a failure, closing) and a lock held to copy the writer's timing,
//!   never across a file call. A run not yet written is read from the pending tail in memory; a written one from its
//!   file, on the simulation thread as before. A writer behind by more than [`PENDING_CAP_BYTES`] breaks the spill
//!   (counted), never blocks it. Dropping it discards what is pending (a cache about to go), and the writer removes
//!   the files and the folder, waited for at most [`DRAIN_WAIT`]; a writer stuck in a call leaves them for the
//!   start-up sweep. The synchronous spill ([`Spill::create`]) stays for the SimFs rows.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};

use pe_seams::{Frame, SignedEntry, StoreIo};

use crate::store::Fs;

/// The largest segment file before a new one starts (a single larger append gets a segment to itself).
pub const SEGMENT_BYTES: u64 = 8 << 20;
/// The default cap on the spill's bytes on disk, per node.
pub const DEFAULT_CAP_BYTES: u64 = 1 << 30;

/// A record's header: the frame (8 bytes), then the entry's length (4).
const HEAD: usize = 12;

/// One segment file.
struct Segment {
    n: u32,
    bytes: u64,
    /// The highest frame with a record in it.
    high: Option<Frame>,
}

/// One append's records: where they sit and how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    seg: u32,
    at: u32,
    bytes: u32,
    count: u32,
}

/// What the node needs of a spill (object-safe, so one node type serves `StdFs` and tests' `SimFs`).
pub trait SpillLog: Send {
    /// Frames from `from` on are spilled as they are trimmed. The first call (or the first append) sets where the
    /// log's cover begins, so the frames trimmed with no entries read back empty; later calls do nothing.
    fn start(&mut self, from: Frame);
    /// Append the entries of `frame`; nothing for an empty list.
    fn append(&mut self, frame: Frame, entries: &[SignedEntry]);
    /// Every entry spilled at `frame`, in the order appended. `None` if the frame isn't covered (below `low`, before
    /// `start`) or the spill is broken.
    fn read(&mut self, frame: Frame) -> Option<Vec<SignedEntry>>;
    /// Bytes in the spill: on disk, and for a threaded spill those appended and not yet written.
    fn bytes(&self) -> u64;
    /// The index's bytes in memory (its runs, as allocated; diagnostics).
    fn index_bytes(&self) -> u64;
    /// Whether a write or read failed.
    fn broken(&self) -> bool;
    /// (S2 v1.28) Whether `read` covers `frame` now: not broken, and at or above `low`. A frame the trim removes that
    /// no spill covers goes to the node's hold instead (the joiner refresh item).
    fn covers(&self, frame: Frame) -> bool;
    /// (S3 v1.30; a diagnostic.) The time in each kind of file call so far; zero from a log that keeps no files.
    fn io(&self) -> StoreIo {
        StoreIo::default()
    }
    /// (S3 v1.30; a diagnostic.) A threaded spill's writer thread's file calls so far: off the simulation thread, so
    /// not in [`SpillLog::io`]. Zero for a spill without one.
    fn writer_io(&self) -> StoreIo {
        StoreIo::default()
    }
    /// (S3 v1.30; a diagnostic.) A threaded spill's bytes appended and not yet written (as last retired) and its
    /// appends refused past the pending cap; zero for a spill without a writer.
    fn writer_state(&self) -> (u64, u64) {
        (0, 0)
    }
}

/// The spill over a file system `F` ([`crate::store::StdFs`], or `SimFs` in tests).
pub struct Spill<F: Fs> {
    fs: F,
    dir: PathBuf,
    cap: u64,
    /// The largest segment before a new one starts ([`SEGMENT_BYTES`]).
    seg: u64,
    segments: VecDeque<Segment>,
    file: Option<F::File>,
    /// Read handles, opened at a segment's first read and closed when it goes.
    readers: HashMap<u32, F::Reader>,
    /// Each frame with records and its first run, by frame.
    index: VecDeque<(Frame, Run)>,
    /// A frame's further runs (appended again).
    more: BTreeMap<Frame, Vec<Run>>,
    /// The lowest frame covered; `None` until `start` or the first append.
    low: Option<Frame>,
    total: u64,
    broken: bool,
    /// Held while the spill lives and dropped before its files go (pe-app's lock on the folder).
    guard: Option<Box<dyn Send>>,
    /// The time in each kind of file call ([`SpillLog::io`]; the agreement-tick stalls item).
    io: StoreIo,
    /// (The agreement-tick stalls item, step 2) The writer thread, for a spill made with [`Spill::create_threaded`]:
    /// creates, appends and removes go to it, and the simulation thread only reads. `None`: every call is made here.
    writer: Option<Writer>,
}

/// The most bytes appended to a threaded spill and not yet written ([`Spill::create_threaded`]). Past it the spill
/// breaks (counted), never blocks: a disk that stopped for good must not grow memory without bound. At the spill's
/// largest measured rate, about 4.4 MB a minute a member [V, the heap measurement], 64 MiB is about 15 minutes of a
/// stalled disk, far past the 2 s stalls seen (the agreement-tick stalls item; @engine-architect: at least 30 s).
pub const PENDING_CAP_BYTES: u64 = 64 << 20;

/// How long dropping a threaded spill waits for its writer to remove the files before it goes on without it (a writer
/// stuck in a call): the files are then left for the app's start-up sweep.
pub const DRAIN_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// What the simulation thread asks of a threaded spill's writer, in order.
enum Job {
    /// Start segment `n` (the writer may have created it ahead).
    Create(u32),
    /// Append to segment `seg` (the newest), as job `job`.
    Append { seg: u32, job: u64, bytes: std::sync::Arc<[u8]> },
    /// Remove segment `n` (shed past the cap).
    Remove(u32),
    /// The spill is dropped: drop the guard, remove these segments and the folder, then say so.
    Shutdown { segs: Vec<u32>, dir: PathBuf, guard: Option<Box<dyn Send>> },
}

/// What a threaded spill's two sides share. The simulation thread never waits on the writer: atomics, and a lock held
/// only to copy the writer's timing, never across a file call.
#[derive(Default)]
struct Shared {
    /// The last append job written (each job's bytes are in the file once this reaches it).
    written: std::sync::atomic::AtomicU64,
    /// A create, append or remove failed: the spill is broken.
    failed: std::sync::atomic::AtomicBool,
    /// The spill is being dropped: the writer skips the appends still queued.
    closing: std::sync::atomic::AtomicBool,
    /// The writer's own file calls ([`SpillLog::writer_io`]).
    io: std::sync::Mutex<StoreIo>,
}

/// A run appended and not yet written: its append job and its bytes.
type Pending = (u64, std::sync::Arc<[u8]>);

/// The simulation thread's end of a threaded spill.
struct Writer {
    tx: std::sync::mpsc::Sender<Job>,
    shared: std::sync::Arc<Shared>,
    done: std::sync::mpsc::Receiver<()>,
    next_job: u64,
    /// Runs appended and not yet written, by (segment, offset): read from here until the writer passes their job.
    pending: HashMap<(u32, u32), Pending>,
    /// The same runs in job order, to retire them.
    retire: VecDeque<(u64, u32, u32)>,
    pending_bytes: u64,
    cap: u64,
    /// Appends refused because the pending bytes would pass the cap (the spill broke there).
    overflows: u64,
}

impl Writer {
    /// Forget the pending runs the writer has written.
    fn retire(&mut self) {
        let written = self.shared.written.load(std::sync::atomic::Ordering::Acquire);
        while let Some(&(job, seg, at)) = self.retire.front() {
            if job > written {
                break;
            }
            self.retire.pop_front();
            if let Some((j, b)) = self.pending.get(&(seg, at))
                && *j == job
            {
                self.pending_bytes -= b.len() as u64;
                self.pending.remove(&(seg, at));
            }
        }
    }

    /// Forget segment `n`'s pending runs (it is shed).
    fn drop_segment(&mut self, n: u32) {
        let gone: Vec<(u32, u32)> = self.pending.keys().filter(|(s, _)| *s == n).copied().collect();
        for k in gone {
            if let Some((_, b)) = self.pending.remove(&k) {
                self.pending_bytes -= b.len() as u64;
            }
        }
    }

    fn send(&mut self, job: Job) -> std::io::Result<()> {
        self.tx.send(job).map_err(|_| std::io::Error::other("the spill's writer stopped"))
    }
}

/// The writer thread: runs `rx`'s jobs in order on `fs` until the spill is dropped.
fn run_writer<F: Fs>(
    mut fs: F,
    dir: PathBuf,
    rx: std::sync::mpsc::Receiver<Job>,
    shared: std::sync::Arc<Shared>,
    done: std::sync::mpsc::Sender<()>,
) {
    use std::sync::atomic::Ordering::{Acquire, Release};
    let path = |n: u32| dir.join(format!("spill-{n}.log"));
    let mut cur: Option<(u32, F::File)> = None;
    let mut ahead: Option<(u32, F::File)> = None;
    let timed = |kind: fn(&mut StoreIo) -> &mut pe_seams::DiskOp, t: std::time::Instant| {
        let ns = ns_since(t);
        if let Ok(mut io) = shared.io.lock() {
            kind(&mut io).add(ns);
        }
    };
    while let Ok(job) = rx.recv() {
        match job {
            Job::Create(n) => {
                cur = None;
                let file = match ahead.take() {
                    Some((m, f)) if m == n => Ok(f),
                    _ => {
                        let t = std::time::Instant::now();
                        let f = fs.create_new(&path(n));
                        timed(|io| &mut io.create, t);
                        f
                    }
                };
                match file {
                    Ok(f) => cur = Some((n, f)),
                    Err(_) => shared.failed.store(true, Release),
                }
                // The next segment, created now, off the simulation thread's path: a new file's first open is where
                // an antivirus scan holds it (@engine-architect). A failure here only means it is created when needed.
                if !shared.closing.load(Acquire) {
                    let t = std::time::Instant::now();
                    let f = fs.create_new(&path(n + 1));
                    timed(|io| &mut io.create, t);
                    ahead = f.ok().map(|f| (n + 1, f));
                }
            }
            Job::Append { seg, job, bytes } => {
                if !shared.closing.load(Acquire) && !shared.failed.load(Acquire) {
                    match cur.as_mut() {
                        Some((n, f)) if *n == seg => {
                            let t = std::time::Instant::now();
                            let wrote = fs.append(f, &bytes);
                            timed(|io| &mut io.write, t);
                            if wrote.is_err() {
                                shared.failed.store(true, Release);
                            }
                        }
                        _ => shared.failed.store(true, Release),
                    }
                }
                shared.written.store(job, Release);
            }
            Job::Remove(n) => {
                let t = std::time::Instant::now();
                let removed = fs.remove(&path(n));
                timed(|io| &mut io.remove, t);
                if removed.is_err() {
                    shared.failed.store(true, Release);
                }
            }
            Job::Shutdown { segs, dir, guard } => {
                drop(cur.take());
                drop(guard);
                let extra = ahead.take().map(|(n, _)| n);
                for n in segs.into_iter().chain(extra) {
                    let _ = fs.remove(&path(n));
                }
                let _ = fs.remove_dir(&dir);
                let _ = done.send(());
                return;
            }
        }
    }
}

/// The nanoseconds since `t`: a file call's wall time, for [`StoreIo`].
pub(crate) fn ns_since(t: std::time::Instant) -> u64 {
    u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

impl<F: Fs> Spill<F> {
    /// A new spill in `dir`, which must not hold one already (a spill starts empty: a cache, never recovered).
    pub fn create(fs: F, dir: &Path, cap: u64) -> std::io::Result<Spill<F>> {
        Spill::create_with(fs, dir, cap, SEGMENT_BYTES)
    }

    /// [`Spill::create`] with segments of `seg` bytes (tests).
    pub fn create_with(mut fs: F, dir: &Path, cap: u64, seg: u64) -> std::io::Result<Spill<F>> {
        assert!(seg > 0 && seg <= u32::MAX as u64 / 2, "a segment's offsets fit in 32 bits");
        fs.create_dir_all(dir)?;
        if fs.list(dir)?.iter().any(|n| n.starts_with("spill-")) {
            return Err(std::io::Error::other("the spill folder holds a spill already"));
        }
        Ok(Spill {
            fs,
            dir: dir.to_path_buf(),
            cap: cap.max(2 * seg),
            seg,
            segments: VecDeque::new(),
            file: None,
            readers: HashMap::new(),
            index: VecDeque::new(),
            more: BTreeMap::new(),
            low: None,
            total: 0,
            broken: false,
            guard: None,
            io: StoreIo::default(),
            writer: None,
        })
    }

    /// A new spill in `dir` whose creates, appends and removes run on a writer thread of its own (the agreement-tick
    /// stalls item): the simulation thread only reads, from the pending runs or the files. `fs`'s clones must reach
    /// the same files ([`crate::store::StdFs`]).
    pub fn create_threaded(fs: F, dir: &Path, cap: u64) -> std::io::Result<Spill<F>>
    where
        F: Clone + Send + 'static,
        F::File: Send,
    {
        Spill::create_threaded_with(fs, dir, cap, SEGMENT_BYTES, PENDING_CAP_BYTES)
    }

    /// [`Spill::create_threaded`] with segments of `seg` bytes and a pending cap of `pending` bytes (tests).
    pub fn create_threaded_with(fs: F, dir: &Path, cap: u64, seg: u64, pending: u64) -> std::io::Result<Spill<F>>
    where
        F: Clone + Send + 'static,
        F::File: Send,
    {
        let mut s = Spill::create_with(fs.clone(), dir, cap, seg)?;
        let shared = std::sync::Arc::new(Shared::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let (done_tx, done) = std::sync::mpsc::channel();
        let (w_shared, w_dir) = (shared.clone(), dir.to_path_buf());
        std::thread::Builder::new()
            .name("pe-spill-writer".into())
            .spawn(move || run_writer(fs, w_dir, rx, w_shared, done_tx))?;
        s.writer = Some(Writer {
            tx,
            shared,
            done,
            next_job: 0,
            pending: HashMap::new(),
            retire: VecDeque::new(),
            pending_bytes: 0,
            cap: pending,
            overflows: 0,
        });
        Ok(s)
    }

    /// Whether a threaded spill's writer failed a call.
    fn writer_failed(&self) -> bool {
        self.writer.as_ref().is_some_and(|w| w.shared.failed.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Tests: the bytes appended and not yet written, and the appends refused past the pending cap.
    #[cfg(test)]
    fn pending(&mut self) -> (u64, u64) {
        self.writer.as_mut().map_or((0, 0), |w| {
            w.retire();
            (w.pending_bytes, w.overflows)
        })
    }

    /// Hold `guard` as long as the spill, dropping it before the spill's files and folder are removed.
    pub fn with_guard(mut self, guard: Box<dyn Send>) -> Spill<F> {
        self.guard = Some(guard);
        self
    }

    fn path(&self, n: u32) -> PathBuf {
        self.dir.join(format!("spill-{n}.log"))
    }

    /// One write for the run of `frame`'s records; where it went.
    fn write(&mut self, frame: Frame, entries: &[SignedEntry]) -> std::io::Result<Run> {
        let mut out = Vec::new();
        for e in entries {
            let bytes = e.encode();
            out.extend_from_slice(&frame.0.to_le_bytes());
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(&bytes);
        }
        let len = out.len() as u64;
        // A new segment at the first append, past the segment's size, or (written here) without an open file. A
        // threaded spill holds no file here: its writer does.
        let no_file = self.writer.is_none() && self.file.is_none();
        if no_file || self.segments.back().is_none_or(|s| s.bytes > 0 && s.bytes + len > self.seg) {
            let n = self.segments.back().map_or(0, |s| s.n + 1);
            if let Some(w) = self.writer.as_mut() {
                w.send(Job::Create(n))?;
                self.file = None;
            } else {
                let path = self.path(n);
                let t = std::time::Instant::now();
                let file = self.fs.create_new(&path);
                self.io.create.add(ns_since(t));
                self.file = Some(file?);
            }
            self.segments.push_back(Segment { n, bytes: 0, high: None });
        }
        let at = self.segments.back().expect("pushed above").bytes as u32;
        let n = self.segments.back().expect("pushed above").n;
        if let Some(w) = self.writer.as_mut() {
            w.retire();
            if w.pending_bytes + len > w.cap {
                w.overflows += 1;
                return Err(std::io::Error::other("the spill's writer is behind past the pending cap"));
            }
            w.next_job += 1;
            let job = w.next_job;
            let bytes: std::sync::Arc<[u8]> = out.into();
            w.pending.insert((n, at), (job, bytes.clone()));
            w.retire.push_back((job, n, at));
            w.pending_bytes += len;
            w.send(Job::Append { seg: n, job, bytes })?;
        } else {
            let file = self.file.as_mut().expect("opened above");
            let t = std::time::Instant::now();
            let wrote = self.fs.append(file, &out);
            self.io.write.add(ns_since(t));
            wrote?;
        }
        let seg = self.segments.back_mut().expect("pushed above");
        let run = Run { seg: seg.n, at: seg.bytes as u32, bytes: len as u32, count: entries.len() as u32 };
        seg.bytes += len;
        seg.high = Some(seg.high.map_or(frame, |h| h.max(frame)));
        self.total += len;
        Ok(run)
    }

    /// Place `run` at `frame` in the index (covered from `low`; a frame without a row is empty).
    fn place(&mut self, frame: Frame, run: Run) {
        let low = self.low.expect("set before a place");
        if frame < low {
            return; // below the cover: unreachable
        }
        if self.index.back().is_none_or(|(f, _)| *f < frame) {
            self.index.push_back((frame, run)); // the usual case: trims go up in frame order
            return;
        }
        match self.index.binary_search_by_key(&frame, |(f, _)| *f) {
            Ok(_) => self.more.entry(frame).or_default().push(run),
            Err(i) => self.index.insert(i, (frame, run)),
        }
    }

    /// Drop the oldest segments while over the cap (never the one being written).
    fn shed(&mut self) -> std::io::Result<()> {
        while self.total > self.cap && self.segments.len() > 1 {
            let old = self.segments.pop_front().expect("len > 1");
            self.total -= old.bytes;
            self.readers.remove(&old.n);
            if let (Some(h), Some(low)) = (old.high, self.low)
                && h >= low
            {
                // A segment can hold an entry stamped at the last frame (`u64::MAX`): then every frame went with it,
                // and nothing is covered until the next append.
                let Some(low) = h.0.checked_add(1).map(Frame) else {
                    self.index.clear();
                    self.more.clear();
                    self.low = None;
                    self.remove_segment(old.n)?;
                    continue;
                };
                while self.index.front().is_some_and(|(f, _)| *f < low) {
                    self.index.pop_front();
                }
                self.low = Some(low);
                self.more = self.more.split_off(&low);
            }
            self.remove_segment(old.n)?;
        }
        Ok(())
    }

    /// Remove segment `n`'s file: on the writer thread for a threaded spill (its pending runs are forgotten here, and
    /// `low` has risen past its frames already), else here.
    fn remove_segment(&mut self, n: u32) -> std::io::Result<()> {
        if let Some(w) = self.writer.as_mut() {
            w.drop_segment(n);
            return w.send(Job::Remove(n));
        }
        let path = self.path(n);
        let t = std::time::Instant::now();
        let removed = self.fs.remove(&path);
        self.io.remove.add(ns_since(t));
        removed
    }

    /// A run's bytes, its segment opened for reading at its first read; `None` on a failed open or read.
    fn read_bytes(&mut self, run: Run) -> Option<Vec<u8>> {
        // A run the writer hasn't written yet is read from memory.
        if let Some(w) = self.writer.as_mut() {
            w.retire();
            if let Some((_, b)) = w.pending.get(&(run.seg, run.at)) {
                return Some(b.to_vec());
            }
        }
        if !self.readers.contains_key(&run.seg) {
            let path = self.path(run.seg);
            let r = self.fs.open_read(&path).ok()?;
            self.readers.insert(run.seg, r);
        }
        let r = self.readers.get_mut(&run.seg).expect("opened above");
        self.fs.read_from(r, run.at as u64, run.bytes as usize).ok()
    }

    /// A run's records, each checked to be at `frame`; `None` on any failure.
    fn read_run(&mut self, frame: Frame, run: Run) -> Option<Vec<SignedEntry>> {
        let t = std::time::Instant::now();
        let bytes = self.read_bytes(run);
        self.io.read.add(ns_since(t));
        let bytes = bytes?;
        if bytes.len() != run.bytes as usize {
            return None;
        }
        let mut out = Vec::with_capacity(run.count as usize);
        let mut at = 0usize;
        for _ in 0..run.count {
            let head = bytes.get(at..at + HEAD)?;
            if head[..8] != frame.0.to_le_bytes() {
                return None;
            }
            let len = u32::from_le_bytes(head[8..12].try_into().expect("4 bytes")) as usize;
            let body = bytes.get(at + HEAD..at + HEAD + len)?;
            out.push(SignedEntry::decode(body).ok()?);
            at += HEAD + len;
        }
        (at == bytes.len()).then_some(out)
    }
}

impl<F: Fs + Send> SpillLog for Spill<F>
where
    F::File: Send,
    F::Reader: Send,
{
    fn start(&mut self, from: Frame) {
        if self.low.is_none() {
            self.low = Some(from);
        }
    }

    fn append(&mut self, frame: Frame, entries: &[SignedEntry]) {
        if self.broken() || entries.is_empty() {
            return;
        }
        if self.low.is_none() {
            self.low = Some(frame);
        }
        match self.write(frame, entries) {
            Ok(run) => self.place(frame, run),
            Err(_) => {
                self.broken = true;
                return;
            }
        }
        if self.shed().is_err() {
            self.broken = true;
        }
    }

    fn read(&mut self, frame: Frame) -> Option<Vec<SignedEntry>> {
        let low = self.low?;
        if self.broken() || frame < low {
            return None;
        }
        let first = self.index.binary_search_by_key(&frame, |(f, _)| *f).ok().map(|i| self.index[i].1);
        let mut runs: Vec<Run> = first.into_iter().collect();
        runs.extend(self.more.get(&frame).into_iter().flatten().copied());
        let mut out = Vec::new();
        for run in runs {
            match self.read_run(frame, run) {
                Some(v) => out.extend(v),
                None => {
                    self.broken = true;
                    return None;
                }
            }
        }
        Some(out)
    }

    fn bytes(&self) -> u64 {
        self.total
    }

    fn index_bytes(&self) -> u64 {
        let run = std::mem::size_of::<Run>() as u64;
        let row = std::mem::size_of::<(Frame, Run)>() as u64;
        self.index.capacity() as u64 * row + self.more.values().map(|v| 48 + v.capacity() as u64 * run).sum::<u64>()
    }

    fn broken(&self) -> bool {
        self.broken || self.writer_failed()
    }
    fn covers(&self, frame: Frame) -> bool {
        !self.broken() && self.low.is_some_and(|low| frame >= low)
    }

    fn io(&self) -> StoreIo {
        self.io
    }

    fn writer_io(&self) -> StoreIo {
        self.writer.as_ref().and_then(|w| w.shared.io.lock().ok().map(|io| *io)).unwrap_or_default()
    }

    fn writer_state(&self) -> (u64, u64) {
        self.writer.as_ref().map_or((0, 0), |w| (w.pending_bytes, w.overflows))
    }
}

impl<F: Fs> Drop for Spill<F> {
    /// A cache of one session: its files and folder go with it. A crash leaves them, for the app's start-up sweep.
    fn drop(&mut self) {
        self.readers.clear();
        if let Some(w) = self.writer.take() {
            // What is pending is a cache about to go: the writer skips it, removes the files, then says so. A writer
            // stuck in a call is waited for at most DRAIN_WAIT; its files are then left for the start-up sweep.
            w.shared.closing.store(true, std::sync::atomic::Ordering::Release);
            let segs = self.segments.iter().map(|s| s.n).collect();
            let job = Job::Shutdown { segs, dir: self.dir.clone(), guard: self.guard.take() };
            if w.tx.send(job).is_ok() {
                let _ = w.done.recv_timeout(DRAIN_WAIT);
            }
            return;
        }
        self.guard = None;
        self.file = None;
        for n in self.segments.iter().map(|s| s.n).collect::<Vec<_>>() {
            let path = self.path(n);
            let _ = self.fs.remove(&path);
        }
        let dir = self.dir.clone();
        let _ = self.fs.remove_dir(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SimFs;
    use bytes::Bytes;
    use pe_seams::Class;
    use pe_seams::test_util::{EntryBuilder, TestKeys};

    fn entries(n: usize, size: usize) -> Vec<SignedEntry> {
        let keys = TestKeys::new(5, 1);
        let mut b = EntryBuilder::new(&keys, 0);
        (0..n).map(|i| b.next(Class::Input, Frame(i as u64), Bytes::from(vec![7u8; size]))).collect()
    }

    fn ids(v: Vec<SignedEntry>) -> Vec<pe_seams::EntryRef> {
        v.iter().map(|e| e.id()).collect()
    }

    #[test]
    fn a_spilled_frame_reads_back_whole_and_an_empty_covered_frame_is_empty_not_none() {
        let mut s = Spill::create(SimFs::new(), Path::new("spill"), DEFAULT_CAP_BYTES).unwrap();
        assert_eq!(s.read(Frame(5)), None, "nothing spilled yet");
        let es = entries(4, 10);
        s.append(Frame(5), &es[..2]);
        s.append(Frame(7), &es[2..]);
        s.append(Frame(5), &es[2..3]);
        assert_eq!(ids(s.read(Frame(5)).unwrap()), vec![es[0].id(), es[1].id(), es[2].id()]);
        assert_eq!(ids(s.read(Frame(7)).unwrap()), vec![es[2].id(), es[3].id()]);
        assert_eq!(s.read(Frame(6)), Some(Vec::new()), "covered and empty");
        assert_eq!(s.read(Frame(4)), None, "below the first frame spilled");
        assert!(!s.broken());
        // A second spill in the same folder is refused: a spill is never recovered.
        assert!(Spill::create(s.fs.clone(), Path::new("spill"), DEFAULT_CAP_BYTES).is_err());
    }

    /// @engine-architect's L2 and @fable-reviewer's L2 on d8f524ae0: frames trimmed empty before the first frame
    /// with entries are covered from where trimming began, not read as a miss.
    #[test]
    fn frames_trimmed_empty_before_the_first_entries_read_empty_from_the_start() {
        let mut s = Spill::create(SimFs::new(), Path::new("spill"), DEFAULT_CAP_BYTES).unwrap();
        s.start(Frame(10));
        s.start(Frame(3)); // later calls do nothing
        let es = entries(1, 10);
        s.append(Frame(15), &es);
        assert!((10..15).all(|f| s.read(Frame(f)) == Some(Vec::new())), "the idle stretch reads empty");
        assert_eq!(s.read(Frame(9)), None, "below where trimming began");
        assert_eq!(s.read(Frame(15)).map(|v| v.len()), Some(1));
    }

    /// (M2 F6, @engine-architect's condition on 4af89dcf3) A segment holding an entry stamped at the last frame
    /// (`u64::MAX`) goes past the cap: every frame went with it, so nothing reads back and nothing overflows (a debug
    /// build would panic); the next append covers from its frame again.
    #[test]
    fn a_segment_at_the_last_frame_goes_with_every_frame() {
        let e = entries(1, 900).remove(0);
        let seg = 3 * (HEAD as u64 + e.encode().len() as u64);
        let mut s = Spill::create_with(SimFs::new(), Path::new("spill"), 2 * seg, seg).unwrap();
        s.append(Frame(4), std::slice::from_ref(&e));
        for _ in 0..12 {
            s.append(Frame(u64::MAX), std::slice::from_ref(&e));
        }
        assert!(s.bytes() <= 2 * seg, "{} bytes", s.bytes());
        assert!(!s.broken());
        assert_eq!(s.read(Frame(4)), None);
        assert_eq!(s.read(Frame(u64::MAX)), None, "never a partial frame");
        assert!(!s.covers(Frame(u64::MAX)));
        s.append(Frame(7), std::slice::from_ref(&e));
        assert_eq!(s.read(Frame(7)).map(|v| v.len()), Some(1));
    }

    #[test]
    fn past_the_cap_the_oldest_segment_goes_and_its_frames_read_none_never_partial() {
        // Four segments' worth at a cap of two: the oldest go, with every frame they held.
        let e = entries(1, 900).remove(0);
        let seg = 3 * (HEAD as u64 + e.encode().len() as u64);
        let mut s = Spill::create_with(SimFs::new(), Path::new("spill"), 2 * seg, seg).unwrap();
        for f in 0..12u64 {
            s.append(Frame(f), std::slice::from_ref(&e));
        }
        assert!(s.bytes() <= 2 * seg, "{} bytes", s.bytes());
        assert_eq!(s.read(Frame(0)), None, "the oldest frames went with their segment");
        assert_eq!(s.read(Frame(11)).map(|v| v.len()), Some(1));
        let low = (0..12).find(|f| s.read(Frame(*f)).is_some()).unwrap();
        assert!((low..12).all(|f| s.read(Frame(f)).is_some_and(|v| v.len() == 1)), "a partial frame from {low}");
        assert!(!s.broken());
    }

    /// (The agreement-tick stalls item.) Every file call is counted by kind: one write per append, a create per
    /// segment, a remove per segment shed, a read per run read; the timed ones were all made on this thread.
    #[test]
    fn each_kind_of_file_call_is_counted_and_timed() {
        let e = entries(1, 900).remove(0);
        let seg = 3 * (HEAD as u64 + e.encode().len() as u64);
        let mut s = Spill::create_with(SimFs::new(), Path::new("spill"), 2 * seg, seg).unwrap();
        assert_eq!(SpillLog::io(&s), StoreIo::default(), "nothing called yet");
        for f in 0..12u64 {
            s.append(Frame(f), std::slice::from_ref(&e));
        }
        let _ = s.read(Frame(11));
        let io = SpillLog::io(&s);
        assert_eq!(io.write.count, 12, "{io:?}");
        assert_eq!(io.create.count, 4, "three records a segment: {io:?}");
        assert_eq!(io.remove.count, 2, "four segments at a cap of two: {io:?}");
        assert_eq!(io.read.count, 1, "{io:?}");
        assert!(io.write.max_ns <= io.write.ns && io.ns() >= io.write.ns, "{io:?}");
        assert_eq!(io.over_5ms(), io.write.over_5ms + io.create.over_5ms + io.remove.over_5ms + io.read.over_5ms);
    }

    /// @fable-reviewer's M2 and @engine-architect's M1 on d8f524ae0: one write per append, one row in the index per
    /// frame (24 bytes), one read handle per segment.
    #[test]
    fn the_index_holds_a_run_per_frame_not_a_row_per_entry() {
        let mut s = Spill::create(SimFs::new(), Path::new("spill"), DEFAULT_CAP_BYTES).unwrap();
        let es = entries(4, 190);
        for f in 0..1000u64 {
            s.append(Frame(f), &es);
        }
        let disk = s.bytes();
        let index = s.index_bytes();
        eprintln!("1000 frames of 4 entries: {disk} bytes on disk, index {index} bytes");
        assert_eq!(std::mem::size_of::<(Frame, Run)>(), 24);
        assert!(index <= 2 * 24 * 1000, "index {index} bytes");
        assert!(index * 20 < disk, "index {index} against {disk} on disk");
        assert!((0..1000).all(|f| s.read(Frame(f)).is_some_and(|v| v.len() == 4)));
        assert_eq!(s.readers.len(), 1, "one handle for the one segment");
    }

    /// @engine-architect's and @fable-reviewer's Low on 50112afd6: a quiet stretch (an entry every 1,000 frames over a
    /// million frames, about 4.6 h at 60 Hz) takes a row per frame with records, not per frame covered. A late run
    /// below the last frame goes in its place, and a frame appended again reads whole.
    #[test]
    fn a_quiet_stretch_takes_no_index_and_late_runs_go_in_place() {
        let mut s = Spill::create(SimFs::new(), Path::new("spill"), DEFAULT_CAP_BYTES).unwrap();
        s.start(Frame(0));
        let es = entries(3, 10);
        for f in (0..1_000_000u64).step_by(1_000) {
            s.append(Frame(f), &es[..1]);
        }
        assert_eq!(s.index.len(), 1_000);
        assert!(s.index_bytes() <= 2 * 24 * 1_000, "index {} bytes", s.index_bytes());
        assert_eq!(s.read(Frame(500)), Some(Vec::new()), "covered and empty");
        s.append(Frame(500), &es[1..2]);
        s.append(Frame(2_000), &es[2..3]);
        assert_eq!(ids(s.read(Frame(500)).unwrap()), vec![es[1].id()]);
        assert_eq!(ids(s.read(Frame(2_000)).unwrap()), vec![es[0].id(), es[2].id()]);
        assert!(s.index.iter().zip(s.index.iter().skip(1)).all(|(a, b)| a.0 < b.0), "sorted");
    }

    #[test]
    fn a_damaged_record_breaks_the_spill_and_reads_none() {
        let mut s = Spill::create(SimFs::new(), Path::new("spill"), DEFAULT_CAP_BYTES).unwrap();
        let es = entries(2, 10);
        s.append(Frame(1), &es);
        s.append(Frame(2), &es);
        let path = s.path(0);
        let mut h = s.fs.open_append(&path).unwrap();
        s.fs.sync(&mut h).unwrap();
        s.fs.bytes_mut(&path).expect("the segment")[0] ^= 1; // frame 1's first header
        assert_eq!(s.read(Frame(2)).map(|v| v.len()), Some(2), "frame 2 is whole");
        assert_eq!(s.read(Frame(1)), None);
        assert!(s.broken());
        assert_eq!(s.read(Frame(2)), None, "broken for good");
    }

    /// A `SimFs` shared by a threaded spill's two sides, whose appends wait at a gate (outside the lock) while it is
    /// held: a disk that stops a write for as long as a test likes.
    #[derive(Clone)]
    struct GatedFs {
        inner: std::sync::Arc<std::sync::Mutex<SimFs>>,
        gate: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        /// The next append fails, once.
        fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl GatedFs {
        fn new() -> GatedFs {
            GatedFs { inner: Default::default(), gate: Default::default(), fail: Default::default() }
        }

        fn hold(&self, on: bool) {
            let (m, c) = &*self.gate;
            *m.lock().unwrap() = on;
            c.notify_all();
        }

        fn files(&self) -> usize {
            self.inner.lock().unwrap().list(Path::new("spill")).map_or(0, |v| v.len())
        }
    }

    impl Fs for GatedFs {
        type File = <SimFs as Fs>::File;
        type Reader = <SimFs as Fs>::Reader;
        fn create_dir_all(&mut self, dir: &Path) -> std::io::Result<()> {
            self.inner.lock().unwrap().create_dir_all(dir)
        }
        fn list(&mut self, dir: &Path) -> std::io::Result<Vec<String>> {
            self.inner.lock().unwrap().list(dir)
        }
        fn read(&mut self, path: &Path) -> std::io::Result<Vec<u8>> {
            self.inner.lock().unwrap().read(path)
        }
        fn read_at(&mut self, path: &Path, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
            self.inner.lock().unwrap().read_at(path, offset, len)
        }
        fn open_read(&mut self, path: &Path) -> std::io::Result<Self::Reader> {
            self.inner.lock().unwrap().open_read(path)
        }
        fn read_from(&mut self, file: &mut Self::Reader, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
            self.inner.lock().unwrap().read_from(file, offset, len)
        }
        fn create_new(&mut self, path: &Path) -> std::io::Result<Self::File> {
            self.inner.lock().unwrap().create_new(path)
        }
        fn open_append(&mut self, path: &Path) -> std::io::Result<Self::File> {
            self.inner.lock().unwrap().open_append(path)
        }
        fn append(&mut self, file: &mut Self::File, bytes: &[u8]) -> std::io::Result<()> {
            {
                let (m, c) = &*self.gate;
                let mut held = m.lock().unwrap();
                while *held {
                    held = c.wait(held).unwrap();
                }
            }
            if self.fail.swap(false, std::sync::atomic::Ordering::SeqCst) {
                return Err(std::io::Error::other("a failed write (test)"));
            }
            self.inner.lock().unwrap().append(file, bytes)
        }
        fn sync(&mut self, file: &mut Self::File) -> std::io::Result<()> {
            self.inner.lock().unwrap().sync(file)
        }
        fn truncate(&mut self, file: &mut Self::File, len: u64) -> std::io::Result<()> {
            self.inner.lock().unwrap().truncate(file, len)
        }
        fn remove(&mut self, path: &Path) -> std::io::Result<()> {
            self.inner.lock().unwrap().remove(path)
        }
        fn sync_dir(&mut self, dir: &Path) -> std::io::Result<()> {
            self.inner.lock().unwrap().sync_dir(dir)
        }
        fn salt(&mut self) -> [u8; 16] {
            self.inner.lock().unwrap().salt()
        }
    }

    /// Until the writer has written everything appended (at most 5 s).
    fn drained<F: Fs>(s: &mut Spill<F>) {
        let t = std::time::Instant::now();
        while s.pending().0 > 0 && t.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(s.pending().0, 0, "the writer didn't catch up");
    }

    /// (The agreement-tick stalls item, step 2; @fable-reviewer's row) While the disk holds one append for 2 s, the
    /// simulation thread goes on: it appends more frames, reads a frame still pending and reads one already written,
    /// all within a few ms, and nothing breaks. Once the disk lets go, the writer catches up and every frame reads back
    /// from the files. The held append shows in the writer's timing, none on the simulation thread.
    #[test]
    fn a_held_append_never_holds_the_simulation_thread() {
        let fs = GatedFs::new();
        let es = entries(20, 100);
        let mut s = Spill::create_threaded(fs.clone(), Path::new("spill"), DEFAULT_CAP_BYTES).unwrap();
        for f in 0..4u64 {
            s.append(Frame(f), &es[f as usize..f as usize + 1]);
        }
        drained(&mut s);
        fs.hold(true);
        let held_at = std::time::Instant::now();
        s.append(Frame(4), &es[4..5]);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let t = std::time::Instant::now();
        for f in 5..20u64 {
            s.append(Frame(f), &es[f as usize..f as usize + 1]);
        }
        let pending = s.read(Frame(10));
        let written = s.read(Frame(1));
        let took = t.elapsed();
        eprintln!("15 appends and 2 reads while the disk held a write: {took:?}");
        assert_eq!(pending.map(ids), Some(vec![es[10].id()]), "a pending frame");
        assert_eq!(written.map(ids), Some(vec![es[1].id()]), "a written frame");
        // Generous for a loaded machine: the work is all in memory, against a 2 s hold.
        assert!(took < std::time::Duration::from_millis(500), "the simulation thread waited: {took:?}");
        assert!(!s.broken());
        assert!(s.pending().0 > 0, "nothing pending while the disk held a write");
        std::thread::sleep(std::time::Duration::from_secs(2).saturating_sub(held_at.elapsed()));
        fs.hold(false);
        drained(&mut s);
        for f in 0..20u64 {
            assert_eq!(s.read(Frame(f)).map(ids), Some(vec![es[f as usize].id()]), "frame {f} from the files");
        }
        assert!(!s.broken());
        let (live, writer) = (SpillLog::io(&s), SpillLog::writer_io(&s));
        eprintln!("simulation thread {live:?}; writer {writer:?}");
        assert_eq!(live.write.count + live.create.count, 0, "a write or create on the simulation thread");
        assert!(writer.write.max_ns >= 1_500_000_000, "the held append isn't in the writer's timing: {writer:?}");
        assert_eq!(writer.create.count, 2, "one segment and the next created ahead: {writer:?}");
    }

    /// (@engine-architect's sizing) A disk held for 5 s while the session appends at 60 frames a second, about 1.2 KB
    /// a frame (above the 4.4 MB a minute measured), overflows nothing and breaks nothing: the pending bytes stay far
    /// below [`PENDING_CAP_BYTES`].
    #[test]
    fn five_seconds_of_a_held_disk_overflow_nothing() {
        let fs = GatedFs::new();
        let es = entries(6, 190);
        let mut s = Spill::create_threaded(fs.clone(), Path::new("spill"), DEFAULT_CAP_BYTES).unwrap();
        fs.hold(true);
        let start = std::time::Instant::now();
        let mut f = 0u64;
        while start.elapsed() < std::time::Duration::from_secs(5) {
            s.append(Frame(f), &es);
            f += 1;
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        let (pending, overflows) = s.pending();
        eprintln!("{f} frames over 5 s held: {pending} bytes pending, {overflows} overflows");
        assert!(!s.broken());
        assert_eq!(overflows, 0);
        assert!(pending < PENDING_CAP_BYTES / 64, "{pending} bytes pending");
        fs.hold(false);
        drained(&mut s);
        assert_eq!(s.read(Frame(f - 1)).map(|v| v.len()), Some(es.len()));
        assert!(!s.broken());
    }

    /// Past the pending cap a threaded spill breaks, counted, without waiting on the disk; and dropping it while its
    /// writer is stuck waits at most [`DRAIN_WAIT`].
    #[test]
    fn past_the_pending_cap_the_spill_breaks_without_waiting_and_drops_in_bounded_time() {
        let fs = GatedFs::new();
        let es = entries(1, 500);
        let mut s = Spill::create_threaded_with(fs.clone(), Path::new("spill"), DEFAULT_CAP_BYTES, SEGMENT_BYTES, 4096)
            .unwrap();
        fs.hold(true);
        // The writer inside the held append: its segment created (and the next ahead), then a moment to reach the gate.
        s.append(Frame(0), &es);
        let t = std::time::Instant::now();
        while SpillLog::writer_io(&s).create.count < 2 && t.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        let t = std::time::Instant::now();
        let mut f = 1u64;
        while !s.broken() && f < 100 {
            s.append(Frame(f), &es);
            f += 1;
        }
        let took = t.elapsed();
        eprintln!("broke after {f} appends in {took:?}");
        assert!(s.broken(), "never broke past the cap");
        assert_eq!(s.pending().1, 1, "the overflow isn't counted once");
        assert!(took < std::time::Duration::from_millis(500), "appending past the cap waited: {took:?}");
        assert_eq!(s.read(Frame(0)), None, "a broken spill reads nothing");
        let t = std::time::Instant::now();
        drop(s);
        let took = t.elapsed();
        eprintln!("dropped with the writer stuck in {took:?}");
        assert!(took < DRAIN_WAIT + std::time::Duration::from_secs(1), "the drop waited {took:?}");
        assert!(took + std::time::Duration::from_millis(100) >= DRAIN_WAIT, "the writer wasn't stuck: {took:?}");
        fs.hold(false);
    }

    /// (@design-reviewer's Low) A call that fails on the writer thread breaks the spill, as a failed call here did: a
    /// written frame and a pending one both read `None` from then on.
    #[test]
    fn a_failed_write_on_the_writer_breaks_the_spill() {
        let fs = GatedFs::new();
        let es = entries(8, 100);
        let mut s = Spill::create_threaded(fs.clone(), Path::new("spill"), DEFAULT_CAP_BYTES).unwrap();
        for f in 0..4u64 {
            s.append(Frame(f), &es[f as usize..f as usize + 1]);
        }
        drained(&mut s);
        fs.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        fs.hold(true);
        s.append(Frame(4), &es[4..5]);
        s.append(Frame(5), &es[5..6]);
        assert!(!s.broken(), "broken before the write failed");
        fs.hold(false);
        let t = std::time::Instant::now();
        while !s.broken() && t.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(s.broken(), "a failed write on the writer didn't break the spill");
        assert_eq!(s.read(Frame(1)), None, "a written frame of a broken spill");
        assert_eq!(s.read(Frame(5)), None, "a pending frame of a broken spill");
        assert!(!s.covers(Frame(2)));
    }

    /// A threaded spill past its byte cap sheds its oldest segments on the writer (never a partial frame), and
    /// dropping it removes every file, the one its writer created ahead included. The disk is held through the appends,
    /// so the shed segments still have pending runs (`drop_segment`): their frames read `None`, the kept ones from
    /// memory, then from the files once the writer catches up (@fable-reviewer).
    #[test]
    fn a_threaded_spill_sheds_and_its_drop_removes_every_file() {
        let fs = GatedFs::new();
        let e = entries(1, 900).remove(0);
        let seg = 3 * (HEAD as u64 + e.encode().len() as u64);
        let mut s =
            Spill::create_threaded_with(fs.clone(), Path::new("spill"), 2 * seg, seg, PENDING_CAP_BYTES).unwrap();
        fs.hold(true);
        for f in 0..12u64 {
            s.append(Frame(f), std::slice::from_ref(&e));
        }
        assert_eq!(s.read(Frame(0)), None, "a shed frame, still pending, reads None");
        assert_eq!(s.read(Frame(11)).map(|v| v.len()), Some(1), "a kept frame from memory");
        let (pending, _) = s.pending();
        assert!(pending > 0 && pending <= 2 * seg, "the shed runs left the pending tail: {pending} bytes");
        fs.hold(false);
        drained(&mut s);
        assert!(s.bytes() <= 2 * seg, "{} bytes", s.bytes());
        assert_eq!(s.read(Frame(0)), None, "the oldest frames went with their segment");
        let low = (0..12).find(|f| s.read(Frame(*f)).is_some()).unwrap();
        assert!((low..12).all(|f| s.read(Frame(f)).is_some_and(|v| v.len() == 1)), "a partial frame from {low}");
        assert!(!s.broken());
        assert!(fs.files() >= 2, "the files aren't there");
        drop(s);
        assert_eq!(fs.files(), 0, "files left after the drop");
    }
}
