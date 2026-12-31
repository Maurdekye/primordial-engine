//! pe-logic's wasmtime runner as a [`ScriptRunner`]: the `logic` feature (@coordinator-opus).
//!
//! - **Modules come ready** (increment 1): [`LogicRunner::insert`] takes a module as the build service gives it, and
//!   pe-logic validates, meters and compiles it. The runner keys it by the hash of its metered bytes, which a row's
//!   `author_module` names (logic.md 6.2 step 3).
//! - **Modules loaded on another thread** (logic.md 6.2 steps 3-4: a member builds a pending version and holds its
//!   module before it attests): a [`ModuleInbox`], taken from the runner before the replica owns it, loads a module on
//!   the thread that calls it, so the sim thread never compiles a built module: loading the 18 KB tally takes about
//!   5 ms and a 264 KB module 50-84 ms [V logic.md 4.2, 5.2a], against a 13.9 ms frame at 72 Hz. The runner takes
//!   what has arrived at the start of a frame, its `LogicPrePhysics` stage, so both stages of a frame see the same
//!   modules. When a module arrives is this machine's timing, not the world's: a take can land inside a re-simulation,
//!   so one advance can step some frames without the module and later ones with it. At n = 2 that is harmless:
//!   every member holds the module at F, since it attests only after loading it. With 3 or more, a replica that
//!   stepped frames at or past F without the module must hold its frame signatures from F (since M2 F6, `module_holds`;
//!   the vote's `vote_holds` went in F6 step 5) and step again from F once it holds it (replica.md 5.3; 8.2).
//! - **Binding** (logic.md 3.2, 6.2; world-model.md 7.9): a row binds its module under the ids its version V gives
//!   (`pe_world::script::script_component_id` over each of the manifest's own components, the tag `tag_desc(V)`),
//!   every one of which must be among the row's ids, and under the engine components of 3.2's table. A script stays
//!   bound while its row names the same module, version and ids. A row whose module would not bind for a reason of the
//!   module's own is not tried again until the runner is given another module.
//! - **One module set, several runners** (joiner archives piece 4; divergence.md row 4b): every inbox and every
//!   runner made from one runner ([`LogicRunner::fork`], [`ModuleInbox::runner`]) share one library of loaded modules,
//!   in arrival order. Each runner takes what is new at its next frame start, so the merge's off-loop copies O and W
//!   each get every module the build service loads, with their own per-frame state. A copy about to step into a frame
//!   whose version it lacks waits for it ([`ScriptRunner::wait_loaded`]): until the module arrives, the build service
//!   reports that it failed ([`ModuleInbox::fail`]), or the merge is cancelled. It asks for it first
//!   ([`ModuleInbox::asked`]): the build service can't know of it from the running world, which may not have the script.
//! - **The thread** that steps a replica with this runner needs [`LogicRunner::thread_stack`] of native stack:
//!   wasmtime checks its own stack limit against the stack it entered on (pe-logic `Settings::thread_stack`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use pe_core::Hash;
use pe_logic::manifest::{Manifest, is_own, is_theirs};
use pe_logic::run::{self, EngineComponent, Loaded, Logic, RunSettings, StageCtx};
use pe_logic::runtime::{self, LoadError, Script, Settings};
use pe_sdk::layout::Stage as SdkStage;
use pe_seams::Stage;
use pe_sim::{ComponentDesc, ComponentId, Registry, SimStore};
use pe_world::BlobStore;
use pe_world::script::{AssetId, ENGINE_COMPONENTS, ModuleRow, ScriptTouch, script_component_id, tag_desc};

use super::{Modules, ScriptEvent, ScriptRow, ScriptRunner, StageOutcome, StageWorld, Waited};

#[path = "local_host.rs"]
pub mod local_host;

/// A module the runner holds. A clone shares the compiled code ([`Script`]'s clone) but copies the metered bytes, so
/// each runner of a module set and the shelf keep one copy each (@shader-reviewer's L1: make them shared if modules get
/// large).
#[derive(Clone)]
struct Held {
    metered: Bytes,
    manifest: Manifest,
    /// The module as [`LogicRunner::insert`] or [`ModuleInbox::load`] compiled it. Each binding takes a clone, which
    /// shares the compiled code, so a re-binding (a rollback across the script's activation, or its row leaving and
    /// coming back) never compiles on the sim thread. Re-binding the 9.5 KB lamp took a median 12.1 ms when it
    /// loaded the module again and takes 0.15 ms with a clone [V release, 40 re-bindings each, under load]. The cost
    /// is memory: every module held keeps its compiled code, where it kept the wasm before (an M1 session holds a
    /// few). A clone carries the settings the module was loaded with, which are the runner's, fixed at
    /// [`LogicRunner::new`]: a runner whose settings could change would load again rather than clone (@iter-bench).
    script: Script,
}

impl Held {
    /// Loads `wasm` as the build service gives it: validated, metered and compiled, and its manifest read, which runs
    /// the module (so the calling thread needs `Settings::thread_stack` of native stack). With its hash.
    fn load(engine: &wasmtime::Engine, settings: Settings, wasm: &[u8]) -> Result<(Hash, Held), LoadError> {
        Held::of(Script::load(engine, settings, wasm)?)
    }

    /// A module pe-logic has loaded, with its manifest read (which runs it) and its hash. A manifest that won't read
    /// is the module's own fault, the same everywhere, so it is refused (the API's `Manifest` kind), never a
    /// `LoadError::Compile`, which pe-logic keeps for this machine's own faults.
    fn of(script: Script) -> Result<(Hash, Held), LoadError> {
        let manifest = run::read_manifest(&script).map_err(|e| refused(format!("its manifest: {}", e.0)))?;
        let hash = script.module_hash();
        let metered = Bytes::from(script.metered.clone());
        Ok((hash, Held { metered, manifest, script }))
    }
}

/// A refusal of the module's own making that the metering pass's kinds don't name: its manifest or its components.
fn refused(message: String) -> LoadError {
    LoadError::Refused(pe_logic::meter::Refusal { kind: pe_logic::meter::RefusalKind::Abi, message })
}

/// The modules loaded through any [`ModuleInbox`] of one module set, in their order of arrival, and the builds the build
/// service reported failed (module doc). Append-only: each runner of the set remembers how far it has taken.
#[derive(Default)]
struct Shelf {
    modules: Vec<(Hash, Held)>,
    failed: BTreeMap<Hash, String>,
    /// This machine builds nothing any more ([`ModuleInbox::builds_nothing`]), and why.
    no_builds: Option<String>,
    /// The builds the build service has under way ([`ModuleInbox::build_started`]), until each loads or fails.
    building: BTreeSet<Hash>,
    /// What copies wait for ([`ModuleInbox::asked`]), by module, until each loads or fails.
    asked: BTreeMap<Hash, Asked>,
}

/// A script whose module a copy waits for: its row in the copy's world, and where its source is.
#[derive(Clone)]
pub struct Asked {
    pub asset: AssetId,
    pub row: ModuleRow,
    pub blobs: BlobStore,
}

/// One module set: its shelf, and the signal a waiting runner sleeps on.
#[derive(Default)]
struct Library {
    shelf: Mutex<Shelf>,
    arrived: Condvar,
}

impl Shelf {
    /// Why `module` won't come: its build failed, or nothing is built here.
    fn wont_come(&self, module: &Hash) -> Option<&String> {
        self.failed.get(module).or(self.no_builds.as_ref())
    }
}

type Arrived = Arc<Library>;

fn lock(arrived: &Arrived) -> MutexGuard<'_, Shelf> {
    // A thread that panicked while holding the lock left the shelf whole: every change to it is one push or insert.
    arrived.shelf.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Puts a loaded module on the shelf, and wakes every runner waiting for one.
fn shelve(arrived: &Arrived, hash: Hash, held: Held) {
    let mut shelf = lock(arrived);
    shelf.failed.remove(&hash);
    shelf.building.remove(&hash);
    shelf.asked.remove(&hash);
    shelf.modules.push((hash, held));
    drop(shelf);
    arrived.arrived.notify_all();
}

/// How often a waiting runner looks at its cancel flag.
const WAIT_SLICE: Duration = Duration::from_millis(20);

/// Loads modules for a [`LogicRunner`] on another thread, such as pe-app's build thread (module doc). Clone it for
/// each thread that loads; every clone feeds the same runner.
#[derive(Clone)]
pub struct ModuleInbox {
    engine: wasmtime::Engine,
    settings: Settings,
    run: RunSettings,
    arrived: Arrived,
}

impl ModuleInbox {
    /// Loads a module as [`LogicRunner::insert`] does, but on the calling thread, which needs
    /// [`ModuleInbox::thread_stack`] of native stack. The runner takes it at the start of its next frame. Returns the
    /// hash of its metered bytes, the `author_module` a row names it by. A module that won't load leaves nothing.
    pub fn load(&self, wasm: &[u8]) -> Result<Hash, LoadError> {
        let (hash, held) = Held::load(&self.engine, self.settings, wasm)?;
        shelve(&self.arrived, hash, held);
        Ok(hash)
    }

    /// The build service couldn't give `module` (its build failed here, or it didn't match): a runner waiting for it
    /// ([`ScriptRunner::wait_loaded`]) stops waiting, with `why`. A module that arrives later still counts. The report
    /// stays until then, so a later wait for it in the same session fails at once: the build service doesn't retry a
    /// failed build within a session.
    pub fn fail(&self, module: Hash, why: String) {
        let mut shelf = lock(&self.arrived);
        shelf.building.remove(&module);
        shelf.asked.remove(&module);
        shelf.failed.insert(module, why);
        drop(shelf);
        self.arrived.arrived.notify_all();
    }

    /// This machine builds nothing: its build service didn't start, or it ended by itself. So every module that isn't here counts as failed, and nobody waits for one.
    pub fn builds_nothing(&self, why: String) {
        let mut shelf = lock(&self.arrived);
        shelf.building.clear();
        shelf.asked.clear();
        shelf.no_builds = Some(why);
        drop(shelf);
        self.arrived.arrived.notify_all();
    }

    /// The scripts whose modules copies wait for ([`ScriptRunner::ask_for`]) and that have neither loaded nor failed here.
    pub fn asked(&self) -> Vec<Asked> {
        lock(&self.arrived).asked.values().cloned().collect()
    }

    /// (M2 F6 E, @engine-architect's ruling on F5 row 1, part 2) The build service has started this machine's build
    /// of `module`: until it loads ([`ModuleInbox::load`] and its kin) or fails ([`ModuleInbox::fail`]), the runner
    /// says it is building ([`ScriptRunner::building`]), and the replica never counts it as one that won't come. Wakes
    /// no waiter.
    pub fn build_started(&self, module: Hash) {
        lock(&self.arrived).building.insert(module);
    }

    /// The build service's build of `module` ended with neither a load nor a failure (a pass that skipped it, or one
    /// whose module came out under another hash): the runner no longer says it is building, and nothing else changes.
    /// The next build of it marks it again ([`ModuleInbox::build_started`]).
    pub fn build_stopped(&self, module: Hash) {
        lock(&self.arrived).building.remove(&module);
    }

    /// A new runner over this inbox's module set, with every module loaded so far and the same settings: its own
    /// per-frame state, nothing bound yet (module doc; divergence.md row 4b's off-loop copies).
    pub fn runner(&self) -> LogicRunner {
        let mut r = LogicRunner::over(self.engine.clone(), self.settings, self.run, Arc::clone(&self.arrived));
        r.take_arrived();
        r
    }

    /// Describes a module as a `CommitScript` of version `v` registers it, without holding it, on the calling thread
    /// (which needs [`ModuleInbox::thread_stack`]): for the build service's checks of a member's build against the
    /// commit (logic.md 6.2 step 3) and for the author's own commit (pe-app's `Builder`). The hash is this runner's,
    /// from the settings it meters with.
    pub fn describe(&self, wasm: &[u8], v: &Hash) -> Result<Described, LoadError> {
        let (module, held) = Held::load(&self.engine, self.settings, wasm)?;
        Described::of(module, &held, v)
    }

    /// [`ModuleInbox::load`] for a module pe-logic has already loaded with this inbox's engine and settings
    /// ([`ModuleInbox::engine`], [`ModuleInbox::settings`]), as its `build_for_row` gives it: the runner holds this one,
    /// without loading it again. A module loaded with another engine must not come here.
    pub fn load_script(&self, script: Script) -> Result<Hash, LoadError> {
        let (hash, held) = Held::of(script)?;
        shelve(&self.arrived, hash, held);
        Ok(hash)
    }

    /// Takes a module's metered bytes as a fault bundle carries them (divergence.md 6), checked by pe-logic's
    /// `load_metered`: their hash must be `expected`, the row's `author_module`, and they must pass the metered checks
    /// and compile on this inbox's engine. They are never metered again. The runner takes it at the start of its next
    /// frame. The caller compares the bundle's runner identity with this runner's first (pe-logic's `check_identity`).
    pub fn load_metered(&self, metered: &[u8], expected: Hash) -> Result<Hash, LoadError> {
        let script = pe_logic::runtime::Script::load_metered(&self.engine, self.settings, metered, expected)?;
        self.load_script(script)
    }

    /// [`ModuleInbox::describe`] for a module pe-logic has already loaded with this inbox's engine and settings.
    pub fn describe_script(&self, script: &Script, v: &Hash) -> Result<Described, LoadError> {
        let (module, held) = Held::of(script.clone())?;
        Described::of(module, &held, v)
    }

    /// Whether `script` (loaded with this inbox's engine and settings) binds as version `v` will once the world has
    /// registered its commit: against an isolated registry of the world's engine components, the version's own
    /// components under V's ids and its tag (logic.md 3.2, 6.2; @astra-deliberator). The world's
    /// registry today can't be used, since it lacks the new version's tag and components, and bind refuses those. For
    /// the author's check (pe-app's `Builder`, so `code_check` and a commit), so a module that would never run is
    /// refused, with the reason, before it is committed (F5). Attesters don't run it: in M1 binding isn't part of what
    /// is attested (@fable-reviewer). Calls the module (its manifest), so the calling thread needs
    /// [`ModuleInbox::thread_stack`].
    pub fn trial_bind(&self, script: &Script, v: &Hash) -> Result<(), String> {
        let (_, held) = Held::of(script.clone()).map_err(|e| e.to_string())?;
        let own = own_components(&held.manifest, v)?;
        let tag = tag_desc(v);
        let mut registry = pe_world::components::engine_registry();
        // `pe.Player` is registered only in worlds that give members bodies (pe-world `register_player`), so the
        // first branch's registry lacks it; without it every script that reads players was refused here as "the
        // layout differs" (tower step C).
        registry
            .register_engine(<pe_world::components::Player as pe_sim::Component>::desc())
            .map_err(|e| format!("component pe.Player: {e}"))?;
        for c in own.iter().chain([&tag]) {
            registry.register(c.clone()).map_err(|e| format!("component {}: {e}", c.name()))?;
        }
        // Another script's component (logic.md 7.5) is taken as this module declares it: what the world has under that
        // name is known only where the script runs, and the bind there says if it differs.
        let mut others = Vec::new();
        for c in held.manifest.components.iter().filter(|c| is_theirs(&c.name)) {
            let bad = |e: String| format!("component {}: {e}", c.name);
            let (alias, name) = c.name.split_once('.').expect("another script's name has an alias");
            let of =
                held.manifest.uses.iter().find(|u| u.alias == alias).ok_or_else(|| bad("no such script".into()))?;
            let fields = run::component_desc(c, tag.id()).map_err(|e| bad(e.to_string()))?.fields().to_vec();
            let id =
                script_component_id(&Hash(of.asset), name, fields.clone()).ok_or_else(|| bad("its layout".into()))?;
            let theirs = ComponentDesc::new(id, name, fields).map_err(|e| bad(e.to_string()))?;
            others.push(Other { name: c.name.clone(), id: theirs.id(), tag: None });
            registry.register(theirs).map_err(|e| bad(e.to_string()))?;
        }
        let ids: Vec<ComponentId> = own.iter().map(|c| c.id()).collect();
        let (id, engine) = (tag.id(), table_with(&others));
        if run::is_local(&held.script, &held.manifest) {
            let mut logic = run::local::LocalLogic::new(RunSettings::default());
            return logic.bind(*v, held.script, held.manifest, &ids, id, &engine, &registry).map_err(|e| e.0);
        }
        Loaded::bind(*v, held.script, held.manifest, &ids, id, &engine, &registry).map(|_| ()).map_err(|e| e.0)
    }

    /// The engine this inbox's runner compiles with: a module loaded with it can go to [`ModuleInbox::load_script`].
    pub fn engine(&self) -> &wasmtime::Engine {
        &self.engine
    }

    /// The settings this inbox's runner meters and compiles with, which decide a module's hash.
    pub fn settings(&self) -> Settings {
        self.settings
    }

    /// The native stack a thread that calls [`ModuleInbox::load`] or [`ModuleInbox::describe`] needs: reading a
    /// module's manifest runs it.
    pub fn thread_stack(&self) -> usize {
        self.settings.thread_stack()
    }
}

/// A module as a `CommitScript` of version V registers it (logic.md 3.2, 6.2 step 3; [`ModuleInbox::describe`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Described {
    /// The hash of its metered bytes: the commit's `author_module`.
    pub module: Hash,
    /// Its own components under the ids V gives them (`pe_world::script::script_component_id`), in the manifest's
    /// order. With the tag `tag_desc(V)` these are the version's components, which the commit registers.
    pub components: Vec<ComponentDesc>,
    /// Its systems' names, in the manifest's order (what pe-api's `code_check` reports).
    pub systems: Vec<String>,
    /// The per-player modes its components declare (logic.md 7.4), under V's ids, ascending by (component, field):
    /// what the commit's `Register` carries beside the descriptions, and a voter's build must give the same.
    pub modes: Vec<pe_world::per_player::Declared>,
    /// Its manifest, for the commit's order preview (logic.md 3.5).
    pub manifest: Arc<Manifest>,
    /// Whether it is a local script's module (logic.md 7.5), as the commit must say.
    pub local: bool,
}

impl Described {
    /// The description of the module `module` whose manifest is `manifest`, under version `v`. A component that
    /// won't take an id is the module's own fault, so it is refused like a manifest that won't read.
    fn of(module: Hash, held: &Held, v: &Hash) -> Result<Described, LoadError> {
        let manifest = &held.manifest;
        let local = run::is_local(&held.script, manifest);
        let components = own_components(manifest, v).map_err(refused)?;
        let systems = manifest.systems.iter().map(|s| s.name.clone()).collect();
        let modes = declared_modes(manifest, &components).map_err(refused)?;
        Ok(Described { module, components, systems, modes, manifest: Arc::new(manifest.clone()), local })
    }
}

/// `manifest`'s declared per-player modes (logic.md 7.4) on `own` (its own components under V's ids, in its order),
/// as pe-world's `Register` carries them: each field by its index in the component's description, ascending by
/// (component id, field). pe-logic's manifest check has refused a mode on an engine component, a field out of range
/// and an unknown mode or selector; a selector naming a member has no code there.
fn declared_modes(manifest: &Manifest, own: &[ComponentDesc]) -> Result<Vec<pe_world::per_player::Declared>, String> {
    use pe_world::per_player::{Declared, Mode, ModeRow, Selector};
    let mut out = Vec::new();
    for m in &manifest.modes {
        let c = &manifest.components[m.component];
        let f = &c.fields[m.field];
        let desc = (own.iter().find(|d| d.name() == c.name)).ok_or_else(|| format!("{}: not its own", c.name))?;
        let field = (desc.fields().iter().position(|g| g.name == f.name))
            .and_then(|i| u16::try_from(i).ok())
            .ok_or_else(|| format!("{}.{}: no such field", c.name, f.name))?;
        let mode = Mode::from_code(m.mode).ok_or_else(|| format!("{}.{}: mode {}", c.name, f.name, m.mode))?;
        let selector = (Selector::from_code(m.selector, [0; 32]))
            .ok_or_else(|| format!("{}.{}: selector {}", c.name, f.name, m.selector))?;
        out.push(Declared { component: desc.id(), field, row: ModeRow { mode, selector } });
    }
    out.sort_by_key(|d| (d.component, d.field));
    Ok(out)
}

/// `manifest`'s own components (not the engine's, nor another script's) under the ids version `v` gives them, in the
/// manifest's order. An error is the module's own: the same module and version fail alike everywhere.
fn own_components(manifest: &Manifest, v: &Hash) -> Result<Vec<ComponentDesc>, String> {
    let own = manifest.components.iter().filter(|c| is_own(&c.name));
    own.map(|c| {
        let fields = run::component_desc(c, ComponentId(0)).map_err(|e| e.to_string())?.fields().to_vec();
        let id = script_component_id(v, &c.name, fields).ok_or_else(|| format!("component {}: no id", c.name))?;
        run::component_desc(c, id).map_err(|e| e.to_string())
    })
    .collect()
}

/// pe-world's per-player snapshot as pe-logic's runner reads it (logic.md 7.4).
struct View(pe_world::per_player::PerPlayerView);

impl pe_logic::feed::PerPlayer for View {
    fn any(&self, component: ComponentId) -> bool {
        self.0.tables.any(component)
    }

    fn objects(&self, component: ComponentId) -> Option<Vec<pe_core::ObjectId>> {
        self.0.tables.objects_of(component)
    }

    fn fields(&self, object: pe_core::ObjectId, component: ComponentId, fields: u16) -> Vec<pe_logic::feed::PerField> {
        use pe_logic::feed::{Mode, PerField, Selector};
        use pe_world::per_player as w;
        (self.0.tables.fields_of(object, component, fields).into_iter())
            .map(|(field, r)| PerField {
                field,
                mode: match r.mode {
                    w::Mode::Decoupled => Mode::Decoupled,
                    w::Mode::Desynchronized => Mode::Desynchronized,
                },
                selector: match r.selector {
                    w::Selector::Latest => Selector::Latest,
                    w::Selector::Any => Selector::Any,
                    w::Selector::All => Selector::All,
                    w::Selector::Sum => Selector::Sum,
                    w::Selector::Average => Selector::Average,
                    w::Selector::Min => Selector::Min,
                    w::Selector::Max => Selector::Max,
                    w::Selector::Member(m) => Selector::Member(m),
                    w::Selector::Holder => Selector::Holder,
                    w::Selector::Owner => Selector::Owner,
                },
            })
            .collect()
    }

    fn feed(
        &self,
        object: pe_core::ObjectId,
        component: ComponentId,
        field: u16,
    ) -> Vec<pe_logic::feed::Published<'_>> {
        (self.0.tables.feed_of(object, component, field).into_iter())
            .map(|(member, v)| pe_logic::feed::Published {
                member,
                value: &v.value[..],
                frame: v.frame.0,
                order: u64::from(v.index),
            })
            .collect()
    }

    fn members(&self) -> &[pe_core::MemberKey] {
        &self.0.members
    }

    fn holder(&self, object: pe_core::ObjectId) -> Option<pe_core::MemberKey> {
        self.0.holders.get(&object).copied()
    }

    fn owner(&self, object: pe_core::ObjectId) -> Option<pe_core::MemberKey> {
        self.0.owner(object)
    }

    fn changed(&self, was: &dyn pe_logic::feed::PerPlayer) -> Option<Vec<pe_core::ObjectId>> {
        self.0.changed_since(&was.as_any()?.downcast_ref::<View>()?.0)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

/// 3.2's table of the engine components a script may name, as pe-logic's bind takes it.
fn engine_table() -> Vec<EngineComponent<'static>> {
    (ENGINE_COMPONENTS.iter())
        .map(|e| EngineComponent { name: e.name, id: e.id, scripts_may_write: e.scripts_may_write, tag: None })
        .collect()
}

/// The fields the physics step reads and writes, as the order within a frame sees it (logic.md 3.5), from the
/// replica's physics stage (the movers, the hands, the step and the write-back; @vdw-physics). It reads bodies,
/// shapes, all of a pose (its scale sizes the shapes), the hierarchy (compound shapes, world poses), names (inert
/// template folders), hands and players. It writes a pose's `chunk`, `pos` and `rot`, never its `scale` (`place`
/// keeps the old scale), and `BodyState` at cut frames. It writes no hand or player row: `end_frame` writes a
/// player's `moved` and `prev_feet`, as world state between frames. `tests/players.rs` and peworld's grab-and-throw
/// test check the writes, field by field for `Transform`.
pub fn physics_fields() -> &'static pe_logic::order::Physics<pe_logic::run::Field> {
    use pe_world::components::ids;
    static TABLE: std::sync::OnceLock<pe_logic::order::Physics<pe_logic::run::Field>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let whole = |c: ComponentId| (c, pe_logic::run::WHOLE);
        let transform = |name: &str| {
            let fields = <pe_sim::Transform as pe_sim::Component>::fields();
            let i = fields.iter().position(|f| f.name == name).expect("a Transform field");
            (ComponentId::TRANSFORM, i as u32)
        };
        pe_logic::order::Physics {
            reads: [
                ids::RIGID_BODY,
                ids::COLLIDER,
                ComponentId::TRANSFORM,
                ComponentId::NODE,
                ids::NAME,
                // A body under a folder is never built (pe-world `templates::inert_in`; @vdw-physics).
                ids::FOLDER,
                // Nor one that is switched off (pe-world `switch`).
                ids::ACTIVE,
                ids::HAND,
                ids::PLAYER,
            ]
            .into_iter()
            .map(whole)
            .collect(),
            writes: ["chunk", "pos", "rot"].into_iter().map(transform).chain([whole(ids::BODY_STATE)]).collect(),
        }
    })
}

/// What a row binds.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Binding {
    module: Hash,
    version: Hash,
    components: Vec<ComponentId>,
    born: pe_core::Frame,
    activated: (pe_core::Frame, bool),
    /// The components of each other script its module names, in its `uses`' order: a version of one with other ids binds
    /// this script again. `None` for an asset the world doesn't have.
    uses: Vec<Option<Vec<ComponentId>>>,
}

/// Another script's component that a manifest names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Other {
    /// Under the manifest's name for it (`door.Hinge`).
    pub name: String,
    pub id: ComponentId,
    /// Its script's tag in that version.
    pub tag: Option<ComponentId>,
}

/// The components of other scripts that `manifest` names (logic.md 7.5), each with its id in this world: the one of that
/// name among the components of its asset's current version. One the world doesn't have is left out. A function of the
/// world alone, so every machine answers alike, whether or not it holds the other script's module. A player's shader is
/// named the same way, for its inputs.
pub fn others(manifest: &Manifest, modules: Option<Modules>, registry: &Registry) -> Vec<Other> {
    (manifest.components.iter().filter(|c| is_theirs(&c.name)))
        .filter_map(|c| {
            let (alias, name) = c.name.split_once('.')?;
            let of = manifest.uses.iter().find(|u| u.alias == alias)?;
            let ids = modules?.components(&of.asset)?;
            let named = |name| ids.iter().copied().find(|&id| registry.get(id).is_some_and(|d| d.name() == name));
            Some(Other { name: c.name.clone(), id: named(name)?, tag: named(pe_world::script::TAG_NAME) })
        })
        .collect()
}

/// [`engine_table`] and `others`, as pe-logic's bind takes them.
fn table_with(others: &[Other]) -> Vec<EngineComponent<'_>> {
    let mut t: Vec<EngineComponent<'_>> = engine_table();
    t.extend(others.iter().map(|o| EngineComponent { name: &o.name, id: o.id, scripts_may_write: true, tag: o.tag }));
    t
}

/// What a row's module binds with ([`LogicRunner::parts`]).
struct Parts {
    script: Script,
    manifest: Manifest,
    own: Vec<ComponentId>,
    tag: ComponentId,
    others: Vec<Other>,
}

/// pe-logic's runner (module doc).
pub struct LogicRunner {
    engine: wasmtime::Engine,
    settings: Settings,
    run: RunSettings,
    held: BTreeMap<Hash, Held>,
    /// Its module set's shelf, and how much of it this runner has taken.
    arrived: Arrived,
    taken: usize,
    /// How long [`ScriptRunner::wait_loaded`] has waited, in all: this machine's, for a progress line.
    waited: Duration,
    logic: Logic,
    /// The binding of each script in `logic`.
    bound: BTreeMap<AssetId, Binding>,
    /// Rows whose module would not bind for a reason of its own, not tried again until another module comes.
    refused: BTreeMap<AssetId, Binding>,
    /// Why each row of the last stage did not run here (`rebind`'s reason): this machine's, for
    /// [`ScriptRunner::why_missing`].
    why: BTreeMap<AssetId, String>,
    /// Each script's last fault here, in a sentence, for [`ScriptRunner::faults`]: the world keeps only its frame and
    /// code (3.6). Only scripts the world marks faulted: a fault a rollback undid, or a script that left, is dropped
    /// at the next stage (@shader-reviewer's Low on F5), so the text is the fault the world's frame names.
    faults: BTreeMap<AssetId, String>,
    /// Each script refused a create or a copy for want of room, its module then, and the first reason.
    no_room: BTreeMap<AssetId, (Hash, String)>,
    /// The scripts stopped on objects, as their marks have it.
    stopped_on: BTreeMap<AssetId, StoppedOn>,
    /// The last such failure of each script seen here, in more detail than its mark holds: object, step and fault.
    stop_seen: BTreeMap<AssetId, (pe_core::ObjectId, u64, String)>,
    /// The world's pin table as last given, and the pins that cut from it, in its key order: rebuilt only when the
    /// stage's table is another `Arc` (@fable-reviewer's L4).
    pins: Option<(Arc<pe_world::cycle_pins::Pins>, Vec<run::CyclePin>)>,
    /// The order's inputs for the commit's preview, with the order generation they were built at.
    order_inputs: Mutex<Option<(u64, Arc<pe_seams::replica::OrderInputs>)>>,
}

/// Where a script is stopped on objects, read from its marks when `rows` was their column's generation.
struct StoppedOn {
    marks: run::Stops,
    rows: u64,
    objects: usize,
    /// What went wrong on the last one, and on which others it is stopped.
    why: String,
}

/// How many objects a script's author is told by their ids.
const STOPS_NAMED: usize = 8;

impl LogicRunner {
    /// Reads where scripts are stopped on objects from the marks alone, so a machine that joined later, or stepped back,
    /// says the same. A script whose marks didn't change costs one lookup.
    fn look_at_stops(&mut self, store: &SimStore) {
        let mut was = std::mem::take(&mut self.stopped_on);
        for l in self.logic.scripts() {
            let Some(marks) = l.stops().filter(|m| store.count(m.at) > 0) else { continue };
            let (key, rows) = (l.key().0, store.column_gens(marks.at).1);
            if let Some(s) = was.remove(&key).filter(|s| (s.marks, s.rows) == (marks, rows)) {
                self.stopped_on.insert(key, s);
                continue;
            }
            let (mut objects, mut last, mut named) = (0, None, Vec::new());
            for (o, mark) in marks.on(store) {
                objects += 1;
                if named.len() <= STOPS_NAMED {
                    named.push(o);
                }
                if last.is_none_or(|(_, m): (_, run::Stopped)| mark.step >= m.step) {
                    last = Some((o, mark));
                }
            }
            let Some((o, mark)) = last else { continue };
            let seen = self.stop_seen.get(&key).filter(|(at, step, _)| (*at, *step) == (o, mark.step));
            let fault = seen.map_or_else(|| runtime::fault_name(mark.code).to_string(), |s| s.2.clone());
            let system = l.manifest().systems.get(mark.system as usize).map_or("", |s| s.name.as_str());
            let mut why =
                format!("system {system} faulted on object {:032x} at step {}: {fault}", o.to_u128(), mark.step);
            named.retain(|&n| n != o);
            named.truncate(STOPS_NAMED);
            if !named.is_empty() {
                let ids: Vec<String> = named.iter().map(|n| format!("{:032x}", n.to_u128())).collect();
                why += &format!("; also stopped on {}", ids.join(", "));
                let more = objects - 1 - named.len();
                if more > 0 {
                    why += &format!(" and {more} more");
                }
            }
            self.stopped_on.insert(key, StoppedOn { marks, rows, objects, why });
        }
    }

    /// A runner with these settings, which are part of its identity.
    pub fn new(settings: Settings, run: RunSettings) -> Result<LogicRunner, String> {
        let engine = runtime::engine(&settings).map_err(|e| e.to_string())?;
        Ok(LogicRunner::over(engine, settings, run, Arrived::default()))
    }

    fn over(engine: wasmtime::Engine, settings: Settings, run: RunSettings, arrived: Arrived) -> LogicRunner {
        LogicRunner {
            engine,
            settings,
            run,
            held: BTreeMap::new(),
            arrived,
            taken: 0,
            waited: Duration::ZERO,
            logic: Logic::new(run),
            bound: BTreeMap::new(),
            refused: BTreeMap::new(),
            why: BTreeMap::new(),
            faults: BTreeMap::new(),
            no_room: BTreeMap::new(),
            stopped_on: BTreeMap::new(),
            stop_seen: BTreeMap::new(),
            pins: None,
            order_inputs: Mutex::new(None),
        }
    }

    /// A runner over this one's module set (module doc): every module it holds or its inboxes loaded, its settings, and
    /// none of its per-frame state. For the merge's off-loop copies O and W (divergence.md row 4b), one each.
    pub fn fork(&self) -> LogicRunner {
        let mut r = LogicRunner::over(self.engine.clone(), self.settings, self.run, Arc::clone(&self.arrived));
        for (hash, held) in &self.held {
            r.held.insert(*hash, held.clone());
        }
        r.take_arrived();
        r
    }

    /// A handle that loads modules for this runner on another thread (module doc). Take it before the replica owns the
    /// runner.
    pub fn inbox(&self) -> ModuleInbox {
        ModuleInbox {
            engine: self.engine.clone(),
            settings: self.settings,
            run: self.run,
            arrived: Arc::clone(&self.arrived),
        }
    }

    /// A runner with pe-logic's default settings (`Settings::default()`, `RunSettings::default()`).
    pub fn with_defaults() -> Result<LogicRunner, String> {
        LogicRunner::new(Settings::default(), RunSettings::default())
    }

    /// The native stack a thread that steps a replica with this runner needs (module doc).
    pub fn thread_stack(&self) -> usize {
        self.settings.thread_stack()
    }

    /// Takes a module as the build service gives it: validated, metered and compiled. Returns the hash of its metered
    /// bytes, the `author_module` a row names it by. It goes on the module set's shelf too, so every runner of the set
    /// gets it (module doc); this one holds it at once.
    pub fn insert(&mut self, wasm: &[u8]) -> Result<Hash, LoadError> {
        let (hash, held) = Held::load(&self.engine, self.settings, wasm)?;
        {
            let mut shelf = lock(&self.arrived);
            shelf.failed.remove(&hash);
            // Taken up to here already: then this one counts as taken too, and isn't held again at the next take.
            let level = shelf.modules.len() == self.taken;
            shelf.modules.push((hash, held.clone()));
            if level {
                self.taken = shelf.modules.len();
            }
        }
        self.arrived.arrived.notify_all();
        self.hold(hash, held);
        Ok(hash)
    }

    fn hold(&mut self, hash: Hash, held: Held) {
        self.held.insert(hash, held);
        self.refused.clear();
    }

    /// Holds what the module set's inboxes have loaded since this runner's last take.
    fn take_arrived(&mut self) {
        let new: Vec<(Hash, Held)> = {
            let shelf = lock(&self.arrived);
            let new = shelf.modules[self.taken.min(shelf.modules.len())..].to_vec();
            self.taken = shelf.modules.len();
            new
        };
        for (hash, held) in new {
            self.hold(hash, held);
        }
    }

    /// `row`'s module bound under its ids, or why not. `Err((reason, of_the_module))`: `of_the_module` is true when
    /// the reason is the module's own, so the same module, version and ids would fail again whatever the world holds.
    fn bind(&self, row: &ScriptRow, modules: Option<Modules>, registry: &Registry) -> Result<Loaded, (String, bool)> {
        let p = self.parts(row, modules, registry)?;
        let table = table_with(&p.others);
        let mut loaded = Loaded::bind(Hash(row.asset), p.script, p.manifest, &p.own, p.tag, &table, registry)
            .map_err(|e| (e.0, true))?;
        loaded.set_born(row.born);
        loaded.set_activated(row.activated, row.guest);
        Ok(loaded)
    }

    /// What binding `row` needs, for either kind of script: its module, its own components' ids and its tag, each checked
    /// against the row and the registry. Errors as [`LogicRunner::bind`]'s.
    fn parts(&self, row: &ScriptRow, modules: Option<Modules>, registry: &Registry) -> Result<Parts, (String, bool)> {
        let held = self.held.get(&row.module).ok_or_else(|| (super::MODULE_NOT_HELD.to_string(), false))?;
        let tag = tag_desc(&row.version).id();
        let mut own = Vec::new();
        for want in own_components(&held.manifest, &row.version).map_err(|e| (e, true))? {
            // The world's own check of what bind checks too: until the world registers the version, it doesn't bind.
            if registry.get(want.id()) != Some(&want) {
                return Err((format!("component {} is not registered under this version", want.name()), false));
            }
            own.push(want.id());
        }
        if registry.get(tag).is_none() {
            return Err(("the version's tag is not registered".to_string(), false));
        }
        if let Some(id) = own.iter().chain([&tag]).find(|id| row.components.binary_search(id).is_err()) {
            return Err((format!("id {:?} is not among the row's", id), false));
        }
        let script = held.script.clone();
        debug_assert_eq!(script.module_hash(), row.module, "a held module is keyed by its metered bytes' hash");
        let others = others(&held.manifest, modules, registry);
        Ok(Parts { script, manifest: held.manifest.clone(), own, tag, others })
    }

    /// What `row` binds in a world with `modules`.
    fn binding(&self, row: &ScriptRow, modules: Option<Modules>) -> Binding {
        let uses = self.held.get(&row.module).map_or(&[][..], |h| &h.manifest.uses[..]);
        Binding {
            module: row.module,
            version: row.version,
            components: row.components.clone(),
            born: row.born,
            activated: (row.activated, row.guest),
            uses: uses.iter().map(|u| Some(modules?.components(&u.asset)?.to_vec())).collect(),
        }
    }

    /// Makes the bound scripts exactly `scripts`' rows that bind; returns the rows that don't.
    fn rebind(&mut self, scripts: &[ScriptRow], modules: Option<Modules>, registry: &Registry) -> Vec<AssetId> {
        let gone: Vec<AssetId> =
            self.bound.keys().filter(|a| !scripts.iter().any(|r| r.asset == **a)).copied().collect();
        for a in gone {
            self.bound.remove(&a);
            self.logic.remove(Hash(a));
        }
        self.why.retain(|a, _| scripts.iter().any(|r| r.asset == *a));
        let mut missing = Vec::new();
        for row in scripts {
            let want = self.binding(row, modules);
            if self.bound.get(&row.asset) == Some(&want) {
                continue;
            }
            if self.bound.remove(&row.asset).is_some() {
                self.logic.remove(Hash(row.asset));
            }
            if self.refused.get(&row.asset) == Some(&want) {
                missing.push(row.asset);
                continue;
            }
            match self.bind(row, modules, registry) {
                Ok(loaded) => {
                    self.logic.insert(loaded);
                    self.bound.insert(row.asset, want);
                    self.why.remove(&row.asset);
                }
                Err((why, of_the_module)) => {
                    if of_the_module {
                        self.refused.insert(row.asset, want);
                    }
                    self.why.insert(row.asset, why);
                    missing.push(row.asset);
                }
            }
        }
        missing
    }

    /// The declared name of event `index` of `system` in the bound script `asset`.
    fn event_name(&self, asset: Hash, system: &str, index: u32) -> Option<String> {
        let s = self.logic.scripts().find(|l| l.key() == asset)?;
        let sys = s.manifest().systems.iter().find(|s| s.name == system)?;
        sys.emits.get(index as usize).map(|(name, _)| name.clone())
    }
}

impl ScriptRunner for LogicRunner {
    /// pe-logic's bytes: its result version, wasmtime's, the pass's and the ABI's, and every setting that can change a
    /// result (S2's `RunnerIdentity`: pe-logic produces them).
    fn identity(&self) -> Bytes {
        Bytes::from(pe_logic::identity(&self.settings, &self.run))
    }

    /// A module an inbox loads counts from the start of the runner's next frame.
    fn holds(&self, module: &Hash) -> bool {
        self.held.contains_key(module)
    }

    fn module(&self, module: &Hash) -> Option<Bytes> {
        self.held.get(module).map(|h| h.metered.clone())
    }

    fn modules(&self) -> Vec<(Hash, Bytes)> {
        self.held.iter().map(|(hash, h)| (*hash, h.metered.clone())).collect()
    }

    fn why_missing(&self, asset: &AssetId) -> Option<String> {
        self.why.get(asset).cloned()
    }

    fn faults(&self) -> BTreeMap<AssetId, String> {
        self.faults.clone()
    }

    fn stopped_on(&self) -> BTreeMap<AssetId, (usize, String)> {
        self.stopped_on.iter().map(|(a, s)| (*a, (s.objects, s.why.clone()))).collect()
    }

    fn asking(&self) -> Vec<(ComponentId, Vec<ComponentId>)> {
        self.logic.scripts().filter(|l| l.asks()).map(|l| (l.tag(), l.component_ids().to_vec())).collect()
    }

    fn no_room(&self) -> BTreeMap<AssetId, String> {
        self.no_room.iter().map(|(a, (_, why))| (*a, why.clone())).collect()
    }

    /// What the order was computed from, for the commit's preview (logic.md 3.5): the bound scripts and the pins the
    /// order was given. Built again only when the order was computed again (`Logic::order_generation`).
    fn order_inputs(&self) -> Arc<pe_seams::replica::OrderInputs> {
        let generation = self.logic.order_generation();
        let mut cache = self.order_inputs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((g, inputs)) = &*cache
            && *g == generation
        {
            return inputs.clone();
        }
        let scripts = (self.logic.scripts())
            .map(|l| pe_seams::replica::OrderScript {
                asset: l.key().0,
                born: l.born().0,
                manifest: l.manifest().bytes.clone(),
                ids: l.component_ids().iter().map(|c| c.0).collect(),
                stopped: !self.logic.in_order(l.key()),
            })
            .collect();
        let pins = (self.pins.iter().flat_map(|(t, _)| t.iter()))
            .map(|(k, r)| pe_seams::replica::OrderPin {
                asset: k.script,
                system: k.system.clone(),
                component: k.component.0,
                field: k.field.clone(),
                kept: *r == pe_world::cycle_pins::PinRow::Kept,
            })
            .collect();
        // The order's own key: age, then asset. Each script's links are already in manifest order.
        let mut by_age: Vec<&Loaded> = self.logic.scripts().collect();
        by_age.sort_by_key(|l| (l.born(), l.key()));
        let drives = (by_age.iter())
            .flat_map(|l| {
                l.drives().into_iter().map(|d| pe_seams::replica::Drive {
                    asset: l.key().0,
                    link: d.link.to_string(),
                    needs: d.needs.iter().map(|c| c.0).collect(),
                    component: d.component.0,
                    fields: d.fields,
                })
            })
            .collect();
        let inputs = Arc::new(pe_seams::replica::OrderInputs { scripts, pins, not_running: Vec::new(), drives });
        *cache = Some((generation, inputs.clone()));
        inputs
    }

    fn cycle_notes(&self) -> Vec<pe_seams::replica::CycleNote> {
        let Some(order) = self.logic.order() else { return Vec::new() };
        let name = |at: run::OrderAt| -> Option<([u8; 32], String)> {
            let (key, pi) = at?;
            let l = self.logic.scripts().find(|l| l.key() == key)?;
            Some((key.0, l.system_name(pi)?.to_string()))
        };
        run::cycle_notes(order, name)
    }

    /// Waits until the module set holds `module` and takes it, the build service reports it failed, or `cancel` is set
    /// (checked every [`WAIT_SLICE`]). Only between frames: what it takes counts from the frame it is called before.
    fn wait_loaded(&mut self, module: &Hash, cancel: &AtomicBool) -> Result<(), Waited> {
        if self.held.contains_key(module) {
            return Ok(());
        }
        let started = Instant::now();
        let out = loop {
            self.take_arrived();
            if self.held.contains_key(module) {
                break Ok(());
            }
            if cancel.load(Ordering::Acquire) {
                break Err(Waited::Cancelled);
            }
            let shelf = lock(&self.arrived);
            if let Some(why) = shelf.wont_come(module) {
                break Err(Waited::Failed(why.clone()));
            }
            if shelf.modules.len() == self.taken {
                let _ = self.arrived.arrived.wait_timeout(shelf, WAIT_SLICE);
            }
        };
        self.waited += started.elapsed();
        out
    }

    fn ask_for(&self, asset: AssetId, row: &ModuleRow, blobs: &BlobStore) {
        let module = row.author_module;
        let mut shelf = lock(&self.arrived);
        if shelf.wont_come(&module).is_none() && !shelf.modules.iter().any(|(m, _)| *m == module) {
            shelf.asked.entry(module).or_insert_with(|| Asked { asset, row: row.clone(), blobs: blobs.clone() });
        }
    }

    fn waited(&self) -> Duration {
        self.waited
    }

    fn build_failed(&self, module: &Hash) -> bool {
        lock(&self.arrived).wont_come(module).is_some()
    }

    fn building(&self, module: &Hash) -> bool {
        lock(&self.arrived).building.contains(module)
    }

    /// [`LogicRunner::fork`]: the same module set, shared.
    fn fork_runner(&self) -> Option<Box<dyn ScriptRunner>> {
        Some(Box::new(LogicRunner::fork(self)))
    }

    fn stack_size(&self) -> Option<usize> {
        Some(LogicRunner::thread_stack(self))
    }

    fn run_stage(
        &mut self,
        stage: Stage,
        scripts: &[ScriptRow],
        store: &mut SimStore,
        world: &StageWorld<'_>,
    ) -> StageOutcome {
        let sdk_stage = match stage {
            Stage::LogicPrePhysics => {
                self.take_arrived();
                SdkStage::PrePhysics
            }
            Stage::LogicPostPhysics => SdkStage::PostPhysics,
            _ => return StageOutcome::default(),
        };
        let registry = store.registry().clone();
        let missing: Vec<AssetId> =
            self.rebind(scripts, world.modules, &registry).into_iter().filter(|a| !world.faulted.contains(a)).collect();
        let faulted: BTreeSet<Hash> = world.faulted.iter().map(|a| Hash(*a)).collect();
        let mut ctx = StageCtx::new(world.line, world.rate_hz, sdk_stage, &faulted);
        ctx.touches = world.touches;
        ctx.afar = world.elsewhere.map(|e| &e.runs);
        ctx.spoken_for = world.elsewhere.map(|e| &*e.spoken_for as &dyn Fn(pe_core::ObjectId) -> bool);
        ctx.others = world.elsewhere.and_then(|e| e.others.clone());
        ctx.stands = world.elsewhere.and_then(|e| e.stands.clone());
        // Also for whoever writes down what happened: what a script asked for says when it has to run again.
        ctx.note_runs = world.elsewhere.is_some_and(|e| e.tells) || world.touches;
        ctx.steps_before = world.steps_before;
        ctx.guard = Some(Arc::clone(world.guard));
        ctx.validate = Some(Arc::clone(world.check));
        ctx.acts = world.acts;
        ctx.cells = world.acts.and_then(|a| a.cells.clone()).map(|c| Arc::new(move |o| c.cell(o)) as run::CellOf);
        ctx.per_player = world.per_player.map(|v| Arc::new(View(v.clone())) as Arc<dyn pe_logic::feed::PerPlayer>);
        ctx.members = Some(Arc::new(world.members.clone()));
        ctx.physics = Some(physics_fields());
        // The world's rows, in the order they apply in, field names resolved (pe-logic `cycle_pins_of`).
        if !self.pins.as_ref().is_some_and(|(t, _)| Arc::ptr_eq(t, world.pins)) {
            self.pins = Some((Arc::clone(world.pins), run::cycle_pins_of(world.pins, &registry)));
        }
        let pins = self.pins.take().expect("set just above");
        ctx.pins = &pins.1;
        let r = self.logic.run_stage(store, &mut ctx);
        drop(ctx);
        self.pins = Some(pins);
        let looks = pe_seams::LookCheck {
            compared: r.looks_compared,
            missed: u64::from(r.looks_missed),
            near_compared: r.near_compared,
            near_missed: u64::from(r.near_missed),
        };
        let mut out = StageOutcome { missing, fp_resets: r.fp_resets, looks, ..StageOutcome::default() };
        out.report.wants = r.wants;
        out.ran = crate::logic::Ran {
            runs: r.runs,
            onward: r.onward,
            lacks: r.lacks,
            refused: r.afar_refused,
            differs: r.afar_differs,
            room: r.room,
        };
        self.faults.retain(|a, _| world.faulted.contains(a));
        for f in &r.faults {
            let at = (f.fault.of_all())
                .unwrap_or_else(|| format!("system {} faulted at frame {}: {:?}", f.system, f.frame.0, f.fault));
            self.faults.insert(f.script.0, at);
            match f.fault.code() {
                Some(code) => out.report.faults.push((f.script.0, code)),
                None => out.host_faults += 1,
            }
        }
        for s in r.stops {
            self.stop_seen.insert(s.script.0, (s.object, s.step, format!("{:?}", s.fault)));
        }
        if sdk_stage == SdkStage::PostPhysics {
            self.look_at_stops(store);
        }
        // Said once for a version: a new one starts again.
        let module = |a: &AssetId| scripts.iter().find(|s| s.asset == *a).map(|s| s.module);
        self.no_room.retain(|a, (m, _)| module(a).is_none_or(|now| now == *m));
        for (key, why) in &r.no_room {
            if let Some(m) = module(&key.0) {
                self.no_room.entry(key.0).or_insert_with(|| (m, why.to_string()));
            }
        }
        out.report.created = r.created;
        out.report.removed = r.removed;
        out.report.orphaned = r.orphaned;
        out.report.written = r.written;
        out.report.copied = r.copied;
        out.report.launched = r.launched;
        out.report.placed = r.placed;
        out.report.open = r.open.into_iter().collect();
        out.report.open_by = r.open_by;
        out.report.scripts = (r.touches.into_iter())
            .map(|t| ScriptTouch { script: t.script.0, reads_other: t.reads_other, touched: t.touched, reads: t.reads })
            .collect();
        for e in r.events {
            let name = self.event_name(e.script, &e.system, e.index);
            debug_assert!(name.is_some(), "an event names a system and an index its script declares");
            out.events.push(ScriptEvent {
                asset: e.script.0,
                system: e.system,
                name: name.unwrap_or_default(),
                object: e.object,
                bytes: e.bytes,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_logic::manifest::{Component, Use};
    use pe_world::script::{Author, Kind};
    use pe_world::shader::{Input, Inputs, Shader, What};

    /// A script names a player's shader as it does a script, by its asset, and finds its inputs' component at each version.
    /// One that is only a script without a running version has none.
    #[test]
    fn a_shader_s_inputs_are_found_by_its_asset() {
        let (water, idle) = ([7; 32], [8; 32]);
        let mut w = pe_world::World::new(1, pe_world::BlobStore::default());
        let commit = |w: &mut pe_world::World, text: &str| {
            let what = What::F32 { default: vec![0.4], color: false, range: None };
            let list = vec![Input { name: "speed".into(), what, about: String::new() }];
            let s = Shader { helpers: 1, inputs: Inputs::new("Water", "", list).unwrap(), text: text.into() };
            let source = w.blobs().put(&s.pack());
            let desc = s.component(&water, &Hash(source.hash));
            w.add_idle_script(water, source, Kind::Shader, std::slice::from_ref(&desc), &[], None, Author::LOGIC)
                .unwrap();
            desc.id()
        };
        let first = commit(&mut w, "1");
        let source = w.blobs().put(b"a script");
        let v = Hash(source.hash);
        let own = ComponentDesc::new(script_component_id(&v, "Water", vec![]).unwrap(), "Water", vec![]).unwrap();
        let own = [pe_world::script::tag_desc(&v), own];
        w.add_idle_script(idle, source, Kind::Shared, &own, &[], None, Author::LOGIC).unwrap();

        let component = |name: &str| Component { name: name.into(), size: 4, align: 4, fields: vec![] };
        let named = |alias: &str, asset| Use { alias: alias.into(), asset };
        let manifest = Manifest {
            abi: 1,
            sdk: 4,
            batch_addr: 0,
            batch_cap: 0,
            uses: vec![named("pond", water), named("old", idle), named("gone", [9; 32])],
            components: ["pond.Water", "pond.Lava", "old.Water", "gone.Water", "Water"].map(component).into(),
            systems: vec![],
            modes: vec![],
            bytes: Arc::from([]),
        };
        let found = |w: &pe_world::World| {
            let found = others(&manifest, Some(Modules::new(w.modules(), w.idle_scripts())), w.store().registry());
            found.into_iter().map(|o| (o.name, o.id, o.tag)).collect::<Vec<_>>()
        };
        assert_eq!(found(&w), [("pond.Water".to_string(), first, None)]);
        assert!(others(&manifest, None, w.store().registry()).is_empty());
        let mut later = pe_world::World::new(1, pe_world::BlobStore::default());
        let second = commit(&mut later, "2");
        assert_ne!(second, first);
        assert_eq!(found(&later), [("pond.Water".to_string(), second, None)]);
    }
}
