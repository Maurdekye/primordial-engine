//! (Isolation Invariance, step 18) A state's physics by group, for a repair that sends only what differs: the donor's part
//! ([`Replica::physics_part`]) goes into the physics of a state of mine ([`Replica::take_groups`]), and only the hash of
//! what comes out says whether it is right.

use std::sync::mpsc::{Receiver, channel};

use pe_physics::{GroupedImage, PartError, PhysicsTree};
use pe_seams::{GroupsTaken, LeafKey, Mismatch, Node, Record, TreePath};

use super::*;

/// The groups of a keyframe; `None` for a whole one, where too few bodies rested for grouping to pay.
pub(super) fn groups_of(key: &Keyframe) -> Option<&GroupedImage> {
    match key {
        Keyframe::Grouped(g) => Some(g),
        Keyframe::Whole { .. } => None,
    }
}

/// A state's tree with its physics below it: pe-world's has only what they come to.
struct WithPhysics {
    tree: OwnedTree,
    domain: DomainId,
    physics: PhysicsTree,
}

impl WithPhysics {
    /// The world's node for the domain, with the physics as they are. A state of mine between two roots has the last root's
    /// `physics_global` in its rows: compared by that, it could read as the donor's though its physics aren't.
    fn domain_node(&self) -> Option<Node> {
        let mut node = self.tree.node(&TreePath::Domain(self.domain))?;
        if let Node::Domain { physics, .. } = &mut node {
            *physics = Hash(self.physics.hash());
        }
        Some(node)
    }
}

impl Tree for WithPhysics {
    fn root(&self) -> Hash {
        self.tree.root()
    }

    fn frame(&self) -> Frame {
        self.tree.frame()
    }

    fn node(&self, path: &TreePath) -> Option<Node> {
        match path {
            TreePath::World => {
                let mut node = self.tree.node(path)?;
                if let Node::World { domains, .. } = &mut node
                    && let Some(hash) = self.domain_node().and_then(|d| d.hash())
                {
                    domains.iter_mut().filter(|(d, _)| *d == self.domain).for_each(|(_, h)| *h = hash);
                }
                Some(node)
            }
            TreePath::Domain(d) if *d == self.domain => self.domain_node(),
            TreePath::Physics(d) | TreePath::Statics { domain: d, .. } | TreePath::Groups { domain: d, .. } => {
                (*d == self.domain).then(|| self.physics.node(path)).flatten()
            }
            TreePath::Tables | TreePath::Domain(_) => self.tree.node(path),
            TreePath::Objects { .. } | TreePath::Placed { .. } => self.tree.node(path),
        }
    }

    fn export(&self, keys: &[LeafKey]) -> Vec<Record> {
        self.tree.export(keys)
    }

    fn object_hashes(&self, ids: &[ObjectId]) -> Vec<(ObjectId, Option<Hash>)> {
        self.tree.object_hashes(ids)
    }

    fn verify(&self) -> Result<(), Mismatch> {
        self.tree.verify()
    }

    fn export_blobs(&self, keys: &[LeafKey]) -> Vec<Bytes> {
        self.tree.export_blobs(keys)
    }
}

/// `tree` with the physics `key` holds below it, where it holds them by group.
pub(super) fn with_physics(tree: OwnedTree, domain: DomainId, key: Option<&Keyframe>) -> OwnedTree {
    match key.and_then(groups_of).and_then(GroupedImage::physics_tree) {
        Some(physics) => Arc::new(WithPhysics { tree, domain, physics }),
        None => tree,
    }
}

/// A state of mine as a repair compares it: with its rows, its tree, and its physics where a keyframe holds them.
pub(super) struct OwnMade<S> {
    pub(super) world: S,
    pub(super) tree: OwnedTree,
    pub(super) key: Option<Arc<Keyframe>>,
}

/// What came of a donor's part put into my state's physics.
pub(super) enum PutIn {
    /// Bodies the part says nothing about, though groups of mine that it replaces hold them.
    More(Vec<ObjectId>),
    Refused,
    /// The physics together, and the signed hash they come to.
    Ready(Arc<Keyframe>, Hash),
}

/// `part` put into the physics `mine`, which must then hash to `global`: only that makes the result fit for a world.
fn put_in(mine: &Keyframe, global: Hash, part: &[u8]) -> PutIn {
    let Some(mine) = groups_of(mine) else { return PutIn::Refused };
    match mine.with_part(part) {
        Ok(whole) if whole.physics_hash() == Some(global.0) => PutIn::Ready(Arc::new(Keyframe::Grouped(whole)), global),
        Err(PartError::NotClosed(ids)) => PutIn::More(ids),
        Ok(_) | Err(PartError::Bad(_)) => PutIn::Refused,
    }
}

/// A state of mine that a history's import is patched onto ([`Replica::rerun_onto_own`]).
pub(super) struct Onto<S> {
    pub(super) world: S,
    /// Its physics, a donor's part in them where one was taken; `None` where the import brings the whole image.
    pub(super) physics: Option<Arc<Keyframe>>,
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// This copy's physics by group, whatever rests, sharing with `prev` what didn't change since. `None` where it can't be
    /// had so (a joint between two static bodies).
    pub(crate) fn save_by_group(&mut self, prev: Option<&Keyframe>) -> Option<Arc<Keyframe>> {
        let (image, _) = self.physics.save_grouped(prev.and_then(groups_of)).ok()?;
        Some(Arc::new(Keyframe::Grouped(image)))
    }

    /// A held state's tree, its physics below it where they are held by group.
    pub(super) fn held_tree(&self, h: &Held<W::Saved>) -> OwnedTree {
        let anew = || with_physics(self.world.own_tree(h.world.clone()), self.domain, h.by_group.as_deref());
        h.tree.get_or_init(anew).clone()
    }

    /// [`Replica::physics_part`]: the cost is that of the groups named.
    pub(super) fn part_of_held(&self, root: &Hash, ids: &[ObjectId]) -> Option<Receiver<Bytes>> {
        let key = self.held.get(root)?.by_group.clone().filter(|k| groups_of(k).is_some())?;
        let (ids, (put, part)) = (ids.to_vec(), channel());
        aside(self, "part", move || {
            // Dropped without one where it can't be had: a compound shape, say.
            if let Some(Ok(bytes)) = groups_of(&key).map(|g| g.part(&ids)) {
                let _ = put.send(Bytes::from(bytes));
            }
        });
        Some(part)
    }

    /// [`Replica::take_groups`].
    pub(super) fn put_groups_in(&mut self, global: Hash, part: Bytes) {
        let Some(base) = self.own_base.as_mut() else { return };
        base.taken = None;
        let Some(mine) = base.made.get().and_then(|m| m.key.clone()) else { return };
        let cell = Arc::new(OnceLock::new());
        base.taken = Some(cell.clone());
        aside(self, "own-groups", move || {
            let _ = cell.set(put_in(&mine, global, &part));
        });
    }

    /// [`Replica::groups_taken`].
    pub(super) fn groups_put_in(&self) -> GroupsTaken {
        let Some(cell) = self.own_base.as_ref().and_then(|b| b.taken.as_ref()) else { return GroupsTaken::None };
        match in_cell(cell) {
            Ok(PutIn::More(ids)) => GroupsTaken::More(ids.clone()),
            Ok(PutIn::Ready(..)) => GroupsTaken::Ready,
            // Refused, or its thread is gone without an answer.
            Ok(PutIn::Refused) | Err(false) => GroupsTaken::Refused,
            Err(true) => GroupsTaken::Making,
        }
    }

    /// The state [`Replica::pull_base`] made for the image at `g`, to patch `import` onto. Where `import` brings no physics,
    /// they are that state's own, with the part last taken into them, and `import` is told what they hash to.
    pub(super) fn own_base_onto(&self, g: Frame, import: &mut CutImport) -> Option<Onto<W::Saved>> {
        let base = self.own_base.as_ref().filter(|b| b.at == g)?;
        let made = base.made.get()?;
        let mut physics = None;
        if import.physics.is_none() {
            let own = || {
                // As the pull compared it: no group was asked for where it is the signed one.
                let Some(Node::Domain { physics, .. }) = made.tree.node(&TreePath::Domain(self.domain)) else {
                    return None;
                };
                made.key.clone().filter(|k| groups_of(k).is_some()).map(|key| (key, physics))
            };
            let found = match base.taken.as_ref().and_then(|c| c.get()) {
                Some(PutIn::Ready(key, global)) => Some((key.clone(), *global)),
                Some(PutIn::More(_) | PutIn::Refused) => None,
                None => own(),
            };
            if let Some((key, global)) = found {
                import.physics = Some(PhysicsImage { domain: self.domain, frame: g, global, bytes: Bytes::new() });
                physics = Some(key);
            }
        }
        Some(Onto { world: made.world.clone(), physics })
    }
}

/// Test-only damage (feature `test-util`, as [`ReplicaImpl::damage_body`]).
#[cfg(feature = "test-util")]
impl<W: WorldModel> ReplicaImpl<W> {
    /// [`Replica::pull_base`]'s state, once it is made, keeps with its group of `id` the hash which that body's group has in
    /// the state `donor` holds at `root`, as a damaged copy of the group would: a pull reads the two as the same. False while
    /// it isn't made, or where either has no such group.
    pub fn mislabel_own_group(&mut self, id: ObjectId, donor: &ReplicaImpl<W>, root: &Hash) -> bool {
        let theirs = donor.held.get(root).and_then(|h| h.by_group.as_deref()).and_then(groups_of);
        self.change_own_physics(|mine| mine.with_digests_of(id, theirs?))
    }

    /// The group of `id` in [`Replica::pull_base`]'s state, once it is made, can't be put into a world any more, though the
    /// hash kept with it stands. False while it isn't made, or where it has no such group.
    pub fn break_own_group(&mut self, id: ObjectId) -> bool {
        self.change_own_physics(|mine| mine.with_broken_group(id))
    }

    fn change_own_physics(&mut self, change: impl FnOnce(&GroupedImage) -> Option<GroupedImage>) -> bool {
        let Some(base) = self.own_base.as_mut() else { return false };
        let Some(made) = base.made.get() else { return false };
        let Some(changed) = made.key.as_deref().and_then(groups_of).and_then(change) else { return false };
        let key = Arc::new(Keyframe::Grouped(changed));
        let tree = with_physics(self.world.own_tree(made.world.clone()), self.domain, Some(&*key));
        base.made = Arc::new(OnceLock::from(OwnMade { world: made.world.clone(), tree, key: Some(key) }));
        true
    }
}

/// Test-only damage (feature `test-util`, as [`ReplicaImpl::damage_body`]).
#[cfg(feature = "test-util")]
impl ReplicaImpl<crate::PeWorld> {
    /// Changes [`Replica::pull_base`]'s state, once it is made, with `damage`, and gives what that says. The check during play
    /// would find a wrong kept hash of the live world before a repair starts. `None` while the state isn't made.
    pub fn damage_own_base<R>(&mut self, damage: impl FnOnce(&mut pe_world::World) -> Option<R>) -> Option<R> {
        let base = self.own_base.as_mut()?;
        let made = base.made.get()?;
        let mut world = made.world.clone();
        let what = damage(&mut world)?;
        let tree = with_physics(self.world.own_tree(world.clone()), self.domain, made.key.as_deref());
        base.made = Arc::new(OnceLock::from(OwnMade { world, tree, key: made.key.clone() }));
        Some(what)
    }
}
