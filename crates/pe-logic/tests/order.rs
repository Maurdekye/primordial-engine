//! The order within a frame (logic.md 3.5), with `tests/scripts/order`: under the field graph a reader runs after its
//! writer whatever their places in the manifest, two scripts writing one field run oldest first so the younger's write
//! stands, and the old rule (`Rule::KeyThenIndex`) still runs as before.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use pe_core::{Frame, Hash, LineId, ObjectId};
use pe_logic::run::{self, EngineComponent, Loaded, Logic, Rule, RunSettings, StageCtx};
use pe_logic::runtime::{self, Script, Settings};
use pe_sdk::layout::Stage;
use pe_sim::{ComponentDesc, ComponentId, Registry, SimStore};

const LIGHT: ComponentId = pe_world::components::ids::LIGHT;
const ENGINE: &[EngineComponent<'static>] = &[EngineComponent { name: "pe.Light", id: LIGHT, scripts_may_write: true }];

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let s = Settings::default();
    std::thread::Builder::new().stack_size(s.thread_stack()).spawn(f).unwrap().join().unwrap();
}

fn wasm() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("scripts").join("order");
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

/// One copy of the script: its key, tag and own component ids (Source, Seen, Mark, and the one for its stops).
struct Copy {
    key: Hash,
    tag: ComponentId,
    ids: [ComponentId; 4],
}

impl Copy {
    fn new(k: u8) -> Copy {
        let base = ComponentId::FIRST_USER + 1000 * k as u128;
        Copy { key: Hash([k; 32]), tag: ComponentId(base), ids: [1, 2, 3, 4].map(|k| ComponentId(base + k)) }
    }
}

/// A store with `copies` registered and an object carrying every copy's tag and rows, and a Light.
fn world(copies: &[&Copy], rule: Rule, born: &[u64]) -> (SimStore, Logic, ObjectId) {
    let s = Settings::default();
    let e = runtime::engine(&s).unwrap();
    let mut registry = Registry::new();
    registry.register_type::<pe_world::components::Light>().unwrap();
    let m = run::read_manifest(&Script::load(&e, s, wasm()).unwrap()).unwrap();
    let own: Vec<_> = m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)).cloned().collect();
    for c in copies {
        registry.register(ComponentDesc::new(c.tag, "pe.tag", Vec::new()).unwrap()).unwrap();
        for (d, &id) in own.iter().zip(&c.ids) {
            registry.register(run::component_desc(d, id).unwrap()).unwrap();
        }
    }
    let mut store = SimStore::new(Arc::new(registry), 0x5eed);
    let o = ObjectId::from_u128(1);
    store.create(o).unwrap();
    store.insert_raw(LIGHT, o, &light(0.0)).unwrap();
    let mut logic = Logic::new(RunSettings { order: rule, ..RunSettings::default() });
    for (i, c) in copies.iter().enumerate() {
        store.insert_raw(c.tag, o, &[]).unwrap();
        store.insert_raw(c.ids[0], o, &0u32.to_le_bytes()).unwrap();
        store.insert_raw(c.ids[1], o, &0u32.to_le_bytes()).unwrap();
        store.insert_raw(c.ids[2], o, &(10.0 * (i + 1) as f32).to_le_bytes()).unwrap();
        let script = Script::load(&e, s, wasm()).unwrap();
        let m = run::read_manifest(&script).unwrap();
        let mut l = Loaded::bind(c.key, script, m, &c.ids, c.tag, ENGINE, store.registry()).unwrap();
        l.set_born(Frame(born[i]));
        logic.insert(l);
    }
    (store, logic, o)
}

/// A `Light` row: kind, intensity, range, colour, inner and outer angle.
fn light(intensity: f32) -> Vec<u8> {
    let mut b = 0u32.to_le_bytes().to_vec();
    for v in [intensity, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0] {
        b.extend_from_slice(&f32::to_le_bytes(v));
    }
    b
}

fn frame(store: &mut SimStore, logic: &mut Logic, f: u64) {
    store.set_frame(Frame(f));
    let none = BTreeSet::new();
    let ok: run::Validate = Arc::new(|_, _, _| Ok(()));
    for stage in [Stage::PrePhysics, Stage::PostPhysics] {
        let mut ctx = StageCtx::new(LineId::origin(), 60, stage, &none);
        ctx.validate = Some(Arc::clone(&ok));
        let r = logic.run_stage(store, &mut ctx);
        assert!(r.failures().is_empty(), "{:?}", r.failures());
    }
}

fn u32_of(store: &SimStore, c: ComponentId, o: ObjectId) -> u32 {
    u32::from_le_bytes(store.get_raw(c, o).unwrap()[..4].try_into().unwrap())
}

fn intensity(store: &SimStore, o: ObjectId) -> f32 {
    f32::from_le_bytes(store.get_raw(LIGHT, o).unwrap()[4..8].try_into().unwrap())
}

/// `look` (system 0) reads Source, which `bump` (system 1) writes. The field graph runs `bump` first, so `look` sees
/// this frame's count; the old rule runs `look` first, one frame behind. Nothing is a cycle, so nothing breaks.
#[test]
fn a_reader_sees_this_frames_write_whatever_its_place_in_the_manifest() {
    big_stack(|| {
        let a = Copy::new(1);
        for (rule, behind) in [(Rule::FieldGraph, 0), (Rule::KeyThenIndex, 1)] {
            let (mut store, mut logic, o) = world(&[&a], rule, &[0]);
            for f in 1..=3 {
                frame(&mut store, &mut logic, f);
                assert_eq!(u32_of(&store, a.ids[0], o), f as u32, "{rule:?}: the count");
                assert_eq!(u32_of(&store, a.ids[1], o), f as u32 - behind, "{rule:?}: what look saw");
            }
            match rule {
                Rule::FieldGraph => {
                    let order = logic.order().expect("computed at the first frame");
                    assert_eq!(order.pre, vec![(a.key, 1), (a.key, 0), (a.key, 2)], "bump, look, glow");
                    assert!(order.post.is_empty() && order.breaks.is_empty(), "{order:?}");
                }
                Rule::KeyThenIndex => assert!(logic.order().is_none()),
            }
        }
    });
}

/// Two copies of the script on one object both write its Light. Under the field graph they run oldest first, so the
/// younger copy's write stands, whatever their keys; the old rule runs them by key. An edit (a new born for neither)
/// keeps the order, and the order is the same whichever copy was inserted first.
#[test]
fn two_scripts_writing_one_field_run_oldest_first_and_the_younger_write_stands() {
    big_stack(|| {
        // Copy 9 has the higher key but is older (born 1); copy 2 is younger (born 5). Marks: 10 for the first given,
        // 20 for the second.
        let (old, young) = (Copy::new(9), Copy::new(2));
        let (mut store, mut logic, o) = world(&[&old, &young], Rule::FieldGraph, &[1, 5]);
        frame(&mut store, &mut logic, 1);
        assert_eq!(intensity(&store, o), 20.0, "the younger copy's write stands");
        let (mut store2, mut logic2, o2) = world(&[&young, &old], Rule::FieldGraph, &[5, 1]);
        frame(&mut store2, &mut logic2, 1);
        assert_eq!(intensity(&store2, o2), 10.0, "the same copy wins when given second: its mark is 10 here");
        assert_eq!(logic.order().unwrap().pre, logic2.order().unwrap().pre, "the same order whatever the insert order");
        let (mut store3, mut logic3, o3) = world(&[&old, &young], Rule::KeyThenIndex, &[1, 5]);
        frame(&mut store3, &mut logic3, 1);
        assert_eq!(intensity(&store3, o3), 10.0, "the old rule runs by key: copy 2, then copy 9, whose write stands");
    });
}

/// Replaying a frame after restoring the store gives the same rows (the order is a function of the bound scripts).
#[test]
fn a_replayed_frame_runs_in_the_same_order() {
    big_stack(|| {
        let (a, b) = (Copy::new(3), Copy::new(4));
        let (mut store, mut logic, o) = world(&[&a, &b], Rule::FieldGraph, &[2, 2]);
        frame(&mut store, &mut logic, 1);
        let saved = store.clone();
        frame(&mut store, &mut logic, 2);
        let first = (u32_of(&store, a.ids[1], o), u32_of(&store, b.ids[1], o), intensity(&store, o));
        store = saved;
        frame(&mut store, &mut logic, 2);
        assert_eq!((u32_of(&store, a.ids[1], o), u32_of(&store, b.ids[1], o), intensity(&store, o)), first);
        assert_eq!(first.2, 20.0, "born ties fall back to the asset id: copy 4 runs last");
    });
}

/// The world's pins reach the order by script and system name (3.5). A pin on a read that closes no cycle cuts
/// nothing (`look` still runs after `bump` and sees this frame's count), and one naming no running system is unused;
/// the order reports both, and recomputes when the pins change.
#[test]
fn a_pin_off_any_cycle_cuts_nothing_and_is_reported_unused() {
    big_stack(|| {
        let a = Copy::new(1);
        let (mut store, mut logic, o) = world(&[&a], Rule::FieldGraph, &[0]);
        let pins = [run::CyclePin::cut(a.key, "look", a.ids[0]), run::CyclePin::cut(a.key, "nope", a.ids[0])];
        let none = BTreeSet::new();
        let ok: run::Validate = Arc::new(|_, _, _| Ok(()));
        for f in 1..=2 {
            store.set_frame(Frame(f));
            for stage in [Stage::PrePhysics, Stage::PostPhysics] {
                let mut ctx = StageCtx::new(LineId::origin(), 60, stage, &none);
                ctx.validate = Some(Arc::clone(&ok));
                ctx.pins = if f == 1 { &[] } else { &pins };
                assert!(logic.run_stage(&mut store, &mut ctx).faults.is_empty());
            }
            assert_eq!(u32_of(&store, a.ids[1], o), f as u32, "look saw this frame's count");
        }
        let order = logic.order().unwrap();
        assert_eq!(order.pre, vec![(a.key, 1), (a.key, 0), (a.key, 2)], "bump, look, glow");
        assert!(order.breaks.is_empty(), "{order:?}");
        let uses: Vec<_> = order.pins.iter().map(|(p, u)| (p.system.as_str(), *u)).collect();
        assert_eq!(uses, [("look", pe_logic::order::PinUse::Unused), ("nope", pe_logic::order::PinUse::Unused)]);
    });
}

fn cycle_wasm() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("scripts").join("cycle");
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

/// The `cycle` script bound once on one object, X and Y at 0: the store, the logic, the object, the script's key and
/// the ids of X and Y.
fn cycle_world() -> (SimStore, Logic, ObjectId, Hash, [ComponentId; 2]) {
    let s = Settings::default();
    let e = runtime::engine(&s).unwrap();
    let (key, tag) = (Hash([5; 32]), ComponentId(ComponentId::FIRST_USER + 9000));
    let ids = [ComponentId(tag.0 + 1), ComponentId(tag.0 + 2)];
    let all = [ids[0], ids[1], ComponentId(tag.0 + 3)];
    let mut registry = Registry::new();
    let script = Script::load(&e, s, cycle_wasm()).unwrap();
    let m = run::read_manifest(&script).unwrap();
    registry.register(ComponentDesc::new(tag, "pe.tag", Vec::new()).unwrap()).unwrap();
    for (d, &id) in m.components.iter().zip(&all) {
        registry.register(run::component_desc(d, id).unwrap()).unwrap();
    }
    let mut store = SimStore::new(Arc::new(registry), 0x5eed);
    let o = ObjectId::from_u128(1);
    store.create(o).unwrap();
    store.insert_raw(tag, o, &[]).unwrap();
    for id in ids {
        store.insert_raw(id, o, &0u32.to_le_bytes()).unwrap();
    }
    let mut logic = Logic::new(RunSettings::default());
    let mut l = Loaded::bind(key, script, m, &all, tag, &[], store.registry()).unwrap();
    l.set_born(Frame(0));
    logic.insert(l);
    (store, logic, o, key, ids)
}

/// The object and the ids of X and Y.
type Cyc = (ObjectId, [ComponentId; 2]);

/// Runs frame `f` with these pins; returns (X, Y) after it.
fn cycle_frame(store: &mut SimStore, logic: &mut Logic, f: u64, pins: &[run::CyclePin], at: Cyc) -> (u32, u32) {
    let (o, ids) = at;
    store.set_frame(Frame(f));
    let none = BTreeSet::new();
    let ok: run::Validate = Arc::new(|_, _, _| Ok(()));
    for stage in [Stage::PrePhysics, Stage::PostPhysics] {
        let mut ctx = StageCtx::new(LineId::origin(), 60, stage, &none);
        ctx.validate = Some(Arc::clone(&ok));
        ctx.pins = pins;
        assert!(logic.run_stage(store, &mut ctx).faults.is_empty());
    }
    (u32_of(store, ids[0], o), u32_of(store, ids[1], o))
}

/// @fable-reviewer's M1, part 1: running scripts, asserted from their values. `a` (X = Y + 1) and `b` (Y = 2X) are a
/// cycle. By default `a`, the older system, runs first and reads Y one step late, and `b` sees this step's X. A pin on
/// `b`'s read of X moves the cut: `b` runs first and reads X one step late, and `a` sees this step's Y.
#[test]
fn a_pin_moves_the_break_in_running_scripts() {
    big_stack(|| {
        let (mut store, mut logic, o, key, ids) = cycle_world();
        let mut prev = (0, 0);
        for f in 1..=3 {
            let (x, y) = cycle_frame(&mut store, &mut logic, f, &[], (o, ids));
            assert_eq!((x, y), (prev.1 + 1, 2 * x), "frame {f}, default: a reads last step's Y, b this step's X");
            prev = (x, y);
        }
        assert_eq!(prev, (7, 14));
        let order = logic.order().unwrap();
        assert_eq!(order.pre, vec![(key, 0), (key, 1)], "a, then b");
        let (mut store, mut logic, o, key, ids) = cycle_world();
        let pin = [run::CyclePin::cut(key, "b", ids[0])];
        let mut prev = (0, 0);
        for f in 1..=3 {
            let (x, y) = cycle_frame(&mut store, &mut logic, f, &pin, (o, ids));
            assert_eq!((x, y), (y + 1, 2 * prev.0), "frame {f}, pinned: b reads last step's X, a this step's Y");
            prev = (x, y);
        }
        assert_eq!(prev, (7, 6));
        let order = logic.order().unwrap();
        assert_eq!(order.pre, vec![(key, 1), (key, 0)], "b, then a");
        assert_eq!(order.pins.iter().map(|(_, u)| *u).collect::<Vec<_>>(), [pe_logic::order::PinUse::Cut]);
    });
}

/// @fable-reviewer's M1, part 2: a replay across a pin change. The pin is set at frame 3: frames 1 and 2 run the
/// default order, 3 and 4 the pinned one. Going back to frame 1's state and running again, with the pins in force at
/// each frame, gives the same values at every frame.
#[test]
fn a_replay_across_a_pin_change_gives_the_same_values() {
    big_stack(|| {
        let (mut store, mut logic, o, key, ids) = cycle_world();
        let pin = [run::CyclePin::cut(key, "b", ids[0])];
        let pins_at = |f: u64| if f >= 3 { &pin[..] } else { &[] };
        let mut first = Vec::new();
        let mut saved = None;
        for f in 1..=4 {
            first.push(cycle_frame(&mut store, &mut logic, f, pins_at(f), (o, ids)));
            if f == 1 {
                saved = Some(store.clone());
            }
        }
        // Default at 1 and 2 (X = Y' + 1, Y = 2X); pinned from 3 (Y = 2X', X = Y + 1).
        assert_eq!(first, vec![(1, 2), (3, 6), (7, 6), (15, 14)]);
        let mut store = saved.unwrap();
        let again: Vec<(u32, u32)> =
            (2..=4).map(|f| cycle_frame(&mut store, &mut logic, f, pins_at(f), (o, ids))).collect();
        assert_eq!(again, first[1..]);
    });
}

/// A stopped script never runs, and a machine that met the world after the fault may not have its module. So it takes no
/// place in the order: here a stopped script that reads `Seen` and writes `Mark` would close a cycle over the other's
/// systems, and `look` would run a step late on the machine that has it.
#[test]
fn a_stopped_script_takes_no_place_in_the_order() {
    big_stack(|| {
        let (a, stopped) = (Copy::new(1), Copy::new(2));
        let faulted = BTreeSet::from([stopped.key]);
        let run = |has_module: bool| {
            let (mut store, mut logic, o) = world(&[&a, &stopped], Rule::FieldGraph, &[0, 5]);
            logic.remove(stopped.key);
            if has_module {
                let s = Settings::default();
                let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm()).unwrap();
                let mut m = run::read_manifest(&script).unwrap();
                m.systems.truncate(1);
                let (read, write) = (pe_logic::manifest::Access::Read, pe_logic::manifest::Access::Write);
                m.systems[0].bound = vec![("Seen".into(), read), ("Mark".into(), write)];
                m.systems[0].grain =
                    vec![pe_logic::manifest::Grain::whole(read), pe_logic::manifest::Grain::whole(write)];
                // It binds the running script's components.
                let mut l =
                    Loaded::bind(stopped.key, script, m, &a.ids, stopped.tag, ENGINE, store.registry()).unwrap();
                l.set_born(Frame(5));
                logic.insert(l);
            }
            let mut touched = Vec::new();
            for f in 1..=3 {
                store.set_frame(Frame(f));
                for stage in [Stage::PrePhysics, Stage::PostPhysics] {
                    let mut ctx = StageCtx::new(LineId::origin(), 60, stage, &faulted);
                    ctx.validate = Some(Arc::new(|_, _, _| Ok(())));
                    let r = logic.run_stage(&mut store, &mut ctx);
                    assert!(r.failures().is_empty(), "{:?}", r.failures());
                    touched.extend(r.touches.into_iter().filter(|t| t.script == stopped.key).map(|t| t.touched));
                }
                assert_eq!(u32_of(&store, a.ids[1], o), f as u32, "look sees this step's count ({has_module})");
            }
            (store.checked_state_hash().unwrap(), logic.order().unwrap().pre.clone(), touched)
        };
        let (with, without) = (run(true), run(false));
        assert_eq!((with.0, &with.1), (without.0, &without.1));
        assert_eq!(with.1, vec![(a.key, 1), (a.key, 0), (a.key, 2)], "bump, look, glow");
        // Whether it is stopped can differ between two histories, so what it would run on is still reported.
        assert!(with.2.iter().any(|t| *t == [ObjectId::from_u128(1)]), "{:?}", with.2);
    });
}
