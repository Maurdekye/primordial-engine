//! A table of objects, each with the step at which something was done to it last ([`crate::freed`], [`crate::called`]). It has an end:
//! past so many rows the oldest go first, and of several from one step those with the least ids.
//!
//! It may be full, and every signed state hashes it. So the oldest row is found without a look at the others ([`Least`]), a copy shares
//! what didn't change, and its hash is made once for as long as it stays the same, on whatever thread asks first.

use std::cell::Cell;
use std::sync::{Arc, OnceLock};

use pe_core::idmap::{IdMap, Row, Sum};
use pe_core::{Hash, ObjectId};

/// What is said of one object: the step, and more if the table has more to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct At<T>(u64, T);

/// The least step among some rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Least(u64);

impl Default for Least {
    fn default() -> Least {
        Least(u64::MAX)
    }
}

impl Sum for Least {
    fn add(self, other: Least) -> Least {
        Least(self.0.min(other.0))
    }
}

impl<T: Copy + PartialEq> Row for At<T> {
    type Sum = Least;
    fn sum(&self) -> Least {
        Least(self.0)
    }
    fn same(&self, other: &At<T>) -> bool {
        self == other
    }
}

/// The table. A clone costs nothing to speak of.
#[derive(Clone)]
pub struct Dated<T: Copy + PartialEq> {
    rows: IdMap<At<T>>,
    /// Shared with every copy that has the same rows.
    hash: Arc<OnceLock<Hash>>,
}

impl<T: Copy + PartialEq> Dated<T> {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn get(&self, id: &ObjectId) -> Option<(u64, T)> {
        self.rows.get(id).map(|at| (at.0, at.1))
    }

    pub fn contains_key(&self, id: &ObjectId) -> bool {
        self.rows.contains_key(id)
    }

    /// In the order of the ids.
    pub fn iter(&self) -> impl Iterator<Item = (ObjectId, (u64, T))> {
        self.rows.iter().map(|(id, at)| (*id, (at.0, at.1)))
    }

    pub fn insert(&mut self, id: ObjectId, (step, what): (u64, T)) -> Option<(u64, T)> {
        self.hash = Arc::default();
        self.rows.insert(id, At(step, what)).map(|at| (at.0, at.1))
    }

    pub fn remove(&mut self, id: &ObjectId) -> Option<(u64, T)> {
        self.hash = Arc::default();
        self.rows.remove(id).map(|at| (at.0, at.1))
    }

    /// Whether the two share all their rows, and so have the same: `false` says nothing.
    pub fn is_same(&self, other: &Dated<T>) -> bool {
        self.rows.ptr_eq(&other.rows)
    }

    /// The oldest row.
    fn oldest(&self) -> Option<ObjectId> {
        let (least, found) = (self.rows.sum(), Cell::new(None));
        // The first that is found ends it: nothing more is asked for then.
        self.rows.visit_if(
            |s| found.get().is_none() && *s == least,
            |id, at| {
                if found.get().is_none() && at.0 == least.0 {
                    found.set(Some(id));
                }
            },
        );
        found.get()
    }

    /// Leaves the newest `most` rows. It costs those that go.
    pub(crate) fn keep_newest(&mut self, most: usize) {
        while self.len() > most
            && let Some(oldest) = self.oldest()
        {
            self.remove(&oldest);
        }
    }

    /// The table's hash, by `make` if nobody has asked for it since it changed last.
    pub(crate) fn hash_by(&self, make: impl FnOnce() -> Hash) -> Hash {
        *self.hash.get_or_init(make)
    }
}

impl<T: Copy + PartialEq> Default for Dated<T> {
    fn default() -> Dated<T> {
        Dated { rows: IdMap::default(), hash: Arc::default() }
    }
}

impl<T: Copy + PartialEq> PartialEq for Dated<T> {
    fn eq(&self, other: &Dated<T>) -> bool {
        self.is_same(other) || self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl<T: Copy + Eq> Eq for Dated<T> {}

impl<T: Copy + PartialEq + std::fmt::Debug> std::fmt::Debug for Dated<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<T: Copy + PartialEq> Extend<(ObjectId, (u64, T))> for Dated<T> {
    fn extend<I: IntoIterator<Item = (ObjectId, (u64, T))>>(&mut self, rows: I) {
        rows.into_iter().for_each(|(id, at)| _ = self.insert(id, at));
    }
}

impl<T: Copy + PartialEq> FromIterator<(ObjectId, (u64, T))> for Dated<T> {
    /// In any order; of rows with the same id the last one stays.
    fn from_iter<I: IntoIterator<Item = (ObjectId, (u64, T))>>(rows: I) -> Dated<T> {
        Dated { rows: rows.into_iter().map(|(id, (step, what))| (id, At(step, what))).collect(), hash: Arc::default() }
    }
}

impl<T: Copy + PartialEq, const N: usize> From<[(ObjectId, (u64, T)); N]> for Dated<T> {
    fn from(rows: [(ObjectId, (u64, T)); N]) -> Dated<T> {
        rows.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn oid(n: u64) -> ObjectId {
        // Spread as real ids are.
        ObjectId::from_u128((u128::from(n.wrapping_mul(0x9e37_79b9_7f4a_7c15)) << 40) | (u128::from(n) + 1))
    }

    /// Always the same rows as a plain map from which the oldest are taken by a look at all of them, also with many from one step and with
    /// some written anew. Red with the oldest taken by its id alone, and with the first of a node taken whatever its step.
    #[test]
    fn the_oldest_goes_first() {
        let (mut t, mut plain) = (Dated::<u8>::default(), BTreeMap::<ObjectId, (u64, u8)>::new());
        let mut n = 7u64;
        let mut next = |of: u64| {
            n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (n >> 33) % of
        };
        for k in 0..3_000u64 {
            let (id, at) = (oid(next(400)), (k / 50 + next(3), next(2) as u8));
            t.insert(id, at);
            plain.insert(id, at);
            let most = 150 - (k % 500 / 100) as usize;
            t.keep_newest(most);
            while plain.len() > most {
                let (_, oldest) = plain.iter().map(|(id, (step, _))| (*step, *id)).min().expect("some");
                plain.remove(&oldest);
            }
            assert!(t.iter().eq(plain.iter().map(|(id, at)| (*id, *at))), "after {k}");
        }
        assert_eq!(t, plain.into_iter().collect());
    }

    /// A row more in a full table looks at a few of its nodes, not at its rows, also if all are from one step. Red with a look at all of
    /// them.
    #[test]
    fn a_full_table_costs_no_more_for_a_row() {
        let mut t: Dated<()> = (0..65_536).map(|n| (oid(n), (5, ()))).collect();
        let before = pe_core::idmap::visits();
        for n in 0..100 {
            t.insert(oid(100_000 + n), (6, ()));
            t.keep_newest(65_536);
        }
        let visits = pe_core::idmap::visits() - before;
        assert!(visits < 100 * 200, "{visits} nodes for 100 rows");
    }

    /// The hash is made once for all copies with the same rows, and anew after a change. Red with one for each copy, and with the old one
    /// kept over a change.
    #[test]
    fn the_hash_is_made_once_while_nothing_changes() {
        let mut t: Dated<()> = [(oid(1), (5, ()))].into();
        let made = Cell::new(0u8);
        let hash = |t: &Dated<()>| {
            t.hash_by(|| {
                made.set(made.get() + 1);
                Hash([made.get(); 32])
            })
        };
        let copy = t.clone();
        assert_eq!((hash(&copy), hash(&t), made.get()), (Hash([1; 32]), Hash([1; 32]), 1));
        t.insert(oid(2), (6, ()));
        assert_eq!((hash(&t), hash(&copy), made.get()), (Hash([2; 32]), Hash([1; 32]), 2));
        t.remove(&oid(2));
        assert_eq!(hash(&t), Hash([3; 32]));
    }
}
