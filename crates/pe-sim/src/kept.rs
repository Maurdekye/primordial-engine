//! A store's rows as they were, kept to find what changed since ([`SimStore::keep_rows`], [`SimStore::changed_since`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::ObjectId;

use crate::column::Column;
use crate::{ComponentId, SimStore};

/// The rows of one state of a store. It shares their buffers, so it costs little to take and the next write to a column
/// copies it. Local: never hashed, saved or sent.
#[derive(Clone, Debug)]
pub struct KeptRows(BTreeMap<ComponentId, KeptColumn>);

/// A [`Column`] without its edit versions.
#[derive(Clone, Debug)]
struct KeptColumn {
    size: usize,
    ids: Arc<Vec<ObjectId>>,
    data: Arc<Vec<u64>>,
    members_gen: u64,
    rows_gen: u64,
}

impl KeptColumn {
    fn bytes(&self) -> &[u8] {
        &bytemuck::cast_slice::<u64, u8>(&self.data)[..self.ids.len() * self.size]
    }
}

impl SimStore {
    /// This state's rows, but for the columns of `skip`.
    pub fn keep_rows(&self, skip: &[ComponentId]) -> KeptRows {
        let keep = |(&c, col): (&ComponentId, &Column)| {
            let (ids, data) = (Arc::clone(&col.ids), Arc::clone(&col.data));
            (c, KeptColumn { size: col.size, ids, data, members_gen: col.members_gen, rows_gen: col.rows_gen })
        };
        KeptRows(self.columns.iter().filter(|(c, _)| !skip.contains(c)).map(keep).collect())
    }

    /// The objects with a row that `kept` has otherwise or doesn't have, or has and this state doesn't, `skip`'s columns
    /// aside, in id order. Edit versions beside the rows don't count. By comparing, so it holds between any two states,
    /// whatever led from one to the other: a column that is a copy of the kept one is passed over by its generations
    /// ([`SimStore::column_gens`]), and the rows of any other are compared.
    pub fn changed_since(&self, kept: &KeptRows, skip: &[ComponentId]) -> Vec<ObjectId> {
        let mut out = Vec::new();
        let components: BTreeSet<ComponentId> = self.columns.keys().chain(kept.0.keys()).copied().collect();
        for c in components.into_iter().filter(|c| !skip.contains(c)) {
            match (kept.0.get(&c), self.columns.get(&c)) {
                (Some(was), Some(now)) if was.rows_gen == now.rows_gen => {}
                (Some(was), Some(now)) if was.size == now.size => compare(was, now, &mut out),
                (was, now) => {
                    out.extend(was.iter().flat_map(|k| k.ids.iter()));
                    out.extend(now.iter().flat_map(|k| k.ids.iter()));
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// How many rows are compared at once before any is alone.
const BLOCK: usize = 32;

fn compare(was: &KeptColumn, now: &Column, out: &mut Vec<ObjectId>) {
    let size = now.size;
    let (a, b) = (was.bytes(), now.bytes());
    if was.members_gen == now.members_gen || was.ids == now.ids {
        // A component with no fields has rows of no bytes, all alike.
        if size == 0 {
            return;
        }
        for (k, (x, y)) in a.chunks(BLOCK * size).zip(b.chunks(BLOCK * size)).enumerate() {
            if x != y {
                let rows = x.chunks(size).zip(y.chunks(size)).enumerate();
                out.extend(rows.filter(|(_, (x, y))| x != y).map(|(i, _)| now.ids[k * BLOCK + i]));
            }
        }
        return;
    }
    // Both in id order.
    let (mut i, mut j) = (0, 0);
    loop {
        match (was.ids.get(i), now.ids.get(j)) {
            (Some(x), Some(y)) if x == y => {
                if a[i * size..][..size] != b[j * size..][..size] {
                    out.push(*x);
                }
                (i, j) = (i + 1, j + 1);
            }
            (Some(x), y) if y.is_none_or(|y| x < y) => {
                out.push(*x);
                i += 1;
            }
            (_, Some(y)) => {
                out.push(*y);
                j += 1;
            }
            (_, None) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Node, Transform};
    use pe_core::Pos;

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
    fn a_column_that_came_or_went_counts_whole() {
        let (empty, s) = (store([]), store([1, 2]));
        assert_eq!(s.changed_since(&empty.keep_rows(&[]), &[]), [1, 2].map(oid));
        assert_eq!(empty.changed_since(&s.keep_rows(&[]), &[]), [1, 2].map(oid));
        assert!(s.has::<Node>(oid(1)), "every object has its links' row");
    }
}
