//! v0.1.3 part 2, P2-2: admission never drops or refuses an entry its author signed (design note 5; the user's hard
//! condition 1a). Rows for each path that dropped or refused one, and for the transport's message limit.

use super::*;
use pe_seams::agree::SubmitError;

/// pe-net's `L_msg` default: the largest Action message it carries (`LaneParams::l_msg`, 2 MiB). A larger one is refused
/// as too large, and an answer refused that way is asked for again for good (@shader-lang's pe-net audit, L5).
const L_MSG: usize = 2 << 20;

/// P2-2 (pe-net audit L5): member 2 is dark for 2 s while the others make a 64 KiB entry every frame, then catches up
/// through range answers. Every `Wire::Entries` message any member sends stays within `L_msg`, and member 2 catches up.
/// Red before: a range answer carried as many entries as the serving budget allowed, whatever their bytes.
#[test]
fn every_entries_message_fits_the_transports_message_limit() {
    let mut s = Sim::new(3, 2201);
    s.clock = Clock(60);
    s.payload_bytes = 64 << 10;
    s.per_frame = vec![Some((1, 0)), Some((1, 0)), None];
    s.down_from[2] = 1_000;
    s.run(3_000);
    s.down_from[2] = i64::MAX;
    s.run(7_000);
    let largest = s.largest_entries.clone();
    let finals: Vec<Frame> = (0..3).map(|i| s.final_frame(i)).collect();
    eprintln!("largest Entries message per member: {largest:?} B (L_msg {L_MSG}); final frames {finals:?}");
    assert!(largest.iter().all(|b| *b <= L_MSG), "an Entries message past L_msg: {largest:?}");
    assert!(finals[2].0 + 60 >= finals[0].0, "member 2 caught up: {finals:?}");
}

/// P2-2 (coordinator 11-30, after @fable-reviewer): a player's input is never refused by the own budget. Member 0 signs
/// 20 inputs every 50 ms at its present (400 a second, past its rate, as a machine stamping several inputs a frame
/// does) for 5 s: none is refused. An edit signed then is still refused OverRate (API and script callers try again).
/// Red before: inputs were refused OverRate once the burst was spent.
#[test]
fn a_players_inputs_are_never_refused_by_the_own_budget() {
    let mut s = Sim::new(2, 2203);
    s.every_ms = vec![0; 2];
    s.run(500);
    let mut refused = 0;
    let mut signed = 0;
    let mut p = Frame(present_frame(&s));
    for round in 0..100 {
        if round > 0 {
            let t = s.now / MS + 50;
            s.run(t);
            p = Frame(present_frame(&s));
        }
        for _ in 0..20 {
            let e = s.builders[0].next_unsigned(Class::Input, p, Bytes::from_static(b"hand"));
            match s.nodes[0].submit(e) {
                Ok(e) => {
                    signed += 1;
                    s.submitted[0].push(e.id());
                    s.submitted_at[0].push(p);
                }
                Err(err) => {
                    refused += 1;
                    eprintln!("refused: {err:?}");
                }
            }
        }
    }
    // At the last burst's stamp, with the budget spent by it.
    let edit = s.builders[0].next_unsigned(Class::Edit, p, Bytes::from_static(b"edit"));
    let edit = s.nodes[0].submit(edit);
    eprintln!("inputs signed {signed}, refused {refused}; the edit after: {:?}", edit.as_ref().map(|e| e.id()));
    assert_eq!(refused, 0, "a player's input refused");
    assert_eq!(edit.err(), Some(SubmitError::OverRate), "an edit past the own budget is still OverRate");
}

/// Every member keeps waiting entries on disk past `defer_bytes` of memory ([`crate::defer_store`] on a `SimFs`).
pub(super) fn defer_all(s: &mut Sim) {
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes
        .into_iter()
        .map(|n| {
            let mut fs = crate::store::SimFs::new();
            crate::store::Fs::create_dir_all(&mut fs, std::path::Path::new("d")).unwrap();
            let st = crate::defer_store::FsDeferStore::create(
                fs,
                std::path::Path::new("d"),
                crate::defer_store::DEFER_DISK_CAP,
            );
            n.with_defer_store(Box::new(st))
        })
        .collect();
}

/// P2-2 (the coordinator's ruling (c), condition 4): everything member 2 of 3 sends is held for 9 s while it keeps
/// signing two hands a frame (unpaced), then flushed at once, as a transport does after a stall. Under the outage
/// mark's longest setting (10 s, so no outage allowance: the flush waits for the token rate) and with 32 KiB of memory
/// per queue, the others keep most of it on
/// disk, shed none of it (an honest author never reaches its allowance), and everyone catches up. Red before: past
/// the pending cap and the queue the flush was dropped.
#[test]
fn an_honest_backlog_waits_on_disk_and_is_never_shed() {
    let mut s = Sim::with(3, 2205, |c| {
        c.defer_bytes = 32 << 10;
        c.outage_silence_s = 1_000.0;
    });
    s.clock = Clock(60);
    s.per_frame = vec![Some((2, 0)); 3];
    defer_all(&mut s);
    s.run(1_000);
    s.holding = Some(2);
    s.run(10_000);
    s.release();
    let mut disk = [0u64; 3];
    for t in (10_100..=30_000).step_by(100) {
        s.run(t);
        for (i, d) in disk.iter_mut().enumerate() {
            *d = (*d).max(s.nodes[i].defer_disk_bytes().unwrap_or(0));
        }
    }
    let fin: Vec<Frame> = (0..3).map(|i| s.final_frame(i)).collect();
    let shed: Vec<u64> = (0..3).map(|i| s.nodes[i].shed_entries()).collect();
    eprintln!("9 s held, unpaced: peak bytes on disk {disk:?}; shed {shed:?}; final frames at 30 s {fin:?}");
    assert!(disk[0] > 0 && disk[1] > 0, "the backlog never reached the disk: {disk:?}");
    assert_eq!(shed, vec![0; 3], "an honest backlog was shed");
    assert!(fin.iter().all(|f| f.0 >= 60 * 28), "a member didn't catch up: {fin:?}");
    for i in 0..3 {
        assert!(s.events[i].iter().all(|e| !matches!(e, AgreeEvent::Refused { .. })), "member {i} refused");
    }
    s.assert_same_final_log();
}

/// P2-2 (condition 1): member 2 sends member 0 many entries that claim member 1 as their author but are signed with
/// member 2's key. Past member 2's check budget they wait in member 2's own unverified queue: member 1's allowance and
/// queue are untouched, and member 1's real entries are taken in at once. Red before: past the budget they were
/// dropped unchecked (`dropped_unchecked`), and nothing waited.
#[test]
fn forged_entries_wait_in_their_senders_queue_and_never_touch_the_claimed_author() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node(2207);
    let clock = Clock(60);
    let _ = node.tick(HostTime(0), &clock);
    // Member 1's entries with a broken signature: what a forger without member 1's key can send.
    let mut claims = EntryBuilder::new(&keys, 1);
    for i in 0..23_000u64 {
        let mut e = claims.next(Class::Input, Frame(i / 2), Bytes::from_static(b"x"));
        e.sig.0[0] ^= 1;
        let _ = node.receive(keys.key(2), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(0));
    }
    let (waiting, shed) = node.unchecked_state();
    eprintln!("forged: {waiting} waiting unverified in the forger's queue, {shed} shed");
    assert!(waiting > 0, "nothing waited past the forger's check budget: the test doesn't bite");
    assert_eq!(node.deferred_entries(), 0, "a forgery reached an author's queue");
    let held = node.held_entries();
    let mut real = EntryBuilder::new(&keys, 1);
    for i in 0..50u64 {
        let e = real.next(Class::Input, Frame(i), Bytes::from_static(b"y"));
        assert!(node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(0)).is_ok());
    }
    assert_eq!(node.held_entries(), held + 50, "member 1's real entries waited behind the forgeries");
    assert_eq!(node.shed_entries(), 0);
}

/// P2-2 (hard condition 1a): 2,000 entries packed eight a frame arrive at once from one author, past the old four-second
/// cap and its queue (`sized`). None is refused:
/// `receive` accepts every one and no `Refused` event comes (they wait, or are shed past the author's honest allowance
/// with their place kept). Red before: past the pending cap and the queue they were refused `RateExceeded`.
#[test]
fn a_flood_is_never_refused() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node_with(2209, sized);
    let mut b = EntryBuilder::new(&keys, 1);
    let mut errors = 0;
    for i in 0..2000u64 {
        let e = b.next(Class::Input, Frame(i / 8), Bytes::from_static(b"x"));
        if node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(0)).is_err() {
            errors += 1;
        }
    }
    let refused = node.events().iter().filter(|e| matches!(e, AgreeEvent::Refused { .. })).count();
    eprintln!("2,000 at once: {errors} receive errors, {refused} refused");
    assert_eq!((errors, refused), (0, 0), "a flood was refused");
}

/// P2-2 (@engine-architect's M1 and @fable-reviewer's F1 on a0cd073f7; condition 3): member 1 floods member 0 until
/// its waiting entries fill the deferred store's cap; then member 2 brings an honest backlog that also goes past
/// memory. At the cap the author furthest over its allowance sheds, member 1, until member 2's entries fit: none of
/// member 2's is shed. Red before: the cap counted released bytes and one shed freed none, so member 2's were shed.
#[test]
fn at_the_disk_cap_the_flooder_sheds_and_an_honest_backlog_is_kept() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node_with(2211, |c| {
        sized(c);
        c.defer_bytes = 2 << 10;
    });
    let one = EntryBuilder::new(&keys, 1).next(Class::Input, Frame(0), Bytes::from_static(b"x")).encode().len() as u64;
    let mut fs = crate::store::SimFs::new();
    crate::store::Fs::create_dir_all(&mut fs, std::path::Path::new("d")).unwrap();
    node = node.with_defer_store(Box::new(crate::defer_store::FsDeferStore::create_with(
        fs,
        std::path::Path::new("d"),
        400 * one,
        16 * one,
    )));
    let clock = Clock(60);
    let _ = node.tick(HostTime(3 * SEC), &clock);
    let at = HostTime(3 * SEC);
    // Member 1: entries packed 20 a frame, far past what the store holds.
    let mut flood = EntryBuilder::new(&keys, 1);
    for i in 0..3_000u64 {
        let e = flood.next(Class::Input, Frame(i / 20), Bytes::from_static(b"x"));
        let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
    }
    let full = node.defer_disk_bytes().unwrap_or(0);
    // Member 2: an honest backlog, two a frame over the last 2.5 s before the present.
    let mut honest = EntryBuilder::new(&keys, 2);
    for i in 0..300u64 {
        let e = honest.next(Class::Input, Frame(30 + i / 2), Bytes::from_static(b"x"));
        let _ = node.receive(keys.key(2), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
    }
    let shed = node.shed_authors();
    eprintln!("store full at {full} B (cap {} B); shed authors {:?}", 400 * one, shed.len());
    assert!(full + 20 * one >= 400 * one, "the flood never filled the store: the test doesn't bite");
    assert!(shed.contains(&keys.key(1)), "the flooder didn't shed");
    assert!(!shed.contains(&keys.key(2)), "an honest backlog was shed at the disk cap");
}

/// P2-2 (the coordinator's condition 2, @engine-architect's Q4): after a flood is shed, its hole is asked for again only
/// once the author's queue has drained below half of what it held, at most what there is room for, and never on the
/// timer alone. Red before: the range refetch asked for the dropped part on its timer while the queue was still full.
#[test]
fn a_shed_hole_is_asked_for_only_once_the_queue_has_room() {
    use crate::codec::{Wire, decode, encode};
    let (keys, mut node, _) = lone_node_with(2213, sized);
    let clock = Clock(60);
    let budget = super::sized_budget(60);
    let mut t = 3 * SEC;
    let _ = node.tick(HostTime(t), &clock);
    let mut flood = EntryBuilder::new(&keys, 1);
    let mut chain = None;
    for i in 0..3_000u64 {
        let e = flood.next(Class::Input, Frame(i / 20), Bytes::from_static(b"x"));
        chain.get_or_insert(e.entry.chain);
        let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(t));
    }
    let chain = chain.expect("a chain");
    let full = node.deferred_entries();
    let mut asks: Vec<(usize, u32)> = Vec::new();
    for _ in 0..200 {
        t += 100 * MS;
        for o in node.tick(HostTime(t), &clock) {
            if let Ok(Wire::FetchRange { author, chain: c, count, .. }) = decode(&o.bytes)
                && author == keys.key(1)
                && c == chain
            {
                asks.push((node.deferred_entries(), count));
            }
        }
    }
    eprintln!("queue held {full} after the flood; asks (waiting, count): {:?}", &asks[..asks.len().min(8)]);
    assert!(!asks.is_empty(), "the hole was never asked for again");
    for (waiting, count) in &asks {
        assert!(2 * waiting < full + budget.burst as usize, "asked with {waiting} of {full} still waiting");
        assert!((*count as usize) <= full + budget.burst as usize, "asked for {count}, past the room");
    }
}

/// P2-2 (@engine-architect's M2 and @fable-reviewer's F2 on a0cd073f7): member 1's own vote claims a head far past what
/// it sent; its flood is still shed past its allowance, since an author's claim on its own chain makes nothing needed.
/// Red before: any one verified claim, the author's own included, made everything up to it needed and never shed.
#[test]
fn a_flooders_claim_on_its_own_chain_does_not_lift_its_allowance() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node_with(2215, sized);
    let clock = Clock(60);
    let _ = node.tick(HostTime(3 * SEC), &clock);
    let mut flood = EntryBuilder::new(&keys, 1);
    let first = flood.next(Class::Input, Frame(0), Bytes::from_static(b"x"));
    let key = pe_log::ChainKey { author: keys.key(1), chain: first.entry.chain };
    let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![first])), HostTime(3 * SEC));
    node.claim_for_test(keys.key(1), key, 100_000);
    for i in 1..3_000u64 {
        let e = flood.next(Class::Input, Frame(i / 20), Bytes::from_static(b"x"));
        let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(3 * SEC));
    }
    eprintln!("self-claimed flood: {} waiting, {} shed", node.deferred_entries(), node.shed_entries());
    assert!(node.shed_entries() > 0, "a flooder's claim on its own chain lifted its allowance");
}

/// P2-2 (P2-4 found it: an honest flush of about 35,000 entries stalled for good at one seq): the range index dropped each
/// chain's rows for entries stamped below `kept_from`, final or not, on the old rule that nobody asks that far back
/// (an entry there was late everywhere before P2-1). Since P2-1 an honest member back from a long dark spell is asked
/// for exactly those, and an index without them answers from a higher seq, so the hole never fills. With `keep_s` at
/// 2 s, everything member 2 sends from 1 s to 6 s is lost: the others fetch that stretch by range once it's back, and
/// every entry it signed is final everywhere. Red before: member 2's chain stayed final at its last entry before 1 s.
#[test]
fn an_entry_not_final_yet_is_served_by_range_however_old_its_stamp() {
    let mut s = Sim::with(3, 2451, |c| c.keep_s = 2.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((2, 0)); 3];
    s.mute = Some((2, 1_000, 6_000));
    s.run(20_000);
    s.per_frame = vec![None; 3];
    s.every_ms = vec![0; 3];
    s.run(40_000);
    let key = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    let last = s.submitted[2].len() as u64;
    let heads: Vec<Option<u64>> = (0..3)
        .map(|i| s.nodes[i].final_cut().and_then(|c| c.cut.heads.iter().find(|h| h.chain == key.chain).map(|h| h.seq)))
        .collect();
    let linked: Vec<u64> = (0..2).map(|i| s.nodes[i].linked_seq(&key)).collect();
    eprintln!("member 2 signed {last}; its chain's final head at each member {heads:?}; linked at 0 and 1 {linked:?}");
    assert!(heads.iter().all(|h| *h == Some(last)), "member 2's entries aren't all final: {heads:?} of {last}");
}

/// The longest time (ms) member `i`'s final frame stood still from `from_ms` to `until_ms`, sampled every 100 ms.
fn longest_stand_still(s: &mut Sim, i: usize, from_ms: i64, until_ms: i64) -> (i64, Vec<i64>) {
    let (mut last, mut since, mut longest) = (s.final_frame(i), from_ms, 0);
    let mut t = from_ms;
    while t < until_ms {
        t += 100;
        s.run(t);
        let f = s.final_frame(i);
        if f != last {
            longest = longest.max(t - 100 - since);
            (last, since) = (f, t);
        }
    }
    longest = longest.max(until_ms - since);
    (longest, (0..s.nodes.len()).map(|j| s.final_frame(j).0 as i64).collect())
}

/// @shader-lang's probe: three members at 120 Hz, two hands a frame each; member 1 is dark from 3 s to
/// 63 s and comes back with its whole backlog (about 14,400 entries, P2-2). Returns member 0's longest stand-still from
/// 62 s to 80 s (ms), the final frames at 80 s, and each member's faults, refusals and equivocations.
fn long_dark_return(f: impl Fn(&mut NodeConfig)) -> (i64, Vec<i64>, Vec<usize>) {
    let mut s = Sim::with(3, 504, f);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 3];
    s.partition = Some((1, 3_000, 63_000));
    s.run(62_000);
    let (still, finals) = longest_stand_still(&mut s, 0, 62_000, 80_000);
    let bad = (0..3)
        .map(|i| {
            s.events[i]
                .iter()
                .filter(|e| {
                    matches!(e, AgreeEvent::Fault(_) | AgreeEvent::Refused { .. } | AgreeEvent::Equivocation { .. })
                })
                .count()
        })
        .collect();
    (still, finals, bad)
}

/// v0.1.3: members 0 and 2 keep finalizing through member 1's return from a long dark, and nobody counts a fault.
/// Red before: every leader capped its cut at member 1's last-held stamp (about 3 s), below its parent's frame, so nobody
/// proposed until the cap's wait lapsed (about 30 s). [V, release] 1.5 s at most now; the stand-still left is the cap's
/// 1 s for a chain far below the parent, plus a view. Member 1's own catch-up isn't asserted here: it is the cliff fix's (its node rows).
#[test]
fn a_quorum_keeps_finalizing_when_a_member_returns_from_a_long_dark() {
    let (still, finals, bad) = long_dark_return(|_| {});
    eprintln!("member 0's longest stand-still {still} ms; final frames {finals:?} at 80 s; faults etc. {bad:?}");
    assert!(still <= 2_000, "member 0's final frame stood still {still} ms through member 1's return");
    assert_eq!(bad, [0, 0, 0], "a member counted a fault, a refusal or an equivocation across the return");
}

/// The control: with the cap held far below the parent as before v0.1.3 (`CapHeldBelowParent`), the same return
/// stands still for most of the window. The hold bucket (v0.1.4) is made too large to empty here: on its own it bounds
/// this stand-still too, at about 6 s (3 s of hold refilling at 0.5 a second) [V, release, seed 504: 6,000 ms, against
/// 16,900 ms without it], so with it the control would no longer show the far-below rule's effect.
#[cfg(feature = "mutants")]
#[test]
fn held_below_the_parent_the_cap_stands_a_quorum_still_after_a_long_dark() {
    let (still, finals, _) = long_dark_return(|c| {
        c.mutation = Some(crate::core::Mutation::CapHeldBelowParent);
        c.cap_hold_s = 1e6;
    });
    eprintln!("CapHeldBelowParent: member 0's longest stand-still {still} ms; final frames {finals:?} at 80 s");
    assert!(still >= 10_000, "the control stood still only {still} ms");
}

/// @fable-reviewer's measurement for the far-below rule: n = 3 at 120 Hz, two hands a frame each, member 1's link to
/// member 0 slower by `delay_ms` (1 -> 2 fast), 30 s. Returns member 0's longest stand-still after 5 s (ms), its mean
/// lag (s), the abstentions summed over the members, and the entries made final below an earlier final frame, summed.
#[cfg(feature = "mutants")]
fn slow_link_at_three(seed: u64, delay_ms: i64, f: impl Fn(&mut NodeConfig)) -> (i64, f64, u64, usize) {
    let mut s = Sim::with(3, seed, f);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 3];
    s.slow_link = Some((1, 0, delay_ms, 0));
    let (mut last, mut since, mut worst, mut lag_sum, mut n) = (Frame(0), 5_000, 0, 0.0, 0);
    for t in (100..=30_000).step_by(100) {
        s.run(t);
        let f = s.final_frame(0);
        if t > 5_000 {
            lag_sum += t as f64 / 1000.0 - f.0 as f64 / 120.0;
            n += 1;
            if f > last {
                since = t;
            } else {
                worst = worst.max(t - since);
            }
        }
        last = f;
    }
    s.assert_same_final_log();
    let abstained = (0..3).map(|i| s.nodes[i].abstentions()).sum();
    let passed = (0..3).map(|i| s.passed(i).len()).sum();
    (worst, lag_sum / n as f64, abstained, passed)
}

#[cfg(feature = "mutants")]
#[test]
#[ignore = "measurement (@fable-reviewer, far-below rule): cargo test -p pe-agree --release --features mutants --lib -- --ignored far_below_on_a_slow_link --nocapture"]
fn far_below_on_a_slow_link_at_three_against_main() {
    use crate::core::Mutation;
    for delay in [500, 1_500] {
        for seed in 301..=304 {
            let main = slow_link_at_three(seed, delay, |c| c.mutation = Some(Mutation::CapHeldBelowParent));
            let now = slow_link_at_three(seed, delay, |_| {});
            eprintln!(
                "1 -> 0 +{delay} ms seed {seed}: (stand-still ms, mean lag s, abstentions, passed) main {main:?},                  far-below rule {now:?}"
            );
        }
    }
}
