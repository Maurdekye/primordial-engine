//! Local scripts: local draw (docs/spec/logic.md 7.5). A script that is local ([`super::is_local`]) runs on each
//! player's own machine, for that player, and writes only that player's own values of per-player fields.
//!
//! [`LocalLogic`] runs them in passes: its per-frame systems once per display frame ([`Pass::Frame`]), its step
//! systems once per new step ([`Pass::Step`]). A pass runs over a copy of the newest state handed to it, in which each
//! per-player field holds the player's own value, so the batch path is the shared one ([`super::call_system`]). What a
//! system changed in a per-player field becomes that player's value when the pass ends; a change anywhere else is
//! dropped. Nothing here is world state: no order, report, fault or value of it reaches a shared stage.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use pe_core::{Frame, MemberKey, ObjectId, Pos};
use pe_sim::{ComponentDesc, ComponentId, FieldDesc, Registry, SimStore};

use super::{
    BindError, Checks, Cmd, EngineComponent, FrameOrder, Gather, Loaded, Purse, RowCheck, RunSettings, ScriptKey,
    StageReport, Work, away::Away, call_system, near::Near, nodes_of, work,
};
use pe_world::MemberList;

use crate::feed::{Mode, PerPlayer};
use crate::manifest::{Context, Manifest};
use crate::pose;
use crate::runtime::{Fault, Script};

/// The longest a pass's elapsed time can be, in ns: a stall doesn't make one huge step.
pub const ELAPSED_CAP: i64 = 250_000_000;

/// What a local script's host functions answer from, for one call.
pub(super) struct Call {
    pub(super) me: MemberKey,
    pub(super) elapsed: f32,
    /// The state as handed over, with the shared values, for `get_published`.
    pub(super) shared: SimStore,
    pub(super) per_player: Option<Arc<dyn PerPlayer>>,
}

/// What a placement is relative to (logic.md 7.5).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Space {
    /// Where the frame would draw the object anyway.
    Own,
    /// A place in the world.
    World(Pos),
    /// Where the frame draws another object.
    Of(ObjectId, Takes),
}

/// What a placement takes from the object it follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    Position,
    Pose,
    PoseAndScale,
}

/// Where a display frame draws an object.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub space: Space,
    pub offset: [f32; 3],
    /// A unit quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// A factor on the object's own scale, 0 or more.
    pub scale: [f32; 3],
}

impl Placed {
    /// From a `Command::Draw`'s payload after its row index.
    pub(super) fn from_payload(p: &[u8]) -> Result<Placed, &'static str> {
        use pe_sdk::layout::draw_space as s;
        let word = |at: usize| u32::from_le_bytes(p[at..at + 4].try_into().expect("four bytes"));
        let float = |at: usize| f32::from_bits(word(at));
        let of = super::object_of(p[4..20].try_into().expect("16 bytes"));
        let at = pe_world::acts::pos_from_row(&p[20..68]).ok_or("the position is out of range")?;
        let space = match word(0) {
            s::OWN => Space::Own,
            s::WORLD => Space::World(at),
            s::OF_POSITION => Space::Of(of, Takes::Position),
            s::OF_POSE => Space::Of(of, Takes::Pose),
            s::OF_SCALED => Space::Of(of, Takes::PoseAndScale),
            _ => return Err("unknown space"),
        };
        let offset: [f32; 3] = std::array::from_fn(|k| float(68 + 4 * k));
        let q: [f32; 4] = std::array::from_fn(|k| float(80 + 4 * k));
        let scale: [f32; 3] = std::array::from_fn(|k| float(96 + 4 * k));
        if !offset.iter().chain(&scale).all(|v| v.is_finite()) || scale.iter().any(|&v| v < 0.0) {
            return Err("the offset or scale is not finite, or the scale is negative");
        }
        let len = q.iter().map(|v| f64::from(*v) * f64::from(*v)).sum::<f64>().sqrt();
        if !(len.is_finite() && len > 1e-6) {
            return Err("the rotation is no quaternion");
        }
        Ok(Placed { space, offset, rotation: q.map(|v| (f64::from(v) / len) as f32), scale })
    }
}

/// One field of one component on one object.
pub type FieldAt = (ObjectId, ComponentId, u16);

/// The player's own values, kept by the caller for the session.
pub trait OwnValues {
    fn get(&self, at: FieldAt) -> Option<Vec<u8>>;
    fn set(&mut self, at: FieldAt, value: &[u8]);
}

/// Which systems a pass runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pass {
    /// The per-frame systems: before a display frame is drawn, or once per new step with no display.
    Frame,
    /// The step systems, once per new step.
    Step,
}

/// What a pass runs over.
pub struct PassCtx<'a> {
    pub me: MemberKey,
    pub rate_hz: u32,
    /// The steps of the domain's earlier sessions, as a shared stage's.
    pub steps_before: u64,
    /// The moment it runs for, in host nanoseconds: the frame's display time, or the step's own time.
    pub at_ns: i64,
    /// The per-player tables of the same state; `None` when no field is per-player anywhere.
    pub per_player: Option<Arc<dyn PerPlayer>>,
    /// The members in the same state, in key order.
    pub members: Vec<MemberKey>,
    /// The world's checks for an engine row (as a shared stage's). Without it no engine field is written.
    pub validate: Option<RowCheck<'a>>,
}

/// What a pass did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PassReport {
    /// The own values it set, each once.
    pub written: BTreeSet<FieldAt>,
    /// Writes it dropped, the first time each script tries one: its system, and why.
    pub dropped: Vec<(ScriptKey, String, String)>,
    /// Scripts that stopped in this pass, with the system (none for [`Fault::StepFuel`]) and the fault. They don't run
    /// again here until they are bound again.
    pub faults: Vec<(ScriptKey, String, Fault)>,
    /// Where the frame draws objects, each with the script that placed it: the last in the pass's order.
    pub placed: BTreeMap<ObjectId, (ScriptKey, Placed)>,
    pub fuel: u64,
}

/// This machine's local scripts.
pub struct LocalLogic {
    scripts: Vec<Loaded>,
    settings: RunSettings,
    /// Each pass's systems, in order, as (script index, plan index); computed again when a script changes.
    order: Option<BTreeMap<Pass, Vec<(usize, usize)>>>,
    /// The moment each system last ran for, and the members then.
    last: BTreeMap<(ScriptKey, usize), (i64, Vec<MemberKey>)>,
    stopped: BTreeMap<ScriptKey, Fault>,
    /// Dropped writes already reported: (script, component, field).
    noted: BTreeSet<(ScriptKey, ComponentId, u16)>,
    /// As a shared script's ([`super::Logic`]).
    near: Arc<Mutex<Near>>,
    away: Away,
}

/// What all local scripts may use in one pass before a display frame: a part of a step's, since a frame comes at least
/// as often and also has to draw. In a step's pass they may use the step's.
const FRAME_PART: u64 = 4;

impl LocalLogic {
    pub fn new(settings: RunSettings) -> LocalLogic {
        LocalLogic {
            scripts: Vec::new(),
            settings,
            order: None,
            last: BTreeMap::new(),
            stopped: BTreeMap::new(),
            noted: BTreeSet::new(),
            near: Arc::default(),
            away: Away::default(),
        }
    }

    /// Binds a local script as [`Loaded::bind`] binds a shared one, replacing one with the same key. Refused if the
    /// script isn't local, or does what no local script may.
    #[allow(clippy::too_many_arguments)]
    pub fn bind(
        &mut self,
        key: ScriptKey,
        script: Script,
        manifest: Manifest,
        own_ids: &[ComponentId],
        tag: ComponentId,
        engine: &[EngineComponent<'_>],
        registry: &Registry,
    ) -> Result<(), BindError> {
        if !super::is_local(&script, &manifest) {
            return Err(BindError("not a local script: it is shared, and runs on every machine".into()));
        }
        if let Some(message) = super::not_for_local(&manifest) {
            return Err(BindError(message));
        }
        let l = Loaded::bind_as(true, key, script, manifest, own_ids, tag, engine, registry)?;
        self.remove(key);
        let i = self.scripts.partition_point(|s| s.key < key);
        self.scripts.insert(i, l);
        Ok(())
    }

    /// The frame the script's version activated ([`Loaded::set_activated`]).
    pub fn set_activated(&mut self, key: ScriptKey, activated: Frame, guest: bool) {
        if let Some(l) = self.scripts.iter_mut().find(|l| l.key == key) {
            l.set_activated(activated, guest);
        }
    }

    pub fn remove(&mut self, key: ScriptKey) {
        self.scripts.retain(|s| s.key != key);
        self.last.retain(|(k, _), _| *k != key);
        self.stopped.remove(&key);
        self.noted.retain(|(k, _, _)| *k != key);
        self.order = None;
    }

    pub fn is_empty(&self) -> bool {
        self.scripts.is_empty()
    }

    /// The scripts that stopped here, with their faults.
    pub fn stopped(&self) -> &BTreeMap<ScriptKey, Fault> {
        &self.stopped
    }

    /// Runs one pass over `state`, the newest state handed over, and puts what it wrote into `own`. The thread must
    /// have [`crate::Settings::thread_stack`] of native stack. Never called for a step a replay steps again.
    pub fn run(&mut self, pass: Pass, state: &SimStore, ctx: &PassCtx<'_>, own: &mut dyn OwnValues) -> PassReport {
        let mut report = PassReport::default();
        let calls = self.calls(pass);
        if calls.is_empty() {
            return report;
        }
        for s in &mut self.scripts {
            s.begin();
        }
        // All of them share one budget, as a step's shared scripts do (4.5). This machine alone decides who stops here.
        let part = if pass == Pass::Frame { FRAME_PART } else { 1 };
        let settings = RunSettings {
            fuel_per_step: self.settings.fuel_per_step / part,
            fuel_per_call: self.settings.fuel_per_call / part,
            ..self.settings
        };
        let mut work = Work::at_start(settings.fuel_per_step, 0, None);
        self.near.lock().expect("a pass runs on one thread").frame();
        // What is off is so for every player alike, whatever this one's own value of a switch says. A pass changes none of it.
        self.away.frame();
        let out = self.away.follow(state);
        let mut view = Own::new(state, ctx, own, &self.scripts);
        // The pass's writes in order, each with its script: a script that faults loses its own.
        let mut writes: Vec<(ScriptKey, FieldAt, Vec<u8>)> = Vec::new();
        let mut placements: Vec<(ScriptKey, ObjectId, Placed)> = Vec::new();
        for (si, pi) in calls {
            let script = &mut self.scripts[si];
            let key = script.key;
            if work.over() || self.stopped.contains_key(&key) {
                continue;
            }
            // Whoever ran out before this one has been stopped: that doesn't end its call.
            while work.next_ran_out().is_some() {}
            // The area's rows are another call's: nothing is trusted from one call to the next.
            script.resident.clear();
            script.resident_ids.clear();
            let plan = script.plans[pi].clone();
            let mut stage = StageReport::default();
            let objects = plan.here.objects(state, &out, &mut stage.join_steps);
            let present = ctx.members.clone();
            let (elapsed, members) = match self.last.insert((key, pi), (ctx.at_ns, present.clone())) {
                Some((was, before)) => {
                    let elapsed = (ctx.at_ns - was).clamp(0, ELAPSED_CAP) as f32 * 1e-9;
                    (elapsed, MemberList::since(&before, present))
                }
                None => (1.0 / ctx.rate_hz.max(1) as f32, MemberList { present, ..MemberList::default() }),
            };
            let members = Arc::new(members);
            let call =
                Arc::new(Call { me: ctx.me, elapsed, shared: state.clone(), per_player: ctx.per_player.clone() });
            let checks = Checks {
                steps_before: ctx.steps_before,
                validate: None,
                guard: None,
                per_player: None,
                members: Some(&members),
                local: Some(&call),
                calls: None,
                part: None,
                room: None,
                late: false,
                near: &self.near,
                out: &out,
            };
            let engine = script.engine.clone();
            let wakes = [(key, work::wake(script.inst.initial_memory()))];
            let system = work::Call {
                script: key,
                tag: script.tag,
                join: plan.here.join.len(),
                batch: plan.rows,
                each: work::each(&plan),
                wakes: wakes.into(),
                objects: objects[..].into(),
            };
            work.begin(system, &view.store);
            let ran = if work.over() {
                Err(Fault::StepFuel { budget: settings.fuel_per_step })
            } else {
                let purse = Some(Purse { work: &mut work, paid: None });
                call_system(
                    script,
                    &plan,
                    &objects,
                    &view.store,
                    ctx.rate_hz,
                    settings,
                    checks,
                    &mut stage,
                    &mut Gather::default(),
                    purse,
                )
            };
            // Here a script that fails on one object stops as a whole.
            let ran = ran.and_then(|ran| match ran.failed.into_iter().next() {
                Some((failed, _)) => Err(failed.fault),
                None if work.over() => Err(Fault::StepFuel { budget: settings.fuel_per_step }),
                None => Ok((ran.rows, ran.given)),
            });
            report.fuel += stage.fuel;
            // Not this script's own: the one that has to go is found as in a step.
            let (key, system, ran) = match ran {
                Err(Fault::StepFuel { budget }) => {
                    let of = |k: &ScriptKey| self.scripts.iter().find(|l| l.key == *k).map(Loaded::stops_by);
                    let stops = work.heaviest_newcomer(0, of).filter(|_| report.faults.is_empty());
                    let Some(stops) = stops else { continue };
                    (stops, String::new(), Err(Fault::StepFuel { budget }))
                }
                ran => (key, plan.name.clone(), ran),
            };
            match ran {
                Ok((rows, given)) => {
                    for c in given.into_iter().flat_map(|g| g.cmds) {
                        if let Cmd::Draw { object, placed } = c {
                            placements.push((key, object, placed));
                        }
                    }
                    for (c, object, row) in rows {
                        let took = view.take(c, object, &row, engine.contains(&c), ctx.validate);
                        for (field, why) in took.dropped {
                            if self.noted.insert((key, c, field)) {
                                report.dropped.push((key, plan.name.clone(), why));
                            }
                        }
                        writes.extend(took.kept.into_iter().map(|(f, v)| (key, (object, c, f), v)));
                    }
                }
                Err(fault) => {
                    writes.retain(|(k, _, _)| *k != key);
                    placements.retain(|(k, _, _)| *k != key);
                    // What it wrote goes from the copy too, so a later script doesn't read it.
                    view = Own::new(state, ctx, own, &self.scripts);
                    for (_, at, v) in &writes {
                        view.put(*at, v);
                    }
                    report.faults.push((key, system, fault.clone()));
                    self.stopped.insert(key, fault);
                }
            }
        }
        report.placed = placements.into_iter().map(|(key, object, p)| (object, (key, p))).collect();
        for (_, at, v) in writes {
            own.set(at, &v);
            report.written.insert(at);
        }
        report
    }

    /// The pass's systems in order: every writer of a field before its readers, as in a step (3.5). No pins and no
    /// physics: those are the shared order's.
    fn calls(&mut self, pass: Pass) -> Vec<(usize, usize)> {
        if self.order.is_none() {
            let (frame, step) = (self.ordered(Context::Frame), self.ordered(Context::Step));
            self.order = Some(BTreeMap::from([(Pass::Frame, frame), (Pass::Step, step)]));
        }
        self.order.as_ref().and_then(|o| o.get(&pass)).cloned().unwrap_or_default()
    }

    fn ordered(&self, context: Context) -> Vec<(usize, usize)> {
        let (mut nodes, mut at, mut names) = (Vec::new(), Vec::new(), Vec::new());
        for s in &self.scripts {
            let all = nodes_of(s.key, s.born, &s.manifest, &s.components);
            for (pi, n) in all.into_iter().enumerate().filter(|(pi, _)| s.manifest.systems[*pi].context == context) {
                nodes.push(n);
                at.push((s.key, pi));
                names.push((s.key, s.plans[pi].name.as_str()));
            }
        }
        let o = FrameOrder::compute(nodes, &at, &names, &crate::order::Physics::default(), &[]);
        let index = |key: &ScriptKey| self.scripts.iter().position(|s| s.key == *key).expect("ordered from these");
        o.pre.iter().chain(&o.post).map(|(key, pi)| (index(key), *pi)).collect()
    }
}

/// What a changed row gave: the per-player fields kept, and the changes dropped, by field index with a reason.
#[derive(Default)]
struct Took {
    kept: Vec<(u16, Vec<u8>)>,
    dropped: Vec<(u16, String)>,
}

/// A copy of the state in which each per-player field a local script can see holds this player's own value.
struct Own {
    store: SimStore,
    per_player: Option<Arc<dyn PerPlayer>>,
}

fn bytes_at(f: &FieldDesc) -> std::ops::Range<usize> {
    f.offset as usize..(f.offset + f.kind.size() * f.count) as usize
}

impl Own {
    fn new(state: &SimStore, ctx: &PassCtx<'_>, own: &dyn OwnValues, scripts: &[Loaded]) -> Own {
        let mut view = Own { store: state.clone(), per_player: ctx.per_player.clone() };
        let Some(w) = ctx.per_player.as_deref() else { return view };
        let seen: BTreeSet<ComponentId> = scripts.iter().flat_map(|s| s.components.iter().copied()).collect();
        for c in seen.into_iter().filter(|&c| c != pose::ID && w.any(c)) {
            let Some(desc) = state.registry().get(c) else { continue };
            let n = field_count(desc);
            let mut rows = Vec::new();
            let mut table = state.rows(c);
            let of: Vec<(ObjectId, &[u8])> = match w.objects(c) {
                Some(ids) => ids.into_iter().filter_map(|o| Some((o, table.seek(o)?))).collect(),
                None => table.collect(),
            };
            for (o, base) in of {
                let fields = w.fields(o, c, n);
                if fields.is_empty() {
                    continue;
                }
                let mut row = base.to_vec();
                for per in fields {
                    let Some(f) = desc.fields().get(per.field as usize) else { continue };
                    let at = bytes_at(f);
                    // The player's own value; before they have one, their own published value; else the shared one.
                    let value = own.get((o, c, per.field)).or_else(|| {
                        let mine = w.feed(o, c, per.field).into_iter().find(|p| p.member == ctx.me)?;
                        Some(mine.value.to_vec())
                    });
                    if let Some(v) = value.filter(|v| v.len() == at.len()) {
                        row[at].copy_from_slice(&v);
                    }
                }
                if row != base {
                    rows.push((o, row));
                }
            }
            for (o, row) in rows {
                // Each value was checked in its row when it was set. One the row has since made illegal is left out.
                let _ = view.store.insert_raw(c, o, &row);
            }
        }
        view
    }

    fn put(&mut self, (object, c, field): FieldAt, value: &[u8]) {
        let Some(f) = self.store.registry().get(c).and_then(|d| d.fields().get(field as usize).cloned()) else {
            return;
        };
        let Some(mut row) = self.store.get_raw(c, object).map(<[u8]>::to_vec) else { return };
        row[bytes_at(&f)].copy_from_slice(value);
        let _ = self.store.insert_raw(c, object, &row);
    }

    /// Takes the row a system left: each changed per-player field that keeps the row legal goes into the copy and is
    /// kept; every other change is dropped, with the field's name in the reason.
    fn take(
        &mut self,
        c: ComponentId,
        object: ObjectId,
        new: &[u8],
        engine: bool,
        validate: Option<RowCheck<'_>>,
    ) -> Took {
        let mut out = Took::default();
        let desc = self.store.registry().get(c).expect("bound at bind").clone();
        let Some(mut row) = self.store.get_raw(c, object).map(<[u8]>::to_vec) else { return out };
        let mine: BTreeMap<u16, Mode> = (self.per_player.iter())
            .flat_map(|w| w.fields(object, c, field_count(&desc)))
            .map(|p| (p.field, p.mode))
            .collect();
        for (i, f) in desc.fields().iter().enumerate() {
            let (i, at) = (i as u16, bytes_at(f));
            if new[at.clone()] == row[at.clone()] {
                continue;
            }
            let name = format!("{}.{}", desc.name(), f.name);
            if !mine.contains_key(&i) {
                out.dropped.push((i, format!("{name} is shared by every player here: a local script can't write it")));
                continue;
            }
            let was = row[at.clone()].to_vec();
            row[at.clone()].copy_from_slice(&new[at.clone()]);
            let refused = match (desc.invalid_field(&row), engine, validate) {
                (Some(_), _, _) => Some("not a legal value".to_string()),
                (None, true, Some(check)) => check(c, object, &row).err(),
                (None, true, None) => Some("no world check for an engine row".to_string()),
                (None, false, _) => None,
            };
            match refused {
                Some(why) => {
                    row[at].copy_from_slice(&was);
                    out.dropped.push((i, format!("{name}: {why}")));
                }
                None => out.kept.push((i, row[at].to_vec())),
            }
        }
        if !out.kept.is_empty() {
            let _ = self.store.insert_raw(c, object, &row);
        }
        out
    }
}

fn field_count(desc: &ComponentDesc) -> u16 {
    u16::try_from(desc.fields().len()).unwrap_or(u16::MAX)
}
