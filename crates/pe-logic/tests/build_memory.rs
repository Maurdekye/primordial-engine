//! Script builds have a memory limit, and one on what they print (docs/spec/logic.md 6.2a item 5). The tests lower both,
//! so none of them takes much.

use pe_logic::build::{
    AUTHOR_MAX_MEMORY, BuildError, Built, FailReason, Failed, Toolchain, build_archive_reporting, build_for_row,
    confine::{CAP, Limits},
    engine_sdk, hold_limits, pack,
};
use pe_logic::runtime::{Settings, engine};
use std::path::{Path, PathBuf};

/// Room for the lamp's build, about 106 MiB, and far less than the ones below ask for.
const LOW: u64 = 300 << 20;

const LOWERED: Limits = Limits { memory: LOW, output: 64 << 10 };

/// Whether this OS has a limit (macOS has none yet).
const LIMITED: bool = cfg!(any(windows, target_os = "linux"));

fn scratch(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join("memory").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The lamp with `after` appended, packed.
fn lamp_with(root: &Path, after: &str) -> Vec<u8> {
    let dir = root.join("crate");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let lamp = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/lamp/src/lib.rs");
    std::fs::write(dir.join("src/lib.rs"), std::fs::read_to_string(lamp).unwrap() + after).unwrap();
    pack(&dir).unwrap_or_else(|e| panic!("{e}"))
}

fn build(archive: &[u8], root: &Path) -> Result<Built, BuildError> {
    let tc = Toolchain::current().unwrap();
    hold_limits(LOWERED, || {
        build_archive_reporting(&tc, archive, &engine_sdk(), &root.join("w"), &root.join("t"), true)
    })
}

fn failed(archive: &[u8], root: &Path) -> Failed {
    let (tc, s) = (Toolchain::current().unwrap(), Settings::default());
    let (work, target, any) = (root.join("w"), root.join("t"), pe_core::Hash::of("x", b""));
    let e = engine(&s).unwrap();
    hold_limits(LOWERED, || build_for_row(&tc, archive, &engine_sdk(), &work, &target, true, &e, s, any))
        .err()
        .expect("fails")
}

#[test]
fn an_ordinary_script_builds_well_within_the_limit() {
    let root = scratch("ordinary");
    let peak = build(&lamp_with(&root, ""), &root).unwrap_or_else(|e| panic!("{e}")).peak_bytes;
    assert_eq!(peak.is_some(), LIMITED);
    assert!(peak.is_none_or(|p| p > 1 << 20 && p < LOW), "{peak:?}");
    const { assert!(AUTHOR_MAX_MEMORY == CAP / 2 && LOW < AUTHOR_MAX_MEMORY) };
}

/// A script whose build takes ever more memory: the build is ended at the limit, reported as that, and not tried again.
#[test]
fn a_build_past_the_limit_is_ended_and_not_tried_again() {
    if !LIMITED {
        return;
    }
    let root = scratch("past");
    let more = "\nmacro_rules! more { ($($x:ident)*) => { more! { $($x)* $($x)* } } }\nmore! { a b c d }\n";
    let archive = lamp_with(&root, more);
    match build(&archive, &root) {
        Err(e @ BuildError::Cap { cap, peak }) => {
            assert_eq!((cap, e.reason()), (LOW, FailReason::Cap));
            eprintln!("ended at {} MiB: {e}", peak >> 20);
        }
        r => panic!("{r:?}"),
    }
    let f = failed(&archive, &root);
    assert_eq!((f.reason, f.module, f.attempts), (FailReason::Cap, None, 1), "{}", f.detail);
}

/// One request larger than the whole limit: Windows refuses it at the limit; Linux may let the compiler refuse it
/// itself, as an error in the script. It is never this machine's own trouble, which would be tried again.
#[test]
fn one_request_larger_than_the_limit_is_not_tried_again() {
    if !LIMITED {
        return;
    }
    let root = scratch("one");
    let f = failed(&lamp_with(&root, "\npub static MORE: [u8; 1500 << 20] = [1; 1500 << 20];\n"), &root);
    assert_eq!(f.attempts, 1, "{:?}: {}", f.reason, f.detail);
    assert!(f.reason == FailReason::Cap || (cfg!(target_os = "linux") && f.reason == FailReason::Compile), "{f:?}");
}

/// A script the compiler has much to say about: past the limit the build is ended, and not tried again.
#[test]
fn a_build_that_prints_past_its_limit_is_ended_and_not_tried_again() {
    let root = scratch("prints");
    let unused: String = (0..400).map(|k| format!("    let a{k} = {k};\n")).collect();
    let archive = lamp_with(&root, &format!("\npub fn unused() {{\n{unused}}}\n"));
    match build(&archive, &root) {
        Err(e @ BuildError::Output { most }) => assert_eq!((most, e.reason()), (LOWERED.output, FailReason::Cap)),
        r => panic!("{r:?}"),
    }
    let f = failed(&archive, &root);
    assert_eq!((f.reason, f.module, f.attempts), (FailReason::Cap, None, 1), "{}", f.detail);
    // Within every build's own limit it is an ordinary script, with its warnings.
    let tc = Toolchain::current().unwrap();
    let built = build_archive_reporting(&tc, &archive, &engine_sdk(), &root.join("w"), &root.join("t"), true)
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(built.warnings.len() >= 400, "{}", built.warnings.len());
}
