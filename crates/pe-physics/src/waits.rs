//! Whom a thing still waits for (regions, step 4): for each object a list of "who, up to which frame", whose late actions could
//! still change it. The caller puts them on ([`PhysicsWorld::add_waits`]) and takes them off again
//! ([`PhysicsWorld::fulfilled`]). Physics passes them on at the end of each step and doesn't know what they mean. Opt-in
//! ([`PhysicsWorld::set_waits`]); in no hash, and no step reads them.
//!
//! **The rule** is [`PhysicsWorld::joined_to`]'s: one island, a touch or a joint, before a step or after it, and what fast
//! bodies could meet on their way. All that are joined have, for each "who", the latest frame any of them had. When they part,
//! each keeps the list. A wall is in no island: it passes on what it was given and takes over nothing. A lift or a hand is in
//! one with what it touches, and a hand also takes over from the player who carries it.
//!
//! **They go with the state:** a saved state has the lists of that moment, shared with the states before it, and a restore puts
//! them back; a part of a state has those of its objects.
//!
//! **Cost.** Nothing while there is no list. Else the bodies that are awake, or those that have a list where they are fewer:
//! never what rests without one.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use box3d_rust::contact::contact_flags;
use box3d_rust::core::NULL_INDEX;
use box3d_rust::solver_set::{AWAKE_SET, STATIC_SET, sets_slept_since};
use pe_core::idmap::{ArcRow, IdMap};
use pe_core::ids::ObjectId;

use crate::error::PhysicsError;
use crate::grouped::GroupedImage;
use crate::looked::Links;
use crate::world::PhysicsWorld;

/// Late actions of `who`, stamped up to frame `until`, could still change the thing that has this. The numbers are the
/// caller's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Wait {
    pub who: u32,
    pub until: u64,
}

/// One list, by `who`, each once. Shared by all that got it together.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WaitList(Vec<Wait>);

impl ArcRow for WaitList {
    type Sum = ();
    fn sum(&self) {}
}

/// Both lists in one, the later frame for each `who`.
fn merged(a: &[Wait], b: &[Wait]) -> Vec<Wait> {
    in_order(&[a, b].concat())
}

/// `waits` as a list: by `who`, the later frame of two.
fn in_order(waits: &[Wait]) -> Vec<Wait> {
    let mut out = waits.to_vec();
    out.sort_unstable_by_key(|w| (w.who, std::cmp::Reverse(w.until)));
    out.dedup_by_key(|w| w.who);
    out
}

/// The lists as a state has them.
#[derive(Clone, Debug, Default)]
pub(crate) struct WaitState {
    lists: IdMap<Arc<WaitList>>,
    /// Objects whose list the caller changed since the last spread: those beside them may not have it yet.
    fresh: BTreeSet<ObjectId>,
}

impl WaitState {
    pub(crate) fn of(&self, id: ObjectId) -> &[Wait] {
        self.lists.get(&id).map_or(&[], |l| &l.0)
    }

    /// Adds `waits` to `id`'s list. Whether that changed it.
    fn add(&mut self, id: ObjectId, waits: &[Wait]) -> bool {
        let was = self.of(id);
        let now = merged(was, waits);
        if now == was {
            return false;
        }
        self.lists.insert(id, Arc::new(WaitList(now)));
        self.fresh.insert(id);
        true
    }

    pub(crate) fn remove(&mut self, id: ObjectId) {
        self.fresh.remove(&id);
        if self.lists.contains_key(&id) {
            self.lists.remove(&id);
        }
    }

    /// The lists of `ids` alone.
    pub(crate) fn only<'a>(&self, ids: impl Iterator<Item = &'a ObjectId>) -> WaitState {
        let mut out = WaitState::default();
        if self.lists.is_empty() {
            return out;
        }
        for id in ids {
            if let Some(list) = self.lists.get(id) {
                out.lists.insert(*id, Arc::clone(list));
            }
            if self.fresh.contains(id) {
                out.fresh.insert(*id);
            }
        }
        out
    }

    /// This one with `gone`'s lists taken out and `other`'s put in. One that both have (a wall) has both in one; what leans
    /// on it here or there may not know the other's part yet, so it is passed on afresh.
    pub(crate) fn replaced<'a>(&self, gone: impl Iterator<Item = &'a ObjectId>, other: &WaitState) -> WaitState {
        let mut out = self.clone();
        if !out.lists.is_empty() {
            gone.for_each(|id| out.remove(*id));
        }
        out.take_in(other);
        out
    }

    fn take_in(&mut self, other: &WaitState) {
        for (id, list) in &other.lists {
            if self.lists.get(id).is_some_and(|mine| mine.0 != list.0) {
                self.add(*id, &list.0);
                self.fresh.insert(*id);
            } else {
                self.lists.insert(*id, Arc::clone(list));
            }
        }
        self.fresh.extend(&other.fresh);
    }

    /// Takes out whatever `done` says is here by now.
    fn prune(&mut self, done: &BTreeMap<u32, u64>) {
        let late = |w: &Wait| done.get(&w.who).is_none_or(|&d| w.until > d);
        // Lists stay shared: each is changed once.
        let mut seen: BTreeMap<*const WaitList, Option<Arc<WaitList>>> = BTreeMap::new();
        let mut changed: Vec<(ObjectId, Option<Arc<WaitList>>)> = Vec::new();
        for (&id, list) in &self.lists {
            if list.0.iter().all(late) {
                continue;
            }
            let now = seen.entry(Arc::as_ptr(list)).or_insert_with(|| {
                let left: Vec<Wait> = list.0.iter().copied().filter(late).collect();
                (!left.is_empty()).then(|| Arc::new(WaitList(left)))
            });
            changed.push((id, now.clone()));
        }
        for (id, now) in changed {
            match now {
                Some(list) => {
                    self.lists.insert(id, list);
                }
                None => self.remove(id),
            }
        }
    }
}

/// The lists one search came by, each allocation once.
#[derive(Default)]
struct Found {
    lists: Vec<Arc<WaitList>>,
    known: BTreeSet<*const WaitList>,
}

impl Found {
    fn note(&mut self, list: Option<&Arc<WaitList>>) {
        if let Some(list) = list
            && self.lists.last().is_none_or(|l| !Arc::ptr_eq(l, list))
            && self.known.insert(Arc::as_ptr(list))
        {
            self.lists.push(Arc::clone(list));
        }
    }

    /// All of them in one: one of them, if it is the same.
    fn all(self) -> Option<Arc<WaitList>> {
        let first = self.lists.first()?;
        if self.lists.len() == 1 {
            return Some(Arc::clone(first));
        }
        let all = in_order(&self.lists.iter().flat_map(|l| &l.0).copied().collect::<Vec<_>>());
        Some(self.lists.iter().find(|l| l.0 == all).cloned().unwrap_or_else(|| Arc::new(WaitList(all))))
    }
}

/// A world's lists, when on.
#[derive(Debug, Default)]
pub(crate) struct Waits {
    pub(crate) now: WaitState,
    /// What the last step joined and may not be joined now, with the player moves before it; kept until the next one begins,
    /// so that [`PhysicsWorld::spread_waits`] can be called again after it.
    links: Links,
    /// A step has spread `links`: whatever is noted next begins the next step.
    spread: bool,
    /// Up to which frame each one's actions are all here. This machine's knowledge, so it is in no state.
    done: BTreeMap<u32, u64>,
    /// By body index: the last search that came by it. Grown only.
    seen: Vec<u32>,
    search: u32,
}

impl Waits {
    pub(crate) fn note(&mut self, links: Links) {
        if std::mem::take(&mut self.spread) {
            self.links = Links::default();
        }
        self.links.add(links);
    }

    fn knows(&mut self, who: u32, until: u64) {
        let known = self.done.entry(who).or_insert(until);
        *known = until.max(*known);
    }

    fn prune(&mut self) {
        if !self.done.is_empty() {
            self.now.prune(&self.done);
        }
    }
}

impl PhysicsWorld {
    /// Switches the lists on, with none, or off.
    pub fn set_waits(&mut self, on: bool) {
        self.waits = on.then(Box::default);
        self.set_links_noted();
    }

    /// Whether the lists are on.
    pub fn waits_on(&self) -> bool {
        self.waits.is_some()
    }

    /// `id`'s list, by `who`. Empty when off.
    pub fn waits_of(&self, id: ObjectId) -> &[Wait] {
        self.waits.as_ref().map_or(&[], |w| w.now.of(id))
    }

    /// Every object with a list, in id order. Costs what has one.
    pub fn waiting(&self) -> impl Iterator<Item = (ObjectId, &[Wait])> {
        self.waits.iter().flat_map(|w| w.now.lists.iter().map(|(&id, l)| (id, &l.0[..])))
    }

    /// `id` waits for `waits` too, the later frame for each `who`. Those beside it get them at the end of the next step, or by
    /// [`Self::spread_waits`]. Refused without a body. Nothing when off.
    pub fn add_waits(&mut self, id: ObjectId, waits: &[Wait]) -> Result<(), PhysicsError> {
        if !self.has_body(id) {
            return Err(PhysicsError::NotBound(id));
        }
        if let Some(w) = &mut self.waits {
            let late = |x: &Wait| w.done.get(&x.who).is_none_or(|&d| x.until > d);
            let waits: Vec<Wait> = in_order(waits).into_iter().filter(late).collect();
            w.now.add(id, &waits);
        }
        Ok(())
    }

    /// `id` takes over `from`'s list: a script on the one read the other, found it or called it.
    pub fn take_over_waits(&mut self, id: ObjectId, from: ObjectId) -> Result<(), PhysicsError> {
        let waits = self.waits_of(from).to_vec();
        self.add_waits(id, &waits)
    }

    /// All of `who`'s actions stamped up to frame `until` are here: nothing waits for those any more, now or after a restore.
    /// Costs what has a list.
    pub fn fulfilled(&mut self, who: u32, until: u64) {
        if let Some(w) = &mut self.waits {
            w.knows(who, until);
            w.prune();
        }
    }

    /// What the last step, or a player's move before it, read of things that rest, walls left out, in id order. A touch wakes
    /// what it touches; this doesn't. For a caller who gives lists only to what is awake: these may need one too, before
    /// [`Self::spread_waits`] is called again. Empty when off.
    pub fn read_at_rest(&self) -> Vec<ObjectId> {
        let met = self.waits.iter().flat_map(|w| w.links.joined.iter().flatten().copied());
        let rests = |id: &ObjectId| self.static_body(*id).is_none() && self.is_awake(*id) == Ok(false);
        met.filter(rests).collect::<BTreeSet<_>>().into_iter().collect()
    }

    /// The lists of a state restored, in place of this world's. A state that has them switched on switches them on here.
    pub(crate) fn put_waits(&mut self, new: Option<&WaitState>) {
        if self.waits.is_none() && new.is_some() {
            self.set_waits(true);
        }
        if let Some(w) = &mut self.waits {
            w.now = new.cloned().unwrap_or_default();
            (w.links, w.spread) = (Links::default(), false);
            w.prune();
        }
    }

    /// As [`Self::put_waits`], for `ids` alone.
    pub(crate) fn put_waits_of(&mut self, ids: &BTreeSet<ObjectId>, from: Option<&WaitState>) {
        if let Some(w) = &mut self.waits {
            w.now = w.now.replaced(ids.iter(), &from.map(|f| f.only(ids.iter())).unwrap_or_default());
            w.prune();
        }
    }

    /// The lists of what [`Self::put_in`] put in.
    pub(crate) fn add_waits_of(&mut self, part: &GroupedImage) {
        if let (Some(w), Some(new)) = (&mut self.waits, &part.waits) {
            w.now.take_in(new);
            w.prune();
        }
    }

    /// On, with what `old` knows of whose actions are here, for a world that takes `old`'s place.
    pub(crate) fn take_waits_place(&mut self, old: &Waits) {
        if self.waits.is_none() {
            self.set_waits(true);
        }
        if let Some(w) = &mut self.waits {
            old.done.iter().for_each(|(&who, &until)| w.knows(who, until));
            w.prune();
        }
    }

    /// Before `id`'s body goes: those it touches or is joined to take over its list, as they would have at the next spread.
    pub(crate) fn hand_on_waits(&mut self, id: ObjectId) {
        // One that was given a list just now may have it from beyond `id`, and the other way round.
        if let Some(spread) = self.waits.as_ref().filter(|w| !w.now.fresh.is_empty()).map(|w| w.spread) {
            self.spread_waits();
            // What the next step has noted so far (a player's move) stays for its end.
            self.waits.as_mut().expect("on").spread = spread;
        }
        let list = self.waits_of(id).to_vec();
        let Some(b) = self.index_of(id).filter(|_| !list.is_empty()) else { return };
        let mut beside = Vec::new();
        self.each_beside(b, |o| beside.extend(self.objects.get(&(o + 1)).copied()));
        beside.retain(|&o| self.static_body(o).is_none());
        if let Some(w) = &mut self.waits {
            for o in beside {
                w.now.add(o, &list);
            }
        }
    }

    /// Each body that `b` touches or is joined to, by index, perhaps twice.
    fn each_beside(&self, b: i32, mut f: impl FnMut(i32)) {
        let w = &self.world;
        let mut key = w.bodies[b as usize].head_contact_key;
        while key != NULL_INDEX {
            let contact = &w.contacts[(key >> 1) as usize];
            if contact.flags & contact_flags::TOUCHING != 0 {
                f(contact.edges[(1 - (key & 1)) as usize].body_id);
            }
            key = contact.edges[(key & 1) as usize].next_key;
        }
        let mut key = w.bodies[b as usize].head_joint_key;
        while key != NULL_INDEX {
            let edges = &w.joints[(key >> 1) as usize].edges;
            f(edges[(1 - (key & 1)) as usize].body_id);
            key = edges[(key & 1) as usize].next_key;
        }
    }

    /// Passes the lists on among all that are joined ([module docs](self)). Every step ends with it; call it yourself once
    /// more after adding some, to have them passed on by what that step joined.
    pub fn spread_waits(&mut self) {
        let Some(mut w) = self.waits.take() else { return };
        w.spread = true;
        let mut starts = if w.now.lists.is_empty() { Vec::new() } else { self.wait_starts(&w) };
        while !starts.is_empty() {
            self.spread_from(&mut w, &starts);
            // Whom one hangs on may only have got its list now: it takes that over, and passes it on from there.
            let mut later = Vec::new();
            for &(id, whom) in &w.links.follows {
                let list = w.now.of(whom).to_vec();
                if w.now.add(id, &list) {
                    later.push(id);
                }
            }
            starts = self.around(later.into_iter());
        }
        w.now.fresh.clear();
        self.waits = Some(w);
    }

    fn index_of(&self, id: ObjectId) -> Option<i32> {
        self.bodies.get(&id).map(|b| b.index1 - 1)
    }

    /// The bodies of `ids`, and for a wall, those it touches.
    fn around(&self, ids: impl Iterator<Item = ObjectId>) -> Vec<i32> {
        let mut out = Vec::new();
        for id in ids {
            let Some(b) = self.index_of(id) else { continue };
            out.push(b);
            if self.static_body(id).is_some() {
                self.each_beside(b, |o| out.push(o));
            }
        }
        out
    }

    /// Where a list may have to be passed on: what is awake or fell asleep in this step (or, where they are fewer, those of
    /// them with a list), what the caller gave one, and what the step's links name. All that rest beside each other have the
    /// same already.
    fn wait_starts(&self, w: &Waits) -> Vec<i32> {
        let sets = &self.world.solver_sets;
        let mut out = self.around(w.now.fresh.iter().copied());
        out.extend(w.links.groups().flatten().filter_map(|&m| self.index_of(m)));
        let slept: Vec<i32> = sets_slept_since(&self.world, self.world.step_index.saturating_sub(1)).collect();
        let awake = &sets[AWAKE_SET as usize].body_sims;
        if w.now.lists.len() < awake.len() && w.now.lists.keys().all(|&id| self.static_body(id).is_none()) {
            let moves = |b: &i32| {
                let set = self.world.bodies[*b as usize].set_index;
                set == AWAKE_SET || slept.contains(&set)
            };
            out.extend(w.now.lists.keys().filter_map(|&id| self.index_of(id)).filter(moves));
        } else {
            let slept = slept.iter().flat_map(|&s| &sets[s as usize].body_sims);
            out.extend(awake.iter().chain(slept).map(|s| s.body_id));
        }
        out
    }

    /// Passes the lists on in everything joined to `starts`.
    fn spread_from(&self, w: &mut Waits, starts: &[i32]) {
        let Waits { now: WaitState { lists, .. }, links, seen, search, .. } = w;
        let name = |b: i32| self.objects.get(&(b + 1)).copied();
        let fixed = |b: i32| self.world.bodies[b as usize].set_index == STATIC_SET;
        *search = search.wrapping_add(1);
        if *search == 0 {
            seen.fill(0);
            *search = 1;
        }
        if seen.len() < self.world.bodies.len() {
            seen.resize(self.world.bodies.len(), 0);
        }
        let search = *search;
        let mut linked: BTreeMap<i32, Vec<usize>> = BTreeMap::new();
        // The split islands, then what met.
        let groups: Vec<&Vec<ObjectId>> = links.groups().collect();
        for (i, joined) in groups.iter().enumerate() {
            joined.iter().filter_map(|&m| self.index_of(m)).for_each(|b| linked.entry(b).or_default().push(i));
        }
        let mut islands: BTreeSet<i32> = BTreeSet::new();
        for &start in starts {
            if seen[start as usize] == search || fixed(start) {
                continue;
            }
            seen[start as usize] = search;
            let (mut left, mut members, mut found) = (vec![start], Vec::new(), Found::default());
            while let Some(b) = left.pop() {
                let Some(id) = name(b) else { continue };
                members.push(id);
                found.note(lists.get(&id));
                // `one`: in one island, not only met on the way.
                let mut meet = |o: i32, one: bool| {
                    if seen[o as usize] == search {
                        return;
                    }
                    let Some(other) = name(o) else { return };
                    if !fixed(o) && (one || self.is_moved(other)) {
                        seen[o as usize] = search;
                        left.push(o);
                    } else {
                        found.note(lists.get(&other));
                    }
                };
                self.each_beside(b, |o| meet(o, true));
                let island = self.world.bodies[b as usize].island_id;
                if island != NULL_INDEX && islands.insert(island) {
                    self.world.islands[island as usize].bodies.iter().for_each(|&o| meet(o, true));
                }
                for &i in linked.get(&b).into_iter().flatten() {
                    let one = i < links.split.len();
                    groups[i].iter().filter_map(|&m| self.index_of(m)).for_each(|o| meet(o, one));
                }
                links.follows.iter().filter(|f| f.0 == id).for_each(|f| found.note(lists.get(&f.1)));
            }
            let Some(list) = found.all() else { continue };
            for id in members {
                if lists.get(&id).is_none_or(|l| !Arc::ptr_eq(l, &list)) {
                    lists.insert(id, Arc::clone(&list));
                }
            }
        }
    }
}

impl GroupedImage {
    /// `id`'s list in this state ([`PhysicsWorld::waits_of`]).
    pub fn waits_of(&self, id: ObjectId) -> &[Wait] {
        self.waits.as_ref().map_or(&[], |w| w.of(id))
    }

    /// Every object with a list in this state, in id order: to be given on beside [`Self::part`], which has none.
    pub fn waiting(&self) -> impl Iterator<Item = (ObjectId, &[Wait])> {
        self.waits.iter().flat_map(|w| w.lists.iter().map(|(&id, l)| (id, &l.0[..])))
    }

    /// This state with `waits` added to its lists: those that came with another machine's part. Objects it doesn't have are
    /// passed over.
    pub fn with_waits(&self, waits: &[(ObjectId, Vec<Wait>)]) -> GroupedImage {
        let mut state = self.waits.clone().unwrap_or_default();
        for (id, waits) in waits.iter().filter(|(id, _)| self.holds(*id)) {
            state.add(*id, waits);
        }
        let mut out = self.clone();
        out.waits = Some(state);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(waits: &[(u32, u64)]) -> Vec<Wait> {
        waits.iter().map(|&(who, until)| Wait { who, until }).collect()
    }

    #[test]
    fn the_later_frame_counts() {
        let (a, b) = (list(&[(1, 5), (3, 9), (4, 1)]), list(&[(2, 7), (3, 8), (4, 2), (6, 1)]));
        let both = list(&[(1, 5), (2, 7), (3, 9), (4, 2), (6, 1)]);
        assert_eq!((merged(&a, &b), merged(&b, &a)), (both.clone(), both));
        assert_eq!(merged(&a, &[]), a);
        assert_eq!(in_order(&list(&[(3, 1), (1, 5), (3, 9), (1, 2)])), list(&[(1, 5), (3, 9)]));
    }

    #[test]
    fn what_is_here_by_now_goes_and_the_rest_stays_shared() {
        let id = ObjectId::from_u128;
        let mut w = WaitState::default();
        w.add(id(1), &list(&[(1, 5), (2, 7)]));
        let shared = Arc::clone(w.lists.get(&id(1)).unwrap());
        w.lists.insert(id(2), shared);
        w.add(id(3), &list(&[(1, 5)]));
        w.prune(&BTreeMap::from([(1, 5)]));
        assert_eq!((w.of(id(1)), w.of(id(3)).len()), (&list(&[(2, 7)])[..], 0));
        assert!(Arc::ptr_eq(w.lists.get(&id(1)).unwrap(), w.lists.get(&id(2)).unwrap()));
        assert_eq!(w.lists.len(), 2);
    }
}
