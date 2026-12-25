//! World images: the physics part of a rollback snapshot (6.1), and transfers: the physics
//! part of a state transfer to a joining peer (9.5).
//!
//! * A [`WorldImage`] is Box3D's own world serialization plus the engine's binding and joint
//!   tables. Geometry (hulls, meshes) is not repeated in every image: it is interned once in a
//!   registry that only grows, and images refer to it by index. A world built from another's image
//!   ([`PhysicsWorld::from_image_with`]) shares that registry, so an image of one restores into the
//!   other (a re-run's copy takes the live world's place this way). Images of unrelated worlds don't mix. They are trusted local data: the only way to
//!   get one is [`PhysicsWorld::save_image`], and they are never read from bytes (outside the
//!   `raw` test feature).
//! * A [`Transfer`] is an image saved against a fresh registry, with exactly the geometry it
//!   uses, in shape order. Its bytes depend only on the physics state as Box3D holds it, slots
//!   included, not on the world's save history or the build profile, so [`Transfer::check_hash`]
//!   is the same on every peer holding that state in the same slots ([`PhysicsWorld::check_hash`]).
//!   Equal states can sit in other slots (a grouped keyframe reassembled, L3), so peers name a
//!   state by the id-free [`PhysicsWorld::physics_hash`] (L1) and a joiner checks a transfer
//!   against that ([`PhysicsWorld::from_transfer_hashed`]). A joiner restores a transfer only
//!   when its hash matches the confirmed one (design 9.1): the bytes come from an untrusted
//!   donor, and Box3D cannot check that every index in them is consistent. The check hash is
//!   BLAKE3 over all of the bytes, so a donor cannot find other bytes with the confirmed hash;
//!   the restored world must also save back to exactly the transfer's bytes.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use box3d_rust::body::{body_get_motion_locks, body_get_type, body_is_valid};
use box3d_rust::id::{BodyId, JointId};
use box3d_rust::joint::{joint_get_type, joint_is_valid};
use box3d_rust::recording::{
    GeometryKind, GeometryRegistry, RecBuffer, RegistrySlot, SNAP_FLAG_VALIDATION, deserialize_into_shell,
    image_world_settings, serialize_world, world_settings,
};
use box3d_rust::types::BodyType;
use box3d_rust::world::World;
use pe_core::ids::ObjectId;

use crate::config::PhysicsConfig;
use crate::error::PhysicsError;
use crate::player::PlayerState;
use crate::world::{JointEntry, JointKey, JointKind, PhysicsWorld};

/// One geometry blob of a family's list.
#[derive(Debug)]
struct Blob {
    kind: GeometryKind,
    hash: u64,
    bytes: Vec<u8>,
}

/// The geometry list the worlds of one family intern into: a world and those built from its images. It only grows, so an
/// index means the same blob in each of them for good.
type Family = Arc<Mutex<Vec<Arc<Blob>>>>;

/// A world's own copy of its family's geometry registry, a prefix of the family's list, and the reader slots built from
/// it. Saving interns into the copy, so no save waits for another world's; new blobs are then put in the list
/// ([`Self::publish`]).
pub(crate) struct ImageRegistry {
    registry: GeometryRegistry,
    slots: Vec<RegistrySlot>,
    /// Which registry this is, unique in the process and one for a family (review CMP-1). Images carry it, because
    /// their geometry indices mean something only in the registry they were saved against.
    /// Never hashed or stepped, so it may differ between peers.
    id: u64,
    family: Family,
}

/// The next registry id. Ids are compared, never ordered or hashed.
static NEXT_REGISTRY_ID: AtomicU64 = AtomicU64::new(1);

impl Default for ImageRegistry {
    fn default() -> Self {
        ImageRegistry::new(GeometryRegistry::new())
    }
}

impl ImageRegistry {
    /// A new family's first, with `registry`'s blobs.
    fn new(registry: GeometryRegistry) -> Self {
        let id = NEXT_REGISTRY_ID.fetch_add(1, Ordering::Relaxed);
        let mut new = ImageRegistry { slots: registry.to_slots(), registry, id, family: Family::default() };
        new.publish(0);
        new
    }

    /// The registry of a world built from another's image: of the same family.
    fn of(snapshot: &RegistrySnapshot) -> Self {
        let mut new = ImageRegistry {
            registry: GeometryRegistry::new(),
            slots: Vec::new(),
            id: snapshot.id,
            family: snapshot.family.clone(),
        };
        new.catch_up();
        new
    }

    /// Takes in the blobs the family's other worlds have added.
    fn catch_up(&mut self) {
        let from = self.registry.entries.len();
        let new: Vec<Arc<Blob>> = blobs(&self.family)[from..].to_vec();
        for b in new {
            self.registry.append(b.kind, b.hash, b.bytes.clone());
        }
    }

    /// Puts the blobs a save interned past the first `from` in the family's list. False, with nothing changed there, when
    /// another world added some since [`Self::catch_up`], so the indices the save wrote are taken.
    fn publish(&mut self, from: usize) -> bool {
        let new = &self.registry.entries[from..];
        if new.is_empty() {
            return true;
        }
        let mut list = blobs(&self.family);
        if list.len() != from {
            return false;
        }
        list.extend(new.iter().map(|e| Arc::new(Blob { kind: e.kind, hash: e.content_hash, bytes: e.bytes.clone() })));
        true
    }

    /// Back to the first `n` blobs, for a save that lost its indices to another world's.
    fn keep(&mut self, n: usize) {
        let mut kept = GeometryRegistry::new();
        for e in std::mem::take(&mut self.registry.entries).into_iter().take(n) {
            kept.append(e.kind, e.content_hash, e.bytes);
        }
        self.registry = kept;
    }

    fn refresh_slots(&mut self) {
        self.catch_up();
        // The list only grows, and a slot is made once its blob is in the family's list, so the slots there are stay right.
        self.slots.extend(self.registry.slots_from(self.slots.len()));
    }
}

/// The family's list, also after a thread panicked holding it: each push is whole.
fn blobs(family: &Family) -> MutexGuard<'_, Vec<Arc<Blob>>> {
    family.lock().unwrap_or_else(|e| e.into_inner())
}

/// A world's geometry registry, by pointer (v0.1.3 part (1), P3): with it, another thread builds a new world from an
/// image this world saved ([`PhysicsWorld::from_image_with`]), as an off-loop re-run does from a kept keyframe, with
/// nothing serialized or copied on the live thread. The registry only grows until [`PhysicsWorld::compact_images`], so it
/// covers every geometry index of every image saved against it; a compaction gives the world another registry, and this
/// one no longer matches.
#[derive(Clone, Debug)]
pub struct RegistrySnapshot {
    id: u64,
    family: Family,
}

impl RegistrySnapshot {
    /// How many geometry blobs it holds now.
    pub fn len(&self) -> usize {
        blobs(&self.family).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Their bytes in all.
    pub fn bytes(&self) -> usize {
        blobs(&self.family).iter().map(|b| b.bytes.len()).sum()
    }
}

/// The physics state of one world at one instant. Two images are equal when their state is ([`PartialEq`] leaves out
/// `statics_gen`, a tag of the saving world's, not state).
#[derive(Clone, Debug)]
pub struct WorldImage {
    world: Vec<u8>,
    bodies: Vec<(ObjectId, BodyId)>,
    joints: Vec<(JointKey, JointId, JointKind)>,
    anchor: Option<BodyId>,
    /// The players' states ([`PhysicsWorld::move_player`]), by object, as their canonical bytes (so images compare
    /// by bits).
    players: Vec<(ObjectId, [u8; PlayerState::BYTES])>,
    /// The registry its geometry indices refer to (`None`: read from bytes under feature `raw`,
    /// or part of a transfer, which carries its own geometry). Not part of the bytes.
    registry: Option<u64>,
    /// The saving world's statics generation then (`PhysicsWorld::statics_gen`), which a world restoring the image
    /// takes as its own, so a grouped image saved under it still reassembles after a restore (L3's ring); 0 for an
    /// image decoded from bytes, which nothing tags (the world takes a fresh one). Not part of the bytes.
    statics_gen: u64,
    /// The coupling log as it was when this world saved the image as a whole keyframe, when on (L4's (a)): a restore
    /// of it puts the log back instead of seeding it. `None` for any other save. Not part of the bytes, nor of
    /// equality.
    pub(crate) couplings: Option<std::sync::Arc<crate::coupling::CouplingState>>,
    /// The lists of whom each object waits for ([`crate::Wait`]), when on. Not part of the bytes, nor of equality. Boxed:
    /// an image is moved about by value.
    pub(crate) waits: Option<Box<crate::waits::WaitState>>,
    /// The saving world's keyframe-sharing bookkeeping then (E10's write marks, [`crate::grouped::Marks`]), put back
    /// by a restore in that world; `None` for a transfer's image. Not part of the bytes, not compared.
    marks: Option<std::sync::Arc<crate::grouped::Marks>>,
}

impl PartialEq for WorldImage {
    fn eq(&self, other: &Self) -> bool {
        (&self.world, &self.bodies, &self.joints, self.anchor, &self.players, self.registry)
            == (&other.world, &other.bodies, &other.joints, other.anchor, &other.players, other.registry)
    }
}

impl Eq for WorldImage {}

/// The full-state check hash (design 9.1) of a world: BLAKE3 (pure Rust, D16) of its
/// [`Transfer`] bytes, keyed for this use. Cryptographic, so a matching hash means matching
/// bytes even when the bytes come from a hostile peer (review P22R-1). XXH64 is enough to
/// detect divergence between honest peers ([`PhysicsWorld::state_hash`]) but not this.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CheckHash(pub [u8; 32]);

/// BLAKE3 key-derivation context, so the hash cannot be confused with another BLAKE3 use.
const CHECK_HASH_CONTEXT: &str = "Primordial Engine 2026-10-31 pe-physics transfer check hash";

impl CheckHash {
    /// The check hash of `transfer_bytes` ([`Transfer::to_bytes`]).
    pub fn of(transfer_bytes: &[u8]) -> CheckHash {
        let mut h = blake3::Hasher::new_derive_key(CHECK_HASH_CONTEXT);
        h.update(transfer_bytes);
        CheckHash(*h.finalize().as_bytes())
    }
}

impl std::fmt::Display for CheckHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl std::fmt::Debug for CheckHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CheckHash({self})")
    }
}

/// The physics state of a world for a joining peer: an image and the geometry it uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    geometry: Vec<(u8, Vec<u8>)>,
    image: WorldImage,
}

const IMAGE_MAGIC: u32 = 0x5045_5049; // "PEPI"
// 3: 16-byte object ids (world-model.md 2.1). 4: the players' states (`PhysicsWorld::move_player`). Images never
// outlive a build: the hit-event flag every shape carries since the hit events is a rule of the physics version,
// not of this format, so an image from before it would restore with its shapes' flags off (@design-reviewer's L2).
const IMAGE_VERSION: u32 = 4;
const TRANSFER_MAGIC: u32 = 0x5045_5054; // "PEPT"
const TRANSFER_VERSION: u32 = 2; // 2: 16-byte object ids
/// Offset of the flags word in Box3D's world bytes (after magic, version, layout hash).
const SNAP_FLAGS_OFFSET: usize = 12;

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_body(out: &mut Vec<u8>, b: BodyId) {
    put_u32(out, b.index1 as u32);
    out.extend_from_slice(&b.world0.to_le_bytes());
    out.extend_from_slice(&b.generation.to_le_bytes());
}

struct Reader<'a> {
    data: &'a [u8],
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], PhysicsError> {
        if self.data.len() < n {
            return Err(PhysicsError::BadImage("truncated"));
        }
        let (head, rest) = self.data.split_at(n);
        self.data = rest;
        Ok(head)
    }
    fn u8(&mut self) -> Result<u8, PhysicsError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, PhysicsError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, PhysicsError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, PhysicsError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    /// A byte length that fits in what is left.
    fn len(&mut self) -> Result<usize, PhysicsError> {
        let n = self.u32()? as usize;
        if n > self.data.len() {
            return Err(PhysicsError::BadImage("length beyond the end"));
        }
        Ok(n)
    }
    /// An element count whose elements, at `min_bytes` each, fit in what is left.
    fn count(&mut self, min_bytes: usize) -> Result<usize, PhysicsError> {
        let n = self.u32()? as usize;
        if n > self.data.len() / min_bytes {
            return Err(PhysicsError::BadImage("count beyond the end"));
        }
        Ok(n)
    }
    fn body(&mut self) -> Result<BodyId, PhysicsError> {
        Ok(BodyId { index1: self.u32()? as i32, world0: self.u16()?, generation: self.u16()? })
    }
    fn end(&self) -> Result<(), PhysicsError> {
        if self.data.is_empty() { Ok(()) } else { Err(PhysicsError::BadImage("trailing bytes")) }
    }
}

impl WorldImage {
    /// Drops the keyframe-sharing bookkeeping this image carries ([`crate::grouped::Marks`]): a restore of it then
    /// marks every body written, as a transfer's does. For an image held past the saving world's scratch-and-back
    /// (a held root, a kept snapshot, a first key): the marks pin the group images they refer to, which a held image
    /// would keep alive after the ring dropped them, uncounted (@design-reviewer's Low on ring-marks).
    pub fn forget_marks(&mut self) {
        self.marks = None;
    }

    /// Whether it still carries that bookkeeping (a test's read).
    #[doc(hidden)]
    pub fn has_marks(&self) -> bool {
        self.marks.is_some()
    }

    /// Box3D's world bytes (the part the spikes hash).
    pub fn world_bytes(&self) -> &[u8] {
        &self.world
    }

    /// The statics generation it was saved under (0 if decoded from bytes): a tag of the saving process's, never in
    /// its bytes or any hash ([`crate::grouped`]'s bases).
    pub(crate) fn statics_gen(&self) -> u64 {
        self.statics_gen
    }

    /// Canonical little-endian bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.world.len() + 16 * self.bodies.len() + 17 * self.joints.len() + 32);
        put_u32(&mut out, IMAGE_MAGIC);
        put_u32(&mut out, IMAGE_VERSION);
        put_u32(&mut out, self.world.len() as u32);
        out.extend_from_slice(&self.world);
        put_u32(&mut out, self.bodies.len() as u32);
        for &(id, body) in &self.bodies {
            out.extend_from_slice(&id.to_u128().to_le_bytes());
            put_body(&mut out, body);
        }
        put_u32(&mut out, self.joints.len() as u32);
        for &(key, joint, kind) in &self.joints {
            out.extend_from_slice(&key.0.to_le_bytes());
            put_u32(&mut out, joint.index1 as u32);
            out.extend_from_slice(&joint.world0.to_le_bytes());
            out.extend_from_slice(&joint.generation.to_le_bytes());
            out.push(kind as u8);
        }
        match self.anchor {
            Some(b) => {
                out.push(1);
                put_body(&mut out, b);
            }
            None => out.push(0),
        }
        put_u32(&mut out, self.players.len() as u32);
        for (id, state) in &self.players {
            out.extend_from_slice(&id.to_u128().to_le_bytes());
            out.extend_from_slice(state);
        }
        out
    }

    /// Parse [`Self::to_bytes`], for tests and tools only (feature `raw`): images are local
    /// data, and a restored image is not hash-checked (review P22R-5). Checks the framing and
    /// the table invariants (see [`Self::check_tables`]); Box3D's world bytes are only checked
    /// when restored, and only for being readable.
    #[cfg(feature = "raw")]
    pub fn from_bytes(data: &[u8]) -> Result<WorldImage, PhysicsError> {
        let mut r = Reader { data };
        let image = WorldImage::read(&mut r)?;
        r.end()?;
        Ok(image)
    }

    fn read(r: &mut Reader) -> Result<WorldImage, PhysicsError> {
        if r.u32()? != IMAGE_MAGIC || r.u32()? != IMAGE_VERSION {
            return Err(PhysicsError::BadImage("not a pe-physics image of this version"));
        }
        let n = r.len()?;
        let world = r.take(n)?.to_vec();
        let count = r.count(24)?;
        let mut bodies = Vec::with_capacity(count);
        for _ in 0..count {
            let id = ObjectId::from_u128(u128::from_le_bytes(r.take(16)?.try_into().unwrap()));
            bodies.push((id, r.body()?));
        }
        let count = r.count(17)?;
        let mut joints = Vec::with_capacity(count);
        for _ in 0..count {
            let key = JointKey(r.u64()?);
            let joint = JointId { index1: r.u32()? as i32, world0: r.u16()?, generation: r.u16()? };
            let kind = JointKind::from_u8(r.u8()?).ok_or(PhysicsError::BadImage("unknown joint kind"))?;
            joints.push((key, joint, kind));
        }
        let anchor = match r.u8()? {
            0 => None,
            1 => Some(r.body()?),
            _ => return Err(PhysicsError::BadImage("bad anchor flag")),
        };
        let count = r.count(16 + PlayerState::BYTES)?;
        let mut players = Vec::with_capacity(count);
        for _ in 0..count {
            let id = ObjectId::from_u128(u128::from_le_bytes(r.take(16)?.try_into().unwrap()));
            let bytes = r.take(PlayerState::BYTES)?;
            PlayerState::take(bytes).ok_or(PhysicsError::BadImage("a player's state no move can leave"))?;
            players.push((id, bytes.try_into().unwrap()));
        }
        let image = WorldImage {
            world,
            bodies,
            joints,
            anchor,
            players,
            registry: None,
            statics_gen: 0,
            couplings: None,
            waits: None,
            marks: None,
        };
        image.check_tables()?;
        Ok(image)
    }

    /// The table invariants: object ids and joint keys sorted and unique, no `NONE` object, no
    /// two objects or joints sharing a Box3D id, the anchor not a bound body, and every id in
    /// world 0 (the only Box3D world id the fork uses).
    fn check_tables(&self) -> Result<(), PhysicsError> {
        let bad = |why| Err(PhysicsError::BadImage(why));
        if self.bodies.iter().any(|(id, _)| id.is_none()) || !self.bodies.windows(2).all(|w| w[0].0 < w[1].0) {
            return bad("object ids not sorted and unique");
        }
        if !self.joints.windows(2).all(|w| w[0].0 < w[1].0) {
            return bad("joint keys not sorted and unique");
        }
        let mut body_ids = BTreeSet::new();
        for &(_, b) in &self.bodies {
            if b.world0 != 0 || !body_ids.insert(b.index1) {
                return bad("body ids repeated or not in world 0");
            }
        }
        if self.anchor.is_some_and(|a| a.world0 != 0 || body_ids.contains(&a.index1)) {
            return bad("anchor is a bound body or not in world 0");
        }
        let mut joint_ids = BTreeSet::new();
        for &(_, j, _) in &self.joints {
            if j.world0 != 0 || !joint_ids.insert(j.index1) {
                return bad("joint ids repeated or not in world 0");
            }
        }
        if !self.players.windows(2).all(|w| w[0].0 < w[1].0) {
            return bad("player ids not sorted and unique");
        }
        if !self.players.iter().all(|(id, _)| self.bodies.binary_search_by_key(id, |&(b, _)| b).is_ok()) {
            return bad("a player has no body");
        }
        Ok(())
    }
}

fn put_geometry(out: &mut Vec<u8>, geometry: &[(u8, Vec<u8>)]) {
    put_u32(out, geometry.len() as u32);
    for (kind, bytes) in geometry {
        out.push(*kind);
        put_u32(out, bytes.len() as u32);
        out.extend_from_slice(bytes);
    }
}

fn kind_of(kind: u8) -> Option<GeometryKind> {
    Some(match kind {
        0 => GeometryKind::Hull,
        1 => GeometryKind::Mesh,
        2 => GeometryKind::HeightField,
        3 => GeometryKind::Compound,
        _ => return None,
    })
}

impl Transfer {
    /// Canonical little-endian bytes: what [`Self::check_hash`] hashes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_u32(&mut out, TRANSFER_MAGIC);
        put_u32(&mut out, TRANSFER_VERSION);
        put_geometry(&mut out, &self.geometry);
        out.extend_from_slice(&self.image.to_bytes());
        out
    }

    /// Parse [`Self::to_bytes`], checking the framing and the image's tables. `to_bytes` of the
    /// result gives `data` back exactly.
    pub fn from_bytes(data: &[u8]) -> Result<Transfer, PhysicsError> {
        let mut r = Reader { data };
        if r.u32()? != TRANSFER_MAGIC || r.u32()? != TRANSFER_VERSION {
            return Err(PhysicsError::BadImage("not a pe-physics transfer of this version"));
        }
        let count = r.count(5)?;
        let mut geometry = Vec::with_capacity(count);
        for _ in 0..count {
            let kind = r.u8()?;
            kind_of(kind).ok_or(PhysicsError::BadImage("unknown geometry kind"))?;
            let n = r.len()?;
            geometry.push((kind, r.take(n)?.to_vec()));
        }
        let image = WorldImage::read(&mut r)?;
        r.end()?;
        Ok(Transfer { geometry, image })
    }

    /// [`CheckHash::of`] [`Self::to_bytes`]: the full-state check hash (design 9.1). Equal on
    /// every peer with the same physics state, whatever its save history or build profile.
    pub fn check_hash(&self) -> CheckHash {
        CheckHash::of(&self.to_bytes())
    }

    /// Its geometry as a registry, in its order.
    fn registry(&self) -> GeometryRegistry {
        let mut registry = GeometryRegistry::new();
        for (kind, bytes) in &self.geometry {
            let h = box3d_rust::core::hash64_non_zero(bytes);
            registry.append(kind_of(*kind).expect("checked by from_bytes"), h, bytes.clone());
        }
        registry
    }

    /// The number of geometry blobs it carries.
    pub fn geometry_count(&self) -> usize {
        self.geometry.len()
    }
}

impl PhysicsWorld {
    /// Save the physics state for rollback. Images of one world, and of the worlds built from them, share its geometry
    /// registry.
    /// Refused while poisoned: a half-restored world must not enter the ring (review P22R-4).
    pub fn save_image(&mut self) -> Result<WorldImage, PhysicsError> {
        self.usable()?;
        self.not_parked()?;
        self.none_stands()?;
        loop {
            self.images.catch_up();
            let known = self.images.registry.entries.len();
            let mut buf = RecBuffer::new();
            crate::count::walk();
            serialize_world(&self.world, &mut buf, &mut self.images.registry);
            if self.images.publish(known) {
                return Ok(self.image_with(buf.data, Some(self.images.id)));
            }
            // Another world of the family added a shape of its own meanwhile: save again, after it.
            self.images.keep(known);
        }
    }

    fn image_with(&self, world: Vec<u8>, registry: Option<u64>) -> WorldImage {
        WorldImage {
            world,
            bodies: self.bodies.iter().map(|(&id, &b)| (id, b)).collect(),
            joints: self.joints.iter().map(|(&k, j)| (k, j.id, j.kind)).collect(),
            anchor: self.anchor,
            players: self.players.iter().map(|(&id, state)| (id, state.bytes())).collect(),
            registry,
            // A transfer's image (no registry) is another world's to restore, here or on another machine: untagged,
            // as its bytes decoded would be (@engine-architect's rule (b) on L3).
            statics_gen: if registry.is_some() { self.statics_gen } else { 0 },
            couplings: None,
            waits: self.waits.as_ref().map(|w| Box::new(w.now.clone())),
            marks: registry.is_some().then(|| {
                std::sync::Arc::new(crate::grouped::Marks {
                    world: self.world_gen,
                    written: self.written.clone(),
                    refs: self.marks_ref.clone(),
                    slept: self.world.solver_sets.iter().map(|s| s.slept_at).collect(),
                })
            }),
        }
    }

    /// Restore an image saved from this world, or from one built from an image of it: local rollback only. Images are trusted, so nothing here is hash-checked;
    /// state from another peer arrives as a [`Transfer`]. Box3D's world value is overwritten in
    /// place, so the worker threads and the configuration stay. An image whose settings differ
    /// from this world's is refused before anything is written, and so is one saved against
    /// another registry: an unrelated world's, or this world's before [`Self::compact_images`]
    /// (review CMP-1; its geometry indices would name other blobs). If Box3D refuses the bytes
    /// after it has started writing, the world is poisoned ([`PhysicsError::Poisoned`]) until a
    /// good image is restored (the one call a poisoned world accepts).
    pub fn restore_image(&mut self, image: &WorldImage) -> Result<(), PhysicsError> {
        if self.world.locked {
            return Err(PhysicsError::Locked);
        }
        self.not_parked()?;
        if image.registry.is_some_and(|r| r != self.images.id) {
            return Err(PhysicsError::BadImage(
                "image saved against another geometry registry (another world's, or before compact_images)",
            ));
        }
        self.restore_through(image, None)
    }

    /// A transfer's state, restored into this world in place (v0.1.3 part (1), P4's swap: a re-run copy's state
    /// installed in the live world, which keeps its registry, so every image it saved before still restores). It is
    /// [`Self::restore_image`]'s restore through slots built from the transfer's own blobs, in its order: Box3D's world
    /// bytes name geometry by its index in the slots they are read with, and a transfer's indices are into its own list
    /// (@physics-2, @vdw-physics). This world's registry is left as it is; the next [`Self::save_image`] interns the
    /// restored shapes' geometry by content, reusing what it holds and appending the rest. Settings that differ refuse
    /// it before anything is written. What no image or transfer holds (contact caps, the couplings log, players' ground
    /// reports) stays this world's: the caller sets it. It trusts its transfer, as an image is trusted: no check hash
    /// and no save-back check, since it is this machine's own copy's. A peer's state still arrives only through
    /// [`Self::from_transfer`], which checks the confirmed hash (@physics-2, @vdw-physics).
    pub fn restore_transfer(&mut self, transfer: &Transfer) -> Result<(), PhysicsError> {
        if self.world.locked {
            return Err(PhysicsError::Locked);
        }
        let mut slots = transfer.registry().to_slots();
        self.restore_through(&transfer.image, Some(&mut slots))
    }

    /// The restore [`Self::restore_image`] and [`Self::restore_transfer`] share: settings first, then the world bytes
    /// through `slots` (this world's own when `None`), the tables, and the canonical keys, the world poisoned in
    /// between.
    fn restore_through(&mut self, image: &WorldImage, slots: Option<&mut [RegistrySlot]>) -> Result<(), PhysicsError> {
        // The coupling log stays out of the restore (L4's (a)): Box3D rebuilding contacts would write it for nothing.
        // Then the image's own saved log goes back; a transfer's image is another world's, with none.
        let own = slots.is_none();
        let log = box3d_rust::coupling::take_coupling_log(&mut self.world);
        let restored = self.restore_through_logless(image, slots);
        self.after_restore(log, restored.is_ok(), image.couplings.as_ref().filter(|_| own));
        if restored.is_ok() {
            self.restart_moves();
            self.put_waits(image.waits.as_deref());
        }
        restored
    }

    fn restore_through_logless(
        &mut self,
        image: &WorldImage,
        slots: Option<&mut [RegistrySlot]>,
    ) -> Result<(), PhysicsError> {
        check_settings(&self.world, image)?;
        let slots = match slots {
            Some(s) => s,
            None => {
                self.images.refresh_slots();
                &mut self.images.slots[..]
            }
        };
        self.poisoned = true;
        restore_into(&mut self.world, slots, image)?;
        self.set_tables(image)?;
        // The image holds no canonical shape keys (they are a function of the objects, which it does hold), and the
        // restore zeroed them: under the canonical rules, key the restored shapes again.
        if self.world.canonical_contact_order {
            self.set_canonical_keys();
        }
        self.poisoned = false;
        Ok(())
    }

    /// How many geometry blobs this world's image registry holds. It only grows as images are
    /// saved (each hull a body ever had stays interned) until [`Self::compact_images`].
    pub fn registry_len(&self) -> usize {
        self.images.registry.entries.len()
    }

    /// Rebuild the image registry from the images still kept, so that geometry only rolled-back
    /// or destroyed state used is dropped (review P22-12; with P2-3's keyframe ring).
    ///
    /// Each kept image is restored and saved again against a fresh registry, in the order given;
    /// then the live state is restored and saved into it too, so later saves intern into the new
    /// registry. Afterwards every kept image restores exactly as before and the live world is in
    /// the state it was in. Registry indices appear only in images, never in what is hashed or
    /// stepped, so compacting at any frame is invisible to the simulation: `state_hash` and
    /// `check_hash` do not move.
    ///
    /// Every image saved before the call and not passed in `kept` becomes unusable: restoring
    /// it is refused, with nothing written (review CMP-1). Nothing changes if a kept image is
    /// refused (another world's or registry's, or other settings): the live state is restored
    /// and the error returned. If even that restore fails, the world is poisoned, as with
    /// [`Self::restore_image`]. Refused while stepping or poisoned.
    ///
    /// Cost: one restore and one save per kept image, and two of each for the live state. When
    /// to compact is the caller's choice; [`Self::registry_len`] tells how far the registry has
    /// grown. A frame where no re-simulation is pending is the cheapest.
    pub fn compact_images(&mut self, kept: &mut [&mut WorldImage]) -> Result<(), PhysicsError> {
        self.usable()?;
        let live = self.save_image()?;
        let mut fresh = GeometryRegistry::new();
        let mut rewritten = Vec::with_capacity(kept.len());
        let mut refused = None;
        for image in kept.iter() {
            if let Err(e) = self.restore_image(image) {
                refused = Some(e);
                break;
            }
            let mut buf = RecBuffer::new();
            serialize_world(&self.world, &mut buf, &mut fresh);
            rewritten.push(buf.data);
        }
        self.restore_image(&live)?;
        if let Some(e) = refused {
            return Err(e);
        }
        // The live world's own geometry, so the next save finds it.
        serialize_world(&self.world, &mut RecBuffer::new(), &mut fresh);
        self.images = ImageRegistry::new(fresh);
        for (image, world) in kept.iter_mut().zip(rewritten) {
            image.world = world;
            image.registry = Some(self.images.id);
        }
        Ok(())
    }

    /// The physics state for a joining peer (see [`Transfer`]). Refused while poisoned.
    pub fn save_transfer(&self) -> Result<Transfer, PhysicsError> {
        self.usable()?;
        self.not_parked()?;
        self.none_stands()?;
        Ok(self.transfer())
    }

    fn transfer(&self) -> Transfer {
        crate::count::walk();
        let mut registry = GeometryRegistry::new();
        let mut buf = RecBuffer::new();
        serialize_world(&self.world, &mut buf, &mut registry);
        // The validation flag says only which build profile wrote the bytes; the reader
        // ignores it. Clear it so debug and release peers write the same bytes.
        let flags = SNAP_FLAGS_OFFSET..SNAP_FLAGS_OFFSET + 4;
        let word = u32::from_le_bytes(buf.data[flags.clone()].try_into().unwrap()) & !SNAP_FLAG_VALIDATION;
        buf.data[flags].copy_from_slice(&word.to_le_bytes());
        Transfer {
            geometry: registry.entries.iter().map(|e| (e.kind as u8, e.bytes.clone())).collect(),
            image: self.image_with(buf.data, None),
        }
    }

    /// The full-state check hash ([`Transfer::check_hash`] of [`Self::save_transfer`]).
    /// Refused while poisoned.
    pub fn check_hash(&self) -> Result<CheckHash, PhysicsError> {
        Ok(self.save_transfer()?.check_hash())
    }

    /// A new world from a transfer (a joiner's path). Refused unless the transfer's check hash
    /// is `confirmed`, the check hash the session confirmed for that state: only then is the
    /// donor's data trusted. `config` must be the world's configuration: the Box3D settings the
    /// transfer carries must equal it, and the worker count comes from it. The sub-step count is
    /// not in the transfer, so it is not checked here: it follows the world's tick rate, a world
    /// setting that every root covers, so the caller builds `config` from the session's agreed
    /// rate (`with_tick_rate`), and a wrong rate shows as a different root at the first cut
    /// (chunks-reviewer's low on 721879f4). The new world must save back
    /// to exactly the transfer, so no byte of it went unread: every geometry blob is used once,
    /// in order, and Box3D consumed all of its world bytes.
    pub fn from_transfer(
        config: PhysicsConfig,
        transfer: &Transfer,
        confirmed: &CheckHash,
    ) -> Result<PhysicsWorld, PhysicsError> {
        if transfer.check_hash() != *confirmed {
            return Err(PhysicsError::BadImage("check hash differs from the confirmed one"));
        }
        let pw = PhysicsWorld::built(config, &transfer.image, ImageRegistry::new(transfer.registry()))?;
        if pw.transfer() != *transfer {
            return Err(PhysicsError::BadImage("transfer is not canonical: it does not save back to itself"));
        }
        Ok(pw)
    }

    /// A new world from a canonical transfer whose id-free [`Self::physics_hash`] is `global` (a root's
    /// `physics_global`, L1): built as [`Self::from_transfer`] does, then refused unless its `physics_hash` is `global`.
    /// The transfer's bytes stay whole-image (so a rebuild reproduces Box3D's state), and the root names the state
    /// without its ids, slots and order.
    pub fn from_transfer_hashed(
        config: PhysicsConfig,
        transfer: &Transfer,
        global: &crate::Digest,
    ) -> Result<PhysicsWorld, PhysicsError> {
        let pw = Self::from_transfer(config, transfer, &transfer.check_hash())?;
        if pw.physics_hash()? != *global {
            return Err(PhysicsError::BadImage("physics_hash differs from the root's physics_global"));
        }
        Ok(pw)
    }

    /// `other`'s state as an image this world can restore (pe-replica's L4 piece 7: the base's whole state at K, which a
    /// masked copy, parked, can't save itself): `other`'s image, without its bookkeeping. Only for two worlds of one
    /// registry (one built from the other's image, or both from a third's), so every geometry index means the same in
    /// both; otherwise refused. Refused too, as [`Self::save_image`], when `other` is poisoned or parked.
    pub fn adopt_image(&self, other: &mut PhysicsWorld) -> Result<WorldImage, PhysicsError> {
        if self.images.id != other.images.id {
            return Err(PhysicsError::BadImage("another world's geometry registry"));
        }
        let mut image = other.save_image()?;
        // `other`'s bookkeeping, which this world never takes: it would only keep `other`'s group images alive.
        image.forget_marks();
        Ok(image)
    }

    /// Whether this world's registry is `snapshot`'s: each may restore what the other saved.
    pub fn shares_registry(&self, snapshot: &RegistrySnapshot) -> bool {
        self.images.id == snapshot.id
    }

    /// This world's geometry registry, by pointer ([`RegistrySnapshot`]).
    pub fn registry_snapshot(&self) -> RegistrySnapshot {
        RegistrySnapshot { id: self.images.id, family: self.images.family.clone() }
    }

    /// A new world from an image this world's registry `snapshot` covers (v0.1.3 part (1), P3): the off-loop re-run's
    /// copy, built on its own thread from a kept keyframe. Refused unless the image was saved against the snapshot's
    /// registry (another world's, or this one's before [`Self::compact_images`], would name other blobs), or if its
    /// settings differ from `config`'s. It is [`Self::from_transfer`]'s build with the snapshot's blobs, in their
    /// order, so every index means what it meant; with no check hash or save-back check, since an image is this
    /// machine's own data. The new world shares the registry, so its own images restore into the source world, and the
    /// source's into it. Box3D's canonical rules are in neither the
    /// image: the copy runs them as `config` says ([`PhysicsConfig::canonical_rules`]), its shapes and joints keyed.
    /// Its `save_transfer` equals the source world's at the image's state. What no image carries, a re-run's caller
    /// sets on the copy as it needs: the contact caps ([`Self::set_contact_cap`], in no image or hash), the couplings log
    /// ([`Self::set_couplings`]), and the players' ground reports, which come back at their next move (@physics-2).
    pub fn from_image_with(
        config: PhysicsConfig,
        image: &WorldImage,
        snapshot: &RegistrySnapshot,
    ) -> Result<PhysicsWorld, PhysicsError> {
        if image.registry != Some(snapshot.id) {
            return Err(PhysicsError::BadImage(
                "image saved against another geometry registry than the snapshot's (another world's, or before \
                 compact_images)",
            ));
        }
        PhysicsWorld::built(config, image, ImageRegistry::of(snapshot))
    }

    /// A new world from `config` with the registry `images`, and `image` restored into it: the part
    /// [`Self::from_transfer`] and [`Self::from_image_with`] share.
    fn built(config: PhysicsConfig, image: &WorldImage, images: ImageRegistry) -> Result<PhysicsWorld, PhysicsError> {
        let mut pw = PhysicsWorld::new(config)?;
        check_settings(&pw.world, image)?;
        pw.images = images;
        pw.images.refresh_slots();
        restore_into(&mut pw.world, &mut pw.images.slots, image)?;
        pw.set_tables(image)?;
        // Under the canonical rules (`PhysicsConfig::canonical_rules`), key what the image restored.
        if pw.world.canonical_contact_order {
            pw.set_canonical_keys();
        }
        pw.put_waits(image.waits.as_deref());
        Ok(pw)
    }

    /// A new world with no body that shares `snapshot`'s registry, so that what it saves can be adopted by another world of
    /// the same registry ([`Self::adopt_image`]).
    pub(crate) fn empty_with(config: PhysicsConfig, snapshot: &RegistrySnapshot) -> Result<PhysicsWorld, PhysicsError> {
        let mut pw = PhysicsWorld::new(config)?;
        pw.images = ImageRegistry::of(snapshot);
        pw.images.refresh_slots();
        Ok(pw)
    }

    fn set_tables(&mut self, image: &WorldImage) -> Result<(), PhysicsError> {
        let world = &self.world;
        if !image.bodies.iter().all(|&(_, b)| body_is_valid(world, b))
            || !image.joints.iter().all(|&(_, j, _)| joint_is_valid(world, j))
            || !image.anchor.is_none_or(|b| body_is_valid(world, b))
        {
            return Err(PhysicsError::BadImage("tables name bodies or joints the world does not have"));
        }
        // A grab must be Box3D's motor joint, or set_grab_velocity would panic (P22R-3).
        if !image.joints.iter().all(|&(_, j, kind)| joint_get_type(world, j) == kind.box3d_type()) {
            return Err(PhysicsError::BadImage("a joint's kind differs from its Box3D type"));
        }
        // A player is a kinematic body (`PhysicsWorld::add_player`), or a dynamic one that can't turn
        // (`PhysicsWorld::add_legged_player`).
        let upright = |b: BodyId| match body_get_type(world, b) {
            BodyType::Kinematic => true,
            BodyType::Dynamic => {
                let locks = body_get_motion_locks(world, b);
                locks.angular_x && locks.angular_y && locks.angular_z
            }
            BodyType::Static => false,
        };
        let mut players = BTreeMap::new();
        for (id, bytes) in &image.players {
            let state = PlayerState::take(bytes).ok_or(PhysicsError::BadImage("a player's state no move can leave"))?;
            let body = image.bodies.binary_search_by_key(id, |&(o, _)| o).map(|k| image.bodies[k].1);
            if !body.is_ok_and(upright) {
                return Err(PhysicsError::BadImage("a player's body is neither kinematic nor locked upright"));
            }
            players.insert(*id, state);
        }
        self.bodies = image.bodies.iter().copied().collect();
        self.bodies_replaced();
        // Every body's state was replaced by the image's. An image this world saved carries the keyframe-sharing
        // bookkeeping as it was then (E10's marks, their references, the sleep stamps), true again now, so it goes
        // back: a scratch re-step and back leaves no trace (re-solve step 4's restore-marks follow-up). From any other
        // (a transfer, another world's) no group image from before is this world's: everything is marked written.
        // Its statics are the image's, so it takes the image's statics generation (L3: a grouped image saved under it
        // still reassembles), or a fresh one for an untagged image.
        let sets = self.world.solver_sets.len();
        match image.marks.as_deref().filter(|m| m.world == self.world_gen && m.slept.len() == sets) {
            Some(m) => {
                self.written = m.written.clone();
                self.marks_ref = m.refs.clone();
                for (set, &t) in self.world.solver_sets.iter_mut().zip(&m.slept) {
                    set.slept_at = t;
                }
                box3d_rust::solver_set::order_sleeping_sets(&mut self.world);
            }
            None => {
                self.written = crate::grouped::Written { all: true, ..Default::default() };
                self.marks_ref = Default::default();
            }
        }
        self.statics_gen = if image.statics_gen == 0 { crate::world::fresh_gen() } else { image.statics_gen };
        self.objects.set(self.bodies.iter().map(|(&id, &body)| (body.index1, id)));
        // The latest step's events (hits included) were of the replaced state.
        self.clear_events();
        self.joints = image.joints.iter().map(|&(k, id, kind)| (k, JointEntry { id, kind })).collect();
        self.anchor = image.anchor;
        self.players = players;
        // A setting, not state: the caller sets it again.
        self.contact_caps.clear();
        // The latest moves' grounds were of the replaced state.
        self.grounds.clear();
        Ok(())
    }
}

/// Refuse an image whose world settings differ from `world`'s (P22-2): an image cannot change
/// gravity, the solver or contact recycling, or set values `World::new` would clamp.
fn check_settings(world: &World, image: &WorldImage) -> Result<(), PhysicsError> {
    match image_world_settings(&image.world) {
        Some(s) if s == world_settings(world) => Ok(()),
        Some(_) => Err(PhysicsError::BadImage("world settings differ from this world's")),
        None => Err(PhysicsError::BadImage("world bytes too short")),
    }
}

fn restore_into(world: &mut World, slots: &mut [RegistrySlot], image: &WorldImage) -> Result<(), PhysicsError> {
    crate::count::walk();
    if deserialize_into_shell(&image.world, world, slots) {
        Ok(())
    } else {
        Err(PhysicsError::BadImage("Box3D refused the world bytes"))
    }
}
