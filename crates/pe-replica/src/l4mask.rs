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
use crate::world::{BaseRowsRec, CutRowsRec, RowsBaseRec, TableRowRec};

/// A cut's object-keyed table rows (L4 (b), ruling E): by table and key, each with the object its key names and its
/// value.
pub(crate) type RowMap = BTreeMap<(u8, Vec<u8>), (ObjectId, Vec<u8>)>;

/// `rows`' present rows as a map (a listing's; a `None` row adds nothing).
fn row_map(rows: &[TableRowRec]) -> RowMap {
    let present = rows.iter().filter_map(|r| Some(((r.table, r.key.clone()), (r.object, r.value.clone()?))));
    present.collect()
}

/// `base` with `rows` laid over it: each row's value replaces its key's, `None` removes it.
fn overlay(base: &RowMap, rows: &[TableRowRec]) -> RowMap {
    let mut m = base.clone();
    for r in rows {
        match &r.value {
            Some(v) => m.insert((r.table, r.key.clone()), (r.object, v.clone())),
            None => m.remove(&(r.table, r.key.clone())),
        };
    }
    m
}

/// The rows that take `prev` to `now`: a changed or added row with its value, a removed one as `None`, in table and
/// key order.
fn row_diff(prev: &RowMap, now: &RowMap) -> Vec<TableRowRec> {
    let rec = |(t, k): &(u8, Vec<u8>), object: ObjectId, value: Option<Vec<u8>>| TableRowRec {
        object,
        table: *t,
        key: k.clone(),
        value,
    };
    let mut out: Vec<TableRowRec> =
        (now.iter()).filter(|(k, v)| prev.get(*k) != Some(*v)).map(|(k, (o, v))| rec(k, *o, Some(v.clone()))).collect();
    out.extend(prev.iter().filter(|(k, _)| !now.contains_key(*k)).map(|(k, (o, _))| rec(k, *o, None)));
    out.sort_by(|a, b| (a.table, &a.key).cmp(&(b.table, &b.key)));
    out
}

/// The objects whose object-keyed table rows differ between the base's state at K (`base`) and the live history's
/// (`live`), listings both: L4 (b)'s ruling E seeds them, as [`k_seeds`] does a differing leaf (@fable-reviewer).
pub(crate) fn row_seeds(base: &[TableRowRec], live: &[TableRowRec]) -> BTreeSet<ObjectId> {
    row_diff(&row_map(base), &row_map(live)).into_iter().map(|r| r.object).collect()
}

/// A masked job's view of the replaced history's object-keyed table rows (L4 (b), ruling E): the seed (the live
/// history's cut base at K: its frame, take and rows) and the rows at each cut read so far.
#[derive(Clone, Default)]
pub(crate) struct RowStates {
    seed: Option<(Frame, u64, Arc<RowMap>)>,
    states: BTreeMap<Frame, Arc<RowMap>>,
}

impl RowStates {
    pub fn new(seed: Option<BaseRowsRec>) -> Self {
        let seed = seed.map(|b| (b.frame, b.take, Arc::new(row_map(&b.rows))));
        RowStates { seed, states: BTreeMap::new() }
    }

    /// The rows at cut `c`: `roots`' record there laid over the take it names, which is the seed or a record of
    /// `roots` below `c` with that take, resolved the same way. Never the record below on trust: records don't always
    /// arrive in frame order (@fable-reviewer). `None` with no record at `c`, or one naming a base it doesn't hold, or
    /// with no rows (`Unknown`).
    pub fn at(&mut self, roots: &RootLog, c: Frame) -> Option<Arc<RowMap>> {
        if let Some(s) = self.states.get(&c) {
            return Some(s.clone());
        }
        let r = roots.at(c)?;
        let state = match r.base {
            RowsBaseRec::Full => row_map(&r.rows),
            RowsBaseRec::Since { frame, take } => {
                let seeded =
                    self.seed.as_ref().filter(|(f, t, _)| (*f, *t) == (frame, take)).map(|(_, _, m)| m.clone());
                let held = frame < c && roots.at(frame).is_some_and(|b| b.take == Some(take));
                let base = match seeded {
                    Some(m) => m,
                    None if held => self.at(roots, frame)?,
                    None => return None,
                };
                overlay(&base, &r.rows)
            }
            RowsBaseRec::Unknown => return None,
        };
        let state = Arc::new(state);
        self.states.insert(c, state.clone());
        Some(state)
    }

    /// A masked root's table rows from the replaced history's `state` at a cut: each of its rows keyed by an object of
    /// `side` (the leaf side, in id order), and `None` for each of `copy`'s rows (the copy's own listing) keyed by one
    /// that `state` lacks; every other row is the copy's. With them, the copy's own record there: that substituted
    /// state as a delta from the seed (a full listing with none), and no take.
    pub fn substitute(
        &self,
        state: &RowMap,
        side: &[ObjectId],
        copy: &[TableRowRec],
    ) -> (Vec<TableRowRec>, CutRowsRec) {
        let on = |id: &ObjectId| side.binary_search(id).is_ok();
        let mut sub: RowMap = BTreeMap::new();
        let mut out = Vec::new();
        for r in copy {
            let key = (r.table, r.key.clone());
            if !on(&r.object) {
                if let Some(v) = &r.value {
                    sub.insert(key, (r.object, v.clone()));
                }
            } else if !state.contains_key(&key) {
                out.push(TableRowRec { value: None, ..r.clone() });
            }
        }
        for ((t, k), (o, v)) in state.iter().filter(|(_, (o, _))| on(o)) {
            out.push(TableRowRec { object: *o, table: *t, key: k.clone(), value: Some(v.clone()) });
            sub.insert((*t, k.clone()), (*o, v.clone()));
        }
        out.sort_by(|a, b| (a.table, &a.key).cmp(&(b.table, &b.key)));
        let rec = match &self.seed {
            Some((f, t, seed)) => {
                CutRowsRec { take: None, base: RowsBaseRec::Since { frame: *f, take: *t }, rows: row_diff(seed, &sub) }
            }
            None => CutRowsRec { take: None, base: RowsBaseRec::Full, rows: row_diff(&RowMap::new(), &sub) },
        };
        (out, rec)
    }

    /// The bytes of the rows held over the cuts read (the cost row's measure, @fable-reviewer's Low).
    pub fn bytes(&self) -> usize {
        let one = |m: &RowMap| m.iter().map(|((_, k), (_, v))| 16 + 1 + k.len() + v.len()).sum::<usize>();
        self.states.values().map(|m| one(m)).sum()
    }
}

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
    /// L4 (b), ruling E: a cut's record names a table-row base the job doesn't hold (neither the seed, the live
    /// history's cut base at K, nor a record in (K, P0] with that take), or gave no rows.
    RowBase,
    /// A rewind's restore left a joined body out of the reach (piece 5's progress guard).
    JoinUnreached,
    /// The copy's world had scripts while masked (L4's stale-read audit): a logic stage may read any object's pose
    /// (pe-logic's `pe.Pose` and `query_near`), parked ones' at K included. A job from a scripted live world never
    /// starts masked; this covers scripts only the copy has (a module the live history removed after K, or one the
    /// job's own change commits that activates before P0). The job runs whole from K.
    Scripted,
    /// L4's default-on piece 3 (@engine-architect's ruling (c)): a write outside the frame's entries (the player
    /// moves, the write-back, the post-physics logic, `maintain_transforms`, `end_frame`) to an object a leafed body
    /// owns, or to an object-keyed table row of one. The chase serves those records from the replaced history, so a
    /// write the copy made there would be lost. This is the fail-closed check that keeps it from happening unseen.
    /// The job runs whole from K.
    NonEntryWrite,
}

impl Violation {
    /// Every kind, in declaration order: [`crate::rerun::MaskCounts`] counts them by their place here.
    pub const ALL: [Violation; 10] = [
        Violation::Created,
        Violation::Straddle,
        Violation::RowMissing,
        Violation::FedBelow,
        Violation::Refused,
        Violation::RewindNoKey,
        Violation::RowBase,
        Violation::JoinUnreached,
        Violation::Scripted,
        Violation::NonEntryWrite,
    ];

    /// Its name in reports, as the start's refusals are named.
    pub fn name(self) -> &'static str {
        match self {
            Violation::Created => "created",
            Violation::Straddle => "straddle",
            Violation::RowMissing => "row_missing",
            Violation::FedBelow => "fed_below",
            Violation::Refused => "refused",
            Violation::RewindNoKey => "rewind_no_key",
            Violation::RowBase => "row_base",
            Violation::JoinUnreached => "join_unreached",
            Violation::Scripted => "scripted",
            Violation::NonEntryWrite => "non_entry_write",
        }
    }

    /// Its place in [`Violation::ALL`] (a match, so a new kind doesn't build until it has one; `l4mask`'s
    /// `violation_places` test checks the two agree).
    pub fn index(self) -> usize {
        match self {
            Violation::Created => 0,
            Violation::Straddle => 1,
            Violation::RowMissing => 2,
            Violation::FedBelow => 3,
            Violation::Refused => 4,
            Violation::RewindNoKey => 5,
            Violation::RowBase => 6,
            Violation::JoinUnreached => 7,
            Violation::Scripted => 8,
            Violation::NonEntryWrite => 9,
        }
    }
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
    /// L4 (b), ruling E: the live history's cut base at K, the rows' seed (`None`: no take there yet).
    pub k_rows: Option<BaseRowsRec>,
    /// The live ring's keyframes (world and physics) at the cuts in (K, P0] the root log has no record for (owed).
    pub owed: BTreeMap<Frame, (S, Arc<Keyframe>)>,
    /// L4's default-on piece 4's probe: the cuts in (K, P0] with no record, each with what the live replica held there.
    pub no_record: BTreeMap<Frame, String>,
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
    /// L4 (b), measured before its rule is built (@fable-reviewer's B6): the entries that read a leaf-sourced object's
    /// stale-capable record ([`crate::world::EntryReads::stale`]), and the distinct objects so read.
    pub stale_read_entries: u64,
    pub stale_read_objects: BTreeSet<ObjectId>,
    /// Of those, the entries whose stale reads the exemption test let stand, and those whose reads joined.
    pub read_exempt: u64,
    pub read_joined: u64,
    /// L4's default-on piece 3, window 2 (@engine-architect's ruling (A)): the leaf-sourced records the last frame's
    /// `end_frame` wrote with clean inputs, and the world just before it (the masked check compares what it wrote with
    /// the whole copy's).
    pub end_frame_last: Vec<ObjectId>,
    pub end_frame_from: Option<S>,
    /// L4's default-on piece 4's diagnostic: at a `row_missing`, whether its cut was owed (a ring key was handed for
    /// it, whose record wasn't derived) or not (no record and no key).
    pub row_missing_owed: Option<bool>,
    /// The probe's classes of the cuts in (K, P0] with no record ([`MaskData::no_record`]), and the one a
    /// `row_missing` hit.
    pub no_record: BTreeMap<Frame, String>,
    pub row_missing_why: Option<String>,
    /// The job's dirty set (@fable-reviewer's (c)): what the entries that failed the exemption test wrote, by object
    /// and by table (a member's push window; `dirty_tables` for every other table: any failing edit may write one).
    dirty: BTreeSet<ObjectId>,
    dirty_push: BTreeSet<pe_seams::MemberKey>,
    dirty_tables: bool,
    owed: BTreeMap<Frame, (S, Arc<Keyframe>)>,
    /// A join (piece 5): the leaf-sourced bodies the chase found it must reach, and the frame of the first step that
    /// reached them (the job rewinds to a frame at or below it).
    join: Option<(Frame, BTreeSet<ObjectId>)>,
    /// Owed cuts whose record was derived from their keyframe.
    pub derived: u64,
    /// L4 (b), ruling E: the replaced history's table rows ([`RowStates`]), and the copy's own record that its last
    /// root made, which the copy's root log takes.
    rows: RowStates,
    copy_rec: Option<(Frame, CutRowsRec)>,
}

impl<S> Masked<S> {
    /// The chase from `k`, with `reach` unparked and every other body of `bodies` parked.
    pub fn new(k: Frame, data: MaskData<S>, reach: &[ObjectId], bodies: impl Iterator<Item = ObjectId>) -> Self {
        let reach: BTreeSet<ObjectId> = reach.iter().copied().collect();
        let leafed: BTreeSet<ObjectId> = bodies.filter(|b| !reach.contains(b)).collect();
        let k_leaves: BTreeMap<ObjectId, Hash> = data.k_leaves.into_iter().collect();
        // The replaced history's leaf of every object as of `upto` (L4 (b), ruling C: the leaf-side objects at a cut,
        // parked bodies and the bodiless objects they own, are listed by the copy from this).
        let cur = k_leaves.iter().map(|(&id, &h)| (id, Some(h))).collect();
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
            stale_read_entries: 0,
            stale_read_objects: BTreeSet::new(),
            read_exempt: 0,
            end_frame_last: Vec::new(),
            end_frame_from: None,
            row_missing_owed: None,
            no_record: data.no_record,
            row_missing_why: None,
            read_joined: 0,
            dirty: BTreeSet::new(),
            dirty_push: BTreeSet::new(),
            dirty_tables: false,
            applied: 0,
            owed: data.owed,
            join: None,
            derived: 0,
            rows: RowStates::new(data.k_rows),
            copy_rec: None,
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

    /// Owed cut `c`'s record, derived from the live history's keyframe there: its `groups`, every object's `leaves`
    /// (a full listing; a leaf-sourced object it lacks is gone there), and every object-keyed table row (`rows`, a
    /// full listing, so its base is `Full`; `None`: the model gave none, and a read of the record runs whole). It is no
    /// take, and the job's alone.
    pub fn derive_at(
        &mut self,
        c: Frame,
        groups: Vec<GroupDigest>,
        leaves: Vec<(ObjectId, Hash)>,
        rows: Option<Vec<TableRowRec>>,
    ) {
        let listed: BTreeSet<ObjectId> = leaves.iter().map(|(id, _)| *id).collect();
        let mut all: Vec<(ObjectId, Option<Hash>)> = leaves.into_iter().map(|(id, h)| (id, Some(h))).collect();
        all.extend(self.leafed.iter().filter(|id| !listed.contains(id)).map(|&id| (id, None)));
        all.sort_by_key(|(id, _)| *id);
        let base = if rows.is_some() { RowsBaseRec::Full } else { RowsBaseRec::Unknown };
        let record = CutRecord {
            groups: Arc::new(groups),
            leaves: Arc::new(all),
            rows: Arc::new(rows.unwrap_or_default()),
            take: None,
            base,
        };
        self.roots.record(c, record);
        self.owed.remove(&c);
        self.derived += 1;
    }

    /// `side`'s leaves (the leaf-side objects, in id order) as of the last cut read (a check's diagnostic).
    pub fn leaves_now(&self, side: &[ObjectId]) -> Vec<(ObjectId, Option<Hash>)> {
        side.iter().map(|id| (*id, self.cur.get(id).copied().flatten())).collect()
    }

    /// A masked root's table rows at cut `c` (L4 (b), ruling E; [`RowStates::substitute`]), `side` the leaf side in id
    /// order and `copy` the copy's own listing. The copy's own record at `c` is made here too
    /// ([`Self::take_copy_rows`]). The copy never takes its own rows: its tables hold its own values for the side, and
    /// its base stays K's, which its first take after the handover names (@fable-reviewer's change 2). `None`: the
    /// replaced history's rows at `c` can't be read, a violation.
    pub fn rows_at(&mut self, c: Frame, side: &[ObjectId], copy: &[TableRowRec]) -> Option<Vec<TableRowRec>> {
        let Some(state) = self.rows.at(&self.roots, c) else {
            self.violate(Violation::RowBase, c);
            return None;
        };
        let (out, rec) = self.rows.substitute(&state, side, copy);
        self.copy_rec = Some((c, rec));
        Some(out)
    }

    /// The copy's own record's rows at cut `c`, made by its root there ([`Self::rows_at`]); `None` if that root made
    /// none.
    pub fn take_copy_rows(&mut self, c: Frame) -> Option<CutRowsRec> {
        self.copy_rec.take().filter(|(f, _)| *f == c).map(|(_, r)| r)
    }

    /// [`RowStates::bytes`].
    pub fn row_state_bytes(&self) -> usize {
        self.rows.bytes()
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
    pub fn entry(
        &mut self,
        f: Frame,
        rec: &Seen,
        physics: &[ObjectId],
        reads: &crate::world::EntryReads,
        author: (pe_seams::MemberKey, bool),
    ) -> bool {
        let old = self.handed.old.at(f).iter().find(|o| o.entry == rec.entry);
        let same = old.is_some_and(|o| o.outcome == rec.outcome);
        self.reads(f, rec, same, reads, author);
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

    /// Window 2's dirty test (L4's default-on piece 3, @engine-architect's ruling (A)): whether an `end_frame` write to
    /// a leaf-sourced record read only what the job left as the replaced history had it. `anc`: the record, its
    /// ancestry in either world, its owner among them. Not clean: any of them reached or dirty, or `dirty_tables` (a
    /// failing edit may have written any inputs-table row: packs, body packs, moves, grounds, claims, cooldowns,
    /// fingers). `dirty_push` is left out on purpose, and must stay out: the push windows are keyed by member only
    /// (`NoObject`), so their expiry writes no leaf-sourced record, and no `end_frame` write to one reads them; the
    /// copy's own push table is the new line's, kept at P0. With it in, every job whose change is a push would go
    /// whole at the push's frame (@engine-architect agreed).
    pub fn end_frame_clean(&self, mut anc: impl Iterator<Item = ObjectId>) -> bool {
        !self.dirty_tables && anc.all(|a| !self.reach.contains(&a) && !self.dirty.contains(&a))
    }

    /// L4 (b), an applied entry's reads (@fable-reviewer's exemption test): in the copy, a leaf-sourced object's
    /// physics-written records are the replaced history's at K. An entry may ignore its stale reads only when (a) its
    /// record is the replaced history's (`same`), (b) everything it wrote is leaf-sourced (its result is thrown away
    /// at P0, and the table rows it writes are a function of the entry, its frame and its outcome), and (c) it read
    /// nothing the job changed: no reached object, nothing a failing entry wrote, and no table a failing entry may
    /// have written. Any other entry joins every leaf-sourced object it read off the model's entry-only list, and
    /// what it wrote is dirty from then on. `author`: the entry's author and whether it is an edit (which may write
    /// any table).
    fn reads(
        &mut self,
        f: Frame,
        rec: &Seen,
        same: bool,
        reads: &crate::world::EntryReads,
        (author, edit): (pe_seams::MemberKey, bool),
    ) {
        use crate::world::TableRead;
        let stale: Vec<ObjectId> = reads.stale.iter().copied().filter(|o| self.leafed.contains(o)).collect();
        if !stale.is_empty() {
            self.stale_read_entries += 1;
            self.stale_read_objects.extend(stale.iter().copied());
        }
        let wrote_leafed = reads.wrote.as_ref().is_some_and(|w| w.iter().all(|t| self.leafed.contains(t)));
        let table_dirty = |t: &TableRead| match t {
            TableRead::Push(m) => self.dirty_tables || self.dirty_push.contains(m),
            TableRead::Member(_) | TableRead::Other => self.dirty_tables,
        };
        let clean = reads.keyed.iter().all(|o| !self.reach.contains(o) && !self.dirty.contains(o))
            && !reads.tables.iter().any(table_dirty);
        if same && wrote_leafed && clean {
            self.read_exempt += u64::from(!stale.is_empty());
            return;
        }
        self.dirty.extend(rec.touched.iter().copied());
        if edit {
            self.dirty_tables = true;
        } else {
            self.dirty_push.insert(author);
        }
        if !stale.is_empty() {
            self.read_joined += 1;
            self.join(f, stale);
        }
    }

    /// The frame `f`'s end, with the copy's full records (its author's hands and players added): every record that
    /// differs from the replaced history's, and every removed one, touches nothing leaf-sourced.
    pub fn frame_end(&mut self, f: Frame, recs: &[Seen], own: impl Fn(ObjectId) -> ObjectId) {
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
        // Every record that differs from the replaced history's, and every removed one: its unreached touches join,
        // each walked to its owning body (L4 (b)'s ruling C: a bodiless object under a parked body is leaf-side).
        self.join(f, joined.into_iter().map(own));
    }

    /// `side`'s leaves at cut `c` (the leaf-side objects, in id order), or `None` with no record at `c`.
    pub fn leaves_at(&mut self, c: Frame, side: &[ObjectId]) -> Option<Vec<(ObjectId, Option<Hash>)>> {
        if c > self.upto {
            for (_, r) in self.roots.between(self.upto, c) {
                for &(id, h) in r.leaves.iter() {
                    self.cur.insert(id, h);
                }
            }
            self.upto = c;
        }
        self.roots.at(c)?;
        // An object the replaced history has no leaf for (made after K, never listed) is absent (ruling C (4)).
        Some(self.leaves_now(side))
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
            self.row_missing_owed = Some(self.owed.contains_key(&c));
            self.row_missing_why = self.no_record.get(&c).cloned();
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

/// An object's owners around one entry's apply (L4 (b)'s ruling C (3)): the first of its ancestors (itself first) the
/// copy's physics has a body for, else itself, in the world before the apply and in the world after it; `None` where
/// it isn't there (made by the entry, or gone).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnerWalk {
    pub id: ObjectId,
    pub before: Option<ObjectId>,
    pub after: Option<ObjectId>,
}

impl OwnerWalk {
    /// The owners an entry's touches, reads and writes are tested as: both, or the object itself if it is in
    /// neither world.
    pub fn owners(&self) -> Vec<ObjectId> {
        match (self.before, self.after) {
            (None, None) => vec![self.id],
            (Some(b), Some(a)) if a == b => vec![a],
            (b, a) => b.into_iter().chain(a).collect(),
        }
    }

    /// The owners that join because the entry moved the object across the boundary, same record or not: both, when
    /// its owner before isn't its owner after; its owner before, for a bodiless object it deleted from under a body.
    /// The leaf side's records come from the replaced history and the copy side's from the copy, so one crossing
    /// over carries the other side's state with it. An object the entry made has no owner before: it follows the log
    /// (ruling C's row 3).
    ///
    /// No op reaches this today without joining by another route (@engine-architect, on @neon-reviewer's High 2): a
    /// hierarchy op's link report stamps the old and new parents' `Node` records (or their siblings', which walk to
    /// the same owners) into `Footprint::touched`; a move keeping the world pose reads the parent's stale pose; and a
    /// node a failing entry dirtied carries a different record in its later edits. This is the fail-closed form, for
    /// an op that moves ownership without any of those (its test: `owner_walk_tests`).
    pub fn crossed(&self) -> Vec<ObjectId> {
        match (self.before, self.after) {
            (Some(b), Some(a)) if a != b => vec![b, a],
            (Some(b), None) if b != self.id => vec![b],
            _ => Vec::new(),
        }
    }
}

/// [`OwnerWalk`] of `id`: in `pre`, the world saved before the entry applied (`None`: no owners before), and in
/// `world`, the world after it; `has_body` says which objects the copy's physics has a body for.
pub fn owner_walk<W: crate::world::WorldModel>(
    world: &W,
    pre: Option<&W::Saved>,
    has_body: impl Fn(ObjectId) -> bool,
    id: ObjectId,
) -> OwnerWalk {
    let walk = |chain: Vec<ObjectId>| {
        let first = *chain.first()?;
        Some(chain.into_iter().find(|&a| has_body(a)).unwrap_or(first))
    };
    OwnerWalk { id, before: pre.and_then(|p| walk(W::ancestry_in(p, id))), after: walk(world.ancestry(id)) }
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

    /// Each kind's place in [`Violation::ALL`] is the one `index` gives, and names are distinct.
    #[test]
    fn violation_places() {
        for (i, v) in Violation::ALL.into_iter().enumerate() {
            assert_eq!(v.index(), i, "{v:?}");
        }
        let names: BTreeSet<&str> = Violation::ALL.iter().map(|v| v.name()).collect();
        assert_eq!(names.len(), Violation::ALL.len());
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

    /// A table row keyed by object `o` (table 7, one key byte) with value byte `v`, or gone.
    fn row(o: u128, k: u8, v: Option<u8>) -> TableRowRec {
        TableRowRec { object: id(o), table: 7, key: vec![k], value: v.map(|v| vec![v]) }
    }

    fn record(take: Option<u64>, base: RowsBaseRec, rows: Vec<TableRowRec>) -> CutRecord {
        CutRecord { groups: Arc::default(), leaves: Arc::default(), rows: Arc::new(rows), take, base }
    }

    fn values(m: &RowMap) -> Vec<(u8, u8)> {
        m.iter().map(|((_, k), (_, v))| (k[0], v[0])).collect()
    }

    /// L4 (b), ruling E (@fable-reviewer's late owed root): cuts P = 8 (the seed's take 1), F = 16 and N = 24. N's
    /// record, made live first, is a delta from P; F's, its root taken late from the ring keyframe there, is a delta
    /// from P too. A row that is 1 at P, 2 at F and 1 again at N is listed at F only. N resolves through P, the base it
    /// names, to 1; through the record below it (F) it would be 2.
    #[test]
    fn a_cut_s_rows_resolve_through_the_base_its_record_names_not_the_record_below() {
        let seed = BaseRowsRec { frame: Frame(8), take: 1, rows: vec![row(1, 0, Some(1)), row(2, 1, Some(5))] };
        let mut roots = RootLog::default();
        let since_p = RowsBaseRec::Since { frame: Frame(8), take: 1 };
        roots.record(Frame(24), record(Some(3), since_p, vec![row(2, 1, Some(6))]));
        roots.record(Frame(16), record(Some(2), since_p, vec![row(1, 0, Some(2))]));
        let mut states = RowStates::new(Some(seed));
        assert_eq!(values(&states.at(&roots, Frame(24)).expect("N")), [(0, 1), (1, 6)]);
        assert_eq!(values(&states.at(&roots, Frame(16)).expect("F")), [(0, 2), (1, 5)]);
        // A chain through a held record with its take: 32 names F's take 2 and removes key 1's row.
        roots.record(
            Frame(32),
            record(Some(4), RowsBaseRec::Since { frame: Frame(16), take: 2 }, vec![row(2, 1, None)]),
        );
        assert_eq!(values(&states.at(&roots, Frame(32)).expect("a chain")), [(0, 2)]);
    }

    /// A record naming a base the job doesn't hold reads nothing (the job runs whole, `RowBase`): another take at the
    /// seed's frame (a rollback's), another take at a held record's frame, a base above the record, and no rows. A
    /// full listing needs no base.
    #[test]
    fn a_record_naming_a_base_the_job_doesn_t_hold_reads_nothing() {
        let seed = BaseRowsRec { frame: Frame(8), take: 1, rows: vec![row(1, 0, Some(1))] };
        let mut roots = RootLog::default();
        roots.record(Frame(16), record(Some(2), RowsBaseRec::Since { frame: Frame(8), take: 9 }, vec![]));
        roots.record(Frame(24), record(Some(3), RowsBaseRec::Since { frame: Frame(8), take: 1 }, vec![]));
        roots.record(Frame(32), record(Some(4), RowsBaseRec::Since { frame: Frame(24), take: 7 }, vec![]));
        roots.record(Frame(40), record(Some(5), RowsBaseRec::Since { frame: Frame(48), take: 6 }, vec![]));
        roots.record(Frame(48), record(Some(6), RowsBaseRec::Unknown, vec![]));
        roots.record(Frame(56), record(None, RowsBaseRec::Full, vec![row(3, 2, Some(4))]));
        let mut states = RowStates::new(Some(seed));
        assert!(states.at(&roots, Frame(16)).is_none(), "another take at the seed's frame");
        assert!(states.at(&roots, Frame(24)).is_some());
        assert!(states.at(&roots, Frame(32)).is_none(), "another take at a held record's frame");
        assert!(states.at(&roots, Frame(40)).is_none(), "a base above the record");
        assert!(states.at(&roots, Frame(48)).is_none(), "no rows");
        assert_eq!(values(&states.at(&roots, Frame(56)).expect("a listing")), [(2, 4)]);
        assert!(states.at(&roots, Frame(64)).is_none(), "no record");
        let mut unseeded = RowStates::new(None);
        assert!(unseeded.at(&roots, Frame(24)).is_none(), "no seed to name");
    }

    /// The masked root's rows: the leaf side's (objects 1 and 2) are the replaced history's, a row the copy holds for a
    /// side object that the history lacks goes as `None`, and object 3's (reached) stay the copy's. The copy's record
    /// is that substituted state as a delta from the seed, or a full listing without one, and no take.
    #[test]
    fn a_masked_root_takes_the_leaf_side_s_rows_from_the_replaced_history() {
        let state = row_map(&[row(1, 0, Some(1)), row(3, 2, Some(9))]);
        let copy = [row(1, 0, Some(7)), row(2, 1, Some(7)), row(3, 2, Some(3))];
        let side = [id(1), id(2)];
        let seed = BaseRowsRec { frame: Frame(8), take: 1, rows: vec![row(1, 0, Some(1)), row(2, 1, Some(5))] };
        let (out, rec) = RowStates::new(Some(seed)).substitute(&state, &side, &copy);
        assert_eq!(out, [row(1, 0, Some(1)), row(2, 1, None)]);
        assert_eq!((rec.take, rec.base), (None, RowsBaseRec::Since { frame: Frame(8), take: 1 }));
        assert_eq!(rec.rows, [row(2, 1, None), row(3, 2, Some(3))]);
        let (_, full) = RowStates::new(None).substitute(&state, &side, &copy);
        assert_eq!((full.base, full.rows), (RowsBaseRec::Full, vec![row(1, 0, Some(1)), row(3, 2, Some(3))]));
    }

    /// A row that differs at K between the base and the live history (another value, or in one alone) seeds the object
    /// its key names (@fable-reviewer's change 1).
    #[test]
    fn an_object_whose_table_row_differs_at_k_seeds_it() {
        let live = [row(1, 0, Some(1)), row(2, 1, Some(2)), row(4, 3, Some(4))];
        let base = [row(1, 0, Some(1)), row(2, 1, Some(5)), row(3, 2, Some(3))];
        assert_eq!(row_seeds(&base, &live), [id(2), id(3), id(4)].into());
        assert!(row_seeds(&live, &live).is_empty());
    }
}
