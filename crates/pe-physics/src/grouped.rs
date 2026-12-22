//! Re-solve step 4, E10: keyframe images by group, copy-on-write (@engine-architect's rulings on track P step 3).
//!
//! A grouped image holds each group's image once and shares a group's image with the previous keyframe's when the
//! group can't have changed. Whether it changed hangs on two marks, never on a list of causes:
//! - **written:** every write to a body at this crate's API marks the body ([`Written`]), whether or not it wakes
//!   it: poses, velocities, targets, pushes, player moves, adds and removes, joints added, removed or moved (both
//!   ends), group inserts. Raw access marks everything;
//! - **slept through:** Box3D steps no sleeping body, and a woken island that falls asleep again goes to a new
//!   sleeping set, so a group whose bodies all sat in sleeping sets made before the marks' reference was taken was
//!   not touched by the physics since (waking counts as a change).
//!
//! The marks are relative to a **reference** per group ([`MarksRef`]): the group's image when its members' marks were
//! last taken, by a grouped save or by a restore of a grouped keyframe ([`PhysicsWorld::reassemble`], which leaves the
//! world at that image's state, so nothing is written relative to it). A save shares a group of `prev` only if it is
//! that reference image itself (the same `Arc`), whichever keyframe `prev` is: an image is one fixed state, so a write
//! a later save took can never be missed. A whole save leaves no reference. A whole image carries the bookkeeping
//! ([`Marks`]: marks, references, sleep stamps) and a restore of it in the world that saved it puts it back, so a
//! scratch re-step and back (a root's) leaves no trace; a transfer, a copy built from an image, and raw access mark
//! everything (re-solve step 4's restore-marks follow-up, @engine-architect's rulings).
//!
//! Local: nothing here is in an image or a hash, and it changes no result.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use box3d_rust::solver_set::{AWAKE_SET, FIRST_SLEEPING_SET, STATIC_SET};
use box3d_rust::types::BodyType;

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

/// What the write marks of a group's members are relative to ([module docs](self)): its image when they were last
/// taken, and the world's step then. Local.
#[derive(Clone, Debug)]
pub(crate) struct MarksRef {
    pub(crate) group: Arc<SavedGroup>,
    pub(crate) step: u64,
    /// Set by a restore by groups: the world holds the group in other slots than the image's.
    pub(crate) from_restore: bool,
}

/// The write marks' whole bookkeeping as a world image carries it ([`PhysicsWorld::save_image`]): the marks, their
/// reference by group, and every solver set's sleep stamp. A restore of the image into the world that saved it puts
/// all three back, since the world is then that state; any other restore marks everything (module docs). Local: in
/// no bytes, no hash, and not compared.
#[derive(Clone)]
pub(crate) struct Marks {
    /// The saving world ([`PhysicsWorld::world_gen`]).
    pub(crate) world: u64,
    pub(crate) written: Written,
    pub(crate) refs: Arc<BTreeMap<ObjectId, MarksRef>>,
    /// By solver set index.
    pub(crate) slept: Vec<u64>,
}

impl std::fmt::Debug for Marks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Marks {{ written: {}, refs: {}, sets: {} }}",
            self.written.ids.len(),
            self.refs.len(),
            self.slept.len()
        )
    }
}

/// One group as a grouped image holds it.
#[derive(Debug)]
pub struct SavedGroup {
    /// The members, in id order (the first is the group's key in [`GroupedImage::groups`]).
    pub members: Vec<ObjectId>,
    /// Whether every member was asleep when it was saved.
    pub asleep: bool,
    /// Whether one of its shapes carried the broad phase's moved mark then (a pose set on a sleeping body leaves it
    /// asleep with the mark). The next step clears the mark and makes the pairs it was due, waking and writing
    /// nothing, so such an image is never taken for the group's state later.
    marked: bool,
    group: BodyGroup,
}

impl SavedGroup {
    /// The group's image.
    pub fn group(&self) -> &BodyGroup {
        &self.group
    }
}

/// Each body's group in a grouped image, and how many of its bodies were awake: a rollback's closure asks both.
#[derive(Debug, Default)]
struct GroupIndex {
    /// (Member, its group's least member), by member.
    least: Vec<(ObjectId, ObjectId)>,
    awake: usize,
}

impl GroupIndex {
    fn least_of(&self, id: ObjectId) -> Option<ObjectId> {
        self.least.binary_search_by_key(&id, |&(m, _)| m).ok().map(|i| self.least[i].1)
    }
}

/// The moving bodies' groups for a save ([`PhysicsWorld::groups_after`]).
struct Regrouped {
    /// The groups found again, by least member.
    groups: Vec<Vec<ObjectId>>,
    /// The groups of the keyframe before that they replace, by least member: its others stand. `None`: `groups` is all.
    gone: Option<BTreeSet<ObjectId>>,
    /// How many moving bodies there are, the standing groups' included.
    moving: usize,
}

/// What the last restore of a keyframe did with its moving bodies ([`PhysicsWorld::last_restore`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestoreCounts {
    /// Bodies put back from the keyframe.
    pub put_back: usize,
    /// Bodies left where they were: their groups rested, untouched, since the keyframe.
    pub left: usize,
}

/// A keyframe's moving bodies by group (E10), each group's image shared with the previous keyframe's where the group
/// can't have changed since ([module docs](self)). Static bodies are not in it.
#[derive(Clone, Debug, Default)]
pub struct GroupedImage {
    /// The world's `step_index` when it was saved.
    pub step: u64,
    /// The world's static bodies' generation then ([`PhysicsWorld::reassemble`] needs the same).
    pub statics_gen: u64,
    /// Box3D's `inv_h` and `inv_dt` then: the last step's substep and step rates (0 before any step), which the id-free
    /// hash holds (box3d-fork `id_free`'s World class). A restore puts them back with the step, since neither the base
    /// (saved at another step, possibly before any) nor the world restored into (stepping at another rate since) has
    /// them (@neon-reviewer's High on L4).
    pub inv_h: f32,
    pub inv_dt: f32,
    /// Whether no static shape's broad-phase leaf carried the moved mark then, which the id-free hash holds (a Shape
    /// record's leaf flags). Box3D marks a proxy when it is made and the next step clears the static tree's marks, and
    /// a static is never moved (every static added or removed starts a new statics generation), so under one
    /// generation the marks only clear. A base saved before any step since its generation began carries them where the
    /// state at this image's step had none: [`PhysicsWorld::reassemble`] clears them when this is set. Every grouped
    /// keyframe has it set ([`PhysicsWorld::save_keyframe`] goes whole otherwise).
    pub statics_settled: bool,
    /// Each group by its least member.
    pub groups: BTreeMap<ObjectId, Arc<SavedGroup>>,
    /// The newest whole image saved under the same statics generation (L3's ring, [`PhysicsWorld::save_keyframe`]):
    /// a grouped image holds no statics, so a world whose statics changed since (or a fresh copy) restores this
    /// first and reassembles onto it ([`PhysicsWorld::restore_keyframe`]). Shared, never copied. `None` off the ring
    /// ([`PhysicsWorld::save_grouped`]).
    pub base: Option<Arc<WorldImage>>,
    /// The coupling log as it was when the keyframe was saved, when on (L4's (a); [`crate::CouplingState`]): a
    /// restore of the keyframe puts it back. Not in any digest or hash.
    pub couplings: Option<Arc<crate::coupling::CouplingState>>,
    /// Made on first use, then shared by every copy.
    index: OnceLock<Arc<GroupIndex>>,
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
    fn index(&self) -> &GroupIndex {
        self.index.get_or_init(|| {
            let mut least: Vec<(ObjectId, ObjectId)> =
                self.groups.iter().flat_map(|(&l, g)| g.members.iter().map(move |&m| (m, l))).collect();
            least.sort_unstable();
            let awake = self.groups.values().filter(|g| !g.asleep).map(|g| g.members.len()).sum();
            Arc::new(GroupIndex { least, awake })
        })
    }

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
        let (inv_h, inv_dt, statics_settled) = (image.inv_h, image.inv_dt, image.statics_settled);
        Ok(GroupedImage {
            step: image.step,
            statics_gen: image.statics_gen,
            inv_h,
            inv_dt,
            statics_settled,
            groups,
            base,
            couplings: None,
            index: OnceLock::new(),
        })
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

    /// The moving (non-static) bodies bound now, in id order.
    fn moving_bodies(&self) -> Vec<ObjectId> {
        let mut moving: Vec<ObjectId> = self
            .bodies
            .iter()
            .filter(|(_, b)| self.world.bodies[(b.index1 - 1) as usize].set_index != STATIC_SET)
            .map(|(&id, _)| id)
            .collect();
        moving.sort();
        moving
    }

    /// The groups of `moving` (sorted, non-static, closed under the couplings), each in id order, by least member.
    fn groups_of(&self, moving: &[ObjectId]) -> Result<Vec<Vec<ObjectId>>, PhysicsError> {
        self.partition(moving)
    }

    /// The moving bodies' groups now, for a save after `prev`. Only the bodies that may differ from `prev`
    /// ([`Self::changed_since`]), closed over its groups and the couplings now, are grouped again. No contact, joint or
    /// island joins any other to one of those, so `prev`'s other groups are still groups, and still as it has them. With no
    /// `prev`, or with more than half the bodies changed, every body is grouped.
    fn groups_after(&self, prev: Option<&GroupedImage>) -> Result<Regrouped, PhysicsError> {
        let most = |changed: usize| changed * 2 > self.bodies.len();
        let changed = prev
            .filter(|_| !most(self.world.solver_sets[AWAKE_SET as usize].body_sims.len()))
            .and_then(|p| Some((p, self.changed_since(p).filter(|c| !most(c.len()))?)));
        let Some((prev, changed)) = changed else {
            let moving = self.moving_bodies();
            return Ok(Regrouped { groups: self.groups_of(&moving)?, gone: None, moving: moving.len() });
        };
        let (gone, reach) = self.close_reach(prev, changed)?;
        let mut moving: Vec<ObjectId> = reach.into_iter().filter(|m| self.bodies.contains_key(m)).collect();
        moving.retain(|m| self.world.bodies[(self.bodies[m].index1 - 1) as usize].set_index != STATIC_SET);
        let regrouped: usize = gone.iter().map(|l| prev.groups[l].members.len()).sum();
        let kept = prev.index().least.len() - regrouped;
        Ok(Regrouped { groups: self.groups_of(&moving)?, gone: Some(gone), moving: moving.len() + kept })
    }

    /// The marks, taken, with the reference they were relative to left as it is (the save that takes them sets it).
    pub(crate) fn take_marks(&mut self) -> Written {
        std::mem::take(&mut self.written)
    }

    /// Saves every moving body by group (E10), sharing `prev`'s image of a group whose member set is the same, which
    /// is the image its members' write marks are relative to ([module docs](self)), none of whose members was written
    /// since, and whose members all slept through, unstepped, since then (and were asleep then). Every other group is
    /// saved afresh. It takes the marks, and its groups become their reference.
    pub fn save_grouped(&mut self, prev: Option<&GroupedImage>) -> Result<(GroupedImage, GroupedCounts), PhysicsError> {
        self.usable()?;
        self.not_parked()?;
        let groups = self.groups_after(prev)?;
        let written = self.take_marks();
        self.save_groups(groups, &written, prev, true)
    }

    /// [`Self::save_grouped`] of the groups holding `seeds` only (each bound now; an unbound one is skipped): the
    /// reach's per-group keyframe during a masked replay (L3; re-solve step 4's L4 in form (ii)), where the rest is
    /// parked and its state at this frame is the replaced history's ([`GroupedImage::compose`] makes the whole state).
    /// Shares with `prev` as `save_grouped` does. The write marks of the bodies it doesn't save stay for the next save,
    /// with their reference.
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
        let groups = self.groups_of(&moving)?;
        let written = self.take_marks();
        let groups = Regrouped { groups, gone: None, moving: moving.len() };
        let saved = self.save_groups(groups, &written, prev, false);
        // The marks of the bodies not saved stay (the reach's own were taken).
        self.written.all |= written.all;
        if !self.written.all {
            self.written.ids.extend(written.ids.iter().copied().filter(|id| moving.binary_search(id).is_err()));
        }
        saved
    }

    /// `groups` (from [`Self::groups_after`] or [`Self::groups_of`]), saved or shared with `prev` under `written` (the
    /// marks just taken), and made the marks' reference: the only one when `every` group was saved, else in place of each saved group's old one. A
    /// failed save leaves every body marked written, so nothing taken is lost.
    fn save_groups(
        &mut self,
        groups: Regrouped,
        written: &Written,
        prev: Option<&GroupedImage>,
        every: bool,
    ) -> Result<(GroupedImage, GroupedCounts), PhysicsError> {
        let saved = self.save_groups_inner(groups, written, prev);
        match &saved {
            Ok((image, _)) => {
                let step = image.step;
                // A group shared from a restore's reference is still held in other slots than its image's.
                let old = &self.marks_ref;
                let reference = |l: &ObjectId, g: &Arc<SavedGroup>| MarksRef {
                    group: Arc::clone(g),
                    step,
                    from_restore: old.get(l).is_some_and(|r| r.from_restore && Arc::ptr_eq(&r.group, g)),
                };
                let made: Vec<(ObjectId, MarksRef)> = image.groups.iter().map(|(l, g)| (*l, reference(l, g))).collect();
                if every {
                    self.marks_ref = Arc::new(made.into_iter().collect());
                } else {
                    // A partial save (a masked replay's reach) took the marks of every member it saved, so a
                    // reference whose group holds any of them no longer has their writes since it: it goes, wherever
                    // it is keyed (a group split or merged since included; @engine-architect's C1 on ring-marks).
                    let taken: std::collections::BTreeSet<ObjectId> =
                        made.iter().flat_map(|(_, r)| r.group.members.iter().copied()).collect();
                    let refs = Arc::make_mut(&mut self.marks_ref);
                    refs.retain(|_, r| !r.group.members.iter().any(|m| taken.contains(m)));
                    refs.extend(made);
                }
            }
            Err(_) => self.written.all = true,
        }
        saved
    }

    fn save_groups_inner(
        &mut self,
        regrouped: Regrouped,
        written: &Written,
        prev: Option<&GroupedImage>,
    ) -> Result<(GroupedImage, GroupedCounts), PhysicsError> {
        let mut image = GroupedImage {
            step: self.world.step_index,
            statics_gen: self.statics_gen,
            inv_h: self.world.inv_h,
            inv_dt: self.world.inv_dt,
            statics_settled: self.statics_settled(),
            groups: BTreeMap::new(),
            base: None,
            couplings: None,
            index: OnceLock::new(),
        };
        let mut counts = GroupedCounts::default();
        #[cfg(debug_assertions)]
        let mut slots_differ: Vec<ObjectId> = Vec::new();
        // The groups of `prev` that no change reached.
        if let (Some(gone), Some(p)) = (&regrouped.gone, prev) {
            image.groups = p.groups.clone();
            for l in gone {
                image.groups.remove(l);
            }
            let kept = regrouped.moving - regrouped.groups.iter().map(Vec::len).sum::<usize>();
            (counts.groups, counts.shared) = (image.groups.len(), image.groups.len());
            (counts.bodies, counts.shared_bodies) = (kept, kept);
            #[cfg(debug_assertions)]
            for (&l, g) in &image.groups {
                assert_eq!(
                    self.group_of(&[l], false)?.0,
                    g.members,
                    "a group kept from the keyframe before is still one"
                );
                assert!(g.asleep && !g.members.iter().any(|&m| written.has(m)), "it rested, unwritten");
                let from_restore = self.marks_ref.get(&l).is_none_or(|r| r.from_restore);
                if !self.still_as_saved(g, from_restore)? {
                    slots_differ.push(l);
                }
            }
        }
        for members in regrouped.groups {
            let least = members[0];
            let old = prev.and_then(|p| p.groups.get(&least).filter(|g| g.members == members && g.asleep));
            // Only the image the marks are relative to can be shared: an older keyframe's misses the writes a later
            // save took (module docs).
            let reference = (self.marks_ref.get(&least))
                .filter(|r| old.is_some_and(|g| Arc::ptr_eq(g, &r.group)))
                .map(|r| (Arc::clone(&r.group), r.step, r.from_restore));
            let unwritten = !members.iter().any(|&m| written.has(m));
            let shared =
                reference.filter(|(g, step, _)| unwritten && !g.marked && self.slept_since(&members, Some(*step)));
            counts.groups += 1;
            counts.bodies += members.len();
            let saved = match shared {
                Some((g, _, from_restore)) => {
                    #[cfg(not(debug_assertions))]
                    let _ = from_restore;
                    counts.shared += 1;
                    counts.shared_bodies += members.len();
                    // A wrongly shared image is a silent wrong restore: debug builds and tests check every shared
                    // group against a fresh save of it (@engine-architect). After a restore by groups the world is
                    // the image's up to slots, which the content holds: such a group is checked by putting it back
                    // instead (`check_shared_up_to_ids`).
                    #[cfg(debug_assertions)]
                    if !self.still_as_saved(&g, from_restore)? {
                        slots_differ.push(least);
                    }
                    g
                }
                None => {
                    let asleep = self.slept_since(&members, None);
                    let group = self.save_group(&members)?;
                    let marked = group.any_moved();
                    Arc::new(SavedGroup { members, asleep, marked, group })
                }
            };
            image.groups.insert(least, saved);
        }
        // Every group shared: the bodies' groups are the previous image's, and so is the index if it made one.
        if let Some(p) = prev.filter(|p| counts.shared == counts.groups && p.groups.len() == counts.groups)
            && let Some(index) = p.index.get()
        {
            image.index = OnceLock::from(Arc::clone(index));
        }
        #[cfg(debug_assertions)]
        if !slots_differ.is_empty() {
            self.check_shared_up_to_ids(&image, &slots_differ)?;
        }
        Ok((image, counts))
    }

    /// Debug builds: whether a fresh save of `g`'s members holds what `g` does. False only after a restore by groups
    /// (`from_restore`), which leaves them in other slots; any other difference panics.
    #[cfg(debug_assertions)]
    fn still_as_saved(&self, g: &SavedGroup, from_restore: bool) -> Result<bool, PhysicsError> {
        let fresh = self.save_group(&g.members)?;
        let (now, then) = (fresh.content(), g.group.content());
        if now != then && !from_restore {
            let at = now.bytes().zip(then.bytes()).take_while(|(x, y)| x == y).count();
            let window = |t: &str| t[at.saturating_sub(120)..(at + 120).min(t.len())].to_string();
            panic!("a shared group differs from a fresh save of it:\nnow  {}\nthen {}", window(&now), window(&then));
        }
        Ok(now == then)
    }

    /// Debug builds: `image`'s groups keyed by `leasts`, shared from a reference a restore by groups set, put back in
    /// a copy of this world in place of its own: the copy's id-free physics hash must not change. Skipped while
    /// bodies are parked (a masked replay's save of the reach), where no whole image can be taken.
    #[cfg(debug_assertions)]
    fn check_shared_up_to_ids(&mut self, image: &GroupedImage, leasts: &[ObjectId]) -> Result<(), PhysicsError> {
        if self.not_parked().is_err() {
            return Ok(());
        }
        let snapshot = self.registry_snapshot();
        let whole = self.save_image()?;
        let mut copy = PhysicsWorld::from_image_with(*self.config(), &whole, &snapshot)?;
        let now = copy.physics_hash()?;
        copy.restore_groups(image, leasts)?;
        assert_eq!(copy.physics_hash()?, now, "shared groups {leasts:?} put back give another state (up to ids)");
        Ok(())
    }

    /// Restores the groups of `image` keyed by `leasts` in place (E10, the restore L4 needs under either form): their
    /// members bound now are removed, and the groups as `image` holds them are inserted, in key order. The bodies
    /// coupled now to any member must all be members of these groups, or nothing changes and the call is refused. The
    /// world's `step_index` becomes the image's, so stepping on from here re-steps from the keyframe's step. The static
    /// tree's moved marks stay the world's, so a hash before the next step can differ on them (`put_groups_back`).
    pub fn restore_groups(&mut self, image: &GroupedImage, leasts: &[ObjectId]) -> Result<(), PhysicsError> {
        self.usable()?;
        let groups: Vec<&BodyGroup> = leasts
            .iter()
            .map(|l| {
                image.groups.get(l).map(|g| &g.group).ok_or(PhysicsError::InvalidValue("no such group in the image"))
            })
            .collect::<Result<_, _>>()?;
        self.put_groups_back(&groups, &[], image)?;
        self.refs_back_to(image.step);
        Ok(())
    }

    /// After a restore by groups took the step counter back to `step` with the other bodies left as they are: their
    /// groups' references ([`MarksRef`]) come back to it too. A reference left at a later step would pass a group that
    /// woke and slept again before that step as untouched, and the next save would share its old image. A group that
    /// has slept since before `step` is still shared; one that fell asleep after it is saved afresh once.
    ///
    /// A parked body's group keeps its reference: it isn't stepped until it is put back as it was. So
    /// [`Self::restore_in_place`], which parks every other body right after its restore, doesn't call this.
    fn refs_back_to(&mut self, step: u64) {
        let late: Vec<ObjectId> = (self.marks_ref.iter())
            .filter(|(_, r)| r.step > step && !r.group.members.iter().any(|&m| self.is_parked(m)))
            .map(|(&l, _)| l)
            .collect();
        if late.is_empty() {
            return;
        }
        let refs = Arc::make_mut(&mut self.marks_ref);
        for l in late {
            refs.get_mut(&l).expect("just listed").step = step;
        }
    }

    /// Replaces the bodies of `groups` bound now with the groups (in their order), removes `gone` (bodies bound now
    /// that the keyframe didn't have), and rolls the world back to `image`'s step ([`Self::back_to`]), every event list
    /// cleared, as a world rebuilt there would have none. Refused, with nothing changed, if a body coupled now to any
    /// of them is in neither.
    ///
    /// The static tree's moved marks stay the world's ([`GroupedImage::statics_settled`]): a partial restore doesn't
    /// check the statics generation, so a static added since may still have its pairs to find. So a hash taken at a
    /// partially restored frame before the next step can differ on the Shape class from the state at the image's step
    /// (statics added since aside, only while a static's mark is set: no step since it was added). The next step
    /// clears the marks.
    fn put_groups_back(
        &mut self,
        groups: &[&BodyGroup],
        gone: &[ObjectId],
        image: &GroupedImage,
    ) -> Result<(), PhysicsError> {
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
        self.back_to(image);
        self.clear_events();
        self.restart_moves();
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

    /// Whether no static shape's broad-phase leaf carries the moved mark ([`GroupedImage::statics_settled`]).
    fn statics_settled(&self) -> bool {
        !self.world.broad_phase.trees[BodyType::Static as usize].has_tree_moved()
    }

    /// The world's step state at `image`'s step: the step counter ([`Self::step_back_to`]) and the last step's rates.
    ///
    /// What a grouped restore leaves of the world's records, field by field (@engine-architect's C1): every record the
    /// id-free hash holds outside the groups is restored here, constant under one statics generation, or masked.
    /// - World record: the settings (gravity, contact tuning, the enables and thresholds) are constant (pe-physics
    ///   calls no Box3D setter after building the world); `step_index` and the end-event index are restored
    ///   ([`Self::step_back_to`]); `inv_h` and `inv_dt` are restored; the split-island candidate is masked (engine
    ///   worlds run the canonical rules, which grouped images need anyway); `compound_shape_count` is constant (0: no
    ///   pe-physics geometry is a compound).
    /// - A static's Body record: its sleep values, mass, flags and type are constant (its mass is updated when its
    ///   last shape is added, and the step never touches a static); `contact_count` and `joint_count` follow the
    ///   groups' contacts and joints, which the insert links again (and which the id-free record masks for a static).
    ///   Its BodySim (transform, centres, mass, damping, forces) is constant: pe-physics refuses poses, velocities and
    ///   pushes on statics, and the solver steps no static.
    /// - A static's Shape record: its scalars, materials, filter, flags and geometry are constant (no setter is
    ///   called); its box, fat box and leaf box are constant (a static never moves); its leaf's moved mark is restored
    ///   by [`Self::reassemble`] when the image was settled ([`GroupedImage::statics_settled`]).
    fn back_to(&mut self, image: &GroupedImage) {
        self.step_back_to(image.step);
        self.world.inv_h = image.inv_h;
        self.world.inv_dt = image.inv_dt;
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
    ///
    /// The world is then `image`'s state, so nothing is written relative to `image`: the marks are cleared and its
    /// groups become their reference ([module docs](self)), and each re-slept sleeping set's stamp goes back below the
    /// image's step (the insert stamped the present, which is later). The next keyframe can then share the groups that
    /// stay asleep and unwritten. The stamp is bookkeeping only: no step, image or hash reads it (box3d-fork's
    /// `SolverSet::slept_at`).
    pub fn reassemble(&mut self, image: &GroupedImage) -> Result<(), PhysicsError> {
        self.usable()?;
        self.not_parked()?;
        if image.statics_gen != self.statics_gen {
            return Err(PhysicsError::InvalidValue("the static bodies changed since the grouped image"));
        }
        // An image saved before any step under these statics still has their moved marks set, and a world that has
        // stepped since has them cleared: neither knows which statics were marked, so it couldn't be put back exactly
        // (a hash there would differ on the Shape class). Refused, with nothing changed (@neon-reviewer's Low on the
        // grouped-rate fix). Only `save_grouped` and `save_grouped_of` can make such an image: `save_keyframe` saves
        // whole until the statics settle. Under one statics generation, two unsettled states hold the same marks.
        // The other way round is exact and allowed (@engine-architect's L1): a settled image into a world whose marks
        // are still set (one restored from a base saved before any step, which `restore_keyframe` does) has them
        // cleared below, and with the generation equal no static is new, so no static's pairs are lost.
        if !image.statics_settled && self.statics_settled() {
            return Err(PhysicsError::InvalidValue(
                "a grouped image saved before the statics settled can't go back into a world stepped since",
            ));
        }
        let moving = self.moving_bodies();
        self.remove_group(&moving)?;
        // The stamps below lean on this: no sleeping set holding bodies survives the remove (@engine-architect's L2).
        debug_assert!(
            self.world.solver_sets.iter().skip(FIRST_SLEEPING_SET as usize).all(|s| s.body_sims.is_empty()),
            "a sleeping set kept bodies across reassemble's remove"
        );
        for g in image.groups.values() {
            self.insert_group(&g.group)?;
        }
        self.back_to(image);
        // The statics are the image's (same generation) but for their moved marks, which only clear under one
        // generation: a world restored from a base saved before any step still has them (@neon-reviewer's High on L4).
        if image.statics_settled {
            self.world.broad_phase.trees[BodyType::Static as usize].clear_moved();
        }
        self.clear_events();
        self.marks_at(image, &image.groups.keys().copied().collect());
        self.last_restore = RestoreCounts { put_back: image.groups.values().map(|g| g.members.len()).sum(), left: 0 };
        // A restore of its own: the move log starts over (as restore_keyframe around it does), for any caller.
        self.restart_moves();
        Ok(())
    }

    /// The marks' bookkeeping once every moving body is at `image`'s state: nothing written relative to it, its groups the
    /// reference, and every sleeping set's stamp below its step (a set an insert made was stamped with the present; one
    /// left in place slept through already).
    /// At step 0 the stamp is 0, which is not below 0: nothing reassembled there is shared (harmless; a keyframe at
    /// step 0 has no keyframe before it).
    fn marks_at(&mut self, image: &GroupedImage, put_back: &BTreeSet<ObjectId>) {
        let before = image.step.saturating_sub(1);
        for set in self.world.solver_sets.iter_mut().skip(FIRST_SLEEPING_SET as usize) {
            if !set.body_sims.is_empty() {
                set.slept_at = set.slept_at.min(before);
            }
        }
        self.written = Written::default();
        // A group left in place still sits in its own image's slots; one put back doesn't.
        let refs = |(&l, g): (&ObjectId, &Arc<SavedGroup>)| {
            let kept = self.marks_ref.get(&l).filter(|r| Arc::ptr_eq(&r.group, g) && !put_back.contains(&l));
            (l, MarksRef { group: Arc::clone(g), step: image.step, from_restore: kept.is_none_or(|r| r.from_restore) })
        };
        self.marks_ref = Arc::new(image.groups.iter().map(refs).collect());
    }

    /// The bodies whose state may differ from `image`'s, or `None` if any may: every other body bound now rested
    /// untouched since `image` was saved, so it is where and as `image` has it (up to its contacts with the bodies named,
    /// which the closure over the couplings brings in: [`Self::close_reach`]). It is the test [`Self::save_grouped`]
    /// shares a group by ([module docs](self)): the marks' reference is `image`'s own group, nothing wrote a member
    /// since, and every member slept through. Named here are:
    /// - the members of each group whose reference isn't `image`'s own (the same `Arc`), or whose image had a moved mark;
    /// - every body written since the reference;
    /// - every awake body, and every body of a sleeping set made since the oldest reference.
    ///
    /// O(groups), and O(bodies) only for those named.
    pub(crate) fn changed_since(&self, image: &GroupedImage) -> Option<BTreeSet<ObjectId>> {
        if self.written.all || self.marks_ref.is_empty() {
            return None;
        }
        let mut changed: BTreeSet<ObjectId> = self.written.ids.clone();
        let mut oldest = u64::MAX;
        for (l, r) in self.marks_ref.iter() {
            if image.groups.get(l).is_some_and(|g| Arc::ptr_eq(g, &r.group)) && !r.group.marked {
                oldest = oldest.min(r.step);
            } else {
                changed.extend(r.group.members.iter().copied());
            }
        }
        for (l, g) in &image.groups {
            if self.marks_ref.get(l).is_none_or(|r| !Arc::ptr_eq(g, &r.group)) {
                changed.extend(g.members.iter().copied());
            }
        }
        for (i, set) in self.world.solver_sets.iter().enumerate() {
            let i = i as i32;
            if i == AWAKE_SET || (i >= FIRST_SLEEPING_SET && !set.body_sims.is_empty() && set.slept_at >= oldest) {
                changed.extend(set.body_sims.iter().filter_map(|b| self.objects.get(&(b.body_id + 1)).copied()));
            }
        }
        changed.retain(|id| {
            self.bodies.get(id).is_none_or(|b| self.world.bodies[(b.index1 - 1) as usize].set_index != STATIC_SET)
        });
        Some(changed)
    }

    /// `seeds` closed to a fixpoint over `image`'s groups and this world's couplings: the groups of `image` it takes, by
    /// least member, and its bodies (some `image` or this world may not have).
    fn close_reach(
        &self,
        image: &GroupedImage,
        seeds: BTreeSet<ObjectId>,
    ) -> Result<(BTreeSet<ObjectId>, BTreeSet<ObjectId>), PhysicsError> {
        let index = image.index();
        let mut reach = seeds;
        let mut leasts: BTreeSet<ObjectId> = BTreeSet::new();
        loop {
            let before = reach.len();
            for l in reach.iter().filter_map(|&m| index.least_of(m)).collect::<Vec<_>>() {
                if leasts.insert(l) {
                    reach.extend(image.groups[&l].members.iter().copied());
                }
            }
            let live: Vec<ObjectId> = reach.iter().copied().filter(|m| self.bodies.contains_key(m)).collect();
            if !live.is_empty() {
                reach.extend(self.group_of(&live, false)?.0);
            }
            if reach.len() == before {
                return Ok((leasts, reach));
            }
        }
    }

    /// [`Self::reassemble`] that leaves the groups resting untouched since `image` where they are: only the bodies that may
    /// differ ([`Self::changed_since`]), closed over the couplings, are taken out and put back. The world is then
    /// `image`'s state as after [`Self::reassemble`], up to slots, which the canonical rules hide. False, with nothing
    /// changed, where more than half the bodies changed or the statics aren't `image`'s: the caller reassembles.
    fn reassemble_changed(&mut self, image: &GroupedImage) -> Result<bool, PhysicsError> {
        self.usable()?;
        self.not_parked()?;
        if !image.statics_settled || image.statics_gen != self.statics_gen {
            return Ok(false);
        }
        // Finding what changed pays only while most of the world rests: with everything awake it added a third to the
        // restore, and with a quarter awake it took a third of it [V, example restore_changed_cost, 2026-12-22]. The
        // awake bodies alone often tell, before anything is gathered.
        let most = |changed: usize| changed * 2 > self.bodies.len();
        if most(self.world.solver_sets[AWAKE_SET as usize].body_sims.len()) {
            return Ok(false);
        }
        let Some(changed) = self.changed_since(image).filter(|c| !most(c.len())) else { return Ok(false) };
        let (leasts, reach) = self.close_reach(image, changed)?;
        if leasts.len() == image.groups.len() {
            return Ok(false);
        }
        let index = image.index();
        let bodies = index.least.len();
        // Every group left in place is as `image` has it (one a restore put back sits in other slots: not compared).
        #[cfg(debug_assertions)]
        for (l, g) in image.groups.iter().filter(|(l, _)| !leasts.contains(l)) {
            let from_restore = self.marks_ref.get(l).is_none_or(|r| r.from_restore);
            self.still_as_saved(g, from_restore)?;
        }
        let gone: Vec<ObjectId> =
            reach.iter().copied().filter(|&m| self.bodies.contains_key(&m) && index.least_of(m).is_none()).collect();
        let groups: Vec<&BodyGroup> = leasts.iter().map(|l| &image.groups[l].group).collect();
        let put_back = groups.iter().map(|g| g.objects.len()).sum();
        self.put_groups_back(&groups, &gone, image)?;
        self.world.broad_phase.trees[BodyType::Static as usize].clear_moved();
        // As if every moving body had been taken out: a body left in place keeps no ground report and no contact cap,
        // and the hand sync looks for stale bodies again.
        self.grounds.clear();
        self.contact_caps.clear();
        self.bodies_gen = crate::world::fresh_gen();
        self.marks_at(image, &leasts);
        self.last_restore = RestoreCounts { put_back, left: bodies - put_back };
        Ok(true)
    }

    /// What the last restore of a grouped keyframe put back and what it left in place. For measuring and tests: local.
    pub fn last_restore(&self) -> RestoreCounts {
        self.last_restore
    }

    /// The share of moving bodies in groups whose members are all asleep and unwritten: the groups a grouped keyframe
    /// shares now, or saves now and shares from the next keyframe on (an investment). [`Self::save_keyframe`]'s
    /// predictor. A group is closed under the couplings, non-touching contacts included, so a pile whose islands sleep
    /// apart but whose bodies still overlap a moving one counts as moving (the 850-ball pit, settling).
    pub fn resting_share(&self) -> Result<f64, PhysicsError> {
        let moving = self.moving_bodies();
        let groups = self.groups_of(&moving)?;
        Ok(self.regrouped_share(&Regrouped { groups, gone: None, moving: moving.len() }))
    }

    /// The share of moving bodies asleep and unwritten, by body: O(bodies), no grouping. Every body of a group wholly
    /// asleep and unwritten is one, so it bounds [`Self::resting_share`] from above: below `min_resting` the keyframe is
    /// whole without grouping (@engine-architect's gate after @physics-2's run: the grouping pass cost about 0.46 ms a
    /// frame in swat*4, all of it to conclude "whole").
    fn resting_bodies_share(&self) -> f64 {
        // Counted by solver set when every Box3D body is a bound one, so that a world at rest costs its groups alone.
        let sets = &self.world.solver_sets;
        let held: usize = sets.iter().map(|s| s.body_sims.len()).sum();
        if held == self.bodies.len() && !self.written.all {
            let moving = held - sets[STATIC_SET as usize].body_sims.len();
            let asleep = |set: i32| set >= FIRST_SLEEPING_SET;
            let written = (self.written.ids.iter().filter_map(|id| self.bodies.get(id)))
                .filter(|b| asleep(self.world.bodies[(b.index1 - 1) as usize].set_index))
                .count();
            let resting: usize = sets.iter().skip(FIRST_SLEEPING_SET as usize).map(|s| s.body_sims.len()).sum();
            return if moving == 0 { 1.0 } else { (resting - written) as f64 / moving as f64 };
        }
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

    /// [`Self::resting_share`], from the groups found for a save: one kept from the keyframe before rests, unwritten.
    fn regrouped_share(&self, r: &Regrouped) -> f64 {
        let kept = r.moving - r.groups.iter().map(Vec::len).sum::<usize>();
        if r.moving == 0 { 1.0 } else { (kept + self.resting_in(&r.groups)) as f64 / r.moving as f64 }
    }

    /// How many bodies are in those of `groups` that rest whole and unwritten.
    fn resting_in(&self, groups: &[Vec<ObjectId>]) -> usize {
        groups
            .iter()
            .filter(|members| self.slept_since(members, None) && !members.iter().any(|&m| self.written.has(m)))
            .map(Vec::len)
            .sum()
    }

    /// A keyframe (E10): grouped while at least `min_resting` of the moving bodies are in groups wholly asleep and
    /// unwritten ([`Self::resting_share`]), sharing each such group with `prev` where `prev` holds the image its marks
    /// are relative to, and saving it afresh otherwise, to be shared from the next keyframe on; otherwise the whole
    /// image. Decided before saving, never by saving both. So a keyframe that could reuse nothing now or next time
    /// is whole, and after a whole one (a whole restore included) the next is grouped as soon as enough groups rest.
    ///
    /// A grouped keyframe needs a base ([`GroupedImage::base`]): `prev`'s whole image, or `prev`'s own base, saved
    /// under this world's statics generation now. Without one (no `prev`, a static added or removed since, a
    /// restore from another state's image) the keyframe is whole, and becomes the base of those after it (L3's ring).
    /// Refused while bodies are parked, with nothing changed, the marks included.
    pub fn save_keyframe(
        &mut self,
        prev: Option<&Keyframe>,
        min_resting: f64,
    ) -> Result<(Keyframe, GroupedCounts), PhysicsError> {
        self.save_keyframe_gated(prev, min_resting, true)
    }

    /// [`Self::save_keyframe`], with the by-body gate before the grouping pass on or off (tests: the kinds match).
    fn save_keyframe_gated(
        &mut self,
        prev: Option<&Keyframe>,
        min_resting: f64,
        gate: bool,
    ) -> Result<(Keyframe, GroupedCounts), PhysicsError> {
        self.usable()?;
        // Refused before the marks are taken: a refused save changes nothing.
        self.not_parked()?;
        let base = prev.and_then(Keyframe::base).filter(|b| b.statics_gen() == self.statics_gen).cloned();
        // Unsettled statics (no step since a static was added) give a whole keyframe, so every grouped one restores
        // its statics exactly ([`GroupedImage::statics_settled`]).
        if base.is_some() && self.statics_settled() && (!gate || self.resting_bodies_share() >= min_resting) {
            let prev = match prev {
                Some(Keyframe::Grouped(g)) => Some(g),
                _ => None,
            };
            // A grouped save this world refuses (a joint to the world anchor, which no group can name) falls back to
            // the whole image, so the ring keeps a key wherever `save_image` would (@design-reviewer's L1 on L3).
            if let Ok(groups) = self.groups_after(prev)
                && self.regrouped_share(&groups) >= min_resting
            {
                let written = self.take_marks();
                if let Ok((mut image, counts)) = self.save_groups(groups, &written, prev, true) {
                    image.base = base;
                    image.couplings = self.coupling_state();
                    return Ok((Keyframe::Grouped(image), counts));
                }
            }
        }
        self.take_written();
        let step = self.world.step_index;
        let mut image = self.save_image()?;
        image.couplings = self.coupling_state();
        Ok((Keyframe::Whole { image: Arc::new(image), step }, GroupedCounts::default()))
    }

    /// The whole world at `keyframe` again (L3's ring: a rollback, a root at a kept frame): a whole one by
    /// [`Self::restore_image`]; a grouped one by [`Self::reassemble`], first restoring its base
    /// ([`GroupedImage::base`]) when this world's statics generation is no longer the image's (a static changed
    /// since, or the world is a copy). Refused, with nothing changed, for a grouped image whose statics this world
    /// lacks and that has no base under them. If a reassembly fails after the base was restored, the world is left at
    /// the base's state (`Err`; the caller counts a fault, as for any failed restore).
    pub fn restore_keyframe(&mut self, keyframe: &Keyframe) -> Result<(), PhysicsError> {
        // The coupling log stays out of the restore and the reassembly, then the keyframe's saved log goes back
        // (L4's (a); [`Self::after_restore`]).
        let log = box3d_rust::coupling::take_coupling_log(&mut self.world);
        let restored = self.restore_keyframe_logless(keyframe);
        let saved = match keyframe {
            Keyframe::Whole { image, .. } => image.couplings.as_ref(),
            Keyframe::Grouped(g) => g.couplings.as_ref(),
        };
        self.after_restore(log, restored.is_ok(), saved);
        if restored.is_ok() {
            self.restart_moves();
        }
        restored
    }

    fn restore_keyframe_logless(&mut self, keyframe: &Keyframe) -> Result<(), PhysicsError> {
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
                if self.reassemble_changed(g)? { Ok(()) } else { self.reassemble(g) }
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
        let restored = self.restore_reach_to_park(keyframe, seeds, whole_above)?;
        if matches!(restored, ReachRestore::Restored { .. }) {
            self.refs_back_to(keyframe.step());
        }
        Ok(restored)
    }

    /// [`Self::restore_reach`] for a caller that parks every other body next ([`Self::restore_in_place`]): their groups
    /// keep their references ([`Self::refs_back_to`]).
    pub(crate) fn restore_reach_to_park(
        &mut self,
        keyframe: &Keyframe,
        seeds: &[ObjectId],
        whole_above: f64,
    ) -> Result<ReachRestore, PhysicsError> {
        let (image, leasts, reach) = match self.reach_of(keyframe, seeds, whole_above)? {
            ReachDecision::WholeKeyframe => return Ok(ReachRestore::WholeKeyframe),
            ReachDecision::TooLarge { awake, awake_reached, reach } => {
                return Ok(ReachRestore::TooLarge { awake, awake_reached, reach });
            }
            ReachDecision::Reach { leasts, reach, .. } => {
                let Keyframe::Grouped(image) = keyframe else { unreachable!("a reach is decided on a grouped key") };
                (image, leasts, reach)
            }
        };
        let index = image.index();
        let (awake, awake_reached) = reach_shares(image, &leasts);
        let groups: Vec<&BodyGroup> = leasts.iter().map(|l| &image.groups[l].group).collect();
        let gone: Vec<ObjectId> =
            reach.iter().copied().filter(|&m| self.bodies.contains_key(&m) && index.least_of(m).is_none()).collect();
        self.put_groups_back(&groups, &gone, image)?;
        let mut members: Vec<ObjectId> = leasts.iter().flat_map(|l| image.groups[l].members.iter().copied()).collect();
        members.sort();
        Ok(ReachRestore::Restored { members, gone, awake, awake_reached })
    }

    /// [`Self::restore_reach`]'s decision, changing nothing (L4's dry run, and its seeds' comparison): whole for a
    /// whole keyframe; else the reach of `seeds` closed to a fixpoint over K's groups and this world's couplings, too
    /// large past `whole_above` of K's awake bodies, or the groups of K it takes (by least member) and the closed
    /// reach's bodies.
    pub fn reach_of(
        &self,
        keyframe: &Keyframe,
        seeds: &[ObjectId],
        whole_above: f64,
    ) -> Result<ReachDecision, PhysicsError> {
        self.usable()?;
        let Keyframe::Grouped(image) = keyframe else { return Ok(ReachDecision::WholeKeyframe) };
        let (leasts, reach) = self.close_reach(image, seeds.iter().copied().collect())?;
        let (awake, awake_reached) = reach_shares(image, &leasts);
        if awake_reached as f64 > whole_above * awake as f64 {
            return Ok(ReachDecision::TooLarge { awake, awake_reached, reach: reach.len() });
        }
        Ok(ReachDecision::Reach { leasts, reach, awake, awake_reached })
    }
}

/// K's awake bodies (members of groups not asleep at K) and those of the groups `leasts` names.
fn reach_shares(image: &GroupedImage, leasts: &BTreeSet<ObjectId>) -> (usize, usize) {
    let awake = image.index().awake;
    let awake_reached = leasts.iter().map(|l| &image.groups[l]).filter(|g| !g.asleep).map(|g| g.members.len()).sum();
    (awake, awake_reached)
}

/// [`PhysicsWorld::reach_of`]'s decision: as [`ReachRestore`], with nothing changed; a reach names K's groups it takes
/// by least member, and its closed bodies (some K may not have).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReachDecision {
    WholeKeyframe,
    TooLarge { awake: usize, awake_reached: usize, reach: usize },
    Reach { leasts: BTreeSet<ObjectId>, reach: BTreeSet<ObjectId>, awake: usize, awake_reached: usize },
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
    /// Each non-static shape's box in the broad-phase tree when saved, by (object, place on its body) in that order
    /// (L4 piece 5's ghosts at K: where the replaced history's pair test saw a parked body's shapes then; the
    /// proxy-move log's boxes). `None` for a whole keyframe.
    pub fn shape_tree_boxes(&self) -> Option<Vec<(ObjectId, u32, crate::Bounds)>> {
        let Keyframe::Grouped(g) = self else { return None };
        let mut boxes: Vec<_> = g.groups.values().flat_map(|s| s.group.shape_tree_boxes()).collect();
        boxes.sort_by_key(|&(id, place, _)| (id, place));
        Some(boxes)
    }

    /// [`Self::shape_tree_boxes`] of `ids` only, in the same order; a body the keyframe doesn't have is left out. Costs what
    /// `ids`' groups hold, not the world.
    pub fn shape_tree_boxes_of(&self, ids: &[ObjectId]) -> Option<Vec<(ObjectId, u32, crate::Bounds)>> {
        let Keyframe::Grouped(g) = self else { return None };
        let index = g.index();
        let asked: BTreeSet<ObjectId> = ids.iter().copied().collect();
        let leasts: BTreeSet<ObjectId> = ids.iter().filter_map(|&id| index.least_of(id)).collect();
        let boxes = leasts.iter().flat_map(|l| g.groups[l].group.shape_tree_boxes());
        let mut boxes: Vec<_> = boxes.filter(|(id, ..)| asked.contains(id)).collect();
        boxes.sort_by_key(|&(id, place, _)| (id, place));
        Some(boxes)
    }

    /// The world's `step_index` when it was saved.
    pub fn step(&self) -> u64 {
        match self {
            Keyframe::Grouped(g) => g.step,
            Keyframe::Whole { step, .. } => *step,
        }
    }

    /// The world's static bodies' generation when it was saved: a restore of part of it ([`PhysicsWorld::restore_groups`],
    /// L4's in-place restore) into a world under another generation would mix statics (L4 refuses it).
    pub fn statics_gen(&self) -> u64 {
        match self {
            Keyframe::Grouped(g) => g.statics_gen,
            Keyframe::Whole { image, .. } => image.statics_gen(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BodyDesc, BodyKind, Geometry, PhysicsConfig, ShapeDesc};

    /// @engine-architect's C1 on ring-marks: a partial save (a masked replay's reach) takes the marks of the members it
    /// saves, so every reference whose group holds one of them goes, wherever it is keyed. Before, only references keyed
    /// by a saved member went, so one keyed by a body outside the reach (a group split since: {a, b, c} keyed a, the
    /// reach saving {b, c}) stayed and missed b's write since. A sleeping group can't split in a running world without
    /// waking or re-stamping (a closed save and `park_except` both refuse it), so the reference is planted by hand:
    /// keyed by the lone body a, on the image of the stack {b, c}.
    #[test]
    fn a_partial_save_drops_every_reference_whose_group_it_took_marks_from() {
        let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        let ground = ShapeDesc::new(Geometry::Box { half_extents: [10.0, 1.0, 10.0] });
        pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(ground))
            .unwrap();
        let [a, b, c] = [10u128, 11, 12].map(ObjectId::from_u128);
        for (id, at) in [(a, [-5.0, 0.4, 0.0]), (b, [0.0, 0.4, 0.0]), (c, [0.0, 1.2, 0.0])] {
            let cube = ShapeDesc::new(Geometry::Box { half_extents: [0.4, 0.4, 0.4] }).with_density(1.0);
            pw.add_body(id, &BodyDesc::new(BodyKind::Dynamic, at).with_shape(cube)).unwrap();
        }
        for _ in 0..300 {
            pw.step(1.0 / 60.0).unwrap();
        }
        let (prev, _) = pw.save_grouped(None).unwrap();
        let stack = Arc::clone(prev.groups.get(&b).expect("the stack, keyed b"));
        assert!(
            stack.asleep && stack.members == vec![b, c] && prev.groups.contains_key(&a),
            "a alone, {{b, c}} asleep"
        );
        let planted = MarksRef { group: Arc::clone(&stack), step: prev.step, from_restore: false };
        Arc::make_mut(&mut pw.marks_ref).insert(a, planted);

        let mut pose = pw.pose(b).unwrap();
        pose.position[0] += 0.001;
        pw.set_pose(b, pose).unwrap();
        assert!(!pw.is_awake(b).unwrap(), "the pose set left b asleep");
        let written = pw.take_marks();
        let (reach, _) = pw
            .save_groups(Regrouped { groups: vec![vec![b, c]], gone: None, moving: 2 }, &written, Some(&prev), false)
            .unwrap();
        assert!(!Arc::ptr_eq(reach.groups.get(&b).unwrap(), &stack), "b's write: the stack saved afresh");
        assert!(pw.marks_ref.get(&a).is_none(), "the reference keyed a, whose group held b, went");
        assert!(pw.marks_ref.get(&b).is_some_and(|r| Arc::ptr_eq(&r.group, reach.groups.get(&b).unwrap())));
    }

    /// @engine-architect's gate: the by-body share skips the grouping pass only where the group share would send the
    /// key whole anyway, so every key's kind and counts are the same with the gate as without. A mixed scene: a pile
    /// stirred awake, a pile asleep, and a ball bouncing beside the sleeping pile, with a rollback before every
    /// fourth key; it must show both kinds, and keys the gate sends whole without grouping.
    #[test]
    fn the_by_body_gate_changes_no_keyframe_s_kind() {
        let oid = |pile: u32, n: u32| ObjectId::from_u128(u128::from(1000 * (pile + 1) + n));
        let scene = || {
            let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
            let ground = ShapeDesc::new(Geometry::Box { half_extents: [40.0, 1.0, 40.0] });
            pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(ground))
                .unwrap();
            for pile in 0..2u32 {
                let centre = if pile == 0 { -15.0 } else { 15.0 };
                for n in 0..12u32 {
                    let at =
                        [centre + 1.1 * f64::from(n % 4) - 1.65, 0.45 + f64::from(n / 8), 1.1 * f64::from((n / 4) % 2)];
                    let cube = ShapeDesc::new(Geometry::Box { half_extents: [0.4, 0.4, 0.4] }).with_density(1.0);
                    pw.add_body(oid(pile, n), &BodyDesc::new(BodyKind::Dynamic, at).with_shape(cube)).unwrap();
                }
            }
            let ball = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.3 }).with_density(1.0);
            pw.add_body(oid(2, 0), &BodyDesc::new(BodyKind::Dynamic, [17.2, 0.3, 0.55]).with_shape(ball)).unwrap();
            pw
        };
        let frame = |pw: &mut PhysicsWorld, f: u64| {
            if f.is_multiple_of(15) {
                let n = ((f / 15) * 7 % 12) as u32;
                pw.push(oid(0, n), crate::Push::Impulse([0.3, 4.0, -0.2])).unwrap();
            }
            if f >= 200 && f.is_multiple_of(40) {
                pw.push(oid(2, 0), crate::Push::Impulse([0.0, 0.6, 0.0])).unwrap();
            }
            pw.step(1.0 / 60.0).unwrap();
        };
        let run = |gate: bool| {
            let mut pw = scene();
            let mut prev: Option<Keyframe> = None;
            let (mut kinds, mut skipped, mut grouped_whole) = (Vec::new(), 0usize, 0usize);
            for f in 0..600u64 {
                if f % 4 == 0 {
                    if f % 16 == 0 && f >= 100 {
                        pw.restore_keyframe(prev.as_ref().unwrap()).unwrap();
                        for g in f - 4..f {
                            frame(&mut pw, g);
                        }
                    }
                    let (by_body, by_group) = (pw.resting_bodies_share(), pw.resting_share().unwrap());
                    assert!(by_body >= by_group, "f {f}: the by-body share bounds the group share");
                    let (kf, counts) = pw.save_keyframe_gated(prev.as_ref(), GROUPED_MIN_RESTING, gate).unwrap();
                    let is_grouped = matches!(kf, Keyframe::Grouped(_));
                    if prev.is_some() && by_body < GROUPED_MIN_RESTING {
                        skipped += 1;
                    } else if prev.is_some() && !is_grouped {
                        grouped_whole += 1;
                    }
                    kinds.push((f, is_grouped, counts.shared, counts.groups));
                    prev = Some(kf);
                }
                frame(&mut pw, f);
            }
            (kinds, skipped, grouped_whole)
        };
        let (on, skipped, grouped_whole) = run(true);
        let (off, ..) = run(false);
        assert_eq!(on, off, "the gate changes no key's kind or counts");
        let grouped = on.iter().filter(|k| k.1).count();
        eprintln!(
            "GATE keys {} grouped {grouped} gate-skipped {skipped} whole after grouping {grouped_whole}",
            on.len()
        );
        assert!(grouped > 0 && skipped > 0, "a mixed run: grouped keys, and keys the gate sends whole");
    }
}
