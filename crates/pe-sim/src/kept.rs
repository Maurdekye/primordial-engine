//! A store's rows as they were, kept to find what changed since ([`SimStore::keep_rows`], [`SimStore::changed_since`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use pe_core::ObjectId;
use pe_core::idmap::IdTree;

use crate::column::Block;
use crate::{Component, ComponentId, SimStore};

/// The rows of one state of a store. It shares them, so it costs little to take, whatever their number. Local: never
/// hashed, saved or sent.
#[derive(Clone, Default)]
pub struct KeptRows(BTreeMap<ComponentId, IdTree<Block>>);

impl fmt::Debug for KeptRows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.0.iter().map(|(c, rows)| (c, rows.len()))).finish()
    }
}

impl KeptRows {
    /// The kept row of `T` on `id`.
    pub fn get<T: Component>(&self, id: ObjectId) -> Option<&T> {
        self.0.get(&T::ID)?.get(&id).map(bytemuck::from_bytes)
    }

    /// Whether `id` had a row of `c`.
    pub fn has(&self, c: ComponentId, id: ObjectId) -> bool {
        self.0.get(&c).is_some_and(|rows| rows.get(&id).is_some())
    }
}

impl SimStore {
    /// This state's rows, but for the columns of `skip`.
    pub fn keep_rows(&self, skip: &[ComponentId]) -> KeptRows {
        self.keep(|c| !skip.contains(&c))
    }

    /// The rows of the columns `of` alone.
    pub fn keep_columns(&self, of: &[ComponentId]) -> KeptRows {
        self.keep(|c| of.contains(&c))
    }

    fn keep(&self, wanted: impl Fn(ComponentId) -> bool) -> KeptRows {
        KeptRows(self.columns.iter().filter(|(c, _)| wanted(**c)).map(|(&c, col)| (c, col.rows.clone())).collect())
    }

    /// Whether the columns `of` are `kept`'s own, unwritten since: one look at each, however long. It may say no though every
    /// row is the same.
    pub fn columns_are(&self, kept: &KeptRows, of: &[ComponentId]) -> bool {
        of.iter().all(|c| match (kept.0.get(c), self.columns.get(c)) {
            (Some(was), Some(now)) => was.ptr_eq(&now.rows),
            (was, now) => was.is_none_or(|r| r.is_empty()) && now.is_none_or(|c| c.rows.is_empty()),
        })
    }

    /// The objects with a row that `kept` has otherwise or doesn't have, or has and this state doesn't, `skip`'s columns
    /// aside, in id order. Edit versions beside the rows don't count. By comparing, so it holds between any two states,
    /// whatever led from one to the other. It costs what was written between the two: the rows they share are passed over
    /// unread.
    pub fn changed_since(&self, kept: &KeptRows, skip: &[ComponentId]) -> Vec<ObjectId> {
        let mut out = Vec::new();
        let components: BTreeSet<ComponentId> = self.columns.keys().chain(kept.0.keys()).copied().collect();
        for c in components.into_iter().filter(|c| !skip.contains(c)) {
            self.compare_column(kept, c, &mut out);
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// [`SimStore::changed_since`] for the rows of `c` alone.
    pub fn changed_rows(&self, kept: &KeptRows, c: ComponentId) -> Vec<ObjectId> {
        let mut out = Vec::new();
        self.compare_column(kept, c, &mut out);
        out
    }

    fn compare_column(&self, kept: &KeptRows, c: ComponentId, out: &mut Vec<ObjectId>) {
        let none = IdTree::new();
        let was = kept.0.get(&c).unwrap_or(&none);
        was.diff(self.columns.get(&c).map_or(&none, |col| &col.rows), |id, _, _| out.push(id));
    }

    /// The objects whose hash can differ between the two states (world-model.md 6.4), in id order: each that only one of
    /// them has, or that has a row, a row's edit version or its links otherwise. As [`SimStore::changed_since`] it costs
    /// what was written between the two.
    pub fn records_differ(&self, other: &SimStore) -> Vec<ObjectId> {
        let mut out = Vec::new();
        for (c, col) in &self.columns {
            match other.columns.get(c) {
                Some(o) => col.differ(o, &mut out),
                None => out.extend(col.rows.keys().copied()),
            }
        }
        for (_, col) in other.columns.iter().filter(|(c, _)| !self.columns.contains_key(c)) {
            out.extend(col.rows.keys().copied());
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether `other` has the same rows of `c`. As [`SimStore::changed_rows`], it costs what differs.
    pub fn same_rows(&self, other: &SimStore, c: ComponentId) -> bool {
        self.changed_rows(&other.keep_columns(&[c]), c).is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Node, RowVersion, Transform};
    use pe_core::Pos;
    use pe_core::idmap::visits;
    use std::sync::Arc;

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn store(ids: impl IntoIterator<Item = u128>) -> SimStore {
        let mut s = SimStore::new(Arc::new(crate::Registry::new()), 0);
        for n in ids {
            s.create(oid(n)).expect("an object");
            s.insert(oid(n), Transform::at(Pos::ORIGIN)).expect("its place");
        }
        s
    }

    fn turn(s: &mut SimStore, n: u128, to: f32) {
        s.get_mut::<Transform>(oid(n)).expect("a transform").scale = [to; 3];
    }

    #[test]
    fn it_finds_the_rows_that_differ_and_no_others() {
        // More than one block, and one not full.
        let mut s = store(1..=100);
        let kept = s.keep_rows(&[]);
        assert_eq!(s.changed_since(&kept, &[]), []);
        for n in [1, 32, 33, 100] {
            turn(&mut s, n, 2.0);
        }
        assert_eq!(s.changed_since(&kept, &[]), [1, 32, 33, 100].map(oid));
        assert_eq!(s.changed_since(&kept, &[ComponentId::TRANSFORM]), []);
        // Written back as it was: another generation, the same row.
        for n in [1, 32, 33, 100] {
            turn(&mut s, n, 1.0);
        }
        assert_eq!(s.changed_since(&kept, &[]), []);
    }

    /// Isolation Invariance: a copy, a write in it, an object made and deleted, the comparison and the hashes of what
    /// changed walk about as many blocks among 20,000 objects as among 300: only the tree is a little deeper.
    #[test]
    fn a_copy_a_write_and_a_comparison_dont_follow_the_world_s_size() {
        let cost = |n: u128| {
            let mut s = store((1..=n).map(|k| k.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835)));
            let id = s.objects().nth(7).expect("an object");
            s.refresh_hashes(|_, _| [0; 32]);
            let from = visits();
            let (kept, copy) = (s.keep_rows(&[]), s.clone());
            turn(&mut s, id.to_u128(), 2.0);
            assert_eq!(s.changed_since(&kept, &[]), [id]);
            assert!(!s.same_rows(&copy, ComponentId::TRANSFORM) && s.same_rows(&copy, ComponentId::NODE));
            s.create(oid(5)).expect("made");
            s.destroy(oid(5)).expect("gone");
            assert_eq!(s.refresh_hashes(|_, _| [1; 32]).len(), 2);
            visits() - from
        };
        let (small, large) = (cost(300), cost(20_000));
        assert!(small > 0 && large <= 3 * small, "{small} blocks among 300 objects, {large} among 20,000");
    }

    #[test]
    fn it_finds_rows_added_and_removed_in_the_middle_and_at_both_ends() {
        let mut s = store([10, 20, 30, 40]);
        let kept = s.keep_rows(&[ComponentId::NODE]);
        let skip = [ComponentId::NODE];
        s.remove::<Transform>(oid(10)).expect("removed");
        s.remove::<Transform>(oid(30)).expect("removed");
        for n in [5, 25, 50] {
            s.create(oid(n)).expect("an object");
            s.insert(oid(n), Transform::at(Pos::ORIGIN)).expect("its place");
        }
        turn(&mut s, 40, 2.0);
        assert_eq!(s.changed_since(&kept, &skip), [5, 10, 25, 30, 40, 50].map(oid));
        // And from the other side: a state taken back.
        let later = s.keep_rows(&skip);
        assert_eq!(store([10, 20, 30, 40]).changed_since(&later, &skip), [5, 10, 25, 30, 40, 50].map(oid));
    }

    #[test]
    fn one_column_s_rows_are_compared_and_read_back_alone() {
        let mut s = store([1, 2]);
        let kept = s.keep_columns(&[ComponentId::TRANSFORM]);
        turn(&mut s, 2, 2.0);
        s.set_parent(oid(1), Some(oid(2)), None).expect("moved");
        assert_eq!(s.changed_rows(&kept, ComponentId::TRANSFORM), [oid(2)]);
        assert_eq!(s.changed_rows(&kept, ComponentId::NODE), [1, 2].map(oid), "not kept, so all of it");
        assert_eq!(kept.get::<Transform>(oid(2)).map(|t| t.scale), Some([1.0; 3]), "as it was");
        assert_eq!((kept.get::<Transform>(oid(3)), kept.get::<Node>(oid(1))), (None, None));
    }

    /// The comparison for hashes sees what the one for the view leaves out: a version alone. Both ways round.
    #[test]
    fn a_new_version_of_the_same_row_differs_for_the_hash_alone() {
        let before = store(1..=100);
        let mut s = before.clone();
        assert_eq!(s.records_differ(&before), []);
        s.set_row_version(ComponentId::TRANSFORM, oid(7), RowVersion { op: 1, ..RowVersion::NONE });
        assert_eq!(s.changed_since(&before.keep_rows(&[]), &[]), []);
        turn(&mut s, 50, 2.0);
        s.destroy(oid(60)).expect("gone");
        s.create(oid(200)).expect("made");
        assert_eq!(s.records_differ(&before), before.records_differ(&s));
        for n in [7, 50, 60, 200] {
            assert!(s.records_differ(&before).contains(&oid(n)), "{n}");
        }
        let empty = SimStore::new(Arc::new(crate::Registry::new()), 0);
        assert_eq!(empty.records_differ(&before).len(), 100);
    }

    #[test]
    fn a_column_that_came_or_went_counts_whole() {
        let (empty, s) = (store([]), store([1, 2]));
        assert_eq!(s.changed_since(&empty.keep_rows(&[]), &[]), [1, 2].map(oid));
        assert_eq!(empty.changed_since(&s.keep_rows(&[]), &[]), [1, 2].map(oid));
        assert!(s.has::<Node>(oid(1)), "every object has its links' row");
    }
}
