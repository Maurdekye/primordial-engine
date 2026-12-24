//! Every announcement of an author's holds for each entry that comes in, not only the newest (`node/promises.rs`). And no honest player is
//! ever taken for one who breaks any, however their entries come.

use super::*;
use crate::codec::{Heads, Wire, encode, heads_signing_bytes};
use pe_seams::{ChainHead, Signature, Signer};

/// Four play, and member 3 does nothing and is cut off then: all it says from there on comes from the test.
struct Quiet {
    s: Sim,
    twin: EntryBuilder,
    /// What its last own announcement promised, as member 0 has it.
    next: Frame,
}

impl Quiet {
    fn new(seed: u64) -> Quiet {
        let mut s = Sim::new(4, seed);
        s.every_ms[3] = 0;
        s.run(1_000);
        s.cut_off = Some(3);
        s.run(1_300);
        let k3 = s.keys.key(3);
        let last = s.nodes[0].announcements().into_iter().find(|h| h.author == k3).expect("one of member 3's");
        assert!(last.chains.is_empty(), "it has signed nothing");
        let twin = s.builders[3].clone();
        Quiet { s, twin, next: last.next }
    }

    /// Member 3 announces that it stamps nothing below `next`, beyond `named`; members 0 to 2 hear it.
    fn announce(&mut self, next: Frame, named: &[&SignedEntry]) {
        let k3 = self.s.keys.key(3);
        let of = |e: &&SignedEntry| ChainHead { chain: e.entry.chain, author: k3, seq: e.entry.seq, entry: e.id() };
        let chains = named.iter().map(of).collect();
        let mut h = Heads { author: k3, next, back: Frame(0), chains, sig: Signature([0; 64]) };
        let line = Agreement::line(&self.s.nodes[0]);
        h.sig = Signer::sign(&self.s.keys.signer(3), &heads_signing_bytes(line, &h));
        self.send(Lane::Protocol, Wire::Heads(h));
    }

    fn send(&mut self, lane: Lane, wire: Wire) {
        let (k3, bytes, now) = (self.s.keys.key(3), Bytes::from(encode(&wire)), HostTime(self.s.now));
        for i in 0..3 {
            self.s.nodes[i].receive(k3, lane, &bytes, now).expect("taken");
        }
    }

    fn pass(&mut self, ms: i64) {
        let t = self.s.now / MS;
        self.s.run(t + ms);
    }

    /// The stamps for which each of members 0 to 2 says that member 3 broke its promise.
    fn broken(&self) -> Vec<Vec<Frame>> {
        let k3 = self.s.keys.key(3);
        let of = |i: usize| {
            let all = self.s.events[i].iter();
            all.filter_map(|e| match e {
                AgreeEvent::BrokenPromise { author, stamp, .. } => {
                    assert_eq!(*author, k3, "nobody else broke any");
                    Some(*stamp)
                }
                _ => None,
            })
            .collect()
        };
        (0..3).map(of).collect()
    }
}

#[test]
fn the_announcement_before_the_newest_holds_too() {
    let mut q = Quiet::new(901);
    let stamp = Frame(q.next.0 - 1);
    let e = q.twin.next(Class::Input, stamp, Bytes::from(vec![9u8; 8]));
    q.announce(Frame(q.next.0 + 20), &[&e]);
    q.pass(150);
    assert_eq!(q.broken(), vec![vec![]; 3], "it isn't here yet");
    q.send(Lane::Action, Wire::Entries(vec![e]));
    q.pass(100);
    assert_eq!(q.broken(), vec![vec![stamp]; 3]);
}

/// Of many announcements only the oldest that is kept says so.
#[test]
fn so_does_the_oldest_of_many() {
    let mut q = Quiet::new(902);
    let stamp = Frame(q.next.0 - 1);
    let e = q.twin.next(Class::Input, stamp, Bytes::from(vec![9u8; 8]));
    for i in 0..40 {
        // Each names one more that isn't here, or it would take the place of the one before.
        let n = q.twin.next(Class::Input, Frame(q.next.0 + 9 * i), Bytes::from(vec![9u8; 8]));
        q.announce(Frame(q.next.0 + 9 * i + 1), &[&n]);
        q.pass(150);
    }
    q.send(Lane::Action, Wire::Entries(vec![e]));
    q.pass(100);
    assert_eq!(q.broken(), vec![vec![stamp]; 3]);
}

/// What it promised before an entry that did come says nothing against that one, nor against those after it.
#[test]
fn an_entry_that_keeps_to_all_of_them_breaks_none() {
    let mut q = Quiet::new(903);
    let promised = q.next;
    let first = q.twin.next(Class::Input, promised, Bytes::from(vec![9u8; 8]));
    q.announce(Frame(promised.0 + 10), &[&first]);
    q.pass(150);
    let second = q.twin.next(Class::Input, Frame(promised.0 + 10), Bytes::from(vec![9u8; 8]));
    q.announce(Frame(promised.0 + 20), &[&second]);
    q.pass(150);
    let k3 = q.s.keys.key(3);
    let kept = |q: &Quiet| [0, 1, 2].map(|i: usize| q.s.nodes[i].older_announcements_of(&k3));
    assert!(kept(&q).iter().all(|n| *n > 0), "neither is here yet");
    q.send(Lane::Action, Wire::Entries(vec![second.clone()]));
    q.pass(50);
    q.send(Lane::Action, Wire::Entries(vec![first]));
    q.pass(300);
    assert_eq!(q.broken(), vec![vec![]; 3]);
    q.announce(Frame(promised.0 + 30), &[&second]);
    assert_eq!(kept(&q), [0; 3], "all it names is here, so nothing older is kept");
}

/// Honest players whose messages come late, twice, in any order, or not at all: nobody is taken for a cheater. That it is
/// looked at all the time shows by the older announcements that are kept meanwhile.
#[test]
fn nobody_honest_breaks_any_however_their_entries_come() {
    for seed in 910..914 {
        let mut s = Sim::new(4, seed);
        s.per_frame = vec![Some((1, 1)); 4];
        s.impair = Impair { loss_pm: 100, dup_pm: 50, reorder_ms: 700, spike: Some((3_000, 600, 900)) };
        let mut kept = 0;
        for t in 1..=200 {
            s.run(t * 100);
            kept += s.nodes.iter().map(Node::authors_with_older_announcements).sum::<usize>();
        }
        let of = |e: &&AgreeEvent| matches!(e, AgreeEvent::BrokenPromise { .. });
        let broken: Vec<&AgreeEvent> = s.events.iter().flatten().filter(of).collect();
        eprintln!("seed {seed}: older announcements of an author held {kept} times in 200 looks at 4 players");
        assert!(broken.is_empty(), "seed {seed}: {broken:?}");
        assert!(kept > 200, "seed {seed}: only {kept}, so it tests nothing");
    }
}
