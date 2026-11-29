use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use pe_diverge::{Action, Diverge};
use pe_harness::clock::SessionClock;
use pe_harness::seamnode::agree_config;
use pe_replica::world::{BodyRow, BodyStateRow, ClaimRow, Effects, HandRow, PhysicsSettings, Unbuildable};
use pe_replica::{Driver, PeWorld, ReplicaConfig, ReplicaImpl, WorldModel};
use pe_seams::test_util::TestKeys;
use pe_seams::{
    Activation, AgreeEvent, Agreement, Cut, CutImport, CutRef, DivergeEvent, DomainId, EntrySource, Finalized, Frame,
    FrameClock, Hash, HostTime, ImportError, Lane, MemberKey, ObjectId, Outcome, Outgoing, Pos, SelfTest, SignedEntry,
    SimRate, Tree,
};

use pe_sim::Transform;
use pe_world::{GENESIS, World};

const CUT_INTERVAL: Duration = Duration::from_millis(100);

const BODY: ObjectId = ObjectId::from_u128(1);

// Rung 2 uses the real PeWorld tree and import path. The fixture has no scripts, players, or predictions
// and uses the trait defaults for their hooks and optional view features.
struct Faulty {
    inner: PeWorld,
    glitch: Cell<Option<Frame>>,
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
    fn end_frame(&mut self, frame: Frame) -> Vec<Activation> {
        let acts = self.inner.end_frame(frame);
        // Fire on every replay of this frame. An imported cut starts later and leaves this frame behind.
        if self.glitch.get() == Some(frame) {
            let world = self.inner.world_mut();
            let mut transform = *world.store().get::<Transform>(BODY).expect("test object's transform");
            transform.pos[0] += 0.001;
            world.insert(BODY, transform).expect("change test object's transform");
        }
        acts
    }
    fn saved_any(saved: &World) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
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
    fn write_physics(&mut self, rows: &[(ObjectId, BodyStateRow)], global: Hash) {
        self.inner.write_physics(rows, global)
    }
    fn root(&self) -> Hash {
        self.inner.root()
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
    fn empty(&self) -> World {
        self.inner.empty()
    }
    fn import(&self, saved: &World, import: &CutImport) -> Result<World, ImportError> {
        self.inner.import(saved, import)
    }
}

struct Peer {
    key: MemberKey,
    agree: pe_agree::Node,
    replica: ReplicaImpl<Faulty>,
    drive: Driver,
    diverge: Diverge,
    cuts: BTreeMap<CutRef, Cut>,
    self_test: SelfTest,
    self_test_fails: bool,
    revotes: Vec<CutRef>,
    votes: BTreeMap<CutRef, pe_seams::Hash>,
    first_split_views: BTreeMap<CutRef, u64>,
    repairs: Vec<DivergeEvent>,
}

impl Peer {
    fn new(keys: &TestKeys, index: usize, clock: Arc<SessionClock>) -> Self {
        let key = keys.key(index);
        let agree = pe_agree::Node::new(
            agree_config(keys, CUT_INTERVAL.as_nanos() as i64),
            Box::new(keys.signer(index)),
            Box::new(keys.clone()),
            HostTime(0),
        );
        let config = ReplicaConfig::new(SimRate::DEFAULT, CUT_INTERVAL, clock);
        let mut world = World::new(1, Default::default());
        world.create(BODY, None, keys.key(0), GENESIS).expect("test object");
        world.insert(BODY, Transform::at(Pos::ORIGIN)).expect("test transform");
        let model = Faulty { inner: PeWorld::new(world, DomainId(0)), glitch: Cell::new(None) };
        let replica = ReplicaImpl::new(model, config).expect("test replica");
        Self {
            key,
            agree,
            replica,
            drive: Driver::new(),
            diverge: Diverge::new(key, Default::default()),
            cuts: BTreeMap::new(),
            self_test: SelfTest::NotRun,
            self_test_fails: false,
            revotes: Vec::new(),
            votes: BTreeMap::new(),
            first_split_views: BTreeMap::new(),
            repairs: Vec::new(),
        }
    }

    fn step(&mut self, frame: Frame, clock: &SessionClock) -> Vec<Outgoing> {
        let now = clock.host_time_of(frame);
        let mut out = self.agree.tick(now, clock);
        self.cuts.extend(self.agree.wants_roots().into_iter().map(|cut| (cut.at, cut)));
        let report = self.drive.drive(&mut self.replica, &mut self.agree, frame, self.self_test);
        self.votes.extend(report.votes);
        let final_cut = self.agree.final_cut().cloned();
        let final_result = report.finalized.into_iter().find(|(_, result)| *result != Finalized::NotReady);
        let events = self.agree.events();
        if let Some((at, result)) = final_result
            && !events.iter().any(|event| matches!(event, AgreeEvent::CutFinal { cut, .. } if *cut == at))
        {
            let cut = final_cut.as_ref().filter(|cut| cut.cut.at == at).expect("driver's final cut");
            self.diverge.on_final(cut, result, &mut self.replica, &mut self.agree, now, clock);
        }
        for event in events {
            match event {
                AgreeEvent::CutFinal { cut, .. } => {
                    if let Some((at, result)) = final_result
                        && at == cut
                    {
                        let cut = final_cut.as_ref().expect("driver's final cut");
                        self.diverge.on_final(cut, result, &mut self.replica, &mut self.agree, now, clock);
                    } else {
                        self.diverge.on_cut_final(cut);
                    }
                }
                AgreeEvent::RootSplit { cut, roots }
                    if final_cut.as_ref().is_none_or(|final_cut| cut.frame > final_cut.cut.at.frame) =>
                {
                    let proposal = self.cuts.get(&cut).expect("voted split cut");
                    self.first_split_views.entry(cut).or_insert_with(|| self.agree.stats().view);
                    self.diverge.on_root_split(proposal, &roots, &mut self.replica, &mut self.agree, now, clock);
                }
                _ => {}
            }
        }
        if let Some(final_cut) = final_cut {
            self.cuts.retain(|cut, _| cut.frame > final_cut.cut.at.frame);
        }
        out.extend(self.diverge.tick(now, clock, &mut self.replica, &mut self.agree));
        self.repairs.extend(self.diverge.events());
        for action in self.diverge.actions() {
            match action {
                Action::RunSelfTest { cut } => {
                    self.self_test = if self.self_test_fails {
                        SelfTest::Failed { split: cut }
                    } else {
                        SelfTest::Passed { split: cut }
                    };
                }
                Action::Revote { cut, root } => {
                    self.revotes.push(cut);
                    let _ = self.agree.vote(&cut, root, self.self_test);
                }
                _ => {}
            }
        }
        out
    }

    fn receive(&mut self, from: MemberKey, msg: &Outgoing, now: HostTime, clock: &SessionClock) {
        if msg.lane == Lane::Repair {
            self.diverge
                .receive(from, &msg.bytes, &mut self.replica, &mut self.agree, now, clock)
                .expect("repair message");
        } else {
            self.agree.receive(from, msg.lane, &msg.bytes, now).expect("agreement message");
        }
    }
}

struct Session {
    clock: Arc<SessionClock>,
    peers: [Peer; 2],
    frame: Frame,
    pending: Vec<(MemberKey, Outgoing)>,
}

impl Session {
    fn new(seed: u64) -> Self {
        let keys = TestKeys::new(seed, 2);
        let clock = Arc::new(SessionClock { rate: SimRate::DEFAULT, start: HostTime(0) });
        let peers = std::array::from_fn(|i| Peer::new(&keys, i, Arc::clone(&clock)));
        Self { clock, peers, frame: Frame(0), pending: Vec::new() }
    }

    fn step(&mut self, hold: impl Fn(MemberKey, &Outgoing) -> bool) {
        let now = self.clock.host_time_of(self.frame);
        for (from, message) in std::mem::take(&mut self.pending) {
            if hold(from, &message) {
                self.pending.push((from, message));
            } else {
                let peer = self.peers.iter_mut().find(|peer| peer.key == message.to).expect("recipient");
                peer.receive(from, &message, now, &self.clock);
            }
        }
        for peer in &mut self.peers {
            self.pending.extend(peer.step(self.frame, &self.clock).into_iter().map(|msg| (peer.key, msg)));
        }
        self.frame.0 += 1;
    }
}

fn failed_report(from: MemberKey, faulted: MemberKey, message: &Outgoing) -> bool {
    use pe_agree::codec::{Wire, decode};
    use pe_agree::core::Msg;

    from == faulted
        && message.lane == Lane::Protocol
        && matches!(
            decode(&message.bytes),
            Ok(Wire::Core(Msg::Report(report)) | Wire::Epoch(_, Msg::Report(report)))
                if report.voter == faulted && matches!(report.verdict, SelfTest::Failed { .. })
        )
}

#[test]
fn a_late_failed_verdict_never_makes_the_healthy_member_import() {
    use pe_seams::Rung;

    let mut session = Session::new(41);
    for _ in 0..90 {
        session.step(|_, _| false);
    }
    let [a, b] = &mut session.peers;
    let prior = a.agree.final_cut().expect("healthy final cut").cut.at;
    assert_eq!(Some(prior), b.agree.final_cut().map(|cut| cut.cut.at));

    // Re-arm the same corruption during replay, to make the split outlast rung 1.
    b.replica.world().glitch.set(Some(session.frame));
    b.self_test_fails = true;
    let faulted = b.key;
    let mut delayed = false;
    let mut released = false;
    let mut selected_split = None;
    for _ in 0..300 {
        let [a, _] = &session.peers;
        // Leave the failed verdict undelivered for a full tick after A has revoted.
        if delayed && !released && !a.revotes.is_empty() {
            assert_eq!(a.diverge.split_reference(), None, "A chose with B's verdict still queued");
            released = true;
        }
        session.step(|from, message| !released && failed_report(from, faulted, message));
        delayed |= session.pending.iter().any(|(from, message)| failed_report(*from, faulted, message));
        let [a, b] = &session.peers;
        if let Some(reference) = a.diverge.split_reference() {
            assert_eq!(reference, a.key, "A chose the member whose self-test failed");
            let (&cut, _) = a.first_split_views.last_key_value().expect("reference follows a split");
            selected_split.get_or_insert(cut);
        }
        assert!(
            !a.repairs.iter().any(|event| matches!(event, DivergeEvent::RungStarted { rung: Rung(2), .. })),
            "A attempted an import"
        );
        if released
            && let Some(split) = selected_split
            && b.diverge.counters().cured_by_rung[1] > 0
            && let (Some(a_final), Some(b_final)) = (a.agree.final_cut(), b.agree.final_cut())
            && a_final.cut.at == b_final.cut.at
            && a_final.cut.at.frame >= split.frame
        {
            assert_eq!(a_final.root, b_final.root);
            assert_eq!(a.votes.get(&a_final.cut.at), Some(&a_final.root));
            return;
        }
    }
    let [a, b] = &session.peers;
    eprintln!("A: {:?}, B: {:?}", a.agree.final_cut().map(|c| c.cut.at), b.agree.final_cut().map(|c| c.cut.at));
    eprintln!("B counters: {:?}; repairs: {:?}", b.diverge.counters(), b.repairs);
    panic!(
        "late verdict did not exercise the split and final repair: delayed={delayed}, released={released}, selected_split={selected_split:?}"
    );
}

fn proposal_vote_view(message: &Outgoing) -> Option<u64> {
    use pe_agree::codec::{Wire, decode};
    use pe_agree::core::Msg;

    if message.lane != Lane::Protocol {
        return None;
    }
    match decode(&message.bytes) {
        Ok(Wire::Core(Msg::Vote(vote)) | Wire::Epoch(_, Msg::Vote(vote))) => Some(vote.view),
        _ => None,
    }
}

#[test]
fn distinct_first_split_views_still_pick_one_reference() {
    let mut session = Session::new(41);
    for _ in 0..90 {
        session.step(|_, _| false);
    }
    let faulted = session.peers[1].key;
    session.peers[1].replica.world().glitch.set(Some(session.frame));
    let mut hidden_through = None;
    let mut chosen = BTreeMap::new();
    for _ in 0..300 {
        session.step(|from, message| {
            from == faulted
                && proposal_vote_view(message).is_some_and(|view| hidden_through.is_none_or(|cap| view <= cap))
        });
        let [a, b] = &session.peers;
        if hidden_through.is_none() && !b.first_split_views.is_empty() {
            // Keep the original vote hidden. Later views can carry both votes.
            hidden_through = session
                .pending
                .iter()
                .filter(|(from, _)| *from == faulted)
                .filter_map(|(_, message)| proposal_vote_view(message))
                .max();
        }
        for peer in [a, b] {
            if let (Some((cut, _)), Some(reference)) =
                (peer.first_split_views.last_key_value(), peer.diverge.split_reference())
            {
                assert_eq!(
                    *chosen.entry((peer.key, *cut)).or_insert(reference),
                    reference,
                    "member changed its split reference"
                );
            }
        }
        for (cut, a_view) in &a.first_split_views {
            if let (Some(b_view), Some(a_ref), Some(b_ref)) =
                (b.first_split_views.get(cut), chosen.get(&(a.key, *cut)), chosen.get(&(b.key, *cut)))
            {
                assert_ne!(a_view, b_view, "the fixture needs distinct first-split views");
                assert_eq!(a_ref, b_ref, "members picked different references for the same split");
                return;
            }
        }
    }
    panic!("the staggered split did not reach a reference on both members");
}
