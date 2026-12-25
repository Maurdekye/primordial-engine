//! What scripts aren't given of an engine row (logic.md 3.2), with `tests/scripts/peek`, which reads `pe.BodyState` with a
//! type of its own: the hash of a body's physics state. Two machines that differ only in it give scripts the same.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use pe_core::{Frame, Hash, LineId, ObjectId};
use pe_logic::run::{self, EngineComponent, Loaded, Logic, RunSettings, StageCtx};
use pe_logic::runtime::{self, Script, Settings};
use pe_sdk::layout::Stage;
use pe_sim::{Component, ComponentDesc, ComponentId, Registry, SimStore};
use pe_world::components::BodyState;

const TAG: ComponentId = ComponentId(ComponentId::FIRST_USER + 9);
const OWN: [ComponentId; 2] = [ComponentId(ComponentId::FIRST_USER + 1), ComponentId(ComponentId::FIRST_USER + 2)];
/// Where its link's mark is.
const MARKS: ComponentId = ComponentId(ComponentId::FIRST_USER + 3);
const STOPPED: ComponentId = ComponentId(ComponentId::FIRST_USER + 4);
const ENGINE: &[EngineComponent<'static>] =
    &[EngineComponent { name: "pe.BodyState", id: BodyState::ID, scripts_may_write: false, tag: None }];

/// The script's rows on three bodies after a step, whose hashes are all `hash`.
fn after(wasm: &[u8], hash: u8) -> Vec<Vec<u8>> {
    let s = Settings::default();
    let e = runtime::engine(&s).unwrap();
    let script = Script::load(&e, s, wasm).unwrap_or_else(|e| panic!("{e}"));
    let m = run::read_manifest(&script).unwrap();
    let mut registry = Registry::new();
    registry.register_type::<BodyState>().unwrap();
    registry.register(ComponentDesc::new(TAG, "pe.tag", Vec::new()).unwrap()).unwrap();
    for (c, id) in
        m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)).zip([OWN[0], OWN[1], MARKS, STOPPED])
    {
        registry.register(run::component_desc(c, id).unwrap()).unwrap();
    }
    let mut store = SimStore::new(Arc::new(registry), 5);
    let bodies = [1, 2, 3].map(ObjectId::from_u128);
    for (k, &o) in bodies.iter().enumerate() {
        store.create(o).unwrap();
        store.insert_raw(TAG, o, &[]).unwrap();
        store.insert_raw(OWN[0], o, &[0; 16]).unwrap();
        store.insert_raw(OWN[1], o, &[0; 8]).unwrap();
        let linear = [k as f32 + 1.0, 0.0, 0.0];
        store.insert(o, BodyState { linear, digest: [hash; 32], ..BodyState::default() }).unwrap();
    }
    let mut logic = Logic::new(RunSettings::default());
    let own = [OWN[0], OWN[1], MARKS, STOPPED];
    logic.insert(Loaded::bind(Hash([7; 32]), script, m, &own, TAG, ENGINE, store.registry()).unwrap());
    let none = BTreeSet::new();
    store.set_frame(Frame(1));
    for stage in [Stage::PrePhysics, Stage::PostPhysics] {
        let r = logic.run_stage(&mut store, &mut StageCtx::new(LineId::origin(), 60, stage, &none));
        assert!(r.failures().is_empty(), "{:?}", r.failures());
    }
    bodies.iter().flat_map(|&o| OWN.map(|c| store.get_raw(c, o).unwrap().to_vec())).collect()
}

/// The rest of the row comes through each way: bound, by `ctx.get`, and in a pure link. Red: the row as it is stored.
#[test]
fn a_script_sees_zeros_for_a_bodys_hash_however_it_reads_the_row() {
    let run = || {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/peek");
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
        let tools = pe_logic::build::Toolchain::current().unwrap();
        let wasm = pe_logic::build::build(&tools, &dir, &pe_logic::build::engine_sdk(), &target)
            .unwrap_or_else(|e| panic!("{e}"));
        let f = |x: f32| x.to_le_bytes().to_vec();
        let want: Vec<Vec<u8>> = [1.0, 2.0, 3.0]
            .into_iter()
            .flat_map(|x| [[vec![0; 8], f(x), f(x)].concat(), [vec![0; 4], f(x)].concat()])
            .collect();
        assert_eq!(after(&wasm, 0), want);
        assert_eq!(after(&wasm, 7), want);
    };
    let size = Settings::default().thread_stack();
    std::thread::Builder::new().stack_size(size).spawn(run).unwrap().join().unwrap();
}
