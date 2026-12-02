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
use crate::image::{RegistrySnapshot, WorldImage};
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
    /// The newest whole image saved under the same statics generation (L3's ring, [`PhysicsWorld::save_keyframe`]):
    /// a grouped image holds no statics, so a world whose statics changed since (or a fresh copy) restores this
    /// first and reassembles onto it ([`PhysicsWorld::restore_keyframe`]). Shared, never copied. `None` off the ring
    /// ([`PhysicsWorld::save_grouped`]).
    pub base: Option<Arc<WorldImage>>,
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

    /// The whole state at a frame of a masked replay (L3): `image`'s groups, the replay's own
    /// ([`PhysicsWorld::save_grouped_of`]), and `rest`'s for every body outside the reach, from the replaced
    /// history's keyframe at the same step (an unreached group's state there is the replay's too). `reach` is every
    /// body the replay reached, those it removed or never re-created included: a group of `rest` holding any of them,
    /// or any body of `image`, is the replay's to say, so it is left out (@engine-architect's M1 on L3: else a body
    /// the replay removed would come back from the old history). Images are shared, not copied. Refused if the steps
    /// differ, or with [`PhysicsError::ReachNotClosed`] if a group of `rest` holds bodies both inside and outside the
    /// reach (L4 reads it as growth: rewind to an earlier keyframe, or go whole).
    ///
    /// It takes `image`'s statics generation (the replaying world's) and doesn't compare statics: a static body
    /// added or removed between the two images' worlds is the caller's to check (L4 goes whole on it).
    pub fn compose(
        image: &GroupedImage,
        reach: &BTreeSet<ObjectId>,
        rest: &GroupedImage,
    ) -> Result<GroupedImage, PhysicsError> {
        if image.step != rest.step {
            return Err(PhysicsError::InvalidValue("the reach's and the rest's keyframes are at different steps"));
        }
        let held: BTreeSet<ObjectId> =
            image.groups.values().flat_map(|g| g.members.iter().copied()).chain(reach.iter().copied()).collect();
        let mut groups = image.groups.clone();
        for (&least, g) in &rest.groups {
            let inside = g.members.iter().filter(|m| held.contains(m)).count();
            if inside == 0 {
                groups.insert(least, Arc::clone(g));
            } else if inside != g.members.len() {
                return Err(PhysicsError::ReachNotClosed(least));
            }
        }
        let base =
            [&image.base, &rest.base].into_iter().flatten().find(|b| b.statics_gen() == image.statics_gen).cloned();
        Ok(GroupedImage { step: image.step, statics_gen: image.statics_gen, groups, base })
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
        self.not_parked()?;
        let written = self.take_written();
        let mut moving: Vec<ObjectId> = self
            .bodies
            .iter()
            .filter(|(_, b)| self.world.bodies[(b.index1 - 1) as usize].set_index != STATIC_SET)
            .map(|(&id, _)| id)
            .collect();
        moving.sort();
        self.save_groups_of(&moving, &written, prev)
    }

    /// [`Self::save_grouped`] of the groups holding `seeds` only (each bound now; an unbound one is skipped): the
    /// reach's per-group keyframe during a masked replay (L3; re-solve step 4's L4 in form (ii)), where the rest is
    /// parked and its state at this frame is the replaced history's ([`GroupedImage::compose`] makes the whole state).
    /// Shares with `prev` as `save_grouped` does. The write marks of the bodies it doesn't save stay for the next save.
    pub fn save_grouped_of(
        &mut self,
        seeds: &[ObjectId],
        prev: Option<&GroupedImage>,
    ) -> Result<(GroupedImage, GroupedCounts), PhysicsError> {
        self.usable()?;
        let bound: Vec<ObjectId> = seeds.iter().copied().filter(|s| self.bodies.contains_key(s)).collect();
        let mut moving: Vec<ObjectId> = if bound.is_empty() { Vec::new() } else { self.group_of(&bound, false)?.0 };
        moving.retain(|m| self.world.bodies[(self.bodies[m].index1 - 1) as usize].set_index != STATIC_SET);
        moving.sort();
        // During a masked replay the reach is unparked and saved; a parked body is out of its place.
        self.none_parked(&moving)?;
        let written = self.take_written();
        let saved = self.save_groups_of(&moving, &written, prev);
        // The marks of the bodies not saved stay (the reach's own were taken).
        self.written.all |= written.all;
        if !self.written.all {
            self.written.ids.extend(written.ids.iter().copied().filter(|id| moving.binary_search(id).is_err()));
        }
        saved
    }

    /// The groups of `moving` (sorted, non-static), saved or shared with `prev` under `written`.
    fn save_groups_of(
        &mut self,
        moving: &[ObjectId],
        written: &Written,
        prev: Option<&GroupedImage>,
    ) -> Result<(GroupedImage, GroupedCounts), PhysicsError> {
        let mut placed: BTreeSet<ObjectId> = BTreeSet::new();
        let mut image = GroupedImage {
            step: self.world.step_index,
            statics_gen: self.statics_gen,
            groups: BTreeMap::new(),
            base: None,
        };
        let mut counts = GroupedCounts::default();
        for &seed in moving {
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
    /// that the keyframe didn't have), and rolls the world back to `step`: `step_index` (with the end-event index), and
    /// every event list cleared, as a world rebuilt there would have none. Refused, with nothing changed, if a body
    /// coupled now to any of them is in neither.
    fn put_groups_back(&mut self, groups: &[&BodyGroup], gone: &[ObjectId], step: u64) -> Result<(), PhysicsError> {
        let mut all: BTreeSet<ObjectId> = groups.iter().flat_map(|g| g.objects.iter().copied()).collect();
        all.extend(gone.iter().copied());
        let live: Vec<ObjectId> = all.iter().copied().filter(|m| self.bodies.contains_key(m)).collect();
        // A parked body (the step mask) is out of its place and can't be removed: unpark it first (L4's joiner,
        // `unpark_bodies`). The rest may stay parked: an L4 rewind restores the grown reach at a common step g.
        self.none_parked(&live)?;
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
        self.clear_events();
        Ok(())
    }

    /// Clears every event list Box3D keeps between steps (begin, both end buffers, hits, moves, joints): after a
    /// restore they would describe the replaced state. Nothing outside the fork reads the end events today
    /// (@engine-architect's Low on E10); [`Self::hits`] reads the hits.
    pub(crate) fn clear_events(&mut self) {
        let w = &mut self.world;
        w.body_move_events.clear();
        w.sensor_begin_events.clear();
        w.contact_begin_events.clear();
        w.contact_hit_events.clear();
        w.joint_events.clear();
        for i in 0..2 {
            w.sensor_end_events[i].clear();
            w.contact_end_events[i].clear();
        }
    }

    /// Sets the world's step counter to `step`, and Box3D's end-event buffer index with it: Box3D flips the index
    /// once a step and the id-free hash holds it, so over an odd span it must flip back too (found by @physics-2).
    pub(crate) fn step_back_to(&mut self, step: u64) {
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
        self.not_parked()?;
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
        self.clear_events();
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
    ///
    /// A grouped keyframe needs a base ([`GroupedImage::base`]): `prev`'s whole image, or `prev`'s own base, saved
    /// under this world's statics generation now. Without one (no `prev`, a static added or removed since, a
    /// restore from another state's image) the keyframe is whole, and becomes the base of those after it (L3's ring).
    pub fn save_keyframe(
        &mut self,
        prev: Option<&Keyframe>,
        min_resting: f64,
    ) -> Result<(Keyframe, GroupedCounts), PhysicsError> {
        self.usable()?;
        let base = prev.and_then(Keyframe::base).filter(|b| b.statics_gen() == self.statics_gen).cloned();
        if base.is_some() && self.resting_share() >= min_resting {
            let prev = match prev {
                Some(Keyframe::Grouped(g)) => Some(g),
                _ => None,
            };
            // A grouped save this world refuses (a joint to the world anchor, which no group can name) falls back to
            // the whole image, so the ring keeps a key wherever `save_image` would (@design-reviewer's L1 on L3).
            if let Ok((mut image, counts)) = self.save_grouped(prev) {
                image.base = base;
                return Ok((Keyframe::Grouped(image), counts));
            }
        }
        self.take_written();
        let step = self.world.step_index;
        Ok((Keyframe::Whole { image: Arc::new(self.save_image()?), step }, GroupedCounts::default()))
    }

    /// The whole world at `keyframe` again (L3's ring: a rollback, a root at a kept frame): a whole one by
    /// [`Self::restore_image`]; a grouped one by [`Self::reassemble`], first restoring its base
    /// ([`GroupedImage::base`]) when this world's statics generation is no longer the image's (a static changed
    /// since, or the world is a copy). Refused, with nothing changed, for a grouped image whose statics this world
    /// lacks and that has no base under them. If a reassembly fails after the base was restored, the world is left at
    /// the base's state (`Err`; the caller counts a fault, as for any failed restore).
    pub fn restore_keyframe(&mut self, keyframe: &Keyframe) -> Result<(), PhysicsError> {
        match keyframe {
            Keyframe::Whole { image, .. } => self.restore_image(image),
            Keyframe::Grouped(g) => {
                if g.statics_gen != self.statics_gen {
                    let base = g.base.as_ref().filter(|b| b.statics_gen() == g.statics_gen).ok_or(
                        PhysicsError::InvalidValue(
                            "the static bodies changed since the grouped image, which has no base",
                        ),
                    )?;
                    self.restore_image(base)?;
                }
                self.reassemble(g)
            }
        }
    }

    /// A new world at `keyframe` ([`Self::from_image_with`] for a whole one): a grouped one is its base's world with
    /// its groups reassembled onto it (a re-run's copy seeded from the ring, L3). Refused for a grouped image with no
    /// base.
    pub fn from_keyframe_with(
        config: crate::PhysicsConfig,
        keyframe: &Keyframe,
        snapshot: &RegistrySnapshot,
    ) -> Result<PhysicsWorld, PhysicsError> {
        match keyframe {
            Keyframe::Whole { image, .. } => PhysicsWorld::from_image_with(config, image, snapshot),
            Keyframe::Grouped(g) => {
                let base = g
                    .base
                    .as_ref()
                    .filter(|b| b.statics_gen() == g.statics_gen)
                    .ok_or(PhysicsError::InvalidValue("a grouped keyframe with no base can't seed a new world"))?;
                let mut world = PhysicsWorld::from_image_with(config, base, snapshot)?;
                world.reassemble(g)?;
                Ok(world)
            }
        }
    }

    /// Restores in place the reach of `seeds` as it was at `keyframe` (K), for L4's in-place replay; decided before
    /// anything changes. `seeds` is the caller's whole seed set: the late entries' bodies and every group whose
    /// restored digest differs from the live history's at K (L4 design, section 2). A whole keyframe gives [`ReachRestore::WholeKeyframe`] (the replay takes the whole form). Else
    /// the reach is closed to a fixpoint over K's groups and this world's couplings (@physics-2's closure): every
    /// group at K holding a reached body joins it, and so does every body coupled now to a reached one. If its awake
    /// members at K are more than `whole_above` of K's awake bodies the result is [`ReachRestore::TooLarge`], nothing
    /// changed (the fallback at K, at the measured break-even L4 passes). Otherwise the bodies of the reach bound now
    /// are replaced by its groups at K, a body of the reach that K didn't have is removed (`gone`), and the world's
    /// step and end-event index go back to K's, its event lists cleared ([`ReachRestore::Restored`]). The counts come
    /// with either outcome, for L4's log of the awake share.
    pub fn restore_reach(
        &mut self,
        keyframe: &Keyframe,
        seeds: &[ObjectId],
        whole_above: f64,
    ) -> Result<ReachRestore, PhysicsError> {
        self.usable()?;
        let Keyframe::Grouped(image) = keyframe else { return Ok(ReachRestore::WholeKeyframe) };
        let least: BTreeMap<ObjectId, ObjectId> =
            image.groups.iter().flat_map(|(&l, g)| g.members.iter().map(move |&m| (m, l))).collect();
        let mut reach: BTreeSet<ObjectId> = seeds.iter().copied().collect();
        let mut leasts: BTreeSet<ObjectId> = BTreeSet::new();
        loop {
            let before = reach.len();
            for l in reach.iter().filter_map(|m| least.get(m)).copied().collect::<Vec<_>>() {
                if leasts.insert(l) {
                    reach.extend(image.groups[&l].members.iter().copied());
                }
            }
            let live: Vec<ObjectId> = reach.iter().copied().filter(|m| self.bodies.contains_key(m)).collect();
            if !live.is_empty() {
                reach.extend(self.group_of(&live, false)?.0);
            }
            if reach.len() == before {
                break;
            }
        }
        let awake: usize = image.groups.values().filter(|g| !g.asleep).map(|g| g.members.len()).sum();
        let awake_reached: usize =
            leasts.iter().map(|l| &image.groups[l]).filter(|g| !g.asleep).map(|g| g.members.len()).sum();
        if awake_reached as f64 > whole_above * awake as f64 {
            return Ok(ReachRestore::TooLarge { awake, awake_reached, reach: reach.len() });
        }
        let groups: Vec<&BodyGroup> = leasts.iter().map(|l| &image.groups[l].group).collect();
        let gone: Vec<ObjectId> =
            reach.iter().copied().filter(|m| !least.contains_key(m) && self.bodies.contains_key(m)).collect();
        self.put_groups_back(&groups, &gone, image.step)?;
        let mut members: Vec<ObjectId> = leasts.iter().flat_map(|l| image.groups[l].members.iter().copied()).collect();
        members.sort();
        Ok(ReachRestore::Restored { members, gone, awake, awake_reached })
    }
}

/// What [`PhysicsWorld::restore_reach`] did. `awake` is K's awake bodies (members of groups not asleep at K),
/// `awake_reached` those of the closed reach, and `reach` the closed reach's size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReachRestore {
    /// The keyframe at K is whole: nothing changed (L4 replays whole).
    WholeKeyframe,
    /// The closed reach's awake members at K are more than the allowed share of K's: nothing changed.
    TooLarge { awake: usize, awake_reached: usize, reach: usize },
    /// The reach's groups put back at K; `members` the reach's bodies bound now (sorted), `gone` the bodies of the
    /// reach K didn't have, removed.
    Restored { members: Vec<ObjectId>, gone: Vec<ObjectId>, awake: usize, awake_reached: usize },
}

/// A keyframe's image (E10): by group, or the whole world where too few bodies rest for grouping to pay
/// ([`PhysicsWorld::save_keyframe`]).
#[derive(Clone, Debug)]
pub enum Keyframe {
    Grouped(GroupedImage),
    Whole { image: Arc<WorldImage>, step: u64 },
}

impl Keyframe {
    /// The world's `step_index` when it was saved.
    pub fn step(&self) -> u64 {
        match self {
            Keyframe::Grouped(g) => g.step,
            Keyframe::Whole { step, .. } => *step,
        }
    }

    /// The whole image a grouped keyframe after this one can rest on ([`GroupedImage::base`]): its own image if whole,
    /// else its base.
    pub fn base(&self) -> Option<&Arc<WorldImage>> {
        match self {
            Keyframe::Grouped(g) => g.base.as_ref(),
            Keyframe::Whole { image, .. } => Some(image),
        }
    }

    /// Its bytes for the ring's caps: a whole image's serialized bytes, or the sum of a grouped one's group images,
    /// each counted in full though it may be shared with other keyframes (so the sum over a ring is an upper bound),
    /// its base not counted here: a ring charges each base once, for as long as any key holds it (pe-replica's
    /// `capped_bytes`).
    pub fn bytes(&self) -> usize {
        match self {
            Keyframe::Grouped(g) => g.groups.values().map(|s| s.group.bytes()).sum(),
            Keyframe::Whole { image, .. } => image.world_bytes().len(),
        }
    }
}

/// The resting share at or above which a keyframe is grouped [V, example grouped_images, 2026-12-01]: an unshared
/// group's in-memory image is about 1.17 times the whole serialized image per body (pit 850: 3.41 against 2.92 MB),
/// so grouped bytes stay at or below whole from a 15 % shared share; its save takes about 1.44 times as long (2,565
/// against 1,783 us, a loaded machine), so time breaks even near 31 %. 35 % keeps both on the right side.
pub const GROUPED_MIN_RESTING: f64 = 0.35;
