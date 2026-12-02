//! v0.1.3 part 2, P2-4: delivery (design note 7, test 1; the user's hard condition 1a). Every entry its author signed
//! reaches every member and is final there at its stamp, whatever the order, duplication or loss in transit, and no
//! member's horizon passes an entry it doesn't hold yet.

use super::*;

/// What one delivery run saw, per member.
#[derive(Debug)]
struct Delivered {
    final_frames: Vec<u64>,
    /// Entries each author signed, and, per author, how many of them some member's final cut doesn't include yet (the
    /// most over the members: its last signed seq less the chain's head in that member's final cut).
    signed: Vec<usize>,
    missing: Vec<u64>,
    voids: Vec<usize>,
    shed: Vec<u64>,
    refused: Vec<usize>,
    faults: Vec<usize>,
    /// (member, entry) pairs the horizon rule found not held yet, summed over its checks.
    unheld_checked: usize,
    /// The longest the lowest final frame stood still, in seconds (checked every 100 ms).
    stood_still_s: f64,
}

/// Members on per-frame hands (two a frame) and an edit every half second, under `impair` on every link from the
/// start; member `i` signs until `stop_ms[i]`, and the run ends at `end_ms`. `f` sets the run up further. The horizon
/// rule is checked every 100 ms throughout.
fn delivery_run(seed: u64, impair: Impair, stop_ms: &[i64], end_ms: i64, f: impl Fn(&mut Sim)) -> (Sim, Delivered) {
    let n = stop_ms.len();
    let mut s = Sim::new(n as u32, seed);
    s.clock = Clock(60);
    s.per_frame = vec![Some((2, 0)); n];
    s.edit_every = vec![30; n];
    s.impair = impair;
    f(&mut s);
    let mut held = vec![std::collections::HashSet::new(); n];
    let mut t = 0;
    let mut unheld_checked = 0;
    let (mut low_was, mut since, mut stood_still_ms) = (0u64, 0i64, 0i64);
    while t < end_ms {
        t += 100;
        for (i, &stop) in stop_ms.iter().enumerate() {
            if t > stop {
                s.per_frame[i] = None;
                s.every_ms[i] = 0;
                s.edit_every[i] = 0;
            }
        }
        s.run(t);
        unheld_checked += s.assert_horizon_holds(&mut held);
        let low = (0..n).map(|i| s.final_frame(i).0).min().unwrap_or(0);
        if low > low_was {
            (low_was, since) = (low, t);
        }
        stood_still_ms = stood_still_ms.max(t - since);
    }
    s.assert_same_final_log();
    // Final means in a final cut, not held: `entries_at` serves pending entries too (@fable-reviewer's F1 on P2-4).
    // Each author signs on one chain, its seqs counting its entries from 1.
    let missing = (0..n)
        .map(|i| {
            let (chain, last) = (s.builders[i].chain(), s.submitted[i].len() as u64);
            let head = |j: usize| {
                s.nodes[j].final_cut().and_then(|c| c.cut.heads.iter().find(|h| h.chain == chain).map(|h| h.seq))
            };
            (0..n).map(|j| last.saturating_sub(head(j).unwrap_or(0))).max().unwrap_or(0)
        })
        .collect();
    let count = |i: usize, p: fn(&AgreeEvent) -> bool| s.events[i].iter().filter(|e| p(e)).count();
    let d = Delivered {
        final_frames: (0..n).map(|i| s.final_frame(i).0).collect(),
        signed: (0..n).map(|i| s.submitted[i].len()).collect(),
        missing,
        voids: (0..n).map(|i| s.voids(i).len()).collect(),
        shed: (0..n).map(|i| s.nodes[i].shed_entries()).collect(),
        refused: (0..n).map(|i| count(i, |e| matches!(e, AgreeEvent::Refused { .. }))).collect(),
        faults: (0..n).map(|i| count(i, |e| matches!(e, AgreeEvent::Fault(_)))).collect(),
        unheld_checked,
        stood_still_s: stood_still_ms as f64 / 1000.0,
    };
    (s, d)
}

fn assert_delivered(d: &Delivered, what: &str) {
    eprintln!("{what}: {d:?}");
    assert!(d.signed.iter().all(|&k| k > 0), "{what}: nothing signed");
    assert!(d.final_frames.iter().all(|&f| f > 0), "{what}: nothing final");
    assert!(d.missing.iter().all(|&k| k == 0), "{what}: signed entries not in every member's final cut");
    assert!(d.voids.iter().all(|&k| k == 0), "{what}: voids");
    assert!(d.shed.iter().all(|&k| k == 0), "{what}: an honest entry shed");
    assert!(d.refused.iter().all(|&k| k == 0), "{what}: refused");
    assert!(d.faults.iter().all(|&k| k == 0), "{what}: faults");
    assert!(d.unheld_checked > 0, "{what}: the horizon rule never met an entry not held yet");
}

/// Test 1: three members sign for 20 s on links that lose 10 % of messages, duplicate 5 % and reorder within 200 ms,
/// then go quiet. Every entry each signed is final at every member (the final logs agree), nothing is void, shed,
/// refused or a fault, and no horizon passes an entry not held. One seed also has a 1 s delay spike every 10 s.
#[test]
fn every_signed_entry_is_final_everywhere_through_loss_duplicates_and_reordering() {
    let impair = Impair { loss_pm: 100, dup_pm: 50, reorder_ms: 200, spike: None };
    for seed in [2401, 2402, 2403] {
        let (_, d) = delivery_run(seed, impair, &[20_000; 3], 40_000, |_| {});
        assert_delivered(&d, &format!("seed {seed}"));
    }
    let spiky = Impair { spike: Some((10_000, 1_000, 1_000)), ..impair };
    let (_, d) = delivery_run(2404, spiky, &[20_000; 3], 40_000, |_| {});
    assert_delivered(&d, "seed 2404, 1 s spikes");
}

/// Test 1's lost tail: member 0's last 300 ms of entries never reach anyone as it sent them, and then it goes quiet
/// while the others sign on. Only its head announcements show the others the tail; they fetch it, and it's final
/// everywhere.
#[test]
fn a_lost_tail_is_found_and_final_everywhere() {
    let (s, d) = delivery_run(2411, Impair::default(), &[5_000, 20_000, 20_000], 30_000, |s| {
        s.lose_own = Some((0, None, 4_700, 5_000));
    });
    let tail = s.submitted_at[0].iter().filter(|f| f.0 >= 4_700 * 60 / 1000).count();
    eprintln!("lost tail: {tail} entries of member 0 signed from 4.7 s");
    assert!(tail >= 30, "the tail is member 0's last 300 ms: {tail}");
    assert_delivered(&d, "lost tail");
}

/// Test 1's high seq first: member 0's own entries to member 2 are lost from 2 s to 3 s, so member 2 holds later
/// entries of member 0's chain before the hole below them. Its horizon never passes the hole (checked every 100 ms),
/// the hole is fetched, and everything is final everywhere.
#[test]
fn a_high_seq_first_never_moves_the_horizon_past_the_hole() {
    let (_, d) = delivery_run(2421, Impair::default(), &[10_000; 3], 20_000, |s| {
        s.lose_own = Some((0, Some(2), 2_000, 3_000));
    });
    assert_delivered(&d, "high seq first");
}

/// What [`honest_flush_run`] measured at the receivers (members 0 and 1).
#[derive(Debug)]
struct Flush {
    /// Entries member 2 signed while held, and the encoded size of one.
    flushed: usize,
    entry_bytes: usize,
    /// At each receiver, over the catch-up: the most entries waiting (memory and disk), on disk, and the disk's bytes.
    peak_waiting: [usize; 2],
    peak_on_disk: [usize; 2],
    peak_disk_bytes: [u64; 2],
    /// The highest ratio of the disk's bytes to the bytes of the records still waiting there (pinned over live), at
    /// moments with at least 100 records on disk.
    peak_pinned_ratio: [f64; 2],
    /// Seconds from the flush until both receivers' final cuts included member 2's last flushed entry.
    caught_up_s: Option<f64>,
    shed: [u64; 2],
    refused: [usize; 2],
    /// Every 10 s from the flush: seconds, and how far each receiver had linked member 2's chain (its seq).
    progress: Vec<(i64, [u64; 2])>,
    /// Entries shed from member 2's unverified queue at each receiver (no hole kept: fetched again by range).
    unchecked_shed: [u64; 2],
}

/// P2-2's review asked for it (P2-4): member 2 of 3 signs two hands a frame at 60 Hz for `held_s` seconds with
/// everything it sends held, as a stalled uplink, then flushed at once; members 0 and 1 keep waiting entries on disk
/// past `defer_bytes` of memory per queue (the default, 2 MiB, or a smaller one to reach the disk) as pe-app does.
/// `outage_off` sets the outage mark past the hold, so the flush waits for the token rate alone (the worst case).
/// Measured every 100 ms until `held_s` + `after_s`.
fn honest_flush_run(held_s: i64, after_s: i64, outage_off: bool, defer_bytes: Option<usize>) -> Flush {
    let mut s = Sim::with(3, 2441, |c| {
        if outage_off {
            c.outage_silence_s = 10_000.0;
        }
        if let Some(b) = defer_bytes {
            c.defer_bytes = b;
        }
    });
    s.clock = Clock(60);
    s.per_frame = vec![Some((2, 0)); 3];
    super::admission::defer_all(&mut s);
    s.run(1_000);
    let entry_bytes = s.nodes[0].entries_at(Frame(10)).expect("kept")[0].encode().len();
    let before = s.submitted[2].len();
    s.holding = Some(2);
    s.run(1_000 + held_s * 1_000);
    let flushed = s.submitted[2].len() - before;
    // Member 2's last flushed entry: its one chain's seq counts its entries from 1.
    let (chain, last) = (s.builders[2].chain(), s.submitted[2].len() as u64);
    s.release();
    let start = s.now;
    let mut f = Flush {
        flushed,
        entry_bytes,
        peak_waiting: [0; 2],
        peak_on_disk: [0; 2],
        peak_disk_bytes: [0; 2],
        peak_pinned_ratio: [0.0; 2],
        caught_up_s: None,
        shed: [0; 2],
        refused: [0; 2],
        progress: Vec::new(),
        unchecked_shed: [0; 2],
    };
    let key = pe_log::ChainKey { author: s.keys.key(2), chain };
    let end = (1 + held_s + after_s) * 1_000;
    let mut t = 1_000 + held_s * 1_000;
    while t < end {
        t += 100;
        s.run(t);
        for i in 0..2 {
            let n = &s.nodes[i];
            let on_disk = n.deferred_on_disk();
            let bytes = n.defer_disk_bytes().unwrap_or(0);
            f.peak_waiting[i] = f.peak_waiting[i].max(n.deferred_entries());
            f.peak_on_disk[i] = f.peak_on_disk[i].max(on_disk);
            f.peak_disk_bytes[i] = f.peak_disk_bytes[i].max(bytes);
            if on_disk >= 100 {
                let ratio = bytes as f64 / (on_disk * entry_bytes) as f64;
                f.peak_pinned_ratio[i] = f.peak_pinned_ratio[i].max(ratio);
            }
        }
        if (t - 1_000 - held_s * 1_000) % 10_000 == 0 {
            let linked = [s.nodes[0].linked_seq(&key), s.nodes[1].linked_seq(&key)];
            f.progress.push(((t - 1_000 - held_s * 1_000) / 1_000, linked));
        }
        let included = |i: usize| s.nodes[i].final_cut().is_some_and(|c| c.cut.includes(&chain, last));
        if f.caught_up_s.is_none() && included(0) && included(1) {
            f.caught_up_s = Some((s.now - start) as f64 / 1e9);
        }
    }
    for i in 0..2 {
        f.unchecked_shed[i] = s.nodes[i].unchecked_state().1;
        f.shed[i] = s.nodes[i].shed_entries();
        f.refused[i] = s.events[i].iter().filter(|e| matches!(e, AgreeEvent::Refused { .. })).count();
    }
    // Each member trims its memory at the time cap on its own: compare the lowest final cut's log from the highest
    // frame all still keep (`entries_for_cut`: `entries_at` also serves pending entries, which members hold apart).
    let kept = (0..3).map(|i| s.nodes[i].kept_from()).max().unwrap();
    let lowest = (0..3).min_by_key(|&i| s.final_frame(i)).unwrap();
    if let Some(cut) = s.nodes[lowest].final_cut().map(|c| c.cut.clone()) {
        for fr in kept.0..cut.at.frame.0 {
            let log = |i: usize| {
                s.nodes[i].entries_for_cut(&cut, Frame(fr)).map(|v| v.iter().map(|e| e.id()).collect::<Vec<_>>())
            };
            assert!((1..3).all(|i| log(i) == log(0)), "the final logs differ at frame {fr}");
        }
    }
    f
}

/// P2-4's measurement of the honest flush P2-2's review asked for: about 35,000 entries (292 s of two hands a frame at
/// 60 Hz) held, then flushed at once: with the outage allowance and without it, and without it with 32 KiB of memory
/// per queue (as P2-2's honest backlog row), so the flush waits on disk. Nothing is shed or refused, and both
/// receivers make the whole flush final. Prints the peaks that size `DEFER_DISK_CAP` and the pinned-over-live ratio
/// agreement.md 2 states.
#[test]
#[cfg_attr(debug_assertions, ignore = "about 6 min of three members: release (--include-ignored)")]
fn an_honest_flush_of_35000_entries_is_never_shed_and_catches_up() {
    for (outage_off, defer_bytes) in [(false, None), (true, None), (true, Some(32 << 10))] {
        let f = honest_flush_run(292, 120, outage_off, defer_bytes);
        let outage = if outage_off { "off" } else { "on" };
        eprintln!("honest flush, outage allowance {outage}, defer_bytes {defer_bytes:?}: {f:#?}");
        assert!(f.flushed >= 35_000 && f.entry_bytes > 0, "{f:?}");
        assert_eq!((f.shed, f.refused), ([0; 2], [0; 2]), "{f:?}");
        assert!(f.caught_up_s.is_some(), "a member never caught up: {f:?}");
    }
}

/// P2-4, @fable-reviewer's question on P2-2 round 4 (a measurement): the receiver's side of the range-index hole.
/// Four members with `keep_s` 2 s sign two hands a frame; member 3 is deaf from 1 s to 6 s (it sends, receives
/// nothing), so it lacks entries already final at the others, stamped below their `kept_from` by the time it asks.
/// Prints whether it reaches the others' final head and how: its range asks answered from a higher seq
/// (`range_answers_above` at the servers) and its final frame against theirs.
#[test]
fn a_deaf_member_catches_up_with_entries_final_elsewhere() {
    let mut s = Sim::with(4, 2461, |c| c.keep_s = 2.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((2, 0)); 4];
    s.deaf = Some((3, 1_000, 6_000));
    let mut trace = Vec::new();
    for t in (2_000..=30_000).step_by(2_000) {
        if t > 20_000 {
            s.per_frame = vec![None; 4];
            s.every_ms = vec![0; 4];
        }
        s.run(t);
        trace.push((t / 1_000, (0..4).map(|i| s.final_frame(i).0).collect::<Vec<_>>()));
    }
    let above: Vec<u64> = (0..4).map(|i| s.nodes[i].range_answers_above()).collect();
    let by_id: Vec<u64> = (0..4).map(|i| s.nodes[i].by_id_inserted()).collect();
    let linked: Vec<Vec<u64>> = (0..3)
        .map(|a| {
            let key = pe_log::ChainKey { author: s.keys.key(a), chain: s.builders[a].chain() };
            (0..4).map(|i| s.nodes[i].linked_seq(&key)).collect()
        })
        .collect();
    let signed: Vec<usize> = (0..4).map(|i| s.submitted[i].len()).collect();
    eprintln!("deaf member: final frames by time {trace:?}");
    eprintln!(
        "signed {signed:?}; linked per author (rows) at each member (columns) {linked:?}; range answers from a higher seq per server {above:?}; entries inserted after an ask by id {by_id:?}"
    );
    let fin: Vec<u64> = (0..4).map(|i| s.final_frame(i).0).collect();
    assert!(fin[3] + 60 >= fin[0], "member 3 never caught up: final frames {fin:?}");
}

/// The coordinator's check (a) on the hostile-member stall (P2-4): four members sign two hands a frame while the
/// links between {0, 1} and {2, 3} are down from 2 s to 17 s, so neither side has a quorum and finality stands still
/// for about 15 s. Every member still signs both hands every frame, stamped at its present (nothing waits for
/// finality: P2-2 removed the backlog gate, and agreement adds no delay), and once the links are back every entry is
/// final at its stamp with no void, none shed or refused, and the horizon rule holds throughout.
#[test]
fn hands_keep_moving_through_a_15_s_finality_stand_still_at_n_4() {
    let (s, d) = delivery_run(2471, Impair::default(), &[25_000; 4], 40_000, |s| {
        s.edit_every = vec![0; 4];
        for (a, b) in [(0, 2), (0, 3), (1, 2), (1, 3)] {
            s.links_down.push((a, b, 2_000, 17_000));
            s.links_down.push((b, a, 2_000, 17_000));
        }
    });
    // Both hands every frame, at the present, from frame 1 until signing stops at 25 s.
    for i in 0..4 {
        let mut per_frame = std::collections::BTreeMap::<u64, u32>::new();
        for f in &s.submitted_at[i] {
            *per_frame.entry(f.0).or_default() += 1;
        }
        let frames = per_frame.len() as u64;
        assert!(frames >= 25 * 60 - 1, "member {i} signed in {frames} frames of 1,500");
        assert!(per_frame.values().all(|&k| k == 2), "member {i}: a frame without both hands");
        let (first, last) = (*per_frame.keys().next().unwrap(), *per_frame.keys().last().unwrap());
        assert_eq!(last - first + 1, frames, "member {i}: a frame skipped while finality stood still");
    }
    assert!(d.stood_still_s >= 12.0, "finality never stood still: {d:?}");
    assert_delivered(&d, "15 s stand-still at n = 4");
}
