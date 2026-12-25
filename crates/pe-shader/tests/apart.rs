//! `pe-shader-read` in its real sandbox, with texts that would take the game down with them.
//!
//! On Linux a program in the sandbox must be statically linked, so build this for `x86_64-unknown-linux-musl`, or with
//! `RUSTFLAGS="-C target-feature=+crt-static"` and a `--target`. Where it runs elsewhere than it was built (WSL), PE_SHADER_READ
//! says where the program is. Windows starts a copy, whose permissions the sandbox may change, with the library beside it that a
//! build for a kit has within it.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use pe_shader::apart::{Failed, read, read_within};

const LEAST: &str = "fn surface(p: Pixel) -> Surface { return surface_default(p); }\n";

fn program() -> &'static PathBuf {
    static AT: OnceLock<PathBuf> = OnceLock::new();
    AT.get_or_init(|| {
        let built = std::env::var_os("PE_SHADER_READ").unwrap_or_else(|| env!("CARGO_BIN_EXE_pe-shader-read").into());
        let built = PathBuf::from(built);
        if cfg!(not(windows)) {
            return built;
        }
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("apart-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let system = PathBuf::from(std::env::var_os("SystemRoot").expect("a folder")).join("System32");
        let dll = folder.join("vcruntime140.dll");
        std::fs::copy(system.join("vcruntime140.dll"), &dll).expect("a copy");
        // To Everyone, and to every less privileged container.
        let mut icacls = std::process::Command::new("icacls");
        icacls.arg(&dll).args(["/grant", "*S-1-1-0:RX", "*S-1-15-2-2:RX"]);
        assert!(icacls.output().expect("icacls").status.success(), "the library can't be opened to the program");
        let copy = folder.join("pe-shader-read.exe");
        std::fs::copy(&built, &copy).expect("a copy");
        copy
    })
}

/// A right text comes back as `finish` makes it, a wrong one with its line, and the largest is done in good time.
#[test]
fn a_text_is_read_apart() {
    assert_eq!(read(program(), LEAST), Ok(pe_shader::finish(LEAST).unwrap()));
    let wrong = format!("{LEAST}fn a() -> f32 {{ return no; }}\n");
    assert_eq!(read(program(), &wrong), Err(Failed::Text(pe_shader::finish(&wrong).unwrap_err())));
    let (mut large, mut k) = (LEAST.to_string(), 0);
    while large.len() < 255 << 10 {
        large.push_str(&format!("fn wave_{k}(x: f32) -> f32 {{ return sin(x * {k}.0) + 1.0; }}\n"));
        k += 1;
    }
    let at = Instant::now();
    let done = read(program(), &large);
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
    let doubled = doubled();
    for (what, text) in [("at once", memory), ("doubled", doubled)] {
        let at = Instant::now();
        let done = read(program(), &text);
        println!("{what}: {done:?} after {:?}", at.elapsed());
        assert!(matches!(done, Err(Failed::Ended(_))), "{what}: {done:?}");
        assert!(at.elapsed() < Duration::from_secs(15), "{what}: {:?}", at.elapsed());
    }
    assert!(read(program(), LEAST).is_ok(), "the next one");
}

/// One that takes longer than it may is ended there and then.
#[test]
fn a_text_that_takes_too_long_is_given_up() {
    // Before it has begun, and at work: by itself that text takes most of a second.
    for (text, longest) in [(LEAST, 0), (&doubled(), 150)] {
        let at = Instant::now();
        let done = read_within(program(), text, Duration::from_millis(longest));
        assert!(matches!(&done, Err(Failed::Ended(why)) if why.contains("longer than")), "{longest} ms: {done:?}");
        assert!(at.elapsed() < Duration::from_secs(5), "{longest} ms: {:?}", at.elapsed());
    }
    assert!(read(program(), LEAST).is_ok(), "the next one");
}

/// Without the program there is no shader, and that isn't the text's fault.
#[test]
fn without_the_program_nothing_is_read() {
    let nowhere = program().with_file_name("not-there.exe");
    assert!(matches!(read(&nowhere, LEAST), Err(Failed::NotHere(_))));
}
