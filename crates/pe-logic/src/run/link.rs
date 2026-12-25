//! Pure links (docs/spec/logic.md 3.7): functions from declared input fields to declared output fields of one
//! object, run only where an input changed.
//!
//! A link's output fields hold its function of its inputs at its place in the step's order. That is the whole rule,
//! and everything here serves it:
//! - **It sees only what it declares.** Every other byte it could read is zero: undeclared fields, its output rows,
//!   the object's id, the frame, the seed and the step rate. The host writes every byte of its layout's extent of the
//!   batch area before each run, and the rest of the area is zero. (pe-sdk's `run` hands it only the extent.)
//! - **It keeps nothing.** It runs in an instance of its own, one object a call. After each run the host zeroes the
//!   extent; then the instance's globals and its memory, the area past the extent included and all but the dead stack,
//!   must be as they were after instantiation, or the script faults. (Safe Rust can't read a dead stack, and a script
//!   crate forbids `unsafe`, 4.1.)
//! - **A mark says what it last saw** (3.7), in the world's state, one for each link and object: a hash of the inputs it
//!   read and the outputs it wants. While what is there gives the same hash, the link rests on that object. Otherwise it
//!   is due, on every machine alike: a joiner, a merge's copy, or after a rollback or a re-binding. A new version of the
//!   script is due everywhere, since the hash covers its module.
//! - **Links that are due take turns** when a frame has too many ([`work::Turns`]): the one whose last run is longest ago
//!   goes first, so none runs twice while another waits.
//! - **What a machine remembers only tells it where to look** ([`Look`]).
//!
//! The fuel limit is one object's ([`LINK_FUEL`]), never a sum over them. The bound objects, and those a link read
//! through a reference, are reported whether it ran on them or not.

use super::mark::{Mark, own_row};
use super::*;

/// The fuel one link may use on one object. A batch's budget would make a fault depend on which other objects ran.
/// [I: a placeholder, like [`RunSettings::fuel_per_call`].]
pub const LINK_FUEL: u64 = 1_000_000;

/// The stack every script is built with (`build.rs`, `-zstack-size`), at the bottom of its memory (3.6).
const STACK: usize = 64 << 10;

/// Whether a module's stack is its first [`STACK`] bytes: they exist, hold no data, nor any of the batch area at
/// `area`, and the stack pointer, a mutable global, starts at their end. The build puts it there; were it elsewhere,
/// those bytes would be data the check must not pass over.
pub(super) fn stack_is_first(memory: &[u8], globals: &[u64], area: usize) -> bool {
    memory.get(..STACK).is_some_and(|s| s.iter().all(|&b| b == 0)) && area >= STACK && globals.contains(&(STACK as u64))
}

/// Byte ranges of a row, ascending.
pub(super) type Spans = Vec<std::ops::Range<usize>>;

/// How a link's one-row area is laid out: the same offsets every run, so it is worked out once, at bind.
#[derive(Clone, Debug)]
pub(super) struct LinkPlan {
    ids_at: usize,
    columns: Vec<usize>,
    /// The bytes of the area the link is handed; the host writes them all.
    extent: usize,
    /// The bytes of each bound row it reads, and those it writes.
    inputs: Vec<Spans>,
    outputs: Vec<Spans>,
    /// Where its mark is in the script's row of marks.
    mark: usize,
}

/// The bytes `fields` names of a row of `c`.
pub(super) fn spans(c: &manifest::Component, fields: &manifest::Fields) -> Spans {
    match fields {
        manifest::Fields::All => std::iter::once(0..c.size as usize).collect(),
        manifest::Fields::List(l) => (l.iter())
            .map(|&i| &c.fields[i as usize])
            .map(|f| f.offset as usize..(f.offset + f.kind.size() * f.count) as usize)
            .collect(),
    }
}

impl LinkPlan {
    /// The layout of system `s`, whose bound components are `components`, in an area of `cap` bytes. Its mark is at
    /// `mark`.
    pub(super) fn new(
        s: &manifest::System,
        components: &[&manifest::Component],
        cap: usize,
        mark: usize,
    ) -> Result<LinkPlan, String> {
        let ids_at = align(HEADER_BYTES);
        let mut end = ids_at + 16;
        let mut columns = Vec::new();
        for c in components {
            let at = align(end);
            columns.push(at);
            end = at + c.size as usize;
        }
        let extent = align(end);
        if extent > cap {
            return Err(format!("link {}: its rows don't fit the batch area", s.name));
        }
        let of = |f: fn(&manifest::Grain) -> &manifest::Fields| -> Vec<Spans> {
            components.iter().zip(&s.grain).map(|(c, g)| spans(c, f(g))).collect()
        };
        // A `prev` field is an input too: the order runs the link before that field's writers.
        let inputs = (of(|g| &g.reads).into_iter().zip(of(|g| &g.prev))).map(|(a, b)| [a, b].concat()).collect();
        Ok(LinkPlan { ids_at, columns, extent, inputs, outputs: of(|g| &g.writes), mark })
    }

    pub(super) fn mark_at(&self) -> usize {
        self.mark
    }
}

/// A script's links' instance, made at the first run.
#[derive(Default)]
pub(super) struct Links {
    inst: Option<Instance>,
}

/// The object that the reference at `at` (a binding, and the offset in its row) names in `object`'s row, if any: as the
/// link reads that row, so a per-player reference gives its plain read (7.4). The world allows none yet.
pub(super) fn named(
    plan: &Plan,
    (of, at): (usize, usize),
    object: ObjectId,
    store: &SimStore,
    per_player: Option<&Arc<dyn PerPlayer>>,
) -> Option<ObjectId> {
    // As [`read`], also what wasn't found.
    let row = own_row(plan.bound[of].id, object, store, per_player).expect("a bound object has its own bound rows");
    let target = object_of(row[at..at + 16].try_into().expect("an object id"));
    (target.to_u128() != 0).then_some(target)
}

/// The object that the link reads there: none if that wasn't found ([`part::Partly::not_found`]).
fn read(
    plan: &Plan,
    at: (usize, usize),
    object: ObjectId,
    store: &SimStore,
    per_player: Option<&Arc<dyn PerPlayer>>,
    part: Option<&part::Partly>,
) -> Option<ObjectId> {
    named(plan, at, object, store, per_player).filter(|id| part.is_none_or(|p| !p.not_found(object, *id)))
}

/// One pass of a link over the objects `look` is unsure of: it runs on those it is due on, as many as may in this frame.
/// `look` stays unsure of all of those until the next pass. Returns each output row that isn't as the link wants it,
/// checked, and each new mark, for the caller to write, and the held objects whose `Transform` write was dropped. An
/// object it fails on goes to `bad` with the fault, and nothing is written there. `told` says of an object it can't run on here when it
/// last ran there and what the run cost elsewhere; `costs` gets what those here did.
#[allow(clippy::too_many_arguments)]
pub(super) fn call(
    script: &mut Loaded,
    plan: &Plan,
    look: &mut Look,
    store: &SimStore,
    checks: Checks<'_>,
    report: &mut StageReport,
    work: &mut Work,
    bad: &mut Vec<(ObjectId, Fault)>,
    told: &dyn Fn(ObjectId) -> Option<(u32, u64)>,
    costs: &mut BTreeMap<ObjectId, u64>,
) -> Result<(Rows, Vec<ObjectId>), Fault> {
    let link = plan.link.as_ref().expect("a link's plan");
    let marks = script.marks.expect("a script with links has marks");
    let module = script.script.module_hash();
    let now = store.frame().0 as u32;
    let stops = script.stops();
    let part = checks.part.map(|p| &**p);
    let mut due = Vec::new();
    let mut missing = Vec::new();
    for &object in look.unsure.iter().filter(|&&o| !is_stopped(stops, store, o)) {
        let there = named_are_here(plan, object, store, checks);
        let input = match there.and_then(|()| input(plan, link, object, store, checks.per_player, part)) {
            Ok(input) => input,
            Err(f) => {
                if matches!(f, Fault::NotHere(_)) {
                    missing.push(object);
                    // It takes its turn as where it ran.
                    if let Some((ran, _)) = told(object) {
                        due.push(((if ran == 0 { now } else { ran }, ran != 0), object, None));
                    }
                }
                bad.push((object, f));
                continue;
            }
        };
        let mark = Mark::read(store.get_raw(marks, object), link.mark);
        if !fits(mark, &module, &input, &outputs(plan, link, object, store)) {
            // One it has never seen gets behind all that wait already, and before those that run in this frame.
            let place = if mark == Mark::default() { now } else { mark.ran };
            due.push(((place, mark.of != 0), object, Some(input)));
        }
    }
    report.join_steps += look.unsure.len() as u64;
    // One it runs on may still not rest: a hold refused its write, or it reads what this pass writes.
    // And where what it reads isn't here, until that has come.
    look.unsure = due.iter().map(|d| d.1).chain(missing).collect();
    if due.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    // Longest ago first.
    due.sort_by_key(|d| (d.0, d.1));

    // Taken for the pass, so a fault doesn't leave it: what runs after one starts afresh.
    let mut kept = script.links.inst.take();
    let area = script.manifest.batch_addr as usize..(script.manifest.batch_addr + script.manifest.batch_cap) as usize;
    let (mut rows, mut held): (Rows, Vec<ObjectId>) = (Vec::new(), Vec::new());
    let (key, none) = (script.key, Arc::from([]));
    let mut waiting = Vec::new();
    let size = store.registry().get(marks).expect("bound at bind").size();
    for (_, object, input) in &due {
        // In a cell that is over its budget no script runs any more, and one it was stopped in has no say here.
        if work.out(key, *object) {
            continue;
        }
        let Some(input) = input else {
            work.turned(*object, told(*object).map_or(0, |t| t.1), &none);
            continue;
        };
        // Others may still have room, in their cells.
        if !work.turn(*object) {
            waiting.push(*object);
            continue;
        }
        let mut inst = match kept.take() {
            Some(i) => i,
            None => script
                .script
                .instantiate(Box::new(NoServices))
                .map_err(|e| Fault::Other(format!("instantiate: {e}")))?,
        };
        let memory = inst.initial_memory();
        let (output, fuel) = match run_one(&mut inst, plan, link, area.clone(), input, report) {
            Ok(r) => r,
            Err(f) => {
                let n = work::link_run(memory, LINK_FUEL, &[], 0);
                work.turned(*object, n, &none);
                costs.insert(*object, n);
                bad.push((*object, f));
                continue;
            }
        };
        kept = Some(inst);
        let (first, was_held) = (rows.len(), held.len());
        if let Err(f) = place(script, plan, link, *object, &output, store, checks, &mut rows, &mut held) {
            let n = work::link_run(memory, fuel, &[], 0);
            work.turned(*object, n, &none);
            costs.insert(*object, n);
            rows.truncate(first);
            held.truncate(was_held);
            bad.push((*object, f));
            continue;
        }
        // What it wants, not what will be there: a write a hold refused leaves it due until the hold ends. And what it
        // read, not what it would read after this pass, which may write another object's row that it follows.
        let mark = Mark { of: of(&module), ran: now, seen: seen(&module, input, &output) };
        rows.push((marks, *object, mark.write(store.get_raw(marks, *object), size, link.mark)));
        let n = work::link_run(memory, fuel, &rows[first..], above(plan, *object, store, checks.per_player, part));
        work.turned(*object, n, &none);
        costs.insert(*object, n);
    }
    // One that waits for its first run keeps its place.
    let drives = || plan.bound.iter().filter(|b| b.access == Access::Write).map(|b| b.id);
    for &object in &waiting {
        work.wait(object, drives());
        let row = store.get_raw(marks, object);
        if Mark::read(row, link.mark) == Mark::default() {
            rows.push((marks, object, Mark { ran: now, ..Mark::default() }.write(row, size, link.mark)));
        }
    }
    report.waiting += waiting.len() as u32;
    // The rows it writes may be ones the systems' area still holds from before.
    script.resident.clear();
    script.resident_ids.clear();
    script.links.inst = kept;
    Ok((rows, held))
}

/// What a link's mark is for: the script's version, by its module's first word, never 0.
fn of(module: &pe_core::Hash) -> u32 {
    u32::from_le_bytes(module.0[..4].try_into().expect("four bytes")).max(1)
}

/// What a link's mark holds: the version of the script, the `input` it read ([`input`]) and its `output` fields' bytes.
fn seen(module: &pe_core::Hash, input: &[u8], output: &[u8]) -> u64 {
    mark::hash([&module.0[..], input, output])
}

/// Whether a link with this `mark` rests where it read `input` and its output fields hold `output`.
fn fits(mark: Mark, module: &pe_core::Hash, input: &[u8], output: &[u8]) -> bool {
    mark.of == of(module) && mark.seen == seen(module, input, output)
}

/// Whether the link is at rest on `object`, for [`Look::check`].
pub(super) fn rests(
    script: &Loaded,
    plan: &Plan,
    object: ObjectId,
    store: &SimStore,
    per_player: Option<&Arc<dyn PerPlayer>>,
    part: Option<&part::Partly>,
) -> bool {
    let link = plan.link.as_ref().expect("a link's plan");
    let mark = Mark::read(store.get_raw(script.marks.expect("a script with links has marks"), object), link.mark);
    input(plan, link, object, store, per_player, part)
        .is_ok_and(|i| fits(mark, &script.script.module_hash(), &i, &outputs(plan, link, object, store)))
}

/// The bytes of the link's output fields as `object`'s rows hold them, one after another.
fn outputs(plan: &Plan, link: &LinkPlan, object: ObjectId, store: &SimStore) -> Vec<u8> {
    let mut out = Vec::new();
    for (b, spans) in plan.bound.iter().zip(&link.outputs).filter(|(_, spans)| !spans.is_empty()) {
        let row = store.get_raw(b.id, object).expect("a bound object has every bound row");
        spans.iter().for_each(|s| out.extend_from_slice(&row[s.clone()]));
    }
    out
}

/// Whether all that the link reads through `object`'s references is here, gone for certain, or signed as not found.
fn named_are_here(plan: &Plan, object: ObjectId, store: &SimStore, checks: Checks<'_>) -> Result<(), Fault> {
    let Some(part) = checks.part else { return Ok(()) };
    let through = plan.bound.iter().filter_map(|b| b.through);
    let mut names = through.filter_map(|at| named(plan, at, object, store, checks.per_player));
    names.try_for_each(|id| part.asks(object, id, store).map(drop))
}

/// How many ancestors the poses the link reads for `object` are composed with.
fn above(
    plan: &Plan,
    object: ObjectId,
    store: &SimStore,
    per_player: Option<&Arc<dyn PerPlayer>>,
    part: Option<&part::Partly>,
) -> u64 {
    let poses = plan.bound.iter().filter(|b| b.id == pose::ID);
    let of = |b: &Bound| b.through.map_or(Some(object), |at| read(plan, at, object, store, per_player, part));
    poses.filter_map(of).map(|o| work::ancestors(store, o)).sum()
}

/// What the link is shown for `object`: one byte per bound row, 1 where there is one, then the rows one after another,
/// each with its input fields' bytes, a per-player one as its plain read (7.4), and zeros.
fn input(
    plan: &Plan,
    link: &LinkPlan,
    object: ObjectId,
    store: &SimStore,
    per_player: Option<&Arc<dyn PerPlayer>>,
    part: Option<&part::Partly>,
) -> Result<Vec<u8>, Fault> {
    let row = |b: &Bound, of: ObjectId| -> Result<Option<Vec<u8>>, Fault> {
        match b.id {
            pose::ID if store.get_raw(ComponentId::TRANSFORM, of).is_none() => Ok(None),
            pose::ID => Ok(Some(pose::row(store, of)?.to_vec())),
            c => Ok(own_row(c, of, store, per_player)),
        }
    };
    let mut rows: Vec<Option<Vec<u8>>> = Vec::with_capacity(plan.bound.len());
    for b in &plan.bound {
        let of = b.through.map_or(Some(object), |at| read(plan, at, object, store, per_player, part));
        rows.push(of.map(|of| row(b, of)).transpose()?.flatten());
    }
    let mut all: Vec<u8> = rows.iter().map(|r| r.is_some() as u8).collect();
    for ((b, spans), row) in plan.bound.iter().zip(&link.inputs).zip(&rows) {
        let at = all.len();
        all.resize(at + b.size, 0);
        if let Some(row) = row {
            for s in spans {
                all[at + s.start..at + s.end].copy_from_slice(&row[s.clone()]);
            }
        }
    }
    Ok(all)
}

/// Runs the link once on `input`, in the area at `area` of the instance's memory. Returns its output fields' bytes, one
/// after another, and the fuel it used.
fn run_one(
    inst: &mut Instance,
    plan: &Plan,
    link: &LinkPlan,
    area: std::ops::Range<usize>,
    input: &[u8],
    report: &mut StageReport,
) -> Result<(Vec<u8>, u64), Fault> {
    let mut header = BatchHeader {
        n: 1,
        ids: link.ids_at as u32,
        // No room for a command: the empty buffer marks where the link's part of the area ends.
        cmd: link.extent as u32,
        ..BatchHeader::default()
    };
    for (h, &c) in header.columns.iter_mut().zip(&link.columns) {
        *h = c as u32;
    }
    let mem = &mut inst.memory_mut()[area.start..area.start + link.extent];
    mem.fill(0);
    mem[..HEADER_BYTES].copy_from_slice(&header.to_bytes());
    // Which rows are there, where a batch has its objects' ids: a link isn't told whose rows it sees.
    let mut at = plan.bound.len();
    mem[link.ids_at..link.ids_at + at].copy_from_slice(&input[..at]);
    for (b, &c) in plan.bound.iter().zip(&link.columns) {
        mem[c..c + b.size].copy_from_slice(&input[at..at + b.size]);
        at += b.size;
    }
    if !pe_core::fpenv::check_and_reset() {
        report.fp_resets += 1;
    }
    let ran = inst.run_system(plan.index, 0, LINK_FUEL);
    report.calls += 1;
    report.fuel += match ran {
        Ok(used) => used,
        Err(Fault::Fuel { budget } | Fault::HostFuel { budget, .. }) => budget,
        Err(_) => 0,
    };
    let used = ran?;
    let mem = &mut inst.memory_mut()[area.start..area.start + link.extent];
    let mut out = Vec::new();
    for (&c, spans) in link.columns.iter().zip(&link.outputs) {
        for s in spans {
            out.extend_from_slice(&mem[c + s.start..c + s.end]);
        }
    }
    mem.fill(0);
    if !inst.is_as_instantiated(STACK) {
        return Err(Fault::Other(format!("link {}: a pure link can't keep anything between runs", plan.name)));
    }
    Ok((out, used))
}

/// Compares the link's `output` with `object`'s rows, and adds each row that differs, checked as a system's written
/// row is (3.3): the held pose, the field check, the world's.
#[allow(clippy::too_many_arguments)]
fn place(
    script: &Loaded,
    plan: &Plan,
    link: &LinkPlan,
    object: ObjectId,
    output: &[u8],
    store: &SimStore,
    checks: Checks<'_>,
    rows: &mut Rows,
    held: &mut Vec<ObjectId>,
) -> Result<(), Fault> {
    let mut at = 0;
    for (b, spans) in plan.bound.iter().zip(&link.outputs) {
        if spans.is_empty() {
            continue;
        }
        let old = store.get_raw(b.id, object).expect("a bound object has every bound row");
        let mut new = old.to_vec();
        for s in spans {
            new[s.clone()].copy_from_slice(&output[at..at + s.len()]);
            at += s.len();
        }
        let desc = store.registry().get(b.id).expect("bound at bind");
        match check_row(&script.engine, b, desc, object, old, &new, checks)? {
            Written::Same => {}
            Written::Held => held.push(object),
            Written::New => rows.push((b.id, object, new)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_empty_stack_below_the_area_is_passed_over() {
        let (memory, sp) = (vec![0u8; 4 * STACK], [7, STACK as u64]);
        assert!(stack_is_first(&memory, &sp, STACK));
        assert!(!stack_is_first(&memory[..STACK - 1], &sp, STACK), "a memory smaller than the stack");
        assert!(!stack_is_first(&memory, &sp, STACK - 16), "the area among the stack's bytes");
        assert!(!stack_is_first(&memory, &[7], STACK), "a stack that starts elsewhere");
        let mut data = memory;
        data[100] = 1;
        assert!(!stack_is_first(&data, &sp, STACK), "data where the stack should be");
    }
}
