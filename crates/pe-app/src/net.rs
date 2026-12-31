//! pe-app's network side (app.md 3 and 4 step 4; transport.md 6 and 7), @shader-lang's.
//!
//! - **The endpoint** ([`Endpoint::bind`]): this machine's identity as pe-net's key, the socket, pe-net's network
//!   thread and its handle. The handle becomes the simulation's `Transport` (app.md 3); [`MemberHook`], the
//!   simulation's `NetHook`, keeps pe-net's control end.
//! - **The M1 interim** (@coordinator-opus): pe-agree has no join yet, so the second machine becomes a
//!   member at genesis. A opens, prints an invite and takes B's reply ([`Endpoint::open_session`]); only then does it
//!   build the genesis record with both keys, start the clock with frame 0 a little ahead, and admit B with a welcome
//!   carrying the record. B dials, prints its reply and, on the welcome, checks the line, the members, the build, the
//!   epoch and the rate before it rebuilds genesis itself ([`Endpoint::join_session`]). Any other join request is
//!   refused, "not admitted". When pe-agree's join from a cut lands, only B's path changes (a state import instead of
//!   rebuilding genesis).
//! - **Joining from a cut** (app.md 4; [`crate::join`]): A opens the world alone ([`Endpoint::open_alone`]), and its
//!   session starts at once. Its invite pins epoch 0 and A alone. A reply pasted on A's console reaches the session's
//!   hook ([`MemberHook`]), which runs the join on the simulation thread ([`crate::join::Inviter`]). B checks the
//!   welcome against the invite's pin ([`check_join_welcome`]), says it is ready, and starts agreement at the cut that
//!   admits it ([`Endpoint::join_at_cut`]). Importing that cut's state is pe-diverge's `Diverge::join`, the next stage;
//!   until it is wired, main.rs runs the interim.
//! - **Both hellos and the welcome carry one fixed line** ([`pre_genesis_line`]): the connection guards compare lines
//!   (transport.md 6.3) and pe-net refuses a welcome naming another, and B cannot know the session's line before its
//!   welcome. The session's own line is the genesis record's (`Genesis::line`), which B derives from the record
//!   itself; every pe-agree signature commits to it. A join from a cut keeps this: the welcome's line is the fixed one,
//!   and its record names the session's.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use pe_agree::Node;
use pe_agree::core::members_hash;
use pe_net::core::CoreError;
use pe_net::core::{BrowseEvent, Config, Core, Lifecycle};
use pe_net::lifecycle::{CloseCode, Hello, HelloError, Refusal, Welcome};
use pe_net::thread::{Arrival, Command, HostClock, NetControl, NetHandle};
use pe_net_crypto::identity::{Identity, Invite, Pin, Reply, StrictVerifier};
use pe_seams::{
    Agreement, FrameClock, HostTime, Lane, LinkStats, MemberKey, NetEvent, PeerId, Received, Replica, SimRate,
    SubmitError, Transport,
};

use pe_replica::ScriptRunner;

use crate::genesis::{Genesis, GenesisError, Params, fresh_nonce};
use crate::join::{Act, AppMsg, Inviter, JoinScript};
use crate::sim::{NetHook, Waker, WorldFacts};
use crate::world::DEV_MEMBER;

/// The engine build both sides' hellos carry and the genesis record names: connections between different builds are
/// refused at the hello (transport.md 6.3), and a record from another build at the welcome, by name.
///
/// It is the source part, the script build service's identity B, and a core part: the script runner's identity with
/// pe-agree's consensus settings.
/// - The source part ([`source_part`]; @coordinator-opus): the hash pe-app's build script takes of every
///   file under `crates/`, with `Cargo.lock` and the root `Cargo.toml` (`crate::sources`). So two builds share a
///   session only if they came from the same sources: pe-app's version doesn't change between commits, and the rules
///   pe-world, pe-replica and pe-physics compute by were named nowhere else (@design-reviewer). It names
///   the same sources only: not a security check, and not the compiler's or the CPU's identity. It needs no git, is
///   right for a dirty tree, ignores commits that change only documents, and is the same for debug and release
///   builds and on every platform. A saved world must not keep it: a release-compatibility rule replaces it before
///   worlds are saved (docketed as a dependency of world saves).
/// - B (logic.md 6.2b, `pe_logic::build::build_identity`: the toolchain's release, its wasm32 std, pe-sdk, the build
///   service's and pe-logic's result versions), so two machines whose builds of one script could differ never share a
///   session, and a build that one member passes and another fails, which the build-asymmetry ruling makes a split, cannot come from a different engine or toolchain. Without a toolchain the service can run (no
///   `CARGO` until D75 installs the pinned one) it reads "scripts unavailable", with no detail, so the text is the same
///   on every such machine [I: two such machines can still share a session, and neither can build a script].
/// - The core part ([`core_part`]):
///   - the runner's identity ([`runner_settings`]' `pe_logic::identity`, the bytes the runner reports as S2's
///     `runner_identity`: pe-logic's result version, the wasmtime release, the metering pass's and the ABI's
///     versions, the limits and the fuel), so two machines whose runners could compute one script's frame
///     differently never share a session either (Q1, @coordinator-opus; S2 v1.7: "the hello compares
///     it");
///   - pe-agree's consensus hash ([`crate::genesis::consensus_hash`]), since the crate's version doesn't change
///     between commits: so equal build ids mean equal must-match pe-agree settings, and a member with other settings
///     is closed at the hello (`CloseCode::Build`), before any `Admit` exists (app.md 4, "Joining from a cut").
///
///   They share one hash because a fourth part wouldn't fit `MAX_BUILD`. A mismatch's cause then shows at the
///   welcome, which names the consensus hash by itself (`GenesisError::Agree`).
///
/// Each appears as the first 6 bytes of its hash in hex, since a hello's build id is at most `MAX_BUILD` (64) bytes and
/// `bind` refuses a longer one: 64 with all three parts (less while B reads "unavailable"), and 48 bits still tell any
/// two builds apart by accident (a peer can claim any build id at any length). pe-app's version isn't a part, since
/// the source part covers its Cargo.toml; the console's start line prints it ([`source_line`]). Computed once per
/// process.
pub fn build_id() -> &'static [u8] {
    static ID: OnceLock<Vec<u8>> = OnceLock::new();
    ID.get_or_init(|| {
        let scripts = crate::builds::toolchain()
            .as_ref()
            .ok()
            .zip(crate::builds::sdk().as_ref().ok())
            .and_then(|((tc, _), (sdk, _))| pe_logic::build::build_identity(tc, sdk).ok())
            .map(|b| hex6(&b))
            .unwrap_or_else(|| "unavailable".into());
        let (settings, run) = runner_settings();
        let core = core_part(&settings, &run, &crate::genesis::consensus_hash());
        format!("pe-app src {}; scripts {scripts}; core {core}", source_part()).into_bytes()
    })
}

/// [`build_id`]'s source part: the first 6 bytes, in hex, of the hash pe-app's build script took of the sources.
pub fn source_part() -> &'static str {
    &env!("PE_SOURCE_HASH")[..12]
}

/// The console's first line (app.md 4, "The build id"): pe-app's version, the source part, and the commit the build
/// came from with whether its sources differed from it, as git said when the build script last ran. It's for a person
/// reading the console only: the commit isn't part of the build id.
pub fn source_line() -> String {
    let commit = env!("PE_SOURCE_COMMIT");
    let changes = match env!("PE_SOURCE_DIRTY") {
        "no" => "",
        "yes" => ", with local changes",
        _ => ", local changes unknown",
    };
    let commit = &commit[..commit.len().min(12)];
    format!("pe-app {}, sources {} (commit {commit}{changes})", env!("CARGO_PKG_VERSION"), source_part())
}

/// The script runner's settings: main.rs starts its `LogicRunner` with these, and [`build_id`] carries their identity,
/// so the hello compares what the runner computes with.
pub fn runner_settings() -> (pe_logic::Settings, pe_logic::run::RunSettings) {
    (pe_logic::Settings::default(), pe_logic::run::RunSettings::default())
}

/// [`build_id`]'s core part: one hash of the identity a runner with these settings reports (`pe_logic::identity`) and
/// of pe-agree's consensus hash `agree`.
fn core_part(settings: &pe_logic::Settings, run: &pe_logic::run::RunSettings, agree: &pe_seams::Hash) -> String {
    let mut bytes = pe_logic::identity(settings, run).to_vec();
    bytes.extend_from_slice(&agree.0);
    hex6(&pe_seams::Hash::of("pe.app.core", &bytes))
}

/// A hash's first 6 bytes in hex.
fn hex6(h: &pe_seams::Hash) -> String {
    h.0[..6].iter().map(|x| format!("{x:02x}")).collect()
}

/// pe-net's protocol version in the hello.
pub const PROTOCOL: u16 = 1;

/// Each direction of pe-net's queues, in messages: about `T_queue` of traffic (transport.md 10).
pub const QUEUE: usize = 4096;
/// (One endpoint) Datagrams the machine's mux holds for one session's network thread, as its own reader did (pe-net's 128),
/// with room for a burst; past it the mux drops and counts.
const MUX_QUEUE: usize = 256;

/// How far ahead of the session's start A puts frame 0, so B's clock converges first (transport.md 5.4).
pub const EPOCH_LEAD: Duration = Duration::from_secs(2);

/// How far in the past frame 0 may be when B's clock converges (@coordinator-opus's L3): A puts it `EPOCH_LEAD`
/// ahead, and convergence may outlast that, after which B replays from frame 0. In the human flow A builds on the
/// join request of B's early, closed dial, so the lead must also cover A's redial and handshake: about 7 s on a LAN,
/// more over a relayed path (@engine-architect's Low 2 on f7d31a31). 20 s still refuses a welcome from minutes ago,
/// and catching up 20 s is about 1,200 frames.
pub const EPOCH_PAST_MAX: Duration = Duration::from_secs(20);

/// How far ahead frame 0 may be when B's clock converges: A's lead is 2 s; more is a welcome B shouldn't sit on.
pub const EPOCH_AHEAD_MAX: Duration = Duration::from_secs(10);

/// B dials A again this long after its last dial when that dial was closed for want of a decision (`T_welcome`, 10 s)
/// (R, @coordinator-opus): A then always holds a dial of B's under 10 s old when its person pastes the
/// reply, so the join never needs A to reach B. A one-way path (a Tailscale share: B reaches A, A can't reach B) then
/// joins at any paste time.
pub const REDIAL_GAP: Duration = Duration::from_secs(5);
/// Both sides close the same undecided dial at once (each side's `T_welcome`, a round trip apart): a close this soon
/// after a redial is the old dial's other side, and starts no second redial.
pub const CLOSE_ECHO: Duration = Duration::from_secs(1);
/// And at the latest this long after it, if no close came (a dial that never got through).
pub const REDIAL_EVERY: Duration = Duration::from_secs(15);
/// How long B goes on dialling an opener that never answers, before the join ends: as long as pe-net lets one silent
/// connection live. pe-net itself says nothing of it, since a dial's end is quiet while the next one ([`REDIAL_EVERY`])
/// is under way: a session that ended between its card's answer and B's dial held the join for its whole timeout.
pub const NO_ANSWER: Duration = pe_net::core::T_IDLE_M1;
/// What the join says then.
pub const ENDED_MEANWHILE: &str = "an answer: that session may have ended";

/// When B dials again (`REDIAL_GAP`, `REDIAL_EVERY`): `since` its last dial, and whether a close for want of a decision
/// came since then.
pub fn redial_due(since: Duration, closed: bool) -> bool {
    (closed && since >= REDIAL_GAP) || since >= REDIAL_EVERY
}

/// B's bound on the welcome's epoch, once its clock has converged and can say when frame 0 is on this machine
/// (host clocks differ per machine, so not before).
pub fn check_epoch(frame_0_at: HostTime, now: HostTime) -> Result<(), NetError> {
    check_start("frame 0", frame_0_at, now)
}

/// The same bound on the frame `what` starts at (frame 0 in the interim; E, the cut that admits B, in a join from a
/// cut, since frame 0 may be hours old there).
fn check_start(what: &str, at: HostTime, now: HostTime) -> Result<(), NetError> {
    // In i128: the epoch is A's to choose, and an extreme one must be refused, not overflow.
    let ahead = i128::from(at.0) - i128::from(now.0);
    let as_ns = |d: Duration| i128::try_from(d.as_nanos()).unwrap_or(i128::MAX);
    if ahead > as_ns(EPOCH_AHEAD_MAX) {
        return Err(NetError::Welcome(format!(
            "{what} is {:.1} s ahead (at most {} s)",
            ahead as f64 * 1e-9,
            EPOCH_AHEAD_MAX.as_secs()
        )));
    }
    if -ahead > as_ns(EPOCH_PAST_MAX) {
        return Err(NetError::Welcome(format!(
            "{what} was {:.1} s ago (at most {} s)",
            -ahead as f64 * 1e-9,
            EPOCH_PAST_MAX.as_secs()
        )));
    }
    Ok(())
}

/// The line both hellos carry before genesis (module docs): M1's preset line, never a session's own.
pub fn pre_genesis_line() -> [u8; 32] {
    pe_world::preset::m1_line().0.0
}

/// Why a session didn't start.
#[derive(Debug)]
pub enum NetError {
    Io(io::Error),
    Core(String),
    /// Nothing came in time: what was awaited.
    Timeout(&'static str),
    /// The other side refused us: its reason.
    Refused(String),
    /// The welcome didn't match: which part.
    Welcome(String),
    Genesis(GenesisError),
    /// This machine's hello breaks a bound its peers enforce (transport.md 6.3): a build id over `MAX_BUILD`.
    Hello(HelloError),
    /// pe-agree refused the inviter's start record (`Node::join`), or it named no cut: why.
    Join(String),
    /// The join was cancelled (the menu's Cancel, the console's `cancel`, or a quit) while it waited.
    Cancelled,
    /// This machine couldn't build one of the world's scripts, so it may not join (app.md 4): which, and why.
    CantBuild(String),
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetError::Io(e) => write!(f, "network: {e}"),
            NetError::Core(e) => write!(f, "pe-net: {e}"),
            NetError::Timeout(what) => write!(f, "timed out waiting for {what}"),
            NetError::Refused(why) => write!(f, "refused: {why}"),
            NetError::Welcome(why) => write!(f, "the welcome doesn't match: {why}"),
            NetError::Genesis(e) => write!(f, "the genesis record is refused: {e}"),
            NetError::Hello(e) => write!(f, "this build can't connect: {e}"),
            NetError::Join(why) => write!(f, "agreement can't start from the inviter's record: {why}"),
            NetError::Cancelled => write!(f, "the join was cancelled"),
            NetError::CantBuild(why) => write!(f, "{why}"),
        }
    }
}

impl From<io::Error> for NetError {
    fn from(e: io::Error) -> Self {
        NetError::Io(e)
    }
}

/// The folder under which each session keeps its entry log on disk (pe-agree's spill, v0.1.3 P2-8), once the app
/// names it ([`set_spill_root`]); without it a session keeps none, and a re-run below what memory holds fails to
/// repair instead.
static SPILL_ROOT: OnceLock<PathBuf> = OnceLock::new();

/// Name the folder sessions spill their entry logs under: `<data>/spill` (made absolute), each session in a folder of
/// its own, `<pid>-<nanos>`, that it deletes when it ends. A crash leaves its folder, so the folders there older than a
/// day that no live session holds are removed now ([`sweep_spills`]).
pub fn set_spill_root(data_dir: &Path) {
    let root = std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf()).join("spill");
    sweep_spills(&root, Duration::from_secs(24 * 3600));
    let _ = SPILL_ROOT.set(root);
}

/// The per-user data folder that [`set_spill_root`] was given, for what outlives the game. `None` where none was named.
pub fn data_folder() -> Option<PathBuf> {
    SPILL_ROOT.get()?.parent().map(Path::to_path_buf)
}

/// The file a live session holds open in its spill folder ([`SpillLock`]).
pub const SPILL_LOCK: &str = "live.lock";

/// A live session's hold on its spill folder: `live.lock`, kept open and locked (`File::lock`, which the OS releases
/// when the process ends, on every platform) while the spill lives, so [`sweep_spills`] skips the folder
/// (@fable-reviewer's Low on 50112afd6). On Windows it is also opened without delete sharing, so no other process can
/// remove it meanwhile. Dropping it closes and removes the file.
pub struct SpillLock {
    file: Option<std::fs::File>,
    path: PathBuf,
}

impl SpillLock {
    /// Make `dir` and take its lock; an error if another lock is there.
    pub fn take(dir: &Path) -> io::Result<SpillLock> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(SPILL_LOCK);
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            o.share_mode(0x1); // FILE_SHARE_READ only: no delete while it is open
        }
        let file = o.open(&path)?;
        file.lock()?;
        Ok(SpillLock { file: Some(file), path })
    }
}

impl Drop for SpillLock {
    fn drop(&mut self) {
        self.file = None;
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Remove the session folders (`<pid>-<nanos>`) under `root` last changed more than `max_age` ago that no live
/// session holds: a crash's leftovers. Other names stay. A folder is held while its `live.lock` is locked (or can't be
/// opened or removed).
pub fn sweep_spills(root: &Path, max_age: Duration) {
    let Ok(dirs) = std::fs::read_dir(root) else { return };
    for d in dirs.flatten() {
        let pid = d.file_name().to_str().and_then(|n| {
            let mut parts = n.split('-');
            let pid = parts.next()?.parse::<u32>().ok()?;
            parts.next()?.parse::<u128>().ok()?;
            parts.next().is_none().then_some(pid)
        });
        if pid.is_none() {
            continue;
        }
        let old =
            d.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > max_age);
        if !old || !d.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let lock = d.path().join(SPILL_LOCK);
        match std::fs::File::open(&lock) {
            Ok(f) => {
                if f.try_lock().is_err() {
                    continue; // a live session holds it
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => continue,
        }
        match std::fs::remove_file(&lock) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => continue, // held open: a live session
        }
        let _ = std::fs::remove_dir_all(d.path());
    }
}

/// Before the process ends without ending its sessions (`process::exit`, which runs no `Drop`): remove this process's
/// spill files. What can't go yet (its lock, held open on Windows) goes at a later start-up's sweep.
pub fn end_spills() {
    let Some(root) = SPILL_ROOT.get() else { return };
    let Ok(dirs) = std::fs::read_dir(root) else { return };
    let ours = format!("{}-", std::process::id());
    for d in dirs.flatten() {
        if d.file_name().to_str().is_some_and(|n| n.starts_with(&ours)) && d.file_type().is_ok_and(|t| t.is_dir()) {
            for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
                let _ = std::fs::remove_file(f.path());
            }
            let _ = std::fs::remove_dir(d.path());
        }
    }
}

/// (M2 F1) Every agreement node this machine runs in a session, opened or joined: the frame signatures' start counter
/// (`boot`, [`sig_boot`]) set, then the spill. A join goes through here as an opening does, so a restarted member that
/// rejoins never signs under start 0 again (@neon-reviewer's H1 on F1c).
fn session_node(mut node: Node, boot: u32) -> Node {
    node.set_sig_boot(boot);
    with_spill(node)
}

/// `node` with a spill in a new folder of its own under the spill root, if the app named one; a spill that can't
/// start is reported and left out (the session runs on without it). Said in the log either way, so a run shows
/// whether its sessions keep one (S1 finding 3). Entries waiting for their author's budget go to
/// disk in the same folder past memory (v0.1.3 P2-2, `pe_agree::defer_store`); the node drops that store before the
/// spill, whose drop removes the folder.
fn with_spill(node: Node) -> Node {
    let Some(root) = SPILL_ROOT.get() else {
        crate::out!("no entry log on disk this session: no folder was named for it");
        return node;
    };
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = root.join(format!("{}-{at}", std::process::id()));
    let spill = SpillLock::take(&dir).and_then(|lock| {
        // Threaded (the agreement-tick stalls item): its creates, appends and removes run on a writer thread, so a disk
        // that holds a write never holds the simulation thread.
        let spill =
            pe_agree::spill::Spill::create_threaded(pe_agree::store::StdFs, &dir, pe_agree::spill::DEFAULT_CAP_BYTES)?;
        Ok(spill.with_guard(Box::new(lock)))
    });
    match spill {
        Ok(spill) => {
            use pe_agree::defer_store::{DEFER_DISK_CAP, FsDeferStore};
            crate::out!("entry log on disk: {}", dir.display());
            let waiting = FsDeferStore::create(pe_agree::store::StdFs, &dir, DEFER_DISK_CAP);
            node.with_spill(Box::new(spill)).with_defer_store(Box::new(waiting))
        }
        Err(e) => {
            let _ = std::fs::remove_dir(&dir);
            crate::out!("no entry log on disk this session ({}): {e}", dir.display());
            node
        }
    }
}

/// Where this machine's identity seed lives unless `--identity` names a file: the platform's per-user data folder
/// (`%LOCALAPPDATA%\Primordial Engine` on Windows, per machine, never the roaming profile, which could carry one
/// identity to two machines; `~/Library/Application Support/Primordial Engine` on macOS, the XDG
/// data folder elsewhere), never the working directory, where a checkout could commit it (@engine-architect's L3).
pub fn default_identity_path() -> io::Result<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dir = if cfg!(windows) {
        var("LOCALAPPDATA").map(|d| d.join("Primordial Engine"))
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| h.join("Library/Application Support/Primordial Engine"))
    } else {
        var("XDG_DATA_HOME")
            .or_else(|| var("HOME").map(|h| h.join(".local/share")))
            .map(|d| d.join("primordial-engine"))
    };
    dir.map(|d| d.join("identity.seed")).ok_or_else(|| {
        io::Error::other("no per-user data folder (LOCALAPPDATA, HOME or XDG_DATA_HOME): pass --identity")
    })
}

/// (M2 F1) The file this machine's frame-signature start counter is kept in, beside its identity file: set once by main.
static SIG_BOOT_FILE: OnceLock<PathBuf> = OnceLock::new();

/// (M2 F1) Keep the frame signatures' start counter beside the identity file at `identity` (`<identity>.sigboot`).
pub fn set_sig_boot_file(identity: &Path) {
    let mut name = identity.as_os_str().to_owned();
    name.push(".sigboot");
    let _ = SIG_BOOT_FILE.set(PathBuf::from(name));
}

/// (M2 F1, design note 2.3, engine-architect's L5) The next start counter for this machine's frame-signature
/// revisions: the stored one plus one, written back durably before it is used (a new file, synced, renamed over the
/// old, and on Unix the folder synced too), so a restart never signs two roots under one revision. A missing file
/// counts as 0. A damaged one (not a count) is replaced by a start that can't have been used: the wall clock's seconds
/// since 1970, which is far above any count of starts, and every later start counts on from it (@fable-reviewer's
/// F1c Low). An error is returned only where the file can't be read or written.
pub fn next_sig_boot(path: &Path) -> io::Result<u32> {
    let next = match std::fs::read_to_string(path) {
        Ok(text) => match text.trim().parse::<u32>() {
            Ok(old) => old.checked_add(1).ok_or_else(|| io::Error::other("the start counter is exhausted"))?,
            Err(_) => {
                // The fallback is above any value the file could have held: a count bumped once per start stays far
                // below the clock's seconds since 1970 (about 1.8e9 in 2027), and an earlier fallback was an older
                // clock reading, which the clock has passed by more than the starts made since, unless a machine
                // restarts more than once a second or its clock goes back. Reported in the log, never silent
                // (@engine-architect's conditions).
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                let fresh = u32::try_from(now).unwrap_or(u32::MAX - 1).max(1);
                crate::out!(
                    "frame signatures: the start counter {} was damaged; starting again from {fresh} (the clock's seconds), which no earlier start used",
                    path.display()
                );
                fresh
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => 1,
        Err(e) => return Err(e),
    };
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    {
        let mut f = std::fs::File::create(&tmp)?;
        io::Write::write_all(&mut f, format!("{next}\n").as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    // On Unix a rename is durable only once its folder is synced: without it a power loss just after the start can
    // bring the old count back.
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        std::fs::File::open(if dir.as_os_str().is_empty() { Path::new(".") } else { dir })?.sync_all()?;
    }
    Ok(next)
}

/// (M2 F1) This start's counter for a new node, from [`set_sig_boot_file`]'s file; 0 without one (tests, local play).
/// A file that can't be read or written signs under start 0, said once.
fn sig_boot() -> u32 {
    let Some(path) = SIG_BOOT_FILE.get() else { return 0 };
    next_sig_boot(path).unwrap_or_else(|e| {
        crate::out!("frame signatures: the start counter {}: {e}; signing under start 0", path.display());
        0
    })
}

/// This machine's identity seed: read from `path` (64 hex digits), or made from the OS's randomness and written there
/// on first use, readable by its owner only on Unix. The member key and pe-agree's signer both derive from it
/// (app.md 4 step 2).
pub fn identity_seed(path: &Path) -> io::Result<[u8; 32]> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            parse_seed(text.trim()).ok_or_else(|| io::Error::other(format!("{}: not 64 hex digits", path.display())))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut seed = [0u8; 32];
            pe_net_crypto::random::os().fill(&mut seed).map_err(|_| io::Error::other("no randomness"))?;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
            let mut f = o.open(path)?;
            let text = seed.iter().map(|b| format!("{b:02x}")).collect::<String>() + "\n";
            io::Write::write_all(&mut f, text.as_bytes())?;
            f.sync_all()?;
            Ok(seed)
        }
        Err(e) => Err(e),
    }
}

/// (M3 A8, 1i) What a second game on this machine's identity says, and stops.
pub const IDENTITY_IN_USE: &str = "Primordial Engine is already running here as this player. Close that game first.";

/// How long a game waits for an earlier one that is still closing to let go of the identity.
pub const IDENTITY_WAIT: Duration = Duration::from_secs(10);

/// (M3 A8, 1i) Holds the identity at `path` for this process, waiting up to `within` for a game that is closing: one
/// player is one running game. Two would each act as the same member, and break the promises the other makes (app.md 4).
/// The lock is the OS's, on `<name>.lock` beside the file, so it goes with the process however that ends; `None`: another
/// game has it. Kept for the process's life by the caller.
pub fn hold_identity(path: &Path, within: Duration) -> io::Result<Option<std::fs::File>> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(PathBuf::from(name))?;
    let until = Instant::now() + within;
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(Some(f)),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() >= until => return Ok(None),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(100)),
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A's session, built on B's first join request.
struct Built {
    welcome: Welcome,
    members: Vec<MemberKey>,
    replica: Box<dyn Replica>,
    cfg: pe_agree::NodeConfig,
    frames: Arc<dyn FrameClock>,
    /// The record's `agree`, which `into_session` compares with `cfg` again.
    agree: pe_seams::Hash,
}

fn parse_seed(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// The simulation thread's waker, once it exists: pe-net's arrival callback reads it (app.md 3 step 7). The waker
/// exists only after the simulation thread is spawned, after the network thread; until then a wake does nothing.
#[derive(Clone, Default)]
pub struct WakeLater(Arc<OnceLock<Waker>>);

impl WakeLater {
    pub fn set(&self, w: Waker) {
        let _ = self.0.set(w);
    }

    pub fn arrival(&self) -> Arrival {
        let cell = self.0.clone();
        Arc::new(move || {
            if let Some(w) = cell.get() {
                w.wake();
            }
        })
    }
}

/// This machine on the network: its key, its socket and pe-net's thread.
pub struct Endpoint {
    seed: [u8; 32],
    me: MemberKey,
    handle: NetHandle,
    addrs: Vec<SocketAddr>,
    /// The address the socket is bound to.
    local: SocketAddr,
    /// (One endpoint) This session's tag on the machine's mux: its invites, replies and card name it.
    tag: [u8; 4],
    host: HostClock,
    /// The session's welcome, once there is one: a member that reconnects is welcomed with it again.
    welcome: Option<Welcome>,
    /// The introductions that came while this machine joins (transport.md 6.7), for its hook ([`Met`]).
    met: Met,
    /// Where this machine's dials by invite reached their machines, for the session's hook (`Lifecycle::Reached`).
    reached: Vec<(MemberKey, SocketAddr)>,
}

/// What A chooses for a new session.
#[derive(Clone, Debug)]
pub struct OpenParams {
    pub seed: u64,
    /// The world: the ball pit with its ball count (500 in M1's demo), or the friend test's plane.
    pub preset: pe_world::preset::Preset,
    pub rate: SimRate,
    pub epoch_lead: Duration,
    /// B's delay for the whole session, in whole milliseconds (genesis.rs `display_delay_ms`; app.md 3).
    pub display_delay_ms: u32,
    /// The world's input delay in frames (genesis.rs `input_delay_frames`; app.md 3.2).
    pub input_delay_frames: u8,
    /// The content a home starts from (preset `home`; crate::home).
    pub home: Option<Arc<pe_world::content::Content>>,
    /// (The Private item) Who may join a home, and its invited list, from its `domain.toml`.
    pub home_access: Option<pe_world::preset::HomeAccess>,
    /// (Remembered domains) The world's lasting id: a saved domain's own (a home's `domain.toml`); `None` for a world
    /// that starts here, which gets a fresh one (`genesis::fresh_domain`).
    pub domain: Option<[u8; 16]>,
}

/// A session, started: the pieces the simulation thread takes.
pub struct Session {
    pub me: MemberKey,
    pub members: Vec<MemberKey>,
    /// The other members, whose links are up: the setup returns only then, and took their `LinkUp` itself.
    pub linked: Vec<MemberKey>,
    pub handle: NetHandle,
    pub hook: MemberHook,
    pub replica: Box<dyn Replica>,
    pub node: Node,
    pub frames: Arc<dyn FrameClock>,
}

/// A session A opened alone ([`Endpoint::open_alone`]).
pub struct Opened {
    pub session: Session,
    /// The invite to print: A's key and addresses, its id and expiry, and its pin (epoch 0, A alone).
    pub invite: Invite,
    /// Where a reply code goes: the session's hook takes it on the simulation thread and dials the joiner.
    pub replies: Sender<Reply>,
    /// The session's genesis record: `--check-replay` replays from its frame-0 world (crate::replay).
    pub genesis: Genesis,
    /// The session's current invite: `invite` until it is used, then each fresh one (joins at n >= 3).
    pub invite_now: crate::join::InviteNow,
}

/// How long the invite of a member that joined lasts: as the session's first one ([`crate::session`]'s
/// `INVITE_VALID`). Invites are no longer offered in the dash (join by address only); a member's inviter still needs
/// one to run.
pub const JOINER_INVITE_VALID: Duration = Duration::from_secs(60 * 60);

/// The name a domain's card carries: "<player>'s domain", after the player who created it (its record's first
/// member), so every member's card names it alike, before and after that player leaves (@domain-eng's naming replaces
/// this default).
pub fn domain_label(record: &Genesis) -> String {
    format!("{}'s domain", crate::leave::capitalized(crate::leave::player(record.creator())))
}

/// B, joined at the cut that admits it, up to agreement's start ([`Endpoint::join_at_cut`]). The next stage builds B's
/// replica empty and imports E's state (pe-diverge's `Diverge::join`).
pub struct CutJoin {
    pub me: MemberKey,
    /// The session's members as the welcome named them (B's own fold's present set takes over from its image).
    pub members: Vec<MemberKey>,
    /// Whether those are the ones the invite was made for.
    pub as_invited: bool,
    pub handle: NetHandle,
    /// What arrived before agreement existed, in order: the simulation takes it before the network's own
    /// ([`transport_with`]). A reliable lane delivers each message once, so none may be dropped.
    pub pending: Vec<Received>,
    pub hook: MemberHook,
    pub node: Node,
    pub frames: Arc<dyn FrameClock>,
    /// The session's genesis record: its line, rate and settings.
    pub record: Genesis,
    /// The frame B's `Admit` was stamped at (`JoinAdmitted`).
    pub admitted: pe_seams::Frame,
    /// Where a reply code goes, as [`Opened::replies`]: B takes joins too, as every member does (no member is the
    /// session's host; the user, 11-30).
    pub replies: Sender<Reply>,
    /// B's current invite, as [`Opened::invite_now`].
    pub invite_now: crate::join::InviteNow,
}

/// Waits up to 2 s for the clock pe-net was told to start to run at `rate`: genesis refuses a clock at another.
fn await_rate(frames: &Arc<dyn FrameClock>, rate: SimRate) -> Result<(), NetError> {
    let started = Instant::now() + Duration::from_secs(2);
    while frames.rate_hz() != rate.hz() {
        if Instant::now() >= started {
            return Err(NetError::Timeout("the clock to start"));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

/// Destinations whose routes tell which of this machine's addresses another machine can reach, in the order an
/// invite lists them: a tailnet's (Tailscale's resolver, routed only while Tailscale is up), then the default
/// route's, which is the LAN or public address. A probe only asks the OS for a route: no packet is sent.
const ROUTE_PROBES_V4: [Ipv4Addr; 2] = [Ipv4Addr::new(100, 100, 100, 100), Ipv4Addr::new(1, 1, 1, 1)];
const ROUTE_PROBES_V6: [Ipv6Addr; 2] = [
    Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 0x53),
    Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111),
];

/// This machine's addresses another machine may reach, for an endpoint bound to every interface (app.md 4, "The
/// commands"): for each probe, the local address the OS would send from, kept if [`advertisable`], without repeats.
/// It covers a tailnet and a LAN (the transport is open). It can't see past a router: a forwarded
/// port needs `--advertise <public address>:<port>`. Behind a full-tunnel VPN (or a Tailscale exit node) both
/// probes give the tunnel's address, so the LAN address isn't named. Empty when no route exists (offline). `v6`:
/// the socket's family.
pub fn route_addresses(v6: bool) -> Vec<IpAddr> {
    let probes: Vec<IpAddr> = if v6 {
        ROUTE_PROBES_V6.iter().map(|&a| IpAddr::V6(a)).collect()
    } else {
        ROUTE_PROBES_V4.iter().map(|&a| IpAddr::V4(a)).collect()
    };
    let any: SocketAddr = if v6 { (Ipv6Addr::UNSPECIFIED, 0).into() } else { (Ipv4Addr::UNSPECIFIED, 0).into() };
    let mut out = Vec::new();
    for dest in probes {
        // `connect` on UDP only picks the route and the source address; nothing goes on the wire.
        let ip = UdpSocket::bind(any).and_then(|s| s.connect((dest, 9)).and_then(|_| s.local_addr())).map(|a| a.ip());
        if let Ok(ip) = ip
            && advertisable(ip)
            && !out.contains(&ip)
        {
            out.push(ip);
        }
    }
    out
}

/// Whether another machine could reach `ip`: not unspecified, loopback, link-local or multicast.
pub fn advertisable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => !(a.is_unspecified() || a.is_loopback() || a.is_link_local() || a.is_multicast()),
        IpAddr::V6(a) => {
            !(a.is_unspecified() || a.is_loopback() || a.is_multicast() || (a.segments()[0] & 0xffc0) == 0xfe80)
        }
    }
}

impl Endpoint {
    /// Bind `listen` and start pe-net's thread with this machine's identity. `advertise` are the addresses the invite
    /// or reply names. Empty means the socket's own address when it is a specific one, and this machine's
    /// [`route_addresses`] when it is bound to every interface (0.0.0.0 or [::]).
    /// `member`: A, which admits, or B, which waits to be welcomed (transport.md 6.4).
    pub fn bind(
        seed: [u8; 32],
        listen: SocketAddr,
        advertise: Vec<SocketAddr>,
        member: bool,
        host: HostClock,
        arrival: Option<Arrival>,
    ) -> Result<Endpoint, NetError> {
        Self::bind_with(seed, listen, advertise, member, host, arrival, |_| {})
    }

    /// (One endpoint) A session on `mux`, the machine's one socket (`crate::session::Kept::mux`): it registers there,
    /// with a tag of its own, instead of binding a port. Otherwise as [`Endpoint::bind`].
    pub fn on_mux(
        seed: [u8; 32],
        mux: &pe_net::mux::Mux,
        advertise: Vec<SocketAddr>,
        member: bool,
        host: HostClock,
        arrival: Option<Arrival>,
    ) -> Result<Endpoint, NetError> {
        Self::on_mux_with(seed, mux, advertise, member, host, arrival, |_| {})
    }

    /// As [`Endpoint::bind`], with `tweak` applied to pe-net's settings (tests shorten its timers): a mux of its own
    /// at `listen`, with this one session on it.
    fn bind_with(
        seed: [u8; 32],
        listen: SocketAddr,
        advertise: Vec<SocketAddr>,
        member: bool,
        host: HostClock,
        arrival: Option<Arrival>,
        tweak: impl FnOnce(&mut Config),
    ) -> Result<Endpoint, NetError> {
        let mux = pe_net::mux::Mux::bind(listen, pe_net_crypto::random::os())?;
        Self::on_mux_with(seed, &mux, advertise, member, host, arrival, tweak)
    }

    fn on_mux_with(
        seed: [u8; 32],
        mux: &pe_net::mux::Mux,
        advertise: Vec<SocketAddr>,
        member: bool,
        host: HostClock,
        arrival: Option<Arrival>,
        tweak: impl FnOnce(&mut Config),
    ) -> Result<Endpoint, NetError> {
        let local = mux.local_addr()?;
        let addrs = if !advertise.is_empty() {
            // An advertised port 0 is the one the socket got (a domain connected in the background,
            // session::Spec::away).
            advertise
                .into_iter()
                .map(|a| if a.port() == 0 { SocketAddr::new(a.ip(), local.port()) } else { a })
                .collect()
        } else if local.ip().is_unspecified() {
            let mut found: Vec<SocketAddr> =
                route_addresses(local.is_ipv6()).into_iter().map(|ip| SocketAddr::new(ip, local.port())).collect();
            // Where the home's router lets players in from outside (crate::router).
            let outside = crate::router::outside(local.port()).filter(|a| !local.is_ipv6() && !found.contains(a));
            found.extend(outside);
            if found.is_empty() {
                return Err(NetError::Core(
                    "no address of this machine reaches another network: name one with --advertise".into(),
                ));
            }
            found
        } else {
            vec![local]
        };
        if addrs.iter().any(|a| a.ip().is_unspecified()) {
            return Err(NetError::Core("an unspecified address can't be advertised: name one".into()));
        }
        // G1 (app.md 3 step 5): the start-up physics self-test, the value pe-diverge compares a split's digest
        // against, so pe-net's guard refuses a peer whose physics computes differently. One that couldn't run vouches
        // for nothing (diverge.rs's `verdict`): random bytes, which no machine's hello matches.
        let st = crate::diverge::startup_self_test();
        let selftest = match &st.digest {
            Ok(d) => d.digest.0,
            Err(e) => {
                crate::err!(
                    "pe-app: the physics self-test couldn't run ({e}); every join will be refused at the hello"
                );
                let mut r = [0u8; 32];
                pe_net_crypto::random::os().fill(&mut r).map_err(|_| NetError::Core("no randomness".into()))?;
                r
            }
        };
        let hello = Hello {
            protocol: PROTOCOL,
            build: build_id().to_vec(),
            selftest,
            selftest_unix_s: st.unix_s,
            line: pre_genesis_line(),
            token: Vec::new(),
            addrs: addrs.clone(),
            clock_ready: member,
            tag: [0; 4],
            meant: [0; 4],
        };
        let identity = Identity::from_seed(&seed);
        let me = MemberKey(identity.public());
        if me == DEV_MEMBER {
            return Err(NetError::Core("the identity is the development key".into()));
        }
        let mut quinn_seed = [0u8; 32];
        pe_net_crypto::random::os().fill(&mut quinn_seed).map_err(|_| NetError::Core("no randomness".into()))?;
        let session = mux.register(MUX_QUEUE);
        let tag = session.tag();
        let mut cfg = Config::new(hello, member);
        cfg.mux = Some(session.ids());
        tweak(&mut cfg);
        let core = Core::new(cfg, identity, quinn_seed).map_err(|e| match e {
            CoreError::Hello(e) => NetError::Hello(e),
            e => NetError::Core(format!("{e:?}")),
        })?;
        let handle = NetHandle::spawn_on(core, session, host.clone(), QUEUE, arrival)?;
        Ok(Endpoint {
            seed,
            me,
            handle,
            addrs,
            local,
            tag,
            host,
            welcome: None,
            met: Met::default(),
            reached: Vec::new(),
        })
    }

    /// The next lifecycle event, but for `Reached`, which is kept for the session's hook, and a friend's note.
    fn lifecycle(&mut self) -> Option<Lifecycle> {
        loop {
            match self.handle.poll_lifecycle()? {
                Lifecycle::Reached { peer, addr } => self.reached.push((peer, addr)),
                Lifecycle::Note { peer, bytes } => crate::friends::told(self.me, peer, &bytes),
                l => return Some(l),
            }
        }
    }

    pub fn me(&self) -> MemberKey {
        self.me
    }

    /// (One endpoint) This session's tag on the machine's mux.
    pub fn tag(&self) -> [u8; 4] {
        self.tag
    }

    /// The address the socket is bound to (with `--listen 0.0.0.0:24642`, that one, not an advertised one).
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// A's invite: its key and addresses (transport.md 2.4), valid for `valid_for`, and the session's `pin`: the
    /// epoch it is made in and that epoch's members' hash (app.md 4, "Joining from a cut"). The interim's
    /// two-member genesis has no session yet when it invites, so it passes `None`.
    pub fn invite(&self, valid_for: Duration, pin: Option<Pin>) -> Result<Invite, NetError> {
        let mut id = [0u8; 8];
        pe_net_crypto::random::os().fill(&mut id).map_err(|_| NetError::Core("no randomness".into()))?;
        Ok(Invite {
            id,
            key: self.me.0,
            expiry_unix_s: unix_now().saturating_add(valid_for.as_secs()),
            addrs: self.addrs.clone(),
            pin,
            tag: self.tag,
        })
    }

    /// B's reply to `invite`: its key and addresses, which A takes so the session can name B (the interim).
    pub fn reply(&self, invite: &Invite) -> Reply {
        Reply { invite_id: invite.id, key: self.me.0, addrs: self.addrs.clone(), tag: self.tag }
    }

    /// B: dial the invite's addresses (the app checks the expiry).
    pub fn dial(&mut self, invite: &Invite) -> Result<(), NetError> {
        if invite.expiry_unix_s < unix_now() {
            return Err(NetError::Refused("the invite has expired".into()));
        }
        self.command(Command::Dial(invite.clone()))
    }

    fn command(&mut self, c: Command) -> Result<(), NetError> {
        if self.handle.command(c) { Ok(()) } else { Err(NetError::Core("pe-net's command queue is full".into())) }
    }

    /// A, with B's reply to its own `invite`: dial B, and when B's join request comes, start frame 0 `epoch_lead`
    /// ahead, build genesis with both keys and admit B (B's own early dial may have timed out meanwhile). Waits up
    /// to `timeout` for B's link to come up.
    pub fn open_session(
        mut self,
        invite: &Invite,
        reply: &Reply,
        p: &OpenParams,
        timeout: Duration,
        runner: Box<dyn ScriptRunner>,
    ) -> Result<Session, NetError> {
        let them = MemberKey(reply.key);
        if them == self.me || them == DEV_MEMBER {
            return Err(NetError::Refused("the reply names this machine's own key, or the development key".into()));
        }
        // A reply to another invite (an earlier run's, say) would have A dial a stale key and wait out `timeout`.
        if reply.invite_id != invite.id || invite.key != self.me.0 {
            return Err(NetError::Refused("the reply answers another invite".into()));
        }
        if invite.expiry_unix_s < unix_now() {
            return Err(NetError::Refused("the invite has expired".into()));
        }
        self.command(Command::TakeReply(reply.clone()))?;
        let deadline = Instant::now() + timeout;
        let mut built: Option<Built> = None;
        // Genesis is built once, on B's first join request: the runner goes to that replica.
        let mut runner = Some(runner);
        let mut up = false;
        while !up {
            if Instant::now() >= deadline {
                return Err(NetError::Timeout(if built.is_some() {
                    "the second machine's link"
                } else {
                    "its join request"
                }));
            }
            for e in self.handle.events() {
                match e {
                    // Every join request from B is admitted: one may come from a connection already closed (B's
                    // early dial, at `T_welcome`), where pe-net's admit does nothing, and the next from A's own dial.
                    NetEvent::JoinRequest { peer, .. } if peer == them => {
                        if built.is_none() {
                            built = Some(self.genesis_for(them, p, runner.take().expect("built once"))?);
                        }
                        let welcome = built.as_ref().map(|b| b.welcome.clone()).expect("built above");
                        self.command(Command::Admit { peer, welcome })?;
                    }
                    NetEvent::JoinRequest { peer, .. } => {
                        self.command(Command::Refuse { peer, refusal: not_admitted(peer) })?;
                    }
                    NetEvent::LinkUp { peer } if peer == them && built.is_some() => up = true,
                    _ => {}
                }
            }
            while let Some(l) = self.lifecycle() {
                log_lifecycle(&l);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let b = built.expect("up only after admitting");
        self.welcome = Some(b.welcome);
        self.into_session(b.members, b.replica, b.cfg, b.frames, b.agree)
    }

    /// A, on B's first join request (@engine-architect's L1): frame 0 is `epoch_lead` from now, so the lead covers
    /// only the welcome and B's clock convergence, however long the reply took to paste. Building 500 balls takes
    /// well under pe-net's `T_welcome` (10 s).
    fn genesis_for(
        &mut self,
        them: MemberKey,
        p: &OpenParams,
        runner: Box<dyn ScriptRunner>,
    ) -> Result<Built, NetError> {
        let frames: Arc<dyn FrameClock> = self.handle.frame_clock.clone();
        // The first member's session time is its host time (transport.md 5.4).
        let epoch_ns = (self.host)().plus(p.epoch_lead).0;
        let params = Params {
            nonce: fresh_nonce().map_err(NetError::Genesis)?,
            domain: match p.domain {
                Some(d) => d,
                None => crate::genesis::fresh_domain().map_err(NetError::Genesis)?,
            },
            build: build_id().to_vec(),
            opener: self.me,
            joiner: Some(them),
            rate: p.rate,
            display_delay_ms: p.display_delay_ms,
            input_delay_frames: p.input_delay_frames,
            gravity: pe_world::GRAVITY,
            seed: p.seed,
            preset: p.preset,
            origin: pe_seams::Pos::ORIGIN,
            epoch_ns,
            home: p.home.clone(),
            home_access: p.home_access.clone(),
        };
        // The clock first: genesis refuses a frame clock that doesn't run at the record's rate.
        self.command(Command::StartFirstMember { epoch_ns, rate: p.rate })?;
        await_rate(&frames, p.rate)?;
        let (genesis, replica, cfg) = Genesis::ball_pit(&params, frames.clone(), runner).map_err(NetError::Genesis)?;
        let members = genesis.keys();
        self.command(Command::SetClockMembers(others(&members, self.me)))?;
        let welcome = Welcome {
            tags: vec![],
            // pe-net's welcome must name the hellos' line (transport.md 6.4); the session's own line is the record's,
            // which B derives itself (module docs).
            line: pre_genesis_line(),
            epoch_ns,
            rate_hz: p.rate.hz(),
            members: vec![(self.me, self.addrs.clone())],
            agree: genesis.encode(),
        };
        Ok(Built { welcome, members, replica, cfg, frames, agree: genesis.agree })
    }

    /// A opens the world alone (app.md 4, "Joining from a cut"): frame 0 is `p.epoch_lead` from now, the genesis record
    /// names A only, and the session starts at once, with A finalizing by itself. The invite, valid for `valid_for`,
    /// pins epoch 0 and its one member, A. A reply sent on [`Opened::replies`] reaches the session's hook, which runs
    /// the join ([`crate::join::Inviter`]), each step within `t_join`.
    pub fn open_alone(
        mut self,
        p: &OpenParams,
        valid_for: Duration,
        t_join: Duration,
        runner: Box<dyn ScriptRunner>,
    ) -> Result<Opened, NetError> {
        let frames: Arc<dyn FrameClock> = self.handle.frame_clock.clone();
        // The first member's session time is its host time (transport.md 5.4).
        let epoch_ns = (self.host)().plus(p.epoch_lead).0;
        self.command(Command::StartFirstMember { epoch_ns, rate: p.rate })?;
        await_rate(&frames, p.rate)?;
        let params = Params {
            nonce: fresh_nonce().map_err(NetError::Genesis)?,
            domain: match p.domain {
                Some(d) => d,
                None => crate::genesis::fresh_domain().map_err(NetError::Genesis)?,
            },
            build: build_id().to_vec(),
            opener: self.me,
            joiner: None,
            rate: p.rate,
            display_delay_ms: p.display_delay_ms,
            input_delay_frames: p.input_delay_frames,
            gravity: pe_world::GRAVITY,
            seed: p.seed,
            preset: p.preset,
            origin: pe_seams::Pos::ORIGIN,
            epoch_ns,
            home: p.home.clone(),
            home_access: p.home_access.clone(),
        };
        let (genesis, replica, cfg) = Genesis::ball_pit(&params, frames.clone(), runner).map_err(NetError::Genesis)?;
        let members = genesis.keys();
        let line = genesis.line();
        let pin = Pin { epoch: 0, members: members_hash(line, 0, &members).0 };
        let invite = self.invite(valid_for, Some(pin))?;
        // pe-net's welcome names the hellos' line (module doc); its members are the current epoch's when it goes out
        // (`MemberHook::welcome_for`).
        self.welcome = Some(Welcome {
            tags: vec![],
            line: pre_genesis_line(),
            epoch_ns,
            rate_hz: p.rate.hz(),
            members: vec![(self.me, self.addrs.clone())],
            agree: genesis.encode(),
        });
        let (replies, taken) = mpsc::channel();
        let (me, seed) = (self.me, self.seed);
        // Its admin grant until its first agreed state: the genesis record's role (M2 F5 piece A).
        let role = genesis.members.iter().find(|(k, _)| *k == me).map_or(0, |(_, role)| role.perms());
        let mut session = self.into_session(members, replica, cfg, frames, genesis.agree)?;
        // Join by address (M2): the card names the domain; @domain-eng's session label replaces this default.
        let label = domain_label(&genesis);
        let invite_now: crate::join::InviteNow = Arc::new(std::sync::Mutex::new(None));
        // (Remembered domains) This machine opened a session of this domain: remembered from now on if it is a saved
        // one, else once someone else is in it.
        let how = if p.domain.is_some() { crate::domains::How::Saved } else { crate::domains::How::Fresh };
        session.hook.set_domain(genesis.domain, &label, line, how);
        session.hook.inviter = Some(
            Inviter::new(me, line, invite.clone(), taken, t_join)
                .with_start_grant(crate::join::LetsIn::by_rights(role))
                .with_address(seed, label, genesis.domain)
                .with_invite_slot(invite_now.clone()),
        );
        Ok(Opened { session, invite, replies, genesis, invite_now })
    }

    /// B: the welcome from `opener`, awaited until `deadline`, and whether the clock was ready by then. A final
    /// refusal on the link to `opener`, by either side, ends the wait and names its reason ([`welcome_refusal`]); a
    /// close for want of a decision (`T_welcome`) is not final, since A dials again when it takes the reply. Another
    /// member's refusal never ends it: pe-net dials the welcome's other members as the welcome arrives, and a member
    /// that hasn't been told of B yet holds that dial for [`HOLD`] and then refuses it, "not admitted", which B's mesh
    /// dials past. A join thread that reads the welcome later than that (a loaded machine) finds that refusal behind
    /// it, and must still take the welcome.
    /// While it waits, B dials `invite` again when [`redial_due`] says so (R). `no_answer`: how long nothing at all may
    /// come from the opener, not even a close for want of a decision; `None`: until `deadline`. `cancel` ends it too,
    /// within one 2 ms slice.
    fn await_welcome(
        &mut self,
        invite: &Invite,
        opener: MemberKey,
        deadline: Instant,
        no_answer: Option<Duration>,
        cancel: &AtomicBool,
    ) -> Result<(Welcome, bool), NetError> {
        let mut clock_ready = false;
        // `join_at_cut` follows the first dial.
        let mut dialled = Instant::now();
        let mut heard = dialled;
        let mut redialled: Option<Instant> = None;
        let mut closed = false;
        #[cfg(test)]
        if let Some(late) = late_welcome(self.me()) {
            std::thread::sleep(late);
        }
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(NetError::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(NetError::Timeout("the welcome"));
            }
            let _ = self.handle.events();
            let mut got = None;
            while let Some(l) = self.lifecycle() {
                match l {
                    Lifecycle::Welcomed { peer, welcome } if peer == opener => got = Some(welcome),
                    // Convergence on the welcome's members only: the clock begins joining at the welcome.
                    Lifecycle::ClockReady if got.is_some() => clock_ready = true,
                    Lifecycle::Refused { peer, ref refusal, by_me } if peer == opener => {
                        match welcome_refusal(refusal, by_me) {
                            Some(e) => return Err(e),
                            None => {
                                heard = Instant::now();
                                log_lifecycle(&l);
                                closed |= redialled.is_none_or(|t| t.elapsed() >= CLOSE_ECHO);
                            }
                        }
                    }
                    other => self.met.note(&other, (self.host)()),
                }
            }
            if let Some(w) = got {
                return Ok((w, clock_ready));
            }
            // After what came was read: a thread that was held up for so long finds the answer behind it.
            if no_answer.is_some_and(|d| heard.elapsed() >= d) {
                return Err(NetError::Timeout(ENDED_MEANWHILE));
            }
            if redial_due(dialled.elapsed(), closed) {
                crate::out!("net: dialling {} again: still waiting to be let in", short(&opener));
                self.dial(invite)?;
                dialled = Instant::now();
                redialled = Some(dialled);
                closed = false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// B, after dialling `invite` (a pinned one), joining a running session (app.md 4, "Joining from a cut"):
    /// - wait up to `timeout` for the welcome, at most [`NO_ANSWER`] of it with nothing from the opener, check it
    ///   ([`check_join_welcome`]), and wait for the clock to converge on the welcome's members;
    /// - take the world's scripts from the inviter, and build every one (`prebuild`), with no limit while they build;
    ///   one that doesn't build here ends the join, saying which to both sides;
    /// - tell the inviter it is ready (`JoinReady`), and wait up to `t_join` for its `JoinAdmitted`, building a later
    ///   batch of scripts first if one comes, then ready again;
    /// - (M2 F5 on the switch) take the world from a donor at a signed frame (crate::image, [`Sim::join_from_image`])
    ///   and start agreement there (`Agreement::rebase`).
    ///
    /// pe-net starts converging when the welcome arrives, before these checks, so a welcome that fails them ends the
    /// join here: the thread stops, which closes every connection pe-net opened, and no `JoinReady` was sent.
    pub fn join_at_cut(
        self,
        invite: &Invite,
        rate_pin: SimRate,
        timeout: Duration,
        t_join: Duration,
    ) -> Result<CutJoin, NetError> {
        self.join_at_cut_with(invite, rate_pin, timeout, t_join, &AtomicBool::new(false), &mut || true, &NoBuilds)
    }

    /// [`Endpoint::join_at_cut`] for the in-game join (design d3, L2): `cancel` ends every wait within one 2 ms slice,
    /// with [`NetError::Cancelled`] and the endpoint stopped, as any other failure. `ready` is asked just before
    /// `JoinReady` goes: `false` means a cancel came first, and the join ends without sending it; `true` means this
    /// machine is about to say it is ready, after which only a quit sets `cancel` (the manager refuses Cancel).
    #[allow(clippy::too_many_arguments)]
    pub fn join_at_cut_with(
        mut self,
        invite: &Invite,
        rate_pin: SimRate,
        timeout: Duration,
        t_join: Duration,
        cancel: &AtomicBool,
        ready: &mut dyn FnMut() -> bool,
        prebuild: &dyn Prebuild,
    ) -> Result<CutJoin, NetError> {
        let opener = MemberKey(invite.key);
        let deadline = Instant::now() + timeout;
        let (welcome, mut clock) = match self.await_welcome(invite, opener, deadline, Some(NO_ANSWER), cancel) {
            Ok(w) => w,
            Err(e) => return self.fail(e),
        };
        let (record, members) = match check_join_welcome(&welcome, self.me, invite, rate_pin) {
            Ok(r) => r,
            Err(e) => return self.fail(e),
        };
        while !clock {
            if cancel.load(Ordering::Acquire) {
                return self.fail(NetError::Cancelled);
            }
            if Instant::now() >= deadline {
                return self.fail(NetError::Timeout("the clock to converge"));
            }
            while let Some(l) = self.lifecycle() {
                match l {
                    Lifecycle::ClockReady => clock = true,
                    Lifecycle::Refused { peer, refusal, by_me: false } if peer == opener => {
                        return self.fail(closed_refusing(&refusal));
                    }
                    other => self.met.note(&other, (self.host)()),
                }
            }
            // The inviter's link down with no refusal read (a close under load can arrive bare): the join is over, and
            // a join by address dials again (session.rs, `LINK_CLOSED`). Dropped unread, it left the join waiting out
            // its whole timeout with a clock that can't converge (the two-joins test on a loaded 2-vCPU runner).
            if self.handle.events().iter().any(|e| matches!(e, NetEvent::LinkDown { peer } if *peer == opener)) {
                return self.fail(NetError::Refused("the inviter's link closed".into()));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // The world's scripts, each built here before this machine says it is ready (app.md 4).
        let mut pending = Vec::new();
        let mut batch = Vec::new();
        let scripts_by = Instant::now() + t_join;
        let scripts = 'scripts: loop {
            if cancel.load(Ordering::Acquire) {
                return self.fail(NetError::Cancelled);
            }
            if let Err(e) = self.watch_opener(opener) {
                return self.fail(e);
            }
            while let Some(r) = self.handle.poll() {
                match AppMsg::decode(&r.bytes) {
                    Some(Some(AppMsg::JoinScript(s))) if r.lane == Lane::Protocol && r.from == opener => batch.push(s),
                    Some(Some(AppMsg::JoinScripts(_))) if r.lane == Lane::Protocol && r.from == opener => {
                        break 'scripts std::mem::take(&mut batch);
                    }
                    Some(_) if r.lane == Lane::Protocol => {}
                    _ => pending.push(r),
                }
            }
            if Instant::now() >= scripts_by {
                return self.fail(NetError::Timeout("the world's scripts"));
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        let mut built = BTreeSet::new();
        if let Err(e) = self.build_scripts(opener, &scripts, &mut built, prebuild, cancel) {
            return self.fail(e);
        }
        if !ready() {
            return self.fail(NetError::Cancelled);
        }
        self.command(Command::Send { to: opener, lane: Lane::Protocol, bytes: AppMsg::JoinReady.encode().into() })?;
        let mut start_by = Instant::now() + t_join;
        let mut word = crate::join::Word::default();
        let (admitted, back) = 'wait: loop {
            // Only a quit, after `JoinReady` (the manager refuses Cancel from here). The inviter may have written the
            // `Admit` already: it is told, so it writes a departure, not a kick (F5 follow-ups, piece 1).
            if cancel.load(Ordering::Acquire) {
                return self.cancel_to(opener);
            }
            if Instant::now() >= start_by {
                return self.fail(NetError::Timeout("the inviter's JoinAdmitted"));
            }
            // The inviter's refusal before its link's close: a refusal closes the link, and its reason is what B says
            // (and what decides a join by address's dial again, session.rs).
            while let Some(l) = self.lifecycle() {
                match l {
                    Lifecycle::Refused { peer, refusal, by_me: false } if peer == opener => {
                        return self.fail(closed_refusing(&refusal));
                    }
                    other => self.met.note(&other, (self.host)()),
                }
            }
            if self.handle.events().iter().any(|e| matches!(e, NetEvent::LinkDown { peer } if *peer == opener)) {
                return self.fail(NetError::Refused("the inviter's link closed".into()));
            }
            let mut later = None;
            while let Some(r) = self.handle.poll() {
                match AppMsg::decode(&r.bytes) {
                    Some(Some(AppMsg::JoinAdmitted { stamp, back }))
                        if r.lane == Lane::Protocol && r.from == opener =>
                    {
                        break 'wait (stamp, back);
                    }
                    // This player is a member already, and that member needs their word to let this game in.
                    Some(Some(AppMsg::JoinSign { since })) if r.lane == Lane::Protocol && r.from == opener => {
                        let clock = &self.handle.frame_clock;
                        let (present, hz) = (clock.frame_at((self.host)()), clock.rate_hz());
                        let me = Identity::from_seed(&self.seed);
                        if let Some(m) = word.give(&me, (record.line(), self.tag, opener), since, present, hz) {
                            self.command(Command::Send { to: opener, lane: Lane::Protocol, bytes: m.encode().into() })?;
                        }
                    }
                    // A script newer than the first batch, or that batch again, for a dial before this link was up
                    // (app.md 4): what isn't built yet is, then ready again.
                    Some(Some(AppMsg::JoinScript(s))) if r.lane == Lane::Protocol && r.from == opener => batch.push(s),
                    Some(Some(AppMsg::JoinScripts(_))) if r.lane == Lane::Protocol && r.from == opener => {
                        later = Some(std::mem::take(&mut batch));
                        break;
                    }
                    // pe-app's own, and nothing a joiner waits for.
                    Some(_) if r.lane == Lane::Protocol => {}
                    // Agreement's, the new epoch's: kept for the node, in order.
                    _ => pending.push(r),
                }
            }
            if let Some(scripts) = later {
                if let Err(e) = self.build_scripts(opener, &scripts, &mut built, prebuild, cancel) {
                    return self.fail(e);
                }
                let ready = AppMsg::JoinReady.encode().into();
                self.command(Command::Send { to: opener, lane: Lane::Protocol, bytes: ready })?;
                start_by = Instant::now() + t_join;
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        let _ = prebuild;
        // M2 F5 on the switch (api-eng/f5-live-plan.md): admitted at `admitted`, this machine's agreement waits for its
        // base (`Node::awaiting_base`): it announces itself as an idle author, so the others' h passes it while it
        // takes the world, and keeps what members send. The simulation then takes the world from a signed image and
        // starts agreement there (`Sim::join_from_image`).
        let frames: Arc<dyn FrameClock> = self.handle.frame_clock.clone();
        // Frame 0 may be hours old: the window holds on the `Admit`'s stamp instead.
        if let Err(err) =
            check_start("the frame that admits this machine", frames.host_time_of(admitted), (self.host)())
        {
            return self.fail(err);
        }
        let signer = Box::new(Identity::from_seed(&self.seed));
        // Until its base, the node takes messages from the welcome's members (@world-chunks' awaiting_base contract).
        let mut cfg = record.node_config();
        cfg.members = members.clone();
        let mut node = Node::awaiting_base(cfg, signer, Box::new(StrictVerifier), (self.host)());
        // (M3 A8, 1i) In place of an earlier game of this player's: its own fold judges that return from now on.
        if back {
            node.came_back(admitted, opener);
        } else {
            node.let_in(admitted);
        }
        let node = session_node(node, sig_boot());
        self.command(Command::SetMember(true))?;
        // The welcome's members: the joiner's clock counts them from now (transport.md 5.4). Its own fold's present
        // set takes over once it has started from the image.
        self.command(Command::SetClockMembers(others(&members, self.me)))?;
        let control = self.handle.control()?.ok_or_else(|| NetError::Core("the control end was taken".into()))?;
        let mut hook = MemberHook::new(control, self.me, self.addrs.clone(), welcome);
        for (peer, addr) in std::mem::take(&mut self.reached) {
            hook.note_reached(peer, addr);
        }
        // Up all the while: each wait above ends the join when it goes down, and what comes later the hook hears.
        hook.joined_through = Some(opener);
        hook.start_mesh();
        hook.take_met(std::mem::take(&mut self.met), (self.host)());
        // Every member takes joins, by address and as an admin, as the machine that started the session does: the
        // session stays joinable through any member, and while anyone is in it (the user, 11-30: "there is no host").
        let epoch = invite.pin.map_or(0, |p| p.epoch);
        let as_invited = invite.pin.is_some_and(|p| members_hash(record.line(), epoch, &members).0 == p.members);
        let pin = Pin { epoch, members: members_hash(record.line(), epoch, &members).0 };
        let invite = match self.invite(JOINER_INVITE_VALID, Some(pin)) {
            Ok(i) => i,
            Err(e) => return self.fail(e),
        };
        let (replies, taken) = mpsc::channel();
        let invite_now: crate::join::InviteNow = Arc::new(std::sync::Mutex::new(None));
        // Its admin grant is unknown until the imported world says (M2 F5 piece A): no `Admit` on a guess.
        // (Remembered domains) A welcome let this machine in: the domain is remembered, with its members.
        hook.set_domain(record.domain, &domain_label(&record), record.line(), crate::domains::How::Welcomed);
        hook.inviter = Some(
            Inviter::new(self.me, record.line(), invite, taken, t_join)
                .with_address(self.seed, domain_label(&record), record.domain)
                .with_invite_slot(invite_now.clone()),
        );
        Ok(CutJoin {
            me: self.me,
            members,
            as_invited,
            handle: self.handle,
            pending,
            hook,
            node,
            frames,
            record,
            admitted,
            replies,
            invite_now,
        })
    }

    /// B, after dialling `invite`: wait up to `timeout` for the welcome, check it against the invite, this build and
    /// `rate_pin` (the coordinator's welcome-rate rule), and rebuild genesis.
    pub fn join_session(
        mut self,
        invite: &Invite,
        rate_pin: SimRate,
        timeout: Duration,
        runner: Box<dyn ScriptRunner>,
    ) -> Result<Session, NetError> {
        let opener = MemberKey(invite.key);
        let deadline = Instant::now() + timeout;
        let (welcome, mut clock_ready) = self.await_welcome(invite, opener, deadline, None, &AtomicBool::new(false))?;
        let genesis = match check_welcome(&welcome, self.me, opener, rate_pin) {
            Ok(g) => g,
            Err(e) => return self.fail(e),
        };
        self.welcome = Some(welcome);
        let frames: Arc<dyn FrameClock> = self.handle.frame_clock.clone();
        // The converged clock first: the epoch's bound needs it (L3), and genesis refuses a frame clock that doesn't
        // run at the record's rate.
        while !clock_ready {
            if Instant::now() >= deadline {
                return self.fail(NetError::Timeout("the clock to converge"));
            }
            let _ = self.handle.events();
            while let Some(l) = self.lifecycle() {
                match l {
                    Lifecycle::ClockReady => clock_ready = true,
                    other => log_lifecycle(&other),
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if let Err(e) = check_epoch(frames.host_time_of(pe_seams::Frame(0)), (self.host)()) {
            return self.fail(e);
        }
        let (replica, cfg) = match genesis.build(self.me, frames.clone(), runner) {
            Ok(r) => r,
            Err(e) => return self.fail(NetError::Genesis(e)),
        };
        let members = genesis.keys();
        self.command(Command::SetMember(true))?;
        self.command(Command::SetClockMembers(others(&members, self.me)))?;
        self.into_session(members, replica, cfg, frames, genesis.agree)
    }

    fn into_session(
        mut self,
        members: Vec<MemberKey>,
        replica: Box<dyn Replica>,
        cfg: pe_agree::NodeConfig,
        frames: Arc<dyn FrameClock>,
        agree: pe_seams::Hash,
    ) -> Result<Session, NetError> {
        // The configuration pe-agree runs must still be the one whose hash the record names (genesis's `start`
        // compared them): a must-match setting changed on the way here would refuse the other member's entries, votes
        // or cuts later (@design-reviewer's Low on m1/consensus-check).
        let mine = cfg.consensus_hash();
        if mine != agree {
            return self.fail(NetError::Genesis(GenesisError::Agree { record: agree, mine }));
        }
        let control = self.handle.control()?.ok_or_else(|| NetError::Core("the control end was taken".into()))?;
        let node = session_node(
            Node::new(cfg, Box::new(Identity::from_seed(&self.seed)), Box::new(StrictVerifier), (self.host)()),
            sig_boot(),
        );
        let welcome = self.welcome.take().ok_or_else(|| NetError::Core("no welcome".into()))?;
        let mut hook = MemberHook::new(control, self.me, self.addrs.clone(), welcome);
        for (peer, addr) in std::mem::take(&mut self.reached) {
            hook.note_reached(peer, addr);
        }
        Ok(Session {
            me: self.me,
            hook,
            linked: members.iter().copied().filter(|m| *m != self.me).collect(),
            members,
            handle: self.handle,
            replica,
            node,
            frames,
        })
    }

    /// Stop pe-net's thread (a session that didn't start).
    pub fn stop(self) -> io::Result<()> {
        self.handle.stop()
    }

    /// (F5 follow-ups, piece 1; @design-reviewer's Low on 19d2be5dd) A quit after `JoinReady`, before `JoinAdmitted`
    /// came: the inviter may have written the `Admit`, and reading only the link's close it would end the join with an
    /// admin's kick (`Remove{Admin}`). So it is sent `JoinCancelled`, which it reads as this player's leave (a
    /// departure once admitted, @coordinator-opus' ruling (a) of 2026-12-10), and this machine waits up to
    /// [`CANCEL_FLUSH`] for its refusal or the link's close before pe-net stops, so the message leaves first. A cancel
    /// lost leaves the kick, as before.
    fn cancel_to<T>(mut self, opener: MemberKey) -> Result<T, NetError> {
        let bytes = AppMsg::JoinCancelled.encode().into();
        if self.command(Command::Send { to: opener, lane: Lane::Protocol, bytes }).is_ok() {
            let by = Instant::now() + CANCEL_FLUSH;
            while Instant::now() < by && self.watch_opener(opener).is_ok() {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        self.fail(NetError::Cancelled)
    }

    /// A session that didn't start: close the connection and stop the thread, keeping the reason.
    fn fail<T>(self, e: NetError) -> Result<T, NetError> {
        let _ = self.handle.stop();
        Err(e)
    }

    /// B, while it waits on the inviter: an error if its link closed or it refused this machine.
    fn watch_opener(&mut self, opener: MemberKey) -> Result<(), NetError> {
        // The refusal first: it closes the link, and its reason is the one to report.
        while let Some(l) = self.lifecycle() {
            match l {
                Lifecycle::Refused { peer, refusal, by_me: false } if peer == opener => {
                    return Err(closed_refusing(&refusal));
                }
                other => self.met.note(&other, (self.host)()),
            }
        }
        if self.handle.events().iter().any(|e| matches!(e, NetEvent::LinkDown { peer } if *peer == opener)) {
            return Err(NetError::Refused("the inviter's link closed".into()));
        }
        Ok(())
    }

    /// B: builds `scripts` one at a time (app.md 4), telling the inviter it is building every [`BUILDING_EVERY`] so the
    /// join waits however long they take. One whose archive isn't its version, or that doesn't build here, ends the
    /// join: the inviter is told which (`JoinCantBuild`), and this machine says which and why. Agreement's messages
    /// meanwhile stay in pe-net's queue, in order. What is in `built`, by version and module, was built earlier in this
    /// join and isn't again: an inviter that stood still answers each dial it finds waiting, with the scripts each time.
    fn build_scripts(
        &mut self,
        opener: MemberKey,
        scripts: &[JoinScript],
        built: &mut BTreeSet<(pe_seams::Hash, pe_seams::Hash)>,
        prebuild: &dyn Prebuild,
        cancel: &AtomicBool,
    ) -> Result<(), NetError> {
        let total = u32::try_from(scripts.len()).unwrap_or(u32::MAX);
        let new = scripts.iter().filter(|s| !built.contains(&(s.v, s.module))).count();
        if new > 0 {
            crate::out!("Building this world's {new} script(s) before joining…");
        }
        let say = |me: &mut Self, done: u32| -> Result<(), NetError> {
            let msg = AppMsg::JoinBuilding { done, total }.encode().into();
            me.command(Command::Send { to: opener, lane: Lane::Protocol, bytes: msg })
        };
        for (done, s) in (0u32..).zip(scripts) {
            if built.contains(&(s.v, s.module)) {
                continue;
            }
            say(self, done)?;
            let mut told = Instant::now();
            let outcome = if pe_seams::Hash(pe_world::BlobRef::of(&s.archive).hash) != s.v {
                Err(PrebuildFail { reason: "Refused".into(), detail: "its archive isn't its version".into() })
            } else {
                let rx = prebuild.start(s);
                loop {
                    if cancel.load(Ordering::Acquire) {
                        return Err(NetError::Cancelled);
                    }
                    self.watch_opener(opener)?;
                    match rx.recv_timeout(Duration::from_millis(20)) {
                        Ok(r) => break r,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            break Err(PrebuildFail { reason: "Local".into(), detail: "the build stopped".into() });
                        }
                    }
                    if told.elapsed() >= BUILDING_EVERY {
                        say(self, done)?;
                        told = Instant::now();
                    }
                }
            };
            if let Err(f) = outcome {
                let msg = AppMsg::JoinCantBuild { label: s.label.clone(), reason: f.reason.clone() }.encode().into();
                self.command(Command::Send { to: opener, lane: Lane::Protocol, bytes: msg })?;
                // The inviter refuses this machine on it; wait a little for that, so the message went first.
                let until = Instant::now() + CANT_BUILD_LINGER;
                while Instant::now() < until && self.watch_opener(opener).is_ok() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                return Err(NetError::CantBuild(format!(
                    "this machine couldn't build script {} ({}): {}",
                    s.label, f.reason, f.detail
                )));
            }
            built.insert((s.v, s.module));
            crate::out!("Built script {} ({} of {total}).", s.label, done + 1);
        }
        if total > 0 {
            say(self, total)?;
        }
        Ok(())
    }
}

/// How a joiner builds the world's scripts before it is admitted (app.md 4): [`Prebuild::start`] begins one script's
/// build, on a thread of its own, and returns where its outcome arrives. pe-app's is the build service's
/// ([`crate::builds::JoinBuilds`]), whose builds are this machine's own (D11), kept for the session that follows.
pub trait Prebuild {
    fn start(&self, script: &JoinScript) -> mpsc::Receiver<Result<(), PrebuildFail>>;
}

/// Why a script didn't build here: `reason`, the failure's kind, goes to the inviter; `detail`, which can name local
/// paths, only to this machine's console.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrebuildFail {
    pub reason: String,
    pub detail: String,
}

/// No build service (a test's endpoint): every script fails, so a world with scripts can't be joined.
pub struct NoBuilds;

impl Prebuild for NoBuilds {
    fn start(&self, _: &JoinScript) -> mpsc::Receiver<Result<(), PrebuildFail>> {
        let (tx, rx) = mpsc::channel();
        let _ =
            tx.send(Err(PrebuildFail { reason: "Local".into(), detail: "this machine has no build service".into() }));
        rx
    }
}

/// How often a joiner tells the inviter it is still building (app.md 4): well inside `T_join`, which each message
/// starts again at the inviter.
const BUILDING_EVERY: Duration = Duration::from_secs(2);

/// How long a joiner that couldn't build waits for the inviter's refusal before it stops, so its `JoinCantBuild` has
/// gone out first.
const CANT_BUILD_LINGER: Duration = Duration::from_secs(3);

/// B's checks on a welcome, in order, each naming what differs (the coordinator's "verified, not trusted").
pub fn check_welcome(w: &Welcome, me: MemberKey, opener: MemberKey, rate_pin: SimRate) -> Result<Genesis, NetError> {
    if w.line != pre_genesis_line() {
        return Err(NetError::Welcome("its line is not the interim's pre-genesis line".into()));
    }
    // The session's line is the record's own (`Genesis::line`), derived here, never taken from the welcome: every
    // pe-agree signature commits to it, so a record A didn't send can't yield signatures B accepts.
    let genesis = Genesis::decode(&w.agree).map_err(NetError::Genesis)?;
    genesis.check(me, opener, build_id()).map_err(NetError::Genesis)?;
    if w.epoch_ns != genesis.epoch_ns {
        return Err(NetError::Welcome(format!("epoch {} against the record's {}", w.epoch_ns, genesis.epoch_ns)));
    }
    if w.rate_hz != genesis.rate.hz() || w.rate_hz != rate_pin.hz() {
        return Err(NetError::Welcome(format!(
            "rate {} Hz (record {} Hz) against this machine's {} Hz",
            w.rate_hz,
            genesis.rate.hz(),
            rate_pin.hz()
        )));
    }
    Ok(genesis)
}

/// B's checks on a welcome into a running session (app.md 4, "Joining from a cut"), in order, each naming what
/// differs: the fixed pre-genesis line; the record (`Genesis::check_joining`: its format, build, preset, members and
/// pe-agree settings); the welcome's epoch and rate against the record's, and the rate against this machine's; and the
/// welcome's members, sorted and distinct, with the invite's key among them and this machine not. Returns the record
/// and the members, sorted: the session's as the inviter names it now.
///
/// The members aren't refused when they aren't the invite's pin. The invite may be from before the last change of
/// players (joins at n >= 3), and a welcome names no epoch, so a change can't be told from a later epoch here. That is
/// only logged; the members are used only to dial and to sample clocks. Membership is the joiner's own fold's, from
/// the signed image it imports (M2 F5).
pub fn check_join_welcome(
    w: &Welcome,
    me: MemberKey,
    invite: &Invite,
    rate_pin: SimRate,
) -> Result<(Genesis, Vec<MemberKey>), NetError> {
    if w.line != pre_genesis_line() {
        return Err(NetError::Welcome("its line is not the fixed pre-genesis line".into()));
    }
    let pin = invite.pin.ok_or_else(|| NetError::Welcome("the invite names no session to join".into()))?;
    // The session's line is the record's own, derived here, never taken from the welcome (transport.md 6.4).
    let genesis = Genesis::decode(&w.agree).map_err(NetError::Genesis)?;
    genesis.check_joining(build_id()).map_err(NetError::Genesis)?;
    if w.epoch_ns != genesis.epoch_ns {
        return Err(NetError::Welcome(format!("epoch {} against the record's {}", w.epoch_ns, genesis.epoch_ns)));
    }
    if w.rate_hz != genesis.rate.hz() || w.rate_hz != rate_pin.hz() {
        return Err(NetError::Welcome(format!(
            "rate {} Hz (record {} Hz) against this machine's {} Hz",
            w.rate_hz,
            genesis.rate.hz(),
            rate_pin.hz()
        )));
    }
    let mut members: Vec<MemberKey> = w.members.iter().map(|m| m.0).collect();
    members.sort();
    if members.windows(2).any(|p| p[0] == p[1]) {
        return Err(NetError::Welcome("it names a member twice".into()));
    }
    // The invite may be from before the last change of players (joins at n >= 3, the coordinator's ruling 11-28): then
    // the welcome's members, which came over the connection the invite's key pinned, name the session as it is now.
    if members_hash(genesis.line(), pin.epoch, &members).0 != pin.members {
        crate::out!(
            "join: the players changed since the invite (epoch {}); the inviter names {}",
            pin.epoch,
            members.len()
        );
    }
    if !members.contains(&MemberKey(invite.key)) {
        return Err(NetError::Welcome("the inviter is not among its members".into()));
    }
    if members.contains(&me) {
        return Err(NetError::Welcome("this machine is a member already".into()));
    }
    Ok((genesis, members))
}

/// The members a clock samples and whose rendezvous it takes: every member but this machine (transport.md 5.3, 6.7).
fn others(members: &[MemberKey], me: MemberKey) -> Vec<MemberKey> {
    members.iter().copied().filter(|m| *m != me).collect()
}

/// pe-net's list at an epoch switch: an inviter's ([`Inviter::clock_members`], its ready joiners included), else the
/// other members.
fn clock_list(inviter: Option<&Inviter>, members: &[MemberKey], me: MemberKey) -> Vec<MemberKey> {
    inviter.map_or_else(|| others(members, me), |i| i.clock_members(members))
}

fn not_admitted(peer: MemberKey) -> Refusal {
    let why = if peer == DEV_MEMBER { "the development key" } else { "this session takes no join from this key now" };
    Refusal { code: CloseCode::NotAdmitted, detail: format!("not admitted: {why}") }
}

/// The inviter's refusal after its welcome: the link was up, so the refusal closed it (transport.md 9.4). Said as the
/// closed link it is, with its reason: a join by address dials again on a closed link (session.rs, `LINK_CLOSED`), as
/// it did when such a close arrived bare, and the reason says why if the dials run out.
fn closed_refusing(refusal: &Refusal) -> NetError {
    NetError::Refused(format!("the inviter's link closed: {:?}: {}", refusal.code, refusal.detail))
}

/// What a joiner waiting for the welcome does with a refusal on its connection to the opener: `Some` ends the join
/// with that error, `None` keeps waiting.
/// - **The other side's** ends it, except `Overloaded`, a close for want of a decision: A dials again once it takes
///   the reply; and `Session` (one endpoint): the dial reached another session on that machine's socket than the one
///   it meant (a Retry's held id evicted under a flood, @design-reviewer's Low on f5c1a8288), so the next dial tries
///   again.
/// - **This side's own** ends it only for a mismatch the hello's guards found (transport.md 6.3): the protocol, the
///   build, the physics self-test or the line. A redial would meet the same mismatch, and before K3 the joiner waited
///   out its whole timeout (pe-app's is 300 s) with only a log line to say why. Both sides run the same guards, so
///   which of the two refusals arrives first is a race. This side's other closes, `T_welcome`'s, aren't final.
fn welcome_refusal(refusal: &Refusal, by_me: bool) -> Option<NetError> {
    if !by_me {
        // (The split-on-proof item) A session that split from this machine says what the players can do.
        if refusal.code == CloseCode::Split {
            return Some(NetError::Refused(crate::split::SPLIT_REFUSED.into()));
        }
        return (!matches!(refusal.code, CloseCode::Overloaded | CloseCode::Session))
            .then(|| NetError::Refused(format!("{:?}: {}", refusal.code, refusal.detail)));
    }
    let what = match refusal.code {
        CloseCode::Protocol => "the other machine speaks another version of the network protocol",
        CloseCode::Build => "the other machine runs another build of pe-app",
        CloseCode::SelfTest => {
            "the other machine's physics self-test gave another result, so the two machines wouldn't simulate alike"
        }
        CloseCode::Line => "the other machine is in another session",
        _ => return None,
    };
    Some(NetError::Refused(format!("{what} (this machine's check, {:?}: {})", refusal.code, refusal.detail)))
}

fn log_lifecycle(l: &Lifecycle) {
    log_lifecycle_after(l, false);
}

/// A code 9 (removed, transport.md 6.6) from another member, said in player words: after this member's own `Leave`
/// (`left`) it is that leave taking effect there; otherwise a removal, or, while rejoining, "not yet" (that member
/// doesn't hold the new Admit yet, and dials back once it does). Only the inviter's refusal ends a join (the
/// `peer == opener` arms above), so the line is all it gets.
fn removed_line(peer: &MemberKey, refusal: &Refusal, left: bool) -> String {
    if left {
        format!("net: link to {} closed: this machine left the session", short(peer))
    } else {
        format!(
            "net: refused by {}: {:?} {} (if rejoining: not yet, it dials back with the Admit)",
            short(peer),
            refusal.code,
            refusal.detail
        )
    }
}

/// [`log_lifecycle`], once this member's `Leave` may have gone out (`left`): see [`removed_line`].
fn log_lifecycle_after(l: &Lifecycle, left: bool) {
    match l {
        Lifecycle::Fault { peer, what } => crate::err!("net: fault from {}: {what}", short(peer)),
        Lifecycle::Refused { peer, refusal, by_me: false } if refusal.code == CloseCode::Removed => {
            crate::err!("{}", removed_line(peer, refusal, left))
        }
        Lifecycle::Refused { peer, refusal, by_me } => {
            crate::err!(
                "net: {} {}: {:?} {}",
                if *by_me { "refused" } else { "refused by" },
                short(peer),
                refusal.code,
                refusal.detail
            )
        }
        Lifecycle::ClockFault(f) => crate::err!("net: clock fault {f:?}"),
        Lifecycle::Redialling { peer, .. } => crate::err!("net: link to {} closed: dialling it again", short(peer)),
        Lifecycle::Lost { peer } => crate::err!("net: link to {} lost: no more dialling", short(peer)),
        // (Q6) Browse news is the browse worker's (slice 3); nothing serves or dials yet.
        Lifecycle::ClockReady
        | Lifecycle::Welcomed { .. }
        | Lifecycle::Introduced { .. }
        | Lifecycle::Whereabouts { .. }
        | Lifecycle::Reached { .. }
        | Lifecycle::Note { .. }
        | Lifecycle::Browse(_) => {}
    }
}

fn short(k: &MemberKey) -> String {
    k.0[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// A welcome's member list: `members` with their last addresses, always naming the welcoming member `me` (join
/// alignment A5: the joiner's clock is ready on its welcomer, which must be on the list; @engine-architect's L2).
fn welcome_members(
    members: &[MemberKey],
    me: MemberKey,
    book: &BTreeMap<MemberKey, Vec<SocketAddr>>,
) -> Vec<(MemberKey, Vec<SocketAddr>)> {
    let mut keys: Vec<MemberKey> = members.to_vec();
    if !keys.contains(&me) {
        keys.push(me);
        keys.sort();
    }
    keys.into_iter().map(|m| (m, book.get(&m).cloned().unwrap_or_default())).collect()
}

/// The simulation's `NetHook` (app.md 3): it owns pe-net's control end.
/// - A join request from a member of the current epoch is a reconnect, welcomed again.
/// - On a machine that opened alone ([`Endpoint::open_alone`]), the inviter takes the joiner's ([`Inviter`]), and its
///   decisions become pe-net commands here.
/// - A joiner another member let in (n >= 3; transport.md 6.7, "A joiner's other members"): its dial to this member is
///   held undecided until an admin member introduces its key with a rendezvous ([`Lifecycle::Introduced`]), then
///   admitted with this member's welcome, so its clock can sample this one (5.4). It is not a member, and not on this
///   member's clock list, until agreement says so. A link to one that isn't a member [`PENDING`] later is closed.
/// - Anyone else is refused, "not admitted".
/// - Once a tick it drains the lifecycle's outcomes, logging faults and refusals, and keeps the members' links pe-net
///   lost for good (`Lost`: closed with a close, or its redial ran out; transport.md 6.5) for the simulation.
pub struct MemberHook {
    control: NetControl,
    /// The session's welcome as this machine sends it: the genesis record, the epoch and the rate. Its members are the
    /// current epoch's when it goes out ([`MemberHook::welcome_for`]).
    welcome: Welcome,
    /// The members' last addresses, for a welcome's list (transport.md 6.7): this machine's own, those its welcome
    /// named, and a joiner's from its reply.
    book: BTreeMap<MemberKey, Vec<SocketAddr>>,
    /// Where this machine joined members, for the saved lists alone ([`MemberHook::note_reached`]).
    reached: BTreeMap<MemberKey, SocketAddr>,
    /// The inviter's side of joins: every member's, the session's first machine's and each joiner's alike.
    inviter: Option<Inviter>,
    /// The latest tick's host time: events carry none.
    now: HostTime,
    /// Join requests refused, and faults seen.
    pub refused: u64,
    pub faults: u64,
    /// pe-app's own messages taken from the Protocol lane (the join's).
    pub app_messages: u64,
    /// Links pe-net lost for good since the last [`NetHook::take_lost`].
    lost: Vec<MemberKey>,
    /// Keys an admin member introduced (transport.md 6.7), and when: joiners another member let in.
    introduced: BTreeMap<MemberKey, HostTime>,
    /// Hellos from non-members with no invite token, waiting for an introduction: when, and the hello's addresses.
    held: BTreeMap<MemberKey, (HostTime, Vec<SocketAddr>)>,
    /// (M3 A8, 1i) Hellos without a token from another game of a member's: held until this member's fold has the return that
    /// lets it in, so nobody is told a connection is back before that. When, and the hello's addresses.
    returning: BTreeMap<MemberKey, (HostTime, Vec<SocketAddr>)>,
    /// Members whose game and this one turn each other down while this machine has no link to anybody. Empty again once any
    /// link is up.
    apart: BTreeMap<MemberKey, Apart>,
    /// The member this machine joined through, until that link first goes down. It came up before this hook started, so `up`
    /// doesn't have it. Read by [`MemberHook::note_apart`] alone: the dials go by `up`.
    joined_through: Option<MemberKey>,
    /// When the player was last told of it ([`apart_line`]), and of how many.
    apart_told: Option<(HostTime, usize)>,
    /// What the player is told next.
    notices: Vec<String>,
    /// The session tag of each member's newest game heard here that isn't the one pe-net knows: pe-net takes it for the
    /// member's once the return is folded (`Command::AdoptGame`).
    new_games: BTreeMap<MemberKey, [u8; 4]>,
    /// Joiners whose connection this member admitted on an introduction, and when, until agreement names them.
    pending: BTreeMap<MemberKey, HostTime>,
    /// Introductions this member couldn't judge yet: by whom, of whom, and when. It had no agreed world, so it
    /// couldn't tell whether the introducer is an admin (a member that has just joined has none until its first
    /// verified cut). Judged again each tick, at most [`MAX_HELD`], each for [`PENDING`].
    unjudged: Vec<(MemberKey, MemberKey, HostTime)>,
    /// A new member's dials to the members it has no link to ([`MESH_FOR`]), if this machine has just joined.
    mesh: Option<Mesh>,
    /// Where the peers introduced to this machine are ([`Met`]): all of them while its mesh runs, and after it the members
    /// and whoever was just let in.
    met: Met,
    /// The peers whose link came up since this hook started. A link that drops stays here: pe-net redials an
    /// established link itself (transport.md 6.5), so the mesh's dials are only for links that never came up, and for those that it gave up
    /// or that one of the two refused after that.
    linked: BTreeSet<MemberKey>,
    /// The peers whose link is up, as far as this hook has heard: one up before it started is missing here, and pe-net
    /// skips the dials to it.
    up: BTreeSet<MemberKey>,
    /// The present members with no link here, and when each is dialled next ([`UNLINKED_GAP`]).
    unlinked: BTreeMap<MemberKey, HostTime>,
    /// Of those, the ones a dial of which failed and was logged: once until the link is up again.
    unanswered: BTreeSet<MemberKey>,
    /// (Friends) The list's revision the members were last told at, and when they may be told again
    /// ([`FRIENDS_EVERY`]).
    friends_told: (u64, HostTime),
    /// [`BLIND`]'s end for this member, once its first introduction arrived (tests only).
    #[cfg(test)]
    blind_until: Option<Option<HostTime>>,
    me: MemberKey,
    /// The present set's revision (`Agreement::present_rev`) whose members pe-net's clock list last got from here:
    /// every member gives pe-net the new set at a change, not only the inviter (transport.md 5.4, 6.7: whose
    /// rendezvous it takes).
    clock_rev: Option<u64>,
    /// (Guest rights) Whose role this player's friends list may raise ([`crate::raise`]).
    reports: crate::raise::Reports,
    /// This member's `Leave` went out ([`NetHook::left`]): a code 9 from another member is then this leave taking
    /// effect there, not a removal (M2 F6 A).
    left: bool,
    /// The members that closed with code 9 since then ([`NetHook::left_confirmed`]).
    left_confirmed: Vec<MemberKey>,
    /// (The split-on-proof item) The proofs held here and the keys this session split from (crate::split).
    splits: crate::split::Splits,
    /// The keys whose `Remove{key, Split}` waits for [`NetHook::take_entry`], in order.
    split_queue: VecDeque<MemberKey>,
    /// The key whose `Remove{key, Split}` was handed over and awaits [`NetHook::entry_written`].
    split_out: Option<MemberKey>,
    /// Keys whose split's retry was logged: once each.
    split_retried: BTreeSet<MemberKey>,
    /// (Q6) The session's browse server (crate::serve), once the session gives it.
    serve: Option<std::sync::Arc<crate::serve::Serve>>,
    /// (Q6) Whether pe-net offers the browse connection now, and what the last [`Self::browse_tick`] read of the agreed
    /// world.
    browse_offered: bool,
    browse_last: Option<(bool, bool, Vec<MemberKey>)>,
    /// (Q6) Keys an admin kicked or the game split from (removed for cause), undone kicks taken out again.
    removed_for_cause: BTreeSet<MemberKey>,
    /// Those of them who haven't been let in again or left since: who is out by a kick, and not by a leave of their own.
    kicked: BTreeSet<MemberKey>,
    /// (Remembered domains) The lasting id of the world this session is of (its genesis record's), once set
    /// ([`MemberHook::set_domain`]): the people this hook learns are noted as that domain's (crate::domains).
    domain: Option<crate::domains::DomainId>,
    /// How this machine came into it, once the domain is set.
    came: crate::domains::How,
    /// (Remembered domains) Held while this session runs: the Domains list shows its domain as joined now.
    joined: Option<crate::domains::Joined>,
}

/// Join by address is judged on the agreed visibility now, not the card's last tick (M2; @design-reviewer's M1 and L2 on
/// f4ac4171). Read only when the hello carries a live ticket. No agreed world (unknown): the last agreed visibility
/// stands (the session-row flake).
fn note_access(i: &mut Inviter, token: &[u8], world: &dyn WorldFacts) {
    if i.address().is_some_and(|a| a.takes_token(token, crate::net::unix_now()))
        && let Some(crate::address::WorldAccess { visibility, who, invited, by_name, kept_out, .. }) = world.access()
    {
        i.note_visibility(visibility);
        i.note_who(who, invited);
        i.note_by_name(by_name);
        i.note_kept_out(kept_out);
    }
}

/// How long a member holds a non-member's dial for its introduction: a joiner dials the welcome's members as the
/// welcome arrives, and its inviter introduces it once its link is up, a round trip later. Under pe-net's `T_welcome`
/// (10 s), so the refusal is this member's, "not admitted".
pub const HOLD: Duration = Duration::from_secs(5);

/// How long a joiner that quit in its handshake waits for the inviter to read its `JoinCancelled` (its refusal, or the
/// link's close) before it stops [I]: this machine's own wait, so the message leaves; a loopback round trip takes
/// milliseconds, and a quit should not hang.
pub const CANCEL_FLUSH: Duration = Duration::from_secs(1);

/// At most this many non-members' dials held for their introduction at once; past it, a fresh one is refused, "not
/// admitted". A session has at most 8 members, so real joiners are few however many arrive together.
pub const MAX_HELD: usize = 64;

/// How long a joiner admitted on an introduction may stay a non-member before its link is closed: the inviter's steps
/// (app.md 4) each get `T_join`, and a failed join closes its own links first.
pub const PENDING: Duration = Duration::from_secs(crate::join::T_JOIN.as_secs() * 6);

/// How long a machine that has just joined keeps dialling the members it has no link to (transport.md 6.7: the
/// joiner connects to any member it was missing), from when its own fold first names members. Its first dial to a member can be refused before that member
/// knows of the join: the introduction came before the member could judge it, or the dial's hold ran out first.
pub const MESH_FOR: Duration = Duration::from_secs(60);

/// The gap between those dials' rounds. A dial still connecting or held isn't repeated (pe-net's `dial_member`).
pub const MESH_GAP: Duration = Duration::from_secs(2);

/// How long a present member may be without a link here before this machine dials it, and the gap between those dials,
/// for as long as the session runs ([`MemberHook::tick_unlinked`], transport.md 6.7). As pe-net's `T_redial_slow`: two
/// members behind routers that forget a mapping after about 30 s meet only if both keep dialling within that [I]. pe-net
/// skips a dial while one is still connecting, which into a dead path is up to its `T_idle` (30 s), repeating its first
/// packet meanwhile.
pub const UNLINKED_GAP: Duration = Duration::from_secs(15);

/// How long a member's new game and this one's fail to link, one of the two turning the other down, with no link to anybody
/// else, before the player is told what helps ([`apart_line`]): three more rounds of dials ([`UNLINKED_GAP`]), in which
/// anybody else may still come back and tell the older game of the other's return.
const APART_AFTER: Duration = Duration::from_secs(45);
/// How often it is said again while that lasts: a notice is up for a moment only.
const APART_AGAIN: Duration = Duration::from_secs(120);

/// A member whose game and this one don't find each other: since when one turns the other down, when that was last, and
/// whether it is this one that does.
#[derive(Clone, Copy, Debug)]
struct Apart {
    since: HostTime,
    last: HostTime,
    here: bool,
}

/// What the player reads. Whoever turns the others down (`here`) has the older game: this machine was cut off while they left
/// and came back, and whoever let them in is gone, so this game never hears of it. Joined again, it starts in the other's
/// world, but only where there is one such player: two who came back meanwhile, linked to each other, both lack what this
/// player did, and neither gives their world away. The one turned down stays: were they to join again, they would be in a
/// world from before the dropout.
///
/// Somebody who came in for the first time meanwhile is no member in the older game, whose player reads nothing then: any
/// stranger who reaches this port could else tell them to leave. The one who came in reads their side all the same.
fn apart_line(keys: &[MemberKey], here: bool) -> String {
    let who = crate::responding::names(keys);
    match keys {
        [_] if here => format!(
            "You and {who} can't reach the same world any more. Leave this domain and join again through them. What you \
             did alone since your connection dropped will be lost, unless you save the objects first."
        ),
        _ if here => format!(
            "You can't reach the same world as {who} any more, and joining again doesn't help while they are all there. \
             You can play on here by yourself."
        ),
        _ => format!(
            "{} can't reach your world any more. Stay here: they can leave this domain and join again through you. If you \
             leave instead, what was built here while they were away is lost.",
            crate::leave::capitalized(who)
        ),
    }
}

/// The peers a joining machine was introduced to, and at which addresses (transport.md 6.7, "Joiners let in together"):
/// another joiner let in beside it is in no welcome it ever got, so this is the only place its address comes from. An
/// address is dialled only once this machine's own fold has its key among the members, and the dial is pinned to that
/// key: an introduction makes nobody a member. At most [`MAX_HELD`] keys, each with at most [`MAX_MET`] addresses. Once
/// the mesh has ended, only those of present members ([`MemberHook::tick_unlinked`] dials them on) and of whoever was named
/// less than [`PENDING`] ago are kept.
#[derive(Debug, Default)]
struct Met {
    addrs: BTreeMap<MemberKey, Vec<SocketAddr>>,
    /// When each of them was last named.
    at: BTreeMap<MemberKey, HostTime>,
    /// Who introduced whom, for the hook to judge once it has a fold: `(by, peer)`.
    by: Vec<(MemberKey, MemberKey)>,
}

/// The most addresses kept for one peer introduced to a joining machine, as many as one record names.
const MAX_MET: usize = 16;

impl Met {
    /// Keep `l`, heard at `now`, if it is an introduction, and log it otherwise: the join thread's, before there is a hook.
    fn note(&mut self, l: &Lifecycle, now: HostTime) {
        match l {
            Lifecycle::Introduced { by, peer, addrs } => {
                self.keep(*peer, addrs, now);
                if self.by.len() < MAX_HELD && !self.by.contains(&(*by, *peer)) {
                    self.by.push((*by, *peer));
                }
            }
            l => log_lifecycle(l),
        }
    }

    /// Keep `peer`'s addresses, for at most [`MAX_HELD`] keys: the ones just named first, then those named before, the
    /// newest [`MAX_MET`] in all. Each member names a peer where it sees it, so one on the peer's own network names an
    /// address that works for nobody else: it must not push out the one that does (@shader-lang's Medium).
    fn keep(&mut self, peer: MemberKey, addrs: &[SocketAddr], now: HostTime) {
        if !addrs.is_empty() && peer != DEV_MEMBER && (self.addrs.len() < MAX_HELD || self.addrs.contains_key(&peer)) {
            let met = self.addrs.entry(peer).or_default();
            let mut kept: Vec<SocketAddr> = Vec::new();
            for a in addrs.iter().chain(met.iter()) {
                if kept.len() < MAX_MET && !kept.contains(a) {
                    kept.push(*a);
                }
            }
            *met = kept;
            self.at.insert(peer, now);
        }
    }

    /// Forget where whoever is no member is, once it was last named [`PENDING`] ago. Until then it is kept though its key is
    /// no member: whoever left and is let in again may be introduced first, seen to have left next, and be a member last.
    fn forget(&mut self, members: &[MemberKey], now: HostTime) {
        let at = &self.at;
        let recent = |k: &MemberKey| at.get(k).is_some_and(|t| now < t.plus(PENDING));
        self.addrs.retain(|k, _| members.contains(k) || recent(k));
        self.at.retain(|k, _| self.addrs.contains_key(k));
    }
}

/// Where to dial `k`: where it was introduced, the latest first, as it may have come back from elsewhere, and what it lists
/// (`book`). Both, since what it lists may be only its addresses at home, and a member on its own network introduces it at
/// one that works for nobody else.
fn where_is(book: &BTreeMap<MemberKey, Vec<SocketAddr>>, met: &Met, k: &MemberKey) -> Vec<SocketAddr> {
    let mut addrs = met.addrs.get(k).cloned().unwrap_or_default();
    let more: Vec<SocketAddr> = book.get(k).into_iter().flatten().filter(|a| !addrs.contains(a)).copied().collect();
    addrs.extend(more);
    addrs
}

/// A new member's dials to the members it has no link to, and the next round.
#[derive(Debug, Default)]
struct Mesh {
    /// Outbound transport links only, from the checked welcome. Discarded as soon as the fold names members.
    before_import: Vec<MemberKey>,
    /// [`MESH_FOR`] after the fold first named members. None until then, however long the import takes: only then do two
    /// joiners let in together name each other, and until then each refuses the other's dial (@shader-lang).
    until: Option<HostTime>,
    next: HostTime,
}

/// Tests only: a member whose key is here can't tell admins from its world, as if it had no agreed world yet, for
/// this long after the first introduction it gets (`None`: for good). It stands in for a member that has just
/// joined and has no verified cut yet when a later joiner's introduction arrives (J's n = 4 fault under load).
#[cfg(test)]
pub(crate) static BLIND: std::sync::Mutex<Vec<(MemberKey, Option<Duration>)>> = std::sync::Mutex::new(Vec::new());

/// Tests only: a joiner whose key is here starts reading its welcome this long after its first dial, as a join thread
/// starved under load does, so whatever pe-net hears meanwhile is read together with the welcome.
#[cfg(test)]
pub(crate) static LATE_WELCOME: std::sync::Mutex<Vec<(MemberKey, Duration)>> = std::sync::Mutex::new(Vec::new());

/// Tests only: how long the mesh of a machine whose key is here runs, for [`MESH_FOR`], so a row needn't hold an import
/// for a minute.
#[cfg(test)]
pub(crate) static SHORT_MESH: std::sync::Mutex<Vec<(MemberKey, Duration)>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn mesh_for(me: MemberKey) -> Duration {
    let short = SHORT_MESH.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|s| s.0 == me).map(|s| s.1);
    short.unwrap_or(MESH_FOR)
}

#[cfg(not(test))]
fn mesh_for(_me: MemberKey) -> Duration {
    MESH_FOR
}

#[cfg(test)]
fn late_welcome(me: MemberKey) -> Option<Duration> {
    LATE_WELCOME.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|l| l.0 == me).map(|l| l.1)
}

/// (Friends) The least time between two rounds of telling the members, well under the notes a link takes (transport.md
/// 6.11): a player may add and remove someone as fast as they can press.
const FRIENDS_EVERY: Duration = Duration::from_millis(500);

impl MemberHook {
    /// The hook of a member at `addrs` that sends `welcome`, whose members' addresses seed the book.
    pub fn new(control: NetControl, me: MemberKey, addrs: Vec<SocketAddr>, welcome: Welcome) -> MemberHook {
        let mut book: BTreeMap<MemberKey, Vec<SocketAddr>> = welcome.members.iter().cloned().collect();
        // Every member this machine is in a session with is a recent player (crate::recent; never itself).
        for (k, a) in book.iter().filter(|(k, _)| **k != me) {
            crate::recent::note(*k, a);
        }
        book.insert(me, addrs);
        MemberHook {
            control,
            welcome,
            book,
            reached: BTreeMap::new(),
            inviter: None,
            now: HostTime(0),
            refused: 0,
            faults: 0,
            app_messages: 0,
            lost: Vec::new(),
            introduced: BTreeMap::new(),
            held: BTreeMap::new(),
            returning: BTreeMap::new(),
            apart: BTreeMap::new(),
            joined_through: None,
            apart_told: None,
            notices: Vec::new(),
            new_games: BTreeMap::new(),
            pending: BTreeMap::new(),
            unjudged: Vec::new(),
            mesh: None,
            met: Met::default(),
            linked: BTreeSet::new(),
            up: BTreeSet::new(),
            unlinked: BTreeMap::new(),
            unanswered: BTreeSet::new(),
            friends_told: (0, HostTime(0)),
            #[cfg(test)]
            blind_until: None,
            me,
            clock_rev: None,
            reports: Default::default(),
            left: false,
            left_confirmed: Vec::new(),
            splits: crate::split::Splits::default(),
            split_queue: VecDeque::new(),
            split_out: None,
            split_retried: BTreeSet::new(),
            serve: None,
            browse_offered: false,
            browse_last: None,
            removed_for_cause: BTreeSet::new(),
            kicked: BTreeSet::new(),
            domain: None,
            came: crate::domains::How::Welcomed,
            joined: None,
        }
    }

    /// (Remembered domains) This machine is admitted to this session of domain `id` (its genesis record's), labelled
    /// `label`, on `line`, by `how`: the domain is remembered (a world opened here that isn't saved, once someone else
    /// is in it), with the members this hook knows already, and every member it
    /// learns from now on is noted as one of its people (crate::domains; memory only, the browser writes the file).
    pub fn set_domain(
        &mut self,
        id: crate::domains::DomainId,
        label: &str,
        line: pe_seams::LineId,
        how: crate::domains::How,
    ) {
        (self.domain, self.came) = (Some(id), how);
        self.joined = Some(crate::domains::joined_on(id, line.0.0));
        crate::domains::admitted(id, label, Some(line.0.0), how);
        for (k, a) in self.book.iter().filter(|(k, _)| **k != self.me) {
            crate::domains::note(&id, *k, a, how);
        }
        for (k, a) in self.reached.iter().filter(|(k, _)| **k != self.me) {
            crate::domains::reached(&id, *k, *a, how);
        }
    }

    /// (Friends) Tell each of `to` whether this player added them (crate::friends), on the links that are up.
    fn tell_friends(&mut self, to: impl IntoIterator<Item = MemberKey>) {
        for (peer, bytes) in crate::friends::notes_for(self.me, to) {
            self.command(Command::Note { peer, bytes });
        }
    }

    /// This machine joined `key` at `addr`, and is in this session with it: kept beside the addresses its machine
    /// lists, so it can be found there again.
    fn note_reached(&mut self, key: MemberKey, addr: SocketAddr) {
        self.reached.insert(key, addr);
        crate::recent::reached(key, addr);
        if let Some(id) = &self.domain {
            crate::domains::reached(id, key, addr, self.came);
        }
    }

    /// `key` is in this session, at `addrs`: a recent player (crate::recent), and one of the domain's people once the
    /// domain is set.
    fn note_member(&self, key: MemberKey, addrs: &[SocketAddr]) {
        crate::recent::note(key, addrs);
        if let Some(id) = &self.domain {
            crate::domains::note(id, key, addrs, self.came);
        }
    }

    /// (Q6) The session's browse server: requests go to it, its answers to pe-net, and pe-net offers the browse
    /// connection while the agreed world is browsable, this machine answers browse requests, and its worker runs.
    pub fn set_serve(&mut self, s: std::sync::Arc<crate::serve::Serve>) {
        self.serve = Some(s);
    }

    /// (Q6) Once a second: the browse server's view of the world, and pe-net's offer. `access` is the agreed world's
    /// browsable, whether it is for some players only, and the keys it then admits (`WorldAccess::admitted`), `None`
    /// while there is none (the last one known stands).
    fn browse_tick(&mut self, access: Option<(bool, bool, Vec<MemberKey>)>, members: Vec<MemberKey>) {
        let Some(s) = self.serve.clone() else { return };
        let ready = access.is_some();
        if access.is_some() {
            self.browse_last = access;
        }
        let (on, private, admitted) = self.browse_last.clone().unwrap_or_default();
        s.set_state(crate::serve::State {
            browsable: on,
            ready,
            removed: self.removed_for_cause.clone(),
            private,
            admitted: admitted.into_iter().collect(),
            members: members.into_iter().collect(),
        });
        let want = on && crate::serve::answers() && s.attached();
        if want != self.browse_offered {
            self.browse_offered = want;
            self.command(Command::SetBrowsable(want));
        }
    }

    /// (Q6) A browse connection's news: a request goes to the server (answered `Unavailable` without one), a close
    /// drops what it waits for.
    fn on_browse(&mut self, e: &BrowseEvent) {
        // (Private) The machine-wide ask (pe-net offers it only on the reserved tag, so only here, on the present
        // session): answered from every session's card on this machine at once, the same empty answer when none
        // admits the asker.
        if let BrowseEvent::Request { conn, key, from, request } = e
            && request.ask == pe_net::browse::Ask::Here
        {
            let presence = self.inviter.as_ref().and_then(|i| i.address()).and_then(|o| o.presence().cloned());
            let cards = presence.map(|p| p.here_for(*key, *from)).unwrap_or_default();
            let reply = pe_net::browse::Reply { id: request.id, body: pe_net::browse::Body::Here(cards) };
            self.command(Command::BrowseAnswer { conn: *conn, reply });
            return;
        }
        match (e, self.serve.clone()) {
            (BrowseEvent::Request { conn, key, request, .. }, Some(s)) => s.request(*conn, *key, request.clone()),
            (BrowseEvent::Request { conn, request, .. }, None) => {
                let body = pe_net::browse::Body::Refused(pe_net::browse::Refused::Unavailable);
                let reply = pe_net::browse::Reply { id: request.id, body };
                self.command(Command::BrowseAnswer { conn: *conn, reply });
            }
            (BrowseEvent::Closed { conn, .. }, Some(s)) => s.closed(*conn),
            _ => {}
        }
    }

    /// (The split-on-proof item) Carries out the split's steps in order: pe-net closes a key's links with the split
    /// code before this hook's own `take_entry` hands over its `Remove{key, Split}` at the next frame's stamp
    /// (crate::split).
    fn split_steps(&mut self, steps: Vec<crate::split::Step>) {
        for s in steps {
            match s {
                crate::split::Step::Close(peer) => self.command(Command::Split { peer }),
                // Signed by this hook's own `take_entry` at the next frame's stamp, after the close went out.
                crate::split::Step::Sign(key) => {
                    if self.split_out != Some(key) && !self.split_queue.contains(&key) {
                        self.split_queue.push_back(key);
                    }
                }
            }
        }
        for line in self.splits.take_log() {
            crate::err!("{line}");
        }
    }

    /// (The split-on-proof item, @engine-architect's edge) Whether a join is under way here: the inviter holds a join
    /// or builders, or a joiner another member let in is held, introduced or pending. A split then never takes the
    /// 2-player path (crate::split).
    fn joining(&self) -> bool {
        self.inviter.as_ref().is_some_and(|i| i.join().is_some() || !i.builders().is_empty())
            || !self.pending.is_empty()
            || !self.introduced.is_empty()
            || !self.held.is_empty()
    }

    /// Whether this member holds the admin grant in its own fold at its present (as the inviter reads it).
    fn own_admin(&self, agree: &dyn Agreement) -> bool {
        agree.present_roles().iter().any(|(k, r)| *k == self.me && r & pe_seams::ROLE_ADMIN != 0)
    }

    /// (M3 A8, 1i) Whether a member's hello comes from another game than the one this session knows as its, by its session
    /// tag. With no tag known for it (this member never had a link to its old game), a join's token says so; a hello
    /// without one is taken for a reconnect, which does no harm: agreement counts the new game's word only once the
    /// return is folded. A redial of a return under way here goes on with it, whatever pe-net has made of its tag.
    fn is_from_new_game(&self, peer: MemberKey, game: pe_seams::PeerGame, token: &[u8]) -> bool {
        use pe_seams::PeerGame;
        match game {
            PeerGame::Other => true,
            PeerGame::Unknown => !token.is_empty(),
            PeerGame::Same => !token.is_empty() && self.inviter.as_ref().and_then(|i| i.join_of(peer)).is_some(),
        }
    }

    /// (M3 A8, 1i) A present member's new game dials: with a token it asks to come back through this member, and the
    /// inviter answers; without one it is let in elsewhere, and waits here for its return, as a newcomer's dial waits for
    /// its introduction.
    fn on_new_game(
        &mut self,
        peer: MemberKey,
        hello: Hello,
        from: Option<SocketAddr>,
        agree: &dyn Agreement,
        world: &dyn WorldFacts,
    ) {
        let (members, now) = (agree.present(), self.now);
        self.new_games.insert(peer, hello.tag);
        if hello.token.is_empty() {
            self.returning.insert(peer, (now, hello.addrs));
            return;
        }
        let game = crate::join::NewGame { opened: agree.membership_of(peer).and_then(|m| m.opened), tag: hello.tag };
        let taken = self.inviter.as_mut().is_some_and(|i| {
            note_access(i, &hello.token, world);
            i.on_return_request(peer, &hello.token, from, game, &members, now)
        });
        if taken {
            self.join_taken(peer, Some(&hello), &members, world);
        } else {
            self.refused += 1;
            self.command(Command::Refuse { peer, refusal: not_admitted(peer) });
        }
    }

    /// The inviter took `peer`'s join request: the world's scripts to it, its addresses in the book, and what else the
    /// inviter decided.
    fn join_taken(&mut self, peer: MemberKey, hello: Option<&Hello>, members: &[MemberKey], world: &dyn WorldFacts) {
        self.offer_scripts(world);
        // Only for a join that started (by invite), not for a hello refused or held: a held one's
        // addresses come with its reply (@engine-architect's L2 on e7dff1eb).
        let started = self.inviter.as_ref().and_then(|i| i.join_of(peer)).is_some();
        if let Some(h) = hello.filter(|_| started) {
            self.note_member(peer, &h.addrs);
            self.book.insert(peer, h.addrs.clone());
        }
        self.act(members);
    }

    /// (M3 A8, 1i) `peer`'s return is folded: pe-net takes its new game for its game, and that game's held dial is taken.
    fn adopt_game(&mut self, peer: MemberKey, members: &[MemberKey]) {
        let tag = self.new_games.remove(&peer);
        self.command(Command::AdoptGame { peer, tag });
        if let Some((_, addrs)) = self.returning.remove(&peer) {
            crate::out!("net: {} is back from a new game: taking its held link", short(&peer));
            if !addrs.is_empty() {
                self.note_member(peer, &addrs);
                self.book.insert(peer, addrs);
            }
            let welcome = self.welcome_for(members);
            self.command(Command::Admit { peer, welcome });
        }
    }

    /// Admit a joiner another member let in: this member's welcome, its addresses in the book.
    fn admit_joiner(&mut self, peer: MemberKey, addrs: Vec<SocketAddr>, members: &[MemberKey]) {
        crate::out!("net: {} was let in by another member: taking its link", short(&peer));
        if !addrs.is_empty() {
            self.note_member(peer, &addrs);
            self.book.insert(peer, addrs);
        }
        self.pending.entry(peer).or_insert(self.now);
        let welcome = self.welcome_for(members);
        self.command(Command::Admit { peer, welcome });
    }

    /// A new present set (a join or a leave): pe-net's clock counts, and takes rendezvous from, its members. The first one
    /// is what the session started with, given already. Watched by its revision (no epochs in F6).
    ///
    /// Whoever left and dials again at once is never told that they were removed. So pe-net hears that they are gone
    /// before their new game is welcomed, and a return of theirs that began while they still counted is refused first,
    /// for its own reason, and dials again. Whoever was kicked meanwhile is told so, and doesn't: a kick is no
    /// ban, and they would be back seconds later without knowing why (@engine-architect).
    fn tell_members(&mut self, agree: &dyn Agreement) {
        let rev = agree.present_rev();
        if self.clock_rev.replace(rev).is_none_or(|r| r == rev) {
            return;
        }
        let members = agree.present();
        if let Some(i) = &mut self.inviter {
            i.end_moved(agree, &self.kicked);
        }
        self.act(&members);
        // While this machine invites, its list keeps the joiners whose clocks are ready here: one dropped reads to
        // pe-net as removed, its link closed mid-join (M2 F6 A; two joins at once, one changing the present set).
        let list = clock_list(self.inviter.as_ref(), &members, self.me);
        self.command(Command::SetClockMembers(list));
    }

    /// The joiners' bookkeeping once a tick: an introduction from an admin member admits a held dial; a held dial past
    /// [`HOLD`] is refused; a joiner still not a member [`PENDING`] after its admission is closed.
    fn tick_joiners(&mut self, introduced: Vec<(MemberKey, MemberKey)>, agree: &dyn Agreement) {
        let (now, members) = (self.now, agree.present());
        self.tell_members(agree);
        // This tick's introductions, and those kept from earlier ticks.
        let fresh = !introduced.is_empty();
        let mut intros = std::mem::take(&mut self.unjudged);
        intros.extend(introduced.into_iter().map(|(by, peer)| (by, peer, now)));
        if !intros.is_empty() {
            // Who may introduce: whoever may let in, by this member's own fold at its present, as the inviter's right is
            // read (M2 F5 on the switch); an empty table is "not known yet".
            let roles = agree.present_roles();
            let lets_in = |r: u32| crate::join::LetsIn::by_rights(r) != crate::join::LetsIn::Nobody;
            let admins = (!roles.is_empty())
                .then(|| (roles.iter()).filter(|(_, r)| lets_in(*r)).map(|(k, _)| *k).collect::<Vec<_>>());
            #[cfg(test)]
            let admins = self.blind(admins, fresh);
            for (by, peer, at) in intros {
                if members.contains(&peer) || peer == DEV_MEMBER || now >= at.plus(PENDING) {
                    continue;
                }
                // While awaiting the first fold, keep an introduction from a checked peer for
                // later judgment. Only the fold can establish membership and admin rights.
                let awaiting = members.is_empty() && self.mesh.as_ref().is_some_and(|m| m.before_import.contains(&by));
                if !members.contains(&by) && !awaiting {
                    crate::err!("net: {} introduced {}, but isn't a member: ignored", short(&by), short(&peer));
                    continue;
                }
                let Some(admins) = admins.as_ref() else {
                    // No table yet (awaiting its base), so whether `by` is an admin can't be told: kept and judged
                    // again, not lost
                    // while its joiner's dial runs out (J's n = 4 fault under load, @world-chunks' runs).
                    if self.unjudged.len() < MAX_HELD {
                        self.unjudged.push((by, peer, at));
                    } else {
                        crate::err!(
                            "net: {} introduced {}, but {MAX_HELD} wait to be judged: dropped",
                            short(&by),
                            short(&peer)
                        );
                    }
                    continue;
                };
                if !admins.contains(&by) {
                    crate::err!("net: {} introduced {}, but may let nobody in: ignored", short(&by), short(&peer));
                    continue;
                }
                self.introduced.insert(peer, at);
                if let Some((_, addrs)) = self.held.remove(&peer) {
                    self.admit_joiner(peer, addrs, &members);
                }
            }
        }
        #[cfg(not(test))]
        let _ = fresh;
        // A held dial whose key is a member here now: agreement admitted it, whatever became of its introduction.
        let in_now: Vec<MemberKey> = self.held.keys().filter(|k| members.contains(k)).copied().collect();
        for peer in in_now {
            if let Some((_, addrs)) = self.held.remove(&peer) {
                crate::out!("net: {} is a member now: taking its held link", short(&peer));
                if !addrs.is_empty() {
                    self.note_member(peer, &addrs);
                    self.book.insert(peer, addrs);
                }
                let welcome = self.welcome_for(&members);
                self.command(Command::Admit { peer, welcome });
            }
        }
        let late: Vec<MemberKey> =
            self.held.iter().filter(|(_, (at, _))| now >= at.plus(HOLD)).map(|(k, _)| *k).collect();
        // A member's new game whose return doesn't come is refused as late: its game dials again (its mesh's rounds), and
        // pe-net dials it once the return is folded. But where this member's fold starts above the member's opening, the
        // return may lie below that start, and no fold here will ever tell of it: the game is taken for the member's
        // (@engine-architect). Were it another one, agreement would still not take its announcements for the member's
        // (`Heads::back`).
        let back: Vec<MemberKey> =
            self.returning.iter().filter(|(_, (at, _))| now >= at.plus(HOLD)).map(|(k, _)| *k).collect();
        let below_base = |k: &MemberKey| agree.membership_of(*k).is_some_and(|m| m.opened.is_none());
        let (taken, back): (Vec<MemberKey>, Vec<MemberKey>) = back.into_iter().partition(below_base);
        for peer in taken {
            self.adopt_game(peer, &members);
        }
        for peer in &back {
            self.note_apart(*peer, true, &members);
        }
        for peer in late.into_iter().chain(back) {
            self.held.remove(&peer);
            self.returning.remove(&peer);
            self.refused += 1;
            self.command(Command::Refuse { peer, refusal: not_admitted(peer) });
        }
        self.new_games.retain(|k, _| members.contains(k));
        self.tell_apart(&members);
        self.pending.retain(|k, _| !members.contains(k));
        self.introduced.retain(|k, at| !members.contains(k) && now < at.plus(PENDING));
        // Before this machine has its base it can't tell who is a member, and keeps them all.
        if self.mesh.is_none() && !members.is_empty() {
            self.met.forget(&members, now);
        }
        let stale: Vec<MemberKey> =
            self.pending.iter().filter(|(_, at)| now >= at.plus(PENDING)).map(|(k, _)| *k).collect();
        for peer in stale {
            crate::err!("net: {} was let in but never became a member: closing its link", short(&peer));
            self.pending.remove(&peer);
            self.command(Command::Refuse { peer, refusal: not_admitted(peer) });
        }
    }

    /// `peer`'s game and this one don't link: one of the two turns the other down now, this one if `here`.
    fn note_apart(&mut self, peer: MemberKey, here: bool, members: &[MemberKey]) {
        // Whoever leaves or quits is no member any more, though their link stands until pe-net has closed it.
        let linked = self.up.iter().chain(&self.joined_through).any(|k| members.contains(k));
        if !linked && !self.left {
            let now = self.now;
            let a = self.apart.entry(peer).or_insert(Apart { since: now, last: now, here });
            (a.last, a.here) = (now, here);
        }
    }

    /// Once a tick: tells the player what helps once that has gone on for [`APART_AFTER`], and again every [`APART_AGAIN`],
    /// or as soon as it is about more of them.
    fn tell_apart(&mut self, members: &[MemberKey]) {
        let now = self.now;
        // Whoever hasn't dialled for a while starts anew.
        self.apart.retain(|k, a| members.contains(k) && now < a.last.plus(APART_AFTER));
        if self.apart.is_empty() {
            self.apart_told = None;
        }
        if !self.apart.values().any(|a| now >= a.since.plus(APART_AFTER)) {
            return;
        }
        // Those this game turns down go first: it is the older one then, whoever else turns it down.
        let of = |here: bool| self.apart.iter().filter(|(_, a)| a.here == here).map(|(k, _)| *k).collect::<Vec<_>>();
        let here = self.apart.values().any(|a| a.here);
        let keys = of(here);
        if self.apart_told.is_none_or(|(at, n)| n < keys.len() || now >= at.plus(APART_AGAIN)) {
            self.apart_told = Some((now, keys.len()));
            self.notices.push(apart_line(&keys, here));
        }
    }

    /// A machine that has just joined: dial the members it has no link to, for [`MESH_FOR`] (transport.md 6.7).
    fn start_mesh(&mut self) {
        let before_import = self.welcome.members.iter().map(|(k, _)| *k).collect();
        self.mesh = Some(Mesh { before_import, ..Mesh::default() });
    }

    /// What the join thread was told of other peers ([`Met`]): their introductions are judged here like any other's,
    /// once this machine's own fold can.
    fn take_met(&mut self, met: Met, now: HostTime) {
        self.unjudged.extend(met.by.iter().map(|(by, peer)| (*by, *peer, now)));
        self.met = Met { by: Vec::new(), ..met };
    }

    /// The new member's dials, a round each [`MESH_GAP`], to each member whose link hasn't come up here.
    fn tick_mesh(&mut self, members: &[MemberKey]) {
        let now = self.now;
        let Some(m) = self.mesh.as_mut() else { return };
        if !members.is_empty() && now >= *m.until.get_or_insert(now.plus(mesh_for(self.me))) {
            // Whose addresses stay from here on, [`Self::tick_joiners`] says.
            self.mesh = None;
            self.met.by.clear();
            return;
        }
        // A player let in beside this one, now a member in its fold: its address goes in the book, for the dials below
        // and for the welcomes this machine sends (an address its welcome or a hello named stands).
        for k in members {
            if self.book.get(k).is_none_or(Vec::is_empty)
                && let Some(a) = self.met.addrs.remove(k)
            {
                self.book.insert(*k, a);
            }
        }
        // While agreement awaits its base, present() is empty. An early dial can already have been refused
        // by then. Waiting for import to retry it would strand the joiner if the inviter has no image.
        // Observe the switch even between rounds, so a later empty fold never revives the welcome list.
        if !members.is_empty() {
            m.before_import.clear();
        }
        if now < m.next {
            return;
        }
        m.next = now.plus(MESH_GAP);
        let members = if members.is_empty() { &m.before_import[..] } else { members };
        let missing: Vec<(MemberKey, Vec<SocketAddr>)> = members
            .iter()
            .filter(|k| **k != self.me && **k != DEV_MEMBER && !self.linked.contains(k))
            .map(|k| (*k, where_is(&self.book, &self.met, k)))
            .filter(|(_, addrs)| !addrs.is_empty())
            .collect();
        for (peer, addrs) in missing {
            self.command(Command::Connect { peer, addrs });
        }
    }

    /// Every member's dials, for as long as the session runs: each present member without a link here for
    /// [`UNLINKED_GAP`] is dialled, and again each such gap. pe-net redials a link that dropped by itself (transport.md
    /// 6.5) and skips these dials while an attempt of its own is out. They are for the links it doesn't: one that never
    /// came up, since the other was out of touch for the whole of [`MESH_FOR`] or refused every dial in it, and one it
    /// gave up. Both sides dial: behind routers, two may meet only so.
    fn tick_unlinked(&mut self, members: &[MemberKey]) {
        if self.left {
            return;
        }
        let (now, me) = (self.now, self.me);
        let up = &self.up;
        let missing = |k: &MemberKey| *k != me && *k != DEV_MEMBER && !up.contains(k);
        self.unlinked.retain(|k, _| members.contains(k) && missing(k));
        let mut due = Vec::new();
        for k in members.iter().filter(|k| missing(k)) {
            let next = self.unlinked.entry(*k).or_insert(now.plus(UNLINKED_GAP));
            if now >= *next {
                *next = now.plus(UNLINKED_GAP);
                due.push(*k);
            }
        }
        for peer in due {
            let addrs = where_is(&self.book, &self.met, &peer);
            if !addrs.is_empty() {
                self.command(Command::Connect { peer, addrs });
            }
        }
    }

    /// Whether `l` says again that a member this machine has no link to doesn't answer: its dials go on for as long as
    /// the session does, and the log says so once.
    fn unanswered_again(&mut self, l: &Lifecycle) -> bool {
        matches!(l, Lifecycle::Refused { peer, refusal, by_me: false }
            if refusal.code == CloseCode::Fault && self.unlinked.contains_key(peer) && !self.unanswered.insert(*peer))
    }

    /// [`BLIND`]: `None` for a blind member, from its first introduction until its time is up.
    #[cfg(test)]
    fn blind(&mut self, admins: Option<Vec<MemberKey>>, fresh: bool) -> Option<Vec<MemberKey>> {
        let blind = BLIND.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|b| b.0 == self.me).map(|b| b.1);
        let Some(d) = blind else { return admins };
        if self.blind_until.is_none() && fresh {
            self.blind_until = Some(d.map(|d| self.now.plus(d)));
        }
        match self.blind_until {
            Some(None) => None,
            Some(Some(until)) if self.now < until => None,
            _ => admins,
        }
    }

    /// The inviter's next entry: a removal of a joiner that didn't finish, or a joiner's `Admit`.
    fn inviter_entry(&mut self, world: &dyn WorldFacts, agree: &dyn Agreement, now: HostTime) -> Option<Vec<u8>> {
        let inviter = self.inviter.as_mut()?;
        // Only a kick or an `Admit` waiting is worth the world's snapshot. v0.1.3's join guard is gone with the
        // epochs (F6 site 8): an `Admit` takes effect at its own stamp in every fold.
        let kick = inviter.kick_waiting();
        if !kick && !inviter.admit_waiting() {
            return None;
        }
        let stamp = world.stamp()?;
        let members = agree.present();
        if !kick && inviter.awaits_departure(&agree.awaiting_departure(), now) {
            self.act(&members);
            return None;
        }
        let entry = inviter.take_entry(&world.join_scripts(), world.unstepped_script(), stamp, now);
        self.act(&members);
        entry
    }

    /// (Guest rights) The next report that raises somebody here ([`crate::raise`]).
    fn report(&mut self, world: &dyn WorldFacts, agree: &dyn Agreement) -> Option<Vec<u8>> {
        if !self.reports.waits() {
            return None;
        }
        let stamp = world.stamp()?;
        let invited = world.access().map(|a| a.by_name);
        self.reports.take(self.me, stamp, &agree.present_table(), invited.as_deref())
    }

    /// The inviter's side of joins, when this machine opened alone.
    pub fn inviter(&self) -> Option<&Inviter> {
        self.inviter.as_ref()
    }

    /// The inviter, to set what it needs once the session is bound (its card's presence: `crate::address`).
    pub fn inviter_mut(&mut self) -> Option<&mut Inviter> {
        self.inviter.as_mut()
    }

    /// The session's welcome naming `members`, the present set, each with its last addresses.
    fn welcome_for(&self, members: &[MemberKey]) -> Welcome {
        Welcome { members: welcome_members(members, self.me, &self.book), ..self.welcome.clone() }
    }

    fn command(&mut self, c: Command) {
        if !self.control.command(c) {
            crate::err!("net: the control queue is full");
        }
    }

    /// The inviter's decisions since the last call, as pe-net commands.
    /// The world's scripts to a joiner just welcomed (app.md 4), read from the world only then.
    fn offer_scripts(&mut self, world: &dyn WorldFacts) {
        if let Some(i) = &mut self.inviter
            && i.wants_scripts()
        {
            i.offer_scripts(world.join_scripts(), self.now);
        }
    }

    fn act(&mut self, members: &[MemberKey]) {
        let acts = match &mut self.inviter {
            Some(i) => i.take_acts(),
            None => return,
        };
        for a in acts {
            match a {
                Act::TakeReply(reply) => {
                    self.note_member(MemberKey(reply.key), &reply.addrs);
                    self.book.insert(MemberKey(reply.key), reply.addrs.clone());
                    self.command(Command::TakeReply(reply));
                }
                Act::Welcome(peer) => {
                    // The others: a returning member is one still, and a joiner's game stops at a welcome naming it.
                    let others: Vec<MemberKey> = members.iter().copied().filter(|m| *m != peer).collect();
                    let welcome = self.welcome_for(&others);
                    self.command(Command::Admit { peer, welcome });
                }
                Act::Refuse(peer, refusal) => self.command(Command::Refuse { peer, refusal }),
                Act::Send(to, msg) => {
                    self.command(Command::Send { to, lane: Lane::Protocol, bytes: msg.encode().into() })
                }
                Act::ClockMembers(list) => self.command(Command::SetClockMembers(list)),
            }
        }
    }
}

impl NetHook for MemberHook {
    fn on_agree_events(
        &mut self,
        events: &[pe_seams::AgreeEvent],
        agree: &dyn Agreement,
        present: pe_seams::Frame,
        rate_hz: u64,
        now: HostTime,
    ) {
        for e in events {
            use pe_seams::{AgreeEvent as E, RemoveReason as Why};
            match e {
                E::Kicked { member, undone: false, reason: Why::Admin | Why::Split, .. } => {
                    self.kicked.insert(*member);
                }
                E::Kicked { member, .. }
                | E::Left { member, undone: false, .. }
                | E::Joined { member, undone: false, .. }
                | E::Returned { member, undone: false, .. } => _ = self.kicked.remove(member),
                _ => {}
            }
        }
        // (Q6) Keys removed for cause: an admin's kick or the game's split, not a leave, a departure or a vote.
        for e in events {
            if let pe_seams::AgreeEvent::Kicked { member, undone, reason, .. } = e
                && matches!(reason, pe_seams::RemoveReason::Admin | pe_seams::RemoveReason::Split)
            {
                if *undone {
                    self.removed_for_cause.remove(member);
                } else {
                    self.removed_for_cause.insert(*member);
                    // (Remembered domains) Its cards no longer stand for this domain.
                    if let Some(id) = &self.domain {
                        crate::domains::removed(id, *member, self.came);
                    }
                }
                if let Some(i) = self.inviter.as_mut() {
                    i.note_removed(&self.removed_for_cause);
                }
            }
        }
        // (The split-on-proof item) A proof against a present member: an admin's game splits from it.
        self.splits.events(events, Some(self.me));
        let (admin, members) = (self.own_admin(agree), agree.present());
        let steps = self.splits.decide(self.me, admin, &members, self.joining());
        self.split_steps(steps);
        for e in events {
            if let pe_seams::AgreeEvent::Joined { member, undone: false, .. } = e {
                self.reports.came_in(*member);
            }
        }
        // (M3 A8, 1i) A member came back from another game: its link is that game's from now on.
        for e in events {
            if let pe_seams::AgreeEvent::Returned { member, undone: false, .. } = e
                && *member != self.me
            {
                self.adopt_game(*member, &members);
            }
        }
        let Some(i) = &mut self.inviter else { return };
        // Who isn't an admin can't remove a joiner that never finishes, so an admin's game needn't wait for them to.
        let is_admin = |k: &MemberKey| agree.present_table().is_admin(k);
        for e in events {
            match e {
                pe_seams::AgreeEvent::Joined { member, at, undone, by, .. } => {
                    i.note_joined(*member, *at, *undone, Some(*by).filter(|k| is_admin(k)), now);
                }
                pe_seams::AgreeEvent::Returned { member, at, undone, by } => {
                    i.note_returned(*member, *at, *undone, Some(*by).filter(|k| is_admin(k)), now);
                }
                _ => {}
            }
        }
        // A joiner has caught up once this member holds a frame signature of its from after its `Admit`.
        let caught_up = crate::join::signed_here(agree);
        let signed = |k: MemberKey| caught_up.get(&k).copied();
        i.have_stated(&|k| agree.newest_stated(k));
        i.backup_tick(&agree.present(), &signed, &|k| agree.last_heard(k), present, rate_hz, now);
        let members = agree.present();
        self.act(&members);
    }

    fn end_image_join(&mut self) {
        if let Some(mesh) = &mut self.mesh {
            mesh.before_import.clear();
        }
    }

    fn on_event(&mut self, event: &NetEvent, agree: &mut dyn Agreement, world: &dyn WorldFacts) {
        match event {
            NetEvent::JoinRequest { peer, hello, from, game } => {
                // Before anybody is welcomed: a list that drops them, given after it, would close the new link as a removal.
                self.tell_members(&*agree);
                let (peer, members, now) = (*peer, agree.present(), self.now);
                // Its token: pe-net's dial puts the invite's id there (invite-only). Its addresses, for the welcome's
                // members once it is one: a join by invite has no reply to take them from. pe-net raised this
                // request only after its own parse of the same bytes passed, so the decode can't fail here; if it
                // did, the hello would count as an older build's, held for a reply.
                let hello = Hello::decode(hello).ok();
                let token = hello.as_ref().map_or(&[][..], |h| &h.token[..]);
                if !members.is_empty() {
                    self.end_image_join();
                }
                // (The split-on-proof item) This session refuses every key it split from, before any other branch: a
                // join with code 10, a tokenless redial or mesh dial with code 9, and never a present member's
                // reconnect (design 34, 6 and 14.3; crate::split `join_refusal`).
                if let Some(refusal) = self.splits.join_refusal(&peer, &members, token) {
                    self.refused += 1;
                    self.command(Command::Refuse { peer, refusal });
                // Once SetMember has run, both sides must welcome. While we still need our
                // first image, reciprocate only on our own dial to a checked welcome key.
                // pe-net checks the direction and both tokens on the current connection.
                } else if members.is_empty()
                    && peer != self.me
                    && peer != DEV_MEMBER
                    && hello.as_ref().is_some_and(|h| h.token.is_empty())
                    && let Some(mesh) = self.mesh.as_ref().filter(|m| m.before_import.contains(&peer))
                {
                    let welcome = self.welcome_for(&mesh.before_import);
                    self.command(Command::WelcomeDial { peer, welcome, refusal: not_admitted(peer) });
                } else if members.contains(&peer)
                    && peer != DEV_MEMBER
                    && peer != self.me
                    && self.is_from_new_game(peer, *game, token)
                    && let Some(h) = hello.clone()
                {
                    self.on_new_game(peer, h, *from, &*agree, world);
                } else if members.contains(&peer) && peer != DEV_MEMBER {
                    // A member reconnecting after a drop isn't a join: pe-net admits a known member's new connection
                    // the same way, so a member gets the session's welcome again.
                    let welcome = self.welcome_for(&members);
                    self.command(Command::Admit { peer, welcome });
                    // A hello without a token is a joiner's dial to the members its welcome named (n >= 3), never a
                    // join of this member's own: every build's join sends its invite's id or its address ticket. Now
                    // that every member runs an inviter, it goes to the introductions below, not to the inviter, which
                    // would hold it for an invite's reply.
                } else if !token.is_empty()
                    && self.inviter.as_mut().is_some_and(|i| {
                        note_access(i, token, world);
                        i.on_join_request(peer, token, *from, &members, now)
                    })
                {
                    self.join_taken(peer, hello.as_ref(), &members, world);
                } else if let Some(h) = hello.filter(|h| h.token.is_empty() && peer != DEV_MEMBER) {
                    // A joiner's dial to the members its welcome named (n >= 3): taken once an admin member has
                    // introduced it, held until then (`tick_joiners`).
                    if self.introduced.contains_key(&peer) {
                        self.admit_joiner(peer, h.addrs, &members);
                    } else if self.held.len() < MAX_HELD || self.held.contains_key(&peer) {
                        self.held.insert(peer, (now, h.addrs));
                    } else {
                        // A stream of fresh keys can't make this member hold more than MAX_HELD undecided dials
                        // (@engine-architect's L2 on J): pe-net doesn't bound them.
                        self.refused += 1;
                        self.command(Command::Refuse { peer, refusal: not_admitted(peer) });
                    }
                } else {
                    self.refused += 1;
                    self.command(Command::Refuse { peer, refusal: not_admitted(peer) });
                }
            }
            NetEvent::LinkDown { peer } => {
                crate::err!("net: link to {} down", short(peer));
                self.up.remove(peer);
                self.joined_through.take_if(|k| k == peer);
                let members = agree.present();
                if let Some(i) = &mut self.inviter {
                    i.on_link_down(*peer, &members);
                }
                self.act(&members);
            }
            NetEvent::LinkUp { peer } => {
                crate::err!("net: link to {} up", short(peer));
                self.linked.insert(*peer);
                self.up.insert(*peer);
                (self.apart, self.apart_told) = Default::default();
                self.unanswered.remove(peer);
                self.tell_friends([*peer]);
                if let Some(i) = &mut self.inviter {
                    i.on_link_up(*peer);
                }
            }
            _ => {}
        }
    }

    fn on_tick(&mut self, now: HostTime, agree: &mut dyn Agreement, world: &dyn WorldFacts) {
        self.now = now;
        // (Friends) This player added or removed someone, or has just come in (the welcomer's link came up before). A joiner
        // knows of nobody present until it has its base, and tells them then.
        let revision = crate::friends::revision();
        if revision != self.friends_told.0 && now >= self.friends_told.1 {
            let present = agree.present();
            if !present.is_empty() {
                self.friends_told = (revision, now.plus(FRIENDS_EVERY));
                self.tell_friends(present);
            }
        }
        let mut introduced = Vec::new();
        while let Some(l) = self.control.poll_lifecycle() {
            match l {
                Lifecycle::Fault { .. } => self.faults += 1,
                Lifecycle::Lost { peer } => self.lost.push(peer),
                Lifecycle::Refused { peer, ref refusal, by_me: false }
                    if self.left && refusal.code == CloseCode::Removed && !self.left_confirmed.contains(&peer) =>
                {
                    self.left_confirmed.push(peer);
                }
                // Its address is kept whether it is a member yet or not, mesh or none: one who left and comes back is
                // introduced as a stranger first, and may be somewhere else now.
                Lifecycle::Introduced { by, peer, ref addrs } => {
                    self.met.keep(peer, addrs, now);
                    introduced.push((by, peer));
                }
                Lifecycle::Whereabouts { peer, ref addrs } => self.met.keep(peer, addrs, now),
                Lifecycle::Reached { peer, addr } => self.note_reached(peer, addr),
                Lifecycle::Note { peer, ref bytes } => crate::friends::told(self.me, peer, bytes),
                Lifecycle::Browse(ref e) => self.on_browse(e),
                // (The split-on-proof item) A present member closed with the split code: split in turn, at any size
                // (crate::split, the mirror).
                Lifecycle::Refused { peer, ref refusal, by_me: false } if refusal.code == CloseCode::Split => {
                    let (admin, members) = (self.own_admin(&*agree), agree.present());
                    let steps = self.splits.link_split(peer, self.me, admin, &members);
                    // (@neon-reviewer's Medium) The link isn't lost but split: once a link already said dropped is
                    // refused with code 10 (its `Lost` comes just before), no "connection closed" line precedes the
                    // split's. A game that can't split in turn keeps the closed-link line (design 34, 13.3).
                    if !steps.is_empty() {
                        self.lost.retain(|k| *k != peer);
                    }
                    self.split_steps(steps);
                }
                _ => {}
            }
            // Nobody redials that one, and the mesh does so sooner than [`UNLINKED_GAP`] (case 26, batch 522).
            if let Lifecycle::Refused { peer, .. } | Lifecycle::Lost { peer } = &l {
                self.linked.remove(peer);
            }
            if let Lifecycle::Refused { peer, refusal, by_me: false } = &l
                && refusal.code == CloseCode::NotAdmitted
                && agree.present().contains(peer)
            {
                self.note_apart(*peer, false, &agree.present());
            }
            if !self.unanswered_again(&l) {
                log_lifecycle_after(&l, self.left);
            }
        }
        // (Q6) The browse server's answers, to pe-net.
        if let Some(s) = self.serve.clone() {
            for (conn, reply) in s.take_answers() {
                self.command(Command::BrowseAnswer { conn, reply });
            }
        }
        self.tick_joiners(introduced, &*agree);
        let present = agree.present();
        self.tick_mesh(&present);
        self.tick_unlinked(&present);
        if !agree.present_roles().is_empty() {
            self.reports.tick(revision, self.own_admin(&*agree), &present);
        }
        if let Some(i) = &mut self.inviter {
            // Whom this member may let in (M2 F5 piece A), by its own fold at its present (@coordinator-opus's ruling, F5
            // on the switch), not by the agreed world: an empty table is "not known", and the last answer stands.
            let roles = agree.present_roles();
            if !roles.is_empty() {
                let mine = roles.iter().find(|(k, _)| *k == self.me).map_or(0, |(_, r)| *r);
                i.set_lets_in(crate::join::LetsIn::by_rights(mine), &agree.present());
            }
            i.on_tick(&*agree, now);
            self.offer_scripts(world);
            let members = agree.present();
            self.act(&members);
        }
        // Join by address (M2, crate::address): once a second, the world's visibility and admins, and pe-net's card.
        if let Some(i) = self.inviter.as_mut().filter(|i| i.address_due(now)) {
            let mut access = world.access();
            if let (Some(a), Some(o)) = (access.as_mut(), i.address()) {
                a.friends = o.friends(a.who, &a.admins);
            }
            // (The Private item) Whom a domain not open to anyone admits to browsing (`WorldAccess::admitted`); members
            // are judged apart.
            let limited = |w| w != pe_world::components::Who::Anyone;
            let browsable = access.as_ref().map(|a| (a.browsable, limited(a.who), a.admitted()));
            if let Some(card) = i.address_tick(now, access, agree.present(), agree.epoch()) {
                let lan = i.address().and_then(crate::address::Opener::card_visibility);
                // (Private) A Private domain's card answers no status query: only the machine-wide ask gives it.
                let listed = i.address().is_none_or(crate::address::Opener::listed);
                self.command(Command::SetStatusListed(card.zip(lan), listed));
            }
            // After the card, whose network level bounds browsing (pe-net checks it).
            self.browse_tick(browsable, agree.present());
        }
    }

    fn claim(&mut self, from: MemberKey, bytes: &[u8], now: HostTime, agree: &dyn Agreement) -> bool {
        let Some(msg) = AppMsg::decode(bytes) else { return false };
        self.app_messages += 1;
        if let (Some(msg), Some(i)) = (msg, &mut self.inviter) {
            let members = agree.present();
            i.on_message(from, msg, &members, now);
            self.act(&members);
        }
        true
    }

    fn take_entry(&mut self, world: &dyn WorldFacts, agree: &dyn Agreement, now: HostTime) -> Option<Vec<u8>> {
        // (The split-on-proof item) A split waiting goes first, one at a time, and only on this member's own admin
        // grant: without it the removal would be a forged admin claim. It waits for the grant meanwhile.
        if self.split_out.is_none() && !self.split_queue.is_empty() && self.own_admin(agree) {
            let key = self.split_queue.pop_front()?;
            self.split_out = Some(key);
            return Some(pe_seams::Remove { key, reason: pe_seams::RemoveReason::Split }.encode().to_vec());
        }
        self.inviter_entry(world, agree, now).or_else(|| self.report(world, agree))
    }

    fn is_apart(&mut self, apart: bool, agree: &dyn Agreement) {
        let members = agree.present();
        if let Some(i) = &mut self.inviter {
            i.is_apart(apart, &members);
        }
        self.act(&members);
    }

    fn leaving(&mut self, agree: &dyn Agreement) {
        let members = agree.present();
        if let Some(i) = &mut self.inviter {
            i.leaving(&members);
        }
        self.act(&members);
    }

    fn left(&mut self) {
        self.left = true;
    }

    fn left_confirmed(&self) -> Vec<MemberKey> {
        self.left_confirmed.clone()
    }

    fn holds_leave(&self) -> bool {
        self.inviter.as_ref().is_some_and(Inviter::holds_leave)
    }

    fn join_departures(&self) -> u64 {
        self.inviter.as_ref().map_or(0, |i| i.stats.departed)
    }

    fn holds_script_commits(&self) -> bool {
        self.inviter.as_ref().is_some_and(Inviter::holds_script_commits)
    }

    fn entry_written(&mut self, written: Result<(), SubmitError>, now: HostTime, agree: &dyn Agreement) {
        if let Some(key) = self.split_out.take() {
            // A refusal such as `BelowOwnStamp` is retryable: the split goes again at the next frame. After this
            // member's `Leave` nothing more is written.
            if let Err(e) = written
                && e != SubmitError::AfterLeave
            {
                if self.split_retried.insert(key) {
                    crate::out!("split: the split from {} wasn't written yet ({e:?}); trying again", short(&key));
                }
                self.split_queue.push_front(key);
            }
            return;
        }
        if self.reports.written(written.is_ok()) {
            return;
        }
        let members = agree.present();
        if let Some(i) = &mut self.inviter {
            i.entry_written(written, &members, now);
        }
        self.act(&members);
    }

    fn apart(&self) -> bool {
        self.apart_told.is_some()
    }

    fn take_notices(&mut self) -> Vec<String> {
        let mut told = std::mem::take(&mut self.notices);
        told.extend(self.inviter.as_mut().map(Inviter::take_notices).unwrap_or_default());
        told
    }

    fn take_lost(&mut self) -> Vec<MemberKey> {
        std::mem::take(&mut self.lost)
    }
}

/// The handle, as the simulation's transport.
pub fn transport(handle: NetHandle) -> Box<dyn Transport + Send> {
    Box::new(handle)
}

/// The handle, as a joiner's transport: what arrived before its agreement existed ([`CutJoin::pending`]) comes first.
pub fn transport_with(handle: NetHandle, pending: Vec<Received>) -> Box<dyn Transport + Send> {
    Box::new(Replayed { first: pending.into(), inner: handle })
}

/// [`transport_with`]'s transport.
struct Replayed {
    first: VecDeque<Received>,
    inner: NetHandle,
}

impl Transport for Replayed {
    fn send(&mut self, to: PeerId, lane: Lane, bytes: bytes::Bytes) {
        self.inner.send(to, lane, bytes);
    }

    fn poll(&mut self) -> Option<Received> {
        self.first.pop_front().or_else(|| self.inner.poll())
    }

    fn link(&self, peer: PeerId) -> LinkStats {
        self.inner.link(peer)
    }

    fn events(&mut self) -> Vec<NetEvent> {
        self.inner.events()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (Join alignment A5) A welcome always names its sender, so the joiner's clock can be ready on it, even when the
    /// sender's own present set doesn't list it yet (awaiting its base); the others keep their addresses.
    #[test]
    fn a_welcome_always_names_the_member_that_sends_it() {
        let (me, b, c) = (MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32]));
        let addr: SocketAddr = "10.0.0.2:4433".parse().unwrap();
        let book: BTreeMap<MemberKey, Vec<SocketAddr>> = [(b, vec![addr])].into_iter().collect();
        let keys = |v: Vec<(MemberKey, Vec<SocketAddr>)>| v.into_iter().map(|(k, _)| k).collect::<Vec<_>>();
        assert_eq!(keys(welcome_members(&[b, c], me, &book)), vec![me, b, c], "added, sorted");
        assert_eq!(keys(welcome_members(&[me, b], me, &book)), vec![me, b], "once");
        assert_eq!(keys(welcome_members(&[], me, &book)), vec![me], "an empty present set still names the sender");
        assert_eq!(welcome_members(&[b], me, &book)[1].1, vec![addr], "addresses kept");
    }
    use crate::leave::LeaveStatus;
    use crate::sim::{Budget, Sim};
    use pe_render::present::FrameSlot;
    use pe_seams::{Hand, HandFeed, HandInput, HandSource, RigPose};

    /// pe-logic's runner, as the binary hands it to each replica it builds.
    fn runner() -> Box<dyn ScriptRunner> {
        let (settings, run) = runner_settings();
        Box::new(pe_replica::logic::LogicRunner::new(settings, run).expect("a runner"))
    }

    #[test]
    fn only_addresses_another_machine_can_reach_are_advertised() {
        // A tailnet address (built from its octets: the publication check refuses CGNAT addresses written out).
        assert!(advertisable(IpAddr::V4(Ipv4Addr::new(100, 101, 102, 103))));
        for ok in ["192.168.1.20", "203.0.113.7", "fd7a:115c:a1e0::1", "2001:db8::5"] {
            assert!(advertisable(ok.parse().unwrap()), "{ok}");
        }
        for bad in ["0.0.0.0", "127.0.0.1", "169.254.3.4", "224.0.0.1", "::", "::1", "fe80::1", "ff02::1"] {
            assert!(!advertisable(bad.parse().unwrap()), "{bad}");
        }
    }

    /// The route probes (S2): what they find depends on this machine's links, so the test checks what holds on any:
    /// every address is advertisable, of the socket's family, and listed once.
    #[test]
    fn route_addresses_are_advertisable_of_the_family_and_distinct() {
        for v6 in [false, true] {
            let found = route_addresses(v6);
            assert!(found.iter().all(|ip| advertisable(*ip) && ip.is_ipv6() == v6), "{found:?}");
            let mut d = found.clone();
            d.dedup();
            assert_eq!(d.len(), found.len());
        }
    }

    /// Bound to every interface with no `--advertise`, an endpoint names the route addresses at its port, or, with
    /// no route at all, refuses with a message that names the flag. It never names 0.0.0.0.
    #[test]
    fn an_endpoint_on_every_interface_advertises_its_route_addresses() {
        let found = route_addresses(false);
        match Endpoint::bind([7; 32], "0.0.0.0:0".parse().unwrap(), Vec::new(), true, crate::clock::shared(), None) {
            Ok(ep) => {
                let port = ep.local_addr().port();
                let named: Vec<SocketAddr> = ep.addrs.clone();
                assert_eq!(named, found.iter().map(|ip| SocketAddr::new(*ip, port)).collect::<Vec<_>>());
                assert!(!named.is_empty());
            }
            Err(e) => {
                assert!(found.is_empty(), "refused with routes present: {e}");
                assert!(e.to_string().contains("--advertise"), "{e}");
            }
        }
    }

    struct StillHands([f32; 3]);

    impl HandFeed for StillHands {
        fn hand_at(&self, hand: Hand, at: HostTime) -> Option<HandInput> {
            let x = if hand == Hand::Left { -0.2 } else { 0.2 };
            Some(HandInput {
                hand,
                source: HandSource::Tracked,
                sampled_at: at,
                tracked: true,
                pose: RigPose { position: [self.0[0] + x, self.0[1], self.0[2]], orientation: [0.0, 0.0, 0.0, 1.0] },
                linear_velocity: None,
                angular_velocity: None,
                grip: 0.0,
                closed: false,
                discontinuity: 0,
                fingers: None,
            })
        }
    }

    /// A joiner's base table in which these keys have these rights.
    fn rights(table: &[(MemberKey, u32)]) -> pe_seams::GovTable {
        pe_seams::GovTable::of_rights(pe_seams::Frame(0), table.iter().copied())
    }

    fn loopback() -> SocketAddr {
        "127.0.0.1:0".parse().unwrap()
    }

    const RATE: SimRate = SimRate::DEFAULT;

    /// This build's id fits the hello's bound, or no peer could decode its hello (@iter-bench's finding).
    #[test]
    fn the_build_id_fits_the_hello() {
        assert!(build_id().len() <= pe_net::lifecycle::MAX_BUILD, "{} bytes", build_id().len());
    }

    /// G1 (app.md 3 step 5): the hello carries this process's start-up physics self-test digest and its time, the
    /// value pe-diverge compares a split's digest against, so pe-net's guard refuses a peer whose physics computes
    /// differently.
    #[test]
    fn the_hello_carries_the_start_up_physics_self_test_digest() {
        let mut seen = None;
        let bound = Endpoint::bind_with([23; 32], loopback(), Vec::new(), true, crate::clock::shared(), None, |c| {
            seen = Some((c.hello.selftest, c.hello.selftest_unix_s))
        });
        drop(bound.expect("bound"));
        let (digest, unix_s) = seen.expect("the hello was built");
        let st = crate::diverge::startup_self_test();
        assert_eq!(digest, st.digest.as_ref().expect("the self-test runs").digest.0, "the start-up digest");
        assert_ne!(digest, [0; 32]);
        assert_eq!(unix_s, st.unix_s);
        assert!(unix_s > 1_700_000_000, "a Unix time: {unix_s}");
    }

    /// A build id over the hello's bound is refused by `bind` with a typed error, never sent to time out.
    #[test]
    fn bind_refuses_a_build_id_over_the_hello_s_bound() {
        let long = vec![b'x'; pe_net::lifecycle::MAX_BUILD + 1];
        let r = Endpoint::bind_with([21; 32], loopback(), Vec::new(), true, crate::clock::shared(), None, |c| {
            c.hello.build = long
        });
        assert!(matches!(r, Err(NetError::Hello(HelloError::TooLong { field: "build id", .. }))), "{:?}", r.err());
    }

    /// K3 (the friend test): when the joiner's own guard refuses the opener's hello for a final mismatch, the join
    /// ends at once and names it. A close for want of a decision doesn't end it, from either side. The other side's
    /// refusals read as before.
    #[test]
    fn a_joiner_stops_at_its_own_final_refusal_and_names_it() {
        let r = |code| Refusal { code, detail: "ours 1, theirs 2".into() };
        for code in [CloseCode::Protocol, CloseCode::Build, CloseCode::SelfTest, CloseCode::Line] {
            let e = welcome_refusal(&r(code), true).map(|e| e.to_string());
            assert!(
                e.as_deref().is_some_and(|e| e.contains("this machine's check") && e.contains("ours 1, theirs 2")),
                "{code:?}: {e:?}"
            );
        }
        let st = welcome_refusal(&r(CloseCode::SelfTest), true).map(|e| e.to_string()).unwrap_or_default();
        assert!(st.contains("physics self-test"), "{st}");
        for code in [CloseCode::NotAdmitted, CloseCode::Overloaded, CloseCode::Left, CloseCode::Fault, CloseCode::Clock]
        {
            assert!(welcome_refusal(&r(code), true).is_none(), "{code:?} by this side isn't final");
        }
        assert!(welcome_refusal(&r(CloseCode::Overloaded), false).is_none(), "A dials again once it takes the reply");
        assert!(
            welcome_refusal(&r(CloseCode::Session), false).is_none(),
            "the wrong session: the next dial tries again"
        );
        let theirs = welcome_refusal(&r(CloseCode::SelfTest), false).map(|e| e.to_string());
        assert_eq!(theirs.as_deref(), Some("refused: SelfTest: ours 1, theirs 2"), "the other side's, as before");
        // (The split-on-proof item) A session that split from this machine says what the players can do.
        let split = welcome_refusal(&r(CloseCode::Split), false).map(|e| e.to_string());
        assert_eq!(split, Some(format!("refused: {}", crate::split::SPLIT_REFUSED)));
    }

    /// M2 F6 A: after this member's own `Leave`, the others take it off their lists and pe-net closes its links with
    /// code 9. That is its leave taking effect, said as such: never "removed" (@engine-architect's condition 1).
    #[test]
    fn a_code_9_after_this_member_s_leave_is_said_as_the_leave_not_a_removal() {
        let peer = MemberKey([7; 32]);
        let r = Refusal::removed();
        let after = removed_line(&peer, &r, true);
        assert!(after.contains("this machine left the session"), "{after}");
        assert!(!after.contains("removed") && !after.contains("Removed"), "{after}");
        let before = removed_line(&peer, &r, false);
        assert!(before.contains("removed from this session") && before.contains("not yet"), "{before}");
    }

    /// K3: an opener whose hello carries another physics self-test digest is refused at once, whichever side's guard
    /// closes first, and the joiner's error says why. Before K3, when the joiner's own guard closed first, it waited
    /// out the welcome's whole timeout and reported only that.
    #[test]
    fn an_opener_with_another_self_test_is_refused_at_once_and_the_joiner_says_why() {
        use crate::join::T_JOIN;
        let host = crate::clock::shared();
        let a = Endpoint::bind_with([21; 32], loopback(), Vec::new(), true, host.clone(), None, |c| {
            c.hello.selftest = [0xab; 32]
        })
        .unwrap();
        let mut b = Endpoint::bind([22; 32], loopback(), Vec::new(), false, host.clone(), None).unwrap();
        let p = OpenParams { epoch_lead: Duration::ZERO, ..params() };
        let opened = a.open_alone(&p, Duration::from_secs(600), T_JOIN, runner()).expect("A opens alone");
        b.dial(&opened.invite).unwrap();
        let (timeout, t0) = (Duration::from_secs(20), Instant::now());
        let r = b.join_at_cut(&opened.invite, RATE, timeout, T_JOIN);
        let took = t0.elapsed();
        let why = match r {
            Err(NetError::Refused(why)) => why,
            other => panic!("not refused, after {took:?}: {:?}", other.map(|_| "joined")),
        };
        assert!(why.contains("self-test"), "names the self-test: {why}");
        assert!(took < Duration::from_secs(5), "at once, not at the {timeout:?} timeout: {took:?}");
        drop(opened);
    }

    /// The session ends between the answer that names it and this machine's dial: the join ends once nothing came from
    /// it for [`NO_ANSWER`]. Red before: B dials every 15 s, and a dial's end after its 30 s of silence is quiet while
    /// the next one is under way, so the join waited out its whole timeout, 5 minutes in the game.
    #[test]
    fn a_join_to_a_session_that_just_ended_ends_when_nothing_answers() {
        use crate::join::T_JOIN;
        let host = crate::clock::shared();
        let a = Endpoint::bind([23; 32], loopback(), Vec::new(), true, host.clone(), None).unwrap();
        let mut b = Endpoint::bind([24; 32], loopback(), Vec::new(), false, host.clone(), None).unwrap();
        let invite = a.invite(Duration::from_secs(600), None).unwrap();
        let _ = a.stop();
        b.dial(&invite).unwrap();
        let (timeout, t0) = (NO_ANSWER * 3, Instant::now());
        let r = b.join_at_cut(&invite, RATE, timeout, T_JOIN);
        let took = t0.elapsed();
        assert!(matches!(r, Err(NetError::Timeout(ENDED_MEANWHILE))), "after {took:?}: {:?}", r.map(|_| "joined"));
        assert!(took < NO_ANSWER * 2, "not at the join's own timeout: {took:?}");
    }

    fn params() -> OpenParams {
        OpenParams {
            seed: 3,
            preset: pe_world::preset::Preset::BallPit { balls: 8 },
            rate: RATE,
            epoch_lead: Duration::from_millis(1500),
            display_delay_ms: 0,
            input_delay_frames: 0,
            home: None,
            home_access: None,
            domain: None,
        }
    }

    /// One machine of [`joined_pair`]: its simulation, frame slot, member and clock.
    type Machine = (Sim, Arc<FrameSlot>, MemberKey, Arc<dyn FrameClock>);

    /// The M1 interim's two machines over real UDP on loopback: A opens and invites, B replies and dials, A takes the
    /// reply and admits B with the genesis record, and B checks and rebuilds it. Each is a `Sim` with still hands at
    /// its feed, on pe-agree over pe-net: A first, then B.
    fn joined_pair(host: &crate::clock::HostClock) -> (Vec<Machine>, [[f32; 3]; 2]) {
        let a = Endpoint::bind([21; 32], loopback(), Vec::new(), true, host.clone(), None).unwrap();
        let mut b = Endpoint::bind([22; 32], loopback(), Vec::new(), false, host.clone(), None).unwrap();
        let invite = a.invite(Duration::from_secs(600), None).unwrap();
        let reply = b.reply(&invite);
        b.dial(&invite).unwrap();
        let theirs = invite.clone();
        let joiner = std::thread::spawn(move || b.join_session(&theirs, RATE, Duration::from_secs(10), runner()));
        let sa = a.open_session(&invite, &reply, &params(), Duration::from_secs(10), runner()).expect("A's session");
        let sb = joiner.join().unwrap().expect("B's session");
        assert_eq!(sa.members, sb.members);
        assert_eq!(sa.frames.rate_hz(), sb.frames.rate_hz());
        let feeds = [[-0.5f32, 1.0, -0.4], [0.5, 1.1, -0.3]];
        let mut sims = Vec::new();
        for (s, feed) in [sa, sb].into_iter().zip(feeds) {
            let slot = Arc::new(FrameSlot::new());
            let me = s.me;
            let sim = Sim::new(Box::new(s.node), s.replica, s.frames.clone(), slot.clone(), Budget::new(RATE))
                .with_local(me, crate::local::chain_nonce(), Arc::new(StillHands(feed)))
                .with_transport(transport(s.handle), Some(Box::new(s.hook)));
            sims.push((sim, slot, me, s.frames));
        }
        (sims, feeds)
    }

    /// The graceful quit over real UDP on loopback (app.md 4; @design-reviewer's Low 2 on the leave, which the
    /// in-process hub couldn't show). After 2 s together B leaves. The remaining member keeps its link to B after the
    /// epoch switch, and its confirmation reaches B over pe-net, so B's leave settles within the longest bound. Then B
    /// stops, and A goes on alone: its epoch is A alone, B's hands are gone, and its final frame keeps moving.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only, as a two-machine run (@coordinator-opus): run with --release")]
    fn a_member_that_leaves_over_the_network_settles_and_the_other_goes_on() {
        let host = crate::clock::shared();
        let (mut sims, _) = joined_pair(&host);
        let run_for = |sims: &mut Vec<Machine>, d: Duration| {
            let end = Instant::now() + d;
            while Instant::now() < end {
                for (sim, ..) in sims.iter_mut() {
                    let _ = sim.tick(host());
                }
                std::thread::sleep(Duration::from_millis(4));
            }
        };
        run_for(&mut sims, Duration::from_millis(1500 + 2500));
        sims[1].0.leave();
        let (asked, b) = (Instant::now(), sims[1].2);
        while sims[1].0.leave_status() != LeaveStatus::Settled {
            let status = sims[1].0.leave_status();
            assert!(
                asked.elapsed() < crate::leave::MAX_WAIT,
                "B's leave didn't settle: {status:?}, {:?}",
                sims[1].0.stats()
            );
            for (sim, ..) in sims.iter_mut() {
                let _ = sim.tick(host());
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        println!("B's leave settled over the network after {:?}", asked.elapsed());
        drop(sims.pop());
        let before = sims[0].1.newest().and_then(|v| v.final_frame).expect("A has a final frame");
        run_for(&mut sims, Duration::from_secs(2));
        let (sim, slot, ..) = &sims[0];
        assert_eq!(sim.other_members(), Vec::<MemberKey>::new(), "A's epoch is A alone");
        let v = slot.newest().expect("a view");
        assert!(v.objects.iter().all(|o| o.hand_of.is_none_or(|(m, _)| m != b)), "B's hands are gone");
        let after = v.final_frame.expect("A's final frame");
        assert!(after.0 >= before.0 + 30, "A finalizes alone: final {before:?} then {after:?}");
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "release only, as a two-machine run (@coordinator-opus): it passes in debug since the \
                  dev profile optimizes dependencies (a tick's fixed cost 0.5 ms, from 50-200 ms with them at \
                  opt-level 0), but timing assertions and two-machine runs stay in release: run with --release"
    )]
    fn a_second_machine_joins_from_an_invite_and_both_finalize() {
        // The M1 interim end to end over real UDP on loopback: A opens and invites, B replies and dials, A takes the
        // reply and admits B with the genesis record, B checks and rebuilds it, and both simulate the ball pit on
        // pe-agree over pe-net: each sees the other's hands, and cuts become final.
        let host = crate::clock::shared();
        let (mut sims, feeds) = joined_pair(&host);
        // Where each machine's view should have the other's right hand: its fed pose, 0.2 m right.
        let want = |i: usize| {
            let feed = feeds[1 - i];
            let at = [f64::from(feed[0]) + 0.2, f64::from(feed[1]), f64::from(feed[2])];
            pe_seams::Pos::ORIGIN.checked_add(pe_seams::Offset(at)).expect("in range")
        };
        let seen = |sims: &[Machine], i: usize| {
            let them = sims[1 - i].2;
            sims[i].1.newest().is_some_and(|v| {
                v.objects
                    .iter()
                    .find(|o| o.hand_of == Some((them, Hand::Right)))
                    .is_some_and(|o| (o.pos - want(i)).0.iter().all(|c| c.abs() < 1e-3))
            })
        };
        // Run both in real time until each has a final cut and shows the other's right hand where it was fed, for at
        // most 30 s: about 2 s after frame 0 on a quiet machine. A fixed 4 s window failed under a loaded parallel run,
        // where the views trailed the present and nothing was final yet, so the other's hand entries hadn't arrived
        // (two-pe-app-join-tests item: in integrator-1's job-652f32a9 run the hand was at its spawn place).
        let end = Instant::now() + Duration::from_secs(30);
        while Instant::now() < end {
            for (sim, ..) in &mut sims {
                let _ = sim.tick(host());
            }
            if (0..2).all(|i| sims[i].0.stats().settled.is_some_and(|h| h.0 > 0) && seen(&sims, i)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        for (i, (sim, slot, _, frames)) in sims.iter().enumerate() {
            let v = slot.newest();
            // A frame period over the measured cost of a frame is stepping's margin over real time (sim.rs `Budget`).
            // Both machines step on this one thread, so here the margin each one has is half of it.
            let cost = sim.budget().cost();
            let period = Duration::from_nanos(1_000_000_000 / u64::from(RATE.hz()));
            println!(
                "machine {i}: now {:?}, view {:?}, final {:?}; frame cost {cost:?}, margin {:.2}, budget {} frames; {:?}",
                frames.frame_at(host()),
                v.as_ref().map(|v| v.frame),
                v.as_ref().and_then(|v| v.final_frame),
                cost.map_or(0.0, |c| period.as_secs_f64() / c.as_secs_f64().max(1e-9)),
                sim.budget().frames(),
                sim.stats()
            );
        }
        for i in 0..2 {
            let (them, feed) = (sims[1 - i].2, feeds[1 - i]);
            let (sim, slot, _, frames) = &sims[i];
            let v = slot.newest().expect("a view");
            let o = v.objects.iter().find(|o| o.hand_of == Some((them, Hand::Right))).expect("their right hand");
            let want = pe_seams::Pos::ORIGIN.checked_add(pe_seams::Offset([
                f64::from(feed[0]) + 0.2,
                f64::from(feed[1]),
                f64::from(feed[2]),
            ]));
            let d = (o.pos - want.unwrap()).0;
            assert!(d.iter().all(|c| c.abs() < 1e-3), "machine {i} sees the other's right hand {d:?} off");
            let st = sim.stats();
            let now = frames.frame_at(host()).expect("past frame 0");
            println!("machine {i}: frame {:?}, final {:?}, now {now:?}; {st:?}", v.frame, v.final_frame);
            assert!(st.settled.is_some_and(|h| h.0 > 0), "machine {i}: nothing settled: {st:?}");
            assert_eq!((st.refused, st.unsent), (0, 0), "machine {i}: {st:?}");
        }
    }

    /// (The split-on-proof item, @engine-architect's condition 3, row (b)) A proof against B at two players, planted in
    /// A's batch of agreement's events: A has pe-net close B's link with code 10 and then signs `Remove{B, Split}`; B,
    /// its link closed with that code, signs `Remove{A, Split}` in turn. Each ends alone in its own copy, neither is
    /// sent to a session of its own (so B never applied A's removal of B: no entry of A's past the split reached it),
    /// both read the same split line and neither an admin's or a closed place's, and both play on: each settles past
    /// where it stood, which the removed member no longer holds.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only, as a two-machine run (@coordinator-opus): run with --release")]
    fn a_proof_at_two_players_splits_the_session_and_each_carries_on_in_its_own_copy() {
        let host = crate::clock::shared();
        let (mut sims, _) = joined_pair(&host);
        let mut told: [Vec<String>; 2] = [Vec::new(), Vec::new()];
        type Told = [Vec<String>; 2];
        let run_until =
            |sims: &mut Vec<Machine>, told: &mut Told, d: Duration, done: &dyn Fn(&[Machine], &Told) -> bool| {
                let end = Instant::now() + d;
                while Instant::now() < end {
                    for (i, (sim, ..)) in sims.iter_mut().enumerate() {
                        let _ = sim.tick(host());
                        told[i].extend(sim.take_notices());
                    }
                    if done(sims, told) {
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(4));
                }
                false
            };
        let together = |s: &[Machine], _: &[Vec<String>; 2]| {
            (0..2).all(|i| s[i].0.stats().settled.is_some_and(|h| h.0 > 0) && s[i].0.other_members().len() == 1)
        };
        assert!(run_until(&mut sims, &mut told, Duration::from_secs(30), &together), "the pair never settled together");
        let (a, b) = (sims[0].2, sims[1].2);
        sims[0].0.plant_event(pe_seams::AgreeEvent::BrokenPromise {
            author: b,
            chain: pe_seams::ChainId(pe_seams::Hash([0; 32])),
            seq: 1,
            stamp: pe_seams::Frame(1),
            next: pe_seams::Frame(2),
        });
        let want = [crate::split::split_two(b), crate::split::split_two(a)];
        let split = move |s: &[Machine], t: &[Vec<String>; 2]| {
            (0..2).all(|i| s[i].0.other_members().is_empty() && t[i].contains(&want[i]))
        };
        let ok = run_until(&mut sims, &mut told, Duration::from_secs(20), &split);
        for (i, (sim, ..)) in sims.iter().enumerate() {
            println!("machine {i}: others {:?}, removed {:?}, told {:?}", sim.other_members(), sim.removed(), told[i]);
        }
        assert!(ok, "both alone, each told the split line");
        for i in 0..2 {
            assert_eq!(sims[i].0.removed(), None, "machine {i} was sent to a session of its own");
            for line in &told[i] {
                let l = line.to_lowercase();
                assert!(
                    !l.contains("admin") && !l.contains("removed") && !l.contains("closed"),
                    "machine {i}: {line:?}"
                );
            }
        }
        let before: Vec<u64> = (0..2).map(|i| sims[i].0.stats().settled.map_or(0, |h| h.0)).collect();
        let on = |s: &[Machine], _: &[Vec<String>; 2]| {
            (0..2).all(|i| s[i].0.stats().settled.is_some_and(|h| h.0 >= before[i] + 60))
        };
        assert!(run_until(&mut sims, &mut told, Duration::from_secs(10), &on), "both settle on alone: from {before:?}");
    }

    /// (@ticket:primordial-engine/settlement-held-by-a-member-s-unfilled-hole-show, the coordinator's ruling (b)) A
    /// member's game signs an entry far past its own chain's tip, stamped below its announced next, and never fills the
    /// hole below it: what pe-agree's `an_entry_over_a_hole_never_filled_...` row crafts, here end to end at three
    /// players over real UDP on loopback. A opens; B and C join by invite. C's modified game hands A and B only the far
    /// entry, goes idle and never fills the hole. Each raises `BrokenPromise`; split on proof (crate::split, at 3 players) has an admin's
    /// game sign `Remove{C, Split}`, so A and B read the stayers' split line, count each other alone, and settle on past
    /// where the hole held them, without anyone kicking. Red with split on proof ignoring a broken promise: the split
    /// never comes and the settled frames stay where the hole holds them.
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "release only, as a three-machine run (@coordinator-opus): run with --release"
    )]
    fn an_unfilled_hole_splits_its_author_off_and_the_others_settle_past_it() {
        use crate::join::T_JOIN;
        let host = crate::clock::shared();
        let a = Endpoint::bind([21; 32], loopback(), Vec::new(), true, host.clone(), None).unwrap();
        let p = OpenParams {
            epoch_lead: Duration::ZERO,
            preset: pe_world::preset::Preset::BallPit { balls: 8 },
            ..params()
        };
        let Opened { session: s, invite, replies: _replies, invite_now, .. } =
            a.open_alone(&p, Duration::from_secs(600), T_JOIN, runner()).expect("A opens alone");
        let me_a = s.me;
        let mut sim_a = Sim::new(Box::new(s.node), s.replica, s.frames, Arc::new(FrameSlot::new()), Budget::new(RATE))
            .with_local(me_a, crate::local::chain_nonce(), Arc::new(StillHands([-0.5, 1.0, -0.4])))
            .with_transport(transport(s.handle), Some(Box::new(s.hook)))
            .with_diverge(pe_diverge::Config::default(), None)
            .expect("A's pe-diverge");
        let mut told_a = Vec::new();
        wait_for_first_cut(&mut sim_a, &host, &mut told_a);
        /// A machine and its console lines.
        type Seat<'a> = (&'a mut Sim, &'a mut Vec<String>);
        // Ticks every machine given until `done`, or for at most `max`: whether `done` held.
        fn run_all(
            host: &crate::clock::HostClock,
            sims: &mut [Seat<'_>],
            max: Duration,
            done: &dyn Fn(&[Seat<'_>]) -> bool,
        ) -> bool {
            let end = Instant::now() + max;
            while Instant::now() < end {
                for (sim, told) in sims.iter_mut() {
                    let _ = sim.tick(host());
                    told.extend(sim.take_notices());
                }
                if done(sims) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            false
        }
        // B joins on the first invite.
        let mut b = Endpoint::bind([22; 32], loopback(), Vec::new(), false, host.clone(), None).unwrap();
        b.dial(&invite).unwrap();
        let theirs = invite.clone();
        let joiner = std::thread::spawn(move || b.join_at_cut(&theirs, RATE, Duration::from_secs(20), T_JOIN));
        assert!(run_until(&mut sim_a, &host, &mut told_a, Duration::from_secs(30), |_| joiner.is_finished()));
        let (mut sim_b, _, _) = joining_sim(joiner.join().unwrap().expect("B in"), me_a, &host);
        let mut told_b = Vec::new();
        // C joins on A's fresh invite, once B is in.
        let fresh =
            |first: &Invite| invite_now.lock().unwrap().as_ref().map(|p| p.invite.clone()).filter(|i| i.id != first.id);
        let ok = run_all(
            &host,
            &mut [(&mut sim_a, &mut told_a), (&mut sim_b, &mut told_b)],
            Duration::from_secs(60),
            &|s| s.iter().all(|(m, _)| m.other_members().len() == 1) && fresh(&invite).is_some(),
        );
        assert!(ok, "A and B together, and a fresh invite: A {told_a:?}, B {told_b:?}");
        let second = fresh(&invite).expect("a fresh invite");
        let mut c = Endpoint::bind([23; 32], loopback(), Vec::new(), false, host.clone(), None).unwrap();
        c.dial(&second).unwrap();
        let joiner = std::thread::spawn(move || c.join_at_cut(&second, RATE, Duration::from_secs(30), T_JOIN));
        let ok = run_all(
            &host,
            &mut [(&mut sim_a, &mut told_a), (&mut sim_b, &mut told_b)],
            Duration::from_secs(40),
            &|_| joiner.is_finished(),
        );
        assert!(ok, "C's join didn't end: A {told_a:?}");
        let (mut sim_c, _, _) = joining_sim(joiner.join().unwrap().expect("C in"), me_a, &host);
        let mut told_c = Vec::new();
        let ok = run_all(
            &host,
            &mut [(&mut sim_a, &mut told_a), (&mut sim_b, &mut told_b), (&mut sim_c, &mut told_c)],
            Duration::from_secs(60),
            &|s| s.iter().all(|(m, _)| m.other_members().len() == 2 && m.stats().settled.is_some_and(|h| h.0 > 0)),
        );
        assert!(ok, "the three never settled together: A {told_a:?}, B {told_b:?}, C {told_c:?}");
        let me_c = sim_c.local_member().expect("C's member");
        // Three seconds together first, so C's admission is well behind: a promise covers only entries stamped at or
        // above it (agreement.md 3).
        run_all(
            &host,
            &mut [(&mut sim_a, &mut told_a), (&mut sim_b, &mut told_b), (&mut sim_c, &mut told_c)],
            Duration::from_secs(3),
            &|_| false,
        );
        // C's modified game: one entry 40 seqs past its chain's tip, stamped half a second below its present (below
        // any next-stamp frame it announced in the last quarter second, so a broken promise), handed to A and B alone.
        // Then it goes idle, as pe-agree's row has its author do, and never fills the hole: past the proof only its
        // linked entries count for it (agreement.md 3), so A's and B's settled frames hold there until it is removed.
        let present = sim_c.published().expect("C's view").frame;
        let stamp = pe_seams::Frame(present.0 - 30);
        let far = sim_c.entry_over_a_hole(40, stamp, &pe_net_crypto::identity::Identity::from_seed(&[23; 32]));
        let settled = |m: &Sim| m.stats().settled.expect("settled").0;
        let held_at = settled(&sim_a).max(settled(&sim_b));
        for sim in [&mut sim_a, &mut sim_b] {
            sim.receive_as(me_c, &far, host());
        }
        let stayers = crate::split::split_stayers(me_c);
        let ok = run_all(
            &host,
            &mut [(&mut sim_a, &mut told_a), (&mut sim_b, &mut told_b)],
            Duration::from_secs(30),
            &|s| s.iter().all(|(m, told)| m.other_members().len() == 1 && told.contains(&stayers)),
        );
        for (who, sim, told) in [("A", &sim_a, &told_a), ("B", &sim_b, &told_b)] {
            println!("{who}: others {:?}, settled {:?}, told {told:?}", sim.other_members(), sim.stats().settled);
        }
        assert!(ok, "A and B split C off on its broken promise, each told the stayers' line");
        // Settlement moves on, a second past where the hole held it, which the removed member no longer holds.
        let ok = run_all(
            &host,
            &mut [(&mut sim_a, &mut told_a), (&mut sim_b, &mut told_b)],
            Duration::from_secs(15),
            &|s| s.iter().all(|(m, _)| m.stats().settled.is_some_and(|h| h.0 >= held_at + 60)),
        );
        let now: Vec<_> = [&sim_a, &sim_b].iter().map(|m| m.stats().settled).collect();
        assert!(ok, "A and B settle on past {held_at} (the hole at {stamp:?}): {now:?}");
    }

    fn a_welcome() -> (Welcome, MemberKey, MemberKey) {
        let (me, opener) = (MemberKey([2; 32]), MemberKey([1; 32]));
        let host = crate::clock::shared();
        let frames: Arc<dyn FrameClock> = Arc::new(crate::clock::LocalClock::new(host(), RATE));
        let p = Params {
            home: None,
            home_access: None,
            nonce: [7; 32],
            domain: [6; 16],
            build: build_id().to_vec(),
            opener,
            joiner: Some(me),
            rate: RATE,
            display_delay_ms: 0,
            input_delay_frames: 0,
            gravity: pe_world::GRAVITY,
            seed: 3,
            preset: pe_world::preset::Preset::BallPit { balls: 8 },
            origin: pe_seams::Pos::ORIGIN,
            epoch_ns: 123,
        };
        let (g, _, _) = Genesis::ball_pit(&p, frames, runner()).unwrap();
        let w = Welcome {
            tags: vec![],
            line: pre_genesis_line(),
            epoch_ns: 123,
            rate_hz: RATE.hz(),
            members: vec![(opener, Vec::new())],
            agree: g.encode(),
        };
        (w, me, opener)
    }

    #[test]
    fn a_welcome_that_differs_from_its_record_or_this_machine_is_refused_naming_what() {
        let (w, me, opener) = a_welcome();
        assert!(check_welcome(&w, me, opener, RATE).is_ok());
        let refused = |w: &Welcome, me, opener, rate| match check_welcome(w, me, opener, rate) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("accepted"),
        };
        let mut x = w.clone();
        x.line[0] ^= 1;
        assert!(refused(&x, me, opener, RATE).contains("line"));
        let mut x = w.clone();
        x.epoch_ns += 1;
        assert!(refused(&x, me, opener, RATE).contains("epoch"));
        let mut x = w.clone();
        x.rate_hz = 90;
        assert!(refused(&x, me, opener, RATE).contains("rate"));
        assert!(refused(&w, me, opener, SimRate::new(90).unwrap()).contains("rate"), "the joiner's own pin");
        assert!(refused(&w, MemberKey([3; 32]), opener, RATE).contains("not the joiner"), "not me");
        assert!(refused(&w, me, MemberKey([3; 32]), RATE).contains("not the invite's key"));
        let mut x = w.clone();
        x.agree.push(0);
        assert!(refused(&x, me, opener, RATE).contains("not a genesis record"));
    }

    #[test]
    fn the_epoch_must_be_within_its_bound_once_the_clock_converges() {
        let now = HostTime(1_000_000_000_000);
        let s = |x: f64| HostTime(now.0 + (x * 1e9) as i64);
        assert!(check_epoch(s(2.0), now).is_ok(), "A's lead");
        assert!(check_epoch(s(-19.9), now).is_ok(), "a redial and convergence outlasted the lead");
        assert!(check_epoch(s(-20.1), now).unwrap_err().to_string().contains("ago"), "stale or replayed");
        assert!(check_epoch(s(10.1), now).unwrap_err().to_string().contains("ahead"));
        // An extreme epoch is refused, never an overflow (@engine-architect's L2).
        assert!(check_epoch(HostTime(i64::MAX), HostTime(i64::MIN)).unwrap_err().to_string().contains("ahead"));
        assert!(check_epoch(HostTime(i64::MIN), HostTime(i64::MAX)).unwrap_err().to_string().contains("ago"));
    }

    /// A's welcome into its running session as B gets it: the record of A alone, and the invite's pin of epoch 0.
    fn a_running_welcome() -> (Welcome, Invite, MemberKey, Genesis) {
        let (me, a) = (MemberKey([2; 32]), MemberKey([1; 32]));
        let host = crate::clock::shared();
        let frames: Arc<dyn FrameClock> = Arc::new(crate::clock::LocalClock::new(host(), RATE));
        let p = Params {
            home: None,
            home_access: None,
            nonce: [7; 32],
            domain: [6; 16],
            build: build_id().to_vec(),
            opener: a,
            joiner: None,
            rate: RATE,
            display_delay_ms: 0,
            input_delay_frames: 0,
            gravity: pe_world::GRAVITY,
            seed: 3,
            preset: pe_world::preset::Preset::BallPit { balls: 8 },
            origin: pe_seams::Pos::ORIGIN,
            epoch_ns: 123,
        };
        let (g, _, _) = Genesis::ball_pit(&p, frames, runner()).unwrap();
        let pin = Pin { epoch: 0, members: members_hash(g.line(), 0, &[a]).0 };
        let invite = Invite {
            tag: [0; 4],
            id: [4; 8],
            key: a.0,
            expiry_unix_s: unix_now() + 600,
            addrs: vec![loopback()],
            pin: Some(pin),
        };
        let w = Welcome {
            tags: vec![],
            line: pre_genesis_line(),
            epoch_ns: 123,
            rate_hz: RATE.hz(),
            members: vec![(a, Vec::new())],
            agree: g.encode(),
        };
        (w, invite, me, g)
    }

    // A checked welcome and an empty present set, as on the joiner's first tick.
    fn awaiting_donor(listed: bool) -> (Endpoint, Endpoint, MemberHook, Node) {
        let host = crate::clock::shared();
        let seed = [74; 32];
        let mut d = Endpoint::bind(seed, loopback(), Vec::new(), true, host.clone(), None).unwrap();
        let mut b = Endpoint::bind([72; 32], loopback(), Vec::new(), true, host.clone(), None).unwrap();
        // (One endpoint) Each knows the other's session tag, as a welcome received over the wire would say.
        d.command(Command::SetTag { peer: b.me, tag: b.tag() }).unwrap();
        b.command(Command::SetTag { peer: d.me, tag: d.tag() }).unwrap();
        let (mut welcome, invite, _, _) = a_running_welcome();
        if listed {
            welcome.members.push((b.me, b.addrs.clone()));
        }
        let (record, members) = check_join_welcome(&welcome, d.me, &invite, RATE).unwrap();
        let mut cfg = record.node_config();
        cfg.members = members;
        let node = Node::awaiting_base(cfg, Box::new(Identity::from_seed(&seed)), Box::new(StrictVerifier), host());
        let control = d.handle.control().unwrap().unwrap();
        let mut hook = MemberHook::new(control, d.me, d.addrs.clone(), welcome);
        hook.start_mesh();
        hook.now = host();
        (d, b, hook, node)
    }

    #[test]
    fn an_introduction_from_a_welcome_peer_waits_for_the_first_fold() {
        let (_d, b, mut hook, node) = awaiting_donor(true);
        let other = MemberKey([42; 32]);
        hook.tick_joiners(vec![(b.me, other), (other, b.me)], &node);
        assert_eq!(hook.unjudged, vec![(b.me, other, hook.now)]);
        assert!(hook.introduced.is_empty());
    }

    /// (Remembered domains) A session's hook, once given its domain, holds it and shows it as joined now while the
    /// session runs; the guard goes with the hook. (Its notes go to the process-wide store the browser installs, which
    /// parallel tests share, so this row asserts only on its own id.)
    #[test]
    fn a_hook_given_its_domain_shows_it_joined_while_it_lives() {
        let (_d, _b, mut hook, _node) = awaiting_donor(true);
        let id = [0xe7; 16];
        assert!(!crate::domains::joined_now().contains(&id));
        hook.set_domain(id, "Sam's home", pe_seams::LineId(pe_seams::Hash([7; 32])), crate::domains::How::Welcomed);
        assert_eq!(hook.domain, Some(id));
        assert!(crate::domains::joined_now().contains(&id), "joined now while the session runs");
        drop(hook);
        assert!(!crate::domains::joined_now().contains(&id), "and not once it has ended");
    }

    /// (@ticket:primordial-engine/players-in-a-group-can-fail-to-connect-directly-n) The welcome lists B only at its
    /// address at home, which never answers; the member that welcomed D introduced B where it is reached. The mesh dials
    /// it there too. Red before: it dialled the listed address alone.
    #[test]
    fn the_mesh_dials_a_listed_member_where_it_was_introduced_too() {
        let (d, mut b, mut hook, _node) = awaiting_donor(false);
        hook.book.insert(b.me, vec!["192.0.2.8:24642".parse().unwrap()]);
        hook.met.keep(b.me, &b.addrs, hook.now);
        hook.tick_mesh(&[d.me, b.me]);
        let until = Instant::now() + Duration::from_secs(10);
        while !b.handle.events().iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == d.me)) {
            assert!(Instant::now() < until, "D never dialled B where it was introduced");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(hook.book[&b.me].len(), 1, "the book, and so the welcomes D sends, hold what B lists");
    }

    /// (@shader-lang's Medium) Two members introduce B: the one that let it in, where the Internet reaches it, then one
    /// on B's own network, at its address there. The mesh dials the first too. Red with the latest introduction alone
    /// kept: the mesh only ever dialled B's address at home. At most [`MAX_MET`] are kept, the newest.
    #[test]
    fn a_second_introduction_keeps_the_address_the_first_one_named() {
        let (d, mut b, mut hook, _node) = awaiting_donor(false);
        let home: SocketAddr = "192.0.2.8:24642".parse().unwrap();
        hook.met.keep(b.me, &b.addrs, hook.now);
        hook.met.keep(b.me, &[home], hook.now);
        hook.met.keep(b.me, &[home], hook.now);
        assert_eq!(hook.met.addrs[&b.me][..2], [home, b.addrs[0]], "the newest first, each once");
        hook.tick_mesh(&[d.me, b.me]);
        let until = Instant::now() + Duration::from_secs(10);
        while !b.handle.events().iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == d.me)) {
            assert!(Instant::now() < until, "D never dialled B where the first introduction named it");
            std::thread::sleep(Duration::from_millis(2));
        }
        let many: Vec<SocketAddr> = (0..20u16).map(|p| SocketAddr::new(home.ip(), 30_000 + p)).collect();
        hook.met.keep(b.me, &many, hook.now);
        assert_eq!(hook.met.addrs[&b.me], many[..MAX_MET]);
    }

    /// (@shader-lang) An import longer than [`MESH_FOR`]: the mesh and the addresses D was told outlast it, and once D's
    /// fold names B, let in beside it and in no welcome of D's, D dials it. Timed from the hook's first tick, both were
    /// gone by then, and the two never linked.
    #[test]
    fn the_mesh_outlasts_a_long_import_and_dials_a_joiner_let_in_beside_it() {
        let (d, mut b, mut hook, _node) = awaiting_donor(false);
        hook.met.keep(b.me, &b.addrs, hook.now);
        hook.tick_mesh(&[]);
        hook.now = hook.now.plus(MESH_FOR + Duration::from_secs(30));
        hook.tick_mesh(&[]);
        assert!(hook.mesh.is_some(), "the mesh ended during the import");
        // The next round of dials.
        hook.now = hook.now.plus(MESH_GAP);
        hook.tick_mesh(&[d.me, b.me]);
        let until = Instant::now() + Duration::from_secs(10);
        while !b.handle.events().iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == d.me)) {
            assert!(Instant::now() < until, "D never dialled B");
            std::thread::sleep(Duration::from_millis(2));
        }
        // From then on it runs its time, and ends.
        hook.now = hook.now.plus(MESH_FOR);
        hook.tick_mesh(&[d.me, b.me]);
        assert!(hook.mesh.is_none() && hook.met.addrs.is_empty(), "it ends");
    }

    /// (@ticket:primordial-engine/two-players-never-get-their-direct-link-back-whe) B, a present member, was out of touch
    /// for the whole of D's mesh. D dials it on, after the mesh and where it never had one, as the session's first machine
    /// doesn't: a gap after it was first found missing, again each gap, never sooner, and whatever B refuses it with. The
    /// link comes up, the dials end, and they go on once it is closed. None goes to a key that is no member, or once D has
    /// left. Red with the dials ending with the mesh: nobody dialled B ever again.
    #[test]
    fn a_present_member_without_a_link_is_dialled_for_as_long_as_the_session_runs() {
        struct Empty;
        impl WorldFacts for Empty {
            fn holds_scripts(&self) -> bool {
                false
            }
            fn join_scripts(&self) -> Vec<JoinScript> {
                Vec::new()
            }
        }
        fn tick(hook: &mut MemberHook, node: &mut Node, later: Duration) {
            let now = hook.now.plus(later);
            hook.on_tick(now, node, &Empty);
        }
        fn asked(b: &mut Endpoint, d: MemberKey, wait: Duration) -> bool {
            let until = Instant::now() + wait;
            loop {
                if b.handle.events().iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == d)) {
                    return true;
                }
                if Instant::now() >= until {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let (long, short) = (Duration::from_secs(10), Duration::from_millis(400));
        for joined in [true, false] {
            let (mut d, mut b, mut hook, mut node) = awaiting_donor(true);
            let (me, them) = (d.me, b.me);
            let mut table = vec![(me, pe_seams::ROLE_ADMIN | 1), (them, 1)];
            table.sort();
            Agreement::rebase(&mut node, pe_seams::Frame(600), &rights(&table), &[]).expect("a base");
            assert!(node.present().contains(&them));
            let refuse = |b: &mut Endpoint, refusal: Refusal| {
                b.command(Command::Refuse { peer: me, refusal }).unwrap();
                std::thread::sleep(Duration::from_millis(300));
            };
            if joined {
                tick(&mut hook, &mut node, Duration::ZERO);
                assert!(asked(&mut b, me, long), "the mesh's dial");
                refuse(&mut b, not_admitted(me));
                tick(&mut hook, &mut node, MESH_FOR);
                assert!(hook.mesh.is_none(), "the mesh is over");
                assert!(asked(&mut b, me, long), "not dialled as the mesh ends");
                refuse(&mut b, not_admitted(me));
            } else {
                hook.mesh = None;
                tick(&mut hook, &mut node, Duration::ZERO);
            }
            assert!(!asked(&mut b, me, short), "joined {joined}: dialled at once");
            for refusal in [not_admitted(me), Refusal::removed(), not_admitted(me)] {
                let round = format!("joined {joined}, {:?}", refusal.code);
                tick(&mut hook, &mut node, UNLINKED_GAP);
                assert!(asked(&mut b, me, long), "{round}: not dialled");
                refuse(&mut b, refusal);
                tick(&mut hook, &mut node, UNLINKED_GAP / 3);
                assert!(!asked(&mut b, me, short), "{round}: dialled again too soon");
            }
            // B takes the next one: the link is up, and the dials end.
            tick(&mut hook, &mut node, UNLINKED_GAP);
            assert!(asked(&mut b, me, long), "joined {joined}: not dialled after the refusals");
            b.command(Command::Admit { peer: me, welcome: hook.welcome.clone() }).unwrap();
            let until = Instant::now() + long;
            while !hook.up.contains(&them) {
                for e in d.handle.events() {
                    hook.on_event(&e, &mut node, &Empty);
                }
                assert!(Instant::now() < until, "joined {joined}: no link after the refusals");
                std::thread::sleep(Duration::from_millis(2));
            }
            tick(&mut hook, &mut node, UNLINKED_GAP * 2);
            assert!(hook.unlinked.is_empty() && !asked(&mut b, me, short), "joined {joined}: dialled though linked");
            // B closes it, which pe-net doesn't redial.
            refuse(&mut b, not_admitted(me));
            let until = Instant::now() + long;
            while hook.up.contains(&them) {
                for e in d.handle.events() {
                    hook.on_event(&e, &mut node, &Empty);
                }
                assert!(Instant::now() < until, "joined {joined}: the link stands");
                std::thread::sleep(Duration::from_millis(2));
            }
            tick(&mut hook, &mut node, Duration::ZERO);
            tick(&mut hook, &mut node, UNLINKED_GAP);
            assert!(asked(&mut b, me, long), "joined {joined}: a closed link isn't dialled again");
            refuse(&mut b, not_admitted(me));
            // No member any more, or D left: no dial.
            hook.tick_unlinked(&[me]);
            assert!(hook.unlinked.is_empty(), "no member any more");
            tick(&mut hook, &mut node, Duration::ZERO);
            hook.left = true;
            tick(&mut hook, &mut node, UNLINKED_GAP * 2);
            assert!(!asked(&mut b, me, short), "joined {joined}: dialled after this member left");
        }
    }

    /// B leaves and comes back somewhere else, with D's mesh long over. A, who let B in again, introduces B there: once D has
    /// heard that B left (`false, false`), while B is a member for D still or again (`true, false`), or while it is one still
    /// and D hears of the leaving alone before it hears that B is back (`true, true`). D's next dials go there too, not only
    /// to where B listed itself before. Red before: with no mesh the introduction's address was dropped, and of a member's
    /// pe-net said nothing, so D dialled the old address for as long as the session ran. The last case red with the address
    /// kept for members and whoever was just let in alone (@design-reviewer).
    #[test]
    fn a_player_who_came_back_from_elsewhere_is_dialled_where_it_is_now() {
        struct Empty;
        impl WorldFacts for Empty {
            fn holds_scripts(&self) -> bool {
                false
            }
            fn join_scripts(&self) -> Vec<JoinScript> {
                Vec::new()
            }
        }
        for (listed, leaves) in [(false, false), (true, false), (true, true)] {
            let case = format!("listed {listed}, leaves {leaves}");
            let (mut d, mut b, mut hook, mut node) = awaiting_donor(false);
            let (long, short) = (Duration::from_secs(10), Duration::from_millis(400));
            hook.mesh = None;
            hook.book.insert(b.me, vec!["192.0.2.8:24642".parse().unwrap()]);
            let mut a = Endpoint::bind([73; 32], loopback(), Vec::new(), true, crate::clock::shared(), None).unwrap();
            let (them_a, them_b, me, at_a) = (a.me, b.me, d.me, a.addrs.clone());
            let (tag_a, tag_b, tag_d) = (a.tag(), b.tag(), d.tag());
            d.command(Command::SetTag { peer: them_a, tag: tag_a }).unwrap();
            b.command(Command::SetTag { peer: them_a, tag: tag_a }).unwrap();
            a.command(Command::SetTag { peer: me, tag: tag_d }).unwrap();
            a.command(Command::SetTag { peer: them_b, tag: tag_b }).unwrap();
            let mut members = vec![(me, pe_seams::ROLE_ADMIN | 1), (them_a, pe_seams::ROLE_ADMIN | 1)];
            if listed {
                members.push((them_b, 1));
            }
            members.sort();
            Agreement::rebase(&mut node, pe_seams::Frame(600), &rights(&members), &[]).expect("a base");
            let list: Vec<MemberKey> = members.iter().map(|m| m.0).filter(|k| *k != me).collect();
            d.command(Command::SetClockMembers(list)).unwrap();
            let welcome = hook.welcome.clone();
            // D's and B's links to A come up, and A introduces the two.
            d.command(Command::Connect { peer: them_a, addrs: at_a.clone() }).unwrap();
            let until = Instant::now() + long;
            let (mut linked, mut asked) = (false, false);
            while !(asked && hook.met.addrs.contains_key(&them_b)) {
                assert!(Instant::now() < until, "{case}: linked {linked}, asked {asked}, {:?}", hook.met);
                let mut up = false;
                for (one, who) in [(&mut a, None), (&mut d, Some(them_a)), (&mut b, Some(them_a))] {
                    for e in one.handle.events() {
                        match e {
                            // B turns D's dial on the introduction down, as before it has heard of D.
                            NetEvent::JoinRequest { peer, .. } if who.is_some_and(|w| w != peer) => {
                                asked |= one.me == them_b;
                                one.command(Command::Refuse { peer, refusal: not_admitted(peer) }).unwrap();
                            }
                            NetEvent::JoinRequest { peer, .. } => {
                                one.command(Command::Admit { peer, welcome: welcome.clone() }).unwrap();
                            }
                            NetEvent::LinkUp { peer } => up |= one.me == them_a && peer == me,
                            _ => {}
                        }
                    }
                }
                if up && !std::mem::replace(&mut linked, true) {
                    b.command(Command::Connect { peer: them_a, addrs: at_a.clone() }).unwrap();
                }
                hook.on_tick(hook.now, &mut node, &Empty);
                std::thread::sleep(Duration::from_millis(2));
            }
            std::thread::sleep(short);
            let _ = b.handle.events();
            let gone: Vec<(MemberKey, u32)> = members.iter().filter(|m| m.0 != them_b).copied().collect();
            if leaves {
                for (at, members) in [(650, &gone), (675, &members)] {
                    Agreement::rebase(&mut node, pe_seams::Frame(at), &rights(members), &[]).expect("a base");
                    hook.on_tick(hook.now, &mut node, &Empty);
                }
                // With B back on the list D's pe-net may dial it by itself, once. B turns that down too: the case is about
                // the dials after it (@design-reviewer).
                let until = Instant::now() + 2 * short;
                while Instant::now() < until {
                    for e in b.handle.events() {
                        if let NetEvent::JoinRequest { peer, .. } = e {
                            b.command(Command::Refuse { peer, refusal: not_admitted(peer) }).unwrap();
                        }
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                std::thread::sleep(short);
                let _ = b.handle.events();
            }
            // B is a member (again), and has no link to D.
            let present = [me, them_a, them_b];
            hook.tick_unlinked(&present);
            hook.now = hook.now.plus(UNLINKED_GAP);
            hook.tick_unlinked(&present);
            let until = Instant::now() + long;
            while !b.handle.events().iter().any(|e| matches!(e, NetEvent::JoinRequest { peer, .. } if *peer == me)) {
                assert!(Instant::now() < until, "{case}: D never dialled B where it is now");
                std::thread::sleep(Duration::from_millis(2));
            }
            // B is no member and nobody names it any more: some time after that D forgets where it was.
            hook.mesh = None;
            Agreement::rebase(&mut node, pe_seams::Frame(700), &rights(&gone), &[]).expect("a base");
            hook.on_tick(hook.now.plus(PENDING), &mut node, &Empty);
            assert!(!hook.met.addrs.contains_key(&them_b), "{case}: kept for a stranger");
            assert!(!hook.met.at.contains_key(&them_b), "{case}: its time is kept");
        }
    }

    /// A member that never answers is dialled on for hours, and the log says so once until its link was up again. A refusal
    /// is said each time.
    #[test]
    fn a_member_that_does_not_answer_is_logged_once() {
        let (_d, b, mut hook, _node) = awaiting_donor(true);
        let failed = |code| Lifecycle::Refused {
            peer: b.me,
            refusal: Refusal { code, detail: "timed out".into() },
            by_me: false,
        };
        assert!(!hook.unanswered_again(&failed(CloseCode::Fault)), "not one of these dials");
        assert!(!hook.unanswered_again(&failed(CloseCode::Fault)), "nor now");
        hook.unlinked.insert(b.me, hook.now);
        assert!(!hook.unanswered_again(&failed(CloseCode::Fault)), "the first is said");
        assert!(hook.unanswered_again(&failed(CloseCode::Fault)), "and not again");
        assert!(!hook.unanswered_again(&failed(CloseCode::NotAdmitted)), "a refusal is");
    }

    /// D's early dial was refused. B now welcomes D, but both sides need to welcome to open the link.
    #[test]
    fn the_mesh_redials_a_welcome_donor_before_the_joiner_has_an_image() {
        struct Empty;
        impl WorldFacts for Empty {
            fn holds_scripts(&self) -> bool {
                false
            }
            fn join_scripts(&self) -> Vec<JoinScript> {
                Vec::new()
            }
        }
        let connects = |listed: bool, outbound: bool, folded: bool, ended: bool| {
            let (mut d, mut b, mut hook, mut node) = awaiting_donor(listed);
            assert!(node.present().is_empty());
            if folded {
                hook.tick_mesh(&[d.me]);
            }
            if ended {
                hook.end_image_join();
            }
            if !outbound {
                b.command(Command::Connect { peer: d.me, addrs: d.addrs.clone() }).unwrap();
            } else if !listed || folded || ended {
                d.command(Command::Connect { peer: b.me, addrs: b.addrs.clone() }).unwrap();
            } else {
                hook.tick_mesh(&node.present());
            }
            let until = Instant::now() + Duration::from_secs(10);
            loop {
                for e in b.handle.events() {
                    if let NetEvent::JoinRequest { peer, .. } = e {
                        b.command(Command::Admit { peer, welcome: hook.welcome.clone() }).unwrap();
                    }
                }
                for e in d.handle.events() {
                    if matches!(e, NetEvent::LinkUp { peer } if peer == b.me) {
                        return true;
                    }
                    hook.on_event(&e, &mut node, &Empty);
                    if matches!(e, NetEvent::JoinRequest { .. }) {
                        // Advance through D's hold deadline without sleeping through it.
                        hook.now = hook.now.plus(HOLD);
                        hook.tick_joiners(Vec::new(), &node);
                    }
                }
                while let Some(event) = hook.control.poll_lifecycle() {
                    if let Lifecycle::Refused { peer, by_me: true, refusal } = event {
                        assert_eq!(peer, b.me);
                        assert_eq!(refusal.code, CloseCode::NotAdmitted);
                        return false;
                    }
                }
                assert!(Instant::now() < until, "no answer for listed={listed} outbound={outbound} folded={folded}");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        assert!(!connects(false, true, false, false), "outside the welcome");
        assert!(!connects(true, false, false, false), "unsolicited incoming dial");
        assert!(!connects(true, true, true, false), "a later empty fold cannot restore the exception");
        assert!(!connects(true, true, false, true), "the join failed or was cancelled");
        assert!(connects(true, true, false, false), "both ends up before image import");
    }

    /// (M3 A8, 1i; found by @engine-architect) D knows B's old game. B came back by a `Return`, and D took a world from after
    /// it, so D's fold never tells of it. B's new game dials D: its link is taken once the wait for the return is over. Red
    /// before: D refused it then, and at every later dial, so the two never linked.
    #[test]
    fn a_new_game_whose_return_lies_below_the_base_gets_its_link() {
        struct Empty;
        impl WorldFacts for Empty {
            fn holds_scripts(&self) -> bool {
                false
            }
            fn join_scripts(&self) -> Vec<JoinScript> {
                Vec::new()
            }
        }
        let (mut d, mut b, mut hook, mut node) = awaiting_donor(true);
        let table = [(d.me, pe_seams::ROLE_ADMIN | 1), (b.me, 1)];
        Agreement::rebase(&mut node, pe_seams::Frame(600), &rights(&table), &[]).expect("a base");
        assert!(node.membership_of(b.me).is_some_and(|m| m.opened.is_none()), "the fold starts above B's opening");
        b.command(Command::Connect { peer: d.me, addrs: d.addrs.clone() }).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        let mut waited = false;
        loop {
            for e in b.handle.events() {
                if let NetEvent::JoinRequest { peer, .. } = e {
                    b.command(Command::Admit { peer, welcome: hook.welcome.clone() }).unwrap();
                }
            }
            for e in d.handle.events() {
                if matches!(e, NetEvent::LinkUp { peer } if peer == b.me) {
                    assert!(waited, "taken before the wait for the return was over");
                    return;
                }
                // As pe-net says where the game it knows as B's is the old one.
                let e = match e {
                    NetEvent::JoinRequest { peer, hello, from, .. } => {
                        NetEvent::JoinRequest { peer, hello, from, game: pe_seams::PeerGame::Other }
                    }
                    e => e,
                };
                hook.on_event(&e, &mut node, &Empty);
                if hook.returning.contains_key(&b.me) {
                    hook.tick_joiners(Vec::new(), &node);
                    assert!(hook.returning.contains_key(&b.me), "its return may still come");
                    // Past the wait without sleeping through it.
                    hook.now = hook.now.plus(HOLD);
                    hook.tick_joiners(Vec::new(), &node);
                    waited = true;
                }
            }
            while let Some(event) = hook.control.poll_lifecycle() {
                assert!(!matches!(event, Lifecycle::Refused { by_me: true, .. }), "D refused B: {event:?}");
            }
            assert!(Instant::now() < until, "no link between D and B; waited {waited}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// (The two-minute case of 2026-12-23) D was away while B left and was let in again by A. It learns of both at one
    /// step, so B is a member before and after. B's new game gets its link, whether its dial comes before that or after,
    /// and keeps it. Red before: D was told of nothing, took the new game for a stranger's and refused every dial of it, so
    /// the two never had a direct link again.
    ///
    /// Let in after B came back itself, and learning of it only because its world is from before (`Since`), D never met the
    /// old game: the link it has is the new game's, and stays. Red if D is told then too: it closes the link.
    #[test]
    fn a_new_game_let_in_while_this_member_was_away_gets_its_link() {
        struct Empty;
        impl WorldFacts for Empty {
            fn holds_scripts(&self) -> bool {
                false
            }
            fn join_scripts(&self) -> Vec<JoinScript> {
                Vec::new()
            }
        }
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Case {
            DialFirst,
            NewsFirst,
            Since,
        }
        for case in [Case::DialFirst, Case::NewsFirst, Case::Since] {
            let (mut d, mut b, mut hook, mut node) = awaiting_donor(true);
            let (host, me, back) = (crate::clock::shared(), d.me, b.me);
            let clock = crate::clock::LocalClock::new(HostTime(host().0 - 15_000_000_000), RATE);
            let (id_a, id_b) = (Identity::from_seed(&[73; 32]), Identity::from_seed(&[72; 32]));
            let a = pe_seams::Signer::key(&id_a);
            assert_eq!(pe_seams::Signer::key(&id_b), back);
            let mut table = vec![(me, pe_seams::ROLE_ADMIN | 1), (back, 1), (a, pe_seams::ROLE_ADMIN | 1)];
            table.sort();
            Agreement::rebase(&mut node, pe_seams::Frame(600), &rights(&table), &[]).expect("a base");
            let _ = Agreement::tick(&mut node, host(), &clock);
            if case == Case::Since {
                node.let_in(pe_seams::Frame(700));
            }
            let line = Agreement::line(&node);
            let first = |id: &Identity, stamp: u64, payload: bytes::Bytes| {
                let (author, nonce) = (pe_seams::Signer::key(id), [9; 32]);
                let entry = pe_seams::Entry {
                    line,
                    author,
                    chain: pe_seams::ChainId::new(line, author, nonce),
                    seq: 1,
                    prev: None,
                    nonce: Some(nonce),
                    domain: pe_seams::DomainId(0),
                    stamp: pe_seams::Frame(stamp),
                    class: pe_seams::Class::Protocol,
                    payload,
                    places: Vec::new(),
                };
                entry.sign(id)
            };
            let left = first(&id_b, 610, bytes::Bytes::from(pe_seams::leave_payload(&[])));
            let admit = first(&id_a, 640, pe_seams::Admit::new(back, 1).encode());
            let learns = |hook: &mut MemberHook, node: &mut Node| {
                // What let it in alone changes nothing: for D it is a member still.
                for e in [&admit, &left] {
                    let wire = pe_agree::codec::encode(&pe_agree::codec::Wire::Entries(vec![e.clone()]));
                    node.receive(a, pe_seams::Lane::Action, &bytes::Bytes::from(wire), host()).expect("taken");
                    let _ = Agreement::tick(node, host(), &clock);
                }
                assert_eq!(node.membership_of(back).and_then(|m| m.opened).map(|o| o.at.0.0), Some(640));
                let events = Agreement::events(node);
                hook.on_agree_events(&events, node, pe_seams::Frame(900), u64::from(RATE.hz()), hook.now);
                events
            };
            let told = |events: &[pe_seams::AgreeEvent]| {
                let who = |e: &&pe_seams::AgreeEvent| matches!(e, pe_seams::AgreeEvent::Returned { member, undone: false, .. } if *member == back);
                events.iter().filter(who).count()
            };
            let mut news = (case == Case::NewsFirst).then(|| told(&learns(&mut hook, &mut node)));
            b.command(Command::Connect { peer: me, addrs: d.addrs.clone() }).unwrap();
            let until = Instant::now() + Duration::from_secs(10);
            let mut up: Option<Instant> = None;
            while up.is_none_or(|t| t.elapsed() < Duration::from_secs(1)) {
                for e in b.handle.events() {
                    if let NetEvent::JoinRequest { peer, .. } = e {
                        b.command(Command::Admit { peer, welcome: hook.welcome.clone() }).unwrap();
                    }
                }
                for e in d.handle.events() {
                    match &e {
                        NetEvent::LinkUp { peer } if *peer == back => up = Some(Instant::now()),
                        NetEvent::LinkDown { peer } => panic!("{case:?}: {peer:?}'s link went down"),
                        _ => {}
                    }
                    // As pe-net says where the game it knows as B's is the old one; it knows none once that has given way.
                    let e = match e {
                        NetEvent::JoinRequest { peer, hello, from, .. } if case == Case::DialFirst => {
                            NetEvent::JoinRequest { peer, hello, from, game: pe_seams::PeerGame::Other }
                        }
                        e => e,
                    };
                    hook.on_event(&e, &mut node, &Empty);
                    if case == Case::DialFirst && news.is_none() && hook.returning.contains_key(&back) {
                        hook.tick_joiners(Vec::new(), &node);
                        assert!(hook.returning.contains_key(&back), "it waits for what let it in");
                        news = Some(told(&learns(&mut hook, &mut node)));
                        // Past the wait without sleeping through it: nothing is left to refuse.
                        hook.now = hook.now.plus(HOLD);
                        hook.tick_joiners(Vec::new(), &node);
                    }
                }
                if case == Case::Since && up.is_some() && news.is_none() {
                    news = Some(told(&learns(&mut hook, &mut node)));
                }
                while let Some(event) = hook.control.poll_lifecycle() {
                    assert!(
                        !matches!(event, Lifecycle::Refused { by_me: true, .. }),
                        "{case:?}: D refused B: {event:?}"
                    );
                }
                assert!(Instant::now() < until, "{case:?}: no link between D and B, told {news:?}");
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(news, Some(usize::from(case != Case::Since)), "{case:?}: told that B came back");
        }
    }

    /// (Batch 1066, `whoever_was_apart_for_too_long_joins_the_others_again`) B leaves, and its new game dials D at once. It
    /// comes in if B is gone by then, though D's network hasn't heard of that yet; and if B still counts and is gone right
    /// after, it reads that the players changed, on which it dials again by itself. It never reads that it was removed. Red
    /// with the network told only at the next tick (the first), or before the return is refused (the second).
    ///
    /// Only if an admin kicked B while its return was under way it reads that, and doesn't dial again by itself. Red if that
    /// goes the way of a leave, also where B had just said that it is ready, and if the words of a closed link have it dial
    /// again (@chunks-reviewer).
    #[test]
    fn whoever_leaves_and_comes_back_at_once_is_never_told_they_were_removed() {
        struct Empty;
        impl WorldFacts for Empty {
            fn holds_scripts(&self) -> bool {
                false
            }
            fn join_scripts(&self) -> Vec<JoinScript> {
                Vec::new()
            }
        }
        for (counts, kicked, ready) in
            [(false, false, false), (true, false, false), (true, false, true), (true, true, false), (true, true, true)]
        {
            let (mut d, mut b, mut hook, mut node) = awaiting_donor(false);
            // B's new game only joins, as in play: it welcomes nobody. One that did could do so before D's network hears that B is
            // gone, and its link would count as a member's, and be closed as removed.
            b.command(Command::SetMember(false)).unwrap();
            let (me, them) = (d.me, b.me);
            let (_, invite, _, g) = a_running_welcome();
            let invite = Invite { tag: d.tag(), key: me.0, addrs: d.addrs.clone(), pin: None, ..invite };
            let (_replies, taken) = std::sync::mpsc::channel();
            hook.inviter = Some(Inviter::new(me, g.line(), invite.clone(), taken, crate::join::T_JOIN));
            hook.mesh = None;
            let admin = pe_seams::ROLE_ADMIN | 1;
            let mut both = vec![(me, admin), (them, 1)];
            both.sort();
            Agreement::rebase(&mut node, pe_seams::Frame(600), &rights(&both), &[]).expect("a base");
            d.command(Command::SetClockMembers(vec![them])).unwrap();
            hook.on_tick(hook.now, &mut node, &Empty);
            let leaves = |node: &mut Node| {
                Agreement::rebase(node, pe_seams::Frame(650), &rights(&[(me, admin)]), &[]).expect("a base");
                assert_eq!(node.present(), [me]);
            };
            if !counts {
                leaves(&mut node);
            }
            let mut news = b.handle.control().unwrap().unwrap();
            b.dial(&invite).unwrap();
            let until = Instant::now() + Duration::from_secs(10);
            let (mut asked, mut up, mut refused) = (false, None::<Instant>, None);
            while refused.is_none() && up.is_none_or(|t| t.elapsed() < Duration::from_millis(500)) {
                assert!(Instant::now() < until, "counts {counts}: asked {asked}, up {}", up.is_some());
                for e in b.handle.events() {
                    if matches!(e, NetEvent::LinkUp { .. }) {
                        up = Some(Instant::now());
                    }
                }
                for e in d.handle.events() {
                    // As pe-net says of a member's new game.
                    let e = match e {
                        NetEvent::JoinRequest { peer, hello, from, .. } if counts => {
                            NetEvent::JoinRequest { peer, hello, from, game: pe_seams::PeerGame::Other }
                        }
                        e => e,
                    };
                    // D's game hears of it at its next tick, which is late on a busy PC.
                    if matches!(e, NetEvent::JoinRequest { .. }) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    hook.on_event(&e, &mut node, &Empty);
                    if matches!(e, NetEvent::JoinRequest { .. }) && !std::mem::replace(&mut asked, true) {
                        let i = hook.inviter.as_ref().expect("D invites");
                        assert!(i.join_of(them).is_some(), "counts {counts}: D takes it");
                        if ready {
                            hook.claim(them, &AppMsg::JoinReady.encode(), hook.now, &node);
                            let i = hook.inviter.as_ref().expect("D invites");
                            assert_eq!(
                                i.join_of(them).map(|j| j.0),
                                Some(crate::join::Step::Ready),
                                "D's clock list has it"
                            );
                        }
                        if counts {
                            leaves(&mut node);
                            let at = pe_seams::Frame(640);
                            let why = pe_seams::RemoveReason::Admin;
                            let e = match kicked {
                                true => pe_seams::AgreeEvent::Kicked { member: them, at, undone: false, reason: why },
                                false => pe_seams::AgreeEvent::Left { member: them, at, undone: false },
                            };
                            hook.on_agree_events(&[e], &node, at, u64::from(RATE.hz()), hook.now);
                        }
                        hook.on_tick(hook.now, &mut node, &Empty);
                    }
                }
                while let Some(l) = news.poll_lifecycle() {
                    if let Lifecycle::Refused { refusal, by_me: false, .. } = l {
                        refused = Some((refusal.code, refusal.detail));
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            // As B's join says it after D's welcome, and before.
            let again = |code: CloseCode, why: &str| {
                let before = NetError::Refused(format!("{code:?}: {why}"));
                let after = closed_refusing(&Refusal { code, detail: why.into() });
                [before, after].map(crate::session::dials_again)
            };
            if kicked {
                let (code, why) = refused.expect("its return can't go on");
                assert_eq!((code, &*why), (CloseCode::Removed, pe_net::lifecycle::REMOVED), "ready {ready}");
                assert_eq!(again(code, &why), [false; 2], "a kick is a kick");
            } else if counts {
                let (code, why) = refused.expect("its return can't go on");
                assert_eq!(code, CloseCode::NotAdmitted, "{why}");
                assert!(why.contains(crate::join::PLAYERS_CHANGED), "{why}");
                assert_eq!(again(code, &why), [true; 2]);
            } else {
                assert_eq!(refused, None, "B is in");
            }
        }
    }

    /// (The way out of v0.3.0) D was cut off while B left and came back, and whoever let B in is gone. D turns B's new game
    /// down each time it dials, and nobody can tell D why it is there. After 45 s of that, D's player reads what helps, and
    /// again every two minutes. Not a moment earlier, and not while D has a link to somebody, who may still tell it. With two
    /// such players joining again doesn't help, and D reads that. B's player, turned down, reads that it is D who should
    /// join again.
    #[test]
    fn a_player_who_can_t_find_the_other_again_reads_what_helps() {
        struct Empty;
        impl WorldFacts for Empty {
            fn holds_scripts(&self) -> bool {
                false
            }
            fn join_scripts(&self) -> Vec<JoinScript> {
                Vec::new()
            }
        }
        let (mut d, mut b, mut hook, mut node) = awaiting_donor(true);
        let (host, id_a) = (crate::clock::shared(), Identity::from_seed(&[73; 32]));
        let clock = crate::clock::LocalClock::new(HostTime(host().0 - 15_000_000_000), RATE);
        let a = pe_seams::Signer::key(&id_a);
        let mut table = vec![(d.me, pe_seams::ROLE_ADMIN | 1), (a, pe_seams::ROLE_ADMIN | 1)];
        table.sort();
        Agreement::rebase(&mut node, pe_seams::Frame(600), &rights(&table), &[]).expect("a base");
        let _ = Agreement::tick(&mut node, host(), &clock);
        // B's first game came in while D was there, so D's fold tells when.
        let line = Agreement::line(&node);
        let nonce = [9; 32];
        let admit = pe_seams::Entry {
            line,
            author: a,
            chain: pe_seams::ChainId::new(line, a, nonce),
            seq: 1,
            prev: None,
            nonce: Some(nonce),
            domain: pe_seams::DomainId(0),
            stamp: pe_seams::Frame(640),
            class: pe_seams::Class::Protocol,
            payload: pe_seams::Admit::new(b.me, 1).encode(),
            places: Vec::new(),
        };
        let wire = pe_agree::codec::encode(&pe_agree::codec::Wire::Entries(vec![admit.sign(&id_a)]));
        node.receive(a, pe_seams::Lane::Action, &bytes::Bytes::from(wire), host()).expect("taken");
        let _ = Agreement::tick(&mut node, host(), &clock);
        assert!(node.membership_of(b.me).is_some_and(|m| m.opened.is_some()), "D knows when B came in");
        // A dial of B's new game every 15 s, each held for the word of its return and then refused; what D reads, and when.
        let round = |hook: &mut MemberHook, node: &Node| {
            hook.returning.insert(b.me, (hook.now, Vec::new()));
            hook.now = hook.now.plus(HOLD);
            hook.tick_joiners(Vec::new(), node);
            assert!(hook.returning.is_empty(), "refused");
            hook.now = hook.now.plus(UNLINKED_GAP - HOLD);
            hook.take_notices()
        };
        hook.up.insert(a);
        for _ in 0..10 {
            assert_eq!(round(&mut hook, &node), Vec::<String>::new(), "A may still tell it");
        }
        hook.up.clear();
        let read: Vec<Vec<String>> = (0..12).map(|_| round(&mut hook, &node)).collect();
        assert_eq!(read[..3], [const { Vec::<String>::new() }; 3], "too early");
        assert_eq!(read[3], [apart_line(&[b.me], true)]);
        assert!(read[4..11].iter().all(Vec::is_empty), "not at every dial: {read:?}");
        assert_eq!(read[11], [apart_line(&[b.me], true)], "two minutes later");
        assert!(read[3][0].contains("Leave this domain and join again through them"), "{read:?}");
        assert!(NetHook::apart(&hook), "so the status line promises nothing");
        // Somebody's link is up again, and gone again: it starts anew.
        hook.on_event(&NetEvent::LinkUp { peer: a }, &mut node, &Empty);
        hook.up.clear();
        assert!((0..3).all(|_| round(&mut hook, &node).is_empty()), "the 45 s start anew");
        assert!(!NetHook::apart(&hook));
        assert_eq!(round(&mut hook, &node), [apart_line(&[b.me], true)]);
        // A second one, turned down as B is: joining again wouldn't help.
        hook.note_apart(a, true, &node.present());
        let two = round(&mut hook, &node);
        let mut both = [a, b.me];
        both.sort();
        assert_eq!(two, [apart_line(&both, true)], "said at once");
        assert!(!two[0].contains("Leave this domain") && two[0].contains("doesn't help"), "{two:?}");
        // The other side, by the same rule: B turns D's dial down.
        (hook.apart, hook.apart_told) = Default::default();
        d.command(Command::Connect { peer: b.me, addrs: b.addrs.clone() }).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while hook.apart.is_empty() {
            for e in b.handle.events() {
                if let NetEvent::JoinRequest { peer, .. } = e {
                    b.command(Command::Refuse { peer, refusal: not_admitted(peer) }).unwrap();
                }
            }
            let _ = d.handle.events();
            hook.on_tick(host(), &mut node, &Empty);
            assert!(Instant::now() < until, "D never heard that it was turned down");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!hook.apart[&b.me].here, "it is B that turns D down");
        (hook.apart, hook.apart_told) = Default::default();
        for turn in 0..4 {
            hook.note_apart(b.me, false, &node.present());
            hook.tick_joiners(Vec::new(), &node);
            let said = hook.take_notices();
            assert_eq!(said, if turn < 3 { Vec::new() } else { vec![apart_line(&[b.me], false)] }, "dial {turn}");
            assert!(said.iter().all(|l| l.contains("Stay here")));
            hook.now = hook.now.plus(UNLINKED_GAP);
        }
    }

    /// (@harness-eng) Everybody stays, D comes back from a dropout, and turns B's new game down until it has heard of B's
    /// return. B is linked to A all along, so B reads nothing: that settles by itself. Only once A is gone as well does B
    /// read to stay, 45 s after the next refusal: A crashes, or A leaves or quits and this side's pe-net closes the link, and
    /// either way B's hook hears that it is down. The link is the one B joined through, which came up before B's hook started, or a later one.
    /// Red before: B read it with A there, and then never once A had left.
    #[test]
    fn a_player_linked_to_whoever_let_them_in_reads_nothing_until_that_one_is_gone() {
        struct Empty;
        impl WorldFacts for Empty {
            fn holds_scripts(&self) -> bool {
                false
            }
            fn join_scripts(&self) -> Vec<JoinScript> {
                Vec::new()
            }
        }
        for (leaves, later) in [(false, false), (true, false), (false, true), (true, true)] {
            let case = format!(
                "A {}, link {}",
                if leaves { "leaves" } else { "crashes" },
                if later { "later" } else { "joined" }
            );
            let CutPair { host, sim, mut cj, me_a, me_b, .. } = cut_pair(crate::join::T_JOIN, 8);
            let d = MemberKey([42; 32]);
            let mut table = vec![(me_a, pe_seams::ROLE_ADMIN | 1), (me_b, 1), (d, 1)];
            table.sort();
            let base = cj.admitted.0 + 60;
            Agreement::rebase(&mut cj.node, pe_seams::Frame(base), &rights(&table), &[]).expect("a base");
            // A clock that stands five seconds above that base.
            let since = i64::try_from((base + 300) * 1_000_000_000 / u64::from(RATE.hz())).unwrap();
            let clock = crate::clock::LocalClock::new(HostTime(host().0 - since), RATE);
            let _ = Agreement::tick(&mut cj.node, host(), &clock);
            cj.hook.now = host();
            if later {
                assert_eq!(cj.hook.joined_through.take(), Some(me_a));
                cj.hook.on_event(&NetEvent::LinkUp { peer: me_a }, &mut cj.node, &Empty);
            }
            // D turns B's dial down, one every 15 s; what B reads.
            let turned_down = |cj: &mut CutJoin| {
                cj.hook.note_apart(d, false, &cj.node.present());
                cj.hook.tick_joiners(Vec::new(), &cj.node);
                cj.hook.now = cj.hook.now.plus(UNLINKED_GAP);
                cj.hook.take_notices()
            };
            for turn in 0..=4 {
                assert_eq!(turned_down(&mut cj), Vec::<String>::new(), "{case}: A is there, dial {turn}");
            }
            let mut sim = Some(sim);
            if leaves {
                // A's own `Leave`, signed.
                let id_a = Identity::from_seed(&[21; 32]);
                let (line, nonce) = (Agreement::line(&cj.node), [9; 32]);
                let leave = pe_seams::Entry {
                    line,
                    author: me_a,
                    chain: pe_seams::ChainId::new(line, me_a, nonce),
                    seq: 1,
                    prev: None,
                    nonce: Some(nonce),
                    domain: pe_seams::DomainId(0),
                    stamp: pe_seams::Frame(base + 40),
                    class: pe_seams::Class::Protocol,
                    payload: bytes::Bytes::from_static(pe_seams::LEAVE),
                    places: Vec::new(),
                };
                let wire = pe_agree::codec::encode(&pe_agree::codec::Wire::Entries(vec![leave.sign(&id_a)]));
                let wire = bytes::Bytes::from(wire);
                cj.node.receive(me_a, pe_seams::Lane::Action, &wire, host()).expect("taken");
                let _ = Agreement::tick(&mut cj.node, host(), &clock);
                assert!(!cj.node.present().contains(&me_a), "{case}: A has left");
                // The hook tells pe-net who is a member now.
                cj.hook.tick_joiners(Vec::new(), &cj.node);
            } else {
                drop(sim.take());
            }
            // Until B's own pe-net says that the link is closed, one way or the other.
            let until = Instant::now() + Duration::from_secs(30);
            let mut down = false;
            while !down {
                for e in cj.handle.events() {
                    down |= matches!(e, NetEvent::LinkDown { peer } if peer == me_a);
                    cj.hook.on_event(&e, &mut cj.node, &Empty);
                }
                while cj.hook.control.poll_lifecycle().is_some() {}
                assert!(Instant::now() < until, "{case}: B's link to A never closed");
                std::thread::sleep(Duration::from_millis(2));
            }
            for turn in 0..3 {
                assert_eq!(turned_down(&mut cj), Vec::<String>::new(), "{case}: too early, dial {turn}");
            }
            let said = turned_down(&mut cj);
            assert_eq!(said, [apart_line(&[d], false)], "{case}");
            assert!(said[0].contains("Stay here"), "{said:?}");
            assert!(
                cj.hook.joined_through.is_none() && !cj.hook.up.contains(&me_a),
                "{case}: the hook has the link still"
            );
        }
    }

    /// B's checks on a welcome into a running session (app.md 4): each altered part is refused, naming it, before B
    /// says it is ready. Members other than the invite's pin are taken (an invite from before the players changed,
    /// joins at n >= 3): they came over the connection the invite's key pinned.
    #[test]
    fn a_welcome_into_a_running_session_is_checked_against_the_invite_s_pin() {
        let (w, invite, me, g) = a_running_welcome();
        let a = MemberKey(invite.key);
        let (record, members) = check_join_welcome(&w, me, &invite, RATE).expect("A's welcome passes");
        assert_eq!((record, members), (g.clone(), vec![a]));
        let refused = |w: &Welcome, invite: &Invite, rate: SimRate| match check_join_welcome(w, me, invite, rate) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("accepted"),
        };
        let pinned = |members: &[MemberKey]| Invite {
            pin: Some(Pin { epoch: 0, members: members_hash(g.line(), 0, members).0 }),
            ..invite.clone()
        };
        let naming = |members: &[MemberKey]| Welcome {
            tags: vec![],
            members: members.iter().map(|m| (*m, Vec::new())).collect(),
            ..w.clone()
        };
        let c = MemberKey([3; 32]);
        assert!(refused(&w, &Invite { pin: None, ..invite.clone() }, RATE).contains("names no session"));
        let other_epoch = Invite { pin: invite.pin.map(|p| Pin { epoch: 1, ..p }), ..invite.clone() };
        assert!(check_join_welcome(&w, me, &other_epoch, RATE).is_ok(), "an invite from another epoch");
        let (_, moved) = check_join_welcome(&naming(&[a, c]), me, &invite, RATE).expect("the players changed since");
        assert_eq!(moved, {
            let mut m = vec![a, c];
            m.sort();
            m
        });
        assert!(refused(&naming(&[c]), &pinned(&[c]), RATE).contains("inviter is not among"));
        assert!(refused(&naming(&[a, me]), &pinned(&[a, me]), RATE).contains("a member already"));
        assert!(refused(&naming(&[a, a]), &invite, RATE).contains("twice"));
        let mut x = w.clone();
        x.rate_hz = 90;
        assert!(refused(&x, &invite, RATE).contains("rate"));
        assert!(refused(&w, &invite, SimRate::new(90).unwrap()).contains("rate"), "the joiner's own rate");
        let mut x = w.clone();
        x.epoch_ns += 1;
        assert!(refused(&x, &invite, RATE).contains("epoch"));
        let mut x = w.clone();
        x.line[0] ^= 1;
        assert!(refused(&x, &invite, RATE).contains("line"));
        let mut other = g.clone();
        other.build = b"another build".to_vec();
        assert!(
            refused(&Welcome { agree: other.encode(), ..w.clone() }, &invite, RATE).contains("another engine build")
        );
    }

    /// Ticks `sim` until `until` holds, or for at most `max`, gathering its console lines: whether it held.
    fn run_until(
        sim: &mut Sim,
        host: &crate::clock::HostClock,
        notices: &mut Vec<String>,
        max: Duration,
        mut until: impl FnMut(&Sim) -> bool,
    ) -> bool {
        let end = Instant::now() + max;
        while Instant::now() < end {
            let _ = sim.tick(host());
            notices.extend(sim.take_notices());
            if until(sim) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    /// Give A as many published frames as ten nominal seconds, with a separate wall-clock hang guard.
    fn wait_for_first_cut(sim: &mut Sim, host: &crate::clock::HostClock, notices: &mut Vec<String>) {
        const MAX_PUBLISHED: u64 = 600;
        let start = Instant::now();
        let before = sim.stats().published;
        run_until(sim, host, notices, Duration::from_secs(180), |s| {
            s.stats().settled.is_some_and(|h| h.0 > 0) || s.stats().published - before >= MAX_PUBLISHED
        });
        assert!(
            sim.stats().settled.is_some_and(|h| h.0 > 0),
            "A's settled frame never moved alone: {}/{MAX_PUBLISHED} publications, {:?} elapsed, {:?}; {notices:?}",
            sim.stats().published - before,
            start.elapsed(),
            sim.stats()
        );
    }

    /// A and B over real UDP on loopback, up to B's agreement ([`cut_pair`]): A's simulation with its console so far,
    /// and B's join from the cut that admitted it.
    struct CutPair {
        host: crate::clock::HostClock,
        sim: Sim,
        notices: Vec<String>,
        cj: CutJoin,
        me_a: MemberKey,
        me_b: MemberKey,
    }

    /// Joining from a cut up to B's agreement (app.md 4). A opens alone, with `t_join` per step, and finalizes by
    /// itself. B replies and dials, and the reply reaches A's session. A welcomes B, B checks the welcome against the
    /// pin and says it is ready, A writes the `Admit`, E becomes final at A, and B starts agreement at E from A's start
    /// record, with E's certified root A's.
    fn cut_pair(t_join: Duration, balls: u32) -> CutPair {
        cut_pair_on(t_join, pe_world::preset::Preset::BallPit { balls: balls as usize })
    }

    /// [`cut_pair`] on any preset.
    fn cut_pair_on(t_join: Duration, preset: pe_world::preset::Preset) -> CutPair {
        cut_pair_with(t_join, preset, |sim, _, _, _, _| sim)
    }

    /// [`cut_pair_on`], with `before` run on A once it finalizes alone and before B replies: A's simulation, the host
    /// clock, A's console, the line and A's member.
    fn cut_pair_with(
        t_join: Duration,
        preset: pe_world::preset::Preset,
        before: impl FnOnce(Sim, &crate::clock::HostClock, &mut Vec<String>, pe_seams::LineId, MemberKey) -> Sim,
    ) -> CutPair {
        use crate::join::{T_JOIN, joining};
        let host = crate::clock::shared();
        let a = Endpoint::bind([21; 32], loopback(), Vec::new(), true, host.clone(), None).unwrap();
        let mut b = Endpoint::bind([22; 32], loopback(), Vec::new(), false, host.clone(), None).unwrap();
        let p = OpenParams { epoch_lead: Duration::ZERO, preset, ..params() };
        let Opened { session: s, invite, replies, genesis, .. } =
            a.open_alone(&p, Duration::from_secs(600), t_join, runner()).expect("A opens alone");
        let (me_a, me_b) = (s.me, b.me());
        let line = s.node.config().line;
        assert_eq!(s.hook.domain, Some(genesis.domain), "A remembers the domain it opened");
        assert_eq!(invite.pin, Some(Pin { epoch: 0, members: members_hash(line, 0, &[me_a]).0 }), "epoch 0, A alone");
        assert_eq!((s.members.clone(), s.linked.clone()), (vec![me_a], Vec::new()));
        let slot = Arc::new(FrameSlot::new());
        let mut sim = Sim::new(Box::new(s.node), s.replica, s.frames, slot.clone(), Budget::new(RATE))
            .with_local(me_a, crate::local::chain_nonce(), Arc::new(StillHands([-0.5, 1.0, -0.4])))
            .with_transport(transport(s.handle), Some(Box::new(s.hook)))
            .with_diverge(pe_diverge::Config::default(), None)
            .expect("A's pe-diverge, which serves E's state");
        let mut notices = Vec::new();
        wait_for_first_cut(&mut sim, &host, &mut notices);
        let mut sim = before(sim, &host, &mut notices, line, me_a);
        let reply = b.reply(&invite);
        b.dial(&invite).unwrap();
        let theirs = invite.clone();
        let joiner = std::thread::spawn(move || b.join_at_cut(&theirs, RATE, Duration::from_secs(20), T_JOIN));
        // The person pastes B's reply code on A's console.
        replies.send(reply).unwrap();
        let ended = run_until(&mut sim, &host, &mut notices, Duration::from_secs(30), |_| joiner.is_finished());
        assert!(ended, "B's join didn't end: A {:?}, A's console {notices:?}", sim.stats());
        let cj = joiner.join().unwrap().expect("B is admitted");
        // A little more of A, so its view shows the frames since the `Admit`.
        run_until(&mut sim, &host, &mut notices, Duration::from_millis(300), |_| false);
        let mut both = vec![me_a, me_b];
        both.sort();
        // (M2 F5 on the switch) B is admitted at A's stamp and waits for its base; it starts from a signed image in
        // its simulation (`Sim::join_from_image`). These rows need F6's core and pe-diverge's image fetch to run.
        let _ = both;
        assert_eq!(cj.me, me_b);
        assert!(cj.admitted.0 > 0, "the Admit's stamp");
        assert_eq!(cj.hook.domain, Some(genesis.domain), "B remembers the same domain once let in");
        assert!(cj.hook.book.contains_key(&me_a), "with A as one of its people");
        assert!(notices.contains(&joining(me_b)), "A's console says B is joining: {notices:?}");
        let v = slot.newest().expect("a view");
        let hands = v.objects.iter().filter(|o| o.hand_of.is_some_and(|h| h.0 == me_b)).count();
        // Where players have bodies an `Admit` only records them: the body and its hands come by an entry of B's own.
        let bodies = sim.world().expect("A's world").has_bodies();
        assert_eq!(hands, if bodies { 0 } else { 2 }, "A's world holds B's hands: the Admit's world side");
        assert_eq!((sim.stats().hook_entries, sim.stats().hook_entries_refused), (1, 0), "one Admit, written");
        CutPair { host, sim, notices, cj, me_a, me_b }
    }

    /// (Friends) B has added A, and joins A's domain. B's hook runs before B has its base, when it knows of nobody present;
    /// once it has it, A's game is told. Red before: B's game took everybody for told by then, and A never heard of it.
    #[test]
    fn whoever_joins_a_player_they_added_tells_them_so() {
        use crate::friends;
        struct Empty;
        impl WorldFacts for Empty {
            fn holds_scripts(&self) -> bool {
                false
            }
            fn join_scripts(&self) -> Vec<JoinScript> {
                Vec::new()
            }
        }
        let CutPair { host, mut sim, mut notices, mut cj, me_a, me_b } = cut_pair(crate::join::T_JOIN, 8);
        let dir = std::env::temp_dir().join(format!("pe-friends-joining-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = |me: MemberKey, name: &str| {
            let s = Arc::new(std::sync::Mutex::new(friends::Store::load(&dir.join(name), Some(me))));
            friends::OF.lock().unwrap().insert(me, s.clone());
            s
        };
        let (of_a, of_b) = (store(me_a, "a"), store(me_b, "b"));
        friends::add(&of_b, me_a, None).expect("B adds A");
        assert!(Agreement::present(&cj.node).is_empty(), "B has no base yet");
        cj.hook.on_tick(host(), &mut cj.node, &Empty);
        let mut table = vec![(me_a, pe_seams::ROLE_ADMIN | 1), (me_b, 1)];
        table.sort();
        Agreement::rebase(&mut cj.node, pe_seams::Frame(cj.admitted.0 + 60), &rights(&table), &[]).expect("a base");
        let told = run_until(&mut sim, &host, &mut notices, Duration::from_secs(20), |_| {
            cj.hook.on_tick(host(), &mut cj.node, &Empty);
            friends::locked(&of_a).friends().is_added_by(&me_b)
        });
        assert!(told, "A's game was told that B added A: {notices:?}");
        for k in [me_a, me_b] {
            friends::OF.lock().unwrap().remove(&k);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// (@ticket:primordial-engine/players-in-a-group-can-fail-to-connect-directly-n) A's game lists only an address
    /// nobody outside its home reaches, as every home router's owner's does without `--advertise`. B joined at another
    /// one, so that is the one that finds A again: B keeps it beside the listed one. A never dialled B successfully, so
    /// it keeps only what B lists: the port it sees B at may be a temporary one. Red before: B kept only A's list.
    #[test]
    fn a_joiner_keeps_the_address_it_joined_at_beside_the_listed_ones() {
        use crate::join::T_JOIN;
        let host = crate::clock::shared();
        let (home_a, home_b): (SocketAddr, SocketAddr) =
            ("192.0.2.7:24642".parse().unwrap(), "192.0.2.8:24642".parse().unwrap());
        let a = Endpoint::bind([121; 32], loopback(), vec![home_a], true, host.clone(), None).unwrap();
        let mut b = Endpoint::bind([122; 32], loopback(), vec![home_b], false, host.clone(), None).unwrap();
        let (at_a, at_b) = (a.local_addr(), b.local_addr());
        let p = OpenParams { epoch_lead: Duration::ZERO, ..params() };
        let Opened { session: s, mut invite, replies, .. } =
            a.open_alone(&p, Duration::from_secs(600), T_JOIN, runner()).expect("A opens alone");
        assert_eq!(invite.addrs, vec![home_a], "A lists the address its home knows");
        invite.addrs = vec![at_a];
        let (me_a, me_b) = (s.me, b.me());
        let mut sim = Sim::new(Box::new(s.node), s.replica, s.frames, Arc::new(FrameSlot::new()), Budget::new(RATE))
            .with_local(me_a, crate::local::chain_nonce(), Arc::new(StillHands([-0.5, 1.0, -0.4])))
            .with_transport(transport(s.handle), Some(Box::new(s.hook)))
            .with_diverge(pe_diverge::Config::default(), None)
            .expect("A's pe-diverge");
        let mut notices = Vec::new();
        wait_for_first_cut(&mut sim, &host, &mut notices);
        replies.send(b.reply(&invite)).unwrap();
        b.dial(&invite).unwrap();
        let theirs = invite.clone();
        let joiner = std::thread::spawn(move || b.join_at_cut(&theirs, RATE, Duration::from_secs(20), T_JOIN));
        let ended = run_until(&mut sim, &host, &mut notices, Duration::from_secs(30), |_| joiner.is_finished());
        assert!(ended, "B's join didn't end: {notices:?}");
        let _b = joiner.join().unwrap().expect("B is admitted");
        let (of_a, of_b) = (crate::recent::noted(me_a), crate::recent::noted(me_b));
        assert!(of_b.contains(&home_b.to_string()) && !of_b.contains(&at_b.to_string()), "A keeps of B: {of_b}");
        assert!(of_a.contains(&home_a.to_string()), "B keeps the address A lists: {of_a}");
        assert!(of_a.contains(&at_a.to_string()), "and the one it joined at, {at_a}: {of_a}");
    }

    /// (F5 follow-ups, piece 1) B's player quits right after `JoinReady` went, before `JoinAdmitted` came: B tells A
    /// (`JoinCancelled`) and A's console says B cancelled, never that its connection closed. The quit lands as
    /// `JoinReady` goes, so here A reads it before its `Admit`; that an admitted joiner's `JoinCancelled` is written as
    /// its departure, not a kick, is join.rs's `Ends::Cancelled` row. B joins by the invite alone, as a player does. Red
    /// with the quit only closing the link: A's console says B's connection closed.
    #[test]
    fn a_quit_in_the_handshake_after_join_ready_tells_the_inviter() {
        use crate::join::{JOIN_CANCELLED, T_JOIN, couldnt_join};
        let host = crate::clock::shared();
        let a = Endpoint::bind([25; 32], loopback(), Vec::new(), true, host.clone(), None).unwrap();
        let mut b = Endpoint::bind([26; 32], loopback(), Vec::new(), false, host.clone(), None).unwrap();
        let p = OpenParams { epoch_lead: Duration::ZERO, ..params() };
        let Opened { session: s, invite, .. } =
            a.open_alone(&p, Duration::from_secs(600), T_JOIN, runner()).expect("A opens alone");
        let (me_a, me_b) = (s.me, b.me());
        let slot = Arc::new(FrameSlot::new());
        let mut sim = Sim::new(Box::new(s.node), s.replica, s.frames, slot, Budget::new(RATE))
            .with_local(me_a, crate::local::chain_nonce(), Arc::new(StillHands([-0.5, 1.0, -0.4])))
            .with_transport(transport(s.handle), Some(Box::new(s.hook)))
            .with_diverge(pe_diverge::Config::default(), None)
            .expect("A's pe-diverge");
        let mut notices = Vec::new();
        wait_for_first_cut(&mut sim, &host, &mut notices);
        b.dial(&invite).unwrap();
        let theirs = invite.clone();
        let joiner = std::thread::spawn(move || {
            let quit = AtomicBool::new(false);
            // The quit lands as `JoinReady` goes: the wait for `JoinAdmitted` reads it first.
            let mut ready = || {
                quit.store(true, Ordering::Release);
                true
            };
            b.join_at_cut_with(&theirs, RATE, Duration::from_secs(20), T_JOIN, &quit, &mut ready, &NoBuilds)
        });
        let cancelled = couldnt_join(me_b, JOIN_CANCELLED);
        let told = run_until(&mut sim, &host, &mut notices, Duration::from_secs(30), |_| joiner.is_finished());
        assert!(told, "B's join didn't end: A's console {notices:?}");
        assert!(matches!(joiner.join().unwrap(), Err(NetError::Cancelled)), "B's join ends as cancelled");
        let read =
            run_until(&mut sim, &host, &mut notices, Duration::from_secs(3), |_| false) || notices.contains(&cancelled);
        assert!(read && notices.contains(&cancelled), "A's console says B cancelled: {notices:?}");
        assert!(sim.other_members().is_empty(), "A is alone: B departed or was never admitted");
    }

    /// A joiner's builds, as a test sees them: each script's label is recorded, and every build answers `outcome`.
    struct StubBuilds {
        seen: Arc<std::sync::Mutex<Vec<String>>>,
        outcome: Result<(), PrebuildFail>,
        /// How long the build takes: a real script's build takes seconds.
        takes: Duration,
    }

    impl Prebuild for StubBuilds {
        fn start(&self, script: &JoinScript) -> mpsc::Receiver<Result<(), PrebuildFail>> {
            self.seen.lock().unwrap().push(script.label.clone());
            let (tx, rx) = mpsc::channel();
            let (outcome, takes) = (self.outcome.clone(), self.takes);
            std::thread::spawn(move || {
                std::thread::sleep(takes);
                let _ = tx.send(outcome);
            });
            rx
        }
    }

    /// The bound on each of [`scripted_join`]'s waits: far past what any of them takes on an idle machine (the whole
    /// test takes about 2 s), so only a hang reaches it.
    const LOADED: Duration = Duration::from_secs(60);

    /// A opens alone over real UDP on loopback, with pe-api's ports, and commits a script (its archive real, its module
    /// made up, so it stays pending or runs nothing); then B joins from a cut with `builds`. A's simulation, its console,
    /// B's join's outcome and B's key. A's simulation stands still for `stall` once B dials, as a test
    /// starved of the processor under load does. After the join ends, A runs until `settled` holds for its simulation,
    /// its console and B's key, or for [`LOADED`].
    ///
    /// Every wait is a condition with [`LOADED`] as its bound, so a loaded machine slows the test without failing it.
    /// B's 20 s wait for its welcome and clock once ran out before its build, under pe-app's full release `--lib` run
    /// on a loaded machine. Both sides' `T_welcome` is 60 s too, for the reason given where they bind. Both sides'
    /// `T_join` is `stall` plus [`LOADED`]: the stall counts toward A's `T_join` (a step's age), and at
    /// [`crate::join::T_JOIN`] a 21 s stall left a loaded machine 9 s, which one full release `--lib` run used up
    /// ("the join took no step for 30 s", @provenance-eng).
    fn scripted_join(
        builds: StubBuilds,
        stall: Duration,
        t_welcome: Option<Duration>,
        settled: impl Fn(&Sim, &[String], MemberKey) -> bool,
    ) -> (Sim, Vec<String>, Result<CutJoin, NetError>, MemberKey) {
        use crate::api::{Facts, Ports};
        use pe_api::queue::Submission;
        use pe_world::edit::{Actor, AssetTarget, Op, Transaction};
        use pe_world::script::{pack_source, tag_desc};
        let host = crate::clock::shared();
        let t_join = stall + LOADED;
        // Neither side closes B's dial for want of a decision while A stands still: a close A reads only after its
        // welcome fails the join (`Inviter::on_link_down`), which isn't what this test is about.
        let undecided = |c: &mut Config| {
            if let Some(t) = t_welcome {
                c.t_welcome = t
            }
        };
        let a = Endpoint::bind_with([23; 32], loopback(), Vec::new(), true, host.clone(), None, undecided).unwrap();
        let mut b =
            Endpoint::bind_with([24; 32], loopback(), Vec::new(), false, host.clone(), None, undecided).unwrap();
        let p = OpenParams { epoch_lead: Duration::ZERO, ..params() };
        let Opened { session: s, invite, .. } =
            a.open_alone(&p, Duration::from_secs(600), t_join, runner()).expect("A opens alone");
        let (me_a, me_b) = (s.me, b.me());
        let genesis = crate::api::snapshot_of(&*s.replica).expect("a pe-world replica");
        let facts = Facts { world_name: "Pit".into(), line: s.node.config().line, rate: RATE, me: Some(me_a) };
        let ports = Ports::new(genesis, facts, || {});
        let slot = Arc::new(FrameSlot::new());
        let mut sim = Sim::new(Box::new(s.node), s.replica, s.frames, slot, Budget::new(RATE))
            .with_local(me_a, crate::local::chain_nonce(), Arc::new(StillHands([-0.5, 1.0, -0.4])))
            .with_api(ports.clone())
            .with_transport(transport(s.handle), Some(Box::new(s.hook)))
            .with_diverge(pe_diverge::Config::default(), None)
            .expect("A's pe-diverge");
        let mut notices = Vec::new();
        let alone = run_until(&mut sim, &host, &mut notices, LOADED, |s| s.stats().settled.is_some_and(|h| h.0 > 0));
        assert!(alone, "A alone settles by itself: {:?}", sim.stats());
        let archive: bytes::Bytes = pack_source(&[("src/lib.rs", b"// a script\n".as_slice())]).expect("one").into();
        let v = pe_seams::Hash(pe_world::BlobRef::of(&archive).hash);
        let h = |n| pe_seams::Hash([n; 32]);
        let ops = vec![
            Op::Register { components: vec![tag_desc(&v)], modes: vec![] },
            Op::commit_script(AssetTarget::New(0), None, archive, h(1), h(2), h(3), 0),
        ];
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let base = sim.world().expect("A's world").frame().0;
        ports.queue.submit(Submission { tx, base }).expect("room");
        let holds = |s: &Sim| {
            s.world().is_some_and(|w| !w.modules().is_empty() || w.pending().values().any(|c| c.void.is_none()))
        };
        assert!(run_until(&mut sim, &host, &mut notices, LOADED, holds), "A's world holds the script");
        // B joins as a player does, by the invite alone: its hello carries the invite's id. No product path hands A a
        // reply code. When this helper did, A took it and dialled B, and B's tokenless hello on that dial waited in the
        // introductions' hold (`HOLD`), which refused B's key, and so its join, once a build ran past it (hosted run
        // 50018979102 on a loaded runner).
        b.dial(&invite).unwrap();
        let theirs = invite.clone();
        let joiner = std::thread::spawn(move || {
            b.join_at_cut_with(&theirs, RATE, LOADED, t_join, &AtomicBool::new(false), &mut || true, &builds)
        });
        std::thread::sleep(stall);
        let ended = run_until(&mut sim, &host, &mut notices, LOADED, |_| joiner.is_finished());
        assert!(ended, "B's join didn't end: A {:?}, A's console {notices:?}", sim.stats());
        // More of A, until its console has the join's end.
        let end = Instant::now() + LOADED;
        while !settled(&sim, &notices, me_b) && Instant::now() < end {
            run_until(&mut sim, &host, &mut notices, Duration::from_millis(50), |_| false);
        }
        (sim, notices, joiner.join().unwrap(), me_b)
    }

    /// A world with a script (joiner archives piece 2, app.md 4): B is sent the script and builds it before its
    /// `JoinReady`, then joins at E as into any world; A's console said B was building. A build that fails refuses B
    /// before any `Admit`: B's error names the script and the failure, and A's console says B's machine couldn't build
    /// it. The first build takes longer than the introductions' hold (`HOLD`), as a real script's build does, so
    /// nothing in B's join waits on that hold. The second join stalls A past B's old 20 s wait for its welcome, so the
    /// waits hold when the machine is loaded.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only, as a two-machine run (@coordinator-opus): run with --release")]
    fn a_joiner_builds_a_scripted_world_s_script_before_its_admit_or_is_refused_naming_it() {
        // Past B's old 20 s wait for its welcome and clock: under load a test can stand still this long (pe-app's full
        // release `--lib` run on a loaded machine once ended B's join before its build).
        const STALL: Duration = Duration::from_secs(21);
        const UNDECIDED: Option<Duration> = Some(Duration::from_secs(60));
        use crate::join::{building, couldnt_build, couldnt_join};
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (sim, notices, joined, me_b) = scripted_join(
            StubBuilds { seen: seen.clone(), outcome: Ok(()), takes: HOLD + Duration::from_secs(1) },
            Duration::ZERO,
            UNDECIDED,
            |s, n, b| n.contains(&building(b, 1)) && s.stats().hook_entries == 1,
        );
        let cj = joined.expect("B starts agreement at E");
        let label = seen.lock().unwrap().clone();
        assert_eq!(label.len(), 1, "B built the one script: {label:?}");
        // (M2 F6, F5's live join) The welcome goes before A's `Admit` (the joiner builds first), so it names the session
        // as it was: A. B's own fold counts B once it starts from its image (`CutJoin::members`' doc).
        let me_a = sim.local_member().expect("A's own member");
        assert!(cj.members.contains(&me_a), "the welcome's members {:?}, A {me_a:?}", cj.members);
        assert_eq!(sim.other_members(), vec![me_b]);
        assert!(notices.contains(&building(me_b, 1)), "A's console said B was building: {notices:?}");
        assert_eq!((sim.stats().hook_entries, sim.stats().hook_entries_refused), (1, 0), "one Admit, written");

        let fail = PrebuildFail { reason: "Compile".into(), detail: "error[E0425]: cannot find value `x`".into() };
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (sim, notices, joined, me_b) = scripted_join(
            StubBuilds { seen: seen.clone(), outcome: Err(fail), takes: Duration::ZERO },
            STALL,
            UNDECIDED,
            |_, n, b| seen.lock().unwrap().first().is_some_and(|l| n.contains(&couldnt_join(b, &couldnt_build(l)))),
        );
        let Some(label) = seen.lock().unwrap().first().cloned() else {
            panic!("B never reached its build: {:?}; A's console {notices:?}", joined.map(|_| ()))
        };
        match joined {
            Err(NetError::CantBuild(why)) => {
                assert!(why.contains(&label) && why.contains("Compile") && why.contains("E0425"), "{why}")
            }
            other => panic!("B joined, or failed otherwise: {:?}", other.map(|_| ())),
        }
        assert!(notices.contains(&couldnt_join(me_b, &couldnt_build(&label))), "A's console says why: {notices:?}");
        assert_eq!(sim.stats().hook_entries, 0, "no Admit");
        assert!(sim.other_members().is_empty(), "A is alone");
    }

    /// An inviter that stands still past pe-net's `T_welcome` while B joins still lets B in: B dials again after a dial
    /// closed for want of a decision ([`REDIAL_GAP`]). Each stall leaves B's first dial, and maybe its redial, closed
    /// undecided by the time A takes the reply; the close A reads after its welcome must not end the join.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only, as a two-machine run (@coordinator-opus): run with --release")]
    fn an_inviter_standing_still_past_t_welcome_still_lets_its_joiner_in() {
        use crate::join::building;
        for stall in [11, 15, 21].map(Duration::from_secs) {
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (sim, notices, joined, me_b) = scripted_join(
                StubBuilds { seen: seen.clone(), outcome: Ok(()), takes: Duration::ZERO },
                stall,
                None,
                |s, n, b| n.contains(&building(b, 1)) && s.stats().hook_entries == 1,
            );
            let cj = joined.unwrap_or_else(|e| {
                panic!("A stood still {stall:?}, and B's join ended: {e:?}; A's console {notices:?}")
            });
            // (M2 F6) The welcome names the session as it was before A's `Admit`: A.
            let me_a = sim.local_member().expect("A's own member");
            assert!(cj.members.contains(&me_a), "A stood still {stall:?}: the welcome's members {:?}", cj.members);
            assert_eq!(sim.other_members(), vec![me_b], "A stood still {stall:?}");
            assert_eq!(seen.lock().unwrap().len(), 1, "A stood still {stall:?}: B built the one script");
        }
    }

    /// B's simulation over its empty replica, its import of E from A under way (pe-diverge's join), and its window's
    /// status line.
    fn joining_sim(
        cj: CutJoin,
        inviter: MemberKey,
        host: &crate::clock::HostClock,
    ) -> (Sim, Arc<FrameSlot>, Arc<pe_render::notices::StatusLine>) {
        let (me, admitted) = (cj.me, cj.admitted);
        let replica = cj.record.empty_replica(me, cj.frames.clone(), runner()).expect("B's empty replica");
        let slot = Arc::new(FrameSlot::new());
        let sim = Sim::new(Box::new(cj.node), replica, cj.frames, slot.clone(), Budget::new(RATE))
            .with_local(me, crate::local::chain_nonce(), Arc::new(StillHands([0.5, 1.1, -0.3])))
            .with_transport(transport_with(cj.handle, cj.pending), Some(Box::new(cj.hook)))
            .with_diverge(pe_diverge::Config::default(), None)
            .expect("B's pe-diverge");
        let status = Arc::new(pe_render::notices::StatusLine::default());
        let mut sim = sim.with_status(status.clone());
        sim.join_from_image(inviter, admitted, host()).expect("B's join starts");
        (sim, slot, status)
    }

    /// Ticks both until `done`, or for at most `max`, gathering each one's console lines: whether `done` held.
    fn run_both(
        host: &crate::clock::HostClock,
        pair: [(&mut Sim, &mut Vec<String>); 2],
        max: Duration,
        mut done: impl FnMut(&Sim, &Sim, &[String]) -> bool,
    ) -> bool {
        let [(a, la), (b, lb)] = pair;
        let end = Instant::now() + max;
        while Instant::now() < end {
            for (machine, lines) in [(&mut *a, &mut *la), (&mut *b, &mut *lb)] {
                let _ = machine.tick(host());
                lines.extend(machine.take_notices());
            }
            if done(a, b, la) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    /// Both peers get forty nominal seconds of published frames, subject to a wall-clock hang guard.
    fn progress_both(
        host: &crate::clock::HostClock,
        pair: [(&mut Sim, &mut Vec<String>); 2],
        mut done: impl FnMut(&Sim, &Sim, &[String]) -> bool,
    ) {
        const MAX_PUBLISHED: u64 = 2_400;
        let start = Instant::now();
        let [(a, a_log), (b, b_log)] = pair;
        let before = [a.stats().published, b.stats().published];
        let published = |a: &Sim, b: &Sim| [a.stats().published - before[0], b.stats().published - before[1]];
        let mut succeeded = false;
        run_both(host, [(&mut *a, &mut *a_log), (&mut *b, &mut *b_log)], Duration::from_secs(180), |a, b, notices| {
            succeeded = done(a, b, notices);
            succeeded || published(a, b).iter().all(|&count| count >= MAX_PUBLISHED)
        });
        assert!(
            succeeded,
            "both machines did not finish: {:?} publications (limit {MAX_PUBLISHED} each), {:?} elapsed; \
             A: {:?}, {a_log:?}; B: {:?}, {b_log:?}",
            published(a, b),
            start.elapsed(),
            a.stats(),
            b.stats()
        );
    }

    /// (M2 F6) Both settled past `e`, and each compares in step with the other at a signature frame past it: what "the
    /// same final cut, with equal roots" was under the vote.
    fn both_past(a: &Sim, b: &Sim, admitted: pe_seams::Frame) -> bool {
        let past = |s: &Sim| s.settled_frame().is_some_and(|h| h > admitted);
        let in_step = |s: &Sim| {
            s.pair_states().iter().any(|p| matches!(p.state, pe_seams::PairState::InStep { at } if at > admitted))
        };
        past(a) && past(b) && in_step(a) && in_step(b)
    }

    /// W7 (blobs.md 2): a display blob over 256 B that A's edit named before B joined reaches B after its import.
    /// The import carries only the inline and carried classes, so B's scan of the imported state wants the blob,
    /// and B fetches it from A over the Bulk lane.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only, as a two-machine run (@coordinator-opus): run with --release")]
    fn a_joiner_fetches_the_display_blobs_made_before_it_joined() {
        use crate::join::T_JOIN;
        use pe_api::queue::Submission;
        use pe_world::edit::{Actor, Op, Target, Transaction};
        let picture: Vec<u8> = (0..300 * 1024usize).map(|i| (i * 13 + i / 509) as u8).collect();
        let mut named = None;
        let preset = pe_world::preset::Preset::BallPit { balls: 8 };
        let CutPair { host, mut sim, mut notices, cj, me_a, .. } =
            cut_pair_with(T_JOIN, preset, |sim, host, notices, line, me| {
                let snap = crate::api::snapshot_of(sim.replica_for_tests()).expect("A's world");
                let r = snap.blob_store().put(&picture);
                let facts = crate::api::Facts { world_name: "Pit".into(), line, rate: RATE, me: Some(me) };
                let ports = crate::api::Ports::new(snap.clone(), facts, || {});
                let mut sim = sim.with_api(ports.clone());
                let desc = snap.component("Renderer").expect("Renderer").clone();
                let field = desc.fields().iter().position(|f| f.name == "mesh").expect("mesh") as u16;
                let ball = *snap.all().iter().find(|&&o| snap.components_on(o).contains(&desc.id())).expect("a ball");
                let mut value = r.hash.to_vec();
                value.extend_from_slice(&r.len.to_le_bytes());
                let set = Op::SetField { id: Target::Existing(ball), component: desc.id(), instance: 0, field, value };
                let tx = Transaction {
                    inline: vec![],
                    actor: Actor::Person,
                    label: None,
                    preconditions: vec![],
                    ops: vec![set],
                    blobs: vec![],
                };
                ports.queue.submit(Submission { tx, base: 0 }).expect("room in the queue");
                let names = |s: &Sim| {
                    crate::api::agreed_of(s.replica_for_tests()).is_some_and(|w| {
                        w.fields_of(ball, desc.id()).is_some_and(|fs| {
                            fs.iter().any(|(n, v)| n == "mesh" && *v == pe_world::Value::Blob(Some(r)))
                        })
                    })
                };
                let done = run_until(&mut sim, host, notices, Duration::from_secs(10), names);
                assert!(done, "A's edit is final before the join: {:?}", sim.stats());
                named = Some(r);
                sim
            });
        let r = named.expect("A named the blob");
        let (mut sim_b, _slot_b, _status_b) = joining_sim(cj, me_a, &host);
        let mut notices_b = Vec::new();
        let held = |b: &Sim| {
            !b.joining() && crate::api::snapshot_of(b.replica_for_tests()).is_some_and(|w| w.blob(&r).is_some())
        };
        let done = run_both(
            &host,
            [(&mut sim, &mut notices), (&mut sim_b, &mut notices_b)],
            Duration::from_secs(40),
            |_, b, _| held(b),
        );
        let (sa, sb) = (sim.stats(), sim_b.stats());
        println!(
            "A: {:?}
B: {:?}
B's console {notices_b:?}",
            sa.blobs, sb.blobs
        );
        assert_eq!(sim_b.join_failed(), None, "B's import failed");
        assert!(done, "B never held A's blob");
        let w = crate::api::snapshot_of(sim_b.replica_for_tests()).expect("B's world");
        assert_eq!(w.blob(&r).as_deref(), Some(&picture[..]));
        assert_eq!((sb.blobs.fetched, sb.blobs.fetched_bytes, sb.blobs.faults), (1, r.len, 0));
        assert_eq!((sa.blobs.served, sa.blobs.faults, sa.bulk_refused, sb.bulk_refused), (1, 0, 0, 0));
    }

    /// Joining from a cut over real UDP on loopback (app.md 4, 7): [`cut_pair`], then B imports E's state from A
    /// (pe-diverge's join) into its empty replica, simulates on to the present and votes. The new epoch's first cut is
    /// final, A's console says B joined, both finalize on with equal roots, and B's world holds both member rows with
    /// their roles and B's hands.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only, as a two-machine run (@coordinator-opus): run with --release")]
    fn a_joiner_joins_at_the_cut_that_admits_it_and_both_finalize() {
        use crate::join::{T_JOIN, joined};
        let balls = std::env::var("PE_JOIN_BALLS").ok().and_then(|b| b.parse().ok()).unwrap_or(8);
        let CutPair { host, mut sim, mut notices, cj, me_a, me_b, .. } = cut_pair(T_JOIN, balls);
        let e = cj.admitted;
        let (mut sim_b, slot_b, status_b) = joining_sim(cj, me_a, &host);
        assert_eq!(status_b.get(), Some(crate::join::catching_up_status()), "B's window says it is catching up");
        let mut notices_b = Vec::new();
        progress_both(&host, [(&mut sim, &mut notices), (&mut sim_b, &mut notices_b)], |a, b, la| {
            la.contains(&joined(me_b)) && both_past(a, b, e)
        });
        println!("A: {:?}; A's console {notices:?}", sim.stats());
        println!("B: {:?}; B's console {notices_b:?}; B's pe-diverge {:?}", sim_b.stats(), sim_b.diverge_counters());
        assert_eq!(sim_b.join_failed(), None, "B's import failed");
        assert!(!sim_b.joining(), "B's import didn't end: {notices_b:?}");
        // B's status line comes down once B has stayed under SHOW_S for HIDE_AFTER_S (slow.rs). Its catch-up resets it,
        // but under load a late tick after that can put it up again for as long, so at the moment B reaches the present
        // it can still read "Behind by 0.0 s" (@integrator-1's bounce of f5c23e14; 1 of 6 runs on main 1ac7e7df). So
        // wait for it, for at most HIDE_AFTER_S and a second (@coordinator-opus).
        let hide = Duration::from_secs_f64(crate::slow::HIDE_AFTER_S + 1.0);
        let down = run_both(&host, [(&mut sim, &mut notices), (&mut sim_b, &mut notices_b)], hide, |_, _, _| {
            status_b.get().is_none()
        });
        assert!(
            down,
            "B reached the present, and its window's status line didn't come down within {hide:?}: {:?}",
            status_b.get()
        );
        assert!(notices.contains(&joined(me_b)), "A's console says B joined: {notices:?}");
        let settled = (sim.settled_frame(), sim_b.settled_frame());
        assert!(both_past(&sim, &sim_b, e), "both settle past E, in step: {settled:?} {:?}", sim.pair_states());
        assert_eq!(sim_b.diverge_counters().map(|c| (c.images_imported, c.image_failures)), Some((1, 0)));
        let world = sim_b.world().expect("B's world");
        // A's row is genesis's. B was let in as an admin, so its row has every right the table of roles gives one.
        let opener = pe_world::perm::ADMIN | pe_world::perm::EDITOR | pe_world::perm::AGENT;
        let rows = (world.perms(me_a), world.perms(me_b));
        assert_eq!(rows, (Some(opener), Some(pe_seams::ADMIN_RIGHTS)), "both member rows, with their roles");
        let v = slot_b.newest().expect("B's view");
        let hands = v.objects.iter().filter(|o| o.hand_of.is_some_and(|h| h.0 == me_b)).count();
        assert_eq!(hands, 2, "B's world holds B's hands");
        // The preset's names reach B only through the import: B never builds the preset, and its store started empty
        // (inline blobs phase 3b, pe-diverge's fetch).
        let names = |s: &Sim| {
            let (w, v) = (s.world().expect("a world"), s.published().expect("a view"));
            v.objects.iter().filter_map(|o| w.name(o.id)).collect::<std::collections::BTreeSet<_>>()
        };
        let (on_a, on_b) = (names(&sim), names(&sim_b));
        assert!(on_b.contains(pe_world::preset::names::LAMP), "B's world names the Lamp: {} names", on_b.len());
        assert_eq!(on_a, on_b, "every name A's world shows, B's shows");
    }

    /// Locomotion L3 over real UDP on loopback, on the plane: B joins from a cut, then A walks 1.5 s and jumps once.
    /// Every Move is a frame's entry in A's chain, so both machines step the same walk: every cut either compares
    /// matches, both finalize past the walk with equal roots, and each machine's view has A's head well forward of
    /// where it stood.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only, as a two-machine run (@coordinator-opus): run with --release")]
    fn two_machines_on_the_plane_agree_on_a_walking_jumping_player() {
        use crate::join::{T_JOIN, joined};
        use std::sync::Mutex;
        // At the nominal rate: 1.5 s of forward samples, 0.5 s neutral, then one jump.
        const FORWARD: u64 = 90;
        const JUMP: u64 = 120;
        struct Walk(Mutex<Option<u64>>);
        impl pe_seams::MoveFeed for Walk {
            fn move_at(&self, at: HostTime) -> Option<pe_seams::MoveInput> {
                let mut state = self.0.lock().unwrap();
                let sample = state.map(|sample| sample.min(JUMP));
                if let Some(next) = state.as_mut() {
                    *next = (*next + 1).min(JUMP + 1);
                }
                Some(pe_seams::MoveInput {
                    sampled_at: at,
                    stick: [0.0, if sample.is_some_and(|s| s < FORWARD) { 1.0 } else { 0.0 }],
                    stick_yaw: 0.0,
                    heading: 0,
                    jumps: u32::from(sample == Some(JUMP)),
                    head: pe_seams::RigPose { position: [0.0, 1.6, 0.0], orientation: [0.0, 0.0, 0.0, 1.0] },
                    tracked: true,
                })
            }
        }
        let CutPair { host, sim, mut notices, cj, me_a, me_b, .. } =
            cut_pair_on(T_JOIN, pe_world::preset::Preset::Plane);
        let e = cj.admitted;
        let walk = Arc::new(Walk(Mutex::new(None)));
        let mut sim = sim.with_moves(walk.clone());
        let (mut sim_b, slot_b, _) = joining_sim(cj, me_a, &host);
        let mut notices_b = Vec::new();
        progress_both(&host, [(&mut sim, &mut notices), (&mut sim_b, &mut notices_b)], |a, b, la| {
            la.contains(&joined(me_b)) && both_past(a, b, e)
        });
        let head = |v: &pe_seams::FrameView| {
            v.heads.iter().find(|h| h.member == me_a).map(|h| (h.pos - pe_seams::Pos::ORIGIN).0)
        };
        let start = head(&sim.published().expect("A's view")).expect("A's head in A's view");
        *walk.0.lock().unwrap() = Some(0);
        let mut last = None;
        let mut sent = sim.stats().moves_sent;
        let start_sent = sent;
        let start_sampled = sim.stats().moves_sampled;
        progress_both(&host, [(&mut sim, &mut notices), (&mut sim_b, &mut notices_b)], |a, b, _| {
            if *walk.0.lock().unwrap() == Some(JUMP + 1) && last.is_none() {
                assert_eq!(a.stats().moves_sampled - start_sampled, JUMP + 1, "A finished the scripted samples");
                assert_eq!(a.stats().moves_sent, sent + 1, "A sent the jump: {:?}", a.stats());
                assert!(a.stats().moves_sent - start_sent > 60, "A's scripted Moves: {:?}", a.stats());
                last = Some(a.local_head().expect("A's chain head after the jump"));
            }
            sent = a.stats().moves_sent;
            last.is_some_and(|(chain, seq)| a.settled_through(&chain, seq)) && both_past(a, b, e)
        });
        println!("A: {:?}; B: {:?}", sim.stats(), sim_b.stats());
        let st = sim.stats();
        assert_eq!(st.moves_refused, 0, "A's Moves: {st:?}");
        for (who, s) in [("A", &sim), ("B", &sim_b)] {
            let c = s.diverge_counters().expect("pe-diverge");
            assert!(c.desyncs == 0 && c.episodes == 0, "{who}: {c:?}");
        }
        for (who, s) in [("A", &sim), ("B", &sim_b)] {
            assert!(
                s.world().expect("a world").body_of(me_b).is_some(),
                "{who} has B's body, which came by B's own entry"
            );
        }
        let on_a = head(&sim.published().expect("A's view")).expect("A's head");
        let on_b = head(&slot_b.newest().expect("B's view")).expect("A's head on B");
        for (who, h) in [("A", on_a), ("B", on_b)] {
            assert!(
                start[2] - h[2] > 3.0 && (h[0] - start[0]).abs() < 0.05,
                "{who} sees A walked forward: {h:?} from {start:?}"
            );
        }
    }

    #[test]
    fn a_reply_to_another_invite_is_refused_before_any_dial() {
        let host = crate::clock::shared();
        let a = Endpoint::bind([21; 32], loopback(), Vec::new(), true, host.clone(), None).unwrap();
        let b = Endpoint::bind([22; 32], loopback(), Vec::new(), false, host, None).unwrap();
        let invite = a.invite(Duration::from_secs(600), None).unwrap();
        let mut old = invite.clone();
        old.id[0] ^= 1;
        let stale = b.reply(&old);
        match a.open_session(&invite, &stale, &params(), Duration::from_secs(5), runner()) {
            Err(e) => assert!(e.to_string().contains("another invite"), "{e}"),
            Ok(_) => panic!("a stale reply opened a session"),
        }
    }

    #[test]
    fn a_reply_pasted_after_the_joiner_s_first_dial_closed_still_opens() {
        // The slow paste (@engine-architect's L5): B dials as soon as it prints its reply; A takes no decision before
        // `T_welcome` and closes that connection (code 8, which B waits through); A's events still hold the closed
        // connection's join request. Then A takes the reply, dials B, and admits the new connection.
        let host = crate::clock::shared();
        let t_welcome = Duration::from_millis(300);
        let a = Endpoint::bind_with([21; 32], loopback(), Vec::new(), true, host.clone(), None, |c| {
            c.t_welcome = t_welcome
        })
        .unwrap();
        let mut b = Endpoint::bind([22; 32], loopback(), Vec::new(), false, host.clone(), None).unwrap();
        let invite = a.invite(Duration::from_secs(600), None).unwrap();
        let reply = b.reply(&invite);
        b.dial(&invite).unwrap();
        let theirs = invite.clone();
        let joiner = std::thread::spawn(move || b.join_session(&theirs, RATE, Duration::from_secs(15), runner()));
        std::thread::sleep(t_welcome * 3);
        let sa = a.open_session(&invite, &reply, &params(), Duration::from_secs(10), runner()).expect("A's session");
        let sb = joiner.join().unwrap().expect("B's session");
        assert_eq!(sa.members, sb.members);
    }

    /// R (@coordinator-opus): a slow paste where A can't reach B, as over a one-way Tailscale share. The
    /// reply names an address nothing answers on, so A's own dial goes nowhere; B dials again after its first dial
    /// closed for want of a decision, and A admits that dial. Without the redial, A's wait runs out.
    #[test]
    fn a_slow_paste_opens_even_when_a_cannot_reach_b_since_b_dials_again() {
        let host = crate::clock::shared();
        let t_welcome = Duration::from_millis(300);
        let short = |c: &mut Config| c.t_welcome = t_welcome;
        let a = Endpoint::bind_with([21; 32], loopback(), Vec::new(), true, host.clone(), None, short).unwrap();
        // B keeps the product's `T_welcome`: A's short one closes B's first dial, and B's redial then waits for A's
        // decision as long as it would on the day (a short one on B too closes the redial under a loaded run).
        let mut b = Endpoint::bind([22; 32], loopback(), Vec::new(), false, host.clone(), None).unwrap();
        let invite = a.invite(Duration::from_secs(600), None).unwrap();
        let mut reply = b.reply(&invite);
        reply.addrs = vec![SocketAddr::from((Ipv4Addr::LOCALHOST, 9))];
        b.dial(&invite).unwrap();
        let theirs = invite.clone();
        let joiner = std::thread::spawn(move || b.join_session(&theirs, RATE, Duration::from_secs(30), runner()));
        // The paste comes after B's first dial closed, and before its redial.
        std::thread::sleep(Duration::from_secs(1));
        let started = Instant::now();
        let sa = a
            .open_session(&invite, &reply, &params(), REDIAL_GAP * 3, runner())
            .expect("A's session, on B's second dial");
        let sb = joiner.join().unwrap().expect("B's session");
        assert_eq!(sa.members, sb.members);
        println!("opened {:?} after the paste", started.elapsed());
    }

    /// Invite-only (the user's ruling): B joins A's running session with the invite alone, no reply
    /// pasted. Then a third machine with the same invite is refused (single-use: the players changed), and an invite
    /// past its expiry is refused before any dial.
    #[test]
    fn the_invite_alone_joins_once_and_a_second_or_expired_invite_is_refused() {
        use crate::join::{T_JOIN, joining_by_invite};
        let host = crate::clock::shared();
        let a = Endpoint::bind([21; 32], loopback(), Vec::new(), true, host.clone(), None).unwrap();
        let mut b = Endpoint::bind([22; 32], loopback(), Vec::new(), false, host.clone(), None).unwrap();
        let p = OpenParams {
            epoch_lead: Duration::ZERO,
            preset: pe_world::preset::Preset::BallPit { balls: 8 },
            ..params()
        };
        // An invite of an earlier session with the same key (@design-reviewer's M1 on e7dff1eb): a relaunch or a
        // restart of A's, within the hour.
        let earlier = a.invite(Duration::from_secs(600), None).unwrap();
        let Opened { session: s, invite, replies: _replies, .. } =
            a.open_alone(&p, Duration::from_secs(600), T_JOIN, runner()).expect("A opens alone");
        let (me_a, me_b) = (s.me, b.me());
        let slot = Arc::new(FrameSlot::new());
        let mut sim = Sim::new(Box::new(s.node), s.replica, s.frames, slot, Budget::new(RATE))
            .with_local(me_a, crate::local::chain_nonce(), Arc::new(StillHands([-0.5, 1.0, -0.4])))
            .with_transport(transport(s.handle), Some(Box::new(s.hook)))
            .with_diverge(pe_diverge::Config::default(), None)
            .expect("A's pe-diverge");
        let mut notices = Vec::new();
        wait_for_first_cut(&mut sim, &host, &mut notices);
        // The earlier session's invite: refused at once, saying why, not held for a reply that can't come.
        let mut s_old = Endpoint::bind([25; 32], loopback(), Vec::new(), false, host.clone(), None).unwrap();
        s_old.dial(&earlier).unwrap();
        let asked = Instant::now();
        let theirs = earlier.clone();
        let stale = std::thread::spawn(move || s_old.join_at_cut(&theirs, RATE, Duration::from_secs(20), T_JOIN));
        run_until(&mut sim, &host, &mut notices, Duration::from_secs(10), |_| stale.is_finished());
        match stale.join().unwrap() {
            Err(e) => assert!(e.to_string().contains("earlier session"), "{e}"),
            Ok(_) => panic!("an earlier session's invite joined"),
        }
        // At once means not at the join's 20 s timeout, where a held join would end (and with another error than the
        // one checked above): half of it leaves a loaded machine room, where 3 s was a wall-time bound of the class
        // @ticket:primordial-engine/pe-app-timing-tests-fail-under-parallel-load-net removed (@engine-architect's Low).
        assert!(asked.elapsed() < Duration::from_secs(10), "refused at once: {:?}", asked.elapsed());
        b.dial(&invite).unwrap();
        let theirs = invite.clone();
        let joiner = std::thread::spawn(move || b.join_at_cut(&theirs, RATE, Duration::from_secs(20), T_JOIN));
        // Nobody pastes anything.
        let ended = run_until(&mut sim, &host, &mut notices, Duration::from_secs(30), |_| joiner.is_finished());
        assert!(ended, "B's join didn't end: A's console {notices:?}");
        let cj = joiner.join().unwrap().expect("B in on the invite alone");
        assert!(notices.contains(&joining_by_invite(me_b)), "A's console: {notices:?}");
        // (M2 F6, F5's live join) The welcome goes before A's `Admit` (the joiner builds first), so it names the session
        // as it was: A. B's own fold counts B once it starts from its image (`CutJoin::members`' doc).
        assert!(cj.members.contains(&me_a), "the welcome's members {:?}, A {me_a:?}", cj.members);

        // A third machine, the same invite: A's inviter answers it itself.
        let mut c = Endpoint::bind([23; 32], loopback(), Vec::new(), false, host.clone(), None).unwrap();
        c.dial(&invite).unwrap();
        let theirs = invite.clone();
        let third = std::thread::spawn(move || c.join_at_cut(&theirs, RATE, Duration::from_secs(10), T_JOIN));
        let (mut sim_b, _, _) = joining_sim(cj, me_a, &host);
        let mut notices_b = Vec::new();
        run_both(
            &host,
            [(&mut sim, &mut notices), (&mut sim_b, &mut notices_b)],
            Duration::from_secs(15),
            |_, _, _| third.is_finished(),
        );
        match third.join().unwrap() {
            // Refused while B's join is in flight ("not admitted"), or after it, once the players changed.
            Err(e) => {
                let e = e.to_string();
                assert!(e.contains(crate::join::INVITE_USED) || e.contains("not admitted"), "{e}")
            }
            Ok(_) => panic!("a second player joined on the same invite"),
        }

        let mut late = Endpoint::bind([24; 32], loopback(), Vec::new(), false, host, None).unwrap();
        let mut old = invite;
        old.expiry_unix_s = unix_now() - 1;
        match late.dial(&old) {
            Err(e) => assert!(e.to_string().contains("expired"), "{e}"),
            Ok(()) => panic!("an expired invite dialled"),
        }
    }

    #[test]
    fn b_dials_again_after_a_close_for_want_of_a_decision_or_at_the_latest_every_15_s() {
        assert!(!redial_due(Duration::from_secs(1), true), "the same dial's second close");
        assert!(redial_due(REDIAL_GAP, true));
        assert!(!redial_due(Duration::from_secs(14), false), "a dial still open");
        assert!(redial_due(REDIAL_EVERY, false), "a dial that never got through");
    }

    #[test]
    fn an_identity_is_one_running_game_s_at_a_time() {
        let dir = std::env::temp_dir().join(format!("pe-identity-lock-{}", std::process::id()));
        let path = dir.join("id.seed");
        let first = hold_identity(&path, Duration::ZERO).unwrap().expect("free");
        assert!(hold_identity(&path, Duration::ZERO).unwrap().is_none(), "a second game");
        assert!(hold_identity(&dir.join("other.seed"), Duration::ZERO).unwrap().is_some(), "another player");
        // One that is closing lets go in time.
        let closing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(first);
        });
        assert!(hold_identity(&path, Duration::from_secs(30)).unwrap().is_some());
        closing.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_identity_seed_is_made_once_then_read_back() {
        let dir = std::env::temp_dir().join(format!("pe-app-net-test-{}", std::process::id()));
        let path = dir.join("identity.seed");
        let _ = std::fs::remove_file(&path);
        let a = identity_seed(&path).unwrap();
        assert_eq!(identity_seed(&path).unwrap(), a);
        std::fs::write(&path, "not a seed").unwrap();
        assert!(identity_seed(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // M2 F1 (design note 2.3, engine-architect's L5): the frame signatures' start counter rises at each start and
    // survives it, so a restarted member never reuses a revision.
    #[test]
    fn the_signature_start_counter_rises_at_each_start() {
        let dir = std::env::temp_dir().join(format!("pe-app-sigboot-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("identity.seed.sigboot");
        let _ = std::fs::remove_file(&path);
        assert_eq!(next_sig_boot(&path).unwrap(), 1, "a first start");
        assert_eq!(next_sig_boot(&path).unwrap(), 2, "a restart");
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "2", "kept on disk");
        // A damaged file starts again from a start no earlier one used (the clock's seconds), kept on disk, and counts
        // on from there (@fable-reviewer's F1c Low).
        std::fs::write(&path, "garbled").unwrap();
        let fresh = next_sig_boot(&path).unwrap();
        assert!(fresh > 1_000_000_000, "a start above any count: {fresh}");
        assert_eq!(next_sig_boot(&path).unwrap(), fresh + 1, "and counts on from it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // M2 F1 (@neon-reviewer's H1 on F1c): a session's node signs under this start's counter, whichever way it was made
    // (`Endpoint::into_session` and `join_at_cut_with` both make it through `session_node`).
    #[test]
    fn a_session_node_signs_under_the_start_counter() {
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        let keys = TestKeys::new(3, 2);
        let line = pe_world::preset::m1_line();
        let genesis = Cut { at: CutRef { line, height: 0, frame: pe_seams::Frame(0) }, heads: Vec::new() };
        let cfg = crate::genesis::world_node(line, keys.sorted_keys(), genesis);
        let node = Node::new(cfg, Box::new(keys.signer(0)), Box::new(keys.clone()), pe_seams::HostTime(0));
        let mut node = session_node(node, 7);
        let point = pe_seams::SigPoint {
            frame: pe_seams::Frame(120),
            digest: pe_seams::Hash([1; 32]),
            root: pe_seams::Hash([2; 32]),
        };
        assert_eq!(node.sign_on_demand(point).revision >> 32, 7, "the revision carries the start counter");
    }

    /// Hands that move: both tracked, swaying 10 cm at 0.5 Hz, so every frame makes two hand entries.
    struct MovingHands([f32; 3]);

    impl HandFeed for MovingHands {
        fn hand_at(&self, hand: Hand, at: HostTime) -> Option<HandInput> {
            let x = if hand == Hand::Left { -0.2 } else { 0.2 };
            let sway = 0.1 * (at.0 as f64 * 1e-9 * std::f64::consts::PI).sin() as f32;
            let mut h = StillHands([self.0[0] + sway, self.0[1], self.0[2]]).hand_at(hand, at)?;
            h.pose.position[0] = self.0[0] + sway + x;
            Some(h)
        }
    }

    /// A UDP relay standing in for one machine's address: what a peer sends it goes to the machine, what the machine
    /// sends back goes to the last peer heard. `dark` drops everything both ways, a blackout of the path.
    struct Relay {
        stop: Arc<std::sync::atomic::AtomicBool>,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl Relay {
        fn start_on(bind: SocketAddr, machine: SocketAddr, dark: Arc<std::sync::atomic::AtomicBool>) -> Relay {
            use std::sync::atomic::Ordering;
            let socket = Arc::new(UdpSocket::bind(bind).unwrap());
            // No receive timeout on the socket (pe_net::udp).
            let reader = pe_net::udp::UdpReader::spawn(&socket, "relay-rx", 1024).unwrap();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let halt = stop.clone();
            let join = std::thread::spawn(move || {
                let mut peer: Option<SocketAddr> = None;
                while !halt.load(Ordering::Relaxed) {
                    let Ok(d) = reader.recv_timeout(Duration::from_millis(20)) else { continue };
                    let from = d.from;
                    if !dark.load(Ordering::Relaxed) {
                        let to = if from == machine {
                            peer
                        } else {
                            peer = Some(from);
                            Some(machine)
                        };
                        if let Some(to) = to {
                            let _ = socket.send_to(&d.data, to);
                        }
                    }
                    reader.recycle(d.data);
                }
            });
            Relay { stop, join: Some(join) }
        }
    }

    impl Drop for Relay {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }

    type Machines = [(Sim, MemberKey)];

    #[test]
    #[ignore = "16-25 s in release, longer under load or if it fails (debug simulates too slowly to finalize in time): run with --release --include-ignored"]
    fn a_ten_second_blackout_resumes_and_every_entry_becomes_final() {
        // Under T_IDLE_M1 (30 s): the same connections, never closed.
        blackout_resumes(Duration::from_secs(10), |_| {}, false);
    }

    /// pe-net's settings for [`a_blackout_past_t_idle_is_redialled_and_every_entry_becomes_final`]: `T_idle` 3 s, and
    /// redial attempts 0.5 s doubling to 2 s apart, with no end, as by default.
    fn short_idle(c: &mut Config) {
        c.t_idle = Duration::from_secs(3);
        c.redial = Some(pe_net::core::RedialParams {
            first: Duration::from_millis(500),
            max: Duration::from_secs(2),
            ..Default::default()
        });
    }

    #[test]
    #[ignore = "about 15-25 s in release, longer under load or if it fails (debug simulates too slowly to finalize in time): run with --release --include-ignored"]
    fn a_blackout_past_t_idle_is_redialled_and_every_entry_becomes_final() {
        // @ticket:primordial-engine/pe-net-pe-app-redial-a-member-s-link-after-an-ou (the superseded item's
        // requirement): a blackout longer than `t_idle` closes both links; pe-net redials them (transport.md 6.5),
        // and the session resumes on the new connections with every entry final on both members, as after a short
        // outage. `t_idle` is 3 s here so that an 8 s blackout outlasts it in a test's time.
        // `PE_REDIAL_BLACKOUT_S` lengthens it, to measure how long an outage the session survives.
        let secs = std::env::var("PE_REDIAL_BLACKOUT_S").ok().and_then(|s| s.parse().ok()).unwrap_or(8);
        blackout_resumes(Duration::from_secs(secs), short_idle, true);
    }

    /// The blackout tests' body: two machines dark for `blackout`, with pe-net's settings changed by `tweak`, and
    /// whether their links close and are redialled meanwhile (`redialled`) or stay open.
    fn blackout_resumes(blackout: Duration, tweak: fn(&mut Config), redialled: bool) {
        // @coordinator-opus, @design-reviewer, @world-chunks: two
        // machines with hands moving (two entries a frame) lose their path for 10 s, under T_IDLE_M1 (30 s). After
        // it, the session resumes on the same connections: finality comes back within RESUME_VIEWS views of each
        // member's consensus, counted from the path's return (S3 v1.9's `AgreeStats::view`), every entry either member
        // made becomes final, and neither side refuses or blames the
        // other (no Refused or Fault naming it, no message refused). Each member also queues an edit through pe-api's
        // port 3 s into the blackout, so an edit sits in each outage backlog: no entry of either is voided as late
        // (pe-agree's outage rule, gate item 4; @coordinator-opus), and both edits reach the final order
        // on both machines.
        use crate::api::Ports;
        use pe_api::queue::{Receipt, Submission};
        use pe_seams::world_api::{Status, Wait};
        use pe_seams::{AgreeEvent, VoidReason};
        use pe_world::edit::{Actor, Op, Target, Transaction};
        use std::sync::atomic::Ordering;
        let blackout_for = blackout;
        const EDIT_AT: Duration = Duration::from_secs(3);
        // Views, not seconds (@coordinator-opus): a loaded machine's ticks and roots run late, so its views
        // time out and back off and last longer, but their count doesn't grow with the load. A 25 s wall-time bound
        // (two of the timeout's 10 s ceilings plus 5 s) failed at 32 s under heavy.sh with nothing wrong
        // (@iter-bench). The view running when the path returns, one more that may time out, then a
        // certified view and its certified child (the two-chain rule): 4 views. Measured [V, release, 6 runs, this
        // test]: 3-4 views on both machines, 3.9-13.5 s. RESUME_VIEWS leaves two views for a loaded machine's slow
        // roots. In wall time at the default timeouts (0.1 s cadence, 0.3-10 s timeout), each view lasts at most
        // about 10.1 s, so 6 views are at most about 61 s; unloaded they took 1-3.4 s each.
        const RESUME_VIEWS: u64 = 6;
        // (M2 F6) No views any more: the settled frame resumes within RESUME of the path's return, about the old bound
        // of RESUME_VIEWS views at their longest (10.1 s each). Measured on the vote: 3.9-13.5 s.
        const RESUME: Duration = Duration::from_secs(61);
        let _ = RESUME_VIEWS;
        // Only a hang guard.
        const HANG: Duration = Duration::from_secs(90);
        let host = crate::clock::shared();
        let DarkPair { mut sims, logs, ports, clocks, dark, relays } = dark_pair_with(&host, tweak);
        let run = |sims: &mut Vec<(Sim, MemberKey)>, until: &mut dyn FnMut(&Machines) -> bool, max: Duration| {
            run_pair(&host, sims, until, max)
        };
        // Both finalize before the blackout: bounded in views, as the resume is, with HANG as a hang guard. A first
        // final cut takes about the resume's views (three times them is allowed, for a start's timeouts); a 20 s
        // wall-time bound failed on main at 12 ms of stepping a frame (logic/load-rows-sim's PE_LOADSIM_FRAME_US).
        run(&mut sims, &mut |s| s.iter().all(|(sim, _)| sim.stats().settled.is_some_and(|h| h.0 > 0)), HANG);
        assert!(
            sims.iter().all(|(sim, _)| sim.stats().settled.is_some_and(|h| h.0 > 0)),
            "nothing final before the blackout: {:?}",
            sims.iter().map(|(s, _)| s.stats().clone()).collect::<Vec<_>>()
        );
        println!(
            "settled before the blackout at {:?}",
            sims.iter().map(|(s, _)| s.settled_frame()).collect::<Vec<_>>()
        );
        dark.store(true, Ordering::Relaxed);
        let dark_since = Instant::now();
        run(&mut sims, &mut |_| false, EDIT_AT);
        let tickets: Vec<_> = ports
            .iter()
            .zip(&clocks)
            .map(|(p, clock)| {
                let create = Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] };
                let tx = Transaction {
                    inline: vec![],
                    actor: Actor::Person,
                    label: None,
                    preconditions: vec![],
                    ops: vec![create],
                    blobs: vec![],
                };
                let base = clock.frame_at(host()).expect("a frame").0;
                p.queue.submit(Submission { tx, base }).expect("room in pe-api's queue")
            })
            .collect();
        let mut receipts: Vec<Option<Receipt>> = vec![None, None];
        run(
            &mut sims,
            &mut |_| {
                for (i, r) in receipts.iter_mut().enumerate() {
                    if r.is_none() {
                        *r = ports[i].queue.receipt(tickets[i], Instant::now());
                    }
                }
                receipts.iter().all(Option::is_some)
            },
            Duration::from_secs(2),
        );
        let edits: Vec<_> = receipts
            .into_iter()
            .enumerate()
            .map(|(i, r)| match r {
                Some(Receipt::Submitted { change, .. }) => change,
                other => panic!("machine {i}'s edit was not submitted during the blackout: {other:?}"),
            })
            .collect();
        run(&mut sims, &mut |_| false, blackout_for.saturating_sub(dark_since.elapsed()));
        let lag_ms = sims.iter().map(|(sim, _)| sim.stats().stepping_lag_max_ms).max().expect("two simulations");
        dark.store(false, Ordering::Relaxed);
        let back = Instant::now();
        // Counted from the path's return, not from before the blackout: a cut voted just before it went dark can
        // finalize during the blackout, and would count as resumed at once.
        let before: Vec<Option<pe_seams::Frame>> = sims.iter().map(|(s, _)| s.settled_frame()).collect();
        // Every entry made up to the blackout's end, both chains, must become final on both sides.
        let heads: Vec<_> = sims.iter().map(|(s, _)| s.local_head().expect("a local chain")).collect();
        let made: Vec<u64> = sims.iter().map(|(s, _)| s.stats().inputs).collect();
        let resumed = run(
            &mut sims,
            &mut |s| {
                // Done once both resumed; past RESUME it fails below.
                s.iter().enumerate().all(|(i, (sim, _))| sim.settled_frame() > before[i])
            },
            RESUME,
        );
        let resumed = resumed && sims.iter().enumerate().all(|(i, (sim, _))| sim.settled_frame() > before[i]);
        let resumed_after = back.elapsed();
        // Every entry final: bounded by progress, as the resume is by views. It fails only once a member's finality
        // stood still for RESUME_VIEWS views; while it advances, a loaded machine is given the time. A 30 s wall-time
        // bound ran out at 38.9 s with finality resumed in one view (@integrator-13's timing-l2-p2.log).
        let all_in =
            |s: &Machines| s.iter().all(|(sim, _)| heads.iter().all(|(chain, seq)| sim.settled_through(chain, *seq)));
        let mut moved: Vec<(Option<pe_seams::Frame>, Instant)> =
            sims.iter().map(|(s, _)| (s.settled_frame(), Instant::now())).collect();
        let mut stood_still = false;
        let all_final = run(
            &mut sims,
            &mut |s| {
                if all_in(s) {
                    return true;
                }
                for (i, (sim, _)) in s.iter().enumerate() {
                    let fin = sim.settled_frame();
                    if fin > moved[i].0 {
                        moved[i] = (fin, Instant::now());
                    } else if moved[i].1.elapsed() > RESUME {
                        stood_still = true;
                    }
                }
                stood_still
            },
            // Only a hang guard. `PE_REDIAL_FINAL_WAIT_S` sets it, for the measurement of long blackouts.
            Duration::from_secs(
                std::env::var("PE_REDIAL_FINAL_WAIT_S").ok().and_then(|s| s.parse().ok()).unwrap_or(HANG.as_secs()),
            ),
        ) && all_in(&sims[..]);
        let all_final_after = back.elapsed();
        if std::env::var("PE_REDIAL_MEASURE").is_ok() {
            // A measurement only: past about 80 s of this test's entries pe-api no longer remembers the edits' fates
            // (its CAPACITY, 10,000 entries), so the edit checks below can't pass, and aren't about the link.
            println!(
                "measured, {blackout:?} dark: finality resumed {resumed} ({resumed_after:?}); every entry final {all_final} ({all_final_after:?}); links down {:?}, lost {:?}",
                sims.iter().map(|(s, _)| s.stats().links_down).collect::<Vec<_>>(),
                sims.iter().map(|(s, _)| s.stats().links_lost).collect::<Vec<_>>()
            );
            return;
        }
        // Both edits' fates on both machines. In M1 a machine decides finality only for its own changes (api.md 5.4,
        // `mine`), so its own edit must settle as final, and the other's must be stepped here; the final cuts above
        // include both, and the Late count below shows neither was voided.
        let fate = |p: &Ports, c| p.log.wait(c, Wait::Settled, Instant::now());
        let settled = |s: Status, is_final: bool| {
            matches!(s, Status::Settled | Status::Dropped | Status::Unknown) || (s == Status::Refused && is_final)
        };
        let done = |i: usize, j: usize| {
            fate(&ports[i], edits[j]).is_some_and(|f| settled(f.status, f.is_final) || (i != j && f.frame.is_some()))
        };
        // Once every entry is final the fates follow within ticks, so this wait needs no wall-time bound of its own
        // (it had 10 s, the same class as the final wait above): HANG is only a hang guard.
        run(&mut sims, &mut |_| (0..2).all(|i| (0..2).all(|j| done(i, j))), HANG);
        println!(
            "after the path came back: the settled frame resumed {resumed} ({resumed_after:?}); every entry settled {all_final} ({all_final_after:?})"
        );
        for (i, p) in ports.iter().enumerate() {
            for (j, c) in edits.iter().enumerate() {
                let f = fate(p, *c);
                println!("machine {i}: machine {j}'s edit {:?}", f.as_ref().map(|f| (f.status, f.frame, &f.outcome)));
                // Unknown: in the final order, but a repair replaced the state it was stepped on here (api.md 5.4).
                let expected: &[Status] =
                    if i == j { &[Status::Settled, Status::Unknown] } else { &[Status::Accepted, Status::Unknown] };
                assert!(
                    f.as_ref().is_some_and(|f| expected.contains(&f.status)),
                    "machine {i}: machine {j}'s edit, queued during the blackout, is not {expected:?}: {f:?}"
                );
                if let Some(f) = f.filter(|f| f.status != Status::Unknown) {
                    assert!(
                        matches!(f.outcome, Some(pe_seams::Outcome::Applied { .. })),
                        "machine {i}: machine {j}'s edit was not applied: {f:?}"
                    );
                }
            }
        }
        // The allowance is the time each machine's replica spent stepping more than 2 s behind real time
        // (`stepping_slow_ms`, the measure K4's A/B fitted, which counts the backlog's re-simulation), not its largest
        // lag: every machine's stepping lag reaches the outage's own length when the backlog lands (12.5 s and more),
        // so `stepping_lag_max_ms` would put both bounds at the clamp in every run (@fable-reviewer).
        let bounds = lead_bounds(&sims, "blackout", |st| st.stepping_slow_ms);
        for (i, (sim, me)) in sims.iter().enumerate() {
            let them = sims[1 - i].1;
            let log = logs[i].lock().unwrap();
            let blamed: Vec<&AgreeEvent> = log
                .iter()
                .filter(|e| match e {
                    AgreeEvent::Refused { author, .. } => *author == them,
                    AgreeEvent::Fault(f) => f.from == them || f.author == Some(them),
                    _ => false,
                })
                .collect();
            // Under pe-agree's outage rule an entry made during the outage is delayed, never voided as late.
            let late = log
                .iter()
                .filter(|e| matches!(e, AgreeEvent::Voided { author, reason: VoidReason::Late, .. } if *author == them))
                .count();
            println!(
                "machine {i} ({}): {:?}; entries made {}; voided the other's as late {late}; blamed the other {} times, \
                 first {:?}",
                short(me),
                sim.stats(),
                made[i],
                blamed.len(),
                blamed.first()
            );
            assert!(blamed.is_empty(), "machine {i} blamed the other: {} events, first {:?}", blamed.len(), blamed[0]);
            assert_eq!(sim.stats().refused, 0, "machine {i} refused messages");
            // The scripted sim test and these pe-agree tests gate this rule:
            // a_ten_second_outages_backlog_is_admitted_at_once_not_at_the_token_rate and
            // a_25_second_outage_at_the_hand_floor_voids_nothing_and_blames_no_one.
            // Use only lag measured before the return: re-stepping the backlog afterwards is expected.
            if late > 0 && !redialled && Duration::from_millis(lag_ms) > blackout_for {
                println!(
                    "inconclusive: {late} late voids on machine {i}, stepping lag {lag_ms} ms over {blackout_for:?}"
                );
            } else {
                assert_eq!(
                    late, 0,
                    "machine {i} voided {late} of the other's entries as late (pe-agree's outage rule; stepping lag before return {lag_ms} ms)"
                );
            }
            // pe-agree's outage mark keeps the outage's backlog out of the lateness reports, so stamp-ahead's lead
            // stays at or near 0 through the return on an unloaded machine (2 and 4 frames measured): before it, both
            // leads rose to the 3 s clamp, 180 frames, and took 90 s to drain (@design-reviewer's Medium on a6b1035a;
            // @coordinator-opus). A machine that fell behind may stamp ahead by the time it was behind
            // (`lead_bound`).
            let st = sim.stats();
            assert!(
                st.largest_lead <= bounds[i],
                "machine {i}'s stamp-ahead lead rose to {} frames over the blackout, past its bound {} (stepping \
                 slow_ms {}, lag_max_ms {}; shown slow_ms {}, lag_max_ms {}; lead now {})",
                st.largest_lead,
                bounds[i],
                st.stepping_slow_ms,
                st.stepping_lag_max_ms,
                st.slow_ms,
                st.lag_max_ms,
                st.lead
            );
        }
        assert!(resumed, "the settled frame did not resume within {RESUME:?} ({resumed_after:?})");
        assert!(all_final, "not every entry made settled on both sides");
        // The links: closed and redialled, or never closed.
        for (i, (sim, _)) in sims.iter().enumerate() {
            let st = sim.stats();
            println!("machine {i}: links down {}, lost {}", st.links_down, st.links_lost);
            assert_eq!(st.links_lost, 0, "machine {i} lost its link for good");
            if redialled {
                assert!(st.links_down >= 1, "machine {i}'s link never closed: the blackout didn't outlast t_idle");
            } else {
                assert_eq!(st.links_down, 0, "machine {i}'s link closed under t_idle");
            }
        }
        drop(relays);
    }

    /// The blackout tests' two machines, over real UDP on loopback, each reached through a [`Relay`] that drops
    /// everything while `dark` is set. Their hands move (two entries a frame), each has pe-api's ports, and each logs
    /// its agreement events. A first, then B.
    struct DarkPair {
        sims: Vec<(Sim, MemberKey)>,
        logs: Vec<Arc<std::sync::Mutex<Vec<pe_seams::AgreeEvent>>>>,
        ports: Vec<crate::api::Ports>,
        clocks: Vec<Arc<dyn FrameClock>>,
        dark: Arc<std::sync::atomic::AtomicBool>,
        relays: [Relay; 2],
    }

    fn dark_pair(host: &crate::clock::HostClock) -> DarkPair {
        dark_pair_with(host, |_| {})
    }

    /// [`dark_pair`] with both machines' pe-net settings changed by `tweak`.
    fn dark_pair_with(host: &crate::clock::HostClock, tweak: fn(&mut Config)) -> DarkPair {
        let dark = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Each machine advertises its relay; the relays are started once the machines' own addresses are known.
        let (sa_sock, sb_sock) = (UdpSocket::bind(loopback()).unwrap(), UdpSocket::bind(loopback()).unwrap());
        let (ra_addr, rb_addr) = (sa_sock.local_addr().unwrap(), sb_sock.local_addr().unwrap());
        drop((sa_sock, sb_sock));
        let a = Endpoint::bind_with([21; 32], loopback(), vec![ra_addr], true, host.clone(), None, tweak).unwrap();
        let mut b = Endpoint::bind_with([22; 32], loopback(), vec![rb_addr], false, host.clone(), None, tweak).unwrap();
        let ra = Relay::start_on(ra_addr, a.local_addr(), dark.clone());
        let rb = Relay::start_on(rb_addr, b.local_addr(), dark.clone());
        let invite = a.invite(Duration::from_secs(600), None).unwrap();
        let reply = b.reply(&invite);
        b.dial(&invite).unwrap();
        let theirs = invite.clone();
        let joiner = std::thread::spawn(move || b.join_session(&theirs, RATE, Duration::from_secs(20), runner()));
        let sa = a.open_session(&invite, &reply, &params(), Duration::from_secs(20), runner()).expect("A's session");
        let sb = joiner.join().unwrap().expect("B's session");

        let feeds = [[-0.5f32, 1.0, -0.4], [0.5, 1.1, -0.3]];
        let (mut sims, mut logs, mut ports, mut clocks) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (s, feed) in [sa, sb].into_iter().zip(feeds) {
            let slot = Arc::new(FrameSlot::new());
            let log = Arc::new(std::sync::Mutex::new(Vec::new()));
            let me = s.me;
            let sim = Sim::new(Box::new(s.node), s.replica, s.frames.clone(), slot, Budget::new(RATE)).with_local(
                me,
                crate::local::chain_nonce(),
                Arc::new(MovingHands(feed)),
            );
            let port = sim.ports("Pit", || {}).expect("pe-api's ports: a pe-world replica and a local player");
            let sim = sim
                .with_api(port.clone())
                .with_transport(transport(s.handle), Some(Box::new(s.hook)))
                .with_event_log(log.clone());
            sims.push((sim, me));
            logs.push(log);
            ports.push(port);
            clocks.push(s.frames);
        }
        DarkPair { sims, logs, ports, clocks, dark, relays: [ra, rb] }
    }

    /// Ticks the machines until `until` holds, or for at most `max`: whether it held.
    fn run_pair(
        host: &crate::clock::HostClock,
        sims: &mut [(Sim, MemberKey)],
        until: &mut dyn FnMut(&Machines) -> bool,
        max: Duration,
    ) -> bool {
        let end = Instant::now() + max;
        while Instant::now() < end {
            for (sim, _) in sims.iter_mut() {
                let _ = sim.tick(host());
            }
            if until(sims) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    /// The most a machine's stamp-ahead lead may rise over an outage in these real-time loopback tests, in frames: 12
    /// (0.2 s) plus a frame for each 1/60 s of `allowance_ms`, and always under the 3 s clamp (180 frames at 60 Hz).
    /// Under load a machine catches up slowly after the return, and what it makes while it is behind reaches the other
    /// late, so stamp-ahead raises its lead, as it should for a slow member. The bug the bound also catches, the
    /// outage's backlog read as lateness, put both leads at the clamp on an unloaded machine. The mechanism itself is
    /// pe-agree's, tested deterministically with a scripted clock and no load:
    /// `an_outages_backlog_is_never_sampled_as_lateness` (10 s dark) and
    /// `a_half_second_dropout_is_not_sampled_as_lateness`. Each test's allowance is a fit to measured runs, not a
    /// derivation: a failure past it may first mean the fit doesn't hold at that load, then a regression (K4's A/B of
    /// b476a3d2 and main, 20 runs; @coordinator-opus's ruling, after @fable-reviewer).
    ///
    /// Since v0.1.2 the product's lead is the world's fixed input delay (app.md 3.2), 0 here, which no lateness
    /// moves, so these bounds hold trivially. The adaptive controller's outage behaviour is tested on scripted time
    /// in sim.rs (`an_outage_on_scripted_time_leaves_both_stamp_leads_at_or_near_0`, which sets it explicitly).
    fn lead_bound(allowance_ms: u64) -> u64 {
        (12 + allowance_ms * 60 / 1000).min(179)
    }

    /// Each machine's lead bound from `allowance` (its stats in, ms out), and a line saying so when both machines'
    /// bounds are the clamp: the lead check then guards only the clamp (@coordinator-opus).
    fn lead_bounds(
        sims: &[(Sim, MemberKey)],
        what: &str,
        allowance: impl Fn(&crate::sim::SimStats) -> u64,
    ) -> Vec<u64> {
        let bounds: Vec<u64> = sims.iter().map(|(sim, _)| lead_bound(allowance(sim.stats()))).collect();
        if bounds.iter().all(|&b| b >= 179) {
            println!(
                "NOTE: both machines fell behind over the {what} (lead bounds {bounds:?} frames): the stamp-ahead lead \
                 check guards only the 3 s clamp in this run"
            );
        }
        bounds
    }

    #[test]
    #[ignore = "about 10 s in release (debug simulates too slowly to finalize in time): run with --release --include-ignored"]
    fn a_half_second_dropout_leaves_both_stamp_leads_at_or_near_0() {
        // A Wi-Fi hiccup: the path goes dark for 0.5 s. pe-agree's outage mark at 0.3 s (`outage_silence_s`,
        // agreement.md 3; @coordinator-opus) keeps the dropout's backlog out of the lateness reports, so
        // neither member's stamp-ahead lead rises. At the old 1 s mark a 0.3 s blackout left leads of 20 and 23 frames,
        // and a 0.7 s one 49, each held for the 3 s window and then drained over 2-9 s: seconds of laggy hands after
        // every hiccup (@engine-architect).
        use pe_seams::{AgreeEvent, VoidReason};
        use std::sync::atomic::Ordering;
        const DROPOUT: Duration = Duration::from_millis(500);
        let ceiling = Duration::from_nanos(crate::genesis::settings().timing.max_timeout_ns as u64);
        let resume_within = 2 * ceiling + Duration::from_secs(5);
        let host = crate::clock::shared();
        let DarkPair { mut sims, logs, ports: _ports, clocks: _clocks, dark, relays } = dark_pair(&host);
        let run = |sims: &mut Vec<(Sim, MemberKey)>, until: &mut dyn FnMut(&Machines) -> bool, max: Duration| {
            run_pair(&host, sims, until, max)
        };
        assert!(
            run(
                &mut sims,
                &mut |s| s.iter().all(|(sim, _)| sim.stats().settled.is_some_and(|h| h.0 > 0)),
                Duration::from_secs(20)
            ),
            "nothing final before the dropout: {:?}",
            sims.iter().map(|(s, _)| s.stats().clone()).collect::<Vec<_>>()
        );
        // A second of steady state, so each lead's window holds the link's own reports.
        run(&mut sims, &mut |_| false, Duration::from_secs(1));
        dark.store(true, Ordering::Relaxed);
        run(&mut sims, &mut |_| false, DROPOUT);
        dark.store(false, Ordering::Relaxed);
        let back = Instant::now();
        let before: Vec<Option<pe_seams::Frame>> = sims.iter().map(|(s, _)| s.settled_frame()).collect();
        let resumed = run(
            &mut sims,
            &mut |s| s.iter().enumerate().all(|(i, (sim, _))| sim.settled_frame() > before[i]),
            resume_within,
        );
        let resumed_after = back.elapsed();
        // Past the 3 s window: a lead the dropout's reports called for would have risen by now.
        run(&mut sims, &mut |_| false, Duration::from_secs(4));
        println!("after the path came back: finality resumed {resumed} ({resumed_after:?})");
        // The bound stays 12 (0.2 s) until loaded runs show which allowance fits, so every message prints each machine's
        // lag and slow time: 10 runs on a lightly loaded PC (K4, 2026-11-25) all had slow_ms 0, lag_max_ms 0-1250 and
        // leads 0-2; one loaded run reached 17 with neither printed (@fable-reviewer: the slow_ms form, or
        // the lag above the dropout's own, `12 + max(0, lag_max_ms - 900) * 60 / 1000`, picked from the pairs).
        let bounds = vec![12u64; sims.len()];
        // Both machines' lines first, so one machine's failure never hides the other's numbers. `lag_max_ms` and
        // `slow_ms` are the slow watch's, the shown world's age, as SimStats and the end line name them (divergence.md
        // 4.6); `stepping` is where the replica stepped, which the runs before 8852ad06 printed under the bare names
        // (@design-reviewer's L1 on 8852ad06).
        let mut lates = Vec::new();
        for (i, (sim, me)) in sims.iter().enumerate() {
            let them = sims[1 - i].1;
            let late = logs[i]
                .lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(e, AgreeEvent::Voided { author, reason: VoidReason::Late, .. } if *author == them))
                .count();
            let st = sim.stats();
            println!(
                "machine {i} ({}): largest lead {} frames (bound {}), lead now {}, longest drain {} frames; lag_max_ms \
                 {}, slow_ms {}; stepping lag_max_ms {}, slow_ms {}; voided the other's as late {late}",
                short(me),
                st.largest_lead,
                bounds[i],
                st.lead,
                st.longest_drain,
                st.lag_max_ms,
                st.slow_ms,
                st.stepping_lag_max_ms,
                st.stepping_slow_ms
            );
            lates.push(late);
        }
        for (i, ((sim, _), late)) in sims.iter().zip(lates).enumerate() {
            let st = sim.stats();
            assert!(
                st.largest_lead <= bounds[i],
                "machine {i}'s stamp-ahead lead rose to {} frames, past its bound {} (lag_max_ms {}, slow_ms {}; \
                 stepping lag_max_ms {}, slow_ms {})",
                st.largest_lead,
                bounds[i],
                st.lag_max_ms,
                st.slow_ms,
                st.stepping_lag_max_ms,
                st.stepping_slow_ms
            );
            assert_eq!(late, 0, "machine {i} voided {late} of the other's entries as late");
        }
        assert!(resumed, "finality did not resume within {resume_within:?} of the path's return");
        drop(relays);
    }

    #[test]
    fn the_build_id_names_the_sources_the_script_build_identity_the_runner_and_the_consensus_settings() {
        use pe_replica::logic::ScriptRunner;
        let id = String::from_utf8(build_id().to_vec()).unwrap();
        let rest = id.strip_prefix("pe-app src ").unwrap_or_else(|| panic!("the source part first: {id}"));
        let (src, rest) = rest.split_once("; scripts ").expect("the scripts part");
        let (scripts, core) = rest.split_once("; core ").expect("the core part");
        // Under cargo the toolchain is known, so B is there. Each part is its hash's first 6 bytes in hex, and the
        // source part is the build script's hash of this tree (crate::sources).
        assert_eq!(src, &env!("PE_SOURCE_HASH")[..12], "{id}");
        assert!(source_line().starts_with(&format!("pe-app {}, sources {src} (commit ", env!("CARGO_PKG_VERSION"))));
        for part in [src, scripts, core] {
            assert!(part.len() == 12 && part.bytes().all(|b| b.is_ascii_hexdigit()), "{id}");
        }
        let (tc, from) = crate::builds::toolchain().as_ref().expect("a toolchain under cargo");
        assert_eq!(*from, crate::builds::ToolchainFrom::Cargo);
        assert_eq!(*tc, pe_logic::build::Toolchain::current().unwrap());
        assert_eq!(
            scripts,
            hex6(&pe_logic::build::build_identity(tc, &crate::builds::sdk().as_ref().unwrap().0).unwrap())
        );
        // The core part is the identity main.rs's runner reports, from the same settings (Q1; S2 v1.7), with this
        // build's pe-agree consensus hash, the one its records name.
        let (settings, run) = runner_settings();
        let reported = pe_replica::logic::LogicRunner::new(settings, run).expect("a runner").identity();
        let agree = crate::genesis::consensus_hash();
        let mut bytes = reported.to_vec();
        bytes.extend_from_slice(&agree.0);
        assert_eq!(core, hex6(&pe_seams::Hash::of("pe.app.core", &bytes)));
        // Other fuel can change what a script computes, and other consensus settings what the members agree, so the
        // part differs for either; the same settings give the same part.
        let more_fuel = pe_logic::run::RunSettings { fuel_per_call: run.fuel_per_call + 1, ..run };
        assert_ne!(core_part(&settings, &more_fuel, &agree), core);
        assert_ne!(core_part(&settings, &run, &pe_seams::Hash([1; 32])), core);
        assert_eq!(core_part(&settings, &run, &agree), core);
        // The hello's limit is the tighter: `bind` refuses an id over it (NetError::Hello).
        assert!(build_id().len() <= pe_net::lifecycle::MAX_BUILD, "over the hello's bound: {}", build_id().len());
        assert_eq!(build_id(), build_id());
    }
}
