//! v0.1.3, the on-time ticks after a 5-minute return ((i-2)): a final cut is judged once, read out of the log at most
//! `APPLY_PER_TICK` entries a tick, and published at once when the read-out completes. A member reading out a few
//! entries a tick finalizes the same log as one reading every cut out at once, whatever arrives in between.

use super::*;

/// What the run saw of member 0, the member reading out `per_tick` entries a tick.
struct Sliced {
    s: Sim,
    /// Checks (every 1 ms) where member 0 had a final cut judged and not yet published.
    applying_checks: u64,
    /// Of those, checks after member 0's epoch switch, and checks after the fork reached it.
    applying_after_switch: u64,
    applying_after_fork: u64,
    /// Whether member 0 was reading a cut out at the last check before its epoch switched: the cut that switched it
    /// was then read out over more than one tick.
    switched_while_applying: bool,
}

/// Member 2 of 3 is dark from 1 s to 5 s while everyone plays on, so its backlog becomes final in a big cut when it
/// returns. Member 0 reads final cuts out `per_tick` entries a tick; members 1 and 2 at the default. With
/// `leave_at_return`, member 2 signs a Leave as it comes back (a cut read out over ticks switches the epoch). With
/// `fork`, a fork of one of member 2's dark entries reaches every member while member 0 reads out the cut with it.
fn sliced(seed: u64, per_tick: usize, leave_at_return: bool, fork: bool) -> Sliced {
    let mut s = Sim::with(3, seed, |_| {});
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    s.nodes[0].set_apply_per_tick(per_tick);
    s.partition = Some((2, 1_000, 5_000));
    s.run(1_500);
    // Member 2's next entry, made while it is dark, is the one forked below.
    let mut twin = s.builders[2].clone();
    let forked_seq = s.submitted[2].len();
    let mut st = Sliced {
        s,
        applying_checks: 0,
        applying_after_switch: 0,
        applying_after_fork: 0,
        switched_while_applying: false,
    };
    let mut was_applying = false;
    let (mut left, mut forked) = (false, false);
    while st.s.now < 12_000 * MS {
        if leave_at_return && !left && st.s.now >= 5_000 * MS {
            super::leave(&mut st.s, 2);
            left = true;
        }
        if fork && !forked && st.s.now >= 5_000 * MS && st.s.nodes[0].applying() {
            let original = st.s.submitted[2][forked_seq];
            let stamp = Clock(60).frame_at(HostTime(st.s.now)).unwrap();
            let unsigned = twin.next_unsigned(Class::Input, stamp, Bytes::from(vec![9u8; 8]));
            let fork = twin.sign(unsigned);
            assert_ne!(fork.id(), original, "a fork, not the same entry");
            let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![fork])));
            let key = st.s.keys.key(2);
            for i in 0..3 {
                // Member 2's own node already holds its original; the fork reaches it as from a twin.
                let _ = st.s.nodes[i].receive(key, Lane::Action, &bytes, HostTime(st.s.now));
            }
            forked = true;
        }
        if st.s.now >= 9_000 * MS {
            // Everyone stops making entries, so every member's final frame comes to rest.
            st.s.per_frame = vec![None; 3];
            st.s.every_ms = vec![0; 3];
        }
        let epoch_before = st.s.nodes[0].epoch();
        let next = st.s.now / MS + 1;
        st.s.run(next);
        if epoch_before == 0 && st.s.nodes[0].epoch() == 1 {
            st.switched_while_applying = was_applying;
        }
        was_applying = st.s.nodes[0].applying();
        assert!(
            st.s.nodes[0].max_applied_per_tick() <= per_tick,
            "member 0 read out {} entries in one tick, over its {per_tick}",
            st.s.nodes[0].max_applied_per_tick()
        );
        if st.s.nodes[0].applying() {
            st.applying_checks += 1;
            if st.s.nodes[0].epoch() == 1 {
                st.applying_after_switch += 1;
            }
            if forked {
                st.applying_after_fork += 1;
            }
        }
    }
    assert!(!fork || forked, "the fork was never sent: member 0 never read a cut out after the return");
    st
}

/// After the run: every member's final log is the same (member 0's read out over ticks, the others' at once), member 0
/// read out over more than one tick, and the members still in (`live`) are final close to the present.
fn same_log(st: &Sliced, live: usize, what: &str) -> usize {
    let s = &st.s;
    assert!(st.applying_checks > 0, "{what}: member 0 never read a cut out over more than one tick");
    let n = s.assert_same_final_log();
    assert!(n > 500, "{what}: only {n} final entries compared");
    for i in 0..live {
        let fin = s.final_frame(i);
        assert!(fin.0 >= 60 * 8, "{what}: member {i}'s final frame {fin:?} is behind");
    }
    n
}

#[test]
fn a_final_cut_read_out_over_ticks_finalizes_as_one_read_out_at_once() {
    for seed in [2101u64, 2102] {
        let st = sliced(seed, 7, false, false);
        let n = same_log(&st, 3, &format!("seed {seed}"));
        eprintln!(
            "seed {seed}: member 0 read out over {} checks, at most {} entries a tick; {n} final entries the same",
            st.applying_checks,
            st.s.nodes[0].max_applied_per_tick()
        );
        for i in 0..3 {
            assert_eq!(st.s.voids(i), Vec::new(), "seed {seed}: member {i} voided entries");
        }
    }
}

/// Condition 1 on (i-2): the queued final cuts that can be judged are published in one call, as when every cut was
/// published in the call that judged it, though one of them is read out over ticks (@fable-reviewer's main unit).
/// pe-replica finalizes the newest final cut: handed the first of two cuts that went final together alone, it re-based
/// on it, and the second started a held-over re-run of the whole backlog (pe-app's join row, jobs/i2r-trace2.log).
#[test]
fn the_judgeable_queued_cuts_are_published_together_though_one_is_read_out_over_ticks() {
    for seed in [2101u64, 2102, 2103] {
        let st = sliced(seed, 7, false, false);
        same_log(&st, 3, &format!("seed {seed}"));
        let (apart, batches, deferred, dropped) = st.s.nodes[0].batch_counts();
        eprintln!(
            "seed {seed}: member 0: published apart {apart}, batches read out over ticks {batches}, left for the next \
             batch {deferred}, dropped {dropped}"
        );
        assert_eq!(apart, 0, "seed {seed}: member 0 published a cut while a cut of its batch it could judge waited");
        assert!(batches > 0, "seed {seed}: no batch of two cuts or more was read out over ticks");
    }
}

/// @fable-reviewer's Low 1 on (a): a batch takes the cuts queued when its read-out began, as one call before reading
/// out saw them, and the cuts that go final meanwhile wait for the next batch. So under a stream of final cuts finality
/// lags by a batch, and never stops: member 0, reading 1 entry a tick while a returner's backlog goes final, finalizes
/// the same log as the others, and close to the present at the end.
#[test]
fn cuts_final_during_a_batch_s_read_out_are_published_in_the_next_batch() {
    for seed in [2101u64, 2102, 2103] {
        let st = sliced(seed, 1, false, false);
        same_log(&st, 3, &format!("seed {seed}"));
        let (apart, _, deferred, _) = st.s.nodes[0].batch_counts();
        eprintln!("seed {seed}: member 0: {deferred} cuts left for the next batch, published apart {apart}");
        assert!(deferred > 0, "seed {seed}: no cut went final during a batch's read-out");
        assert_eq!(apart, 0, "seed {seed}");
    }
}

#[test]
fn a_fork_arriving_while_a_cut_is_read_out_changes_nothing_final() {
    for seed in [2103u64, 2104] {
        let st = sliced(seed, 7, false, true);
        let n = same_log(&st, 3, &format!("seed {seed}"));
        eprintln!(
            "seed {seed}: member 0 read out over {} checks, {} after the fork; {n} final entries the same",
            st.applying_checks, st.applying_after_fork
        );
        assert!(st.applying_after_fork > 0, "seed {seed}: member 0 wasn't reading a cut out when the fork arrived");
    }
}

#[test]
fn a_cut_read_out_over_ticks_switches_the_epoch_as_one_read_out_at_once() {
    for seed in [2105u64, 2106] {
        let st = sliced(seed, 7, true, false);
        for i in 0..2 {
            assert_eq!(st.s.nodes[i].epoch(), 1, "seed {seed}: member {i} didn't switch after member 2's Leave");
        }
        let n = same_log(&st, 2, &format!("seed {seed}"));
        eprintln!(
            "seed {seed}: member 0 read out over {} checks ({} after the switch); {n} final entries the same",
            st.applying_checks, st.applying_after_switch
        );
        assert!(st.switched_while_applying, "seed {seed}: the cut that switched member 0's epoch was read out at once");
        eprintln!(
            "seed {seed}: member 0 batch counts (apart, over ticks, left for the next, dropped behind the switch) {:?}",
            st.s.nodes[0].batch_counts()
        );
    }
}

/// The publish's changed-frame test ((i-2)): an entry served pending, then void as back-stamped by its cut, isn't
/// final, so its frame's view drops it at the publish. Member 2 is idle; two entries of its chain are made by hand,
/// the second stamped below the first, and reach every member.
#[test]
fn a_served_entry_its_cut_voids_as_back_stamped_leaves_the_frames_view() {
    for seed in [2111u64, 2112] {
        let mut s = Sim::new(3, seed);
        s.per_frame[2] = None;
        s.every_ms[2] = 0;
        s.run(1_000);
        let p = s.clock.frame_at(HostTime(s.now)).unwrap();
        let first = s.builders[2].next(Class::Input, p, Bytes::from_static(b"first"));
        let back = s.builders[2].next(Class::Input, Frame(p.0 - 10), Bytes::from_static(b"back"));
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![first, back.clone()])));
        let from = s.keys.key(2);
        for i in 0..3 {
            let _ = s.nodes[i].receive(from, Lane::Action, &bytes, HostTime(s.now));
        }
        let (f, id) = (back.entry.stamp, back.id());
        let served = |s: &Sim, i: usize| s.nodes[i].entries_at(f).is_some_and(|v| v.iter().any(|e| e.id() == id));
        assert!(served(&s, 0) && served(&s, 1), "seed {seed}: the back-stamped entry isn't served pending");
        while (0..2).any(|i| s.nodes[i].void_reason(&id).is_none()) {
            assert!(s.now < 4_000 * MS, "seed {seed}: the back-stamped entry never became void");
            let next = s.now / MS + 1;
            s.run(next);
        }
        for i in 0..2 {
            assert_eq!(s.nodes[i].void_reason(&id), Some(VoidReason::BackStamped), "seed {seed}: member {i}");
            assert!(!served(&s, i), "seed {seed}: member {i} still serves the back-stamped entry at {f:?}");
        }
    }
}
