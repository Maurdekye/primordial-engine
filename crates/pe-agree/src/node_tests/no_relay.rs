//! Scale fix 5.1: entries go only from their author, never relayed (`NodeConfig::relay` off by default). An entry
//! a dead or lossy link doesn't carry comes by fetch: other voters' heads, a gap, a cut that names it. These gates
//! (@design-reviewer, @coordinator-opus) check that such entries are late but never void as late, and that the final
//! cut keeps moving; each prints the same figures with the old relay on, for comparison.

use super::*;

/// What one run showed at the watched member about one author's entries.
#[derive(Debug)]
struct Seen {
    /// Arrival after the entry's stamp, ms, of the author's entries stamped in the window: (p50, p95, max, count).
    delay: (i64, i64, i64, usize),
    /// The same outside the window, after it (the link back or never down).
    delay_after: (i64, i64, i64, usize),
    /// Late voids among the author's entries, at any member.
    late: usize,
    /// The watched member's final-cut lag (present minus final frame), ms: the worst in the window, after it, and at
    /// the end.
    lag: (i64, i64, i64),
    /// Per member, kB/s over the run: fetch requests sent, and entries sent that weren't the sender's own (relays
    /// and fetch answers). Printed only.
    #[allow(dead_code)]
    fetch: (f64, f64),
}

fn quantiles(mut v: Vec<i64>) -> (i64, i64, i64, usize) {
    if v.is_empty() {
        return (0, 0, 0, 0);
    }
    v.sort_unstable();
    let q = |p: usize| v[(v.len() - 1) * p / 100];
    (q(50), q(95), *v.last().unwrap(), v.len())
}

/// Runs `s` (set up by the caller) to `end_ms`, the window being [from_ms, until_ms), watching `author`'s entries at
/// member `at`. Every member is checked to hold the same final log.
fn watch(s: &mut Sim, author: usize, at: usize, from_ms: i64, until_ms: i64, end_ms: i64) -> Seen {
    s.arrivals = Some((at, BTreeMap::new()));
    let rate = i64::from(s.clock.0);
    let mut lag = (0, 0, 0);
    let mut t = s.now / MS;
    while t < end_ms {
        t = (t + 50).min(end_ms);
        s.run(t);
        let present = s.clock.frame_at(HostTime(s.now)).map_or(0, |f| f.0) as i64;
        let l = (present - s.final_frame(at).0 as i64) * 1000 / rate;
        if t > from_ms && t <= until_ms {
            lag.0 = lag.0.max(l);
        } else if t > until_ms {
            lag.1 = lag.1.max(l);
        }
        lag.2 = l;
    }
    // Every member holds the same final log over the last 50 s (a 60 s window's oldest frames are past retention, which
    // members prune at their own moments).
    let all: Vec<usize> = (0..s.nodes.len()).collect();
    let from = (s.clock.frame_at(HostTime(s.now)).map_or(0, |f| f.0) as i64 - 50 * rate).max(0) as u64;
    s.assert_same_final_log_among(&all, Frame(from));
    let arrived = s.arrivals.take().unwrap().1;
    let (mut inside, mut after) = (Vec::new(), Vec::new());
    for (e, f) in s.submitted[author].iter().zip(&s.submitted_at[author]) {
        let stamp_ns = f.0 as i64 * 1_000_000_000 / rate;
        let Some(&got) = arrived.get(e) else { continue };
        let d = (got - stamp_ns) / MS;
        if stamp_ns >= from_ms * MS && stamp_ns < until_ms * MS {
            inside.push(d);
        } else if stamp_ns >= until_ms * MS {
            after.push(d);
        }
    }
    let mine: Vec<EntryRef> = s.submitted[author].clone();
    let late = (0..s.nodes.len())
        .map(|i| s.voids(i).into_iter().filter(|v| v.1 == VoidReason::Late && mine.contains(&v.0)).count())
        .sum();
    if std::env::var_os("PE_NORELAY_TALLY").is_some() {
        // When the late ones were stamped, ms, and their delay at the watched member.
        let late0: Vec<EntryRef> = s.voids(0).into_iter().filter(|v| v.1 == VoidReason::Late).map(|v| v.0).collect();
        let mut at: Vec<(i64, i64)> = s.submitted[author]
            .iter()
            .zip(&s.submitted_at[author])
            .filter(|(e, _)| late0.contains(e))
            .map(|(e, f)| {
                let st = f.0 as i64 * 1000 / rate;
                (st, arrived.get(e).map_or(-1, |g| g / MS - st))
            })
            .collect();
        at.sort_unstable();
        eprintln!("  late at 0 (stamp ms, delay ms): first {:?} last {:?} n {}", at.first(), at.last(), at.len());
    }
    let n = s.nodes.len() as f64;
    let secs = s.now as f64 / 1e9;
    let kb = |k: &str| s.tally.iter().map(|t| t.get(k).map_or(0, |v| v.1)).sum::<u64>() as f64 / n / secs / 1e3;
    let fetch = (kb("fetch-entries"), kb("entries-relay/fetched"));
    if std::env::var_os("PE_NORELAY_TALLY").is_some() {
        for (i, t) in s.tally.iter().enumerate() {
            let r: Vec<_> = t.iter().filter(|(k, _)| k.starts_with("relay")).collect();
            eprintln!("  member {i}: {r:?}");
        }
    }
    Seen { delay: quantiles(inside), delay_after: quantiles(after), late, lag, fetch }
}

/// n members at 120 Hz, two hands a frame and an edit every 10 frames each; the link between the last member A
/// and member 0 (C) is down both ways for `dark_ms` from 3 s; then 15 s more.
fn dead_pair(n: u32, dark_ms: i64, seed: u64, relay: bool) -> Seen {
    let mut s = Sim::with(n, seed, |c| c.relay = relay);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); n as usize];
    s.edit_every = vec![10; n as usize];
    let a = n as usize - 1;
    let (from, until) = (3_000, 3_000 + dark_ms);
    s.links_down = vec![(a, 0, from, until), (0, a, from, until)];
    s.run(from - 500);
    watch(&mut s, a, 0, from, until, until + 15_000)
}

/// n members at 120 Hz, two hands a frame each; every message to or from the last member is about 100 ms slower and
/// lost with a 5% chance, for the whole run. Watched: its entries at member 0, from 2 s to 14 s.
fn lossy_member(n: u32, seed: u64, relay: bool) -> Seen {
    let mut s = Sim::with(n, seed, |c| c.relay = relay);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); n as usize];
    let k = n as usize - 1;
    s.delay[k] = (205, 230);
    s.loss = Some((k, 50));
    s.run(1_500);
    watch(&mut s, k, 0, 2_000, 14_000, 14_000)
}

/// Whether to run each gate with the old relay on as well, for comparison (`PE_NORELAY_SKIP_ON` skips it).
fn on_too() -> bool {
    std::env::var_os("PE_NORELAY_SKIP_ON").is_none()
}

fn show(what: &str, off: &Seen, on: &Option<Seen>) {
    eprintln!("{what}: relay off {off:?}");
    if let Some(on) = on {
        eprintln!("{what}: relay on  {on:?}");
    }
}

#[test]
fn one_dead_link_at_three_members_delays_entries_but_voids_none() {
    for (dark, seed) in [(10_000, 501), (10_000, 502), (60_000, 503)] {
        let off = dead_pair(3, dark, seed, false);
        let on = on_too().then(|| dead_pair(3, dark, seed, true));
        show(&format!("n = 3, {} s dark, seed {seed}", dark / 1000), &off, &on);
        assert_eq!(off.late, 0, "seed {seed}: entries over the dead link voided as late");
        assert!(off.delay.3 > 0 && off.delay_after.3 > 0, "seed {seed}: no entries seen: {off:?}");
        assert!(off.lag.2 < 1_000, "seed {seed}: the final cut stopped: {off:?}");
    }
}

#[test]
fn one_dead_link_at_four_members_delays_entries_but_voids_none() {
    for seed in [511, 512] {
        let off = dead_pair(4, 10_000, seed, false);
        let on = on_too().then(|| dead_pair(4, 10_000, seed, true));
        show(&format!("n = 4, 10 s dark, seed {seed}"), &off, &on);
        assert_eq!(off.late, 0, "seed {seed}: entries over the dead link voided as late");
        assert!(off.lag.2 < 1_000, "seed {seed}: the final cut stopped: {off:?}");
    }
}

#[test]
#[ignore = "n = 8 is slow in a debug build: run by hand in release (scale fix 5.1's gates)"]
fn one_dead_link_at_eight_members_delays_entries_but_voids_none() {
    for seed in [521, 522] {
        let off = dead_pair(8, 10_000, seed, false);
        let on = on_too().then(|| dead_pair(8, 10_000, seed, true));
        show(&format!("n = 8, 10 s dark, seed {seed}"), &off, &on);
        assert_eq!(off.late, 0, "seed {seed}: entries over the dead link voided as late");
        assert!(off.lag.2 < 1_000, "seed {seed}: the final cut stopped: {off:?}");
    }
}

#[test]
#[ignore = "n = 8 is slow in a debug build: run by hand in release (scale fix 5.1's gates)"]
fn a_slow_lossy_member_at_eight_voids_nothing_without_the_relay() {
    for seed in [531, 532] {
        let off = lossy_member(8, seed, false);
        let on = on_too().then(|| lossy_member(8, seed, true));
        show(&format!("n = 8, one member +100 ms and 5% loss, seed {seed}"), &off, &on);
        assert_eq!(off.late, 0, "seed {seed}: the lossy member's entries voided as late");
        assert!(off.lag.2 < 1_000, "seed {seed}: the final cut stopped: {off:?}");
    }
}

/// n = 8 at 120 Hz, two hands a frame each. The last member stops at 5 s; what it sends member 0 in its last 50 ms is
/// lost, so no later entry shows member 0 the hole, and only a vote's heads do.
fn last_before_a_pause(seed: u64, relay: bool) -> Seen {
    let mut s = Sim::with(8, seed, |c| c.relay = relay);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 8];
    s.links_down = vec![(7, 0, 4_950, 5_000)];
    s.run(4_500);
    s.arrivals = Some((0, BTreeMap::new()));
    s.run(5_000);
    s.per_frame[7] = None;
    s.every_ms[7] = 0;
    watch(&mut s, 7, 0, 4_950, 5_000, 12_000)
}

#[test]
#[ignore = "n = 8 is slow in a debug build: run by hand in release (scale fix 5.1's gates)"]
fn the_last_entries_before_a_pause_reach_a_member_that_lost_them() {
    for seed in [551, 552, 553] {
        let off = last_before_a_pause(seed, false);
        let on = on_too().then(|| last_before_a_pause(seed, true));
        show(&format!("n = 8, last 50 ms before a pause lost to member 0, seed {seed}"), &off, &on);
        assert_eq!(off.late, 0, "seed {seed}: the last entries voided as late");
    }
}

/// n = 32 at 60 Hz, two hands a frame each; member 0's downlink carries at most `rate` bytes a second, and 2% of
/// what it sends or receives is lost. Watched: the last member's entries at member 0, from 2 s to 6 s.
fn congested(rate: i64, seed: u64) -> Seen {
    let mut s = Sim::with(32, seed, |_| {});
    s.clock = Clock(60);
    s.per_frame = vec![Some((2, 0)); 32];
    s.downlink = Some((0, rate));
    s.run(1_500);
    s.loss = Some((0, 20));
    watch(&mut s, 31, 0, 2_000, 6_000, 6_000)
}

#[test]
#[ignore = "n = 32 is slow in a debug build: run by hand in release (scale fix 5.1's gates)"]
fn a_congested_lossy_downlink_at_thirty_two_voids_nothing() {
    // Member 0 receives about 4.3 MB/s at n = 32 without the relay (scale_eval); its downlink is capped 25% above.
    let seed = 561;
    let off = congested(5_400_000, seed);
    eprintln!("n = 32, member 0's downlink at 5.4 MB/s and 2% loss on its links, seed {seed}: {off:?}");
    assert_eq!(off.late, 0, "seed {seed}: entries voided as late");
    assert!(off.lag.2 < 1_000, "seed {seed}: the final cut stopped: {off:?}");
}

#[test]
fn across_a_dead_pair_each_ones_votes_count_in_the_others_views() {
    // n = 4, the link between members 3 (A) and 0 (C) down both ways for 10 s from 3 s. (B) forwards C's votes to A
    // and A's proposals to C: of the blocks A proposes in that time, C's vote for nearly each reaches A by a
    // forwarder, and the other way round. (A certificate takes the first q votes, so with everyone up a forwarded
    // vote, one hop later, seldom makes it; what counts is that it arrives and is taken.)
    let mut s = Sim::with(4, 571, |_| {});
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 4];
    s.links_down = vec![(3, 0, 3_000, 13_000), (0, 3, 3_000, 13_000)];
    s.run(4_000);
    s.qcs = Some((BTreeMap::new(), Vec::new(), Vec::new()));
    s.run(12_000);
    let (blocks, _, fwd) = s.qcs.take().unwrap();
    s.run(16_000);
    s.assert_same_final_log();
    let (ka, kc) = (s.keys.key(3), s.keys.key(0));
    let led = |k: MemberKey| blocks.iter().filter(|(_, (by, _))| *by == k).map(|(b, _)| *b).collect::<Vec<_>>();
    let (a_led, c_led) = (led(ka), led(kc));
    // Of the blocks the leader proposed, those the voter voted for (its vote reached the other two members
    // directly), and of those, the ones whose vote reached the leader by a forwarder. A voter abstains now and then
    // (the outage rule's voter side), so the first count can be below the blocks proposed.
    let reach = |leader: usize, voter: MemberKey, of: &[crate::core::BlockId]| {
        let cast: Vec<_> = of
            .iter()
            .filter(|b| fwd.iter().any(|(t, v, x, r)| *t != leader && !*r && *v == voter && x == *b))
            .collect();
        let got = cast
            .iter()
            .filter(|b| fwd.iter().any(|(t, v, x, r)| *t == leader && *r && *v == voter && x == **b))
            .count();
        (cast.len(), got)
    };
    let (c_cast, c_at_a) = reach(3, kc, &a_led);
    let (a_cast, a_at_c) = reach(0, ka, &c_led);
    eprintln!(
        "A proposed {}: C voted for {c_cast}, {c_at_a} reached A forwarded; C proposed {}: A voted for {a_cast}, {a_at_c} reached C",
        a_led.len(),
        c_led.len()
    );
    assert!(c_cast > 0 && a_cast > 0, "no votes in each other's views: {c_cast}, {a_cast}");
    assert_eq!((c_at_a, a_at_c), (c_cast, a_cast), "a vote cast didn't cross the dead pair");
    let late: usize = (0..4).map(|i| s.voids(i).iter().filter(|v| v.1 == VoidReason::Late).count()).sum();
    assert_eq!(late, 0, "entries voided as late");
}

#[test]
fn no_entry_made_during_a_ten_second_outage_of_three_members_is_voided_as_late_without_the_relay() {
    // The outage rule (agreement.md 3: an outage's entries are delayed, never void as late) at n = 3, the smallest
    // size where the relay sent anything; relay off is the default.
    for seed in [541, 542, 543] {
        let (s, from, until) = outage_run_with(3, 10_000, 30_000, seed, |_| {});
        s.assert_same_final_log();
        let v: Vec<(usize, usize)> = (0..3).map(|i| outage_voids(&s, i, from, until)).collect();
        eprintln!("n = 3 seed {seed}: Late voids (hands, edits) {v:?}");
        assert!(v.iter().all(|x| *x == (0, 0)), "seed {seed}: {v:?}");
    }
}

#[test]
#[ignore = "diagnostic (scale fix 5.1): the outage rule's n = 4 backlog, relay off against on"]
fn diag_outage_backlog_at_four() {
    for relay in [false, true] {
        let mut s = Sim::with(4, 82, |c| c.relay = relay);
        s.clock = Clock(120);
        s.per_frame = vec![Some((2, 0)); 4];
        s.edit_every = vec![10; 4];
        s.run(3_000);
        s.arrivals = Some((0, BTreeMap::new()));
        s.blackout_until = s.now + 10_000 * MS;
        s.run(43_000);
        let got = s.arrivals.take().unwrap().1;
        let rate = 120i64;
        let edits: Vec<EntryRef> = s.edits[3].iter().map(|e| e.0).collect();
        let mut d: Vec<(i64, bool)> = s.submitted[3]
            .iter()
            .zip(&s.submitted_at[3])
            .filter(|(_, f)| f.0 as i64 * 1000 / rate >= 3_000 && (f.0 as i64 * 1000 / rate) < 13_000)
            .filter_map(|(e, _)| got.get(e).map(|g| (g / MS - 13_000, edits.contains(e))))
            .collect();
        d.sort_unstable();
        let late: usize = s.voids(0).iter().filter(|v| v.1 == VoidReason::Late).count();
        eprintln!(
            "relay {relay}: {} of member 3's outage entries reached 0, after the outage's end: first {:?} median {:?} last {:?}; Late at 0: {late}; final {:?}",
            d.len(),
            d.first(),
            d.get(d.len() / 2),
            d.last(),
            (0..4).map(|i| s.final_frame(i)).collect::<Vec<_>>()
        );
    }
}

#[test]
#[ignore = "diagnostic (scale fix 5.1): the outage rule's n = 4 test over seeds 81-100, relay off against on"]
fn diag_outage_seeds_at_four() {
    for relay in [false, true] {
        let mut bad = Vec::new();
        for seed in 81..=100 {
            let (s, from, until) = outage_run_with(4, 10_000, 30_000, seed, |c| c.relay = relay);
            let v: usize = (0..4)
                .map(|i| {
                    let (h, e) = outage_voids(&s, i, from, until);
                    h + e
                })
                .sum();
            if v > 0 {
                bad.push((seed, v));
            }
        }
        eprintln!("relay {relay}: seeds with Late voids (seed, summed over members) {bad:?}");
    }
}
