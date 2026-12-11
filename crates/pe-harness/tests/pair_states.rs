//! (M2 F6 H) The vote's root split, without the vote: a corrupted root at a signature frame shows as a `Desynced`
//! pair on both members, with both roots, after frames where the pair was in step. It replaces tests/n2_root_split.rs
//! (pe-agree's `RootSplit`, which goes with the vote in H2), over the vote-free lockstep mock (@engine-architect,
//! "a corrupted root, then Desynced on both sides, InStep before").

use pe_harness::clock::SessionClock;
use pe_harness::lockstep::{LockstepAgreement, SIG_EVERY};
use pe_seams::test_util::TestKeys;
use pe_seams::{Agreement, Frame, Hash, HostTime, PairState, PairView, SigEvent, SigPoint, SimRate};

fn clock() -> SessionClock {
    SessionClock { rate: SimRate::new(60).unwrap_or_default(), start: HostTime(0) }
}

/// Delivers everything each side has to send to the other.
fn exchange(a: &mut LockstepAgreement, b: &mut LockstepAgreement, keys: &TestKeys) {
    let c = clock();
    let (ka, kb) = (keys.key(0), keys.key(1));
    for o in a.tick(HostTime(0), &c) {
        if o.to == kb {
            b.receive(ka, o.lane, &o.bytes, HostTime(0)).expect("a's message");
        }
    }
    for o in b.tick(HostTime(0), &c) {
        if o.to == ka {
            a.receive(kb, o.lane, &o.bytes, HostTime(0)).expect("b's message");
        }
    }
}

fn state(x: &LockstepAgreement) -> PairState {
    let pairs = x.pair_states();
    assert_eq!(pairs.len(), 1, "{pairs:?}");
    pairs[0].state
}

fn changes(x: &mut LockstepAgreement) -> Vec<PairView> {
    x.sig_events().into_iter().filter_map(|e| if let SigEvent::Pair(v) = e { Some(v) } else { None }).collect()
}

#[test]
fn a_corrupted_root_shows_as_desynced_on_both_members_after_in_step() {
    let keys = TestKeys::new(5, 2);
    let mut a = LockstepAgreement::new(&keys, 0, 100_000_000);
    let mut b = LockstepAgreement::new(&keys, 1, 100_000_000);
    let lower_is_a = keys.key(0) < keys.key(1);
    let (d1, d2) = (Hash([1; 32]), Hash([2; 32]));
    let (good, bad, next) = (Hash([10; 32]), Hash([11; 32]), Hash([12; 32]));
    let f1 = Frame(SIG_EVERY);
    let f2 = Frame(2 * SIG_EVERY);

    // In step at the first signature frame.
    a.sign_frame(SigPoint { frame: f1, digest: d1, root: good });
    b.sign_frame(SigPoint { frame: f1, digest: d1, root: good });
    exchange(&mut a, &mut b, &keys);
    for (who, x) in [("a", &mut a), ("b", &mut b)] {
        assert_eq!(state(x), PairState::InStep { at: f1 }, "{who}");
        assert!(changes(x).iter().any(|v| v.state == PairState::InStep { at: f1 }), "{who} reported it");
    }

    // b's root is corrupted at the next: one digest, two roots.
    a.sign_frame(SigPoint { frame: f2, digest: d2, root: next });
    b.sign_frame(SigPoint { frame: f2, digest: d2, root: bad });
    exchange(&mut a, &mut b, &keys);
    let roots = if lower_is_a { [next, bad] } else { [bad, next] };
    let want = PairState::Desynced { since: f2, roots, last_in_step: Some(f1) };
    for (who, x) in [("a", &mut a), ("b", &mut b)] {
        assert_eq!(state(x), want, "{who}");
        assert_eq!(changes(x).last().map(|v| v.state), Some(want), "{who} reported the change");
    }

    // A different digest is never a desync: one of them lacks entries (catching up), not a fault.
    let mut c = LockstepAgreement::new(&keys, 0, 100_000_000);
    let mut e = LockstepAgreement::new(&keys, 1, 100_000_000);
    c.sign_frame(SigPoint { frame: f1, digest: d1, root: good });
    e.sign_frame(SigPoint { frame: f1, digest: d2, root: bad });
    exchange(&mut c, &mut e, &keys);
    for x in [&c, &e] {
        assert!(!matches!(state(x), PairState::Desynced { .. }), "{:?}", state(x));
    }

    // A signature off the interval is ignored, on both sides.
    let mut g = LockstepAgreement::new(&keys, 0, 100_000_000);
    g.sign_frame(SigPoint { frame: Frame(SIG_EVERY + 1), digest: d1, root: good });
    assert!(g.pair_states().iter().all(|p| p.state == PairState::Unknown), "{:?}", g.pair_states());
}
