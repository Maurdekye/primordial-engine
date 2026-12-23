//! What a root says of each body, read from a saved state alone: its speeds, its awake flag, its sleep timer and its
//! [`BodyDigest`]. The rows of a group are made when first asked for, on whichever thread asks, and kept with its image,
//! as its [`crate::GroupDigest`]s are. So for two states that share a group nobody makes them twice, and no mark says
//! whether they still hold.

use std::collections::BTreeMap;

use box3d_rust::contact::contact_flags;
use box3d_rust::group::{GroupBody, GroupRef};
use box3d_rust::manifold::Manifold;
use box3d_rust::math_functions::VEC3_ZERO;
use pe_core::ids::ObjectId;

use crate::digest::{BodyDigest, Covered, Parts, covered_by, digest_of};
use crate::group::BodyGroup;
use crate::grouped::GroupedImage;

/// One body in a saved state, as [`crate::PhysicsWorld::velocity`], [`crate::PhysicsWorld::is_awake`] and
/// [`crate::PhysicsWorld::body_digests`] give it in the world that saved it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyRow {
    pub linear: [f32; 3],
    pub angular: [f32; 3],
    pub awake: bool,
    pub sleep_time: f32,
    pub digest: BodyDigest,
    /// Whether it is a player's ([`crate::PhysicsWorld::is_player`]).
    pub player: bool,
}

fn row_of(id: ObjectId, b: &GroupBody, player: bool, contacts: Vec<Covered<&[Manifold]>>) -> BodyRow {
    let state =
        |v: fn(&box3d_rust::body::BodyState) -> box3d_rust::math_functions::Vec3| b.state.as_ref().map_or(VEC3_ZERO, v);
    let (linear, angular) = (state(|s| s.linear_velocity), state(|s| s.angular_velocity));
    let (awake, sleep_time) = (b.state.is_some(), b.body.sleep_time);
    let parts = Parts { transform: b.sim.transform, linear, angular, awake, sleep_time };
    let digest = digest_of(id, &parts, contacts);
    let of = |v: box3d_rust::math_functions::Vec3| [v.x, v.y, v.z];
    BodyRow { linear: of(linear), angular: of(angular), awake, sleep_time, digest, player }
}

/// A static body's row: it covers no contact.
pub(crate) fn row_of_static(id: ObjectId, b: &GroupBody) -> BodyRow {
    row_of(id, b, false, Vec::new())
}

/// The members' rows, in the image's order.
pub(crate) fn rows_of_group(g: &BodyGroup) -> Vec<BodyRow> {
    let mut contacts: Vec<Vec<Covered<&[Manifold]>>> = g.objects.iter().map(|_| Vec::new()).collect();
    for c in &g.image().contacts {
        if c.contact.flags & contact_flags::TOUCHING == 0 {
            continue;
        }
        let id = |r: GroupRef| match r {
            GroupRef::Member(i) => (g.objects[i], false),
            GroupRef::Static(i) => (g.statics[i], true),
        };
        for (own, other, is_a) in [(c.a, c.b, true), (c.b, c.a, false)] {
            let GroupRef::Member(i) = own.0 else { continue };
            let (other_id, other_static) = id(other.0);
            if covered_by(g.objects[i], other_id, other_static) {
                contacts[i].push(Covered {
                    other: other_id,
                    own_shape: own.1 as u32,
                    other_shape: other.1 as u32,
                    is_a,
                    manifolds: &c.contact.manifolds,
                });
            }
        }
    }
    let row = |((&id, b), contacts)| row_of(id, b, g.is_player(id), contacts);
    g.objects.iter().zip(&g.image().bodies).zip(contacts).map(row).collect()
}

impl GroupedImage {
    /// The rows of the bodies whose row may be another than in `before`, in id order, `None` for a body that is gone;
    /// without `before`, every body's. Costs the groups and the static bodies the two don't share.
    pub fn body_rows_since(&self, before: Option<&GroupedImage>) -> Vec<(ObjectId, Option<BodyRow>)> {
        let mut out = BTreeMap::new();
        let none = GroupedImage::default();
        let before = before.unwrap_or(&none);
        // What `before` had first, so that what this state has takes its place, whichever groups the bodies were in.
        self.groups.diff(&before.groups, |_, _, was| {
            out.extend(was.into_iter().flat_map(|g| g.members.iter().map(|&id| (id, None))));
        });
        self.statics().diff(before.statics(), |id, _, _| {
            out.insert(id, None);
        });
        self.groups.diff(&before.groups, |_, now, _| {
            out.extend(now.into_iter().flat_map(|g| g.rows()).map(|&(id, row)| (id, Some(row))));
        });
        self.statics().diff(before.statics(), |id, now, _| {
            if let Some(s) = now {
                out.insert(id, Some(s.row(id)));
            }
        });
        out.remove(&crate::world::ANCHOR);
        out.into_iter().collect()
    }

    /// One body's row, as [`Self::body_rows_since`] gives it; `None` for no such body.
    pub fn body_row(&self, id: ObjectId) -> Option<BodyRow> {
        if id == crate::world::ANCHOR {
            return None;
        }
        if let Some(s) = self.statics().get(&id) {
            return Some(s.row(id));
        }
        self.groups.row_of(id)
    }

    /// The first `most` bodies after `after` (from the first with `None`), in id order.
    pub fn bodies_after(&self, after: Option<ObjectId>, most: usize) -> Vec<ObjectId> {
        let statics = after.map_or_else(|| self.statics().iter(), |id| self.statics().iter_after(id));
        let mut out = self.groups.members_after(after, most);
        out.extend(statics.take(most).map(|(&id, _)| id));
        out.sort_unstable();
        out.truncate(most);
        // The last id there is.
        out.retain(|id| *id != crate::world::ANCHOR);
        out
    }
}
