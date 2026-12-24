//! What a world names, kept from one state to the next ([`Names`]): so which names came and which went costs the rows
//! that differ, not the whole world (Isolation Invariance).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use pe_core::ObjectId;
use pe_sim::KeptRows;
use pe_world::{BlobRef, WorldSnapshot};

use crate::refs::{Named, of_object, of_scripts};

/// The names one state holds.
#[derive(Debug, Default)]
struct State {
    /// Its rows that can name a blob, to compare the next state with.
    rows: KeptRows,
    /// The objects that name something, and what.
    objects: HashMap<ObjectId, Vec<Named>>,
    /// What the scripts' tables name: at most `MAX_SCRIPTS` of each, so they are read whole.
    scripts: Vec<Named>,
}

/// The names of two states of one world, the present and the agreed one, each followed from state to state.
#[derive(Debug, Default)]
pub struct Names {
    present: State,
    agreed: State,
    /// How many places in the two states hold each name. None is held by none.
    held: BTreeMap<Named, usize>,
    /// Hashes some name of which went since [`Names::take_gone`].
    gone: BTreeSet<[u8; 32]>,
    /// Objects read, for tests that the cost is what differs.
    looked: u64,
}

impl Names {
    /// Brings the present state's names up to `snap`: gives those neither state held before. Reads the objects whose rows
    /// differ from the state followed last, whatever lies between the two, a rollback or a repair too; all of them the
    /// first time.
    pub fn follow_present(&mut self, snap: &WorldSnapshot) -> Vec<Named> {
        self.follow(snap, |n| &mut n.present)
    }

    /// [`Names::follow_present`] for the agreed state.
    pub fn follow_agreed(&mut self, snap: &WorldSnapshot) -> Vec<Named> {
        self.follow(snap, |n| &mut n.agreed)
    }

    fn follow(&mut self, snap: &WorldSnapshot, of: impl Fn(&mut Names) -> &mut State) -> Vec<Named> {
        let mut new = Vec::new();
        let differ = snap.blob_rows_changed(&of(self).rows);
        of(self).rows = snap.blob_rows();
        self.looked += differ.len() as u64;
        for id in differ {
            let now = of_object(snap, id);
            let was = match now.is_empty() {
                true => of(self).objects.remove(&id),
                false => of(self).objects.insert(id, now.clone()),
            };
            self.swap(&was.unwrap_or_default(), &now, &mut new);
        }
        let now = of_scripts(snap);
        let was = std::mem::replace(&mut of(self).scripts, now.clone());
        self.swap(&was, &now, &mut new);
        new
    }

    /// One place holds `now` instead of `was`. What it holds still never goes in between.
    fn swap(&mut self, was: &[Named], now: &[Named], new: &mut Vec<Named>) {
        for n in now {
            let held = self.held.entry(*n).or_default();
            *held += 1;
            if *held == 1 {
                new.push(*n);
            }
        }
        for n in was {
            let held = self.held.get_mut(n).expect("what a place holds is counted");
            *held -= 1;
            if *held == 0 {
                self.held.remove(n);
                self.gone.insert(n.r.hash);
            }
        }
    }

    /// Every name either state holds, each once.
    #[cfg(test)]
    fn all(&self) -> impl Iterator<Item = Named> + '_ {
        self.held.keys().copied()
    }

    /// Whether either state names the blob with this hash, as a file or not.
    pub fn holds(&self, hash: &[u8; 32]) -> bool {
        let first = Named { r: BlobRef { hash: *hash, len: 0 }, file: false };
        self.held.range(first..).next().is_some_and(|(n, _)| n.r.hash == *hash)
    }

    /// The hashes some name of which went since the last call: most are held no more ([`Names::holds`]).
    pub fn take_gone(&mut self) -> BTreeSet<[u8; 32]> {
        std::mem::take(&mut self.gone)
    }

    /// How many objects were read so far.
    pub fn looked(&self) -> u64 {
        self.looked
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refs::of_snapshot;
    use pe_core::{EntryRef, Frame, Hash, MemberKey};
    use pe_seams::Version;
    use pe_world::components::{File, Renderer};
    use pe_world::{BlobStore, World};

    /// From 0 on: the id 0 is no object's.
    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128((n + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835))
    }

    fn named(n: u64) -> BlobRef {
        BlobRef::of(&n.to_le_bytes())
    }

    fn put(w: &mut World, n: u128, mesh: BlobRef, file: Option<BlobRef>) {
        if !w.store().exists(oid(n)) {
            w.create(oid(n), None, MemberKey::LOGIC, Version { entry: EntryRef(Hash([0; 32])), op: 0 }).expect("made");
        }
        w.insert(oid(n), Renderer { mesh, ..Renderer::default() }).expect("its looks");
        if let Some(content) = file {
            w.insert(oid(n), File { content, ..File::default() }).expect("its file");
        }
    }

    fn snap(w: &World) -> std::sync::Arc<WorldSnapshot> {
        w.snapshot(Frame(0))
    }

    /// Between any two of many states, forth and back again, so that objects go too: the names are those of a search
    /// through both states, and what came and what went is told.
    #[test]
    fn the_names_kept_are_those_a_search_finds() {
        let mut s = 5u64;
        let mut next = |n: u64| {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (s >> 33) % n
        };
        let mut w = World::new(1, BlobStore::default());
        let mut states = vec![snap(&w)];
        for _ in 0..40 {
            for _ in 0..next(12) {
                // Few names, so that many objects hold the same, and some none. A blob is one name as a mesh and another as
                // a file.
                let mesh = if next(4) == 0 { BlobRef::NONE } else { named(next(9)) };
                let file = (next(3) == 0).then(|| named(next(9)));
                put(&mut w, u128::from(next(60)), mesh, file);
            }
            states.push(snap(&w));
        }
        let mut names = Names::default();
        let mut before: BTreeSet<Named> = BTreeSet::new();
        let mut went = 0;
        for _ in 0..400 {
            let (p, a) = (&states[next(41) as usize], &states[next(41) as usize]);
            let mut new = names.follow_present(p);
            new.extend(names.follow_agreed(a));
            let is: BTreeSet<Named> = of_snapshot(p).into_iter().chain(of_snapshot(a)).collect();
            assert_eq!(names.all().collect::<BTreeSet<_>>(), is);
            let gone = names.take_gone();
            for n in is.difference(&before) {
                assert!(new.contains(n), "{n:?} came");
            }
            for n in before.difference(&is) {
                assert!(gone.contains(&n.r.hash), "{n:?} went");
                went += 1;
            }
            for k in 0..9 {
                let h = named(k).hash;
                assert_eq!(names.holds(&h), is.iter().any(|n| n.r.hash == h));
            }
            before = is;
        }
        assert!(went > 100, "names went: {went}");
    }

    /// Isolation Invariance: after one object changed, one object is read, in a small world and in a large one, though
    /// each object of either names a blob of its own.
    #[test]
    fn a_change_costs_the_objects_it_changed() {
        let cost = |n: u128| {
            let mut w = World::new(1, BlobStore::default());
            (0..n).for_each(|k| put(&mut w, k, named(k as u64), None));
            let mut names = Names::default();
            assert_eq!(names.follow_present(&snap(&w)).len() as u128, n);
            names.follow_agreed(&snap(&w));
            let (looked, walked) = (names.looked(), pe_core::idmap::visits());
            put(&mut w, 7, named(1 << 40), None);
            assert_eq!(names.follow_present(&snap(&w)).len(), 1);
            assert!(names.follow_agreed(&snap(&w)).is_empty(), "the present had it");
            assert_eq!(names.take_gone(), [named(7).hash].into());
            (names.looked() - looked, pe_core::idmap::visits() - walked)
        };
        let (small, large) = (cost(300), cost(10_000));
        assert_eq!((small.0, large.0), (2, 2), "one object in each of the two states");
        assert!(large.1 <= 3 * small.1 + 20, "nodes walked: {} and {}", small.1, large.1);
    }
}
