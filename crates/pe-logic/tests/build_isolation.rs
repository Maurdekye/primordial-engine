//! The build service's isolation from the machine it runs on (logic.md 6.2b). Under the build-asymmetry ruling, a build that one member passes and another fails splits the session, so a module must depend
//! only on its archive and the build identity. Each test is a probe of `scripts/iter_bench_build_asym.py` or
//! `iter_bench_toolchain_min.py` made permanent (@fable-reviewer).

use pe_logic::build::{
    BuildError, Toolchain, build, build_archive, build_reporting, check_dep_info, check_reads, engine_sdk, pack,
    toolchain_env,
};
use std::path::{Path, PathBuf};

fn tc() -> Toolchain {
    Toolchain::current().unwrap_or_else(|e| panic!("{e}"))
}

fn lamp_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/lamp")
}

fn scratch(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join("isolation").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}

/// The lamp, with its glow's intensity raised by the length of `PE_ISOLATION_PROBE` as rustc saw it when it compiled
/// the script: the module's bytes then show whether a variable reached the compiler.
fn leaky_lamp(root: &Path) -> PathBuf {
    let dir = root.join("leaky");
    copy_tree(&lamp_dir(), &dir);
    let lib = dir.join("src/lib.rs");
    let src = std::fs::read_to_string(&lib).unwrap();
    assert_eq!(src.matches("intensity: 1.0 }").count(), 1);
    let src = src.replace("intensity: 1.0 }", "intensity: 1.0 + PROBE }")
        + "\nconst PROBE: f32 = match option_env!(\"PE_ISOLATION_PROBE\") {\n    Some(s) => s.len() as f32,\n    None => 0.0,\n};\n";
    std::fs::write(&lib, src).unwrap();
    dir
}

/// One test, since it changes the process's environment and working folder, which other tests would share. It
/// drives the raw compile, [`build`], on the lamp's unpacked folder with this source put in it: [`build_archive`] refuses
/// the script outright for asking for a variable, and the cleared environment must hold without that check too.
#[test]
fn nothing_of_the_engines_environment_or_working_folder_reaches_the_module() {
    let root = scratch("leak");
    let leaky = leaky_lamp(&root);
    let archive = pack(&leaky).unwrap_or_else(|e| panic!("{e}"));
    let (unpacked, target) = (root.join("w"), root.join("t-archive"));
    let refused = build_archive(&tc(), &archive, &engine_sdk(), &unpacked, &target);
    assert!(matches!(refused, Err(BuildError::NotAllowed(_))), "{refused:?}");
    let clean = pack(&lamp_dir()).unwrap();
    build_archive(&tc(), &clean, &engine_sdk(), &unpacked, &target).unwrap_or_else(|e| panic!("{e}"));
    let crate_dir = unpacked.join("script");
    std::fs::copy(leaky.join("src/lib.rs"), crate_dir.join("src/lib.rs")).unwrap();
    let build = |tag: &str| {
        build(&tc(), &crate_dir, &engine_sdk(), &root.join(format!("t-{tag}"))).unwrap_or_else(|e| panic!("{tag}: {e}"))
    };
    let plain = build("plain");

    // A variable of the engine's process [V iter_bench_build_asym.py case b: it changed the hash].
    // SAFETY: no thread of this test binary reads the environment outside std (whose reads take its lock): the other
    // tests only call `var_os` and spawn rustc, both through std (@shader-reviewer's nit on v7-r1).
    unsafe { std::env::set_var("PE_ISOLATION_PROBE", "from-the-engine") };
    let with_var = build("var");
    unsafe { std::env::remove_var("PE_ISOLATION_PROBE") };
    assert!(with_var == plain, "a variable of the engine's environment reached the module");

    // A cargo configuration with `[env]` [V case c] and a rust-toolchain file naming another channel, in the
    // engine's working folder, and the same configuration above the script's.
    let cwd = root.join("engine-cwd");
    let config = "[env]\nPE_ISOLATION_PROBE = \"from-a-config\"\n";
    for dir in [&cwd, &root] {
        std::fs::create_dir_all(dir.join(".cargo")).unwrap();
        std::fs::write(dir.join(".cargo/config.toml"), config).unwrap();
    }
    std::fs::write(cwd.join("rust-toolchain.toml"), "[toolchain]\nchannel = \"nightly\"\n").unwrap();
    let old = std::env::current_dir().unwrap();
    std::env::set_current_dir(&cwd).unwrap();
    let from_cwd = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build("cwd")));
    std::env::set_current_dir(old).unwrap();
    assert!(from_cwd.unwrap() == plain, "a folder around the build reached the module");
}

#[test]
fn a_rustup_proxy_folder_is_not_a_toolchain() {
    let exe = |n: &str| format!("{n}{}", std::env::consts::EXE_SUFFIX);
    let dir = scratch("proxy");
    for n in ["rustc", "rustup"] {
        std::fs::write(dir.join(exe(n)), b"").unwrap();
    }
    assert!(matches!(Toolchain::in_bin(&dir), Err(BuildError::Toolchain(_))));
    std::fs::remove_file(dir.join(exe("rustup"))).unwrap();
    let tc = Toolchain::in_bin(&dir).unwrap_or_else(|e| panic!("{e}"));
    assert!(tc.rustc.is_absolute());
    assert_eq!(tc.rustc, std::path::absolute(&dir).unwrap().join(exe("rustc")));
    // The toolchain this test runs under is a real one, by absolute path, not rustup's proxy folder.
    let current = tc_current_folder();
    assert!(!current.join(exe("rustup")).exists(), "{}", current.display());
}

fn tc_current_folder() -> PathBuf {
    tc().rustc.parent().unwrap().to_path_buf()
}

/// The lamp plus `extra` appended to its `src/lib.rs`, packed: one archive per way of reading outside it.
fn lamp_plus(root: &Path, tag: &str, extra: &str) -> Vec<u8> {
    let dir = root.join(tag);
    copy_tree(&lamp_dir(), &dir);
    let lib = dir.join("src/lib.rs");
    let src = std::fs::read_to_string(&lib).unwrap() + extra;
    std::fs::write(&lib, src).unwrap();
    pack(&dir).unwrap_or_else(|e| panic!("{tag}: {e}"))
}

#[test]
fn a_script_that_reads_outside_its_archive_is_refused_on_every_machine_alike() {
    let root = scratch("reads");
    let outside = root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("far.rs"), "pub fn f() -> u32 { 7 }\n").unwrap();
    std::fs::write(outside.join("data.bin"), b"X").unwrap();
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let cases = [
        (
            "option_env",
            "\npub const P: usize = match option_env!(\"PE_UNSET_FOR_SURE\") { Some(s) => s.len(), None => 0 };\n"
                .to_string(),
        ),
        // One the service sets for every compile.
        ("env", "\npub const D: &str = env!(\"TMPDIR\");\n".to_string()),
        ("include_bytes", format!("\npub static B: &[u8] = include_bytes!(\"{}\");\n", fwd(&outside.join("data.bin")))),
        ("path_module", format!("\n#[path = \"{}\"]\nmod far;\n", fwd(&outside.join("far.rs")))),
    ];
    let clean = pack(&lamp_dir()).unwrap();
    for (tag, extra) in cases {
        let (work, target) = (root.join(format!("w-{tag}")), root.join(format!("t-{tag}")));
        // The source check refuses it before a compiler starts...
        match build_archive(&tc(), &lamp_plus(&root, tag, &extra), &engine_sdk(), &work, &target) {
            Err(BuildError::NotAllowed(e)) => eprintln!("{tag}: refused: {e}"),
            other => panic!("{tag}: {other:?}"),
        }
        // ... and the second line, the dep-info check, still would after one: the raw compile of the same script.
        build_archive(&tc(), &clean, &engine_sdk(), &work, &target).unwrap_or_else(|e| panic!("{tag}: {e}"));
        let script = work.join("script");
        let lib = script.join("src/lib.rs");
        let src = std::fs::read_to_string(&lib).unwrap() + &extra;
        std::fs::write(&lib, src).unwrap();
        let built = build_reporting(&tc(), &script, &engine_sdk(), &target).unwrap_or_else(|e| panic!("{tag}: {e}"));
        match check_reads(&script, &built.dep_info) {
            Err(BuildError::Refused(e)) => eprintln!("{tag}: refused after the build: {e}"),
            other => panic!("{tag}: {other:?}"),
        }
    }
    // Reading a file inside src is allowed.
    let dir = root.join("inside");
    copy_tree(&lamp_dir(), &dir);
    std::fs::write(dir.join("src/table.rs"), "[1u8, 2, 3]").unwrap();
    let lib = dir.join("src/lib.rs");
    let src = std::fs::read_to_string(&lib).unwrap() + "\npub static T: [u8; 3] = include!(\"table.rs\");\n";
    std::fs::write(&lib, src).unwrap();
    let archive = pack(&dir).unwrap();
    build_archive(&tc(), &archive, &engine_sdk(), &root.join("w-inside"), &root.join("t-inside"))
        .unwrap_or_else(|e| panic!("inside: {e}"));
}

/// The parser on hand-written dep-info, so it runs on Windows too (@shader-reviewer's Medium on v8-r1): a newline in
/// a file name, which Linux and macOS allow, splits a rule over lines; and a path through `src/..` that does not
/// resolve must not read as inside `src`.
#[test]
fn the_dep_info_check_parses_strictly_and_refuses_what_does_not_resolve() {
    let root = scratch("dep-info");
    let krate = root.join("crate");
    std::fs::create_dir_all(krate.join("src")).unwrap();
    std::fs::write(krate.join("src/lib.rs"), "").unwrap();
    std::fs::write(krate.join("src/a b.rs"), "").unwrap();
    // As the service compares them: canonical, without Windows' `\\?\` prefix.
    let src = std::fs::canonicalize(krate.join("src")).unwrap().to_string_lossy().into_owned();
    let allowed = [PathBuf::from(src.strip_prefix(r"\\?\").unwrap_or(&src))];
    let ok = |t: &str| check_dep_info(t, &krate, &allowed);
    // What rustc writes: two target rules, then one rule per file read; a space is escaped.
    let normal = "/t/deps/script.d: src/lib.rs src/a\\ b.rs\n\n/t/deps/script.wasm: src/lib.rs src/a\\ b.rs\n\nsrc/lib.rs:\nsrc/a\\ b.rs:\n";
    ok(normal).unwrap_or_else(|e| panic!("{e}"));
    // A name with a newline, `/tmp/e<LF>src/lib.rs`, split over two lines: the fragment is refused.
    let split = "/t/deps/script.d: src/lib.rs /tmp/e\nsrc/lib.rs\n\nsrc/lib.rs:\n/tmp/e\nsrc/lib.rs:\n";
    assert!(matches!(ok(split), Err(BuildError::Refused(e)) if e.contains("unexpected line")));
    // A path through src/.. that does not resolve is refused, though it starts with src component-wise.
    let missing = "/t/deps/script.d: src/../../evil.rs\n\nsrc/lib.rs:\nsrc/../../evil.rs:\n";
    assert!(matches!(ok(missing), Err(BuildError::Refused(e)) if e.contains("does not resolve")));
    // An existing file outside src, and an env-dep, are refused.
    std::fs::write(root.join("outside.rs"), "").unwrap();
    let outside = format!("{}:\n", root.join("outside.rs").display());
    assert!(matches!(ok(&outside), Err(BuildError::Refused(e)) if e.contains("outside")));
    assert!(
        matches!(ok("# env-dep:HOME=/home/x\n"), Err(BuildError::Refused(e)) if e.contains("HOME") && !e.contains("/home/x"))
    );
}

#[test]
fn only_macos_gets_the_toolchain_s_library_folder_and_it_holds_llvm() {
    // rust-lld loads @rpath/libLLVM.dylib, which its rpath doesn't reach once the environment is cleared
    // (tier 2 run 44201283393, macos-arm64). Every wasm-building test on macOS is the end-to-end check.
    let tc = tc();
    let env = toolchain_env(&tc);
    if cfg!(target_os = "macos") {
        let (name, value) = env.expect("macOS sets the loader's fallback path");
        assert_eq!(name, "DYLD_FALLBACK_LIBRARY_PATH");
        let value = value.to_string_lossy().into_owned();
        // The toolchain's lib first, then dyld's defaults (without $HOME/lib: HOME is cleared).
        let (first, rest) = value.split_once(':').expect("a list");
        assert_eq!(rest, "/usr/local/lib:/lib:/usr/lib");
        let lib = PathBuf::from(first);
        assert_eq!(lib, tc.rustc.parent().unwrap().parent().unwrap().join("lib"));
        let llvm = std::fs::read_dir(&lib)
            .unwrap_or_else(|e| panic!("{}: {e}", lib.display()))
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("libLLVM"));
        assert!(llvm, "no libLLVM in {}", lib.display());
    } else {
        assert_eq!(env, None);
    }
}

/// pe-sdk is compiled once for a target folder and used by every script after it. One script can't change the next one's
/// build: whatever it leaves, the same archive gives the same module as before, and as in a folder nothing was built in.
#[test]
fn one_scripts_build_leaves_nothing_the_next_one_reads() {
    let root = scratch("in-a-row");
    let lamp = pack(&lamp_dir()).unwrap();
    // Its glow twice as strong.
    let twice = root.join("twice");
    copy_tree(&lamp_dir(), &twice);
    let src = std::fs::read_to_string(twice.join("src/lib.rs")).unwrap();
    assert_eq!(src.matches("intensity: 1.0 }").count(), 1);
    std::fs::write(twice.join("src/lib.rs"), src.replace("intensity: 1.0 }", "intensity: 2.0 }")).unwrap();
    let build = |archive: &[u8], target: &str| {
        build_archive(&tc(), archive, &engine_sdk(), &root.join("w"), &root.join(target))
    };
    let first = build(&lamp, "t").unwrap_or_else(|e| panic!("{e}"));
    assert!(build(&pack(&twice).unwrap(), "t").unwrap_or_else(|e| panic!("{e}")) != first, "another script");
    let broken = lamp_plus(&root, "broken", "\npub fn f() -> u32 { no_such_name }\n");
    assert!(matches!(build(&broken, "t"), Err(BuildError::Rustc { .. })));
    assert!(build(&lamp, "t").unwrap_or_else(|e| panic!("{e}")) == first, "after two other scripts");
    assert!(build(&lamp, "fresh").unwrap_or_else(|e| panic!("{e}")) == first, "in a fresh folder");
}

/// A power cut can leave pe-sdk's library in its place with nothing in it, or with zeros. rustc would then find an error at
/// the first line of every script. It is made again, and the script comes out as before.
#[test]
fn a_damaged_pe_sdk_is_made_again_and_not_the_scripts_fault() {
    let root = scratch("damaged-sdk");
    let lamp = pack(&lamp_dir()).unwrap();
    let target = root.join("t");
    let build =
        || build_archive(&tc(), &lamp, &engine_sdk(), &root.join("w"), &target).unwrap_or_else(|e| panic!("{e}"));
    let first = build();
    let named = |d: &std::fs::DirEntry| d.file_name().to_string_lossy().starts_with("pe-sdk-");
    let sdk = std::fs::read_dir(&target).unwrap().flatten().find(named).unwrap().path();
    let library = sdk.join("libpe_sdk.rlib");
    let whole = std::fs::read(&library).unwrap();
    for (what, bytes) in
        [("zeros", vec![0; whole.len()]), ("nothing", Vec::new()), ("half", whole[..whole.len() / 2].to_vec())]
    {
        std::fs::write(&library, bytes).unwrap();
        assert!(build() == first, "{what}");
        assert!(std::fs::read(&library).unwrap() == whole, "{what}: it is whole again");
    }
    std::fs::remove_file(&library).unwrap();
    assert!(build() == first, "without it");
    // The hash beside it is as easily lost.
    std::fs::write(sdk.join("hash"), [0; 32]).unwrap();
    assert!(build() == first, "with another hash");
}

/// Two builds at once in one target folder, both the first there: each makes pe-sdk's library, one stays, and both scripts
/// come out as they do alone.
#[test]
fn builds_at_once_in_one_folder_dont_meet() {
    let root = scratch("at-once");
    let lamp = pack(&lamp_dir()).unwrap();
    let build = |n: u32, target: &str| {
        build_archive(&tc(), &lamp, &engine_sdk(), &root.join(format!("w{n}")), &root.join(target))
            .unwrap_or_else(|e| panic!("{n}: {e}"))
    };
    let alone = build(0, "alone");
    std::thread::scope(|s| {
        let both = [1, 2].map(|n| s.spawn(move || build(n, "shared")));
        for b in both {
            assert!(b.join().unwrap() == alone);
        }
    });
    let left: Vec<_> = std::fs::read_dir(root.join("shared")).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.iter().all(|n| n == "last" || n.to_string_lossy().starts_with("pe-sdk-")), "{left:?}");
}
