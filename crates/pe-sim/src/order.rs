//! The order of an object's children: each child has its own [`Place`] in its [`Node`](crate::Node) row, and [`Lists`] keeps
//! them sorted beside the rows. No object's row says anything about its siblings or its children, so making, moving or
//! deleting an object changes no other object (world-model.md 3.3).

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use pe_core::idmap::{ArcRow, Iter, Row};
use pe_core::{IdMap, ObjectId};

/// Where an object stands among its parent's children: they go by their places, and by their ids where two are equal. All
/// zero for an object without a parent.
///
/// As one number, from the top: 40 bits of the step at which it was given, 8 of its giver, 8 of the giver's entry, 24 that
/// count within the entry, and 48 of room for the places between it and the next one. So whoever puts something last needs
/// to know nothing of what is there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct Place {
    hi: u64,
    lo: u64,
}

const STEP_BITS: u32 = 40;
const NUMBER_BITS: u32 = 24;
const ROOM_BITS: u32 = 48;
/// The distance of two places given one after the other.
const ROOM: u128 = 1 << ROOM_BITS;

impl Place {
    pub const NONE: Place = Place { hi: 0, lo: 0 };

    pub const fn from_u128(n: u128) -> Place {
        Place { hi: (n >> 64) as u64, lo: n as u64 }
    }

    pub const fn to_u128(self) -> u128 {
        (self.hi as u128) << 64 | self.lo as u128
    }

    /// The `n`-th place, from 0, that entry `seq` of the giver `by` gives at `step`: behind all that were given at an
    /// earlier step, and behind the entry's own before it.
    pub fn last(step: u64, by: u8, seq: u64, n: u32) -> Place {
        let step = step.min((1 << STEP_BITS) - 1) as u128;
        let n = (n as u128 + 1).min((1 << NUMBER_BITS) - 1);
        let up = u128::BITS - STEP_BITS;
        Place::from_u128(step << up | (by as u128) << (up - 8) | (seq as u8 as u128) << (up - 16) | n << ROOM_BITS)
    }

    /// The step at which it was given; that of the lower of its neighbours, about, for one between two.
    pub const fn step(self) -> u64 {
        self.hi >> (64 - STEP_BITS)
    }

    /// The first place behind `before`, with room between them.
    pub fn after(before: Option<Place>) -> Place {
        Place::from_u128(before.map_or(0, Place::to_u128).saturating_add(ROOM))
    }

    /// A place between the two, or before `after` alone; `None` if there is no room.
    pub fn between(before: Option<Place>, after: Option<Place>) -> Option<Place> {
        let p = before.map_or(0, Place::to_u128);
        let Some(q) = after.map(Place::to_u128) else {
            return Some(Place::after(before)).filter(|m| m.to_u128() > p);
        };
        let gap = q.checked_sub(p)?;
        // Before the first one, there is most room right beside it.
        let m = if before.is_none() && gap > ROOM { q - ROOM } else { p + gap / 2 };
        (m > p).then_some(Place::from_u128(m))
    }

    fn key(self) -> ObjectId {
        ObjectId::from_u128(self.to_u128())
    }
}

/// The children at one place: one, but for those that entries put there which didn't know of each other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum At {
    One(ObjectId),
    /// Rising.
    More(Arc<[ObjectId]>),
}

impl At {
    fn ids(&self) -> &[ObjectId] {
        match self {
            At::One(id) => std::slice::from_ref(id),
            At::More(ids) => ids,
        }
    }

    fn of(mut ids: Vec<ObjectId>) -> Option<At> {
        ids.sort_unstable();
        match ids[..] {
            [] => None,
            [id] => Some(At::One(id)),
            _ => Some(At::More(ids.into())),
        }
    }
}

impl Row for At {
    type Sum = ();
    fn sum(&self) {}
    fn same(&self, other: &Self) -> bool {
        self == other
    }
}

/// One parent's children by their places.
#[derive(Clone, Debug, Default)]
struct List {
    at: IdMap<At>,
    count: usize,
    /// [`Lists::mark`].
    mark: u128,
}

impl ArcRow for List {
    type Sum = ();
    fn sum(&self) {}
}

/// `child`'s part of its parent's [`crate::SimStore::children_mark`], which is the wrapping sum of them all: so whoever
/// knows which children came and went can work out the mark of another set.
pub fn child_mark(child: ObjectId) -> u128 {
    mixed(child)
}

/// A child's part of its parent's [`Lists::mark`]: mixed, so the parts of small ids don't add up to each other's.
fn mixed(id: ObjectId) -> u128 {
    let x = id.to_u128().wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835);
    (x ^ (x >> 67)).wrapping_mul(0xd6e8_feb8_6659_fd93_2545_f491_4f6c_dd1d)
}

/// The children of every object that has some, sorted. Never hashed, saved or sent: it follows from the `Node` rows, and
/// whatever writes one of those keeps it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Lists(IdMap<Arc<List>>);

impl Lists {
    /// Those of `children`: each with its parent and its place.
    pub fn of(children: impl IntoIterator<Item = (ObjectId, ObjectId, Place)>) -> Lists {
        let mut all: Vec<(ObjectId, Place, ObjectId)> = children.into_iter().map(|(c, p, at)| (p, at, c)).collect();
        all.sort_unstable();
        let list = |rows: &[(ObjectId, Place, ObjectId)]| {
            let same = rows.chunk_by(|a, b| a.1 == b.1);
            let at = same.filter_map(|r| Some((r[0].1.key(), At::of(r.iter().map(|x| x.2).collect())?))).collect();
            let mark = rows.iter().fold(0u128, |m, r| m.wrapping_add(mixed(r.2)));
            (rows[0].0, Arc::new(List { at, count: rows.len(), mark }))
        };
        Lists(all.chunk_by(|a, b| a.0 == b.0).map(list).collect())
    }

    /// Changes `parent`'s list in place. One that has become empty goes.
    fn change(&mut self, parent: ObjectId, f: impl FnOnce(&mut List)) {
        if !self.0.contains_key(&parent) {
            self.0.insert(parent, Arc::default());
        }
        let Some((rows, i)) = self.0.leaf_mut(&parent) else { return };
        let list = Arc::make_mut(&mut rows[i].1);
        f(list);
        if list.count == 0 {
            self.0.remove(&parent);
        }
    }

    pub fn insert(&mut self, parent: ObjectId, child: ObjectId, place: Place) {
        if self.has(parent, child, place) {
            return;
        }
        self.change(parent, |l| {
            let key = place.key();
            let there = l.at.get(&key).map(At::ids).unwrap_or_default();
            let at = At::of(there.iter().copied().chain([child]).collect()).expect("not empty");
            l.at.insert(key, at);
            l.count += 1;
            l.mark = l.mark.wrapping_add(mixed(child));
        });
    }

    pub fn remove(&mut self, parent: ObjectId, child: ObjectId, place: Place) {
        if !self.has(parent, child, place) {
            return;
        }
        self.change(parent, |l| {
            let key = place.key();
            let there = l.at.get(&key).map(At::ids).unwrap_or_default();
            match At::of(there.iter().copied().filter(|&c| c != child).collect()) {
                Some(at) => drop(l.at.insert(key, at)),
                None => drop(l.at.remove(&key)),
            }
            l.count -= 1;
            l.mark = l.mark.wrapping_sub(mixed(child));
        });
    }

    pub fn has(&self, parent: ObjectId, child: ObjectId, place: Place) -> bool {
        let at = self.0.get(&parent).and_then(|l| l.at.get(&place.key()));
        at.is_some_and(|a| a.ids().contains(&child))
    }

    pub fn iter(&self, parent: ObjectId) -> ListIter<'_> {
        ListIter { at: self.0.get(&parent).map(|l| l.at.iter()).unwrap_or_default(), more: &[] }
    }

    /// A mark of which children `parent` has, whatever their order: 0 for none. It costs a lookup.
    pub fn mark(&self, parent: ObjectId) -> u128 {
        self.0.get(&parent).map_or(0, |l| l.mark)
    }

    /// The last child of `parent` that isn't `child`.
    pub fn last_but(&self, parent: ObjectId, child: ObjectId) -> Option<ObjectId> {
        let l = self.0.get(&parent)?;
        let back = (1..=l.at.len()).filter_map(|k| Some(l.at.nth(l.at.len() - k)?.1.ids()));
        back.flat_map(|ids| ids.iter().rev().copied()).find(|&c| c != child)
    }

    /// The first child of `parent`, and the one that follows `child`, which stands at `place`: for a check that goes round.
    pub fn near(&self, parent: ObjectId, child: ObjectId, place: Place) -> [Option<(ObjectId, Place)>; 2] {
        let Some(l) = self.0.get(&parent) else { return [None; 2] };
        let first_of = |r: Option<(&ObjectId, &At)>| {
            r.and_then(|(at, a)| Some((*a.ids().first()?, Place::from_u128(at.to_u128()))))
        };
        let here = l.at.get(&place.key()).map(At::ids).unwrap_or_default();
        let next = here.iter().find(|c| **c > child).map(|&c| (c, place));
        [first_of(l.at.iter().next()), next.or_else(|| first_of(l.at.iter_after(place.key()).next()))]
    }
}

/// One parent's children in their order.
#[derive(Clone)]
pub(crate) struct ListIter<'a> {
    at: Iter<'a, Vec<(ObjectId, At)>>,
    more: &'a [ObjectId],
}

impl Iterator for ListIter<'_> {
    type Item = ObjectId;
    fn next(&mut self) -> Option<ObjectId> {
        if self.more.is_empty() {
            self.more = self.at.next()?.1.ids();
        }
        let (&first, rest) = self.more.split_first()?;
        self.more = rest;
        Some(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SimStore;
    use pe_core::idmap::visits;

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835))
    }

    fn store(n: u128) -> (SimStore, Vec<ObjectId>) {
        let mut s = SimStore::new(Arc::new(crate::Registry::new()), 0);
        let ids: Vec<ObjectId> = (1..=n).map(oid).collect();
        ids.iter().for_each(|&id| s.create(id).expect("made"));
        (s, ids)
    }

    fn some(n: u128) -> Option<Place> {
        Some(Place::from_u128(n))
    }

    /// The places entries give rise with the step, then within the entry; one between two is between them, until there is no
    /// room.
    #[test]
    fn places_rise_and_have_room_between_them() {
        let p = |step, seq, n| Place::last(step, 7, seq, n);
        let rising =
            [p(0, 0, 0), p(0, 0, 1), p(0, 0, 70_000), p(0, 1, 0), p(1, 0, 0), p(1 << 39, 0, 0), p(u64::MAX, 0, 0)];
        assert!(rising.is_sorted_by(|a, b| a < b) && rising[0] > Place::NONE);
        assert_eq!((p(12_345, 0, 9).step(), p(u64::MAX, 0, 0).step()), (12_345, (1 << 40) - 1));
        let (a, mut b) = (p(5, 0, 0), p(5, 0, 1));
        let mut n = 0;
        while let Some(m) = Place::between(Some(a), Some(b)) {
            assert!(a < m && m < b);
            (b, n) = (m, n + 1);
        }
        assert_eq!(n, 48);
        assert_eq!(Place::between(Some(a), Some(a)), None);
        assert_eq!(Place::between(None, some(1)), None);
        assert_eq!(Place::between(some(u128::MAX), None), None);
        assert!(Place::between(None, Some(a)) < Some(a) && Place::between(Some(a), None) > Some(a));
    }

    /// Children put at one index again and again, at both ends, anywhere, and taken out: the order is the plain list's, and
    /// so is what is worked out of the rows alone.
    #[test]
    fn the_order_is_the_plain_list_s() {
        for kind in 0..4u64 {
            let mut seed: u64 = 0x9e37_79b9_7f4a_7c15 + kind;
            let mut next = move |n: usize| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed % n as u64) as usize
            };
            let (mut s, ids) = store(700);
            let parent = ids[0];
            let mut truth: Vec<ObjectId> = Vec::new();
            for (n, &id) in ids.iter().enumerate().skip(1) {
                let at = match kind {
                    0 => 5,
                    1 => 0,
                    2 => truth.len(),
                    _ => next(truth.len() + 1),
                }
                .min(truth.len());
                s.set_parent_at(id, parent, at).expect("placed");
                truth.insert(at, id);
                if kind == 3 && next(3) == 0 {
                    let gone = truth.remove(next(truth.len()));
                    s.set_parent(gone, None, None).expect("out");
                    assert_eq!(s.node(gone).place, Place::NONE);
                }
                if n % 50 == 0 || n + 1 == ids.len() {
                    assert!(s.children(parent).eq(truth.iter().copied()), "kind {kind}, {n}");
                    let anew = Lists::of(ids.iter().filter_map(|&c| Some((c, s.parent(c)?, s.node(c).place))));
                    assert!(anew.iter(parent).eq(truth.iter().copied()));
                    assert_eq!(anew.mark(parent), s.lists.mark(parent));
                    assert!(ids.iter().all(|&c| s.check_links(c)));
                }
            }
        }
    }

    /// Children at one place go by their ids, whichever came first, and leave it one by one.
    #[test]
    fn two_at_one_place_go_by_their_ids() {
        let (s, ids) = store(4);
        let (low, high) = (ids[1].min(ids[2]), ids[1].max(ids[2]));
        for order in [[low, high], [high, low]] {
            let mut s = s.clone();
            for id in order {
                s.set_parent(id, Some(ids[0]), some(900)).expect("placed");
            }
            s.set_parent(ids[3], Some(ids[0]), some(901)).expect("placed");
            assert!(s.children(ids[0]).eq([low, high, ids[3]]));
            assert!(ids.iter().all(|&c| s.check_links(c)));
            // Between them there is no room, nor behind them: those behind move, and the order stays.
            let mut between = s.clone();
            let new = oid(9);
            between.create(new).expect("made");
            between.set_parent_at(new, ids[0], 1).expect("placed");
            assert!(between.children(ids[0]).eq([low, new, high, ids[3]]));
            s.set_parent(order[0], None, None).expect("out");
            assert!(s.children(ids[0]).eq([order[1], ids[3]]));
        }
    }

    /// A child that comes, moves or goes changes no row but its own.
    #[test]
    fn a_child_changes_no_other_object() {
        let (mut s, ids) = store(12);
        for &id in &ids[1..11] {
            s.set_parent(id, Some(ids[0]), None).expect("placed");
        }
        assert!(s.children(ids[0]).eq(ids[1..11].iter().copied()));
        let mut only = |f: &dyn Fn(&mut SimStore)| {
            s.begin_node_log();
            f(&mut s);
            s.take_node_log()
        };
        let (p, new) = (ids[0], ids[11]);
        assert_eq!(only(&|s| s.set_parent_at(new, p, 4).unwrap()), [new]);
        assert_eq!(only(&|s| s.set_parent_at(new, p, 0).unwrap()), [new]);
        assert_eq!(only(&|s| s.set_parent(new, None, None).unwrap()), [new]);
        assert_eq!(only(&|s| s.destroy(ids[5]).unwrap()), []);
    }

    /// The mark of an object's children tells one taken off and another put on, and not their order.
    #[test]
    fn the_mark_tells_other_children() {
        let mut s = SimStore::new(Arc::new(crate::Registry::new()), 0);
        let ids: Vec<ObjectId> = (1..=6).map(ObjectId::from_u128).collect();
        ids.iter().for_each(|&id| s.create(id).expect("made"));
        let p = ids[5];
        assert_eq!(s.children_mark(p), 0);
        for &c in &[ids[0], ids[3]] {
            s.set_parent(c, Some(p), None).unwrap();
        }
        let was = s.children_mark(p);
        s.set_parent_at(ids[0], p, 1).unwrap();
        assert_eq!(s.children_mark(p), was);
        // 1 and 4 against 2 and 3.
        let mut other = s.clone();
        for (c, to) in [(ids[0], None), (ids[3], None), (ids[1], Some(p)), (ids[2], Some(p))] {
            other.set_parent(c, to, None).unwrap();
        }
        assert_ne!(other.children_mark(p), was);
    }

    /// Putting children in at one place of a folder walks about as many blocks among 20,000 as among 200.
    #[test]
    fn a_place_among_many_costs_what_it_does_among_few() {
        let parent = oid(1 << 40);
        let cost = |n: u128| {
            let mut l = Lists::of((1..=n).map(|k| (oid(k), parent, Place::last(k as u64, 0, 0, 0))));
            let from = visits();
            for k in 0..200 {
                l.insert(parent, oid(n + 1 + k), Place::from_u128(Place::last(100, 0, 0, 0).to_u128() + 1 + k));
            }
            visits() - from
        };
        let (few, many) = (cost(200), cost(20_000));
        assert!(few > 0 && many <= 3 * few, "{few} blocks among 200, {many} among 20,000");
    }

    /// The check that goes round finds a list and a root that no longer fit the rows, and puts them right.
    #[test]
    fn what_no_longer_fits_the_rows_is_found_and_put_right() {
        let (mut s, ids) = store(12);
        // Children of the first two; the last two stay roots.
        for (k, &id) in ids[2..10].iter().enumerate() {
            s.set_parent_at(id, ids[k % 2], k / 3).expect("placed");
        }
        let round = |s: &mut SimStore| ids.iter().filter(|&&id| !s.check_links(id)).count();
        assert_eq!(round(&mut s), 0);
        let [first, second] = [0, 1].map(|k: usize| s.children(ids[k]).collect::<Vec<ObjectId>>());
        let at = |id| s.node(id).place;
        let behind = Place::after(Some(at(first[3])));
        type Fault<'a> = (&'a str, Box<dyn Fn(&mut SimStore) + 'a>);
        let faults: Vec<Fault> = vec![
            (
                "one stands elsewhere",
                Box::new(|s| {
                    s.lists.remove(ids[0], first[1], at(first[1]));
                    s.lists.insert(ids[0], first[1], behind);
                }),
            ),
            ("one is missing", Box::new(|s| s.lists.remove(ids[0], first[2], at(first[2])))),
            ("one too many at the end", Box::new(|s| s.lists.insert(ids[0], ids[11], behind))),
            ("one too many before all", Box::new(|s| s.lists.insert(ids[0], ids[11], Place::from_u128(1)))),
            ("one too many beside another", Box::new(|s| s.lists.insert(ids[0], ids[11], at(first[1])))),
            ("a child of another", Box::new(|s| s.lists.insert(ids[0], second[1], at(second[1])))),
            (
                "a root isn't among them",
                Box::new(|s| {
                    s.roots.remove(&ids[10]);
                }),
            ),
            (
                "a child is among the roots",
                Box::new(|s| {
                    s.roots.insert(ids[4], ());
                }),
            ),
            (
                "one that is gone is among the roots",
                Box::new(|s| {
                    s.roots.insert(oid(77), ());
                }),
            ),
            (
                "and one before all others",
                Box::new(|s| {
                    s.roots.insert(ObjectId::from_u128(1), ());
                }),
            ),
        ];
        for (what, fault) in &faults {
            let mut bad = s.clone();
            fault(&mut bad);
            assert!(round(&mut bad) > 0, "{what}");
            assert_eq!(round(&mut bad), 0, "{what}: put right");
            assert!(bad.roots().eq(s.roots()), "{what}");
            for (p, children) in [(ids[0], &first), (ids[1], &second)] {
                assert!(bad.children(p).eq(children.iter().copied()), "{what}");
                assert_eq!(bad.children_mark(p), s.children_mark(p), "{what}");
            }
        }
    }
}
