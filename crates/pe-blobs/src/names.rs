//! What a world names, kept from one state to the next ([`Names`]): so which names came and which went costs the rows
//! that differ, not the whole world (Isolation Invariance).
//!
//! (Regions) In a part of a world an object also goes when its place does, and that says nothing about its files: others who come there
//! may have nobody else to ask. So its names are kept apart ([`Names::keeps`]) until the place is here again without it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound;
use std::sync::Arc;

use pe_core::ObjectId;
use pe_core::coords::CellKey;
use pe_sim::KeptRows;
use pe_world::here::Found;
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
    /// In a part of a world: the state itself, which says where something was that has gone since.
    last: Option<Arc<WorldSnapshot>>,
}

/// What an object named that went with its place.
#[derive(Clone, Debug)]
struct Away {
    /// Where it was. `None`: in no place, or in one that is still here, as when somebody threw it out of there.
    cell: Option<CellKey>,
    names: Vec<Named>,
}

/// How many of the objects that went with their places are looked at each time whether their place is here again without them.
const AWAY_AT_ONCE: usize = 64;

/// A name that came, and the object it is of; a script's is of none.
pub type Came = (Named, Option<ObjectId>);

/// The names of two states of one world, the present and the agreed one, each followed from state to state, and of the world beside it
/// that the player may be looking at.
#[derive(Debug, Default)]
pub struct Names {
    present: State,
    agreed: State,
    beside: State,
    /// How many places in the two states hold each name. None is held by none.
    held: BTreeMap<Named, usize>,
    /// Hashes some name of which went since [`Names::take_gone`].
    gone: BTreeSet<[u8; 32]>,
    /// The objects that went with their places, and how many of them hold each name. There are as many as this machine has come by.
    away: BTreeMap<ObjectId, Away>,
    kept: BTreeMap<Named, usize>,
    /// The last of them that was looked at.
    looked_away: Option<ObjectId>,
    /// Objects read, for tests that the cost is what differs.
    looked: u64,
}

impl Names {
    /// Brings the present state's names up to `snap`: gives those no state held before, and those of each object that is back with its
    /// place. Reads the objects whose rows differ from the state followed last, whatever lies between the two, a rollback, a place that
    /// came or a repair too; all of them the first time.
    pub fn follow_present(&mut self, snap: &Arc<WorldSnapshot>) -> Vec<Came> {
        let came = self.follow(snap, |n| &mut n.present, true);
        self.let_go(snap);
        came
    }

    /// [`Names::follow_present`] for the agreed state.
    pub fn follow_agreed(&mut self, snap: &Arc<WorldSnapshot>) -> Vec<Came> {
        self.follow(snap, |n| &mut n.agreed, false)
    }

    /// [`Names::follow_present`] for the world beside this one that the player is looking at, or `None` once they aren't: that costs
    /// what it named.
    pub fn follow_beside(&mut self, snap: Option<&Arc<WorldSnapshot>>) -> Vec<Came> {
        let Some(snap) = snap else {
            let was = std::mem::take(&mut self.beside);
            was.objects.values().chain([&was.scripts]).for_each(|names| self.swap(names, &[], None, &mut Vec::new()));
            return Vec::new();
        };
        self.follow(snap, |n| &mut n.beside, true)
    }

    /// `shown`: a state that this machine shows, and no older one.
    fn follow(&mut self, snap: &Arc<WorldSnapshot>, of: impl Fn(&mut Names) -> &mut State, shown: bool) -> Vec<Came> {
        let mut new = Vec::new();
        let differ = snap.blob_rows_changed(&of(self).rows);
        of(self).rows = snap.blob_rows();
        let last = std::mem::replace(&mut of(self).last, (shown && !snap.is_whole()).then(|| snap.clone()));
        let mut places = None;
        self.looked += differ.len() as u64;
        for id in differ {
            let now = of_object(snap, id);
            let was = match now.is_empty() {
                true => of(self).objects.remove(&id),
                false => of(self).objects.insert(id, now.clone()),
            };
            let was = was.unwrap_or_default();
            if shown && !snap.is_whole() {
                if !now.is_empty() {
                    if self.is_back(&id) {
                        new.extend(now.iter().map(|n| (*n, Some(id))));
                    }
                } else if !was.is_empty() && snap.find(id) == Found::NotHere {
                    let places = places.get_or_insert_with(|| last.as_ref().map(|l| l.places()));
                    let cell = places.as_ref().and_then(|p| p.cell(id)).filter(|c| !snap.has_cell(c));
                    self.goes_away(id, Away { cell, names: was.clone() });
                }
            }
            self.swap(&was, &now, Some(id), &mut new);
        }
        let now = of_scripts(snap);
        let was = std::mem::replace(&mut of(self).scripts, now.clone());
        self.swap(&was, &now, None, &mut new);
        new
    }

    /// `id` went with its place: what it named is kept, and what it named when it went before isn't any more.
    fn goes_away(&mut self, id: ObjectId, away: Away) {
        away.names.iter().for_each(|n| *self.kept.entry(*n).or_default() += 1);
        self.is_back(&id);
        self.away.insert(id, away);
    }

    /// Whether `id` was away. What it named then is no longer kept.
    fn is_back(&mut self, id: &ObjectId) -> bool {
        let Some(away) = self.away.remove(id) else { return false };
        for n in away.names {
            let kept = self.kept.get_mut(&n).expect("what is away is counted");
            *kept -= 1;
            if *kept == 0 {
                self.kept.remove(&n);
                self.gone.insert(n.r.hash);
            }
        }
        true
    }

    /// Of those away, the ones that are gone, or whose place is here again without them: it may have been deleted or have gone elsewhere
    /// meanwhile, and nobody told this machine. A few at a time: one that is kept for longer is only given to somebody who names it.
    fn let_go(&mut self, snap: &WorldSnapshot) {
        let after = self.looked_away.map_or(Bound::Unbounded, Bound::Excluded);
        let some: Vec<ObjectId> = self.away.range((after, Bound::Unbounded)).map(|a| *a.0).take(AWAY_AT_ONCE).collect();
        // From the beginning again after the last.
        self.looked_away = some.last().copied().filter(|_| some.len() == AWAY_AT_ONCE);
        for id in some {
            let is_back = self.away[&id].cell.is_some_and(|c| snap.has_cell(&c));
            if is_back || snap.find(id) != Found::NotHere {
                self.is_back(&id);
            }
        }
    }

    /// One place holds `now` instead of `was`. What it holds still never goes in between.
    fn swap(&mut self, was: &[Named], now: &[Named], of: Option<ObjectId>, new: &mut Vec<Came>) {
        for n in now {
            let held = self.held.entry(*n).or_default();
            *held += 1;
            if *held == 1 {
                new.push((*n, of));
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

    /// Whether a state names the blob with this hash, as a file or not.
    pub fn holds(&self, hash: &[u8; 32]) -> bool {
        named_so(&self.held, hash).next().is_some()
    }

    /// What names the blob with this hash and isn't here, since its place isn't: as a file, as something else, or both.
    pub fn keeps(&self, hash: &[u8; 32]) -> impl Iterator<Item = Named> + '_ {
        named_so(&self.kept, hash)
    }

    /// The hashes some name of which went since the last call: most are held no more ([`Names::holds`]), nor kept ([`Names::keeps`]).
    pub fn take_gone(&mut self) -> BTreeSet<[u8; 32]> {
        std::mem::take(&mut self.gone)
    }

    /// How many objects were read so far.
    pub fn looked(&self) -> u64 {
        self.looked
    }
}

fn named_so<'a>(names: &'a BTreeMap<Named, usize>, hash: &[u8; 32]) -> impl Iterator<Item = Named> + use<'a> {
    let hash = *hash;
    let first = Named { r: BlobRef { hash, len: 0 }, file: false };
    names.range(first..).map(|(n, _)| *n).take_while(move |n| n.r.hash == hash)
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
            let new: Vec<Named> = new.into_iter().map(|n| n.0).collect();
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

    /// Objects 1 km apart, each drawn with a mesh of its own.
    fn far_apart(n: u128) -> World {
        let mut w = World::new(1, BlobStore::default());
        for k in 0..n {
            put(&mut w, k, named(k as u64), None);
            let at = pe_seams::Offset([1_000.0 * k as f64 + 3.0, 0.0, 0.0]);
            let at = pe_seams::Pos::ORIGIN.checked_add(at).expect("in range");
            w.insert(oid(k), pe_sim::Transform::at(at)).expect("its place");
        }
        w
    }

    /// What a machine has that has only these objects, in the places of `there`.
    fn part(w: &World, has: &[u128], there: &[u128]) -> Arc<WorldSnapshot> {
        use pe_world::here::{CellState, Here, Known};
        let places = snap(w).places();
        let mut here = Here::only_from(pe_core::coords::MAX_LEVEL + 1);
        for n in there {
            let state = CellState::Whole { since: Frame(0) };
            here.set(places.cell(oid(*n)).expect("a cell"), Known { state, within: true });
        }
        let mut p = w.part(has.iter().map(|n| oid(*n))).expect("a part");
        p.set_here(here);
        p.snapshot(Frame(0))
    }

    /// (Regions) What an object names is kept while its place isn't here, comes again with it, and is let go once the place is here without
    /// the object. Red with what went with its place taken for deleted, and with nothing ever let go.
    #[test]
    fn what_went_with_its_place_is_kept_until_the_place_is_back_without_it() {
        let w = far_apart(3);
        let hash = |n: u64| named(n).hash;
        let kept = |names: &Names, n: u64| names.keeps(&hash(n)).any(|k| k.r == named(n));
        let mut names = Names::default();
        names.follow_present(&part(&w, &[0, 1], &[0, 1]));
        names.follow_agreed(&part(&w, &[0, 1], &[0, 1]));
        // They walk on.
        let came = names.follow_present(&part(&w, &[1, 2], &[1, 2]));
        assert!(came.contains(&(Named { r: named(2), file: false }, Some(oid(2)))), "{came:?}");
        names.follow_agreed(&part(&w, &[1, 2], &[1, 2]));
        assert!(!names.holds(&hash(0)) && kept(&names, 0) && !kept(&names, 1));
        assert!(names.take_gone().contains(&hash(0)), "it is looked at whether its bytes are here");
        // Back again: it is told once more, though it never went for good.
        let came = names.follow_present(&part(&w, &[0, 1], &[0, 1]));
        assert!(came.contains(&(Named { r: named(0), file: false }, Some(oid(0)))), "{came:?}");
        assert!(names.holds(&hash(0)) && !kept(&names, 0) && kept(&names, 2));
        // Away again, and in the meantime somebody took it elsewhere, or deleted it.
        names.follow_present(&part(&w, &[1], &[1]));
        assert!(kept(&names, 0));
        names.take_gone();
        names.follow_present(&part(&w, &[1], &[0, 1]));
        assert!(!kept(&names, 0) && kept(&names, 2), "the place of 2 isn't here yet");
        assert!(names.take_gone().contains(&hash(0)));
        // Thrown out of a place that stays: this machine may be the only one with its files yet.
        names.follow_present(&part(&w, &[0, 1], &[0, 1]));
        names.follow_present(&part(&w, &[1], &[0, 1]));
        assert!(kept(&names, 0));
        // In a world that is here whole, what isn't there is gone.
        let mut names = Names::default();
        names.follow_present(&snap(&w));
        names.follow_present(&snap(&far_apart(2)));
        assert!(!kept(&names, 2) && names.take_gone().contains(&hash(2)));
    }

    /// Isolation Invariance: a place that comes in costs what is in it, however much is here already.
    #[test]
    fn a_place_that_comes_in_costs_what_is_in_it() {
        let cost = |n: u128| {
            let w = far_apart(n + 1);
            let all: Vec<u128> = (0..=n).collect();
            let mut names = Names::default();
            names.follow_present(&part(&w, &all[..all.len() - 1], &[0]));
            let looked = names.looked();
            assert_eq!(names.follow_present(&part(&w, &all, &[0, n])).len(), 1);
            let came = names.looked() - looked;
            names.follow_present(&part(&w, &all, &[0, n]));
            (came, names.looked() - looked - came)
        };
        assert_eq!([cost(10), cost(1_000)], [(1, 0); 2], "one object came, and then none");
    }
}
