//! A member's chains after a re-base below work that has left memory (M3 A8). Where its log on disk holds them they stay
//! linked. Where it doesn't, there is a gap: the others are asked for it, for its own chain too, and until that is filled
//! the settled frame doesn't pass it.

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

pub(super) fn with_log(n: Node) -> Node {
    let dir = std::path::Path::new("spill");
    let (fs, cap) = (crate::store::SimFs::new(), crate::spill::DEFAULT_CAP_BYTES);
    n.with_spill(Box::new(crate::spill::Spill::create_with(fs, dir, cap, 4 << 10).unwrap()))
}

/// Member 2's log on disk lets go of what it can, as on a full drive.
fn let_go(s: &mut Sim) {
    let to = s.nodes[2].kept_from();
    s.nodes[2].let_go_for_test(to);
}

fn run_for(s: &mut Sim, ms: i64) {
    let t = s.now / MS;
    s.run(t + ms);
}

fn present(s: &Sim) -> Frame {
    s.clock.frame_at(HostTime(s.now)).unwrap()
}

/// The world at `g`, to start again from.
fn world_at(s: &Sim, g: Frame) -> crate::JoinBase {
    let table = Agreement::present_table(&s.nodes[0]);
    crate::JoinBase { frame: g, table, heads: super::admission::heads_below(s, &[0, 1, 2], g) }
}

/// Member 2 starts again from the world at `g`, as a returning player does.
fn rebase(s: &mut Sim, g: Frame) {
    let base = world_at(s, g);
    s.nodes[2].rebase(base);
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

/// Member 2 re-bases 10 s back, 9 s of it out of its memory, its log on disk let go. It gets its own entries there back
/// from the others, links to its head, and its new entries are in its own world. Meanwhile its settled frame never
/// passes the gap. Red without its own chains in the range asks: its chain stays short for good. Red without its own
/// horizon's wait: its settled frame is at the present right after the re-base.
#[test]
fn a_re_based_member_gets_its_own_gap_back_from_the_others() {
    for (seed, others_play) in [(9401u64, false), (9402, true)] {
        let what = format!("others play {others_play}");
        let mut s = sim(seed, others_play);
        s.run(20_000);
        let g = Frame(present(&s).0 - 600);
        let_go(&mut s);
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

/// Work nobody else has, and its own log let go of too: member 2 was cut off for all of it, and re-bases to where that
/// began. Nobody can answer, so its settled frame waits below it, however long, and the stall is told once. Red without
/// its own horizon's wait. Another re-base meanwhile forgets none of that: red without the first one's targets, the
/// relink reads as done.
#[test]
fn a_gap_in_a_members_own_chain_that_nobody_can_fill_holds_its_settled_frame() {
    for again in [false, true] {
        let what = format!("re-based again {again}");
        let mut s = sim(9403, false);
        s.partition = Some((2, 5_000, 20_000));
        s.run(20_000);
        let g = Frame(5 * 60);
        let base = world_at(&s, g);
        assert!(s.nodes[2].own_work_held(&base), "{what}: it still has the work itself");
        let_go(&mut s);
        assert!(!s.nodes[2].own_work_held(&base), "{what}: now nobody has");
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

/// (@engine-architect) Member 2 was cut off from 8 s to 20 s, and its log on disk has let go of the frames up to just
/// above 1 s, so it still holds everything it did while away. For a re-base to 4 s that is enough: its chain stays
/// linked. For one to 1 s it isn't, since the log doesn't reach back to there: the chain would come apart, and nobody
/// else could fill it. Red with only its unshared work looked at.
#[test]
fn a_base_the_log_no_longer_reaches_doesn_t_keep_a_members_own_work() {
    let mut s = sim(9407, true);
    s.partition = Some((2, 8_000, 20_000));
    s.run(20_000);
    let (low, high) = (Frame(60), Frame(4 * 60));
    assert!(s.nodes[2].own_work_held(&world_at(&s, low)), "with the whole log");
    // A whole segment at a time, no further than it takes.
    for to in low.0 + 1..=high.0 {
        if s.nodes[2].entries_spilled(low).is_none() {
            break;
        }
        s.nodes[2].let_go_for_test(Frame(to));
    }
    assert!(s.nodes[2].entries_spilled(low).is_none(), "the row needs the log to begin above 1 s");
    assert!(s.nodes[2].entries_spilled(high).is_some(), "the row needs the log to reach 4 s");
    assert!(!s.nodes[2].own_work_held(&world_at(&s, low)), "its chain would come apart below its own work");
    assert!(s.nodes[2].own_work_held(&world_at(&s, high)));
    let made = s.submitted[2].len() as u64;
    rebase(&mut s, high);
    assert!(linked(&s, 2) >= made, "at 4 s its own chain links {} of {made}", linked(&s, 2));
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

/// Every entry of the frames `from` to `to` (not included) as member `i` reads them, in memory or on disk.
pub(super) fn frames(s: &Sim, i: usize, from: Frame, to: Frame) -> Vec<Vec<EntryRef>> {
    let n = &s.nodes[i];
    let read = |f: Frame| match n.entries_at(f) {
        Some(v) => v.to_vec(),
        None => n.entries_spilled(f).unwrap_or_else(|| panic!("member {i} can't read frame {f:?}")),
    };
    (from.0..to.0).map(|f| read(Frame(f)).iter().map(|e| e.id()).collect()).collect()
}

/// The range asks and other fetches member 2 has sent.
pub(super) fn asks(s: &Sim) -> u64 {
    s.tally[2].get("fetch-entries").map_or(0, |t| t.0)
}

/// Where the log on disk covers the base, nothing comes apart: right after the re-base every chain links to its head,
/// the settled frame is current, and every frame from the base on reads as at member 0, a kick and an `Admit` in them
/// included. Nothing is fetched, and member 2 still answers for its own chain there. Red with every chain relinked, and
/// red with the membership entries below the floors not folded again.
#[test]
fn a_re_base_the_log_on_disk_covers_leaves_every_chain_linked() {
    let mut s = Sim::with(4, 9405, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes.into_iter().map(with_log).collect();
    s.run(8_000);
    let table = Agreement::present_table(&s.nodes[0]);
    let g = Frame(present(&s).0 - 60);
    let _ = super::remove::remove(&mut s, 0, 3, RemoveReason::Admin);
    s.run(20_000);
    let heads = super::admission::heads_below(&s, &[0, 1, 2, 3], g);
    let (before, made) = (asks(&s), s.submitted[2].len() as u64);
    s.nodes[2].rebase(crate::JoinBase { frame: g, table, heads });
    assert!(linked(&s, 2) >= made, "its own chain links {} of {made}", linked(&s, 2));
    let (h, now) = (EntrySource::horizon(&s.nodes[2]).expect("an h"), present(&s));
    assert!(h.0 + 60 > now.0, "its settled frame {h:?} at {now:?}");
    assert_eq!(Agreement::present(&s.nodes[2]), Agreement::present(&s.nodes[0]), "the kick stands");
    let past = s.nodes[2].entries_past(&super::admission::heads_below(&s, &[0, 1, 2, 3], g), g);
    assert_eq!(past, Some(Vec::new()), "nothing reads as below the base");
    run_for(&mut s, 3_000);
    let to = Frame(now.0 - 30);
    let (mine, theirs) = (frames(&s, 2, g, to), frames(&s, 0, g, to));
    assert!(theirs.iter().map(|v| v.len()).sum::<usize>() > 500, "the row needs entries there");
    assert!(mine == theirs, "a frame from the base on differs from member 0's");
    assert_eq!(asks(&s), before, "nothing was fetched");
    // Member 0 asks for member 2's chain from the base on, as one that lacks it would.
    let chain = s.builders[2].chain();
    let from_seq = s.submitted_at[2].iter().position(|at| *at >= g).unwrap() as u64 + 1;
    let own = s.keys.key(2);
    let ask = crate::codec::encode(&crate::codec::Wire::FetchRange { author: own, chain, from_seq, count: 20 });
    let (asker, clock, mut now) = (s.keys.key(0), s.clock, s.now);
    s.nodes[2].receive(asker, Lane::Protocol, &ask, HostTime(now)).expect("taken");
    let mut got = std::collections::BTreeSet::new();
    for _ in 0..60 {
        now += MS;
        for o in s.nodes[2].tick(HostTime(now), &clock) {
            if o.to == asker
                && let Ok(crate::codec::Wire::Entries(es)) = crate::codec::decode(&o.bytes)
            {
                got.extend(es.iter().filter(|e| e.entry.author == own).map(|e| e.entry.seq));
            }
        }
    }
    assert!((from_seq..from_seq + 20).all(|q| got.contains(&q)), "it answers for its own chain: {got:?}");
}

/// A re-base forward, then one back below it (@diverge-eng's 1c-3, then 1c-4): member 2, cut off from 5 s to 20 s,
/// starts from the others' world at 25 s, whose heads name entries it never got, and later goes back to 4 s. What it did
/// while away, and the last second of it that was only in memory, is still in its own world: its chain never comes
/// apart. The others' chains have a hole there, so they relink, and every frame ends as at member 0. Red with memory not
/// written out, and red with the hole forgotten: the base has to lie a second below the hole, since a chain whose first
/// entry above the base is missing from the log relinks anyway.
#[test]
fn a_re_base_forward_and_then_back_below_it_loses_nothing() {
    let mut s = sim(9406, true);
    s.partition = Some((2, 5_000, 20_000));
    s.run(20_000);
    let away = s.submitted[2].len() as u64;
    // The image is there before anything of the others' links: it is cut off until it starts from it.
    s.cut_off = Some(2);
    s.run(25_000);
    let forward = Frame(present(&s).0 - 10);
    s.cut_off = None;
    let table = Agreement::present_table(&s.nodes[0]);
    // Its own chain as it holds it, the others' as they do.
    let heads = super::admission::heads_below(&s, &[0, 1, 2], forward);
    s.nodes[2].rebase(crate::JoinBase { frame: forward, table, heads });
    run_for(&mut s, 5_000);
    let made = s.submitted[2].len() as u64;
    assert!(made > away, "it plays on");
    let g = Frame(4 * 60);
    rebase(&mut s, g);
    assert!(linked(&s, 2) >= made, "its own chain links {} of {made}", linked(&s, 2));
    let other = pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() };
    assert!(s.nodes[2].linked_seq(&other) < s.nodes[0].linked_seq(&other), "the row needs member 0's chain to relink");
    run_for(&mut s, 10_000);
    let to = Frame(present(&s).0 - 60);
    let (mine, theirs) = (frames(&s, 2, g, to), frames(&s, 0, g, to));
    let differ = mine.iter().zip(&theirs).filter(|(a, b)| a != b).count();
    assert_eq!(differ, 0, "of {} frames, so many differ from member 0's", mine.len());
    assert_eq!(stalls(&s), 0);
}

/// Member 0 signs two branches from 5 s on: one for member 1, and another for member 2, which is cut off from the others.
/// Member 2 then starts from the others' world at 25 s, and later goes back to 4 s, below the fork. It follows the others'
/// branch now, and every frame ends as at member 1. Red without [`Node::leave_branches`]: it links the branch it held
/// again, which is still in its memory. Red with its entries on disk still counting: they come back into the frames read
/// from there.
#[test]
fn a_fork_s_other_branch_is_left_for_good() {
    let mut s = sim(9410, true);
    // What member 0 made up to here is still on its way to member 2.
    s.run(5_010);
    let fork = s.submitted[0].len();
    let mut twin = s.builders[0].clone();
    let (author, from) = (pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() }, s.keys.key(0));
    // Until the image is there it hears nothing of the others.
    s.cut_off = Some(2);
    let mut told = Vec::new();
    // A little more often than member 0 writes to the others, so that this branch reaches past the head of the image.
    while s.now < 25_000 * MS {
        run_for(&mut s, 40);
        let unsigned = twin.next_unsigned(Class::Input, present(&s), Bytes::from_static(b"for member 2 alone"));
        let e = twin.sign(unsigned);
        told.push(e.id());
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e])));
        s.nodes[2].receive(from, Lane::Action, &bytes, HostTime(s.now)).expect("taken in");
    }
    run_for(&mut s, 100);
    let forward = Frame(present(&s).0 - 10);
    let base = world_at(&s, forward);
    let head = base.heads.iter().find(|h| h.author == from).expect("member 0's head").seq;
    assert!(s.nodes[2].linked_seq(&author) > head && head as usize > fork + 300, "the row needs a long branch");
    s.cut_off = None;
    s.nodes[2].rebase(base);
    run_for(&mut s, 5_000);
    let other = |s: &Sim, i: usize| s.nodes[i].linked_seq(&author);
    assert!(other(&s, 2) + 20 > other(&s, 1), "it goes on on the others' branch: {} of {}", other(&s, 2), other(&s, 1));
    let g = Frame(4 * 60);
    rebase(&mut s, g);
    assert!(other(&s, 2) < fork as u64 + 1, "the row needs that chain to come apart below the fork");
    run_for(&mut s, 15_000);
    let to = Frame(present(&s).0 - 60);
    let (mine, theirs) = (frames(&s, 2, g, to), frames(&s, 1, g, to));
    let odd = mine.iter().flatten().filter(|id| told.contains(id)).count();
    assert_eq!(odd, 0, "entries of the branch it left");
    let differ = mine.iter().zip(&theirs).filter(|(a, b)| a != b).count();
    assert_eq!(differ, 0, "of {} frames, so many differ from member 1's", mine.len());
    assert_eq!(stalls(&s), 0);
}
