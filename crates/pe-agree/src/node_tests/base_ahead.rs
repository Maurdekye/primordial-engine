//! A re-base ahead, at a world taken that went live (M3 A8, 1c-4): what it reports as changed, and what it must not
//! forget.

use super::remove::remove;
use super::*;
use pe_seams::RemoveReason;

/// What member `i` holds linked of each member's chain, at entries stamped below `f`: the heads of a world it serves.
pub(super) fn linked_heads(s: &Sim, i: usize, who: &[usize], f: Frame) -> Vec<pe_seams::ChainHead> {
    let mut heads = super::admission::heads_below(s, who, f);
    for h in &mut heads {
        let linked = s.nodes[i].linked_seq(&pe_log::ChainKey { author: h.author, chain: h.chain });
        if linked < h.seq {
            let m = who.iter().copied().find(|m| s.keys.key(*m) == h.author).expect("one of them");
            (h.seq, h.entry) = (linked, s.submitted[m][linked as usize - 1]);
        }
    }
    heads
}

pub(super) fn at_ms(s: &Sim, ms: i64) -> Frame {
    s.clock.frame_at(HostTime(ms * MS)).expect("the clock runs")
}

fn below_base(s: &Sim, i: usize, author: usize) -> Option<Frame> {
    let who = s.keys.key(author);
    let at = s.events[i].iter().filter_map(|e| match e {
        AgreeEvent::BelowBase { at, author, .. } if *author == who => Some(*at),
        _ => None,
    });
    at.min()
}

/// Member 2 re-bases 1.5 s back, where every member's entries are the same. Its replica stepped those frames already, so
/// none is reported, and all of them are served at once, though the tick's budget is spent. Red with the base's frame
/// reported: the replica rolls back 1.5 s for nothing each time a world is taken. Red with the budget kept: the frames
/// are first short of entries, then whole, two changes.
#[test]
fn a_base_ahead_reports_no_frame_whose_entries_are_the_same() {
    for whole in [false, true] {
        a_base_ahead_reports_no_frame(whole);
    }
}

fn a_base_ahead_reports_no_frame(whole: bool) {
    let mut s = Sim::new(3, 9501);
    s.per_frame = vec![Some((2, 0)); 3];
    s.nodes[2].whole_rebases = whole;
    s.run(6_000);
    let (base, present) = (at_ms(&s, 4_500), at_ms(&s, 6_000));
    let heads = linked_heads(&s, 2, &[0, 1, 2], base);
    let table = Agreement::present_table(&s.nodes[2]);
    let served = |s: &Sim| -> Vec<Vec<EntryRef>> {
        let at = |f| s.nodes[2].entries_at(Frame(f)).expect("in memory").iter().map(|e| e.id()).collect();
        (base.0..=present.0).map(at).collect()
    };
    let before = served(&s);
    let entries: usize = before.iter().map(|v| v.len()).sum();
    assert!(entries > 300, "the row needs several chunks to link: {entries} entries");
    let _ = (s.nodes[2].take_changed_from(), s.nodes[2].take_members_from());
    s.nodes[2].set_ingest_budget_for_test(0);
    s.nodes[2].rebase(crate::JoinBase { frame: base, table, heads });
    if whole {
        assert_eq!(s.nodes[2].kept_from(), base);
    }
    assert_eq!(s.nodes[2].relink_parked(), 0, "chains left to link on a later tick");
    assert_eq!(served(&s), before, "the frames above the base are served as before");
    assert_eq!(s.nodes[2].take_changed_from(), None, "no frame changed");
    assert_eq!(s.nodes[2].take_members_from(), None, "nor who is a member");
    s.nodes[2].set_ingest_budget_for_test(i64::MAX / 2);
    s.run(9_000);
    assert!(s.final_frame(2) > at_ms(&s, 7_500), "its settled frame goes on: {:?}", s.final_frame(2));
    for m in 0..3 {
        assert_eq!(below_base(&s, 2, m), None, "nothing came below its base");
    }
}

/// Member 1 is away from 2 s to 6 s. Meanwhile member 2 takes member 0's world, which lacks what member 1 does, and
/// re-bases there. When member 1 is back, member 2 is told of its work below the base, from its first entry on, so its
/// game fetches it; member 0, which never re-based, isn't.
#[test]
fn work_done_while_away_below_a_base_ahead_is_told_of() {
    let mut s = Sim::new(3, 9502);
    s.per_frame = vec![Some((1, 0)); 3];
    s.partition = Some((1, 2_000, 6_000));
    s.run(5_000);
    let base = at_ms(&s, 4_000);
    let heads = linked_heads(&s, 0, &[0, 1, 2], base);
    let table = Agreement::present_table(&s.nodes[0]);
    s.nodes[2].rebase(crate::JoinBase { frame: base, table, heads });
    s.run(9_000);
    let told = below_base(&s, 2, 1).expect("member 1's work lies below the base");
    assert!(told < at_ms(&s, 2_200), "from its first entry: {told:?}");
    assert_eq!(below_base(&s, 0, 1), None);
}

/// Member 2 knows that member 0 kicked member 1, and re-bases above the kick at a world that lacks it: the kick came
/// while the world was fetched. The fold forgets it there, so it is named, as a change of who is a member below the base,
/// and told of as an entry below it. Red with only what is new to the node named: member 2 signs states in which member
/// 1 still plays.
#[test]
fn a_known_kick_a_base_ahead_lacks_is_named() {
    for whole in [false, true] {
        a_known_kick_is_named(whole);
    }
}

fn a_known_kick_is_named(whole: bool) {
    let mut s = Sim::new(3, 9503);
    s.nodes[2].whole_rebases = whole;
    s.run(3_000);
    let table = Agreement::present_table(&s.nodes[2]);
    let heads = linked_heads(&s, 2, &[0, 1, 2], at_ms(&s, 2_900));
    let kick = remove(&mut s, 0, 1, RemoveReason::Admin);
    let at = *s.submitted_at[0].last().unwrap();
    s.run(4_000);
    let kicked = |s: &Sim| !Agreement::present(&s.nodes[2]).contains(&s.keys.key(1));
    assert!(kicked(&s), "member 2 knows the kick {kick:?}");
    let _ = (s.nodes[2].take_changed_from(), s.nodes[2].take_members_from());
    let frame = at_ms(&s, 3_500);
    s.nodes[2].rebase(crate::JoinBase { frame, table, heads });
    assert_eq!(s.nodes[2].take_members_from(), Some(at), "the kick's frame");
    let changed = s.nodes[2].take_changed_from().expect("a change comes with it");
    assert!(changed <= at, "{changed:?}");
    s.run(4_100);
    assert!(below_base(&s, 2, 0).is_some_and(|f| f <= at), "the game fetches the history that holds it");
}

/// (Found by @engine-architect) The re-run that made the world took longer than memory reaches back, so the world's frame
/// has left memory as it goes live. The log on disk holds what lies between, every member's entries are the same, and no
/// frame is reported. Red with the base's frame reported: the replica re-runs all that the re-run just ran, and on a slow
/// machine never gets to the end of it.
#[test]
fn a_live_base_that_has_left_memory_reports_no_frame_whose_entries_are_the_same() {
    for whole in [false, true] {
        a_live_base_that_has_left_memory(whole);
    }
}

fn a_live_base_that_has_left_memory(whole: bool) {
    let mut s = Sim::with(3, 9504, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((2, 0)); 3];
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes.into_iter().map(super::own_chain::with_log).collect();
    s.nodes[2].whole_rebases = whole;
    s.run(6_000);
    let (base, present) = (at_ms(&s, 3_000), at_ms(&s, 6_000));
    let kept = s.nodes[2].kept_from();
    assert!(base < kept, "the base {base:?} is still in memory, from {kept:?}: the row tests nothing");
    let heads = linked_heads(&s, 2, &[0, 1, 2], base);
    let table = Agreement::present_table(&s.nodes[2]);
    let served = |s: &Sim| -> Vec<Vec<EntryRef>> {
        let n = &s.nodes[2];
        let at = |f| {
            let es = n.entries_at(Frame(f)).map(|es| es.to_vec()).or_else(|| n.entries_spilled(Frame(f)));
            es.expect("in memory or on disk").iter().map(|e| e.id()).collect()
        };
        (base.0..=present.0).map(at).collect()
    };
    let before = served(&s);
    let _ = (s.nodes[2].take_changed_from(), s.nodes[2].take_members_from());
    s.nodes[2].rebase_live(crate::JoinBase { frame: base, table, heads });
    assert_eq!(served(&s), before, "the frames above the base are served as before");
    assert_eq!(s.nodes[2].take_changed_from(), None, "no frame changed");
    assert_eq!(s.nodes[2].take_members_from(), None, "nor who is a member");
    s.run(9_000);
    assert!(s.final_frame(2) > at_ms(&s, 7_500), "its settled frame goes on: {:?}", s.final_frame(2));
}

/// (Found by @world-chunks) A member with a log on disk that keeps 5 s in memory takes a world every second, each half a
/// second back. It never holds more than those 5 s. Red with the whole way leaving what a world covers in memory: all 30 s
/// stay for good.
#[test]
fn worlds_taken_leave_no_more_in_memory_than_ever() {
    for whole in [false, true] {
        let mut s = Sim::with(3, 9506, |c| c.keep_s = 5.0);
        s.clock = Clock(60);
        s.per_frame = vec![Some((2, 0)); 3];
        let nodes = std::mem::take(&mut s.nodes);
        s.nodes = nodes.into_iter().map(super::own_chain::with_log).collect();
        s.nodes[2].whole_rebases = whole;
        for t in 8..=30 {
            s.run(1_000 * t);
            let base = at_ms(&s, 1_000 * t - 500);
            let heads = linked_heads(&s, 2, &[0, 1, 2], base);
            let table = Agreement::present_table(&s.nodes[2]);
            let _ = s.nodes[2].take_changed_from();
            s.nodes[2].rebase_live(crate::JoinBase { frame: base, table, heads });
            assert_eq!(s.nodes[2].take_changed_from(), None, "whole {whole}: world {t}");
            let held = Agreement::stats(&s.nodes[2]).log_entries;
            assert!(held < 3_000, "whole {whole}: member 2 holds {held} entries after world {t}");
        }
        s.run(33_000);
        assert!(s.final_frame(2) > at_ms(&s, 31_500), "whole {whole}: its settled frame {:?}", s.final_frame(2));
    }
}

/// What the two ways of a re-base ahead must give alike: the frames served from the base up, the first frame told of as
/// changed, the first whose membership entries did, what each member did below the base, and who is present.
type Given = (Vec<Vec<EntryRef>>, Option<Frame>, Option<Frame>, Vec<Option<Frame>>, Vec<MemberKey>);

fn given(s: &mut Sim, base: Frame, to: Frame) -> Given {
    let told = (0..3).map(|m| below_base(s, 2, m)).collect();
    let (changed, members) = (s.nodes[2].take_changed_from(), s.nodes[2].take_members_from());
    (super::own_chain::frames(s, 2, base, to), changed, members, told, Agreement::present(&s.nodes[2]))
}

/// Three members at 60 Hz, `away` cut off from 2 s to 6 s. With `kick`, member `away` kicks member 1 at 3 s. At 5 s member 2
/// re-bases onto the world of the other member that stayed, at 4 s, and at 9 s, with everything in, onto one from before all
/// of it, as a history fetch does. What it gives after the first, at 9 s, and at 12 s.
fn re_based(away: usize, kick: bool, whole: bool) -> (Sim, [Given; 3]) {
    let mut s = Sim::new(3, 9507);
    s.clock = Clock(60);
    if !kick {
        s.per_frame = vec![Some((1, 0)); 3];
    }
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes.into_iter().map(super::own_chain::with_log).collect();
    s.nodes[2].whole_rebases = whole;
    let start = Agreement::present_table(&s.nodes[2]);
    s.partition = Some((away, 2_000, 6_000));
    s.run(3_000);
    if kick {
        let _ = remove(&mut s, away, 1, RemoveReason::Admin);
    }
    s.run(5_000);
    let _ = (s.nodes[2].take_changed_from(), s.nodes[2].take_members_from());
    let base = at_ms(&s, 4_000);
    let donor = if away == 0 { 1 } else { 0 };
    let heads = linked_heads(&s, donor, &[0, 1, 2], base);
    let table = Agreement::present_table(&s.nodes[donor]);
    s.nodes[2].rebase_live(crate::JoinBase { frame: base, table, heads });
    let to = at_ms(&s, 5_000);
    let first = given(&mut s, base, to);
    s.run(9_000);
    // A member kicked stops when it hears of it, which is up to the run's own timing.
    let to = at_ms(&s, if kick { 5_900 } else { 8_000 });
    let late = given(&mut s, base, to);
    let back = at_ms(&s, 1_900);
    let heads = super::admission::heads_below(&s, &[0, 1, 2], back);
    s.nodes[2].rebase(crate::JoinBase { frame: back, table: start, heads });
    let at_once = s.nodes[2].take_changed_from();
    assert!(at_once.is_some_and(|f| f <= back), "away {away}, whole {whole}: re-run from the base: {at_once:?}");
    s.run(12_000);
    let last = given(&mut s, back, to);
    // Away itself, member 2 has a hole in the others' chains below its first base, so it links them again.
    let done = Agreement::stats(&s.nodes[2]).rebased;
    let want = if whole {
        (0, 2, 0)
    } else if away == 2 {
        (1, 0, 1)
    } else {
        (2, 0, 0)
    };
    assert_eq!((done.in_place, done.fork, done.unread), want, "away {away}: {done:?}");
    (s, [first, late, last])
}

/// A re-base leaves what is linked where it is, and gives what linking it all again does: right after a base ahead, once
/// everything late is in, and after a base before all of it. A member was away (its work comes below the base), member 2
/// itself was (it is short of the others' heads, and its own work lies below the base), or a kick comes that was written
/// below the base: it takes no effect in a world that lacks it, and is named, so the history that has it is fetched. Red
/// with the fold kept as it was: the kick takes effect at once. Red with nothing told of what is linked already: member 2's
/// own work is lost to its world.
#[test]
fn a_re_base_in_place_gives_what_linking_it_all_again_does() {
    for (away, kick) in [(1, false), (2, false), (0, true)] {
        let what = format!("member {away} away, a kick {kick}");
        let (s, mine) = re_based(away, kick, false);
        let (_, whole) = re_based(away, kick, true);
        for (i, when) in ["at once", "at 9 s", "at 12 s, the history in"].into_iter().enumerate() {
            let (a, b) = (&mine[i], &whole[i]);
            let first = a.0.iter().zip(&b.0).position(|(x, y)| x != y);
            assert_eq!(first, None, "{what}, {when}: frames differ from this one past the base");
            // When what was late came in is up to the run's own timing, so what changed since is compared as told or not.
            if when == "at once" {
                assert_eq!((a.1, a.2), (b.1, b.2), "{what}, {when}: what changed");
            } else {
                assert_eq!((a.1.is_some(), a.2), (b.1.is_some(), b.2), "{what}, {when}: what changed");
            }
            assert_eq!((&a.3, &a.4), (&b.3, &b.4), "{what}, {when}: told of below the base, and present");
        }
        let first = mine[1].3[away].expect("the work of the member that was away is told of");
        assert!(first < at_ms(&s, 2_300), "{what}: from its first entry: {first:?}");
        assert!(mine[1].4.contains(&s.keys.key(1)), "{what}: member 1 is present in this world");
        assert_eq!(mine[1].2.is_some(), kick, "{what}: who is a member changed below the base");
        assert_eq!(mine[2].4.contains(&s.keys.key(1)), !kick, "{what}: member 1 once the history is in");
    }
}

/// (Found by @world-chunks) Member 1 is away for longer than memory reaches back, and what it did there comes in while
/// member 2 prepares a world that lacks it. Its stamps are old, so it leaves memory at once, past the world's head on its
/// chain. The base finds it on disk: it is told of from its first entry, the chain stays linked, and nothing is asked of the
/// others. With the base in memory, and with the base itself on disk only. Red without the read from disk.
#[test]
fn work_that_left_memory_before_the_base_is_told_of_from_the_disk() {
    for keep in [2.0, 1.0] {
        let mut s = Sim::with(3, 9508, |c| c.keep_s = keep);
        s.clock = Clock(60);
        s.per_frame = vec![Some((1, 0)); 3];
        let nodes = std::mem::take(&mut s.nodes);
        s.nodes = nodes.into_iter().map(super::own_chain::with_log).collect();
        s.partition = Some((1, 2_000, 6_000));
        s.run(5_900);
        let base = at_ms(&s, 5_800);
        let heads = linked_heads(&s, 0, &[0, 1, 2], base);
        let table = Agreement::present_table(&s.nodes[0]);
        s.run(7_500);
        let key = pe_log::ChainKey { author: s.keys.key(1), chain: s.builders[1].chain() };
        let head = heads.iter().find(|h| h.author == key.author).map_or(0, |h| h.seq);
        let (floor, linked) = (s.nodes[2].chain_floor(&key), s.nodes[2].linked_seq(&key));
        assert!(floor > head + 60, "keep {keep}: the floor {floor} is not past the world's head {head}");
        let (asked, _) = (super::own_chain::asks(&s), s.nodes[2].take_changed_from());
        s.nodes[2].rebase_live(crate::JoinBase { frame: base, table, heads });
        let done = Agreement::stats(&s.nodes[2]).rebased;
        assert_eq!(done.in_place, 1, "keep {keep}: {done:?}");
        assert_eq!(s.nodes[2].linked_seq(&key), linked, "keep {keep}: the chain stays linked");
        let changed = s.nodes[2].take_changed_from();
        s.run(8_000);
        let first = s.submitted_at[1][head as usize];
        assert_eq!((below_base(&s, 2, 1), changed), (Some(first), Some(first)), "keep {keep}: its first entry");
        assert_eq!(super::own_chain::asks(&s), asked, "keep {keep}: asked of the others");
    }
}

/// Another branch of member 1's chain, with the lower id that wins the fork rule, comes in after member 2 took a world that
/// holds the first one. Member 0 took none and goes over to it. What lies below the base is the world's, so member 2 goes on
/// with the branch its world applied. Red with the refork cut-off going by what memory holds: member 2's path moves away from
/// its world (@engine-architect, @design-reviewer).
#[test]
fn a_branch_that_comes_late_below_a_base_ahead_moves_no_path() {
    for whole in [false, true] {
        let mut s = Sim::new(3, 9510);
        s.clock = Clock(60);
        s.per_frame = vec![Some((1, 0)); 3];
        let nodes = std::mem::take(&mut s.nodes);
        s.nodes = nodes.into_iter().map(super::own_chain::with_log).collect();
        s.nodes[2].whole_rebases = whole;
        s.run(3_000);
        let twin = s.builders[1].clone();
        let k = s.submitted[1].len();
        while s.submitted[1].len() <= k {
            let next = s.now / MS + 1;
            s.run(next);
        }
        let (first, stamp) = (s.submitted[1][k], s.submitted_at[1][k]);
        s.run(5_000);
        let held = super::own_chain::frames(&s, 2, stamp, Frame(stamp.0 + 1));
        assert!(held[0].contains(&first), "whole {whole}: the world holds the first branch");
        let base = at_ms(&s, 4_500);
        assert!(stamp < base, "the branches part below the base");
        let (heads, table) = (linked_heads(&s, 2, &[0, 1, 2], base), Agreement::present_table(&s.nodes[2]));
        s.nodes[2].rebase_live(crate::JoinBase { frame: base, table, heads });
        assert_eq!(Agreement::stats(&s.nodes[2]).rebased.in_place, u64::from(!whole), "whole {whole}");
        s.run(6_000);
        let late = (0u16..=u16::MAX)
            .map(|b| {
                let mut t = twin.clone();
                let unsigned = t.next_unsigned(Class::Input, stamp, Bytes::from(b.to_le_bytes().to_vec()));
                t.sign(unsigned)
            })
            .find(|e| e.id() < first)
            .expect("a branch with a lower id");
        let to = at_ms(&s, 5_000);
        // A whole re-base gives up the frames below its base. What follows the first branch goes on above it.
        let from = if whole { base } else { stamp };
        let before = super::own_chain::frames(&s, 2, from, to);
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![late.clone()])));
        for i in [0, 2] {
            let _ = s.nodes[i].receive(s.keys.key(1), Lane::Action, &bytes, HostTime(s.now));
        }
        s.run(8_000);
        let there = super::own_chain::frames(&s, 0, stamp, to);
        assert!(there[0].contains(&late.id()), "member 0 didn't go over to the late branch: the row tests nothing");
        assert_eq!(super::own_chain::frames(&s, 2, from, to), before, "whole {whole}: member 2's path moved");
        assert_eq!(s.voids(2).len(), 0, "whole {whole}: member 2 voided entries its world holds");
    }
}

/// A base ahead, then the trim passes it, then a re-base further back than it, as a history fetch makes. Every frame reads
/// back as at member 0, from disk or memory, and nothing is asked of the others. Red with the frames below the base no
/// longer written to disk as they leave memory (@design-reviewer, @engine-architect).
#[test]
fn a_re_base_below_an_earlier_base_ahead_finds_every_frame_on_disk() {
    let mut s = Sim::with(3, 9509, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes.into_iter().map(super::own_chain::with_log).collect();
    s.run(6_000);
    let base = at_ms(&s, 5_500);
    assert!(s.nodes[2].kept_from() < base, "memory reaches below the base, or the row tests nothing");
    let (heads, table) = (linked_heads(&s, 2, &[0, 1, 2], base), Agreement::present_table(&s.nodes[2]));
    s.nodes[2].rebase_live(crate::JoinBase { frame: base, table, heads });
    s.run(10_000);
    assert!(s.nodes[2].kept_from() > base, "the trim has passed the base");
    let (from, to) = (at_ms(&s, 4_000), at_ms(&s, 9_000));
    let frames = super::own_chain::frames;
    assert_eq!(frames(&s, 2, from, to), frames(&s, 0, from, to), "after the base ahead");
    let (g, asked) = (at_ms(&s, 4_500), super::own_chain::asks(&s));
    let heads = super::admission::heads_below(&s, &[0, 1, 2], g);
    let table = Agreement::present_table(&s.nodes[0]);
    s.nodes[2].rebase(crate::JoinBase { frame: g, table, heads });
    let done = Agreement::stats(&s.nodes[2]).rebased;
    assert_eq!(done.in_place, 2, "every chain stays linked both times: {done:?}");
    s.run(11_000);
    assert_eq!(frames(&s, 2, g, to), frames(&s, 0, g, to), "after the one below it");
    assert_eq!(super::own_chain::asks(&s), asked, "asked of the others");
}

/// (Asked for by @design-reviewer) A measurement: how long the one call takes that starts agreement again at a world taken,
/// 1.5 s and 65 s back, with 3 and with 8 members' hands, two entries a frame each, and the log on disk: left in place, and
/// linked whole again. Each in a session of its own.
#[test]
#[ignore = "a measurement: run in release with --nocapture"]
fn measure_a_base_ahead_after_a_long_take() {
    for (n, back, whole) in
        [(3u32, 1_500, true), (3, 1_500, false), (3, 65_000, false), (8, 1_500, false), (8, 65_000, false)]
    {
        let mut s = Sim::new(n, 9505);
        s.clock = Clock(60);
        s.per_frame = vec![Some((2, 0)); n as usize];
        let nodes = std::mem::take(&mut s.nodes);
        s.nodes = nodes.into_iter().map(super::own_chain::with_log).collect();
        s.nodes[2].whole_rebases = whole;
        s.run(90_000);
        let all: Vec<usize> = (0..n as usize).collect();
        let base = at_ms(&s, 90_000 - back);
        let heads = linked_heads(&s, 2, &all, base);
        let table = Agreement::present_table(&s.nodes[2]);
        let started = std::time::Instant::now();
        s.nodes[2].rebase_live(crate::JoinBase { frame: base, table, heads });
        let took = started.elapsed().as_secs_f64() * 1_000.0;
        let done = Agreement::stats(&s.nodes[2]).rebased;
        println!("{n} members, a base {back} ms back: {took:.2} ms ({done:?})");
    }
}
