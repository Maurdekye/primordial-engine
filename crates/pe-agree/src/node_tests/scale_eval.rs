//! scale-eval (design-reviewer, 2026-11-29; @fable-reviewer's two added cases; test-only, for 5.1 no-relay): what agreement and dissemination cost each member as n
//! grows, at the friend test's load (two hand entries a frame at 60 Hz) and at a light load. The sim has no bandwidth
//! limit, so this is demand: bytes each member puts on the network per second, by message kind, and the CPU each
//! member's node spends in `receive` and `act`.

use super::*;

fn report(label: &str, s: &Sim, n: usize, secs: f64, warm_ms: i64, wall: f64) {
    let mut kinds: BTreeMap<&'static str, (u64, u64)> = BTreeMap::new();
    for t in &s.tally {
        for (k, (c, b)) in t {
            let e = kinds.entry(k).or_insert((0, 0));
            e.0 += c;
            e.1 += b;
        }
    }
    let per = |b: u64| b as f64 / n as f64 / secs;
    let total: u64 = kinds.values().map(|v| v.1).sum();
    let low = (0..n).map(|i| s.final_frame(i)).min().unwrap();
    let present = s.clock.frame_at(HostTime(s.now)).map_or(0, |f| f.0);
    let lag_ms = (present - low.0) * 1000 / u64::from(s.clock.0);
    let cpu_ms = s.cpu.iter().sum::<u64>() as f64 / n as f64 / secs / 1e6;
    let cpu_max = *s.cpu.iter().max().unwrap() as f64 / secs / 1e6;
    let voids: usize = (0..n).map(|i| s.voids(i).len()).sum();
    eprintln!(
        "SCALE {label} n={n} secs={secs:.1} (warm {warm_ms} ms) up_per_member={:.1} kB/s ({:.2} Mbit/s) cpu_per_member={cpu_ms:.1} ms/s max={cpu_max:.1} final_lag={lag_ms} ms voids={voids} wall={wall:.1}s",
        per(total) / 1e3,
        per(total) * 8.0 / 1e6
    );
    for (k, (c, b)) in &kinds {
        eprintln!(
            "SCALE {label} n={n}   {k:<22} {:>9.1} msg/s {:>9.1} kB/s  avg {:>6} B",
            *c as f64 / n as f64 / secs,
            per(*b) / 1e3,
            if *c > 0 { b / c } else { 0 }
        );
    }
}

fn run_one(label: &str, n: u32, ms: i64, relay: bool, hands: Option<(u32, u32)>, every_ms: i64) {
    let mut s = Sim::with(n, 9_000 + u64::from(n), |c| c.relay = relay);
    s.clock = Clock(60);
    match hands {
        Some(h) => s.per_frame = vec![Some(h); n as usize],
        None => s.every_ms = vec![every_ms; n as usize],
    }
    let warm = 1_000;
    let t0 = std::time::Instant::now();
    s.run(warm);
    for t in &mut s.tally {
        t.clear();
    }
    s.cpu.iter_mut().for_each(|c| *c = 0);
    s.run(warm + ms);
    let wall = t0.elapsed().as_secs_f64();
    report(label, &s, n as usize, ms as f64 / 1000.0, warm, wall);
}

/// `PE_SCALE_N` (comma list, default "4,8,16"), `PE_SCALE_MS` (measured span, default 2000).
fn ns() -> Vec<u32> {
    std::env::var("PE_SCALE_N")
        .unwrap_or_else(|_| "4,8,16".into())
        .split(',')
        .map(|x| x.trim().parse().expect("PE_SCALE_N"))
        .collect()
}

fn span() -> i64 {
    std::env::var("PE_SCALE_MS").ok().and_then(|x| x.parse().ok()).unwrap_or(2_000)
}

#[test]
#[ignore = "scale-eval measurement, run by hand"]
fn scale_eval_hands_relay_on() {
    for n in ns() {
        run_one("hands2-relay", n, span(), true, Some((2, 0)), 0);
    }
}

#[test]
#[ignore = "scale-eval measurement, run by hand"]
fn scale_eval_hands_relay_off() {
    for n in ns() {
        run_one("hands2-norelay", n, span(), false, Some((2, 0)), 0);
    }
}

#[test]
#[ignore = "scale-eval measurement, run by hand"]
fn scale_eval_light_relay_on() {
    // A light avatar: one entry every 100 ms (10 a second), relay on.
    for n in ns() {
        run_one("light10-relay", n, span(), true, None, 100);
    }
}

#[test]
#[ignore = "scale-eval measurement, run by hand"]
fn scale_eval_idle() {
    // Nobody acts: agreement's own traffic (proposals, votes, timeouts) with empty cuts.
    for n in ns() {
        run_one("idle", n, span(), true, None, 0);
    }
}

/// fable-reviewer's check: everyone streams hands for 1 s, then everyone goes idle. Measures the idle traffic of a
/// session whose members HAVE acted before (the idle test above never sends an entry at all).
#[test]
#[ignore = "scale-eval measurement, run by hand"]
fn scale_eval_idle_after_active() {
    for n in ns() {
        let mut s = Sim::with(n, 9_000 + u64::from(n), |c| c.relay = false);
        s.clock = Clock(60);
        s.per_frame = vec![Some((2, 0)); n as usize];
        let t0 = std::time::Instant::now();
        s.run(1_000);
        s.per_frame = vec![None; n as usize];
        s.every_ms = vec![0; n as usize];
        s.run(2_000); // settle: everything sent becomes final
        for t in &mut s.tally {
            t.clear();
        }
        s.cpu.iter_mut().for_each(|c| *c = 0);
        s.run(2_000 + span());
        let wall = t0.elapsed().as_secs_f64();
        report("idle-after-active", &s, n as usize, span() as f64 / 1000.0, 2_000, wall);
    }
}

/// fable-reviewer's check: the light load with forwarding off (the report has it only with forwarding on).
#[test]
#[ignore = "scale-eval measurement, run by hand"]
fn scale_eval_light_relay_off() {
    for n in ns() {
        run_one("light10-norelay", n, span(), false, None, 100);
    }
}

/// Scale fix 5.3 (@ticket:primordial-engine/scale-fix-5-3-m2-drop-silent-players-lateness-re): a vote carries a
/// lateness report on another member's chain only while that author is acting. Everyone streams hands for 1 s, then
/// goes idle; once the line has been final past their last entries for the silence bound, member 0's votes carry no
/// report. Member 1 acts again: member 0's votes carry its report again.
#[test]
fn a_silent_authors_lateness_report_leaves_the_votes_and_comes_back_when_it_acts() {
    let n = 4;
    let mut s = Sim::with(n, 5301, |_| {});
    s.per_frame = vec![Some((2, 0)); n as usize];
    s.run(1_000);
    assert_eq!(s.vote_reports[0], n as usize - 1, "while everyone acts, a vote reports on every other chain");
    s.per_frame = vec![None; n as usize];
    // The sim's own periodic entries too (`every_ms`), or nobody is idle.
    s.every_ms = vec![0; n as usize];
    s.run(4_000);
    assert_eq!(s.vote_reports[0], 0, "3 s after everyone went idle, member 0's votes still carry reports");
    s.per_frame[1] = Some((2, 0));
    s.run(5_000);
    assert_eq!(s.vote_reports[0], 1, "member 1 acts again: its report is back, and only its");
    s.assert_same_final_log();
}
