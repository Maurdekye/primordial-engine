//! Re-solve step 4, L1: the id-free physics hash, by group (design d2 L1; API agreed with track R).
//!
//! Box3D's encoding by group (`box3d_rust::id_free`) keyed by object ids, joint keys and a shape's place on its body,
//! never by Box3D's ids or slots, so two worlds with the same content and different histories (insertion order, slot
//! reuse, a group stepped alone) hash alike. A group is an island or a non-static body with no island; statics and the
//! world's stepping state are the shared part. A player's state goes with its body's group, a joint's kind with its
//! joint.
//!
//! [`compose_physics_hash`] composes the shared digest and a list of group digests, so a replay of some groups plus
//! the untouched groups' digests from the same frame gives the root a full replay gives (the L1 property).
//!
//! The L1 property holds under the canonical rules only ([`PhysicsWorld::set_canonical_rules`]). Off them, the orders
//! the encoding treats as sets are history and decide results, so equal hashes need not mean equal futures. It doesn't
//! yet cover overflow constraints either (fork audit F1: the overflow colour's solve order is history until track P).
//!
//! A group's key (its least member) is not a stable identity: islands merge and split. Its members are hashed, and
//! nothing may address a group by a key taken at another frame.

use std::collections::BTreeMap;

use box3d_rust::id_free::{Class, EncodeError, Encoding, GroupRecords, Keys, encode, world_record};
use pe_core::ids::ObjectId;

use crate::error::PhysicsError;
use crate::world::PhysicsWorld;

/// A 32-byte BLAKE3 hash.
pub type Digest = [u8; 32];

/// One group's id-free digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupDigest {
    /// Its least member: its place in the composed list, not an identity across frames.
    pub key: ObjectId,
    /// Its members, sorted.
    pub members: Vec<ObjectId>,
    /// The hash of its members and records.
    pub hash: Digest,
}

const GROUP_CONTEXT: &str = "Primordial Engine 2026-11-29 pe-physics L1 group digest";
const SHARED_CONTEXT: &str = "Primordial Engine 2026-11-29 pe-physics L1 shared digest";
const PHYSICS_CONTEXT: &str = "Primordial Engine 2026-11-29 pe-physics L1 physics hash";

/// The key the static anchor (grabs with no `a`) gets: it has no object. Object ids are random 128-bit values, and the
/// encoder refuses a key two bodies share.
const ANCHOR_KEY: u128 = crate::world::ANCHOR.to_u128();

fn hash_records<'a>(
    context: &str,
    members: &[u128],
    records: impl ExactSizeIterator<Item = &'a Vec<u8>> + Clone,
) -> Digest {
    // The same bytes in one buffer and one update: BLAKE3 hashes a long input several chunks at a time (SIMD), and
    // many short updates one chunk at a time. The digest doesn't depend on how the input is split.
    let len = 16 + 16 * members.len() + records.clone().map(|r| 8 + r.len()).sum::<usize>();
    let mut bytes = Vec::with_capacity(len);
    bytes.extend_from_slice(&(members.len() as u64).to_le_bytes());
    for m in members {
        bytes.extend_from_slice(&m.to_le_bytes());
    }
    bytes.extend_from_slice(&(records.len() as u64).to_le_bytes());
    for r in records {
        bytes.extend_from_slice(&(r.len() as u64).to_le_bytes());
        bytes.extend_from_slice(r);
    }
    let mut h = blake3::Hasher::new_derive_key(context);
    h.update(&bytes);
    *h.finalize().as_bytes()
}

fn digest_of(g: &GroupRecords) -> GroupDigest {
    GroupDigest {
        key: ObjectId::from_u128(g.members[0]),
        members: g.members.iter().map(|&m| ObjectId::from_u128(m)).collect(),
        hash: hash_records(GROUP_CONTEXT, &g.members, g.records.iter()),
    }
}

/// The digests of the groups a saved group's members are in, by key, from its image alone: on any thread, with no world.
pub(crate) fn digests_of_group(group: &crate::group::BodyGroup) -> Vec<GroupDigest> {
    group.records().iter().map(digest_of).collect()
}

/// [`PhysicsWorld::shared_digest`] from the static bodies' records and the world's own ([`world_record`]).
pub(crate) fn shared_digest_of<'a>(statics: impl Iterator<Item = &'a Vec<u8>>, world: &'a Vec<u8>) -> Digest {
    let mut records: Vec<&Vec<u8>> = statics.collect();
    records.sort_unstable();
    debug_assert!(records.last().is_none_or(|r| *r < world), "the world's record is the last");
    records.push(world);
    hash_records(SHARED_CONTEXT, &[], records.into_iter())
}

/// The domain's physics hash from its shared digest and its groups' digests, in key order (the order
/// [`PhysicsWorld::group_digests`] gives). Refuses a list out of order or with a repeated key.
pub fn compose_physics_hash(shared: &Digest, groups: &[GroupDigest]) -> Option<Digest> {
    if groups.windows(2).any(|w| w[0].key >= w[1].key) {
        return None;
    }
    let mut h = blake3::Hasher::new_derive_key(PHYSICS_CONTEXT);
    h.update(shared);
    h.update(&(groups.len() as u64).to_le_bytes());
    for g in groups {
        h.update(&g.key.to_u128().to_le_bytes());
        h.update(&g.hash);
    }
    Some(*h.finalize().as_bytes())
}

impl PhysicsWorld {
    /// The world's own record of the shared part, for a grouped image. `None` off the canonical rules.
    pub(crate) fn world_part(&self) -> Option<Vec<u8>> {
        self.world.canonical_contact_order.then(|| world_record(&self.world))
    }

    /// Box3D's id-free encoding of this world, keyed by objects, with `drop`'s classes left out (a red control's; empty
    /// for the real one). Refused while poisoned, or if a body has no object (a fault).
    pub(crate) fn id_free_encoding(&self, drop: &[Class]) -> Result<Encoding, PhysicsError> {
        self.usable()?;
        self.with_keys(|world, keys| encode(world, keys, drop)).map_err(|e| match e {
            EncodeError::BodyKey { .. } => PhysicsError::BadImage("id-free: a body without its own object"),
            EncodeError::SleepingSet { .. } => PhysicsError::BadImage("id-free: a sleeping set without one island"),
            EncodeError::JointSim { .. } => {
                PhysicsError::BadImage("id-free: a joint whose sim isn't where its set says")
            }
        })
    }

    /// `f` with this world and the keys its encoding gives bodies and joints.
    fn with_keys<T>(&self, f: impl FnOnce(&box3d_rust::world::World, &Keys<'_>) -> T) -> T {
        let anchor = self.anchor.map(|b| b.index1 - 1);
        let body = |b: i32| match self.objects.get(&(b + 1)) {
            Some(o) => o.to_u128(),
            None if Some(b) == anchor => ANCHOR_KEY,
            None => 0,
        };
        let body_extra = |b: i32| {
            (self.objects.get(&(b + 1)).and_then(|o| self.players.get(o))).map_or_else(Vec::new, |p| p.bytes().to_vec())
        };
        let joints: BTreeMap<i32, (u64, u8)> =
            self.joints.iter().map(|(k, j)| (j.id.index1 - 1, (k.0, j.kind as u8))).collect();
        let joint = |j: i32| joints.get(&j).map_or((0, Vec::new()), |&(k, kind)| (k, vec![kind]));
        f(&self.world, &Keys { body: &body, body_extra: &body_extra, joint: &joint })
    }

    /// What the id-free encoding masks, fingerprinted by kind (slots, pool ids, order): L1's shadow names which differ
    /// where two worlds' check hashes differ but their `physics_hash`es don't (d2 L1 (d)). Diagnostic only.
    pub fn masked_prints(&self) -> Result<box3d_rust::id_free::MaskedPrints, PhysicsError> {
        self.usable()?;
        let anchor = self.anchor.map(|b| b.index1 - 1);
        let body = |b: i32| match self.objects.get(&(b + 1)) {
            Some(o) => o.to_u128(),
            None if Some(b) == anchor => ANCHOR_KEY,
            // Unreachable while every body but the anchor is bound (the encoder refuses one that isn't); were two such
            // bodies to swap slots, their slot prints would match.
            None => 0,
        };
        let (none, joint) = (|_: i32| Vec::new(), |_: i32| (0, Vec::new()));
        Ok(box3d_rust::id_free::masked_prints(&self.world, &Keys { body: &body, body_extra: &none, joint: &joint }))
    }

    /// Every group's id-free digest at this frame, in key order. O(world).
    pub fn group_digests(&self) -> Result<Vec<GroupDigest>, PhysicsError> {
        self.not_parked()?;
        Ok(Self::digests_of(&self.id_free_encoding(&[])?).0)
    }

    /// [`Self::physics_hash`] with what it composes, its shared digest and its groups' digests in key order, from one
    /// encoding: the live root keeps the groups for L4's masked roots (re-solve step 4, L4 piece 4).
    pub fn physics_hash_and_groups(&self) -> Result<(Digest, Digest, Vec<GroupDigest>), PhysicsError> {
        self.not_parked()?;
        let (groups, shared) = Self::digests_of(&self.id_free_encoding(&[])?);
        let hash = compose_physics_hash(&shared, &groups).expect("the encoder's groups are in key order");
        Ok((hash, shared, groups))
    }

    /// While bodies are parked (L4's masked chase): the shared digest and the digests of the groups with no parked
    /// member, in key order. A parked body's state is out of its place, so a group holding one is left out; a closed
    /// keep set never shares a group with a parked body (a debug check). The masked root composes these with the
    /// replaced history's digests of the parked groups at the same frame ([`compose_physics_hash`]). Works unparked
    /// too (every group).
    pub fn unparked_digests(&self) -> Result<(Digest, Vec<GroupDigest>), PhysicsError> {
        let (mut groups, shared) = Self::digests_of(&self.id_free_encoding(&[])?);
        if self.world.park.is_some() {
            groups.retain(|g| {
                let parked = g.members.iter().filter(|&&m| self.is_parked(m)).count();
                debug_assert!(parked == 0 || parked == g.members.len(), "a group straddles the park: {:?}", g.members);
                parked == 0
            });
        }
        Ok((shared, groups))
    }

    /// The digest of what no group owns: static bodies and their shapes, joints between statics, and the world's
    /// settings and stepping state.
    pub fn shared_digest(&self) -> Result<Digest, PhysicsError> {
        Ok(Self::digests_of(&self.id_free_encoding(&[])?).1)
    }

    /// The domain's id-free physics hash: [`compose_physics_hash`] of [`Self::shared_digest`] and
    /// [`Self::group_digests`].
    pub fn physics_hash(&self) -> Result<Digest, PhysicsError> {
        self.not_parked()?;
        self.physics_hash_without(&[])
    }

    /// The shared part's records (a diagnostic for L4's masked root): static bodies, their shapes, joints between
    /// statics, the world record. Each starts with its class byte.
    #[doc(hidden)]
    pub fn shared_records(&self) -> Result<Vec<Vec<u8>>, PhysicsError> {
        Ok(self.id_free_encoding(&[])?.shared)
    }

    /// [`Self::physics_hash`] with `drop`'s record classes left out: for the L1 property test's red controls only.
    #[doc(hidden)]
    pub fn physics_hash_without(&self, drop: &[Class]) -> Result<Digest, PhysicsError> {
        let (groups, shared) = Self::digests_of(&self.id_free_encoding(drop)?);
        Ok(compose_physics_hash(&shared, &groups).expect("the encoder's groups are in key order"))
    }

    fn digests_of(e: &Encoding) -> (Vec<GroupDigest>, Digest) {
        (e.groups.iter().map(digest_of).collect(), hash_records(SHARED_CONTEXT, &[], e.shared.iter()))
    }
}
