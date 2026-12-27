//! The friend test's spawn buttons (S4; @item:primordial-engine/friend-test-xr-eng-s-slices-vr-pointers-menu-and):
//! Box, Sphere, Capsule and Box stack copy the plane's templates into `/Spawned`, and Clear deletes what is there.
//! Each is one pe-api `apply`, made as this machine's member, the same edit an agent or the inspector would make
//! (@world-model's interface: `create` from a template, which needs a `name`; app.md 4.2).
//!
//! - **Off the render thread:** the menu and the console only queue a job. A worker thread applies it and leaves a
//!   one-line status for the spawn panel and the console.
//! - **Where:** a button press gives the point in front of the head; the console's `spawn` uses a fixed point in
//!   front of the origin. A stack goes on the floor; the rest are dropped from where they appear. The console's
//!   `spawn <kind> <count>` (a self-test's way to fill the world: K4's R5', the shape limit) queues that many, each
//!   its own job, on a grid of their own ([`grid_at`]), so a hundred never land inside each other as the console's
//!   row of five, which repeats every 20, would put them.
//! - **Only on the plane:** the worker looks for `/Spawned` until it finds it, every [`LOOK_AGAIN`], and again before
//!   a job while it hasn't. A joiner's world is empty until the cut's state arrives, so a miss is never final
//!   (@engine-architect's M1 on S4). Until it is found (and in the ball pit, always) the panel isn't shown, and a job
//!   says that spawning needs the plane.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::api::{ApiShared, Ports};
use pe_seams::MemberKey;
use pe_seams::world_api::{
    ApiError, ApplyOpts, Caller, ConnectionId, Cursor, Filter, ObjRef, ObjectId, ObjectView, Outcome, Producer,
    ProducerKind, Query, RefusalCode, Scope, Selector, Status, Transaction, TxId, WorldApi,
};
use pe_world::WorldSnapshot;
use serde_json::{Value, json};

/// What a button or the console spawns: the plane's templates (pe-world `preset::plane_names`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Box,
    Sphere,
    Capsule,
    Stack,
    /// The mid-weight templates (pe-world `preset::MID`, after the 11-27 test): too heavy to lift, light enough to
    /// drag.
    Sack,
    Barrel,
    LowCrate,
    /// The heavy templates (pe-world `preset::HEAVY`, the friend test of 11-27): solid ground a player stands on.
    BigCrate,
    Platform,
    Slab,
    /// The Index (@ticket:primordial-engine/m2-a1-inspector-panel-that-shows-an-object-s-fie; @coordinator-opus):
    /// the inspector as an artifact, a hand-held rod copied from the box template and renamed
    /// [`crate::index::INDEX_NAME`]. While a local hand holds it, it shows what it points at ([`crate::index`]).
    Index,
}

impl Kind {
    /// Light to heavy, as the spawn panel lists them (@xr-eng), then the Index (an instrument, not a load).
    pub const ALL: [Kind; 11] = [
        Kind::Box,
        Kind::Sphere,
        Kind::Capsule,
        Kind::Stack,
        Kind::Sack,
        Kind::Barrel,
        Kind::LowCrate,
        Kind::BigCrate,
        Kind::Platform,
        Kind::Slab,
        Kind::Index,
    ];

    /// The copy's name: the template's, but for the Index.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Index => crate::index::INDEX_NAME,
            k => k.template(),
        }
    }

    /// The template it is copied from.
    pub fn template(self) -> &'static str {
        use pe_world::preset::plane_names as n;
        match self {
            Kind::Box => n::BOX,
            Kind::Sphere => n::SPHERE,
            Kind::Capsule => n::CAPSULE,
            Kind::Stack => n::STACK,
            Kind::Sack => n::SACK,
            Kind::Barrel => n::BARREL,
            Kind::LowCrate => n::LOW_CRATE,
            Kind::BigCrate => n::BIG_CRATE,
            Kind::Platform => n::PLATFORM,
            Kind::Slab => n::SLAB,
            Kind::Index => n::BOX,
        }
    }

    /// The console's word for it.
    pub fn word(self) -> &'static str {
        match self {
            Kind::Box => "box",
            Kind::Sphere => "sphere",
            Kind::Capsule => "capsule",
            Kind::Stack => "stack",
            Kind::Sack => "sack",
            Kind::Barrel => "barrel",
            Kind::LowCrate => "lowcrate",
            Kind::BigCrate => "crate",
            Kind::Platform => "platform",
            Kind::Slab => "slab",
            Kind::Index => "index",
        }
    }

    /// The half extents, m, of a template that stands on the floor: a heavy one's box (pe-world `preset::HEAVY`), or a
    /// mid-weight one's (`preset::MID`; a capsule's are its radius across and its radius plus half segment up). `None`
    /// for the small ones, which appear in the air.
    pub fn floor_half(self) -> Option<[f32; 3]> {
        use pe_world::components::shape_kind;
        let name = self.template();
        let heavy = pe_world::preset::HEAVY.iter().find(|h| h.0 == name).map(|h| h.1);
        heavy.or_else(|| {
            pe_world::preset::MID.iter().find(|m| m.0 == name).map(|&(_, kind, s, ..)| match kind {
                shape_kind::CAPSULE => [s[0], s[0] + s[1], s[0]],
                _ => s,
            })
        })
    }

    /// The root's height when it stands on the floor: a stack's root just above it, a floor kind's centre at its half
    /// height and the same gap; `None` for what appears in the air.
    pub fn on_floor(self) -> Option<f64> {
        match (self, self.floor_half()) {
            (Kind::Stack, _) => Some(FLOOR_GAP),
            (_, Some(h)) => Some(f64::from(h[1]) + FLOOR_GAP),
            _ => None,
        }
    }

    /// How far a counted spawn's next layer goes above the last (`grid_at`): a stack's or a floor kind's height and a
    /// little more, so it settles on the one below; a small one's [`GRID_STEP`], since it falls.
    pub fn layer_height(self) -> f64 {
        match (self, self.floor_half()) {
            (Kind::Stack, _) => STACK_LAYER,
            (_, Some(h)) => 2.0 * f64::from(h[1]) + 0.1,
            _ => GRID_STEP,
        }
    }

    /// How far apart two of it go on a grid or a row, m: the small ones' [`GRID_STEP`], a floor kind's width and
    /// 0.5 m more.
    pub fn spacing(self) -> f64 {
        self.floor_half().map_or(GRID_STEP, |h| 2.0 * f64::from(h[0].max(h[2])) + 0.5)
    }

    pub fn parse(w: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.word() == w)
    }
}

/// One job for the worker.
#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    /// A copy of the template with its root at this offset from the world's origin, in metres.
    Spawn(Kind, [f64; 3]),
    /// Delete everything under `/Spawned`.
    Clear,
    /// Add a built-in to the player's live home and retain the receipt for Clear.
    AddHome(String, Transaction),
    /// Clear only the surviving roots added through AddHome in this session.
    ClearHome,
    /// Delete everything this player made, wherever it is, in any world: an admin's, from Kin.
    ClearOf(MemberKey),
    /// Count what [`Job::ClearOf`] would delete, for its question.
    CountOf(MemberKey),
    /// Set the world's shape limit (`/World settings`' `Limits.max_shapes`, world-model.md 7.1): an ordinary edit,
    /// so every member switches at its frame.
    Limit(u32),
    /// Any change, named for the status line (My Domain's moves and take-outs, crate::mydomain): in any world, with
    /// or without `/Spawned`.
    Tx(String, Transaction),
}

/// How many things of whose a [`Job::CountOf`] found, and among how much.
pub type Counted = (MemberKey, usize, Reach);

/// Whether something was looked for in the whole domain, or only in what is here of one with a range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    All,
    Near,
}

impl Reach {
    fn of(world: &WorldSnapshot) -> Reach {
        if world.has_everything() { Reach::All } else { Reach::Near }
    }
}

/// What is said after deleting what is here, where more may be elsewhere.
const FARTHER: &str = "There may be more farther away.";

/// How often the worker looks for `/Spawned` while it hasn't found it.
pub const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_millis(500);
/// The parent spawns go under (pe-world `preset::plane_names::SPAWNED`).
pub const SPAWNED: &str = "/Spawned";
/// Deletes per transaction while clearing (a quarter of pe-world's 4,096 ops), and the most rounds a clear takes: each
/// round reads every child of `/Spawned` and deletes those not yet sent, so a second round only finds what was spawned
/// meanwhile.
const CLEAR_BATCH: usize = 1024;
const CLEAR_ROUNDS: usize = 4;
/// The longest the worker waits out pe-api's change rate for one change (api.md 9.3: 20 a second, a burst of 40) before
/// it gives up and says so: a counted spawn queues a hundred at once, and a clear of 500 is 16 changes (K4's R5', where
/// 43 of 102 stacks were refused `rate_limited`). A quick second press of a button can meet the same limit.
pub const RATE_PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);
/// The longest one wait, whatever `retry_after_ms` says.
const RATE_WAIT_MAX: std::time::Duration = std::time::Duration::from_secs(1);
/// The in-process caller's connection: far from pe-mcp's, which count up from 1.
const CONNECTION: ConnectionId = ConnectionId(u64::MAX - 7);
/// Where the console's `spawn` puts a thing: 1 m in front of the origin, 0.8 m up (a stack on the floor), each one
/// 0.3 m to the right of the last, five to a row.
const CONSOLE_AT: [f64; 3] = [-0.6, 0.8, -1.0];

/// Where the console's counted `spawn <kind> <count>` starts its grid: 3 m in front of the origin, past the single
/// spawns' rows, 0.8 m up (a stack on the floor), [`GRID_ACROSS`] to a row [`GRID_STEP`] apart, each row
/// [`GRID_STEP`] further ahead, [`grid_rows`] rows to a layer, and each layer [`GRID_STEP`] above the last (a stack's
/// layers [`STACK_LAYER`] apart). A stack's boxes are 0.15 m across, so one that falls reaches its neighbours. The layer
/// keeps to the ground @world-chunks keeps clear of the course (x -4.5 to 7.0, z -3 to -30), and to
/// the floor's own edge less 1 m.
pub const GRID_AT: [f64; 3] = [-4.35, 0.8, -3.0];
pub const GRID_STEP: f64 = 0.3;
pub const GRID_ACROSS: u32 = 38;
/// The course's clear ground ends 30 m ahead (@world-chunks).
const GRID_FAR: f64 = 30.0;
/// The most one counted `spawn` queues: the build's shape limit (pe-world `MAX_SHAPES`, world-model.md 7.1). A world
/// whose `Limits` row says less refuses the rest; one that says more takes them in several counts.
pub const COUNT_MAX: u32 = pe_world::edit::MAX_SHAPES as u32;

/// Rows to a layer of the counted spawn's grid, `step` apart: as far as the course's clear ground, and the floor's
/// edge less 1 m.
pub fn grid_rows(step: f64) -> u32 {
    let far = GRID_FAR.min(pe_world::preset::PLANE_SIDE / 2.0 - 1.0);
    (((far + GRID_AT[2]) / step).floor() as u32 + 1).max(1)
}

/// The jobs' queue and their last status.
pub struct Spawner {
    tx: Mutex<Sender<Job>>,
    state: Arc<Mutex<State>>,
    /// Set by [`Spawner::stop`]: the worker takes no further job, queued or not.
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// The world's limits now, as the console's `limit` says them (a read, on the caller's thread).
    limits: Box<dyn Fn() -> String + Send + Sync>,
}

#[derive(Default)]
struct State {
    /// `/Spawned` has been found in this world. Never reset: it is the plane's root, which no edit deletes.
    available: bool,
    /// The last job's result, for the panel and the console.
    status: Option<String>,
    clear_status: Option<String>,
    /// What became of the last [`Job::ClearOf`], until Kin takes it.
    of_status: Option<String>,
    /// The last [`Job::CountOf`]'s answer, until Kin takes it.
    counted: Option<Counted>,
    /// Jobs queued and not yet done.
    pending: usize,
    /// Console spawns so far, for their row.
    console: u32,
    /// Counted console spawns so far, for their grid; back to 0 at a Clear.
    grid: u32,
}

/// The current session's spawner: a slot, since each session has its own over its own pe-api (app.md 4.1).
static INSTALLED: Mutex<Option<Arc<Spawner>>> = Mutex::new(None);

/// The session's spawner over `ports`, as `member`: a worker thread, and the handle the menu and the console use. It
/// takes the place of any spawner installed before, which the caller has stopped ([`uninstall_if`]).
pub fn install(ports: &Ports, member: MemberKey) -> Option<Arc<Spawner>> {
    let s = Spawner::start(ports, member)?;
    *INSTALLED.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.clone());
    Some(s)
}

/// Make `s`, started earlier ([`Spawner::start`]), the installed spawner: the domain this machine travelled to
/// (domain browser M2, B2).
pub fn put(s: &Arc<Spawner>) {
    *INSTALLED.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.clone());
}

/// Takes the installed spawner out only if it is `mine`: a session ending leaves another session's in place. The app
/// runs one session at a time, so the slot is the ending one's; in tests two sessions share one process (an opener and
/// a joiner on loopback), and the later one's install replaced the earlier's. `true` if `mine` was the installed one.
pub fn uninstall_if(mine: &Arc<Spawner>) -> bool {
    let mut slot = INSTALLED.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, mine)) {
        *slot = None;
        true
    } else {
        false
    }
}

impl Spawner {
    /// A spawner and its worker, not installed (for a test, or a second world).
    pub fn start(ports: &Ports, member: MemberKey) -> Option<Arc<Spawner>> {
        let (api, world) = (ports.api(), ports.shared.clone());
        let (tx, rx) = channel();
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let caller = person(member);
        let limits: Box<dyn Fn() -> String + Send + Sync> = {
            let (api, caller) = (api.clone(), caller.clone());
            Box::new(move || limits_now(&*api, &caller))
        };
        let (st, halt) = (state.clone(), stop.clone());
        let started = std::thread::Builder::new()
            .name("pe-spawn".into())
            .spawn(move || work(&*api, &world, &caller, &rx, &st, &halt));
        let worker = match started {
            Ok(h) => h,
            Err(e) => {
                crate::err!("pe-app: the spawn buttons won't work: their thread didn't start ({e})");
                return None;
            }
        };
        Some(Arc::new(Spawner { tx: Mutex::new(tx), state, stop, worker: Mutex::new(Some(worker)), limits }))
    }

    /// Stops the worker (a session ending): it takes no further job, a counted spawn's remaining ones included, and
    /// the job it is on ends within pe-api's wait for it. Waits up to `within` for the thread; `false` if it was left
    /// behind (it then ends by itself, its pe-api refusing as the session closes).
    pub fn stop(&self, within: Duration) -> bool {
        self.stop.store(true, Ordering::Release);
        // A dead sender in place of the queue's, so a worker waiting for a job wakes and ends.
        let (dead, _) = channel();
        drop(std::mem::replace(&mut *self.tx.lock().unwrap_or_else(|e| e.into_inner()), dead));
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

/// The spawner [`install`] made for the current session, if any.
pub fn installed() -> Option<Arc<Spawner>> {
    INSTALLED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

impl Spawner {
    /// Queue a job; the worker checks for `/Spawned` before it. False if the worker has stopped.
    pub fn ask(&self, job: Job) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(job.clone()).is_err() {
            st.status = Some("The spawn thread has stopped".into());
            return false;
        }
        st.pending += 1;
        let queued = if st.pending > 1 { format!(" ({} queued)", st.pending) } else { String::new() };
        st.status = Some(match &job {
            Job::Spawn(k, _) => format!("{}: spawning…{queued}", k.name()),
            Job::Clear | Job::ClearHome => format!("Clearing…{queued}"),
            Job::ClearOf(k) => format!("Deleting what {} brought…{queued}", crate::leave::player(*k)),
            Job::CountOf(k) => format!("Counting what {} brought…{queued}", crate::leave::player(*k)),
            Job::Limit(n) => format!("Shape limit {n}: setting…{queued}"),
            Job::Tx(what, _) | Job::AddHome(what, _) => format!("{what}…{queued}"),
        });
        if matches!(job, Job::Clear | Job::ClearHome) {
            st.clear_status = st.status.clone();
        }
        true
    }

    pub(crate) fn clear_status(&self) -> Option<String> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clear_status.clone()
    }

    /// What became of the last [`Job::ClearOf`], or why the last [`Job::CountOf`] couldn't be done, once.
    pub(crate) fn take_of_status(&self) -> Option<String> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).of_status.take()
    }

    /// The last [`Job::CountOf`]'s answer, once.
    pub(crate) fn take_counted(&self) -> Option<Counted> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).counted.take()
    }

    /// Whether the panel should show: `/Spawned` has been found.
    pub fn available(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).available
    }

    /// The last job's result.
    pub fn status(&self) -> Option<String> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).status.clone()
    }

    /// The console's `limit` (the world's shape limit) and `limit shapes <n>` (a change to it, through the worker).
    pub fn on_limit(&self, args: &str) -> Result<String, String> {
        match parse_limit(args)? {
            Some(n) => {
                if self.ask(Job::Limit(n)) {
                    Ok(format!("limit shapes {n}: queued"))
                } else {
                    Err(self.status().unwrap_or_default())
                }
            }
            None => Ok((self.limits)()),
        }
    }

    /// The console's `spawn box|sphere|capsule|stack|clear` (@engine-architect), or `spawn <kind>
    /// <count>` for that many on the grid; `args` follows the word.
    pub fn on_command(&self, args: &str) -> Result<String, String> {
        let what = args.trim();
        let (jobs, said) = match parse_command(what)? {
            Command::Clear => {
                self.state.lock().unwrap_or_else(|e| e.into_inner()).grid = 0;
                (vec![Job::Clear], format!("spawn {what}: queued"))
            }
            Command::One(k) => {
                let n = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.console += 1;
                    st.console - 1
                };
                (vec![Job::Spawn(k, console_at(k, n))], format!("spawn {what}: queued"))
            }
            Command::Many(k, count) => {
                let first = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.grid += count;
                    st.grid - count
                };
                let jobs = (first..first + count).map(|n| Job::Spawn(k, grid_at(k, n))).collect();
                (jobs, format!("spawn {what}: queued {count} on the grid"))
            }
        };
        for job in jobs {
            if !self.ask(job) {
                return Err(self.status().unwrap_or_default());
            }
        }
        Ok(said)
    }
}

/// What the console's `spawn` was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Clear,
    /// One, in the console's row.
    One(Kind),
    /// That many, 1 to [`COUNT_MAX`], on the grid.
    Many(Kind, u32),
}

/// The console's `spawn` arguments: `clear`, a kind, or a kind and a count.
pub fn parse_command(what: &str) -> Result<Command, String> {
    let words: Vec<&str> = what.split_whitespace().collect();
    let kind = |w: &str| Kind::parse(w).ok_or_else(|| format!("`spawn {what}`: say {} or clear", words_list()));
    match words[..] {
        ["clear"] => Ok(Command::Clear),
        [w] => Ok(Command::One(kind(w)?)),
        [w, n] => {
            let k = kind(w)?;
            match n.parse::<u32>() {
                Ok(c) if k.floor_half().is_some() && c > FLOOR_COUNT_MAX => Err(format!(
                    "`spawn {what}`: at most {FLOOR_COUNT_MAX} of a big kind at once, so they stay on the floor"
                )),
                Ok(c) if (1..=COUNT_MAX).contains(&c) => Ok(Command::Many(k, c)),
                _ => Err(format!("`spawn {what}`: a count is a whole number from 1 to {COUNT_MAX}")),
            }
        }
        _ => Err(format!("`spawn {what}`: say {} [count] or clear", words_list())),
    }
}

/// The kinds' console words, comma-separated.
fn words_list() -> String {
    Kind::ALL.map(Kind::word).join(", ")
}

/// The counted spawn's `n`-th place: [`GRID_ACROSS`] to a row from [`GRID_AT`], [`GRID_STEP`] apart, rows going
/// away from the origin; a stack on the floor.
pub fn grid_at(k: Kind, n: u32) -> [f64; 3] {
    let step = k.spacing();
    // A floor kind's rows are as wide as the small ones' (GRID_ACROSS × GRID_STEP), so fewer to a row; a layer
    // keeps to the clear ground (`grid_rows`), and the next layer goes above it.
    let across = ((f64::from(GRID_ACROSS) * GRID_STEP / step) as u32).max(1);
    let rows = grid_rows(step);
    let x = GRID_AT[0] + step * f64::from(n % across);
    let z = GRID_AT[2] - step * f64::from((n / across) % rows);
    let layer = f64::from(n / (across * rows));
    let y = match k.on_floor() {
        Some(y) => y + k.layer_height() * layer,
        None => GRID_AT[1] + GRID_STEP * layer,
    };
    [x, y, z]
}

/// A counted stack's layer height: a template stack stands about 0.77 m (five 0.15 m boxes and their gaps), so the
/// next layer starts clear of it and settles on top rather than inside (@design-reviewer's L1).
pub const STACK_LAYER: f64 = 0.8;

/// The console's `limit [shapes <n>]`: the world's shape limit now, or a change to it (an edit, agreed by every
/// member). `args` follows the word.
pub fn parse_limit(args: &str) -> Result<Option<u32>, String> {
    let words: Vec<&str> = args.split_whitespace().collect();
    match words[..] {
        [] => Ok(None),
        ["shapes", n] => match n.parse::<u32>() {
            Ok(v) if (1..=pe_world::components::SHAPES_CEILING).contains(&v) => Ok(Some(v)),
            _ => Err(format!("`limit shapes {n}`: a whole number from 1 to {}", pe_world::components::SHAPES_CEILING)),
        },
        _ => Err("say `limit` to see the world's limits, or `limit shapes <n>` to change the shape limit".into()),
    }
}

/// A shape-limit change's transaction: `/World settings`' `Limits.max_shapes`.
pub fn limit_tx(n: u32) -> Transaction {
    serde_json::from_value(json!({"label": format!("Shape limit {n}"), "ops": [{
        "op": "set", "id": SETTINGS, "field": "Limits.max_shapes", "value": n
    }]}))
    .expect("a limit change is a transaction")
}

/// The root that carries the world's `Limits` row (pe-world `preset::plane_names::SETTINGS`).
pub const SETTINGS: &str = "/World settings";

/// The world's shape limit and shape count now, for the console.
fn limits_now(api: &dyn WorldApi, c: &Caller) -> String {
    let q: Query = serde_json::from_value(json!({"where": {"path": SETTINGS}, "fields": ["Limits"]})).expect("a query");
    let shown = api
        .query(c, &q)
        .ok()
        .and_then(|r| serde_json::to_value(&r).ok())
        .and_then(|v| v["objects"][0]["components"]["Limits"]["max_shapes"].as_u64());
    match shown {
        Some(n) => format!("the world's shape limit is {n}"),
        None => format!("this world has no Limits row: its shape limit is the build's, {}", pe_world::edit::MAX_SHAPES),
    }
}

/// The console's `n`-th spawn's place: a row of five in front of the origin, a stack on the floor.
pub fn console_at(k: Kind, n: u32) -> [f64; 3] {
    if k.floor_half().is_some() {
        // A floor kind goes 1.5 m further out than the small ones' rows, its width apart, so it never lands on them.
        // Its places repeat every 9 (3 by 3): the 10th of a kind lands on the 1st, fine for a test session.
        let step = k.spacing();
        let z = CONSOLE_AT[2] - 1.5 - step * (1.0 + f64::from((n / 3) % 3));
        return [CONSOLE_AT[0] + step * f64::from(n % 3), k.on_floor().unwrap_or(0.0), z];
    }
    let x = CONSOLE_AT[0] + 0.3 * f64::from(n % 5);
    let z = CONSOLE_AT[2] - 0.4 * f64::from((n / 5) % 4);
    [x, k.on_floor().unwrap_or(CONSOLE_AT[1]), z]
}

/// The most one counted `spawn` of a floor kind (heavy or mid-weight) queues: four rows of the widest (the platform,
/// three to a row, 2.5 m apart) from [`GRID_AT`] reach 10.5 m ahead, inside the plane's floor (@xr-eng's L1 on
/// a306b59c).
pub const FLOOR_COUNT_MAX: u32 = 12;

/// A stack's root above the floor's top (at the origin's height), so its bottom box starts just clear of it.
pub const FLOOR_GAP: f64 = 0.01;

/// How close a spawn may appear to either hand: a body made overlapping a kinematic hand is pushed out hard
/// (@design-reviewer's L1 on S4).
pub const HAND_CLEAR_M: f64 = 0.25;

/// A button's place, as an offset from the world's origin: 0.5 m ahead of the head along its level forward and
/// 0.2 m below it (never under 0.3 m above the floor), 0.25 m left of centre, since the hand aims at the spawn panel
/// on the right. If a hand (`hands`, offsets from the origin) is within [`HAND_CLEAR_M`], the next spot further away
/// is tried: further left, then further ahead, then to the right. A stack stands on the floor 0.8 m ahead.
///
/// The floor's top is the session's origin, and the world's origin is `Pos::ORIGIN` [I: every pe-app session opens
/// at `Pos::ORIGIN` today (@world-model's L1 on S4)]; a session elsewhere would need `/Plane`'s position read here.
pub fn in_front(head: [f64; 3], forward: [f64; 3], k: Kind, hands: &[[f64; 3]]) -> [f64; 3] {
    let (fx, fz) = (forward[0], forward[2]);
    let len = (fx * fx + fz * fz).sqrt();
    let (fx, fz) = if len > 1e-6 { (fx / len, fz / len) } else { (0.0, -1.0) };
    // Left of the level forward: for forward -Z, left is -X.
    let (lx, lz) = (fz, -fx);
    // A floor kind stands on the floor far enough ahead that its near side clears the player's body (0.25 m around the
    // head's spot over the floor) by 0.2 m.
    let (ahead0, y) = match (k, k.floor_half()) {
        (Kind::Stack, _) => (0.8, FLOOR_GAP),
        // The copy is axis-aligned, so its reach back toward the player along the level forward is hx|fx| + hz|fz|.
        (_, Some(h)) => {
            (0.45 + f64::from(h[0]) * fx.abs() + f64::from(h[2]) * fz.abs(), k.on_floor().unwrap_or(FLOOR_GAP))
        }
        _ => (0.5, (head[1] - 0.2).max(0.3)),
    };
    let spot = |ahead: f64, left: f64| [head[0] + fx * ahead + lx * left, y, head[2] + fz * ahead + lz * left];
    // A floor kind is big, so a hand is measured to its surface (a point-to-box distance), a small thing's to its
    // centre.
    let half = k.floor_half().map_or([0.0; 3], |h| h.map(f64::from));
    let clear = |p: &[f64; 3]| {
        hands.iter().all(|h| {
            let d: f64 = (0..3).map(|i| ((h[i] - p[i]).abs() - half[i]).max(0.0).powi(2)).sum();
            d.sqrt() > HAND_CLEAR_M
        })
    };
    let tries = [(ahead0, 0.25), (ahead0, 0.55), (ahead0 + 0.3, 0.25), (ahead0 + 0.3, 0.0), (ahead0, -0.55)];
    tries.iter().map(|&(a, l)| spot(a, l)).find(clear).unwrap_or_else(|| spot(ahead0 + 0.6, 0.0))
}

/// This machine's member as a person at the controls (the producer a hand, as the editor's would be).
pub(crate) fn person(member: MemberKey) -> Caller {
    Caller {
        connection: CONNECTION,
        principal: "person".into(),
        member: member.into(),
        scopes: [Scope::Read, Scope::Edit].into_iter().collect(),
        producer: Producer { kind: ProducerKind::Hand, harness: None, principal: None, requested_by: None },
        confirm: false,
    }
}

/// A spawn's transaction: one `create` from the template under `/Spawned`, its root placed from the world's origin.
pub fn spawn_tx(k: Kind, at: [f64; 3]) -> Transaction {
    let set = match k {
        Kind::Index => json!({
            "Collider": {"size": crate::index::INDEX_HALF},
            "Renderer": {"size": crate::index::INDEX_HALF},
            "Standard": {"color": {"linear": crate::index::INDEX_COLOUR}}
        }),
        _ => json!({}),
    };
    copy_tx(k.template(), k.name(), at, set)
}

/// A copy of `template` under `/Spawned` named `name`, its root at `at` from the world's origin, with the components
/// in `set` (an object of component names to fields) written over the template's: how an artifact is spawned
/// ([`crate::artifact`]).
pub fn copy_tx(template: &str, name: &str, at: [f64; 3], set: Value) -> Transaction {
    let mut components = json!({"Transform": {"position": {"relative_to": "world_origin", "offset": at}}});
    if let (Some(c), Value::Object(set)) = (components.as_object_mut(), set) {
        c.extend(set);
    }
    serde_json::from_value(json!({"label": format!("Spawn {name}"), "ops": [{
        "op": "create", "template": template, "name": name, "parent": SPAWNED, "as": "$s", "components": components
    }]}))
    .expect("a spawn is a transaction")
}

/// A clear's transaction: a delete for each id.
pub fn clear_tx(ids: &[String]) -> Transaction {
    let ops: Vec<Value> = ids.iter().map(|id| json!({"op": "delete", "id": id})).collect();
    serde_json::from_value(json!({"label": "Clear spawned", "ops": ops})).expect("a clear is a transaction")
}

fn work(
    api: &dyn WorldApi,
    world: &ApiShared,
    c: &Caller,
    rx: &Receiver<Job>,
    state: &Mutex<State>,
    stop: &AtomicBool,
) {
    use std::sync::mpsc::RecvTimeoutError;
    let mut found = false;
    let mut told = false;
    let mut home = HomeAdditions::default();
    // Look for `/Spawned`; true once found. The first miss is said once on the console.
    let mut look = |found: &mut bool| {
        if !*found {
            match has_spawned(api, c) {
                Ok(()) => {
                    *found = true;
                    state.lock().unwrap_or_else(|e| e.into_inner()).available = true;
                    if told {
                        crate::out!("spawn: the spawn buttons are on ({SPAWNED} is here now)");
                    }
                }
                Err(e) if !told => {
                    told = true;
                    crate::out!("spawn: no spawn buttons yet ({e}); looking again every {LOOK_AGAIN:?}");
                }
                Err(_) => {}
            }
        }
        *found
    };
    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        look(&mut found);
        let job = if found {
            match rx.recv() {
                Ok(j) => j,
                Err(_) => return,
            }
        } else {
            match rx.recv_timeout(LOOK_AGAIN) {
                Ok(j) => j,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        };
        // Checked again before the job: queued jobs (a counted spawn's) aren't run once the session ends (L4).
        if stop.load(Ordering::Acquire) {
            return;
        }
        let said = match &job {
            // Read before anything is looked for: these go by all there is.
            Job::CountOf(_) | Job::ClearOf(_) | Job::Clear | Job::ClearHome if world.newest().is_part() => {
                crate::entering::NOT_ALL_HERE.into()
            }
            Job::Tx(what, tx) => match api.apply(c, tx.clone(), &ApplyOpts::default()) {
                Ok(o) if matches!(o.status, Status::Accepted | Status::Settled) => format!("{what}: done"),
                r => said(what, r),
            },
            Job::AddHome(what, tx) => home.add(api, c, what, tx),
            Job::ClearHome => near_only(home.clear(api, c), Reach::of(&world.newest())),
            Job::ClearOf(k) if Reach::of(&world.newest()) == Reach::Near => clear_everywhere(world, *k, stop),
            Job::ClearOf(k) => clear_with(api, c, &ApplyOpts::default(), CLEAR_ROUNDS, Whose::Of(world, *k)),
            Job::CountOf(k) => {
                let snap = world.newest();
                let (n, reach) = match Reach::of(&snap) {
                    Reach::All => (made_by(&snap, *k).0.len(), Reach::All),
                    // As the world itself will go by it: a thing on another's goes too.
                    // What may stay, because something of another's may hang below it, isn't counted: it is a least number.
                    Reach::Near => (snap.made_by(*k).go.len(), Reach::Near),
                };
                state.lock().unwrap_or_else(|e| e.into_inner()).counted = Some((*k, n, reach));
                let least = if reach == Reach::Near { "at least " } else { "" };
                format!("What {} brought: {least}{n}", crate::leave::player(*k))
            }
            _ if !look(&mut found) => "This world has no Spawned folder: spawning needs the test course".into(),
            Job::Spawn(k, at) => said(k.name(), paced(api, c, &spawn_tx(*k, *at), &ApplyOpts::default())),
            Job::Clear => near_only(clear(api, c), Reach::of(&world.newest())),
            Job::Limit(n) => match api.apply(c, limit_tx(*n), &ApplyOpts::default()) {
                Ok(o) if matches!(o.status, Status::Accepted | Status::Settled) => {
                    format!("Shape limit {n}: set (every member switches at this change's frame)")
                }
                r => said(&format!("Shape limit {n}"), r),
            },
        };
        crate::out!("spawn: {said}");
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending = st.pending.saturating_sub(1);
        if matches!(job, Job::Clear | Job::ClearHome) {
            st.clear_status = Some(said.clone());
        }
        // A count that says why it can't be made, too: no number comes then.
        if matches!(job, Job::ClearOf(_)) || matches!(job, Job::CountOf(_)) && said == crate::entering::NOT_ALL_HERE {
            st.of_status = Some(said.clone());
        }
        st.status = Some(said);
    }
}

/// A worker belongs to one session and one member. Only the named root in the Add transaction's receipt is tracked.
#[derive(Default)]
struct HomeAdditions {
    roots: BTreeSet<ObjectId>,
    pending: BTreeSet<TxId>,
    cursor: Option<Cursor>,
    untracked: usize,
}

impl HomeAdditions {
    const FILTER: Filter = Filter {
        select: None,
        include_disabled: false,
        changes: Some(false),
        fields: Vec::new(),
        of: Vec::new(),
        session: Some(false),
        motion: None,
        settled_only: false,
        limit: None,
    };

    fn note(&mut self, receipt: &Outcome) {
        if let Some(root) = receipt.created.get(crate::mydomain::TAKEN_OUT_REF) {
            self.roots.insert(root.id);
        }
    }

    fn add(&mut self, api: &dyn WorldApi, c: &Caller, what: &str, tx: &Transaction) -> String {
        if self.pending.is_empty() {
            match api.watch(c, &Self::FILTER, None, Duration::ZERO) {
                Ok(page) => self.cursor = Some(page.cursor),
                Err(_) => self.cursor = None,
            }
        }
        match paced(api, c, tx, &ApplyOpts::default()) {
            Ok(o) if matches!(o.status, Status::Accepted | Status::Settled) => {
                self.note(&o);
                format!("{what}: done")
            }
            Ok(o) if o.status == Status::Queued => {
                if let (Some(id), Some(_)) = (o.change, self.cursor.as_ref()) {
                    self.pending.insert(id);
                    format!("{what}: queued")
                } else {
                    self.untracked += 1;
                    format!("{what}: queued without a receipt for Clear")
                }
            }
            r => said(what, r),
        }
    }

    fn collect_pending(&mut self, api: &dyn WorldApi, c: &Caller) -> Result<(), ApiError> {
        while !self.pending.is_empty() {
            let page = api.watch(c, &Self::FILTER, self.cursor.as_ref(), Duration::ZERO)?;
            self.cursor = Some(page.cursor);
            for receipt in page.mine {
                if let Some(change) = receipt.change
                    && self.pending.contains(&change)
                    && (receipt.is_settled
                        || matches!(receipt.status, Status::Dropped | Status::Unknown)
                        || receipt.created.contains_key(crate::mydomain::TAKEN_OUT_REF))
                {
                    self.note(&receipt);
                    self.pending.remove(&change);
                }
            }
            if !page.more {
                break;
            }
        }
        Ok(())
    }

    fn still_roots(&self, api: &dyn WorldApi, c: &Caller, ids: Vec<ObjRef>) -> Result<Vec<ObjectView>, ApiError> {
        let query = Query { select: Some(Selector::Ids(ids)), limit: Some(256), ..Query::default() };
        Ok(api
            .query(c, &query)?
            .objects
            .into_iter()
            .filter(|o| o.parent.is_none() && self.roots.contains(&o.id))
            .collect())
    }

    fn clear(&mut self, api: &dyn WorldApi, c: &Caller) -> String {
        if self.collect_pending(api, c).is_err() {
            // Preserve the roots we know. A lost receipt can't authorize deleting a guessed object.
            self.untracked += self.pending.len();
            self.pending.clear();
            self.cursor = None;
        }
        let ids: Vec<_> = self.roots.iter().map(|id| ObjRef(id.to_string())).collect();
        let (mut removed, mut queued) = (0, 0);
        for batch in ids.chunks(256) {
            let roots = match self.still_roots(api, c, batch.to_vec()) {
                Ok(roots) if roots.is_empty() => continue,
                Ok(roots) => roots,
                Err(e) => return format!("Clear: couldn't read your additions ({e:?})"),
            };
            match paced(api, c, &clear_home_tx(&roots), &ApplyOpts::default()) {
                Ok(o) if matches!(o.status, Status::Accepted | Status::Settled) => removed += roots.len(),
                Ok(o) if o.status == Status::Queued => queued += roots.len(),
                r => return said("Clear", r),
            }
        }
        let pending = self.pending.len();
        if self.untracked > 0 {
            format!("Cleared {removed}, {} adds lack a receipt", self.untracked)
        } else if queued > 0 || pending > 0 {
            format!("Cleared {removed}, {queued} removals queued, {pending} additions pending")
        } else if removed == 0 {
            "Nothing to clear in My Domain".into()
        } else {
            format!("Cleared {removed} from My Domain")
        }
    }
}

fn clear_home_tx(roots: &[ObjectView]) -> Transaction {
    let ops: Vec<_> = roots.iter().map(|o| json!({"op": "delete", "id": o.id, "if_version": o.version})).collect();
    serde_json::from_value(json!({"label": "Clear what I added", "ops": ops})).expect("a clear is a transaction")
}

/// Whether this world has `/Spawned` (the plane), or why not.
fn has_spawned(api: &dyn WorldApi, c: &Caller) -> Result<(), String> {
    let q: Query = serde_json::from_value(json!({"where": {"path": SPAWNED}})).expect("a query");
    match api.query(c, &q) {
        Ok(r) if !r.objects.is_empty() => Ok(()),
        Ok(_) => Err(format!("no {SPAWNED}: spawning needs the test course")),
        Err(e) => Err(format!("{e:?}")),
    }
}

/// Every id of `/Spawned`'s children, page by page, also of those switched off: a clear leaves nothing unseen behind. With
/// `own` only of those `c`'s member made.
fn children(api: &dyn WorldApi, c: &Caller, own: bool) -> Result<Vec<String>, String> {
    let me = own.then(|| serde_json::to_value(c.member).unwrap_or_default());
    let mut ids = Vec::new();
    let mut cursor: Option<Value> = None;
    loop {
        let mut q = json!({"where": {"child_of": SPAWNED}, "limit": 256, "include_disabled": true});
        if let Some(c) = cursor.take() {
            q["cursor"] = c;
        }
        let q: Query = serde_json::from_value(q).expect("a query");
        let r = api.query(c, &q).map_err(|e| format!("{e:?}"))?;
        let v = serde_json::to_value(&r).map_err(|e| e.to_string())?;
        let page = v["objects"].as_array().map_or_else(Vec::new, |o| {
            o.iter().filter_map(|o| Some((o["id"].as_str()?.to_string(), o["creator"].clone()))).collect::<Vec<_>>()
        });
        let empty = page.is_empty();
        ids.extend(page.into_iter().filter(|(_, by)| me.as_ref().is_none_or(|me| me == by)).map(|(id, _)| id));
        match v.get("more").filter(|m| !m.is_null()) {
            Some(m) if !empty => cursor = Some(m.clone()),
            _ => return Ok(ids),
        }
    }
}

/// Whose things a clear takes.
#[derive(Clone, Copy)]
enum Whose<'a> {
    /// Everyone's under `/Spawned`.
    Everyone,
    /// The author's own under `/Spawned`.
    Own,
    /// This player's, wherever they are in the newest world of these ports.
    Of(&'a ApiShared, MemberKey),
}

/// The topmost things `who` made in `world`, wherever they are, and those of them that stay: with something in it that
/// somebody else made, a thing stays whole. What world logic made, such as a script's parts, is nobody's. Goes over the
/// whole world once, off the frame's thread and only when an admin asks.
fn made_by(world: &WorldSnapshot, who: MemberKey) -> (Vec<String>, BTreeSet<String>) {
    let info = |id: pe_seams::ObjectId| world.info(id).map(|o| (id, (o.parent, o.creator)));
    let all: BTreeMap<_, _> = world.all().into_iter().filter_map(info).collect();
    let above = |id: pe_seams::ObjectId| std::iter::successors(Some(id), |i| all.get(i).and_then(|o| o.0));
    let theirs = |id: &pe_seams::ObjectId| all.get(id).is_some_and(|o| o.1 == who);
    let tops = all.iter().filter(|(id, o)| theirs(id) && !o.0.is_some_and(|p| theirs(&p)));
    // Everything above what somebody else made has something of someone else's in it.
    let mut mixed = BTreeSet::new();
    for (id, _) in all.iter().filter(|(_, o)| o.1 != who && !o.1.is_logic()) {
        for up in above(*id).skip(1) {
            if !mixed.insert(up) {
                break;
            }
        }
    }
    let (stay, go): (Vec<_>, Vec<_>) = tops.map(|(id, _)| *id).partition(|id| mixed.contains(id));
    let text = |id: pe_seams::ObjectId| ObjectId::from(id).to_string();
    (go.into_iter().map(text).collect(), stay.into_iter().map(text).collect())
}

/// Delete `/Spawned`'s children: everyone's, or `own` alone for a guest (app.md 4.2). A batch refused because another player holds
/// something in it (pe-world refuses that delete, `Held`; the author's own holds end with the delete) is sent again
/// without the held one, which is left (@world-model's M1 on S4).
///
/// A batch answered `queued` (this machine is behind the present, so its own change hadn't applied here within
/// the wait) is sent all the same: the clear goes on with the next batch, and doesn't send those ids again. Before
/// the friend test 11-27's fix it stopped there, after the first 32 (@coordinator-opus).
fn clear(api: &dyn WorldApi, c: &Caller) -> String {
    let own = !crate::may::May::here(Some(c.member.into())).others;
    let whose = if own { Whose::Own } else { Whose::Everyone };
    clear_with(api, c, &ApplyOpts::default(), CLEAR_ROUNDS, whose)
}

/// What a clear that takes only what is here says, with a word on the rest where there may be one.
fn near_only(said: String, reach: Reach) -> String {
    let done = said.starts_with("Cleared") || said.starts_with("Nothing");
    if reach == Reach::Near && done { format!("{said}. {FARTHER}") } else { said }
}

/// (Regions, world-model.md 7.8b) In a domain with a range nobody has all that somebody made. So an admin signs that all of it goes: what
/// runs loses it at once, and what stands still when somebody goes there. Says what came of it.
fn clear_everywhere(world: &ApiShared, who: MemberKey, stop: &AtomicBool) -> String {
    let name = crate::leave::player(who);
    let before = world.newest().cleared(&who);
    world.ask_clear(who);
    let until = std::time::Instant::now() + RATE_PATIENCE;
    while world.newest().cleared(&who) == before {
        if stop.load(Ordering::Acquire) || std::time::Instant::now() >= until {
            return match world.drop_clear(who) {
                true => format!("What {name} made couldn't be deleted now. Try again."),
                false => {
                    format!("Deleting what {name} made in this domain: sent, but it hasn't taken effect here yet.")
                }
            };
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    format!(
        "Deleted what {name} made here. What somebody holds stays, and so does anything with other players' things in it. What's farther away goes as soon as somebody gets there."
    )
}

/// [`clear`] with `opts` and at most `rounds` rounds (a test's dry run takes one: nothing is removed between rounds).
fn clear_with(api: &dyn WorldApi, c: &Caller, opts: &ApplyOpts, rounds: usize, whose: Whose) -> String {
    let own = matches!(whose, Whose::Own);
    let what = match whose {
        Whose::Of(_, k) => format!("What {} brought", crate::leave::player(k)),
        _ => "Clear".into(),
    };
    type Answer = Result<Outcome, pe_seams::world_api::ApiError>;
    let (mut removed, mut queued) = (0, 0);
    // What stays: held, or with something in it that isn't the guest's to delete.
    let (mut held, mut full, mut sent) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let status = |r: &Answer| r.as_ref().ok().map(|o| o.status);
    // The index of the delete a refusal of one object names, within its batch (pe-api's `op`).
    let held_at = |r: &Answer| match r {
        Ok(Outcome { refusal: Some(f), .. }) if f.code == RefusalCode::Held => Some((f.op.map(|k| k as usize), true)),
        Ok(Outcome { refusal: Some(f), .. }) if own && f.code == RefusalCode::NotPermitted => {
            Some((f.op.map(|k| k as usize), false))
        }
        _ => None,
    };
    for _ in 0..rounds {
        let found = match whose {
            Whose::Of(world, k) => {
                let (go, stay) = made_by(&world.newest(), k);
                full.extend(stay);
                Ok(go)
            }
            _ => children(api, c, own),
        };
        let ids: Vec<String> = match found {
            Ok(ids) => {
                let done = |id: &String| held.contains(id) || full.contains(id) || sent.contains(id);
                ids.into_iter().filter(|id| !done(id)).collect()
            }
            Err(e) => return format!("{what}: couldn't read what is here ({e})"),
        };
        if ids.is_empty() {
            break;
        }
        for batch in ids.chunks(CLEAR_BATCH) {
            let mut batch = batch.to_vec();
            while !batch.is_empty() {
                let r = paced(api, c, &clear_tx(&batch), opts);
                match (status(&r), held_at(&r)) {
                    (Some(Status::Accepted | Status::Settled), _) => removed += batch.len(),
                    (Some(Status::Queued), _) => queued += batch.len(),
                    // That one stays; the rest go again.
                    (_, Some((Some(k), hand))) if k < batch.len() => {
                        let stays = if hand { &mut held } else { &mut full };
                        stays.insert(batch.remove(k));
                        continue;
                    }
                    // One the refusal doesn't place: one at a time.
                    (_, Some(_)) => {
                        for id in std::mem::take(&mut batch) {
                            let one = paced(api, c, &clear_tx(std::slice::from_ref(&id)), opts);
                            match (status(&one), held_at(&one)) {
                                (Some(Status::Accepted | Status::Settled), _) => removed += 1,
                                (Some(Status::Queued), _) => queued += 1,
                                (_, Some((_, hand))) => {
                                    let stays = if hand { &mut held } else { &mut full };
                                    stays.insert(id);
                                    continue;
                                }
                                _ => return said(&what, one),
                            }
                            sent.insert(id);
                        }
                        continue;
                    }
                    _ => return said(&what, r),
                }
                sent.extend(std::mem::take(&mut batch));
            }
        }
    }
    let behind = if queued > 0 {
        format!(", {queued} more sent (this machine is behind; they go as it catches up)")
    } else {
        String::new()
    };
    if removed + queued + held.len() + full.len() == 0 {
        return match whose {
            Whose::Everyone => "Nothing to clear".into(),
            Whose::Own => "Nothing of yours to clear".into(),
            Whose::Of(..) => format!("{what}: nothing is here"),
        };
    }
    let mut said = match whose {
        Whose::Everyone => format!("Cleared {removed}{behind}"),
        Whose::Own => format!("Cleared {removed} of yours{behind}"),
        Whose::Of(..) => format!("{what}: deleted {removed}{behind}"),
    };
    if !held.is_empty() {
        said += &format!(", {} held", held.len());
    }
    if !full.is_empty() {
        said += &format!(", {} left with something of someone else's in it", full.len());
    }
    said
}

/// `api.apply`, asked again after each `rate_limited` answer once its `retry_after_ms` (at most [`RATE_WAIT_MAX`]) has
/// passed, for up to [`RATE_PATIENCE`]; any other answer, or the last `rate_limited`, is returned as it came.
fn paced(
    api: &dyn WorldApi,
    c: &Caller,
    tx: &Transaction,
    opts: &ApplyOpts,
) -> Result<Outcome, pe_seams::world_api::ApiError> {
    let give_up = std::time::Instant::now() + RATE_PATIENCE;
    loop {
        match api.apply(c, tx.clone(), opts) {
            Err(e) if e.code == pe_seams::world_api::ErrorCode::RateLimited && std::time::Instant::now() < give_up => {
                let ms = e.details.as_ref().and_then(|d| d["retry_after_ms"].as_u64()).unwrap_or(50);
                std::thread::sleep(std::time::Duration::from_millis(ms.max(1)).min(RATE_WAIT_MAX));
            }
            r => return r,
        }
    }
}

/// A one-line result for the panel.
fn said(what: &str, r: Result<Outcome, pe_seams::world_api::ApiError>) -> String {
    match r {
        Ok(o) => match o.status {
            Status::Accepted | Status::Settled => format!("{what}: spawned"),
            Status::Queued => format!("{what}: queued"),
            _ => match o.refusal {
                Some(f) => format!("{what}: refused ({:?}: {})", f.code, f.message),
                None => format!("{what}: {:?}", o.status),
            },
        },
        Err(e) => format!("{what}: failed ({e:?})"),
    }
}

/// The slot is one per process, and the lib's tests open sessions in parallel, each installing its spawner there
/// (session.rs, vr.rs): a test that opens a session holds this for reading, and a test that checks the slot is empty
/// at its end holds it for writing.
#[cfg(test)]
pub(crate) mod test_slot {
    use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

    static SLOT: RwLock<()> = RwLock::new(());

    pub(crate) fn opens_sessions() -> RwLockReadGuard<'static, ()> {
        SLOT.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn checks_the_slot() -> RwLockWriteGuard<'static, ()> {
        SLOT.write().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spawn_is_one_create_from_the_template_under_spawned() {
        let v = serde_json::to_value(spawn_tx(Kind::Stack, [0.5, 0.01, -0.8])).unwrap();
        let op = &v["ops"][0];
        assert_eq!(op["op"], "create");
        assert_eq!((op["template"].clone(), op["name"].clone()), (json!("Box stack"), json!("Box stack")));
        assert_eq!(op["parent"], SPAWNED);
        let p = &op["components"]["Transform"]["position"];
        assert_eq!((p["relative_to"].clone(), p["offset"].clone()), (json!("world_origin"), json!([0.5, 0.01, -0.8])));
    }

    #[test]
    fn a_clear_deletes_each_id() {
        let v = serde_json::to_value(clear_tx(&["a".into(), "b".into()])).unwrap();
        let ops = v["ops"].as_array().unwrap();
        assert_eq!(ops.len(), 2);
        assert_eq!((ops[1]["op"].clone(), ops[1]["id"].clone()), (json!("delete"), json!("b")));
    }

    #[test]
    fn things_appear_in_front_of_the_head_and_a_stack_on_the_floor() {
        let at = in_front([0.0, 1.6, 0.0], [0.0, -0.5, -1.0], Kind::Box, &[]);
        assert!((at[0] + 0.25).abs() < 1e-9, "left of centre: {at:?}");
        assert!((at[2] + 0.5).abs() < 1e-9 && (at[1] - 1.4).abs() < 1e-9, "{at:?}");
        let s = in_front([1.0, 1.6, 0.0], [1.0, 0.0, 0.0], Kind::Stack, &[]);
        assert!(
            (s[0] - 1.8).abs() < 1e-9 && s[1] == FLOOR_GAP && (s[2] + 0.25).abs() < 1e-9,
            "facing +X, left is -Z: {s:?}"
        );
        let low = in_front([0.0, 0.2, 0.0], [0.0, 0.0, -1.0], Kind::Sphere, &[]);
        assert_eq!(low[1], 0.3, "never below the floor");
        let up = in_front([0.0, 1.6, 0.0], [0.0, 1.0, 0.0], Kind::Box, &[]);
        assert!((up[0] + 0.25).abs() < 1e-9 && (up[2] + 0.5).abs() < 1e-9, "looking straight up: ahead is -Z");
    }

    /// The floor kinds (the heavy and mid-weight templates) stand on the floor, their near side clear of the player's
    /// body, and a grid or a row of them never overlaps.
    #[test]
    fn floor_things_stand_on_the_floor_clear_of_the_player() {
        for k in [Kind::Sack, Kind::Barrel, Kind::LowCrate, Kind::BigCrate, Kind::Platform, Kind::Slab] {
            let h = k.floor_half().expect("a floor kind");
            assert_eq!(Kind::parse(k.word()), Some(k));
            let at = in_front([0.0, 1.6, 0.0], [0.0, 0.0, -1.0], k, &[]);
            assert!((at[1] - (f64::from(h[1]) + FLOOR_GAP)).abs() < 1e-9, "{k:?} on the floor: {at:?}");
            let near = -at[2] - f64::from(h[2]);
            assert!(near >= 0.25 + 0.2 - 1e-9, "{k:?}'s near side is {near} m ahead");
            let (a, b) = (grid_at(k, 0), grid_at(k, 1));
            assert!((b[0] - a[0]).abs() >= 2.0 * f64::from(h[0]) + 0.5 - 1e-9, "{k:?} grid {a:?} {b:?}");
            let (c, d) = (console_at(k, 0), console_at(k, 1));
            assert!((d[0] - c[0]).abs() >= 2.0 * f64::from(h[0]) + 0.5 - 1e-9 && c[1] == a[1], "{k:?} row {c:?} {d:?}");
        }
        assert!(parse_command("nonsense").unwrap_err().contains("crate, platform, slab"));
        // Facing diagonally the axis-aligned platform's near corner still clears the body (@xr-eng's M1).
        let r = std::f64::consts::FRAC_1_SQRT_2;
        let at = in_front([0.0, 1.6, 0.0], [r, 0.0, -r], Kind::Platform, &[]);
        let h = Kind::Platform.floor_half().unwrap().map(f64::from);
        let corner = (at[0] - h[0]).max(0.0).hypot((-at[2] - h[2]).max(0.0));
        assert!(corner >= 0.25 + 0.2 - 1e-9 || (at[0] - h[0]) * r + (-at[2] - h[2]) * r >= 0.45 - 1e-9, "{at:?}");
        // A hand in front at chest height moves the crate on to a spot clear of it (@xr-eng's M2).
        let hand = [0.0, 1.0, -0.6];
        let c = in_front([0.0, 1.6, 0.0], [0.0, 0.0, -1.0], Kind::BigCrate, &[hand]);
        let hc = Kind::BigCrate.floor_half().unwrap().map(f64::from);
        let d: f64 = (0..3).map(|i| ((hand[i] - c[i]).abs() - hc[i]).max(0.0).powi(2)).sum();
        assert!(d.sqrt() > HAND_CLEAR_M, "the crate at {c:?} is within reach of the hand");
        // A floor-kind count stays on the floor, and the console's fourth crate isn't inside its first (L1, L2).
        assert!(parse_command(&format!("crate {}", FLOOR_COUNT_MAX + 1)).is_err());
        assert!(parse_command(&format!("crate {FLOOR_COUNT_MAX}")).is_ok());
        let last = grid_at(Kind::Platform, FLOOR_COUNT_MAX - 1);
        assert!(-last[2] < 11.0, "{last:?}");
        assert_ne!(console_at(Kind::BigCrate, 0), console_at(Kind::BigCrate, 3));
    }

    /// The plane at frame 4 with `me` an editor, behind pe-app's own ports (no simulation: dry runs and reads).
    fn plane_api(me: MemberKey, plane: bool) -> Arc<dyn WorldApi> {
        let line = pe_seams::LineId(pe_seams::Hash([7; 32]));
        let blobs = pe_world::BlobStore::default();
        let mut w = if plane {
            pe_world::preset::plane_on(line, 5, blobs, pe_seams::Pos::ORIGIN)
        } else {
            pe_world::preset::ball_pit_with(5, blobs, pe_seams::Pos::ORIGIN, 8)
        };
        w.set_member(me, pe_world::perm::EDITOR | pe_world::perm::ADMIN);
        w.set_frame(pe_seams::Frame(4));
        let facts =
            crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(me) };
        crate::api::Ports::new(w.snapshot(pe_seams::Frame(4)), facts, || {}).api()
    }

    /// The console's `limit` reads the plane's `Limits` row, and `limit shapes <n>` is an edit pe-api accepts from an
    /// admin and refuses from anyone else (the friend test 11-27; world-model.md 7.1).
    #[test]
    fn the_shape_limit_is_read_and_changed_through_the_api() {
        let me = MemberKey([1; 32]);
        let (api, c) = (plane_api(me, true), person(me));
        assert_eq!(limits_now(&*api, &c), format!("the world's shape limit is {}", pe_world::edit::MAX_SHAPES));
        let dry = ApplyOpts { mode: pe_seams::world_api::Mode::DryRun, ..Default::default() };
        let o = api.apply(&c, limit_tx(600), &dry).expect("an answer");
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        // A member without admin.
        let guest = MemberKey([2; 32]);
        let line = pe_seams::LineId(pe_seams::Hash([7; 32]));
        let mut w = pe_world::preset::plane_on(line, 5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN);
        w.set_member(guest, pe_world::perm::EDITOR);
        w.set_frame(pe_seams::Frame(4));
        let facts =
            crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(guest) };
        let theirs = crate::api::Ports::new(w.snapshot(pe_seams::Frame(4)), facts, || {}).api();
        let o = theirs.apply(&person(guest), limit_tx(600), &dry).expect("an answer");
        assert_eq!(o.status, Status::Refused);
        assert_eq!(
            parse_limit(" shapes 0"),
            Err(format!("`limit shapes 0`: a whole number from 1 to {}", pe_world::components::SHAPES_CEILING))
        );
        assert_eq!((parse_limit(""), parse_limit(" shapes 700")), (Ok(None), Ok(Some(700))));
    }

    #[test]
    fn every_spawn_is_accepted_on_the_plane_and_the_pit_has_no_spawned() {
        let me = MemberKey([1; 32]);
        let (api, c) = (plane_api(me, true), person(me));
        assert_eq!(children(&*api, &c, false), Ok(vec![]), "the plane starts with nothing spawned");
        let dry = ApplyOpts { mode: pe_seams::world_api::Mode::DryRun, ..Default::default() };
        for k in Kind::ALL {
            let at = in_front([0.0, 1.6, 0.0], [0.0, 0.0, -1.0], k, &[]);
            let o = api.apply(&c, spawn_tx(k, at), &dry).expect("an answer");
            assert_eq!(o.status, Status::Accepted, "{k:?}: {:?}", o.refusal);
            assert!(o.created.contains_key("$s"), "{k:?}");
        }
        assert_eq!(has_spawned(&*api, &c), Ok(()));
        let pit = plane_api(me, false);
        assert!(has_spawned(&*pit, &c).is_err(), "no Spawned in the ball pit");
    }

    #[test]
    fn a_joiner_whose_world_arrives_after_the_start_gets_the_spawn_panel() {
        // The joiner's ports open on an empty world; the plane comes with the cut's state, a little later.
        let me = MemberKey([1; 32]);
        let line = pe_seams::LineId(pe_seams::Hash([7; 32]));
        let mut empty = pe_world::World::new(5, pe_world::BlobStore::default());
        empty.set_frame(pe_seams::Frame(0));
        let facts =
            crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(me) };
        let ports = crate::api::Ports::new(empty.snapshot(pe_seams::Frame(0)), facts, || {});
        let s = Spawner::start(&ports, me).expect("the worker");
        std::thread::sleep(LOOK_AGAIN * 2);
        assert!(!s.available(), "no Spawned in the empty world");
        let mut w = pe_world::preset::plane_on(line, 5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN);
        w.set_member(me, pe_world::perm::EDITOR | pe_world::perm::ADMIN);
        w.set_frame(pe_seams::Frame(4));
        ports.shared.keep(w.snapshot(pe_seams::Frame(4)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !s.available() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(s.available(), "the panel comes up once the plane is here");
    }

    /// (Regions) In a domain with a range the game has only what is near, and doesn't say of that that it is all there is: the count is a
    /// least number, what an admin deletes is signed for the whole domain and not deleted thing by thing, and a clear says that there may be
    /// more. Without a range all of it is as ever. Red with a range that isn't asked for.
    #[test]
    fn what_is_near_is_not_taken_for_the_whole_domain() {
        let (me, sam) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let line = pe_seams::LineId(pe_seams::Hash([7; 32]));
        for range in [0, 1] {
            let mut w = pe_world::preset::plane_on(line, 5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN);
            w.set_member(me, pe_world::perm::EDITOR | pe_world::perm::ADMIN);
            for n in 1..=3 {
                let id = pe_seams::ObjectId::from_u128(0x5a5a_0000 + n);
                w.create(id, None, sam, pe_world::GENESIS).expect("made");
            }
            w.set_sim_range(range).expect("a settings object");
            // It counts from the end of the frame in which it was set.
            w.end_frame(w.frame());
            w.set_frame(pe_seams::Frame(4));
            let facts =
                crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(me) };
            let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(4)), facts, || {});
            let snap = ports.shared.newest();
            assert_eq!(snap.has_everything(), range == 0, "{range}");
            let s = Spawner::start(&ports, me).expect("the worker");
            let deadline = Instant::now() + Duration::from_secs(30);
            assert!(s.ask(Job::CountOf(sam)));
            let counted = loop {
                if let Some(c) = s.take_counted() {
                    break c;
                }
                assert!(Instant::now() < deadline, "it was never counted");
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!(counted, (sam, 3, if range == 0 { Reach::All } else { Reach::Near }));
            assert_eq!(near_only("Cleared 3".into(), counted.2) == "Cleared 3", range == 0);
            assert_eq!(near_only("Clear: refused".into(), counted.2), "Clear: refused");
            if range == 0 {
                continue;
            }
            // It is asked of the simulation, with nothing deleted by itself. Where agreement doesn't take it, it wasn't sent, and the
            // menu says so; where it does, the world here never shows it in this test.
            for (taken, says) in
                [(false, "couldn't be deleted now. Try again."), (true, "it hasn't taken effect here yet.")]
            {
                assert!(s.ask(Job::ClearOf(sam)));
                let mut asked = BTreeSet::new();
                let said = loop {
                    ports.shared.sign_clears(|k| {
                        asked.insert(k);
                        taken
                    });
                    if let Some(said) = s.take_of_status() {
                        break said;
                    }
                    assert!(Instant::now() < deadline, "the job never ended");
                    std::thread::sleep(Duration::from_millis(5));
                };
                assert_eq!(asked, BTreeSet::from([sam]));
                assert!(said.ends_with(says), "{said}");
                let mut left = 0;
                ports.shared.sign_clears(|_| {
                    left += 1;
                    true
                });
                assert_eq!(left, 0, "and nothing is signed after the menu has given up");
            }
        }
    }

    /// (Regions, step 2; @engine-architect) Sam's folder is here, and Bob's house under it isn't yet: what is here says that the folder
    /// is Sam's alone. So nothing is counted or deleted by it before all of the domain is here, and the admin reads why. Red with
    /// the folder deleted by what is here.
    #[test]
    fn what_somebody_brought_isn_t_deleted_while_more_of_the_domain_arrives() {
        let (me, sam, bob) = (MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32]));
        let line = pe_seams::LineId(pe_seams::Hash([7; 32]));
        let mut w = pe_world::preset::plane_on(line, 5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN);
        w.set_member(me, pe_world::perm::EDITOR | pe_world::perm::ADMIN);
        let [folder, house] = [1, 2].map(|n| pe_seams::ObjectId::from_u128(0x5a5a_0000 + n));
        w.create(folder, None, sam, pe_world::GENESIS).expect("made");
        w.set_part(true);
        w.set_frame(pe_seams::Frame(4));
        let facts =
            crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(me) };
        let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(4)), facts, || {});
        assert_eq!(made_by(&ports.shared.newest(), sam).0.len(), 1, "by what is here it would go");
        let s = Spawner::start(&ports, me).expect("the worker");
        let done = |s: &Spawner| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while s.state.lock().unwrap().pending > 0 {
                assert!(Instant::now() < deadline, "the job never ended");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        for job in [Job::CountOf(sam), Job::ClearOf(sam), Job::Clear] {
            assert!(s.ask(job.clone()));
            done(&s);
            assert_eq!(s.status().as_deref(), Some(crate::entering::NOT_ALL_HERE), "{job:?}");
        }
        assert!(s.take_counted().is_none(), "no number that isn't right");
        assert_eq!(s.take_of_status().as_deref(), Some(crate::entering::NOT_ALL_HERE));
        // All of it is here: the folder stays, for the house in it.
        w.create(house, Some(folder), bob, pe_world::GENESIS).expect("made");
        w.set_part(false);
        w.set_frame(pe_seams::Frame(5));
        ports.shared.keep(w.snapshot(pe_seams::Frame(5)));
        assert!(s.ask(Job::CountOf(sam)));
        done(&s);
        assert_eq!(s.take_counted(), Some((sam, 0, Reach::All)));
        ports.close();
        s.stop(Duration::from_secs(6));
    }

    /// A session's end (app.md 4.1; design d3's L4): with pe-api's ports closed first, as the session's stop does,
    /// the spawn worker stops within its bound: the job it is on is answered at once, and the counted spawn's other
    /// jobs, queued behind it, are never run. The menu and the console then see no spawner.
    #[test]
    fn a_stopped_spawner_runs_none_of_its_queued_jobs_and_ends_at_once() {
        let me = MemberKey([1; 32]);
        let line = pe_seams::LineId(pe_seams::Hash([7; 32]));
        let mut w = pe_world::preset::plane_on(line, 5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN);
        w.set_member(me, pe_world::perm::EDITOR | pe_world::perm::ADMIN);
        w.set_frame(pe_seams::Frame(4));
        let facts =
            crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(me) };
        // No simulation drains these ports; the worker still runs jobs at the change rate, so some are left at the stop.
        let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(4)), facts, || {});
        // Not installed: the process's slot is the session tests' too, and they run in parallel.
        let s = Spawner::start(&ports, me).expect("the worker");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !s.available() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(s.available());
        assert!(s.on_command(" box 100").is_ok());
        std::thread::sleep(std::time::Duration::from_millis(200));
        let asked = std::time::Instant::now();
        ports.close();
        assert!(s.stop(Duration::from_secs(6)), "joined within the bound");
        assert!(asked.elapsed() < Duration::from_secs(2), "at once: {:?}", asked.elapsed());
        let left = s.state.lock().unwrap().pending;
        assert!(left > 0, "the stop came before the counted spawn ended");
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(s.state.lock().unwrap().pending, left, "no queued job ran after the stop");
        assert!(!s.ask(Job::Clear), "a stopped spawner takes no job");
    }

    #[test]
    fn home_clear_deletes_only_roots_added_during_this_visit() {
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        use pe_seams::{Class, Frame, ObjectId as WorldId};
        use pe_world::edit::Actor;
        use pe_world::{BlobStore, GENESIS, World, perm};

        let keys = TestKeys::new(1, 1);
        let user = keys.key(0);
        let [saved, added, other, reparented, child, gone] = [1, 2, 3, 4, 5, 6].map(WorldId::from_u128);
        let mut world = World::new(1, BlobStore::default());
        world.set_member(user, perm::ADMIN | perm::EDITOR);
        for id in [saved, added, other] {
            world.create(id, None, user, GENESIS).unwrap();
        }
        world.create(reparented, Some(saved), user, GENESIS).unwrap();
        world.create(child, Some(added), user, GENESIS).unwrap();
        let facts = crate::api::Facts {
            world_name: "My Domain".into(),
            line: pe_seams::LineId::origin(),
            rate: pe_seams::SimRate::DEFAULT,
            me: Some(user),
        };
        let api = crate::api::Ports::new(world.snapshot(Frame(0)), facts, || {}).api();
        let c = person(user);
        let mut home = HomeAdditions::default();
        let id = ObjectId::from;
        for root in [added, reparented, gone] {
            let receipt: Outcome = serde_json::from_value(json!({
                "status": "accepted", "settled_frame": 0, "count": 1,
                "created": {
                    (crate::mydomain::TAKEN_OUT_REF): {"id": id(root), "version": "v:test"},
                    "$untracked": {"id": id(other), "version": "v:test"}
                }
            }))
            .unwrap();
            home.note(&receipt);
        }
        let ids = home.roots.iter().map(|id| ObjRef(id.to_string())).collect();
        let roots = home.still_roots(&*api, &c, ids).unwrap();
        assert_eq!(roots.iter().map(|o| o.id).collect::<Vec<_>>(), [id(added)]);
        let snap = world.snapshot(Frame(0));
        let view = pe_api::world::WorldView::new(snap.clone(), None);
        let clear = pe_api::resolve::resolve_tx(&view, &clear_home_tx(&roots), &|_| None).unwrap();
        let edit = pe_api::edit::to_world(&clear, Actor::Person, &snap, None).unwrap();
        let mut author = EntryBuilder::new(&keys, 0);
        let entry = author.next(Class::Edit, Frame(0), bytes::Bytes::from(edit.tx.encode()));
        let (outcome, _) = world.apply_edit(Frame(0), &entry);
        assert!(matches!(outcome, pe_seams::Outcome::Applied { .. }), "{outcome:?}");
        for object in [saved, other, reparented] {
            assert!(world.store().exists(object));
        }
        for object in [added, child, gone] {
            assert!(!world.store().exists(object));
        }
    }

    #[test]
    fn a_clear_leaves_what_the_other_player_holds_and_removes_the_rest() {
        // Two members on the plane (@coordinator-opus's ruling (c)): A spawned three boxes, B holds the
        // second. A's clear removes the other two and leaves the held one. pe-world decides the hold (apply.rs, `Held`),
        // through pe-api's dry run on the same snapshot, so one round stands for the whole clear.
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        use pe_world::edit::{Actor, Op, Target};
        use pe_world::preset::{Preset, Session, find, m1_session, plane_names as n};
        let keys = TestKeys::new(3, 2);
        let (ka, kb) = (keys.key(0), keys.key(1));
        let line = pe_seams::LineId(pe_seams::Hash([7; 32]));
        let s = Session {
            seed: 5,
            origin: pe_seams::Pos::ORIGIN,
            preset: Preset::Plane,
            line,
            rate: pe_seams::SimRate::DEFAULT,
            gravity: pe_world::GRAVITY,
            agree: b"settings".to_vec(),
            members: vec![(ka, pe_world::perm::ADMIN | pe_world::perm::EDITOR), (kb, pe_world::perm::EDITOR)],
        };
        let mut w = m1_session(&s, pe_world::BlobStore::default()).expect("the plane");
        let (template, spawned, plane) =
            (find(&w, n::BOX).unwrap(), find(&w, n::SPAWNED).unwrap(), find(&w, n::ROOT).unwrap());
        let mut author = EntryBuilder::on_line(&keys, 0, line);
        let mut copies = Vec::new();
        for f in 1..=3 {
            let copy = Op::Copy {
                source: Target::Existing(template),
                new: 0,
                parent: Target::Existing(spawned),
                index: None,
                size: 1,
                of: pe_world::edit::copied_mark(&[template]),
            };
            let t = pe_world::edit::Transaction {
                inline: vec![],
                actor: Actor::Person,
                label: None,
                preconditions: vec![],
                ops: vec![copy],
                blobs: vec![],
            };
            let e = author.next(pe_seams::Class::Edit, pe_seams::Frame(f), bytes::Bytes::from(t.encode()));
            match w.apply_edit(pe_seams::Frame(f), &e).0 {
                pe_seams::Outcome::Applied { created, .. } => copies.push(created[0]),
                r => panic!("the copy was refused: {r:?}"),
            }
        }
        let claim =
            pe_world::Claim { hand: plane, member: kb, since: pe_seams::Frame(0), until: pe_seams::Frame(u64::MAX) };
        w.set_claim(copies[1], claim).unwrap();
        w.set_frame(pe_seams::Frame(4));
        let facts =
            crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(ka) };
        let api = crate::api::Ports::new(w.snapshot(pe_seams::Frame(4)), facts, || {}).api();
        let (a, dry) = (person(ka), ApplyOpts { mode: pe_seams::world_api::Mode::DryRun, ..Default::default() });
        assert_eq!(children(&*api, &a, false).unwrap().len(), 3);
        assert_eq!(clear_with(&*api, &a, &dry, 1, Whose::Everyone), "Cleared 2, 1 held");
        // Unheld, all three go in one batch.
        w.set_claim(copies[1], pe_world::Claim { member: ka, ..claim }).unwrap();
        let facts =
            crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(ka) };
        let api = crate::api::Ports::new(w.snapshot(pe_seams::Frame(4)), facts, || {}).api();
        assert_eq!(clear_with(&*api, &a, &dry, 1, Whose::Everyone), "Cleared 3", "A's own hold ends with the delete");
        // A guest's takes only what they made.
        assert_eq!(clear_with(&*api, &a, &dry, 1, Whose::Own), "Cleared 3 of yours");
        assert_eq!(clear_with(&*api, &person(kb), &dry, 1, Whose::Own), "Nothing of yours to clear");
        // An admin deletes what one player made: what stands alone, not what holds something of somebody else's.
        let mut other = EntryBuilder::on_line(&keys, 1, line);
        let (_, spare) = (copies.remove(0), copies.remove(0));
        for (f, parent) in [(5, spawned), (6, copies[0])] {
            let (source, parent) = (Target::Existing(template), Target::Existing(parent));
            let of = pe_world::edit::copied_mark(&[template]);
            let t = pe_world::edit::Transaction {
                inline: vec![],
                actor: Actor::Person,
                label: None,
                preconditions: vec![],
                ops: vec![Op::Copy { source, new: 0, parent, index: None, size: 1, of }],
                blobs: vec![],
            };
            let e = other.next(pe_seams::Class::Edit, pe_seams::Frame(f), bytes::Bytes::from(t.encode()));
            assert!(matches!(w.apply_edit(pe_seams::Frame(f), &e).0, pe_seams::Outcome::Applied { .. }));
        }
        w.set_claim(spare, pe_world::Claim { member: kb, ..claim }).unwrap();
        w.set_frame(pe_seams::Frame(7));
        let facts =
            crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(kb) };
        let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(7)), facts, || {});
        let (api, world) = (ports.api(), &ports.shared);
        let (go, stay) = made_by(&world.newest(), ka);
        assert_eq!(
            (go.len(), stay),
            (2, BTreeSet::from([ObjectId::from(copies[0]).to_string()])),
            "one of A's holds a box of B's"
        );
        // B's own box, and the one inside A's.
        let (go, stay) = made_by(&world.newest(), kb);
        assert_eq!((go.len(), stay.len()), (2, 0));
        let said = clear_with(&*api, &a, &dry, 1, Whose::Of(world, ka));
        assert!(said.ends_with(" brought: deleted 1, 1 held, 1 left with something of someone else's in it"), "{said}");
    }

    /// How long the count behind Delete all takes beside many things, off the frame's thread: a measurement.
    #[test]
    #[ignore = "a measurement"]
    fn how_long_counting_what_somebody_brought_takes() {
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        use pe_world::edit::{Actor, Op, Target};
        use pe_world::preset::{Preset, Session, find, m1_session, plane_names as n};
        let keys = TestKeys::new(3, 1);
        let (ka, line) = (keys.key(0), pe_seams::LineId(pe_seams::Hash([7; 32])));
        let s = Session {
            seed: 5,
            origin: pe_seams::Pos::ORIGIN,
            preset: Preset::Plane,
            line,
            rate: pe_seams::SimRate::DEFAULT,
            gravity: pe_world::GRAVITY,
            agree: b"settings".to_vec(),
            members: vec![(ka, pe_world::perm::ADMIN | pe_world::perm::EDITOR)],
        };
        let mut w = m1_session(&s, pe_world::BlobStore::default()).expect("the plane");
        let (template, spawned) = (find(&w, n::BOX).unwrap(), find(&w, n::SPAWNED).unwrap());
        let mut author = EntryBuilder::on_line(&keys, 0, line);
        let mut there = 0;
        for (f, many) in [(1, 1_000), (2, 3_000)] {
            let copy = |new| Op::Copy {
                source: Target::Existing(template),
                new,
                parent: Target::Existing(spawned),
                index: None,
                size: 1,
                of: pe_world::edit::copied_mark(&[template]),
            };
            let t = pe_world::edit::Transaction {
                inline: vec![],
                actor: Actor::Person,
                label: None,
                preconditions: vec![],
                ops: (0..many).map(copy).collect(),
                blobs: vec![],
            };
            let e = author.next(pe_seams::Class::Edit, pe_seams::Frame(f), bytes::Bytes::from(t.encode()));
            let r = w.apply_edit(pe_seams::Frame(f), &e).0;
            assert!(matches!(r, pe_seams::Outcome::Applied { .. }), "{r:?}");
            there += many;
            w.set_frame(pe_seams::Frame(f + 1));
            let facts =
                crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(ka) };
            let world = crate::api::Ports::new(w.snapshot(pe_seams::Frame(f + 1)), facts, || {}).shared;
            for _ in 0..3 {
                let start = std::time::Instant::now();
                let (go, _) = made_by(&world.newest(), ka);
                println!("{there} things: {} counted in {:.1} ms", go.len(), start.elapsed().as_secs_f64() * 1e3);
            }
        }
    }

    #[test]
    fn a_spawn_never_appears_at_a_hand() {
        let d =
            |a: [f64; 3], b: [f64; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        let (head, fwd) = ([0.0, 1.6, 0.0], [0.0, 0.0, -1.0]);
        let first = in_front(head, fwd, Kind::Box, &[]);
        // A hand right where the first spot is: the next spot, further left, and clear of it.
        let moved = in_front(head, fwd, Kind::Box, &[first]);
        assert!(d(moved, first) > HAND_CLEAR_M && moved[0] < first[0], "{moved:?}");
        // Both hands across the left spots: further ahead.
        let hands = [first, in_front(head, fwd, Kind::Box, &[first])];
        let ahead = in_front(head, fwd, Kind::Box, &hands);
        assert!(hands.iter().all(|&h| d(ahead, h) > HAND_CLEAR_M), "{ahead:?}");
        // A hand far off changes nothing.
        assert_eq!(in_front(head, fwd, Kind::Box, &[[3.0, 1.0, 3.0]]), first);
    }

    #[test]
    fn the_console_words_and_rows() {
        assert_eq!(Kind::ALL.map(|k| Kind::parse(k.word())), Kind::ALL.map(Some));
        assert_eq!(Kind::parse("ball"), None);
        assert_eq!(console_at(Kind::Box, 0), [-0.6, 0.8, -1.0]);
        assert_eq!(console_at(Kind::Stack, 6)[1], FLOOR_GAP);
        assert!((console_at(Kind::Box, 6)[2] + 1.4).abs() < 1e-9, "the second row");
    }

    /// `spawn <kind> <count>` (K4's R5', the shape limit): that many on a grid of their own, every place its own, past
    /// the single spawns' rows; a count from 1 to the world's shape limit.
    #[test]
    fn a_counted_spawn_fills_a_grid_of_its_own() {
        assert_eq!(parse_command("clear"), Ok(Command::Clear));
        assert_eq!(parse_command("stack"), Ok(Command::One(Kind::Stack)));
        assert_eq!(parse_command("stack 102"), Ok(Command::Many(Kind::Stack, 102)));
        assert_eq!(parse_command("box  52000"), Ok(Command::Many(Kind::Box, COUNT_MAX)));
        for bad in ["stack 0", "stack 52001", "stack x", "stack -3", "clear 3", "stack 2 3", "ball 4", ""] {
            assert!(parse_command(bad).is_err(), "`{bad}` refused");
        }
        assert_eq!(grid_at(Kind::Box, 0), GRID_AT);
        assert_eq!(grid_at(Kind::Stack, 0)[1], FLOOR_GAP);
        // 102 stacks (510 boxes, the plane's room under 520 shapes): every place apart from the others, and from the
        // single spawns' rows (z -1.0 to -2.2).
        let at: Vec<[f64; 3]> = (0..102).map(|n| grid_at(Kind::Stack, n)).collect();
        for (i, a) in at.iter().enumerate() {
            assert!(a[2] <= -3.0 + 1e-9, "past the rows: {a:?}");
            for b in &at[i + 1..] {
                let d = ((a[0] - b[0]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
                assert!(d >= GRID_STEP - 1e-9, "{a:?} and {b:?} {d} m apart");
            }
        }
        assert!((grid_at(Kind::Box, GRID_ACROSS)[2] - (GRID_AT[2] - GRID_STEP)).abs() < 1e-9, "the second row");
        // A full layer on, the same place a layer up: a stack clear of the one below (@design-reviewer's L1).
        let layer = GRID_ACROSS * grid_rows(GRID_STEP);
        let (low, high) = (grid_at(Kind::Stack, 0), grid_at(Kind::Stack, layer));
        assert_eq!((low[0], low[2]), (high[0], high[2]));
        assert!((high[1] - low[1] - STACK_LAYER).abs() < 1e-9, "{low:?} {high:?}");
        assert!((grid_at(Kind::Box, layer)[1] - GRID_AT[1] - GRID_STEP).abs() < 1e-9);
        // Every place a count allows is on the plane's floor, a metre in from its edge, carried over or not
        // (@xr-eng's L1: 10 to a row went off the floor past 240).
        let edge = pe_world::preset::PLANE_SIDE / 2.0 - 1.0;
        for n in 0..COUNT_MAX {
            let [x, _, z] = grid_at(Kind::Box, n);
            assert!(x.abs() <= edge && z.abs() <= edge, "place {n} at {x}, {z}: off the floor");
        }
        // The grid's last place is on the plane: the world takes a stack there.
        let me = MemberKey([1; 32]);
        let (api, c) = (plane_api(me, true), person(me));
        let dry = ApplyOpts { mode: pe_seams::world_api::Mode::DryRun, ..Default::default() };
        let o = api.apply(&c, spawn_tx(Kind::Stack, at[101]), &dry).expect("an answer");
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
    }

    /// pe-api limits changes per second (api.md 9.3), dry runs too: 60 spawns asked back to back,
    /// as a counted spawn's jobs come, are each taken once the rate allows, never refused `rate_limited` (K4's R5',
    /// where 43 of 102 were).
    #[test]
    fn spawns_asked_faster_than_the_change_rate_wait_their_turn() {
        let me = MemberKey([1; 32]);
        let (api, c) = (plane_api(me, true), person(me));
        let dry = ApplyOpts { mode: pe_seams::world_api::Mode::DryRun, ..Default::default() };
        let tx = spawn_tx(Kind::Box, grid_at(Kind::Box, 0));
        for i in 0..60 {
            let o = paced(&*api, &c, &tx, &dry).unwrap_or_else(|e| panic!("spawn {i}: {e:?}"));
            assert_eq!(o.status, Status::Accepted, "spawn {i}: {:?}", o.refusal);
        }
        // Since the friend test 11-27 the bucket is 2,000 a second with a burst of 4,000 (pe-api rate.rs), which a
        // test asking back to back can't spend; pe-api's own test (the_rate_limit_applies_per_principal) shows the
        // bucket refusing at a lower rate.
    }

    /// A machine behind the present: its own changes don't apply here within the wait, so every `apply` comes back
    /// `queued` (checked as a dry run on the same snapshot), and every query still shows what it was asked to delete.
    /// It records each delete it was sent.
    struct Behind {
        inner: Arc<dyn WorldApi>,
        deleted: Mutex<Vec<String>>,
    }

    impl WorldApi for Behind {
        fn session(&self, c: &Caller) -> pe_seams::world_api::SessionInfo {
            self.inner.session(c)
        }
        fn schema(
            &self,
            c: &Caller,
            q: &pe_seams::world_api::SchemaQuery,
        ) -> Result<pe_seams::world_api::Schema, pe_seams::world_api::ApiError> {
            self.inner.schema(c, q)
        }
        fn query(
            &self,
            c: &Caller,
            q: &Query,
        ) -> Result<pe_seams::world_api::QueryResult, pe_seams::world_api::ApiError> {
            self.inner.query(c, q)
        }
        fn apply(&self, c: &Caller, tx: Transaction, _: &ApplyOpts) -> Result<Outcome, pe_seams::world_api::ApiError> {
            let v = serde_json::to_value(&tx).unwrap();
            let ids = v["ops"].as_array().unwrap().iter().filter_map(|o| o["id"].as_str().map(str::to_string));
            self.deleted.lock().unwrap().extend(ids);
            let dry = ApplyOpts { mode: pe_seams::world_api::Mode::DryRun, ..Default::default() };
            let o = self.inner.apply(c, tx, &dry)?;
            assert!(o.refusal.is_none(), "the deletes pass: {:?}", o.refusal);
            Ok(Outcome { status: Status::Queued, dry_run: false, ..o })
        }
        fn watch(
            &self,
            c: &Caller,
            f: &pe_seams::world_api::Filter,
            cursor: Option<&pe_seams::world_api::Cursor>,
            wait: std::time::Duration,
        ) -> Result<pe_seams::world_api::Changes, pe_seams::world_api::ApiError> {
            self.inner.watch(c, f, cursor, wait)
        }
        fn history(
            &self,
            c: &Caller,
            q: &pe_seams::world_api::HistoryQuery,
        ) -> Result<pe_seams::world_api::History, pe_seams::world_api::ApiError> {
            self.inner.history(c, q)
        }
        fn revert(
            &self,
            c: &Caller,
            change: pe_seams::world_api::TxId,
            opts: &ApplyOpts,
        ) -> Result<Outcome, pe_seams::world_api::ApiError> {
            self.inner.revert(c, change, opts)
        }
        fn capture(
            &self,
            c: &Caller,
            r: &pe_seams::world_api::CaptureRequest,
            deadline: std::time::Instant,
        ) -> Result<pe_seams::world_api::Capture, pe_seams::world_api::ApiError> {
            self.inner.capture(c, r, deadline)
        }
        fn code_check(
            &self,
            c: &Caller,
            r: &pe_seams::world_api::CodeCheck,
        ) -> Result<pe_seams::world_api::Diagnostics, pe_seams::world_api::ApiError> {
            self.inner.code_check(c, r)
        }
    }

    /// The friend test 11-27 (@coordinator-opus): on a machine behind the present, a clear stopped at
    /// its first batch answered `queued`, after 32 of the pile. Now it sends a delete for every root of `/Spawned`,
    /// each once, past the 256 of one query page.
    #[test]
    fn a_clear_on_a_machine_behind_the_present_sends_a_delete_for_every_root() {
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        use pe_world::edit::{Actor, Op, Target};
        use pe_world::preset::{Preset, Session, find, m1_session, plane_names as n};
        let keys = TestKeys::new(3, 1);
        let ka = keys.key(0);
        let line = pe_seams::LineId(pe_seams::Hash([7; 32]));
        let s = Session {
            seed: 5,
            origin: pe_seams::Pos::ORIGIN,
            preset: Preset::Plane,
            line,
            rate: pe_seams::SimRate::DEFAULT,
            gravity: pe_world::GRAVITY,
            agree: b"settings".to_vec(),
            members: vec![(ka, pe_world::perm::ADMIN | pe_world::perm::EDITOR)],
        };
        let mut w = m1_session(&s, pe_world::BlobStore::default()).expect("the plane");
        let (template, spawned) = (find(&w, n::BOX).unwrap(), find(&w, n::SPAWNED).unwrap());
        let mut author = EntryBuilder::on_line(&keys, 0, line);
        const ROOTS: usize = 300;
        let copy = |new| Op::Copy {
            source: Target::Existing(template),
            new,
            parent: Target::Existing(spawned),
            index: None,
            size: 1,
            of: pe_world::edit::copied_mark(&[template]),
        };
        let t = pe_world::edit::Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: (0..ROOTS as u32).map(copy).collect(),
            blobs: vec![],
        };
        let e = author.next(pe_seams::Class::Edit, pe_seams::Frame(1), bytes::Bytes::from(t.encode()));
        assert!(matches!(w.apply_edit(pe_seams::Frame(1), &e).0, pe_seams::Outcome::Applied { .. }));
        w.set_frame(pe_seams::Frame(2));
        let facts =
            crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(ka) };
        let api = crate::api::Ports::new(w.snapshot(pe_seams::Frame(2)), facts, || {}).api();
        let a = person(ka);
        let roots = children(&*api, &a, false).unwrap();
        assert_eq!(roots.len(), ROOTS, "every root, past one page");
        let behind = Behind { inner: api, deleted: Mutex::new(vec![]) };
        let said = clear_with(&behind, &a, &ApplyOpts::default(), CLEAR_ROUNDS, Whose::Everyone);
        let mut deleted = behind.deleted.into_inner().unwrap();
        deleted.sort();
        let mut want = roots;
        want.sort();
        assert_eq!(deleted, want, "a delete for every root, each once ({said})");
        assert_eq!(said, format!("Cleared 0, {ROOTS} more sent (this machine is behind; they go as it catches up)"));
    }
}
