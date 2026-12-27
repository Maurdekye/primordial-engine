//! A world with scripts: one that runs elsewhere leaves a return as it is, and one that has to do with what is worked out runs in the small world, with what it goes by. By a runner that needs no
//! toolchain: whatever has a `Counts` is counted up in every step, whatever has a `Pokes` adds a hundred to the thing it names, whatever has a `Copies` has the count of the thing it names as its score, and
//! whatever has a `Near` has as its score how many bodies are within so many metres. Whatever has an `Asks` asks for the thing it names, or a `Looks` for what is within so many metres, and does nothing. One that asks for
//! what the map says isn't here doesn't run, as with the real runner, and then there is no line of it. Once it has been pushed half a metre on, whatever has a `Makes` makes the thing it names, far away, and
//! whatever has a `Removes` removes that.

use pe_replica::logic::{ScriptRow, ScriptRunner, StageOutcome, StageWorld};
use pe_seams::Stage;
use pe_sim::{ComponentDesc, ComponentId, FieldDesc, FieldKind, SimStore};
use pe_world::edit::AssetTarget;
use pe_world::ran::{Asked, Outcome as Did, RunOf};
use pe_world::script::{ScriptTouch, script_component_id, tag_desc};
use pe_world::stage_part::Sure;

use super::*;

const MODULE: Hash = Hash([3; 32]);
/// The box that is pushed, one it slides into in the next place, and something far from both.
const PUSHED: u128 = 500;
const IN_THE_WAY: u128 = 501;
const FAR_AWAY: u128 = 502;
/// A script makes it 3 m above the last one.
const MADE: u128 = 503;
/// It has no place.
const SCORE: u128 = 510;

fn archive() -> Vec<u8> {
    pe_world::script::pack_source(&[("src/lib.rs", b"// counts and pokes".as_slice())]).expect("an archive")
}

fn version() -> Hash {
    Hash(pe_world::BlobRef::of(&archive()).hash)
}

pub(super) fn component(name: &str) -> ComponentDesc {
    let fields = || vec![FieldDesc::new("n", FieldKind::U32, 0, 1)];
    let id = script_component_id(&version(), name, fields()).expect("a component");
    ComponentDesc::new(id, name, fields()).expect("a component")
}

/// `lacks`: it doesn't have the module. `forks_lack`: nor has any copy of it, though it has.
#[derive(Clone, Copy, Default)]
pub(super) struct Counts {
    lacks: bool,
    forks_lack: bool,
}

pub(super) fn number(store: &SimStore, c: ComponentId, x: ObjectId) -> Option<u32> {
    Some(u32::from_le_bytes(store.get_raw(c, x)?.try_into().expect("four bytes")))
}

impl ScriptRunner for Counts {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"counts and pokes")
    }
    fn holds(&self, module: &Hash) -> bool {
        *module == MODULE && !self.lacks
    }
    fn module(&self, module: &Hash) -> Option<Bytes> {
        self.holds(module).then(|| Bytes::from_static(b"counts"))
    }
    fn fork_runner(&self) -> Option<Box<dyn ScriptRunner>> {
        Some(Box::new(Counts { lacks: self.lacks || self.forks_lack, ..*self }))
    }
    fn run_stage(
        &mut self,
        stage: Stage,
        scripts: &[ScriptRow],
        store: &mut SimStore,
        world: &StageWorld<'_>,
    ) -> StageOutcome {
        let mut out = StageOutcome::default();
        let Some(script) = scripts.first().filter(|_| stage == Stage::LogicPrePhysics) else { return out };
        if self.lacks {
            out.missing.push(script.asset);
            return out;
        }
        let [counts, pokes, score] = ["Counts", "Pokes", "Score"].map(|n| component(n).id());
        let all = |c| store.rows(c).map(|(x, _)| x).collect::<Vec<_>>();
        let part = world.acts.and_then(|a| a.part.clone());
        let here = |store: &SimStore, x: &ObjectId| {
            part.as_ref().is_none_or(|p| p.thing(*x, store.exists(*x)) != Sure::NotHere)
        };
        let all_around = |at: Pos, radius: f32| part.as_ref().is_none_or(|p| p.around(at, radius) != Sure::NotHere);
        // Where time stands still nothing is counted, as with the real runner.
        let stands = world.elsewhere.and_then(|e| e.stands.clone());
        let counting: Vec<ObjectId> =
            all(counts).into_iter().filter(|x| !stands.as_ref().is_some_and(|s| s.stands(*x))).collect();
        let to = |x: &ObjectId| oid(u128::from(number(store, pokes, *x).expect("a row")));
        let poking: Vec<ObjectId> = all(pokes).into_iter().filter(|x| here(store, &to(x))).collect();
        let mut touched: BTreeSet<ObjectId> = counting.iter().chain(&poking).copied().collect();
        let mut adds: Vec<(ObjectId, u32)> = counting.into_iter().map(|x| (x, 1)).collect();
        adds.extend(poking.iter().map(to).filter(|x| store.exists(*x)).map(|x| (x, 100)));
        let mut did = |system: u32, object: ObjectId, asked: Asked, on: Option<ObjectId>| {
            let run = RunOf { script: Hash(script.asset), system, object };
            out.ran.runs.insert(run, Did { asked, on: on.into_iter().collect(), ..Did::default() });
        };
        for x in &poking {
            did(1, *x, Asked { things: [to(x)].into(), around: 0.0 }, Some(to(x)));
        }
        let [copies, near] = ["Copies", "Near"].map(|n| component(n).id());
        let at = |store: &SimStore, x: ObjectId| store.world_transform(x).map(|t| t.pos);
        let mut scores: Vec<(ObjectId, u32)> = Vec::new();
        for x in all(copies) {
            let of = oid(u128::from(number(store, copies, x).expect("a row")));
            if !here(store, &of) {
                continue;
            }
            did(2, x, Asked { things: [of].into(), around: 0.0 }, None);
            scores.push((x, number(store, counts, of).unwrap_or(0)));
        }
        for x in all(near) {
            let radius = number(store, near, x).expect("a row") as f32;
            let from = at(store, x).expect("placed");
            if !all_around(from, radius) {
                continue;
            }
            did(3, x, Asked { things: BTreeSet::new(), around: radius }, None);
            let bodies = store.iter::<RigidBody>().map(|(y, _)| y).filter(|y| *y != x);
            let is_near = |y: &ObjectId| at(store, *y).is_some_and(|p| (p - from).length() <= f64::from(radius));
            scores.push((x, bodies.filter(is_near).count() as u32));
        }
        let [asks, looks] = ["Asks", "Looks"].map(|n| component(n).id());
        for x in all(asks) {
            let of = oid(u128::from(number(store, asks, x).expect("a row")));
            did(4, x, Asked { things: [of].into(), around: 0.0 }, None);
        }
        for x in all(looks) {
            let radius = number(store, looks, x).expect("a row") as f32;
            did(5, x, Asked { things: BTreeSet::new(), around: radius }, None);
        }
        let [makes, removes] = ["Makes", "Removes"].map(|n| component(n).id());
        for (system, c) in [(6, makes), (7, removes)] {
            for x in store.rows(c).map(|(x, _)| x).collect::<Vec<_>>() {
                let of = oid(u128::from(number(store, c, x).expect("a row")));
                let from = (at(store, x).expect("placed") - Pos::ORIGIN).0[0];
                if from < 29.5 || c == makes && store.exists(of) {
                    continue;
                }
                touched.extend([x, of]);
                if c == makes {
                    // As with the real runner, nothing says which object made it.
                    did(system, x, Asked::default(), None);
                    store.create(of).expect("made");
                    store.insert(of, Transform::at(pos(84.0, 3.25, 8.0))).expect("placed");
                    out.report.created.push((of, x));
                    continue;
                }
                did(system, x, Asked::default(), Some(of));
                if store.exists(of) {
                    store.destroy(of).expect("removed");
                    out.report.removed.push(of);
                }
            }
        }
        for (x, n) in scores {
            touched.insert(x);
            store.insert_raw(score, x, &n.to_le_bytes()).expect("a row");
            out.report.written.push((score, x));
        }
        for (x, by) in adds {
            touched.insert(x);
            // What is only told its score has no script of its own.
            let c = if number(store, counts, x).is_some() { counts } else { score };
            let n = number(store, c, x).unwrap_or(0) + by;
            store.insert_raw(c, x, &n.to_le_bytes()).expect("a row");
            out.report.written.push((c, x));
        }
        if !touched.is_empty() {
            let touched = touched.into_iter().collect();
            out.report.scripts.push(ScriptTouch { script: script.asset, touched, ..ScriptTouch::default() });
        }
        out
    }
}

/// A floor, the box that is pushed, one in its way in the next place, one far from both, and a thing that has no place. `rows`: which of them has what of the script.
fn scripted(rows: &[(u128, &str, u32)]) -> World {
    scripted_among(rows, 0)
}

/// In `w`, which has two members, each of `these` is counted up in every step from now on, as long as time runs there.
pub(super) fn counts_up(w: &mut World, these: &[u128]) {
    let keys = TestKeys::new(3, 2);
    // On other chains than what they do later.
    let mut by = [0, 1].map(|n| EntryBuilder::on_chain(&keys, n, w.line(), 7));
    let mut does = |w: &mut World, who: usize, ops: Vec<Op>| {
        let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
        let t = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops, blobs };
        let e = by[who].next(Class::Edit, Frame(0), Bytes::from(t.encode()));
        let r = w.apply_edit(Frame(0), &e).0;
        assert!(matches!(r, Outcome::Applied { .. }), "{r:?}");
        e
    };
    let components = vec![tag_desc(&version()), component("Counts")];
    let commit =
        Op::commit_script(AssetTarget::New(0), None, archive().into(), Hash([1; 32]), Hash([2; 32]), MODULE, 0);
    let e = does(w, 0, vec![Op::Register { components, modes: vec![] }, commit]).entry;
    let script = pe_world::script::asset_created(e.line, e.author, e.chain, e.seq, 0);
    does(w, 1, vec![Op::AttestBuild { script, version: version(), module: MODULE }]);
    assert_eq!(w.end_frame(Frame(0)).activated.len(), 1);
    let set = |x: &u128, component: ComponentId, bytes: Vec<u8>| Op::SetRow {
        id: Target::Existing(oid(*x)),
        row: Row { component, instance: 0, bytes },
    };
    let rows = these
        .iter()
        .flat_map(|x| [set(x, tag_desc(&version()).id(), vec![]), set(x, component("Counts").id(), vec![0; 4])]);
    does(w, 0, rows.collect());
}

/// The first of so many things without a body, 20 m from each other and far from everything else.
const CROWD: u128 = 10_000;

/// The same with `crowd` such things.
fn scripted_among(rows: &[(u128, &str, u32)], crowd: u128) -> World {
    let keys = TestKeys::new(3, 2);
    let mut w = World::new(1, BlobStore::default());
    let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
    w.set_input_settings(settings).expect("within what is allowed");
    w.set_member(keys.key(0), perm::EDITOR | perm::ADMIN);
    let cuboid = |half| Collider { kind: shape_kind::BOX, size: half, ..Collider::default() };
    let long = WIDE * CELLS as f64 / 2.0;
    let slides = RigidBody { density: 200.0, friction: 0.15, linear_damping: 0.0, ..RigidBody::default() };
    let floor = (FLOOR, pos(long, -0.5, 8.0), RigidBody::STATIC_DEFAULT, [long as f32 + 20.0, 0.5, 30.0]);
    let boxes = [(PUSHED, 29.0), (IN_THE_WAY, 34.0), (FAR_AWAY, 84.0)];
    for (id, at, body, half) in
        [floor].into_iter().chain(boxes.map(|(id, x)| (id, pos(x, 0.25, 8.0), slides, [0.25; 3])))
    {
        w.create(oid(id), None, keys.key(0), GENESIS).expect("made");
        w.insert(oid(id), Transform::at(at)).expect("placed");
        w.insert(oid(id), body).expect("a body");
        w.insert(oid(id), cuboid(half)).expect("a shape");
    }
    w.create(oid(SCORE), None, keys.key(0), GENESIS).expect("made");
    for i in 0..crowd {
        let at = pos(300.0 + 20.0 * (i % 64) as f64, 0.5, 300.0 + 20.0 * (i / 64) as f64);
        w.create(oid(CROWD + i), None, keys.key(0), GENESIS).expect("made");
        w.insert(oid(CROWD + i), Transform::at(at)).expect("placed");
    }
    let components = ["Counts", "Pokes", "Score", "Copies", "Near", "Asks", "Looks", "Makes", "Removes"].map(component);
    let mut by = EntryBuilder::new(&keys, 0);
    let mut does = |w: &mut World, ops: Vec<Op>| {
        let t = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let r = w.apply_edit(Frame(0), &by.next(Class::Edit, Frame(0), Bytes::from(t.encode()))).0;
        assert!(matches!(r, Outcome::Applied { .. }), "{r:?}");
    };
    let mut all = vec![tag_desc(&version())];
    all.extend(components.iter().cloned());
    let commit =
        Op::commit_script(AssetTarget::New(0), None, archive().into(), Hash([1; 32]), Hash([2; 32]), MODULE, 0);
    does(&mut w, vec![Op::Register { components: all, modes: vec![] }, commit]);
    assert_eq!(w.end_frame(Frame(0)).activated.len(), 1, "the one member is enough");
    let set = |id: u128, component: ComponentId, bytes: Vec<u8>| Op::SetRow {
        id: Target::Existing(oid(id)),
        row: Row { component, instance: 0, bytes },
    };
    let tagged: BTreeSet<u128> = rows.iter().map(|r| r.0).collect();
    let mut ops: Vec<Op> = tagged.into_iter().map(|id| set(id, tag_desc(&version()).id(), vec![])).collect();
    ops.extend(rows.iter().map(|(id, name, n)| set(*id, component(name).id(), n.to_le_bytes().to_vec())));
    // One edit may only do so much.
    let mut ops = ops.into_iter().peekable();
    while ops.peek().is_some() {
        does(&mut w, ops.by_ref().take(500).collect());
    }
    w
}

/// What came of a small world: how it ended, the score there and where everything happened, whether the boxes lie the same in both, and what is inside at the end, with whatever the
/// script says of it there and where everything happened.
struct Came {
    ran: Result<bool, Failed>,
    score: [Option<u32>; 2],
    same: bool,
    inside: BTreeMap<u128, [[Option<u32>; 2]; 2]>,
    /// What it took, and for how many steps.
    took: (Duration, u64),
    /// Where things went, and whether something names the place that is worked out together with the one far away.
    went: Vec<BTreeSet<CellKey>>,
    names_both: bool,
}

impl Came {
    /// It went well, `x` is inside, and all of the script's numbers are as where everything happened.
    fn is_right(&self, x: &[u128]) {
        assert_eq!(self.ran, Ok(true));
        assert!(self.same, "the boxes lie elsewhere");
        for x in x {
            assert!(self.inside.contains_key(x), "{x} isn't inside: {:?}", self.inside);
        }
        for (x, [here, right]) in &self.inside {
            assert_eq!(here, right, "{x}: {:?}", self.inside);
        }
    }
}

/// The first side pushes a box while they are apart, and the place it lies in is worked out from both histories.
fn worked_out(rows: &[(u128, &str, u32)], runs: Counts) -> Came {
    worked_out_in(scripted(rows), runs)
}

/// The same in `w`.
fn worked_out_in(w: World, runs: Counts) -> Came {
    let keys = TestKeys::new(3, 2);
    let mut all = Source::default();
    let push = Input::Push { object: oid(PUSHED), impulse: [200.0, 0.0, 0.0], at: None };
    // On another chain than that of the edits before.
    let mut by = EntryBuilder::on_chain(&keys, 0, w.line(), 7);
    all.add(by.next(Class::Input, Frame(APART + 6), Bytes::from(push.encode())));
    let machine = |s: Source| {
        let mut m = Machine::new(&w, s);
        m.r = Box::new((*m.r).with_runner(Box::new(runs)));
        m.to(MEET);
        m
    };
    let sides = [machine(all.clone()), machine(Source::default())];
    let x_of = |w: &World| (w.store().world_transform(oid(IN_THE_WAY)).expect("placed").pos - Pos::ORIGIN).0[0];
    assert!(x_of(sides[0].world()) > x_of(&w) + 0.1, "the pushed box never got there: it tests nothing");
    let past = [0, 1].map(|s: usize| sides[s].r.past().expect("notes and states"));
    // What says nothing of its size counts as 1 m large, and so lies in a cell of 32 m.
    let [lies, next, far] = [PUSHED, IN_THE_WAY, FAR_AWAY].map(|x| w.places().cell(oid(x)).expect("a place"));
    assert!(lies != next && next != far && lies != far, "it tests nothing: {lies:?}, {next:?}, {far:?}");
    let cells = BTreeMap::from([(lies, Frame(APART))]);
    let made = sides[0].r.again(Frame(APART), &cells, BTreeMap::new(), past, all.entries.clone());
    let mut again = match made {
        Ok(a) => a,
        Err(e) => {
            let (inside, took) = (BTreeMap::new(), Default::default());
            let (went, names_both) = (Vec::new(), false);
            return Came { ran: Err(e), score: [None; 2], same: false, inside, took, went, names_both };
        }
    };
    let began = std::time::Instant::now();
    let ran = again.run(Frame(MEET), u64::MAX);
    let took = (began.elapsed(), again.counts.stepped);
    let score = |r: &ReplicaImpl<PeWorld>| number(r.world().world().store(), component("Counts").id(), oid(SCORE));
    let same = [PUSHED, IN_THE_WAY].iter().all(|x| state(again.replica(), oid(*x)) == state(&sides[0].r, oid(*x)));
    let says = |r: &ReplicaImpl<PeWorld>, x: u128| {
        ["Counts", "Score"].map(|c| number(r.world().world().store(), component(c).id(), oid(x)))
    };
    let here = |x: &u128| again.replica().world().world().store().exists(oid(*x));
    let inside = [PUSHED, IN_THE_WAY, FAR_AWAY, SCORE].into_iter().filter(here);
    let inside = inside.map(|x| (x, [says(again.replica(), x), says(&sides[0].r, x)])).collect();
    let went = again.went();
    let names_both = went.iter().any(|way| way.contains(&lies) && way.contains(&far));
    let score = [score(again.replica()), score(&sides[0].r)];
    Came { ran, score, same, inside, took, went, names_both }
}

/// Something far away is counted up, and what lies in no place too: the return is worked out as without scripts, and the count in no place goes on as anywhere. Red
/// without a runner in the small world.
#[test]
fn a_script_elsewhere_leaves_a_return_as_it_is() {
    let Came { ran, score, same, .. } = worked_out(&[(FAR_AWAY, "Counts", 0), (SCORE, "Counts", 0)], Counts::default());
    assert_eq!(ran, Ok(true));
    assert!(same, "the push comes to the same");
    // It runs from the step after that of its commit on.
    assert!(score[0] == score[1] && score[0] == Some(MEET as u32 - 1), "{score:?}");
}

/// The pushed box slides into one that a script runs on, in the next place: that joins late, and is counted up as where everything happened. Red with the small world ended by it.
#[test]
fn a_script_on_something_that_joins_late_runs_there() {
    assert_eq!(worked_out(&[], Counts::default()).ran, Ok(true), "without a script");
    worked_out(&[(IN_THE_WAY, "Counts", 0)], Counts::default()).is_right(&[IN_THE_WAY]);
}

/// The pushed box does something to one far away, or goes by it: that one joins, though nothing of it is anywhere near. Red without what a script asked for, and if the map says to the scripts what isn't
/// in the small world.
#[test]
fn what_a_script_inside_goes_by_joins() {
    let far = FAR_AWAY as u32;
    worked_out(&[(PUSHED, "Pokes", far), (FAR_AWAY, "Counts", 0)], Counts::default()).is_right(&[FAR_AWAY]);
    worked_out(&[(PUSHED, "Copies", far), (FAR_AWAY, "Counts", 0)], Counts::default()).is_right(&[FAR_AWAY]);
}

/// The other way round: something far away does something to the pushed box, or to a thing in no place, whether that has a script of its own that writes it in every step or not; or goes by the pushed
/// box, which counts. Red without scripts that run outside.
#[test]
fn a_script_outside_that_goes_by_something_inside_joins() {
    let pokes = |x: u128| (FAR_AWAY, "Pokes", x as u32);
    worked_out(&[pokes(PUSHED), (PUSHED, "Counts", 0)], Counts::default()).is_right(&[FAR_AWAY]);
    for own in ["Score", "Counts"] {
        worked_out(&[pokes(SCORE), (SCORE, own, 0)], Counts::default()).is_right(&[FAR_AWAY]);
    }
    let copies = (FAR_AWAY, "Copies", PUSHED as u32);
    worked_out(&[copies, (PUSHED, "Counts", 0)], Counts::default()).is_right(&[FAR_AWAY]);
}

/// The pushed box counts what is around it, and so does one far away that the pushed one never gets to: it slides into the range of either or out of it. Red without where a script searched, inside and
/// outside. The box 5 m further on comes into its range of 4 m before the two touch, but joins as they touch at the latest, so only the one 55 m away, which comes into its range of 53 m, tells whether it
/// joins by that. The other way round the far one searches 53 m around itself, and the pushed box comes into that.
#[test]
fn what_a_script_finds_around_it_joins() {
    worked_out(&[(PUSHED, "Near", 4)], Counts::default()).is_right(&[IN_THE_WAY]);
    worked_out(&[(PUSHED, "Near", 53)], Counts::default()).is_right(&[FAR_AWAY]);
    worked_out(&[(FAR_AWAY, "Near", 53)], Counts::default()).is_right(&[FAR_AWAY]);
}

/// (Case 45, @chunks-reviewer) The pushed box makes, removes or changes something far away, where nothing came from the place that is worked out: the two places are named together, so that whoever isn't at it
/// hears that something happened there. Red with only the cells named that a thing lay in itself: then only one of the two has it, for good.
#[test]
fn what_a_script_does_far_away_is_named_with_its_place() {
    let (far, made) = (FAR_AWAY as u32, MADE as u32);
    for (what, rows, both) in [
        ("nothing", vec![], false),
        ("a script that runs there does nothing here", vec![(PUSHED, "Score", 0), (FAR_AWAY, "Counts", 0)], false),
        ("changes it", vec![(PUSHED, "Pokes", far), (FAR_AWAY, "Counts", 0)], true),
        ("makes it", vec![(PUSHED, "Makes", made)], true),
        ("removes it", vec![(PUSHED, "Removes", far)], true),
    ] {
        let came = worked_out(&rows, Counts::default());
        assert_eq!(came.ran, Ok(true), "{what}");
        assert!(came.same, "{what}: the boxes lie elsewhere");
        assert_eq!(came.names_both, both, "{what}: {:?}", came.went);
    }
}

/// This machine lacks the module of a script: that matters only if the script would run in the small world. Then it is tried again later, since only this machine
/// lacks it. Red if a missing module always ends it, or never.
#[test]
fn a_missing_module_matters_only_where_its_script_runs() {
    let lacks = Counts { forks_lack: true, ..Counts::default() };
    let Came { ran, same, .. } = worked_out(&[(FAR_AWAY, "Counts", 0)], lacks);
    assert!(ran == Ok(true) && same, "{ran:?}");
    assert_eq!(worked_out(&[(PUSHED, "Counts", 0)], lacks).ran, Err(Failed::Refused));
}

/// (@chunks-reviewer, @engine-architect) What a step of the small world costs beside so many things at rest far away, each with a script that asks for the next one, or for what is within 5 m. None of
/// them has to do with anything inside.
#[test]
#[ignore = "a measurement: run alone with --release"]
fn what_scripts_at_rest_far_away_cost() {
    let of = |name: &'static str, n: u128| {
        let says = |i: u128| if name == "Asks" { (CROWD + (i + 1) % n) as u32 } else { 5 };
        (0..n).map(|i| (CROWD + i, name, says(i))).collect::<Vec<_>>()
    };
    for (name, n) in
        [("", 0), ("Score", 4_000), ("Asks", 1_000), ("Looks", 1_000), ("Asks", 4_000), ("Looks", 4_000), ("", 0)]
    {
        let w = scripted_among(&if name.is_empty() { Vec::new() } else { of(name, n) }, n);
        let mut took: Vec<(f64, u64)> = Vec::new();
        for _ in 0..3 {
            let came = worked_out_in(w.clone(), Counts::default());
            assert!(came.ran == Ok(true) && came.same, "{name}: {:?}", came.ran);
            took.push((came.took.0.as_secs_f64() * 1e3 / came.took.1 as f64, came.took.1));
        }
        println!("{n} x {name}: ms per step, and steps: {took:.3?}");
    }
}
