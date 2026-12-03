//! Re-solve step 4, L4 pieces 4 and 5: a masked job's chase K..P0, in its copy, and its growth (joins).
//!
//! The copy is built at P0 (the ring's newest unstale keyframe), its reach restored to K and every other body parked
//! ([`pe_physics::PhysicsWorld::restore_in_place`]); its world model is the base's at K. It steps every held entry
//! over K..P0 with only the reach moving, then at P0 takes the unreached objects' records from P0's keyframe, unparks,
//! and chases the present whole, as today.
//!
//! What this module decides, on the copy ([`Masked`]):
//! - **Entries** (@engine-architect's P1, P2): an entry whose record (outcome and effects hash, its touches) is the
//!   replaced history's at its frame, touching only unreached bodies, has its physics effects skipped: the parked body
//!   already holds them. One touching only the reach applies. One touching both (mixed), and a record that differs
//!   (added, removed or changed: compared whole, outcome and touches, both ways) touching anything leaf-sourced, joins
//!   the leaf-sourced bodies it touches (piece 5).
//! - **Roots at cuts:** `physics_global` composes the copy's shared digest and unparked groups with the replaced
//!   history's unreached groups at the cut ([`crate::rootlog`]); a group of the log holding reached and unreached
//!   bodies at once is a violation (a straddle). The world root takes the leaf-sourced objects' leaves from the
//!   log: the newest record at or below the cut that lists the object, else its leaf in the live history at K.
//! - A cut with no record (E3's owed cut: a live re-step left its root to a vote no one has taken yet) takes one
//!   derived from the live history's ring keyframe there, handed to the job at its start: the keyframe's physics
//!   gives the groups, and its world with the rows that physics writes gives every object's leaf (a full listing,
//!   O(world) on the job's thread). With no keyframe there (or a preview's), it is a violation (row_missing).
//!
//! **Two kinds of group, and why the compose holds.** The id-free hash's groups (L1, `physics_global`) are islands,
//! linked by touching contacts and joints, or lone non-static bodies; a non-touching contact between two islands is
//! hashed in the group with the lesser key. pe-physics' groups, which the reach is closed over
//! ([`pe_physics::PhysicsWorld::reach_of`]), are closed under non-touching contacts too, so each is a union of
//! islands. The reach is a union of pe-physics groups, so no contact of any kind crosses it at K (the park refuses a
//! keep set one crosses), and in the chase a new one is a broad-phase pair the mask reports as a would-link, which
//! joins the parked body (growth, piece 5: the job rewinds to a kept state at or below the join and reaches it
//! there). So every hashed group lies wholly inside the reach or wholly outside it: the copy hashes the inside ones,
//! and the replaced history's root log gives the outside ones.
//!
//! Leaf-sourced objects: every bound body outside the reach (hands and players too). Their records in the copy stay
//! K's (nothing writes a parked body back), so the copy's world model is never read for them.
//!
//! **Seeds from the state at K** ([`k_seeds`], @engine-architect): the reach is seeded, besides the entries' touches,
//! by the members of every group whose digest at K differs between the base and the live history, and by every object
//! whose leaf there differs. Neither fires today: every base a masked job can start from is the live line's own state
//! at K (a ring, first or derived keyframe whose vector is the job's set below K, or a kept cut's grouped image, which
//! `move_floor` keeps only when its vector is the held state's, with the held world), and a kept cut whose set the
//! live history didn't step is kept whole, so its job runs whole. They are the net for that equality, which every
//! unreached body's result rests on: a base that differed from the live history at K without them would mask a wrong
//! result where no check runs. The job's report counts both ([`crate::rerun::MaskReport`]); a nonzero count is a
//! finding.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_physics::{GroupDigest, Keyframe, RegistrySnapshot};
use pe_seams::{Frame, Hash, ObjectId};

use crate::physlog::{PhysFrame, PhysLog};
use crate::reach_probe::Seen;
use crate::replica::LiveEntryLog;
use crate::rootlog::{CutRecord, RootLog};

/// The seeds the state at K adds ([module docs](self)): the members of every group whose digest differs between the
/// base's groups `ours` and the live history's `theirs` (by members and hash), and every object whose leaf differs
/// between `base_leaves` and `live_leaves` (in either alone, or with another hash).
pub(crate) fn k_seeds(
    ours: &[GroupDigest],
    theirs: &[GroupDigest],
    base_leaves: &[(ObjectId, Hash)],
    live_leaves: &[(ObjectId, Hash)],
) -> (BTreeSet<ObjectId>, BTreeSet<ObjectId>) {
    let key = |g: &GroupDigest| (g.members.clone(), g.hash);
    let (a, b): (BTreeSet<_>, BTreeSet<_>) = (ours.iter().map(key).collect(), theirs.iter().map(key).collect());
    let digest = a.symmetric_difference(&b).flat_map(|(members, _)| members.iter().copied()).collect();
    let (a, b): (BTreeSet<_>, BTreeSet<_>) =
        (base_leaves.iter().copied().collect(), live_leaves.iter().copied().collect());
    let leaf = a.symmetric_difference(&b).map(|&(id, _)| id).collect();
    (digest, leaf)
}

/// Why a masked job went whole, counted by reason (piece 7 reads them).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Violation {
    /// A body created while masked (an entry, a logic stage or a player's arrival): a kept masked state holds only the
    /// reach's groups, and a rewind rebuilds the physics from P0's, so neither has it (@neon-reviewer). The job runs
    /// whole from K.
    Created,
    /// A group of the replaced history's at a cut holding reached and unreached bodies.
    Straddle,
    /// A cut with no record in the root log.
    RowMissing,
    /// A frame fed below the copy's frame while masked (piece 6 rewinds instead).
    FedBelow,
    /// A physics or world refusal while masked (a parked body written, a refused hash).
    Refused,
    /// A rewind found no grouped key at its kept state's frame (piece 5).
    RewindNoKey,
    /// A rewind's restore left a joined body out of the reach (piece 5's progress guard).
    JoinUnreached,
}

/// What a masked job is handed for its chase, gathered on the live thread at its start.
pub(crate) struct MaskData<S> {
    pub p0: Frame,
    /// The live history's world at P0 (the unreached objects' records at the handover).
    pub p0_world: S,
    /// The replaced history's applied entries over K..P0.
    pub old: Arc<LiveEntryLog>,
    /// The root log over (K, P0].
    pub roots: RootLog,
    /// The live history's leaves at K, every object, in id order.
    pub k_leaves: Vec<(ObjectId, Hash)>,
    /// The live ring's keyframes (world and physics) at the cuts in (K, P0] the root log has no record for (owed).
    pub owed: BTreeMap<Frame, (S, Arc<Keyframe>)>,
    /// The live ring's keyframes (world and physics) over [K, P0] a joiner's rewind restores from (piece 5): neither a
    /// preview's nor stale.
    pub keys: BTreeMap<Frame, (S, Arc<Keyframe>)>,
    /// The replaced history's physics log over [K, P0) (crate::physlog): its couplings and moves by step.
    pub phys: Arc<PhysLog>,
    /// P0's keyframe: a rewind builds its copy's physics afresh from it, as the job's start did (piece 5).
    pub p0_key: Arc<Keyframe>,
    /// The couplings' registry the keyframes restore with.
    pub registry: Arc<RegistrySnapshot>,
}

/// What a masked chase was handed and never changes: shared by every masked state the job keeps (@engine-architect's
/// L3 on piece 5), so keeping one clones none of it.
pub(crate) struct Handed<S> {
    pub p0_world: S,
    old: Arc<LiveEntryLog>,
    keys: BTreeMap<Frame, (S, Arc<Keyframe>)>,
    old_phys: Arc<PhysLog>,
    p0_key: Arc<Keyframe>,
    registry: Arc<RegistrySnapshot>,
}

/// A copy's masked state ([module docs](self)). Cloned whole into each of the job's masked states (piece 5's rule C:
/// a rewind takes back everything the chase built past its frame), the handed data shared ([`Handed`]).
#[derive(Clone)]
pub(crate) struct Masked<S> {
    /// The base's frame, where the copy is partially restored (its reach K's, the rest P0's) until its first step.
    k: Frame,
    pub p0: Frame,
    pub handed: Arc<Handed<S>>,
    /// The reached bodies (unparked), and the leaf-sourced objects (every other bound body).
    reach: BTreeSet<ObjectId>,
    leafed: BTreeSet<ObjectId>,
    roots: RootLog,
    /// Each leaf-sourced object's leaf in the replaced history as of `upto`.
    cur: BTreeMap<ObjectId, Option<Hash>>,
    upto: Frame,
    pub violation: Option<(Violation, Frame)>,
    /// Entries whose physics effects were skipped, and applied.
    pub skipped: u64,
    pub applied: u64,
    owed: BTreeMap<Frame, (S, Arc<Keyframe>)>,
    /// A join (piece 5): the leaf-sourced bodies the chase found it must reach, and the frame of the first step that
    /// reached them (the job rewinds to a frame at or below it).
    join: Option<(Frame, BTreeSet<ObjectId>)>,
    /// Owed cuts whose record was derived from their keyframe.
    pub derived: u64,
}

impl<S> Masked<S> {
    /// The chase from `k`, with `reach` unparked and every other body of `bodies` parked.
    pub fn new(k: Frame, data: MaskData<S>, reach: &[ObjectId], bodies: impl Iterator<Item = ObjectId>) -> Self {
        let reach: BTreeSet<ObjectId> = reach.iter().copied().collect();
        let leafed: BTreeSet<ObjectId> = bodies.filter(|b| !reach.contains(b)).collect();
        let k_leaves: BTreeMap<ObjectId, Hash> = data.k_leaves.into_iter().collect();
        let cur = leafed.iter().map(|&id| (id, k_leaves.get(&id).copied())).collect();
        Masked {
            k,
            p0: data.p0,
            handed: Arc::new(Handed {
                p0_world: data.p0_world,
                old: data.old,
                keys: data.keys,
                old_phys: data.phys,
                p0_key: data.p0_key,
                registry: data.registry,
            }),
            reach,
            leafed,
            roots: data.roots,
            cur,
            upto: k,
            violation: None,
            skipped: 0,
            applied: 0,
            owed: data.owed,
            join: None,
            derived: 0,
        }
    }

    /// The live history's keyframe at owed cut `c`, if it was handed one, and the registry to restore it with.
    pub fn owed_key(&self, c: Frame) -> Option<(&S, &Arc<Keyframe>, &Arc<RegistrySnapshot>)> {
        self.owed.get(&c).map(|(w, k)| (w, k, &self.handed.registry))
    }

    /// The handed ring key at `g` when it is grouped (a rewind's g needs one: ruling F2 (b)): its world and physics.
    pub fn grouped_key(&self, g: Frame) -> Option<(&S, &Arc<Keyframe>)> {
        self.handed.keys.get(&g).filter(|(_, k)| matches!(**k, Keyframe::Grouped(_))).map(|(w, k)| (w, k))
    }

    /// P0's keyframe and the registry to build a physics world from it.
    pub fn p0_key(&self) -> (&Arc<Keyframe>, &Arc<RegistrySnapshot>) {
        (&self.handed.p0_key, &self.handed.registry)
    }

    /// The chase must reach leaf-sourced `bodies` from the step of `f` on (a join; piece 5). Bodies already reached
    /// add nothing.
    pub fn join(&mut self, f: Frame, bodies: impl IntoIterator<Item = ObjectId>) {
        let new: BTreeSet<ObjectId> = bodies.into_iter().filter(|b| self.leafed.contains(b)).collect();
        if new.is_empty() {
            return;
        }
        let (at, set) = self.join.get_or_insert_with(|| (f, BTreeSet::new()));
        *at = (*at).min(f);
        set.extend(new);
    }

    /// The pending join, if any.
    pub fn pending_join(&self) -> Option<&(Frame, BTreeSet<ObjectId>)> {
        self.join.as_ref()
    }

    /// The replaced history's growth at the step of `f` (ruling d1 section 3): a coupling that began there, or a read,
    /// between a reached body and a leaf-sourced one joins the leaf-sourced one. Its state entering `f` doesn't hold
    /// the coupling yet (a log row at `f` is what the step of `f` did), so the rewind may take g = f.
    pub fn slice_joins(&mut self, f: Frame) {
        let Some(old) = self.handed.old_phys.at(f) else { return };
        let joined: Vec<ObjectId> = old
            .links
            .iter()
            .filter_map(|&(a, b)| match (self.reach.contains(&a), self.reach.contains(&b)) {
                (true, false) => Some(b),
                (false, true) => Some(a),
                _ => None,
            })
            .collect();
        self.join(f, joined);
    }

    /// The state after a rewind to its frame: this (a state the job kept there) with `reach` the grown reach,
    /// every other bound body leaf-sourced. Nothing pending.
    pub fn grown(mut self, reach: &BTreeSet<ObjectId>) -> Self {
        let new: Vec<ObjectId> = reach.iter().filter(|id| !self.reach.contains(id)).copied().collect();
        for id in &new {
            self.leafed.remove(id);
            self.cur.remove(id);
        }
        self.reach.extend(new);
        self.join = None;
        self.violation = None;
        self
    }

    /// The replaced history's move rows at step `f` for the leaf-sourced (parked) bodies: their ghosts' boxes in that
    /// step ([`pe_physics::PhysicsWorld::set_parked_shape_bounds`]).
    pub fn ghost_rows(&self, f: Frame) -> Vec<pe_physics::ShapeMove> {
        let Some(old) = self.handed.old_phys.at(f) else { return Vec::new() };
        old.moves.iter().filter(|m| self.leafed.contains(&m.object)).copied().collect()
    }

    /// The copy's physics log at `f` gets the replaced history's part for the leaf-sourced bodies, which are parked
    /// and neither move nor couple in the copy: their trajectory is the replaced history's (a coupling with the reach
    /// would have joined them), so the merged frame is the one a whole re-step logs. Their moves, and their links with
    /// each other; a link between one and the reach isn't theirs alone (it is growth). The copy's own rows for them go
    /// first: placing their ghosts (at K, at a rewind) moves their proxies, which no step did.
    pub fn merge_unreached(&self, f: Frame, frame: &mut PhysFrame) {
        let ours = |id: &ObjectId| self.leafed.contains(id);
        frame.moves.retain(|m| !ours(&m.object));
        frame.links.retain(|(a, b)| !(ours(a) && ours(b)));
        let Some(old) = self.handed.old_phys.at(f) else { return };
        frame.links.extend(old.links.iter().filter(|(a, b)| ours(a) && ours(b)).copied());
        frame.links.sort_unstable();
        frame.links.dedup();
        frame.moves.extend(old.moves.iter().filter(|m| ours(&m.object)).copied());
        frame.moves.sort_by_key(|m| (m.object, m.place));
    }

    /// Owed cut `c`'s record, derived from the live history's keyframe there: its `groups`, and every object's
    /// `leaves` (a full listing; a leaf-sourced object it lacks is gone there).
    pub fn derive_at(&mut self, c: Frame, groups: Vec<GroupDigest>, leaves: Vec<(ObjectId, Hash)>) {
        let listed: BTreeSet<ObjectId> = leaves.iter().map(|(id, _)| *id).collect();
        let mut all: Vec<(ObjectId, Option<Hash>)> = leaves.into_iter().map(|(id, h)| (id, Some(h))).collect();
        all.extend(self.leafed.iter().filter(|id| !listed.contains(id)).map(|&id| (id, None)));
        all.sort_by_key(|(id, _)| *id);
        self.roots.record(c, CutRecord { groups: Arc::new(groups), leaves: Arc::new(all) });
        self.owed.remove(&c);
        self.derived += 1;
    }

    /// The leaf-sourced objects' leaves as of the last cut read (a check's diagnostic).
    pub fn leaves_now(&self) -> Vec<(ObjectId, Option<Hash>)> {
        self.cur.iter().map(|(&id, &h)| (id, h)).collect()
    }

    pub fn reach(&self) -> &BTreeSet<ObjectId> {
        &self.reach
    }

    pub fn leafed(&self) -> &BTreeSet<ObjectId> {
        &self.leafed
    }

    fn violate(&mut self, v: Violation, f: Frame) {
        if self.violation.is_none() {
            self.violation = Some((v, f));
        }
    }

    /// An entry applied at `f` in the copy, with its record so far (its touches without its author's hands and
    /// players, which the frame's end adds) and the bodies its physics effects act on: whether to apply them.
    pub fn entry(&mut self, f: Frame, rec: &Seen, physics: &[ObjectId]) -> bool {
        let old = self.handed.old.at(f).iter().find(|o| o.entry == rec.entry);
        let same = old.is_some_and(|o| o.outcome == rec.outcome);
        let unreached = physics.iter().filter(|b| self.leafed.contains(b)).count();
        if same {
            if unreached == 0 {
                self.applied += 1;
                return true;
            }
            if unreached == physics.len() {
                self.skipped += 1;
                return false;
            }
            // Mixed: its unreached bodies join (piece 5).
            self.join(f, physics.iter().copied());
            return false;
        }
        if rec.touched.iter().any(|t| self.leafed.contains(t)) {
            // A changed, added or removed entry touching an unreached body: the body joins (piece 5).
            self.join(f, rec.touched.iter().copied());
            return false;
        }
        self.applied += 1;
        true
    }

    /// The frame `f`'s end, with the copy's full records (its author's hands and players added): every record that
    /// differs from the replaced history's, and every removed one, touches nothing leaf-sourced.
    pub fn frame_end(&mut self, f: Frame, recs: &[Seen]) {
        let log = self.handed.old.clone();
        let old = log.at(f);
        let mut joined = Vec::new();
        for r in recs {
            let same = old.iter().any(|o| o == r);
            if !same {
                joined.extend(r.touched.iter().copied());
            }
        }
        // Both ways (@neon-reviewer): an entry the copy has with another record (another outcome, or touching other
        // objects) joins what the replaced history's record touched as well as what the copy's touches.
        for o in old {
            let differs = !recs.iter().any(|r| r == o);
            if differs {
                joined.extend(o.touched.iter().copied());
            }
        }
        // Every record that differs from the replaced history's, and every removed one: its unreached touches join.
        self.join(f, joined);
    }

    /// The leaf-sourced objects' leaves at cut `c` (in id order), or `None` with no record at `c`.
    pub fn leaves_at(&mut self, c: Frame) -> Option<Vec<(ObjectId, Option<Hash>)>> {
        if c > self.upto {
            for (_, r) in self.roots.between(self.upto, c) {
                for &(id, h) in r.leaves.iter() {
                    if let Some(slot) = self.cur.get_mut(&id) {
                        *slot = h;
                    }
                }
            }
            self.upto = c;
        }
        self.roots.at(c)?;
        Some(self.cur.iter().map(|(&id, &h)| (id, h)).collect())
    }

    /// The groups `physics_global` composes at cut `c`: `reached` (the copy's unparked groups) and the replaced
    /// history's groups with no reached member, in key order. `None` (a violation) with no record at `c`, or for a
    /// group of the log holding reached and unreached bodies.
    pub fn groups_at(&mut self, c: Frame, reached: Vec<GroupDigest>) -> Option<Vec<GroupDigest>> {
        // Never a root at K itself (@engine-architect): the copy is partially restored there, and a hash before its
        // first step can differ from K's state on the static tree's marks (pe-physics `put_groups_back`). A cut at K
        // takes its root from the base.
        debug_assert!(c > self.k, "a masked copy's root at its base {c:?}");
        let Some(record) = self.roots.at(c) else {
            self.violate(Violation::RowMissing, c);
            return None;
        };
        let mut groups = reached;
        for g in record.groups.iter() {
            let reached = g.members.iter().filter(|m| self.reach.contains(m)).count();
            if reached == 0 {
                groups.push(g.clone());
            } else if reached < g.members.len() {
                self.violate(Violation::Straddle, c);
                return None;
            }
        }
        groups.sort_by_key(|g| g.key);
        Some(groups)
    }

    /// The root log's record at `c` (the copy's own log takes its leaf-sourced listing from it).
    pub fn record_at(&self, c: Frame) -> Option<&crate::rootlog::CutRecord> {
        self.roots.at(c)
    }

    pub fn note(&mut self, v: Violation, f: Frame) {
        self.violate(v, f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn group(members: &[u128], hash: u8) -> GroupDigest {
        let members: Vec<ObjectId> = members.iter().map(|&m| id(m)).collect();
        GroupDigest { key: members[0], members, hash: [hash; 32] }
    }

    fn leaves(of: &[(u128, u8)]) -> Vec<(ObjectId, Hash)> {
        of.iter().map(|&(n, h)| (id(n), Hash([h; 32]))).collect()
    }

    /// A base at K that differs from the live history there by one group's digest seeds that group's members, and
    /// nothing else (a group whose members changed seeds both versions' members).
    #[test]
    fn a_group_whose_digest_differs_at_k_seeds_its_members() {
        let live = [group(&[1, 2], 7), group(&[3], 8), group(&[4, 5], 9)];
        let base = [group(&[1, 2], 7), group(&[3], 8), group(&[4, 5], 6)];
        let same = leaves(&[(1, 1), (4, 4)]);
        let (digest, leaf) = k_seeds(&base, &live, &same, &same);
        assert_eq!(digest, [id(4), id(5)].into());
        assert!(leaf.is_empty());
        let split = [group(&[1], 7), group(&[2], 7), group(&[3], 8), group(&[4, 5], 9)];
        let (digest, _) = k_seeds(&split, &live, &same, &same);
        assert_eq!(digest, [id(1), id(2)].into());
        let (none, _) = k_seeds(&live, &live, &same, &same);
        assert!(none.is_empty());
    }

    /// One whose leaf differs (another hash, or in one history alone) seeds that object, with every group's digest
    /// equal: the only guard for a difference in no physics record.
    #[test]
    fn an_object_whose_leaf_differs_at_k_seeds_it() {
        let groups = [group(&[1, 2], 7), group(&[3], 8)];
        let live = leaves(&[(1, 1), (2, 2), (3, 3), (9, 9)]);
        let base = leaves(&[(1, 1), (2, 5), (3, 3), (10, 10)]);
        let (digest, leaf) = k_seeds(&groups, &groups, &base, &live);
        assert!(digest.is_empty());
        assert_eq!(leaf, [id(2), id(9), id(10)].into());
        let (_, none) = k_seeds(&groups, &groups, &live, &live);
        assert!(none.is_empty());
    }
}
