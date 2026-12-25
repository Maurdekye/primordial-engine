//! What scripts do where something is switched off (logic.md 3.2a; world-model.md 3.2c), with `tests/scripts/switch`: none runs
//! there and a search leaves it out, but what is named directly works, on every machine alike, whatever each has seen.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use pe_core::{Frame, Hash, LineId, MemberKey, ObjectId, Offset, Pos};
use pe_logic::manifest::{self, Fields, Manifest};
use pe_logic::run::{self, EngineComponent, Loaded, Logic, RunSettings, StageCtx, StageReport};
use pe_logic::runtime::{self, Fault, Script, Settings};
use pe_sdk::layout::Stage;
use pe_sim::{Component, ComponentDesc, ComponentId, SimStore, Transform};
use pe_world::acts::StageActs;
use pe_world::components::{Active, Folder, Renderer, RigidBody, ids};
use pe_world::script::ENGINE_COMPONENTS;

const TAG: ComponentId = ComponentId(ComponentId::FIRST_USER + 1);
const NAMES: [&str; 16] = [
    "Count",
    "Bell",
    "Rung",
    "Look",
    "Follow",
    "Order",
    "Paint",
    "Blink",
    "Hide",
    "Lamp",
    "Seen",
    "Button",
    "Pressed",
    "Again",
    "pe.marks",
    "pe.stopped",
];

fn id(name: &str) -> ComponentId {
    ComponentId(ComponentId::FIRST_USER + 2 + NAMES.iter().position(|n| *n == name).unwrap() as u128)
}

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let s = Settings::default();
    std::thread::Builder::new().stack_size(s.thread_stack()).spawn(f).unwrap().join().unwrap();
}

fn load() -> (Script, Manifest) {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    let wasm = WASM.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/switch");
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
        let tools = pe_logic::build::Toolchain::current().unwrap();
        pe_logic::build::build(&tools, &dir, &pe_logic::build::engine_sdk(), &target).unwrap_or_else(|e| panic!("{e}"))
    });
    let s = Settings::default();
    let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm).unwrap();
    let m = run::read_manifest(&script).unwrap();
    (script, m)
}

fn bind(script: Script, m: Manifest, store: &SimStore) -> Result<Loaded, String> {
    let engine = ENGINE_COMPONENTS.map(|e| EngineComponent {
        name: e.name,
        id: e.id,
        scripts_may_write: e.scripts_may_write,
        tag: None,
    });
    Loaded::bind(Hash([7; 32]), script, m, &NAMES.map(id), TAG, &engine, store.registry()).map_err(|e| e.to_string())
}

fn running(store: &SimStore) -> Logic {
    let (script, m) = load();
    let mut logic = Logic::new(RunSettings::default());
    logic.insert(bind(script, m, store).unwrap_or_else(|e| panic!("{e}")));
    logic
}

struct Machine {
    store: SimStore,
    logic: Logic,
    next: u128,
    /// Whether a step says what it touched, which released games don't ask for.
    touches: bool,
    held: Vec<ObjectId>,
}

impl Machine {
    fn new() -> Machine {
        let mut registry = pe_world::components::engine_registry();
        registry.register(ComponentDesc::new(TAG, "pe.tag", Vec::new()).unwrap()).unwrap();
        for c in load().1.components.iter().filter(|c| manifest::is_own(&c.name)) {
            registry.register(run::component_desc(c, id(&c.name)).unwrap()).unwrap();
        }
        let mut store = SimStore::new(Arc::new(registry), 5);
        pe_world::components::register_folder(&mut store);
        let logic = running(&store);
        Machine { store, logic, next: 1, touches: true, held: Vec::new() }
    }

    /// An object with the script, a metre from the last one.
    fn object(&mut self, rows: &[(&str, &[u32])]) -> ObjectId {
        let o = ObjectId::from_u128(self.next);
        self.store.create(o).unwrap();
        let at = Pos::ORIGIN.checked_add(Offset([self.next as f64, 0.0, 0.0])).unwrap();
        self.next += 1;
        self.store.insert(o, Transform::at(at)).unwrap();
        self.store.insert_raw(TAG, o, &[]).unwrap();
        for (name, row) in rows {
            let bytes: Vec<u8> = row.iter().flat_map(|w| w.to_le_bytes()).collect();
            self.store.insert_raw(id(name), o, &bytes[..self.store.registry().get(id(name)).unwrap().size()]).unwrap();
        }
        o
    }

    /// One whose row of `name` starts with a reference to `to`.
    fn pointing(&mut self, name: &str, to: ObjectId, rest: [u32; 2]) -> ObjectId {
        let o = self.object(&[]);
        let v = to.to_u128();
        let mut row = ((v >> 64) as u64).to_le_bytes().to_vec();
        row.extend((v as u64).to_le_bytes());
        row.extend(rest.iter().flat_map(|w| w.to_le_bytes()));
        row.resize(self.store.registry().get(id(name)).unwrap().size(), 0);
        self.store.insert_raw(id(name), o, &row).unwrap();
        o
    }

    fn word(&self, name: &str, o: ObjectId, k: usize) -> u32 {
        let row = self.store.get_raw(id(name), o).unwrap();
        u32::from_le_bytes(row[4 * k..4 * k + 4].try_into().unwrap())
    }

    fn switch(&mut self, o: ObjectId, on: bool) {
        let a = self.store.get::<Active>(o).copied().unwrap_or_default();
        self.store.insert(o, Active { on: on.into(), ..a }).unwrap();
    }

    fn list(&mut self, o: ObjectId, off: &[ComponentId]) {
        self.store.insert(o, Active::default().listing(off.iter().copied()).unwrap()).unwrap();
    }

    fn hang(&mut self, o: ObjectId, under: ObjectId) {
        self.store.set_parent_keep_world(o, Some(under), None).unwrap();
    }

    fn stage(&mut self, f: u64) -> StageReport {
        self.store.set_frame(Frame(f));
        let none = BTreeSet::new();
        let acts = StageActs { shape_limit: 100, ..StageActs::default() };
        let mut ctx = StageCtx::new(LineId::origin(), 60, Stage::PrePhysics, &none);
        ctx.validate = Some(Arc::new(|_, _, _| Ok(())));
        ctx.acts = Some(&acts);
        ctx.touches = self.touches;
        let held = self.held.clone();
        ctx.guard = Some(Arc::new(move |o| held.contains(&o)));
        self.logic.run_stage(&mut self.store, &mut ctx)
    }

    /// One frame here and on a machine that has run nothing yet, which must do the same at the same price.
    fn frame(&mut self, f: u64) -> StageReport {
        let mut j = Machine {
            store: self.store.clone(),
            logic: running(&self.store),
            next: 0,
            touches: self.touches,
            held: self.held.clone(),
        };
        let (r, theirs) = (self.stage(f), j.stage(f));
        assert_eq!((r.looks_missed, r.near_missed), (0, 0), "frame {f}");
        assert!(r.failures().is_empty(), "frame {f}: {:?}", r.failures());
        assert_eq!((r.work, r.turns, r.calls), (theirs.work, theirs.turns, theirs.calls), "frame {f}");
        assert_eq!(self.store.checked_state_hash().unwrap(), j.store.checked_state_hash().unwrap(), "frame {f}");
        r
    }
}

fn body(m: &mut Machine, o: ObjectId) {
    m.store.insert(o, RigidBody::DYNAMIC_DEFAULT).unwrap();
}

/// An object that is off, under one that is, or in a folder isn't the script's to run on; nor one on which its mark or the
/// component a system needs is listed as off. The counter goes on where it was. A system that doesn't need the component runs.
#[test]
fn a_script_runs_only_where_it_and_its_object_are_on() {
    big_stack(|| {
        let mut m = Machine::new();
        let n = |m: &mut Machine| m.object(&[("Count", &[10])]);
        let [on, off, under, inside, unmarked, uncounted, other] = std::array::from_fn(|_| n(&mut m));
        let (lid, crate_) = (m.object(&[]), m.object(&[("Count", &[10])]));
        m.hang(under, lid);
        m.hang(inside, crate_);
        m.store.insert(crate_, Folder::default()).unwrap();
        m.switch(off, false);
        m.switch(lid, false);
        m.list(unmarked, &[TAG]);
        m.list(uncounted, &[id("Count")]);
        m.list(other, &[id("Bell"), ids::LIGHT]);
        let all = [on, off, under, inside, unmarked, uncounted, other, crate_];
        let counts = |m: &Machine| all.map(|o| m.word("Count", o, 0));
        let r = m.frame(1);
        assert_eq!(counts(&m), [11, 10, 10, 10, 10, 10, 11, 11], "the folder itself is in play");
        assert_eq!(r.touches[0].touched, [on, other, crate_]);
        m.frame(2);
        // All on again, and out of the folder.
        [off, lid].into_iter().for_each(|o| m.switch(o, true));
        [unmarked, uncounted, other].into_iter().for_each(|o| m.list(o, &[]));
        m.store.remove::<Folder>(crate_).unwrap();
        m.frame(3);
        assert_eq!(counts(&m), [13, 11, 11, 11, 11, 11, 13, 13]);
    });
}

/// What is off, or belongs to a script whose mark is, is read by whoever names it, by `get` as through a link's reference,
/// and changes there show. A search leaves it out unless it includes what is off. In a folder nothing is off: that is what
/// templates are for.
#[test]
fn what_is_off_is_read_by_name_and_left_out_of_a_search() {
    big_stack(|| {
        let mut m = Machine::new();
        let lid = m.object(&[]);
        let it = m.object(&[("Count", &[0]), ("Bell", &[5])]);
        let looks = m.pointing("Look", it, [0, 0]);
        let follows = m.pointing("Follow", it, [0, 0]);
        let mut f = 0;
        let mut sees = |m: &mut Machine| {
            f += 1;
            m.frame(f);
            // Nothing changed, so the link rests, and says the same.
            f += 1;
            m.frame(f);
            ([4, 5, 6].map(|k| m.word("Look", looks, k)), m.word("Follow", follows, 4))
        };
        // Read whole, on, and found by both searches; off, and found by the one that includes that; on without its data.
        const ALL: ([u32; 3], u32) = ([15, 1, 1], 5);
        const OFF: ([u32; 3], u32) = ([3, 0, 1], 5);
        const DATA_OFF: ([u32; 3], u32) = ([7, 0, 1], 5);
        assert_eq!(sees(&mut m), ALL);
        m.switch(it, false);
        assert_eq!(sees(&mut m), OFF);
        m.store.insert_raw(id("Bell"), it, &6u32.to_le_bytes()).unwrap();
        assert_eq!(sees(&mut m), ([3, 0, 1], 6), "the link goes on");
        m.store.insert_raw(id("Bell"), it, &5u32.to_le_bytes()).unwrap();
        m.switch(it, true);
        assert_eq!(sees(&mut m), ALL);
        m.hang(it, lid);
        assert_eq!(sees(&mut m), ALL);
        m.switch(lid, false);
        assert_eq!(sees(&mut m), OFF, "by the object above it");
        m.switch(lid, true);
        assert_eq!(sees(&mut m), ALL);
        m.list(it, &[id("Count")]);
        assert_eq!(sees(&mut m), DATA_OFF, "the component searched for");
        m.list(it, &[id("Bell")]);
        assert_eq!(sees(&mut m), ALL, "another one");
        m.list(it, &[TAG]);
        assert_eq!(sees(&mut m), DATA_OFF, "without its mark the object doesn't have the script");
        m.list(it, &[]);
        m.store.insert(lid, Folder::default()).unwrap();
        assert_eq!(sees(&mut m), ALL, "a template can be read and found");
    });
}

/// A command that names what is off does what it does to what is on. Only a velocity there is lost, without an error: off,
/// an object has no body.
#[test]
fn commands_reach_what_is_off() {
    big_stack(|| {
        const DESTROY: u32 = 1;
        const THROW: u32 = 2;
        let mut m = Machine::new();
        let ball = |m: &mut Machine| {
            let o = m.object(&[]);
            body(m, o);
            o
        };
        let [on, off, unmarked, bodiless] = std::array::from_fn(|_| ball(&mut m));
        m.switch(off, false);
        m.list(unmarked, &[TAG]);
        m.store.insert(bodiless, RigidBody { active: 0, ..RigidBody::DYNAMIC_DEFAULT }).unwrap();
        for o in [on, off, unmarked, bodiless] {
            m.pointing("Order", o, [THROW, 0]);
        }
        let r = m.frame(1);
        assert_eq!(r.launched.iter().map(|l| l.object).collect::<Vec<_>>(), [on, unmarked]);

        let mut m = Machine::new();
        let [on, off, unmarked] = std::array::from_fn(|_| m.object(&[]));
        let (part, foreign) = (m.object(&[]), m.object(&[]));
        assert!(m.store.remove_raw(TAG, foreign).unwrap());
        [part, foreign].into_iter().for_each(|o| m.hang(o, on));
        [off, part, foreign].into_iter().for_each(|o| m.switch(o, false));
        m.list(unmarked, &[TAG]);
        for o in [on, off, unmarked] {
            m.pointing("Order", o, [DESTROY, 0]);
        }
        let r = m.frame(1);
        assert_eq!((r.removed, r.orphaned), (vec![on, part, off, unmarked], vec![foreign]));
    });
}

/// A script switches its object's drawing, by a system and by a link, and goes on while it is off, as one does that only binds
/// it: an engine component that is off does nothing itself, and stops no script.
#[test]
fn a_script_can_make_its_own_lamp_blink() {
    big_stack(|| {
        let mut m = Machine::new();
        let lamp = m.object(&[("Blink", &[0]), ("Paint", &[0])]);
        m.store.insert(lamp, Renderer::default()).unwrap();
        for f in 1..=6u32 {
            m.frame(f.into());
            let shown = m.store.get::<Renderer>(lamp).unwrap().active;
            assert_eq!((m.word("Blink", lamp, 0), u32::from(shown), m.word("Paint", lamp, 0)), (f, (f + 1) % 2, f));
        }
        // With the whole object off, nothing of it runs.
        m.switch(lamp, false);
        m.frame(7);
        assert_eq!((m.word("Blink", lamp, 0), m.word("Paint", lamp, 0)), (6, 6));

        let lamp = m.object(&[("Hide", &[0]), ("Paint", &[0])]);
        m.store.insert(lamp, Renderer::default()).unwrap();
        let shown = |m: &Machine| m.store.get::<Renderer>(lamp).unwrap().active;
        m.frame(8);
        assert_eq!(shown(&m), 0);
        m.frame(9);
        m.store.insert_raw(id("Hide"), lamp, &[1]).unwrap();
        m.frame(10);
        assert_eq!(shown(&m), 1, "the link runs while the drawing is off");
    });
}

/// Of a `Renderer` a script may write `active` alone, and is refused where it binds, whoever built it.
#[test]
fn a_script_writes_no_other_field_of_a_renderer() {
    big_stack(|| {
        let m = Machine::new();
        let field = |name| Renderer::fields().iter().position(|f| f.name == name).unwrap() as u32;
        let with = |writes: Fields| {
            let (script, mut manifest) = load();
            let blink = manifest.systems.iter_mut().find(|s| s.name == "blink").unwrap();
            let at = blink.bound.iter().position(|b| b.0 == "pe.Renderer").unwrap();
            blink.grain[at].writes = writes;
            bind(script, manifest, &m.store).map(|_| ())
        };
        assert_eq!(with(Fields::List(vec![field("active")])), Ok(()));
        for no in [Fields::All, Fields::List(vec![field("size")]), Fields::List(vec![field("active"), field("mesh")])] {
            let why = with(no.clone()).expect_err("refused");
            assert!(why.contains("scripts may write only `active` of pe.Renderer"), "{no:?}: {why}");
        }
    });
}

/// A machine that remembers wrongly what is out of play finds it within a round, and goes by the world from then on.
#[test]
fn a_wrong_list_of_what_is_off_is_found_and_given_up() {
    big_stack(|| {
        let mut m = Machine::new();
        let all: Vec<ObjectId> = (0..12).map(|_| m.object(&[("Count", &[0])])).collect();
        m.switch(all[3], false);
        m.frame(1);
        m.logic.spoil_away(all[3]);
        let mut f = 1;
        loop {
            f += 1;
            assert!(f < 8, "a round without a find");
            if m.stage(f).near_missed > 0 {
                break;
            }
        }
        let before = m.word("Count", all[3], 0);
        m.switch(all[5], false);
        for f in f + 1..f + 4 {
            assert_eq!(m.stage(f).near_missed, 0);
        }
        assert_eq!(m.word("Count", all[3], 0), before, "it is off again");
        assert!(m.word("Count", all[5], 0) < m.word("Count", all[0], 0));
    });
}

impl Machine {
    /// A lamp at level 0, with fields only the script itself changes, and a drawing.
    fn lamp(&mut self) -> ObjectId {
        let o = self.object(&[("Lamp", &[0, 7, 8, 0]), ("Seen", &[0])]);
        self.store.insert(o, Renderer::default()).unwrap();
        o
    }

    fn button(&mut self, target: ObjectId, kind: u32) -> ObjectId {
        let o = self.pointing("Button", target, [kind, 0]);
        self.store.insert_raw(id("Pressed"), o, &[0; 12]).unwrap();
        o
    }

    fn made(&mut self, o: ObjectId, maker: MemberKey, guest: bool) {
        let mut n = self.store.node(o);
        n.creator = maker;
        self.store.set_node_record(o, &n);
        if guest {
            pe_world::components::register_made(&mut self.store);
            let made = pe_world::components::Made { cube: [0; 3], thing: 1, _pad: [0; 7] };
            self.store.insert(o, made).unwrap();
        }
    }

    fn shown(&self, o: ObjectId) -> bool {
        self.store.get::<Renderer>(o).unwrap().active == 1
    }
}

const OK: u32 = 100;

/// A button changes a lamp by its id (logic.md 3.3b): one that is off or in a folder too (user, 2026-12-24: "if its on the
/// button, it opens"). Whoever reads the field runs afterwards, though that system stands first. Red: a write only to rows of
/// the script's own object.
#[test]
fn a_script_sets_the_fields_it_names_on_another_object() {
    big_stack(|| {
        let mut m = Machine::new();
        let lamps: [ObjectId; 5] = std::array::from_fn(|_| m.lamp());
        let [on, off, under, inside, unmarked] = lamps;
        let (lid, crate_) = (m.object(&[]), m.object(&[]));
        m.hang(under, lid);
        m.hang(inside, crate_);
        m.store.insert(crate_, Folder::default()).unwrap();
        [off, lid].into_iter().for_each(|o| m.switch(o, false));
        m.list(unmarked, &[TAG]);
        let buttons = lamps.map(|l| m.button(l, 1));
        let r = m.frame(1);
        assert_eq!(buttons.map(|b| m.word("Pressed", b, 0)), [OK; 5]);
        assert_eq!(lamps.map(|l| m.word("Lamp", l, 0)), [1; 5]);
        assert_eq!(lamps.map(|l| m.word("Seen", l, 0)), [1, 0, 0, 0, 0], "in the same step, where the reader runs");
        assert!(lamps.iter().all(|l| r.written.contains(&(id("Lamp"), *l)) && r.touches[0].touched.contains(l)));
        assert!(r.touches[0].reads_other);
        // Its object off, a button does nothing.
        m.switch(buttons[0], false);
        m.frame(2);
        assert_eq!(m.word("Lamp", on, 0), 1);
    });
}

/// Only the fields named with `mut` are set, and a script sees the others only if it names them. What an object lacks, or that
/// it isn't this script's to change, is an answer and no fault: a player may point a button at anything.
#[test]
fn a_set_takes_the_named_fields_and_says_why_it_did_nothing() {
    big_stack(|| {
        let mut m = Machine::new();
        let lamp = m.lamp();
        let [bare, foreign, gone] = std::array::from_fn(|_| m.lamp());
        m.store.remove_raw(id("Lamp"), bare).unwrap();
        m.store.remove_raw(TAG, foreign).unwrap();
        m.store.destroy(gone).unwrap();
        let buttons = [lamp, bare, foreign, gone, ObjectId::NONE].map(|t| m.button(t, 2));
        m.frame(1);
        assert_eq!(buttons.map(|b| m.word("Pressed", b, 0)), [OK, 2, 3, 1, 1]);
        assert_eq!([0, 1, 2].map(|k| m.word("Lamp", lamp, k)), [1, 7, 8], "the level alone");
        assert_eq!([1, 2].map(|k| m.word("Pressed", buttons[0], k)), [7, 0], "the glow is named, the secret isn't");
        assert_eq!(m.word("Lamp", foreign, 0), 0);
    });
}

/// Two buttons of one system that turn a lamp on or off turn it once: both see it as the call found it. A second system sees
/// what the first one did, and turns it back. That a third button fails changes nothing for the others.
#[test]
fn of_two_that_set_a_field_the_later_one_counts() {
    big_stack(|| {
        for (kinds, again, shown) in [(&[3, 3][..], false, false), (&[3, 3, 4], false, false), (&[3], true, true)] {
            let mut m = Machine::new();
            let lamp = m.lamp();
            let buttons: Vec<_> = kinds.iter().map(|&k| m.button(lamp, k)).collect();
            if again {
                m.pointing("Again", lamp, [0, 0]);
            }
            let r = m.stage(1);
            assert_eq!(m.shown(lamp), shown, "{kinds:?}");
            let failed: Vec<_> = r.stops.iter().map(|s| s.object).collect();
            assert_eq!(failed, if kinds.contains(&4) { vec![buttons[2]] } else { vec![] });
        }
    });
}

/// What is set passes the checks of a bound write: a held object keeps its place, and a value the world doesn't take stops
/// the script on that button alone.
#[test]
fn a_set_is_checked_as_a_write_is() {
    big_stack(|| {
        let mut m = Machine::new();
        let [free, held, hot] = std::array::from_fn(|_| m.lamp());
        let at = |m: &Machine, o| m.store.world_transform(o).unwrap().pos;
        let before = [free, held].map(|o| at(&m, o));
        m.held = vec![held];
        [free, held].into_iter().for_each(|o| _ = m.button(o, 5));
        let r = m.frame(1);
        assert_eq!([(at(&m, free) - before[0]).0, (at(&m, held) - before[1]).0], [[1.0, 0.0, 0.0], [0.0; 3]]);
        assert_eq!(r.refused, [(held, run::Refused::Guarded(held))]);
        let bad = m.button(hot, 6);
        let r = m.stage(2);
        assert!(matches!(&r.stops[..], [s] if s.object == bad && matches!(s.fault, Fault::InvalidRow { .. })), "{r:?}");
        assert_eq!(m.word("Lamp", hot, 3), 0);
    });
}

/// World-model.md 7.8a: on an object a guest made, a script sets only what that guest made. So a guest's copy of an admin's
/// switch does nothing to the admin's lamp, and works on their own. Red: the tag alone gives the right.
#[test]
fn on_a_guests_object_a_script_sets_only_what_the_guest_made() {
    big_stack(|| {
        let (admin, guest, other) = (MemberKey([3; 32]), MemberKey([7; 32]), MemberKey([8; 32]));
        let mut m = Machine::new();
        let lamps = [(admin, false), (guest, true), (other, true)].map(|(maker, is_guest)| {
            let l = m.lamp();
            m.made(l, maker, is_guest);
            l
        });
        let mut f = 0;
        let mut press = |maker, is_guest| {
            lamps.map(|l| {
                f += 1;
                let b = m.button(l, 1);
                m.made(b, maker, is_guest);
                m.frame(f);
                let was = m.word("Pressed", b, 0);
                m.store.destroy(b).unwrap();
                was
            })
        };
        assert_eq!(press(guest, true), [4, OK, 4]);
        assert_eq!(press(admin, false), [OK; 3]);
    });
}

/// What objects that are out of play cost a step, against a world without them, beside ten that count. Each carries all this
/// script has: six systems of which one searches, and two links. It prints; run it alone, in release:
/// `cargo test -p pe-logic --release --test switch -- --ignored --nocapture cost`.
#[test]
#[ignore = "a measurement, not a check"]
fn cost_of_what_is_out_of_play() {
    big_stack(|| {
        for n in [0usize, 1_000, 4_000] {
            // How `n` objects under one lie there, and what happens in each step.
            for (what, folder, all, makes, flips) in [
                ("off", false, true, false, false),
                ("templates without a script", true, false, false, false),
                ("templates with it", true, true, false, false),
                ("off, and one object made a step", false, true, true, false),
                ("switched off and on in turn", false, true, false, true),
            ] {
                let mut m = Machine::new();
                m.touches = false;
                (0..10).for_each(|_| _ = m.object(&[("Count", &[0])]));
                let top = m.object(&[]);
                for _ in 0..n {
                    let o = if all {
                        let o = m.pointing("Look", top, [0, 0]);
                        for name in ["Count", "Bell", "Rung", "Paint", "Blink", "Hide", "Follow", "Order"] {
                            let row = vec![0u8; m.store.registry().get(id(name)).unwrap().size()];
                            m.store.insert_raw(id(name), o, &row).unwrap();
                        }
                        o
                    } else {
                        let o = m.object(&[]);
                        m.store.remove_raw(TAG, o).unwrap();
                        o
                    };
                    m.store.insert(o, Renderer::default()).unwrap();
                    m.hang(o, top);
                }
                if folder {
                    m.store.insert(top, Folder::default()).unwrap();
                } else {
                    m.switch(top, false);
                }
                (1..=30).for_each(|f| _ = m.stage(f));
                let mut us = Vec::new();
                let (mut work, mut stopped) = (0, 0);
                for f in 31..=270 {
                    if makes {
                        m.object(&[]);
                    }
                    if flips {
                        m.switch(top, f % 2 == 1);
                    }
                    let before = m.store.clone();
                    let t = std::time::Instant::now();
                    let r = m.stage(f);
                    us.push(t.elapsed().as_secs_f64() * 1e6);
                    drop(before);
                    work += r.work;
                    stopped += r.failures().len();
                }
                us.sort_by(f64::total_cmp);
                let (median, p95) = (us[us.len() / 2], us[us.len() * 95 / 100]);
                println!(
                    "{n} {what}: median {median:.0} us, p95 {p95:.0} us, {} work a step, {stopped} stops",
                    work / 240
                );
            }
        }
    });
}
