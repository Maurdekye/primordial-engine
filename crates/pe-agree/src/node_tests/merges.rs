//! Packages and `M` (S3 v1.17; agreement.md 8a.1; S7 row 4a Part 2,
//! @ticket:primordial-engine/s7-row-4a-pe-agree-pe-seams-the-merge-back-seams): the store and the fetch by name,
//! inclusion once q voters hold the package, the vote gate, and the verdicts every member reaches alike at `M`'s
//! final cut.

use super::*;
use pe_seams::package::{
    Commitment, MERGE, MergeOutcome, MergePayload, MergeRefusal, PackageId, PackageIntent, SegmentId, SignedCommitment,
    SignedIntent, intents_root,
};

/// A package by member `b`: `n` intents stamped from `stamp`, on `base`, generation `generation`, after `pred`.
fn package(
    s: &Sim,
    b: usize,
    base: CutRef,
    generation: u64,
    pred: Option<PackageId>,
    n: u32,
    stamp: Frame,
) -> (SignedCommitment, Vec<SignedIntent>) {
    let signer = s.keys.signer(b);
    let segment = SegmentId { author: s.keys.key(b), line: LineId::origin(), base, generation, pred };
    let intents: Vec<SignedIntent> = (0..n)
        .map(|k| {
            PackageIntent {
                segment: segment.hash(),
                seq: k,
                stamp: Frame(stamp.0 + k as u64),
                class: Class::Input,
                payload: Bytes::from(format!("intent {generation} {k}")),
            }
            .sign(&signer)
        })
        .collect();
    let top = intents.iter().map(|i| i.intent.stamp).max().unwrap_or(Frame(0));
    let p = Commitment { segment, head: None, count: n, top, intents: intents_root(&intents) }.sign(&signer);
    (p, intents)
}

fn genesis_ref() -> CutRef {
    CutRef { line: LineId::origin(), height: 0, frame: Frame(0) }
}

fn present(s: &Sim) -> Frame {
    s.clock.frame_at(HostTime(s.now)).unwrap()
}

/// Member `i` submits `payload` as a Protocol entry stamped at its present.
fn submit_protocol(s: &mut Sim, i: usize, payload: Bytes) -> EntryRef {
    let at = present(s);
    let e = s.builders[i].next_unsigned(Class::Protocol, at, payload);
    let e = s.nodes[i].submit(e).expect("own entry refused");
    s.submitted[i].push(e.id());
    s.submitted_at[i].push(at);
    e.id()
}

/// Member `i` submits `M` for the commitment `p`.
fn submit_m(s: &mut Sim, i: usize, p: SignedCommitment) -> EntryRef {
    submit_protocol(s, i, MergePayload { commitment: p }.encode())
}

/// Each member's verdict on the merge entry `m`, with `F_M`, if it reported one.
fn verdicts(s: &Sim, m: EntryRef) -> Vec<Option<(MergeOutcome, Frame)>> {
    (0..s.nodes.len())
        .map(|i| {
            s.events[i].iter().find_map(|e| match e {
                AgreeEvent::Merged { entry, outcome, final_frame, .. } if *entry == m => Some((*outcome, *final_frame)),
                _ => None,
            })
        })
        .collect()
}

/// Every member decided `m` alike: returns the outcome.
fn decided_alike(s: &Sim, m: EntryRef) -> MergeOutcome {
    let v = verdicts(s, m);
    assert!(v.iter().all(|x| x.is_some()), "not decided everywhere: {v:?}");
    assert!(v.windows(2).all(|w| w[0] == w[1]), "decided differently: {v:?}");
    v[0].unwrap().0
}

/// The `M` of package `id` that member `b`'s driver signed from `take_protocol` (S3 v1.17: offered once q voters
/// hold the package), if any.
fn driven_m(s: &Sim, b: usize, id: PackageId) -> Option<EntryRef> {
    s.protocol[b].iter().find_map(|(e, payload, _)| {
        let p = MergePayload::decode(payload).flatten()?;
        (p.commitment.id() == id).then_some(*e)
    })
}

#[test]
fn an_accepted_package_is_decided_alike_and_reaches_every_member() {
    // The driver path: B offers the package, the voters fetch it at once, and S3 offers `M` once q voters hold it.
    for seed in [1701u64, 1702] {
        let mut s = Sim::new(4, seed);
        s.drive_protocol = true;
        s.run(6_000);
        let (p, intents) = package(&s, 3, genesis_ref(), 1, None, 300, Frame(10));
        let id = s.nodes[3].offer_package(p, intents.clone()).expect("own package refused");
        assert_eq!(id, p.id());
        assert!(driven_m(&s, 3, id).is_none(), "seed {seed}: M before anyone else held the package");
        s.run(9_000);
        let m = driven_m(&s, 3, id).unwrap_or_else(|| panic!("seed {seed}: no M offered"));
        assert_eq!(decided_alike(&s, m), MergeOutcome::Accepted, "seed {seed}");
        for i in 0..4 {
            let (q, got) = s.nodes[i].package(&id).unwrap_or_else(|| panic!("seed {seed}: member {i} lacks it"));
            assert_eq!((q, got.len()), (p, 300), "seed {seed}: member {i}");
        }
        let offered = s.protocol[3].iter().filter(|(e, _, _)| Some(*e) == driven_m(&s, 3, id)).count();
        assert_eq!(offered, 1, "seed {seed}: M offered again after it was in the log");
        assert!(s.assert_same_final_log() > 0);
    }
}

#[test]
fn m_is_offered_only_once_q_voters_hold_its_package() {
    // Two of the three others are cut off from B's sends: only one other can fetch, so q = 3 holders isn't reached
    // and no `M` is offered. When the link returns, they fetch, and `M` follows and is accepted.
    let mut s = Sim::new(4, 1711);
    s.drive_protocol = true;
    s.run(1_500);
    let (p, intents) = package(&s, 3, genesis_ref(), 1, None, 20, Frame(10));
    let at = s.now / MS;
    s.partition = Some((3, at, at + 3_000));
    let id = s.nodes[3].offer_package(p, intents).unwrap();
    s.run(at + 2_500);
    assert!(driven_m(&s, 3, id).is_none(), "M offered while B couldn't reach the voters");
    s.run(at + 9_000);
    let m = driven_m(&s, 3, id).expect("no M after the link returned");
    assert_eq!(decided_alike(&s, m), MergeOutcome::Accepted);
    assert!(s.assert_same_final_log() > 0);
}

#[test]
fn each_refusal_is_decided_alike() {
    let mut s = Sim::new(4, 1721);
    s.run(1_500);
    let now = present(&s);
    let mut cases: Vec<(EntryRef, MergeOutcome, &str)> = Vec::new();
    use MergeRefusal::*;
    // Stamped at or below its top intent.
    let (p, i) = package(&s, 3, genesis_ref(), 1, None, 5, Frame(now.0 + 600));
    s.nodes[3].offer_package(p, i).unwrap();
    cases.push((submit_m(&mut s, 3, p), MergeOutcome::Refused(MBelowIntents), "below intents"));
    // A base that isn't a checkpoint: the first cut after genesis shares genesis's 1 s bucket.
    let (p, i) = package(&s, 2, CutRef { line: LineId::origin(), height: 1, frame: Frame(6) }, 1, None, 5, Frame(10));
    s.nodes[2].offer_package(p, i).unwrap();
    cases.push((submit_m(&mut s, 2, p), MergeOutcome::Refused(BaseNotKept), "not a checkpoint"));
    // A predecessor that never merged.
    let ghost = PackageId(Hash::of("ghost", b""));
    let (p, i) = package(&s, 1, genesis_ref(), 2, Some(ghost), 5, Frame(10));
    s.nodes[1].offer_package(p, i).unwrap();
    cases.push((submit_m(&mut s, 1, p), MergeOutcome::Refused(PredecessorNotMerged), "no predecessor"));
    // Another member's commitment.
    let (p, i) = package(&s, 3, genesis_ref(), 7, None, 5, Frame(10));
    s.nodes[3].offer_package(p, i).unwrap();
    cases.push((submit_m(&mut s, 0, p), MergeOutcome::Refused(NotAuthorized), "not the author's"));
    s.run(6_000);
    for (m, want, what) in &cases {
        assert_eq!(decided_alike(&s, *m), *want, "{what}");
    }
    // A malformed payload is void as NotAuthorized, at every member.
    let mut bad = MERGE.to_vec();
    bad.extend_from_slice(&[1, 2, 3]);
    let m = submit_protocol(&mut s, 2, Bytes::from(bad));
    s.run(8_000);
    for i in 0..4 {
        assert_eq!(s.voids(i).iter().find(|v| v.0 == m).map(|v| v.1), Some(VoidReason::NotAuthorized), "member {i}");
    }
    assert!(s.assert_same_final_log() > 0);
}

#[test]
fn a_retry_is_already_merged_and_a_second_package_for_the_segment_is_refused() {
    let mut s = Sim::new(4, 1731);
    s.run(1_500);
    let (p, i) = package(&s, 3, genesis_ref(), 1, None, 5, Frame(10));
    s.nodes[3].offer_package(p, i).unwrap();
    let m1 = submit_m(&mut s, 3, p);
    s.run(4_000);
    assert_eq!(decided_alike(&s, m1), MergeOutcome::Accepted);
    // The retry: the same commitment again.
    let m2 = submit_m(&mut s, 3, p);
    // The same segment, other intents: another package.
    let (q, j) = package(&s, 3, genesis_ref(), 1, None, 6, Frame(10));
    assert_eq!(q.p.segment, p.p.segment);
    s.nodes[3].offer_package(q, j).unwrap();
    let m3 = submit_m(&mut s, 3, q);
    s.run(8_000);
    assert_eq!(decided_alike(&s, m2), MergeOutcome::AlreadyMerged);
    assert_eq!(decided_alike(&s, m3), MergeOutcome::Refused(MergeRefusal::SecondPackage));
    // A successor naming the accepted package merges after it.
    let (r, k) = package(&s, 3, genesis_ref(), 2, Some(p.id()), 4, Frame(10));
    s.nodes[3].offer_package(r, k).unwrap();
    let m4 = submit_m(&mut s, 3, r);
    s.run(11_000);
    assert_eq!(decided_alike(&s, m4), MergeOutcome::Accepted);
}

#[test]
fn the_window_and_the_budget_refuse_alike() {
    // A 2 s window: genesis is too old a base by the time M is final.
    let mut s = Sim::with(4, 1741, |c| c.merge_window_s = 2.0);
    s.run(3_000);
    let (p, i) = package(&s, 3, genesis_ref(), 1, None, 5, Frame(10));
    s.nodes[3].offer_package(p, i).unwrap();
    let m = submit_m(&mut s, 3, p);
    s.run(6_000);
    assert_eq!(decided_alike(&s, m), MergeOutcome::Refused(MergeRefusal::BaseNotKept), "past the window");
    // A budget of one byte: any history at all is over it.
    let mut s = Sim::with(4, 1742, |c| c.history_budget_bytes = 1);
    s.run(1_500);
    let (p, i) = package(&s, 3, genesis_ref(), 1, None, 5, Frame(10));
    s.nodes[3].offer_package(p, i).unwrap();
    let m = submit_m(&mut s, 3, p);
    s.run(4_500);
    assert_eq!(decided_alike(&s, m), MergeOutcome::Refused(MergeRefusal::HistoryBudget), "over the budget");
}

#[test]
fn an_m_signed_by_hand_that_waits_past_a_cut_is_decided_at_its_stamp_and_its_chain_goes_on() {
    // B signs `M` by hand before it stores the package: nobody can serve it, so a leader stops B's chain before `M`
    // (rule 7) while the other chains go on, and cuts pass `M`'s stamp. Once its window ends (L2) the stop lifts. Since
    // S3 v1.20 nothing is void as late: a cut includes `M`, it is decided at its stamp alike everywhere (never
    // accepted, since no voter held the package), and B's chain goes on. pe-app never does this: it offers the
    // package and signs the `M` that `take_protocol` offers.
    let mut s = Sim::with(4, 1751, |c| c.merge_window_s = 3.0);
    s.run(1_000);
    let (p, _) = package(&s, 3, genesis_ref(), 1, None, 5, Frame(10));
    let m = submit_m(&mut s, 3, p);
    let before = s.final_frame(0);
    s.run(7_000);
    assert!(s.final_frame(0).0 > before.0 + 120, "the other chains waited too");
    let later = *s.submitted[3].last().unwrap();
    s.run(9_000);
    let outcome = decided_alike(&s, m);
    eprintln!("the hand-signed M: {outcome:?}; passed at member 0: {}", s.passed(0).iter().any(|v| v.0 == m));
    assert_ne!(outcome, MergeOutcome::Accepted, "no voter held the package");
    for i in 0..4 {
        assert_eq!(s.voids(i), Vec::new(), "member {i} voided entries");
        assert!(
            s.passed(i).iter().any(|v| v.0 == m),
            "member {i}: no cut passed M's stamp first; the test doesn't bite"
        );
    }
    let fc = s.nodes[0].final_cut().unwrap().cut.clone();
    assert!(
        (0..fc.at.frame.0).filter_map(|f| s.nodes[0].entries_for_cut(&fc, Frame(f))).flatten().any(|e| e.id() == later),
        "B's chain stayed stopped after M expired"
    );
}

#[test]
fn a_member_admitted_after_the_base_decides_alike_from_its_start_record() {
    // Start v4: the joiner takes the window's checkpoints and the running byte count at E from its inviter.
    for seed in [1761u64, 1762] {
        let mut s = Sim::with_joiners(4, 3, seed);
        s.run(1_500);
        admit(&mut s, 0, 3, 3);
        s.run_to_epoch(0, 1, 3_000);
        s.join(3, 0, &[0, 1, 2], None);
        s.run(s.now / MS + 1_500);
        assert_eq!(s.nodes[3].members().len(), 4, "seed {seed}: the joiner isn't a member");
        // Genesis, long before E, is a base every member keeps; a non-checkpoint is refused by all, joiner included.
        let (p, i) = package(&s, 2, genesis_ref(), 1, None, 50, Frame(10));
        s.nodes[2].offer_package(p, i).unwrap();
        let good = submit_m(&mut s, 2, p);
        let (q, j) =
            package(&s, 1, CutRef { line: LineId::origin(), height: 1, frame: Frame(6) }, 1, None, 5, Frame(10));
        s.nodes[1].offer_package(q, j).unwrap();
        let bad = submit_m(&mut s, 1, q);
        s.run(s.now / MS + 5_000);
        assert_eq!(decided_alike(&s, good), MergeOutcome::Accepted, "seed {seed}");
        assert_eq!(decided_alike(&s, bad), MergeOutcome::Refused(MergeRefusal::BaseNotKept), "seed {seed}");
        assert!(s.nodes[3].package(&p.id()).is_some(), "seed {seed}: the joiner didn't fetch the package");
    }
}

/// The kept final log's first frame at member `i`.
fn kept(s: &Sim, i: usize) -> Frame {
    s.nodes[i].kept_from()
}

#[test]
fn history_is_kept_for_the_window_while_a_member_does_not_vote_or_a_driver_pins_it() {
    // keep_s 2 s, a 10 s window: without a pin the log is trimmed to the last ~2 s.
    let short = |c: &mut NodeConfig| {
        c.keep_s = 2.0;
        c.merge_window_s = 10.0;
    };
    let mut plain = Sim::with(4, 1771, short);
    plain.run(6_000);
    assert!(kept(&plain, 0).0 > 3 * 60, "the control kept from {:?}", kept(&plain, 0));
    // A non-voter: every member keeps from the window's start (here: genesis, 6 s < 10 s).
    let keys = TestKeys::new(1772, 4);
    let nv = vec![keys.key(3)];
    let mut s = Sim::with(4, 1772, move |c| {
        short(c);
        c.non_voters = nv.clone();
    });
    s.run(6_000);
    for i in 0..4 {
        assert_eq!(kept(&s, i), Frame(0), "member {i} trimmed under the automatic pin");
    }
    // Past the window the pin moves on with it.
    s.run(16_000);
    let start = s.final_frame(0).0.saturating_sub(600);
    assert!(kept(&s, 0).0 >= start.saturating_sub(60) && kept(&s, 0).0 <= start + 60, "kept from {:?}", kept(&s, 0));
    // A driver's pin, then its release.
    let mut d = Sim::with(4, 1773, short);
    d.run(1_000);
    let key = Hash::of("segment", b"x");
    d.nodes[0].pin_history(key, Frame(30));
    d.run(6_000);
    assert!(kept(&d, 0) <= Frame(30), "the pinned member trimmed past its pin: {:?}", kept(&d, 0));
    assert!(kept(&d, 1).0 > 3 * 60, "an unpinned member kept the window");
    d.nodes[0].unpin_history(&key);
    d.run(7_000);
    assert!(kept(&d, 0).0 > 3 * 60, "the pin outlived its release");
}

/// Every `M` of package `id` that member `b`'s driver signed, in order.
fn driven_ms(s: &Sim, b: usize, id: PackageId) -> Vec<EntryRef> {
    s.protocol[b]
        .iter()
        .filter_map(|(e, payload, _)| {
            let p = MergePayload::decode(payload).flatten()?;
            (p.commitment.id() == id).then_some(*e)
        })
        .collect()
}

#[test]
fn an_accepted_package_stays_with_its_holders_when_the_author_pushes_two_newer_ones() {
    // @design-reviewer's H1 on Parts 2-3: member 2 is cut off while B's merge is accepted. B then pushes two empty
    // packages of newer generations to the others and goes down. They keep the accepted one (a pending or accepted
    // `M` needs it), so member 2 still fetches it from them once it's back, and decides the merge like the rest.
    let mut s = Sim::new(4, 1741);
    s.drive_protocol = true;
    // Past the intents' top (frame 309), so `M` isn't refused as MBelowIntents.
    s.run(6_000);
    let at = s.now / MS;
    s.partition = Some((2, at, at + 12_000));
    let (p, intents) = package(&s, 3, genesis_ref(), 1, None, 300, Frame(10));
    let id = s.nodes[3].offer_package(p, intents).unwrap();
    s.run(at + 5_000);
    let m = driven_m(&s, 3, id).expect("no M offered");
    let v = verdicts(&s, m);
    for i in [0, 1, 3] {
        assert_eq!(v[i].map(|x| x.0), Some(MergeOutcome::Accepted), "member {i}: {v:?}");
    }
    assert!(s.nodes[2].package(&id).is_none(), "the test doesn't bite: member 2 already holds it");
    // A faulty B only pushes: no `M` follows its newer packages (with one pending, B itself would refuse a third).
    s.drive_protocol = false;
    for g in [2, 3] {
        let (q, none) = package(&s, 3, genesis_ref(), g, None, 0, Frame(10));
        s.nodes[3].offer_package(q, none).unwrap();
        let next = s.now / MS + 1_500;
        s.run(next);
        assert!(s.nodes[0].package(&q.id()).is_some(), "member 0 didn't take B's push of generation {g}");
    }
    for i in [0, 1] {
        assert!(s.nodes[i].package(&id).is_some(), "member {i} evicted the accepted package");
    }
    s.down_from[3] = s.now / MS;
    s.run(at + 25_000);
    assert!(s.nodes[2].package(&id).is_some(), "the member that lagged never got the accepted package");
    assert_eq!(verdicts(&s, m)[2].map(|x| x.0), Some(MergeOutcome::Accepted));
}

#[test]
fn bs_own_m_delayed_past_the_cuts_is_accepted_at_its_stamp() {
    // M1: B's sends are held for 1.5 s just after its driver signs `M`, so the others' final cuts pass its stamp
    // first. Before S3 v1.20 it was void as late everywhere and B offered it again; now it is final at its stamp once
    // B's sends flow, and accepted alike, with no second `M`.
    // The driver signs nothing until the voters hold the package; then B's sends are held from the moment it signs.
    let mut s = Sim::new(4, 1751);
    s.run(1_500);
    let (p, intents) = package(&s, 3, genesis_ref(), 1, None, 20, Frame(10));
    let id = s.nodes[3].offer_package(p, intents).unwrap();
    s.run(4_500);
    for i in 0..3 {
        assert!(s.nodes[i].package(&id).is_some(), "member {i} didn't fetch the package");
    }
    let at = s.now / MS;
    s.stall = Some((3, at, at + 1_500));
    s.drive_protocol = true;
    s.run(at + 100);
    let first = driven_m(&s, 3, id).expect("no M offered");
    s.run(at + 10_000);
    for i in 0..4 {
        assert!(
            s.passed(i).iter().any(|v| v.0 == first),
            "member {i}: no cut passed M's stamp first; the test doesn't bite"
        );
        assert_eq!(s.voids(i), Vec::new(), "member {i} voided entries");
    }
    let ms = driven_ms(&s, 3, id);
    assert_eq!(ms, vec![first], "B offered M again");
    assert_eq!(decided_alike(&s, first), MergeOutcome::Accepted);
    assert!(s.assert_same_final_log() > 0);
}

#[test]
fn a_held_merge_keeps_its_package_and_history_past_the_window_until_released_or_its_bound() {
    // 9.2's deferred merge: member 0 holds B's accepted merge and releases it later; member 2 holds it and never
    // releases, so its hold lapses at twice the window past the merge's final cut; member 1 is the control. B pushes
    // two newer empty packages once the merge's record left the window.
    let short = |c: &mut NodeConfig| {
        c.keep_s = 2.0;
        c.merge_window_s = 4.0;
    };
    let mut s = Sim::with(4, 1761, short);
    s.drive_protocol = true;
    s.run(1_000);
    let (p, intents) = package(&s, 3, genesis_ref(), 1, None, 5, Frame(10));
    let id = s.nodes[3].offer_package(p, intents).unwrap();
    // Hold at once, while the merge's record is in the window (a hold is taken only then).
    let decided = |s: &Sim| driven_m(s, 3, id).is_some_and(|m| verdicts(s, m)[..3].iter().all(|v| v.is_some()));
    while !decided(&s) && s.now / MS < 8_000 {
        let next = s.now / MS + 10;
        s.run(next);
    }
    let m = driven_m(&s, 3, id).expect("no M offered");
    let (outcome, fa) = verdicts(&s, m)[0].expect("not decided");
    assert_eq!(outcome, MergeOutcome::Accepted);
    let held_from: Vec<Frame> = (0..3).map(|i| kept(&s, i)).collect();
    assert!(s.nodes[0].hold_merge(id, held_from[0]), "member 0 didn't hold");
    assert!(s.nodes[2].hold_merge(id, held_from[2]), "member 2 didn't hold");
    let at = |frames: u64| ((fa.0 + frames) * 1000 / 60) as i64;
    // The merge's record leaves the window (4 s = 240 frames) by fa + 240; then B's two newer packages.
    s.run(at(270));
    for g in [2, 3] {
        let (q, none) = package(&s, 3, genesis_ref(), g, None, 0, Frame(10));
        s.nodes[3].offer_package(q, none).unwrap();
        let next = s.now / MS + 1_000;
        s.run(next);
    }
    for i in [0, 2] {
        assert!(s.nodes[i].package(&id).is_some(), "member {i} lost its held package");
        assert_eq!(kept(&s, i), held_from[i], "member {i} trimmed past its held base");
    }
    assert!(s.nodes[1].package(&id).is_none(), "the control kept the package: the test doesn't bite");
    assert!(kept(&s, 1) > held_from[1], "the control kept its history: the test doesn't bite");
    // Released: the history goes at the next trim.
    s.nodes[0].release_merge(&id);
    let next = s.now / MS + 1_000;
    s.run(next);
    assert!(kept(&s, 0) > held_from[0], "the hold outlived its release");
    // Never released: it lapses at fa + 2 x 240 frames, counted.
    assert_eq!(s.nodes[2].merges_lapsed(), 0, "lapsed early");
    s.run(at(480 + 60));
    assert_eq!(s.nodes[2].merges_lapsed(), 1, "the hold didn't lapse at its bound");
    let lapse: Vec<Frame> = s.events[2]
        .iter()
        .filter_map(|e| match e {
            AgreeEvent::MergeLapsed { package, at } if *package == id => Some(*at),
            _ => None,
        })
        .collect();
    assert_eq!(lapse, vec![Frame(fa.0 + 480)], "the lapse event, in final-log frames from the merge's final cut");
    assert!(kept(&s, 2) > held_from[2], "the lapsed hold still keeps history");
    assert_eq!(s.nodes[0].merges_lapsed(), 0, "a released hold counted as lapsed");
}
