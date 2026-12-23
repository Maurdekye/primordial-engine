//! A member that closes its chain and starts another without a new admission (M3 A8, 1c-2;
//! [`pe_seams::Agreement::start_chain`]): back after a long gap, so what it does now needn't wait for what it did meanwhile.

use super::*;
use crate::codec::MAX_ANN_CHAINS;
use pe_log::ChainKey;

/// Member `i` closes its chain and goes on on another, its `k`th. Whether it could.
fn start(s: &mut Sim, i: usize, k: u32) -> bool {
    let started = Agreement::start_chain(&mut s.nodes[i]);
    if started {
        s.builders[i] = EntryBuilder::restarted(&s.keys, i, k);
    }
    started
}

fn chain_of(s: &Sim, i: usize) -> ChainKey {
    ChainKey { author: s.keys.key(i), chain: s.builders[i].chain() }
}

fn run_on(s: &mut Sim, ms: i64) {
    let t = s.now / MS;
    s.run(t + ms);
}

fn nobody_is_blamed(s: &Sim) {
    for (i, events) in s.events.iter().enumerate() {
        let broken: Vec<_> = events.iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. })).collect();
        assert!(broken.is_empty(), "member {i}: {broken:?}");
    }
}

/// Member 1, two entries a frame, is away for a minute. Back, it starts a chain: member 0 links what it does now within a
/// second, with thousands of the closed chain's entries still on their way, and h waits for those. Then all of both
/// chains is at both, h goes on, and nobody is blamed. Red without the new chain: the first action after the return is
/// linked only once the whole minute is.
#[test]
fn a_returner_s_new_chain_is_linked_before_its_closed_one_is_here() {
    let mut s = Sim::new(2, 9401);
    s.per_frame = vec![Some((2, 0)); 2];
    s.partition = Some((1, 3_000, 63_000));
    s.run(63_000);
    let (old, made) = (chain_of(&s, 1), s.nodes[1].own_head().expect("its chain").1);
    assert!(start(&mut s, 1, 1));
    let new = chain_of(&s, 1);
    run_on(&mut s, 1_000);
    let (at_old, at_new) = (s.nodes[0].linked_seq(&old), s.nodes[0].linked_seq(&new));
    eprintln!("1 s after the return member 0 links {at_old} of {made} on the closed chain, {at_new} on the new one");
    assert!(at_new >= 60, "the new chain's entries wait: {at_new} linked after 1 s");
    assert!(at_old + 1_000 < made, "the closed chain is all here already: the row doesn't bite");
    let back = Frame(63 * 60);
    assert!(s.final_frame(0) < back, "h went past entries still on their way: {:?}", s.final_frame(0));
    run_on(&mut s, 60_000);
    assert_eq!(s.nodes[0].linked_seq(&old), made, "the closed chain, all of it");
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    for i in 0..2 {
        assert!(s.final_frame(i).0 + 120 > present.0, "member {i}'s h stands at {:?} of {present:?}", s.final_frame(i));
    }
    s.assert_same_served_below(&[0, 1], Frame(120 * 60));
    nobody_is_blamed(&s);
}

/// Ten gaps in one admission, with links of 40 ms, entries every 20 ms, and a third member that hears every
/// announcement by a slow link, so it judges each against entries that came before and after it. Seven chains are closed,
/// as many as an announcement can name beside the current one; the last three returns stay on the chain in use. Nobody
/// is blamed, and h goes on. Red with only the four longest chains named: a chain left out is a broken promise.
#[test]
fn ten_returns_in_one_admission_break_no_promise() {
    let mut s = Sim::new(3, 9402);
    s.every_ms = vec![20; 3];
    s.slow_links = vec![(1, 2, 400, 200)];
    let mut chains = vec![chain_of(&s, 1)];
    for k in 1..=10u32 {
        let t = s.now / MS;
        s.partition = Some((1, t + 1_500, t + 3_500));
        s.run(t + 3_500);
        let started = start(&mut s, 1, k);
        assert_eq!(started, (k as usize) < MAX_ANN_CHAINS, "return {k}");
        if started {
            chains.push(chain_of(&s, 1));
        }
    }
    run_on(&mut s, 10_000);
    assert_eq!(chains.len(), MAX_ANN_CHAINS);
    nobody_is_blamed(&s);
    let own = s.nodes[1].announcements().into_iter().find(|h| h.author == s.keys.key(1)).expect("its own");
    for (k, c) in chains.iter().enumerate() {
        assert!(own.chains.iter().any(|h| h.chain == c.chain), "chain {k} isn't named: {:?}", own.chains);
    }
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    for i in 0..3 {
        assert!(s.final_frame(i).0 + 180 > present.0, "member {i}'s h stands at {:?} of {present:?}", s.final_frame(i));
    }
    s.assert_same_served_below(&[0, 1, 2], Frame(present.0 - 300));
}

/// Between a closed chain and the first entry of the next, a member announces the closed one at its last entry and a
/// next-stamp frame past it, so at no frame do entries of both apply. Nothing goes on the closed chain any more, nor on a new
/// one from its start; and the new one starts pacing afresh. With no entry yet, there is no chain to close.
#[test]
fn a_closed_chain_takes_no_more_and_the_next_starts_above_it() {
    let mut s = Sim::new(2, 9403);
    assert!(!Agreement::start_chain(&mut s.nodes[1]), "no entry yet");
    s.per_frame = vec![Some((2, 0)); 2];
    s.run(10_000);
    let (old, seq) = s.nodes[1].own_head().expect("its chain");
    let last = *s.submitted_at[1].last().unwrap();
    let mut on_the_old = s.builders[1].clone();
    assert!(start(&mut s, 1, 1));
    assert!(!Agreement::start_chain(&mut s.nodes[1]), "nothing on the new one yet");
    let own = |s: &Sim| s.nodes[1].announcements().into_iter().find(|h| h.author == s.keys.key(1)).expect("its own");
    let h = own(&s);
    assert!(h.next > last, "next {:?} against the last stamp {last:?}", h.next);
    assert!(h.chains.iter().any(|c| c.chain == old.chain && c.seq == seq), "{:?}", h.chains);
    let e = on_the_old.next_unsigned(Class::Input, h.next, Bytes::from_static(b"x"));
    assert!(matches!(s.nodes[1].submit(e), Err(pe_seams::SubmitError::NotNext)), "the closed chain takes no more");
    let e = EntryBuilder::new(&s.keys, 1).next_unsigned(Class::Input, h.next, Bytes::from_static(b"x"));
    assert!(matches!(s.nodes[1].submit(e), Err(pe_seams::SubmitError::NotNext)), "nor its first entry again");
    let e = s.builders[1].clone().next_unsigned(Class::Input, last, Bytes::from_static(b"x"));
    assert!(
        matches!(s.nodes[1].submit(e), Err(pe_seams::SubmitError::BelowOwnStamp)),
        "nor the new one at its last stamp"
    );
    // The link goes: the new chain's entries are missed at once, though it is still shorter than the old one. Red with
    // pacing going on with the closed chain's numbers: its last receipt reads as holding all of the new one.
    run_on(&mut s, 2_000);
    let t = s.now / MS;
    s.partition = Some((1, t, t + 6_000));
    s.run(t + 6_000);
    assert!(s.nodes[1].own_head().expect("the new chain").1 < seq, "the row needs the new chain the shorter one");
    assert!(s.nodes[1].backlog() > 200, "6 s on the new chain unheard read as {} waiting", s.nodes[1].backlog());
    nobody_is_blamed(&s);
}

/// A member back after 20 s starts a chain and leaves at once. Its `Leave`, on the new chain, is at the other in a moment,
/// but links there only once the closed chain is: until then the leaver is present and h waits for its work, and its leave
/// isn't settled. Red with the ends it names ignored (@world-chunks): the leaver goes, h passes to the present, and its
/// 20 s come in below it, where nothing re-runs them.
#[test]
fn a_leave_right_after_a_return_waits_for_the_closed_chain() {
    let mut s = Sim::new(2, 9404);
    s.per_frame = vec![Some((2, 0)); 2];
    s.partition = Some((1, 2_000, 22_000));
    s.run(22_000);
    let back = s.clock.frame_at(HostTime(s.now)).unwrap();
    let (old, made) = (chain_of(&s, 1), s.nodes[1].own_head().expect("its chain").1);
    assert!(start(&mut s, 1, 1));
    run_on(&mut s, 20);
    let leave = super::leave(&mut s, 1);
    let new = chain_of(&s, 1);
    let left = s.now / MS;
    let mut waited = false;
    while s.now / MS < left + 4_900 && !Agreement::leave_settled(&s.nodes[1]) {
        run_on(&mut s, 10);
        let there = s.nodes[0].linked_seq(&old);
        let present = Agreement::present(&s.nodes[0]).contains(&s.keys.key(1));
        if there < made {
            waited |= s.nodes[0].holds_entry(&new, &leave);
            let h = s.final_frame(0);
            assert!(
                present && h < back,
                "{there} of {made} there: the leaver present {present}, h at {h:?} of {back:?}"
            );
            assert!(!Agreement::leave_settled(&s.nodes[1]), "settled with {there} of {made} there");
        }
    }
    assert!(waited, "the closed chain was there before the Leave: the row doesn't bite");
    eprintln!("the closed chain's {made} entries were there {} ms after the Leave", s.now / MS - left);
    assert!(s.now / MS < left + 4_900, "not settled within the 5 s limit: {} of {made}", s.nodes[0].linked_seq(&old));
    assert!(!Agreement::present(&s.nodes[0]).contains(&s.keys.key(1)), "the leaver is gone");
    nobody_is_blamed(&s);
}

/// A `Leave` that comes first, with no announcement of its author's before it: it names the closed chain's end, so the
/// member that holds it asks for that chain, and takes the leaver out only once all of it is here.
#[test]
fn a_leave_that_comes_first_has_its_closed_chain_asked_for() {
    use crate::codec::{Wire, decode, encode};
    let keys = TestKeys::new(9405, 2);
    let line = LineId::origin();
    let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
    let cfg = NodeConfig::new(line, keys.sorted_keys(), genesis);
    let mut node = Node::new(cfg, Box::new(keys.signer(0)), Box::new(keys.clone()), HostTime(0));
    let clock = Clock(60);
    let one = keys.key(1);
    let mut old = EntryBuilder::new(&keys, 1);
    let away: Vec<SignedEntry> =
        (0..5u64).map(|i| old.next(Class::Input, Frame(60 + i), Bytes::from_static(b"away"))).collect();
    let end = pe_seams::ChainHead { chain: old.chain(), author: one, seq: 5, entry: away[4].id() };
    let mut new = EntryBuilder::restarted(&keys, 1, 1);
    let now = new.next(Class::Input, Frame(100), Bytes::from_static(b"back"));
    let leave = new.next(Class::Protocol, Frame(101), Bytes::from(pe_seams::leave_payload(&[end])));
    assert_eq!(pe_seams::leave_ends(&leave), Some(vec![end]));
    let give = |node: &mut Node, es: &[SignedEntry], ms: i64| {
        let bytes = Bytes::from(encode(&Wire::Entries(es.to_vec())));
        node.receive(one, Lane::Action, &bytes, HostTime(ms * MS)).expect("taken");
    };
    let (closed, open) = (ChainKey { author: one, chain: old.chain() }, ChainKey { author: one, chain: new.chain() });
    give(&mut node, &[now, leave], 2_000);
    let mut asked = false;
    for ms in (2_000..4_000).step_by(20) {
        for o in Agreement::tick(&mut node, HostTime(ms * MS), &clock) {
            asked |=
                matches!(decode(&o.bytes), Ok(Wire::FetchRange { chain, from_seq: 1, .. }) if chain == closed.chain);
        }
    }
    assert_eq!(node.linked_seq(&open), 1, "the Leave linked before the chain it names");
    assert!(Agreement::present(&node).contains(&one));
    assert!(asked, "nobody was asked for the closed chain");
    give(&mut node, &away[..4], 4_000);
    let _ = Agreement::tick(&mut node, HostTime(4_020 * MS), &clock);
    assert!(Agreement::present(&node).contains(&one), "one entry of it is still missing");
    give(&mut node, &away[4..], 4_040);
    let _ = Agreement::tick(&mut node, HostTime(4_060 * MS), &clock);
    assert_eq!((node.linked_seq(&closed), node.linked_seq(&open)), (5, 2));
    assert!(!Agreement::present(&node).contains(&one), "all of it is here: the leaver goes");
}

/// Seen in an ordinary session: a player left a moment after another was cut off, so only the third had the end of its
/// chain, with its `Leave`. The one who came back asked the third for it, who had enough on its way to it already and didn't
/// answer. After five asks it gave up, and ignored for good that the third holds more: it waited for the player who had left,
/// and nothing settled for it any more. Now it asks again a little later. Red with a claim given up for good.
#[test]
fn the_end_of_a_leaver_s_chain_is_asked_for_again_though_it_was_given_up_once() {
    let mut s = Sim::new(3, 9406);
    s.per_frame = vec![Some((2, 0)); 3];
    s.partition = Some((1, 2_000, 8_000));
    s.run(3_000);
    let (old, gone) = (chain_of(&s, 2), s.keys.key(2));
    super::leave(&mut s, 2);
    run_on(&mut s, 500);
    s.per_frame[2] = None;
    s.down_from[2] = s.now / MS;
    s.run(8_000);
    let end = s.nodes[0].linked_seq(&old);
    assert!(!Agreement::present(&s.nodes[0]).contains(&gone), "member 0 has the Leave");
    assert!(s.nodes[1].linked_seq(&old) < end, "member 1 lacks the end");
    // As the driver tells it; through the seam, since the provided default takes nothing in.
    let one = s.keys.key(1);
    let owed = |s: &mut Sim, bytes: u64| {
        let seam: &mut dyn Agreement = &mut s.nodes[0];
        seam.answers_owed([(one, bytes)].into());
    };
    owed(&mut s, crate::node::ANSWERS_OWED_MOST + 1);
    run_on(&mut s, 18_000);
    assert!(Agreement::stats(&s.nodes[0]).answers_held >= 5, "its asks got no answer");
    assert_eq!(s.nodes[1].vote_claims().1, 1, "the claim is given up");
    assert!(Agreement::present(&s.nodes[1]).contains(&gone), "it still waits for the player who left");
    // The line is free: what it is given arrives, as the driver says each time.
    for _ in 0..600 {
        owed(&mut s, 0);
        run_on(&mut s, 20);
    }
    assert_eq!(s.nodes[1].linked_seq(&old), end, "all of the chain is here");
    assert!(!Agreement::present(&s.nodes[1]).contains(&gone), "the player who left is gone");
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    assert!(s.final_frame(1).0 + 120 > present.0, "h stands at {:?} of {present:?}", s.final_frame(1));
    nobody_is_blamed(&s);
}
