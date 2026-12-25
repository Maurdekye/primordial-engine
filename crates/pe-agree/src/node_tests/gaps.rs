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

/// Member 1 lets member 3 in, whose game begins with a world that member 1 gives them. `game`: how many they had before.
fn comes_in(s: &mut Sim, game: u32) -> Frame {
    let table = Agreement::present_table(&s.nodes[1]);
    let _ = admit(s, 1, 3, 1);
    let admitted = present(s);
    run_on(s, 400);
    let base = Frame(admitted.0 - 5);
    let mut heads = super::admission::heads_below(s, &[0, 1, 2, 3], base);
    heads.sort_unstable_by_key(|h| h.chain);
    if game > 0 {
        s.builders[3] = EntryBuilder::restarted(&s.keys, 3, game);
        (s.submitted[3], s.submitted_at[3]) = Default::default();
    }
    let mut cfg = s.base.clone();
    parts(&mut cfg);
    s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now));
    s.nodes[3].let_in(admitted);
    pe_seams::Stating::go_on_without(&mut s.nodes[3], true);
    (s.absent[3], s.every_ms[3]) = (false, 40);
    s.nodes[3].rebase(crate::JoinBase { frame: base, table, heads });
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
    let mut s = Sim::with(3, 9666, |c| parts(c));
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
    let mut s = Sim::with(3, 9663, |c| parts(c));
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
    let mut s = Sim::with(3, 9667, |c| parts(c));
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
        let mut s = Sim::with(3, 9664, |c| parts(c));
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

/// (Case 4, 727) What member 0 did last was for others than member 2, as its numbers say. What member 2 says of its world names that, up to the last place, beside the last thing it really has; member 1, who has
/// all of it, names nothing. Red without it: then a third player takes the two for two sides, and joins only one of them.
#[test]
fn what_was_for_others_at_the_end_of_a_chain_is_said_with_what_a_world_holds() {
    use pe_seams::holding::HoldsBack;
    let mut s = Sim::with(3, 9671, |c| parts(c));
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

/// (@engine-architect) Member 0 does one last thing after the end of its part and is gone. Member 2 hears of it from member 1 only once all has settled without it, and knows of no later number.
/// It is kept, and nothing changes; if what had settled has to settle again, it goes in. What is from after the last settled frame goes in at once. Red with it linked as the next of its chain.
#[test]
fn the_last_that_somebody_did_after_their_end_reopens_nothing() {
    use pe_seams::statement::{Ends, Gap};
    // Right after what member 2 has, and with one in between that it hasn't.
    for (last, late) in [(2, true), (3, true), (3, false)] {
        let mut s = Sim::with(3, 9665, |c| parts(c));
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
            changed.0.is_some_and(|f| f >= base) && changed.1 == Some(stamp).filter(|_| comes),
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
