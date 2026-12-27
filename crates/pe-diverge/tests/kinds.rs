//! M1's "What the hash covers", repair half (@item:primordial-engine/m1-test-a-divergence-in-each-hashed-kind-is-foun),
//! on M2 F6's frame signatures: a divergence in each hashed kind `pe_world::test_util` can damage is found as a desync
//! and repaired, on the real pe-world replica (`ReplicaImpl<PeWorld>`).
//!
//! - Rung 1 (step 1, "check myself"): the victim's live world is damaged once, after a signature frame in step. The
//!   next signature frame finds it, and the victim's recheck from its kept state re-runs the honest state with nothing
//!   fetched.
//! - Rung 2 (step 2, the odd one out): the victim starts from a damaged world, so no recheck can cure it. Nobody is in
//!   step with it and the other two are, so it takes their world: a signed image pulled whole (the tree-walk diff that
//!   would fetch only the damaged leaf is a follow-up within M2), based as a re-run job that swaps in.
//!
//! - `BodyState`: the replica rewrites every `BodyState` row from its physics world right before it takes each root
//!   (pe-replica's `take_root`), so a damaged row never reaches a root and there is nothing to repair. That is
//!   asserted instead.
//! - The physics world (@item:primordial-engine/m1-follow-up-a-physics-world-divergence-is-repai): a body's velocity
//!   is damaged in the replica's own physics world (pe-replica's `test-util` hook `damage_body`), and both rungs cure
//!   it. Rung 2's image brings the honest physics image, which the job builds its physics world from.
//!
//! Agreement is a stand-in: each member's frame signatures (`sig_points_due`, as pe-app signs them: below its rollback
//! floor, re-signed after a swap) are compared pair by pair once all three have signed a frame, giving pe-agree's pair
//! states (in step, or desynced from a frame with the last frame in step). Only a newer frame moves a pair. The driver
//! is pe-app's, played here: a self-test (all pass), and a world taken as a history fetch (ask, serve with `hold_at`,
//! accept as history, the job's swap told back).

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::msg::Msg;
use pe_diverge::{Action, Config, Diverge, ImageEvent, ImageRefusal};
use pe_replica::logic::{ScriptRow, ScriptRunner, StageOutcome, StageWorld};
use pe_replica::mock::MockClock;
use pe_replica::world::{
    BodyRow, BodyStateRow, ClaimRow, Effects, HandRow, LogicFx, PhysicsPart, PhysicsSettings, SavedBodies, Unbuildable,
};
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl, WorldModel};
use pe_seams::{
    Activation, ChainHead, ChainId, CutImport, DomainId, EntrySource, Frame, FrameClock, Hash, HostTime, ImportError,
    LeafKey, LineId, MemberKey, ObjectId, Outcome, PairState, PairView, Pos, Replica, SignedEntry, SimRate, Stage,
    Tree, ViewObject,
};
use pe_sim::{SimStore, Transform};
use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
use pe_world::test_util::{Kind, divergence, five_kinds};
use pe_world::{GENESIS, RowsOf, World};

const VICTIM: usize = 2;
const CUT_EVERY: u64 = 8;
/// The frame signatures' interval (a world setting; 2 s by default): every 24 frames, so the rows are short.
const SIG_EVERY: u64 = 24;

/// A runner that holds every module and runs nothing: `five_kinds`' module is not real wasm, and these tests are about
/// hashed state, not scripts. Every member runs the same one, so the logic stages change nothing anywhere.
struct InertRunner;

impl ScriptRunner for InertRunner {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"pe-diverge kinds.rs inert runner")
    }
    fn holds(&self, _module: &Hash) -> bool {
        true
    }
    fn module(&self, _module: &Hash) -> Option<Bytes> {
        None
    }
    fn fork_runner(&self) -> Option<Box<dyn ScriptRunner>> {
        Some(Box::new(InertRunner))
    }
    fn run_stage(
        &mut self,
        _stage: Stage,
        _scripts: &[ScriptRow],
        _store: &mut SimStore,
        _world: &StageWorld<'_>,
    ) -> StageOutcome {
        StageOutcome::default()
    }
}

/// `PeWorld`, damaged once in the live history: at the end of frame `at`, `divergence(kind)` damages the world. The plan
/// is shared and taken when it fires, so a replay of that frame (which restores a saved state and steps again) does not
/// damage it again: a transient fault.
#[derive(Clone)]
struct Faulty {
    inner: PeWorld,
    plan: Arc<Mutex<Option<(Frame, Kind)>>>,
    /// When the plan fired: the leaf it damaged, and whether the world's own root moved.
    damaged: Arc<Mutex<Option<(LeafKey, bool)>>>,
}

impl WorldModel for Faulty {
    type Saved = World;

    fn domain(&self) -> DomainId {
        self.inner.domain()
    }
    fn phase(entry: &SignedEntry) -> pe_replica::Phase {
        <PeWorld as WorldModel>::phase(entry)
    }
    fn apply(&mut self, frame: Frame, entry: &SignedEntry) -> (Outcome, Effects) {
        self.inner.apply(frame, entry)
    }
    fn asks_physics(&self, frame: Frame, entry: &SignedEntry) -> Option<pe_world::arrive::ArrivalAsk> {
        self.inner.asks_physics(frame, entry)
    }
    fn physics_said(&mut self, found: Option<usize>) {
        self.inner.physics_said(found);
    }
    fn end_frame(&mut self, frame: Frame) -> Vec<Activation> {
        let acts = self.inner.end_frame(frame);
        let mut plan = self.plan.lock().unwrap();
        if let Some((at, kind)) = *plan
            && at == frame
        {
            *plan = None;
            let before = self.inner.world().root();
            let leaf = divergence(self.inner.world_mut(), kind);
            let moved = self.inner.world().root() != before;
            *self.damaged.lock().unwrap() = leaf.map(|l| (l, moved));
        }
        acts
    }
    fn scripted(&self) -> bool {
        self.inner.scripted()
    }
    fn report_touches(&mut self, on: bool) {
        self.inner.report_touches(on)
    }
    fn set_elsewhere(&mut self, said: Option<std::sync::Arc<pe_replica::logic::Elsewhere>>) {
        self.inner.set_elsewhere(said)
    }
    fn scripts_miss_nothing(&mut self) {
        self.inner.scripts_miss_nothing();
    }
    fn logic_stage(&mut self, frame: Frame, stage: Stage, runner: &mut dyn ScriptRunner) -> LogicFx {
        self.inner.logic_stage(frame, stage, runner)
    }
    fn view_objects(&self) -> Vec<ViewObject> {
        self.inner.view_objects()
    }
    fn snapshot(&self, final_frame: Frame) -> Option<Arc<dyn Any + Send + Sync>> {
        self.inner.snapshot(final_frame)
    }
    fn snapshot_of(saved: &World, final_frame: Frame) -> Option<Arc<dyn Any + Send + Sync>> {
        <PeWorld as WorldModel>::snapshot_of(saved, final_frame)
    }
    fn saved_any(saved: &World) -> Option<Arc<dyn Any + Send + Sync>> {
        <PeWorld as WorldModel>::saved_any(saved)
    }
    fn body(&self, id: ObjectId) -> Result<Option<BodyRow>, Unbuildable> {
        self.inner.body(id)
    }
    fn physical(&self) -> Vec<ObjectId> {
        self.inner.physical()
    }
    fn hands(&self) -> Vec<HandRow> {
        self.inner.hands()
    }
    fn claims(&self) -> Vec<ClaimRow> {
        self.inner.claims()
    }
    fn settings(&self) -> PhysicsSettings {
        self.inner.settings()
    }
    fn write_poses(&mut self, poses: &[(ObjectId, Pos, [f32; 4])]) -> Vec<ObjectId> {
        self.inner.write_poses(poses)
    }
    fn maintain_transforms(&mut self) -> u32 {
        self.inner.maintain_transforms()
    }
    fn write_physics(&mut self, rows: &[(ObjectId, BodyStateRow)], physics: &PhysicsPart) {
        self.inner.write_physics(rows, physics)
    }
    fn write_physics_since(
        &mut self,
        last: &World,
        rows: &[(ObjectId, Option<BodyStateRow>)],
        physics: &PhysicsPart,
        bodies: &dyn SavedBodies,
    ) -> bool {
        self.inner.write_physics_since(last, rows, physics, bodies)
    }
    fn take_kept_check(&self) -> (u64, u64) {
        self.inner.take_kept_check()
    }
    fn write_motion(&mut self, rows: &[(ObjectId, BodyStateRow)], at: Frame) {
        self.inner.write_motion(rows, at)
    }
    fn write_motion_of(&mut self, rows: &[(ObjectId, Option<BodyStateRow>)], at: Frame) {
        self.inner.write_motion_of(rows, at)
    }
    fn motion_is(&self, rows: &[(ObjectId, BodyStateRow)]) -> bool {
        self.inner.motion_is(rows)
    }
    fn motion_row_is(&self, id: ObjectId, row: Option<BodyStateRow>) -> bool {
        self.inner.motion_row_is(id, row)
    }
    fn motion_rows_after(&self, after: Option<ObjectId>, most: usize) -> Vec<ObjectId> {
        self.inner.motion_rows_after(after, most)
    }
    fn motion_at(&self) -> Option<Frame> {
        self.inner.motion_at()
    }
    fn rows_of(&self) -> Option<&RowsOf> {
        self.inner.rows_of()
    }
    fn note_rows(&mut self, of: Option<RowsOf>) {
        self.inner.note_rows(of)
    }
    fn brought_back(&self) -> Arc<BTreeSet<ObjectId>> {
        self.inner.brought_back()
    }
    fn note_brought_back(&mut self, ids: Arc<BTreeSet<ObjectId>>) {
        self.inner.note_brought_back(ids)
    }
    fn forget_rows_of(saved: &mut World, keep: &dyn Fn(&RowsOf) -> bool) {
        PeWorld::forget_rows_of(saved, keep)
    }
    fn root(&self) -> Hash {
        self.inner.root()
    }
    fn root_anew(&self) -> Hash {
        self.inner.root_anew()
    }
    fn save(&self) -> World {
        self.inner.save()
    }
    fn restore(&mut self, saved: &World) {
        self.inner.restore(saved)
    }
    fn tree<'a>(&'a self, saved: &'a World) -> Box<dyn Tree + 'a> {
        self.inner.tree(saved)
    }
    fn own_tree(&self, saved: World) -> pe_replica::world::OwnedTree {
        self.inner.own_tree(saved)
    }
    fn empty(&self) -> World {
        self.inner.empty()
    }
    fn import(&self, saved: &World, import: &CutImport) -> Result<World, ImportError> {
        self.inner.import(saved, import)
    }
}

/// No entries: the worlds step empty frames, every frame settled as soon as it is stepped.
#[derive(Default)]
struct Source {
    h: Frame,
}

impl EntrySource for Source {
    fn entries_at(&self, _frame: Frame) -> Option<&[SignedEntry]> {
        Some(&[])
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
    fn horizon(&self) -> Option<Frame> {
        Some(self.h)
    }
    fn entries_past(&self, _heads: &[ChainHead], _below: Frame) -> Option<Vec<(ChainId, u64, Frame)>> {
        Some(Vec::new())
    }
}

fn clock() -> MockClock {
    MockClock { rate: SimRate::DEFAULT, start: HostTime(0) }
}

fn key(i: usize) -> MemberKey {
    MemberKey(Hash::of("kinds.member", &[i as u8]).0)
}

/// A world being taken for pe-diverge, as pe-app's history fetch does it: the members left to ask, the floor, and the
/// replica's history swaps when it started.
struct Taking {
    from: Vec<MemberKey>,
    /// The one asked last.
    donor: Option<MemberKey>,
    at_least: Option<Frame>,
    swaps: u64,
}

struct Peer {
    key: MemberKey,
    d: Diverge,
    r: ReplicaImpl<Faulty>,
    src: Source,
    actions: Vec<Action>,
    /// Repair-lane messages this peer sent.
    sent: Vec<Msg>,
    events: Vec<ImageEvent>,
    taking: Option<Taking>,
    damaged: Arc<Mutex<Option<(LeafKey, bool)>>>,
}

impl Peer {
    fn new(i: usize, world: World, plan: Option<(Frame, Kind)>) -> Peer {
        let rate = SimRate::DEFAULT;
        let mut config = ReplicaConfig::new(rate, Duration::from_millis(133), Arc::new(clock()));
        config.cut_every = CUT_EVERY;
        config.sig_every = SIG_EVERY;
        let damaged = Arc::new(Mutex::new(None));
        let w = Faulty {
            inner: PeWorld::new(world, DomainId(0)),
            plan: Arc::new(Mutex::new(plan)),
            damaged: damaged.clone(),
        };
        let r = ReplicaImpl::new(w, config)
            .expect("a replica")
            .with_runner(Box::new(InertRunner))
            .with_reruns()
            .with_swaps(15);
        let mut d = Diverge::new(key(i), Config::default());
        d.set_members(&[key(0), key(1), key(2)]);
        d.set_line(LineId::origin());
        Peer {
            key: key(i),
            d,
            r,
            src: Source::default(),
            actions: Vec::new(),
            sent: Vec::new(),
            events: Vec::new(),
            taking: None,
            damaged,
        }
    }

    fn bundles(&self) -> Vec<pe_diverge::FaultBundle> {
        self.actions
            .iter()
            .filter_map(|a| match a {
                Action::WriteBundle(b) => Some((**b).clone()),
                _ => None,
            })
            .collect()
    }

    /// Ask the next member of the world being taken, at or below this member's frame.
    fn ask_next(&mut self, now: HostTime) -> bool {
        let Some(t) = self.taking.as_mut() else { return false };
        if t.from.is_empty() {
            self.taking = None;
            self.d.world_taken(None, now);
            return false;
        }
        let donor = t.from.remove(0);
        t.donor = Some(donor);
        let at_least = t.at_least;
        self.d.ask_image(donor, LineId::origin(), self.r.frame(), at_least, now);
        true
    }
}

struct Net {
    peers: Vec<Peer>,
    frame: u64,
    /// The stand-in's pair states, the lower key first, and each pair's last frame in step.
    pairs: BTreeMap<(MemberKey, MemberKey), PairState>,
    last_in_step: BTreeMap<(MemberKey, MemberKey), Frame>,
    /// Each member's signed roots by frame (a re-signing replaces one), and the newest frame compared.
    signed: Vec<BTreeMap<Frame, Hash>>,
    /// Each member's re-signings: a frame it signed again with another root (a swap changed its state there).
    resigned: Vec<Vec<(Frame, Hash, Hash)>>,
    compared: Option<Frame>,
}

/// The leaves whose records were sent: here only ever to the victim.
fn fetched(net: &Net) -> Vec<LeafKey> {
    let keys = |m: &Msg| match m {
        Msg::RecordReply { records, large, .. } => {
            records.iter().map(|r| r.key).chain(large.iter().map(|l| l.key)).collect()
        }
        _ => Vec::new(),
    };
    net.peers.iter().flat_map(|p| &p.sent).flat_map(keys).collect()
}

impl Net {
    /// Three members on `fixture()`; the victim's world comes from `victim_world`, and its live history is
    /// damaged by `plan`.
    fn new(victim_world: World, plan: Option<(Frame, Kind)>) -> Net {
        Net::with(fixture, victim_world, plan)
    }

    /// As [`Net::new`], with the honest members' worlds from `honest`, each with a blob store of its own.
    fn with(honest: fn() -> World, victim_world: World, plan: Option<(Frame, Kind)>) -> Net {
        let peers = (0..3)
            .map(|i| if i == VICTIM { Peer::new(i, victim_world.clone(), plan) } else { Peer::new(i, honest(), None) })
            .collect();
        Net {
            peers,
            frame: 0,
            pairs: BTreeMap::new(),
            last_in_step: BTreeMap::new(),
            signed: vec![BTreeMap::new(); 3],
            resigned: vec![Vec::new(); 3],
            compared: None,
        }
    }

    fn now(&self) -> HostTime {
        clock().host_time_of(Frame(self.frame))
    }

    /// The signatures' stand-in at `at`: each pair of members whose signed roots there are equal is in step; unequal,
    /// it is desynced from the first such frame until a later one matches.
    fn compare(&mut self, at: Frame) {
        let roots: Vec<Option<Hash>> = self.signed.iter().map(|s| s.get(&at).copied()).collect();
        for i in 0..self.peers.len() {
            for j in i + 1..self.peers.len() {
                let (Some(ri), Some(rj)) = (roots[i], roots[j]) else { continue };
                let (ki, kj) = (self.peers[i].key, self.peers[j].key);
                let (k, roots) = if ki < kj { ((ki, kj), [ri, rj]) } else { ((kj, ki), [rj, ri]) };
                let state = if ri == rj {
                    self.last_in_step.insert(k, at);
                    PairState::InStep { at }
                } else {
                    match self.pairs.get(&k) {
                        Some(s @ PairState::Desynced { .. }) => *s,
                        _ => PairState::Desynced { since: at, roots, last_in_step: self.last_in_step.get(&k).copied() },
                    }
                };
                self.pairs.insert(k, state);
            }
        }
    }

    fn views(&self) -> Vec<PairView> {
        self.pairs.iter().map(|((a, b), state)| PairView { a: *a, b: *b, state: *state }).collect()
    }

    fn step(&mut self) {
        self.frame += 1;
        let f = Frame(self.frame);
        for p in &mut self.peers {
            p.src.h = f;
            p.r.advance(f, &mut p.src);
        }
        // Each member signs what is due; a frame all three have signed, newer than the last compared, is compared.
        for (i, p) in self.peers.iter_mut().enumerate() {
            for pt in pe_seams::Replica::sig_points_due(&mut p.r, Some(f), 64, &p.src) {
                if let Some(old) = self.signed[i].insert(pt.frame, pt.root)
                    && old != pt.root
                {
                    self.resigned[i].push((pt.frame, old, pt.root));
                }
            }
        }
        let due: Vec<Frame> = (self.signed[0].keys())
            .filter(|g| self.compared.is_none_or(|c| **g > c) && self.signed.iter().all(|s| s.contains_key(g)))
            .copied()
            .collect();
        for g in due {
            self.compare(g);
            self.compared = Some(g);
        }
        let (now, views) = (self.now(), self.views());
        for p in &mut self.peers {
            // A world taken is in once its job swapped.
            if let Some(t) = &p.taking
                && pe_seams::Replica::rerun_status(&p.r).history_swaps > t.swaps
            {
                let donor = t.donor;
                p.taking = None;
                p.d.world_taken(donor, now);
            }
            p.d.on_pairs(&views, now);
        }
        self.deliver();
    }

    fn run(&mut self, frames: u64) {
        for _ in 0..frames {
            self.step();
        }
    }

    /// Each peer's tick and actions, played as pe-app does, and the repair lane delivered until it is quiet.
    fn deliver(&mut self) {
        let now = self.now();
        let index = |peers: &[Peer], k: &MemberKey| peers.iter().position(|p| p.key == *k).unwrap();
        for _ in 0..256 {
            let mut batch = Vec::new();
            for p in self.peers.iter_mut() {
                for o in p.d.tick(now, &clock(), &mut p.r, &mut p.src) {
                    if let Ok(m) = Msg::decode(&o.bytes) {
                        p.sent.push(m);
                    }
                    batch.push((p.key, o));
                }
                p.d.events();
                for a in p.d.actions() {
                    match &a {
                        Action::RunSelfTest { .. } => p.d.self_test_done(false, now),
                        Action::TakeWorld { from, at_least } => {
                            let swaps = pe_seams::Replica::rerun_status(&p.r).history_swaps;
                            p.taking = Some(Taking { from: from.clone(), donor: None, at_least: *at_least, swaps });
                            p.ask_next(now);
                        }
                        Action::WriteBundle(_) => {}
                    }
                    p.actions.push(a);
                }
                Self::drive_images(p, now);
            }
            if batch.is_empty() {
                break;
            }
            for (from, o) in batch {
                let ti = index(&self.peers, &o.to);
                let p = &mut self.peers[ti];
                let _ = p.d.receive(from, &o.bytes, &mut p.r, &mut p.src, now, &clock());
                Self::drive_images(p, now);
            }
        }
        for p in &mut self.peers {
            p.d.events();
            p.actions.extend(p.d.actions());
        }
    }

    /// pe-app's image driver for one peer: a donor answers each ask with `hold_at` (a stand-in signature, each head
    /// with a stand-in nonce), and a taker accepts each offer as a history fetch, or asks the next member.
    fn drive_images(p: &mut Peer, now: HostTime) {
        for ev in p.d.image_events() {
            match &ev {
                ImageEvent::Asked { asker, at_or_below, at_least, .. } => {
                    match p.r.hold_at(*at_or_below, &p.src).filter(|(f, _, _)| at_least.is_none_or(|l| *f >= l)) {
                        Some((frame, root, heads)) => {
                            let with = heads.iter().map(|h| (*h, [0; 32])).collect();
                            p.d.serve_image(*asker, frame, root, vec![9; 64], with, &mut p.r);
                        }
                        None => p.d.refuse_image(*asker, ImageRefusal::NotHeld),
                    }
                }
                ImageEvent::Offered { donor, .. } => p.d.accept_history(*donor, &mut p.r, now),
                ImageEvent::Refused { .. }
                | ImageEvent::ImportFailed { .. }
                | ImageEvent::Lost { .. }
                | ImageEvent::Overtaken { .. } => {
                    p.ask_next(now);
                }
                ImageEvent::Imported { .. }
                | ImageEvent::JoinerWaits { .. }
                | ImageEvent::Entered { .. }
                | ImageEvent::Witness { .. } => {}
            }
            p.events.push(ev);
        }
    }

    fn roots(&self) -> Vec<Hash> {
        self.peers.iter().map(|p| p.r.world().inner.world().root()).collect()
    }

    fn converged(&self) -> bool {
        let r = self.roots();
        r.iter().all(|x| *x == r[0])
    }

    /// Every pair compared in step at the newest signature frame.
    fn in_step(&self) -> bool {
        self.pairs.values().all(|s| matches!(s, PairState::InStep { .. }))
    }
}

/// A falling ball, so the physics writes a `BodyState` row the live damage can find.
const BALL: u128 = 0xba11;

/// `five_kinds()` plus [`BALL`].
fn fixture() -> World {
    let mut w = five_kinds();
    let id = ObjectId::from_u128(BALL);
    w.create(id, None, MemberKey([1; 32]), GENESIS).expect("fresh id");
    w.insert(id, Transform::at(Pos::ORIGIN)).expect("live object");
    w.insert(id, RigidBody { kind: body_kind::DYNAMIC, gravity_scale: 1.0, ..RigidBody::STATIC_DEFAULT })
        .expect("live object");
    w.insert(
        id,
        Collider {
            kind: shape_kind::SPHERE,
            density: 800.0,
            own_density: 1,
            size: [0.25, 0.0, 0.0],
            ..Collider::default()
        },
    )
    .expect("live object");
    w
}

/// The kinds a repair must cure: every kind but `BodyState` (module doc), each one the fixture holds something of
/// (checked, so a fixture change can't silently skip one).
fn kinds() -> Vec<Kind> {
    Kind::ALL
        .into_iter()
        .filter(|k| *k != Kind::BodyState)
        .inspect(|k| assert!(divergence(&mut fixture(), *k).is_some(), "the fixture has nothing of {k:?}"))
        .collect()
}

#[test]
fn each_kind_damaged_after_a_frame_in_step_is_cured_by_rung_1() {
    for kind in kinds() {
        // Signature frame 0 is in step; the damage lands at the end of frame 18 (before the fixture's cooldown ends at
        // 30), and frame 24 finds it.
        let mut net = Net::new(fixture(), Some((Frame(18), kind)));
        net.run(16);
        assert!(net.converged() && net.in_step(), "{kind:?}: diverged before the damage");
        net.run(3);
        let damaged = *net.peers[VICTIM].damaged.lock().unwrap();
        assert!(damaged.is_some_and(|(_, moved)| moved), "{kind:?}: no damage, or it didn't move the world's root");
        assert!(!net.converged(), "{kind:?}: the damage didn't move the victim's root");
        net.run(150);
        let v = &net.peers[VICTIM];
        let c = v.d.counters().clone();
        assert_eq!((c.episodes, c.episodes_ended, c.rechecks_changed), (1, 1, 1), "{kind:?}: {c:?}");
        assert_eq!(c.cured_by_rung[..2], [1, 0], "{kind:?}: {c:?}");
        assert!(fetched(&net).is_empty(), "{kind:?}: rung 1 fetched {:?}", fetched(&net));
        assert!(v.bundles().is_empty(), "{kind:?}: a rung-1 cure writes no bundle");
        assert!(net.converged() && net.in_step(), "{kind:?}: not converged after rung 1");
        assert!(!v.d.is_repairing(), "{kind:?}");
        for (i, p) in net.peers.iter().enumerate() {
            let c = p.d.counters();
            assert_eq!(c.takes, 0, "{kind:?}: member {i} took a world");
        }
        // The recheck's swap re-signed the desynced frame with the root the others signed there (@engine-architect's
        // re-signing; the episode ended on a newer frame in step, not on this).
        let honest = net.signed[0].get(&Frame(24)).copied();
        assert!(
            net.resigned[VICTIM].iter().any(|(f, _, new)| *f == Frame(24) && Some(*new) == honest),
            "{kind:?}: frame 24 re-signed with the others' root: {:?}",
            net.resigned[VICTIM]
        );
        assert!(net.resigned[0].is_empty() && net.resigned[1].is_empty(), "{kind:?}: an honest member re-signed");
    }
}

#[test]
fn each_kind_damaged_from_the_start_is_cured_by_rung_2_taking_the_others_world() {
    for kind in kinds() {
        let mut w = fixture();
        let leaf = divergence(&mut w, kind).expect("checked by kinds()");
        let mut net = Net::new(w, None);
        assert!(!net.converged(), "{kind:?}: the damage didn't move the victim's root");
        net.run(200);
        let v = &net.peers[VICTIM];
        let c = v.d.counters().clone();
        assert_eq!((c.episodes, c.takes, c.self_checks), (1, 1, 0), "{kind:?}: the odd one out, no prompt: {c:?}");
        assert_eq!(c.cured_by_rung[..2], [0, 1], "{kind:?}: {c:?}");
        // An image carries only what differs from my own world at its frame. The fixture's cooldown ends at frame 30, and
        // a push counts for a second: both are over before the image's frame, and the damaged leaf is the same in both.
        if !matches!(kind, Kind::Cooldown | Kind::PushWindow) {
            assert!(fetched(&net).contains(&leaf), "{kind:?}: the image carries the damaged leaf: {:?}", fetched(&net));
        }
        let b = v.bundles().pop().unwrap_or_else(|| panic!("{kind:?}: a rung-2 cure writes a bundle"));
        assert_eq!(b.rung, 2, "{kind:?}");
        assert!(net.converged() && net.in_step(), "{kind:?}: not converged after rung 2");
        assert!(!v.d.is_repairing(), "{kind:?}");
        for (i, p) in net.peers.iter().enumerate() {
            if i != VICTIM {
                let c = p.d.counters();
                assert_eq!((c.takes, c.cured_by_rung[1]), (0, 0), "{kind:?}: honest member {i} took a world");
            }
        }
    }
}

#[test]
fn a_damaged_body_state_row_never_reaches_a_root() {
    // Live, after a frame in step: the physics' own row replaces it before the next root.
    let mut net = Net::new(fixture(), Some((Frame(30), Kind::BodyState)));
    net.run(80);
    let damaged = *net.peers[VICTIM].damaged.lock().unwrap();
    // The damage was real: it moved the world's own root, and only the replica's rewrite keeps it out of the roots.
    assert_eq!(damaged, Some((LeafKey::Placed(ObjectId::from_u128(BALL)), true)), "the live damage hit the ball's row");
    // From the start: the replica's first root (frame 0) is taken after the same rewrite.
    let mut w = fixture();
    let before = w.root();
    assert!(divergence(&mut w, Kind::BodyState).is_some());
    assert_ne!(w.root(), before, "the damage from the start moves the world's own root");
    let mut start = Net::new(w, None);
    assert!(start.converged(), "the first root already has the physics' rows");
    start.run(80);
    for net in [&net, &start] {
        assert!(net.converged() && net.in_step());
        for p in &net.peers {
            let c = p.d.counters();
            assert_eq!((c.desyncs, c.episodes), (0, 0), "{c:?}");
        }
    }
}

/// The ball's velocity off by 1 cm/s along x in the victim's physics world.
const DV: [f32; 3] = [0.01, 0.0, 0.0];

#[test]
fn a_physics_world_divergence_after_a_frame_in_step_is_cured_by_rung_1() {
    let ball = ObjectId::from_u128(BALL);
    let mut net = Net::new(fixture(), None);
    net.run(30);
    assert!(net.converged() && net.in_step());
    // Live, at frame 30: the next roots are taken after the physics writes the ball's rows.
    assert!(net.peers[VICTIM].r.damage_body(ball, DV), "the ball has a moving body");
    net.run(150);
    let v = &net.peers[VICTIM];
    let c = v.d.counters().clone();
    assert_eq!(c.episodes, 1, "the physics damage reached a root: {c:?}");
    assert_eq!(c.cured_by_rung[..2], [1, 0], "{c:?}");
    assert!(fetched(&net).is_empty(), "rung 1 fetched {:?}", fetched(&net));
    assert!(!v.sent.iter().any(|m| matches!(m, Msg::PhysicsRequest { .. })), "rung 1 asked for a physics image");
    assert!(v.bundles().is_empty());
    assert!(net.converged() && net.in_step(), "not converged after rung 1");
    assert!(!v.d.is_repairing());
}

#[test]
fn a_physics_world_divergence_from_the_start_is_cured_by_rung_2_with_the_honest_image() {
    let ball = ObjectId::from_u128(BALL);
    let mut net = Net::new(fixture(), None);
    // From the start: the damage is in the victim's saved state at frame 0 too, so a recheck reproduces it.
    let r = &mut net.peers[VICTIM].r;
    assert!(r.damage_body(ball, DV), "the ball has a moving body");
    r.rekeyframe();
    net.run(200);
    let v = &net.peers[VICTIM];
    let c = v.d.counters().clone();
    assert_eq!((c.episodes, c.takes), (1, 1), "{c:?}");
    assert_eq!(c.cured_by_rung[..2], [0, 1], "{c:?}");
    assert!(fetched(&net).contains(&LeafKey::Placed(ball)), "{:?}", fetched(&net));
    assert!(v.sent.iter().any(|m| matches!(m, Msg::PhysicsRequest { .. })), "no physics image asked for");
    assert!(net.converged() && net.in_step(), "not converged after rung 2");
    assert!(!v.d.is_repairing());
    // It stays cured: the next signature frames stay in step (the physics world itself was replaced, not just the
    // rows).
    let mut net = net;
    net.run(96);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.episodes, 1, "{c:?}");
    assert!(net.in_step());
    for (i, p) in net.peers.iter().enumerate() {
        if i != VICTIM {
            assert_eq!(p.d.counters().takes, 0, "honest member {i} took a world");
        }
    }
}

/// Objects whose `Collider.mesh` names a carried simulation blob (world-model.md 3.4), as a mesh collider's would.
const MESHED: [u128; 2] = [0x3e5, 0x3e6];

/// Mesh `i`'s bytes: `len` of them, distinct for each mesh.
fn mesh_bytes(i: usize, len: usize) -> Vec<u8> {
    (0..len).map(|k| (k as u8).wrapping_mul(31).wrapping_add(7 + 64 * i as u8)).collect()
}

/// `fixture()` plus the first `n` [`MESHED`] objects, each with a shape. With `lens`, mesh `i` is `lens[i]` bytes
/// and in this world's own blob store; without, the shapes name no mesh. Either way the objects are made alike, so
/// a world without the meshes differs from one with them in those objects' records alone.
fn meshed(n: usize, lens: Option<&[usize]>) -> World {
    let mut w = fixture();
    for (i, id) in MESHED.iter().take(n).enumerate() {
        let mesh = match lens {
            Some(lens) => w.blobs().put(&mesh_bytes(i, lens[i])),
            None => Default::default(),
        };
        let id = ObjectId::from_u128(*id);
        w.create(id, None, MemberKey([1; 32]), GENESIS).expect("fresh id");
        w.insert(id, Transform::at(Pos::ORIGIN)).expect("live object");
        w.insert(id, Collider { mesh, ..Collider::default() }).expect("live object");
    }
    w
}

/// The largest carried blob, pe-world's `MAX_CARRIED_BLOB`.
const CAP: usize = 960 * 1024;

/// Repairs a victim whose `n` meshed objects name no mesh toward members whose do, at `lens`, and checks the cure: a
/// world taken whole (the meshed objects' leaves among it), and the victim holding every mesh, byte for byte.
fn repair_meshes(n: usize, lens: &'static [usize]) -> Net {
    fn honest_1() -> World {
        meshed(1, Some(&[CAP]))
    }
    fn honest_2() -> World {
        meshed(2, Some(&[CAP, CAP]))
    }
    let honest: fn() -> World = if n == 1 { honest_1 } else { honest_2 };
    assert_eq!(lens, &[CAP, CAP][..n]);
    let mut net = Net::with(honest, meshed(n, None), None);
    assert!(!net.converged(), "the victim's shapes name no mesh");
    let refs: Vec<pe_world::BlobRef> = (0..n).map(|i| pe_world::BlobRef::of(&mesh_bytes(i, lens[i]))).collect();
    assert!(
        refs.iter().all(|r| net.peers[VICTIM].r.world().inner.world().blobs().get(r).is_none()),
        "nor has the meshes"
    );
    net.run(200);
    let v = &net.peers[VICTIM];
    let c = v.d.counters().clone();
    assert_eq!(c.cured_by_rung[..2], [0, 1], "{c:?}");
    // Rung 1 fails first (no recheck cures a world wrong from the start); the take never asks another source.
    assert_eq!((c.rung_failures, c.source_faults), (1, 0), "{c:?}");
    let fetched = fetched(&net);
    let want = MESHED.iter().take(n).map(|id| LeafKey::Placed(ObjectId::from_u128(*id)));
    assert!(want.into_iter().all(|k| fetched.contains(&k)), "the meshed objects' leaves: {fetched:?}");
    assert!(net.converged() && net.in_step(), "not converged after rung 2");
    for (i, r) in refs.iter().enumerate() {
        let got = v.r.world().inner.world().blobs().get(r).expect("the victim now holds the mesh");
        assert!(got[..] == mesh_bytes(i, lens[i])[..], "mesh {i} differs");
    }
    net
}

/// @item:primordial-engine/pe-diverge-join-repair-import-carries-simulation: the victim's meshed object names no mesh,
/// and it lacks the mesh, a carried blob at the cap. The world it takes carries the object's record, and the reply
/// carries the 960 KiB blob with it (it fits the 1 MiB reply budget), which the job's build needs (`MissingBlob`
/// otherwise). Before, pe-diverge's messages refused any blob over 256 bytes, so no reply could be sent.
#[test]
fn a_world_taken_carries_a_mesh_blob_at_the_cap_to_a_member_that_lacks_it() {
    let net = repair_meshes(1, &[CAP]);
    let carried = net.peers.iter().flat_map(|p| &p.sent).any(|m| match m {
        Msg::RecordReply { blobs, .. } => blobs.iter().any(|b| b.len() == CAP),
        _ => false,
    });
    assert!(carried, "a record reply carried the 960 KiB blob");
}

/// Two meshes at the cap don't fit one reply: the reply carries one and names the other, which the victim pulls
/// before its job is based (divergence.md 4.2, step 3; @coordinator-opus).
#[test]
fn a_world_taken_pulls_the_mesh_a_record_reply_can_t_carry() {
    let net = repair_meshes(2, &[CAP, CAP]);
    let v = &net.peers[VICTIM];
    assert_eq!(v.d.counters().blobs_pulled, 1, "{:?}", v.d.counters());
    let asked: Vec<&Msg> = v.sent.iter().filter(|m| matches!(m, Msg::BlobRequest { .. })).collect();
    assert_eq!(asked.len(), 1, "one pull");
}
