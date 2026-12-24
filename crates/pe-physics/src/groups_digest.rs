//! Re-solve step 4, L1: the id-free physics hash, by group (design d2 L1; API agreed with track R).
//!
//! Box3D's encoding by group (`box3d_rust::id_free`) keyed by object ids, joint keys and a shape's place on its body,
//! never by Box3D's ids or slots, so two worlds with the same content and different histories (insertion order, slot
//! reuse, a group stepped alone) hash alike. A group is an island or a non-static body with no island; static bodies and
//! the world's stepping state are the shared part. A player's state goes with its body's group, a joint's kind with its
//! joint.
//!
//! **The hash is that of a tree** ([`PhysicsTree`], [`Node::Physics`]): the digest of the world's own state, and the
//! canonical tries ([`Trie`]) of the static bodies' digests and of the groups'. A saved state's tree starts from the last
//! one made ([`LastTree`]), so it costs the groups and statics that differ and the paths above them, and nothing for
//! those that rest (Isolation Invariance). Each such tree is checked in a few places before it is used, going round
//! ([`PhysicsTree::check`]), as [`PhysicsWorld::check_resting`] checks the saved groups against the live world. Neither
//! compares the content of a resting group's contacts, only how many each body has.
//!
//! [`compose_physics_hash`] composes the shared digests and a list of group digests, so a replay of some groups plus
//! the untouched groups' digests from the same frame gives the root a full replay gives (the L1 property).
//!
//! The L1 property holds under the canonical rules only ([`PhysicsWorld::set_canonical_rules`]). Off them, the orders
//! the encoding treats as sets are history and decide results, so equal hashes need not mean equal futures. It doesn't
//! yet cover overflow constraints either (fork audit F1: the overflow colour's solve order is history until track P).
//!
//! A group's key (its least member) is not a stable identity: islands merge and split. Its members are hashed, and
//! nothing may address a group by a key taken at another frame.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use box3d_rust::id_free::{Class, EncodeError, Encoding, GroupRecords, Keys, encode, world_record};
use pe_core::Hash;
use pe_core::ids::ObjectId;
use pe_seams::{Node, TreePath, Trie};

use crate::error::PhysicsError;
use crate::grouped::{Groups, Statics};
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
const STATIC_CONTEXT: &str = "Primordial Engine 2026-12-22 pe-physics static body digest";
const WORLD_CONTEXT: &str = "Primordial Engine 2026-12-22 pe-physics world digest";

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

/// A static body's digest from its records.
pub(crate) fn static_digest(s: &GroupRecords) -> Hash {
    Hash(hash_records(STATIC_CONTEXT, &s.members, s.records.iter()))
}

/// The digest of the world's own state: its record ([`world_record`]), and before it those of any joints between two
/// statics.
fn world_digest(records: &[Vec<u8>]) -> Hash {
    Hash(hash_records(WORLD_CONTEXT, &[], records.iter()))
}

/// The digests of what no group owns: the world's settings and stepping state, with any joints between two statics, and
/// the root of the static bodies' trie.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedDigest {
    pub world: Hash,
    pub statics: Hash,
}

impl SharedDigest {
    /// The physics hash with these groups' trie.
    fn with_groups(&self, groups: Option<&Arc<Trie>>) -> Digest {
        let node = Node::Physics { world: self.world, statics: self.statics, groups: Trie::root_hash(groups) };
        node.hash().expect("a physics node always hashes").0
    }
}

/// The domain's physics hash from its shared digests and its groups' digests, in key order (the order
/// [`PhysicsWorld::group_digests`] gives). Refuses a list out of order or with a repeated key.
pub fn compose_physics_hash(shared: &SharedDigest, groups: &[GroupDigest]) -> Option<Digest> {
    if groups.windows(2).any(|w| w[0].key >= w[1].key) {
        return None;
    }
    Some(shared.with_groups(Trie::new(groups.iter().map(|g| (g.key, Hash(g.hash)))).as_ref()))
}

/// A saved state's physics hash as a tree ([module docs](self); [`crate::GroupedImage::physics_tree`]): what two machines
/// compare from the top down to find the groups and static bodies in which they differ. Trees share what they have in
/// common, so a clone or the next state's costs little.
#[derive(Clone, Debug)]
pub struct PhysicsTree {
    world: Hash,
    statics: Option<Arc<Trie>>,
    groups: Option<Arc<Trie>>,
}

impl PhysicsTree {
    /// The digests of what no group owns.
    pub fn shared(&self) -> SharedDigest {
        SharedDigest { world: self.world, statics: Trie::root_hash(self.statics.as_ref()) }
    }

    /// The physics hash.
    pub fn hash(&self) -> Digest {
        self.shared().with_groups(self.groups.as_ref())
    }

    /// The static bodies' trie: each body's digest by its id (`u128::MAX` for the anchor). `None` with none.
    pub fn statics(&self) -> Option<&Arc<Trie>> {
        self.statics.as_ref()
    }

    /// The groups' trie: each group's digest by its least member. `None` with none.
    pub fn groups(&self) -> Option<&Arc<Trie>> {
        self.groups.as_ref()
    }

    /// The node at one of the paths in a domain's physics; `None` for any other. It doesn't know its domain, so it doesn't
    /// compare it.
    pub fn node(&self, path: &TreePath) -> Option<Node> {
        match path {
            TreePath::Physics(_) => {
                let SharedDigest { world, statics } = self.shared();
                Some(Node::Physics { world, statics, groups: Trie::root_hash(self.groups.as_ref()) })
            }
            TreePath::Statics { prefix, .. } => Some(Trie::node_at(self.statics.as_ref(), prefix)),
            TreePath::Groups { prefix, .. } => Some(Trie::node_at(self.groups.as_ref(), prefix)),
            TreePath::World | TreePath::Tables | TreePath::Domain(_) => None,
            TreePath::Objects { .. } | TreePath::Placed { .. } => None,
        }
    }

    /// The tree of a saved state's groups and statics, `world` being its own record: from `last`, and kept there. If a
    /// part of it looked at is wrong, it's made anew, and so is every later one ([`LastTree`]).
    pub(crate) fn of(world: Vec<u8>, statics: &Statics, groups: &Groups, last: &LastTree) -> PhysicsTree {
        let (from, mut round) = last.get();
        let mut tree = PhysicsTree::made(&world, statics, groups, from.as_deref());
        if from.is_some() {
            let found = tree.check(statics, groups, &mut round);
            if last.checked(round, found) {
                tree = PhysicsTree::made(&world, statics, groups, None);
            }
        }
        last.keep(LastState { statics: statics.clone(), groups: groups.clone(), tree: tree.clone() });
        tree
    }

    /// The next few of the groups' and statics' entries against what this is the tree of, from where `round` stands: each
    /// body that may key a group and each static, whose leaf is its digest or, for a member that keys none, missing; and
    /// each leaf the tries have, or one left over would never be found. The nodes above them are hashed anew. It costs the
    /// same whatever the world holds. A digest needs no check of its own: it is made from its saved group or static, and
    /// neither ever changes.
    fn check(&self, statics: &Statics, groups: &Groups, round: &mut Round) -> TreeCheck {
        type Ids<'a> = &'a dyn Fn(Option<ObjectId>) -> Vec<ObjectId>;
        type Held<'a> = &'a dyn Fn(ObjectId) -> Option<Hash>;

        let mut out = TreeCheck::default();
        let mut go = |at: &mut Option<ObjectId>, next: Ids<'_>, trie: Option<&Arc<Trie>>, held: Held<'_>| {
            let ids = next(*at);
            *at = ids.last().copied().filter(|_| ids.len() == ROUND);
            out.compared += ids.len();
            out.wrong += ids.iter().filter(|&&id| !Trie::holds(trie, id, held(id))).count();
        };
        let (fixed, moving) = (self.statics.as_ref(), self.groups.as_ref());
        let group = |id| groups.digest_at(id);
        let body = |id| Some(statics.get(&id)?.digest(id));
        let [members, leaves, walls, wall_leaves] = round;
        go(members, &|at| groups.members_after(at, ROUND), moving, &group);
        go(leaves, &|at| Trie::ids_after(moving, at, ROUND), moving, &group);
        let walls_after = |at: Option<ObjectId>| {
            let from = at.map_or_else(|| statics.iter(), |id| statics.iter_after(id));
            from.take(ROUND).map(|(&id, _)| id).collect()
        };
        go(walls, &walls_after, fixed, &body);
        go(wall_leaves, &|at| Trie::ids_after(fixed, at, ROUND), fixed, &body);
        out
    }

    /// The tree of a saved state's groups and statics, from another state's, or every node of it anew.
    pub(crate) fn made(world: &[u8], statics: &Statics, groups: &Groups, from: Option<&LastState>) -> PhysicsTree {
        let mut tree = PhysicsTree { world: world_digest(&[world.to_vec()]), statics: None, groups: None };
        // From nothing, the changes are all there is.
        let nothing = (Statics::default(), Groups::default());
        let (was_statics, was_groups) = match from {
            Some(f) => {
                (tree.statics, tree.groups) = (f.tree.statics.clone(), f.tree.groups.clone());
                (&f.statics, &f.groups)
            }
            None => (&nothing.0, &nothing.1),
        };
        let mut changes: Vec<(ObjectId, Option<Hash>)> = Vec::new();
        was_statics.diff(statics, |id, _, now| changes.push((id, now.map(|s| s.digest(id)))));
        tree.statics = Trie::with(tree.statics.as_ref(), &changes);

        // A saved group holds one or more of the hash's groups, each keyed by its least member. Those of every saved group
        // that went go first: a group that comes may be keyed by a body that was the first of another before.
        let (mut changes, mut came) = (BTreeMap::new(), Vec::new());
        was_groups.diff(groups, |_, was, now| {
            changes.extend(was.into_iter().flat_map(|g| g.digests()).map(|d| (d.key, None)));
            came.extend(now);
        });
        changes.extend(came.into_iter().flat_map(|g| g.digests()).map(|d| (d.key, Some(Hash(d.hash)))));
        tree.groups = Trie::with(tree.groups.as_ref(), &changes.into_iter().collect::<Vec<_>>());
        tree
    }
}

/// The last [`PhysicsTree`] made of a world's saved states, with the groups and statics it is of. The world and all its
/// saved states share the place, so each tree starts from the last one, on whichever thread. Any state may come next, an
/// older one or another history's too: what differs is found by comparing the two, never from marks. It holds groups and
/// statics but no saved state, so none is kept alive by itself.
///
/// Once a check finds a wrong entry ([`PhysicsTree::check`]), no tree is kept here any more and each is made anew: what
/// went wrong once may again, and a wrong hash takes its player out of step with the others.
#[derive(Clone, Default)]
pub(crate) struct LastTree(Arc<Mutex<Kept>>);

#[derive(Default)]
struct Kept {
    last: Option<Arc<LastState>>,
    round: Round,
    /// Since the last [`LastTree::take_counts`].
    found: TreeCheck,
    /// A check found a wrong entry.
    off: bool,
}

/// How many entries a check looks at of each kind: about 50 a second at three signed states a second, so a round over
/// 4,000 groups takes about 80 s. Until the round gets to a wrong entry, the wrong hash is given out.
const ROUND: usize = 16;

/// Where the check goes on, after which id: the groups' members, their leaves, the statics, and theirs.
type Round = [Option<ObjectId>; 4];

/// The entries a check compared, and those that were wrong.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TreeCheck {
    pub(crate) compared: usize,
    pub(crate) wrong: usize,
}

#[derive(Clone)]
pub(crate) struct LastState {
    statics: Statics,
    groups: Groups,
    tree: PhysicsTree,
}

impl std::fmt::Debug for LastTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastTree").finish_non_exhaustive()
    }
}

impl LastTree {
    fn slot(&self) -> MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self) -> (Option<Arc<LastState>>, Round) {
        let kept = self.slot();
        (kept.last.clone(), kept.round)
    }

    fn keep(&self, to: LastState) {
        let to = Arc::new(to);
        // What isn't kept is freed with the lock given back.
        let _freed = {
            let mut kept = self.slot();
            if kept.off { Some(to) } else { kept.last.replace(to) }
        };
    }

    /// Takes in what a check found. Whether the last trees are given up by now, on what this one found or one of another
    /// thread's: then one made from them can't be trusted either.
    fn checked(&self, round: Round, found: TreeCheck) -> bool {
        let (off, _freed) = {
            let mut kept = self.slot();
            kept.round = round;
            kept.found.compared += found.compared;
            kept.found.wrong += found.wrong;
            kept.off |= found.wrong > 0;
            (kept.off, if kept.off { kept.last.take() } else { None })
        };
        off
    }

    /// What the checks found since this was last asked, of every state of this world and of the copies made from one.
    pub(crate) fn take_counts(&self) -> TreeCheck {
        std::mem::take(&mut self.slot().found)
    }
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
        crate::count::walk();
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
    pub fn physics_hash_and_groups(&self) -> Result<(Digest, SharedDigest, Vec<GroupDigest>), PhysicsError> {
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
    pub fn unparked_digests(&self) -> Result<(SharedDigest, Vec<GroupDigest>), PhysicsError> {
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

    /// The digests of what no group owns: static bodies and their shapes, joints between statics, and the world's
    /// settings and stepping state.
    pub fn shared_digest(&self) -> Result<SharedDigest, PhysicsError> {
        Ok(Self::digests_of(&self.id_free_encoding(&[])?).1)
    }

    /// The domain's id-free physics hash: [`compose_physics_hash`] of [`Self::shared_digest`] and
    /// [`Self::group_digests`].
    pub fn physics_hash(&self) -> Result<Digest, PhysicsError> {
        self.not_parked()?;
        self.physics_hash_without(&[])
    }

    /// [`Self::physics_hash`] as the tree it is the root of, made anew from the live world: a saved state's
    /// ([`crate::GroupedImage::physics_tree`]) costs what differs, this one the whole world.
    pub fn physics_tree(&self) -> Result<PhysicsTree, PhysicsError> {
        self.not_parked()?;
        let e = self.id_free_encoding(&[])?;
        let statics = e.statics.iter().map(|s| (ObjectId::from_u128(s.members[0]), static_digest(s)));
        let groups = e.groups.iter().map(digest_of).map(|g| (g.key, Hash(g.hash)));
        Ok(PhysicsTree { world: world_digest(&e.shared), statics: Trie::new(statics), groups: Trie::new(groups) })
    }

    /// The shared part's records (a diagnostic for L4's masked root): static bodies, their shapes, joints between
    /// statics, the world record. Each starts with its class byte.
    #[doc(hidden)]
    pub fn shared_records(&self) -> Result<Vec<Vec<u8>>, PhysicsError> {
        let e = self.id_free_encoding(&[])?;
        Ok(e.statics.into_iter().flat_map(|s| s.records).chain(e.shared).collect())
    }

    /// [`Self::physics_hash`] with `drop`'s record classes left out: for the L1 property test's red controls only.
    #[doc(hidden)]
    pub fn physics_hash_without(&self, drop: &[Class]) -> Result<Digest, PhysicsError> {
        let (groups, shared) = Self::digests_of(&self.id_free_encoding(drop)?);
        Ok(compose_physics_hash(&shared, &groups).expect("the encoder's groups are in key order"))
    }

    fn digests_of(e: &Encoding) -> (Vec<GroupDigest>, SharedDigest) {
        let statics = e.statics.iter().map(|s| (ObjectId::from_u128(s.members[0]), static_digest(s)));
        let statics = Trie::root_hash(Trie::new(statics).as_ref());
        (e.groups.iter().map(digest_of).collect(), SharedDigest { world: world_digest(&e.shared), statics })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BodyDesc, BodyKind, Geometry, PhysicsConfig, ShapeDesc};

    fn oid(n: u32) -> ObjectId {
        ObjectId::from_u128((u128::from(n) << 90) | 1)
    }

    /// Forty cubes at rest, each a group, and twenty walls.
    fn scene() -> PhysicsWorld {
        let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        let mut add = |n: u32, kind, at, half_extents| {
            let shape = ShapeDesc::new(Geometry::Box { half_extents }).with_density(1.0);
            pw.add_body(oid(n), &BodyDesc::new(kind, at).with_shape(shape)).unwrap();
        };
        add(100, BodyKind::Static, [0.0, -1.0, 0.0], [90.0, 1.0, 90.0]);
        for n in 0..40 {
            add(n, BodyKind::Dynamic, [f64::from(n % 8) * 3.0, 0.4, f64::from(n / 8) * 3.0], [0.4; 3]);
        }
        for n in 1..20 {
            add(100 + n, BodyKind::Static, [f64::from(n) * 3.0, 5.0, -20.0], [0.5; 3]);
        }
        for _ in 0..120 {
            pw.step(1.0 / 60.0).unwrap();
        }
        pw
    }

    /// Entries of the kept tree are spoiled by hand: wrong, missing or left over, a group's and a wall's. The check finds
    /// each within one round, the hash given out then is right already, and no tree is kept after it.
    #[test]
    fn the_check_finds_a_wrong_entry_and_keeps_no_tree_after_it() {
        let wrong = Some(Hash([9; 32]));
        for (walls, id, to) in [
            (false, 17, wrong),
            (false, 17, None),
            (false, 60, wrong),
            (true, 107, wrong),
            (true, 119, None),
            (true, 130, wrong),
        ] {
            let mut pw = scene();
            let image = pw.save_grouped(None).unwrap().0;
            let right = pw.physics_hash().unwrap();
            for _ in 0..8 {
                assert_eq!(image.physics_hash(), Some(right));
            }
            let clean = pw.check_resting(None, 1).unwrap();
            assert!(clean.leaves >= 2 * (40 + 20) && clean.wrong_leaves == 0, "{clean:?}");
            assert_eq!(pw.check_resting(None, 1).unwrap().leaves, 0, "each counted once");

            let mut last = LastState::clone(&pw.last_tree.get().0.expect("kept"));
            let trie = if walls { &mut last.tree.statics } else { &mut last.tree.groups };
            *trie = Trie::with(trie.as_ref(), &[(oid(id), to)]);
            assert_ne!(last.tree.hash(), right);
            pw.last_tree.keep(last);
            // At most 40 entries of a kind, 16 at a time, and one tree to start the round again.
            let at = (0..5).find(|_| {
                let hash = image.physics_hash();
                let found = pw.check_resting(None, 1).unwrap().wrong_leaves > 0;
                assert_eq!(hash == Some(right), found, "wrong until it's found, and right with it");
                found
            });
            assert!(at.is_some(), "{id} to {to:?}: not found");
            assert!(pw.last_tree.get().0.is_none(), "no longer kept");
            assert_eq!(image.physics_hash(), Some(right));
            assert!(pw.last_tree.get().0.is_none(), "nor after the next");
            assert_eq!(pw.check_resting(None, 1).unwrap().leaves, 0, "nothing kept, nothing to check");
        }
    }
}
