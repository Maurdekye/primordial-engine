//! What a publication keeps for the next ones (replica.md 7): the frame view lists every object, and most of them are
//! as they were, so a view's objects are the last view's with only some built again.
//!
//! - **Which are built again** at a publication: those the world model says may differ since the last one
//!   ([`crate::WorldModel::view_changed`]), and those of the replica's own part of the view, the velocities and flags
//!   (`ReplicaImpl::built_again`).
//! - **The rest is shared** with the last view ([`ViewObjects`]), whoever still holds it, and never written.

use std::fmt::Debug;

use pe_seams::{ObjectId, ViewFlags, ViewObject, ViewObjects};

use crate::world::{Place, ViewChanged, ViewMark, WorldModel};

#[derive(Default)]
pub(crate) struct KeptView {
    /// The world at the last publication; `None` before one that kept anything.
    pub mark: Option<ViewMark>,
    /// The objects the last publication gave a velocity or a flag, in id order: neither is in any row.
    pub restless: Vec<ObjectId>,
    /// The publications that built every object.
    pub wholes: u64,
    /// How many objects the last publication built.
    pub built: usize,
    /// How far the rolling check has gone round ([`KeptView::round`]).
    looked: usize,
    /// How often that check found objects wrong; several in one publication are once.
    pub misses: u32,
    /// What it found the last time, for the message ([`wrong`]).
    pub wrong: Option<String>,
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

/// The entries of `again` (in id order) as the world model has them now. Those not in `changed.any` or `looked` (sorted) may
/// only have moved since the view with `last`: such an entry is the last one at its new place, which takes a fraction of
/// building it.
pub(crate) fn build<W: WorldModel>(
    world: &W,
    last: &ViewObjects,
    again: &[ObjectId],
    changed: &ViewChanged,
    looked: &[ObjectId],
) -> Vec<ViewObject> {
    let (mut whole, mut moved) = (Vec::new(), Vec::new());
    for id in again {
        let known = changed.any.binary_search(id).is_err() && looked.binary_search(id).is_err();
        let was = if known { last.get(*id) } else { None };
        // A bounding radius goes by the scale.
        match was.and_then(|was| Some((was, world.place_in_view(*id)?))).filter(|(was, p)| was.scale == p.2) {
            Some((was, place)) => moved.push((was, place)),
            None => whole.push(*id),
        }
    }
    let mut whole = world.view_some(&whole).into_iter().peekable();
    let mut moved = moved.into_iter().peekable();
    let mut out = Vec::with_capacity(again.len());
    for id in again {
        match moved.next_if(|(was, _)| was.id == *id) {
            Some((was, place)) => out.push(at(was, place)),
            None => out.extend(whole.next_if(|o| o.id == *id)),
        }
    }
    out
}

/// `was` at `place`, without what the replica adds to an entry.
fn at(was: &ViewObject, (pos, rotation, scale): Place) -> ViewObject {
    ViewObject {
        pos,
        rotation,
        scale,
        linear_velocity: [0.0; 3],
        angular_velocity: [0.0; 3],
        flags: ViewFlags::default(),
        ..was.clone()
    }
}

/// `was` with all that a move alone changes as `now` has it. Both radii, of what is solid and of what is drawn, go by the
/// scale, so they are `now`'s too if that differs.
fn follow(was: &ViewObject, now: &ViewObject) -> ViewObject {
    let mut out = ViewObject {
        linear_velocity: now.linear_velocity,
        angular_velocity: now.angular_velocity,
        flags: now.flags,
        radius: if was.scale == now.scale { was.radius } else { now.radius },
        ..at(was, (now.pos, now.rotation, now.scale))
    };
    if was.scale != now.scale
        && let (Some(was), Some(now)) = (&mut out.drawn, &now.drawn)
    {
        was.radius = now.radius;
    }
    out
}

/// What the last view had wrong about `id`, for the message; `None` if nothing. `was` is its entry there and `now` the one
/// built anew. If it `moved`, a new place, speed or scale is no fault.
pub(crate) fn wrong(id: ObjectId, was: Option<&ViewObject>, now: Option<&ViewObject>, moved: bool) -> Option<String> {
    let what = match (was, now) {
        // One that came or went was named as changed.
        (None, _) | (_, None) if moved => return None,
        (None, None) => return None,
        (None, Some(_)) => "the view lacked it".to_string(),
        (Some(_), None) => "the view still had it".to_string(),
        (Some(was), Some(now)) => {
            let followed = moved.then(|| follow(was, now));
            let kept = followed.as_ref().unwrap_or(was);
            // By their print: a NaN isn't equal to itself.
            if kept == now || format!("{kept:?}") == format!("{now:?}") {
                return None;
            }
            format!("scale {:?} before, {:?} now; {}", was.scale, now.scale, differences(kept, now))
        }
    };
    Some(format!("{:032x}: {what}", id.to_u128()))
}

/// Each field of `kept` that `now` has otherwise, and both values, cut short.
fn differences(kept: &ViewObject, now: &ViewObject) -> String {
    let mut out = Vec::new();
    let mut look = |name: &str, kept: &dyn Debug, now: &dyn Debug| {
        let [kept, now] = [kept, now].map(|v| format!("{v:?}"));
        if kept != now {
            let short = |v: &str| v.chars().take(120).collect::<String>();
            out.push(format!("{name} was {}, is {}", short(&kept), short(&now)));
        }
    };
    macro_rules! fields {
        ($($field:ident),*) => { $(look(stringify!($field), &kept.$field, &now.$field);)* };
    }
    fields!(class, pos, rotation, scale, linear_velocity, angular_velocity, shape, light, sound, face, file, radius);
    fields!(hand_of, body_of, held_by, grip, fingers, flags, version);
    match (&kept.drawn, &now.drawn) {
        (Some(kept), Some(now)) => {
            look("drawn.mesh", &kept.mesh, &now.mesh);
            look("drawn.radius", &kept.radius, &now.radius);
            look("drawn.shadows", &kept.shadows, &now.shadows);
            look("drawn.material", &kept.material, &now.material);
        }
        (kept, now) => look("drawn", kept, now),
    }
    out.join("; ")
}

/// `last` with `ids`' objects as `fresh` has them: replaced, put in or, those `fresh` lacks, left out. `ids` and `fresh`
/// are in id order.
pub(crate) fn put(last: &ViewObjects, ids: &[ObjectId], fresh: Vec<ViewObject>) -> ViewObjects {
    let mut objects = last.clone();
    let mut built = fresh.iter().peekable();
    for id in ids {
        if built.next_if(|o| o.id == *id).is_none() {
            objects.remove(*id);
        }
    }
    debug_assert!(built.next().is_none(), "one built that wasn't asked for");
    objects.put_all(fresh);
    objects
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::Pos;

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
            light: None,
            sound: None,
            drawn: None,
            face: None,
            file: None,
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
