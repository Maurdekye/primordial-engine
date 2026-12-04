//! v0.1.3, the on-time ticks after a 5-minute return ((i-1)): the prediction keeps each entry's id, so finalize takes
//! the judged ones out with no hashing; and a trim moves at most an allowance of final entries out of memory per tick,
//! going on next tick, with `kept_from` at the first frame still in memory. Every frame reads as an unbounded member's.

use super::*;

fn ids(v: &[pe_seams::SignedEntry]) -> Vec<EntryRef> {
    v.iter().map(|e| e.id()).collect()
}

/// Member 2 of 3 is dark from 1 s to 5 s while everyone plays on (keep_s 1 s, a spill on each member), so its backlog
/// becomes final at the others below what they keep in memory, and is trimmed straight to the spill. Member 0 trims
/// at most `per_tick` entries a tick; member 1 is unbounded. With `leave_at_return`, member 2 signs a Leave as it comes
/// back, so the epoch switches while member 0's trim is under way.
struct Staged {
    s: Sim,
    /// Checks where member 0 had a trim under way, and frames compared there with member 1's spill.
    pending_checks: u64,
    compared: u64,
    /// Of those checks, ones after member 0's epoch switch.
    pending_after_switch: u64,
    /// Frames below member 0's `kept_from` compared with member 1 under a trim in progress, and checks where member 0
    /// held final entries in memory below its `kept_from` (part of a frame there in memory, the rest in the spill).
    compared_below: u64,
    split_checks: u64,
    predicted_checked: u64,
}

fn staged(seed: u64, per_tick: usize, leave_at_return: bool) -> Staged {
    let mut s = Sim::with(3, seed, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    super::stamps::spill_all(&mut s);
    s.nodes[0].set_trim_per_tick(per_tick);
    s.run(1_000);
    s.partition = Some((2, 1_000, 5_000));
    let mut st = Staged {
        s,
        pending_checks: 0,
        compared: 0,
        pending_after_switch: 0,
        compared_below: 0,
        split_checks: 0,
        predicted_checked: 0,
    };
    let mut kept = Frame(0);
    let mut left = false;
    while st.s.now < 9_000 * MS {
        if leave_at_return && !left && st.s.now >= 5_000 * MS {
            super::leave(&mut st.s, 2);
            left = true;
        }
        if st.s.now >= 7_000 * MS {
            // Everyone stops making entries, so every member's final frame, and so its trim target, comes to rest.
            st.s.per_frame = vec![None; 3];
            st.s.every_ms = vec![0; 3];
        }
        let next = st.s.now / MS + 5;
        st.s.run(next);
        check(&mut st, &mut kept);
    }
    st
}

/// One check: member 0's `kept_from` never moves back; under a trim in progress, each frame member 0 still serves from
/// memory that member 1 serves from its spill reads the same, and so does each frame below member 0's `kept_from`
/// (from the spill, with what was made final there since in memory: a long return's backlog lands there); every
/// predicted entry keeps its own id.
fn check(st: &mut Staged, kept: &mut Frame) {
    let s = &st.s;
    for i in 0..3 {
        st.predicted_checked += s.nodes[i].check_predicted() as u64;
    }
    let k0 = s.nodes[0].kept_from();
    assert!(k0 >= *kept, "member 0's kept_from moved back: {kept:?} -> {k0:?}");
    *kept = k0;
    if !s.nodes[0].trim_pending() {
        return;
    }
    st.pending_checks += 1;
    if s.nodes[0].epoch() == 1 {
        st.pending_after_switch += 1;
    }
    let k1 = s.nodes[1].kept_from();
    for f in k0.0..k1.0 {
        let f = Frame(f);
        let mine = s.nodes[0].entries_at(f).map(ids);
        let theirs = s.nodes[1].entries_spilled(f).map(|v| ids(&v));
        assert_eq!(mine, theirs, "frame {f:?}: member 0 mid-trim (kept from {k0:?}) and member 1 (from {k1:?})");
        st.compared += 1;
    }
    if s.nodes[0].final_in_memory_below_kept() > 0 {
        st.split_checks += 1;
    }
    for f in 60..k0.0 {
        let f = Frame(f);
        let mine = s.nodes[0].entries_spilled(f).map(|v| ids(&v));
        // Member 1 serves it from memory if it keeps the frame there, else from its spill.
        let theirs = s.nodes[1].entries_at(f).map(ids).or_else(|| s.nodes[1].entries_spilled(f).map(|v| ids(&v)));
        assert_eq!(mine, theirs, "frame {f:?}, below member 0's kept_from {k0:?} mid-trim: members 0 and 1 differ");
        st.compared_below += 1;
    }
}

/// After the run: member 0's trim is done and reached member 1's `kept_from`; every frame from the first one spilled
/// up reads the same at both, from memory or the spill; nothing was asked of a spill that it lacked; no entry voided.
fn settled(st: &Staged) {
    let s = &st.s;
    assert!(!s.nodes[0].trim_pending(), "member 0's trim still under way at the end");
    let (k0, k1) = (s.nodes[0].kept_from(), s.nodes[1].kept_from());
    assert_eq!(k0, k1, "kept_from didn't reach the same value");
    let top = s.final_frame(0).min(s.final_frame(1));
    let read = |i: usize, f: Frame| {
        s.nodes[i].entries_at(f).map(ids).or_else(|| s.nodes[i].entries_spilled(f).map(|v| ids(&v)))
    };
    for f in 60..top.0 {
        assert_eq!(read(0, Frame(f)), read(1, Frame(f)), "frame {f}: members 0 and 1 read differently");
    }
    for i in 0..2 {
        assert_eq!(s.nodes[i].stats().spill_misses, 0, "member {i} asked its spill for a frame it lacked");
    }
    for i in 0..3 {
        assert_eq!(s.voids(i), Vec::new(), "member {i} voided entries");
    }
}

#[test]
fn a_trim_bounded_per_tick_serves_every_frame_as_an_unbounded_member_does() {
    for seed in [1811u64, 1812] {
        let st = staged(seed, 1, false);
        eprintln!(
            "seed {seed}: trim under way at {} checks, {} frames compared, {} predicted entries checked",
            st.pending_checks, st.compared, st.predicted_checked
        );
        assert!(st.pending_checks > 0, "seed {seed}: member 0's trim never ran over a tick");
        assert!(st.compared > 0, "seed {seed}: no frame was in member 0's memory and member 1's spill at once");
        eprintln!(
            "seed {seed}: {} frames compared below member 0's kept_from mid-trim; {} checks with final entries in memory below it",
            st.compared_below, st.split_checks
        );
        assert!(st.split_checks > 0, "seed {seed}: no frame below kept_from was split between memory and the spill");
        assert!(st.predicted_checked > 0, "seed {seed}: nothing was predicted");
        settled(&st);
    }
}

#[test]
fn a_trim_under_way_carries_across_an_epoch_switch() {
    for seed in [1813u64, 1814] {
        let st = staged(seed, 1, true);
        eprintln!(
            "seed {seed}: trim under way at {} checks ({} after the switch), {} frames compared",
            st.pending_checks, st.pending_after_switch, st.compared
        );
        for i in 0..2 {
            assert_eq!(st.s.nodes[i].epoch(), 1, "seed {seed}: member {i} didn't switch after member 2's Leave");
        }
        assert!(st.pending_after_switch > 0, "seed {seed}: member 0's trim was never under way after the switch");
        settled(&st);
    }
}
