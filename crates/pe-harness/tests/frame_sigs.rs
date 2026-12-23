//! M2 F1 through the whole stack (F1c; @fable-reviewer's design note "frame signatures replace the vote", 2 and 4):
//! three pe-agree nodes over real pe-world replicas, each driven by `SeamNode`, which passes the replica's frame
//! signatures to S3 as pe-replica's driver does. Every member compares every pair from the signatures it holds.
//! - honest members stay in step;
//! - a member whose world differs is desynced from every other, and every member sees exactly its pairs desynced;
//! - a member whose links lag catches up, and is never desynced.
//!
//! Each run prints one MEASURED line per member (design note 13.1): the frames it signed and the signature events it
//! saw. (M2 F6) There are no final cuts to hold the signed roots to; P2s does that in the ball pit.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use pe_harness::clock::{SEC, SessionClock};
use pe_harness::kv::{KvEntry, Op};
use pe_harness::net::{LinkCfg, NodeId};
use pe_harness::seamnode::{SeamNode, agree_config};
use pe_harness::sim::{Fault, NodeUnderTest, Out, Scenario, run};
use pe_harness::trace::Ev;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::TestKeys;
use pe_seams::{Agreement, Class, DomainId, HostTime, PairState, Pos, SigEvent, SimRate};
use pe_world::{BlobStore, Input, World, perm};

type Node = SeamNode<pe_agree::Node, ReplicaImpl<PeWorld>>;

const CADENCE_NS: i64 = 100_000_000;

/// Keeps each node readable after the run.
struct Borrowed<'a>(&'a mut Node);

impl NodeUnderTest for Borrowed<'_> {
    fn input(&mut self, now: i64, op: Op) {
        self.0.input(now, op);
    }
    fn receive(&mut self, now: i64, from: u32, bytes: &[u8]) -> Result<(), Fault> {
        self.0.receive(now, from, bytes)
    }
    fn tick(&mut self, now: i64) -> Vec<Out> {
        self.0.tick(now)
    }
    fn drain(&mut self) -> Vec<Ev> {
        self.0.drain()
    }
    fn final_entries(&self) -> Vec<(u64, Vec<KvEntry>)> {
        self.0.final_entries()
    }
}

/// The M1 ball pit, every key an editor; with `odd`, one extra ball, so its roots differ from the others' at every
/// frame while every member applies the same entries.
fn world(keys: &TestKeys, odd: bool) -> World {
    let balls = if odd { 13 } else { 12 };
    let mut w = pe_world::preset::ball_pit_with(7, BlobStore::default(), Pos::ORIGIN, balls);
    for k in keys.sorted_keys() {
        w.set_member(k, perm::EDITOR);
    }
    w
}

fn node(keys: &TestKeys, id: NodeId, odd: bool) -> Node {
    let rate = SimRate::DEFAULT;
    let cfg = agree_config(keys, CADENCE_NS);
    let clock = Arc::new(SessionClock { rate, start: HostTime(0) });
    let mut rc = ReplicaConfig::new(rate, Duration::from_nanos(CADENCE_NS as u64), clock);
    rc.cut_every = cfg.cut_every(rate.hz());
    rc.sig_every = cfg.sig_every;
    // Late-entry re-runs on, as pe-app builds a replica (vdw-physics' finding).
    let replica = ReplicaImpl::new(PeWorld::new(world(keys, odd), DomainId(0)), rc)
        .expect("a replica")
        .with_reruns()
        .with_swaps(pe_harness::ballpit::SWAP_WITHIN)
        .with_fold_budget(pe_harness::ballpit::RERUN_FOLD_BUDGET);
    let mut n = SeamNode::agree_over(keys, id, cfg, replica, rate);
    // Each member pushes a ball twice a second.
    let ball = pe_world::preset::find(&world(keys, false), &format!("Ball {id}")).expect("a ball");
    for t in (1..20).map(|i| i * SEC as i64 / 2 + i64::from(id) * 7_000_000) {
        let push = Input::Push { object: ball, impulse: [0.2, 0.3, 0.1], at: None };
        n = n.submit_at(t, Class::Input, push.encode().to_vec());
    }
    n
}

/// Runs three members for `secs`, member 3 with another world when `odd`, with `links` overriding the default link,
/// and gives back the nodes.
fn session(secs: i64, odd: bool, links: Vec<(NodeId, NodeId, LinkCfg)>) -> BTreeMap<NodeId, Node> {
    let keys = TestKeys::new(17, 3);
    let mut nodes: BTreeMap<NodeId, Node> = (1..=3).map(|id| (id, node(&keys, id, odd && id == 3))).collect();
    let mut sc = Scenario::new(17, secs as u64 * SEC);
    sc.links = links;
    run(&sc, nodes.iter_mut().map(|(&id, n)| (id, Borrowed(n))).collect());
    nodes
}

fn key(_nodes: &BTreeMap<NodeId, Node>, id: NodeId) -> pe_seams::MemberKey {
    let keys = TestKeys::new(17, 3);
    keys.sorted_keys()[id as usize - 1]
}

fn pair(nodes: &BTreeMap<NodeId, Node>, at: NodeId, x: NodeId, y: NodeId) -> PairState {
    let (a, b) = (key(nodes, x).min(key(nodes, y)), key(nodes, x).max(key(nodes, y)));
    nodes[&at].agree.pair_states().into_iter().find(|p| p.a == a && p.b == b).map_or(PairState::Unknown, |p| p.state)
}

/// The MEASURED line: per member, the frames it signed and the events it raised.
fn measure(label: &str, nodes: &mut BTreeMap<NodeId, Node>) -> Vec<SigEvent> {
    let mut all = Vec::new();
    for (id, n) in nodes.iter_mut() {
        let signed = n.signed().to_vec();
        let events = n.sig_events_seen().to_vec();
        let late = events.iter().filter(|e| matches!(e, SigEvent::Late { .. })).count();
        let counts = n.replica.sig_counts();
        println!(
            "MEASURED frame_sigs {label} member {id}: signed {} (frames {:?}), events {}, late {late}, dropped {}, \
             replica unrecorded {} dropped {} wrong_set {}",
            signed.len(),
            signed.iter().map(|p| p.frame.0).collect::<Vec<_>>(),
            events.len(),
            n.agree.sig_events_dropped(),
            counts.unrecorded,
            counts.dropped,
            counts.wrong_set,
        );
        // (@fable-reviewer's Low 3 on F1b's fixes) Every row here is an ordinary multi-member one: no signature frame
        // goes unrecorded, no record is dropped for want of a root, and no set root is refused.
        assert_eq!(
            (counts.unrecorded, counts.dropped, counts.wrong_set),
            (0, 0, 0),
            "{label}, member {id}: replica counts"
        );
        all.extend(events);
    }
    all
}

#[test]
fn honest_members_stay_in_step() {
    let mut nodes = session(10, false, Vec::new());
    let events = measure("honest", &mut nodes);
    for at in 1..=3 {
        for (x, y) in [(1, 2), (1, 3), (2, 3)] {
            assert!(
                matches!(pair(&nodes, at, x, y), PairState::InStep { .. }),
                "member {at}: {x}-{y} {:?}",
                pair(&nodes, at, x, y)
            );
        }
        assert!(nodes[&at].signed().len() >= 3, "member {at} signed {:?}", nodes[&at].signed());
    }
    assert!(
        !events.iter().any(|e| matches!(
            e,
            SigEvent::Misbehaviour { .. }
                | SigEvent::Pair(pe_seams::PairView { state: PairState::Desynced { .. }, .. })
        )),
        "{events:?}"
    );
}

#[test]
fn a_member_whose_world_differs_is_desynced_for_exactly_its_pairs() {
    let mut nodes = session(10, true, Vec::new());
    measure("odd-world", &mut nodes);
    for at in 1..=3 {
        assert!(matches!(pair(&nodes, at, 1, 2), PairState::InStep { .. }), "member {at}: 1-2");
        for x in [1, 2] {
            assert!(
                matches!(pair(&nodes, at, x, 3), PairState::Desynced { .. }),
                "member {at}: {x}-3 {:?}",
                pair(&nodes, at, x, 3)
            );
        }
    }
}

#[test]
fn a_member_whose_links_lag_catches_up_and_is_never_desynced() {
    let slow = LinkCfg { delay_ns: 600_000_000, ..LinkCfg::default() };
    let links = vec![(1, 3, slow.clone()), (3, 1, slow.clone()), (2, 3, slow.clone()), (3, 2, slow)];
    let mut nodes = session(12, false, links);
    let events = measure("slow-links", &mut nodes);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, SigEvent::Pair(pe_seams::PairView { state: PairState::Desynced { .. }, .. }))),
        "a lagging member was shown desynced: {events:?}"
    );
    for at in 1..=3 {
        assert!(matches!(pair(&nodes, at, 1, 2), PairState::InStep { .. }), "member {at}: 1-2");
        // (@neon-reviewer's L5 on F1c) The lagging member's pairs are compared too, not left unknown.
        for x in [1, 2] {
            assert_ne!(pair(&nodes, at, x, 3), PairState::Unknown, "member {at}: {x}-3 was compared");
        }
    }
    assert!(!nodes[&3].signed().is_empty(), "the lagging member signed");
}

/// @fable-reviewer's membership row: around a leave a pair could share a digest and differ in root for a frame or two
/// with no fault while membership was decided at final cuts (before F4). Member 3 leaves; the two that stay compare as
/// before, and no pair with member 3 is newer than the leave (M2 F6: it ages out of the window, not dropped at once). Over three network seeds, with the leave
/// stamped just before, at and just after the signature frame at 240 (4 s at 60 Hz) (@fable-reviewer's F1c Low), each
/// run reports whether any pair showed desynced, which decides whether F2 may show pair states to players before F4.
#[test]
fn a_member_that_leaves_drops_out_and_the_others_stay_in_step() {
    let mut total = 0;
    for seed in [17, 23, 31] {
        for leave_frame in [236u64, 240, 244] {
            let keys = TestKeys::new(17, 3);
            let mut nodes: BTreeMap<NodeId, Node> = (1..=3).map(|id| (id, node(&keys, id, false))).collect();
            let leaver = nodes.remove(&3).expect("member 3");
            let at_ns = (leave_frame * SEC / 60) as i64;
            nodes.insert(3, leaver.submit_at(at_ns, Class::Protocol, pe_seams::LEAVE.to_vec()));
            let sc = Scenario::new(seed, 12 * SEC);
            run(&sc, nodes.iter_mut().map(|(&id, n)| (id, Borrowed(n))).collect());
            let label = format!("leave seed {seed} at frame {leave_frame}");
            let events = measure(&label, &mut nodes);
            let desynced = events
                .iter()
                .filter(|e| matches!(e, SigEvent::Pair(pe_seams::PairView { state: PairState::Desynced { .. }, .. })))
                .count();
            println!("MEASURED frame_sigs {label}: desynced pair events {desynced}");
            total += desynced;
            for at in 1..=2 {
                assert!(
                    matches!(pair(&nodes, at, 1, 2), PairState::InStep { .. }),
                    "{label}, member {at}: 1-2 {:?}",
                    pair(&nodes, at, 1, 2)
                );
                // (M2 F6, @world-chunks) The leaver's pairs aren't dropped at once: a pair stays while the leaver has
                // signatures in the window at frames where it was a member, and goes when they age out. What must
                // hold is that none is newer than the leave.
                for x in [1, 2] {
                    let p = pair(&nodes, at, x, 3);
                    let newest = match p {
                        PairState::Unknown => None,
                        PairState::InStep { at } => Some(at.0),
                        PairState::CatchingUp { last_in_step } => last_in_step.map(|f| f.0),
                        PairState::Desynced { since, .. } => Some(since.0),
                    };
                    assert!(
                        newest.is_none_or(|f| f <= leave_frame),
                        "{label}, member {at}: pair {x}-3 {p:?} is newer than the leave"
                    );
                }
            }
        }
    }
    println!("MEASURED frame_sigs leave: desynced pair events over all 9 runs {total}");
}
