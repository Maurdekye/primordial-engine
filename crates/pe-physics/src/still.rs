//! Time stands still where nobody is (regions, step 4): moving groups that a step leaves as they are, in mid-air too, until time
//! runs for them again. The caller says for whom it runs, at the start of each step ([`PhysicsWorld::stand_where`]).
//!
//! **What is decided on together** is an island: what touches or is joined, and what did until Box3D split it. What only comes
//! near it isn't part of it.
//!
//! **It is asleep with its speeds** (`box3d_rust::solver_set::stand_still`): no step costs anything for it, everything meets it,
//! and as soon as something that moves touches it, or is joined to it, it goes on from where it was, in that very step. So does
//! what a call writes to. Whoever goes on is told ([`PhysicsWorld::went_on`]).
//!
//! **In a state** it is as it was when it stopped, awake and with its speeds, and so it is in the hash. That it stands is
//! kept beside, for this machine alone: a state from elsewhere stands again as soon as it is asked for whom time runs. A state
//! saved whole can't hold one ([`PhysicsWorld::save_by_group`] does).
//!
//! Islands are given by their members in id order, and in the order of the least of them.

use box3d_rust::core::NULL_INDEX;
use box3d_rust::solver_set::{
    AWAKE_SET, sets_slept_since, stand_still, standing_sets, stands, take_went_on, wake_solver_set,
};
use pe_core::ids::ObjectId;

use crate::error::PhysicsError;
use crate::grouped::{GroupedImage, Keyframe};
use crate::image::WorldImage;
use crate::world::PhysicsWorld;

/// A state set aside ([`PhysicsWorld::set_aside`]).
pub struct SetAside(Kept);

enum Kept {
    Whole(Box<WorldImage>),
    Groups(Box<Keyframe>),
}

impl PhysicsWorld {
    /// This state, for a look at another one in this very world: [`Self::put_back`] makes it this one again. Whole, as
    /// [`Self::save_image`], unless something stands still, which only a state by group holds. Suspend the coupling log in
    /// between ([`Self::suspend_couplings`]).
    pub fn set_aside(&mut self) -> Result<SetAside, PhysicsError> {
        Ok(SetAside(match self.none_stands() {
            Ok(()) => Kept::Whole(Box::new(self.save_image()?)),
            Err(_) => Kept::Groups(Box::new(self.save_by_group(None)?.0)),
        }))
    }

    /// The state that was set aside is this world's again, with what stood still in it.
    pub fn put_back(&mut self, aside: &SetAside) -> Result<(), PhysicsError> {
        match &aside.0 {
            Kept::Whole(image) => self.restore_image(image),
            Kept::Groups(key) => self.restore_keyframe(key),
        }
    }

    /// Every moving island of which `runs` holds for no member stands still from the next step on. Asked for each until the
    /// first that runs. Gives those that now stand. Costs what is awake.
    pub fn stand_where(&mut self, mut runs: impl FnMut(ObjectId) -> bool) -> Result<Vec<Vec<ObjectId>>, PhysicsError> {
        self.between_steps()?;
        let still = self.awake_islands_where(&mut runs);
        let mut out = Vec::with_capacity(still.len());
        for i in still {
            out.push(self.named(self.world.islands[i as usize].bodies.iter().copied()));
            stand_still(&mut self.world, i).ok_or(PhysicsError::InvalidValue("the canonical rules are off"))?;
        }
        out.sort_unstable();
        Ok(out)
    }

    /// The moving islands that [`Self::stand_where`] would let stand still: they move on.
    pub fn awake_where(&self, mut runs: impl FnMut(ObjectId) -> bool) -> Vec<Vec<ObjectId>> {
        let of = |i: i32| self.named(self.world.islands[i as usize].bodies.iter().copied());
        let mut out: Vec<_> = self.awake_islands_where(&mut runs).into_iter().map(of).collect();
        out.sort_unstable();
        out
    }

    /// The awake islands of which `runs` holds for no member.
    fn awake_islands_where(&self, runs: &mut impl FnMut(ObjectId) -> bool) -> Vec<i32> {
        let mut out: Vec<i32> = Vec::new();
        for i in &self.world.solver_sets[AWAKE_SET as usize].island_sims {
            let bodies = &self.world.islands[i.island_id as usize].bodies;
            // One with no object would be nobody's to ask.
            if !bodies.iter().any(|b| self.objects.get(&(b + 1)).is_none_or(|&o| runs(o))) {
                out.push(i.island_id);
            }
        }
        out
    }

    /// `ids` go on, each with its island, as they were. Gives those. What doesn't stand is passed over.
    pub fn go_on(&mut self, ids: &[ObjectId]) -> Result<Vec<Vec<ObjectId>>, PhysicsError> {
        self.between_steps()?;
        self.drain_went_on();
        let before = std::mem::take(&mut self.went_on);
        for &id in ids {
            if self.stands(id) {
                let body = (self.bodies[&id].index1 - 1) as usize;
                let set = self.world.bodies[body].set_index;
                wake_solver_set(&mut self.world, set);
            }
        }
        self.drain_went_on();
        let mut went = std::mem::replace(&mut self.went_on, before);
        went.sort_unstable();
        Ok(went)
    }

    fn between_steps(&self) -> Result<(), PhysicsError> {
        self.usable()?;
        self.not_parked()?;
        if self.world.locked { Err(PhysicsError::Locked) } else { Ok(()) }
    }

    /// Whether `id` stands still: it moved when it stopped. One at rest doesn't, wherever it is.
    pub fn stands(&self, id: ObjectId) -> bool {
        self.bodies.get(&id).is_some_and(|b| stands(&self.world, b.index1 - 1))
    }

    /// Each island that stands still. Costs what stands.
    pub fn standing(&self) -> Vec<Vec<ObjectId>> {
        let mut out: Vec<_> = standing_sets(&self.world).map(|set| self.in_set(set)).collect();
        out.sort_unstable();
        out
    }

    /// Has [`Self::went_on`] name what rested too, once it is awake: so whoever reckons since when something has done nothing
    /// hears of both.
    pub fn set_notes_wakes(&mut self, on: bool) {
        self.world.notes_wakes = on;
        self.forget_went_on();
    }

    /// Whether [`Self::set_notes_wakes`] is on.
    pub fn notes_wakes(&self) -> bool {
        self.world.notes_wakes
    }

    /// Each island that stood still and went on since the last call, because something touched it or a call wrote to it; and with
    /// [`Self::set_notes_wakes`], each that rested and woke.
    pub fn went_on(&mut self) -> Vec<Vec<ObjectId>> {
        self.drain_went_on();
        let mut out = std::mem::take(&mut self.went_on);
        out.sort_unstable();
        out
    }

    /// Each island that came to rest in the last step. Costs what it gives.
    pub fn came_to_rest(&self) -> Vec<Vec<ObjectId>> {
        let last = self.world.step_index.saturating_sub(1);
        let sets = sets_slept_since(&self.world, last).filter(|set| !self.world.stood.contains_key(set));
        let mut out: Vec<_> = sets.map(|set| self.in_set(set)).filter(|g| !g.is_empty()).collect();
        out.sort_unstable();
        out
    }

    /// What `id` is in one island with, itself included, awake, at rest or standing: what time runs for as one.
    pub fn island_of(&self, id: ObjectId) -> Vec<ObjectId> {
        let island = self.bodies.get(&id).map(|b| self.world.bodies[(b.index1 - 1) as usize].island_id);
        match island.filter(|&i| i != NULL_INDEX) {
            Some(i) => self.named(self.world.islands[i as usize].bodies.iter().copied()),
            None => vec![id],
        }
    }

    fn in_set(&self, set: i32) -> Vec<ObjectId> {
        self.named(self.world.solver_sets[set as usize].body_sims.iter().map(|s| s.body_id))
    }

    /// The objects of `bodies`, in id order.
    fn named(&self, bodies: impl Iterator<Item = i32>) -> Vec<ObjectId> {
        let mut out: Vec<ObjectId> = bodies.filter_map(|b| self.objects.get(&(b + 1)).copied()).collect();
        out.sort_unstable();
        out
    }

    /// Names what Box3D woke of it, while the bodies still have their objects.
    pub(crate) fn drain_went_on(&mut self) {
        for went in take_went_on(&mut self.world) {
            let went = self.named(went.into_iter());
            if !went.is_empty() {
                self.went_on.push(went);
            }
        }
    }

    /// After a restore: what went on did so in another history.
    pub(crate) fn forget_went_on(&mut self) {
        self.world.went_on.clear();
        self.went_on.clear();
    }

    /// Refused while something stands still: no whole image holds it.
    pub(crate) fn none_stands(&self) -> Result<(), PhysicsError> {
        if self.world.stood.is_empty() {
            return Ok(());
        }
        Err(PhysicsError::InvalidValue("something stands still: only a state by group holds it"))
    }
}

impl GroupedImage {
    /// The islands of this state ([`PhysicsWorld::island_of`]): the groups that stop and go on together. Costs what it holds.
    pub fn islands(&self) -> Vec<Vec<ObjectId>> {
        let of = |g: &crate::group::BodyGroup| -> Vec<Vec<ObjectId>> {
            let named = |i: &box3d_rust::group::GroupIsland| {
                let mut out: Vec<ObjectId> = i.bodies.iter().map(|&b| g.objects[b]).collect();
                out.sort_unstable();
                out
            };
            g.image.islands.iter().map(named).collect()
        };
        let mut out: Vec<_> = self.groups.values().flat_map(|g| of(g.group())).collect();
        out.sort_unstable();
        out
    }
}
