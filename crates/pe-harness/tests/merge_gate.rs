//! The merge cost gate (M2 S7 slice 1; src/gate.rs). The smoke tests run a tiny pit in every tier-1 run, so the
//! harness keeps compiling and computing; the trial measures, and runs alone, in release, at normal priority, by the
//! coordinator's clean-run procedure for figures.

use pe_harness::gate::{self, Gate, Pace};
use std::time::Duration;

#[test]
fn a_tiny_gate_run_re_steps_the_span_chases_a_and_compares_every_ball() {
    let g = Gate {
        seed: 5,
        balls: 12,
        base: 30,
        span: 60,
        every: 100 * 1_000_000,
        live: 12,
        pace: Pace::RealTime,
        chase_frames: 600,
    };
    let r = gate::run(&g).expect("a gate run");
    println!("{}", r.line());
    // The package re-steps from the newest keyframe at or below Cb, so at least the span.
    assert!(r.replay_frames >= g.span, "{r:?}");
    assert!(r.converged.is_some(), "a paced A at 12 balls is caught: {r:?}");
    assert_eq!(r.objects, 12);
    assert!(r.a_entries > 0 && r.b_entries > 0, "both members act in the span: {r:?}");
    assert!(r.a_alone.n as u64 == g.live && r.a_during.n as u64 >= g.live, "{r:?}");
    // B's own state lacks A's span, and A's lacks B's: with both acting, the merge changes something on each side.
    assert!(r.corrections.by_hash > 0 && r.overwrites.by_hash > 0, "{r:?}");
    assert!(r.overwrites.visible > 0 && r.overwrites.max_m > gate::VISIBLE_M, "{r:?}");
    // No replica call steps more than one second: a call holds every keyframe it takes until it returns, and one call
    // over a whole span is what took the 500-ball trial to about 20 GB. Here the set-up alone is 90 frames. The limit
    // is fixed rather than read from `gate::STEP_BUDGET`, so raising the budget fails here.
    let one_second = u64::from(pe_harness::ballpit::HZ);
    assert!(
        r.max_call_frames > 0 && r.max_call_frames <= one_second,
        "{} frames in one call: {r:?}",
        r.max_call_frames
    );
}

#[test]
fn a_chase_against_a_loop_that_always_leads_never_converges() {
    // The chase's own control: an A that steps one frame after each of the merge's chase rounds always leads, so the
    // merged state never reaches it, and the run says so at its bound instead of hanging. No clock decides it. A's
    // 90 frames alone are more than one call of the gate's step budget, so the first round takes several calls.
    let g = Gate {
        seed: 5,
        balls: 12,
        base: 30,
        span: 60,
        every: 100 * 1_000_000,
        live: 90,
        pace: Pace::Lead,
        chase_frames: 240,
    };
    let r = gate::run(&g).expect("a gate run");
    println!("{}", r.line());
    assert!(r.converged.is_none(), "{r:?}");
    // The first round catches the merge up to A's `live` frames alone; each later one to the frame A stepped after
    // the round before, until A's bound, `chase_frames` steps in.
    assert_eq!(r.chase_frames, g.live + g.chase_frames - 1, "{r:?}");
    assert_eq!(r.a_alone.n as u64, g.live, "{r:?}");
    // Every round reached A's frame before A stepped, the first one too, in more than one call.
    assert_eq!(r.lead_short_rounds, 0, "{r:?}");
    assert_eq!(r.a_during.n as u64, g.chase_frames, "{r:?}");
}

#[test]
fn a_tiny_lagging_voter_measures_two_simulations() {
    let v = gate::lagging_voter(5, 12, 30, 30).expect("a lagging-voter run");
    println!("{}", v.line());
    assert_eq!(v.frames, 30);
    // No timing comparison here: at 12 balls and 30 frames a loaded or hosted machine's noise decides it (tier 2 went
    // red with one 46.6 ms, two 44.7 ms). The ignored trial below measures k.
    assert!(v.one > Duration::ZERO && v.two > Duration::ZERO, "both runs are timed: {v:?}");
}

/// The gate's figures. It runs only with `PE_MERGE_GATE_TRIAL=1`, so `--include-ignored` skips it: it is a timing trial
/// of several minutes, and before the gate's step budget (`gate::STEP_BUDGET`) it held about 20 GB of private memory
/// and starved the PC [V, 2026-12-04]. With the budget a 500-ball, 120 s run peaks near 0.5 GB. `PE_GATE_BALLS` (default "200,500"), `PE_GATE_SPANS` (seconds,
/// default "3,10,60,120") and `PE_GATE_SEED` (default 7) set the runs; `PE_GATE_VOTER_SECS` (default 20) sets the
/// lagging-voter run.
#[test]
#[ignore = "a timing trial: run alone, release, normal priority, by the clean-run procedure, with PE_MERGE_GATE_TRIAL=1"]
fn merge_cost_gate() {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    if var("PE_MERGE_GATE_TRIAL").as_deref() != Some("1") {
        println!(
            "merge_cost_gate: skipped (set PE_MERGE_GATE_TRIAL=1 to run the timing trial, alone, by the clean-run procedure)"
        );
        return;
    }
    let list = |k: &str, d: &str| -> Vec<u64> {
        var(k).unwrap_or_else(|| d.into()).split(',').filter_map(|x| x.trim().parse().ok()).collect()
    };
    let seed = var("PE_GATE_SEED").and_then(|v| v.trim().parse().ok()).unwrap_or(7);
    let voter_s = var("PE_GATE_VOTER_SECS").and_then(|v| v.trim().parse().ok()).unwrap_or(20);
    for balls in list("PE_GATE_BALLS", "200,500") {
        let balls = balls as usize;
        let v = gate::lagging_voter(seed, balls, 120, voter_s * 60).expect("a lagging-voter run");
        println!("{}", v.line());
        for span in list("PE_GATE_SPANS", "3,10,60,120") {
            let r = gate::run(&Gate::new(seed, balls, span)).expect("a gate run");
            println!("{}", r.line());
        }
    }
}
