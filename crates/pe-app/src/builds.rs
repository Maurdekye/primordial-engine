//! The build service's machine side (logic.md 6.2 steps 3-4, 6.2a, 6.2b; M1's n = 2 path, @coordinator-opus; split with @engine-architect, design; api.md 7.1 with @api-eng).
//!
//! - **[`Builder`]** is a session's build service, with a folder of its own to build in ([`Slot`]). It builds a source archive with pe-logic, loads the module
//!   with the runner's engine and settings, and describes it through the runner's [`ModuleInbox`]: its metered hash and
//!   its components under V's ids, as the runner would bind them. It keeps each result by V, the archive's hash, so a
//!   check, the author's commit and the attestation build a version once (api.md 7.1). One build runs at a time, in
//!   api.md 7.1's order: the attester's builds first, then pe-api's through the [`Builds`] port (`code_check` and the
//!   `code` op), first in, first out. A queued API build whose deadline passes leaves unbuilt; a started one finishes
//!   into the cache, so a retry answers at once.
//!   - The attester's build of a commit is pe-logic's `build_for_row`: the module must be the commit's, and a failure
//!     is retried as logic.md 6.2b says (`Local` twice, the last from clean; `Mismatch` once, from clean) before this
//!     machine reports it. A failure that means 6.2b's prevention has a gap (`Failed::wants_bundle`) leaves a bug
//!     bundle in the service's `bugs` folder, saved while the build's output is still the failed build's.
//!   - An API build is the author's: past the author's margins (`AUTHOR_MAX_BUILD`, 15 s; `AUTHOR_MAX_MEMORY`,
//!     512 MiB; Q4 (b)) it is refused, cached or not. rustc's errors and its
//!     warnings about the script's own source come back as diagnostics, from pe-logic's parse of rustc's JSON.
//! - **[`Attester`]** makes one pass over a world's pending commits (`World::pending`) and its active versions
//!   (`World::modules`). For each commit or version this machine hasn't handled, it builds and checks the version and
//!   loads the module into the runner through its inbox, since every machine must hold the module at F, the author's
//!   included (logic.md 6.2 item 3). An active version needs no attestation, so it is only loaded: it is one this
//!   machine never saw pending, above all the author's own, which the author's prediction (logic.md 6.2a's option
//!   (i)) activates at the end of its commit's frame, so that no snapshot shows it pending there. Before
//!   @item:primordial-engine/m1-blocker-binding-an-activated-script-to-an-obj the pass read pending commits only, and
//!   the author's runner never held its own module. If this member is one of the commit's voters and
//!   isn't counted yet, the pass gives the `AttestBuild` to submit, or, for a build that failed after its retries, the
//!   `BuildFailed` (6.2a item 2). A module that built as the commit's but won't describe here, for a reason of this
//!   machine's, is only logged: the member holds its vote, as for a module the runner won't load.
//!   **The author's own pass loads but posts nothing:** its commit already counts as its attestation, and pe-world
//!   refuses a voter's second attestation, or a failure after it, as `Invalid`. Don't "fix" that into a post.
//! - **[`toolchain_and_sdk`]** gives the hashes a commit carries: the build identity B (logic.md 6.2b) and pe-sdk's
//!   source hash.
//!
//! A pass and a build block their thread, and a build takes seconds, so neither runs on the simulation thread. The
//! thread that calls them needs [`ModuleInbox::thread_stack`] of native stack: describing and loading a module read
//! its manifest, which runs it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pe_api::builds::{BuildRefused, Builds, Margin};
use pe_api::queue::{EditQueue, Receipt, Ticket};
use pe_logic::build::{AUTHOR_MAX_BUILD, AUTHOR_MAX_MEMORY, BuildError, FailReason, Failed, RustcMessage, Toolchain};
use pe_logic::meter::RefusalKind;
use pe_logic::runtime::{LoadError, Script};
use pe_replica::logic::{Described, ModuleInbox};
use pe_seams::world_api::{Diagnostic, DiagnosticKind, Severity};
use pe_seams::{BuildFailure, Frame, Hash, MemberKey, Version};
use pe_world::edit::{Actor, Op, Transaction};
use pe_world::script::{AssetId, tag_desc};
use pe_world::{BlobRef, ModuleRow, PendingCommit};

/// Where the build service builds (logic.md 4.2), and the author's margin.
#[derive(Clone, Debug)]
pub struct BuildConfig {
    /// The pinned toolchain, by absolute path (pe-logic's `Toolchain`).
    pub toolchain: Toolchain,
    /// pe-sdk's source folder: [`sdk`] in pe-app.
    pub sdk: PathBuf,
    /// The machine's own folder ([`build_dir`]): saved modules and bug bundles, shared by its build services, and a
    /// folder for each service's builds ([`Slot`]). A build's work folder is two below it, so keep this folder's path
    /// short: logic.md 4.1a's paths are at most 128 bytes below the work folder.
    pub dir: PathBuf,
    /// The author's time margin on an API build ([`Builds`]): `AUTHOR_MAX_BUILD`, other than in tests.
    pub margin: Duration,
}

impl BuildConfig {
    /// A configuration with the author's margin, `pe_logic::build::AUTHOR_MAX_BUILD`.
    pub fn new(toolchain: Toolchain, sdk: PathBuf, dir: PathBuf) -> BuildConfig {
        BuildConfig { toolchain, sdk, dir, margin: AUTHOR_MAX_BUILD }
    }

    /// Where bug bundles go (logic.md 6.2b): local only, for the user to hand to whoever chases the gap.
    fn bugs(&self) -> PathBuf {
        self.dir.join("bugs")
    }

    /// Where committed versions' modules are kept between runs ([`Builder`]'s saved modules).
    fn saved(&self) -> PathBuf {
        self.dir.join("modules")
    }
}

/// One build service's own folder: `<n>` in [`BuildConfig::dir`], the lowest number no other service holds, so two
/// sessions of one process (the home in the background and another domain), or two copies of the game with one identity,
/// never build in one folder. `work` in it is the work folder, and `target` the cargo target folder, kept for the next
/// service that takes the number, so its first build finds pe-sdk compiled.
///
/// The hold is the OS's lock on the file `lock` in it, which goes with the process that held it.
struct Slot {
    dir: PathBuf,
    n: u32,
    _lock: std::fs::File,
}

/// The most build services on one machine's folder at once: well over the domains one process is in
/// (`session::MAX_DOMAINS`), one joining, and those of a second copy of the game.
const SLOTS: u32 = 16;

impl Slot {
    fn take(dir: &Path) -> io::Result<Slot> {
        for n in 0..SLOTS {
            let slot = dir.join(n.to_string());
            std::fs::create_dir_all(&slot)?;
            let lock = std::fs::File::options().create(true).truncate(false).write(true).open(slot.join("lock"))?;
            match lock.try_lock() {
                Ok(()) => {
                    let slot = Slot { dir: slot, n, _lock: lock };
                    // What a service stopped half-way left here. Nothing waits for what a process still has open: the
                    // next build replaces it.
                    pe_logic::build::clear_script(&slot.work(), &slot.target(), false);
                    return Ok(slot);
                }
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        Err(io::Error::other(format!("{SLOTS} build services already use {}", dir.display())))
    }

    fn work(&self) -> PathBuf {
        self.dir.join("work")
    }

    fn target(&self) -> PathBuf {
        self.dir.join("target")
    }
}

/// Deletes the folders v0.2.1 and older built in, `work` and `target` in the machine's folder itself: nothing uses them
/// now. Best effort: on Windows, one that an older copy of the game is building in stays until the next time. On Linux it
/// goes, and that copy's build fails once.
fn drop_old_folders(dir: &Path) {
    for old in ["work", "target"] {
        let _ = std::fs::remove_dir_all(dir.join(old));
    }
}

/// The build folder of the machine whose identity seed is the file `identity`: `<its name>.b` beside it, so two
/// instances on one PC, each with its own `--identity`, share nothing (@engine-architect's Low 1 on ed51a6ac).
pub fn build_dir(identity: &Path) -> PathBuf {
    let mut name = identity.file_name().map_or_else(|| "identity".into(), |n| n.to_os_string());
    name.push(".b");
    identity.with_file_name(name)
}

/// Where this process found pe-sdk's source folder ([`sdk`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdkFrom {
    /// The `PE_SDK` variable.
    Env,
    /// A `pe-sdk` folder beside the executable: a pe-app copied to a machine without the engine's sources, such as the
    /// M1 demo's second PC (@coordinator-opus).
    BesideExe,
    /// The source tree pe-app was compiled from, `pe_logic::build::engine_sdk()`: the dev engine's.
    SourceTree,
}

impl SdkFrom {
    fn why(self) -> &'static str {
        match self {
            SdkFrom::Env => "from PE_SDK",
            SdkFrom::BesideExe => "beside the executable",
            SdkFrom::SourceTree => "the source tree this build was compiled from",
        }
    }
}

/// pe-sdk's folder from the first of: `env` (the `PE_SDK` variable; empty counts as unset, a relative path is taken
/// from the working folder), a `pe-sdk` folder beside `exe`, and the source tree pe-app was compiled from. The first
/// one present is the answer, and it must hold pe-sdk's `Cargo.toml`: one that doesn't is refused by name, never passed
/// over for the next, so a botched copy can't quietly build against another pe-sdk (@engine-architect).
/// The folder's place reaches neither a module (builds remap it to `/pe-sdk`) nor B (which hashes its files' contents).
pub fn locate_sdk(env: Option<OsString>, exe: Option<&Path>) -> Result<(PathBuf, SdkFrom), String> {
    let beside = exe.and_then(Path::parent).map(|d| d.join("pe-sdk")).filter(|d| d.exists());
    let (dir, from) = if let Some(v) = env.filter(|v| !v.is_empty()) {
        let p = PathBuf::from(v);
        (std::path::absolute(&p).unwrap_or(p), SdkFrom::Env)
    } else if let Some(dir) = beside {
        (dir, SdkFrom::BesideExe)
    } else {
        (pe_logic::build::engine_sdk(), SdkFrom::SourceTree)
    };
    if dir.join("Cargo.toml").is_file() {
        Ok((dir, from))
    } else {
        Err(format!("pe-sdk at {} ({}) holds no Cargo.toml", dir.display(), from.why()))
    }
}

/// This process's pe-sdk ([`locate_sdk`] with `PE_SDK` and the running executable), found once, so the build id and
/// the build service can't use two different folders. An error leaves this machine without a build service, as a
/// missing toolchain does.
pub fn sdk() -> &'static Result<(PathBuf, SdkFrom), String> {
    static SDK: OnceLock<Result<(PathBuf, SdkFrom), String>> = OnceLock::new();
    SDK.get_or_init(|| locate_sdk(std::env::var_os("PE_SDK"), std::env::current_exe().ok().as_deref()))
}

/// The console's start line for [`sdk`]: which pe-sdk this process builds scripts against, and why that one, an info
/// line for stdout like `session: ...`; or, as `Err`, the warning that it has none, for stderr, where pe-app's
/// `pe-app: ...` warnings go (@engine-architect's nit).
pub fn sdk_line() -> Result<String, String> {
    match sdk() {
        Ok((dir, from)) => Ok(format!("scripts: pe-sdk at {} ({})", dir.display(), from.why())),
        Err(e) => Err(format!("pe-app: scripts: no pe-sdk, so this machine builds no script: {e}")),
    }
}

/// Where this process found the Rust toolchain its build service runs ([`toolchain`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolchainFrom {
    /// A `toolchain` folder beside the executable, its programs in `toolchain/bin`: the minimal copy a kit carries
    /// (scripts/friend-kit), until D75 fetches and checks the pinned toolchain.
    BesideExe,
    /// The `CARGO` variable, which cargo sets to its own executable for what it runs: the dev engine's and the tests'.
    Cargo,
}

impl ToolchainFrom {
    fn why(self) -> &'static str {
        match self {
            ToolchainFrom::BesideExe => "beside the executable",
            ToolchainFrom::Cargo => "from CARGO",
        }
    }
}

/// The toolchain from the first of: a `toolchain` folder beside `exe` (its `bin` must hold cargo and rustc), and the
/// folder of `cargo` (the `CARGO` variable; empty counts as unset). As for pe-sdk ([`locate_sdk`]), the first one
/// present is the answer, and one that isn't a toolchain is refused by name, never passed over for the next: a kit's
/// botched copy must not quietly build with whatever cargo started the process. Its place reaches neither a module
/// (builds remap the sysroot) nor B (which hashes the compiler's release lines and the wasm32 std's files).
pub fn locate_toolchain(
    cargo: Option<OsString>,
    exe: Option<&Path>,
) -> Result<(pe_logic::build::Toolchain, ToolchainFrom), String> {
    let beside = exe.and_then(Path::parent).map(|d| d.join("toolchain")).filter(|d| d.exists());
    let (bin, from) = if let Some(dir) = beside {
        (dir.join("bin"), ToolchainFrom::BesideExe)
    } else if let Some(c) = cargo.filter(|c| !c.is_empty()) {
        let c = PathBuf::from(c);
        let dir = c.parent().map(Path::to_path_buf).ok_or(format!("CARGO ({}) has no folder", c.display()))?;
        (dir, ToolchainFrom::Cargo)
    } else {
        return Err("no toolchain folder beside the executable, and CARGO is not set".into());
    };
    pe_logic::build::Toolchain::in_bin(&bin)
        .map(|tc| (tc, from))
        .map_err(|e| format!("the toolchain at {} ({}) is refused: {e}", bin.display(), from.why()))
}

/// This process's toolchain ([`locate_toolchain`] with `CARGO` and the running executable), found once, so the build id
/// and the build service can't use two different ones. An error leaves this machine without a build service.
pub fn toolchain() -> &'static Result<(pe_logic::build::Toolchain, ToolchainFrom), String> {
    static TC: OnceLock<Result<(pe_logic::build::Toolchain, ToolchainFrom), String>> = OnceLock::new();
    TC.get_or_init(|| locate_toolchain(std::env::var_os("CARGO"), std::env::current_exe().ok().as_deref()))
}

/// The console's start line for [`toolchain`], as [`sdk_line`] is for pe-sdk: an info line, or, as `Err`, the warning
/// that this machine has no toolchain, for stderr.
pub fn toolchain_line() -> Result<String, String> {
    match toolchain() {
        Ok((tc, from)) => {
            Ok(format!("scripts: toolchain at {} ({})", tc.rustc.parent().unwrap_or(&tc.rustc).display(), from.why()))
        }
        Err(e) => Err(format!("pe-app: scripts: no toolchain, so this machine builds no script: {e}")),
    }
}

/// A version this machine built (the machine's side of api.md 7.1's `Built`).
#[derive(Clone)]
pub struct Built {
    /// The module, loaded with the runner's engine and settings, for the runner's inbox.
    pub script: Script,
    /// Its metered hash (what `CommitScript::author_module` names), its components under V's ids and its systems.
    pub described: Described,
    /// How long the build took (for the attester's build of a commit, its retries included): api.md 7.1 applies the
    /// author's margin to it.
    pub build_ms: u32,
    /// rustc's warnings about the script's own source (pe-logic's `Built.warnings`). An attester's build doesn't keep
    /// them: a version the attester built first answers an API build with none.
    pub warnings: Vec<RustcMessage>,
    /// The most memory the build's processes used together (pe-logic's `Built.peak_bytes`). `None` for an attester's
    /// build, a saved module, and where it isn't measured.
    pub peak_bytes: Option<u64>,
}

impl std::fmt::Debug for Built {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Built")
            .field("module", &self.described.module)
            .field("build_ms", &self.build_ms)
            .finish_non_exhaustive()
    }
}

/// Why a [`Builder::build`] failed: pe-logic's build, or the built module's load.
#[derive(Debug)]
pub enum BuildFail {
    Build(BuildError),
    Load(LoadError),
}

impl std::fmt::Display for BuildFail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BuildFail::Build(e) => e.fmt(f),
            BuildFail::Load(e) => write!(f, "the built module won't load: {e}"),
        }
    }
}

impl BuildFail {
    /// The failure as api.md 7.1's port answers it: the author's own error as diagnostics (rustc's messages, or
    /// pe-logic's refusal), and this machine's as `Unavailable`, never as the author's error.
    fn refused(self) -> BuildRefused {
        match self {
            BuildFail::Build(e) => match (e.reason(), &e) {
                (FailReason::Compile, BuildError::Rustc { text, diagnostics, .. }) => {
                    BuildRefused::Failed(rustc_diagnostics(diagnostics, text))
                }
                // Past every machine's limit, so past the author's margin, which is lower.
                (_, &BuildError::Cap { cap, peak }) => {
                    BuildRefused::Margin { which: Margin::Memory, measured: peak.max(cap) }
                }
                (_, BuildError::Output { .. }) => {
                    BuildRefused::Failed(vec![diagnostic(DiagnosticKind::Rustc, e.to_string())])
                }
                (_, BuildError::NotAllowed(n)) => BuildRefused::Failed(vec![Diagnostic {
                    file: Some(n.file.clone()),
                    line: Some(n.line),
                    column: Some(n.column),
                    ..diagnostic(DiagnosticKind::Manifest, n.why.clone())
                }]),
                (FailReason::Refused, _) => {
                    BuildRefused::Failed(vec![diagnostic(DiagnosticKind::Manifest, e.to_string())])
                }
                _ => BuildRefused::Unavailable(e.to_string()),
            },
            BuildFail::Load(LoadError::Refused(r)) => {
                let kind = match r.kind {
                    RefusalKind::Import => DiagnosticKind::Import,
                    RefusalKind::Feature => DiagnosticKind::Feature,
                    RefusalKind::ReservedName => DiagnosticKind::ReservedName,
                    RefusalKind::Malformed | RefusalKind::Abi => DiagnosticKind::Manifest,
                };
                BuildRefused::Failed(vec![diagnostic(kind, r.message)])
            }
            BuildFail::Load(e) => BuildRefused::Unavailable(e.to_string()),
        }
    }
}

fn diagnostic(kind: DiagnosticKind, message: String) -> Diagnostic {
    Diagnostic { kind, severity: Severity::Error, message, file: None, line: None, column: None, code: None }
}

/// The most of rustc's own output a diagnostic carries when none of its lines is in the short format.
const RAW_MAX: usize = 4096;

/// rustc's errors and warnings (api.md 7.1), from pe-logic's parse of rustc's JSON (`BuildError::Rustc`'s
/// `diagnostics`, pe-logic v11), one diagnostic each, at the first primary span. Files are as pe-logic gives them:
/// crate-relative for the script (`src/lib.rs`), `/pe-sdk/...` for pe-sdk, never this machine's folders. Notes, helps
/// and rustc's summary lines (no place, `aborting due to ...`) are left out. When no error is left (cargo failed first,
/// a linker's error), the output itself (`text`), trimmed to [`RAW_MAX`] bytes, is the one diagnostic, so the author
/// still sees why (@api-eng's Medium on 3b8bf923).
fn rustc_diagnostics(diagnostics: &[RustcMessage], text: &str) -> Vec<Diagnostic> {
    let parsed: Vec<Diagnostic> = diagnostics.iter().filter_map(rustc_diagnostic).collect();
    if parsed.iter().any(|d| d.severity == Severity::Error) {
        return parsed;
    }
    let raw = text.trim();
    let mut end = raw.len().min(RAW_MAX);
    while !raw.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = vec![diagnostic(DiagnosticKind::Rustc, raw[..end].to_string())];
    out.extend(parsed);
    out
}

/// One of rustc's messages as a diagnostic: an error (an internal compiler error included) or a warning with a place,
/// or an error with none; anything else is `None`.
fn rustc_diagnostic(m: &RustcMessage) -> Option<Diagnostic> {
    let severity = if m.level.starts_with("error") {
        Severity::Error
    } else if m.level == "warning" {
        Severity::Warning
    } else {
        return None;
    };
    let at = m.spans.first();
    if at.is_none() && (severity == Severity::Warning || m.message.starts_with("aborting due to")) {
        return None;
    }
    Some(Diagnostic {
        kind: DiagnosticKind::Rustc,
        severity,
        message: m.message.clone(),
        file: at.map(|s| s.file.clone()),
        line: at.map(|s| s.line),
        column: at.map(|s| s.column),
        code: m.code.clone(),
    })
}

/// One build at a time, in api.md 7.1's order: the attester's builds first, then the API's, first in, first out.
#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    turn: Condvar,
}

#[derive(Default)]
struct GateState {
    busy: bool,
    /// The attester's builds waiting: they go before any API build.
    attesting: usize,
    /// The API builds waiting, by ticket, in their order of arrival.
    api: VecDeque<u64>,
    next: u64,
}

/// A turn at the build service: its build runs while it is held.
struct Turn<'a>(&'a Gate);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.lock().busy = false;
        self.0.turn.notify_all();
    }
}

impl Gate {
    fn lock(&self) -> MutexGuard<'_, GateState> {
        // Every change to the state is whole within one lock, so a thread that panicked left it consistent.
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The attester's turn: after the build in progress, and before any API build.
    fn attester(&self) -> Turn<'_> {
        let mut g = self.lock();
        g.attesting += 1;
        while g.busy {
            g = self.turn.wait(g).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        g.attesting -= 1;
        g.busy = true;
        Turn(self)
    }

    /// An API build's turn: after every attester build waiting and the API builds that came before it. `None` once
    /// `deadline` passes first, and the build leaves the queue. Without a deadline it waits as long as it takes.
    fn api(&self, deadline: Option<Instant>) -> Option<Turn<'_>> {
        let mut g = self.lock();
        let me = g.next;
        g.next += 1;
        g.api.push_back(me);
        loop {
            if !g.busy && g.attesting == 0 && g.api.front() == Some(&me) {
                g.api.pop_front();
                g.busy = true;
                return Some(Turn(self));
            }
            let Some(deadline) = deadline else {
                g = self.turn.wait(g).unwrap_or_else(|poisoned| poisoned.into_inner());
                continue;
            };
            let now = Instant::now();
            if now >= deadline {
                g.api.retain(|&t| t != me);
                drop(g);
                self.turn.notify_all();
                return None;
            }
            g = self.turn.wait_timeout(g, deadline - now).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
    }
}

/// The build service (module doc).
pub struct Builder {
    config: BuildConfig,
    /// Its own folder to build in, held for as long as it lives.
    slot: Slot,
    inbox: ModuleInbox,
    ids: (Hash, Hash),
    /// Each version built, by V ([`Cache`]).
    built: Mutex<Cache<Built>>,
    gate: Gate,
    /// Kills the builds in flight at a session change ([`Builder::cancel`]).
    kill: pe_logic::build::BuildKill,
    /// Called before a module goes to the runner ([`Builder::before_run`]).
    before_run: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// The manifests of the modules it built lately, by module hash, for their commit's `order` lines.
    manifests: Mutex<Vec<(Hash, Arc<pe_logic::manifest::Manifest>)>>,
}

/// How many versions the build cache keeps.
const CACHED: usize = 16;

/// Marks a saved module used now, so pruning drops the least recently used first. Best effort.
fn touch(path: &std::path::Path) {
    if let Ok(f) = std::fs::File::options().write(true).open(path) {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
}

/// How many committed versions' modules the service keeps on disk ([`Builder`]'s saved modules): the least recently
/// used go first. Two full domains' (`MAX_SCRIPTS` each), so a domain whose scripts all start at its opening finds them.
const SAVED: usize = 2 * pe_world::script::MAX_SCRIPTS;

/// How a saved module's file name ends.
const SAVED_EXT: &str = ".metered";

/// The versions built, by V: at most [`CACHED`], the least recently used dropped first. Each holds a compiled module,
/// and an agent iterating with `code_check` builds a new V each time, so the cache can't keep every one; a dropped
/// version is built again when asked (@engine-architect's Low 2 on 6700586b).
struct Cache<T> {
    by_v: BTreeMap<Hash, T>,
    /// The cached versions, least recently used first.
    used: VecDeque<Hash>,
}

impl<T> Default for Cache<T> {
    fn default() -> Self {
        Cache { by_v: BTreeMap::new(), used: VecDeque::new() }
    }
}

impl<T: Clone> Cache<T> {
    fn get(&mut self, v: &Hash) -> Option<T> {
        let b = self.by_v.get(v).cloned();
        if b.is_some() {
            self.touch(*v);
        }
        b
    }

    fn insert(&mut self, v: Hash, b: T) {
        self.by_v.insert(v, b);
        self.touch(v);
        while self.by_v.len() > CACHED {
            let Some(old) = self.used.pop_front() else { break };
            self.by_v.remove(&old);
        }
    }

    fn touch(&mut self, v: Hash) {
        self.used.retain(|u| *u != v);
        self.used.push_back(v);
    }
}

impl Builder {
    /// A builder that loads and describes modules with `inbox`'s runner, which decides their hashes.
    pub fn new(config: BuildConfig, inbox: ModuleInbox) -> Result<Builder, BuildError> {
        let ids = toolchain_and_sdk(&config.toolchain, &config.sdk)?;
        let slot = Slot::take(&config.dir).map_err(|e| BuildError::Io(format!("{}: {e}", config.dir.display())))?;
        // Not waited for: there may be a hundred megabytes of them.
        let dir = config.dir.clone();
        let _ = std::thread::Builder::new().name("pe-old-builds".into()).spawn(move || drop_old_folders(&dir));
        let kill = pe_logic::build::BuildKill::new();
        let manifests = Mutex::new(Vec::new());
        let built = Mutex::new(Cache::default());
        let before_run = std::sync::OnceLock::new();
        Ok(Builder { config, slot, inbox, ids, built, gate: Gate::default(), kill, before_run, manifests })
    }

    /// Calls `f` before each module the attester built or found goes to the runner, from where a script can run here (the
    /// first given wins).
    pub fn before_run(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.before_run.set(Box::new(f));
    }

    /// Hands the runner a module.
    fn hand_over(&self, inbox: &ModuleInbox, script: Script) -> Result<(), String> {
        if let Some(f) = self.before_run.get() {
            f();
        }
        inbox.load_script(script).map(|_| ()).map_err(|e| e.to_string())
    }

    /// Kills every build in flight, cargo's whole process tree with it, and every build asked for from now on, so the
    /// attester's stop doesn't wait out a build (pe-app's session change; app.md 4.1). A killed attester build posts
    /// nothing: it answers [`RowFail::Held`].
    pub fn cancel(&self) {
        self.kill.kill();
    }

    /// This machine's toolchain and SDK hashes, as a `CommitScript` carries them ([`toolchain_and_sdk`]).
    pub fn ids(&self) -> (Hash, Hash) {
        self.ids
    }

    /// The version `archive` holds (V is its hash), built as the build service builds it, or what an earlier build of
    /// it gave. A failure is not kept: the next call builds again. Blocks for the build, which takes seconds, and goes
    /// before any API build.
    pub fn build(&self, archive: &[u8]) -> Result<Built, BuildFail> {
        // Before any module built earlier answers, as in every way in here: a script an older version of the game built
        // is held to this one's rules.
        pe_logic::build::check_archive(archive).map_err(BuildFail::Build)?;
        let v = version_of(archive);
        if let Some(b) = self.cached(&v) {
            return Ok(b);
        }
        let _turn = self.gate.attester();
        self.build_in_turn(archive, v)
    }

    /// The attester's build of commit `p`'s version (logic.md 6.2 step 3, 6.2b): pe-logic's `build_for_row`, whose
    /// module must be the commit's `author_module`, with its retries, and whose components, the tag among them, must be
    /// the commit's. A build this machine already has with that module answers at once. `attested_by_another`: whether
    /// a member other than this one has built the version (the author, or another attester), which decides whether a
    /// failure is bundled ([`RowFail::Failed`]).
    pub fn build_for_row(
        &self,
        archive: &[u8],
        p: &PendingCommit,
        attested_by_another: bool,
    ) -> Result<Built, RowFail> {
        self.build_checked(archive, p.author_module, |b| components_match(b, p), attested_by_another)
    }

    /// A joiner's build of one of the world's scripts before it is admitted (app.md 4): the same build, whose module must
    /// be the session's `module`, kept in the cache and saved, so the attester and the runner find it once the joiner
    /// holds the world. The components are checked then, against the imported rows.
    pub fn prebuild(&self, archive: &[u8], module: Hash) -> Result<(), crate::net::PrebuildFail> {
        self.build_checked(archive, module, |_| true, true).map(|_| ()).map_err(|f| match f {
            RowFail::Failed { failed, .. } => {
                crate::net::PrebuildFail { reason: format!("{:?}", failed.reason), detail: failed.detail }
            }
            RowFail::Held(why) => crate::net::PrebuildFail { reason: "Local".into(), detail: why },
        })
    }

    /// The build of active version `row`, which this machine never saw pending (the author's own under its
    /// prediction, module doc): the same build and checks as a pending commit's, by a member other than this one.
    pub fn build_for_active(&self, archive: &[u8], row: &ModuleRow) -> Result<Built, RowFail> {
        self.build_checked(archive, row.author_module, |b| active_components_match(b, row), true)
    }

    /// The build of a saved domain's script, to start it again under its old id ([`crate::starting`]): the module this
    /// machine kept from when it last ran, else a build among the API's, however long it takes. Kept on disk like any
    /// committed version. `Err` says why not, in a line for the script's page.
    pub fn build_saved(&self, archive: &[u8]) -> Result<crate::starting::Module, String> {
        let first_line = |e: String| format!("{BUILD_FAILED_HERE}: {}", e.lines().next().unwrap_or_default());
        pe_logic::build::check_archive(archive).map_err(|e| first_line(e.to_string()))?;
        let v = version_of(archive);
        let b = match self.cached(&v).or_else(|| self.load_kept(&v)) {
            Some(b) => b,
            None => {
                let _turn = self.gate.api(None).expect("a build without a deadline gets its turn");
                self.build_in_turn(archive, v).map_err(|e| first_line(e.to_string()))?
            }
        };
        self.inbox.trial_bind(&b.script, &v).map_err(|why| format!("it won't bind: {why}"))?;
        self.keep(v, &b);
        self.save(&v, &b);
        let mut components: Vec<_> = b.described.components.iter().map(|c| c.id()).collect();
        components.push(tag_desc(&v).id());
        components.sort();
        Ok(crate::starting::Module { module: b.described.module, ids: self.ids, components, local: b.described.local })
    }

    /// The native stack a thread that builds needs ([`ModuleInbox::thread_stack`]).
    pub(crate) fn thread_stack(&self) -> usize {
        self.inbox.thread_stack()
    }

    /// pe-logic's `build_for_row` of `archive`, whose module must be `author_module` and whose components, with the
    /// version's tag, must be the record's (`matches`).
    fn build_checked(
        &self,
        archive: &[u8],
        author_module: Hash,
        matches: impl Fn(&Built) -> bool,
        attested_by_another: bool,
    ) -> Result<Built, RowFail> {
        // Before a module from memory or disk answers. Nothing was built, so there is nothing to bundle.
        if let Err(e) = pe_logic::build::check_archive(archive) {
            let failed = Failed { reason: e.reason(), module: None, attempts: 1, detail: e.to_string() };
            return Err(RowFail::Failed { failed, bundle: None });
        }
        let v = version_of(archive);
        let theirs = |b: &Built| b.described.module == author_module;
        if let Some(b) = self.cached(&v).filter(theirs).filter(|b| matches(b)) {
            self.save(&v, &b);
            return Ok(b);
        }
        let _turn = self.gate.attester();
        // From here to the return, this turn holds the build's output, so a bug bundle sees the failed build's.
        let fail = |failed: Failed| self.failed(failed, archive, author_module, attested_by_another);
        if let Some(b) = self.cached(&v).filter(theirs) {
            self.save(&v, &b);
            return if matches(&b) { Ok(b) } else { Err(fail(components_differ(true))) };
        }
        if let Some(b) = self.load_saved(&v, author_module) {
            self.keep(v, &b);
            return if matches(&b) { Ok(b) } else { Err(fail(components_differ(true))) };
        }
        let (c, inbox) = (&self.config, &self.inbox);
        let started = Instant::now();
        let script = self.kill.hold(|| {
            pe_logic::build::build_for_row(
                &c.toolchain,
                archive,
                &c.sdk,
                &self.slot.work(),
                &self.slot.target(),
                inbox.engine(),
                inbox.settings(),
                author_module,
            )
        });
        // Killed at a session change: no `BuildFailed` and no bundle, since the failure is this machine's leaving.
        if self.kill.killed() {
            self.clear();
            return Err(RowFail::Held(pe_logic::build::KILLED.into()));
        }
        let script = script.map_err(fail)?;
        let build_ms = millis(started.elapsed());
        let described = inbox.describe_script(&script, &v).map_err(|e| match describe_failed(e) {
            Ok(failed) => fail(failed),
            Err(why) => {
                self.clear();
                RowFail::Held(why)
            }
        })?;
        let b = Built { script, described, build_ms, warnings: Vec::new(), peak_bytes: None };
        self.keep(v, &b);
        if theirs(&b) {
            self.save(&v, &b);
        }
        if matches(&b) { Ok(b) } else { Err(fail(components_differ(false))) }
    }

    /// The file that keeps version `v`'s module `module`, built with this machine's toolchain and SDK. Saved modules
    /// (joiner archives, piece 3): a committed version this machine built once loads from disk on a later run, so a
    /// rejoin, a restart or a merge's replay doesn't build it again. Only committed versions are saved (a pending
    /// commit's or an active row's module), never an API build's, so an agent iterating with `code_check` adds nothing.
    /// A saved module is still this machine's own build (D11), and it loads only if its bytes hash to the version's
    /// agreed module (`Script::load_metered`), so a damaged file is built again.
    fn saved_path(&self, v: &Hash, module: &Hash) -> PathBuf {
        self.config.saved().join(format!("{}{module}{SAVED_EXT}", self.saved_prefix(v)))
    }

    /// How the names of version `v`'s saved modules begin; the module's hash follows.
    fn saved_prefix(&self, v: &Hash) -> String {
        let key = [v.0, self.ids.0.0, self.ids.1.0].concat();
        let hash = Hash::of("pe.app.saved-module", &key).to_string();
        format!("{}-", &hash[..16])
    }

    /// Version `v`'s saved module, whichever this machine built: for a script nothing names the module of.
    fn load_kept(&self, v: &Hash) -> Option<Built> {
        let prefix = self.saved_prefix(v);
        std::fs::read_dir(self.config.saved()).ok()?.flatten().find_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let hex = name.strip_prefix(&prefix)?.strip_suffix(SAVED_EXT)?;
            let bytes: Option<Vec<u8>> =
                (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok()).collect();
            self.load_saved(v, Hash(bytes?.try_into().ok()?))
        })
    }

    /// Version `v`'s saved module, if this machine kept one that is `module` ([`Builder::saved_path`]).
    fn load_saved(&self, v: &Hash, module: Hash) -> Option<Built> {
        let path = self.saved_path(v, &module);
        let bytes = std::fs::read(&path).ok()?;
        let Ok(script) = Script::load_metered(self.inbox.engine(), self.inbox.settings(), &bytes, module) else {
            // Damaged, or not this module: dropped, so the build that follows saves its own.
            let _ = std::fs::remove_file(&path);
            return None;
        };
        let described = self.inbox.describe_script(&script, v).ok()?;
        touch(&path);
        Some(Built { script, described, build_ms: 0, warnings: Vec::new(), peak_bytes: None })
    }

    /// Keeps `b`'s module on disk ([`Builder::saved_path`]), at most [`SAVED`] of them, the least recently used
    /// dropped first (a load or a save of one already kept marks it used). Best effort: a module that can't be
    /// written is built again next time.
    fn save(&self, v: &Hash, b: &Built) {
        let path = self.saved_path(v, &b.described.module);
        if path.exists() {
            touch(&path);
            return;
        }
        let dir = self.config.saved();
        // Per service, so two of them, in one process or two, never write one temporary file (@shader-reviewer).
        let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), self.slot.n));
        let written = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&tmp, &b.script.metered))
            .and_then(|()| std::fs::rename(&tmp, &path));
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { return };
        let mut saved: Vec<(std::time::SystemTime, PathBuf)> = (entries.flatten())
            .filter(|e| e.path().extension().is_some_and(|x| x == "metered"))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        saved.sort();
        for (_, old) in saved.iter().take(saved.len().saturating_sub(SAVED)) {
            let _ = std::fs::remove_file(old);
        }
    }

    /// `failed` as [`RowFail::Failed`], with a bug bundle when it wants one (6.2b). Call it in the attester's turn,
    /// while the build's output is still the failed build's: the bundle copies its module and dep-info.
    fn failed(&self, failed: Failed, archive: &[u8], author_module: Hash, attested_by_another: bool) -> RowFail {
        let c = &self.config;
        let bundle = failed.wants_bundle(attested_by_another).then(|| {
            pe_logic::build::save_bug_bundle(
                &c.toolchain,
                &c.bugs(),
                archive,
                author_module,
                &failed,
                &c.sdk,
                &self.slot.target(),
            )
            .map_err(|e| e.to_string())
        });
        self.clear();
        RowFail::Failed { failed, bundle }
    }

    /// Deletes what the last build left ([`pe_logic::build::clear_script`]), in the turn of a build that failed.
    fn clear(&self) {
        pe_logic::build::clear_script(&self.slot.work(), &self.slot.target(), true);
    }

    /// A build in a turn the caller holds; one that finished while the caller waited for it answers.
    fn build_in_turn(&self, archive: &[u8], v: Hash) -> Result<Built, BuildFail> {
        if let Some(b) = self.cached(&v) {
            return Ok(b);
        }
        self.build_new(archive, v).inspect_err(|_| self.clear())
    }

    fn build_new(&self, archive: &[u8], v: Hash) -> Result<Built, BuildFail> {
        let c = &self.config;
        let started = Instant::now();
        let out = self
            .kill
            .hold(|| {
                let (work, target) = (self.slot.work(), self.slot.target());
                pe_logic::build::build_archive_reporting(&c.toolchain, archive, &c.sdk, &work, &target)
            })
            .map_err(BuildFail::Build)?;
        let build_ms = millis(started.elapsed());
        let script = Script::load(self.inbox.engine(), self.inbox.settings(), &out.wasm).map_err(BuildFail::Load)?;
        let described = self.inbox.describe_script(&script, &v).map_err(BuildFail::Load)?;
        let b = Built { script, described, build_ms, warnings: out.warnings, peak_bytes: out.peak_bytes };
        self.keep(v, &b);
        Ok(b)
    }

    fn cached(&self, v: &Hash) -> Option<Built> {
        self.lock_built().get(v)
    }

    fn keep(&self, v: Hash, b: &Built) {
        self.lock_built().insert(v, b.clone());
    }

    fn lock_built(&self) -> MutexGuard<'_, Cache<Built>> {
        // Every change to the cache is whole within one lock.
        self.built.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Builds for Builder {
    fn uses(&self, asset: [u8; 32], inputs: &pe_seams::replica::OrderInputs) -> Vec<([u8; 32], bool)> {
        crate::order_notes::uses(asset, inputs)
    }

    /// The `order` lines for a module this builder built (crate::order_notes): its own components under the ids the
    /// build gave them, the engine's by the world's table, another script's as the runner would bind them.
    fn order_notes(
        &self,
        built: &pe_api::builds::Built,
        replaces: Option<[u8; 32]>,
        inputs: &pe_seams::replica::OrderInputs,
        snap: &pe_world::WorldSnapshot,
    ) -> Vec<Diagnostic> {
        let manifest = (self.manifests.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter())
            .find(|(h, _)| *h == built.module)
            .map(|(_, m)| m.clone());
        let Some(manifest) = manifest else { return Vec::new() };
        let owners = pe_replica::logic::Modules::new(snap.modules(), snap.idle_scripts());
        let theirs = pe_replica::logic::others(&manifest, Some(owners), snap.registry());
        let ids = crate::order_notes::ids_of(&manifest, &built.components, &theirs);
        crate::order_notes::notes(&manifest, ids, built.module, replaces, inputs, snap)
    }

    /// An author's build (api.md 7.1): after the attester's builds and the API builds before it, and refused past the
    /// author's time margin, cached or not. The margin is for scripts people write: the game's own ([`ships_with_us`])
    /// has none, or a slow PC could never play it. rustc's warnings about the script's own source come back with it.
    fn build(&self, archive: &[u8], deadline: Instant) -> Result<pe_api::builds::Built, BuildRefused> {
        pe_logic::build::check_archive(archive).map_err(|e| BuildFail::Build(e).refused())?;
        let v = version_of(archive);
        let b = match self.cached(&v) {
            Some(b) => b,
            None => {
                let _turn = self.gate.api(Some(deadline)).ok_or(BuildRefused::Timeout)?;
                // Describing the module reads its manifest, which runs it, so the build runs on a thread with the
                // inbox's stack, never on the API worker's (pe-mcp's blocking pool has 2 MiB, and a guest may use up
                // to its wasm stack; @engine-architect's Medium on 6700586b).
                let built = std::thread::scope(|s| {
                    let job = std::thread::Builder::new()
                        .name("pe-build".into())
                        .stack_size(self.inbox.thread_stack())
                        .spawn_scoped(s, || self.build_in_turn(archive, v));
                    match job {
                        Ok(h) => h.join().map_err(|_| BuildRefused::Unavailable("the build thread panicked".into())),
                        Err(e) => Err(BuildRefused::Unavailable(format!("the build thread did not start: {e}"))),
                    }
                })?;
                built.map_err(BuildFail::refused)?
            }
        };
        if u128::from(b.build_ms) > self.config.margin.as_millis() && !ships_with_us(&v) {
            return Err(BuildRefused::Margin { which: Margin::Time, measured: u64::from(b.build_ms) });
        }
        if let Some(measured) = b.peak_bytes.filter(|p| *p > AUTHOR_MAX_MEMORY) {
            return Err(BuildRefused::Margin { which: Margin::Memory, measured });
        }
        // The author's own check that the module will bind once committed, so one that would never run is refused with
        // the reason (F5: the M1 recording's lamp listed no `Light` and never ran). Only here, never in the attester's
        // check: in M1 binding isn't part of what is attested (@fable-reviewer). The bind calls the
        // module, so it runs on a thread with the inbox's stack, as the build does.
        let binds = std::thread::scope(|s| {
            let job = std::thread::Builder::new()
                .name("pe-bind".into())
                .stack_size(self.inbox.thread_stack())
                .spawn_scoped(s, || self.inbox.trial_bind(&b.script, &v));
            match job {
                Ok(h) => h.join().map_err(|_| BuildRefused::Unavailable("the bind check's thread panicked".into())),
                Err(e) => Err(BuildRefused::Unavailable(format!("the bind check's thread did not start: {e}"))),
            }
        })?;
        if let Err(why) = binds {
            return Err(BuildRefused::Failed(vec![diagnostic(
                DiagnosticKind::Manifest,
                format!("it won't bind: {why}"),
            )]));
        }
        // The world would refuse the commit as `Invalid`, with no reason the author could act on.
        if let Some(why) = pe_world::per_player::too_long(&b.described.components, &b.described.modes) {
            return Err(BuildRefused::Failed(vec![diagnostic(DiagnosticKind::Manifest, why)]));
        }
        let (toolchain, sdk) = self.ids;
        // The version's tag with the module's own components: pe-api registers exactly these under the commit, and
        // pe-world refuses a `Register` without exactly one tag (world-model.md 7.9), so without it every live `code`
        // op was refused `Invalid` (@iter-bench's c-to-F probe, 2026-11-17).
        {
            let mut m = self.manifests.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            m.retain(|(h, _)| *h != b.described.module);
            m.push((b.described.module, b.described.manifest.clone()));
            let over = m.len().saturating_sub(CACHED);
            m.drain(..over);
        }
        let mut components = b.described.components;
        components.push(tag_desc(&v));
        Ok(pe_api::builds::Built {
            module: b.described.module,
            toolchain,
            sdk,
            components,
            modes: b.described.modes,
            local: b.described.local,
            systems: b.described.systems,
            warnings: b.warnings.iter().filter_map(rustc_diagnostic).collect(),
            build_ms: b.build_ms,
            peak_bytes: b.peak_bytes,
        })
    }
}

/// What a built module that won't describe means (logic.md 6.2a item 2). A manifest that won't read, or a component
/// that won't take an id, is the module's own fault, the same on every machine: `Refused` (@engine-architect's Low 1 on
/// 6700586b). Anything else is this machine's own, and describing again in this process is unlikely to clear it, so
/// it's no `BuildFailed`, which would cost the member the session if the version activates (Q2a): the member holds
/// its vote, and `Err` says why (@vdw-physics, @iter-bench).
fn describe_failed(e: LoadError) -> Result<Failed, String> {
    match e {
        LoadError::Refused(_) => {
            let detail = format!("the built module won't describe: {e}");
            Ok(Failed { reason: FailReason::Refused, module: None, attempts: 1, detail })
        }
        e => Err(format!("the built module won't describe here: {e}")),
    }
}

/// Whether `b`'s components, with the version's tag, are commit `p`'s.
fn components_match(b: &Built, p: &PendingCommit) -> bool {
    let mut ids: Vec<_> = b.described.components.iter().map(|c| c.id()).collect();
    ids.push(tag_desc(&p.v()).id());
    ids.sort();
    // The declared per-player modes too (logic.md 7.4): a mismatch is a description mismatch, the same reason. So is
    // a local script's module, since only a shared script's commit is ever pending (7.5).
    ids == p.components && b.described.modes == p.modes && !b.described.local
}

/// Whether `b`'s components, with the version's tag, are active version `row`'s, and its kind (logic.md 7.5).
fn active_components_match(b: &Built, row: &ModuleRow) -> bool {
    let mut ids: Vec<_> = b.described.components.iter().map(|c| c.id()).collect();
    ids.push(tag_desc(&row.v()).id());
    ids.sort();
    ids == row.components && b.described.local == row.local
}

/// Components that differ from the commit's, with the module the author's. One module under one V declares the same
/// components on every machine, so this is the commit's own fault or the same module describing differently on two
/// machines: `Refused`, the same everywhere (6.2a item 2; @iter-bench's Low 2 on builds-port), and bundled when another
/// member built the version, since in M1, with every member trusted, the second is the likelier (@engine-architect's
/// Low 1 on app-b-r0). `cached`: the module came from the cache, so nothing was built in this turn and a bug bundle's
/// dep-info is the last build's, maybe another version's; the detail, which the bundle's report carries, says so
/// (@engine-architect's nit on app-b-r1).
fn components_differ(cached: bool) -> Failed {
    let mut detail =
        "the module's components differ from the commit's, or its declared per-player modes or its kind (local or shared) do"
            .to_string();
    if cached {
        detail.push_str(
            " (the module came from this machine's build cache: nothing was built for this check, so a bug bundle's \
             deps/ are the last build's, maybe another version's)",
        );
    }
    Failed { reason: FailReason::Refused, module: None, attempts: 1, detail }
}

fn version_of(archive: &[u8]) -> Hash {
    Hash(BlobRef::of(archive).hash)
}

/// Whether version `v` is a script that comes with the game: the tower game's, exactly as this build carries it.
fn ships_with_us(v: &Hash) -> bool {
    static TOWER: OnceLock<Hash> = OnceLock::new();
    *v == *TOWER.get_or_init(|| version_of(&crate::tower::archive()))
}

fn millis(d: Duration) -> u32 {
    u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
}

/// The toolchain and SDK hashes a `CommitScript` carries and an attester compares with its own (logic.md 6.2 step 3,
/// D75): the build identity B (`pe_logic::build::build_identity`: the toolchain's release and wasm32 std, pe-sdk, the
/// service's data and versions), the same B pe-app's session `BUILD` carries, and pe-sdk's sources packed as a
/// script's are (`pe_logic::build::pack`). B covers pe-sdk already; its own hash names it apart in a commit. Two
/// machines with one toolchain and one engine build give the same pair. The module's hash is the comparison that
/// decides; these refuse a mismatched build early.
pub fn toolchain_and_sdk(toolchain: &Toolchain, sdk: &Path) -> Result<(Hash, Hash), BuildError> {
    let b = pe_logic::build::build_identity(toolchain, sdk)?;
    Ok((b, Hash::of("pe.app.sdk", &pe_logic::build::pack(sdk)?)))
}

/// The transaction that attests this machine's build of version `v` of `asset` into `module`: `Op::AttestBuild`, the
/// only op of its transaction (logic.md 6.2a). The member's machine makes it for the member, so its actor is the
/// person's; pe-api's machine lane (api.md 7.1) is how it reaches the edit queue.
pub fn attestation(asset: AssetId, v: Hash, module: Hash) -> Transaction {
    machine_entry(Op::AttestBuild { script: asset, version: v, module })
}

/// The transaction that reports this machine's failed build of version `v` of `asset` (logic.md 6.2a item 2):
/// `Op::BuildFailed` alone, with its reason, this machine's toolchain and SDK hashes (`ids`) and, for a `Mismatch`,
/// the module hash it built. Never compiler output, which can carry local paths. Made and sent as [`attestation`] is.
pub fn build_failed(
    asset: AssetId,
    v: Hash,
    reason: BuildFailure,
    ids: (Hash, Hash),
    module: Option<Hash>,
) -> Transaction {
    machine_entry(Op::BuildFailed { script: asset, version: v, reason, toolchain: ids.0, sdk: ids.1, module })
}

fn machine_entry(op: Op) -> Transaction {
    Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: None,
        preconditions: Vec::new(),
        ops: vec![op],
        blobs: Vec::new(),
    }
}

/// An attestation to submit, with the commit it attests: its edit queue receipt goes back to [`Attester::posted`].
#[derive(Clone, Debug, PartialEq)]
pub struct Attest {
    pub asset: AssetId,
    /// The commit: its entry and op.
    pub version: Version,
    pub tx: Transaction,
}

/// A `BuildFailed` to submit, with the commit it reports on (logic.md 6.2a item 2).
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub asset: AssetId,
    /// The commit: its entry and op.
    pub version: Version,
    pub reason: BuildFailure,
    pub tx: Transaction,
}

/// How [`Attester::not_running`] begins the reason of a script whose build failed on this machine: pe-api shows it,
/// and the simulation thread tells pe-diverge ([`crate::api::ApiShared::builds_failed_here`]).
pub const BUILD_FAILED_HERE: &str = "its build here failed";

/// What one [`Attester::pass`] did.
#[derive(Debug, Default)]
pub struct Pass {
    /// The versions whose modules it loaded into the runner, as (asset, V).
    pub loaded: Vec<(AssetId, Hash)>,
    /// The attestations to submit.
    pub attest: Vec<Attest>,
    /// The failures to report: this voter's builds that failed after their retries.
    pub failures: Vec<Failure>,
    /// What went wrong, as (asset, V, why), for this machine's log: every failure, reported or not. The text can name
    /// local paths, so it never leaves the machine.
    pub failed: Vec<(AssetId, Hash, String)>,
}

/// One machine's attester (module doc).
pub struct Attester {
    me: MemberKey,
    /// The commits handled, by asset and commit (its entry and op): a version committed again after a void is a new
    /// commit, built from the cache and attested again.
    done: BTreeSet<(AssetId, Version)>,
    /// This machine's attestations whose fate isn't known yet, with the stamp each got.
    posted: BTreeMap<(AssetId, Version), Frame>,
    /// The versions, by asset and V, whose modules it loaded into the runner, and why the others it handled failed:
    /// what [`Attester::not_running`] reports.
    loaded: BTreeSet<(AssetId, Hash)>,
    failed: BTreeMap<(AssetId, Hash), String>,
}

impl Attester {
    /// The attester of this machine's member `me`.
    pub fn new(me: MemberKey) -> Attester {
        Attester {
            me,
            done: BTreeSet::new(),
            posted: BTreeMap::new(),
            loaded: BTreeSet::new(),
            failed: BTreeMap::new(),
        }
    }

    /// The active versions whose module this machine hasn't loaded into its runner, as (asset, the first frame the
    /// version runs in: the row's `activate_at`, F + 1, why): the scripts this machine can't run (S6's
    /// `scripts_not_running`, with no object; @coordinator-opus). Why is the first line of the build's failure, never a local path, or that the module isn't
    /// built here yet. A script whose module is loaded but won't bind isn't here: the runner knows that one (logged by
    /// pe-replica's runner only as a count, `ReplicaImpl::script_counts`).
    pub fn not_running(&self, active: &BTreeMap<AssetId, ModuleRow>) -> Vec<(AssetId, Frame, String)> {
        let mut out = Vec::new();
        for (&asset, row) in active {
            let key = (asset, row.v());
            if self.loaded.contains(&key) {
                continue;
            }
            let why = match self.failed.get(&key) {
                Some(f) => format!("{BUILD_FAILED_HERE}: {}", f.lines().next().unwrap_or_default()),
                None => "its module isn't built on this machine yet".to_string(),
            };
            out.push((asset, row.activate_at, why));
        }
        out
    }

    /// Records the stamp the edit queue gave this machine's attestation of `asset`'s commit `version` (its receipt),
    /// so that [`Attester::reposts`] can tell when its fate is final.
    pub fn posted(&mut self, asset: AssetId, version: Version, stamp: Frame) {
        self.posted.insert((asset, version), stamp);
    }

    /// The attestations to post again (api.md 7.1; @design-reviewer). The rule is state-based. Once
    /// `final_frame` has passed an attestation's stamp (S5: an entry stamped below it is final), `agreed`, the final
    /// snapshot's pending commits, has decided it. If its commit is still pending there, not voided, and this member
    /// still isn't counted, the attestation was voided or dropped, whatever the cause. It's posted again while the
    /// commit's deadline D is ahead of `now`. At n = 2 (q = 2), one late-voided attestation would otherwise leave a
    /// good commit `Unattested` at D. An attestation is forgotten once its commit is decided (activated, voided,
    /// replaced or past D), or once posted again, until the new post's receipt records it. One counted is still
    /// watched while its commit is pending: a late entry re-run in below the final frame (v0.1.3, S5 v1.13) can
    /// correct the final state so that it isn't counted after all, and it is then posted again.
    pub fn reposts(
        &mut self,
        now: Frame,
        final_frame: Frame,
        agreed: &BTreeMap<AssetId, PendingCommit>,
    ) -> Vec<Attest> {
        let (me, mut again) = (self.me, Vec::new());
        self.posted.retain(|&(asset, version), stamp| {
            if stamp.0 >= final_frame.0 {
                return true;
            }
            let Some(p) = agreed.get(&asset).filter(|p| p.version == version && p.void.is_none()) else {
                return false;
            };
            if now.0 >= p.deadline.0 {
                return false;
            }
            if p.attested.iter().any(|(k, _)| *k == me) {
                return true;
            }
            again.push(Attest { asset, version, tx: attestation(asset, p.v(), p.author_module) });
            false
        });
        again
    }

    /// The modules a pass over `pending` and `active` would build, by script and version.
    fn due(
        &self,
        pending: &BTreeMap<AssetId, PendingCommit>,
        active: &BTreeMap<AssetId, ModuleRow>,
        blob: impl Fn(&BlobRef) -> Option<Arc<[u8]>>,
    ) -> BTreeMap<(AssetId, Hash), Hash> {
        let mut modules = BTreeMap::new();
        for (&asset, p) in pending {
            if p.void.is_none() && !self.done.contains(&(asset, p.version)) && blob(&p.source).is_some() {
                modules.insert((asset, p.v()), p.author_module);
            }
        }
        for (&asset, row) in active {
            if !self.done.contains(&(asset, row.version)) && blob(&row.source).is_some() {
                modules.insert((asset, row.v()), row.author_module);
            }
        }
        modules
    }

    /// One pass over `pending`, a world's pending commits (`World::pending`), then `active`, its active versions
    /// (`World::modules`), each in asset order (module doc). `blob` gives a source archive from the world's store. A
    /// commit or version whose archive isn't there yet is tried again at the next pass; a voided commit is skipped.
    /// `inbox` is the runner's. A build's retries (6.2b) happen inside the pass, so each is handled once: a commit is
    /// attested, reported as failed, or, when this machine can't judge it, only logged; an active version is loaded,
    /// or its failure logged, never attested or reported (it needs no attestation).
    pub fn pass(
        &mut self,
        pending: &BTreeMap<AssetId, PendingCommit>,
        active: &BTreeMap<AssetId, ModuleRow>,
        blob: impl Fn(&BlobRef) -> Option<Arc<[u8]>>,
        builder: &Builder,
        inbox: &ModuleInbox,
    ) -> Pass {
        let mut pass = Pass::default();
        // (@engine-architect's ruling on row 1, part 2) Each module this pass will build is under way here from its
        // start: the replica never counts it gone while it builds (a slow build lags, never splits; the user's rule).
        // Builds run inside the pass, so every one this pass takes is started now, and ends loaded or failed below.
        let modules = self.due(pending, active, &blob);
        for module in modules.values() {
            inbox.build_started(*module);
        }
        for (&asset, p) in pending {
            let key = (asset, p.version);
            if p.void.is_some() || self.done.contains(&key) {
                continue;
            }
            let Some(archive) = blob(&p.source) else { continue };
            self.done.insert(key);
            let v = p.v();
            // A voter not yet counted either way. The author's commit counts as its attestation (module doc).
            let voter = p.voters.contains(&self.me) && !p.has_attested(&self.me) && !p.has_failed(&self.me);
            // The author built it, voter or not, and so did any other member counted (@engine-architect's Low 2).
            let attested_by_another = p.author != self.me || p.attested.iter().any(|(k, _)| *k != self.me);
            match check(p, builder, &archive, attested_by_another) {
                Ok(built) => {
                    if let Err(e) = builder.hand_over(inbox, built.script) {
                        pass.failed.push((asset, v, format!("the module won't load into the runner: {e}")));
                        continue;
                    }
                    pass.loaded.push((asset, v));
                    if voter {
                        pass.attest.push(Attest {
                            asset,
                            version: p.version,
                            tx: attestation(asset, v, p.author_module),
                        });
                    }
                }
                Err(Unchecked::Ids) => pass.failed.push((asset, v, "the commit names another build identity".into())),
                Err(Unchecked::Held(why)) => pass.failed.push((asset, v, why)),
                Err(Unchecked::Failed { failed: f, bundle }) => {
                    let mut why = format!("{:?} after {} build(s): {}", f.reason, f.attempts, f.detail);
                    match bundle {
                        Some(Ok(dir)) => {
                            why.push_str(&format!("\nbug bundle (local, see report.txt): {}", dir.display()))
                        }
                        Some(Err(e)) => why.push_str(&format!("\nthe bug bundle wasn't saved: {e}")),
                        None => {}
                    }
                    pass.failed.push((asset, v, why));
                    if voter {
                        let reason = reported(f.reason);
                        let tx = build_failed(asset, v, reason, builder.ids(), f.module);
                        pass.failures.push(Failure { asset, version: p.version, reason, tx });
                    }
                }
            }
        }
        // Every active version this machine hasn't handled: logic.md 6.2 item 3 has every member build what its line
        // activates. The author never sees its own commit pending (module doc), and no machine sees one pending that
        // activated before its attester looked. A version handled while pending is not built again.
        for (&asset, row) in active {
            let key = (asset, row.version);
            if self.done.contains(&key) {
                continue;
            }
            let Some(archive) = blob(&row.source) else { continue };
            self.done.insert(key);
            let v = row.v();
            if (row.toolchain, row.sdk) != builder.ids() {
                pass.failed.push((asset, v, "the active version names another build identity".into()));
                continue;
            }
            match builder.build_for_active(&archive, row) {
                Ok(built) => match builder.hand_over(inbox, built.script) {
                    Ok(()) => pass.loaded.push((asset, v)),
                    Err(e) => pass.failed.push((asset, v, format!("the module won't load into the runner: {e}"))),
                },
                Err(RowFail::Held(why)) => pass.failed.push((asset, v, why)),
                Err(RowFail::Failed { failed: f, .. }) => {
                    let why = format!("{:?} after {} build(s): {}", f.reason, f.attempts, f.detail);
                    pass.failed.push((asset, v, format!("an active version: {why}")));
                }
            }
        }
        for &(asset, v) in &pass.loaded {
            self.loaded.insert((asset, v));
            self.failed.remove(&(asset, v));
        }
        for (asset, v, why) in &pass.failed {
            self.failed.insert((*asset, *v), why.clone());
            // This machine won't give the module this session (the build service doesn't retry): the runner stops
            // waiting for it, and the replica counts it gone here (`ScriptRunner::build_failed`).
            if let Some(module) = modules.get(&(*asset, *v)) {
                inbox.fail(*module, why.clone());
            }
        }
        // (@engine-architect's L1 on e555d125e) No building flag outlives its pass: every module it marked is stopped
        // here. One it loaded or failed is already cleared (a load or `fail` clears it), and this also covers one
        // marked and not built, or a build whose module isn't the row's `author_module`. The next pass that takes a
        // module marks it again.
        for module in modules.values() {
            inbox.build_stopped(*module);
        }
        pass
    }
}

impl Attester {
    /// One pass over the scripts whose modules worlds being worked out beside the running one wait for
    /// ([`ModuleInbox::asked`]). Whoever joins may start from before a script, and the running world doesn't have it until
    /// that work is done, which waits for the module. Each is active there, so nothing is attested.
    pub fn pass_asked(&mut self, builder: &Builder, inbox: &ModuleInbox) -> Pass {
        let mut all = Pass::default();
        // Each by itself: two copies may have two versions of one script.
        for asked in inbox.asked() {
            let active = BTreeMap::from([(asked.asset, asked.row)]);
            let pass = self.pass(&BTreeMap::new(), &active, |r| asked.blobs.get(r), builder, inbox);
            for (asset, _) in &pass.loaded {
                crate::out!("scripts: script {} was built for a world that is being worked out", short(asset));
            }
            all.loaded.extend(pass.loaded);
            all.failed.extend(pass.failed);
        }
        all
    }
}

/// Why a commit's version isn't this machine's to run.
enum Unchecked {
    /// The commit names another build identity B or SDK than this machine's. The session compares B at join, so a
    /// member's commit can't differ from this machine's; if one does, this machine can't judge it and reports
    /// nothing: the commit voids at D unless the quorum attests without this member.
    Ids,
    /// This machine's own trouble with a module that built as the commit's: logged, nothing reported.
    Held(String),
    /// The build failed after its retries (6.2b), or its module or components aren't the commit's. `bundle` is the
    /// bug bundle's folder when the failure wants one.
    Failed { failed: Failed, bundle: Option<Result<PathBuf, String>> },
}

/// Why [`Builder::build_for_row`] gave no module.
#[derive(Debug)]
pub enum RowFail {
    /// The build failed after its retries (6.2b): `BuildFailed`'s to report. `bundle` is set when the failure means
    /// prevention has a gap (`Failed::wants_bundle`): the bug bundle's folder, or why it wasn't saved.
    Failed { failed: Failed, bundle: Option<Result<PathBuf, String>> },
    /// The module built as the commit's but won't describe here, for a reason of this machine's: nothing to report.
    Held(String),
}

impl From<RowFail> for Unchecked {
    fn from(f: RowFail) -> Unchecked {
        match f {
            RowFail::Failed { failed, bundle } => Unchecked::Failed { failed, bundle },
            RowFail::Held(why) => Unchecked::Held(why),
        }
    }
}

/// This machine's build of `p`'s version, checked against the commit (logic.md 6.2 step 3): the same build identity
/// and SDK, then [`Builder::build_for_row`]: the same module and the same components, the tag among them.
fn check(p: &PendingCommit, builder: &Builder, archive: &[u8], attested_by_another: bool) -> Result<Built, Unchecked> {
    if (p.toolchain, p.sdk) != builder.ids() {
        return Err(Unchecked::Ids);
    }
    Ok(builder.build_for_row(archive, p, attested_by_another)?)
}

/// The reason a failure is reported with (`BuildFailed`'s, logic.md 6.2a item 2): pe-logic's. pe-logic's `Failed`
/// carries a module exactly for a `Mismatch` (the raw module's hash when its metering pass refused it), which is what
/// pe-world's `op_build_failed` requires.
fn reported(reason: FailReason) -> BuildFailure {
    match reason {
        FailReason::Compile => BuildFailure::Compile,
        FailReason::Refused => BuildFailure::Refused,
        FailReason::Cap => BuildFailure::Cap,
        FailReason::Mismatch => BuildFailure::Mismatch,
        FailReason::Local => BuildFailure::Local,
    }
}

/// How long the attester's thread waits for a newer snapshot before it looks at its receipts and reposts again.
const WAIT: Duration = Duration::from_millis(250);

/// A machine entry the attester's thread submits: an attestation, whose receipt the attester keeps for its reposts,
/// or a failure.
enum Post {
    Attest(Attest),
    Failure(Failure),
}

impl Post {
    fn tx(&self) -> &Transaction {
        match self {
            Post::Attest(a) => &a.tx,
            Post::Failure(f) => &f.tx,
        }
    }

    fn asset(&self) -> &AssetId {
        match self {
            Post::Attest(a) => &a.asset,
            Post::Failure(f) => &f.asset,
        }
    }
}

/// A thread that builds: the attester's ([`spawn_attester`]) or the saved scripts' ([`crate::starting::spawn`]).
pub struct BuildThread {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl BuildThread {
    /// Starts `run` on a thread with `stack` bytes; it ends once the flag it gets is set.
    pub(crate) fn spawn(
        name: &str,
        stack: usize,
        run: impl FnOnce(&AtomicBool) + Send + 'static,
    ) -> io::Result<BuildThread> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::Builder::new().name(name.into()).stack_size(stack).spawn(move || run(&flag))?;
        Ok(BuildThread { stop, handle: Some(handle) })
    }

    /// Tells the thread to end, without waiting: before [`Builder::cancel`], so it knows why its build failed.
    pub fn tell(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// Stops the thread and waits for it, which takes as long as a build in progress.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }

    /// Stops the thread, waiting at most `within` (a session change, after `Builder::cancel` killed any build in
    /// flight; app.md 4.1). `false` if it was left behind, to end by itself.
    pub fn stop_within(mut self, within: Duration) -> bool {
        self.stop.store(true, Ordering::Relaxed);
        let Some(h) = self.handle.take() else { return true };
        let until = Instant::now() + within;
        while !h.is_finished() {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = h.join();
        true
    }
}

/// Starts the attester's thread (module doc) over the snapshots pe-app publishes for pe-api (`shared`). After each
/// new one, or 250 ms (`WAIT`) without one, it makes a pass over the newest snapshot's pending commits, logs what
/// failed, and submits the attestations, the failures and the reposts (from the agreed snapshot) through pe-api's
/// machine lane (`EditQueue::submit_machine`, api.md 7.1). Each attestation's receipt stamp goes back to the attester.
/// A submission the lane has no room for waits for the next pass. An attestation that agreement refuses is treated as
/// posted at the present frame, so the state-based repost decides it again once that frame is final. A failure that
/// agreement refuses is logged and not posted again: its commit then voids at D (`Unattested`) rather than at once.
/// The thread runs on the inbox's stack.
/// The build service's builds for a joiner (app.md 4; [`crate::net::Prebuild`]): each on a thread of its own, with the
/// runner's stack, through [`Builder::prebuild`].
pub struct JoinBuilds(pub Arc<Builder>);

impl crate::net::Prebuild for JoinBuilds {
    fn start(
        &self,
        script: &crate::join::JoinScript,
    ) -> std::sync::mpsc::Receiver<Result<(), crate::net::PrebuildFail>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let (builder, archive, module) = (self.0.clone(), script.archive.clone(), script.module);
        let stack = builder.inbox.thread_stack();
        let spawned = std::thread::Builder::new().name("pe-join-build".into()).stack_size(stack).spawn({
            let tx = tx.clone();
            move || {
                let _ = tx.send(builder.prebuild(&archive, module));
            }
        });
        if let Err(e) = spawned {
            let _ = tx.send(Err(crate::net::PrebuildFail { reason: "Local".into(), detail: e.to_string() }));
        }
        rx
    }
}

/// Says so if the build thread ends by itself, however that comes: whoever waits for a build would wait for good.
struct SaysItsEnd(ModuleInbox);

impl Drop for SaysItsEnd {
    fn drop(&mut self) {
        if std::thread::panicking() {
            crate::err!("pe-app: the build service stopped, so this machine builds no script any more");
            self.0.builds_nothing("the build service stopped".into());
        }
    }
}

pub fn spawn_attester(
    builder: Arc<Builder>,
    inbox: ModuleInbox,
    shared: Arc<crate::api::ApiShared>,
    queue: Arc<EditQueue>,
    me: MemberKey,
) -> io::Result<BuildThread> {
    BuildThread::spawn("pe-attester", inbox.thread_stack(), move |flag| {
        let _says = SaysItsEnd(inbox.clone());
        let mut attester = Attester::new(me);
        // The scripts this machine can't run, as last published: each change is logged.
        let mut not_running: Vec<(AssetId, Frame, String)> = Vec::new();
        let (mut seen, mut unsent, mut waiting) = (0, Vec::<Post>::new(), Vec::<(Ticket, Post)>::new());
        while !flag.load(Ordering::Relaxed) {
            let (published, snap) = shared.wait_newer(seen, WAIT);
            seen = published;
            let now = snap.frame();
            // A script that was replaced or removed before its module was built here still ran in the frames between, and
            // the replica steps them again with it: the last agreed state names it until then. Those are under way from
            // here too, though the others are built first: the replica would count one that nobody builds as gone.
            let agreed = shared.agreed_snapshot();
            for module in attester.due(&BTreeMap::new(), agreed.modules(), |r| snap.blob(r)).values() {
                inbox.build_started(*module);
            }
            let mut pass = attester.pass(snap.pending(), snap.modules(), |r| snap.blob(r), &builder, &inbox);
            let past = attester.pass(&BTreeMap::new(), agreed.modules(), |r| snap.blob(r), &builder, &inbox);
            pass.failed.extend(past.failed);
            pass.failed.extend(attester.pass_asked(&builder, &inbox).failed);
            for (asset, v, why) in &pass.failed {
                crate::err!("pe-app: this machine's build of script {} at {v:?} failed: {why}", short(asset));
            }
            for f in &pass.failures {
                crate::err!(
                    "pe-app: reporting this machine's failed build of script {}: {:?}",
                    short(&f.asset),
                    f.reason
                );
            }
            let now_not = attester.not_running(snap.modules());
            if now_not != not_running {
                for (asset, since, why) in &now_not {
                    // A newer version that fails for the same reason is logged too (@engine-architect's nit).
                    if !not_running.iter().any(|(a, s, w)| a == asset && s == since && w == why) {
                        crate::err!(
                            "pe-app: script {} doesn't run on this machine (active since frame {}): {why}",
                            short(asset),
                            since.0
                        );
                    }
                }
                for (asset, _, _) in &not_running {
                    if !now_not.iter().any(|(a, _, _)| a == asset) {
                        crate::err!("pe-app: script {} runs on this machine now", short(asset));
                    }
                }
                shared.scripts_not_running(now_not.clone());
                not_running = now_not;
            }
            unsent.extend(pass.attest.into_iter().map(Post::Attest));
            unsent.extend(pass.failures.into_iter().map(Post::Failure));
            unsent.extend(attester.reposts(now, agreed.frame(), agreed.pending()).into_iter().map(Post::Attest));
            for post in std::mem::take(&mut unsent) {
                match queue.submit_machine(post.tx().clone()) {
                    Ok(t) => waiting.push((t, post)),
                    Err(_) => unsent.push(post),
                }
            }
            waiting.retain(|(t, post)| match queue.receipt(*t, Instant::now()) {
                Some(Receipt::Submitted { frame, .. }) => {
                    if let Post::Attest(a) = post {
                        attester.posted(a.asset, a.version, Frame(frame));
                    }
                    false
                }
                Some(Receipt::Refused(e)) => {
                    crate::err!("pe-app: a machine entry of script {} was not submitted: {e:?}", short(post.asset()));
                    if let Post::Attest(a) = post {
                        attester.posted(a.asset, a.version, now);
                    }
                    false
                }
                // Only a script commit is held back during a join, never a machine entry; answered as a refusal.
                Some(Receipt::Unavailable(why)) => {
                    crate::err!("pe-app: a machine entry of script {} was not submitted: {why}", short(post.asset()));
                    if let Post::Attest(a) = post {
                        attester.posted(a.asset, a.version, now);
                    }
                    false
                }
                None => true,
            });
        }
    })
}

/// An asset's first bytes, in hex, for a log line.
pub(crate) fn short(asset: &AssetId) -> String {
    asset.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    /// PE_SDK first, then a pe-sdk folder beside the executable, then the source tree; the first present must hold a
    /// Cargo.toml, and one that doesn't is refused by name rather than passed over.
    #[test]
    fn pe_sdk_comes_from_the_variable_then_beside_the_exe_then_the_source_tree() {
        // Next to the test binary, in the target folder: no working files on the system drive.
        let root =
            std::env::current_exe().unwrap().parent().unwrap().join(format!("pe-app-sdk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let exe = root.join("pe-app.exe");
        let beside = root.join("pe-sdk");
        let tree = (pe_logic::build::engine_sdk(), SdkFrom::SourceTree);
        assert!(tree.0.join("Cargo.toml").is_file());

        // Nothing beside the executable: the source tree.
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(locate_sdk(None, Some(&exe)), Ok(tree.clone()));
        assert_eq!(locate_sdk(None, None), Ok(tree.clone()));
        // A pe-sdk folder beside it without its Cargo.toml is refused, by name, not passed over.
        std::fs::create_dir_all(&beside).unwrap();
        let e = locate_sdk(None, Some(&exe)).unwrap_err();
        assert!(e.contains(&beside.display().to_string()) && e.contains("beside the executable"), "{e}");
        std::fs::write(beside.join("Cargo.toml"), b"[package]\n").unwrap();
        assert_eq!(locate_sdk(None, Some(&exe)), Ok((beside.clone(), SdkFrom::BesideExe)));
        // An empty variable counts as unset; a set one wins over the folder beside the executable.
        assert_eq!(locate_sdk(Some("".into()), Some(&exe)), Ok((beside.clone(), SdkFrom::BesideExe)));
        // (taken through std::path::absolute, which on Windows also resolves the `..` in engine_sdk()'s path)
        let given = std::path::absolute(&tree.0).unwrap();
        assert_eq!(locate_sdk(Some(tree.0.clone().into()), Some(&exe)), Ok((given, SdkFrom::Env)));
        // A variable naming a folder without a Cargo.toml is refused, not passed over for the one beside the exe.
        let wrong = root.join("no-such-sdk");
        let e = locate_sdk(Some(wrong.clone().into()), Some(&exe)).unwrap_err();
        assert!(e.contains(&wrong.display().to_string()) && e.contains("from PE_SDK"), "{e}");
        // A relative one is taken from the working folder.
        let e = locate_sdk(Some("some-relative-sdk".into()), Some(&exe)).unwrap_err();
        let abs = std::path::absolute("some-relative-sdk").unwrap();
        assert!(e.contains(&abs.display().to_string()), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A `toolchain` folder beside the executable first (a kit's copy), then CARGO's folder; the first present must be
    /// a toolchain, and one that isn't is refused by name rather than passed over for CARGO's.
    #[test]
    fn the_toolchain_comes_from_beside_the_exe_then_from_cargo() {
        // Next to the test binary, in the target folder: no working files on the system drive.
        let root = std::env::current_exe().unwrap().parent().unwrap().join(format!("pe-app-tc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let exe = root.join("pe-app.exe");
        let bin = root.join("toolchain").join("bin");
        let file = |dir: &Path, n: &str| dir.join(format!("{n}{}", std::env::consts::EXE_SUFFIX));
        let cargo = std::env::var_os("CARGO").expect("cargo runs the tests");
        let under_cargo = pe_logic::build::Toolchain::current().unwrap();
        std::fs::create_dir_all(&root).unwrap();

        // Nothing beside the executable: CARGO's folder; neither: none, said so.
        assert_eq!(locate_toolchain(Some(cargo.clone()), Some(&exe)), Ok((under_cargo.clone(), ToolchainFrom::Cargo)));
        assert_eq!(locate_toolchain(Some(cargo.clone()), None), Ok((under_cargo.clone(), ToolchainFrom::Cargo)));
        let e = locate_toolchain(None, Some(&exe)).unwrap_err();
        assert!(e.contains("CARGO is not set"), "{e}");
        assert!(locate_toolchain(Some("".into()), Some(&exe)).unwrap_err().contains("CARGO is not set"));
        // A toolchain folder beside it that lacks rustc is refused, by name, not passed over for CARGO's.
        std::fs::create_dir_all(&bin).unwrap();
        let e = locate_toolchain(Some(cargo.clone()), Some(&exe)).unwrap_err();
        assert!(e.contains(&bin.display().to_string()) && e.contains("beside the executable"), "{e}");
        assert!(e.contains(&file(&bin, "rustc").display().to_string()), "{e}");
        // With it, that folder is the answer, ahead of CARGO.
        std::fs::write(file(&bin, "rustc"), b"").unwrap();
        let (tc, from) = locate_toolchain(Some(cargo.clone()), Some(&exe)).unwrap();
        assert_eq!(from, ToolchainFrom::BesideExe);
        assert_eq!(tc, pe_logic::build::Toolchain::in_bin(&bin).unwrap());
        assert_eq!(locate_toolchain(None, Some(&exe)).unwrap().1, ToolchainFrom::BesideExe);
        // rustup's proxies in that bin are refused too (pe-logic's own check, named with the folder).
        std::fs::write(file(&bin, "rustup"), b"").unwrap();
        let e = locate_toolchain(Some(cargo), Some(&exe)).unwrap_err();
        assert!(e.contains("rustup") && e.contains("beside the executable"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An API build waits for the build in progress, and leaves unbuilt once its deadline passes.
    #[test]
    fn an_api_build_leaves_the_queue_at_its_deadline() {
        let gate = Gate::default();
        let held = gate.attester();
        let t0 = Instant::now();
        assert!(gate.api(Some(t0 + Duration::from_millis(60))).is_none(), "timed out");
        assert!(t0.elapsed() >= Duration::from_millis(60));
        assert!(gate.lock().api.is_empty(), "left the queue");
        drop(held);
        assert!(gate.api(Some(Instant::now() + Duration::from_secs(1))).is_some(), "free again");
    }

    /// The attester's builds go before API builds that came first, and API builds go in their order of arrival.
    #[test]
    fn the_attesters_builds_go_first_then_the_apis_in_order() {
        let gate = Arc::new(Gate::default());
        let held = gate.attester();
        let (tx, rx) = mpsc::channel();
        let queued = || {
            let g = gate.lock();
            (g.api.len(), g.attesting)
        };
        let wait_for = |want: (usize, usize)| {
            let t0 = Instant::now();
            while queued() != want {
                assert!(t0.elapsed() < Duration::from_secs(10), "the waiters never queued");
                thread::yield_now();
            }
        };
        let mut threads = Vec::new();
        for (name, attester) in [("api 1", false), ("api 2", false), ("attester", true)] {
            let (gate, tx) = (gate.clone(), tx.clone());
            threads.push(thread::spawn(move || {
                let _turn = if attester {
                    Some(gate.attester())
                } else {
                    gate.api(Some(Instant::now() + Duration::from_secs(30)))
                };
                tx.send(name).unwrap();
            }));
            let n = threads.len();
            wait_for((n.min(2), usize::from(n == 3)));
        }
        drop(held);
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["attester", "api 1", "api 2"]);
    }

    fn msg(level: &str, code: Option<&str>, message: &str, at: Option<(u32, u32)>) -> RustcMessage {
        let spans = at.map(|(line, column)| pe_logic::build::RustcSpan { file: "src/lib.rs".into(), line, column });
        RustcMessage {
            level: level.into(),
            code: code.map(Into::into),
            message: message.into(),
            spans: spans.into_iter().collect(),
        }
    }

    /// rustc's parsed messages: errors and placed warnings become diagnostics at their first span, with their codes;
    /// notes, helps, an unplaced warning and the "aborting" summary are left out.
    #[test]
    fn rustcs_messages_become_diagnostics() {
        let ms = [
            msg("error", Some("E0425"), "cannot find value `x` in this scope", Some((3, 5))),
            msg("help", None, "a local variable with a similar name exists", Some((3, 5))),
            msg("warning", Some("unused_variables"), "unused variable: `error_count`", Some((2, 1))),
            msg("warning", None, "1 warning emitted", None),
            msg("error", None, "aborting due to 1 previous error", None),
        ];
        let d = rustc_diagnostics(&ms, "cargo's text");
        let at = |d: &Diagnostic| (d.file.clone().unwrap(), d.line.unwrap(), d.column.unwrap(), d.severity);
        assert_eq!(
            d.iter().map(at).collect::<Vec<_>>(),
            [("src/lib.rs".to_string(), 3, 5, Severity::Error), ("src/lib.rs".to_string(), 2, 1, Severity::Warning)]
        );
        assert_eq!(
            (d[0].code.as_deref(), d[0].message.as_str()),
            (Some("E0425"), "cannot find value `x` in this scope")
        );
        assert_eq!(
            (d[1].code.as_deref(), d[1].message.as_str()),
            (Some("unused_variables"), "unused variable: `error_count`")
        );
    }

    /// With no error among rustc's messages (cargo failed first, a linker's error), the output comes back whole,
    /// trimmed and bounded, as the first diagnostic (@api-eng's Medium on 3b8bf923); an ICE is an error.
    #[test]
    fn output_with_no_error_message_is_one_diagnostic() {
        let out = "  error: linking with `rust-lld` failed: exit code: 1\n  = note: rust-lld: undefined symbol\n";
        let d = rustc_diagnostics(&[], out);
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].kind, d[0].severity, d[0].file.as_deref()), (DiagnosticKind::Rustc, Severity::Error, None));
        assert!(d[0].message.starts_with("error: linking") && d[0].message.ends_with("undefined symbol"), "{d:?}");
        let long = "é".repeat(RAW_MAX);
        assert!(rustc_diagnostics(&[], &long).pop().unwrap().message.len() <= RAW_MAX);
        let ice = [msg("error: internal compiler error", None, "unexpected panic", None)];
        assert_eq!(rustc_diagnostics(&ice, "text")[0].message, "unexpected panic");
    }

    /// A module that won't describe for this machine's own reason holds the vote (@engine-architect's nit on
    /// app-b-r0).
    #[test]
    fn a_module_that_wont_describe_here_holds_the_vote() {
        let held = describe_failed(LoadError::Compile("cranelift ran out of memory".into()));
        let ok = matches!(&held, Err(why) if why.contains("won't describe here") && why.contains("out of memory"));
        assert!(ok, "{held:?}");
        assert!(describe_failed(LoadError::OtherRunner).is_err());
    }

    /// The cache keeps the [`CACHED`] most recently used versions.
    #[test]
    fn the_cache_drops_the_least_recently_used_version() {
        let v = |n: u8| Hash([n; 32]);
        let mut c = Cache::default();
        for n in 0..CACHED as u8 {
            c.insert(v(n), n);
        }
        assert_eq!(c.get(&v(0)), Some(0), "used again");
        c.insert(v(200), 200);
        assert_eq!((c.get(&v(1)), c.get(&v(0)), c.get(&v(200))), (None, Some(0), Some(200)));
        assert_eq!(c.by_v.len(), CACHED);
    }

    /// A script that breaks today's rules is refused on every way into the service, also when a module for it is at hand
    /// from an earlier build: a machine that kept one decides like a machine that didn't. The author is shown where.
    #[test]
    fn a_module_built_earlier_doesnt_carry_its_script_past_the_check() {
        let inbox = pe_replica::logic::LogicRunner::with_defaults().expect("a runner").inbox();
        let stack = inbox.thread_stack();
        std::thread::Builder::new().stack_size(stack).spawn(move || kept_module(inbox)).unwrap().join().unwrap();
    }

    fn kept_module(inbox: ModuleInbox) {
        let dir = std::env::temp_dir().join(format!("pe-app-kept-{}", std::process::id()));
        let toolchain = Toolchain::current().unwrap_or_else(|e| panic!("{e}"));
        let config = BuildConfig {
            margin: Duration::from_secs(600),
            ..BuildConfig::new(toolchain, pe_logic::build::engine_sdk(), dir.clone())
        };
        // What v0.2.1 left, and what a service stopped half-way did.
        std::fs::create_dir_all(dir.join("target/wasm32-unknown-unknown")).expect("an old folder");
        std::fs::create_dir_all(dir.join("0/target/build-1-0/tmp/rustcAbC")).expect("a stopped build's");
        std::fs::create_dir_all(dir.join("0/target/cargo-home")).expect("a version's that built with cargo");
        let builder = Builder::new(config.clone(), inbox.clone()).expect("a builder");
        assert!(!dir.join("0/target/build-1-0").exists() && !dir.join("0/target/cargo-home").exists());
        let gone = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            !dir.join("target").exists()
        });
        assert!(gone && dir.join("0/target").exists(), "only the old folder goes");
        let lamp = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/lamp");
        let built = builder.build(&pe_logic::build::pack(&lamp).expect("packs")).expect("the lamp builds");
        let source = "// a module the script has no file for\nmod missing;";
        let refused = pe_api::builds::archive_of(source).expect("packs");
        let v = version_of(&refused);
        builder.keep(v, &built);
        builder.save(&v, &built);
        let module = built.described.module;
        assert!(
            matches!(builder.build(&refused), Err(BuildFail::Build(BuildError::NotAllowed(_)))),
            "the service's own way"
        );
        let e = builder.prebuild(&refused, module).expect_err("a joiner's way");
        assert_eq!(e.reason, "Refused", "{}", e.detail);
        match Builds::build(&builder, &refused, Instant::now() + Duration::from_secs(600)) {
            Err(BuildRefused::Failed(d)) => {
                assert_eq!(
                    (d[0].file.as_deref(), d[0].line, d[0].column),
                    (Some("src/lib.rs"), Some(2), Some(5)),
                    "{d:?}"
                )
            }
            other => panic!("the author's way: {other:?}"),
        }
        // A build that fails leaves nothing of the script, whoever asked for it.
        let broken = pe_api::builds::archive_of("pub fn f() -> u32 { no_such_name }").expect("packs");
        let left = || dir.join("0/work/script").exists();
        builder.build(&pe_logic::build::pack(&lamp).expect("packs")).expect("the lamp, from the cache");
        assert!(left(), "a build that worked leaves its source for the next to replace");
        assert!(builder.build(&broken).is_err() && !left());
        assert!(builder.prebuild(&broken, module).is_err() && !left());
        // A saved domain's script: the module is kept when it is first started, and a later service builds nothing.
        let lamp = pe_logic::build::pack(&lamp).expect("packs");
        assert!(builder.load_kept(&version_of(&lamp)).is_none(), "only what was committed is kept");
        let started = builder.build_saved(&lamp).expect("the lamp starts");
        assert_eq!((started.module, started.ids, started.local), (module, builder.ids(), false));
        drop(builder);
        let later = Builder::new(config, inbox).expect("a later builder");
        assert_eq!(later.load_kept(&version_of(&lamp)).map(|b| b.described.module), Some(module));
        assert_eq!(later.build_saved(&lamp), Ok(started));
        assert_eq!(later.cached(&version_of(&lamp)).map(|b| b.build_ms), Some(0), "loaded, not built");
        let why = later.build_saved(&refused).expect_err("today's rules hold for a saved script too");
        assert!(why.starts_with(BUILD_FAILED_HERE), "{why}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two build services over one machine's folder never build in the same one, and a number is taken again, with what
    /// it has compiled, once its service is gone.
    #[test]
    fn two_build_services_never_share_a_folder() {
        let dir = std::env::temp_dir().join(format!("pe-app-slots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = Slot::take(&dir).expect("a folder");
        let second = Slot::take(&dir).expect("another");
        assert_eq!((first.dir.clone(), second.dir.clone()), (dir.join("0"), dir.join("1")));
        std::fs::create_dir_all(first.target()).expect("a target");
        drop(first);
        let third = Slot::take(&dir).expect("the first one's");
        assert!(third.dir == dir.join("0") && third.target().is_dir(), "{}", third.dir.display());
        drop((second, third));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_build_folder_is_the_identity_files_own() {
        let dir = |p: &str| build_dir(Path::new(p));
        assert_eq!(dir("data/identity.seed"), Path::new("data/identity.seed.b"));
        assert_eq!(dir("data/alice"), Path::new("data/alice.b"));
        assert_ne!(dir("data/a.seed"), dir("data/b.seed"));
    }
}
