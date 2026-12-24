//! (S3 v1.10; agreement.md 8.) Who may join: the `Admit` entry and the governance fold that decides it.
//!
//! - **An `Admit` is a [`Class::Protocol`](crate::Class::Protocol) entry** whose payload is [`Admit::encode`]: a
//!   versioned tag, the admitted key, the role an admin names for it, if any, what the player is to whoever lets them in
//!   ([`Relation`]), a `request` (signed by the joiner, naming the line and the epoch) and `vouches`. Both of the last two
//!   are empty so far.
//! - **What it does** is a pure function of the entry and the table at its place ([`crate::table::GovTable::judge`]): no
//!   world state, no callback into the app. pe-replica's world applies it by the same rule, hands and body included.
//! - **Who may let in:** an admin, and a member with [`ROLE_ADMIT`](crate::table::ROLE_ADMIT). An admin can name the role,
//!   ADMIN included (the user: any admin can add another admin); otherwise the table's matrix gives it.
//! - **`SetStanding`, `SetMatrix` and a [`GovReport`]** are the other entries that change the table: an admin's decision
//!   about one player, an admin's change of the matrix or the roles, and a game's own report of what another player is to
//!   its player, which nobody presses anything for.
//! - **[`GovState`] is per epoch:** every member's role bits, one table like the world's member table. It starts from
//!   the genesis members' roles and changes only when an epoch ends, by the `Admit`s (with their roles) and `Leave`s its
//!   reconfiguring cut made effective, so a line whose opener left can still admit. A joiner imports it with the epoch
//!   it starts in ([`GovState::encode`]); once S2 writes both changes into the world, the joiner can check it against
//!   the world it imports at E, whose root E's certificate covers (@engine-architect's Low on b84295a2).
//! - **A `Remove`** (S3 v1.13; agreement.md 8) takes a member out at the next epoch: a Protocol entry whose payload is
//!   [`Remove::encode`], the key removed and why ([`RemoveReason`]). [`RemoveReason::Admin`] is an admin's removal of
//!   another member (never its own: that is a `Leave`). [`RemoveReason::Silent`] (S3 v1.14) is one member's vote that
//!   another has been silent for 30 s (the user's ruling): S3 counts the votes, and the one that brings the
//!   tally to a quorum takes the member out (agreement.md 8, "Silent members"). The world ignores a vote.
//!   [`RemoveReason::Departed`] is k's departure: k's own, or another key's by an admin (the coordinator's ruling
//!   (a) of 2026-12-10); a plain member's of another key is a forged admin claim, its author out (membership.rs,
//!   pe-replica's world). [`RemoveReason::Split`] (the split-on-proof item) is an admin's game's automatic removal
//!   of another member on a proof that it cheated: a kick in every rule, carried so the notice says "split". The
//!   silence tally that had every member sign one (S3 v1.14) went with the vote in M2 F6: nothing signs one by
//!   itself on that line.
//! - **A `Return`** (M3 A8, 1i) lets a member whose game closed back in: a Protocol entry whose payload is
//!   [`Return::encode`], written when that member's own new game asks to join: by an admin's game, or by any member the
//!   player asked, with the player's signed request ([`BackRequest`]). At its
//!   place the old membership ends as by a leave and a new one opens at once, with the role the table holds there. One
//!   entry, so no machine ever has the one half without the other. membership.rs has the rule.
//! - **A `Voter`** (S3 v1.16; agreement.md 8, "Non-voters") changes whether a member votes at the next epoch: a
//!   Protocol entry whose payload is [`Voter::encode`], the key and whether it votes. A non-voter stays a member: its
//!   entries are cut and judged as any member's, and it receives every cut, but q, the proposer rotation and timeouts
//!   count voters only. Who may sign one is S3's rule (`VoterRule`), not the fold's.

use std::collections::BTreeMap;

use bytes::Bytes;

use crate::entry::{Class, Entry, Signature, SignedEntry, Verifier};
use crate::ids::{Frame, Hash, LineId, MemberKey};
use crate::table::{Held, KeptOut, MAX_ROLE_NAME, Reader, Relation, Row, SetMatrix, SetStanding};

/// The tag an `Admit` payload starts with; the byte after it is the format's version ([`ADMIT_VERSION`]). It ends in
/// a `/`, so another Protocol tag can't begin with it by accident (@design-reviewer's nit on b84295a2): a payload that
/// does is an `Admit`, malformed if it doesn't decode.
pub const ADMIT: &[u8] = b"pe.agree.admit/";
/// The `Admit` payload's format version. 1 had role bits where 2 has the role and the relation.
pub const ADMIT_VERSION: u8 = 2;
/// The admin permission bit: pe-world's `perm::ADMIN`, the one role bit the governance fold reads.
pub const ROLE_ADMIN: u32 = 1 << 31;
/// (M2, join alignment C1, the user's choice (a) of 2026-12-09) The most members a session holds: pe-app's player cap.
/// An `Admit` of a new key into a table already this full has no effect, on every machine, at its place in the agreed
/// order: of two admins' `Admit`s that each passed their own count, the later one is void, and its joiner is told the
/// session is full.
pub const MAX_MEMBERS: usize = 8;

/// The tag a `Remove` payload starts with, then its version ([`REMOVE_VERSION`]); ends in `/` as [`ADMIT`] does.
pub const REMOVE: &[u8] = b"pe.agree.remove/";
/// The `Remove` payload's format version.
pub const REMOVE_VERSION: u8 = 1;

/// The tag a `Return` payload starts with, then its version ([`RETURN_VERSION`]); ends in `/` as [`ADMIT`] does.
pub const RETURN: &[u8] = b"pe.agree.return/";
/// The `Return` payload's format version. 2 can carry the player's own request.
pub const RETURN_VERSION: u8 = 2;

/// The tag of a claim that carries the entry which gave its author the right for it ([`with_proof`]), then its version, 1.
pub const PROVEN: &[u8] = b"pe.agree.proven/";
/// The longest entry a claim may carry as its proof, in bytes, those it carries in turn included.
pub const MAX_PROOF_BYTES: usize = 8 << 10;
/// How many entries a proof may be made of, one within the other.
pub const MAX_PROOF_STEPS: usize = 4;

/// The tags of an admin's decision about a player ([`SetStanding`]), of a game's report of what a player is to its own
/// ([`GovReport`]), and of a change of the matrix or the roles ([`SetMatrix`]), each then its version, 1; each ends in `/` as
/// [`ADMIT`] does.
pub const STANDING: &[u8] = b"pe.agree.standing/";
pub const RELATION: &[u8] = b"pe.agree.relation/";
pub const MATRIX: &[u8] = b"pe.agree.matrix/";
const V1: u8 = 1;

/// The tag a `Voter` payload starts with, then its version ([`VOTER_VERSION`]); ends in `/` as [`ADMIT`] does.
pub const VOTER: &[u8] = b"pe.agree.voter/";
/// The `Voter` payload's format version.
pub const VOTER_VERSION: u8 = 1;

/// The claim `payload` with the entry `proof` that gave its author the right for it, for whoever has that entry not yet, or
/// finds it void: then the claim does nothing, and its author is no forger (crate::table). Not one that is proven already,
/// nor with a proof past [`MAX_PROOF_BYTES`].
pub fn with_proof(payload: &[u8], proof: &SignedEntry) -> Option<Bytes> {
    let proof = proof.encode();
    if payload.starts_with(PROVEN) || proof.len() > MAX_PROOF_BYTES {
        return None;
    }
    Some(Bytes::from([PROVEN, &[V1], &(proof.len() as u32).to_le_bytes(), &proof, payload].concat()))
}

/// `payload` saying that it gives its player a right to claim something ([`GovReport::gives`]); `None` if it needn't, since the
/// rights it names tell by themselves, or can't.
pub fn giving(payload: &[u8]) -> Option<Bytes> {
    let untold = |h: Held| h.own.is_none() && h.role != crate::table::ADMIN_ROLE;
    if let Some(a) = Admit::decode(payload) {
        return a.filter(|a| a.held.is_none_or(untold)).map(|a| Admit { gives: true, ..a }.encode());
    }
    if let Some(r) = GovReport::decode(payload) {
        return r.map(|r| GovReport { gives: true, ..r }.encode());
    }
    let s = SetStanding::decode(payload)??;
    s.chosen.is_some_and(untold).then(|| SetStanding { gives: true, ..s }.encode())
}

/// The claim and its proof in a payload of [`with_proof`]'s; `Some(None)` for a malformed one.
fn proven(payload: &[u8]) -> Option<Option<(SignedEntry, &[u8])>> {
    let mut b = Reader(payload.strip_prefix(PROVEN)?);
    let mut body = || {
        (b.u8()? == V1).then_some(())?;
        let len = b.u32()? as usize;
        let proof = b.slice(len).filter(|_| len <= MAX_PROOF_BYTES)?;
        let proof = SignedEntry::decode(proof).ok()?;
        (!b.0.starts_with(PROVEN)).then_some((proof, b.0))
    };
    Some(body())
}

/// The payload of a Protocol entry as its kind reads it: the claim alone, if it is one with its proof.
pub fn claim_of(e: &Entry) -> Option<&[u8]> {
    if e.class != Class::Protocol {
        return None;
    }
    match proven(&e.payload) {
        Some(Some((_, claim))) => Some(claim),
        _ => Some(&e.payload),
    }
}

/// Whether `payload` is meant to carry a proof and isn't well formed.
pub fn is_malformed_proof(payload: &[u8]) -> bool {
    matches!(proven(payload), Some(None))
}

/// The entries that give `e`'s author the right for its claim, from the one it carries to the one that is carried
/// innermost, at most [`MAX_PROOF_STEPS`].
pub fn proof_of(e: &SignedEntry) -> Vec<SignedEntry> {
    let mut out: Vec<SignedEntry> = Vec::new();
    while out.len() < MAX_PROOF_STEPS {
        let of = &out.last().unwrap_or(e).entry;
        match proven(&of.payload) {
            Some(Some((p, _))) if of.class == Class::Protocol => out.push(p),
            _ => break,
        }
    }
    out
}

/// Whether everything `e` carries that somebody else signed is signed by them: a proof's entries, and a player's own request
/// in a `Return`. Checked with `e`'s own signature, so whoever holds `e` can take them as signed.
pub fn carried_are_signed(e: &SignedEntry, verifier: &dyn Verifier) -> bool {
    let request = |e: &SignedEntry| {
        let r = Return::of(e).flatten();
        r.is_none_or(|r| r.request.is_none_or(|q| q.verify(&r.key, verifier)))
    };
    request(e) && proof_of(e).iter().all(|p| p.verify_itself(verifier) && request(p))
}

/// A `Voter` entry's payload (module doc): `key` votes from the next epoch on, or (`votes: false`) doesn't.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Voter {
    pub key: MemberKey,
    pub votes: bool,
}

impl Voter {
    /// The payload: tag, version, key, then 1 if it votes and 0 if not.
    pub fn encode(&self) -> Bytes {
        let mut p = Vec::with_capacity(VOTER.len() + 1 + 32 + 1);
        p.extend_from_slice(VOTER);
        p.push(VOTER_VERSION);
        p.extend_from_slice(&self.key.0);
        p.push(u8::from(self.votes));
        Bytes::from(p)
    }

    /// The `Voter` in `payload`: `None` unless it starts with [`VOTER`]; `Some(None)` when it does but isn't a
    /// well-formed `Voter` of this version.
    pub fn decode(payload: &[u8]) -> Option<Option<Voter>> {
        let rest = payload.strip_prefix(VOTER)?;
        Some(match rest {
            [VOTER_VERSION, key @ .., b @ (0 | 1)] if key.len() == 32 => {
                Some(Voter { key: MemberKey(key.try_into().expect("32 bytes")), votes: *b == 1 })
            }
            _ => None,
        })
    }

    /// The `Voter` `e` carries: `None` if `e` isn't one; `Some(None)` if it is a malformed one.
    pub fn of(e: &SignedEntry) -> Option<Option<Voter>> {
        if e.entry.class != Class::Protocol {
            return None;
        }
        Voter::decode(&e.entry.payload)
    }
}

/// Why a member is removed (module doc).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoveReason {
    /// An admin removes another member.
    Admin = 0,
    /// One member's vote that another has been silent for 30 s (the user's ruling).
    Silent = 1,
    /// A member S3's silence tally removed, for the world to follow (module doc).
    Departed = 2,
    /// (The split-on-proof item) An admin's game's automatic removal of another member on a proof that it cheated (a
    /// fork, a broken stamping promise): the same effect as [`RemoveReason::Admin`], carried so that every machine,
    /// the removed one included, tells it as a split, never as an admin's act (module doc).
    Split = 3,
}

/// A `Remove` entry's payload (module doc).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Remove {
    /// The member removed.
    pub key: MemberKey,
    pub reason: RemoveReason,
}

impl Remove {
    /// The payload: tag, version, key, reason (one byte).
    pub fn encode(&self) -> Bytes {
        let mut p = Vec::with_capacity(REMOVE.len() + 1 + 32 + 1);
        p.extend_from_slice(REMOVE);
        p.push(REMOVE_VERSION);
        p.extend_from_slice(&self.key.0);
        p.push(self.reason as u8);
        Bytes::from(p)
    }

    /// The `Remove` in `payload`: `None` unless it starts with [`REMOVE`]; `Some(None)` when it does but isn't a
    /// well-formed `Remove` of this version (S3 voids it as not authorized).
    pub fn decode(payload: &[u8]) -> Option<Option<Remove>> {
        let rest = payload.strip_prefix(REMOVE)?;
        Some(match rest {
            [REMOVE_VERSION, key @ .., reason] if key.len() == 32 => {
                let reason = match reason {
                    0 => RemoveReason::Admin,
                    1 => RemoveReason::Silent,
                    2 => RemoveReason::Departed,
                    3 => RemoveReason::Split,
                    _ => return Some(None),
                };
                Some(Remove { key: MemberKey(key.try_into().expect("32 bytes")), reason })
            }
            _ => None,
        })
    }

    /// The `Remove` `e` carries: `None` if `e` isn't one; `Some(None)` if it is a malformed one.
    pub fn of(e: &SignedEntry) -> Option<Option<Remove>> {
        Remove::decode(claim_of(&e.entry)?)
    }
}

/// A `Return` entry's payload (module doc): `key`'s membership closes and opens again at the entry's place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Return {
    pub key: MemberKey,
    /// The player's own request, with which any member they asked can write it; without one it takes an admin, or for a
    /// player who may let nobody in, somebody who may.
    pub request: Option<BackRequest>,
}

/// What a player's new game signs when it asks a member to let it back in in place of its old one. It names everything it
/// is about, so nobody else can use it, nor for anything else; that it counts once is [`crate::table::GovTable::judge`]'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackRequest {
    pub line: LineId,
    /// The new game's session tag.
    pub tag: [u8; 4],
    /// The member it asks: who writes the `Return`.
    pub asked: MemberKey,
    /// The frame at which the membership it is to end opened, as the member asked told it.
    pub since: Frame,
    /// The last frame a `Return` with it may have: whoever holds one that was never used can't end a later game with it.
    pub until: Frame,
    pub sig: Signature,
}

/// What a [`BackRequest`]'s signature starts with, so it is one for nothing else.
const BACK_REQUEST: &[u8] = b"pe.agree.back-request.v1/";

impl BackRequest {
    /// What `key`'s new game signs.
    pub fn signed_bytes(&self, key: &MemberKey) -> Vec<u8> {
        let mut m = BACK_REQUEST.to_vec();
        m.extend_from_slice(&key.0);
        self.put_unsigned(&mut m);
        m
    }

    fn put_unsigned(&self, p: &mut Vec<u8>) {
        p.extend_from_slice(&self.line.0.0);
        p.extend_from_slice(&self.tag);
        p.extend_from_slice(&self.asked.0);
        p.extend_from_slice(&self.since.0.to_le_bytes());
        p.extend_from_slice(&self.until.0.to_le_bytes());
    }

    /// Whether `key` signed it.
    pub fn verify(&self, key: &MemberKey, verifier: &dyn Verifier) -> bool {
        verifier.verify(key, &self.signed_bytes(key), &self.sig)
    }
}

impl Return {
    /// One that stands on its author's own right.
    pub fn of_member(key: MemberKey) -> Return {
        Return { key, request: None }
    }

    /// The payload: tag, version, key, then a 0, or a 1 and the request (line, tag, the member asked, the two frames,
    /// signature).
    pub fn encode(&self) -> Bytes {
        let mut p = Vec::with_capacity(RETURN.len() + 2 + 32 + 148);
        p.extend_from_slice(RETURN);
        p.push(RETURN_VERSION);
        p.extend_from_slice(&self.key.0);
        p.push(u8::from(self.request.is_some()));
        if let Some(q) = &self.request {
            q.put_unsigned(&mut p);
            p.extend_from_slice(&q.sig.0);
        }
        Bytes::from(p)
    }

    /// The `Return` in `payload`: `None` unless it starts with [`RETURN`]; `Some(None)` when it does but isn't a
    /// well-formed `Return` of this version.
    pub fn decode(payload: &[u8]) -> Option<Option<Return>> {
        Some(Self::decode_body(Reader(payload.strip_prefix(RETURN)?)))
    }

    fn decode_body(mut b: Reader) -> Option<Return> {
        if b.u8()? != RETURN_VERSION {
            return None;
        }
        let key = b.key()?;
        let request = match b.u8()? {
            0 => None,
            1 => Some(BackRequest {
                line: LineId(Hash(b.take()?)),
                tag: b.take()?,
                asked: b.key()?,
                since: Frame(u64::from_le_bytes(b.take()?)),
                until: Frame(u64::from_le_bytes(b.take()?)),
                sig: Signature(b.take()?),
            }),
            _ => return None,
        };
        b.0.is_empty().then_some(Return { key, request })
    }

    /// The `Return` `e` carries: `None` if `e` isn't one; `Some(None)` if it is a malformed one.
    pub fn of(e: &SignedEntry) -> Option<Option<Return>> {
        Return::decode(claim_of(&e.entry)?)
    }
}

/// A game's report of what another present player is to its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GovReport {
    pub key: MemberKey,
    pub relation: Relation,
    /// The author saw it give the player a right to claim something ([`crate::table::GovTable::judge`]). It decides nothing,
    /// and counts only where this entry is carried as a proof.
    pub gives: bool,
}

impl GovReport {
    /// The payload: tag, version, key, relation (one byte), whether it gives a right (one byte).
    pub fn encode(&self) -> Bytes {
        let mut p = [RELATION, &[V1], &self.key.0].concat();
        p.extend([self.relation as u8, u8::from(self.gives)]);
        Bytes::from(p)
    }

    /// As [`Return::decode`]. A stranger is nothing to report.
    pub fn decode(payload: &[u8]) -> Option<Option<GovReport>> {
        let mut b = Reader(payload.strip_prefix(RELATION)?);
        let mut body = || {
            (b.u8()? == V1).then_some(())?;
            let (key, relation, gives) = (b.key()?, Relation::from_byte(b.u8()?)?, flag_byte(b.u8()?)?);
            (b.0.is_empty() && relation != Relation::Stranger).then_some(GovReport { key, relation, gives })
        };
        Some(body())
    }
}

const SETS_ROLE: u8 = 1;
const SETS_OWN: u8 = 1 << 1;
const SETS_KEPT_OUT: u8 = 1 << 2;
const SETS_SAVED: u8 = 1 << 3;
const GIVES: u8 = 1 << 4;

fn put_role(p: &mut Vec<u8>, h: Held) {
    p.extend_from_slice(&h.role.to_le_bytes());
    if let Some(own) = h.own {
        p.extend_from_slice(&own.to_le_bytes());
    }
}

impl SetStanding {
    /// The payload: tag, version, key, which fields follow (one byte), then those: the role (u32), its own rights (u32), kept
    /// out (one byte), saved (one byte).
    pub fn encode(&self) -> Bytes {
        let mut p = [STANDING, &[V1], &self.key.0].concat();
        let own = self.chosen.is_some_and(|h| h.own.is_some());
        let flag = |on: bool, f: u8| if on { f } else { 0 };
        p.push(
            flag(self.chosen.is_some(), SETS_ROLE)
                | flag(own, SETS_OWN)
                | flag(self.kept_out.is_some(), SETS_KEPT_OUT)
                | flag(self.saved.is_some(), SETS_SAVED)
                | flag(self.gives, GIVES),
        );
        if let Some(h) = self.chosen {
            put_role(&mut p, h);
        }
        p.extend(self.kept_out.map(|k| k as u8));
        p.extend(self.saved.map(u8::from));
        Bytes::from(p)
    }

    /// As [`Return::decode`]. One that decides nothing is malformed.
    pub fn decode(payload: &[u8]) -> Option<Option<SetStanding>> {
        Some(Self::decode_body(Reader(payload.strip_prefix(STANDING)?)))
    }

    fn decode_body(mut b: Reader) -> Option<SetStanding> {
        if b.u8()? != V1 {
            return None;
        }
        let (key, f) = (b.key()?, b.u8()?);
        let known = f & !GIVES != 0 && f & !(SETS_ROLE | SETS_OWN | SETS_KEPT_OUT | SETS_SAVED | GIVES) == 0;
        // Its own rights and that it gives one go with a role.
        if !known || (f & SETS_ROLE == 0 && f & (SETS_OWN | GIVES) != 0) {
            return None;
        }
        let mut s = SetStanding { gives: f & GIVES != 0, ..SetStanding::about(key) };
        if f & SETS_ROLE != 0 {
            s.chosen = Some(Held { role: b.u32()?, own: if f & SETS_OWN != 0 { Some(b.u32()?) } else { None } });
        }
        if f & SETS_KEPT_OUT != 0 {
            s.kept_out = Some(KeptOut::from_byte(b.u8()?)?);
        }
        if f & SETS_SAVED != 0 {
            s.saved = Some(flag_byte(b.u8()?)?);
        }
        b.0.is_empty().then_some(s)
    }
}

fn flag_byte(b: u8) -> Option<bool> {
    (b <= 1).then_some(b == 1)
}

impl SetMatrix {
    /// The payload: tag, version, which change (one byte), then its fields as they are declared; a name as a byte for its
    /// length and its text, cut to [`MAX_ROLE_NAME`].
    pub fn encode(&self) -> Bytes {
        let mut p = [MATRIX, &[V1]].concat();
        let name = |p: &mut Vec<u8>, n: &str| {
            let n = &n[..n.floor_char_boundary(MAX_ROLE_NAME)];
            p.push(n.len() as u8);
            p.extend_from_slice(n.as_bytes());
        };
        match self {
            SetMatrix::Cell { row, role } => {
                p.extend([0, *row as u8]);
                p.extend_from_slice(&role.to_le_bytes());
            }
            SetMatrix::Rights { role, rights } => {
                p.push(1);
                p.extend_from_slice(&role.to_le_bytes());
                p.extend_from_slice(&rights.to_le_bytes());
            }
            SetMatrix::Place { role, place } => {
                p.push(2);
                p.extend_from_slice(&role.to_le_bytes());
                p.push(*place);
            }
            SetMatrix::Name { role, name: n } => {
                p.push(3);
                p.extend_from_slice(&role.to_le_bytes());
                name(&mut p, n);
            }
            SetMatrix::New { role, name: n, rights } => {
                p.push(4);
                p.extend_from_slice(&role.to_le_bytes());
                name(&mut p, n);
                p.extend_from_slice(&rights.to_le_bytes());
            }
            SetMatrix::Drop { role } => {
                p.push(5);
                p.extend_from_slice(&role.to_le_bytes());
            }
            SetMatrix::StaysOpen { secs } => {
                p.push(6);
                p.extend_from_slice(&secs.to_le_bytes());
            }
        }
        Bytes::from(p)
    }

    /// As [`Return::decode`].
    pub fn decode(payload: &[u8]) -> Option<Option<SetMatrix>> {
        Some(Self::decode_body(Reader(payload.strip_prefix(MATRIX)?)))
    }

    fn decode_body(mut b: Reader) -> Option<SetMatrix> {
        if b.u8()? != V1 {
            return None;
        }
        let m = match b.u8()? {
            0 => SetMatrix::Cell { row: Row::from_byte(b.u8()?)?, role: b.u32()? },
            1 => SetMatrix::Rights { role: b.u32()?, rights: b.u32()? },
            2 => SetMatrix::Place { role: b.u32()?, place: b.u8()? },
            3 => SetMatrix::Name { role: b.u32()?, name: b.name()? },
            4 => SetMatrix::New { role: b.u32()?, name: b.name()?, rights: b.u32()? },
            5 => SetMatrix::Drop { role: b.u32()? },
            6 => SetMatrix::StaysOpen { secs: b.u16()? },
            _ => return None,
        };
        b.0.is_empty().then_some(m)
    }
}

/// The key `e` lets in, if it is a well-formed `Admit` or `Return`: what a joiner shows a member that doesn't count it
/// yet. Says nothing of its effect.
pub fn lets_in(e: &SignedEntry) -> Option<MemberKey> {
    match (Admit::of(e), Return::of(e)) {
        (Some(a), _) => a.map(|a| a.key),
        (None, Some(r)) => r.map(|r| r.key),
        (None, None) => None,
    }
}

/// An `Admit` entry's payload (module doc).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admit {
    /// The key admitted.
    pub key: MemberKey,
    /// The role an admin names for it, which is then the one they chose for this player. From anybody else it counts for
    /// nothing. `None`: what was chosen before, or else the matrix, decides ([`crate::table`]).
    pub held: Option<Held>,
    /// What the player is to the author.
    pub relation: Relation,
    /// As [`GovReport::gives`], where the role it names doesn't tell by itself, or none is named.
    pub gives: bool,
    /// The joiner's signed request, naming the line and the epoch. Empty so far.
    pub request: Bytes,
    /// Vouches for the joiner (friendship, an invite ticket). Empty so far.
    pub vouches: Vec<Bytes>,
}

impl Admit {
    /// An `Admit` that names exactly these rights, or with 0 none.
    pub fn new(key: MemberKey, rights: u32) -> Admit {
        Admit { held: (rights != 0).then(|| Held::of_rights(rights)), ..Admit::by(key, Relation::Stranger) }
    }

    /// An `Admit` that leaves the role to what was chosen before and to the matrix.
    pub fn by(key: MemberKey, relation: Relation) -> Admit {
        Admit { key, held: None, relation, gives: false, request: Bytes::new(), vouches: Vec::new() }
    }

    /// The payload: tag, version, key, the relation (one byte), whether it gives a right (one
    /// byte), 0 for no role, 1 for one (u32) or 2 for one with its own
    /// rights (u32 each), the request (u32 LE length, bytes), the vouches (u16 LE count, each a u32 LE length and bytes).
    pub fn encode(&self) -> Bytes {
        let mut p = Vec::with_capacity(ADMIT.len() + 1 + 32 + 10 + 4 + self.request.len() + 2);
        p.extend_from_slice(ADMIT);
        p.push(ADMIT_VERSION);
        p.extend_from_slice(&self.key.0);
        p.extend([self.relation as u8, u8::from(self.gives)]);
        p.push(self.held.map_or(0, |h| 1 + u8::from(h.own.is_some())));
        if let Some(h) = self.held {
            put_role(&mut p, h);
        }
        p.extend_from_slice(&(self.request.len() as u32).to_le_bytes());
        p.extend_from_slice(&self.request);
        p.extend_from_slice(&(self.vouches.len() as u16).to_le_bytes());
        for v in &self.vouches {
            p.extend_from_slice(&(v.len() as u32).to_le_bytes());
            p.extend_from_slice(v);
        }
        Bytes::from(p)
    }

    /// The `Admit` in `payload`: `None` unless it starts with [`ADMIT`]; `Some(None)` when it does but isn't a
    /// well-formed `Admit` of this version (S3 voids it as not authorized).
    pub fn decode(payload: &[u8]) -> Option<Option<Admit>> {
        Some(Self::decode_body(Reader(payload.strip_prefix(ADMIT)?)))
    }

    fn decode_body(mut b: Reader) -> Option<Admit> {
        if b.u8()? != ADMIT_VERSION {
            return None;
        }
        let (key, relation, gives) = (b.key()?, Relation::from_byte(b.u8()?)?, flag_byte(b.u8()?)?);
        let held = match b.u8()? {
            0 => None,
            1 => Some(Held { role: b.u32()?, own: None }),
            2 => Some(Held { role: b.u32()?, own: Some(b.u32()?) }),
            _ => return None,
        };
        let long = |b: &mut Reader| {
            let len = b.u32()? as usize;
            b.slice(len).map(Bytes::copy_from_slice)
        };
        let request = long(&mut b)?;
        let vouches = (0..b.u16()?).map(|_| long(&mut b)).collect::<Option<Vec<Bytes>>>()?;
        b.0.is_empty().then_some(Admit { key, held, relation, gives, request, vouches })
    }

    /// The `Admit` `e` carries: `None` if `e` isn't one; `Some(None)` if it is a malformed one.
    pub fn of(e: &SignedEntry) -> Option<Option<Admit>> {
        Admit::decode(claim_of(&e.entry)?)
    }
}

/// One epoch's governance state (module doc): each member's role bits (pe-world's permission bits); only
/// [`ROLE_ADMIN`] is read today.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GovState {
    roles: BTreeMap<MemberKey, u32>,
}

impl GovState {
    /// Genesis: every genesis member with its role bits (the genesis record's roles).
    pub fn genesis(members: impl IntoIterator<Item = (MemberKey, u32)>) -> GovState {
        GovState { roles: members.into_iter().collect() }
    }

    /// Every member with its role bits, by key.
    pub fn roles(&self) -> impl Iterator<Item = (MemberKey, u32)> + '_ {
        self.roles.iter().map(|(k, r)| (*k, *r))
    }

    pub fn is_admin(&self, k: &MemberKey) -> bool {
        self.roles.get(k).is_some_and(|r| r & ROLE_ADMIN != 0)
    }

    pub fn admins(&self) -> impl Iterator<Item = MemberKey> + '_ {
        self.roles.iter().filter(|(_, r)| **r & ROLE_ADMIN != 0).map(|(k, _)| *k)
    }

    /// The next epoch's state, after its reconfiguring cut admitted `admitted` (key, role) and `leavers` left.
    pub fn next(&self, admitted: &[(MemberKey, u32)], leavers: &[MemberKey]) -> GovState {
        let mut roles = self.roles.clone();
        for k in leavers {
            roles.remove(k);
        }
        for (k, role) in admitted {
            roles.insert(*k, *role);
        }
        GovState { roles }
    }

    /// For a joiner's import: a u32 LE count, then each key and its u32 LE role bits, keys ascending.
    pub fn encode(&self) -> Vec<u8> {
        let mut p = Vec::with_capacity(4 + self.roles.len() * 36);
        p.extend_from_slice(&(self.roles.len() as u32).to_le_bytes());
        for (k, r) in &self.roles {
            p.extend_from_slice(&k.0);
            p.extend_from_slice(&r.to_le_bytes());
        }
        p
    }

    /// [`GovState::encode`]'s inverse; `None` if malformed or keys aren't strictly ascending.
    pub fn decode(b: &[u8]) -> Option<GovState> {
        let (n, mut b) = b.split_first_chunk::<4>()?;
        let mut roles = BTreeMap::new();
        let mut last: Option<MemberKey> = None;
        for _ in 0..u32::from_le_bytes(*n) {
            let (k, rest) = b.split_first_chunk::<32>()?;
            let (r, rest) = rest.split_first_chunk::<4>()?;
            let k = MemberKey(*k);
            if last.is_some_and(|l| l >= k) {
                return None;
            }
            last = Some(k);
            roles.insert(k, u32::from_le_bytes(*r));
            b = rest;
        }
        b.is_empty().then_some(GovState { roles })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_admit_round_trips_and_a_malformed_one_decodes_as_malformed() {
        let a = Admit {
            key: MemberKey([7; 32]),
            held: Some(Held::of_rights(ROLE_ADMIN | 3)),
            relation: Relation::Friend,
            gives: true,
            request: Bytes::from_static(b"req"),
            vouches: vec![Bytes::from_static(b"v1"), Bytes::new()],
        };
        let p = a.encode();
        assert_eq!(Admit::decode(&p), Some(Some(a.clone())));
        assert_eq!(Admit::decode(&p[..p.len() - 1]), Some(None));
        let mut extra = p.to_vec();
        extra.push(0);
        assert_eq!(Admit::decode(&extra), Some(None));
        let mut v2 = p.to_vec();
        v2[ADMIT.len()] = 3;
        assert_eq!(Admit::decode(&v2), Some(None));
        assert_eq!(Admit::decode(b"pe.agree.leave.v1"), None);
        assert_eq!(
            Admit::decode(&Admit::new(MemberKey([1; 32]), 0).encode()),
            Some(Some(Admit::new(MemberKey([1; 32]), 0)))
        );
    }

    #[test]
    fn a_remove_round_trips_and_a_malformed_one_decodes_as_malformed() {
        let r = Remove { key: MemberKey([9; 32]), reason: RemoveReason::Admin };
        let p = r.encode();
        assert_eq!(Remove::decode(&p), Some(Some(r)));
        let s = Remove { reason: RemoveReason::Silent, ..r };
        assert_eq!(Remove::decode(&s.encode()), Some(Some(s)));
        assert_eq!(Remove::decode(&p[..p.len() - 1]), Some(None));
        let mut extra = p.to_vec();
        extra.push(0);
        assert_eq!(Remove::decode(&extra), Some(None));
        let d = Remove { reason: RemoveReason::Departed, ..r };
        assert_eq!(Remove::decode(&d.encode()), Some(Some(d)));
        let sp = Remove { reason: RemoveReason::Split, ..r };
        assert_eq!(Remove::decode(&sp.encode()), Some(Some(sp)));
        let mut bad = p.to_vec();
        *bad.last_mut().unwrap() = 4;
        assert_eq!(Remove::decode(&bad), Some(None));
        let mut v2 = p.to_vec();
        v2[REMOVE.len()] = 2;
        assert_eq!(Remove::decode(&v2), Some(None));
        assert_eq!(Remove::decode(&Admit::new(MemberKey([1; 32]), 0).encode()), None);
        assert_eq!(Admit::decode(&p), None);
    }

    #[test]
    fn the_table_s_entries_round_trip_and_a_malformed_one_decodes_as_malformed() {
        fn same<T: PartialEq + core::fmt::Debug>(
            all: Vec<T>,
            to: fn(&T) -> Bytes,
            from: fn(&[u8]) -> Option<Option<T>>,
        ) {
            for x in all {
                let p = to(&x);
                for n in 1..=p.len() {
                    // Cut inside the tag it is another entry; after it, a malformed one.
                    assert!(!matches!(from(&p[..p.len() - n]), Some(Some(_))), "{x:?} cut by {n}");
                }
                let long = [&p[..], &[0]].concat();
                assert_eq!(from(&long), Some(None), "{x:?} and one byte more");
                assert_eq!(from(&p), Some(Some(x)));
            }
        }
        let key = MemberKey([7; 32]);
        let own = Held { role: 40, own: Some(0) };
        let mut standings = Vec::new();
        for chosen in [None, Some(Held::GUEST), Some(own)] {
            for kept_out in [None, Some(KeptOut::No), Some(KeptOut::ForGood)] {
                for saved in [None, Some(false), Some(true)] {
                    let gives = chosen == Some(own);
                    standings.push(SetStanding { key, chosen, kept_out, saved, gives });
                }
            }
        }
        let nothing = standings.remove(0);
        assert_eq!(SetStanding::decode(&nothing.encode()), Some(None), "it decides nothing");
        same(standings, SetStanding::encode, SetStanding::decode);
        let reports = [Relation::Friend, Relation::Confidant].map(|relation| GovReport {
            key,
            relation,
            gives: relation == Relation::Friend,
        });
        same(reports.to_vec(), GovReport::encode, GovReport::decode);
        let stranger = GovReport { key, relation: Relation::Stranger, gives: false };
        assert_eq!(GovReport::decode(&stranger.encode()), Some(None), "nothing to report");
        let changes = vec![
            SetMatrix::Cell { row: Row::Stranger, role: 40 },
            SetMatrix::Rights { role: 40, rights: 3 },
            SetMatrix::Place { role: 40, place: 2 },
            SetMatrix::Name { role: 40, name: String::new() },
            SetMatrix::New { role: 40, name: "Bänkelsänger".into(), rights: 3 },
            SetMatrix::Drop { role: 40 },
            SetMatrix::StaysOpen { secs: 300 },
        ];
        same(changes, SetMatrix::encode, SetMatrix::decode);
        let long = SetMatrix::Name { role: 40, name: "ä".repeat(40) };
        let cut = SetMatrix::Name { role: 40, name: "ä".repeat(MAX_ROLE_NAME / 2) };
        assert_eq!(SetMatrix::decode(&long.encode()), Some(Some(cut)), "a long name is cut between letters");
        let request = BackRequest {
            line: LineId(Hash([3; 32])),
            tag: [1, 2, 3, 4],
            asked: MemberKey([8; 32]),
            since: Frame(900),
            until: Frame(1_500),
            sig: Signature([5; 64]),
        };
        same(vec![Return::of_member(key), Return { key, request: Some(request) }], Return::encode, Return::decode);
        let admits =
            [None, Some(Held::ADMIN), Some(own)].map(|held| Admit { held, ..Admit::by(key, Relation::Friend) });
        same(admits.to_vec(), Admit::encode, Admit::decode);
    }

    /// A player's own request is theirs alone, and names everything it is about: any part changed, it isn't signed.
    #[test]
    fn a_request_to_come_back_is_signed_as_a_whole() {
        use crate::entry::Signer;
        let keys = crate::test_util::TestKeys::new(3, 2);
        let mut q = BackRequest {
            line: LineId(Hash([3; 32])),
            tag: [1, 2, 3, 4],
            asked: keys.key(1),
            since: Frame(900),
            until: Frame(1_500),
            sig: Signature([0; 64]),
        };
        q.sig = keys.signer(0).sign(&q.signed_bytes(&keys.key(0)));
        assert!(q.verify(&keys.key(0), &keys));
        assert!(!q.verify(&keys.key(1), &keys), "another's");
        let changed = [
            BackRequest { line: LineId(Hash([4; 32])), ..q },
            BackRequest { tag: [0; 4], ..q },
            BackRequest { asked: keys.key(0), ..q },
            BackRequest { since: Frame(901), ..q },
            BackRequest { until: Frame(1_501), ..q },
        ];
        for c in changed {
            assert!(!c.verify(&keys.key(0), &keys), "{c:?}");
        }
    }

    #[test]
    fn the_state_follows_admits_and_leaves_and_round_trips() {
        let (a, b, c) = (MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32]));
        let g = GovState::genesis([(a, ROLE_ADMIN), (b, 3)]);
        assert!(!g.is_admin(&b));
        assert!(g.is_admin(&a) && !g.is_admin(&b));
        let next = g.next(&[(b, ROLE_ADMIN | 3), (c, 3)], &[a]);
        assert_eq!(next.roles().collect::<Vec<_>>(), vec![(b, ROLE_ADMIN | 3), (c, 3)]);
        assert_eq!(next.admins().collect::<Vec<_>>(), vec![b]);
        assert!(!next.is_admin(&c));
        assert_eq!(GovState::decode(&next.encode()), Some(next.clone()));
        assert_eq!(GovState::decode(&next.encode()[..10]), None);
    }
}
