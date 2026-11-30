//! Where a merge lands, end to end (S3 v1.19; agreement.md 8a.3; S7 row 4a-2,
//! @ticket:primordial-engine/s7-row-4a-2-pe-agree-ready-m-x-root-entries-plac): the driver gives its pair's digest
//! at each grid cut (`ready_root`), pe-agree offers the `Ready` entries through `take_protocol`, and every member
//! reaches the same verdict at the same cut.

use super::*;
use pe_seams::package::{
    Commitment, LandingView, MergeFailure, MergeOutcome, PackageId, PackageIntent, ReadyPayload, SegmentId,
    SignedCommitment, SignedIntent, intents_root,
};
use std::collections::BTreeSet;

/// A package by member `b` on the genesis cut: `n` intents stamped from frame 10.
fn package(s: &Sim, b: usize, n: u32) -> (SignedCommitment, Vec<SignedIntent>) {
    let signer = s.keys.signer(b);
    let base = CutRef { line: LineId::origin(), height: 0, frame: Frame(0) };
    let segment = SegmentId { author: s.keys.key(b), line: LineId::origin(), base, generation: 1, pred: None };
    let intents: Vec<SignedIntent> = (0..n)
        .map(|k| {
            PackageIntent {
                segment: segment.hash(),
                seq: k,
                stamp: Frame(10 + k as u64),
                class: Class::Input,
                payload: Bytes::from(format!("intent {k}")),
            }
            .sign(&signer)
        })
        .collect();
    let top = intents.iter().map(|i| i.intent.stamp).max().unwrap_or(Frame(0));
    (Commitment { segment, head: None, count: n, top, intents: intents_root(&intents) }.sign(&signer), intents)
}

/// The landing verdict member `i` reported for `id`, if any.
fn verdict(s: &Sim, i: usize, id: PackageId) -> Option<AgreeEvent> {
    s.events[i].iter().find_map(|e| match e {
        AgreeEvent::Landed { package, .. } | AgreeEvent::MergeFailed { package, .. } if *package == id => {
            Some(e.clone())
        }
        _ => None,
    })
}

/// Every member in `who` reported the same verdict for `id`: returns it.
fn verdict_alike(s: &Sim, who: &[usize], id: PackageId) -> AgreeEvent {
    let v: Vec<Option<AgreeEvent>> = who.iter().map(|i| verdict(s, *i, id)).collect();
    assert!(v.iter().all(|x| x.is_some()), "no verdict everywhere: {v:?}");
    assert!(v.windows(2).all(|w| w[0] == w[1]), "verdicts differ: {v:?}");
    v[0].clone().unwrap()
}

/// Whether member `i` accepted `id`'s merge.
fn accepted(s: &Sim, i: usize, id: PackageId) -> bool {
    s.events[i]
        .iter()
        .any(|e| matches!(e, AgreeEvent::Merged { package, outcome: MergeOutcome::Accepted, .. } if *package == id))
}

/// The `Ready` payloads member `i` signed for `id`.
fn readies(s: &Sim, i: usize, id: PackageId) -> Vec<ReadyPayload> {
    s.protocol[i].iter().filter_map(|(_, p, _)| ReadyPayload::decode(p).flatten()).filter(|r| r.package == id).collect()
}

/// `n` members on the driver path; member `b` offers a package and S3 offers `M`. Runs until every member accepted.
fn accepted_merge(n: u32, seed: u64, b: usize, f: impl Fn(&mut NodeConfig)) -> (Sim, PackageId) {
    let mut s = Sim::with(n, seed, f);
    s.drive_protocol = true;
    s.run(3_000);
    let (p, intents) = package(&s, b, 40);
    let id = s.nodes[b].offer_package(p, intents).expect("own package refused");
    let until = s.now / MS + 10_000;
    while s.now / MS < until && !(0..n as usize).all(|i| accepted(&s, i, id)) {
        s.run(s.now / MS + 100);
    }
    assert!((0..n as usize).all(|i| accepted(&s, i, id)), "seed {seed}: not accepted everywhere");
    (s, id)
}

#[test]
fn matching_roots_land_the_merge_alike_at_every_member() {
    for (n, seed) in [(4u32, 4101u64), (4, 4102), (7, 4103)] {
        let (mut s, id) = accepted_merge(n, seed, 1, |_| {});
        let view: LandingView = s.nodes[0].landing().expect("an open merge");
        assert_eq!(view.package, id);
        assert_eq!(view.electorate.len(), n as usize);
        let root = Hash([0x5A; 32]);
        s.ready_root = vec![Some(root); n as usize];
        s.run(s.now / MS + 5_000);
        let all: Vec<usize> = (0..n as usize).collect();
        let AgreeEvent::Landed { x, root: r, cut, .. } = verdict_alike(&s, &all, id) else { panic!("seed {seed}") };
        assert_eq!(r, root, "seed {seed}");
        assert!(cut.height > x.height, "seed {seed}: A's cut {cut:?} above X {x:?}");
        // One second of grid: A follows the first signatures by about a grid step and a cut.
        assert!(cut.frame.0 - x.frame.0 <= 3 * 60, "seed {seed}: A {} frames after X", cut.frame.0 - x.frame.0);
        assert!(s.nodes[0].landing().is_none(), "seed {seed}: the queue is empty after the landing");
        // Each member signed few: the newest grid cut at catch-up and each new one while pending.
        for i in 0..n as usize {
            let k = readies(&s, i, id).len();
            assert!((1..=4).contains(&k), "seed {seed}: member {i} signed {k} Ready entries");
        }
        assert!(s.assert_same_final_log() > 0);
    }
}

#[test]
fn a_silent_member_doesnt_hold_up_a_quorum() {
    // n = 4, q = 3: member 3's pair never catches up; the other three land it.
    let (mut s, id) = accepted_merge(4, 4111, 2, |_| {});
    let root = Hash([0x5B; 32]);
    s.ready_root = vec![Some(root), Some(root), Some(root), None];
    s.run(s.now / MS + 5_000);
    let AgreeEvent::Landed { root: r, .. } = verdict_alike(&s, &[0, 1, 2, 3], id) else { panic!() };
    assert_eq!(r, root);
    assert!(readies(&s, 3, id).is_empty());
}

#[test]
fn a_member_whose_pair_is_slow_is_waited_for_and_named() {
    // n = 4: only two pairs have caught up, so the landing waits, naming the other two; no deadline fails it.
    let (mut s, id) = accepted_merge(4, 4121, 0, |c| c.ready_age = 3);
    let root = Hash([0x5C; 32]);
    s.ready_root = vec![Some(root), Some(root), None, None];
    s.run(s.now / MS + 8_000);
    assert!((0..4).all(|i| verdict(&s, i, id).is_none()), "a verdict with two of q = 3");
    let v = s.nodes[1].landing().expect("still open");
    assert_eq!(v.waiting, s.sorted(&[2, 3]));
    // The third arrives: it lands.
    s.ready_root[2] = Some(root);
    s.run(s.now / MS + 4_000);
    assert!(matches!(verdict_alike(&s, &[0, 1, 2, 3], id), AgreeEvent::Landed { .. }));
}

#[test]
fn differing_roots_fail_the_merge_alike_after_three_aged_grid_cuts() {
    // n = 4, q = 3: two pairs on one root, two on another (an engine bug). Each aged grid cut is differing (2 + 0 < 3).
    let age = 3;
    let (mut s, id) = accepted_merge(4, 4131, 3, |c| c.ready_age = age);
    let (r0, r1) = (Hash([0x60; 32]), Hash([0x61; 32]));
    s.ready_root = vec![Some(r0), Some(r0), Some(r1), Some(r1)];
    s.run(s.now / MS + 15_000);
    let AgreeEvent::MergeFailed { reason: MergeFailure::RootsDiffer { cuts, roots }, .. } =
        verdict_alike(&s, &[0, 1, 2, 3], id)
    else {
        panic!("not RootsDiffer")
    };
    assert_eq!(cuts.len(), 3);
    assert!(cuts.windows(2).all(|w| w[0].height < w[1].height));
    let mut by_root: Vec<(Hash, Vec<MemberKey>)> = roots;
    by_root.sort();
    assert_eq!(by_root, vec![(r0, s.sorted(&[0, 1])), (r1, s.sorted(&[2, 3]))]);
    assert!(s.assert_same_final_log() > 0);
}

#[test]
fn an_electorate_that_leaves_fails_the_merge_as_gone() {
    // n = 4, q = 3: before any pair catches up, two members leave; two present can never reach q.
    let (mut s, id) = accepted_merge(4, 4141, 0, |c| c.ready_age = 3);
    for i in [2usize, 3] {
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        let e = s.builders[i].next_unsigned(Class::Protocol, present, Bytes::from_static(crate::LEAVE));
        s.nodes[i].submit(e).expect("own Leave refused");
    }
    s.run(s.now / MS + 6_000);
    let AgreeEvent::MergeFailed { reason, .. } = verdict_alike(&s, &[0, 1], id) else { panic!("not failed") };
    assert_eq!(reason, MergeFailure::ElectorateGone);
}

#[test]
fn would_land_agrees_with_the_final_rule() {
    // At every member, each final cut that reported `Landed` was the cut `would_land` answered for just before.
    let (mut s, id) = accepted_merge(4, 4151, 1, |_| {});
    let root = Hash([0x5D; 32]);
    s.ready_root = vec![Some(root); 4];
    let mut predicted: Vec<Option<CutRef>> = vec![None; 4];
    let until = s.now / MS + 5_000;
    while s.now / MS < until && (0..4).any(|i| verdict(&s, i, id).is_none()) {
        s.run(s.now / MS + 1);
        for (i, p) in predicted.iter_mut().enumerate() {
            if p.is_none()
                && let Some(c) = s.nodes[i].certified_child_of_final()
                && s.nodes[i].would_land(&c).is_some()
            {
                *p = Some(c.at);
            }
        }
    }
    for (i, p) in predicted.iter().enumerate() {
        let Some(AgreeEvent::Landed { cut, .. }) = verdict(&s, i, id) else { panic!("member {i}: no landing") };
        // A member may see the landing cut final before it ever queries it as a certified child (it went final in
        // one step); when it did query, the answer named that very cut.
        if let Some(p) = p {
            assert_eq!(*p, cut, "member {i}");
        }
    }
    assert!(predicted.iter().any(|p| p.is_some()), "no member queried the landing cut before it was final");
}

#[test]
fn a_member_admitted_while_a_merge_is_pending_counts_alike_from_its_start_record() {
    // Start v5: the joiner takes the grid, the landing queue and the counted signatures at E. The electorate stays the
    // three of M's epoch (q = 2); the joiner, a current voter, holds the state through its own `Ready`.
    for seed in [4161u64, 4162] {
        let mut s = Sim::with_joiners(4, 3, seed);
        s.drive_protocol = true;
        s.run(2_000);
        let (p, intents) = package(&s, 2, 30);
        let id = s.nodes[2].offer_package(p, intents).expect("own package refused");
        s.run(6_000);
        assert!((0..3).all(|i| accepted(&s, i, id)), "seed {seed}: not accepted");
        // One signer before the join: X has one signature in the start record.
        let root = Hash([0x5E; 32]);
        s.ready_root[0] = Some(root);
        s.run(s.now / MS + 1_500);
        assert!((0..3).all(|i| verdict(&s, i, id).is_none()), "seed {seed}: landed with one of q = 2");
        admit(&mut s, 0, 3, 3);
        s.run_to_epoch(0, 1, 3_000);
        s.join(3, 0, &[0, 1, 2], None);
        let v = s.nodes[3].landing().expect("the joiner sees the open merge");
        assert_eq!((v.package, v.electorate.clone(), v.q), (id, s.sorted(&[0, 1, 2]), 2), "seed {seed}");
        // Its view is E's: the inviter may already be some final cuts past E, so the two are compared only by verdict.
        s.ready_root = vec![Some(root); 4];
        s.run(s.now / MS + 4_000);
        let AgreeEvent::Landed { root: r, .. } = verdict_alike(&s, &[0, 1, 2, 3], id) else { panic!("seed {seed}") };
        assert_eq!(r, root);
    }
}

#[test]
fn matching_roots_land_the_merge_at_every_n_from_one_to_eight() {
    for n in 1u32..=8 {
        let seed = 4160 + n as u64;
        let (mut s, id) = accepted_merge(n, seed, (n as usize) - 1, |_| {});
        let root = Hash([0x70 + n as u8; 32]);
        s.ready_root = vec![Some(root); n as usize];
        s.run(s.now / MS + 5_000);
        let all: Vec<usize> = (0..n as usize).collect();
        let AgreeEvent::Landed { root: r, .. } = verdict_alike(&s, &all, id) else { panic!("n = {n}: not landed") };
        assert_eq!(r, root, "n = {n}");
        assert!(s.assert_same_final_log() > 0, "n = {n}");
    }
}

/// Member `i` signs `r` directly, as a hostile client would: no pair behind it, any root, any cut.
fn sign_ready(s: &mut Sim, i: usize, r: ReadyPayload) -> EntryRef {
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let e = s.builders[i].next_unsigned(Class::Protocol, present, r.encode());
    let e = s.nodes[i].submit(e).expect("own Ready refused");
    s.submitted[i].push(e.id());
    s.submitted_at[i].push(present);
    e.id()
}

/// Runs `ms` more, with member `h` signing every live grid cut of the open merge once with each root in `roots`.
fn run_hostile(s: &mut Sim, h: usize, id: PackageId, roots: &[Hash], ms: i64) -> Vec<EntryRef> {
    let mut signed: BTreeSet<CutRef> = BTreeSet::new();
    let mut ids = Vec::new();
    let until = s.now / MS + ms;
    while s.now / MS < until {
        s.run(s.now / MS + 50);
        let Some(v) = s.nodes[h].landing() else { continue };
        for (x, _) in v.grid {
            if signed.insert(x) {
                for root in roots {
                    ids.push(sign_ready(s, h, ReadyPayload { package: id, x, root: *root }));
                }
            }
        }
    }
    ids
}

#[test]
fn a_hostile_member_signing_both_roots_is_dropped_and_lifts_neither() {
    // n = 4, q = 3, t = 1. Member 3 is hostile: on every grid cut it signs r1, then r0, and once a cut that isn't a
    // grid cut. Two roots for one (M, X) make it an equivocator: its signatures go and it leaves the present
    // electorate, so it can't lift either root to q.
    // (a) 0, 1 and 2 hold r0: r0 lands on the three honest keys. The off-grid Ready is void.
    let (mut s, id) = accepted_merge(4, 4171, 1, |c| c.ready_age = 4);
    let (r0, r1) = (Hash([0x80; 32]), Hash([0x81; 32]));
    s.ready_root = vec![Some(r0), Some(r0), Some(r0), None];
    let v = s.nodes[3].landing().expect("an open merge");
    let off = CutRef { frame: Frame(v.m_cut.frame.0 + 1), ..v.m_cut };
    let bogus = sign_ready(&mut s, 3, ReadyPayload { package: id, x: off, root: r1 });
    run_hostile(&mut s, 3, id, &[r1, r0], 8_000);
    let AgreeEvent::Landed { root, .. } = verdict_alike(&s, &[0, 1, 2, 3], id) else { panic!("(a) not landed") };
    assert_eq!(root, r0);
    assert!(
        s.events[0].iter().any(|e| matches!(e, AgreeEvent::Voided { entry, .. } if *entry == bogus)),
        "the off-grid Ready wasn't voided"
    );
    assert!(s.assert_same_final_log() > 0);
    // (b) 2 holds r1 (an engine bug): r0 would reach q with the hostile key's r0, but the key is dropped, so r0 has
    // {0, 1} against q = 3 and the merge fails as RootsDiffer, alike, with the hostile key in neither root's signers.
    let (mut s, id) = accepted_merge(4, 4173, 1, |c| c.ready_age = 3);
    s.ready_root = vec![Some(r0), Some(r0), Some(r1), None];
    run_hostile(&mut s, 3, id, &[r1, r0], 15_000);
    let AgreeEvent::MergeFailed { reason: MergeFailure::RootsDiffer { roots, .. }, .. } =
        verdict_alike(&s, &[0, 1, 2, 3], id)
    else {
        panic!("(b) not RootsDiffer")
    };
    let mut by_root = roots;
    by_root.sort();
    assert_eq!(by_root, vec![(r0, s.sorted(&[0, 1])), (r1, s.sorted(&[2]))]);
    assert!(s.assert_same_final_log() > 0);
}

#[test]
fn a_hostile_member_backing_the_minority_root_fails_the_merge_alike_never_lands_it() {
    // n = 4, q = 3: 0 and 1 hold r0, 2 holds r1, and hostile 3 signs only r1. No root reaches q on any grid cut and
    // no one is unsigned, so three aged grid cuts in a row give RootsDiffer, the same at every member; r1 never lands.
    let (mut s, id) = accepted_merge(4, 4172, 0, |c| c.ready_age = 3);
    let (r0, r1) = (Hash([0x82; 32]), Hash([0x83; 32]));
    s.ready_root = vec![Some(r0), Some(r0), Some(r1), None];
    run_hostile(&mut s, 3, id, &[r1], 15_000);
    let AgreeEvent::MergeFailed { reason: MergeFailure::RootsDiffer { .. }, .. } = verdict_alike(&s, &[0, 1, 2, 3], id)
    else {
        panic!("not RootsDiffer")
    };
    assert!(s.assert_same_final_log() > 0);
}
