//! `pe-shader-read` in its real sandbox, with texts that would take the game down with them.
//!
//! It can open no file there, a library neither, so it has to be linked statically: on Linux altogether, with musl, on
//! Windows with the C library, which isn't among those Windows always has loaded. The tests build it as the kits do
//! (scripts/friend-kit). Linux needs `rustup target add x86_64-unknown-linux-musl` for it. Elsewhere there is no sandbox yet.
#![cfg(any(windows, target_os = "linux"))]

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use pe_shader::apart::{Failed, read, read_within};

const LEAST: &str = "fn surface(p: Pixel) -> Surface { return surface_default(p); }\n";

/// The program as the kits have it. PE_SHADER_READ says where a kit's own one is, or one built elsewhere (for WSL).
fn program() -> &'static PathBuf {
    static AT: OnceLock<PathBuf> = OnceLock::new();
    AT.get_or_init(|| std::env::var_os("PE_SHADER_READ").map_or_else(built, PathBuf::from))
}

/// A build with the C library within it, which cargo's own build of it for the tests hasn't.
fn built() -> PathBuf {
    let system = if cfg!(windows) { "pc-windows-msvc" } else { "unknown-linux-musl" };
    let target = format!("{}-{system}", std::env::consts::ARCH);
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("static");
    let mut cargo = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo.current_dir(env!("CARGO_MANIFEST_DIR"));
    // Without a target the flag would be for the build scripts and macros too, which can't be linked so.
    cargo.args(["build", "--locked", "-p", "pe-shader", "--bin", "pe-shader-read", "--target", &target]);
    cargo.arg("--target-dir").arg(&folder);
    cargo.env("RUSTFLAGS", "-Ctarget-feature=+crt-static").env_remove("CARGO_ENCODED_RUSTFLAGS");
    let kind = if cfg!(debug_assertions) { "debug" } else { "release" };
    if kind == "release" {
        cargo.arg("--release");
    }
    let done = cargo.output().expect("cargo");
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "no static build (Linux needs `rustup target add {target}`): {said}");
    folder.join(target).join(kind).join(format!("pe-shader-read{}", std::env::consts::EXE_SUFFIX))
}

/// A right text comes back as `finish` makes it, a wrong one with its line, and the largest is done in good time.
#[test]
fn a_text_is_read_apart() {
    let program = program();
    assert_eq!(read(program, LEAST), Ok(pe_shader::finish(LEAST).unwrap()));
    let wrong = format!("{LEAST}fn a() -> f32 {{ return no; }}\n");
    assert_eq!(read(program, &wrong), Err(Failed::Text(pe_shader::finish(&wrong).unwrap_err())));
    let (mut large, mut k) = (LEAST.to_string(), 0);
    while large.len() < 255 << 10 {
        large.push_str(&format!("fn wave_{k}(x: f32) -> f32 {{ return sin(x * {k}.0) + 1.0; }}\n"));
        k += 1;
    }
    let at = Instant::now();
    let done = read(program, &large);
    println!("{} KiB in {:?}", large.len() >> 10, at.elapsed());
    assert!(done == Ok(pe_shader::finish(&large).unwrap()), "the largest: {:?}", done.err());
}

/// Works out 2^28 numbers one by one, until its memory is full.
fn doubled() -> String {
    let arrays: String = (1..=28).map(|k| format!("const A{k} = array(A{0}, A{0});\n", k - 1)).collect();
    format!("const A0 = 1.0;\n{arrays}const B = -A28;\n{LEAST}")
}

/// What naga itself does with a short text: 16 GB of memory for one, 2^28 numbers worked out one by one for the other. The
/// program ends, and the next text is read as ever.
#[test]
fn a_text_that_takes_all_memory_only_ends_the_program() {
    let memory = format!("const X = -array<f32, 4294967295>();\n{LEAST}");
    let (doubled, program) = (doubled(), program());
    for (what, text) in [("at once", memory), ("doubled", doubled)] {
        let at = Instant::now();
        let done = read(program, &text);
        println!("{what}: {done:?} after {:?}", at.elapsed());
        assert!(matches!(done, Err(Failed::Ended(_))), "{what}: {done:?}");
        assert!(at.elapsed() < Duration::from_secs(15), "{what}: {:?}", at.elapsed());
    }
    assert!(read(program, LEAST).is_ok(), "the next one");
}

/// One that takes longer than it may is ended there and then.
#[test]
fn a_text_that_takes_too_long_is_given_up() {
    let program = program();
    // Before it has begun, and at work: by itself that text takes most of a second.
    for (text, longest) in [(LEAST, 0), (&doubled(), 150)] {
        let at = Instant::now();
        let done = read_within(program, text, Duration::from_millis(longest));
        assert!(matches!(&done, Err(Failed::Ended(why)) if why.contains("longer than")), "{longest} ms: {done:?}");
        assert!(at.elapsed() < Duration::from_secs(5), "{longest} ms: {:?}", at.elapsed());
    }
    assert!(read(program, LEAST).is_ok(), "the next one");
}

/// Without the program there is no shader, and that isn't the text's fault.
#[test]
fn without_the_program_nothing_is_read() {
    let nowhere = program().with_file_name("not-there.exe");
    assert!(matches!(read(&nowhere, LEAST), Err(Failed::NotHere(_))));
}
