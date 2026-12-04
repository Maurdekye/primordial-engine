//! v0.1.4: the honest rows' margin on the backlog cap's hold bucket (agreement.md 3). The coordinator's call:
//! the bucket's size is 3 s unless 2 s costs the honest rows nothing measurable, and every honest row
//! prints how often a bucket emptied. Each row runs at both sizes and prints, over all members: the empties, the lowest
//! level any bucket reached, the longest stand-still of the lowest final frame, and the late finals (entries made final
//! below an earlier final frame, [`Sim::passed`]).

use super::*;

/// What one honest row did at one bucket size.
#[derive(Debug)]
struct Margin {
    empties: u64,
    low_s: Option<f64>,
    longest_still_ms: i64,
    late_finals: usize,
    final_frame: u64,
}

/// Runs `s` to `end_ms` in 100 ms steps, `step` before each, and measures it.
fn measure(s: &mut Sim, end_ms: i64, mut step: impl FnMut(&mut Sim, i64)) -> Margin {
    let n = s.nodes.len();
    let (mut last, mut since, mut longest) = (0u64, 1_000i64, 0i64);
    for t in (100..=end_ms).step_by(100) {
        step(s, t);
        s.run(t);
        let low = (0..n).map(|i| s.final_frame(i).0).min().unwrap_or(0);
        if low > last {
            (last, since) = (low, t.max(1_000));
        } else if t > since {
            longest = longest.max(t - since);
        }
    }
    finish(s, longest)
}

fn finish(s: &Sim, longest_still_ms: i64) -> Margin {
    let n = s.nodes.len();
    Margin {
        empties: s.nodes.iter().map(|nd| nd.stats().cap_empties).sum(),
        low_s: s.nodes.iter().filter_map(|nd| nd.hold_low_for_test()).reduce(f64::min),
        longest_still_ms,
        late_finals: (0..n).map(|i| s.passed(i).len()).sum(),
        final_frame: (0..n).map(|i| s.final_frame(i).0).min().unwrap_or(0),
    }
}

/// Every honest row at both sizes. Returns the empties at the default size (3 s), whether it emptied at 2 s, and the
/// lowest level a bucket reached at 3 s.
fn row(what: &str, run: impl Fn(f64) -> Margin) -> (u64, bool, Option<f64>) {
    let at3 = run(3.0);
    let at2 = run(2.0);
    let differs = at2.longest_still_ms != at3.longest_still_ms
        || at2.late_finals != at3.late_finals
        || at2.final_frame != at3.final_frame;
    println!("MARGIN {what}: 3 s {at3:?}");
    println!("MARGIN {what}: 2 s {at2:?}{}", if differs { "  <- DIFFERS" } else { "" });
    (at3.empties, at2.empties > 0, at3.low_s)
}

fn sized(size: f64) -> impl Fn(&mut NodeConfig) {
    move |c: &mut NodeConfig| c.cap_hold_s = size
}

/// The honest rows of the coordinator's list, at node level: blackouts of everyone (10 seeds each), 10 % loss at
/// n = 2, 3 and 4, slow links to some members, one member 60 s dark, repeated dark, and the slow-link rows. No bucket
/// empties at the default size.
#[test]
#[ignore = "about 140 honest runs at two sizes: release (--include-ignored)"]
fn no_honest_row_empties_a_hold_bucket() {
    let mut empties = 0u64;
    let mut at2 = Vec::new();
    let mut lowest: Option<(f64, String)> = None;
    let mut note = |what: String, r: (u64, bool, Option<f64>)| {
        empties += r.0;
        if let Some(low) = r.2
            && lowest.as_ref().is_none_or(|(l, _)| low < *l)
        {
            lowest = Some((low, what.clone()));
        }
        if r.1 {
            at2.push(what);
        }
    };
    for (n, dark) in [(2u32, 10_000i64), (3, 10_000), (4, 10_000), (2, 60_000), (4, 60_000)] {
        for seed in 1u64..=10 {
            let what = format!("blackout of everyone n {n} dark {} s seed {seed}", dark / 1000);
            note(
                what.clone(),
                row(&what, |size| {
                    let mut s = Sim::with(n, seed, sized(size));
                    s.clock = Clock(120);
                    s.per_frame = vec![Some((2, 0)); n as usize];
                    s.edit_every = vec![10; n as usize];
                    measure(&mut s, 3_000 + dark + 20_000, |s, t| {
                        if t == 3_100 {
                            s.blackout_until = s.now + dark * MS;
                        }
                    })
                }),
            );
        }
    }
    for n in [2u32, 3, 4] {
        for seed in [2401u64, 2402, 2403] {
            let what = format!("10 % loss, 5 % duplicates, 200 ms reorder n {n} seed {seed}");
            note(
                what.clone(),
                row(&what, |size| {
                    let mut s = Sim::with(n, seed, sized(size));
                    s.clock = Clock(60);
                    s.per_frame = vec![Some((2, 0)); n as usize];
                    s.edit_every = vec![30; n as usize];
                    s.impair = Impair { loss_pm: 100, dup_pm: 50, reorder_ms: 200, spike: None };
                    measure(&mut s, 30_000, |_, _| {})
                }),
            );
        }
    }
    for seed in [1u64, 2, 3] {
        let what = format!("slow links to some members (900 +/- 100 ms) n 4 seed {seed}");
        note(
            what.clone(),
            row(&what, |size| {
                let mut s = Sim::with(4, seed, sized(size));
                s.slow_links = vec![(2, 0, 900, 100), (2, 1, 900, 100)];
                measure(&mut s, 30_000, |_, _| {})
            }),
        );
    }
    for seed in [504u64, 1] {
        let what = format!("one member 60 s dark n 3 seed {seed}");
        note(
            what.clone(),
            row(&what, |size| {
                let mut s = Sim::with(3, seed, sized(size));
                s.clock = Clock(120);
                s.per_frame = vec![Some((2, 0)); 3];
                s.partition = Some((1, 3_000, 63_000));
                measure(&mut s, 80_000, |_, _| {})
            }),
        );
    }
    for (n, loss) in [(3u32, None), (3, Some(100i64)), (4, Some(100))] {
        let what = format!("repeated 10 s dark n {n} loss {loss:?}");
        note(
            what.clone(),
            row(&what, |size| {
                let mut s = Sim::with(n, 7, sized(size));
                s.clock = Clock(120);
                s.per_frame = vec![Some((2, 0)); n as usize];
                s.edit_every = vec![10; n as usize];
                let k = n as usize - 1;
                s.loss = loss.map(|l| (k, l));
                measure(&mut s, 40_000, |s, t| match t {
                    3_000 => s.partition = Some((k, 3_000, 13_000)),
                    16_000 => s.partition = Some((k, 16_000, 26_000)),
                    _ => {}
                })
            }),
        );
    }
    // The user's named worst case: many players of varying connection quality, all pushing stamps up to several
    // seconds behind, 4-8 players at 0.2-3 s (@fable-reviewer). A link's delay is the mean of its two members' draws.
    let mixed = |n: u32| -> Vec<(i64, i64)> {
        let tiers = [(150i64, 250i64), (500, 700), (1_200, 1_800), (2_500, 3_500)];
        (0..n as usize).map(|i| tiers[i * tiers.len() / n as usize]).collect()
    };
    for n in [4u32, 8] {
        for seed in [1u64, 2, 3] {
            let what = format!("mixed 0.2-3 s links n {n} seed {seed}");
            note(
                what.clone(),
                row(&what, |size| {
                    let mut s = Sim::with(n, seed, sized(size));
                    s.delay = mixed(n);
                    measure(&mut s, 60_000, |_, _| {})
                }),
            );
        }
    }
    for (extra, jitter) in [(1_200i64, 0i64), (300, 100), (600, 300)] {
        for seed in [103u64, 1] {
            let what = format!("slow link {extra} +/- {jitter} ms n 2 seed {seed}");
            note(
                what.clone(),
                row(&what, |size| {
                    let (s, worst) = super::slow_link_run_with(extra, jitter, seed, sized(size));
                    finish(&s, worst)
                }),
            );
        }
    }
    println!(
        "MARGIN total empties at 3 s: {empties}; lowest level at 3 s {lowest:?}; rows that empty at 2 s: {}: {at2:?}",
        at2.len()
    );
    assert_eq!(empties, 0, "an honest row emptied a hold bucket at the default size");
}

/// Member 3 crashes at 3 s, and member 0 is told (as by member 3's own vote heads) that member 3's chain runs far
/// beyond what it holds, so the chain is claimed ahead and waited for. Member 0 then hitches from 3.1 s to 8.1 s; on
/// its first tick back the others have moved the parent on, so the chain is held at the parent. Returns member 0's
/// bucket empties and its lowest level.
fn hitch_run(f: impl Fn(&mut NodeConfig)) -> (u64, Option<f64>) {
    let mut s = Sim::with(4, 91, f);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 4];
    s.run(3_000);
    s.cut_off = Some(3);
    let k3 = s.keys.key(3);
    let e3 = (0..s.final_frame(0).0)
        .rev()
        .find_map(|f| s.nodes[0].entries_at(Frame(f)).and_then(|v| v.iter().find(|e| e.entry.author == k3).cloned()))
        .expect("member 3 has a final entry");
    let key = pe_log::ChainKey::of(&e3);
    s.nodes[0].claim_for_test(k3, key, e3.entry.seq + 100_000);
    s.run(3_100);
    s.hitch = Some((0, 3_100, 8_100));
    s.run(12_000);
    let out = (s.nodes[0].stats().cap_empties, s.nodes[0].hold_low_for_test());
    println!("HITCH: member 0's empties {}, lowest level {:?} s", out.0, out.1);
    out
}

/// @fable-reviewer: time this member wasn't looking (a hitch, a debugger, a laptop resuming) isn't time an author held
/// it. A tick drains a bucket by at most 250 ms, so a 5 s hitch charges no author with it. A guard: in the node sim the
/// chain's wait itself ends across the gap (member 0's cap held it before the hitch and not on its first tick back
/// [V, a trace]), so the hitch empties nothing with or without the clamp; the clamp covers a hold that outlasts one.
#[test]
fn a_5_s_hitch_empties_no_hold_bucket() {
    let (empties, _) = hitch_run(|_| {});
    assert_eq!(empties, 0, "a hitch emptied a hold bucket");
}

/// A bucket of 0 s: no author's claims hold the cap at all, above the parent too, and nothing is counted.
#[test]
fn a_hold_bucket_of_0_s_holds_nothing_and_counts_nothing() {
    let (empties, low) = hitch_run(|c| c.cap_hold_s = 0.0);
    assert_eq!((empties, low), (0, None));
}
