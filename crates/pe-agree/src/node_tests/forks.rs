//! Forks settled by entry id (M2 F4b; the design note's 5.4): at a fork, two entries at one (chain, seq), the lower
//! entry id wins, and the other branch with everything chained after it has no effect. pe-agree predicts and serves the
//! winner, so every member that holds both branches serves the same one.

use super::*;

/// n = 3: member 2 equivocates at one seq, and members 0 and 1 are handed the other branch before either is final.
/// Once a member holds both branches, it serves the one with the lower id at its stamp, and never the other.
#[test]
fn at_a_fork_every_member_serves_the_lower_id_branch() {
    for seed in [461u64, 462, 463, 464] {
        let mut s = Sim::new(3, seed);
        s.run(1_000);
        let mut twin = s.builders[2].clone();
        let k = s.submitted[2].len();
        let original = loop {
            if let Some(e) = s.submitted[2].get(k) {
                break *e;
            }
            assert!(s.now < 3_000 * MS, "seed {seed}: member 2 submitted nothing");
            let next = s.now / MS + 1;
            s.run(next);
        };
        let stamp = s.submitted_at[2][k];
        let unsigned = twin.next_unsigned(Class::Input, stamp, Bytes::from(vec![9u8; 8]));
        let fork = twin.sign(unsigned);
        assert_ne!(fork.id(), original, "a fork, not the same entry");
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![fork.clone()])));
        for i in [0, 1] {
            s.nodes[i].receive(s.keys.key(2), Lane::Action, &bytes, HostTime(s.now)).expect("the fork taken in");
        }
        let (win, lose) = if fork.id() < original { (fork.id(), original) } else { (original, fork.id()) };
        let end = s.now / MS + 2_000;
        let chain = pe_log::ChainKey { author: s.keys.key(2), chain: fork.entry.chain };
        let mut served_lose = 0usize;
        let mut held_both = [false; 2];
        while s.now / MS < end {
            let next = s.now / MS + 20;
            s.run(next);
            for i in [0, 1] {
                let v = s.nodes[i].entries_at(stamp).unwrap_or(&[]);
                // Only once it holds both: before the second branch is taken in (it may wait unverified in its
                // sender's queue), the one branch it holds is all it knows.
                let both = [win, lose].iter().all(|id| s.nodes[i].holds_entry(&chain, id));
                if both {
                    served_lose += v.iter().filter(|e| e.id() == lose).count();
                    held_both[i] = true;
                }
            }
        }
        for i in [0, 1] {
            let v = s.nodes[i].entries_at(stamp).unwrap_or(&[]);
            let ids: Vec<EntryRef> = v.iter().map(|e| e.id()).collect();
            eprintln!("seed {seed}: member {i} at {stamp:?}: winner served {}", ids.contains(&win));
            assert!(ids.contains(&win), "seed {seed}: member {i} doesn't serve the lower-id branch");
        }
        assert_eq!(held_both, [true, true], "seed {seed}: a member never held both branches");
        assert_eq!(served_lose, 0, "seed {seed}: the higher-id branch was served by a member holding both");
    }
}

/// The member filter's hold is undone by a later membership change (M2 F4b): `Held`, then `Served`. n = 3 with every
/// vote held, so nothing above the hold becomes final. Member 0 kicks member 2 at s on one branch of a fork of its
/// chain. Node 1 takes that branch in, and holds member 2's entries above s (`Held`). Then node 1 is handed the other
/// branch, whose id is lower: the kick is on the losing branch and has no effect, so every entry held for it is served
/// after all (`Served`) and is in node 1's view.
#[test]
fn a_kick_on_a_losing_branch_serves_the_kicked_members_entries_again() {
    use pe_seams::agree::HoldReason;
    use pe_seams::{Remove, RemoveReason};
    for seed in [471u64, 472, 473] {
        let mut s = Sim::new(3, seed);
        s.run(1_000);
        let hold = Frame((0..3).map(|i| s.final_frame(i).0).max().unwrap() + 1);
        for i in 0..3 {
            s.nodes[i].hold_votes_from(hold);
        }
        // Its next entry is the kick; the twin, cloned before it, makes the other branch at the same seq.
        let twin = s.builders[0].clone();
        let at = s.clock.frame_at(HostTime(s.now)).unwrap();
        let payload = Remove { key: s.keys.key(2), reason: RemoveReason::Admin }.encode();
        let unsigned = s.builders[0].next_unsigned(Class::Protocol, at, payload);
        let kick = s.nodes[0].submit(unsigned).expect("own kick refused");
        s.submitted[0].push(kick.id());
        s.submitted_at[0].push(at);
        let other = (0u8..=255)
            .map(|n| {
                let mut t = twin.clone();
                let u = t.next_unsigned(Class::Input, at, Bytes::from(vec![n; 8]));
                t.sign(u)
            })
            .find(|e| e.id() < kick.id())
            .expect("a branch with a lower id");
        let t = s.now / MS;
        s.run(t + 500);
        let k2 = s.keys.key(2);
        let held: Vec<EntryRef> = s.events[1]
            .iter()
            .filter_map(|e| match e {
                AgreeEvent::Held { entry, author, reason: HoldReason::NotMemberAtPlace } if *author == k2 => {
                    Some(*entry)
                }
                _ => None,
            })
            .collect();
        assert!(!held.is_empty(), "seed {seed}: node 1 held none of member 2's entries above the kick");
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![other])));
        s.nodes[1].receive(s.keys.key(0), Lane::Action, &bytes, HostTime(s.now)).expect("the branch taken in");
        let t = s.now / MS;
        s.run(t + 500);
        let served: Vec<EntryRef> = s.events[1]
            .iter()
            .filter_map(|e| match e {
                AgreeEvent::Served { entry, author } if *author == k2 => Some(*entry),
                _ => None,
            })
            .collect();
        let top = s.clock.frame_at(HostTime(s.now)).unwrap();
        let view: Vec<EntryRef> = (at.0..=top.0)
            .flat_map(|f| s.nodes[1].entries_at(Frame(f)).unwrap_or(&[]).iter().map(|e| e.id()).collect::<Vec<_>>())
            .collect();
        eprintln!("seed {seed}: node 1 held {} of member 2's entries, then served {}", held.len(), served.len());
        for id in &held {
            assert!(served.contains(id), "seed {seed}: a held entry was never reported Served");
            assert!(view.contains(id), "seed {seed}: a held entry isn't in node 1's view after all");
        }
    }
}

/// (M2 F6, from F4b's reviews: refork and a skipped entry) The prediction's head can pass an entry it doesn't serve:
/// a back-stamped one is skipped, and the chain goes on past it. n = 3: node 0, deaf for a while, is handed first a
/// fork of member 2's chain at seq k that is back-stamped and has the higher id, so the prediction skips it and its
/// head rests on it. Then member 2's own entry at k, the lower id, arrives: the refork must see that the prediction
/// went down the losing branch, move to the winner and predict member 2's chain on from it. Node 0 then serves the
/// winner and member 2's later entries as node 1 does.
#[test]
fn a_refork_moves_off_a_losing_branch_the_prediction_skipped() {
    for seed in [481u64, 482, 483] {
        let mut s = Sim::new(3, seed);
        s.run(1_000);
        let twin = s.builders[2].clone();
        let k = s.submitted[2].len();
        assert!(k > 0, "seed {seed}: member 2 has a chain");
        let prev_stamp = s.submitted_at[2][k - 1];
        let t = s.now / MS;
        s.deaf = Some((0, t, t + 400));
        let original = loop {
            if let Some(e) = s.submitted[2].get(k) {
                break *e;
            }
            assert!(s.now / MS < t + 300, "seed {seed}: member 2 submitted nothing while node 0 was deaf");
            let next = s.now / MS + 1;
            s.run(next);
        };
        let stamp = s.submitted_at[2][k];
        assert!(prev_stamp.0 > 0);
        let back = Frame(prev_stamp.0 - 1);
        let fork = (0u16..=u16::MAX)
            .map(|n| {
                let mut t = twin.clone();
                let u = t.next_unsigned(Class::Input, back, Bytes::from(n.to_le_bytes().repeat(4)));
                t.sign(u)
            })
            .find(|e| e.id() > original)
            .unwrap_or_else(|| panic!("seed {seed}: no branch with a higher id than {original:?}"));
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![fork.clone()])));
        s.nodes[0].receive(s.keys.key(2), Lane::Action, &bytes, HostTime(s.now)).expect("the fork taken in");
        let chain = pe_log::ChainKey { author: s.keys.key(2), chain: fork.entry.chain };
        assert!(!s.nodes[0].holds_entry(&chain, &original), "seed {seed}: node 0 must take the fork in first");
        let t = s.now / MS;
        s.run(t + 1_500);
        assert!(s.nodes[0].holds_entry(&chain, &original), "seed {seed}: node 0 never took member 2's entry in");
        let later: Vec<(EntryRef, Frame)> =
            (k + 1..s.submitted[2].len()).map(|j| (s.submitted[2][j], s.submitted_at[2][j])).collect();
        assert!(!later.is_empty(), "seed {seed}: member 2 made nothing after seq k");
        let serves =
            |i: usize, id: EntryRef, f: Frame| s.nodes[i].entries_at(f).unwrap_or(&[]).iter().any(|e| e.id() == id);
        let served_later = later.iter().filter(|(id, f)| serves(0, *id, *f)).count();
        eprintln!(
            "seed {seed}: fork at {back:?} (prev at {prev_stamp:?}), winner at {stamp:?}; node 0 serves the winner {}, \
             {served_later} of {} later entries",
            serves(0, original, stamp),
            later.len()
        );
        assert!(serves(0, original, stamp), "seed {seed}: node 0 doesn't serve the winner");
        assert!(!serves(0, fork.id(), back), "seed {seed}: node 0 serves the back-stamped loser");
        let low = s.final_frame(0).min(s.final_frame(1));
        assert!(low > stamp, "seed {seed}: settled {low:?} must pass the fork at {stamp:?}");
        s.assert_same_served_below(&[0, 1], low);
    }
}

/// (The off-path-predecessor item; @engine-architect's and @design-reviewer's finding on the pe-log trim review) Member
/// 2 equivocates at seq k: its own entry A and a copy X with a higher id, which loses. It then signs two entries at k +
/// 1 under X. They are a fork of a branch nobody predicts: no member voids anything, every member serves its real entry
/// R at k + 1, and none moves its prediction onto X's branch. Both orders: the pair after X, and X after the pair. The
/// `Equivocation` events count the arrivals, so the row proves the pair reached the fork path.
#[test]
fn a_fork_under_a_losing_branch_voids_nothing_and_the_prediction_stays_on_the_winner() {
    for (seed, x_first) in [(9301u64, true), (9302, false)] {
        let mut s = Sim::new(3, seed);
        s.run(1_000);
        let twin = s.builders[2].clone();
        let k = s.submitted[2].len();
        while s.submitted[2].len() < k + 2 {
            let next = s.now / MS + 1;
            s.run(next);
        }
        let (a, stamp_a) = (s.submitted[2][k], s.submitted_at[2][k]);
        let (real, stamp_r) = (s.submitted[2][k + 1], s.submitted_at[2][k + 1]);
        // X: member 2's other entry at k, with a higher id than A (so A wins).
        let (x, after_x) = (0u16..=u16::MAX)
            .map(|n| {
                let mut t = twin.clone();
                let u = t.next_unsigned(Class::Input, stamp_a, Bytes::from(n.to_le_bytes().repeat(4)));
                let e = t.sign(u);
                (e, t)
            })
            .find(|(e, _)| e.id() > a)
            .expect("a copy with a higher id");
        let pair: Vec<pe_seams::SignedEntry> = (0u8..2)
            .map(|p| {
                let mut t = after_x.clone();
                let u = t.next_unsigned(Class::Input, stamp_r, Bytes::from(vec![0xC0 + p; 8]));
                t.sign(u)
            })
            .collect();
        let send = |s: &mut Sim, es: Vec<pe_seams::SignedEntry>| {
            let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(es)));
            for i in 0..3 {
                let _ = s.nodes[i].receive(s.keys.key(2), Lane::Action, &bytes, HostTime(s.now));
            }
        };
        let eqs =
            |s: &Sim, i: usize| s.events[i].iter().filter(|e| matches!(e, AgreeEvent::Equivocation { .. })).count();
        for i in 0..3 {
            s.events[i].extend(s.nodes[i].events());
        }
        let eq_before: Vec<usize> = (0..3).map(|i| eqs(&s, i)).collect();
        if x_first {
            send(&mut s, vec![x.clone()]);
            send(&mut s, pair.clone());
        } else {
            send(&mut s, pair.clone());
            send(&mut s, vec![x.clone()]);
        }
        let t = s.now / MS;
        s.run(t + 2_000);
        for (i, before) in eq_before.iter().enumerate() {
            s.events[i].extend(s.nodes[i].events());
            assert!(
                eqs(&s, i) >= before + 2,
                "seed {seed}: member {i} didn't see both forks (at k and k + 1): the pair never reached the fork path"
            );
            let voids = s.voids(i);
            assert!(voids.is_empty(), "seed {seed} (X first {x_first}): member {i} voided {} entries", voids.len());
            let served = s.nodes[i].entries_at(stamp_r).unwrap_or(&[]).iter().any(|e| e.id() == real);
            assert!(served, "seed {seed} (X first {x_first}): member {i} doesn't serve member 2's real entry at k + 1");
            for e in &pair {
                let on = s.nodes[i].entries_at(stamp_r).unwrap_or(&[]).iter().any(|f| f.id() == e.id());
                assert!(!on, "seed {seed} (X first {x_first}): member {i} serves an entry under the losing branch");
            }
        }
    }
}
