//! A re-base ahead, at a world taken that went live (M3 A8, 1c-4): what it reports as changed, and what it must not
//! forget.

use super::remove::remove;
use super::*;
use pe_seams::RemoveReason;

/// What member `i` holds linked of each member's chain, at entries stamped below `f`: the heads of a world it serves.
fn linked_heads(s: &Sim, i: usize, who: &[usize], f: Frame) -> Vec<pe_seams::ChainHead> {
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

fn at_ms(s: &Sim, ms: i64) -> Frame {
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
    let mut s = Sim::new(3, 9501);
    s.per_frame = vec![Some((2, 0)); 3];
    s.run(6_000);
    let (base, present) = (at_ms(&s, 4_500), at_ms(&s, 6_000));
    let heads = linked_heads(&s, 2, &[0, 1, 2], base);
    let table = Agreement::present_roles(&s.nodes[2]);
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
    assert_eq!(s.nodes[2].kept_from(), base);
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
    let table = Agreement::present_roles(&s.nodes[0]);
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
    let mut s = Sim::new(3, 9503);
    s.run(3_000);
    let table = Agreement::present_roles(&s.nodes[2]);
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
    let mut s = Sim::with(3, 9504, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((2, 0)); 3];
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes.into_iter().map(super::own_chain::with_log).collect();
    s.run(6_000);
    let (base, present) = (at_ms(&s, 3_000), at_ms(&s, 6_000));
    let kept = s.nodes[2].kept_from();
    assert!(base < kept, "the base {base:?} is still in memory, from {kept:?}: the row tests nothing");
    let heads = linked_heads(&s, 2, &[0, 1, 2], base);
    let table = Agreement::present_roles(&s.nodes[2]);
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

/// (Found by @world-chunks) A member with a log on disk takes a world every 5 s, each 1 s back. What the worlds cover leaves
/// memory: after 40 s it holds about what lies above the last one. Red with it left there: all 40 s stay for good.
#[test]
fn worlds_taken_leave_nothing_below_them_in_memory() {
    let mut s = Sim::new(3, 9506);
    s.clock = Clock(60);
    s.per_frame = vec![Some((2, 0)); 3];
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes.into_iter().map(super::own_chain::with_log).collect();
    for t in 1..=8 {
        s.run(5_000 * t);
        let base = at_ms(&s, 5_000 * t - 1_000);
        let heads = linked_heads(&s, 2, &[0, 1, 2], base);
        let table = Agreement::present_roles(&s.nodes[2]);
        let _ = s.nodes[2].take_changed_from();
        s.nodes[2].rebase_live(crate::JoinBase { frame: base, table, heads });
        assert_eq!(s.nodes[2].take_changed_from(), None, "world {t}");
    }
    let [held, all] = [2, 0].map(|i| Agreement::stats(&s.nodes[i]).log_entries);
    assert!(all > 10_000, "member 0 took no world and holds {all}: the row tests nothing");
    assert!(held < 1_000, "member 2 holds {held} entries");
    s.run(44_000);
    assert!(s.final_frame(2) > at_ms(&s, 42_500), "its settled frame goes on: {:?}", s.final_frame(2));
}

/// (Asked for by @design-reviewer) A measurement: how long the one call takes that starts agreement again at a world taken
/// 65 s back, with 3 and with 8 members' hands, two entries a frame each, and the log on disk.
#[test]
#[ignore = "a measurement: run in release with --nocapture"]
fn measure_a_base_ahead_after_a_long_take() {
    for n in [3u32, 8] {
        let mut s = Sim::new(n, 9505);
        s.clock = Clock(60);
        s.per_frame = vec![Some((2, 0)); n as usize];
        let nodes = std::mem::take(&mut s.nodes);
        s.nodes = nodes.into_iter().map(super::own_chain::with_log).collect();
        s.run(90_000);
        let all: Vec<usize> = (0..n as usize).collect();
        for back in [1_500, 15_000, 65_000] {
            let base = at_ms(&s, 90_000 - back);
            let heads = linked_heads(&s, 2, &all, base);
            let table = Agreement::present_roles(&s.nodes[2]);
            let started = std::time::Instant::now();
            s.nodes[2].rebase_live(crate::JoinBase { frame: base, table, heads });
            let took = started.elapsed();
            println!("{n} members, a base {back} ms back: {:.1} ms", took.as_secs_f64() * 1_000.0);
        }
    }
}
