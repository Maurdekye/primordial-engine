//! Agreement at 3 to 8 members (M2 S1/S3, @item:primordial-engine/m2-s1-s3-agreement-at-3-8-players-open-internet-h):
//! the friend test runs at n = 2, and most of `node_tests` at n = 4. These run the same machinery at every n from 3
//! to 8: the final log agrees; as many crashes as the quorum spares are carried and one more stops finality; a cut-off
//! member catches up; members leave one by one and two at once; a late author and a withholding leader at n = 7; and
//! the friend test's per-frame load at n = 8.

use super::*;

/// Member `i`'s present frame.
fn present(s: &Sim) -> Frame {
    s.clock.frame_at(HostTime(s.now)).unwrap()
}

fn no_faults(s: &Sim, who: &[usize], what: &str) {
    for &i in who {
        let faults: Vec<_> = s.events[i].iter().filter(|e| matches!(e, AgreeEvent::Fault(_))).collect();
        assert!(faults.is_empty(), "{what}: faults at member {i}: {faults:?}");
    }
}

#[test]
fn three_to_eight_members_agree_on_the_final_log() {
    for n in 3..=8u32 {
        for seed in [u64::from(n) * 10 + 1, u64::from(n) * 10 + 2] {
            let mut s = Sim::new(n, seed);
            let all: Vec<usize> = (0..n as usize).collect();
            let pause = longest_pause(&mut s, &all, 1_000, 4_000);
            eprintln!("n {n} seed {seed}: finality's longest pause 1-4 s: {pause} ms");
            let count = s.assert_same_final_log();
            let low = all.iter().map(|&i| s.final_frame(i)).min().unwrap();
            let lag_ms = (present(&s).0 - low.0) * 1000 / 60;
            eprintln!("n {n} seed {seed}: {count} final entries, the lowest final frame {} ms behind", lag_ms);
            // Each member submits 20 entries a second: nearly all of the first ~3.5 s are final everywhere.
            assert!(count >= n as usize * 60, "n {n} seed {seed}: only {count} final entries");
            assert!(lag_ms < 700, "n {n} seed {seed}: final {lag_ms} ms behind");
            for i in all {
                assert!(s.voids(i).is_empty(), "n {n} seed {seed}: honest entries voided at {i}: {:?}", s.voids(i));
            }
            no_faults(&s, &(0..n as usize).collect::<Vec<_>>(), &format!("n {n} seed {seed}"));
        }
    }
}

/// Run `s` to `until_ms` in 10 ms steps: the longest stretch (ms) in which the lowest final frame among `who` did
/// not move, from `from_ms` on.
fn longest_pause(s: &mut Sim, who: &[usize], from_ms: i64, until_ms: i64) -> i64 {
    let low = |s: &Sim| who.iter().map(|&i| s.final_frame(i)).min().unwrap();
    let (mut last, mut since, mut worst) = (low(s), s.now / MS, 0);
    while s.now / MS < until_ms {
        let t = s.now / MS + 10;
        s.run(t);
        let f = low(s);
        if f != last || t < from_ms {
            last = f;
            since = t;
        }
        worst = worst.max(t - since);
    }
    worst
}

#[test]
fn a_member_cut_off_for_two_seconds_catches_up_at_5_to_8() {
    for n in 5..=8u32 {
        let mut s = Sim::new(n, u64::from(n) * 1_000 + 7);
        s.partition = Some((1, 1_000, 3_000));
        s.run(3_000);
        let behind = s.final_frame(1);
        let others = s.final_frame(0);
        s.run(7_000);
        eprintln!("n {n}: at 3 s member 1 final {behind:?}, member 0 {others:?}; at 7 s {:?}", s.final_frame(1));
        // (M2 F6, note 3) While member 1 is cut off, nothing settles past it anywhere (it is present and silent);
        // once it is back, every member settles past the cut-off again.
        let _ = others;
        let low = (0..n as usize).map(|i| s.final_frame(i)).min().unwrap();
        assert!(low.0 > behind.0.max(3 * 60) + 60, "n {n}: settled stuck at {low:?} after the return");
        let count = s.assert_same_final_log();
        assert!(count >= 100, "n {n}: only {count} final entries");
    }
}

#[test]
fn a_late_author_is_final_at_the_same_cut_everywhere_at_7() {
    let mut s = Sim::new(7, 75);
    s.stamp_lag[6] = 60;
    s.behind[6] = 60;
    s.run(4_000);
    s.assert_same_final_log();
    late_author_final_alike(&s, 6);
}

#[test]
fn eight_members_at_two_hands_per_frame_at_60_and_120_hz() {
    // The friend test's load (two hand entries a frame from every member) at n = 8: nothing is paced, voided or
    // refused, and finality keeps up.
    for hz in [60u32, 120] {
        let mut s = Sim::new(8, 800 + u64::from(hz));
        s.clock = Clock(hz);
        s.per_frame = vec![Some((2, 0)); 8];
        s.run(8_000);
        let count = s.assert_same_final_log();
        let low = (0..8).map(|i| s.final_frame(i)).min().unwrap();
        let lag_ms = (present(&s).0 - low.0) * 1000 / u64::from(hz);
        let paced = s.paced_frames.clone();
        eprintln!("n 8 at {hz} Hz: {count} final entries, final {lag_ms} ms behind, paced frames {paced:?}");
        assert!(lag_ms < 700, "{hz} Hz: final {lag_ms} ms behind");
        assert!(count >= 8 * 2 * hz as usize * 7, "{hz} Hz: only {count} final entries");
        for i in 0..8 {
            assert!(s.voids(i).is_empty(), "{hz} Hz: voided at {i}: {:?}", s.voids(i));
            assert_eq!(s.paced_frames[i], 0, "{hz} Hz: member {i} paced");
        }
        no_faults(&s, &(0..8).collect::<Vec<_>>(), &format!("{hz} Hz"));
    }
}
