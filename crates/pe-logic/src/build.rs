//! The build service, v0 (docs/spec/logic.md 4.2): compile one script crate to wasm32 with flags the service fixes.
//!
//! - **The service runs rustc itself, without cargo:** once for pe-sdk ([`built_sdk`]) and once for each script. No text of a
//!   script's author is read by anything but rustc and its linker, and nothing one build leaves is read by the next.
//! - Every setting that decides the module's bytes is written out ([`COMPILE`], [`CODEGEN`]): the user's `rel-fast` profile
//!   (opt-level 3, no LTO, 16 codegen units, `panic = "abort"`, no debug information, symbols stripped), **not
//!   incremental**: a warm cache and a clean build are not promised the same bytes, and fuel follows the bytes. Every
//!   machine's build is the canonical one, the author's included, since its hash is the one the others compare (6.2 step 3);
//! - `-F unsafe_code` on the script crate only (its dependency pe-sdk keeps its own `unsafe`), 4.1;
//! - a 64 KiB stack (`-zstack-size=65536`), and `--remap-path-prefix` for the script's folder, pe-sdk's and the target
//!   directory, so the bytes do not depend on where the machine keeps them (pe-sdk's panic locations survive `strip`);
//! - a crate with a `Cargo.toml` of its own is checked against 4.1 by a strict allowlist ([`check_manifest`]): no build
//!   script, no dependency but pe-sdk, no profile, patch or target sections; and its pe-sdk must be the engine's, the
//!   folder the caller names;
//! - its own target directory, given by the caller (one per world);
//! - **isolated from the machine** (logic.md 6.2b, under the build-asymmetry ruling: a build one
//!   member passes and another fails splits the session): the pinned toolchain's own rustc by absolute path
//!   ([`Toolchain`]), never a rustup proxy, which picks the compiler from a `rust-toolchain` file around the working folder;
//!   a cleared environment with a short fixed list ([`KEEP_ENV`]); and the crate itself as the working folder. After the
//!   build [`build_archive`], the path every module takes (4.2), refuses a module whose compile read a file outside its
//!   archive, or any environment variable ([`check_reads`], from rustc's dep-info).
//!
//! [`build_for_row`] is what a voter attests with: the archive built, metered and compared with the row's
//! `author_module`, retried as 6.2b says before a failure is reported, with [`FailReason`] for `BuildFailed`.
//!
//! A compile error comes back as [`BuildError::Rustc`]: the text, and rustc's diagnostics parsed from its JSON
//! output ([`RustcMessage`]), with the script's files named relative to its crate (`src/lib.rs`, the path in the
//! archive) and pe-sdk's remapped (`/pe-sdk/...`), for pe-api's `code_check` and for [`BuildError::reason`].
//!
//! A build's processes share one memory budget ([`confine::CAP`]), may print only so much, run below normal priority, and
//! end with the engine ([`confine`], 6.2a item 5).
//!
//! Not yet in v0: the pinned toolchain's hash and fetching it (D75), and one build at a time per machine.

use std::path::{Path, PathBuf};
use std::process::Command;

pub mod confine;

#[derive(Debug)]
pub enum BuildError {
    /// The compiler could not be started, or was stopped.
    Spawn(String),
    /// The compiler refused the script. `text` is what a console shows: rustc's short rendering of each diagnostic,
    /// and whatever else it printed. `diagnostics` are rustc's messages, parsed from its JSON, in the order rustc gave
    /// them; empty when it printed none (it was killed). `crate_dir` is the folder rustc ran in: a relative path in a message (`couldn't read
    /// `src\table.rs``) is relative to it, not to the engine's working folder (@shader-reviewer on v11-r1).
    Rustc { text: String, diagnostics: Vec<RustcMessage>, crate_dir: PathBuf },
    /// The build went past its memory budget of `cap` bytes ([`confine`]) and was ended; `peak` is the most it was seen
    /// to use, or on Windows to ask for.
    Cap { cap: u64, peak: u64 },
    /// The build printed more than `most` bytes ([`confine::Limits::output`]) and was ended.
    Output { most: usize },
    /// The build succeeded but its module was not where expected.
    NoModule(PathBuf),
    /// The script's manifest has no `[package] name`.
    NoName,
    /// The script crate breaks a rule of 4.1: the line, and why.
    Manifest(String),
    /// The script's source uses something scripts may not ([`crate::own_files`]): what, and where. Decided from the
    /// source before a compiler starts, the same on every machine.
    NotAllowed(crate::own_files::NotAllowed),
    /// The module it compiled to is over a limit of logic.md 4.4, or keeps something in the size of its memory
    /// ([`check_module`]): what, and what to do. Decided from the module's bytes, the same on every machine.
    TooBig(String),
    /// The source archive is not canonical, or a crate holds a file under `src` it cannot carry (4.1a).
    Source(pe_world::script::SourceError),
    /// A file of the crate or of the work folder could not be read or written.
    Io(String),
    /// The toolchain is not one the service runs: not found, or a rustup proxy (logic.md 6.2b).
    Toolchain(String),
    /// The compile read something outside the archive and pe-sdk: a file, or an environment variable (6.2b's
    /// dep-info check). `BuildFailed`'s reason `Refused`, the same on every machine. The text is for this machine's
    /// console and log only, never for an entry or anything replicated: it can name a local path (6.2a item 2;
    /// @shader-reviewer on v8-r1).
    Refused(String),
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BuildError::Spawn(e) => write!(f, "could not run the compiler: {e}"),
            BuildError::Rustc { text, .. } => write!(f, "the script did not compile:\n{text}"),
            BuildError::Cap { cap, .. } => {
                write!(f, "the script needs more than {} MiB of memory to build, the most a script may take", cap >> 20)
            }
            BuildError::Output { most } => {
                write!(f, "the compiler has more than {} MiB to say about the script, the most a build may", most >> 20)
            }
            BuildError::NoModule(p) => write!(f, "no module at {}", p.display()),
            BuildError::NoName => f.write_str("the script's Cargo.toml has no package name"),
            BuildError::Manifest(e) => write!(f, "the script's crate is refused (logic.md 4.1): {e}"),
            BuildError::Source(e) => write!(f, "the script's source is refused (logic.md 4.1a): {e}"),
            BuildError::NotAllowed(e) => write!(f, "the script is refused (logic.md 6.2b): {e}"),
            BuildError::TooBig(e) => f.write_str(e),
            BuildError::Io(e) => write!(f, "the build service's files: {e}"),
            BuildError::Toolchain(e) => write!(f, "the build service's toolchain (logic.md 6.2b): {e}"),
            BuildError::Refused(e) => write!(f, "the script reads outside its source (logic.md 6.2b): {e}"),
        }
    }
}

/// One of rustc's diagnostics (its JSON `message`), as `code_check` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RustcMessage {
    /// `error`, `warning`, `note`, `help`, `failure-note` or `error: internal compiler error`.
    pub level: String,
    /// The error or lint code, `E0425` or `unused_variables`, when rustc gives one.
    pub code: Option<String>,
    pub message: String,
    /// The primary spans: where the diagnostic points. Empty for a message about no place in the source.
    pub spans: Vec<RustcSpan>,
}

/// A place in a script's source. `file` is as rustc names it after the service's remaps: crate-relative for the
/// script, `src/lib.rs`, the path in its archive (rustc is given a relative name, which no prefix remap touches;
/// the per-file remap gives it `/` separators on Windows); `/pe-sdk/...` for pe-sdk; never this machine's folder.
/// `line` and `column` count from 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RustcSpan {
    pub file: String,
    pub line: u32,
    pub column: u32,
}

/// Splits what rustc prints with `--error-format=json --json=diagnostic-short` (one JSON object per line on stderr) into its
/// diagnostics and their short renderings. A line that isn't JSON, such as a panic of the compiler's, stays in the text as
/// it is; other JSON is skipped.
pub fn parse_rustc_json(stderr: &str) -> (Vec<RustcMessage>, String) {
    let mut out = Vec::new();
    let mut text = String::new();
    for line in stderr.lines() {
        let Ok(m) = serde_json::from_str::<serde_json::Value>(line) else {
            text.push_str(line);
            text.push('\n');
            continue;
        };
        if m.get("$message_type").and_then(|t| t.as_str()) != Some("diagnostic") {
            continue;
        }
        let s = |k: &str| m.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_owned();
        let spans: Vec<RustcSpan> = m
            .get("spans")
            .and_then(|x| x.as_array())
            .into_iter()
            .flatten()
            .filter(|sp| sp.get("is_primary").and_then(|p| p.as_bool()) == Some(true))
            .map(|sp| RustcSpan {
                file: sp.get("file_name").and_then(|x| x.as_str()).unwrap_or_default().to_owned(),
                line: sp.get("line_start").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
                column: sp.get("column_start").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
            })
            .collect();
        let code = m.get("code").and_then(|c| c.get("code")).and_then(|c| c.as_str()).map(str::to_owned);
        let notes = if spans.is_empty() && s("level") == "error" { tool_notes(&m) } else { String::new() };
        for part in [s("rendered"), notes] {
            text.push_str(&part);
            if !part.is_empty() && !part.ends_with('\n') {
                text.push('\n');
            }
        }
        out.push(RustcMessage { level: s("level"), code, message: s("message"), spans });
    }
    (out, text)
}

/// The notes of an error without a place in the source, which the short rendering leaves out: for a failed
/// link, the linker's own words (`rust-lld: error: ...`), without the note that lists its arguments (long, and full of
/// this machine's paths) or the one saying some were omitted. Without them a crashed linker shows only
/// "linking with `rust-lld` failed: signal: 6" (@provenance-eng, tier 2's macOS run).
fn tool_notes(m: &serde_json::Value) -> String {
    let mut out = String::new();
    for c in m.get("children").and_then(|x| x.as_array()).into_iter().flatten() {
        let level = c.get("level").and_then(|x| x.as_str()).unwrap_or_default();
        let msg = c.get("message").and_then(|x| x.as_str()).unwrap_or_default().trim();
        if msg.is_empty() || msg.starts_with('"') || msg.starts_with("some arguments are omitted") {
            continue;
        }
        out.push_str(&format!("  = {level}: {}\n", msg.lines().collect::<Vec<_>>().join("\n          ")));
    }
    out
}

/// A module the service built, and rustc's warnings about the script crate's own source, for the author (pe-api's
/// `Built.warnings`, @api-eng), without rustc's summary line (`1 warning emitted`), which points at no place.
#[derive(Debug)]
pub struct Built {
    pub wasm: Vec<u8>,
    pub warnings: Vec<RustcMessage>,
    /// rustc's dep-info of the script: every file and variable its compile asked for ([`check_reads`]).
    pub dep_info: String,
    /// The most memory the processes of the script's compile used together, where it is measured ([`confine`]).
    pub peak_bytes: Option<u64>,
}

impl std::error::Error for BuildError {}

/// The pinned toolchain the service runs, by absolute path (logic.md 6.2b): its own `rustc`. Never a
/// rustup proxy: a proxy picks the compiler from a `rust-toolchain` file in or above the working folder, or from
/// `RUSTUP_TOOLCHAIN`, so the same command can build with another compiler and give other bytes, without an error
/// [V `scripts/iter_bench_toolchain_min.py`: through the proxy outside the repo, nightly 1.94 and other hashes].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolchain {
    pub rustc: PathBuf,
}

impl Toolchain {
    /// The toolchain whose executables are in `bin` (D75's installed copy, or a rustup toolchain's own `bin`).
    /// Refuses a folder holding `rustup`, which is where rustup's proxies live.
    pub fn in_bin(bin: &Path) -> Result<Toolchain, BuildError> {
        let bin = std::path::absolute(bin).map_err(|e| BuildError::Toolchain(e.to_string()))?;
        let exe = |n: &str| bin.join(format!("{n}{}", std::env::consts::EXE_SUFFIX));
        if exe("rustup").exists() {
            return Err(BuildError::Toolchain(format!("{} holds rustup's proxies, not a toolchain", bin.display())));
        }
        let tc = Toolchain { rustc: exe("rustc") };
        if !tc.rustc.is_file() {
            return Err(BuildError::Toolchain(format!("no {}", tc.rustc.display())));
        }
        Ok(tc)
    }

    /// The toolchain of the cargo that runs this process: `CARGO`, which cargo sets to its own executable, the
    /// toolchain's real one even when cargo was started through a rustup proxy. For tests and the dev engine,
    /// until D75 installs the pinned toolchain.
    pub fn current() -> Result<Toolchain, BuildError> {
        let cargo = std::env::var_os("CARGO").ok_or(BuildError::Toolchain("CARGO is not set".into()))?;
        let bin = Path::new(&cargo).parent().ok_or(BuildError::Toolchain("CARGO has no folder".into()))?;
        Toolchain::in_bin(bin)
    }
}

/// The only variables of the engine's environment the build's child keeps (logic.md 6.2b): the OS's own, which
/// processes need to start and to make temporary files. Everything else, `RUSTFLAGS`, `RUSTUP_TOOLCHAIN`,
/// `CARGO_*`, wrappers and anything a script could read with `option_env!`, is cleared [V `iter_bench_build_asym.py`:
/// one inherited variable changed the module's hash].
pub const KEEP_ENV: &[&str] = &["SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "TEMP", "TMP", "TMPDIR"];

/// The one variable the service sets for the toolchain itself rather than keeping it: on macOS, the dynamic loader's
/// fallback search path: the toolchain's own `lib` folder, then dyld's default list. rust-lld (in
/// `lib/rustlib/<host>/bin`) links `@rpath/libLLVM.dylib`, and its own rpath reaches only `lib/rustlib/<host>/lib`;
/// rustup's proxy sets this variable for the programs it starts, and the service, which runs the toolchain directly
/// with a cleared environment, has to set it itself. Without it dyld aborts rust-lld before it links anything [V tier 2
/// run 44201283393, macos-arm64: `dyld: Library not loaded: @rpath/libLLVM.dylib`, `signal: 6 (SIGABRT)`;
/// @provenance-eng]. Setting the variable replaces dyld's default fallback list, so the defaults follow
/// the toolchain's folder, as rustup does [I, from rustup's source as remembered], except `$HOME/lib`, since `HOME` is
/// cleared (@engine-architect's Low).
///
/// It is not part of the build identity B ([`build_identity`]): it holds this machine's path, and it only decides
/// where the linker's own library loads from, not what the linker writes. A script can't read it either: an
/// `option_env!` is an `# env-dep:` line, which [`check_dep_info`] refuses. On every other OS it returns `None`.
pub fn toolchain_env(tc: &Toolchain) -> Option<(&'static str, std::ffi::OsString)> {
    if cfg!(target_os = "macos") {
        let mut v = tc.rustc.parent()?.parent()?.join("lib").into_os_string();
        v.push(":/usr/local/lib:/lib:/usr/lib");
        Some(("DYLD_FALLBACK_LIBRARY_PATH", v))
    } else {
        None
    }
}

/// `cmd` with the environment cleared to [`KEEP_ENV`] and [`toolchain_env`]: every program of the toolchain the
/// service starts gets exactly this.
fn cleared_env<'a>(cmd: &'a mut Command, tc: &Toolchain) -> &'a mut Command {
    cmd.env_clear();
    for k in KEEP_ENV {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    if let Some((k, v)) = toolchain_env(tc) {
        cmd.env(k, v);
    }
    cmd
}

/// The flags of both compiles, pe-sdk's and the script's: what cargo gives rustc for the user's `rel-fast` profile, with
/// nothing that decides the bytes or a script's arithmetic left to a default.
///
/// One of cargo's settings has no flag: `lto = false`, which is rustc's default for more than one codegen unit (it optimizes
/// across the crate's own units). `-Clto=off` would end that too.
const COMPILE: &[&str] = &[
    "--edition=2024",
    "--target=wasm32-unknown-unknown",
    "--error-format=json",
    "--json=diagnostic-short",
    "-Copt-level=3",
    "-Cpanic=abort",
    "-Cembed-bitcode=no",
    "-Ccodegen-units=16",
    "-Cdebuginfo=0",
    "-Cdebug-assertions=off",
    "-Coverflow-checks=off",
    "-Cstrip=symbols",
    "-Crpath=no",
    "-Clinker=rust-lld",
    // What a `cfg` may name without a warning: as cargo says it of a crate without features.
    "--check-cfg=cfg(docsrs,test)",
    "--check-cfg=cfg(feature, values())",
];

/// How many threads of rustc's work at once, on every machine alike: it would take one for each codegen unit, and a player's
/// processors are the game's. The bytes don't depend on it, but the peak memory does, which the budget counts [V
/// `iter_bench_build_asym.py`: the 6.4k-line guest peaked at 142.8, 151.4 and 157.1 MiB at 1, 4 and 16, with the same bytes].
const THREADS: usize = 4;

/// pe-sdk's own flags. `-Cmetadata` goes into its symbols' names, in place of cargo's hash.
const SDK_FLAGS: &[&str] =
    &["--crate-name=pe_sdk", "--crate-type=lib", "--emit=dep-info,metadata,link", "-Cmetadata=pe-sdk"];

/// The code generation flags the service fixes besides the profile: the CPU and exactly the wasm features of 5.3, so
/// a toolchain whose default feature set moves cannot change the bytes silently.
const CODEGEN: &[&str] = &[
    "-C",
    "target-cpu=mvp",
    "-C",
    "target-feature=+bulk-memory,+multivalue,+mutable-globals,+nontrapping-fptoint,+reference-types,+sign-ext",
    "-C",
    "link-arg=-zstack-size=65536",
];

/// The flags given to rustc for the script crate only (4.1, 6.2b): no `unsafe`, and no `allow` of rustc's lint for a long
/// const-eval loop, so such a loop is the same compile error on every machine rather than a build that ends only when a
/// slow machine gives up (@fable-reviewer).
const SCRIPT_FLAGS: &[&str] = &[
    "--crate-type=cdylib",
    "--emit=dep-info,link",
    "-Cmetadata=script",
    "-F",
    "unsafe_code",
    "-F",
    "long_running_const_eval",
];

/// The crate attributes a script may not name (6.2b): a raised limit lets a script make the compile as long as it
/// likes.
const LIMITS: &[&str] = &["recursion_limit", "type_length_limit"];

/// The `Cargo.toml` [`build_archive`] writes beside an unpacked archive (4.1a); `{SDK}` becomes pe-sdk's folder.
const TEMPLATE: &str = "# Written by pe-logic's build service from logic.md 4.1a's template; not the author's.\n\
    [package]\nname = \"script\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
    [workspace]\n\n[lib]\ncrate-type = [\"cdylib\"]\npath = \"src/lib.rs\"\n\n[dependencies]\n\
    pe-sdk = { path = \"{SDK}\" }\n";

fn package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for line in manifest.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_package = l == "[package]";
        } else if in_package && let Some(v) = l.strip_prefix("name") {
            let v = v.trim_start().strip_prefix('=')?.trim().trim_matches('"');
            return Some(v.to_string());
        }
    }
    None
}

/// What a script's `Cargo.toml` may hold (4.1), line by line: a section header, or `key = value` under it. Anything
/// else, including dotted keys, `[dependencies.x]` tables and keys this list does not name, is refused rather than
/// interpreted. Returns pe-sdk's `path`.
pub fn check_manifest(text: &str) -> Result<String, BuildError> {
    const KEYS: &[(&str, &[&str])] = &[
        ("[package]", &["name", "version", "edition", "publish", "license", "description"]),
        ("[lib]", &["crate-type", "path"]),
        ("[dependencies]", &["pe-sdk"]),
        ("[workspace]", &[]),
    ];
    let bad = |n: usize, why: &str| Err(BuildError::Manifest(format!("line {}: {why}", n + 1)));
    let mut section: Option<&[&str]> = None;
    let mut seen = Vec::new();
    let mut sdk = None;
    for (n, line) in text.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if l.starts_with('[') {
            let Some(&(h, keys)) = KEYS.iter().find(|(h, _)| *h == l) else {
                return bad(n, &format!("section {l} is not allowed (package, lib, dependencies, workspace only)"));
            };
            if seen.contains(&h) {
                return bad(n, "a section given twice");
            }
            seen.push(h);
            section = Some(keys);
            continue;
        }
        let Some((key, value)) = l.split_once('=') else { return bad(n, "not `key = value`") };
        let (key, value) = (key.trim(), value.trim());
        let Some(keys) = section else { return bad(n, "a key outside a section") };
        if !keys.contains(&key) {
            return bad(n, &format!("key `{key}` is not allowed here"));
        }
        if key == "path" && value != "\"src/lib.rs\"" {
            return bad(n, "the library's path must be src/lib.rs");
        }
        if key == "crate-type" && value != "[\"cdylib\"]" {
            return bad(n, "crate-type must be [\"cdylib\"]");
        }
        if key == "edition" && value != "\"2024\"" {
            return bad(n, "the edition must be 2024");
        }
        if key == "pe-sdk" {
            // Exactly `{ path = "..." }`: no version, git, features or other source.
            let path = value
                .strip_prefix('{')
                .and_then(|v| v.strip_suffix('}'))
                .map(str::trim)
                .and_then(|v| v.strip_prefix("path"))
                .map(str::trim_start)
                .and_then(|v| v.strip_prefix('='))
                .map(str::trim)
                .and_then(|v| v.strip_prefix('"'))
                .and_then(|v| v.strip_suffix('"'))
                .filter(|p| !p.contains('"'));
            let Some(path) = path else { return bad(n, "pe-sdk must be given as { path = \"...\" } only") };
            sdk = Some(path.to_string());
        }
    }
    sdk.ok_or(BuildError::Manifest("no pe-sdk dependency".into()))
}

/// An absolute path with `.` and `..` resolved lexically.
fn lexical(p: &Path) -> PathBuf {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// `canonicalize` without Windows' `\\?\` prefix, which rustc's paths do not carry.
fn canonical(p: &Path) -> PathBuf {
    let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = c.to_string_lossy();
    s.strip_prefix(r"\\?\").map(PathBuf::from).unwrap_or(c)
}

/// Every file under `dir/src` (sources, and anything `include!` may bring in), relative to `dir`, in a stable order.
fn src_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(root: &Path, at: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(root.join(at)) else { return };
        for e in entries.flatten() {
            let rel = at.join(e.file_name());
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(root, &rel, out),
                Ok(t) if t.is_file() => out.push(rel),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, Path::new("src"), &mut out);
    out.sort();
    out
}

/// The first line of the `Cargo.toml` [`build_archive`] writes; it deletes a work folder only if its manifest starts so.
const TEMPLATE_MARK: &str = "# Written by pe-logic's build service from logic.md 4.1a's template; not the author's.";

/// The file [`build_archive`] leaves in its work folder before it first writes or deletes `script` there. With it, a
/// `script` without its `Cargo.toml` is one the service was stopped in the middle of writing or deleting, and it is
/// deleted like any other of its own.
const WORK_MARK: &str = "pe-build-work";

/// Whether `work_dir/script` is the build service's to delete: its `Cargo.toml` is the service's, or it has none (or an
/// empty one, cut off as it was written) and [`WORK_MARK`] says the folder is the service's work folder.
fn is_ours(work_dir: &Path) -> bool {
    let marked = || work_dir.join(WORK_MARK).is_file();
    match std::fs::read_to_string(work_dir.join("script").join("Cargo.toml")) {
        // Cut off as it was written, it is empty, or after a power cut zeros.
        Ok(t) => t.starts_with(TEMPLATE_MARK) || (t.bytes().all(|b| b == 0) && marked()),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound && marked(),
    }
}

/// The canonical source archive of the script crate in `crate_dir` (logic.md 4.1a): every file under its `src`,
/// packed by pe-world's [`pe_world::script::pack_source`]. Its `Cargo.toml` is not in it: [`build_archive`] writes
/// one from the template. A file under `src` that the archive cannot carry is refused, not skipped (a file not
/// ending `.rs`, an upper-case or otherwise non-portable name, a non-UTF-8 file): another machine would build
/// without it, or not at all. So is anything under `src` that is neither a plain file nor a folder (a symlink, a
/// junction) and any entry it cannot read (@shader-reviewer's Low 1 on v6-r1): `src_files`, which the remaps use,
/// skips those silently, and the author's own build would still see them.
pub fn pack(crate_dir: &Path) -> Result<Vec<u8>, BuildError> {
    fn walk(root: &Path, at: &Path, out: &mut Vec<PathBuf>) -> Result<(), BuildError> {
        let io = |e: std::io::Error| BuildError::Io(format!("{}: {e}", at.display()));
        for e in std::fs::read_dir(root.join(at)).map_err(io)? {
            let e = e.map_err(io)?;
            let rel = at.join(e.file_name());
            let t = e.file_type().map_err(io)?;
            if t.is_dir() {
                walk(root, &rel, out)?;
            } else if t.is_file() {
                out.push(rel);
            } else {
                return Err(BuildError::Source(pe_world::script::SourceError::Path(
                    rel.to_string_lossy().into_owned(),
                )));
            }
        }
        Ok(())
    }
    let mut rels = Vec::new();
    walk(crate_dir, Path::new("src"), &mut rels)?;
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for rel in rels {
        let parts: Vec<&str> = rel.components().filter_map(|c| c.as_os_str().to_str()).collect();
        if parts.len() != rel.components().count() {
            return Err(BuildError::Source(pe_world::script::SourceError::Path(rel.to_string_lossy().into_owned())));
        }
        let body =
            std::fs::read(crate_dir.join(&rel)).map_err(|e| BuildError::Io(format!("{}: {e}", rel.display())))?;
        files.push((parts.join("/"), body));
    }
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, b)| (p.as_str(), b.as_slice())).collect();
    pe_world::script::pack_source(&refs).map_err(BuildError::Source)
}

/// Builds a source archive (logic.md 4.1a, 4.2): checks it with pe-world's [`pe_world::script::source_files`], the
/// function `CommitScript` applies, then unpacks it into `work_dir/script`, a fresh folder, beside a `Cargo.toml`
/// written from the template (package `script`, edition 2024, the engine's pe-sdk at `sdk` the only dependency), and
/// builds that with [`build`]. So no path of the author's machine and no manifest of the author's enters the module.
///
/// `work_dir` is the service's own: `work_dir/script` is deleted first, but only if this function wrote it: its
/// `Cargo.toml` says so, or it has none and the work folder's own mark is there (a build stopped half-way through
/// writing or deleting it). Keep `work_dir` short: 4.1a's paths are at most 128 bytes below it.
/// [`build_archive_reporting`] also returns the warnings.
pub fn build_archive(
    tc: &Toolchain,
    archive: &[u8],
    sdk: &Path,
    work_dir: &Path,
    target_dir: &Path,
) -> Result<Vec<u8>, BuildError> {
    build_archive_reporting(tc, archive, sdk, work_dir, target_dir).map(|b| b.wasm)
}

/// What an archive must pass before anything of it is built, or a module built from it earlier is used: it is canonical,
/// it leaves the compiler's limits alone, and it uses only its own files ([`crate::own_files`]). From its bytes alone, so
/// the same on every machine. Returns its files.
pub fn check_archive(archive: &[u8]) -> Result<Vec<(&str, &[u8])>, BuildError> {
    let files = pe_world::script::source_files(archive).map_err(BuildError::Source)?;
    // A raised `#![recursion_limit]` or `#![type_length_limit]` lets a script make the compile as long as it likes;
    // refused before the build, from the source alone, so on every machine alike (logic.md 6.2b). Any mention is
    // refused, comments included: the check is a substring, not a parse.
    for (path, body) in &files {
        for limit in LIMITS {
            if body.windows(limit.len()).any(|w| w == limit.as_bytes()) {
                return Err(BuildError::Refused(format!("{path} names {limit}; the compiler's own limits apply")));
            }
        }
    }
    crate::own_files::check(&files).map_err(BuildError::NotAllowed)?;
    Ok(files)
}

/// [`build_archive`], with rustc's warnings about the script's own source ([`Built`]).
pub fn build_archive_reporting(
    tc: &Toolchain,
    archive: &[u8],
    sdk: &Path,
    work_dir: &Path,
    target_dir: &Path,
) -> Result<Built, BuildError> {
    let files = check_archive(archive)?;
    let dir = work_dir.join("script");
    let io = |e: std::io::Error| BuildError::Io(format!("{}: {e}", dir.display()));
    let there = dir.exists();
    if there && !is_ours(work_dir) {
        return Err(BuildError::Io(format!(
            "{} exists and was not written by the build service; not deleting it",
            dir.display()
        )));
    }
    std::fs::create_dir_all(work_dir).map_err(io)?;
    std::fs::write(work_dir.join(WORK_MARK), "This folder is the script build service's own.\n").map_err(io)?;
    if there {
        remove_tree(&dir).map_err(io)?;
    }
    for (path, body) in &files {
        let to = dir.join(path);
        std::fs::create_dir_all(to.parent().unwrap_or(&dir)).map_err(io)?;
        std::fs::write(&to, body).map_err(io)?;
    }
    let sdk_path = lexical(sdk).to_string_lossy().replace('\\', "/");
    let manifest = TEMPLATE.replace("{SDK}", &sdk_path);
    std::fs::write(dir.join("Cargo.toml"), manifest).map_err(io)?;
    let built = build_reporting(tc, &dir, sdk, target_dir)?;
    check_reads(&dir, &built.dep_info)?;
    check_module(&built.wasm)?;
    Ok(built)
}

/// Deletes `dir` and what is in it. On Windows a file or folder that a process has open can't go, and one that was just
/// ended (a build past its memory limit), or a virus scanner, may hold one a moment longer: it is tried again for up to
/// 2 s. Without that, the next build would fail as this machine's own trouble.
fn remove_tree(dir: &Path) -> std::io::Result<()> {
    // Access denied, in use by another process, and a folder not empty yet.
    const HELD: [i32; 3] = [5, 32, 145];
    let end = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match std::fs::remove_dir_all(dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e)
                if cfg!(windows)
                    && e.raw_os_error().is_some_and(|c| HELD.contains(&c))
                    && std::time::Instant::now() < end =>
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            r => return r,
        }
    }
}

/// What a module must pass before anything loads it (logic.md 4.4): at most [`MAX_MODULE_BYTES`] long, at most
/// [`MAX_SCRIPT_MEMORY`] set aside at its start, and nothing that changes or asks for the size of its memory, in which a
/// script could keep something from one object to the next (4.1b). All are read from its bytes, which one build identity
/// makes the same on every machine, so all of them refuse alike. A module that doesn't parse passes: loading it says what is wrong.
///
/// [`MAX_MODULE_BYTES`]: pe_world::script::MAX_MODULE_BYTES
/// [`MAX_SCRIPT_MEMORY`]: pe_world::script::MAX_SCRIPT_MEMORY
pub fn check_module(wasm: &[u8]) -> Result<(), BuildError> {
    use pe_world::script::{MAX_MODULE_BYTES, MAX_SCRIPT_MEMORY};
    let (len, most) = (wasm.len() as u64, MAX_MODULE_BYTES as u64);
    if len > most {
        return Err(BuildError::TooBig(format!(
            "The compiled script is {}; the most is {}. Make it smaller, or split it into two scripts.",
            size(len),
            size(most)
        )));
    }
    let (memory, most) = (starting_memory(wasm), MAX_SCRIPT_MEMORY as u64);
    if memory > most {
        return Err(BuildError::TooBig(format!(
            "The script sets aside {} of memory; the most is {}. Make its arrays smaller.",
            size(memory),
            size(most)
        )));
    }
    if sizes_memory(wasm) {
        return Err(BuildError::TooBig("The script asks for more memory while it runs, which none may.".into()));
    }
    Ok(())
}

/// Whether `wasm` changes or asks for the size of its memory; false if it doesn't parse.
fn sizes_memory(wasm: &[u8]) -> bool {
    use wasmparser::{Operator, Payload};
    let bodies = wasmparser::Parser::new(0).parse_all(wasm).filter_map(|p| match p {
        Ok(Payload::CodeSectionEntry(body)) => body.get_operators_reader().ok(),
        _ => None,
    });
    let mut ops = bodies.flatten().flatten();
    ops.any(|op| matches!(op, Operator::MemoryGrow { .. } | Operator::MemorySize { .. }))
}

/// `bytes` in MiB if they are whole ones, else in KiB, rounded up, so a size just over a limit never reads as the limit.
fn size(bytes: u64) -> String {
    match bytes.div_ceil(1024) {
        k if k % 1024 == 0 => format!("{} MiB", k / 1024),
        k => format!("{k} KiB"),
    }
}

/// The bytes of memory a module starts with, all its memories together (a script has one); 0 if it doesn't parse.
fn starting_memory(wasm: &[u8]) -> u64 {
    const PAGE: u64 = 64 << 10;
    let mut pages = 0u64;
    for p in wasmparser::Parser::new(0).parse_all(wasm) {
        match p {
            Ok(wasmparser::Payload::MemorySection(r)) => {
                pages = r.into_iter().flatten().fold(pages, |n, m| n.saturating_add(m.initial));
            }
            Ok(_) => {}
            Err(_) => return 0,
        }
    }
    pages.saturating_mul(PAGE)
}

/// The dep-info check (logic.md 6.2b): refuses a build whose compile read anything but the crate's `src`. rustc's dep-info
/// lists every file a crate read, `include!`, `include_str!`, `include_bytes!` and `#[path]` modules among them, and an
/// `# env-dep:` line for every environment variable it asked for, set or not [V
/// `spikes/out/iter-bench/build-asym/depinfo.log`]. Without build scripts and proc macros (4.1) nothing else can read on
/// rustc's behalf [I]. It refuses what the script tried to read, not what it got, so it refuses on every machine alike: a
/// file present on one machine and missing on another is refused here on the first, and on the second is rustc's `couldn't
/// read`, which [`BuildError::reason`] also calls `Refused`. pe-sdk's own is checked when it is built ([`built_sdk`]).
pub fn check_reads(crate_dir: &Path, dep_info: &str) -> Result<(), BuildError> {
    check_dep_info(dep_info, crate_dir, &[canonical(&crate_dir.join("src"))])
}

/// [`check_reads`] of one dep-info file: `base` resolves its relative paths, `allowed` are the folders (as
/// [`canonical`] gives them) a compile may read in. **Strict** (@shader-reviewer's Medium on v8-r1): rustc escapes
/// only spaces in a file name, and Linux and macOS allow a newline in one, which would split a rule over lines that
/// each look harmless. So every non-empty line must be one of
/// - `# env-dep:NAME[=VALUE]`: refused, since any variable can differ between machines;
/// - a target rule, `<output>: <deps>`, the only kind of line with an unescaped `": "` (every space in a file name is
///   escaped), whose dependencies each have a rule of their own below;
/// - a per-file rule, `<path>:`, whose path must **resolve** (everything listed was read moments ago, so a path that
///   does not is never legitimate) to a file inside an allowed folder;
///
/// and anything else, such as a fragment of a split name, is refused.
pub fn check_dep_info(text: &str, base: &Path, allowed: &[PathBuf]) -> Result<(), BuildError> {
    let refuse = |why: String| Err(BuildError::Refused(why));
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        if let Some(var) = line.strip_prefix("# env-dep:") {
            let var = var.split('=').next().unwrap_or(var);
            return refuse(format!("the compile asked for the environment variable {var}"));
        }
        let unescaped_colon_space = line
            .as_bytes()
            .windows(2)
            .enumerate()
            .any(|(k, w)| w == b": " && !(k > 0 && line.as_bytes()[k - 1] == b'\\'));
        if unescaped_colon_space {
            continue;
        }
        let Some(path) = line.strip_suffix(':').filter(|p| !p.is_empty() && !p.starts_with('#')) else {
            return refuse(format!("an unexpected line in the dep-info: {line:?}"));
        };
        let path = PathBuf::from(path.replace("\\ ", " "));
        let path = if path.is_absolute() { path } else { base.join(path) };
        let Ok(read) = std::fs::canonicalize(&path) else {
            return refuse(format!("the compile read {}, which does not resolve", path.display()));
        };
        let read = canonical(&read);
        if !allowed.iter().any(|a| read.starts_with(a)) {
            return refuse(format!("the compile read {}, outside its own src", path.display()));
        }
    }
    Ok(())
}

/// The pe-sdk of the engine's own source tree, for callers that build from it (tests, the dev engine).
pub fn engine_sdk() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("pe-sdk")
}

/// Build the script crate in `crate_dir` against the engine's pe-sdk in `sdk` into `target_dir`; returns the
/// module's bytes. The script's own `pe-sdk` path must lead to `sdk`. [`build_reporting`] also returns the warnings.
pub fn build(tc: &Toolchain, crate_dir: &Path, sdk: &Path, target_dir: &Path) -> Result<Vec<u8>, BuildError> {
    build_reporting(tc, crate_dir, sdk, target_dir).map(|b| b.wasm)
}

/// Kills the builds in flight on the threads that hold it (pe-app's session change, app.md 4.1): rustc and anything it
/// starts in turn ([`confine`]). A killed build ends with
/// [`BuildError::Spawn`] saying so, and a build begun on a thread whose kill has fired starts no process, so a retry
/// loop ends at once. A thread holds a kill with [`BuildKill::hold`] for the length of a closure.
#[derive(Clone, Debug, Default)]
pub struct BuildKill(std::sync::Arc<std::sync::atomic::AtomicBool>);

/// The words a killed build ends with.
pub const KILLED: &str = "the build was stopped: the session ended";

thread_local! {
    static KILL: std::cell::RefCell<Option<BuildKill>> = const { std::cell::RefCell::new(None) };
}

impl BuildKill {
    pub fn new() -> BuildKill {
        BuildKill::default()
    }

    /// Kill every build in flight on the threads holding this, now and from now on.
    pub fn kill(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }

    pub fn killed(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Run `f` with this kill held by the calling thread: every build `f` runs on it can be killed.
    pub fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let before = KILL.with(|k| k.borrow_mut().replace(self.clone()));
        struct Restore(Option<BuildKill>);
        impl Drop for Restore {
            fn drop(&mut self) {
                let before = self.0.take();
                KILL.with(|k| *k.borrow_mut() = before);
            }
        }
        let _restore = Restore(before);
        f()
    }
}

/// What a build may take: [`confine::Limits::BUILD`], but for a test's ([`hold_limits`]).
fn limits() -> confine::Limits {
    LIMITED.with(|c| c.get())
}

thread_local! {
    static LIMITED: std::cell::Cell<confine::Limits> = const { std::cell::Cell::new(confine::Limits::BUILD) };
}

/// For tests: every build `f` runs on this thread has `limits` instead of [`confine::Limits::BUILD`].
#[doc(hidden)]
pub fn hold_limits<T>(limits: confine::Limits, f: impl FnOnce() -> T) -> T {
    struct Restore(confine::Limits);
    impl Drop for Restore {
        fn drop(&mut self) {
            LIMITED.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(LIMITED.with(|c| c.replace(limits)));
    f()
}

/// Runs a command [`confine::command`] made as a build's: within a build's limits, and until it ends or the
/// [`BuildKill`] the calling thread holds fires. Its output, and the most memory its processes used.
fn run_limited(cmd: Command) -> Result<(std::process::Output, Option<u64>), BuildError> {
    let kill = KILL.with(|k| k.borrow().clone());
    let killed = || kill.as_ref().is_some_and(BuildKill::killed);
    if killed() {
        return Err(BuildError::Spawn(KILLED.into()));
    }
    let limits = limits();
    match confine::run(cmd, limits, killed).map_err(|e| BuildError::Spawn(e.to_string()))? {
        confine::End::Done { output, peak } => Ok((output, peak)),
        confine::End::OverCap { peak } => Err(BuildError::Cap { cap: limits.memory, peak }),
        confine::End::TooMuchOutput => Err(BuildError::Output { most: limits.output }),
        confine::End::Stopped => Err(BuildError::Spawn(KILLED.into())),
    }
}

/// [`build`], with rustc's warnings about the script's own source ([`Built`]).
pub fn build_reporting(tc: &Toolchain, crate_dir: &Path, sdk: &Path, target_dir: &Path) -> Result<Built, BuildError> {
    let manifest = crate_dir.join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest).map_err(|e| BuildError::Spawn(e.to_string()))?;
    let name = package_name(&text).ok_or(BuildError::NoName)?.replace('-', "_");
    let sdk_rel = check_manifest(&text)?;
    for f in ["build.rs", ".cargo"] {
        if crate_dir.join(f).exists() {
            return Err(BuildError::Manifest(format!("the script crate may not have {f}")));
        }
    }
    let sdk_dir = crate_dir.join(&sdk_rel);
    if canonical(&sdk_dir) != canonical(sdk) {
        return Err(BuildError::Manifest(format!(
            "pe-sdk at {sdk_rel:?} is not the engine's pe-sdk; a script builds only against the engine's own"
        )));
    }
    let sdk_built = built_sdk(tc, sdk, target_dir)?;
    let mut args: Vec<String> = SCRIPT_FLAGS.iter().map(|s| s.to_string()).collect();
    args.push(format!("--crate-name={name}"));
    // The remap that matches last applies, so the most specific folder, the script's, goes last: it may lie in another.
    args.extend(remaps(&[(target_dir, "/target"), (sdk, "/pe-sdk"), (crate_dir, "/script")]));
    args.push(format!("--extern=pe_sdk={}", sdk_built.join(SDK_LIBRARY).display()));
    args.push("src/lib.rs".into());
    let work = Work::new(target_dir)?;
    let ran = compile(tc, crate_dir, &work, args)?;
    if !ran.ok {
        // Not by rustc's words, which a script can print too (`compile_error!`).
        if !sdk_whole(&sdk_built) {
            return Err(BuildError::Io(format!("{} was damaged during the build", sdk_built.display())));
        }
        work.keep();
        return Err(BuildError::Rustc {
            text: ran.text,
            diagnostics: ran.messages,
            crate_dir: crate_dir.to_path_buf(),
        });
    }
    let path = work.out().join(format!("{name}.wasm"));
    let wasm = std::fs::read(&path).map_err(|_| BuildError::NoModule(path))?;
    let dep = work.out().join(format!("{name}.d"));
    let dep_info =
        std::fs::read_to_string(&dep).map_err(|e| BuildError::Io(format!("no dep-info at {}: {e}", dep.display())))?;
    work.keep();
    let warnings = ran.messages.into_iter().filter(|m| m.level == "warning" && !m.spans.is_empty()).collect();
    Ok(Built { wasm, warnings, dep_info, peak_bytes: ran.peak })
}

/// The name of pe-sdk's library in its folder, and of the file with its hash.
const SDK_LIBRARY: &str = "libpe_sdk.rlib";
const SDK_HASH: &str = "hash";

/// The hash of the library in pe-sdk's folder `dir`, as [`SDK_HASH`] holds it.
fn sdk_hash(dir: &Path) -> std::io::Result<Vec<u8>> {
    let library = std::fs::read(dir.join(SDK_LIBRARY))?;
    Ok(pe_core::Hash::of("pe.logic.sdk-library", &library).0.to_vec())
}

/// Whether the library in `dir` is there as it was made. After a power cut it can be there and hold nothing: rustc then
/// reports an error at the first line of the script, for every script, and the script would be blamed.
fn sdk_whole(dir: &Path) -> bool {
    matches!((sdk_hash(dir), std::fs::read(dir.join(SDK_HASH))), (Ok(is), Ok(made)) if is == made)
}

/// pe-sdk, compiled once for each build identity B and target directory, and shared by all scripts: its folder, with its
/// library in it. No text of a script's author is read for it. It is made beside its place and renamed, and made again if it
/// isn't whole ([`sdk_whole`]). Two games open at once may both make it; one of them stays.
///
/// Whatever goes wrong is this machine's trouble and not the script's: the source is the engine's own.
fn built_sdk(tc: &Toolchain, sdk: &Path, target_dir: &Path) -> Result<PathBuf, BuildError> {
    let b = build_identity(tc, sdk)?;
    let id: String = b.0[..16].iter().map(|b| format!("{b:02x}")).collect();
    let dir = lexical(target_dir).join(format!("{SDK_FOLDER}{id}"));
    if sdk_whole(&dir) {
        return Ok(dir);
    }
    let work = Work::new(target_dir)?;
    let mut args: Vec<String> = SDK_FLAGS.iter().map(|s| s.to_string()).collect();
    args.extend(remaps(&[(target_dir, "/target"), (sdk, "/pe-sdk")]));
    args.push(lexical(sdk).join("src").join("lib.rs").display().to_string());
    let ran = compile(tc, sdk, &work, args).map_err(|e| match e {
        BuildError::Cap { .. } | BuildError::Output { .. } => BuildError::Toolchain(format!("pe-sdk: {e}")),
        e => e,
    })?;
    if !ran.ok {
        return Err(BuildError::Toolchain(format!("pe-sdk did not compile:\n{}", ran.text)));
    }
    let io = |e: std::io::Error| BuildError::Io(format!("{}: {e}", dir.display()));
    let dep_info = std::fs::read_to_string(work.out().join("pe_sdk.d")).map_err(io)?;
    check_dep_info(&dep_info, sdk, &[canonical(&sdk.join("src"))])
        .map_err(|e| BuildError::Toolchain(format!("pe-sdk: {e}")))?;
    std::fs::write(work.out().join(SDK_HASH), sdk_hash(&work.out()).map_err(io)?).map_err(io)?;
    // Those of versions before.
    for old in entries_named(target_dir, SDK_FOLDER).iter().filter(|d| d.file_name() != dir.file_name()) {
        let _ = std::fs::remove_dir_all(old);
    }
    // One that isn't whole goes; another game may have put a whole one there since.
    if dir.exists() && !sdk_whole(&dir) {
        remove_tree(&dir).map_err(io)?;
    }
    match std::fs::rename(work.out(), &dir) {
        Err(e) if !sdk_whole(&dir) => Err(io(e)),
        _ => Ok(dir),
    }
}

/// Start of the names of pe-sdk's folders in a target directory, and of the builds'.
const SDK_FOLDER: &str = "pe-sdk-";
const BUILD_FOLDER: &str = "build-";
/// The last script's build, in a target directory: its module and dep-info, for a bug bundle.
const LAST: &str = "last";

/// What lies in `dir` under a name that starts with `start`.
fn entries_named(dir: &Path, start: &str) -> Vec<PathBuf> {
    let all = std::fs::read_dir(dir).into_iter().flatten().flatten();
    all.filter(|e| e.file_name().to_string_lossy().starts_with(start)).map(|e| e.path()).collect()
}

/// One compile's own folder in the target directory: empty at first, and gone with this. rustc writes nowhere else, but for
/// a report when it crashes, which goes with the script's folder.
struct Work {
    dir: PathBuf,
    last: PathBuf,
}

impl Work {
    fn new(target_dir: &Path) -> Result<Work, BuildError> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Absolute: rustc runs in another folder.
        let target = lexical(target_dir);
        let work =
            Work { dir: target.join(format!("{BUILD_FOLDER}{}-{n}", std::process::id())), last: target.join(LAST) };
        let io = |e: std::io::Error| BuildError::Io(format!("{}: {e}", work.dir.display()));
        // One of an earlier process of that number.
        remove_tree(&work.dir).map_err(io)?;
        std::fs::create_dir_all(work.out()).map_err(io)?;
        std::fs::create_dir_all(work.temp()).map_err(io)?;
        Ok(work)
    }

    fn out(&self) -> PathBuf {
        self.dir.join("out")
    }

    fn temp(&self) -> PathBuf {
        self.dir.join("tmp")
    }

    /// Leaves what was written as the target directory's last build.
    fn keep(&self) {
        let _ = remove_tree(&self.last);
        let _ = std::fs::rename(self.out(), &self.last);
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = remove_tree(&self.dir);
    }
}

/// What one run of rustc came to.
struct Ran {
    ok: bool,
    messages: Vec<RustcMessage>,
    /// Its messages as a console shows them, and whatever else it printed.
    text: String,
    peak: Option<u64>,
}

/// Runs rustc in the folder `dir` with [`COMPILE`], [`CODEGEN`] and `args`, writing to `work`.
fn compile(tc: &Toolchain, dir: &Path, work: &Work, args: Vec<String>) -> Result<Ran, BuildError> {
    let mut all: Vec<String> = COMPILE.iter().chain(CODEGEN).map(|s| s.to_string()).collect();
    all.push(format!("--out-dir={}", work.out().display()));
    all.extend(args);
    // In a file, one to a line: the remaps of a script with 301 files are 114,652 characters, and Windows takes 32,767.
    if let Some(a) = all.iter().find(|a| a.contains(['\n', '\r'])) {
        return Err(BuildError::Io(format!("a line break in a folder's name: {a:?}")));
    }
    let file = work.dir.join("args");
    std::fs::write(&file, all.join("\n")).map_err(|e| BuildError::Io(format!("{}: {e}", file.display())))?;
    let mut cmd = confine::command(&tc.rustc, limits().memory);
    // The environment is cleared to KEEP_ENV (and toolchain_env), so nothing of the engine's process reaches rustc or the
    // script.
    cleared_env(cmd.current_dir(dir), tc);
    // Its temporary files go in the service's folder, not the player's, where a build that is killed would leave them.
    for var in ["TMP", "TEMP", "TMPDIR"] {
        cmd.env(var, lexical(&work.temp()));
    }
    cmd.arg(format!("@{}", lexical(&file).display()));
    let _threads = confine::limit_threads(&mut cmd, THREADS, &lexical(&work.temp()))
        .map_err(|e| BuildError::Io(format!("no job server: {e}")))?;
    let (out, peak) = run_limited(cmd)?;
    let (messages, text) = parse_rustc_json(&String::from_utf8_lossy(&out.stderr));
    Ok(Ran { ok: out.status.success(), messages, text, peak })
}

/// `--remap-path-prefix` for each folder, as the file system names it and lexically.
///
/// Below a remapped folder the host's separator survives: Windows wrote `/pe-sdk\src\guest.rs` and `src\lib.rs` into panic
/// locations where Linux writes `/pe-sdk/src/guest.rs` and `src/lib.rs`, so the same script built to different bytes on the
/// two (3 bytes of the lamp, scripts/iter_bench_xos.sh). On Windows every file under `src` (sources and `include!`d files) is
/// therefore remapped whole to its forward-slash name, after the folders, so it wins; the script's own files also by the
/// relative path rustc is given. A module brought in from elsewhere with `#[path]` is not covered: its bytes may then differ
/// by OS, which the module hash comparison (6.2) reports as a build fault.
fn remaps(folders: &[(&Path, &str)]) -> Vec<String> {
    let mut out = Vec::new();
    let forms = |dir: &Path| {
        let mut forms = vec![canonical(dir), lexical(dir)];
        forms.dedup();
        forms
    };
    for (from, to) in folders {
        out.extend(forms(from).iter().map(|f| format!("--remap-path-prefix={}={to}", f.display())));
    }
    if cfg!(windows) {
        for (dir, to) in folders.iter().filter(|(_, to)| *to != "/target") {
            let forms = forms(dir);
            for rel in src_files(dir) {
                let fwd = slash_path(&rel);
                out.extend(forms.iter().map(|f| format!("--remap-path-prefix={}={to}/{fwd}", f.join(&rel).display())));
                if *to == "/script" {
                    out.push(format!("--remap-path-prefix={}={fwd}", rel.display()));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    /// rustc finds the job server that holds it to [`super::THREADS`]: when it doesn't, it says so, and goes on with as many
    /// as it likes.
    #[test]
    fn rustc_takes_the_job_server_it_is_given() {
        let tc = super::Toolchain::current().unwrap();
        let root = std::env::temp_dir().join(format!("pe-job-server-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "pub fn one() -> u32 { 1 }").unwrap();
        let ran = {
            let work = super::Work::new(&root.join("target")).unwrap();
            let args = ["--crate-type=lib", "--crate-name=one", "src/lib.rs"].map(String::from).to_vec();
            super::compile(&tc, &root, &work, args)
        };
        let _ = std::fs::remove_dir_all(&root);
        let ran = ran.unwrap();
        assert!(ran.ok && ran.messages.is_empty(), "{}", ran.text);
    }

    /// The shell a build starts from makes the job server: the program finds a token for each further thread, and nothing else
    /// of it, in its environment or its folder.
    #[cfg(unix)]
    #[test]
    fn the_shell_makes_the_job_server() {
        let temp = std::env::temp_dir().join(format!("pe-job-shell-{}", std::process::id()));
        std::fs::create_dir_all(&temp).unwrap();
        let mut c = super::confine::command(std::path::Path::new("sh"), super::confine::CAP);
        let _threads = super::confine::limit_threads(&mut c, 4, &temp).unwrap();
        c.args(["-c", "dd bs=16 count=1 <&9 2>/dev/null; echo; echo \"$CARGO_MAKEFLAGS\"; env | grep PE_JOBS"]);
        let ran = super::run_limited(c);
        let left = std::fs::read_dir(&temp).unwrap().count();
        let _ = std::fs::remove_dir_all(&temp);
        let (out, _) = ran.unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "|||\n-j --jobserver-fds=9,9 --jobserver-auth=9,9\n");
        assert_eq!(left, 0);
    }

    /// A held kill takes the whole tree a build started, a grandchild included, and returns at once without waiting
    /// for the pipes the grandchild holds (pe-app's session change; @design-reviewer's condition). A
    /// build begun after the kill starts nothing.
    #[test]
    fn a_killed_build_takes_its_whole_process_tree() {
        use std::time::{Duration, Instant};
        // A number no other process here uses on its command line.
        let marker = format!("{}", 40_000 + std::process::id() % 10_000);
        // A failing run leaves no grandchild behind: the marker's processes are killed on the way out.
        let _reap = Reap(marker.clone());
        let kill = super::BuildKill::new();
        let held = kill.clone();
        let cmd = grandchild(&marker);
        let build = std::thread::spawn(move || held.hold(|| super::run_limited(cmd)));
        let started = Instant::now();
        while !running(&marker) {
            assert!(started.elapsed() < Duration::from_secs(10), "the grandchild never started");
            std::thread::sleep(Duration::from_millis(100));
        }
        let asked = Instant::now();
        kill.kill();
        let r = build.join().expect("the build's thread");
        assert!(matches!(&r, Err(super::BuildError::Spawn(m)) if m == super::KILLED), "{r:?}");
        assert!(asked.elapsed() < Duration::from_secs(3), "the kill took {:?}", asked.elapsed());
        let gone = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(100));
            !running(&marker)
        });
        assert!(gone, "the grandchild outlived the kill");
        let after = kill.hold(|| super::run_limited(grandchild(&marker)));
        assert!(matches!(&after, Err(super::BuildError::Spawn(m)) if m == super::KILLED), "{after:?}");
        assert!(!running(&marker), "a build after the kill started nothing");
        // Without a kill held, a build runs to its end.
        #[cfg(windows)]
        let quick = super::run_limited({
            let mut c = super::confine::command(std::path::Path::new("cmd"), super::confine::CAP);
            c.args(["/c", "echo built"]);
            c
        });
        #[cfg(unix)]
        let quick = super::run_limited({
            let mut c = super::confine::command(std::path::Path::new("sh"), super::confine::CAP);
            c.args(["-c", "echo built"]);
            c
        });
        let (out, _) = quick.expect("an ordinary build");
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("built"));
    }

    /// A build's command that starts a process of its own, which goes on for `marker` seconds.
    fn grandchild(marker: &str) -> super::Command {
        use super::confine::{CAP, command};
        #[cfg(windows)]
        {
            let mut c = command(std::path::Path::new("cmd"), CAP);
            c.args(["/c", &format!("ping -n {marker} 127.0.0.1")]);
            c
        }
        #[cfg(unix)]
        {
            let mut c = command(std::path::Path::new("sh"), CAP);
            c.args(["-c", &format!("sleep {marker}; true")]);
            c
        }
    }

    struct Reap(String);

    impl Drop for Reap {
        fn drop(&mut self) {
            reap(&self.0);
        }
    }

    /// The engine killed in the middle of a build, as a crash ends it, leaves no process of the build behind. The
    /// engine is this test again, in a process of its own.
    #[test]
    fn a_build_ends_with_the_engine() {
        use std::time::{Duration, Instant};
        const ENGINE: &str = "PE_TEST_BUILD_ENGINE";
        if let Some(marker) = std::env::var_os(ENGINE) {
            let _ = super::run_limited(grandchild(&marker.to_string_lossy()));
            return;
        }
        let marker = format!("{}", 50_000 + std::process::id() % 10_000);
        let _reap = Reap(marker.clone());
        let mut engine = super::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "build::tests::a_build_ends_with_the_engine", "--nocapture"])
            .env(ENGINE, &marker)
            .spawn()
            .expect("the engine");
        let started = Instant::now();
        while !running(&marker) {
            assert!(started.elapsed() < Duration::from_secs(30), "the build's process never started");
            std::thread::sleep(Duration::from_millis(100));
        }
        engine.kill().unwrap();
        engine.wait().unwrap();
        let gone = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(100));
            !running(&marker)
        });
        assert!(gone, "the build's process outlived the engine");
    }

    /// Kills the processes whose command line holds the test's marker, and only those.
    fn reap(marker: &str) {
        #[cfg(windows)]
        let _ = super::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Get-CimInstance Win32_Process -Filter \"Name='PING.EXE'\" | Where-Object {{ $_.CommandLine -like '*-n {marker} *' }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }}"
                ),
            ])
            .output();
        #[cfg(unix)]
        let _ = super::Command::new("pkill").args(["-f", &format!("sleep {marker}")]).output();
    }

    /// Whether a process whose command line holds the test's marker runs on this machine.
    fn running(marker: &str) -> bool {
        #[cfg(windows)]
        let out = super::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "@(Get-CimInstance Win32_Process -Filter \"Name='PING.EXE'\" | Where-Object {{ $_.CommandLine -like '*-n {marker} *' }}).Count"
                ),
            ])
            .output();
        #[cfg(unix)]
        // `[s]leep`: the pattern must not match the `sh -c` that runs pgrep, whose own command line holds the text
        // (pgrep leaves out only itself), or the grandchild would always look alive.
        let out = super::Command::new("sh").args(["-c", &format!("pgrep -f '[s]leep {marker}' | wc -l")]).output();
        let out = out.expect("the process list");
        String::from_utf8_lossy(&out.stdout).trim().parse::<u32>().unwrap_or(0) > 0
    }

    #[test]
    fn a_failed_link_keeps_the_linker_s_own_words_but_not_its_arguments() {
        // rustc's message for a failed link, as `--json=diagnostic-short` gives it [V: a bad `-C link-arg` on a
        // one-function cdylib, rustc 1.99.0, wasm32-unknown-unknown].
        let line = serde_json::json!({
                "$message_type": "diagnostic",
                "level": "error", "code": null, "spans": [],
                "message": "linking with `rust-lld` failed: exit code: 1",
                "rendered": "error: linking with `rust-lld` failed: exit code: 1\n",
                "children": [
                    { "level": "note", "message": "\"rust-lld\" \"-flavor\" \"wasm\" \"--export\" \"f\"", "spans": [], "children": [] },
                    { "level": "note", "message": "some arguments are omitted. use `--verbose` to show all linker arguments", "spans": [], "children": [] },
                    { "level": "note", "message": "rust-lld: error: unknown argument: --bogus-flag\r\n", "spans": [], "children": [] }
                ]
        });
        // Its other JSON is left out, and what isn't JSON stays.
        let all = format!("{{\"$message_type\":\"artifact\"}}\n{line}\nthe compiler panicked\n");
        let (diags, text) = super::parse_rustc_json(&all);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "linking with `rust-lld` failed: exit code: 1");
        assert_eq!(
            text,
            "error: linking with `rust-lld` failed: exit code: 1\n  = note: rust-lld: error: unknown argument: --bogus-flag\n\
             the compiler panicked\n"
        );
    }

    /// A file another process still has open for a moment doesn't stop the next build. Red: the folder deleted in one try.
    #[cfg(windows)]
    #[test]
    fn a_folder_in_use_for_a_moment_is_deleted() {
        use std::os::windows::fs::OpenOptionsExt;
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap().join(format!("pe-logic-held-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Shared with nobody, as a program's own files may be.
        let held = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(dir.join("held"))
            .unwrap();
        assert!(std::fs::remove_dir_all(&dir).is_err(), "the file isn't held");
        let let_go = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(held);
        });
        super::remove_tree(&dir).unwrap();
        assert!(!dir.exists());
        super::remove_tree(&dir).expect("one that isn't there is no error");
        let_go.join().unwrap();
    }

    /// The newest bundles stay, the one just made always, and nothing else in the folder is touched.
    #[test]
    fn only_the_newest_bug_bundles_are_kept() {
        let exe = std::env::current_exe().unwrap();
        let into = exe.parent().unwrap().join(format!("pe-logic-bundles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&into);
        std::fs::create_dir_all(into.join("mine")).unwrap();
        let made: Vec<_> = (0..super::BUNDLES + 3)
            .map(|n| {
                let dir = into.join(format!("bug-{:02}", 50 - n));
                std::fs::create_dir(&dir).unwrap();
                std::fs::write(dir.join("report.txt"), "a report").unwrap();
                super::keep_newest(&into, &dir);
                assert!(dir.is_dir(), "the one just made");
                std::thread::sleep(std::time::Duration::from_millis(30));
                dir
            })
            .collect();
        let left: Vec<bool> = made.iter().map(|d| d.is_dir()).collect();
        assert_eq!(left, [vec![false; 3], vec![true; super::BUNDLES]].concat());
        assert!(into.join("mine").is_dir());
        let _ = std::fs::remove_dir_all(&into);
    }

    #[test]
    fn a_long_error_keeps_its_two_ends() {
        assert_eq!(super::shortened("abc", 4), "abc");
        let text = format!("start{}end", "é".repeat(1_000));
        let short = super::shortened(&text, 101);
        assert!(short.starts_with("startéé") && short.ends_with("ééend") && short.len() < 160, "{short}");
        assert!(short.contains("bytes left out"), "{short}");
    }

    #[test]
    fn package_name_is_read() {
        let m = "[package]\nname = \"lamp-x\"\nversion = \"0\"\n[dependencies]\nname = \"no\"\n";
        assert_eq!(super::package_name(m).as_deref(), Some("lamp-x"));
    }

    #[test]
    fn a_missing_part_is_a_row_of_the_listing() {
        use std::path::Path;
        // Next to the test binary, in the target dir: no working files on the system drive.
        let exe = std::env::current_exe().unwrap();
        let root = exe.parent().unwrap().join(format!("pe-logic-listing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin/tool"), b"abc").unwrap();
        std::fs::write(root.join("bin/tool.pdb"), b"symbols").unwrap();
        let list = super::files_listing(&root, &[Path::new("bin"), Path::new("lib/rustlib/x/bin/gcc-ld")]).unwrap();
        let rows: Vec<&str> = list.lines().collect();
        assert_eq!(rows.len(), 2, "{list}");
        assert!(rows[0].starts_with("bin/tool 3 "), "{list}");
        assert_eq!(rows[1], "lib/rustlib/x/bin/gcc-ld missing");
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Why a voter cannot attest a version: `BuildFailed`'s reason (logic.md 6.2a item 2). An enum and hashes go into
/// the entry, never compiler output, which can carry local paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailReason {
    /// rustc refused the source: a function of the source and the build identity, the same on every machine.
    Compile,
    /// The build service refused it (6.2b's dep-info check, a raised compiler limit, a non-canonical archive, a module
    /// over 4.4's limits): from the source and the build identity alone, the same on every machine.
    Refused,
    /// Over the memory cap (6.2a item 5), or its limit on what the compiler prints.
    Cap,
    /// The module built, but its hash is not the row's `author_module`, or the metering pass refused it.
    Mismatch,
    /// This machine's own trouble: the compiler could not start, a file could not be written, no diagnostic.
    Local,
}

impl BuildError {
    /// The `BuildFailed` reason of this error. A rustc failure is `Compile` only when rustc reported an error at a
    /// place in the source, which is a function of the source and the build identity. It is `Local` when rustc
    /// reported none (it was killed), when the compiler crashed (an internal
    /// compiler error: a bug, or this machine's memory; @shader-reviewer), or when it could not read a file that
    /// exists (`couldn't read`). A read of a file that does not exist is `Refused`: the source names a file outside
    /// its archive, which a machine that has the file refuses too, by 6.2b's dep-info check.
    pub fn reason(&self) -> FailReason {
        match self {
            BuildError::Rustc { diagnostics, crate_dir, .. } => {
                if diagnostics.iter().any(|d| d.level.starts_with("error: internal compiler error")) {
                    return FailReason::Local;
                }
                let mut located = false;
                for d in diagnostics.iter().filter(|d| d.level == "error") {
                    if let Some(path) = unread_file(&d.message) {
                        // A relative name is the crate's: an `include_str!("table.rs")` that a scanner holds
                        // open exists, and is Local.
                        let exists = crate_dir.join(path).exists();
                        return if exists { FailReason::Local } else { FailReason::Refused };
                    }
                    located |= d.spans.iter().any(|s| !s.file.is_empty() && s.line > 0);
                }
                if located { FailReason::Compile } else { FailReason::Local }
            }
            BuildError::Refused(_)
            | BuildError::NotAllowed(_)
            | BuildError::TooBig(_)
            | BuildError::Source(_)
            | BuildError::Manifest(_)
            | BuildError::NoName => FailReason::Refused,
            BuildError::Cap { .. } | BuildError::Output { .. } => FailReason::Cap,
            BuildError::Spawn(_) | BuildError::NoModule(_) | BuildError::Io(_) | BuildError::Toolchain(_) => {
                FailReason::Local
            }
        }
    }
}

/// The path in rustc's "couldn't read `<path>`: <why>" (an `include_str!` or `include_bytes!` it could not read), as
/// rustc wrote it.
fn unread_file(message: &str) -> Option<&str> {
    let rest = message.strip_prefix("couldn't read `")?;
    Some(&rest[..rest.rfind("`: ").or_else(|| rest.rfind('`'))?])
}

/// A version this machine cannot attest, after its retries: what `BuildFailed` reports, plus the local detail.
#[derive(Debug)]
pub struct Failed {
    pub reason: FailReason,
    /// Present exactly for a `Mismatch` (pe-world refuses a `BuildFailed` otherwise, @world-model): the
    /// hash of the metered module this machine built, or, when the metering pass refused it, the raw module's
    /// `Hash::of("pe.logic.raw", wasm)`, a domain no `author_module` is in.
    pub module: Option<pe_core::Hash>,
    /// How many builds were tried.
    pub attempts: u32,
    /// The last error, for this machine's log and its bug bundle; never sent (it can carry local paths).
    pub detail: String,
}

/// Deletes what the build service itself wrote, so the next build starts clean, pe-sdk's library included: a corrupt one
/// would fail the same way every time. Never the caller's folder itself, which may be shared (@shader-reviewer's Low 1 on
/// v9-r1).
fn clean(work_dir: &Path, target_dir: &Path) {
    clear_script(work_dir, target_dir, false);
    for dir in entries_named(target_dir, SDK_FOLDER) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Deletes what builds of scripts have left in the service's two folders, and keeps pe-sdk's library, which every build uses:
/// for after a build that failed, whose output nobody will use and may be hundreds of megabytes, and before the folders'
/// first use, in case the last service in them was stopped half-way. Best effort: whatever stays, the next build replaces
/// or the next call deletes. A bug bundle ([`save_bug_bundle`]) copies from here, so save it first.
///
/// What a process still has open is tried again for up to 4 s in all if `wait`, on Windows.
pub fn clear_script(work_dir: &Path, target_dir: &Path, wait: bool) {
    let remove = |dir: &Path| if wait { remove_tree(dir) } else { std::fs::remove_dir_all(dir) };
    // Not without the service's mark, as [`build_archive`] wouldn't.
    if is_ours(work_dir) {
        let _ = remove(&work_dir.join("script"));
    }
    let _ = remove(&target_dir.join(LAST));
    for dir in entries_named(target_dir, BUILD_FOLDER) {
        let _ = std::fs::remove_dir_all(dir);
    }
    // What cargo wrote, in the versions that built through it: only they put its home folder here, so another's target
    // directory keeps its `release`.
    if target_dir.join("cargo-home").is_dir() {
        for dir in ["wasm32-unknown-unknown", "release", "tmp", "cargo-home"] {
            let _ = std::fs::remove_dir_all(target_dir.join(dir));
        }
    }
}

/// How often a `Local` failure is retried before it is reported (logic.md 6.2b): under the build-asymmetry ruling a
/// reported failure of an activated version costs the member the session.
pub const LOCAL_RETRIES: u32 = 2;

/// Builds a row's version for attestation (logic.md 6.2 step 3, 6.2a, 6.2b): [`build_archive`], then the metering
/// pass and the module hash, which must equal `author_module`. Before a failure is reported it is retried: a
/// `Local` one [`LOCAL_RETRIES`] times, the last of them from clean; a `Mismatch` once, from clean ([`clean`]),
/// since a stale or corrupt build folder gives a wrong hash with no diagnostic. `Compile`, `Refused` and `Cap` are not
/// retried: the first two are the same on every attempt and every machine, and a build past a limit would only take that
/// much again. Returns the loaded module on success.
#[allow(clippy::too_many_arguments)]
pub fn build_for_row(
    tc: &Toolchain,
    archive: &[u8],
    sdk: &Path,
    work_dir: &Path,
    target_dir: &Path,
    engine: &wasmtime::Engine,
    settings: crate::runtime::Settings,
    author_module: pe_core::Hash,
) -> Result<crate::runtime::Script, Failed> {
    let mut attempts = 0;
    let mut locals = 0;
    let mut cleaned = false;
    loop {
        attempts += 1;
        let fail = |reason, module, detail: String| Failed { reason, module, attempts, detail };
        let err = match build_archive(tc, archive, sdk, work_dir, target_dir) {
            Ok(wasm) => match crate::runtime::Script::load(engine, settings, &wasm) {
                Ok(script) if script.module_hash() == author_module => return Ok(script),
                Ok(script) => fail(
                    FailReason::Mismatch,
                    Some(script.module_hash()),
                    format!("module {:?}, the row names {author_module:?}", script.module_hash()),
                ),
                Err(crate::runtime::LoadError::Refused(r)) => fail(
                    FailReason::Mismatch,
                    // No metered hash exists, so the raw module's, in its own domain: it never equals a metered
                    // `author_module`, as pe-world requires of a `Mismatch` (@world-model).
                    Some(pe_core::Hash::of("pe.logic.raw", &wasm)),
                    format!(
                        "the metering pass refused the module (raw {:?}): {r}",
                        pe_core::Hash::of("pe.logic.raw", &wasm)
                    ),
                ),
                Err(e) => fail(FailReason::Local, None, e.to_string()),
            },
            Err(e) => fail(e.reason(), None, e.to_string()),
        };
        match err.reason {
            FailReason::Local if locals < LOCAL_RETRIES => {
                locals += 1;
                // The last retry starts clean: a corrupt library of pe-sdk's fails the same way every time it is reused.
                if locals == LOCAL_RETRIES {
                    clean(work_dir, target_dir);
                }
            }
            FailReason::Mismatch if !cleaned => {
                cleaned = true;
                clean(work_dir, target_dir);
            }
            _ => return Err(err),
        }
    }
}

/// The author's margin on build time (logic.md 6.2a item 5): the editor refuses to commit a script whose own build took
/// longer, so that a machine about 4 times slower still builds it inside `T_build` (20 s) [I; the factor is to be
/// measured on the second PC]. It protects honest authors only; attesters have no time limit (6.2 step 3).
pub const AUTHOR_MAX_BUILD: std::time::Duration = std::time::Duration::from_secs(15);

/// The author's margin on a build's memory (logic.md 6.2a item 5): half of [`confine::CAP`], so that a script the author
/// may commit stays far from every other machine's limit, which each counts in its own way.
pub const AUTHOR_MAX_MEMORY: u64 = confine::CAP / 2;

/// Why the author's tooling does not commit a script (logic.md 6.2a item 5, 4.2).
#[derive(Debug)]
pub enum CommitRefusal {
    /// The build failed; its reason is [`BuildError::reason`].
    Build(BuildError),
    /// The module did not load (the metering pass refused it, or the engine could not compile it).
    Load(crate::runtime::LoadError),
    /// The build took longer than the author's margin.
    TooSlow { took: std::time::Duration, max: std::time::Duration },
}

impl std::fmt::Display for CommitRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CommitRefusal::Build(e) => e.fmt(f),
            CommitRefusal::Load(e) => write!(f, "the module did not load: {e}"),
            CommitRefusal::TooSlow { took, max } => write!(
                f,
                "the script took {:.1} s to build here, over the {:.1} s margin that keeps it buildable on slower \
                 machines (logic.md 6.2a item 5)",
                took.as_secs_f64(),
                max.as_secs_f64()
            ),
        }
    }
}

/// What the author commits: the archive, and the module built from it, whose hash is `author_module`.
pub struct Commit {
    pub archive: Vec<u8>,
    pub script: crate::runtime::Script,
    pub took: std::time::Duration,
    /// rustc's warnings about the script's own source, for the author ([`Built`]).
    pub warnings: Vec<RustcMessage>,
}

/// The author's side of a commit (logic.md 4.2, 6.2a item 5): packs the crate in `crate_dir`, builds the archive with
/// [`build_archive`], the same path every other machine takes, loads it, and refuses if the build took longer than
/// `max` ([`AUTHOR_MAX_BUILD`] for the editor). The author's memory margin waits for the memory cap's OS binding (M2).
#[allow(clippy::too_many_arguments)]
pub fn build_for_commit(
    tc: &Toolchain,
    crate_dir: &Path,
    sdk: &Path,
    work_dir: &Path,
    target_dir: &Path,
    engine: &wasmtime::Engine,
    settings: crate::runtime::Settings,
    max: std::time::Duration,
) -> Result<Commit, CommitRefusal> {
    let archive = pack(crate_dir).map_err(CommitRefusal::Build)?;
    let t0 = std::time::Instant::now();
    let built = build_archive_reporting(tc, &archive, sdk, work_dir, target_dir).map_err(CommitRefusal::Build)?;
    let took = t0.elapsed();
    if took > max {
        return Err(CommitRefusal::TooSlow { took, max });
    }
    let script = crate::runtime::Script::load(engine, settings, &built.wasm).map_err(CommitRefusal::Load)?;
    Ok(Commit { archive, script, took, warnings: built.warnings })
}

/// The build service's own version (logic.md 6.2b), part of [`build_identity`]: bumped on any change to the service's
/// logic that decides a module's bytes or a build's verdict: the remaps, the environment it builds in, and the checks
/// (the dep-info check, the archive rules it applies before building, [`BuildError::reason`]). Its data, the template,
/// the flags, [`KEEP_ENV`] and the limit names, is hashed into B as it is, so a change to
/// it moves B by itself (@shader-reviewer on v10-r1).
pub const BUILD_SERVICE_VERSION: u32 = 6;

/// The toolchain's release, as [`build_identity`] takes it: rustc's `release`, `commit-hash` and `LLVM version`
/// lines from `rustc -vV`, in that order, and not its `host`, since machines on different OSes run different rustc
/// binaries of one release, which give the same wasm32 bytes [V `iter_bench_xos.sh`, Windows and Linux on one PC].
pub fn toolchain_release(tc: &Toolchain) -> Result<String, BuildError> {
    let out = run_rustc(tc, &["-vV"])?;
    let mut lines = Vec::new();
    for key in ["release:", "commit-hash:", "LLVM version:"] {
        let l = out
            .lines()
            .find(|l| l.starts_with(key))
            .ok_or_else(|| BuildError::Toolchain(format!("rustc -vV has no {key} line")))?;
        lines.push(l.trim().to_string());
    }
    Ok(lines.join("\n"))
}

/// What [`build_identity`] takes from the toolchain: [`toolchain_release`], and every file of its wasm32 std by name and size.
/// Read once in a process for each toolchain, since every build asks for it and it takes two starts of rustc.
fn toolchain_part(tc: &Toolchain) -> Result<std::sync::Arc<ToolchainPart>, BuildError> {
    type Read = std::collections::HashMap<PathBuf, std::sync::Arc<ToolchainPart>>;
    static READ: std::sync::Mutex<Option<Read>> = std::sync::Mutex::new(None);
    let mut read = READ.lock().unwrap_or_else(|e| e.into_inner());
    let read = read.get_or_insert_default();
    if let Some(p) = read.get(&tc.rustc) {
        return Ok(p.clone());
    }
    let release = toolchain_release(tc)?;
    let sysroot = PathBuf::from(run_rustc(tc, &["--print", "sysroot"])?.trim());
    let std = tree_sizes(&sysroot.join("lib").join("rustlib").join("wasm32-unknown-unknown"))?;
    let part = std::sync::Arc::new(ToolchainPart { release, std });
    read.insert(tc.rustc.clone(), part.clone());
    Ok(part)
}

struct ToolchainPart {
    release: String,
    std: Vec<(String, u64)>,
}

fn run_rustc(tc: &Toolchain, args: &[&str]) -> Result<String, BuildError> {
    let mut cmd = Command::new(&tc.rustc);
    cleared_env(cmd.args(args), tc);
    let out = cmd.output().map_err(|e| BuildError::Toolchain(format!("{}: {e}", tc.rustc.display())))?;
    if !out.status.success() {
        return Err(BuildError::Toolchain(format!("{} {args:?} failed", tc.rustc.display())));
    }
    String::from_utf8(out.stdout).map_err(|_| BuildError::Toolchain("rustc printed non-UTF-8".into()))
}

/// Every file under `dir`, relative to it with `/` separators, sorted, with its size.
fn tree_sizes(dir: &Path) -> Result<Vec<(String, u64)>, BuildError> {
    fn walk(root: &Path, at: &Path, out: &mut Vec<(String, u64)>) -> Result<(), BuildError> {
        let io = |e: std::io::Error| BuildError::Toolchain(format!("{}: {e}", root.join(at).display()));
        for e in std::fs::read_dir(root.join(at)).map_err(io)? {
            let e = e.map_err(io)?;
            let rel = at.join(e.file_name());
            let meta = e.metadata().map_err(io)?;
            if meta.is_dir() {
                walk(root, &rel, out)?;
            } else {
                let name: Vec<String> =
                    rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
                out.push((name.join("/"), meta.len()));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, Path::new(""), &mut out)?;
    out.sort();
    Ok(out)
}

/// Every file under `dir`, relative to it with `/` separators, sorted, with its bytes.
fn tree_files(dir: &Path) -> Result<Vec<(String, Vec<u8>)>, BuildError> {
    fn walk(root: &Path, at: &Path, out: &mut Vec<(String, Vec<u8>)>) -> Result<(), BuildError> {
        let io = |e: std::io::Error| BuildError::Toolchain(format!("{}: {e}", root.join(at).display()));
        for e in std::fs::read_dir(root.join(at)).map_err(io)? {
            let e = e.map_err(io)?;
            let rel = at.join(e.file_name());
            if e.file_type().map_err(io)?.is_dir() {
                walk(root, &rel, out)?;
            } else {
                let name: Vec<String> =
                    rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
                out.push((name.join("/"), std::fs::read(root.join(&rel)).map_err(io)?));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, Path::new(""), &mut out)?;
    out.sort();
    Ok(out)
}

/// The build identity B (logic.md 6.2b): a hash of everything besides the archive that decides a module's bytes or a
/// build's verdict, so two machines with equal B build every version alike, and the session compares B when a member
/// joins (pe-app's build id). It covers:
/// - [`BUILD_SERVICE_VERSION`] and pe-logic's [`crate::RESULT_VERSION`] (the metering pass's results);
/// - [`toolchain_release`], and every file of the toolchain's wasm32 std (`lib/rustlib/wasm32-unknown-unknown`,
///   one artifact for every host [I]) by name and size. The names carry each std crate's metadata hash
///   (`libcore-79bd1e8c3e3cb812.rlib`), so with the release's commit they pin the std without reading its 99 MiB,
///   which took about 4.5 s a time in a debug build [V `tests/build_identity.rs`, this desktop];
/// - the service's data: the flags of both compiles, [`KEEP_ENV`], the limit names, [`confine::Limits::BUILD`] and the
///   template;
/// - pe-sdk at `sdk`: every file under its `src`, by path and hash. Its `Cargo.toml` decides nothing: the service gives rustc
///   its flags itself.
///
/// D75's pinned toolchain hash is to replace the release lines and the std
/// listing once the toolchain is installed by hash.
pub fn build_identity(tc: &Toolchain, sdk: &Path) -> Result<pe_core::Hash, BuildError> {
    let mut b = Vec::new();
    let mut lp = |part: &[u8]| {
        b.extend_from_slice(&(part.len() as u64).to_le_bytes());
        b.extend_from_slice(part);
    };
    lp(b"pe.logic.build.v1");
    lp(&BUILD_SERVICE_VERSION.to_le_bytes());
    lp(&crate::RESULT_VERSION.to_le_bytes());
    for list in [COMPILE, CODEGEN, SDK_FLAGS, SCRIPT_FLAGS, KEEP_ENV, LIMITS] {
        lp(&(list.len() as u64).to_le_bytes());
        for item in list {
            lp(item.as_bytes());
        }
    }
    lp(&confine::Limits::BUILD.memory.to_le_bytes());
    lp(&(confine::Limits::BUILD.output as u64).to_le_bytes());
    lp(TEMPLATE.as_bytes());
    let toolchain = toolchain_part(tc)?;
    lp(toolchain.release.as_bytes());
    for (name, size) in &toolchain.std {
        lp(name.as_bytes());
        lp(&size.to_le_bytes());
    }
    lp(b"pe-sdk");
    for (name, bytes) in tree_files(&sdk.join("src"))? {
        lp(name.as_bytes());
        lp(&pe_core::Hash::of("pe.logic.build.file", &bytes).0);
    }
    Ok(pe_core::Hash::of("pe.logic.build", &b))
}

impl Failed {
    /// Whether this failure means 6.2b's prevention has a gap, so the machine saves a bug bundle
    /// ([`save_bug_bundle`]): a `Mismatch` (it survived the clean rebuild), or a `Compile` or `Refused` failure on a
    /// version another member attested, which only the caller knows (`attested_by_another`). `Local` and `Cap` are
    /// this machine's own and are not bundled.
    pub fn wants_bundle(&self, attested_by_another: bool) -> bool {
        match self.reason {
            FailReason::Mismatch => true,
            FailReason::Compile | FailReason::Refused => attested_by_another,
            FailReason::Local | FailReason::Cap => false,
        }
    }
}

/// Saves a bug bundle (logic.md 6.2b) in a new folder under `into` and returns its path, for the caller to tell the
/// user where. It holds what is needed to find the gap, and is local only: nothing of it goes into an entry.
/// - `source.pe-src`: the archive, as the row carries it;
/// - `report.txt`: the reason and attempts, `author_module` and this machine's module hash, B, the build service's
///   and pe-logic's result versions, the toolchain's release lines, the OS, architecture and CPU, then the last
///   error (the compiler's whole output for `Compile` and `Refused`);
/// - `module.wasm`: the module this machine built, before metering, for a `Mismatch`;
/// - `deps/`: rustc's dep-info file from the last build;
/// - `toolchain-files.txt`: the size and hash of every file of the toolchain a build runs (`bin`, the files directly
///   in `lib`, the wasm32 std, and `lib/rustlib/<host>/bin`, where rust-lld lives), so two machines' bundles show
///   which file differs; `sdk-files.txt`: pe-sdk's files likewise.
///
/// `into` keeps the newest [`BUNDLES`]; older ones are deleted. The error is cut to [`MAX_ERROR`].
///
/// `target_dir` is the one the failed build used. A part that cannot be gathered is noted in `report.txt` instead;
/// only a folder or file that cannot be written fails the call.
pub fn save_bug_bundle(
    tc: &Toolchain,
    into: &Path,
    archive: &[u8],
    author_module: pe_core::Hash,
    failed: &Failed,
    sdk: &Path,
    target_dir: &Path,
) -> Result<PathBuf, BuildError> {
    let io = |p: &Path, e: std::io::Error| BuildError::Io(format!("{}: {e}", p.display()));
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let short: String = author_module.0[..8].iter().map(|b| format!("{b:02x}")).collect();
    let stem = format!("bug-{short}-{secs}");
    std::fs::create_dir_all(into).map_err(|e| io(into, e))?;
    // `create_dir` fails on a folder that exists, so two bundles made at once (two workers, or two versions whose
    // hashes share 8 bytes, in the same second) never share one.
    let mut dir = into.join(&stem);
    let mut n = 1;
    loop {
        match std::fs::create_dir(&dir) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                n += 1;
                dir = into.join(format!("{stem}-{n}"));
            }
            Err(e) => return Err(io(&dir, e)),
        }
    }
    // Before anything is written: on a full disk that makes the room.
    keep_newest(into, &dir);
    let write = |name: &str, bytes: &[u8]| std::fs::write(dir.join(name), bytes).map_err(|e| io(&dir.join(name), e));
    write("source.pe-src", archive)?;

    let mut notes: Vec<String> = Vec::new();
    let release = gathered(&mut notes, "toolchain release", toolchain_release(tc));
    let b = gathered(&mut notes, "build identity", build_identity(tc, sdk));
    let out = target_dir.join(LAST);
    let module = out.join("script.wasm");
    if failed.reason == FailReason::Mismatch {
        if module.is_file() {
            std::fs::copy(&module, dir.join("module.wasm")).map_err(|e| io(&module, e))?;
        } else {
            notes.push(format!("no module at {}", module.display()));
        }
    }
    match std::fs::read_dir(&out) {
        Ok(entries) => {
            let to = dir.join("deps");
            std::fs::create_dir_all(&to).map_err(|e| io(&to, e))?;
            for e in entries.flatten() {
                if e.path().extension().is_some_and(|x| x == "d") {
                    std::fs::copy(e.path(), to.join(e.file_name())).map_err(|err| io(&e.path(), err))?;
                }
            }
        }
        Err(e) => notes.push(format!("dep-info at {}: {e}", out.display())),
    }
    match toolchain_listing(tc) {
        Ok(list) => write("toolchain-files.txt", list.as_bytes())?,
        Err(e) => notes.push(format!("toolchain files: {e}")),
    }
    match files_listing(sdk, &[Path::new("src")]) {
        Ok(list) => write("sdk-files.txt", list.as_bytes())?,
        Err(e) => notes.push(format!("pe-sdk files: {e}")),
    }

    let hex = |h: Option<pe_core::Hash>| h.map(|h| h.to_string()).unwrap_or_else(|| "none".into());
    let mut r = String::new();
    r.push_str("pe-logic bug bundle (docs/spec/logic.md 6.2b). Local only: nothing here was sent to the session.\n");
    r.push_str(
        "It holds this machine's absolute paths (in the error below and in deps/), which can include the user's \
         name: read it before handing it to anyone.\n",
    );
    r.push_str(&format!("reason: {:?}\nattempts: {}\n", failed.reason, failed.attempts));
    r.push_str(&format!("author_module: {author_module}\nthis machine's module: {}\n", hex(failed.module)));
    r.push_str(&format!("build identity B: {}\n", hex(b)));
    r.push_str(&format!("build service version: {BUILD_SERVICE_VERSION}\nresult version: {}\n", crate::RESULT_VERSION));
    let release = release.unwrap_or_else(|| "unknown".into());
    r.push_str(&format!("toolchain:\n  {}\n", release.replace('\n', "\n  ")));
    r.push_str(&format!("os: {} {}\ncpu: {}\n", std::env::consts::OS, std::env::consts::ARCH, cpu_name()));
    for n in &notes {
        r.push_str(&format!("not gathered: {n}\n"));
    }
    r.push_str("---- the last error ----\n");
    r.push_str(&shortened(&failed.detail, MAX_ERROR));
    r.push('\n');
    write("report.txt", r.as_bytes())?;
    Ok(dir)
}

/// How many bug bundles a machine keeps, and how many bytes of the error each holds: a script can make any number of
/// failures, with as much text as the build lets the compiler print.
pub const BUNDLES: usize = 10;
pub const MAX_ERROR: usize = 1 << 20;

/// `text`, or its first and last halves of `most` bytes, with how much was left out between them.
fn shortened(text: &str, most: usize) -> std::borrow::Cow<'_, str> {
    if text.len() <= most {
        return text.into();
    }
    let head = text.floor_char_boundary(most / 2);
    let tail = text.ceil_char_boundary(text.len() - most / 2);
    format!("{}\n[... {} bytes left out ...]\n{}", &text[..head], tail - head, &text[tail..]).into()
}

/// Deletes the oldest bundles in `into` past [`BUNDLES`], never `new`.
fn keep_newest(into: &Path, new: &Path) {
    let mut old: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(into)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("bug-") && e.path() != new)
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    old.sort();
    for (_, dir) in old.iter().take((old.len() + 1).saturating_sub(BUNDLES)) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// The value, or a note in the bundle's report saying why it is missing.
fn gathered<T>(notes: &mut Vec<String>, what: &str, r: Result<T, BuildError>) -> Option<T> {
    r.map_err(|e| notes.push(format!("{what}: {e}"))).ok()
}

/// The CPU's name as the OS reports it, or "unknown".
fn cpu_name() -> String {
    if let Some(v) = std::env::var_os("PROCESSOR_IDENTIFIER") {
        return v.to_string_lossy().into_owned();
    }
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|t| {
            t.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split(':').nth(1)).map(|v| v.trim().into())
        })
        .unwrap_or_else(|| "unknown".into())
}

/// `path size hash` for every file under each of `parts` (a file or a folder below `root`; `.pdb` files in a folder
/// left out), and `path missing` for a part that is neither, sorted, paths relative to `root` with `/` separators.
fn files_listing(root: &Path, parts: &[&Path]) -> Result<String, BuildError> {
    let mut rows = Vec::new();
    for part in parts {
        let at = root.join(part);
        if at.is_file() {
            rows.push(file_row(root, &at)?);
        } else if at.is_dir() {
            // Debug symbols are not part of a build.
            for (name, _) in tree_sizes(&at)?.into_iter().filter(|(n, _)| !n.ends_with(".pdb")) {
                rows.push(file_row(root, &at.join(&name))?);
            }
        } else {
            // A part this machine lacks shows up in a diff of two machines' listings.
            rows.push(format!("{} missing", slash_path(part)));
        }
    }
    rows.sort();
    Ok(rows.join("\n") + "\n")
}

fn file_row(root: &Path, file: &Path) -> Result<String, BuildError> {
    use std::io::Read;
    let io = |e: std::io::Error| BuildError::Io(format!("{}: {e}", file.display()));
    let mut f = std::fs::File::open(file).map_err(io)?;
    let mut h = pe_core::commit::Hasher::new("pe.logic.bundle.file");
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        h.write(&buf[..n]);
    }
    Ok(format!("{} {size} {}", slash_path(file.strip_prefix(root).unwrap_or(file)), h.finish()))
}

/// `path` with `/` between its parts, on every OS.
fn slash_path(path: &Path) -> String {
    let parts: Vec<String> = path.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    parts.join("/")
}

/// [`files_listing`] of the toolchain files a build runs, the minimal set of `iter_bench_toolchain_min.py`
/// (439.8 MiB on Windows with cargo, against 969 MiB for every file of the same folders): rustc and its own libraries
/// (`rustc_driver`, `std`, and on Linux everything directly in `lib`, LLVM's library among them), the host's
/// `rust-lld` and `gcc-ld`, and the wasm32 std. Debug symbols (`.pdb`) and tools no build runs (clippy, rustdoc,
/// llvm-tools) are left out.
fn toolchain_listing(tc: &Toolchain) -> Result<String, BuildError> {
    let sysroot = PathBuf::from(run_rustc(tc, &["--print", "sysroot"])?.trim());
    let vv = run_rustc(tc, &["-vV"])?;
    let host = vv.lines().find_map(|l| l.strip_prefix("host:")).map(str::trim).unwrap_or_default().to_owned();
    let mut parts = vec![PathBuf::from("lib/rustlib/wasm32-unknown-unknown")];
    let lib_like = |n: &str| [".dll", ".so", ".dylib"].iter().any(|x| n.ends_with(x) || n.contains(&format!("{x}.")));
    let runs = |n: &str| {
        let stem = n.strip_suffix(".exe").unwrap_or(n);
        stem == "rustc"
            || (lib_like(n)
                && ["rustc_driver-", "librustc_driver-", "std-", "libstd-"].iter().any(|p| n.starts_with(p)))
    };
    let files_in = |dir: &Path| -> Vec<String> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.ends_with(".pdb"))
            .collect()
    };
    for n in files_in(&sysroot.join("bin")) {
        if runs(&n) {
            parts.push(PathBuf::from("bin").join(n));
        }
    }
    for n in files_in(&sysroot.join("lib")) {
        if lib_like(&n) {
            parts.push(PathBuf::from("lib").join(n));
        }
    }
    if !host.is_empty() {
        let hb = PathBuf::from(format!("lib/rustlib/{host}/bin"));
        for n in files_in(&sysroot.join(&hb)) {
            if n.strip_suffix(".exe").unwrap_or(&n) == "rust-lld" {
                parts.push(hb.join(n));
            }
        }
        parts.push(hb.join("gcc-ld"));
    }
    let refs: Vec<&Path> = parts.iter().map(PathBuf::as_path).collect();
    files_listing(&sysroot, &refs)
}
