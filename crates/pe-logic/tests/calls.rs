//! Exposed methods (logic.md 3.8), with `tests/scripts/door` (the methods) and `tests/scripts/button` (their caller): a
//! call runs at once with the callee's rights, its rows land with the caller's, and what can go wrong is an error for the
//! caller or a fault for whoever caused it, the same on every machine.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use pe_core::{Frame, Hash, LineId, MemberKey, ObjectId};
use pe_logic::feed::{Mode, PerField, PerPlayer, Published, Selector};
use pe_logic::manifest::{self, Manifest};
use pe_logic::run::{self, EngineComponent, Loaded, Logic, Reset, RunSettings, StageCtx, StageReport};
use pe_logic::runtime::{self, Fault, Script, Settings};
use pe_sdk::layout::Stage;
use pe_sim::{ComponentDesc, ComponentId, SimStore};
use pe_world::acts::{Launch, StageActs};
use pe_world::components::{RigidBody, body_kind};

const DOOR: Hash = Hash([1; 32]);
const BUTTON: Hash = Hash([2; 32]);
const OTHER: Hash = Hash([3; 32]);

/// `Lock.state`.
const OPEN: u32 = 0;
const SHUT: u32 = 1;
const PANICS: u32 = 2;
const HANGS: u32 = 3;
const SPOILS: u32 = 4;
const COUNTS: u32 = 5;
/// `Button.does`.
const OPENS: u32 = 1;
const OPENS_AND_PANICS: u32 = 2;
const GROWS: u32 = 3;
const KNOCKS: u32 = 4;
const KNOCKS_AND_PANICS: u32 = 5;
/// `knock`'s kinds.
const LEAVES: u32 = 1;
const LEAVES_AND_PANICS: u32 = 2;
const DESTROYS: u32 = 3;
const THROWS: u32 = 4;
const LEAVES_TOO_MANY: u32 = 5;
const BREAKS: u32 = 6;
const FORCES_NAN: u32 = 7;
const KNOCKS_AND_MAKES: u32 = 8;
const CLOCKS: u32 = 9;
const ASKS: u32 = 10;
const ASKS_AND_PANICS: u32 = 11;
const LOCKS_UP: u32 = 12;
/// `Pressed.result`.
const GONE: u32 = 1;
const NO_METHOD: u32 = 2;
const STOPPED: u32 = 3;
const BUSY: u32 = 4;
const CIRCLE: u32 = 5;
const OFF: u32 = 7;
const OPENED: u32 = 100;
const NOT_OPENED: u32 = 101;

/// Each script's own component ids start here, its tag first.
fn base(key: Hash) -> u128 {
    ComponentId::FIRST_USER + 1 + 100 * key.0[0] as u128
}

fn tag(key: Hash) -> ComponentId {
    ComponentId(base(key))
}

/// The id of component `name` of script `key`.
fn id(key: Hash, name: &str) -> ComponentId {
    let names: &[&str] =
        if key == DOOR { &["Door", "Lock", "Seen", "Knock"] } else { &["Button", "Pressed", "Wedge", "Gauge", "Tip"] };
    if name == pe_world::script::STOPS_NAME {
        return ComponentId(base(key) + 50);
    }
    ComponentId(base(key) + 1 + names.iter().position(|n| *n == name).unwrap() as u128)
}

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let s = Settings::default();
    std::thread::Builder::new().stack_size(s.thread_stack()).spawn(f).unwrap().join().unwrap();
}

fn load(name: &str) -> (Script, Manifest) {
    static DOOR_WASM: OnceLock<Vec<u8>> = OnceLock::new();
    static BUTTON_WASM: OnceLock<Vec<u8>> = OnceLock::new();
    let wasm = if name == "door" { &DOOR_WASM } else { &BUTTON_WASM };
    let wasm = wasm.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("scripts").join(name);
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
        let tools = pe_logic::build::Toolchain::current().unwrap();
        pe_logic::build::build(&tools, &dir, &pe_logic::build::engine_sdk(), &target).unwrap_or_else(|e| panic!("{e}"))
    });
    let s = Settings::default();
    let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm).unwrap();
    let m = run::read_manifest(&script).unwrap();
    (script, m)
}

/// Which scripts a machine runs: each one's key, the module, the script it calls, and its age.
type Scripts = Vec<(Hash, &'static str, Hash, u64)>;

fn door_and_button() -> Scripts {
    vec![(DOOR, "door", DOOR, 0), (BUTTON, "button", DOOR, 1)]
}

/// One machine: its store and its runner.
struct Machine {
    store: SimStore,
    logic: Logic,
    scripts: Scripts,
    /// The world's side of the physical commands, if there is one.
    acts: Option<StageActs>,
    per_player: Option<Arc<dyn PerPlayer>>,
}

/// `Door.angle` is decoupled, and one member published this for every door.
struct Angle([u8; 4]);

impl PerPlayer for Angle {
    fn any(&self, c: ComponentId) -> bool {
        c == id(DOOR, "Door")
    }
    fn fields(&self, _: ObjectId, c: ComponentId, _: u16) -> Vec<PerField> {
        let angle = PerField { field: 0, mode: Mode::Decoupled, selector: Selector::Latest };
        if self.any(c) { vec![angle] } else { Vec::new() }
    }
    fn feed(&self, _: ObjectId, _: ComponentId, _: u16) -> Vec<Published<'_>> {
        vec![Published { member: MemberKey([1; 32]), value: &self.0, frame: 0, order: 0 }]
    }
    fn members(&self) -> &[MemberKey] {
        &[MemberKey([1; 32])]
    }
    fn holder(&self, _: ObjectId) -> Option<MemberKey> {
        None
    }
    fn owner(&self, _: ObjectId) -> Option<MemberKey> {
        None
    }
}

fn runner(scripts: &[(Hash, &'static str, Hash, u64)], store: &SimStore, settings: RunSettings) -> Logic {
    let mut logic = Logic::new(settings);
    for &(key, name, calls, born) in scripts {
        let (script, mut m) = load(name);
        m.uses.iter_mut().for_each(|u| u.asset = calls.0);
        let own: Vec<ComponentId> =
            m.components.iter().filter(|c| manifest::is_own(&c.name)).map(|c| id(key, &c.name)).collect();
        let table = [
            EngineComponent { name: "pe.Transform", id: ComponentId::TRANSFORM, scripts_may_write: true, tag: None },
            EngineComponent { name: "door.Door", id: id(DOOR, "Door"), scripts_may_write: true, tag: Some(tag(DOOR)) },
        ];
        let l = Loaded::bind(key, script, m, &own, tag(key), &table, store.registry());
        let mut l = l.unwrap_or_else(|e| panic!("{e}"));
        l.set_born(Frame(born));
        logic.insert(l);
    }
    logic
}

impl Machine {
    fn new(scripts: Scripts) -> Machine {
        let mut registry = pe_world::components::engine_registry();
        let named = scripts.iter().map(|s| (s.0, s.1));
        for (key, name) in BTreeSet::from([(DOOR, "door"), (BUTTON, "button"), (OTHER, "button")])
            .into_iter()
            .chain(named)
            .collect::<BTreeSet<_>>()
        {
            registry.register(ComponentDesc::new(tag(key), "pe.tag", Vec::new()).unwrap()).unwrap();
            for c in load(name).1.components.iter().filter(|c| manifest::is_own(&c.name)) {
                registry.register(run::component_desc(c, id(key, &c.name)).unwrap()).unwrap();
            }
        }
        let store = SimStore::new(Arc::new(registry), 0x5eed);
        let logic = runner(&scripts, &store, RunSettings::default());
        Machine { store, logic, scripts, acts: None, per_player: None }
    }

    fn object(&mut self, n: u128, key: Hash, rows: &[(&str, Vec<u8>)]) -> ObjectId {
        let o = ObjectId::from_u128(n);
        self.store.create(o).unwrap();
        self.carry(o, key, rows);
        o
    }

    /// Attaches script `key` to an object, with these rows.
    fn carry(&mut self, o: ObjectId, key: Hash, rows: &[(&str, Vec<u8>)]) {
        self.store.insert_raw(tag(key), o, &[]).unwrap();
        for (name, row) in rows {
            self.store.insert_raw(id(key, name), o, row).unwrap();
        }
    }

    fn door(&mut self, n: u128, lock: u32) -> ObjectId {
        self.object(n, DOOR, &[("Door", vec![0; 8]), ("Lock", words(&[lock])), ("Seen", vec![0; 4])])
    }

    fn button(&mut self, n: u128, key: Hash, door: ObjectId, does: u32, force: f32) -> ObjectId {
        let mut row = Vec::new();
        let v = door.to_u128();
        row.extend_from_slice(&((v >> 64) as u64).to_le_bytes());
        row.extend_from_slice(&(v as u64).to_le_bytes());
        row.extend(words(&[does, force.to_bits()]));
        self.object(n, key, &[("Button", row), ("Pressed", vec![0; 12])])
    }

    /// A button that gives its door a knock of this kind.
    fn knocker(&mut self, n: u128, door: ObjectId, does: u32, kind: u32) -> ObjectId {
        self.button(n, BUTTON, door, does | kind << 8, 0.0)
    }

    fn lock(&mut self, door: ObjectId, state: u32) {
        self.store.insert_raw(id(DOOR, "Lock"), door, &words(&[state])).unwrap();
    }

    fn step(&mut self, f: u64) -> StageReport {
        self.step_with(f, &BTreeSet::new(), &[])
    }

    /// The frame's first logic stage, with these scripts faulted in the world and these objects held.
    fn step_with(&mut self, f: u64, faulted: &BTreeSet<Hash>, held: &[ObjectId]) -> StageReport {
        self.store.set_frame(Frame(f));
        let mut ctx = StageCtx::new(LineId::origin(), 60, Stage::PrePhysics, faulted);
        let held = held.to_vec();
        ctx.guard = Some(Arc::new(move |o| held.contains(&o)));
        ctx.validate = Some(Arc::new(|_, _, _| Ok(())));
        ctx.acts = self.acts.as_ref();
        ctx.per_player = self.per_player.clone();
        self.logic.run_stage(&mut self.store, &mut ctx)
    }

    fn word(&self, key: Hash, name: &str, o: ObjectId, k: usize) -> u32 {
        let row = self.store.get_raw(id(key, name), o).unwrap();
        u32::from_le_bytes(row[4 * k..4 * k + 4].try_into().unwrap())
    }

    fn float(&self, key: Hash, name: &str, o: ObjectId, k: usize) -> f32 {
        f32::from_bits(self.word(key, name, o, k))
    }

    /// A door's angle and how often it was opened.
    fn angle(&self, door: ObjectId) -> (f32, u32) {
        (self.float(DOOR, "Door", door, 0), self.word(DOOR, "Door", door, 1))
    }

    /// What a button's last press came to.
    fn result(&self, key: Hash, button: ObjectId) -> u32 {
        self.word(key, "Pressed", button, 0)
    }
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// Whose systems and methods failed, and how.
fn faults(r: &StageReport) -> Vec<(Hash, &'static str, Fault)> {
    let name = |s: String| ["open", "press", "knock", "angle", ""].into_iter().find(|n| *n == s).expect("a known name");
    r.failures().into_iter().map(|f| (f.script, name(f.system), f.fault)).collect()
}

/// The objects each script stopped on.
fn stopped(r: &StageReport) -> Vec<(Hash, ObjectId)> {
    r.stops.iter().map(|s| (s.script, s.object)).collect()
}

/// Three buttons push one door in one step: each call sees what the ones before it wrote, by a method and by `ctx.get`
/// alike, and the door's own system that reads the angle runs after them, in the same step.
#[test]
fn callers_in_one_step_add_up_and_a_reader_runs_after_them() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let door = m.door(1, OPEN);
        let buttons = [0.5, 1.0, 2.0].map(|f| m.button(10 + f as u128, BUTTON, door, OPENS, f));
        let idle = m.door(2, OPEN);
        let r = m.step(0);
        assert_eq!(faults(&r), []);
        assert_eq!(m.angle(door), (3.5, 3));
        for (b, angle) in buttons.into_iter().zip([0.5, 1.5, 3.5]) {
            assert_eq!(m.result(BUTTON, b), OPENED);
            assert_eq!((m.float(BUTTON, "Pressed", b, 1), m.float(BUTTON, "Pressed", b, 2)), (angle, angle));
        }
        assert_eq!(m.float(DOOR, "Seen", door, 0), 3.5, "`watch` reads what this step's callers wrote");
        assert_eq!(m.angle(idle), (0.0, 0), "a door nobody named");
        assert!(r.written.contains(&(id(DOOR, "Door"), door)));
        // For re-solve step 4: the caller touched the door, and could have reached any object.
        let t = r.touches.iter().find(|t| t.script == BUTTON).unwrap();
        assert!(t.reads_other && t.touched.contains(&door) && !t.touched.contains(&idle), "{t:?}");
    });
}

/// A method and its caller are told the same step: the domain's own, with those of its earlier sessions.
#[test]
fn a_method_is_told_the_domains_step_as_its_caller_is() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let door = m.door(1, OPEN);
        let b = m.button(10, BUTTON, door, CLOCKS, 0.0);
        for (before, frame, step) in [(0, 7, 7), (5_000, 3, 5_003)] {
            m.store.set_frame(Frame(frame));
            let none = BTreeSet::new();
            let mut ctx = StageCtx::new(LineId::origin(), 60, Stage::PrePhysics, &none);
            ctx.steps_before = before;
            assert_eq!(faults(&m.logic.run_stage(&mut m.store, &mut ctx)), []);
            assert_eq!((m.result(BUTTON, b), m.float(BUTTON, "Pressed", b, 1)), (step, step as f32));
        }
    });
}

/// What a caller can meet without a fault: nothing is written, and it goes on.
#[test]
fn a_call_that_cant_run_is_an_error_for_its_caller() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let shut = m.door(1, SHUT);
        let nowhere = ObjectId::from_u128(999);
        // A door without its lock, and one the door script isn't on.
        let lockless = m.object(2, DOOR, &[("Door", vec![0; 8]), ("Seen", vec![0; 4])]);
        let bare = ObjectId::from_u128(3);
        m.store.create(bare).unwrap();
        for (name, row) in [("Door", vec![0; 8]), ("Lock", vec![0; 4])] {
            m.store.insert_raw(id(DOOR, name), bare, &row).unwrap();
        }
        let press = |m: &mut Machine, n, door| m.button(n, BUTTON, door, OPENS, 1.0);
        let b: Vec<ObjectId> =
            [shut, nowhere, lockless, bare].into_iter().zip(10..).map(|(d, n)| press(&mut m, n, d)).collect();
        assert_eq!(faults(&m.step(0)), []);
        let got: Vec<u32> = b.iter().map(|&b| m.result(BUTTON, b)).collect();
        assert_eq!(got, [NOT_OPENED, GONE, GONE, GONE]);
        assert_eq!([shut, lockless, bare].map(|d| m.angle(d)), [(0.0, 0); 3]);
        // Without the door's script.
        m.logic = runner(&[(BUTTON, "button", DOOR, 1)], &m.store, RunSettings::default());
        assert_eq!(faults(&m.step(1)), []);
        assert_eq!(b.iter().map(|&b| m.result(BUTTON, b)).collect::<Vec<_>>(), [NO_METHOD; 4]);
    });
}

/// The method of a door that is switched off, whose script or lock is, or that lies in a folder doesn't run, whoever calls it,
/// and its caller hears why. What the door holds can be read all the same. (User, 2026-12-24: "if its on the door, it stays
/// closed. if its on the button, it opens".) Red: a method that asks only for the rows it binds.
#[test]
fn a_door_that_is_off_runs_no_method() {
    use pe_world::components::{Active, Folder, register_folder};
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        register_folder(&mut m.store);
        let [on, off, unmarked, lockless, inside] = [1, 2, 3, 4, 5].map(|n| m.door(n, OPEN));
        let folder = ObjectId::from_u128(6);
        m.store.create(folder).unwrap();
        m.store.insert(folder, Folder::default()).unwrap();
        m.store.set_parent(inside, Some(folder), None).unwrap();
        m.store.insert(off, Active { on: 0, ..Active::default() }).unwrap();
        for (o, c) in [(unmarked, tag(DOOR)), (lockless, id(DOOR, "Lock"))] {
            m.store.insert(o, Active::default().listing([c]).unwrap()).unwrap();
        }
        let doors = [on, off, unmarked, lockless, inside];
        let buttons = [10, 11, 12, 13, 14].map(|n| m.button(n, BUTTON, doors[n as usize - 10], OPENS, 1.0));
        assert_eq!(faults(&m.step(0)), []);
        assert_eq!(buttons.map(|b| m.result(BUTTON, b)), [OPENED, OFF, OFF, OFF, OFF]);
        assert_eq!(buttons.map(|b| m.float(BUTTON, "Pressed", b, 2)), [1.0, 0.0, 0.0, 0.0, 0.0], "each angle is read");
        assert_eq!(doors.map(|d| m.angle(d).1), [1, 0, 0, 0, 0]);
    });
}

/// A method sets fields of other objects with the rights of the object it was called on (logic.md 3.3b; world-model.md 7.8a),
/// whoever calls it: a guest's door can't shut the lock of what an admin made, though the admin's button asks it to.
#[test]
fn a_method_sets_with_the_rights_of_the_object_it_is_on() {
    use pe_core::MemberKey;
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let doors = [m.door(1, OPEN), m.door(2, OPEN)];
        let buttons = [10, 11].map(|n| m.button(n, BUTTON, doors[n as usize - 10], LOCKS_UP, 0.0));
        for b in buttons {
            m.store.insert_raw(tag(DOOR), b, &[]).unwrap();
            m.lock(b, OPEN);
        }
        let mut n = m.store.node(doors[1]);
        n.creator = MemberKey([7; 32]);
        m.store.set_node_record(doors[1], &n);
        pe_world::components::register_made(&mut m.store);
        let made = pe_world::components::Made { cube: [0; 3], thing: 1, _pad: [0; 7] };
        m.store.insert(doors[1], made).unwrap();
        assert_eq!(faults(&m.step(0)), []);
        assert_eq!(buttons.map(|b| (m.result(BUTTON, b), m.word(DOOR, "Lock", b, 0))), [(OPENED, SHUT), (4, OPEN)]);
    });
}

/// A method whose signature isn't the one its caller expects isn't that method.
#[test]
fn a_method_with_another_signature_is_no_method() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let door = m.door(1, OPEN);
        let b = m.button(10, BUTTON, door, OPENS, 1.0);
        let (script, mut changed) = load("door");
        changed.systems.iter_mut().find(|s| s.name == "open").unwrap().results.clear();
        let own = ["Door", "Lock", "Seen", "Knock", "pe.stopped"].map(|n| id(DOOR, n));
        let table =
            [EngineComponent { name: "pe.Transform", id: ComponentId::TRANSFORM, scripts_may_write: true, tag: None }];
        let l = Loaded::bind(DOOR, script, changed, &own, tag(DOOR), &table, m.store.registry()).unwrap();
        m.logic.insert(l);
        assert_eq!(faults(&m.step(0)), []);
        assert_eq!((m.result(BUTTON, b), m.angle(door)), (NO_METHOD, (0.0, 0)));
        assert_eq!(m.float(BUTTON, "Pressed", b, 1), 0.0, "`angle` is still what it was");
    });
}

/// A method that panics, or writes a row no store holds, loses what it wrote and stops its own script; its callers go on,
/// before and after it, and so does its script on other objects.
#[test]
fn a_method_that_breaks_stops_its_script_on_that_object_only() {
    big_stack(|| {
        for (lock, fault) in [
            (PANICS, Fault::Unreachable),
            (SPOILS, Fault::InvalidRow { component: "Door".into(), field: "angle".into() }),
        ] {
            let mut m = Machine::new(door_and_button());
            let (good, bad) = (m.door(1, OPEN), m.door(2, lock));
            let b: Vec<ObjectId> =
                (10..).zip([good, bad, good]).map(|(n, d)| m.button(n, BUTTON, d, OPENS, 1.0)).collect();
            let r = m.step(0);
            assert_eq!((faults(&r), stopped(&r)), (vec![(DOOR, "open", fault)], vec![(DOOR, bad)]));
            let results = |m: &Machine| b.iter().map(|&b| m.result(BUTTON, b)).collect::<Vec<_>>();
            assert_eq!(results(&m), [OPENED, STOPPED, OPENED]);
            assert_eq!((m.angle(good), m.angle(bad)), ((2.0, 2), (0.0, 0)), "both other calls stand");
            // The object keeps the mark: the method stays stopped there, whatever it would do now.
            m.lock(bad, OPEN);
            let r = m.step(1);
            assert_eq!((faults(&r), results(&m)), (vec![], vec![OPENED, STOPPED, OPENED]));
            assert_eq!((m.angle(good), m.angle(bad)), ((4.0, 4), (0.0, 0)));
            // Stopped as a whole by the world, it is nowhere.
            assert_eq!(faults(&m.step_with(2, &BTreeSet::from([DOOR]), &[])), []);
            assert_eq!((results(&m), m.angle(good)), (vec![STOPPED; 3], (4.0, 4)));
        }
    });
}

/// The scripts a failing system calls keep nothing in their memory either of the calls that were undone or only tried.
/// Red: only the caller's memory is put back.
#[test]
fn a_called_script_keeps_nothing_of_the_search_for_what_its_caller_failed_on() {
    big_stack(|| {
        for bad in 0..4 {
            let mut m = Machine::new(door_and_button());
            let door = m.door(1, OPEN);
            let does = |n| if n == bad { ASKS_AND_PANICS } else { ASKS };
            let b: Vec<_> = (0..4).map(|n| m.button(10 + n, BUTTON, door, does(n), 0.0)).collect();
            assert_eq!(stopped(&m.step(0)), [(BUTTON, b[bad as usize])]);
            let good = (0..4).filter(|&n| n != bad).map(|n| m.result(BUTTON, b[n as usize]));
            assert_eq!(good.collect::<Vec<_>>(), [0, 1, 2], "as if only these three had asked");
        }
    });
}

/// A method that never ends uses up its caller's fuel, so its caller stops, on the object that called it, and the method's
/// script doesn't. What the caller does on other objects stands.
#[test]
fn a_method_that_never_ends_stops_its_caller() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let (first, stuck) = (m.door(1, OPEN), m.door(2, HANGS));
        m.button(10, BUTTON, first, OPENS, 1.0);
        let caller = m.button(11, BUTTON, stuck, OPENS, 1.0);
        let budget = RunSettings::default().fuel_per_call;
        let r = m.step(0);
        assert_eq!(
            (faults(&r), stopped(&r)),
            (vec![(BUTTON, "press", Fault::Fuel { budget })], vec![(BUTTON, caller)])
        );
        assert_eq!((m.angle(first), m.angle(stuck)), ((1.0, 1), (0.0, 0)));
        m.lock(stuck, OPEN);
        m.button(12, BUTTON, stuck, OPENS, 1.0);
        assert_eq!(faults(&m.step(1)), []);
        assert_eq!((m.angle(first), m.angle(stuck)), ((2.0, 2), (1.0, 1)), "the method runs for another caller");
    });
}

/// What a method does counts for the script that called it, against the budget all scripts share too (4.5): when that
/// is what runs out, the caller is the one that used it.
#[test]
fn a_methods_work_counts_for_its_caller() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let (first, stuck) = (m.door(1, OPEN), m.door(2, HANGS));
        m.button(10, BUTTON, first, OPENS, 1.0);
        m.button(11, BUTTON, stuck, OPENS, 1.0);
        // One call may have all of it, so the step's runs out before the call's.
        let budget = 40_000_000;
        let settings = RunSettings { fuel_per_step: budget, fuel_per_call: budget, ..RunSettings::default() };
        m.logic = runner(&m.scripts, &m.store, settings);
        assert_eq!(faults(&m.step(0)), [(BUTTON, "", Fault::StepFuel { budget })]);
        assert_eq!(m.angle(first), (0.0, 0), "all the caller did is dropped");
    });
}

/// A caller that faults takes back what its methods did for it, also that one broke: it is as if it hadn't called. What
/// they did for the caller's other objects stands.
#[test]
fn a_caller_that_faults_takes_its_methods_writes_with_it() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let (door, bad) = (m.door(1, OPEN), m.door(2, PANICS));
        m.button(10, BUTTON, door, OPENS, 1.0);
        let caller = m.button(11, BUTTON, bad, OPENS_AND_PANICS, 1.0);
        let same = m.button(12, BUTTON, door, OPENS_AND_PANICS, 1.0);
        let r = m.step(0);
        assert_eq!(faults(&r), [(BUTTON, "press", Fault::Unreachable), (BUTTON, "press", Fault::Unreachable)]);
        assert_eq!(stopped(&r), [(BUTTON, caller), (BUTTON, same)]);
        assert_eq!(m.angle(door), (1.0, 1), "the one call that stands");
        let t = r.touches.iter().find(|t| t.script == BUTTON).unwrap();
        assert!(t.touched.contains(&door) && t.touched.contains(&bad), "the fault came of what they held: {t:?}");
    });
}

/// A method can't write a row its caller is writing.
#[test]
fn a_method_that_writes_what_its_caller_writes_is_busy() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let door = m.door(1, OPEN);
        m.carry(door, BUTTON, &[("Wedge", vec![0; 4])]);
        assert_eq!(faults(&m.step(0)), []);
        assert_eq!(m.word(BUTTON, "Wedge", door, 0), BUSY);
        assert_eq!(m.angle(door), (0.125, 0), "the caller's own write stands");
    });
}

/// A system that binds a row its script's earlier call changed gets the changed row, not the one still in the script's
/// memory from before the call.
#[test]
fn a_later_system_of_the_caller_reads_what_a_method_wrote() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let door = m.door(1, OPEN);
        m.carry(door, BUTTON, &[("Gauge", vec![0; 8])]);
        for (f, angle) in [(0, 1.0), (1, 3.0)] {
            assert_eq!(faults(&m.step(f)), []);
            assert_eq!(m.word(BUTTON, "Gauge", door, 0), OPENED);
            assert_eq!((m.angle(door).0, m.float(BUTTON, "Gauge", door, 1)), (angle, angle), "frame {f}");
        }
    });
}

/// A held object's pose is the holder's, whichever script moves it.
#[test]
fn a_methods_write_to_a_held_pose_is_dropped() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let doors = [m.door(1, OPEN), m.door(2, OPEN)];
        for d in doors {
            m.store.insert(d, pe_sim::Transform::at(pe_core::Pos::ORIGIN)).unwrap();
        }
        let b = [m.button(10, BUTTON, doors[0], GROWS, 2.0), m.button(11, BUTTON, doors[1], GROWS, 2.0)];
        let r = m.step_with(0, &BTreeSet::new(), &doors[..1]);
        assert_eq!((faults(&r), b.map(|b| m.result(BUTTON, b))), (vec![], [OPENED; 2]));
        assert_eq!(r.refused, [(doors[0], run::Refused::Guarded(doors[0]))]);
        let scale = |d| m.store.get::<pe_sim::Transform>(d).unwrap().scale[0];
        assert_eq!(doors.map(scale), [1.0, 2.0]);
    });
}

/// The events of a step: the script and system that gave each, its index, object and bytes.
fn events(r: &StageReport) -> Vec<(Hash, &str, u32, ObjectId, &[u8])> {
    r.events.iter().map(|e| (e.script, e.system.as_str(), e.index, e.object, e.bytes.as_slice())).collect()
}

/// What a method creates and emits is its own script's, on the object it was called on, whatever its caller may do: the
/// caller here declares no creates. It all comes in the order of the calls, before the caller's own.
#[test]
fn a_methods_objects_and_events_are_its_own_scripts() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let (door, other) = (m.door(1, OPEN), m.door(2, OPEN));
        let b = [(10, door), (11, other), (12, door)].map(|(n, d)| m.knocker(n, d, KNOCKS, LEAVES));
        let r = m.step(3);
        assert_eq!((faults(&r), b.map(|b| m.result(BUTTON, b))), (vec![], [OPENED; 3]));
        let made = |d, n| ObjectId::spawned(LineId::origin(), d, Frame(3), n);
        let expect = [(made(door, 0), door), (made(other, 0), other), (made(door, 1), door)];
        assert_eq!(r.created, expect);
        for (o, _) in expect {
            assert_eq!(m.word(DOOR, "Knock", o, 0), LEAVES);
            assert!(m.store.get_raw(tag(DOOR), o).is_some() && m.store.get_raw(tag(BUTTON), o).is_none());
        }
        let knocked = |d| (DOOR, "knock", 1, d, &[LEAVES as u8][..]);
        let pressed = |b| (BUTTON, "press", 0, b, &[][..]);
        let all = [knocked(door), knocked(other), knocked(door), pressed(b[0]), pressed(b[1]), pressed(b[2])];
        assert_eq!(events(&r), all);
        let t = r.touches.iter().find(|t| t.script == BUTTON).unwrap();
        assert!(expect.iter().all(|(o, _)| t.touched.contains(o)), "{t:?}");
    });
}

/// What a method makes counts for its own script (logic.md 4.4): past what that may make in a step the rest isn't made, and
/// the caller, whose own count hasn't moved, still makes its object.
#[test]
fn a_methods_objects_count_for_its_own_script() {
    use run::{NoRoom, Refused};
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let door = m.door(1, OPEN);
        let b = m.knocker(10, door, KNOCKS_AND_MAKES, LEAVES_TOO_MANY);
        let r = m.step(0);
        assert_eq!((faults(&r), m.result(BUTTON, b)), (vec![], OPENED));
        let most = pe_world::script::MAX_MADE_PER_STEP as usize;
        let by = |o| r.created.iter().filter(|c| c.1 == o).count();
        assert_eq!((by(door), by(b)), (most, 1));
        assert_eq!(r.refused, vec![(door, Refused::NoRoom(NoRoom::Step)); 1030 - most]);
        assert_eq!(r.no_room.keys().copied().collect::<Vec<_>>(), [DOOR]);
    });
}

/// A method that panics takes back only what that call asked for; a caller that panics, all of it.
#[test]
fn a_broken_calls_commands_are_never_given() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let door = m.door(1, OPEN);
        let b = [m.knocker(10, door, KNOCKS, LEAVES), m.knocker(11, door, KNOCKS, LEAVES_AND_PANICS)];
        let r = m.step(0);
        assert_eq!(faults(&r), [(DOOR, "knock", Fault::Unreachable)]);
        assert_eq!(b.map(|b| m.result(BUTTON, b)), [OPENED, STOPPED]);
        assert_eq!((r.created.len(), m.angle(door).1), (1, 1));
        let from: Vec<_> = events(&r).into_iter().map(|e| (e.1, e.3)).collect();
        assert_eq!(from, [("knock", door), ("press", b[0]), ("press", b[1])]);

        let mut m = Machine::new(door_and_button());
        let door = m.door(1, OPEN);
        m.knocker(10, door, KNOCKS_AND_PANICS, LEAVES);
        let r = m.step(0);
        assert_eq!(faults(&r), [(BUTTON, "press", Fault::Unreachable)]);
        assert_eq!((r.created, r.events, m.angle(door).1), (vec![], vec![], 0));
    });
}

/// A method may destroy what carries its script's tag. The object is there until the caller has run, so a second call on
/// it in the same step is no error.
#[test]
fn a_method_destroys_its_own_scripts_object_after_the_caller_has_run() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let door = m.door(1, OPEN);
        let b =
            [DESTROYS, LEAVES].into_iter().zip(10..).map(|(k, n)| m.knocker(n, door, KNOCKS, k)).collect::<Vec<_>>();
        let r = m.step(0);
        assert_eq!(faults(&r), []);
        assert_eq!((r.destroyed.clone(), r.created.len(), m.store.exists(door)), (vec![door], 1, false));
        assert_eq!(b.iter().map(|&b| m.result(BUTTON, b)).collect::<Vec<_>>(), [OPENED; 2]);
        assert_eq!(faults(&m.step(1)), []);
        assert_eq!(b.iter().map(|&b| m.result(BUTTON, b)).collect::<Vec<_>>(), [GONE; 2]);
    });
}

/// What stands on an object that a method destroys keeps its place in the world, so its own row changes. The caller's next
/// system sees the new row, not the one from before its call.
#[test]
fn a_caller_sees_what_its_methods_destroy_moved() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let at = |x: f64, y: f64| pe_core::Pos::ORIGIN.checked_add(pe_core::Offset([x, y, 0.0])).unwrap();
        let platform = m.door(1, OPEN);
        m.store.insert(platform, pe_sim::Transform::at(at(5.0, 2.0))).unwrap();
        let v = platform.to_u128();
        let row = [((v >> 64) as u64).to_le_bytes(), (v as u64).to_le_bytes()].concat();
        let on_it = m.object(20, BUTTON, &[("Tip", row)]);
        m.store.set_parent(on_it, Some(platform), None).unwrap();
        m.store.insert(on_it, pe_sim::Transform::local([1.0, 0.0, 0.0])).unwrap();
        let r = m.step(0);
        assert_eq!(faults(&r), []);
        assert_eq!((r.destroyed, r.orphaned), (vec![platform], vec![on_it]));
        assert_eq!(m.store.world_transform(on_it).unwrap().pos, at(6.0, 2.0));
    });
}

/// A method may throw its object. A throw the world faults, of a door with no body, is found only when the caller's call
/// is applied: it is the method's script that stops, on that door, and its caller is told as if it had been so already.
#[test]
fn a_command_the_world_faults_stops_the_methods_script() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        m.acts = Some(StageActs { shape_limit: 1000, ..StageActs::default() });
        let (door, bare) = (m.door(1, OPEN), m.door(2, OPEN));
        m.store.insert(door, pe_sim::Transform::at(pe_core::Pos::ORIGIN)).unwrap();
        m.store
            .insert(door, RigidBody { kind: body_kind::DYNAMIC, gravity_scale: 1.0, ..RigidBody::STATIC_DEFAULT })
            .unwrap();
        let b = m.knocker(10, door, KNOCKS, THROWS);
        let r = m.step(0);
        assert_eq!((faults(&r), m.result(BUTTON, b)), (vec![], OPENED));
        assert_eq!(r.launched, [Launch { object: door, linear: [0.0, 3.0, 0.0], angular: [0.0; 3] }]);

        let second = m.knocker(11, bare, KNOCKS, THROWS);
        let r = m.step(1);
        let why = Fault::BadCommand("set_velocity: the object has no Body".into());
        assert_eq!((faults(&r), stopped(&r)), (vec![(DOOR, "knock", why)], vec![(DOOR, bare)]));
        assert_eq!(r.launched.iter().map(|l| l.object).collect::<Vec<_>>(), [door], "the other call lands");
        assert_eq!((m.angle(door).1, m.angle(bare).1), (2, 0));
        assert_eq!([b, second].map(|b| m.result(BUTTON, b)), [OPENED, STOPPED]);
        // Stopped as a whole by the world, it is nowhere.
        assert_eq!(faults(&m.step_with(2, &BTreeSet::from([DOOR]), &[])), []);
        assert_eq!([b, second].map(|b| m.result(BUTTON, b)), [STOPPED; 2]);

        // With a trap of the same script in the same call, on another door: it stops on both, and nothing of it
        // lands. Its callers go on, so the events they sent before they called stay.
        let mut m = Machine::new(door_and_button());
        m.acts = Some(StageActs { shape_limit: 1000, ..StageActs::default() });
        let (bare, door) = (m.door(1, OPEN), m.door(2, OPEN));
        m.knocker(10, bare, KNOCKS, THROWS);
        m.knocker(11, door, KNOCKS, LEAVES_AND_PANICS);
        let r = m.step(0);
        assert_eq!(stopped(&r).into_iter().collect::<BTreeSet<_>>(), BTreeSet::from([(DOOR, bare), (DOOR, door)]));
        assert_eq!((m.angle(bare).1, m.angle(door).1, r.created), (0, 0, vec![]));
        assert_eq!(r.events.iter().map(|e| (e.script, e.system.as_str())).collect::<Vec<_>>(), [(BUTTON, "press"); 2]);
    });
}

/// A system whose method throws things gives the physics step its input, so it runs before it as if it threw them itself.
#[test]
fn a_caller_feeds_the_physics_step_through_its_methods() {
    big_stack(|| {
        let (door, mut button) = (load("door").1, load("button").1);
        button.uses[0].asset = DOOR.0;
        let ids = |key: Hash, m: &Manifest| -> Vec<ComponentId> {
            let id =
                |c: &manifest::Component| if manifest::is_own(&c.name) { id(key, &c.name) } else { ComponentId(7) };
            m.components.iter().map(id).collect()
        };
        let mut nodes = run::nodes_of(DOOR, 0, &door, &ids(DOOR, &door));
        nodes.extend(run::nodes_of(BUTTON, 1, &button, &ids(BUTTON, &button)));
        run::join_calls(&[(DOOR, &door), (BUTTON, &button)], &mut nodes);
        let feeding: Vec<&str> = (door.systems.iter().chain(&button.systems))
            .zip(&nodes)
            .filter(|(_, n)| n.feeds_physics)
            .map(|(s, _)| s.name.as_str())
            .collect();
        assert_eq!(feeding, ["press", "tip"]);
    });
}

/// A button between a button and a door: the write of the innermost method lands. Two that call each other would go round
/// for ever, so the call that comes back to a script still running is refused, and only that one.
#[test]
fn calls_pass_through_a_script_and_never_go_round() {
    big_stack(|| {
        let chain = vec![(DOOR, "door", DOOR, 0), (OTHER, "button", DOOR, 1), (BUTTON, "button", OTHER, 2)];
        let mut m = Machine::new(chain);
        let door = m.door(1, OPEN);
        let between = m.button(5, OTHER, door, 0, 0.0);
        let b = m.button(10, BUTTON, between, OPENS, 0.25);
        assert_eq!(faults(&m.step(0)), []);
        assert_eq!((m.result(BUTTON, b), m.angle(door)), (OPENED, (0.25, 1)));
        // A break at the far end stops only the script that broke: the one between says "not opened".
        m.lock(door, PANICS);
        assert_eq!(faults(&m.step(1)), [(DOOR, "open", Fault::Unreachable)]);
        assert_eq!((m.result(BUTTON, b), m.angle(door)), (NOT_OPENED, (0.25, 1)));

        for (older, younger) in [(BUTTON, OTHER), (OTHER, BUTTON)] {
            let mut m = Machine::new(vec![(older, "button", younger, 3), (younger, "button", older, 4)]);
            let (x, y) = (ObjectId::from_u128(20), ObjectId::from_u128(21));
            m.button(20, older, y, OPENS, 1.0);
            m.button(21, younger, x, OPENS, 1.0);
            assert_eq!(faults(&m.step(0)), []);
            // Each one's call goes through to the other, whose own call back is the one that is refused. A method that
            // calls nothing (`angle`) works both ways.
            assert_eq!([m.result(older, x), m.result(younger, y)], [NOT_OPENED; 2]);
            assert_eq!([m.float(older, "Pressed", x, 1), m.float(younger, "Pressed", y, 1)], [0.0; 2]);
        }
        // A script that calls itself is told why.
        let mut m = Machine::new(vec![(BUTTON, "button", BUTTON, 0)]);
        let b = m.button(10, BUTTON, ObjectId::from_u128(10), OPENS, 1.0);
        assert_eq!((faults(&m.step(0)), m.result(BUTTON, b)), (vec![], CIRCLE));
    });
}

/// The way round a circle of calls, function by function: from a script back to itself, through the one asked about.
/// Scripts that call each other are no circle while none of the methods comes back.
#[test]
fn a_circle_is_a_way_back_through_methods() {
    let calling = |to: Hash, without: &str| {
        let mut m = load("button").1;
        m.uses[0].asset = to.0;
        m.systems.iter_mut().filter(|s| s.name == without).for_each(|s| s.calls.clear());
        m
    };
    big_stack(move || {
        let (a, b, c) = (calling(BUTTON, ""), calling(OTHER, ""), calling(DOOR, ""));
        let scripts = [(DOOR, &a), (BUTTON, &b), (OTHER, &c)];
        let way = |w: &[(Hash, &str)]| Some(w.iter().map(|(k, n)| (*k, n.to_string())).collect::<Vec<_>>());
        let round = way(&[(OTHER, "press"), (DOOR, "open"), (BUTTON, "open"), (OTHER, "open")]);
        assert_eq!(run::circle(&scripts, OTHER), round);
        assert_eq!(run::circle(&scripts[..2], BUTTON), None);
        let own = calling(DOOR, "");
        assert_eq!(run::circle(&[(DOOR, &own)], DOOR), way(&[(DOOR, "press"), (DOOR, "open")]), "its own method");
        // Two that call each other, neither's method calling on: no circle. One method that does comes back to the
        // other's caller, whichever of the two is asked about.
        let (x, y) = (calling(BUTTON, "open"), calling(DOOR, "open"));
        assert_eq!(run::circle(&[(DOOR, &x), (BUTTON, &y)], BUTTON), None);
        let pair = [(DOOR, &x), (BUTTON, &own)];
        let back = way(&[(DOOR, "press"), (BUTTON, "open"), (DOOR, "open")]);
        assert_eq!([DOOR, BUTTON].map(|k| run::circle(&pair, k)), [back.clone(), back]);
        // Asked about a script that isn't on it, a circle isn't its.
        assert_eq!(run::circle(&[(DOOR, &own), (BUTTON, &y)], BUTTON), None);
    });
}

/// A script between a button and a door opens and grows the door, then breaks: what the door's methods wrote goes too,
/// the write to a held pose isn't reported, and only the script that broke stops.
#[test]
fn a_method_that_breaks_takes_back_what_it_called() {
    big_stack(|| {
        let mut m =
            Machine::new(vec![(DOOR, "door", DOOR, 0), (OTHER, "button", DOOR, 1), (BUTTON, "button", OTHER, 2)]);
        let door = m.door(1, OPEN);
        m.store.insert(door, pe_sim::Transform::at(pe_core::Pos::ORIGIN)).unwrap();
        let between = m.button(5, OTHER, door, BREAKS, 0.0);
        let b = m.button(10, BUTTON, between, OPENS, 0.25);
        let r = m.step_with(0, &BTreeSet::new(), &[door]);
        assert_eq!(faults(&r), [(OTHER, "open", Fault::Unreachable)]);
        assert_eq!((m.result(BUTTON, b), m.angle(door)), (STOPPED, (0.0, 0)));
        assert_eq!(r.refused, []);
        assert!(!r.written.contains(&(id(DOOR, "Door"), door)), "{:?}", r.written);
    });
}

/// A method that broke inside one that then broke too hasn't happened either: only the outer one's script stops. Red: both
/// do.
#[test]
fn a_failure_inside_a_failure_stops_nobody() {
    big_stack(|| {
        let mut m =
            Machine::new(vec![(DOOR, "door", DOOR, 0), (OTHER, "button", DOOR, 1), (BUTTON, "button", OTHER, 2)]);
        let door = m.door(1, PANICS);
        let between = m.button(5, OTHER, door, BREAKS, 0.0);
        let b = m.button(10, BUTTON, between, OPENS, 0.25);
        let r = m.step(0);
        assert_eq!((faults(&r), stopped(&r)), (vec![(OTHER, "open", Fault::Unreachable)], vec![(OTHER, between)]));
        assert_eq!(m.result(BUTTON, b), STOPPED);
    });
}

/// An argument no row could hold is its caller's fault, a result like that the method's.
#[test]
fn an_illegal_value_stops_the_script_that_gave_it() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let door = m.door(1, OPEN);
        m.button(10, BUTTON, door, FORCES_NAN, 0.0);
        let why = |r: &StageReport| match faults(r).as_slice() {
            [(script, system, Fault::Other(why))] => (*script, system.to_string(), why.clone()),
            f => panic!("{f:?}"),
        };
        let (script, system, message) = why(&m.step(0));
        assert_eq!((script, system.as_str()), (BUTTON, "press"));
        assert!(message.contains("an argument isn't a legal value"), "{message}");
        assert_eq!(m.angle(door), (0.0, 0));

        let mut m = Machine::new(door_and_button());
        let worn = m.object(1, DOOR, &[("Door", words(&[0, 999])), ("Lock", words(&[OPEN])), ("Seen", vec![0; 4])]);
        let b = m.button(10, BUTTON, worn, OPENS, 1.0);
        let (script, system, message) = why(&m.step(0));
        assert_eq!((script, system.as_str()), (DOOR, "angle"));
        assert!(message.contains("its result isn't a legal value"), "{message}");
        assert_eq!((m.result(BUTTON, b), m.float(BUTTON, "Pressed", b, 1)), (OPENED, -1.0));
        assert_eq!(m.angle(worn), (1.0, 1000), "the call before it stands");
    });
}

/// A machine that met the world after a script stopped may not have its module. A ring of three with that script on it
/// runs the same there: each call to it is `Stopped`, and the rest go through.
#[test]
fn a_stopped_scripts_module_makes_no_difference() {
    big_stack(|| {
        let first = Hash([4; 32]);
        let ring = vec![(first, "button", OTHER, 0), (OTHER, "button", BUTTON, 1), (BUTTON, "button", first, 2)];
        let stopped = BTreeSet::from([OTHER]);
        let run = |has_module: bool| {
            let mut m = Machine::new(ring.clone());
            if !has_module {
                m.logic.remove(OTHER);
            }
            let on = |n| ObjectId::from_u128(n);
            let b = m.button(12, BUTTON, on(10), OPENS, 1.0);
            m.button(11, OTHER, b, OPENS, 1.0);
            m.button(10, first, on(11), OPENS, 1.0);
            let hashes: Vec<_> = (0..3)
                .map(|f| {
                    assert_eq!(faults(&m.step_with(f, &stopped, &[])), []);
                    m.store.checked_state_hash().unwrap()
                })
                .collect();
            (hashes, m.result(BUTTON, b), m.result(first, on(10)))
        };
        let (with, without) = (run(true), run(false));
        assert_eq!(with, without);
        assert_eq!((with.1, with.2), (NOT_OPENED, STOPPED));
    });
}

/// Only a call that can run brings what its method reads and writes to its caller's place in the order.
#[test]
fn a_call_with_another_signature_has_no_place_in_the_order() {
    big_stack(|| {
        let (door, mut button) = (load("door").1, load("button").1);
        button.uses[0].asset = DOOR.0;
        let ids = |key: Hash, m: &Manifest| -> Vec<ComponentId> {
            let id =
                |c: &manifest::Component| if manifest::is_own(&c.name) { id(key, &c.name) } else { ComponentId(7) };
            m.components.iter().map(id).collect()
        };
        let writes = |door: &Manifest| {
            let mut nodes = run::nodes_of(DOOR, 0, door, &ids(DOOR, door));
            nodes.extend(run::nodes_of(BUTTON, 1, &button, &ids(BUTTON, &button)));
            run::join_calls(&[(DOOR, door), (BUTTON, &button)], &mut nodes);
            // `Door.angle`, which only `open` writes.
            nodes[door.systems.len()].writes.contains(&(id(DOOR, "Door"), 0))
        };
        assert_eq!(button.systems[0].name, "press");
        assert!(writes(&door));
        let mut other = door.clone();
        other.systems.iter_mut().find(|s| s.name == "open").unwrap().results.clear();
        assert!(!writes(&other));
    });
}

/// Eight scripts may stand one inside another, the caller and the last method included. A ninth isn't reached: its
/// caller is told, and nobody faults.
#[test]
fn a_chain_of_scripts_ends_at_the_limit() {
    big_stack(|| {
        for (n, result, angle) in [(run::MAX_CHAIN, OPENED, (1.0, 1)), (run::MAX_CHAIN + 1, NOT_OPENED, (0.0, 0))] {
            let key = |k: usize| Hash([k as u8; 32]);
            let mut scripts = vec![(key(1), "door", DOOR, 0)];
            scripts.extend((2..=n).map(|k| (key(k), "button", key(k - 1), k as u64)));
            let mut m = Machine::new(scripts);
            let door = m.door(1, OPEN);
            let last =
                (2..=n).fold(door, |to, k| m.button(10 + k as u128, key(k), to, if k == n { OPENS } else { 0 }, 1.0));
            assert_eq!(faults(&m.step(0)), []);
            assert_eq!((m.result(key(n), last), m.angle(door)), (result, angle), "{n} scripts");
        }
    });
}

/// A method reads a per-player field as its script's systems do (7.4), and only a real write sets the field's own value.
#[test]
fn a_method_reads_a_per_player_field_as_published() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        m.per_player = Some(Arc::new(Angle(5.0f32.to_le_bytes())));
        let (left, turned) = (m.door(1, COUNTS), m.door(2, OPEN));
        let b = m.button(10, BUTTON, left, OPENS, 1.0);
        m.button(11, BUTTON, turned, OPENS, 1.0);
        assert_eq!(faults(&m.step(0)), []);
        assert_eq!((m.float(BUTTON, "Pressed", b, 1), m.float(BUTTON, "Pressed", b, 2)), (5.0, 5.0));
        assert_eq!((m.angle(left), m.angle(turned)), ((0.0, 1), (6.0, 1)));
    });
}

/// What calls cost a step: 500 buttons, each opening its own door and reading its angle. Then what fuel costs, to price
/// [`run::CALL_FUEL`]: a method that never ends burns its caller's whole budget. It prints; run it alone, in
/// release: `cargo test -p pe-logic --release --test calls -- --ignored --nocapture cost`.
#[test]
#[ignore = "a measurement, not a check"]
fn cost_of_1000_calls() {
    big_stack(|| {
        for (what, does) in [("no calls", 0), ("1000 calls", OPENS)] {
            let mut m = Machine::new(door_and_button());
            for n in 1..=500 {
                let door = m.door(n, OPEN);
                m.button(1000 + n, BUTTON, door, does, 0.01);
            }
            let mut ms: Vec<f64> = (0..120)
                .map(|f| {
                    let start = std::time::Instant::now();
                    assert_eq!(faults(&m.step(f)), []);
                    start.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            ms.sort_by(f64::total_cmp);
            println!("{what}: median {:.3} ms, worst {:.3} ms a step", ms[60], ms[119]);
        }
        let mut m = Machine::new(door_and_button());
        let door = m.door(1, HANGS);
        m.button(10, BUTTON, door, OPENS, 1.0);
        let start = std::time::Instant::now();
        assert_eq!(faults(&m.step(0)).len(), 1);
        let ns = start.elapsed().as_nanos() as f64;
        println!("fuel: {:.3} ns each", ns / RunSettings::default().fuel_per_call as f64);
    });
}

/// Nothing a machine keeps between frames, and no reset between calls, changes what the calls do.
#[test]
fn a_fresh_runner_and_a_reset_before_every_call_give_the_same_world() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let doors = [m.door(1, OPEN), m.door(2, SHUT), m.door(3, OPEN)];
        for (n, d) in (10..).zip([0, 1, 2, 0, 2, 2]) {
            m.button(n, BUTTON, doors[d], OPENS, 0.1 * n as f32);
        }
        m.knocker(20, doors[0], KNOCKS, LEAVES);
        for f in 0..5 {
            let mut others = [Reset::PerFrame, Reset::PerCall].map(|reset| {
                let logic = runner(&m.scripts, &m.store, RunSettings { reset, ..Default::default() });
                Machine { store: m.store.clone(), logic, scripts: m.scripts.clone(), acts: None, per_player: None }
            });
            assert_eq!(faults(&m.step(f)), []);
            for o in &mut others {
                assert_eq!(faults(&o.step(f)), []);
                assert_eq!(o.store.checked_state_hash().unwrap(), m.store.checked_state_hash().unwrap(), "frame {f}");
            }
            if f == 2 {
                m.lock(doors[1], OPEN);
            }
        }
        assert_eq!(m.angle(doors[0]).1, 15);
    });
}
