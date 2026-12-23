//! The places of objects among their siblings ([`Places`]): which child is the n-th, and the how-many-th a child is,
//! without a walk along the others.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::{IdMap, ObjectId};

/// The order of the children of some parents, beside the links in their [`Node`](crate::Node) rows, which say the same:
/// each child has a mark, and a parent's children lie in a tree by their marks, which counts them.
///
/// Local: never hashed, saved or sent, and two machines may have other marks. Nothing but the order of the marks is read,
/// so no result depends on them. A parent's list is here whole and right, or not at all; the hierarchy walks the links then,
/// and makes the list at its next edit there.
#[derive(Clone, Debug, Default)]
pub(crate) struct Places {
    /// Each listed parent's children under their marks.
    lists: IdMap<Arc<IdMap<ObjectId>>>,
    /// The mark of each child in a list, as an id: marks are keys.
    marks: IdMap<ObjectId>,
    /// During an import, the children whose links it wrote, under each listed parent they came to: its list misses them
    /// until [`Places::settle`], and counts as none.
    came: BTreeMap<ObjectId, BTreeSet<ObjectId>>,
}

/// Where the links have a child.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Siblings {
    pub parent: Option<ObjectId>,
    pub prev: Option<ObjectId>,
    pub next: Option<ObjectId>,
}

/// The first child's mark, and the distance to a new one at either end.
const FIRST: u128 = 1 << 127;
const STEP: u128 = 1 << 64;
/// The distance neighbours get, at least, when some are marked anew.
const ROOM: u128 = 1 << 32;

fn mark(m: u128) -> ObjectId {
    ObjectId::from_u128(m)
}

impl Places {
    pub fn has(&self, parent: ObjectId) -> bool {
        self.lists.contains_key(&parent) && !self.came.contains_key(&parent)
    }

    /// Lists `children`, all of `parent`'s in their order.
    pub fn list(&mut self, parent: ObjectId, children: impl IntoIterator<Item = ObjectId>) {
        self.forget(parent);
        let rows: Vec<(ObjectId, ObjectId)> =
            children.into_iter().zip(0u128..).map(|(c, n)| (mark(FIRST + n * STEP), c)).collect();
        for &(m, c) in &rows {
            self.marks.insert(c, m);
        }
        self.lists.insert(parent, Arc::new(rows.into_iter().collect()));
    }

    /// Drops `parent`'s list.
    pub fn forget(&mut self, parent: ObjectId) {
        self.came.remove(&parent);
        for c in self.lists.remove(&parent).iter().flat_map(|l| l.values()) {
            self.marks.remove(c);
        }
    }

    /// `child`'s place among `parent`'s children; `None` if there is no list, or it isn't in it.
    pub fn place(&self, parent: ObjectId, child: ObjectId) -> Option<usize> {
        self.has(parent).then(|| self.rank_of(parent, child))?
    }

    /// An import writes `child`'s links: it leaves the list of `from`, and comes to `to`'s.
    pub fn moved(&mut self, child: ObjectId, from: Option<ObjectId>, to: Option<ObjectId>) {
        if let Some(p) = from {
            self.remove(p, child);
        }
        if let Some(p) = to.filter(|p| self.lists.contains_key(p)) {
            self.came.entry(p).or_default().insert(child);
        }
    }

    /// The listed parents to which an import brought children.
    pub fn unsettled(&self) -> Vec<ObjectId> {
        self.came.keys().copied().collect()
    }

    /// Puts the children that came to `parent` where the links have them (`next`: a child's next sibling). It costs what
    /// came, not what was there. `false`, with the list dropped, if that isn't the links' order: where a run of children
    /// changed places with another, only the links at its ends were written.
    pub fn settle(&mut self, parent: ObjectId, links: impl Fn(ObjectId) -> Option<Siblings>) -> bool {
        let Some(came) = self.came.remove(&parent) else { return self.lists.contains_key(&parent) };
        // Those that are still there: a child can come and go in one import.
        let came: BTreeSet<ObjectId> =
            came.into_iter().filter(|c| links(*c).is_some_and(|s| s.parent == Some(parent))).collect();
        let mut left = came.clone();
        let mut right = true;
        while let Some(first) = left.pop_first() {
            // From one that came along the links to one that is in its place, then back.
            let mut run = vec![first];
            let mut next = links(first).and_then(|s| s.next);
            while let Some(c) = next.filter(|c| left.remove(c)) {
                run.push(c);
                next = links(c).and_then(|s| s.next);
            }
            if next.is_some_and(|c| self.rank_of(parent, c).is_none()) {
                right = false;
                break;
            }
            for c in run.into_iter().rev() {
                self.insert(parent, c, next);
                next = Some(c);
            }
        }
        // Two neighbours of whom neither came stand as they stood.
        right = right && came.iter().all(|&c| self.fits(parent, c, &links(c).unwrap_or_default()));
        if !right {
            self.forget(parent);
        }
        right
    }

    /// Whether `child`'s place in `parent`'s list is the one its links say.
    pub fn fits(&self, parent: ObjectId, child: ObjectId, s: &Siblings) -> bool {
        let after = |x: ObjectId| self.rank_of(parent, x).map(|k| k + 1);
        let at = self.rank_of(parent, child);
        let end = self.lists.get(&parent).map(|l| l.len());
        at.is_some()
            && s.prev.map_or(at == Some(0), |p| after(p) == at)
            && after(child) == s.next.map_or(end, |n| self.rank_of(parent, n))
    }

    /// `child`'s place in `parent`'s list, settled or not.
    fn rank_of(&self, parent: ObjectId, child: ObjectId) -> Option<usize> {
        let (list, m) = (self.lists.get(&parent)?, self.marks.get(&child)?);
        (list.get(m) == Some(&child)).then(|| list.rank(m))
    }

    /// `parent`'s child at place `n`; `None` if there is no list, or none so long.
    pub fn at(&self, parent: ObjectId, n: usize) -> Option<ObjectId> {
        self.lists.get(&parent)?.nth(n).map(|(_, c)| *c)
    }

    /// Takes `child` out of `parent`'s list, if there is one.
    pub fn remove(&mut self, parent: ObjectId, child: ObjectId) {
        let Some(mut list) = self.lists.get(&parent).cloned() else { return };
        if let Some(m) = self.marks.remove(&child) {
            Arc::make_mut(&mut list).remove(&m);
            self.lists.insert(parent, list);
        }
    }

    /// Puts `child` into `parent`'s list, if there is one: before `before`, which is in it, or last.
    pub fn insert(&mut self, parent: ObjectId, child: ObjectId, before: Option<ObjectId>) {
        let Some(mut list) = self.lists.get(&parent).cloned() else { return };
        let l = Arc::make_mut(&mut list);
        let next = before.map(|b| self.marks[&b].to_u128());
        let n = next.map_or(l.len(), |m| l.rank(&mark(m)));
        let prev = n.checked_sub(1).and_then(|k| l.nth(k)).map(|(m, _)| m.to_u128());
        let m = match (prev, next) {
            (None, None) => Some(FIRST),
            (Some(p), None) => p.checked_add(STEP),
            (None, Some(q)) => q.checked_sub(STEP),
            (Some(p), Some(q)) => Some(p + (q - p) / 2).filter(|m| *m != p),
        };
        let m = m.unwrap_or_else(|| self.make_room(l, n));
        l.insert(mark(m), child);
        self.marks.insert(child, mark(m));
        self.lists.insert(parent, list);
    }

    /// Marks the children around place `n` anew, so that a mark is free there, and gives it. It takes in as few as leave
    /// [`ROOM`] between them, so many inserts at one place cost a few new marks each, however many children there are.
    fn make_room(&mut self, l: &mut IdMap<ObjectId>, n: usize) -> u128 {
        let mut wide = 4;
        loop {
            // The children at places from..to get new marks between those just outside.
            let (from, to) = (n.saturating_sub(wide), (n + wide).min(l.len()));
            let lo = from.checked_sub(1).and_then(|k| l.nth(k)).map_or(0, |(m, _)| m.to_u128());
            let hi = l.nth(to).map_or(u128::MAX, |(m, _)| m.to_u128());
            let step = (hi - lo) / (to - from + 2) as u128;
            if step < ROOM && (from, to) != (0, l.len()) {
                wide *= 2;
                continue;
            }
            let moved: Vec<(ObjectId, ObjectId)> = (from..to).filter_map(|k| l.nth(k)).map(|(m, c)| (*m, *c)).collect();
            for (m, _) in &moved {
                l.remove(m);
            }
            let mut m = lo;
            let mut free = 0;
            for (k, (_, c)) in (from..).zip(&moved) {
                m += step;
                if k == n {
                    free = m;
                    m += step;
                }
                l.insert(mark(m), *c);
                self.marks.insert(*c, mark(m));
            }
            return if free == 0 { m + step } else { free };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_core::idmap::visits;

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835))
    }

    /// Children put in at one place again and again, at both ends, anywhere, and taken out: every place is the plain list's.
    #[test]
    fn every_place_is_the_plain_list_s() {
        let parent = oid(1 << 40);
        for kind in 0..4u64 {
            let mut seed: u64 = 0x9e37_79b9_7f4a_7c15 + kind;
            let mut next = move |n: usize| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed % n as u64) as usize
            };
            let mut truth: Vec<ObjectId> = (1..=9).map(oid).collect();
            let mut p = Places::default();
            p.insert(parent, oid(500), None);
            assert_eq!(p.at(parent, 0), None, "no list: nothing is kept");
            p.list(parent, truth.iter().copied());
            for n in 10..900u128 {
                let at = match kind {
                    0 => 5,
                    1 => 0,
                    2 => truth.len(),
                    _ => next(truth.len() + 1),
                }
                .min(truth.len());
                p.insert(parent, oid(n), truth.get(at).copied());
                truth.insert(at, oid(n));
                if kind == 3 && next(3) == 0 {
                    let gone = truth.remove(next(truth.len()));
                    p.remove(parent, gone);
                    assert_eq!(p.place(parent, gone), None);
                }
                if n % 50 == 0 {
                    let all: Vec<ObjectId> = (0..).map_while(|k| p.at(parent, k)).collect();
                    assert_eq!(all, truth, "kind {kind}, {n}");
                    assert!(truth.iter().enumerate().all(|(k, c)| p.place(parent, *c) == Some(k)));
                }
            }
            p.forget(parent);
            assert!(p.marks.is_empty() && !p.has(parent));
        }
    }

    /// An import that adds, takes out and moves some of many children costs those; one that swaps two runs, of whose
    /// children it writes only the ends' links, is noticed.
    #[test]
    fn an_import_s_children_are_put_where_the_links_have_them() {
        let parent = oid(1 << 40);
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let links = |v: &[ObjectId]| -> BTreeMap<ObjectId, (Option<ObjectId>, Option<ObjectId>)> {
            let at = |k: Option<usize>| k.and_then(|k| v.get(k)).copied();
            v.iter().enumerate().map(|(k, c)| (*c, (at(k.checked_sub(1)), at(Some(k + 1))))).collect()
        };
        let import = |truth: &[ObjectId], now: &[ObjectId], p: &mut Places| {
            let (was, is) = (links(truth), links(now));
            let changed = was.keys().chain(is.keys()).copied().collect::<BTreeSet<_>>();
            for c in changed.into_iter().filter(|c| was.get(c) != is.get(c)) {
                p.moved(c, was.contains_key(&c).then_some(parent), is.contains_key(&c).then_some(parent));
            }
            let from = visits();
            let right =
                p.settle(parent, |c| is.get(&c).map(|&(prev, next)| Siblings { parent: Some(parent), prev, next }));
            let cost = visits() - from;
            if right {
                let all: Vec<ObjectId> = (0..).map_while(|k| p.at(parent, k)).collect();
                assert_eq!(all, now);
            }
            assert_eq!(right, p.has(parent));
            right.then_some(cost)
        };
        let mut truth: Vec<ObjectId> = (1..=2000).map(oid).collect();
        let mut p = Places::default();
        p.list(parent, truth.iter().copied());
        let mut fresh = 5000;
        for _ in 0..200 {
            let mut now = truth.clone();
            for _ in 0..1 + next(6) {
                match next(3) {
                    0 => {
                        fresh += 1;
                        now.insert(next(now.len() + 1), oid(fresh));
                    }
                    1 => drop(now.remove(next(now.len()))),
                    _ => {
                        let c = now.remove(next(now.len()));
                        now.insert(next(now.len() + 1), c);
                    }
                }
            }
            let cost = import(&truth, &now, &mut p).expect("single children are always placed");
            assert!(cost < 5000, "{cost} blocks");
            truth = now;
        }
        let mut now = truth.clone();
        now.rotate_left(700);
        assert_eq!(import(&truth, &now, &mut p), None, "two runs changed places");
        // Nor does it fail on links that lead out of the list.
        p.list(parent, truth.iter().copied());
        p.moved(truth[3], Some(parent), Some(parent));
        let astray = Siblings { parent: Some(parent), prev: None, next: Some(oid(1 << 41)) };
        assert!(!p.settle(parent, |_| Some(astray)));
    }

    /// Putting children in at one place of a folder walks about as many blocks among 20,000 as among 200.
    #[test]
    fn a_place_among_many_costs_what_it_does_among_few() {
        let parent = oid(1 << 40);
        let cost = |n: u128| {
            let mut p = Places::default();
            p.list(parent, (1..=n).map(oid));
            let before = p.at(parent, 100).expect("a child");
            let from = visits();
            for k in 0..200 {
                p.insert(parent, oid(n + 1 + k), Some(before));
            }
            assert_eq!(p.place(parent, before), Some(300));
            visits() - from
        };
        let (few, many) = (cost(200), cost(20_000));
        assert!(few > 0 && many <= 3 * few, "{few} blocks among 200, {many} among 20,000");
    }

    /// The check that goes round finds a place, a root and a list that no longer fit the links, and puts them right.
    #[test]
    fn what_no_longer_fits_the_links_is_found_and_put_right() {
        let mut s = crate::SimStore::new(Arc::new(crate::Registry::new()), 0);
        let ids: Vec<ObjectId> = (1..=12).map(oid).collect();
        for &id in &ids {
            s.create(id).expect("made");
        }
        // Children of the first two; the last two stay roots.
        for (k, &id) in ids[2..10].iter().enumerate() {
            s.set_parent(id, Some(ids[k % 2]), Some(k / 3)).expect("placed");
        }
        let round = |s: &mut crate::SimStore| ids.iter().filter(|&&id| !s.check_links(id)).count();
        assert_eq!(round(&mut s), 0);
        let [first, second] = [0, 1].map(|k: usize| s.children(ids[k]).collect::<Vec<ObjectId>>());
        type Fault<'a> = (&'a str, Box<dyn Fn(&mut crate::SimStore) + 'a>);
        let faults: Vec<Fault> = vec![
            (
                "two changed places",
                Box::new(|s| {
                    s.places.remove(ids[0], first[1]);
                    s.places.insert(ids[0], first[1], Some(first[0]));
                }),
            ),
            ("one is missing", Box::new(|s| s.places.remove(ids[0], first[2]))),
            ("the last is missing", Box::new(|s| s.places.remove(ids[0], first[3]))),
            ("one too many at the end", Box::new(|s| s.places.insert(ids[0], ids[11], None))),
            ("a child of another at the end", Box::new(|s| s.places.insert(ids[0], second[1], None))),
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
                for (k, &c) in children.iter().enumerate() {
                    assert_eq!(bad.index_in(p, c), Some(k), "{what}");
                    // And an edit beside it finds what it needs.
                    let mut edited = bad.clone();
                    edited.set_parent(ids[10], Some(p), Some(k)).expect("placed");
                    assert_eq!((edited.index_in(p, ids[10]), edited.index_in(p, c)), (Some(k), Some(k + 1)), "{what}");
                }
            }
        }
    }
}
