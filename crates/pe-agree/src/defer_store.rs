//! v0.1.3 P2-2: checked entries waiting for their author's budget, on disk past the memory a queue may hold
//! (agreement.md 2, "Waiting entries"; the coordinator's queue-bound ruling (c)). Records go into fixed-size segment
//! files, found by slot. A segment's file goes once its last record is taken or forgotten, so the disk holds what still
//! waits and at most one partly released segment per writer, never what has passed through (@engine-architect's M1 on
//! a0cd073f7). The session's whole deferred disk use is capped ([`DEFER_DISK_CAP`]) on the live segments' bytes; past
//! it the node sheds (keeps only a hole), the author furthest over its allowance first, which really frees room.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use pe_seams::{SignedEntry, StoreIo};

use crate::spill::ns_since;
use crate::store::Fs;

/// The most bytes all waiting entries may take on disk in one session, beside the entry log's own cap
/// ([`crate::spill::DEFAULT_CAP_BYTES`]). It bounds a flood: an honest flush waits nearly all in memory (P2-4 [V]: 292 s
/// of two hands a frame, 35,040 entries, at most about 1,100 waiting, 270 KB), and at 32 KiB of memory per queue about
/// 1 MB on disk.
pub const DEFER_DISK_CAP: u64 = 256 << 20;

/// The largest segment before a new one starts.
pub const DEFER_SEGMENT_BYTES: u64 = 4 << 20;

/// What the node needs of a deferred store (object-safe, so one node type serves `StdFs` and tests' `SimFs`).
pub trait DeferStore: Send {
    /// Write `e`; its slot, or `None` if the cap leaves no room or the store is broken (the caller sheds it).
    fn put(&mut self, e: &SignedEntry) -> Option<u64>;
    /// Read back and release the entry at `slot`; `None` if it was never written, already taken, or a read failed.
    fn take(&mut self, slot: u64) -> Option<SignedEntry>;
    /// Release `slot` without reading it (its entry was admitted another way, or shed).
    fn forget(&mut self, slot: u64);
    /// Bytes on disk now: the segments that still hold a waiting record, and the one being written.
    fn bytes(&self) -> u64;
    /// Whether a write or read failed.
    fn broken(&self) -> bool;
    /// Segment files it couldn't remove (left for the session folder's sweep; the store goes on).
    fn leaked(&self) -> u64;
    /// (S3 v1.29; a diagnostic.) The time in each kind of file call so far; zero from a store that keeps no files.
    fn io(&self) -> StoreIo {
        StoreIo::default()
    }
}

/// One segment file: its bytes and how many of its records still wait.
struct Segment {
    bytes: u64,
    live: usize,
}

/// The deferred store over a file system `F` ([`crate::store::StdFs`], or `SimFs` in tests).
pub struct FsDeferStore<F: Fs> {
    fs: F,
    dir: PathBuf,
    cap: u64,
    seg: u64,
    /// Each segment on disk, by number; the last is the one being written.
    segments: BTreeMap<u32, Segment>,
    file: Option<(u32, F::File)>,
    readers: HashMap<u32, F::Reader>,
    /// Each waiting record: its segment, offset and length.
    slots: HashMap<u64, (u32, u64, u32)>,
    next_slot: u64,
    next_seg: u32,
    total: u64,
    broken: bool,
    /// Segments whose remove failed, and their bytes: tried once more at drop, and counted against the cap.
    leaked: Vec<u32>,
    leaked_bytes: u64,
    /// The time in each kind of file call ([`DeferStore::io`]; the agreement-tick stalls item).
    io: StoreIo,
}

impl<F: Fs> FsDeferStore<F> {
    /// A store in `dir` (which must exist; pe-app gives it the entry log's folder), at most `cap` bytes on disk.
    pub fn create(fs: F, dir: &Path, cap: u64) -> FsDeferStore<F> {
        FsDeferStore::create_with(fs, dir, cap, DEFER_SEGMENT_BYTES)
    }

    /// [`FsDeferStore::create`] with segments of at most `seg` bytes (tests use small ones).
    pub fn create_with(fs: F, dir: &Path, cap: u64, seg: u64) -> FsDeferStore<F> {
        FsDeferStore {
            fs,
            dir: dir.to_path_buf(),
            cap,
            seg: seg.max(1),
            segments: BTreeMap::new(),
            file: None,
            readers: HashMap::new(),
            slots: HashMap::new(),
            next_slot: 0,
            next_seg: 0,
            total: 0,
            broken: false,
            leaked: Vec::new(),
            leaked_bytes: 0,
            io: StoreIo::default(),
        }
    }

    fn path(&self, n: u32) -> PathBuf {
        self.dir.join(format!("deferred-{n:08}.log"))
    }

    /// The segment to write `len` more bytes into: the current one, or a new one past the segment size.
    fn writing(&mut self, len: u64) -> std::io::Result<u32> {
        let full = self
            .file
            .as_ref()
            .is_none_or(|(n, _)| self.segments.get(n).is_none_or(|s| s.bytes > 0 && s.bytes + len > self.seg));
        if full {
            let old = self.file.take().map(|(n, _)| n);
            let n = self.next_seg;
            self.next_seg += 1;
            let path = self.path(n);
            let t = std::time::Instant::now();
            let f = self.fs.create_new(&path);
            self.io.create.add(ns_since(t));
            let f = f?;
            self.file = Some((n, f));
            self.segments.insert(n, Segment { bytes: 0, live: 0 });
            // The segment written before may already hold nothing that waits.
            if let Some(o) = old {
                self.drop_if_empty(o);
            }
        }
        Ok(self.file.as_ref().map(|(n, _)| *n).expect("opened above"))
    }

    /// Remove segment `n` if no record of it waits, the one being written too: it is closed first, and the next `put`
    /// opens a new one. Never truncated in place: on Windows `set_len` on an append-mode handle is refused (Access is
    /// denied), which marked the store broken for the session (@fable-reviewer's N1 on 15566ebed). A remove that fails
    /// (on Windows another process can hold a just-closed file for a moment) doesn't break the store: the segment's
    /// bytes have left the live count, its number is never used again, and the file is counted as leaked: tried once
    /// more at drop, else left for the session folder's sweep (@engine-architect's Low on P2-2). Leaked bytes still
    /// count against the cap, and once live and leaked bytes reach it the store is broken (it sheds past memory, as
    /// on a failed write), so a file system that keeps refusing can't let a flood write past the cap unseen
    /// (@fable-reviewer's Lows on the follow-up).
    fn drop_if_empty(&mut self, n: u32) {
        let Some(s) = self.segments.get(&n) else { return };
        if s.live > 0 {
            return;
        }
        let bytes = s.bytes;
        self.readers.remove(&n);
        if self.file.as_ref().is_some_and(|(w, _)| *w == n) {
            if bytes == 0 {
                return;
            }
            self.file = None;
        }
        self.segments.remove(&n);
        self.total -= bytes;
        let path = self.path(n);
        let t = std::time::Instant::now();
        let removed = self.fs.remove(&path);
        self.io.remove.add(ns_since(t));
        if removed.is_err() {
            self.leaked.push(n);
            self.leaked_bytes += bytes;
            if self.total + self.leaked_bytes >= self.cap {
                self.broken = true;
            }
        }
    }

    fn release(&mut self, slot: u64) -> Option<(u32, u64, u32)> {
        let at = self.slots.remove(&slot)?;
        if let Some(s) = self.segments.get_mut(&at.0) {
            s.live = s.live.saturating_sub(1);
        }
        Some(at)
    }
}

impl<F: Fs + Send> DeferStore for FsDeferStore<F>
where
    F::File: Send,
    F::Reader: Send,
{
    fn put(&mut self, e: &SignedEntry) -> Option<u64> {
        if self.broken {
            return None;
        }
        let bytes = e.encode();
        let len = bytes.len() as u64;
        if self.total + self.leaked_bytes + len > self.cap {
            return None;
        }
        let n = match self.writing(len) {
            Ok(n) => n,
            Err(_) => {
                self.broken = true;
                return None;
            }
        };
        let file = &mut self.file.as_mut().expect("the writer").1;
        let t = std::time::Instant::now();
        let wrote = self.fs.append(file, &bytes);
        self.io.write.add(ns_since(t));
        if wrote.is_err() {
            self.broken = true;
            return None;
        }
        let s = self.segments.get_mut(&n).expect("the writer's segment");
        let at = s.bytes;
        s.bytes += len;
        s.live += 1;
        self.total += len;
        let slot = self.next_slot;
        self.next_slot += 1;
        self.slots.insert(slot, (n, at, len as u32));
        Some(slot)
    }

    fn take(&mut self, slot: u64) -> Option<SignedEntry> {
        let (n, at, len) = self.release(slot)?;
        let t = std::time::Instant::now();
        let bytes = (|| {
            if !self.readers.contains_key(&n) {
                let r = self.fs.open_read(&self.path(n)).ok()?;
                self.readers.insert(n, r);
            }
            let reader = self.readers.get_mut(&n)?;
            self.fs.read_from(reader, at, len as usize).ok()
        })();
        self.io.read.add(ns_since(t));
        let read = bytes.and_then(|b| SignedEntry::decode(&b).ok());
        if read.is_none() {
            self.broken = true;
        }
        self.drop_if_empty(n);
        read
    }

    fn forget(&mut self, slot: u64) {
        if let Some((n, _, _)) = self.release(slot) {
            self.drop_if_empty(n);
        }
    }

    fn bytes(&self) -> u64 {
        self.total
    }

    fn broken(&self) -> bool {
        self.broken
    }

    fn leaked(&self) -> u64 {
        self.leaked.len() as u64
    }

    fn io(&self) -> StoreIo {
        self.io
    }
}

impl<F: Fs> Drop for FsDeferStore<F> {
    fn drop(&mut self) {
        self.readers.clear();
        self.file = None;
        let segs: Vec<u32> = self.segments.keys().chain(&self.leaked).copied().collect();
        for n in segs {
            let _ = self.fs.remove(&self.path(n));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SimFs;
    use bytes::Bytes;
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{Class, Frame};

    fn entries(n: usize, payload: usize) -> Vec<SignedEntry> {
        let keys = TestKeys::new(3, 1);
        let mut b = EntryBuilder::new(&keys, 0);
        (0..n).map(|i| b.next(Class::Input, Frame(i as u64), Bytes::from(vec![7; payload]))).collect()
    }

    fn store(cap: u64, seg: u64) -> FsDeferStore<SimFs> {
        let mut fs = SimFs::new();
        fs.create_dir_all(Path::new("d")).unwrap();
        FsDeferStore::create_with(fs, Path::new("d"), cap, seg)
    }

    #[test]
    fn a_waiting_entry_reads_back_as_written_and_the_disk_empties_when_none_waits() {
        let mut s = store(1 << 20, 1 << 20);
        let es = entries(5, 100);
        let slots: Vec<u64> = es.iter().map(|e| s.put(e).expect("room")).collect();
        assert!(s.bytes() > 0);
        assert_eq!(s.take(slots[2]).map(|e| e.id()), Some(es[2].id()));
        assert_eq!(s.take(slots[2]), None, "taken once");
        s.forget(slots[0]);
        for &i in &[1, 3, 4] {
            assert_eq!(s.take(slots[i]).map(|e| e.id()), Some(es[i].id()));
        }
        assert_eq!(s.bytes(), 0, "emptied once nothing waits");
        assert!(!s.broken());
        let slot = s.put(&es[0]).expect("room again");
        assert_eq!(s.take(slot).map(|e| e.id()), Some(es[0].id()), "writes again after emptying");
    }

    /// @engine-architect's Low on P2-2: a remove the file system refuses (Windows, a file another process holds) leaves
    /// the store working: the file is counted as leaked, its bytes leave the count, and puts and takes go on.
    #[test]
    fn a_refused_remove_leaks_the_file_and_the_store_goes_on() {
        let es = entries(6, 100);
        let one = es[0].encode().len() as u64;
        let mut s = store(4 * one, one);
        s.fs.refuse_remove = true;
        for e in &es[..3] {
            let slot = s.put(e).expect("room");
            assert_eq!(s.take(slot).map(|x| x.id()), Some(e.id()));
        }
        assert!(!s.broken(), "a refused remove broke the store");
        assert!(s.leaked() >= 2, "leaked {}", s.leaked());
        assert!(s.bytes() <= one, "a leaked file still counts as live: {} bytes", s.bytes());
        s.fs.refuse_remove = false;
        let slot = s.put(&es[3]).expect("room after leaks");
        assert_eq!(s.take(slot).map(|x| x.id()), Some(es[3].id()));
        assert!(!s.broken());
    }

    /// @fable-reviewer's Low 2 on the follow-up: leaked bytes still count against the cap, so a file system that keeps
    /// refusing removes breaks the store once live and leaked bytes reach the cap, rather than letting writes past it.
    #[test]
    fn leaked_bytes_count_against_the_cap() {
        let es = entries(6, 100);
        let one = es[0].encode().len() as u64;
        let mut s = store(4 * one, one);
        s.fs.refuse_remove = true;
        let mut leaked = 0;
        for e in &es {
            match s.put(e) {
                Some(slot) => {
                    let _ = s.take(slot);
                    leaked += 1;
                }
                None => break,
            }
        }
        assert!(leaked <= 4, "{leaked} records written past a 4-record cap");
        assert!(s.broken(), "the cap filled with leaked files and the store went on");
    }

    #[test]
    fn past_the_cap_nothing_is_written() {
        let es = entries(10, 1000);
        let one = es[0].encode().len() as u64;
        let mut s = store(3 * one, 1 << 20);
        let put: Vec<Option<u64>> = es.iter().take(4).map(|e| s.put(e)).collect();
        assert!(put[..3].iter().all(Option::is_some) && put[3].is_none(), "{put:?}");
        assert!(!s.broken(), "a full store isn't broken");
    }

    /// @engine-architect's M1 on a0cd073f7: one record that never drains while many pass through holds its segment,
    /// not everything written since. With 4-record segments, a record kept from the first segment and 200 put and
    /// taken after it leave at most that segment and the one being written on disk, and the cap still has room.
    #[test]
    fn a_record_that_never_drains_holds_its_segment_not_what_passed_through() {
        let es = entries(201, 100);
        let one = es[0].encode().len() as u64;
        let mut s = store(20 * one, 4 * one);
        let kept = s.put(&es[0]).expect("room");
        for e in &es[1..] {
            let slot = s.put(e).expect("room: released segments go");
            assert_eq!(s.take(slot).map(|x| x.id()), Some(e.id()));
        }
        assert!(s.bytes() <= 8 * one, "{} bytes on disk for one waiting record", s.bytes());
        assert_eq!(s.take(kept).map(|x| x.id()), Some(es[0].id()));
        assert!(!s.broken());
    }

    /// @fable-reviewer's F1 on a0cd073f7: with room for three records, put a, put b, take a, put c, take b, put d must
    /// fit, since one record waits. Before segments the file only emptied when nothing waited, so d was refused.
    #[test]
    fn churn_with_one_record_waiting_never_fills_the_cap() {
        let es = entries(4, 100);
        let one = es[0].encode().len() as u64;
        let mut s = store(3 * one, 2 * one);
        let a = s.put(&es[0]).expect("a");
        let b = s.put(&es[1]).expect("b");
        assert!(s.take(a).is_some());
        let c = s.put(&es[2]).expect("c");
        assert!(s.take(b).is_some());
        let d = s.put(&es[3]).expect("d must fit: one record waits");
        assert_eq!(s.take(c).map(|e| e.id()), Some(es[2].id()));
        assert_eq!(s.take(d).map(|e| e.id()), Some(es[3].id()));
    }
}
