//! What a publication keeps for the next ones (replica.md 7): the frame view lists every object, and most of them are
//! as they were, so a view's objects are the last view's with only some built again.
//!
//! - **Which are built again** at a publication: those the world model says may differ since the last one
//!   ([`crate::WorldModel::view_changed`]), and those of the replica's own part of the view, the velocities and flags
//!   (`ReplicaImpl::built_again`).
//! - **The rest is shared** with the last view ([`ViewObjects`]), whoever still holds it, and never written.

use pe_seams::{ObjectId, ViewObject, ViewObjects};

use crate::world::ViewMark;

#[derive(Default)]
pub(crate) struct KeptView {
    /// The world at the last publication; `None` before one that kept anything.
    pub mark: Option<ViewMark>,
    /// The objects the last publication gave a velocity or a flag, in id order: neither is in any row.
    pub restless: Vec<ObjectId>,
    /// The publications that built every object.
    pub wholes: u64,
    /// How far the rolling check has gone round ([`KeptView::round`]).
    looked: usize,
    /// How often that check found objects wrong; several in one publication are once.
    pub misses: u32,
}

/// How many objects of the view, and how many of the world's, each publication builds again only to compare them.
const LOOKED_AT: usize = 4;

impl KeptView {
    /// A few objects to build again though nothing says that they changed, another few each time and all of them in turn:
    /// were a change ever missed, the object would stay on show as it was, and no signature covers a view. From `view`,
    /// which may have one the world has no more, and from the world's by number (`placed`,
    /// [`crate::WorldModel::view_placed`]), which may have one the view lacks. The same work in a world of any size; a
    /// larger one takes longer to go round.
    pub fn round(&mut self, view: &ViewObjects, placed: impl Fn(usize) -> Option<ObjectId>) -> Vec<ObjectId> {
        let len = view.len();
        let at = self.looked;
        self.looked = at.wrapping_add(LOOKED_AT);
        let mut ids = Vec::with_capacity(2 * LOOKED_AT);
        for k in (0..LOOKED_AT).map(|k| at.wrapping_add(k)) {
            ids.extend(view.nth(k % len.max(1)).map(|o| o.id));
            // Half a round ahead: together the two are round in half the time.
            ids.extend(placed(k.wrapping_add(len / 2)));
        }
        ids
    }
}

/// `last` with `ids`' objects as `fresh` has them: replaced, put in or, those `fresh` lacks, left out. `ids` and `fresh`
/// are in id order.
pub(crate) fn put(last: &ViewObjects, ids: &[ObjectId], fresh: Vec<ViewObject>) -> ViewObjects {
    let mut objects = last.clone();
    let mut fresh = fresh.into_iter().peekable();
    for id in ids {
        match fresh.next_if(|o| o.id == *id) {
            Some(o) => objects.put(o),
            None => drop(objects.remove(*id)),
        }
    }
    debug_assert!(fresh.next().is_none(), "one built that wasn't asked for");
    objects
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::{Pos, ViewFlags};

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn object(n: u128, radius: f32) -> ViewObject {
        ViewObject {
            id: oid(n),
            class: pe_seams::ObjectClass::World,
            pos: Pos::ORIGIN,
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            shape: None,
            appearance: None,
            light: None,
            sound: None,
            face: None,
            radius,
            hand_of: None,
            body_of: None,
            held_by: None,
            grip: None,
            fingers: None,
            flags: ViewFlags::default(),
            version: None,
        }
    }

    fn list(of: &[(u128, f32)]) -> Vec<ViewObject> {
        of.iter().map(|&(n, r)| object(n, r)).collect()
    }

    #[test]
    fn objects_are_put_in_place_added_and_left_out_in_order() {
        let old = || list(&[(2, 0.0), (4, 0.0), (6, 0.0), (8, 0.0)]);
        let put = |ids: &[u128], fresh: &[(u128, f32)]| {
            super::put(&old().into(), &ids.iter().map(|&n| oid(n)).collect::<Vec<_>>(), list(fresh))
                .iter()
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(put(&[], &[]), old());
        assert_eq!(put(&[4, 8], &[(4, 1.0), (8, 1.0)]), list(&[(2, 0.0), (4, 1.0), (6, 0.0), (8, 1.0)]));
        assert_eq!(put(&[5], &[(5, 1.0)]), list(&[(2, 0.0), (4, 0.0), (5, 1.0), (6, 0.0), (8, 0.0)]));
        assert_eq!(put(&[4], &[]), list(&[(2, 0.0), (6, 0.0), (8, 0.0)]));
        // One in neither, one gone, one new and one replaced; the count is the same as before.
        assert_eq!(put(&[1, 2, 3, 8], &[(3, 1.0), (8, 1.0)]), list(&[(3, 1.0), (4, 0.0), (6, 0.0), (8, 1.0)]));
        assert_eq!(
            put(&[1, 9], &[(1, 1.0), (9, 1.0)]).iter().map(|o| o.id).collect::<Vec<_>>(),
            [1, 2, 4, 6, 8, 9].map(oid)
        );
        assert_eq!(put(&[2, 4, 6, 8], &[]), []);
    }
}
