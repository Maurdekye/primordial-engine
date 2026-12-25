//! Seam S1, entries: the signed envelope everything else carries (plan 3.2; world-model.md 2, 9.1).
//!
//! - **The envelope** ([`Entry`]): the line it was made on (bound into the signature, so an entry cannot be replayed
//!   into an unrelated world), the author's key, the chain id and sequence number, the previous entry's id, the
//!   domain, the frame stamp, the class and the payload. A chain's first entry also carries the nonce its chain id
//!   derives from.
//! - **The payload is opaque here.** pe-world owns the `Input` and `Edit` codecs and the storage side of
//!   `Governance`; pe-agree owns `Protocol` and never decodes the others.
//! - **Signing** is an Ed25519 signature by the author's key over [`Entry::signing_bytes`], behind the [`Signer`]
//!   and [`Verifier`] traits. pe-net-crypto implements them (WS-net); [`crate::test_util`] has a stand-in for tests.
//! - **The entry id** ([`Entry::id`]) is the hash of the signing bytes, so it is fixed before the entry is signed and
//!   does not depend on the signature's bytes.
//!
//! **Provisional in v0:** the byte layout of [`Entry::signing_bytes`] and [`SignedEntry::encode`] (version 1), and
//! the payload limit. WS-agree (@world-chunks) may change them in v1 through WS-seams; until then they are what every
//! crate uses. Branch and merge entries (M2), which sit outside every chain, come with v1.

use bytes::Bytes;

use crate::ids::{ChainId, EntryRef, Frame, Hash, Hasher, LineId, MemberKey};

/// The largest payload an entry may carry: a transaction's 1 MiB of payload (world-model.md 7.1), plus room for its
/// header. Blobs travel apart, by hash, on the Bulk lane.
pub const MAX_PAYLOAD: usize = (1 << 20) + 4096;

/// The format version of [`Entry::signing_bytes`] and [`SignedEntry::encode`].
pub const ENTRY_FORMAT: u8 = 1;
/// The format of an entry that names places ([`Entry::places`]).
pub const PLACES_FORMAT: u8 = 2;
/// The most places an entry names. Whoever acts in more says none, and everybody gets it.
pub const MAX_PLACES: usize = 64;

/// The context of the entry id's hash.
const ID_CONTEXT: &str = "pe.entry.v1";
/// Prefixed to the signing bytes before they are signed, so an entry signature can never be read as a signature
/// over anything else the member key signs (cuts, votes, the TLS handshake).
pub const SIGNING_PREFIX: &[u8] = b"pe.sig.entry.v1\0";

/// A simulation domain (plan 3.2). M1 uses one value per world; M4's regions give each contact group its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DomainId(pub u64);

/// What an entry is (plan 3.2). pe-agree orders all four and decodes only `Protocol`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Class {
    /// A player's input: hand rows, grabs and releases, pushes (world-model.md 8).
    Input = 0,
    /// A transaction of edits (world-model.md 7), including a script commit.
    Edit = 1,
    /// Roles, admission and removal, settings (world-model.md 5.4).
    Governance = 2,
    /// Agreement's own entries: joins, leaves, and what pe-agree records in the log.
    Protocol = 3,
}

impl Class {
    pub fn from_u8(v: u8) -> Option<Class> {
        Some(match v {
            0 => Class::Input,
            1 => Class::Edit,
            2 => Class::Governance,
            3 => Class::Protocol,
            _ => return None,
        })
    }
}

/// An Ed25519 signature.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Signature(pub [u8; 64]);

impl core::fmt::Debug for Signature {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Signature(")?;
        for b in &self.0[..6] {
            write!(f, "{b:02x}")?;
        }
        write!(f, "…)")
    }
}

/// (Regions, D2; agreement.md 4.0) A place an action acts in, and its author's previous action there. So whoever gets only what
/// concerns that place sees whether one is missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Before {
    /// The cell's number around the author ([`crate::presence::Centres::number`]), by their last presence before this entry in
    /// their chain.
    pub place: u32,
    /// The chain's last entry before this one that names the cell; 0 if there is none.
    pub last: u64,
}

/// The envelope, before signing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The line the entry was made on. It binds the entry to that line's history.
    pub line: LineId,
    pub author: MemberKey,
    pub chain: ChainId,
    /// The position in the author's chain, from 1.
    pub seq: u64,
    /// The id of the chain's previous entry; `None` exactly at seq 1.
    pub prev: Option<EntryRef>,
    /// At seq 1 only: the nonce the chain id derives from, `chain = ChainId::new(line, author, nonce)`.
    pub nonce: Option<[u8; 32]>,
    pub domain: DomainId,
    /// The frame the author stamped it for. pe-log orders by stamp, then by the seeded rank (D37).
    pub stamp: Frame,
    pub class: Class,
    pub payload: Bytes,
    /// (Regions, D2) Where it acts, by place, each once; none if everybody gets it. Only in a world with ranges.
    pub places: Vec<Before>,
}

/// Why bytes are not a well-formed entry. Decoding never panics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryError {
    /// Shorter than its fields say.
    Truncated,
    /// Bytes after the end.
    Trailing,
    /// A format version this build does not read.
    Version(u8),
    UnknownClass(u8),
    /// A flag byte other than 0 or 1.
    BadFlag,
    PayloadTooLarge(usize),
    /// seq 0, a previous id at seq 1 or none after it, or a nonce anywhere but seq 1.
    ChainShape,
    /// At seq 1, the chain id is not derived from (line, author, nonce).
    ChainId,
    /// Places out of order, twice, too many or none in the format that has them, or a previous entry that isn't one.
    Places,
}

impl Entry {
    /// The canonical bytes the author signs and the id hashes (format 1, little-endian):
    /// `ENTRY_FORMAT u8 ‖ line 32 ‖ author 32 ‖ chain 32 ‖ seq u64 ‖ prev flag u8 [‖ prev 32] ‖ nonce flag u8
    /// [‖ nonce 32] ‖ domain u64 ‖ stamp u64 ‖ class u8 ‖ payload length u32 ‖ payload`.
    ///
    /// One that names places has [`PLACES_FORMAT`] instead, and after the payload `how many u8`, then for each, as LEB128: how
    /// far its number lies above the one before, and how many entries back the previous one is, 0 for none.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(200 + self.payload.len());
        out.push(if self.places.is_empty() { ENTRY_FORMAT } else { PLACES_FORMAT });
        out.extend_from_slice(&self.line.0.0);
        out.extend_from_slice(&self.author.0);
        out.extend_from_slice(&self.chain.0.0);
        out.extend_from_slice(&self.seq.to_le_bytes());
        match &self.prev {
            Some(p) => {
                out.push(1);
                out.extend_from_slice(&p.0.0);
            }
            None => out.push(0),
        }
        match &self.nonce {
            Some(n) => {
                out.push(1);
                out.extend_from_slice(n);
            }
            None => out.push(0),
        }
        out.extend_from_slice(&self.domain.0.to_le_bytes());
        out.extend_from_slice(&self.stamp.0.to_le_bytes());
        out.push(self.class as u8);
        out.extend_from_slice(&(self.payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.payload);
        if !self.places.is_empty() {
            out.push(self.places.len() as u8);
            let mut from = 0;
            for Before { place, last } in &self.places {
                put_var(&mut out, u64::from(place.wrapping_sub(from)));
                put_var(&mut out, if *last == 0 { 0 } else { self.seq.wrapping_sub(*last) });
                from = *place;
            }
        }
        out
    }

    /// The entry's id: `BLAKE3("pe.entry.v1" ‖ signing bytes)`.
    pub fn id(&self) -> EntryRef {
        let mut h = Hasher::new(ID_CONTEXT);
        h.write(&self.signing_bytes());
        EntryRef(h.finish())
    }

    /// The chain rules S1 checks alone, without the rest of the chain: seq from 1, `prev` exactly after seq 1, the
    /// nonce exactly at seq 1, and the chain id derived from it there. Linking to the previous entry and the
    /// monotone stamp are pe-agree's checks, which need the chain.
    pub fn check_shape(&self) -> Result<(), EntryError> {
        if self.payload.len() > MAX_PAYLOAD {
            return Err(EntryError::PayloadTooLarge(self.payload.len()));
        }
        let rising = self.places.windows(2).all(|w| w[0].place < w[1].place);
        if !rising || self.places.len() > MAX_PLACES || self.places.iter().any(|b| b.last >= self.seq) {
            return Err(EntryError::Places);
        }
        match (self.seq, &self.prev, &self.nonce) {
            (0, _, _) => Err(EntryError::ChainShape),
            (1, None, Some(nonce)) => {
                if ChainId::new(self.line, self.author, *nonce) == self.chain {
                    Ok(())
                } else {
                    Err(EntryError::ChainId)
                }
            }
            (1, _, _) => Err(EntryError::ChainShape),
            (_, Some(_), None) => Ok(()),
            _ => Err(EntryError::ChainShape),
        }
    }

    /// Signs the entry with the author's key. The signer's key must be the author's.
    pub fn sign(self, signer: &dyn Signer) -> SignedEntry {
        debug_assert_eq!(signer.key(), self.author, "an entry is signed by its author");
        let mut msg = SIGNING_PREFIX.to_vec();
        msg.extend_from_slice(&self.signing_bytes());
        let sig = signer.sign(&msg);
        SignedEntry { entry: self, sig }
    }
}

/// The tie rank of `author`'s entries within `frame` (agreement.md 3, D37): `H(line id, frame, author key)`. The
/// agreed order within a frame is stamp, tie rank, author, chain, seq; the replica applies a frame's hand inputs first,
/// then the rest in that order. A hash, so no key always sorts first. pe-agree, pe-harness and the membership fold
/// ([`crate::membership`]) all read this one.
pub fn tie_rank(line: LineId, frame: Frame, author: &MemberKey) -> u64 {
    let mut h = Hasher::new("pe.log.tie");
    h.write_hash(&line.0).write_u64(frame.0).write(&author.0);
    let b = h.finish().0;
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

/// An entry with its author's signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedEntry {
    pub entry: Entry,
    pub sig: Signature,
}

impl SignedEntry {
    pub fn id(&self) -> EntryRef {
        self.entry.id()
    }

    /// Whether the author signed it, and whatever it carries is signed by those it is from ([`crate::gov::carried_are_signed`]).
    pub fn verify(&self, verifier: &dyn Verifier) -> bool {
        self.verify_itself(verifier) && crate::gov::carried_are_signed(self, verifier)
    }

    /// Whether the signature is the author's over the signing bytes. Strict verification: a small-order key, such
    /// as world logic's all-zero key, never verifies.
    pub fn verify_itself(&self, verifier: &dyn Verifier) -> bool {
        verifier.verify(&self.entry.author, &self.signed_words(), &self.sig)
    }

    /// What the author signed.
    pub fn signed_words(&self) -> Vec<u8> {
        let mut msg = SIGNING_PREFIX.to_vec();
        msg.extend_from_slice(&self.entry.signing_bytes());
        msg
    }

    /// The wire and storage form: the signing bytes, then the 64-byte signature.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = self.entry.signing_bytes();
        out.extend_from_slice(&self.sig.0);
        out
    }

    /// The class of an encoded entry, read where it stands: nothing else of the entry is looked at.
    pub fn class_of(bytes: &[u8]) -> Option<Class> {
        // The version, line, author, chain and seq; then `prev` and the nonce, each with its flag; domain and stamp.
        let mut at = 1 + 3 * 32 + 8;
        for _ in 0..2 {
            at += if *bytes.get(at)? == 0 { 1 } else { 33 };
        }
        Class::from_u8(*bytes.get(at + 16)?)
    }

    /// The inverse of [`SignedEntry::encode`]. Total: any bytes give an entry or an error, never a panic. It checks
    /// the envelope's shape ([`Entry::check_shape`]); it does not verify the signature.
    pub fn decode(bytes: &[u8]) -> Result<SignedEntry, EntryError> {
        let mut r = Reader(bytes);
        let version = r.u8()?;
        if version != ENTRY_FORMAT && version != PLACES_FORMAT {
            return Err(EntryError::Version(version));
        }
        let line = LineId(Hash(r.array()?));
        let author = MemberKey(r.array()?);
        let chain = ChainId(Hash(r.array()?));
        let seq = r.u64()?;
        let prev = if r.flag()? { Some(EntryRef(Hash(r.array()?))) } else { None };
        let nonce = if r.flag()? { Some(r.array()?) } else { None };
        let domain = DomainId(r.u64()?);
        let stamp = Frame(r.u64()?);
        let class_byte = r.u8()?;
        let class = Class::from_u8(class_byte).ok_or(EntryError::UnknownClass(class_byte))?;
        let len = r.u32()? as usize;
        if len > MAX_PAYLOAD {
            return Err(EntryError::PayloadTooLarge(len));
        }
        let payload = Bytes::copy_from_slice(r.take(len)?);
        let places = if version == PLACES_FORMAT { r.places(seq)? } else { Vec::new() };
        let sig = Signature(r.array()?);
        if !r.0.is_empty() {
            return Err(EntryError::Trailing);
        }
        let entry = Entry { line, author, chain, seq, prev, nonce, domain, stamp, class, payload, places };
        entry.check_shape()?;
        Ok(SignedEntry { entry, sig })
    }
}

/// Signs with one member key. pe-net-crypto holds the secret (WS-net); pe-agree's `submit` calls it.
pub trait Signer: Send + Sync {
    fn key(&self) -> MemberKey;
    fn sign(&self, msg: &[u8]) -> Signature;
}

/// Checks a signature by any member key: Ed25519, strict (pe-net-crypto).
pub trait Verifier: Send + Sync {
    fn verify(&self, key: &MemberKey, msg: &[u8], sig: &Signature) -> bool;
}

fn put_var(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], EntryError> {
        if self.0.len() < n {
            return Err(EntryError::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], EntryError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, EntryError> {
        Ok(self.take(1)?[0])
    }

    fn flag(&mut self) -> Result<bool, EntryError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(EntryError::BadFlag),
        }
    }

    /// Each number in its shortest form alone, or one entry would have two ids.
    fn var(&mut self) -> Result<u64, EntryError> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.u8()?;
            let part = u64::from(b & 0x7f);
            if (part << shift) >> shift != part || b == 0 && shift > 0 {
                return Err(EntryError::Places);
            }
            v |= part << shift;
            if b < 0x80 {
                return Ok(v);
            }
        }
        Err(EntryError::Places)
    }

    fn places(&mut self, seq: u64) -> Result<Vec<Before>, EntryError> {
        let n = usize::from(self.u8()?);
        if n == 0 || n > MAX_PLACES {
            return Err(EntryError::Places);
        }
        let mut from = 0u64;
        let mut one = |r: &mut Self| {
            from = from.checked_add(r.var()?).ok_or(EntryError::Places)?;
            let back = r.var()?;
            // As many back as there are is none, which has a form of its own.
            let last =
                if back == 0 { 0 } else { seq.checked_sub(back).filter(|l| *l > 0).ok_or(EntryError::Places)? };
            Ok(Before { place: u32::try_from(from).map_err(|_| EntryError::Places)?, last })
        };
        (0..n).map(|_| one(self)).collect()
    }

    fn u32(&mut self) -> Result<u32, EntryError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, EntryError> {
        Ok(u64::from_le_bytes(self.array()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{EntryBuilder, TestKeys};

    #[test]
    fn encode_decode_round_trip_and_verify() {
        let keys = TestKeys::new(7, 2);
        let mut b = EntryBuilder::new(&keys, 0);
        let first = b.next(Class::Edit, Frame(10), Bytes::from_static(b"payload one"));
        let second = b.next(Class::Input, Frame(11), Bytes::from_static(b"two"));
        assert_eq!(first.entry.seq, 1);
        assert_eq!(second.entry.prev, Some(first.id()));
        for e in [&first, &second] {
            let back = SignedEntry::decode(&e.encode()).unwrap();
            assert_eq!(&back, e);
            assert!(back.verify(&keys));
        }
    }

    #[test]
    fn a_changed_byte_changes_the_id_and_breaks_the_signature() {
        let keys = TestKeys::new(1, 2);
        let mut b = EntryBuilder::new(&keys, 0);
        let e = b.next(Class::Edit, Frame(3), Bytes::from_static(b"x"));
        let mut forged = e.clone();
        forged.entry.author = keys.key(1);
        assert!(!forged.verify(&keys));
        let mut moved = e.clone();
        moved.entry.stamp = Frame(2);
        assert_ne!(moved.id(), e.id());
        assert!(!moved.verify(&keys));
        let mut other_line = e.clone();
        other_line.entry.line = LineId(Hash::of("pe.test", b"another line"));
        assert!(!other_line.verify(&keys));
    }

    #[test]
    fn decoding_is_total() {
        let keys = TestKeys::new(2, 1);
        let mut b = EntryBuilder::new(&keys, 0);
        let bytes = b.next(Class::Governance, Frame(0), Bytes::from_static(b"abc")).encode();
        for cut in 0..bytes.len() {
            assert!(SignedEntry::decode(&bytes[..cut]).is_err());
        }
        let mut long = bytes.clone();
        long.push(0);
        assert_eq!(SignedEntry::decode(&long), Err(EntryError::Trailing));
        let mut bad_class = bytes.clone();
        let class_at = bytes.len() - 64 - 3 - 4 - 1;
        bad_class[class_at] = 9;
        assert_eq!(SignedEntry::decode(&bad_class), Err(EntryError::UnknownClass(9)));
        let mut version = bytes;
        version[0] = 3;
        assert_eq!(SignedEntry::decode(&version), Err(EntryError::Version(3)));
    }

    /// An entry that names places keeps them, each in one form only. One without any has the bytes it always had.
    #[test]
    fn places_round_trip_and_have_one_form() {
        let keys = TestKeys::new(2, 1);
        let mut b = EntryBuilder::new(&keys, 0);
        let first = b.next(Class::Input, Frame(1), Bytes::from_static(b"abc"));
        assert_eq!(first.encode()[0], ENTRY_FORMAT);
        let sign = |mut e: Entry, places: &[(u32, u64)]| {
            e.places = places.iter().map(|&(place, last)| Before { place, last }).collect();
            e.sign(&keys.signer(0))
        };
        let mut e = first.entry.clone();
        (e.seq, e.prev, e.nonce) = (300, Some(first.id()), None);
        let plain = sign(e.clone(), &[]).encode().len();
        for (places, bytes) in [(&[(7, 299)][..], 3), (&[(0, 0), (1, 299), (4_000, 1)][..], 9), (&[(u32::MAX, 0)], 7)] {
            let s = sign(e.clone(), places);
            assert_eq!((s.encode()[0], s.encode().len()), (PLACES_FORMAT, plain + bytes), "{places:?}");
            assert_eq!(SignedEntry::decode(&s.encode()), Ok(s.clone()));
            assert!(s.verify(&keys) && s.id() != sign(e.clone(), &[]).id());
            for cut in 0..s.encode().len() {
                assert!(SignedEntry::decode(&s.encode()[..cut]).is_err());
            }
        }
        for bad in [&[(7, 300)][..], &[(7, 1), (7, 2)], &[(8, 1), (7, 2)]] {
            assert_eq!(sign(e.clone(), bad).entry.check_shape(), Err(EntryError::Places), "{bad:?}");
        }
        // The list by hand, before the signature: none at all, a number in two bytes that takes one, and one as far back as
        // the chain is long.
        let list = |bytes: &[u8]| {
            let mut all = sign(e.clone(), &[(7, 299)]).encode();
            let at = all.len() - 64 - 3;
            all.splice(at..at + 3, bytes.iter().copied());
            SignedEntry::decode(&all)
        };
        assert!(list(&[1, 7, 1]).is_ok());
        for bad in [&[0][..], &[1, 0x87, 0, 1], &[1, 7, 0xac, 2], &[65, 7, 1], &[2, 7, 1, 0, 1]] {
            assert_eq!(list(bad), Err(EntryError::Places), "{bad:?}");
        }
    }

    #[test]
    fn chain_shape_is_checked() {
        let keys = TestKeys::new(3, 1);
        let mut b = EntryBuilder::new(&keys, 0);
        let first = b.next(Class::Input, Frame(1), Bytes::new());
        let mut no_nonce = first.entry.clone();
        no_nonce.nonce = None;
        assert_eq!(no_nonce.check_shape(), Err(EntryError::ChainShape));
        let mut wrong_chain = first.entry.clone();
        wrong_chain.nonce = Some([9; 32]);
        assert_eq!(wrong_chain.check_shape(), Err(EntryError::ChainId));
        let second = b.next(Class::Input, Frame(1), Bytes::new());
        let mut nonce_later = second.entry.clone();
        nonce_later.nonce = Some([0; 32]);
        assert_eq!(nonce_later.check_shape(), Err(EntryError::ChainShape));
        let mut seq0 = second.entry;
        seq0.seq = 0;
        assert_eq!(seq0.check_shape(), Err(EntryError::ChainShape));
    }
}
