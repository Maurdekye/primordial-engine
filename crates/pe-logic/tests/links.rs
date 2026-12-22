//! Pure links (logic.md 3.7), with `tests/scripts/link`: a driven field holds its link's function of the inputs, a
//! link runs only where an input changed, and nothing the world can see depends on what a machine has cached.

use std::collections::BTreeSet;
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
const NAMES: [&str; 14] = [
    "Switch", "Dial", "Lamp", "Echo", "Turn", "Peek", "Keep", "Trip", "Wide", "Snoop", "Size", "Stands", "Sneak",
    "Empty",
];
const ENGINE: &[EngineComponent<'static>] =
    &[EngineComponent { name: "pe.Transform", id: ComponentId::TRANSFORM, scripts_may_write: true }];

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
            true,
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
}

/// `Dial.level` is decoupled, and one member published this for it.
struct Level([u8; 4]);

impl PerPlayer for Level {
    fn any(&self, c: ComponentId) -> bool {
        c == id("Dial")
    }
    fn fields(&self, _: ObjectId, c: ComponentId, _: u16) -> Vec<PerField> {
        let level = PerField { field: 0, mode: Mode::Decoupled, selector: Selector::Latest };
        if self.any(c) { vec![level] } else { Vec::new() }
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

/// The script bound afresh, with nothing cached: a joiner's runner.
fn fresh(store: &SimStore) -> Logic {
    let s = Settings::default();
    let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm()).unwrap();
    let m = run::read_manifest(&script).unwrap();
    let ids = NAMES.map(id);
    let mut logic = Logic::new(RunSettings::default());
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
        Machine { store, logic, published: None, largest: f32::INFINITY }
    }

    /// The same world on a machine that has run nothing yet.
    fn joiner(&self) -> Machine {
        Machine {
            store: self.store.clone(),
            logic: fresh(&self.store),
            published: self.published.clone(),
            largest: self.largest,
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
        (r.iter().map(|r| r.calls).sum(), r.into_iter().flat_map(|r| r.faults).collect())
    }

    fn reports(&mut self, f: u64) -> [StageReport; 2] {
        self.held(f, &[])
    }

    /// One frame while someone holds the objects in `held`.
    fn held(&mut self, f: u64, held: &[ObjectId]) -> [StageReport; 2] {
        self.store.set_frame(Frame(f));
        let none = BTreeSet::new();
        let guard = |o: ObjectId| held.contains(&o);
        let largest = self.largest;
        let accept = |_: ComponentId, _: ObjectId, row: &[u8]| {
            let at = std::mem::offset_of!(pe_sim::Transform, scale);
            let scale = f32::from_le_bytes(row[at..at + 4].try_into().unwrap());
            if scale > largest { Err("scale: too large".to_string()) } else { Ok(()) }
        };
        [Stage::PrePhysics, Stage::PostPhysics].map(|stage| {
            let mut ctx = StageCtx::new(LineId::origin(), 60, stage, &none);
            ctx.guard = Some(&guard);
            ctx.validate = Some(&accept);
            ctx.per_player = self.published.clone();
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
        assert_eq!((calls, faults), (0, vec![]), "the value is remembered, not computed again");
        assert_eq!((m.float("Lamp", a), m.float("Echo", a)), (0.5, 1.0));
        quiet.frame(1);
        assert_eq!(m.hash(), quiet.hash(), "as if nobody had written it");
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
            assert!(f == 0 || warm < cold, "frame {f}: the warm machine ran {warm} calls, the joiner {cold}");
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

/// A pass stops at the first bad object by id, whatever it had cached, and a cleared fault starts both afresh.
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
        assert_eq!((warm, cold), (2, 7), "both stop at the first bad object, by id");
        assert_eq!((a.len(), &a[0].fault, a[0].system.as_str()), (1, &Fault::Unreachable, "trips"));
        assert_eq!(a, b);
        assert_eq!(m.hash(), j.hash());
        // The whole pass was discarded.
        assert_eq!(m.word("Trip", trips[2], 1), 0);
        // Repaired, the script runs on from scratch.
        for m in [&mut m, &mut j] {
            m.set("Trip", trips[6], &words(&[1, 0]));
            m.set("Trip", trips[8], &words(&[2, 0]));
            assert_eq!(m.frame(2), (9, vec![]));
        }
        assert_eq!(m.hash(), j.hash());
    });
}

/// A row the world or its field rules refuse is the same fault whether the value was remembered or computed now.
#[test]
fn a_refused_row_is_the_same_fault_on_a_warm_machine_and_a_joiner() {
    big_stack(|| {
        let mut m = Machine::new();
        let o = m.object(1, &[("Size", floats(&[3.0]))]);
        m.store.insert(o, pe_sim::Transform::default()).unwrap();
        assert_eq!(m.frame(0).1, vec![]);
        assert_eq!(m.store.get::<pe_sim::Transform>(o).unwrap().scale, [3.0; 3]);
        // The world's rule tightens, and someone sets the scale back: only the warm machine remembers the 3.
        m.largest = 2.0;
        m.store.insert(o, pe_sim::Transform::default()).unwrap();
        let refused = Fault::InvalidRow { component: "Transform".into(), field: "scale: too large".into() };
        let mut j = m.joiner();
        for (f, runs) in [(1, (0, 1)), (2, (1, 1))] {
            let ((warm, a), (cold, b)) = (m.frame(f), j.frame(f));
            assert_eq!((warm, cold), runs, "frame {f}: a fault leaves nothing remembered");
            assert_eq!((a.len(), &a[0].fault, a[0].system.as_str()), (1, &refused, "sizes"));
            assert_eq!((a, m.hash()), (b, j.hash()), "frame {f}");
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
            assert_eq!((warm.len(), &warm[0].fault), (1, &infinite));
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
            assert!(r.iter().all(|r| r.faults.is_empty()) && scale(&m) == [2.0; 3], "frame {f}");
        }
        let mut j = m.joiner();
        m.held(4, &[]);
        j.held(4, &[]);
        assert_eq!(scale(&m), [3.0; 3]);
        assert_eq!(m.hash(), j.hash());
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
            assert_eq!((calls, faults.len()), (1, 1), "{objects} objects");
            assert!(
                matches!(&faults[0].fault, Fault::Other(e) if e.contains("can't keep anything between runs")),
                "{:?}",
                faults[0].fault
            );
            assert_eq!(m.word("Keep", first, 1), 0, "nothing of the pass is applied");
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
        let o = m.object(1, &[("Sneak", words(&[5, 0])), ("Empty", vec![])]);
        for f in 0..2 {
            let faults = m.frame(f).1;
            assert_eq!(faults.iter().map(|f| f.system.as_str()).collect::<Vec<_>>(), ["sneaks"], "{faults:?}");
            assert_eq!(m.word("Sneak", o, 1), 0);
            m.set("Sneak", o, &words(&[6, 0]));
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
            m.published = Some(Arc::new(Level(level.to_le_bytes())));
            let mut j = m.joiner();
            assert_eq!((m.frame(f).1, j.frame(f).1), (vec![], vec![]));
            assert_eq!((m.float("Lamp", a), m.float("Echo", a)), (level, 2.0 * level), "frame {f}");
            assert_eq!((m.float("Dial", a), m.hash()), (0.5, j.hash()), "frame {f}: the base value stays");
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
