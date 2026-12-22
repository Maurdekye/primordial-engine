//! Pure links (docs/spec/logic.md 3.7): functions from declared input fields to declared output fields of one
//! object, run only where an input changed.
//!
//! A link's output fields hold its function of its inputs at its place in the step's order. That is the whole rule,
//! and everything here serves it:
//! - **It sees only what it declares.** Every other byte it could read is zero: undeclared fields, its output rows,
//!   the object's id, the frame, the seed and the step rate. The host writes every byte of its layout's extent of the
//!   batch area before each run, and the rest of the area is zero. (pe-sdk's `guest::run` hands it only the extent.)
//! - **It keeps nothing.** It runs in an instance of its own, one object a call. After each run the host zeroes the
//!   extent; then the instance's globals and its memory, the area past the extent included and all but the dead stack,
//!   must be as they were after instantiation, or the script faults. (Safe Rust can't read a dead stack, and a script
//!   crate forbids `unsafe`, 4.1.)
//! - **What it computed last is a local cache**, never world state: the inputs and outputs of the last good run on
//!   each object. The same inputs give the same outputs, so a machine that skips a run and one that repeats it (a
//!   joiner, a merge's copy, after a re-binding) hold the same rows.
//! - **Nothing the world can see depends on the cache.** The world's checks on a row run whenever it differs from the
//!   store, cached or not. Only good runs are cached, so a fault comes from the same object everywhere. The fuel
//!   limit is one object's ([`LINK_FUEL`]), never a sum over them. The bound objects are reported either way.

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
type Spans = Vec<std::ops::Range<usize>>;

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
}

/// The bytes `fields` names of a row of `c`.
fn spans(c: &manifest::Component, fields: &manifest::Fields) -> Spans {
    match fields {
        manifest::Fields::All => std::iter::once(0..c.size as usize).collect(),
        manifest::Fields::List(l) => (l.iter())
            .map(|&i| &c.fields[i as usize])
            .map(|f| f.offset as usize..(f.offset + f.kind.size() * f.count) as usize)
            .collect(),
    }
}

impl LinkPlan {
    /// The layout of system `s`, whose bound components are `components`, in an area of `cap` bytes.
    pub(super) fn new(
        s: &manifest::System,
        components: &[&manifest::Component],
        cap: usize,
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
        Ok(LinkPlan { ids_at, columns, extent, inputs, outputs: of(|g| &g.writes) })
    }
}

/// One object's last good run.
struct Memo {
    input: Vec<u8>,
    output: Vec<u8>,
}

/// A pass's column generations, and the objects it ran over.
type Settled = (Vec<(ComponentId, u64)>, Vec<ObjectId>);

/// One link's cache.
#[derive(Default)]
struct Cache {
    memo: BTreeMap<ObjectId, Memo>,
    /// The bound objects of a pass that found every output already in place, with the generation of every column it
    /// read or joined: while none moves, another pass would find the same (`SimStore::column_gens`).
    settled: Option<Settled>,
}

/// A script's links: their instance, made at the first run, and each one's cache by plan index.
#[derive(Default)]
pub(super) struct Links {
    inst: Option<Instance>,
    caches: BTreeMap<usize, Cache>,
}

/// The generations a pass depends on, or `None` when columns don't tell: an input is per-player (it reads the feed),
/// or a pose (it reads every ancestor).
fn generations(
    plan: &Plan,
    tag: ComponentId,
    store: &SimStore,
    per_player: Option<&Arc<dyn PerPlayer>>,
) -> Option<Vec<(ComponentId, u64)>> {
    let told = |b: &Bound| b.id != pose::ID && !per_player.is_some_and(|w| w.any(b.id));
    if !plan.bound.iter().all(told) {
        return None;
    }
    let of = |c: ComponentId| (c, store.column_gens(c).1);
    Some(plan.bound.iter().map(|b| of(b.id)).chain([of(tag)]).collect())
}

/// The bound objects of link `pi`, if nothing it depends on changed since a pass found every output in place.
pub(super) fn settled(
    script: &Loaded,
    pi: usize,
    store: &SimStore,
    per_player: Option<&Arc<dyn PerPlayer>>,
) -> Option<Vec<ObjectId>> {
    let (gens, objects) = script.links.caches.get(&pi)?.settled.as_ref()?;
    let now = generations(&script.plans[pi], script.tag, store, per_player)?;
    (now == *gens).then(|| objects.clone())
}

/// One pass of link `pi` over its bound objects, in id order: each output that isn't the link's value, checked, for
/// the caller to write, and the held objects whose `Transform` write was dropped. A fault discards the pass.
#[allow(clippy::too_many_arguments)]
pub(super) fn call(
    script: &mut Loaded,
    plan: &Plan,
    pi: usize,
    objects: &[ObjectId],
    store: &SimStore,
    checks: Checks<'_>,
    report: &mut StageReport,
) -> Result<(Rows, Vec<Cmd>, Vec<ObjectId>), Fault> {
    let link = plan.link.as_ref().expect("a link's plan");
    // Taken for the pass, so a fault leaves neither: a script whose fault is cleared starts afresh.
    let mut cache = script.links.caches.remove(&pi).unwrap_or_default();
    let mut inst = match script.links.inst.take() {
        Some(i) => i,
        None => {
            script.script.instantiate(Box::new(NoServices)).map_err(|e| Fault::Other(format!("instantiate: {e}")))?
        }
    };
    let base = script.manifest.batch_addr as usize;
    let (mut rows, mut held): (Rows, Vec<ObjectId>) = (Vec::new(), Vec::new());
    for &object in objects {
        let input = input(plan, link, object, store, checks.per_player)?;
        let known = cache.memo.get(&object).filter(|m| m.input == input).map(|m| m.output.clone());
        let output = match known {
            Some(o) => o,
            None => {
                let area = base..base + script.manifest.batch_cap as usize;
                let output = run_one(&mut inst, plan, link, area, &input, report)?;
                cache.memo.insert(object, Memo { input, output: output.clone() });
                output
            }
        };
        place(script, plan, link, object, &output, store, checks, &mut rows, &mut held)?;
    }
    if cache.memo.len() > objects.len() {
        cache.memo.retain(|o, _| objects.binary_search(o).is_ok());
    }
    // Settled only if nothing was left to write: a write a hold refused must be tried again when the hold ends, which
    // moves no column.
    cache.settled = (rows.is_empty() && held.is_empty())
        .then(|| generations(plan, script.tag, store, checks.per_player))
        .flatten()
        .map(|g| (g, objects.to_vec()));
    script.links.caches.insert(pi, cache);
    // The rows it writes may be ones the systems' area still holds from before.
    script.resident.clear();
    script.resident_ids.clear();
    script.links.inst = Some(inst);
    Ok((rows, Vec::new(), held))
}

/// The bound rows of `object` as the link is shown them, one after another: its input fields' bytes, a per-player one
/// as its plain read (7.4), and zeros.
fn input(
    plan: &Plan,
    link: &LinkPlan,
    object: ObjectId,
    store: &SimStore,
    per_player: Option<&Arc<dyn PerPlayer>>,
) -> Result<Vec<u8>, Fault> {
    let mut all = Vec::new();
    for (b, spans) in plan.bound.iter().zip(&link.inputs) {
        if spans.is_empty() {
            all.resize(all.len() + b.size, 0);
            continue;
        }
        let mut row = match b.id {
            pose::ID => pose::row(store, object)?.to_vec(),
            c => store.get_raw(c, object).expect("a bound object has every bound row").to_vec(),
        };
        if let (Some(w), Some(desc)) = (per_player, store.registry().get(b.id))
            && w.any(b.id)
        {
            feed::substitute(desc, object, &mut row, &**w);
        }
        let at = all.len();
        all.resize(at + b.size, 0);
        for s in spans {
            all[at + s.start..at + s.end].copy_from_slice(&row[s.clone()]);
        }
    }
    Ok(all)
}

/// Runs the link once on `input`, in the area at `area` of the instance's memory. Returns its output fields' bytes, one
/// after another.
fn run_one(
    inst: &mut Instance,
    plan: &Plan,
    link: &LinkPlan,
    area: std::ops::Range<usize>,
    input: &[u8],
    report: &mut StageReport,
) -> Result<Vec<u8>, Fault> {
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
    let mut at = 0;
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
    ran?;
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
    Ok(out)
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
        if new == old {
            continue;
        }
        if b.id == ComponentId::TRANSFORM && checks.guard.is_some_and(|g| g(object)) {
            held.push(object);
            continue;
        }
        let desc = store.registry().get(b.id).expect("bound at bind");
        let bad = |field: String| Fault::InvalidRow { component: desc.name().into(), field };
        if let Some(field) = desc.invalid_field(&new) {
            return Err(bad(field.into()));
        }
        if script.engine.contains(&b.id) {
            let check =
                (checks.validate).ok_or_else(|| bad("no world check (StageCtx::validate) for an engine row".into()))?;
            check(b.id, object, &new).map_err(bad)?;
        }
        rows.push((b.id, object, new));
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
