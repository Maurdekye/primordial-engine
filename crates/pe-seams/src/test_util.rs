//! Test helpers (feature `test-util`; never in a shipped build).
//!
//! - [`TestKeys`]: deterministic member keys from a seed, with a **stand-in signature** that is not a signature
//!   scheme: it is a keyed hash that only the holder of the table can check. It makes "forged author" and "wrong
//!   line" fail exactly as real signatures do, at hash speed, for in-process tests. Real Ed25519 is pe-net-crypto's.
//! - [`EntryBuilder`]: well-formed chains for one member, signed.
//! - [`Corrupt`]: the replica's test-only fault injection (DESIGN.md 10, S2.3).

use bytes::Bytes;

use crate::entry::{Before, Class, DomainId, Entry, Signature, SignedEntry, Signer, Verifier};
use crate::ids::{ChainId, EntryRef, Frame, Hash, Hasher, LineId, MemberKey, ObjectId};

/// `n` deterministic members from `seed`.
#[derive(Clone, Debug)]
pub struct TestKeys {
    seed: u64,
    keys: Vec<(MemberKey, Hash)>,
}

fn derive(context: &str, seed: u64, i: u32) -> Hash {
    let mut h = Hasher::new(context);
    h.write_u64(seed).write_u32(i);
    h.finish()
}

impl TestKeys {
    pub fn new(seed: u64, n: u32) -> TestKeys {
        let keys =
            (0..n).map(|i| (MemberKey(derive("pe.test.key", seed, i).0), derive("pe.test.secret", seed, i))).collect();
        TestKeys { seed, keys }
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn key(&self, i: usize) -> MemberKey {
        self.keys[i].0
    }

    /// The members' keys, sorted.
    pub fn sorted_keys(&self) -> Vec<MemberKey> {
        let mut k: Vec<MemberKey> = self.keys.iter().map(|k| k.0).collect();
        k.sort();
        k
    }

    pub fn signer(&self, i: usize) -> TestSigner {
        TestSigner { key: self.keys[i].0, secret: self.keys[i].1 }
    }

    /// The nonce member `i`'s first chain starts with; `restart` > 0 gives the nonce of a chain started again.
    pub fn nonce(&self, i: usize, restart: u32) -> [u8; 32] {
        let mut h = Hasher::new("pe.test.nonce");
        h.write_u64(self.seed).write_u32(i as u32).write_u32(restart);
        h.finish().0
    }
}

fn stand_in_signature(secret: &Hash, msg: &[u8]) -> Signature {
    let mut a = Hasher::new("pe.test.sig.a");
    a.write_hash(secret).write(msg);
    let mut b = Hasher::new("pe.test.sig.b");
    b.write_hash(secret).write(msg);
    let mut out = [0u8; 64];
    out[..32].copy_from_slice(&a.finish().0);
    out[32..].copy_from_slice(&b.finish().0);
    Signature(out)
}

impl Verifier for TestKeys {
    fn verify(&self, key: &MemberKey, msg: &[u8], sig: &Signature) -> bool {
        match self.keys.iter().find(|k| &k.0 == key) {
            Some((_, secret)) => stand_in_signature(secret, msg) == *sig,
            None => false,
        }
    }
}

/// One member's stand-in signer.
#[derive(Clone, Debug)]
pub struct TestSigner {
    key: MemberKey,
    secret: Hash,
}

impl Signer for TestSigner {
    fn key(&self) -> MemberKey {
        self.key
    }

    fn sign(&self, msg: &[u8]) -> Signature {
        stand_in_signature(&self.secret, msg)
    }
}

/// Builds one member's chain: seq from 1, each entry naming the previous one.
#[derive(Clone, Debug)]
pub struct EntryBuilder {
    signer: TestSigner,
    line: LineId,
    domain: DomainId,
    nonce: [u8; 32],
    chain: ChainId,
    seq: u64,
    prev: Option<EntryRef>,
}

impl EntryBuilder {
    /// Member `i` of `keys`, on the origin line, domain 0.
    pub fn new(keys: &TestKeys, i: usize) -> EntryBuilder {
        EntryBuilder::on_line(keys, i, LineId::origin())
    }

    pub fn on_line(keys: &TestKeys, i: usize, line: LineId) -> EntryBuilder {
        EntryBuilder::on_chain(keys, i, line, 0)
    }

    /// Member `i` in a new process, on the origin line: a chain of its own, from the nonce of its `restart`th start.
    pub fn restarted(keys: &TestKeys, i: usize, restart: u32) -> EntryBuilder {
        EntryBuilder::on_chain(keys, i, LineId::origin(), restart)
    }

    /// Member `i`'s chain number `n` on `line`: another chain under the same key for each `n` (a restart's, or a
    /// return's).
    pub fn on_chain(keys: &TestKeys, i: usize, line: LineId, n: u32) -> EntryBuilder {
        let signer = keys.signer(i);
        let nonce = keys.nonce(i, n);
        let chain = ChainId::new(line, signer.key, nonce);
        EntryBuilder { signer, line, domain: DomainId(0), nonce, chain, seq: 0, prev: None }
    }

    pub fn chain(&self) -> ChainId {
        self.chain
    }

    /// The next entry, unsigned, so a test can alter it before signing with [`EntryBuilder::sign`].
    pub fn next_unsigned(&mut self, class: Class, stamp: Frame, payload: Bytes) -> Entry {
        self.seq += 1;
        let e = Entry {
            line: self.line,
            author: self.signer.key,
            chain: self.chain,
            seq: self.seq,
            prev: self.prev,
            nonce: (self.seq == 1).then_some(self.nonce),
            domain: self.domain,
            stamp,
            class,
            payload,
            places: Vec::new(),
        };
        self.prev = Some(e.id());
        e
    }

    /// [`Self::next_unsigned`] with the places where it acts. They are part of its id, which the next one names.
    pub fn next_at(&mut self, class: Class, stamp: Frame, payload: Bytes, places: Vec<Before>) -> Entry {
        let e = Entry { places, ..self.next_unsigned(class, stamp, payload) };
        self.altered(&e);
        e
    }

    /// `e`, the last one from [`EntryBuilder::next_unsigned`], was altered: the next one names it as it is now.
    pub fn altered(&mut self, e: &Entry) {
        self.prev = Some(e.id());
    }

    /// The next entry, signed by this member.
    pub fn next(&mut self, class: Class, stamp: Frame, payload: Bytes) -> SignedEntry {
        let e = self.next_unsigned(class, stamp, payload);
        e.sign(&self.signer)
    }

    /// Sign any envelope with this member's key, well-formed or not.
    pub fn sign(&self, e: Entry) -> SignedEntry {
        let mut msg = crate::entry::SIGNING_PREFIX.to_vec();
        msg.extend_from_slice(&e.signing_bytes());
        let sig = self.signer.sign(&msg);
        SignedEntry { entry: e, sig }
    }
}

/// Test-only fault injection into a replica: change one field of one object without an entry, so its root differs
/// from everyone else's. Returns whether the object and field existed.
pub trait Corrupt {
    fn corrupt(&mut self, object: ObjectId, field: u32) -> bool;
}

/// A payload that changes who is a member or what somebody may do, any there is, by the member with key `author`: about one
/// of the first `n` keys, stamped `at` on `line`. It can carry one of `before` as its proof. `rnd(n)` gives a number below
/// `n`.
pub fn gov_payload(
    keys: &TestKeys,
    n: usize,
    author: usize,
    line: LineId,
    at: Frame,
    before: &[SignedEntry],
    rnd: &mut dyn FnMut(u64) -> u64,
) -> Bytes {
    let payload = gov_action(keys, n, author, line, at, rnd);
    // One in four carries another entry as its proof, whether it proves anything or not: mostly one that could, about the
    // author and no later.
    let could = |e: &&SignedEntry| {
        e.entry.stamp <= at && crate::membership::GovOp::of(e).is_some_and(|op| op.can_give(&keys.key(author)))
    };
    let could: Vec<&SignedEntry> = before.iter().filter(could).collect();
    let proof = match rnd(4) {
        0 if !could.is_empty() && rnd(4) != 0 => Some(could[rnd(could.len() as u64) as usize]),
        0 if !before.is_empty() => Some(&before[rnd(before.len() as u64) as usize]),
        _ => None,
    };
    proof.and_then(|p| crate::gov::with_proof(&payload, p)).unwrap_or(payload)
}

fn gov_action(
    keys: &TestKeys,
    n: usize,
    author: usize,
    line: LineId,
    at: Frame,
    rnd: &mut dyn FnMut(u64) -> u64,
) -> Bytes {
    use crate::gov::{Admit, BackRequest, GovReport, Remove, RemoveReason, Return};
    use crate::table::{Held, KeptOut, ROLE_ADMIT, Relation, Row, SetMatrix, SetStanding};
    let target = rnd(n as u64) as usize;
    let key = keys.key(target);
    let role = |rnd: &mut dyn FnMut(u64) -> u64| [0, 1, 1, 7, 8][rnd(5) as usize];
    let held = |rnd: &mut dyn FnMut(u64) -> u64| match rnd(6) {
        0 => Held::of_rights(1 | ROLE_ADMIT),
        1 => Held::of_rights(1),
        2 => Held::ADMIN,
        _ => Held { role: role(rnd), own: None },
    };
    let relation = |rnd: &mut dyn FnMut(u64) -> u64| Relation::from_byte(rnd(3) as u8).expect("one of the three");
    match rnd(16) {
        0 => Bytes::from_static(crate::agree::LEAVE),
        1 => Remove { key, reason: RemoveReason::Admin }.encode(),
        2 => Remove { key, reason: RemoveReason::Departed }.encode(),
        3 | 4 => Admit { held: Some(held(rnd)), ..Admit::by(key, relation(rnd)) }.encode(),
        5..=7 => Admit::by(key, relation(rnd)).encode(),
        8 => Return::of_member(key).encode(),
        9 => {
            let asked = keys.key(if rnd(4) == 0 { target } else { author });
            let since = Frame(rnd(at.0 + 3));
            let until = Frame(at.0.saturating_sub(1) + rnd(20));
            let mut q = BackRequest { line, tag: [1; 4], asked, since, until, sig: Signature([0; 64]) };
            q.sig = keys.signer(target).sign(&q.signed_bytes(&key));
            Return { key, request: Some(q) }.encode()
        }
        10 | 11 => {
            let mut s = SetStanding::about(key);
            s.saved = (rnd(3) == 0).then(|| rnd(2) == 0);
            s.kept_out = [None, None, Some(KeptOut::No), Some(KeptOut::UntilClosed)][rnd(4) as usize];
            s.chosen = (rnd(3) != 0 || (s.saved.is_none() && s.kept_out.is_none())).then(|| held(rnd));
            s.encode()
        }
        12 | 13 => {
            let relation = if rnd(2) == 0 { Relation::Friend } else { Relation::Confidant };
            GovReport { key, relation, gives: rnd(2) == 0 }.encode()
        }
        _ => match rnd(9) {
            8 => SetMatrix::StaysOpen { secs: 4 + rnd(60) as u16 },
            0 => SetMatrix::Rights { role: role(rnd), rights: rnd(32) as u32 },
            1 => SetMatrix::Place { role: role(rnd), place: rnd(4) as u8 },
            2 => SetMatrix::Drop { role: role(rnd) },
            3 | 4 => SetMatrix::New { role: 7 + rnd(2) as u32, name: "Builder".into(), rights: rnd(32) as u32 },
            _ => SetMatrix::Cell { row: Row::ALL[rnd(4) as usize], role: role(rnd) },
        }
        .encode(),
    }
}
