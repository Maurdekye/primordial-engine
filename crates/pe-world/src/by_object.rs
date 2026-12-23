//! A few rows for each of some objects ([`ByObject`]), found by object, copied and compared at the cost of the objects
//! that changed, however many others have rows (Isolation Invariance).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::{IdMap, ObjectId};
use pe_sim::ComponentId;

/// Each object's rows: a small map of its own. Copies share the objects whose rows are the same.
#[derive(Clone, Debug)]
pub(crate) struct ByObject<K, V> {
    /// None of them is empty.
    objects: IdMap<Arc<BTreeMap<K, V>>>,
    /// The rows of all of them.
    len: usize,
}

impl<K, V> Default for ByObject<K, V> {
    fn default() -> Self {
        ByObject { objects: IdMap::new(), len: 0 }
    }
}

impl<K: Ord + Clone + PartialEq, V: Clone + PartialEq> PartialEq for ByObject<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.changed_since(other).is_empty()
    }
}

impl<K: Ord + Clone, V: Clone> ByObject<K, V> {
    pub fn get(&self, object: ObjectId, k: &K) -> Option<&V> {
        self.objects.get(&object)?.get(k)
    }

    /// Whether `object` has any row.
    pub fn has(&self, object: ObjectId) -> bool {
        self.objects.contains_key(&object)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// The objects with a row after `after`, or all of them, in id order.
    pub fn objects_after(&self, after: Option<ObjectId>) -> impl Iterator<Item = ObjectId> + '_ {
        after.map_or_else(|| self.objects.iter(), |id| self.objects.iter_after(id)).map(|(&id, _)| id)
    }

    /// The rows of `object`, in key order.
    pub fn of(&self, object: ObjectId) -> impl DoubleEndedIterator<Item = (&K, &V)> + '_ {
        self.objects.get(&object).into_iter().flat_map(|rows| rows.iter())
    }

    /// Every row, by object and then key.
    pub fn iter(&self) -> impl Iterator<Item = (ObjectId, &K, &V)> + '_ {
        self.objects.iter().flat_map(|(&id, rows)| rows.iter().map(move |(k, v)| (id, k, v)))
    }

    pub fn insert(&mut self, object: ObjectId, k: K, v: V) -> Option<V> {
        let mut rows = self.objects.get(&object).cloned().unwrap_or_default();
        let old = Arc::make_mut(&mut rows).insert(k, v);
        self.len += usize::from(old.is_none());
        self.objects.insert(object, rows);
        old
    }

    pub fn remove(&mut self, object: ObjectId, k: &K) -> Option<V> {
        let mut rows = self.objects.get(&object).filter(|rows| rows.contains_key(k)).cloned()?;
        let old = Arc::make_mut(&mut rows).remove(k);
        self.len -= 1;
        if rows.is_empty() {
            self.objects.remove(&object);
        } else {
            self.objects.insert(object, rows);
        }
        old
    }

    /// Takes out every row of `object`.
    pub fn drop_object(&mut self, object: ObjectId) -> Arc<BTreeMap<K, V>> {
        let rows = self.objects.remove(&object).unwrap_or_default();
        self.len -= rows.len();
        rows
    }
}

impl<K: Ord + Clone + PartialEq, V: Clone + PartialEq> ByObject<K, V> {
    /// The objects whose rows aren't the same in both, in id order.
    pub fn changed_since(&self, before: &Self) -> Vec<ObjectId> {
        let mut out = Vec::new();
        before.objects.diff(&self.objects, |id, was, now| {
            if was != now {
                out.push(id);
            }
        });
        out
    }
}

/// The objects that have something of a component, found by component: what a new version of a script goes over instead
/// of every object. No state: it follows from what is kept beside it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Named(IdMap<Arc<IdMap<()>>>);

impl Named {
    fn key(c: ComponentId) -> ObjectId {
        ObjectId::from_u128(c.0)
    }

    pub fn add(&mut self, c: ComponentId, object: ObjectId) {
        let mut objects = self.0.get(&Self::key(c)).cloned().unwrap_or_default();
        if !objects.contains_key(&object) {
            Arc::make_mut(&mut objects).insert(object, ());
            self.0.insert(Self::key(c), objects);
        }
    }

    pub fn remove(&mut self, c: ComponentId, object: ObjectId) {
        let Some(mut objects) = self.0.get(&Self::key(c)).cloned() else { return };
        Arc::make_mut(&mut objects).remove(&object);
        if objects.is_empty() {
            self.0.remove(&Self::key(c));
        } else {
            self.0.insert(Self::key(c), objects);
        }
    }

    /// Whether `object` is among those with something of `c`.
    pub fn holds(&self, c: ComponentId, object: ObjectId) -> bool {
        self.0.get(&Self::key(c)).is_some_and(|objects| objects.contains_key(&object))
    }

    /// How many objects each component has, summed.
    pub fn total(&self) -> usize {
        self.0.values().map(|objects| objects.len()).sum()
    }

    /// Whether any object has something of `c`.
    pub fn has(&self, c: ComponentId) -> bool {
        self.0.contains_key(&Self::key(c))
    }

    /// The objects with something of `c`, in id order.
    pub fn of(&self, c: ComponentId) -> impl Iterator<Item = ObjectId> + '_ {
        self.0.get(&Self::key(c)).into_iter().flat_map(|objects| objects.keys().copied())
    }

    /// The objects with something of any of `components`, in id order.
    pub fn of_any(&self, components: &[ComponentId]) -> BTreeSet<ObjectId> {
        components.iter().flat_map(|&c| self.of(c)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_core::idmap::visits;

    fn oid(n: u64) -> ObjectId {
        ObjectId::from_u128(u128::from(n).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835))
    }

    /// Whatever is put in and taken out, it is the plain map from (object, key), and what changed is what differs.
    #[test]
    fn it_is_the_map_its_edits_say() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let (mut map, mut truth) = (ByObject::<u8, u64>::default(), BTreeMap::<(ObjectId, u8), u64>::new());
        let (mut was, mut then) = (map.clone(), truth.clone());
        for step in 0..3000 {
            let (o, k, v) = (oid(1 + next(40)), next(4) as u8, next(3));
            match next(7) {
                0..=3 => assert_eq!(map.insert(o, k, v), truth.insert((o, k), v)),
                4 | 5 => assert_eq!(map.remove(o, &k), truth.remove(&(o, k))),
                _ => {
                    let gone = map.drop_object(o);
                    let want: BTreeMap<u8, u64> =
                        truth.iter().filter(|(at, _)| at.0 == o).map(|(at, v)| (at.1, *v)).collect();
                    assert_eq!(*gone, want);
                    truth.retain(|at, _| at.0 != o);
                }
            }
            assert_eq!((map.len(), map.get(o, &k)), (truth.len(), truth.get(&(o, k))));
            assert_eq!(map.has(o), truth.keys().any(|at| at.0 == o));
            assert!(map.of(o).eq(truth.iter().filter(|(at, _)| at.0 == o).map(|(at, v)| (&at.1, v))));
            if step % 20 == 0 {
                assert!(map.iter().eq(truth.iter().map(|(at, v)| (at.0, &at.1, v))));
                let rows = |t: &BTreeMap<(ObjectId, u8), u64>, o: ObjectId| -> Vec<(u8, u64)> {
                    t.iter().filter(|(at, _)| at.0 == o).map(|(at, v)| (at.1, *v)).collect()
                };
                let mut want: Vec<ObjectId> =
                    (1..=40).map(oid).filter(|&o| rows(&truth, o) != rows(&then, o)).collect();
                want.sort_unstable();
                assert_eq!(map.changed_since(&was), want, "step {step}");
                assert_eq!(map == was, want.is_empty());
                (was, then) = (map.clone(), truth.clone());
            }
        }
    }

    /// One object's rows written among 5,000 others cost what they cost among 50.
    #[test]
    fn a_write_and_a_comparison_dont_follow_the_other_objects() {
        let cost = |n: u64| {
            let mut map = ByObject::<u8, u64>::default();
            for o in 1..=n {
                map.insert(oid(o), 1, o);
            }
            let from = visits();
            let was = map.clone();
            map.insert(oid(3), 2, 0);
            assert_eq!(map.changed_since(&was), [oid(3)]);
            visits() - from
        };
        let (few, many) = (cost(50), cost(5_000));
        assert!(few > 0 && many <= few + 12, "{few} blocks among 50, {many} among 5,000");
    }
}
