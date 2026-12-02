//! The deferred store (v0.1.3 P2-2, waiting entries on disk) on the real file system, in cargo's per-target temporary
//! folder: hosted CI runs it on Windows and Linux (@fable-reviewer's N1 on 15566ebed: truncating the append-mode writer
//! failed on Windows and marked the store broken).

use std::path::PathBuf;

use bytes::Bytes;
use pe_agree::defer_store::{DeferStore, FsDeferStore};
use pe_agree::store::StdFs;
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Frame, SignedEntry};

fn fresh(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("defer-std-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn entries(n: usize, size: usize) -> Vec<SignedEntry> {
    let keys = TestKeys::new(5, 1);
    let mut b = EntryBuilder::new(&keys, 0);
    (0..n).map(|i| b.next(Class::Input, Frame(i as u64), Bytes::from(vec![3; size]))).collect()
}

fn files(d: &PathBuf) -> Vec<String> {
    std::fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
}

/// Put, take everything, put again, take: the store stays whole and no file is left once nothing waits, with the
/// writer segment emptied twice and segments rolling over in between.
#[test]
fn the_store_empties_and_writes_again_on_the_real_file_system() {
    let d = fresh("empty");
    let es = entries(40, 200);
    let one = es[0].encode().len() as u64;
    let mut s = FsDeferStore::create_with(StdFs, &d, 1 << 20, 8 * one);
    for round in 0..2 {
        let slots: Vec<u64> = es.iter().map(|e| s.put(e).expect("room")).collect();
        assert!(s.bytes() > 0, "round {round}");
        for (slot, e) in slots.iter().zip(&es) {
            assert_eq!(s.take(*slot).map(|x| x.id()), Some(e.id()), "round {round}");
        }
        assert!(!s.broken(), "round {round}: the store broke");
        assert_eq!(s.bytes(), 0, "round {round}");
        assert!(files(&d).is_empty(), "round {round}: files left: {:?}", files(&d));
    }
    drop(s);
    assert!(files(&d).is_empty());
    let _ = std::fs::remove_dir(&d);
}
