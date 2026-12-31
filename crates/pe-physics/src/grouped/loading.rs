//! Taking a part of the world out of a kept state or a running world, and putting it in (regions, step 3a). A machine then
//! holds only what is near its player, and that comes out the same, bit for bit, as in the whole world
//! (tests/loading_groups.rs).
//!
//! **Loads and drops happen in the kept states:** a state from before a drop still has what was dropped, and one from after
//! a load's frame has what was loaded. So a rollback restores a kept state and steps on, with no rule of its own.
//!
//! Every state here must be by group ([`PhysicsWorld::save_by_group`]). Each call costs what it moves, never what stays.

use std::collections::BTreeSet;
use std::sync::Arc;

use box3d_rust::body::body_set_awake;
use box3d_rust::core::NULL_INDEX;
use box3d_rust::id_free::{read_world_record, world_record_as_of};
use box3d_rust::solver_set::{FIRST_SLEEPING_SET, set_slept_at};
use box3d_rust::step_log::missed_pairs;
use pe_core::ids::ObjectId;

use super::{GroupedCounts, GroupedImage, Keyframe, SavedGroup, Statics};
use crate::coupling::Bounds;
use crate::error::PhysicsError;
use crate::groups_digest::static_digest;
use crate::world::{ANCHOR, PhysicsWorld, fresh_gen};

/// What [`PhysicsWorld::put_in`] put into the world.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PutIn {
    /// The moving bodies that came, in id order, each with the box around its shapes' boxes: where it can be met.
    pub boxes: Vec<(ObjectId, Bounds)>,
    /// Pairs of one that came and one that was here which should have a contact and have none, in id order: they met, or one
    /// passed the other, while they were stepped apart. So both must be stepped again, together, from before that. Static
    /// ones are here too.
    pub missed: Vec<(ObjectId, ObjectId)>,
}

impl GroupedImage {
    /// The part of this state that holds `ids`: their groups, whole, and every static body among them or leaned on. With it
    /// come the objects in it that `ids` doesn't name, in id order. The step comes along, so it is stepped on as it would
    /// have been here ([`PhysicsWorld::from_keyframe_with`]). Refused if this state doesn't have one of them.
    pub fn only(&self, ids: &[ObjectId]) -> Result<(GroupedImage, Vec<ObjectId>), PhysicsError> {
        let (mut leasts, mut statics) = (BTreeSet::new(), Statics::default());
        for &id in ids {
            if let Some(least) = self.groups.least_of(id) {
                leasts.insert(least);
            } else {
                statics.insert(id, Arc::clone(self.statics.get(&id).ok_or(PhysicsError::NotBound(id))?));
            }
        }
        let groups: Vec<Arc<SavedGroup>> = leasts.iter().map(|l| Arc::clone(&self.groups[l])).collect();
        for s in groups.iter().flat_map(|g| &g.group.statics) {
            if !statics.contains_key(s) {
                statics.insert(*s, Arc::clone(self.statics.get(s).ok_or(PhysicsError::NotBound(*s))?));
            }
        }
        let named: BTreeSet<ObjectId> = ids.iter().copied().collect();
        let came = groups.iter().flat_map(|g| &g.members).chain(statics.keys());
        let along: BTreeSet<ObjectId> = came.copied().filter(|m| *m != ANCHOR && !named.contains(m)).collect();
        let all = groups.iter().flat_map(|g| &g.members).chain(statics.keys());
        let waits = self.waits.as_ref().map(|w| w.only(all));
        let part = GroupedImage {
            waits,
            statics_gen: fresh_gen(),
            bodies_gen: fresh_gen(),
            statics,
            groups: groups.into_iter().collect(),
            couplings: None,
            last_tree: Default::default(),
            ..self.clone()
        };
        Ok((part, along.into_iter().collect()))
    }

    /// This state without those of `fixed` that it holds as static bodies. A group that leans on one of them still names it: so it is only
    /// for putting together with a state that has them ([`Self::with`], [`Self::with_part`]).
    pub fn without_fixed(&self, fixed: impl IntoIterator<Item = ObjectId>) -> GroupedImage {
        let mut statics = self.statics.clone();
        fixed.into_iter().filter(|x| *x != ANCHOR).for_each(|x| drop(statics.remove(&x)));
        GroupedImage { statics, statics_gen: fresh_gen(), ..self.clone() }
    }

    /// Its static bodies alone.
    pub fn only_fixed(&self) -> GroupedImage {
        let waits = self.waits.as_ref().map(|w| w.only(self.statics.keys()));
        let groups = Default::default();
        GroupedImage {
            groups,
            waits,
            couplings: None,
            bodies_gen: fresh_gen(),
            last_tree: Default::default(),
            ..self.clone()
        }
    }

    /// Whether it holds `id`.
    pub fn holds(&self, id: ObjectId) -> bool {
        self.groups.least_of(id).is_some() || self.statics.contains_key(&id)
    }

    /// Whether it holds `id` as a static body.
    pub fn has_static(&self, id: ObjectId) -> bool {
        id != ANCHOR && self.statics.contains_key(&id)
    }

    /// Whether both hold `id` as a static body, and the same one.
    pub fn same_static(&self, other: &GroupedImage, id: ObjectId) -> bool {
        let (a, b) = (self.statics.get(&id), other.statics.get(&id));
        a.zip(b).is_some_and(|(a, b)| a.digest(id) == b.digest(id))
    }

    /// The objects it holds, moving then static, each in id order.
    pub fn objects(&self) -> impl Iterator<Item = ObjectId> + '_ {
        let moving = self.groups.members_after(None, usize::MAX);
        moving.into_iter().chain(self.statics.keys().copied().filter(|id| *id != ANCHOR))
    }

    /// This state and `other` together, both of one frame, which must have no object in common but static ones, the same in
    /// both. Refused too if a group of `other` leans on a static body neither has.
    ///
    /// Right only if nothing of the one met anything of the other until then ([`PutIn::missed`] finds some that did).
    pub fn with(&self, other: &GroupedImage) -> Result<GroupedImage, PhysicsError> {
        // Also what is static in the one and moves in the other.
        if let Some(&id) = other.groups.least.keys().find(|id| self.holds(**id)) {
            return Err(PhysicsError::AlreadyBound(id));
        }
        for (id, s) in &other.statics {
            let differs = self.statics.get(id).is_some_and(|was| was.digest(*id) != s.digest(*id));
            if differs || self.groups.least_of(*id).is_some() {
                return Err(PhysicsError::AlreadyBound(*id));
            }
        }
        self.replaced(other, &[])
    }

    /// This state with `other`, of the same frame, in place of the objects `ids` and of all that `other` has too: for what
    /// comes so late that `other` knows better what became of them. Refused with [`PhysicsError::ReachNotClosed`], naming
    /// the least member, if a group here has such an object and one that is neither: name its members too, or take the
    /// larger part of the other state. What is static in the one and moves in the other is one object all the same: an edit
    /// that only one of them knows of made it so.
    ///
    /// It is refused in the same way if a static body goes and a group here that stays leans on it: what became of that one is
    /// for `other` to say too.
    pub fn replaced(&self, other: &GroupedImage, ids: &[ObjectId]) -> Result<GroupedImage, PhysicsError> {
        if self.step != other.step || self.world != other.world {
            return Err(PhysicsError::InvalidValue("two states of different frames or settings"));
        }
        let ids: BTreeSet<ObjectId> = ids.iter().copied().collect();
        let moving = || other.groups.least.keys();
        let named = ids.iter().chain(moving()).chain(other.statics.keys());
        let gone: BTreeSet<ObjectId> = named.filter_map(|&id| self.groups.least_of(id)).collect();
        let goes = |m: &ObjectId| ids.contains(m) || other.holds(*m);
        if let Some(&least) = gone.iter().find(|l| !self.groups[*l].members.iter().all(goes)) {
            return Err(PhysicsError::ReachNotClosed(least));
        }
        let mut statics = self.statics.clone();
        let mut went: Vec<ObjectId> =
            ids.iter().chain(moving()).copied().filter(|id| statics.remove(id).is_some()).collect();
        let mut same = went.is_empty();
        for (id, s) in &other.statics {
            if statics.get(id).is_none_or(|was| was.digest(*id) != s.digest(*id)) {
                statics.insert(*id, Arc::clone(s));
                same = false;
            }
        }
        let leans = other.groups.values().flat_map(|g| &g.group.statics);
        if let Some(&s) = leans.into_iter().find(|s| !statics.contains_key(s)) {
            return Err(PhysicsError::NotBound(s));
        }
        // Over every group, but only when a wall goes.
        went.retain(|id| !statics.contains_key(id));
        went.sort_unstable();
        let leans = |g: &SavedGroup| g.group.statics.iter().any(|s| went.binary_search(s).is_ok());
        if !went.is_empty()
            && let Some((&least, _)) = self.groups.iter().find(|(l, g)| !gone.contains(l) && leans(g))
        {
            return Err(PhysicsError::ReachNotClosed(least));
        }
        let out = gone.iter().flat_map(|l| &self.groups[l].members).chain(&ids);
        let waits = super::both_waits(self.waits.as_ref(), out, other.waits.as_ref());
        let mut groups = self.groups.clone();
        groups.replace(&gone, other.groups.values().cloned().collect());
        // It keeps `bodies_gen`: that says since when a world's own log of what came and went counts, and what differs from
        // the world is found group by group ([`PhysicsWorld::changed_from`]).
        Ok(GroupedImage {
            statics_gen: if same { self.statics_gen } else { fresh_gen() },
            statics,
            groups,
            waits,
            couplings: None,
            ..self.clone()
        })
    }

    /// What it holds, as it is, at the frame of `other`: for what stood still while nobody was near it. Refused for other
    /// settings.
    pub fn at_frame_of(&self, other: &GroupedImage) -> Result<GroupedImage, PhysicsError> {
        let alike = match (&self.world, &other.world) {
            (Some(a), Some(b)) => read_world_record(a, b).is_some(),
            (a, b) => a.is_none() && b.is_none(),
        };
        if !alike {
            return Err(PhysicsError::InvalidValue("two states of different settings"));
        }
        Ok(GroupedImage {
            step: other.step,
            inv_h: other.inv_h,
            inv_dt: other.inv_dt,
            end_events: other.end_events,
            world: other.world.clone(),
            ..self.clone()
        })
    }

    /// [`Self::at_frame_of`], `before` steps earlier: to be stepped alone up to that frame, in a world of its own.
    pub fn stood(&self, other: &GroupedImage, before: u64) -> Result<GroupedImage, PhysicsError> {
        let mut then = self.at_frame_of(other)?;
        then.step = then.step.checked_sub(before).ok_or(PhysicsError::InvalidValue("before the first frame"))?;
        // Box3D's two end-event buffers take turns, one step each.
        if before & 1 == 1 {
            then.end_events = 1 - then.end_events;
        }
        // What is put in later on goes by the world's own record, which says the step as well.
        if let Some(record) = &then.world {
            let as_of = world_record_as_of(record, then.step, then.end_events);
            then.world = Some(as_of.ok_or(PhysicsError::InvalidValue("no record of a world"))?);
        }
        Ok(then)
    }
}

impl PhysicsWorld {
    /// [`Self::save_keyframe`] that is by group however little rests, the first too: a state saved whole can't be taken
    /// apart. Refused where no such state can hold this world (a joint between two static bodies).
    pub fn save_by_group(&mut self, prev: Option<&Keyframe>) -> Result<(Keyframe, GroupedCounts), PhysicsError> {
        let prev = match prev {
            Some(Keyframe::Grouped(g)) => Some(g),
            _ => None,
        };
        let (mut image, counts) = self.save_grouped(prev)?;
        image.couplings = self.coupling_state();
        Ok((Keyframe::Grouped(image), counts))
    }

    /// What `image` holds, as it is, at this world's frame ([`GroupedImage::at_frame_of`]): to be put in here though it is of an earlier one.
    pub fn as_of_now(&self, image: &GroupedImage) -> Result<GroupedImage, PhysicsError> {
        let now = GroupedImage {
            step: self.world.step_index,
            inv_h: self.world.inv_h,
            inv_dt: self.world.inv_dt,
            end_events: self.world.end_event_array_index,
            world: self.world_part(),
            groups: Default::default(),
            statics: Default::default(),
            couplings: None,
            waits: None,
            ..image.clone()
        };
        image.at_frame_of(&now)
    }

    /// `image`, a state of this world's settings, without the moving bodies `ids`: what they touched goes on without them. `None` if one that
    /// stays has a joint with one of them. It costs `image`.
    pub fn without(&self, image: &GroupedImage, ids: &[ObjectId]) -> Result<Option<GroupedImage>, PhysicsError> {
        self.without_these(image, ids, false)
    }

    /// The same without any bodies, fixed ones too, and whatever has a joint with them: the joint goes with them.
    pub fn without_joined(&self, image: &GroupedImage, ids: &[ObjectId]) -> Result<Option<GroupedImage>, PhysicsError> {
        self.without_these(image, ids, true)
    }

    /// Those of `ids` that move, and are just the same here and in `image`: where they are, how fast, and whether they sleep. What else they touch may differ. It costs `image`.
    pub fn alike_in(&self, image: &GroupedImage, ids: &[ObjectId]) -> Result<Vec<ObjectId>, PhysicsError> {
        let key = Keyframe::Grouped(image.clone());
        let w = PhysicsWorld::from_keyframe_with(*self.config(), &key, &self.registry_snapshot())?;
        let is = |w: &PhysicsWorld, x: ObjectId| Some((w.pose(x).ok()?, w.velocity(x).ok()?, w.is_awake(x).ok()?));
        let moves = |x: ObjectId| !self.is_static(x) && !w.is_static(x);
        let alike = |x: &ObjectId| moves(*x) && is(self, *x).is_some_and(|here| is(&w, *x) == Some(here));
        Ok(ids.iter().copied().filter(alike).collect())
    }

    fn without_these(
        &self,
        image: &GroupedImage,
        ids: &[ObjectId],
        joined: bool,
    ) -> Result<Option<GroupedImage>, PhysicsError> {
        let key = Keyframe::Grouped(image.clone());
        let mut w = PhysicsWorld::from_keyframe_with(*self.config(), &key, &self.registry_snapshot())?;
        for &x in ids {
            let body = *w.bodies.get(&x).ok_or(PhysicsError::NotBound(x))?;
            let stays = |o: Option<ObjectId>| o.is_some_and(|o| o != ANCHOR && !ids.contains(&o) && !w.is_static(o));
            let mut joints = w.joints_on(body.index1 - 1).into_iter();
            if !joined && joints.any(|j| w.joint_objects(j).is_some_and(|(a, b)| stays(a) || stays(b))) {
                return Ok(None);
            }
            w.remove_body(x)?;
        }
        Ok(match w.save_by_group(None)?.0 {
            Keyframe::Grouped(image) => Some(image),
            Keyframe::Whole { .. } => None,
        })
    }

    /// Puts `part`, a state of this frame, into the running world. Everything else stays untouched. A static body both have
    /// must be the same in both. Refused, with nothing changed, as [`GroupedImage::with`]. The newest kept state must get the
    /// same part, so that the next one shares it.
    pub fn put_in(&mut self, part: &GroupedImage) -> Result<PutIn, PhysicsError> {
        self.usable()?;
        self.not_parked()?;
        if part.step != self.world.step_index {
            return Err(PhysicsError::InvalidValue("a part of another frame"));
        }
        if part.world != self.world_part() {
            return Err(PhysicsError::InvalidValue("a part of a world of other settings"));
        }
        let mut fresh: Vec<ObjectId> = Vec::new();
        for (&name, s) in &part.statics {
            match self.static_body(name) {
                Some(_) if self.static_digest_now(name)? == s.digest(name) => {}
                None if !self.bodies.contains_key(&name) => fresh.push(name),
                _ => return Err(PhysicsError::AlreadyBound(name)),
            }
        }
        if let Some(&id) = part.groups.least.keys().find(|id| self.bodies.contains_key(id)) {
            return Err(PhysicsError::AlreadyBound(id));
        }
        for s in part.groups.values().flat_map(|g| &g.group.statics) {
            if self.static_body(*s).is_none() && !part.statics.contains_key(s) {
                return Err(PhysicsError::NotBound(*s));
            }
        }
        for name in &fresh {
            self.put_static(*name, &part.statics[name])?;
        }
        for g in part.groups.values() {
            self.insert_group(&g.group)?;
        }
        if !fresh.is_empty() {
            self.statics_gen = fresh_gen();
        }
        self.marks_with(part, &fresh);
        self.add_waits_of(part);
        self.restart_moves();
        let index = |id: &ObjectId| self.static_body(*id).unwrap_or_else(|| self.bodies[id].index1 - 1);
        let bodies: Vec<i32> = part.groups.least.keys().chain(&fresh).map(index).collect();
        let name = |b: i32| self.static_name(b).expect("every body has a name");
        let mut missed: Vec<_> =
            missed_pairs(&self.world, &bodies).into_iter().map(|(a, b)| (name(a), name(b))).collect();
        missed.sort_unstable();
        missed.dedup();
        let boxes = part.groups.least.keys().filter_map(|&id| Some((id, self.body_box(id)?))).collect();
        Ok(PutIn { boxes, missed })
    }

    /// Those of `ids` that move look for all they touch in the next step, awake: things put in beside something they lie in, which
    /// the next step wouldn't find by itself ([`PutIn::missed`]).
    pub fn look_anew(&mut self, ids: impl IntoIterator<Item = ObjectId>) -> Result<(), PhysicsError> {
        for id in ids {
            if self.is_static(id) {
                continue;
            }
            let body = self.body_id(id).ok_or(PhysicsError::NotBound(id))?;
            body_set_awake(&mut self.world, body, true);
            self.mark_moved(id, body);
        }
        Ok(())
    }

    /// The same, but nobody is woken by it: they get the contacts that they would have, had they lain beside each other all along, and what sleeps goes on sleeping until something really touches it. If
    /// both sleep, nothing looks at such a contact before one of them wakes, as in any world.
    pub fn look_beside(&mut self, ids: impl IntoIterator<Item = ObjectId>) -> Result<(), PhysicsError> {
        for id in ids {
            if !self.is_static(id) {
                let body = self.body_id(id).ok_or(PhysicsError::NotBound(id))?;
                self.mark_moved(id, body);
            }
        }
        Ok(())
    }

    /// The next step's pair update looks for what the shapes of `id` meet. That is part of its state until then, so the next kept one doesn't share what was there before.
    fn mark_moved(&mut self, id: ObjectId, body: box3d_rust::id::BodyId) {
        let mut s = self.world.bodies[(body.index1 - 1) as usize].head_shape_id;
        while s != NULL_INDEX {
            let shape = &self.world.shapes[s as usize];
            let (key, next) = (shape.proxy_key, shape.next_shape_id);
            if key != NULL_INDEX {
                self.world.broad_phase.mark_proxy_moved_serial(key);
            }
            s = next;
        }
        self.wrote(id);
    }

    /// Takes `ids`, moving and static, out of the running world as if they had never been in it, with their lists of whom
    /// they wait for ([`crate::Wait`]). Everything else stays
    /// untouched. Refused, with nothing changed, if one isn't here ([`PhysicsError::NotBound`]), or if one that isn't named
    /// has a contact or a joint with one that is ([`PhysicsError::ReachNotClosed`], naming it): a group goes whole.
    pub fn take_out(&mut self, ids: &[ObjectId]) -> Result<(), PhysicsError> {
        self.usable()?;
        self.not_parked()?;
        let all: BTreeSet<ObjectId> = ids.iter().copied().collect();
        if let Some(&id) = all.iter().find(|id| !self.bodies.contains_key(id)) {
            return Err(PhysicsError::NotBound(id));
        }
        let (statics, moving): (Vec<_>, Vec<_>) = all.iter().copied().partition(|&id| self.static_body(id).is_some());
        let mut near: Vec<ObjectId> = if moving.is_empty() { Vec::new() } else { self.group_of(&moving, false)?.0 };
        near.extend(statics.iter().flat_map(|s| self.touching(self.bodies[s].index1 - 1)));
        if let Some(&id) = near.iter().find(|id| !all.contains(id)) {
            return Err(PhysicsError::ReachNotClosed(id));
        }
        self.remove_group(&moving)?;
        self.remove_group(&statics)
    }

    /// Whether `id` is a static body here and in `part`, and the same one. The rows can say the same of two that aren't: where some of its parts are missing, a change to it can't be made to the body
    /// ([`Self::put_in`] refuses one that is another).
    pub fn has_static_of(&self, part: &GroupedImage, id: ObjectId) -> bool {
        let there = part.statics.get(&id).filter(|_| self.static_body(id).is_some());
        there.is_some_and(|s| self.static_digest_now(id).is_ok_and(|now| now == s.digest(id)))
    }

    /// The digest of the static body `name` as it is now: the kept one where nothing wrote it since.
    fn static_digest_now(&self, name: ObjectId) -> Result<pe_core::Hash, PhysicsError> {
        if !self.written.has(name)
            && let Some(was) = self.marks_ref.statics.as_ref().and_then(|s| s.get(&name)).filter(|s| !s.marked)
        {
            return Ok(was.digest(name));
        }
        let b = self.static_body(name).ok_or(PhysicsError::NotBound(name))?;
        let body = box3d_rust::group::save_static(&self.world, b)
            .map_err(|_| PhysicsError::InvalidValue("a static can't be saved"))?;
        Ok(static_digest(&box3d_rust::id_free::encode_static(&body, name.to_u128())))
    }

    /// The marks' bookkeeping once `part` was put in, `statics` of it new: nothing is written relative to it, so its images
    /// are the reference of what came ([`super::MarksRef`]), and the next save shares what stays asleep.
    fn marks_with(&mut self, part: &GroupedImage, statics: &[ObjectId]) {
        // What comes in asleep has slept before: else it would count as come to rest just now ([`Self::came_to_rest`]), where nothing else is too.
        let before = part.step.saturating_sub(1);
        for m in part.groups.values().filter(|g| g.asleep).flat_map(|g| &g.members) {
            let set = self.world.bodies[(self.bodies[m].index1 - 1) as usize].set_index;
            if set >= FIRST_SLEEPING_SET && self.world.solver_sets[set as usize].slept_at > before {
                set_slept_at(&mut self.world, set, before);
            }
        }
        if self.written.all || self.marks_ref.is_empty() {
            // Nothing to be relative to: every group is saved afresh, and the statics are known only by what was written.
            statics.iter().for_each(|&s| self.wrote(s));
            return;
        }
        for m in part.groups.least.keys().chain(statics) {
            self.written.ids.remove(m);
        }
        let refs = &mut self.marks_ref;
        let gone: BTreeSet<ObjectId> = part.groups.least.keys().filter_map(|&m| refs.groups.least_of(m)).collect();
        for l in &gone {
            refs.steps.remove(l);
            refs.moved.remove(l);
        }
        refs.steps.extend(part.groups.keys().map(|&l| (l, part.step)));
        if cfg!(debug_assertions) {
            refs.moved.extend(part.groups.keys().copied());
        }
        refs.groups.replace(&gone, part.groups.values().cloned().collect());
        if let Some(known) = &mut refs.statics {
            for name in statics {
                known.insert(*name, Arc::clone(&part.statics[name]));
            }
            for m in part.groups.least.keys() {
                known.remove(m);
            }
        }
    }
}
