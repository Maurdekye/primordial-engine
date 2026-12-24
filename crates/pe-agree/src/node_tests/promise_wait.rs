//! When a player's announcement counts, and what it may prove. An announcement says "in the game I was let into at `back` I sign
//! nothing more below `next`, beyond these chains' ends". A member that didn't know yet that the player had left and come
//! back held it against what the player did in its earlier game, called an honest player a cheater and had it removed for
//! good. A joining player's game knew it least of all, but one that had been cut off for a minute did it too.
//!
//! Two things guard against it, and each row's red names the one it is about: a node that doesn't know the membership yet judges
//! nobody ([`Node::membership_unknown`]), and an announcement names its admission (`Node::same_membership`). Either one keeps
//! the two rows of a joiner without its world green, so those are red without the first only on a tree without the second.

use super::admission::{heads_below, restart_member_1};
use super::*;
use crate::codec::{Heads, Wire, encode};
use pe_seams::{ChainHead, EntrySource, Remove, RemoveReason};

/// Two members, 0 and 1. Member 1 played, left, was let in again by member 0 and plays on in a new process, on a new
/// chain. Member 2 has been let in and doesn't run yet.
struct Again {
    s: Sim,
    /// What member 1 did in its first game, in order; and its first chain's end.
    old: Vec<SignedEntry>,
    end: ChainHead,
    /// The stamp of the `Admit` that let it in again.
    admitted: Frame,
}

fn run_for(s: &mut Sim, ms: i64) {
    let t = s.now / MS;
    s.run(t + ms);
}

fn present(s: &Sim) -> Frame {
    s.clock.frame_at(HostTime(s.now)).unwrap()
}

fn again(seed: u64) -> Again {
    let mut s = Sim::with_joiners(3, 2, seed);
    s.run(2_000);
    let k1 = s.keys.key(1);
    let _ = leave(&mut s, 1);
    run_for(&mut s, 1_500);
    let of_1 = |s: &Sim, to: Frame| -> Vec<SignedEntry> {
        let at = |f: u64| s.nodes[0].entries_at(Frame(f)).map(|v| v.to_vec()).unwrap_or_default();
        (0..to.0).flat_map(at).filter(|e| e.entry.author == k1).collect()
    };
    let old = of_1(&s, present(&s));
    let last = old.last().expect("its leave");
    let end = ChainHead { chain: last.entry.chain, author: k1, seq: last.entry.seq, entry: last.id() };
    s.cut_off = Some(1);
    run_for(&mut s, 1_000);
    let _ = admit(&mut s, 0, 1, 1);
    let admitted = *s.submitted_at[0].last().unwrap();
    run_for(&mut s, 1_000);
    restart_member_1(&mut s, &[0, 1], &[0]);
    run_for(&mut s, 2_000);
    assert!(!s.submitted[1].is_empty(), "member 1 plays again");
    let _ = admit(&mut s, 0, 2, 1);
    run_for(&mut s, 500);
    Again { s, old, end, admitted }
}

impl Again {
    /// Member 2's node as it joins: it knows the session's first members and has no world. The simulation leaves it alone
    /// (`absent`), so it gets what a test hands it.
    fn join(&mut self) {
        let s = &mut self.s;
        let cfg = s.base.clone();
        s.nodes[2] = Node::awaiting_base(cfg, Box::new(s.keys.signer(2)), Box::new(s.keys.clone()), HostTime(s.now));
    }

    /// Member 1's announcement now.
    fn heads(&self) -> Heads {
        self.s.nodes[1].announcements().pop().expect("its own is the last")
    }

    fn give(&mut self, from: usize, lane: Lane, wire: Wire) {
        let (key, now) = (self.s.keys.key(from), HostTime(self.s.now));
        self.s.nodes[2].receive(key, lane, &Bytes::from(encode(&wire)), now).expect("taken");
    }

    /// Member 2 gets the world at `at`, as member 0 has it.
    fn base(&mut self, at: Frame) {
        let table = Agreement::present_table(&self.s.nodes[0]);
        let mut heads = heads_below(&self.s, &[0, 1], at);
        heads.push(self.end);
        self.s.nodes[2].rebase(crate::JoinBase { frame: at, table, heads });
    }

    /// How often member 2 called member 1 a cheater since this was last asked.
    fn proofs(&mut self) -> usize {
        let k1 = self.s.keys.key(1);
        let events = self.s.nodes[2].events();
        events.iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { author, .. } if *author == k1)).count()
    }

    /// An entry of member 1's first game, a second into it.
    fn early(&self) -> SignedEntry {
        self.old.iter().find(|e| e.entry.stamp.0 > 30).expect("one").clone()
    }
}

/// (Three long sessions of 2026-12-22 and 23) A joining player's game gets the announcement of a player who left and came
/// back, "nothing more of mine below this frame", and an entry of that player's first game, in either order, before its own
/// world is in. Nothing is wrong with either, so it accuses nobody: not then, and not once it has the world and gets the next
/// announcement. Red without `membership_unknown`: the player is called a cheater at once, and the joining player, an
/// admin, has it removed for good.
#[test]
fn a_joiner_without_its_world_accuses_nobody_who_left_and_came_back() {
    for entry_first in [false, true] {
        let mut a = again(710 + u64::from(entry_first));
        a.join();
        let (heads, early) = (a.heads(), a.early());
        assert!(early.entry.stamp < a.admitted && a.admitted < heads.next, "{early:?}, {heads:?}");
        assert!(heads.chains.iter().all(|c| c.chain != early.entry.chain), "the new game names no old chain");
        let mut told = [(1, Lane::Protocol, Wire::Heads(heads)), (0, Lane::Action, Wire::Entries(vec![early]))];
        if entry_first {
            told.reverse();
        }
        for (from, lane, wire) in told {
            a.give(from, lane, wire);
        }
        assert_eq!(a.proofs(), 0, "entry first: {entry_first}, before the world is in");
        let at = Frame(present(&a.s).0 - 30);
        a.base(at);
        run_for(&mut a.s, 500);
        let next = a.heads();
        a.give(1, Lane::Protocol, Wire::Heads(next));
        assert_eq!(a.proofs(), 0, "entry first: {entry_first}, with the world in");
    }
}

/// The same with a proof: what another joining player, wrong in the same way, sends on. Red without `membership_unknown` in
/// `take_promise_proof`.
#[test]
fn a_joiner_without_its_world_takes_no_proof_against_one_who_came_back() {
    let mut a = again(712);
    a.join();
    let (heads, entry) = (a.heads(), a.early());
    a.give(0, Lane::Protocol, Wire::PromiseProof { heads, entry });
    assert_eq!(a.proofs(), 0, "before the world is in");
    let at = Frame(present(&a.s).0 - 30);
    a.base(at);
    run_for(&mut a.s, 500);
    let next = a.heads();
    a.give(1, Lane::Protocol, Wire::Heads(next));
    assert_eq!(a.proofs(), 0, "with the world in");
}

/// A real broken promise isn't lost by waiting: member 1 signs an entry below what it announced, in its present game, and
/// member 2 gets both before its world. It says nothing then; with the world in, member 1's next announcement is checked
/// against what is held, and member 2 says so once.
#[test]
fn a_promise_broken_while_a_joiner_waits_is_found_with_the_next_announcement() {
    let mut a = again(713);
    // It plays no more, so its chain's next place stays free for the lie.
    a.s.every_ms[1] = 0;
    run_for(&mut a.s, 500);
    a.join();
    let heads = a.heads();
    let mut twin = a.s.builders[1].clone();
    let lie = twin.next(Class::Input, Frame(present(&a.s).0 - 5), Bytes::from(vec![9u8; 8]));
    assert!(lie.entry.stamp < heads.next, "a lie: {lie:?}, {heads:?}");
    a.give(1, Lane::Protocol, Wire::Heads(heads));
    a.give(1, Lane::Action, Wire::Entries(vec![lie]));
    assert_eq!(a.proofs(), 0, "nobody is judged before the world is in");
    let at = Frame(present(&a.s).0 - 30);
    a.base(at);
    for told in [1, 0, 0] {
        run_for(&mut a.s, 500);
        let next = a.heads();
        a.give(1, Lane::Protocol, Wire::Heads(next));
        assert_eq!(a.proofs(), told, "found with the first announcement, and told once");
    }
}

/// Three members. Member 2 is the judge: it hears nothing more from 2 s on, and a test hands it what it gets. Meanwhile
/// member 1 goes on playing, leaves, is let in again by member 0 and plays (`plays`) or idles in a new process, on a new
/// chain.
struct Behind {
    s: Sim,
    /// What member 1 did in its first game after the judge was cut off, its leave last.
    missed: Vec<SignedEntry>,
    /// What member 0 did since, the `Admit` among it.
    of_0: Vec<SignedEntry>,
    admitted: Frame,
}

/// `early`: member 1 has played before the judge was cut off.
fn behind(seed: u64, early: bool, plays: bool) -> Behind {
    let mut s = Sim::new(3, seed);
    if !early {
        s.every_ms[1] = 0;
    }
    s.run(2_000);
    s.absent[2] = true;
    s.every_ms[1] = 50;
    run_for(&mut s, 1_000);
    let _ = leave(&mut s, 1);
    run_for(&mut s, 1_500);
    s.cut_off = Some(1);
    run_for(&mut s, 1_000);
    let _ = admit(&mut s, 0, 1, 1);
    let admitted = *s.submitted_at[0].last().unwrap();
    run_for(&mut s, 1_000);
    let (k0, k1) = (s.keys.key(0), s.keys.key(1));
    let since = |s: &Sim, k: MemberKey| -> Vec<SignedEntry> {
        let at = |f: u64| s.nodes[0].entries_at(Frame(f)).map(|v| v.to_vec()).unwrap_or_default();
        let all = (0..present(s).0).flat_map(at).filter(|e| e.entry.author == k);
        all.filter(|e| !s.nodes[2].holds(&e.id())).collect()
    };
    let missed = since(&s, k1);
    assert_eq!(missed[0].entry.seq == 1, !early, "the judge has the beginning");
    restart_member_1(&mut s, &[0, 1], &[0, 2]);
    if !plays {
        s.every_ms[1] = 0;
    }
    run_for(&mut s, 2_000);
    let of_0 = since(&s, k0);
    assert!(of_0.iter().any(|e| e.entry.stamp == admitted), "the Admit is among them");
    Behind { s, missed, of_0, admitted }
}

/// A link of the judge's: what it is handed, from whom.
fn give(s: &mut Sim, from: usize, lane: Lane, wire: Wire) {
    let (key, now) = (s.keys.key(from), HostTime(s.now));
    s.nodes[2].receive(key, lane, &Bytes::from(encode(&wire)), now).expect("taken");
}

/// The judge is handed `es` by member 0 and takes them all in: what it is handed at once waits for its check budget.
fn give_all(s: &mut Sim, es: Vec<SignedEntry>) {
    let ids: Vec<_> = es.iter().map(|e| e.id()).collect();
    give(s, 0, Lane::Action, Wire::Entries(es));
    takes_in(s, &ids);
}

fn takes_in(s: &mut Sim, ids: &[EntryRef]) {
    for _ in 0..50 {
        if ids.iter().all(|id| s.nodes[2].holds(id)) {
            return;
        }
        run_for(s, 100);
        let (now, clock) = (HostTime(s.now), s.clock);
        let _ = s.nodes[2].tick(now, &clock);
    }
    panic!("the judge didn't take in what it was handed");
}

fn heads_of(s: &Sim, i: usize) -> Heads {
    s.nodes[i].announcements().pop().expect("its own is the last")
}

/// The announcement of member 1's that member `i` goes by.
fn goes_by(s: &Sim, i: usize) -> Option<Heads> {
    s.nodes[i].announcements().into_iter().find(|h| h.author == s.keys.key(1))
}

impl Behind {
    /// How often the judge called member 1 a cheater since this was last asked.
    fn proofs(&mut self) -> usize {
        let k1 = self.s.keys.key(1);
        let mut events = std::mem::take(&mut self.s.events[2]);
        events.extend(self.s.nodes[2].events());
        events.iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { author, .. } if *author == k1)).count()
    }

    /// The judge is back in the session: it catches up, member 1's announcements count for it, the settled frame goes on
    /// for everybody and all serve the same. Then member 1 breaks its promise in its present game, and the judge says so once.
    fn ends_well(mut self, what: &str) {
        let s = &mut self.s;
        s.absent[2] = false;
        run_for(s, 5_000);
        let now = present(s);
        for i in 0..3 {
            let h = s.final_frame(i);
            assert!(h.0 + 60 > now.0, "{what}: member {i} settled up to {h:?}, the present is {now:?}");
        }
        for i in [0, 2] {
            let back = goes_by(s, i).map(|h| h.back);
            assert_eq!(back, Some(self.admitted), "{what}: member 1's announcements count for member {i}");
        }
        s.assert_same_served_below(&[0, 2], s.final_frame(0).min(s.final_frame(2)));
        assert_eq!(self.proofs(), 0, "{what}: nobody lied");
        let s = &mut self.s;
        s.every_ms[1] = 0;
        run_for(s, 500);
        let mut twin = s.builders[1].clone();
        let next = goes_by(s, 2).expect("counted").next;
        let lie = twin.next(Class::Input, Frame(next.0 - 1), Bytes::from(vec![9u8; 8]));
        give(s, 1, Lane::Action, Wire::Entries(vec![lie]));
        run_for(s, 1_000);
        assert_eq!(self.proofs(), 1, "{what}: a real broken promise is found, once");
    }
}

/// (A session of 2026-12-23: a member for eleven minutes, out of touch for one) The judge has been a member all along and
/// hasn't folded the `Admit` that let member 1 in again: it hasn't come, or it is held and what is before it hasn't.
/// It gets member 1's new announcement and what member 1 did in its first game, in either order, or somebody's proof made
/// of the two. The announcement names an admission the judge doesn't know, so it doesn't count. Red with the waiting alone
/// (`membership_unknown`), and with announcements taken whatever they name: the judge isn't waiting for anything.
#[test]
fn a_member_who_missed_a_return_accuses_nobody() {
    for case in 0..6 {
        let (held, order) = (case >= 3, case % 3);
        let mut b = behind(720 + case, true, true);
        let what = format!("the Admit held: {held}, order {order}");
        if held {
            let admit = b.of_0.iter().find(|e| e.entry.stamp == b.admitted).expect("the Admit").clone();
            give_all(&mut b.s, vec![admit]);
        }
        let heads = heads_of(&b.s, 1);
        assert_eq!(heads.back, b.admitted, "it names its admission");
        let old = b.missed[..b.missed.len() - 1].to_vec();
        let last = old.last().expect("some").clone();
        match order {
            0 => {
                give(&mut b.s, 1, Lane::Protocol, Wire::Heads(heads));
                give_all(&mut b.s, old);
            }
            1 => {
                give_all(&mut b.s, old);
                give(&mut b.s, 1, Lane::Protocol, Wire::Heads(heads));
            }
            _ => {
                give(&mut b.s, 0, Lane::Protocol, Wire::PromiseProof { heads, entry: last.clone() });
                assert!(b.s.nodes[2].holds(&last.id()), "{what}: the entry in a proof is taken in all the same");
            }
        }
        assert_eq!(b.proofs(), 0, "{what}");
        assert_ne!(goes_by(&b.s, 2).map(|h| h.back), Some(b.admitted), "{what}: it doesn't count yet");
        b.ends_well(&what);
    }
}

/// The judge has folded the `Admit`, but member 1's leave is still missing, with the end of its first chain. For the judge
/// member 1 never left, so the `Admit` opened nothing there. Whether it holds something of the first game (`early`) or
/// gets it only after the announcement, it accuses nobody, and it goes by that announcement no more once it has. Red
/// without [`Node::played_before`] and the lower bound from `back`.
#[test]
fn a_member_who_missed_a_leave_accuses_nobody() {
    for case in 0..8 {
        let (early, plays, entry_first) = (case & 1 == 0, case & 2 == 0, case & 4 != 0);
        let mut b = behind(730 + case, early, plays);
        let what = format!("early {early}, plays {plays}, entry first {entry_first}");
        let of_0 = b.of_0.clone();
        give_all(&mut b.s, of_0);
        let heads = heads_of(&b.s, 1);
        assert_eq!(heads.chains.is_empty(), !plays, "{what}: {heads:?}");
        let old = b.missed[..b.missed.len() / 2].to_vec();
        let next_missing = b.missed[b.missed.len() / 2].entry.stamp;
        if entry_first {
            give_all(&mut b.s, old);
            give(&mut b.s, 1, Lane::Protocol, Wire::Heads(heads));
        } else {
            give(&mut b.s, 1, Lane::Protocol, Wire::Heads(heads));
            give_all(&mut b.s, old);
        }
        assert_eq!(b.proofs(), 0, "{what}");
        assert_ne!(goes_by(&b.s, 2).map(|h| h.back), Some(b.admitted), "{what}: it doesn't count yet");
        let heads = heads_of(&b.s, 0);
        give(&mut b.s, 0, Lane::Protocol, Wire::Heads(heads));
        let (now, clock) = (HostTime(b.s.now), b.s.clock);
        let _ = b.s.nodes[2].tick(now, &clock);
        let h = b.s.final_frame(2);
        assert!(h <= next_missing, "{what}: settled up to {h:?} without what member 1 did at {next_missing:?}");
        b.ends_well(&what);
    }
}

/// As above, and what the judge has of member 1's first game is on disk, to its last entry: so it is after a change of
/// base where the chain links on from there. Red with only the entries in memory looked at: the new game's announcement
/// counts, though the judge doesn't know yet that member 1 left.
#[test]
fn a_first_game_that_is_only_on_disk_counts_as_played() {
    let mut b = behind(745, true, true);
    let k1 = b.s.keys.key(1);
    let of_0 = b.of_0.clone();
    give_all(&mut b.s, of_0);
    assert!(b.s.nodes[2].move_to_disk(&k1) > 10, "the judge has the beginning of the first game");
    let heads = heads_of(&b.s, 1);
    assert_eq!(heads.back, b.admitted);
    give(&mut b.s, 1, Lane::Protocol, Wire::Heads(heads));
    assert_ne!(goes_by(&b.s, 2).map(|h| h.back), Some(b.admitted), "the first game's end is missing here");
    assert_eq!(b.proofs(), 0, "nobody lied");
}

/// Who is a member, as member `i` was told of `k` since this was last asked.
fn told_of(s: &mut Sim, i: usize, k: MemberKey) -> Vec<AgreeEvent> {
    let mut events = std::mem::take(&mut s.events[i]);
    events.extend(s.nodes[i].events());
    events.retain(|e| {
        matches!(e, AgreeEvent::Joined { member, .. } | AgreeEvent::Left { member, .. } | AgreeEvent::Kicked { member, .. }
            | AgreeEvent::Returned { member, .. } if *member == k)
    });
    events
}

/// (The two-minute case of 2026-12-23: the two never got their direct link back) The judge was away while member 1 left and
/// was let in again, and learns of both at one step: member 1 is a member before and after. It is told that member 1 came
/// back, once, so the app takes the new game's link for member 1's. Twice let in, it is told of the last. A member that was
/// there is told of each by itself. Red with only a `Return` told of.
#[test]
fn a_member_who_was_away_is_told_that_another_came_back_as_a_new_game() {
    for twice in [false, true] {
        let mut b = behind(746 + u64::from(twice), true, true);
        let (k0, k1) = (b.s.keys.key(0), b.s.keys.key(1));
        if twice {
            let _ = leave(&mut b.s, 1);
            run_for(&mut b.s, 1_500);
            b.s.cut_off = Some(1);
            run_for(&mut b.s, 1_000);
            let _ = admit(&mut b.s, 0, 1, 1);
            b.admitted = *b.s.submitted_at[0].last().unwrap();
            run_for(&mut b.s, 1_000);
            b.s.submitted[1].clear();
            b.s.submitted_at[1].clear();
            b.s.cut_off = None;
            b.s.builders[1] = EntryBuilder::restarted(&b.s.keys, 1, 2);
            starts(&mut b.s, 1, &[0], &[0, 2]);
            b.s.every_ms[1] = 50;
            run_for(&mut b.s, 1_000);
        }
        let _ = told_of(&mut b.s, 2, k1);
        let at = |f: u64| b.s.nodes[0].entries_at(Frame(f)).map(|v| v.to_vec()).unwrap_or_default();
        let all: Vec<_> = (0..present(&b.s).0).flat_map(at).filter(|e| !b.s.nodes[2].holds(&e.id())).collect();
        let (of_0, of_1): (Vec<_>, Vec<_>) = all.into_iter().partition(|e| e.entry.author == k0);
        // What let it in first, then its leaving: only that one opens it anew.
        for es in of_0.chunks(50).chain(of_1.chunks(50)) {
            give_all(&mut b.s, es.to_vec());
        }
        let told = told_of(&mut b.s, 2, k1);
        let came = AgreeEvent::Returned { member: k1, at: b.admitted, by: k0, undone: false };
        assert_eq!(told.last(), Some(&came), "twice {twice}: {told:?}");
        // Its two leavings come in one after the other, or at one step.
        assert!((1..=1 + usize::from(twice)).contains(&told.len()), "twice {twice}: {told:?}");
        assert!(
            told.iter().all(|e| matches!(e, AgreeEvent::Returned { undone: false, .. })),
            "twice {twice}: {told:?}"
        );
        let there = told_of(&mut b.s, 0, k1);
        assert!(!there.iter().any(|e| matches!(e, AgreeEvent::Returned { .. })), "twice {twice}: {there:?}");
        b.ends_well(&format!("twice {twice}"));
    }
}

/// Two admins let a player in at once, and the first of them turns out to have been kicked just before. The player is a
/// member by the second from then on, and it is the same game: nobody is told that it came back, so its link stands. Red
/// with every later `Admit` told of.
#[test]
fn a_player_whose_first_admission_turns_out_void_has_not_come_back() {
    let mut s = Sim::with_joiners(4, 3, 749);
    s.run(2_000);
    let k3 = s.keys.key(3);
    s.slow_links = vec![(0, 1, 400, 0), (1, 0, 400, 0)];
    s.mute = Some((2, s.now / MS, s.now / MS + 2_500));
    let _ = super::remove::remove(&mut s, 2, 0, RemoveReason::Admin);
    run_for(&mut s, 60);
    let _ = admit(&mut s, 0, 3, 1);
    let first = *s.submitted_at[0].last().unwrap();
    run_for(&mut s, 60);
    let _ = admit(&mut s, 1, 3, 1);
    let second = *s.submitted_at[1].last().unwrap();
    assert!(first < second, "{first:?}, {second:?}");
    let opening = |s: &Sim| Agreement::membership_of(&s.nodes[1], k3).and_then(|m| m.opened).map(|o| o.at.0);
    run_for(&mut s, 1_500);
    assert_eq!(opening(&s), Some(first), "a member by the first");
    let _ = told_of(&mut s, 1, k3);
    run_for(&mut s, 3_000);
    assert_eq!(opening(&s), Some(second), "by the second, now that the kick is known");
    assert_eq!(told_of(&mut s, 1, k3), vec![]);
}

/// Member 2 is let in after member 1 came back, and takes a world from before member 1 left. It never met the old game, so
/// it isn't told that member 1 came back: its app would close the link to the only game it knows. Red if it is told
/// whatever it was let in at.
#[test]
fn a_joiner_let_in_after_another_came_back_is_not_told_of_it() {
    let mut a = again(751);
    let (k0, k1) = (a.s.keys.key(0), a.s.keys.key(1));
    a.join();
    let own = a.s.let_in[2].expect("let in");
    assert!(own > a.admitted, "{own:?}, {:?}", a.admitted);
    a.s.nodes[2].let_in(own);
    let before = Frame(a.old[a.old.len() / 2].entry.stamp.0);
    let table = GovTable::of_rights(Frame(0), [(k0, pe_seams::ROLE_ADMIN | 1), (k1, pe_seams::ROLE_ADMIN | 1)]);
    let mut heads = heads_below(&a.s, &[0], before);
    let last = a.old.iter().rfind(|e| e.entry.stamp < before).expect("one");
    heads.push(ChainHead { chain: a.end.chain, author: k1, seq: last.entry.seq, entry: last.id() });
    a.s.nodes[2].rebase(crate::JoinBase { frame: before, table, heads });
    let at = |f: u64| a.s.nodes[0].entries_at(Frame(f)).map(|v| v.to_vec()).unwrap_or_default();
    let all: Vec<_> = (before.0..present(&a.s).0).flat_map(at).collect();
    let (of_0, of_1): (Vec<_>, Vec<_>) = all.into_iter().partition(|e| e.entry.author == k0);
    for es in of_0.chunks(50).chain(of_1.chunks(50)) {
        give_all(&mut a.s, es.to_vec());
    }
    let opening = Agreement::membership_of(&a.s.nodes[2], k1).and_then(|m| m.opened).map(|o| o.at.0);
    assert_eq!(opening, Some(a.admitted), "it knows of the leaving and the return");
    let told = told_of(&mut a.s, 2, k1);
    assert!(!told.iter().any(|e| matches!(e, AgreeEvent::Returned { .. })), "{told:?}");
    joins_the_rest(a, "let in after the return");
}

/// Member 1's new game takes a world from before its own leaving, and gets what let it in before the leaving. It is told
/// nothing of itself: "came back" would say that another game took its place, and end it for good. Red with its own key
/// told of too, whatever this game was let in at.
#[test]
fn a_new_game_with_a_world_from_before_its_leaving_is_told_nothing_of_itself() {
    let mut a = again(748);
    let (k0, k1) = (a.s.keys.key(0), a.s.keys.key(1));
    a.s.every_ms[1] = 0;
    let before = Frame(a.old[a.old.len() / 2].entry.stamp.0);
    let table = GovTable::of_rights(Frame(0), [(k0, pe_seams::ROLE_ADMIN | 1), (k1, pe_seams::ROLE_ADMIN | 1)]);
    let mut heads = heads_below(&a.s, &[0], before);
    let last = a.old.iter().rfind(|e| e.entry.stamp < before).expect("one");
    heads.push(ChainHead { chain: a.end.chain, author: k1, seq: last.entry.seq, entry: last.id() });
    let at = |f: u64| a.s.nodes[0].entries_at(Frame(f)).map(|v| v.to_vec()).unwrap_or_default();
    let all: Vec<_> = (before.0..present(&a.s).0).flat_map(at).collect();
    let (of_0, of_1): (Vec<_>, Vec<_>) = all.into_iter().partition(|e| e.entry.author == k0);
    let _ = told_of(&mut a.s, 1, k1);
    a.s.nodes[1].rebase(crate::JoinBase { frame: before, table, heads });
    a.s.absent[1] = true;
    for es in of_0.chunks(50).chain(of_1.chunks(50)) {
        let bytes = Bytes::from(encode(&Wire::Entries(es.to_vec())));
        a.s.nodes[1].receive(k0, Lane::Action, &bytes, HostTime(a.s.now)).expect("taken");
        for _ in 0..5 {
            run_for(&mut a.s, 50);
            let (now, clock) = (HostTime(a.s.now), a.s.clock);
            let _ = a.s.nodes[1].tick(now, &clock);
        }
    }
    a.s.absent[1] = false;
    run_for(&mut a.s, 3_000);
    let told = told_of(&mut a.s, 1, k1);
    assert_eq!(told, vec![], "of itself");
    assert_eq!(heads_of(&a.s, 1).back, a.admitted, "it names its admission");
    // Member 2 was let in meanwhile, and all wait for it until it runs.
    a.join();
    let at = Frame(present(&a.s).0 - 30);
    a.base(at);
    joins_the_rest(a, "a world from before its leaving");
}

/// As above, with nothing of member 1's first game held, and an entry of it comes inside a proof that somebody made of it and
/// the new announcement. An announcement proves nothing about what came before its game. Red without the lower bound
/// from `back` in `take_promise_proof`.
#[test]
fn a_proof_with_an_entry_from_before_the_announced_game_counts_for_nothing() {
    let mut b = behind(739, false, true);
    let of_0 = b.of_0.clone();
    give_all(&mut b.s, of_0);
    let (heads, entry) = (heads_of(&b.s, 1), b.missed[0].clone());
    assert!(entry.entry.stamp < heads.back && heads.back == b.admitted);
    give(&mut b.s, 0, Lane::Protocol, Wire::PromiseProof { heads, entry: entry.clone() });
    assert_eq!(b.proofs(), 0, "nobody lied");
    takes_in(&mut b.s, &[entry.id()]);
    assert_eq!(b.proofs(), 0, "nor when the entry is taken in");
    b.ends_well("a proof");
}

/// The judge took a world from after member 1 came back, then goes to one from before it left (a history fetch), and member
/// 1's second `Admit` comes last of all. Red where nobody waits and an announcement names nothing.
#[test]
fn a_member_gone_back_to_before_a_leave_accuses_nobody() {
    let mut a = again(740);
    a.join();
    let at = Frame(present(&a.s).0 - 30);
    a.base(at);
    let before = Frame(a.old[a.old.len() / 2].entry.stamp.0);
    let table = GovTable::of_rights(
        Frame(0),
        [(a.s.keys.key(0), pe_seams::ROLE_ADMIN | 1), (a.s.keys.key(1), pe_seams::ROLE_ADMIN | 1)],
    );
    let mut heads = heads_below(&a.s, &[0], before);
    let last = a.old.iter().rfind(|e| e.entry.stamp < before).expect("one");
    heads.push(ChainHead { chain: a.end.chain, author: a.end.author, seq: last.entry.seq, entry: last.id() });
    a.s.nodes[2].rebase(crate::JoinBase { frame: before, table, heads });
    let new = a.heads();
    assert_eq!(new.back, a.admitted);
    a.give(1, Lane::Protocol, Wire::Heads(new));
    let old: Vec<_> = a.old.iter().filter(|e| e.entry.stamp >= before).take(5).cloned().collect();
    a.give(0, Lane::Action, Wire::Entries(old));
    assert_eq!(a.proofs(), 0, "gone back to {before:?}");
    joins_the_rest(a, "gone back");
}

/// Member 2 runs on from where the test left it: everyone settles, member 1's announcements count for it, and it blames
/// nobody.
fn joins_the_rest(mut a: Again, what: &str) {
    a.s.builders[2] = EntryBuilder::new(&a.s.keys, 2);
    a.s.absent[2] = false;
    run_for(&mut a.s, 5_000);
    let now = present(&a.s);
    for i in 0..3 {
        let h = a.s.final_frame(i);
        assert!(h.0 + 60 > now.0, "{what}: member {i} settled up to {h:?}, the present is {now:?}");
    }
    assert_eq!(goes_by(&a.s, 2).map(|h| h.back), Some(a.admitted), "{what}: member 1's announcements count");
    let told = std::mem::take(&mut a.s.events[2]);
    let broken = told.iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. })).count();
    assert_eq!(broken + a.proofs(), 0, "{what}: it blames nobody");
}

/// A first world a little too old: member 1 left and came back while the judge was joining, after the frame of the world it is
/// given, and what let it in again hasn't come yet. Nothing makes the judge wait then: the world is in, and no chain it had
/// linked is missing. Red with the waiting alone.
#[test]
fn a_joiner_with_a_world_from_before_a_leave_accuses_nobody() {
    for entry_first in [false, true] {
        let mut a = again(741 + u64::from(entry_first));
        a.join();
        let before = Frame(a.old[a.old.len() / 2].entry.stamp.0);
        let table = GovTable::of_rights(
            Frame(0),
            [(a.s.keys.key(0), pe_seams::ROLE_ADMIN | 1), (a.s.keys.key(1), pe_seams::ROLE_ADMIN | 1)],
        );
        let mut heads = heads_below(&a.s, &[0], before);
        let last = a.old.iter().rfind(|e| e.entry.stamp < before).expect("one");
        heads.push(ChainHead { chain: a.end.chain, author: a.end.author, seq: last.entry.seq, entry: last.id() });
        a.s.nodes[2].rebase(crate::JoinBase { frame: before, table, heads });
        let new = a.heads();
        let old: Vec<_> = a.old.iter().filter(|e| e.entry.stamp >= before).take(5).cloned().collect();
        let mut told = [(1, Lane::Protocol, Wire::Heads(new)), (0, Lane::Action, Wire::Entries(old))];
        if entry_first {
            told.reverse();
        }
        for (from, lane, wire) in told {
            a.give(from, lane, wire);
        }
        assert_eq!(a.proofs(), 0, "entry first: {entry_first}");
        joins_the_rest(a, "a world too old");
    }
}

/// Two admins let member 3 in at nearly the same time, before either has the other's `Admit`. Its game goes by the later
/// one, and starts from a world above both, so it never learns which of them opened its membership. Its announcements
/// count for everybody all the same, and the settled frame goes on while it idles. Red if only the opening counts. With
/// `kicked`, the admin it goes by was kicked just before: that `Admit` is void, the first one stands, and once its own
/// fold shows that it names the first one, also from a newer world that shows neither. Red if it goes on naming the void one,
/// and if it forgets what it found out.
#[test]
fn a_player_two_admins_let_in_at_once_counts_for_everybody() {
    for kicked in [false, true] {
        let mut s = Sim::with_joiners(4, 3, 750 + u64::from(kicked));
        s.run(2_000);
        let k3 = s.keys.key(3);
        let g = Frame(present(&s).0 - 10);
        let low = (Agreement::present_table(&s.nodes[2]), heads_below(&s, &[0, 1, 2], g));
        s.slow_links = vec![(0, 1, 400, 0), (1, 0, 400, 0)];
        let _ = admit(&mut s, 0, 3, 1);
        let first = *s.submitted_at[0].last().unwrap();
        run_for(&mut s, 60);
        if kicked {
            // Written before the second `Admit`, and nobody hears of it for a while.
            s.mute = Some((2, s.now / MS, s.now / MS + 2_500));
            let kick = Remove { key: s.keys.key(1), reason: RemoveReason::Admin }.encode();
            let at = present(&s);
            let e = s.builders[2].next_unsigned(Class::Protocol, at, kick);
            let e = s.nodes[2].submit(e).expect("own Remove refused");
            s.submitted[2].push(e.id());
            s.submitted_at[2].push(at);
            run_for(&mut s, 60);
        }
        let _ = admit(&mut s, 1, 3, 1);
        let second = *s.submitted_at[1].last().unwrap();
        assert!(first < second, "{first:?}, {second:?}");
        s.let_in[3] = Some(second);
        run_for(&mut s, 1_200);
        s.slow_links.clear();
        let j = Frame(present(&s).0 - 10);
        let mut cfg = s.base.clone();
        cfg.members = (0..3).map(|i| s.keys.key(i)).collect();
        cfg.members.sort();
        s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now));
        s.nodes[3].let_in(second);
        let base = crate::JoinBase {
            frame: j,
            table: Agreement::present_table(&s.nodes[0]),
            heads: heads_below(&s, &[0, 1, 2], j),
        };
        s.nodes[3].rebase(base);
        s.absent[3] = false;
        s.every_ms[3] = 0;
        let named = |s: &Sim, i: usize| {
            let of_3 = s.nodes[i].announcements().into_iter().find(|h| h.author == k3);
            of_3.map(|h| h.back)
        };
        if kicked {
            run_for(&mut s, 3_000);
            // The kick lies below its world, so its game fetches the history, as pe-app's does.
            s.nodes[3].rebase(crate::JoinBase { frame: g, table: low.0, heads: low.1 });
        }
        run_for(&mut s, 4_000);
        let left = [0, 2].into_iter().chain((!kicked).then_some(1));
        let now = present(&s);
        for i in left {
            let h = s.final_frame(i);
            assert!(h.0 + 60 > now.0, "kicked {kicked}: member {i} settled up to {h:?}, the present is {now:?}");
            assert_eq!(named(&s, i), Some(if kicked { first } else { second }), "kicked {kicked}: member {i}");
        }
        if kicked {
            let j = Frame(present(&s).0 - 20);
            let table = Agreement::present_table(&s.nodes[0]);
            let heads = heads_below(&s, &[0, 1, 2], j);
            s.nodes[3].rebase(crate::JoinBase { frame: j, table, heads });
            run_for(&mut s, 2_000);
            assert_eq!(heads_of(&s, 3).back, first, "from a newer world");
            assert!(s.final_frame(0).0 + 60 > present(&s).0, "settled up to {:?}", s.final_frame(0));
        }
        let blamed = |e: &AgreeEvent| matches!(e, AgreeEvent::BrokenPromise { .. });
        assert!(!s.events.iter().flatten().any(blamed), "kicked {kicked}: nobody is blamed");
        // It is a member by the first `Admit` where the second's admin turned out to be kicked, by the second where only
        // that one is left: the same game either way, so nobody is told that it came back.
        let back = |e: &AgreeEvent| matches!(e, AgreeEvent::Returned { .. });
        assert!(!s.events.iter().flatten().any(back), "kicked {kicked}: nobody came back");
    }
}

/// An announcement of a game that came in by an admission that never was, whatever frame it names, counts for nobody, nor
/// does a proof made with it. Red with announcements taken whatever they name.
#[test]
fn an_announcement_naming_an_admission_that_never_was_does_not_count() {
    let mut s = Sim::new(3, 760);
    s.run(2_000);
    let honest = goes_by(&s, 2).expect("member 1's");
    for back in [Frame(1), Frame(60), present(&s), Frame(u64::MAX)] {
        let mut h = Heads { next: Frame(honest.next.0.max(back.0.min(1 << 40)) + 30), back, ..honest.clone() };
        h.sig = pe_seams::Signer::sign(&s.keys.signer(1), &crate::codec::heads_signing_bytes(s.base.line, &h));
        s.now += 200 * MS;
        give(&mut s, 1, Lane::Protocol, Wire::Heads(h.clone()));
        assert_eq!(goes_by(&s, 2).map(|h| h.back), Some(Frame(0)), "{back:?} doesn't count");
        let mut twin = s.builders[1].clone();
        let entry = twin.next(Class::Input, Frame(honest.next.0 + 1), Bytes::from(vec![9u8; 8]));
        let proof = Wire::PromiseProof { heads: h, entry };
        assert!(
            s.nodes[2].receive(s.keys.key(0), Lane::Protocol, &Bytes::from(encode(&proof)), HostTime(s.now)).is_ok()
        );
        let events = s.nodes[2].events();
        assert!(!events.iter().any(|e| matches!(e, AgreeEvent::BrokenPromise { .. })), "{back:?}: {events:?}");
    }
}

/// A joiner takes a newer world than the one it began with: its own fold doesn't show its admission, then or before, and it
/// goes on naming it. So its announcements count and the settled frame goes on. Red if it then names 0.
#[test]
fn a_player_names_its_admission_from_a_newer_world_too() {
    let mut a = again(770);
    a.join();
    a.s.nodes[2].let_in(a.s.let_in[2].expect("let in"));
    let at = Frame(present(&a.s).0 - 30);
    a.base(at);
    a.s.builders[2] = EntryBuilder::new(&a.s.keys, 2);
    a.s.absent[2] = false;
    a.s.every_ms[2] = 0;
    run_for(&mut a.s, 2_000);
    let newer = Frame(present(&a.s).0 - 20);
    a.base(newer);
    run_for(&mut a.s, 3_000);
    let k2 = a.s.keys.key(2);
    let of_2 = a.s.nodes[0].announcements().into_iter().find(|h| h.author == k2).expect("member 2's");
    assert_eq!(Some(of_2.back), a.s.let_in[2], "it names its admission");
    let (h, now) = (a.s.final_frame(0), present(&a.s));
    assert!(h.0 + 60 > now.0 && of_2.next.0 + 60 > now.0, "settled up to {h:?}, {of_2:?}, the present is {now:?}");
}

/// Member 1, back from an earlier game, takes a world from the middle of that one (a history fetch), where nothing shows its
/// second admission. It still names that one, at once. Red if it names what its fold shows.
#[test]
fn a_player_names_its_admission_from_a_world_of_its_earlier_game() {
    let mut a = again(771);
    let before = Frame(a.old[a.old.len() / 2].entry.stamp.0);
    let table = GovTable::of_rights(
        Frame(0),
        [(a.s.keys.key(0), pe_seams::ROLE_ADMIN | 1), (a.s.keys.key(1), pe_seams::ROLE_ADMIN | 1)],
    );
    let mut heads = heads_below(&a.s, &[0], before);
    let last = a.old.iter().rfind(|e| e.entry.stamp < before).expect("one");
    heads.push(ChainHead { chain: a.end.chain, author: a.end.author, seq: last.entry.seq, entry: last.id() });
    a.s.nodes[1].rebase(crate::JoinBase { frame: before, table, heads });
    assert_eq!(heads_of(&a.s, 1).back, a.admitted, "from a world of its first game");
    run_for(&mut a.s, 3_000);
    assert_eq!(heads_of(&a.s, 1).back, a.admitted, "and with its second admission in its fold");
}

/// Member 1 leaves and is back at once, twice. An announcement of its second game comes late: it was made up to a stamp lead
/// ahead, so its next-stamp frame lies above the third admission, and the admission it names is in every fold. It
/// doesn't count, and what member 1 does first in its third game breaks nothing. Red if any `Admit` in the fold counts.
#[test]
fn a_late_announcement_of_an_earlier_game_does_not_count() {
    let mut a = again(780);
    let second = a.admitted;
    let mut late = a.heads();
    assert_eq!(late.back, second);
    let _ = leave(&mut a.s, 1);
    run_for(&mut a.s, 300);
    a.s.cut_off = Some(1);
    let _ = admit(&mut a.s, 0, 1, 1);
    let third = *a.s.submitted_at[0].last().unwrap();
    late.next = Frame(third.0 + 120);
    late.sig = pe_seams::Signer::sign(&a.s.keys.signer(1), &crate::codec::heads_signing_bytes(a.s.base.line, &late));
    run_for(&mut a.s, 200);
    let (k1, now) = (a.s.keys.key(1), HostTime(a.s.now));
    let bytes = Bytes::from(encode(&Wire::Heads(late)));
    a.s.nodes[0].receive(k1, Lane::Protocol, &bytes, now).expect("taken");
    assert_ne!(goes_by(&a.s, 0).map(|h| h.back), Some(second), "it doesn't count");
    a.s.builders[1] = EntryBuilder::new(&a.s.keys, 1);
    restart_member_1(&mut a.s, &[0], &[0]);
    a.s.builders[1] = EntryBuilder::restarted(&a.s.keys, 1, 2);
    run_for(&mut a.s, 3_000);
    assert_eq!(goes_by(&a.s, 0).map(|h| h.back), Some(third), "its present game's does");
    let broken = a.s.events[0].iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. })).count();
    assert_eq!(broken, 0, "nobody is blamed");
}

/// Member 1's game is only cut off when member 0 lets a new one in, by a `Return`. The old game still runs, hears of the `Return`
/// and announces itself, before pe-app has ended it, while the new game's first actions are on their way. It speaks for
/// itself alone: it names what it was told, nothing, and counts for nobody. Red with a game that names the newest opening
/// its fold shows: the old one's words count as the new one's, whose chain they don't name.
#[test]
fn an_old_game_that_still_runs_does_not_speak_for_the_new_one() {
    let mut s = Sim::new(3, 795);
    s.run(2_000);
    let (k0, k1) = (s.keys.key(0), s.keys.key(1));
    s.cut_off = Some(1);
    s.every_ms[1] = 0;
    run_for(&mut s, 1_500);
    let at = present(&s);
    let e = s.builders[0].next_unsigned(Class::Protocol, at, pe_seams::Return::of_member(k1).encode());
    let e = s.nodes[0].submit(e).expect("own Return refused");
    let returned = e.id();
    s.submitted[0].push(returned);
    s.submitted_at[0].push(at);
    run_for(&mut s, 500);
    let cfg = s.base.clone();
    let waits = Node::awaiting_base(cfg, Box::new(s.keys.signer(1)), Box::new(s.keys.clone()), HostTime(s.now));
    let mut old = std::mem::replace(&mut s.nodes[1], waits);
    // The new game plays, and nothing of it is through yet.
    s.holding = Some(1);
    restart_member_1(&mut s, &[0, 1, 2], &[0, 2]);
    s.nodes[1].came_back(at, k0);
    run_for(&mut s, 500);
    let missed: Vec<_> = (0..present(&s).0)
        .flat_map(|f| s.nodes[0].entries_at(Frame(f)).map(|v| v.to_vec()).unwrap_or_default())
        .filter(|e| e.entry.author != k1 && !old.holds(&e.id()))
        .collect();
    let bytes = Bytes::from(encode(&Wire::Entries(missed)));
    old.receive(k0, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    for _ in 0..50 {
        run_for(&mut s, 20);
        let (now, clock) = (HostTime(s.now), s.clock);
        Agreement::stepped(&mut old, present(&s));
        let _ = old.tick(now, &clock);
    }
    assert!(old.holds(&returned), "the old game has heard of the return");
    let word = old.announcements().pop().expect("its own");
    assert!(word.next > at, "{word:?}, the return at {at:?}");
    assert_eq!(word.back, Frame(0), "it was told of no admission");
    for i in [0, 2] {
        let bytes = Bytes::from(encode(&Wire::Heads(word.clone())));
        s.nodes[i].receive(k1, Lane::Protocol, &bytes, HostTime(s.now)).expect("taken");
    }
    s.holding = None;
    s.release();
    run_for(&mut s, 3_000);
    let now = present(&s);
    for i in [0, 2] {
        let h = s.final_frame(i);
        assert!(h.0 + 60 > now.0, "member {i} settled up to {h:?}, the present is {now:?}");
        assert_eq!(goes_by(&s, i).map(|h| h.back), Some(at), "member {i} goes by the new game's");
        let broken = s.events[i].iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. })).count();
        assert_eq!(broken, 0, "member {i} blames nobody");
    }
}

/// Member `i` starts from a world half a second back, let in by the `Admit` it was told. It idles.
fn starts(s: &mut Sim, i: usize, held: &[usize], founders: &[usize]) {
    let j = Frame(present(s).0 - 30);
    let table = Agreement::present_table(&s.nodes[0]);
    let heads = heads_below(s, held, j);
    let mut cfg = s.base.clone();
    cfg.members = founders.iter().map(|i| s.keys.key(*i)).collect();
    cfg.members.sort();
    s.nodes[i] = Node::awaiting_base(cfg, Box::new(s.keys.signer(i)), Box::new(s.keys.clone()), HostTime(s.now));
    s.nodes[i].let_in(s.let_in[i].expect("let in"));
    s.nodes[i].rebase(crate::JoinBase { frame: j, table, heads });
    s.absent[i] = false;
    s.every_ms[i] = 0;
}

/// Member 1 played, left and was let in again by member 2, whom another admin had let in between the two. Member 1's game then
/// goes back to a world from before all of that (a history fetch), and everything links again but its own leaving and member
/// 2's admission: what member 2 wrote looks void for now, and member 1's first admission stands.
/// - With member 0 as that admin, whose chain member 1's game had linked before, the membership isn't known until it links
///   again, and member 1 names its second admission all along. Red if it judges by a fold that isn't whole yet.
/// - With member 3 (`gone`), who has left since and never wrote to this game, nothing tells member 1 that something is missing, and
///   for a while it names its first admission. It goes back to the second once it has member 2's. Red if it stays with what it
///   once found out: then it counts for nobody any more, and nothing settles.
#[test]
fn a_player_whose_admitter_is_not_folded_yet_ends_up_naming_its_admission() {
    for gone in [false, true] {
        let mut s = Sim::with_joiners(4, 1, 800 + u64::from(gone));
        s.run(1_000);
        let _ = admit(&mut s, 0, 3, pe_seams::ROLE_ADMIN | 1);
        run_for(&mut s, 700);
        starts(&mut s, 3, &[0], &[0]);
        run_for(&mut s, 1_000);
        let before = Frame(present(&s).0 - 5);
        let low = (Agreement::present_table(&s.nodes[0]), heads_below(&s, &[0, 3], before));
        let _ = admit(&mut s, 0, 1, 1);
        let first = s.let_in[1].expect("let in");
        run_for(&mut s, 700);
        starts(&mut s, 1, &[0, 3], &[0]);
        s.every_ms[1] = 50;
        run_for(&mut s, 1_000);
        let by = if gone { 3 } else { 0 };
        let _ = admit(&mut s, by, 2, pe_seams::ROLE_ADMIN | 1);
        let admin = s.let_in[2].expect("let in");
        run_for(&mut s, 700);
        let _ = leave(&mut s, 3);
        run_for(&mut s, 700);
        s.absent[3] = true;
        starts(&mut s, 2, &[0, 1, 3], &[0]);
        s.every_ms[2] = 50;
        run_for(&mut s, 1_000);
        let left = leave(&mut s, 1);
        run_for(&mut s, 1_000);
        s.absent[1] = true;
        let _ = admit(&mut s, 2, 1, 1);
        let second = s.let_in[1].expect("let in");
        assert!(first < admin && admin < second);
        run_for(&mut s, 1_000);
        s.submitted[1].clear();
        s.submitted_at[1].clear();
        s.builders[1] = EntryBuilder::restarted(&s.keys, 1, 1);
        starts(&mut s, 1, &[0, 2], &[0]);
        run_for(&mut s, 1_000);
        assert_eq!(heads_of(&s, 1).back, second);
        // Back to before its first admission, and handed everything but its leaving, what let member 2 in, and what the
        // author of that did then.
        s.absent[1] = true;
        run_for(&mut s, 200);
        let all: Vec<_> = (0..present(&s).0)
            .flat_map(|f| s.nodes[0].entries_at(Frame(f)).map(|v| v.to_vec()).unwrap_or_default())
            .filter(|e| e.entry.stamp >= before)
            .collect();
        s.nodes[1].rebase(crate::JoinBase { frame: before, table: low.0, heads: low.1 });
        let author = s.keys.key(by);
        let (late, rest): (Vec<_>, Vec<_>) =
            all.into_iter().partition(|e| e.entry.author == author && e.entry.stamp >= admin || e.id() == left);
        let ids: Vec<_> = rest.iter().map(|e| e.id()).collect();
        for some in rest.chunks(50) {
            let bytes = Bytes::from(encode(&Wire::Entries(some.to_vec())));
            s.nodes[1].receive(s.keys.key(0), Lane::Action, &bytes, HostTime(s.now)).expect("taken");
        }
        let mut named = std::collections::BTreeSet::new();
        for _ in 0..30 {
            run_for(&mut s, 100);
            let (now, clock) = (HostTime(s.now), s.clock);
            let _ = s.nodes[1].tick(now, &clock);
            named.insert(heads_of(&s, 1).back);
        }
        assert!(ids.iter().all(|id| s.nodes[1].holds(id)), "gone {gone}: all of the rest is in");
        assert!(late.iter().any(|e| !s.nodes[1].holds(&e.id())), "gone {gone}: member 2's admission isn't");
        let want = [if gone { first } else { second }].into();
        assert_eq!(named, want, "gone {gone}: what it named meanwhile; its admissions {first:?} and {second:?}");
        s.absent[1] = false;
        run_for(&mut s, 5_000);
        let now = present(&s);
        for i in 0..3 {
            let h = s.final_frame(i);
            assert!(h.0 + 60 > now.0, "gone {gone}: member {i} settled up to {h:?}, the present is {now:?}");
            assert_eq!(goes_by(&s, i).map(|h| h.back), Some(second), "gone {gone}: member {i}");
        }
    }
}

/// While a joiner waits for its world it takes every announcement, whatever admission it names, to pick by them who hands the
/// world out. Its first base drops them all, also one at the very frame the session began at, where no opening changes. Red
/// without that.
#[test]
fn announcements_taken_before_the_first_base_end_with_it() {
    let mut a = again(790);
    a.join();
    let (new, now) = (a.heads(), present(&a.s));
    assert!(new.back > Frame(0));
    a.give(1, Lane::Protocol, Wire::Heads(new.clone()));
    let (k0, k1) = (a.s.keys.key(0), a.s.keys.key(1));
    let ranked = Agreement::donors(&a.s.nodes[2], k0, &[k0, k1], now);
    assert!(ranked.contains(&(k1, Some(new.next))), "member 1 is ranked by it: {ranked:?}");
    let admins = a.s.base.members.iter().map(|k| (*k, pe_seams::ROLE_ADMIN | 1));
    let table = GovTable::of_rights(Frame(0), admins);
    a.s.nodes[2].rebase(crate::JoinBase { frame: Frame(0), table, heads: Vec::new() });
    assert_eq!(goes_by(&a.s, 2), None, "none is left");
}
