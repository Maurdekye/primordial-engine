//! The `replay-bundle` example (divergence.md 6) on the real world: a bundle built from a recording replica's state at
//! a base and its entries replays to the recorder's roots, and a bundle missing one entry first differs where that
//! entry applies.

#[allow(dead_code)]
#[path = "../examples/replay-bundle.rs"]
mod tool;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::evidence::all_keys;
use pe_diverge::{BaseState, FaultBundle};
use pe_replica::logic::LogicRunner;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, Frame, Hash, HoldAt, HostTime, LineId, MemberKey, ObjectId, Offset, Pos, Replica,
    SignedEntry, SimRate,
};
use pe_sim::Transform;
use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::{BlobStore, GENESIS, World, perm};

fn pos(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

fn row<T: pe_sim::Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

fn keys() -> TestKeys {
    TestKeys::new(5, 2)
}

/// A static floor, and two editors (keys 0 and 1).
fn genesis() -> World {
    genesis_in(BlobStore::default(), false)
}

/// Genesis in `blobs`; with `mesh`, the floor's shape names a mesh blob stored there.
fn genesis_in(blobs: BlobStore, mesh: bool) -> World {
    let mesh = if mesh { blobs.put(b"a floor mesh") } else { pe_world::components::BlobRef::NONE };
    let mut w = World::new(1, blobs);
    w.set_member(keys().key(0), perm::EDITOR);
    w.set_member(keys().key(1), perm::EDITOR);
    let floor = ObjectId::from_u128(1);
    w.create(floor, None, MemberKey([1; 32]), GENESIS).expect("floor");
    w.insert(floor, Transform::at(pos(0.0, -0.5, 0.0))).expect("floor transform");
    w.insert(floor, RigidBody { friction: 0.6, ..RigidBody::STATIC_DEFAULT }).expect("floor body");
    w.insert(
        floor,
        Collider {
            kind: shape_kind::BOX,
            density: 500.0,
            own_density: 1,
            size: [10.0, 0.5, 10.0],
            mesh,
            ..Collider::default()
        },
    )
    .expect("floor shape");
    w
}

/// A transaction dropping a ball at (x, y).
fn drop(x: f64, y: f64) -> Bytes {
    {
        let body = RigidBody {
            kind: body_kind::DYNAMIC,
            friction: 0.6,
            gravity_scale: 1.0,
            may_sleep: 1,
            ..RigidBody::STATIC_DEFAULT
        };
        let ball = Collider {
            kind: shape_kind::SPHERE,
            density: 800.0,
            own_density: 1,
            size: [0.25, 0.0, 0.0],
            ..Collider::default()
        };
        let rows = vec![row(Transform::at(pos(x, y, 0.0))), row(body), row(ball)];
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }],
            blobs: vec![],
        };
        Bytes::from(tx.encode())
    }
}

/// Balls dropped by editor 0 at frames 2 and 5 (before the base, 8) and 12 and 20 (in the window).
fn scene() -> Vec<SignedEntry> {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    vec![
        b.next(Class::Edit, Frame(2), drop(0.0, 1.0)),
        b.next(Class::Edit, Frame(5), drop(0.3, 2.0)),
        b.next(Class::Edit, Frame(12), drop(-0.4, 1.5)),
        b.next(Class::Edit, Frame(20), drop(0.6, 1.2)),
    ]
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
}

impl EntrySource for Source {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

/// The bundle's base (a grid frame at or below the last frame in step), and `at` (the signature frame the desync was
/// found at).
const BASE: u64 = 8;
const AT: u64 = 32;

/// The recorder: all entries from the start, run past `AT`.
fn recorder(entries: &[SignedEntry]) -> (ReplicaImpl<PeWorld>, Source) {
    recorder_of(genesis(), entries)
}

fn recorder_of(world: World, entries: &[SignedEntry]) -> (ReplicaImpl<PeWorld>, Source) {
    recorder_with(world, entries, LogicRunner::with_defaults().expect("a runner"))
}

fn recorder_with(world: World, entries: &[SignedEntry], runner: LogicRunner) -> (ReplicaImpl<PeWorld>, Source) {
    let rate = SimRate::DEFAULT;
    let config = ReplicaConfig::new(rate, Duration::from_millis(133), Arc::new(MockClock { rate, start: HostTime(0) }));
    let runner = Box::new(runner);
    let mut r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica").with_runner(runner);
    let mut s = Source::default();
    for e in entries {
        let at = s.entries.entry(e.entry.stamp).or_default();
        at.push(e.clone());
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
    }
    r.advance(Frame(AT + 8), &mut s);
    (r, s)
}

/// The state the recorder holds at `frame` (`hold_at`, as a donor holds one): its root and heads.
fn held(recorder: &mut ReplicaImpl<PeWorld>, s: &Source, frame: u64) -> (Hash, Vec<pe_seams::ChainHead>) {
    match Replica::hold_at(recorder, Frame(frame), None, s) {
        HoldAt::Held(f, root, heads) => {
            assert_eq!(f, Frame(frame), "the recorder keeps a state at {frame}");
            (root, heads)
        }
        other => panic!("the recorder holds no state at {frame}: {other:?}"),
    }
}

/// The bundle a member holding the recorder's state writes: its whole state at the base, the entries stamped in
/// [base, at) in the source's order with `extra` (carried, but not applied by the recorder), and its root and heads at
/// `at`. Returns the bundle and that root.
fn bundle(recorder: &mut ReplicaImpl<PeWorld>, s: &mut Source, extra: &[SignedEntry]) -> (FaultBundle, Hash) {
    let (root, heads) = held(recorder, s, BASE);
    let records = {
        let tree = recorder.tree(&root).expect("held");
        tree.export(&all_keys(&*tree).expect("a whole tree"))
    };
    let state = BaseState {
        frame: Frame(BASE),
        heads,
        root,
        domain: DomainId(0),
        rate_hz: SimRate::DEFAULT.hz(),
        records,
        physics: recorder.physics_image(&root),
    };
    let (at_root, at_heads) = held(recorder, s, AT);
    let mut carried: Vec<SignedEntry> =
        (BASE..AT).flat_map(|f| s.entries_at(Frame(f)).unwrap_or(&[]).to_vec()).chain(extra.iter().cloned()).collect();
    carried.sort_by_key(|e| (e.entry.stamp, e.entry.chain, e.entry.seq));
    let b = FaultBundle {
        line: LineId::origin(),
        at: Frame(AT),
        my_root: at_root,
        base: Some((Frame(BASE), root)),
        state_at_base: state.encode().expect("encodes"),
        entries: carried.iter().map(|e| Bytes::from(e.encode())).collect(),
        heads: at_heads,
        ..FaultBundle::default()
    };
    (b, at_root)
}

#[test]
fn a_bundle_replays_to_the_recorder_s_root_at_the_signature_frame() {
    let entries = scene();
    let (mut recorder, mut s) = recorder(&entries);
    let (b, at_root) = bundle(&mut recorder, &mut s, &[]);
    assert_eq!(b.entries.len(), 2, "the entries at 12 and 20");
    let b = FaultBundle::decode(&b.encode().unwrap()).expect("the bundle round-trips");
    let r = tool::replay(&b, tool::MAX_FRAMES, false).expect("it replays");
    assert_eq!((r.base, r.at, r.roots.len()), (BASE, AT, 4), "the grid frames 8, 16, 24 and 32");
    assert_eq!(r.at_root, Some(at_root), "this build reproduces this machine's root at `at`");
    // Every grid frame's root is the recorder's there.
    for (f, root) in &r.roots {
        assert!(root.is_ok(), "frame {f} has a root: {root:?}");
        assert_eq!(root.as_ref().ok(), recorder.grid_root(Frame(*f)).as_ref(), "frame {f}");
    }
}

/// D7: pe-diverge's own capture (`Diverge::evidence_makings`, as pe-app calls it on an episode's first bundle, put
/// together on the thread that writes it) makes a bundle that replays to the recorder's root at `at`, from the newest
/// state it holds at or below the last frame in step. The recorder steps on in between, and holds nothing for it. With a
/// session's hold thread, whose settings let the state be put together there, and without.
#[test]
fn pe_diverge_s_capture_replays_to_the_recorder_s_root() {
    let entries = scene();
    for threaded in [true, false] {
        let (mut recorder, s) = recorder(&entries);
        let (at_root, _) = held(&mut recorder, &s, AT);
        capture_replays(if threaded { recorder.with_hold_thread(None) } else { recorder }, s, at_root);
    }
}

/// A source that keeps no entries.
struct Forgetful;

impl EntrySource for Forgetful {
    fn entries_at(&self, _frame: Frame) -> Option<&[SignedEntry]> {
        None
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

fn capture_replays(mut recorder: ReplicaImpl<PeWorld>, mut s: Source, at_root: Hash) {
    let mut d = pe_diverge::Diverge::new(MemberKey([1; 32]), pe_diverge::Config::default());
    let mut b = FaultBundle {
        line: LineId::origin(),
        at: Frame(AT),
        last_in_step: Some(Frame(12)),
        my_root: at_root,
        ..FaultBundle::default()
    };
    let makings = d.evidence_makings(&b, &mut recorder, &s, SimRate::DEFAULT.hz()).expect("a state it holds");
    assert!(b.base.is_none(), "nothing is put together yet");
    let next = recorder.view().frame.0 + 8;
    recorder.advance(Frame(next), &mut s);
    let b = std::thread::spawn(move || makings.fill(&mut b).then_some(b)).join().expect("ends").expect("filled");
    let (base, _) = b.base.expect("a base");
    assert!(base <= Frame(12), "at or below the last frame in step: {base:?}");
    assert!(!b.heads.is_empty() && b.runner.is_some());
    let r = tool::replay(&b, tool::MAX_FRAMES, false).expect("it replays");
    assert_eq!(r.at_root, Some(at_root), "this build reproduces this machine's root at `at`");
    assert_eq!(d.counters().evidence_skipped, 0);
    // Over the bound, it is left out.
    let small = pe_diverge::Config { evidence_max_bytes: 64, ..pe_diverge::Config::default() };
    let mut d = pe_diverge::Diverge::new(MemberKey([1; 32]), small);
    let mut b = FaultBundle { line: LineId::origin(), at: Frame(AT), ..FaultBundle::default() };
    let makings = d.evidence_makings(&b, &mut recorder, &s, SimRate::DEFAULT.hz()).expect("a state it holds");
    assert!(!makings.fill(&mut b) && b.state_at_base.is_empty());
    // Without the entries up to `at` a replay is impossible: counted.
    b.last_in_step = Some(Frame(12));
    assert!(d.evidence_makings(&b, &mut recorder, &Forgetful, SimRate::DEFAULT.hz()).is_none());
    assert_eq!(d.counters().evidence_skipped, 1);
}

/// The capture's cost (divergence.md 6's open [I], and @coordinator-opus's ask before any damping): pe-diverge's
/// evidence on the M1 pit at 200 and 500 balls, the simulation thread's part and the writer's, timed three times each. A
/// measurement, printed; it asserts only that each capture succeeds. Release only.
#[test]
#[cfg_attr(debug_assertions, ignore = "a timing: release only")]
fn the_capture_s_cost_on_the_m1_pit() {
    for balls in [200usize, 500] {
        let session = pe_world::preset::Session {
            seed: 11,
            origin: Pos::ORIGIN,
            preset: pe_world::preset::Preset::BallPit { balls },
            line: LineId(Hash([5; 32])),
            rate: SimRate::DEFAULT,
            gravity: pe_world::GRAVITY,
            agree: b"pe-agree's settings".to_vec(),
            members: (0..2).map(|i| (keys().key(i), perm::ADMIN | perm::EDITOR)).collect(),
        };
        let world = pe_world::preset::m1_session(&session, BlobStore::default()).expect("the pit");
        let (recorder, s) = recorder_of(world, &[]);
        let mut recorder = recorder.with_hold_thread(None);
        let mut times = Vec::new();
        let mut bytes = 0;
        for _ in 0..3 {
            let mut d = pe_diverge::Diverge::new(MemberKey([1; 32]), pe_diverge::Config::default());
            let mut b = FaultBundle {
                line: LineId::origin(),
                at: Frame(AT),
                last_in_step: Some(Frame(16)),
                ..FaultBundle::default()
            };
            let t = std::time::Instant::now();
            let makings = d.evidence_makings(&b, &mut recorder, &s, SimRate::DEFAULT.hz()).expect("a state it holds");
            let here = t.elapsed();
            assert!(makings.fill(&mut b), "{balls} balls");
            times.push((here, t.elapsed() - here));
            bytes = b.state_at_base.len() + b.entries.iter().map(Bytes::len).sum::<usize>();
        }
        println!("capture at {balls} balls: {times:?}, {bytes} bytes of evidence");
    }
}

#[test]
fn a_bundle_missing_an_entry_first_differs_where_it_applies() {
    let entries = scene();
    let (mut recorder, mut s) = recorder(&entries);
    let (b, at_root) = bundle(&mut recorder, &mut s, &[]);
    let full = tool::replay(&b, tool::MAX_FRAMES, false).expect("it replays");
    let mut short = b.clone();
    short.entries.pop(); // the entry stamped 20
    let r = tool::replay(&short, tool::MAX_FRAMES, false).expect("it replays");
    assert_eq!(full.first_difference(&r), Some(24), "the frame-20 entry is in effect from the grid frame at 24 up");
    assert_ne!(r.at_root, Some(at_root));
}

#[test]
fn a_carried_entry_the_heads_do_not_include_is_left_out() {
    // Editor 1's drop at 24 is stamped below `at` but arrived late: the source held it when the bundle was written, so
    // the bundle carries it, but this machine hadn't applied it. With the heads at `at` the replay leaves it out and
    // reproduces this machine's root there.
    let scene = scene();
    let keys = keys();
    let late = EntryBuilder::new(&keys, 1).next(Class::Edit, Frame(24), drop(-0.7, 1.4));
    let (mut recorder, mut s) = recorder(&scene);
    let (b, at_root) = bundle(&mut recorder, &mut s, &[late]);
    assert_eq!(b.entries.len(), 3, "the late entry is carried");
    let r = tool::replay(&b, tool::MAX_FRAMES, false).expect("it replays");
    assert_eq!((r.at_root, r.not_in_heads), (Some(at_root), 1));
    // Without the heads, the replay steps the late entry too, and misses the root.
    let mut old = b.clone();
    old.heads.clear();
    assert_ne!(tool::replay(&old, tool::MAX_FRAMES, false).expect("it replays").at_root, Some(at_root));
}

#[test]
fn a_mesh_missing_from_the_local_store_is_named() {
    let blobs = BlobStore::default();
    let entries = scene();
    let (mut recorder, mut s) = recorder_of(genesis_in(blobs.clone(), true), &entries);
    let (b, at_root) = bundle(&mut recorder, &mut s, &[]);
    let e = tool::replay(&b, tool::MAX_FRAMES, false).expect_err("the mesh is not here");
    assert!(e.starts_with("blob ") && e.contains("is not in the local store"), "{e}");
    let r = tool::replay_with(&b, tool::MAX_FRAMES, blobs, false).expect("with the store, it replays");
    assert_eq!(r.at_root, Some(at_root));
}

#[test]
fn a_state_that_does_not_check_is_refused() {
    let entries = scene();
    let (mut recorder, mut s) = recorder(&entries);
    let (mut b, _) = bundle(&mut recorder, &mut s, &[]);
    let mut st = BaseState::decode(&b.state_at_base).unwrap();
    let i = st.records.iter().position(|r| matches!(r.key, pe_seams::LeafKey::Object(_))).expect("an object");
    let mut bytes = st.records[i].bytes.to_vec();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    st.records[i].bytes = Bytes::from(bytes);
    b.state_at_base = st.encode().unwrap();
    let e = tool::replay(&b, tool::MAX_FRAMES, false).expect_err("refused");
    assert!(e.starts_with("the state at the base does not import"), "{e}");
    assert!(tool::replay(&FaultBundle::default(), 10, false).unwrap_err().starts_with("the bundle carries no state"));
}

/// Script modules (divergence.md 6): the runner's identity is compared before any module loads. A bundle from another
/// runner is refused, naming both identities; with `--allow-runner-mismatch` it replays, and every line is marked.
#[test]
fn a_bundle_from_another_script_runner_is_refused_unless_allowed() {
    let entries = scene();
    let (mut recorder, mut s) = recorder(&entries);
    let (mut b, at_root) = bundle(&mut recorder, &mut s, &[]);
    b.runner = Some(Bytes::from_static(b"another runner"));
    let e = tool::replay(&b, tool::MAX_FRAMES, false).expect_err("refused");
    assert!(e.starts_with("the bundle's script runner differs from this build's"), "{e}");
    let r = tool::replay(&b, tool::MAX_FRAMES, true).expect("allowed");
    assert!(r.other_runner);
    assert_eq!(r.at_root, Some(at_root));
    // This build's own identity replays unmarked.
    b.runner =
        Some(pe_replica::ScriptRunner::identity(&pe_replica::logic::LogicRunner::with_defaults().expect("a runner")));
    let r = tool::replay(&b, tool::MAX_FRAMES, false).expect("the same runner");
    assert!(!r.other_runner);
}

/// A carried module's bytes must hash to the hash they are filed under (`load_metered`): otherwise refused by name.
#[test]
fn a_carried_module_whose_bytes_are_not_its_hash_is_refused() {
    let entries = scene();
    let (mut recorder, mut s) = recorder(&entries);
    let (mut b, _) = bundle(&mut recorder, &mut s, &[]);
    b.modules = vec![(Hash([0x3c; 32]), Some(Bytes::from_static(b"\0asm\x01\0\0\0")))];
    let e = tool::replay(&b, tool::MAX_FRAMES, false).expect_err("refused");
    assert!(e.starts_with(&format!("module {} does not load", "3c".repeat(32))), "{e}");
}

/// A scripted world: the lamp of logic.md appendix A (pe-logic's test script, built by its build service), committed at
/// frame 0 and active from frame 1, and three lamps blinking from their phases.
mod lamp {
    use std::path::Path;
    use std::sync::OnceLock;

    use pe_logic::run;
    use pe_logic::runtime::{self, Script, Settings};
    use pe_seams::Outcome;
    use pe_sim::ComponentDesc;
    use pe_world::BlobRef;
    use pe_world::edit::AssetTarget;
    use pe_world::script::{script_component_id, tag_desc};

    use super::*;

    const LAMPS: [u128; 3] = [70, 71, 72];
    const PHASES: [f32; 3] = [0.0, 0.5, 0.25];

    fn wasm() -> &'static [u8] {
        static W: OnceLock<Vec<u8>> = OnceLock::new();
        W.get_or_init(|| {
            let toolchain = pe_logic::build::Toolchain::current().unwrap_or_else(|e| panic!("{e}"));
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/lamp");
            let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
            pe_logic::build::build(&toolchain, &dir, &pe_logic::build::engine_sdk(), &target)
                .unwrap_or_else(|e| panic!("{e}"))
        })
    }

    fn source() -> Bytes {
        pe_world::script::pack_source(&[("src/lib.rs", b"// a fixture\n".as_slice())]).expect("an archive").into()
    }

    fn v() -> Hash {
        Hash(BlobRef::of(&source()).hash)
    }

    /// The lamp's module hash and its own components (Blink, Glow) under V.
    fn parts() -> (Hash, Vec<ComponentDesc>) {
        let s = Settings::default();
        let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm()).unwrap();
        let m = run::read_manifest(&script).unwrap();
        let desc = |c: &pe_logic::manifest::Component| {
            let fields = run::component_desc(c, pe_sim::ComponentId(0)).unwrap().fields().to_vec();
            run::component_desc(c, script_component_id(&v(), &c.name, fields).unwrap()).unwrap()
        };
        (script.module_hash(), m.components.iter().map(desc).collect())
    }

    fn applied(o: &Outcome) {
        assert!(matches!(o, Outcome::Applied { .. }), "refused: {o:?}");
    }

    fn tx(ops: Vec<Op>) -> Transaction {
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
    }

    /// A floor, the lamp committed at frame 0 (active from frame 1), and three lamps, dark.
    fn lit() -> World {
        let (module, descs) = parts();
        // One editor, so the author's own attestation is the commit's quorum and it activates at once (6.2a).
        let mut w = World::new(1, BlobStore::default());
        w.set_member(keys().key(0), perm::EDITOR);
        let floor = ObjectId::from_u128(1);
        w.create(floor, None, MemberKey([1; 32]), GENESIS).expect("floor");
        w.insert(floor, Transform::at(pos(0.0, -0.5, 0.0))).expect("floor transform");
        w.insert(floor, RigidBody { friction: 0.6, ..RigidBody::STATIC_DEFAULT }).expect("floor body");
        w.insert(
            floor,
            Collider {
                kind: shape_kind::BOX,
                density: 500.0,
                own_density: 1,
                size: [10.0, 0.5, 10.0],
                ..Collider::default()
            },
        )
        .expect("floor shape");
        let keys = keys();
        let mut b = EntryBuilder::new(&keys, 0);
        let mut components = vec![tag_desc(&v())];
        components.extend(descs.iter().cloned());
        let commit = tx(vec![
            Op::Register { components, modes: vec![] },
            Op::commit_script(AssetTarget::New(0), None, source(), Hash([1; 32]), Hash([2; 32]), module, 0),
        ]);
        applied(&w.apply_edit(Frame(0), &b.next(Class::Edit, Frame(0), Bytes::from(commit.encode()))).0);
        assert_eq!(w.end_frame(Frame(0)).activated.len(), 1, "active from frame 1 (6.2a)");
        for (k, &n) in LAMPS.iter().enumerate() {
            let id = ObjectId::from_u128(n);
            w.create(id, None, MemberKey([1; 32]), GENESIS).expect("a lamp");
            w.insert(id, Transform::at(pos(k as f64, 2.0, 0.0))).expect("its transform");
            let blink: Vec<u8> = [1.0f32, PHASES[k], 2.0].iter().flat_map(|x| x.to_le_bytes()).collect();
            let set =
                |component, bytes| Op::SetRow { id: Target::Existing(id), row: Row { component, instance: 0, bytes } };
            let ops =
                vec![set(descs[0].id(), blink), set(descs[1].id(), vec![0; 16]), set(tag_desc(&v()).id(), vec![])];
            let e = b.next(Class::Edit, Frame(0), Bytes::from(tx(ops).encode()));
            applied(&w.apply_edit(Frame(0), &e).0);
        }
        w
    }

    /// Runs `f` on a thread with the native stack pe-logic's runner needs.
    fn big_stack(f: impl FnOnce() + Send + 'static) {
        let stack = Settings::default().thread_stack();
        std::thread::Builder::new().stack_size(stack).spawn(f).unwrap().join().unwrap();
    }

    /// The feature's purpose (divergence.md 6, @engine-architect's M2 on the item): a bundle from a scripted run
    /// carries the runner's identity and the lamp's metered bytes; a replay on this build loads them, the world's row
    /// activates the lamp, and it reaches the recorder's root at `at`, frame by frame equal to the recorder's. Red
    /// control: the same bundle without the module's bytes is refused, naming the module.
    #[test]
    fn a_scripted_bundle_replays_with_its_module_to_the_recorder_s_root() {
        big_stack(|| {
            let mut runner = LogicRunner::with_defaults().expect("a runner");
            let module = runner.insert(wasm()).expect("the lamp loads");
            assert_eq!(module, parts().0);
            let (mut recorder, mut s) = recorder_with(lit(), &[], runner);
            let (mut b, at_root) = bundle(&mut recorder, &mut s, &[]);
            b.runner = recorder.runner_identity().map(|r| r.0);
            b.modules = vec![(module, recorder.module(&module))];
            assert!(b.modules[0].1.is_some(), "the recorder holds the lamp's metered bytes");
            let b = FaultBundle::decode(&b.encode().unwrap()).expect("it round-trips");
            // The script's source archive is a blob the world names: blobs aren't in a bundle, so the replaying
            // machine's store holds it (as for a mesh).
            let store = || {
                let blobs = BlobStore::default();
                blobs.put(&source());
                blobs
            };
            let r = tool::replay_with(&b, tool::MAX_FRAMES, store(), false).expect("it replays");
            assert!(!r.other_runner);
            assert_eq!(r.at_root, Some(at_root), "the recorder's root at `at`");
            for (f, root) in &r.roots {
                assert_eq!(root.as_ref().ok(), recorder.grid_root(Frame(*f)).as_ref(), "frame {f}");
            }
            // Red control: the module named by the state but not carried.
            let mut lacking = b.clone();
            lacking.modules = vec![(module, None)];
            let e = tool::replay_with(&lacking, tool::MAX_FRAMES, store(), false).expect_err("refused");
            let hex: String = module.0.iter().map(|x| format!("{x:02x}")).collect();
            assert_eq!(e, format!("module {hex} is named by the state but not carried by the bundle"));
        });
    }
}
