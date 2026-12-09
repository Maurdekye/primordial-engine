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
    Activation, ActivationKey, ActivationOutcome, ChainHead, Class, Cut, CutImport, CutRef, DomainId, EffectCause,
    EffectKey, EffectKind, EntrySource, FinalCut, Finalized, Frame, FrameView, GroupSel, Hash, HostTime, LeafKey,
    LineId, MemberKey, ObjectId, Offset, Outcome, Pos, Replica, RootError, RunnerIdentity, SignedEntry, Stage, Version,
    VoidedWhy,
};
use pe_sim::{Component, ComponentId, SimStore, Transform};
use pe_world::components::{Body, BodyState, Shape, body_kind, shape_kind};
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
    w.set_member(keys().key(0), perm::EDIT);
    w.create(oid(1), None, MemberKey([1; 32]), GENESIS).expect("floor");
    w.insert(oid(1), Transform::at(pos(0.0, -0.5, 0.0))).expect("floor transform");
    w.insert(oid(1), Body { friction: 0.6, ..Body::default() }).expect("floor body");
    let floor = Shape { kind: shape_kind::BOX, density: 500.0, size: [10.0, 0.5, 10.0], ..Shape::default() };
    w.insert(oid(1), floor).expect("floor shape");
    w.create(oid(BALL), None, MemberKey([1; 32]), GENESIS).expect("ball");
    w.insert(oid(BALL), Transform::at(pos(0.0, 1.0, 0.0))).expect("ball transform");
    let body = Body { kind: body_kind::DYNAMIC, friction: 0.6, gravity_scale: 1.0, may_sleep: 1, ..Body::default() };
    w.insert(oid(BALL), body).expect("ball body");
    let ball = Shape { kind: shape_kind::SPHERE, density: 800.0, size: [0.1, 0.0, 0.0], ..Shape::default() };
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
            let tagged: Vec<ObjectId> = store.column_raw(tag_desc(&s.version).id()).0.to_vec();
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
        let body = Body { kind: body_kind::DYNAMIC, friction: 0.6, gravity_scale: 1.0, ..Body::default() };
        let shape = Shape { kind: shape_kind::SPHERE, density: 800.0, size: [0.1, 0.0, 0.0], ..Shape::default() };
        let rows = vec![
            Row {
                component: Transform::ID,
                instance: 0,
                bytes: bytemuck::bytes_of(&Transform::at(pos(x, 1.0, 0.0))).to_vec(),
            },
            Row { component: Body::ID, instance: 0, bytes: bytemuck::bytes_of(&body).to_vec() },
            Row { component: Shape::ID, instance: 0, bytes: bytemuck::bytes_of(&shape).to_vec() },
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
    world.set_member(keys.key(1), perm::EDIT);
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
    w.insert(oid(PLATFORM), Body { friction: 0.6, ..Body::default() }).expect("a static body");
    let slab = Shape { kind: shape_kind::BOX, density: 500.0, size: [1.0, 0.1, 1.0], ..Shape::default() };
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
            for object in store.column_raw(tag_desc(&s.version).id()).0.to_vec() {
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

/// Without a runner, a cut's root that needs a code commit's frames re-stepped is not computed: the re-step stops the
/// frame after the commit, where it activated (6.2a), and answers `NotYetSimulated`, and the live state and counts stay
/// as they were (the scratch counts the fault).
#[test]
fn without_a_runner_a_cut_root_across_a_code_commit_is_not_computed() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let late = commit(&mut b, 5);
    let mut s = Source::default();
    let mut r = replica_of(floor_and_ball());
    r.advance(Frame(20), &mut s);
    assert_eq!((r.frame(), r.faults()), (Frame(20), 0));
    s.add(late.clone());
    let cut = cut_at(&[late], 1, 16);
    assert_eq!(r.root_at_cut(&cut, &mut s), Err(RootError::NotYetSimulated));
    assert_eq!((r.frame(), r.faults(), r.scratch().faults), (Frame(20), 0, 1));
}

/// The scratch's stops and the live history's are counted apart (@engine-architect's Low 2 on 4ac9019f): after a cut's
/// root stopped at a late code commit off the live history, the live loop rolls back to the commit and stops after it
/// too, with its own fault. A cut above that stop then answers `NotYetSimulated`, since its root won't come, not
/// `Pending` (the review's nit).
#[test]
fn without_a_runner_the_scratch_and_the_live_history_count_their_stops_apart() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let late = commit(&mut b, 5);
    let mut s = Source::default();
    let mut r = replica_of(floor_and_ball());
    r.advance(Frame(20), &mut s);
    s.add(late.clone());
    let cut = cut_at(&[late], 1, 16);
    assert_eq!(r.root_at_cut(&cut, &mut s), Err(RootError::NotYetSimulated));
    assert_eq!((r.frame(), r.faults(), r.scratch().faults), (Frame(20), 0, 1));
    r.advance(Frame(30), &mut s);
    assert_eq!((r.frame(), r.faults(), r.scratch().faults), (Frame(6), 1, 1));
    r.advance(Frame(30), &mut s);
    assert_eq!(r.faults(), 1, "one fault per stop");
    assert_eq!(r.root_at_cut(&cut, &mut s), Err(RootError::NotYetSimulated));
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

/// The mover, but the first time it runs frame 20 it also emits `glitch` from the ball after the physics and moves it
/// 1 cm further: a transient fault of this machine, which rung 1 repairs. (It remembers that it glitched, which no
/// real runner may: [`conformance`].)
struct Glitching {
    inner: Mover,
    glitched: bool,
}

impl ScriptRunner for Glitching {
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
        let mut out = self.inner.run_stage(stage, scripts, store, w);
        if w.frame == Frame(20) && stage == Stage::LogicPostPhysics && !self.glitched {
            self.glitched = true;
            let glitch = ScriptEvent {
                asset: asset(),
                system: "pinger".into(),
                name: "glitch".into(),
                object: oid(BALL),
                bytes: vec![],
            };
            out.events.push(glitch);
            let mut t = store.get::<Transform>(oid(BALL)).copied().expect("the ball");
            t.pos[0] += 0.01;
            store.insert(oid(BALL), t).expect("moved");
            out.report.written.push((ComponentId::TRANSFORM, oid(BALL)));
        }
        out
    }
}

/// Rung 1 replays from Cv, below the floor its divergence moved, and the views compare what it steps with what they
/// carried (@engine-architect's Low 3 on 4ac9019f): no ping is carried twice, and the glitch's event is retracted.
#[test]
fn rung_one_carries_each_effect_once_and_retracts_what_a_glitch_emitted() {
    let mut s = Source::default();
    let mut good = replica_of(scripted()).with_runner(mover());
    good.advance(Frame(50), &mut s);
    let mut bad = replica_of(scripted())
        .with_runner(Box::new(Glitching { inner: Mover { holds: MODULE, reads_state: false }, glitched: false }));
    bad.advance(Frame(48), &mut s);
    let kind = EffectKind::Script(event_kind(&asset(), "glitch"));
    let glitch = EffectKey { frame: Frame(20), cause: EffectCause::Logic, object: oid(BALL), kind, ordinal: 0 };
    let first = keys_of(&bad.view());
    assert!(first.contains(&glitch) && first.len() == 48, "47 pings, from frame 1, and the glitch: {first:?}");
    let (c16, c32) = (cut_at(&[], 1, 16), cut_at(&[], 2, 32));
    let (r16, r32) = (good.live_root(Frame(16)).expect("at 16"), good.live_root(Frame(32)).expect("at 32"));
    let agreed = bad.finalize(&FinalCut { cut: c16, root: r16, voters: vec![] }, &mut s);
    assert_eq!(agreed, pe_seams::Finalized::Agreed);
    let fc32 = FinalCut { cut: c32.clone(), root: r32, voters: vec![] };
    assert!(matches!(bad.finalize(&fc32, &mut s), pe_seams::Finalized::Diverged { .. }), "the glitch shows at 32");
    // A view published with the floor at 32 and Cv at 16, before the replay.
    bad.advance(Frame(49), &mut s);
    assert_eq!(keys_of(&bad.view()), [ping(48)]);
    assert_eq!(bad.replay_to(&c32, &mut s), Ok(r32));
    bad.advance(Frame(50), &mut s);
    let after = bad.view();
    assert_eq!(keys_of(&after), [ping(49)], "every replayed ping was carried already");
    assert_eq!(after.retracted, [glitch]);
    let from_32 = |r: &mut ReplicaImpl<PeWorld>| roots(r, 48).into_iter().filter(|x| x.0 >= 32).collect::<Vec<_>>();
    assert_eq!(from_32(&mut bad), from_32(&mut good));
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
    let fc24 = FinalCut { cut: cut_at(&[], 3, 24), root: clean.live_root(Frame(24)).expect("at 24"), voters: vec![] };
    assert_eq!(a.finalize(&fc24, &mut s), pe_seams::Finalized::Agreed);
    a.advance(Frame(48), &mut s);
    let view = a.view();
    assert_eq!(keys_of(&view), (20..48).map(ping).collect::<Vec<_>>(), "the re-based frames' pings, then the rest");
    assert!(view.effects.iter().all(|e| e.resimulated), "every frame from 20 was stepped before");
    assert!(view.retracted.is_empty());
    let from_24 = |r: &mut ReplicaImpl<PeWorld>| roots(r, 48).into_iter().filter(|x| x.0 >= 24).collect::<Vec<_>>();
    assert_eq!(from_24(&mut a), from_24(&mut clean));
    assert_eq!(a.faults(), 0, "S3's report inside [20, 24) is excused");
}

/// The donor's whole state at `cut`, as a full-state fetch asks for it: every object, every table and the config
/// record, with their proofs, and the physics image (as tests/peworld.rs builds it).
fn full_import(donor: &mut ReplicaImpl<PeWorld>, s: &mut Source, cut: &Cut) -> CutImport {
    let root = donor.root_at_cut(cut, s).expect("the donor's root");
    let mut keys: Vec<LeafKey> =
        donor.world().world().store().objects().iter().map(|&id| LeafKey::Object(id)).collect();
    keys.extend((0..pe_world::tree::table::COUNT as u8).map(LeafKey::Table));
    keys.push(LeafKey::Config);
    let records = donor.tree(&root).expect("held").export(&keys);
    CutImport {
        blobs: vec![],
        cut: cut.clone(),
        target_root: root,
        records,
        absent: Vec::new(),
        physics: donor.physics_image(&root),
    }
}

/// A rung-2 import replaces my history below its cut: the next view retracts what the views carried there, the
/// glitch's event with the rest, and the replay from the cut to my present carries nothing twice (@engine-architect's
/// Low 3 on 4ac9019f).
#[test]
fn a_rung_two_import_retracts_what_the_views_carried_below_its_cut() {
    let mut s = Source::default();
    let mut good = replica_of(scripted()).with_runner(mover());
    good.advance(Frame(32), &mut s);
    let import = full_import(&mut good, &mut s, &cut_at(&[], 4, 32));
    good.advance(Frame(49), &mut s);
    let mut bad = replica_of(scripted())
        .with_runner(Box::new(Glitching { inner: Mover { holds: MODULE, reads_state: false }, glitched: false }));
    bad.advance(Frame(48), &mut s);
    assert_eq!(keys_of(&bad.view()).len(), 48, "47 pings, from frame 1, and the glitch");
    assert_eq!(bad.import_at_cut(&GroupSel::Domain, import.clone(), &mut s), Ok(import.target_root));
    bad.advance(Frame(49), &mut s);
    let after = bad.view();
    assert_eq!(keys_of(&after), [ping(48)], "the replay from the cut carried nothing twice");
    let kind = EffectKind::Script(event_kind(&asset(), "glitch"));
    let glitch = EffectKey { frame: Frame(20), cause: EffectCause::Logic, object: oid(BALL), kind, ordinal: 0 };
    let below: BTreeSet<EffectKey> = (1..32).map(ping).chain([glitch]).collect();
    assert_eq!(after.retracted.iter().copied().collect::<BTreeSet<_>>(), below);
    assert_eq!(after.retracted.len(), below.len(), "each once");
    let from_32 = |r: &mut ReplicaImpl<PeWorld>| roots(r, 48).into_iter().filter(|x| x.0 >= 32).collect::<Vec<_>>();
    assert_eq!(from_32(&mut bad), from_32(&mut good));
}

fn rows_of(w: &World) -> Vec<ScriptRow> {
    let row = |(&asset, m): (&[u8; 32], &pe_world::script::ModuleRow)| ScriptRow {
        asset,
        module: m.author_module,
        version: m.v(),
        components: m.components.clone(),
        born: m.born,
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
    world.set_member(keys.key(1), perm::EDIT);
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

/// P2 (@fable-reviewer): finality and the horizon pass the preview's first frame while A still predicts. The tail is
/// then a certified state at or above 6, and the ring's own keyframe at its frame is the preview's. When the
/// prediction ends, every ring keyframe from 6 up to the floor goes, that one included, so nothing the preview made is
/// left below the floor to pass the base rule once `predicted_from` is `None`.
#[test]
fn the_end_of_a_prediction_takes_the_preview_s_keyframes_below_the_floor() {
    let attest =
        |b: &mut EntryBuilder| edit(b, 60, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]);
    let (world, mut s) = predicted_entries(attest);
    let (_, mut ps) = predicted_entries(attest);
    let entries: Vec<SignedEntry> = s.entries.values().flatten().cloned().collect();
    s.horizon = Some(Frame(40));
    let mut plain = replica_for(world.clone(), None);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config.local = Some(keys().key(0));
    config.kept = pe_replica::KeptPolicy { every: 2, window: 10_000, max_bytes: usize::MAX };
    let mut author =
        ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica").with_runner(mover());
    for (height, f) in (K..=48).step_by(K as usize).enumerate() {
        plain.advance(Frame(f), &mut ps);
        author.advance(Frame(f), &mut s);
        let cut = cut_at(&entries, height as u64 + 1, f);
        let root = plain.root_at_cut(&cut, &mut ps).expect("the rule's root");
        assert_eq!(author.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed, "at {f}");
    }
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
    world.set_member(keys.key(1), perm::EDIT);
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
        let root = plain.root_at_cut(&cut, &mut ps).expect("the rule's root");
        assert_eq!(author.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed, "at {f}");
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
/// commit activates at 12's end, the tag at 6 is refused, and the mover runs from 13 once the tag at 13 is on the ball.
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
    assert_eq!((author.predicted_from(), author.vote_holds()), (Some(Frame(6)), vec![]));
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
    assert_eq!((author.predicted_from(), author.vote_holds()), (None, vec![]));
    assert_eq!(author.world().world().modules()[&asset()].activate_at, Frame(13));
    assert_eq!((author.faults(), plain.faults()), (0, 0));
    assert_eq!(roots(&mut author, 24), roots(&mut plain, 24));
    assert!((ball_x(&author) - ball_x(&plain)).abs() < 1e-9);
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
    assert_eq!((author.predicted_from(), author.vote_holds()), (None, vec![]));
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
    world.set_member(keys.key(1), perm::EDIT);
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
    assert_eq!((author.predicted_from(), author.vote_holds()), (None, vec![]));
    let cut = cut_at(std::slice::from_ref(&mine), 1, 8);
    let want = plain.root_at_cut(&cut, &mut s).expect("the plain replica's root");
    assert_eq!(author.root_at_cut(&cut, &mut s).expect("the author's root"), want);
    assert_eq!((author.predicted_from(), author.vote_holds()), (None, vec![]), "the re-step started no prediction");
    assert_eq!(author.world().world().pending()[&asset()].author, keys.key(1), "the live state is as it was");
}

/// Under A's prediction a vote never takes the preview (C4; replica.md 5.4). A predicts its own commit at 5, so its
/// live history runs the new code from 6, which no cut's root does. A votes with no hold: its vote at 8, while the
/// keyframe there (the preview's) is young, re-steps from the keyframe at 4, saved before the activation, and is the
/// plain replica's root. At 48 the ring has thinned the keyframes at 4 and 8, and the cut at 8 goes final with that
/// root: A re-steps from 0 and agrees, and never took its live root. The plain replica takes its live root both times.
#[test]
fn a_vote_under_a_prediction_starts_before_it_and_never_takes_the_preview() {
    let keys = keys();
    let mut a = EntryBuilder::new(&keys, 0);
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDIT);
    let mine = [commit(&mut a, 5), edit(&mut a, 6, tag_ball())];
    let mut s = Source::default();
    for e in &mine {
        s.add(e.clone());
    }
    let cut = cut_at(&mine, 1, 8);
    let mut plain = replica_for(world.clone(), None);
    let mut author = replica_for(world, Some(keys.key(0)));
    plain.advance(Frame(12), &mut s);
    author.advance(Frame(12), &mut s);
    assert_eq!((plain.predicted_from(), author.predicted_from(), author.vote_holds()), (None, Some(Frame(6)), vec![]));
    let want = plain.root_at_cut(&cut, &mut s).expect("the plain replica's root");
    assert_eq!((plain.live_root(Frame(8)), plain.scratch().reused), (Some(want), 1), "no hold: the live root");
    let predicted = author.live_root(Frame(8)).expect("the author's live root at 8");
    assert_ne!(predicted, want, "the author's live history runs the predicted code from 6");
    let frames = author.scratch().frames;
    assert_eq!(author.root_at_cut(&cut, &mut s).expect("the author's vote"), want, "the old code's state at 8");
    assert_eq!(author.scratch().frames - frames, 4, "from the keyframe at 4, before the preview");

    plain.advance(Frame(48), &mut s);
    author.advance(Frame(48), &mut s);
    assert_eq!((author.predicted_from(), author.vote_holds()), (Some(Frame(6)), vec![]), "still predicting");
    let fin = FinalCut { cut, root: want, voters: vec![] };
    let frames = author.scratch().frames;
    assert!(matches!(author.finalize(&fin, &mut s), Finalized::Agreed), "re-stepped without the prediction");
    assert_eq!(author.scratch().frames - frames, 8, "from the keyframe at 0");
    assert_eq!(
        author.scratch().reused,
        0,
        "under the prediction, neither the vote nor the finalize took the live root"
    );
    assert!(matches!(plain.finalize(&fin, &mut s), Finalized::Agreed));
    assert_eq!(plain.scratch().reused, 2, "the vote's snapshot, with the live root");
    assert_eq!((author.faults(), plain.faults()), (0, 0));
}

/// Rollbacks while A's prediction stands, from B's late entries (as on a real link): one to c or below predicts again
/// at c, and one to a frame after c restores a state that has the prediction. A goes on predicting, and once B's
/// attestation decides the commit, its roots are a plain replica's.
#[test]
fn rollbacks_while_a_prediction_stands_keep_it_and_the_roots_agree() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDIT);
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
    assert_eq!((author.predicted_from(), author.vote_holds()), (Some(Frame(6)), vec![]));
    assert_eq!(author.world().world().modules()[&asset()].activate_at, Frame(6), "predicted again at c");
    s.add(push8);
    let adv = author.advance(Frame(11), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 > 5 && f.0 <= 8), "after c: {adv:?}");
    assert_eq!((author.predicted_from(), author.vote_holds()), (Some(Frame(6)), vec![]));
    assert_eq!(author.world().world().modules()[&asset()].activate_at, Frame(6), "still predicted");
    assert!((ball_x(&author) - 0.05).abs() < 1e-4, "frames 6 to 10: {}", ball_x(&author));
    s.add(attest);
    author.advance(Frame(24), &mut s);
    assert_eq!((author.predicted_from(), author.vote_holds()), (None, vec![]));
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
    world.set_member(keys.key(1), perm::EDIT);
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
    assert_eq!((author.predicted_from(), author.vote_holds()), (Some(Frame(6)), vec![]), "predicting until D");
    let adv = author.advance(Frame(end), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 5), "stepped again from c or below: {adv:?}");
    assert_eq!((author.predicted_from(), author.vote_holds()), (None, vec![]));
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
    assert_eq!((author.predicted_from(), author.vote_holds()), (Some(Frame(6)), vec![]));
    let adv = author.advance(Frame(24), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 5), "stepped again from c or below: {adv:?}");
    assert_eq!((author.predicted_from(), author.vote_holds()), (None, vec![]));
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
    world.set_member(keys.key(1), perm::EDIT);
    world.set_member(keys.key(2), perm::EDIT);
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
    assert_eq!((author.predicted_from(), author.vote_holds()), (Some(Frame(6)), vec![]));
    s.add(leave);
    let adv = author.advance(Frame(10), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 3), "past the leave: {adv:?}");
    assert_eq!((author.predicted_from(), author.vote_holds()), (Some(Frame(6)), vec![]), "still predicting");
    assert_eq!(author.world().world().modules()[&asset()].activate_at, Frame(6), "predicted again at c");
    s.add(attest);
    author.advance(Frame(24), &mut s);
    assert_eq!((author.predicted_from(), author.vote_holds()), (None, vec![]));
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
    assert_eq!((author.predicted_from(), author.vote_holds()), (None, vec![]));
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
    world.set_member(keys.key(1), perm::EDIT);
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
    use pe_replica::offloop::RestoreError;
    use pe_sim::ComponentDesc;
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
            pe_logic::build::build(&toolchain(), &dir, &pe_logic::build::engine_sdk(), &target, true)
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
            pe_logic::build::build(&toolchain(), &dir, &pe_logic::build::engine_sdk(), &target, true)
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
            let guard = |_: ObjectId| false;
            let check = |_: ComponentId, _: ObjectId, _: &[u8]| -> Result<(), String> { Ok(()) };
            let world = StageWorld {
                frame: Frame(0),
                line: fx.line,
                rate_hz: 60,
                guard: &guard,
                faulted: &faulted,
                check: &check,
                acts: None,
                per_player: None,
                pins: &std::sync::Arc::default(),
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
                m.components.iter().filter(|c| !c.name.starts_with("pe.")).map(desc).collect();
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
                .map(|e| run::EngineComponent { name: e.name, id: e.id, scripts_may_write: e.scripts_may_write })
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

    /// S7 row 4b, piece 2 (@design-reviewer's T1 on 8c709c6d): a restore across a code commit. The lamp is committed
    /// at 20, after the replica's only kept cut (8, one every 10 s by default), and three lamps are made at 22. A
    /// restore at the final cut at 48 starts at 8, before the commit, with a runner holding the lamp's module, as a
    /// fork of the live runner does (the runner never drops a module it holds). Its replay activates the lamp at 20's
    /// end, runs it from 21, and has the final root at 48.
    #[test]
    fn a_restore_across_a_code_commit_activates_it_in_the_replay_and_has_the_final_root() {
        big_stack(|| {
            let (module, descs) = parts();
            let keys = keys();
            let mut b = EntryBuilder::new(&keys, 0);
            let mut components = vec![tag_desc(&v())];
            components.extend(descs.iter().cloned());
            let commit = tx(vec![
                Op::Register { components, modes: vec![] },
                Op::commit_script(AssetTarget::New(0), None, source(), Hash([1; 32]), Hash([2; 32]), *module, 20),
            ]);
            let mut s = Source::default();
            let mut entries = vec![b.next(Class::Edit, Frame(20), Bytes::from(commit.encode()))];
            for (k, &phase) in PHASES.iter().enumerate() {
                let blink: Vec<u8> = [1.0f32, phase, 2.0].iter().flat_map(|x| x.to_le_bytes()).collect();
                let row = |component, bytes| Row { component, instance: 0, bytes };
                let rows = vec![
                    row(Transform::ID, bytemuck::bytes_of(&Transform::at(pos(k as f64, 2.0, 0.0))).to_vec()),
                    row(descs[0].id(), blink),
                    row(descs[1].id(), vec![0; 16]),
                    row(tag_desc(&v()).id(), vec![]),
                ];
                entries.push(edit(&mut b, 22, vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }]));
            }
            entries.iter().for_each(|e| s.add(e.clone()));
            let mut live = replica_of(floor_and_ball()).with_runner(Box::new(runner(true)));
            let mut finals = BTreeMap::new();
            for (height, f) in (K..=48).step_by(K as usize).enumerate() {
                live.advance(Frame(f), &mut s);
                let cut = cut_at(&entries, height as u64 + 1, f);
                let root = live.root_at_cut(&cut, &mut s).expect("a root");
                assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
                finals.insert(f, root);
            }
            assert_eq!(live.faults(), 0);
            assert_eq!(live.world().world().modules().len(), 1, "the lamp is active on the live line");
            assert_eq!(live.kept_cuts(), [Frame(8)], "the only kept cut is before the commit");
            let (copy, k) = live.restore_final(Frame(48), Some(Box::new(runner(true)))).expect("kept");
            assert_eq!(k, Frame(8));
            assert!(copy.replica().world().world().modules().is_empty(), "no script at the kept cut");
            let mut get = |f: Frame| s.entries_at(f).map(<[SignedEntry]>::to_vec);
            let copy = copy.replay_to(&mut get, Frame(48), finals[&48], &mut || true).expect("the final root at 48");
            assert_eq!(copy.root(), Some((Frame(48), finals[&48])));
            assert_eq!(copy.replica().world().world().modules().len(), 1, "activated in the replay");
            assert_eq!(copy.replica().script_counts().missing, 0);
            assert_eq!(copy.faults(), 0);
            // The control: a runner without the lamp's module pauses the script in the replay, so the replay misses
            // the final root (the merge then refuses; it never forks a wrong base).
            let (copy, _) = live.restore_final(Frame(48), Some(Box::new(runner(false)))).expect("kept");
            match copy.replay_to(&mut get, Frame(48), finals[&48], &mut || true) {
                Err(RestoreError::RootMismatch { frame, got, .. }) => {
                    assert_eq!(frame, Frame(48));
                    assert!(got.is_some_and(|g| g != finals[&48]), "a root, not the final one: {got:?}");
                }
                other => panic!("a root mismatch without the module: {:?}", other.map(|c| c.frame())),
            }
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
            let wasm = pe_logic::build::build(&toolchain(), &dir, &pe_logic::build::engine_sdk(), &target_dir, true)
                .unwrap_or_else(|e| panic!("{e}"));
            let settings = Settings::default();
            let script = Script::load(&runtime::engine(&settings).unwrap(), settings, &wasm).unwrap();
            let module = script.module_hash();
            let manifest = run::read_manifest(&script).unwrap();
            let mut components = vec![tag_desc(&v())];
            for component in manifest.components.iter().filter(|c| !c.name.starts_with("pe.")) {
                let fields = run::component_desc(component, ComponentId(0)).unwrap().fields().to_vec();
                let id = script_component_id(&v(), &component.name, fields).unwrap();
                components.push(run::component_desc(component, id).unwrap());
            }
            let id_of = |name: &str| components.iter().find(|d| d.name() == name).unwrap().id();
            let (nearby, target) = (id_of("Nearby"), id_of("Target"));

            let line = LineId(Hash([1; 32]));
            let mut world = pe_world::preset::plane_on(line, 1, BlobStore::default(), Pos::ORIGIN);
            let keys = keys();
            world.set_member(keys.key(0), perm::EDIT);
            world.create(oid(BALL), None, MemberKey([1; 32]), GENESIS).unwrap();
            world.insert(oid(BALL), Transform::at(pos(0.0, 1.0, 0.0))).unwrap();
            world.insert(oid(BALL), Body { kind: body_kind::DYNAMIC, gravity_scale: 1.0, ..Body::default() }).unwrap();
            world
                .insert(
                    oid(BALL),
                    Shape { kind: shape_kind::SPHERE, density: 800.0, size: [0.1, 0.0, 0.0], ..Shape::default() },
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
            let own = m.components.iter().filter(|c| !c.name.starts_with("pe."));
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
            assert!(row.faulted.is_some_and(|(f, _)| f == Frame(1)), "its first frame: {:?}", row.faulted);
            assert_eq!(r.script_counts().host_faults, 0);
            // The runner's sentence for it names the frame the world marks (F5), and stays while the world marks it.
            let notes = r.script_notes();
            let what = notes.faults.get(&asset()).expect("the runner's note");
            assert!(what.contains("faulted at frame 1:"), "{what}");
            assert_eq!(notes.faults.len(), 1, "{:?}", notes.faults);
            let view = r.view();
            let kind = EffectKind::Script(event_kind(&asset(), "spawned"));
            let key = EffectKey { frame: Frame(1), cause: EffectCause::Logic, object: oid(SPAWNER), kind, ordinal: 0 };
            assert_eq!(keys_of(&view), [key]);
            assert_eq!(view.effects[0].data, Bytes::from(0u32.to_le_bytes().to_vec()));
            assert_eq!(r.world().world().store().objects().len(), objects + 1, "the child");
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
            let guard = |_: ObjectId| false;
            let check = |_: ComponentId, _: ObjectId, _: &[u8]| -> Result<(), String> { Ok(()) };
            let no_pins = std::sync::Arc::<pe_world::cycle_pins::Pins>::default();
            let world = |frame| StageWorld {
                frame: Frame(frame),
                line: fx.line,
                rate_hz: 60,
                guard: &guard,
                faulted: &faulted,
                check: &check,
                acts: None,
                per_player: None,
                pins: &no_pins,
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
            assert_eq!(w.wait_loaded(&module, &never), Ok(()));
            assert!(w.waited() < Duration::from_millis(100), "W found it on the shelf");
            assert!(!live.holds(&module), "the live runner takes it at its next frame start");
            assert!(live.fork().holds(&module), "a fork made now holds it from the start");
            // A module the build service can't give, and a cancelled wait: each ends at once, and says which.
            let mut other = module;
            other.0[0] ^= 1;
            inbox.fail(other, "its build failed here".into());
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
            let guard = |_: ObjectId| false;
            let check = |_: ComponentId, _: ObjectId, _: &[u8]| -> Result<(), String> { Ok(()) };
            let world = StageWorld {
                frame: Frame(0),
                line: fx.line,
                rate_hz: 60,
                guard: &guard,
                faulted: &faulted,
                check: &check,
                acts: None,
                per_player: None,
                pins: &std::sync::Arc::default(),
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
            world.set_member(keys.key(1), perm::EDIT);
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
    /// metered bytes and its own components under the version's ids, the lamp's Blink and Glow. A frame later the
    /// runner still holds nothing, and the lamp is missing.
    #[test]
    fn the_inbox_describes_a_module_without_holding_it() {
        big_stack(|| {
            let fx = fixture_of(&lit());
            let mut r = runner(false);
            let d = r.inbox().describe(wasm(), &v()).expect("the lamp describes");
            assert_eq!((&d.module, &d.components), (&parts().0, &parts().1));
            assert_eq!(d.components.iter().map(|c| c.name()).collect::<Vec<_>>(), ["Blink", "Glow"]);
            let faulted = BTreeSet::new();
            let guard = |_: ObjectId| false;
            let check = |_: ComponentId, _: ObjectId, _: &[u8]| -> Result<(), String> { Ok(()) };
            let world = StageWorld {
                frame: Frame(0),
                line: fx.line,
                rate_hz: 60,
                guard: &guard,
                faulted: &faulted,
                check: &check,
                acts: None,
                per_player: None,
                pins: &std::sync::Arc::default(),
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
            pe_logic::build::build(&toolchain(), &dir, &pe_logic::build::engine_sdk(), &target, true)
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
            for c in m.components.iter().filter(|c| !c.name.starts_with("pe.")) {
                let fields = run::component_desc(c, ComponentId(0)).unwrap().fields().to_vec();
                let d = run::component_desc(c, script_component_id(&v(), &c.name, fields).unwrap()).unwrap();
                ids.push(d.id());
                registry.register(d).unwrap();
            }
            ids.sort();
            let row = ScriptRow { asset: [8; 32], module, version: v(), components: ids, born: Frame(0) };
            let mut store = SimStore::new(Arc::new(registry), 1);
            let faulted = BTreeSet::new();
            let guard = |_: ObjectId| false;
            let check = |_: ComponentId, _: ObjectId, _: &[u8]| -> Result<(), String> { Ok(()) };
            let world = StageWorld {
                frame: Frame(0),
                line: LineId::origin(),
                rate_hz: 60,
                guard: &guard,
                faulted: &faulted,
                check: &check,
                acts: None,
                per_player: None,
                pins: &std::sync::Arc::default(),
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

/// B's push on the ball, stamped `at`: an input, so it doesn't touch the mover's x.
fn push_at(b: &mut EntryBuilder, at: u64) -> SignedEntry {
    let input = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 0.2, 0.0], at: None };
    b.next(Class::Input, Frame(at), Bytes::from(input.encode()))
}

/// A long build: B attests A's commit at 100, long after A made it at 5. A votes at every cut on time, with no hold,
/// and each vote is a plain replica's root, the old code's state, never A's preview: the first from the keyframe at 4,
/// saved before the activation, and each later one from the floor's held root, one cut interval. Each cut goes final
/// as it is voted, so the floor passes c, and A's preview keeps its accumulated movement, a rollback onto the floor
/// included (C4's (c)): the ball is where 0.01 a frame from 6 puts it. B's attestation then decides the commit, with
/// the one jump back to the old code's state, and A's roots are the plain replica's.
#[test]
fn under_a_long_build_the_author_votes_the_old_code_on_time_and_keeps_its_preview() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDIT);
    let mine = [commit(&mut a, 5), edit(&mut a, 6, tag_ball())];
    let late = push_at(&mut b, 49);
    let attest = edit(&mut b, 100, vec![Op::AttestBuild { script: asset(), version: v1(), module: MODULE }]);
    let (mut s, mut ps) = (Source::default(), Source::default());
    for e in &mine {
        s.add(e.clone());
        ps.add(e.clone());
    }
    let mut plain = replica_for(world.clone(), None);
    let mut author = replica_for(world, Some(keys.key(0)));
    let mut heads = mine.to_vec();
    for f in (8..=96).step_by(K as usize) {
        if f == 56 {
            // B's push, stamped just past the floor at 48, reaches both late: A rolls back onto the floor's keyframe.
            s.add(late.clone());
            ps.add(late.clone());
            heads.push(late.clone());
        }
        let adv = author.advance(Frame(f + 4), &mut s);
        plain.advance(Frame(f + 4), &mut ps);
        if f == 56 {
            assert_eq!(adv.rolled_back_to, Some(Frame(48)), "onto the floor's keyframe");
        }
        let x = ball_x(&author);
        assert!((x - 0.01 * (f + 4 - 6) as f64).abs() < 1e-4, "A's preview at {}: {x}", f + 4);
        if f == 16 {
            // The cut at 8 went final: below it A's records are the old code's, never the preview's, so pe-api tells
            // the tag at 6 refused and never tells the predicted activation at 5.
            let tag = author.outcome(&mine[1].id()).map(|o| o.1);
            assert!(matches!(tag, Some(Outcome::Refused { .. })), "the tag at 6 under the old code: {tag:?}");
            let key = ActivationKey { asset: asset(), version: Version { entry: mine[0].id(), op: 1 } };
            assert!(author.view().activations_retracted.contains(&key), "the predicted activation at 5 retracted");
        }
        let cut = cut_at(&heads, f / K, f);
        let want = plain.root_at_cut(&cut, &mut ps).expect("the plain replica's root");
        let frames = author.scratch().frames;
        assert_eq!(author.root_at_cut(&cut, &mut s), Ok(want), "A's vote at {f}: the old code's state");
        let cost = if f == 8 { 4 } else { K };
        assert_eq!(author.scratch().frames - frames, cost, "A's vote at {f}: frames re-stepped");
        assert_ne!(author.live_root(Frame(f)), Some(want), "A's live history at {f} runs the preview");
        let fin = FinalCut { cut, root: want, voters: vec![] };
        assert_eq!(author.finalize(&fin, &mut s), Finalized::Agreed, "the cut at {f}");
        assert_eq!(plain.finalize(&fin, &mut ps), Finalized::Agreed);
    }
    assert_eq!((author.floor_frame(), author.predicted_from()), (Frame(96), Some(Frame(6))), "the floor passed c");
    assert_eq!((author.vote_holds(), author.scratch().reused), (vec![], 0), "no hold, and no live root taken");
    s.add(attest.clone());
    ps.add(attest);
    let preview = ball_x(&author);
    author.advance(Frame(120), &mut s);
    plain.advance(Frame(120), &mut ps);
    assert_eq!(author.predicted_from(), None, "decided");
    println!("MEASURED the jump at the prediction's end: the ball's x {preview:.4} -> {:.4}", ball_x(&author));
    assert!((ball_x(&author) - ball_x(&plain)).abs() < 1e-9);
    assert_eq!(roots(&mut author, 120), roots(&mut plain, 120));
    assert_eq!((author.faults(), plain.faults()), (0, 0));
}

/// A real rebase onto the floor under A's prediction (C4's fallback): B's edit at 50, which A stepped live, is voided
/// as the cut at 56 goes final without it, so A's live history goes back to the floor's cut-exact snapshot, which never
/// ran the preview. The commit is still pending and eligible there, so A activates the same version again at the end of
/// the floor's frame, once, with no second record. The preview runs on from 57: A's tag at 60 now applies in A's live
/// history, and the mover moves the ball from 60. Its accumulated movement before the rebase is lost (the jump). A's
/// votes stay the plain replica's.
#[test]
fn a_rebase_under_a_prediction_activates_it_again_once() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDIT);
    let mine = [commit(&mut a, 5), edit(&mut a, 6, tag_ball()), edit(&mut a, 60, tag_ball())];
    let late = edit(&mut b, 50, vec![]);
    let (mut s, mut ps) = (Source::default(), Source::default());
    for e in &mine {
        s.add(e.clone());
        ps.add(e.clone());
    }
    let mut plain = replica_for(world.clone(), None);
    let mut author = replica_for(world, Some(keys.key(0)));
    for f in [8, 16, 24, 32, 40, 48] {
        author.advance(Frame(f + 4), &mut s);
        plain.advance(Frame(f + 4), &mut ps);
        let cut = cut_at(&mine, f / K, f);
        let want = plain.root_at_cut(&cut, &mut ps).expect("the plain replica's root");
        assert_eq!(author.root_at_cut(&cut, &mut s), Ok(want), "A's vote at {f}");
        let fin = FinalCut { cut, root: want, voters: vec![] };
        assert_eq!(author.finalize(&fin, &mut s), Finalized::Agreed);
        assert_eq!(plain.finalize(&fin, &mut ps), Finalized::Agreed);
    }
    s.add(late.clone());
    author.advance(Frame(58), &mut s);
    assert!((ball_x(&author) - 0.52).abs() < 1e-4, "the preview from 6 to 57: {}", ball_x(&author));
    let records = author.view().activations.len();
    // S3 voids B's edit as the cut at 56 goes final without it, and reports the change.
    s.entries.retain(|_, es| {
        es.retain(|e| e.id() != late.id());
        !es.is_empty()
    });
    s.changed = Some(Frame(50));
    plain.advance(Frame(58), &mut ps);
    let cut = cut_at(&mine, 7, 56);
    let want = plain.root_at_cut(&cut, &mut ps).expect("the plain replica's root");
    let fin = FinalCut { cut, root: want, voters: vec![] };
    assert_eq!(author.finalize(&fin, &mut s), Finalized::Agreed, "my root is the old code's state");
    assert_eq!(plain.finalize(&fin, &mut ps), Finalized::Agreed);
    author.advance(Frame(70), &mut s);
    plain.advance(Frame(70), &mut ps);
    assert_eq!(author.predicted_from(), Some(Frame(57)), "activated again at the end of 56");
    println!("MEASURED the rebase's jump: the ball's x 0.5200 -> {:.4} at 70", ball_x(&author));
    assert!((ball_x(&author) - 0.10).abs() < 1e-4, "the mover from 60, on the tag at 60: {}", ball_x(&author));
    assert!(ball_x(&plain).abs() < 1e-9, "the old code moves nothing");
    assert_eq!(author.view().activations.len(), records, "no second record of the activation");
    let cut = cut_at(&mine, 8, 64);
    let want = plain.root_at_cut(&cut, &mut ps).expect("the plain replica's root");
    assert_eq!(author.root_at_cut(&cut, &mut s), Ok(want), "A's vote at 64 is still the old code's state");
    assert_eq!((author.faults(), plain.faults()), (0, 0));
}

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
        assert_eq!((author.predicted_from(), author.vote_holds()), (None, vec![]), "at {f}");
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
    world.set_member(keys.key(0), perm::EDIT);
    world.set_member(keys.key(1), perm::EDIT);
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
        let want = plain.root_at_cut(&cut, &mut ps).expect("the plain replica's root");
        plain.finalize(&FinalCut { cut: cut.clone(), root: want, voters: vec![] }, &mut ps);
        let p = ms(t);
        let t = std::time::Instant::now();
        author.advance(Frame(f + 4), &mut s);
        let mine_root = author.root_at_cut(&cut, &mut s);
        author.finalize(&FinalCut { cut, root: want, voters: vec![] }, &mut s);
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
/// A's first step of 20 left the ball where the preview put it. Once the cut at 24 is final, the check compares that
/// with the old code's history, which finalize's own re-step took, and counts a correction: A saw a state the final
/// history doesn't have (@world-model). A plain replica checks nothing of A's.
#[test]
fn under_a_prediction_the_author_s_check_compares_with_the_old_code_s_history() {
    let keys = keys();
    let mut a = EntryBuilder::new(&keys, 0);
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDIT);
    let push = pe_world::Input::Push { object: oid(BALL), impulse: [0.0, 0.2, 0.0], at: None };
    let mine =
        [commit(&mut a, 5), edit(&mut a, 6, tag_ball()), a.next(Class::Input, Frame(20), Bytes::from(push.encode()))];
    let (mut s, mut ps) = (Source::default(), Source::default());
    for e in &mine {
        s.add(e.clone());
        ps.add(e.clone());
    }
    let mut plain = replica_for(world.clone(), None);
    let mut author = replica_for(world, Some(keys.key(0)));
    for f in [8, 16, 24, 32] {
        author.advance(Frame(f + 4), &mut s);
        plain.advance(Frame(f + 4), &mut ps);
        let cut = cut_at(&mine, f / K, f);
        let want = plain.root_at_cut(&cut, &mut ps).expect("the plain replica's root");
        assert_eq!(author.root_at_cut(&cut, &mut s), Ok(want), "A's vote at {f}");
        let fin = FinalCut { cut, root: want, voters: vec![] };
        assert_eq!(author.finalize(&fin, &mut s), Finalized::Agreed);
        assert_eq!(plain.finalize(&fin, &mut ps), Finalized::Agreed);
    }
    assert_eq!(author.predicted_from(), Some(Frame(6)), "still predicting");
    let checks = author.interaction_checks();
    assert_eq!((checks.judged, checks.corrected), (1, 1), "the push at 20, judged against the old code: {checks:?}");
    assert_eq!(checks.recent.iter().map(|c| c.frame).collect::<Vec<_>>(), [Frame(20)]);
    assert_eq!(plain.interaction_checks().judged, 0, "not the plain replica's interaction");
}

/// E3 leaves a scripted world as it was: its scripts may read the `BodyState` rows a root writes between cuts, so a
/// re-step of a world with modules still takes its grid roots (diverge-eng/resolve-e3-design.md, option (ii)).
#[test]
fn a_scripted_world_s_re_steps_still_take_their_roots() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut world = floor_and_ball();
    world.set_member(keys.key(1), perm::EDIT);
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
    assert!(c.roots_replayed >= 1, "the re-step took the root at 32 and 40: {c:?}");
    assert!(r.live_root(Frame(32)).is_some() && r.live_root(Frame(40)).is_some());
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
    world.set_member(keys.key(1), perm::EDIT);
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
    for f in (K..=48).step_by(K as usize) {
        r.advance(Frame(f), s);
        let cut = cut_at(&[], f / K, f);
        let root = r.root_at_cut(&cut, s).expect("a root");
        assert_eq!(r.finalize(&FinalCut { cut, root, voters: vec![] }, s), Finalized::Agreed);
    }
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
    for f in (K..=48).step_by(K as usize) {
        r.advance(Frame(f), &mut s);
        let cut = cut_at(&entries, f / K, f);
        let root = r.root_at_cut(&cut, &mut s).expect("a root");
        assert_eq!(r.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    }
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
    for f in (K..=48).step_by(K as usize) {
        r.advance(Frame(f), &mut s);
        let cut = cut_at(&[], f / K, f);
        let root = r.root_at_cut(&cut, &mut s).expect("a root");
        assert_eq!(r.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    }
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
    let entries = [on_time.clone()];
    for f in (K..=48).step_by(K as usize) {
        r.advance(Frame(f), &mut s);
        read(&r, &mut acts);
        let cut = cut_at(&entries, f / K, f);
        let root = r.root_at_cut(&cut, &mut s).expect("a root");
        assert_eq!(r.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    }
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

/// The held start's hold (S2 v1.7 `vote_holds`, agreed with @diverge-eng): a machine whose runner lacks an active
/// row's module holds its votes from the row's activation, and steps on without it. When the module arrives it steps
/// again from the activation, so its roots are the ones a machine that held it all along computes, and only once
/// that replay has passed its present does the hold clear. The replay is this machine's own lateness: no fault.
#[test]
fn a_module_that_arrives_late_holds_votes_then_replays_from_its_activation() {
    let have = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let late_runner = LateMover { have: have.clone(), inner: Mover { holds: MODULE, reads_state: false } };
    let (mut s_late, mut s_full) = (Source::default(), Source::default());
    let mut late = replica_of(scripted()).with_runner(Box::new(late_runner));
    let mut full = replica_of(scripted()).with_runner(mover());
    late.advance(Frame(20), &mut s_late);
    full.advance(Frame(20), &mut s_full);
    let h = activation(&late);
    assert_eq!(late.vote_holds(), vec![h], "it lacks the module: no vote from the activation");
    assert!(full.vote_holds().is_empty());
    assert_ne!(roots(&mut late, 16), roots(&mut full, 16), "stepped without the script");
    // The module arrives: the next advance steps again from the activation.
    have.store(true, std::sync::atomic::Ordering::Relaxed);
    late.advance(Frame(40), &mut s_late);
    full.advance(Frame(40), &mut s_full);
    assert_eq!(roots(&mut late, 40), roots(&mut full, 40), "the replay from the activation matches");
    assert!((ball_x(&late) - ball_x(&full)).abs() < 1e-12);
    assert!(late.vote_holds().is_empty(), "replayed past its present: the hold clears");
    assert_eq!(late.faults(), 0, "its own lateness, never a fault");
}

/// An import resets the holds to what the imported state requires (divergence.md 4.2, @diverge-eng's 3): a machine
/// that lacks the module and imports a cut past the activation holds from the cut's frame, never from the activation
/// below it, which no vote of its could ever pass again.
#[test]
fn an_import_past_an_activation_holds_from_the_cut_not_below_it() {
    let mut s = Source::default();
    let mut good = replica_of(scripted()).with_runner(mover());
    good.advance(Frame(32), &mut s);
    let import = full_import(&mut good, &mut s, &cut_at(&[], 4, 32));
    let lacking = Mover { holds: Hash([4; 32]), reads_state: false };
    let mut bad = replica_of(scripted()).with_runner(Box::new(lacking));
    bad.advance(Frame(20), &mut s);
    assert_eq!(bad.vote_holds(), vec![activation(&bad)]);
    assert_eq!(bad.import_at_cut(&GroupSel::Domain, import.clone(), &mut s), Ok(import.target_root));
    assert_eq!(bad.vote_holds(), vec![Frame(32)], "from the import's cut");
    bad.advance(Frame(40), &mut s);
    assert_eq!(bad.vote_holds(), vec![Frame(32)], "still lacking it");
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

/// A script that does nothing observable, whose module arrives when `have` is set.
struct LateIdle {
    have: Arc<std::sync::atomic::AtomicBool>,
}

impl ScriptRunner for LateIdle {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"the test idler, version 1")
    }

    fn holds(&self, module: &Hash) -> bool {
        self.have.load(std::sync::atomic::Ordering::Relaxed) && *module == MODULE
    }

    fn module(&self, module: &Hash) -> Option<Bytes> {
        self.holds(module).then(|| Bytes::from_static(b"idler"))
    }

    fn run_stage(&mut self, _: Stage, scripts: &[ScriptRow], _: &mut SimStore, _: &StageWorld<'_>) -> StageOutcome {
        if self.have.load(std::sync::atomic::Ordering::Relaxed) {
            return StageOutcome::default();
        }
        StageOutcome { missing: scripts.iter().map(|s| s.asset).collect(), ..StageOutcome::default() }
    }
}

/// @diverge-eng's F1: a module that arrives only after the floor passed the frames stepped without it, for a script
/// that did nothing observable there, so every final cut agreed and nothing repairs. The floor is a final cut this
/// machine agreed with, so its state there is right: the replay starts at the floor, and the hold clears.
#[test]
fn a_module_that_arrives_after_the_floor_passed_its_frames_replays_from_the_floor() {
    let have = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut s = Source::default();
    let mut good = replica_of(scripted()).with_runner(Box::new(LateIdle { have: Arc::new(true.into()) }));
    let mut late = replica_of(scripted()).with_runner(Box::new(LateIdle { have: have.clone() }));
    good.advance(Frame(40), &mut s);
    late.advance(Frame(40), &mut s);
    for (h, f) in [(1, 16), (2, 32)] {
        let root = good.live_root(Frame(f)).expect("good's root");
        let fc = FinalCut { cut: cut_at(&[], h, f), root, voters: vec![] };
        assert_eq!(late.finalize(&fc, &mut s), pe_seams::Finalized::Agreed, "nothing observable ran at {f}");
    }
    assert_eq!(late.vote_holds(), vec![Frame(32)], "lacking it, from the floor");
    have.store(true, std::sync::atomic::Ordering::Relaxed);
    late.advance(Frame(48), &mut s);
    good.advance(Frame(48), &mut s);
    assert!(late.vote_holds().is_empty(), "replayed from the floor: the hold clears");
    let from_32 = |r: &mut ReplicaImpl<PeWorld>| roots(r, 48).into_iter().filter(|x| x.0 >= 32).collect::<Vec<_>>();
    assert_eq!(from_32(&mut late), from_32(&mut good), "the floor's history on, as the good machine's");
    assert_eq!(late.script_counts().module_replays, 1);
    assert_eq!(late.faults(), 0);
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
    for f in (K..=48).step_by(K as usize) {
        r.advance(Frame(f), &mut s);
        let cut = cut_at(&[], f / K, f);
        let root = r.root_at_cut(&cut, &mut s).expect("a root");
        assert_eq!(r.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    }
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
