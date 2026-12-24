//! The runner end to end over `SeamNode`: the lockstep mock behind S3's `Agreement`, `KvSeamReplica` behind S2's
//! `Replica`, and the drive loop (DESIGN.md 12, M0 step 2). A clean run passes every property; a silent member makes
//! the unanimous mock pause (P8 only); loss breaks no safety property; garbage is refused, and P6 bites when an
//! invalid input isn't; and an entry back-dated below the settled frame is held and never served, on every member
//! alike.

use std::collections::BTreeMap;

use pe_harness::clock::{MS, Nanos, SEC};
use pe_harness::kv::{KvReplica, Op, Template};
use pe_harness::kvrep::payload;
use pe_harness::lockstep::{LockstepAgreement, SIG_EVERY};
use pe_harness::net::{LinkCfg, Loss, NodeId};
use pe_harness::props::{self, Prop, Violation};
use pe_harness::seamnode::{SeamNode, key_index};
use pe_harness::sim::{NodeFault, Run, Scenario, judge_settled, reference_log, run};
use pe_harness::trace::Ev;
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Frame, SimRate};

const HZ: u32 = 60;
const CADENCE_NS: i64 = 100_000_000;

fn frame_at(f: u64) -> Nanos {
    f * SEC / u64::from(HZ)
}

fn nodes(n: u32, t: &Template, objects: &[u128]) -> BTreeMap<NodeId, SeamNode<LockstepAgreement>> {
    let keys = TestKeys::new(9, n);
    let rate = SimRate::new(HZ).unwrap_or_default();
    (1..=n).map(|id| (id, SeamNode::lockstep(&keys, id, t, objects, rate, CADENCE_NS))).collect()
}

fn check(r: &Run, n: u32, t: &Template, objects: &[u128]) -> Vec<Violation> {
    let ids: Vec<NodeId> = (1..=n).collect();
    let mut vs = judge_settled(r, KvReplica::new(&ids, t, objects), SIG_EVERY);
    vs.extend(props::p8_no_pause(&r.trace));
    vs
}

/// How far node `n` settled.
fn settled_of(r: &Run, n: NodeId) -> u64 {
    r.trace
        .of(n)
        .filter_map(|x| if let Ev::Settled { frame, .. } = x.ev { Some(frame) } else { None })
        .max()
        .unwrap_or(0)
}

fn signed_of(r: &Run, n: NodeId) -> usize {
    r.trace.of(n).filter(|x| matches!(x.ev, Ev::SigRoot { .. })).count()
}

#[test]
fn a_clean_run_over_the_seams_passes_every_property_and_is_deterministic() {
    let t = Template::AllAdmin;
    let mk = || {
        let mut sc = Scenario::new(11, 3 * SEC)
            .at(frame_at(10), 1, Op::Set { obj: 10, field: 0, value: 4 })
            .at(frame_at(10), 2, Op::Add { obj: 10, field: 0, delta: 1 })
            .at(frame_at(30), 3, Op::Create { obj: 11 })
            .at(frame_at(31), 3, Op::Set { obj: 11, field: 1, value: 8 });
        sc.link = LinkCfg { delay_ns: 25 * MS, jitter_ns: 10 * MS, ..Default::default() };
        sc
    };
    let a = run(&mk(), nodes(3, &t, &[10]));
    let vs = check(&a, 3, &t, &[10]);
    assert!(vs.is_empty(), "{vs:#?}");
    // A settled step every 100 ms (6 frames) for 3 s, less the last few in flight; a signature every few steps.
    assert!(settled_of(&a, 1) >= 150, "the session made progress: settled to {}", settled_of(&a, 1));
    assert!(signed_of(&a, 1) >= 5, "and signed its state: {}", signed_of(&a, 1));
    let log = reference_log(&a);
    assert_eq!(log.iter().map(|(_, e)| e.len()).sum::<usize>(), 4, "every input is served below h: {log:?}");
    let b = run(&mk(), nodes(3, &t, &[10]));
    assert_eq!(a.trace.records, b.trace.records, "same scenario, same trace");
}

#[test]
fn a_silent_member_makes_the_unanimous_mock_pause_and_only_p8_fires() {
    let t = Template::AllAdmin;
    let mut sc = Scenario::new(3, 6 * SEC).fault(NodeFault::Silent { node: 3, at: SEC, until: u64::MAX });
    sc.faulty.insert(3);
    let r = run(&sc, nodes(3, &t, &[]));
    let vs = check(&r, 3, &t, &[]);
    assert!(vs.iter().all(|v| v.prop == Prop::P8), "{vs:#?}");
    assert!(vs.iter().any(|v| v.node == Some(1)) && vs.iter().any(|v| v.node == Some(2)), "{vs:#?}");
}

#[test]
fn loss_slows_the_mock_but_breaks_no_safety_property() {
    // Reliable lanes retransmit lost messages (S4), so loss delays the lockstep mock; if a delay passes its 2 s window
    // it pauses. Safety holds either way, and only P8 may complain.
    let t = Template::AllAdmin;
    let mut sc = Scenario::new(5, 4 * SEC).at(frame_at(30), 2, Op::Set { obj: 10, field: 0, value: 4 });
    sc.link = LinkCfg { loss: Loss::Bernoulli { ppm: 2_000 }, ..Default::default() };
    let r = run(&sc, nodes(3, &t, &[10]));
    let vs = check(&r, 3, &t, &[10]);
    assert!(vs.iter().all(|v| v.prop == Prop::P8), "{vs:#?}");
    assert!(settled_of(&r, 1) > 30, "settled past the input: {}", settled_of(&r, 1));
}

#[test]
fn p6_bites_at_run_level_when_an_invalid_input_goes_unrefused() {
    // A valid entry in its own author's name is not invalid. Labelling it invalid must make P6
    // fire: the control that the runner's invalid-input record and P6 are wired together.
    let t = Template::AllAdmin;
    let keys = TestKeys::new(9, 4);
    let entry = EntryBuilder::new(&keys, key_index(&keys, 4)).next(Class::Edit, Frame(60), payload(&[]));
    let mut sc = Scenario::new(2, SEC).fault(NodeFault::Garbage {
        from: 4,
        to: 1,
        at: 500 * MS,
        bytes: LockstepAgreement::entry_message(&entry),
        label: "not actually invalid".into(),
    });
    sc.faulty.insert(4);
    let r = run(&sc, nodes(4, &t, &[]));
    let vs = props::p6_no_abort(&r.trace);
    assert!(vs.iter().any(|v| v.detail.contains("not actually invalid")), "{vs:#?}");
}

#[test]
fn garbage_over_the_seams_is_refused_and_nothing_aborts() {
    let t = Template::AllAdmin;
    let mut sc = Scenario::new(2, 2 * SEC)
        .fault(NodeFault::Garbage { from: 4, to: 1, at: 500 * MS, bytes: vec![0xFF; 5], label: "junk".into() })
        .fault(NodeFault::Garbage { from: 4, to: 2, at: 600 * MS, bytes: vec![1, 0, 0], label: "bad entry".into() })
        .fault(NodeFault::Garbage { from: 4, to: 3, at: 700 * MS, bytes: vec![3; 200], label: "bad tag".into() });
    sc.faulty.insert(4);
    let r = run(&sc, nodes(4, &t, &[]));
    let vs = check(&r, 4, &t, &[]);
    assert!(vs.is_empty(), "{vs:#?}");
    assert_eq!(r.trace.invalid_inputs.len(), 3);
    assert_eq!(r.trace.records.iter().filter(|x| matches!(x.ev, Ev::Fault { author: 4, .. })).count(), 3);
}

#[test]
fn a_back_dated_entry_below_the_settled_frame_is_never_served_on_any_member() {
    // Member 4 signs a valid entry stamped at frame 2 and sends it at 1 s, long after frame 6 settled without it.
    // Uncovered by any settled mark, it is held and never served; relayed to member 4's own node, it enters 4's next
    // mark, and still no member serves it (M2 F6: nothing below h changes, and there is no `Late` void). No root
    // moves (P1s, P2s), and the served sets stay equal (P4s).
    let t = Template::AllAdmin;
    let keys = TestKeys::new(9, 4);
    let sorted = keys.sorted_keys();
    let i4 = (0..4).find(|&j| keys.key(j) == sorted[3]).unwrap_or(0);
    let entry =
        EntryBuilder::new(&keys, i4).next(Class::Edit, Frame(2), payload(&[Op::Set { obj: 10, field: 0, value: 9 }]));
    let mut bytes = vec![1u8];
    bytes.extend(entry.encode());
    let mut sc = Scenario::new(4, 2 * SEC);
    for to in 1..=3 {
        sc = sc.fault(NodeFault::Garbage { from: 4, to, at: SEC, bytes: bytes.clone(), label: "back-dated".into() });
    }
    sc.faulty.insert(4);
    let r = run(&sc, nodes(4, &t, &[10]));
    let vs: Vec<Violation> = check(&r, 4, &t, &[10]).into_iter().filter(|v| v.prop != Prop::P6).collect();
    assert!(vs.is_empty(), "{vs:#?}");
    assert!(!r.trace.records.iter().any(|x| matches!(x.ev, Ev::Voided { .. })), "no void: {:?}", r.trace.records);
    let log = reference_log(&r);
    assert_eq!(log.iter().map(|(_, e)| e.len()).sum::<usize>(), 0, "never served: {log:?}");
    for n in 1..=3 {
        assert!(settled_of(&r, n) >= 90, "member {n} settled on: {}", settled_of(&r, n));
    }
}

/// A hand input in the key-value world: an `Add` is signed as `Class::Input`, everything else as an edit.
fn adds_are_inputs(op: &Op) -> Class {
    if matches!(op, Op::Add { .. }) { Class::Input } else { Class::Edit }
}

#[test]
fn a_frame_with_an_input_and_an_edit_applies_inputs_first_live_and_in_replay() {
    // Coordinator: phase first, then agreed order. In one frame an edit sets 4 and an input adds 1.
    // Inputs first gives 4; agreed order with the edit first would give 5. Each member's side is tried as the editor,
    // so the edit precedes the input in agreed order in at least one of the two runs. Every member ends at 4, and
    // the reference log, replayed offline, reaches the same roots (P2: live = replay).
    let t = Template::AllAdmin;
    for (editor, adder) in [(1, 2), (2, 1)] {
        let sc = Scenario::new(5, 2 * SEC).at(frame_at(10), editor, Op::Set { obj: 10, field: 0, value: 4 }).at(
            frame_at(10),
            adder,
            Op::Add { obj: 10, field: 0, delta: 1 },
        );
        let ns = nodes(3, &t, &[10])
            .into_iter()
            .map(|(id, n)| (id, n.with_order(adds_are_inputs, pe_harness::kvrep::inputs_first)))
            .collect();
        let r = run(&sc, ns);
        let vs = check(&r, 3, &t, &[10]);
        assert!(vs.is_empty(), "editor {editor}: {vs:#?}");
        let log = reference_log(&r);
        let row: Vec<&Op> = log.iter().flat_map(|(_, e)| e.iter().map(|k| &k.op)).collect();
        assert_eq!(row.len(), 2, "both entries are served below h: {log:?}");
        assert!(matches!(row[0], Op::Add { .. }), "the log replays the input first: {row:?}");
        let ids: Vec<NodeId> = (1..=3).collect();
        let mut kv = KvReplica::new(&ids, &t, &[10]);
        let by_frame: BTreeMap<_, _> = log.iter().map(|(f, e)| (*f, e.as_slice())).collect();
        let last = by_frame.keys().next_back().copied().unwrap_or(0);
        while kv.frame() < last {
            kv.step(by_frame.get(&(kv.frame() + 1)).copied().unwrap_or(&[]));
        }
        assert_eq!(kv.field(10, 0), Some(4), "editor {editor}: the edit applies last");
    }
}
