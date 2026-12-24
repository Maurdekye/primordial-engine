//! Switched off means it isn't there (world-model.md 3.2c; the user, 2026-12-22): an object or a component that is off
//! behaves as though it didn't exist, for everything but the tools that list objects and components.
//!
//! - **An object** is off if its [`Active`] says so or anything above it is off. One with no `Active` is on.
//! - **A component** is off if its object is, if its own `active` field says so ([`Active::own_switch`]), or else if its
//!   object's `Active` lists it.
//! - **One question,** asked by whatever acts on a component: [`there`], or [`get_on`] for the row itself. A raw read of
//!   the store is for what lists, saves, copies and counts, which take things that are off as they are.
//! - **A direct link still leads there** (the user, 2026-12-24): what names an object reads and changes it whether it is off
//!   or not. So a renderer draws with the material it names wherever that is, and nobody asks this module about a link's
//!   target.
//! - It costs one lookup while no object of the world has an `Active`. While reads are recorded, every row it depends on
//!   is looked at, so a merge sees that another edit may switch one of them.

use std::collections::BTreeSet;

use bytemuck::Pod;
use pe_core::{Frame, MemberKey, ObjectId};
use pe_sim::{Component, ComponentId, SimStore};

use crate::components::{Active, Collider, Playback, Renderer, RigidBody, ids};
use crate::world::{DEPTH_LIMIT_MAX, World};

/// Whether no object of `store` can be off, or have a component listed as off.
fn unused(store: &SimStore) -> bool {
    store.count(ids::ACTIVE) == 0 && !store.recording()
}

/// Whether object `id` is switched off, itself or by something above it.
pub fn off_in(store: &SimStore, id: ObjectId) -> bool {
    if unused(store) {
        return false;
    }
    let mut at = id;
    for _ in 0..=DEPTH_LIMIT_MAX {
        if marks_off(store, at) {
            return true;
        }
        match store.parent(at) {
            Some(p) => at = p,
            None => break,
        }
    }
    false
}

/// Whether `id`'s own [`Active`] switches it off.
pub(crate) fn marks_off(store: &SimStore, id: ObjectId) -> bool {
    store.get::<Active>(id).is_some_and(|a| a.on == 0)
}

/// Whether component `c` of `id` is off by itself, whatever its object is.
pub fn alone_off(store: &SimStore, id: ObjectId, c: ComponentId) -> bool {
    match c {
        ids::RENDERER => store.get::<Renderer>(id).is_some_and(|r| r.active == 0),
        ids::COLLIDER => store.get::<Collider>(id).is_some_and(|r| r.active == 0),
        ids::RIGID_BODY => store.get::<RigidBody>(id).is_some_and(|r| r.active == 0),
        _ => !unused(store) && store.get::<Active>(id).is_some_and(|a| a.lists(c)),
    }
}

/// Whether `id` has component `c` and both are on.
pub fn there(store: &SimStore, id: ObjectId, c: ComponentId) -> bool {
    store.get_raw(c, id).is_some() && !alone_off(store, id, c) && !off_in(store, id)
}

/// `id`'s `T`, if it has one and both are on.
pub fn get_on<T: Component + Pod>(store: &SimStore, id: ObjectId) -> Option<&T> {
    store.get::<T>(id).filter(|_| !alone_off(store, id, T::ID) && !off_in(store, id))
}

/// `id`'s `T`, if it has one that is on by itself, whatever its object is: for a component that says something about the
/// objects under its own, and for one beside another that a link leads to.
pub fn get_own<T: Component + Pod>(store: &SimStore, id: ObjectId) -> Option<&T> {
    store.get::<T>(id).filter(|_| !alone_off(store, id, T::ID))
}

impl World {
    /// Whether object `id` is switched off, itself or by something above it.
    pub fn off(&self, id: ObjectId) -> bool {
        off_in(&self.store, id)
    }

    /// Whether `id` has component `c` and both are on.
    pub fn there(&self, id: ObjectId, c: ComponentId) -> bool {
        there(&self.store, id, c)
    }

    /// The first object `who` didn't make that has gone off or become inert (`crate::templates`) since `before`, of what is
    /// at or below `from`: every object since then switched, moved, renamed, or made a folder or none. It walks only what
    /// is under those that are off, inert or a folder.
    pub(crate) fn others_out_of_play(
        &self,
        before: &World,
        who: MemberKey,
        from: impl Iterator<Item = ObjectId>,
    ) -> Option<ObjectId> {
        let mut seen = BTreeSet::new();
        for top in from {
            if !self.store.exists(top) || !(self.off(top) || self.inert(top) || self.marks_inert(top)) {
                continue;
            }
            let mut stack = vec![top];
            while let Some(x) = stack.pop() {
                if !seen.insert(x) {
                    continue;
                }
                let gone = || (self.off(x) && !before.off(x)) || (self.inert(x) && !before.inert(x));
                if self.store.node(x).creator != who && before.store.exists(x) && gone() {
                    return Some(x);
                }
                let at = stack.len();
                stack.extend(self.store.children(x));
                stack[at..].reverse();
            }
        }
        None
    }

    /// What follows from the switches that changed between `before` and this state, at `frame`: a song that went off keeps
    /// the place it had got to, and one that came on goes on from there. For whatever writes an `Active` or moves objects.
    /// Returns the songs it wrote. One written since `before` has its place from that write.
    pub(crate) fn settle_switched(&mut self, before: &SimStore, frame: Frame) -> Vec<ObjectId> {
        if before.count(ids::ACTIVE) == 0 && self.store.count(ids::ACTIVE) == 0 {
            return Vec::new();
        }
        // Only what was switched itself, hangs elsewhere, or is below such a one can have gone off or come on.
        let kept = before.keep_columns(&[ids::ACTIVE, ComponentId::NODE]);
        let mut stack = self.store.changed_rows(&kept, ComponentId::NODE);
        stack.retain(|&x| before.parent(x) != self.store.parent(x));
        stack.extend(self.store.changed_rows(&kept, ids::ACTIVE));
        let mut seen = BTreeSet::new();
        while let Some(x) = stack.pop() {
            if seen.insert(x) {
                stack.extend(self.store.children(x));
            }
        }
        let songs: Vec<ObjectId> = seen.into_iter().filter(|&x| self.store.get::<Playback>(x).is_some()).collect();
        let mut settled = Vec::new();
        for id in songs {
            let same = before.get::<Playback>(id) == self.store.get::<Playback>(id);
            if !same || there(before, id, ids::PLAYBACK) == there(&self.store, id, ids::PLAYBACK) {
                continue;
            }
            let Some(now) = crate::templates::playback_at(before, id, frame.0, self.rate.hz()) else { continue };
            if let Some(p) = self.store.get_mut::<Playback>(id) {
                *p = now;
                settled.push(id);
            }
        }
        settled
    }
}
