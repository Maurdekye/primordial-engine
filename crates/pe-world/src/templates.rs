//! Template folders (world-model.md 7.1, "Copy and templates"; api.md 5.3.1): world data that never takes part in
//! play, so a template can be a ready physical object that `create` with `template` copies (@coordinator-opus, after @fable-reviewer).
//!
//! - **A template folder** is a root object whose `Name` is exactly [`FOLDER`]. Every such root counts, also when
//!   there are several (pe-api then finds no template by name, but each folder is still inert).
//! - **Inert** objects are the template folders and everything under them. They are not physical (no body, so no
//!   `BodyState`, no collisions, no gravity), and no `Grab` takes them. A copy out of a folder is live like any object
//!   and starts at rest.
//! - **One predicate**: pe-world's rule and pe-api's template lookup and schema all call [`is_folder_name`] (or
//!   [`is_folder_name_ref`], the same test on the name's blob reference), so the two can't drift.
//! - **A physics edit**: renaming a root to or from [`FOLDER`], or moving an object into or out of a folder, makes its
//!   subtree's bodies inert or live. The edit's footprint covers them (`Footprint::regrouped`, and a reparent's
//!   subtree), and an edit that would make a held object inert or live is refused `Held`.
//! - **Folders** (design domain-eng d1, C5): an object with a [`Folder`] row makes everything under it inert, at any
//!   depth; the folder itself stays live. [`World::inert`] reads both rules, and so does the edit path's regrouping
//!   (a `Folder` row added or removed regroups that object's subtree, as a rename of a root does).
//! - The name rule stays for the plane's `Templates`; the `Folder` row is the explicit marker the name rule was the
//!   interim for.

use pe_core::ObjectId;
use pe_sim::Component;

use crate::components::{Active, BlobRef, Folder, Name, Playback, Playlist};
use crate::switch::{get_on, get_own, has_own, off_in, there};
use crate::world::World;

/// The name of a template folder.
pub const FOLDER: &str = "Templates";

/// Whether a name blob is a template folder's name: the blob of exactly [`FOLDER`]'s UTF-8 bytes. Compared by blob
/// reference, so it never needs the name's bytes.
pub fn is_folder_name_ref(name: &BlobRef) -> bool {
    *name == BlobRef::of(FOLDER.as_bytes())
}

/// Whether `name` is a template folder's name: [`is_folder_name_ref`] of its bytes.
pub fn is_folder_name(name: &str) -> bool {
    is_folder_name_ref(&BlobRef::of(name.as_bytes()))
}

/// Whether `id` is a template folder in `store`: a root (no parent) named [`FOLDER`]. [`World::is_template_folder`]
/// over a bare store, for a logic stage's copy (world-model.md 7.9), which has the store and not the world.
pub fn is_template_folder_in(store: &pe_sim::SimStore, id: ObjectId) -> bool {
    store.exists(id) && store.parent(id).is_none() && has_folder_name(store, id)
}

/// Whether `id` is named as a template folder is, wherever it hangs.
pub(crate) fn has_folder_name<S: crate::together::Objects>(s: &S, id: S::Id) -> bool {
    has_own::<Name, S>(s, id) && s.row::<Name, _>(id, |n| is_folder_name_ref(&n.text)) == Some(true)
}

/// Whether `id` is a folder in `store`: [`World::is_folder`] over a bare store.
pub fn is_folder_in(store: &pe_sim::SimStore, id: ObjectId) -> bool {
    get_own::<Folder>(store, id).is_some()
}

/// Whether `id` is inert in `store` (module doc): [`World::inert`] over a bare store.
pub fn inert_in(store: &pe_sim::SimStore, id: ObjectId) -> bool {
    if !store.exists(id) {
        return false;
    }
    let mut at = id;
    for _ in 0..=crate::world::DEPTH_LIMIT_MAX {
        match store.parent(at) {
            Some(p) => {
                if is_folder_in(store, p) {
                    return true;
                }
                at = p;
            }
            None => return is_template_folder_in(store, at),
        }
    }
    false
}

/// `id`'s `Playback` where it has got to at `frame`, anchored there (world-model.md 3.2). An inert one is stored, not
/// played, and one that is switched off isn't there, so no time has passed for either: its position is the one stored,
/// however long ago that was.
pub(crate) fn playback_at(store: &pe_sim::SimStore, id: ObjectId, frame: u64, hz: u32) -> Option<Playback> {
    let p = *store.get::<Playback>(id)?;
    let stored = inert_in(store, id) || !there(store, id, Playback::ID);
    let position = if stored { p.position } else { p.over(get_on::<Playlist>(store, id)).at(frame, hz) };
    Some(Playback { position, anchor: frame, ..p })
}

impl crate::world::Tombstone {
    /// The deleted object's switches; all on if it had none.
    pub(crate) fn active(&self) -> Active {
        let row = self.rows.iter().find(|r| r.0 == Active::ID);
        row.and_then(|r| bytemuck::try_pod_read_unaligned(&r.1).ok()).unwrap_or_default()
    }
}

impl World {
    /// Whether `id` is a template folder: a root (no parent) named [`FOLDER`].
    pub fn is_template_folder(&self, id: ObjectId) -> bool {
        is_template_folder_in(&self.store, id)
    }

    /// Whether `id` is a folder: it carries a [`Folder`] row that is on.
    pub fn is_folder(&self, id: ObjectId) -> bool {
        is_folder_in(&self.store, id)
    }

    /// Whether `id` makes objects inert: a template folder (itself and its subtree) or a folder (its descendants).
    pub fn marks_inert(&self, id: ObjectId) -> bool {
        self.is_template_folder(id) || self.is_folder(id)
    }

    /// Whether `id` is inert: it exists, and its root is a template folder or one of its ancestors is a folder
    /// (module doc).
    pub fn inert(&self, id: ObjectId) -> bool {
        inert_in(&self.store, id)
    }

    /// Whether the deleted `id` was inert or switched off, by its recorded parents: deleted ones as their tombstones hold
    /// them, and from the first live one up as they are now.
    pub(crate) fn stone_inert(&self, id: ObjectId) -> bool {
        let mut at = id;
        for _ in 0..=crate::world::DEPTH_LIMIT_MAX {
            let Some(stone) = self.tombstone(at) else {
                return self.marks_inert(at) || self.inert(at) || off_in(&self.store, at);
            };
            let active = stone.active();
            if active.on == 0 {
                return true;
            }
            let row = |c| stone.rows.iter().find(|r| r.0 == c && !active.lists(c)).map(|r| &r.1[..]);
            if at != id && row(Folder::ID).is_some() {
                return true;
            }
            let Some(p) = stone.parent else {
                return row(Name::ID).is_some_and(|n| n == bytemuck::bytes_of(&BlobRef::of(FOLDER.as_bytes())));
            };
            at = p;
        }
        false
    }
}
