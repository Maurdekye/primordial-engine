//! Going over one component's rows ([`SimStore::rows`]).

use std::fmt;

use pe_core::ObjectId;
use pe_core::idmap::Iter;

use crate::ComponentId;
use crate::column::Block;
use crate::store::SimStore;

/// The rows of one component in id order, from where it stands on. It is the way to read many rows of a table: the table
/// keeps them in small blocks that saved states share, never as one piece of memory.
///
/// [`Rows::seek`] jumps ahead, so the rows of a few objects among many cost what those few are, and several tables can be
/// gone through side by side.
#[derive(Clone)]
pub struct Rows<'a>(Iter<'a, Block>);

impl SimStore {
    /// The rows of `c`, from the first on. None for a component no object has.
    pub fn rows(&self, c: ComponentId) -> Rows<'_> {
        self.rows_after(c, None)
    }

    /// The rows of `c` whose ids come after `after`, or all of them, for a walk that goes on where it stopped.
    pub fn rows_after(&self, c: ComponentId, after: Option<ObjectId>) -> Rows<'_> {
        Rows(match (self.columns.get(&c), after) {
            (None, _) => Iter::default(),
            (Some(col), None) => col.rows.iter(),
            (Some(col), Some(id)) => col.rows.iter_after(id),
        })
    }
}

impl<'a> Rows<'a> {
    /// How many rows are left.
    pub fn left(&self) -> usize {
        self.0.len()
    }

    /// Goes ahead to the first row of `id` or of a later object, and gives the row if it is `id`'s. The rows before it are
    /// passed for good, so ids are asked for in rising order.
    pub fn seek(&mut self, id: ObjectId) -> Option<&'a [u8]> {
        self.0.seek(id)
    }

    /// The row it stands at.
    pub fn peek(&self) -> Option<(ObjectId, &'a [u8])> {
        self.0.peek().map(|(id, row)| (*id, row))
    }
}

impl fmt::Debug for Rows<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rows").field("at", &self.peek().map(|(id, _)| id)).field("left", &self.left()).finish()
    }
}

impl<'a> Iterator for Rows<'a> {
    type Item = (ObjectId, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(id, row)| (*id, row))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl ExactSizeIterator for Rows<'_> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Registry, Transform};
    use std::sync::Arc;

    #[test]
    fn a_walk_gives_every_row_and_a_seek_the_right_one_or_none() {
        let oid = ObjectId::from_u128;
        let mut s = SimStore::new(Arc::new(Registry::new()), 0);
        let ids: Vec<ObjectId> = (1..=70).map(|n| oid(3 * n)).collect();
        for &id in &ids {
            s.create(id).expect("an object");
            s.insert(id, Transform::local([id.to_u128() as f64, 0.0, 0.0])).expect("its place");
        }
        let walked: Vec<(ObjectId, Vec<u8>)> = s.rows(ComponentId::TRANSFORM).map(|(id, r)| (id, r.to_vec())).collect();
        assert_eq!(walked.len(), 70);
        for (id, row) in &walked {
            assert_eq!(s.get_raw(ComponentId::TRANSFORM, *id), Some(&row[..]));
        }
        for step in [1u128, 2, 5, 40, 209] {
            let mut rows = s.rows(ComponentId::TRANSFORM);
            let mut n = 0;
            while n < 215 {
                assert_eq!(rows.seek(oid(n)), s.get_raw(ComponentId::TRANSFORM, oid(n)), "{n} in steps of {step}");
                // Asked again, it still stands there.
                assert_eq!(rows.seek(oid(n)), s.get_raw(ComponentId::TRANSFORM, oid(n)));
                assert_eq!(rows.left(), ids.iter().filter(|id| **id >= oid(n)).count());
                n += step;
            }
        }
        assert_eq!(s.rows(ComponentId(0xDEAD)).count(), 0);
        assert_eq!(s.rows(ComponentId(0xDEAD)).seek(oid(1)), None);
    }
}
