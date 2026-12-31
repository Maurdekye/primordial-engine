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
//! The groups are kept in a map whose copies share what they have in common ([`Groups`]), and so is the marks' reference.
//! So a save, a restore and the search for what changed cost the groups that changed and the bodies awake, and nothing
//! for those that rest, however many there are (Isolation Invariance).
//!
//! Local: nothing here is in an image or a hash, and it changes no result.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use box3d_rust::body::{destroy_body, make_body_id};
use box3d_rust::group::{GroupBody, insert_static, save_static, static_joints};
use box3d_rust::solver_set::{AWAKE_SET, DISABLED_SET, FIRST_SLEEPING_SET, STATIC_SET, set_slept_at, sets_slept_since};

use pe_core::Hash;
use pe_core::idmap::{self, ArcRow, IdMap};
use pe_core::ids::ObjectId;

use crate::error::PhysicsError;
use crate::group::BodyGroup;
use crate::groups_digest::{Digest, GroupDigest, LastTree, PhysicsTree, SharedDigest, digests_of_group, static_digest};
use crate::image::{RegistrySnapshot, WorldImage};
use crate::saved_rows::{BodyRow, row_of_static, rows_of_group};
use crate::world::{ANCHOR, PhysicsWorld};

mod loading;
mod part;
pub use loading::PutIn;
pub use part::PartError;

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

/// What the write marks are relative to ([module docs](self)): the groups' images when their members' marks were last
/// taken, and the world's step then. Local.
#[derive(Clone, Debug, Default)]
pub(crate) struct MarksRef {
    groups: Groups,
    /// The static bodies then; `None` where that isn't known.
    statics: Option<Statics>,
    /// The step of every group `steps` doesn't name.
    step: u64,
    /// The groups whose marks were taken at another step (a partial save's), by least member.
    steps: BTreeMap<ObjectId, u64>,
    /// Debug builds: the groups the world holds in other slots than their images', since a restore by groups put them
    /// back. Empty in others: only their checks ask.
    moved: BTreeSet<ObjectId>,
}

impl MarksRef {
    pub(crate) fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// The group keyed `least` and the step its marks were taken at.
    fn get(&self, least: ObjectId) -> Option<(&Arc<SavedGroup>, u64)> {
        Some((self.groups.get(&least)?, self.steps.get(&least).copied().unwrap_or(self.step)))
    }

    /// The oldest step a group's marks may have been taken at.
    fn oldest(&self) -> u64 {
        self.steps.values().copied().fold(self.step, u64::min)
    }

    /// Debug builds: whether the world may hold the group keyed `least` in other slots than its image's.
    #[cfg(debug_assertions)]
    fn in_other_slots(&self, least: ObjectId) -> bool {
        self.groups.get(&least).is_none() || self.moved.contains(&least)
    }

    /// Debug builds: which of `groups` are held in other slots, once they are the reference: those shared from here that
    /// were. Empty in others.
    fn still_moved(&self, groups: &Groups) -> BTreeSet<ObjectId> {
        if !cfg!(debug_assertions) {
            return BTreeSet::new();
        }
        let same =
            |l: &&ObjectId| matches!((self.groups.get(l), groups.get(l)), (Some(a), Some(b)) if Arc::ptr_eq(a, b));
        self.moved.iter().filter(same).copied().collect()
    }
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
    pub(crate) refs: MarksRef,
    /// By solver set index.
    pub(crate) slept: Vec<u64>,
}

impl std::fmt::Debug for Marks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Marks {{ written: {}, refs: {}, sets: {} }}",
            self.written.ids.len(),
            self.refs.groups.len(),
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
    /// Its image's size ([`BodyGroup::bytes`]).
    bytes: usize,
    /// Its digests, made when first asked for ([`Self::digests`]).
    digests: OnceLock<Vec<GroupDigest>>,
    /// Its members' rows, in id order, made when first asked for ([`Self::rows`]).
    rows: OnceLock<Vec<(ObjectId, BodyRow)>>,
    group: BodyGroup,
}

impl SavedStatic {
    /// Its digest as the static body `name`, made when first asked for and kept, as [`SavedGroup::digests`].
    pub(crate) fn digest(&self, name: ObjectId) -> Hash {
        *self.digest.get_or_init(|| static_digest(&box3d_rust::id_free::encode_static(&self.body, name.to_u128())))
    }
}

impl SavedGroup {
    /// The digests of the groups its members are in ([`PhysicsWorld::group_digests`]: islands, or bodies in none), by key.
    /// Made from its image when first asked for, on whichever thread asks, and kept with it: a group saved states share is
    /// hashed once, and no mark says whether the digest still holds.
    pub fn digests(&self) -> &[GroupDigest] {
        self.digests.get_or_init(|| digests_of_group(&self.group))
    }

    /// What a root says of each member ([`GroupedImage::body_rows_since`]), in id order.
    pub(crate) fn rows(&self) -> &[(ObjectId, BodyRow)] {
        self.rows.get_or_init(|| {
            let mut rows: Vec<_> = self.group.objects.iter().copied().zip(rows_of_group(&self.group)).collect();
            rows.sort_unstable_by_key(|r| r.0);
            rows
        })
    }

    /// Whether any member goes on as soon as time runs for it: it was awake, or stood still ([`PhysicsWorld::stand_where`]), which counts as [`Self::asleep`]. By whether it has a state of motion at all, not by how fast it
    /// was: what was made in the air where nobody is has one with a speed of zero, and what fell asleep has none.
    pub fn goes_on(&self) -> bool {
        self.group.image.bodies.iter().any(|b| b.state.is_some())
    }

    /// The group's image.
    pub fn group(&self) -> &BodyGroup {
        &self.group
    }
}

/// What some groups add up to ([`Groups`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GroupSum {
    pub bodies: usize,
    /// Bodies of groups not wholly asleep.
    pub awake: usize,
    /// The images' bytes, each counted in full though other keyframes may share it.
    pub bytes: usize,
    /// Groups saved with a moved mark.
    marked: usize,
}

impl idmap::Sum for GroupSum {
    fn add(self, o: GroupSum) -> GroupSum {
        GroupSum {
            bodies: self.bodies + o.bodies,
            awake: self.awake + o.awake,
            bytes: self.bytes + o.bytes,
            marked: self.marked + o.marked,
        }
    }
}

/// A group in an [`IdMap`]: the same only if it is the very same image.
impl ArcRow for SavedGroup {
    type Sum = GroupSum;

    fn sum(&self) -> GroupSum {
        let bodies = self.members.len();
        let awake = if self.asleep { 0 } else { bodies };
        GroupSum { bodies, awake, bytes: self.bytes, marked: usize::from(self.marked) }
    }
}

/// Saved groups by their least member, read as that map, and the group of each member. A copy shares everything with the
/// one it was made from, and a change costs what it changes.
#[derive(Clone, Debug, Default)]
pub struct Groups {
    map: IdMap<Arc<SavedGroup>>,
    /// Each member's group, by the group's least member.
    least: IdMap<ObjectId>,
}

impl std::ops::Deref for Groups {
    type Target = IdMap<Arc<SavedGroup>>;
    fn deref(&self) -> &IdMap<Arc<SavedGroup>> {
        &self.map
    }
}

impl<'a> IntoIterator for &'a Groups {
    type Item = (&'a ObjectId, &'a Arc<SavedGroup>);
    type IntoIter = <&'a IdMap<Arc<SavedGroup>> as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}

impl FromIterator<Arc<SavedGroup>> for Groups {
    fn from_iter<I: IntoIterator<Item = Arc<SavedGroup>>>(groups: I) -> Groups {
        let map: IdMap<_> = groups.into_iter().map(|g| (g.members[0], g)).collect();
        let least = map.iter().flat_map(|(&l, g)| g.members.iter().map(move |&m| (m, l))).collect();
        Groups { map, least }
    }
}

impl Groups {
    /// The least member of the group holding `id`.
    fn least_of(&self, id: ObjectId) -> Option<ObjectId> {
        self.least.get(&id).copied()
    }

    /// The first `most` members of any group after `after` (from the first with `None`), in id order.
    pub(crate) fn members_after(&self, after: Option<ObjectId>, most: usize) -> Vec<ObjectId> {
        let from = after.map_or_else(|| self.least.iter(), |id| self.least.iter_after(id));
        from.take(most).map(|(&id, _)| id).collect()
    }

    /// A member's row ([`SavedGroup::rows`]).
    pub(crate) fn row_of(&self, id: ObjectId) -> Option<BodyRow> {
        let rows = self.map.get(&self.least_of(id)?)?.rows();
        Some(rows[rows.binary_search_by_key(&id, |r| r.0).ok()?].1)
    }

    /// The digest `id` keys ([`SavedGroup::digests`]); `None` if it keys none.
    pub(crate) fn digest_at(&self, id: ObjectId) -> Option<Hash> {
        let digests = self.map.get(&self.least_of(id)?)?.digests();
        let at = digests.binary_search_by_key(&id, |d| d.key).ok()?;
        Some(Hash(digests[at].hash))
    }

    /// The groups keyed by `gone` go and `new` come in their place. No member of `new` may be in a group that stays.
    /// Nothing is copied where a group or a member's group stays as it was, so what comes out shares that with the maps
    /// it was made from.
    fn replace(&mut self, gone: &BTreeSet<ObjectId>, new: Vec<Arc<SavedGroup>>) {
        let keys: BTreeSet<ObjectId> = new.iter().map(|g| g.members[0]).collect();
        let mut before: Vec<Arc<SavedGroup>> = Vec::with_capacity(gone.len());
        for l in gone {
            before.extend(if keys.contains(l) { self.map.get(l).cloned() } else { self.map.remove(l) });
        }
        for g in new {
            let l = g.members[0];
            for &m in &g.members {
                debug_assert!(
                    self.least_of(m).is_none_or(|was| gone.contains(&was) || keys.contains(&was)),
                    "a member of a new group is in one that stays"
                );
                if self.least_of(m) != Some(l) {
                    self.least.insert(m, l);
                }
            }
            if self.map.get(&l).is_none_or(|was| !Arc::ptr_eq(was, &g)) {
                self.map.insert(l, g);
            }
        }
        // Members in no group any more.
        for m in before.iter().flat_map(|g| &g.members) {
            let held =
                self.least_of(*m).and_then(|l| self.map.get(&l)).is_some_and(|g| g.members.binary_search(m).is_ok());
            if !held {
                self.least.remove(m);
            }
        }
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

/// The static bodies of a saved state by object ([`ANCHOR`] for the anchor), shared as [`Groups`] are.
pub(crate) type Statics = IdMap<Arc<SavedStatic>>;

/// One static body as a grouped image holds it: with its shapes, and nothing of what touches it.
#[derive(Debug)]
pub(crate) struct SavedStatic {
    /// Whether one of its shapes carried the broad phase's moved mark then: it was added after the last step, and the next
    /// clears the mark and finds its pairs. Such an image is never taken for the body's state later.
    marked: bool,
    /// Its digest, made when first asked for ([`Self::digest`]).
    digest: OnceLock<Hash>,
    row: OnceLock<BodyRow>,
    /// The hash of what physics built of it ([`crate::piles`]).
    built: OnceLock<u64>,
    body: GroupBody,
}

impl SavedStatic {
    /// What a root says of it.
    pub(crate) fn row(&self, id: ObjectId) -> BodyRow {
        *self.row.get_or_init(|| row_of_static(id, &self.body))
    }

    /// The hash of what physics built of it, for the rows of the piles on it.
    pub(crate) fn built(&self) -> u64 {
        *self.built.get_or_init(|| crate::piles::built(&self.body, true))
    }
}

/// How many statics carried a moved mark.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StaticSum(usize);

impl idmap::Sum for StaticSum {
    fn add(self, o: StaticSum) -> StaticSum {
        StaticSum(self.0 + o.0)
    }
}

impl ArcRow for SavedStatic {
    type Sum = StaticSum;
    fn sum(&self) -> StaticSum {
        StaticSum(usize::from(self.marked))
    }
}

/// What the last restore of a keyframe did with its moving bodies ([`PhysicsWorld::last_restore`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestoreCounts {
    /// Bodies put back from the keyframe.
    pub put_back: usize,
    /// Bodies left where they were: their groups rested, untouched, since the keyframe.
    pub left: usize,
}

/// What [`PhysicsWorld::check_resting`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestingCheck {
    /// Bodies compared.
    pub compared: usize,
    /// Those whose kept image isn't the live state.
    pub wrong: Vec<ObjectId>,
    /// Where to go on; `None` at the end of the round.
    pub next: Option<ObjectId>,
    /// Grouped saves refused since the last check because they missed a body or held one twice: a fault, though what
    /// [`PhysicsWorld::save_keyframe`] saved instead was whole and right.
    pub refused_saves: u32,
    /// Entries of the saved states' hash trees compared since the last check with the groups and static bodies they stand
    /// for ([`GroupedImage::physics_tree`]), and those that were wrong: a fault too, though the hash given out then was right
    /// already. From then on each tree is made anew.
    pub leaves: usize,
    pub wrong_leaves: usize,
}

/// A keyframe's moving bodies by group (E10), each group's image shared with the previous keyframe's where the group
/// can't have changed since ([module docs](self)), and its static bodies, shared the same way. It is the whole state: it goes
/// back into any world of the same settings, one with other statics or none included.
#[derive(Clone, Debug, Default)]
pub struct GroupedImage {
    /// The world's `step_index` when it was saved.
    pub step: u64,
    /// The world's static bodies' generation then: equal generations mean equal statics, and a restore takes it back.
    pub statics_gen: u64,
    /// Box3D's `inv_h` and `inv_dt` then: the last step's substep and step rates (0 before any step), which the id-free
    /// hash holds (box3d-fork `id_free`'s World class). A restore puts them back with the step, since the world it goes
    /// into may have stepped at another rate since, or not at all (@neon-reviewer's High on L4).
    pub inv_h: f32,
    pub inv_dt: f32,
    /// Which of Box3D's two end-event buffers was next then, which the id-free hash holds.
    end_events: i32,
    /// The bodies' generation then ([`PhysicsWorld::bodies_gen`]), for [`PhysicsWorld::changed_from`]. Never hashed.
    bodies_gen: u64,
    /// Every static body.
    statics: Statics,
    /// Each group by its least member.
    pub groups: Groups,
    /// The coupling log as it was when the keyframe was saved, when on (L4's (a); [`crate::CouplingState`]): a
    /// restore of the keyframe puts it back. Not in any digest or hash.
    pub couplings: Option<Arc<crate::coupling::CouplingState>>,
    /// The lists of whom each object waits for, when on ([`crate::Wait`]). Not in any digest or hash.
    pub(crate) waits: Option<crate::waits::WaitState>,
    /// The world's own record for the hash of the whole ([`Self::physics_hash`]). `None` off the canonical rules.
    world: Option<Vec<u8>>,
    /// Where the last hash tree of this world's saved states is kept ([`Self::physics_tree`]).
    last_tree: LastTree,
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
    /// The physics hash of the state it holds, as a tree, from the image alone: on any thread, with no world and nothing
    /// restored. It starts from the last one made of any of this world's states, so it costs the groups and statics that
    /// differ between the two. `None` off the canonical rules. Of an image that holds only some of the world's groups
    /// ([`PhysicsWorld::save_grouped_of`]) it isn't the world's: not checked.
    pub fn physics_tree(&self) -> Option<PhysicsTree> {
        Some(PhysicsTree::of(self.world.clone()?, &self.statics, &self.groups, &self.last_tree))
    }

    /// [`Self::physics_tree`] with every node made anew, for a check that the kept ones are right. (Each group's digest is
    /// still the one kept with it.)
    pub fn physics_tree_anew(&self) -> Option<PhysicsTree> {
        Some(PhysicsTree::made(self.world.as_ref()?, &self.statics, &self.groups, None))
    }

    pub(crate) fn statics(&self) -> &Statics {
        &self.statics
    }

    /// [`PhysicsWorld::physics_hash`] of the state it holds: [`Self::physics_tree`]'s.
    pub fn physics_hash(&self) -> Option<Digest> {
        self.physics_tree().map(|t| t.hash())
    }

    /// [`PhysicsWorld::physics_hash_and_groups`] of the state it holds, as [`Self::physics_tree`]. The list goes over every
    /// group.
    pub fn physics_hash_and_groups(&self) -> Option<(Digest, SharedDigest, Vec<GroupDigest>)> {
        let tree = self.physics_tree()?;
        let mut groups: Vec<GroupDigest> = self.groups.values().flat_map(|g| g.digests().iter().cloned()).collect();
        groups.sort_unstable_by_key(|g| g.key);
        Some((tree.hash(), tree.shared(), groups))
    }

    /// The group holding `id`, if any.
    pub fn group_of(&self, id: ObjectId) -> Option<&Arc<SavedGroup>> {
        self.groups.get(&self.groups.least_of(id)?)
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
        // `rest`'s own map with the reach's groups in place of its: what the two histories share stays shared, and the cost
        // is the reach's.
        let gone: BTreeSet<ObjectId> = held.iter().filter_map(|&m| rest.groups.least_of(m)).collect();
        if let Some(&least) = gone.iter().find(|l| !rest.groups[*l].members.iter().all(|m| held.contains(m))) {
            return Err(PhysicsError::ReachNotClosed(least));
        }
        let mut groups = rest.groups.clone();
        groups.replace(&gone, image.groups.values().cloned().collect());
        Ok(GroupedImage {
            step: image.step,
            statics_gen: image.statics_gen,
            inv_h: image.inv_h,
            inv_dt: image.inv_dt,
            end_events: image.end_events,
            bodies_gen: image.bodies_gen,
            statics: image.statics.clone(),
            groups,
            couplings: None,
            waits: both_waits(rest.waits.as_ref(), held.iter(), image.waits.as_ref()),
            world: image.world.clone(),
            last_tree: rest.last_tree.clone(),
        })
    }
}

/// `a`'s lists with `gone`'s taken out and `b`'s put in. `None` where neither has any switched on.
fn both_waits<'a>(
    a: Option<&crate::waits::WaitState>,
    gone: impl Iterator<Item = &'a ObjectId>,
    b: Option<&crate::waits::WaitState>,
) -> Option<crate::waits::WaitState> {
    if a.is_none() && b.is_none() {
        return None;
    }
    Some(a.cloned().unwrap_or_default().replaced(gone, &b.cloned().unwrap_or_default()))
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

    /// Every static body now, from the marks' reference with what `written` says was added or removed since. Those with a
    /// moved mark then are saved afresh. All of them where the reference doesn't know them. Refused with a joint between
    /// two statics, which no such image holds.
    fn statics_now(&self, written: &Written) -> Result<Statics, PhysicsError> {
        if static_joints(&self.world) > 0 {
            return Err(PhysicsError::InvalidValue("a joint between two statics"));
        }
        let save = |b: i32| -> Result<Arc<SavedStatic>, PhysicsError> {
            let body =
                save_static(&self.world, b).map_err(|_| PhysicsError::InvalidValue("a static can't be saved"))?;
            let marked = body.shapes.iter().any(|s| s.moved);
            Ok(Arc::new(SavedStatic {
                marked,
                digest: OnceLock::new(),
                row: OnceLock::new(),
                built: OnceLock::new(),
                body,
            }))
        };
        let Some(was) = self.marks_ref.statics.as_ref().filter(|_| !written.all) else {
            let sims = &self.world.solver_sets[STATIC_SET as usize].body_sims;
            return (sims.iter())
                .map(|s| {
                    let name =
                        self.static_name(s.body_id).ok_or(PhysicsError::InvalidValue("an unbound static body"))?;
                    Ok::<_, PhysicsError>((name, save(s.body_id)?))
                })
                .collect();
        };
        let mut now = was.clone();
        for name in self.statics_touched(was, written) {
            match self.static_body(name) {
                Some(b) => now.insert(name, save(b)?),
                None => now.remove(&name),
            };
        }
        Ok(now)
    }

    /// The statics, by name, that may not be as `was` (the marks' reference) has them: written since, or saved with a mark.
    fn statics_touched(&self, was: &Statics, written: &Written) -> BTreeSet<ObjectId> {
        // A body the reference has in a group was moving then, so only one that is new since is looked up among the statics:
        // every moving body is written at every step it is held or pushed, and that mustn't cost more with more walls.
        let moved = |id: ObjectId| self.marks_ref.groups.least_of(id).is_some();
        let is = |id: &ObjectId| self.static_body(*id).is_some() || (!moved(*id) && was.contains_key(id));
        let mut out: BTreeSet<ObjectId> = written.ids.iter().copied().filter(is).collect();
        out.extend((self.anchor.is_some() != was.contains_key(&ANCHOR)).then_some(ANCHOR));
        was.visit_if(|s| s.0 > 0, |id, _| out.extend([id]));
        out
    }

    /// The statics, by name, that may not be as `image` has them; all of either where the marks' reference doesn't know
    /// them.
    fn statics_changed(&self, image: &GroupedImage) -> BTreeSet<ObjectId> {
        match self.marks_ref.statics.as_ref().filter(|_| !self.written.all) {
            Some(was) => {
                let mut out = self.statics_touched(was, &self.written);
                was.diff(&image.statics, |id, _, _| out.extend([id]));
                image.statics.visit_if(|s| s.0 > 0, |id, _| out.extend([id]));
                out
            }
            None => {
                let sims = &self.world.solver_sets[STATIC_SET as usize].body_sims;
                let live = sims.iter().filter_map(|s| self.static_name(s.body_id));
                live.chain(image.statics.keys().copied()).collect()
            }
        }
    }

    /// Puts the statics `names` as `image` has them: those there now go, and `image`'s come. Every moving body that touches
    /// one now has been taken out.
    fn put_statics_back(&mut self, names: &BTreeSet<ObjectId>, image: &GroupedImage) -> Result<(), PhysicsError> {
        for &name in names {
            let Some(b) = self.static_body(name) else { continue };
            debug_assert!(self.touching(b).is_empty(), "a body on static {name:?} stayed");
            if name == ANCHOR {
                let id = make_body_id(&self.world, b);
                destroy_body(&mut self.world, id);
                self.anchor = None;
            } else {
                self.remove_quietly(name)?;
            }
        }
        for &name in names {
            let Some(saved) = image.statics.get(&name) else { continue };
            self.put_static(name, saved)?;
        }
        Ok(())
    }

    /// Puts the static body `name` in as `saved` has it. It marks nothing written.
    fn put_static(&mut self, name: ObjectId, saved: &SavedStatic) -> Result<(), PhysicsError> {
        let b = insert_static(&mut self.world, &saved.body);
        let id = make_body_id(&self.world, b);
        if name == ANCHOR {
            self.anchor = Some(id);
        } else {
            self.bodies.insert(name, id);
            self.objects.insert(id.index1, name);
            self.bodies_changed(&[name]);
            self.key_added(name, id);
        }
        Ok(())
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
        let kept = prev.groups.sum().bodies - regrouped;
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
        let mut saved = self.save_groups_inner(groups, written, prev);
        // Each body once, moving or static, whatever was kept of the state before (@engine-architect).
        if every && let Ok((image, _)) = &saved {
            let held = image.groups.sum().bodies + image.statics.len();
            let bound = self.bodies.len() + usize::from(self.anchor.is_some());
            debug_assert_eq!(held, bound, "a saved state misses a body or holds one twice");
            if held != bound {
                self.refused_saves += 1;
                saved = Err(PhysicsError::InvalidValue("a saved state that misses a body or holds one twice"));
            }
        }
        match &saved {
            Ok((image, _)) => {
                let step = image.step;
                // A group shared from a restore's reference is still held in other slots than its image's.
                let moved = self.marks_ref.still_moved(&image.groups);
                if every {
                    let (groups, statics) = (image.groups.clone(), Some(image.statics.clone()));
                    self.marks_ref = MarksRef { groups, statics, step, steps: BTreeMap::new(), moved };
                } else {
                    // A partial save (a masked replay's reach) took the marks of every member it saved, so a
                    // reference whose group holds any of them no longer has their writes since it: it goes, wherever
                    // it is keyed (a group split or merged since included; @engine-architect's C1 on ring-marks).
                    let refs = &mut self.marks_ref;
                    let made: Vec<Arc<SavedGroup>> = image.groups.values().cloned().collect();
                    let gone: BTreeSet<ObjectId> =
                        made.iter().flat_map(|g| &g.members).filter_map(|&m| refs.groups.least_of(m)).collect();
                    for l in &gone {
                        refs.steps.remove(l);
                        refs.moved.remove(l);
                    }
                    refs.steps.extend(made.iter().map(|g| (g.members[0], step)));
                    refs.moved.extend(moved);
                    if refs.is_empty() {
                        refs.step = step;
                    }
                    // One of them that was static at the reference is so no more, and its mark is taken with the rest. One
                    // the reference has in a group was moving then: it isn't looked up, so more walls cost nothing more.
                    if let Some(statics) = &mut refs.statics {
                        let was_moving = |m: ObjectId| refs.groups.least_of(m).is_some();
                        for id in made.iter().flat_map(|g| &g.members).filter(|&&m| written.has(m) && !was_moving(m)) {
                            statics.remove(id);
                        }
                    }
                    refs.groups.replace(&gone, made);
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
            end_events: self.world.end_event_array_index,
            bodies_gen: self.bodies_gen,
            statics: self.statics_now(written)?,
            groups: Groups::default(),
            couplings: None,
            waits: self.waits.as_ref().map(|w| w.now.clone()),
            world: self.world_part(),
            last_tree: self.last_tree.clone(),
        };
        let mut counts = GroupedCounts::default();
        #[cfg(debug_assertions)]
        let mut slots_differ: Vec<ObjectId> = Vec::new();
        // The groups of `prev` that no change reached.
        if let (Some(gone), Some(p)) = (&regrouped.gone, prev) {
            let groups = p.groups.len() - gone.len();
            let kept = regrouped.moving - regrouped.groups.iter().map(Vec::len).sum::<usize>();
            (counts.groups, counts.shared) = (groups, groups);
            (counts.bodies, counts.shared_bodies) = (kept, kept);
            #[cfg(debug_assertions)]
            for (&l, g) in p.groups.iter().filter(|(l, _)| !gone.contains(*l)) {
                assert_eq!(
                    self.group_of(&[l], false)?.0,
                    g.members,
                    "a group kept from the keyframe before is still one"
                );
                assert!(g.asleep && !g.members.iter().any(|&m| written.has(m)), "it rested, unwritten");
                if !self.still_as_saved(g, self.marks_ref.in_other_slots(l))? {
                    slots_differ.push(l);
                }
            }
        }
        let mut made: Vec<Arc<SavedGroup>> = Vec::with_capacity(regrouped.groups.len());
        for members in regrouped.groups {
            let least = members[0];
            let old = prev.and_then(|p| p.groups.get(&least).filter(|g| g.members == members && g.asleep));
            // Only the image the marks are relative to can be shared: an older keyframe's misses the writes a later
            // save took (module docs).
            let reference = (self.marks_ref.get(least))
                .filter(|(r, _)| old.is_some_and(|g| Arc::ptr_eq(g, r)))
                .map(|(r, step)| (Arc::clone(r), step));
            let unwritten = !members.iter().any(|&m| written.has(m));
            let shared =
                reference.filter(|(g, step)| unwritten && !g.marked && self.slept_since(&members, Some(*step)));
            counts.groups += 1;
            counts.bodies += members.len();
            let saved = match shared {
                Some((g, _)) => {
                    counts.shared += 1;
                    counts.shared_bodies += members.len();
                    // A wrongly shared image is a silent wrong restore: debug builds and tests check every shared
                    // group against a fresh save of it (@engine-architect). After a restore by groups the world is
                    // the image's up to slots, which the content holds: such a group is checked by putting it back
                    // instead (`check_shared_up_to_ids`).
                    #[cfg(debug_assertions)]
                    if !self.still_as_saved(&g, self.marks_ref.in_other_slots(least))? {
                        slots_differ.push(least);
                    }
                    g
                }
                None => {
                    let asleep = self.slept_since(&members, None);
                    let group = self.save_group(&members)?;
                    let marked = group.any_moved();
                    Arc::new(SavedGroup {
                        members,
                        asleep,
                        marked,
                        bytes: group.bytes(),
                        digests: OnceLock::new(),
                        rows: OnceLock::new(),
                        group,
                    })
                }
            };
            made.push(saved);
        }
        // Made from the previous image's map, so that all they have in common is shared, and the next comparison passes over
        // it.
        let from = match (prev, regrouped.gone) {
            (Some(p), Some(gone)) => Some((p, gone)),
            // Every group is saved here: those that stayed as they are keep their place in the map.
            (Some(p), None) if made.len() * 2 > p.groups.len() => Some((p, p.groups.keys().copied().collect())),
            _ => None,
        };
        image.groups = match from {
            Some((p, gone)) => {
                let mut groups = p.groups.clone();
                groups.replace(&gone, made);
                groups
            }
            None => made.into_iter().collect(),
        };
        #[cfg(debug_assertions)]
        if !slots_differ.is_empty() {
            // A check that can't be made is a fault too: an error here would pass for a save this world refuses.
            self.check_shared_up_to_ids(&image, &slots_differ).expect("the shared groups can be checked");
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
    /// bodies are parked (a masked replay's save of the reach) or something stands still, where no whole image can be taken.
    #[cfg(debug_assertions)]
    fn check_shared_up_to_ids(&mut self, image: &GroupedImage, leasts: &[ObjectId]) -> Result<(), PhysicsError> {
        if self.not_parked().is_err() || self.none_stands().is_err() {
            return Ok(());
        }
        // The save first: it registers geometry no whole image has held yet.
        let whole = self.save_image()?;
        let snapshot = self.registry_snapshot();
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
        self.put_groups_back(&groups, &[], &BTreeSet::new(), image)?;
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
        // The parked bodies' groups keep a later step of their own.
        let parked: Vec<(ObjectId, u64)> = if self.world.park.is_some() {
            (self.marks_ref.groups.iter())
                .filter(|(_, g)| g.members.iter().any(|&m| self.is_parked(m)))
                .filter_map(|(&l, _)| Some((l, self.marks_ref.get(l)?.1)))
                .filter(|&(_, k)| k > step)
                .collect()
        } else {
            Vec::new()
        };
        let refs = &mut self.marks_ref;
        refs.step = refs.step.min(step);
        for k in refs.steps.values_mut() {
            *k = (*k).min(step);
        }
        refs.steps.extend(parked);
    }

    /// Replaces the bodies of `groups` bound now with the groups (in their order), removes `gone` (bodies bound now
    /// that the keyframe didn't have), and rolls the world back to `image`'s step ([`Self::back_to`]), every event list
    /// cleared, as a world rebuilt there would have none. Refused, with nothing changed, if a body coupled now to any
    /// of them is in neither.
    ///
    /// `statics` ([`Self::statics_changed`]) are put back in between. A partial restore gives none: the statics and their
    /// moved marks stay the world's, and one added since may still have its pairs to find. So a hash taken at a partially
    /// restored frame before the next step can differ on the Shape class from the state at the image's step (only while a
    /// static's mark is set: no step since it was added). The next step clears the marks.
    fn put_groups_back(
        &mut self,
        groups: &[&BodyGroup],
        gone: &[ObjectId],
        statics: &BTreeSet<ObjectId>,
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
        self.put_statics_back(statics, image)?;
        for g in groups {
            self.insert_group(g)?;
        }
        self.put_waits_of(&all, image.waits.as_ref());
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

    /// The world's step state at `image`'s step: the step counter ([`Self::step_back_to`]) and the last step's rates.
    ///
    /// What a grouped restore leaves of the world's records, field by field (@engine-architect's C1): every record the
    /// id-free hash holds outside the groups is restored here, constant under one statics generation, or masked.
    /// - World record: the settings (gravity, contact tuning, the enables and thresholds) are constant (pe-physics
    ///   calls no Box3D setter after building the world); `step_index` and the end-event index are restored
    ///   ([`Self::step_back_to`]); `inv_h` and `inv_dt` are restored; the split-island candidate is masked (engine
    ///   worlds run the canonical rules, which grouped images need anyway); `compound_shape_count` is constant (0: no
    ///   pe-physics geometry is a compound).
    /// - The statics' records: each one that may differ is put back as a body ([`Self::put_statics_back`]), its moved mark
    ///   with it; the others are the image's own.
    fn back_to(&mut self, image: &GroupedImage) {
        self.step_back_to(image.step);
        self.world.inv_h = image.inv_h;
        self.world.inv_dt = image.inv_dt;
        self.world.end_event_array_index = image.end_events;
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
        let statics = self.statics_changed(image);
        let moving = self.moving_bodies();
        self.remove_group(&moving)?;
        // The stamps below lean on this: no sleeping set holding bodies survives the remove (@engine-architect's L2).
        debug_assert!(
            self.world.solver_sets.iter().skip(FIRST_SLEEPING_SET as usize).all(|s| s.body_sims.is_empty()),
            "a sleeping set kept bodies across reassemble's remove"
        );
        self.put_statics_back(&statics, image)?;
        self.statics_gen = image.statics_gen;
        for g in image.groups.values() {
            self.insert_group(&g.group)?;
        }
        self.back_to(image);
        self.clear_events();
        self.marks_at(image, &image.groups.keys().copied().collect());
        self.put_waits(image.waits.as_ref());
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
        self.restored_gen = (image.bodies_gen, self.bodies_gen);
        let before = image.step.saturating_sub(1);
        let late: Vec<i32> = sets_slept_since(&self.world, before + 1).collect();
        for set in late {
            set_slept_at(&mut self.world, set, before);
        }
        self.written = Written::default();
        // Debug builds: a group left in place still sits in its own image's slots; one put back doesn't.
        let mut moved = BTreeSet::new();
        if cfg!(debug_assertions) {
            moved = self.marks_ref.still_moved(&image.groups);
            let stays = |l: &ObjectId, g: &Arc<SavedGroup>| {
                !put_back.contains(l) && self.marks_ref.groups.get(l).is_some_and(|r| Arc::ptr_eq(r, g))
            };
            moved.extend(image.groups.iter().filter(|(l, g)| !stays(l, g)).map(|(&l, _)| l));
        }
        let (groups, statics) = (image.groups.clone(), Some(image.statics.clone()));
        self.marks_ref = MarksRef { groups, statics, step: image.step, steps: BTreeMap::new(), moved };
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
    /// A static body is named only where `image` has it as a moving one (an edit fixed it since): its group there goes.
    ///
    /// Costs what it names, and what the two maps of groups don't share.
    pub(crate) fn changed_since(&self, image: &GroupedImage) -> Option<BTreeSet<ObjectId>> {
        if self.written.all || self.marks_ref.is_empty() {
            return None;
        }
        let mut changed: BTreeSet<ObjectId> = self.written.ids.clone();
        let refs = &self.marks_ref;
        refs.groups.diff(&image.groups, |_, a, b| {
            changed.extend([a, b].into_iter().flatten().flat_map(|g| g.members.iter().copied()));
        });
        refs.groups.visit_if(|s| s.marked > 0, |_, g| changed.extend(g.members.iter().copied()));
        for b in self.statics_changed(image).into_iter().filter_map(|name| self.static_body(name)) {
            changed.extend(self.touching(b));
        }
        for set in std::iter::once(AWAKE_SET).chain(sets_slept_since(&self.world, refs.oldest())) {
            let sims = &self.world.solver_sets[set as usize].body_sims;
            changed.extend(sims.iter().filter_map(|b| self.objects.get(&(b.body_id + 1)).copied()));
        }
        changed.retain(|&id| self.static_body(id).is_none() || image.groups.least_of(id).is_some());
        Some(changed)
    }

    /// The bodies whose state may differ from what it was at `key`, those removed since among them, and those that came and
    /// went again: every other body bound now is as it was then, and none but these was ever bound since without being so
    /// at `key`. `None` where that isn't known: `key` is whole, or of a world whose bodies this one's log doesn't follow
    /// ([`Self::bodies_added_since`]), bodies are parked, or the world is poisoned.
    /// `key` is any keyframe of this world's own line, not only the last.
    pub fn changed_from(&self, key: &Keyframe) -> Option<BTreeSet<ObjectId>> {
        let Keyframe::Grouped(image) = key else { return None };
        if self.usable().is_err() || self.not_parked().is_err() {
            return None;
        }
        let mut changed = self.changed_since(image)?;
        changed.extend(self.statics_changed(image).into_iter().filter(|id| *id != ANCHOR));
        // A restored image's generation is another world's, or one from before the restore.
        let (of, here) = self.restored_gen;
        let since = if image.bodies_gen == of { here } else { image.bodies_gen };
        changed.extend(self.bodies_added_since(since)?);
        Some(changed)
    }

    /// `seeds` closed to a fixpoint over `image`'s groups and this world's couplings: the groups of `image` it takes, by
    /// least member, and its bodies (some `image` or this world may not have).
    fn close_reach(
        &self,
        image: &GroupedImage,
        seeds: BTreeSet<ObjectId>,
    ) -> Result<(BTreeSet<ObjectId>, BTreeSet<ObjectId>), PhysicsError> {
        let mut reach = seeds;
        let mut leasts: BTreeSet<ObjectId> = BTreeSet::new();
        loop {
            let before = reach.len();
            for l in reach.iter().filter_map(|&m| image.groups.least_of(m)).collect::<Vec<_>>() {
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
        let bodies = image.groups.sum().bodies;
        // Every group left in place is as `image` has it (one a restore put back sits in other slots: not compared).
        #[cfg(debug_assertions)]
        for (l, g) in image.groups.iter().filter(|(l, _)| !leasts.contains(*l)) {
            self.still_as_saved(g, self.marks_ref.in_other_slots(*l))?;
        }
        let gone: Vec<ObjectId> = (reach.iter().copied())
            .filter(|&m| self.bodies.contains_key(&m) && image.groups.least_of(m).is_none())
            .collect();
        let groups: Vec<&BodyGroup> = leasts.iter().map(|l| &image.groups[l].group).collect();
        let put_back: usize = groups.iter().map(|g| g.objects.len()).sum();
        let statics = self.statics_changed(image);
        self.put_groups_back(&groups, &gone, &statics, image)?;
        self.statics_gen = image.statics_gen;
        // As if every moving body had been taken out: a body left in place keeps no ground report and no contact cap,
        // and the hand sync looks for stale bodies again.
        self.grounds.clear();
        self.contact_caps.clear();
        self.bodies_changed(&[]);
        self.marks_at(image, &leasts);
        self.put_waits(image.waits.as_ref());
        self.last_restore = RestoreCounts { put_back, left: bodies - put_back };
        Ok(true)
    }

    /// Compares up to `most` resting bodies the next save would leave as their kept images have them with the live world: the
    /// body, its shapes and how many contacts and joints it has, as the hash reads them. A write that marked nothing would
    /// go unnoticed otherwise, and the kept image, with its digest in the signed value, would stand for a state that isn't
    /// the world's. For a check that goes round during play, at a cost that follows neither the world nor its heaps: it
    /// looks at bodies after `after` in id order (from the first with `None`), at no more than four times `most`, and says
    /// where it stopped. If one differs, every body counts as written from here on, so that the next save is right again;
    /// the caller reports it. Nothing while bodies are parked.
    pub fn check_resting(&mut self, after: Option<ObjectId>, most: usize) -> Result<RestingCheck, PhysicsError> {
        self.usable()?;
        let refused_saves = std::mem::take(&mut self.refused_saves);
        let tree = self.last_tree.take_counts();
        let mut out =
            RestingCheck { refused_saves, leaves: tree.compared, wrong_leaves: tree.wrong, ..RestingCheck::default() };
        if self.not_parked().is_err() || self.written.all {
            return Ok(out);
        }
        let refs = &self.marks_ref;
        let members = &refs.groups.least;
        let walk = after.map_or_else(|| members.iter(), |id| members.iter_after(id));
        for (&id, &least) in walk.take(most.saturating_mul(4)) {
            if out.compared == most {
                break;
            }
            out.next = Some(id);
            let (g, step) = refs.get(least).expect("each member's group is there");
            let rests = !g.marked && !self.written.has(id) && self.slept_since(&[id], Some(step));
            // A body from outside its group beside it now: its record changed with a contact, and the save groups the two
            // together.
            let Some(b) = self.bodies.get(&id).map(|b| b.index1 - 1).filter(|_| rests) else { continue };
            if self.touching(b).iter().any(|o| self.static_body(*o).is_none() && g.members.binary_search(o).is_err()) {
                continue;
            }
            out.compared += 1;
            // One that differs is right all the same if another of its group doesn't rest any more: a body that rolled
            // past took its contact along, and the next save groups them all again (@engine-architect).
            let still = |m: &ObjectId| !self.written.has(*m) && self.slept_since(&[*m], Some(step));
            if !self.as_saved(id, b, &g.group)? && g.members.iter().all(still) {
                out.wrong.push(id);
            }
        }
        out.next = out.next.filter(|&at| members.iter_after(at).next().is_some());
        self.written.all |= !out.wrong.is_empty();
        Ok(out)
    }

    /// What the last restore of a grouped keyframe put back and what it left in place. For measuring and tests: local.
    pub fn last_restore(&self) -> RestoreCounts {
        self.last_restore
    }

    /// The share of the bodies that are static, or in groups whose members are all asleep, and unwritten: those a grouped
    /// keyframe shares now, or saves now and shares from the next keyframe on (an investment). The statics count, since a
    /// whole keyframe copies every wall whoever is awake (@engine-architect). [`Self::save_keyframe`]'s predictor. A group is
    /// closed under the couplings, non-touching contacts included, so a pile whose islands sleep apart but whose bodies
    /// still overlap a moving one counts as moving (the 850-ball pit, settling).
    pub fn resting_share(&self) -> Result<f64, PhysicsError> {
        let moving = self.moving_bodies();
        let groups = self.groups_of(&moving)?;
        Ok(self.regrouped_share(&Regrouped { groups, gone: None, moving: moving.len() }))
    }

    /// How many static bodies there are, and how many of them nothing wrote.
    fn resting_statics(&self) -> (usize, usize) {
        let all = self.world.solver_sets[STATIC_SET as usize].body_sims.len();
        let written = self.written.ids.iter().filter(|&&id| self.static_body(id).is_some()).count();
        (all, if self.written.all { 0 } else { all - written })
    }

    /// The share of the bodies that are static or asleep, and unwritten, by body: O(bodies), no grouping. Every
    /// body of a group wholly asleep and unwritten is one, so it bounds [`Self::resting_share`] from above: below
    /// `min_resting` the keyframe is whole without grouping (@engine-architect's gate after @physics-2's run: the
    /// grouping pass cost about 0.46 ms a frame in swat*4, all of it to conclude "whole").
    fn resting_bodies_share(&self) -> f64 {
        // Counted from the bodies that don't rest when every Box3D body is a bound one (or the anchor, a static), so that
        // it costs nothing for those that do.
        let held = |set: i32| self.world.solver_sets[set as usize].body_sims.len();
        let (statics, still) = self.resting_statics();
        let share = |moving: usize, resting: usize| match moving + statics {
            0 => 1.0,
            all => (resting + still) as f64 / all as f64,
        };
        let all = self.world.body_id_pool.id_count() as usize;
        if all == self.bodies.len() + usize::from(self.anchor.is_some()) && !self.written.all {
            let moving = all - statics;
            let asleep = |set: i32| set >= FIRST_SLEEPING_SET;
            let written = (self.written.ids.iter().filter_map(|id| self.bodies.get(id)))
                .filter(|b| asleep(self.world.bodies[(b.index1 - 1) as usize].set_index))
                .count();
            let resting = moving - held(AWAKE_SET) - held(DISABLED_SET);
            return share(moving, resting - written);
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
        share(moving, resting)
    }

    /// [`Self::resting_share`], from the groups found for a save: one kept from the keyframe before rests, unwritten.
    fn regrouped_share(&self, r: &Regrouped) -> f64 {
        let kept = r.moving - r.groups.iter().map(Vec::len).sum::<usize>();
        let (statics, still) = self.resting_statics();
        match r.moving + statics {
            0 => 1.0,
            all => (kept + self.resting_in(&r.groups) + still) as f64 / all as f64,
        }
    }

    /// How many bodies are in those of `groups` that rest whole and unwritten.
    fn resting_in(&self, groups: &[Vec<ObjectId>]) -> usize {
        groups
            .iter()
            .filter(|members| self.slept_since(members, None) && !members.iter().any(|&m| self.written.has(m)))
            .map(Vec::len)
            .sum()
    }

    /// A keyframe (E10): grouped while at least `min_resting` of the bodies are static or in groups wholly asleep, and
    /// unwritten ([`Self::resting_share`]), sharing each such group with `prev` where `prev` holds the image its marks
    /// are relative to, and saving it afresh otherwise, to be shared from the next keyframe on; otherwise the whole
    /// image. Decided before saving, never by saving both. So a keyframe that could reuse nothing now or next time
    /// is whole, and after a whole one (a whole restore included) the next is grouped as soon as enough groups rest.
    ///
    /// The first keyframe (no `prev`) is whole.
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
        // No whole image holds what stands still.
        if self.none_stands().is_err() {
            return self.save_by_group(prev);
        }
        if prev.is_some() && (!gate || self.resting_bodies_share() >= min_resting) {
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
    /// [`Self::restore_image`]; a grouped one by its groups and statics, those that may differ or all of them
    /// ([`Self::reassemble`]). If that fails halfway the world is neither state (`Err`; the caller counts a fault, as for
    /// any failed restore).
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
                if self.reassemble_changed(g)? {
                    Ok(())
                } else {
                    self.reassemble(g)
                }
            }
        }
    }

    /// A new world at `keyframe` ([`Self::from_image_with`] for a whole one, which alone needs `snapshot`): a grouped one's
    /// statics and groups put into an empty world (a re-run's copy seeded from the ring, L3).
    pub fn from_keyframe_with(
        config: crate::PhysicsConfig,
        keyframe: &Keyframe,
        snapshot: &RegistrySnapshot,
    ) -> Result<PhysicsWorld, PhysicsError> {
        match keyframe {
            Keyframe::Whole { image, .. } => PhysicsWorld::from_image_with(config, image, snapshot),
            Keyframe::Grouped(g) => {
                let mut world = PhysicsWorld::empty_with(config, snapshot)?;
                world.reassemble(g)?;
                // Its states share their groups with `g`'s, so their hash trees go on from the last one of those.
                world.last_tree = g.last_tree.clone();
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
        let (awake, awake_reached) = reach_shares(image, &leasts);
        let groups: Vec<&BodyGroup> = leasts.iter().map(|l| &image.groups[l].group).collect();
        let gone: Vec<ObjectId> = (reach.iter().copied())
            .filter(|&m| self.bodies.contains_key(&m) && image.groups.least_of(m).is_none())
            .collect();
        self.put_groups_back(&groups, &gone, &BTreeSet::new(), image)?;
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
    let awake = image.groups.sum().awake;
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
        let asked: BTreeSet<ObjectId> = ids.iter().copied().collect();
        let leasts: BTreeSet<ObjectId> = ids.iter().filter_map(|&id| g.groups.least_of(id)).collect();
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

    /// How many bodies were awake, in a grouped keyframe; `None` in a whole one.
    pub fn awake(&self) -> Option<usize> {
        match self {
            Keyframe::Grouped(g) => Some(g.groups.sum().awake),
            Keyframe::Whole { .. } => None,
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

    /// Its bytes for the ring's caps: a whole image's serialized bytes, or the sum of a grouped one's group images,
    /// each counted in full though it may be shared with other keyframes (so the sum over a ring is an upper bound). Its
    /// statics aren't counted: every keyframe shares them.
    pub fn bytes(&self) -> usize {
        match self {
            Keyframe::Grouped(g) => g.groups.sum().bytes,
            Keyframe::Whole { image, .. } => image.world_bytes().len(),
        }
    }

    /// About how many of them no other keyframe shares: those of the bodies that were awake. All of a whole image's.
    pub fn awake_bytes(&self) -> usize {
        match self {
            Keyframe::Grouped(g) => {
                let all = g.groups.sum();
                all.bytes / all.bodies.max(1) * all.awake
            }
            Keyframe::Whole { .. } => self.bytes(),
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
    /// waking or re-stamping (a closed save and `park_except` both refuse it), so the reference is planted by hand: one
    /// group of all three, on the image of the stack {b, c}.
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
        let (members, group) = (vec![a, b, c], stack.group.clone());
        let planted = SavedGroup {
            members,
            asleep: true,
            marked: false,
            bytes: 0,
            digests: OnceLock::new(),
            rows: OnceLock::new(),
            group,
        };
        pw.marks_ref.groups = std::iter::once(Arc::new(planted)).collect();

        let mut pose = pw.pose(b).unwrap();
        pose.position[0] += 0.001;
        pw.set_pose(b, pose).unwrap();
        assert!(!pw.is_awake(b).unwrap(), "the pose set left b asleep");
        let written = pw.take_marks();
        let (reach, _) = pw
            .save_groups(Regrouped { groups: vec![vec![b, c]], gone: None, moving: 2 }, &written, Some(&prev), false)
            .unwrap();
        assert!(!Arc::ptr_eq(reach.groups.get(&b).unwrap(), &stack), "b's write: the stack saved afresh");
        assert!(pw.marks_ref.get(a).is_none(), "the reference keyed a, whose group held b, went");
        assert!(pw.marks_ref.groups.least_of(a).is_none(), "and a is in none");
        assert!(pw.marks_ref.get(b).is_some_and(|(g, _)| Arc::ptr_eq(g, reach.groups.get(&b).unwrap())));
    }

    /// A write that marks nothing: the next save shares the group's old image, whose digest no longer is the world's. The
    /// rolling check finds it, wherever the round stands, and the save after it is right.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "debug builds panic at the save already; run it with --release")]
    fn the_rolling_check_finds_a_write_that_marked_nothing() {
        let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        let ground = ShapeDesc::new(Geometry::Box { half_extents: [90.0, 1.0, 90.0] });
        pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(ground))
            .unwrap();
        let oid = |n: u32| ObjectId::from_u128(u128::from(1000 + n));
        for n in 0..40u32 {
            let cube = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(1.0);
            let at = [f64::from(n % 8) * 3.0, 0.4, f64::from(n / 8) * 3.0];
            pw.add_body(oid(n), &BodyDesc::new(BodyKind::Dynamic, at).with_shape(cube)).unwrap();
        }
        for _ in 0..120 {
            pw.step(1.0 / 60.0).unwrap();
        }
        let (first, _) = pw.save_grouped(None).unwrap();
        let round = |pw: &mut PhysicsWorld| {
            let (mut at, mut compared, mut wrong) = (None, 0, Vec::new());
            loop {
                let c = pw.check_resting(at, 6).unwrap();
                assert!(c.compared <= 6);
                compared += c.compared;
                wrong.extend(c.wrong);
                at = c.next;
                if at.is_none() || pw.written.all {
                    return (compared, wrong);
                }
            }
        };
        assert_eq!(round(&mut pw), (40, vec![]), "each resting body once in a round");
        pw.push(oid(3), crate::Push::Impulse([0.0, 1.0, 0.0])).unwrap();
        pw.step(1.0 / 60.0).unwrap();
        assert_eq!(round(&mut pw), (39, vec![]), "the one that moves is no kept image's");

        let body = pw.world.bodies[(pw.bodies[&oid(17)].index1 - 1) as usize].clone();
        pw.world.solver_sets[body.set_index as usize].body_sims[body.local_index as usize].center.x += 0.01;
        let (second, _) = pw.save_grouped(Some(&first)).unwrap();
        assert_ne!(second.physics_hash(), Some(pw.physics_hash().unwrap()), "the shared image is stale");
        let (_, wrong) = round(&mut pw);
        assert_eq!(wrong, [oid(17)]);
        let (third, _) = pw.save_grouped(Some(&second)).unwrap();
        assert_eq!(third.physics_hash(), Some(pw.physics_hash().unwrap()), "every group saved afresh");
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
