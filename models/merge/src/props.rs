//! The properties the model checks on every input (docs/spec/divergence.md 9.5, P-M1 to P-M8, restated for the
//! single-pass rule the user approved on 2026-11-28), and the examples it must reach.
//!
//! **Independent of the merge** (@world-chunks's review of model v2): this file has its own replay and its own
//! definition of the merged line, written from the rule's text in a different form. merge.rs steps `O` and `W` side by
//! side once; [`definition`] replays `O` alone, then replays `W` whole again and again, each time adding a put-back at
//! the earliest final entry still coming out differently, until none does: the fixpoint the rule describes. The two
//! share only the world's rules (world.rs), the input types, the footprints (used here only to pick the inputs P-M5
//! and P-M6's fast-forward apply to), and the read set and the put-back's copy (world.rs), which are the rule's own
//! inputs: what an entry consults, and pe-world's copy of an object.

use std::collections::{BTreeMap, BTreeSet};

use crate::merge::{
    A, Cell, Detach, Entry, F_M, FB, Id, Input, Merged, Mutation, Read, Returning, Verdict, apply_under,
    closed_witnessed, creates, diff, every_read, footprint, land, land_read, linked, merge, nest_frame, note_gone,
    note_moves, put_back_into, read_set, read_set_in, same_at, settle, tombstone,
};
use crate::world::{Member, OBJS, Obj, Op, Outcome, RETURNER, Reason, World, ancestors, apply, created, slot, step};

/// A property a merge broke on an input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation {
    pub property: &'static str,
    pub detail: String,
}

fn v(property: &'static str, detail: String) -> Violation {
    Violation { property, detail }
}

/// A replay's result.
pub struct Run {
    pub end: World,
    pub states: Vec<World>,
    pub outcomes: BTreeMap<Id, Outcome>,
    /// The state, with the frame's motion so far, just before each entry.
    pub before: BTreeMap<Id, (World, [bool; 2])>,
    /// How many times each id took effect.
    pub applied: BTreeMap<Id, u8>,
    /// At an earlier merge's landing: the state just before it and just after.
    pub landed: Option<(World, World)>,
    /// The joined frames just before the landing (each object's last create or reparent frame).
    pub joined: BTreeMap<Obj, u8>,
    /// The objects this run held at any point before each entry (r14: in `W`, an object `O` never held is `W`-only).
    pub held_before: BTreeMap<Id, BTreeSet<Obj>>,
    /// What the landing's settle step did (P-M12 judges those objects, P-M9 the rest).
    pub settled: crate::merge::Settled,
    /// This copy's own deletes before the landing, each with its frame (the mirror case's tombstones).
    pub gone: BTreeMap<Obj, u8>,
}

/// `(main's state just before the landing, S_A1)`, from main's own line, if the input has a landing.
pub fn landing_states(input: &Input) -> Option<(World, World)> {
    let l = input.landing.as_ref()?;
    let pre = rerun(World::base_at(input.limit), FB, l.frame, &main_finals(input), input).end;
    Some((pre, land(&pre, l)))
}

/// 9.2's `replay(S, E, to)` from frame `from`, in the agreed order under the input's tie bits, after each frame's
/// entries one step. Before each entry of `put_back`, its read set is copied from `o`'s state just before it. At an
/// earlier merge's landing (ahead of its frame's entries) the run takes what merge 1 changed from `S_A1`: what differs
/// between main's own state just before the landing and `S_A1`.
pub fn rerun_with(
    start: World,
    from: u8,
    to: u8,
    entries: &[Entry],
    input: &Input,
    o: Option<&Run>,
    put_back: &BTreeSet<Id>,
) -> Run {
    let mut es = entries.to_vec();
    es.sort_by_key(|e| e.key(input.tie));
    let mut w = start;
    let mut states = vec![w];
    let mut outcomes = BTreeMap::new();
    let mut before = BTreeMap::new();
    let mut applied: BTreeMap<Id, u8> = BTreeMap::new();
    let landing = input.landing.as_ref().filter(|l| (from..to).contains(&l.frame)).and_then(|_| landing_states(input));
    let mut landed = None;
    let mut settled = crate::merge::Settled::default();
    let (mut joined, mut joined_at): (BTreeMap<Obj, u8>, BTreeMap<Obj, u8>) = (BTreeMap::new(), BTreeMap::new());
    let (mut gone, mut gone_at): (BTreeMap<Obj, u8>, BTreeMap<Obj, u8>) = (BTreeMap::new(), BTreeMap::new());
    let mut held: BTreeSet<Obj> = BTreeSet::new();
    let mut held_before = BTreeMap::new();
    for f in from..to {
        held.extend(OBJS.into_iter().filter(|x| w.obj(*x).exists));
        if let (Some(l), Some((main_pre, s_a1))) = (&input.landing, &landing)
            && l.frame == f
        {
            let w_before = w;
            for r in diff(main_pre, s_a1) {
                land_read(&mut w, s_a1, r);
            }
            // The branch record: the sealed originals merge 1 used up go (rule 1; P-M10 checks the refusal side).
            w.sealed &= !(main_pre.sealed & !s_a1.sealed);
            // The objects left under a now-gone parent, and the depth limit (the coordinator's rulings).
            // `O` just before the landing, for the mirror case's witnessed test (this run is `O` without one).
            let o_pre = o.and_then(|o| o.landed.as_ref().map(|(b, _)| *b)).unwrap_or(w_before);
            // The reference reads witnessed-ness from `O` (it lacks the object too), not from a record.
            settled = settle(&mut w, &w_before, l, main_pre, &joined, &gone, &|g| !o_pre.obj(g).exists, Mutation::None);
            joined_at = joined.clone();
            gone_at = gone.clone();
            *states.last_mut().expect("the state at the landing") = w;
            landed = Some((w_before, w));
        }
        let mut moved = [false; 2];
        for e in es.iter().filter(|e| e.stamp == f) {
            held.extend(OBJS.into_iter().filter(|x| w.obj(*x).exists));
            held_before.insert(e.id(), held.clone());
            if put_back.contains(&e.id())
                && let Some((src, src_moved)) = o.and_then(|o| o.before.get(&e.id()))
            {
                let was = w;
                let reads = read_set_in(e, &[src, &w]);
                put_back_into(
                    &mut w,
                    &mut moved,
                    (src, src_moved),
                    &reads,
                    &read_set(e),
                    true,
                    Detach::On,
                    creates(e),
                    &o.map(|o| w_only_at(o, e.id())).unwrap_or_default(),
                );
                note_moves(&was, &w, f, &mut joined);
                note_gone(&was, &w, f, &mut gone);
            }
            before.insert(e.id(), (w, moved));
            let was = w;
            // A put-back entry is applied again under O's verdict (r14).
            let forced =
                if put_back.contains(&e.id()) { o.and_then(|o| o.outcomes.get(&e.id()).copied()) } else { None };
            let outcome = match forced {
                Some(oo) => apply_under(&mut w, e.author, e.op, &mut moved, oo),
                None => apply(&mut w, e.author, e.op, &mut moved),
            };
            outcomes.insert(e.id(), outcome);
            note_moves(&was, &w, f, &mut joined);
            note_gone(&was, &w, f, &mut gone);
            *applied.entry(e.id()).or_default() += 1;
        }
        step(&mut w, input.contact == Some(f), moved);
        states.push(w);
    }
    Run { end: w, states, outcomes, before, applied, landed, joined: joined_at, held_before, settled, gone: gone_at }
}

/// The objects `O`'s run never held before entry `id`: in `W`, those are `W`-only (r14), created by an unwitnessed
/// returning entry.
pub fn w_only_at(o: &Run, id: Id) -> BTreeSet<Obj> {
    let held = o.held_before.get(&id).cloned().unwrap_or_default();
    OBJS.into_iter().filter(|x| !held.contains(x)).collect()
}

pub fn rerun(start: World, from: u8, to: u8, entries: &[Entry], input: &Input) -> Run {
    rerun_with(start, from, to, entries, input, None, &BTreeSet::new())
}

/// Main's applied entries below `F_M`: `E_o` as `Final`, its voids left out.
pub fn main_valid(input: &Input) -> Vec<Entry> {
    input.e_o.iter().filter(|(_, v)| *v == Verdict::Valid).map(|(e, _)| *e).collect()
}

/// Main's final entries below `A`: `E_o`'s applied ones and `E_o2`.
pub fn main_finals(input: &Input) -> Vec<Entry> {
    union(&main_valid(input), &input.e_o2)
}

fn ids(es: &[Entry]) -> BTreeSet<Id> {
    es.iter().map(Entry::id).collect()
}

fn union(a: &[Entry], b: &[Entry]) -> Vec<Entry> {
    let mut v = a.to_vec();
    v.extend(b.iter().filter(|e| !a.iter().any(|x| x.id() == e.id())));
    v
}

/// The returning entries by 9.2's definition: `E_t` minus main's applied entries, by id or through a re-issue link,
/// below `F_M`, in agreed order.
pub fn returning_entries(input: &Input) -> Vec<Entry> {
    let main = ids(&main_valid(input));
    let mut out: Vec<Entry> = Vec::new();
    for e in &input.e_t {
        let reissued = linked(input, e.id()).is_some_and(|l| main.contains(&l));
        if !main.contains(&e.id()) && !reissued && e.stamp < F_M && !out.iter().any(|x| x.id() == e.id()) {
            out.push(*e);
        }
    }
    out.sort_by_key(|e| e.key(input.tie));
    out
}

/// The rule's result, from its text: `O` is main's final entries plus the witnessed returning entries; `W` adds the
/// unwitnessed ones; a final entry whose outcome differs in `W` from `O` is put back and applied again.
pub struct Def {
    pub e_r: Vec<Entry>,
    pub w_t: Vec<Entry>,
    /// `O`'s replay to `A`.
    pub o: Run,
    /// `W`'s replay to `A`, with the put-backs.
    pub w: Run,
    pub put_backs: BTreeSet<Id>,
    /// The returning entries' outcomes, and `AfterMergePoint` for those at or above `F_M`.
    pub returning: BTreeMap<Id, Returning>,
}

pub fn definition(input: &Input) -> Def {
    let main = ids(&main_valid(input));
    let mut returning = BTreeMap::new();
    for e in &input.e_t {
        if main.contains(&e.id()) {
            continue;
        }
        if let Some(l) = linked(input, e.id()).filter(|l| main.contains(l)) {
            returning.insert(e.id(), Returning::Reissued(l));
        } else if e.stamp >= F_M {
            returning.insert(e.id(), Returning::AfterMergePoint);
        }
    }
    let e_r = returning_entries(input);
    // The witnessed set closed per author (r14).
    let closed = closed_witnessed(&e_r, &input.witnessed, input.tie, Mutation::None);
    let w_t: Vec<Entry> = e_r.iter().filter(|e| closed.contains(&e.id())).copied().collect();
    let mut finals = main_finals(input);
    finals.sort_by_key(|e| e.key(input.tie));
    let base = World::base_at(input.limit);
    let o = rerun(base, FB, A, &union(&finals, &w_t), input);
    let w_entries = union(&finals, &e_r);
    // The entries pinned to O's outcome: the final ones and the witnessed returning ones (9.3).
    let mut pinned = union(&finals, &w_t);
    pinned.sort_by_key(|e| e.key(input.tie));
    let mut put_backs: BTreeSet<Id> = BTreeSet::new();
    let w = loop {
        let w = rerun_with(base, FB, A, &w_entries, input, Some(&o), &put_backs);
        match pinned
            .iter()
            .map(Entry::id)
            .find(|id| !put_backs.contains(id) && w.outcomes.get(id) != o.outcomes.get(id))
        {
            Some(id) => {
                put_backs.insert(id);
            }
            None => break w,
        }
    };
    for e in &e_r {
        let r = match w.outcomes.get(&e.id()) {
            Some(Outcome::Refused(r)) => Returning::Refused(*r),
            Some(o) => Returning::MergedIn(*o),
            None => continue,
        };
        returning.insert(e.id(), r);
    }
    Def { e_r, w_t, o, w, put_backs, returning }
}

/// The same input with every list reversed: the arrival order of entries, witness statements and `M` changes.
pub fn reversed(input: &Input) -> Input {
    let mut r = input.clone();
    r.e_o.reverse();
    r.e_o2.reverse();
    r.e_t.reverse();
    r.witnessed.reverse();
    r
}

fn same_result(a: &Merged, b: &Merged) -> bool {
    a.s1 == b.s1
        && a.adm == b.adm
        && a.returning == b.returning
        && a.put_backs == b.put_backs
        && a.overridden == b.overridden
        && a.line == b.line
        && a.landing == b.landing
}

/// The cells a put-back's read covers: an object's, an admin bit's (`Cell::Admins`) or the settings row's. A body's
/// read is its motion too, the domain cell, which an earlier entry's contact can have written. The toy has one domain
/// cell for all motion, so this over-approximates: any contact anywhere meets any body's read (the engine's
/// equivalent is per body).
fn read_cells(r: &Read) -> Vec<Cell> {
    match r {
        Read::Obj(o) if o.body().is_some() => vec![Cell::Meta(*o), Cell::Domain],
        Read::Obj(o) => vec![Cell::Meta(*o)],
        Read::Admin(_) => vec![Cell::Admins],
        Read::G => vec![Cell::Domain],
    }
}

fn touches(a: &Entry, b: &Entry) -> bool {
    let fb = footprint(b);
    footprint(a).iter().any(|c| fb.contains(c))
}

/// Every property's violations by the merge under `m` on `input`.
pub fn check(input: &Input, m: Mutation) -> Vec<Violation> {
    let got = merge(input, m);
    let mut out = Vec::new();
    let tie = input.tie;
    let base = World::base_at(input.limit);
    let d = definition(input);
    let e_r = &d.e_r;
    // The witnessed set as the rule closes it (r14).
    let closed = closed_witnessed(e_r, &input.witnessed, tie, Mutation::None);
    let witnessed = |e: &Entry| closed.contains(&e.id());
    let valid = main_valid(input);
    let finals = main_finals(input);
    let main_ids = ids(&valid);
    let main_line = rerun(base, FB, A, &finals, input);

    // P-M10, the branch record in a two-merge (the coordinator's rule): merge 2 is refused exactly when merge 1's
    // landing changed the key-1 row (a branch seen by one side), never because the pass missed a `Branch` main took
    // in the gap; otherwise, just after the landing, `W` holds `S_A1`'s record (the sealed rows merge 1 used up gone),
    // and the landing's own check holds.
    if let Some((pre, s_a1)) = landing_states(input) {
        let real = pre.branch != s_a1.branch;
        if got.refused_branch != real {
            out.push(v(
                "P-M10",
                format!(
                    "refused {} with key-1 {} before A1 and {} in S_A1",
                    got.refused_branch, pre.branch, s_a1.branch
                ),
            ));
        }
        if got.engine_error {
            out.push(v("P-M10", "O's branch record differs from S_A1's after the landing".into()));
        }
        if !got.refused_branch
            && let Some(rep) = &got.landing
            && (rep.w_after.branch, rep.w_after.sealed) != (s_a1.branch, s_a1.sealed)
        {
            out.push(v(
                "P-M10",
                format!(
                    "W's record ({}, {:#b}) after A1, S_A1's ({}, {:#b})",
                    rep.w_after.branch, rep.w_after.sealed, s_a1.branch, s_a1.sealed
                ),
            ));
        }
        if got.refused_branch {
            // A refused merge has no merged line to check.
            return out;
        }
    }

    // P-M1: the merge's outcomes, put-backs, S_1, S_A and overrides are the definition's.
    for (id, r) in &d.returning {
        if got.returning.get(id) != Some(r) {
            out.push(v("P-M1", format!("{id:?}: {:?}, the definition's {r:?}", got.returning.get(id))));
        }
    }
    let got_pb: BTreeSet<Id> = got.put_backs.iter().map(|p| p.entry).collect();
    if got_pb != d.put_backs {
        out.push(v("P-M1", format!("put-backs {got_pb:?}, the definition's {:?}", d.put_backs)));
    }
    if got.s1 != d.w.states[usize::from(F_M)] {
        out.push(v(
            "P-M1",
            format!("S_1 {:?} differs from the definition's {:?}", got.s1, d.w.states[usize::from(F_M)]),
        ));
    }
    if got.line.last() != Some(&d.w.end) {
        out.push(v("P-M1", format!("S_A {:?} differs from the definition's {:?}", got.line.last(), d.w.end)));
    }
    let overridden: BTreeSet<Id> =
        finals.iter().map(Entry::id).filter(|id| d.o.outcomes.get(id) != main_line.outcomes.get(id)).collect();
    if got.overridden != overridden {
        out.push(v("P-M1", format!("overridden {:?}, the definition's {overridden:?}", got.overridden)));
    }

    // P-M2: the same result whatever the arrival order.
    let again = merge(&reversed(input), m);
    if !same_result(&got, &again) {
        out.push(v("P-M2", "the result depends on the arrival order".into()));
    }

    // P-M3: no state below A changes; the merged line is main's own below A.
    for f in 0..usize::from(A) {
        if got.line.get(f) != main_line.states.get(f) {
            out.push(v("P-M3", format!("frame {f} changed below A")));
            break;
        }
    }

    // P-M4, no final outcome changes but by a witnessed entry: every final entry below A comes out in the merged line
    // as in O (the line as it happened, with the witnessed returning entries), and each final entry O changes from
    // main's own line has a witnessed returning entry before it.
    for e in &finals {
        let want = d.o.outcomes.get(&e.id());
        if got.finals_w.get(&e.id()) != want {
            out.push(v("P-M4", format!("final {:?}: {:?} in W, {want:?} in O", e.id(), got.finals_w.get(&e.id()))));
        }
    }
    // A witnessed returning entry is pinned to O's outcome too (9.3, the coordinator's ruling).
    for e in &d.w_t {
        let want = d.o.outcomes.get(&e.id());
        let got_w = match got.returning.get(&e.id()) {
            Some(Returning::MergedIn(o)) => Some(*o),
            Some(Returning::Refused(r)) => Some(Outcome::Refused(*r)),
            _ => None,
        };
        if got_w.as_ref() != want {
            out.push(v("P-M4", format!("witnessed {:?}: {got_w:?} in W, {want:?} in O", e.id())));
        }
    }
    for id in &got.overridden {
        let Some(e) = finals.iter().find(|e| e.id() == *id) else { continue };
        if !d.w_t.iter().any(|w| w.key(tie) < e.key(tie)) {
            out.push(v("P-M4", format!("final {id:?} overridden with no witnessed returning entry before it")));
        }
    }

    // P-M5: the user's delete rule for witnessed entries: a delete before an add-on orphans an object add-on (created
    // under, or reparented to, the object) and refuses a component add-on; after, it destroys them. Checked where the
    // two (and, for a reparent, the create of the object it moves) are the only entries touching them. An object an
    // earlier merge's landing changed is merge 1's, whatever the returner's delete did to it (P-M9 checks those, and
    // that the returner is told).
    let landed: Vec<Read> = landing_states(input).map_or(vec![], |(pre, s_a1)| diff(&pre, &s_a1));
    for d_e in e_r.iter().filter(|x| witnessed(x)) {
        let Op::Delete(o) = d_e.op else { continue };
        for e in &valid {
            if e.author == RETURNER || !matches!(e.op, Op::Create(x) | Op::Attach(x) | Op::Reparent(x) if x == o) {
                continue;
            }
            // A reparent moves main's `C`: it needs the create of `C` under another object, before it.
            let creator = valid.iter().find(|x| {
                matches!(e.op, Op::Reparent(_))
                    && matches!(x.op, Op::Create(u) if u != o && !created(u))
                    && x.key(tie) < e.key(tie)
            });
            if matches!(e.op, Op::Reparent(_)) && creator.is_none() {
                continue;
            }
            let skip: Vec<Id> = [Some(d_e.id()), Some(e.id()), creator.map(Entry::id)].into_iter().flatten().collect();
            let others = input
                .e_o
                .iter()
                .map(|(x, _)| x)
                .chain(input.e_o2.iter())
                .chain(e_r.iter())
                .filter(|x| !skip.contains(&x.id()))
                .any(|x| touches(x, e) || touches(x, d_e));
            if others || [o, slot(e.author)].iter().any(|x| landed.contains(&Read::Obj(*x))) {
                continue;
            }
            let o_e = got.finals_w.get(&e.id()).copied();
            let ok = if d_e.key(tie) < e.key(tie) {
                match e.op {
                    Op::Attach(_) => o_e == Some(Outcome::Refused(Reason::Gone)),
                    _ => o_e == Some(Outcome::Orphaned),
                }
            } else {
                match e.op {
                    Op::Attach(_) => !got.s1.obj(o).exists,
                    _ => !got.s1.obj(Obj::C).exists,
                }
            };
            if !ok {
                out.push(v("P-M5", format!("delete {:?} vs add-on {:?}: {o_e:?}", d_e.id(), e.id())));
            }
        }
    }

    // P-M15, existence from O (r14): of the objects created in the gap, a put-back removes from W only the one its
    // entry creates (the `Exists` collision); every other one it read keeps its records.
    let all: Vec<Entry> =
        input.e_o.iter().map(|(e, _)| *e).chain(input.e_o2.iter().copied()).chain(input.e_t.iter().copied()).collect();
    for p in &got.put_backs {
        let made = all.iter().find(|e| e.id() == p.entry).and_then(creates);
        for x in p.removed.iter().filter(|x| Some(**x) != made && w_only_at(&d.o, p.entry).contains(*x)) {
            out.push(v("P-M15", format!("the put-back of {:?} removed {x:?}, which it doesn't create", p.entry)));
        }
    }

    // P-M6, the returner keeps every action: every returning entry has an outcome and is applied in the merged line;
    // one whose footprint no final entry shares, and whose earlier overlapping returning entries are applied, comes out
    // as it did in theirs (fast-forward).
    for e in e_r {
        if !matches!(got.returning.get(&e.id()), Some(Returning::MergedIn(_) | Returning::Refused(_))) {
            out.push(v("P-M6", format!("returning {:?}: {:?}, not applied", e.id(), got.returning.get(&e.id()))));
        }
    }
    let t_run = rerun(base, FB, F_M, &input.e_t, input);
    // An entry at or after an earlier merge's landing whose reads or footprint meet merge 1's changes (which are no
    // entry) is P-M9's; any other one still fast-forwards.
    // What the landing changed in W: merge 1's diff, and what its settle step then did (the mirror case's put-back of
    // an object the returner deleted included).
    let landing_diff = landing_states(input).map(|(pre, s_a1)| {
        let st = &d.w.settled;
        let mut changed = diff(&pre, &s_a1);
        for o in st.orphaned.iter().chain(&st.destroyed).chain(&st.detached).chain(&st.restored) {
            if !changed.contains(&Read::Obj(*o)) {
                changed.push(Read::Obj(*o));
            }
        }
        (changed, pre, s_a1)
    });
    let after_landing = |e: &Entry| {
        input.landing.as_ref().is_some_and(|l| e.stamp >= l.frame)
            && landing_diff.as_ref().is_some_and(|(changed, pre, s_a1)| {
                let cells: Vec<Cell> = changed
                    .iter()
                    .map(|r| match r {
                        Read::Obj(o) => Cell::Meta(*o),
                        Read::Admin(_) => Cell::Admins,
                        Read::G => Cell::Domain,
                    })
                    .collect();
                read_set_in(e, &[pre, s_a1]).iter().any(|r| changed.contains(r))
                    || footprint(e).iter().any(|c| cells.contains(c))
            })
    };
    // Through a landing's nest, an entry also reads the chain above what it creates under or moves: a final add-on
    // under the nested X reads P (its put-back copies P back), so it shares P with a returning entry on P.
    let struct_meets = |a: &Entry, b: &Entry| {
        landing_diff.as_ref().is_some_and(|(_, pre, s_a1)| {
            let fb = footprint(b);
            read_set_in(a, &[pre, s_a1]).iter().any(|r| matches!(r, Read::Obj(o) if fb.contains(&Cell::Meta(*o))))
        })
    };
    // r14's narrow exception: a witnessed entry pinned to O's outcome, whose put-back undid what an earlier unwitnessed
    // returning entry of another author wrote (that one yields, as to a final entry, and is told), is P-M4's and
    // P-M1's, not the fast-forward's.
    // `x` is the earlier unwitnessed entry such a put-back of `e` undid.
    let undid = |e: &Entry, x: &Entry| {
        witnessed(e)
            && !witnessed(x)
            && x.author != e.author
            && x.key(tie) < e.key(tie)
            && got.put_backs.iter().filter(|p| p.entry == e.id()).any(|p| {
                let fx = footprint(x);
                p.reads.iter().flat_map(read_cells).any(|c| fx.contains(&c))
            })
    };
    let yields_to_pin = |e: &Entry| e_r.iter().any(|x| undid(e, x));
    // An entry the pin undid no longer stands as in theirs, so a later entry that overlaps it doesn't fast-forward
    // either (it sees the pinned entry's outcome, as after a final entry): the exception's consequence, not a widening.
    // The cells the pin's put-back copied where it undid `x` (@design-reviewer's N1): only those can change a later
    // entry's outcome, so only a later entry meeting them is the pin's.
    let undone_cells = |x: &Entry| -> Vec<Cell> {
        e_r.iter()
            .filter(|e| undid(e, x))
            .flat_map(|e| got.put_backs.iter().filter(move |p| p.entry == e.id()))
            .flat_map(|p| p.reads.iter().flat_map(read_cells))
            .collect()
    };
    for e in e_r.iter().filter(|e| !after_landing(e) && !yields_to_pin(e)) {
        let alone = !finals.iter().any(|x| touches(x, e) || struct_meets(x, e) || struct_meets(e, x));
        let earlier_ok = e_r
            .iter()
            .filter(|x| x.key(tie) < e.key(tie) && touches(x, e))
            .all(|x| got.adm.contains(&x.id()) && !undone_cells(x).iter().any(|c| footprint(e).contains(c)));
        let received_ok =
            input.e_t.iter().all(|x| !touches(x, e) || x.id() == e.id() || e_r.iter().any(|y| y.id() == x.id()));
        if alone && earlier_ok && received_ok {
            let want = t_run.outcomes.get(&e.id()).copied();
            let ok = match (got.returning.get(&e.id()), want) {
                (Some(Returning::MergedIn(o)), Some(w)) => *o == w,
                (Some(Returning::Refused(r)), Some(w)) => Outcome::Refused(*r) == w,
                _ => false,
            };
            if !ok {
                out.push(v(
                    "P-M6",
                    format!("fast-forward {:?}: {:?}, theirs {want:?}", e.id(), got.returning.get(&e.id())),
                ));
            }
        }
    }

    // P-M7: every entry takes effect at most once; a second merge naming entries already merged in has nothing to
    // merge, and, where the first had no put-back, the same S_1.
    for (id, n) in &got.applied {
        if *n > 1 {
            out.push(v("P-M7", format!("{id:?} took effect {n} times")));
        }
    }
    for (r, o) in &input.reissues {
        let n = got.applied.get(r).copied().unwrap_or(0) + got.applied.get(o).copied().unwrap_or(0);
        if n > 1 {
            out.push(v("P-M7", format!("{o:?} and its re-issue {r:?} took effect {n} times")));
        }
    }
    // The second merge counts the merged entries as main's at their stamps, which rewrites main's line before an earlier
    // merge's landing (and so merge 1's own input): it is checked only without one.
    if m == Mutation::None && input.landing.is_none() {
        let mut second = input.clone();
        for e in e_r.iter().filter(|e| got.adm.contains(&e.id())) {
            second.e_o.push((*e, Verdict::Valid));
        }
        second.e_t.retain(|e| got.adm.contains(&e.id()) || main_ids.contains(&e.id()));
        let again = merge(&second, m);
        if !again.adm.is_empty() || !again.put_backs.is_empty() || (got.put_backs.is_empty() && again.s1 != got.s1) {
            out.push(v("P-M7", "a second merge of the same entries changed something".into()));
        }
    }

    // P-M8 (9.6, an automatic merge): base's admins, plus additions on either side, minus removals on either side,
    // where they take effect in the merged line; an add and a remove of one member are decided by the ordinary order
    // (P-M1 checks those), and a member whose admin bit a put-back restored is the put-back's (P-M4 checks those), or
    // an earlier merge's landing changed is merge 1's (P-M9 checks those).
    let landed_bits: Vec<Read> = landing_states(input).map_or(vec![], |(pre, s_a1)| diff(&pre, &s_a1));
    let restored: BTreeSet<Member> = got
        .put_backs
        .iter()
        .flat_map(|p| p.reads.iter())
        .chain(landed_bits.iter())
        .filter_map(|r| if let Read::Admin(a) = r { Some(*a) } else { None })
        .collect();
    let in_merge = union(&valid, &e_r.iter().filter(|e| got.adm.contains(&e.id())).copied().collect::<Vec<_>>());
    let took = |x: &Entry| {
        got.finals_w.get(&x.id()) == Some(&Outcome::Applied)
            || got.returning.get(&x.id()) == Some(&Returning::MergedIn(Outcome::Applied))
    };
    for i in 0..8u8 {
        if restored.contains(&i) {
            continue;
        }
        let adds = in_merge.iter().any(|x| x.op == Op::AddAdmin(i) && took(x));
        let removes = in_merge.iter().any(|x| x.op == Op::RemoveAdmin(i) && took(x));
        let want = match (adds, removes) {
            (false, false) => base.admins & (1 << i) != 0,
            (true, false) => true,
            (false, true) => false,
            (true, true) => continue,
        };
        if (got.s1.admins & (1 << i) != 0) != want {
            out.push(v("P-M8", format!("admin {i}: {:#b}, 9.6 says {want}", got.s1.admins)));
        }
    }

    landing_props(input, &got, &d, &mut out);
    pm13(input, &got, &mut out);

    // P-M11, well-formed worlds (world-chunks' v4 review, M1; the coordinator wants it under either rule): in the
    // merged line, and in `W` just after an earlier merge's landing (the definition's and the merge's), no existing
    // object sits under a gone parent, and none is deeper than the limit. No rule makes either state.
    let mut worlds: Vec<(&str, &World)> = vec![("S_1", &got.s1)];
    if let Some((_, a)) = &d.w.landed {
        worlds.push(("definition's W after A1", a));
    }
    if let Some(rep) = &got.landing {
        worlds.push(("merge's W after A1", &rep.w_after));
    }
    // Edge 3: an object a put-back left past the limit, because only kept objects would qualify, is legal when the
    // put-back reports it in `too_deep` (pe-world's `PutBack::too_deep`; DEPTH_LIMIT_MAX is pe-world's to test).
    let reported: BTreeSet<Obj> = got.put_backs.iter().flat_map(|p| p.too_deep.iter().copied()).collect();
    for (who, w) in worlds {
        for problem in ill_formed(w) {
            let excused = who == "S_1"
                && reported.iter().any(|o| problem == format!("{o:?} at depth {}", ancestors(w, *o).len()));
            if !excused {
                out.push(v("P-M11", format!("{who}: {problem}")));
            }
        }
    }
    out
}

/// What makes `w` a world no rule produces: an existing object under a gone parent, or one below the depth limit.
pub fn ill_formed(w: &World) -> Vec<String> {
    let mut out = Vec::new();
    for o in OBJS.into_iter().filter(|o| w.obj(*o).exists) {
        if let Some(p) = w.obj(o).parent
            && !w.obj(p).exists
        {
            out.push(format!("{o:?} under gone {p:?}"));
        }
        if ancestors(w, o).len() > usize::from(w.limit) {
            out.push(format!("{o:?} at depth {}", ancestors(w, o).len()));
        }
    }
    out
}

/// The examples the model must reach, each a predicate on an input and its unmutated merge.
pub type Example = fn(&Input, &Merged) -> bool;

fn unwitnessed_kept(i: &Input, m: &Merged, e: &Entry) -> bool {
    !i.witnessed.contains(&e.id()) && matches!(m.returning.get(&e.id()), Some(Returning::MergedIn(_)))
}

fn put_back(m: &Merged, x: &Entry) -> bool {
    m.put_backs.iter().any(|p| p.entry == x.id())
}

pub const EXAMPLES: &[(&str, Example)] = &[
    // Edge 3 (the coordinator's ruling): a diagnostic, not a requirement; "NOT reached" means the toy
    // can't make it, and `DropTooDeep` then has nothing to break.
    ("diagnostic, edge 3: a put-back leaves a kept object's part past the limit, reported in too_deep", |_, m| {
        m.put_backs.iter().any(|p| !p.too_deep.is_empty())
    }),
    ("the returner's object under X, which made a final NestX TooDeep in W only, is detached (r8)", |_, m| {
        m.put_backs.iter().any(|p| !p.detached.is_empty() && m.finals_w.get(&p.entry) == Some(&Outcome::Applied))
    }),
    ("a final grab the returner's earlier grab blocked is put back", |i, m| {
        returning_entries(i).iter().any(|e| {
            let Op::Grab(o) = e.op else { return false };
            m.returning.get(&e.id()) == Some(&Returning::MergedIn(Outcome::Granted))
                && !i.witnessed.contains(&e.id())
                && i.e_o.iter().any(|(x, v)| {
                    *v == Verdict::Valid && x.op == Op::Grab(o) && x.key(i.tie) > e.key(i.tie) && put_back(m, x)
                })
        })
    }),
    ("an object the returner deleted that main later edited is brought back", |i, m| {
        returning_entries(i).iter().any(|e| {
            let Op::Delete(o) = e.op else { return false };
            m.returning.get(&e.id()) == Some(&Returning::MergedIn(Outcome::Applied))
                && !i.witnessed.contains(&e.id())
                && i.e_o.iter().any(|(x, v)| {
                    *v == Verdict::Valid
                        && x.key(i.tie) > e.key(i.tie)
                        && matches!(x.op, Op::Write(t, _) if t == o)
                        && put_back(m, x)
                })
                && m.s1.obj(o).exists
        })
    }),
    ("a final grab of a ball the returner's push moved by contact is put back", |i, m| {
        i.contact.is_some()
            && returning_entries(i).iter().any(|e| matches!(e.op, Op::Write(Obj::X, 1)) && unwitnessed_kept(i, m, e))
            && i.e_o.iter().all(|(x, _)| !matches!(x.op, Op::Write(..) | Op::WriteIf(..)))
            && i.e_o.iter().any(|(x, v)| *v == Verdict::Valid && x.op == Op::Grab(Obj::P) && put_back(m, x))
    }),
    ("the returner keeps its later actions past a put-back it caused", |i, m| {
        let r = returning_entries(i);
        m.put_backs.iter().any(|p| {
            p.cause.is_some_and(|c| {
                r.iter().any(|b| b.author == c.0 && b.seq > c.1 && unwitnessed_kept(i, m, b) && b.stamp >= p.frame)
            })
        })
    }),
    ("a witnessed earlier delete orphans main's later add-on", |i, m| {
        returning_entries(i).iter().any(|d| {
            let Op::Delete(o) = d.op else { return false };
            i.witnessed.contains(&d.id())
                && m.adm.contains(&d.id())
                && i.e_o.iter().any(|(x, _)| {
                    x.key(i.tie) > d.key(i.tie) && x.op == Op::Create(o) && m.overridden.contains(&x.id())
                })
                && m.s1.obj(Obj::C).exists
                && m.s1.obj(Obj::C).parent.is_none()
        })
    }),
    ("a witnessed earlier delete orphans main's later reparent", |i, m| {
        returning_entries(i).iter().any(|d| {
            let Op::Delete(o) = d.op else { return false };
            i.witnessed.contains(&d.id())
                && m.adm.contains(&d.id())
                && i.e_o.iter().any(|(x, _)| {
                    x.key(i.tie) > d.key(i.tie) && x.op == Op::Reparent(o) && m.overridden.contains(&x.id())
                })
                && m.s1.obj(Obj::C).exists
                && m.s1.obj(Obj::C).parent.is_none()
        })
    }),
    ("a returning entry main voided as Late is merged in", |i, m| {
        i.e_o.iter().any(|(x, v)| {
            *v == Verdict::Late
                && i.e_t.iter().any(|t| t.id() == x.id())
                && matches!(m.returning.get(&x.id()), Some(Returning::MergedIn(_)))
        })
    }),
    ("a returning write to an object main never touched is kept", |i, m| {
        returning_entries(i).iter().any(|e| {
            let Op::Write(o, val) = e.op else { return false };
            i.e_o.iter().all(|(x, _)| !touches(x, e))
                && matches!(m.returning.get(&e.id()), Some(Returning::MergedIn(_)))
                && m.s1.obj(o).field == val
        })
    }),
    ("an entry both lines hold is applied once", |i, m| {
        i.e_o.iter().any(|(x, v)| {
            *v == Verdict::Valid
                && matches!(x.op, Op::Create(_))
                && i.e_t.iter().any(|t| t.id() == x.id())
                && m.applied.get(&x.id()) == Some(&1)
        })
    }),
    ("a returning create and a final create both stand", |i, m| {
        returning_entries(i).iter().any(|e| {
            matches!(e.op, Op::Create(_))
                && i.e_o.iter().any(|(x, v)| *v == Verdict::Valid && matches!(x.op, Op::Create(_)))
                && matches!(m.returning.get(&e.id()), Some(Returning::MergedIn(Outcome::Applied)))
                && m.s1.obj(Obj::C).exists
                && m.s1.obj(Obj::D).exists
        })
    }),
    ("a witnessed returning grab ranked first at a final grab's stamp wins it", |i, m| {
        returning_entries(i).iter().any(|e| {
            matches!(e.op, Op::Grab(_))
                && i.witnessed.contains(&e.id())
                && i.tie & (1 << e.stamp) != 0
                && i.e_o.iter().any(|(x, v)| {
                    *v == Verdict::Valid && x.op == e.op && x.stamp == e.stamp && m.overridden.contains(&x.id())
                })
                && matches!(m.returning.get(&e.id()), Some(Returning::MergedIn(Outcome::Granted)))
        })
    }),
    ("a returning removal of an admin who then acts is put back", |i, m| {
        returning_entries(i).iter().any(|e| {
            let Op::RemoveAdmin(a) = e.op else { return false };
            unwitnessed_kept(i, m, e)
                && i.e_o.iter().any(|(x, v)| {
                    *v == Verdict::Valid
                        && x.author == a
                        && matches!(x.op, Op::AddAdmin(_) | Op::RemoveAdmin(_))
                        && x.key(i.tie) > e.key(i.tie)
                        && m.put_backs.iter().any(|p| p.entry == x.id() && p.reads.contains(&Read::Admin(a)))
                })
        })
    }),
    ("a returning removal against main's addition of one member is decided by order", |i, m| {
        returning_entries(i).iter().any(|e| {
            let Op::RemoveAdmin(a) = e.op else { return false };
            i.e_o.iter().any(|(x, v)| *v == Verdict::Valid && x.op == Op::AddAdmin(a) && x.key(i.tie) < e.key(i.tie))
                && matches!(m.returning.get(&e.id()), Some(Returning::MergedIn(Outcome::Applied)))
                && m.s1.admins & (1 << a) == 0
        })
    }),
];

/// P-M9, an earlier merge's landing inside the gap (the coordinator's two-merge ruling): in `W` just after it, each
/// object and row merge 1 changed (main's own state before the landing against `S_A1`) is `S_A1`'s; every other one
/// is as `W` had it just before, the returner's work kept, witnessed or not; and the returner is told exactly where
/// both changed one (its `W` differs there from main's state just before). Of an object the settle step then orphaned
/// or detached, only its parent link is P-M12's (or P-M13's); the rest of its state is held as above. A destroyed one
/// is P-M12's, and one the mirror case restored must be `S_A1`'s (@world-chunks' M1).
/// Checked on the definition's `W` and on the merge's report.
fn landing_props(input: &Input, got: &Merged, d: &Def, out: &mut Vec<Violation>) {
    let Some((main_pre, s_a1)) = landing_states(input) else { return };
    let changed = diff(&main_pre, &s_a1);
    let mut check = |who: &str, before: &World, after: &World, st: &crate::merge::Settled| {
        for r in every_read() {
            let obj = if let Read::Obj(o) = r { Some(o) } else { None };
            if obj.is_some_and(|o| st.destroyed.contains(&o)) {
                continue;
            }
            if let Some(o) = obj.filter(|o| st.restored.contains(o)) {
                if !same_at(after, &s_a1, r) {
                    out.push(v("P-M9", format!("{who}: the restored {o:?} isn't S_A1's")));
                }
                continue;
            }
            let want = if changed.contains(&r) { &s_a1 } else { before };
            let rooted = obj.is_some_and(|o| st.orphaned.contains(&o) || st.detached.contains(&o));
            let ok = match obj {
                Some(o) if rooted => same_but_parent(after, want, o),
                _ => same_at(after, want, r),
            };
            if !ok && changed.contains(&r) {
                out.push(v("P-M9", format!("{who}: merge 1's {r:?} doesn't stand")));
            } else if !ok {
                out.push(v("P-M9", format!("{who}: {r:?}, which merge 1 didn't change, lost the returner's version")));
            }
        }
    };
    match (&d.w.landed, &got.landing) {
        (Some((b, a)), Some(rep)) => {
            check("definition", b, a, &d.w.settled);
            check("merge", &rep.w_before, &rep.w_after, &rep.settled);
            let told: Vec<Read> = changed.iter().filter(|r| !same_at(b, &main_pre, **r)).copied().collect();
            if rep.clobbered != told {
                out.push(v("P-M9", format!("the returner is told {:?}, not {told:?}", rep.clobbered)));
            }
        }
        _ => out.push(v("P-M9", "a landing in the gap isn't reported".into())),
    }
    pm12(input, got, d, &main_pre, out);
}

/// Whether `a` and `b` agree on `o`, its parent link aside.
fn same_but_parent(a: &World, b: &World, o: Obj) -> bool {
    let mut x = *a.obj(o);
    x.parent = b.obj(o).parent;
    x == *b.obj(o) && o.body().is_none_or(|i| a.pos[i] == b.pos[i])
}

/// P-M13, which object a depth detach takes (@world-chunks' M2; 9.2's depth variant and 9.3's put-back one): never
/// one the copy itself moved. A put-back's detached object is `W`-only, or its parent in `W` just after the copies
/// isn't its parent in `O` (this holds for its other detaches too: ruling A's tops are `W`-only, and a copied
/// removal's children had a parent `O` lacks). A landing's depth-detached object kept its own parent through the
/// landing's put-back and sits below an object whose parent it changed (the toy has no hands or bodies, so every
/// object the landing detaches is a depth one).
fn pm13(input: &Input, got: &Merged, out: &mut Vec<Violation>) {
    for p in &got.put_backs {
        for (t, w_parent, o_parent) in &p.detach_facts {
            if *o_parent == Some(*w_parent) {
                out.push(v(
                    "P-M13",
                    format!("put-back of {:?}: detached {t:?}, whose parent W shares with O", p.entry),
                ));
            }
        }
    }
    let (Some(l), Some(rep), Some((pre, _))) = (&input.landing, &got.landing, landing_states(input)) else { return };
    let s_a1 = land(&pre, l);
    let mut pb = rep.w_before;
    for r in diff(&pre, &s_a1) {
        land_read(&mut pb, &s_a1, r);
    }
    for &t in &rep.settled.detached {
        let own = pb.obj(t).parent == rep.w_before.obj(t).parent;
        let below = ancestors(&pb, t).iter().any(|q| pb.obj(*q).parent != rep.w_before.obj(*q).parent);
        if !(own && below) {
            out.push(v("P-M13", format!("the landing detached {t:?}, not the topmost object below one it moved")));
        }
    }
}

/// P-M12, the landing's deleted-parent rule (the coordinator's rulings), on the merge's report against the
/// definition's joined frames: after the put-back alone, every
/// object `W` holds under a now-gone parent is destroyed exactly when it joined (the latest create or reparent along its
/// chain up to the nearest gone ancestor) before that ancestor's tombstone frame, and is no body; every kept one whose
/// parent is gone or destroyed is a root; and the report names exactly those.
fn pm12(input: &Input, got: &Merged, d: &Def, pre: &World, out: &mut Vec<Violation>) {
    let (Some(l), Some(rep)) = (&input.landing, &got.landing) else { return };
    let s_a1 = land(pre, l);
    let mut pb = rep.w_before;
    for r in diff(pre, &s_a1) {
        land_read(&mut pb, &s_a1, r);
    }
    // The mirror case, written out again: X under an object the returner deleted, which S_A1 has.
    let mut frames_of = d.w.joined.clone();
    let mut stone_of: BTreeMap<Obj, u8> = BTreeMap::new();
    let mut want_restored: Vec<Obj> = Vec::new();
    if let (Some(n), Some(g)) = (
        nest_frame(l),
        pb.obj(Obj::X).parent.filter(|g| pb.obj(Obj::X).exists && !pb.obj(*g).exists && s_a1.obj(*g).exists),
    ) {
        let witnessed = d.o.landed.as_ref().is_some_and(|(o_pre, _)| !o_pre.obj(g).exists);
        match (n, d.w.gone.get(&g)) {
            (Some(n), Some(&s)) if s <= n && !witnessed => {
                want_restored.push(g);
                land_read(&mut pb, &s_a1, Read::Obj(g));
            }
            (Some(n), Some(&s)) => {
                frames_of.insert(Obj::X, n);
                stone_of.insert(g, s);
            }
            _ => {
                frames_of.remove(&Obj::X);
            }
        }
    }
    if rep.settled.restored != want_restored {
        out.push(v(
            "P-M12",
            format!("the landing puts back {:?}, the rule says {want_restored:?}", rep.settled.restored),
        ));
    }
    let mut want_gone: Vec<Obj> = Vec::new();
    let mut hang: Vec<Obj> = Vec::new();
    for o in OBJS.into_iter().filter(|o| pb.obj(*o).exists) {
        // The nearest gone ancestor, written out again here.
        let (mut at, mut chain) = (o, vec![o]);
        while let Some(p) = pb.obj(at).parent.filter(|p| !chain.contains(p)) {
            if !pb.obj(p).exists {
                hang.push(o);
                let frames = chain.iter().filter_map(|x| frames_of.get(x)).max();
                let stone = tombstone(l, pre, p).flatten().or_else(|| stone_of.get(&p).copied());
                if !o.placed_by_logic() && matches!((stone, frames), (Some(s), Some(j)) if *j < s) {
                    want_gone.push(o);
                }
                break;
            }
            chain.push(p);
            at = p;
        }
    }
    for &o in &hang {
        let gone = !rep.w_after.obj(o).exists;
        if gone != want_gone.contains(&o) {
            out.push(v(
                "P-M12",
                format!("{o:?} {} by the landing, the rule says otherwise", if gone { "destroyed" } else { "kept" }),
            ));
        }
        let p = pb.obj(o).parent.expect("hangs");
        let top = !pb.obj(p).exists || want_gone.contains(&p);
        if !gone && top && rep.w_after.obj(o).parent.is_some() {
            out.push(v("P-M12", format!("{o:?}, the top of a kept part, isn't a root")));
        }
    }
    let mut told = rep.settled.destroyed.clone();
    told.sort();
    if told != want_gone {
        out.push(v("P-M12", format!("the returner is told {told:?} destroyed, not {want_gone:?}")));
    }
}

/// Which property each control must break.
pub fn expected(m: Mutation) -> &'static [&'static str] {
    match m {
        Mutation::None | Mutation::LooseOutcomes => &[],
        Mutation::NoBranchReplay | Mutation::KeepUsedUp => &["P-M10"],
        Mutation::LandingNoSettle => &["P-M11"],
        Mutation::DropTooDeep => &["P-M11"],
        Mutation::SettleAlwaysOrphan | Mutation::SettleOwnFrame | Mutation::NoMirror | Mutation::TombstoneOnly => {
            &["P-M12"]
        }
        Mutation::DetachMoved => &["P-M13"],
        Mutation::UnclosedWitness | Mutation::ClosurePerChain => &["P-M6"],
        Mutation::RemoveWOnly => &["P-M15"],
        Mutation::SettleBumpsKept => &["P-M9"],
        Mutation::NoLandingPutBack | Mutation::LandingWhole | Mutation::LandingB2Wins | Mutation::LandingVsO => {
            &["P-M9"]
        }
        Mutation::MergeByArrival => &["P-M2"],
        Mutation::ApplyAtStamp => &["P-M3"],
        Mutation::NoWitnessCheck
        | Mutation::NoPutBack
        | Mutation::NoReapply
        | Mutation::NarrowReadSet
        | Mutation::ReadSetMissesOne
        | Mutation::WitnessedInWOnly
        | Mutation::Stage2Unprotected => &["P-M4"],
        Mutation::RefuseAllEarlier | Mutation::MergeDropsSide | Mutation::VoidSplitEntries => &["P-M6"],
        Mutation::NoDedupe | Mutation::NoReissueLink => &["P-M7"],
        Mutation::NoDetach => &["P-M4"],
        Mutation::RemoveReached => &["P-M1"],
        Mutation::UnionAdminsAlways => &["P-M8"],
        Mutation::PutBackWorld => &["P-M1"],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge::{Landing, Settled};
    use crate::world::Edit;

    fn e(stamp: u8, author: Member, seq: u8, op: Op) -> Entry {
        Entry { stamp, author, seq, op }
    }

    fn input(e_o: Vec<Entry>, e_o2: Vec<Entry>, e_t: Vec<Entry>) -> Input {
        Input {
            e_o: e_o.into_iter().map(|x| (x, Verdict::Valid)).collect(),
            e_o2,
            e_t,
            witnessed: vec![],
            contact: None,
            tie: 0,
            reissues: vec![],
            landing: None,
            limit: 1,
        }
    }

    /// A copied removal (the landing_depth profile): the returner made D under X (unwitnessed), then main's Late nest
    /// of X under P came back witnessed (another author's, so r14's closure keeps it witnessed; the tie bit puts the
    /// returner's create first). The nest is TooDeep in W only, so it is pinned and put back; merge 1's landing deleted
    /// P after that nest, so the settle step destroys X in O only. Main's final create under X is Orphaned in O, so
    /// W's put-back copies X's removal (X is O-removed: `S_b` had it), and the returner's D under X is orphaned: a
    /// root, kept, and reported.
    #[test]
    fn a_put_back_that_copies_x_s_removal_orphans_the_returners_child() {
        let nest = e(0, 0, 1, Op::NestX(Obj::P));
        let mut i = input(vec![], vec![], vec![e(0, RETURNER, 1, Op::Create(Obj::X)), nest]);
        i.e_o = vec![(nest, Verdict::Late), (e(2, 0, 2, Op::Create(Obj::X)), Verdict::Valid)];
        i.witnessed = vec![nest.id()];
        i.tie = 1;
        i.landing = Some(Landing { frame: 2, edits: vec![Edit::Gone(Obj::P, Some(1))], expired: false });
        i.limit = 1;
        assert_eq!(check(&i, Mutation::None), vec![]);
        let m = merge(&i, Mutation::None);
        assert_eq!(m.put_backs.last().map(|p| p.detached.clone()), Some(vec![Obj::D]));
        assert!(!m.s1.obj(Obj::X).exists && m.s1.obj(Obj::D).exists && m.s1.obj(Obj::D).parent.is_none());
    }

    /// A put-back that moves X (the landing_depth profile's input): the returner made D under X (unwitnessed), then
    /// main's Late nest of X under P came back witnessed (another author's: r14's closure keeps it). The nest would be
    /// TooDeep in W only; witnessed entries are pinned to O's outcome, so it is put back: X's link
    /// comes from O, and D, the W-only object under X the attempt reached, is detached and kept. Main's final create
    /// under X is then TooDeep in both.
    #[test]
    fn a_put_back_that_moves_x_detaches_the_returners_child_past_the_limit() {
        let nest = e(0, 0, 1, Op::NestX(Obj::P));
        let mut i = input(vec![], vec![], vec![e(0, RETURNER, 1, Op::Create(Obj::X)), nest]);
        i.e_o = vec![(nest, Verdict::Late), (e(1, 0, 2, Op::Create(Obj::X)), Verdict::Valid)];
        i.witnessed = vec![nest.id()];
        i.tie = 1;
        i.limit = 1;
        assert_eq!(check(&i, Mutation::None), vec![]);
        let m = merge(&i, Mutation::None);
        assert_eq!(m.put_backs.iter().map(|p| p.entry).collect::<Vec<_>>(), vec![nest.id()]);
        assert_eq!(m.put_backs[0].detached, vec![Obj::D]);
        assert!(m.s1.obj(Obj::D).exists && m.s1.obj(Obj::D).parent.is_none());
        assert_eq!(m.s1.obj(Obj::X).parent, Some(Obj::P));
    }

    /// tier1's depth gap, first counterexample (f45bffcf2): main's Late create of C under X, returned and witnessed,
    /// would be TooDeep in W after the returner nested X under P. Witnessed entries are pinned to O's outcome,
    /// so it is put back: X comes back as O has it, a root, and C is created under it.
    #[test]
    fn a_witnessed_entry_that_differs_in_w_is_put_back() {
        let mut i = input(
            vec![],
            vec![e(4, 0, 2, Op::Create(Obj::P))],
            vec![e(0, RETURNER, 1, Op::NestX(Obj::P)), e(0, 0, 1, Op::Create(Obj::X))],
        );
        i.e_o = vec![(e(0, 0, 1, Op::Create(Obj::X)), Verdict::Late)];
        i.witnessed = vec![(0, 1)];
        i.contact = Some(1);
        i.tie = 1;
        assert_eq!(check(&i, Mutation::None), vec![]);
        let m = merge(&i, Mutation::None);
        assert_eq!(m.put_backs.iter().map(|p| p.entry).collect::<Vec<_>>(), vec![(0, 1)]);
        assert_eq!(m.returning.get(&(0, 1)), Some(&Returning::MergedIn(Outcome::Applied)));
        let end = m.line.last().expect("the merged line");
        assert!(end.obj(Obj::X).parent.is_none() && end.obj(Obj::C).parent == Some(Obj::X));
    }

    /// The upward depth detach (r12; @fable-reviewer's case): the returner deletes C and then nests X
    /// under P, both unwitnessed; main's final write to C differs in W, so C comes back from O under X, past the
    /// limit, with nothing below it. Its nearest ancestor whose W parent isn't O's, X, is detached: the returner
    /// keeps X and P, loses the link, and is told.
    #[test]
    fn a_put_back_that_brings_an_object_in_past_the_limit_detaches_upward() {
        let mut i = input(
            vec![e(0, 0, 1, Op::Create(Obj::X)), e(2, 0, 2, Op::Write(Obj::C, 1))],
            vec![],
            vec![e(1, RETURNER, 1, Op::Delete(Obj::C)), e(1, RETURNER, 2, Op::NestX(Obj::P))],
        );
        i.limit = 1;
        assert_eq!(check(&i, Mutation::None), vec![]);
        let m = merge(&i, Mutation::None);
        assert_eq!(m.put_backs.len(), 1);
        assert_eq!(m.put_backs[0].detached, vec![Obj::X]);
        assert_eq!(m.returning.get(&(RETURNER, 2)), Some(&Returning::MergedIn(Outcome::Applied)));
        let end = m.line.last().expect("the merged line");
        assert!(end.obj(Obj::X).parent.is_none() && end.obj(Obj::C).parent == Some(Obj::X));
    }

    /// The two other landing-profile inputs of the first run, now as the mirror rule settles them.
    #[test]
    fn the_first_landing_runs_mismatches_hold() {
        let mut b = input(
            vec![e(1, 0, 1, Op::Create(Obj::X))],
            vec![],
            vec![e(0, RETURNER, 1, Op::Delete(Obj::P)), e(1, RETURNER, 2, Op::Create(Obj::P))],
        );
        b.landing = Some(Landing { frame: 1, edits: vec![Edit::Nest(Obj::P, Some(0))], expired: false });
        b.limit = 1;
        assert_eq!(check(&b, Mutation::None), vec![]);
        let mut c = input(vec![], vec![], vec![e(0, RETURNER, 1, Op::Delete(Obj::P))]);
        c.landing = Some(Landing { frame: 1, edits: vec![Edit::Nest(Obj::P, Some(0))], expired: false });
        c.limit = 2;
        assert_eq!(check(&c, Mutation::None), vec![]);
    }

    fn breaks(i: &Input, m: Mutation, p: &str) -> bool {
        check(i, m).iter().any(|x| x.property == p)
    }

    /// A returning entry stamped at `F_M` is refused `AfterMergePoint` (tier1's stamps stay below `F_M`).
    #[test]
    fn after_merge_point() {
        let late = e(F_M, RETURNER, 1, Op::Write(Obj::X, 1));
        let i = input(vec![e(1, 0, 1, Op::Grab(Obj::P))], vec![], vec![late]);
        assert_eq!(merge(&i, Mutation::None).returning.get(&late.id()), Some(&Returning::AfterMergePoint));
        assert_eq!(check(&i, Mutation::None), vec![]);
    }

    /// The returner grabbed P first; main's later final grab is put back and still granted, the returner's grab and
    /// its write of X stay, and the put-back names the grab as its cause.
    #[test]
    fn a_blocked_final_grab_is_put_back() {
        let g = e(1, RETURNER, 1, Op::Grab(Obj::P));
        let i = input(vec![e(2, 0, 1, Op::Grab(Obj::P))], vec![], vec![e(0, RETURNER, 2, Op::Write(Obj::X, 1)), g]);
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.put_backs.len(), 1);
        assert_eq!((m.put_backs[0].entry, m.put_backs[0].frame, m.put_backs[0].cause), ((0, 1), 2, Some(g.id())));
        assert_eq!(m.finals_w[&(0, 1)], Outcome::Granted);
        assert_eq!(m.returning[&g.id()], Returning::MergedIn(Outcome::Granted));
        assert_eq!(m.s1.obj(Obj::P).hold, Some(0));
        assert_eq!(m.s1.obj(Obj::X).field, 1);
        for c in [Mutation::NoPutBack, Mutation::NoReapply] {
            assert!(breaks(&i, c, "P-M4"), "{c:?}");
        }
        assert!(breaks(&i, Mutation::PutBackWorld, "P-M1"));
    }

    /// The returner raised P; main's grab of it, granted at rest, is put back with P's body.
    #[test]
    fn the_put_back_takes_the_body() {
        let i = input(vec![e(2, 0, 1, Op::Grab(Obj::P))], vec![], vec![e(1, RETURNER, 1, Op::Write(Obj::P, 1))]);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert!(breaks(&i, Mutation::NarrowReadSet, "P-M4"));
    }

    /// Main's entries in `[F_M, A)` are protected the same way.
    #[test]
    fn stage_2_is_protected() {
        let i = input(vec![], vec![e(F_M, 0, 1, Op::Grab(Obj::P))], vec![e(1, RETURNER, 1, Op::Grab(Obj::P))]);
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.put_backs.iter().map(|p| p.frame).collect::<Vec<_>>(), vec![F_M]);
        assert!(breaks(&i, Mutation::Stage2Unprotected, "P-M4"));
    }

    /// The fixpoint definition and the lockstep agree on two put-backs in one gap, the second caused by work the
    /// first left in place.
    #[test]
    fn two_put_backs() {
        let i = input(
            vec![e(1, 0, 1, Op::Grab(Obj::P)), e(3, 0, 2, Op::Write(Obj::X, 0))],
            vec![],
            vec![e(0, RETURNER, 1, Op::Grab(Obj::P)), e(2, RETURNER, 2, Op::Delete(Obj::X))],
        );
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.put_backs.iter().map(|p| p.entry).collect::<Vec<_>>(), vec![(0, 1), (0, 2)]);
        // X comes back, written by main; the returner's grab and delete both stand in the report.
        assert!(m.s1.obj(Obj::X).exists);
        assert_eq!(m.returning[&(RETURNER, 2)], Returning::MergedIn(Outcome::Applied));
    }

    /// The returner deleted P; main's later create under it reads P, so P comes back (ruling B) and the create is
    /// applied as in O. A read set missing P leaves the create orphaned.
    #[test]
    fn a_deleted_parent_comes_back_when_read() {
        let i = input(vec![e(2, 0, 1, Op::Create(Obj::P))], vec![], vec![e(1, RETURNER, 1, Op::Delete(Obj::P))]);
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.finals_w[&(0, 1)], Outcome::Applied);
        assert!(m.s1.obj(Obj::P).exists && m.s1.obj(Obj::C).parent == Some(Obj::P));
        assert_eq!(m.returning[&(RETURNER, 1)], Returning::MergedIn(Outcome::Applied));
        assert!(breaks(&i, Mutation::ReadSetMissesOne, "P-M4"));
    }

    /// A witnessed returning grab is in O, so main's later grab is Held in both and overridden, never put back; with
    /// the witnessed entry in W only, it would be put back.
    #[test]
    fn witnessed_entries_never_meet_a_put_back() {
        let mut i = input(vec![e(2, 0, 1, Op::Grab(Obj::P))], vec![], vec![e(1, RETURNER, 1, Op::Grab(Obj::P))]);
        i.witnessed = vec![(RETURNER, 1)];
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert!(m.put_backs.is_empty());
        assert_eq!(m.overridden, BTreeSet::from([(0, 1)]));
        assert!(breaks(&i, Mutation::WitnessedInWOnly, "P-M4"));
    }

    /// The returner's original grab and main's re-issue of it count once, as main's: the original is reported
    /// `Reissued`, and ignoring the link applies both.
    #[test]
    fn an_entry_and_its_reissue_count_once() {
        let x = e(1, RETURNER, 1, Op::Write(Obj::X, 1));
        let r = e(2, RETURNER, 9, Op::Write(Obj::X, 1));
        let mut i = input(vec![r], vec![], vec![x]);
        i.reissues = vec![(r.id(), x.id())];
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.returning[&x.id()], Returning::Reissued(r.id()));
        assert!(m.adm.is_empty());
        assert!(breaks(&i, Mutation::NoReissueLink, "P-M7"));
    }

    /// Property 5's Admit case: main applied the returner's original x; its re-issue comes back in `E_t` after the
    /// fence. The pair counts once, as main's, and the returning re-issue is reported `Reissued(x)`.
    #[test]
    fn a_returning_reissue_of_an_applied_entry_counts_once() {
        let x = e(1, RETURNER, 1, Op::Write(Obj::X, 1));
        let r = e(2, RETURNER, 9, Op::Write(Obj::X, 1));
        let mut i = input(vec![x], vec![], vec![r]);
        i.reissues = vec![(r.id(), x.id())];
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.returning[&r.id()], Returning::Reissued(x.id()));
        assert!(m.adm.is_empty());
        assert!(breaks(&i, Mutation::NoReissueLink, "P-M7"));
    }

    /// The same, with main having voided x Late: the returning re-issue is merged in, once.
    #[test]
    fn a_returning_reissue_of_a_voided_entry_applies_once() {
        let x = e(1, RETURNER, 1, Op::Write(Obj::X, 1));
        let r = e(2, RETURNER, 9, Op::Write(Obj::X, 1));
        let mut i = input(vec![], vec![], vec![r]);
        i.e_o = vec![(x, Verdict::Late)];
        i.reissues = vec![(r.id(), x.id())];
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert!(matches!(m.returning[&r.id()], Returning::MergedIn(_)));
        assert_eq!(m.applied.get(&x.id()).copied().unwrap_or(0) + m.applied[&r.id()], 1);
    }

    /// Two merges: merge 1 landed at frame 2 and deleted X, which the returner wrote. Merge 1's version stands, the
    /// returner is told, and the controls that skip the landing or let the returner's version win break P-M9.
    #[test]
    fn a_landing_on_an_object_both_changed_stands_and_is_reported() {
        let mut i = input(vec![], vec![], vec![e(0, RETURNER, 1, Op::Write(Obj::X, 1))]);
        i.landing = Some(Landing { frame: 2, edits: vec![Edit::Gone(Obj::X, None)], expired: false });
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        let rep = m.landing.expect("a landing report");
        assert_eq!(rep.clobbered, vec![Read::Obj(Obj::X)]);
        assert!(!m.s1.obj(Obj::X).exists);
        assert!(breaks(&i, Mutation::NoLandingPutBack, "P-M9"));
        assert!(breaks(&i, Mutation::LandingB2Wins, "P-M9"));
    }

    /// Merge 1 deleted X; the returner wrote P. The returner's P is kept, and nothing is reported; taking S_A1 whole
    /// loses it.
    #[test]
    fn a_landing_keeps_the_returners_other_work() {
        let mut i = input(vec![], vec![], vec![e(0, RETURNER, 1, Op::Write(Obj::P, 1))]);
        i.landing = Some(Landing { frame: 2, edits: vec![Edit::Gone(Obj::X, None)], expired: false });
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.landing.expect("a landing report").clobbered, vec![]);
        assert_eq!(m.s1.obj(Obj::P).field, 1);
        assert!(!m.s1.obj(Obj::X).exists);
        assert!(breaks(&i, Mutation::LandingWhole, "P-M9"));
    }

    /// The returner's witnessed write of X is in O but not on main's line; merge 1 changed only P. X keeps the
    /// returner's value: diffing the landing against O instead (the ruling's text) puts main's X back over it.
    #[test]
    fn a_landing_keeps_witnessed_work_merge_1_never_touched() {
        let mut i = input(vec![], vec![], vec![e(0, RETURNER, 1, Op::Write(Obj::X, 1))]);
        i.witnessed = vec![(RETURNER, 1)];
        i.landing = Some(Landing { frame: 1, edits: vec![Edit::Field(Obj::P)], expired: false });
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.landing.expect("a landing report").reads, vec![Read::Obj(Obj::P)]);
        assert_eq!(m.s1.obj(Obj::X).field, 1);
        assert!(breaks(&i, Mutation::LandingVsO, "P-M9"));
    }

    /// Fable's case 1 (coordinator): merge 1 deleted X while the returner deleted P. Both deletes stand:
    /// the change set is X alone, so P stays deleted in W, and nothing is reported.
    #[test]
    fn merge_1_deletes_x_while_the_returner_deletes_p() {
        let mut i = input(vec![], vec![], vec![e(0, RETURNER, 1, Op::Delete(Obj::P))]);
        i.landing = Some(Landing { frame: 2, edits: vec![Edit::Gone(Obj::X, None)], expired: false });
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        let rep = m.landing.expect("a landing report");
        assert_eq!((rep.reads, rep.clobbered), (vec![Read::Obj(Obj::X)], vec![]));
        assert!(!m.s1.obj(Obj::P).exists && !m.s1.obj(Obj::X).exists);
        assert!(breaks(&i, Mutation::LandingWhole, "P-M9"));
    }

    /// Fable's case 2, in the toy (a script asset is a record): commits to different assets both stand; commits to
    /// the same asset keep merge 1's, and the returner is told (r8: its commit is reported refused, its source kept).
    #[test]
    fn both_commit_scripts() {
        let mut i = input(vec![], vec![], vec![e(0, RETURNER, 1, Op::Write(Obj::X, 1))]);
        i.landing = Some(Landing { frame: 1, edits: vec![Edit::Field(Obj::P)], expired: false });
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.landing.expect("a landing report").clobbered, vec![]);
        assert_eq!((m.s1.obj(Obj::P).field, m.s1.obj(Obj::X).field), (1, 1));

        let mut i = input(vec![], vec![], vec![e(0, RETURNER, 1, Op::Write(Obj::P, 1))]);
        i.landing = Some(Landing { frame: 1, edits: vec![Edit::Field(Obj::P)], expired: false });
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.landing.expect("a landing report").clobbered, vec![Read::Obj(Obj::P)]);
        assert!(breaks(&i, Mutation::LandingB2Wins, "P-M9"));
    }

    /// Fable's case 3: merge 1 removed the returner's admin bit, which its later seat change relied on. The change is
    /// refused NotAdmin by the ordinary rules in W. The bit is not reported as lost: the returner never changed it.
    #[test]
    fn merge_1_changes_a_role_the_returner_relied_on() {
        let mut i = input(vec![], vec![], vec![e(2, RETURNER, 1, Op::RemoveAdmin(0))]);
        i.landing = Some(Landing { frame: 1, edits: vec![Edit::DropAdmin(RETURNER)], expired: false });
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.returning[&(RETURNER, 1)], Returning::Refused(Reason::NotAdmin));
        assert_eq!(m.landing.as_ref().expect("a landing report").reads, vec![Read::Admin(RETURNER)]);
        assert!(m.s1.admins & 1 != 0);
        assert_eq!(m.landing.as_ref().map(|r| r.clobbered.len()), Some(0));
    }

    /// r8's 9.5 example: the returner created D under X; main's final NestX(P) is TooDeep in W only (X has a child
    /// there). D is detached as a root and kept, the returner is told, and NestX comes out as in O. NoDetach leaves
    /// it TooDeep (P-M4); RemoveReached removes D (P-M1 against the definition).
    #[test]
    fn a_w_only_child_a_final_move_reached_is_detached() {
        let i = input(vec![e(1, 0, 1, Op::NestX(Obj::P))], vec![], vec![e(0, RETURNER, 1, Op::Create(Obj::X))]);
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.finals_w[&(0, 1)], Outcome::Applied);
        assert_eq!(m.put_backs.len(), 1);
        assert_eq!(m.put_backs[0].detached, vec![Obj::D]);
        assert!(m.s1.obj(Obj::D).exists && m.s1.obj(Obj::D).parent.is_none());
        assert_eq!(m.s1.obj(Obj::X).parent, Some(Obj::P));
        assert!(breaks(&i, Mutation::NoDetach, "P-M4"));
        assert!(breaks(&i, Mutation::RemoveReached, "P-M1"));
    }

    /// The branch-in-gap row: main branched inside the gap, and merge 1 used up a sealed original. Both copies take the
    /// Branch, so the key-1 rows match and merge 2 goes ahead, with that sealed row gone from W. Leaving the Branch out
    /// of the pass refuses it for no real mismatch; keeping the used-up row fails the landing's check.
    #[test]
    fn a_branch_in_the_gap_refuses_nothing_and_merge_1s_used_up_row_goes() {
        let br = e(1, 0, 20, Op::Branch);
        let mut i = input(vec![br], vec![], vec![e(0, RETURNER, 1, Op::Grab(Obj::P))]);
        i.landing = Some(Landing { frame: 2, edits: vec![Edit::UseSealed(0)], expired: false });
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert!(!m.refused_branch && !m.engine_error);
        let rep = m.landing.as_ref().expect("a landing report");
        assert_eq!((rep.w_after.branch, rep.w_after.sealed), (2, 0b10));
        assert!(merge(&i, Mutation::NoBranchReplay).refused_branch);
        assert!(breaks(&i, Mutation::NoBranchReplay, "P-M10"));
        assert!(breaks(&i, Mutation::KeepUsedUp, "P-M10"));
    }

    /// Merge 1's landing carried a branch main's state before it lacks: a real key-1 mismatch, so merge 2 is refused.
    #[test]
    fn a_branch_seen_by_one_side_refuses_merge_2() {
        let mut i = input(vec![], vec![], vec![e(0, RETURNER, 1, Op::Grab(Obj::P))]);
        i.landing = Some(Landing { frame: 2, edits: vec![Edit::Branch], expired: false });
        assert!(merge(&i, Mutation::None).refused_branch);
        assert_eq!(check(&i, Mutation::None), vec![]);
    }

    /// A landing of one edit at `frame` over `e_o` (main, author 0) and `e_t` (the returner's), under `limit`.
    fn landed(e_o: Vec<Entry>, e_t: Vec<Entry>, frame: u8, edit: Edit, limit: u8) -> (Input, Merged) {
        let mut i = input(e_o, vec![], e_t);
        i.limit = limit;
        i.landing = Some(Landing { frame, edits: vec![edit], expired: false });
        let m = merge(&i, Mutation::None);
        (i, m)
    }

    fn settled(m: &Merged) -> &Settled {
        &m.landing.as_ref().expect("a landing report").settled
    }

    /// The deleted-parent rule at depth 1 (coordinator): the returner's slot D joined P at frame 2, and
    /// merge 1 deleted P at frame 1. The delete came first, so D is kept, a root, and the returner told; skipping the
    /// settle leaves it under the gone P (P-M11).
    #[test]
    fn a_child_that_joined_after_merge_1s_delete_is_orphaned() {
        let (i, m) = landed(vec![], vec![e(2, RETURNER, 1, Op::Create(Obj::P))], 3, Edit::Gone(Obj::P, Some(1)), 1);
        assert_eq!(check(&i, Mutation::None), vec![]);
        let w = m.landing.as_ref().expect("a landing report").w_after;
        assert!(w.obj(Obj::D).exists && w.obj(Obj::D).parent.is_none());
        assert_eq!(settled(&m).orphaned, vec![Obj::D]);
        assert!(breaks(&i, Mutation::LandingNoSettle, "P-M11"));
        // A settle step that roots D but changes its version is P-M9's (world-chunks' M1).
        assert!(breaks(&i, Mutation::SettleBumpsKept, "P-M9"));
    }

    /// Depth 1, the other order: D joined P at frame 0, merge 1 deleted P at frame 1. The delete came second, so D is
    /// destroyed; never destroying breaks P-M12.
    #[test]
    fn a_child_that_joined_before_merge_1s_delete_is_destroyed() {
        let (i, m) = landed(vec![], vec![e(0, RETURNER, 1, Op::Create(Obj::P))], 2, Edit::Gone(Obj::P, Some(1)), 1);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert!(!m.landing.as_ref().expect("a landing report").w_after.obj(Obj::D).exists);
        assert_eq!(settled(&m).destroyed, vec![Obj::D]);
        assert!(breaks(&i, Mutation::SettleAlwaysOrphan, "P-M12"));
    }

    /// An expired tombstone proves nothing: D is kept.
    #[test]
    fn with_no_tombstone_the_child_is_orphaned() {
        let (i, m) = landed(vec![], vec![e(0, RETURNER, 1, Op::Create(Obj::P))], 2, Edit::Gone(Obj::P, None), 1);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(settled(&m).orphaned, vec![Obj::D]);
    }

    /// Depth 2: main nested X under P, the returner created D under X at frame 1, and merge 1 deleted P with its
    /// subtree. D hangs under the gone X; the tombstone's frame decides it both ways.
    #[test]
    fn depth_two_under_a_deleted_subtree_goes_by_the_frames() {
        let e_o = vec![e(0, 0, 1, Op::NestX(Obj::P))];
        let e_t = vec![e(0, 0, 1, Op::NestX(Obj::P)), e(1, RETURNER, 1, Op::Create(Obj::X))];
        let (i, m) = landed(e_o.clone(), e_t.clone(), 3, Edit::GoneTree(Obj::P, Some(2)), 2);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(settled(&m).destroyed, vec![Obj::D]);
        let (i, m) = landed(e_o, e_t, 3, Edit::GoneTree(Obj::P, Some(1)), 2);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(settled(&m).orphaned, vec![Obj::D]);
    }

    /// The joined frame is the latest along the chain (design-reviewer, coordinator): D was created under
    /// X at frame 0, then the returner moved X (main's object) under P at frame 2, after merge 1's delete of P at frame
    /// 1. X is kept as a root, and D, which came under P with it, stays whole under X. Reading D's own frame destroys it.
    #[test]
    fn a_part_that_moved_in_after_the_delete_stays_whole() {
        let e_t = vec![e(0, RETURNER, 1, Op::Create(Obj::X)), e(2, RETURNER, 2, Op::NestX(Obj::P))];
        let (i, m) = landed(vec![], e_t, 3, Edit::Gone(Obj::P, Some(1)), 2);
        assert_eq!(check(&i, Mutation::None), vec![]);
        let w = m.landing.as_ref().expect("a landing report").w_after;
        assert!(w.obj(Obj::X).parent.is_none() && w.obj(Obj::D).parent == Some(Obj::X));
        assert_eq!(settled(&m).orphaned, vec![Obj::X]);
        assert!(breaks(&i, Mutation::SettleOwnFrame, "P-M12"));
    }

    /// Merge 1 nested X under P while the returner had D under X: depth 2 over a limit of 1, so D, the topmost object
    /// under the moved X, is detached and kept.
    #[test]
    fn merge_1s_nesting_past_the_limit_detaches_the_returners_child() {
        let (i, m) = landed(vec![], vec![e(0, RETURNER, 1, Op::Create(Obj::X))], 2, Edit::Nest(Obj::P, Some(0)), 1);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(settled(&m).detached, vec![Obj::D]);
        assert!(m.landing.as_ref().expect("a landing report").w_after.obj(Obj::D).parent.is_none());
        assert!(breaks(&i, Mutation::LandingNoSettle, "P-M11"));
        // Detaching the nested X instead is well formed, but undoes merge 1's nest (world-chunks' M2).
        assert!(breaks(&i, Mutation::DetachMoved, "P-M13"));
    }

    /// r15's T1: the tombstones have expired, so the frames come from the passes' records. A child that joined P
    /// before merge 1's delete is still destroyed, and the mirror's three orders still hold; reading tombstones roots
    /// all of them.
    #[test]
    fn expired_tombstones_leave_the_order_rules_to_the_records() {
        let (mut i, _) = landed(vec![], vec![e(0, RETURNER, 1, Op::Create(Obj::P))], 2, Edit::Gone(Obj::P, Some(1)), 1);
        i.landing.as_mut().expect("a landing").expired = true;
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(settled(&m).destroyed, vec![Obj::D]);
        assert!(breaks(&i, Mutation::TombstoneOnly, "P-M12"));
        for (del, nest, witnessed) in [(1, 0, false), (0, 1, false), (1, 0, true)] {
            let (mut i, want) = mirror(del, Some(nest), witnessed);
            i.landing.as_mut().expect("a landing").expired = true;
            let m = merge(&i, Mutation::None);
            assert_eq!(check(&i, Mutation::None), vec![], "{del} {nest} {witnessed}");
            assert_eq!(settled(&m), settled(&want), "{del} {nest} {witnessed}");
            assert!(breaks(&i, Mutation::TombstoneOnly, "P-M12"), "{del} {nest} {witnessed}");
        }
    }

    /// The mirror case (the coordinator's ruling): the returner deleted P at `del`, merge 1 nested X under P with nest
    /// frame `nest`, landing at frame 2; `witnessed` puts the delete in O too.
    fn mirror(del: u8, nest: Option<u8>, witnessed: bool) -> (Input, Merged) {
        let mut i = input(vec![], vec![], vec![e(del, RETURNER, 1, Op::Delete(Obj::P))]);
        if witnessed {
            i.witnessed = vec![(RETURNER, 1)];
        }
        i.limit = 2;
        i.landing = Some(Landing { frame: 2, edits: vec![Edit::Nest(Obj::P, nest)], expired: false });
        let m = merge(&i, Mutation::None);
        (i, m)
    }

    /// The delete second (P deleted at 1, X nested at 0), witnessed or not: X is destroyed; always rooting breaks P-M12.
    #[test]
    fn mirror_a_delete_after_merge_1s_nest_destroys_x() {
        for witnessed in [false, true] {
            let (i, m) = mirror(1, Some(0), witnessed);
            assert_eq!(check(&i, Mutation::None), vec![], "witnessed {witnessed}");
            assert_eq!(settled(&m).destroyed, vec![Obj::X], "witnessed {witnessed}");
            assert!(!m.landing.as_ref().expect("a landing report").w_after.obj(Obj::X).exists);
            assert!(breaks(&i, Mutation::NoMirror, "P-M12"), "witnessed {witnessed}");
        }
    }

    /// The delete first and witnessed: X becomes a root.
    #[test]
    fn mirror_a_witnessed_delete_before_the_nest_roots_x() {
        let (i, m) = mirror(0, Some(1), true);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(settled(&m).orphaned, vec![Obj::X]);
        let w = m.landing.as_ref().expect("a landing report").w_after;
        assert!(w.obj(Obj::X).exists && w.obj(Obj::X).parent.is_none() && !w.obj(Obj::P).exists);
    }

    /// The delete first and unwitnessed: P comes back as S_A1 has it, X stands under it, and the report names it.
    #[test]
    fn mirror_an_unwitnessed_delete_before_the_nest_puts_p_back() {
        let (i, m) = mirror(0, Some(1), false);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(settled(&m).restored, vec![Obj::P]);
        let w = m.landing.as_ref().expect("a landing report").w_after;
        assert!(w.obj(Obj::P).exists && w.obj(Obj::X).parent == Some(Obj::P));
        assert!(breaks(&i, Mutation::NoMirror, "P-M12"));
    }

    /// No nest frame found (merge 1's package gone): X becomes a root, whatever the order.
    #[test]
    fn mirror_without_a_nest_frame_roots_x() {
        for witnessed in [false, true] {
            let (i, m) = mirror(1, None, witnessed);
            assert_eq!(check(&i, Mutation::None), vec![], "witnessed {witnessed}");
            assert_eq!(settled(&m).orphaned, vec![Obj::X], "witnessed {witnessed}");
        }
    }

    /// A component the returner attached to P goes with merge 1's delete of P, with a notice.
    #[test]
    fn the_returners_component_goes_with_the_deleted_object() {
        let (i, m) = landed(vec![], vec![e(0, RETURNER, 1, Op::Attach(Obj::P))], 2, Edit::Gone(Obj::P, Some(1)), 1);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(settled(&m).comps_dropped, vec![Obj::P]);
    }

    /// Model v4's two-merge counterexample: main created its slot C under P; the returner's witnessed delete of P
    /// after it destroyed C; merge 1, landing at frame 1, deleted P and orphaned C. C is in merge 1's change set, so
    /// merge 1's version stands (C comes back, a root) and the returner is told: P-M9's case, not P-M5's.
    #[test]
    fn merge_1s_orphan_stands_over_the_returners_destroying_delete() {
        let d = e(0, RETURNER, 1, Op::Delete(Obj::P));
        let mut i = input(vec![e(0, 0, 1, Op::Create(Obj::P))], vec![], vec![d]);
        i.witnessed = vec![d.id()];
        i.landing = Some(Landing { frame: 1, edits: vec![Edit::Gone(Obj::P, None)], expired: false });
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert!(m.s1.obj(Obj::C).exists && m.s1.obj(Obj::C).parent.is_none());
        let rep = m.landing.as_ref().expect("a landing report");
        assert!(rep.clobbered.contains(&Read::Obj(Obj::C)), "{rep:?}");
    }

    /// Model v4's tier-1 counterexample: main's create of its slot C under P was voided Late and merged in from the
    /// returner's log, so main's later create of C is Exists in W only. C is W-only under P, a both-copies object,
    /// but the create names it directly: it is copied from O (removed), not detached, and the re-apply is Applied.
    #[test]
    fn a_directly_read_w_only_object_is_removed_not_detached() {
        let first = e(0, 0, 1, Op::Create(Obj::P));
        let mut i = input(vec![], vec![e(4, 0, 2, Op::Create(Obj::P))], vec![first]);
        i.e_o = vec![(first, Verdict::Late)];
        i.contact = Some(0);
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(m.finals_w[&(0, 2)], Outcome::Applied);
        assert_eq!(m.put_backs.len(), 1);
        assert!(m.put_backs[0].detached.is_empty());
    }

    /// r14's closure (tier1's P-M6 counterexample on v4): the returner's own unwitnessed write of P, then its own
    /// witnessed WriteIf of P on version 0. Closed per author, the WriteIf is demoted: refused in W as on the
    /// returner's line, and the earlier write stands. Unclosed, the pin puts P back and undoes the write.
    #[test]
    fn a_witnessed_entry_after_its_authors_unwitnessed_one_is_demoted() {
        let mut i = input(
            vec![],
            vec![],
            vec![e(0, RETURNER, 1, Op::Write(Obj::P, 1)), e(0, RETURNER, 2, Op::WriteIf(Obj::P, 0, 1))],
        );
        i.witnessed = vec![(RETURNER, 2)];
        i.contact = Some(0);
        let m = merge(&i, Mutation::None);
        assert_eq!(m.returning[&(RETURNER, 2)], Returning::Refused(Reason::Precondition));
        assert!(m.put_backs.is_empty());
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert!(breaks(&i, Mutation::UnclosedWitness, "P-M6"));
        // On a restart chain the closure still holds; per chain, it doesn't.
        let mut r = i.clone();
        r.e_t[1].seq += 16;
        r.witnessed = vec![(RETURNER, 18)];
        assert_eq!(check(&r, Mutation::None), vec![]);
        assert!(breaks(&r, Mutation::ClosurePerChain, "P-M6"));
    }

    /// The restart run's P-M6 counterexample on v5 d7a8bace5: the returner's unwitnessed grab of P, main's Late grab of
    /// P witnessed (the tie bit puts the returner's first), then the returner's grab of P on stamp 1, witnessed but
    /// demoted by the closure. The pin puts P back as O has it (main's), undoing the returner's grab; the later grab is
    /// then refused Held, where theirs re-granted it. It overlaps the undone grab, so it is the pin's, not the
    /// fast-forward's.
    #[test]
    fn an_entry_after_one_the_pin_undid_does_not_fast_forward() {
        let main = e(0, 0, 1, Op::Grab(Obj::P));
        let mut i =
            input(vec![], vec![], vec![e(0, RETURNER, 1, Op::Grab(Obj::P)), e(1, RETURNER, 2, Op::Grab(Obj::P)), main]);
        i.e_o = vec![(main, Verdict::Late)];
        i.witnessed = vec![(RETURNER, 2), main.id()];
        i.tie = 1;
        let m = merge(&i, Mutation::None);
        assert_eq!(m.returning[&(RETURNER, 2)], Returning::Refused(Reason::Held));
        assert_eq!(m.put_backs.iter().map(|p| p.entry).collect::<Vec<_>>(), vec![main.id()]);
        assert_eq!(check(&i, Mutation::None), vec![]);
    }

    /// The full run's P-M6 counterexample on 686f40392 (tier1, 4,364 inputs): the returner's unwitnessed write of X at
    /// stamp 1, with contact at frame 1, sets P moving; main's Late grab of P at stamp 2 comes back witnessed, so the
    /// pin puts P's motion back as O has it and the grab is granted, where theirs refused it Moving. The put-back read
    /// a body, whose motion the earlier write wrote through contact: the exception covers it.
    #[test]
    fn the_pin_exception_covers_a_body_moved_by_contact() {
        let main = e(2, 0, 1, Op::Grab(Obj::P));
        let mut i = input(vec![], vec![], vec![e(1, RETURNER, 1, Op::Write(Obj::X, 1)), main]);
        i.e_o = vec![(main, Verdict::Late)];
        i.witnessed = vec![main.id()];
        i.contact = Some(1);
        assert_eq!(check(&i, Mutation::None), vec![]);
    }

    /// The full run's landing counterexample on 43d645ce9: main's Late Delete(P) at stamp 0, applied in W first
    /// (unwitnessed), then the returner's witnessed Delete(P) at stamp 1, which O applies at frame 1. W's attempt finds P
    /// gone, so the pin puts P back and the re-apply deletes it again: the delete record is that one, at frame 1.
    /// Merge 1 nested X under P with nest frame 0, so the delete came second and X is destroyed, as the definition says.
    #[test]
    fn a_pinned_re_apply_that_deletes_again_is_the_delete_record() {
        let main = e(0, 0, 1, Op::Delete(Obj::P));
        let mut i = input(vec![], vec![], vec![e(1, RETURNER, 1, Op::Delete(Obj::P)), main]);
        i.e_o = vec![(main, Verdict::Late)];
        i.witnessed = vec![(RETURNER, 1)];
        i.limit = 2;
        i.landing = Some(Landing { frame: 2, edits: vec![Edit::Nest(Obj::P, Some(0))], expired: false });
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert_eq!(settled(&merge(&i, Mutation::None)).destroyed, vec![Obj::X]);
    }

    /// The full run's landing counterexample on d4899bc42: main's Late Delete(P), applied in W first by the returner
    /// (unwitnessed), then the returner's own witnessed Delete(P), which O applies. W's delete record names the
    /// unwitnessed entry, but O lacks P too, so the delete is witnessed: X, which merge 1 nested under P after it,
    /// becomes a root, and P stays gone. Reading only the deleting entry's status restores P.
    #[test]
    fn a_delete_o_also_has_is_witnessed_whichever_entry_deleted_it_in_w() {
        let main = e(0, 0, 1, Op::Delete(Obj::P));
        let mut i = input(vec![], vec![], vec![e(0, RETURNER, 1, Op::Delete(Obj::P)), main]);
        i.e_o = vec![(main, Verdict::Late)];
        i.witnessed = vec![(RETURNER, 1)];
        i.limit = 2;
        i.landing = Some(Landing { frame: 1, edits: vec![Edit::Nest(Obj::P, Some(0))], expired: false });
        let m = merge(&i, Mutation::None);
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert!(settled(&m).restored.is_empty());
        assert!(!m.s1.obj(Obj::P).exists);
    }

    /// The full run's P-M6 counterexample on v5 d4899bc42 (tier1, 251,576 inputs): main's Late RemoveAdmin of the
    /// returner, applied by the returner unwitnessed, then the returner's own witnessed RemoveAdmin of itself. O lacks
    /// main's, so the pin puts the admin bit back and the returner's applies; theirs refused it NotAdmin. The put-back
    /// read an admin bit, not an object: the exception covers every cell, not only objects.
    #[test]
    fn the_pin_exception_covers_an_admin_bit() {
        let main = e(0, 0, 1, Op::RemoveAdmin(RETURNER));
        let mut i = input(vec![], vec![], vec![e(0, RETURNER, 1, Op::RemoveAdmin(RETURNER)), main]);
        i.e_o = vec![(main, Verdict::Late)];
        i.witnessed = vec![(RETURNER, 1)];
        i.contact = Some(0);
        let m = merge(&i, Mutation::None);
        assert_eq!(m.returning[&(RETURNER, 1)], Returning::MergedIn(Outcome::Applied));
        assert_eq!(check(&i, Mutation::None), vec![]);
    }

    /// r14's existence from O: main's create of C, voided Late and applied by the returner unwitnessed, then the
    /// returner's witnessed write of C. O lacks C, so the write is refused (O's verdict) and C stays, kept as the
    /// create made it; the put-back names the witnessed entry. Copying O's absence removes C: a delete with no delete.
    #[test]
    fn a_pinned_entry_on_a_w_only_object_keeps_it() {
        let create = e(0, 0, 1, Op::Create(Obj::P));
        let paint = e(1, RETURNER, 1, Op::Write(Obj::C, 1));
        let mut i = input(vec![], vec![], vec![paint, create]);
        i.e_o = vec![(create, Verdict::Late)];
        i.witnessed = vec![paint.id()];
        let m = merge(&i, Mutation::None);
        assert_eq!(m.returning[&paint.id()], Returning::Refused(Reason::Gone));
        assert_eq!(m.returning[&create.id()], Returning::MergedIn(Outcome::Applied));
        assert!(m.s1.obj(Obj::C).exists && m.s1.obj(Obj::C).field == 0);
        assert_eq!(m.put_backs.len(), 1);
        assert!(m.put_backs[0].by_witnessed && m.put_backs[0].removed.is_empty());
        assert_eq!(check(&i, Mutation::None), vec![]);
        assert!(breaks(&i, Mutation::RemoveWOnly, "P-M15"));
        // A final write of the returner's own D: the same, for a final entry.
        let make = e(0, RETURNER, 1, Op::Create(Obj::P));
        let fin = e(1, 0, 1, Op::Write(Obj::D, 1));
        let j = input(vec![fin], vec![], vec![make]);
        let m = merge(&j, Mutation::None);
        assert_eq!(m.finals_w[&fin.id()], Outcome::Refused(Reason::Gone));
        assert!(m.s1.obj(Obj::D).exists);
        assert_eq!(check(&j, Mutation::None), vec![]);
        assert!(breaks(&j, Mutation::RemoveWOnly, "P-M15"));
    }
}
