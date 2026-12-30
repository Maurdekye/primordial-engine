//! The logic stages (logic.md 6.2, 9.2a and 10.1): pe-seams' `Stage::LogicPrePhysics` and `Stage::LogicPostPhysics`,
//! run through a [`ScriptRunner`] the replica is given (@coordinator-opus, with @fable-reviewer's
//! conditions). So pe-replica needs no pe-logic to step a world without scripts. The `logic` feature
//! adds pe-logic's runner (@coordinator-opus); the step is the same code with or without it, and only the
//! runner differs.
//!
//! - **The contract:** a run is a pure function of the module bytes, the state it is given and the fuel: no clock, no
//!   host randomness, nothing kept from one frame to the next. A stage at `LogicPrePhysics` starts its frame, so a
//!   replay of a frame from a restored state runs as the first run did.
//! - **Identity:** a runner reports [`ScriptRunner::identity`], the canonical bytes of S2's `RunnerIdentity`: the
//!   runtime and its version, every setting that can change a result, and the runner's own build. The hello compares
//!   them, and every fault bundle records them, so that an offline replay refuses another runner.
//! - **No runner:** a replica without one refuses, locally, to step a world with module rows, or a frame with a code
//!   commit. It never steps such a world as having no scripts ([`crate::ReplicaImpl`] counts one fault per stop).
//! - **Which scripts run** ([`crate::world::WorldModel::logic_stage`]): every row of the world's modules table whose
//!   `activate_at` is at or before the frame, in asset order, with the row's module hash (`author_module`), its version
//!   hash V and its component ids, the tag among them. A script runs only where the runner holds that module and it
//!   binds under the row's ids (logic.md 6.2, 3). Otherwise it does not run on this machine, and the stage reports it
//!   as missing: a build fault on this machine.
//! - **Events** become S5 effects ([`event_kind`]): their keys are stable across replays, so the view plays each once.
//! - **Every runner** the repo builds passes [`conformance`] (@fable-reviewer): the test fake, and
//!   pe-logic's (`LogicRunner`, the `logic` feature).

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use pe_core::{Frame, Hash, LineId, ObjectId};
use pe_seams::Stage;
use pe_sim::{ComponentId, SimStore};
use pe_world::LogicReport;
use pe_world::script::{AssetId, IdleScript, Kind, ModuleRow};

#[cfg(feature = "logic")]
mod runner;
#[cfg(feature = "logic")]
pub use runner::{Asked, Described, LogicRunner, ModuleInbox, Other, local_host, others, physics_fields};

/// One script a logic stage runs: its row of the world's modules table (world-model.md 5.4 and 7.9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptRow {
    /// The script's stable asset id: scripts run in its order, and faults are keyed by it.
    pub asset: AssetId,
    /// The module to run: the row's `author_module`, the hash of the metered bytes (logic.md 6.2).
    pub module: Hash,
    /// The version hash V, which the component ids derive from (world-model.md 3.2).
    pub version: Hash,
    /// The version's component ids, ascending, its tag among them.
    pub components: Vec<ComponentId>,
    /// The domain's step at which the asset first ran (world-model.md 6.6's `born`): its age in the order within a frame
    /// (logic.md 3.5).
    pub born: Frame,
    /// The domain's step at which this version first ran (`ModuleRow::changed`): how new it is, if one script has to be
    /// stopped for all of them (logic.md 4.5).
    pub activated: Frame,
    /// A guest committed it (world-model.md 7.8a), so it is stopped before anyone else's.
    pub guest: bool,
}

/// A runner's reason for a script whose module it doesn't hold ([`ScriptRunner::why_missing`]): on this machine, the
/// build service's case (pe-app's attester says why it isn't built).
pub const MODULE_NOT_HELD: &str = "its module isn't held on this machine";

/// The world's checks for an engine row a script wrote (`World::script_row_checker`): an `Err` faults the call.
pub type RowCheck = pe_world::script::StageCheck;

/// What the world gives a logic stage besides the store: pe-world's hooks (`World::logic_stage`).
pub struct StageWorld<'a> {
    pub frame: Frame,
    /// The world's line, which seeds the scripts' random streams.
    pub line: LineId,
    pub rate_hz: u32,
    /// The steps of the domain's earlier sessions (`World::steps_before`).
    pub steps_before: u64,
    /// True for an object a script may not destroy now: a held one.
    pub guard: &'a pe_world::script::StageGuard,
    /// The assets the world's state marks faulted (logic.md 3.6): they do not run.
    pub faulted: &'a BTreeSet<AssetId>,
    pub check: &'a RowCheck,
    /// The world's side of the physical commands (pe-world `StageActs`; world-model.md 7.9). None: a script that gives
    /// one faults.
    pub acts: Option<&'a pe_world::acts::StageActs>,
    /// The world's per-player tables at the stage's start (logic.md 7.4); `None` when no field is per-player.
    pub per_player: Option<&'a pe_world::per_player::PerPlayerView>,
    /// The world's pinned cycle breaks (logic.md 3.5; pe-world `cycle_pins`), in key order. Shared, so the runner
    /// rebuilds its own list only when the table changed (`World::cycle_pins_shared`).
    pub pins: &'a std::sync::Arc<pe_world::cycle_pins::Pins>,
    /// Where a script finds the other scripts whose components it names (logic.md 7.5). None: one that names any doesn't
    /// bind.
    pub modules: Option<Modules<'a>>,
    /// The member list this step (`World::member_list`; logic.md 7.5).
    pub members: &'a pe_world::MemberList,
    /// Whether the outcome names what each script touched and read ([`crate::world::WorldModel::report_touches`]).
    pub touches: bool,
    /// In a part of a world whose players tell each other what their scripts did: what others said. The outcome then has what
    /// ran here ([`StageOutcome::runs`]).
    pub elsewhere: Option<&'a Elsewhere>,
}

/// What others say of runs that this machine may not be able to do ([`crate::replica::ReplicaImpl::tell_others`]; logic.md 3.6b).
pub struct Elsewhere {
    pub runs: pe_world::ran::Afar,
    /// Whether somebody tells this machine every run on an object that it can't do itself.
    pub spoken_for: SpokenFor,
    /// What is here only as it was.
    pub others: Option<std::sync::Arc<dyn pe_world::stage_part::Others>>,
    /// For what time stands still in this step: no script runs there.
    pub stands: Option<std::sync::Arc<pe_world::still::Standing>>,
    /// Whether what runs here is to be told. Not in a world that is stepped by itself: that only knows what stands.
    pub tells: bool,
}

impl std::fmt::Debug for Elsewhere {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Elsewhere").field("runs", &self.runs).finish_non_exhaustive()
    }
}

/// [`Elsewhere::spoken_for`].
pub type SpokenFor = Box<dyn Fn(ObjectId) -> bool + Send + Sync>;

/// What scripts ran in a stage, for others ([`pe_world::ran`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ran {
    /// What each run did that asked for more than its own rows, or did something to more than those. None of what is a guess.
    pub runs: BTreeMap<pe_world::ran::RunOf, pe_world::ran::Outcome>,
    /// What came here of calls that a run elsewhere made, by where each is in its run.
    pub onward: BTreeMap<(pe_world::ran::RunOf, pe_world::ran::Way), Vec<pe_world::ran::Called>>,
    /// On which object a run asked for what that isn't here, also where somebody said what it did.
    pub lacks: BTreeSet<(ObjectId, ObjectId)>,
    /// How much of what others said did something it may not.
    pub refused: u32,
    /// How much of it differs from the same run here, which counts.
    pub differs: u32,
    /// How much more a run may have cost without anything going otherwise in its cell, if the limits go by cell.
    pub room: Option<u64>,
}

/// What of a world has components that a script may name by their owner (logic.md 7.5): the modules table, local rows too,
/// and the players' shaders, whose inputs are such a component. A script that is idle has none to give.
#[derive(Clone, Copy)]
pub struct Modules<'a> {
    modules: &'a BTreeMap<AssetId, ModuleRow>,
    idle: &'a BTreeMap<AssetId, IdleScript>,
}

impl<'a> Modules<'a> {
    /// `modules` and `idle`: the world's `modules()` and `idle_scripts()`.
    pub fn new(modules: &'a BTreeMap<AssetId, ModuleRow>, idle: &'a BTreeMap<AssetId, IdleScript>) -> Modules<'a> {
        Modules { modules, idle }
    }

    /// The components of `asset`'s version now.
    pub fn components(&self, asset: &AssetId) -> Option<&'a [ComponentId]> {
        let shader = || self.idle.get(asset).filter(|i| i.kind == Kind::Shader).map(|i| &i.components[..]);
        self.modules.get(asset).map(|m| &m.components[..]).or_else(shader)
    }
}

/// An event a script emitted (logic.md 3.2), for the frame's effects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptEvent {
    pub asset: AssetId,
    pub system: String,
    /// The event type's name, as the system's `emits` list declares it.
    pub name: String,
    /// The object whose row emitted it.
    pub object: ObjectId,
    pub bytes: Vec<u8>,
}

/// What one logic stage did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StageOutcome {
    /// What `World::after_logic` records. Its faults are world state: a host-stack fault is not among them.
    pub report: LogicReport,
    /// In the order the scripts emitted them.
    pub events: Vec<ScriptEvent>,
    /// Host-stack faults: this machine's, not world state (logic.md 3.6).
    pub host_faults: u32,
    /// Times the floating-point environment had changed at a guest entry and was restored (N11). Local.
    pub fp_resets: u32,
    /// The objects compared with what the links remember, and the links that had left one out ([`pe_seams::LookCheck`]).
    pub looks: pe_seams::LookCheck,
    /// Scripts that did not run: the runner holds no module with the row's hash, or it would not bind under the row's
    /// ids. A build fault on this machine (logic.md 6.2, 3).
    pub missing: Vec<AssetId>,
    /// With [`StageWorld::elsewhere`].
    pub ran: Ran,
}

/// A script runner, injected into the replica (module doc).
pub trait ScriptRunner: Send {
    /// The canonical bytes of S2's `RunnerIdentity`: two runners with equal bytes run every module alike.
    fn identity(&self) -> Bytes;
    /// Whether it holds the module with this hash (its metered bytes' hash), ready to run.
    fn holds(&self, module: &Hash) -> bool;
    /// The metered bytes of a module it holds, for a fault bundle.
    fn module(&self, module: &Hash) -> Option<Bytes>;
    /// The same of all that it holds, by their hash. The default has none.
    fn modules(&self) -> Vec<(Hash, Bytes)> {
        Vec::new()
    }
    /// Runs one logic stage of `world.frame` over `store`: each of `scripts`, in their order, whose module it holds and
    /// binds, unless the world marks it faulted. `stage` is `LogicPrePhysics` or `LogicPostPhysics`; the first starts
    /// the frame.
    fn run_stage(
        &mut self,
        stage: Stage,
        scripts: &[ScriptRow],
        store: &mut SimStore,
        world: &StageWorld<'_>,
    ) -> StageOutcome;
    /// Why it didn't run `asset` at its last stage, in a sentence (no module with the row's hash, or the bind's
    /// refusal), if it reported it [`StageOutcome::missing`] there: this machine's, never world state, for pe-app's
    /// console and pe-api's `scripts_not_running` (F5: the M1 lamp's bind refusal was dropped, so nothing said why it
    /// never ran). The default gives no reason.
    fn why_missing(&self, _asset: &AssetId) -> Option<String> {
        None
    }
    /// Each script's last fault on this runner, in a sentence (the system, the frame, the fault), where the world keeps
    /// only its frame and code (logic.md 3.6). The default has none.
    fn faults(&self) -> std::collections::BTreeMap<AssetId, String> {
        std::collections::BTreeMap::new()
    }
    /// Where scripts are stopped on single objects ([`pe_seams::replica::ScriptNotes::stopped_on`]). The default has none.
    fn stopped_on(&self) -> std::collections::BTreeMap<AssetId, (usize, String)> {
        std::collections::BTreeMap::new()
    }
    /// Each script refused a create or a copy for want of room ([`pe_seams::replica::ScriptNotes::no_room`]). The default
    /// has none.
    fn no_room(&self) -> std::collections::BTreeMap<AssetId, String> {
        std::collections::BTreeMap::new()
    }
    /// The scripts it runs that can ask for something of what their objects name: each one's tag and its own components. The
    /// default has none.
    fn asking(&self) -> Vec<(ComponentId, Vec<ComponentId>)> {
        Vec::new()
    }
    /// What its order was computed from, for the commit's preview (logic.md 3.5). Empty by default.
    fn order_inputs(&self) -> std::sync::Arc<pe_seams::replica::OrderInputs> {
        std::sync::Arc::default()
    }
    /// The reads on cycles in its last order, and the world's pins (logic.md 3.5): this machine's, for pe-app's
    /// `cycles`. The default has none.
    fn cycle_notes(&self) -> Vec<pe_seams::replica::CycleNote> {
        Vec::new()
    }
    /// Blocks until it holds `module`, for a replica about to step into a frame whose version it lacks: the merge's
    /// off-loop copies (divergence.md row 4b), on the merge's own thread, never the simulation's. Ends with
    /// [`Waited::Failed`] when the build service reports this machine can't give it, and [`Waited::Cancelled`] once
    /// `cancel` is set. The default doesn't wait: it holds the module or fails at once.
    fn wait_loaded(&mut self, module: &Hash, cancel: &std::sync::atomic::AtomicBool) -> Result<(), Waited> {
        let _ = cancel;
        if self.holds(module) { Ok(()) } else { Err(Waited::Failed(MODULE_NOT_HELD.to_string())) }
    }
    /// (M2 F6 E) Whether this machine's build of `module` failed for good (the build service reported it): the replica
    /// takes the module as one that won't come, as a lost change. The default never fails.
    fn build_failed(&self, module: &Hash) -> bool {
        let _ = module;
        false
    }
    /// (M2 F6 E, @engine-architect's ruling on F5 row 1, part 2) Whether this machine's build of `module` is under
    /// way (the build service started it and it hasn't loaded or failed): the replica never counts such a module as
    /// one that won't come, however long it takes (a slow build lags, never splits). The default builds nothing.
    fn building(&self, module: &Hash) -> bool {
        let _ = module;
        false
    }
    /// Asks this machine's build service for the module of `row`, a shared script's in the world of an off-loop copy, whose
    /// sources are in `blobs`: said before the copy waits for it ([`ScriptRunner::wait_loaded`]). The running world may not
    /// have the script yet, and the build service goes by that one alone. The default has no build service to ask.
    fn ask_for(&self, _asset: AssetId, _row: &ModuleRow, _blobs: &pe_world::BlobStore) {}
    /// How long [`ScriptRunner::wait_loaded`] has waited in all: this machine's, for a progress line. The default never
    /// waits.
    fn waited(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
    /// A runner over the same modules for an off-loop copy (a late entry's re-run, v0.1.3 P4b): every module this one
    /// holds, and every one it gets later, with none of its per-frame state. `None`, the default, when it can't: the
    /// copy then has no runner, and in a world with scripts its job fails.
    fn fork_runner(&self) -> Option<Box<dyn ScriptRunner>> {
        None
    }
    /// The native stack a thread that steps a copy with this runner needs, if more than a thread's default. The
    /// default asks for none.
    fn stack_size(&self) -> Option<usize> {
        None
    }
}

/// Why [`ScriptRunner::wait_loaded`] stopped without the module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Waited {
    /// The caller's cancel flag was set.
    Cancelled,
    /// This machine can't give the module: why (a failed build, a module that didn't match). An error of this
    /// machine's, never a verdict on the world.
    Failed(String),
}

/// S5's number for a script event's kind (`EffectKind::Script`): the first 8 bytes, little-endian, of
/// `Hash::of("pe.script.event", asset ‖ name)`, so the same for every system of the script that emits it, and stable
/// while the event keeps its name (@coordinator-opus).
pub fn event_kind(asset: &AssetId, name: &str) -> u64 {
    let mut b = asset.to_vec();
    b.extend_from_slice(name.as_bytes());
    let h = Hash::of("pe.script.event", &b);
    u64::from_le_bytes(h.0[..8].try_into().expect("a hash has 32 bytes"))
}

/// This machine's script counts, kept by the replica's live steps: never world state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScriptCounts {
    /// Host-stack faults (logic.md 3.6).
    pub host_faults: u64,
    /// Script runs skipped because the module was missing or would not bind: one per script and stage.
    pub missing: u64,
    /// Replays because a module arrived after live frames ran without it ([`crate::ReplicaImpl`]'s vote holds): this
    /// machine's own lateness, never a fault or a divergence.
    pub module_replays: u64,
    /// The frames those replays stepped again.
    pub module_replay_frames: u64,
    /// The objects compared with what the links remember, and the links that had left one out ([`pe_seams::LookCheck`]).
    pub looks: pe_seams::LookCheck,
}

/// How long a machine waits for the modules it lacks (divergence.md 4.2's `T_module`): pe-seams' [`pe_seams::module_wait`],
/// shared with pe-diverge's rung 2, which can't depend on this crate.
pub use pe_seams::module_wait;

/// A fixture for [`conformance`]: a store and the rows to run over it, frame after frame from the store's frame.
pub struct Fixture {
    pub store: SimStore,
    pub scripts: Vec<ScriptRow>,
    pub line: LineId,
    pub rate_hz: u32,
    /// How many frames to run, both stages each. The replay check starts halfway.
    pub frames: u64,
}

/// What two runs must agree on: everything a stage reports except this machine's own counts.
fn agreed(o: &StageOutcome) -> (LogicReport, Vec<ScriptEvent>, Vec<AssetId>) {
    (o.report.clone(), o.events.clone(), o.missing.clone())
}

fn run_fixture_stage(
    r: &mut dyn ScriptRunner,
    stage: Stage,
    fx: &Fixture,
    store: &mut SimStore,
    faulted: &BTreeSet<AssetId>,
) -> StageOutcome {
    let guard: pe_world::script::StageGuard = std::sync::Arc::new(|_| false);
    let check: RowCheck = std::sync::Arc::new(|_, _, _| Ok(()));
    let frame = store.frame();
    let no_pins = std::sync::Arc::<pe_world::cycle_pins::Pins>::default();
    let world = StageWorld {
        frame,
        line: fx.line,
        rate_hz: fx.rate_hz,
        steps_before: 0,
        guard: &guard,
        faulted,
        check: &check,
        acts: None,
        per_player: None,
        pins: &no_pins,
        modules: None,
        members: &Default::default(),
        touches: true,
        elsewhere: None,
    };
    r.run_stage(stage, &fx.scripts, store, &world)
}

/// The conformance check every runner the repo builds passes (Q1's testing condition, @fable-reviewer).
/// Over `fx`'s frames:
/// 1. two runners from `make` have equal identities, not empty, and at every stage they report the same and leave
///    the same store;
/// 2. the first runner, having run every frame, replays the second half from the store saved there exactly as it ran
///    it the first time: nothing it keeps from one frame to the next changes a result.
///
/// A fault puts its script among the faulted for the frames after, as the world records it. Host-stack faults and
/// floating-point resets are this machine's own and are not compared. Returns the first difference.
pub fn conformance(make: &dyn Fn() -> Box<dyn ScriptRunner>, fx: &Fixture) -> Result<(), String> {
    let (mut a, mut b) = (make(), make());
    let id = a.identity();
    if id.is_empty() || id != b.identity() {
        return Err("two runners' identities differ, or one is empty".into());
    }
    let image = |s: &SimStore| s.snapshot().to_bytes();
    let (first, end) = (fx.store.frame().0, fx.store.frame().0 + fx.frames);
    let half = first + fx.frames / 2;
    let (mut sa, mut sb) = (fx.store.clone(), fx.store.clone());
    let mut faulted = BTreeSet::new();
    let mut saved = None;
    let mut first_run = Vec::new();
    for f in first..end {
        if f == half {
            saved = Some((sa.clone(), faulted.clone()));
        }
        sa.set_frame(Frame(f));
        sb.set_frame(Frame(f));
        for stage in [Stage::LogicPrePhysics, Stage::LogicPostPhysics] {
            let oa = run_fixture_stage(&mut *a, stage, fx, &mut sa, &faulted);
            let ob = run_fixture_stage(&mut *b, stage, fx, &mut sb, &faulted);
            if agreed(&oa) != agreed(&ob) || image(&sa) != image(&sb) {
                return Err(format!("frame {f}, {stage:?}: two runners differ"));
            }
            if f >= half {
                first_run.push((agreed(&oa), image(&sa)));
            }
            faulted.extend(oa.report.faults.iter().map(|(asset, _)| *asset));
        }
    }
    let Some((mut s, mut faulted)) = saved else { return Ok(()) };
    let mut first_run = first_run.into_iter();
    for f in half..end {
        s.set_frame(Frame(f));
        for stage in [Stage::LogicPrePhysics, Stage::LogicPostPhysics] {
            let o = run_fixture_stage(&mut *a, stage, fx, &mut s, &faulted);
            if Some((agreed(&o), image(&s))) != first_run.next() {
                return Err(format!("frame {f}, {stage:?}: the replay from frame {half} differs from the first run"));
            }
            faulted.extend(o.report.faults.iter().map(|(asset, _)| *asset));
        }
    }
    Ok(())
}
