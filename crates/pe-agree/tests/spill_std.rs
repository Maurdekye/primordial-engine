//! The spill (P2-8, the entry log on disk) on the real file system, in cargo's per-target temporary folder
//! (@fable-reviewer's M3 on d8f524ae0: the configuration that ships), and an ignored timing of reading it back.

use std::path::PathBuf;

use bytes::Bytes;
use pe_agree::spill::{DEFAULT_CAP_BYTES, Spill, SpillLog};
use pe_agree::store::{Fs, StdFs};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Frame, SignedEntry};

fn fresh(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("spill_std").join(name);
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn entries(n: usize, size: usize) -> Vec<SignedEntry> {
    let keys = TestKeys::new(5, 1);
    let mut b = EntryBuilder::new(&keys, 0);
    (0..n).map(|i| b.next(Class::Input, Frame(i as u64), Bytes::from(vec![7u8; size]))).collect()
}

fn logs(d: &PathBuf) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .map(|r| r.flatten().filter_map(|e| e.file_name().to_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
fn on_std_fs_segments_roll_over_shed_and_go_with_the_spill() {
    let d = fresh("segments");
    let es = entries(3, 200);
    let rec: u64 = es.iter().map(|e| 12 + e.encode().len() as u64).sum();
    // Segments of four frames, a cap of three segments.
    let mut s = Spill::create_with(StdFs, &d, 3 * 4 * rec, 4 * rec).unwrap();
    s.start(Frame(0));
    for f in 0..6u64 {
        s.append(Frame(f), &es);
    }
    assert_eq!(logs(&d), ["spill-0.log", "spill-1.log"]);
    // Read from the closed segment and from the one still open for appends, after more appends to it.
    assert_eq!(s.read(Frame(1)).map(|v| v.len()), Some(3));
    assert_eq!(s.read(Frame(5)).map(|v| v.len()), Some(3));
    s.append(Frame(6), &es);
    assert_eq!(s.read(Frame(6)).map(|v| v.len()), Some(3), "appended after the segment's reader opened");
    // A second spill in the folder is refused.
    assert!(Spill::create(StdFs, &d, DEFAULT_CAP_BYTES).is_err());
    // Past the cap nothing goes while the drive's free space can be read (M3 A8 1f). Once nothing needs the oldest
    // segment, its file goes and its frames read None.
    for f in 7..14u64 {
        s.append(Frame(f), &es);
    }
    assert!(s.free().is_some(), "the free space was read as a segment started");
    assert_eq!(s.read(Frame(0)).map(|v| v.len()), Some(3), "past the cap, and kept");
    s.release(Frame(4));
    assert!(!logs(&d).contains(&"spill-0.log".to_string()), "{:?}", logs(&d));
    assert_eq!(s.read(Frame(0)), None);
    assert_eq!(s.read(Frame(13)).map(|v| v.len()), Some(3));
    assert!(!s.broken());
    drop(s);
    assert!(!d.exists(), "the folder went with the spill: {:?}", logs(&d));
}

/// (M3 A8 1f) The real file system says how much is free on a folder's drive, and says so when it can't.
#[test]
fn std_fs_reads_the_drive_s_free_space() {
    let d = fresh("free");
    std::fs::create_dir_all(&d).unwrap();
    let free = StdFs.free(&d).expect("this drive's free space");
    assert!(free > 0 && free < 1 << 60, "{free} bytes free");
    assert!(StdFs.free(&d.join("not there")).is_err());
    let _ = std::fs::remove_dir(&d);
}

/// @engine-architect's M1 (c) and @fable-reviewer's M2 on d8f524ae0, the read side alone: 10 s at 60 Hz (600
/// frames) and 60 s (3,600) of 4 entries, spilled to the real disk, then read back frame by frame as a re-run would.
/// Release: `cargo test --release -p pe-agree --test spill_std -- --ignored --nocapture`.
#[test]
#[ignore = "a timing: release, --ignored --nocapture"]
fn timing_reading_spilled_frames_back() {
    let d = fresh("timing");
    let es = entries(4, 120);
    let mut s = Spill::create(StdFs, &d, DEFAULT_CAP_BYTES).unwrap();
    s.start(Frame(0));
    let t = std::time::Instant::now();
    for f in 0..3_600u64 {
        s.append(Frame(f), &es);
    }
    let write = t.elapsed();
    let bytes = s.bytes();
    for n in [600u64, 3_600] {
        let mut worst = std::time::Duration::ZERO;
        let t = std::time::Instant::now();
        for f in 0..n {
            let one = std::time::Instant::now();
            assert_eq!(s.read(Frame(f)).map(|v| v.len()), Some(4));
            worst = worst.max(one.elapsed());
        }
        let all = t.elapsed();
        println!(
            "read {n} frames: {:.2} ms in all, {:.1} us a frame, worst {:.1} us",
            all.as_secs_f64() * 1e3,
            all.as_secs_f64() * 1e6 / n as f64,
            worst.as_secs_f64() * 1e6
        );
    }
    println!(
        "wrote 3,600 frames ({bytes} bytes, {} entries a frame of {} bytes) in {:.2} ms; index {} bytes",
        es.len(),
        es[0].encode().len(),
        write.as_secs_f64() * 1e3,
        s.index_bytes()
    );
}

/// (The agreement-tick stalls item, step 2; @fable-reviewer's required row) The threaded spill pe-app uses, on the real
/// disk: segments roll over on its writer thread (the next created ahead), a frame reads back right after its append
/// (from memory or the file) and every frame once the writer has caught up, a released segment's file goes, and
/// dropping it removes every file and the folder, the one created ahead included.
#[test]
fn on_std_fs_a_threaded_spill_rolls_over_sheds_and_goes_with_the_spill() {
    let d = fresh("threaded");
    let es = entries(3, 200);
    let rec: u64 = es.iter().map(|e| 12 + e.encode().len() as u64).sum();
    let mut s =
        Spill::create_threaded_with(StdFs, &d, 3 * 4 * rec, 4 * rec, pe_agree::spill::PENDING_CAP_BYTES).unwrap();
    s.start(Frame(0));
    let caught_up = |s: &Spill<StdFs>, n: u64| {
        let t = std::time::Instant::now();
        while s.writer_io().write.count < n && t.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(s.writer_io().write.count, n, "the writer didn't catch up");
    };
    for f in 0..6u64 {
        s.append(Frame(f), &es);
        assert_eq!(s.read(Frame(f)).map(|v| v.len()), Some(3), "frame {f} right after its append");
    }
    caught_up(&s, 6);
    for f in 0..6u64 {
        assert_eq!(s.read(Frame(f)).map(|v| v.len()), Some(3), "frame {f} from its file");
    }
    assert!(logs(&d).contains(&"spill-1.log".to_string()), "{:?}", logs(&d));
    // Past the cap nothing goes while the drive's free space can be read (M3 A8 1f). Once nothing needs the oldest
    // segment, its file goes and its frames read None.
    for f in 6..14u64 {
        s.append(Frame(f), &es);
    }
    caught_up(&s, 14);
    assert!(s.free().is_some(), "the writer read the free space as a segment started");
    assert_eq!(s.read(Frame(0)).map(|v| v.len()), Some(3), "past the cap, and kept");
    s.release(Frame(4));
    let t = std::time::Instant::now();
    while logs(&d).contains(&"spill-0.log".to_string()) && t.elapsed() < std::time::Duration::from_secs(10) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(!logs(&d).contains(&"spill-0.log".to_string()), "{:?}", logs(&d));
    assert_eq!(s.read(Frame(0)), None);
    assert_eq!(s.read(Frame(13)).map(|v| v.len()), Some(3));
    assert!(!s.broken());
    drop(s);
    assert!(!d.exists(), "the folder went with the spill: {:?}", logs(&d));
}
