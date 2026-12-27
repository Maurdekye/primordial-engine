//! Exposed methods (logic.md 3.8), with `tests/scripts/door` (the methods) and `tests/scripts/button` (their caller): a
//! call runs at once with the callee's rights, its rows land with the caller's, and what can go wrong is an error for the
//! caller or a fault for whoever caused it, the same on every machine.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use pe_core::coords::CellKey;
use pe_core::{Frame, Hash, LineId, MemberKey, ObjectId};
use pe_logic::feed::{Mode, PerField, PerPlayer, Published, Selector};
use pe_logic::manifest::{self, Manifest};
use pe_logic::run::afar::{Afar, Asked, Called, Cost, Outcome, RunOf, Way};
use pe_logic::run::{self, EngineComponent, Loaded, Logic, Reset, RunSettings, StageCtx, StageReport};
use pe_logic::runtime::{self, Fault, Script, Settings};
use pe_sdk::layout::Stage;
use pe_sim::{ComponentDesc, ComponentId, Registry, SimStore};
use pe_world::acts::{Launch, StageActs};
use pe_world::components::{RigidBody, body_kind};

const DOOR: Hash = Hash([1; 32]);
const BUTTON: Hash = Hash([2; 32]);
const OTHER: Hash = Hash([3; 32]);
/// Above those that a chain of scripts takes.
const ROPE: Hash = Hash([0xaf; 32]);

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
const LOCKS_UP: u32 = 20;
const ASKS: u32 = 10;
const TELLS: u32 = 12;
const TELLS_AND_PANICS: u32 = 13;
const TELLS_ONLY: u32 = 14;
const LOOKS_FOR_MORE: u32 = 17;
const PASSES_ON: u32 = 18;
const LOOKS_FIRST: u32 = 19;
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
    let names: &[&str] = if name == "Bell" {
        &["Bell"]
    } else if key == ROPE {
        &["Rope", "Look", "Saw", "Twist", "Twisted"]
    } else if key == DOOR {
        &["Door", "Lock", "Seen", "Knock"]
    } else {
        &["Button", "Pressed", "Wedge", "Gauge", "Tip"]
    };
    if name == pe_world::script::STOPS_NAME {
        return ComponentId(base(key) + 50);
    }
    if name == pe_world::script::MARKS_NAME {
        return ComponentId(base(key) + 51);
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
    static BELL_WASM: OnceLock<Vec<u8>> = OnceLock::new();
    static ROPE_WASM: OnceLock<Vec<u8>> = OnceLock::new();
    let wasm = match name {
        "door" => &DOOR_WASM,
        "bell" => &BELL_WASM,
        "rope" => &ROPE_WASM,
        _ => &BUTTON_WASM,
    };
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
    /// Which cell each object lies in, if the limits go by cell.
    cells: Arc<BTreeMap<ObjectId, i128>>,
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
        Machine { store, logic, scripts, acts: None, per_player: None, cells: Arc::default() }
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

    /// From now on this is a part of a world: what the store doesn't have isn't here, and `open` is a guess.
    fn part(&mut self, open: &[ObjectId]) {
        let mut w = pe_world::World::new(1, pe_world::BlobStore::default());
        w.set_here(pe_world::here::Here::only_from(-4));
        w.mark_open(open.iter().copied(), Frame(0));
        let part = pe_world::stage_part::StagePart::of(&w);
        assert!(part.is_some());
        self.acts = Some(StageActs { shape_limit: 1000, part, ..StageActs::default() });
    }

    fn step(&mut self, f: u64) -> StageReport {
        self.step_with(f, &BTreeSet::new(), &[])
    }

    /// A step whose runs are noted, with these from elsewhere.
    fn step_among(&mut self, f: u64, away: &Afar) -> StageReport {
        self.step_told(f, away, &[])
    }

    /// The same, with somebody who says each run that can't be done here on these objects.
    fn step_told(&mut self, f: u64, away: &Afar, spoken_for: &[ObjectId]) -> StageReport {
        self.store.set_frame(Frame(f));
        let (none, speaks) = (BTreeSet::new(), |o: ObjectId| spoken_for.contains(&o));
        let mut ctx = StageCtx::new(LineId::origin(), 60, Stage::PrePhysics, &none);
        ctx.validate = Some(Arc::new(|_, _, _| Ok(())));
        ctx.acts = self.acts.as_ref();
        ctx.spoken_for = Some(&speaks);
        (ctx.afar, ctx.note_runs) = (Some(away), true);
        let cells = Arc::clone(&self.cells);
        let cell = move |o: ObjectId| cells.get(&o).map(|&x| CellKey { level: 0, c: [x, 0, 0] });
        ctx.cells = (!self.cells.is_empty()).then(|| Arc::new(cell) as run::CellOf);
        self.logic.run_stage(&mut self.store, &mut ctx)
    }

    /// The same machine without these objects, and with a runner of its own.
    fn without(&self, gone: &[ObjectId]) -> Machine {
        let mut store = self.store.clone();
        gone.iter().for_each(|o| store.destroy(*o).unwrap());
        let logic = runner(&self.scripts, &store, RunSettings::default());
        let (scripts, acts, cells) = (self.scripts.clone(), self.acts.clone(), Arc::clone(&self.cells));
        Machine { store, logic, scripts, acts, per_player: None, cells }
    }

    /// The same machine without these objects, where the scripts of a cell may use no more than this in a step.
    fn with_budget(&self, budget: u64, gone: &[ObjectId]) -> Machine {
        let mut m = self.without(gone);
        let settings = RunSettings { fuel_per_step: budget, fuel_per_call: budget / 4, ..RunSettings::default() };
        m.logic = runner(&self.scripts, &m.store, settings);
        m
    }

    /// The rows of `o` of every kind that there is.
    fn all_of(&self, o: ObjectId) -> Vec<Option<Vec<u8>>> {
        self.store.registry().iter().map(|c| self.store.get_raw(c.id(), o).map(<[u8]>::to_vec)).collect()
    }

    /// All its rows of `o`.
    fn rows_of(&self, o: ObjectId) -> Vec<Option<Vec<u8>>> {
        let all = [(DOOR, "Door"), (DOOR, "Seen"), (DOOR, "Lock"), (BUTTON, "Button"), (BUTTON, "Pressed")];
        let mut out: Vec<_> = all.map(|(k, n)| self.store.get_raw(id(k, n), o).map(<[u8]>::to_vec)).into();
        out.push(self.store.get_raw(id(DOOR, pe_world::script::STOPS_NAME), o).map(<[u8]>::to_vec));
        out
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

    /// An object with this row of script `ROPE`, which begins with an id, and the one that its system writes.
    fn rope(&mut self, n: u128, name: &str, to: ObjectId, more: &[(&str, Vec<u8>)]) -> ObjectId {
        let v = to.to_u128();
        let mut row = [((v >> 64) as u64).to_le_bytes(), (v as u64).to_le_bytes()].concat();
        if name == "Rope" {
            row.extend([0; 8]);
        }
        let rows: Vec<_> = more.iter().cloned().chain([(name, row)]).collect();
        self.object(n, ROPE, &rows)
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
        // One run that never ends is more than failures may use, so its script stops everywhere.
        assert_eq!(faults(&m.step(0)), [(BUTTON, "press", Fault::Fuel { budget })]);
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
                Machine { store: m.store.clone(), logic, scripts: m.scripts.clone(), ..Machine::new(Vec::new()) }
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

/// A door that isn't here is not one that doesn't exist: the button that asks for it does nothing at all, and is open. The
/// others go on, also behind it, and nobody stops. Once the door is here it is opened as it would have been. Red if the button
/// is told `GONE`, if its script stops there, or if nobody hears that it is a guess.
#[test]
fn a_call_to_what_isnt_here_waits() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let (door, away) = (m.door(1, OPEN), ObjectId::from_u128(99));
        let first = m.button(10, BUTTON, door, OPENS, 1.0);
        let waits = m.button(11, BUTTON, away, OPENS, 2.0);
        // It does something before it asks, and that leaves nothing either.
        let knocks = m.knocker(12, away, KNOCKS_AND_MAKES, LEAVES);
        let last = m.button(13, BUTTON, door, OPENS, 0.5);
        let whole = m.store.clone();
        m.part(&[]);
        for f in 0..3 {
            let r = m.step(f);
            assert_eq!((faults(&r), stopped(&r)), (vec![], vec![]));
            assert_eq!(r.open, BTreeSet::from([waits, knocks]), "step {f}");
            assert_eq!(r.wants, BTreeSet::from([(waits, away), (knocks, away)]), "to be looked for");
            assert_eq!([first, waits, knocks, last].map(|b| m.result(BUTTON, b)), [OPENED, 0, 0, OPENED]);
            assert_eq!(
                (m.angle(door), r.events.len(), r.created.len()),
                ((1.5 * (f + 1) as f32, 2 * (f as u32 + 1)), 0, 0)
            );
        }
        // With the door there: as in a world that is all there.
        let mut other = Machine::new(door_and_button());
        other.acts = Some(StageActs { shape_limit: 1000, ..StageActs::default() });
        (m.store, other.store) = (whole.clone(), whole);
        [&mut m, &mut other].into_iter().for_each(|m| _ = m.door(99, OPEN));
        let (r, all) = (m.step(3), other.step(3));
        assert_eq!((r.open, r.created, m.angle(away)), (BTreeSet::new(), all.created, (2.0, 2)));
        assert_eq!(m.store.checked_state_hash().unwrap(), other.store.checked_state_hash().unwrap());
    });
}

/// Whoever is near a script that can ask has to be linked to what its objects name, and nobody near one that only tells. Its
/// module says which it is. Red if a declared call is enough.
#[test]
fn a_script_that_only_tells_never_asks() {
    big_stack(|| {
        const BELL: Hash = Hash([0xbe; 32]);
        let mut registry = Registry::new();
        for (key, name) in [(DOOR, "door"), (BUTTON, "button"), (BELL, "bell")] {
            registry.register(ComponentDesc::new(tag(key), "pe.tag", Vec::new()).unwrap()).unwrap();
            for c in load(name).1.components.iter().filter(|c| manifest::is_own(&c.name)) {
                registry.register(run::component_desc(c, id(key, &c.name)).unwrap()).unwrap();
            }
        }
        let store = SimStore::new(Arc::new(registry), 1);
        let scripts = [(DOOR, "door", DOOR, 0), (BUTTON, "button", DOOR, 1), (BELL, "bell", DOOR, 2)];
        let logic = runner(&scripts, &store, RunSettings::default());
        let asks: BTreeMap<Hash, bool> = logic.scripts().map(|l| (l.key(), l.asks())).collect();
        assert_eq!((asks[&BUTTON], asks[&BELL]), (true, false));
    });
}

/// What was signed as not found is gone for the button that asked, on the machine that lacks the door and on one that has it: that
/// one's door stays shut, nothing is a guess, and nobody looks for it any more. Another button's calls reach the door where it is.
/// Red if whoever has the door opens it all the same.
#[test]
fn what_nobody_has_is_gone_for_everybody() {
    big_stack(|| {
        let door = ObjectId::from_u128(99);
        let run = |has: bool| {
            let mut m = Machine::new(door_and_button());
            let b = m.button(10, BUTTON, door, OPENS, 1.0);
            let knocks = m.knocker(12, door, KNOCKS_AND_MAKES, LEAVES);
            if has {
                assert_eq!(m.door(99, OPEN), door);
                m.button(13, BUTTON, door, OPENS, 0.5);
            }
            let mut w = pe_world::World::new(1, pe_world::BlobStore::default());
            if !has {
                w.set_here(pe_world::here::Here::only_from(-4));
            }
            [b, knocks].into_iter().for_each(|o| w.mark_not_found(o, door, Frame(0)));
            let part = pe_world::stage_part::StagePart::of(&w);
            assert!(part.is_some(), "a world that is all there has to know of it too");
            m.acts = Some(StageActs { shape_limit: 1000, part, ..StageActs::default() });
            let r = m.step(0);
            assert_eq!((faults(&r), stopped(&r)), (vec![], vec![]));
            assert!(r.open.is_empty() && r.wants.is_empty(), "{:?}, {:?}", r.open, r.wants);
            if has {
                assert_eq!(m.angle(door), (0.5, 1), "the other button's");
            }
            (m.result(BUTTON, b), [b, knocks].map(|o| m.rows_of(o)))
        };
        let (here, there) = (run(false), run(true));
        assert_eq!(here.0, GONE);
        assert_eq!(here, there);
    });
}

/// What comes of a guess is one: of a door that is open, the button that asks for it, and what a button that is open does to a
/// door. Others who use neither are sure. Red if only the reader is open, or only what it changed.
#[test]
fn a_guess_goes_on_through_calls() {
    big_stack(|| {
        for guess in [1, 10] {
            let mut m = Machine::new(door_and_button());
            let (door, other) = (m.door(1, OPEN), m.door(2, OPEN));
            let b = m.button(10, BUTTON, door, OPENS, 1.0);
            let sure = m.button(11, BUTTON, other, OPENS, 1.0);
            m.part(&[ObjectId::from_u128(guess)]);
            let r = m.step(0);
            assert_eq!([b, sure].map(|b| m.result(BUTTON, b)), [OPENED; 2], "it runs all the same");
            assert!(r.open.contains(&b) || guess == 10, "{:?}", r.open);
            assert!(r.open.contains(&door) || guess == 1, "{:?}", r.open);
            assert!(!r.open.contains(&sure), "{:?}", r.open);
        }
        // What a method makes for it too.
        let mut m = Machine::new(door_and_button());
        let door = m.door(1, OPEN);
        let b = m.knocker(10, door, KNOCKS, LEAVES);
        m.part(&[b]);
        let r = m.step(0);
        assert!(r.created.len() == 1 && r.created.iter().all(|(id, _)| r.open.contains(id)), "{:?}", r.open);
    });
}

/// A button that isn't here called two gates in a row, each of which opens a door of its own. The second one asks for something that
/// isn't here either. The first gate's door is open and is no guess; of the second one nothing happened, and it is a guess, with the
/// door that it had opened by then. A run that says it called something its script can't call is refused whole. Red if the first
/// call is taken back with the second, if the second door counts as sure, and if part of a run that can't be goes in.
#[test]
fn one_call_that_cant_be_made_leaves_the_others() {
    big_stack(|| {
        let scripts = vec![(DOOR, "door", DOOR, 0), (OTHER, "button", DOOR, 1), (BUTTON, "button", OTHER, 2)];
        let world = |second: u32| {
            let mut m = Machine::new(scripts.clone());
            let doors = [m.door(1, OPEN), m.door(2, OPEN)];
            let gates = [m.button(20, OTHER, doors[0], 0, 0.0), m.button(21, OTHER, doors[1], second, 0.0)];
            m.part(&[]);
            (m, doors, gates)
        };
        let system = load("button").1.systems.iter().position(|s| s.name == "press").unwrap() as u32;
        let run_of = RunOf { script: BUTTON, system, object: ObjectId::from_u128(10) };
        let call = |on: ObjectId, force: &[u8]| Called {
            within: None,
            slot: 0,
            on,
            args: force.to_vec(),
            told: false,
            hits: BTreeSet::new(),
            asked: Asked::default(),
        };
        let said = |calls| Afar::from([(run_of, Some(Outcome { calls, ..Outcome::default() }))]);
        let force = 1.5f32.to_le_bytes();

        let (mut m, doors, gates) = world(LOOKS_FOR_MORE);
        let r = m.step_among(0, &said(vec![call(gates[0], &force), call(gates[1], &force)]));
        assert_eq!(doors.map(|d| m.angle(d)), [(1.5, 1), (0.0, 0)]);
        assert!(r.open.contains(&gates[1]) && r.open.contains(&doors[1]), "{:?}", r.open);
        assert!(!r.open.contains(&gates[0]) && !r.open.contains(&doors[0]), "{:?}", r.open);

        // The same for a button that is here: what its gate had done by then is a guess too.
        let b = m.button(11, BUTTON, gates[1], OPENS, 1.0);
        let r = m.step(1);
        assert!([b, gates[1], doors[1]].iter().all(|o| r.open.contains(o)), "{:?}", r.open);
        assert_eq!(m.angle(doors[1]), (0.0, 0));

        let (mut m, doors, gates) = world(0);
        let nan = f32::NAN.to_le_bytes();
        let good = || call(gates[1], &force);
        let wrong = [
            call(gates[1], &force[..2]),
            call(gates[1], &nan),
            Called { slot: 99, ..good() },
            // In itself, and in one that opens a door and declares only two calls.
            Called { within: Some(1), ..good() },
            Called { within: Some(0), slot: 2, on: doors[1], ..good() },
        ];
        for wrong in wrong {
            let r = m.step_among(0, &said(vec![call(gates[0], &force), wrong]));
            assert_eq!((r.afar_refused, doors.map(|d| m.angle(d))), (1, [(0.0, 0); 2]));
            assert!(r.open.is_empty(), "{:?}", r.open);
        }
    });
}

/// A button presses a gate, whose method opens a door. Whoever has only the door is told that as well: it is open there too, and no
/// guess. If the gate did something to the door by a command, the door is a guess there, since that isn't told. If the run was too
/// much to tell, all that it did something to is a guess, and the button if that is here. Red if only the calls are
/// told that the system itself made, if a call is made again where its method has made it already, and if too much is told as nothing.
#[test]
fn a_call_in_a_method_reaches_whoever_has_only_its_target() {
    big_stack(|| {
        let scripts = vec![(DOOR, "door", DOOR, 0), (OTHER, "button", DOOR, 1), (BUTTON, "button", OTHER, 2)];
        let mut whole = Machine::new(scripts);
        whole.acts = Some(StageActs { shape_limit: 1000, ..StageActs::default() });
        let door = whole.door(1, OPEN);
        let gate = whole.button(20, OTHER, door, 0, 0.0);
        let button = whole.button(10, BUTTON, gate, OPENS, 1.5);
        let parts = [vec![gate, button], vec![button], vec![door, button]].map(|gone| {
            let mut m = whole.without(&gone);
            m.part(&[]);
            m
        });
        let runs = whole.step_among(0, &Afar::new()).runs;
        assert_eq!(whole.angle(door), (1.5, 1));
        let sent = |o: &Outcome| Outcome::from_bytes(&o.to_bytes());
        let away: Afar = runs.iter().filter(|r| r.0.object == button).map(|(k, o)| (*k, sent(o))).collect();
        assert_eq!(away.len(), 1);
        let Some((run_of, Some(did))) = away.first_key_value() else { panic!("{away:?}") };
        // `open`, in it the door's, and then `angle`.
        assert_eq!(
            did.calls.iter().map(|c| (c.within, c.on)).collect::<Vec<_>>(),
            [(None, gate), (Some(0), door), (None, gate)]
        );
        let [mut doors, mut both, mut gates] = parts;
        for m in [&mut doors, &mut both] {
            let r = m.step_among(0, &away);
            assert_eq!((m.angle(door), r.afar_refused), ((1.5, 1), 0));
            assert!(r.open.is_empty(), "{:?}", r.open);
        }
        // Whose method can't do its part here.
        assert!(gates.step_among(0, &away).open.contains(&gate));

        // The method's own commands aren't told, only on what.
        let mut hit = did.clone();
        hit.calls.truncate(1);
        hit.calls[0].hits = BTreeSet::from([door]);
        let r = doors.step_among(1, &Afar::from([(*run_of, Some(hit))]));
        assert_eq!((r.open, doors.angle(door)), (BTreeSet::from([door]), (1.5, 1)));

        let much = Afar::from([(*run_of, Some(did.too_much()))]);
        let r = both.step_among(1, &much);
        assert_eq!((r.open, r.afar_refused), (BTreeSet::from([door, gate]), 0));
        assert_eq!(both.angle(door), (1.5, 1));
        let mut own = whole.without(&[gate]);
        own.part(&[]);
        let r = own.step_among(1, &much);
        assert!([button, door].iter().all(|o| r.open.contains(o)), "{:?}", r.open);
    });
}

/// A button tells a gate to open, whose method tells a door, and each is on another machine. The gate's says what came of the call on
/// it, apart from the run, and the door opens there as in one world. Red if what came of a call made elsewhere isn't noted.
#[test]
fn a_push_goes_on_from_whoever_has_the_gate() {
    big_stack(|| {
        let sent = |o: &Outcome| Outcome::from_bytes(&o.to_bytes()).expect("sound");
        let scripts = vec![(DOOR, "door", DOOR, 0), (OTHER, "button", DOOR, 1), (BUTTON, "button", OTHER, 2)];
        let mut whole = Machine::new(scripts);
        whole.acts = Some(StageActs { shape_limit: 1000, ..StageActs::default() });
        let door = whole.door(1, OPEN);
        let gate = whole.button(20, OTHER, door, PASSES_ON, 0.0);
        let button = whole.button(10, BUTTON, gate, TELLS_ONLY, 1.5);
        let [mut first, mut second, mut third] = [[door, gate], [door, button], [gate, button]].map(|gone| {
            let mut m = whole.without(&gone);
            m.part(&[]);
            m
        });
        whole.step(0);
        assert_eq!(whole.angle(door), (1.5, 1));
        let ran = first.step_among(0, &Afar::new());
        assert!(ran.open.is_empty() && ran.onward.is_empty());
        let (run_of, did) = ran.runs.first_key_value().map(|(k, o)| (*k, sent(o))).expect("it ran");
        assert_eq!((run_of.object, &did.calls[..].iter().map(|c| c.on).collect::<Vec<_>>()[..]), (button, &[gate][..]));

        let away = Afar::from([(run_of, Some(did.clone()))]);
        let r = second.step_among(0, &away);
        assert!(r.open.is_empty(), "{:?}", r.open);
        let onward: Vec<(RunOf, Way, Vec<ObjectId>)> =
            r.onward.iter().map(|((run, way), c)| (*run, way.clone(), c.iter().map(|c| c.on).collect())).collect();
        assert_eq!(onward, [(run_of, vec![0], vec![gate, door])]);
        let ((_, way), calls) = r.onward.first_key_value().expect("one");
        let of: BTreeMap<Way, (ObjectId, Outcome)> =
            pe_world::ran::told_in(calls, way).into_iter().map(|(w, o)| (w, (o.calls[0].on, sent(&o)))).collect();

        // Without it nothing comes of the run there, and nothing is a guess.
        let r = third.step_among(0, &away);
        assert!(r.open.is_empty() && r.onward.is_empty() && third.angle(door) == (0.0, 0));
        let all = did.with_told(&of);
        let r = third.step_among(1, &Afar::from([(run_of, Some(all.clone()))]));
        assert_eq!((third.angle(door), r.afar_refused), ((1.5, 1), 0));
        assert!(r.open.is_empty(), "{:?}", r.open);
        // Nobody else has to be told of the door: that call has nothing in it.
        let more = r.onward.iter().flat_map(|((_, way), c)| pe_world::ran::told_in(c, way)).count();
        assert_eq!(more, 0);
    });
}

/// A push goes from script to script, each one's object on a machine of its own. It ends after as many as in one world: what is told of
/// a call says where in its run it is, so each machine counts from the button on. Red if each counts from where it takes over.
#[test]
fn a_push_over_many_machines_ends_at_the_limit() {
    big_stack(|| {
        for (n, angle) in [(run::MAX_CHAIN, (1.0, 1)), (run::MAX_CHAIN + 1, (0.0, 0))] {
            let key = |k: usize| Hash([k as u8; 32]);
            let mut scripts = vec![(key(1), "door", DOOR, 0)];
            scripts.extend((2..=n).map(|k| (key(k), "button", key(k - 1), k as u64)));
            let mut whole = Machine::new(scripts);
            whole.acts = Some(StageActs { shape_limit: 1000, ..StageActs::default() });
            let mut all = vec![whole.door(1, OPEN)];
            for k in 2..=n {
                let does = if k == n { TELLS_ONLY } else { PASSES_ON };
                all.push(whole.button(10 + k as u128, key(k), all[k - 2], does, 1.0));
            }
            let mut parts: Vec<Machine> = (all.iter())
                .map(|own| {
                    let mut m = whole.without(&all.iter().copied().filter(|o| o != own).collect::<Vec<_>>());
                    m.part(&[]);
                    m
                })
                .collect();
            whole.step(0);
            assert_eq!(whole.angle(all[0]), angle, "{n} scripts");
            let ran = parts.pop().expect("the button's").step_among(0, &Afar::new()).runs;
            let (run_of, did) = ran.into_iter().next().expect("it ran");
            let mut of: BTreeMap<Way, (ObjectId, Outcome)> = BTreeMap::new();
            while let Some(mut m) = parts.pop() {
                let r = m.step_among(0, &Afar::from([(run_of, Some(did.with_told(&of)))]));
                assert_eq!((r.afar_refused, r.open.len()), (0, 0), "{n} scripts, {} left", parts.len());
                let told = r.onward.iter().flat_map(|((_, way), c)| pe_world::ran::told_in(c, way));
                of.extend(told.map(|(w, o)| (w, (o.calls[0].on, o))));
                if parts.is_empty() {
                    assert_eq!(m.angle(all[0]), angle, "{n} scripts");
                }
            }
            assert_eq!(of.len(), n - 2);
        }
    });
}

/// A button opens a gate, that one a second gate, and that asks for something that isn't here before it would open its door. Nothing has
/// been changed by then, but in one world the door may be open. So all on the way are guesses with what they name, whether the button
/// called or only told, and also if its run comes from elsewhere. Red if a push that lacks something makes only its own target a guess, and
/// if only what the first one names is one.
#[test]
fn whatever_lacks_something_on_the_way_may_have_done_its_part() {
    big_stack(|| {
        const THIRD: Hash = Hash([6; 32]);
        let scripts = vec![
            (DOOR, "door", DOOR, 0),
            (OTHER, "button", DOOR, 1),
            (THIRD, "button", OTHER, 2),
            (BUTTON, "button", THIRD, 3),
        ];
        for does in [OPENS, TELLS_ONLY] {
            let mut m = Machine::new(scripts.clone());
            let (door, other) = (m.door(1, OPEN), m.door(2, OPEN));
            let second = m.button(20, OTHER, door, LOOKS_FIRST, 0.0);
            let first = m.button(21, THIRD, second, 0, 0.0);
            let button = m.button(10, BUTTON, first, does, 1.0);
            let mut without = m.without(&[button]);
            m.part(&[]);
            let r = m.step_among(0, &Afar::new());
            assert!([first, second, door].iter().all(|o| r.open.contains(o)), "{does}: {:?}", r.open);
            assert_eq!((r.open.contains(&button), r.open.contains(&other)), (does == OPENS, false));

            without.part(&[]);
            let system = load("button").1.systems.iter().position(|s| s.name == "press").unwrap() as u32;
            let args = 1.0f32.to_le_bytes().to_vec();
            let call = Called {
                within: None,
                slot: 0,
                on: first,
                args,
                told: does == TELLS_ONLY,
                hits: BTreeSet::new(),
                asked: Asked::default(),
            };
            let did = Outcome { calls: vec![call], ..Outcome::default() };
            let r = without.step_among(0, &Afar::from([(RunOf { script: BUTTON, system, object: button }, Some(did))]));
            assert_eq!(r.open, BTreeSet::from([first, second, door]), "{does}");
        }
    });
}

/// What a guest's button did elsewhere reaches only what that guest made, as if the button were here (world-model.md 7.8a). Red if a
/// button that isn't here is taken for nobody's.
#[test]
fn a_guests_button_that_is_elsewhere_removes_nobody_elses() {
    use pe_core::MemberKey;
    big_stack(|| {
        let guest = MemberKey([7; 32]);
        for (by, gone) in [(None, true), (Some(guest), false)] {
            let mut m = Machine::new(door_and_button());
            let (theirs, button) = (m.button(11, BUTTON, ObjectId::NONE, 0, 0.0), ObjectId::from_u128(10));
            m.part(&[]);
            let system = load("button").1.systems.iter().position(|s| s.name == "press").unwrap() as u32;
            let mut commands = words(&[pe_sdk::layout::Command::Destroy as u32, 24]);
            let v = theirs.to_u128();
            commands.extend([((v >> 64) as u64).to_le_bytes(), (v as u64).to_le_bytes()].concat());
            commands.extend([0; 8]);
            let did = Outcome { commands, guest: by, ..Outcome::default() };
            let r = m.step_among(0, &Afar::from([(RunOf { script: BUTTON, system, object: button }, Some(did))]));
            assert_eq!((m.store.exists(theirs), r.afar_refused), (!gone, 0), "{by:?}: {:?}", r.refused);
        }
    });
}

/// A rope opens its door once it was pulled, and that it was is a guess. So the door is one too, though the rope's system waits for a
/// change and isn't paid for like others. Whatever reads the door in the same stage reads a guess. Red if what a method wrote goes by
/// who paid.
#[test]
fn a_guess_goes_on_from_a_system_that_waits() {
    big_stack(|| {
        let mut m = Machine::new(vec![(DOOR, "door", DOOR, 0), (ROPE, "rope", DOOR, 1), (BUTTON, "button", DOOR, 2)]);
        let doors = [m.door(1, OPEN), m.door(2, OPEN)];
        let ropes = [m.rope(10, "Rope", doors[0], &[]), m.rope(11, "Rope", doors[1], &[])];
        let asks = [m.button(20, BUTTON, doors[0], CLOCKS, 0.0), m.button(21, BUTTON, doors[1], CLOCKS, 0.0)];
        m.step(0);
        assert_eq!(doors.map(|d| m.angle(d)), [(0.0, 0); 2], "nobody has pulled yet");
        for r in ropes {
            let mut row = m.store.get_raw(id(ROPE, "Rope"), r).unwrap().to_vec();
            row[16] = 1;
            m.store.insert_raw(id(ROPE, "Rope"), r, &row).unwrap();
        }
        m.part(&[ropes[0]]);
        let r = m.step(1);
        assert_eq!(doors.map(|d| m.angle(d)), [(1.0, 1); 2]);
        // Its rope was one before.
        assert!([doors[0], asks[0]].iter().all(|o| r.open.contains(o)), "{:?}", r.open);
        assert!([ropes[1], doors[1], asks[1]].iter().all(|o| !r.open.contains(o)), "{:?}", r.open);
    });
}

/// Of three objects that look at one another, one looks at something that isn't here, and somebody says what it did. The others are
/// paid for once, as where all of it is, though the system runs again with that. Red if they are paid for twice.
#[test]
fn a_run_taken_from_elsewhere_costs_the_others_nothing() {
    big_stack(|| {
        let mut whole = Machine::new(vec![(DOOR, "door", DOOR, 0), (ROPE, "rope", DOOR, 1)]);
        whole.acts = Some(StageActs { shape_limit: 1000, ..StageActs::default() });
        let saw = [("Saw", vec![0; 4])];
        let far = ObjectId::from_u128(99);
        whole.rope(99, "Look", far, &[]);
        let all: Vec<_> = (0..20u128)
            .map(|n| whole.rope(10 + n, "Look", if n == 5 { far } else { ObjectId::from_u128(10) }, &saw))
            .collect();
        let mut part = whole.without(&[far]);
        part.part(&[]);
        let runs = whole.step_among(0, &Afar::new()).runs;
        let away: Afar = runs.into_iter().filter(|(k, _)| k.object == all[5]).map(|(k, o)| (k, Some(o))).collect();
        assert_eq!(away.len(), 1);
        let alone = part.without(&[]).step_among(0, &Afar::new());
        assert_eq!(alone.open, BTreeSet::from([all[5]]));
        let told = part.step_among(0, &away);
        assert!(told.open.is_empty() && told.calls > alone.calls, "it ran again: {:?}", told.open);
        assert_eq!(told.work, alone.work);
        assert!(all.iter().all(|&o| part.word(ROPE, "Saw", o, 0) == 1));
    });
}

/// A method mustn't write what the system that called it writes on one of its own objects, and that holds as well if the system waits
/// on that object, or somebody else says what it did there. Red if only the objects count on which it runs here.
#[test]
fn an_object_that_waits_is_in_use_all_the_same() {
    big_stack(|| {
        let mut whole = Machine::new(vec![(DOOR, "door", DOOR, 0), (ROPE, "rope", DOOR, 1)]);
        whole.acts = Some(StageActs { shape_limit: 1000, ..StageActs::default() });
        let far = whole.door(99, OPEN);
        let second = ObjectId::from_u128(11);
        let twist = |m: &mut Machine, n: u128, on: ObjectId| {
            let o = m.door(n, OPEN);
            let v = on.to_u128();
            let row = [((v >> 64) as u64).to_le_bytes(), (v as u64).to_le_bytes()].concat();
            m.carry(o, ROPE, &[("Twist", row), ("Twisted", vec![0; 4])]);
            o
        };
        let both = [twist(&mut whole, 10, second), twist(&mut whole, 11, far)];
        let mut part = whole.without(&[far]);
        part.part(&[]);
        let runs = whole.step_among(0, &Afar::new()).runs;
        let away: Afar = runs.into_iter().filter(|(k, _)| k.object == both[1]).map(|(k, o)| (k, Some(o))).collect();
        let r = part.step_among(0, &away);
        let results = |m: &Machine| both.map(|o| m.word(ROPE, "Twisted", o, 0));
        assert_eq!((results(&whole), results(&part)), ([2, 1], [2, 1]));
        assert_eq!((r.open.len(), r.afar_refused), (0, 0), "{:?}", r.open);
        assert_eq!(both.map(|o| part.angle(o)), both.map(|o| whole.angle(o)));
    });
}

/// Buttons in two places press the same doors, and each place has only its own buttons. What the others did comes as their calls
/// and goes in between the own ones, so both places have the doors as one world has them, and their own buttons see the same.
/// Red if what comes from elsewhere goes in after the own ones, or if a call's result comes in place of the call.
#[test]
fn what_scripts_did_elsewhere_goes_in_at_its_place() {
    big_stack(|| {
        let mut whole = Machine::new(door_and_button());
        whole.acts = Some(StageActs { shape_limit: 1000, ..StageActs::default() });
        let doors = [whole.door(1, OPEN), whole.door(2, COUNTS), whole.door(3, OPEN), whole.door(4, SHUT)];
        // By turns here and there, and what each is told depends on who pressed before.
        let press = |n: u128, w: &mut Machine| {
            let (does, force) = ([OPENS, ASKS, OPENS, OPENS][(n % 4) as usize], 0.25 * n as f32);
            w.button(10 + n, BUTTON, doors[(n / 2 % 4) as usize], does, force)
        };
        let buttons: Vec<ObjectId> = (0..16).map(|n| press(n, &mut whole)).collect();
        // One breaks its door's script there, on that door alone.
        let broken = whole.door(5, OPEN);
        let knock = whole.knocker(40, broken, KNOCKS, LEAVES_AND_PANICS);
        let (here, there): (Vec<ObjectId>, Vec<ObjectId>) =
            buttons.iter().copied().chain([knock]).partition(|b| b.to_u128() % 3 == 0);
        let mut parts = [whole.without(&there), whole.without(&here)];
        for f in 0..4 {
            whole.step(f);
            // What each does, found on a copy, as bytes.
            let runs = [0, 1].map(|p: usize| {
                let r = parts[p].without(&[]).step_among(f, &Afar::new());
                let own = [&here, &there][p];
                assert!(r.runs.keys().all(|run| own.contains(&run.object)), "{:?}", r.runs.keys());
                let sent = r.runs.into_iter().map(|(k, o)| (k, Outcome::from_bytes(&o.to_bytes())));
                sent.collect::<Afar>()
            });
            assert!(runs.iter().all(|r| !r.is_empty() && r.values().all(Option::is_some)));
            for p in [0, 1] {
                let r = parts[p].step_among(f, &runs[1 - p]);
                assert_eq!(r.afar_refused, 0);
                for o in doors.iter().chain([&broken]).chain([&here, &there][p]) {
                    assert_eq!(parts[p].rows_of(*o), whole.rows_of(*o), "step {f}, place {p}: {o:?}");
                }
            }
        }
        assert!(whole.angle(doors[0]).1 > 4 && whole.angle(doors[1]).1 > 4);
        assert!(whole.rows_of(broken).last().unwrap().is_some(), "it stopped there");
    });
}

/// A button is here and its door isn't: somebody who has both says what it did. Then it is no guess, and has what it would have
/// in one world. If they say that it did nothing, or say nothing though they speak for it, that counts too. Nobody may write more so
/// than the script could, and what can run here runs here, whatever is said of it. Red if what was said comes first.
#[test]
fn a_run_that_needs_what_isnt_here_is_taken_from_whoever_has_it() {
    big_stack(|| {
        let mut whole = Machine::new(door_and_button());
        whole.acts = Some(StageActs { shape_limit: 1000, ..StageActs::default() });
        let door = whole.door(99, OPEN);
        let b = whole.button(10, BUTTON, door, OPENS, 1.0);
        let mut part = whole.without(&[door]);
        part.part(&[]);
        let run = whole.step_among(0, &Afar::new()).runs;
        assert_eq!(run.keys().map(|r| r.object).collect::<Vec<_>>(), [b]);
        let run_of: RunOf = *run.keys().next().unwrap();
        assert!(run[&run_of].asked.things.contains(&door));
        let before = part.without(&[]);
        assert_eq!(part.step(0).open, BTreeSet::from([b]), "nobody said anything");
        let mut part = before;
        part.part(&[]);
        let away: Afar = run.iter().map(|(k, o)| (*k, Some(o.clone()))).collect();
        let r = part.step_among(0, &away);
        assert!(r.open.is_empty() && r.runs.is_empty(), "{:?}", r.open);
        assert!(r.wants.is_empty(), "nobody has to look for what somebody else did there: {:?}", r.wants);
        assert_eq!((part.rows_of(b), part.result(BUTTON, b)), (whole.rows_of(b), OPENED));
        let r = part.step_among(1, &Afar::from([(run_of, None)]));
        assert!(r.open.is_empty() && r.written.is_empty());
        // A row the system only reads.
        let row = part.rows_of(b)[3].clone().unwrap();
        let more = Outcome { rows: vec![("Button".into(), vec![0; row.len()])], ..Outcome::default() };
        let r = part.step_among(2, &Afar::from([(run_of, Some(more))]));
        assert_eq!((r.afar_refused, part.rows_of(b)[3].clone()), (1, Some(row)));
        assert_eq!(r.open, BTreeSet::from([b]), "that is as if nobody had said anything");
        // That the script stopped there: in another step, and by another system.
        for (step, system) in [(7u64, run_of.system), (2, 99)] {
            let mark = [&step.to_le_bytes()[..], &1u32.to_le_bytes(), &system.to_le_bytes()].concat();
            let stops = Outcome { rows: vec![(pe_world::script::STOPS_NAME.into(), mark)], ..Outcome::default() };
            let r = part.step_among(2, &Afar::from([(run_of, Some(stops))]));
            assert_eq!((r.afar_refused, r.open), (1, BTreeSet::from([b])));
        }
        let r = part.step_told(3, &Afar::new(), &[b]);
        assert!(r.open.is_empty() && r.written.is_empty(), "{:?}", r.open);
        assert_eq!(part.step_told(4, &Afar::new(), &[door]).open, BTreeSet::from([b]));
        let pressed = whole.rows_of(b)[4].clone().unwrap();
        let said = Outcome { rows: vec![("Pressed".into(), vec![0; pressed.len()])], ..Outcome::default() };
        let r = whole.step_among(5, &Afar::from([(run_of, Some(said))]));
        assert_eq!((r.afar_differs, r.afar_refused), (1, 0));
        assert_eq!((whole.angle(door).1, whole.result(BUTTON, b)), (2, OPENED));
    });
}

/// `ctx.tell` does what a call does, at once, and its caller can't tell what came of it: a door that is gone, one that is shut and
/// one whose method breaks or never ends leave the same behind as one that opens, and what the caller wrote stays. The door's
/// script stops on the door it broke on. If the caller breaks after it, nothing of it happened. Red if a method that never ends
/// takes its caller along.
#[test]
fn what_is_only_told_gives_nothing_back() {
    big_stack(|| {
        let mut m = Machine::new(door_and_button());
        let doors = [(1, OPEN), (2, SHUT), (3, PANICS), (4, HANGS), (5, OPEN)].map(|(n, lock)| m.door(n, lock));
        let gone = ObjectId::from_u128(999);
        let told = [doors[0], doors[1], doors[2], doors[3], gone].into_iter().zip(20..);
        let b: Vec<ObjectId> = told.map(|(d, n)| m.button(n, BUTTON, d, TELLS, 1.5)).collect();
        let breaks = m.button(30, BUTTON, doors[4], TELLS_AND_PANICS, 1.0);
        let r = m.step(0);
        assert!(b.iter().all(|b| m.result(BUTTON, *b) == 1), "it wrote what it wrote");
        assert_eq!(doors.map(|d| m.angle(d)), [(1.5, 1), (0.0, 0), (0.0, 0), (0.0, 0), (0.0, 0)]);
        assert_eq!(m.float(BUTTON, "Pressed", b[0], 2), 1.5, "it happened at once");
        let at = BTreeSet::from([(DOOR, doors[2]), (DOOR, doors[3]), (BUTTON, breaks)]);
        assert_eq!(stopped(&r).into_iter().collect::<BTreeSet<_>>(), at);
        // The next step goes on as before.
        let r = m.step(1);
        assert_eq!((faults(&r), m.angle(doors[0])), (vec![], (3.0, 2)));
        // What a method used that was told is in the step's work.
        let work = |lock: u32| {
            let mut m = Machine::new(door_and_button());
            let door = m.door(1, lock);
            m.button(20, BUTTON, door, TELLS, 1.0);
            m.step(0).work
        };
        assert!(work(HANGS) >= work(SHUT) + pe_logic::run::TELL_FUEL / 2);
    });
}

/// Who only tells needs nothing of the door: with the door elsewhere the button runs and is no guess, and whoever has the door has it
/// opened there by what is said of the run. Red if the button waits for the door.
#[test]
fn a_door_that_is_told_may_be_elsewhere() {
    big_stack(|| {
        let mut whole = Machine::new(door_and_button());
        whole.acts = Some(StageActs { shape_limit: 1000, ..StageActs::default() });
        let door = whole.door(99, OPEN);
        let b = whole.button(10, BUTTON, door, TELLS, 1.0);
        let (mut here, mut there) = (whole.without(&[door]), whole.without(&[b]));
        here.part(&[]);
        whole.step(0);
        let r = here.step_among(0, &Afar::new());
        // It also looks at the door afterwards, and that does need it.
        assert_eq!(r.open, BTreeSet::from([b]));
        let quiet = |m: &mut Machine| m.button(11, BUTTON, door, TELLS_ONLY, 0.5);
        quiet(&mut whole);
        quiet(&mut here);
        let (all, r) = (whole.step_among(1, &Afar::new()), here.step_among(1, &Afar::new()));
        assert_eq!(r.open, BTreeSet::from([b]));
        assert_eq!(r.runs.len(), 1);
        assert!(r.runs.iter().all(|(k, o)| all.runs.get(k) == Some(o)));
        let away = r.runs.into_iter().map(|(k, o)| (k, Some(o))).collect();
        there.step_among(1, &away);
        assert_eq!(there.angle(door), (0.5, 1));
    });
}

/// A cell with six buttons, two ropes and six objects that look, of which some need a door or an object in the next cell. All in
/// the world as it is, then what is in the cell, and then what isn't.
fn a_cell_that_needs_another(lock: u32) -> (Machine, Vec<ObjectId>, Vec<ObjectId>) {
    let mut whole = Machine::new(vec![(DOOR, "door", DOOR, 0), (ROPE, "rope", DOOR, 1), (BUTTON, "button", DOOR, 2)]);
    whole.acts = Some(StageActs { shape_limit: 1000, ..StageActs::default() });
    let far = [whole.door(900, lock), whole.door(901, lock), whole.door(902, lock)];
    let door = whole.door(1, OPEN);
    let buttons = (0..6usize).map(|n| {
        let to = if n % 2 == 1 { far[n / 2] } else { door };
        whole.button(10 + n as u128, BUTTON, to, OPENS, 1.0)
    });
    let mut here: Vec<ObjectId> = buttons.collect();
    here.extend([whole.rope(30, "Rope", door, &[]), whole.rope(31, "Rope", far[0], &[])]);
    // None of them finds a `Look` there, so they do nothing.
    here.extend((0..6u128).map(|n| {
        let at = if n % 2 == 1 { far[0] } else { door };
        whole.rope(40 + n, "Look", at, &[("Saw", vec![0; 4])])
    }));
    here.push(door);
    whole.cells = Arc::new(here.iter().map(|&o| (o, 0)).chain(far.iter().map(|&o| (o, 1))).collect());
    (whole, here, far.to_vec())
}

/// Two steps of the world with this budget for each cell, on a machine that has all of it and on one that has only the first
/// cell, which is told what the first says of it; `told` may change that. Whether they agree on the cell, how many scripts
/// were stopped there, and how much the second one counted in the last step.
fn both_cells_and_one(
    (whole, here, far): &(Machine, Vec<ObjectId>, Vec<ObjectId>),
    budget: u64,
    told: impl Fn(Outcome) -> Option<Outcome>,
) -> (bool, usize, u64) {
    let mut all = whole.with_budget(budget, &[]);
    let mut part = whole.with_budget(budget, far);
    part.part(&[]);
    let mut out = (true, 0, 0);
    for f in 0..2 {
        if f == 1 {
            // Only now is there anything the ropes wait for.
            for m in [&mut all, &mut part] {
                for r in [30, 31].map(ObjectId::from_u128) {
                    let mut row = m.store.get_raw(id(ROPE, "Rope"), r).unwrap().to_vec();
                    row[16] = 1;
                    m.store.insert_raw(id(ROPE, "Rope"), r, &row).unwrap();
                }
            }
        }
        let a = all.step_among(f, &Afar::new());
        let of = a.runs.iter().filter(|(run, _)| here.contains(&run.object));
        let away = of.filter_map(|(run, o)| Some((*run, Some(told(o.clone())?)))).collect();
        let p = part.step_told(f, &away, here);
        assert_eq!(p.afar_refused, 0);
        // By the marks in the world. A machine that was only told of a run has the mark, but reports no failure of its own.
        out.0 &= here.iter().all(|&o| all.all_of(o) == part.all_of(o));
        out.1 += stopped(&a).iter().filter(|s| here.contains(&s.1)).count();
        out.2 = p.work;
    }
    out
}

/// What a run cost where it could be done counts in its object's cell everywhere (4.5): whatever the budget, a machine that has only
/// that cell runs out in the same step and stops the same scripts on the same objects as one that has the next cell too. Red if the
/// cost isn't told, if it isn't told of runs that came to nothing since the cell ran out, or if one that did nothing isn't counted
/// alike.
#[test]
#[ignore = "the script budget goes (user, 2026-12-25), and this test with it"]
fn a_cell_runs_out_alike_wherever_its_scripts_can_run() {
    big_stack(|| {
        let world = a_cell_that_needs_another(OPEN);
        let (_, _, most) = both_cells_and_one(&world, 60_000_000, Some);
        let budgets = || (0..60).map(|k| most / 4 + most * k / 60);
        let mut ran_out = 0;
        for b in budgets() {
            let (same, stops, _) = both_cells_and_one(&world, b, Some);
            assert!(same, "a budget of {b} of {most}, {stops} stopped");
            ran_out += usize::from(stops > 0);
        }
        assert!((10..55).contains(&ran_out), "{ran_out}");
        // And each part of that is needed.
        let unlike = |told: fn(Outcome) -> Option<Outcome>| {
            budgets().filter(|b| !both_cells_and_one(&world, *b, told).0).count()
        };
        assert!(unlike(|o| Some(Outcome { cost: Cost::default(), ..o })) > 0, "a run without its cost");
        assert!(unlike(|o| (!o.rows.is_empty() || !o.calls.is_empty()).then_some(o)) > 0, "a cost alone");
    });
}

/// What failed runs cost has a limit of its own, and that is reached alike, too: three methods that never end, in the next cell. Red
/// if what a failed run cost isn't told, or counts like that of any other.
#[test]
fn failures_run_out_alike_wherever_scripts_can_run() {
    big_stack(|| {
        let world = a_cell_that_needs_another(HANGS);
        let run = |told: fn(Outcome) -> Option<Outcome>| both_cells_and_one(&world, 4_000_000, told);
        let (same, stops, _) = run(Some);
        assert!(same && stops > 3, "{stops}");
        assert!(!run(|o| Some(Outcome { cost: Cost::default(), ..o })).0);
    });
}

/// Of how many objects a machine is sure in a step of this world, where these aren't there and `away` is told, what the step used, and
/// how much more could have been used in the cell without a difference.
fn sure(
    (whole, here, _): &(Machine, Vec<ObjectId>, Vec<ObjectId>),
    budget: u64,
    gone: &[ObjectId],
    away: &Afar,
) -> (usize, u64, u64) {
    let mut part = whole.with_budget(budget, gone);
    part.part(&[]);
    let r = part.step_among(0, away);
    (here.iter().filter(|o| !r.open.contains(o)).count(), r.work, r.room.expect("the limits go by cell"))
}

/// Where nobody has said yet what some run in a cell cost, and as much as others of that system would have used up the cell's budget, or
/// what failures may use there, what else ran there is a guess: it might not have taken place. Red if it isn't, for each of the two.
/// With room for that nothing else is, however many runs aren't known: maybe nobody can do them, and no word ever comes. Red if each
/// of them counts as all that a call may use.
#[test]
#[ignore = "the script budget goes (user, 2026-12-25), and this test with it"]
fn what_may_have_run_out_is_a_guess() {
    big_stack(|| {
        let world = a_cell_that_needs_another(OPEN);
        let far = &world.2;
        // One button wants what isn't here.
        let one = |budget| sure(&world, budget, &far[2..], &Afar::new());
        let (much, used, _) = one(60_000_000);
        let (little, ..) = one(used + 200);
        assert!(much > 10 && little < much, "{much}, {little}");
        // Three buttons and three that look: they and their like, but not the rest.
        let (all, ..) = sure(&world, 60_000_000, far, &Afar::new());
        assert!(all + 6 > much, "{all}, {much}");
        // Two methods that never end leave one more failure no room.
        let world = a_cell_that_needs_another(HANGS);
        let of = |gone| sure(&world, 60_000_000, gone, &Afar::new()).0;
        let (none, one) = (of(&[]), of(&far[2..]));
        assert!(one + 1 < none, "{one}, {none}");
    });
}

/// A guest who alone says what a run did can make up what it cost: that counts for no more than a run nobody tells of. Red if it counts
/// in full.
#[test]
#[ignore = "the script budget goes (user, 2026-12-25), and this test with it"]
fn what_a_guest_says_a_run_cost_uses_up_no_cell() {
    big_stack(|| {
        let world = a_cell_that_needs_another(OPEN);
        let work = |told: fn(Outcome) -> Option<Outcome>| both_cells_and_one(&world, 60_000_000, told).2;
        const fn lie(claimed: bool) -> Cost {
            Cost { ran: 50_000_000, acts: 0, failed: false, claimed }
        }
        let (honest, made_up) = (work(Some), work(|o| Some(Outcome { cost: lie(true), ..o })));
        assert!(made_up < honest + 100_000, "{made_up}, {honest}");
        assert!(work(|o| Some(Outcome { cost: lie(false), ..o })) > 50_000_000);

        // It may be true, and then others would have run out: nothing in the cell is sure. Of what makes no difference it is.
        let far = &world.2;
        let told = |ran| {
            let mut all = world.0.with_budget(60_000_000, &[]);
            let runs = all.step_among(0, &Afar::new()).runs.into_iter();
            let of = runs.filter(|(run, _)| world.1.contains(&run.object));
            let cost = Cost { ran, claimed: true, ..Cost::default() };
            sure(&world, 60_000_000, far, &of.map(|(run, o)| (run, Some(Outcome { cost, ..o }))).collect())
        };
        let ((much, _, no_room), (little, _, room)) = (told(50_000_000), told(5_000));
        assert!(much < little, "{much}, {little}");
        // Whoever confirms the first ends the doubt, so that has to be stepped again.
        assert!(no_room == 0 && room > 1_000_000, "{no_room}, {room}");
    });
}

/// A button on a thing that flew past the edge of what is here opens that thing's own door, and later one of another thing there. All
/// of them are a guess only for the place that isn't here. What the script does to its own thing gives that no other reason,
/// or it would stay a guess once the place is here. The other one gets one. Red if the first counts like the second.
#[test]
fn what_a_script_does_to_its_own_thing_is_as_right_as_the_thing() {
    big_stack(|| {
        for (does, own) in [(OPENS, true), (OPENS, false), (TELLS, true), (TELLS, false)] {
            let mut m = Machine::new(vec![(DOOR, "door", DOOR, 0), (BUTTON, "button", DOOR, 1)]);
            let doors = [m.door(1, OPEN), m.door(2, OPEN)];
            let b = m.button(10, BUTTON, doors[usize::from(!own)], does, 1.0);
            let mut w = pe_world::World::new(1, pe_world::BlobStore::default());
            w.set_here(pe_world::here::Here::only_from(-4));
            let by = MemberKey([1; 32]);
            for (x, on, at) in [(b, None, 5.0), (doors[0], Some(b), 0.5), (doors[1], None, 9.0)] {
                w.create(x, on, by, pe_world::GENESIS).unwrap();
                let place = pe_core::Offset([at, 0.0, 0.0]);
                let t = match on {
                    Some(_) => pe_sim::Transform::local(place.0),
                    None => pe_sim::Transform::at(pe_core::Pos::ORIGIN.checked_add(place).unwrap()),
                };
                w.insert(x, t).unwrap();
            }
            for x in [b, doors[1]] {
                w.insert(x, pe_world::components::RigidBody::default()).unwrap();
            }
            w.mark_away([b, doors[0], doors[1]], Frame(0));
            assert_eq!(w.open().away.len(), 3);
            let part = pe_world::stage_part::StagePart::of(&w);
            assert!(part.as_ref().is_some_and(|p| p.same_thing(b, doors[0]) && !p.same_thing(b, doors[1])));
            m.acts = Some(StageActs { shape_limit: 1000, part, ..StageActs::default() });
            let r = m.step(0);
            let door = doors[usize::from(!own)];
            assert_eq!(m.angle(door), (1.0, 1), "it opened");
            assert_eq!(r.open.contains(&door), !own, "{does}, its own {own}: {:?}", r.open);
            assert!(!own || r.open.is_empty(), "{does}: {:?}", r.open);
        }
    });
}
