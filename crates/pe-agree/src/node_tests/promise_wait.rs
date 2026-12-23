//! Who judges a broken stamping promise, and when: a joining player's game knows nothing of who left and came back until its
//! world is in. It took what a player did before it left for a lie about its present game, and had it removed for good.

use super::admission::{heads_below, restart_member_1};
use super::*;
use crate::codec::{Heads, Wire, encode};
use pe_seams::{ChainHead, EntrySource};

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
        let table = Agreement::present_roles(&self.s.nodes[0]);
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
