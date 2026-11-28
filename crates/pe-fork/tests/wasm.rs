//! `code.test` end to end with pe-logic's runner (logic.md 10.4.2): pe-logic's `tally` test script, built by the
//! build service, committed as a candidate in three forks, attached to 20 objects. Run C passes `count` and
//! `double`, which keep nothing between calls, and catches `carry`, which keeps a count in a static, as
//! `HiddenState`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use pe_fork::test::{Divergence, Report, Scenario, Step, code_test};
use pe_logic::run::{Reset, RunSettings};
use pe_replica::logic::LogicRunner;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl, ScriptRunner};
use pe_seams::test_util::TestKeys;
use pe_seams::{
    ChainHead, Cut, CutRef, DomainId, EntrySource, FinalCut, Finalized, Frame, Hash, HostTime, LineId, MemberKey,
    Replica, SignedEntry,
};
use pe_sim::{ComponentDesc, ComponentId};
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::script::tag_desc;
use pe_world::{BlobRef, BlobStore, World, perm};

const K: u64 = 8;
/// Objects the tally runs on: run C calls once per row, so a few show a static carried between rows.
const N: u32 = 20;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

fn tally_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/tally")
}

/// The tally's source archive, as its author commits it, and its version hash V.
fn archive() -> &'static [u8] {
    static A: OnceLock<Vec<u8>> = OnceLock::new();
    A.get_or_init(|| pe_logic::build::pack(&tally_dir()).unwrap_or_else(|e| panic!("{e}")))
}

fn v() -> Hash {
    Hash(BlobRef::of(archive()).hash)
}

/// The tally, built once.
fn wasm() -> &'static [u8] {
    static W: OnceLock<Vec<u8>> = OnceLock::new();
    W.get_or_init(|| {
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
        let toolchain = pe_logic::build::Toolchain::current().unwrap_or_else(|e| panic!("{e}"));
        pe_logic::build::build(&toolchain, &tally_dir(), &pe_logic::build::engine_sdk(), &target, true)
            .unwrap_or_else(|e| panic!("{e}"))
    })
}

/// A runner holding the tally, resetting per call or per frame.
fn runner(per_call: bool) -> Box<dyn ScriptRunner> {
    let reset = if per_call { Reset::PerCall } else { Reset::PerFrame };
    let mut r = LogicRunner::new(pe_logic::Settings::default(), RunSettings { reset, ..RunSettings::default() })
        .expect("a runner");
    r.insert(wasm()).expect("the tally loads");
    Box::new(r)
}

/// The module's hash and its own components under V, as the commit registers them.
fn described() -> (Hash, Vec<ComponentDesc>) {
    let r = LogicRunner::with_defaults().expect("a runner");
    let d = r.inbox().describe(wasm(), &v()).expect("the tally describes");
    (d.module, d.components)
}

fn id_of(components: &[ComponentDesc], name: &str) -> ComponentId {
    components.iter().find(|c| c.name() == name).unwrap_or_else(|| panic!("no {name}")).id()
}

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

fn me() -> MemberKey {
    TestKeys::new(5, 2).key(0)
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
}

impl EntrySource for Source {
    fn final_cut(&self) -> Option<&FinalCut> {
        None
    }
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn keep_final_from(&mut self, _cv: Frame, _floor: Frame) {}
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

fn config() -> ReplicaConfig {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config
}

/// An empty world with an editor (key 0), stepped to 24 and finalized at 16.
fn live() -> ReplicaImpl<PeWorld> {
    let mut w = World::new(1, BlobStore::default());
    w.set_member(me(), perm::EDIT);
    let mut s = Source::default();
    let mut r = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config()).expect("a replica");
    r.advance(Frame(24), &mut s);
    let cut =
        Cut { at: CutRef { line: LineId::origin(), height: 2, frame: Frame(16) }, heads: Vec::<ChainHead>::new() };
    let root = r.live_root(Frame(16)).expect("live");
    assert_eq!(r.root_at_cut(&cut, &mut s), Ok(root));
    assert_eq!(r.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    r
}

/// The tally committed at `at` (a new asset; one member, so it activates at the end of that frame).
fn candidate(at: Frame) -> Transaction {
    let (module, components) = described();
    let mut descs = vec![tag_desc(&v())];
    descs.extend(components);
    tx(vec![
        Op::Register { components: descs, modes: vec![] },
        Op::commit_script(
            AssetTarget::New(0),
            None,
            Bytes::copy_from_slice(archive()),
            Hash([1; 32]),
            Hash([2; 32]),
            module,
            at.0,
        ),
    ])
}

/// `N` new objects carrying the tally's tag and `rows` (component name, bytes).
fn objects(rows: &[(&str, Vec<u8>)]) -> Transaction {
    let (_, components) = described();
    let tag = tag_desc(&v()).id();
    let ops = (0..N)
        .map(|k| {
            let mut r = vec![Row { component: tag, instance: 0, bytes: vec![] }];
            r.extend(rows.iter().map(|(name, b)| Row {
                component: id_of(&components, name),
                instance: 0,
                bytes: b.clone(),
            }));
            Op::Create { new: k, parent: Target::Root, index: None, rows: r }
        })
        .collect();
    tx(ops)
}

fn run(rows: Vec<(&'static str, Vec<u8>)>) -> Report {
    let stack = pe_logic::Settings::default().thread_stack();
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let scenario =
                Scenario { steps: vec![(1, Step::Edit(objects(&rows)))], frames: 40, rollbacks: 4, seed: 11 };
            code_test(&live(), config, LineId::origin(), me(), &runner, &candidate, &scenario).expect("a report")
        })
        .unwrap()
        .join()
        .unwrap()
}

/// `count` and `double` keep nothing between calls: all three runs agree, and the tally ran (the roots move as the
/// counters count).
#[test]
fn a_real_script_with_no_hidden_state_passes() {
    let counter = [1u32.to_le_bytes(), 1u32.to_le_bytes()].concat();
    let r = run(vec![("Counter", counter), ("Doubled", 0u64.to_le_bytes().to_vec())]);
    assert!(r.passed(), "{:?} {:?} {:?}", r.divergences, r.refused, r.faults);
    assert!(r.refused.is_empty());
    assert!(r.roots.windows(2).any(|w| w[0].1 != w[1].1), "the counters count: {:?}", r.roots);
}

/// `carry` keeps a count in a static, which runs on from call to call within a frame: run C finds it as hidden
/// state, on the `Carried` rows; run B, reset per frame as live, agrees with A.
#[test]
fn a_real_script_s_static_is_hidden_state() {
    let r = run(vec![("Carried", 0u32.to_le_bytes().to_vec())]);
    let [Divergence::HiddenState { rows, .. }] = r.divergences.as_slice() else {
        panic!("{:?} refused {:?} faults {:?} from {:?}", r.divergences, r.refused, r.faults, r.runs_from)
    };
    let (_, components) = described();
    let carried = id_of(&components, "Carried");
    assert!(!rows.is_empty() && rows.iter().all(|(_, c)| *c == carried), "{rows:?}");
}
