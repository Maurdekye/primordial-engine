//! The entry source's conformance suite (coordinator): one set of scenarios, run against every
//! agreement the harness has: the lockstep mock, with and without its relay, and pe-agree (`pe_agree::Node`, over
//! `SeamNode::agree_over`), with and without its relay, its entries framed as its codec's `Entries` message.
//!
//! The contract (S3, `EntrySource` and `Agreement`, M2 F6), as the recorder checks it on every honest member:
//! - the settled frame h never goes back, and below it `entries_at` serves no entry S3 voided;
//! - a void names an entry the member holds, and `void_reason` answers the reason while its frame is kept;
//! - retention (S3 v1.2): `kept_from` never goes back and is truthful.
//!
//! Every target, the lockstep mock and pe-agree, is judged by the vote-free properties (P1s-P4s, P6, P15s, P16s;
//! `sim::judge_settled`), with a signature every [`SIG_EVERY`] frames. The mock's controls plant settling without the
//! entries (the d1 defect's shape, P3s/P4s fire) and a lying `kept_from` (P15 fires).

use std::collections::BTreeMap;

use pe_harness::clock::{MS, Nanos, SEC};
use pe_harness::kv::{KvReplica, Op, Template};
use pe_harness::kvrep::{KvSeamReplica, payload};
use pe_harness::lockstep::{LockstepAgreement, SIG_EVERY};
use pe_harness::net::{LinkCfg, Loss, NodeId};
use pe_harness::props::{self, Prop, Violation};
use pe_harness::seamnode::{SeamNode, agree_config, trace_seq};
use pe_harness::sim::{NodeFault, Run, Scenario, judge_settled, run};
use pe_harness::trace::Ev;
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Agreement, Class, Frame, SignedEntry, SimRate};

const HZ: u32 = 60;
const CADENCE_NS: i64 = 100_000_000;
const OBJ: u128 = 10;

fn frame_at(f: u64) -> Nanos {
    f * SEC / u64::from(HZ)
}

/// What the suite needs from an agreement under test: nodes for a session, and its entry framing for the adversary.
struct Target<A: Agreement> {
    name: &'static str,
    nodes: fn(&TestKeys, u32) -> BTreeMap<NodeId, SeamNode<A>>,
    frame_entry: fn(&SignedEntry) -> Vec<u8>,
}

fn lockstep_with(
    keys: &TestKeys,
    n: u32,
    set: fn(&mut LockstepAgreement),
) -> BTreeMap<NodeId, SeamNode<LockstepAgreement>> {
    let rate = SimRate::new(HZ).unwrap_or_default();
    (1..=n)
        .map(|id| {
            let mut node = SeamNode::lockstep(keys, id, &Template::AllAdmin, &[OBJ], rate, CADENCE_NS);
            set(&mut node.agree);
            (id, node)
        })
        .collect()
}

fn agree_nodes(keys: &TestKeys, n: u32, relay: bool) -> BTreeMap<NodeId, SeamNode<pe_agree::Node>> {
    let rate = SimRate::new(HZ).unwrap_or_default();
    (1..=n)
        .map(|id| {
            let mut cfg = agree_config(keys, CADENCE_NS);
            cfg.relay = relay;
            // The mock's signature interval, so a 3 s run signs often enough to compare (pe-agree's default is 2 s).
            cfg.sig_every = SIG_EVERY;
            let replica = KvSeamReplica::new(keys.sorted_keys(), &Template::AllAdmin, &[OBJ]);
            (id, SeamNode::agree_over(keys, id, cfg, replica, rate))
        })
        .collect()
}

/// pe-agree's framing of one entry, as its author sends it.
fn agree_frame(e: &SignedEntry) -> Vec<u8> {
    pe_agree::codec::encode(&pe_agree::codec::Wire::Entries(vec![e.clone()]))
}

fn agree_targets() -> Vec<Target<pe_agree::Node>> {
    vec![
        Target { name: "pe-agree, relay", nodes: |k, n| agree_nodes(k, n, true), frame_entry: agree_frame },
        Target { name: "pe-agree, fetch only", nodes: |k, n| agree_nodes(k, n, false), frame_entry: agree_frame },
    ]
}

fn lockstep_nodes(keys: &TestKeys, n: u32, relay: bool, defect: bool) -> BTreeMap<NodeId, SeamNode<LockstepAgreement>> {
    if defect {
        lockstep_with(keys, n, |a| (a.relay, a.settle_without_holding) = (false, true))
    } else if relay {
        lockstep_with(keys, n, |_| {})
    } else {
        lockstep_with(keys, n, |a| a.relay = false)
    }
}

fn targets() -> Vec<Target<LockstepAgreement>> {
    vec![
        Target {
            name: "lockstep, relay and fetch",
            nodes: |k, n| lockstep_nodes(k, n, true, false),
            frame_entry: LockstepAgreement::entry_message,
        },
        Target {
            name: "lockstep, fetch only",
            nodes: |k, n| lockstep_nodes(k, n, false, false),
            frame_entry: LockstepAgreement::entry_message,
        },
        Target {
            name: "lockstep, trims below the signed frame",
            nodes: |k, n| lockstep_with(k, n, |a| a.trim_below_signed = true),
            frame_entry: LockstepAgreement::entry_message,
        },
    ]
}

fn judge(r: &Run, n: u32) -> Vec<Violation> {
    let ids: Vec<NodeId> = (1..=n).collect();
    let genesis = KvReplica::new(&ids, &Template::AllAdmin, &[OBJ]);
    judge_settled(r, genesis, SIG_EVERY)
}

/// Honest traffic over a jittery, lossy link.
fn clean<A: Agreement>(t: &Target<A>) -> Vec<Violation> {
    let keys = TestKeys::new(41, 3);
    let mut sc = Scenario::new(41, 3 * SEC)
        .at(frame_at(10), 1, Op::Set { obj: OBJ, field: 0, value: 4 })
        .at(frame_at(11), 2, Op::Add { obj: OBJ, field: 0, delta: 1 })
        .at(frame_at(40), 3, Op::Create { obj: 11 });
    sc.link =
        LinkCfg { delay_ns: 20 * MS, jitter_ns: 10 * MS, loss: Loss::Bernoulli { ppm: 10_000 }, ..Default::default() };
    let r = run(&sc, (t.nodes)(&keys, 3));
    // A session that made progress: settled to frame 90 or more of 180 in 3 s, and signed at least 5 frames. The
    // settled frame can rise several steps at once, so it counts frames.
    for n in 1..=3 {
        let settled =
            r.trace.of(n).filter_map(|x| if let Ev::Settled { frame, .. } = x.ev { Some(frame) } else { None }).max();
        assert!(settled.is_some_and(|f| f >= 15 * 6), "{}: member {n} settled to {settled:?}", t.name);
        let signed = r.trace.of(n).filter(|x| matches!(x.ev, Ev::SigRoot { .. })).count();
        assert!(signed >= 5, "{}: member {n} signed {signed} frames", t.name);
    }
    judge(&r, 3)
}

/// A faulty author's chain with a hole, its later entries sent to one member only, the hole filled late.
fn hole<A: Agreement>(t: &Target<A>, nodes: BTreeMap<NodeId, SeamNode<A>>, keys: &TestKeys) -> Run {
    let sorted = keys.sorted_keys();
    let m = (0..3).find(|&j| keys.key(j) == sorted[2]).unwrap_or(0);
    let mut chain = EntryBuilder::new(keys, m);
    let e1 = chain.next(Class::Edit, Frame(30), payload(&[Op::Set { obj: OBJ, field: 0, value: 1 }]));
    let e2 = chain.next(Class::Edit, Frame(31), payload(&[Op::Set { obj: OBJ, field: 1, value: 2 }]));
    let e3 = chain.next(Class::Edit, Frame(32), payload(&[Op::Set { obj: OBJ, field: 2, value: 3 }]));
    let send = |to: NodeId, f: u64, e: &SignedEntry| NodeFault::Send {
        from: 3,
        to,
        at: frame_at(f),
        bytes: (t.frame_entry)(e),
    };
    let mut sc = Scenario::new(42, 3 * SEC);
    sc.link = LinkCfg { delay_ns: 10 * MS, ..Default::default() };
    for to in [1, 2, 3] {
        sc = sc.fault(send(to, 30, &e1));
    }
    for to in [1, 3] {
        sc = sc.fault(send(to, 32, &e3));
    }
    for to in [2, 3] {
        sc = sc.fault(send(to, 50, &e2));
    }
    sc.faulty.insert(3);
    run(&sc, nodes)
}

/// A valid entry back-dated below the settled frame: held and never served (the mock: covered by no settled mark;
/// pe-agree: voided as back-stamped).
fn back_dated<A: Agreement>(t: &Target<A>) -> Vec<Violation> {
    let keys = TestKeys::new(43, 4);
    let sorted = keys.sorted_keys();
    let m = (0..4).find(|&j| keys.key(j) == sorted[3]).unwrap_or(0);
    let e =
        EntryBuilder::new(&keys, m).next(Class::Edit, Frame(2), payload(&[Op::Set { obj: OBJ, field: 0, value: 9 }]));
    let mut sc = Scenario::new(43, 2 * SEC);
    for to in [1, 2, 3] {
        sc = sc.fault(NodeFault::Send { from: 4, to, at: SEC, bytes: (t.frame_entry)(&e) });
    }
    sc.faulty.insert(4);
    let r = run(&sc, (t.nodes)(&keys, 4));
    judge(&r, 4)
}

#[test]
fn every_agreement_keeps_the_entry_source_contract() {
    for t in targets() {
        for (scenario, vs) in [
            ("clean", clean(&t)),
            ("hole", {
                let keys = TestKeys::new(42, 3);
                let r = hole(&t, (t.nodes)(&keys, 3), &keys);
                judge(&r, 3)
            }),
            ("back-dated", back_dated(&t)),
        ] {
            assert!(vs.is_empty(), "{} / {scenario}: {vs:#?}", t.name);
        }
    }
}

#[test]
fn pe_agree_keeps_the_entry_source_contract() {
    for t in agree_targets() {
        for (scenario, vs) in [
            ("clean", clean(&t)),
            ("hole", {
                let keys = TestKeys::new(42, 3);
                let r = hole(&t, (t.nodes)(&keys, 3), &keys);
                judge(&r, 3)
            }),
            ("back-dated", back_dated(&t)),
        ] {
            assert!(vs.is_empty(), "{} / {scenario}: {vs:#?}", t.name);
        }
    }
}

#[test]
fn p4s_bites_on_settling_without_the_entries() {
    // The control (M2 F6 H): member 3's author signs an entry stamped ahead of the settled frame (frame 60) and sends
    // it at frame 50 to members 2 and 3 only. With no relay and no fetch, member 1 never holds it; once member 3's
    // mark names it, an honest member 1 can't settle past it (the mock stalls, P8), but the d1 defect settles anyway.
    // Member 1 then serves a set the others don't below the signature frames they all pass (P4s).
    let keys = TestKeys::new(44, 3);
    let sorted = keys.sorted_keys();
    let m = (0..3).find(|&j| keys.key(j) == sorted[2]).unwrap_or(0);
    let e =
        EntryBuilder::new(&keys, m).next(Class::Edit, Frame(60), payload(&[Op::Set { obj: OBJ, field: 0, value: 7 }]));
    // 5 s, not less: member 1 stalls at frame 66 (about 1.1 s) and the mock reports a pause only once it lags by its
    // 2 s window, at about 3.1 s. A 3 s run ends before that, and the honest twin's P8 check then fails.
    let mut sc = Scenario::new(44, 5 * SEC);
    sc.link = LinkCfg { delay_ns: 10 * MS, ..Default::default() };
    for to in [2, 3] {
        sc = sc.fault(NodeFault::Send { from: 3, to, at: frame_at(50), bytes: LockstepAgreement::entry_message(&e) });
    }
    sc.faulty.insert(3);
    let defect = |a: &mut LockstepAgreement| (a.relay, a.fetch, a.settle_without_holding) = (false, false, true);
    let r = run(&sc, lockstep_with(&keys, 3, defect));
    let vs = props::p4s_served_equal(&r.trace);
    assert!(vs.iter().any(|v| v.prop == Prop::P4 && v.node.is_some()), "{vs:#?}");
    // Without the defect, the same run stalls member 1 at the entry instead (P8), and serves no other set (P4s).
    let honest = |a: &mut LockstepAgreement| (a.relay, a.fetch) = (false, false);
    let r = run(&sc, lockstep_with(&keys, 3, honest));
    assert!(props::p4s_served_equal(&r.trace).is_empty());
    assert!(!props::p8_no_pause(&r.trace).is_empty(), "member 1 stalls");
}

#[test]
fn p15_bites_on_a_kept_from_that_lies() {
    // The retention control: the source trims below the signed frame but says it keeps everything.
    let keys = TestKeys::new(41, 3);
    let t = Target {
        name: "lying kept_from",
        nodes: |k, n| lockstep_with(k, n, |a| (a.trim_below_signed, a.kept_from_lies) = (true, true)),
        frame_entry: LockstepAgreement::entry_message,
    };
    let sc = Scenario::new(41, 2 * SEC).at(frame_at(10), 1, Op::Set { obj: OBJ, field: 0, value: 4 });
    let r = run(&sc, (t.nodes)(&keys, 3));
    let vs = props::p15_source_contract(&r.trace);
    assert!(vs.iter().any(|v| v.detail.starts_with("kept_from")), "{vs:#?}");
}

#[test]
fn a_time_cap_keeps_the_source_contract() {
    // A cap of two frames trims history long before it settles (M2 F6 H: there is no floor to be damaged below; the
    // replica signs nothing it can't read). The source still keeps its contract.
    let keys = TestKeys::new(41, 3);
    let nodes = lockstep_with(&keys, 3, |a| a.trim_cap = Some(2));
    let sc = Scenario::new(41, 2 * SEC).at(frame_at(10), 1, Op::Set { obj: OBJ, field: 0, value: 4 });
    let r = run(&sc, nodes);
    let vs = props::p15s_source_contract(&r.trace);
    assert!(vs.is_empty(), "{vs:#?}");
}

#[test]
fn p15_bites_on_a_frame_dropped_above_kept_from() {
    // A source that keeps kept_from and the final frame's predecessor but not frame 20 (no cut ends at 21, and the
    // replica stalls there, so finals stop at 18): the rotating probe up to the present finds it.
    let keys = TestKeys::new(41, 3);
    let nodes = lockstep_with(&keys, 3, |a| a.drop_frame = Some(20));
    let sc = Scenario::new(41, 2 * SEC).at(frame_at(10), 1, Op::Set { obj: OBJ, field: 0, value: 4 });
    let r = run(&sc, nodes);
    let vs = props::p15_source_contract(&r.trace);
    assert!(vs.iter().any(|v| v.detail.contains("frame 20 is at or above kept_from")), "{vs:#?}");
}

#[test]
fn pe_agree_reports_the_reason_for_a_kept_void() {
    let keys = TestKeys::new(43, 4);
    let author = keys.sorted_keys()[3];
    let member = (0..4).find(|&i| keys.key(i) == author).expect("member 4's key");
    let mut chain = EntryBuilder::new(&keys, member);
    // Send both entries at once. The second is stamped below the first on the same chain, so it is voided as
    // back-stamped while its own frame is still kept.
    let edit = |value| payload(&[Op::Set { obj: OBJ, field: 0, value }]);
    let first = chain.next(Class::Edit, Frame(2), edit(1));
    let back_stamped = chain.next(Class::Edit, Frame(1), edit(2));
    let mut sc = Scenario::new(43, 2 * SEC);
    for to in 1..=4 {
        for entry in [&first, &back_stamped] {
            sc = sc.fault(NodeFault::Send { from: 4, to, at: frame_at(1), bytes: agree_frame(entry) });
        }
    }
    sc.faulty.insert(4);
    let r = run(&sc, agree_nodes(&keys, 4, true));
    let voided = trace_seq(&back_stamped.id());
    for node in 1..=3 {
        assert!(
            r.trace
                .of(node)
                .any(|x| matches!(x.ev, Ev::Voided { entry, .. } if entry.author == 4 && entry.seq == voided)),
            "member {node} saw no void for the back-stamped entry"
        );
    }
    let violations = props::p15_source_contract(&r.trace);
    assert!(violations.is_empty(), "{violations:#?}");
}
