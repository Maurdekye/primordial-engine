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

use crate::components::{Active, Collider, Name, Playback, Renderer, RigidBody, ids};
use crate::templates::{inert_in, is_folder_name_ref};
use crate::together::Objects;
use crate::world::{DEPTH_LIMIT_MAX, World};

/// Whether no object of `store` can be off, or have a component listed as off.
pub(crate) fn unused(store: &SimStore) -> bool {
    // In a part: what is above something here is here too, and so is its `Active`.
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
pub fn marks_off(store: &SimStore, id: ObjectId) -> bool {
    store.get::<Active>(id).is_some_and(|a| a.on == 0)
}

/// Whether component `c` of `id` is off by itself, whatever its object is.
pub fn alone_off(store: &SimStore, id: ObjectId, c: ComponentId) -> bool {
    alone_off_of(store, id, c)
}

/// [`alone_off`], whatever says what is there.
fn alone_off_of<S: Objects>(s: &S, id: S::Id, c: ComponentId) -> bool {
    let off = match c {
        ids::RENDERER => s.row::<Renderer, _>(id, |r| r.active == 0),
        ids::COLLIDER => s.row::<Collider, _>(id, |r| r.active == 0),
        ids::RIGID_BODY => s.row::<RigidBody, _>(id, |r| r.active == 0),
        _ if s.none_off() => None,
        _ => s.row::<Active, _>(id, |a| a.lists(c)),
    };
    off == Some(true)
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

/// Whether [`get_own`] finds a `T`, also in a home's file.
pub(crate) fn has_own<T: Component, S: Objects>(s: &S, id: S::Id) -> bool {
    s.row::<T, _>(id, |_| ()).is_some() && !alone_off_of(s, id, T::ID)
}

/// Whether `id` takes part in play: it is neither off nor inert. Scripts run on no other object (logic.md 3.2).
pub fn in_play(store: &SimStore, id: ObjectId) -> bool {
    !off_in(store, id) && !inert_in(store, id)
}

/// The objects whose rows say that they or what is under them is out of play, or no longer: those with another parent
/// than in `kept`, another [`Active`] or [`Folder`], or a [`Name`] that became or was a template folder's. `kept` has these
/// columns ([`IN_PLAY`]). What changed about any other object doesn't matter to [`in_play`].
pub fn play_changed(store: &SimStore, kept: &pe_sim::KeptRows) -> BTreeSet<ObjectId> {
    let up = |n: Option<&pe_sim::Node>| n.map(|n| n.parent);
    let named = |n: Option<&Name>| n.is_some_and(|n| is_folder_name_ref(&n.text));
    let mut tops: BTreeSet<ObjectId> = store.changed_rows(kept, ids::ACTIVE).into_iter().collect();
    tops.extend(store.changed_rows(kept, ids::FOLDER));
    let hung = store.changed_rows(kept, ComponentId::NODE).into_iter();
    tops.extend(hung.filter(|&x| up(kept.get(x)) != up(store.get(x))));
    let renamed = store.changed_rows(kept, ids::NAME).into_iter();
    tops.extend(renamed.filter(|&x| named(kept.get(x)) != named(store.get(x))));
    tops
}

/// The columns that [`in_play`] reads.
pub const IN_PLAY: [ComponentId; 4] = [ComponentId::NODE, ids::NAME, ids::FOLDER, ids::ACTIVE];

/// [`get_own`] for a component only its description knows, a player's shader's inputs: its row.
pub fn raw_own(store: &SimStore, id: ObjectId, c: ComponentId) -> Option<&[u8]> {
    store.get_raw(c, id).filter(|_| !alone_off(store, id, c))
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

    /// What follows from the switches and folders that changed between `before` and this state, at `frame`. For whatever
    /// writes one or moves objects. Returns the rows it wrote or took away.
    /// - A song that went off keeps the place it had got to, and one that came on goes on from there. One written since
    ///   `before` has its place from that write.
    /// - A script starts afresh where it runs again ([`World::forget_seen`]).
    pub(crate) fn settle_switched(&mut self, before: &SimStore, frame: Frame) -> Vec<(ObjectId, ComponentId)> {
        let mut rows: Vec<_> = self.settle_songs(before, frame).into_iter().map(|id| (id, ids::PLAYBACK)).collect();
        rows.extend(self.forget_seen(before));
        rows
    }

    /// Takes away what the runner keeps for a script on an object ([`crate::script::is_kept_for_it`]) wherever the script
    /// ran in `before` and doesn't now, or the other way round: the object went out of play or came back, or its list of
    /// what is off gained or lost the script's tag. So it counts what happened meanwhile as seen, and one that was stopped
    /// there starts again (logic.md 3.5b, 3.6). On the way back too: an object restored where it is off brings old ones.
    /// A row that isn't as in `before` stays: the script wrote it since, on an object that came into play in this same step.
    /// It walks only what is under the objects that were switched, moved, or made a folder or none.
    fn forget_seen(&mut self, before: &SimStore) -> Vec<(ObjectId, ComponentId)> {
        let marks = self.marks();
        if marks.is_empty() {
            return Vec::new();
        }
        let mut stack: Vec<ObjectId> = play_changed(&self.store, &before.keep_columns(&IN_PLAY)).into_iter().collect();
        let mut seen = BTreeSet::new();
        let mut rows = Vec::new();
        while let Some(x) = stack.pop() {
            if !self.store.exists(x) || !seen.insert(x) {
                continue;
            }
            stack.extend(self.store.children(x));
            // One that is new has nothing yet, or what it was restored with.
            if !before.exists(x) {
                continue;
            }
            let moved = in_play(before, x) != in_play(&self.store, x);
            let listed = |store: &SimStore, c| store.get::<Active>(x).is_some_and(|a| a.lists(c));
            for &m in &marks {
                let tag = || {
                    let of = self.script_asset(m);
                    let lists = before.get::<Active>(x).into_iter().chain(self.store.get::<Active>(x));
                    let mut off = lists.flat_map(|a| a.listed().collect::<Vec<_>>());
                    off.any(|c| {
                        self.is_tag(c) && self.script_asset(c) == of && listed(before, c) != listed(&self.store, c)
                    })
                };
                let old = self.store.get_raw(m, x).is_some_and(|row| before.get_raw(m, x) == Some(row));
                if old && (moved || tag()) {
                    rows.push((x, m));
                }
            }
        }
        rows.sort_unstable();
        for &(x, m) in &rows {
            self.store.remove_raw(m, x).expect("a registered component's row");
        }
        rows
    }

    fn settle_songs(&mut self, before: &SimStore, frame: Frame) -> Vec<ObjectId> {
        // In a part: the songs here. One elsewhere is settled there.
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
