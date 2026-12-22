//! What a publication keeps for the next ones (replica.md 7): the frame view lists every object, and most of them are
//! as they were, so the list is an older view's with only the others built again.
//!
//! - **Which are built again** at a publication: those the world model says may differ since the last one
//!   ([`crate::WorldModel::view_changed`]), and those of the replica's own part of the view, the velocities and flags
//!   (`ReplicaImpl::built_again`). Each publication's set is kept a while, in id order.
//! - **Whose list it is:** the newest older view that nobody holds any more. It lacks what every publication after it
//!   built again, not only what differs now: a ball that rolled in it may lie still since long before the last one.
//! - **A view that someone holds is never written:** its list is taken only by unwrapping the last reference to it.

use std::collections::VecDeque;
use std::sync::Arc;

use pe_seams::{FrameView, ObjectId, ViewObject};

use crate::world::ViewMark;

/// The publications a list can be behind. pe-render holds the newest 8 views.
const BEHIND: usize = 16;
/// The free views kept beside those others hold: the one the next publication takes, and one more.
const FREE: usize = 2;

#[derive(Default)]
pub(crate) struct KeptView {
    /// The world at the last publication; `None` before one that kept anything.
    pub mark: Option<ViewMark>,
    /// The objects the last publication gave a velocity or a flag, in id order: neither is in any row.
    pub restless: Vec<ObjectId>,
    /// The publications that built every object.
    pub wholes: u64,
    /// The publications so far.
    number: u64,
    /// What each of the last publications built again, the newest last.
    built: VecDeque<Vec<ObjectId>>,
    /// Views before the last one, with their numbers, oldest first.
    older: VecDeque<(u64, Arc<FrameView>)>,
}

impl KeptView {
    /// The list to start the next publication from, which builds `again` anew, and the objects of it to put in place:
    /// `again` and what the list is behind by. `last` is the last publication's view.
    pub fn start(&mut self, again: Vec<ObjectId>, last: &FrameView) -> (Vec<ViewObject>, Vec<ObjectId>) {
        self.built.push_back(again.clone());
        let free = self.older.iter().rposition(|(_, v)| Arc::strong_count(v) == 1);
        let taken = free.and_then(|i| self.older.remove(i));
        if let Some((number, view)) = taken
            && let Ok(view) = Arc::try_unwrap(view)
        {
            // The sets of the publications after it, this one's among them.
            let behind = (self.number + 1 - number) as usize;
            let mut ids: Vec<ObjectId> = self.built.iter().rev().take(behind).flatten().copied().collect();
            ids.sort_unstable();
            ids.dedup();
            return (view.objects, ids);
        }
        (last.objects.clone(), again)
    }

    /// The next publication is out, and `last` was the one before it. `whole`: it built every object, so no earlier list
    /// can be brought up to it.
    pub fn published(&mut self, last: Arc<FrameView>, whole: bool, mark: Option<ViewMark>, restless: Vec<ObjectId>) {
        if whole {
            self.wholes += 1;
            self.built.clear();
            self.older.clear();
        } else {
            self.older.push_back((self.number, last));
        }
        self.number += 1;
        (self.mark, self.restless) = (mark, restless);
        while self.built.len() > BEHIND {
            self.built.pop_front();
        }
        let reach = self.number - self.built.len() as u64;
        self.older.retain(|(n, _)| *n >= reach);
        let mut free = 0;
        for i in (0..self.older.len()).rev() {
            if Arc::strong_count(&self.older[i].1) == 1 {
                free += 1;
                if free > FREE {
                    self.older.remove(i);
                }
            }
        }
    }
}

/// `list` with `ids`' objects as `fresh` has them: replaced, put in or, those `fresh` lacks, left out. All three are in id
/// order, and so is the result.
pub(crate) fn put(mut list: Vec<ViewObject>, ids: &[ObjectId], fresh: Vec<ViewObject>) -> Vec<ViewObject> {
    let mut places = Vec::with_capacity(fresh.len());
    let mut next = fresh.iter().peekable();
    let same = ids.iter().all(|id| {
        let has = next.next_if(|o| o.id == *id).is_some();
        let place = list.binary_search_by_key(id, |o| o.id).ok();
        places.extend(place.filter(|_| has));
        place.is_some() == has
    });
    if same {
        for (place, o) in places.into_iter().zip(fresh) {
            list[place] = o;
        }
        return list;
    }
    let mut out = Vec::with_capacity(list.len() + fresh.len());
    let mut fresh = fresh.into_iter().peekable();
    let mut ids = ids.iter().peekable();
    for o in list {
        while let Some(f) = fresh.next_if(|f| f.id <= o.id) {
            out.push(f);
        }
        while ids.next_if(|id| **id < o.id).is_some() {}
        if ids.peek() != Some(&&o.id) {
            out.push(o);
        }
    }
    out.extend(fresh);
    out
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

    fn view(objects: Vec<ViewObject>) -> Arc<FrameView> {
        Arc::new(FrameView { objects, ..crate::replica::empty_view(pe_seams::DomainId(0)) })
    }

    fn list(of: &[(u128, f32)]) -> Vec<ViewObject> {
        of.iter().map(|&(n, r)| object(n, r)).collect()
    }

    #[test]
    fn objects_are_put_in_place_added_and_left_out_in_order() {
        let old = || list(&[(2, 0.0), (4, 0.0), (6, 0.0), (8, 0.0)]);
        let put = |ids: &[u128], fresh: &[(u128, f32)]| {
            super::put(old(), &ids.iter().map(|&n| oid(n)).collect::<Vec<_>>(), list(fresh))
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

    /// One publication: the objects of `again` get its number as their radius.
    fn publish(k: &mut KeptView, last: &mut Arc<FrameView>, truth: &mut [ViewObject], again: &[u128], n: f32) -> usize {
        for o in truth.iter_mut().filter(|o| again.contains(&o.id.to_u128())) {
            o.radius = n;
        }
        let (old, ids) = k.start(again.iter().map(|&n| oid(n)).collect(), last);
        let fresh = truth.iter().filter(|o| ids.contains(&o.id)).cloned().collect();
        let objects = put(old, &ids, fresh);
        assert_eq!(objects, truth, "publication {n}");
        let before = std::mem::replace(last, view(objects));
        k.published(before, false, None, Vec::new());
        ids.len()
    }

    /// The reader holds the newest eight, as pe-render does, so each list taken is several publications old, and the
    /// objects that changed only in between are brought up too.
    #[test]
    fn an_older_list_catches_up_on_every_publication_since() {
        let mut truth = list(&(1..=20).map(|n| (n, 0.0)).collect::<Vec<_>>());
        let mut last = view(truth.clone());
        let mut k = KeptView::default();
        k.published(view(Vec::new()), true, None, Vec::new());
        let mut reader = VecDeque::from([last.clone()]);
        let mut most = 0;
        for n in 1..=60u32 {
            // Each object changes at three publications and then rests.
            let first = u128::from(n % 20);
            let again: Vec<u128> = (first.max(1)..=(first + 2).min(20)).collect();
            most = most.max(publish(&mut k, &mut last, &mut truth, &again, n as f32));
            reader.push_back(last.clone());
            if reader.len() > 8 {
                reader.pop_front();
            }
            let free = k.older.iter().filter(|(_, v)| Arc::strong_count(v) == 1).count();
            assert!(free <= FREE, "{free} free ones kept");
            assert!(k.built.len() <= BEHIND);
        }
        assert!(most > 3, "an older list was taken, so more than one publication's set was put in place: {most}");
    }

    /// A reader that keeps every view: each stays as it was published, and the next lists are copies.
    #[test]
    fn a_view_someone_holds_is_never_written() {
        let mut truth = list(&[(1, 0.0), (2, 0.0), (3, 0.0)]);
        let mut last = view(truth.clone());
        let mut k = KeptView::default();
        k.published(view(Vec::new()), true, None, Vec::new());
        let mut held = vec![(last.clone(), truth.clone())];
        for n in 1..=40u32 {
            let put = publish(&mut k, &mut last, &mut truth, &[u128::from(n % 3) + 1], n as f32);
            assert_eq!(put, 1, "a copy of the last list is behind by nothing");
            held.push((last.clone(), truth.clone()));
        }
        for (v, as_published) in held {
            assert_eq!(v.objects, as_published);
        }
    }

    #[test]
    fn nothing_from_before_a_whole_list_is_used() {
        let mut truth = list(&[(1, 0.0), (2, 0.0)]);
        let mut last = view(truth.clone());
        let mut k = KeptView::default();
        k.published(view(Vec::new()), true, None, Vec::new());
        for n in 1..=4u32 {
            publish(&mut k, &mut last, &mut truth, &[1], n as f32);
        }
        truth[1].radius = 9.0;
        let before = std::mem::replace(&mut last, view(truth.clone()));
        k.published(before, true, None, Vec::new());
        assert!(k.older.is_empty() && k.built.is_empty());
        publish(&mut k, &mut last, &mut truth, &[1], 10.0);
    }
}
