//! The tower game's install (the user's second test world; the ruling of 2026-11-28 and its amendment): the opener's
//! app installs the game's world script into a `tower` world in two edits, each all-or-nothing, both ordinary edits
//! signed by the opener and labelled as the preset's install. The ops are data beside the preset (pe-world
//! `preset::tower::INSTALL`, with the script `preset::tower::SCRIPT`); this module decides which edit is due and
//! fills the data in.
//!
//! - **By the world's state, never by the flag** ([`next`]): the game script is recognised by its source, the archive
//!   of `SCRIPT` exactly. Installed (active and the game root carries its tag): nothing. Installed by another source
//!   (the root carries any other script's tag, or a `Round` row of any version; ruling D, 2026-11-29): nothing, logged
//!   once. Active and attached to nothing (a crash between the phases): phase 2. Pending: wait. None, or a voided
//!   commit: phase 1. A reopen, a second launch or a joiner therefore never installs a second game. Known result: an
//!   earlier build's install that crashed between its phases leaves its script active and attached to nothing, so a
//!   build with another `SCRIPT` installs its own from phase 1 and the earlier module stays unused.
//! - **Phase 1** commits the script beside a write to the game root that carries the root's version as read, so of
//!   two installers at once only one edit applies; the other is refused whole and commits nothing.
//! - **Phase 2** attaches the script to every fixture by path and adds its rows, again behind the root's version.
//!   A missing or duplicate fixture name refuses the whole edit (pe-api: `not_found`, `ambiguous`).
//!
//! The script is compiled on this machine in phase 1, which takes seconds, and until phase 2 the game's buttons do
//! nothing. [`Install`] says how far it is, for the player who opened the world.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pe_api::world::version_text;
use pe_seams::world_api::{ApplyOpts, ErrorCode, RefusalCode, WorldApi};

use crate::api::ApiShared;
use pe_seams::world_api::{Caller, ConnectionId, ObjectId as ApiId, Producer, ProducerKind, Scope, Transaction};
use pe_seams::{MemberKey, ObjectId};
use pe_world::WorldSnapshot;
use pe_world::preset::tower::{INSTALL, SCRIPT, names};
use pe_world::script::AssetId;
use serde_json::Value;

/// Which install edit is due in a world ([`next`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Commit the script (phase 1).
    Commit,
    /// The commit waits for its quorum, or the version for its activation frame: nothing to do yet.
    Wait,
    /// Attach the active script and add its rows (phase 2).
    Attach(AssetId),
    /// The game is installed.
    Done,
    /// A game is installed, but not by this build's script: the game root carries another script's tag, or a `Round`
    /// row of another version (ruling D, 2026-11-29). Nothing is installed over it; a later upgrade keys on this.
    OtherSource,
}

/// The game script's source archive: what its module row's `source` is the blob of.
pub fn archive() -> Vec<u8> {
    pe_api::builds::archive_of(SCRIPT).expect("the game script packs")
}

/// The object at `path` (`/Root/Child/...`, by names), if exactly one object has it.
pub fn at_path(snap: &WorldSnapshot, path: &str) -> Option<ObjectId> {
    let mut found: Vec<ObjectId> = snap.roots();
    for (i, part) in path.trim_start_matches('/').split('/').enumerate() {
        let pool: Vec<ObjectId> =
            if i == 0 { found.clone() } else { found.iter().flat_map(|&p| snap.children(p)).collect() };
        found = pool.into_iter().filter(|&o| snap.name(o).as_deref() == Some(part)).collect();
    }
    (found.len() == 1).then(|| found[0])
}

/// The install edit due in `snap`, or `None` if it isn't a tower world (it has no game root).
pub fn next(snap: &WorldSnapshot) -> Option<Step> {
    let root = at_path(snap, &format!("/{}", names::ROOT))?;
    let source = pe_world::BlobRef::of(&archive());
    let ours = snap.modules().iter().find(|(_, m)| m.source == source);
    let on_root = snap.components_on(root);
    if let Some((_, row)) = ours {
        let tag = pe_world::script::script_component_id(&row.v(), pe_world::script::TAG_NAME, vec![]);
        if tag.is_some_and(|t| on_root.contains(&t)) {
            return Some(Step::Done);
        }
    }
    // Ruling D: any script's tag, or a Round row of any version, means a game is installed. Phase 2 is all or
    // nothing, so a tag on the root means every fixture is attached. Never install over it.
    let names_on_root = on_root.iter().filter_map(|&c| snap.component_desc(c)).map(|d| d.name().to_owned());
    if names_on_root.into_iter().any(|n| n == pe_world::script::TAG_NAME || n == "Round") {
        return Some(Step::OtherSource);
    }
    if let Some((asset, row)) = ours {
        return Some(if row.activate_at > snap.frame() { Step::Wait } else { Step::Attach(*asset) });
    }
    let pending = snap.pending().values().any(|p| p.source == source && p.void.is_none());
    Some(if pending { Step::Wait } else { Step::Commit })
}

/// How far the game's install is, for the player who opened the world ([`Installer::state`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Install {
    /// Its script is being compiled and attached: the game's buttons do nothing yet.
    Preparing,
    /// The game is installed: its buttons work.
    Ready,
    /// It won't be, in this session.
    Failed(Failure),
}

/// Why the game isn't installed, in a player's words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// What went wrong, to follow a colon, with no full stop.
    pub reason: String,
    pub help: Help,
}

/// What the player can do about a [`Failure`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Help {
    /// Open the tower game again: it starts afresh.
    OpenAgain,
    /// The game's own folder is incomplete: unpack the download again.
    UnpackAgain,
}

impl Install {
    /// The line for the player who opened the world, until the game is ready.
    pub fn line(&self) -> Option<String> {
        match self {
            Install::Preparing => Some("Preparing the tower game… The buttons work once it's ready.".into()),
            Install::Ready => None,
            Install::Failed(f) => {
                let help = match f.help {
                    Help::OpenAgain => "Start it over from the menu.",
                    Help::UnpackAgain => "Unpack the game again.",
                };
                Some(format!("The tower game couldn't start: {}. {help}", f.reason))
            }
        }
    }
}

impl Failure {
    fn again(reason: impl Into<String>) -> Failure {
        Failure { reason: reason.into(), help: Help::OpenAgain }
    }

    /// Why this session has no build service, which every script needs: a folder that comes with the game is missing or
    /// broken, or else the service didn't start.
    pub fn no_builds() -> Failure {
        let beside =
            |f: &str| std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join(f).exists())).unwrap_or(false);
        let folder = if crate::builds::toolchain().is_err() {
            Some("toolchain")
        } else {
            crate::builds::sdk().is_err().then_some("pe-sdk")
        };
        Failure::without(folder.map(|f| (f, beside(f))))
    }

    /// [`Failure::no_builds`] for the folder at fault, if one is, and whether it is there at all.
    fn without(folder: Option<(&str, bool)>) -> Failure {
        match folder {
            Some((f, there)) => {
                let what = if there { "is damaged" } else { "is missing" };
                Failure { reason: format!("the {f} folder beside the game {what}"), help: Help::UnpackAgain }
            }
            None => Failure::again("this PC couldn't start the script compiler"),
        }
    }
}

/// Why an install edit couldn't be built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FillError {
    /// The data names a path no single object has.
    Path(String),
    /// The data is malformed (a bug in `INSTALL`).
    Data(String),
}

/// Phase `phase`'s transaction (1 or 2) for `snap`, its placeholders filled: `{source}`, `{root_version}` and
/// `{root_rotation}` (the game root's version and stored rotation now), `{script}` (phase 2's script) and
/// `{ids.<path>}`.
pub fn transaction(snap: &WorldSnapshot, phase: u8, script: Option<&AssetId>) -> Result<Transaction, FillError> {
    let data: Value = serde_json::from_str(INSTALL).map_err(|e| FillError::Data(e.to_string()))?;
    let key = if phase == 1 { "phase1" } else { "phase2" };
    let mut ops = data.get(key).cloned().ok_or_else(|| FillError::Data(format!("no {key}")))?;
    let root = at_path(snap, &format!("/{}", names::ROOT)).ok_or_else(|| FillError::Path(names::ROOT.into()))?;
    let version = snap.info(root).ok_or_else(|| FillError::Path(names::ROOT.into()))?.version;
    let rotation = snap
        .fields(root, "Transform")
        .and_then(|f| f.into_iter().find(|(n, _)| n == "rot"))
        .and_then(|(_, v)| match v {
            pe_world::Value::List(l) => {
                l.iter().map(|c| if let pe_world::Value::F(f) = c { Some(Value::from(*f)) } else { None }).collect()
            }
            _ => None,
        })
        .map(Value::Array)
        .ok_or_else(|| FillError::Data("the game root has no rotation".into()))?;
    let fill = |s: &str| -> Result<Option<Value>, FillError> {
        Ok(Some(match s {
            "{source}" => Value::String(SCRIPT.into()),
            "{root_version}" => Value::String(version_text(&version).0),
            "{root_rotation}" => rotation.clone(),
            "{script}" => match script {
                Some(a) => Value::String(pe_api::resolve::asset_text(a)),
                None => return Err(FillError::Data("phase 2 needs its script".into())),
            },
            _ => match s.strip_prefix("{ids.").and_then(|p| p.strip_suffix('}')) {
                Some(path) => {
                    let id = at_path(snap, path).ok_or_else(|| FillError::Path(path.into()))?;
                    Value::String(ApiId::from(id).to_string())
                }
                None => return Ok(None),
            },
        }))
    };
    fill_all(&mut ops, &fill)?;
    let label = data.get("label").and_then(Value::as_str).unwrap_or("Tower game install");
    serde_json::from_value(serde_json::json!({"label": format!("{label} ({phase} of 2)"), "ops": ops}))
        .map_err(|e| FillError::Data(e.to_string()))
}

fn fill_all(v: &mut Value, fill: &dyn Fn(&str) -> Result<Option<Value>, FillError>) -> Result<(), FillError> {
    match v {
        Value::String(s) => {
            if let Some(new) = fill(s)? {
                *v = new;
            }
        }
        Value::Array(a) => a.iter_mut().try_for_each(|x| fill_all(x, fill))?,
        Value::Object(m) => m.values_mut().try_for_each(|x| fill_all(x, fill))?,
        _ => {}
    }
    Ok(())
}

/// The install's connection id: its own, beside the spawner's (spawn.rs) and pe-mcp's.
const CONNECTION: ConnectionId = ConnectionId(u64::MAX - 8);

/// The opener at the controls, as the install's author: its edits are the opener's own.
pub fn opener(member: MemberKey) -> Caller {
    Caller {
        connection: CONNECTION,
        principal: "person".into(),
        member: member.into(),
        scopes: [Scope::Read, Scope::Edit].into_iter().collect(),
        producer: Producer { kind: ProducerKind::Hand, harness: None, principal: None, requested_by: None },
        confirm: false,
    }
}

/// How long the installer waits after an accepted edit before it trusts a snapshot that still asks for the same phase
/// (the edit is stepped a few frames later). A resubmission inside the window would be refused by the root's version
/// anyway; the wait keeps the log quiet.
const SETTLE: Duration = Duration::from_secs(5);
/// Phase 1 submissions before the installer gives up: each one either lost to another edit of the game root (stale)
/// or committed a script that was voided (its build failed or wasn't attested).
const COMMITS: u32 = 3;
/// Retries of a call pe-api couldn't serve yet (a join in flight, a build queue's timeout, a rate limit), SETTLE
/// apart, before the installer gives up: about ten minutes. They don't count toward [`COMMITS`].
const BUSY: u32 = 120;

/// The session's tower installer: a thread that follows the newest snapshot and applies the edit [`next`] says is
/// due, until the game is installed, the world isn't a tower world, or the session ends.
pub struct Installer {
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<Option<Install>>>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// Stops `installer` (the session ending), waiting up to `within`: `false` if its thread was left behind. It may be
/// waiting for its build, seconds long, so it is told first, then `kill` ends the session's builds, and only then is it
/// waited for.
pub fn stop(installer: Option<Installer>, kill: impl FnOnce(), within: Duration) -> bool {
    if let Some(i) = &installer {
        i.stop.store(true, Ordering::Release);
    }
    kill();
    installer.is_none_or(|i| i.stop(within))
}

impl Installer {
    /// Starts the installer for `member` (the opener, or a world alone; a joiner never installs). `builds`: whether the
    /// session has a build service, or why not ([`Failure::no_builds`]); one never appears later in a session.
    pub fn start(
        shared: Arc<ApiShared>,
        api: Arc<dyn WorldApi>,
        member: MemberKey,
        builds: Result<(), Failure>,
    ) -> Installer {
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(None));
        let (halt, says) = (stop.clone(), state.clone());
        let started = std::thread::Builder::new().name("pe-tower".into()).spawn(move || {
            let say = |s: Install| *says.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
            match install_loop(&shared, &*api, &opener(member), builds, &halt, &|| say(Install::Preparing)) {
                Ok(true) => say(Install::Ready),
                Ok(false) => {}
                Err(f) => say(Install::Failed(f)),
            }
        });
        let worker = match started {
            Ok(h) => Some(h),
            Err(e) => {
                crate::err!("pe-app: the tower game won't install: its thread didn't start ({e})");
                None
            }
        };
        Installer { stop, state, worker: Mutex::new(worker) }
    }

    /// How far the install is; `None` in a world that isn't a tower world, and before the first look at this one.
    pub fn state(&self) -> Option<Install> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Stops the thread (the session ending); waits up to `within`. `false` if it was left behind (it ends by itself
    /// at its next wake, its pe-api refusing as the session closes).
    pub fn stop(&self, within: Duration) -> bool {
        self.stop.store(true, Ordering::Release);
        let Some(h) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() else { return true };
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

/// Installs the game: `Ok(true)` once it is installed, `Ok(false)` if this isn't a tower world or `stop` came first.
/// `preparing` is called before the first edit.
fn install_loop(
    shared: &ApiShared,
    api: &dyn WorldApi,
    caller: &Caller,
    builds: Result<(), Failure>,
    stop: &AtomicBool,
    preparing: &dyn Fn(),
) -> Result<bool, Failure> {
    let mut builds = Some(builds);
    let (mut seen, mut commits, mut busy) = (0u64, 0u32, 0u32);
    let mut last: Option<(u8, Instant)> = None;
    while !stop.load(Ordering::Acquire) {
        let (n, snap) = shared.wait_newer(seen, Duration::from_millis(250));
        if n == seen {
            continue;
        }
        seen = n;
        let step = match next(&snap) {
            None => return Ok(false),
            Some(Step::Done) => return Ok(true),
            Some(Step::OtherSource) => {
                crate::out!("tower: the game is installed by another build's script; this build installs nothing");
                return Ok(true);
            }
            Some(step) => step,
        };
        if let Some(b) = builds.take() {
            if let Err(f) = b {
                crate::err!("pe-app: the tower game can't be installed: {}", f.reason);
                return Err(f);
            }
            preparing();
        }
        let (phase, script) = match step {
            Step::Commit => (1, None),
            Step::Attach(a) => (2, Some(a)),
            _ => continue,
        };
        if last.is_some_and(|(p, at)| p == phase && at.elapsed() < SETTLE) {
            continue;
        }
        if phase == 1 {
            if commits == COMMITS {
                crate::err!(
                    "pe-app: the tower game didn't install: its script was submitted {COMMITS} times and never became \
                     active (each one lost to another edit of the game root, or committed and was voided)"
                );
                return Err(Failure::again(format!("its script was sent {COMMITS} times and never started")));
            }
            commits += 1;
        }
        let tx = match transaction(&snap, phase, script.as_ref()) {
            Ok(tx) => tx,
            Err(e) => {
                crate::err!("pe-app: the tower game can't install in this world: {e:?}");
                return Err(Failure::again("a part of the tower world was changed or removed before it was ready"));
            }
        };
        let answer = api.apply(caller, tx, &ApplyOpts::default());
        // The session is ending, and its build was killed: nothing to say.
        if stop.load(Ordering::Acquire) {
            break;
        }
        match answer {
            Ok(o) => match o.refusal {
                None => {
                    crate::out!("tower: install phase {phase} of 2 applied");
                    last = Some((phase, Instant::now()));
                    busy = 0;
                }
                // Another edit of the game root won (a stale root version): the next snapshot decides.
                Some(r) if r.code == RefusalCode::StaleVersion => {
                    crate::out!("tower: install phase {phase} not applied: the game root changed; reading it again")
                }
                // Anything else (a renamed or duplicated fixture, missing perms, a script that won't build) refuses the
                // same way every time: say it once and stop.
                Some(r) => {
                    crate::err!("pe-app: the tower game didn't install: phase {phase} was refused: {r:?}");
                    return Err(Failure::again(match r.code {
                        RefusalCode::Compile => "its script didn't compile on this PC",
                        _ => "the world refused its setup",
                    }));
                }
            },
            // pe-api can't serve the call yet: try again after SETTLE, not counted as a submission.
            Err(e) if matches!(e.code, ErrorCode::Unavailable | ErrorCode::Timeout | ErrorCode::RateLimited) => {
                if busy == BUSY {
                    crate::err!(
                        "pe-app: the tower game didn't install: pe-api couldn't serve it for 10 minutes: {e:?}"
                    );
                    return Err(Failure::again("the script compiler didn't answer for 10 minutes"));
                }
                if busy == 0 {
                    crate::out!("tower: install phase {phase} waits ({:?}: {}); retrying", e.code, e.message);
                }
                busy += 1;
                commits -= u32::from(phase == 1);
                last = Some((phase, Instant::now()));
            }
            Err(e) => {
                crate::err!("pe-app: the tower game's install stopped: {e:?}");
                return Err(Failure::again("its setup stopped unexpectedly"));
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use pe_api::builds::{BuildRefused, Builds, Built};
    use pe_seams::world_api::{ApplyOpts, Mode, RefusalCode, Status, WorldApi};
    use pe_seams::{Frame, Hash, LineId, Pos};

    use super::*;

    /// A build service whose every build passes, declaring the version's tag.
    struct Passes;
    impl Builds for Passes {
        fn build(&self, archive: &[u8], _deadline: Instant) -> Result<Built, BuildRefused> {
            let v = Hash(pe_world::BlobRef::of(archive).hash);
            Ok(Built {
                module: Hash([3; 32]),
                toolchain: Hash([1; 32]),
                sdk: Hash([2; 32]),
                components: vec![pe_world::script::tag_desc(&v)],
                modes: vec![],
                local: false,
                systems: vec![],
                warnings: vec![],
                build_ms: 5,
                peak_bytes: None,
            })
        }
    }

    fn tower(me: MemberKey) -> (pe_world::World, Arc<WorldSnapshot>) {
        let line = LineId(Hash([7; 32]));
        let mut w = pe_world::preset::tower_on(line, 5, pe_world::BlobStore::default(), Pos::ORIGIN, None);
        w.set_member(me, pe_world::perm::EDITOR | pe_world::perm::ADMIN);
        w.set_frame(Frame(4));
        let snap = w.snapshot(Frame(4));
        (w, snap)
    }

    fn api_over(me: MemberKey, snap: Arc<WorldSnapshot>) -> Arc<dyn WorldApi> {
        let facts = crate::api::Facts {
            world_name: "Tower".into(),
            line: LineId(Hash([7; 32])),
            rate: pe_seams::SimRate::DEFAULT,
            me: Some(me),
        };
        crate::api::Ports::new(snap, facts, || {}).with_builds(Arc::new(Passes)).api()
    }

    #[test]
    fn a_fresh_tower_world_wants_the_commit_and_others_want_nothing() {
        let me = MemberKey([1; 32]);
        let (_, snap) = tower(me);
        assert_eq!(next(&snap), Some(Step::Commit));
        let plane = pe_world::preset::plane_on(LineId(Hash([7; 32])), 5, pe_world::BlobStore::default(), Pos::ORIGIN);
        assert_eq!(next(&plane.snapshot(Frame(0))), None, "no game root, no install");
    }

    /// A build service whose build runs until it is killed, as a slow compile does.
    #[derive(Default)]
    struct Slow {
        building: AtomicBool,
        killed: AtomicBool,
    }
    struct SlowBuilds(Arc<Slow>);
    impl Builds for SlowBuilds {
        fn build(&self, _archive: &[u8], _deadline: Instant) -> Result<Built, BuildRefused> {
            self.0.building.store(true, Ordering::Release);
            while !self.0.killed.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(BuildRefused::Unavailable("killed".into()))
        }
    }

    /// An installer over `snap`, with its build service.
    fn installer(snap: Arc<WorldSnapshot>, slow: &Arc<Slow>, builds: Result<(), Failure>) -> Installer {
        let me = MemberKey([1; 32]);
        let facts = crate::api::Facts {
            world_name: "Tower".into(),
            line: LineId(Hash([7; 32])),
            rate: pe_seams::SimRate::DEFAULT,
            me: Some(me),
        };
        let ports = crate::api::Ports::new(snap.clone(), facts, || {}).with_builds(Arc::new(SlowBuilds(slow.clone())));
        // The installer looks at the world from its first published frame on.
        ports.shared.keep(snap);
        Installer::start(ports.shared.clone(), ports.api(), me, builds)
    }

    fn wait_for(what: &str, ready: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(30);
        while !ready() {
            assert!(Instant::now() < until, "{what}: not within 30 s");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// While the script compiles the player is told the game is being prepared, and leaving then doesn't wait the
    /// compile out: the builds are killed before the installer is waited for.
    #[test]
    fn leaving_while_the_game_compiles_stops_the_compiler_first() {
        let slow = Arc::new(Slow::default());
        let i = installer(tower(MemberKey([1; 32])).1, &slow, Ok(()));
        wait_for("the build", || slow.building.load(Ordering::Acquire));
        assert_eq!(i.state(), Some(Install::Preparing));
        let state = i.state.clone();
        let stopped = stop(Some(i), || slow.killed.store(true, Ordering::Release), Duration::from_secs(10));
        // A build nobody killed would keep the thread for good: let it end before the test does.
        slow.killed.store(true, Ordering::Release);
        assert!(stopped, "the installer was still waiting for its build");
        assert_eq!(*state.lock().unwrap(), Some(Install::Preparing), "leaving is no failure");
    }

    /// Without a build service the install fails at once, with a reason a player can act on; a world that isn't the
    /// tower's says nothing.
    #[test]
    fn a_missing_toolchain_is_said_at_once_and_only_in_the_tower_world() {
        let slow = Arc::new(Slow::default());
        let missing = Failure::without(Some(("toolchain", false)));
        assert_eq!(missing.reason, "the toolchain folder beside the game is missing");
        assert_eq!(missing.help, Help::UnpackAgain);
        assert_eq!(Failure::without(None).help, Help::OpenAgain);
        let i = installer(tower(MemberKey([1; 32])).1, &slow, Err(missing.clone()));
        wait_for("the failure", || i.state().is_some());
        assert_eq!(i.state(), Some(Install::Failed(missing.clone())));
        assert!(!slow.building.load(Ordering::Acquire), "nothing was built");
        let plane = pe_world::preset::plane_on(LineId(Hash([7; 32])), 5, pe_world::BlobStore::default(), Pos::ORIGIN);
        let i = installer(plane.snapshot(Frame(0)), &slow, Err(missing));
        wait_for("its thread's end", || i.worker.lock().unwrap().as_ref().is_some_and(|h| h.is_finished()));
        assert_eq!(i.state(), None);
    }

    #[test]
    fn phase_one_is_accepted_and_a_stale_root_version_refuses_it_whole() {
        let me = MemberKey([1; 32]);
        let (_, snap) = tower(me);
        let api = api_over(me, snap.clone());
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let tx = transaction(&snap, 1, None).expect("phase 1");
        let o = api.apply(&opener(me), tx, &dry).expect("an answer");
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        assert!(o.scripts.contains_key("$tower"), "phase 1 commits the game script");
        // Another installer read the root before this one's phase 1 applied: its version no longer matches.
        let mut stale = transaction(&snap, 1, None).expect("phase 1");
        let other = pe_seams::Version { entry: pe_seams::EntryRef(Hash([5; 32])), op: 1 };
        stale = serde_json::from_value({
            let mut v = serde_json::to_value(&stale).expect("json");
            v["ops"][1]["if_version"] = Value::String(version_text(&other).0);
            v
        })
        .expect("a transaction");
        let f = api.apply(&opener(me), stale, &dry).expect("an answer").refusal.expect("refused");
        assert_eq!(f.code, RefusalCode::StaleVersion, "{f:?}");
    }

    #[test]
    fn every_path_in_the_install_names_one_object() {
        let me = MemberKey([1; 32]);
        let (_, snap) = tower(me);
        let asset = [9u8; 32];
        let tx = transaction(&snap, 2, Some(&asset)).expect("phase 2 fills: every {ids.} path exists");
        let text = serde_json::to_string(&tx).expect("json");
        for v in serde_json::from_str::<Value>(INSTALL).unwrap()["phase2"].as_array().unwrap() {
            for p in v["to"].as_array().into_iter().flatten().chain(std::iter::once(&v["id"])) {
                let Some(p) = p.as_str() else { continue };
                assert!(at_path(&snap, p).is_some(), "{p} names no single object");
            }
        }
        assert!(!text.contains("{ids."), "every id is filled");
    }

    /// A tower world played by edits as they land: the opener (seat 0) and a second member who attests.
    struct Played {
        w: pe_world::World,
        a: pe_seams::test_util::EntryBuilder,
        b: pe_seams::test_util::EntryBuilder,
        frame: u64,
    }

    impl Played {
        fn new() -> Played {
            use pe_seams::test_util::{EntryBuilder, TestKeys};
            let keys = TestKeys::new(3, 2);
            let line = LineId(Hash([7; 32]));
            let mut w = pe_world::preset::tower_on(line, 5, pe_world::BlobStore::default(), Pos::ORIGIN, None);
            w.set_member(keys.key(0), pe_world::perm::EDITOR | pe_world::perm::ADMIN);
            w.set_member(keys.key(1), pe_world::perm::EDITOR);
            let (a, b) = (EntryBuilder::on_line(&keys, 0, line), EntryBuilder::on_line(&keys, 1, line));
            Played { w, a, b, frame: 1 }
        }

        /// Applies `ops` as one edit by seat 0 (`by_b`: seat 1) in the current frame; it must apply.
        fn run(&mut self, by_b: bool, ops: Vec<pe_world::edit::Op>) {
            use pe_seams::{Class, Outcome};
            let t = pe_world::edit::Transaction {
                inline: vec![],
                actor: pe_world::edit::Actor::Person,
                label: None,
                preconditions: vec![],
                ops,
                blobs: vec![],
            };
            let by = if by_b { &mut self.b } else { &mut self.a };
            let e = by.next(Class::Edit, Frame(self.frame), bytes::Bytes::from(t.encode()));
            let (o, _) = self.w.apply_edit(Frame(self.frame), &e);
            assert!(matches!(o, Outcome::Applied { .. }), "refused: {o:?}");
        }

        /// Commits `source` as a new script (seat 0), attests it (seat 1) and ends the frame, so it is active; its
        /// asset id and its version.
        fn activate(&mut self, source: &str) -> (AssetId, Hash) {
            use pe_world::edit::{AssetTarget, Op};
            let archive: bytes::Bytes = pe_api::builds::archive_of(source).expect("packs").into();
            let v = Hash(pe_world::BlobRef::of(&archive).hash);
            let module = Hash([3; 32]);
            let before: Vec<AssetId> = self.w.pending().keys().copied().collect();
            self.run(
                false,
                vec![
                    Op::Register { components: vec![pe_world::script::tag_desc(&v)], modes: vec![] },
                    Op::commit_script(AssetTarget::New(0), None, archive, Hash([1; 32]), Hash([2; 32]), module, 1),
                ],
            );
            if source == SCRIPT {
                assert_eq!(next(&self.snap()), Some(Step::Wait), "committed, not yet active: wait");
            }
            let asset = *self.w.pending().keys().find(|k| !before.contains(k)).expect("the commit is pending");
            self.run(true, vec![Op::AttestBuild { script: asset, version: v, module }]);
            let end = self.w.end_frame(Frame(self.frame));
            assert_eq!(end.activated.len(), 1, "the script is active: {end:?}");
            self.frame += 1;
            self.w.set_frame(Frame(self.frame));
            (asset, v)
        }

        /// Attaches script version `v` to the game root: its tag row.
        fn attach_to_root(&mut self, v: &Hash) {
            let id = pe_world::edit::Target::Existing(self.root());
            let row = pe_world::edit::Row { component: pe_world::script::tag_desc(v).id(), instance: 0, bytes: vec![] };
            self.run(false, vec![pe_world::edit::Op::SetRow { id, row }]);
        }

        fn root(&self) -> ObjectId {
            at_path(&self.snap(), &format!("/{}", names::ROOT)).expect("the game root")
        }

        fn snap(&self) -> Arc<WorldSnapshot> {
            self.w.snapshot(Frame(self.frame))
        }
    }

    /// A crash between the phases (ruling 2026-11-28): phase 1's script committed and active, attached to nothing.
    /// The installer resumes at phase 2 with that script, never commits a second one, and phase 2 fills against it.
    #[test]
    fn a_crash_between_the_phases_resumes_at_phase_two() {
        let mut p = Played::new();
        let (asset, _) = p.activate(SCRIPT);
        // The app stops here (a crash). On the next open the world says phase 2, with the same script.
        let snap = p.snap();
        assert_eq!(next(&snap), Some(Step::Attach(asset)), "resume at phase 2, never a second commit");
        let tx2 = transaction(&snap, 2, Some(&asset)).expect("phase 2 fills");
        let text = serde_json::to_string(&tx2).expect("json");
        assert!(text.contains(&pe_api::resolve::asset_text(&asset)), "phase 2 attaches the committed script");
        assert!(!text.contains("\"op\":\"code\""), "phase 2 commits no script");
    }

    /// Ruling D (2026-11-29): a game root that already carries a script, of any source, is installed. A build whose
    /// SCRIPT differs never installs a second game over it: it reports "installed, by another source".
    #[test]
    fn a_root_with_another_scripts_tag_is_installed_by_another_source() {
        let mut p = Played::new();
        let (_, v) = p.activate("// an earlier tower script\n");
        p.attach_to_root(&v);
        assert_eq!(next(&p.snap()), Some(Step::OtherSource), "never a second game over the first");
    }

    /// Ruling D, the known result: a world whose earlier install crashed between its phases (its script active but
    /// attached to nothing), reopened by a build with another SCRIPT. The root carries no tag, so this build installs
    /// its own script from phase 1, and the earlier module stays in the world, unused.
    #[test]
    fn an_earlier_scripts_crashed_install_is_left_unused_and_this_one_installs() {
        let mut p = Played::new();
        p.activate("// an earlier tower script\n");
        assert_eq!(next(&p.snap()), Some(Step::Commit));
    }

    /// The guard write rewrites the game root's rotation as read (@logic-eng's N1): a resume after someone turned the
    /// root moves only its version, never snaps it back.
    #[test]
    fn the_guard_write_keeps_the_root_rotation_as_read() {
        let mut p = Played::new();
        let id = pe_world::edit::Target::Existing(p.root());
        let snap = p.snap();
        let desc = snap.component("Transform").expect("Transform");
        let field = desc.fields().iter().position(|f| f.name == "rot").expect("rot") as u16;
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let rot = [0.0f32, half, 0.0, half];
        let value = rot.iter().flat_map(|c| c.to_le_bytes()).collect();
        p.run(false, vec![pe_world::edit::Op::SetField { id, component: desc.id(), instance: 0, field, value }]);
        let snap = p.snap();
        for phase in [1, 2] {
            let tx = serde_json::to_value(transaction(&snap, phase, Some(&[9u8; 32])).expect("fills")).expect("json");
            let guard = tx["ops"].as_array().unwrap().iter().find(|o| o["op"] == "set").expect("the guard write");
            assert_eq!(guard["field"], "Transform.rotation_quat");
            let q: Vec<f32> = guard["value"].as_array().unwrap().iter().map(|c| c.as_f64().unwrap() as f32).collect();
            assert_eq!(q, rot, "phase {phase} writes the rotation as read");
        }
    }
}
