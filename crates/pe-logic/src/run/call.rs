//! Exposed methods (docs/spec/logic.md 3.8): a system runs another script's function on one object, at once, inside its
//! own call.
//!
//! - **The callee's rights.** A method binds its own script's columns, whoever calls it, on an object that carries that
//!   script's tag. Its caller names the script by asset id, in its manifest, so what a system can reach is known before
//!   anything runs.
//! - **One working copy.** The scripts a system can reach are lent to its call ([`Calls`]) with a copy of the store as
//!   the call began. Each method writes its rows there, so a later one, and the caller's `get`, see them. The rows join
//!   the caller's own when it returns; if it faults they are dropped with everything else it did.
//! - **Commands wait.** What a method creates, destroys, throws or emits is checked when it returns and given to the
//!   world with the caller's own, before them, in the order the methods returned ([`Gave`]).
//! - **An error is the same on every machine**, and isn't a fault: [`pe_sdk::layout::call`]. A callee that traps loses
//!   what that one call wrote, methods it called in turn included, and its script stops on that object; its caller goes on.
//! - **The caller pays.** The fuel left and the call depth carry over to the callee, so running out of either ends the
//!   system that started it all, never a method on the way.

use super::*;
use manifest::Values;
use pe_sdk::component::Field as _;
use pe_sdk::layout::{MAX_VALUE_BYTES, VALUES_BYTES, call as status};

/// What a call costs its caller besides the method's own fuel: the host's work to set one up. The rows' and values'
/// bytes come on top. A call takes about 5.7 us and a unit of fuel 0.56 ns, so a call costs what 10,000 units do [V
/// `tests/calls.rs`, `cost_of_1000_calls`: release, a busy PC, 2026-12-22]. Part of [`crate::identity`].
pub const CALL_FUEL: u64 = 10_000;

/// The most scripts one inside another, the first caller's included. The depth meter bounds the guest's own stack over
/// the whole chain; this bounds the host's frames between them.
pub const MAX_CHAIN: usize = 8;

/// A method a system may call, as its manifest expects it.
#[derive(Clone, Debug)]
pub(super) struct Target {
    pub(super) script: ScriptKey,
    method: String,
    args: Values,
    results: Values,
}

impl Target {
    /// The calls system `s` of `m` declares, in order: a call's slot is its index here.
    pub(super) fn of(m: &Manifest, s: &manifest::System) -> Result<Arc<[Target]>, String> {
        (s.calls.iter())
            .map(|c| {
                let script =
                    m.uses.get(c.uses).ok_or_else(|| format!("{}: calls a script `uses` doesn't name", s.name))?;
                let (args, results) = (c.args.clone(), c.results.clone());
                Ok(Target { script: Hash(script.asset), method: c.method.clone(), args, results })
            })
            .collect()
    }
}

fn size(v: &Values) -> usize {
    v.iter().map(|&(k, n)| (k.size() * n) as usize).sum()
}

/// Whether `bytes`, exactly `v`'s size, are values a store's row could hold.
fn legal(v: &Values, mut bytes: &[u8]) -> bool {
    v.iter().flat_map(|&(k, n)| std::iter::repeat_n(k, n as usize)).all(|k| {
        let (one, rest) = bytes.split_at(k.size() as usize);
        bytes = rest;
        match k {
            FieldKind::F32 => f32::decode(one).is_some(),
            FieldKind::F64 => f64::decode(one).is_some(),
            FieldKind::Bool => bool::decode(one).is_some(),
            FieldKind::Pos => pos_from_row(one).is_some(),
            // Named one by one, so a new kind with a rule of its own can't pass unchecked.
            FieldKind::U8
            | FieldKind::U16
            | FieldKind::U32
            | FieldKind::U64
            | FieldKind::I8
            | FieldKind::I16
            | FieldKind::I32
            | FieldKind::I64
            | FieldKind::ObjectId
            | FieldKind::MemberKey
            | FieldKind::Hash => true,
        }
    })
}

/// Whether a fault in a method is its caller's: what the chain shares ran out, or this machine's own stack did.
fn is_callers(f: &Fault) -> bool {
    matches!(f, Fault::Fuel { .. } | Fault::HostFuel { .. } | Fault::Depth { .. } | Fault::HostStack)
}

/// What every call inside one system's shares, besides the scripts and the working copy.
struct Env {
    /// The store as the first caller's call began: what `near` reads.
    base: SimStore,
    near: Arc<Mutex<Near>>,
    /// The objects that are out of play in `base`. No method changes that.
    out: Arc<Out>,
    guard: Option<Guard>,
    validate: Option<Validate>,
    per_player: Option<Arc<dyn PerPlayer>>,
    members: Option<Arc<MemberList>>,
    rate_hz: u32,
    steps_before: u64,
    settings: RunSettings,
    /// What the scripts had made as the first caller's call began (4.4).
    made: Made,
    /// The components a link drives that has objects waiting, as the first caller's call began (3.7).
    late: Arc<BTreeSet<ComponentId>>,
}

/// One system or method that is running: its script, the objects it runs on, ascending, and the components it writes
/// there.
struct Running {
    script: ScriptKey,
    objects: Vec<ObjectId>,
    writes: Vec<ComponentId>,
}

/// The commands one method gave: its own script's, with that script's tag.
pub(super) struct Gave {
    pub(super) script: ScriptKey,
    pub(super) method: String,
    /// The object it was called on.
    pub(super) object: ObjectId,
    pub(super) tag: (ComponentId, usize),
    pub(super) cmds: Vec<Cmd>,
}

struct Shared {
    env: Arc<Env>,
    /// The store with every row a method wrote so far. Only [`Shared::write`] and an undo change it, and it is never
    /// cloned, so a written row costs its column's copy once, not once a call.
    now: SimStore,
    /// Each write's row before it, in order: undone from the end when a callee traps.
    undo: Vec<(ComponentId, ObjectId, Vec<u8>)>,
    /// The scripts these calls can reach, each taken out while it runs.
    scripts: BTreeMap<ScriptKey, Loaded>,
    stopped: BTreeSet<ScriptKey>,
    /// The methods that broke, each with the object it was called on.
    faults: Vec<Failed>,
    held: Vec<ObjectId>,
    gave: Vec<Gave>,
    /// Every object a call named, and what the methods' commands name and read.
    gather: Gather,
    chain: Vec<Running>,
    /// The scripts whose memory was made ready this frame: what a first run costs is paid once (4.5).
    woken: BTreeSet<ScriptKey>,
    ran: u32,
    fp_resets: u32,
}

impl Shared {
    fn write(&mut self, c: ComponentId, o: ObjectId, row: &[u8]) -> Result<(), Fault> {
        let old = self.now.get_raw(c, o).expect("a method writes rows it was given").to_vec();
        self.now.insert_raw(c, o, row).map_err(|e| Fault::Other(format!("write-back: {e}")))?;
        self.undo.push((c, o, old));
        Ok(())
    }

    fn undo_to(&mut self, len: usize) {
        for (c, o, old) in self.undo.drain(len..).rev() {
            self.now.insert_raw(c, o, &old).expect("the row was there before");
        }
    }
}

/// One system call's methods: the scripts it can reach, lent for as long as it runs.
#[derive(Clone)]
pub(super) struct Calls(Arc<Mutex<Shared>>);

/// What one method did.
struct Changed {
    /// The rows it changed on its object.
    rows: Vec<(ComponentId, Vec<u8>)>,
    /// Whether it moved a held object, whose write is dropped.
    held: bool,
    cmds: Vec<Cmd>,
}

/// What the methods a system called leave for it, once it has returned.
pub(super) struct Settled {
    pub(super) scripts: Vec<Loaded>,
    /// The rows that differ from the store's, by component and object.
    pub(super) rows: Rows,
    pub(super) held: Vec<ObjectId>,
    pub(super) gave: Vec<Gave>,
    pub(super) faults: Vec<Failed>,
    pub(super) gather: Gather,
    pub(super) woken: BTreeSet<ScriptKey>,
    pub(super) ran: u32,
    pub(super) fp_resets: u32,
}

impl Calls {
    /// For a call of the system `plan` of script `key` over `objects` of `store`, with the scripts it can reach.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        key: ScriptKey,
        plan: &Plan,
        objects: &[ObjectId],
        store: &SimStore,
        scripts: BTreeMap<ScriptKey, Loaded>,
        stopped: BTreeSet<ScriptKey>,
        ctx: &StageCtx<'_>,
        settings: RunSettings,
        made: Made,
        woken: BTreeSet<ScriptKey>,
        late: Arc<BTreeSet<ComponentId>>,
        near: &Arc<Mutex<Near>>,
        out: &Arc<Out>,
    ) -> Calls {
        let env = Env {
            base: store.clone(),
            near: Arc::clone(near),
            out: Arc::clone(out),
            guard: ctx.guard.clone(),
            validate: ctx.validate.clone(),
            per_player: ctx.per_player.clone(),
            members: ctx.members.clone(),
            rate_hz: ctx.rate_hz,
            steps_before: ctx.steps_before,
            settings,
            made,
            late,
        };
        Calls(Arc::new(Mutex::new(Shared {
            env: Arc::new(env),
            now: store.clone(),
            undo: Vec::new(),
            scripts,
            stopped,
            faults: Vec::new(),
            held: Vec::new(),
            gave: Vec::new(),
            gather: Gather::default(),
            chain: vec![Running { script: key, objects: objects.to_vec(), writes: writes(plan) }],
            woken,
            ran: 0,
            fp_resets: 0,
        })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.0.lock().expect("script stage runs on one thread")
    }

    /// [`read_row`] of the store as the methods have left it.
    pub(super) fn get(&self, c: ComponentId, object: ObjectId, dst: &mut [u8], fuel: &mut i64) -> Result<bool, Fault> {
        let s = self.lock();
        read_row(&s.now, s.env.per_player.as_deref(), c, object, dst, fuel)
    }

    pub(super) fn settle(self) -> Settled {
        let mut s = self.lock();
        let written: BTreeSet<(ComponentId, ObjectId)> = s.undo.iter().map(|&(c, o, _)| (c, o)).collect();
        let row = |(c, o)| (s.now.get_raw(c, o) != s.env.base.get_raw(c, o)).then(|| s.now.get_raw(c, o)).flatten();
        let rows = written.into_iter().filter_map(|k| Some((k.0, k.1, row(k)?.to_vec()))).collect();
        Settled {
            scripts: std::mem::take(&mut s.scripts).into_values().collect(),
            rows,
            held: std::mem::take(&mut s.held),
            gave: std::mem::take(&mut s.gave),
            faults: std::mem::take(&mut s.faults),
            gather: std::mem::take(&mut s.gather),
            woken: std::mem::take(&mut s.woken),
            ran: s.ran,
            fp_resets: s.fp_resets,
        }
    }
}

/// The components a plan writes on its bound objects.
fn writes(plan: &Plan) -> Vec<ComponentId> {
    plan.bound.iter().filter(|b| b.access == Access::Write).map(|b| b.id).collect()
}

/// A running system's or method's hand on its calls: what its host functions use.
pub(super) struct Caller {
    pub(super) calls: Calls,
    pub(super) targets: Arc<[Target]>,
}

impl Caller {
    /// Runs method `slot` of the caller's declared ones on `object`, `depth` calls deep, and gives a
    /// [`pe_sdk::layout::call`] status. An `Err` ends the caller.
    pub(super) fn call(
        &self,
        slot: u32,
        object: ObjectId,
        args: &[u8],
        results: &mut [u8],
        fuel: &mut i64,
        depth: u32,
    ) -> Result<i32, Fault> {
        let t = (self.targets.get(slot as usize))
            .filter(|t| (args.len(), results.len()) == (size(&t.args), size(&t.results)))
            .ok_or_else(|| Fault::Other("call: not a method the system declares".into()))?;
        charge(fuel, CALL_FUEL + (args.len() + results.len()) as u64, "method call")?;
        if !legal(&t.args, args) {
            return Err(Fault::Other(format!("call of {}: an argument isn't a legal value", t.method)));
        }
        let (mut script, pi, rows, env, undo, held, gave, faults) = {
            let mut s = self.calls.lock();
            let s = &mut *s;
            // Named, so touched, whether or not the method runs.
            s.gather.touched.insert(object);
            // One instance can't be entered twice. The way the calls came decides it, so it is the same everywhere.
            if s.chain.iter().any(|r| r.script == t.script) {
                return Ok(status::CIRCLE);
            }
            let here = |f: &Failed| f.script == t.script && f.object == Some(object);
            if s.stopped.contains(&t.script) || s.faults.iter().any(here) {
                return Ok(status::STOPPED);
            }
            let Some((script, pi)) = s.scripts.get(&t.script).and_then(|l| Some((l, l.method(t)?))) else {
                return Ok(status::NO_METHOD);
            };
            if s.chain.len() >= MAX_CHAIN {
                return Ok(status::TOO_DEEP);
            }
            if is_stopped(script.stops(), &s.now, object) {
                return Ok(status::STOPPED);
            }
            let plan = &script.plans[pi];
            if !plan.here.join.iter().all(|&c| s.now.get_raw(c, object).is_some()) {
                return Ok(status::GONE);
            }
            // Nothing of a script runs on what is off or in a folder, whoever asks (3.2a).
            if s.env.out.contains_key(&object) || !plan.here.has(&s.now, object) {
                return Ok(status::OFF);
            }
            let writes = writes(plan);
            let on = |r: &&Running| r.objects.binary_search(&object).is_ok();
            if s.chain.iter().filter(on).any(|r| writes.iter().any(|c| r.writes.contains(c))) {
                return Ok(status::BUSY);
            }
            charge(fuel, plan.bound.iter().map(|b| b.size as u64).sum(), "method rows")?;
            work::wake_on(fuel, &mut s.woken, t.script, script.inst.initial_memory())?;
            let mut rows = Vec::with_capacity(plan.bound.len());
            for b in &plan.bound {
                rows.push(match b.id {
                    pose::ID => {
                        charge_ancestors(&s.now, object, fuel)?;
                        // Out of range (world-model.md 4.3): there is no pose to give.
                        let Ok(row) = pose::row(&s.now, object) else { return Ok(status::GONE) };
                        row.to_vec()
                    }
                    c => {
                        let mut row = s.now.get_raw(c, object).expect("joined above").to_vec();
                        if let Some(at) = unseen(s.now.registry(), c) {
                            row[at].fill(0);
                        }
                        row
                    }
                });
            }
            let script = s.scripts.remove(&t.script).expect("found above");
            s.chain.push(Running { script: t.script, objects: vec![object], writes });
            s.ran += 1;
            (script, pi, rows, Arc::clone(&s.env), s.undo.len(), s.held.len(), s.gave.len(), s.faults.len())
        };
        let mut gather = Gather::default();
        let ran = self.run(&mut script, pi, object, rows, args, results, &env, fuel, depth, &mut gather);
        let mut s = self.calls.lock();
        s.chain.pop();
        // Kept whatever became of the call: it was decided by what these hold.
        s.gather.absorb(gather);
        // Its rows go in one by one; one the store refuses is the method's fault too.
        let done = ran.and_then(|Changed { rows, held, cmds }| {
            s.held.extend(held.then_some(object));
            if !cmds.is_empty() {
                let (method, tag) = (t.method.clone(), (script.tag, script.tag_size));
                s.gave.push(Gave { script: t.script, method, object, tag, cmds });
            }
            rows.iter().try_for_each(|(c, row)| s.write(*c, object, row))
        });
        let status = match done {
            Ok(()) => Ok(status::OK),
            Err(f) => {
                // The instance stopped mid-call: its next one, in this frame or another, starts from the image.
                script.reset();
                if is_callers(&f) {
                    Err(f)
                } else {
                    s.undo_to(undo);
                    s.held.truncate(held);
                    s.gave.truncate(gave);
                    // What it called hasn't happened either, so nobody it called has failed.
                    for f in s.faults.split_off(faults) {
                        s.stopped.remove(&f.script);
                    }
                    // Everywhere, for a version that has nowhere to mark the object (3.6).
                    if script.stops.is_none() || f.code().is_none() {
                        s.stopped.insert(t.script);
                    }
                    let (script, system) = (t.script, t.method.clone());
                    s.faults.push(Failed { script, system, object: Some(object), fault: f, applying: false });
                    Ok(status::STOPPED)
                }
            }
        };
        s.scripts.insert(t.script, script);
        status
    }

    /// One run of method `pi` on `object`, whose bound rows are `rows`: what it did, checked, with nothing applied. Its
    /// results go into `results`, and what its commands name or read into `gather`, even if it faults.
    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        script: &mut Loaded,
        pi: usize,
        object: ObjectId,
        rows: Vec<Vec<u8>>,
        args: &[u8],
        results: &mut [u8],
        env: &Env,
        fuel: &mut i64,
        depth: u32,
        gather: &mut Gather,
    ) -> Result<Changed, Fault> {
        if env.settings.reset == Reset::PerCall {
            script.reset();
        }
        script.enter();
        // The area is one its script's systems share: nothing in it is theirs after this.
        script.resident.clear();
        script.resident_ids.clear();
        let Loaded { key, plans, manifest, inst, tags, tag, .. } = &mut *script;
        let plan = &plans[pi];
        let registry = env.base.registry();
        let area = manifest.batch_addr as usize..manifest.batch_addr as usize + manifest.batch_cap as usize;
        let values_at = area.len() - VALUES_BYTES;

        let mut header = BatchHeader {
            frame: step_of(&env.base, env.steps_before),
            seed: env.base.seed(),
            rate_hz: env.rate_hz,
            n: 1,
            ids: plan.ids_at,
            cmd: plan.cmd_at,
            cmd_cap: plan.cmd_cap,
            late: is_late(&env.late, plan) as u32,
            ..BatchHeader::default()
        };
        header.columns[..plan.columns.len()].copy_from_slice(&plan.columns);
        let mem = &mut inst.memory_mut()[area.clone()];
        mem[..HEADER_BYTES].copy_from_slice(&header.to_bytes());
        mem[plan.ids_at as usize..][..16].copy_from_slice(&bytes_of(object));
        mem[values_at..].fill(0);
        mem[values_at..][..args.len()].copy_from_slice(args);
        let mut subs = Vec::new();
        for (k, (b, &at)) in plan.bound.iter().zip(&plan.columns).enumerate() {
            let shown = &mut mem[at as usize..][..b.size];
            shown.copy_from_slice(&rows[k]);
            // A per-player field reads as its plain read (7.4).
            if let (Some(w), Some(desc)) = (env.per_player.as_deref(), registry.get(b.id))
                && w.any(b.id)
            {
                subs.push((k, feed::substitute(desc, object, shown, w)));
            }
        }

        if !pe_core::fpenv::check_and_reset() {
            self.calls.lock().fp_resets += 1;
        }
        let view = View { out: Arc::clone(&env.out), tags: Arc::clone(tags) };
        inst.set_services(Box::new(StoreServices {
            view,
            store: env.base.clone(),
            per_player: env.per_player.clone(),
            reads: plan.reads_other.clone(),
            sets: Arc::clone(&plan.sets),
            tag: *tag,
            bound: vec![object],
            near: Arc::clone(&env.near),
            seed: env.base.seed(),
            frame: step_of(&env.base, env.steps_before),
            system_key: fold_key(key, plan.index),
            members: env.members.clone().filter(|_| plan.members),
            local: None,
            caller: Some(Caller { calls: self.calls.clone(), targets: Arc::clone(&plan.calls) }),
            room: if plan.creates { env.made.room(*key) } else { 0 },
        }));
        let ran = inst.run_method(plan.index, depth, fuel);
        inst.set_services(Box::new(NoServices));
        ran?;

        let mem = &mut inst.memory_mut()[area.clone()];
        for (k, s) in &subs {
            // A per-player field it left as it read it keeps its base value.
            feed::restore(&mut mem[plan.columns[*k] as usize..][..plan.bound[*k].size], s);
        }
        let script = &*script;
        let (plan, mem) = (&script.plans[pi], &script.inst.memory()[area]);
        let given = &mem[values_at + MAX_VALUE_BYTES as usize..][..results.len()];
        if !legal(&script.manifest.systems[pi].results, given) {
            return Err(Fault::Other(format!("method {}: its result isn't a legal value", plan.name)));
        }
        let (mut out, mut held) = (Vec::new(), false);
        let checks = Checks {
            steps_before: env.steps_before,
            validate: env.validate.as_deref().map(|v| v as RowCheck<'_>),
            guard: env.guard.as_deref().map(|g| g as &dyn Fn(ObjectId) -> bool),
            per_player: None,
            members: None,
            local: None,
            calls: None,
            room: 0,
            late: false,
            near: &env.near,
            out: &env.out,
        };
        for ((b, &at), old) in plan.bound.iter().zip(&plan.columns).zip(&rows) {
            if b.access != Access::Write {
                continue;
            }
            let new = &mem[at as usize..][..b.size];
            let desc = registry.get(b.id).expect("bound at bind");
            match check_row(&script.engine, b, desc, object, old, new, checks)? {
                Written::Same => {}
                Written::Held => held = true,
                Written::New => out.push((b.id, new.to_vec())),
            }
        }
        let mut cmds = Vec::new();
        let given_cmds = given_commands(plan, mem)?;
        let read = (&env.base, env.per_player.as_deref());
        parse_commands(script, plan, read, &[object], given_cmds, env.rate_hz, &mut cmds, gather)?;
        results.copy_from_slice(given);
        Ok(Changed { rows: out, held, cmds })
    }
}

impl Loaded {
    /// The plan of the method `t` names, if this script has it with those arguments and results.
    fn method(&self, t: &Target) -> Option<usize> {
        method_of(&self.manifest, &t.method, &t.args, &t.results)
    }
}

/// The place among `m`'s systems of its method `name` with this signature.
fn method_of(m: &Manifest, name: &str, args: &Values, results: &Values) -> Option<usize> {
    m.systems.iter().position(|s| {
        s.context == manifest::Context::Method && s.name == name && (&s.args, &s.results) == (args, results)
    })
}

/// One script as the call graph sees it: its key and its manifest.
pub type CallScript<'a> = (ScriptKey, &'a Manifest);

/// The methods a function of `scripts` (its script's place there, and its own among that one's systems) calls, of those
/// that are there with the signature it expects: any other call can't run.
fn called(scripts: &[CallScript<'_>], (i, k): (usize, usize)) -> impl Iterator<Item = (usize, usize)> {
    let m = scripts[i].1;
    m.systems[k].calls.iter().filter_map(move |c| {
        let to = Hash(m.uses.get(c.uses)?.asset);
        let i = scripts.iter().position(|s| s.0 == to)?;
        Some((i, method_of(scripts[i].1, &c.method, &c.args, &c.results)?))
    })
}

/// A way of calls from a function of some script, through methods, back to that same script, passing through script
/// `through`: each function on it, by script and name. A script can't be entered while it runs, so the last call would
/// give [`status::CIRCLE`]. `through`'s own ways back are looked for first, then the others' in the order given.
pub fn circle(scripts: &[CallScript<'_>], through: ScriptKey) -> Option<Vec<(ScriptKey, String)>> {
    let first = scripts.iter().position(|s| s.0 == through)?;
    std::iter::once(first).chain((0..scripts.len()).filter(|&i| i != first)).find_map(|home| {
        // Breadth first over (function, whether the way has met `through`), each with the one it came from.
        let start = |k| ((home, k), home == first);
        let mut todo: std::collections::VecDeque<_> = (0..scripts[home].1.systems.len()).map(start).collect();
        let mut from: BTreeMap<_, _> = todo.iter().map(|&at| (at, None)).collect();
        while let Some(at) = todo.pop_front() {
            for to in called(scripts, at.0) {
                let next = (to, at.1 || to.0 == first);
                if to.0 == home && next.1 {
                    let mut way = vec![to];
                    let mut back = Some(at);
                    while let Some(b) = back {
                        way.push(b.0);
                        back = from[&b];
                    }
                    let name = |(i, k): (usize, usize)| (scripts[i].0, scripts[i].1.systems[k].name.clone());
                    return Some(way.into_iter().rev().map(name).collect());
                }
                from.entry(next).or_insert_with(|| {
                    todo.push_back(next);
                    Some(at)
                });
            }
        }
        None
    })
}

/// Gives each calling system's node what the methods it can reach read, write and give the physics step (3.5: a call
/// runs at its caller's place), and leaves a method's own node empty, since nothing runs it by itself. `nodes` holds one
/// per system of each of `scripts` in turn, as [`nodes_of`] gives them.
pub fn join_calls(scripts: &[CallScript<'_>], nodes: &mut [crate::order::Node<SystemKey, Field>]) {
    let calls = |s: &manifest::System| !s.calls.is_empty();
    let is_method = |s: &manifest::System| s.context == manifest::Context::Method;
    if !scripts.iter().flat_map(|s| &s.1.systems).any(|s| calls(s) || is_method(s)) {
        return;
    }
    // Where each script's nodes start.
    let mut first = Vec::new();
    let mut functions = Vec::new();
    for (i, s) in scripts.iter().enumerate() {
        first.push(functions.len());
        functions.extend((0..s.1.systems.len()).map(|k| (i, k)));
    }
    let system = |(i, k): (usize, usize)| &scripts[i].1.systems[k];
    let node = |(i, k): (usize, usize)| first[i] + k;
    let mut joined = Vec::new();
    for &f in functions.iter().filter(|&&f| calls(system(f)) && !is_method(system(f))) {
        let (mut todo, mut seen) = (vec![f], BTreeSet::new());
        while let Some(at) = todo.pop() {
            todo.extend(called(scripts, at).filter(|&to| seen.insert(to)));
        }
        joined.push((node(f), seen.into_iter().map(node).collect::<Vec<_>>()));
    }
    for (caller, methods) in joined {
        for m in methods {
            let (reads, writes) = (nodes[m].reads.clone(), nodes[m].writes.clone());
            nodes[caller].reads.extend(reads);
            nodes[caller].writes.extend(writes);
            nodes[caller].feeds_physics |= nodes[m].feeds_physics;
        }
        let n = &mut nodes[caller];
        let (writes, reads) = (n.writes.clone(), n.reads.clone());
        n.reads.retain(|f| !writes.contains(f));
        n.prev.retain(|f| !writes.contains(f) && !reads.contains(f));
    }
    for &f in functions.iter().filter(|&&f| is_method(system(f))) {
        nodes[node(f)].reads.clear();
        nodes[node(f)].writes.clear();
        nodes[node(f)].feeds_physics = false;
    }
}
