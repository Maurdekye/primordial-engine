//! The batch runner over a real store (logic.md 3.3-3.6), with `tests/scripts/tally`: systems run in order and see
//! each other's writes, the copy-in skip changes nothing a script sees, a system's objects are split into batches,
//! creates get the ids pe-core derives, destroys and events apply, random streams are keyed by object and stream,
//! every fault discards its whole call, and a replay after a restore gives the same states.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use pe_core::{Frame, Hash, LineId, ObjectId};
use pe_logic::run::{
    self, EngineComponent, Loaded, Logic, Refused, RunSettings, StageCtx, StageReport, Stopped, Touch,
};
use pe_logic::runtime::{self, Fault, Script, Settings};
use pe_sdk::layout::Stage;
use pe_sim::{ComponentDesc, ComponentId, FieldDesc, FieldKind, Registry, SimStore};

const KEY: Hash = Hash([7; 32]);

/// The script's tag (logic.md 3.2), under an id the world would derive from the version. Until pe-sim takes
/// zero-field components (world-model's slice D) the test tag is a 1-byte padding row; the runner reads its size.
const TAG: ComponentId = ComponentId(ComponentId::FIRST_USER + 99);

/// The engine components the test worlds let scripts bind: pe-world's `Light`, under its own id and description.
const LIGHT: ComponentId = pe_world::components::ids::LIGHT;
/// The engine components tally binds: `pe.Light` (`brighten`) and `pe.Transform` (`follow`).
const ENGINE: &[EngineComponent<'static>] = &[
    EngineComponent { name: "pe.Light", id: LIGHT, scripts_may_write: true, tag: None },
    EngineComponent { name: "pe.Transform", id: ComponentId::TRANSFORM, scripts_may_write: true, tag: None },
];

/// A `Light` row: kind, intensity, range, colour, inner and outer angle.
fn light(intensity: f32) -> Vec<u8> {
    [
        0u32.to_le_bytes(),
        intensity.to_le_bytes(),
        1f32.to_le_bytes(),
        1f32.to_le_bytes(),
        1f32.to_le_bytes(),
        1f32.to_le_bytes(),
        0f32.to_le_bytes(),
        0f32.to_le_bytes(),
    ]
    .concat()
}

fn intensity(row: &[u8]) -> f32 {
    f32::from_le_bytes(row[4..8].try_into().unwrap())
}

fn tag_desc() -> ComponentDesc {
    ComponentDesc::new(TAG, "pe.tag", Vec::new()).unwrap()
}

/// What a fault test expects of the fault.
type Expect = fn(&Fault) -> bool;

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let s = Settings::default();
    std::thread::Builder::new().stack_size(s.thread_stack()).spawn(f).unwrap().join().unwrap();
}

fn tally() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("scripts").join("tally");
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

/// A world with the tally script bound: its store and its logic, and the store id of each of its components.
struct World {
    store: SimStore,
    logic: Logic,
    names: Vec<String>,
    ids: Vec<ComponentId>,
    line: LineId,
}

impl World {
    fn new(settings: RunSettings) -> World {
        World::with_script(settings, false)
    }

    /// `metered`: load the module as a fault bundle carries it, already metered (`Script::load_metered`).
    fn with_script(settings: RunSettings, metered: bool) -> World {
        let s = Settings::default();
        let e = runtime::engine(&s).unwrap();
        let mut script = Script::load(&e, s, tally()).unwrap_or_else(|e| panic!("{e}"));
        if metered {
            let (bytes, hash) = (script.metered.clone(), script.module_hash());
            script = Script::load_metered(&e, s, &bytes, hash).unwrap_or_else(|e| panic!("{e}"));
        }
        let m = run::read_manifest(&script).unwrap();
        // The script's own components get ids here; `pe.Light` is the engine's.
        let own: Vec<_> = m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)).cloned().collect();
        let ids: Vec<ComponentId> =
            (0..own.len()).map(|k| ComponentId(ComponentId::FIRST_USER + 100 + k as u128)).collect();
        let mut registry = Registry::new();
        registry.register(tag_desc()).unwrap();
        registry.register_type::<pe_world::components::Light>().unwrap();
        for (c, &id) in own.iter().zip(&ids) {
            registry.register(run::component_desc(c, id).unwrap()).unwrap();
        }
        let names = own.iter().map(|c| c.name.clone()).collect();
        let store = SimStore::new(Arc::new(registry), 0x5eed);
        let loaded =
            Loaded::bind(KEY, script, m, &ids, TAG, ENGINE, store.registry()).unwrap_or_else(|e| panic!("{e}"));
        let mut logic = Logic::new(settings);
        logic.insert(loaded);
        World { store, logic, names, ids, line: LineId::origin() }
    }

    fn id(&self, name: &str) -> ComponentId {
        self.ids[self.names.iter().position(|n| n == name).unwrap()]
    }

    /// An object the script is attached to: its rows, and the script's tag.
    fn object(&mut self, n: u128, rows: &[(&str, Vec<u8>)]) -> ObjectId {
        let o = self.untagged(n, rows);
        self.store.insert_raw(TAG, o, &[]).unwrap();
        o
    }

    /// An object with rows of the script's components but not its tag: the script is not attached to it.
    fn untagged(&mut self, n: u128, rows: &[(&str, Vec<u8>)]) -> ObjectId {
        let o = ObjectId::from_u128(n);
        self.store.create(o).unwrap();
        for (name, row) in rows {
            self.store.insert_raw(self.id(name), o, row).unwrap();
        }
        o
    }

    fn row(&self, name: &str, o: ObjectId) -> Option<Vec<u8>> {
        self.store.get_raw(self.id(name), o).map(<[u8]>::to_vec)
    }

    fn stage(&mut self, stage: Stage, faulted: &BTreeSet<Hash>) -> StageReport {
        self.logic.run_stage(&mut self.store, &mut StageCtx::new(self.line, 60, stage, faulted))
    }

    /// One frame with a guard: the objects it names may not be destroyed.
    fn frame_guarded(&mut self, f: u64, held: &[ObjectId]) -> (StageReport, StageReport) {
        self.store.set_frame(Frame(f));
        let none = BTreeSet::new();
        let held = held.to_vec();
        let guard: run::Guard = Arc::new(move |o| held.contains(&o));
        let mut out = Vec::new();
        for stage in [Stage::PrePhysics, Stage::PostPhysics] {
            let mut ctx = StageCtx::new(self.line, 60, stage, &none);
            ctx.guard = Some(Arc::clone(&guard));
            out.push(self.logic.run_stage(&mut self.store, &mut ctx));
        }
        let post = out.pop().unwrap();
        (out.pop().unwrap(), post)
    }

    /// One frame with the world's edit check on engine rows.
    fn frame_checked(&mut self, f: u64, check: run::Validate) -> (StageReport, StageReport) {
        self.store.set_frame(Frame(f));
        let none = BTreeSet::new();
        let mut out = Vec::new();
        for stage in [Stage::PrePhysics, Stage::PostPhysics] {
            let mut ctx = StageCtx::new(self.line, 60, stage, &none);
            ctx.validate = Some(Arc::clone(&check));
            out.push(self.logic.run_stage(&mut self.store, &mut ctx));
        }
        let post = out.pop().unwrap();
        (out.pop().unwrap(), post)
    }

    /// One frame: both logic stages, as the replica runs them.
    fn frame(&mut self, f: u64) -> (StageReport, StageReport) {
        self.store.set_frame(Frame(f));
        let none = BTreeSet::new();
        (self.stage(Stage::PrePhysics, &none), self.stage(Stage::PostPhysics, &none))
    }
}

fn le(words: &[u64], widths: &[usize]) -> Vec<u8> {
    words.iter().zip(widths).flat_map(|(w, &n)| w.to_le_bytes()[..n].to_vec()).collect()
}

fn counter(n: u32, step: u32) -> Vec<u8> {
    le(&[n as u64, step as u64], &[4, 4])
}

fn u32s(b: &[u8]) -> Vec<u32> {
    b.chunks(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect()
}

fn u64s(b: &[u8]) -> Vec<u64> {
    b.chunks(8).map(|w| u64::from_le_bytes(w.try_into().unwrap())).collect()
}

/// An object id's bytes as rows hold them: `hi` then `lo`, little-endian.
fn id_bytes(o: ObjectId) -> Vec<u8> {
    let v = o.to_u128();
    le(&[(v >> 64) as u64, v as u64], &[8, 8])
}

fn trouble(trigger: u32, victim: ObjectId) -> Vec<u8> {
    let mut r = le(&[trigger as u64, 0f32.to_bits() as u64], &[4, 4]);
    r.extend(id_bytes(victim));
    r
}

#[test]
fn systems_run_in_order_and_the_copy_in_skip_changes_nothing() {
    big_stack(|| {
        let mut out = Vec::new();
        for skip in [true, false] {
            let mut w = World::new(RunSettings { skip_unchanged: skip, ..RunSettings::default() });
            let objs: Vec<ObjectId> = (1..=3)
                .map(|k| w.object(k, &[("Counter", counter(0, k as u32)), ("Doubled", le(&[0], &[8]))]))
                .collect();
            let mut fuel = 0;
            let mut skipped = 0;
            for f in 1..=3 {
                let (pre, post) = w.frame(f);
                assert!(pre.failures().is_empty() && post.failures().is_empty(), "{pre:?} {post:?}");
                fuel += pre.fuel + post.fuel;
                skipped += pre.skipped_in;
            }
            for (k, &o) in objs.iter().enumerate() {
                let n = 3 * (k as u32 + 1);
                assert_eq!(u32s(&w.row("Counter", o).unwrap()), [n, k as u32 + 1]);
                // `double` runs after `count` in the same stage and sees its writes (3.5).
                assert_eq!(u64s(&w.row("Doubled", o).unwrap()), [2 * n as u64]);
            }
            // `double` reads the Counter column `count` just wrote: skipped when the skip is on.
            assert_eq!(skipped > 0, skip);
            out.push((w.store.state_hash(), fuel));
        }
        assert_eq!(out[0], out[1], "the skip must change neither the state nor the fuel");
    });
}

#[test]
fn a_metered_module_loads_as_it_is_and_runs_identically() {
    big_stack(|| {
        let mut out = Vec::new();
        for metered in [false, true] {
            let mut w = World::with_script(RunSettings::default(), metered);
            for k in 1..=3 {
                w.object(k, &[("Counter", counter(0, k as u32)), ("Doubled", le(&[0], &[8]))]);
            }
            let mut fuel = 0;
            for f in 1..=3 {
                let (pre, post) = w.frame(f);
                assert!(pre.failures().is_empty() && post.failures().is_empty(), "{pre:?} {post:?}");
                fuel += pre.fuel + post.fuel;
            }
            out.push((w.store.state_hash(), fuel));
        }
        assert_eq!(out[0], out[1], "the metered load must run exactly as the original");
    });
}

#[test]
fn load_metered_refuses_other_bytes() {
    big_stack(|| {
        let s = Settings::default();
        let e = runtime::engine(&s).unwrap();
        let script = Script::load(&e, s, tally()).unwrap();
        let (bytes, hash) = (script.metered.clone(), script.module_hash());
        assert_eq!(Script::load_metered(&e, s, &bytes, hash).unwrap().module_hash(), hash);
        // Not the row's module.
        let err = Script::load_metered(&e, s, &bytes, Hash::of("pe.logic.module", b"other")).err().unwrap();
        assert!(matches!(err, runtime::LoadError::NotTheModule { .. }), "{err}");
        // Bytes the pass never ran over, even under their own hash: no meter globals.
        let raw = tally();
        let err = Script::load_metered(&e, s, raw, Hash::of("pe.logic.module", raw)).err().unwrap();
        assert!(err.to_string().contains("not metered"), "{err}");
        // A mutable global hidden from the per-frame reset: its `pe_g` export renamed (same length, still valid).
        let at = bytes.windows(4).position(|w| w == b"pe_g").expect("tally has a mutable global");
        let mut hidden = bytes.clone();
        hidden[at + 3] = b'x';
        let err = Script::load_metered(&e, s, &hidden, Hash::of("pe.logic.module", &hidden)).err().unwrap();
        assert!(err.to_string().contains("is not exported as pe_g"), "{err}");
    });
}

/// `code.test`'s run C (logic.md 10.4.2): an instance reset before every call (`Reset::PerCall`) changes nothing for
/// a script that keeps nothing between calls. Green: `count` and `double` over 5000 rows, several calls each, give the
/// same state either way (and so the reset also clears the resident-rows cache: a wiped memory under a kept cache
/// would read zeroed rows; @iter-bench). Red: `carry` keeps a count in a static, which runs on from call to call
/// within a frame, so the two runs differ.
#[test]
fn a_reset_before_every_call_shows_only_state_carried_between_calls() {
    big_stack(|| {
        let run = |reset: run::Reset, carried: bool| {
            let mut w = World::new(RunSettings { reset, ..RunSettings::default() });
            for k in 1..=5000u128 {
                let mut rows = vec![("Counter", counter(k as u32, 1)), ("Doubled", le(&[0], &[8]))];
                if carried {
                    rows.push(("Carried", le(&[0], &[4])));
                }
                w.object(k, &rows);
            }
            let mut calls = 0;
            for f in 1..=2 {
                let (pre, post) = w.frame(f);
                assert!(pre.failures().is_empty() && post.failures().is_empty(), "{pre:?} {post:?}");
                calls += pre.calls;
            }
            let last = w.row("Carried", ObjectId::from_u128(5000)).map(|r| u32s(&r)[0]);
            (w.store.state_hash(), calls, last)
        };
        let (frame, per_call) = (run(run::Reset::PerFrame, false), run(run::Reset::PerCall, false));
        assert!(frame.1 > 4, "several calls per system: {}", frame.1);
        assert_eq!(per_call.1, 2 * 2 * 5000, "per call, one row a call: two systems, two frames");
        assert_eq!((frame.0, frame.2), (per_call.0, per_call.2), "green: no hidden state, the same state");
        let (frame, per_call) = (run(run::Reset::PerFrame, true), run(run::Reset::PerCall, true));
        assert_ne!(frame.0, per_call.0, "red: the static runs on between calls");
        assert_eq!(frame.2, Some(4999), "per frame, the last row saw every row before it in the frame");
        assert_eq!(per_call.2, Some(0), "per call, one row a call: it saw no row before it");
        // One row a call: so even three rows, which fit one batch, show the static.
        let few = |reset: run::Reset| {
            let mut w = World::new(RunSettings { reset, ..RunSettings::default() });
            for k in 1..=3u128 {
                w.object(k, &[("Carried", le(&[0], &[4]))]);
            }
            w.frame(1);
            w.row("Carried", ObjectId::from_u128(3)).map(|r| u32s(&r)[0])
        };
        assert_eq!((few(run::Reset::PerFrame), few(run::Reset::PerCall)), (Some(2), Some(0)));
    });
}

#[test]
fn a_system_over_many_objects_runs_in_batches() {
    big_stack(|| {
        let mut w = World::new(RunSettings::default());
        let n = 5000u128;
        for k in 1..=n {
            w.object(k, &[("Counter", counter(k as u32, 1)), ("Doubled", le(&[0], &[8]))]);
        }
        let (pre, _) = w.frame(1);
        assert!(pre.failures().is_empty(), "{:?}", pre.failures());
        // Two systems over 5000 rows, more than one batch each.
        assert!(pre.calls > 2, "calls {}", pre.calls);
        assert_eq!(pre.written.len(), 2 * n as usize);
        for k in [1u128, 2, 1999, 2000, 2001, 4999, 5000] {
            let o = ObjectId::from_u128(k);
            assert_eq!(u32s(&w.row("Counter", o).unwrap())[0], k as u32 + 1);
            assert_eq!(u64s(&w.row("Doubled", o).unwrap())[0], 2 * (k as u64 + 1));
        }
    });
}

#[test]
fn creates_destroys_and_events_apply_and_replay_identically() {
    big_stack(|| {
        let mut w = World::new(RunSettings::default());
        let sp = w.object(1, &[("Spawner", le(&[3, 0], &[4, 4]))]);
        let start = w.store.snapshot();
        let mut first = Vec::new();
        for f in 1..=6 {
            let (pre, post) = w.frame(f);
            assert!(pre.failures().is_empty() && post.failures().is_empty(), "{pre:?} {post:?}");
            first.push((w.store.state_hash(), pre.created.clone(), post.destroyed.clone(), pre.events.clone()));
        }
        // Frames 1-3 each create one child, with the id pe-core derives for the spawner's first spawn of the frame.
        for f in 1..=3u64 {
            let child = ObjectId::spawned(w.line, sp, Frame(f), 0);
            assert_eq!(first[f as usize - 1].1, [(child, sp)]);
            let ev = &first[f as usize - 1].3;
            assert_eq!(
                (ev.len(), ev[0].index, ev[0].object, ev[0].bytes.clone()),
                (1, 0, sp, (f as u32 - 1).to_le_bytes().to_vec())
            );
            // Reaped in the post-physics stage two frames after its birth.
            assert_eq!(first[f as usize + 1].2, [child]);
        }
        assert!(first[3].1.is_empty() && first[0].2.is_empty());
        assert_eq!(u32s(&w.row("Spawner", sp).unwrap()), [0, 3]);
        assert!(w.store.objects().eq([sp]));

        // Restore and replay: the same states, ids and events.
        w.store.restore(&start).unwrap();
        for f in 1..=6 {
            let (pre, post) = w.frame(f);
            assert_eq!((w.store.state_hash(), pre.created, post.destroyed, pre.events), first[f as usize - 1]);
        }
    });
}

#[test]
fn random_streams_are_keyed_by_frame_object_and_stream() {
    big_stack(|| {
        let draws = |frame: u64| {
            let mut w = World::new(RunSettings::default());
            let a = w.object(1, &[("Dice", vec![0; 16])]);
            let b = w.object(2, &[("Dice", vec![0; 16])]);
            w.frame(frame);
            [u64s(&w.row("Dice", a).unwrap()), u64s(&w.row("Dice", b).unwrap())].concat()
        };
        let d = draws(5);
        let set: BTreeSet<u64> = d.iter().copied().collect();
        assert_eq!(set.len(), 4, "four distinct draws: {d:x?}");
        assert_eq!(draws(5), d, "the same in a fresh world");
        assert_ne!(draws(6), d, "another frame, other bits");
    });
}

#[test]
fn a_fault_stops_the_script_on_that_object_only() {
    big_stack(|| {
        let cases: [(u32, Expect); 5] = [
            (1, |f| *f == Fault::InvalidRow { component: "Trouble".into(), field: "out".into() }),
            (2, |f| *f == Fault::Unreachable),
            (3, |f| matches!(f, Fault::Fuel { .. })),
            (4, |f| matches!(f, Fault::Depth { .. })),
            // The shadow stack overflows below address 0 before the depth meter fires (logic.md 3.6).
            (6, |f| *f == Fault::OutOfBounds),
        ];
        for (trigger, expect) in cases {
            let mut w = World::new(RunSettings { fuel_per_call: 2_000_000, ..RunSettings::default() });
            let good = [1, 3].map(|n| w.object(n, &[("Trouble", trouble(0, ObjectId::NONE))]));
            let bad = w.object(2, &[("Trouble", trouble(trigger, ObjectId::NONE))]);
            let before = w.row("Trouble", bad);
            let (_, post) = w.frame(1);
            assert!(post.faults.is_empty(), "trigger {trigger}: {post:?}");
            let [stop] = &post.stops[..] else { panic!("trigger {trigger}: {post:?}") };
            assert!(expect(&stop.fault), "trigger {trigger}: {:?}", stop.fault);
            assert_eq!((stop.script, stop.system.as_str(), stop.object, stop.frame), (KEY, "trouble", bad, Frame(1)));
            assert_eq!(w.row("Trouble", bad), before, "trigger {trigger}");
            let mark = Stopped::read(&w.row("pe.stopped", bad).unwrap()).unwrap();
            assert_eq!((mark.step, Some(mark.code)), (1, stop.fault.code()));
            let times =
                |w: &World| good.map(|o| f32::from_le_bytes(w.row("Trouble", o).unwrap()[4..8].try_into().unwrap()));
            assert_eq!(times(&w), [1.0; 2], "trigger {trigger}: the others ran, once");

            // From then on it rests there, whatever the object holds now.
            w.store.insert_raw(w.id("Trouble"), bad, &trouble(0, ObjectId::NONE)).unwrap();
            let (_, post) = w.frame(2);
            assert!(post.failures().is_empty(), "{post:?}");
            assert_eq!((times(&w), w.row("Trouble", bad).unwrap()), ([2.0; 2], trouble(0, ObjectId::NONE)));
            assert!(post.touches[0].touched.contains(&bad), "another history may not have stopped it");

            // A version that first ran after the failure isn't stopped by it.
            let mut newer = w.logic.remove(KEY).unwrap();
            newer.set_activated(Frame(3), false);
            w.logic.insert(newer);
            let (_, post) = w.frame(3);
            assert!(post.failures().is_empty(), "{post:?}");
            assert_ne!(w.row("Trouble", bad).unwrap(), trouble(0, ObjectId::NONE), "it ran");
        }
    });
}

/// However many objects a script fails on in one step, what it does on the others is what it would do if those weren't
/// there, and other scripts and steps lose nothing.
#[test]
fn what_a_script_does_elsewhere_is_as_if_the_objects_it_fails_on_werent_there() {
    big_stack(|| {
        let run = |bad: bool| {
            let mut w = World::new(RunSettings::default());
            let mut good = Vec::new();
            for n in 1..=900 {
                match n % 3 {
                    0 if bad => drop(w.object(n, &[("Trouble", trouble(2, ObjectId::NONE))])),
                    1 => good.push(w.object(n, &[("Trouble", trouble(0, ObjectId::NONE))])),
                    2 => good.push(w.object(n, &[("Dice", vec![0; 16]), ("Spawner", le(&[2, 0], &[4, 4]))])),
                    _ => {}
                }
            }
            let mut stops = 0;
            for f in 1..=4 {
                let (pre, post) = w.frame(f);
                assert!(pre.faults.is_empty() && post.faults.is_empty(), "{:?} {:?}", pre.faults, post.faults);
                stops += pre.stops.len() + post.stops.len();
            }
            let rows = |name: &str| good.iter().map(|&o| w.row(name, o)).collect::<Vec<_>>();
            (stops, rows("Trouble"), rows("Dice"), rows("Spawner"))
        };
        let ((with, a, b, c), (without, x, y, z)) = (run(true), run(false));
        assert_eq!((with, without), (300, 0));
        assert!(a == x && b == y && c == z);
    });
}

/// Nor does it find anything in its memory of the calls that were undone or only tried, wherever the object is that it
/// fails on, by a panic or by a command. Red: its memory isn't put back after the search.
#[test]
fn a_script_keeps_nothing_of_the_search_for_what_it_failed_on() {
    big_stack(|| {
        for (go, bad) in [1, 2].into_iter().flat_map(|go| [1, 5, 9].map(|n| (go, n))) {
            let mut w = World::new(RunSettings::default());
            let all: Vec<_> =
                (1..=9).map(|n| w.object(n, &[("Fuse", le(&[if n == bad { go } else { 0 }, 0], &[4, 4]))])).collect();
            let bad = all[bad as usize - 1];
            w.store.create(ObjectId::spawned(w.line, bad, Frame(1), 0)).unwrap();
            let (_, post) = w.frame(1);
            let on: Vec<_> = post.stops.iter().map(|s| s.object).collect();
            assert_eq!((post.faults.len(), on), (0, vec![bad]), "{go}");
            let good = all.iter().filter(|&&o| o != bad);
            let seen: Vec<u32> = good.map(|&o| u32s(&w.row("Fuse", o).unwrap())[1]).collect();
            assert_eq!(seen, (0..8).collect::<Vec<_>>(), "{go}: as if there were only these eight");
        }
    });
}

/// A script that never ends on many objects uses up the step, and stops everywhere: else it would take every script's
/// next steps too.
#[test]
fn a_script_that_never_ends_on_many_objects_stops_everywhere() {
    big_stack(|| {
        for (loops, everywhere) in [(1, false), (8, true)] {
            let settings = RunSettings { fuel_per_step: 8_000_000, fuel_per_call: 2_000_000, ..RunSettings::default() };
            let mut w = World::new(settings);
            for n in 1..=loops {
                w.object(n, &[("Trouble", trouble(3, ObjectId::NONE))]);
            }
            w.object(100, &[("Trouble", trouble(0, ObjectId::NONE))]);
            let (_, post) = w.frame(1);
            assert_eq!(post.faults.len(), everywhere as usize, "{loops}: {post:?}");
            assert!(post.failures().iter().all(|f| matches!(f.fault, Fault::Fuel { .. })), "{post:?}");
            assert!(post.work <= 14_000_000, "the budget, and what failures may use besides");
        }
    });
}

#[test]
fn a_script_destroys_only_objects_carrying_its_tag() {
    big_stack(|| {
        // An object with no component of the script.
        let mut w = World::new(RunSettings::default());
        let foreign = ObjectId::from_u128(50);
        w.store.create(foreign).unwrap();
        w.object(1, &[("Trouble", trouble(5, foreign))]);
        let (_, post) = w.frame(1);
        assert!(matches!(post.failures()[0].fault, Fault::BadCommand(_)), "{post:?}");
        assert!(w.store.exists(foreign));

        // The hole the coordinator named: an object given one of the script's components, as an edit
        // could, but not the script's tag, is not the script's to destroy.
        let mut w = World::new(RunSettings::default());
        let theirs = w.untagged(60, &[("Counter", counter(0, 1))]);
        w.object(1, &[("Trouble", trouble(5, theirs))]);
        let (_, post) = w.frame(1);
        assert!(matches!(post.failures()[0].fault, Fault::BadCommand(_)), "{post:?}");
        assert!(w.store.exists(theirs));

        // An object the script is attached to (it carries the tag), though the script did not create it, is
        // (coordinator: the destroy right is the tag; attaching needs the object's edit right).
        let mut w = World::new(RunSettings::default());
        let attached = w.object(70, &[("Counter", counter(0, 1))]);
        w.object(1, &[("Trouble", trouble(5, attached))]);
        let (_, post) = w.frame(1);
        assert!(post.failures().is_empty(), "{post:?}");
        assert_eq!(post.destroyed, [attached]);
        assert!(!w.store.exists(attached));
    });
}

#[test]
fn only_objects_carrying_the_tag_run_the_script_and_detaching_keeps_their_rows() {
    big_stack(|| {
        // Three objects with a Counter: 1 and 3 carry the tag, 2 does not. Then 3 is detached (its tag removed).
        let mut w = World::new(RunSettings::default());
        let a = w.object(1, &[("Counter", counter(0, 1))]);
        let b = w.untagged(2, &[("Counter", counter(0, 1))]);
        let c = w.object(3, &[("Counter", counter(0, 1))]);
        let c_id = w.id("Counter");
        let (pre, _) = w.frame(1);
        assert_eq!(pre.written, vec![(c_id, a), (c_id, c)]);
        assert_eq!(u32s(&w.row("Counter", b).unwrap()), [0, 1]);
        w.store.remove_raw(TAG, c).unwrap();
        let (pre, _) = w.frame(2);
        assert_eq!(pre.written, vec![(c_id, a)]);
        assert_eq!(u32s(&w.row("Counter", a).unwrap()), [2, 1]);
        assert_eq!(u32s(&w.row("Counter", c).unwrap()), [1, 1], "a detached object keeps its rows");
    });
}

#[test]
fn what_a_script_creates_carries_its_tag() {
    big_stack(|| {
        let mut w = World::new(RunSettings::default());
        let sp = w.object(1, &[("Spawner", le(&[1, 0], &[4, 4]))]);
        let (pre, _) = w.frame(1);
        let child = ObjectId::spawned(w.line, sp, Frame(1), 0);
        assert_eq!(pre.created, [(child, sp)]);
        assert_eq!(w.store.get_raw(TAG, child), Some(&[][..]));
    });
}

#[test]
fn a_held_spawn_is_not_destroyed() {
    big_stack(|| {
        let mut w = World::new(RunSettings::default());
        let sp = w.object(1, &[("Spawner", le(&[1, 0], &[4, 4]))]);
        w.frame(1);
        let child = ObjectId::spawned(w.line, sp, Frame(1), 0);
        w.frame(2);
        // Due for reaping at frame 3, but held: refused, not a fault, and the child stays.
        let (_, post) = w.frame_guarded(3, &[child]);
        assert!(post.failures().is_empty(), "{post:?}");
        assert_eq!(post.refused, [(child, Refused::Guarded(child))]);
        assert!(w.store.exists(child));
        // Released, it goes at the next frame.
        let (_, post) = w.frame(4);
        assert_eq!(post.destroyed, [child]);
    });
}

#[test]
fn destroying_a_spawn_orphans_what_others_put_beneath_it() {
    big_stack(|| {
        let mut w = World::new(RunSettings::default());
        let sp = w.object(1, &[("Spawner", le(&[1, 0], &[4, 4]))]);
        w.frame(1);
        let child = ObjectId::spawned(w.line, sp, Frame(1), 0);
        // Someone's add-on under the spawn, with its own child.
        let addon = ObjectId::from_u128(70);
        let inner = ObjectId::from_u128(71);
        w.store.create(addon).unwrap();
        w.store.create(inner).unwrap();
        w.store.set_parent(addon, Some(child), None).unwrap();
        w.store.set_parent(inner, Some(addon), None).unwrap();
        w.frame(2);
        let (_, post) = w.frame(3);
        assert!(post.failures().is_empty(), "{post:?}");
        assert_eq!((post.destroyed.as_slice(), post.orphaned.as_slice()), ([child].as_slice(), [addon].as_slice()));
        assert!(!w.store.exists(child));
        assert_eq!((w.store.parent(addon), w.store.parent(inner)), (None, Some(addon)));
    });
}

#[test]
fn a_fault_while_applying_discards_the_rows_written_before_it() {
    big_stack(|| {
        // `spawn` writes its Spawner row, then creates. The create fails because an object already has the id pe-core
        // derives for it, as a world limit could make it fail: the row written first must go too (3.6;
        // design-reviewer).
        let mut w = World::new(RunSettings::default());
        let sp = w.object(1, &[("Spawner", le(&[3, 0], &[4, 4]))]);
        let squatter = ObjectId::spawned(w.line, sp, Frame(1), 0);
        w.store.create(squatter).unwrap();
        let (hash, row) = (w.store.state_hash(), w.row("Spawner", sp));
        let (pre, _) = w.frame(1);
        assert_eq!(pre.failures().len(), 1, "{pre:?}");
        assert!(matches!(&pre.failures()[0].fault, Fault::Other(m) if m.starts_with("create")), "{pre:?}");
        assert_eq!(pre.failures()[0].system, "spawn");
        assert_eq!(w.row("Spawner", sp), row, "the row written before the failed create is discarded");
        // All it wrote is the mark that it is stopped there (3.6).
        let stopped = w.id("pe.stopped");
        assert_eq!(pre.written, [(stopped, sp)]);
        assert!(pre.created.is_empty() && pre.events.is_empty(), "{pre:?}");
        let mut objects = vec![sp, squatter];
        objects.sort();
        assert!(w.store.objects().eq(objects), "nothing created");
        w.store.set_frame(Frame(0));
        w.store.remove_raw(stopped, sp).unwrap();
        assert_eq!(w.store.state_hash(), hash);
    });
}

#[test]
fn a_destroy_the_world_refuses_leaves_the_orphans_where_they_were() {
    big_stack(|| {
        let mut w = World::new(RunSettings::default());
        let sp = w.object(1, &[("Spawner", le(&[1, 0], &[4, 4]))]);
        w.frame(1);
        let child = ObjectId::spawned(w.line, sp, Frame(1), 0);
        let addon = ObjectId::from_u128(70);
        w.store.create(addon).unwrap();
        w.store.set_parent(addon, Some(child), None).unwrap();
        w.frame(2);
        // Due at frame 3; the world's own destroy refuses it.
        w.store.set_frame(Frame(3));
        let none = BTreeSet::new();
        let mut refuse = |_: &mut SimStore, o: ObjectId| Err(pe_core::Error::UnknownObject(o));
        for stage in [Stage::PrePhysics, Stage::PostPhysics] {
            let mut ctx = StageCtx::new(w.line, 60, stage, &none);
            ctx.destroy = Some(&mut refuse);
            let r = w.logic.run_stage(&mut w.store, &mut ctx);
            assert!(r.failures().is_empty(), "{r:?}");
            if stage == Stage::PostPhysics {
                assert!(matches!(r.refused.as_slice(), [(c, Refused::World(_))] if *c == child), "{r:?}");
                assert!(r.destroyed.is_empty() && r.orphaned.is_empty(), "{r:?}");
            }
        }
        // The add-on was not made a root: the refusal undid the orphaning with it.
        assert!(w.store.exists(child));
        assert_eq!(w.store.parent(addon), Some(child));
    });
}

/// What a script touched is named only for who asks, and asking changes nothing else.
#[test]
fn touches_are_reported_only_where_asked_for() {
    big_stack(|| {
        let run = |touches: bool| {
            let mut w = World::new(RunSettings::default());
            let o = w.object(1, &[("Counter", counter(1, 1)), ("Doubled", le(&[2], &[8]))]);
            w.store.set_frame(Frame(1));
            let none = BTreeSet::new();
            let mut ctx = StageCtx::new(w.line, 60, Stage::PrePhysics, &none);
            ctx.touches = touches;
            let r = w.logic.run_stage(&mut w.store, &mut ctx);
            assert!(!r.written.is_empty() && r.failures().is_empty(), "{r:?}");
            (r.touches.len(), r.written, r.fuel, w.row("Counter", o), w.row("Doubled", o))
        };
        let (on, off) = (run(true), run(false));
        assert_eq!((on.0, off.0), (1, 0));
        assert_eq!((on.1, on.2, on.3, on.4), (off.1, off.2, off.3, off.4));
    });
}

#[test]
fn a_column_a_script_declared_read_is_copied_in_again_whatever_it_wrote_there() {
    big_stack(|| {
        // `sneak` declares Sneak read and writes 999 into it anyway; `peek`, next in the stage over the same objects,
        // must see the store's row. Before the fix the skip trusted the read column and `peek` saw 999.
        let mut w = World::new(RunSettings::default());
        let o = w.object(1, &[("Sneak", le(&[5], &[4])), ("Peeked", le(&[0], &[4]))]);
        let (pre, _) = w.frame(1);
        assert!(pre.failures().is_empty(), "{pre:?}");
        assert_eq!(u32s(&w.row("Sneak", o).unwrap()), [5], "a write to a read column is never applied");
        assert_eq!(u32s(&w.row("Peeked", o).unwrap()), [5], "peek saw the store's row, not the forged write");
    });
}

#[test]
fn the_write_back_finds_exactly_the_changed_rows_in_runs_and_gaps() {
    big_stack(|| {
        // 1000 objects whose counter steps by 0, but for two: only their rows change, though the 256-byte blocks
        // around them hold many unchanged rows (column_raw, N12).
        let mut w = World::new(RunSettings::default());
        for k in 1..=1000u128 {
            let step = if k == 500 || k == 777 { 1 } else { 0 };
            if k == 3 {
                // A gap in the first rows: `double`'s first batch is not one run of the Counter column.
                w.object(k, &[("Counter", counter(7, step))]);
            } else {
                w.object(k, &[("Counter", counter(7, step)), ("Doubled", le(&[14], &[8]))]);
            }
        }
        // A gap: objects with a Counter and no Doubled, so `double`'s batch is not one run of the Counter column.
        for k in [2000u128, 2002] {
            w.object(k, &[("Counter", counter(1, 1))]);
        }
        w.object(2001, &[("Counter", counter(3, 0)), ("Doubled", le(&[0], &[8]))]);
        let (pre, _) = w.frame(1);
        assert!(pre.failures().is_empty(), "{pre:?}");
        let c = w.id("Counter");
        let d = w.id("Doubled");
        let o = ObjectId::from_u128;
        let mut want =
            vec![(c, o(500)), (c, o(777)), (c, o(2000)), (c, o(2002)), (d, o(500)), (d, o(777)), (d, o(2001))];
        let mut got = pre.written.clone();
        want.sort();
        got.sort();
        assert_eq!(got, want);
        assert_eq!(u64s(&w.row("Doubled", o(2001)).unwrap()), [6]);
        assert_eq!(u32s(&w.row("Counter", o(2002)).unwrap()), [2, 1]);
        assert_eq!(w.row("Doubled", o(2000)), None);
        assert_eq!(w.row("Doubled", o(3)), None);
        assert_eq!(u64s(&w.row("Doubled", o(4)).unwrap()), [14]);
    });
}

#[test]
fn a_change_only_in_the_tail_of_a_row_that_straddles_a_block_is_written() {
    big_stack(|| {
        // Wide rows are 24 bytes: row 10 holds bytes 240..264 of the batch's column, across the first 256-byte
        // boundary, and its `tail` (bytes 256..264) is the only change: block 0 compares equal, block 1 does not
        // (shader-reviewer on 569cf551).
        let mut w = World::new(RunSettings::default());
        for k in 1..=40u128 {
            let flag = u64::from(k == 11);
            w.object(k, &[("Wide", le(&[flag, 5, 0], &[8, 8, 8]))]);
        }
        let (_, post) = w.frame(1);
        assert!(post.failures().is_empty(), "{post:?}");
        let o = ObjectId::from_u128;
        assert_eq!(post.written, vec![(w.id("Wide"), o(11))]);
        assert_eq!(u64s(&w.row("Wide", o(11)).unwrap()), [1, 5, 1]);
        assert_eq!(u64s(&w.row("Wide", o(12)).unwrap()), [0, 5, 0]);
    });
}

#[test]
fn finding_rows_is_one_merge_walk_per_column_per_call_whatever_the_batches() {
    big_stack(|| {
        // Enough objects for several batches of `count` and `double`. Linear: `count` joins Counter and the tag (2 N)
        // and asks Counter for rows (N); `double` joins Counter, Doubled and the tag (3 N) and asks two columns
        // for rows (2 N): 8 N steps. A walk per batch from row 0 adds about N (B - 1) / 2 steps per column
        // (shader-reviewer on 569cf551).
        const N: u128 = 6000;
        let mut w = World::new(RunSettings::default());
        for k in 1..=N {
            w.object(k, &[("Counter", counter(1, 1)), ("Doubled", le(&[2], &[8]))]);
        }
        let (pre, _) = w.frame(1);
        assert!(pre.failures().is_empty(), "{pre:?}");
        assert!(pre.batches >= 6, "want several batches per system: {}", pre.batches);
        assert!(pre.join_steps <= 8 * N as u64, "{} steps for {N} objects", pre.join_steps);
        assert_eq!(u64s(&w.row("Doubled", ObjectId::from_u128(N)).unwrap()), [4]);
    });
}

#[test]
fn a_hold_on_an_orphan_does_not_stop_the_destroy_and_removed_lists_what_went() {
    big_stack(|| {
        // Under the spawn: `kid` (tagged, removed with it) and someone's `addon` (untagged, orphaned) holding
        // `inner` (tagged, but under the add-on, so it stays with it). Holds on the add-on and on `inner` do not stop
        // the destroy (world-model.md 9.2a, @design-reviewer); a hold on `kid` does.
        let build = |w: &mut World| {
            let sp = w.object(1, &[("Spawner", le(&[1, 0], &[4, 4]))]);
            w.frame(1);
            let child = ObjectId::spawned(w.line, sp, Frame(1), 0);
            let kid = w.object(80, &[]);
            let addon = w.untagged(81, &[]);
            let inner = w.object(82, &[]);
            w.store.set_parent(kid, Some(child), None).unwrap();
            w.store.set_parent(addon, Some(child), None).unwrap();
            w.store.set_parent(inner, Some(addon), None).unwrap();
            w.frame(2);
            (child, kid, addon, inner)
        };
        let mut w = World::new(RunSettings::default());
        let (child, kid, addon, inner) = build(&mut w);
        let (_, post) = w.frame_guarded(3, &[addon, inner]);
        assert!(post.failures().is_empty() && post.refused.is_empty(), "{post:?}");
        assert_eq!(post.destroyed, [child]);
        let mut removed = post.removed.clone();
        removed.sort();
        let mut want = vec![child, kid];
        want.sort();
        assert_eq!(removed, want);
        assert_eq!(post.orphaned, [addon]);
        assert!(w.store.exists(inner) && w.store.parent(inner) == Some(addon));

        let mut w = World::new(RunSettings::default());
        let (child, kid, _, _) = build(&mut w);
        let (_, post) = w.frame_guarded(3, &[kid]);
        assert_eq!(post.refused, [(child, Refused::Guarded(kid))]);
        assert!(post.removed.is_empty() && w.store.exists(child));
    });
}

#[test]
fn a_script_writes_an_engine_component_only_where_it_is_attached() {
    big_stack(|| {
        let mut w = World::new(RunSettings::default());
        let lamp = w.object(1, &[]);
        w.store.insert_raw(LIGHT, lamp, &light(1.0)).unwrap();
        let other = w.untagged(2, &[]);
        w.store.insert_raw(LIGHT, other, &light(1.0)).unwrap();
        let (_, post) = w.frame_checked(1, Arc::new(|_, _, _| Ok(())));
        assert!(post.failures().is_empty(), "{post:?}");
        assert_eq!(post.written, vec![(LIGHT, lamp)]);
        assert_eq!(intensity(w.store.get_raw(LIGHT, lamp).unwrap()), 2.0);
        assert_eq!(intensity(w.store.get_raw(LIGHT, other).unwrap()), 1.0);
    });
}

#[test]
fn an_engine_row_the_world_refuses_faults_the_call() {
    big_stack(|| {
        // The world's check (pe-world's edit rules in the engine) refuses intensities above 1.5: the call faults with
        // its reason, nothing is clamped, and the row keeps its value (coordinator).
        let mut w = World::new(RunSettings::default());
        let lamp = w.object(1, &[]);
        w.store.insert_raw(LIGHT, lamp, &light(1.0)).unwrap();
        let check = |c: ComponentId, _: ObjectId, row: &[u8]| {
            if c == LIGHT && intensity(row) > 1.5 { Err("intensity".to_string()) } else { Ok(()) }
        };
        let (_, post) = w.frame_checked(1, Arc::new(check));
        assert_eq!(post.failures().len(), 1, "{post:?}");
        assert_eq!(
            post.failures()[0].fault,
            Fault::InvalidRow { component: "Light".into(), field: "intensity".into() }
        );
        assert_eq!(intensity(w.store.get_raw(LIGHT, lamp).unwrap()), 1.0);
    });
}

#[test]
fn a_create_of_an_engine_component_is_refused() {
    big_stack(|| {
        let mut w = World::new(RunSettings::default());
        w.object(1, &[("Beacon", le(&[1], &[4]))]);
        let (_, post) = w.frame(1);
        assert!(matches!(&post.failures()[0].fault, Fault::BadCommand(m) if m.contains("engine")), "{post:?}");
        assert!(post.created.is_empty());
    });
}

#[test]
fn binding_checks_the_engine_table_and_the_layout() {
    // The table leaves `pe.Light` out, forbids writing it, or the registry holds another layout under its id.
    let s = Settings::default();
    let e = runtime::engine(&s).unwrap();
    let try_bind = |engine: &[EngineComponent<'_>], light_desc: ComponentDesc| {
        let script = Script::load(&e, s, tally()).unwrap();
        let m = run::read_manifest(&script).unwrap();
        let own: Vec<_> = m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)).cloned().collect();
        let ids: Vec<ComponentId> =
            (0..own.len()).map(|k| ComponentId(ComponentId::FIRST_USER + 100 + k as u128)).collect();
        let mut registry = Registry::new();
        registry.register(tag_desc()).unwrap();
        registry.register_engine(light_desc).unwrap();
        for (c, &id) in own.iter().zip(&ids) {
            registry.register(run::component_desc(c, id).unwrap()).unwrap();
        }
        Loaded::bind(KEY, script, m, &ids, TAG, engine, &registry).err().map(|e| e.to_string())
    };
    let real = <pe_world::components::Light as pe_sim::Component>::desc();
    assert_eq!(try_bind(ENGINE, real.clone()), None);
    let none = try_bind(&[], real.clone()).unwrap();
    assert!(none.contains("not an engine component"), "{none}");
    let ro = [
        EngineComponent { name: "pe.Light", id: LIGHT, scripts_may_write: false, tag: None },
        EngineComponent { name: "pe.Transform", id: ComponentId::TRANSFORM, scripts_may_write: true, tag: None },
    ];
    let ro = try_bind(&ro, real).unwrap();
    assert!(ro.contains("may not write pe.Light"), "{ro}");
    let other = ComponentDesc::new(LIGHT, "Light", vec![FieldDesc::new("kind", FieldKind::U32, 0, 8)]).unwrap();
    let other = try_bind(ENGINE, other).unwrap();
    assert!(other.contains("layout differs"), "{other}");
    // The engine's Light with every byte the same but its colour unmarked: the SDK's copy means its floats otherwise,
    // so it does not bind (logic.md 3.2; @engine-architect's Low 2 on colour-r0).
    let unmarked = <pe_world::components::Light as pe_sim::Component>::desc();
    let fields =
        unmarked.fields().iter().map(|f| FieldDesc::new(&f.name, f.kind, f.offset as usize, f.count)).collect();
    let unmarked = ComponentDesc::new(LIGHT, "Light", fields).unwrap();
    assert_eq!(unmarked.size(), <pe_world::components::Light as pe_sim::Component>::desc().size());
    let unmarked = try_bind(ENGINE, unmarked).unwrap();
    assert!(unmarked.contains("layout differs"), "{unmarked}");
}

#[test]
fn the_sdk_engine_components_are_the_engine_layouts() {
    use pe_sdk::component::Component as SdkComponent;
    fn layout<T: SdkComponent>() -> Vec<(String, u8, u32, u32)> {
        T::FIELDS.iter().map(|f| (f.name.to_string(), f.kind as u8, f.offset, f.count)).collect()
    }
    fn engine(d: &ComponentDesc) -> Vec<(String, u8, u32, u32)> {
        // pe-sim's field kinds by name, mapped to the SDK's codes through the runner's own description of each.
        // A stored file's reference is its bytes to a script.
        let words = |k| if k == FieldKind::BlobRef { 5 } else { 1 };
        d.fields().iter().map(|f| (f.name.clone(), sdk_code(f.kind), f.offset, f.count * words(f.kind))).collect()
    }
    fn sdk_code(k: FieldKind) -> u8 {
        use pe_sdk::layout::FieldKind as S;
        (match k {
            FieldKind::U8 => S::U8,
            FieldKind::I8 => S::I8,
            FieldKind::U64 | FieldKind::BlobRef => S::U64,
            FieldKind::ObjectRef => S::ObjectId,
            FieldKind::Bool => S::Bool,
            FieldKind::MemberKey => S::MemberKey,
            FieldKind::Hash => S::Hash,
            FieldKind::U32 => S::U32,
            FieldKind::I64 => S::I64,
            FieldKind::F32 => S::F32,
            FieldKind::F64 => S::F64,
            other => panic!("no SDK kind for {other:?} in these components"),
        }) as u8
    }
    fn check<S: SdkComponent, E: pe_sim::Component>() {
        let desc = E::desc();
        assert_eq!(layout::<S>(), engine(&desc));
        assert_eq!(std::mem::size_of::<S>(), desc.size());
    }
    use pe_sdk::engine as sdk;
    use pe_world::components as world;
    check::<sdk::Light, world::Light>();
    check::<sdk::Transform, pe_sim::Transform>();
    check::<sdk::Hand, world::Hand>();
    check::<sdk::Player, world::Player>();
    check::<sdk::BodyState, world::BodyState>();
    check::<sdk::Renderer, world::Renderer>();
}

#[test]
fn sdk_two_adds_field_kinds_while_sdk_one_manifests_still_decode() {
    use pe_logic::manifest;
    use pe_sdk::component::{Hash as SdkHash, MemberKey, info};

    pe_sdk::component! {
        struct Keys { tag: u8, owner: MemberKey, digest: SdkHash }
    }

    let mut bytes = [0; 1024];
    let len = pe_sdk::manifest::encode(&mut bytes, 1, (0, 256), &[], &[info::<Keys>()], &[]).unwrap();
    let decoded = manifest::decode(&bytes[..len]).unwrap();
    assert_eq!(decoded.sdk, pe_sdk::layout::SDK_VERSION);
    assert_eq!(decoded.components[0].fields[1].offset, 1);
    assert!(manifest::decode(&as_sdk(&bytes[..len], 1)).unwrap_err().to_string().contains("requires SDK 2"));

    let len = pe_sdk::manifest::encode(&mut bytes, 1, (0, 256), &[], &[info::<pe_sdk::engine::Light>()], &[]).unwrap();
    assert_eq!(manifest::decode(&as_sdk(&bytes[..len], 1)).unwrap().sdk, 1);
}

/// An SDK 4 manifest of components only, as an older SDK wrote it: no `uses` count after the header.
fn as_sdk(bytes: &[u8], sdk: u32) -> Vec<u8> {
    let mut old = bytes[..20].to_vec();
    old.extend_from_slice(&bytes[24..]);
    old[8..12].copy_from_slice(&sdk.to_le_bytes());
    old
}

/// Manifest v3 (SDK 3) adds three field lists after each binding's access, and a `prev` byte after each other-object
/// read; an SDK 2 manifest has neither and binds whole components, as it did.
#[test]
fn sdk_three_adds_field_lists_while_sdk_two_systems_bind_whole_components() {
    use pe_logic::manifest::{self, Fields, Grain};
    use pe_sdk::component::info;
    use pe_sdk::manifest::{EVERY_FIELD, Writer};

    // The components part, from the encoder, then one system by hand: `s` writes pe.Light and reads pe.Light of
    // other objects.
    let manifest = |sdk: u32, lists: &[u32], prev: Option<u8>| {
        let mut bytes = vec![0; 1024];
        let len =
            pe_sdk::manifest::encode(&mut bytes, 1, (0, 256), &[], &[info::<pe_sdk::engine::Light>()], &[]).unwrap();
        let mut bytes = as_sdk(&bytes[..len], sdk);
        let mut tail = [0; 256];
        let mut w = Writer::new(&mut tail);
        w.u32(1);
        w.str("s");
        w.u8(1);
        w.u8(0);
        w.u32(1);
        w.str("pe.Light");
        w.u8(1);
        for &x in lists {
            w.u32(x);
        }
        w.u32(1);
        w.str("pe.Light");
        if let Some(p) = prev {
            w.u8(p);
        }
        w.u32(0);
        let n = w.len;
        bytes.truncate(bytes.len() - 4);
        bytes.extend_from_slice(&tail[..n]);
        manifest::decode(&bytes)
    };
    let s = manifest(2, &[], None).unwrap();
    assert_eq!(s.systems[0].grain, [Grain::whole(pe_sdk::layout::Access::Write)]);
    assert_eq!(s.systems[0].prev_other, [false]);
    // Reads field 0, writes field 1, nothing as last step's; the other-object read is `prev`.
    let s = manifest(3, &[1, 0, 1, 1, 0], Some(1)).unwrap();
    let list = |l: &[u32]| Fields::List(l.to_vec());
    assert_eq!(s.systems[0].grain, [Grain { reads: list(&[0]), writes: list(&[1]), prev: list(&[]) }]);
    assert_eq!(s.systems[0].prev_other, [true]);
    assert_eq!(
        manifest(3, &[0, EVERY_FIELD, 0], Some(0)).unwrap().systems[0].grain,
        [Grain::whole(pe_sdk::layout::Access::Write)]
    );
    // Refused: a write binding writing nothing, a field in two lists, out of order, past the component's fields.
    for (lists, why) in [
        (&[EVERY_FIELD, 0, 0][..], "writes no field"),
        (&[1, 1, 1, 1, 0], "named twice"),
        (&[0, 2, 1, 0, 0], "out of order"),
        (&[0, 1, 99, 0], "out of order"),
    ] {
        let e = manifest(3, lists, Some(0)).unwrap_err().to_string();
        assert!(e.contains(why), "{lists:?}: {e}");
    }
}

#[test]
fn an_engine_row_with_no_world_check_faults_the_call() {
    big_stack(|| {
        // Fail closed (shader-reviewer on 53daefdf): a world that forgot `StageCtx::validate` gets a fault, not an
        // unchecked engine row.
        let mut w = World::new(RunSettings::default());
        let lamp = w.object(1, &[]);
        w.store.insert_raw(LIGHT, lamp, &light(1.0)).unwrap();
        let (_, post) = w.frame(1);
        let no_check = |f: &Fault| matches!(f, Fault::InvalidRow { component, field } if component == "Light" && field.contains("no world check"));
        assert!(no_check(&post.failures()[0].fault), "{post:?}");
        assert_eq!(intensity(w.store.get_raw(LIGHT, lamp).unwrap()), 1.0);
    });
}

#[test]
fn an_untagged_object_under_a_surviving_parent_is_not_moved() {
    big_stack(|| {
        // A (tagged, destroyed) > B (untagged) > C (tagged) > D (untagged): only A is removed, B is orphaned, and C
        // and D stay where they are (shader-reviewer on 53daefdf).
        let mut w = World::new(RunSettings::default());
        let a = w.object(90, &[]);
        let b = w.untagged(91, &[]);
        let c = w.object(92, &[]);
        let d = w.untagged(93, &[]);
        w.store.set_parent(b, Some(a), None).unwrap();
        w.store.set_parent(c, Some(b), None).unwrap();
        w.store.set_parent(d, Some(c), None).unwrap();
        w.object(1, &[("Trouble", trouble(5, a))]);
        let (_, post) = w.frame(1);
        assert!(post.failures().is_empty(), "{post:?}");
        assert_eq!((post.removed.as_slice(), post.orphaned.as_slice()), ([a].as_slice(), [b].as_slice()));
        assert_eq!((w.store.parent(b), w.store.parent(c), w.store.parent(d)), (None, Some(b), Some(c)));
    });
}

/// Re-solve step 4's per-script report ([`Touch`]) for the tally script, one stage.
fn touch(touched: &[ObjectId], reads: &[ObjectId]) -> Vec<Touch> {
    let sorted = |v: &[ObjectId]| {
        let mut v = v.to_vec();
        v.sort();
        v.dedup();
        v
    };
    vec![Touch { script: KEY, reads_other: false, touched: sorted(touched), reads: sorted(reads) }]
}

/// The touched set is exactly every system's bound objects plus every object the commands named or changed, over
/// several batches, with creates, an accepted destroy that orphans, a destroy of an object already gone and a refused
/// destroy; the reads are exactly the destroys' subtrees and the targets' ancestors that aren't touched. Red control:
/// without the destroy targets the refused target and the gone one are missing, and this fails.
#[test]
fn the_touch_is_the_bound_objects_and_every_command_target() {
    big_stack(|| {
        let mut w = World::new(RunSettings::default());
        // Bound by `count` and `double`: more than one batch each. With the rest it stays below half of the objects that
        // scripts may bring a world to (4.4); from there on a script that makes any counts as reading the whole world.
        let n = 1900u128;
        let counters: Vec<ObjectId> =
            (1..=n).map(|k| w.object(k, &[("Counter", counter(0, 1)), ("Doubled", le(&[0], &[8]))])).collect();
        // Not attached to the script: never touched.
        w.untagged(9000, &[("Counter", counter(0, 1))]);
        let sp = w.object(9001, &[("Spawner", le(&[2, 0], &[4, 4]))]);
        // `trouble` destroys v, which sits under an untagged root r and has an untagged child u: u is orphaned, r is
        // read (an orphan keeps its world pose).
        let r = w.untagged(9010, &[]);
        let v = w.object(9011, &[]);
        let u = w.untagged(9012, &[]);
        w.store.set_parent(v, Some(r), None).unwrap();
        w.store.set_parent(u, Some(v), None).unwrap();
        let t1 = w.object(9002, &[("Trouble", trouble(5, v))]);
        // And it destroys h, which the guard holds: refused, its tagged child h2 read but not touched.
        let h = w.object(9020, &[]);
        let h2 = w.object(9021, &[]);
        w.store.set_parent(h2, Some(h), None).unwrap();
        let t2 = w.object(9003, &[("Trouble", trouble(5, h))]);

        let (pre, post) = w.frame_guarded(1, &[h]);
        assert!(pre.failures().is_empty() && post.failures().is_empty(), "{:?} {:?}", pre.failures(), post.failures());
        assert!(pre.batches > 3, "batches {}", pre.batches);
        let c1 = ObjectId::spawned(w.line, sp, Frame(1), 0);
        assert_eq!(pre.created, [(c1, sp)]);
        let mut want: Vec<ObjectId> = counters.clone();
        want.extend([sp, c1]);
        assert_eq!(pre.touches, touch(&want, &[]));
        assert_eq!((post.removed.as_slice(), post.orphaned.as_slice()), ([v].as_slice(), [u].as_slice()));
        assert!(matches!(post.refused.as_slice(), [(x, Refused::Guarded(g))] if *x == h && *g == h));
        // `reap` binds c1 (born this frame, reaped at frame 3); `trouble` binds t1 and t2.
        assert_eq!(post.touches, touch(&[c1, t1, t2, v, u, h], &[r, h2]));
        // Bytes per frame at 1,900 bound objects (re-solve step 4's record).
        let bytes: usize =
            (pre.touches.iter().chain(&post.touches)).map(|t| 16 * (t.touched.len() + t.reads.len())).sum();
        eprintln!("touch record: {bytes} bytes for frame 1 ({} objects)", n);

        // Frame 2: v is gone, but still named, so still touched; u is a root now and not reported.
        let (pre, post) = w.frame_guarded(2, &[h]);
        let c2 = ObjectId::spawned(w.line, sp, Frame(2), 0);
        let mut want: Vec<ObjectId> = counters.clone();
        want.extend([sp, c2]);
        assert_eq!(pre.touches, touch(&want, &[]));
        assert!(post.removed.is_empty());
        assert_eq!(post.touches, touch(&[c1, c2, t1, t2, v, h], &[h2]));

        // Frame 3: the spawner is spent and reported (bound) all the same; c1 is reaped, its own target.
        let (pre, post) = w.frame_guarded(3, &[h]);
        assert!(pre.created.is_empty());
        let mut want: Vec<ObjectId> = counters.clone();
        want.push(sp);
        assert_eq!(pre.touches, touch(&want, &[]));
        assert_eq!(post.destroyed, [c1]);
        assert_eq!(post.touches, touch(&[c1, c2, t1, t2, v, h], &[h2]));
    });
}

/// A script that doesn't run still reports what it is bound to: stopped on an object, that object too; kept faulted by
/// the world, every system's objects. Whether a script is faulted can differ
/// between two histories (re-solve step 4).
#[test]
fn a_faulted_script_still_reports_what_it_is_bound_to() {
    big_stack(|| {
        let mut w = World::new(RunSettings::default());
        let a = w.object(1, &[("Counter", counter(0, 1))]);
        let bad = w.object(2, &[("Trouble", trouble(2, ObjectId::NONE))]);
        // Bound by `widen`, which runs after `trouble` in post-physics.
        let wide = w.object(3, &[("Wide", le(&[1, 0, 0], &[8, 8, 8]))]);
        let (pre, post) = w.frame(1);
        assert_eq!(pre.touches, touch(&[a], &[]));
        assert_eq!(post.failures().len(), 1);
        assert!(post.written.contains(&(w.id("pe.stopped"), bad)), "{:?}", post.written);
        assert_eq!(u64s(&w.row("Wide", wide).unwrap()), [1, 0, 1], "`widen` ran on the other object");
        assert_eq!(post.touches, touch(&[bad, wide], &[]));

        w.store.set_frame(Frame(2));
        let faulted = BTreeSet::from([KEY]);
        let pre = w.stage(Stage::PrePhysics, &faulted);
        let post = w.stage(Stage::PostPhysics, &faulted);
        assert_eq!((pre.calls, post.calls, pre.join_steps, post.join_steps), (0, 0, 0, 0));
        assert_eq!(pre.touches, touch(&[a], &[]));
        assert_eq!(post.touches, touch(&[bad, wide], &[]));
    });
}

/// A system that declares `reads_other` (`nosy`, Counter) raises its script's flag in the stages where it has bound
/// objects, and only there: under re-solve step 4's M2 rule such a script makes a replay full.
#[test]
fn a_system_that_declares_reads_other_flags_its_script() {
    big_stack(|| {
        let mut w = World::new(RunSettings::default());
        let a = w.object(1, &[("Counter", counter(0, 1))]);
        let (pre, post) = w.frame(1);
        // Nothing carries Nosy yet: no post-physics system is bound, and no flag.
        assert_eq!(pre.touches, touch(&[a], &[]));
        assert_eq!(post.touches, []);
        let n = w.object(2, &[("Nosy", le(&[0], &[4]))]);
        let (pre, post) = w.frame(2);
        assert_eq!(pre.touches, touch(&[a], &[]));
        assert_eq!(post.touches, [Touch { script: KEY, reads_other: true, touched: vec![n], reads: vec![] }]);
    });
}

/// Once the objects scripts made pass half of what the world may hold, another script's objects can decide whether this
/// one's create goes ahead, so a script that makes any reads beyond what it is bound to (3.5a).
#[test]
fn near_the_worlds_limit_a_script_that_makes_objects_reads_the_world() {
    big_stack(|| {
        let half = pe_world::script::MAX_SCRIPT_OBJECTS / 2;
        for (tagged, reads) in [(half - 1, false), (half, true)] {
            let mut w = World::new(RunSettings::default());
            w.object(1, &[("Spawner", le(&[1, 0], &[4, 4]))]);
            for n in 1..tagged {
                w.object(1_000 + u128::from(n), &[]);
            }
            let (pre, _) = w.frame(1);
            assert_eq!(pre.created.len(), 1);
            assert_eq!(pre.touches[0].reads_other, reads, "with {tagged} objects");
        }
    });
}

/// What two systems cost a step on 10,000 objects, one that changes its row and one that reads it and writes another. It
/// prints; run it alone, in release.
#[test]
#[ignore = "a measurement, not a check"]
fn cost_of_systems_on_10_000_objects() {
    big_stack(|| {
        for stopped in [0, 1, 1_000] {
            let mut w = World::new(RunSettings { fuel_per_call: u64::MAX / 4, ..RunSettings::default() });
            for k in 1..=10_000 {
                let o = w.object(k, &[("Counter", counter(1, 1)), ("Doubled", le(&[2], &[8]))]);
                if k <= stopped {
                    w.store.insert_raw(w.id("pe.stopped"), o, &[0; 16]).unwrap();
                }
            }
            let mut ms = Vec::new();
            for f in 1..=240 {
                let t = std::time::Instant::now();
                let (pre, post) = w.frame(f);
                ms.push(t.elapsed().as_secs_f64() * 1e3);
                assert!(pre.failures().is_empty() && post.failures().is_empty(), "{pre:?}");
            }
            ms.sort_by(f64::total_cmp);
            println!("10,000 objects, stopped on {stopped}: median {:.3} ms, p95 {:.3} ms a step", ms[120], ms[228]);
        }
    });
}

/// In a domain that was closed and opened again, a script is told the domain's own step and draws by it, so it doesn't
/// draw the numbers of the first session again. The ids of what it makes still come from this session's frame and line.
/// Red: the frame of this session.
#[test]
fn a_script_counts_on_where_its_domain_was_closed() {
    big_stack(|| {
        let run = |before: u64, frame: u64| {
            let mut w = World::new(RunSettings::default());
            let sp = w.object(1, &[("Spawner", le(&[1, 0], &[4, 4]))]);
            let d = w.object(2, &[("Dice", vec![0; 16])]);
            w.store.set_frame(Frame(frame));
            let none = BTreeSet::new();
            let mut made = Vec::new();
            for stage in [Stage::PrePhysics, Stage::PostPhysics] {
                let mut ctx = StageCtx::new(w.line, 60, stage, &none);
                ctx.steps_before = before;
                let r = w.logic.run_stage(&mut w.store, &mut ctx);
                assert!(r.failures().is_empty(), "{:?}", r.failures());
                made.extend(r.created);
            }
            assert_eq!(made, [(ObjectId::spawned(w.line, sp, Frame(frame), 0), sp)]);
            let born = u64::from_le_bytes(w.row("Child", made[0].0).unwrap()[16..24].try_into().unwrap());
            (born, w.row("Dice", d).unwrap())
        };
        let (first, later, again) = (run(0, 4), run(1_000, 4), run(0, 1_004));
        assert_eq!((first.0, later.0), (4, 1_004));
        assert_ne!(first.1, later.1);
        assert_eq!(later, again, "by the step alone");
    });
}
