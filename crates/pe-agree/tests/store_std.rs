//! The storage seam on the real file system (StdFs), in cargo's per-target temporary folder: a round trip through a
//! checkpoint and a reopen, a segment that can't be deleted while another handle holds it open (Windows), a torn
//! tail cut back on reopen and a failed append cut back in place (both refused on Windows while the log's handle was
//! opened in append mode), and an ignored timing run of append+sync.

use std::cell::Cell;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use pe_agree::store::{Fs, Log, Options, StdFs};

fn fresh(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("store_std").join(name);
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn state(r: &pe_agree::store::Recovered) -> Vec<(u16, Vec<u8>)> {
    r.records.iter().map(|r| (r.kind, r.payload.clone())).collect()
}

#[test]
fn round_trip_through_a_checkpoint() {
    let d = fresh("round_trip");
    let (mut log, r) = Log::open(StdFs, &d, Options::default()).unwrap();
    assert!(r.records.is_empty());
    log.append(1, b"one").unwrap();
    log.append(2, &[9; 5000]).unwrap();
    log.sync().unwrap();
    drop(log);
    let (mut log, r) = Log::open(StdFs, &d, Options::default()).unwrap();
    assert_eq!(state(&r), vec![(1, b"one".to_vec()), (2, vec![9; 5000])]);
    log.checkpoint(&[(3, b"live")]).unwrap();
    log.append(4, b"after").unwrap();
    log.sync().unwrap();
    drop(log);
    let (_, r) = Log::open(StdFs, &d, Options::default()).unwrap();
    assert_eq!(state(&r), vec![(3, b"live".to_vec()), (4, b"after".to_vec())]);
    let segs = std::fs::read_dir(&d).unwrap().count();
    assert_eq!(segs, 1, "the old segment is gone");
}

#[test]
fn a_segment_held_open_elsewhere_is_left_and_removed_later() {
    let d = fresh("held_open");
    let (mut log, _) = Log::open(StdFs, &d, Options::default()).unwrap();
    log.append(1, b"old").unwrap();
    log.sync().unwrap();
    let old: Vec<PathBuf> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(old.len(), 1);
    // Another program holds the old segment open without delete sharing (a backup or a scanner, say), so on
    // Windows the delete fails. (std's own handles allow delete sharing.)
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(
        &mut o, 3, /* FILE_SHARE_READ | FILE_SHARE_WRITE: the log still appends to it */
    );
    let held = o.open(&old[0]).unwrap();
    log.checkpoint(&[(2, b"new")]).unwrap();
    log.append(3, b"more").unwrap();
    log.sync().unwrap();
    drop(log);
    #[cfg(windows)]
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2, "the held segment couldn't be deleted");
    let (log, r) = Log::open(StdFs, &d, Options::default()).unwrap();
    assert_eq!(state(&r), vec![(2, b"new".to_vec()), (3, b"more".to_vec())]);
    drop(log);
    drop(held);
    let (_, r) = Log::open(StdFs, &d, Options::default()).unwrap();
    assert_eq!(state(&r), vec![(2, b"new".to_vec()), (3, b"more".to_vec())]);
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "the leftover is removed once nothing holds it");
}

/// The one segment file in `d`.
fn segment(d: &Path) -> PathBuf {
    let files: Vec<PathBuf> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(files.len(), 1, "one segment");
    files[0].clone()
}

#[test]
fn a_torn_tail_is_cut_back_on_reopen_and_the_log_goes_on() {
    let d = fresh("torn_tail");
    let (mut log, _) = Log::open(StdFs, &d, Options::default()).unwrap();
    log.append(1, b"one").unwrap();
    log.append(2, &[9; 3000]).unwrap();
    log.sync().unwrap();
    drop(log);
    // What a crash mid-write leaves: bytes past the last synced batch that don't make a record.
    let seg = segment(&d);
    let len = std::fs::metadata(&seg).unwrap().len();
    let mut f = std::fs::OpenOptions::new().append(true).open(&seg).unwrap();
    io::Write::write_all(&mut f, &[0xA5; 77]).unwrap();
    drop(f);
    let (mut log, r) = Log::open(StdFs, &d, Options::default()).expect("a torn tail reopens");
    assert_eq!(r.torn_bytes, 77);
    assert_eq!(state(&r), vec![(1, b"one".to_vec()), (2, vec![9; 3000])]);
    assert!(std::fs::metadata(&seg).unwrap().len() >= len, "cut back to the synced length, then a commit added");
    log.append(3, b"after").unwrap();
    log.sync().unwrap();
    drop(log);
    let (_, r) = Log::open(StdFs, &d, Options::default()).unwrap();
    assert_eq!(r.torn_bytes, 0);
    assert_eq!(state(&r), vec![(1, b"one".to_vec()), (2, vec![9; 3000]), (3, b"after".to_vec())]);
}

/// [`StdFs`], except that while `fail` is set an append writes the first half of its bytes and then fails.
struct HalfAppend {
    fail: Rc<Cell<bool>>,
}

impl Fs for HalfAppend {
    type File = std::fs::File;
    type Reader = std::fs::File;
    fn create_dir_all(&mut self, dir: &Path) -> io::Result<()> {
        StdFs.create_dir_all(dir)
    }
    fn list(&mut self, dir: &Path) -> io::Result<Vec<String>> {
        StdFs.list(dir)
    }
    fn read(&mut self, path: &Path) -> io::Result<Vec<u8>> {
        StdFs.read(path)
    }
    fn read_at(&mut self, path: &Path, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        StdFs.read_at(path, offset, len)
    }
    fn open_read(&mut self, path: &Path) -> io::Result<std::fs::File> {
        StdFs.open_read(path)
    }
    fn read_from(&mut self, file: &mut std::fs::File, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        StdFs.read_from(file, offset, len)
    }
    fn create_new(&mut self, path: &Path) -> io::Result<std::fs::File> {
        StdFs.create_new(path)
    }
    fn open_append(&mut self, path: &Path) -> io::Result<std::fs::File> {
        StdFs.open_append(path)
    }
    fn append(&mut self, file: &mut std::fs::File, bytes: &[u8]) -> io::Result<()> {
        if self.fail.get() {
            StdFs.append(file, &bytes[..bytes.len() / 2])?;
            return Err(io::Error::other("the disk failed mid-write"));
        }
        StdFs.append(file, bytes)
    }
    fn sync(&mut self, file: &mut std::fs::File) -> io::Result<()> {
        StdFs.sync(file)
    }
    fn truncate(&mut self, file: &mut std::fs::File, len: u64) -> io::Result<()> {
        StdFs.truncate(file, len)
    }
    fn remove(&mut self, path: &Path) -> io::Result<()> {
        StdFs.remove(path)
    }
    fn remove_dir(&mut self, dir: &Path) -> io::Result<()> {
        StdFs.remove_dir(dir)
    }
    fn sync_dir(&mut self, dir: &Path) -> io::Result<()> {
        StdFs.sync_dir(dir)
    }
    fn salt(&mut self) -> [u8; 16] {
        StdFs.salt()
    }
}

#[test]
fn a_failed_append_is_cut_back_and_retried_without_poisoning_the_log() {
    let d = fresh("failed_append");
    let fail = Rc::new(Cell::new(false));
    let (mut log, _) = Log::open(HalfAppend { fail: fail.clone() }, &d, Options::default()).unwrap();
    log.append(1, b"one").unwrap();
    log.sync().unwrap();
    let seg = segment(&d);
    let len = std::fs::metadata(&seg).unwrap().len();
    log.append(2, &[7; 4000]).unwrap();
    fail.set(true);
    assert!(log.sync().is_err());
    assert!(!log.poisoned(), "the half-written batch was cut back, so the log isn't poisoned");
    assert_eq!(std::fs::metadata(&seg).unwrap().len(), len, "the file is as it was");
    fail.set(false);
    log.sync().expect("the retry writes the batch");
    log.append(3, b"three").unwrap();
    log.sync().unwrap();
    drop(log);
    let (_, r) = Log::open(StdFs, &d, Options::default()).unwrap();
    assert_eq!(r.torn_bytes, 0, "the retry wrote at the cut, not past the half batch");
    assert_eq!(state(&r), vec![(1, b"one".to_vec()), (2, vec![7; 4000]), (3, b"three".to_vec())]);
}

/// `cargo test -p pe-agree --test store_std -- --ignored --nocapture timing`: append+sync of one 120 B record (a
/// hand entry's size), 500 times, on the disk that holds the target folder.
#[test]
#[ignore]
fn timing() {
    let d = fresh("timing");
    let (mut log, _) = Log::open(StdFs, &d, Options::default()).unwrap();
    let rec = [7u8; 120];
    let mut ms: Vec<f64> = Vec::new();
    for _ in 0..500 {
        let t = std::time::Instant::now();
        log.append(16, &rec).unwrap();
        log.sync().unwrap();
        ms.push(t.elapsed().as_secs_f64() * 1e3);
    }
    ms.sort_by(f64::total_cmp);
    let at = |q: f64| ms[((ms.len() - 1) as f64 * q) as usize];
    println!(
        "append+sync of 120 B, {} runs at {}: median {:.2} ms, p90 {:.2}, p99 {:.2}, max {:.2}",
        ms.len(),
        d.display(),
        at(0.5),
        at(0.9),
        at(0.99),
        at(1.0)
    );
}
