//! Frame signatures through the node (M2 F1, S3 v1.26): members sign through `Agreement::sign_frame`, the signatures
//! travel as `Wire::FrameSig`, and every member holds every pair's state, a third party's too (R6). Only a member's
//! own, correctly signed signature counts (R8).

use super::*;
use crate::codec::{Wire, encode, frame_sig_signing_bytes};
use crate::sigs::FrameSig;
use pe_seams::{FaultKind, PairState, SigEvent, SigPoint, Signer};

const N: u64 = 120;

fn point(root: &str) -> SigPoint {
    SigPoint { frame: Frame(N), digest: Hash::of("d", b"set"), root: Hash::of("r", root.as_bytes()) }
}

fn pair(s: &Sim, at: usize, x: usize, y: usize) -> PairState {
    let (a, b) = (s.keys.key(x).min(s.keys.key(y)), s.keys.key(x).max(s.keys.key(y)));
    Agreement::pair_states(&s.nodes[at])
        .into_iter()
        .find(|p| p.a == a && p.b == b)
        .map_or(PairState::Unknown, |p| p.state)
}

// R6 through the node: three members sign frame N; member 2's root differs. Every member sees 0-1 in step and both of
// 2's pairs desynced, its own pairs and the third party's alike.
#[test]
fn every_member_sees_every_pair() {
    let mut s = Sim::new(3, 11);
    s.run(1_000);
    for i in 0..3 {
        Agreement::sign_frame(&mut s.nodes[i], point(if i == 2 { "other" } else { "same" }));
    }
    s.run(1_200);
    for at in 0..3 {
        assert_eq!(pair(&s, at, 0, 1), PairState::InStep { at: Frame(N) }, "member {at}: 0-1");
        for x in [0, 1] {
            assert!(matches!(pair(&s, at, x, 2), PairState::Desynced { since: Frame(N), .. }), "member {at}: {x}-2");
        }
        let events = Agreement::sig_events(&mut s.nodes[at]);
        assert!(events.iter().any(|e| matches!(e, SigEvent::Pair(_))), "member {at} reported no pair change");
    }
    // Signing the same point again sends nothing new and changes nothing.
    Agreement::sign_frame(&mut s.nodes[0], point("same"));
    s.run(1_400);
    assert_eq!(pair(&s, 1, 0, 1), PairState::InStep { at: Frame(N) });
}

fn frame_sig(s: &Sim, signer: usize, root: &str) -> FrameSig {
    let p = point(root);
    let mut f = FrameSig {
        signer: s.keys.key(signer),
        frame: p.frame,
        digest: p.digest,
        root: p.root,
        revision: 1,
        sig: pe_seams::Signature([0; 64]),
    };
    let line = Agreement::line(&s.nodes[0]);
    f.sig = s.keys.signer(signer).sign(&frame_sig_signing_bytes(line, &f));
    f
}

// R8: a frame signature counts only from its own signer, a member, correctly signed.
#[test]
fn only_a_members_own_signed_signature_counts() {
    let mut s = Sim::new(3, 12);
    s.run(1_000);
    let at = HostTime(s.now);
    let k1 = s.keys.key(1);
    // Forged: member 1 sends member 2's signature with a broken signature.
    let mut forged = frame_sig(&s, 1, "x");
    forged.sig.0[0] ^= 1;
    let r = s.nodes[0].receive(k1, Lane::Protocol, &encode(&Wire::FrameSig(forged)), at);
    assert!(matches!(r, Err(ref f) if f.kind == FaultKind::BadSignature), "{r:?}");
    // Not from its signer: member 1 passes on member 2's, correctly signed.
    let bytes = encode(&Wire::FrameSig(frame_sig(&s, 2, "x")));
    let r = s.nodes[0].receive(k1, Lane::Protocol, &bytes, at);
    assert!(matches!(r, Err(ref f) if f.kind == FaultKind::Protocol), "{r:?}");
    // A stranger's, correctly signed by itself: dropped before it is read, as anything from a key no held Admit names
    // is (M2 F6, the keep rule: quietly, no fault; pe-net refuses its links).
    let outsider = TestKeys::new(99, 1);
    let mut stray = frame_sig(&s, 1, "x");
    stray.signer = outsider.key(0);
    stray.sig = outsider.signer(0).sign(&frame_sig_signing_bytes(Agreement::line(&s.nodes[0]), &stray));
    let r = s.nodes[0].receive(outsider.key(0), Lane::Protocol, &encode(&Wire::FrameSig(stray)), at);
    assert!(r.is_ok(), "{r:?}");
    assert!(Agreement::pair_states(&s.nodes[0]).is_empty(), "a refused or stray signature was compared");
    // The member's own, correctly signed: kept, and compared once member 0 signs too.
    let bytes = encode(&Wire::FrameSig(frame_sig(&s, 1, "x")));
    let r = s.nodes[0].receive(k1, Lane::Protocol, &bytes, at);
    assert!(r.is_ok(), "{r:?}");
    Agreement::sign_frame(&mut s.nodes[0], point("x"));
    assert_eq!(pair(&s, 0, 0, 1), PairState::InStep { at: Frame(N) });
}

// M1 (@fable-reviewer): the sender's budget is charged before the signature is checked, so past the budget a
// signature costs no check: a bad one is a fault while the budget lasts and ignored after.
#[test]
fn past_the_budget_no_signature_is_checked() {
    let mut s = Sim::new(3, 13);
    s.run(1_000);
    let at = HostTime(s.now);
    let k1 = s.keys.key(1);
    let mut bad = frame_sig(&s, 1, "x");
    bad.sig.0[0] ^= 1;
    let bytes = encode(&Wire::FrameSig(bad));
    let n = crate::sigs::SIG_BURST as usize;
    let faults = (0..n + 8).filter(|_| s.nodes[0].receive(k1, Lane::Protocol, &bytes, at).is_err()).count();
    assert_eq!(faults, n, "only the budget's worth was checked");
}

// 4d (@fable-reviewer and @engine-architect): the interval is sig_every rounded to the cut grid at the rate in force,
// taken again when the rate changes. From 60 Hz (120) to 90 Hz (117) in mid-run: signing goes on at multiples of 117,
// pairs come back in step, an old-grid frame is no longer taken, and nothing is a fault or misbehaviour.
#[test]
fn a_rate_change_moves_signing_to_the_new_interval() {
    let mut s = Sim::new(3, 14);
    s.run(1_000);
    for i in 0..3 {
        Agreement::sign_frame(&mut s.nodes[i], point("same"));
    }
    s.run(1_200);
    assert_eq!(pair(&s, 0, 1, 2), PairState::InStep { at: Frame(N) });
    s.clock = Clock(90);
    s.run(1_400);
    let at = |frame: u64| SigPoint { frame: Frame(frame), digest: Hash::of("d", b"set"), root: Hash::of("r", b"r") };
    for i in 0..3 {
        Agreement::sign_frame(&mut s.nodes[i], at(2 * 117));
        // 240 is on the old grid, not on the new one: not signed.
        Agreement::sign_frame(&mut s.nodes[i], at(240));
    }
    s.run(1_800);
    for node in 0..3 {
        assert_eq!(pair(&s, node, 0, 1), PairState::InStep { at: Frame(2 * 117) }, "member {node}");
        let events = Agreement::sig_events(&mut s.nodes[node]);
        assert!(!events.iter().any(|e| matches!(e, SigEvent::Misbehaviour { .. })), "member {node}: {events:?}");
    }
}

/// M2 F5 C and D (agreed with @diverge-eng): a donor's frame signature, signed on demand at an off-grid frame,
/// travels as opaque bytes beside its state image and chain heads, and the joiner takes it only if the donor signed
/// exactly that frame and root for this line, over the digest of those heads. Anything else is refused, saying which
/// check failed.
#[test]
fn an_offered_frame_signature_is_taken_only_for_its_donors_image() {
    use crate::sigs::{MAX_OFFERED_BYTES, OfferRefused, encode_offered, offered};
    use pe_seams::{ChainHead, ChainId, EntryRef};
    let (keys, mut node, _) = lone_node(2512);
    let line = Agreement::line(&node);
    let donor = keys.key(0);
    let head = |c: u8, seq: u64| ChainHead {
        chain: ChainId(Hash([c; 32])),
        author: donor,
        seq,
        entry: EntryRef(Hash([c + 50; 32])),
    };
    let heads = vec![head(1, 4), head(2, 9)];
    let digest = pe_seams::frames::set_digest(heads.iter().map(|c| (c.chain, c.seq, c.entry)));
    let p = SigPoint { frame: Frame(1_234), digest, root: Hash([4; 32]) };
    let f = node.sign_on_demand(p);
    let bytes = encode_offered(&f);
    assert!(bytes.len() <= MAX_OFFERED_BYTES, "{} bytes", bytes.len());
    assert_eq!(offered(line, &bytes, donor, p.frame, p.root, &heads, &keys), Ok(f.clone()));
    // The heads in another order are the same set.
    let swapped = vec![heads[1], heads[0]];
    assert_eq!(offered(line, &bytes, donor, p.frame, p.root, &swapped, &keys), Ok(f.clone()));
    // The same point signed again offers the same bytes.
    assert_eq!(encode_offered(&node.sign_on_demand(p)), bytes);
    let refused = |b: &[u8], who: MemberKey, frame: u64, root: Hash, hs: &[ChainHead], line: LineId| {
        offered(line, b, who, Frame(frame), root, hs, &keys).unwrap_err()
    };
    assert_eq!(refused(&bytes, keys.key(1), 1_234, p.root, &heads, line), OfferRefused::NotTheDonors);
    assert_eq!(refused(&bytes, donor, 1_235, p.root, &heads, line), OfferRefused::NotThisImage);
    assert_eq!(refused(&bytes, donor, 1_234, Hash([5; 32]), &heads, line), OfferRefused::NotThisImage);
    // Other heads: one moved on, one missing, one named twice.
    for hs in [vec![head(1, 5), head(2, 9)], vec![head(1, 4)], vec![head(1, 4), head(1, 4), head(2, 9)]] {
        assert_eq!(refused(&bytes, donor, 1_234, p.root, &hs, line), OfferRefused::NotTheseHeads, "{hs:?}");
    }
    assert_eq!(refused(&bytes, donor, 1_234, p.root, &heads, LineId(Hash([6; 32]))), OfferRefused::BadSignature);
    let mut flipped = bytes.clone();
    *flipped.last_mut().unwrap() ^= 1;
    assert_eq!(refused(&flipped, donor, 1_234, p.root, &heads, line), OfferRefused::BadSignature);
    // Another signer's signature on the same fields, offered as the donor's: not the donor's.
    let mut other = f.clone();
    other.signer = keys.key(1);
    other.sig = keys.signer(1).sign(&frame_sig_signing_bytes(line, &other));
    assert_eq!(refused(&encode_offered(&other), donor, 1_234, p.root, &heads, line), OfferRefused::NotTheDonors);
    // Not a frame signature, cut short, or too long.
    let ann = encode(&Wire::Heads(crate::codec::Heads {
        author: donor,
        next: Frame(1),
        back: Frame(0),
        chains: vec![],
        sig: f.sig,
    }));
    assert_eq!(refused(&ann, donor, 1_234, p.root, &heads, line), OfferRefused::Malformed);
    assert_eq!(refused(&bytes[..bytes.len() - 1], donor, 1_234, p.root, &heads, line), OfferRefused::Malformed);
    assert_eq!(refused(&[0; MAX_OFFERED_BYTES + 1], donor, 1_234, p.root, &heads, line), OfferRefused::Malformed);
}
