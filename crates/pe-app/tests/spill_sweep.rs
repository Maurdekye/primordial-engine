//! The start-up sweep of the sessions' spill folders (P2-8; @fable-reviewer's M3 and @engine-architect's L3 on
//! d8f524ae0), on the real file system in cargo's per-target temporary folder.

use std::path::{Path, PathBuf};
use std::time::Duration;

use pe_app::net::{SPILL_LOCK, SpillLock, sweep_spills};

fn fresh(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("spill_sweep").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn folder(root: &Path, name: &str) -> PathBuf {
    let d = root.join(name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("spill-0.log"), b"records").unwrap();
    d
}

#[test]
fn the_sweep_removes_old_session_folders_and_keeps_young_live_and_other_ones() {
    let root = fresh("sweep");
    let dead = folder(&root, "4000000001-1700000000000000000");
    let other = folder(&root, "not-a-session-folder");
    let file = root.join("5-6");
    std::fs::write(&file, b"a file, not a folder").unwrap();
    // A live session: its lock is held.
    let live = folder(&root, &format!("{}-1700000000000000001", std::process::id()));
    let lock = SpillLock::take(&live).unwrap();
    assert!(live.join(SPILL_LOCK).exists());

    // Young: a day's age keeps everything.
    sweep_spills(&root, Duration::from_secs(24 * 3600));
    assert!(dead.exists() && other.exists() && file.exists() && live.exists());

    // Old: the dead session's folder goes; the live one, other names and files stay.
    std::thread::sleep(Duration::from_millis(20));
    sweep_spills(&root, Duration::ZERO);
    assert!(!dead.exists(), "the dead session's folder");
    assert!(other.exists() && file.exists());
    assert!(live.join("spill-0.log").exists(), "the live session's folder was swept");

    // A crash's lock: the file is there but nobody holds it (the OS released it with the process).
    let crashed = folder(&root, "4000000002-1700000000000000002");
    std::fs::write(crashed.join(SPILL_LOCK), b"").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    sweep_spills(&root, Duration::ZERO);
    assert!(!crashed.exists(), "a crashed session's folder");
    assert!(live.exists());

    // Once the session ends, its lock goes with it, and its folder is swept next time.
    drop(lock);
    assert!(!live.join(SPILL_LOCK).exists());
    sweep_spills(&root, Duration::ZERO);
    assert!(!live.exists());
}
