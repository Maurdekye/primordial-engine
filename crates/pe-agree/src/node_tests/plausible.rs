//! Claims count only as far as they are plausible (agreement.md 3; the coordinator's ruling, after
//! @fable-reviewer): the own budget in `submit`, implausible chains, and the halving memory.

use super::*;
use pe_seams::agree::{Outgoing, SubmitError};
use pe_seams::{ChainId, Entry, SignedEntry};

/// An entry of `who`'s chain `chain` (nonce `nonce` at seq 1), unsigned.
fn entry(
    s: &Sim,
    who: usize,
    chain: ChainId,
    nonce: [u8; 32],
    seq: u64,
    prev: Option<EntryRef>,
    stamp: Frame,
) -> Entry {
    Entry {
        line: LineId::origin(),
        author: s.keys.key(who),
        chain,
        seq,
        prev,
        nonce: (seq == 1).then_some(nonce),
        domain: pe_seams::DomainId(0),
        stamp,
        class: Class::Edit,
        payload: Bytes::from(vec![who as u8; 24]),
    }
}

/// Send signed entries from `who` to every other member, as its node would.
fn push(s: &mut Sim, who: usize, es: Vec<SignedEntry>) {
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(es)));
    let out = (0..s.nodes.len())
        .filter(|&j| j != who)
        .map(|j| Outgoing { to: s.keys.key(j), lane: Lane::Action, bytes: bytes.clone() })
        .collect();
    s.deliver_out(who, out);
}

fn present(s: &Sim) -> Frame {
    s.clock.frame_at(HostTime(s.now)).unwrap()
}

/// @fable-reviewer's trap 3: an agent's burst of edits in one frame (or edits re-sent after an outage, which pe-api
/// re-stamps at the present) is refused `OverRate` past the burst, retryable at a later stamp, and never signed into a
/// chain the others find implausible. Every entry signed becomes final.
#[test]
fn an_honest_burst_is_refused_over_rate_and_never_implausible() {
    let mut s = Sim::new(3, 5);
    s.every_ms[0] = 0;
    s.run(1_000);
    let burst = s.nodes[0].burst() as u64;
    let chain = s.builders[0].chain();
    let nonce = s.keys.nonce(0, 0);
    let stamp = present(&s);
    let (mut seq, mut prev, mut signed) = (0u64, None, Vec::new());
    let mut refused_at = None;
    for _ in 0..2 * burst {
        let e = entry(&s, 0, chain, nonce, seq + 1, prev, stamp);
        match s.nodes[0].submit(e) {
            Ok(e) => {
                seq += 1;
                prev = Some(e.id());
                signed.push(e.id());
            }
            Err(SubmitError::OverRate) => {
                refused_at = Some(seq);
                break;
            }
            Err(e) => panic!("refused {e:?}"),
        }
    }
    assert_eq!(refused_at, Some(burst), "the own budget isn't the burst at one stamp");
    // A frame on, the rate's worth more (4.25 at 60 Hz): four more go, the fifth waits.
    let later = Frame(stamp.0 + 1);
    let mut more = 0;
    loop {
        let e = entry(&s, 0, chain, nonce, seq + 1, prev, later);
        let Ok(e) = s.nodes[0].submit(e) else { break };
        seq += 1;
        prev = Some(e.id());
        signed.push(e.id());
        more += 1;
    }
    assert_eq!(more, 4, "a frame of stamps refills the rate per frame");
    s.run(6_000);
    s.assert_same_final_log();
    for i in 0..3 {
        assert_eq!(s.nodes[i].implausible(&s.keys.key(0)), 0, "member {i} found the honest burst implausible");
        assert_eq!(Agreement::stats(&s.nodes[i]).implausible, 0);
    }
    let last = *signed.last().unwrap();
    assert!(s.is_final(1, last, Frame(later.0 + 1)), "the burst's last entry isn't final at member 1");
}

/// The n = 7 stall's cause at n = 3: one validly signed entry far beyond a hole (seq u64::MAX at the present). Every
/// member finds the pair implausible (signed data only, the same verdict), and no leader waits for it: finality goes on
/// (before the fix it stood still about the pending cap at the author's rate, about 40 s).
#[test]
fn a_signed_entry_far_beyond_a_hole_is_implausible_and_holds_nothing() {
    // The flag lapses after 30 s here (300 s by default), so the test can see it.
    let mut s = Sim::with(3, 6, |c| c.halving_keep_s = 30.0);
    s.run(1_000);
    let nonce = s.keys.nonce(1, 7);
    let chain = ChainId::new(LineId::origin(), s.keys.key(1), nonce);
    let p = present(&s);
    let b = EntryBuilder::new(&s.keys, 1);
    let e1 = b.sign(entry(&s, 1, chain, nonce, 1, None, p));
    let e2 = b.sign(entry(&s, 1, chain, nonce, 2, Some(e1.id()), p));
    let far = b.sign(entry(&s, 1, chain, nonce, u64::MAX, Some(e2.id()), p));
    push(&mut s, 1, vec![e1, e2]);
    s.run(1_300);
    push(&mut s, 1, vec![far]);
    s.run(1_400);
    let before = (0..3).map(|i| s.final_frame(i)).min().unwrap();
    s.run(3_400);
    let after = (0..3).map(|i| s.final_frame(i)).min().unwrap();
    for i in [0, 2] {
        assert_eq!(s.nodes[i].implausible(&s.keys.key(1)), 1, "member {i} didn't find the pair implausible");
        assert!(s.nodes[i].implausible_now(&s.keys.key(1)), "member {i}: the flag didn't hold");
    }
    assert!(after.0 >= before.0 + 60, "finality stood still behind the implausible claim: {before:?} -> {after:?}");
    // The flag lapses (a rate change could have misjudged an honest member); the count stays for the indicators.
    s.run(s.now / MS + 32_000);
    for i in [0, 2] {
        assert!(!s.nodes[i].implausible_now(&s.keys.key(1)), "member {i}: the implausible flag didn't lapse");
        assert_eq!(s.nodes[i].implausible(&s.keys.key(1)), 1, "member {i}: the count changed");
    }
    s.assert_same_final_log();
}

/// The same, with the far entry stamped far in the future: its claim counts only to the horizon as it stood when the
/// entry was first seen. So once the implausible flag lapses, the unfilled claim is worth what it was then, not the
/// whole pending cap (about 40 s of waiting), and finality keeps moving (@chunks-reviewer).
#[test]
fn a_far_future_claim_doesnt_grow_while_it_waits() {
    let mut s = Sim::with(3, 8, |c| c.halving_keep_s = 30.0);
    s.run(1_000);
    let nonce = s.keys.nonce(1, 7);
    let chain = ChainId::new(LineId::origin(), s.keys.key(1), nonce);
    let p = present(&s);
    let b = EntryBuilder::new(&s.keys, 1);
    let e1 = b.sign(entry(&s, 1, chain, nonce, 1, None, p));
    let e2 = b.sign(entry(&s, 1, chain, nonce, 2, Some(e1.id()), p));
    let far = b.sign(entry(&s, 1, chain, nonce, u64::MAX, Some(e2.id()), Frame(p.0 + 1_000_000)));
    push(&mut s, 1, vec![e1, e2]);
    s.run(1_300);
    push(&mut s, 1, vec![far]);
    s.run(1_400);
    for i in [0, 2] {
        assert!(s.nodes[i].implausible_now(&s.keys.key(1)), "member {i} didn't flag the pair");
    }
    // Past the lapse, then 10 s more: no wait of the pending cap's length (about 40 s) holds finality back.
    s.run(s.now / MS + 32_000);
    let before = (0..3).map(|i| s.final_frame(i)).min().unwrap();
    s.run(s.now / MS + 10_000);
    let after = (0..3).map(|i| s.final_frame(i)).min().unwrap();
    assert!(after.0 >= before.0 + 60 * 6, "an old far-future claim held finality back: {before:?} -> {after:?}");
    s.assert_same_final_log();
}

/// The halving memory: a plausible claim beyond a hole that is never filled is waited for, and each such wait for the
/// same author halves the next, down to none. A gap filled within its wait on another chain restores nothing (the
/// author's live chain does that at every cut); an unanswered chain reaching its claim later undoes its own halving.
#[test]
fn unanswered_waits_halve_and_a_filled_one_restores() {
    // Halvings lapse after 30 s here (300 s by default), so the test can see it.
    let mut s = Sim::with(3, 7, |c| c.halving_keep_s = 30.0);
    s.run(1_000);
    let b = EntryBuilder::new(&s.keys, 1);
    let author = s.keys.key(1);
    // Chain c: seq 1 and 2 sent, then seq 40 stamped 30 frames on (within the budget), 3..39 never sent.
    let gap = |s: &mut Sim, c: u8, send_rest: bool| -> Vec<SignedEntry> {
        let nonce = s.keys.nonce(1, 10 + c as u32);
        let chain = ChainId::new(LineId::origin(), author, nonce);
        let p = present(s);
        let mut es = Vec::new();
        let mut prev = None;
        for seq in 1..=40u64 {
            let e = b.sign(entry(s, 1, chain, nonce, seq, prev, Frame(p.0 + seq.saturating_sub(10))));
            prev = Some(e.id());
            es.push(e);
        }
        let last = es.pop().unwrap();
        let rest: Vec<SignedEntry> = es.drain(2..).collect();
        push(s, 1, es);
        s.run(s.now / MS + 200);
        push(s, 1, vec![last]);
        let rest = if send_rest {
            // Within the wait even after three halvings (about 140 ms): it began when seq 40 arrived.
            s.run(s.now / MS + 40);
            push(s, 1, rest);
            Vec::new()
        } else {
            rest
        };
        // Longer than a full wait (38 entries at the rate, plus 1 s).
        s.run(s.now / MS + 2_500);
        rest
    };
    let mut rests = Vec::new();
    for k in 1..=3u32 {
        rests.push(gap(&mut s, k as u8, false));
        for i in [0, 2] {
            assert_eq!(s.nodes[i].wait_halvings(&author), k, "member {i}: unanswered wait {k} not counted");
        }
    }
    // Filled in time on a fourth chain: the three unanswered ones still count.
    gap(&mut s, 4, true);
    for i in [0, 2] {
        assert_eq!(s.nodes[i].wait_halvings(&author), 3, "member {i}: another chain's fill undid the memory");
    }
    // The first chain's gap filled late: its halving is undone.
    let first = rests.remove(0);
    push(&mut s, 1, first);
    s.run(s.now / MS + 1_000);
    for i in [0, 2] {
        assert_eq!(s.nodes[i].wait_halvings(&author), 2, "member {i}: a filled chain's halving wasn't undone");
        assert_eq!(s.nodes[i].implausible(&author), 0, "member {i}: a plausible gap counted implausible");
    }
    // Chains 2 and 3 never fill (as an honest member's old chains after a restart): their halvings lapse.
    s.run(s.now / MS + 32_000);
    for i in [0, 2] {
        assert_eq!(s.nodes[i].wait_halvings(&author), 0, "member {i}: an unfillable chain kept its halving");
    }
    s.assert_same_final_log();
}

/// @fable-reviewer's row on the far-below rule (v0.1.3): a wait whose chain keeps draining far below the parent counts
/// no halving when the cap's 1 s there runs out, but it counts one if the chain later comes within the lag cap and
/// stops short of the claim. Red before (on the first form): the far-below lapse marked the wait lapsed, so nothing
/// could count it later.
#[test]
fn a_wait_that_drains_far_below_then_stops_short_counts_a_halving() {
    let mut s = Sim::new(3, 7);
    s.run(6_000);
    let b = EntryBuilder::new(&s.keys, 1);
    let author = s.keys.key(1);
    let nonce = s.keys.nonce(1, 20);
    let chain = ChainId::new(LineId::origin(), author, nonce);
    let p = present(&s);
    // Seqs 1-10 stamped 4 s back (far below any parent now), 11-40 a second ahead; 31-39 are never sent.
    let mut es = Vec::new();
    let mut prev = None;
    for seq in 1..=40u64 {
        let stamp = if seq <= 10 { Frame(p.0 - 240) } else { Frame(p.0 + 60) };
        let e = b.sign(entry(&s, 1, chain, nonce, seq, prev, stamp));
        prev = Some(e.id());
        es.push(e);
    }
    let by_seq = |seq: u64| es[seq as usize - 1].clone();
    push(&mut s, 1, vec![by_seq(1), by_seq(2)]);
    s.run(s.now / MS + 200);
    // The claim to seq 40, seen beyond the hole: a wait begins, far below the parent.
    push(&mut s, 1, vec![by_seq(40)]);
    // The chain drains far below, an entry every 150 ms, past the cap's 1 s there: a return, uncounted.
    for seq in 3..=10 {
        s.run(s.now / MS + 150);
        push(&mut s, 1, vec![by_seq(seq)]);
    }
    s.run(s.now / MS + 100);
    for i in [0, 2] {
        assert_eq!(s.nodes[i].wait_halvings(&author), 0, "member {i}: a draining chain far below counted a halving");
    }
    // Seqs 11-30 bring the chain within the lag cap; it stops short of the claim, and the wait lapses unanswered.
    push(&mut s, 1, (11..=30).map(by_seq).collect());
    s.run(s.now / MS + 3_000);
    for i in [0, 2] {
        assert_eq!(s.nodes[i].wait_halvings(&author), 1, "member {i}: the wait that stopped short wasn't counted");
    }
    s.assert_same_final_log();
}

/// @neon-reviewer's row on the far-below rule: a claim far below the parent whose chain advances once and then stops,
/// never coming within the lag cap, counts a halving once its wait stops holding. Red before: the far-below lapse
/// counted nothing for a chain that had advanced, and nothing counted it later, so a hostile author could open such
/// chains one after another and hold every leader's cuts back about 1 s each, never halved.
#[test]
fn a_wait_that_advances_once_far_below_and_stops_counts_a_halving() {
    let mut s = Sim::new(3, 7);
    s.run(6_000);
    let b = EntryBuilder::new(&s.keys, 1);
    let author = s.keys.key(1);
    let nonce = s.keys.nonce(1, 21);
    let chain = ChainId::new(LineId::origin(), author, nonce);
    let p = present(&s);
    // Seqs 1-3 stamped 4 s back, seq 4 at the present; seq 3 is never sent.
    let mut es = Vec::new();
    let mut prev = None;
    for seq in 1..=4u64 {
        let stamp = if seq <= 3 { Frame(p.0 - 240) } else { p };
        let e = b.sign(entry(&s, 1, chain, nonce, seq, prev, stamp));
        prev = Some(e.id());
        es.push(e);
    }
    push(&mut s, 1, vec![es[0].clone()]);
    s.run(s.now / MS + 200);
    push(&mut s, 1, vec![es[3].clone()]);
    s.run(s.now / MS + 100);
    push(&mut s, 1, vec![es[1].clone()]);
    s.run(s.now / MS + 3_000);
    for i in [0, 2] {
        assert_eq!(s.nodes[i].wait_halvings(&author), 1, "member {i}: a chain stopped far below wasn't counted");
    }
    s.assert_same_final_log();
}

/// @fable-reviewer's fresh-chain row: an author that opens chain after chain far below the parent, each advancing once
/// and stopping, is halved on each, and from the seventh on its new chains get no wait at all.
#[test]
fn fresh_chains_stopped_far_below_run_out_of_waits() {
    let mut s = Sim::new(3, 7);
    s.run(6_000);
    let b = EntryBuilder::new(&s.keys, 1);
    let author = s.keys.key(1);
    for k in 0..7u32 {
        let nonce = s.keys.nonce(1, 30 + k);
        let chain = ChainId::new(LineId::origin(), author, nonce);
        let p = present(&s);
        let mut es = Vec::new();
        let mut prev = None;
        for seq in 1..=4u64 {
            let stamp = if seq <= 3 { Frame(p.0 - 240) } else { p };
            let e = b.sign(entry(&s, 1, chain, nonce, seq, prev, stamp));
            prev = Some(e.id());
            es.push(e);
        }
        push(&mut s, 1, vec![es[0].clone()]);
        s.run(s.now / MS + 200);
        push(&mut s, 1, vec![es[3].clone()]);
        s.run(s.now / MS + 50);
        push(&mut s, 1, vec![es[1].clone()]);
        s.run(s.now / MS + 50);
        let key = pe_log::ChainKey { author, chain };
        for i in [0, 2] {
            let waited = s.nodes[i].cap_holds_for_test(key);
            assert_eq!(waited, k < MAX_HALVINGS_FOR_TEST, "member {i}, chain {k}: waited {waited}");
        }
        s.run(s.now / MS + 3_000);
        for i in [0, 2] {
            let want = (k + 1).min(MAX_HALVINGS_FOR_TEST);
            assert_eq!(s.nodes[i].wait_halvings(&author), want, "member {i}: halvings after chain {k}");
        }
    }
    s.assert_same_final_log();
}

/// The halving memory's limit (node.rs `MAX_HALVINGS`).
const MAX_HALVINGS_FOR_TEST: u32 = 6;

/// The world's clock at 60 Hz until host time `t0`, then 120 Hz, frames continuous across the change. Each phase ticks
/// through [`At`], which reads the phase's rate.
struct StepClock {
    t0: i64,
}

impl StepClock {
    const F0: u64 = 1_800;

    fn frame_at(&self, now: HostTime) -> Frame {
        if now.0 < self.t0 {
            Frame((now.0 as i128 * 60 / SEC as i128) as u64)
        } else {
            Frame(Self::F0 + ((now.0 - self.t0) as i128 * 120 / SEC as i128) as u64)
        }
    }

    fn host_time_of(&self, frame: Frame) -> HostTime {
        if frame.0 < Self::F0 {
            HostTime(((frame.0 as i128 * SEC as i128 + 59) / 60) as i64)
        } else {
            HostTime(self.t0 + (((frame.0 - Self::F0) as i128 * SEC as i128 + 119) / 120) as i64)
        }
    }
}

/// [`StepClock`] at one rate, for the ticks of each phase.
struct At<'a>(&'a StepClock, u32);

impl FrameClock for At<'_> {
    fn rate_hz(&self) -> u32 {
        self.1
    }
    fn frame_at(&self, now: HostTime) -> Option<Frame> {
        (now.0 >= 0).then(|| self.0.frame_at(now))
    }
    fn host_time_of(&self, frame: Frame) -> HostTime {
        self.0.host_time_of(frame)
    }
}

/// The honest author's side of the rate-change test: what it has signed and sent.
struct Signer {
    b: EntryBuilder,
    sent: u64,
    first: Option<Frame>,
    last: Frame,
}

impl Signer {
    /// Ticks `node` at frame `f`'s host time at `rate`, then sends entries stamped `f` until `due` are out.
    fn send(&mut self, keys: &TestKeys, node: &mut Node, step: &StepClock, f: u64, due: u64, rate: u32) {
        use crate::codec::{Wire, encode};
        let at = step.host_time_of(Frame(f));
        let _ = node.tick(at, &At(step, rate));
        while self.sent < due {
            let e = self.b.next(Class::Input, Frame(f), Bytes::from_static(b"x"));
            self.sent += 1;
            self.first.get_or_insert(Frame(f));
            self.last = Frame(f);
            let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
        }
    }
}

/// @chunks-reviewer's Low on the anchor: an honest chain signed at its full budget for 30 s at 60 Hz, then judged at
/// 120 Hz. Against its first entry the span fails the 120 Hz allowance (asserted here, so the test isn't vacuous), but
/// the span check starts again at the rate change, so the chain is never implausible.
#[test]
fn an_honest_full_budget_chain_across_a_rate_change_is_never_implausible() {
    let (keys, mut node, _) = lone_node(8);
    let cfg = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut());
    let (b60, b120) = (cfg.rate_budget(60), cfg.rate_budget(120));
    let step = StepClock { t0: 30 * SEC };
    let mut s = Signer { b: EntryBuilder::new(&keys, 1), sent: 0, first: None, last: Frame(0) };
    // 30 s at 60 Hz: the burst, then the rate per frame, as an honest submit's bucket allows.
    for f in 0..StepClock::F0 {
        let due = b60.burst as u64 + (b60.per_s / 60.0 * f as f64) as u64;
        s.send(&keys, &mut node, &step, f, due, 60);
    }
    let at_change = s.sent;
    // 2 s at 120 Hz, at the new rate per frame.
    for f in StepClock::F0..StepClock::F0 + 240 {
        let due = at_change + (b120.per_s / 120.0 * (f - StepClock::F0) as f64) as u64;
        s.send(&keys, &mut node, &step, f, due, 120);
    }
    // Without the restart at the change, the span from the first entry fails the 120 Hz allowance.
    let span = s.last.0 - s.first.unwrap().0;
    let allowed = b120.per_s / 120.0 * span as f64 + 2.0 * b120.burst as f64;
    assert!((s.sent - 1) as f64 > allowed, "not a test: {} entries over {span} frames fit {allowed}", s.sent - 1);
    assert_eq!(node.implausible(&keys.key(1)), 0, "an honest chain across a rate change was found implausible");
    assert_eq!(node.deferred_entries() + node.held_entries(), s.sent as usize, "entries went missing");
}
