//! Re-solve step 4, route (b): a group of bodies saved out of a physics world and put into another, or back into the
//! same one once removed (box3d-fork's `group` module, through the object and joint tables).
//!
//! Exact only under Box3D's canonical rules (`World::canonical_contact_order`) with every shape keyed
//! ([`PhysicsWorld::set_canonical_keys`]): then a group's step depends on the group alone, and the world after a
//! write-back equals a full replay's up to Box3D's ids and slots (the step-4 groundwork's comparison, on its docket
//! item).

use box3d_rust::body::make_body_id;
use box3d_rust::group::{
    GroupImage, group_closure, group_partition, insert_group, insert_group_into_fresh, save_body, save_group,
};
use box3d_rust::id::JointId;
use box3d_rust::id_free::{GroupKeys, encode_body, encode_group};
use box3d_rust::solver_set::{FIRST_SLEEPING_SET, STATIC_SET};
use box3d_rust::types::BodyType;
use pe_core::ids::ObjectId;

use crate::error::PhysicsError;
use crate::player::PlayerState;
use crate::world::{ANCHOR, JointEntry, JointKey, JointKind, PhysicsWorld};

/// One group's solver state, by object ids.
#[derive(Clone, Debug)]
pub struct BodyGroup {
    /// The members, in the image's order.
    pub objects: Vec<ObjectId>,
    /// The static bodies the group touches or nearly touches.
    pub statics: Vec<ObjectId>,
    /// Each of the image's joints: its key and kind.
    pub(crate) joints: Vec<(JointKey, JointKind)>,
    /// The members' player states ([`PhysicsWorld::move_player`]), by object: group state, in the group's hash (each
    /// body record's extra).
    pub(crate) players: Vec<(ObjectId, PlayerState)>,
    pub(crate) image: GroupImage,
}

/// One group at this frame, as re-solve step 4 groups bodies ([`box3d_rust::id_free::groups`], the groups
/// [`PhysicsWorld::group_digests`] hashes): an island, awake or asleep, or a non-static body with no island. For
/// display (the group-tint debug view); like a digest's key, nothing here is an identity across frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveGroup {
    /// Its members, sorted; the least is its key.
    pub members: Vec<ObjectId>,
    /// It sleeps: its bodies are in a sleeping solver set. An island's bodies share its set, and the id-free encoder
    /// refuses a sleeping set of more than one island, so any member answers. A body in Box3D's disabled set would
    /// read as awake; pe-physics never disables a body.
    pub asleep: bool,
}

impl BodyGroup {
    /// Each member shape's box in the broad-phase tree when saved, as (object, place on its body, box): what Box3D's
    /// pair test read then, and what the proxy-move log gives (L4 piece 5's ghosts at K). Not `fat` (the narrow
    /// phase's `World::fat_aabbs`), which can differ. The place is the shape's canonical key's.
    pub(crate) fn shape_tree_boxes(&self) -> impl Iterator<Item = (ObjectId, u32, crate::Bounds)> + '_ {
        self.objects.iter().zip(&self.image.bodies).flat_map(|(&id, b)| {
            b.shapes.iter().map(move |s| (id, s.shape.canonical_key.1, crate::Bounds::of(s.tree_box)))
        })
    }

    /// Whether a shape's broad-phase leaf carried the moved mark when saved.
    pub(crate) fn any_moved(&self) -> bool {
        let image = &self.image;
        let marked = |b: &usize| image.bodies[*b].shapes.iter().any(|s| s.moved);
        // What stands still keeps its mark until it goes on, so the next step doesn't clear it.
        let stands: std::collections::BTreeSet<usize> =
            image.islands.iter().filter(|i| i.stands).flat_map(|i| i.bodies.iter().copied()).collect();
        (0..image.bodies.len()).any(|b| marked(&b) && !stands.contains(&b))
    }

    /// The id-free records of the groups its members are in ([`box3d_rust::id_free::encode_group`]), from the image alone:
    /// what [`PhysicsWorld::group_digests`] hashes for them in the world it was saved from.
    pub(crate) fn records(&self) -> Vec<box3d_rust::id_free::GroupRecords> {
        let raw = |ids: &[ObjectId]| ids.iter().map(|o| o.to_u128()).collect::<Vec<u128>>();
        let (members, statics) = (raw(&self.objects), raw(&self.statics));
        let extra = |m: usize| {
            let player = self.players.iter().find(|(o, _)| *o == self.objects[m]);
            player.map_or_else(Vec::new, |(_, p)| p.bytes().to_vec())
        };
        let joint = |j: usize| (self.joints[j].0.0, vec![self.joints[j].1 as u8]);
        let keys = GroupKeys { members: &members, statics: &statics, body_extra: &extra, joint: &joint };
        encode_group(&self.image, &keys)
    }

    pub(crate) fn image(&self) -> &GroupImage {
        &self.image
    }

    pub(crate) fn is_player(&self, id: ObjectId) -> bool {
        self.players.iter().any(|(p, _)| *p == id)
    }

    /// Its size in memory, in bytes ([`GroupImage::bytes`] and the object tables).
    pub fn bytes(&self) -> usize {
        use std::mem::size_of;
        size_of::<BodyGroup>() - size_of::<GroupImage>()
            + (self.objects.len() + self.statics.len()) * size_of::<ObjectId>()
            + self.joints.len() * size_of::<(JointKey, JointKind)>()
            + self.players.len() * size_of::<(ObjectId, PlayerState)>()
            + self.image.bytes()
    }

    /// How many contacts (touching or not) and joints the group holds.
    pub fn sizes(&self) -> (usize, usize) {
        (self.image.contacts.len(), self.image.joints.len())
    }

    /// The image's content for comparing two saves of one group: all but the saving world's step and the links of
    /// contact and joint edges on outside static bodies (their lists change with other groups' contacts and joints,
    /// and `insert_group` rewires them).
    #[cfg(debug_assertions)]
    pub(crate) fn content(&self) -> String {
        use box3d_rust::group::GroupRef;
        let mut g = self.clone();
        g.image.step_index = 0;
        for c in &mut g.image.contacts {
            // A non-touching contact of a sleeping group sits in Box3D's one disabled set, shared by every sleeping
            // island, so its place there moves when another island's contacts leave it (swap-remove), the group
            // untouched. insert_group never reads it (it gives the contact a new place) [V, fork group.rs], so it is
            // not content (L3: the replica's suite found it).
            if c.contact.flags & box3d_rust::contact::contact_flags::TOUCHING == 0 {
                c.contact.local_index = -1;
            }
            for (edge, side) in c.contact.edges.iter_mut().zip([c.a.0, c.b.0]) {
                if matches!(side, GroupRef::Static(_)) {
                    (edge.prev_key, edge.next_key) = (-1, -1);
                }
            }
            // Nor is a static body's place among the statics: it moves when another static goes, Box3D keeps the contact's
            // copy of it right, and insert_group finds it anew.
            let place = [&mut c.contact.encoded_body_sim_a, &mut c.contact.encoded_body_sim_b];
            for (encoded, side) in place.into_iter().zip([c.a.0, c.b.0]) {
                if matches!(side, GroupRef::Static(_)) {
                    *encoded = -1;
                }
            }
        }
        for j in &mut g.image.joints {
            for (edge, side) in j.joint.edges.iter_mut().zip([j.a, j.b]) {
                if matches!(side, GroupRef::Static(_)) {
                    (edge.prev_key, edge.next_key) = (-1, -1);
                }
            }
        }
        format!("{g:?}")
    }
}

impl PhysicsWorld {
    fn index(&self, id: ObjectId) -> Result<i32, PhysicsError> {
        self.bodies.get(&id).map(|b| b.index1 - 1).ok_or(PhysicsError::NotBound(id))
    }

    fn object(&self, index: i32) -> Option<ObjectId> {
        self.objects.get(&(index + 1)).copied()
    }

    /// What a saved state calls the static body `index`: its object, or [`ANCHOR`].
    pub(crate) fn static_name(&self, index: i32) -> Option<ObjectId> {
        self.object(index).or_else(|| (self.anchor.map(|b| b.index1 - 1) == Some(index)).then_some(ANCHOR))
    }

    /// The static body called `name` ([`Self::static_name`]), if there is one now.
    pub(crate) fn static_body(&self, name: ObjectId) -> Option<i32> {
        let body = if name == ANCHOR { self.anchor.as_ref() } else { self.bodies.get(&name) };
        body.map(|b| b.index1 - 1).filter(|&b| self.world.bodies[b as usize].set_index == STATIC_SET)
    }

    /// The group around `seeds` (its members, then the static bodies it touches), each by object id in id order:
    /// every non-static body reachable through contacts, touching or not, and joints. With `touching_only`, through
    /// touching contacts and joints only, for measuring reach.
    pub fn group_of(
        &self,
        seeds: &[ObjectId],
        touching_only: bool,
    ) -> Result<(Vec<ObjectId>, Vec<ObjectId>), PhysicsError> {
        let seeds: Vec<i32> = seeds.iter().map(|&s| self.index(s)).collect::<Result<_, _>>()?;
        let (members, statics) = if touching_only {
            box3d_rust::group::touching_closure(&self.world, &seeds)
        } else {
            group_closure(&self.world, &seeds)
        };
        let ids = |v: Vec<i32>| {
            let mut v: Vec<ObjectId> = v.into_iter().filter_map(|i| self.object(i)).collect();
            v.sort();
            v
        };
        Ok((ids(members), ids(statics)))
    }

    /// The groups holding `seeds` (each as [`Self::group_of`] gives it, in id order), in the order the seeds first name
    /// them.
    pub(crate) fn partition(&self, seeds: &[ObjectId]) -> Result<Vec<Vec<ObjectId>>, PhysicsError> {
        let seeds: Vec<i32> = seeds.iter().map(|&s| self.index(s)).collect::<Result<_, _>>()?;
        let ids = |group: Vec<i32>| {
            let mut group: Vec<ObjectId> = group.into_iter().filter_map(|i| self.object(i)).collect();
            group.sort_unstable();
            group
        };
        Ok(group_partition(&self.world, &seeds).into_iter().map(ids).collect())
    }

    /// Every group with anything awake in it, each in id order. It costs their bodies.
    pub fn awake_groups(&self) -> Vec<Vec<ObjectId>> {
        self.partition(&self.awake_objects()).unwrap_or_default()
    }

    /// Every group at this frame, by least member, and the static bodies, sorted: [`LiveGroup`]. Only bodies bound to
    /// an object are listed (not a grab's anchor). O(bodies), with no hashing, so a display may read it each frame.
    pub fn live_groups(&self) -> (Vec<LiveGroup>, Vec<ObjectId>) {
        let w = &self.world;
        let mut groups: Vec<LiveGroup> = box3d_rust::id_free::groups(w)
            .into_iter()
            .filter_map(|bodies| {
                let asleep = bodies.first().is_some_and(|&b| w.bodies[b as usize].set_index >= FIRST_SLEEPING_SET);
                let mut members: Vec<ObjectId> = bodies.into_iter().filter_map(|b| self.object(b)).collect();
                members.sort();
                (!members.is_empty()).then_some(LiveGroup { members, asleep })
            })
            .collect();
        groups.sort_by(|a, b| a.members[0].cmp(&b.members[0]));
        let statics = (self.objects.iter())
            .filter(|&(index1, _)| w.bodies[(index1 - 1) as usize].type_ == BodyType::Static)
            .map(|(_, id)| id)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        (groups, statics)
    }

    /// Saves the group `members`, which must be closed: [`Self::group_of`] of any of them gives them all.
    pub fn save_group(&self, members: &[ObjectId]) -> Result<BodyGroup, PhysicsError> {
        self.usable()?;
        let mut objects = members.to_vec();
        objects.sort();
        let indices: Vec<i32> = objects.iter().map(|&m| self.index(m)).collect::<Result<_, _>>()?;
        let (closure, static_indices) = group_closure(&self.world, &indices);
        let mut sorted = indices.clone();
        sorted.sort_unstable();
        if closure != sorted {
            return Err(PhysicsError::InvalidValue("the group isn't closed"));
        }
        let statics: Vec<ObjectId> = static_indices
            .iter()
            .map(|&i| self.static_name(i).ok_or(PhysicsError::InvalidValue("an unbound static body")))
            .collect::<Result<_, _>>()?;
        let image = save_group(&self.world, &indices, &static_indices)
            .map_err(|_| PhysicsError::InvalidValue("the group can't be saved"))?;
        let joints = image
            .joints
            .iter()
            .map(|gj| {
                let key =
                    self.joint_key(gj.joint.joint_id).ok_or(PhysicsError::InvalidValue("a joint outside the table"))?;
                Ok::<_, PhysicsError>((key, self.joints[&key].kind))
            })
            .collect::<Result<_, _>>()?;
        let players = objects.iter().filter_map(|m| self.players.get(m).map(|p| (*m, *p))).collect();
        Ok(BodyGroup { objects, statics, joints, players, image })
    }

    /// Whether the body `b` of `id` has the records `group` has for it, its contacts' and joints' own left out.
    pub(crate) fn as_saved(&self, id: ObjectId, b: i32, group: &BodyGroup) -> Result<bool, PhysicsError> {
        let Ok(place) = group.objects.binary_search(&id) else { return Ok(false) };
        let now = save_body(&self.world, b).map_err(|_| PhysicsError::InvalidValue("the body can't be saved"))?;
        let extra = |p: Option<&PlayerState>| p.map_or_else(Vec::new, |p| p.bytes().to_vec());
        let then = extra(group.players.iter().find(|(o, _)| *o == id).map(|(_, p)| p));
        let key = id.to_u128();
        Ok(encode_body(&now, key, &extra(self.players.get(&id))) == encode_body(&group.image.bodies[place], key, &then))
    }

    /// Removes the group's members, their contacts and their joints.
    pub fn remove_group(&mut self, members: &[ObjectId]) -> Result<(), PhysicsError> {
        // What wakes meanwhile goes too.
        self.drain_went_on();
        let went = std::mem::take(&mut self.world.went_on);
        let out = members.iter().try_for_each(|&m| self.remove_quietly(m));
        self.world.went_on = went;
        if !self.went_on.is_empty() {
            let gone: std::collections::BTreeSet<ObjectId> = members.iter().copied().collect();
            self.went_on.iter_mut().for_each(|g| g.retain(|x| !gone.contains(x)));
            self.went_on.retain(|g| !g.is_empty());
        }
        out
    }

    /// Puts `group` into this world, which must not hold any of its members but must hold its static bodies; then
    /// keys the group's shapes and joints (nothing else moved, so the rest of the world keeps its keys). The members' player states come back with them. Two per-body values don't, being in no
    /// image or hash: a player's ground report ([`PhysicsWorld::player_ground`]) is empty until its next move, and a
    /// contact cap ([`PhysicsWorld::set_contact_cap`]) is unset, so a caller sets the caps again before stepping a
    /// written-back hand group (pe-replica's hand sync sets every hand's cap each frame, before the step).
    pub fn insert_group(&mut self, group: &BodyGroup) -> Result<(), PhysicsError> {
        self.insert_group_at(group, false)
    }

    /// [`Self::insert_group`] into a fresh scratch world, holding no moving body (refused otherwise, with nothing
    /// changed): the world also takes the step the group was saved at, with the end-event index by its parity, so the
    /// group steps there as it would have in the saved world. A world with other moving bodies keeps its own step: the
    /// counter is the whole world's.
    pub fn insert_group_into_fresh(&mut self, group: &BodyGroup) -> Result<(), PhysicsError> {
        self.insert_group_at(group, true)
    }

    fn insert_group_at(&mut self, group: &BodyGroup, fresh: bool) -> Result<(), PhysicsError> {
        self.usable()?;
        if fresh
            && self.world.solver_sets.iter().enumerate().any(|(i, s)| i as i32 != STATIC_SET && !s.body_sims.is_empty())
        {
            return Err(PhysicsError::InvalidValue("the world holds moving bodies"));
        }
        if let Some(&m) = group.objects.iter().find(|m| self.bodies.contains_key(m)) {
            return Err(PhysicsError::AlreadyBound(m));
        }
        let statics: Vec<i32> = (group.statics.iter())
            .map(|&s| self.static_body(s).ok_or(PhysicsError::NotBound(s)))
            .collect::<Result<_, _>>()?;
        // Fresh: the fork's insert_group_into_fresh takes the image's step and the end-event index by its parity
        // (the one place that rule lives; checked above, so its moving-body assert holds).
        let (bodies, joints) = if fresh {
            insert_group_into_fresh(&mut self.world, &group.image, &statics)
        } else {
            insert_group(&mut self.world, &group.image, &statics)
        };
        for (&id, &b) in group.objects.iter().zip(&bodies) {
            let body = make_body_id(&self.world, b);
            self.bodies.insert(id, body);
            self.objects.insert(body.index1, id);
            self.key_shapes(id, body);
            self.wrote(id);
        }
        self.players.extend(group.players.iter().copied());
        // New bound bodies: the hand sync's stale-body pass may not reuse an earlier clean pass (`bodies_gen`).
        self.bodies_changed(&group.objects);
        for (&(key, kind), &j) in group.joints.iter().zip(&joints) {
            let id = JointId {
                index1: j + 1,
                world0: self.world.world_id,
                generation: self.world.joints[j as usize].generation,
            };
            self.world.joints[j as usize].canonical_key = key.0;
            self.joints.insert(key, JointEntry { id, kind });
        }
        // Box3D registered the inserted group's links; name them now that the bodies have their objects.
        self.drain_couplings();
        Ok(())
    }
}
