//! (Stamp-ahead item, design note stamp-ahead-design-d2.md) An entry stamped more than `stamp_ahead_s` past this
//! member's present links in chain order as any entry does, but is held back: it takes no effect at its frame until
//! this member's present comes within `stamp_ahead_s` of its stamp. So a stamp near `u64::MAX` enters no arithmetic,
//! and a fast clock stays its owner's fault.

use super::*;
use pe_seams::{FaultKind, SubmitError};

/// n = 4 (seed 571), 60 Hz. Member 3 is idle; node 0 is handed an entry of member 3's stamped 15 s past node 0's
/// present (beyond the 10 s default). It isn't in effect at its frame on arrival, nor 4 s later; once node 0's present
/// is within 10 s of its stamp, it is. Red before: it was in effect at its frame on arrival.
#[test]
fn an_entry_stamped_far_ahead_takes_effect_only_once_the_present_is_within_reach() {
    let mut s = Sim::new(4, 571);
    s.every_ms[3] = 0;
    s.run(1_000);
    let rate = u64::from(s.clock.0);
    let k3 = s.keys.key(3);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let stamp = Frame(present.0 + 15 * rate);
    let mut twin = s.builders[3].clone();
    let e = twin.next(Class::Input, stamp, Bytes::from(vec![9u8; 8]));
    let id = e.id();
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e])));
    s.nodes[0].receive(k3, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let in_effect = |s: &Sim| {
        pe_seams::EntrySource::entries_at(&s.nodes[0], stamp).is_some_and(|es| es.iter().any(|e| e.id() == id))
    };
    let t = s.now / MS;
    s.run(t + 100);
    assert!(!in_effect(&s), "in effect at its frame on arrival, 15 s ahead of the present");
    s.run(t + 4_000);
    assert!(!in_effect(&s), "in effect 11 s ahead of the present");
    s.run(t + 5_500);
    assert!(in_effect(&s), "not in effect once the present is within 10 s of its stamp");
}

/// (@design-reviewer's liveness row) n = 4 (seed 572): member 3, which sets no bound of its own, signs an entry at
/// `u64::MAX` and then goes on signing at its present (those are back-stamped, so void). The others hold it back, raise
/// `Refused{StampAhead}` once, count no fault, and their settled frames keep up with the present: the held-back head
/// counts at most up to the present (plus the tolerance), so member 3 holds nothing back.
#[test]
fn the_settled_frame_keeps_moving_after_an_entry_stamped_at_the_last_frame() {
    let mut s = Sim::with_each(4, 572, |i, c| {
        if i == 3 {
            c.stamp_ahead_s = f64::INFINITY;
        }
    });
    s.run(1_000);
    let wild = s.builders[3].next_unsigned(Class::Input, Frame(u64::MAX), vec![0u8; 8].into());
    let wild = s.nodes[3].submit(wild).expect("member 3 sets no bound");
    s.submitted[3].push(wild.id());
    s.submitted_at[3].push(Frame(u64::MAX));
    s.run(11_000);
    let rate = u64::from(s.clock.0);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    for i in 0..3 {
        let held = s.nodes[i].held_ahead();
        let in_effect = s.nodes[i].entries_at(Frame(u64::MAX)).is_some_and(|v| v.iter().any(|e| e.id() == wild.id()));
        let settled = s.nodes[i].settled_frame();
        let raised =
            s.events[i].iter().filter(|e| matches!(e, AgreeEvent::Refused { kind: FaultKind::StampAhead, .. })).count();
        let faults = s.events[i].iter().filter(|e| matches!(e, AgreeEvent::Fault(_))).count();
        eprintln!(
            "member {i}: held {held:?}, in effect {in_effect}, settled {settled:?} at {present:?}, raised {raised}"
        );
        assert!(held.0 >= 1 && !in_effect, "member {i}: the entry at u64::MAX isn't held back");
        assert_eq!((raised, faults), (1, 0), "member {i}: one StampAhead event and no fault");
        assert!(settled.0 + rate >= present.0, "member {i}: the settled frame fell behind: {settled:?} at {present:?}");
    }
}

/// (@design-reviewer's skew row, and its L1 backlog) n = 4 (seed 573): member 3's clock runs 15 s ahead (it stamps
/// 15 s past the shared present and sets no bound of its own). The others hold its entries back and put each in effect
/// 5 s after it arrives (once their present is within 10 s); their settled frames keep up meanwhile, nothing of member
/// 3's is shed, and every member ends with the same log.
#[test]
fn a_member_whose_clock_runs_fifteen_seconds_ahead_holds_nobody_back() {
    let mut s = Sim::with_each(4, 573, |i, c| {
        if i == 3 {
            c.stamp_ahead_s = f64::INFINITY;
        }
    });
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 4];
    s.stamp_lead[3] = 15 * 60;
    s.run(20_000);
    // Member 3's entries of the last 5 s are held back here (stamped past the present plus 10 s), its earlier ones in
    // effect.
    for i in 0..3 {
        let (held, _) = s.nodes[i].held_ahead();
        assert!((250..=350).contains(&held), "member {i}: {held} held back, want about 5 s of member 3's entries");
    }
    s.run(30_000);
    let rate = u64::from(s.clock.0);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    for i in 0..3 {
        let settled = s.nodes[i].settled_frame();
        eprintln!("member {i}: settled {settled:?} at {present:?}, held {:?}", s.nodes[i].held_ahead());
        assert!(settled.0 + rate >= present.0, "member {i}: the settled frame fell behind: {settled:?} at {present:?}");
        assert_eq!(s.nodes[i].shed_entries(), 0, "member {i}: shed member 3's entries");
    }
    let all: Vec<usize> = (0..4).collect();
    s.assert_same_final_log_among(&all, Frame(present.0.saturating_sub(20 * rate)));
}

/// (@engine-architect's row) Members with different bounds decide the same: member 0 holds a far entry back (10 s),
/// member 1 sets no bound. n = 4 (seed 574): member 3 is idle; nodes 0-2 are handed a twin chain of member 3's: an
/// entry 60 s ahead, then three stamped at the present (back-stamped behind it). Every member voids the three alike,
/// whatever its bound. Returns each of nodes 0-2's void reasons for the three.
fn different_bounds(park: bool) -> Vec<Vec<Option<pe_seams::agree::VoidReason>>> {
    let mut s = Sim::with_each(4, 574, |i, c| {
        if i == 1 {
            c.stamp_ahead_s = f64::INFINITY;
        }
    });
    s.nodes[0].park_beside_chain = park;
    s.every_ms[3] = 0;
    s.run(1_000);
    let rate = u64::from(s.clock.0);
    let k3 = s.keys.key(3);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let mut twin = s.builders[3].clone();
    let mut es = vec![twin.next(Class::Input, Frame(present.0 + 60 * rate), Bytes::from(vec![1u8; 8]))];
    for k in 0..3u8 {
        es.push(twin.next(Class::Input, Frame(present.0 + u64::from(k)), Bytes::from(vec![2 + k; 8])));
    }
    let after: Vec<EntryRef> = es[1..].iter().map(|e| e.id()).collect();
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(es)));
    for i in 0..3 {
        s.nodes[i].receive(k3, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    }
    let t = s.now / MS;
    s.run(t + 500);
    (0..3).map(|i| after.iter().map(|id| pe_seams::EntrySource::void_reason(&s.nodes[i], id)).collect()).collect()
}

#[test]
fn members_with_different_bounds_void_a_far_entrys_successors_alike() {
    let v = different_bounds(false);
    eprintln!("void reasons per member: {v:?}");
    let back = Some(pe_seams::agree::VoidReason::BackStamped);
    assert!(v.iter().all(|m| m.iter().all(|r| *r == back)), "not every member voided them BackStamped: {v:?}");
}

/// The control: a member that parks the far entry beside its chain leaves its successors undecided there, while the
/// others void them: the members split. Red, as the design note says.
#[test]
fn parked_beside_its_chain_a_far_entry_splits_the_members() {
    let v = different_bounds(true);
    eprintln!("void reasons per member, member 0 parking: {v:?}");
    assert_ne!(v[0], v[1], "parking beside the chain should leave member 0's verdicts undecided: {v:?}");
}

/// An honest stamp lead (pe-app's largest, 3 s) plus the frame tolerance is never held back. n = 4 (seed 575), member
/// 3 stamping 3.1 s ahead.
#[test]
fn an_honest_stamp_lead_is_never_held_back() {
    let mut s = Sim::new(4, 575);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 4];
    s.stamp_lead[3] = 186;
    s.run(8_000);
    for i in 0..3 {
        assert_eq!(s.nodes[i].held_ahead().0, 0, "member {i} held back an honest lead");
        let raised = s.events[i].iter().any(|e| matches!(e, AgreeEvent::Refused { kind: FaultKind::StampAhead, .. }));
        assert!(!raised, "member {i} raised StampAhead for an honest lead");
    }
}

/// (@design-reviewer's L2, @engine-architect's fork row) A held-back entry on a fork's losing branch never takes effect.
/// n = 4 (seed 576): member 3 is idle; nodes 0 and 1 are handed two branches at member 3's next seq: a far-ahead one
/// (15 s) that loses the fork (its id sorts higher), handed first so it links and is held back, then a sibling at the
/// present, which takes the chain off it. Once the present is within reach of the far stamp, only the sibling is in
/// effect on either node. Red with the linked-path check at release removed.
///
/// (@neon-reviewer's High and Medium 2) Node 1 sets no bound, so it has the far entry in effect, not held back: once
/// the sibling wins, both void it as `Fork`, and node 0's held-back set is empty right after the refork.
#[test]
fn a_held_back_entry_on_a_losing_branch_never_takes_effect() {
    let mut s = Sim::with_each(4, 576, |i, c| {
        if i == 1 {
            c.stamp_ahead_s = f64::INFINITY;
        }
    });
    s.clock = Clock(60);
    s.every_ms[3] = 0;
    s.run(1_000);
    let k3 = s.keys.key(3);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let far = Frame(present.0 + 15 * 60);
    let eb = s.builders[3].clone().next(Class::Input, present, Bytes::from(vec![0u8; 8]));
    // The far entry on the losing branch: a payload whose id sorts above the sibling's (the lower id wins).
    let ea = (1..=255u8)
        .map(|k| s.builders[3].clone().next(Class::Input, far, Bytes::from(vec![k; 8])))
        .find(|e| e.id() > eb.id())
        .expect("a payload whose entry loses the fork");
    let (ida, idb) = (ea.id(), eb.id());
    // The far entry first, alone: it links and is held back.
    let first = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![ea])));
    for i in 0..2 {
        s.nodes[i].receive(k3, Lane::Action, &first, HostTime(s.now)).expect("taken");
    }
    let t = s.now / MS;
    s.run(t + 200);
    assert_eq!(s.nodes[0].held_ahead().0, 1, "member 0: the far entry isn't held back");
    assert_eq!(s.nodes[1].held_ahead().0, 0, "member 1 sets no bound: the far entry is in effect there");
    // Then its sibling, which wins the fork: the far entry is off the linked path while still held back.
    let second = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![eb])));
    for i in 0..2 {
        s.nodes[i].receive(k3, Lane::Action, &second, HostTime(s.now)).expect("taken");
    }
    assert_eq!(s.nodes[0].held_ahead().0, 0, "the refork left the losing entry held back");
    let fork = Some(pe_seams::agree::VoidReason::Fork);
    for i in 0..2 {
        let r = pe_seams::EntrySource::void_reason(&s.nodes[i], &ida);
        assert_eq!(r, fork, "member {i}: the far entry on the losing branch isn't void as Fork");
    }
    let t = s.now / MS;
    s.run(t + 6_000);
    let in_effect = |s: &Sim, i: usize, id: EntryRef, f: Frame| {
        s.nodes[i].entries_at(f).is_some_and(|v| v.iter().any(|e| e.id() == id))
    };
    for i in 0..2 {
        let (a_in, b_in) = (in_effect(&s, i, ida, far), in_effect(&s, i, idb, present));
        eprintln!("member {i}: far (losing) in effect {a_in}, sibling (winning) in effect {b_in}");
        assert!(!a_in, "member {i}: the held-back entry on the losing branch took effect");
        assert!(b_in, "member {i}: the winning sibling isn't in effect");
    }
}

/// (@design-reviewer's L4) A member never signs an entry the others would hold back.
#[test]
fn submit_refuses_an_own_stamp_past_reach() {
    let mut s = Sim::new(3, 577);
    s.run(1_000);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let rate = u64::from(s.clock.0);
    let e = s.builders[0].next_unsigned(Class::Input, Frame(present.0 + 11 * rate), vec![0u8; 8].into());
    assert_eq!(s.nodes[0].submit(e).err(), Some(SubmitError::StampAhead));
}

/// (@neon-reviewer's High) A re-base never leaves an entry both held back and in effect. A node that hasn't ticked
/// (no present: its reach is its start frame plus 10 s) holds back an entry 15 s past its start; a re-base to a frame
/// 9 s on brings it within reach, and the re-link puts it in effect. After the next tick it is in effect once at its
/// frame. Red before: the re-base kept it held back too, and the tick put it in effect a second time.
#[test]
fn a_rebase_never_leaves_an_entry_held_back_and_in_effect() {
    let (keys, mut node, _) = lone_node(10);
    let rate = 60u64;
    let mut b = EntryBuilder::new(&keys, 1);
    let far = Frame(15 * rate);
    let e = b.next(Class::Input, far, Bytes::from_static(b"x"));
    let id = e.id();
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e])));
    let _ = node.receive(keys.key(1), Lane::Action, &bytes, HostTime(0));
    assert_eq!(node.held_ahead().0, 1, "held back before the re-base");
    let table = GovTable::of_rights(Frame(9 * rate), keys.sorted_keys().into_iter().map(|k| (k, 1)));
    node.rebase(crate::JoinBase { frame: Frame(9 * rate), table, heads: Vec::new() });
    let _ = node.tick(HostTime(9 * SEC), &Clock(60));
    let n = node.entries_at(far).map_or(0, |v| v.iter().filter(|x| x.id() == id).count());
    assert_eq!(n, 1, "in effect {n} times at its frame");
    assert_eq!(node.held_ahead().0, 0);
}

/// (@neon-reviewer's Medium 3) Before the first tick a far stamp buys no queue room either: the span runs from the
/// start frame, the stamp counted at most to the start frame plus 10 s. A lone node that hasn't ticked; an author spends
/// its burst at frame 0, then sends three times 10 s of its rate stamped 60 s on. Red before: the span ran to the raw
/// stamp.
#[test]
fn before_the_first_tick_a_far_stamped_batch_buys_no_queue_room() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node(11);
    let budget = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut()).rate_budget(60);
    let mut b = EntryBuilder::new(&keys, 1);
    let at = HostTime(0);
    let send = |node: &mut Node, es: Vec<pe_seams::SignedEntry>| {
        for c in es.chunks(64) {
            let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(c.to_vec())), at);
        }
    };
    send(&mut node, (0..budget.burst).map(|_| b.next(Class::Input, Frame(0), Bytes::from_static(b"x"))).collect());
    let room = budget.per_s as usize * 10;
    let es = (0..3 * room).map(|i| b.next(Class::Input, Frame(3_600 + (i / 4) as u64), Bytes::from_static(b"x")));
    send(&mut node, es.collect());
    let (waiting, shed) = (node.deferred_entries(), node.shed_entries());
    let bound = 2 * budget.burst as usize + room;
    eprintln!("before the first tick: {waiting} waiting, {shed} shed (bound {bound})");
    assert!(waiting <= bound, "{waiting} waiting before the first tick, more than {bound}");
}

/// The setting's check: below pe-app's largest lead plus the frame tolerance, or NaN, is refused.
#[test]
fn stamp_ahead_s_below_the_largest_lead_is_refused() {
    let (keys, _, _) = lone_node(12);
    let cfg = |s: f64| {
        let mut c = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut());
        c.stamp_ahead_s = s;
        c.validate()
    };
    assert!(cfg(10.0).is_ok());
    assert!(cfg(f64::INFINITY).is_ok());
    for bad in [3.0, 0.0, -1.0, f64::NAN] {
        assert!(matches!(cfg(bad), Err(crate::node::ConfigError::StampAhead { .. })), "{bad} wasn't refused");
    }
}

/// (@engine-architect's row) A bound only changes timing, also for a departed author. n = 4 (seed 578), 60 Hz: member
/// 3 is idle; nodes 0 (bound 10 s) and 1 (unbounded) are handed member 3's entry 20 s ahead. Member 0 kicks member 3,
/// the kick settles, and member 0 admits it again, below the entry's stamp (an ordinary rejoin). Past the stamp, nodes
/// 0 and 1 hold the same entries at that frame. Red with a held-back entry dropped once its author's exit settled.
#[test]
fn a_departed_author_s_held_back_entry_is_decided_alike_whatever_the_bound() {
    use pe_seams::{Remove, RemoveReason};
    let mut s = Sim::with_each(4, 578, |i, c| {
        if i == 1 {
            c.stamp_ahead_s = f64::INFINITY;
        }
    });
    s.clock = Clock(60);
    s.every_ms[3] = 0;
    s.run(1_000);
    let k3 = s.keys.key(3);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let far = Frame(present.0 + 20 * 60);
    let e = s.builders[3].clone().next(Class::Input, far, Bytes::from(vec![7u8; 8]));
    let id = e.id();
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e])));
    for i in 0..2 {
        s.nodes[i].receive(k3, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    }
    let t = s.now / MS;
    s.run(t + 200);
    assert_eq!((s.nodes[0].held_ahead().0, s.nodes[1].held_ahead().0), (1, 0), "held back at node 0 only");
    // Member 0 kicks member 3, and the kick settles.
    let at = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = Remove { key: k3, reason: RemoveReason::Admin }.encode();
    let kick = s.builders[0].next_unsigned(Class::Protocol, at, payload);
    let kick = s.nodes[0].submit(kick).expect("own Remove");
    s.submitted[0].push(kick.id());
    s.submitted_at[0].push(at);
    let t = s.now / MS;
    s.run(t + 2_000);
    assert!(!Agreement::present(&s.nodes[0]).contains(&k3), "member 3 still present after the kick");
    assert!(s.nodes[0].settled_frame() > at, "the kick hasn't settled");
    // Admitted again, below the far entry's stamp.
    let _ = admit(&mut s, 0, 3, 1);
    let readmit = *s.submitted_at[0].last().unwrap();
    assert!(readmit < far, "re-admitted at {readmit:?}, below the entry's {far:?}");
    let t = s.now / MS;
    s.run(t + 20_000);
    let now = s.clock.frame_at(HostTime(s.now)).unwrap();
    assert!(now > far, "the run passed the entry's stamp");
    let at_far = |i: usize| s.nodes[i].entries_at(far).map(|v| v.iter().any(|x| x.id() == id));
    eprintln!("re-admitted at {readmit:?}; at {far:?}: node 0 {:?}, node 1 {:?}", at_far(0), at_far(1));
    assert_eq!(at_far(0), at_far(1), "the two bounds decided the departed author's entry differently");
}
