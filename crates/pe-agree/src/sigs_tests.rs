//! [`crate::sigs`]'s store and pair states (M2 F1): R4, R5, R6 and @fable-reviewer's A2 and A3.

use pe_seams::{CATCHING_UP_PERIODS, Frame, Hash, MemberKey, PairState, PairView, SigEvent, SigPoint, Signature};

use crate::sigs::{AHEAD_SIGS, FrameSig, MAX_DIGESTS, SIG_BURST, SIG_REFILL_NS, Sigs, Taken, WINDOW_SIGS};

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
/// Signatures taken one budget tick apart, so the budget never decides, each at its own frame as the present.
fn take_all(s: &mut Sigs, sigs: &[FrameSig]) -> Vec<Taken> {
    sigs.iter()
        .enumerate()
        .map(|(i, f)| s.take(f, Frame(f.frame.0.max(N)), (i as i64 + 1) * SIG_REFILL_NS * 1000))
        .collect()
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
    // that replaces the lowest past the digest cap; the rest are over budget.
    let t0 = 1 << 40;
    let taken: Vec<Taken> =
        (0..200u64).map(|i| s.take(&sig(f, N, &format!("d{i}"), "r", i + 1), Frame(N), t0)).collect();
    assert_eq!(taken.iter().filter(|t| **t == Taken::Kept).count(), SIG_BURST as usize, "the burst budget");
    assert_eq!(taken.iter().filter(|t| **t == Taken::OverBudget).count(), 200 - SIG_BURST as usize);
    assert_eq!(s.digests_held(f, Frame(N)), MAX_DIGESTS, "the digest cap");
    // Spread out, under the budget: still at most MAX_DIGESTS per frame, the newest revisions kept.
    let mut t = t0;
    for i in 0..200u64 {
        t += SIG_REFILL_NS;
        s.take(&sig(f, N, &format!("e{i}"), "r", 1000 + i), Frame(N), t);
    }
    assert_eq!(s.digests_held(f, Frame(N)), MAX_DIGESTS);
    // Off the grid and far ahead: not kept.
    t += SIG_REFILL_NS;
    assert_eq!(s.take(&sig(f, N + 1, "d", "r", 1), Frame(N), t), Taken::OutOfWindow);
    let far = N * (AHEAD_SIGS + 2);
    assert_eq!(s.take(&sig(f, far, "d", "r", 1), Frame(N), t), Taken::OutOfWindow);
    assert_eq!(state(&s, a, b), PairState::InStep { at: Frame(N) });
    // The window behind: pruned.
    s.prune(Frame(N * (WINDOW_SIGS + 3)));
    assert_eq!(s.slots(), 0);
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
