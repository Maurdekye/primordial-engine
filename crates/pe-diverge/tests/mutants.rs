//! Controls that bite (divergence.md 12): with each planted defect switched on, the property its test checks must
//! fail. Run with `--features mutants`. (ImportUnchecked and PatchNoReplay are pe-replica's: its imports check the
//! proofs and re-simulate. SkipVerify, diffing against my own tree unrehashed, comes back with the tree-walk diff: a
//! whole pull diffs against nothing.)

#![cfg(feature = "mutants")]

mod common;

use common::{Lie, Net};
use pe_diverge::msg::Msg;
use pe_diverge::{Config, Mutant};

const VICTIM: usize = 2;

/// tests/pull.rs's schedule: 20 frames, the victim's objects damaged, then a pull from donor 0 then donor 1.
fn damaged_then_pull(net: &mut Net, ids: &[u128]) {
    net.run(20);
    let at = net.peers[VICTIM].r.now;
    for id in ids {
        net.peers[VICTIM].r.corrupt(*id, at, true);
    }
    net.pull(VICTIM, &[0, 1], at);
}

#[test]
fn sticking_with_a_lying_source_never_imports() {
    // The schedule of `a_lying_source_is_left_and_the_next_one_serves`, where the second donor serves.
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].lie = Lie::Records;
    net.peers[VICTIM].d.mutant = Some(Mutant::StickWithSource);
    damaged_then_pull(&mut net, &[5]);
    net.run(40);
    let c = net.peers[VICTIM].d.counters();
    assert_eq!(c.images_imported, 0, "the control did not bite: {c:?}");
}

#[test]
fn sticking_with_a_silent_source_never_imports() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].silent = true;
    net.peers[VICTIM].d.mutant = Some(Mutant::StickWithSource);
    damaged_then_pull(&mut net, &[5]);
    net.run(60);
    let c = net.peers[VICTIM].d.counters();
    assert_eq!(c.images_imported, 0, "the control did not bite: {c:?}");
}

#[test]
fn unchecked_nodes_let_a_lying_source_steer_the_descent() {
    // The schedule of `a_source_lying_in_its_nodes_is_caught_at_its_first_node`: there the liar is left after its
    // first node reply; unchecked, it is not caught there and goes on answering, a few nodes at a time.
    let cfg = Config { answer_max: 200, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    net.peers[0].lie = Lie::Nodes;
    net.peers[VICTIM].d.mutant = Some(Mutant::UncheckedNodes);
    damaged_then_pull(&mut net, &[5]);
    net.run(40);
    let from_liar = net.peers[0].sent.iter().filter(|m| matches!(m, Msg::NodeReply { .. })).count();
    assert!(from_liar > 1, "the control did not bite: {from_liar} node replies");
}
