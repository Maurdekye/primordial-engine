//! pe-api's ports in pe-app (app.md 3.1; api.md 3 and 9): [`ApiWorld`], pe-api's `WorldSource` over what the
//! simulation thread publishes, and [`Ports`], what the simulation thread feeds it through ([`crate::sim::Sim::with_api`]).
//!
//! - **Snapshots.** `latest()` and `at(f)` come from the snapshots the simulation thread keeps by frame for the last
//!   2 s ([`KEEP`]), each taken with a new view. The kept ones above an advance's `rolled_back_to` are dropped, and all
//!   of them once the live line starts at another player's image (a join, or a slow player's jump), so none belongs to a
//!   timeline the replica replaced. `final_()` is the replica's agreed
//!   snapshot, the world at `Cv`, exact and never lagging; before the first agreed cut, the frame-0 snapshot.
//! - **Edits.** The simulation thread drains pe-api's `EditQueue` one edit a frame (`Sim`'s step 2). Each edit entry a
//!   view's change records name is decoded once into an index that `edit()` answers from, oldest dropped
//!   first: at most [`EDITS_MAX`] entries and [`EDIT_BYTES_MAX`] bytes of payloads.
//! - **The rest:** `draft_for` from the member's chain as step 2 last left it; `put_blobs` into the machine's blob
//!   store; `member_name` the name a player goes by, else a short form of its key; `head_of` none in M1, which has no head object; `session()` from
//!   the session's facts, the members whose links are up and the last advance.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pe_api::api::{Api, NotRunning, SessionFacts, WorldSource};
use pe_api::builds::Builds;
use pe_api::changes::{CAPACITY, ChangeLog};
use pe_api::queue::EditQueue;
use pe_mcp::host::{self, HostOpts};
use pe_physics::Keyframe;
use pe_seams::world_api::{self, Link, MemberBrief, MemberId, SessionEvent, WorldApi};
use pe_seams::{ChainId, EntryRef, Frame, LineId, MemberKey, Replica, SimRate};
use pe_world::edit::Transaction;
use pe_world::script::AssetId;
use pe_world::{Draft, WorldSnapshot};

/// How long the kept snapshots serve `at(f)`: pe-api's retention (api.md 9.1).
pub const KEEP: Duration = Duration::from_secs(2);
/// The edit index's caps (app.md 3.1): `ChangeLog`'s own entry count, and payload bytes [I].
pub const EDITS_MAX: usize = CAPACITY;
pub const EDIT_BYTES_MAX: usize = 64 << 20;
/// The edit queue's length: a longer one answers `rate_limited` (api.md 9.2). At one edit a frame it drains in about
/// a second at 60 Hz.
pub const QUEUE: usize = 64;

/// What only pe-app knows about the session, fixed for its length (api.md 5.1).
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    /// The world's name, from the invite or the local configuration.
    pub world_name: String,
    pub line: LineId,
    pub rate: SimRate,
    /// This machine's member, if it plays (it is always among `here`).
    pub me: Option<MemberKey>,
}

/// The replica's present world as pe-world's snapshot (S2 v1.7's `world_snapshot`), if it is a pe-world replica.
pub fn snapshot_of(replica: &dyn Replica) -> Option<Arc<WorldSnapshot>> {
    replica.world_snapshot()?.downcast::<WorldSnapshot>().ok()
}

/// A state of the domain for its file: the world, and the physics of the same frame, by group, where there are any.
#[derive(Clone)]
pub struct ToSave {
    pub world: Arc<WorldSnapshot>,
    pub physics: Option<Arc<Keyframe>>,
    /// Cells of it that others have newer: they aren't saved from here.
    pub old: std::collections::BTreeSet<pe_seams::CellKey>,
}

/// The replica's present state for a save, if it is a pe-world replica ([`Replica::state_to_save`]).
pub fn to_save_of(replica: &mut dyn Replica) -> Option<ToSave> {
    let s = replica.state_to_save()?;
    let physics = s.physics.and_then(|p| p.downcast::<Keyframe>().ok());
    Some(ToSave { world: s.world.downcast::<WorldSnapshot>().ok()?, physics, old: Default::default() })
}

/// The replica's world at `Cv` as pe-world's snapshot (S2 v1.7's `agreed_snapshot`), if there is one.
pub fn agreed_of(replica: &dyn Replica) -> Option<Arc<WorldSnapshot>> {
    replica.agreed_snapshot()?.1.downcast::<WorldSnapshot>().ok()
}

/// pe-api's ports over one simulation: the shared state [`ApiWorld`] reads, the edit queue and the change log, and
/// the machine's build service once it has started.
#[derive(Clone)]
pub struct Ports {
    pub shared: Arc<ApiShared>,
    pub queue: Arc<EditQueue>,
    pub log: Arc<ChangeLog>,
    /// The build port (api.md 7.1): pe-app's `Builder`, without which `code_check` answers `unavailable`.
    pub builds: Option<Arc<dyn Builds>>,
    /// The capture port (api.md 8): pe-app's renderer, without which `view_capture` answers `capture_unavailable`.
    pub captures: Option<Arc<dyn pe_api::capture::Captures>>,
    /// The reader of players' shaders (api.md 7.2), without which the `shader` op answers `unavailable`.
    pub shaders: Option<Arc<dyn pe_api::shaders::Shaders>>,
    /// The menu's side of the agreed table of roles.
    pub gov: Arc<crate::gov_desk::GovDesk>,
}

impl Ports {
    /// Ports for a session whose frame-0 world is `genesis` (final by genesis until the first agreed cut). `wake`
    /// wakes the simulation thread when an edit is queued (app.md 3, step 7).
    pub fn new(genesis: Arc<WorldSnapshot>, facts: Facts, wake: impl Fn() + Send + Sync + 'static) -> Ports {
        let queue = Arc::new(EditQueue::new(QUEUE, wake));
        let log = Arc::new(ChangeLog::new());
        queue.track_into(log.clone());
        let shared = Arc::new(ApiShared::new(genesis, facts));
        Ports { shared, queue, log, builds: None, captures: None, shaders: None, gov: Arc::default() }
    }

    /// The words pe-api answers with once the session's ports are closed.
    pub const CLOSED: &'static str = "the session ended";

    /// Closes the ports with their session (app.md 4.1), first in its stop: every change waiting, and every one
    /// submitted from now on, is answered `Unavailable` ("the session ended"), and every wait (a change's fate, an
    /// agent's `watch` long poll) ends at once, so the spawn worker and MCP stop without waiting them out.
    pub fn close(&self) {
        self.queue.close(Self::CLOSED);
        self.log.close();
    }

    /// These ports with the machine's build service, which the WorldApi builds through (api.md 7.1).
    pub fn with_builds(mut self, builds: Arc<dyn Builds>) -> Ports {
        self.builds = Some(builds);
        self
    }

    /// These ports with the machine's renderer, which `view_capture` draws through (api.md 8).
    pub fn with_captures(mut self, captures: Arc<dyn pe_api::capture::Captures>) -> Ports {
        self.captures = Some(captures);
        self
    }

    /// These ports with the machine's reader of shaders (api.md 7.2).
    pub fn with_shaders(mut self, shaders: Arc<dyn pe_api::shaders::Shaders>) -> Ports {
        self.shaders = Some(shaders);
        self
    }

    /// The WorldApi over these ports, which pe-mcp serves (api.md 6.1).
    pub fn api(&self) -> Arc<dyn WorldApi> {
        let mut api = Api::new(ApiWorld(self.shared.clone()), self.queue.clone(), self.log.clone());
        if let Some(b) = &self.builds {
            api = api.with_builds(b.clone());
        }
        if let Some(c) = &self.captures {
            api = api.with_captures(c.clone());
        }
        if let Some(s) = &self.shaders {
            api = api.with_shaders(s.clone());
        }
        Arc::new(api)
    }
}

/// What the simulation thread writes and pe-api's handlers read (app.md 3.1). Handlers hold the lock for one read.
pub struct ApiShared {
    facts: Facts,
    /// The kept snapshots' retention in frames, at the world's rate.
    keep_frames: u64,
    parts_asked: std::sync::atomic::AtomicBool,
    inner: Mutex<Inner>,
    /// Signalled at each [`ApiShared::keep`], for a thread that follows the newest snapshot (the build thread).
    fresh: Condvar,
    to_save: Mutex<Asked>,
    /// Signalled when `to_save` was answered.
    answered: Condvar,
    /// Whether a save waits for the state ([`ApiShared::state_wanted`]), so that each tick reads only this.
    wanted: AtomicBool,
    /// Whose things an admin here deletes in this whole domain, until the simulation signs it. In here and not in a slot of the
    /// program: it mustn't reach another domain that the player goes to meanwhile.
    clears: Mutex<Vec<MemberKey>>,
}

/// The saver's question for the domain's state, and the simulation's answer.
#[derive(Default)]
struct Asked {
    /// A simulation runs that answers.
    served: bool,
    state: Option<ToSave>,
    /// It has ended, and `state` is its last.
    ended: bool,
}

struct Inner {
    latest: Arc<WorldSnapshot>,
    /// How many snapshots [`ApiShared::keep`] has had.
    published: u64,
    agreed: Arc<WorldSnapshot>,
    /// Agreed snapshots handed in below the one kept, and so not taken ([`ApiShared::agreed`]).
    agreed_older: u64,
    kept: BTreeMap<u64, Arc<WorldSnapshot>>,
    /// The member's chain and the seq its next entry gets.
    draft: Option<(ChainId, u64)>,
    edits: EditIndex,
    here: BTreeSet<MemberKey>,
    caught_up: bool,
    /// `caught_up` has been true at least once, or this machine opened the domain ([`ApiShared::opened_here`];
    /// `SessionFacts::caught_up_once`).
    caught_up_once: bool,
    /// A join this machine admits holds script commits back (app.md 4).
    joining: bool,
    /// The scripts this machine can't run, as the attester last found them (`Attester::not_running`).
    scripts_not_running: Vec<(AssetId, Frame, String)>,
    /// Members linked here that this machine hasn't heard acting past the bound, with the seconds since (the
    /// simulation's `crate::responding`; S6 v1.16).
    not_responding: Vec<(MemberKey, u32)>,
    /// Every pair this machine compares by frame signatures, the lower key first (the simulation's
    /// `crate::desync`; S6 v1.18, M2 F2).
    pairs: Vec<pe_seams::PairView>,
    /// What tests read (api.md 5.1), as the simulation thread last gave it.
    parts: Option<pe_seams::world_api::Parts>,
    /// What the simulation adds to that for each cell, once somebody has asked.
    cells: Option<(MemberKey, crate::cells_told::Held)>,
    /// The scripts this machine's runner doesn't run, or that faulted, as the simulation thread last found them
    /// (`crate::scripts::ScriptWatch::not_running`).
    runner_not_running: Vec<(AssetId, Frame, String)>,
    /// The saved scripts that wait to be started, as [`crate::starting`] last found them.
    not_started: Vec<crate::starting::Waiting>,
    /// The scripts a player asked to start again ([`ApiShared::start_again`]).
    start_asked: Vec<AssetId>,
    /// What the runner computed the world's order from, as the simulation thread last found it (logic.md 3.5).
    order: Arc<pe_seams::replica::OrderInputs>,
    /// What [`ApiShared::session_news`] last told.
    told: Told,
}

/// How long this machine is behind before whoever watches the session is told: a frame or two late is nothing to report.
const BEHIND_TOLD: Duration = Duration::from_secs(1);

/// The session as those who watch it were last told of it.
#[derive(Default)]
struct Told {
    /// The other players in the settled world; `None` until a settled world with any player at all has come.
    members: Option<BTreeSet<MemberKey>>,
    /// Since when this machine has been behind, and whether that was told.
    behind: Option<(Instant, bool)>,
    /// Whether it was ever told as caught up.
    caught_up: bool,
    /// The scripts it can't run, as [`Inner::not_running`] lists them, each with why where another reason is news. Not
    /// since when: that moves while the author's own commit is predicted.
    not_running: Vec<(AssetId, Option<String>)>,
}

impl Inner {
    /// Each script that doesn't run on this machine, once: the attester's (not built here) first, then the runner's for any
    /// other, then the saved ones not started. Those have no running version, so neither list before names them.
    /// Last, whether another reason for the same script is news: not while a saved one only gets nearer to its start.
    fn not_running(&self) -> impl Iterator<Item = (AssetId, Frame, &String, bool)> {
        let attester = &self.scripts_not_running;
        let runner = self.runner_not_running.iter().filter(move |(a, _, _)| !attester.iter().any(|(b, _, _)| b == a));
        let here = attester.iter().chain(runner).map(|(a, since, why)| (*a, *since, why, true));
        here.chain(self.not_started.iter().map(|w| (w.script, Frame(0), &w.why, w.gave_up)))
    }
}

impl ApiShared {
    fn new(genesis: Arc<WorldSnapshot>, facts: Facts) -> ApiShared {
        let keep_frames = (KEEP.as_secs_f64() * f64::from(facts.rate.hz())).ceil() as u64;
        let mut kept = BTreeMap::new();
        kept.insert(genesis.frame().0, genesis.clone());
        let inner = Inner {
            latest: genesis.clone(),
            published: 0,
            agreed: genesis,
            agreed_older: 0,
            kept,
            draft: None,
            edits: EditIndex::default(),
            here: BTreeSet::new(),
            // Until the first advance says otherwise, so pe-api refuses live changes with `not_ready` meanwhile
            // (@api-eng's Low on slice 1).
            caught_up: false,
            caught_up_once: false,
            joining: false,
            scripts_not_running: Vec::new(),
            not_responding: Vec::new(),
            pairs: Vec::new(),
            parts: None,
            cells: None,
            runner_not_running: Vec::new(),
            not_started: Vec::new(),
            start_asked: Vec::new(),
            order: Arc::default(),
            told: Told::default(),
        };
        ApiShared {
            facts,
            keep_frames,
            parts_asked: false.into(),
            inner: Mutex::new(inner),
            fresh: Condvar::new(),
            to_save: Mutex::default(),
            answered: Condvar::new(),
            wanted: AtomicBool::new(false),
            clears: Mutex::default(),
        }
    }

    /// Has the simulation sign that all `who` made in this domain goes ([`crate::local::clear`]).
    pub(crate) fn ask_clear(&self, who: MemberKey) {
        let mut all = self.clears.lock().unwrap_or_else(|e| e.into_inner());
        if !all.contains(&who) {
            all.push(who);
        }
    }

    /// Has `sign` sign what [`Self::ask_clear`] was asked. What it doesn't take stays asked, until [`Self::drop_clear`] takes it back: so
    /// whoever asked can tell what was sent from what wasn't.
    pub(crate) fn sign_clears(&self, mut sign: impl FnMut(MemberKey) -> bool) {
        self.clears.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| !sign(*k));
    }

    /// Takes back what nobody signed yet. Whether there was such a one.
    pub(crate) fn drop_clear(&self, who: MemberKey) -> bool {
        let mut all = self.clears.lock().unwrap_or_else(|e| e.into_inner());
        let had = all.len();
        all.retain(|k| *k != who);
        all.len() < had
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A new view's snapshot: the newest, kept by its frame; those older than [`KEEP`] behind it go.
    pub fn keep(&self, snap: Arc<WorldSnapshot>) {
        let f = snap.frame().0;
        let mut g = self.lock();
        g.kept.retain(|&k, _| k + self.keep_frames >= f);
        g.kept.insert(f, snap.clone());
        g.latest = snap;
        g.published += 1;
        drop(g);
        self.fresh.notify_all();
    }

    /// The newest snapshot, and how many [`ApiShared::keep`] has had, once that count is past `seen` or `timeout` has
    /// passed: the build thread's wait (builds.rs). It returns at once when `seen` is behind.
    pub fn wait_newer(&self, seen: u64, timeout: Duration) -> (u64, Arc<WorldSnapshot>) {
        let g = self.lock();
        let wait = self.fresh.wait_timeout_while(g, timeout, |g| g.published <= seen);
        let (g, _) = wait.unwrap_or_else(|e| e.into_inner());
        (g.published, g.latest.clone())
    }

    /// The newest snapshot.
    pub fn newest(&self) -> Arc<WorldSnapshot> {
        self.lock().latest.clone()
    }

    /// The domain's state now, the world and its physics of one frame, for a save: made by the simulation's thread at its
    /// next tick, or its last state if it has ended. `None` if no simulation answers within `timeout`.
    pub fn state_to_save(&self, timeout: Duration) -> Option<ToSave> {
        let mut g = self.to_save.lock().unwrap_or_else(|e| e.into_inner());
        if g.served && !g.ended {
            g.state = None;
            self.wanted.store(true, Ordering::Release);
            let wait = self.answered.wait_timeout_while(g, timeout, |g| g.state.is_none() && !g.ended);
            g = wait.unwrap_or_else(|e| e.into_inner()).0;
            self.wanted.store(false, Ordering::Release);
        }
        if g.ended { g.state.clone() } else { g.state.take() }
    }

    /// Whether a save waits for the state now (the simulation's thread, each tick).
    pub fn state_wanted(&self) -> bool {
        self.wanted.load(Ordering::Acquire)
    }

    /// From now on a simulation answers [`ApiShared::state_to_save`].
    pub fn serves_state(&self) {
        self.to_save.lock().unwrap_or_else(|e| e.into_inner()).served = true;
    }

    /// The simulation's answer; its `last`, at its end, stands for every later question.
    pub fn give_state(&self, state: Option<ToSave>, last: bool) {
        self.wanted.store(false, Ordering::Release);
        let mut g = self.to_save.lock().unwrap_or_else(|e| e.into_inner());
        (g.state, g.ended) = (state, last);
        drop(g);
        self.answered.notify_all();
    }

    /// The replica's world at `Cv`, as `final_()` reads it: the build thread's final state.
    pub fn agreed_snapshot(&self) -> Arc<WorldSnapshot> {
        self.lock().agreed.clone()
    }

    /// The replica rolled back to the state at frame `k`: every kept snapshot above it belongs to the timeline it
    /// replaced. The one at `k` is the state it restored, so it stays.
    pub fn rolled_back(&self, k: Frame) {
        self.lock().kept.retain(|&f, _| f <= k.0);
    }

    /// The live line starts again at another player's image: no kept snapshot is of it. `latest()` keeps the last
    /// published one, which the view keeps too, until the next view.
    pub fn restarted(&self) {
        self.lock().kept.clear();
    }

    /// The replica's world at `Cv` (`final_()`). pe-api's final reads never go back (@engine-architect, F5 row 1): a
    /// snapshot older than the one kept is counted ([`ApiShared::agreed_older`]) and not taken, so a reader that saw
    /// frame f final never then sees a frame below f. The replica's agreed snapshot can step back (a re-run's swap
    /// makes the newest ring key at or below the settled frame non-current, or the ring thins); the one kept is still
    /// this machine's quorum state at its frame.
    pub fn agreed(&self, snap: Arc<WorldSnapshot>) {
        let mut g = self.lock();
        if snap.frame() < g.agreed.frame() {
            g.agreed_older += 1;
            return;
        }
        g.agreed = snap;
    }

    /// How many agreed snapshots came in below the one kept ([`ApiShared::agreed`]).
    pub fn agreed_older(&self) -> u64 {
        self.lock().agreed_older
    }

    /// The member's chain and the seq its next entry gets, as step 2 left them.
    pub fn draft(&self, chain: ChainId, next: u64) {
        self.lock().draft = Some((chain, next));
    }

    pub fn caught_up(&self, caught_up: bool) {
        let mut g = self.lock();
        g.caught_up = caught_up;
        g.caught_up_once |= caught_up;
    }

    /// This machine opened the domain, so its world is complete from the first frame, and only a joiner's has to come first.
    /// Without this, a PC that can't quite run its home at full speed never caught up even once: its saved scripts never
    /// started, and every change by an agent, a menu or a spawn button was refused as `not_ready`.
    pub fn opened_here(&self) {
        self.lock().caught_up_once = true;
    }

    /// Whether a join this machine admits holds script commits back: pe-api answers them `unavailable` (app.md 4).
    pub fn joining(&self, joining: bool) {
        self.lock().joining = joining;
    }

    /// The scripts this machine can't run, for session_info (S6's `scripts_not_running`): the attester's thread
    /// sets them after each pass (builds.rs).
    /// Who isn't responding here, from the simulation thread (crate::responding).
    pub fn not_responding(&self, list: Vec<(MemberKey, u32)>) {
        self.lock().not_responding = list;
    }

    /// What tests read, from the simulation thread, about once a second.
    pub fn parts(&self, parts: pe_seams::world_api::Parts) {
        self.lock().parts = Some(parts);
    }

    /// Whether anybody has asked for what tests read: the simulation gives what costs something only then.
    pub fn parts_asked(&self) -> bool {
        self.parts_asked.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// What only the simulation knows of the cells `me` has here.
    pub fn cells(&self, me: MemberKey, held: crate::cells_told::Held) {
        self.lock().cells = Some((me, held));
    }

    /// The pairs this machine compares by frame signatures, from the simulation thread (crate::desync; M2 F2).
    pub fn pairs(&self, list: Vec<pe_seams::PairView>) {
        self.lock().pairs = list;
    }

    pub fn scripts_not_running(&self, list: Vec<(AssetId, Frame, String)>) {
        self.lock().scripts_not_running = list;
    }

    /// What `watch`'s `session` is told since the last call (api.md 5.4), at each publication: who joined and who left, once
    /// that is settled; this machine falling behind for a while, and being back; and that other scripts don't run here now.
    /// Whoever is there when this machine first catches up never joined, and it never tells of its own player: its admission
    /// can settle after it has caught up. The first time it catches up is always told, however soon: a change refused as
    /// `not_ready` says to wait for that.
    pub fn session_news(&self, now: Instant) -> Vec<SessionEvent> {
        let mut g = self.lock();
        let mut news = Vec::new();
        // A joiner's settled world is an empty one until the settled frame has reached its import, which can be after it has
        // caught up (@engine-architect). No world is without players, so that one says nothing of who is here.
        let playing: Vec<MemberKey> = g.agreed.members().map(|(k, _)| k).filter(|k| *k != MemberKey::LOGIC).collect();
        let me = self.facts.me;
        let others = || playing.iter().filter(move |k| Some(**k) != me);
        if !playing.is_empty() && !g.told.members.as_ref().is_some_and(|told| others().eq(told)) {
            let is: BTreeSet<MemberKey> = others().copied().collect();
            let was = g.told.members.replace(is.clone());
            if let Some(was) = was.filter(|_| g.caught_up_once) {
                let brief = |k: &MemberKey| MemberBrief { member: (*k).into(), name: name_of(*k) };
                news.extend(is.difference(&was).map(|k| SessionEvent::Joined { member: brief(k) }));
                news.extend(was.difference(&is).map(|k| SessionEvent::Left { member: brief(k) }));
            }
        }
        if g.caught_up {
            let first = !std::mem::replace(&mut g.told.caught_up, true);
            if matches!(g.told.behind.take(), Some((_, true))) || first {
                news.push(SessionEvent::CaughtUp);
            }
        } else {
            let (since, told) = g.told.behind.get_or_insert((now, false));
            if !*told && now.saturating_duration_since(*since) >= BEHIND_TOLD {
                *told = true;
                news.push(SessionEvent::CatchingUp);
            }
        }
        let not_running = || g.not_running().map(|(a, _, why, news)| (a, news.then_some(why)));
        if !not_running().eq(g.told.not_running.iter().map(|(a, why)| (*a, why.as_ref()))) {
            let now: Vec<_> = not_running().map(|(a, why)| (a, why.cloned())).collect();
            let count = u32::try_from(now.len()).unwrap_or(u32::MAX);
            let was = std::mem::replace(&mut g.told.not_running, now.clone());
            // One that is tried again after all is no news: it was on the list, and still is.
            let told =
                |(a, why): &(AssetId, Option<String>)| was.iter().any(|(b, w)| a == b && (why.is_none() || why == w));
            if now.len() != was.len() || !now.iter().all(told) {
                news.push(SessionEvent::ScriptsNotRunning { count });
            }
        }
        news
    }

    /// The scripts whose build failed on this machine, as the attester last found them (`Attester::not_running`'s
    /// "its build here failed"), for pe-diverge: a rung-2 repair waiting on such a module's hold ends at once
    /// (divergence.md 4.2, build asymmetry).
    pub fn builds_failed_here(&self) -> Vec<AssetId> {
        (self.lock().scripts_not_running.iter())
            .filter(|(_, _, why)| why.starts_with(crate::builds::BUILD_FAILED_HERE))
            .map(|(asset, _, _)| *asset)
            .collect()
    }

    /// The scripts this machine's runner doesn't run (a bind it refused, with why) or that faulted, for session_info
    /// with the attester's: the simulation thread sets them after each publication (crate::scripts).
    pub fn runner_not_running(&self, list: Vec<(AssetId, Frame, String)>) {
        self.lock().runner_not_running = list;
    }

    /// The saved scripts that don't run yet and why, for session_info with the others: [`crate::starting`]'s thread sets
    /// them when they change.
    pub fn not_started(&self, list: Vec<crate::starting::Waiting>) {
        self.lock().not_started = list;
    }

    /// Asks this machine to try to start script `a` again: the button on the script's page.
    pub fn start_again(&self, a: AssetId) {
        self.lock().start_asked.push(a);
    }

    /// Takes what [`ApiShared::start_again`] was asked.
    pub fn asked_to_start(&self) -> Vec<AssetId> {
        std::mem::take(&mut self.lock().start_asked)
    }

    /// Whether this machine's replica is caught up ([`ApiShared::caught_up`]).
    pub fn is_caught_up(&self) -> bool {
        self.lock().caught_up
    }

    /// Whether it has been at least once, or opened the domain, so its world is complete (`SessionFacts::caught_up_once`).
    pub fn was_caught_up(&self) -> bool {
        self.lock().caught_up_once
    }

    /// What the runner computed the world's order from, for a commit's `order` lines (crate::order_notes): the
    /// simulation thread sets it after each publication; the replica gives out the same `Arc` while it doesn't change.
    pub fn order_inputs(&self, inputs: Arc<pe_seams::replica::OrderInputs>) {
        let mut g = self.lock();
        if !Arc::ptr_eq(&g.order, &inputs) {
            g.order = inputs;
        }
    }

    /// The members whose links are up (pe-api's `here`, without this machine): pe-net's `LinkUp` and `LinkDown`, from
    /// the members already linked when the session started ([`crate::sim::Sim::with_linked`]).
    pub fn here(&self) -> BTreeSet<MemberKey> {
        self.lock().here.clone()
    }

    /// This machine's member, if it plays.
    pub fn me(&self) -> Option<MemberKey> {
        self.facts.me
    }

    /// A member's link came up or went down (pe-net's `LinkUp`, `LinkDown`).
    pub fn link(&self, member: MemberKey, up: bool) {
        let mut g = self.lock();
        if up {
            g.here.insert(member);
        } else {
            g.here.remove(&member);
        }
    }

    /// Whether `entry`'s transaction is already indexed.
    pub fn has_edit(&self, entry: &EntryRef) -> bool {
        self.lock().edits.by_entry.contains_key(entry)
    }

    /// An edit entry's transaction, with its payload's length: this machine's own when step 2 submits it, anyone's
    /// when a view's change record names it.
    pub fn index_edit(&self, entry: EntryRef, tx: Arc<Transaction>, bytes: usize) {
        self.lock().edits.insert(entry, tx, bytes);
    }
}

/// The transactions of the edit entries the views named, oldest dropped first past either cap.
#[derive(Default)]
struct EditIndex {
    by_entry: HashMap<EntryRef, Arc<Transaction>>,
    order: VecDeque<(EntryRef, usize)>,
    bytes: usize,
}

impl EditIndex {
    fn insert(&mut self, entry: EntryRef, tx: Arc<Transaction>, bytes: usize) {
        if self.by_entry.insert(entry, tx).is_some() {
            return;
        }
        self.order.push_back((entry, bytes));
        self.bytes += bytes;
        while self.order.len() > EDITS_MAX || self.bytes > EDIT_BYTES_MAX {
            let Some((old, n)) = self.order.pop_front() else { break };
            self.by_entry.remove(&old);
            self.bytes -= n;
        }
    }
}

/// The member's name as the pages show it ([`crate::player_name::known`]), else "member " and its key's first four
/// bytes in hex.
fn name_of(key: MemberKey) -> String {
    let short = || format!("member {:02x}{:02x}{:02x}{:02x}", key.0[0], key.0[1], key.0[2], key.0[3]);
    crate::player_name::known(key).unwrap_or_else(short)
}

/// pe-api's `WorldSource` over [`ApiShared`] (app.md 3.1).
pub struct ApiWorld(pub Arc<ApiShared>);

impl WorldSource for ApiWorld {
    fn latest(&self) -> Arc<WorldSnapshot> {
        self.0.newest()
    }

    fn order_inputs(&self) -> Arc<pe_seams::replica::OrderInputs> {
        self.0.lock().order.clone()
    }

    fn final_(&self) -> Arc<WorldSnapshot> {
        self.0.lock().agreed.clone()
    }

    fn at(&self, frame: world_api::Frame) -> Option<Arc<WorldSnapshot>> {
        self.0.lock().kept.get(&frame).cloned()
    }

    /// M1 has no head object, so `"me"` is refused by name, and the rule that agents don't move their user (api.md
    /// 10.6) has nothing to protect: re-check it when heads arrive.
    fn head_of(&self, _member: MemberId) -> Option<world_api::ObjectId> {
        None
    }

    /// This machine's member: its chain and next seq as step 2 left them, so a dry run made while the edit queue is
    /// empty names the seq the edit gets (its entry goes first in its frame). Anyone else: a chain of seq 1, whose
    /// ids are only provisional, as every dry run's are.
    fn draft_for(&self, member: MemberId) -> Draft {
        let author: MemberKey = member.into();
        let line = self.0.facts.line;
        match (self.0.facts.me, self.0.lock().draft) {
            (Some(me), Some((chain, seq))) if me == author => Draft { author, line, chain, seq },
            _ => Draft { author, line, chain: ChainId::new(line, author, [0; 32]), seq: 1 },
        }
    }

    fn put_blobs(&self, blobs: &[Vec<u8>]) {
        let store = self.0.lock().latest.blob_store().clone();
        for b in blobs {
            store.put(b);
        }
    }

    fn edit(&self, entry: EntryRef) -> Option<Arc<Transaction>> {
        self.0.lock().edits.by_entry.get(&entry).cloned()
    }

    fn member_name(&self, member: MemberId) -> Option<String> {
        Some(name_of(member.into()))
    }

    fn parts(&self) -> Option<pe_seams::world_api::Parts> {
        self.0.parts_asked.store(true, std::sync::atomic::Ordering::Relaxed);
        let (parts, cells, latest) = {
            let g = self.0.lock();
            (g.parts.clone(), g.cells.clone(), g.latest.clone())
        };
        let mut parts = parts?;
        if let Some((me, held)) = cells {
            (parts.cells, parts.holds) = crate::cells_told::told(&latest, me, &held);
        }
        Some(parts)
    }

    fn session(&self) -> SessionFacts {
        let g = self.0.lock();
        let here = self.0.facts.me.iter().chain(g.here.iter()).copied().collect::<BTreeSet<_>>();
        SessionFacts {
            world_name: self.0.facts.world_name.clone(),
            line: self.0.facts.line,
            here: here.into_iter().map(MemberId::from).collect(),
            // pe-net's link statistics don't reach the simulation thread yet; a replica catching up is the one
            // state this machine knows of itself.
            link: if g.caught_up { Link::Fine } else { Link::CatchingUp },
            caught_up: g.caught_up,
            caught_up_once: g.caught_up_once,
            tick_hz: self.0.facts.rate.hz(),
            agents_move_user: false,
            joining: g.joining,
            not_responding: g.not_responding.iter().map(|(k, s)| (MemberId::from(*k), *s)).collect(),
            pairs: g.pairs.clone(),
            scripts_not_running: g
                .not_running()
                .map(|(script, since, why, _)| NotRunning { script, object: None, since, why: why.clone() })
                .collect(),
        }
    }
}

/// The MCP thread (app.md 1, 3.1): pe-mcp's transports over a WorldApi on a tokio runtime of 2 workers, whose
/// handlers call the API through `spawn_blocking` (WS-api O9). It runs until the agent pe-mcp launched exits, or until
/// [`McpThread::stop`]; either way pe-mcp revokes its tokens.
pub struct McpThread {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<JoinHandle<io::Result<Option<ExitStatus>>>>,
    #[cfg(test)]
    handle: tokio::runtime::Handle,
}

/// How long stopping waits for the runtime's blocking calls, such as an agent's `watch` long poll (up to 30 s): they
/// hold only the API and finish by themselves, and pe-app is exiting (@api-eng's Medium on slice 2).
const MCP_SHUTDOWN: Duration = Duration::from_millis(100);

/// Start the MCP thread over `api` with pe-mcp's `opts` (its transports, the agent's command line and grant).
pub fn spawn_mcp(api: Arc<dyn WorldApi>, opts: HostOpts) -> io::Result<McpThread> {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let rt =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("pe-mcp").enable_all().build()?;
    #[cfg(test)]
    let handle = rt.handle().clone();
    let thread = thread::Builder::new().name("mcp".into()).spawn(move || {
        let served = rt.block_on(async move {
            // Said at once (@design-reviewer's L2): otherwise only the quit's `stop_mcp` would tell.
            let mut hosted = host::start(api, &opts)
                .await
                .inspect_err(|e| crate::err!("pe-app: the MCP server didn't start: {e}"))?;
            tokio::select! {
                exited = hosted.wait() => exited,
                _ = stopped => Ok(None),
            }
        });
        rt.shutdown_timeout(MCP_SHUTDOWN);
        served
    })?;
    Ok(McpThread {
        stop: Some(stop),
        thread: Some(thread),
        #[cfg(test)]
        handle,
    })
}

impl McpThread {
    /// Stop the transports, and the agent with them if pe-mcp launched it, and wait for the thread. The agent's exit
    /// status if it had already exited; an error if the transports never started.
    pub fn stop(mut self) -> io::Result<Option<ExitStatus>> {
        self.tell_to_stop();
        self.join_thread()
    }

    /// Tells the transports to stop, without waiting ([`McpThread::stop_within`] waits).
    pub fn tell_to_stop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
    }

    /// [`McpThread::stop`], waiting at most `within` for the thread (a session change, once pe-api's ports have closed
    /// and woken its long polls; app.md 4.1). `None` if it was left behind, to end by itself.
    pub fn stop_within(mut self, within: Duration) -> Option<io::Result<Option<ExitStatus>>> {
        self.tell_to_stop();
        let until = std::time::Instant::now() + within;
        while self.thread.as_ref().is_some_and(|t| !t.is_finished()) {
            if std::time::Instant::now() >= until {
                return None;
            }
            thread::sleep(Duration::from_millis(5));
        }
        Some(self.join_thread())
    }

    fn join_thread(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(r)) => r,
            Some(Err(_)) => Err(io::Error::other("the MCP thread panicked")),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts { world_name: "Pit".into(), line: LineId(pe_seams::Hash([1; 32])), rate: SimRate::DEFAULT, me: None }
    }

    /// A world snapshot at `frame`: an empty pe-world world stepped to it.
    fn snap(frame: u64) -> Arc<WorldSnapshot> {
        let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
        w.set_frame(Frame(frame));
        w.snapshot(Frame(0))
    }

    #[test]
    fn kept_snapshots_serve_two_seconds_and_a_rollback_drops_those_above_the_restored_frame() {
        let s = ApiShared::new(snap(0), facts());
        let w = ApiWorld(Arc::new(s));
        for f in [10, 60, 130, 140] {
            w.0.keep(snap(f));
        }
        let kept = |w: &ApiWorld| w.0.lock().kept.keys().copied().collect::<Vec<_>>();
        assert_eq!(kept(&w), vec![60, 130, 140], "2 s at 60 Hz reaches 120 frames behind the newest: 0 and 10 went");
        w.0.keep(snap(200));
        assert_eq!(kept(&w), vec![130, 140, 200]);
        w.0.rolled_back(Frame(140));
        assert_eq!(kept(&w), vec![130, 140], "the restored state's frame stays");
        assert!(w.at(200).is_none() && w.at(140).is_some());
        assert_eq!(w.latest().frame(), Frame(200), "latest is the last published until the next view");
        w.0.restarted();
        assert!(w.at(140).is_none());
    }

    #[test]
    fn final_is_frame_0_until_an_agreed_snapshot_comes() {
        let w = ApiWorld(Arc::new(ApiShared::new(snap(0), facts())));
        assert_eq!(w.final_().frame(), Frame(0));
        w.0.keep(snap(90));
        assert_eq!(w.final_().frame(), Frame(0), "a published view is not final");
        w.0.agreed(snap(64));
        assert_eq!(w.final_().frame(), Frame(64));
        // (F5 row 1) An older agreed snapshot doesn't take final back: it is counted and not taken.
        w.0.agreed(snap(60));
        assert_eq!((w.final_().frame(), w.0.agreed_older()), (Frame(64), 1));
        w.0.agreed(snap(64));
        w.0.agreed(snap(72));
        assert_eq!((w.final_().frame(), w.0.agreed_older()), (Frame(72), 1));
    }

    /// (api.md 5.4) Whoever watches the session hears who joined and who left, that this machine is behind for a while and
    /// back, and that a script stopped or started running here. Each once, and nothing while nothing changes.
    #[test]
    fn a_watcher_of_the_session_is_told_what_changes_once() {
        let me = MemberKey([9; 32]);
        let s = ApiShared::new(snap(0), Facts { me: Some(me), ..facts() });
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let with = |frame: u64, keys: &[u8]| {
            let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
            keys.iter().for_each(|k| w.set_member(MemberKey([*k; 32]), pe_world::perm::EDIT));
            w.set_frame(Frame(frame));
            w.snapshot(Frame(0))
        };
        let joined = |k: u8| (MemberId::from(MemberKey([k; 32])), true);
        let who = |news: Vec<SessionEvent>| -> Vec<(MemberId, bool)> {
            let one = |e| match e {
                SessionEvent::Joined { member } => (member.member, true),
                SessionEvent::Left { member } => (member.member, false),
                other => panic!("{other:?}"),
            };
            news.into_iter().map(one).collect()
        };
        assert_eq!(s.session_news(at(0)), []);
        s.agreed(with(5, &[1]));
        assert_eq!(s.session_news(at(100)), []);
        s.agreed(with(10, &[1, 2]));
        assert_eq!(s.session_news(at(900)), [], "they were there before it caught up, and it isn't late for long");
        assert_eq!(s.session_news(at(1000)), [SessionEvent::CatchingUp]);
        assert_eq!(s.session_news(at(5000)), []);
        s.caught_up(true);
        assert_eq!(s.session_news(at(5100)), [SessionEvent::CaughtUp]);
        assert_eq!(s.session_news(at(5200)), []);
        // A short delay is nothing to tell.
        s.caught_up(false);
        assert_eq!(s.session_news(at(6000)), []);
        s.caught_up(true);
        assert_eq!(s.session_news(at(6500)), []);

        s.agreed(with(15, &[1, 2, 9]));
        assert_eq!(s.session_news(at(6550)), [], "its own admission, settled only now");
        s.agreed(with(20, &[1, 2, 3, 9]));
        assert_eq!(who(s.session_news(at(6600))), [joined(3)]);
        s.agreed(with(30, &[1, 3, 4]));
        assert_eq!(who(s.session_news(at(6700))), [joined(4), (MemberId::from(MemberKey([2; 32])), false)]);
        assert_eq!(s.session_news(at(6800)), []);

        let row = |a: u8, why: &str| ([a; 32], Frame(5), why.to_string());
        let count = |count| [SessionEvent::ScriptsNotRunning { count }];
        s.scripts_not_running(vec![row(1, "not built here")]);
        assert_eq!(s.session_news(at(6900)), count(1));
        // The runner says so of the same one, and of another.
        s.runner_not_running(vec![row(1, "not held"), row(2, "it faulted")]);
        assert_eq!(s.session_news(at(7000)), count(2));
        assert_eq!(s.session_news(at(7100)), []);
        // Nothing that `session` shows: the runner's reason for the one that isn't built here, and only since when.
        s.runner_not_running(vec![row(1, "it faulted"), row(2, "it faulted")]);
        assert_eq!(s.session_news(at(7110)), []);
        s.scripts_not_running(vec![([1; 32], Frame(6), "not built here".to_string())]);
        assert_eq!(s.session_news(at(7120)), []);
        s.runner_not_running(vec![row(1, "not held"), row(2, "it won't bind")]);
        assert_eq!(s.session_news(at(7200)), count(2), "another reason is news too");
        let saved = |why: &str, gave_up| {
            s.not_started(vec![crate::starting::Waiting { script: [3; 32], why: why.to_string(), gave_up }]);
            let last = s.lock().not_running().last().map(|(a, _, why, _)| (a, why.clone()));
            assert_eq!(last, Some(([3; 32], why.to_string())), "`session` says how far it is");
        };
        saved("it is being built", false);
        assert_eq!(s.session_news(at(7210)), count(3), "a saved script that waits to be started");
        saved("it is about to start", false);
        assert_eq!(s.session_news(at(7220)), [], "it only gets nearer");
        saved("it doesn't build", true);
        assert_eq!(s.session_news(at(7230)), count(3), "given up");
        saved("it is being built", false);
        assert_eq!(s.session_news(at(7240)), [], "somebody asked to try again");
        saved("it doesn't build", true);
        assert_eq!(s.session_news(at(7245)), count(3), "and that gave up too");
        s.scripts_not_running(vec![]);
        s.runner_not_running(vec![]);
        assert_eq!(s.session_news(at(7250)), count(1));
        s.not_started(vec![]);
        assert_eq!(s.session_news(at(7300)), count(0));

        // Caught up at once: an agent whose change was refused before that waits for it.
        let s = ApiShared::new(snap(0), facts());
        assert_eq!(s.session_news(at(0)), []);
        s.caught_up(true);
        assert_eq!(s.session_news(at(500)), [SessionEvent::CaughtUp]);
        s.caught_up(false);
        assert_eq!(s.session_news(at(1000)), []);
        s.caught_up(true);
        assert_eq!(s.session_news(at(1500)), [], "only the first time");
        // Its first settled world came only after that, as a joiner's can: whoever is in it was there. (And a player alone
        // hears of the first one to come.)
        s.agreed(with(10, &[1, 2]));
        assert_eq!(s.session_news(at(1600)), []);
        s.agreed(with(20, &[1, 2, 3]));
        assert_eq!(who(s.session_news(at(1700))), [joined(3)]);
        let s = ApiShared::new(snap(0), Facts { me: Some(me), ..facts() });
        s.caught_up(true);
        s.agreed(with(10, &[9]));
        assert_eq!(s.session_news(at(0)), [SessionEvent::CaughtUp]);
        s.agreed(with(20, &[4, 9]));
        assert_eq!(who(s.session_news(at(100))), [joined(4)]);
    }

    #[test]
    fn the_edit_index_drops_the_oldest_past_its_byte_cap() {
        let mut ix = EditIndex::default();
        let tx = Transaction {
            inline: vec![],
            actor: pe_world::edit::Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![],
            blobs: vec![],
        };
        let e = |n: u8| EntryRef(pe_seams::Hash([n; 32]));
        let tx = Arc::new(tx);
        ix.insert(e(1), tx.clone(), EDIT_BYTES_MAX / 2);
        ix.insert(e(2), tx.clone(), EDIT_BYTES_MAX / 2);
        ix.insert(e(2), tx.clone(), EDIT_BYTES_MAX / 2);
        assert_eq!((ix.order.len(), ix.bytes), (2, EDIT_BYTES_MAX), "an entry indexed twice counts once");
        ix.insert(e(3), tx, 1);
        assert!(!ix.by_entry.contains_key(&e(1)) && ix.by_entry.contains_key(&e(3)));
        assert_eq!(ix.bytes, EDIT_BYTES_MAX / 2 + 1);
    }

    fn grant() -> pe_mcp::auth::Grant {
        pe_mcp::auth::Grant {
            member: MemberId::from(MemberKey([2; 32])),
            producer: world_api::Producer {
                kind: world_api::ProducerKind::Agent,
                harness: None,
                principal: None,
                requested_by: None,
            },
            confirm: false,
        }
    }

    /// The MCP thread serves its pipe until stopped, and reports transports that never started.
    #[test]
    fn the_mcp_thread_serves_until_stopped_and_reports_a_start_that_failed() {
        let ports = Ports::new(snap(0), facts(), || {});
        let mut opts = HostOpts::new(grant());
        opts.pipe = true;
        let mcp = spawn_mcp(ports.api(), opts).expect("the thread");
        assert_eq!(mcp.stop().expect("served, then stopped"), None, "no agent was launched");
        let none = spawn_mcp(ports.api(), HostOpts::new(grant())).expect("the thread");
        assert_eq!(none.stop().map_err(|e| e.kind()), Err(io::ErrorKind::InvalidInput), "no transport asked for");
    }

    /// Turning agent access off ends the running session's MCP thread at once, and no later session starts one
    /// (crate::agents). Red with a later session starting its own.
    #[test]
    fn agent_access_turned_off_stops_now_and_stays_off_for_the_run() {
        let ports = Ports::new(snap(0), facts(), || {});
        let mut opts = HostOpts::new(grant());
        opts.pipe = true;
        let agents = crate::agents::Agents::default();
        let slot = agents.run(|| spawn_mcp(ports.api(), opts.clone())).expect("the thread");
        assert!(slot.lock().unwrap().is_some(), "it serves");
        assert_eq!(agents.turn_off(Duration::from_secs(20)), 0, "it ended");
        assert!(slot.lock().unwrap().is_none(), "nothing is left for the session to stop");
        let later = agents.run(|| spawn_mcp(ports.api(), opts)).expect("no error");
        assert!(later.lock().unwrap().is_none(), "a later session starts none");
    }

    /// Stopping doesn't wait out a blocking API call in flight, such as an agent's 30 s `watch` (@api-eng's Medium on
    /// slice 2).
    #[test]
    fn stopping_the_mcp_thread_does_not_wait_for_a_blocking_call() {
        let ports = Ports::new(snap(0), facts(), || {});
        let mut opts = HostOpts::new(grant());
        opts.pipe = true;
        let mcp = spawn_mcp(ports.api(), opts).expect("the thread");
        mcp.handle.spawn_blocking(|| thread::sleep(Duration::from_secs(30)));
        let started = std::time::Instant::now();
        assert_eq!(mcp.stop().expect("stopped"), None);
        assert!(started.elapsed() < Duration::from_secs(5), "stopping took {:?}", started.elapsed());
    }

    #[test]
    fn the_session_lists_this_machine_s_member_and_those_whose_links_are_up_once_each() {
        let me = MemberKey([2; 32]);
        let other = MemberKey([3; 32]);
        let w = ApiWorld(Arc::new(ApiShared::new(snap(0), Facts { me: Some(me), ..facts() })));
        assert_eq!(w.session().here, vec![MemberId::from(me)]);
        w.0.link(other, true);
        w.0.link(me, true);
        assert_eq!(w.session().here, vec![MemberId::from(me), MemberId::from(other)]);
        w.0.link(other, false);
        assert_eq!(w.session().here, vec![MemberId::from(me)]);
        w.0.draft(ChainId::new(w.0.facts.line, me, [9; 32]), 12);
        assert_eq!(w.draft_for(me.into()).seq, 12, "my chain's next seq");
        assert_eq!(w.draft_for(other.into()).seq, 1, "anyone else's is provisional");
    }
}
