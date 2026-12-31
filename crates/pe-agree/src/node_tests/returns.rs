//! A member whose game closed comes back from a new one by an admin's `Return` (M3 A8, 1i; pe-seams membership.rs).

use super::admission::{heads_below, restart_member_1};
use super::stating::G;
use super::*;
use pe_seams::{Remove, RemoveReason, Return};

/// Member `i` writes `payload` at the present; the stamp.
pub(super) fn protocol(s: &mut Sim, i: usize, payload: Bytes) -> Frame {
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let e = s.builders[i].next_unsigned(Class::Protocol, present, payload);
    let e = s.nodes[i].submit(e).expect("an own entry refused");
    s.submitted[i].push(e.id());
    s.submitted_at[i].push(present);
    present
}

fn run_on(s: &mut Sim, ms: i64) {
    let t = s.now / MS;
    s.run(t + ms);
}

/// What `i` was told of who is a member, and of broken promises, in order.
fn news(s: &Sim, i: usize) -> Vec<AgreeEvent> {
    let told = |e: &&AgreeEvent| {
        matches!(
            e,
            AgreeEvent::Joined { .. }
                | AgreeEvent::Left { .. }
                | AgreeEvent::Kicked { .. }
                | AgreeEvent::Returned { .. }
                | AgreeEvent::BrokenPromise { .. }
        )
    };
    s.events[i].iter().filter(told).cloned().collect()
}

/// `n` members play for 2 s; member 1's game closes with no word (its chain stays, its messages stop), and after 1.5 s
/// member 0's game lets its new one in. The return's stamp.
fn closed_and_returned(s: &mut Sim) -> Frame {
    s.run(2_000);
    s.down_from[1] = s.now / MS;
    s.every_ms[1] = 0;
    run_on(s, 1_500);
    let back = Return::of_member(s.keys.key(1)).encode();
    let at = protocol(s, 0, back);
    run_on(s, 1_500);
    at
}

/// Member 1's new game, let in by member 0's return at `at`: from an image above it, on a chain of its own.
pub(super) fn new_game(s: &mut Sim, at: Frame, held: &[usize]) {
    let cut = s.cut_off;
    let founders: Vec<usize> = (0..s.nodes.len()).filter(|i| *i != 1).collect();
    restart_member_1(s, held, &founders);
    s.cut_off = cut;
    s.down_from[1] = i64::MAX;
    s.events[1].clear();
    let by = s.keys.key(0);
    s.nodes[1].came_back(at, by);
}

/// The whole of it, at 2 and 3 members. The return is one piece of news, and no other; the member's silence counts from
/// it; the new game plays on; h goes on to the present although the old chain is still in the log and nobody signs on it;
/// nobody is blamed; and everyone serves the same entries, the old game's below the return with them. Red with the
/// opening read from the `Admit`s alone: h stands at the old chain's end.
#[test]
fn a_member_back_from_a_new_game_is_one_piece_of_news_and_h_goes_on() {
    for (n, seed) in [(2u32, 921u64), (3, 922)] {
        let mut s = Sim::new(n, seed);
        let at = closed_and_returned(&mut s);
        let (k0, k1) = (s.keys.key(0), s.keys.key(1));
        let old = pe_log::ChainKey { author: k1, chain: s.builders[1].chain() };
        let old_len = s.submitted[1].len() as u64;
        let returned = AgreeEvent::Returned { member: k1, at, by: k0, undone: false };
        for i in (0..n as usize).filter(|i| *i != 1) {
            assert_eq!(news(&s, i), vec![returned.clone()], "n {n}: member {i} was told");
            assert!(Agreement::present(&s.nodes[i]).contains(&k1));
        }
        let silent = Agreement::not_heard(&s.nodes[0]).members.iter().find(|(k, _)| *k == k1).map(|(_, f)| *f);
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        assert!(silent.is_none_or(|f| f <= present.0 - at.0), "n {n}: silent {silent:?} frames, back at {at:?}");
        let held: Vec<usize> = (0..n as usize).collect();
        new_game(&mut s, at, &held);
        run_on(&mut s, 3_000);
        assert!(!s.submitted[1].is_empty(), "n {n}: the new game plays");
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        for i in 0..n as usize {
            let h = s.final_frame(i);
            assert!(h.0 + 60 > present.0, "n {n}: member {i}'s h {h:?} at {present:?}, the return at {at:?}");
            assert_eq!(s.nodes[i].linked_seq(&old), old_len, "n {n}: member {i} has the old chain");
            let told = news(&s, i);
            let more: Vec<_> = told.iter().filter(|e| **e != returned).collect();
            assert!(more.is_empty(), "n {n}: member {i} was told more: {more:?}");
        }
        if n == 3 {
            s.assert_same_served_below(&[0, 2], s.final_frame(0).min(s.final_frame(2)));
        }
    }
}

/// Somebody who comes back needs a world with everything in it that was done, like whoever joins for the first time: whoever gives it knows
/// up to where that is here, though they have shown nothing of theirs since. Red with the `Admit`s alone looked at.
#[test]
fn whoever_comes_back_gets_a_world_with_all_in_it() {
    use pe_seams::EntrySource;
    let mut s = Sim::new(3, 935);
    let at = closed_and_returned(&mut s);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    for i in [0, 2] {
        let (h, but) = (s.nodes[i].horizon(), s.nodes[i].horizon_for_joiner(at));
        assert!(h.is_some_and(|h| h <= at.next()), "member {i}: h waits for the new game, back at {at:?}: {h:?}");
        assert!(but.is_some_and(|f| f.0 + 30 > present.0), "member {i}: {but:?} at {present:?}");
        assert_eq!(s.nodes[i].horizon_for_joiner(at.next()), None, "nobody was let in there");
    }
}

/// (@engine-architect's second and third points) A late kick of the admin that wrote the return, stamped before it. The
/// return has no effect: member 1 is still the member it was, by its old opening, and its new game hears that it has no
/// membership of its own, from its own fold, though it started above the return. It keeps announcing for a while that it
/// stamps nothing below its present, on no chain of the old game's, and nobody calls that a broken promise: its
/// announcements name the return, which counts nowhere. Member 2, who wrote the kick, never saw the return work and is
/// told of none. Red with the announcements taken whatever return they name: `BrokenPromise` for member 1, whom an
/// admin's game would then split off.
#[test]
fn a_return_undone_by_a_late_kick_of_its_admin_ends_the_new_game_and_blames_nobody() {
    let mut s = Sim::new(3, 923);
    s.run(1_500);
    let g = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 20);
    let (table, low) = (Agreement::present_table(&s.nodes[1]), heads_below(&s, &[0, 1, 2], g));
    let (k0, k1) = (s.keys.key(0), s.keys.key(1));
    s.cut_off = Some(2);
    let kick = protocol(&mut s, 2, Remove { key: k0, reason: RemoveReason::Admin }.encode());
    let at = closed_and_returned(&mut s);
    assert!(kick < at);
    assert_eq!(news(&s, 0), vec![AgreeEvent::Returned { member: k1, at, by: k0, undone: false }]);
    new_game(&mut s, at, &[0, 1]);
    run_on(&mut s, 500);
    assert!(news(&s, 1).is_empty(), "the new game goes on: {:?}", news(&s, 1));
    s.cut_off = None;
    let below = |s: &Sim| s.events[1].iter().any(|e| matches!(e, AgreeEvent::BelowBase { .. }));
    let end = s.now / MS + 3_000;
    while !below(&s) && s.now / MS < end {
        run_on(&mut s, 10);
    }
    assert!(below(&s), "the kick lies below the new game's base");
    // Its history, as pe-app fetches it: from before the kick.
    s.nodes[1].rebase(crate::JoinBase { frame: g, table, heads: low });
    run_on(&mut s, 3_000);
    for i in [1, 2] {
        let mut present = Agreement::present(&s.nodes[i]);
        present.sort();
        let mut want = vec![k1, s.keys.key(2)];
        want.sort();
        assert_eq!(present, want, "member {i}'s present set");
    }
    let undone = AgreeEvent::Returned { member: k1, at, by: k0, undone: true };
    assert_eq!(news(&s, 1).iter().filter(|e| **e == undone).count(), 1, "the new game is told: {:?}", news(&s, 1));
    assert!(!news(&s, 2).iter().any(|e| matches!(e, AgreeEvent::Returned { .. })), "{:?}", news(&s, 2));
    for i in 0..3 {
        let broken: Vec<_> =
            news(&s, i).into_iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. })).collect();
        assert!(broken.is_empty(), "member {i} blames someone: {broken:?}");
    }
    // The other admin lets it in again: its next game plays on, and the settled frame moves again.
    let k2 = s.keys.key(2);
    s.down_from[1] = s.now / MS;
    s.every_ms[1] = 0;
    // Its last game's last entry lies below the new return, as pe-app's admin has it (`Inviter::take_entry`).
    run_on(&mut s, 100);
    let again = protocol(&mut s, 2, Return::of_member(k1).encode());
    run_on(&mut s, 1_500);
    s.builders[1] = EntryBuilder::new(&s.keys, 1);
    restart_member_1(&mut s, &[0, 2], &[2]);
    s.builders[1] = EntryBuilder::restarted(&s.keys, 1, 2);
    s.down_from[1] = i64::MAX;
    s.every_ms[1] = s.every_ms[2];
    s.nodes[1].came_back(again, k2);
    run_on(&mut s, 3_000);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    for i in [1, 2] {
        let h = s.final_frame(i);
        assert!(h.0 + 60 > present.0, "member {i}'s h {h:?} at {present:?}, let in again at {again:?}");
        assert!(
            !news(&s, i).iter().any(|e| matches!(e, AgreeEvent::BrokenPromise { .. })),
            "member {i} blames someone"
        );
    }
}

/// The member itself was kicked before the return, and the kick comes late: it is out everywhere, told as the kick, not
/// as a return undone or a join undone (`report_present` reads the newest action naming it, which is the return).
#[test]
fn a_late_kick_of_the_returning_member_puts_it_out_as_a_kick() {
    let mut s = Sim::new(3, 924);
    s.run(1_500);
    let (k0, k1) = (s.keys.key(0), s.keys.key(1));
    s.cut_off = Some(2);
    let kick = protocol(&mut s, 2, Remove { key: k1, reason: RemoveReason::Admin }.encode());
    let at = closed_and_returned(&mut s);
    s.cut_off = None;
    run_on(&mut s, 3_000);
    let returned = AgreeEvent::Returned { member: k1, at, by: k0, undone: false };
    let kicked = AgreeEvent::Kicked { member: k1, at: kick, undone: false, reason: RemoveReason::Admin };
    assert_eq!(news(&s, 0), vec![returned, kicked.clone()], "member 0 took the kick last");
    assert_eq!(news(&s, 2), vec![kicked], "member 2 took it first");
    for i in [0, 2] {
        assert!(!Agreement::present(&s.nodes[i]).contains(&k1), "member {i} still counts it");
    }
    s.assert_same_served_below(&[0, 2], s.final_frame(0).min(s.final_frame(2)));
}

/// Two admins let two new games of the same player in, one after the other. The later return wins: everyone is told of
/// both, and the first game, whose own return still stands, is told that another took over. A plain `Admit` of the
/// player by the other admin does nothing in between, and says nothing.
#[test]
fn a_second_return_takes_over_from_the_first_and_an_admit_changes_nothing() {
    let mut s = Sim::new(3, 925);
    let first = closed_and_returned(&mut s);
    let (k0, k1, k2) = (s.keys.key(0), s.keys.key(1), s.keys.key(2));
    new_game(&mut s, first, &[0, 1, 2]);
    run_on(&mut s, 500);
    let _ = admit(&mut s, 2, 1, pe_seams::ROLE_ADMIN);
    run_on(&mut s, 500);
    let returned = |at, by| AgreeEvent::Returned { member: k1, at, by, undone: false };
    assert_eq!(news(&s, 0), vec![returned(first, k0)], "the admit is no news");
    assert!(news(&s, 1).is_empty(), "nor to the first game: {:?}", news(&s, 1));
    let second = protocol(&mut s, 2, Return::of_member(k1).encode());
    run_on(&mut s, 1_000);
    assert_eq!(news(&s, 0), vec![returned(first, k0), returned(second, k2)]);
    assert_eq!(news(&s, 1), vec![returned(second, k2)], "the first game is told that another took over");
}

/// (Round 176, `a_killed_game_comes_back_into_its_session`) A player's game is killed twice in a few seconds, and the third one gets a world from before the second came back, or was let in by an
/// `Admit` after that. It takes that earlier return in like everything else, and isn't told of it: it would take it for another game of the player's in its own place, and leave. Red without asking what it came in by.
#[test]
fn a_third_game_is_not_told_that_the_second_came_back() {
    let mut wrong = Vec::new();
    for by_admit in [false, true] {
        let mut s = Sim::new(3, 936 + u64::from(by_admit));
        s.run(1_500);
        let j = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 30);
        let (table, heads) = (Agreement::present_table(&s.nodes[0]), heads_below(&s, &[0, 1, 2], j));
        let first = closed_and_returned(&mut s);
        let (k0, k1, k2) = (s.keys.key(0), s.keys.key(1), s.keys.key(2));
        let at = if by_admit {
            let _ = protocol(&mut s, 0, Remove { key: k1, reason: RemoveReason::Departed }.encode());
            run_on(&mut s, 500);
            s.cut_off = Some(2);
            let _ = admit(&mut s, 2, 1, pe_seams::ROLE_ADMIN | 1);
            *s.submitted_at[2].last().unwrap()
        } else {
            s.cut_off = Some(2);
            protocol(&mut s, 2, Return::of_member(k1).encode())
        };
        assert!(j < first && first < at, "{j:?}, {first:?}, {at:?}");
        run_on(&mut s, 500);
        let mut cfg = s.base.clone();
        cfg.members = vec![k0, k2];
        cfg.members.sort();
        s.nodes[1] = Node::awaiting_base(cfg, Box::new(s.keys.signer(1)), Box::new(s.keys.clone()), HostTime(s.now));
        s.builders[1] = EntryBuilder::restarted(&s.keys, 1, 1);
        s.submitted[1].clear();
        s.submitted_at[1].clear();
        s.events[1].clear();
        if by_admit {
            s.nodes[1].let_in(at);
        } else {
            s.nodes[1].came_back(at, k2);
        }
        s.nodes[1].rebase(crate::JoinBase { frame: j, table, heads });
        s.down_from[1] = i64::MAX;
        s.every_ms[1] = s.every_ms[0];
        // The earlier return is here for a while before what let this game in, since member 2 is heard only later.
        run_on(&mut s, 1_000);
        let opened = |s: &Sim| Agreement::membership_of(&s.nodes[1], k1).and_then(|m| m.opened).map(|o| o.at.0);
        assert_eq!(opened(&s), Some(first), "by_admit {by_admit}: it tests nothing");
        s.cut_off = None;
        run_on(&mut s, 3_000);
        assert_eq!(opened(&s), Some(at), "by_admit {by_admit}: it has all that let it in");
        let mut told = news(&s, 1);
        told.retain(|e| matches!(e, AgreeEvent::Returned { .. }));
        let own = AgreeEvent::Returned { member: k1, at, by: k2, undone: false };
        if !told.iter().all(|e| !by_admit && *e == own) {
            wrong.push(format!("by_admit {by_admit}, the earlier one at {first:?}, its own at {at:?}: {told:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{}",
        wrong.join(
            "
"
        )
    );
}

/// (@engine-architect's rows) The new game's announcement overtakes the return, to member 2, an admin, by itself and as a
/// relayed proof against the old game's last entry. Member 2 ignores both: no fault, no news, no sign of life, its h
/// unmoved. Once it holds the return, the next announcement counts, and h passes the return. After it, the old
/// game's own announcement, replayed, counts for nothing. Red with the announcements taken whatever return they name:
/// `BrokenPromise`.
#[test]
fn a_new_game_s_announcement_ahead_of_its_return_blames_nobody() {
    use crate::codec::{Heads, Wire, encode, heads_signing_bytes};
    let mut s = Sim::new(3, 926);
    s.run(2_000);
    let k1 = s.keys.key(1);
    let old = Agreement::line(&s.nodes[1]);
    let replay = s.nodes[1].announcements().into_iter().find(|h| h.author == k1).expect("member 1's own");
    s.down_from[1] = s.now / MS;
    s.every_ms[1] = 0;
    run_on(&mut s, 1_500);
    s.deaf = Some((2, s.now / MS, i64::MAX));
    let at = protocol(&mut s, 0, Return::of_member(k1).encode());
    run_on(&mut s, 500);
    let announce = |s: &Sim, back: Frame| {
        let next = s.clock.frame_at(HostTime(s.now)).unwrap();
        let mut h = Heads { author: k1, next, back, chains: Vec::new(), sig: pe_seams::Signature([0; 64]) };
        h.sig = pe_seams::Signer::sign(&s.keys.signer(1), &heads_signing_bytes(old, &h));
        h
    };
    let hand = |s: &mut Sim, from: usize, w: Wire| {
        let from = s.keys.key(from);
        s.nodes[2].receive(from, Lane::Protocol, &Bytes::from(encode(&w)), HostTime(s.now)).expect("no fault");
    };
    let chain = pe_log::ChainKey { author: k1, chain: s.builders[1].chain() };
    let last = s.nodes[2].entry_for_test(&chain, s.submitted[1].last().unwrap()).expect("member 2 has the old chain");
    let (heard, h) = (Agreement::last_heard(&s.nodes[2], k1), s.final_frame(2));
    let ahead = announce(&s, at);
    hand(&mut s, 0, Wire::PromiseProof { heads: ahead.clone(), entry: last });
    hand(&mut s, 0, Wire::Heads(ahead));
    run_on(&mut s, 100);
    assert!(news(&s, 2).is_empty(), "told {:?}", news(&s, 2));
    assert_eq!((Agreement::last_heard(&s.nodes[2], k1), s.final_frame(2)), (heard, h), "as if it hadn't come");
    // The return arrives.
    s.deaf = None;
    run_on(&mut s, 1_500);
    let returned = AgreeEvent::Returned { member: k1, at, by: s.keys.key(0), undone: false };
    assert_eq!(news(&s, 2), vec![returned.clone()]);
    let now = announce(&s, at);
    let next = now.next;
    hand(&mut s, 0, Wire::Heads(now));
    run_on(&mut s, 300);
    assert!(s.final_frame(2) > at, "h {:?} passed the return at {at:?}: the announcement counts", s.final_frame(2));
    hand(&mut s, 0, Wire::Heads(replay));
    run_on(&mut s, 300);
    assert!(s.nodes[2].announcements().iter().any(|h| h.author == k1 && h.next >= next), "the new one stands");
    assert_eq!(news(&s, 2), vec![returned], "and nobody is blamed");
}

/// (@engine-architect) What the old game did in its last second reached only member 2, and the new game was let in by
/// member 0, who doesn't hold it. Once member 2 is heard again the new game starts from below that second, as pe-app
/// fetches it, and asks for its old game's entries like anyone's: all three serve the same, and h goes on. Red with a
/// member's own chains left out of what it asks for: the new game never has them, and its world is another one.
#[test]
fn the_old_game_s_last_second_that_only_a_third_player_has_reaches_the_new_game() {
    let mut s = Sim::new(3, 927);
    s.run(1_500);
    let g = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 20);
    let (table, low) = (Agreement::present_table(&s.nodes[1]), heads_below(&s, &[0, 1, 2], g));
    let cut = s.now / MS;
    let apart = |a: usize, b: usize, until: i64| [(a, b, cut, until), (b, a, cut, until)];
    s.links_down = [apart(0, 1, 1_000_000), apart(0, 2, 1_000_000)].concat();
    let at = closed_and_returned(&mut s);
    let old = pe_log::ChainKey { author: s.keys.key(1), chain: s.builders[1].chain() };
    let old_len = s.submitted[1].len() as u64;
    assert!(s.nodes[0].linked_seq(&old) < old_len, "member 0 lacks the old game's last second");
    assert_eq!(s.nodes[2].linked_seq(&old), old_len, "member 2 has it");
    // Member 0's world names each chain as far as member 0 has it.
    let all = (s.submitted[2].clone(), s.submitted_at[2].clone());
    for i in [1, 2] {
        let key = pe_log::ChainKey { author: s.keys.key(i), chain: s.builders[i].chain() };
        let has = s.nodes[0].linked_seq(&key) as usize;
        s.submitted[i].truncate(has);
        s.submitted_at[i].truncate(has);
    }
    new_game(&mut s, at, &[0, 1, 2]);
    (s.submitted[2], s.submitted_at[2]) = all;
    let now = s.now / MS;
    s.links_down = [apart(0, 1, now), apart(0, 2, now + 500)].concat();
    let below = |s: &Sim| s.events[1].iter().any(|e| matches!(e, AgreeEvent::BelowBase { .. }));
    while !below(&s) && s.now / MS < now + 3_000 {
        run_on(&mut s, 10);
    }
    assert!(below(&s), "what member 2 did meanwhile lies below the new game's base");
    s.nodes[1].rebase(crate::JoinBase { frame: g, table, heads: low });
    run_on(&mut s, 5_000);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    for i in 0..3 {
        assert_eq!(s.nodes[i].linked_seq(&old), old_len, "member {i} has all of the old game's");
        let h = s.final_frame(i);
        assert!(h.0 + 60 > present.0, "member {i}'s h {h:?} at {present:?}, the return at {at:?}");
        let broken = news(&s, i).into_iter().any(|e| matches!(e, AgreeEvent::BrokenPromise { .. }));
        assert!(!broken, "member {i} blames someone: {:?}", news(&s, i));
    }
    let served = |i: usize, f: u64| -> Vec<EntryRef> {
        let view = s.nodes[i].entries_at(Frame(f)).unwrap_or_else(|| panic!("member {i} serves frame {f}"));
        view.iter().map(|e| e.id()).collect()
    };
    for f in g.0..at.0 {
        assert_eq!(served(1, f), served(2, f), "frame {f}, the new game and member 2");
        assert_eq!(served(0, f), served(2, f), "frame {f}, members 0 and 2");
    }
}

/// Member 1 plays for 2 s, is kicked, and signs on until it hears of it. Then it is admitted again and starts a new game,
/// from a world that names its old chain as far as it had an effect. The old chain, how far that is, and the kick's stamp.
fn kicked_and_admitted_again(s: &mut Sim) -> (pe_log::ChainKey, usize, Frame) {
    let k1 = s.keys.key(1);
    let old = pe_log::ChainKey { author: k1, chain: s.builders[1].chain() };
    let at = protocol(s, 0, Remove { key: k1, reason: RemoveReason::Admin }.encode());
    run_on(s, 500);
    s.per_frame[1] = None;
    s.every_ms[1] = 0;
    run_on(s, 500);
    let before = s.submitted_at[1].iter().take_while(|f| **f < at).count();
    for i in [0, 2] {
        assert!(!Agreement::present(&s.nodes[i]).contains(&k1), "member {i} knows the kick");
        assert!(s.nodes[i].linked_seq(&old) > before as u64 + 2, "member {i} holds what it signed after the kick");
    }
    let _ = admit(s, 0, 1, pe_seams::ROLE_ADMIN);
    run_on(s, 1_500);
    s.submitted[1].truncate(before);
    s.submitted_at[1].truncate(before);
    s.events[1].clear();
    restart_member_1(s, &[0, 1, 2], &[0, 2]);
    (old, before, at)
}

/// (pe-app's row of the kicked player who joins again; @world-chunks) Member 1's game goes on signing until it hears of its
/// kick. The others hold those entries and their receipts name them, but they have no effect, and the world its next game
/// starts from doesn't name them. That game, let in by a new `Admit`, isn't told of anything below its base. Red with a
/// player's old chains claimed from receipts whatever let its game in: it asks for them, and its game fetches the history back
/// to the kick.
#[test]
fn what_a_kicked_game_signed_after_the_kick_is_not_asked_for_by_the_next() {
    let mut s = Sim::new(3, 928);
    s.per_frame[1] = Some((2, 0));
    s.run(2_000);
    let (_, _, at) = kicked_and_admitted_again(&mut s);
    run_on(&mut s, 3_000);
    assert!(!s.submitted[1].is_empty(), "the new game plays");
    let below: Vec<_> = s.events[1].iter().filter(|e| matches!(e, AgreeEvent::BelowBase { .. })).collect();
    assert!(below.is_empty(), "told of something below its base: {below:?}");
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    for i in 0..3 {
        let h = s.final_frame(i);
        assert!(h.0 + 60 > present.0, "member {i}'s h {h:?} at {present:?}, the kick at {at:?}");
    }
}

/// (pe-app's row of a joiner who meets a kick made by a player who was away) Member 3's welcome still names member 1, whom
/// member 0 has kicked meanwhile and who played on for a second. Member 3 hears the end of that before it has its world, and
/// the world, in which member 1 is gone, names its chain only as far as it had an effect. Member 3 asks for none of the rest
/// and isn't told of anything below its base. Red with the welcome's members kept past the base: it fetches what lies
/// between, and its game downloads the history.
#[test]
fn a_joiner_asks_for_nothing_of_a_player_its_base_has_out() {
    let mut s = Sim::with_joiners(4, 3, 930);
    s.per_frame[1] = Some((2, 0));
    s.run(2_000);
    let (k1, k3) = (s.keys.key(1), s.keys.key(3));
    let mut cfg = s.base.clone();
    cfg.members = (0..3).map(|i| s.keys.key(i)).collect();
    cfg.members.sort();
    let _ = admit(&mut s, 0, 3, 1);
    let at = protocol(&mut s, 0, Remove { key: k1, reason: RemoveReason::Admin }.encode());
    run_on(&mut s, 1_000);
    s.per_frame[1] = None;
    s.every_ms[1] = 0;
    run_on(&mut s, 500);
    let gone = pe_log::ChainKey { author: k1, chain: s.builders[1].chain() };
    let before = s.submitted_at[1].iter().take_while(|f| **f < at).count();
    let all = s.submitted[1].len();
    assert!(all > before + 20, "member 1 played on: {before} of {all}");
    s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now));
    s.builders[3] = EntryBuilder::new(&s.keys, 3);
    s.absent[3] = false;
    let last: Vec<pe_seams::SignedEntry> =
        s.submitted[1][all - 5..].iter().filter_map(|id| s.nodes[0].entry_by_id(&gone, id)).collect();
    assert_eq!(last.len(), 5, "member 0 holds them");
    let bytes = crate::codec::encode(&crate::codec::Wire::Entries(last));
    s.nodes[3].receive(k1, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let end = s.submitted[1][all - 1];
    assert!(s.nodes[3].holds_entry(&gone, &end), "its welcome names member 1");
    let table = Agreement::present_table(&s.nodes[0]);
    let names = |k| table.contains(&k);
    assert!(names(k3) && !names(k1), "member 3 is in and member 1 out: {table:?}");
    s.submitted[1].truncate(before);
    s.submitted_at[1].truncate(before);
    let j = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 30);
    let heads = heads_below(&s, &[0, 1, 2], j);
    s.events[3].clear();
    s.nodes[3].rebase(crate::JoinBase { frame: j, table, heads });
    s.every_ms[3] = s.every_ms[0];
    run_on(&mut s, 3_000);
    let below: Vec<_> = s.events[3].iter().filter(|e| matches!(e, AgreeEvent::BelowBase { .. })).collect();
    assert!(below.is_empty(), "told of something below its base: {below:?}");
    let linked = s.nodes[3].linked_seq(&gone);
    assert!(linked <= before as u64, "it linked {linked} of the player who left, {before} had an effect");
    // Red with the chains of players who aren't kept still asked for: every answer is refused, and it asks again and again.
    assert!(!s.nodes[3].asks_for_gap(&gone), "it asks for the rest of the player who left");
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let h = s.final_frame(3);
    assert!(h.0 + 60 > present.0, "member 3's h {h:?} at {present:?}, the kick at {at:?}");
}

/// (pe-app's row of a session that outlives the one who started it) Member 1 leaves while member 3 awaits its world, so member
/// 3 holds the end of member 1's chain, and its base names that end but not member 1. Asked what lies there, as its replica
/// does before it reads on from there, it answers with the entry the base names. Red with only a predicted chain's path
/// trusted: a debug build stops there.
#[test]
fn the_end_of_a_chain_whose_player_left_before_the_base_is_what_the_base_names() {
    let mut s = Sim::with_joiners(4, 3, 931);
    s.per_frame[1] = Some((2, 0));
    s.run(2_000);
    let k1 = s.keys.key(1);
    let mut cfg = s.base.clone();
    cfg.members = (0..3).map(|i| s.keys.key(i)).collect();
    cfg.members.sort();
    let _ = admit(&mut s, 0, 3, 1);
    s.per_frame[1] = None;
    s.every_ms[1] = 0;
    protocol(&mut s, 0, Remove { key: k1, reason: RemoveReason::Admin }.encode());
    run_on(&mut s, 1_000);
    s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now));
    s.builders[3] = EntryBuilder::new(&s.keys, 3);
    s.absent[3] = false;
    let gone = pe_log::ChainKey { author: k1, chain: s.builders[1].chain() };
    let end = *s.submitted[1].last().expect("member 1 played");
    let entry = s.nodes[0].entry_by_id(&gone, &end).expect("member 0 holds it");
    let seq = entry.entry.seq;
    let bytes = crate::codec::encode(&crate::codec::Wire::Entries(vec![entry]));
    s.nodes[3].receive(k1, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let table = Agreement::present_table(&s.nodes[0]);
    assert!(!table.contains(&k1), "member 1 is out: {table:?}");
    let j = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 30);
    let heads = heads_below(&s, &[0, 1, 2], j);
    assert!(heads.iter().any(|h| (h.chain, h.seq, h.entry) == (gone.chain, seq, end)), "the base names its end");
    s.nodes[3].rebase(crate::JoinBase { frame: j, table, heads });
    assert!(s.nodes[3].holds_entry(&gone, &end), "held since before the base");
    assert_eq!(EntrySource::path_id(&s.nodes[3], &gone.chain, &k1, seq), pe_seams::PathAt::Entry(end));
}

/// (@design-reviewer) As above, and then the new game fetches the history from before the kick, as it does when an entry comes
/// late from there. Its base now names less of the old chain, and the rest had an effect: it asks for that like for anyone's,
/// and serves what the others do. Red with a game let in by an `Admit` never asking for its old chains: it lacks its own old
/// work for good, and its world is another one.
#[test]
fn a_history_fetched_from_before_the_kick_brings_the_old_game_s_work_back() {
    let mut s = Sim::new(3, 929);
    s.per_frame[1] = Some((2, 0));
    s.run(2_000);
    let g = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 20);
    let (table, low) = (Agreement::present_table(&s.nodes[1]), heads_below(&s, &[0, 1, 2], g));
    let (old, before, at) = kicked_and_admitted_again(&mut s);
    let named = low.iter().find(|h| h.chain == old.chain).map_or(0, |h| h.seq);
    assert!(named < before as u64, "the lower base names less of the old chain: {named} of {before}");
    run_on(&mut s, 500);
    s.nodes[1].rebase(crate::JoinBase { frame: g, table, heads: low });
    run_on(&mut s, 5_000);
    let linked = s.nodes[1].linked_seq(&old);
    assert!(linked >= before as u64, "the new game links its old chain up to {linked}, and {before} had an effect");
    let served = |i: usize, f: u64| -> Vec<EntryRef> {
        let view = s.nodes[i].entries_at(Frame(f)).unwrap_or_else(|| panic!("member {i} serves frame {f}"));
        view.iter().map(|e| e.id()).collect()
    };
    for f in g.0..=at.0 {
        assert_eq!(served(1, f), served(2, f), "frame {f}, the new game and member 2");
    }
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    for i in 0..3 {
        let h = s.final_frame(i);
        assert!(h.0 + 60 > present.0, "member {i}'s h {h:?} at {present:?}, the kick at {at:?}");
    }
}

/// (The last visit) The same, but for 20 s no answer with anything of the old chain gets to the new game. Then the next one has the leaving, and that comes without anybody doing anything for it. Until it is there the
/// player has no body. Red with the leaving given up for good like whatever else of the old chain nobody answers for.
#[test]
fn whoever_is_back_at_once_hears_of_their_leaving_though_no_answer_comes_for_long() {
    let mut s = Sim::build(3, 3, 937, |_, c| super::gaps::parts(c));
    s.run(2_000);
    let k1 = s.keys.key(1);
    let old = pe_log::ChainKey { author: k1, chain: s.builders[1].chain() };
    let base = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 20);
    let (table, heads) = (Agreement::present_table(&s.nodes[0]), heads_below(&s, &[0, 1, 2], base));
    leave(&mut s, 1);
    let end = s.submitted[1].len() as u64;
    run_on(&mut s, 200);
    let _ = admit(&mut s, 0, 1, 1);
    let at = *s.submitted_at[0].last().expect("the admit");
    run_on(&mut s, 300);
    restart_member_1(&mut s, &[0, 1, 2], &[0, 2]);
    let mut cfg = s.base.clone();
    cfg.members = [0, 2].map(|i| s.keys.key(i)).to_vec();
    cfg.members.sort();
    super::gaps::parts(&mut cfg);
    s.nodes[1] = Node::awaiting_base(cfg, Box::new(s.keys.signer(1)), Box::new(s.keys.clone()), HostTime(s.now));
    s.nodes[1].let_in(at);
    s.nodes[1].rebase(crate::JoinBase { frame: base, table, heads });
    s.drop_if = Some(Box::new(move |_, to, w| {
        let is_old = |e: &pe_seams::SignedEntry| e.entry.author == k1 && e.entry.chain == old.chain;
        to == 1 && matches!(w, crate::codec::Wire::Entries(es) if es.iter().any(is_old))
    }));
    run_on(&mut s, 20_000);
    assert_ne!(s.nodes[1].linked_seq(&old), end, "it is there already: it tests nothing");
    s.drop_if = None;
    run_on(&mut s, 5_000);
    assert_eq!(s.nodes[1].linked_seq(&old), end, "it has its old chain, with the leave");
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    for i in 0..3 {
        assert!(Agreement::present(&s.nodes[i]).contains(&k1), "member {i} counts it");
        let h = s.final_frame(i);
        assert!(h.0 + 60 > present.0, "member {i}'s h {h:?} at {present:?}, let in at {at:?}");
    }
}

/// (Case 26) Member 1 leaves and is let in again 200 ms later. Its new game gets a world from before the leaving, in which it still
/// is who it was. So it has to hear of its own leaving, which only its old chain has: else it goes on with the body it had, never
/// says where it is, and nobody has it. It asks for that by itself. And if the leaving is here before the entry that lets the new game in, that
/// doesn't end it. Red with its old chains left alone whatever its base, and with the new game told that it is out. If it is let in with another
/// role, it is told of that; red with the role it had forgotten in between.
#[test]
fn whoever_is_back_at_once_hears_of_their_own_leaving() {
    for (by_parts, comes_first) in [(false, false), (true, false), (false, true), (true, true)] {
        let what = format!("by parts {by_parts}, the leaving comes first {comes_first}");
        let mut s = Sim::build(3, 3, 936, |_, c| {
            if by_parts {
                super::gaps::parts(c);
            }
        });
        s.run(2_000);
        let k1 = s.keys.key(1);
        let old = pe_log::ChainKey { author: k1, chain: s.builders[1].chain() };
        let base = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 20);
        let (table, heads) = (Agreement::present_table(&s.nodes[0]), heads_below(&s, &[0, 1, 2], base));
        let leaving = leave(&mut s, 1);
        let (end, left) = (s.submitted[1].len() as u64, *s.submitted_at[1].last().expect("the leave"));
        let named = heads.iter().find(|h| h.chain == old.chain).map_or(0, |h| h.seq);
        assert!(base < left && named < end, "the world is from before the leaving");
        let last: Vec<EntryRef> = s.submitted[1][named as usize..].to_vec();
        run_on(&mut s, 200);
        let _ = admit(&mut s, 0, 1, if by_parts { 1 } else { pe_seams::ROLE_ADMIN });
        let at = *s.submitted_at[0].last().expect("the admit");
        run_on(&mut s, 300);
        restart_member_1(&mut s, &[0, 1, 2], &[0, 2]);
        // As a game gets it: its admission first, and then a world from before that.
        let mut cfg = s.base.clone();
        cfg.members = [0, 2].map(|i| s.keys.key(i)).to_vec();
        cfg.members.sort();
        if by_parts {
            super::gaps::parts(&mut cfg);
        }
        s.nodes[1] = Node::awaiting_base(cfg, Box::new(s.keys.signer(1)), Box::new(s.keys.clone()), HostTime(s.now));
        s.nodes[1].let_in(at);
        s.nodes[1].rebase(crate::JoinBase { frame: base, table, heads });
        s.events[1].clear();
        let let_in = |i: usize| Agreement::let_in_anew(&s.nodes[i]);
        assert_eq!([0, 1, 2].map(let_in), [None, Some(at), None], "{what}");
        let now = s.now / MS;
        if comes_first {
            // Nobody else is heard for a while, but for what the old game did last.
            s.links_down.extend([(0, 1, now, now + 500), (2, 1, now, now + 500)]);
            let es = last.iter().map(|id| s.nodes[2].entry_for_test(&old, id).expect("member 2 has it")).collect();
            let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(es)));
            let (from, at) = (s.keys.key(2), HostTime(s.now));
            s.nodes[1].receive(from, Lane::Action, &bytes, at).expect("no fault");
        }
        let mut alone = 0;
        for _ in 0..200 {
            run_on(&mut s, 10);
            let node = &s.nodes[1];
            alone += u32::from(node.linked_seq(&old) == end && !node.lets_in_for_test(at));
            assert!(Agreement::present(node).contains(&k1), "{what}: it goes on, at {} ms", s.now / MS - now);
        }
        run_on(&mut s, 3_000);
        assert!(alone > 0 || !comes_first, "{what}: the leaving came last, and it tests nothing");
        assert_eq!(s.nodes[1].linked_seq(&old), end, "{what}: it has its old chain, with the leave");
        assert!(!s.submitted[1].is_empty(), "{what}: it plays");
        let has = |i: usize, f: Frame| -> Vec<EntryRef> {
            let view = s.nodes[i].entries_at(f).unwrap_or_else(|| panic!("member {i} serves {f:?}"));
            view.iter().map(|e| e.id()).collect()
        };
        for f in (base.0..=at.0).map(Frame) {
            assert_eq!(has(1, f), has(2, f), "{what}: {f:?}, the new game and member 2");
        }
        assert!(has(1, left).contains(&leaving), "{what}");
        // What a game takes for its own end, or for another one in its place.
        let own = |e: &&AgreeEvent| match e {
            AgreeEvent::Left { member, .. }
            | AgreeEvent::Kicked { member, .. }
            | AgreeEvent::Joined { member, .. }
            | AgreeEvent::Returned { member, .. } => *member == k1,
            _ => false,
        };
        let told: Vec<_> = s.events[1].iter().filter(own).collect();
        assert!(told.is_empty(), "{what}: nor is it told that it isn't in: {told:?}");
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        for i in 0..3 {
            assert!(Agreement::present(&s.nodes[i]).contains(&k1), "{what}: member {i} counts it");
            let h = s.final_frame(i);
            assert!(h.0 + 60 > present.0, "{what}: member {i}'s h {h:?} at {present:?}, let in at {at:?}");
        }
        let role = |i: usize| Agreement::present_roles(&s.nodes[i]).into_iter().find(|(k, _)| *k == k1).map(|(_, r)| r);
        let roles: Vec<_> = (s.events[1].iter())
            .filter_map(|e| match e {
                AgreeEvent::RoleChanged { member, rights, .. } if *member == k1 => Some(*rights),
                _ => None,
            })
            .collect();
        if by_parts {
            assert_eq!(roles.last().copied(), role(2), "it is told the role it has now: {roles:?}");
        }
        // A removal of the new game ends that like any other.
        let kick = protocol(&mut s, 0, Remove { key: k1, reason: RemoveReason::Admin }.encode());
        run_on(&mut s, 1_000);
        let told: Vec<_> = s.events[1].iter().filter(own).cloned().collect();
        let kicked = AgreeEvent::Kicked { member: k1, at: kick, undone: false, reason: RemoveReason::Admin };
        assert_eq!(told, vec![kicked], "{what}");
    }
}

/// (Case 45, 890) Member 1 comes, plays, leaves and is let in again 200 ms later. Nothing has settled meanwhile, so its new game gets a world from before it came the first time. It has to hear
/// all of that visit and that it left, which only its old chain has. The same with two such visits (@engine-architect). Red with the old chain asked for only by whoever is a member where the world begins.
#[test]
fn whoever_is_back_at_once_hears_of_a_visit_that_began_after_their_world() {
    for (by_parts, visits) in [(false, 1), (true, 1), (true, 2)] {
        let mut s = Sim::build(3, 3, 937, |_, c| {
            if by_parts {
                super::gaps::parts(c);
            }
        });
        // A new game of member 1's, the `n`th, let in at `at`, with a world from `base`.
        let begins = |s: &mut Sim, at: Frame, base: &crate::JoinBase, n: u32| {
            let mut cfg = s.base.clone();
            cfg.members = [0, 2].map(|i| s.keys.key(i)).to_vec();
            cfg.members.sort();
            if by_parts {
                super::gaps::parts(&mut cfg);
            }
            s.nodes[1] =
                Node::awaiting_base(cfg, Box::new(s.keys.signer(1)), Box::new(s.keys.clone()), HostTime(s.now));
            s.builders[1] = EntryBuilder::restarted(&s.keys, 1, n);
            s.submitted[1].clear();
            s.submitted_at[1].clear();
            s.cut_off = None;
            s.nodes[1].let_in(at);
            s.nodes[1].rebase(base.clone());
            s.every_ms[1] = s.every_ms[0];
            s.events[1].clear();
        };
        s.run(2_000);
        let k1 = s.keys.key(1);
        leave(&mut s, 1);
        run_on(&mut s, 300);
        let frame = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 5);
        let (table, heads) = (Agreement::present_table(&s.nodes[0]), heads_below(&s, &[0, 1, 2], frame));
        let base = crate::JoinBase { frame, table, heads };
        run_on(&mut s, 200);
        let (mut old, mut left) = (Vec::new(), base.frame);
        for n in 1..=visits {
            let _ = admit(&mut s, 0, 1, pe_seams::ROLE_ADMIN);
            let at = *s.submitted_at[0].last().expect("the admit");
            assert!(left < at, "by parts {by_parts}: it tests nothing");
            run_on(&mut s, 300);
            begins(&mut s, at, &base, n);
            run_on(&mut s, 1_500);
            let chain = pe_log::ChainKey { author: k1, chain: s.builders[1].chain() };
            let leaving = leave(&mut s, 1);
            left = *s.submitted_at[1].last().expect("the leave");
            old.push((chain, s.submitted[1].len() as u64, leaving, left));
            run_on(&mut s, 200);
        }
        let _ = admit(&mut s, 0, 1, pe_seams::ROLE_ADMIN);
        let at = *s.submitted_at[0].last().expect("the admit");
        run_on(&mut s, 300);
        begins(&mut s, at, &base, visits + 1);
        run_on(&mut s, 5_000);
        // What was before it came is its last game's word.
        let states = |f: u64| s.nodes[1].states_at(Frame(f.next_multiple_of(G)));
        assert_eq!((states(left.0 - G), states(at.0 + 1)), (false, by_parts), "by parts {by_parts}");
        let has = |i: usize, f: Frame| -> Vec<EntryRef> {
            let view = s.nodes[i].entries_at(f).unwrap_or_else(|| panic!("member {i} serves {f:?}"));
            view.iter().map(|e| e.id()).collect()
        };
        for f in (base.frame.0..=at.0).map(Frame) {
            assert_eq!(has(1, f), has(2, f), "by parts {by_parts}: {f:?}, the new game and member 2");
        }
        for (chain, end, leaving, left) in old {
            assert!(end > 3, "by parts {by_parts}: it tests nothing");
            assert_eq!(s.nodes[1].linked_seq(&chain), end, "by parts {by_parts}: it has its old chain, with the leave");
            assert!(has(1, left).contains(&leaving), "by parts {by_parts}");
        }
        assert!(!s.submitted[1].is_empty(), "by parts {by_parts}: it plays");
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        for i in 0..3 {
            assert!(Agreement::present(&s.nodes[i]).contains(&k1), "by parts {by_parts}: member {i} counts it");
            let h = s.final_frame(i);
            assert!(h.0 + 60 > present.0, "by parts {by_parts}: member {i}'s h {h:?} at {present:?}, let in at {at:?}");
        }
    }
}

/// Member 1's `n`th new game begins, let in at `at`, with the world `base`.
fn member_1_is_back(s: &mut Sim, n: u32, at: Frame, base: crate::JoinBase) {
    let mut cfg = s.base.clone();
    cfg.members = [0, 2].map(|i| s.keys.key(i)).to_vec();
    cfg.members.sort();
    super::gaps::parts(&mut cfg);
    s.nodes[1] = Node::awaiting_base(cfg, Box::new(s.keys.signer(1)), Box::new(s.keys.clone()), HostTime(s.now));
    s.builders[1] = EntryBuilder::restarted(&s.keys, 1, n);
    s.submitted[1].clear();
    s.submitted_at[1].clear();
    s.cut_off = None;
    s.nodes[1].let_in(at);
    s.nodes[1].rebase(base);
    s.every_ms[1] = s.every_ms[0];
    s.events[1].clear();
}

/// (Case 46, 1067) Member 1 comes and goes many times, and is let in again 200 ms later each time, into a world from right before it left. Each new game hears of the last leaving, also once it has had more
/// earlier games than others' receipts are kept for. Red with places kept for the chains that the start already names: then the last one gets none if more than seven of the earlier ones come before it.
#[test]
fn whoever_was_here_often_hears_that_they_left_the_last_time_too() {
    let mut s = Sim::build(3, 3, 938, |_, c| super::gaps::parts(c));
    s.run(2_000);
    let k1 = s.keys.key(1);
    let mut ended: Vec<pe_seams::ChainHead> = Vec::new();
    for n in 1..=40 {
        let chain = s.builders[1].chain();
        let earlier = ended.iter().filter(|h| h.chain < chain).count();
        let frame = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 20);
        let mut heads = heads_below(&s, &[0, 1, 2], frame);
        heads.extend(ended.iter().copied());
        heads.sort();
        let base = crate::JoinBase { frame, table: Agreement::present_table(&s.nodes[0]), heads };
        let leaving = leave(&mut s, 1);
        let (end, left) = (s.submitted[1].len() as u64, *s.submitted_at[1].last().expect("the leave"));
        ended.push(pe_seams::ChainHead { chain, author: k1, seq: end, entry: leaving });
        run_on(&mut s, 200);
        let _ = admit(&mut s, 0, 1, pe_seams::ROLE_ADMIN);
        let at = *s.submitted_at[0].last().expect("the admit");
        run_on(&mut s, 300);
        member_1_is_back(&mut s, n, at, base);
        run_on(&mut s, 5_000);
        let key = pe_log::ChainKey { author: k1, chain };
        let what = format!("game {n}, {earlier} of {} earlier ones before the last", ended.len() - 1);
        assert_eq!(s.nodes[1].linked_seq(&key), end, "{what}: it has its last chain, with the leave");
        let view = s.nodes[1].entries_at(left).unwrap_or_else(|| panic!("{what}: serves {left:?}"));
        assert!(view.iter().any(|e| e.id() == leaving), "{what}: the leave counts");
        assert!((0..3).all(|i| Agreement::present(&s.nodes[i]).contains(&k1)), "{what}: all count it");
        if earlier >= 8 {
            println!("{what}");
            return;
        }
    }
    panic!("it tests nothing");
}

/// (@chunks-reviewer) Nothing has settled since before member 1 came the first time, and they have been here twelve times since: more visits to hear of than others' receipts are kept for at once. The last one comes
/// after the others, within ten seconds, and nobody waits for them any longer than that.
#[test]
fn whoever_was_here_twelve_times_since_their_world_hears_of_all_of_it() {
    let mut s = Sim::build(3, 3, 939, |_, c| super::gaps::parts(c));
    s.run(2_000);
    let k1 = s.keys.key(1);
    leave(&mut s, 1);
    run_on(&mut s, 300);
    let frame = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 5);
    let (table, heads) = (Agreement::present_table(&s.nodes[0]), heads_below(&s, &[0, 1, 2], frame));
    let first = crate::JoinBase { frame, table, heads };
    let mut ended: Vec<pe_seams::ChainHead> = Vec::new();
    let mut last = None;
    for n in 1..=13 {
        run_on(&mut s, 200);
        let _ = admit(&mut s, 0, 1, pe_seams::ROLE_ADMIN);
        let at = *s.submitted_at[0].last().expect("the admit");
        run_on(&mut s, 300);
        if n == 13 {
            member_1_is_back(&mut s, n, at, first.clone());
            break;
        }
        let frame = Frame(at.0 - 1);
        let mut heads = heads_below(&s, &[0, 2], frame);
        heads.extend(first.heads.iter().filter(|h| h.author == k1).chain(&ended).copied());
        heads.sort();
        let table = Agreement::present_table(&s.nodes[0]);
        member_1_is_back(&mut s, n, at, crate::JoinBase { frame, table, heads });
        run_on(&mut s, 1_500);
        let chain = pe_log::ChainKey { author: k1, chain: s.builders[1].chain() };
        let entry = leave(&mut s, 1);
        let seq = s.submitted[1].len() as u64;
        ended.push(pe_seams::ChainHead { chain: chain.chain, author: k1, seq, entry });
        last = Some((chain, seq));
    }
    let began = s.now;
    let (chain, end) = last.expect("a visit");
    while s.nodes[1].linked_seq(&chain) != end && s.now < began + 60_000 * MS {
        run_on(&mut s, 50);
    }
    let took = (s.now - began) / MS;
    let come =
        ended.iter().filter(|h| s.nodes[1].linked_seq(&pe_log::ChainKey { author: k1, chain: h.chain }) == h.seq);
    println!("the last leaving is there after {took} ms, {} of 12 visits are", come.count());
    assert!(took < 10_000, "the last leaving came after {took} ms");
    run_on(&mut s, 5_000);
    for h in &ended {
        let key = pe_log::ChainKey { author: k1, chain: h.chain };
        assert_eq!(s.nodes[1].linked_seq(&key), h.seq, "every visit is there");
    }
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    for i in 0..3 {
        assert!(Agreement::present(&s.nodes[i]).contains(&k1), "member {i} counts it");
        let h = s.final_frame(i);
        assert!(h.0 + 60 > present.0, "member {i}'s h {h:?} at {present:?}");
    }
}
