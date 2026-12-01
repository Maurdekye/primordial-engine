//! Re-solve step 4, E10: keyframe images by group, copy-on-write (@engine-architect's rulings on track P step 3).
//!
//! A grouped image holds each group's image once and shares a group's image with the previous keyframe's when the
//! group can't have changed. Whether it changed hangs on two marks, never on a list of causes:
//! - **written:** every write to a body at this crate's API marks the body ([`Written`]): poses, velocities, targets,
//!   pushes, player moves, adds and removes, joints added, removed or moved (both ends), group inserts. A write that
//!   reaches the whole world (a restore, raw access) marks everything;
//! - **slept through:** Box3D steps no sleeping body, and a woken island that falls asleep again goes to a new
//!   sleeping set, so a group whose bodies all sat in sleeping sets made before the previous keyframe was not touched
//!   by the physics since (waking counts as a change).
//!
//! Local: nothing here is in an image or a hash, and it changes no result.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use box3d_rust::solver_set::{FIRST_SLEEPING_SET, STATIC_SET};

use pe_core::ids::ObjectId;

use crate::error::PhysicsError;
use crate::group::BodyGroup;
use crate::world::PhysicsWorld;

/// The bodies written at the API since the marks were last taken ([`crate::PhysicsWorld::take_written`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Written {
    /// Every body written, by object id.
    pub ids: BTreeSet<ObjectId>,
    /// A write reached the whole world: every group counts as written.
    pub all: bool,
}

impl Written {
    /// Whether `id` was written.
    pub fn has(&self, id: ObjectId) -> bool {
        self.all || self.ids.contains(&id)
    }
}

/// One group as a grouped image holds it.
#[derive(Debug)]
pub struct SavedGroup {
    /// The members, in id order (the first is the group's key in [`GroupedImage::groups`]).
    pub members: Vec<ObjectId>,
    /// Whether every member was asleep when it was saved.
    pub asleep: bool,
    group: BodyGroup,
}

impl SavedGroup {
    /// The group's image.
    pub fn group(&self) -> &BodyGroup {
        &self.group
    }
}

/// A keyframe's moving bodies by group (E10), each group's image shared with the previous keyframe's where the group
/// can't have changed since ([module docs](self)). Static bodies are not in it.
#[derive(Clone, Debug, Default)]
pub struct GroupedImage {
    /// The world's `step_index` when it was saved.
    pub step: u64,
    /// The world's static bodies' generation then ([`PhysicsWorld::reassemble`] needs the same).
    pub statics_gen: u64,
    /// Each group by its least member.
    pub groups: BTreeMap<ObjectId, Arc<SavedGroup>>,
}

/// What a save shared and what it copied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GroupedCounts {
    /// Groups saved, and how many of them were shared with the previous image.
    pub groups: usize,
    pub shared: usize,
    /// Their bodies, and how many were in shared groups.
    pub bodies: usize,
    pub shared_bodies: usize,
}

impl GroupedImage {
    /// The group holding `id`, if any.
    pub fn group_of(&self, id: ObjectId) -> Option<&Arc<SavedGroup>> {
        self.groups.range(..=id).rev().map(|(_, g)| g).find(|g| g.members.binary_search(&id).is_ok())
    }
}

impl PhysicsWorld {
    /// Whether every one of `members` sits in a sleeping set made before step `before` ([`SolverSet::slept_at`]).
    ///
    /// [`SolverSet::slept_at`]: box3d_rust::solver_set::SolverSet::slept_at
    fn slept_since(&self, members: &[ObjectId], before: Option<u64>) -> bool {
        members.iter().all(|m| {
            let Some(b) = self.bodies.get(m) else { return false };
            let set = self.world.bodies[(b.index1 - 1) as usize].set_index;
            set >= FIRST_SLEEPING_SET && before.is_none_or(|k| self.world.solver_sets[set as usize].slept_at < k)
        })
    }

    /// Saves every moving body by group (E10), sharing `prev`'s image of a group whose member set is the same, none of
    /// whose members was written since ([`Self::take_written`], which this takes), and whose members all slept
    /// through, unstepped, since `prev` was saved (and were asleep then). Every other group is saved afresh.
    pub fn save_grouped(&mut self, prev: Option<&GroupedImage>) -> Result<(GroupedImage, GroupedCounts), PhysicsError> {
        self.usable()?;
        let written = self.take_written();
        let mut moving: Vec<ObjectId> = self
            .bodies
            .iter()
            .filter(|(_, b)| self.world.bodies[(b.index1 - 1) as usize].set_index != STATIC_SET)
            .map(|(&id, _)| id)
            .collect();
        moving.sort();
        let mut placed: BTreeSet<ObjectId> = BTreeSet::new();
        let mut image =
            GroupedImage { step: self.world.step_index, statics_gen: self.statics_gen, groups: BTreeMap::new() };
        let mut counts = GroupedCounts::default();
        for &seed in &moving {
            if placed.contains(&seed) {
                continue;
            }
            let (members, _) = self.group_of(&[seed], false)?;
            placed.extend(members.iter().copied());
            let least = members[0];
            let old = prev.and_then(|p| p.groups.get(&least).filter(|g| g.members == members && g.asleep));
            let unwritten = !members.iter().any(|&m| written.has(m));
            let shared = old.filter(|_| unwritten && self.slept_since(&members, prev.map(|p| p.step)));
            counts.groups += 1;
            counts.bodies += members.len();
            let saved = match shared {
                Some(g) => {
                    counts.shared += 1;
                    counts.shared_bodies += members.len();
                    // A wrongly shared image is a silent wrong restore: debug builds and tests check every shared
                    // group against a fresh save of it (@engine-architect).
                    #[cfg(debug_assertions)]
                    {
                        let fresh = self.save_group(&members)?;
                        let (now, then) = (fresh.content(), g.group.content());
                        if now != then {
                            let at = now.bytes().zip(then.bytes()).take_while(|(x, y)| x == y).count();
                            let window = |t: &str| t[at.saturating_sub(120)..(at + 120).min(t.len())].to_string();
                            panic!(
                                "a shared group differs from a fresh save of it:
now  {}
then {}",
                                window(&now),
                                window(&then)
                            );
                        }
                    }
                    Arc::clone(g)
                }
                None => {
                    let asleep = self.slept_since(&members, None);
                    let group = self.save_group(&members)?;
                    Arc::new(SavedGroup { members, asleep, group })
                }
            };
            image.groups.insert(least, saved);
        }
        Ok((image, counts))
    }

    /// Restores the groups of `image` keyed by `leasts` in place (E10, the restore L4 needs under either form): their
    /// members bound now are removed, and the groups as `image` holds them are inserted, in key order. The bodies
    /// coupled now to any member must all be members of these groups, or nothing changes and the call is refused. The
    /// world's `step_index` becomes the image's, so stepping on from here re-steps from the keyframe's step.
    pub fn restore_groups(&mut self, image: &GroupedImage, leasts: &[ObjectId]) -> Result<(), PhysicsError> {
        self.usable()?;
        let groups: Vec<&BodyGroup> = leasts
            .iter()
            .map(|l| {
                image.groups.get(l).map(|g| &g.group).ok_or(PhysicsError::InvalidValue("no such group in the image"))
            })
            .collect::<Result<_, _>>()?;
        self.put_groups_back(&groups, &[], image.step)
    }

    /// Replaces the bodies of `groups` bound now with the groups (in their order), removes `gone` (bodies bound now
    /// that the keyframe didn't have), and sets `step_index` to `step`: refused, with nothing changed, if a body
    /// coupled now to any of them is in neither.
    fn put_groups_back(&mut self, groups: &[&BodyGroup], gone: &[ObjectId], step: u64) -> Result<(), PhysicsError> {
        let mut all: BTreeSet<ObjectId> = groups.iter().flat_map(|g| g.objects.iter().copied()).collect();
        all.extend(gone.iter().copied());
        let live: Vec<ObjectId> = all.iter().copied().filter(|m| self.bodies.contains_key(m)).collect();
        if !live.is_empty() {
            let (closure, _) = self.group_of(&live, false)?;
            if closure.iter().any(|m| !all.contains(m)) {
                return Err(PhysicsError::InvalidValue("a body coupled to the groups now is in none of them"));
            }
        }
        self.remove_group(&live)?;
        for g in groups {
            self.insert_group(g)?;
        }
        self.step_back_to(step);
        Ok(())
    }

    /// Sets the world's step counter to `step`, and Box3D's end-event buffer index with it: Box3D flips the index
    /// once a step and the id-free hash holds it, so over an odd span it must flip back too (found by @physics-2).
    fn step_back_to(&mut self, step: u64) {
        if self.world.step_index.wrapping_sub(step) & 1 == 1 {
            self.world.end_event_array_index = 1 - self.world.end_event_array_index;
        }
        self.world.step_index = step;
    }

    /// The whole world at `image`'s keyframe again, from its groups (E10's deep rollback outside any reach): every
    /// moving body bound now is removed, bodies added since included, and every group of `image` is inserted, in key
    /// order, onto the statics, which must be those it was saved with (or nothing changes and the call is refused).
    /// The world's `step_index` becomes the image's. Its slots differ from a whole restore's, so it equals one only up
    /// to ids: by the id-free hash ([`PhysicsWorld::physics_hash`]).
    pub fn reassemble(&mut self, image: &GroupedImage) -> Result<(), PhysicsError> {
        self.usable()?;
        if image.statics_gen != self.statics_gen {
            return Err(PhysicsError::InvalidValue("the static bodies changed since the grouped image"));
        }
        let moving: Vec<ObjectId> = self
            .bodies
            .iter()
            .filter(|(_, b)| self.world.bodies[(b.index1 - 1) as usize].set_index != STATIC_SET)
            .map(|(&id, _)| id)
            .collect();
        self.remove_group(&moving)?;
        for g in image.groups.values() {
            self.insert_group(&g.group)?;
        }
        self.step_back_to(image.step);
        Ok(())
    }

    /// The share of moving bodies that are asleep and unwritten since the last keyframe: the bodies a grouped
    /// keyframe can share now or from the next one on. [`Self::save_keyframe`]'s predictor.
    pub fn resting_share(&self) -> f64 {
        let (mut moving, mut resting) = (0usize, 0usize);
        for (&id, b) in &self.bodies {
            let set = self.world.bodies[(b.index1 - 1) as usize].set_index;
            if set != STATIC_SET {
                moving += 1;
                if set >= FIRST_SLEEPING_SET && !self.written.has(id) {
                    resting += 1;
                }
            }
        }
        if moving == 0 { 1.0 } else { resting as f64 / moving as f64 }
    }

    /// A keyframe (E10): grouped, sharing with `prev` where it is grouped too, while at least `min_resting` of the
    /// moving bodies rest ([`Self::resting_share`]); otherwise the whole image. Decided before saving, never by
    /// saving both. A whole keyframe breaks the sharing chain: the next grouped one saves every group afresh.
    pub fn save_keyframe(
        &mut self,
        prev: Option<&Keyframe>,
        min_resting: f64,
    ) -> Result<(Keyframe, GroupedCounts), PhysicsError> {
        self.usable()?;
        if self.resting_share() >= min_resting {
            let prev = match prev {
                Some(Keyframe::Grouped(g)) => Some(g),
                _ => None,
            };
            let (image, counts) = self.save_grouped(prev)?;
            Ok((Keyframe::Grouped(image), counts))
        } else {
            self.take_written();
            let step = self.world.step_index;
            Ok((Keyframe::Whole { image: Arc::new(self.save_image()?), step }, GroupedCounts::default()))
        }
    }

    /// Restores in place, from either kind of keyframe, the reach of `seeds` as it was at the keyframe: the groups
    /// there that hold a seed are put back as [`Self::restore_groups`] does, and a seed bound now that the keyframe
    /// didn't have (added since) is removed, as the keyframe's world lacks it (@engine-architect's M1). Returns the
    /// members put back and the seeds removed. Refused, with nothing changed, as `restore_groups` is.
    ///
    /// From a whole keyframe the groups are taken out of its image: the live world is saved, the keyframe's image
    /// restored, the groups saved, and the live world restored again before they are put back. Slower (L4 takes the
    /// whole replay there instead), and the round trip clears what no image holds, world-wide: contact caps, the
    /// couplings log and players' ground reports. It also gives the world a new statics generation, so an older
    /// grouped image no longer reassembles onto it.
    pub fn restore_at(
        &mut self,
        keyframe: &Keyframe,
        seeds: &[ObjectId],
    ) -> Result<(Vec<ObjectId>, Vec<ObjectId>), PhysicsError> {
        self.usable()?;
        match keyframe {
            Keyframe::Grouped(image) => {
                let mut leasts: Vec<ObjectId> =
                    seeds.iter().filter_map(|&s| image.group_of(s)).map(|g| g.members[0]).collect();
                leasts.sort();
                leasts.dedup();
                let gone: Vec<ObjectId> = seeds
                    .iter()
                    .copied()
                    .filter(|&s| image.group_of(s).is_none() && self.bodies.contains_key(&s))
                    .collect();
                let groups: Vec<&BodyGroup> = leasts.iter().map(|l| &image.groups[l].group).collect();
                self.put_groups_back(&groups, &gone, image.step)?;
                Ok((leasts.iter().flat_map(|l| image.groups[l].members.iter().copied()).collect(), gone))
            }
            Keyframe::Whole { image, step } => {
                let now = self.save_image()?;
                self.restore_image(image)?;
                let at_k: Vec<ObjectId> = seeds.iter().copied().filter(|s| self.bodies.contains_key(s)).collect();
                let taken = if at_k.is_empty() {
                    Ok(None)
                } else {
                    self.group_of(&at_k, false).and_then(|(members, _)| self.save_group(&members)).map(Some)
                };
                self.restore_image(&now)?;
                let group = taken?;
                let gone: Vec<ObjectId> =
                    seeds.iter().copied().filter(|s| !at_k.contains(s) && self.bodies.contains_key(s)).collect();
                let groups: Vec<&BodyGroup> = group.iter().collect();
                self.put_groups_back(&groups, &gone, *step)?;
                Ok((group.map(|g| g.objects.clone()).unwrap_or_default(), gone))
            }
        }
    }
}

/// A keyframe's image (E10): by group, or the whole world where too few bodies rest for grouping to pay
/// ([`PhysicsWorld::save_keyframe`]).
#[derive(Clone, Debug)]
pub enum Keyframe {
    Grouped(GroupedImage),
    Whole { image: Arc<crate::image::WorldImage>, step: u64 },
}

/// The resting share at or above which a keyframe is grouped [V, example grouped_images, 2026-12-01]: an unshared
/// group's in-memory image is about 1.17 times the whole serialized image per body (pit 850: 3.41 against 2.92 MB),
/// so grouped bytes stay at or below whole from a 15 % shared share; its save takes about 1.44 times as long (2,565
/// against 1,783 us, a loaded machine), so time breaks even near 31 %. 35 % keeps both on the right side.
pub const GROUPED_MIN_RESTING: f64 = 0.35;
