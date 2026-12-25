//! [`crate::sigs`]'s store and pair states (M2 F1): R4, R5, R6 and @fable-reviewer's A2 and A3.

use pe_seams::{CATCHING_UP_PERIODS, Frame, Hash, MemberKey, PairState, PairView, SigEvent, SigPoint, Signature};

use crate::sigs::{AHEAD_SIGS, FrameSig, MAX_DIGESTS, MAX_EVENTS, SIG_BURST, SIG_REFILL_NS, Sigs, Taken, WINDOW_SIGS};

const N: u64 = 120;

fn k(n: u8) -> MemberKey {
    MemberKey([n; 32])
}
fn h(s: &str) -> Hash {
    Hash::of("t", s.as_bytes())
}
fn sig(signer: MemberKey, frame: u64, digest: &str, root: &str, revision: u64) -> FrameSig {
    FrameSig { signer, frame: Frame(frame), digest: h(digest), root: h(root), revision, sig: Signature([0; 64]) }
}
fn state(s: &Sigs, a: MemberKey, b: MemberKey) -> PairState {
    s.pair_states().into_iter().find(|p| p.a == a && p.b == b).map_or(PairState::Unknown, |p| p.state)
}
fn desynced_event(events: &[SigEvent]) -> bool {
    events.iter().any(|e| matches!(e, SigEvent::Pair(PairView { state: PairState::Desynced { .. }, .. })))
}
/// Signatures taken each at its own frame as the present (the budget is the node's, before the check).
fn take_all(s: &mut Sigs, sigs: &[FrameSig]) -> Vec<Taken> {
    sigs.iter().map(|f| s.take(f, Frame(f.frame.0.max(N)))).collect()
}

/// As the node takes one: the sender's budget first, then the signature.
fn charge_and_take(s: &mut Sigs, f: &FrameSig, present: Frame, now_ns: i64) -> Option<Taken> {
    s.charge(f.signer, now_ns).then(|| s.take(f, present))
}

// R4: a digest decides which roots are compared. Equal digests with equal roots are in step; equal digests with
// different roots are desynced; different digests are never desynced, and become "catching up" after
// CATCHING_UP_PERIODS periods with no match.
#[test]
fn a_different_digest_is_catching_up_never_desynced() {
    let (a, b) = (k(1), k(2));
    let mut s = Sigs::new(N);
    take_all(&mut s, &[sig(a, N, "d1", "r", 1), sig(b, N, "d1", "r", 1)]);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(N) });
    for i in 2..=1 + CATCHING_UP_PERIODS {
        take_all(&mut s, &[sig(a, i * N, "dA", "r1", i), sig(b, i * N, "dB", "r2", i)]);
        let want = if i < 1 + CATCHING_UP_PERIODS {
            PairState::InStep { at: Frame(N) }
        } else {
            PairState::CatchingUp { last_in_step: Some(Frame(N)) }
        };
        assert_eq!(state(&s, a, b), want, "after frame {}", i * N);
    }
    assert!(!desynced_event(&s.take_events()), "a digest mismatch desynced the pair");
    let f = (2 + CATCHING_UP_PERIODS) * N;
    take_all(&mut s, &[sig(a, f, "d2", "x", 9), sig(b, f, "d2", "y", 9)]);
    assert_eq!(
        state(&s, a, b),
        PairState::Desynced { since: Frame(f), roots: [h("x"), h("y")], last_in_step: Some(Frame(N)) }
    );
}

// A desync stays until a later frame is in step; a later desynced frame keeps the first `since`.
#[test]
fn a_desync_stays_until_a_later_frame_is_in_step() {
    let (a, b) = (k(1), k(2));
    let mut s = Sigs::new(N);
    take_all(&mut s, &[sig(a, N, "d", "x", 1), sig(b, N, "d", "y", 1)]);
    let desynced = PairState::Desynced { since: Frame(N), roots: [h("x"), h("y")], last_in_step: None };
    assert_eq!(state(&s, a, b), desynced);
    take_all(&mut s, &[sig(a, 2 * N, "d2", "x2", 2), sig(b, 2 * N, "d2", "y2", 2)]);
    assert_eq!(state(&s, a, b), desynced, "a later desynced frame keeps the first");
    take_all(&mut s, &[sig(a, 3 * N, "d3", "z", 3), sig(b, 3 * N, "d3", "z", 3)]);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(3 * N) });
}

// R6: signatures are signed, so a third party compares two others.
#[test]
fn a_third_party_compares_two_others() {
    let (a, b, c) = (k(1), k(2), k(3));
    let mut s = Sigs::new(N);
    assert!(s.own(a, SigPoint { frame: Frame(N), digest: h("d"), root: h("r") }).is_some());
    take_all(&mut s, &[sig(b, N, "d", "r", 1), sig(c, N, "d", "q", 1)]);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(N) });
    assert!(matches!(state(&s, a, c), PairState::Desynced { .. }));
    assert_eq!(
        state(&s, b, c),
        PairState::Desynced { since: Frame(N), roots: [h("r"), h("q")], last_in_step: None },
        "the pair this member isn't in"
    );
}

// R5: a higher revision replaces a root; two roots under one revision are misbehaviour and change nothing. A
// member's revisions carry its durable start counter, so a restart never reuses one.
#[test]
fn revisions_replace_and_a_reused_one_is_misbehaviour() {
    let (a, b) = (k(1), k(2));
    let mut s = Sigs::new(N);
    take_all(&mut s, &[sig(a, N, "d", "r", 1), sig(b, N, "d", "bad", 1)]);
    assert!(matches!(state(&s, a, b), PairState::Desynced { .. }));
    // The same revision, another root: misbehaviour, nothing else.
    assert_eq!(take_all(&mut s, &[sig(b, N, "d", "r", 1)]), vec![Taken::Misbehaviour]);
    assert!(matches!(state(&s, a, b), PairState::Desynced { .. }));
    assert!(s.take_events().iter().any(|e| matches!(e, SigEvent::Misbehaviour { signer, .. } if *signer == b)));
    // A lower revision: nothing.
    assert_eq!(take_all(&mut s, &[sig(b, N, "d", "r", 0)]), vec![Taken::Same]);
    // A higher one (a corrected signature, note 4.3 step 1) replaces the root.
    assert_eq!(take_all(&mut s, &[sig(b, N, "d", "r", 2)]), vec![Taken::Kept]);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(N) });
}

// R5, the restart: a member's revisions carry its durable start counter, so a restarted member signs above
// everything it signed before, and a peer sees a correction, not misbehaviour.
#[test]
fn a_restart_signs_under_a_higher_revision() {
    let b = k(2);
    let p = |root: &str| SigPoint { frame: Frame(N), digest: h("d"), root: h(root) };
    let mut before = Sigs::new(N);
    before.set_boot(4);
    let r1 = before.own(b, p("x")).expect("signed");
    assert_eq!(before.own(b, p("x")), None, "the same frame, digest and root again sends nothing");
    let mut after = Sigs::new(N);
    after.set_boot(5);
    let r2 = after.own(b, p("y")).expect("signed");
    assert!(r2 > r1, "{r2:#x} after {r1:#x}");
    let mut peer = Sigs::new(N);
    take_all(&mut peer, &[sig(b, N, "d", "x", r1), sig(b, N, "d", "y", r2)]);
    assert!(!peer.take_events().iter().any(|e| matches!(e, SigEvent::Misbehaviour { .. })));
}

// A2: a member that signs too much stays within its caps, and the other pairs are untouched.
#[test]
fn a_flood_of_valid_signatures_stays_within_the_caps() {
    let (a, b, f) = (k(1), k(2), k(9));
    let mut s = Sigs::new(N);
    take_all(&mut s, &[sig(a, N, "d", "r", 1), sig(b, N, "d", "r", 1)]);
    // Many digests for one frame at one instant: the burst budget takes the first SIG_BURST, each a higher revision
    // that replaces the lowest past the digest cap; the rest are over budget, never checked or kept.
    let t0 = 1 << 40;
    let taken: Vec<Option<Taken>> =
        (0..200u64).map(|i| charge_and_take(&mut s, &sig(f, N, &format!("d{i}"), "r", i + 1), Frame(N), t0)).collect();
    assert_eq!(taken.iter().filter(|t| **t == Some(Taken::Kept)).count(), SIG_BURST as usize, "the burst budget");
    assert_eq!(taken.iter().filter(|t| t.is_none()).count(), 200 - SIG_BURST as usize);
    assert_eq!(s.digests_held(f, Frame(N)), MAX_DIGESTS, "the digest cap");
    // Spread out, within the budget: still at most MAX_DIGESTS per frame, the newest revisions kept.
    let mut t = t0;
    for i in 0..200u64 {
        t += SIG_REFILL_NS;
        charge_and_take(&mut s, &sig(f, N, &format!("e{i}"), "r", 1000 + i), Frame(N), t);
    }
    assert_eq!(s.digests_held(f, Frame(N)), MAX_DIGESTS);
    // Off the grid and far ahead: not kept.
    assert_eq!(s.take(&sig(f, N + 1, "d", "r", 1), Frame(N)), Taken::OutOfWindow);
    let far = N * (AHEAD_SIGS + 2);
    assert_eq!(s.take(&sig(f, far, "d", "r", 1), Frame(N)), Taken::OutOfWindow);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(N) });
    // The events held are bounded; past the bound they are counted.
    for i in 0..(MAX_EVENTS as u64 + 10) {
        s.take(&sig(f, N, "e199", &format!("other{i}"), 1199), Frame(N));
    }
    assert!(s.take_events().len() <= MAX_EVENTS);
    assert!(s.events_dropped() > 0);
    // The window behind: pruned.
    s.prune(Frame(N * (WINDOW_SIGS + 3)));
    assert_eq!(s.slots(), 0);
}

// The budget refills at its rate, the remainder of a period kept.
#[test]
fn the_budget_refills_at_its_rate() {
    let f = k(9);
    let mut s = Sigs::new(N);
    let t0 = 1 << 40;
    assert_eq!((0..SIG_BURST + 5).filter(|_| s.charge(f, t0)).count(), SIG_BURST as usize);
    // Ten and a half periods, in steps of one and a half: 10 tokens, not the 7 a refill that drops the remainder gives.
    let mut t = t0;
    let mut got = 0;
    for _ in 0..7 {
        t += SIG_REFILL_NS * 3 / 2;
        while s.charge(f, t) {
            got += 1;
        }
    }
    assert_eq!(got, 10);
}

// (M2 F6, plan row "signatures at exactly s") Membership by the fold: b is kicked at s = 2N, so it is a member
// through 2N. Its signature for 2N counts and pairs; the one for 3N goes, and the pair compared at 3N before the kick
// was held is compared again from what is left. Another member's signature for 3N doesn't pair b; one for 2N does.
// The pair goes with b's last signature in the window; the kick undone, b's signatures count and the pair is back.
#[test]
fn a_kicked_key_signs_through_its_kick_frame_and_an_undone_kick_brings_its_pairs_back() {
    let (a, b, c) = (k(1), k(2), k(3));
    let s_kick = 2 * N;
    let mut s = Sigs::new(N);
    take_all(&mut s, &[sig(a, N, "d1", "r", 1), sig(b, N, "d1", "r", 1)]);
    take_all(&mut s, &[sig(a, 2 * N, "d2", "r", 1), sig(b, 2 * N, "d2", "r", 1)]);
    take_all(&mut s, &[sig(a, 3 * N, "d3", "r", 1), sig(b, 3 * N, "d3", "r", 1)]);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(3 * N) });
    let kicked = |k: &MemberKey, f: Frame| *k != b || f.0 <= s_kick;
    s.retain_by(&[a, c], kicked);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(s_kick) }, "no pair state above s");
    take_all(&mut s, &[sig(c, 3 * N, "d3", "r", 1)]);
    s.retain_by(&[a, c], kicked);
    let pairs = |s: &Sigs| s.pair_states().into_iter().map(|p| (p.a, p.b)).collect::<Vec<_>>();
    assert_eq!(pairs(&s), vec![(a, b), (a, c)], "b is not paired at 3N");
    take_all(&mut s, &[sig(c, 2 * N, "d2", "r", 1)]);
    assert_eq!(state(&s, b, c), PairState::InStep { at: Frame(s_kick) }, "b's signature for s counts");
    // Out of the window: b holds no signature, and its pairs go.
    s.prune(Frame(s_kick + (WINDOW_SIGS + 1) * N));
    s.retain_by(&[a, c], kicked);
    assert!(pairs(&s).iter().all(|(x, y)| *x != b && *y != b), "{:?}", pairs(&s));
    // The kick undone: b is present again, and its next signature pairs.
    let f = s_kick + (WINDOW_SIGS + 2) * N;
    s.retain_by(&[a, b, c], |_, _| true);
    take_all(&mut s, &[sig(a, f, "d", "r", 1), sig(b, f, "d", "r", 1)]);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(f) }, "the pair is back");
}

// A3: a match below the pair's newest compared frame is recorded and leaves the state alone.
#[test]
fn a_late_match_is_recorded_and_changes_nothing() {
    let (a, b) = (k(1), k(2));
    let mut s = Sigs::new(N);
    take_all(&mut s, &[sig(a, 2 * N, "d2", "r", 1), sig(b, 2 * N, "d2", "r", 1)]);
    s.take_events();
    take_all(&mut s, &[sig(a, N, "d1", "x", 1), sig(b, N, "d1", "y", 1)]);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(2 * N) });
    assert_eq!(s.take_events(), vec![SigEvent::Late { a, b, frame: Frame(N), in_step: false }]);
}

// R9 (@api-eng's first call): an on-demand signature for the same frame, digest and root is the one given before; a
// different root takes a higher revision; none of it enters the shared signatures or the pairs.
#[test]
fn an_on_demand_signature_is_reused_and_kept_apart() {
    let mut s = Sigs::new(N);
    s.set_boot(3);
    let p = |frame: u64, root: &str| SigPoint { frame: Frame(frame), digest: h("d"), root: h(root) };
    let (r1, fresh) = s.on_demand(p(N + 7, "x"));
    assert!(fresh);
    assert_eq!(s.on_demand(p(N + 7, "x")), (r1, false), "the same state is signed once");
    let (r2, fresh) = s.on_demand(p(N + 7, "y"));
    assert!(fresh && r2 > r1, "another root, a higher revision");
    assert_eq!(s.slots(), 0, "kept apart from the shared signatures");
    assert!(s.pair_states().is_empty());
}

// L3 (@fable-reviewer on F1b): after a rate change the replica still records the old interval's frames; this member's
// own signatures of them are refused, and counted, until it follows.
#[test]
fn an_own_signature_off_the_grid_is_refused_and_counted() {
    let me = k(1);
    let mut s = Sigs::new(N);
    let point = |frame: u64| SigPoint { frame: Frame(frame), digest: h("d"), root: h("r") };
    assert!(s.own(me, point(N)).is_some(), "on the grid");
    assert_eq!(s.own_off_grid(), 0);
    s.set_every(117);
    assert!(s.own(me, point(2 * N)).is_none(), "the old interval's frame");
    assert_eq!(s.own_off_grid(), 1);
    assert!(s.own(me, point(2 * 117)).is_some(), "the new interval's");
    assert_eq!(s.own_off_grid(), 1);
}

// (M2 F6, `Node::rebase`; @neon-reviewer's finding 2 on F5's live join) After a re-base, this member's pairs start
// again: `Unknown` at once, and a later mismatch is desynced from a frame at or above the base, not from the replaced
// world's. Another member's pair is untouched.
#[test]
fn a_rebase_restarts_this_members_pairs_from_the_base() {
    let (me, b, c) = (k(1), k(2), k(3));
    let mut s = Sigs::new(N);
    take_all(&mut s, &[sig(me, N, "d", "x", 1), sig(b, N, "d", "y", 1), sig(c, N, "d", "y", 1)]);
    assert!(matches!(state(&s, me, b), PairState::Desynced { since: Frame(N), .. }));
    let others = state(&s, b, c);
    let base = Frame(3 * N);
    s.restart_pairs_of(me, base);
    assert_eq!(state(&s, me, b), PairState::Unknown, "this member's pair starts again");
    assert_eq!(state(&s, b, c), others, "another member's pair is untouched");
    take_all(&mut s, &[sig(me, 4 * N, "e", "x2", 2), sig(b, 4 * N, "e", "y2", 2)]);
    match state(&s, me, b) {
        PairState::Desynced { since, .. } => assert!(since >= base, "desynced since {since:?}, below the base"),
        other => panic!("expected a fresh desync, got {other:?}"),
    }
}

// (M2 F6, @engine-architect's ruling on F5's owed row 3: "no keeper = any desync") A member that gives up on its
// history from `low` for good desyncs its pairs with every other member from `low`, with no roots compared, each a
// Pair event; a pair already desynced keeps its own. A third party's pair is untouched. A later frame in step clears
// it only from the hole up (no frame below it), the give-up survives a pair rebuilt from the held signatures, and a
// re-base clears it (a keeper appeared and the member re-based).
#[test]
fn giving_up_a_hole_desyncs_this_member_s_pairs_until_a_frame_is_in_step_again() {
    let (a, b, c, d) = (k(1), k(2), k(3), k(4));
    let mut s = Sigs::new(N);
    take_all(&mut s, &[sig(a, N, "d", "r", 1), sig(b, N, "d", "r", 1), sig(c, N, "d", "r", 1)]);
    take_all(&mut s, &[sig(d, N, "d", "x", 1)]);
    let _ = s.take_events();
    let low = Frame(2 * N + 7);
    // Given up with the present at N, the newest frame compared: 2N below is still compared, not late.
    s.give_up_pairs_of(b, &[a, b, c, d], low, Frame(N));
    let given_up = |last| PairState::Desynced { since: low, roots: [Hash([0; 32]); 2], last_in_step: last };
    assert_eq!(state(&s, a, b), given_up(Some(Frame(N))), "b with a");
    assert_eq!(state(&s, b, c), given_up(Some(Frame(N))), "b with c");
    assert_eq!(
        state(&s, b, d),
        PairState::Desynced { since: Frame(N), roots: [h("r"), h("x")], last_in_step: None },
        "already desynced: its own kept"
    );
    assert_eq!(state(&s, a, c), PairState::InStep { at: Frame(N) }, "a third party's pair untouched");
    let events = s.take_events();
    let pair_events = events.iter().filter(|e| matches!(e, SigEvent::Pair(_))).count();
    assert_eq!(pair_events, 2, "one event a changed pair: {events:?}");
    // (@engine-architect's M1 on fe479d130) A frame in step below the hole (a late signature of b's) leaves it.
    take_all(&mut s, &[sig(a, 2 * N, "d2", "z", 2), sig(b, 2 * N, "d2", "z", 2)]);
    assert_eq!(state(&s, a, b), given_up(Some(Frame(2 * N))), "in step at 2N, below the hole at 2N+7: still given up");
    // A pair rebuilt from the held signatures (retain_by's redo: c's signature at N goes) gets the give-up back.
    s.retain_by(&[a, b, c, d], |key, f| !(*key == c && f.0 == N));
    assert!(
        matches!(state(&s, b, c), PairState::Desynced { since, roots, .. } if since == low && roots == [Hash([0; 32]); 2]),
        "rebuilt: {:?}",
        state(&s, b, c)
    );
    // A re-base is the way out: b's pairs start again, and a frame in step below the old hole counts.
    s.restart_pairs_of(b, Frame(2 * N));
    take_all(&mut s, &[sig(a, 3 * N, "d3", "z", 3), sig(b, 3 * N, "d3", "z", 3)]);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(3 * N) }, "after the re-base: in step");
}

// (M3 A8 1f, @neon-reviewer's Medium) A give-up raises the pair's compared frame past the present, but says nothing of
// what the other holds: the newest frame signed alike stays, and moves on only with a digest both signed.
#[test]
fn a_give_up_leaves_the_frame_two_members_signed_alike() {
    let (a, b) = (k(1), k(2));
    let mut s = Sigs::new(N);
    take_all(&mut s, &[sig(a, N, "d", "r", 1), sig(b, N, "d", "x", 1)]);
    assert_eq!(s.same_set_through(a, b), Some(Frame(N)), "one digest, whatever the roots");
    s.give_up_pairs_of(b, &[a, b], Frame(N / 2), Frame(4 * N));
    assert_eq!(s.same_set_through(b, a), Some(Frame(N)));
    take_all(&mut s, &[sig(a, 2 * N, "d2", "r", 2), sig(b, 2 * N, "e2", "r", 2)]);
    assert_eq!(s.same_set_through(a, b), Some(Frame(N)), "two digests at 2N");
    take_all(&mut s, &[sig(a, 3 * N, "d3", "r", 3), sig(b, 3 * N, "d3", "r", 3)]);
    assert_eq!(s.same_set_through(a, b), Some(Frame(3 * N)));
}

// (No-keeper pairs on a slow member) A frame below the present the give-up happened at, compared only after it (a
// slow member's own signature of a frame it stepped before giving up), is late: it doesn't clear the give-up, even
// above the hole. Only a frame in step past that present does. Before the fix, the frame at 3N cleared it, so the
// outcome depended on whether that frame was compared before or after the give-up.
#[test]
fn a_frame_below_the_give_up_s_present_compared_after_it_leaves_the_give_up() {
    let (a, b) = (k(1), k(2));
    let mut s = Sigs::new(N);
    take_all(&mut s, &[sig(a, N, "d", "r", 1), sig(b, N, "d", "r", 1)]);
    let low = Frame(N / 2);
    let at = Frame(4 * N);
    s.give_up_pairs_of(b, &[a, b], low, at);
    let given_up = PairState::Desynced { since: low, roots: [Hash([0; 32]); 2], last_in_step: Some(Frame(N)) };
    assert_eq!(state(&s, a, b), given_up);
    let _ = s.take_events();
    // 3N: above the hole, below the present it gave up at, and in step: late.
    take_all(&mut s, &[sig(a, 3 * N, "d3", "z", 2), sig(b, 3 * N, "d3", "z", 2)]);
    assert_eq!(state(&s, a, b), given_up, "a frame below the give-up's present cleared it");
    let events = s.take_events();
    assert!(
        events.iter().any(|e| matches!(e, SigEvent::Late { frame, in_step: true, .. } if *frame == Frame(3 * N))),
        "the frame at 3N is late: {events:?}"
    );
    // 4N, the present it gave up at, in step: late too (@neon-reviewer).
    take_all(&mut s, &[sig(a, 4 * N, "d4", "w", 3), sig(b, 4 * N, "d4", "w", 3)]);
    assert_eq!(state(&s, a, b), given_up, "the frame at the give-up's present cleared it");
    // 5N: past it, in step: the give-up clears the normal way.
    take_all(&mut s, &[sig(a, 5 * N, "d5", "y", 4), sig(b, 5 * N, "d5", "y", 4)]);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(5 * N) }, "a frame in step past it clears it");
}

// (@engine-architect's Low on the no-keeper fix) A pair that cleared the give-up the normal way, in step past the
// present it gave up at, stays in step when a kick drops signatures and the pair is rebuilt from the held ones:
// the rebuild puts the give-up back only if no frame past that present was in step.
#[test]
fn a_give_up_cleared_past_its_present_isn_t_put_back_by_a_rebuild() {
    let (a, b) = (k(1), k(2));
    let mut s = Sigs::new(N);
    take_all(&mut s, &[sig(a, N, "d", "r", 1), sig(b, N, "d", "r", 1)]);
    s.give_up_pairs_of(b, &[a, b], Frame(N / 2), Frame(4 * N));
    take_all(&mut s, &[sig(a, 5 * N, "d5", "y", 2), sig(b, 5 * N, "d5", "y", 2)]);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(5 * N) }, "cleared past the give-up's present");
    // a's signature at N goes (a kick held at it, then undone): the pair is rebuilt from what is left.
    s.retain_by(&[a, b], |key, f| !(*key == a && f.0 == N));
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(5 * N) }, "the rebuild put the give-up back");
}

/// What a member signed last at each frame, newest first: a corrected root in the first one's place, under another set of
/// entries too, and nobody else's.
#[test]
fn the_newest_signature_of_each_frame_is_given() {
    let (me, other) = (k(1), k(2));
    let mut s = Sigs::new(N);
    let point = |i: u64, digest, root| SigPoint { frame: Frame(i * N), digest: h(digest), root: h(root) };
    for i in 1..=4 {
        s.own(me, point(i, "d", "first"));
        take_all(&mut s, &[sig(other, i * N, "d", "theirs", u64::MAX)]);
    }
    s.own(me, point(2, "d", "corrected"));
    for digest in ["a", "z"] {
        s.own(me, point(1, digest, digest));
    }
    let below_4 = s.newest_of(me, Frame(4 * N), 9);
    assert_eq!(below_4, [point(3, "d", "first"), point(2, "d", "corrected"), point(1, "z", "z")]);
    assert_eq!(s.newest_of(me, Frame(4 * N + 1), 2), [point(4, "d", "first"), point(3, "d", "first")]);
}
