//! Chains of which a member gets only what concerns it (regions, step 5; `node/gaps.rs`).

use super::*;
use crate::codec::{Wire, encode};
use pe_log::ChainKey;
use pe_seams::Before;
use pe_seams::acting::ActAt;
use pe_seams::told::Carries;
use std::cell::Cell;
use std::rc::Rc;

/// Three members with an entry each every 40 ms. Of member 0's, member 2 gets the first and each `each`th; all else goes to
/// everybody.
fn sim(seed: u64, each: u64) -> Sim {
    sim_with(seed, each, |_| {})
}

pub(super) fn parts(c: &mut NodeConfig) {
    (c.state_every, c.parts_only) = (18, true);
}

fn sim_with(seed: u64, each: u64, f: impl Fn(&mut NodeConfig)) -> Sim {
    let mut s = Sim::with(3, seed, |c| {
        parts(c);
        f(c);
    });
    s.every_ms = vec![40; 3];
    let two = s.keys.key(2);
    send_each(&mut s, two, each);
    s
}

/// Of member 0's inputs only each `each`th goes to `to`.
fn send_each(s: &mut Sim, to: MemberKey, each: u64) {
    s.nodes[0].goes_for_test =
        Some(Box::new(move |e, m| *m != to || e.entry.class != Class::Input || e.entry.seq.is_multiple_of(each)));
}

fn chain_of(s: &Sim, i: usize) -> ChainKey {
    ChainKey { author: s.keys.key(i), chain: s.builders[i].chain() }
}

fn present(s: &Sim) -> Frame {
    s.clock.frame_at(HostTime(s.now)).unwrap()
}

/// The frame of `author`'s entry `seq` on its first chain.
fn stamp_of(s: &Sim, author: usize, seq: u64) -> Frame {
    s.submitted_at[author][seq as usize - 1]
}

/// What `i` serves of `author`'s up to its settled frame, or up to `below`: the seqs, by frame.
fn served(s: &Sim, i: usize, author: usize, below: Frame) -> Vec<u64> {
    let (n, who) = (&s.nodes[i], s.keys.key(author));
    let at = |f: u64| n.entries_at(Frame(f)).map(|v| v.to_vec()).or_else(|| n.entries_spilled(Frame(f)));
    let all = (0..below.0).flat_map(|f| at(f).unwrap_or_default());
    all.filter(|e| e.entry.author == who).map(|e| e.entry.seq).collect()
}

/// The seqs of member 0's that member 2 is to have, up to the last stamped below `below`.
fn meant(s: &Sim, each: u64, below: Frame) -> Vec<u64> {
    let made = s.submitted_at[0].iter().take_while(|f| **f < below).count() as u64;
    (1..=made).filter(|q| *q == 1 || q.is_multiple_of(each)).collect()
}

/// The message with member 0's entry `seq` for member 2 is lost, however often it goes and whoever sends it.
fn lose(s: &mut Sim, seq: u64) {
    let zero = s.keys.key(0);
    s.drop_if = Some(Box::new(move |_, to, w| {
        let has = |e: &SignedEntry| e.entry.author == zero && e.entry.seq == seq;
        to == 2
            && match w {
                Wire::Numbered { entries, .. } => entries.iter().any(|(_, e)| has(e)),
                Wire::Entries(es) => es.iter().any(has),
                _ => false,
            }
    }));
}

fn run_on(s: &mut Sim, ms: i64) {
    let t = s.now / MS;
    s.run(t + ms);
}

fn settled_near_the_present(s: &Sim, i: usize) {
    let (h, now) = (s.final_frame(i), present(s));
    assert!(h.0 + 40 > now.0, "member {i}'s settled frame is {h:?} at {now:?}");
}

/// (Case 26, 522 part 2) The link between members 0 and 2 is dead for 15 s, and member 1 hears both. Most of what member 0 does is no business of member 2's. Member 1 passes on that member 0 is
/// there, all along: so member 2 never goes on without them, and settles on.
#[test]
fn over_a_dead_link_somebody_far_away_is_never_taken_for_silent() {
    // The last time member 0 only stands there once the link is dead.
    for (each, idle) in [(1, false), (7, false), (1_000_000, false), (1, true)] {
        let mut s = sim(4140, each);
        s.nodes.iter_mut().for_each(|n| pe_seams::Stating::go_on_without(n, true));
        s.links_down = vec![(0, 2, 3_000, 18_000), (2, 0, 3_000, 18_000)];
        let mut taken = Vec::new();
        for t in (3_200..=20_000).step_by(100) {
            s.run(t);
            s.every_ms[0] = if idle { 0 } else { 40 };
            let who: Vec<_> = pe_seams::holding::HoldsBack::held_back(&s.nodes[2]).iter().map(|h| h.again).collect();
            if !who.is_empty() {
                taken.push((t, who, s.nodes[2].relays_for_test()));
            }
        }
        println!("each {each}, idle {idle}: {} of 169, first {:?}", taken.len(), taken.first());
        assert!(taken.is_empty(), "each {each}, idle {idle}: {:?}", taken.iter().step_by(10).collect::<Vec<_>>());
        settled_near_the_present(&s, 2);
    }
}

/// Which of member 0's entries for member 2 aren't there at once: by how many ms each came later than it was signed, looked at every 5 ms, from the entry of `from` on for as long as `until`.
fn come_late(s: &mut Sim, from: i64, until: i64) -> BTreeMap<u64, i64> {
    let (mut made, mut came) = (BTreeMap::new(), BTreeMap::new());
    for t in (from..until).step_by(5) {
        s.run(t);
        for seq in 1..=s.submitted_at[0].len() as u64 {
            made.entry(seq).or_insert(t);
            if s.nodes[2].has_at(&chain_of(s, 0), seq) {
                came.entry(seq).or_insert(t);
            }
        }
    }
    let new =
        |(q, t): (&u64, &i64)| (*t > from && *t + 1_000 < until).then(|| (*q, came.get(q).map_or(i64::MAX, |c| c - t)));
    made.iter().filter_map(new).collect()
}

/// (`h45-2`, @engine-architect) Member 0 is far from member 2 and says nothing to them but the word that everybody gets. Member 1 is near member 0 and has all of theirs. None of it gets to
/// member 2, though every link works: each would set them back a step or more. Red with member 1 passing on what was sent to themselves, once one of those words is late.
#[test]
fn nothing_of_somebody_far_away_comes_by_way_of_whoever_is_near_them() {
    // Good links, and slow ones that go up and down.
    for (jitter, dead) in [(0, false), (120, false), (0, true)] {
        let mut s = sim(4150, 1_000_000);
        s.slow_links = vec![(0, 2, 0, jitter), (1, 2, 0, jitter)];
        if dead {
            s.links_down = vec![(0, 2, 3_000, 60_000), (2, 0, 3_000, 60_000)];
        }
        s.run(20_000);
        let has = served(&s, 2, 0, s.final_frame(2));
        println!(
            "jitter {jitter}, dead {dead}: {} of {} of theirs, asks {}",
            has.len(),
            s.submitted_at[0].len(),
            s.nodes[2].relays_for_test()
        );
        assert_eq!(has, [1], "jitter {jitter}, dead {dead}");
        settled_near_the_present(&s, 2);
    }
}

/// (@engine-architect) Members 0 and 2 are near each other as the link between them drops, in both directions or in one: all that is for member 2 comes by way of member 1 all the same, as soon as when
/// member 1 passed on what they had themselves.
#[test]
fn what_is_for_somebody_near_comes_by_way_of_another_as_soon_as_the_link_drops() {
    for (what, down) in [("both", vec![(0, 2), (2, 0)]), ("theirs", vec![(0, 2)]), ("ours", vec![(2, 0)])] {
        let mut s = sim(4151, 1);
        s.links_down = down.into_iter().map(|(a, b)| (a, b, 3_000, 13_000)).collect();
        s.run(2_900);
        let late = come_late(&mut s, 2_900, 13_000);
        let mut all: Vec<i64> = late.values().copied().collect();
        all.sort_unstable();
        let at = |p: usize| all[all.len() * p / 100];
        println!(
            "LATE {what}: {} entries, median {} ms, 90 % {} ms, 99 % {} ms, most {} ms",
            all.len(),
            at(50),
            at(90),
            at(99),
            all[all.len() - 1]
        );
        assert!(all[all.len() - 1] < 1_000, "{what}: {late:?}");
        settled_near_the_present(&s, 2);
    }
}

/// (@engine-architect) The link between members 0 and 2 drops while they are far apart. Then member 2 walks over to member 0, and from there on all that member 0 does is for them. Nothing of it is
/// missing, and it settles. Nothing from before comes, which they get with the place. Red with member 1 passing on what was sent to themselves.
#[test]
fn whoever_walks_over_to_somebody_they_have_no_link_to_has_all_from_there_on() {
    for (what, down) in [("both", vec![(0, 2), (2, 0)]), ("theirs", vec![(0, 2)])] {
        let mut s = sim(4152, 1_000_000);
        s.links_down = down.into_iter().map(|(a, b)| (a, b, 3_000, 60_000)).collect();
        s.run(9_000);
        let first = s.submitted_at[0].len() as u64 + 1;
        let two = s.keys.key(2);
        s.nodes[0].goes_for_test =
            Some(Box::new(move |e, m| *m != two || e.entry.class != Class::Input || e.entry.seq >= first));
        s.run(20_000);
        let below = s.final_frame(2);
        let made = s.submitted_at[0].iter().take_while(|f| **f < below).count() as u64;
        let want: Vec<u64> = [1].into_iter().chain(first..=made).collect();
        assert!(want.len() > 200, "{what}: {want:?}");
        assert_eq!(served(&s, 2, 0, below), want, "{what}");
        settled_near_the_present(&s, 2);
    }
}

/// Member 1 lets member 3 in, whose game begins with a world that member 1 gives them. `game`: how many they had before.
fn comes_in(s: &mut Sim, game: u32) -> Frame {
    comes_in_from(s, 3, game, 5, 0, |_| {}, |s| s.run(s.now / MS))
}

/// [`comes_in`], with a world from `before` frames before their admission, whose giver knew member 0's chain up to `short` entries less.
fn comes_in_from(
    s: &mut Sim,
    who: usize,
    game: u32,
    before: u64,
    short: usize,
    f: impl Fn(&mut NodeConfig),
    waits: impl FnOnce(&mut Sim),
) -> Frame {
    let table = Agreement::present_table(&s.nodes[1]);
    let _ = admit(s, 1, who, 1);
    let admitted = present(s);
    run_on(s, 400);
    let base = Frame(admitted.0 - before);
    let mut heads = super::admission::heads_below(s, &[0, 1, 2, 3], base);
    let zero = s.keys.key(0);
    for h in heads.iter_mut().filter(|h| h.author == zero) {
        h.seq -= short as u64;
        h.entry = s.submitted[0][h.seq as usize - 1];
    }
    heads.sort_unstable_by_key(|h| h.chain);
    if game > 0 {
        s.builders[who] = EntryBuilder::restarted(&s.keys, who, game);
        (s.submitted[who], s.submitted_at[who]) = Default::default();
    }
    let mut cfg = s.base.clone();
    parts(&mut cfg);
    f(&mut cfg);
    s.nodes[who] = Node::awaiting_base(cfg, Box::new(s.keys.signer(who)), Box::new(s.keys.clone()), HostTime(s.now));
    s.nodes[who].let_in(admitted);
    pe_seams::Stating::go_on_without(&mut s.nodes[who], true);
    s.absent[who] = false;
    waits(s);
    s.every_ms[who] = 40;
    s.nodes[who].rebase(crate::JoinBase { frame: base, table, heads });
    admitted
}

/// (@engine-architect) Members 0 and 3 never reach each other, as two behind their own routers, and members 1 and 2 reach both. Member 3 comes in, leaves, and comes back. Each time they hear of member 0 by
/// way of another all along, have all that is meant for them, and settle like everybody.
#[test]
fn whoever_never_gets_a_link_to_somebody_plays_with_them_all_the_same() {
    for (each, idle) in [(1, false), (7, false), (1_000_000, false), (1, true)] {
        let mut s = Sim::build(4, 3, 4141, |_, c| parts(c));
        s.every_ms = vec![40, 40, 40, 0];
        s.nodes.iter_mut().for_each(|n| pe_seams::Stating::go_on_without(n, true));
        s.links_down = vec![(0, 3, 0, 600_000), (3, 0, 0, 600_000)];
        let three = s.keys.key(3);
        send_each(&mut s, three, each);
        s.run(4_000);
        s.every_ms[0] = if idle { 0 } else { 40 };
        for game in 0..2 {
            if game > 0 {
                super::returns::protocol(&mut s, 3, Bytes::from_static(pe_seams::LEAVE));
                s.every_ms[3] = 0;
                run_on(&mut s, 500);
                s.absent[3] = true;
                run_on(&mut s, 1_500);
            }
            let admitted = comes_in(&mut s, game);
            let what = format!("each {each}, idle {idle}, game {game}");
            let mut taken = Vec::new();
            for t in 0..120 {
                run_on(&mut s, 100);
                let silent = |i: usize| pe_seams::holding::HoldsBack::held_back(&s.nodes[i]);
                for (i, who) in [(3, s.keys.key(0)), (0, three)] {
                    if t >= 15 && silent(i).iter().any(|h| h.who == who && h.again.is_some()) {
                        taken.push((t, i, s.nodes[i].relays_for_test()));
                    }
                }
            }
            println!("{what}: {} taken for silent, first {:?}, last {:?}", taken.len(), taken.first(), taken.last());
            println!("{what}: settled {:?}, present {:?}", [0, 1, 2, 3].map(|i| s.final_frame(i)), present(&s));
            assert!(taken.is_empty(), "{what}");
            [0, 1, 3].into_iter().for_each(|i| settled_near_the_present(&s, i));
            let has = served(&s, 3, 0, s.final_frame(3));
            let made = s.submitted_at[0].iter().take_while(|f| **f < s.final_frame(3)).count() as u64;
            let lacks: Vec<u64> = (2..=made).filter(|q| q.is_multiple_of(each) && !has.contains(q)).collect();
            let lacks: Vec<_> = lacks.into_iter().filter(|q| stamp_of(&s, 0, *q) >= admitted).collect();
            assert!(lacks.is_empty(), "{what}: {lacks:?}");
        }
    }
}

/// Members 0 and 3 never reach each other. The last thing that member 3 does before they leave never gets to member 0, by nobody. Member 0 has them out all the same once they count as silent, and when they
/// come back, plays with them and settles like everybody. Red with their leaving held back like all that comes of somebody silent: they stay a member of their old game at member 0's for good, and
/// nothing settles there any more.
#[test]
fn whoever_left_has_left_though_their_last_action_never_came() {
    leaves_over_a_dead_link(Late::LastAction);
}

/// The same where member 3 falls silent first at member 0's, and their leaving gets there only a second later, from member 1. Red with it held back until the two are put together: that is only for
/// somebody whose world is another one, and here everybody else has them out and in again.
#[test]
fn a_leaving_that_comes_after_its_author_fell_silent_counts_once_they_are_let_in_anew() {
    leaves_over_a_dead_link(Late::Leaving);
}

/// The same where it comes only once their next game has begun: by what they state, member 0 finds that it lacks something that member 1 has, and asks for it.
#[test]
fn a_leaving_that_comes_only_after_they_are_let_in_anew_counts_too() {
    leaves_over_a_dead_link(Late::AfterTheNext);
}

/// What of member 3's old game doesn't get to member 0 in time.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Late {
    LastAction,
    Leaving,
    AfterTheNext,
}

fn leaves_over_a_dead_link(late: Late) {
    let mut s = Sim::build(4, 3, 4142, |_, c| parts(c));
    s.every_ms = vec![40, 40, 40, 0];
    s.nodes.iter_mut().for_each(|n| pe_seams::Stating::go_on_without(n, true));
    s.links_down = vec![(0, 3, 0, 600_000), (3, 0, 0, 600_000)];
    let three = s.keys.key(3);
    let is_in = |s: &Sim| Agreement::present_roles(&s.nodes[0]).iter().any(|(m, _)| *m == three);
    s.run(4_000);
    comes_in(&mut s, 0);
    run_on(&mut s, 5_000);
    assert!(is_in(&s));
    // Whatever is stamped from now on and isn't their leaving.
    let from = present(&s);
    s.drop_if = Some(Box::new(move |_, to, w| {
        let is_late = |e: &SignedEntry| e.entry.class == Class::Input || late != Late::LastAction;
        let lost = |e: &SignedEntry| e.entry.author == three && e.entry.stamp >= from && is_late(e);
        to == 0
            && match w {
                Wire::Numbered { entries, .. } => entries.iter().any(|(_, e)| lost(e)),
                Wire::Entries(es) => es.iter().any(lost),
                _ => false,
            }
    }));
    run_on(&mut s, 100);
    s.every_ms[3] = 0;
    super::returns::protocol(&mut s, 3, Bytes::from_static(pe_seams::LEAVE));
    run_on(&mut s, 500);
    s.absent[3] = true;
    assert!(is_in(&s), "it tests nothing");
    let leaving = *s.submitted[3].last().expect("it left");
    run_on(&mut s, 4_000);
    s.drop_if = None;
    let all = (from.0..=present(&s).0).filter_map(|f| s.nodes[1].entries_at(Frame(f)).map(<[_]>::to_vec));
    let e = all.flatten().find(|e| e.id() == leaving).expect("member 1 has it");
    let at = |seq| ActAt { author: three, chain: e.entry.chain, seq };
    let one = s.keys.key(1);
    match late {
        Late::LastAction => assert!(!is_in(&s), "they have left"),
        Late::Leaving => {
            assert!(
                pe_seams::holding::HoldsBack::held_back(&s.nodes[0]).iter().any(|h| h.who == three),
                "it tests nothing"
            );
            let bytes = Bytes::from(encode(&Wire::Entries(vec![e.clone()])));
            s.nodes[0].receive(one, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
            run_on(&mut s, 100);
        }
        Late::AfterTheNext => {}
    }
    comes_in(&mut s, 1);
    run_on(&mut s, 3_000);
    if late == Late::AfterTheNext {
        assert!(!s.nodes[0].has_act(&at(e.entry.seq)), "it is here already: it tests nothing");
        s.nodes[0].fetch_acts(one, at(e.entry.seq), e.entry.seq);
    }
    run_on(&mut s, 5_000);
    let held: Vec<_> = pe_seams::holding::HoldsBack::held_back(&s.nodes[0]).iter().map(|h| (h.who, h.again)).collect();
    assert!(!held.iter().any(|(who, again)| *who == three && again.is_some()), "{held:?}");
    [0, 1, 3].into_iter().for_each(|i| settled_near_the_present(&s, i));
    // What got lost member 0 asks member 1 for in a game, as their statements differ by it (@chunks-reviewer). Then both have the same of the old game. Of somebody who fell silent before that it is held
    // back as an old game's.
    if late == Late::LastAction {
        let below = Frame(s.final_frame(0).0.min(s.final_frame(1).0));
        assert_ne!(served(&s, 0, 3, below), served(&s, 1, 3, below), "nothing got lost: it tests nothing");
        s.nodes[0].fetch_acts(one, at(1), e.entry.seq);
        run_on(&mut s, 1_000);
        assert_eq!(served(&s, 0, 3, below), served(&s, 1, 3, below), "what member 3 did, up to {below:?}");
        [0, 1, 3].into_iter().for_each(|i| settled_near_the_present(&s, i));
    }
}

/// Member 2 gets a third of what member 0 does. It serves exactly that, settles as far as member 1, who gets everything, and
/// asks nobody for anything. Red without going past gaps: it stops at member 0's second entry.
#[test]
fn a_member_with_a_third_of_somebody_s_actions_settles_as_far_as_one_with_all() {
    let mut s = sim(9601, 3);
    let asked = Rc::new(Cell::new(0));
    let count = asked.clone();
    s.drop_if = Some(Box::new(move |from, _, w| {
        let ask = matches!(w, Wire::FetchRange { .. } | Wire::FetchEntries(_) | Wire::FetchNumbers { .. });
        count.set(count.get() + u32::from(from == 2 && ask));
        false
    }));
    s.run(10_000);
    for i in 0..3 {
        settled_near_the_present(&s, i);
    }
    let h = s.final_frame(2);
    assert_eq!(served(&s, 2, 0, h), meant(&s, 3, h));
    assert_eq!(served(&s, 2, 1, h), served(&s, 0, 1, h), "member 1's go to everybody");
    let all = served(&s, 1, 0, h);
    assert_eq!(all, (1..=all.len() as u64).collect::<Vec<_>>());
    assert_eq!(asked.get(), 0, "it asked for what is none of its business");
    let chain = chain_of(&s, 0).chain;
    assert_eq!(s.nodes[2].voided_on(&chain, 3, 6), 2, "places passed over are no holes");
    assert_eq!(s.nodes[1].voided_on(&chain, 3, 6), 0);
}

/// One of those that are for member 2 is lost for a while. It says which one, serves what comes after at its frame, and
/// doesn't settle past it. Once the entry gets there it takes effect at its frame, and all is settled again. Red with the
/// horizon by the chain's end alone: it settles without the entry.
#[test]
fn it_settles_up_to_what_is_missing_and_says_what_that_is() {
    let mut s = sim(9602, 3);
    lose(&mut s, 30);
    s.run(4_000);
    let (zero, at) = (s.keys.key(0), stamp_of(&s, 0, 30));
    // The 1st, then 3, 6, ... 30.
    assert_eq!(s.nodes[2].missing_from(&zero), vec![11..=11]);
    assert!(s.final_frame(2) <= at, "settled up to {:?} without the one at {at:?}", s.final_frame(2));
    assert!(s.final_frame(1).0 > at.0 + 60);
    let now = present(&s);
    let has = served(&s, 2, 0, Frame(now.0 - 6));
    assert!(has.contains(&27) && has.contains(&33) && !has.contains(&30), "{has:?}");
    let _ = s.nodes[2].take_changed_from();
    s.drop_if = None;
    run_on(&mut s, 7_000);
    assert_eq!(s.nodes[2].take_changed_from(), Some(at), "it goes back to where the late one belongs");
    settled_near_the_present(&s, 2);
    let h = s.final_frame(2);
    assert_eq!(served(&s, 2, 0, h), meant(&s, 3, h));
}

/// Something turns out later to be member 2's business. It is taken in between two that are passed over, at its frame, and
/// the others around it are still passed over until they come too.
#[test]
fn what_comes_late_is_taken_in_where_it_was_passed_over() {
    let mut s = sim(9603, 5);
    s.run(4_000);
    let (key, two) = (chain_of(&s, 0), s.keys.key(2));
    let (runs, _) = s.nodes[2].passed_over();
    let settled = s.final_frame(2);
    let _ = s.nodes[2].take_changed_from();
    s.every_ms = vec![0; 3];
    s.nodes[0].send_late(&key, 33, two);
    run_on(&mut s, 1_000);
    let at = stamp_of(&s, 0, 33);
    assert_eq!(s.nodes[2].take_changed_from(), Some(at));
    let has = served(&s, 2, 0, present(&s));
    assert!(has.contains(&33) && !has.contains(&32) && !has.contains(&34), "{has:?}");
    assert!(s.nodes[2].has_at(&key, 33) && !s.nodes[2].has_at(&key, 32));
    // One more by the entry in the middle of a run, and one maybe by the last ones before the pause.
    assert!(s.nodes[2].passed_over().0 > runs, "{:?} after {runs}", s.nodes[2].passed_over());
    assert!(s.final_frame(2) >= settled, "settled frames don't go back");
    for seq in [34, 31, 32] {
        s.nodes[0].send_late(&key, seq, two);
        run_on(&mut s, 100);
    }
    let has = served(&s, 2, 0, present(&s));
    assert!((30..=35).all(|q| has.contains(&q)), "{has:?}");
    assert_eq!(s.nodes[2].voided_on(&key.chain, 30, 35), 0);
}

/// The same once the entries around it have left memory.
#[test]
fn a_late_one_is_taken_in_below_what_is_kept_in_memory() {
    let mut s = sim_with(9604, 5, |c| c.keep_s = 1.0);
    let nodes = std::mem::take(&mut s.nodes);
    let log = || {
        let dir = std::path::Path::new("spill");
        crate::spill::Spill::create(crate::store::SimFs::new(), dir, crate::spill::DEFAULT_CAP_BYTES).unwrap()
    };
    s.nodes = nodes.into_iter().map(|n| n.with_spill(Box::new(log()))).collect();
    s.run(8_000);
    let (key, at) = (chain_of(&s, 0), stamp_of(&s, 0, 143));
    assert!(s.nodes[2].chain_floor(&key) > 145 && s.nodes[2].kept_from() > at, "the row doesn't bite");
    assert!(!s.nodes[2].has_at(&key, 143));
    // As its author answers an ask for it: from its disk.
    let id = s.submitted[0][142];
    let e = s.nodes[0].entries_spilled(at).unwrap().into_iter().find(|e| e.id() == id).expect("on its disk");
    let bytes = Bytes::from(encode(&Wire::Entries(vec![e])));
    s.nodes[2].receive(s.keys.key(0), Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    for ms in [20, 2_000] {
        run_on(&mut s, ms);
        let v = s.nodes[2].entries_spilled(at).expect("on disk");
        assert!(v.iter().any(|e| e.id() == id), "{ms} ms later it isn't served");
    }
    settled_near_the_present(&s, 2);
}

/// Member 0 signs another entry for a place that member 2 went past, right before one it has. That one names the real one,
/// so member 2 knows of the fork without either entry before it, tells the others, and all serve the branch with the lower
/// id. Red without the check at a gap's end: the entry waits there unseen.
#[test]
fn another_entry_at_a_gap_s_end_is_a_fork() {
    let mut won = [false; 2];
    for seed in 9610..9622u64 {
        let mut s = sim(seed, 3);
        s.run(1_000);
        while s.submitted[0].len() % 3 != 1 {
            run_on(&mut s, 1);
        }
        let seq = s.submitted[0].len() as u64 + 1;
        let mut twin = s.builders[0].clone();
        while (s.submitted[0].len() as u64) < seq + 1 {
            run_on(&mut s, 1);
        }
        run_on(&mut s, 60);
        let (key, at, real) = (chain_of(&s, 0), stamp_of(&s, 0, seq), s.submitted[0][seq as usize - 1]);
        assert!(s.nodes[2].has_at(&key, seq + 1) && !s.nodes[2].has_at(&key, seq), "seed {seed}");
        let fork = twin.next(Class::Input, at, Bytes::from(vec![9u8; 8]));
        let bytes = Bytes::from(encode(&Wire::Entries(vec![fork.clone()])));
        s.nodes[2].receive(s.keys.key(0), Lane::Action, &bytes, HostTime(s.now)).expect("taken");
        run_on(&mut s, 1_500);
        for i in [1, 2] {
            let told = |e: &&AgreeEvent| matches!(e, AgreeEvent::Equivocation { seq: q, .. } if *q == seq);
            assert!(s.events[i].iter().any(|e| told(&e)), "seed {seed}: member {i} doesn't know of the fork");
            let ids: Vec<EntryRef> = s.nodes[i].entries_at(at).unwrap().iter().map(|e| e.id()).collect();
            let (win, lose) = (real.min(fork.id()), real.max(fork.id()));
            assert!(ids.contains(&win) && !ids.contains(&lose), "seed {seed}: member {i} serves {ids:?}");
        }
        won[usize::from(real < fork.id())] = true;
    }
    assert_eq!(won, [true, true], "each branch wins in some of them");
}

/// Member 0 leaves, and one of its entries for member 2 is still missing there. It stays a member for member 2 until that
/// entry is here, though its `Leave` came long before. Red with the `Leave` linked like any entry.
#[test]
fn a_leave_waits_for_what_is_missing_before_it() {
    let mut s = sim(9630, 3);
    lose(&mut s, 60);
    s.run(3_000);
    let _ = leave(&mut s, 0);
    run_on(&mut s, 2_000);
    let zero = s.keys.key(0);
    assert!(!Agreement::present(&s.nodes[1]).contains(&zero), "member 1 has all of it");
    assert!(Agreement::present(&s.nodes[2]).contains(&zero), "it left with an action still to come");
    assert!(s.final_frame(2) <= stamp_of(&s, 0, 60));
    s.drop_if = None;
    run_on(&mut s, 7_000);
    assert!(!Agreement::present(&s.nodes[2]).contains(&zero));
    let left = Frame(4 * 60);
    assert_eq!(served(&s, 2, 0, left)[..21], meant(&s, 3, left)[..21]);
    settled_near_the_present(&s, 2);
}

/// Where everybody gets everything, going past gaps changes nothing in the end: what is lost on the way comes, nothing stays
/// passed over, and all serve the same as without it.
#[test]
fn with_everything_sent_it_is_as_without() {
    let run = |on: bool| {
        let mut s = Sim::with(3, 9640, |c| (c.state_every, c.parts_only) = (18, on));
        s.every_ms = vec![40; 3];
        s.run(1_000);
        s.loss = Some((2, 330));
        for t in 11..60 {
            s.run(100 * t);
            assert!(on || s.nodes[2].passed_over() == (0, 0), "switched off, and it passes something over");
        }
        s.loss = None;
        s.every_ms = vec![0; 3];
        s.run(16_000);
        assert_eq!(s.nodes[2].passed_over(), (0, 0));
        settled_near_the_present(&s, 2);
        let made: usize = s.submitted.iter().map(Vec::len).sum();
        assert_eq!(s.assert_same_final_log(), made);
        (0..present(&s).0).flat_map(|f| s.nodes[2].entries_at(Frame(f)).unwrap().to_vec()).collect::<Vec<_>>()
    };
    let (on, off) = (run(true), run(false));
    assert!(on == off, "{} entries against {}", on.len(), off.len());
}

/// Members 0 and 1 have done something every 40 ms for ten seconds, nothing of which was for member 2, who comes to them now. The limit for each is 50 a second.
fn comes_to_two(seed: u64) -> Sim {
    let mut s = sim_with(seed, 1_000_000, |c| {
        (c.entries_per_frame, c.extra_per_s, c.min_rate_per_s, c.min_burst) = (0, 50, 50, 40);
    });
    let two = s.keys.key(2);
    s.nodes[1].goes_for_test = Some(Box::new(move |e, m| *m != two || e.entry.seq == 1));
    s.run(10_000);
    s
}

/// Member 2 asks member 0 for what both did, as [`pe_replica`] does it: ten times a second for all that neither is here nor waits. The first and the last of each to be here, in ms since then.
fn asks_for_both(s: &mut Sim) -> [(i64, i64); 2] {
    let last = [0, 1].map(|i| s.submitted_at[i].len() as u64);
    let chains = [0, 1].map(|i| chain_of(s, i));
    let giver = s.keys.key(0);
    let all = |i: usize| (2..=last[i]).map(move |seq| ActAt { author: chains[i].author, chain: chains[i].chain, seq });
    let from = s.now / MS;
    let mut here: [Vec<i64>; 2] = Default::default();
    for t in (0..30_000).step_by(100) {
        for (i, here) in here.iter_mut().enumerate() {
            let missing: Vec<ActAt> = all(i).filter(|a| !s.nodes[2].has_act(a)).collect();
            here.resize(all(i).count() - missing.len(), t);
            let waits = Carries::waiting(&s.nodes[2], &missing);
            let mut ask = missing.into_iter().filter(|a| !waits.contains(a)).peekable();
            while let Some(first) = ask.next() {
                let mut to = first.seq;
                while ask.next_if(|a| a.seq == to + 1).is_some() {
                    to += 1;
                }
                Carries::fetch_acts(&mut s.nodes[2], giver, first, to);
            }
        }
        if (0..2).all(|i| here[i].len() == all(i).count()) {
            break;
        }
        s.run(from + t + 100);
    }
    here.map(|h| (h[0], *h.last().expect("some came")))
}

/// (`1343p4`: whoever came to two players saw the second stand still for 5 s) What the second did begins to come before all that the first did is in. Red with nothing known of what waits for the limit: then what the first did is
/// sent again and again, and nothing is left of what whoever gives it may send.
#[test]
fn what_two_did_comes_side_by_side() {
    let mut s = comes_to_two(4_180);
    // As over a real link what is asked for first is answered first: with delays that vary the second ask is now and then there before the first, and its answer takes what may be sent.
    s.delay.fill((20, 20));
    let [first, second] = asks_for_both(&mut s);
    println!("the first {first:?}, the second {second:?}");
    assert!(first.1 > 3_000, "nothing waits for the limit: it tests nothing");
    assert!(
        second.0 < first.1 / 2,
        "the second's begin after {} ms, the first's are through after {}",
        second.0,
        first.1
    );
    settled_near_the_present(&s, 2);
}

/// What somebody asks for on coming to two players is there as fast as it can be sent, and not at the rate at which each may act. No more than was asked for, nor than each may have made in that time: whoever does more has no more let in. Red with it
/// let in at the ordinary rate.
#[test]
fn what_is_asked_for_on_coming_is_there_at_once() {
    let takes = |most: u64, from: u64| {
        let mut s = comes_to_two(4_190);
        let now = present(&s);
        for i in 0..2 {
            let of = s.keys.key(i);
            Carries::let_in_soon(&mut s.nodes[2], &of, most, (Frame(from), now));
        }
        let [first, second] = asks_for_both(&mut s);
        println!("at most {most} from {from} on: the first {first:?}, the second {second:?}");
        settled_near_the_present(&s, 2);
        first.1.max(second.1)
    };
    let (all, none) = (takes(1_000, 0), takes(0, 0));
    assert!(none > 3_000, "nothing waits for the limit: it tests nothing");
    assert!(all < 2_500, "it takes {all} ms");
    // 50 of 250 were asked for, or half a second of ten.
    let (few, late) = (takes(50, 0), takes(1_000, 570));
    assert!(few > none / 2 && late > none / 2, "more is let in than was asked for ({few} ms) or made ({late} ms)");
}

/// What came and found no room isn't taken for passed over: it is asked for by its place, and nothing settles until it is
/// here.
#[test]
fn what_found_no_room_is_asked_for_again() {
    let mut s = sim(9650, 5);
    s.run(3_000);
    let key = chain_of(&s, 0);
    lose(&mut s, 33);
    s.nodes[2].lose_for_test(key, 33);
    s.nodes[2].lose_for_test(key, 35);
    assert_eq!(s.nodes[2].passed_over().1, 1, "35 is here");
    let h = s.final_frame(2);
    run_on(&mut s, 1_000);
    assert!(s.final_frame(2).0 <= h.0 + 30, "it settles with something of the author's still to come");
    s.drop_if = None;
    run_on(&mut s, 5_000);
    assert_eq!(s.nodes[2].passed_over().1, 0);
    assert!(served(&s, 2, 0, present(&s)).contains(&33));
    settled_near_the_present(&s, 2);
}

/// (Case 29, @provenance-eng) What had settled for member 2 went back, for a good reason. Now somebody answers with what member 0 did elsewhere since then, part of it from before the oldest state
/// that the replica still has. That part stays aside, and the rest goes in. It goes in after a
/// quarter of a minute if the actions of two differ then, since somebody else has it in; not if all has settled again without it, if that only takes its time, or if this player
/// has another world by then. Red with all of it let in: the replica can't step that again, and this player's world counts as wrong; and
/// with it never let in: then nothing settles any more; and red with it let in by the time alone, or in another world.
#[test]
fn what_is_older_than_every_state_stays_aside_after_settling_went_back() {
    [Then::SettlesAgain, Then::TakesItsTime, Then::Differs, Then::IsAnotherWorld].into_iter().for_each(old_after);
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    SettlesAgain,
    TakesItsTime,
    Differs,
    IsAnotherWorld,
}

fn old_after(then: Then) {
    use pe_seams::holding::HoldsBack;
    use pe_seams::statement::Heard;
    let mut s = Sim::with(3, 9666, parts);
    s.every_ms = vec![0; 3];
    let [zero, one, two] = [0, 1, 2].map(|i| s.keys.key(i));
    // The first and the last are for everybody.
    s.nodes[0].goes_for_test = Some(Box::new(move |e, m| *m != two || matches!(e.entry.seq, 1 | 13)));
    s.run(1_000);
    let mut stamps = vec![Frame(0)];
    for _ in 1..=13 {
        let now = present(&s);
        let places = vec![Before { place: 3, last: 0 }];
        let e = s.builders[0].next_at(Class::Input, now, Bytes::from_static(b"act"), places);
        stamps.push(s.nodes[0].submit(e).expect("its own").entry.stamp);
        run_on(&mut s, 100);
    }
    run_on(&mut s, 500);
    let key = chain_of(&s, 0);
    let at = |seq| ActAt { author: zero, chain: key.chain, seq };
    s.nodes[2].has_settled(stamps[10]);
    EntrySource::keep_from(&mut s.nodes[2], stamps[6]);
    s.nodes[2].reopen_from(Frame(1));
    assert!(s.nodes[2].parts_settled().is_none_or(|f| f <= stamps[2]), "it tests nothing");
    let _ = s.nodes[2].take_changed_from();
    s.nodes[2].fetch_acts(one, at(3), 9);
    run_on(&mut s, 500);
    assert!((3..=9).all(|q| s.nodes[2].has_act(&at(q))), "it didn't come: it tests nothing");
    assert_eq!(s.nodes[2].take_changed_from(), Some(stamps[6]));
    let mut now = served(&s, 2, 0, present(&s));
    now.retain(|q| *q > 1);
    assert_eq!(now, [6, 7, 8, 9, 13]);
    let kept = pe_seams::statement::Stating::take_kept_aside(&mut s.nodes[2]);
    assert!(matches!(&kept[..], [k] if k.acts == 3 && k.stamped == [stamps[3], stamps[5]]), "{kept:?}");

    let look = |s: &mut Sim| {
        let _ = s.nodes[2].settle_parts(&super::stating::Everywhere);
        s.nodes[2].take_changed_from()
    };
    if matches!(then, Then::Differs | Then::IsAnotherWorld) {
        // Both state the same but for the actions.
        let frame = present(&s).0 / 18 * 18 - 18;
        for i in [1, 2] {
            let mut stated = super::stating::fine(&s, i, frame);
            let other = stated.with.iter_mut().find(|w| w.member == if i == 1 { two } else { one });
            other.expect("they are stated").acts = pe_seams::Hash([i as u8; 32]).into();
            assert!(s.nodes[i].state(stated, Heard::default()), "it can't state {frame}");
        }
    }
    run_on(&mut s, 5_000);
    assert_eq!(look(&mut s), None, "{then:?}: too early");
    match then {
        Then::SettlesAgain => s.nodes[2].has_settled(stamps[10]),
        Then::IsAnotherWorld => s.nodes[2].take_in(&[], &[], Some(stamps[12])),
        _ => {}
    }
    let _ = look(&mut s);
    run_on(&mut s, 11_000);
    let unlike = pe_seams::statement::Stating::unlike(&s.nodes[2], present(&s));
    let differs = matches!(then, Then::Differs | Then::IsAnotherWorld);
    assert_eq!(unlike.iter().any(|u| u.acts), differs, "{then:?}: {unlike:?}, it tests nothing");
    assert_eq!(look(&mut s), (then == Then::Differs).then_some(stamps[3]), "{then:?}");
}

/// (Case 27; @engine-architect, @chunks-reviewer) Member 2 asks member 1 for what member 0 did elsewhere, part of it from before the last settled frame. That part is kept, however
/// often it comes and whoever sends it: it isn't served, no frame changes, and its places go on counting as passed over. What is from after that goes in as ever. And so does what
/// a silent author did after the last frame at which their statement fitted: nobody knows yet how far their part goes. Whoever steps these frames again reads the same as was stepped. Red with all of it taken in,
/// with somebody who isn't heard for a moment treated as gone, with somebody silent treated as anybody, and with the last one kept before one that went in taken for one
/// of the path (a re-run would step it, and come out otherwise than what had settled), and with nothing taken in again once settling went back.
#[test]
fn what_was_for_others_changes_nothing_once_it_has_settled() {
    use pe_seams::holding::HoldsBack;
    let mut s = Sim::with(3, 9663, parts);
    s.every_ms = vec![0; 3];
    let [zero, one, two] = [0, 1, 2].map(|i| s.keys.key(i));
    // The first and the last are for everybody.
    s.nodes[0].goes_for_test = Some(Box::new(move |e, m| *m != two || matches!(e.entry.seq, 1 | 13)));
    s.run(1_000);
    let mut stamps = vec![Frame(0)];
    for _ in 1..=13 {
        let now = present(&s);
        let places = vec![Before { place: 3, last: 0 }];
        let e = s.builders[0].next_at(Class::Input, now, Bytes::from_static(b"act"), places);
        stamps.push(s.nodes[0].submit(e).expect("its own").entry.stamp);
        run_on(&mut s, 100);
    }
    run_on(&mut s, 500);
    let key = chain_of(&s, 0);
    let at = |seq| ActAt { author: zero, chain: key.chain, seq };
    assert_eq!((s.nodes[2].voided_on(&key.chain, 1, 13), served(&s, 2, 0, present(&s))), (11, vec![1, 13]));
    s.nodes[2].has_settled(stamps[7]);
    let _ = s.nodes[2].take_changed_from();
    for again in [false, true] {
        s.nodes[2].fetch_acts(one, at(3), 9);
        run_on(&mut s, 500);
        assert!((3..=9).all(|q| s.nodes[2].has_act(&at(q))), "nothing of it is asked for again");
        let acts: Vec<ActAt> = (3..=9).map(at).collect();
        assert!(!s.nodes[2].take_over(&one, &acts), "it isn't held back");
        assert_eq!(s.nodes[2].take_changed_from(), (!again).then_some(stamps[7]));
        assert_eq!(served(&s, 2, 0, present(&s)), [1, 7, 8, 9, 13]);
        assert_eq!(s.nodes[2].voided_on(&key.chain, 2, 9), 4, "the others count as passed over");
        let read = pe_seams::ChainRead { chain: key.chain, author: zero, after: 0, holes: Vec::new() };
        let read = EntrySource::entries_past_from(&s.nodes[2], &[read], present(&s)).expect("a read from");
        let read: Vec<u64> = read.iter().filter(|p| p.0 == zero).map(|p| p.2).collect();
        assert_eq!(read, [1, 7, 8, 9, 13], "what a re-run steps");
        assert_eq!(s.nodes[2].path_at(&key, 6), pe_seams::PathAt::Unknown);
    }
    let kept = pe_seams::statement::Stating::take_kept_aside(&mut s.nodes[2]);
    assert!(matches!(&kept[..], [k] if (k.author, k.sent_by, k.acts) == (zero, one, 4)), "{kept:?}");
    assert_eq!((kept[0].stamped, kept[0].settled), ([stamps[3], stamps[6]], stamps[7]));
    // From its author, too.
    s.nodes[0].send_late(&key, 10, two);
    s.nodes[0].send_late(&key, 2, two);
    run_on(&mut s, 500);
    assert_eq!(s.nodes[2].take_changed_from(), Some(stamps[10]));
    assert_eq!(served(&s, 2, 0, present(&s)), [1, 7, 8, 9, 10, 13]);
    settled_near_the_present(&s, 2);

    // Its author wasn't heard for two seconds, as after one long tick here. Nothing has settled without them.
    s.nodes[2].has_settled(stamps[13]);
    s.absent[0] = true;
    run_on(&mut s, 2_000);
    s.nodes[2].fetch_acts(one, at(11), 11);
    run_on(&mut s, 500);
    assert!(s.nodes[2].has_act(&at(11)));
    assert_eq!(s.nodes[2].take_changed_from(), None);
    // The others go on without them, and what they did last was after that: the state that all had last is from before what is stamped with its frame.
    s.nodes[2].others_go_on_without(zero, stamps[12]);
    s.nodes[2].fetch_acts(one, at(12), 12);
    run_on(&mut s, 500);
    assert_eq!(s.nodes[2].take_changed_from(), Some(stamps[12]));
    assert_eq!(served(&s, 2, 0, present(&s)), [1, 7, 8, 9, 10, 12, 13]);

    // What had settled has to settle again: what was kept since then goes in, though nobody sends it any more, and what is from before that stays aside.
    s.nodes[2].reopen_from(stamps[6]);
    let settled = s.nodes[2].parts_settled().unwrap_or_default();
    let first = (2..=6).find(|q| stamps[*q] >= settled).expect("the last kept one at least");
    assert!(first > 2, "{settled:?}: all of it goes in, so it tests nothing");
    assert_eq!(s.nodes[2].take_changed_from(), Some(stamps[first]));
    let now: Vec<u64> = [1].into_iter().chain(first as u64..=13).collect();
    assert_eq!(served(&s, 2, 0, present(&s)), now);
}

/// (Case 4, 709, 718 and 721, @provenance-eng) What member 0 did elsewhere came to member 2 only once it had settled, so it was put aside. Then member 2's world is put together with somebody's as of a frame, and what
/// had settled goes back to the last frame that is stated before that. What was put aside from after the world's start goes in. What is from before it stays aside, also what is from after that stated frame: its
/// places go on counting as passed over, and nothing reads as missing from before the start. Red with all of it let in that is from after the stated frame.
#[test]
fn what_is_from_before_a_world_s_start_stays_aside_when_settling_goes_back() {
    use pe_seams::holding::HoldsBack;
    let mut s = Sim::with(3, 9667, parts);
    s.every_ms = vec![0; 3];
    let [zero, one, two] = [0, 1, 2].map(|i| s.keys.key(i));
    // The first and the last are for everybody.
    s.nodes[0].goes_for_test = Some(Box::new(move |e, m| *m != two || matches!(e.entry.seq, 1 | 13)));
    s.run(1_000);
    let mut stamps = vec![Frame(0)];
    for _ in 1..=13 {
        let now = present(&s);
        let places = vec![Before { place: 3, last: 0 }];
        let e = s.builders[0].next_at(Class::Input, now, Bytes::from_static(b"act"), places);
        stamps.push(s.nodes[0].submit(e).expect("its own").entry.stamp);
        run_on(&mut s, 100);
    }
    run_on(&mut s, 500);
    let key = chain_of(&s, 0);
    let at = |seq| ActAt { author: zero, chain: key.chain, seq };
    s.nodes[2].has_settled(stamps[11]);
    s.nodes[2].fetch_acts(one, at(3), 9);
    run_on(&mut s, 500);
    assert!((3..=9).all(|q| s.nodes[2].has_act(&at(q))), "it didn't come: it tests nothing");
    assert_eq!(served(&s, 2, 0, present(&s)), [1, 13], "it has settled without them");

    // The world begins right at one of them, with another one between the last stated frame and that.
    let stated = |f: Frame| Frame(f.0 / 18 * 18);
    let first = (5..=8).find(|q| stated(stamps[*q]) <= stamps[*q - 1]).expect("they are closer than the statements");
    let start = stamps[first];
    s.nodes[2].take_in(&[], &[], Some(start));
    let _ = s.nodes[2].take_changed_from();
    s.nodes[2].reopen_from(start.next());
    let settled = s.nodes[2].parts_settled().unwrap_or_default();
    assert!(settled <= stamps[first - 1], "{settled:?}: it tests nothing");
    assert_eq!(s.nodes[2].take_changed_from(), Some(start));
    let now: Vec<u64> = [1].into_iter().chain(first as u64..=9).chain([13]).collect();
    assert_eq!(served(&s, 2, 0, present(&s)), now);
    let before = first as u64 - 1;
    assert_eq!(s.nodes[2].voided_on(&key.chain, 1, before), before - 1, "they count as passed over");
    let heads = s.nodes[2].holds_below(start).heads;
    let head = heads.iter().find(|h| h.chain == key.chain).expect("the first is here");
    assert_eq!(head.seq, 1);
    let read = pe_seams::ChainRead { chain: key.chain, author: zero, after: head.seq, holes: Vec::new() };
    assert_eq!(EntrySource::entries_past_from(&s.nodes[2], &[read], start), Some(vec![]), "nothing is missing");
}

/// (Case 27 on form 14; @engine-architect) Member 0 was too slow, so its part of the world ended, and it is back in the world of the others. What it did elsewhere after that end comes only now, and
/// all that has settled without it stays, whether it is heard right now or not. What is from after the last settled frame goes in as ever. Red with what somebody did after their end let in:
/// then everybody has to settle again for each action of it.
#[test]
fn what_somebody_did_after_the_end_of_their_part_reopens_nothing() {
    use pe_seams::statement::{Ends, Gap};
    for silent in [false, true] {
        let mut s = Sim::with(3, 9664, parts);
        s.every_ms = vec![0; 3];
        let [zero, one, two] = [0, 1, 2].map(|i| s.keys.key(i));
        // The first and the last are for everybody.
        s.nodes[0].goes_for_test = Some(Box::new(move |e, m| *m != two || matches!(e.entry.seq, 1 | 13)));
        s.run(1_000);
        let mut stamps = vec![Frame(0)];
        for _ in 1..=13 {
            let now = present(&s);
            let places = vec![Before { place: 3, last: 0 }];
            let e = s.builders[0].next_at(Class::Input, now, Bytes::from_static(b"act"), places);
            stamps.push(s.nodes[0].submit(e).expect("its own").entry.stamp);
            run_on(&mut s, 100);
        }
        run_on(&mut s, 500);
        let key = chain_of(&s, 0);
        let at = |seq| ActAt { author: zero, chain: key.chain, seq };
        assert_eq!(served(&s, 2, 0, present(&s)), [1, 13]);
        let gap = Gap { begun: stamps[9], last: stamps[4], again: Some(stamps[12]) };
        s.nodes[2].set_ends([(zero, gap)].into_iter().collect::<Ends>());
        s.nodes[2].has_settled(stamps[10]);
        if silent {
            s.nodes[2].others_go_on_without(zero, stamps[3]);
        }
        let _ = s.nodes[2].take_changed_from();
        // From its own part, from after that, and from after the last settled frame.
        for (first, last, changed, now) in [(5, 9, None, vec![1, 13]), (10, 11, Some(stamps[10]), vec![1, 10, 11, 13])]
        {
            s.nodes[2].fetch_acts(one, at(first), last);
            run_on(&mut s, 500);
            assert!((first..=last).all(|q| s.nodes[2].has_act(&at(q))), "it didn't come: it tests nothing");
            assert_eq!(s.nodes[2].take_changed_from(), changed, "{first}, silent {silent}");
            assert_eq!(served(&s, 2, 0, present(&s)), now, "{first}, silent {silent}");
        }
        let kept = pe_seams::statement::Stating::take_kept_aside(&mut s.nodes[2]);
        assert!(matches!(&kept[..], [k] if (k.author, k.acts) == (zero, 5)), "{kept:?}");
    }
}

/// (Case 45, @chunks-reviewer) Member 0 fell silent, and member 2 has settled on without it. It leaves and is let in again, and nobody hears it while it loads. Member 2's world doesn't have it yet that it left, so it
/// knows of no end. An action of the visit before that comes only now goes in, for how far that visit goes isn't known yet. Red with the beginning of this visit kept as the frame up to which all of theirs is known.
#[test]
fn what_somebody_did_before_they_were_let_in_again_still_goes_in() {
    use pe_seams::Stating;
    let mut s = Sim::with(3, 9664, parts);
    s.every_ms = vec![0; 3];
    let [zero, one, two] = [0, 1, 2].map(|i| s.keys.key(i));
    // The first and the last are for everybody, and that it leaves.
    s.nodes[0].goes_for_test = Some(Box::new(move |e, m| *m != two || e.entry.seq == 1 || e.entry.seq >= 13));
    s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, true));
    s.run(1_000);
    let mut stamps = vec![Frame(0)];
    for _ in 1..=13 {
        let now = present(&s);
        let places = vec![Before { place: 3, last: 0 }];
        let e = s.builders[0].next_at(Class::Input, now, Bytes::from_static(b"act"), places);
        stamps.push(s.nodes[0].submit(e).expect("its own").entry.stamp);
        run_on(&mut s, 100);
    }
    run_on(&mut s, 500);
    let key = chain_of(&s, 0);
    let at = |seq| ActAt { author: zero, chain: key.chain, seq };
    s.nodes[2].has_settled(stamps[10]);
    s.nodes[2].others_go_on_without(zero, stamps[3]);
    let _ = leave(&mut s, 0);
    run_on(&mut s, 1_500);
    assert!(!Agreement::present(&s.nodes[2]).contains(&zero), "it is gone");
    s.absent[0] = true;
    let _ = admit(&mut s, 1, 0, 1);
    let again = *s.submitted_at[1].last().expect("the admit");
    run_on(&mut s, 3_500);
    let silent =
        |s: &Sim| s.nodes[2].silent(&super::stating::Everywhere).iter().map(|x| (x.who, x.from())).collect::<Vec<_>>();
    assert_eq!(silent(&s), [(zero, again)]);
    s.nodes[2].settle_parts(&super::stating::Everywhere);
    assert_eq!(silent(&s), [(zero, again)]);
    let _ = s.nodes[2].take_changed_from();
    s.nodes[2].fetch_acts(one, at(5), 9);
    run_on(&mut s, 500);
    assert!((5..=9).all(|q| s.nodes[2].has_act(&at(q))), "it didn't come: it tests nothing");
    assert_eq!(s.nodes[2].take_changed_from(), Some(stamps[5]));
}

/// (Case 4, 727) What member 0 did last was for others than member 2, as its numbers say. What member 2 says of its world names that, up to the last place, beside the last thing it really has; member 1, who has
/// all of it, names nothing. Red without it: then a third player takes the two for two sides, and joins only one of them.
#[test]
fn what_was_for_others_at_the_end_of_a_chain_is_said_with_what_a_world_holds() {
    use pe_seams::holding::HoldsBack;
    let mut s = Sim::with(3, 9671, parts);
    s.every_ms = vec![0; 3];
    let two = s.keys.key(2);
    s.nodes[0].goes_for_test = Some(Box::new(move |e, m| *m != two || e.entry.seq == 1));
    s.run(1_000);
    let mut stamps = vec![Frame(0)];
    for _ in 1..=7 {
        let now = present(&s);
        let places = vec![Before { place: 3, last: 0 }];
        let e = s.builders[0].next_at(Class::Input, now, Bytes::from_static(b"act"), places);
        stamps.push(s.nodes[0].submit(e).expect("its own").entry.stamp);
        run_on(&mut s, 100);
    }
    run_on(&mut s, 1_000);
    let key = chain_of(&s, 0);
    assert_eq!((served(&s, 2, 0, present(&s)), s.nodes[2].linked_seq(&key)), (vec![1], 7), "it tests nothing");
    let said = |i: usize, below: Option<Frame>| {
        let n = &s.nodes[i];
        let holds = below.map_or_else(|| HoldsBack::holds(n).expect("nobody is apart"), |f| n.holds_below(f));
        let head = holds.heads.iter().find(|h| h.chain == key.chain).expect("the first is here").seq;
        (head, holds.passed.iter().find(|(c, _)| *c == key.chain).map(|(_, to)| *to))
    };
    assert_eq!((said(2, None), said(1, None)), ((1, Some(7)), (7, None)));
    assert_eq!((said(2, Some(stamps[4])), said(1, Some(stamps[4]))), ((1, Some(7)), (3, None)));
}

/// (Case 45) For two seconds member 0 does nothing that is for member 2. For member 2 the first thing after what it had before that is what came once that was over, whether it is in memory or on disk, and of what is
/// only for others there is nothing. Red with the stamp of the slot where such a stretch ends: that is the one from before it, and a return took those two seconds, or minutes, for the time apart.
#[test]
fn what_was_for_others_only_has_no_stamp() {
    use pe_seams::holding::HoldsBack;
    for on_disk in [false, true] {
        let mut s = sim_with(9672, 1, |c| c.keep_s = if on_disk { 1.0 } else { c.keep_s });
        let log = || {
            let dir = std::path::Path::new("spill");
            crate::spill::Spill::create(crate::store::SimFs::new(), dir, crate::spill::DEFAULT_CAP_BYTES).unwrap()
        };
        let nodes = std::mem::take(&mut s.nodes);
        s.nodes = nodes.into_iter().map(|n| n.with_spill(Box::new(log()))).collect();
        let two = s.keys.key(2);
        let others = |seq: u64| (51..=100).contains(&seq) || seq > 200;
        s.nodes[0].goes_for_test = Some(Box::new(move |e, m| *m != two || !others(e.entry.seq)));
        s.run(if on_disk { 16_000 } else { 9_000 });
        let (n, key) = (&s.nodes[2], chain_of(&s, 0));
        assert_eq!(n.chain_floor(&key) > 101, on_disk, "it tests nothing");
        let from = |seq: u64| n.stamp_from(&key.chain, seq);
        let at = |seq: u64| Some(stamp_of(&s, 0, seq));
        assert_eq!([49, 50, 101, 150].map(from), [49, 50, 101, 150].map(at), "on disk: {on_disk}");
        assert_eq!([51, 75, 100].map(from), [at(101); 3], "on disk: {on_disk}");
        assert_eq!([201, 210].map(from), [None; 2], "on disk: {on_disk}");
    }
}

/// (@engine-architect) Member 0 does one last thing after the end of its part and is gone. Member 2 hears of it from member 1 only once all has settled without it, and knows of no later number.
/// It is kept, and nothing changes; if what had settled has to settle again, it goes in. What is from after the last settled frame goes in at once. Red with it linked as the next of its chain.
#[test]
fn the_last_that_somebody_did_after_their_end_reopens_nothing() {
    use pe_seams::statement::{Ends, Gap};
    // Right after what member 2 has, and with one in between that it hasn't.
    for (last, late) in [(2, true), (3, true), (3, false)] {
        let mut s = Sim::with(3, 9665, parts);
        s.every_ms = vec![0; 3];
        let [zero, one, two] = [0, 1, 2].map(|i| s.keys.key(i));
        s.nodes[0].goes_for_test = Some(Box::new(move |e, m| *m != two || e.entry.seq == 1));
        s.run(1_000);
        let mut stamps = vec![Frame(0)];
        for seq in 1..=last {
            if seq == 2 {
                run_on(&mut s, 1_000);
                // Whatever it says of its numbers from here on doesn't get to member 2, nor by member 1.
                s.drop_if = Some(Box::new(move |from, to, w| {
                    let says = match w {
                        Wire::Numbered { author, .. } => *author == zero,
                        Wire::Counts(c) => c.author == zero,
                        Wire::Heads(h) => h.author == zero,
                        _ => false,
                    };
                    to == 2 && (from == 0 || says)
                }));
            }
            let now = present(&s);
            let places = vec![Before { place: 3, last: 0 }];
            let e = s.builders[0].next_at(Class::Input, now, Bytes::from_static(b"act"), places);
            stamps.push(s.nodes[0].submit(e).expect("its own").entry.stamp);
            run_on(&mut s, 100);
        }
        let key = chain_of(&s, 0);
        let at = |seq| ActAt { author: zero, chain: key.chain, seq };
        assert_eq!(s.nodes[2].linked_seq(&key), 1, "it knows of a later one: it tests nothing");
        let end = Gap { begun: stamps[1], last: stamps[1], again: None };
        s.nodes[2].set_ends([(zero, end)].into_iter().collect::<Ends>());
        let stamp = stamps[last as usize];
        s.nodes[2].has_settled(if late { Frame(stamp.0 + 1) } else { stamp });
        let _ = s.nodes[2].take_changed_from();
        for _ in 0..2 {
            s.nodes[2].fetch_acts(one, at(last), last);
            run_on(&mut s, 500);
        }
        assert!(s.nodes[2].has_act(&at(last)), "it didn't come: it tests nothing");
        let changed = s.nodes[2].take_changed_from();
        let now = served(&s, 2, 0, present(&s));
        if late {
            assert_eq!((changed, now), (None, vec![1]), "{last}");
            s.nodes[2].reopen_from(stamps[1]);
            assert_eq!(s.nodes[2].take_changed_from(), Some(stamp), "{last}");
            assert_eq!(served(&s, 2, 0, present(&s)), [1, last], "{last}");
        } else {
            assert_eq!((changed, now), (Some(stamp), vec![1, last]), "{last}");
        }
    }
}

/// (@provenance-eng, @engine-architect) Somebody comes in with a world whose giver never got what another player did elsewhere before that: they weren't there. The newcomer asks for all from
/// before their admission by its place, and gets that too. If it names where it acts, nothing is missing for that: it comes with the place. Red with it
/// told of like any from below the base: then the whole world of before is asked for, nobody has it, and whoever comes begins anew each time. One that
/// names no place is told of as ever. If its author is there, they say that it was for somebody else, and it doesn't come at all. If they can't say, since their game didn't begin that chain, it comes.
#[test]
fn whoever_comes_in_misses_nothing_that_was_done_elsewhere_before() {
    let named = vec![Before { place: 3, last: 0 }];
    for (places, cant) in [(named.clone(), false), (named, true), (vec![], false)] {
        let mut s = Sim::build(4, 3, 9661, |_, c| parts(c));
        let two = s.keys.key(2);
        // The giver wasn't there.
        s.nodes[0].goes_for_test = Some(Box::new(move |e, m| e.entry.places.is_empty() || *m == two));
        s.every_ms = vec![0; 4];
        s.run(2_000);
        let act = |s: &mut Sim, places: &[Before]| {
            let now = present(s);
            let e = s.builders[0].next_at(Class::Input, now, Bytes::from_static(b"act"), places.to_vec());
            let e = s.nodes[0].submit(e).expect("its own");
            (e.id(), e.entry.stamp, ActAt { author: e.entry.author, chain: e.entry.chain, seq: e.entry.seq })
        };
        // The first of a chain goes to everybody. It is in the world that the newcomer is given.
        let (id, _, first) = act(&mut s, &[]);
        run_on(&mut s, 200);
        let head = pe_seams::ChainHead { chain: first.chain, author: first.author, seq: first.seq, entry: id };
        let (_, stamp, elsewhere) = act(&mut s, &places);
        run_on(&mut s, 400);
        let table = Agreement::present_table(&s.nodes[1]);
        let _ = admit(&mut s, 1, 3, 1);
        let admitted = present(&s);
        run_on(&mut s, 400);
        let base = Frame(admitted.0 - 5);
        assert!(stamp < base);
        let mut heads = super::admission::heads_below(&s, &[1, 2], base);
        heads.push(head);
        heads.sort_unstable_by_key(|h| h.chain);
        let mut cfg = s.base.clone();
        parts(&mut cfg);
        if cant {
            s.nodes[0].began_no_chain();
        }
        s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now));
        s.nodes[3].let_in(admitted);
        s.absent[3] = false;
        s.nodes[3].rebase(crate::JoinBase { frame: base, table, heads });
        let _ = (s.nodes[3].take_changed_from(), s.nodes[3].take_changed_before());
        run_on(&mut s, 400);
        // One from after the admission shows that something is missing before it.
        let (.., after) = act(&mut s, &[]);
        run_on(&mut s, 3_000);
        let comes = places.is_empty() || cant;
        assert!(s.nodes[3].has_act(&after), "it tests nothing");
        assert_eq!(s.nodes[3].has_act(&elsewhere), comes, "{places:?}, can't say: {cant}");
        let told = s.events[3].iter().any(|e| matches!(e, AgreeEvent::BelowBase { .. }));
        assert_eq!(told, places.is_empty(), "{places:?}");
        // It is told apart from what changes a step of theirs. Red with it told as any change: then they step all again from their start each time some of it comes.
        let changed = (s.nodes[3].take_changed_from(), s.nodes[3].take_changed_before());
        assert!(
            changed.0.is_some_and(|f| f >= base) && changed.1 == comes.then_some(stamp),
            "{changed:?}, not {base:?} and {stamp:?}"
        );
    }
}

/// (Case 27) Whoever gave a newcomer their start had known somebody far away only up to long before it. All that one did since is there within a few seconds, though it is minutes of it
/// for others. Red with it let in only as fast as anybody may act (23 s in case 27), during which the newcomer states nothing.
#[test]
fn whoever_comes_in_soon_has_all_that_was_done_far_away_for_long() {
    let mut s = Sim::build(4, 3, 9662, |_, c| parts(c));
    s.every_ms = vec![8, 0, 0, 0];
    s.run(20_000);
    let table = Agreement::present_table(&s.nodes[1]);
    let _ = admit(&mut s, 1, 3, 1);
    let admitted = present(&s);
    run_on(&mut s, 400);
    let base = Frame(admitted.0 - 5);
    let (zero, before) = (chain_of(&s, 0), s.submitted_at[0].iter().take_while(|f| **f < admitted).count() as u64);
    let mut heads = super::admission::heads_below(&s, &[1, 2], base);
    heads.extend(super::admission::heads_below(&s, &[0], Frame(stamp_of(&s, 0, 1).0 + 1)));
    heads.sort_unstable_by_key(|h| h.chain);
    let mut cfg = s.base.clone();
    parts(&mut cfg);
    s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now));
    s.nodes[3].let_in(admitted);
    s.absent[3] = false;
    s.nodes[3].rebase(crate::JoinBase { frame: base, table, heads });
    assert!(before > 2_000 && s.nodes[3].linked_seq(&zero) < 10, "it tests nothing");
    run_on(&mut s, 5_000);
    let has = s.nodes[3].linked_seq(&zero);
    assert!(has >= before, "{has} of {before}");
    settled_near_the_present(&s, 3);
}

/// (Case 26, @world-chunks, @engine-architect) Somebody joins, and whoever gave them the world was far from another player for long. They get what that one did for everybody, a change of rights, say, and of all
/// the rest nothing: not one action more after ten times as much of it. Red with all of it asked for.
#[test]
fn whoever_joins_gets_only_what_was_for_everybody() {
    let mut got = Vec::new();
    for many in [150, 1_500] {
        let mut s = Sim::build(4, 3, 9663, |_, c| parts(c));
        s.every_ms = vec![0; 4];
        let two = s.keys.key(2);
        s.nodes[0].goes_for_test = Some(Box::new(move |e, m| e.entry.places.is_empty() || *m == two));
        s.run(1_000);
        let act = |s: &mut Sim, places: &[Before]| {
            let now = present(s);
            let e = s.builders[0].next_at(Class::Input, now, Bytes::from_static(b"act"), places.to_vec());
            let e = s.nodes[0].submit(e).expect("its own");
            run_on(s, 10);
            e
        };
        let there = [Before { place: 3, last: 0 }];
        let first = act(&mut s, &[]);
        let mut last = 1;
        for n in 1..many {
            last = act(&mut s, if n == many / 2 { &[] } else { &there }).entry.seq;
        }
        run_on(&mut s, 300);
        let table = Agreement::present_table(&s.nodes[1]);
        let _ = admit(&mut s, 1, 3, 1);
        let admitted = present(&s);
        run_on(&mut s, 400);
        let base = Frame(admitted.0 - 5);
        let key = chain_of(&s, 0);
        let mut heads = super::admission::heads_below(&s, &[1, 2], base);
        // As far as the giver would know them if the one for everybody hadn't reached them either.
        heads.push(pe_seams::ChainHead { chain: key.chain, author: key.author, seq: 1, entry: first.id() });
        heads.sort_unstable_by_key(|h| h.chain);
        let mut cfg = s.base.clone();
        parts(&mut cfg);
        s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now));
        s.nodes[3].let_in(admitted);
        s.absent[3] = false;
        s.nodes[3].rebase(crate::JoinBase { frame: base, table, heads });
        assert_eq!(s.nodes[3].linked_seq(&key), 1);
        run_on(&mut s, 1_500);
        let at = |seq| ActAt { author: key.author, chain: key.chain, seq };
        let has: Vec<u64> = (2..=last).filter(|q| s.nodes[3].has_act(&at(*q))).collect();
        assert_eq!(s.nodes[3].linked_seq(&key), last, "{many}: all of it is linked or passed over");
        assert_eq!(has, [many as u64 / 2 + 1], "{many}: only what is for everybody");
        assert_eq!(s.nodes[3].voided_on(&key.chain, 1, last), last - 2);
        settled_near_the_present(&s, 3);
        got.push(has.len());
    }
    assert_eq!(got[0], got[1]);
}

/// Somebody comes in with a world from before their admission. What was done between the two has no number for them, and
/// they ask for it by its place; from their admission on they get only what concerns them. Red with every gap passed over:
/// they settle without what was done in between.
#[test]
fn whoever_comes_in_gets_all_from_their_world_to_their_admission() {
    let mut s = Sim::build(4, 3, 9660, |_, c| parts(c));
    s.every_ms = vec![40, 40, 40, 0];
    s.run(2_000);
    let three = s.keys.key(3);
    let table = Agreement::present_table(&s.nodes[1]);
    let _ = admit(&mut s, 1, 3, 1);
    let admitted = present(&s);
    send_each(&mut s, three, 5);
    run_on(&mut s, 400);
    let base = Frame(admitted.0 - 40);
    let heads = super::admission::heads_below(&s, &[0, 1, 2], base);
    let mut cfg = s.base.clone();
    parts(&mut cfg);
    s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now));
    s.nodes[3].let_in(admitted);
    s.absent[3] = false;
    s.nodes[3].rebase(crate::JoinBase { frame: base, table, heads });
    run_on(&mut s, 6_000);
    settled_near_the_present(&s, 3);
    let h = s.final_frame(3);
    let has = served(&s, 3, 0, h);
    let made = s.submitted_at[0].iter().take_while(|f| **f < h).count() as u64;
    for seq in 1..=made {
        let at = stamp_of(&s, 0, seq);
        if at >= base && (at < admitted || seq.is_multiple_of(5)) {
            assert!(has.contains(&seq), "lacks {seq}, stamped {at:?}; base {base:?}, admitted {admitted:?}");
        }
    }
    let late = has.iter().filter(|q| !q.is_multiple_of(5) && stamp_of(&s, 0, **q).0 > admitted.0 + 90).count();
    assert_eq!(late, 0, "from there on it is given only its own");
    assert_eq!(
        served(&s, 3, 1, h),
        served(&s, 0, 1, h).into_iter().filter(|q| stamp_of(&s, 1, *q) >= base).collect::<Vec<_>>()
    );
}

/// Member 3 leaves and is back within two seconds. Member 1 never heard how much they had done in the end, and hears from their new game before it could take them for gone. The leaving takes effect nonetheless, and
/// what member 1 does counts for the new game.
#[test]
fn whoever_is_back_before_their_leaving_was_whole_is_counted_for_anew() {
    let mut s = Sim::build(4, 3, 4160, |_, c| parts(c));
    s.every_ms = vec![40, 40, 40, 0];
    s.nodes.iter_mut().for_each(|n| pe_seams::Stating::go_on_without(n, true));
    run_on(&mut s, 3_000);
    comes_in(&mut s, 0);
    run_on(&mut s, 4_000);
    settled_near_the_present(&s, 3);
    let three = s.keys.key(3);
    s.drop_if = Some(Box::new(move |_, to, w| to == 1 && matches!(w, Wire::Counts(c) if c.author == three)));
    super::returns::protocol(&mut s, 3, Bytes::from_static(pe_seams::LEAVE));
    s.every_ms[3] = 0;
    run_on(&mut s, 400);
    s.absent[3] = true;
    run_on(&mut s, 500);
    s.drop_if = None;
    comes_in(&mut s, 1);
    run_on(&mut s, 8_000);
    for i in 0..3 {
        let who = s.keys.key(i);
        let (h, now) = (s.nodes[3].member_horizon(&who), present(&s));
        assert!(h.0 + 40 > now.0, "of member {i}'s all up to {h:?} counts at {now:?}");
    }
    (0..4).for_each(|i| settled_near_the_present(&s, i));
}

/// Member 0 does more than member 2 takes in at a time, so some of it always waits there. All that is taken in counts as here nonetheless.
#[test]
fn what_is_here_counts_while_more_of_it_waits() {
    let mut s = sim_with(4150, 1, |c| {
        (c.min_rate_per_s, c.min_burst, c.entries_per_frame, c.extra_per_s, c.burst_s) = (100, 10, 0, 0, 0.1);
    });
    let zero = s.keys.key(0);
    run_on(&mut s, 2_000);
    // 125 a second, where 100 are taken in.
    s.every_ms[0] = 8;
    let mut waited = 0;
    for _ in 0..100 {
        run_on(&mut s, 40);
        waited += u32::from(s.nodes[2].waits_here(&zero));
        let (key, here) = (chain_of(&s, 0), s.nodes[2].member_horizon(&zero));
        let last = s.nodes[2].linked_seq(&key);
        let last = stamp_of(&s, 0, last);
        // A count comes with every 10 Hz announcement at the least.
        assert!(
            here.0 + 40 > last.0,
            "up to {here:?} counts, up to {last:?} is here; {}",
            s.nodes[2].why_not_whole(&zero)
        );
    }
    assert!(waited > 50, "something waited {waited} times of 100");
}

/// Member 0 acts in every frame, and says some frames later to whom that goes, as in a game. Member 3 comes in while the two only hear each other by way of another, gets a link of their own later, and
/// messages are lost meanwhile. What member 3 lacks for good, if anything.
fn comes_in_over_a_bad_line(seed: u64) -> Option<String> {
    let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut s = Sim::build(4, 3, 7000 + seed, |_, c| parts(c));
    s.every_ms = vec![0, 40, 40, 0];
    s.nodes.iter_mut().for_each(|n| pe_seams::Stating::go_on_without(n, true));
    let games = r.range(1, 3);
    let (lag, short, before) = (r.range(2, 40) as u64, r.range(0, 60) as usize, r.range(1, 60) as u64);
    let (link_after, near_after, back) = (r.range(0, 5_000), r.range(-600, 4_000), r.range(0, 90) as u64);
    let loss = [0, 50, 300, 600][r.range(0, 4) as usize];
    let loss_for = r.range(500, 9_000);
    let named = r.range(0, 3) > 0;
    let (waits, slow, each) = (r.range(0, 1_500), r.range(0, 4) as u32, r.range(1, 4) as usize);
    // As much more than member 0 does as in a game: 255 a second, of 180.
    let slow = if slow == 0 { 0 } else { each as u32 * 85 };
    let what = format!(
        "seed {seed}: games {games}, lag {lag}, short {short}, before {before}, link after {link_after}, near after {near_after}, {back} frames back, loss {loss} for {loss_for}, named {named}, waits {waits}, slow {slow}, each {each}"
    );
    let three = s.keys.key(3);
    let mut said = 0usize;
    let mut near: Option<Frame> = None;
    let on = |s: &mut Sim, ms: i64, said: &mut usize, near: &mut Option<Frame>, near_at: i64| {
        let until = s.now / MS + ms;
        while s.now / MS < until {
            let now = present(s);
            if s.submitted_at[0].last().is_none_or(|f| *f < now) && now > Frame(0) {
                for _ in 0..each {
                    let seq = s.submitted[0].len() as u64 + 1;
                    let there =
                        if named && !seq.is_multiple_of(97) { vec![Before { place: 3, last: 0 }] } else { vec![] };
                    let e = s.builders[0].next_at(Class::Input, now, Bytes::from_static(b"act"), there);
                    let e = s.nodes[0].submit(e).expect("its own");
                    s.submitted[0].push(e.id());
                    s.submitted_at[0].push(now);
                }
            }
            if near.is_none() && s.now / MS >= near_at {
                *near = Some(Frame(now.0.saturating_sub(back)));
                *said = said.saturating_sub((back as usize + lag as usize) * each);
            }
            let upto = Frame(now.0.saturating_sub(lag));
            while let Some(f) = s.submitted_at[0].get(*said).copied().filter(|f| *f < upto) {
                let at = ActAt { author: s.keys.key(0), chain: s.builders[0].chain(), seq: *said as u64 + 1 };
                let mut to = vec![s.keys.key(1), s.keys.key(2)];
                if near.is_some_and(|n| f >= n) {
                    to.push(three);
                }
                s.nodes[0].send_act(&at, &to);
                *said += 1;
            }
            s.nodes[0].said_whom_below(upto);
            let t = s.now / MS;
            s.run(t + 8);
        }
    };
    on(&mut s, 3_000, &mut said, &mut near, i64::MAX);
    for game in 0..games as u32 {
        let t = s.now / MS;
        if game > 0 {
            super::returns::protocol(&mut s, 3, Bytes::from_static(pe_seams::LEAVE));
            s.every_ms[3] = 0;
            on(&mut s, 400, &mut said, &mut near, i64::MAX);
            s.absent[3] = true;
            let away = r.range(400, 3_000);
            on(&mut s, away, &mut said, &mut near, i64::MAX);
            near = None;
        }
        let _ = t;
        s.links_down.clear();
        let t = s.now / MS;
        s.links_down = vec![(0, 3, t, t + 400 + link_after), (3, 0, t, t + 400 + link_after)];
        s.loss = Some((3, loss));
        let few = |c: &mut NodeConfig| {
            if slow > 0 {
                (c.min_rate_per_s, c.min_burst, c.entries_per_frame, c.extra_per_s, c.burst_s) =
                    (slow, slow / 4, 0, 0, 0.2);
            }
        };
        let base = comes_in_from(&mut s, 3, game, before, short, few, |s| on(s, waits, &mut said, &mut near, i64::MAX));
        let _ = base;
        on(&mut s, loss_for, &mut said, &mut near, t + 400 + near_after);
        s.loss = None;
        on(&mut s, 12_000 - loss_for, &mut said, &mut near, t + 400 + near_after);
        let late = |s: &Sim| (0..3).any(|i| s.nodes[3].member_horizon(&s.keys.key(i)).0 + 200 < present(s).0);
        if late(&s) {
            // Slow is no fault here: what is there in the end counts.
            on(&mut s, 50_000, &mut said, &mut near, t + 400 + near_after);
        }
        let (zero, h) = (s.keys.key(0), s.final_frame(3));
        let of = [0, 1, 2].map(|i| s.nodes[3].member_horizon(&s.keys.key(i)));
        let held = pe_seams::holding::HoldsBack::held_back(&s.nodes[3]).iter().any(|h| h.again.is_some());
        if !held && of.iter().any(|f| f.0 + 200 < present(&s).0) {
            return Some(format!(
                "{what}: game {game}, settled {h:?} of {:?}, up to {of:?}; {}",
                present(&s),
                s.nodes[3].why_not_whole(&zero)
            ));
        }
    }
    None
}

/// Of these joins, those that lack something in the end, on four threads.
fn joins_that_lack_something(seeds: std::ops::Range<u64>) -> usize {
    let mine = |n: u64| seeds.clone().filter(move |i| i % 4 == n);
    let of = |n: u64| {
        let mine: Vec<u64> = mine(n).collect();
        std::thread::spawn(move || mine.into_iter().filter_map(comes_in_over_a_bad_line).collect::<Vec<_>>())
    };
    let all: Vec<_> = (0..4).map(of).collect();
    let bad: Vec<String> = all.into_iter().flat_map(|t| t.join().expect("no panic")).collect();
    bad.iter().for_each(|b| println!("{b}"));
    bad.len()
}

/// The two of the first thousand in which member 3 came back so soon that a leaving waited for good, and some more.
#[test]
fn whoever_comes_in_over_a_bad_line_lacks_nothing_for_good() {
    assert_eq!([614..615, 768..769, 0..24].map(joins_that_lack_something), [0; 3]);
}

/// As many of them as it takes to find what goes wrong in one of five hundred.
#[test]
#[ignore = "about a quarter of an hour"]
fn a_thousand_joins_over_a_bad_line() {
    assert_eq!(joins_that_lack_something(0..1_000), 0);
}

/// Others than those it was found with.
#[test]
#[ignore = "about half an hour"]
fn two_thousand_other_joins_over_a_bad_line() {
    assert_eq!(joins_that_lack_something(10_000..12_000), 0);
}

/// As [`whoever_is_back_before_their_leaving_was_whole_is_counted_for_anew`], and the last that member 3 did before they left is on its way to member 1 for longer than it takes them to come back. It counts there as for
/// everybody else, though their leaving took effect without it.
#[test]
fn what_somebody_did_before_they_left_counts_though_it_comes_after_their_next_game_began() {
    let mut s = Sim::build(4, 3, 4161, |_, c| parts(c));
    s.every_ms = vec![40, 40, 40, 0];
    s.nodes.iter_mut().for_each(|n| pe_seams::Stating::go_on_without(n, true));
    run_on(&mut s, 3_000);
    comes_in(&mut s, 0);
    run_on(&mut s, 4_000);
    let (three, key) = (s.keys.key(3), chain_of(&s, 3));
    let last = s.nodes[0].linked_seq(&key);
    // Everything of theirs, but for the leaving itself and who they are said to be.
    let late: Rc<std::cell::RefCell<BTreeMap<u64, SignedEntry>>> = Rc::default();
    let keeps = late.clone();
    s.drop_if = Some(Box::new(move |_, to, w| {
        let keep = |e: &SignedEntry| {
            let is_late = e.entry.author == three && e.entry.class == Class::Input && e.entry.seq > last;
            if is_late {
                keeps.borrow_mut().insert(e.entry.seq, e.clone());
            }
            is_late
        };
        to == 1
            && match w {
                Wire::Numbered { entries, .. } => entries.iter().filter(|(_, e)| keep(e)).count() > 0,
                Wire::Entries(es) => es.iter().filter(|e| keep(e)).count() > 0,
                Wire::Counts(c) => c.author == three,
                _ => false,
            }
    }));
    run_on(&mut s, 400);
    super::returns::protocol(&mut s, 3, Bytes::from_static(pe_seams::LEAVE));
    s.every_ms[3] = 0;
    run_on(&mut s, 400);
    s.absent[3] = true;
    run_on(&mut s, 300);
    s.drop_if = None;
    comes_in(&mut s, 1);
    run_on(&mut s, 600);
    let old: Vec<SignedEntry> = late.borrow().values().filter(|e| e.entry.chain == key.chain).cloned().collect();
    assert!(old.len() > 3, "only {} were on their way", old.len());
    assert!(s.nodes[1].linked_seq(&key) > last, "their leaving waits still");
    let missing = old.iter().filter(|e| !s.nodes[1].has_at(&key, e.entry.seq)).count();
    assert!(missing > 0, "all {} were there before the new game began", old.len());
    let bytes = Bytes::from(encode(&Wire::Entries(old.clone())));
    s.nodes[1].receive(s.keys.key(2), Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    run_on(&mut s, 8_000);
    (0..4).for_each(|i| settled_near_the_present(&s, i));
    let h = (0..3).map(|i| s.final_frame(i)).min().expect("three");
    assert_eq!(served(&s, 1, 3, h), served(&s, 0, 3, h));
    let there = served(&s, 1, 3, h);
    assert!(old.iter().all(|e| there.contains(&e.entry.seq)), "all that came late counts");
}

/// Member 3 is let in, and what member 2 does then concerns nobody. Member 2 leaves right after that, and is back within two seconds. What they did last nobody has but the game that ended, so it is given up as it is of
/// somebody who is gone: member 3 asks for it by its place, since nothing of theirs is here from after its own admission.
#[test]
fn what_nobody_has_of_a_game_that_ended_is_given_up_though_its_player_is_back() {
    let mut s = Sim::build(4, 2, 4162, |_, c| parts(c));
    s.every_ms = vec![40, 40, 0, 0];
    s.nodes.iter_mut().for_each(|n| pe_seams::Stating::go_on_without(n, true));
    run_on(&mut s, 3_000);
    let comes = |s: &mut Sim, who: usize, game: u32| comes_in_from(s, who, game, 5, 0, |_| {}, |_| {});
    comes(&mut s, 2, 0);
    run_on(&mut s, 3_000);
    settled_near_the_present(&s, 2);
    s.nodes[2].goes_for_test = Some(Box::new(|e, _| e.entry.class != Class::Input));
    let key = chain_of(&s, 2);
    // Nor does member 2 get to answer who asks for it as soon as they come in.
    s.drop_if = Some(Box::new(move |from, _, w| {
        let is_it = |e: &SignedEntry| e.entry.chain == key.chain && e.entry.class == Class::Input;
        from == 2 && matches!(w, Wire::Entries(es) if es.iter().any(is_it))
    }));
    run_on(&mut s, 300);
    comes(&mut s, 3, 0);
    run_on(&mut s, 300);
    super::returns::protocol(&mut s, 2, Bytes::from_static(pe_seams::LEAVE));
    let left = s.submitted[2].len() as u64;
    s.every_ms[2] = 0;
    run_on(&mut s, 400);
    s.absent[2] = true;
    run_on(&mut s, 300);
    s.drop_if = None;
    comes(&mut s, 2, 1);
    let has = s.nodes[3].linked_seq(&key);
    assert!(has + 1 < left, "something is missing before their leaving: {has} of {left}");
    assert_eq!(s.nodes[3].stamp_known(&key), None, "only their start names what they have of it");
    run_on(&mut s, 10_000);
    for (at, of) in [(3, 0), (3, 1), (3, 2), (2, 3)] {
        let (h, now) = (s.nodes[at].member_horizon(&s.keys.key(of)), present(&s));
        assert!(h.0 + 40 > now.0, "of member {of}'s all up to {h:?} counts at member {at} at {now:?}");
    }
    (0..4).for_each(|i| settled_near_the_present(&s, i));
}

/// One action of member 0's never gets to member 1, who says after ten seconds what is missing, and of nobody else. Before that, and once it is there, nobody is named.
#[test]
fn whose_actions_are_late_is_said_with_what_is_missing() {
    let mut s = Sim::build(3, 3, 4163, |_, c| parts(c));
    s.every_ms = vec![40, 40, 40];
    run_on(&mut s, 2_000);
    let late = |s: &Sim| pe_seams::Stating::late_actions(&s.nodes[1], 600);
    let (zero, lost) = (s.keys.key(0), s.submitted[0].len() as u64 + 3);
    s.drop_if = Some(Box::new(move |_, to, w| {
        let is_it = |e: &SignedEntry| e.entry.author == zero && e.entry.seq == lost;
        to == 1
            && match w {
                Wire::Numbered { entries, .. } => entries.iter().any(|(_, e)| is_it(e)),
                Wire::Entries(es) => es.iter().any(is_it),
                _ => false,
            }
    }));
    run_on(&mut s, 5_000);
    assert_eq!(late(&s), vec![]);
    run_on(&mut s, 8_000);
    let said = late(&s);
    println!("{said:?}");
    assert_eq!(said.iter().map(|l| l.who).collect::<Vec<_>>(), [zero]);
    assert!(!said[0].missing.contains("numbers []"), "{said:?}");
    s.drop_if = None;
    run_on(&mut s, 5_000);
    assert_eq!(late(&s), vec![]);
}

/// Member 3 joins, and whoever gave them the world knows of member 0 only what they did first. What member 0 did after that concerned nobody else, and nobody has it any more. `then` comes before member 3 does, and is told what everybody knows of it. The questions what of it is for everybody are lost for as long as the last one says so.
fn joins_long_after(
    seed: u64,
    then: impl Fn(&mut Sim, pe_seams::ChainHead),
) -> (Sim, ChainKey, u64, Rc<std::cell::Cell<bool>>) {
    let mut s = Sim::build(4, 3, seed, |_, c| parts(c));
    s.every_ms = vec![0; 4];
    s.nodes.iter_mut().for_each(|n| pe_seams::Stating::go_on_without(n, true));
    s.nodes[0].goes_for_test = Some(Box::new(|e, _| e.entry.places.is_empty()));
    s.run(1_000);
    let zero = chain_of(&s, 0);
    let mut first = None;
    for n in 0..100 {
        let there = if n == 0 { vec![] } else { vec![Before { place: 3, last: 0 }] };
        let now = present(&s);
        let e = s.builders[0].next_at(Class::Input, now, Bytes::from_static(b"act"), there);
        let e = s.nodes[0].submit(e).expect("its own");
        first.get_or_insert((e.entry.seq, e.id()));
        run_on(&mut s, 20);
    }
    // All of it is from before member 3's start.
    run_on(&mut s, 500);
    let last = s.nodes[0].linked_seq(&zero);
    let (seq, entry) = first.expect("the first one");
    let known = pe_seams::ChainHead { chain: zero.chain, author: zero.author, seq, entry };
    then(&mut s, known);
    let table = Agreement::present_table(&s.nodes[1]);
    let _ = admit(&mut s, 1, 3, 1);
    let admitted = present(&s);
    run_on(&mut s, 400);
    let base = Frame(admitted.0 - 5);
    let mut heads = super::admission::heads_below(&s, &[1, 2], base);
    heads.push(known);
    heads.sort_unstable_by_key(|h| h.chain);
    let mut cfg = s.base.clone();
    parts(&mut cfg);
    s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now));
    s.nodes[3].let_in(admitted);
    pe_seams::Stating::go_on_without(&mut s.nodes[3], true);
    s.absent[3] = false;
    let unheard = Rc::new(std::cell::Cell::new(true));
    let lost = unheard.clone();
    s.drop_if = Some(Box::new(move |_, _, w| match w {
        Wire::FetchForAll { .. } => lost.get(),
        Wire::Entries(es) => es.iter().any(|e| e.entry.chain == zero.chain && !e.entry.places.is_empty()),
        _ => false,
    }));
    s.nodes[3].rebase(crate::JoinBase { frame: base, table, heads });
    s.every_ms = vec![40; 4];
    (s, zero, last, unheard)
}

/// Their questions what of it is for everybody are lost for five seconds, more than they are asked before everything is asked for. They ask again, and nothing keeps them waiting any more. Red with that never asked again.
#[test]
fn whoever_joins_asks_again_what_was_for_everybody() {
    let (mut s, zero, last, unheard) = joins_long_after(4170, |_, _| {});
    run_on(&mut s, 5_000);
    unheard.set(false);
    assert!(s.nodes[3].linked_seq(&zero) < last, "it tests nothing");
    run_on(&mut s, 10_000);
    assert!(s.nodes[3].linked_seq(&zero) >= last, "{} of {last}", s.nodes[3].linked_seq(&zero));
    (0..4).for_each(|i| settled_near_the_present(&s, i));
}

/// Member 0 owes them a lot already, and answers that all the same. If it is twice as much, they don't. Red with it left unanswered like whatever else is asked for then.
#[test]
fn what_was_for_everybody_is_said_though_a_lot_is_owed() {
    for (owed, answers) in [(crate::node::ANSWERS_OWED_MOST + 1, true), (2 * crate::node::ANSWERS_OWED_MOST + 1, false)]
    {
        let (mut s, zero, last, unheard) = joins_long_after(4171, |_, _| {});
        unheard.set(false);
        let three = s.keys.key(3);
        for _ in 0..20 {
            Agreement::answers_owed(&mut s.nodes[0], [(three, owed)].into());
            run_on(&mut s, 100);
        }
        assert_eq!(
            s.nodes[3].linked_seq(&zero) >= last,
            answers,
            "{owed} bytes owed: {} of {last}",
            s.nodes[3].linked_seq(&zero)
        );
    }
}

/// Member 0 goes for good before they have answered. Then what they did is given up, and nothing of theirs is waited for any more.
#[test]
fn what_only_somebody_who_is_gone_could_say_is_given_up() {
    let (mut s, zero, last, _unheard) = joins_long_after(4172, |_, _| {});
    run_on(&mut s, 1_000);
    assert!(s.nodes[3].linked_seq(&zero) < last, "it tests nothing");
    (s.every_ms[0], s.absent[0]) = (0, true);
    run_on(&mut s, 60_000);
    assert!(s.nodes[3].linked_seq(&zero) >= last, "{} of {last}", s.nodes[3].linked_seq(&zero));
    // What came to be linked only once they were silent is kept back until they are heard again, as whatever somebody does apart. That alone is why less of theirs counts here than for member 1.
    let (upto, held) = (s.nodes[3].member_horizon(&zero.author), s.nodes[3].first_held_of(&zero.author));
    assert_eq!(held, Some(upto), "member 1 has them up to {:?}", s.nodes[1].member_horizon(&zero.author));
}

/// (@chunks-reviewer) Of the chain that member 0 goes on with only an old action is left in their memory, as one that always stays, and all after it has gone. Where the chain ended by some frame since then they still say by its real end.
/// Red with the newest one in memory taken for it: they would tell whoever joins that there is nothing after that, and that one would wait for the rest for good.
#[test]
fn an_old_action_that_stays_is_not_taken_for_the_end() {
    let (mut s, zero, _, _unheard) = joins_long_after(4174, |_, _| {});
    let now = present(&s);
    let end = s.nodes[0].last_before(&zero, now).expect("all of it is in memory");
    let first = 1;
    assert!(end.0 > 50, "it tests nothing: {}", end.0);
    s.nodes[0].holds_only_up_to(&zero, first);
    assert_eq!(s.nodes[0].last_before(&zero, now), Some(end));
}

/// (@chunks-reviewer) Member 0 ends that chain, and after that they hold only the first of it: as after going over to a world whose giver knew no more, once the rest has left their memory (set by hand here). They still say
/// where the chain ends, and whoever joins gets past it. Red with what is linked of it taken for its end, and with only what is in memory asked.
#[test]
fn whoever_ended_a_chain_knows_its_end_after_going_over() {
    let (mut s, zero, last, unheard) = joins_long_after(4173, |s, known| {
        let zero = ChainKey { author: known.author, chain: known.chain };
        assert!(Agreement::start_chain(&mut s.nodes[0]), "another chain");
        s.builders[0] = EntryBuilder::restarted(&s.keys, 0, 1);
        run_on(s, 1_000);
        s.nodes[0].holds_only_up_to(&zero, known.seq);
        run_on(s, 500);
        let has = s.nodes[0].linked_seq(&zero);
        assert_eq!(has, known.seq, "it tests nothing");
    });
    unheard.set(false);
    run_on(&mut s, 10_000);
    assert!(s.nodes[3].linked_seq(&zero) >= last, "{} of {last}", s.nodes[3].linked_seq(&zero));
    settled_near_the_present(&s, 3);
}
