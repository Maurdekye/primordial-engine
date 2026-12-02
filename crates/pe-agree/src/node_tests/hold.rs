//! A vote hold and lateness (coordinator's short-merge ruling, item 5, 2026-11-29; divergence.md 9.7): members that
//! hold their votes (`hold_votes_from`, as a short merge's member not done by `A` will) stop finality once more than
//! n - q of them hold (one at n = 2; two at n = 3, where q = 2), and no entry made meanwhile may end void as `Late`
//! when they release. Late is "stamped below the previous final cut's frame", which a stalled line doesn't move; the
//! outage rules (the leader's cap, the voter's abstention) cover the backlog as for a blackout.
//!
//! The holds here, 10 s and 60 s, are stress bounds: a short merge's hold should last a fetch, not a compute (the
//! ruling's item 3), far below them.
//!
//! The backlog. pe-app paces hands while backlogged, down to a 30 Hz floor (F3 S1), so a hold's backlog grows by about
//! 66 entries a second per author here (hands on every second frame at 60 Hz, plus an edit every 10 frames). With real
//! hand payloads (72 B here) the deferred bytes (`defer_bytes`, 2 MiB per author, each entry counted as its payload
//! plus 200 B) bind before the pending cap: about 7,700 entries (@engine-architect's Low 1). In a blackout the overflow
//! past them comes back only after the cuts have passed its stamps and is void as `Late` (agreement.md 2, the known
//! prototype limit). A hold differs: links stay up and no cut moves, so the overflow is fetched again before the line
//! resumes. Measured below: an unpaced author held 90 s (about 11,300 entries, past the byte cap) loses nothing.
//!
//! The zero counts aren't vacuous (@engine-architect's Low 2): every run also checks that each entry stamped during
//! the hold, on frames every member still keeps, is in member 0's final log, and that there are thousands of them.

use super::*;

/// A run: n members at 60 Hz, two hands a frame and an edit every 10 frames each, 72 B payloads, member 0 paced as
/// pe-app is (`floored`) unless `unpaced`. After 3 s the last `holders` members hold their votes from just past their
/// final frame for `hold_ms`, then release.
struct Hold {
    n: u32,
    holders: usize,
    hold_ms: i64,
    seed: u64,
    unpaced: bool,
}

/// (Late voids at member 0 of entries stamped during the hold, as (hands, edits); ms from the release until member
/// 0's final frame passes the release frame; final frames member 0 gained during the hold). Asserts that every entry
/// stamped during the hold on a still-kept frame is in member 0's final log, and that there are many.
fn hold_run(h: &Hold) -> ((usize, usize), i64, u64) {
    let n = h.n as usize;
    let mut s = Sim::with(h.n, h.seed, |_| {});
    s.per_frame = vec![Some((2, 0)); n];
    s.edit_every = vec![10; n];
    s.payload_bytes = 72;
    // `unpaced` is moot since v0.1.3 P2-2: every member signs every frame's hands whatever its backlog.
    let _ = h.unpaced;
    s.run(3_000);
    let who: Vec<usize> = (n - h.holders..n).collect();
    let from = s.clock.frame_at(HostTime(s.now)).unwrap();
    let held: Vec<Frame> = who.iter().map(|&i| Frame(s.final_frame(i).0 + 1)).collect();
    let before = s.final_frame(0).0;
    for (&i, &f) in who.iter().zip(&held) {
        s.nodes[i].hold_votes_from(f);
    }
    s.run(3_000 + h.hold_ms);
    let during = s.final_frame(0).0.saturating_sub(before);
    let until = s.clock.frame_at(HostTime(s.now)).unwrap();
    let released = s.now / MS;
    for (&i, &f) in who.iter().zip(&held) {
        s.nodes[i].release_votes_from(f);
    }
    while s.final_frame(0) <= until && s.now / MS < released + 60_000 {
        s.run(s.now / MS + 20);
    }
    let resumed = s.now / MS - released;
    s.run(s.now / MS + 15_000);
    // Only frames every member still keeps: a long hold plus the settle passes `keep_s` (70 s), and members trim at
    // slightly different final frames.
    let all: Vec<usize> = (0..n).collect();
    let kept = all.iter().map(|&i| pe_seams::EntrySource::kept_from(&s.nodes[i])).max().unwrap();
    assert!(s.assert_same_final_log_among(&all, kept.max(from)) > 0);
    let checked_from = kept.max(from);
    let mut checked = 0;
    for a in 0..n {
        for (e, f) in s.submitted[a].iter().zip(&s.submitted_at[a]) {
            if *f >= checked_from && *f < until {
                let fin = s.nodes[0].entries_at(*f).expect("a kept frame");
                assert!(fin.iter().any(|x| x.id() == *e), "author {a}'s entry at {f:?} isn't final at member 0");
                checked += 1;
            }
        }
    }
    let span_s = (until.0.saturating_sub(checked_from.0)) as usize / 60;
    assert!(
        checked >= span_s * 50,
        "only {checked} entries over {span_s} s checked (member 0 alone makes about 66 a second): the window misses them"
    );
    (outage_voids(&s, 0, from, until), resumed, during)
}

#[test]
fn a_vote_hold_of_10_or_60_s_voids_nothing_as_late() {
    // (n, holders, whether that stops finality): n - q + 1 holders stop it; at n = 3 one holder doesn't (q = 2).
    for (n, holders, stops, seed) in [(2u32, 1usize, true, 7101u64), (3, 2, true, 7102), (3, 1, false, 7103)] {
        assert_eq!(n as usize - pe_seams::agree::quorum(n as usize) < holders, stops);
        for hold_ms in [10_000i64, 60_000] {
            let (late, resumed, during) = hold_run(&Hold { n, holders, hold_ms, seed, unpaced: false });
            eprintln!(
                "n = {n}, {holders} holding {} s: Late voids (hands, edits) {late:?}; final frame past the release \
                 frame {resumed} ms after it; final frames gained during the hold {during}",
                hold_ms / 1000
            );
            if stops {
                assert!(during <= 60, "n = {n}: the line kept finalizing under the hold ({during} frames)");
            } else {
                assert!(during as i64 >= hold_ms * 60 / 1000 / 2, "n = {n}: one holder stalled the line ({during})");
            }
            assert_eq!(late, (0, 0), "n = {n}, {holders} holding {hold_ms} ms: entries made during it went late");
            assert!(resumed < 60_000, "n = {n}: finality never passed the release frame");
        }
    }
}

#[test]
fn a_hold_past_an_unpaced_authors_byte_cap_delays_its_overflow_and_voids_none() {
    // Member 0 doesn't pace: 126 entries a second of 72 B, held 90 s at n = 2, about 11,300 entries against the byte
    // cap's 7,700. Unlike a blackout's, the overflow is fetched again while no cut moves, so nothing is void.
    // Measured [V, release]: 0 Late, the final frame past the release frame 4.2 s after it.
    let (late, resumed, during) = hold_run(&Hold { n: 2, holders: 1, hold_ms: 90_000, seed: 7104, unpaced: true });
    eprintln!(
        "unpaced, 90 s: Late voids (hands, edits) {late:?}; final frame past the release frame {resumed} ms after it; \
         final frames gained during the hold {during}"
    );
    assert!(during <= 60);
    assert_eq!(late, (0, 0));
    assert!(resumed < 30_000);
}
