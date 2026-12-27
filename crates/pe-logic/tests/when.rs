//! Systems that wait for a change (logic.md 3.5b), with `tests/scripts/when`: one runs on an object only when a field it
//! waits for differs from what it last saw there, on every machine alike.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use pe_core::{Frame, Hash, LineId, MemberKey, ObjectId, Offset, Pos};
use pe_logic::manifest;
use pe_logic::run::{self, EngineComponent, Loaded, Logic, RunSettings, StageCtx, StageReport};
use pe_logic::runtime::{self, Fault, Script, Settings};
use pe_sdk::layout::Stage;
use pe_sim::{ComponentDesc, ComponentId, SimStore, Transform};
use pe_world::components::Access;
use pe_world::still::Standing;
use pe_world::{BlobStore, GENESIS, World, perm};

const TAG: ComponentId = ComponentId(ComponentId::FIRST_USER + 1);
const NAMES: [&str; 11] =
    ["Bell", "Rung", "Climb", "Pair", "Seen", "Cell", "Pop", "Grown", "Load", "pe.marks", "pe.stopped"];
const ENGINE: &[EngineComponent<'static>] =
    &[EngineComponent { name: "pe.Transform", id: ComponentId::TRANSFORM, scripts_may_write: true, tag: None }];

fn id(name: &str) -> ComponentId {
    ComponentId(ComponentId::FIRST_USER + 2 + NAMES.iter().position(|n| *n == name).unwrap() as u128)
}

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let s = Settings::default();
    std::thread::Builder::new().stack_size(s.thread_stack()).spawn(f).unwrap().join().unwrap();
}

fn build(dir: &Path, target: PathBuf) -> Vec<u8> {
    let tools = pe_logic::build::Toolchain::current().unwrap();
    pe_logic::build::build(&tools, dir, &pe_logic::build::engine_sdk(), &target).unwrap_or_else(|e| panic!("{e}"))
}

fn source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/when")
}

fn wasm() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| build(&source(), Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts")))
}

/// The script with `ring` waiting for the bell's size too.
fn wider() -> Vec<u8> {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("when-v2");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("pe-sdk");
    let sdk = sdk.to_str().unwrap().replace('\\', "/");
    for file in ["Cargo.toml", "Cargo.lock", "src/lib.rs"] {
        let text = std::fs::read_to_string(source().join(file)).unwrap();
        let text =
            text.replace("../../../../pe-sdk", &sdk).replace("when: [Bell { pulls }]", "when: [Bell { pulls, size }]");
        std::fs::write(dir.join(file), text).unwrap();
    }
    build(&dir, dir.join("target"))
}

fn running(store: &SimStore, wasm: &[u8], settings: RunSettings) -> Logic {
    let s = Settings::default();
    let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm).unwrap();
    let m = run::read_manifest(&script).unwrap();
    let mut logic = Logic::new(settings);
    let l = Loaded::bind(Hash([7; 32]), script, m, &NAMES.map(id), TAG, ENGINE, store.registry());
    logic.insert(l.unwrap_or_else(|e| panic!("{e}")));
    logic
}

struct Machine {
    store: SimStore,
    logic: Logic,
    settings: RunSettings,
    next: u128,
    /// Objects somebody holds.
    held: Vec<ObjectId>,
    /// Whether the stages report what each script touched and read.
    touches: bool,
    /// Where nobody is.
    stands: Option<Arc<Standing>>,
}

impl Machine {
    fn new(settings: RunSettings) -> Machine {
        let s = Settings::default();
        let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm()).unwrap();
        let m = run::read_manifest(&script).unwrap();
        let mut registry = pe_sim::Registry::new();
        registry.register(ComponentDesc::new(TAG, "pe.tag", Vec::new()).unwrap()).unwrap();
        for c in m.components.iter().filter(|c| manifest::is_own(&c.name)) {
            registry.register(run::component_desc(c, id(&c.name)).unwrap()).unwrap();
        }
        let store = SimStore::new(Arc::new(registry), 5);
        let logic = running(&store, wasm(), settings);
        Machine { store, logic, settings, next: 1, held: Vec::new(), touches: true, stands: None }
    }

    /// The same world on a machine that has run nothing yet.
    fn joiner(&self) -> Machine {
        let logic = running(&self.store, wasm(), self.settings);
        let (store, held) = (self.store.clone(), self.held.clone());
        Machine {
            store,
            logic,
            settings: self.settings,
            next: self.next,
            held,
            touches: self.touches,
            stands: self.stands.clone(),
        }
    }

    fn object(&mut self, rows: &[(&str, &[u32])]) -> ObjectId {
        let o = ObjectId::from_u128(self.next);
        self.next += 1;
        self.store.create(o).unwrap();
        self.store.insert_raw(TAG, o, &[]).unwrap();
        rows.iter().for_each(|(name, row)| self.set(name, o, row));
        o
    }

    fn bell(&mut self) -> ObjectId {
        self.object(&[("Bell", &[3, 1]), ("Rung", &[0, 0])])
    }

    fn set(&mut self, name: &str, o: ObjectId, row: &[u32]) {
        let bytes: Vec<u8> = row.iter().flat_map(|w| w.to_le_bytes()).collect();
        self.store.insert_raw(id(name), o, &bytes).unwrap();
    }

    fn row(&self, name: &str, o: ObjectId) -> Vec<u32> {
        let row = self.store.get_raw(id(name), o).unwrap();
        row.chunks(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect()
    }

    fn reports(&mut self, f: u64) -> [StageReport; 2] {
        let r = self.stages(f);
        assert!(r.iter().all(|r| r.looks_missed == 0), "frame {f}: a look had left an object out");
        assert!(r.iter().all(|r| r.failures().is_empty()), "frame {f}: {:?} {:?}", r[0].failures(), r[1].failures());
        r
    }

    fn stages(&mut self, f: u64) -> [StageReport; 2] {
        self.store.set_frame(Frame(f));
        let none = BTreeSet::new();
        let held = self.held.clone();
        let guard: run::Guard = Arc::new(move |o| held.contains(&o));
        let any: run::Validate = Arc::new(|_, _, _| Ok(()));
        [Stage::PrePhysics, Stage::PostPhysics].map(|stage| {
            let mut ctx = StageCtx::new(LineId::origin(), 60, stage, &none);
            (ctx.touches, ctx.stands) = (self.touches, self.stands.clone());
            (ctx.guard, ctx.validate) = (Some(Arc::clone(&guard)), Some(Arc::clone(&any)));
            self.logic.run_stage(&mut self.store, &mut ctx)
        })
    }

    /// One frame here and on a joiner, which must do the same: how many runs.
    fn frame(&mut self, f: u64) -> u32 {
        let mut j = self.joiner();
        let of = |r: [StageReport; 2]| (r[0].calls + r[1].calls, r[1].turns, r[0].waiting + r[1].waiting);
        let (a, b) = (of(self.reports(f)), of(j.reports(f)));
        assert_eq!((a, self.hash()), (b, j.hash()), "frame {f}");
        a.0
    }

    fn hash(&self) -> u64 {
        self.store.checked_state_hash().unwrap()
    }
}

/// How much one run of `ring` takes.
fn one_run() -> u64 {
    let mut m = Machine::new(RunSettings::default());
    let o = m.bell();
    m.reports(1);
    m.set("Bell", o, &[4, 1]);
    m.reports(2)[1].turns
}

#[test]
fn a_system_runs_only_where_a_field_it_waits_for_changed() {
    big_stack(|| {
        let mut m = Machine::new(RunSettings::default());
        let (a, b) = (m.bell(), m.bell());
        assert_eq!(m.frame(1), 0, "a first value is no change");
        assert_eq!(m.frame(2), 0);
        m.set("Bell", a, &[4, 1]);
        assert_eq!((m.frame(3), m.row("Rung", a), m.row("Rung", b)), (1, vec![1, 4], vec![0, 0]));
        assert_eq!(m.frame(4), 0, "once");
        m.set("Bell", a, &[4, 1]);
        assert_eq!(m.frame(5), 0, "the same value");
        m.set("Bell", b, &[3, 9]);
        assert_eq!(m.frame(6), 0, "a field it doesn't wait for");
        m.set("Bell", b, &[3, 1]);
        m.set("Rung", b, &[70, 0]);
        assert_eq!(m.frame(7), 0, "nor what it writes");
        m.set("Bell", b, &[2, 1]);
        assert_eq!((m.frame(8), m.row("Rung", b)), (1, vec![71, 2]));
        // At rest it costs nothing, and joining the script to one more object starts nothing.
        let r = m.reports(9);
        assert_eq!((r[1].turns, r[1].calls), (0, 0));
        m.bell();
        assert_eq!(m.frame(10), 0);
    });
}

/// A step goes over the few objects that changed, however many others wait. Red: look at every bound object.
#[test]
fn objects_at_rest_cost_a_waiting_system_nothing() {
    big_stack(|| {
        let [few, many] = [5, 700].map(|others| {
            let mut m = Machine::new(RunSettings::default());
            m.touches = false;
            let o = m.bell();
            for _ in 0..others {
                m.bell();
                m.object(&[("Climb", &[0, 0])]);
            }
            let mut f = 0;
            let mut step = |m: &mut Machine| {
                f += 1;
                assert!(f < 100, "never at rest");
                m.reports(f).iter().map(|r| r.join_steps).sum::<u64>()
            };
            while step(&mut m) != 0 {}
            m.set("Bell", o, &[4, 1]);
            let mut gone_over = vec![step(&mut m)];
            while gone_over.last() != Some(&0) {
                gone_over.push(step(&mut m));
            }
            assert_eq!(m.row("Rung", o), [1, 4]);
            gone_over
        });
        assert_eq!(few, many, "objects gone over in each step, until all are at rest again");
    });
}

/// The first of `n` objects lies nowhere, the others where nobody is, or, if `somebody`, where everybody is.
fn world_of(n: u128, somebody: bool) -> World {
    let me = MemberKey([1; 32]);
    let mut w = World::new(1, BlobStore::default());
    // A member who hasn't signed yet where they are counts as being everywhere.
    if somebody {
        w.set_member(me, perm::EDITOR | perm::ADMIN);
    }
    let settings = ObjectId::from_u128(1 << 60);
    w.create(settings, None, me, GENESIS).unwrap();
    w.set_access(settings, Access::default()).unwrap();
    if !somebody {
        w.set_sim_range(1).unwrap();
    }
    for i in 1..=n {
        let id = ObjectId::from_u128(i);
        w.create(id, None, me, GENESIS).unwrap();
        if i > 1 {
            let at = Pos::ORIGIN.checked_add(Offset([5.0 + 3.0 * i as f64, 5.0, 5.0])).unwrap();
            w.insert(id, Transform::at(at)).unwrap();
        }
    }
    w
}

/// (@chunks-reviewer) After loading, a runner has never seen any of the things that wait. Those that lie where nobody is cost nothing from the third step on, however many there are, and a change that comes
/// to one of them costs that one. Once somebody comes it starts, once, and nothing else does. Red with what stands asked about in every step: then it never is at rest.
#[test]
fn what_waits_where_nobody_is_costs_nothing() {
    big_stack(|| {
        let [few, many] = [5, 700].map(|others| {
            let mut m = Machine::new(RunSettings::default());
            m.touches = false;
            let all: Vec<ObjectId> = (0..=others).map(|_| m.bell()).collect();
            let [alone, together] = [false, true].map(|somebody| world_of(others + 1, somebody));
            let mut f = 0;
            // Each step asks anew who is where, as a game does.
            let mut step = |m: &mut Machine, w: &World| {
                f += 1;
                assert!(f < 100, "never at rest");
                m.stands = Some(Arc::new(w.standing(Vec::new())));
                m.reports(f).iter().map(|r| r.join_steps).sum::<u64>()
            };
            assert!(m.stands.is_none() && step(&mut m, &alone) > others as u64, "all are new to it");
            assert!(m.stands.as_ref().is_some_and(|s| s.stands(all[3]) && !s.stands(all[0])));
            step(&mut m, &alone);
            let mut gone_over = vec![step(&mut m, &alone)];
            for bell in [all[0], all[3]] {
                m.set("Bell", bell, &[4, 1]);
                gone_over.extend((0..5).map(|_| step(&mut m, &alone)));
                assert_eq!(gone_over.last(), Some(&0));
            }
            assert_eq!([0, 3].map(|n| m.row("Rung", all[n])), [vec![1, 4], vec![0, 0]]);
            step(&mut m, &together);
            step(&mut m, &together);
            let rung: Vec<u32> = all.iter().map(|o| m.row("Rung", *o)[0]).collect();
            assert_eq!((rung[0], rung[3], rung.iter().sum::<u32>()), (1, 1, 2));
            gone_over
        });
        assert_eq!(few, many, "objects gone over in each step");
    });
}

/// (@chunks-reviewer) Something that a waiting system never saw lies where nobody is, and in the step in which it is looked at first the budget is used up before that system's turn. It gets its first mark
/// as soon as there is one again, as on a machine that only starts then. Red with it forgotten once it was looked at: it had none here until somebody came.
#[test]
fn a_first_mark_where_nobody_is_isn_t_lost_when_the_budget_runs_out() {
    big_stack(|| {
        const STEP: u64 = 8_000_000;
        let settings = RunSettings { fuel_per_step: STEP, ..Default::default() };
        let load = |spins: u32| {
            let mut m = Machine::new(settings);
            let o = m.object(&[("Load", &[0, spins])]);
            m.reports(1);
            m.set("Load", o, &[1, spins]);
            (m, o)
        };
        let fuel = |spins: u32| load(spins).0.stages(2).iter().map(|r| r.fuel).sum::<u64>();
        // Eight systems, each with nearly the most that one run may use.
        let per_spin = (fuel(2_000) - fuel(1_000)) as f64 / 8_000.0;
        let (mut m, heavy) = load(((STEP / 4) as f64 * 0.9 / per_spin) as u32);
        let new = m.object(&[("Pair", &[1, 1]), ("Seen", &[0])]);
        let w = world_of(2, false);
        m.stands = Some(Arc::new(w.standing(Vec::new())));
        assert!(m.stands.as_ref().is_some_and(|s| s.stands(new) && !s.stands(heavy)));
        let r = m.stages(2);
        assert!(r.iter().flat_map(|r| r.failures()).any(|f| matches!(f.fault, Fault::StepFuel { .. })), "budget left");
        let marks = |m: &Machine| m.store.get_raw(id("pe.marks"), new).map(<[u8]>::to_vec);
        assert_eq!(marks(&m), None, "it tests nothing");
        m.set("Load", heavy, &[1, 0]);
        let mut j = m.joiner();
        for f in 3..=4 {
            m.stages(f);
            j.stages(f);
        }
        assert!(marks(&m).is_some() && marks(&m) == marks(&j), "{:?} {:?}", marks(&m), marks(&j));
        assert_eq!(m.row("Seen", new), [0], "nobody is there");
        assert_eq!(m.hash(), j.hash());
    });
}

/// A change that where the system looks has missed: the rolling check finds it within one round, and it runs in that same
/// pass, once. Red: only links are compared.
#[test]
fn a_missed_change_is_found_within_a_round() {
    big_stack(|| {
        let mut m = Machine::new(RunSettings::default());
        let bells: Vec<_> = (0..30).map(|_| m.bell()).collect();
        for f in 1..=4 {
            m.reports(f);
        }
        // Four objects a look: the ones compared last, so a whole round goes by before they are again.
        m.set("Bell", bells[13], &[9, 1]);
        m.logic.spoil_looks();
        let mut f = 5;
        while m.stages(f).iter().all(|r| r.looks_missed == 0) {
            assert_eq!(m.row("Rung", bells[13]), [0, 0], "left out");
            f += 1;
            assert!(f < 13, "a round without a find");
        }
        assert!(f > 5, "the test's change was compared at once");
        assert_eq!(m.row("Rung", bells[13]), [1, 9]);
        assert_eq!(m.frame(20), 0);
    });
}

/// What the system writes itself doesn't start it again, but what somebody else writes there does.
#[test]
fn a_system_that_writes_what_it_waits_for_runs_once() {
    big_stack(|| {
        let mut m = Machine::new(RunSettings::default());
        let o = m.object(&[("Climb", &[0, 0])]);
        m.frame(1);
        m.set("Climb", o, &[1, 0]);
        assert_eq!((m.frame(2), m.row("Climb", o)), (1, vec![11, 1]));
        assert_eq!((m.frame(3), m.row("Climb", o)), (0, vec![11, 1]));
        m.set("Climb", o, &[12, 1]);
        assert_eq!((m.frame(4), m.row("Climb", o)), (1, vec![22, 2]));
    });
}

/// A hold refuses what the system writes to the object's place. It ran once for the change, and that is all: not in every
/// step of the hold, nor when it ends. Red: the mark holds what the system wanted to write.
#[test]
fn a_refused_write_doesnt_start_it_again() {
    big_stack(|| {
        let mut m = Machine::new(RunSettings::default());
        let o = m.object(&[("Grown", &[0])]);
        let to = |m: &mut Machine, scale: f32| {
            m.store.insert(o, Transform { scale: [scale; 3], ..Transform::default() }).unwrap();
        };
        let is = |m: &Machine| (m.store.get::<Transform>(o).unwrap().scale[0], m.row("Grown", o)[0]);
        to(&mut m, 1.0);
        assert_eq!((m.frame(1), is(&m)), (0, (1.0, 0)));
        m.held = vec![o];
        to(&mut m, 3.0);
        assert_eq!((m.frame(2), is(&m)), (1, (3.0, 1)));
        assert_eq!((m.frame(3), is(&m)), (0, (3.0, 1)));
        m.held.clear();
        assert_eq!((m.frame(4), is(&m)), (0, (3.0, 1)));
        to(&mut m, 5.0);
        assert_eq!((m.frame(5), is(&m)), (1, (10.0, 2)));
    });
}

#[test]
fn a_whole_component_counts_field_by_field() {
    big_stack(|| {
        let mut m = Machine::new(RunSettings::default());
        let o = m.object(&[("Pair", &[1, 2]), ("Seen", &[0])]);
        m.frame(1);
        m.set("Pair", o, &[1, 3]);
        m.frame(2);
        m.set("Pair", o, &[3, 1]);
        m.frame(3);
        assert_eq!((m.frame(4), m.row("Seen", o)), (0, vec![2]));
    });
}

/// Each run sees other objects as they were before the pass, whichever ran first.
#[test]
fn a_run_sees_others_as_they_were_before_the_pass() {
    big_stack(|| {
        let mut m = Machine::new(RunSettings::default());
        let (a, b) = (ObjectId::from_u128(1), ObjectId::from_u128(2));
        let to = |o: ObjectId, go: u32, v: u32| [0, 0, o.to_u128() as u32, 0, go, v];
        m.object(&[("Cell", &to(b, 0, 100))]);
        m.object(&[("Cell", &to(a, 0, 200))]);
        m.frame(1);
        m.set("Cell", a, &to(b, 1, 100));
        m.set("Cell", b, &to(a, 1, 200));
        assert_eq!(m.frame(2), 2);
        assert_eq!([m.row("Cell", a)[5], m.row("Cell", b)[5]], [201, 101]);
    });
}

/// Many it is due on fail in one step, whether they panic or ask for what can't be done: it stops on those, and what it
/// does on the others in that step stays. Red: a command that fails is nobody's in particular.
#[test]
fn a_waiting_system_stops_only_on_the_objects_it_fails_on() {
    big_stack(|| {
        for panics in [true, false] {
            let mut m = Machine::new(RunSettings::default());
            let all: Vec<_> = (0..12).map(|_| m.object(&[("Pop", &[0])])).collect();
            m.frame(1);
            let (good, bad): (Vec<_>, Vec<_>) = all.iter().partition(|o| o.to_u128() % 6 == 0);
            for &o in &all {
                m.set("Pop", o, &[if panics && bad.contains(&o) { 666 } else { 5 }]);
            }
            if !panics {
                // The object each would make is there already.
                for &o in &bad {
                    m.store.create(ObjectId::spawned(LineId::origin(), o, Frame(2), 0)).unwrap();
                }
            }
            let mut j = m.joiner();
            let (r, there) = (m.stages(2), j.stages(2));
            assert_eq!((r[0].stops.clone(), m.hash()), (there[0].stops.clone(), j.hash()));
            assert!(r.iter().all(|r| r.faults.is_empty()), "{:?}", r[0].faults);
            assert_eq!(r[0].stops.iter().map(|s| s.object).collect::<BTreeSet<_>>(), bad.iter().copied().collect());
            assert_eq!(r[0].created.iter().map(|c| c.1).collect::<Vec<_>>(), good);
            for &o in &all {
                m.set("Pop", o, &[6]);
            }
            let r = m.stages(3);
            assert!(r[0].failures().is_empty(), "{:?}", r[0].failures());
            assert_eq!(r[0].created.iter().map(|c| c.1).collect::<Vec<_>>(), good, "it rests on the others");
        }
    });
}

#[test]
fn a_command_of_a_run_happens() {
    big_stack(|| {
        let mut m = Machine::new(RunSettings::default());
        let o = m.object(&[("Pop", &[0])]);
        m.frame(1);
        m.set("Pop", o, &[5]);
        let made = m.reports(2)[0].created.clone();
        assert_eq!((made.len(), made[0].1), (1, o));
        assert_eq!(m.row("Seen", made[0].0), [5]);
        assert!(m.reports(3)[0].created.is_empty());
    });
}

/// A version that waits for one more field starts nothing; one that changed nothing about it keeps what it saw, so a
/// change just before isn't lost. Red: a mark that doesn't say what it is for.
#[test]
fn a_new_version_that_waits_for_more_starts_nothing() {
    big_stack(|| {
        let mut m = Machine::new(RunSettings::default());
        let o = m.bell();
        m.frame(1);
        m.set("Bell", o, &[4, 1]);
        m.logic = running(&m.store, wasm(), m.settings);
        m.reports(2);
        assert_eq!(m.row("Rung", o), [1, 4]);
        m.logic = running(&m.store, &wider(), m.settings);
        m.reports(3);
        assert_eq!(m.row("Rung", o), [1, 4]);
        m.set("Bell", o, &[4, 2]);
        m.reports(4);
        assert_eq!(m.row("Rung", o), [2, 4]);
    });
}

/// More changes in one step than may run: the rest wait, none is lost, and nobody's script stops. But every object is seen
/// for the first time at once, so a change right after that is one. Red: first looks take turns too.
#[test]
fn changes_that_dont_fit_wait_and_first_looks_never_do() {
    big_stack(|| {
        let mut m = Machine::new(RunSettings { fuel_per_step: one_run() * 20, ..Default::default() });
        let bells: Vec<_> = (0..100).map(|_| m.bell()).collect();
        assert_eq!(m.frame(1), 0);
        m.set("Bell", bells[99], &[50, 1]);
        assert_eq!((m.frame(2), m.row("Rung", bells[99])), (1, vec![1, 50]));
        for &o in &bells {
            m.set("Bell", o, &[60, 1]);
        }
        let before = m.store.clone();
        // This system's own share of the turns and the half that is free: 5 times the fuel of a run that also wakes the
        // script, which only a frame's first does.
        let runs: Vec<u32> = (3..=25).map(|f| m.frame(f)).collect();
        assert!((10..=60).contains(&runs[0]) && runs.iter().sum::<u32>() == 100, "{runs:?}");
        for (k, &o) in bells.iter().enumerate() {
            assert_eq!(m.row("Rung", o), [1 + (k == 99) as u32, 60], "bell {k}");
        }
        let end = m.hash();
        m.store = before;
        for f in 3..=25 {
            m.frame(f);
        }
        assert_eq!(m.hash(), end, "after a rollback");
    });
}

/// New objects that change right away, more in every step than may run, don't keep an old one from its turn. Red: a first
/// look gives an object no place among those that wait, so it goes before all that have run.
#[test]
fn new_objects_dont_keep_an_old_one_waiting() {
    big_stack(|| {
        let mut m = Machine::new(RunSettings { fuel_per_step: one_run() * 20, ..Default::default() });
        let mut news: VecDeque<Vec<ObjectId>> = VecDeque::new();
        let mut old = None;
        for f in 1..=30u32 {
            // The old one comes after some new ones, so its id doesn't help it.
            news.push_back((0..60).map(|_| m.bell()).collect());
            let old = *old.get_or_insert_with(|| m.bell());
            if news.len() > 3 {
                for o in news.pop_front().unwrap() {
                    m.store.destroy(o).unwrap();
                }
            }
            for &o in news.iter().rev().skip(1).flatten().chain([&old]) {
                m.set("Bell", o, &[f, 1]);
            }
            m.frame(u64::from(f));
            // It was seen in the first step, and hears each change within a few.
            assert!(f < 6 || f - m.row("Rung", old)[1] < 6, "frame {f}: {:?}", m.row("Rung", old));
        }
    });
}

/// Every system that is due gets a run, whatever it takes. So what a script's heavy ones use beyond their turns comes out
/// of the budget of all scripts, and too much of it stops the script. Red: nobody counts it.
#[test]
fn what_heavy_systems_use_beyond_their_turns_can_stop_their_script() {
    big_stack(|| {
        let due = |settings: RunSettings, spins: u32| {
            let mut m = Machine::new(settings);
            let o = m.object(&[("Load", &[0, spins])]);
            m.reports(1);
            m.set("Load", o, &[1, spins]);
            let r = m.stages(2);
            let used = (r[1].work + r[1].turns, r.iter().map(|r| r.fuel).sum::<u64>());
            (used, r.into_iter().flat_map(|r| r.failures()).collect::<Vec<_>>())
        };
        const STEP: u64 = 8_000_000;
        let settings = RunSettings { fuel_per_step: STEP, ..Default::default() };
        let per_1000 = (due(settings, 2_000).0.1 - due(settings, 1_000).0.1) as f64 / 8.0;
        // All eight use this part of the most one run may, a quarter of the budget.
        let part = |p: f64| due(settings, ((STEP / 4) as f64 * p / per_1000 * 1000.0) as u32);
        let ((used, ran), faults) = part(0.5);
        assert!(faults.is_empty(), "{faults:?}");
        assert!(used >= ran && ran > STEP * 9 / 10, "all of it counts: {used}, {ran}");
        let ((used, ran), faults) = part(0.9);
        assert!(matches!(faults[..], [ref f] if matches!(f.fault, Fault::StepFuel { .. })), "{faults:?}");
        // The turns and the budget, and the run that went beyond them.
        assert!(used <= STEP * 3 / 2 && ran <= STEP * 7 / 4, "{used}, {ran}");
    });
}
