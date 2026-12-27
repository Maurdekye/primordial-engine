//! The logic stages through an injected runner (crate::logic): a fake runner without wasm, so these test the replica's
//! side only. pe-logic's runner has its own tests behind the `logic` feature.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::logic::{Fixture, ScriptEvent, ScriptRow, StageOutcome, StageWorld, Waited, conformance};
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl, ScriptRunner, event_kind};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Activation, ActivationKey, ActivationOutcome, ChainHead, Class, Cut, CutRef, DomainId, EffectCause, EffectKey,
    EffectKind, EntrySource, Frame, FrameView, Hash, HostTime, LineId, MemberKey, ObjectId, Offset, Outcome, Pos,
    Replica, RunnerIdentity, SignedEntry, Stage, Version, VoidedWhy,
};
use pe_sim::{Component, ComponentId, SimStore, Transform};
use pe_world::components::{BodyState, Collider, RigidBody, body_kind, shape_kind};
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::script::tag_desc;
use pe_world::{BlobRef, BlobStore, Claim, GENESIS, World, perm};

/// `event_kind`'s known-answer input.
const KNOWN: [u8; 32] = [7; 32];

/// The id of the asset member `i`'s `seq`-th entry creates as `New(0)` (world-model.md 7.9: derived from the entry).
fn asset_of(i: usize, seq: u64) -> [u8; 32] {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, i);
    let e = (0..seq).map(|_| b.next(Class::Edit, Frame(1), Bytes::new())).last().expect("seq >= 1").entry;
    pe_world::script::asset_created(e.line, e.author, e.chain, e.seq, 0)
}

/// The tests' script asset: the one member 0's first entry creates.
fn asset() -> [u8; 32] {
    asset_of(0, 1)
}
const MODULE: Hash = Hash([3; 32]);
const BALL: u128 = 60;
const MARKER: u128 = 70;
const K: u64 = 8;
/// The fake's fault code for a refused write: any code from 1 to 13 is world state.
const REFUSED: u8 = 7;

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

/// The mover's source archive (logic.md 4.1a): a commit carries it, and checks it, in the entry.
fn archive() -> Bytes {
    pe_world::script::pack_source(&[("src/lib.rs", b"// the mover\n".as_slice())]).expect("an archive").into()
}

/// The version hash V of the mover's one version, which its tag's id derives from: its archive's hash.
fn v1() -> Hash {
    Hash(BlobRef::of(&archive()).hash)
}

fn tag() -> ComponentId {
    tag_desc(&v1()).id()
}

/// The mover's code commit, stamped `at`: pending until a quorum attests it (logic.md 6.2a), and with one member its
/// author is that quorum, so it activates at the end of frame `at` and the mover runs from the next frame.
fn commit(b: &mut EntryBuilder, at: u64) -> SignedEntry {
    commit_activating(b, at, at)
}

/// The mover's code commit, stamped `at`, with `activate_at` (pe-world refuses one that isn't the stamp).
fn commit_activating(b: &mut EntryBuilder, at: u64, activate_at: u64) -> SignedEntry {
    let t = tx(vec![
        Op::Register { components: vec![tag_desc(&v1())], modes: vec![] },
        Op::commit_script(AssetTarget::New(0), None, archive(), Hash([1; 32]), Hash([2; 32]), MODULE, activate_at),
    ]);
    b.next(Class::Edit, Frame(at), Bytes::from(t.encode()))
}

fn edit(b: &mut EntryBuilder, at: u64, ops: Vec<Op>) -> SignedEntry {
    b.next(Class::Edit, Frame(at), Bytes::from(tx(ops).encode()))
}

fn applied(o: &Outcome) {
    assert!(matches!(o, Outcome::Applied { .. }), "refused: {o:?}");
}

/// A static floor (1) and a ball 1 m above it (`BALL`), with an editor (key 0).
fn floor_and_ball() -> World {
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys().key(0), perm::EDITOR);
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
    w.create(oid(BALL), None, MemberKey([1; 32]), GENESIS).expect("ball");
    w.insert(oid(BALL), Transform::at(pos(0.0, 1.0, 0.0))).expect("ball transform");
    let body = RigidBody {
        kind: body_kind::DYNAMIC,
        friction: 0.6,
        gravity_scale: 1.0,
        may_sleep: 1,
        ..RigidBody::STATIC_DEFAULT
    };
    w.insert(oid(BALL), body).expect("ball body");
    let ball = Collider {
        kind: shape_kind::SPHERE,
        density: 800.0,
        own_density: 1,
        size: [0.1, 0.0, 0.0],
        ..Collider::default()
    };
    w.insert(oid(BALL), ball).expect("ball shape");
    w
}

/// The floor and ball, the mover committed at frame 0 and its tag on the ball: a world with a script from the start.
/// The commit activates at the end of frame 0 (6.2a), so the mover runs from frame 1.
fn scripted() -> World {
    let mut w = floor_and_ball();
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    applied(&w.apply_edit(Frame(0), &commit(&mut b, 0)).0);
    assert_eq!(w.end_frame(Frame(0)).activated.len(), 1, "the one member is its quorum");
    let tag_row = Row { component: tag(), instance: 0, bytes: vec![] };
    applied(
        &w.apply_edit(Frame(0), &edit(&mut b, 0, vec![Op::SetRow { id: Target::Existing(oid(BALL)), row: tag_row }])).0,
    );
    assert_eq!(w.modules().len(), 1);
    w
}

/// A script runner without wasm: each script whose module it holds moves every object carrying the script's tag 1 cm
/// along x before the physics (a `Transform` write, which the world's check must accept for the whole call, or the
/// call faults and writes nothing), and emits a `ping` from each after it, with the frame's number. Stateless.
struct Mover {
    holds: Hash,
    /// Each move also adds the object's `BodyState` vertical speed, so the script reads the rows a root writes.
    reads_state: bool,
}

impl ScriptRunner for Mover {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"the test mover, version 1")
    }

    fn holds(&self, module: &Hash) -> bool {
        *module == self.holds
    }

    fn module(&self, module: &Hash) -> Option<Bytes> {
        self.holds(module).then(|| Bytes::from_static(b"mover"))
    }

    fn run_stage(
        &mut self,
        stage: Stage,
        scripts: &[ScriptRow],
        store: &mut SimStore,
        w: &StageWorld<'_>,
    ) -> StageOutcome {
        let mut out = StageOutcome::default();
        for s in scripts.iter().filter(|s| !w.faulted.contains(&s.asset)) {
            if s.module != self.holds {
                out.missing.push(s.asset);
                continue;
            }
            let tagged: Vec<ObjectId> = store.rows(tag_desc(&s.version).id()).map(|(id, _)| id).collect();
            if stage == Stage::LogicPostPhysics {
                for &object in &tagged {
                    let bytes = w.frame.0.to_le_bytes().to_vec();
                    out.events.push(ScriptEvent {
                        asset: s.asset,
                        system: "pinger".into(),
                        name: "ping".into(),
                        object,
                        bytes,
                    });
                }
                continue;
            }
            let mut moved = Vec::new();
            for &id in &tagged {
                let Some(mut t) = store.get::<Transform>(id).copied() else { continue };
                let speed =
                    store.get::<BodyState>(id).filter(|_| self.reads_state).map_or(0.0, |b| f64::from(b.linear[1]));
                t.pos[0] += 0.01 + 0.001 * speed;
                moved.push((id, t));
            }
            if moved.iter().any(|(id, t)| (w.check)(ComponentId::TRANSFORM, *id, bytemuck::bytes_of(t)).is_err()) {
                out.report.faults.push((s.asset, REFUSED));
                continue;
            }
            for (id, t) in moved {
                store.insert(id, t).expect("a transform");
                out.report.written.push((ComponentId::TRANSFORM, id));
            }
        }
        out
    }
}

fn mover() -> Box<dyn ScriptRunner> {
    Box::new(Mover { holds: MODULE, reads_state: false })
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
    /// The history horizon it gives (v0.1.3 P2).
    horizon: Option<Frame>,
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
    fn horizon(&self) -> Option<Frame> {
        self.horizon
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
}

const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

fn replica_of(world: World) -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica")
}

/// The live history's root at every grid frame to `to` (`grid_root`: a re-step's left to the keyframe, E3).
fn roots(r: &mut ReplicaImpl<PeWorld>, to: u64) -> Vec<(u64, Hash)> {
    (0..=to).step_by(K as usize).filter_map(|f| r.grid_root(Frame(f)).map(|h| (f, h))).collect()
}

fn ball_x(r: &ReplicaImpl<PeWorld>) -> f64 {
    let at = r.world().world().store().world_transform(oid(BALL)).expect("the ball").pos;
    (at - Pos::ORIGIN).0[0]
}

fn ping(frame: u64) -> EffectKey {
    let kind = EffectKind::Script(event_kind(&asset(), "ping"));
    EffectKey { frame: Frame(frame), cause: EffectCause::Logic, object: oid(BALL), kind, ordinal: 0 }
}

fn keys_of(view: &FrameView) -> Vec<EffectKey> {
    view.effects.iter().map(|e| e.key).collect()
}

/// A script runs in both logic stages: what it writes before the physics reaches the body (the ball moves 1 cm along x
/// each frame while it falls), and what it emits after reaches the view once, as S5 script effects. It runs from frame
/// 1: its commit activated at the end of frame 0 (logic.md 6.2a).
#[test]
fn scripts_run_around_the_physics_and_their_events_become_effects() {
    let mut s = Source::default();
    let mut r = replica_of(scripted()).with_runner(mover());
    r.advance(Frame(30), &mut s);
    assert_eq!((r.frame(), r.faults()), (Frame(30), 0));
    assert!((ball_x(&r) - 0.29).abs() < 1e-4, "moved 29 times, in frames 1 to 29: {}", ball_x(&r));
    let body = r.physics().pose(oid(BALL)).expect("the ball's body").position;
    assert!((body[0] - 0.29).abs() < 1e-4, "the body follows the script's moves: {body:?}");
    let view = r.view();
    assert_eq!(keys_of(&view), (1..30).map(ping).collect::<Vec<_>>());
    for (e, f) in view.effects.iter().zip(1u64..) {
        assert_eq!(e.data, Bytes::from(f.to_le_bytes().to_vec()));
        assert!(!e.own && !e.resimulated && e.trigger_arrived.is_none());
    }
    assert!(view.retracted.is_empty());
    assert_eq!(r.runner_identity(), Some(RunnerIdentity(Bytes::from_static(b"the test mover, version 1"))));
    assert_eq!(r.script_counts().missing, 0);
}

/// A late entry rolls the replica back across scripted frames: the replay reaches the roots the in-order run reached,
/// and a view never carries a script effect twice.
#[test]
fn a_rollback_replays_the_scripts_to_the_same_roots_and_carries_each_effect_once() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let drop_at = |x: f64| {
        let body =
            RigidBody { kind: body_kind::DYNAMIC, friction: 0.6, gravity_scale: 1.0, ..RigidBody::STATIC_DEFAULT };
        let shape = Collider {
            kind: shape_kind::SPHERE,
            density: 800.0,
            own_density: 1,
            size: [0.1, 0.0, 0.0],
            ..Collider::default()
        };
        let rows = vec![
            Row {
                component: Transform::ID,
                instance: 0,
                bytes: bytemuck::bytes_of(&Transform::at(pos(x, 1.0, 0.0))).to_vec(),
            },
            Row { component: RigidBody::ID, instance: 0, bytes: bytemuck::bytes_of(&body).to_vec() },
            Row { component: Collider::ID, instance: 0, bytes: bytemuck::bytes_of(&shape).to_vec() },
        ];
        vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }]
    };
    let late = edit(&mut b, 12, drop_at(0.05));

    let mut all = Source::default();
    all.add(late.clone());
    let mut a = replica_of(scripted()).with_runner(mover());
    a.advance(Frame(40), &mut all);
    assert_eq!(a.faults(), 0);

    let mut s = Source::default();
    let mut r = replica_of(scripted()).with_runner(mover());
    r.advance(Frame(30), &mut s);
    let first = keys_of(&r.view());
    s.add(late);
    let adv = r.advance(Frame(40), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 12), "rolled back: {adv:?}");
    assert_eq!(roots(&mut r, 40), roots(&mut a, 40));
    assert_eq!(r.faults(), 0);
    let second = keys_of(&r.view());
    assert_eq!(first, (1..30).map(ping).collect::<Vec<_>>());
    assert_eq!(second, (30..40).map(ping).collect::<Vec<_>>(), "the replayed frames' pings were carried already");
    assert!(r.view().retracted.is_empty());
}

/// A script's removal (world-model.md 7.9a) that arrives late steps the replica back: the script did nothing from its frame
/// on, so the pings since are taken back, and the roots are those of a machine that had it in time. The script brought
/// back a second later under its own id runs again, on the object that is marked again.
#[test]
fn a_late_removal_of_a_script_reaches_the_roots_of_one_in_time() {
    let mut b = EntryBuilder::new(&keys(), 0);
    let base = scripted().modules()[&asset()].version;
    let removed = edit(&mut b, 12, vec![Op::RemoveScript { script: asset(), base }]);
    let mut t = tx(vec![
        Op::Register { components: vec![tag_desc(&v1())], modes: vec![] },
        Op::commit_script(AssetTarget::Existing(asset()), None, archive(), Hash([1; 32]), Hash([2; 32]), MODULE, 40),
    ]);
    t.ops.extend(tag_ball());
    let back = b.next(Class::Edit, Frame(40), Bytes::from(t.encode()));

    let mut all = Source::default();
    all.add(removed.clone());
    all.add(back.clone());
    let mut a = replica_of(scripted()).with_runner(mover());
    a.advance(Frame(60), &mut all);
    for e in [&removed, &back] {
        applied(&a.outcome(&e.id()).expect("stepped").1);
    }
    assert!((ball_x(&a) - 0.30).abs() < 1e-4, "frames 1 to 11, then 41 to 59: {}", ball_x(&a));

    let mut s = Source::default();
    let mut r = replica_of(scripted()).with_runner(mover());
    r.advance(Frame(30), &mut s);
    s.add(removed);
    r.advance(Frame(35), &mut s);
    assert_eq!(r.view().retracted, (12..30).map(ping).collect::<Vec<_>>());
    s.add(back);
    r.advance(Frame(60), &mut s);
    assert_eq!(roots(&mut r, 60), roots(&mut a, 60));
    assert_eq!((r.faults(), a.faults(), r.script_counts().missing), (0, 0, 0));
}

/// A replay that no longer emits an event retracts it: a late delete of the ball at frame 20 takes back the pings the
/// view carried for frames 20 to 29.
#[test]
fn a_replay_that_drops_an_event_retracts_it() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let delete = edit(&mut b, 20, vec![Op::Delete { id: Target::Existing(oid(BALL)) }]);
    let mut s = Source::default();
    let mut r = replica_of(scripted()).with_runner(mover());
    r.advance(Frame(30), &mut s);
    s.add(delete);
    r.advance(Frame(40), &mut s);
    let view = r.view();
    assert!(view.effects.is_empty(), "nothing left to ping: {:?}", keys_of(&view));
    let retracted: BTreeSet<EffectKey> = view.retracted.iter().copied().collect();
    assert_eq!(retracted, (20..30).map(ping).collect::<BTreeSet<_>>());
    assert_eq!(r.faults(), 0);
}

/// Without a runner, a replica refuses to step a world with scripts: it stays at its frame, with one fault for the
/// stop, however often it is asked. It never steps the world as one without scripts.
#[test]
fn without_a_runner_a_world_with_scripts_is_not_stepped() {
    let mut s = Source::default();
    let mut r = replica_of(scripted());
    let root = r.live_root(Frame(0));
    r.advance(Frame(10), &mut s);
    r.advance(Frame(20), &mut s);
    assert_eq!((r.frame(), r.faults()), (Frame(0), 1));
    assert_eq!(r.live_root(Frame(0)), root);
    assert!((ball_x(&r)).abs() < 1e-9, "nothing ran");
    assert_eq!(r.runner_identity(), None);
}

/// The runner's identity and its modules reach S2's provided methods (v1.7) through `dyn Replica`, as the hello and a
/// fault bundle ask for them, not only through the concrete type (@engine-architect's Low 4 on 4ac9019f). Without a
/// runner, both are `None`.
#[test]
fn the_runner_s_identity_and_modules_reach_s2_through_dyn_replica() {
    let with: Box<dyn Replica> = Box::new(replica_of(scripted()).with_runner(mover()));
    assert_eq!(with.runner_identity(), Some(RunnerIdentity(Bytes::from_static(b"the test mover, version 1"))));
    assert_eq!(with.module(&MODULE), Some(Bytes::from_static(b"mover")));
    assert_eq!(with.module(&Hash([9; 32])), None, "a module it doesn't hold");
    let without: Box<dyn Replica> = Box::new(replica_of(scripted()));
    assert_eq!((without.runner_identity(), without.module(&MODULE)), (None, None));
}

/// Without a runner, a replica steps a world without scripts through the frame of a code commit, which only makes it
/// pending, and stops at the next frame: with one member the commit activates at the end of its frame, and its script
/// would run from the next (logic.md 6.2a). With a runner, the script runs from there, once its tag is on the ball.
#[test]
fn without_a_runner_the_replica_stops_once_a_code_commit_activates() {
    let keys = keys();
    let entries = || {
        let mut b = EntryBuilder::new(&keys, 0);
        let mut s = Source::default();
        s.add(commit(&mut b, 5));
        let tag_row = Row { component: tag(), instance: 0, bytes: vec![] };
        s.add(edit(&mut b, 6, vec![Op::SetRow { id: Target::Existing(oid(BALL)), row: tag_row }]));
        s
    };
    let mut s = entries();
    let mut bare = replica_of(floor_and_ball());
    bare.advance(Frame(10), &mut s);
    assert_eq!((bare.frame(), bare.faults()), (Frame(6), 1));
    assert_eq!(bare.world().world().modules()[&asset()].activate_at, Frame(6));

    let mut s = entries();
    let mut r = replica_of(floor_and_ball()).with_runner(mover());
    r.advance(Frame(10), &mut s);
    assert_eq!((r.frame(), r.faults()), (Frame(10), 0));
    assert!((ball_x(&r) - 0.04).abs() < 1e-4, "moved in frames 6 to 9: {}", ball_x(&r));
    assert_eq!(keys_of(&r.view()), (6..10).map(ping).collect::<Vec<_>>());
}

/// Without a runner, a replica steps through a pending code commit: only an active modules row needs a runner (logic.md
/// 6.2a). With two members the author's own attestation is not a quorum, so the commit at 5 stays pending until the
/// second member's attestation at 12 activates it at that frame's end, and the replica stops at 13, the first frame
/// its script would run in. A commit pe-world refuses, here one activating after its stamp, never stops it.
#[test]
fn without_a_runner_a_pending_commit_does_not_stop_the_replica_until_it_activates() {
    let keys = keys();
    let (mut author, mut voter) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    let mut s = Source::default();
    s.add(commit_activating(&mut author, 3, 9));
    s.add(commit(&mut author, 5));
    // The refused commit was the author's first entry, so the asset is its second's.
    let asset = asset_of(0, 2);
    s.add(edit(&mut voter, 12, vec![Op::AttestBuild { script: asset, version: v1(), module: MODULE }]));
    let mut bare = replica_of(world);
    bare.advance(Frame(20), &mut s);
    assert_eq!((bare.frame(), bare.faults()), (Frame(13), 1));
    assert_eq!(bare.world().world().modules()[&asset].activate_at, Frame(13));
}

/// A script's move of an object without a body reaches the physics of the bodies beneath it (@engine-architect's
/// Medium on 4ac9019f): the mover carries a parent with no body, and the static platform beneath it goes along.
#[test]
fn a_script_moving_a_parent_without_a_body_carries_the_bodies_beneath_it() {
    const PARENT: u128 = 90;
    const PLATFORM: u128 = 91;
    let mut w = floor_and_ball();
    w.create(oid(PARENT), None, MemberKey([1; 32]), GENESIS).expect("a parent");
    w.insert(oid(PARENT), Transform::at(pos(0.0, 0.0, 0.0))).expect("its transform");
    w.create(oid(PLATFORM), Some(oid(PARENT)), MemberKey([1; 32]), GENESIS).expect("a platform");
    w.insert(oid(PLATFORM), Transform::at(pos(3.0, 2.0, 0.0))).expect("its transform");
    w.insert(oid(PLATFORM), RigidBody { friction: 0.6, ..RigidBody::STATIC_DEFAULT }).expect("a static body");
    let slab = Collider {
        kind: shape_kind::BOX,
        density: 500.0,
        own_density: 1,
        size: [1.0, 0.1, 1.0],
        ..Collider::default()
    };
    w.insert(oid(PLATFORM), slab).expect("its shape");
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    applied(&w.apply_edit(Frame(0), &commit(&mut b, 0)).0);
    assert_eq!(w.end_frame(Frame(0)).activated.len(), 1, "active from frame 1 (6.2a)");
    let tag_row = Row { component: tag(), instance: 0, bytes: vec![] };
    let tagged = edit(&mut b, 0, vec![Op::SetRow { id: Target::Existing(oid(PARENT)), row: tag_row }]);
    applied(&w.apply_edit(Frame(0), &tagged).0);
    let mut r = replica_of(w).with_runner(mover());
    r.advance(Frame(10), &mut Source::default());
    assert_eq!((r.frame(), r.faults()), (Frame(10), 0));
    let at = r.physics().pose(oid(PLATFORM)).expect("the platform's body").position;
    assert!((at[0] - 3.09).abs() < 1e-4, "the platform's body went with its parent, frames 1 to 9: {at:?}");
}

/// Each object carrying the script's tag emits `pop` after the physics and is removed in the same stage.
struct Popper;

impl ScriptRunner for Popper {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"the test popper, version 1")
    }

    fn holds(&self, module: &Hash) -> bool {
        *module == MODULE
    }

    fn module(&self, _: &Hash) -> Option<Bytes> {
        None
    }

    fn run_stage(
        &mut self,
        stage: Stage,
        scripts: &[ScriptRow],
        store: &mut SimStore,
        _: &StageWorld<'_>,
    ) -> StageOutcome {
        let mut out = StageOutcome::default();
        if stage != Stage::LogicPostPhysics {
            return out;
        }
        for s in scripts {
            for object in store.rows(tag_desc(&s.version).id()).map(|(id, _)| id).collect::<Vec<_>>() {
                let event =
                    ScriptEvent { asset: s.asset, system: "popper".into(), name: "pop".into(), object, bytes: vec![] };
                out.events.push(event);
                store.destroy(object).expect("removed");
                out.report.removed.push(object);
            }
        }
        out
    }
}

/// An event whose emitter the stage removed plays where the emitter was at the stage's start, not at the origin
/// (@engine-architect's Low 1 on 4ac9019f).
#[test]
fn an_event_from_an_object_the_stage_removed_plays_where_it_was() {
    let mut r = replica_of(scripted()).with_runner(Box::new(Popper));
    r.advance(Frame(2), &mut Source::default());
    assert_eq!((r.frame(), r.faults()), (Frame(2), 0), "the popper first runs at frame 1");
    assert!(!r.world().world().store().exists(oid(BALL)), "popped");
    let view = r.view();
    assert_eq!(view.effects.len(), 1);
    let at = (view.effects[0].at - Pos::ORIGIN).0;
    assert!(at[0].abs() < 1e-6 && (at[1] - 1.0).abs() < 0.01, "where the ball was: {at:?}");
}

/// `event_kind`'s known answer, so that a change to it or to the hash it reads shows (@engine-architect's test gap):
/// the first 8 bytes, little-endian, of `Hash::of("pe.script.event", asset ++ name)`.
#[test]
fn event_kind_has_its_known_answer() {
    assert_eq!(event_kind(&KNOWN, "ping"), 9_909_364_129_443_047_667);
    let mut b = KNOWN.to_vec();
    b.extend_from_slice(b"ping");
    let h = Hash::of("pe.script.event", &b);
    assert_eq!(event_kind(&KNOWN, "ping"), u64::from_le_bytes(h.0[..8].try_into().unwrap()));
    assert_ne!(event_kind(&KNOWN, "ping"), event_kind(&KNOWN, "pong"));
    assert_ne!(event_kind(&KNOWN, "ping"), event_kind(&[8; 32], "ping"));
}

/// A script whose module this machine lacks does not run here, and each skipped run is counted: a build fault on
/// this machine, never world state.
#[test]
fn a_script_whose_module_is_missing_does_not_run_and_is_counted() {
    let mut s = Source::default();
    let mut r = replica_of(scripted()).with_runner(Box::new(Mover { holds: Hash([4; 32]), reads_state: false }));
    r.advance(Frame(10), &mut s);
    assert_eq!((r.frame(), r.faults()), (Frame(10), 0));
    assert!(ball_x(&r).abs() < 1e-9, "never moved");
    assert!(r.view().effects.is_empty());
    assert_eq!(r.script_counts().missing, 18, "two stages a frame, frames 1 to 9");
}

/// A script's fault is world state: the world refuses a held object's pose from a script, the call faults, the
/// modules row records the frame and code, and the script runs no more. A replay from the start agrees.
#[test]
fn a_script_fault_is_world_state_and_stops_the_script() {
    let mut world = scripted();
    let agent = keys().key(1);
    let claim = Claim { hand: ObjectId::NONE, member: agent, since: Frame(0), until: Frame(1000) };
    world.set_claim(oid(BALL), claim).expect("held by an agent");
    let mut s = Source::default();
    let mut r = replica_of(world.clone()).with_runner(mover());
    r.advance(Frame(16), &mut s);
    assert_eq!(r.faults(), 0);
    let row = &r.world().world().modules()[&asset()];
    assert_eq!(row.faulted, Some((Frame(1), REFUSED)), "its first frame");
    assert!(ball_x(&r).abs() < 1e-9, "the held ball was never moved");
    assert!(r.view().effects.is_empty(), "faulted before its first ping");

    let mut again = replica_of(world).with_runner(mover());
    again.advance(Frame(16), &mut Source::default());
    assert_eq!(roots(&mut again, 16), roots(&mut r, 16));
}

/// A replay that adds an event carries it, marked re-simulated and with no trigger time, so the view never plays it
/// (D6). The frames past the old present carry theirs as first simulations, and the ball's replayed pings are not
/// carried again.
#[test]
fn a_replay_that_adds_an_event_carries_it_marked_resimulated() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let at = bytemuck::bytes_of(&Transform::at(pos(2.0, 0.5, 0.0))).to_vec();
    let rows = vec![
        Row { component: Transform::ID, instance: 0, bytes: at },
        Row { component: tag(), instance: 0, bytes: vec![] },
    ];
    let marker = edit(&mut b, 20, vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }]);
    let mut s = Source::default();
    let mut r = replica_of(scripted()).with_runner(mover());
    r.advance(Frame(30), &mut s);
    s.add(marker);
    r.advance(Frame(40), &mut s);
    assert_eq!(r.faults(), 0);
    let view = r.view();
    let new: Vec<_> = view.effects.iter().filter(|e| e.key.object != oid(BALL)).collect();
    assert_eq!(new.iter().map(|e| e.key.frame.0).collect::<Vec<_>>(), (20..40).collect::<Vec<_>>());
    assert!(new.iter().all(|e| e.resimulated == (e.key.frame.0 < 30) && e.trigger_arrived.is_none()), "{new:?}");
    let ball: Vec<u64> = view.effects.iter().filter(|e| e.key.object == oid(BALL)).map(|e| e.key.frame.0).collect();
    assert_eq!(ball, (30..40).collect::<Vec<_>>());
    assert!(view.retracted.is_empty());
}

fn cut_at(entries: &[SignedEntry], height: u64, frame: u64) -> Cut {
    let mut heads: BTreeMap<_, ChainHead> = BTreeMap::new();
    for e in entries.iter().filter(|e| e.entry.stamp.0 < frame) {
        let h = ChainHead { chain: e.entry.chain, author: e.entry.author, seq: e.entry.seq, entry: e.id() };
        if heads.get(&h.chain).is_none_or(|old| old.seq < h.seq) {
            heads.insert(h.chain, h);
        }
    }
    Cut { at: CutRef { line: LineId::origin(), height, frame: Frame(frame) }, heads: heads.into_values().collect() }
}

/// A stop is over once the live history passes it, so a later stop at the same frame counts again (Low 2): the code
/// commit at frame 5 is withdrawn, the replica steps on past it, and a second commit there stops it again, each time
/// at 6, where the commit activated.
#[test]
fn without_a_runner_a_stop_passed_and_met_again_counts_again() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let mut s = Source::default();
    s.add(commit(&mut b, 5));
    let mut r = replica_of(floor_and_ball());
    r.advance(Frame(10), &mut s);
    assert_eq!((r.frame(), r.faults()), (Frame(6), 1));
    s.entries.clear();
    s.changed = Some(Frame(5));
    r.advance(Frame(10), &mut s);
    assert_eq!((r.frame(), r.faults()), (Frame(10), 1));
    s.add(commit(&mut b, 5));
    r.advance(Frame(20), &mut s);
    assert_eq!((r.frame(), r.faults()), (Frame(6), 2));
}

/// A late entry the final cut leaves out was stepped live: as the cut goes final, `finalize` re-bases the live state on
/// the cut-exact floor (`rebase_on_floor`), and the next view compares the frames it re-based with what the views
/// carried there, as a replay's (@engine-architect's Low 3 on 4ac9019f). Here the late entry deleted the ball at 20, so
/// the live history had no ping from 20 on, and the cut-exact history has one each frame.
#[test]
fn a_floor_re_based_over_a_late_entry_carries_the_effects_of_the_frames_it_re_based() {
    let mut clean = replica_of(scripted()).with_runner(mover());
    clean.advance(Frame(48), &mut Source::default());
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let late = edit(&mut b, 20, vec![Op::Delete { id: Target::Existing(oid(BALL)) }]);
    let mut s = Source::default();
    s.add(late.clone());
    let mut a = replica_of(scripted()).with_runner(mover());
    a.advance(Frame(48), &mut s);
    applied(&a.outcome(&late.id()).expect("stepped").1);
    assert_eq!(keys_of(&a.view()), (1..20).map(ping).collect::<Vec<_>>(), "no ball from 20");
    // S3 voids the late entry as the cut at 24 goes final, and reports the change.
    s.entries.clear();
    s.changed = Some(Frame(20));
    let (c24, r24) = (cut_at(&[], 3, 24), clean.live_root(Frame(24)).expect("at 24"));
    assert_eq!(a.root_of_cut(&c24, &s), Ok(r24));
    a.advance(Frame(48), &mut s);
    let view = a.view();
    assert_eq!(keys_of(&view), (20..48).map(ping).collect::<Vec<_>>(), "the re-based frames' pings, then the rest");
    assert!(view.effects.iter().all(|e| e.resimulated), "every frame from 20 was stepped before");
    assert!(view.retracted.is_empty());
    let from_24 = |r: &mut ReplicaImpl<PeWorld>| roots(r, 48).into_iter().filter(|x| x.0 >= 24).collect::<Vec<_>>();
    assert_eq!(from_24(&mut a), from_24(&mut clean));
    assert_eq!(a.faults(), 0, "S3's report inside [20, 24) is excused");
}

fn rows_of(w: &World) -> Vec<ScriptRow> {
    let row = |(&asset, m): (&[u8; 32], &pe_world::script::ModuleRow)| ScriptRow {
        asset,
        module: m.author_module,
        version: m.v(),
        components: m.components.clone(),
        born: Frame(m.born),
        activated: Frame(m.changed),
        guest: false,
    };
    w.modules().iter().map(row).collect()
}

/// `w`'s store and scripts for the conformance check, and a script whose module no runner holds.
fn fixture_of(w: &World) -> Fixture {
    let mut scripts = rows_of(w);
    scripts.push(ScriptRow {
        asset: [8; 32],
        module: Hash([4; 32]),
        version: v1(),
        components: vec![tag()],
        born: Frame(0),
        activated: Frame(0),
        guest: false,
    });
    Fixture { store: w.store().clone(), scripts, line: LineId::origin(), rate_hz: 60, frames: 8 }
}

/// The test's own runner passes the check every runner passes (crate::logic::conformance).
#[test]
fn the_fake_runner_conforms() {
    conformance(&mover, &fixture_of(&scripted())).expect("the mover conforms");
}

/// A runner whose results depend on what it ran before fails the check: two fresh ones agree with each other, but a
/// replay from a saved store does not match the first run.
#[test]
fn a_runner_that_remembers_fails_the_conformance_check() {
    struct Remembering {
        inner: Mover,
        stages: u32,
    }
    impl ScriptRunner for Remembering {
        fn identity(&self) -> Bytes {
            self.inner.identity()
        }
        fn holds(&self, module: &Hash) -> bool {
            self.inner.holds(module)
        }
        fn module(&self, module: &Hash) -> Option<Bytes> {
            self.inner.module(module)
        }
        fn run_stage(
            &mut self,
            stage: Stage,
            scripts: &[ScriptRow],
            store: &mut SimStore,
            w: &StageWorld<'_>,
        ) -> StageOutcome {
            self.stages += 1;
            let mut out = self.inner.run_stage(stage, scripts, store, w);
            if self.stages > 12 {
                out.events.clear();
            }
            out
        }
    }
    let make = || {
        Box::new(Remembering { inner: Mover { holds: MODULE, reads_state: false }, stages: 0 }) as Box<dyn ScriptRunner>
    };
    let err = conformance(&make, &fixture_of(&scripted())).expect_err("it remembers");
    assert!(err.contains("replay"), "{err}");
}

// ---- the author's prediction of its own code commit (logic.md 6.2a's option (i)) --------------------------------

/// A replica with the mover, whose local member is `local`: the author whose own commits it predicts.
fn replica_for(world: World, local: Option<MemberKey>) -> ReplicaImpl<PeWorld> {
    replica_keeping(world, local, true)
}

/// `skip_replay_roots` off keeps a root at every re-stepped grid frame, for a replica that re-steps more cuts than
/// the ring keeps for votes (E3's bound, 32) and is then compared at every frame, with no vote in between.
fn replica_keeping(world: World, local: Option<MemberKey>, skip_replay_roots: bool) -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    config.local = local;
    config.skip_replay_roots = skip_replay_roots;
    ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica").with_runner(mover())
}

/// Two editors: A (key 0) commits the mover at frame 5 and puts its tag on the ball at 6 and again at 13. Then B
/// (key 1) decides the commit at 12 with `decide`.
fn predicted_entries(decide: impl FnOnce(&mut EntryBuilder) -> SignedEntry) -> (World, Source) {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    let tag_row = || Row { component: tag(), instance: 0, bytes: vec![] };
    let mut s = Source::default();
    s.add(commit(&mut a, 5));
    s.add(edit(&mut a, 6, vec![Op::SetRow { id: Target::Existing(oid(BALL)), row: tag_row() }]));
    s.add(decide(&mut b));
    s.add(edit(&mut a, 13, vec![Op::SetRow { id: Target::Existing(oid(BALL)), row: tag_row() }]));
    (world, s)
}

/// P1's base rule keeps C4's guard (@fable-reviewer, on the v0.1.3 design note): while A predicts its own commit, a
/// live keyframe at or above the prediction's first frame (6) is the preview's, which no other member's world holds,
/// so it is no base for any set, even one whose vector it has. Below 6 the ring's keyframes are bases as usual, and
/// once B's attestation ends the prediction, the re-stepped keyframes from 6 are too.
#[test]
fn a_keyframe_of_the_author_s_own_preview_is_no_base() {
    let attest =
        |b: &mut EntryBuilder| edit(b, 12, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]);
    let (world, mut s) = predicted_entries(attest);
    let below = |s: &Source, k: u64| {
        let mut v = pe_replica::vector::Vector::default();
        for f in 0..k {
            v.fold_entries(Frame(f), s.entries_at(Frame(f)).unwrap_or_default());
        }
        v
    };
    let mut author = replica_for(world, Some(keys().key(0)));
    author.advance(Frame(11), &mut s);
    assert_eq!(author.predicted_from(), Some(Frame(6)));
    let bases: Vec<u64> = (0..=11).filter(|&k| author.valid_base(Frame(k), &below(&s, k))).collect();
    assert!(!bases.is_empty() && bases.iter().all(|&k| k < 6), "only keyframes below the preview: {bases:?}");
    assert_eq!(author.vector(), &below(&s, 11), "the live vector holds the same entries all the same");
    author.advance(Frame(16), &mut s);
    assert_eq!(author.predicted_from(), None);
    let after: Vec<u64> = (6..=16).filter(|&k| author.valid_base(Frame(k), &below(&s, k))).collect();
    assert!(!after.is_empty(), "a re-stepped keyframe from 6 is a base once the prediction is over");
    assert_eq!(author.faults(), 0);
}

/// The vector of the source's entries stepped below `k`, each at its stamp (P1).
fn vector_below(s: &Source, k: u64) -> pe_replica::vector::Vector {
    let mut v = pe_replica::vector::Vector::default();
    for f in 0..k {
        v.fold_entries(Frame(f), s.entries_at(Frame(f)).unwrap_or_default());
    }
    v
}

/// v0.1.3 P2 keeps C4 for derived states (@fable-reviewer, @engine-architect): while A predicts its own commit from 6
/// until B attests it at 60, a keyframe the trim lets go becomes a derived state only below 6. Once the prediction
/// ends, the re-stepped keyframes from 6 become derived states as they age, and each is a base for the set.
#[test]
fn no_derived_state_holds_the_author_s_preview() {
    let attest =
        |b: &mut EntryBuilder| edit(b, 60, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]);
    let (world, mut s) = predicted_entries(attest);
    s.horizon = Some(Frame(0));
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    config.local = Some(keys().key(0));
    config.kept = pe_replica::KeptPolicy { every: 2, window: 10_000, max_bytes: usize::MAX };
    let mut author =
        ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica").with_runner(mover());
    for f in (4..=56).step_by(4) {
        author.advance(Frame(f), &mut s);
    }
    assert_eq!(author.predicted_from(), Some(Frame(6)));
    let during = author.derived_states();
    assert!(!during.is_empty() && during.iter().all(|k| k.0 < 6), "only below the preview: {during:?}");
    for f in (60..=120).step_by(4) {
        author.advance(Frame(f), &mut s);
    }
    assert_eq!(author.predicted_from(), None);
    let after = author.derived_states();
    assert!(after.iter().any(|k| k.0 >= 6), "re-stepped keyframes from 6 once the prediction is over: {after:?}");
    for &k in &after {
        assert!(author.valid_base(k, &vector_below(&s, k.0)), "the derived state at {k:?}");
    }
    assert_eq!(author.faults(), 0);
}

/// P2 (@fable-reviewer): the floor and the horizon pass the preview's first frame while A still predicts. The tail is
/// then a certified state at or above 6, and the ring's own keyframe at its frame is the preview's. When the
/// prediction ends, every ring keyframe from 6 up to the floor goes, that one included, so nothing the preview made is
/// left below the floor to pass the base rule once `predicted_from` is `None`.
#[test]
fn the_end_of_a_prediction_takes_the_preview_s_keyframes_below_the_floor() {
    let attest =
        |b: &mut EntryBuilder| edit(b, 60, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]);
    let (world, mut s) = predicted_entries(attest);
    let (_, mut ps) = predicted_entries(attest);
    s.horizon = Some(Frame(40));
    let mut plain = replica_for(world.clone(), None);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    config.local = Some(keys().key(0));
    config.kept = pe_replica::KeptPolicy { every: 2, window: 10_000, max_bytes: usize::MAX };
    let mut author =
        ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica").with_runner(mover());
    // M2 F6 E: the floor follows the present to 48 by time (D2), as finalizing each cut moved it, then stays.
    author.set_on_loop_cap(0);
    for f in (K..=48).step_by(K as usize) {
        plain.advance(Frame(f), &mut ps);
        author.advance(Frame(f), &mut s);
    }
    author.set_on_loop_cap(u64::MAX);
    author.advance(Frame(56), &mut s);
    assert_eq!(author.predicted_from(), Some(Frame(6)));
    let floor = author.floor_frame();
    assert_eq!(floor, Frame(48));
    let below: Vec<Frame> = author.ring_frames().into_iter().filter(|f| *f < floor).collect();
    assert!(below.iter().any(|f| f.0 >= 6), "the preview's keyframes below the floor: {below:?}");
    for f in (60..=72).step_by(4) {
        author.advance(Frame(f), &mut s);
    }
    assert_eq!(author.predicted_from(), None);
    let left: Vec<Frame> = author.ring_frames().into_iter().filter(|f| *f < floor && f.0 >= 6).collect();
    assert!(left.is_empty(), "none of the preview's keyframes left below the floor: {left:?}");
    assert_eq!(author.horizon_seen().2, 0, "the prediction's end is not a horizon violation");
    assert_eq!(author.faults(), 0);
}

/// L4 piece 1 keeps the live keyframe at a final cut only where no preview reaches the cut (C4's guard, as the base
/// rule's) and in a world without scripts (@engine-architect). Here the world's first code commit is A's own, predicted
/// from 6, and A finalizes cuts at and above 6 while it predicts, the first one before it has stepped one of the cut's
/// entries (B's at 10, which reaches A late), so its live history is not the cut's. Each final cut agrees with a
/// replica that never predicted, and the floor's keyframe holds the held root's state (in debug, `check_kept_key`
/// asserts it whenever the live key is kept). Once B's attestation ends the prediction, the roots are the plain
/// replica's.
///
/// This row has no red, and can't: under a code preview, a live key with the held state's vector means the live
/// history stepped exactly the cut's entries (`first_difference` compares the stepped entry ids frame by frame, which
/// the vector folds), so `move_floor`'s preview branch takes the cut, and its other branch sees a preview only where
/// the vectors differ and no live key is kept. It documents the case for the next change to that branch.
#[test]
fn a_final_cut_under_the_author_s_first_prediction_keeps_the_held_state() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    let tag_row = || Row { component: tag(), instance: 0, bytes: vec![] };
    let late = edit(&mut b, 10, vec![]);
    let attest = edit(&mut b, 60, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]);
    let mut s = Source::default();
    s.add(commit(&mut a, 5));
    s.add(edit(&mut a, 6, vec![Op::SetRow { id: Target::Existing(oid(BALL)), row: tag_row() }]));
    s.add(edit(&mut a, 13, vec![Op::SetRow { id: Target::Existing(oid(BALL)), row: tag_row() }]));
    s.add(attest);
    let mut ps = Source::default();
    for e in s.entries.values().flatten().chain([&late]) {
        ps.add(e.clone());
    }
    let entries: Vec<SignedEntry> = ps.entries.values().flatten().cloned().collect();
    let mut plain = replica_for(world.clone(), None);
    let mut author = replica_for(world, Some(keys.key(0)));
    plain.advance(Frame(16), &mut ps);
    author.advance(Frame(16), &mut s);
    assert_eq!(author.predicted_from(), Some(Frame(6)));
    s.add(late);
    for (height, f) in (16..=48).step_by(K as usize).enumerate() {
        if f > 16 {
            plain.advance(Frame(f), &mut ps);
            author.advance(Frame(f), &mut s);
        }
        let cut = cut_at(&entries, height as u64 + 1, f);
        let root = plain.root_of_cut(&cut, &ps).expect("the rule's root");
        assert_eq!(author.root_of_cut(&cut, &s), Ok(root), "at {f}");
        // (A rebase onto the floor activates the prediction again above it, as at 16's late entry.)
        assert!(author.predicted_from().is_some_and(|p| p.0 <= f), "still predicting at {f}");
        assert!(!author.ring_without_rows().contains(&author.floor_frame()), "the floor's keyframe at {f}");
    }
    for f in (56..=72).step_by(4) {
        plain.advance(Frame(f), &mut ps);
        author.advance(Frame(f), &mut s);
    }
    assert_eq!(author.predicted_from(), None);
    let floor = author.floor_frame().0;
    let from_floor = |r: Vec<(u64, Hash)>| r.into_iter().filter(|(f, _)| *f >= floor).collect::<Vec<_>>();
    let ours = roots(&mut author, 72);
    assert!(ours.len() >= 4, "{ours:?}");
    assert_eq!(from_floor(ours), from_floor(roots(&mut plain, 72)));
    assert_eq!((author.faults(), plain.faults()), (0, 0));
}

/// A's replica predicts A's own commit at 5: the mover runs from frame 6, and A holds its votes from 6. B's
/// attestation at 12 ends the prediction: the replica steps again from 5 under the rule, in the same advance. The
/// commit activates at 12's end, and the mover runs from 13 on the ball, which has had the tag since 6.
/// The roots are those of a replica that never predicted, and the holds are gone.
#[test]
fn the_author_predicts_its_commit_and_steps_again_from_c_when_it_is_decided() {
    let attest =
        |b: &mut EntryBuilder| edit(b, 12, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]);
    let (world, mut all) = predicted_entries(attest);
    let mut plain = replica_for(world.clone(), None);
    plain.advance(Frame(24), &mut all);
    assert!((ball_x(&plain) - 0.11).abs() < 1e-4, "frames 13 to 23: {}", ball_x(&plain));

    let (_, mut s) = predicted_entries(attest);
    let mut author = replica_for(world, Some(keys().key(0)));
    author.advance(Frame(11), &mut s);
    assert_eq!(author.predicted_from(), Some(Frame(6)));
    assert_eq!(author.world().world().modules()[&asset()].activate_at, Frame(6), "predicted");
    assert!((ball_x(&author) - 0.05).abs() < 1e-4, "frames 6 to 10: {}", ball_x(&author));
    let key = ActivationKey { asset: asset(), version: Version { entry: commit_of(&s).id(), op: 1 } };
    let predicted = Activation { key, frame: Frame(5), outcome: ActivationOutcome::Activated { rekeyed: vec![] } };
    assert_eq!(author.view().activations, [predicted], "the prediction's record");
    let adv = author.advance(Frame(24), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 5), "stepped again from c or below: {adv:?}");
    // S2 v1.11: the prediction's end is the cause, at its commit frame, and no entry changed.
    assert_eq!((adv.changed_from, adv.replay_from), (None, Some(Frame(5))), "{adv:?}");
    let agreed = Activation { key, frame: Frame(12), outcome: ActivationOutcome::Activated { rekeyed: vec![] } };
    assert_eq!(
        (author.view().activations.clone(), author.view().activations_retracted.clone()),
        (vec![agreed], vec![])
    );
    assert_eq!(author.predicted_from(), None);
    assert_eq!(author.world().world().modules()[&asset()].activate_at, Frame(13));
    assert_eq!((author.faults(), plain.faults()), (0, 0));
    assert_eq!(roots(&mut author, 24), roots(&mut plain, 24));
    assert!((ball_x(&author) - ball_x(&plain)).abs() < 1e-9);
}

/// M2 F6 E (@engine-architect's clamp row): while A predicts its own commit (c = 5), records settle below c, whatever h
/// says: with h at 10 the view's final frame is 5, so neither the preview's activation record (frame 5, light_blink's
/// leak: a final frame of 6, the preview's first frame, told it final) nor the tag at 6, which the preview applied, is
/// settled. B's attestation at 12 ends the prediction (the final frame moves up to h, 10, never back),
/// A steps again under the rule, and with h at 20
/// A's settled frame, every entry's outcome and the script's first frame are a non-author replica's. Red: records
/// settling at h under the prediction (final frame 10, the preview's activation settled).
#[test]
fn under_my_own_prediction_records_settle_below_it_then_as_a_non_author_s() {
    let attest =
        |b: &mut EntryBuilder| edit(b, 12, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]);
    let (world, mut s) = predicted_entries(attest);
    s.horizon = Some(Frame(10));
    let mut author = replica_for(world.clone(), Some(keys().key(0)));
    // Two advances: the first's change at 5 holds h there, the next raises it to 10.
    author.advance(Frame(10), &mut s);
    author.advance(Frame(11), &mut s);
    assert_eq!(author.predicted_from(), Some(Frame(6)));
    assert_eq!(author.view().final_frame, Some(Frame(5)), "h at 10 passes c at 5: nothing from 5 settles");
    let tag6 = s.entries[&Frame(6)][0].id();
    assert!(matches!(author.outcome(&tag6), Some((Frame(6), Outcome::Applied { .. }))), "the preview applied the tag");
    // (@engine-architect's final-frame row) B's attestation at 12 ends the prediction with h still at 10: the view's
    // final frame is the records' settled frame again, h, and never went back on the way.
    author.advance(Frame(16), &mut s);
    assert_eq!(author.predicted_from(), None);
    assert_eq!(author.view().final_frame, Some(Frame(10)), "h, once nothing of mine is previewed below it");
    s.horizon = Some(Frame(20));
    author.advance(Frame(24), &mut s);
    let (_, mut all) = predicted_entries(attest);
    all.horizon = Some(Frame(10));
    let mut plain = replica_for(world, None);
    plain.advance(Frame(10), &mut all);
    plain.advance(Frame(11), &mut all);
    all.horizon = Some(Frame(20));
    plain.advance(Frame(24), &mut all);
    assert_eq!(author.predicted_from(), None);
    assert_eq!(author.view().final_frame, Some(Frame(20)));
    assert_eq!(author.view().final_frame, plain.view().final_frame);
    for e in s.entries.values().flatten() {
        assert_eq!(author.outcome(&e.id()), plain.outcome(&e.id()), "the outcome of the entry at {:?}", e.entry.stamp);
    }
    // A first version's tag goes on while the version waits (logic.md 6.2c), so the tag at 6 stands under the rule too;
    // what the preview had wrong is when the script began.
    assert!(matches!(author.outcome(&tag6), Some((Frame(6), Outcome::Applied { .. }))));
    assert_eq!(author.world().world().modules()[&asset()].activate_at, Frame(13));
    assert_eq!((author.faults(), plain.faults()), (0, 0));
}

/// M2 F6 E (@engine-architect's check on `settle_at`): an entry voided at a frame at or above my own prediction's
/// first frame p (6) gets no `Dropped` verdict while the prediction stands, though h (10) passes its frame (8): records
/// settle at min(h, p). Once B's attestation ends the prediction and h reaches 20, it reads `Dropped`, as on a
/// non-author replica. Red: `settle_at` at h alone gives the verdict under the preview.
#[test]
fn an_entry_voided_under_my_own_prediction_reads_dropped_only_once_it_ends() {
    let attest =
        |b: &mut EntryBuilder| edit(b, 12, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]);
    let stranger = TestKeys::new(11, 1);
    let x = edit(&mut EntryBuilder::new(&stranger, 0), 8, vec![]);
    let run = |local: Option<MemberKey>| {
        let (world, mut s) = predicted_entries(attest);
        s.add(x.clone());
        // h below x's frame until it goes: a void below a settled h would break the horizon's promise.
        s.horizon = Some(Frame(7));
        let mut r = replica_for(world, local);
        r.advance(Frame(10), &mut s);
        r.advance(Frame(11), &mut s);
        assert!(r.outcome(&x.id()).is_some(), "stepped");
        s.entries.get_mut(&Frame(8)).expect("x's frame").retain(|e| e.id() != x.id());
        s.changed = Some(Frame(8));
        s.horizon = Some(Frame(10));
        r.advance(Frame(11), &mut s);
        r.advance(Frame(11), &mut s);
        let under = r.outcome(&x.id());
        s.horizon = Some(Frame(20));
        r.advance(Frame(24), &mut s);
        r.advance(Frame(24), &mut s);
        (under, r.outcome(&x.id()), r.predicted_from())
    };
    let (under, after, predicted) = run(Some(keys().key(0)));
    assert!(!matches!(under, Some((_, Outcome::Dropped { .. }))), "no verdict under the preview: {under:?}");
    assert_eq!(predicted, None, "the prediction ended");
    // The source names no reason: `Unserved` (no action is late since M2 F6).
    let dropped = Some((Frame(8), Outcome::Dropped { reason: pe_seams::agree::VoidReason::Unserved }));
    assert_eq!(after, dropped);
    let (plain_under, plain_after, _) = run(None);
    assert_eq!(plain_under, dropped, "a non-author settles it at h");
    assert_eq!(plain_after, dropped);
}

/// B leaves at 12 instead, so its attestation can never come and the shared void rule voids the commit at 12's end
/// (`QuorumUnreachable`). The leave ends A's prediction: A steps again from 5 under the rule, the old code runs
/// throughout, and the script effects the prediction carried are retracted. The roots are a plain replica's.
#[test]
fn a_prediction_voided_before_d_steps_again_with_the_old_code_throughout() {
    let leave = |b: &mut EntryBuilder| b.next(Class::Protocol, Frame(12), Bytes::from_static(pe_seams::LEAVE));
    let (world, mut all) = predicted_entries(leave);
    let mut plain = replica_for(world.clone(), None);
    plain.advance(Frame(24), &mut all);

    let (_, mut s) = predicted_entries(leave);
    let mut author = replica_for(world, Some(keys().key(0)));
    author.advance(Frame(11), &mut s);
    assert_eq!(keys_of(&author.view()), (6..11).map(ping).collect::<Vec<_>>(), "predicted pings");
    author.advance(Frame(24), &mut s);
    assert_eq!(author.predicted_from(), None);
    let p = &author.world().world().pending()[&asset()];
    assert_eq!(p.void, Some((Frame(12), pe_world::VoidKind::QuorumUnreachable)));
    assert!(ball_x(&author).abs() < 1e-9, "the old code throughout: {}", ball_x(&author));
    assert_eq!(author.view().retracted, (6..11).map(ping).collect::<Vec<_>>());
    let key = ActivationKey { asset: asset(), version: Version { entry: commit_of(&s).id(), op: 1 } };
    let why = VoidedWhy::QuorumUnreachable;
    let voided = ActivationOutcome::Voided { why, objects: vec![], more: 0, failed: vec![] };
    assert_eq!(author.view().activations, [Activation { key, frame: Frame(12), outcome: voided }], "superseded");
    assert!(author.view().activations_retracted.is_empty());
    assert_eq!((author.faults(), plain.faults()), (0, 0));
    assert_eq!(roots(&mut author, 24), roots(&mut plain, 24));
}

/// The mover's tag on the ball.
fn tag_ball() -> Vec<Op> {
    vec![Op::SetRow { id: Target::Existing(oid(BALL)), row: Row { component: tag(), instance: 0, bytes: vec![] } }]
}

/// A commit of the mover's second version (its source changed: another V, so another tag) over `base`, stamped `at`.
fn commit_second(b: &mut EntryBuilder, at: u64, base: pe_world::Version) -> SignedEntry {
    let source: Bytes = pe_world::script::pack_source(&[("src/lib.rs", b"// the mover, again\n".as_slice())])
        .expect("an archive")
        .into();
    let v2 = Hash(BlobRef::of(&source).hash);
    let t = tx(vec![
        Op::Register { components: vec![tag_desc(&v2)], modes: vec![] },
        Op::commit_script(AssetTarget::Existing(asset()), Some(base), source, Hash([1; 32]), Hash([2; 32]), MODULE, at),
    ]);
    b.next(Class::Edit, Frame(at), Bytes::from(t.encode()))
}

/// A re-step for a cut's root predicts nothing (@engine-architect's Medium on 29b02af0). The mover runs from the start,
/// and B and A each commit a second version of it: B at 3, so A's at 5 is refused live (one pending commit per asset)
/// and A predicts nothing. A cut at 8 that leaves B's commit out makes the replica re-step from 3, and A's commit
/// applies there. A's root at the cut is a plain replica's, and the re-step leaves A holding no votes.
#[test]
fn a_re_step_for_a_cut_s_root_never_predicts() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = scripted();
    world.set_member(keys.key(1), perm::EDITOR);
    let first = world.modules()[&asset()].version;
    let (theirs, mine) = (commit_second(&mut b, 3, first), commit_second(&mut a, 5, first));
    let mut s = Source::default();
    s.add(theirs);
    s.add(mine.clone());
    let mut plain = replica_for(world.clone(), None);
    plain.advance(Frame(12), &mut s);
    let mut author = replica_for(world, Some(keys.key(0)));
    author.advance(Frame(12), &mut s);
    assert!(matches!(author.outcome(&mine.id()), Some((_, Outcome::Refused { .. }))), "refused live");
    assert_eq!(author.predicted_from(), None);
    let cut = cut_at(std::slice::from_ref(&mine), 1, 8);
    let want = plain.root_of_cut(&cut, &s).expect("the plain replica's root");
    assert_eq!(author.root_of_cut(&cut, &s).expect("the author's root"), want);
    assert_eq!(author.predicted_from(), None, "the re-step started no prediction");
    assert_eq!(author.world().world().pending()[&asset()].author, keys.key(1), "the live state is as it was");
}

/// Rollbacks while A's prediction stands, from B's late entries (as on a real link): one to c or below predicts again
/// at c, and one to a frame after c restores a state that has the prediction. A goes on predicting, and once B's
/// attestation decides the commit, its roots are a plain replica's.
#[test]
fn rollbacks_while_a_prediction_stands_keep_it_and_the_roots_agree() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    let push = |b: &mut EntryBuilder, at: u64| {
        let input = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 0.2, 0.0], at: None };
        b.next(Class::Input, Frame(at), Bytes::from(input.encode()))
    };
    let mine = [commit(&mut a, 5), edit(&mut a, 6, tag_ball()), edit(&mut a, 13, tag_ball())];
    let (push3, push8) = (push(&mut b, 3), push(&mut b, 8));
    let attest = edit(&mut b, 12, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]);
    let mut all = Source::default();
    for e in mine.iter().chain([&push3, &push8, &attest]) {
        all.add(e.clone());
    }
    let mut plain = replica_for(world.clone(), None);
    plain.advance(Frame(24), &mut all);

    let mut s = Source::default();
    for e in &mine {
        s.add(e.clone());
    }
    let mut author = replica_for(world, Some(keys.key(0)));
    author.advance(Frame(10), &mut s);
    s.add(push3);
    let adv = author.advance(Frame(10), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 3), "to c or below: {adv:?}");
    assert_eq!(author.predicted_from(), Some(Frame(6)));
    assert_eq!(author.world().world().modules()[&asset()].activate_at, Frame(6), "predicted again at c");
    s.add(push8);
    let adv = author.advance(Frame(11), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 > 5 && f.0 <= 8), "after c: {adv:?}");
    assert_eq!(author.predicted_from(), Some(Frame(6)));
    assert_eq!(author.world().world().modules()[&asset()].activate_at, Frame(6), "still predicted");
    assert!((ball_x(&author) - 0.05).abs() < 1e-4, "frames 6 to 10: {}", ball_x(&author));
    s.add(attest);
    author.advance(Frame(24), &mut s);
    assert_eq!(author.predicted_from(), None);
    assert_eq!(author.world().world().modules()[&asset()].activate_at, Frame(13));
    assert_eq!((author.faults(), plain.faults()), (0, 0));
    assert_eq!(roots(&mut author, 24), roots(&mut plain, 24));
}

/// A prediction that nothing decides ends at D: A steps again from 5, the commit is voided `Unattested` at D, the old
/// code runs throughout, and the roots are a plain replica's.
#[test]
fn a_prediction_that_reaches_d_steps_again_with_the_old_code_throughout() {
    let keys = keys();
    let mut a = EntryBuilder::new(&keys, 0);
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    let mut s = Source::default();
    s.add(commit(&mut a, 5));
    s.add(edit(&mut a, 6, tag_ball()));
    let mut plain = replica_for(world.clone(), None);
    plain.advance(Frame(6), &mut s);
    let deadline = plain.world().world().pending()[&asset()].deadline;
    let end = deadline.0 + K;
    plain.advance(Frame(end), &mut s);

    // It steps again from c over hundreds of cuts with no vote: past the 32 a re-step leaves to votes (E3).
    let mut author = replica_keeping(world, Some(keys.key(0)), false);
    author.advance(deadline, &mut s);
    assert_eq!(author.predicted_from(), Some(Frame(6)), "predicting until D");
    let adv = author.advance(Frame(end), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 5), "stepped again from c or below: {adv:?}");
    assert_eq!(author.predicted_from(), None);
    let p = &author.world().world().pending()[&asset()];
    assert_eq!(p.void, Some((deadline, pe_world::VoidKind::Unattested)));
    let key = ActivationKey { asset: asset(), version: p.version };
    let void = ActivationOutcome::Voided { why: VoidedWhy::Unattested, objects: vec![], more: 0, failed: vec![] };
    assert_eq!(author.view().activations, [Activation { key, frame: deadline, outcome: void }], "superseded");
    assert!(author.view().activations_retracted.is_empty());
    assert!(ball_x(&author).abs() < 1e-9, "the old code throughout: {}", ball_x(&author));
    assert_eq!((author.faults(), plain.faults()), (0, 0));
    assert_eq!(roots(&mut author, end), roots(&mut plain, end));
}

/// B's `BuildFailed` at 12 decides the commit as a `Leave` would: the quorum can't be reached, the shared void rule
/// voids it at 12's end, and A steps again from 5 with the old code throughout. The roots are a plain replica's.
#[test]
fn a_build_failure_ends_the_prediction_and_the_commit_voids() {
    let failed = |b: &mut EntryBuilder| {
        let (toolchain, sdk, reason) = (Hash([1; 32]), Hash([2; 32]), pe_seams::BuildFailure::Compile);
        edit(b, 12, vec![Op::BuildFailed { script: asset(), version: v1(), reason, toolchain, sdk, module: None }])
    };
    let (world, mut all) = predicted_entries(failed);
    let mut plain = replica_for(world.clone(), None);
    plain.advance(Frame(24), &mut all);

    let (_, mut s) = predicted_entries(failed);
    let mut author = replica_for(world, Some(keys().key(0)));
    author.advance(Frame(11), &mut s);
    assert_eq!(author.predicted_from(), Some(Frame(6)));
    let adv = author.advance(Frame(24), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 5), "stepped again from c or below: {adv:?}");
    assert_eq!(author.predicted_from(), None);
    let p = &author.world().world().pending()[&asset()];
    assert_eq!(p.void, Some((Frame(12), pe_world::VoidKind::QuorumUnreachable)));
    assert_eq!(p.failures(), [(keys().key(1), pe_seams::BuildFailure::Compile)]);
    let key = ActivationKey { asset: asset(), version: p.version };
    let why = VoidedWhy::QuorumUnreachable;
    let void = ActivationOutcome::Voided { why, objects: vec![], more: 0, failed: p.failures() };
    assert_eq!(author.view().activations, [Activation { key, frame: Frame(12), outcome: void }], "superseded");
    assert!(author.view().activations_retracted.is_empty());
    assert!(ball_x(&author).abs() < 1e-9, "the old code throughout: {}", ball_x(&author));
    assert_eq!((author.faults(), plain.faults()), (0, 0));
    assert_eq!(roots(&mut author, 24), roots(&mut plain, 24));
}

/// Only entries at or after c end a prediction (@engine-architect's Low 1 on 29b02af0): B's `Leave` at 3 arrives after
/// A began predicting its commit at 5, and the rollback past it applies it again. A goes on predicting: the commit's
/// voters at 5 are then A and C, and C's attestation can still come. It comes at 12 and decides the commit, and A's
/// roots are a plain replica's.
#[test]
fn a_late_leave_before_c_does_not_end_the_prediction() {
    let keys = TestKeys::new(5, 3);
    let [mut a, mut b, mut c] = [0, 1, 2].map(|i| EntryBuilder::new(&keys, i));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    world.set_member(keys.key(2), perm::EDITOR);
    let mine = [commit(&mut a, 5), edit(&mut a, 6, tag_ball()), edit(&mut a, 13, tag_ball())];
    let leave = b.next(Class::Protocol, Frame(3), Bytes::from_static(pe_seams::LEAVE));
    let attest = edit(&mut c, 12, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]);
    let mut all = Source::default();
    for e in mine.iter().chain([&leave, &attest]) {
        all.add(e.clone());
    }
    let mut plain = replica_for(world.clone(), None);
    plain.advance(Frame(24), &mut all);

    let mut s = Source::default();
    for e in &mine {
        s.add(e.clone());
    }
    let mut author = replica_for(world, Some(keys.key(0)));
    author.advance(Frame(10), &mut s);
    assert_eq!(author.predicted_from(), Some(Frame(6)));
    s.add(leave);
    let adv = author.advance(Frame(10), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 3), "past the leave: {adv:?}");
    assert_eq!(author.predicted_from(), Some(Frame(6)), "still predicting");
    assert_eq!(author.world().world().modules()[&asset()].activate_at, Frame(6), "predicted again at c");
    s.add(attest);
    author.advance(Frame(24), &mut s);
    assert_eq!(author.predicted_from(), None);
    assert_eq!(author.world().world().modules()[&asset()].activate_at, Frame(13));
    assert_eq!((author.faults(), plain.faults()), (0, 0));
    assert_eq!(roots(&mut author, 24), roots(&mut plain, 24));
}

/// The code commit among `s`'s entries: the first, at frame 5.
fn commit_of(s: &Source) -> SignedEntry {
    s.entries[&Frame(5)][0].clone()
}

/// What became of a code commit at a frame's end reaches the view (S5 v1.8): a one-member commit at 5 activates at
/// 5's end, and the view carries its record. A late entry at 3 steps frame 5 again, and the next view carries the
/// record again, unchanged, with nothing retracted.
#[test]
fn an_activation_reaches_the_view_and_again_when_its_frame_is_stepped_again() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let c = commit(&mut b, 5);
    let late = edit(&mut b, 3, vec![Op::Delete { id: Target::Existing(oid(BALL)) }]);
    let mut s = Source::default();
    s.add(c.clone());
    let mut r = replica_for(floor_and_ball(), None);
    r.advance(Frame(10), &mut s);
    let key = ActivationKey { asset: asset(), version: Version { entry: c.id(), op: 1 } };
    let record = Activation { key, frame: Frame(5), outcome: ActivationOutcome::Activated { rekeyed: vec![] } };
    assert_eq!(r.view().activations, std::slice::from_ref(&record));
    s.add(late);
    let adv = r.advance(Frame(12), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 3), "{adv:?}");
    assert_eq!((r.view().activations.clone(), r.view().activations_retracted.clone()), (vec![record], vec![]));
}

/// An attestation that decides nothing (B's names another module, so pe-world refuses it `Invalid`) still ends A's
/// prediction: A steps again from 5 under the rule, where the commit stays pending. The prediction's record is
/// retracted, and no record replaces it yet.
#[test]
fn a_prediction_ended_without_a_decision_retracts_its_record() {
    let wrong = |b: &mut EntryBuilder| {
        edit(b, 12, vec![Op::AttestBuild { script: asset(), version: v1(), module: Hash([9; 32]) }])
    };
    let (world, mut s) = predicted_entries(wrong);
    let mut author = replica_for(world, Some(keys().key(0)));
    author.advance(Frame(11), &mut s);
    let key = ActivationKey { asset: asset(), version: Version { entry: commit_of(&s).id(), op: 1 } };
    assert_eq!(author.view().activations.iter().map(|a| a.key).collect::<Vec<_>>(), [key]);
    author.advance(Frame(24), &mut s);
    assert_eq!(author.predicted_from(), None);
    assert!(author.view().activations.is_empty(), "{:?}", author.view().activations);
    assert_eq!(author.view().activations_retracted, [key]);
    let p = &author.world().world().pending()[&asset()];
    assert_eq!((p.void, p.attested.len()), (None, 1), "still pending, the author's own attestation only");
}

/// Steps an off-loop copy (S7 row 4b) from its frame to `to` with `s`'s entries in apply order, and returns its root
/// at each cut frame.
fn step_copy(copy: &mut pe_replica::offloop::OffLoop<PeWorld>, s: &Source, to: u64) -> Vec<(u64, Hash)> {
    use pe_replica::world::{WorldModel, apply_order};
    let mut out = Vec::new();
    while copy.frame().0 < to {
        let entries = s.entries_at(copy.frame()).unwrap_or_default();
        for e in apply_order(entries.iter(), <PeWorld as WorldModel>::phase) {
            copy.apply(e).expect("applied");
        }
        if let Some(root) = copy.end_frame().expect("stepped") {
            out.push((copy.frame().0, root));
        }
    }
    out
}

/// S7 row 4b, piece 1 (@design-reviewer's P1): an off-loop copy forked mid-session while a script runs, stepping its
/// own runner over the same modules (the runner keeps no state between frames outside the world, @logic-eng), has the
/// live replica's root at every cut from the fork on. The script reads the `BodyState` rows a root writes, and the
/// ball is deleted after the fork, so the copy steps a script's reads, writes and a world edit.
#[test]
fn an_off_loop_copy_forked_while_a_script_runs_has_the_live_root_at_every_cut() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let mut s = Source::default();
    s.add(edit(&mut b, 33, vec![Op::Delete { id: Target::Existing(oid(BALL)) }]));
    let state = || Box::new(Mover { holds: MODULE, reads_state: true });
    let mut live = replica_of(scripted()).with_runner(state());
    live.advance(Frame(13), &mut s);
    let mut copy = pe_replica::offloop::OffLoop::of_present(&live, Some(state())).expect("a copy");
    live.advance(Frame(48), &mut s);
    let want: Vec<(u64, Hash)> = (16..=48).step_by(K as usize).map(|f| (f, roots_at(&mut live, f))).collect();
    assert!(want[0].1 != want[1].1, "the roots move: {want:?}");
    assert_eq!(step_copy(&mut copy, &s, 48), want);
    assert_eq!((copy.faults(), live.faults()), (0, 0));
}

/// S7 row 4b (@design-reviewer's F1): an off-loop copy of the author's replica never predicts. A commits the mover at
/// 5 and tags the ball at 6. B never attests, so the commit stays pending and A's live history runs A's preview. A copy
/// forked from A's replica at 3, before the commit, steps the same entries and must have a plain replica's root (one
/// that predicts nothing) at every cut, so that its merge roots are every member's.
#[test]
fn an_off_loop_copy_of_the_author_s_replica_never_predicts_its_commit() {
    let keys = keys();
    let mut a = EntryBuilder::new(&keys, 0);
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    let mine = [commit(&mut a, 5), edit(&mut a, 6, tag_ball())];
    let (mut s, mut ps) = (Source::default(), Source::default());
    for e in &mine {
        s.add(e.clone());
        ps.add(e.clone());
    }
    let mut author = replica_for(world.clone(), Some(keys.key(0)));
    let mut plain = replica_for(world, None);
    author.advance(Frame(3), &mut s);
    let mut copy = pe_replica::offloop::OffLoop::of_present(&author, Some(mover())).expect("a copy");
    plain.advance(Frame(48), &mut ps);
    author.advance(Frame(48), &mut s);
    let want: Vec<(u64, Hash)> = (8..=48).step_by(K as usize).map(|f| (f, roots_at(&mut plain, f))).collect();
    assert_ne!(author.live_root(Frame(16)), Some(want[1].1), "A's live history runs the preview");
    assert_eq!(step_copy(&mut copy, &ps, 48), want, "the copy's roots are the plain replica's");
    assert_eq!(copy.faults(), 0);
}

fn roots_at(r: &mut ReplicaImpl<PeWorld>, f: u64) -> Hash {
    r.grid_root(Frame(f)).expect("a live root")
}

/// pe-logic's runner (the `logic` feature) on the lamp of logic.md appendix A, which the build service builds.
#[cfg(feature = "logic")]
mod lamp {
    use std::path::Path;
    use std::sync::OnceLock;

    use pe_logic::run::{self, RunSettings};
    use pe_logic::runtime::{self, Script, Settings};
    use pe_replica::logic::LogicRunner;
    use pe_sim::ComponentDesc;
    use pe_world::components::{Active, Folder};
    use pe_world::script::script_component_id;

    use super::*;

    const LAMPS: [u128; 3] = [70, 71, 72];
    /// Each lamp blinks with a 1 s period from its phase (logic.md appendix A).
    const PHASES: [f32; 3] = [0.0, 0.5, 0.25];

    /// The lamp's bytes, built once.
    /// The toolchain pe-logic's build service runs here (main's build isolation, ed24eea5: by absolute path).
    fn toolchain() -> pe_logic::build::Toolchain {
        pe_logic::build::Toolchain::current().unwrap_or_else(|e| panic!("{e}"))
    }

    fn wasm() -> &'static [u8] {
        static W: OnceLock<Vec<u8>> = OnceLock::new();
        W.get_or_init(|| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/lamp");
            let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
            pe_logic::build::build(&toolchain(), &dir, &pe_logic::build::engine_sdk(), &target)
                .unwrap_or_else(|e| panic!("{e}"))
        })
    }

    /// pe-logic's tally script, built once per test process, as the lamp is. Two tests use it. When each built it
    /// itself, they raced on macOS (tier 2 run 44380490660: "no module at .../tally.wasm"). Cargo re-links a crate's
    /// output to its uplifted path on every run, a fresh one included. On macOS it copies the file there rather than
    /// hard-linking it, and removes the old copy first. So one test's cargo could take `tally.wasm` away while the
    /// other test read it. Elsewhere the hard link makes both paths one file, and cargo skips the step [V cargo 1.99.0
    /// 5f94df478, compiler/mod.rs `link_targets`, cargo-util paths.rs `_link_or_copy`].
    fn tally() -> &'static [u8] {
        static W: OnceLock<Vec<u8>> = OnceLock::new();
        W.get_or_init(|| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/tally");
            let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
            pe_logic::build::build(&toolchain(), &dir, &pe_logic::build::engine_sdk(), &target)
                .unwrap_or_else(|e| panic!("{e}"))
        })
    }

    /// The lamp's version hash V, which its ids derive from: any fixed hash will do here.
    /// The source archive the lamp's and the tally's commits carry (logic.md 4.1a): the fixtures' one version.
    fn source() -> Bytes {
        pe_world::script::pack_source(&[("src/lib.rs", b"// a fixture\n".as_slice())]).expect("an archive").into()
    }

    fn v() -> Hash {
        Hash(BlobRef::of(&source()).hash)
    }

    /// The lamp's module hash and its own components (Blink, Glow) under V.
    fn parts() -> &'static (Hash, Vec<ComponentDesc>) {
        static P: OnceLock<(Hash, Vec<ComponentDesc>)> = OnceLock::new();
        P.get_or_init(|| {
            let s = Settings::default();
            let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm()).unwrap();
            let m = run::read_manifest(&script).unwrap();
            let desc = |c: &pe_logic::manifest::Component| {
                let fields = run::component_desc(c, ComponentId(0)).unwrap().fields().to_vec();
                run::component_desc(c, script_component_id(&v(), &c.name, fields).unwrap()).unwrap()
            };
            (script.module_hash(), m.components.iter().map(desc).collect())
        })
    }

    /// Runs `f` on a thread with the native stack pe-logic's runner needs.
    fn big_stack(f: impl FnOnce() + Send + 'static) {
        let stack = Settings::default().thread_stack();
        std::thread::Builder::new().stack_size(stack).spawn(f).unwrap().join().unwrap();
    }

    fn runner(with_lamp: bool) -> LogicRunner {
        let mut r = LogicRunner::new(Settings::default(), RunSettings::default()).expect("a runner");
        if with_lamp {
            assert_eq!(r.insert(wasm()).expect("the lamp loads"), parts().0);
        }
        r
    }

    /// The floor and the ball, the lamp committed at frame 0, and three lamps, dark.
    fn lit() -> World {
        let (module, descs) = parts();
        let mut w = floor_and_ball();
        let keys = keys();
        let mut b = EntryBuilder::new(&keys, 0);
        let mut components = vec![tag_desc(&v())];
        components.extend(descs.iter().cloned());
        let commit = tx(vec![
            Op::Register { components, modes: vec![] },
            Op::commit_script(AssetTarget::New(0), None, source(), Hash([1; 32]), Hash([2; 32]), *module, 0),
        ]);
        applied(&w.apply_edit(Frame(0), &b.next(Class::Edit, Frame(0), Bytes::from(commit.encode()))).0);
        assert_eq!(w.end_frame(Frame(0)).activated.len(), 1, "active from frame 1 (6.2a)");
        for (k, &n) in LAMPS.iter().enumerate() {
            w.create(oid(n), None, MemberKey([1; 32]), GENESIS).expect("a lamp");
            w.insert(oid(n), Transform::at(pos(k as f64, 2.0, 0.0))).expect("its transform");
            let blink: Vec<u8> = [1.0f32, PHASES[k], 2.0].iter().flat_map(|x| x.to_le_bytes()).collect();
            let set = |component, bytes| Op::SetRow {
                id: Target::Existing(oid(n)),
                row: Row { component, instance: 0, bytes },
            };
            let ops =
                vec![set(descs[0].id(), blink), set(descs[1].id(), vec![0; 16]), set(tag_desc(&v()).id(), vec![])];
            applied(&w.apply_edit(Frame(0), &edit(&mut b, 0, ops)).0);
        }
        w
    }

    fn intensity(r: &ReplicaImpl<PeWorld>, n: u128) -> f32 {
        let row = r.world().world().store().get_raw(parts().1[1].id(), oid(n)).expect("a glow row");
        f32::from_le_bytes(row[12..16].try_into().expect("four bytes"))
    }

    /// v0.1.3 P4b with pe-logic's runner: a late edit below the floor of the lamp world is re-run on a job thread of
    /// its own, its copy running the lamp with a fork of the live runner (the job's thread gets the runner's stack),
    /// and swapped in; the live line then has the roots and the glow of a replica that held the edit from the start.
    #[test]
    fn a_re_run_of_the_lamp_world_runs_the_lamp_in_the_copy_and_is_swapped_in() {
        big_stack(|| {
            let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
            let mut r = replica_of(lit()).with_runner(Box::new(runner(true))).with_threaded_reruns(None).with_swaps(15);
            let late = scripted_to_48(&mut r, &mut s);
            s.add(late.clone());
            let mut present = 48;
            for _ in 0..5_000 {
                if r.reruns().swaps > 0 || r.reruns().failed > 0 {
                    break;
                }
                present = (present + 1).min(600);
                r.advance(Frame(present), &mut s);
                std::thread::sleep(Duration::from_millis(2));
            }
            let counts = r.reruns();
            assert_eq!((counts.started, counts.failed, counts.swaps), (1, 0, 1), "{counts:?}");
            present += 2;
            r.advance(Frame(present), &mut s);
            let mut all = Source::default();
            all.add(late);
            let mut oracle = replica_of(lit()).with_runner(Box::new(runner(true)));
            oracle.advance(Frame(present), &mut all);
            let next = present / K * K;
            assert_eq!(r.grid_root(Frame(next)), oracle.grid_root(Frame(next)));
            for n in LAMPS {
                assert_eq!(intensity(&r, n).to_bits(), intensity(&oracle, n).to_bits(), "lamp {n}");
            }
        });
    }

    /// What a link remembers follows the live line onto a state that a background re-run brought in: a bar that the late
    /// edit pointed at another object shows that one's health when it changes after the swap, as on a replica that had
    /// the edit in time. The rolling check compares throughout and finds nothing. Red: a look that keeps its memory
    /// unchanged at a jump of the line.
    #[test]
    fn what_a_link_remembers_follows_a_background_re_run_that_is_swapped_in() {
        big_stack(|| {
            const HEALTH: [u128; 2] = [80, 81];
            const BARS: std::ops::Range<u128> = 90..102;
            static W: OnceLock<Vec<u8>> = OnceLock::new();
            let wasm = W.get_or_init(|| {
                let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/link");
                let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
                pe_logic::build::build(&toolchain(), &dir, &pe_logic::build::engine_sdk(), &target)
                    .unwrap_or_else(|e| panic!("{e}"))
            });
            let runner = || {
                let mut r = LogicRunner::new(Settings::default(), RunSettings::default()).expect("a runner");
                r.insert(wasm).expect("the link script loads");
                Box::new(r)
            };
            let d = runner().inbox().describe(wasm, &v()).unwrap_or_else(|e| panic!("{e}"));
            let id = |name: &str| d.components.iter().find(|c| c.name() == name).expect("a component").id();
            let (bar, health) = (id("Bar"), id("Health"));
            let set = |n: u128, component, bytes| Op::SetRow {
                id: Target::Existing(oid(n)),
                row: Row { component, instance: 0, bytes },
            };
            let hp = |n: u128, hp: f32| set(n, health, [hp, 0.0].iter().flat_map(|x| x.to_le_bytes()).collect());
            let follow = |n: u128, target: u128| {
                let words = [(target >> 64) as u64, target as u64, 0];
                set(n, bar, words.iter().flat_map(|w| w.to_le_bytes()).collect())
            };
            let keys = keys();
            let mut b = EntryBuilder::new(&keys, 0);
            let mut w = floor_and_ball();
            let mut components = vec![tag_desc(&v())];
            components.extend(d.components.iter().cloned());
            let commit = tx(vec![
                Op::Register { components, modes: vec![] },
                Op::commit_script(AssetTarget::New(0), None, source(), Hash([1; 32]), Hash([2; 32]), d.module, 0),
            ]);
            applied(&w.apply_edit(Frame(0), &b.next(Class::Edit, Frame(0), Bytes::from(commit.encode()))).0);
            assert_eq!(w.end_frame(Frame(0)).activated.len(), 1, "active from frame 1 (6.2a)");
            let mut ops = Vec::new();
            for n in HEALTH.into_iter().chain(BARS) {
                w.create(oid(n), None, MemberKey([1; 32]), GENESIS).expect("an object");
                ops.push(set(n, tag_desc(&v()).id(), vec![]));
                ops.push(if HEALTH.contains(&n) { hp(n, n as f32) } else { follow(n, HEALTH[0]) });
            }
            applied(&w.apply_edit(Frame(0), &edit(&mut b, 0, ops)).0);
            let shows = |r: &ReplicaImpl<PeWorld>, n: u128| {
                let row = r.world().world().store().get_raw(bar, oid(n)).expect("a bar");
                f32::from_le_bytes(row[16..20].try_into().expect("four bytes"))
            };

            // One bar follows the other object from the late edit on, and one is gone.
            let (moved, gone) = (BARS.start + 5, BARS.start + 7);
            let late = edit(&mut b, 30, vec![follow(moved, HEALTH[1]), Op::Delete { id: Target::Existing(oid(gone)) }]);
            let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
            let mut r = replica_of(w.clone()).with_runner(runner()).with_threaded_reruns(None).with_swaps(15);
            r.set_on_loop_cap(0);
            for f in (K..=48).step_by(K as usize) {
                r.advance(Frame(f), &mut s);
            }
            r.set_on_loop_cap(u64::MAX);
            assert_eq!((shows(&r, moved), shows(&r, gone)), (80.0, 80.0));
            s.add(late.clone());
            let mut present = 48;
            for _ in 0..5_000 {
                if r.reruns().swaps > 0 || r.reruns().failed > 0 {
                    break;
                }
                present = (present + 1).min(600);
                r.advance(Frame(present), &mut s);
                std::thread::sleep(Duration::from_millis(2));
            }
            let counts = r.reruns();
            assert_eq!((counts.started, counts.failed, counts.swaps), (1, 0, 1), "{counts:?}");
            assert_eq!(counts.handed_checked, u64::from(cfg!(debug_assertions)), "the handed state was compared");
            assert_eq!(shows(&r, moved), 81.0, "the late edit is in");

            // Both change after the swap: the bar that moved follows the one, all others the other.
            let after = edit(&mut b, present + 2, vec![hp(HEALTH[0], 3.0), hp(HEALTH[1], 5.0)]);
            s.add(after.clone());
            present += K + 2;
            r.advance(Frame(present), &mut s);
            for n in BARS.filter(|&n| n != gone) {
                assert_eq!(shows(&r, n), if n == moved { 5.0 } else { 3.0 }, "bar {n}");
            }
            let mut all = Source::default();
            all.add(late);
            all.add(after);
            let mut knew = replica_of(w).with_runner(runner());
            knew.advance(Frame(present), &mut all);
            let next = present / K * K;
            assert!(r.grid_root(Frame(next)).is_some());
            assert_eq!(r.grid_root(Frame(next)), knew.grid_root(Frame(next)));
            for r in [&mut r, &mut knew] {
                let looks = r.script_counts().looks;
                assert!(looks.compared > 0);
                assert_eq!((looks.missed, looks.near_missed, r.faults()), (0, 0, 0));
            }
        });
    }

    /// pe-logic's runner passes the check every runner passes, on the lamp.
    #[test]
    fn the_logic_runner_conforms_on_the_lamp() {
        big_stack(|| {
            let make = || Box::new(runner(true)) as Box<dyn ScriptRunner>;
            conformance(&make, &fixture_of(&lit())).expect("pe-logic's runner conforms");
        });
    }

    /// Each logic stage runs its own systems only: the lamp's `pulse` is a pre-physics system, so at frame 0 the first
    /// stage switches two lamps on (the third, half a period in, stays dark: unchanged) and the second writes nothing.
    /// The row whose module the runner lacks is missing at both.
    #[test]
    fn a_stage_runs_its_own_systems_only() {
        big_stack(|| {
            let fx = fixture_of(&lit());
            let mut r = runner(true);
            let mut store = fx.store.clone();
            let faulted = BTreeSet::new();
            let guard: pe_world::script::StageGuard = Arc::new(|_| false);
            let check: pe_world::script::StageCheck = Arc::new(|_, _, _| Ok(()));
            let world = StageWorld {
                steps_before: 0,
                frame: Frame(0),
                line: fx.line,
                rate_hz: 60,
                guard: &guard,
                faulted: &faulted,
                check: &check,
                acts: None,
                per_player: None,
                pins: &std::sync::Arc::default(),
                modules: None,
                members: &Default::default(),
                touches: true,
                elsewhere: None,
            };
            let pre = r.run_stage(Stage::LogicPrePhysics, &fx.scripts, &mut store, &world);
            let post = r.run_stage(Stage::LogicPostPhysics, &fx.scripts, &mut store, &world);
            let glow = parts().1[1].id();
            assert_eq!(pre.report.written, [(glow, oid(LAMPS[0])), (glow, oid(LAMPS[2]))]);
            assert!(post.report.written.is_empty(), "{post:?}");
            assert_eq!((pre.missing, post.missing), (vec![[8; 32]], vec![[8; 32]]));
        });
    }

    /// pe-logic's runner conforms where its copy-in skip (`RunSettings::skip_unchanged`, on by default) fires and its
    /// input changes every frame (@engine-architect's question): in tally, `count` writes `Counter`
    /// and `double`, the next system of the same stage, binds the same objects and reads it, so the column `count`
    /// wrote back is not copied in again. The skip trusts only what this stage's calls left in the area: a replay from
    /// a saved store runs as the first run did, and the copies skipped show in the report.
    #[test]
    fn the_logic_runner_conforms_where_its_copy_in_skip_fires() {
        big_stack(|| {
            let wasm = tally();
            let s = Settings::default();
            let script = Script::load(&runtime::engine(&s).unwrap(), s, wasm).unwrap();
            let module = script.module_hash();
            let m = run::read_manifest(&script).unwrap();
            let desc = |c: &pe_logic::manifest::Component| {
                let fields = run::component_desc(c, ComponentId(0)).unwrap().fields().to_vec();
                run::component_desc(c, script_component_id(&v(), &c.name, fields).unwrap()).unwrap()
            };
            let descs: Vec<ComponentDesc> =
                m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)).map(desc).collect();
            let id_of = |name: &str| descs.iter().find(|d| d.name() == name).expect("a tally component").id();
            let mut w = floor_and_ball();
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
            for (k, n) in (90u128..93).enumerate() {
                w.create(oid(n), None, MemberKey([1; 32]), GENESIS).expect("a counter");
                let counter: Vec<u8> = [k as u32, 3].iter().flat_map(|x| x.to_le_bytes()).collect();
                let set = |component, bytes| Op::SetRow {
                    id: Target::Existing(oid(n)),
                    row: Row { component, instance: 0, bytes },
                };
                let ops = vec![
                    set(id_of("Counter"), counter),
                    set(id_of("Doubled"), vec![0; 8]),
                    set(tag_desc(&v()).id(), vec![]),
                ];
                applied(&w.apply_edit(Frame(0), &edit(&mut b, 0, ops)).0);
            }
            let mut fx = fixture_of(&w);
            fx.frames = 12;
            let make = move || {
                let mut r = runner(false);
                r.insert(wasm).expect("the tally loads");
                Box::new(r) as Box<dyn ScriptRunner>
            };
            conformance(&make, &fx).expect("pe-logic's runner conforms with its copy-in skip");
            // The skip fired: pe-logic's own report of the same stage, outside the replica, counts the bytes skipped.
            let mut logic = run::Logic::new(RunSettings::default());
            let own: Vec<ComponentId> = descs.iter().map(|d| d.id()).collect();
            let table: Vec<run::EngineComponent<'_>> = (pe_world::script::ENGINE_COMPONENTS.iter())
                .map(|e| run::EngineComponent {
                    name: e.name,
                    id: e.id,
                    scripts_may_write: e.scripts_may_write,
                    tag: None,
                })
                .collect();
            let bound =
                run::Loaded::bind(Hash(asset()), script, m, &own, tag_desc(&v()).id(), &table, w.store().registry());
            logic.insert(bound.expect("tally binds"));
            let mut store = w.store().clone();
            let none = BTreeSet::new();
            let ctx = &mut run::StageCtx::new(LineId::origin(), 60, pe_sdk::layout::Stage::PrePhysics, &none);
            let report = logic.run_stage(&mut store, ctx);
            assert!(report.skipped_in > 0, "the skip fired: {report:?}");
        });
    }

    /// The lamp runs in the replica's frame: after frames 0 to 29 each lamp's glow is what its rule gives at frame 29
    /// (t = 29/60 s, on while (t + phase) mod 1 s < 0.5 s): on, off, off. The runner's identity is pe-logic's.
    #[test]
    fn the_lamp_runs_in_the_replicas_frame() {
        big_stack(|| {
            let mut s = Source::default();
            let mut r = replica_of(lit()).with_runner(Box::new(runner(true)));
            r.advance(Frame(30), &mut s);
            assert_eq!((r.frame(), r.faults()), (Frame(30), 0));
            assert_eq!(LAMPS.map(|n| intensity(&r, n)), [1.0, 0.0, 0.0]);
            assert_eq!(r.script_counts().missing, 0);
            let identity = pe_logic::identity(&Settings::default(), &RunSettings::default());
            assert_eq!(r.runner_identity(), Some(pe_seams::RunnerIdentity(Bytes::from(identity))));
            // The order's inputs (for the commit's preview) name the lamp, and stay the same shared copy while the
            // order isn't computed again.
            let first = r.script_notes().order;
            assert_eq!(first.scripts.iter().map(|s| s.asset).collect::<Vec<_>>(), [asset()]);
            r.advance(Frame(31), &mut s);
            assert!(std::sync::Arc::ptr_eq(&first, &r.script_notes().order), "rebuilt with nothing changed");
        });
    }

    /// S7 row 4b, piece 1: an off-loop copy forked while the lamps blink, with a new runner holding the same module
    /// (`LogicRunner::new` with the live one's settings, plus `insert`: what `LogicRunner::fork` does over a shared
    /// module set, @logic-eng), has the live replica's root at every cut from the fork on, across the lamps' switches.
    #[test]
    fn an_off_loop_copy_forked_while_the_lamps_blink_has_the_live_root_at_every_cut() {
        big_stack(|| {
            let mut s = Source::default();
            let mut live = replica_of(lit()).with_runner(Box::new(runner(true)));
            live.advance(Frame(21), &mut s);
            let mut copy =
                pe_replica::offloop::OffLoop::of_present(&live, Some(Box::new(runner(true)))).expect("a copy");
            live.advance(Frame(72), &mut s);
            let want: Vec<(u64, Hash)> = (24..=72).step_by(K as usize).map(|f| (f, roots_at(&mut live, f))).collect();
            assert_eq!(step_copy(&mut copy, &s, 72), want);
            assert_eq!(LAMPS.map(|n| intensity(copy.replica(), n)), LAMPS.map(|n| intensity(&live, n)));
            assert_eq!((copy.faults(), live.faults()), (0, 0));
        });
    }

    /// A late entry rolls the replica back across frames where the lamps switched: the replay reaches the roots the
    /// in-order run reached.
    #[test]
    fn a_rollback_replays_the_lamp_to_the_same_roots() {
        big_stack(|| {
            let keys = keys();
            let mut b = EntryBuilder::new(&keys, 0);
            let late = edit(&mut b, 12, vec![Op::Delete { id: Target::Existing(oid(BALL)) }]);
            let mut all = Source::default();
            all.add(late.clone());
            let mut a = replica_of(lit()).with_runner(Box::new(runner(true)));
            a.advance(Frame(40), &mut all);
            let mut s = Source::default();
            let mut r = replica_of(lit()).with_runner(Box::new(runner(true)));
            r.advance(Frame(30), &mut s);
            s.add(late);
            let adv = r.advance(Frame(40), &mut s);
            assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 12), "rolled back: {adv:?}");
            assert_eq!((a.faults(), r.faults()), (0, 0));
            assert_eq!(roots(&mut r, 40), roots(&mut a, 40));
            assert_eq!(roots(&mut r, 40).len(), 6);
            assert_eq!(LAMPS.map(|n| intensity(&r, n)), LAMPS.map(|n| intensity(&a, n)));
        });
    }

    #[test]
    fn nearby_queries_replay_to_the_same_roots_at_one_and_eight_physics_workers() {
        big_stack(|| {
            const CENTRE: u128 = 80;
            const FIXED: u128 = 81;
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/positions");
            let target_dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
            let wasm = pe_logic::build::build(&toolchain(), &dir, &pe_logic::build::engine_sdk(), &target_dir)
                .unwrap_or_else(|e| panic!("{e}"));
            let settings = Settings::default();
            let script = Script::load(&runtime::engine(&settings).unwrap(), settings, &wasm).unwrap();
            let module = script.module_hash();
            let manifest = run::read_manifest(&script).unwrap();
            let mut components = vec![tag_desc(&v())];
            for component in manifest.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)) {
                let fields = run::component_desc(component, ComponentId(0)).unwrap().fields().to_vec();
                let id = script_component_id(&v(), &component.name, fields).unwrap();
                components.push(run::component_desc(component, id).unwrap());
            }
            let id_of = |name: &str| components.iter().find(|d| d.name() == name).unwrap().id();
            let (nearby, target) = (id_of("Nearby"), id_of("Target"));

            let line = LineId(Hash([1; 32]));
            let mut world = pe_world::preset::plane_on(line, 1, BlobStore::default(), Pos::ORIGIN);
            let keys = keys();
            world.set_member(keys.key(0), perm::EDITOR);
            world.create(oid(BALL), None, MemberKey([1; 32]), GENESIS).unwrap();
            world.insert(oid(BALL), Transform::at(pos(0.0, 1.0, 0.0))).unwrap();
            world
                .insert(
                    oid(BALL),
                    RigidBody { kind: body_kind::DYNAMIC, gravity_scale: 1.0, ..RigidBody::STATIC_DEFAULT },
                )
                .unwrap();
            world
                .insert(
                    oid(BALL),
                    Collider {
                        kind: shape_kind::SPHERE,
                        density: 800.0,
                        own_density: 1,
                        size: [0.1, 0.0, 0.0],
                        ..Collider::default()
                    },
                )
                .unwrap();
            let mut author = EntryBuilder::on_line(&keys, 0, line);
            let commit = tx(vec![
                Op::Register { components, modes: vec![] },
                Op::commit_script(AssetTarget::New(0), None, source(), Hash([1; 32]), Hash([2; 32]), module, 0),
            ]);
            let entry = author.next(Class::Edit, Frame(0), Bytes::from(commit.encode()));
            let e = &entry.entry;
            let asset = pe_world::script::asset_created(e.line, e.author, e.chain, e.seq, 0);
            applied(&world.apply_edit(Frame(0), &entry).0);
            assert_eq!(world.end_frame(Frame(0)).activated.len(), 1);
            for (id, x) in [(CENTRE, 0.0), (FIXED, 2.0)] {
                world.create(oid(id), None, MemberKey([1; 32]), GENESIS).unwrap();
                world.insert(oid(id), Transform::at(pos(x, 1.0, 0.0))).unwrap();
            }
            let set = |id, component, bytes| Op::SetRow {
                id: Target::Existing(oid(id)),
                row: Row { component, instance: 0, bytes },
            };
            let mut request = vec![0; 88];
            request[64..68].copy_from_slice(&4.0f32.to_le_bytes());
            let rows = vec![
                set(CENTRE, nearby, request),
                set(CENTRE, tag_desc(&v()).id(), vec![]),
                set(FIXED, target, 10u32.to_le_bytes().to_vec()),
                set(BALL, target, 20u32.to_le_bytes().to_vec()),
            ];
            applied(&world.apply_edit(Frame(0), &edit(&mut author, 0, rows)).0);
            let late = edit(&mut author, 3, vec![Op::Delete { id: Target::Existing(oid(BALL)) }]);
            let make = |workers| {
                let mut config =
                    ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
                // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
                config.on_loop_cap = u64::MAX;
                config.cut_every = K;
                config.physics = config.physics.with_workers(workers);
                let mut runner = runner(false);
                assert_eq!(runner.insert(&wasm).unwrap(), module);
                ReplicaImpl::new(PeWorld::new(world.clone(), DomainId(0)), config)
                    .unwrap()
                    .with_runner(Box::new(runner))
            };
            let count_sum = |replica: &ReplicaImpl<PeWorld>| {
                let row = replica.world().world().store().get_raw(nearby, oid(CENTRE)).unwrap();
                (
                    u32::from_le_bytes(row[56..60].try_into().unwrap()),
                    u32::from_le_bytes(row[60..64].try_into().unwrap()),
                )
            };
            let mut expected = make(1);
            let mut ordered = Source::default();
            ordered.add(late.clone());
            expected.advance(Frame(16), &mut ordered);
            assert_eq!(count_sum(&expected), (1, 10));
            assert_eq!(expected.world().world().modules()[&asset].faulted, None);
            let expected_roots = roots(&mut expected, 16);
            assert_eq!(expected_roots.len(), 3);

            for workers in [1, 8] {
                let mut replica = make(workers);
                let mut source = Source::default();
                replica.advance(Frame(7), &mut source);
                assert_eq!(count_sum(&replica), (2, 30));
                source.add(late.clone());
                let advanced = replica.advance(Frame(16), &mut source);
                assert!(advanced.rolled_back_to.is_some_and(|f| f.0 <= 3), "{advanced:?}");
                assert_eq!(count_sum(&replica), (1, 10));
                assert_eq!(replica.world().world().modules()[&asset].faulted, None);
                assert_eq!(roots(&mut replica, 16), expected_roots, "{workers} physics workers");
            }
        });
    }

    /// pe-logic's tally script (its batch runner's test script) through the replica. Its `spawn` system creates a child
    /// and emits `spawned` with the count made so far: the event becomes an S5 effect under its declared name's kind,
    /// and the child is in the world. Its `trouble` system panics after the physics: the fault is world state (the
    /// modules row records it) and the script runs no more, so the second spawn never happens.
    #[test]
    fn a_script_event_reaches_the_view_and_a_fault_stops_the_script() {
        big_stack(|| {
            const SPAWNER: u128 = 80;
            const TROUBLE: u128 = 81;
            let wasm = tally();
            let mut runner = runner(false);
            let module = runner.insert(wasm).expect("the tally loads");
            let s = Settings::default();
            let m = run::read_manifest(&Script::load(&runtime::engine(&s).unwrap(), s, wasm).unwrap()).unwrap();
            let own = m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name));
            let desc = |c: &pe_logic::manifest::Component| {
                let fields = run::component_desc(c, ComponentId(0)).unwrap().fields().to_vec();
                run::component_desc(c, script_component_id(&v(), &c.name, fields).unwrap()).unwrap()
            };
            let descs: Vec<ComponentDesc> = own.map(desc).collect();
            let id_of = |name: &str| descs.iter().find(|d| d.name() == name).expect("a tally component").id();
            let (spawner, trouble) = (id_of("Spawner"), id_of("Trouble"));
            let trouble_size = descs.iter().find(|d| d.id() == trouble).expect("Trouble").size();
            let mut w = floor_and_ball();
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
            for n in [SPAWNER, TROUBLE] {
                w.create(oid(n), None, MemberKey([1; 32]), GENESIS).expect("an object");
                w.insert(oid(n), Transform::at(pos(0.0, 3.0, n as f64 - 80.0))).expect("its transform");
            }
            let set = |n, component, bytes| Op::SetRow {
                id: Target::Existing(oid(n)),
                row: Row { component, instance: 0, bytes },
            };
            let left: Vec<u8> = [2u32, 0].iter().flat_map(|x| x.to_le_bytes()).collect();
            let mut panics = vec![0; trouble_size];
            panics[..4].copy_from_slice(&2u32.to_le_bytes());
            let ops = vec![
                set(SPAWNER, spawner, left),
                set(SPAWNER, tag_desc(&v()).id(), vec![]),
                set(TROUBLE, trouble, panics),
                set(TROUBLE, tag_desc(&v()).id(), vec![]),
            ];
            applied(&w.apply_edit(Frame(0), &edit(&mut b, 0, ops)).0);
            let mut r = replica_of(w).with_runner(Box::new(runner));
            let objects = r.world().world().store().objects().len();
            r.advance(Frame(3), &mut Source::default());
            assert_eq!((r.frame(), r.faults(), r.script_counts().missing), (Frame(3), 0, 0));
            let row = r.world().world().modules()[&asset()].clone();
            assert_eq!(row.faulted, None, "it goes on elsewhere");
            assert_eq!(r.script_counts().host_faults, 0);
            // The runner's sentence for it names the frame the world marks (F5), and stays while the world marks it.
            let notes = r.script_notes();
            let (on, what) = notes.stopped_on.get(&asset()).expect("the runner's note");
            assert!(*on == 1 && what.contains(&format!("on object {TROUBLE:032x} at step 1:")), "{on} {what}");
            assert!(notes.faults.is_empty(), "{:?}", notes.faults);
            // One that joined later didn't see it happen, and says so all the same.
            let mut late = replica_of(r.world().world().clone()).with_runner({
                let mut runner = LogicRunner::with_defaults().expect("a runner");
                runner.insert(wasm).expect("the tally loads");
                Box::new(runner)
            });
            late.advance(Frame(5), &mut Source::default());
            let notes = late.script_notes();
            let (on, what) = notes.stopped_on.get(&asset()).expect("from the mark");
            assert!(
                *on == 1 && what.contains(&format!("on object {TROUBLE:032x} at step 1: it panicked")),
                "{on} {what}"
            );
            let view = r.view();
            let kind = EffectKind::Script(event_kind(&asset(), "spawned"));
            let key = |f| {
                let object = oid(SPAWNER);
                EffectKey { frame: Frame(f), cause: EffectCause::Logic, object, kind, ordinal: 0 }
            };
            assert_eq!(keys_of(&view), [key(1), key(2)], "the spawner makes its second one all the same");
            let made: Vec<_> = view.effects.iter().map(|e| e.data.to_vec()).collect();
            assert_eq!(made, [0u32, 1].map(|n| n.to_le_bytes().to_vec()));
            assert_eq!(r.world().world().store().objects().len(), objects + 2, "its two children");
        });
    }

    /// What is off is so on every machine alike (logic.md 3.2a), with pe-logic's `switch`: a counter is switched off at 10
    /// and on at 20, its bell is pulled while it's off and once after, and a script destroys a folder at 30, which brings
    /// what lies in it into play. A machine that hears of both late rolls back to the same roots, and one that starts from
    /// the state at 16 goes on as the others do.
    #[test]
    fn scripts_follow_a_switch_through_a_rollback_and_from_a_later_start() {
        big_stack(|| {
            const IT: u128 = 90;
            const WATCH: u128 = 91;
            const CRATE: u128 = 92;
            const PLAIN: u128 = 93;
            const INNER: u128 = 94;
            const ORDER: u128 = 95;
            static W: OnceLock<Vec<u8>> = OnceLock::new();
            let wasm = W.get_or_init(|| {
                let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/switch");
                let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
                pe_logic::build::build(&toolchain(), &dir, &pe_logic::build::engine_sdk(), &target)
                    .unwrap_or_else(|e| panic!("{e}"))
            });
            let runner = || {
                let mut r = runner(false);
                r.insert(wasm).expect("the switch script loads");
                Box::new(r)
            };
            let d = runner().inbox().describe(wasm, &v()).unwrap_or_else(|e| panic!("{e}"));
            let id_of = |name: &str| d.components.iter().find(|c| c.name() == name).expect("a component").id();
            let set = |n: u128, component, bytes| Op::SetRow {
                id: Target::Existing(oid(n)),
                row: Row { component, instance: 0, bytes },
            };
            let words = |w: &[u32]| w.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
            let to = |n: u128, rest: [u32; 2]| {
                let id = [(n >> 64) as u64, n as u64].iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
                [id, words(&rest)].concat()
            };
            let keys = keys();
            let mut b = EntryBuilder::new(&keys, 0);
            let mut w = floor_and_ball();
            w.register_folders();
            let mut components = vec![tag_desc(&v())];
            components.extend(d.components.iter().cloned());
            let commit = tx(vec![
                Op::Register { components, modes: vec![] },
                Op::commit_script(AssetTarget::New(0), None, source(), Hash([1; 32]), Hash([2; 32]), d.module, 0),
            ]);
            applied(&w.apply_edit(Frame(0), &b.next(Class::Edit, Frame(0), Bytes::from(commit.encode()))).0);
            assert_eq!(w.end_frame(Frame(0)).activated.len(), 1, "active from frame 1 (6.2a)");
            for (n, parent) in
                [(IT, None), (WATCH, None), (CRATE, None), (PLAIN, Some(CRATE)), (INNER, Some(PLAIN)), (ORDER, None)]
            {
                w.create(oid(n), parent.map(oid), MemberKey([1; 32]), GENESIS).expect("an object");
                w.insert(oid(n), Transform::at(pos(n as f64 - 90.0, 3.0, 0.0))).expect("its transform");
                if n != PLAIN {
                    applied(&w.apply_edit(Frame(0), &edit(&mut b, 0, vec![set(n, tag_desc(&v()).id(), vec![])])).0);
                }
            }
            w.insert(oid(CRATE), Folder::default()).expect("a folder");
            let (count, bell, rung, follow) = (id_of("Count"), id_of("Bell"), id_of("Rung"), id_of("Follow"));
            let order = |kind: u32| set(ORDER, id_of("Order"), to(CRATE, [kind, 0]));
            let ops = vec![
                set(IT, count, words(&[0])),
                set(IT, bell, words(&[0])),
                set(IT, rung, words(&[0])),
                set(WATCH, follow, to(IT, [0, 0])),
                set(INNER, count, words(&[0])),
                order(0),
            ];
            applied(&w.apply_edit(Frame(0), &edit(&mut b, 0, ops)).0);

            let switch = |on: u8| set(IT, Active::ID, bytemuck::bytes_of(&Active { on, ..Active::default() }).to_vec());
            let [off, pull, on, again, destroy] = [
                (10, switch(0)),
                (14, set(IT, bell, words(&[1]))),
                (20, switch(1)),
                (26, set(IT, bell, words(&[2]))),
                (30, order(1)),
            ]
            .map(|(at, op)| edit(&mut b, at, vec![op]));
            // The counter's steps, how often its bell rang, what the link shows, and the steps of the one in the folder.
            let read = |r: &ReplicaImpl<PeWorld>| {
                let word = |n: u128, c, at: usize| {
                    let row = r.world().world().store().get_raw(c, oid(n)).expect("a row");
                    u32::from_le_bytes(row[at..at + 4].try_into().unwrap())
                };
                (word(IT, count, 0), word(IT, rung, 0), word(WATCH, follow, 16), word(INNER, count, 0))
            };

            let mut all = Source::default();
            [&off, &pull, &on, &again, &destroy].into_iter().for_each(|e| all.add(e.clone()));
            let mut whole = replica_of(w.clone()).with_runner(runner());
            whole.advance(Frame(10), &mut all);
            assert_eq!(read(&whole), (9, 0, 0, 0));
            whole.advance(Frame(16), &mut all);
            assert_eq!(read(&whole), (9, 0, 1, 0), "off, and the link goes on");
            let at_16 = whole.world().world().clone();
            whole.advance(Frame(24), &mut all);
            assert_eq!(read(&whole), (13, 0, 1, 0), "on again, and the pull meanwhile rang nothing");
            whole.advance(Frame(30), &mut all);
            assert_eq!(read(&whole), (19, 1, 2, 0));
            whole.advance(Frame(48), &mut all);
            let end = read(&whole);
            assert_eq!((end.0, end.1, end.2), (37, 1, 2));
            assert!((17..=18).contains(&end.3), "out of the folder from step 30 on: {}", end.3);

            let mut s = Source::default();
            [&pull, &on, &again].into_iter().for_each(|e| s.add(e.clone()));
            let mut late = replica_of(w).with_runner(runner());
            late.advance(Frame(36), &mut s);
            assert_eq!(read(&late), (35, 2, 2, 0), "neither the switch nor the order is known here yet");
            [off, destroy.clone()].into_iter().for_each(|e| s.add(e));
            let adv = late.advance(Frame(48), &mut s);
            assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 10), "rolled back: {adv:?}");
            assert_eq!(read(&late), end);
            assert_eq!(roots(&mut late, 48), roots(&mut whole, 48));

            let mut rest = Source::default();
            [on, again, destroy].into_iter().for_each(|e| rest.add(e));
            let mut joined = replica_of(at_16).with_runner(runner());
            joined.advance(Frame(48), &mut rest);
            assert_eq!(read(&joined), end);
            assert_eq!((whole.faults(), late.faults(), joined.faults()), (0, 0, 0));
            for r in [&whole, &late, &joined] {
                let looks = r.script_counts().looks;
                assert_eq!((looks.missed, looks.near_missed), (0, 0));
            }
        });
    }

    /// logic.md 7.5's hand-off, with pe-logic's `roster`: the shared script gives the job to the first player present in
    /// the step where the player who had it leaves, and is told of a join once. A machine that learns of the leave late
    /// steps to the same roots. The stage says it read more than its bound objects, so a partial re-run goes whole. A
    /// system that didn't declare the list faults when it reads it.
    #[test]
    fn a_shared_script_hands_a_job_on_when_its_player_leaves_on_every_machine_alike() {
        big_stack(|| {
            const JOB: u128 = 90;
            const SLY: u128 = 91;
            static W: OnceLock<Vec<u8>> = OnceLock::new();
            let wasm = W.get_or_init(|| {
                let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/roster");
                let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
                pe_logic::build::build(&toolchain(), &dir, &pe_logic::build::engine_sdk(), &target)
                    .unwrap_or_else(|e| panic!("{e}"))
            });
            let runner = || {
                let mut r = runner(false);
                r.insert(wasm).expect("the roster loads");
                Box::new(r)
            };
            let d = runner().inbox().describe(wasm, &v()).unwrap_or_else(|e| panic!("{e}"));
            assert!(!d.local, "reading the member list doesn't make a script local");
            let id_of = |name: &str| d.components.iter().find(|c| c.name() == name).expect("a component").id();
            let (job, sly) = (id_of("Job"), id_of("Sly"));
            let keys = TestKeys::new(5, 4);
            let [mut a, mut b] = [0, 1].map(|i| EntryBuilder::new(&keys, i));
            let mut w = floor_and_ball();
            w.set_member(keys.key(0), perm::EDITOR | perm::ADMIN);
            w.set_member(keys.key(1), perm::EDITOR);
            w.set_member(keys.key(2), perm::EDITOR);
            let mut components = vec![tag_desc(&v())];
            components.extend(d.components.iter().cloned());
            let commit = tx(vec![
                Op::Register { components, modes: vec![] },
                Op::commit_script(AssetTarget::New(0), None, source(), Hash([1; 32]), Hash([2; 32]), d.module, 0),
            ]);
            applied(&w.apply_edit(Frame(0), &a.next(Class::Edit, Frame(0), Bytes::from(commit.encode()))).0);
            for i in [1, 2] {
                let mut b = EntryBuilder::new(&keys, i);
                let attest = vec![Op::AttestBuild { script: asset(), version: v(), module: d.module }];
                applied(&w.apply_edit(Frame(0), &edit(&mut b, 0, attest)).0);
            }
            assert_eq!(w.end_frame(Frame(0)).activated.len(), 1, "active from frame 1 (6.2a)");
            for (n, c, bytes) in [(JOB, job, [&keys.key(1).0[..], &[0; 12]].concat()), (SLY, sly, vec![0; 4])] {
                w.create(oid(n), None, MemberKey([1; 32]), GENESIS).expect("an object");
                let set = |component, bytes| Op::SetRow {
                    id: Target::Existing(oid(n)),
                    row: Row { component, instance: 0, bytes },
                };
                let mut ops = vec![set(c, bytes)];
                ops.extend((n == JOB).then(|| set(tag_desc(&v()).id(), vec![])));
                applied(&w.apply_edit(Frame(0), &edit(&mut a, 0, ops)).0);
            }
            // The key with the job leaves at 20; another joins at 10.
            let admit = pe_seams::Admit::new(keys.key(3), perm::EDITOR);
            let admit = a.next(Class::Protocol, Frame(10), admit.encode());
            let leave = b.next(Class::Protocol, Frame(20), Bytes::from_static(pe_seams::LEAVE));
            let read = |r: &ReplicaImpl<PeWorld>| {
                let row = r.world().world().store().get_raw(job, oid(JOB)).expect("a job row").to_vec();
                let n = [32, 36, 40].map(|i| u32::from_le_bytes(row[i..i + 4].try_into().unwrap()));
                (MemberKey(row[..32].try_into().unwrap()), n)
            };
            let first = (0..4).filter(|&i| i != 1).map(|i| keys.key(i)).min().expect("three stay");

            let mut all = Source::default();
            all.add(admit.clone());
            all.add(leave.clone());
            let mut whole = replica_of(w.clone()).with_runner(runner());
            whole.advance(Frame(10), &mut all);
            assert_eq!(read(&whole), (keys.key(1), [3, 0, 0]), "before the join");
            whole.advance(Frame(11), &mut all);
            assert_eq!(read(&whole), (keys.key(1), [4, 1, 0]), "in the join's step");
            whole.advance(Frame(20), &mut all);
            assert_eq!(read(&whole), (keys.key(1), [4, 1, 0]));
            whole.advance(Frame(21), &mut all);
            assert_eq!(read(&whole), (first, [3, 1, 1]), "in the leave's step");
            whole.advance(Frame(40), &mut all);
            assert_eq!(read(&whole), (first, [3, 1, 1]));

            let mut s = Source::default();
            s.add(admit);
            let mut late = replica_of(w.clone()).with_runner(runner());
            late.advance(Frame(30), &mut s);
            assert_eq!(read(&late), (keys.key(1), [4, 1, 0]), "the leave isn't known here yet");
            s.add(leave);
            let adv = late.advance(Frame(40), &mut s);
            assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 20), "rolled back: {adv:?}");
            assert_eq!(read(&late), (first, [3, 1, 1]));
            assert_eq!((whole.faults(), late.faults()), (0, 0));
            assert_eq!(roots(&mut late, 40), roots(&mut whole, 40));

            // One stage by hand: what it says it read, and the undeclared read.
            let (fx, faulted) = (fixture_of(&w), BTreeSet::new());
            let (guard, check): (pe_world::script::StageGuard, pe_world::script::StageCheck) =
                (Arc::new(|_| false), Arc::new(|_, _, _| Ok(())));
            let mut store = fx.store.clone();
            store.insert_raw(tag_desc(&v()).id(), oid(SLY), &[]).expect("its tag");
            let members = w.member_list();
            let world = StageWorld {
                steps_before: 0,
                frame: Frame(1),
                line: fx.line,
                rate_hz: 60,
                guard: &guard,
                faulted: &faulted,
                check: &check,
                acts: None,
                per_player: None,
                pins: &std::sync::Arc::default(),
                modules: None,
                members: &members,
                touches: true,
                elsewhere: None,
            };
            let mut r = runner();
            let pre = r.run_stage(Stage::LogicPrePhysics, &fx.scripts, &mut store, &world);
            assert!(pre.report.scripts.iter().any(|t| t.reads_other), "{:?}", pre.report.scripts);
            assert!(pre.report.faults.is_empty(), "{:?}", pre.report.faults);
            let post = r.run_stage(Stage::LogicPostPhysics, &fx.scripts, &mut store, &world);
            // It stops on its object alone (3.6): step, fault and system are in the mark there.
            let mark = store.get_raw(id_of(pe_world::script::STOPS_NAME), oid(SLY)).map(|row| row[8..12].to_vec());
            let undeclared = pe_logic::runtime::Fault::Other(String::new()).code().map(|c| vec![c, 0, 0, 0]);
            assert_eq!((post.report.faults.len(), mark), (0, undeclared), "{:?}", post.report);
        });
    }

    /// The budget of work a step's scripts share (logic.md 4.5), with pe-logic's `busy`: an edit makes its object count
    /// far more, the budget runs out in that very step, and the script stops there. An earlier delete of that object,
    /// arriving late, undoes the stop; the edit, arriving late, brings it at the same step. Either way every machine
    /// has the same roots. The same for one that panics from the edit on, and is stopped on that object only.
    #[test]
    fn a_script_stopped_for_too_much_work_is_stopped_at_the_same_step_after_a_rollback() {
        big_stack(|| {
            const HEAVY: u128 = 92;
            static W: OnceLock<Vec<u8>> = OnceLock::new();
            let wasm = W.get_or_init(|| {
                let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/busy");
                let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
                pe_logic::build::build(&toolchain(), &dir, &pe_logic::build::engine_sdk(), &target)
                    .unwrap_or_else(|e| panic!("{e}"))
            });
            let runner = || {
                let run = RunSettings { fuel_per_step: 4_000_000, fuel_per_call: 3_900_000, ..RunSettings::default() };
                let mut r = LogicRunner::new(Settings::default(), run).expect("a runner");
                r.insert(wasm).expect("the busy script loads");
                Box::new(r)
            };
            let d = runner().inbox().describe(wasm, &v()).unwrap_or_else(|e| panic!("{e}"));
            let busy = d.components.iter().find(|c| c.name() == "Busy").expect("a component").id();
            let keys = keys();
            let mut b = EntryBuilder::new(&keys, 0);
            let mut w = floor_and_ball();
            let mut components = vec![tag_desc(&v())];
            components.extend(d.components.iter().cloned());
            let commit = tx(vec![
                Op::Register { components, modes: vec![] },
                Op::commit_script(AssetTarget::New(0), None, source(), Hash([1; 32]), Hash([2; 32]), d.module, 0),
            ]);
            applied(&w.apply_edit(Frame(0), &b.next(Class::Edit, Frame(0), Bytes::from(commit.encode()))).0);
            assert_eq!(w.end_frame(Frame(0)).activated.len(), 1, "active from frame 1 (6.2a)");
            w.create(oid(HEAVY), None, MemberKey([1; 32]), GENESIS).expect("an object");
            let set = |component, bytes| Op::SetRow {
                id: Target::Existing(oid(HEAVY)),
                row: Row { component, instance: 0, bytes },
            };
            let spins = |n: u32| set(busy, [n, 0, 0].iter().flat_map(|x| x.to_le_bytes()).collect());
            let rows = vec![spins(10), set(tag_desc(&v()).id(), vec![])];
            applied(&w.apply_edit(Frame(0), &edit(&mut b, 0, rows)).0);

            // Either stage's count fits by itself; the two together don't.
            let delete = edit(&mut b, 12, vec![Op::Delete { id: Target::Existing(oid(HEAVY)) }]);
            let grow = edit(&mut b, 20, vec![spins(200_000)]);
            let panics = [10u32, 0, 1].iter().flat_map(|x| x.to_le_bytes()).collect();
            let panics = edit(&mut b, 20, vec![set(busy, panics)]);
            let mark = d.components.iter().find(|c| c.name() == "pe.stopped").expect("a place for its stops").id();
            let cases = [(&grow, 1), (&panics, 3)].into_iter().flat_map(|(brings, code)| {
                [(vec![brings.clone()], delete.clone(), false, code), (vec![], brings.clone(), true, code)]
            });
            for (first, late, stops, code) in cases {
                let stopped = |r: &ReplicaImpl<PeWorld>| {
                    let w = r.world().world();
                    let mark = w.store().get_raw(mark, oid(HEAVY)).and_then(run::Stopped::read);
                    assert!(mark.is_none() || w.modules()[&asset()].faulted.is_none());
                    mark.map(|m| (Frame(m.step), m.code)).or(w.modules()[&asset()].faulted)
                };
                let mut all = Source::default();
                let mut s = Source::default();
                for e in &first {
                    all.add(e.clone());
                    s.add(e.clone());
                }
                all.add(late.clone());
                let mut knew = replica_of(w.clone()).with_runner(runner());
                knew.advance(Frame(48), &mut all);
                assert_eq!(
                    stopped(&knew).map(|(f, code)| ((20..=21).contains(&f.0), code)),
                    stops.then_some((true, code))
                );
                let mut r = replica_of(w.clone()).with_runner(runner());
                r.advance(Frame(30), &mut s);
                assert_eq!(stopped(&r).is_some(), !stops, "with what it knew then");
                if !stops && code == 3 {
                    assert_eq!(r.script_notes().stopped_on[&asset()].0, 1);
                } else if !stops {
                    let why = r.script_notes().faults[&asset()].clone();
                    assert!(why.starts_with("all the scripts here did more work"), "{why}");
                }
                s.add(late);
                let adv = r.advance(Frame(48), &mut s);
                assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 20), "rolled back: {adv:?}");
                assert_eq!(stopped(&r), stopped(&knew));
                assert_eq!(r.script_notes().stopped_on.len(), usize::from(stops && code == 3));
                assert_eq!((knew.faults(), r.faults()), (0, 0));
                assert_eq!(roots(&mut r, 48), roots(&mut knew, 48));
            }
        });
    }

    /// A runner without the lamp's module steps on and counts the lamp missing at each stage; the lamps stay dark.
    #[test]
    fn without_the_module_the_lamp_is_missing_and_stays_dark() {
        big_stack(|| {
            let mut s = Source::default();
            let mut r = replica_of(lit()).with_runner(Box::new(runner(false)));
            r.advance(Frame(10), &mut s);
            assert_eq!((r.frame(), r.faults()), (Frame(10), 0));
            assert_eq!(LAMPS.map(|n| intensity(&r, n)), [0.0; 3]);
            assert_eq!(r.script_counts().missing, 18, "one per stage, frames 1 to 9");
        });
    }

    /// A module loaded through the runner's inbox on another thread (pe-app's build thread, logic.md 6.2 steps 3-4) is
    /// held from the start of the runner's next frame: the lamp, missing at frames 1 to 9, runs from frame 10, and
    /// after frame 29 each lamp's glow is what its rule gives there, as with the module from the start.
    #[test]
    fn a_module_loaded_through_the_inbox_runs_from_the_next_frame() {
        big_stack(|| {
            let runner = runner(false);
            let inbox = runner.inbox();
            let mut s = Source::default();
            let mut r = replica_of(lit()).with_runner(Box::new(runner));
            r.advance(Frame(10), &mut s);
            assert_eq!(r.script_counts().missing, 18, "one per stage, frames 1 to 9");
            let build = std::thread::Builder::new().stack_size(inbox.thread_stack());
            let loaded = build.spawn(move || inbox.load(wasm())).unwrap().join().unwrap();
            assert_eq!(loaded.expect("the lamp loads"), parts().0);
            r.advance(Frame(30), &mut s);
            assert_eq!((r.frame(), r.faults()), (Frame(30), 0));
            assert_eq!(r.script_counts().missing, 18, "none from frame 10");
            assert_eq!(LAMPS.map(|n| intensity(&r, n)), [1.0, 0.0, 0.0]);
        });
    }

    /// The runner takes what its inbox loaded at a frame's start only, so both stages of a frame see the same modules:
    /// loaded between them, the lamp is missing at both stages of that frame and runs at the next frame's first stage.
    /// A module that won't load is refused at the load.
    #[test]
    fn a_module_loaded_between_a_frames_stages_waits_for_the_next_frame() {
        big_stack(|| {
            let fx = fixture_of(&lit());
            let mut r = runner(false);
            let inbox = r.inbox();
            let mut store = fx.store.clone();
            let faulted = BTreeSet::new();
            let guard: pe_world::script::StageGuard = Arc::new(|_| false);
            let check: pe_world::script::StageCheck = Arc::new(|_, _, _| Ok(()));
            let no_pins = std::sync::Arc::<pe_world::cycle_pins::Pins>::default();
            let nobody = pe_world::MemberList::default();
            let world = |frame| StageWorld {
                steps_before: 0,
                frame: Frame(frame),
                line: fx.line,
                rate_hz: 60,
                guard: &guard,
                faulted: &faulted,
                check: &check,
                acts: None,
                per_player: None,
                pins: &no_pins,
                modules: None,
                members: &nobody,
                touches: true,
                elsewhere: None,
            };
            assert!(inbox.load(b"not a module").is_err());
            let pre = r.run_stage(Stage::LogicPrePhysics, &fx.scripts, &mut store, &world(0));
            assert_eq!(inbox.load(wasm()).expect("the lamp loads"), parts().0);
            assert!(!r.holds(&parts().0), "not before the next frame");
            let post = r.run_stage(Stage::LogicPostPhysics, &fx.scripts, &mut store, &world(0));
            assert!(pre.report.written.is_empty(), "{pre:?}");
            // Both scripts, in the fixture's order (the lamp's id is derived from its commit, 7.9).
            let both = vec![asset(), [8; 32]];
            assert_eq!((pre.missing, post.missing), (both.clone(), both));
            let next = r.run_stage(Stage::LogicPrePhysics, &fx.scripts, &mut store, &world(1));
            assert!(r.holds(&parts().0));
            assert_eq!(next.missing, vec![[8; 32]]);
            let glow = parts().1[1].id();
            assert_eq!(next.report.written, [(glow, oid(LAMPS[0])), (glow, oid(LAMPS[2]))]);
        });
    }

    /// Joiner archives piece 4 (divergence.md row 4b): runners forked from one, and those its inbox makes, share one
    /// module set. A module loaded once reaches each of them, and each keeps its own per-frame state, so forks run the
    /// lamp exactly as one runner does (the conformance check). `wait_loaded` returns once the module arrives, stops
    /// when the build service reports it can't give it or the caller cancels, and counts the time it waited.
    #[test]
    fn forked_runners_share_one_module_set_and_wait_for_a_module() {
        use pe_replica::Waited;
        use std::sync::atomic::AtomicBool;
        big_stack(|| {
            let live = runner(false);
            let inbox = live.inbox();
            let (mut o, mut w) = (live.fork(), inbox.runner());
            let module = parts().0;
            let never = AtomicBool::new(false);
            // (M2 F6 E, part 2) The build service started it: every runner of the set says it is building, until it
            // loads.
            inbox.build_started(module);
            assert!(o.building(&module) && w.building(&module) && live.building(&module), "under way");
            // Loaded on another thread while O waits: O wakes with it, W takes it at once, the live runner holds it
            // from its next frame start.
            let loader = {
                let inbox = inbox.clone();
                let build = std::thread::Builder::new().stack_size(inbox.thread_stack());
                build
                    .spawn(move || {
                        std::thread::sleep(Duration::from_millis(150));
                        inbox.load(wasm())
                    })
                    .unwrap()
            };
            assert_eq!(o.wait_loaded(&module, &never), Ok(()));
            assert!(o.holds(&module) && o.waited() >= Duration::from_millis(100), "waited {:?}", o.waited());
            assert_eq!(loader.join().unwrap().expect("the lamp loads"), module);
            assert!(!o.building(&module) && !w.building(&module), "loaded: no longer building");
            assert_eq!(w.wait_loaded(&module, &never), Ok(()));
            assert!(w.waited() < Duration::from_millis(100), "W found it on the shelf");
            assert!(!live.holds(&module), "the live runner takes it at its next frame start");
            assert!(live.fork().holds(&module), "a fork made now holds it from the start");
            // A module the build service can't give, and a cancelled wait: each ends at once, and says which.
            let mut other = module;
            other.0[0] ^= 1;
            inbox.build_started(other);
            assert!(w.building(&other) && !w.build_failed(&other), "under way");
            inbox.fail(other, "its build failed here".into());
            assert!(!w.building(&other) && w.build_failed(&other), "failed: no longer building");
            let mut fourth = module;
            fourth.0[2] ^= 1;
            inbox.build_started(fourth);
            assert!(w.building(&fourth), "under way");
            inbox.build_stopped(fourth);
            assert!(!w.building(&fourth) && !w.build_failed(&fourth), "stopped: neither building nor failed");
            assert_eq!(o.wait_loaded(&other, &never), Err(Waited::Failed("its build failed here".into())));
            assert_eq!(w.wait_loaded(&other, &never), Err(Waited::Failed("its build failed here".into())));
            let mut third = module;
            third.0[1] ^= 1;
            assert_eq!(w.wait_loaded(&third, &AtomicBool::new(true)), Err(Waited::Cancelled));
            // A module inserted into one runner of the set reaches the rest: a fork made before, and an inbox's runner.
            let mut first = runner(false);
            let mut early = first.fork();
            assert_eq!(first.insert(wasm()).expect("the lamp loads"), module);
            assert!(first.inbox().runner().holds(&module), "an inbox's runner holds what was inserted");
            assert_eq!(early.wait_loaded(&module, &never), Ok(()), "an earlier fork takes it from the shelf");
            // Forks of a runner with the lamp run it as that runner does, replay included.
            let base = runner(true);
            pe_replica::logic::conformance(&|| Box::new(base.fork()), &fixture_of(&lit())).expect("forks agree");
        });
    }

    /// A script bound again after its row left (as on a rollback across its activation) runs as it did the first
    /// time: the runner binds a clone of the module it holds.
    #[test]
    fn a_script_bound_again_runs_as_it_did() {
        big_stack(|| {
            let fx = fixture_of(&lit());
            let mut r = runner(true);
            let faulted = BTreeSet::new();
            let guard: pe_world::script::StageGuard = Arc::new(|_| false);
            let check: pe_world::script::StageCheck = Arc::new(|_, _, _| Ok(()));
            let world = StageWorld {
                steps_before: 0,
                frame: Frame(0),
                line: fx.line,
                rate_hz: 60,
                guard: &guard,
                faulted: &faulted,
                check: &check,
                acts: None,
                per_player: None,
                pins: &std::sync::Arc::default(),
                modules: None,
                members: &Default::default(),
                touches: true,
                elsewhere: None,
            };
            let without: Vec<ScriptRow> = fx.scripts.iter().filter(|s| s.asset != asset()).cloned().collect();
            let mut stage = |scripts: &[ScriptRow]| {
                let mut store = fx.store.clone();
                let out = r.run_stage(Stage::LogicPrePhysics, scripts, &mut store, &world);
                (out.report.written, out.missing)
            };
            let first = stage(&fx.scripts);
            assert_eq!(first.0.len(), 2, "two lamps switch on: {first:?}");
            assert_eq!(stage(&without), (vec![], vec![[8; 32]]));
            for _ in 0..3 {
                assert_eq!(stage(&fx.scripts), first);
            }
        });
    }

    /// The n = 2 path of logic.md 6.2a with pe-logic's runner (@coordinator-opus). A commits the lamp at
    /// frame 2 holding its own build. B holds no module until its build thread loads the lamp through B's inbox, then
    /// attests at frame 6. The commit activates at frame 6's end on both, and A's edit at frame 8 tags the lamps. Both
    /// replicas take the same roots at every cut, run the lamp from frame 7, and glow at frame 29 as its rule gives. A
    /// third replica, which sees A's entry at frame 4 only after reaching frame 20, rolls back across the activation,
    /// binds the lamp again (a clone of the module it holds) and reaches A's roots.
    #[test]
    fn two_members_activate_a_built_module_at_the_same_frame_and_agree() {
        big_stack(|| {
            let keys = keys();
            let (module, descs) = parts();
            let mut world = floor_and_ball();
            world.set_member(keys.key(1), perm::EDITOR);
            for (k, &n) in LAMPS.iter().enumerate() {
                world.create(oid(n), None, MemberKey([1; 32]), GENESIS).expect("a lamp");
                world.insert(oid(n), Transform::at(pos(k as f64, 2.0, 0.0))).expect("its transform");
            }
            let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
            let mut components = vec![tag_desc(&v())];
            components.extend(descs.iter().cloned());
            let commit = tx(vec![
                Op::Register { components, modes: vec![] },
                Op::commit_script(AssetTarget::New(0), None, source(), Hash([1; 32]), Hash([2; 32]), *module, 2),
            ]);
            let commit = a.next(Class::Edit, Frame(2), Bytes::from(commit.encode()));
            let late = edit(&mut a, 4, vec![Op::Delete { id: Target::Existing(oid(BALL)) }]);
            let attest = edit(&mut b, 6, vec![Op::AttestBuild { script: asset(), version: v(), module: *module }]);
            let mut tags = Vec::new();
            for (k, &n) in LAMPS.iter().enumerate() {
                let blink: Vec<u8> = [1.0f32, PHASES[k], 2.0].iter().flat_map(|x| x.to_le_bytes()).collect();
                let set = |component, bytes| Op::SetRow {
                    id: Target::Existing(oid(n)),
                    row: Row { component, instance: 0, bytes },
                };
                tags.extend([
                    set(descs[0].id(), blink),
                    set(descs[1].id(), vec![0; 16]),
                    set(tag_desc(&v()).id(), vec![]),
                ]);
            }
            let tag = edit(&mut a, 8, tags);
            let source_of = |with_late: bool| {
                let mut s = Source::default();
                for e in [&commit, &attest, &tag] {
                    s.add(e.clone());
                }
                if with_late {
                    s.add(late.clone());
                }
                s
            };
            // B's build thread: the module reaches B's runner through its inbox, from another thread.
            let built = || {
                let runner = runner(false);
                let inbox = runner.inbox();
                let build = std::thread::Builder::new().stack_size(inbox.thread_stack());
                let loaded = build.spawn(move || inbox.load(wasm())).unwrap().join().unwrap();
                assert_eq!(loaded.expect("the lamp loads"), *module);
                runner
            };
            let mut author = replica_of(world.clone()).with_runner(Box::new(runner(true)));
            author.advance(Frame(30), &mut source_of(true));
            let mut voter = replica_of(world.clone()).with_runner(Box::new(built()));
            voter.advance(Frame(30), &mut source_of(true));
            for r in [&author, &voter] {
                assert_eq!((r.frame(), r.faults(), r.script_counts().missing), (Frame(30), 0, 0));
                assert_eq!(r.world().world().modules()[&asset()].activate_at, Frame(7));
                assert_eq!(LAMPS.map(|n| intensity(r, n)), [1.0, 0.0, 0.0]);
            }
            assert_eq!(roots(&mut voter, 30), roots(&mut author, 30));
            assert_eq!(roots(&mut author, 30).len(), 4);

            let mut s = source_of(false);
            let mut later = replica_of(world).with_runner(Box::new(built()));
            later.advance(Frame(20), &mut s);
            s.add(late);
            let adv = later.advance(Frame(30), &mut s);
            assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 4), "rolled back across F: {adv:?}");
            assert_eq!((later.frame(), later.faults(), later.script_counts().missing), (Frame(30), 0, 0));
            assert_eq!(roots(&mut later, 30), roots(&mut author, 30));
            assert_eq!(LAMPS.map(|n| intensity(&later, n)), [1.0, 0.0, 0.0]);
        });
    }

    /// The inbox describes a module as a commit of a version registers it, without holding it: the hash of its
    /// metered bytes and its own components under the version's ids, the lamp's Blink and Glow and the one for its stops. A frame later the
    /// runner still holds nothing, and the lamp is missing.
    #[test]
    fn the_inbox_describes_a_module_without_holding_it() {
        big_stack(|| {
            let fx = fixture_of(&lit());
            let mut r = runner(false);
            let d = r.inbox().describe(wasm(), &v()).expect("the lamp describes");
            assert_eq!((&d.module, &d.components), (&parts().0, &parts().1));
            assert_eq!(d.components.iter().map(|c| c.name()).collect::<Vec<_>>(), ["Blink", "Glow", "pe.stopped"]);
            let faulted = BTreeSet::new();
            let guard: pe_world::script::StageGuard = Arc::new(|_| false);
            let check: pe_world::script::StageCheck = Arc::new(|_, _, _| Ok(()));
            let world = StageWorld {
                steps_before: 0,
                frame: Frame(0),
                line: fx.line,
                rate_hz: 60,
                guard: &guard,
                faulted: &faulted,
                check: &check,
                acts: None,
                per_player: None,
                pins: &std::sync::Arc::default(),
                modules: None,
                members: &Default::default(),
                touches: true,
                elsewhere: None,
            };
            let out = r.run_stage(Stage::LogicPrePhysics, &fx.scripts, &mut fx.store.clone(), &world);
            assert!(!r.holds(&d.module));
            assert_eq!(out.missing, vec![asset(), [8; 32]]);
        });
    }

    /// The M1 recording's lamp (pe-logic tests/scripts/lamp-m1, M1 redo F5), built once: its system writes the engine's
    /// `Light`, which its `script!` doesn't list, so it never binds.
    fn lamp_m1() -> &'static [u8] {
        static W: OnceLock<Vec<u8>> = OnceLock::new();
        W.get_or_init(|| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/lamp-m1");
            let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
            pe_logic::build::build(&toolchain(), &dir, &pe_logic::build::engine_sdk(), &target)
                .unwrap_or_else(|e| panic!("{e}"))
        })
    }

    /// A row whose module won't bind is missing at every stage, as before, and the runner now says why: the bind's
    /// refusal, with the fix. In the recording that reason was dropped, so nothing said why the lamp never ran.
    #[test]
    fn a_script_that_won_t_bind_is_missing_and_the_runner_says_why() {
        big_stack(|| {
            let mut r = LogicRunner::new(Settings::default(), RunSettings::default()).expect("a runner");
            let module = r.insert(lamp_m1()).expect("the recorded lamp loads");
            let s = Settings::default();
            let script = Script::load(&runtime::engine(&s).unwrap(), s, lamp_m1()).unwrap();
            let m = run::read_manifest(&script).unwrap();
            let mut registry = pe_world::components::engine_registry();
            let mut ids = vec![tag_desc(&v()).id()];
            registry.register(tag_desc(&v())).unwrap();
            for c in m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)) {
                let fields = run::component_desc(c, ComponentId(0)).unwrap().fields().to_vec();
                let d = run::component_desc(c, script_component_id(&v(), &c.name, fields).unwrap()).unwrap();
                ids.push(d.id());
                registry.register(d).unwrap();
            }
            ids.sort();
            let row = ScriptRow {
                asset: [8; 32],
                module,
                version: v(),
                components: ids,
                born: Frame(0),
                activated: Frame(0),
                guest: false,
            };
            let mut store = SimStore::new(Arc::new(registry), 1);
            let faulted = BTreeSet::new();
            let guard: pe_world::script::StageGuard = Arc::new(|_| false);
            let check: pe_world::script::StageCheck = Arc::new(|_, _, _| Ok(()));
            let world = StageWorld {
                steps_before: 0,
                frame: Frame(0),
                line: LineId::origin(),
                rate_hz: 60,
                guard: &guard,
                faulted: &faulted,
                check: &check,
                acts: None,
                per_player: None,
                pins: &std::sync::Arc::default(),
                modules: None,
                members: &Default::default(),
                touches: true,
                elsewhere: None,
            };
            for stage in [Stage::LogicPrePhysics, Stage::LogicPostPhysics] {
                let out = r.run_stage(stage, std::slice::from_ref(&row), &mut store, &world);
                assert_eq!(out.missing, vec![[8; 32]], "{stage:?}");
                let why = r.why_missing(&[8; 32]).expect("a reason");
                assert!(why.contains("system blink uses pe.Light, which the script doesn't declare"), "{why}");
                assert!(why.contains("`pe_sdk::script!(components: [Blink, Light], systems: [blink]);`"), "{why}");
            }
            // Gone from the rows, it has no reason either.
            r.run_stage(Stage::LogicPrePhysics, &[], &mut store, &world);
            assert_eq!(r.why_missing(&[8; 32]), None);
        });
    }
}

// ---- C4: the author votes on the old code's state, never on its preview (@coordinator-opus) ---------

/// At n = 1 there is nothing to preview (@astra-deliberator, via @fable-reviewer): A's commit is its
/// own attestation (logic.md 6.2a), so it activates at its frame's end by the rule, on A as on a plain replica, and
/// nothing predicts, holds or jumps.
#[test]
fn at_one_member_a_commit_is_its_own_attestation_and_nothing_is_predicted() {
    let keys = keys();
    let mut a = EntryBuilder::new(&keys, 0);
    let world = floor_and_ball();
    let mine = [commit(&mut a, 5), edit(&mut a, 6, tag_ball())];
    let mut s = Source::default();
    for e in &mine {
        s.add(e.clone());
    }
    let mut plain = replica_for(world.clone(), None);
    let mut author = replica_for(world, Some(keys.key(0)));
    for f in [8, 12, 24] {
        author.advance(Frame(f), &mut s);
        plain.advance(Frame(f), &mut s);
        assert_eq!(author.predicted_from(), None, "at {f}");
        assert!((ball_x(&author) - ball_x(&plain)).abs() < 1e-9, "at {f}");
    }
    assert!(ball_x(&author) > 0.1, "the mover ran from 6 under the rule: {}", ball_x(&author));
    assert_eq!(roots(&mut author, 24), roots(&mut plain, 24));
}

/// C4's cost (@coordinator-opus: "measure the author's tick time while it predicts"): the M1 ball pit of
/// `PE_C4_BALLS` (200) balls at 60 Hz, a cut every K frames, while A's commit at 5 stays pending for `PE_C4_FRAMES`
/// (600) frames. Per cut, the advance, the vote and the finalize: on A, the live preview plus each root's re-step from
/// a state that never ran it; on a plain replica, whose live history matches every cut, so its roots are live ones.
/// Prints MEASURED lines, and asserts only that both give the same roots.
#[test]
#[ignore = "a measurement, in release: PE_C4_BALLS (200), PE_C4_FRAMES (600)"]
fn measure_the_author_s_cost_while_it_predicts() {
    let balls: usize = std::env::var("PE_C4_BALLS").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
    let to: u64 = std::env::var("PE_C4_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(600);
    let keys = keys();
    let mut a = EntryBuilder::new(&keys, 0);
    let mut world = pe_world::preset::ball_pit_with(7, BlobStore::default(), Pos::ORIGIN, balls);
    world.set_member(keys.key(0), perm::EDITOR);
    world.set_member(keys.key(1), perm::EDITOR);
    let ball = pe_world::preset::find(&world, "Ball 0").expect("a ball");
    let tag_row = Row { component: tag(), instance: 0, bytes: vec![] };
    let mine = [commit(&mut a, 5), edit(&mut a, 6, vec![Op::SetRow { id: Target::Existing(ball), row: tag_row }])];
    let (mut s, mut ps) = (Source::default(), Source::default());
    for e in &mine {
        s.add(e.clone());
        ps.add(e.clone());
    }
    let mut plain = replica_for(world.clone(), None);
    let mut author = replica_for(world, Some(keys.key(0)));
    let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e3;
    let (mut on_author, mut on_plain, mut cuts) = (0.0, 0.0, 0u32);
    println!("cut frame | author ms | plain ms");
    for f in (8..=to).step_by(K as usize) {
        let cut = cut_at(&mine, f / K, f);
        let t = std::time::Instant::now();
        plain.advance(Frame(f + 4), &mut ps);
        let want = plain.root_of_cut(&cut, &ps).expect("the plain replica's root");
        let p = ms(t);
        let t = std::time::Instant::now();
        author.advance(Frame(f + 4), &mut s);
        let mine_root = author.root_of_cut(&cut, &s);
        let x = ms(t);
        assert_eq!(mine_root, Ok(want), "the roots at {f}");
        println!("{f:9} | {x:9.3} | {p:8.3}");
        (on_author, on_plain, cuts) = (on_author + x, on_plain + p, cuts + 1);
    }
    assert_eq!(author.predicted_from(), Some(Frame(6)), "still predicting");
    let (x, p) = (on_author / f64::from(cuts), on_plain / f64::from(cuts));
    println!(
        "MEASURED C4, {balls} balls, {cuts} cuts while predicting: the author {x:.3} ms a cut, a plain replica \
         {p:.3} ms a cut ({:.2}x); a cut is {K} frames",
        x / p
    );
}

/// G2's check under A's prediction (C4 with replica.md 3.4): A pushes the ball at 20 while its preview moves it, so
/// A's first step of 20 left the ball where the preview put it. M2 F6 E: checks are judged as records settle, at
/// min(h, p), so while A predicts the push isn't judged, whatever h says. B's attestation at 36 ends the prediction,
/// A steps again under the rule, and once h passes 20 the check compares A's first step with that history, the old
/// code's below the activation, and counts a correction: A saw a state the agreed history doesn't have
/// (@world-model). A plain replica checks nothing of A's. (Under the vote, finalize's own re-step judged it while A
/// still predicted.)
#[test]
fn under_a_prediction_the_author_s_check_compares_with_the_old_code_s_history() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    let push = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 0.2, 0.0], at: None };
    let mine =
        [commit(&mut a, 5), edit(&mut a, 6, tag_ball()), a.next(Class::Input, Frame(20), Bytes::from(push.encode()))];
    let attest = edit(&mut b, 36, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]);
    let (mut s, mut ps) = (Source::default(), Source::default());
    for e in mine.iter().chain([&attest]) {
        s.add(e.clone());
        ps.add(e.clone());
    }
    let mut plain = replica_for(world.clone(), None);
    let mut author = replica_for(world, Some(keys.key(0)));
    for f in [8, 16, 24, 32] {
        (s.horizon, ps.horizon) = (Some(Frame(f)), Some(Frame(f)));
        author.advance(Frame(f + 4), &mut s);
        plain.advance(Frame(f + 4), &mut ps);
    }
    assert_eq!(author.predicted_from(), Some(Frame(6)), "still predicting");
    assert_eq!(author.interaction_checks().judged, 0, "nothing judged under the preview, h at 32");
    for f in [40, 48] {
        (s.horizon, ps.horizon) = (Some(Frame(f)), Some(Frame(f)));
        author.advance(Frame(f + 4), &mut s);
        plain.advance(Frame(f + 4), &mut ps);
        author.advance(Frame(f + 4), &mut s);
        plain.advance(Frame(f + 4), &mut ps);
    }
    assert_eq!(author.predicted_from(), None, "the attestation ended the prediction");
    let checks = author.interaction_checks();
    assert_eq!((checks.judged, checks.corrected), (1, 1), "the push at 20, judged against the old code: {checks:?}");
    assert_eq!(checks.recent.iter().map(|c| c.frame).collect::<Vec<_>>(), [Frame(20)]);
    assert_eq!(plain.interaction_checks().judged, 0, "not the plain replica's interaction");
}

/// E3 holds in a world with scripts too: a re-step takes no root at a cut, and leaves it to be taken from the keyframe
/// there. What its scripts read of the bodies is written without one
/// (`a_script_reads_the_same_of_every_body_whether_its_machine_roots_the_cut_or_not`).
#[test]
fn a_scripted_world_s_re_steps_take_no_roots() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    let mut s = Source::default();
    s.add(commit(&mut a, 5));
    s.add(edit(&mut a, 6, tag_ball()));
    s.add(edit(&mut b, 12, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]));
    let probe = pe_replica::costs::probe();
    let mut r = replica_for(world, None).with_cost_probe(probe.clone());
    r.advance(Frame(40), &mut s);
    assert!(r.world().world().modules().contains_key(&asset()), "a scripted world");
    let input = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 0.2, 0.0], at: None };
    s.add(b.next(Class::Input, Frame(30), Bytes::from(input.encode())));
    let adv = r.advance(Frame(41), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 30), "a rollback over the cut at 32: {adv:?}");
    let c = probe.lock().unwrap().clone();
    assert_eq!(c.roots_replayed, 0, "the re-step took a root at 32 or 40: {c:?}");
    for f in [32, 40] {
        assert_eq!(r.live_root(Frame(f)), None, "none taken at {f}");
        assert!(r.grid_root(Frame(f)).is_some(), "the root at {f} can still be had");
    }
    assert_eq!(r.faults(), 0);
}

/// E3 with a world that becomes scripted inside a replay (@design-reviewer's M1 on 096fc0f2). B's push at 20, A's code
/// commit at 25, B's attest at 27 (the module is in from 28) and A's tag on the ball at 29 all arrive late, at 40. So the replay re-steps the
/// cut frame 24 while the world is still unscripted, and leaves its root (and its `BodyState` rows) to the cut's vote;
/// the commit then makes the world scripted, and the script, once active, moves the ball by its `BodyState` vertical
/// speed every frame. It reads the rows of the cut at 24, as a replica given every entry on time does: the same roots.
#[test]
fn a_script_activated_after_a_cut_a_replay_left_to_its_vote_reads_that_cut_s_rows() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    let input = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 0.5, 0.0], at: None };
    let late = [
        b.next(Class::Input, Frame(20), Bytes::from(input.encode())),
        commit(&mut a, 25),
        edit(&mut b, 27, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]),
        edit(&mut a, 29, tag_ball()),
    ];
    let reader = || Box::new(Mover { holds: MODULE, reads_state: true }) as Box<dyn ScriptRunner>;
    let mut on_time = Source::default();
    late.iter().for_each(|e| on_time.add(e.clone()));
    let mut plain = replica_keeping(world.clone(), None, false).with_runner(reader());
    plain.advance(Frame(56), &mut on_time);
    let active = plain.world().world().modules()[&asset()].activate_at;
    assert!((Frame(25)..Frame(32)).contains(&active), "the script runs before the cut at 32: {active:?}");
    let mut s = Source::default();
    let mut r = replica_for(world, None).with_runner(reader());
    r.advance(Frame(40), &mut s);
    late.iter().for_each(|e| s.add(e.clone()));
    let adv = r.advance(Frame(56), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 20), "a replay over the cut at 24: {adv:?}");
    assert_eq!(r.live_root(Frame(24)), None, "the replay left the root at 24 to its vote");
    assert_eq!(roots(&mut r, 56), roots(&mut plain, 56));
    assert!((ball_x(&r) - ball_x(&plain)).abs() < 1e-12);
    assert_eq!((r.faults(), plain.faults()), (0, 0));
}

/// A script that reads all it may of every body: its marker moves by each `BodyState` row's speeds, sleep timer and awake
/// flag, and by how many rows there are.
struct Census;

impl ScriptRunner for Census {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"the census, version 1")
    }

    fn holds(&self, module: &Hash) -> bool {
        *module == MODULE
    }

    fn module(&self, module: &Hash) -> Option<Bytes> {
        self.holds(module).then(|| Bytes::from_static(b"census"))
    }

    fn run_stage(
        &mut self,
        stage: Stage,
        _scripts: &[ScriptRow],
        store: &mut SimStore,
        _w: &StageWorld<'_>,
    ) -> StageOutcome {
        let mut out = StageOutcome::default();
        if stage == Stage::LogicPostPhysics {
            return out;
        }
        let of = |b: &BodyState| {
            let speeds: f32 = b.linear.iter().chain(&b.angular).sum();
            1.0 + 0.1 * f64::from(speeds) + 0.01 * f64::from(b.sleep_time) + 0.001 * f64::from(b.awake)
        };
        let read: f64 = store.iter::<BodyState>().map(|(_, b)| of(b)).sum();
        let mut t = *store.get::<Transform>(oid(MARKER)).expect("the marker");
        t.pos[0] += 0.001 * read;
        store.insert(oid(MARKER), t).expect("a transform");
        out.report.written.push((ComponentId::TRANSFORM, oid(MARKER)));
        out
    }

    fn fork_runner(&self) -> Option<Box<dyn ScriptRunner>> {
        Some(Box::new(Census))
    }
}

/// What a script may read of the bodies: every `BodyState` row's object and bytes but its digest. And the digests.
type Motion = Vec<(ObjectId, Vec<u8>)>;

fn motion(r: &ReplicaImpl<PeWorld>) -> (Motion, Vec<[u8; 32]>) {
    let rows: Vec<(ObjectId, BodyState)> =
        r.world().world().store().iter::<BodyState>().map(|(id, b)| (id, *b)).collect();
    let bytes = |b: &BodyState| bytemuck::bytes_of(&BodyState { digest: [0; 32], ..*b }).to_vec();
    (rows.iter().map(|(id, b)| (*id, bytes(b))).collect(), rows.iter().map(|(_, b)| b.digest).collect())
}

/// A script reads the same of every body on a machine that roots every cut and on one that roots only its signature
/// frames, at every frame, also after a late entry rolled the second back over cuts: a box falls, is thrown up again by
/// that entry, comes to rest and sleeps, another is made and the first is deleted, so rows come and go. The signed
/// roots are the same. Red with the cuts between written only with their root: the script reads the last signature
/// frame's rows. Red with a row's awake flag, or a new body's row, left to the root. The same where signature frames'
/// roots are taken off the step: a script reads a speed fresh at the signature frame at 48 too, on time and in a re-step.
/// Red with nothing written there.
#[test]
fn a_script_reads_the_same_of_every_body_whether_its_machine_roots_the_cut_or_not() {
    const END: u64 = 240;
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let mut world = floor_and_ball();
    world.create(oid(MARKER), None, MemberKey([1; 32]), GENESIS).expect("the marker");
    world.insert(oid(MARKER), Transform::at(pos(0.0, 3.0, 0.0))).expect("its place");
    applied(&world.apply_edit(Frame(0), &commit(&mut EntryBuilder::new(&keys, 0), 0)).0);
    assert_eq!(world.end_frame(Frame(0)).activated.len(), 1, "the one member is its quorum");
    // Light enough for a push within its budget to throw it up, and a box, so that it lies still after.
    let body = RigidBody {
        kind: body_kind::DYNAMIC,
        friction: 0.6,
        gravity_scale: 1.0,
        may_sleep: 1,
        ..RigidBody::STATIC_DEFAULT
    };
    let shape =
        Collider { kind: shape_kind::BOX, density: 100.0, own_density: 1, size: [0.1; 3], ..Collider::default() };
    world.insert(oid(BALL), shape).expect("a box");
    let at = Transform::at(pos(1.0, 0.6, 0.0));
    let rows = vec![
        Row { component: Transform::ID, instance: 0, bytes: bytemuck::bytes_of(&at).to_vec() },
        Row { component: RigidBody::ID, instance: 0, bytes: bytemuck::bytes_of(&body).to_vec() },
        Row { component: Collider::ID, instance: 0, bytes: bytemuck::bytes_of(&shape).to_vec() },
    ];
    let made = edit(&mut b, 20, vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }]);
    let push = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 1.5, 0.0], at: None };
    let push = b.next(Class::Input, Frame(45), Bytes::from(push.encode()));
    let deleted = edit(&mut b, 210, vec![Op::Delete { id: Target::Existing(oid(BALL)) }]);
    // Per frame: what the script may read, the digests, and where the marker is.
    type Seen = Vec<(Motion, Vec<[u8; 32]>, u64)>;
    let run = |skip: bool, late: u64, off_step: bool| -> (ReplicaImpl<PeWorld>, Seen, BTreeMap<Frame, Hash>) {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = u64::MAX;
        config.cut_every = K;
        config.sig_every = 120;
        (config.skip_unsigned_roots, config.skip_replay_roots) = (skip, skip);
        if off_step {
            (config.sig_every, config.on_loop_cap) = (48, 32);
        }
        let r = ReplicaImpl::new(PeWorld::new(world.clone(), DomainId(0)), config)
            .expect("a replica")
            .with_runner(Box::new(Census));
        let mut r = if off_step { r.with_sig_check(true).with_sig_thread_inline() } else { r };
        let mut signed = BTreeMap::new();
        let mut s = Source::default();
        let mut seen = Vec::new();
        for e in [&made, &deleted] {
            s.add(e.clone());
        }
        for f in 1..=END {
            if f == late {
                s.add(push.clone());
            }
            let adv = r.advance(Frame(f), &mut s);
            assert_eq!(adv.rolled_back_to.is_some(), f == late && late > 45, "{f}: {adv:?}");
            signed.extend(r.sig_points_due(None, 64, &s).into_iter().map(|q| (q.frame, q.root)));
            let (rows, digests) = motion(&r);
            let x = r.world().world().store().get::<Transform>(oid(MARKER)).expect("the marker").pos[0];
            seen.push((rows, digests, x.to_bits()));
        }
        assert_eq!(r.faults(), 0);
        (r, seen, signed)
    };
    let (every, want, _) = run(false, 45, false);
    let (only, got, _) = run(true, 45, false);
    // Late by 15 frames, so the re-step goes over the cuts at 48 and 56.
    let (rolled, back, _) = run(true, 60, false);
    let (_, off, off_signed) = run(true, 45, true);
    let (_, off_back, off_back_signed) = run(true, 60, true);
    let runs = [
        ("on time", &got, 1),
        ("rolled back", &back, 60),
        ("off the step", &off, 1),
        ("off the step, rolled back", &off_back, 60),
    ];
    for (name, seen, from) in runs {
        for f in from..=END {
            let (a, b) = (&seen[f as usize - 1], &want[f as usize - 1]);
            assert_eq!(a.0, b.0, "{name}: what a script may read at {f}");
            assert_eq!(a.2, b.2, "{name}: the script's own result at {f}");
        }
    }
    // The scene has what it says: a body at rest, a row that came and one that went, and digests that weren't kept up.
    let first = |f: usize| want[f - 1].0.iter().find(|(id, _)| *id == oid(BALL));
    let row = |f: usize| first(f).map(|(_, b)| bytemuck::pod_read_unaligned::<BodyState>(b));
    let asleep = |f: usize| row(f).is_some_and(|b| b.awake == 0);
    assert!(asleep(205) && !asleep(60), "it sleeps before it is deleted: {:?}, {:?}", row(60), row(205));
    let rises = |f: usize| row(f).is_some_and(|b| b.linear[1] > 0.5);
    assert!(rises(48) && !rises(44), "the push throws it up over the cut at 48: {:?}, {:?}", row(44), row(48));
    assert!(want[23].0.len() > want[19].0.len() && want[219].0.len() < want[205].0.len(), "rows come and go");
    assert_ne!(got[63].1, want[63].1, "the cut at 64 has fresh digests on both: the row tests nothing");
    let cuts = || (K..=END).step_by(K as usize);
    for (name, r) in [("on time", &only), ("rolled back", &rolled)] {
        let rooted: Vec<u64> = cuts().filter(|&f| r.live_root(Frame(f)).is_some()).collect();
        assert_eq!(rooted, [120, 240], "{name}: only the signature frames are rooted");
        for f in rooted {
            assert_eq!(r.live_root(Frame(f)), every.live_root(Frame(f)), "{name}: the root at {f}");
        }
    }
    assert!(cuts().all(|f| every.live_root(Frame(f)).is_some()), "the other machine roots every cut");
    for signed in [off_signed, off_back_signed] {
        assert_eq!(signed.keys().map(|f| f.0).collect::<Vec<_>>(), [48, 96, 144, 192], "signed off the step");
        assert!(signed.iter().all(|(f, root)| every.live_root(*f) == Some(*root)), "with the step's roots");
    }
}

/// A player who joins gets the world as it was at a cut, also when the donor keeps a newer state from between two: its
/// scripts then read of every body what everyone else's do, at every frame. A ball falls, so its speed is another at every
/// frame. Red with the newest state served whatever its frame: taking its root writes that frame's speeds into the rows,
/// and the joiner's script goes another way until the next cut.
#[test]
fn a_joiner_s_script_reads_the_speeds_everyone_else_s_does() {
    let keys = keys();
    let mut world = floor_and_ball();
    world.create(oid(MARKER), None, MemberKey([1; 32]), GENESIS).expect("the marker");
    world.insert(oid(MARKER), Transform::at(pos(0.0, 3.0, 0.0))).expect("its place");
    applied(&world.apply_edit(Frame(0), &commit(&mut EntryBuilder::new(&keys, 0), 0)).0);
    assert_eq!(world.end_frame(Frame(0)).activated.len(), 1, "the one member is its quorum");
    let replica = |world: World| {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = u64::MAX;
        config.cut_every = K;
        config.skip_unsigned_roots = true;
        ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica").with_runner(Box::new(Census))
    };
    let mut b = EntryBuilder::new(&keys, 0);
    let push = pe_world::Input::Push { object: oid(BALL), impulse: [0.4, 0.0, 0.0], at: None };
    let push = b.next(Class::Input, Frame(5), Bytes::from(push.encode()));
    let source = || {
        let mut s = Source::default();
        s.add(push.clone());
        s
    };
    let (mut donor, mut ds) = (replica(world.clone()), source());
    donor.advance(Frame(23), &mut ds);
    assert!(donor.ring_frames().contains(&Frame(20)), "a kept state between the cuts: {:?}", donor.ring_frames());
    let (frame, root, heads) = donor.hold_at(Frame(23), &ds).expect("the donor's state");
    let records = {
        let tree = donor.tree(&root).expect("held");
        tree.export(&pe_seams::all_keys(&*tree).expect("whole"))
    };
    let import = pe_seams::CutImport {
        blobs: vec![],
        cut: pe_seams::Cut { at: pe_seams::CutRef { line: pe_seams::LineId::origin(), height: 0, frame }, heads },
        target_root: root,
        records,
        absent: Vec::new(),
        physics: donor.physics_image(&root),
    };
    let (mut joiner, mut js) = (replica(World::new(0, donor.world().world().blobs().clone())), source());
    // Its agreement held the push before it joined: no change to report below its base.
    js.take_changed_from();
    assert_eq!(joiner.import_signed(frame, root, import, &js), Ok(root), "the image at {frame:?}");
    let marker = |r: &ReplicaImpl<PeWorld>| {
        r.world().world().store().get::<Transform>(oid(MARKER)).expect("the marker").pos[0].to_bits()
    };
    // 23 lies between two cuts, where the donor's rows are those of 16.
    for f in 23..=48 {
        donor.advance(Frame(f), &mut ds);
        joiner.advance(Frame(f), &mut js);
        assert_eq!(motion(&joiner).0, motion(&donor).0, "what a script may read at {f}, the image from {frame:?}");
        assert_eq!(marker(&joiner), marker(&donor), "the script's own result at {f}, the image from {frame:?}");
    }
    assert_eq!(frame, Frame(16), "the newest cut's state");
    assert_eq!((donor.faults(), joiner.faults()), (0, 0));
}

/// `ReplicaConfig::skip_unsigned_roots`, as a session has it, with a script added part-way (@coordinator-opus): the
/// line roots its signature frames alone, before the script and after, and writes the rows of the last cut it passed
/// before the script first reads them, as a line that rooted every cut has them. All on time, so no
/// re-step is involved. The script moves the ball by its `BodyState` vertical speed. Before there is a script the rows are
/// written at the first cut alone; its first stage brings them up to the last one. Red with them left as they were.
#[test]
fn a_script_added_to_a_line_rooting_only_signature_frames_reads_the_last_cut_s_rows() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    let input = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 0.5, 0.0], at: None };
    let mut s = Source::default();
    s.add(b.next(Class::Input, Frame(20), Bytes::from(input.encode())));
    s.add(commit(&mut a, 25));
    s.add(edit(&mut b, 27, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]));
    s.add(edit(&mut a, 29, tag_ball()));
    let run = |skip: bool, s: &mut Source| {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = u64::MAX;
        config.cut_every = K;
        config.skip_unsigned_roots = skip;
        config.sig_every = 56;
        let mut r = ReplicaImpl::new(PeWorld::new(world.clone(), DomainId(0)), config)
            .expect("a replica")
            .with_runner(Box::new(Mover { holds: MODULE, reads_state: true }));
        r.advance(Frame(56), s);
        r
    };
    let (every, only) = (run(false, &mut s), run(true, &mut s));
    let active = every.world().world().modules()[&asset()].activate_at;
    assert!((Frame(25)..Frame(32)).contains(&active), "the script runs between the cuts at 24 and 32: {active:?}");
    let rooted = |r: &ReplicaImpl<PeWorld>| -> Vec<u64> {
        (K..=56).step_by(K as usize).filter(|&f| r.live_root(Frame(f)).is_some()).collect()
    };
    assert_eq!(rooted(&every), [8, 16, 24, 32, 40, 48, 56]);
    assert_eq!(rooted(&only), [56], "the signature frame's alone");
    for f in rooted(&only) {
        assert_eq!(only.live_root(Frame(f)), every.live_root(Frame(f)), "the root at {f}");
    }
    assert!((ball_x(&only) - ball_x(&every)).abs() < 1e-12 && ball_x(&every) > 0.2, "moved by the script alike");
    assert_eq!((every.faults(), only.faults()), (0, 0));
}

/// When the world of [`the_rows_scripts_read_cost_what_moves_however_many_bodies_rest`] gets its script, which does nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Script {
    FromTheStart,
    Never,
    /// Within the frames that the late push takes the line back over.
    Late,
}

/// `n` boxes at rest on [`floor_and_ball`]'s floor, ids from 1000, clear of the ball; what each of them is.
fn resting_boxes(world: &mut World, n: usize) -> (RigidBody, Collider) {
    let body = RigidBody {
        kind: body_kind::DYNAMIC,
        friction: 0.6,
        gravity_scale: 1.0,
        may_sleep: 1,
        ..RigidBody::STATIC_DEFAULT
    };
    let cube =
        Collider { kind: shape_kind::BOX, density: 500.0, own_density: 1, size: [0.1; 3], ..Collider::default() };
    let places = (0..19 * 19).map(|i| (f64::from(i % 19) - 9.0, f64::from(i / 19) - 9.0));
    for (i, (x, z)) in places.filter(|(x, z)| x.abs() + z.abs() > 3.0).take(n).enumerate() {
        let id = oid(1000 + i as u128);
        world.create(id, None, MemberKey([1; 32]), GENESIS).expect("a box");
        world.insert(id, Transform::at(pos(x, 0.1, z))).expect("its place");
        world.insert(id, body).expect("its body");
        world.insert(id, cube).expect("its shape");
    }
    (body, cube)
}

/// (Isolation Invariance) What scripts read of the bodies costs what moves: beside 40 and beside 300 boxes at rest, the
/// cuts look at the same bodies for one ball that is pushed on, also where a late push takes the line back over cuts, a
/// box is made and one is deleted. With everything at rest they look at none. That every row is right is checked at each
/// write ([`ReplicaConfig::check_kept_view`], on here).
///
/// With no script the re-step looks at none at all, and the first steps only every signature interval. A first script, added
/// between the frames the push takes the line back over, finds what moved since the last of those, in the first step and in
/// the re-step, and never goes over the whole world. Red with every body looked at, with the rows written in every re-step,
/// and with nothing noted of what they are from.
#[test]
fn the_rows_scripts_read_cost_what_moves_however_many_bodies_rest() {
    const FROM: u64 = 240;
    const END: u64 = 480;
    let keys = TestKeys::new(5, 3);
    let looked = |resting: usize, script: Script| -> [u64; 3] {
        let mut world = floor_and_ball();
        let (mut a, mut attests) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
        if script == Script::FromTheStart {
            world.set_member(keys.key(0), perm::EDITOR);
            applied(&world.apply_edit(Frame(0), &commit(&mut a, 0)).0);
            assert_eq!(world.end_frame(Frame(0)).activated.len(), 1, "its one member is the quorum");
        }
        for k in 0..3 {
            world.set_member(keys.key(k), perm::EDITOR);
        }
        let (body, cube) = resting_boxes(&mut world, resting);
        // Its own author, whose chain the late push leaves no hole in.
        let mut b = EntryBuilder::new(&keys, 2);
        let mut s = Source::default();
        let mut late = None;
        for at in (FROM..END - 60).step_by(20) {
            if at == FROM + 40 {
                let rows = vec![
                    Row {
                        component: Transform::ID,
                        instance: 0,
                        bytes: bytemuck::bytes_of(&Transform::at(pos(1.0, 0.3, 0.0))).to_vec(),
                    },
                    Row { component: RigidBody::ID, instance: 0, bytes: bytemuck::bytes_of(&body).to_vec() },
                    Row { component: Collider::ID, instance: 0, bytes: bytemuck::bytes_of(&cube).to_vec() },
                ];
                s.add(edit(&mut b, at, vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }]));
                s.add(edit(&mut b, at + 2, vec![Op::Delete { id: Target::Existing(oid(1000)) }]));
            }
            let push = pe_world::Input::Push { object: oid(BALL), impulse: [0.3, 0.5, 0.0], at: None };
            let push = b.next(Class::Input, Frame(at + 5), Bytes::from(push.encode()));
            if at + 20 >= END - 60 { late = Some(push) } else { s.add(push) }
        }
        let late = late.expect("the last push");
        let back = late.entry.stamp.0 + 20;
        if script == Script::Late {
            // It activates at 411, between the push at 405 and its coming in at 425.
            s.add(commit(&mut a, back - 15));
            let attest = Op::AttestBuild { script: asset(), version: v1(), module: MODULE };
            s.add(edit(&mut attests, back - 14, vec![attest]));
        }
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        (config.cut_every, config.on_loop_cap, config.sig_every) = (K, u64::MAX, 6 * K);
        (config.skip_unsigned_roots, config.skip_replay_roots, config.check_kept_view) = (true, true, true);
        let mut r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config)
            .expect("a replica")
            .with_runner(Box::new(Mover { holds: MODULE, reads_state: true }))
            .with_sig_thread_inline();
        let (mut before, mut idle, mut again) = (0, 0, 0);
        for f in 1..=END {
            if f == back {
                s.add(late.clone());
            }
            let until_now = r.motion_counts().0;
            let adv = r.advance(Frame(f), &mut s);
            let now = r.motion_counts().0;
            assert_eq!(adv.rolled_back_to.is_some(), f == back, "{f}: {adv:?}");
            if f == FROM {
                assert_eq!(r.physics().awake_body_count(), 0, "all at rest at first");
                (before, idle) = (now, now - until_now);
            }
            if f == back {
                again = now - until_now;
            }
        }
        let scripts = r.world().world().modules().len();
        assert_eq!((r.faults(), scripts), (0, usize::from(script != Script::Never)), "{script:?}");
        assert_eq!(r.motion_counts().1, 0, "{script:?}: a whole cut's rows were caught up");
        [r.motion_counts().0 - before, idle, again]
    };
    let mut in_all = Vec::new();
    for script in [Script::FromTheStart, Script::Late, Script::Never] {
        let (few, many) = (looked(40, script), looked(300, script));
        println!("{script:?}: {few:?} beside 40 boxes, {many:?} beside 300");
        assert_eq!(few, many, "{script:?}: one ball, one box made and one deleted, beside 40 boxes and beside 300");
        assert_eq!(many[1], 0, "{script:?}: a cut at rest looks at no body");
        assert_eq!(many[2] == 0, script == Script::Never, "{script:?}: in the re-step {many:?}");
        assert!((1..200).contains(&many[0]), "{script:?}: {many:?}");
        in_all.push(many[0]);
    }
    assert!(in_all[2] < in_all[0], "fewer without scripts: {in_all:?}");
}

/// (@engine-architect) In a world without scripts the rows stay within two signature intervals of the present however often
/// another player's late action takes the line back, here over every signature frame: every ten frames one more box is
/// pushed, five frames late. So what is looked at in an interval stays that of the few boxes pushed lately. Red with
/// nothing written in a re-step whatever the rows' age: each roll-back takes the last write away, the rows stay those of the
/// first interval, and every write looks at every box pushed so far.
#[test]
fn roll_back_after_roll_back_leaves_the_rows_no_further_behind() {
    const FROM: u64 = 240;
    const EVERY: u64 = 5 * K;
    const SPANS: u64 = 10;
    let keys = TestKeys::new(5, 3);
    let mut world = floor_and_ball();
    world.set_member(keys.key(2), perm::EDITOR);
    resting_boxes(&mut world, 60);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    (config.cut_every, config.on_loop_cap, config.sig_every) = (K, u64::MAX, EVERY);
    (config.skip_unsigned_roots, config.skip_replay_roots, config.check_kept_view) = (true, true, true);
    let mut r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica").with_sig_thread_inline();
    let (mut b, mut s) = (EntryBuilder::new(&keys, 2), Source::default());
    r.advance(Frame(FROM), &mut s);
    assert_eq!(r.physics().awake_body_count(), 0, "all at rest at first");
    let (mut looked, mut pushed) = (Vec::new(), 0);
    for span in 0..SPANS {
        let before = r.motion_counts().0;
        for f in FROM + span * EVERY + 1..=FROM + (span + 1) * EVERY {
            // Stamped two frames before a signature frame, once in each span, and come three after it.
            let late = f % 10 == 3;
            if late {
                let push = pe_world::Input::Push { object: oid(1000 + pushed), impulse: [0.3, 0.5, 0.0], at: None };
                s.add(b.next(Class::Input, Frame(f - 5), Bytes::from(push.encode())));
                pushed += 1;
            }
            let adv = r.advance(Frame(f), &mut s);
            assert_eq!(adv.rolled_back_to.is_some(), late, "{f}: {adv:?}");
            let at = r.rows_noted_at().expect("noted").0;
            assert!(f - at <= 2 * EVERY, "at {f} the rows are those of {at}");
        }
        looked.push(r.motion_counts().0 - before);
    }
    println!("looked at in each span: {looked:?}, with {pushed} boxes pushed");
    assert_eq!((r.faults(), r.motion_counts().1), (0, 0));
    assert!(r.physics().awake_body_count() > 0, "the pushes move the boxes");
    let (first, last) = (looked[1..4].iter().max(), looked[7..].iter().max());
    assert!(last <= first.map(|n| 2 * n).as_ref(), "it grows with what was pushed: {looked:?}");
}

/// (`ReplicaConfig::skip_unsigned_roots`) A re-run's copy that takes no root at a cut nobody reads one of still writes
/// what a script may read there, also before its world has a script: the push at 20 comes below the floor, so a copy
/// steps from the start over the commit at 25, and the script first runs between the cuts at 24 and 32. The swapped-in
/// line is that of a replica which had the push in time and roots every cut. Red with nothing written before the script
/// runs: it reads the rows of the copy's base and moves the ball elsewhere.
#[test]
fn a_script_added_within_a_re_run_reads_the_last_cut_s_rows() {
    // Its own author, whose chain the late push leaves no hole in.
    let keys = TestKeys::new(5, 3);
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    let mut c = EntryBuilder::new(&keys, 2);
    world.set_member(keys.key(2), perm::EDITOR);
    let input = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 0.5, 0.0], at: None };
    let push = c.next(Class::Input, Frame(20), Bytes::from(input.encode()));
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    s.add(commit(&mut a, 25));
    s.add(edit(&mut b, 27, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]));
    s.add(edit(&mut a, 29, tag_ball()));
    let reader = || Mover { holds: MODULE, reads_state: true };
    let build = |skip: bool| {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = u64::MAX;
        config.cut_every = K;
        (config.skip_unsigned_roots, config.sig_every) = (skip, 240);
        let have = Arc::new(std::sync::atomic::AtomicBool::new(true));
        ReplicaImpl::new(PeWorld::new(world.clone(), DomainId(0)), config)
            .expect("a replica")
            .with_runner(Box::new(Forking { inner: reader(), fork: Some(have) }))
    };
    let mut r = build(true).with_reruns().with_swaps(15);
    r.set_on_loop_cap(0);
    for f in (K..=64).step_by(K as usize) {
        r.advance(Frame(f), &mut s);
    }
    assert_eq!(r.floor_frame(), Frame(64));
    r.set_on_loop_cap(u64::MAX);
    s.add(push);
    let mut present = 64;
    while r.reruns().swaps == 0 && present < 400 {
        present += 2;
        r.advance(Frame(present), &mut s);
    }
    let counts = r.reruns();
    assert_eq!((counts.started, counts.failed, counts.swaps), (1, 0, 1), "{counts:?}");
    let base = r.last_rerun().map(|j| j.base);
    assert!(base.is_some_and(|b| b < Frame(20)), "the copy starts below the push: {base:?}");
    // The swap's tick leaves the line at the swap's frame: the ones after it bring it back to the present.
    while r.world().world().frame() < Frame(present) {
        r.advance(Frame(present), &mut s);
    }
    let mut on_time = build(false);
    let mut all = Source { entries: s.entries.clone(), ..Source::default() };
    on_time.advance(Frame(present), &mut all);
    let active = on_time.world().world().modules()[&asset()].activate_at;
    assert!((Frame(25)..Frame(32)).contains(&active), "the script runs between the cuts at 24 and 32: {active:?}");
    assert_eq!(ball_x(&r).to_bits(), ball_x(&on_time).to_bits(), "{} vs {}", ball_x(&r), ball_x(&on_time));
    assert!(ball_x(&r) > 0.2, "moved by the script: {}", ball_x(&r));
    assert_eq!((r.faults(), on_time.faults()), (0, 0));
}

/// After a re-run's swap, a late entry below it brings the live line onto a state that the copy kept at 60, between the cuts at
/// 56 and 64. The script goes on reading the speeds of the last cut from there, as on a machine that had every entry in
/// time. Red with the rows left as the state's root wrote them: the script reads those of frame 60 up to the next cut. In
/// the game a copy's states lie between two cuts at 72 Hz.
#[test]
fn a_script_reads_the_last_cut_s_speeds_after_the_line_goes_back_onto_a_copy_s_state() {
    let keys = TestKeys::new(5, 3);
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut c = EntryBuilder::new(&keys, 2);
    let mut world = floor_and_ball();
    applied(&world.apply_edit(Frame(0), &commit(&mut a, 0)).0);
    assert_eq!(world.end_frame(Frame(0)).activated.len(), 1, "its one member is the quorum");
    [1, 2].into_iter().for_each(|m| world.set_member(keys.key(m), perm::EDITOR));
    let push = |b: &mut EntryBuilder, f: u64| {
        let input = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 0.5, 0.0], at: None };
        b.next(Class::Input, Frame(f), Bytes::from(input.encode()))
    };
    let (first, second) = (push(&mut b, 20), push(&mut c, 70));
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    s.add(edit(&mut a, 3, tag_ball()));
    let build = || {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        (config.on_loop_cap, config.cut_every, config.sig_every) = (u64::MAX, K, 240);
        config.skip_unsigned_roots = true;
        let have = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let runner = Forking { inner: Mover { holds: MODULE, reads_state: true }, fork: Some(have) };
        ReplicaImpl::new(PeWorld::new(world.clone(), DomainId(0)), config)
            .expect("a replica")
            .with_runner(Box::new(runner))
    };
    let mut r = build().with_reruns().with_swaps(15);
    r.set_on_loop_cap(0);
    for f in (K..=48).step_by(K as usize) {
        r.advance(Frame(f), &mut s);
    }
    assert_eq!(r.floor_frame(), Frame(48));
    r.set_on_loop_cap(u64::MAX);
    r.advance(Frame(90), &mut s);
    s.add(first);
    let mut present = 90;
    while r.reruns().swaps == 0 && present < 400 {
        present += 2;
        r.advance(Frame(present), &mut s);
    }
    assert!(r.rerun_floor().is_some_and(|t| t > Frame(70)), "the swap lies above the second: {:?}", r.rerun_floor());
    r.fix_swap_cost(Duration::from_secs(1));
    s.add(second);
    present += 2;
    r.advance(Frame(present), &mut s);
    assert_eq!((r.reruns().lowered, r.rerun_floor()), (1, Some(Frame(60))), "{:?}", r.reruns());
    let (mut on_time, mut all) = (build(), Source { entries: s.entries.clone(), ..Source::default() });
    for f in present..present + 2 * K {
        r.advance(Frame(f), &mut s);
        on_time.advance(Frame(f), &mut all);
        assert_eq!(ball_x(&r).to_bits(), ball_x(&on_time).to_bits(), "at {f}: {} vs {}", ball_x(&r), ball_x(&on_time));
        assert_eq!(motion(&r).0, motion(&on_time).0, "what a script may read at {f}");
    }
    assert_eq!((r.faults(), on_time.faults()), (0, 0));
}

/// (Isolation Invariance; @design-reviewer) An object that had no body when a re-run's copy began gets one, which has its row at
/// the cuts at 48 and 56, and loses it again at 58. The copy keeps a state at 60, and with it takes the marks of what was
/// written, before the cut at 64. The row is gone after that cut all the same, in the copy and in the line it is swapped in
/// as. Red with what changed found from the states and the marks alone: both hold nothing of such a body. The world has a
/// script, for which the rows are written at every cut.
#[test]
fn a_body_that_came_and_went_in_a_re_run_leaves_no_row() {
    let thing = oid(500);
    let mut world = floor_and_ball();
    world.create(thing, None, MemberKey([1; 32]), GENESIS).expect("an object");
    world.insert(thing, Transform::at(pos(4.0, 3.0, 4.0))).expect("its place");
    let keys = keys();
    let (mut a, mut late) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    applied(&world.apply_edit(Frame(0), &commit(&mut a, 0)).0);
    assert_eq!(world.end_frame(Frame(0)).activated.len(), 1, "its one member is the quorum");
    world.set_member(keys.key(1), perm::EDITOR);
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
    let on = Target::Existing(thing);
    let set = |component: ComponentId, bytes: &[u8]| Op::SetRow {
        id: on,
        row: Row { component, instance: 0, bytes: bytes.to_vec() },
    };
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    let made = edit(
        &mut a,
        45,
        vec![set(Collider::ID, bytemuck::bytes_of(&ball)), set(RigidBody::ID, bytemuck::bytes_of(&body))],
    );
    let e = &made.entry;
    let tag = |op: u32| pe_world::edit::row_tag(e.line, e.author, e.chain, e.seq, op);
    let gone = |component: ComponentId, op: u32| Op::RemoveRow { id: on, component, instance: 0, tag: tag(op) };
    let removed = vec![gone(RigidBody::ID, 1), gone(Collider::ID, 0)];
    s.add(made);
    s.add(edit(&mut a, 58, removed));
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    (config.cut_every, config.sig_every, config.on_loop_cap) = (K, 4_000, u64::MAX);
    config.skip_unsigned_roots = true;
    let have = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let runner = Forking { inner: Mover { holds: MODULE, reads_state: true }, fork: Some(have) };
    let live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    let mut live = live.with_runner(Box::new(runner)).with_reruns().with_swaps(15);
    let has_row = |r: &ReplicaImpl<PeWorld>| r.world().world().store().get::<BodyState>(thing).is_some();
    live.set_on_loop_cap(0);
    let mut seen = Vec::new();
    for f in 1..=128 {
        live.advance(Frame(f), &mut s);
        if has_row(&live) {
            seen.push(f);
        }
    }
    assert_eq!((seen.first(), seen.last()), (Some(&48), Some(&63)), "its row, from one cut to another");
    live.set_on_loop_cap(u64::MAX);
    let input = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 0.5, 0.0], at: None };
    s.add(late.next(Class::Input, Frame(20), Bytes::from(input.encode())));
    let mut present = 128;
    while live.reruns().swaps == 0 && present < 600 {
        present += 1;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.started, counts.failed, counts.swaps), (1, 0, 1), "{counts:?}");
    let base = live.last_rerun().map(|j| j.base);
    assert!(base.is_some_and(|b| b < Frame(45)), "the copy starts before the body: {base:?}");
    assert!(!live.physics().has_body(thing) && !has_row(&live), "no body, and no row");
    for _ in 0..2 * K {
        present += 1;
        live.advance(Frame(present), &mut s);
        assert!(!has_row(&live), "nor at {present}");
    }
    assert_eq!(live.faults(), 0);
}

/// (Isolation Invariance) The tick a swap goes in passes over the world no more often than any tick that saves a state:
/// this thread makes no whole saved state, transfer, restore or hash for it, with 8 balls at rest beside the pushed one
/// or 64. The push comes 80 frames late, below the floor, so a copy brings it in on its own thread. Red with the
/// transfer written into the live world: a backup, the restore, the check's root, a whole key and the held hash.
#[test]
fn a_swap_goes_over_no_untouched_object() {
    let world = |resting: u32| {
        let mut w = floor_and_ball();
        for n in 0..resting {
            let id = oid(1_000 + u128::from(n));
            w.create(id, None, MemberKey([1; 32]), GENESIS).expect("a ball");
            let at = pos(-9.0 + 1.0 * f64::from(n % 16), 0.1, -9.0 + 2.0 * f64::from(n / 16));
            w.insert(id, Transform::at(at)).expect("its place");
            let body = RigidBody {
                kind: body_kind::DYNAMIC,
                friction: 0.6,
                gravity_scale: 1.0,
                may_sleep: 1,
                ..RigidBody::STATIC_DEFAULT
            };
            w.insert(id, body).expect("its body");
            let ball = Collider {
                kind: shape_kind::SPHERE,
                density: 800.0,
                own_density: 1,
                size: [0.1, 0.0, 0.0],
                ..Collider::default()
            };
            w.insert(id, ball).expect("its shape");
        }
        w
    };
    let run = |resting: u32| {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        (config.cut_every, config.sig_every, config.on_loop_cap) = (K, 120, 60);
        (config.skip_unsigned_roots, config.check_handed) = (true, false);
        let live = ReplicaImpl::new(PeWorld::new(world(resting), DomainId(0)), config).expect("a replica");
        let mut live = live.with_threaded_reruns(None).with_swaps(15).with_sig_thread(None).with_sig_check(false);
        let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
        let mut present = 600;
        live.advance(Frame(present), &mut s);
        let input = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 1.5, 0.0], at: None };
        let push = EntryBuilder::new(&keys(), 0).next(Class::Input, Frame(520), Bytes::from(input.encode()));
        s.add(push);
        // The most passes in one tick, and those of the tick the swap goes in.
        let (mut most, mut swapped) = (0, None);
        while swapped.is_none() && present < 1_500 {
            present += 1;
            let before = pe_physics::count::whole_walks();
            live.advance(Frame(present), &mut s);
            let walks = pe_physics::count::whole_walks() - before;
            if live.reruns().swaps == 1 {
                swapped = Some(walks);
            } else {
                most = most.max(walks);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let counts = live.reruns();
        assert_eq!((counts.swaps, counts.install_failed, live.faults()), (1, 0, 0), "{resting}: {counts:?}");
        // The swap's tick leaves the line at the swap's frame: the ones after it bring it back to the present.
        while live.world().world().frame() < Frame(present) {
            live.advance(Frame(present), &mut s);
        }
        let mut on_time = Source { entries: s.entries.clone(), ..Source::default() };
        let mut oracle = replica_of(world(resting));
        oracle.advance(Frame(present), &mut on_time);
        let hash = |r: &ReplicaImpl<PeWorld>| r.physics().physics_hash().expect("a hash");
        assert_eq!(hash(&live), hash(&oracle), "{resting}: the push in time");
        // The first signature frame after the handover, signed from the thread: in a released game that root is what shows a
        // wrong world (@design-reviewer).
        let first = Frame((present / 120 + 1) * 120);
        let mut signed = None;
        while signed.is_none() && present < first.0 + 600 {
            present += 1;
            live.advance(Frame(present), &mut s);
            oracle.advance(Frame(present), &mut on_time);
            live.finish_sig_roots();
            let due = live.sig_points_due(None, 64, &s);
            signed = due.into_iter().find(|p| p.frame == first).map(|p| p.root);
        }
        assert!(signed.is_some(), "{resting}: signed at {first:?}");
        assert_eq!(signed, oracle.live_root(first), "{resting}: its root");
        assert_eq!(live.faults(), 0);
        (most, swapped.expect("a swap"))
    };
    let (few, many) = (run(8), run(64));
    assert_eq!(few, many, "(the most in another tick, the swap's tick): as many beside 8 balls as beside 64");
    assert_eq!(many.1, 0, "the swap's tick");
}

/// A measurement, not a check (run alone, in release): the longest tick while a job brings in a push that comes late, the
/// tick its swap goes in and the two after it, beside 1,000 and 4,000 balls at rest; and the same for a second late push that
/// comes ten ticks after the first one's swap. Each is the middle one of seven runs.
#[test]
#[ignore = "measures; run alone, in release, with --nocapture"]
fn measure_the_ticks_around_a_swap() {
    let world = |resting: usize| {
        let mut w = floor_and_ball();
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
        // Not near the pushed ball, in the middle.
        let places = (0..64 * 64).map(|i| (f64::from(i % 64) * 0.3 - 9.45, f64::from(i / 64) * 0.3 - 9.45));
        for (n, (x, z)) in places.filter(|(x, z)| x.abs().max(z.abs()) > 0.8).take(resting).enumerate() {
            let id = oid(1_000 + n as u128);
            w.create(id, None, MemberKey([1; 32]), GENESIS).expect("a ball");
            w.insert(id, Transform::at(pos(x, 0.1, z))).expect("its place");
            w.insert(id, body).expect("its body");
            w.insert(id, ball).expect("its shape");
        }
        w
    };
    let run = |resting: usize| -> Vec<Duration> {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        (config.cut_every, config.sig_every, config.on_loop_cap) = (K, 120, 60);
        (config.skip_unsigned_roots, config.check_handed, config.check_kept_view) = (true, false, false);
        let live = ReplicaImpl::new(PeWorld::new(world(resting), DomainId(0)), config).expect("a replica");
        let mut live = live.with_threaded_reruns(None).with_swaps(15).with_sig_thread(None).with_sig_check(false);
        let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
        let (mut present, mut pushes, keys) = (600, Vec::new(), keys());
        live.advance(Frame(present), &mut s);
        assert_eq!(live.physics().awake_body_count(), 0, "all at rest");
        let mut b = EntryBuilder::new(&keys, 0);
        let mut out = Vec::new();
        for swaps in 1..=2 {
            let input = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 1.0, 0.0], at: None };
            pushes.push(present - 80);
            s.add(b.next(Class::Input, Frame(present - 80), Bytes::from(input.encode())));
            let (mut longest, mut after) = (Duration::ZERO, 0);
            while after < 12 {
                present += 1;
                let at = std::time::Instant::now();
                live.advance(Frame(present), &mut s);
                let took = at.elapsed();
                if live.reruns().swaps < swaps {
                    longest = longest.max(took);
                } else {
                    // The swap's own tick and the two after it.
                    if after == 0 {
                        out.push(longest);
                    }
                    if after < 3 {
                        out.push(took);
                    }
                    after += 1;
                }
                assert!(present < 3_000, "no swap");
                std::thread::sleep(Duration::from_millis(16).saturating_sub(took));
            }
        }
        assert_eq!((live.reruns().install_failed, live.faults()), (0, 0));
        out
    };
    for resting in [1_000, 4_000] {
        let runs: Vec<Vec<Duration>> = (0..7).map(|_| run(resting)).collect();
        let middle = |i: usize| {
            let mut of: Vec<Duration> = runs.iter().map(|r| r[i]).collect();
            of.sort_unstable();
            of[of.len() / 2].as_secs_f64() * 1e3
        };
        let ms: Vec<String> = (0..8).map(|i| format!("{:.2}", middle(i))).collect();
        println!(
            "{resting} at rest, ms: before, the swap, after it, after that; and for the second push: {}",
            ms.join(" ")
        );
    }
}

/// A mover whose module arrives when `have` is set: a late build or attestation on this machine.
struct LateMover {
    have: Arc<std::sync::atomic::AtomicBool>,
    inner: Mover,
}

impl ScriptRunner for LateMover {
    fn identity(&self) -> Bytes {
        self.inner.identity()
    }

    fn holds(&self, module: &Hash) -> bool {
        self.have.load(std::sync::atomic::Ordering::Relaxed) && self.inner.holds(module)
    }

    fn module(&self, module: &Hash) -> Option<Bytes> {
        self.holds(module).then(|| Bytes::from_static(b"mover"))
    }

    fn run_stage(
        &mut self,
        stage: Stage,
        scripts: &[ScriptRow],
        store: &mut SimStore,
        w: &StageWorld<'_>,
    ) -> StageOutcome {
        if self.have.load(std::sync::atomic::Ordering::Relaxed) {
            return self.inner.run_stage(stage, scripts, store, w);
        }
        StageOutcome { missing: scripts.iter().map(|s| s.asset).collect(), ..StageOutcome::default() }
    }

    /// A copy's runner shares `have`: the module arrives for both at once (M2 F6 E's late-module re-run).
    fn fork_runner(&self) -> Option<Box<dyn ScriptRunner>> {
        let inner = Mover { holds: self.inner.holds, reads_state: self.inner.reads_state };
        Some(Box::new(LateMover { have: self.have.clone(), inner }))
    }

    /// Waits until `have` is set, as pe-logic's runner waits for its build service (P4b's copies).
    fn wait_loaded(&mut self, module: &Hash, cancel: &std::sync::atomic::AtomicBool) -> Result<(), Waited> {
        use std::sync::atomic::Ordering;
        while !self.holds(module) {
            if !self.inner.holds(module) {
                return Err(Waited::Failed("not the mover's module".into()));
            }
            if cancel.load(Ordering::Acquire) {
                return Err(Waited::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}

/// The mover, whose fork (P4b, a re-run's copy) holds its module once `have` is set, and reads the `BodyState` rows
/// as the mover does; `None`: it can't fork.
struct Forking {
    inner: Mover,
    fork: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl ScriptRunner for Forking {
    fn identity(&self) -> Bytes {
        self.inner.identity()
    }

    fn holds(&self, module: &Hash) -> bool {
        self.inner.holds(module)
    }

    fn module(&self, module: &Hash) -> Option<Bytes> {
        self.inner.module(module)
    }

    fn run_stage(
        &mut self,
        stage: Stage,
        scripts: &[ScriptRow],
        store: &mut SimStore,
        w: &StageWorld<'_>,
    ) -> StageOutcome {
        self.inner.run_stage(stage, scripts, store, w)
    }

    fn fork_runner(&self) -> Option<Box<dyn ScriptRunner>> {
        let have = self.fork.clone()?;
        let inner = Mover { holds: self.inner.holds, reads_state: self.inner.reads_state };
        Some(Box::new(LateMover { have, inner }))
    }
}

/// v0.1.3 P4b: the scripted world of the re-run tests, finalized to 48, and a late edit stamped at 30 (refused: its
/// author may not edit, but stepped all the same) the source has not seen yet.
fn scripted_to_48(r: &mut ReplicaImpl<PeWorld>, s: &mut Source) -> SignedEntry {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 1);
    let late = edit(&mut b, 30, vec![]);
    // M2 F6 E: the floor follows the present to 48 by time (D2), as finalizing each cut moved it, and stays there.
    r.set_on_loop_cap(0);
    for f in (K..=48).step_by(K as usize) {
        r.advance(Frame(f), s);
    }
    assert_eq!(r.floor_frame(), Frame(48));
    r.set_on_loop_cap(u64::MAX);
    late
}

/// The same world with the late edit from the start, at `present`: what the live line must be after the swap.
fn scripted_oracle(late: &SignedEntry, present: u64) -> ReplicaImpl<PeWorld> {
    let mut s = Source::default();
    s.add(late.clone());
    let mut o = replica_of(scripted()).with_runner(mover());
    o.advance(Frame(present), &mut s);
    o
}

/// v0.1.3 P4b: a re-run's copy runs the scripts with a fork of the live runner, so the job reaches the present and is
/// swapped in, and the live line is then the one that held the late entry from the start: the script moved the ball
/// in the copy as it does live.
#[test]
fn a_re_run_in_a_world_with_scripts_runs_them_in_the_copy_and_is_swapped_in() {
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    let have = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let runner = Forking { inner: Mover { holds: MODULE, reads_state: false }, fork: Some(have) };
    let mut r = replica_of(scripted()).with_runner(Box::new(runner)).with_reruns().with_swaps(15);
    let late = scripted_to_48(&mut r, &mut s);
    let faults = r.faults();
    s.add(late.clone());
    let mut present = 48;
    while r.reruns().swaps == 0 && present < 200 {
        present += 2;
        r.advance(Frame(present), &mut s);
    }
    let counts = r.reruns();
    assert_eq!((counts.started, counts.failed, counts.swaps), (1, 0, 1), "{counts:?}");
    assert_eq!(r.faults(), faults);
    present += 2;
    r.advance(Frame(present), &mut s);
    let mut oracle = scripted_oracle(&late, present);
    assert!((ball_x(&r) - ball_x(&oracle)).abs() < 1e-12, "{} vs {}", ball_x(&r), ball_x(&oracle));
    let next = present / K * K;
    assert_eq!(r.grid_root(Frame(next)), oracle.grid_root(Frame(next)));
}

/// v0.1.3 P4b, with a script that reads `BodyState` (each move adds the ball's vertical speed from the rows the last
/// root wrote): the copy's fork runs the script as the live runner does, reading the rows the copy's own roots wrote,
/// and the swapped-in line is the oracle's to the bit. Red: a fork that ignores the rows moves the falling ball
/// as if it were at rest, and the swapped-in line ends centimetres from the oracle's.
#[test]
fn a_re_run_whose_script_reads_body_state_is_swapped_in_with_the_oracle_s_roots() {
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    let have = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let reader = || Mover { holds: MODULE, reads_state: true };
    let runner = Forking { inner: reader(), fork: Some(have) };
    let mut r = replica_of(scripted()).with_runner(Box::new(runner)).with_reruns().with_swaps(15);
    let late = scripted_to_48(&mut r, &mut s);
    let faults = r.faults();
    s.add(late.clone());
    let mut present = 48;
    while r.reruns().swaps == 0 && present < 200 {
        present += 2;
        r.advance(Frame(present), &mut s);
    }
    let counts = r.reruns();
    assert_eq!((counts.started, counts.failed, counts.swaps), (1, 0, 1), "{counts:?}");
    assert_eq!(r.faults(), faults);
    present += 2;
    r.advance(Frame(present), &mut s);
    let mut all = Source::default();
    all.add(late);
    let mut oracle = replica_of(scripted()).with_runner(Box::new(reader()));
    oracle.advance(Frame(present), &mut all);
    assert_eq!(ball_x(&r).to_bits(), ball_x(&oracle).to_bits(), "{} vs {}", ball_x(&r), ball_x(&oracle));
    let next = present / K * K;
    assert_eq!(r.grid_root(Frame(next)), oracle.grid_root(Frame(next)));
}

/// v0.1.3 P4b: a copy stepped on the live thread (no job thread) never waits. Its runner's fork lacks the script's
/// module, so the copy doesn't step a frame the script runs in, and the job fails cleanly: no swap, a fault.
#[test]
fn an_inline_copy_whose_runner_lacks_a_module_fails_cleanly() {
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    let have = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let runner = Forking { inner: Mover { holds: MODULE, reads_state: false }, fork: Some(have) };
    let mut r = replica_of(scripted()).with_runner(Box::new(runner)).with_reruns().with_swaps(15);
    let late = scripted_to_48(&mut r, &mut s);
    let faults = r.faults();
    s.add(late);
    for f in (50..=90).step_by(2) {
        r.advance(Frame(f), &mut s);
    }
    let counts = r.reruns();
    assert_eq!((counts.started, counts.failed, counts.swaps), (1, 1, 0), "{counts:?}");
    assert_eq!(r.faults(), faults + 1);
    assert_eq!(r.frame(), Frame(90), "the live line steps on");
}

/// v0.1.3 P4b (@engine-architect's M1): the mover is committed at 36 inside the re-run's span, so it first runs at
/// 37, its row's `activate_at`. The copy's fork lacks its module until the copy has passed 36: the copy waits at 37
/// itself (not one frame later, which would step 37 without the script), and is swapped in with the oracle's roots.
#[test]
fn a_threaded_copy_waits_at_an_activation_inside_its_span() {
    let keys = keys();
    let (mut author, mut other) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let tag_row = Row { component: tag(), instance: 0, bytes: vec![] };
    let mut entries = vec![commit(&mut author, 36)];
    entries.push(edit(&mut author, 37, vec![Op::SetRow { id: Target::Existing(oid(BALL)), row: tag_row }]));
    let late = edit(&mut other, 30, vec![]);
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    entries.iter().cloned().for_each(|e| s.add(e));
    let have = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let runner = Forking { inner: Mover { holds: MODULE, reads_state: false }, fork: Some(have.clone()) };
    let mut r = replica_of(floor_and_ball()).with_runner(Box::new(runner)).with_threaded_reruns(None).with_swaps(15);
    // M2 F6 E: the floor follows the present by time (D2), as finalizing each cut moved it.
    r.set_on_loop_cap(0);
    for f in (K..=48).step_by(K as usize) {
        r.advance(Frame(f), &mut s);
    }
    r.set_on_loop_cap(u64::MAX);
    assert!(ball_x(&r) > 0.0, "the mover runs live from 37");
    s.add(late.clone());
    let mut present = 48;
    for _ in 0..20 {
        present += 1;
        r.advance(Frame(present), &mut s);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!((r.reruns().started, r.reruns().swaps), (1, 0), "waiting at 37: {:?}", r.reruns());
    have.store(true, std::sync::atomic::Ordering::Release);
    for _ in 0..2_000 {
        if r.reruns().swaps > 0 || r.reruns().failed > 0 {
            break;
        }
        present = (present + 1).min(400);
        r.advance(Frame(present), &mut s);
        std::thread::sleep(Duration::from_millis(2));
    }
    let counts = r.reruns();
    assert_eq!((counts.started, counts.failed, counts.swaps), (1, 0, 1), "{counts:?}");
    present += 2;
    r.advance(Frame(present), &mut s);
    let mut all = Source::default();
    entries.iter().cloned().for_each(|e| all.add(e));
    all.add(late);
    let mut oracle = replica_of(floor_and_ball()).with_runner(mover());
    oracle.advance(Frame(present), &mut all);
    let next = present / K * K;
    assert_eq!(r.grid_root(Frame(next)), oracle.grid_root(Frame(next)));
}

/// v0.1.3 P4b-2: the late entry is the mover's code commit itself, stamped at 30 below the floor, so the live world has
/// no script at the seed and the copy still runs with the runner's fork (L1). The swap brings the commit's activation
/// record, at the end of frame 30, to the next view, and the live world then has the mover's row, as the oracle's.
#[test]
fn a_late_code_commit_re_run_in_brings_its_activation_record() {
    let keys = keys();
    let late = commit(&mut EntryBuilder::new(&keys, 0), 30);
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    let have = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let runner = Forking { inner: Mover { holds: MODULE, reads_state: false }, fork: Some(have) };
    let mut r = replica_of(floor_and_ball()).with_runner(Box::new(runner)).with_reruns().with_swaps(15);
    // M2 F6 E: the floor follows the present by time (D2), as finalizing each cut moved it.
    r.set_on_loop_cap(0);
    for f in (K..=48).step_by(K as usize) {
        r.advance(Frame(f), &mut s);
    }
    r.set_on_loop_cap(u64::MAX);
    assert!(r.world().world().modules().is_empty());
    s.add(late.clone());
    let mut acts = Vec::new();
    let mut present = 48;
    while r.reruns().swaps == 0 && present < 200 {
        present += 2;
        r.advance(Frame(present), &mut s);
        acts.extend(r.view().activations.iter().cloned());
    }
    present += 2;
    r.advance(Frame(present), &mut s);
    acts.extend(r.view().activations.iter().cloned());
    let counts = r.reruns();
    assert_eq!((counts.started, counts.failed, counts.swaps), (1, 0, 1), "{counts:?}");
    assert_eq!(acts.iter().map(|a| a.frame).collect::<Vec<_>>(), [Frame(30)], "{acts:?}");
    let mut all = Source::default();
    all.add(late);
    let mut oracle = replica_of(floor_and_ball()).with_runner(mover());
    oracle.advance(Frame(present), &mut all);
    assert_eq!(activation(&r), activation(&oracle));
    let next = present / K * K;
    assert_eq!(r.grid_root(Frame(next)), oracle.grid_root(Frame(next)));
}

/// v0.1.3 P4b-2, the retraction (@engine-architect's condition for item 3): the mover's second version is committed
/// twice over the same base, on time at 36 and late at 30. The line without the late commit activated the one at 36.
/// In the re-run the one at 30 activates, and the one at 36 no longer applies (its base is stale). After the swap the
/// views carry the activation at 30 and the retraction of 36's key, never 36's again, and the live row is the
/// oracle's.
#[test]
fn a_swap_retracts_an_activation_the_late_entry_superseded() {
    let keys = keys();
    let mut author = EntryBuilder::new(&keys, 0);
    let world = scripted();
    let first = world.modules()[&asset()].version;
    let late = commit_second(&mut author, 30, first);
    let on_time = commit_second(&mut author, 36, first);
    let key = |e: &SignedEntry| ActivationKey { asset: asset(), version: Version { entry: e.id(), op: 1 } };
    let (late_key, on_time_key) = (key(&late), key(&on_time));
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    s.add(on_time.clone());
    let have = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let runner = Forking { inner: Mover { holds: MODULE, reads_state: false }, fork: Some(have) };
    let mut r = replica_of(world.clone()).with_runner(Box::new(runner)).with_reruns().with_swaps(15);
    let mut acts: Vec<(ActivationKey, Frame)> = Vec::new();
    let mut retracted = Vec::new();
    let mut read = |r: &ReplicaImpl<PeWorld>, acts: &mut Vec<(ActivationKey, Frame)>| {
        let v = r.view();
        acts.extend(v.activations.iter().map(|a| (a.key, a.frame)));
        retracted.extend(v.activations_retracted.iter().copied());
    };
    // M2 F6 E: the floor follows the present by time (D2), as finalizing each cut moved it.
    r.set_on_loop_cap(0);
    for f in (K..=48).step_by(K as usize) {
        r.advance(Frame(f), &mut s);
        read(&r, &mut acts);
    }
    r.set_on_loop_cap(u64::MAX);
    assert!(acts.contains(&(on_time_key, Frame(36))), "the line without the late commit activated 36's: {acts:?}");
    acts.clear();
    s.add(late.clone());
    let mut present = 48;
    while r.reruns().swaps == 0 && present < 200 {
        present += 2;
        r.advance(Frame(present), &mut s);
        read(&r, &mut acts);
    }
    present += 2;
    r.advance(Frame(present), &mut s);
    read(&r, &mut acts);
    let counts = r.reruns();
    assert_eq!((counts.started, counts.failed, counts.swaps), (1, 0, 1), "{counts:?}");
    assert_eq!(acts, [(late_key, Frame(30))], "the activation at 30, and 36's never again");
    assert_eq!(retracted, [on_time_key], "36's retracted");
    let mut all = Source::default();
    all.add(late);
    all.add(on_time);
    let mut oracle = replica_of(world).with_runner(mover());
    oracle.advance(Frame(present), &mut all);
    let row = |r: &ReplicaImpl<PeWorld>| r.world().world().modules()[&asset()].clone();
    assert_eq!(row(&r), row(&oracle));
    let next = present / K * K;
    assert_eq!(r.grid_root(Frame(next)), oracle.grid_root(Frame(next)));
}

/// v0.1.3 P4b: a copy on a job thread of its own waits for a module its runner's fork lacks, and steps on once it
/// arrives: the job is swapped in, and the live line is the oracle's.
#[test]
fn a_threaded_copy_waits_for_a_module_and_then_is_swapped_in() {
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    let have = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let runner = Forking { inner: Mover { holds: MODULE, reads_state: false }, fork: Some(have.clone()) };
    let mut r = replica_of(scripted()).with_runner(Box::new(runner)).with_threaded_reruns(None).with_swaps(15);
    let late = scripted_to_48(&mut r, &mut s);
    s.add(late.clone());
    let mut present = 48;
    for _ in 0..20 {
        present += 1;
        r.advance(Frame(present), &mut s);
        std::thread::sleep(Duration::from_millis(5));
    }
    let counts = r.reruns();
    assert_eq!((counts.started, counts.failed, counts.swaps), (1, 0, 0), "waiting: {counts:?}");
    have.store(true, std::sync::atomic::Ordering::Release);
    for _ in 0..2_000 {
        if r.reruns().swaps > 0 {
            break;
        }
        present = (present + 1).min(400);
        r.advance(Frame(present), &mut s);
        std::thread::sleep(Duration::from_millis(2));
    }
    let counts = r.reruns();
    assert_eq!((counts.started, counts.failed, counts.swaps), (1, 0, 1), "{counts:?}");
    present += 2;
    r.advance(Frame(present), &mut s);
    let mut oracle = scripted_oracle(&late, present);
    let next = present / K * K;
    assert_eq!(r.grid_root(Frame(next)), oracle.grid_root(Frame(next)));
}

/// The activation frame of `w`'s one script.
fn activation(r: &ReplicaImpl<PeWorld>) -> Frame {
    r.world().world().modules().values().next().expect("the mover's row").activate_at
}

/// M2 F6 E (vote_holds' successor, @world-chunks): a machine whose runner lacks an active row's module signs no frame
/// at or above the row's activation and steps on without it. The module arrives after the floor passed the activation:
/// the floor's state was stepped without it too, so a re-run from the activation brings the module's history in and
/// swaps, and only then are those frames signed, with the roots a machine that held it all along computes: never a
/// root that is about to be replaced. Signatures every grid frame, the floor one cut behind the present. Its lateness
/// is no fault. (Replaces the S2 v1.7 vote hold's rows, the one from the floor included.)
#[test]
fn a_module_that_arrives_late_holds_signatures_then_signs_the_replayed_roots() {
    let signing = |world: World, runner: Box<dyn ScriptRunner>| {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = K;
        config.sig_every = K;
        config.on_loop_cap = K;
        ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica").with_runner(runner)
    };
    let have = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let late_runner = LateMover { have: have.clone(), inner: Mover { holds: MODULE, reads_state: false } };
    let (mut s_late, mut s_full) = (Source::default(), Source::default());
    s_late.horizon = Some(Frame(0));
    let mut late = signing(scripted(), Box::new(late_runner)).with_reruns().with_swaps(15);
    let mut full = signing(scripted(), mover());
    let (mut signed_late, mut signed_full) = (BTreeMap::new(), BTreeMap::new());
    for p in 1..=40 {
        late.advance(Frame(p), &mut s_late);
        full.advance(Frame(p), &mut s_full);
        signed_late.extend(late.sig_points_due(None, 64, &s_late).into_iter().map(|q| (q.frame, q.root)));
        signed_full.extend(full.sig_points_due(None, 64, &s_full).into_iter().map(|q| (q.frame, q.root)));
    }
    let h = activation(&late);
    assert!(signed_late.keys().all(|f| *f < h), "it lacks the module: nothing signed from {h:?}: {signed_late:?}");
    assert!(signed_full.keys().any(|f| *f >= h), "the full replica signs past the activation: {signed_full:?}");
    // The module arrives: the next advance steps again from the activation, and the frames from it are signed then.
    have.store(true, std::sync::atomic::Ordering::Relaxed);
    for p in 41..=80 {
        late.advance(Frame(p), &mut s_late);
        full.advance(Frame(p), &mut s_full);
        signed_late.extend(late.sig_points_due(None, 64, &s_late).into_iter().map(|q| (q.frame, q.root)));
        signed_full.extend(full.sig_points_due(None, 64, &s_full).into_iter().map(|q| (q.frame, q.root)));
    }
    let from_h: Vec<_> = signed_late.iter().filter(|(f, _)| **f >= h).collect();
    assert!(!from_h.is_empty(), "signed past the activation once the module is in: {signed_late:?}");
    for (f, root) in from_h {
        assert_eq!(signed_full.get(f), Some(root), "the replayed root at {f:?}");
    }
    assert_eq!(late.faults(), 0, "its own lateness, never a fault");
}

/// `commit`'s entry at frame `at`, its script a local one.
fn local_commit(b: &mut EntryBuilder, at: u64) -> SignedEntry {
    let shared = commit(&mut EntryBuilder::new(&keys(), 0), at);
    let mut t = Transaction::decode(&shared.entry.payload).expect("a transaction");
    let op = t.ops.pop().expect("the commit").as_local();
    t.ops.push(op);
    b.next(Class::Edit, Frame(at), Bytes::from(t.encode()))
}

/// A local version's commit is told as an activation too, at its own frame, so its author learns that it can be
/// attached (api.md 7). Red: pe-world's `end_frame` reporting only what a quorum activated.
#[test]
fn a_local_commit_is_reported_as_activated_at_its_own_frame() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let e = local_commit(&mut b, 5);
    let mut s = Source::default();
    s.add(e);
    let mut r = replica_of(floor_and_ball()).with_runner(mover());
    r.advance(Frame(10), &mut s);
    let view = r.view();
    let [a] = &view.activations[..] else { panic!("one record: {:?}", view.activations) };
    assert_eq!((a.frame, &a.outcome), (Frame(5), &ActivationOutcome::Activated { rekeyed: vec![] }));
    assert!(view.activations_retracted.is_empty());
}

/// `scripted()`, its script committed as a local one (logic.md 7.5): current from the commit's own frame.
fn local_scripted() -> World {
    let mut w = floor_and_ball();
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    applied(&w.apply_edit(Frame(0), &local_commit(&mut b, 0)).0);
    let tag_row = Row { component: tag(), instance: 0, bytes: vec![] };
    let on = Op::SetRow { id: Target::Existing(oid(BALL)), row: tag_row };
    applied(&w.apply_edit(Frame(0), &edit(&mut b, 0, vec![on])).0);
    assert!(w.modules().values().all(|m| m.local) && w.pending().is_empty());
    w
}

/// A local script (logic.md 7.5) is no part of the shared step: a machine that holds its module steps, signs and shows
/// exactly what one that can't build it does, and what one with no runner at all does. None of them runs it here, and
/// neither lack holds anything back. Red: `begin_frame` asking `scripted()`.
#[test]
fn a_local_script_whose_module_is_missing_holds_nothing_back() {
    let bare = || {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = K;
        config.sig_every = K;
        config.on_loop_cap = K;
        ReplicaImpl::new(PeWorld::new(local_scripted(), DomainId(0)), config).expect("a replica")
    };
    let run = |mut r: ReplicaImpl<PeWorld>| {
        let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
        let mut signed = BTreeMap::new();
        for p in 1..=40 {
            r.advance(Frame(p), &mut s);
            signed.extend(r.sig_points_due(None, 64, &s).into_iter().map(|q| (q.frame, q.root)));
        }
        assert_eq!((r.faults(), r.script_counts().missing), (0, 0));
        assert!(ball_x(&r).abs() < 1e-9, "the shared step never runs it");
        assert_eq!(pe_seams::Replica::first_unvouched(&r), None);
        signed
    };
    let lacking = run(bare().with_runner(Box::new(Mover { holds: Hash([4; 32]), reads_state: false })));
    assert!(lacking.keys().any(|f| f.0 >= 2 * K), "it signs on: {lacking:?}");
    assert_eq!(lacking, run(bare().with_runner(mover())));
    assert_eq!(lacking, run(bare()), "no runner");
}

/// M2 F6 E (@engine-architect's ruling on F5 row 1): a machine whose runner lacks an active row's module never shows
/// a final read past the module's activation, whatever h says: h passes the activation on the others' word, but this
/// machine's state from there was stepped without the script, a state it signs nothing of. The agreed state and the
/// view's final frame stay at or below the activation until the module is held and the re-step from it has landed
/// (here inline, the floor kept at 0), and then they are the full replica's. Red before: the records' settled frame
/// followed h alone, and the agreed state was the live key past the activation, stepped without the script.
#[test]
fn a_final_read_never_passes_a_module_activation_this_machine_lacks() {
    let signing = |world: World, runner: Box<dyn ScriptRunner>| {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = K;
        config.sig_every = K;
        // The floor stays at 0: the module, once it arrives, is replayed inline from its activation (the re-run path,
        // with its base below the tail h moved, is the late-module row's).
        config.on_loop_cap = u64::MAX;
        ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica").with_runner(runner)
    };
    let have = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let late_runner = LateMover { have: have.clone(), inner: Mover { holds: MODULE, reads_state: false } };
    let (mut s_late, mut s_full) = (Source::default(), Source::default());
    let mut late = signing(scripted(), Box::new(late_runner)).with_reruns().with_swaps(15);
    let mut full = signing(scripted(), mover());
    let act = activation(&late);
    for p in 1..=40 {
        // h at the present: every entry below it is held, on the others' word.
        (s_late.horizon, s_full.horizon) = (Some(Frame(p)), Some(Frame(p)));
        late.advance(Frame(p), &mut s_late);
        full.advance(Frame(p), &mut s_full);
        let agreed = late.agreed_state().map(|a| a.0);
        assert!(agreed.is_none_or(|f| f <= act), "no agreed state past the activation {act:?} at {p}: {agreed:?}");
        let fin = late.view().final_frame;
        assert!(fin.is_none_or(|f| f <= act), "no final frame past the activation {act:?} at {p}: {fin:?}");
    }
    assert!(Frame(40) > act, "h passed the activation");
    // The module arrives: the live line steps again from the activation, and the final reads follow h from there.
    have.store(true, std::sync::atomic::Ordering::Relaxed);
    for p in 41..=80 {
        (s_late.horizon, s_full.horizon) = (Some(Frame(p)), Some(Frame(p)));
        late.advance(Frame(p), &mut s_late);
        full.advance(Frame(p), &mut s_full);
    }
    let f = late.agreed_state().map(|a| a.0).expect("an agreed state");
    assert!(f > act, "past the activation once the module is in: {f:?}");
    assert!(late.grid_root(f).is_some(), "a root at the agreed frame {f:?}");
    assert_eq!(late.grid_root(f), full.grid_root(f), "the full replica's state at {f:?}");
    assert_eq!(pe_seams::Replica::first_unvouched(&late), None, "nothing unvouched once the module's re-step landed");
    assert!(late.view().final_frame.is_some_and(|ff| ff > act), "the final frame follows h again");
    assert_eq!(late.faults(), 0, "its own lateness, never a fault");
}

/// A runner that lacks the mover's module until `have` is set ([`LateMover`]), and says whether this machine's build of
/// it is under way (`building`, as pe-app's build service reports through `ModuleInbox::build_started`).
struct SlowBuild {
    late: LateMover,
    building: Arc<std::sync::atomic::AtomicBool>,
}

impl ScriptRunner for SlowBuild {
    fn identity(&self) -> Bytes {
        self.late.identity()
    }
    fn holds(&self, module: &Hash) -> bool {
        self.late.holds(module)
    }
    fn module(&self, module: &Hash) -> Option<Bytes> {
        self.late.module(module)
    }
    fn run_stage(
        &mut self,
        stage: Stage,
        scripts: &[ScriptRow],
        store: &mut SimStore,
        w: &StageWorld<'_>,
    ) -> StageOutcome {
        self.late.run_stage(stage, scripts, store, w)
    }
    fn fork_runner(&self) -> Option<Box<dyn ScriptRunner>> {
        self.late.fork_runner()
    }
    fn wait_loaded(&mut self, module: &Hash, cancel: &std::sync::atomic::AtomicBool) -> Result<(), Waited> {
        self.late.wait_loaded(module, cancel)
    }
    fn building(&self, _: &Hash) -> bool {
        self.building.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// The lamp's `T_module` in frames (`pe_seams::module_wait`, `W_fg` 2 s), as the replica computes it.
fn lamp_t_module() -> u64 {
    let probe = ReplicaImpl::new(
        PeWorld::new(scripted(), DomainId(0)),
        ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK)),
    )
    .expect("a replica");
    let len = pe_seams::Replica::module_sources(&probe).first().map_or(0, |(_, l)| *l);
    pe_seams::SimRate::DEFAULT.frames(pe_seams::module_wait(&[len], Duration::from_secs(2)))
}

/// What a late module did: the late machine's signatures and the full replica's, the advance at which the late one
/// first offered one past the activation, both replicas, and the activation.
struct LateModule {
    signed: BTreeMap<Frame, Hash>,
    signed_full: BTreeMap<Frame, Hash>,
    first_offer: Option<u64>,
    late: ReplicaImpl<PeWorld>,
    act: Frame,
}

/// Steps a machine whose runner gets the mover's module at advance `arrive` (`runner` makes it from its `have` flag)
/// beside a full replica, to `to`, with h at the present and the floor at its default, one second behind (a realistic
/// floor). Its final reads never pass the activation before the module arrives.
fn late_module(
    runner: impl FnOnce(Arc<std::sync::atomic::AtomicBool>) -> Box<dyn ScriptRunner>,
    arrive: u64,
    to: u64,
) -> LateModule {
    late_module_with(runner, arrive, to, &[])
}

/// [`late_module`] with `entries` in the log.
fn late_module_with(
    runner: impl FnOnce(Arc<std::sync::atomic::AtomicBool>) -> Box<dyn ScriptRunner>,
    arrive: u64,
    to: u64,
    entries: &[SignedEntry],
) -> LateModule {
    let config = || {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = K;
        config.sig_every = K;
        config
    };
    let have = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut late = ReplicaImpl::new(PeWorld::new(scripted(), DomainId(0)), config())
        .expect("a replica")
        .with_runner(runner(have.clone()))
        .with_reruns()
        .with_swaps(15);
    let mut full =
        ReplicaImpl::new(PeWorld::new(scripted(), DomainId(0)), config()).expect("a replica").with_runner(mover());
    let (mut s_late, mut s_full) = (Source::default(), Source::default());
    entries.iter().for_each(|e| [&mut s_late, &mut s_full].into_iter().for_each(|s| s.add(e.clone())));
    let act = activation(&late);
    let (mut signed, mut signed_full, mut first_offer) = (BTreeMap::new(), BTreeMap::new(), None);
    for p in 1..=to {
        if p == arrive {
            have.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        (s_late.horizon, s_full.horizon) = (Some(Frame(p)), Some(Frame(p)));
        late.advance(Frame(p), &mut s_late);
        full.advance(Frame(p), &mut s_full);
        for q in late.sig_points_due(None, 64, &s_late) {
            if q.frame >= act {
                first_offer.get_or_insert(p);
            }
            signed.insert(q.frame, q.root);
        }
        signed_full.extend(full.sig_points_due(None, 64, &s_full).into_iter().map(|q| (q.frame, q.root)));
        if p < arrive {
            let fin = late.view().final_frame;
            assert!(fin.is_none_or(|f| f <= act), "no final frame past the activation {act:?} at {p}: {fin:?}");
        }
    }
    LateModule { signed, signed_full, first_offer, late, act }
}

/// Checks a late module that came in: re-stepped from a base, nothing lost, and from the activation on this machine's
/// signatures, final reads and state are the full replica's.
fn came_in(m: &LateModule, arrive: u64) {
    let counts = m.late.reruns();
    assert_eq!((counts.no_base, counts.failed), (0, 0), "its re-step found a base: {counts:?}");
    assert!(counts.swaps >= 1, "the re-run from the activation swapped in: {counts:?}");
    let status = pe_seams::Replica::rerun_status(&m.late);
    assert_eq!((status.lost_since, status.unapplied_from, status.late_module), (None, None, None), "nothing lost");
    assert!(m.first_offer.is_some_and(|p| p >= arrive), "nothing signed past the activation before it came");
    let past: Vec<_> = m.signed.range(m.act..).collect();
    assert!(!past.is_empty(), "signed past the activation once it came in");
    for (f, root) in past {
        assert_eq!(m.signed_full.get(f), Some(root), "InStep at {f:?}: the full replica's root");
    }
    assert_eq!(pe_seams::Replica::first_unvouched(&m.late), None, "nothing unvouched once it came in");
    assert!(m.late.view().final_frame.is_some_and(|f| f > m.act), "the final frame follows h again");
    assert_eq!(m.late.faults(), 0, "its own lateness, never a fault");
}

/// M2 F6 E (@engine-architect's ruling on F5 row 1, part 1; this row was the stuck case): the floor at its default,
/// one second behind, h at the present, and the module arrives about 21 s after its activation, inside `T_module`.
/// While it may still come it holds the tail at or below the first frame stepped without it, as a waiting re-run does,
/// so its re-step from there finds a base and the entries it reads: no `no_base`, nothing lost, and the pair ends
/// InStep. Red before: the tail rose past the activation, the re-step had no base, and the re-run was lost for good
/// ("a late action reached further back than this machine keeps").
#[test]
fn a_module_that_arrives_within_t_module_is_re_stepped_from_a_base_the_tail_kept() {
    let arrive = lamp_t_module() - 120;
    let m = late_module(
        |have| Box::new(LateMover { have, inner: Mover { holds: MODULE, reads_state: false } }),
        arrive,
        arrive + 600,
    );
    assert!(arrive > m.act.0 + 1200, "about 20 s lacking: {arrive} after {:?}", m.act);
    came_in(&m, arrive);
}

/// The script is removed (world-model.md 7.9a) while its module is still being built here: the frames it ran in on the
/// other machines are still this one's to step again, so it signs and settles nothing past the activation until the
/// module comes, and then its states are theirs. Red: only the scripts the world still has.
#[test]
fn a_late_module_is_stepped_in_though_its_script_was_removed_since() {
    let base = scripted().modules()[&asset()].version;
    let removed = edit(&mut EntryBuilder::new(&keys(), 0), 100, vec![Op::RemoveScript { script: asset(), base }]);
    let m = late_module_with(
        |have| Box::new(LateMover { have, inner: Mover { holds: MODULE, reads_state: false } }),
        600,
        1200,
        &[removed],
    );
    assert!(m.late.world().world().modules().is_empty());
    came_in(&m, 600);
}

/// A script starts here, and its removal comes in later, stamped before that start: in the history that replaces this
/// machine's, it never ran. Its module never comes, and nobody has to wait for it any more. Red: the frames the live line
/// had stepped without it are still counted, so this machine signs and settles nothing past the start.
#[test]
fn a_module_nobody_needs_any_more_is_not_waited_for() {
    let replica = |runner: Box<dyn ScriptRunner>| {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        (config.cut_every, config.sig_every) = (K, K);
        ReplicaImpl::new(PeWorld::new(floor_and_ball(), DomainId(0)), config).expect("a replica").with_runner(runner)
    };
    let have = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lacks = LateMover { have, inner: Mover { holds: MODULE, reads_state: false } };
    let mut late = replica(Box::new(lacks)).with_reruns().with_swaps(15);
    let mut full = replica(mover());
    // In one frame: the commit, which would start the script as the frame ends, its mark on the ball, and its removal.
    let (at, arrive) = (20, 200);
    let mut b = EntryBuilder::new(&keys(), 0);
    let start = commit(&mut b, at);
    let row = Row { component: tag(), instance: 0, bytes: vec![] };
    let on = edit(&mut b, at, vec![Op::SetRow { id: Target::Existing(oid(BALL)), row }]);
    let base = pe_seams::Version { entry: start.id(), op: 1 };
    let removed = edit(&mut b, at, vec![Op::RemoveScript { script: asset(), base }]);
    let (mut s_late, mut s_full) = (Source::default(), Source::default());
    [&mut s_late, &mut s_full].into_iter().for_each(|s| {
        s.add(start.clone());
        s.add(on.clone());
    });
    s_full.add(removed.clone());
    let (mut signed, mut signed_full, mut first_offer) = (BTreeMap::new(), BTreeMap::new(), None);
    let act = Frame(at + 1);
    for p in 1..=arrive + 600 {
        if p == arrive {
            assert_eq!(activation(&late), act, "it started here");
            s_late.add(removed.clone());
        }
        (s_late.horizon, s_full.horizon) = (Some(Frame(p)), Some(Frame(p)));
        late.advance(Frame(p), &mut s_late);
        full.advance(Frame(p), &mut s_full);
        for q in late.sig_points_due(None, 64, &s_late) {
            if q.frame >= act {
                first_offer.get_or_insert(p);
            }
            signed.insert(q.frame, q.root);
        }
        signed_full.extend(full.sig_points_due(None, 64, &s_full).into_iter().map(|q| (q.frame, q.root)));
    }
    assert!(late.world().world().modules().is_empty() && full.world().world().modules().is_empty());
    came_in(&LateModule { signed, signed_full, first_offer, late, act }, arrive);
}

/// M2 F6 E (the same ruling, part 2): a module whose build here is under way is never counted gone, however long it
/// takes (a slow build lags, never splits): this one lands 10 s past `T_module`, still holding signatures past the
/// activation and the tail, and is re-stepped in as in part 1. Red without the building signal: it counted gone at
/// `T_module`, signed on with its own roots, and stayed Desynced.
#[test]
fn a_build_running_past_t_module_stays_pending_and_is_re_stepped_in_when_it_lands() {
    let arrive = lamp_t_module() + 600;
    let m = late_module(
        |have| {
            let late = LateMover { have, inner: Mover { holds: MODULE, reads_state: false } };
            Box::new(SlowBuild { late, building: Arc::new(std::sync::atomic::AtomicBool::new(true)) })
        },
        arrive,
        arrive + 600,
    );
    came_in(&m, arrive);
}

/// M2 F6 E (the same ruling, part 3): a module counted gone (`T_module` passed, no build of it under way here) that
/// arrives later is never replayed into the history, whose base was let go: it runs from its arrival on, nothing is
/// lost (no `no_base`, no `lost_since`: never "can't confirm the game"), and this machine stays knowingly Desynced from
/// the activation, its final reads held there. The status names the module and the frame (`late_module`) and sets
/// `unapplied_from` there, for the notice and the rekey's self-check. Red before: the arrival started a re-step from
/// the activation, which had no base and was lost.
#[test]
fn a_module_that_arrives_after_it_was_counted_gone_runs_from_its_arrival_and_stays_desynced() {
    let arrive = lamp_t_module() + 120;
    let m = late_module(
        |have| Box::new(LateMover { have, inner: Mover { holds: MODULE, reads_state: false } }),
        arrive,
        arrive + 600,
    );
    let counts = m.late.reruns();
    assert_eq!((counts.no_base, counts.failed, counts.swaps), (0, 0, 0), "never replayed: {counts:?}");
    let status = pe_seams::Replica::rerun_status(&m.late);
    assert_eq!(status.lost_since, None, "nothing lost: never \"can't confirm the game\"");
    assert_eq!(status.late_module, Some((MODULE, m.act)), "the module and the frame it came too late for");
    assert_eq!(status.unapplied_from, Some(m.act), "knowingly lacking from the activation");
    assert!(m.first_offer.is_some_and(|p| p < arrive), "signed on past the activation once counted gone");
    let wrong = (m.signed.range(m.act..)).filter(|(f, root)| m.signed_full.get(f).is_some_and(|r| r != *root)).count();
    assert!(wrong > 0, "its own roots past the activation: Desynced against the full replica");
    assert!(pe_seams::Replica::first_unvouched(&m.late).is_some_and(|f| f <= m.act), "final reads held there");
    assert_eq!(m.late.faults(), 0);
}

/// A runner that never holds the mover's module, and says whether its build failed here.
struct Unbuilt {
    failed: bool,
}

impl ScriptRunner for Unbuilt {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"unbuilt")
    }
    fn holds(&self, _: &Hash) -> bool {
        false
    }
    fn module(&self, _: &Hash) -> Option<Bytes> {
        None
    }
    fn run_stage(&mut self, _: Stage, _: &[ScriptRow], _: &mut SimStore, _: &StageWorld<'_>) -> StageOutcome {
        StageOutcome::default()
    }
    fn build_failed(&self, _: &Hash) -> bool {
        self.failed
    }
}

/// Steps a machine whose runner never gets the mover's module, beside a full replica, to `to` with h at the present
/// and the floor one cut behind, checking at each frame its final frame and agreed state; its signatures, the advance
/// at which it first offered one past the activation, and the activation.
fn without_the_module(runner: Unbuilt, to: u64) -> (BTreeMap<Frame, Hash>, Option<u64>, ReplicaImpl<PeWorld>, Frame) {
    let config = || {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = K;
        config.sig_every = K;
        config.on_loop_cap = K;
        config
    };
    let mut late = ReplicaImpl::new(PeWorld::new(scripted(), DomainId(0)), config())
        .expect("a replica")
        .with_runner(Box::new(runner))
        .with_reruns()
        .with_swaps(15);
    let mut full =
        ReplicaImpl::new(PeWorld::new(scripted(), DomainId(0)), config()).expect("a replica").with_runner(mover());
    let (mut s_late, mut s_full) = (Source::default(), Source::default());
    let act = activation(&late);
    let (mut signed, mut first_offer) = (BTreeMap::new(), None);
    for p in 1..=to {
        (s_late.horizon, s_full.horizon) = (Some(Frame(p)), Some(Frame(p)));
        late.advance(Frame(p), &mut s_late);
        full.advance(Frame(p), &mut s_full);
        for q in late.sig_points_due(None, 64, &s_late) {
            assert_ne!(
                full.grid_root(q.frame).filter(|_| q.frame >= act),
                Some(q.root),
                "a root past the activation is its own"
            );
            if q.frame >= act {
                first_offer.get_or_insert(p);
            }
            signed.insert(q.frame, q.root);
        }
        let fin = late.view().final_frame;
        assert!(fin.is_none_or(|f| f <= act), "no final frame past the activation {act:?} at {p}: {fin:?}");
        let agreed = late.agreed_state().map(|a| a.0);
        assert!(agreed.is_none_or(|f| f <= act), "no agreed state past the activation at {p}: {agreed:?}");
    }
    (signed, first_offer, late, act)
}

/// M2 F6 E (@engine-architect's condition on the FaultWorld forward): a module whose build failed here won't come, so
/// it counts as a lost change does. Final reads and the agreed state stay at or below its activation for good, and
/// signatures go on past it at once with this machine's own roots, stepped without the module: its pairs read
/// Desynced, never "catching up" for good. Red before: the module held signatures from its activation for good.
#[test]
fn a_module_whose_build_failed_here_holds_final_reads_and_signs_on() {
    let (signed, first_offer, late, act) = without_the_module(Unbuilt { failed: true }, 120);
    assert!(signed.keys().any(|f| *f >= act), "signed past the activation: {:?}", signed.keys());
    assert!(first_offer.is_some_and(|p| p <= 4 * K), "at once, not after a wait: advance {first_offer:?}");
    assert!(pe_seams::Replica::first_unvouched(&late).is_some_and(|f| f <= act), "final reads held");
    assert_eq!(late.faults(), 0);
}

/// M2 F6 E (the same condition): a module that never arrives holds signatures from its activation for `T_module`
/// (`pe_seams::module_wait`, from when this machine first saw it lacking), as one that may still come; then it counts
/// as one that won't, and signatures go on past the activation with this machine's own roots while final reads stay
/// held. Red before: signatures held for good.
#[test]
fn a_module_that_never_arrives_signs_on_after_t_module_and_holds_final_reads() {
    let wait = |len: u64| pe_seams::SimRate::DEFAULT.frames(pe_seams::module_wait(&[len], Duration::from_secs(2)));
    let probe = ReplicaImpl::new(
        PeWorld::new(scripted(), DomainId(0)),
        ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK)),
    )
    .expect("a replica");
    let len = pe_seams::Replica::module_sources(&probe).first().map_or(0, |(_, l)| *l);
    let t_module = wait(len);
    let (signed, first_offer, late, act) = without_the_module(Unbuilt { failed: false }, t_module + 80);
    assert!(signed.keys().any(|f| *f >= act), "signed past the activation once T_module passed");
    let p = first_offer.expect("a signature past the activation was offered");
    assert!(p >= t_module, "not before T_module ({t_module} frames from the first advance): advance {p}");
    assert!(p <= t_module + 4 * K, "soon after it: advance {p}");
    assert!(pe_seams::Replica::first_unvouched(&late).is_some_and(|f| f <= act), "final reads held");
}

/// The scripted world with a second script committed beside the mover at frame 0 (its own archive and module; one
/// pending commit at a time, so after the mover's activates), both active from frame 1.
fn two_scripted() -> World {
    let mut w = floor_and_ball();
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    applied(&w.apply_edit(Frame(0), &commit(&mut b, 0)).0);
    assert_eq!(w.end_frame(Frame(0)).activated.len(), 1, "the one member is its quorum");
    let second: Bytes = pe_world::script::pack_source(&[(
        "src/lib.rs",
        b"// a second script
"
        .as_slice(),
    )])
    .expect("an archive")
    .into();
    let v = Hash(BlobRef::of(&second).hash);
    let register = Op::Register { components: vec![tag_desc(&v)], modes: vec![] };
    let op = Op::commit_script(AssetTarget::New(0), None, second, Hash([1; 32]), Hash([2; 32]), Hash([4; 32]), 0);
    applied(&w.apply_edit(Frame(0), &edit(&mut b, 0, vec![register, op])).0);
    assert_eq!(w.end_frame(Frame(0)).activated.len(), 1, "the one member is its quorum");
    assert_eq!(w.modules().len(), 2);
    w
}

/// M2 F6 E (@engine-architect on cb9864c7f): with two modules lacking, `T_module` is the seam's over both (`W_fg`, both
/// sources at 1 KB/s, and two builds of 20 s, as a build service takes them one after another), so a module queued
/// behind the other's build still counts as one that may come until the sum has passed: no signature past the
/// activation before it, and one soon after. Red before cb9864c7f: each module's wait was its own, one build, and it
/// signed on about 20 s early.
#[test]
fn two_modules_lacking_wait_the_sum_of_their_t_module_before_signing_on() {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config.sig_every = K;
    config.on_loop_cap = K;
    let mut late = ReplicaImpl::new(PeWorld::new(two_scripted(), DomainId(0)), config)
        .expect("a replica")
        .with_runner(Box::new(Unbuilt { failed: false }))
        .with_reruns()
        .with_swaps(15);
    let lens: Vec<u64> = pe_seams::Replica::module_sources(&late).into_iter().map(|(_, l)| l).collect();
    assert_eq!(lens.len(), 2, "both modules' sources: {lens:?}");
    let frames = |lens: &[u64]| pe_seams::SimRate::DEFAULT.frames(pe_seams::module_wait(lens, Duration::from_secs(2)));
    let (sum, alone) = (frames(&lens), frames(&lens[..1]).max(frames(&lens[1..])));
    assert!(sum >= alone + 1200, "two builds, not one: {sum} against {alone}");
    let act = activation(&late);
    let mut s = Source::default();
    let mut first_offer = None;
    for p in 1..=sum + 80 {
        s.horizon = Some(Frame(p));
        late.advance(Frame(p), &mut s);
        if late.sig_points_due(None, 64, &s).iter().any(|q| q.frame >= act) {
            first_offer.get_or_insert(p);
        }
    }
    let p = first_offer.expect("signed on once the sum passed");
    assert!(p >= sum, "not before the sum ({sum} frames; one module's alone is {alone}): advance {p}");
    assert!(p <= sum + 4 * K, "soon after it: advance {p}");
}

/// `T_module` (divergence.md 4.2): `W_fg` plus each module's source at 1 KB/s plus 20 s of build per module.
#[test]
fn module_wait_is_w_fg_plus_transfer_plus_a_build_per_module() {
    use pe_replica::logic::module_wait;
    let w_fg = Duration::from_secs(2);
    assert_eq!(module_wait(&[], w_fg), w_fg, "nothing lacking: W_fg alone");
    assert_eq!(module_wait(&[1_438], w_fg), Duration::from_millis(2_000 + 1_438 + 20_000), "the lamp: 23.4 s");
    assert_eq!(module_wait(&[188_839, 1_438], w_fg), Duration::from_millis(2_000 + 190_277 + 40_000));
    assert!(module_wait(&[u64::MAX, 1], w_fg) > Duration::from_secs(1 << 40), "saturates, never wraps");
}

/// v0.1.3 P4b: a re-run's copy runs scripts with a fork of the live runner; a runner that can't fork (this mover)
/// gives no copy, so the job fails cleanly before it starts: a fault, no swap, no `T`, and the live line unchanged and
/// still stepping, its scripts running.
#[test]
fn a_re_run_in_a_world_with_scripts_fails_cleanly_while_the_runner_can_t_fork() {
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    let mut r = replica_of(scripted()).with_runner(mover()).with_reruns().with_swaps(15);
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 1);
    let late = edit(&mut b, 30, vec![]);
    // M2 F6 E: the floor follows the present by time (D2), as finalizing each cut moved it.
    r.set_on_loop_cap(0);
    for f in (K..=48).step_by(K as usize) {
        r.advance(Frame(f), &mut s);
    }
    r.set_on_loop_cap(u64::MAX);
    let faults = r.faults();
    s.add(late);
    let x = ball_x(&r);
    for f in (50..=90).step_by(2) {
        r.advance(Frame(f), &mut s);
    }
    let counts = r.reruns();
    assert_eq!((counts.started, counts.failed, counts.swaps), (0, 1, 0), "{counts:?}");
    assert_eq!(r.faults(), faults + 1, "the failed job is a fault");
    assert_eq!(r.rerun_floor(), None);
    assert_eq!(r.frame(), Frame(90), "the live line steps on");
    assert!(ball_x(&r) > x, "its scripts still run");
}

/// M2 F6 E, step 2 (replica.md 14.2): a re-run below the time floor from a base stale at its own grid frame, in a world
/// a commit among the job's entries makes scripted. B's push at 30 arrives at 41, above the floor, and the live line
/// rolls back and re-steps the unscripted world, leaving the root (and the `BodyState` rows) at 32 to a vote (E3). The
/// floor passes 32, and the key there, stale at its own frame, stays a base. A's commit at 33, B's attestation and A's
/// tag on the ball then arrive below the floor: the re-run starts from that key and swaps in, and the mover, active
/// before the root at 40, adds the ball's `BodyState` vertical speed to each move. The copy wrote the rows at 32 from
/// the key's own physics at its build, so it reads what a replica given every entry on time reads, and ends equal to
/// it. Red: the copy writes no rows at its build; the mover then reads an older grid frame's rows (the ball still
/// falling), and the ball ends at about 1.06 against 1.08 (@physics-2's trace).
#[test]
fn a_re_run_from_a_stale_grid_frame_base_writes_its_rows_before_a_script_reads_them() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDITOR);
    let input = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 0.5, 0.0], at: None };
    let push = b.next(Class::Input, Frame(30), Bytes::from(input.encode()));
    let late = [
        commit(&mut a, 33),
        edit(&mut b, 34, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]),
        edit(&mut a, 35, tag_ball()),
    ];
    let reader = || Box::new(Mover { holds: MODULE, reads_state: true }) as Box<dyn ScriptRunner>;
    let mut on_time = Source::default();
    on_time.add(push.clone());
    late.iter().for_each(|e| on_time.add(e.clone()));
    let mut plain = replica_keeping(world.clone(), None, false).with_runner(reader());
    plain.advance(Frame(96), &mut on_time);
    let active = plain.world().world().modules()[&asset()].activate_at;
    assert!((Frame(33)..Frame(40)).contains(&active), "the mover runs before the root at 40: {active:?}");
    // The time floor 16 frames behind the present, the history kept (h at 0), a derived state per grid frame.
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    config.on_loop_cap = 16;
    config.kept = pe_replica::KeptPolicy { every: K, window: 10_000, max_bytes: usize::MAX };
    let r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    let have = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let forking = Forking { inner: Mover { holds: MODULE, reads_state: true }, fork: Some(have) };
    let mut r = r.with_runner(Box::new(forking)).with_reruns().with_swaps(15);
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    r.advance(Frame(40), &mut s);
    s.add(push);
    let adv = r.advance(Frame(41), &mut s);
    let floor = r.floor_frame();
    assert!(adv.rolled_back_to.is_some_and(|f| f <= Frame(30) && f >= floor), "inline, above {floor:?}: {adv:?}");
    assert!(r.ring_without_rows().contains(&Frame(32)), "the re-step left 32's rows: {:?}", r.ring_without_rows());
    for f in 42..=96 {
        r.advance(Frame(f), &mut s);
    }
    assert!(r.floor_frame() > Frame(40), "{:?}", r.floor_frame());
    // The key at 32, still stale at its own frame, is the newest state at or below the late entries: the ring keeps it
    // (its log spacing), or the trim made it a derived state.
    let at32 = r.ring_without_rows().contains(&Frame(32)) || r.derived_states().contains(&Frame(32));
    assert!(at32, "the stale key at 32 is a base: ring {:?}, derived {:?}", r.ring_frames(), r.derived_states());
    late.iter().for_each(|e| s.add(e.clone()));
    let faults = r.faults();
    let mut present = 96;
    while r.reruns().swaps == 0 && present < 300 {
        present += 1;
        r.advance(Frame(present), &mut s);
    }
    let counts = r.reruns();
    assert_eq!((counts.started, counts.failed, counts.swaps), (1, 0, 1), "{counts:?}");
    assert_eq!(counts.base_ring + counts.base_derived, 1, "from the stale key: {counts:?}");
    let end = present + 40;
    for f in present + 1..=end {
        r.advance(Frame(f), &mut s);
    }
    plain.advance(Frame(end), &mut on_time);
    let at = Frame(end / K * K);
    assert_eq!(r.grid_root(at), plain.grid_root(at), "the root at {at:?}");
    assert_eq!(ball_x(&r).to_bits(), ball_x(&plain).to_bits(), "the mover read the rows an on-time history wrote");
    assert_eq!(r.faults(), faults, "no fault in the copy");
}
