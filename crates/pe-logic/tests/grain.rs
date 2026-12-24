//! Field grain (logic.md 3.5, manifest v3), with `tests/scripts/grain`: systems on different fields of one component
//! form no cycle, a write to a field not marked `mut` faults, a `prev` read runs before the field's writers, and a
//! whole-component use meets a field use.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use pe_core::{Frame, Hash, LineId, ObjectId};
use pe_logic::manifest::{Fields, Grain};
use pe_logic::order::{Node, Physics};
use pe_logic::run::{self, EngineComponent, Loaded, Logic, RunSettings, StageCtx, WHOLE};
use pe_logic::runtime::{self, Fault, Script, Settings};
use pe_sdk::layout::{Access, Stage};
use pe_sim::{ComponentDesc, ComponentId, SimStore};

const KEY: Hash = Hash([7; 32]);
const TAG: ComponentId = ComponentId(ComponentId::FIRST_USER + 1);
const PAIR: ComponentId = ComponentId(ComponentId::FIRST_USER + 2);
const FEED: ComponentId = ComponentId(ComponentId::FIRST_USER + 3);
const WAS: ComponentId = ComponentId(ComponentId::FIRST_USER + 4);
const SNEAKY: ComponentId = ComponentId(ComponentId::FIRST_USER + 5);
const SCAN: ComponentId = ComponentId(ComponentId::FIRST_USER + 6);
const LOOK: ComponentId = ComponentId(ComponentId::FIRST_USER + 7);
const STOPPED: ComponentId = ComponentId(ComponentId::FIRST_USER + 8);
/// The script's own components, in its manifest's order, then the one for its stops.
const IDS: [ComponentId; 7] = [PAIR, FEED, WAS, SNEAKY, SCAN, LOOK, STOPPED];
const ENGINE: &[EngineComponent<'static>] =
    &[EngineComponent { name: "pe.Transform", id: ComponentId::TRANSFORM, scripts_may_write: true }];

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let s = Settings::default();
    std::thread::Builder::new().stack_size(s.thread_stack()).spawn(f).unwrap().join().unwrap();
}

fn wasm() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("scripts").join("grain");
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

fn pair(a: u32, b: u32) -> Vec<u8> {
    [a.to_le_bytes(), b.to_le_bytes()].concat()
}

/// A store with the script bound, and object `o` carrying the tag, Pair (a 0, b 5), Feed 0 and Was 0.
fn world() -> (SimStore, Logic, ObjectId) {
    let s = Settings::default();
    let e = runtime::engine(&s).unwrap();
    let script = Script::load(&e, s, wasm()).unwrap();
    let m = run::read_manifest(&script).unwrap();
    let mut registry = pe_world::components::engine_registry();
    registry.register(ComponentDesc::new(TAG, "pe.tag", Vec::new()).unwrap()).unwrap();
    for (d, &id) in m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)).zip(&IDS) {
        registry.register(run::component_desc(d, id).unwrap()).unwrap();
    }
    let mut store = SimStore::new(Arc::new(registry), 0x5eed);
    let o = ObjectId::from_u128(1);
    store.create(o).unwrap();
    store.insert_raw(TAG, o, &[]).unwrap();
    store.insert_raw(PAIR, o, &pair(0, 5)).unwrap();
    store.insert_raw(FEED, o, &0u32.to_le_bytes()).unwrap();
    store.insert_raw(WAS, o, &0u32.to_le_bytes()).unwrap();
    let mut logic = Logic::new(RunSettings::default());
    let l = Loaded::bind(KEY, script, m, &IDS, TAG, ENGINE, store.registry()).unwrap();
    logic.insert(l);
    (store, logic, o)
}

fn frame(store: &mut SimStore, logic: &mut Logic, f: u64) -> Vec<run::FaultReport> {
    store.set_frame(Frame(f));
    let none = BTreeSet::new();
    let mut faults = Vec::new();
    for stage in [Stage::PrePhysics, Stage::PostPhysics] {
        let mut ctx = StageCtx::new(LineId::origin(), 60, stage, &none);
        faults.extend(logic.run_stage(store, &mut ctx).failures());
    }
    faults
}

fn u32_at(store: &SimStore, c: ComponentId, o: ObjectId, at: usize) -> u32 {
    u32::from_le_bytes(store.get_raw(c, o).unwrap()[at..at + 4].try_into().unwrap())
}

#[test]
fn the_manifest_carries_each_bindings_fields() {
    big_stack(|| {
        let s = Settings::default();
        let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm()).unwrap();
        let m = run::read_manifest(&script).unwrap();
        assert_eq!(m.sdk, pe_sdk::layout::SDK_VERSION);
        let grain = |system: &str| m.systems.iter().find(|x| x.name == system).unwrap().grain.clone();
        let list = |l: &[u32]| Fields::List(l.to_vec());
        let read = |f: Fields| Grain { reads: f, writes: Fields::none(), prev: Fields::none() };
        // put_a: read [f: Feed], write [p: Pair { mut a }].
        assert_eq!(grain("put_a"), [read(Fields::All), Grain { writes: list(&[0]), ..read(Fields::none()) }]);
        // feed: read [p: Pair { b }], write [f: Feed].
        assert_eq!(grain("feed"), [read(list(&[1])), Grain::whole(Access::Write)]);
        // was: read [prev p: Pair { a }].
        assert_eq!(grain("was")[0], Grain { prev: list(&[0]), ..read(Fields::none()) });
        // sneak: write [p: Pair { mut a, b }].
        assert_eq!(grain("sneak")[1], Grain { reads: list(&[1]), writes: list(&[0]), prev: Fields::none() });
    });
}

/// `put_a` (first in the manifest) writes `Pair.a` from `Feed.n`; `feed` writes `Feed.n` from `Pair.b`. At field
/// grain nothing is a cycle: `feed` runs first and `put_a` sees this step's value, so `Pair.a` equals `Feed.n` after
/// every frame. `was` reads `Pair.a` as last step's, so it runs before `put_a` and trails it by one frame.
#[test]
fn systems_on_different_fields_of_one_component_form_no_cycle() {
    big_stack(|| {
        let (mut store, mut logic, o) = world();
        let mut last_a = 0;
        for f in 1..=4 {
            assert!(frame(&mut store, &mut logic, f).is_empty());
            let (a, n) = (u32_at(&store, PAIR, o, 0), u32_at(&store, FEED, o, 0));
            assert_eq!(n, 5 * f as u32, "feed adds b each frame");
            assert_eq!(a, n, "put_a sees this frame's feed");
            assert_eq!(u32_at(&store, WAS, o, 0), last_a, "was sees last frame's a");
            last_a = a;
        }
        let order = logic.order().expect("computed at the first frame");
        assert!(order.breaks.is_empty(), "no cycle at field grain: {order:?}");
        let place = |i: usize| order.pre.iter().position(|&x| x == (KEY, i)).unwrap();
        assert!(place(1) < place(0), "feed before put_a: {order:?}");
        assert!(place(2) < place(0), "was before put_a: {order:?}");
        // `scan` (system 4) has a `reads:` entry, so it reads Transform, which `place` (system 5) writes.
        assert!(place(5) < place(4), "place before scan: {order:?}");
        // `look` (system 6) reads its own Transform now; its only `reads:` entry is `prev`, which doesn't make that
        // read last step's.
        assert!(place(5) < place(6), "place before look: {order:?}");
    });
}

/// `sneak` marks only `Pair.a` written but changes `Pair.b`: the call faults with `InvalidRow`, naming `b`, and the
/// row stays as it was.
#[test]
fn a_write_to_a_field_not_marked_mut_faults() {
    big_stack(|| {
        let (mut store, mut logic, _) = world();
        let s = ObjectId::from_u128(2);
        store.create(s).unwrap();
        store.insert_raw(TAG, s, &[]).unwrap();
        store.insert_raw(PAIR, s, &pair(1, 2)).unwrap();
        store.insert_raw(SNEAKY, s, &0u32.to_le_bytes()).unwrap();
        let faults = frame(&mut store, &mut logic, 1);
        assert!(
            faults
                .iter()
                .any(|r| r.system == "sneak"
                    && r.fault == Fault::InvalidRow { component: "Pair".into(), field: "b".into() }),
            "{faults:?}"
        );
        assert_eq!(store.get_raw(PAIR, s).unwrap(), pair(1, 2).as_slice(), "nothing written");
    });
}

/// A whole-component use (manifests v1 and v2, or a binding without a list) meets a field use: a whole write is a
/// write of every field anyone names, and a whole read reads them all.
#[test]
fn a_whole_component_use_meets_a_field_use() {
    let c = ComponentId(ComponentId::FIRST_USER + 9);
    let node = |key: u32| Node::<(u64, Hash, u32), run::Field>::new((0, KEY, key));
    let mut whole_writer = node(0);
    whole_writer.writes.insert((c, WHOLE));
    let mut field_reader = node(1);
    field_reader.reads.insert((c, 1));
    let mut field_writer = node(2);
    field_writer.writes.insert((c, 0));
    let mut whole_reader = node(3);
    whole_reader.reads.insert((c, WHOLE));
    let mut nodes = [whole_writer, field_reader, field_writer, whole_reader];
    let physics = run::at_field_grain(&mut nodes, &Physics::default());
    assert!(physics.reads.is_empty() && physics.writes.is_empty());
    assert_eq!(nodes[0].writes, BTreeSet::from([(c, WHOLE), (c, 0), (c, 1)]));
    assert_eq!(nodes[3].reads, BTreeSet::from([(c, WHOLE), (c, 0), (c, 1)]));
    assert_eq!(nodes[1].reads, BTreeSet::from([(c, 1)]), "a field use stays as it is");
    let o = pe_logic::order::order(&nodes, &physics);
    let place = |i: usize| o.pre.iter().position(|&x| x == i).unwrap();
    assert!(place(0) < place(1), "the field reader after the whole writer");
    assert!(place(2) < place(3), "the whole reader after the field writer");
    assert!(o.breaks.is_empty(), "{o:?}");
}
