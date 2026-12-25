//! Which renderers draw with a material, so a changed material finds them without going over every renderer of the world
//! ([`World::drawn_with`]).
//!
//! It follows the world like [`crate::near`]: by comparing the `Renderer` rows it was made from with those of the world
//! that asks, so it is right for any copy of the world, and costs the rows that changed. It is no state: never hashed,
//! saved or sent.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex, TryLockError};

use pe_core::ObjectId;
use pe_sim::{Component, KeptRows};

use crate::components::Renderer;
use crate::world::World;

/// The index, shared by every copy of a world.
#[derive(Clone, Default)]
pub(crate) struct DrawnWith(Arc<Mutex<Option<Index>>>);

impl fmt::Debug for DrawnWith {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DrawnWith")
    }
}

#[derive(Default)]
struct Index {
    /// The rows it stands for.
    kept: Option<KeptRows>,
    /// The object each renderer's link names.
    names: BTreeMap<ObjectId, ObjectId>,
    /// The renderers that name each object.
    by: BTreeMap<ObjectId, BTreeSet<ObjectId>>,
}

impl Index {
    fn follow(&mut self, w: &World) {
        let again: Vec<ObjectId> = match &self.kept {
            // In a part: what of it is drawn here, for a display.
            None => w.store.iter::<Renderer>().map(|(id, _)| id).collect(),
            Some(kept) => w.store.changed_rows(kept, Renderer::ID),
        };
        for id in again {
            let now = w.store.get::<Renderer>(id).and_then(|r| r.material.some());
            let was = match now {
                Some(m) => self.names.insert(id, m),
                None => self.names.remove(&id),
            };
            if was == now {
                continue;
            }
            if let Some(ids) = was.and_then(|m| self.by.get_mut(&m)) {
                ids.remove(&id);
            }
            if let Some(m) = was.filter(|m| self.by.get(m).is_some_and(|ids| ids.is_empty())) {
                self.by.remove(&m);
            }
            if let Some(m) = now {
                self.by.entry(m).or_default().insert(id);
            }
        }
        self.kept = Some(w.store.keep_columns(&[Renderer::ID]));
    }
}

impl World {
    /// The renderers whose link names one of `materials`, whether that is a material or not. It costs the renderers that
    /// changed since the last call and the ones found, not all there are.
    pub fn drawn_with(&self, materials: &[ObjectId]) -> BTreeSet<ObjectId> {
        if materials.is_empty() {
            return BTreeSet::new();
        }
        let found = match self.drawn_with.0.try_lock() {
            // While this world notes what is read, or another thread has the index.
            _ if self.store.recording() => return self.drawn_with_among_all(materials),
            Err(TryLockError::WouldBlock) => return self.drawn_with_among_all(materials),
            Ok(mut index) => found(&mut index, self, materials),
            Err(TryLockError::Poisoned(e)) => found(&mut e.into_inner(), self, materials),
        };
        debug_assert_eq!(found, self.drawn_with_among_all(materials), "the renderers that draw with {materials:?}");
        found
    }

    /// [`World::drawn_with`] with no index: it goes over every renderer.
    fn drawn_with_among_all(&self, materials: &[ObjectId]) -> BTreeSet<ObjectId> {
        let materials: BTreeSet<ObjectId> = materials.iter().copied().collect();
        // In a part: what of it is drawn here, for a display.
        self.store.iter::<Renderer>().filter(|(_, r)| materials.contains(&r.material)).map(|(id, _)| id).collect()
    }
}

/// Taken out while it changes: a panic halfway leaves none, and the next call makes a new one.
fn found(index: &mut Option<Index>, w: &World, materials: &[ObjectId]) -> BTreeSet<ObjectId> {
    let mut i = index.take().unwrap_or_default();
    i.follow(w);
    let out = materials.iter().filter_map(|m| i.by.get(m)).flatten().copied().collect();
    *index = Some(i);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BlobStore, GENESIS};
    use pe_core::MemberKey;

    /// Renderers that come, go and name others, asked from states back and forth in any order: the index names the same
    /// ones as a look at all of them.
    #[test]
    fn the_index_names_the_renderers_of_any_state() {
        let oid = ObjectId::from_u128;
        let mut seed = 7u64;
        let mut next = move |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        };
        let mut w = World::new(1, BlobStore::default());
        for id in 1..=20 {
            w.create(oid(id), None, MemberKey([1; 32]), GENESIS).expect("made");
        }
        let (mut states, mut named) = (vec![w.clone()], 0);
        for _ in 0..300 {
            let id = oid(1 + u128::from(next(20)));
            match next(4) {
                0 => drop(w.store.remove::<Renderer>(id)),
                // 0 is none, and those past 20 aren't there.
                n => {
                    let r = Renderer {
                        material: oid(u128::from(next(24))),
                        active: u8::from(n > 1),
                        ..Renderer::default()
                    };
                    w.insert(id, r).expect("drawn");
                }
            }
            states.push(w.clone());
            let s = &states[next(states.len() as u64) as usize];
            let asked = [oid(1 + u128::from(next(24))), oid(1 + u128::from(next(24)))];
            let got = s.drawn_with(&asked);
            assert_eq!(got, s.drawn_with_among_all(&asked));
            named += got.len();
        }
        assert!(named > 100, "{named} were named");
    }
}
