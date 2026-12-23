//! The review's capture-close probe (refound plan 4.2), on settled frames (M2 F6 H): a public session over pe-agree
//! and the harness's key-value replica. Members 1-3 own it; member 4 joins with the joiner role, which may edit but
//! not change roles. Member 4 tries to capture the session (it defines a role with no permissions and gives it to
//! every owner), then goes silent for good. Owner 1 kicks it 2 s later.
//! - every honest member serves all four capture attempts and refuses each for lack of permission;
//! - every signature root an honest member takes equals a replay of the served log with member 4's entries left out,
//!   so the attempts changed nothing;
//! - the settled frame stands still while member 4 is silent and still a member (F6: a silent member holds h until
//!   it is kicked, as pe-agree's own row "h passes a kicked silent key" has it), and passes the kick once the honest
//!   members hold it;
//! - the run passes every vote-free property.
//!
//! (M2 F6) The vote-era draft held final cuts' roots to the same replay and expected finality to go on without a kick;
//! signature roots and the settled frame stand in for final cuts here, and the kick for the vote's quorum.

use std::collections::BTreeMap;
use std::sync::Arc;

use pe_harness::clock::SEC;
use pe_harness::kv::{KvEntry, KvReplica, Op, Template, perm};
use pe_harness::kvrep::KvSeamReplica;
use pe_harness::lockstep::SIG_EVERY;
use pe_harness::net::NodeId;
use pe_harness::seamnode::{FinalSink, SeamNode, agree_config, node_of};
use pe_harness::sim::{
    Fault, LogVersion, NodeFault, NodeUnderTest, Out, Scenario, judge_settled, reference_log, replay, run,
};
use pe_harness::trace::{Ev, PairTrace};
use pe_seams::test_util::TestKeys;
use pe_seams::{Class, Outcome, Reason, Remove, RemoveReason, Replica, SimRate};

const HZ: u64 = 60;
const CADENCE_NS: i64 = 100_000_000;
const OBJ: u128 = 10;
/// When member 4 goes silent, for good.
const SILENT_AT: u64 = 3 * SEC;
/// When owner 1 kicks member 4.
const KICK_AT: u64 = 5 * SEC;

type Node = SeamNode<pe_agree::Node>;

/// Keeps each node readable after the run (its replica's outcomes), forwarding every call the runner makes.
struct Borrowed<'a>(&'a mut Node);

impl NodeUnderTest for Borrowed<'_> {
    fn input(&mut self, now: i64, op: Op) {
        self.0.input(now, op);
    }
    fn receive(&mut self, now: i64, from: NodeId, bytes: &[u8]) -> Result<(), Fault> {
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
    fn at_end(&mut self) {
        self.0.at_end();
    }
    fn end_pairs(&self) -> Vec<(NodeId, NodeId, PairTrace)> {
        self.0.end_pairs()
    }
    fn log_complete(&self) -> bool {
        self.0.log_complete()
    }
    fn log_versions(&self) -> Vec<LogVersion> {
        self.0.log_versions()
    }
}

fn template() -> Template {
    Template::Public { owners: vec![1, 2, 3], joiner: 1, joiner_perms: perm::EDITOR }
}

fn frame_at(f: u64) -> u64 {
    f * SEC / HZ
}

#[test]
fn the_public_session_keeps_its_roles_and_settles_again_once_the_silent_joiner_is_kicked() {
    let keys = TestKeys::new(7, 4);
    let members = keys.sorted_keys();
    let rate = SimRate::new(HZ as u32).unwrap_or_default();
    let mut scenario = Scenario::new(7, 12 * SEC)
        .at(SEC, 1, Op::Set { obj: OBJ, field: 0, value: 6 })
        .at(frame_at(120), 4, Op::DefineRole { role: 2, perms: 0 })
        .at(frame_at(121), 4, Op::SetRole { member: 1, role: 2 })
        .at(frame_at(122), 4, Op::SetRole { member: 2, role: 2 })
        .at(frame_at(123), 4, Op::SetRole { member: 3, role: 2 })
        .at(frame_at(240), 2, Op::Set { obj: OBJ, field: 1, value: 9 })
        .at(8 * SEC, 3, Op::Add { obj: OBJ, field: 0, delta: 2 })
        .fault(NodeFault::Silent { node: 4, at: SILENT_AT, until: u64::MAX });
    scenario.faulty.insert(4);
    let sinks: BTreeMap<NodeId, FinalSink> = (1..=4).map(|id| (id, FinalSink::default())).collect();
    let mut nodes: BTreeMap<NodeId, Node> = (1..=4)
        .map(|id| {
            let mut cfg = agree_config(&keys, CADENCE_NS);
            // The mock's signature interval, so the run signs often enough to compare (pe-agree's default is 2 s).
            cfg.sig_every = SIG_EVERY;
            let replica = KvSeamReplica::new(members.clone(), &template(), &[OBJ]);
            let mut node = SeamNode::agree_over(&keys, id, cfg, replica, rate).record_final(Arc::clone(&sinks[&id]));
            if id == 1 {
                let kick = Remove { key: members[3], reason: RemoveReason::Admin };
                node = node.submit_at(KICK_AT as i64, Class::Protocol, kick.encode().to_vec());
            }
            (id, node)
        })
        .collect();
    let result = run(&scenario, nodes.iter_mut().map(|(&id, node)| (id, Borrowed(node))).collect());
    let genesis = || KvReplica::new(&[1, 2, 3, 4], &template(), &[OBJ]);

    let vs = judge_settled(&result, genesis(), SIG_EVERY);
    assert!(vs.is_empty(), "{vs:#?}");

    // The replay of the served log without member 4's entries: what the session would be had it never tried.
    let without_4: Vec<_> = reference_log(&result)
        .into_iter()
        .map(|(frame, entries)| (frame, entries.into_iter().filter(|e| e.author != 4).collect()))
        .collect();
    let expected: BTreeMap<u64, _> = replay(genesis(), &without_4).into_iter().map(|((_, f), h)| (f, h)).collect();

    for node in 1..=3 {
        let served = sinks[&node].lock().expect("served log").clone();
        let attempts: Vec<_> = served.entries.iter().filter(|e| node_of(&members, &e.entry.author) == 4).collect();
        assert_eq!(attempts.len(), 4, "member {node} served {} of member 4's four attempts", attempts.len());
        for attempt in attempts {
            assert!(
                matches!(
                    nodes[&node].replica.outcome(&attempt.id()),
                    Some((_, Outcome::Refused { reason: Reason::NoPermission, .. }))
                ),
                "member {node} did not refuse a role-capture entry for lack of permission"
            );
        }
        let settled = |from: u64, to: u64| {
            result
                .trace
                .of(node)
                .filter(|r| (from..to).contains(&r.at))
                .filter_map(|r| if let Ev::Settled { frame, .. } = r.ev { Some(frame) } else { None })
                .max()
                .unwrap_or(0)
        };
        let (at_silence, before_kick, at_end) = (settled(0, SILENT_AT), settled(0, KICK_AT), settled(0, u64::MAX));
        println!(
            "MEASURED capture_close member {node}: settled frame {at_silence} at the silence (frame {}), \
             {before_kick} at the kick (frame {}), {at_end} at the end",
            SILENT_AT * HZ / SEC,
            KICK_AT * HZ / SEC
        );
        assert!(
            before_kick > 123,
            "member {node} settled only to {before_kick} before the kick, not past the attempts"
        );
        assert!(
            before_kick <= SILENT_AT * HZ / SEC + 15,
            "member {node} settled to {before_kick} while member 4 was silent and still a member"
        );
        assert!(
            at_end > KICK_AT * HZ / SEC + 60,
            "member {node} stopped settling after the kick: settled to {at_end} by the end"
        );
        // Every signature root past the attempts equals the replay that never had them.
        let mut compared = 0;
        for r in result.trace.of(node) {
            if let Ev::SigRoot { frame, root, .. } = r.ev
                && let Some(want) = expected.get(&frame)
            {
                assert_eq!(want, &root, "member {node}: member 4's attempts changed the root at frame {frame}");
                compared += usize::from(frame > 123);
            }
        }
        assert!(compared >= 3, "member {node} compared only {compared} roots after the attempts");
    }
}
