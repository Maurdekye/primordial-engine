//! The object of each Box3D body, by the body's index. A step asks for it for whatever moved, so it is a plain table: a look-up
//! in a tree cost more than all else that noting a search does.

use pe_core::ids::ObjectId;

/// Objects by [`BodyId::index1`](box3d_rust::id::BodyId::index1). As long as the highest index it ever had.
#[derive(Default)]
pub(crate) struct Slots(Vec<ObjectId>);

impl Slots {
    pub(crate) fn get(&self, index1: &i32) -> Option<&ObjectId> {
        self.0.get(usize::try_from(*index1).ok()?).filter(|o| **o != ObjectId::NONE)
    }

    pub(crate) fn insert(&mut self, index1: i32, id: ObjectId) {
        debug_assert!(index1 > 0 && id != ObjectId::NONE, "{index1}: {id:?}");
        let i = index1 as usize;
        if self.0.len() <= i {
            self.0.resize(i + 1, ObjectId::NONE);
        }
        self.0[i] = id;
    }

    pub(crate) fn remove(&mut self, index1: &i32) {
        if let Some(o) = self.0.get_mut(*index1 as usize) {
            *o = ObjectId::NONE;
        }
    }

    /// All of them, in the order of the indices.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (i32, ObjectId)> + '_ {
        self.0.iter().enumerate().filter(|(_, o)| **o != ObjectId::NONE).map(|(i, &o)| (i as i32, o))
    }

    /// Exactly `all` from here on; keeps its room.
    pub(crate) fn set(&mut self, all: impl Iterator<Item = (i32, ObjectId)>) {
        self.0.clear();
        all.for_each(|(i, o)| self.insert(i, o));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_has_what_was_put_in_and_not_taken_out() {
        let id = |n: u128| ObjectId::from_u128(n);
        let mut s = Slots::default();
        for (i, n) in [(7, 1), (2, 2), (4, 3)] {
            s.insert(i, id(n));
        }
        s.remove(&4);
        s.remove(&99);
        s.insert(2, id(5));
        assert_eq!(
            [2, 4, 7, 0, 99, -1].map(|i| s.get(&i).copied()),
            [Some(id(5)), None, Some(id(1)), None, None, None]
        );
        assert_eq!(s.iter().collect::<Vec<_>>(), [(2, id(5)), (7, id(1))]);
        s.set([(3, id(9))].into_iter());
        assert_eq!(s.iter().collect::<Vec<_>>(), [(3, id(9))]);
    }
}
