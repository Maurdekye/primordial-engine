//! A member's own chain after a re-base (M3 A8). A re-base below work that has left memory leaves a gap in the member's
//! own chain: the others are asked for it, and until it is filled the settled frame doesn't pass it.

use super::*;
use pe_seams::{EntrySource, RemoveReason};

/// Three members that keep 1 s in memory and the rest on disk, each writing an entry every 50 ms.
fn sim(seed: u64, others_play: bool) -> Sim {
    let mut s = Sim::with(3, seed, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes.into_iter().map(with_log).collect();
    // A few entries give the others a chain at all. Then they only watch, so nothing but member 2's own chain can
    // hold its settled frame.
    s.run(200);
    if !others_play {
        (s.every_ms[0], s.every_ms[1]) = (0, 0);
    }
    s
}

fn with_log(n: Node) -> Node {
    let dir = std::path::Path::new("spill");
    let log = crate::spill::Spill::create(crate::store::SimFs::new(), dir, crate::spill::DEFAULT_CAP_BYTES).unwrap();
    n.with_spill(Box::new(log))
}

fn run_for(s: &mut Sim, ms: i64) {
    let t = s.now / MS;
    s.run(t + ms);
}

fn present(s: &Sim) -> Frame {
    s.clock.frame_at(HostTime(s.now)).unwrap()
}

/// Member 2 starts again from the world at `g`, as a returning player does.
fn rebase(s: &mut Sim, g: Frame) {
    let table = Agreement::present_roles(&s.nodes[0]);
    let heads = super::admission::heads_below(s, &[0, 1, 2], g);
    s.nodes[2].rebase(crate::JoinBase { frame: g, table, heads });
}

/// Member 2's chain, as member `i` links it.
fn linked(s: &Sim, i: usize) -> u64 {
    let key = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    s.nodes[i].linked_seq(&key)
}

/// The settled frame at member 2 passes none of its own entries it hasn't linked.
fn assert_h_waits(s: &Sim, what: &str) {
    let (h, linked) = (EntrySource::horizon(&s.nodes[2]).expect("an h"), linked(s, 2) as usize);
    if let Some(next) = s.submitted_at[2].get(linked) {
        assert!(h <= *next, "{what}: at {} ms h {h:?} passed member 2's own entry at {next:?}", s.now / MS);
    }
}

fn stalls(s: &Sim) -> usize {
    let stalled = |e: &&AgreeEvent| matches!(e, AgreeEvent::Fault(f) if f.detail.starts_with("relink stalled"));
    s.events[2].iter().filter(stalled).count()
}

/// Member 2 re-bases 10 s back, 9 s of it out of its memory. It gets its own entries there back from the others, links
/// to its head, and its new entries are in its own world. Meanwhile its settled frame never passes the gap. Red without
/// its own chains in the range asks: its chain stays short for good. Red without its own horizon's wait: its settled
/// frame is at the present right after the re-base.
#[test]
fn a_re_based_member_gets_its_own_gap_back_from_the_others() {
    for (seed, others_play) in [(9401u64, false), (9402, true)] {
        let what = format!("others play {others_play}");
        let mut s = sim(seed, others_play);
        s.run(20_000);
        let g = Frame(present(&s).0 - 600);
        rebase(&mut s, g);
        let (made, short) = (s.submitted[2].len() as u64, linked(&s, 2));
        assert!(short + 100 < made, "{what}: the row needs a gap: linked {short} of {made}");
        let end = s.now / MS + 10_000;
        while s.now / MS < end {
            assert_h_waits(&s, &what);
            run_for(&mut s, 16);
        }
        assert!(linked(&s, 2) >= made, "{what}: member 2's own chain links {} of {made}", linked(&s, 2));
        let (h, now) = (s.final_frame(2), present(&s));
        assert!(h.0 + 60 > now.0, "{what}: its settled frame {h:?} at {now:?}");
        let own = s.keys.key(2);
        let mine = (h.0 - 30..h.0)
            .filter_map(|f| s.nodes[2].entries_at(Frame(f)))
            .flatten()
            .filter(|e| e.entry.author == own)
            .count();
        assert!(mine > 5, "{what}: {mine} of its newest entries are in its own world");
        assert_eq!(stalls(&s), 0, "{what}");
    }
}

/// Work nobody else has: member 2 was cut off for all of it, and re-bases to where that began. Nobody can answer, so its
/// settled frame waits below it, however long, and the stall is told once. Red without its own horizon's wait. Another
/// re-base meanwhile forgets none of that: red without the first one's targets, the relink reads as done.
#[test]
fn a_gap_in_a_members_own_chain_that_nobody_can_fill_holds_its_settled_frame() {
    for again in [false, true] {
        let what = format!("re-based again {again}");
        let mut s = sim(9403, false);
        s.partition = Some((2, 5_000, 20_000));
        s.run(20_000);
        let g = Frame(5 * 60);
        rebase(&mut s, g);
        if again {
            run_for(&mut s, 500);
            rebase(&mut s, g);
        }
        for _ in 0..40 {
            run_for(&mut s, 1_000);
            assert_h_waits(&s, &what);
        }
        let h = s.final_frame(2);
        assert!(h.0 < 6 * 60, "{what}: its settled frame passed work nobody has: {h:?}");
        assert_eq!(stalls(&s), 1, "{what}: the stall is told once");
    }
}

/// The control: a member taken out and back in, its kick undone once it has left memory, has no gap, so its own
/// horizon goes on. Member 1, cut off, kicks member 0; member 0 kicks member 2; member 1's comes last and undoes
/// member 0's.
#[test]
fn a_member_whose_kick_is_undone_later_goes_on_settling() {
    let mut s = sim(9404, true);
    s.partition = Some((1, 2_000, 8_000));
    s.run(2_200);
    let _ = super::remove::remove(&mut s, 1, 0, RemoveReason::Admin);
    run_for(&mut s, 300);
    let _ = super::remove::remove(&mut s, 0, 2, RemoveReason::Admin);
    s.run(7_900);
    let k2 = s.keys.key(2);
    let kicked = |s: &Sim, undo: bool| {
        s.events[2]
            .iter()
            .any(|e| matches!(e, AgreeEvent::Kicked { member, undone, .. } if *member == k2 && *undone == undo))
    };
    assert!(kicked(&s, false), "the row needs member 2 to see its kick");
    s.run(16_000);
    assert!(kicked(&s, true), "the row needs that kick undone");
    let (h, now) = (s.final_frame(2), present(&s));
    assert!(h.0 + 60 > now.0, "member 2's settled frame {h:?} at {now:?}");
}
