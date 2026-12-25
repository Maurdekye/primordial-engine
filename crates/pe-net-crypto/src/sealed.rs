//! What one member sends another through a third one, as the two have no direct link (transport.md 3.8). It is sealed between those two, so whoever passes it on can keep it back, and can't read it, change
//! it, make one up, give it to somebody else, or have it count twice.
//!
//! **The key:** each of the two makes an X25519 share for the other and signs it with their member key, together with the session's line, both members and the other one's share as far as they know it. So nobody
//! can put themselves in between. Each direction has a key of its own.
//!
//! **A message** is a number that only goes up, and the bytes under AES-256-GCM with it, with the lane beside it. Each lane has a row of numbers of its own, and a number counts once in it, however late it is: a large
//! message can wait for long while thousands of small ones overtake it.

use std::collections::BTreeSet;

use aes_gcm::aead::AeadInOut;
use aes_gcm::{Aes256Gcm, KeyInit};
use pe_seams::{MemberKey, Signature, Signer, Verifier};
use sha2::Sha256;
use zeroize::Zeroizing;

const OFFER: &[u8] = b"pe.thru.offer v1\0";
const KEY: &[u8] = b"pe.thru.key v1\0";
const MARK: &[u8] = b"pe.thru.mark v1\0";
/// The length of an [`Offer`] in bytes.
pub const OFFER_LEN: usize = 32 + 8 + 1 + 32 + 64;
/// What sealing adds to a message.
pub const ADDS: usize = 8 + 16;
/// How many numbers of a lane that were left out are remembered: of more than that the lowest ones no longer count.
const LEFT_OUT: usize = 4096;
const LANES: usize = 5;

/// This member's part of a key with one other.
pub struct Half {
    secret: x25519_dalek::StaticSecret, // zeroized on drop (the crate's `zeroize` feature)
    public: [u8; 32],
    began: u64,
}

/// What the other one says of theirs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offer {
    pub share: [u8; 32],
    /// When they made it, by their own clock: a later one takes an earlier one's place.
    pub began: u64,
    /// The share that they have of this member's.
    pub yours: Option<[u8; 32]>,
}

fn said(line: &[u8; 32], from: &MemberKey, to: &MemberKey, body: &[u8]) -> Vec<u8> {
    [OFFER, line, &from.0, &to.0, body].concat()
}

impl Half {
    /// `None` without randomness from the operating system.
    pub fn new(began: u64) -> Option<Half> {
        let mut seed = Zeroizing::new([0u8; 32]);
        crate::random::fill(crate::random::os().as_secure_random(), seed.as_mut()).ok()?;
        let secret = x25519_dalek::StaticSecret::from(*seed);
        let public = x25519_dalek::PublicKey::from(&secret).to_bytes();
        Some(Half { secret, public, began })
    }

    pub fn share(&self) -> [u8; 32] {
        self.public
    }

    /// Signed for `to` in the session of `line`. `theirs`: the share that is known of theirs.
    pub fn offer(&self, by: &dyn Signer, line: &[u8; 32], to: &MemberKey, theirs: Option<[u8; 32]>) -> Vec<u8> {
        let mut b = Vec::with_capacity(OFFER_LEN);
        b.extend_from_slice(&self.public);
        b.extend_from_slice(&self.began.to_le_bytes());
        b.push(u8::from(theirs.is_some()));
        b.extend_from_slice(&theirs.unwrap_or_default());
        let sig = by.sign(&said(line, &by.key(), to, &b));
        b.extend_from_slice(&sig.0);
        b
    }

    /// The keys with `other`, whose share is `theirs`. `None` for one that gives no secret.
    pub fn with(&self, line: &[u8; 32], me: &MemberKey, other: &MemberKey, theirs: &[u8; 32]) -> Option<Sealed> {
        let shared = self.secret.diffie_hellman(&x25519_dalek::PublicKey::from(*theirs));
        if !shared.was_contributory() {
            return None;
        }
        let keys = hkdf::Hkdf::<Sha256>::new(None, shared.as_bytes());
        let key = |from: (&MemberKey, &[u8; 32]), to: (&MemberKey, &[u8; 32])| {
            let mut k = Zeroizing::new([0u8; 32]);
            keys.expand(&[KEY, line, &from.0.0, &to.0.0, from.1, to.1].concat(), k.as_mut()).ok()?;
            Aes256Gcm::new_from_slice(k.as_ref()).ok()
        };
        let (mine, their) = ((me, &self.public), (other, theirs));
        let mut mark = [0u8; 4];
        keys.expand(&[MARK, line, &me.0, &other.0, &self.public, theirs].concat(), &mut mark).ok()?;
        Some(Sealed {
            out: key(mine, their)?,
            come: key(their, mine)?,
            mark,
            last: [0; LANES],
            high: [0; LANES],
            lacks: Default::default(),
        })
    }
}

impl Offer {
    /// What `from` signed for `to`; `None` for anything else.
    pub fn read(by: &dyn Verifier, line: &[u8; 32], from: &MemberKey, to: &MemberKey, bytes: &[u8]) -> Option<Offer> {
        let bytes: &[u8; OFFER_LEN] = bytes.try_into().ok()?;
        let (body, sig) = bytes.split_at(OFFER_LEN - 64);
        let (share, rest) = body.split_first_chunk::<32>()?;
        let (began, rest) = rest.split_first_chunk::<8>()?;
        let (has, yours) = rest.split_first()?;
        let yours = match has {
            0 => None,
            1 => Some(yours.try_into().ok()?),
            _ => return None,
        };
        let sig = Signature(sig.try_into().ok()?);
        by.verify(from, &said(line, from, to, body), &sig).then(|| Offer {
            share: *share,
            began: u64::from_le_bytes(*began),
            yours,
        })
    }
}

/// The two directions between two members.
pub struct Sealed {
    out: Aes256Gcm,
    come: Aes256Gcm,
    mark: [u8; 4],
    /// By lane: the last number given out, and the highest that came.
    last: [u64; LANES],
    high: [u64; LANES],
    /// The numbers below the highest that haven't come, at most [`LEFT_OUT`] of each lane.
    lacks: [BTreeSet<u64>; LANES],
}

/// Each lane counts by itself, so the lane is in it too: no two messages under one key have the same.
fn nonce(lane: u8, n: u64) -> [u8; 12] {
    let mut out = [0u8; 12];
    out[0] = lane;
    out[4..].copy_from_slice(&n.to_le_bytes());
    out
}

impl Sealed {
    /// What is sealed with these keys by this member goes under this mark, which anybody may see: it tells one pair of keys from the next.
    pub fn mark(&self) -> [u8; 4] {
        self.mark
    }

    /// The number of the last message sealed in `lane`; 0 before the first.
    pub fn last(&self, lane: u8) -> u64 {
        self.last.get(usize::from(lane)).copied().unwrap_or(0)
    }

    /// The lowest number of the other one's in `lane` that hasn't come.
    pub fn lacks(&self, lane: u8) -> u64 {
        let i = usize::from(lane);
        let next = self.high.get(i).map_or(1, |n| n.saturating_add(1));
        self.lacks.get(i).and_then(|l| l.first().copied()).unwrap_or(next)
    }

    /// `bytes` for the other one, in `lane`.
    pub fn seal(&mut self, lane: u8, bytes: &[u8]) -> Option<Vec<u8>> {
        let last = self.last.get_mut(usize::from(lane))?;
        *last = last.checked_add(1)?;
        let mut b = Vec::with_capacity(ADDS + bytes.len());
        b.extend_from_slice(&last.to_le_bytes());
        b.extend_from_slice(bytes);
        let tag = self.out.encrypt_inout_detached(&nonce(lane, *last).into(), &[lane], (&mut b[8..]).into()).ok()?;
        b.extend_from_slice(&tag);
        Some(b)
    }

    /// What the other one sealed, once.
    pub fn open(&mut self, lane: u8, sealed: &[u8]) -> Option<Vec<u8>> {
        let (n, rest) = sealed.split_first_chunk::<8>()?;
        let n = u64::from_le_bytes(*n);
        let (high, lacks) = (self.high.get_mut(usize::from(lane))?, self.lacks.get_mut(usize::from(lane))?);
        if n <= *high && !lacks.contains(&n) {
            return None;
        }
        let (body, tag) = rest.split_at_checked(rest.len().checked_sub(16)?)?;
        let tag: &aes_gcm::Tag = tag.try_into().ok()?;
        let mut body = body.to_vec();
        self.come.decrypt_inout_detached(&nonce(lane, n).into(), &[lane], body.as_mut_slice().into(), tag).ok()?;
        if n > *high {
            lacks.extend((*high + 1).max(n.saturating_sub(LEFT_OUT as u64))..n);
            *high = n;
            while lacks.len() > LEFT_OUT {
                lacks.pop_first();
            }
        } else {
            lacks.remove(&n);
        }
        Some(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{Identity, StrictVerifier};

    const LINE: [u8; 32] = [3; 32];

    fn two() -> ([Identity; 2], [MemberKey; 2], [Half; 2]) {
        let who = [Identity::from_seed(&[1; 32]), Identity::from_seed(&[2; 32])];
        let keys = [Signer::key(&who[0]), Signer::key(&who[1])];
        (who, keys, [Half::new(5).unwrap(), Half::new(6).unwrap()])
    }

    #[test]
    fn what_is_sealed_is_read_by_the_other_one_alone_and_once() {
        let (_, [a, b], [ha, hb]) = two();
        let mut at_a = ha.with(&LINE, &a, &b, &hb.share()).unwrap();
        let mut at_b = hb.with(&LINE, &b, &a, &ha.share()).unwrap();
        let all: Vec<Vec<u8>> = (0..10u8).map(|n| at_a.seal(2, &[n; 40]).unwrap()).collect();
        assert_eq!(all[0].len(), 40 + ADDS);
        // In any order, each once.
        for n in [3usize, 0, 9, 1] {
            assert_eq!(at_b.open(2, &all[n]), Some(vec![n as u8; 40]));
            assert_eq!(at_b.open(2, &all[n]), None, "a second time");
        }
        assert_eq!(at_b.open(1, &all[2]), None, "in another lane");
        let mut other = all[2].clone();
        other[20] ^= 1;
        assert_eq!(at_b.open(2, &other), None, "changed");
        assert_eq!(at_a.open(2, &all[4]), None, "given back to its sender");
        assert_eq!(at_b.open(2, &all[2]), Some(vec![2; 40]), "what failed before didn't use the number up");
        assert_eq!((at_a.last(2), at_b.lacks(2), at_b.lacks(0)), (10, 5, 1), "the fifth is the first that is missing");
        assert_ne!(at_a.mark(), at_b.mark());
    }

    /// A large message waits while 5,000 small ones overtake it, in its own lane and in others: it counts all the same, and once.
    #[test]
    fn a_large_message_counts_however_many_overtake_it() {
        let (_, [a, b], [ha, hb]) = two();
        let mut at_a = ha.with(&LINE, &a, &b, &hb.share()).unwrap();
        let mut at_b = hb.with(&LINE, &b, &a, &ha.share()).unwrap();
        let large = [1u8, 4].map(|lane| (lane, at_a.seal(lane, &[7; 100_000]).unwrap()));
        for n in 0..10_000u32 {
            let lane = [1, 2][n as usize % 2];
            let m = at_a.seal(lane, &n.to_le_bytes()).unwrap();
            assert_eq!(at_b.open(lane, &m), Some(n.to_le_bytes().to_vec()));
        }
        for (lane, m) in large {
            assert_eq!(at_b.open(lane, &m), Some(vec![7; 100_000]), "lane {lane}");
            assert_eq!(at_b.open(lane, &m), None, "a second time");
        }
        // What is left out for good is forgotten at some time, so that it doesn't grow.
        let old = at_a.seal(3, &[1]).unwrap();
        for _ in 0..3 * LEFT_OUT {
            at_a.seal(3, &[2]).unwrap();
        }
        let m = at_a.seal(3, &[3]).unwrap();
        assert_eq!(at_b.open(3, &m), Some(vec![3]));
        assert_eq!((at_b.open(3, &old), at_b.lacks[3].len()), (None, LEFT_OUT));
    }

    /// Whoever passes it on has their own share signed by nobody, and what was signed for one member or one session is worth nothing for another.
    #[test]
    fn an_offer_counts_for_whom_and_where_it_was_signed() {
        let (who, [a, b], [ha, hb]) = two();
        let offer = ha.offer(&who[0], &LINE, &b, Some(hb.share()));
        assert_eq!(offer.len(), OFFER_LEN);
        let is = Offer { share: ha.share(), began: 5, yours: Some(hb.share()) };
        assert_eq!(Offer::read(&StrictVerifier, &LINE, &a, &b, &offer), Some(is));
        assert_eq!(Offer::read(&StrictVerifier, &[4; 32], &a, &b, &offer), None);
        assert_eq!(Offer::read(&StrictVerifier, &LINE, &a, &a, &offer), None);
        assert_eq!(Offer::read(&StrictVerifier, &LINE, &b, &a, &offer), None);
        let mut other = offer.clone();
        other[..32].copy_from_slice(&hb.share());
        assert_eq!(Offer::read(&StrictVerifier, &LINE, &a, &b, &other), None);
        assert_eq!(Offer::read(&StrictVerifier, &LINE, &a, &b, &offer[1..]), None);
        assert!(ha.with(&LINE, &a, &b, &[0; 32]).is_none(), "a share that gives no secret");
    }
}
