//! The entry log on disk (v0.1.3 part 2, P2-8; S2 v1.15's `EntrySource::entries_spilled`, design note 2.3's last
//! resort).
//!
//! The node keeps final entries in memory down to `kept_from` (the time cap, `keep_s`). Below it, a late entry's
//! re-run job still needs the frames it reads, so every frame `Node::trim` drops from memory is first appended here,
//! and the replica reads it back through `entries_spilled`. A cache, not a record: nothing is synced, and a crash loses
//! it with the session, so it never needs recovering. A new spill starts in a folder of its own.
//!
//! - **Records:** (frame, length, `SignedEntry::encode`) appended to segment files `spill-<n>.log`, each up to
//!   [`SEGMENT_BYTES`]. The index (frame to the records' places) is in memory: about 16 bytes an entry.
//! - **What it covers:** every frame from the first one spilled up to `kept_from`, except below `low`. A frame with no
//!   record there is covered and empty. Past the byte cap (the user's "just as long as it doesn't break the disk"),
//!   the oldest segment goes, and `low` rises past every frame it held, so `read` answers `None` there, never a
//!   partial frame. A late entry spilled into a newer segment at a frame below `low` is unreachable with it.
//! - **A failed write or read** stops the spill for good (`broken`): `read` answers `None`, which the replica treats
//!   as its job failing (and goes to repair), never as an empty frame.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

use pe_seams::{Frame, SignedEntry};

use crate::store::Fs;

/// The largest segment file before a new one starts.
pub const SEGMENT_BYTES: u64 = 8 << 20;
/// The default cap on the spill's bytes on disk, per node.
pub const DEFAULT_CAP_BYTES: u64 = 1 << 30;

/// A record's header: the frame (8 bytes), then the entry's length (4).
const HEAD: usize = 12;

/// One segment file.
struct Segment {
    n: u64,
    bytes: u64,
    /// The highest frame with a record in it.
    high: Option<Frame>,
}

/// What the node needs of a spill (object-safe, so one node type serves `StdFs` and tests' `SimFs`).
pub trait SpillLog: Send {
    /// Append the entries of `frame`; nothing for an empty list.
    fn append(&mut self, frame: Frame, entries: &[SignedEntry]);
    /// Every entry spilled at `frame`, in the order appended. `None` if the frame isn't covered (below `low`,
    /// below the first frame spilled) or the spill is broken.
    fn read(&mut self, frame: Frame) -> Option<Vec<SignedEntry>>;
    /// Bytes on disk.
    fn bytes(&self) -> u64;
    /// Whether a write or read failed.
    fn broken(&self) -> bool;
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
    /// Each frame's records: (segment, offset, length of the entry's bytes).
    index: BTreeMap<Frame, Vec<(u64, u64, u32)>>,
    /// The lowest frame covered; `None` until the first append.
    low: Option<Frame>,
    total: u64,
    broken: bool,
}

impl<F: Fs> Spill<F> {
    /// A new spill in `dir`, which must not hold one already (a spill starts empty: a cache, never recovered).
    pub fn create(fs: F, dir: &Path, cap: u64) -> std::io::Result<Spill<F>> {
        Spill::create_with(fs, dir, cap, SEGMENT_BYTES)
    }

    /// [`Spill::create`] with segments of `seg` bytes (tests).
    pub fn create_with(mut fs: F, dir: &Path, cap: u64, seg: u64) -> std::io::Result<Spill<F>> {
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
            index: BTreeMap::new(),
            low: None,
            total: 0,
            broken: false,
        })
    }

    fn path(&self, n: u64) -> PathBuf {
        self.dir.join(format!("spill-{n}.log"))
    }

    fn write(&mut self, frame: Frame, bytes: &[u8]) -> std::io::Result<()> {
        let rec = HEAD as u64 + bytes.len() as u64;
        if self.file.is_none() || self.segments.back().is_none_or(|s| s.bytes + rec > self.seg) {
            let n = self.segments.back().map_or(0, |s| s.n + 1);
            let path = self.path(n);
            self.file = Some(self.fs.create_new(&path)?);
            self.segments.push_back(Segment { n, bytes: 0, high: None });
        }
        let mut out = Vec::with_capacity(rec as usize);
        out.extend_from_slice(&frame.0.to_le_bytes());
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
        let file = self.file.as_mut().expect("opened above");
        self.fs.append(file, &out)?;
        let seg = self.segments.back_mut().expect("pushed above");
        let at = seg.bytes;
        seg.bytes += rec;
        seg.high = Some(seg.high.map_or(frame, |h| h.max(frame)));
        self.index.entry(frame).or_default().push((seg.n, at, bytes.len() as u32));
        self.total += rec;
        Ok(())
    }

    /// Drop the oldest segments while over the cap (never the one being written).
    fn shed(&mut self) -> std::io::Result<()> {
        while self.total > self.cap && self.segments.len() > 1 {
            let old = self.segments.pop_front().expect("len > 1");
            self.total -= old.bytes;
            if let Some(h) = old.high {
                self.low = Some(self.low.map_or(Frame(h.0 + 1), |l| l.max(Frame(h.0 + 1))));
            }
            let low = self.low;
            self.index.retain(|f, recs| {
                recs.retain(|r| r.0 != old.n);
                low.is_none_or(|l| *f >= l) && !recs.is_empty()
            });
            let path = self.path(old.n);
            self.fs.remove(&path)?;
        }
        Ok(())
    }
}

impl<F: Fs + Send> SpillLog for Spill<F>
where
    F::File: Send,
{
    fn append(&mut self, frame: Frame, entries: &[SignedEntry]) {
        if self.broken || entries.is_empty() {
            return;
        }
        if self.low.is_none() {
            self.low = Some(frame);
        }
        for e in entries {
            if self.write(frame, &e.encode()).is_err() {
                self.broken = true;
                return;
            }
        }
        if self.shed().is_err() {
            self.broken = true;
        }
    }

    fn read(&mut self, frame: Frame) -> Option<Vec<SignedEntry>> {
        if self.broken || self.low.is_none_or(|l| frame < l) {
            return None;
        }
        let Some(recs) = self.index.get(&frame).cloned() else { return Some(Vec::new()) };
        let mut out = Vec::with_capacity(recs.len());
        for (n, at, len) in recs {
            let path = self.path(n);
            let bytes = match self.fs.read_at(&path, at, HEAD + len as usize) {
                Ok(b) if b.len() == HEAD + len as usize && b[..8] == frame.0.to_le_bytes() => b,
                _ => {
                    self.broken = true;
                    return None;
                }
            };
            match SignedEntry::decode(&bytes[HEAD..]) {
                Ok(e) => out.push(e),
                Err(_) => {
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

    fn broken(&self) -> bool {
        self.broken
    }
}

impl<F: Fs> Drop for Spill<F> {
    /// A cache of one session: its files go with it. A crash leaves them, for the app's start-up sweep.
    fn drop(&mut self) {
        self.file = None;
        for n in self.segments.iter().map(|s| s.n).collect::<Vec<_>>() {
            let path = self.path(n);
            let _ = self.fs.remove(&path);
        }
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

    #[test]
    fn a_spilled_frame_reads_back_whole_and_an_empty_covered_frame_is_empty_not_none() {
        let mut s = Spill::create(SimFs::new(), Path::new("spill"), DEFAULT_CAP_BYTES).unwrap();
        assert_eq!(s.read(Frame(5)), None, "nothing spilled yet");
        let es = entries(4, 10);
        s.append(Frame(5), &es[..2]);
        s.append(Frame(7), &es[2..]);
        s.append(Frame(5), &es[2..3]);
        let ids = |v: Vec<SignedEntry>| v.iter().map(|e| e.id()).collect::<Vec<_>>();
        assert_eq!(ids(s.read(Frame(5)).unwrap()), vec![es[0].id(), es[1].id(), es[2].id()]);
        assert_eq!(ids(s.read(Frame(7)).unwrap()), vec![es[2].id(), es[3].id()]);
        assert_eq!(s.read(Frame(6)), Some(Vec::new()), "covered and empty");
        assert_eq!(s.read(Frame(4)), None, "below the first frame spilled");
        assert!(!s.broken());
        // A second spill in the same folder is refused: a spill is never recovered.
        assert!(Spill::create(s.fs.clone(), Path::new("spill"), DEFAULT_CAP_BYTES).is_err());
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
}
