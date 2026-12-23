//! The outage allowance (F3 K8, agreement.md 3) when an author's backlog comes first by another path (relayed or
//! fetched) while its own link is silent, and the authors it must leave alone (v0.1.3, the 40 s dark member's B2).

use super::*;
use crate::codec::{Wire, encode};

/// Sends `e` to `node` from `from` at `at`, one entry a message.
fn send(node: &mut Node, from: MemberKey, e: pe_seams::SignedEntry, at: HostTime) {
    let _ = node.receive(from, Lane::Action, &encode(&Wire::Entries(vec![e])), at);
}

/// B2 [V, pe-app's ordinary 40 s row at 4 ms]: author A (member 1) is dark on every path for 40 s, while it goes on
/// signing two entries a frame. Its backlog reaches this member R first relayed through B (member 2), whose own link
/// to R never went silent, and A's direct link comes back 2 s later with the rest. R must take the whole backlog in at
/// once, as it does when the backlog comes direct.
/// Red before: the relayed entries set no outage mark (the mark came only from A's own link), so they waited at the
/// token rate; and when A's link came back, the allowance was the shorter of the link's silence and A's budget's,
/// which the relayed entries had just refreshed: 0 [V: member 1's queue drained for about 24 s].
#[test]
fn a_backlog_that_first_arrives_relayed_is_admitted_at_once() {
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let budget = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut()).rate_budget(60);
    let (a_key, b_key) = (keys.key(1), keys.key(2));
    let _ = node.tick(HostTime(0), &clock);
    let mut a = EntryBuilder::new(&keys, 1);
    let mut b = EntryBuilder::new(&keys, 2);
    // A and B both heard at the start; A's budget is in use.
    send(&mut node, a_key, a.next(Class::Input, Frame(0), Bytes::from_static(b"a")), HostTime(0));
    send(&mut node, b_key, b.next(Class::Input, Frame(0), Bytes::from_static(b"b")), HostTime(0));
    // A dark for 40 s: its entries are signed but don't arrive. B's link stays up (an entry of B's every 100 ms).
    let mut backlog = Vec::new();
    for f in 1..(40 * 60u64) {
        for _ in 0..2 {
            backlog.push(a.next(Class::Input, Frame(f), Bytes::from_static(b"a")));
        }
    }
    for i in 1..=400i64 {
        let at = HostTime(i * 100 * MS);
        let _ = node.tick(at, &clock);
        send(&mut node, b_key, b.next(Class::Input, clock.frame_at(at).unwrap(), Bytes::from_static(b"b")), at);
    }
    // At 40 s B relays the first half of A's backlog (stamps 0-20 s).
    let at = HostTime(40 * SEC);
    let half = backlog.len() / 2;
    let rest = backlog.split_off(half);
    let relayed = backlog.len();
    for e in backlog {
        send(&mut node, b_key, e, at);
    }
    let at = HostTime(40 * SEC + 200 * MS);
    let _ = node.tick(at, &clock);
    let held_relayed = node.held_entries();
    let deferred_relayed = node.deferred_entries();
    // At 42 s A's own link is back, with the second half (stamps 20-40 s).
    let at = HostTime(42 * SEC);
    let _ = node.tick(at, &clock);
    let direct = rest.len();
    for e in rest {
        send(&mut node, a_key, e, at);
    }
    let at = HostTime(42 * SEC + 200 * MS);
    let _ = node.tick(at, &clock);
    let allowed = (40.0 * budget.per_s - budget.burst as f64) as u64;
    eprintln!(
        "relayed {relayed}: {deferred_relayed} deferred 0.2 s after; direct {direct}: {} deferred 0.2 s after; \
         {} held, {} on the allowance (A's gap allows {allowed})",
        node.deferred_entries(),
        node.held_entries(),
        node.outage_admitted()
    );
    assert_eq!(deferred_relayed, 0, "the relayed backlog waited at the token rate (held {held_relayed})");
    assert_eq!(node.deferred_entries(), 0, "the rest, direct after the relayed start, waited at the token rate");
    assert!(node.outage_admitted() <= allowed, "past the gap's allowance: {}", node.outage_admitted());
    // @fable-reviewer: in all, A's entries held (on the allowance and on tokens) are within its rate over the row's
    // 42.2 s, plus one burst. 402 of those held are B's.
    let a_held = node.held_entries() - 402;
    let bound = (42.2 * budget.per_s) as usize + budget.burst as usize;
    assert!(a_held <= bound, "A's {a_held} held past its rate over the time, {bound}");
}

/// @fable-reviewer's and @neon-reviewer's must-fix on 26744ded6: A's backlog comes relayed in three bursts 0.4 s and
/// 0.5 s apart (a stall on the relay, a fetch retry), while A's own link stays silent. Within that one silence the
/// allowance only rises, so every burst is admitted at once.
/// Red before: the second burst's gap (past `outage_silence_s`) set the allowance anew from that gap alone, about 0.
#[test]
fn a_relayed_backlog_in_bursts_keeps_its_allowance_through_the_silence() {
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let budget = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut()).rate_budget(60);
    let (a_key, b_key) = (keys.key(1), keys.key(2));
    let _ = node.tick(HostTime(0), &clock);
    let mut a = EntryBuilder::new(&keys, 1);
    let mut b = EntryBuilder::new(&keys, 2);
    send(&mut node, a_key, a.next(Class::Input, Frame(0), Bytes::from_static(b"a")), HostTime(0));
    send(&mut node, b_key, b.next(Class::Input, Frame(0), Bytes::from_static(b"b")), HostTime(0));
    let mut backlog = Vec::new();
    for f in 1..(40 * 60u64) {
        for _ in 0..2 {
            backlog.push(a.next(Class::Input, Frame(f), Bytes::from_static(b"a")));
        }
    }
    for i in 1..=400i64 {
        let at = HostTime(i * 100 * MS);
        let _ = node.tick(at, &clock);
        send(&mut node, b_key, b.next(Class::Input, clock.frame_at(at).unwrap(), Bytes::from_static(b"b")), at);
    }
    let third = backlog.len() / 3;
    let first: Vec<_> = backlog.drain(..third).collect();
    let second: Vec<_> = backlog.drain(..third).collect();
    let mut deferred = Vec::new();
    for (ms, burst) in [(0i64, first), (400, second), (900, backlog)] {
        let at = HostTime(40 * SEC + ms * MS);
        let _ = node.tick(at, &clock);
        for e in burst {
            send(&mut node, b_key, e, at);
        }
        deferred.push(node.deferred_entries());
    }
    let allowed = (40.0 * budget.per_s - budget.burst as f64).ceil() as u64;
    eprintln!("deferred after each burst {deferred:?}; {} on the allowance (bound {allowed})", node.outage_admitted());
    assert_eq!(deferred, vec![0, 0, 0], "a later burst of the same silence waited at the token rate");
    assert!(node.outage_admitted() <= allowed, "past the gap's allowance: {}", node.outage_admitted());
}

/// @neon-reviewer's Medium on 26744ded6: A's own link breaks while B relays its entries, and a 0.4 s pause in A's input
/// sets a small allowance (0) during that silence. Then A goes dark on every path for 40 s, and its own link comes back
/// first with the backlog. That larger outage gets its allowance: within one silence the allowance rises to the larger.
/// Red before: the link rule left any allowance set during the silence as it was, here 0.
#[test]
fn a_direct_return_after_a_relayed_pause_in_the_same_silence_gets_its_allowance() {
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let budget = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut()).rate_budget(60);
    let (a_key, b_key) = (keys.key(1), keys.key(2));
    let _ = node.tick(HostTime(0), &clock);
    let mut a = EntryBuilder::new(&keys, 1);
    let mut b = EntryBuilder::new(&keys, 2);
    send(&mut node, a_key, a.next(Class::Input, Frame(0), Bytes::from_static(b"a")), HostTime(0));
    // 0-10 s: A's own link is down; B relays A's entries (two a frame) every 50 ms, and its own, except for a 0.4 s
    // pause in A's input at 5.0-5.4 s.
    for i in 1..=200i64 {
        let at = HostTime(i * 50 * MS);
        let _ = node.tick(at, &clock);
        let p = clock.frame_at(at).unwrap();
        send(&mut node, b_key, b.next(Class::Input, p, Bytes::from_static(b"b")), at);
        if (5_000..5_400).contains(&(i * 50)) {
            continue;
        }
        for k in 0..6u64 {
            let stamp = Frame(p.0.saturating_sub(2) + k / 2).min(p);
            send(&mut node, b_key, a.next(Class::Input, stamp, Bytes::from_static(b"a")), at);
        }
    }
    let before = node.outage_admitted();
    // 10-50 s: A dark on every path, signing two entries a frame; B's link stays up.
    let mut backlog = Vec::new();
    for f in (10 * 60 + 1)..(50 * 60u64) {
        for _ in 0..2 {
            backlog.push(a.next(Class::Input, Frame(f), Bytes::from_static(b"a")));
        }
    }
    for i in 101..=500i64 {
        let at = HostTime(i * 100 * MS);
        let _ = node.tick(at, &clock);
        send(&mut node, b_key, b.next(Class::Input, clock.frame_at(at).unwrap(), Bytes::from_static(b"b")), at);
    }
    // 50 s: A's own link comes back first, with the whole backlog.
    let at = HostTime(50 * SEC);
    let n = backlog.len();
    for e in backlog {
        send(&mut node, a_key, e, at);
    }
    let _ = node.tick(HostTime(50 * SEC + 200 * MS), &clock);
    let allowed = (50.0 * budget.per_s - budget.burst as f64).ceil() as u64;
    eprintln!(
        "{before} on the allowance before the dark; backlog {n}: {} deferred, {} on the allowance (bound {allowed})",
        node.deferred_entries(),
        node.outage_admitted()
    );
    assert_eq!(node.deferred_entries(), 0, "the direct return's backlog waited at the token rate");
    assert!(node.outage_admitted() <= allowed, "past the silence's allowance: {}", node.outage_admitted());
}

/// @fable-reviewer's known limit, on record: an author that reaches this member only by relay (its own link never
/// heard) counts as silent for the whole session, so each pause of more than `outage_silence_s` in its entries sets its
/// mark, and its entries after it go unsampled for about a link delay. Sparse entries (one a second over a 0.5 s relay
/// path) are then not sampled at all. It must still never defer them or pass the rate.
#[test]
fn a_relay_only_sparse_author_is_marked_after_each_pause_known_limit() {
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let budget = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut()).rate_budget(60);
    let (a_key, b_key) = (keys.key(1), keys.key(2));
    let mut a = EntryBuilder::new(&keys, 1);
    let mut b = EntryBuilder::new(&keys, 2);
    const DELAY: u64 = 30;
    let mut sent = 0u64;
    for f in 0..(50 * 60u64) {
        let at = HostTime((f as i64) * SEC / 60);
        let _ = node.tick(at, &clock);
        if f.is_multiple_of(6) {
            send(&mut node, b_key, b.next(Class::Input, Frame(f), Bytes::from_static(b"b")), at);
        }
        if f > 60 && (f - DELAY).is_multiple_of(60) {
            send(&mut node, b_key, a.next(Class::Input, Frame(f - DELAY), Bytes::from_static(b"a")), at);
            sent += 1;
        }
    }
    let c = node.lateness_counts().get(&a_key).copied().unwrap_or_default();
    let allowed = (50.0 * budget.per_s) as u64;
    eprintln!("relay-only, sent {sent}: {c:?}; {} on the allowance", node.outage_admitted());
    assert_eq!(node.deferred_entries(), 0, "a relay-only sparse author's entries waited");
    assert!(node.outage_admitted() <= allowed, "past the rate over the time: {}", node.outage_admitted());
}

/// @fable-reviewer: the reverse order. A's direct link comes back first, with half its backlog, and B's relayed copies
/// of the other half come after. A's outage is counted once: the relayed half takes what is left of the allowance the
/// direct return set, and sets none of its own.
#[test]
fn a_backlog_relayed_after_the_direct_return_gets_no_second_allowance() {
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let budget = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut()).rate_budget(60);
    let (a_key, b_key) = (keys.key(1), keys.key(2));
    let _ = node.tick(HostTime(0), &clock);
    let mut a = EntryBuilder::new(&keys, 1);
    let mut b = EntryBuilder::new(&keys, 2);
    send(&mut node, a_key, a.next(Class::Input, Frame(0), Bytes::from_static(b"a")), HostTime(0));
    send(&mut node, b_key, b.next(Class::Input, Frame(0), Bytes::from_static(b"b")), HostTime(0));
    let mut backlog = Vec::new();
    for f in 1..(40 * 60u64) {
        for _ in 0..2 {
            backlog.push(a.next(Class::Input, Frame(f), Bytes::from_static(b"a")));
        }
    }
    for i in 1..=400i64 {
        let at = HostTime(i * 100 * MS);
        let _ = node.tick(at, &clock);
        send(&mut node, b_key, b.next(Class::Input, clock.frame_at(at).unwrap(), Bytes::from_static(b"b")), at);
    }
    let rest = backlog.split_off(backlog.len() / 2);
    let at = HostTime(40 * SEC);
    for e in backlog {
        send(&mut node, a_key, e, at);
    }
    let after_direct = node.outage_admitted();
    // A's link is live again: its progress every 100 ms, as its votes and progress would be.
    for i in 1..=5i64 {
        let at = HostTime(40 * SEC + i * 100 * MS);
        let _ = node.tick(at, &clock);
        let p = Wire::Progress { stepped: clock.frame_at(at).unwrap(), heads: Vec::new(), lateness: Vec::new() };
        let _ = node.receive(a_key, Lane::Protocol, &encode(&p), at);
    }
    let at = HostTime(40 * SEC + 500 * MS);
    for e in rest {
        send(&mut node, b_key, e, at);
    }
    let _ = node.tick(HostTime(40 * SEC + 700 * MS), &clock);
    let allowed = (40.0 * budget.per_s - budget.burst as f64).ceil() as u64;
    eprintln!(
        "{after_direct} on the allowance after the direct half, {} after the relayed half (one gap allows {allowed}); \
         {} deferred",
        node.outage_admitted(),
        node.deferred_entries()
    );
    assert!(node.outage_admitted() <= allowed, "a second allowance: {} > {allowed}", node.outage_admitted());
    assert_eq!(node.deferred_entries(), 0, "the relayed half waited");
}

/// @fable-reviewer: a sparse author on a live, slow link (one entry a second, 0.5 s on the way, its progress every
/// 100 ms) is sampled for every entry, and the cut lag follows its link. A per-author mark on each resume would leave
/// all of them unsampled.
#[test]
fn a_sparse_author_on_a_live_link_is_sampled_for_every_entry() {
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let a_key = keys.key(1);
    let mut a = EntryBuilder::new(&keys, 1);
    const DELAY: u64 = 30;
    let mut sent = 0u64;
    for f in 0..(50 * 60u64) {
        let at = HostTime((f as i64) * SEC / 60);
        let _ = node.tick(at, &clock);
        if f.is_multiple_of(6) {
            let p = Wire::Progress { stepped: Frame(f.saturating_sub(DELAY)), heads: Vec::new(), lateness: Vec::new() };
            let _ = node.receive(a_key, Lane::Protocol, &encode(&p), at);
        }
        if f > 60 && (f - DELAY).is_multiple_of(60) {
            send(&mut node, a_key, a.next(Class::Input, Frame(f - DELAY), Bytes::from_static(b"a")), at);
            sent += 1;
        }
    }
    let c = node.lateness_counts().get(&a_key).copied().unwrap_or_default();
    eprintln!(
        "sent {sent}: {c:?}; {} on the allowance; cut lag {} frames",
        node.outage_admitted(),
        node.cut_lag_frames()
    );
    assert_eq!(c.sampled, sent, "a sparse author's entries went unsampled: {c:?}");
    assert_eq!(node.outage_admitted(), 0, "a live link's author drew on an outage allowance");
    assert!(node.cut_lag_frames() >= DELAY, "the cut lag doesn't follow the link: {}", node.cut_lag_frames());
}

/// @engine-architect on B2's plan, in the form the coordinator ruled: an author whose entries pause for 0.5 s while its
/// link stays up (an idle hand, an agent) gets no outage mark: it resumes with nothing deferred, nothing on the
/// allowance, and its first entry after the pause sampled for lateness.
#[test]
fn an_author_that_pauses_on_a_live_link_resumes_unheld_and_sampled() {
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let a_key = keys.key(1);
    let mut a = EntryBuilder::new(&keys, 1);
    const DELAY_FRAMES: u64 = 3;
    let sampled = |node: &Node| node.lateness_counts().get(&a_key).map_or(0, |c| c.sampled);
    // Two entries a frame, each arriving DELAY_FRAMES after its stamp, for 2 s; then 0.5 s with entries paused but the
    // link up (a Progress every frame); then 2 s of entries again.
    let pause = 120..150u64;
    let mut sampled_at_resume = 0;
    let mut first_sampled_after = None;
    for f in 0..270u64 {
        let at = HostTime((f as i64) * SEC / 60);
        let _ = node.tick(at, &clock);
        if pause.contains(&f) {
            let p = Wire::Progress { stepped: Frame(f), heads: Vec::new(), lateness: Vec::new() };
            let _ = node.receive(a_key, Lane::Protocol, &encode(&p), at);
            continue;
        }
        if f == pause.end {
            sampled_at_resume = sampled(&node);
        }
        if let Some(stamp) = f.checked_sub(DELAY_FRAMES).filter(|s| !pause.contains(s)) {
            for _ in 0..2 {
                send(&mut node, a_key, a.next(Class::Input, Frame(stamp), Bytes::from_static(b"a")), at);
            }
        }
        if f > pause.end && first_sampled_after.is_none() && sampled(&node) > sampled_at_resume {
            first_sampled_after = Some(f - pause.end);
        }
    }
    eprintln!(
        "deferred {}; sampled again {first_sampled_after:?} frames after the resume; {} on the allowance; {:?}",
        node.deferred_entries(),
        node.outage_admitted(),
        node.lateness_counts().get(&a_key)
    );
    assert_eq!(node.deferred_entries(), 0, "a paused author's entries waited");
    assert_eq!(node.outage_admitted(), 0, "a pause on a live link drew on an outage allowance");
    // Entries resume stamped at the pause's end, arriving DELAY_FRAMES later: the first of them is sampled.
    assert_eq!(first_sampled_after, Some(DELAY_FRAMES), "the first entry after the pause wasn't sampled");
}

/// (F6, @api-eng's row 5 at 180 s, 08ed87901) A member's entries held for three minutes while its other messages pass:
/// n = 3, keep_s 70 s, member 2's Action lane held from 10 s to 195 s, then released. Thirty seconds on, every
/// member's settled frame (h) is within 2 s of the present, and members 0 and 1 hold member 2's chain through its
/// last entry.
#[test]
#[ignore = "long (~100 s debug): run by name"]
fn a_member_s_entries_held_three_minutes_then_released_let_h_catch_up() {
    for (seed, spill) in [(641u64, true), (642, false)] {
        let mut s = Sim::with(3, seed, |c| c.keep_s = 70.0);
        if spill {
            super::stamps::spill_all(&mut s);
        }
        s.run(10_000);
        s.holding = Some(2);
        s.hold_lane = Some(Lane::Action);
        s.run(195_000);
        s.release();
        let mut t = s.now / MS;
        let mut last = Vec::new();
        while t < 225_000 {
            t += 5_000;
            s.run(t);
            last = (0..3).map(|i| s.final_frame(i).0).collect();
            eprintln!("seed {seed}: at {} s h = {last:?}", t / 1000);
        }
        let present = s.clock.frame_at(HostTime(s.now)).unwrap().0;
        let chain = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
        for i in [0, 1] {
            eprintln!(
                "seed {seed}: member {i}: linked seq {} of {}, kept_from {:?}",
                s.nodes[i].linked_seq(&chain),
                s.submitted[2].len(),
                s.nodes[i].kept_from()
            );
        }
        for (i, h) in last.iter().enumerate() {
            assert!(h + 120 >= present, "seed {seed}: member {i}'s h {h} is more than 2 s behind {present}");
        }
    }
}

/// (Row 5's tick budget [V: in the 180 s case one tick's admission of waiting entries took 30 ms of a joiner's 43 ms])
/// Entries waiting for their author's budget are admitted under the tick's ingest budget, at least one a tick, in chain
/// order, and none is lost. Author A (member 1) sends at twice its rate budget for 2 s, so some wait;
/// then, with a 1 ns ingest budget, each tick admits exactly one, and the queue drains, every waiting entry held.
/// Red before: the first tick admitted a whole bucket's worth at once.
#[test]
fn waiting_entries_are_admitted_under_the_ingest_budget_at_least_one_a_tick() {
    let (keys, mut node, _) = lone_node(9);
    let clock = Clock(60);
    let a_key = keys.key(1);
    let mut a = EntryBuilder::new(&keys, 1);
    let budget = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut()).rate_budget(60);
    // Twice A's rate: half of it over the budget.
    let per_frame = (2.0 * budget.per_s / 60.0).ceil() as usize;
    for f in 0..120u64 {
        let at = HostTime(f as i64 * SEC / 60);
        let _ = node.tick(at, &clock);
        for _ in 0..per_frame {
            send(&mut node, a_key, a.next(Class::Input, Frame(f), Bytes::from_static(b"a")), at);
        }
    }
    let waiting = node.deferred_entries();
    let held = node.held_entries();
    assert!(waiting > 10, "A's excess waits: {waiting} ({per_frame} a frame, budget {budget:?})");
    node.set_ingest_budget_for_test(1);
    let mut at = 2 * SEC + 5 * SEC;
    let _ = node.tick(HostTime(at), &clock);
    assert_eq!(node.deferred_entries(), waiting - 1, "one tick past the budget admits exactly one waiting entry");
    let mut ticks = 1;
    while node.deferred_entries() > 0 && ticks < waiting + 10 {
        at += 200 * MS;
        let _ = node.tick(HostTime(at), &clock);
        ticks += 1;
    }
    eprintln!("{waiting} waiting, admitted over {ticks} ticks");
    assert_eq!(node.deferred_entries(), 0, "the waiting entries drain");
    assert_eq!(node.held_entries(), held + waiting, "every waiting entry is held once admitted");
}

/// (M2 F6; @api-eng's finding, the coordinator's ruling) With no vote, an idle member, one that sends no input, is still
/// heard: its `Progress`, advancing on its own link as its replica steps, is its sign of life. n = 3, member 2 sends no
/// entries for 10 s and stays well inside the not-responding bound at members 0 and 1. Then member 2 goes silent
/// (nothing it sends arrives) for twice the bound, and both report it past the bound.
/// Red before: member 2 was past the bound at 5 s, idle but healthy.
#[test]
fn an_idle_member_that_keeps_stepping_stays_heard_and_a_silent_one_is_reported() {
    let mut s = Sim::new(3, 695);
    s.run(1_000);
    let k2 = s.keys.key(2);
    s.every_ms[2] = 0;
    let t = s.now / MS;
    s.run(t + 10_000);
    let silence = |s: &Sim, i: usize| {
        let nh = pe_seams::Agreement::not_heard(&s.nodes[i]);
        let frames = nh.members.iter().find(|(k, _)| *k == k2).map(|(_, f)| *f).expect("member 2 listed");
        (frames, nh.bound_frames)
    };
    for i in [0, 1] {
        let (frames, bound) = silence(&s, i);
        assert!(frames < bound / 2, "member {i}: idle member 2 not heard for {frames} frames (bound {bound})");
    }
    let t = s.now / MS;
    let bound_ms = (pe_seams::Agreement::not_heard(&s.nodes[0]).bound_frames * 1000 / 60) as i64;
    s.mute = Some((2, t, t + 2 * bound_ms));
    s.run(t + 2 * bound_ms - 100);
    for i in [0, 1] {
        let (frames, bound) = silence(&s, i);
        assert!(frames > bound, "member {i}: silent member 2 heard {frames} frames ago (bound {bound})");
    }
}

/// Member 2 is back after thirty seconds without a link, and every message to it takes a second. What it missed of the others
/// comes in long answers, so an ask isn't made again before one can be here. Red with the first repeat after half a
/// second, as in play: twice as many asks, each answered with the same entries again.
#[test]
fn what_was_missed_is_not_asked_for_again_before_an_answer_can_come() {
    let mut s = Sim::new(3, 696);
    s.per_frame = vec![Some((2, 0)); 3];
    s.partition = Some((2, 5_000, 35_000));
    s.slow_links = vec![(0, 2, 1_000, 0), (1, 2, 1_000, 0)];
    s.count_ranges = Some(s.builders[0].chain());
    s.run(35_000);
    let (before, made) = (s.range_asks[2], s.submitted[0].len() as u64);
    let key = pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() };
    // The last five seconds are asked for as in play.
    let most = made - 700;
    while s.nodes[2].linked_seq(&key) < most && s.now < 80_000 * MS {
        s.run(s.now / MS + 100);
    }
    let (asks, linked) = (s.range_asks[2] - before, s.nodes[2].linked_seq(&key));
    eprintln!("asks for member 0's chain: {asks}; linked {linked} of {made} after {} ms", s.now / MS - 35_000);
    assert!(linked >= most, "member 2 has caught up: {linked} of {made}");
    // 24 at seed 696, and 50 with the first repeat after half a second.
    assert!(asks <= 36, "{asks} asks for the 2,900 entries it missed first");
}

/// Member 1 hears nobody for half a second. That is silence enough to count as an outage, yet what it missed is one short
/// answer. Its first ask for that is lost, and it asks again after half a second. Red if any gap from before an outage's end
/// waits 2 s.
#[test]
fn what_a_short_hiccup_lost_is_asked_for_again_after_half_a_second() {
    let mut s = Sim::new(3, 698);
    s.per_frame = vec![Some((2, 0)); 3];
    s.partition = Some((1, 3_000, 3_500));
    s.links_down = vec![(1, 0, 3_500, 3_800), (1, 2, 3_500, 3_800)];
    let key = pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() };
    s.run(3_800);
    let lost = s.submitted_at[0].iter().filter(|at| at.0 < 3_250 * 60 / 1_000).count() as u64;
    assert!(s.nodes[1].linked_seq(&key) < lost, "the row needs the gap still open");
    s.run(4_700);
    assert!(s.nodes[1].linked_seq(&key) > lost, "the gap is closed: {} of {lost}", s.nodes[1].linked_seq(&key));
}

/// Nobody was absent: member 1 lost a tenth of a second of member 0's entries, and its first ask for them is lost too. It
/// asks again after half a second, as ever. Red with the longer wait for every gap.
#[test]
fn a_gap_in_play_is_asked_for_again_after_half_a_second() {
    let mut s = Sim::new(3, 697);
    s.per_frame = vec![Some((2, 0)); 3];
    s.lose_own = Some((0, Some(1), 3_000, 3_100));
    // Its asks go to member 0 first. Shorter than an outage.
    s.link_down = Some((1, 0, 3_150, 3_400));
    s.links_down = vec![(1, 2, 3_150, 3_400)];
    let key = pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() };
    s.run(3_400);
    let lost = s.submitted_at[0].iter().filter(|at| at.0 < 3_050 * 60 / 1_000).count() as u64;
    assert!(s.nodes[1].linked_seq(&key) < lost, "the row needs the gap still open");
    s.run(4_300);
    assert!(s.nodes[1].linked_seq(&key) > lost, "the gap is closed: {} of {lost}", s.nodes[1].linked_seq(&key));
}
