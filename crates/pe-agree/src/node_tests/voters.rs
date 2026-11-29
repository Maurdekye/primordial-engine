//! Non-voters (S3 v1.16; agreement.md 8, "Non-voters"; S7 row 4a Part 1,
//! @ticket:primordial-engine/s7-row-4a-pe-agree-pe-seams-the-merge-back-seams): a member that doesn't vote stays a
//! member, but q, the proposer rotation and timeouts count the voters only. `Voter{k, false}` demotes k (k's own, or a
//! tally of q of the epoch's voters, none of them k: the coordinator's ruling A), and `Voter{k, true}` promotes it
//! (k's own only: @design-reviewer's H1 on Part 1).

use super::*;
use crate::node::VoterRule;
use pe_seams::Voter;
use pe_seams::agree::VoidReason;

/// Member `i` signs `Voter{key of j, votes}`.
fn voter(s: &mut Sim, i: usize, j: usize, votes: bool) -> EntryRef {
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = Voter { key: s.keys.key(j), votes }.encode();
    let e = s.builders[i].next_unsigned(Class::Protocol, present, payload);
    let e = s.nodes[i].submit(e).expect("own Voter refused");
    s.submitted[i].push(e.id());
    s.submitted_at[i].push(present);
    e.id()
}

fn keys_of(s: &Sim, who: &[usize]) -> Vec<MemberKey> {
    let mut v: Vec<MemberKey> = who.iter().map(|&i| s.keys.key(i)).collect();
    v.sort();
    v
}

fn lowest_final(s: &Sim, who: &[usize]) -> Frame {
    who.iter().map(|&i| s.final_frame(i)).min().unwrap()
}

/// How far behind the present the lowest final frame of `who` is, in ms.
fn behind_ms(s: &Sim, who: &[usize]) -> u64 {
    let present = s.clock.frame_at(HostTime(s.now)).unwrap().0;
    present.saturating_sub(lowest_final(s, who).0) * 1000 / 60
}

fn void_of(s: &Sim, i: usize, e: EntryRef) -> Option<VoidReason> {
    s.voids(i).into_iter().find(|v| v.0 == e).map(|v| v.1)
}

/// A sim whose members `non` don't vote from genesis.
fn with_non_voters(n: u32, seed: u64, non: &[usize]) -> Sim {
    let keys = TestKeys::new(seed, n);
    let mut nv: Vec<MemberKey> = non.iter().map(|&i| keys.key(i)).collect();
    nv.sort();
    Sim::with(n, seed, move |c| c.non_voters = nv.clone())
}

#[test]
fn a_member_that_demotes_itself_no_longer_counts_toward_the_quorum() {
    for seed in [1601u64, 1602] {
        let mut s = Sim::new(4, seed);
        s.run(1_500);
        let d = voter(&mut s, 3, 3, false);
        for i in 0..4 {
            s.run_to_epoch(i, 1, 3_000);
        }
        for i in 0..4 {
            assert_eq!(s.nodes[i].members(), keys_of(&s, &[0, 1, 2, 3]), "seed {seed}: member {i} keeps k as a member");
            assert_eq!(Agreement::voters(&s.nodes[i]), keys_of(&s, &[0, 1, 2]), "seed {seed}: member {i}'s voters");
            assert!(void_of(&s, i, d).is_none(), "seed {seed}: the demotion voided at {i}");
        }
        // Two of the four down: the three voters' q is 2, so 0 and 1 go on. Without the demotion it would be 3 of 4.
        let at = s.now / MS;
        s.down_from[2] = at;
        s.down_from[3] = at;
        s.run(at + 3_000);
        let b = behind_ms(&s, &[0, 1]);
        eprintln!("seed {seed}: 3 s after two went down, 0 and 1 are final {b} ms behind");
        assert!(b < 700, "seed {seed}: the two voters stalled: {b} ms behind");
        assert!(s.assert_same_final_log() > 0);
    }
}

#[test]
fn control_without_the_demotion_two_down_of_four_stall() {
    let mut s = Sim::new(4, 1601);
    s.run(1_500);
    let at = s.now / MS;
    s.down_from[2] = at;
    s.down_from[3] = at;
    s.run(at + 3_000);
    let b = behind_ms(&s, &[0, 1]);
    assert!(b > 2_000, "two of four voters went on alone: {b} ms behind");
}

#[test]
fn at_two_a_lone_voter_finalizes_and_the_non_voter_follows() {
    // L''s shape after a `Branch` (row 4a Part 4): voters {A}, non-voters {B}.
    for seed in [1611u64, 1612] {
        let mut s = with_non_voters(2, seed, &[1]);
        s.run(3_000);
        let n = s.assert_same_final_log();
        assert!(n >= 2 * 40, "seed {seed}: only {n} final entries");
        assert!(!s.nodes[1].core().voting() && s.nodes[0].core().voting());
        assert_eq!(s.nodes[0].core().quorum(), 1);
        // B's entries become final like A's.
        let b_final = (0..s.final_frame(1).0)
            .filter_map(|f| s.nodes[1].entries_at(Frame(f)))
            .flatten()
            .filter(|e| e.entry.author == s.keys.key(1))
            .count();
        assert!(b_final >= 30, "seed {seed}: only {b_final} of B's entries final");
        // B cut off: A goes on alone.
        let at = s.now / MS;
        s.down_from[1] = at;
        s.run(at + 2_000);
        let b = behind_ms(&s, &[0]);
        assert!(b < 500, "seed {seed}: A stalled without the non-voter: {b} ms behind");
    }
}

#[test]
fn a_non_voter_promotes_itself_and_its_vote_counts_again() {
    let mut s = with_non_voters(4, 1621, &[3]);
    s.run(1_500);
    assert_eq!(Agreement::voters(&s.nodes[0]).len(), 3);
    let p = voter(&mut s, 3, 3, true);
    for i in 0..4 {
        s.run_to_epoch(i, 1, 3_000);
        assert_eq!(Agreement::voters(&s.nodes[i]).len(), 4, "member {i}'s voters");
        assert!(void_of(&s, i, p).is_none());
    }
    assert!(s.nodes[3].core().voting());
    // Member 1 down: 0, 2 and 3 are q = 3 of 4, so finality needs 3's votes.
    let at = s.now / MS;
    s.down_from[1] = at;
    s.run(at + 3_000);
    let b = behind_ms(&s, &[0, 2, 3]);
    assert!(b < 700, "the promoted member's votes didn't count: {b} ms behind");
}

#[test]
fn a_demotion_by_the_others_takes_q_of_the_voters_none_of_them_k() {
    // A live member's demotion by others is stale; see a_demotion_of_a_live_member_by_the_others_is_stale.
    for seed in [1631u64, 1632] {
        let mut s = Sim::new(4, seed);
        s.run(1_500);
        // The tally demotes only a hung k (M1 on Part 1: a vote at or below k's newest final entry is stale), so
        // member 3 hangs first, and the votes come after its last entry.
        let at = s.now / MS;
        s.down_from[3] = at;
        s.run(at + 500);
        // q(4) = 3: two other voters aren't enough.
        let a = voter(&mut s, 0, 3, false);
        let b = voter(&mut s, 1, 3, false);
        let at = s.now / MS;
        s.run(at + 2_000);
        for i in 0..3 {
            assert_eq!(s.nodes[i].epoch(), 0, "seed {seed}: two of four demoted member 3 at {i}");
            assert!(void_of(&s, i, a).is_none() && void_of(&s, i, b).is_none(), "seed {seed}: a counted vote voided");
        }
        let c = voter(&mut s, 2, 3, false);
        for i in 0..3 {
            s.run_to_epoch(i, 1, 3_000);
            assert_eq!(Agreement::voters(&s.nodes[i]), keys_of(&s, &[0, 1, 2]), "seed {seed}: member {i}'s voters");
            assert!(void_of(&s, i, c).is_none());
        }
        // A second valid demotion is a no-op (the ruling): void as `NoChange`.
        let again = voter(&mut s, 0, 3, false);
        let at = s.now / MS;
        s.run(at + 1_500);
        assert_eq!(void_of(&s, 0, again), Some(VoidReason::NoChange));
        assert_eq!(s.nodes[0].epoch(), 1);
    }
}

#[test]
fn a_non_voter_cannot_demote_and_no_one_promotes_another() {
    let mut s = with_non_voters(4, 1641, &[3]);
    s.run(1_500);
    let d = voter(&mut s, 3, 0, false);
    let at = s.now / MS;
    s.run(at + 1_500);
    for i in 0..4 {
        assert_eq!(void_of(&s, i, d), Some(VoidReason::NotAuthorized), "member {i}");
        assert_eq!(s.nodes[i].epoch(), 0);
    }
    // A voter can't promote another member (H1 on Part 1).
    let p = voter(&mut s, 0, 3, true);
    let at = s.now / MS;
    s.run(at + 1_500);
    for i in 0..4 {
        assert_eq!(void_of(&s, i, p), Some(VoidReason::NotAuthorized), "member {i}");
        assert_eq!(Agreement::voters(&s.nodes[i]).len(), 3);
    }
}

#[test]
fn one_faulty_voter_and_a_hung_non_voter_at_5_cannot_stall() {
    // @design-reviewer's H1 on Part 1: A, B, C and D vote (q 3), E is a non-voter. D tries to promote E, then E hangs
    // and D goes silent. With E still a non-voter, A, B and C are a quorum and finality goes on.
    let mut s = with_non_voters(5, 1661, &[4]);
    s.run(1_500);
    let p = voter(&mut s, 3, 4, true);
    let at = s.now / MS;
    s.down_from[4] = at;
    s.run(at + 1_500);
    s.down_from[3] = s.now / MS;
    s.run(s.now / MS + 4_000);
    for i in 0..3 {
        assert_eq!(void_of(&s, i, p), Some(VoidReason::NotAuthorized), "member {i}");
        assert_eq!(Agreement::voters(&s.nodes[i]).len(), 4, "member {i}");
    }
    let b = behind_ms(&s, &[0, 1, 2]);
    assert!(b < 700, "A, B and C stalled: {b} ms behind");
}

#[test]
fn the_last_voter_cannot_demote_itself() {
    let mut s = with_non_voters(2, 1651, &[1]);
    s.run(1_500);
    let d = voter(&mut s, 0, 0, false);
    let at = s.now / MS;
    s.run(at + 1_500);
    for i in 0..2 {
        assert_eq!(void_of(&s, i, d), Some(VoidReason::LastMember), "member {i}");
        assert_eq!(s.nodes[i].epoch(), 0);
    }
    // Nor leave the non-voter alone with no voter.
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let l = s.builders[0].next_unsigned(Class::Protocol, present, Bytes::from_static(pe_seams::LEAVE));
    let l = s.nodes[0].submit(l).expect("own Leave refused").id();
    let at = s.now / MS;
    s.run(at + 1_500);
    assert_eq!(void_of(&s, 1, l), Some(VoidReason::LastMember));
}

#[test]
fn the_rules_differ_only_on_another_voters_demotion() {
    for (rule, one_other_decides) in [(VoterRule::SelfOnly, None), (VoterRule::AnyVoter, Some(true))] {
        let mut s = Sim::with(4, 1661, |c| c.voter_rule = rule);
        s.run(1_500);
        let d = voter(&mut s, 0, 3, false);
        let at = s.now / MS;
        s.run(at + 2_000);
        match one_other_decides {
            None => assert_eq!(void_of(&s, 1, d), Some(VoidReason::NotAuthorized), "{rule:?}"),
            Some(_) => {
                for i in 0..4 {
                    s.run_to_epoch(i, 1, 2_000);
                }
                assert_eq!(Agreement::voters(&s.nodes[1]), keys_of(&s, &[0, 1, 2]), "{rule:?}");
            }
        }
        // k's own demotion is effective under every rule.
        if rule == VoterRule::SelfOnly {
            voter(&mut s, 3, 3, false);
            for i in 0..4 {
                s.run_to_epoch(i, 1, 3_000);
            }
            assert_eq!(Agreement::voters(&s.nodes[1]), keys_of(&s, &[0, 1, 2]));
        }
    }
}

#[test]
fn a_demotion_of_a_live_member_by_the_others_is_stale() {
    // M1 on Part 1: member 3 keeps sending, so its final entries pass every vote's stamp; q votes never demote it.
    let mut s = Sim::new(4, 1635);
    s.run(1_500);
    let votes: Vec<EntryRef> = (0..3).map(|i| voter(&mut s, i, 3, false)).collect();
    let at = s.now / MS;
    s.run(at + 3_000);
    for i in 0..4 {
        assert_eq!(s.nodes[i].epoch(), 0, "member {i} demoted a live member");
        assert_eq!(Agreement::voters(&s.nodes[i]).len(), 4);
        for v in &votes {
            assert!(
                matches!(void_of(&s, i, *v), None | Some(VoidReason::NoChange)),
                "member {i}: {:?}",
                void_of(&s, i, *v)
            );
        }
    }
}
