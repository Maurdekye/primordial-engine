//! `code.test` (logic.md 10.4.2) with a fake runner, so these test pe-fork's side: the three runs, their comparison,
//! the rollbacks, assertions and refusals. pe-logic's runner gets its own end-to-end test where it is built.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_fork::test::{Assertion, Cmp, Divergence, Refusal, Scenario, Step, code_test};
use pe_replica::logic::{ScriptRow, StageOutcome, StageWorld};
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl, ScriptRunner};
use pe_seams::test_util::TestKeys;
use pe_seams::{
    DomainId, EntrySource, Frame, Hash, HostTime, LineId, MemberKey, ObjectId, Offset, Pos, Replica, SignedEntry, Stage,
};
use pe_sim::{ComponentId, SimStore, Transform};
use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::script::tag_desc;
use pe_world::{BlobRef, BlobStore, GENESIS, World, perm};

const K: u64 = 8;
const MODULE: Hash = Hash([3; 32]);
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };
const BALLS: [u128; 3] = [60, 61, 62];

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn pos(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

fn keys() -> TestKeys {
    TestKeys::new(5, 2)
}

fn me() -> MemberKey {
    keys().key(0)
}

fn archive() -> Bytes {
    pe_world::script::pack_source(&[("src/lib.rs", b"// the candidate\n".as_slice())]).expect("an archive").into()
}

fn tag() -> ComponentId {
    tag_desc(&Hash(BlobRef::of(&archive()).hash)).id()
}

/// A floor and three balls resting on it, with `members` editors (keys 0 and up).
fn genesis_of(members: usize) -> World {
    let mut w = World::new(1, BlobStore::default());
    for k in 0..members {
        w.set_member(keys().key(k), perm::EDITOR);
    }
    w.create(oid(1), None, MemberKey([1; 32]), GENESIS).expect("floor");
    w.insert(oid(1), Transform::at(pos(0.0, -0.5, 0.0))).expect("floor transform");
    w.insert(oid(1), RigidBody { friction: 0.6, ..RigidBody::STATIC_DEFAULT }).expect("floor body");
    let floor = Collider {
        kind: shape_kind::BOX,
        density: 500.0,
        own_density: 1,
        size: [10.0, 0.5, 10.0],
        ..Collider::default()
    };
    w.insert(oid(1), floor).expect("floor shape");
    for (k, &b) in BALLS.iter().enumerate() {
        w.create(oid(b), None, MemberKey([1; 32]), GENESIS).expect("ball");
        w.insert(oid(b), Transform::at(pos(k as f64, 0.1, 0.0))).expect("ball transform");
        let body =
            RigidBody { kind: body_kind::DYNAMIC, friction: 0.6, gravity_scale: 1.0, ..RigidBody::STATIC_DEFAULT };
        w.insert(oid(b), body).expect("ball body");
        let ball = Collider {
            kind: shape_kind::SPHERE,
            density: 800.0,
            own_density: 1,
            size: [0.1, 0.0, 0.0],
            ..Collider::default()
        };
        w.insert(oid(b), ball).expect("ball shape");
    }
    w
}

/// The candidate: its commit (a new asset), activating at the end of frame `at` (the one member is its quorum).
fn candidate(at: Frame) -> Transaction {
    tx(vec![
        Op::Register { components: vec![tag_desc(&Hash(BlobRef::of(&archive()).hash))], modes: vec![] },
        Op::commit_script(AssetTarget::New(0), None, archive(), Hash([1; 32]), Hash([2; 32]), MODULE, at.0),
    ])
}

/// Its tag on every ball: an edit after the commit has activated (a tag of a pending version is `Stale`).
fn attach() -> Transaction {
    let row = || Row { component: tag(), instance: 0, bytes: vec![] };
    tx(BALLS.iter().map(|&b| Op::SetRow { id: Target::Existing(oid(b)), row: row() }).collect())
}

/// A runner without wasm: before the physics it moves each ball carrying the script's tag along x by 1 mm times a
/// count. `leaky`: the count is kept in "memory" from one call (one ball) to the next, reset at each frame's start,
/// or before every call when `per_call`, as a real instance would be. Honest: the count is always 1.
struct Fake {
    leaky: bool,
    per_call: bool,
    memory: u32,
}

impl ScriptRunner for Fake {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"pe-fork's code.test fake")
    }
    fn holds(&self, module: &Hash) -> bool {
        *module == MODULE
    }
    fn module(&self, module: &Hash) -> Option<Bytes> {
        self.holds(module).then(|| Bytes::from_static(b"fake"))
    }
    fn run_stage(
        &mut self,
        stage: Stage,
        scripts: &[ScriptRow],
        store: &mut SimStore,
        w: &StageWorld<'_>,
    ) -> StageOutcome {
        let mut out = StageOutcome::default();
        if stage == Stage::LogicPrePhysics {
            self.memory = 0;
        }
        for s in scripts.iter().filter(|s| !w.faulted.contains(&s.asset)) {
            if !self.holds(&s.module) {
                out.missing.push(s.asset);
                continue;
            }
            if stage != Stage::LogicPrePhysics {
                continue;
            }
            let tagged: Vec<ObjectId> = store.rows(tag_desc(&s.version).id()).map(|(id, _)| id).collect();
            for id in tagged {
                if self.per_call {
                    self.memory = 0;
                }
                self.memory += 1;
                let n = if self.leaky { self.memory } else { 1 };
                let Some(mut t) = store.get::<Transform>(id).copied() else { continue };
                t.pos[0] += 0.001 * f64::from(n);
                store.insert(id, t).expect("a transform");
                out.report.written.push((ComponentId::TRANSFORM, id));
            }
        }
        out
    }
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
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
    /// M2 F6 E: h at 16, so the settled state a fork starts from is the state at 16.
    fn horizon(&self) -> Option<Frame> {
        Some(Frame(16))
    }
}

fn config() -> ReplicaConfig {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config
}

fn genesis() -> World {
    genesis_of(1)
}

/// A live replica of `members` editors with no entries, stepped to 24, h at 16.
fn live_of(members: usize) -> ReplicaImpl<PeWorld> {
    let mut s = Source::default();
    let mut r = ReplicaImpl::new(PeWorld::new(genesis_of(members), DomainId(0)), config()).expect("a replica");
    r.advance(Frame(24), &mut s);
    r
}

fn live() -> ReplicaImpl<PeWorld> {
    live_of(1)
}

fn scenario(frames: u64) -> Scenario {
    Scenario { steps: vec![(1, Step::Edit(attach()))], frames, rollbacks: 8, seed: 7 }
}

fn run(leaky: bool, s: &Scenario) -> Result<pe_fork::test::Report, Refusal> {
    let factory = move |per_call: bool| -> Box<dyn ScriptRunner> { Box::new(Fake { leaky, per_call, memory: 0 }) };
    code_test(&live(), &Source::default(), config, LineId::origin(), me(), &factory, &candidate, s)
}

/// A script that keeps nothing between calls passes all three runs: run B's rollbacks and run C's resets change no
/// root, and the candidate ran (the balls moved).
#[test]
fn an_honest_script_passes_all_three_runs() {
    let r = run(false, &scenario(120)).expect("a report");
    assert!(r.passed(), "{r:?}");
    assert_eq!((r.start, r.runs_from, r.end), (Frame(16), Frame(17), Frame(137)), "one member: active after its frame");
    assert!(r.rollbacks.len() >= 4, "run B rolled back: {:?}", r.rollbacks);
    assert!(r.roots.windows(2).all(|w| w[0].1 != w[1].1), "the balls move: {:?}", r.roots);
}

/// A script that carries memory from one call to the next fails run C as `HiddenState`, naming the frame and rows;
/// run B, whose instances are reset per frame as live, still agrees with A.
#[test]
fn memory_carried_between_calls_is_hidden_state() {
    let r = run(true, &scenario(120)).expect("a report");
    assert!(!r.passed());
    let [Divergence::HiddenState { frame, rows }] = r.divergences.as_slice() else { panic!("{:?}", r.divergences) };
    assert!(frame.0 > 16 && frame.0 <= 32, "found at the first cut after it ran: {frame:?}");
    assert!(rows.iter().any(|(o, c)| *c == ComponentId::TRANSFORM && BALLS.contains(&o.to_u128())), "{rows:?}");
}

/// Assertions read run A's world: a passing and a failing one, and one on a field that doesn't exist. Too many frames,
/// and no agreed state, are refused.
#[test]
fn assertions_and_refusals() {
    let mut s = scenario(40);
    let x =
        |op, value| Assertion { object: oid(60), component: ComponentId::TRANSFORM, field: "pos".into(), op, value };
    s.steps = vec![
        (1, Step::Edit(attach())),
        (20, Step::Assert(x(Cmp::Gt, 0.0))),
        (20, Step::Assert(x(Cmp::Lt, 0.0))),
        (20, Step::Assert(Assertion { field: "nope".into(), ..x(Cmp::Eq, 0.0) })),
    ];
    let r = run(false, &s).expect("a report");
    let passed: Vec<bool> = r.assertions.iter().map(|c| c.passed).collect();
    assert_eq!(passed, [true, false, false]);
    assert!(r.assertions[2].got.as_ref().is_err_and(|e| e.contains("no field")), "{:?}", r.assertions[2]);
    assert!(!r.passed());
    assert_eq!(run(false, &scenario(1_801)).err(), Some(Refusal::TooManyFrames { asked: 1_801, max: 1_800 }));
    let fresh = ReplicaImpl::new(PeWorld::new(genesis(), DomainId(0)), config()).expect("a replica");
    let factory = |_| -> Box<dyn ScriptRunner> { Box::new(Fake { leaky: false, per_call: false, memory: 0 }) };
    // M2 F6 E: genesis is settled (no entry is stamped below frame 0), so a fresh replica's forks start there.
    let fresh =
        code_test(&fresh, &Source::default(), config, LineId::origin(), me(), &factory, &candidate, &scenario(10));
    assert_eq!(fresh.map(|r| r.start).ok(), Some(Frame(0)));
}

/// With two members, the fork's commit needs the other voter's attestation, which only the live session would give:
/// `code.test` stamps it in each fork, so the candidate activates and runs (@shader-reviewer's High on a5604652). A
/// leaky script is still caught, which it couldn't be if the candidate never ran.
#[test]
fn with_two_members_the_candidate_activates_and_runs() {
    let factory = |per_call: bool| -> Box<dyn ScriptRunner> { Box::new(Fake { leaky: true, per_call, memory: 0 }) };
    let r =
        code_test(&live_of(2), &Source::default(), config, LineId::origin(), me(), &factory, &candidate, &scenario(60))
            .expect("a report");
    assert_eq!(r.runs_from, Frame(18), "one frame more for the other voter's attestation");
    assert!(r.refused.is_empty(), "the attach isn't stale: {:?}", r.refused);
    assert!(matches!(r.divergences.as_slice(), [Divergence::HiddenState { .. }]), "it ran: {:?}", r.divergences);
}
