//! The landing rules on their own (agreement.md 8a.3): the models/cuts `ready` row's scripted cases, the voids and
//! this member's own signing. Every final cut here is a grid cut: cut `h` is at frame `60 h`, one grid step a cut.

use super::*;
use pe_seams::ids::LineId;

const EVERY: u64 = 60;

fn k(i: u8) -> MemberKey {
    MemberKey([i; 32])
}

fn ks(is: &[u8]) -> Vec<MemberKey> {
    is.iter().map(|i| k(*i)).collect()
}

fn cut(h: u64) -> CutRef {
    CutRef { line: LineId::origin(), height: h, frame: Frame(h * EVERY) }
}

fn root(i: u8) -> Hash {
    Hash([0xA0 + i; 32])
}

fn pkg() -> PackageId {
    PackageId(Hash([7; 32]))
}

fn ready(x: u64, r: u8) -> ReadyPayload {
    ReadyPayload { package: pkg(), x: cut(x), root: root(r) }
}

/// Landings with `M` accepted at cut 1 by an electorate of `n` (keys 0..n), age limit `age`.
fn open(n: u8, age: u64) -> Landings {
    let mut l = Landings::new(age);
    assert!(l.on_cut(&cut(1), Frame(0), EVERY));
    l.accept(pkg(), cut(1), (0..n).map(k).collect());
    l
}

/// Final cut `h`: its `Ready` entries `(author, x, root)` in order, then the verdict with `members` and `voters`.
fn step(
    l: &mut Landings,
    h: u64,
    readies: &[(u8, u64, u8)],
    members: &[MemberKey],
    voters: &[MemberKey],
) -> (Vec<Result<(), VoidReason>>, Option<AgreeEvent>) {
    let g = l.on_cut(&cut(h), cut(h - 1).frame, EVERY);
    let rs = readies.iter().map(|(a, x, r)| l.ready(k(*a), &ready(*x, *r), &cut(h), voters)).collect();
    (rs, l.verdict(&cut(h), g, members, voters))
}

fn landed(x: u64, r: u8, at: u64) -> Option<AgreeEvent> {
    Some(AgreeEvent::Landed { package: pkg(), x: cut(x), root: root(r), cut: cut(at) })
}

#[test]
fn q_matching_ready_entries_land_the_merge_at_their_cut() {
    let all = ks(&[0, 1, 2, 3]);
    let mut l = open(4, 30);
    assert_eq!(step(&mut l, 2, &[], &all, &all).1, None);
    // q(4) = 3: two signers wait, the third lands it at the cut that includes it.
    assert_eq!(step(&mut l, 3, &[(0, 2, 0), (1, 2, 0)], &all, &all).1, None);
    let (rs, v) = step(&mut l, 4, &[(2, 2, 0)], &all, &all);
    assert_eq!(rs, vec![Ok(())]);
    assert_eq!(v, landed(2, 0, 4));
    assert!(l.queue.is_empty() && l.last_verdict == 4);
}

#[test]
fn two_x_reaching_q_at_one_cut_land_the_highest() {
    // The coordinator's tie ruling.
    let all = ks(&[0, 1, 2, 3]);
    let mut l = open(4, 30);
    step(&mut l, 2, &[], &all, &all);
    step(&mut l, 3, &[], &all, &all);
    step(&mut l, 4, &[(0, 2, 0), (1, 2, 0)], &all, &all);
    let (_, v) = step(&mut l, 5, &[(2, 2, 0), (0, 3, 0), (1, 3, 0), (2, 3, 0)], &all, &all);
    assert_eq!(v, landed(3, 0, 5));
}

#[test]
fn the_landing_waits_for_the_current_voters_holder_quorum() {
    // A joiner (key 4) votes now: q(5) = 4 current voters must hold the state, the electorate's 3 alone don't place A.
    let now = ks(&[0, 1, 2, 3, 4]);
    let mut l = open(4, 30);
    step(&mut l, 2, &[], &now, &now);
    assert_eq!(step(&mut l, 3, &[(0, 2, 0), (1, 2, 0), (2, 2, 0)], &now, &now).1, None);
    // The joiner's holder `Ready` (a current voter, not in the electorate) completes it.
    let (rs, v) = step(&mut l, 4, &[(4, 2, 0)], &now, &now);
    assert_eq!(rs, vec![Ok(())]);
    assert_eq!(v, landed(2, 0, 4));
}

#[test]
fn a_late_cosign_inside_the_age_limit_lands_the_merge_after_a_signer_left() {
    // The coordinator's case: signers 0 and 1 sign X2, 1 leaves; 2 arrives later and co-signs X2 within the age limit.
    let all = ks(&[0, 1, 2, 3]);
    let after = ks(&[0, 2, 3]);
    let mut l = open(4, 5);
    step(&mut l, 2, &[], &all, &all);
    step(&mut l, 3, &[(0, 2, 0), (1, 2, 0)], &all, &all);
    for h in 4..7 {
        assert_eq!(step(&mut l, h, &[], &after, &after).1, None);
    }
    // At cut 7, g(7) - g(2) = 5 = the age limit: it still counts. q(3) = 2 current holders: 0 and 2.
    let (rs, v) = step(&mut l, 7, &[(2, 2, 0)], &after, &after);
    assert_eq!(rs, vec![Ok(())]);
    assert_eq!(v, landed(2, 0, 7));
}

#[test]
fn the_electorate_is_gone_when_no_grid_cut_can_still_reach_q() {
    let all = ks(&[0, 1, 2, 3]);
    let two = ks(&[0, 1]);
    let mut l = open(4, 30);
    step(&mut l, 2, &[], &all, &all);
    step(&mut l, 3, &[(0, 2, 0)], &all, &all);
    // Two leave: 0 and 1 are present, below q(4) = 3, and X2 has 0's signature only: {0} plus {0, 1} is 2.
    let (_, v) = step(&mut l, 4, &[], &two, &two);
    assert_eq!(v, Some(AgreeEvent::MergeFailed { package: pkg(), cut: cut(4), reason: MergeFailure::ElectorateGone }));
}

#[test]
fn a_signature_already_on_a_grid_cut_keeps_the_merge_open_when_members_leave() {
    // X2 has 0, 1 and 2; 2 and 3 leave. 2's signature still counts: X2 has q(4) = 3 electorate signers, and the two
    // current voters hold it (q(2) = 2), so it lands rather than failing.
    let all = ks(&[0, 1, 2, 3]);
    let two = ks(&[0, 1]);
    let mut l = open(4, 30);
    step(&mut l, 2, &[], &all, &all);
    let (_, v) = step(&mut l, 3, &[(2, 2, 0)], &all, &all);
    assert_eq!(v, None);
    let (_, v) = step(&mut l, 4, &[(0, 2, 0), (1, 2, 0)], &two, &two);
    assert_eq!(v, landed(2, 0, 4));
}

#[test]
fn differing_roots_fail_the_merge_on_three_aged_grid_cuts_in_a_row() {
    let all = ks(&[0, 1, 2, 3]);
    let age = 2;
    let mut l = open(4, age);
    let mut fail = None;
    for h in 2..20u64 {
        // Each cut, every member signs the previous grid cut: 0 and 1 one root, 2 and 3 another.
        let rs: Vec<(u8, u64, u8)> =
            if h >= 3 { vec![(0, h - 1, 0), (1, h - 1, 0), (2, h - 1, 1), (3, h - 1, 1)] } else { vec![] };
        let (_, v) = step(&mut l, h, &rs, &all, &all);
        if v.is_some() {
            fail = Some((h, v));
            break;
        }
    }
    let (h, v) = fail.expect("a verdict");
    // Grid cut x ages out at cut x + age + 1; X2, X3, X4 are the three in a row: the verdict comes at cut 4 + 3.
    assert_eq!(h, 7);
    let Some(AgreeEvent::MergeFailed { reason: MergeFailure::RootsDiffer { cuts, roots }, .. }) = v else {
        panic!("{v:?}")
    };
    assert_eq!(cuts, vec![cut(2), cut(3), cut(4)]);
    assert_eq!(roots, vec![(root(0), ks(&[0, 1])), (root(1), ks(&[2, 3]))]);
}

#[test]
fn members_still_catching_up_never_count_against_a_root() {
    // Fable's case, n = 7, q = 5: three on r0, two on r1, two present that haven't signed. The leading three plus the
    // two unsigned could reach 5, so no grid cut is differing; when the two sign r0, it lands.
    let all = ks(&[0, 1, 2, 3, 4, 5, 6]);
    let age = 2;
    let mut l = open(7, age);
    for h in 2..10u64 {
        let rs: Vec<(u8, u64, u8)> = if h >= 3 {
            vec![(0, h - 1, 0), (1, h - 1, 0), (2, h - 1, 0), (3, h - 1, 1), (4, h - 1, 1)]
        } else {
            vec![]
        };
        assert_eq!(step(&mut l, h, &rs, &all, &all).1, None, "cut {h}");
    }
    let x9 = [(0, 9, 0), (1, 9, 0), (2, 9, 0), (3, 9, 1), (4, 9, 1), (5, 9, 0), (6, 9, 0)];
    let (_, v) = step(&mut l, 10, &x9, &all, &all);
    assert_eq!(v, landed(9, 0, 10));
}

#[test]
fn absentees_never_make_roots_differ() {
    // n = 4, 0 and 1 agree, 2 and 3 are members but silent: no grid cut is differing (2 + 2 unsigned >= 3), and the
    // merge stays open with no deadline.
    let all = ks(&[0, 1, 2, 3]);
    let mut l = open(4, 2);
    for h in 2..30u64 {
        let rs: Vec<(u8, u64, u8)> = if h >= 3 { vec![(0, h - 1, 0), (1, h - 1, 0)] } else { vec![] };
        assert_eq!(step(&mut l, h, &rs, &all, &all).1, None, "cut {h}");
    }
    // Pruning keeps the signatures bounded by the age limit.
    let p = l.queue.front().unwrap();
    assert!(p.sigs.len() <= 3 && p.cuts.len() <= 3, "{} rows", p.sigs.len());
    assert!(l.grid.len() as u64 <= 2 + 2);
}

#[test]
fn ready_voids() {
    use VoidReason::{NoChange, NotAuthorized};
    let all = ks(&[0, 1, 2, 3]);
    let mut l = open(4, 3);
    step(&mut l, 2, &[], &all, &all);
    step(&mut l, 3, &[], &all, &all);
    let c = cut(4);
    assert!(l.on_cut(&c, cut(3).frame, EVERY));
    let other = ReadyPayload { package: PackageId(Hash([8; 32])), ..ready(2, 0) };
    assert_eq!(l.ready(k(0), &other, &c, &all), Err(NoChange), "not the open merge");
    let off_grid = ReadyPayload { x: CutRef { frame: Frame(121), ..cut(2) }, ..ready(2, 0) };
    assert_eq!(l.ready(k(0), &off_grid, &c, &all), Err(NotAuthorized), "not a grid cut");
    assert_eq!(l.ready(k(0), &ready(4, 0), &c, &all), Err(NotAuthorized), "X not below the including cut");
    let below = ReadyPayload { x: CutRef { height: 0, frame: Frame(0), ..cut(0) }, ..ready(2, 0) };
    assert_eq!(l.ready(k(0), &below, &c, &all), Err(NotAuthorized), "X below M's cut");
    // A member that is neither in the electorate nor a current voter (key 9 is a non-voting member).
    assert_eq!(l.ready(k(9), &ready(2, 0), &c, &all), Err(NotAuthorized));
    assert_eq!(l.ready(k(0), &ready(2, 0), &c, &all), Ok(()));
    assert_eq!(l.ready(k(0), &ready(2, 0), &c, &all), Err(NoChange), "a duplicate");
    // An equivocation: a second root for X2. Its earlier signature stops counting, and so do its later ones.
    assert_eq!(l.ready(k(0), &ready(2, 1), &c, &all), Err(NotAuthorized));
    assert!(l.queue[0].sigs.is_empty());
    assert_eq!(l.ready(k(0), &ready(3, 0), &c, &all), Err(NotAuthorized));
    assert_eq!(l.verdict(&c, true, &all, &all), None);
    // Past the age limit: by cut 7 the grid keeps cuts 3-7 (age + 2), so X2 is below it.
    for h in 5..7 {
        step(&mut l, h, &[], &all, &all);
    }
    let (rs, _) = step(&mut l, 7, &[(1, 2, 0)], &all, &all);
    assert_eq!(rs, vec![Err(NoChange)], "past the age limit");
}

#[test]
fn a_ready_at_or_below_the_previous_verdict_changes_nothing() {
    let all = ks(&[0, 1, 2, 3]);
    let mut l = open(4, 30);
    let second = PackageId(Hash([8; 32]));
    l.accept(second, cut(1), (0..4).map(k).collect());
    step(&mut l, 2, &[], &all, &all);
    // A `Ready` for the second merge while the first is open changes nothing.
    let c3 = cut(3);
    assert!(l.on_cut(&c3, cut(2).frame, EVERY));
    let r2 = ReadyPayload { package: second, x: cut(2), root: root(0) };
    assert_eq!(l.ready(k(0), &r2, &c3, &all), Err(VoidReason::NoChange));
    for a in 0..3 {
        l.ready(k(a), &ready(2, 0), &c3, &all).unwrap();
    }
    assert_eq!(l.verdict(&c3, true, &all, &all), landed(2, 0, 3));
    // The second opens; its X must lie above the first's landing cut (3).
    let c4 = cut(4);
    assert!(l.on_cut(&c4, c3.frame, EVERY));
    assert_eq!(l.ready(k(0), &r2, &c4, &all), Err(VoidReason::NoChange));
    let r3 = ReadyPayload { package: second, x: cut(3), root: root(0) };
    assert_eq!(l.ready(k(0), &r3, &c4, &all), Err(VoidReason::NoChange));
}

#[test]
fn own_signing_takes_the_newest_grid_cut_then_the_ones_others_name() {
    let all = ks(&[0, 1, 2, 3]);
    let me = k(3);
    let mut l = open(4, 30);
    for h in 2..6 {
        step(&mut l, h, &[], &all, &all);
    }
    // The pair caught up through grid cuts 2-5.
    for x in 2..6 {
        l.digest(pkg(), cut(x), root(0));
    }
    let first = l.due(me, 0).unwrap();
    assert_eq!(first.x, cut(5));
    // Not again within the retry; again after it, while it isn't in the chain.
    assert_eq!(l.due(me, 1), None);
    assert_eq!(l.due(me, OFFER_RETRY_NS).map(|r| r.x), Some(cut(5)));
    l.own(&first, true);
    assert_eq!(l.due(me, 3 * OFFER_RETRY_NS), None, "older grid cuts nobody named");
    // Member 1's X3 is counted: this member co-signs X3.
    step(&mut l, 6, &[(1, 3, 0)], &all, &all);
    let co = l.due(me, 4 * OFFER_RETRY_NS).unwrap();
    assert_eq!((co.x, co.root), (cut(3), root(0)));
    // A digest for a cut that isn't a live grid cut, or another package, is ignored.
    l.digest(PackageId(Hash([8; 32])), cut(6), root(0));
    l.digest(pkg(), CutRef { frame: Frame(1), ..cut(6) }, root(0));
    l.own(&co, true);
    assert_eq!(l.due(me, 5 * OFFER_RETRY_NS), None);
    // A reset forgets the digests.
    l.digest(pkg(), cut(6), root(0));
    l.reset(&pkg());
    assert_eq!(l.due(me, 6 * OFFER_RETRY_NS), None);
}

#[test]
fn a_member_started_from_a_start_record_signs_only_grid_cuts_after_its_start() {
    // @chunks-reviewer's Low 2: a restarted process may have a Ready in flight on its old chain for an X at or below
    // its start; signing that X again with another root would make its key an equivocator.
    let all = ks(&[0, 1, 2, 3]);
    let me = k(3);
    let mut l = open(4, 30);
    step(&mut l, 2, &[], &all, &all);
    for h in 3..5 {
        let (v, _) = step(&mut l, h, &[(1, h - 1, 0)], &all, &all);
        assert_eq!(v, vec![Ok(())]);
    }
    // What a joiner, or a restarted process, takes from its start record (`for_start` goes through `restore`).
    let mut r = l.for_start();
    for x in 2..5 {
        r.digest(pkg(), cut(x), root(0));
    }
    assert_eq!(r.due(me, 0), None, "X2-X4 are at or below the start, even though member 1 named them");
    step(&mut r, 5, &[], &all, &all);
    r.digest(pkg(), cut(5), root(0));
    assert_eq!(r.due(me, 0).map(|p| p.x), Some(cut(5)));
}

#[test]
fn a_grid_cut_is_the_first_final_cut_at_or_above_each_multiple() {
    let mut l = Landings::new(30);
    let at = |h: u64, f: u64| CutRef { line: LineId::origin(), height: h, frame: Frame(f) };
    assert!(!l.on_cut(&at(1, 30), Frame(0), 60));
    assert!(l.on_cut(&at(2, 66), Frame(30), 60));
    assert!(!l.on_cut(&at(3, 90), Frame(66), 60));
    // One cut past two multiples is one grid cut.
    assert!(l.on_cut(&at(4, 250), Frame(90), 60));
    assert!(l.on_cut(&at(5, 300), Frame(250), 60));
    assert_eq!(l.g, 3);
    assert_eq!(l.grid.iter().map(|c| c.cut.height).collect::<Vec<_>>(), vec![2, 4, 5]);
}

#[test]
fn a_grid_cut_past_the_age_limit_never_lands_even_when_a_leave_completes_its_holders() {
    // models/cuts rd-n4's P-A7 case: X2 has q_E, but the joiner (4) makes the holder quorum 4 of 5; once 2 leaves, the
    // holders would reach q(4) = 3, by which time X2 is past the age limit, so it doesn't land (a catch-up from it
    // would need the final log past keep_s).
    let five = ks(&[0, 1, 2, 3, 4]);
    let four = ks(&[0, 1, 3, 4]);
    let age = 2;
    let mut l = open(4, age);
    step(&mut l, 2, &[], &five, &five);
    assert_eq!(step(&mut l, 3, &[(0, 2, 0), (1, 2, 0), (3, 2, 0)], &five, &five).1, None);
    assert_eq!(step(&mut l, 4, &[], &five, &five).1, None);
    assert_eq!(step(&mut l, 5, &[], &five, &five).1, None);
    // Cut 6: g(6) - g(2) = 4 > 2, and 2 has left: no landing.
    assert_eq!(step(&mut l, 6, &[], &four, &four).1, None);
    // Inside the age limit the same leave lands it.
    let mut l = open(4, age);
    step(&mut l, 2, &[], &five, &five);
    step(&mut l, 3, &[(0, 2, 0), (1, 2, 0), (3, 2, 0)], &five, &five);
    assert_eq!(step(&mut l, 4, &[], &four, &four).1, landed(2, 0, 4));
}

#[test]
fn the_view_names_the_keys_the_landing_waits_on() {
    // rd-n4 under the ruling: 0 and 1 sign every grid cut, 2 has left, 3 (Byzantine) stays silent: the wait is for 3.
    let now = ks(&[0, 1, 3]);
    let mut l = open(4, 30);
    assert_eq!(l.view(&now, &now).unwrap().waiting, ks(&[0, 1, 3]), "nothing signed yet: every present member");
    step(&mut l, 2, &[], &now, &now);
    step(&mut l, 3, &[(0, 2, 0), (1, 2, 0)], &now, &now);
    let v = l.view(&now, &now).unwrap();
    assert_eq!((v.q, v.waiting), (3, ks(&[3])));
    assert_eq!(v.grid.iter().find(|(c, _)| *c == cut(2)).unwrap().1, vec![(root(0), ks(&[0, 1]))]);
    // With q_E reached and the holders short (a joiner, 4, votes), the wait is for the current voters lacking it.
    let five = ks(&[0, 1, 2, 3, 4]);
    let mut l = open(4, 30);
    step(&mut l, 2, &[], &five, &five);
    step(&mut l, 3, &[(0, 2, 0), (1, 2, 0), (2, 2, 0)], &five, &five);
    assert_eq!(l.view(&five, &five).unwrap().waiting, ks(&[3, 4]));
}
