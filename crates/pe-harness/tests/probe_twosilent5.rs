//! The review's twosilent5-kick probe (DESIGN.md 9.3) on settled frames, over pe-agree and the key-value replica: of
//! five members, 4 and 5 go silent for good at 3 s, and member 1 kicks both at 5 s.
//! - **Nobody freezes:** members 1-3 step every frame to the end, whoever is silent, and what they do applies at once.
//! - The settled frame stands still while a silent member is still a member, and passes both kicks once they're held.
//! - The run passes every default property.
//!
//! The lockstep mock fails the first line by design: `tests/seamnode.rs`'s silent member makes it pause.

use std::collections::BTreeMap;
use std::sync::Arc;

use pe_harness::clock::SEC;
use pe_harness::kv::{KvReplica, Op, Template};
use pe_harness::kvrep::KvSeamReplica;
use pe_harness::lockstep::SIG_EVERY;
use pe_harness::net::NodeId;
use pe_harness::props;
use pe_harness::seamnode::{SeamNode, ViewSink, agree_config};
use pe_harness::sim::{NodeFault, Scenario, judge_settled, reference_log, run};
use pe_harness::trace::Ev;
use pe_seams::test_util::TestKeys;
use pe_seams::{Class, Remove, RemoveReason, SimRate};

const HZ: u64 = 60;
const OBJ: u128 = 10;
const SILENT_AT: u64 = 3 * SEC;
const KICK_AT: u64 = 5 * SEC;
const END: u64 = 12 * SEC;

#[test]
fn three_members_play_on_beside_two_silent_ones_and_settle_again_once_both_are_kicked() {
    let keys = TestKeys::new(9, 5);
    let members = keys.sorted_keys();
    // One change with everybody there, one of each member's while two are silent, one after the kicks.
    let mut scenario = Scenario::new(9, END)
        .at(SEC, 1, Op::Add { obj: OBJ, field: 0, delta: 6 })
        .at(4 * SEC, 2, Op::Set { obj: OBJ, field: 1, value: 2 })
        .at(4 * SEC, 3, Op::Set { obj: OBJ, field: 2, value: 3 })
        .at(8 * SEC, 1, Op::Add { obj: OBJ, field: 0, delta: 1 })
        .fault(NodeFault::Silent { node: 4, at: SILENT_AT, until: u64::MAX })
        .fault(NodeFault::Silent { node: 5, at: SILENT_AT, until: u64::MAX });
    scenario.faulty.extend([4, 5]);
    let views: BTreeMap<NodeId, ViewSink> = (1..=3).map(|id| (id, ViewSink::default())).collect();
    let nodes = (1..=5)
        .map(|id| {
            let mut cfg = agree_config(&keys, 100_000_000);
            // The mock's signature interval, so the run signs often enough to compare (pe-agree's default is 2 s).
            cfg.sig_every = SIG_EVERY;
            let replica = KvSeamReplica::new(members.clone(), &Template::AllAdmin, &[OBJ]);
            let rate = SimRate::new(HZ as u32).unwrap_or_default();
            let mut node = SeamNode::agree_over(&keys, id, cfg, replica, rate);
            if let Some(sink) = views.get(&id) {
                node = node.record_views(Arc::clone(sink));
            }
            if id == 1 {
                for &key in &members[3..] {
                    let kick = Remove { key, reason: RemoveReason::Admin };
                    node = node.submit_at(KICK_AT as i64, Class::Protocol, kick.encode().to_vec());
                }
            }
            (id, node)
        })
        .collect();
    let result = run(&scenario, nodes);

    let mut vs = judge_settled(&result, KvReplica::new(&[1, 2, 3, 4, 5], &Template::AllAdmin, &[OBJ]), SIG_EVERY);
    vs.extend(props::p8_no_pause(&result.trace));
    assert!(vs.is_empty(), "{vs:#?}");
    let served: usize = reference_log(&result).iter().map(|(_, e)| e.len()).sum();
    assert_eq!(served, 4, "each of the four changes is served below the settled frame");

    for node in 1..=3 {
        // The frames the node drew, in order: none left out, up to the end of the run.
        let views = views[&node].lock().expect("the node's views");
        let frames: Vec<u64> = views.iter().map(|(_, view)| view.frame.0).collect();
        let gap = frames.windows(2).find(|f| f[1] > f[0] + 1);
        assert!(gap.is_none(), "member {node} skipped frames: {gap:?}");
        let mut newest = 0;
        for (at, view) in views.iter() {
            newest = newest.max(view.frame.0);
            let now = *at as u64 * HZ / SEC;
            assert!(newest + 2 >= now, "member {node} stood at frame {newest} when its clock said {now}");
        }
        assert!(newest + 2 >= END * HZ / SEC, "member {node} stopped at frame {newest}");

        let settled = |to: u64| {
            (result.trace.of(node).filter(|r| r.at < to))
                .filter_map(|r| if let Ev::Settled { frame, .. } = r.ev { Some(frame) } else { None })
                .max()
                .unwrap_or(0)
        };
        let (before_kick, at_end) = (settled(KICK_AT), settled(u64::MAX));
        println!("MEASURED twosilent5 member {node}: settled to {before_kick} before the kicks, {at_end} at the end");
        assert!(before_kick > SEC * HZ / SEC, "member {node} settled only to {before_kick} before the silence");
        assert!(
            before_kick <= SILENT_AT * HZ / SEC + 15,
            "member {node} settled to {before_kick} while two were silent and still members"
        );
        assert!(at_end > 8 * HZ, "member {node} settled only to {at_end} after the kicks");
    }
}
