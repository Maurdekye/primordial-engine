//! The entry log on disk (v0.1.3 part 2, P2-8; S2 v1.15's `EntrySource::entries_spilled`, design note 2.3's last
//! resort).
//!
//! The node keeps final entries in memory down to `kept_from` (the time cap, `keep_s`). Below it, a late entry's
//! re-run job still needs the frames it reads, so every frame `Node::trim` drops from memory is first appended here,
//! and the replica reads it back through `entries_spilled` and `entries_of_set`. A cache, not a record: nothing is
//! synced, and a crash loses it with the session, so it never needs recovering. A new spill starts in a folder of its
//! own, and dropping it removes its files and the folder. A crash leaves them, for the app's start-up sweep.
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
    /// Bytes on disk.
    fn bytes(&self) -> u64;
    /// The index's bytes in memory (its runs, as allocated; diagnostics).
    fn index_bytes(&self) -> u64;
    /// Whether a write or read failed.
    fn broken(&self) -> bool;
    /// (S2 v1.28) Whether `read` covers `frame` now: not broken, and at or above `low`. A frame the trim removes that
    /// no spill covers goes to the node's hold instead (the joiner refresh item).
    fn covers(&self, frame: Frame) -> bool;
    /// (S3 v1.29; a diagnostic.) The time in each kind of file call so far; zero from a log that keeps no files.
    fn io(&self) -> StoreIo {
        StoreIo::default()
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
        if self.file.is_none() || self.segments.back().is_none_or(|s| s.bytes > 0 && s.bytes + len > self.seg) {
            let n = self.segments.back().map_or(0, |s| s.n + 1);
            let path = self.path(n);
            let t = std::time::Instant::now();
            let file = self.fs.create_new(&path);
            self.io.create.add(ns_since(t));
            self.file = Some(file?);
            self.segments.push_back(Segment { n, bytes: 0, high: None });
        }
        let file = self.file.as_mut().expect("opened above");
        let t = std::time::Instant::now();
        let wrote = self.fs.append(file, &out);
        self.io.write.add(ns_since(t));
        wrote?;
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
                    let path = self.path(old.n);
                    let t = std::time::Instant::now();
                    let removed = self.fs.remove(&path);
                    self.io.remove.add(ns_since(t));
                    removed?;
                    continue;
                };
                while self.index.front().is_some_and(|(f, _)| *f < low) {
                    self.index.pop_front();
                }
                self.low = Some(low);
                self.more = self.more.split_off(&low);
            }
            let path = self.path(old.n);
            let t = std::time::Instant::now();
            let removed = self.fs.remove(&path);
            self.io.remove.add(ns_since(t));
            removed?;
        }
        Ok(())
    }

    /// A run's bytes, its segment opened for reading at its first read; `None` on a failed open or read.
    fn read_bytes(&mut self, run: Run) -> Option<Vec<u8>> {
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
        if self.broken || entries.is_empty() {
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
        if self.broken || frame < low {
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
        self.broken
    }
    fn covers(&self, frame: Frame) -> bool {
        !self.broken && self.low.is_some_and(|low| frame >= low)
    }

    fn io(&self) -> StoreIo {
        self.io
    }
}

impl<F: Fs> Drop for Spill<F> {
    /// A cache of one session: its files and folder go with it. A crash leaves them, for the app's start-up sweep.
    fn drop(&mut self) {
        self.guard = None;
        self.file = None;
        self.readers.clear();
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
}
