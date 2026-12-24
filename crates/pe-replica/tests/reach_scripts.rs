//! Track R's observer (crate::reach_probe) over a scripted world with pe-logic's real runner (re-solve step 4, L2):
//! a script's bound objects and its `reads_other` bound what a replay reaches. tests/reach.rs checks the same rules
//! with a runner without wasm; here the runner is pe-logic's, on its tally script (`follow` and `nosy`).
//!
//! - A late push moves a ball the tally's `follow` system is bound to; `follow` moves the other ball it is bound to
//!   with it. The script's touched objects meet the reach, so the second ball joins it, and the check finds no body
//!   outside the reach that changed. Red: with the script rules off, the second ball escapes.
//! - A tally system that declares `reads_other` (`nosy`), bound to an object, makes the replay full.
//!
//! The shadow group replay (the scratch world) runs on the follow scene's replays, and its group must equal the full
//! replay's. It skips a replay that is full because a script reads other objects (the nosy scene) as scripted.
#![cfg(feature = "logic")]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use pe_logic::run::{self, RunSettings};
use pe_logic::runtime::{self, Script, Settings};
use pe_replica::logic::LogicRunner;
use pe_replica::mock::MockClock;
use pe_replica::reach::FullBecause;
use pe_replica::reach_probe::{self, ReachStats, Red, ShadowSkip};
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, DomainId, EntrySource, Frame, Hash, HostTime, ObjectId, Pos, Replica, SignedEntry};
use pe_sim::{ComponentDesc, ComponentId};
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::script::{script_component_id, tag_desc};
use pe_world::{BlobStore, Input, World, perm};

/// Agreement's stand-in (tests/reach.rs): entries by frame, in a fixed order; nothing is trimmed.
#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }
}

impl EntrySource for Source {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
}

const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

fn keys() -> TestKeys {
    TestKeys::new(5, 2)
}

fn replica(world: World) -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = 6;
    ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica")
}

fn push(b: &mut EntryBuilder, at: u64, object: ObjectId, impulse: [f32; 3]) -> SignedEntry {
    b.next(Class::Input, Frame(at), Bytes::from(Input::Push { object, impulse, at: None }.encode()))
}

fn stats(p: &reach_probe::ReachProbe) -> ReachStats {
    p.lock().expect("the probe").clone()
}

/// Runs `f` on a thread with the native stack pe-logic's runner needs.
fn big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let stack = Settings::default().thread_stack();
    std::thread::Builder::new().stack_size(stack).spawn(f).expect("a thread").join().expect("no panic")
}

/// pe-logic's tally script, built once per test process (tests/logic.rs builds it the same way).
fn tally() -> &'static [u8] {
    static W: OnceLock<Vec<u8>> = OnceLock::new();
    W.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/tally");
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
        let toolchain = pe_logic::build::Toolchain::current().unwrap_or_else(|e| panic!("{e}"));
        pe_logic::build::build(&toolchain, &dir, &pe_logic::build::engine_sdk(), &target)
            .unwrap_or_else(|e| panic!("{e}"))
    })
}

/// The source archive the tally's commit carries (logic.md 4.1a), and its version hash V, which its ids derive from.
fn source() -> Bytes {
    pe_world::script::pack_source(&[("src/lib.rs", b"// the tally\n".as_slice())]).expect("an archive").into()
}

fn v() -> Hash {
    Hash(pe_world::BlobRef::of(&source()).hash)
}

/// The tally's module hash and its own components under V.
fn parts() -> &'static (Hash, Vec<ComponentDesc>) {
    static P: OnceLock<(Hash, Vec<ComponentDesc>)> = OnceLock::new();
    P.get_or_init(|| {
        let s = Settings::default();
        let script = Script::load(&runtime::engine(&s).expect("an engine"), s, tally()).expect("the tally loads");
        let m = run::read_manifest(&script).expect("a manifest");
        let desc = |c: &pe_logic::manifest::Component| {
            let fields = run::component_desc(c, ComponentId(0)).expect("a desc").fields().to_vec();
            run::component_desc(c, script_component_id(&v(), &c.name, fields).expect("an id")).expect("a desc")
        };
        let own = m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)).map(desc).collect();
        (script.module_hash(), own)
    })
}

fn id_of(name: &str) -> ComponentId {
    parts().1.iter().find(|d| d.name() == name).unwrap_or_else(|| panic!("no tally component {name}")).id()
}

/// The script scene, as tests/reach.rs's: a static floor, a lead ball A at x = 0 and a follower ball B at x = `GAP`,
/// both 0.1 m balls resting on the floor and both carrying the tally (committed and activated at frame 0 by key 0,
/// alone a quorum) and a `Follow` row, and a third ball C at x = -3, untagged. With `nosy`, an object N without a body
/// carries the tally and a `Nosy` row. Key 1 joins as an editor after the activation. Its push on A at frame 20
/// reaches the replica at 30: A rolls, and `follow` moves B with it. Returns the stats and A's and B's x at frame 80.
/// The whole scene runs on a thread with the runner's stack.
fn scene(red: Red, nosy: bool) -> (ReachStats, f64, f64) {
    big_stack(move || scene_on_this_thread(red, nosy))
}

fn scene_on_this_thread(red: Red, nosy: bool) -> (ReachStats, f64, f64) {
    use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
    const GAP: f32 = 3.0;
    let keys = keys();
    let mut world = World::new(1, BlobStore::default());
    world.set_member(keys.key(0), perm::EDITOR);
    let id = |n: u128| ObjectId::from_u128(n);
    let at = |x: f64, y: f64| {
        pe_sim::Transform::at(Pos::ORIGIN.checked_add(pe_seams::Offset([x, y, 0.0])).expect("in range"))
    };
    let who = pe_seams::MemberKey([1; 32]);
    world.create(id(1), None, who, pe_world::GENESIS).expect("floor");
    world.insert(id(1), at(0.0, -0.5)).expect("floor transform");
    world.insert(id(1), RigidBody { friction: 0.6, ..RigidBody::STATIC_DEFAULT }).expect("floor body");
    let floor = Collider {
        kind: shape_kind::BOX,
        density: 500.0,
        own_density: 1,
        size: [10.0, 0.5, 10.0],
        ..Collider::default()
    };
    world.insert(id(1), floor).expect("floor shape");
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
        size: [0.1, 0.0, 0.0],
        ..Collider::default()
    };
    let (a, b, c, n) = (id(60), id(61), id(62), id(63));
    for (o, x) in [(a, 0.0), (b, f64::from(GAP)), (c, -3.0)] {
        world.create(o, None, who, pe_world::GENESIS).expect("ball");
        world.insert(o, at(x, 0.1)).expect("ball transform");
        world.insert(o, body).expect("ball body");
        world.insert(o, ball).expect("ball shape");
    }
    let tx = |ops: Vec<Op>| Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: None,
        preconditions: vec![],
        ops,
        blobs: vec![],
    };
    let (module, descs) = parts();
    let mut components = vec![tag_desc(&v())];
    components.extend(descs.iter().cloned());
    let mut k0 = EntryBuilder::new(&keys, 0);
    let commit = tx(vec![
        Op::Register { components, modes: vec![] },
        Op::commit_script(AssetTarget::New(0), None, source(), Hash([1; 32]), Hash([2; 32]), *module, 0),
    ]);
    let applied = |o: &pe_seams::Outcome| assert!(matches!(o, pe_seams::Outcome::Applied { .. }), "refused: {o:?}");
    applied(&world.apply_edit(Frame(0), &k0.next(Class::Edit, Frame(0), Bytes::from(commit.encode()))).0);
    assert_eq!(world.end_frame(Frame(0)).activated.len(), 1, "the one member is its quorum");
    let set = |o: ObjectId, component: ComponentId, bytes: Vec<u8>| Op::SetRow {
        id: Target::Existing(o),
        row: Row { component, instance: 0, bytes },
    };
    let tag = tag_desc(&v()).id();
    let mut rows: Vec<(ObjectId, Vec<Op>)> = [a, b]
        .into_iter()
        .map(|o| (o, vec![set(o, tag, vec![]), set(o, id_of("Follow"), GAP.to_le_bytes().to_vec())]))
        .collect();
    if nosy {
        world.create(n, None, who, pe_world::GENESIS).expect("N");
        rows.push((n, vec![set(n, tag, vec![]), set(n, id_of("Nosy"), 0u32.to_le_bytes().to_vec())]));
    }
    for (_, ops) in rows {
        applied(&world.apply_edit(Frame(0), &k0.next(Class::Edit, Frame(0), Bytes::from(tx(ops).encode()))).0);
    }
    world.set_member(keys.key(1), perm::EDITOR);
    let mut k1 = EntryBuilder::new(&keys, 1);
    // 1.5 N s: the world's push budget is 2 N s a second (InputSettings::push_budget, 2,000 mN s).
    let late = push(&mut k1, 20, a, [1.5, 0.0, 0.0]);
    let mut runner = LogicRunner::new(Settings::default(), RunSettings::default()).expect("a runner");
    assert_eq!(runner.insert(tally()).expect("the tally loads"), parts().0);
    let probe = reach_probe::probe();
    let mut r = replica(world).with_runner(Box::new(runner)).with_reach_probe(probe.clone(), true);
    r.set_reach_red(red);
    let mut source = Source::default();
    for f in 1..=80 {
        if f == 30 {
            source.add(late.clone());
        }
        r.advance(Frame(f), &mut source);
    }
    assert_eq!((r.faults(), r.script_counts().missing), (0, 0));
    let ax = r.physics().pose(a).expect("A's body").position[0];
    let bx = r.physics().pose(b).expect("B's body").position[0];
    let s = stats(&probe);
    println!("tally scene {red:?} nosy {nosy}: A {ax} B {bx}, {s:#?}");
    assert!(s.replays >= 1, "the late push replayed");
    assert!(ax > 0.05, "the push moved A: {ax}");
    (s, ax, bx)
}

/// L2 with the real runner: `follow`, bound to A and B, moves B with the pushed A. Its touched objects meet the reach
/// (A), so B joins it, though no coupling links them; the check finds no body outside the reach that changed. No
/// system with bound objects declares `reads_other`, so the replay isn't full for the script.
#[test]
fn a_tally_bound_to_a_pushed_ball_brings_its_follower_into_the_reach() {
    let (s, ax, bx) = scene(Red::None, false);
    assert!((bx - ax - 3.0).abs() < 0.05, "B follows A: A {ax}, B {bx}");
    assert!(s.script_joins > 0, "the script rule joined B: {s:?}");
    assert!(!s.full.contains_key(&FullBecause::ReadsOther), "no full replay for the script: {:?}", s.full);
    assert_eq!(s.escapes, 0, "escapes {:?}", s.first_escapes);
    assert!(s.shadow_replays > 0 && s.shadow_body_frames > 0, "the shadow ran: {s:?}");
    assert_eq!(s.shadow_mismatches, 0, "group bodies that differed from the full replay: {:?}", s.first_mismatches);
}

/// The red: with the script rules off, B never joins, and the check finds it changed outside the reach.
#[test]
fn red_without_script_rules_the_tallys_follower_escapes() {
    let (s, ..) = scene(Red::NoScripts, false);
    assert_eq!(s.script_joins, 0);
    assert!(s.escapes > 0, "without the script rule B escapes the reach: {s:?}");
}

/// `nosy`, bound to N, declares `reads_other`: the tally may read any object, so the replay is full.
#[test]
fn a_tally_system_that_declares_reads_other_makes_the_replay_full() {
    let (s, ..) = scene(Red::None, true);
    assert!(s.full.contains_key(&FullBecause::ReadsOther), "full for a reading script: {:?}", s.full);
    assert_eq!(s.escapes, 0, "escapes {:?}", s.first_escapes);
    assert!(s.shadow_skipped.contains_key(&ShadowSkip::Scripted), "{:?}", s.shadow_skipped);
}
