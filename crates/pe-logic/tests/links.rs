//! Pure links (logic.md 3.7), with `tests/scripts/link`: a driven field holds its link's function of the inputs, a
//! link runs only where an input or an output changed, and every machine runs the same ones, whatever it has seen.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use pe_core::{Frame, Hash, LineId, MemberKey, ObjectId};
use pe_logic::feed::{Mode, PerField, PerPlayer, Published, Selector};
use pe_logic::manifest;
use pe_logic::run::{self, EngineComponent, FaultReport, Loaded, Logic, RunSettings, StageCtx, StageReport};
use pe_logic::runtime::{self, Fault, Script, Settings};
use pe_sdk::layout::Stage;
use pe_sim::{ComponentDesc, ComponentId, SimStore};

const KEY: Hash = Hash([7; 32]);
const TAG: ComponentId = ComponentId(ComponentId::FIRST_USER + 1);
const NAMES: [&str; 20] = [
    "Switch",
    "Dial",
    "Lamp",
    "Echo",
    "Turn",
    "Peek",
    "Keep",
    "Trip",
    "Wide",
    "Snoop",
    "Size",
    "Stands",
    "Sneak",
    "Empty",
    "Bar",
    "Health",
    "Chase",
    "Lean",
    "pe.marks",
    "pe.stopped",
];
const ENGINE: &[EngineComponent<'static>] =
    &[EngineComponent { name: "pe.Transform", id: ComponentId::TRANSFORM, scripts_may_write: true, tag: None }];

fn id(name: &str) -> ComponentId {
    let k = NAMES.iter().position(|n| *n == name).unwrap();
    ComponentId(ComponentId::FIRST_USER + 2 + k as u128)
}

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let s = Settings::default();
    std::thread::Builder::new().stack_size(s.thread_stack()).spawn(f).unwrap().join().unwrap();
}

fn wasm() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("scripts").join("link");
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
        pe_logic::build::build(
            &pe_logic::build::Toolchain::current().unwrap(),
            &dir,
            &pe_logic::build::engine_sdk(),
            &target,
        )
        .unwrap_or_else(|e| panic!("{e}"))
    })
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn floats(w: &[f32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// One machine: its store and its runner.
struct Machine {
    store: SimStore,
    logic: Logic,
    /// The world's per-player values, if any (7.4).
    published: Option<Arc<dyn PerPlayer>>,
    /// The world's check refuses a `Transform` larger than this.
    largest: f32,
    /// The scripts the world's state marks faulted.
    faulted: BTreeSet<Hash>,
    /// Whether the stages report what each script touched and read.
    touches: bool,
    /// What the world says of what isn't here.
    acts: Option<pe_world::acts::StageActs>,
}

/// The first field of this component is decoupled, and one member published this for it.
struct First(&'static str, Vec<u8>);

impl PerPlayer for First {
    fn any(&self, c: ComponentId) -> bool {
        c == id(self.0)
    }
    fn fields(&self, _: ObjectId, c: ComponentId, _: u16) -> Vec<PerField> {
        let first = PerField { field: 0, mode: Mode::Decoupled, selector: Selector::Latest };
        if self.any(c) { vec![first] } else { Vec::new() }
    }
    fn feed(&self, _: ObjectId, _: ComponentId, _: u16) -> Vec<Published<'_>> {
        vec![Published { member: MemberKey([1; 32]), value: &self.1, frame: 0, order: 0 }]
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

/// The script bound afresh, with nothing cached: a joiner's runner.
fn fresh(store: &SimStore) -> Logic {
    running(store, wasm())
}

fn running(store: &SimStore, wasm: &[u8]) -> Logic {
    limited(store, wasm, RunSettings::default())
}

fn limited(store: &SimStore, wasm: &[u8], settings: RunSettings) -> Logic {
    let s = Settings::default();
    let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm).unwrap();
    let m = run::read_manifest(&script).unwrap();
    let ids = NAMES.map(id);
    let mut logic = Logic::new(settings);
    logic.insert(Loaded::bind(KEY, script, m, &ids, TAG, ENGINE, store.registry()).unwrap_or_else(|e| panic!("{e}")));
    logic
}

impl Machine {
    fn new() -> Machine {
        let s = Settings::default();
        let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm()).unwrap();
        let m = run::read_manifest(&script).unwrap();
        let mut registry = pe_world::components::engine_registry();
        registry.register(ComponentDesc::new(TAG, "pe.tag", Vec::new()).unwrap()).unwrap();
        for c in m.components.iter().filter(|c| manifest::is_own(&c.name)) {
            registry.register(run::component_desc(c, id(&c.name)).unwrap()).unwrap();
        }
        let store = SimStore::new(Arc::new(registry), 0x5eed);
        let logic = fresh(&store);
        Machine {
            store,
            logic,
            published: None,
            largest: f32::INFINITY,
            faulted: BTreeSet::new(),
            touches: true,
            acts: None,
        }
    }

    /// The same world on a machine that has run nothing yet.
    fn joiner(&self) -> Machine {
        Machine {
            store: self.store.clone(),
            logic: fresh(&self.store),
            published: self.published.clone(),
            largest: self.largest,
            faulted: self.faulted.clone(),
            touches: self.touches,
            acts: self.acts.clone(),
        }
    }

    fn object(&mut self, n: u128, rows: &[(&str, Vec<u8>)]) -> ObjectId {
        let o = ObjectId::from_u128(n);
        self.store.create(o).unwrap();
        self.store.insert_raw(TAG, o, &[]).unwrap();
        for (name, row) in rows {
            self.store.insert_raw(id(name), o, row).unwrap();
        }
        o
    }

    /// A lamp: switched on, its dial at `level`, its glow and echo still 0.
    fn lamp(&mut self, n: u128, level: f32) -> ObjectId {
        let rows = [
            ("Switch", words(&[1])),
            ("Dial", floats(&[level, 9.0])),
            ("Lamp", words(&[0, 42])),
            ("Echo", floats(&[0.0])),
        ];
        self.object(n, &rows)
    }

    fn set(&mut self, name: &str, o: ObjectId, row: &[u8]) {
        self.store.insert_raw(id(name), o, row).unwrap();
    }

    /// One frame, both stages: how many calls ran, and the faults.
    fn frame(&mut self, f: u64) -> (u32, Vec<FaultReport>) {
        let r = self.reports(f);
        assert!(r.iter().all(|r| r.looks_missed == 0), "frame {f}: a link's look had left an object out");
        (r.iter().map(|r| r.calls).sum(), r.into_iter().flat_map(|r| r.failures()).collect())
    }

    fn reports(&mut self, f: u64) -> [StageReport; 2] {
        self.held(f, &[])
    }

    /// One frame while someone holds the objects in `held`.
    fn held(&mut self, f: u64, held: &[ObjectId]) -> [StageReport; 2] {
        self.store.set_frame(Frame(f));
        let none = self.faulted.clone();
        let held = held.to_vec();
        let guard: run::Guard = Arc::new(move |o| held.contains(&o));
        let largest = self.largest;
        let accept: run::Validate = Arc::new(move |_, _, row| {
            let at = std::mem::offset_of!(pe_sim::Transform, scale);
            let scale = f32::from_le_bytes(row[at..at + 4].try_into().unwrap());
            if scale > largest { Err("scale: too large".to_string()) } else { Ok(()) }
        });
        [Stage::PrePhysics, Stage::PostPhysics].map(|stage| {
            let mut ctx = StageCtx::new(LineId::origin(), 60, stage, &none);
            ctx.guard = Some(Arc::clone(&guard));
            ctx.validate = Some(Arc::clone(&accept));
            ctx.per_player = self.published.clone();
            ctx.touches = self.touches;
            ctx.acts = self.acts.as_ref();
            self.logic.run_stage(&mut self.store, &mut ctx)
        })
    }

    fn word(&self, name: &str, o: ObjectId, k: usize) -> u32 {
        u32::from_le_bytes(self.store.get_raw(id(name), o).unwrap()[4 * k..4 * k + 4].try_into().unwrap())
    }

    fn float(&self, name: &str, o: ObjectId) -> f32 {
        f32::from_bits(self.word(name, o, 0))
    }

    fn hash(&self) -> u64 {
        self.store.checked_state_hash().unwrap()
    }

    /// The state without the links' marks.
    fn rows(&self) -> u64 {
        let mut s = self.store.clone();
        for o in s.rows(id("pe.marks")).map(|r| r.0).collect::<Vec<_>>() {
            s.remove_raw(id("pe.marks"), o).unwrap();
        }
        s.checked_state_hash().unwrap()
    }
}

#[test]
fn a_driven_field_follows_its_inputs_in_the_same_step_and_a_link_runs_only_when_one_changed() {
    big_stack(|| {
        let mut m = Machine::new();
        let (a, b) = (m.lamp(1, 0.5), m.lamp(2, 3.0));
        let (calls, faults) = m.frame(0);
        assert_eq!((calls, faults), (4, vec![]), "two links on two objects");
        // `echo` reads what `glow` drives, so it runs after it: both follow in one step.
        assert_eq!((m.float("Lamp", a), m.float("Echo", a)), (0.5, 1.0));
        assert_eq!((m.float("Lamp", b), m.float("Echo", b)), (3.0, 6.0));
        assert_eq!(m.word("Lamp", a, 1), 42, "a field the link doesn't write keeps its value");
        for f in 1..4 {
            assert_eq!(m.frame(f), (0, vec![]), "nothing changed, so nothing runs (frame {f})");
        }
        // Only the changed object's links run.
        m.set("Dial", a, &floats(&[0.75, 9.0]));
        assert_eq!(m.frame(4), (2, vec![]));
        assert_eq!((m.float("Lamp", a), m.float("Echo", a)), (0.75, 1.5));
        // A change to a field no link reads runs nothing.
        m.set("Dial", a, &floats(&[0.75, 1.0]));
        assert_eq!(m.frame(5), (0, vec![]));
        // Off: the glow changes, and through it the echo.
        m.set("Switch", b, &words(&[0]));
        assert_eq!(m.frame(6), (2, vec![]));
        assert_eq!((m.float("Lamp", b), m.float("Echo", b)), (0.0, 0.0));
    });
}

/// A step system's write to an input counts as a change: a link follows it in the same step. (An edit's row version
/// would not move here.)
#[test]
fn a_link_follows_a_scripts_write_in_the_same_step() {
    big_stack(|| {
        let mut m = Machine::new();
        let a = m.lamp(1, 0.0);
        m.set("Turn", a, &floats(&[0.25]));
        for f in 0..4 {
            assert_eq!(m.frame(f).1, vec![]);
            let level = 0.25 * (f + 1) as f32;
            assert_eq!((m.float("Dial", a), m.float("Lamp", a), m.float("Echo", a)), (level, level, 2.0 * level));
        }
    });
}

#[test]
fn an_outside_write_to_a_driven_field_is_put_back_in_the_same_step() {
    big_stack(|| {
        let mut m = Machine::new();
        let a = m.lamp(1, 0.5);
        m.frame(0);
        let mut quiet = m.joiner();
        let mut lamp = floats(&[8.0]);
        lamp.extend(words(&[42]));
        m.set("Lamp", a, &lamp);
        let (calls, faults) = m.frame(1);
        assert_eq!((calls, faults), (1, vec![]), "`echo` never saw it");
        assert_eq!((m.float("Lamp", a), m.float("Echo", a)), (0.5, 1.0));
        quiet.frame(1);
        assert_eq!(m.rows(), quiet.rows(), "as if nobody had written it");
    });
}

/// A machine that has run every frame and one that joins at each frame hold the same state after it, through edits,
/// outside writes and a rollback.
#[test]
fn a_warm_machine_and_a_joiner_hold_the_same_state_every_frame() {
    big_stack(|| {
        let mut m = Machine::new();
        let lamps: Vec<_> = (1..=20).map(|n| m.lamp(n, n as f32)).collect();
        m.set("Turn", lamps[3], &floats(&[0.125]));
        let step = |m: &mut Machine, f: u64| {
            let o = lamps[(f * 7 % 20) as usize];
            match f % 4 {
                0 => m.set("Dial", o, &floats(&[f as f32, 0.0])),
                1 => m.set("Lamp", o, &floats(&[-1.0, 0.0])),
                2 => m.set("Switch", o, &words(&[(f / 4 % 2) as u32])),
                _ => m.set("Echo", o, &floats(&[77.0])),
            }
            let mut j = m.joiner();
            let ((warm, a), (cold, b)) = (m.frame(f), j.frame(f));
            assert_eq!(a, b);
            assert_eq!(warm, cold, "frame {f}: a joiner runs what the others run");
            assert_eq!(m.hash(), j.hash(), "frame {f}");
            m.hash()
        };
        step(&mut m, 0);
        let mut at = Vec::new();
        for f in 1..=12 {
            at.push((m.store.clone(), step(&mut m, f)));
        }
        // Back to before frame 5, with the caches of frame 12, and on again: the same states.
        m.store = at[4].0.clone();
        for f in 5..=12 {
            assert_eq!(step(&mut m, f), at[f as usize - 1].1, "frame {f} after the rollback");
        }
    });
}

/// A link stops on the objects it breaks on, the same on every machine, and runs on the others in the same pass.
#[test]
fn a_fault_is_the_same_on_a_warm_machine_and_a_joiner() {
    big_stack(|| {
        let mut m = Machine::new();
        let trips: Vec<_> = (1..=9).map(|n| m.object(n, &[("Trip", words(&[n as u32, 0]))])).collect();
        assert_eq!(m.frame(0), (9, vec![]));
        m.set("Trip", trips[6], &words(&[13, 0]));
        m.set("Trip", trips[8], &words(&[13, 0]));
        m.set("Trip", trips[2], &words(&[50, 0]));
        let mut j = m.joiner();
        let ((warm, a), (cold, b)) = (m.frame(1), j.frame(1));
        assert_eq!((warm, cold), (3, 3));
        assert_eq!((a.len(), &a[0].fault, a[0].system.as_str()), (2, &Fault::Unreachable, "trips"));
        assert_eq!(a, b);
        assert_eq!(m.hash(), j.hash());
        assert_ne!(m.word("Trip", trips[2], 1), 0, "the good one ran");
        // It is stopped on the two, whatever they hold now, and runs on the others.
        for m in [&mut m, &mut j] {
            m.set("Trip", trips[6], &words(&[1, 0]));
            m.set("Trip", trips[2], &words(&[51, 0]));
            assert_eq!(m.frame(2), (1, vec![]));
            assert_eq!(m.word("Trip", trips[6], 1), 0);
        }
        assert_eq!(m.hash(), j.hash());
    });
}

/// A row the world or its field rules refuse is the same fault on every machine.
#[test]
fn a_refused_row_is_the_same_fault_on_a_warm_machine_and_a_joiner() {
    big_stack(|| {
        let mut m = Machine::new();
        let o = m.object(1, &[("Size", floats(&[3.0]))]);
        m.store.insert(o, pe_sim::Transform::default()).unwrap();
        assert_eq!(m.frame(0).1, vec![]);
        assert_eq!(m.store.get::<pe_sim::Transform>(o).unwrap().scale, [3.0; 3]);
        // The world's rule tightens, and someone sets the scale back.
        m.largest = 2.0;
        m.store.insert(o, pe_sim::Transform::default()).unwrap();
        let refused = Fault::InvalidRow { component: "Transform".into(), field: "scale: too large".into() };
        let mut j = m.joiner();
        let ((warm, a), (cold, b)) = (m.frame(1), j.frame(1));
        assert_eq!((warm, cold), (1, 1));
        assert_eq!((a.len(), &a[0].fault, a[0].system.as_str()), (1, &refused, "sizes"));
        assert_eq!((a, m.hash()), (b, j.hash()));
        // Stopped there from now on, on one that has just met the world too.
        for m in [&mut m, &mut j] {
            let mut late = m.joiner();
            assert_eq!((m.frame(2), late.frame(2)), ((0, vec![]), (0, vec![])));
        }
        for m in [&mut m, &mut j] {
            m.largest = f32::INFINITY;
            assert_eq!(m.frame(3).1, vec![]);
        }
        assert_eq!(m.hash(), j.hash());

        // `glow` gives a legal value, and `echo` doubles it past the largest `f32`.
        let mut m = Machine::new();
        let (a, _) = (m.lamp(1, 1.0), m.lamp(2, 1.0));
        m.frame(0);
        m.set("Dial", a, &floats(&[f32::MAX, 0.0]));
        let mut j = m.joiner();
        let infinite = Fault::InvalidRow { component: "Echo".into(), field: "of".into() };
        for f in 1..3 {
            let (warm, cold) = (m.frame(f).1, j.frame(f).1);
            // Once: from then on `echo` is stopped on that lamp.
            let want = if f == 1 { vec![&infinite] } else { vec![] };
            assert_eq!(warm.iter().map(|r| &r.fault).collect::<Vec<_>>(), want, "frame {f}");
            assert_eq!((warm, m.hash()), (cold, j.hash()), "frame {f}");
        }
    });
}

/// A held object's pose is the holder's, so the link's write is dropped, as a system's is. When the hold ends no row
/// has changed, but the pose still isn't the link's value: a machine that saw the refusal writes it, as a joiner does.
#[test]
fn a_link_writes_a_held_objects_pose_once_the_hold_ends() {
    big_stack(|| {
        let mut m = Machine::new();
        let o = m.object(1, &[("Size", floats(&[2.0]))]);
        m.store.insert(o, pe_sim::Transform::default()).unwrap();
        let scale = |m: &Machine| m.store.get::<pe_sim::Transform>(o).unwrap().scale;
        m.held(0, &[]);
        assert_eq!(scale(&m), [2.0; 3]);
        m.set("Size", o, &floats(&[3.0]));
        for f in 1..4 {
            let r = m.held(f, &[o]);
            assert!(r.iter().all(|r| r.failures().is_empty()) && scale(&m) == [2.0; 3], "frame {f}");
        }
        let mut j = m.joiner();
        m.held(4, &[]);
        j.held(4, &[]);
        assert_eq!(scale(&m), [3.0; 3]);
        assert_eq!(m.hash(), j.hash());
    });
}

/// A new version of the script reaches objects at rest, though nothing they hold has changed. Red: a mark that doesn't
/// say of which module it is.
#[test]
fn a_links_new_formula_runs_on_objects_at_rest() {
    big_stack(|| {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("link-v2");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        for file in ["Cargo.toml", "Cargo.lock", "src/lib.rs"] {
            let text = std::fs::read_to_string(here.join("tests/scripts/link").join(file)).unwrap();
            let sdk = here.parent().unwrap().join("pe-sdk").to_str().unwrap().replace('\\', "/");
            let text = text.replace("../../../../pe-sdk", &sdk).replace("me.l.glow * 2.0", "me.l.glow * 3.0");
            std::fs::write(dir.join(file), text).unwrap();
        }
        // A target of its own: both crates are called `link`.
        let (tools, target) = (pe_logic::build::Toolchain::current().unwrap(), dir.join("target"));
        let second = pe_logic::build::build(&tools, &dir, &pe_logic::build::engine_sdk(), &target)
            .unwrap_or_else(|e| panic!("{e}"));

        let mut m = Machine::new();
        let a = m.lamp(1, 0.5);
        m.frame(0);
        assert_eq!((m.frame(1), m.float("Echo", a)), ((0, vec![]), 1.0));
        m.logic = running(&m.store, &second);
        assert_eq!((m.frame(2), m.float("Echo", a)), ((2, vec![]), 1.5), "each link once, for the new version");
        assert_eq!(m.frame(3), (0, vec![]));
    });
}

/// A component whose first field names an object: `Bar` or `Chase`.
fn naming(target: ObjectId, value: u32) -> Vec<u8> {
    let v = target.to_u128();
    let mut b = ((v >> 64) as u64).to_le_bytes().to_vec();
    b.extend((v as u64).to_le_bytes());
    b.extend(words(&[value, 0]));
    b
}

#[test]
fn a_link_follows_the_object_a_field_names() {
    big_stack(|| {
        let mut m = Machine::new();
        let (a, b) = (m.object(1, &[("Health", floats(&[7.0, 9.0]))]), m.object(2, &[("Health", floats(&[3.0, 0.0]))]));
        let bar = m.object(3, &[("Bar", naming(a, 0))]);
        let shows = |m: &Machine| f32::from_bits(m.word("Bar", bar, 4));
        let step = |m: &mut Machine, f: u64| {
            let mut j = m.joiner();
            let (calls, faults) = m.frame(f);
            assert_eq!((faults, j.frame(f).1), (vec![], vec![]));
            assert_eq!(m.hash(), j.hash(), "frame {f}");
            calls
        };
        step(&mut m, 0);
        assert_eq!(shows(&m), 7.0, "`max` isn't listed, so it reads as 0");
        assert_eq!(step(&mut m, 1), 0);
        // The other object's health changes, and the bar follows in the same step. Its other field runs nothing.
        m.set("Health", a, &floats(&[5.0, 9.0]));
        assert_eq!((step(&mut m, 2), shows(&m)), (1, 5.0));
        m.set("Health", a, &floats(&[5.0, 1.0]));
        assert_eq!((step(&mut m, 3), shows(&m)), (0, 5.0));
        // Pointed at another object.
        m.set("Bar", bar, &naming(b, 0));
        assert_eq!((step(&mut m, 4), shows(&m)), (1, 3.0));
        // The component goes, then the object, then the reference: each is `None`, and the first alone is a change.
        m.store.remove_raw(id("Health"), b).unwrap();
        assert_eq!((step(&mut m, 5), shows(&m)), (1, -1.0));
        m.store.destroy(b).unwrap();
        assert_eq!((step(&mut m, 6), shows(&m)), (0, -1.0));
        m.set("Bar", bar, &naming(ObjectId::from_u128(0), 0));
        assert_eq!((step(&mut m, 7), shows(&m)), (1, -1.0));
    });
}

/// A link through a reference to what isn't here keeps what it showed, in every step until that has come. Red if it shows "none",
/// or if it rests and doesn't look again.
#[test]
fn a_link_to_what_isnt_here_waits() {
    big_stack(|| {
        let mut m = Machine::new();
        let a = m.object(1, &[("Health", floats(&[7.0, 9.0]))]);
        let bar = m.object(3, &[("Bar", naming(a, 0))]);
        let shows = |m: &Machine| f32::from_bits(m.word("Bar", bar, 4));
        assert_eq!((m.frame(0).1, shows(&m)), (vec![], 7.0));
        let mut w = pe_world::World::new(1, pe_world::BlobStore::default());
        w.set_here(pe_world::here::Here::only_from(-4));
        let part = pe_world::stage_part::StagePart::of(&w);
        m.acts = Some(pe_world::acts::StageActs { part, ..Default::default() });
        m.set("Bar", bar, &naming(ObjectId::from_u128(99), 7.0f32.to_bits()));
        for f in 1..4 {
            let r = m.reports(f);
            assert!(r.iter().all(|r| r.failures().is_empty() && r.looks_missed == 0));
            assert!(r.iter().any(|r| r.open == BTreeSet::from([bar])), "step {f}");
            assert_eq!(shows(&m), 7.0);
        }
        m.object(99, &[("Health", floats(&[2.0, 0.0]))]);
        let r = m.reports(4);
        assert!(r.iter().all(|r| r.open.is_empty()));
        assert_eq!(shows(&m), 2.0);
    });
}

/// What was signed as not found shows as "none", also on a machine that has it, from the step on in which that is signed. When it's
/// taken back the link follows the thing again, though no row of the world has changed. Red if only those run that a row changed for.
#[test]
fn a_link_shows_nothing_of_what_nobody_has() {
    big_stack(|| {
        let mut m = Machine::new();
        let a = m.object(1, &[("Health", floats(&[7.0, 9.0]))]);
        let bar = m.object(3, &[("Bar", naming(a, 0))]);
        let shows = |m: &Machine| f32::from_bits(m.word("Bar", bar, 4));
        let mut w = pe_world::World::new(1, pe_world::BlobStore::default());
        w.mark_not_found(bar, a, Frame(2));
        let part = pe_world::stage_part::StagePart::of(&w);
        let sought = Some(pe_world::acts::StageActs { part, ..Default::default() });
        for (f, acts, want) in
            [(0, None, 7.0), (1, None, 7.0), (2, sought.clone(), -1.0), (3, sought, -1.0), (4, None, 7.0)]
        {
            m.acts = acts;
            let mut j = m.joiner();
            assert_eq!((m.frame(f).1, j.frame(f).1), (vec![], vec![]));
            assert_eq!((shows(&m), m.hash()), (want, j.hash()), "frame {f}");
        }
    });
}

/// Links that follow objects in the next cell run in turns with those that don't, and a machine that has only their own cell gives them the
/// same turns: it is told when each of the first ran and what that cost (4.5). Red if what they cost isn't counted there, or if it is sure
/// of the rest before it knows.
#[test]
#[ignore = "the script budget goes (user, 2026-12-25), and this test with it"]
fn links_take_their_turns_alike_wherever_they_can_run() {
    big_stack(|| {
        const NEAR: u128 = 6;
        let mut whole = Machine::new();
        let targets: Vec<ObjectId> =
            (0..NEAR).chain(50..50 + NEAR).map(|n| whole.object(1 + n, &[("Health", floats(&[1.0, 0.0]))])).collect();
        let (near, far) = targets.split_at(NEAR as usize);
        let bars: Vec<ObjectId> = (0..2 * NEAR as usize)
            .map(|n| whole.object(100 + n as u128, &[("Bar", naming(if n % 2 == 0 { near } else { far }[n / 2], 0))]))
            .collect();
        let of: BTreeMap<ObjectId, i128> =
            near.iter().chain(&bars).map(|&o| (o, 0)).chain(far.iter().map(|&o| (o, 1))).collect();
        let of = Arc::new(of);
        let mut w = pe_world::World::new(1, pe_world::BlobStore::default());
        w.set_here(pe_world::here::Here::only_from(-4));
        let part =
            Some(pe_world::acts::StageActs { part: pe_world::stage_part::StagePart::of(&w), ..Default::default() });

        let step = |m: &mut Machine, f: u64, away: &run::afar::Afar, spoken: bool| {
            m.store.set_frame(Frame(f));
            let (none, speaks) = (BTreeSet::new(), |_: ObjectId| spoken);
            let mut ctx = StageCtx::new(LineId::origin(), 60, Stage::PrePhysics, &none);
            ctx.validate = Some(Arc::new(|_, _, _| Ok(())));
            ctx.acts = m.acts.as_ref();
            ctx.spoken_for = Some(&speaks);
            (ctx.afar, ctx.note_runs) = (Some(away), true);
            let of = Arc::clone(&of);
            let cell = move |o: ObjectId| of.get(&o).map(|&x| pe_core::coords::CellKey { level: 0, c: [x, 0, 0] });
            ctx.cells = Some(Arc::new(cell) as run::CellOf);
            m.logic.run_stage(&mut m.store, &mut ctx)
        };
        // Whether both have the same bars in every step, and how often one of them waited for its turn.
        let run = |budget: u64, costs: bool| {
            let settings = RunSettings { fuel_per_step: budget, fuel_per_call: budget / 4, ..RunSettings::default() };
            let (mut all, mut some) = (whole.joiner(), whole.joiner());
            far.iter().for_each(|o| some.store.destroy(*o).unwrap());
            some.acts = part.clone();
            for m in [&mut all, &mut some] {
                m.logic = limited(&m.store, wasm(), settings);
            }
            let (mut same, mut waited) = (true, 0);
            for f in 0..12u64 {
                for (n, &o) in targets.iter().enumerate() {
                    let row = floats(&[(f * 100 + n as u64) as f32, 0.0]);
                    all.set("Health", o, &row);
                    if n < near.len() {
                        some.set("Health", o, &row);
                    }
                }
                let a = step(&mut all, f, &run::afar::Afar::new(), false);
                assert_eq!(a.failures(), []);
                waited += a.waiting;
                let mut away = run::afar::Afar::new();
                for (run, o) in &a.runs {
                    let mut o = o.clone();
                    if !costs {
                        o.cost = Default::default();
                    }
                    away.insert(*run, Some(o));
                }
                let s = step(&mut some, f, &away, true);
                assert_eq!((s.failures(), s.afar_refused), (vec![], 0));
                let rows = |m: &Machine, o| ["Bar", "pe.marks"].map(|c| m.store.get_raw(id(c), o).map(<[u8]>::to_vec));
                same &= bars.iter().all(|&o| rows(&all, o) == rows(&some, o));
            }
            (same, waited)
        };
        let (mut waited, mut unlike) = (0, 0);
        // One run takes some 40,000, for the memory of its script.
        for budget in (200_000..3_200_000).step_by(100_000) {
            let (same, waits) = run(budget, true);
            assert!(same, "a budget of {budget}, {waits} waits");
            waited += waits;
            unlike += usize::from(!run(budget, false).0);
        }
        // Where nobody says what the others cost, those that had a turn might have had to wait, if turns are short.
        let sure = |budget: u64| {
            let mut some = whole.joiner();
            far.iter().for_each(|o| some.store.destroy(*o).unwrap());
            some.acts = part.clone();
            let settings = RunSettings { fuel_per_step: budget, fuel_per_call: budget / 4, ..RunSettings::default() };
            some.logic = limited(&some.store, wasm(), settings);
            let r = step(&mut some, 0, &run::afar::Afar::new(), false);
            bars.iter().filter(|o| !r.open.contains(o)).count()
        };
        assert_eq!(sure(60_000_000), NEAR as usize);
        assert!(sure(400_000) < NEAR as usize);
        println!("{waited} waits, {unlike} of 30 unlike without the cost");
        assert!(waited > 0 && unlike > 0, "{waited}, {unlike}");
    });
}

/// Re-solve step 4 must know every object a link's result depends on, also when the link was skipped, and when what it
/// named is gone.
#[test]
fn the_objects_a_link_follows_are_reported_whether_or_not_it_runs() {
    big_stack(|| {
        let mut m = Machine::new();
        let a = m.object(1, &[("Health", floats(&[7.0, 0.0]))]);
        let bar = m.object(3, &[("Bar", naming(a, 0))]);
        for f in 0..3 {
            let r = m.reports(f);
            let t = r.iter().flat_map(|r| &r.touches).find(|t| t.touched.contains(&bar)).expect("the bar is bound");
            assert!(t.reads.contains(&a) && !t.reads_other, "frame {f}: {t:?}");
        }
        m.store.destroy(a).unwrap();
        for f in 3..5 {
            let r = m.reports(f);
            let t = r.iter().flat_map(|r| &r.touches).find(|t| t.touched.contains(&bar)).expect("the bar is bound");
            assert!(t.reads.contains(&a), "frame {f}: {t:?}");
        }
    });
}

/// A reference is read as the link's other inputs are: a published one leads to the object it names, for the link and
/// for the report alike. The world has no per-player references yet (@neon-reviewer's review).
#[test]
fn a_published_reference_is_the_one_followed() {
    big_stack(|| {
        let mut m = Machine::new();
        let [a, b] = [(1, 7.0), (2, 3.0)].map(|(n, hp)| m.object(n, &[("Health", floats(&[hp, 0.0]))]));
        let bar = m.object(3, &[("Bar", naming(a, 0))]);
        m.published = Some(Arc::new(First("Bar", naming(b, 0)[..16].to_vec())));
        for f in 0..2 {
            let reads: BTreeSet<_> =
                m.reports(f).iter().flat_map(|r| &r.touches).flat_map(|t| t.reads.clone()).collect();
            assert_eq!((f32::from_bits(m.word("Bar", bar, 4)), reads), (3.0, BTreeSet::from([b])), "frame {f}");
        }
    });
}

/// The same holds when the script is stopped: marked in the world's state, or by a fault half way through the pass,
/// which another history may not have (@engine-architect's review).
#[test]
fn the_objects_a_link_follows_are_reported_when_its_script_faults() {
    big_stack(|| {
        let read = |m: &mut Machine, f: u64| -> BTreeSet<ObjectId> {
            m.reports(f).iter().flat_map(|r| &r.touches).flat_map(|t| t.reads.iter().copied()).collect()
        };
        let mut m = Machine::new();
        let a = m.object(1, &[("Health", floats(&[7.0, 0.0]))]);
        m.object(3, &[("Bar", naming(a, 0))]);
        m.faulted.insert(KEY);
        assert_eq!(read(&mut m, 0), BTreeSet::from([a]));

        // The first of two is refused; the second leans on an object whose pose has a parent.
        let mut m = Machine::new();
        m.largest = 1.2;
        let [first, second, near, far, parent] = [1, 2, 3, 4, 5].map(|n| m.object(n, &[]));
        for o in [first, second, near, far, parent] {
            m.store.insert(o, pe_sim::Transform::default()).unwrap();
        }
        m.store.set_parent(far, Some(parent), None).unwrap();
        for (o, on) in [(first, near), (second, far)] {
            m.set("Lean", o, &naming(on, 0)[..16]);
        }
        assert_eq!(read(&mut m, 0), BTreeSet::from([near, far, parent]));
    });
}

/// A link that reads through a reference the field it drives reads it as it was before its pass, so a chain follows one
/// object a step, in whatever order their ids run, on a warm machine and a joiner alike.
#[test]
fn a_chain_through_one_links_own_field_moves_one_object_a_step() {
    big_stack(|| {
        for ids in [[1u128, 2, 3, 4], [4, 3, 2, 1], [2, 4, 1, 3]] {
            let mut m = Machine::new();
            let mut ahead = ObjectId::from_u128(0);
            let chain: Vec<_> = (ids.iter())
                .map(|&n| {
                    ahead = m.object(n, &[("Chase", naming(ahead, 0))]);
                    ahead
                })
                .collect();
            for f in 0..6u64 {
                let mut j = m.joiner();
                assert_eq!((m.frame(f).1, j.frame(f).1), (vec![], vec![]));
                assert_eq!(m.hash(), j.hash());
                let want: Vec<u32> = (0..4).map(|k| if k <= f { 100 } else { 0 }).collect();
                assert_eq!(chain.iter().map(|&o| m.word("Chase", o, 4)).collect::<Vec<_>>(), want, "{ids:?} frame {f}");
            }
            assert_eq!(m.frame(6).0, 0, "settled");
        }
    });
}

/// What the editor reads to refuse an edit: each link's outputs, and what an object carries for the link to run on it.
/// A row read through a reference is on another object, so it isn't among them.
#[test]
fn a_script_says_what_its_links_drive() {
    big_stack(|| {
        let m = Machine::new();
        let l = m.logic.scripts().next().unwrap();
        let of = |link: &str| {
            let d = l.drives().into_iter().find(|d| d.link == link)?;
            Some((d.needs, d.component, d.fields))
        };
        let scale = (vec![ComponentId::TRANSFORM, TAG, id("Size")], ComponentId::TRANSFORM, Some(vec![3]));
        assert_eq!(of("sizes"), Some(scale));
        assert_eq!(of("follows"), Some((vec![TAG, id("Bar")], id("Bar"), Some(vec![1]))));
        assert_eq!(of("echo"), Some((vec![TAG, id("Lamp"), id("Echo")], id("Echo"), None)), "a whole component");
        assert_eq!(of("turn"), None, "a step system drives nothing");
    });
}

/// A reference to the object itself, or to its child, by whose pose the link reads its own output: nothing can refuse
/// it when the script is bound, since any object may be named. The value takes one step each step, as a chain does, and
/// it is the same on a warm machine and a joiner.
#[test]
fn a_reference_that_leads_back_to_the_link_itself_moves_one_step_a_step() {
    big_stack(|| {
        for by_child in [false, true] {
            let mut m = Machine::new();
            let (o, child) = (ObjectId::from_u128(1), ObjectId::from_u128(2));
            let on = if by_child { child } else { o };
            m.object(1, &[("Lean", naming(on, 0)[..16].to_vec())]);
            m.object(2, &[]);
            for o in [o, child] {
                m.store.insert(o, pe_sim::Transform::default()).unwrap();
            }
            m.store.set_parent(child, Some(o), None).unwrap();
            let mut want = 1.0f32;
            for f in 0..8 {
                let mut j = m.joiner();
                assert_eq!((m.frame(f).1, j.frame(f).1), (vec![], vec![]));
                want = 1.0 + 0.5 * want;
                let scale = m.store.get::<pe_sim::Transform>(o).unwrap().scale;
                assert_eq!((scale, m.hash()), ([want; 3], j.hash()), "by its child: {by_child}, frame {f}");
            }
        }
    });
}

#[test]
fn a_link_sees_zero_in_a_field_it_doesnt_list_and_in_its_output() {
    big_stack(|| {
        let mut m = Machine::new();
        let o = m.object(1, &[("Peek", words(&[3, 5, 7]))]);
        assert_eq!(m.frame(0), (1, vec![]));
        assert_eq!([0, 1, 2].map(|k| m.word("Peek", o, k)), [3, 5, 3]);
    });
}

/// A static in the link's module is state no other machine has: the first run that leaves it changed faults, however
/// many objects there are.
#[test]
fn a_link_that_keeps_anything_between_runs_faults() {
    big_stack(|| {
        for objects in [1u128, 40] {
            let mut m = Machine::new();
            let first = m.object(1, &[("Keep", words(&[5, 0]))]);
            for n in 2..=objects {
                m.object(n, &[("Keep", words(&[5, 0]))]);
            }
            let (calls, faults) = m.frame(0);
            assert!(calls as usize == faults.len() && calls as u128 >= objects.min(8), "{objects} objects: {calls}");
            assert!(
                matches!(&faults[0].fault, Fault::Other(e) if e.contains("can't keep anything between runs")),
                "{:?}",
                faults[0].fault
            );
            assert_eq!(m.word("Keep", first, 1), 0, "nothing of the run is applied");
        }
    });
}

/// A link that opens the batch area as if it bound more could read what an earlier run left there, and which runs
/// came before differs between machines. It is handed only its own part, so the forged declaration doesn't fit
/// (@step4-scripts's review).
#[test]
fn a_link_cant_read_what_another_link_left_in_the_area() {
    big_stack(|| {
        let mut m = Machine::new();
        let mut wide = vec![7u32; 16];
        wide.push(0);
        m.object(1, &[("Wide", words(&wide)), ("Snoop", words(&[1, 0]))]);
        let (_, a) = m.frame(0);
        assert_eq!(a.len(), 1);
        assert_eq!((a[0].system.as_str(), &a[0].fault), ("snoops", &Fault::Status(pe_sdk::layout::status::BAD_BATCH)));
    });
}

/// A link that finds a way past its own part of the area, through a safe call the SDK offers, still can't keep a count
/// there: it faults.
#[test]
fn a_link_cant_keep_anything_past_its_own_part_of_the_area() {
    big_stack(|| {
        let mut m = Machine::new();
        // One object after another, since the link stops on each.
        for f in 0..2 {
            let o = m.object(f as u128 + 1, &[("Sneak", words(&[5 + f as u32, 0])), ("Empty", vec![])]);
            let faults = m.frame(f).1;
            assert_eq!(faults.iter().map(|f| f.system.as_str()).collect::<Vec<_>>(), ["sneaks"], "{faults:?}");
            assert_eq!(m.word("Sneak", o, 1), 0);
        }
    });
}

/// An object's pose moves with its parent, whose row the link doesn't bind: no pass over poses counts as settled.
#[test]
fn a_link_that_reads_a_pose_follows_the_parent() {
    big_stack(|| {
        let mut m = Machine::new();
        let (parent, child) = (m.object(1, &[]), m.object(2, &[("Stands", floats(&[0.0]))]));
        let sized = |s: f32| pe_sim::Transform { scale: [s; 3], ..Default::default() };
        m.store.insert(parent, sized(2.0)).unwrap();
        m.store.insert(child, sized(3.0)).unwrap();
        m.store.set_parent(child, Some(parent), None).unwrap();
        for (f, scale) in [(0, 2.0), (1, 2.0), (2, 5.0), (3, 5.0)] {
            m.store.insert(parent, sized(scale)).unwrap();
            let mut j = m.joiner();
            assert_eq!((m.frame(f).1, j.frame(f).1), (vec![], vec![]));
            assert_eq!(m.float("Stands", child), 3.0 * scale, "frame {f}");
            assert_eq!(m.hash(), j.hash(), "frame {f}");
        }
    });
}

/// A player's published value reaches a link through the field's plain read, though no row of the store changes.
#[test]
fn a_link_follows_a_published_value() {
    big_stack(|| {
        let mut m = Machine::new();
        let a = m.lamp(1, 0.5);
        m.frame(0);
        assert_eq!(m.frame(1), (0, vec![]));
        for (f, level) in [(2, 4.0f32), (3, 4.0), (4, 6.0)] {
            m.published = Some(Arc::new(First("Dial", level.to_le_bytes().to_vec())));
            let mut j = m.joiner();
            assert_eq!((m.frame(f).1, j.frame(f).1), (vec![], vec![]));
            assert_eq!((m.float("Lamp", a), m.float("Echo", a)), (level, 2.0 * level), "frame {f}");
            assert_eq!((m.float("Dial", a), m.hash()), (0.5, j.hash()), "frame {f}: the base value stays");
        }
    });
}

/// The levels one member published, by object: the world's kind of table, which says what changed since another.
struct Levels(BTreeMap<ObjectId, f32>, BTreeMap<ObjectId, Vec<u8>>);

impl Levels {
    fn of(levels: BTreeMap<ObjectId, f32>) -> Arc<dyn PerPlayer> {
        let bytes = levels.iter().map(|(&o, l)| (o, l.to_le_bytes().to_vec())).collect();
        Arc::new(Levels(levels, bytes))
    }
}

impl PerPlayer for Levels {
    fn any(&self, c: ComponentId) -> bool {
        c == id("Dial")
    }
    fn fields(&self, o: ObjectId, c: ComponentId, _: u16) -> Vec<PerField> {
        let level = PerField { field: 0, mode: Mode::Decoupled, selector: Selector::Latest };
        if self.any(c) && self.0.contains_key(&o) { vec![level] } else { Vec::new() }
    }
    fn feed(&self, o: ObjectId, _: ComponentId, _: u16) -> Vec<Published<'_>> {
        let of = self.1.get(&o).map(|v| Published { member: MemberKey([1; 32]), value: v, frame: 0, order: 0 });
        of.into_iter().collect()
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
    fn changed(&self, was: &dyn PerPlayer) -> Option<Vec<ObjectId>> {
        let was = was.as_any()?.downcast_ref::<Levels>()?;
        let all: BTreeSet<ObjectId> = self.0.keys().chain(was.0.keys()).copied().collect();
        Some(all.into_iter().filter(|o| self.0.get(o) != was.0.get(o)).collect())
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

/// A step goes over the objects that changed and those that follow them, never over the ones at rest: the same few
/// whether 5 or 700 others carry the same script. Isolation Invariance (the user, 2026-12-22).
#[test]
fn objects_at_rest_cost_a_link_nothing() {
    big_stack(|| {
        let gone_over = |others: u128| {
            let mut m = Machine::new();
            // As a game does while re-solves step everything: the report goes over every object.
            m.touches = false;
            let sized = |s: f32| pe_sim::Transform { scale: [s; 3], ..Default::default() };
            // One of each that will change, then the others, each kind as many.
            let mut levels = BTreeMap::new();
            for n in (1..=1 + others).map(|k| 10 * k) {
                let lamp = m.lamp(n, 0.5);
                levels.insert(m.lamp(n + 1, 0.5), 2.0);
                let floor = m.object(n + 2, &[]);
                let stands = m.object(n + 3, &[("Stands", floats(&[0.0]))]);
                for o in [floor, stands] {
                    m.store.insert(o, sized(1.0)).unwrap();
                }
                m.store.set_parent(stands, Some(floor), None).unwrap();
                let health = m.object(n + 4, &[("Health", floats(&[1.0, 0.0]))]);
                m.object(n + 5, &[("Bar", naming(health, 0))]);
                assert_eq!(lamp, ObjectId::from_u128(n));
            }
            m.published = Some(Levels::of(levels.clone()));
            let mut f = 0;
            let mut step = |m: &mut Machine| {
                f += 1;
                assert!(f < 100, "never at rest");
                let r = m.reports(f);
                assert!(r.iter().all(|r| r.failures().is_empty() && r.looks_missed == 0));
                (r.iter().map(|r| r.calls).sum::<u32>(), r.iter().map(|r| r.join_steps).sum::<u64>())
            };
            while step(&mut m) != (0, 0) {}
            let mut costs = Vec::new();
            let at = |k: u128| ObjectId::from_u128(10 + k);
            for what in 0..5 {
                match what {
                    0 => m.set("Dial", at(0), &floats(&[0.75, 9.0])),
                    1 => {
                        levels.insert(at(1), 3.0);
                        m.published = Some(Levels::of(levels.clone()));
                    }
                    2 => m.store.insert(at(2), sized(2.0)).map(|_| ()).unwrap(),
                    3 => m.set("Health", at(4), &floats(&[2.0, 0.0])),
                    // Nobody's input.
                    _ => m.store.insert(at(4), sized(1.0)).map(|_| ()).unwrap(),
                }
                let mut cost = vec![step(&mut m)];
                while cost.last() != Some(&(0, 0)) {
                    cost.push(step(&mut m));
                }
                costs.push(cost);
            }
            assert_eq!(m.float("Lamp", at(0)), 0.75);
            assert_eq!((m.float("Lamp", at(1)), m.float("Echo", at(1))), (3.0, 6.0));
            assert_eq!((m.float("Stands", at(3)), f32::from_bits(m.word("Bar", at(5), 4))), (2.0, 2.0));
            let runs: Vec<u32> = costs.iter().map(|c| c.iter().map(|s| s.0).sum()).collect();
            assert_eq!(runs, [2, 2, 1, 1, 0]);
            costs
        };
        let (few, many) = (gone_over(5), gone_over(700));
        assert_eq!(few, many, "(runs, objects gone over) a step, until all is at rest again");
    });
}

/// A change that where a link looks has missed: the rolling check finds it within one round, in the pass it runs in the
/// state is a joiner's again, and later changes are seen without the memory.
#[test]
fn an_object_left_out_is_found_and_the_memory_given_up() {
    big_stack(|| {
        const LAMPS: u64 = 30;
        let mut m = Machine::new();
        let lamps: Vec<_> = (1..=LAMPS).map(|n| m.lamp(u128::from(n), 0.5)).collect();
        let mut f = 0;
        let mut step = |m: &mut Machine| {
            f += 1;
            let r = m.reports(f);
            (r.iter().map(|r| r.looks_compared).sum::<u64>(), r.iter().map(|r| r.looks_missed).sum::<u32>())
        };
        for _ in 0..4 {
            let (compared, missed) = step(&mut m);
            assert!(compared > 0 && missed == 0);
        }
        // Those compared last: a whole round until it comes to them again.
        for &o in &lamps[12..16] {
            m.set("Dial", o, &floats(&[4.0, 0.0]));
        }
        m.logic.spoil_looks();
        let mut steps = 1;
        while step(&mut m).1 == 0 {
            assert_eq!(m.float("Lamp", lamps[12]), 0.5, "left out");
            steps += 1;
            assert!(steps <= LAMPS.div_ceil(4), "a round without a find");
        }
        assert!(steps > 1, "the test's change was compared at once");
        for &o in &lamps[12..16] {
            assert_eq!((m.float("Lamp", o), m.float("Echo", o)), (4.0, 8.0), "right in the same pass");
        }
        m.set("Dial", lamps[25], &floats(&[3.0, 0.0]));
        assert_eq!(step(&mut m).1, 0, "found once");
        assert_eq!((m.float("Lamp", lamps[25]), m.float("Echo", lamps[25])), (3.0, 6.0));
        let mut j = m.joiner();
        assert_eq!((m.frame(100), j.frame(100)), ((0, vec![]), (0, vec![])));
        assert_eq!(m.hash(), j.hash());
    });
}

/// An object that is gone, but that where a link looks still has: found within one round, or at once if the link would
/// run on it, before that panics. Red: only the world's objects are compared.
#[test]
fn an_object_that_is_gone_is_forgotten() {
    big_stack(|| {
        const LAMPS: u64 = 12;
        // Among those at rest it is found when its turn comes: one of its own in each look.
        for (due, within) in [(true, 1), (false, LAMPS + 1)] {
            let mut m = Machine::new();
            for n in 1..=LAMPS {
                m.lamp(u128::from(n), 0.5);
            }
            for f in 1..=3 {
                m.frame(f);
            }
            let had = m.logic.recall_gone(ObjectId::from_u128(1000), due);
            assert!(had >= 2, "`glow` and `echo` at least");
            let missed: u32 = (4..4 + within).flat_map(|f| m.reports(f)).map(|r| r.looks_missed).sum();
            assert_eq!(missed, had, "each finds it, once");
            m.set("Dial", ObjectId::from_u128(5), &floats(&[3.0, 0.0]));
            m.frame(30);
            assert_eq!(m.float("Lamp", ObjectId::from_u128(5)), 3.0);
        }
    });
}

/// Objects come and go, move, hang under others and name others, and the world jumps back: a machine with all its memory
/// runs what one with none does. A debug build also compares where each link looks with a look at every object.
#[test]
fn a_warm_machine_looks_wherever_a_joiner_would_run() {
    big_stack(|| {
        let mut m = Machine::new();
        let mut rng = pe_core::rng::Rng::for_frame(7, 7, 7);
        let mut roll = move |n: u64| rng.next_u64() % n;
        let mut saved = Vec::new();
        for f in 0..80u64 {
            for _ in 0..1 + roll(3) {
                let (n, on) = (1 + roll(12) as u128, ObjectId::from_u128(roll(13) as u128));
                let o = ObjectId::from_u128(n);
                if m.store.get::<pe_sim::Node>(o).is_none() {
                    m.object(n, &[]);
                    m.store.insert(o, pe_sim::Transform::default()).unwrap();
                    continue;
                }
                let size = 1.0 + roll(4) as f32 / 4.0;
                match roll(10) {
                    0 => {
                        m.store.destroy(o).unwrap();
                    }
                    1 => {
                        // Not under itself or what isn't there: refused.
                        let _ = m.store.set_parent(o, Some(on).filter(|p| p.to_u128() != 0), None);
                    }
                    2 => m.set("Lean", o, &naming(on, 0)[..16]),
                    3 => m.set("Bar", o, &naming(on, 0)),
                    4 => m.set("Health", o, &floats(&[size, 0.0])),
                    5 => m.set("Stands", o, &floats(&[0.0])),
                    6 => m.set("Size", o, &floats(&[size])),
                    7 => {
                        let c = ["Lean", "Bar", "Health", "Stands", "Size"][roll(5) as usize];
                        m.store.remove_raw(id(c), o).unwrap();
                    }
                    8 if roll(2) == 0 => {
                        m.store.remove_raw(TAG, o).unwrap();
                    }
                    8 => m.store.insert_raw(TAG, o, &[]).map(|_| ()).unwrap(),
                    _ => {
                        let t = pe_sim::Transform { scale: [size; 3], ..Default::default() };
                        m.store.insert(o, t).map(|_| ()).unwrap();
                    }
                }
            }
            let mut j = m.joiner();
            let (warm, cold) = (m.frame(f), j.frame(f));
            assert_eq!((warm, m.hash()), (cold, j.hash()), "frame {f}");
            saved.push(m.store.clone());
            if roll(12) == 0 {
                m.store = saved[roll(saved.len() as u64) as usize].clone();
            }
        }
    });
}

/// What one link costs a step on 500 objects that all move: `sizes`, which binds their `Transform`. It prints; run it
/// alone, in release: `cargo test -p pe-logic --release --test links -- --ignored --nocapture cost`.
#[test]
#[ignore = "a measurement, not a check"]
fn cost_of_a_link_on_500_moving_objects() {
    big_stack(|| {
        let mut m = Machine::new();
        let objects: Vec<_> = (1..=500).map(|n| m.object(n, &[("Size", floats(&[1.0]))])).collect();
        for (what, moving, resized) in
            [("nothing changes", false, false), ("all move", true, false), ("all move and change size", true, true)]
        {
            let mut ms = Vec::new();
            let mut runs = 0;
            for f in 1..=120u64 {
                for &o in &objects {
                    if moving || f == 1 {
                        let mut t = m.store.get::<pe_sim::Transform>(o).copied().unwrap_or_default();
                        t.pos[0] = f as f64 / 60.0;
                        m.store.insert(o, t).unwrap();
                    }
                    if resized {
                        m.set("Size", o, &floats(&[1.0 + f as f32 / 60.0]));
                    }
                }
                let start = std::time::Instant::now();
                let (calls, faults) = m.frame(f);
                ms.push(start.elapsed().as_secs_f64() * 1e3);
                assert_eq!(faults, vec![]);
                runs += calls;
            }
            ms.sort_by(f64::total_cmp);
            println!("{what}: median {:.3} ms, worst {:.3} ms a step; {} runs a step", ms[60], ms[119], runs / 120);
        }
        // How much of a run is the check that it kept nothing.
        let s = Settings::default();
        let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm()).unwrap();
        let mut inst = script.instantiate(Box::new(runtime::NoServices)).unwrap();
        let mut us: Vec<f64> = (0..2000)
            .map(|_| {
                let start = std::time::Instant::now();
                assert!(inst.is_as_instantiated(64 << 10));
                start.elapsed().as_secs_f64() * 1e6
            })
            .collect();
        us.sort_by(f64::total_cmp);
        println!("the memory check: median {:.2} us a run, over {} KiB", us[1000], (inst.memory().len() >> 10) - 64);
    });
}

/// What a step costs while 8 lamps change and the others rest: two links, the second reads what the first writes, so each
/// table is written, compared and written again. It prints, as the one above.
#[test]
#[ignore = "a measurement, not a check"]
fn cost_of_links_in_turn_beside_objects_at_rest() {
    big_stack(|| {
        for n in [8u64, 1_000, 4_000] {
            let mut m = Machine::new();
            m.touches = false;
            let lamps: Vec<_> = (1..=n).map(|k| m.lamp(u128::from(k), 0.5)).collect();
            let mut f = 0;
            // Until all have run: they take turns.
            while m.frame(f).0 > 0 {
                f += 1;
            }
            for (what, change) in [("at rest", false), ("8 change", true)] {
                let mut ms = Vec::new();
                let mut runs = 0;
                for k in 1..=240u64 {
                    f += 1;
                    if change {
                        for &o in &lamps[..8] {
                            m.set("Dial", o, &floats(&[k as f32, 9.0]));
                        }
                    }
                    let before = m.store.clone();
                    let t = std::time::Instant::now();
                    runs += m.frame(f).0;
                    ms.push(t.elapsed().as_secs_f64() * 1e3);
                    drop(before);
                }
                ms.sort_by(f64::total_cmp);
                println!("{n} lamps, {what}: {runs} runs, median {:.3} ms, p95 {:.3} ms a step", ms[120], ms[228]);
            }
        }
    });
}
