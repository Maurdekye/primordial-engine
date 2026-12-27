//! What a script's run on one object did, for whoever can't run it (docs/spec/logic.md 3.6b): the object isn't here, or something
//! the script asks for isn't. It goes in where the run would have been, so what comes of it is what one world gives.
//!
//! - **Calls go as calls,** with their arguments, never with their results: whoever has the target runs the method on it.
//! - **In the order of one world:** a system runs on its objects by their ids, and those that wait for a change by their turns
//!   ([`Outcome::turn`]). So a run from elsewhere takes its place among the runs here ([`Logic::execute`]).
//! - **What it cost is told with it** and counts here where its object is here ([`pay`]), so that its cell runs out in the same step on
//!   every machine. One that did nothing for no more than a fixed price isn't told, and counts at that price ([`Plan::quiet`]).
//! - **What can run here runs here.** What somebody says of such a run isn't looked at.
//! - **It is checked as if it had run here:** the system may write, call and command only what its script declares, and every row
//!   and every command is judged by this world.

use super::*;

pub(super) use pe_world::ran::ways;
pub use pe_world::ran::{Afar, Asked, Called, Cost, Outcome, RunOf, Way};

/// Those of system `system` of `script`, by object.
pub(super) fn of(
    all: Option<&Afar>,
    script: ScriptKey,
    system: u32,
) -> impl Iterator<Item = (ObjectId, Option<&Outcome>)> + '_ {
    let at = |object| RunOf { script, system, object };
    let (first, last) = (at(ObjectId::NONE), at(ObjectId::from_u128(u128::MAX)));
    all.into_iter().flat_map(move |all| all.range(first..=last)).map(|(r, o)| (r.object, o.as_ref()))
}

/// What others say of a run that can't be done here.
pub(super) enum Word {
    None,
    /// Nothing, by somebody who would have said so otherwise.
    Nothing,
    Did,
}

pub(super) fn word(ctx: &StageCtx<'_>, script: ScriptKey, system: u32, object: ObjectId) -> Word {
    match ctx.afar.and_then(|a| a.get(&RunOf { script, system, object })) {
        Some(Some(_)) => Word::Did,
        Some(None) => Word::Nothing,
        None if ctx.spoken_for.is_some_and(|of| of(object)) => Word::Nothing,
        // As of one that isn't here: whoever is there says what it did to something here.
        // So does one that was told for this step: what the script asks for beside it may be old here. As a guess it would have to be told again, and be one again from that very step on, without end.
        None if ctx.others.as_ref().is_some_and(|o| o.runs_elsewhere(object) || o.told_from_afar(object)) => {
            Word::Nothing
        }
        None => Word::None,
    }
}

/// How many of the runs that others told ran here too and did something else. What came of a call that was only told isn't compared:
/// whoever told of the run may not have known.
pub(super) fn differ(told: Option<&Afar>, here: &BTreeMap<RunOf, Outcome>) -> u32 {
    let all = told.into_iter().flatten().filter_map(|(run, said)| Some((said.as_ref()?, here.get(run)?)));
    let what = |o: &Outcome| (o.rows.clone(), o.without_told().calls, o.commands.clone(), o.turn);
    all.filter(|(said, did)| what(said) != what(did)).count() as u32
}

/// `records` as a batch of one row would have them: some say which row of the batch gave them.
pub(super) fn of_row_0(records: &[u8]) -> Vec<u8> {
    let mut out = records.to_vec();
    let mut at = 0;
    let word = |b: &[u8], at: usize| b.get(at..at + 4).map(|w| u32::from_le_bytes(w.try_into().expect("four bytes")));
    while let (Some(kind), Some(len)) = (word(&out, at), word(&out, at + 4)) {
        let of = [
            (Command::Create, 0),
            (Command::Emit, 0),
            (Command::Copy, 0),
            (Command::Draw, 0),
            (Command::Set, 0),
            (Command::Destroy, 16),
            (Command::PlacePlayer, 64),
        ];
        if let Some((_, says)) = of.iter().find(|(c, _)| *c as u32 == kind)
            && let Some(row) = out.get_mut(at + COMMAND_HEADER + says..at + COMMAND_HEADER + says + 4)
        {
            row.fill(0);
        }
        at += (COMMAND_HEADER + len as usize).div_ceil(8) * 8;
    }
    out
}

/// The name of component `c`, as `script` declares it.
fn name(script: &Loaded, c: ComponentId) -> Option<&str> {
    let k = script.components.iter().position(|x| *x == c)?;
    Some(&script.manifest.components[k].name)
}

/// The call at `from` with all that it called in turn, which comes right after it.
fn came_of(called: &[(ObjectId, Called)], from: usize) -> Vec<Called> {
    let more = called[from + 1..].iter().take_while(|(_, c)| c.within.is_some()).count();
    let of = called[from..=from + more].iter().map(|(_, c)| c.clone());
    of.map(|c| Called { within: c.within.map(|p| p - from as u32), ..c }).collect()
}

/// Notes in `done` what the system did on each of `objects` (on all with `None`), but `but`, where it asked for more than the
/// object's own rows or did something to another object; and in `noted` what it asked for on any of them. Of `called`, `onward` says
/// what came here of calls that were made elsewhere.
#[allow(clippy::too_many_arguments)]
pub(super) fn note(
    done: &mut Done,
    script: &Loaded,
    plan: &Plan,
    objects: Option<&[ObjectId]>,
    but: &BTreeSet<ObjectId>,
    part: &part::Partly,
    store: &SimStore,
    mut called: Vec<(ObjectId, Called)>,
    onward: Vec<(usize, Way)>,
    noted: &mut BTreeMap<RunOf, Asked>,
) {
    let run = |object| RunOf { script: script.key, system: plan.index, object };
    let mut asked = part.take_asked();
    for (_, c) in called.iter_mut().filter(|(_, c)| c.told) {
        c.asked = asked.get(&c.on).cloned().unwrap_or_default();
    }
    done.onward = onward.into_iter().map(|(from, way)| ((run(called[from].0), way), came_of(&called, from))).collect();
    if let Some(objects) = objects {
        let objects: BTreeSet<ObjectId> = objects.iter().copied().collect();
        asked.retain(|o, _| objects.contains(o));
    }
    noted.extend(asked.iter().map(|(o, a)| (run(*o), a.clone())));
    let mut all: BTreeMap<ObjectId, Outcome> =
        asked.into_iter().map(|(o, asked)| (o, Outcome { asked, ..Outcome::default() })).collect();
    // Each says in which of all of them it was made: it is to say in which of its own run's.
    let mut at: Vec<u32> = Vec::with_capacity(called.len());
    for (by, mut c) in called {
        let of = &mut all.entry(by).or_default().calls;
        c.within = c.within.map(|p| at[p as usize]);
        at.push(of.len() as u32);
        of.push(c);
    }
    for g in &done.given {
        let on: BTreeSet<ObjectId> = g.cmds.iter().filter_map(part::target).collect();
        if !on.is_empty() || all.contains_key(&g.object) {
            let run = all.entry(g.object).or_default();
            run.commands.clone_from(&g.raw);
            run.guest = Giver::of(store, g.object, None).guest();
            run.on = on;
        }
    }
    all.retain(|o, _| !but.contains(o));
    for (c, o, row) in &done.rows {
        if let (Some(run), Some(name)) = (all.get_mut(o), name(script, *c)) {
            run.rows.push((name.into(), row.clone()));
        }
    }
    if let (Some(at), Some(marks)) = (plan.mark_at(), script.marks) {
        for (o, run) in &mut all {
            run.turn = mark::Mark::read(store.get_raw(marks, *o), at).ran;
        }
    }
    done.runs = all.into_iter().map(|(o, r)| (run(o), r)).collect();
}

/// Counts once what `run` on `object`, which is here, cost elsewhere. What the run took here until it ended for want of something is
/// a part of that.
pub(super) fn pay(
    work: &mut Work,
    paid: &mut Paid,
    script: ScriptKey,
    plan: &Plan,
    wakes: &Arc<[(ScriptKey, u64)]>,
    object: ObjectId,
    run: &Outcome,
) {
    if !work.by_cell() || !paid.elsewhere.insert(object) {
        return;
    }
    let Cost { ran, acts, failed, .. } = match run.cost {
        // It is right or not: what goes on in the cell is only sure if that makes no difference.
        c if c.claimed => {
            let ran = (c.ran + c.acts).min(plan.quiet);
            work.unknown(script, plan, object, c.ran + c.acts - ran);
            Cost { ran, ..Cost::default() }
        }
        c => c,
    };
    let mut rest = acts;
    let mut back = 0;
    if plan.when.is_some() {
        work.turned(object, paid.pay(object, ran), wakes);
    } else if failed {
        back = paid.most.remove(&object).unwrap_or(0);
        rest += ran;
    } else {
        rest += paid.pay(object, ran);
    }
    if !failed {
        work.ran(script, vec![object], vec![rest]);
    } else if rest > 0 || back > 0 {
        let stop =
            run.rows.iter().find_map(|(name, row)| (name == pe_world::script::STOPS_NAME).then(|| Stopped::read(row)));
        let fault = Fault::Elsewhere { code: stop.flatten().map_or(13, |s| s.code) };
        let f = Failed { script, system: plan.name.clone(), object: Some(object), fault };
        work.fail(script, object, &f, back, rest);
    }
}

/// Puts what a run on `object` did elsewhere where the run would have been. `false` if it is none the script can have made: then nothing
/// of it goes in, and it is as if nobody had said it.
#[allow(clippy::too_many_arguments)]
pub(super) fn put_in(
    script: &Loaded,
    plan: &Plan,
    object: ObjectId,
    run: &Outcome,
    store: &SimStore,
    rate_hz: u32,
    fuel: u64,
    checks: Checks<'_>,
    done: &mut Done,
    report: &mut StageReport,
    gather: &mut Gather,
) -> bool {
    let here = store.get_raw(script.tag, object).is_some();
    // Too much to tell: of what it did something to only that is known.
    if run.too_much {
        if let Some(part) = checks.part {
            run.on.iter().filter(|o| store.exists(**o)).for_each(|o| part.guess(*o));
        }
        return false;
    }
    // Its place in the space of a machine that has the object already is the object's own.
    let checks = Checks { part: None, ..checks };
    let mut rows = Rows::new();
    let mut held = false;
    let mut good = true;
    for (name, row) in run.rows.iter().filter(|_| here && !is_stopped(script.stops(), store, object)) {
        let k = script.manifest.components.iter().position(|c| c.name == *name);
        let Some(c) = k.map(|k| script.components[k]) else {
            good = false;
            continue;
        };
        let desc = store.registry().get(c).expect("bound at bind");
        if row.len() != desc.size() {
            good = false;
            continue;
        }
        if [script.marks, script.stops].contains(&Some(c)) {
            let old = store.get_raw(c, object);
            good &= if script.stops == Some(c) {
                // Its script stopped there in this very step.
                let step = step_of(store, checks.steps_before);
                Stopped::read(row)
                    .is_some_and(|s| (s.step, s.system) == (step, plan.index) && (1..=13).contains(&s.code))
            } else {
                // Of the marks only this system's own.
                let own = plan.mark_at().map(|at| at..at + manifest::MARK as usize);
                own.is_some_and(|own| {
                    (row.iter().enumerate()).all(|(k, b)| own.contains(&k) || *b == old.map_or(0, |old| old[k]))
                })
            };
            rows.push((c, object, row.clone()));
            continue;
        }
        let b = plan.bound.iter().find(|b| b.id == c && b.access == Access::Write && b.through.is_none());
        let (Some(b), Some(old)) = (b, store.get_raw(c, object)) else {
            good = false;
            continue;
        };
        match check_row(&script.engine, b, desc, object, old, row, checks) {
            Ok(Written::Same) => {}
            Ok(Written::Held) => held = true,
            Ok(Written::New) => rows.push((c, object, row.clone())),
            Err(_) => good = false,
        }
    }
    let mut cmds = Vec::new();
    // Whose the object is only whoever has it knows.
    let giver = if here { Giver::of(store, object, None) } else { Giver::elsewhere(run.guest) };
    let read = Read { store, per_player: checks.per_player.map(|w| &**w), from: Some(giver) };
    let read = parse_commands(script, plan, read, (0, object), &run.commands, rate_hz, None, &mut cmds, gather);
    let of = match checks.calls {
        // There are some to make them if the system may make any.
        Some(calls) => calls.made_from(plan, &run.calls),
        None => run.calls.is_empty().then(Vec::new),
    };
    let Some(of) = of.filter(|_| good && read.is_ok()) else {
        report.afar_refused += 1;
        return false;
    };
    // Of an object that isn't here only what it does to others matters: what it made comes as a thing of its own.
    cmds.retain(|c| here || part::target(c).is_some_and(|t| store.exists(t)));
    if let Some(calls) = checks.calls {
        calls.again(object, &run.calls, &of, fuel);
    }
    done.rows.extend(rows);
    done.held.extend(held.then_some(object));
    if !cmds.is_empty() {
        if !here {
            done.givers.insert(object, giver);
        }
        done.given.push(Given { object, cmds, raw: Vec::new() });
    }
    true
}

impl Logic {
    /// Of the runs of system `system` that cost what `costs` says and whose doing isn't in `report`, only that: their cell ran out, so
    /// nothing of it happened. Whoever can't do them runs out by it, too.
    pub(super) fn tell_costs(&self, script: ScriptKey, system: u32, costs: &Paid, report: &mut StageReport) {
        let Some(part) = &self.part else { return };
        for (&object, &ran) in &costs.told {
            let run = RunOf { script, system, object };
            let Some(asked) = self.noted.get(&run).filter(|_| !part.is_guess(object)) else { continue };
            let acts = costs.acts.get(&object).copied().unwrap_or(0);
            let cost = Cost { ran, acts, ..Cost::default() }.capped();
            report.runs.entry(run).or_insert_with(|| Outcome { cost, asked: asked.clone(), ..Outcome::default() });
        }
    }

    /// Where a script stopped in this stage it did nothing else, and whoever can't run it there has to know that.
    pub(super) fn note_stops(&mut self, report: &mut StageReport, store: &SimStore) {
        let (noted, fell) = (std::mem::take(&mut self.noted), std::mem::take(&mut self.fell));
        if noted.is_empty() {
            return;
        }
        for s in &report.stops {
            let Some(l) = self.scripts.iter().find(|l| l.key == s.script) else { continue };
            let Some(system) = l.manifest.systems.iter().position(|x| x.name == s.system) else { continue };
            let run = RunOf { script: s.script, system: system as u32, object: s.object };
            let row = l.stops.and_then(|c| store.get_raw(c, s.object));
            if let (Some(asked), Some(row)) = (noted.get(&run), row) {
                let rows = vec![(pe_world::script::STOPS_NAME.to_string(), row.to_vec())];
                // Where a whole cell's failures were too much, it had run there itself.
                let before = || report.runs.get(&run).map(|o| o.cost).unwrap_or_default();
                let cost = fell.get(&run).copied().unwrap_or_else(before).capped();
                report.runs.insert(run, Outcome { rows, asked: asked.clone(), cost, ..Outcome::default() });
            }
        }
    }
}
