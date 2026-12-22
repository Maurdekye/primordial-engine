//! The step mask (re-solve step 4, L4's form (ii)): replay a reach in place.
//!
//! A rollback restores the whole world at keyframe K and re-steps every body to p. In place, the live world stays at
//! p: [`PhysicsWorld::restore_in_place`] moves only the reach back to K, from a grouped keyframe (E10), and parks every
//! other non-static body ([`box3d_rust::park`]), so the re-step K..p moves only the reach; then
//! [`PhysicsWorld::unpark`] puts the rest back as it was at p. With a reach closed over both histories' couplings
//! across [K, p], under the canonical rules, the world at p equals the whole replay's by
//! [`PhysicsWorld::physics_hash`] (L1). G4 measured it correct on every replay (re-solve step 4's G4 report).
//!
//! While bodies are parked the world can't be hashed, saved or restored (its parked bodies are out of their places),
//! and a parked body can't be written: those calls are refused until it is unparked.
//!
//! **The would-link contract** (box3d-fork park.rs). A parked shape is hidden, so the masked world never pairs a kept
//! body with a parked one, where the whole replay might. Instead the mask reports each link the unmasked world would
//! make, by [`PhysicsWorld::take_would_links`]: a broad-phase pair either way (a kept proxy that moved meets a parked
//! shape's ghost box, or a ghost moved by [`PhysicsWorld::set_parked_shape_bounds`] meets a kept proxy, and the pair
//! passes the gauntlet's every other check), a swept candidate, or a player move's reads. L4 reads them after each
//! masked step. Each parked body named is a joiner at that step: L4 puts back its whole group with
//! [`PhysicsWorld::unpark_bodies`] (which refuses a set a contact or joint joins to what stays parked) and only then
//! restores the grown reach at a common step g ([`PhysicsWorld::restore_reach`] refuses to replace a parked body).
//! - A ghost box is the parked shape's fat box at park time unless L4 sets it: exact for a body that rested over the
//!   window. L4 sets the replaced history's box at each step for the others (its fat box at K, then each logged
//!   enlargement), since an unreached body's trajectory is the replaced history's.
//! - With those boxes a would-link is found at the same pair update as the unmasked pair: never later. With a looser
//!   box (a union over the window) it may come earlier or name a body the replay never meets; a join is conservative,
//!   so that only grows the reach.
//! - **A resting group is parked where it lies** ([`PhysicsWorld::restore_in_place`]): asleep, unwritten and unmarked from
//!   K to now ([`PhysicsWorld::changed_since`]'s test), its shapes are at the replaced history's boxes in every frame of
//!   the span. They need no ghost: the same checks find them in the broad-phase trees, and report the same links. Every
//!   other parked body is hidden ([`PhysicsWorld::hidden_bodies`]) and has ghosts to feed.
//! - The ghosts stay valid only while nothing moves the parked bodies, which the write guards ensure.
//! - A keep set must be closed: no contact (touching or not), joint, island or sleeping set crosses it, or the park is
//!   refused. Then a kept body and a parked one share no pair at park time, and the hidden shapes make sure none
//!   begins, so the masked world never steps one into the other.

use box3d_rust::solver_set::FIRST_SLEEPING_SET;
use pe_core::ids::ObjectId;

use crate::error::PhysicsError;
use crate::grouped::{GroupedImage, Keyframe, ReachRestore};
use crate::world::PhysicsWorld;
pub use box3d_rust::park::WouldKind;

/// A link the unmasked world would have made between kept body `kept` and parked body `parked`, found at the world's
/// step `step` ([`PhysicsWorld::take_would_links`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WouldLink {
    pub step: u64,
    pub kept: ObjectId,
    pub parked: ObjectId,
    pub kind: WouldKind,
}

/// What [`PhysicsWorld::restore_in_place`] did. `awake` is K's awake bodies and `awake_reached` those of the closed
/// reach, for L4's log of the awake share at K on every replay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InPlace {
    /// The keyframe at K is whole: nothing changed (the replay takes the whole form).
    Whole,
    /// The closed reach's awake members at K are more than the allowed share of K's: nothing changed (the replay
    /// takes the whole form). `reach` is the closed reach's size.
    TooLarge { awake: usize, awake_reached: usize, reach: usize },
    /// The reach (its bodies bound now, in id order) is back at K, `gone` (bodies of the reach K didn't have) removed,
    /// and every other non-static body parked (`parked` of them, `resting` of those where they lie; the module doc).
    Restored {
        reach: Vec<ObjectId>,
        gone: Vec<ObjectId>,
        parked: usize,
        resting: usize,
        awake: usize,
        awake_reached: usize,
    },
}

impl PhysicsWorld {
    /// A body was added: counted while bodies are parked ([`Self::added_while_parked`]).
    pub(crate) fn parked_add(&mut self) {
        if self.world.park.is_some() {
            self.parked_adds += 1;
        }
    }

    /// How many bodies were added (players included) while bodies were parked, since the last
    /// [`Self::park_except`]. A masked chase can't keep or rewind a body it created (L4), so its caller counts each
    /// as a violation.
    pub fn added_while_parked(&self) -> u64 {
        self.parked_adds
    }

    /// Refused while bodies are parked.
    pub(crate) fn not_parked(&self) -> Result<(), PhysicsError> {
        if self.world.park.is_some() {
            return Err(PhysicsError::InvalidValue("bodies are parked (step mask): unpark first"));
        }
        Ok(())
    }

    /// Refused if `id`'s body is parked: a write to it would wake its set or move it out of its place, and unpark
    /// would then put back a world that differs from the one it parked. So a caller's effect on a body outside the
    /// reach shows as an error, never as a silent difference.
    pub(crate) fn writable(&self, id: ObjectId) -> Result<(), PhysicsError> {
        if self.world.park.is_some()
            && let Some(b) = self.bodies.get(&id)
            && box3d_rust::park::is_parked(&self.world, b.index1 - 1)
        {
            return Err(PhysicsError::InvalidValue("a parked body (step mask) cannot be written"));
        }
        Ok(())
    }

    /// Refused if any of `ids` is a parked body: a save, removal or restore of it would read or replace a body out of
    /// its place. Unbound ids are skipped.
    pub(crate) fn none_parked(&self, ids: &[ObjectId]) -> Result<(), PhysicsError> {
        if ids.iter().any(|&id| self.is_parked(id)) {
            return Err(PhysicsError::InvalidValue(
                "a parked body (step mask) can't be saved or replaced: unpark it first",
            ));
        }
        Ok(())
    }

    /// Whether `id`'s body is parked (the step mask).
    pub fn is_parked(&self, id: ObjectId) -> bool {
        self.writable(id).is_err()
    }

    /// How many bodies are parked, if any are.
    pub fn parked(&self) -> Option<usize> {
        self.world.park.as_ref().map(|p| p.count())
    }

    /// The parked bodies taken out of the step's sight, in id order: each has ghosts, which a caller replaying a span moves
    /// with the replaced history ([`Self::set_parked_shape_bounds`]). The others rest where they lie (the module doc).
    pub fn hidden_bodies(&self) -> Vec<ObjectId> {
        let Some(park) = self.world.park.as_deref() else { return Vec::new() };
        let mut out: Vec<ObjectId> = park.hidden().iter().filter_map(|&b| self.object_of(b)).collect();
        out.sort_unstable();
        out
    }

    /// How many parked bodies rest where they lie, if any are parked.
    pub fn resting_parked(&self) -> Option<usize> {
        self.world.park.as_ref().map(|p| p.resting())
    }

    /// Park every non-static body but `keep`'s, so that steps move only `keep` (see the module doc). `keep` must be
    /// closed (no island, sleeping set, contact or joint crosses it) and the world must run under the canonical rules.
    /// Returns how many bodies were parked. Refused, with nothing changed, otherwise, and while stepping, poisoned or
    /// already parked.
    pub fn park_except(&mut self, keep: &[ObjectId]) -> Result<usize, PhysicsError> {
        self.park_except_resting(keep, &[])
    }

    /// [`Self::park_except`], with the sleeping sets `rest` names (by Box3D set index) parked where they lie.
    fn park_except_resting(&mut self, keep: &[ObjectId], rest: &[bool]) -> Result<usize, PhysicsError> {
        self.usable()?;
        self.not_parked()?;
        let mut kept = vec![false; self.world.bodies.len()];
        for id in keep {
            if let Some(b) = self.bodies.get(id) {
                kept[(b.index1 - 1) as usize] = true;
            }
        }
        let parked = box3d_rust::park::park_except(&mut self.world, &kept, rest).ok_or(PhysicsError::InvalidValue(
            "park refused: the canonical rules are off, or the keep set isn't closed (an island, sleeping set, contact or joint crosses it)",
        ))?;
        self.parked_adds = 0;
        Ok(parked)
    }

    /// Put the parked bodies back as they were. False if none were parked.
    pub fn unpark(&mut self) -> Result<bool, PhysicsError> {
        if self.world.locked {
            return Err(PhysicsError::Locked);
        }
        Ok(box3d_rust::park::unpark(&mut self.world))
    }

    /// Put back only the parked bodies of `ids` (by object id; an unbound or unparked one is skipped), leaving the rest
    /// parked: L4's joiner, whose live bodies must be unparked before the grown reach is restored at a common step g
    /// ([`Self::restore_reach`], which refuses to replace a parked body). Each parked island or sleeping set holding
    /// one of `ids` must be held whole by `ids`, or nothing changes and the call is refused. Returns how many bodies
    /// were put back (0 if none were parked).
    pub fn unpark_bodies(&mut self, ids: &[ObjectId]) -> Result<usize, PhysicsError> {
        if self.world.locked {
            return Err(PhysicsError::Locked);
        }
        if self.world.park.is_none() {
            return Ok(0);
        }
        let indices: Vec<i32> = ids.iter().filter_map(|id| self.bodies.get(id)).map(|b| b.index1 - 1).collect();
        box3d_rust::park::unpark_bodies(&mut self.world, &indices)
            .ok_or(PhysicsError::InvalidValue("unpark_bodies: a parked island or set isn't held whole"))
    }

    /// The would-links since the last call (box3d-fork park.rs's report): each link the unmasked world would have made
    /// between a kept body and a parked one, at the step it was found, by object id, sorted and without repeats. L4
    /// reads them after each masked step and treats each parked body as a joiner there (unpark its group with
    /// [`Self::unpark_bodies`], rewind the grown reach to a common step). A link is never early in a way that matters:
    /// it is found no later than the unmasked pair would have begun, and a join is conservative. Empty when nothing is
    /// parked.
    pub fn take_would_links(&mut self) -> Vec<WouldLink> {
        let links = box3d_rust::park::take_would_links(&mut self.world);
        let mut out: Vec<WouldLink> = links
            .into_iter()
            .filter_map(|l| {
                let (kept, parked) = (self.object_of(l.kept), self.object_of(l.parked));
                // A bound non-static body always has an object id; a dropped link would hide a missed join.
                debug_assert!(kept.is_some() && parked.is_some(), "a would-link names an unbound body: {l:?}");
                Some(WouldLink { step: l.step, kept: kept?, parked: parked?, kind: l.kind })
            })
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Moves the ghost of parked body `id`'s shape at `place` (its place on the body, from 1, as in its canonical key)
    /// to the box `lower`..`upper`: its fat box in the replaced history at this step. The ghost check tests it against
    /// the kept bodies' boxes at the next step. Refused if the body isn't parked or has no shape at that place. A resting
    /// body (the module doc) has no ghost and is where that history has it: nothing changes.
    pub fn set_parked_shape_bounds(
        &mut self,
        id: ObjectId,
        place: u32,
        lower: [f32; 3],
        upper: [f32; 3],
    ) -> Result<(), PhysicsError> {
        if !self.is_parked(id) {
            return Err(PhysicsError::InvalidValue("set_parked_shape_bounds: the body isn't parked"));
        }
        let b = self.bodies.get(&id).ok_or(PhysicsError::NotBound(id))?.index1 - 1;
        let mut s = self.world.bodies[b as usize].head_shape_id;
        while s >= 0 {
            if self.world.shapes[s as usize].canonical_key.1 == place {
                let v = |a: [f32; 3]| box3d_rust::math_functions::Vec3 { x: a[0], y: a[1], z: a[2] };
                let aabb = box3d_rust::math_functions::Aabb { lower_bound: v(lower), upper_bound: v(upper) };
                box3d_rust::park::set_parked_bounds(&mut self.world, s, aabb);
                return Ok(());
            }
            s = self.world.shapes[s as usize].next_shape_id;
        }
        Err(PhysicsError::InvalidValue("set_parked_shape_bounds: no shape at that place"))
    }

    /// By Box3D set index, the sleeping sets that rested untouched since `image` was saved: those holding none of the
    /// bodies that may have changed ([`Self::changed_since`]).
    fn resting_sets(&self, image: &GroupedImage) -> Vec<bool> {
        let Some(changed) = self.changed_since(image) else { return Vec::new() };
        let sets = &self.world.solver_sets;
        let mut rest: Vec<bool> =
            (0..sets.len()).map(|s| s >= FIRST_SLEEPING_SET as usize && !sets[s].body_sims.is_empty()).collect();
        for b in changed.iter().filter_map(|id| self.bodies.get(id)) {
            rest[self.world.bodies[(b.index1 - 1) as usize].set_index as usize] = false;
        }
        rest
    }

    fn object_of(&self, body: i32) -> Option<ObjectId> {
        self.objects.get(&(body + 1)).copied()
    }

    /// Restores in place the reach of `seeds` as it was at `keyframe` (K) and parks every other body: the start of
    /// L4's in-place replay from K, decided before anything changes. [`Self::restore_reach`] closes the reach over K's
    /// groups and this world's couplings, applies the fallback at `whole_above` (the measured break-even) and puts the
    /// reach's groups back at K, with the world's step counter, end-event index and event lists; then every other
    /// non-static body is parked ([`box3d_rust::park`]), so a re-step of as many frames as K..p moves only the reach and
    /// ends, after [`Self::unpark`], where the whole replay does (by [`PhysicsWorld::physics_hash`]).
    ///
    /// A whole keyframe gives [`InPlace::Whole`] and a reach past the share [`InPlace::TooLarge`], both with nothing
    /// changed (the replay takes the whole form). Refused while parked. A park refused after the restore (it can't
    /// happen for a closed reach) poisons the world, as any restore failing after it started writing does.
    pub fn restore_in_place(
        &mut self,
        keyframe: &Keyframe,
        seeds: &[ObjectId],
        whole_above: f64,
    ) -> Result<InPlace, PhysicsError> {
        self.usable()?;
        self.not_parked()?;
        match self.restore_reach_to_park(keyframe, seeds, whole_above)? {
            ReachRestore::WholeKeyframe => Ok(InPlace::Whole),
            ReachRestore::TooLarge { awake, awake_reached, reach } => {
                Ok(InPlace::TooLarge { awake, awake_reached, reach })
            }
            ReachRestore::Restored { members, gone, awake, awake_reached } => {
                // After the restore: the sets have their indices now, and the reach's own are kept in any case.
                let Keyframe::Grouped(image) = keyframe else { unreachable!("a reach is restored from a grouped key") };
                let rest = self.resting_sets(image);
                match self.park_except_resting(&members, &rest) {
                    Ok(parked) => {
                        let resting = self.resting_parked().unwrap_or(0);
                        Ok(InPlace::Restored { reach: members, gone, parked, resting, awake, awake_reached })
                    }
                    Err(e) => {
                        self.poisoned = true;
                        Err(e)
                    }
                }
            }
        }
    }
}
