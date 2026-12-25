//! Which objects somebody just read whose newest state only others have, so that pe-app asks for it at once (world-model.md 3.5c): whoever opens something far
//! away in the inspector, the Domain Index or through an agent sees it as it is about a second later, and what they change then starts from that.
//!
//! It is noted of what a query answered with, a page at most, and of the few objects that a watch follows. It says only what was read: how often anybody is
//! asked, pe-app decides.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use pe_core::ObjectId;
use pe_world::WorldSnapshot;

#[derive(Default)]
pub struct Looked(Mutex<BTreeSet<ObjectId>>);

impl Looked {
    /// `ids` were read in `snap`. Those that are right there don't count.
    pub fn note(&self, snap: &WorldSnapshot, ids: impl IntoIterator<Item = ObjectId>) {
        if snap.ranges().is_none() {
            return;
        }
        let places = snap.places();
        let old = |x: &ObjectId| snap.is_astray(*x) || places.cell(*x).is_some_and(|c| snap.is_old(&c));
        let old: Vec<ObjectId> = ids.into_iter().filter(old).collect();
        if !old.is_empty() {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).extend(old);
        }
    }

    /// What was read since the last time this was asked.
    pub fn take(&self) -> BTreeSet<ObjectId> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::part::tests::{id, town};
    use pe_core::coords::CellKey;
    use pe_core::{Frame, Pos};
    use pe_world::World;
    use pe_world::stage_part::Others;

    /// Others are in this place.
    struct There(CellKey);

    impl Others for There {
        fn thing(&self, _: ObjectId) -> bool {
            false
        }
        fn runs_elsewhere(&self, _: ObjectId) -> bool {
            false
        }
        fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
            true
        }
        fn place(&self, cell: &CellKey) -> bool {
            *cell == self.0
        }
        fn around(&self, _: Pos, _: f32) -> bool {
            false
        }
    }

    /// Only what others may have changed since is asked for, once for each time it is read. Red with everything noted that was read, and with nothing taken away.
    #[test]
    fn what_is_read_of_a_place_where_others_are_is_noted_once() {
        let mut w = town();
        let far = w.places().cell(id(22)).expect("a cell");
        w.set_others(Some(std::sync::Arc::new(There(far))));
        let snap = |w: &World| w.snapshot(Frame(4));
        let looked = Looked::default();
        looked.note(&snap(&w), [id(10), id(22)]);
        looked.note(&snap(&w), [id(22)]);
        assert_eq!(looked.take(), [id(22)].into());
        assert!(looked.take().is_empty());
        w.set_others(None);
        looked.note(&snap(&w), [id(10), id(22)]);
        assert!(looked.take().is_empty(), "nobody else is there");
    }
}
