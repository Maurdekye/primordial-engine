//! What a member's game would lose with another world in place of its own ([`pe_seams::Agreement::lost_with`]).

use super::own_chain::{frames, with_log};
use super::*;
use pe_seams::RemoveReason;
use pe_seams::agree::ChainRun;

/// Member 1's link is gone from here on.
const AWAY: i64 = 5_000;
/// Member 2 leaves while member 1 is away.
const LEFT: i64 = 9_000;
/// Member 3 is let in, and starts from a world a second later.
const LET_IN: i64 = 11_000;
/// Member 1 is back.
const BACK: i64 = 20_000;

fn at_ms(s: &Sim, ms: i64) -> Frame {
    s.clock.frame_at(HostTime(ms * MS)).expect("the clock runs")
}

/// Members 0 to 2 play from the start, each two entries a frame, and member 3 joins while member 1 is away: what members 0
/// and 2 did in between it has in its world alone. `ends` says how member 2's part ends at [`LEFT`].
fn session_with(seed: u64, ends: impl FnOnce(&mut Sim)) -> Sim {
    let mut s = Sim::build(4, 3, seed, |_, c| c.keep_s = 1.0);
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes.into_iter().map(with_log).collect();
    s.per_frame = vec![Some((2, 0)), Some((2, 0)), Some((2, 0)), None];
    s.partition = Some((1, AWAY, BACK));
    s.run(LEFT);
    ends(&mut s);
    s.run(LET_IN);
    let _ = admit(&mut s, 0, 3, 1);
    s.run(LET_IN + 1_500);
    let mut cfg = s.base.clone();
    let members = Agreement::present_roles(&s.nodes[0]).into_iter().map(|(k, _)| k);
    cfg.members = members.filter(|k| *k != s.keys.key(3)).collect();
    let (signer, keys) = (Box::new(s.keys.signer(3)), Box::new(s.keys.clone()));
    s.nodes[3] = with_log(Node::awaiting_base(cfg, signer, keys, HostTime(s.now)));
    let base = at_ms(&s, LET_IN + 1_000);
    let (table, away) = (Agreement::present_roles(&s.nodes[0]), at_ms(&s, AWAY));
    let heads = heads(&s, [base, away, base, base]);
    s.nodes[3].rebase(crate::JoinBase { frame: base, table, heads });
    s.builders[3] = EntryBuilder::new(&s.keys, 3);
    s.absent[3] = false;
    s.per_frame[3] = Some((2, 0));
    s.run(BACK);
    s
}

fn session(seed: u64) -> Sim {
    session_with(seed, |s| {
        let _ = leave(s, 2);
    })
}

/// The heads of a world that has what each member did below its frame in `to`.
fn heads(s: &Sim, to: [Frame; 4]) -> Vec<pe_seams::ChainHead> {
    let of = |i: usize| super::admission::heads_below(s, &[i], to[i]);
    let mut heads: Vec<_> = (0..4).flat_map(of).collect();
    heads.sort_by_key(|h| h.chain);
    heads
}

/// What member `i`'s world is made of: here everything it linked.
fn has(s: &Sim, i: usize) -> Vec<ChainRun> {
    let of = |j: usize| {
        let (author, chain) = (s.keys.key(j), s.builders[j].chain());
        (chain, 1, s.nodes[i].linked_seq(&pe_log::ChainKey { author, chain }))
    };
    let mut runs: Vec<_> = (0..4).map(of).filter(|r| r.2 > 0).collect();
    runs.sort_unstable();
    runs
}

fn lost(s: &Sim, i: usize, frame: Frame, heads: &[pe_seams::ChainHead]) -> Option<pe_seams::agree::Lost> {
    Agreement::lost_with(&s.nodes[i], frame, heads, Some(&has(s, i)))
}

/// Member 3 joined after member 2 had left, so it holds nothing of what that did: only its world has it. A world that lacks
/// its end is refused, whether it is from before member 1 went away or from just now; one with everything is not. Red
/// with only the chains looked at that this member holds actions of.
#[test]
fn a_world_without_the_end_of_a_chain_that_ended_before_this_member_joined_is_refused() {
    let s = session(9701);
    let (now, away) = (at_ms(&s, BACK - 200), at_ms(&s, AWAY));
    let key = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    assert_eq!(s.nodes[3].log_entries_for_test(&key), 0, "the row needs none of it here");
    let all = s.submitted[2].len() as u64;
    for (what, frame) in [("a history", Frame(away.0 - 30)), ("a world taken", now)] {
        let theirs = heads(&s, [now, now, away, now]);
        let short = theirs.iter().find(|h| h.author == key.author).expect("it played before").seq;
        let l = lost(&s, 3, frame, &theirs).unwrap_or_else(|| panic!("{what} without its end was let in"));
        assert_eq!((l.chain, l.author), (key.chain, Some(key.author)), "{what}");
        assert_eq!((l.first, l.last, l.theirs), (short + 1, all, short), "{what}");
    }
    assert_eq!(lost(&s, 3, now, &heads(&s, [now; 4])), None, "one with everything");
}

/// Member 0 was there all along: going back to member 1's world from before its link went loses nothing, since it has all
/// that lies in between, most of it on disk. And that is so: with nobody else left, it reads every frame as before.
#[test]
fn whoever_has_everything_in_between_goes_back_and_loses_nothing() {
    let mut s = session(9702);
    let g = Frame(at_ms(&s, AWAY).0 - 30);
    let older = heads(&s, [g; 4]);
    let to = at_ms(&s, BACK - 200);
    assert!(g < s.nodes[0].kept_from(), "the row needs some of it on disk");
    assert_eq!(lost(&s, 0, g, &older), None);
    assert!(lost(&s, 3, g, &older).is_some(), "member 3 hasn't got it");
    for i in 1..4 {
        s.down_from[i] = BACK;
    }
    let before = frames(&s, 0, g, to);
    let table: Vec<(MemberKey, u32)> = s.base.genesis_gov.roles().collect();
    s.nodes[0].rebase(crate::JoinBase { frame: g, table, heads: older });
    s.run(BACK + 5_000);
    assert_eq!(frames(&s, 0, g, to), before);
}

/// Member 3 started again from an older world once, whose re-run then came to nothing: agreement links less now than the world
/// here has. The next world is measured by the world. Red measured by what agreement links.
#[test]
fn a_world_is_measured_by_what_the_one_here_has_not_by_what_is_linked() {
    let mut s = session(9703);
    let (now, g) = (at_ms(&s, BACK - 200), Frame(at_ms(&s, AWAY).0 - 30));
    let world = has(&s, 3);
    for i in 0..3 {
        s.down_from[i] = BACK;
    }
    let (older, table) = (heads(&s, [g; 4]), s.base.genesis_gov.roles().collect());
    s.nodes[3].rebase(crate::JoinBase { frame: g, table, heads: older });
    s.run(BACK + 1_000);
    let theirs = heads(&s, [g, now, g, now]);
    let l = Agreement::lost_with(&s.nodes[3], now, &theirs, Some(&world));
    assert!(l.is_some_and(|l| [s.keys.key(0), s.keys.key(2)].map(Some).contains(&l.author)), "{l:?}");
    assert_eq!(Agreement::lost_with(&s.nodes[3], now, &theirs, None), None, "the row tests nothing");
}

/// A re-run is only fed from the frame of the world it begins with. An action stamped below that which the world lacks is lost,
/// though it is here; one stamped from there on isn't. Red with "it is here" being enough.
#[test]
fn an_action_that_is_here_but_from_before_the_other_world_is_lost_with_it() {
    let s = session(9704);
    let t = at_ms(&s, BACK - 300);
    let back = |n: u64| Frame(t.0 - n);
    assert!(back(20) >= s.nodes[0].kept_from(), "the row needs it in memory");
    let l = lost(&s, 0, t, &heads(&s, [back(20), t, t, t])).expect("20 frames of its own work");
    assert_eq!(l.author, Some(s.keys.key(0)));
    assert_eq!(lost(&s, 0, back(20), &heads(&s, [back(20); 4])), None, "all of it from there on");
}

/// Member 1 kicked member 2 while it was away, and member 2 played on, for all the others knew. Once the kick is here, what it
/// did after that isn't missed in a world without it, though this member can't tell the time of what only its own
/// world has. Red without that: the world of whoever has the kick would be refused for good. Let in again, it counts.
#[test]
fn what_somebody_did_after_an_admin_kicked_them_is_not_missed() {
    let mut kick = Frame(0);
    let mut s = session_with(9705, |s| {
        let _ = super::remove::remove(s, 1, 2, RemoveReason::Admin);
        kick = *s.submitted_at[1].last().expect("the kick");
    });
    let theirs = |s: &Sim| {
        let now = at_ms(s, s.now / MS - 200);
        (now, heads(s, [now, now, kick, now]))
    };
    let (now, h) = theirs(&s);
    assert_eq!(lost(&s, 3, now, &h).map(|l| l.author), Some(Some(s.keys.key(2))), "the kick isn't here yet");
    s.run(BACK + 4_000);
    let (now, h) = theirs(&s);
    assert_eq!(lost(&s, 3, now, &h), None, "the kick is here");
    let _ = admit(&mut s, 0, 2, 1);
    s.run(BACK + 5_000);
    let (now, h) = theirs(&s);
    assert!(lost(&s, 3, now, &h).is_some(), "it is a member again");
}

/// Over worlds that have more or less of each chain, from any time: whenever nothing would be lost, starting again there with
/// everybody else gone leaves every action of the world here in the other one or served from its frame on.
#[test]
fn after_a_yes_nothing_has_to_come_from_anybody() {
    let (mut yes, mut no) = (0, 0);
    for seed in 9710..9734u64 {
        let mut s = session(seed);
        let mut draw = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut pick = |from: u64, to: u64| {
            draw = draw.wrapping_mul(0xD129_1F62_DB2B_7F2D).wrapping_add(0x1234_5679);
            from + (draw >> 33) % (to - from)
        };
        let i = if seed % 3 == 0 { 3 } else { 0 };
        let (away, to) = (at_ms(&s, AWAY).0, at_ms(&s, BACK - 200));
        let g = Frame(pick(away - 60, to.0));
        // Mostly what a world at that frame has, now and then less or more of one.
        let theirs = [0; 4].map(|_| Frame(if pick(0, 4) == 0 { pick(away - 60, to.0) } else { g.0 }));
        let (theirs, world) = (heads(&s, theirs), has(&s, i));
        if lost(&s, i, g, &theirs).is_some() {
            no += 1;
            continue;
        }
        yes += 1;
        for j in (0..4).filter(|j| *j != i) {
            s.down_from[j] = BACK;
        }
        let table = Agreement::present_roles(&s.nodes[i]);
        s.nodes[i].rebase(crate::JoinBase { frame: g, table, heads: theirs.clone() });
        s.run(BACK + 2_000);
        let end = at_ms(&s, BACK + 1_000);
        let fed: std::collections::BTreeSet<EntryRef> = frames(&s, i, g, end).into_iter().flatten().collect();
        for j in 0..4 {
            let chain = s.builders[j].chain();
            let from = theirs.iter().find(|h| h.chain == chain).map_or(0, |h| h.seq);
            let to = world.iter().find(|r| r.0 == chain).map_or(0, |r| r.2);
            for seq in from + 1..=to {
                let id = s.submitted[j][seq as usize - 1];
                assert!(
                    fed.contains(&id),
                    "seed {seed}: member {i} lost {j}'s action {seq} (the world at {g:?} has {from})"
                );
            }
        }
    }
    assert!(yes >= 6 && no >= 6, "{yes} worlds taken, {no} refused: the row tests nothing");
}
