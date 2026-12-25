//! Re-solve step 4, track P: the couplings between objects' futures, for the replica's reach (track R; agreed with
//! @engine-architect). Opt-in ([`PhysicsWorld::set_couplings`]), local, outside
//! every image, digest and hash, and read-only for the physics: on or off, every result is the same.
//!
//! A coupling is a pair of objects, lower id first. Static bodies (the ground, the grab anchor) are never in one.
//! - **Links** (Box3D's coupling log, `box3d_rust::coupling`): a contact from its creation to its destruction,
//!   touching or not; a joint; and an island link, which keeps a gone contact or joint until the split that puts its
//!   two bodies in different islands (or until one of them goes; what it joined then gets links of its own). Each pair
//!   begins at its first link and ends at its last. So at any moment the closure of the active pairs over a body holds
//!   its whole island.
//! - **Reads**, for one frame only: a player's move (its probe, plane and cast queries, its shoves and weight, and
//!   its step out of other players) couples the player to every object its query volumes may have met: every
//!   non-static object whose fat box meets the box around the whole move, and every other player near it [I: a
//!   superset of what the queries see, by construction].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use box3d_rust::coupling::{
    CouplingLog, active_couplings, check_coupling_log, coupling_generation, coupling_links, disable_couplings,
    disable_moves, enable_couplings, enable_moves, put_coupling_log, set_coupling_links, take_couplings, take_moves,
    take_sweep_reads,
};
use box3d_rust::math_functions::Aabb;
use box3d_rust::types::BodyType;
use box3d_rust::world::world_overlap_aabb;

use crate::world::PhysicsWorld;
use pe_core::ids::ObjectId;

/// A box, lower corner then upper, in the physics' frame (Box3D's broad-phase boxes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub lower: [f32; 3],
    pub upper: [f32; 3],
}

impl Bounds {
    pub(crate) fn of(a: Aabb) -> Bounds {
        Bounds {
            lower: [a.lower_bound.x, a.lower_bound.y, a.lower_bound.z],
            upper: [a.upper_bound.x, a.upper_bound.y, a.upper_bound.z],
        }
    }

    /// The smallest box holding both.
    pub fn union(self, o: Bounds) -> Bounds {
        Bounds {
            lower: std::array::from_fn(|i| self.lower[i].min(o.lower[i])),
            upper: std::array::from_fn(|i| self.upper[i].max(o.upper[i])),
        }
    }

    /// Whether the two boxes meet (touching counts).
    pub fn overlaps(&self, o: &Bounds) -> bool {
        (0..3).all(|i| self.lower[i] <= o.upper[i] && o.lower[i] <= self.upper[i])
    }
}

/// A row of the proxy-move log ([`PhysicsWorld::take_moves`]): shape `place` of `object`'s body (its place on the
/// body, from 1, as in its canonical key) took the fat box `bounds`; or, with `place` 0 and no `bounds`, the body was
/// removed (every shape of it gone).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapeMove {
    pub object: ObjectId,
    pub place: u32,
    pub bounds: Option<Bounds>,
}

/// What changed in the couplings since the last [`PhysicsWorld::couplings_changed`] (or since they were switched on).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Couplings {
    /// Pairs whose first link came, in the order they came.
    pub began: Vec<(ObjectId, ObjectId)>,
    /// Pairs whose last link went, in the order they went. A pair can be in both `began` and `ended`: it was coupled
    /// for part of the time between the two calls.
    pub ended: Vec<(ObjectId, ObjectId)>,
    /// Transient dependencies from player moves and swept pairs, sorted, each once.
    pub read: Vec<(ObjectId, ObjectId)>,
    /// Each player's move area during the time, in the order the moves ran: the box its reads covered (see `read`).
    /// For the reach's box record (track R, L4), which needs where a move could read, not only what it met.
    pub areas: Vec<(ObjectId, Bounds)>,
}

/// The coupling log's lasting state by object (re-solve step 4, L4's (a), agreed with @engine-architect): each coupled
/// pair's number of links and the pending links, as the log held them. A saved image or keyframe carries it (in no
/// bytes, digest or hash), and a restore of that image puts it back, so the log is never seeded again from the whole
/// world: a restore costs no seed, and the put-back log goes on exactly as the saved one would have, pending links
/// included. Kept as the log holds it, by Box3D body slot, with the slots' objects then, so a save copies the links
/// and nothing else (L4's (a'), timed: naming every link by object at each save cost most of the log's live-loop
/// time); a put-back into the same slots takes them as they are, and one into other slots (a grouped restore that
/// moved bodies) maps them by object. [`Self::links`] and [`Self::pending`] give them by object. Shared between saves
/// while the log hasn't changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CouplingState {
    /// Each coupled pair of slots, in pair order, and its number of links.
    links: Vec<((i32, i32), u32)>,
    /// The pending links, in the log's order.
    pending: Vec<(i32, i32)>,
    /// Each slot's object when saved (shared by every save under one bodies generation).
    slots: Arc<Vec<Option<ObjectId>>>,
    /// The log's generation then (`box3d_rust::coupling::CouplingLinks`).
    generation: u64,
}

impl CouplingState {
    fn object(&self, slot: i32) -> Option<ObjectId> {
        self.slots.get(slot as usize).copied().flatten()
    }

    /// The coupled pairs by object, each lower id first, in pair order, with their numbers of links (a pair naming a
    /// slot with no object is left out; never expected).
    pub fn links(&self) -> Vec<((ObjectId, ObjectId), u32)> {
        let mut out: Vec<_> = (self.links.iter())
            .filter_map(|&((a, b), n)| Some((ordered(self.object(a)?, self.object(b)?), n)))
            .collect();
        out.sort_unstable();
        out
    }

    /// The pending links by object, each lower id first, in the log's order.
    pub fn pending(&self) -> Vec<(ObjectId, ObjectId)> {
        (self.pending.iter()).filter_map(|&(a, b)| Some(ordered(self.object(a)?, self.object(b)?))).collect()
    }
}

/// What the coupling log's snapshots and put-backs cost this world so far (L4's (a), timed for the live-loop budget):
/// snapshots built (a save whose log changed since the last one) and their wall time, and put-backs and theirs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CouplingCosts {
    pub snapshots: u64,
    pub snapshot_ns: u64,
    pub put_backs: u64,
    pub put_back_ns: u64,
    /// Put-backs into other slots than the saved ones, mapped by object.
    pub remapped: u64,
    /// Of the put-backs' time: mapping the saved links to this world's slots, and setting them in Box3D's log.
    pub put_back_map_ns: u64,
    pub put_back_set_ns: u64,
}

impl CouplingCosts {
    /// Adds another world's, whose place this one takes ([`PhysicsWorld::take_place_of`]).
    pub(crate) fn add(&mut self, other: &CouplingCosts) {
        let CouplingCosts {
            snapshots,
            snapshot_ns,
            put_backs,
            put_back_ns,
            remapped,
            put_back_map_ns,
            put_back_set_ns,
        } = other;
        self.snapshots += snapshots;
        self.snapshot_ns += snapshot_ns;
        self.put_backs += put_backs;
        self.put_back_ns += put_back_ns;
        self.remapped += remapped;
        self.put_back_map_ns += put_back_map_ns;
        self.put_back_set_ns += put_back_set_ns;
    }
}

/// A coupling log taken out for a scratch region ([`PhysicsWorld::suspend_couplings`]).
#[must_use = "put it back with resume_couplings"]
pub struct SuspendedCouplings {
    log: Option<Box<CouplingLog>>,
    logged: Option<Couplings>,
    cache: Option<Arc<CouplingState>>,
    /// The proxy-move log and its pending removal rows, out too (a scratch re-step logs no moves of its own).
    moves: Option<Box<box3d_rust::coupling::MoveLog>>,
    gone: Vec<ObjectId>,
}

fn ordered(a: ObjectId, b: ObjectId) -> (ObjectId, ObjectId) {
    if a < b { (a, b) } else { (b, a) }
}

impl PhysicsWorld {
    /// Switches the coupling log on or off. On: from the world as it is, every contact and joint between two
    /// non-static objects is active, and so is each island as a whole (whatever joined it before isn't known, so it
    /// counts as coupled until it splits); [`Self::couplings_changed`] starts empty. Switching on again starts over.
    /// Off: everything is forgotten. Changes nothing in the physics.
    pub fn set_couplings(&mut self, on: bool) {
        if on {
            enable_couplings(&mut self.world);
            self.couplings = Some(Couplings::default());
        } else {
            disable_couplings(&mut self.world);
            self.couplings = None;
        }
    }

    /// Switches the proxy-move log on or off (re-solve step 4, L4's ghost boxes; `box3d_rust::coupling::MoveLog`):
    /// each time a non-static shape's fat box moves in the broad phase, its object and the new box. Changes nothing in
    /// the physics. Off: everything is forgotten.
    pub fn set_moves(&mut self, on: bool) {
        self.gone_moves.clear();
        if on {
            enable_moves(&mut self.world);
        } else {
            disable_moves(&mut self.world);
        }
    }

    /// The proxy moves since the last call (or since [`Self::set_moves`]), sorted by (object, place) so neither the
    /// broad phase's traversal order (history, not content) nor a body's shape order decides them: a row whenever a
    /// shape's fat box changed in the broad phase (Box3D's pair test reads it; a new proxy's first box included), one
    /// per shape per pair update, and a removal row ([`ShapeMove`], place 0) for each body [`Self::remove_body`]
    /// destroyed meanwhile. Call it after each step, while the shapes are still the ones that moved. Empty when off.
    pub fn take_moves(&mut self) -> Vec<ShapeMove> {
        let moves = take_moves(&mut self.world);
        let world = &self.world;
        let mut rows: Vec<ShapeMove> = moves
            .into_iter()
            .filter_map(|(shape, aabb)| {
                let s = world.shapes.get(shape as usize)?;
                let object = *self.objects.get(&(s.body_id + 1))?;
                // A box row's place counts from 1 (a keyed shape): place 0 is the removal row's (@vdw-physics).
                debug_assert!(s.canonical_key.1 >= 1, "a move row of an unkeyed shape: canonical rules off");
                Some(ShapeMove { object, place: s.canonical_key.1, bounds: Some(Bounds::of(aabb)) })
            })
            .collect();
        rows.extend(self.gone_moves.drain(..).map(|object| ShapeMove { object, place: 0, bounds: None }));
        rows.sort_by_key(|r| (r.object, r.place));
        rows
    }

    /// The log's lasting state now, by object, shared with the last one taken while the log hasn't changed; `None`
    /// when off (or, never expected, when a coupled body has no object).
    pub fn coupling_state(&mut self) -> Option<Arc<CouplingState>> {
        let generation = coupling_generation(&self.world)?;
        if let Some(c) = self.coupling_cache.as_ref().filter(|c| c.generation == generation) {
            return Some(Arc::clone(c));
        }
        let t = std::time::Instant::now();
        let raw = coupling_links(&self.world)?;
        let slots = self.slot_table();
        let state = Arc::new(CouplingState { links: raw.links, pending: raw.pending, slots, generation });
        self.coupling_cache = Some(Arc::clone(&state));
        self.coupling_costs.snapshots += 1;
        self.coupling_costs.snapshot_ns += t.elapsed().as_nanos() as u64;
        Some(state)
    }

    /// After a restore that ran with the log taken out (`log`, `None` when it was off): on success, the log is
    /// `saved` put back on this world's bodies, or, with nothing saved (a transfer, an image saved with the log
    /// off), seeded from the world as [`Self::set_couplings`] does ([`Self::coupling_reseeds`] counts those). On
    /// failure the old log goes back as it was. In debug, the put-back log is checked against the world
    /// (`box3d_rust::coupling::check_coupling_log`).
    pub(crate) fn after_restore(
        &mut self,
        log: Option<Box<CouplingLog>>,
        ok: bool,
        saved: Option<&Arc<CouplingState>>,
    ) {
        if log.is_none() {
            return;
        }
        if !ok {
            put_coupling_log(&mut self.world, log);
            return;
        }
        let t = std::time::Instant::now();
        let now = self.slot_table();
        // The same slots hold the same objects: the saved links are this world's as they are. The condition is exact
        // (the very table, or an equal one), never a guess.
        let same_slots = saved.is_some_and(|s| Arc::ptr_eq(&s.slots, &now) || *s.slots == *now);
        let mapped = saved.and_then(|s| {
            if same_slots {
                return Some((std::borrow::Cow::Borrowed(&s.links[..]), std::borrow::Cow::Borrowed(&s.pending[..])));
            }
            self.coupling_costs.remapped += 1;
            let tm = std::time::Instant::now();
            // Each saved slot's slot now, through its object: one lookup per body, not one per link end.
            let bodies = &self.bodies;
            let now_slot: Vec<i32> =
                s.slots.iter().map(|o| o.and_then(|o| bodies.get(&o)).map_or(-1, |b| b.index1 - 1)).collect();
            let slot = |x: i32| usize::try_from(x).ok().and_then(|x| now_slot.get(x)).copied().filter(|&y| y >= 0);
            let pair = |&(a, b): &(i32, i32)| {
                let (x, y) = (slot(a)?, slot(b)?);
                Some((x.min(y), x.max(y)))
            };
            // Unsorted: Box3D's log keeps its links in a map, so their order here doesn't matter.
            let links = s.links.iter().map(|(p, n)| Some((pair(p)?, *n))).collect::<Option<Vec<_>>>()?;
            let pending = s.pending.iter().map(pair).collect::<Option<Vec<_>>>()?;
            self.coupling_costs.put_back_map_ns += tm.elapsed().as_nanos() as u64;
            Some((std::borrow::Cow::Owned(links), std::borrow::Cow::Owned(pending)))
        });
        match (saved, mapped) {
            (Some(s), Some((links, pending))) => {
                let ts = std::time::Instant::now();
                set_coupling_links(&mut self.world, &links, &pending, s.generation);
                self.coupling_costs.put_back_set_ns += ts.elapsed().as_nanos() as u64;
                self.coupling_cache = Some(Arc::clone(s));
            }
            _ => {
                enable_couplings(&mut self.world);
                self.coupling_reseeds += 1;
                self.coupling_cache = None;
            }
        }
        self.couplings = Some(Couplings::default());
        self.coupling_costs.put_backs += 1;
        self.coupling_costs.put_back_ns += t.elapsed().as_nanos() as u64;
        if cfg!(debug_assertions)
            && let Err(e) = check_coupling_log(&self.world)
        {
            panic!("the coupling log put back after a restore doesn't match the world: {e}");
        }
    }

    /// Takes the coupling log and the proxy-move log out, with what each logged since it was last read, until
    /// [`Self::resume_couplings`]:
    /// for a scratch region (a re-step off the live history, restored back to the live image after), which then
    /// neither writes the log nor pays for it, and whose restores neither put back nor seed one. O(1).
    pub fn suspend_couplings(&mut self) -> SuspendedCouplings {
        SuspendedCouplings {
            log: box3d_rust::coupling::take_coupling_log(&mut self.world),
            logged: self.couplings.take(),
            cache: self.coupling_cache.take(),
            moves: self.world.moves.take(),
            gone: std::mem::take(&mut self.gone_moves),
        }
    }

    /// Puts back the log [`Self::suspend_couplings`] took, as it was. The caller restored the state it was taken at.
    pub fn resume_couplings(&mut self, s: SuspendedCouplings) {
        put_coupling_log(&mut self.world, s.log);
        self.couplings = s.logged;
        self.coupling_cache = s.cache;
        self.world.moves = s.moves;
        self.gone_moves = s.gone;
    }

    /// A restore replaced the history the proxy-move log was logging: when on, it starts over, its rows and pending
    /// removal rows forgotten (they were the replaced history's), as [`Self::set_moves`] switching it on does. Called
    /// on every restore's success (`restore_through`, `put_groups_back`), so neither a live rewind nor a scratch
    /// region that ends in a restore leaves rows of a history no longer the world's (@vdw-physics's review).
    pub(crate) fn restart_moves(&mut self) {
        if self.world.moves.is_some() {
            enable_moves(&mut self.world);
        }
        self.gone_moves.clear();
        self.forget_went_on();
    }

    /// Each Box3D body slot's object now, shared until the bodies change (a new bodies generation).
    fn slot_table(&mut self) -> Arc<Vec<Option<ObjectId>>> {
        if self.slot_objects.0 != self.bodies_gen || self.slot_objects.1.len() != self.world.bodies.len() {
            let mut table = vec![None; self.world.bodies.len()];
            for (index1, id) in self.objects.iter() {
                if let Some(t) = table.get_mut((index1 - 1) as usize) {
                    *t = Some(id);
                }
            }
            self.slot_objects = (self.bodies_gen, Arc::new(table));
        }
        Arc::clone(&self.slot_objects.1)
    }

    /// What the coupling log's snapshots and put-backs cost so far.
    pub fn coupling_costs(&self) -> CouplingCosts {
        self.coupling_costs
    }

    /// How many restores seeded the coupling log afresh because their image carried no saved log (a transfer, an
    /// image saved with the log off).
    pub fn coupling_reseeds(&self) -> u64 {
        self.coupling_reseeds
    }

    /// Whether the coupling log is on.
    pub fn couplings_on(&self) -> bool {
        self.couplings.is_some()
    }

    /// What changed since the last call (or since [`Self::set_couplings`]): steps, moves, added and removed joints,
    /// removed bodies and groups. Call it after each step; empty when off.
    pub fn couplings_changed(&mut self) -> Couplings {
        self.drain_couplings();
        let mut out = self.couplings.as_mut().map(std::mem::take).unwrap_or_default();
        out.read.sort_unstable();
        out.read.dedup();
        out
    }

    /// The pairs coupled now by links, sorted (a keyframe's base for the reach). Reads never stay, so none are here.
    /// Empty when off.
    pub fn couplings_active(&self) -> Vec<(ObjectId, ObjectId)> {
        let mut out: Vec<_> = active_couplings(&self.world)
            .into_iter()
            .filter_map(|(a, b)| Some(ordered(*self.objects.get(&(a + 1))?, *self.objects.get(&(b + 1))?)))
            .collect();
        out.sort_unstable();
        out
    }

    /// Moves Box3D's logged pairs into the object-keyed log. Called after every Box3D call that can make or destroy a
    /// link, while the bodies involved still have their objects.
    pub(crate) fn drain_couplings(&mut self) {
        if self.couplings.is_none() {
            return;
        }
        let (began, ended) = take_couplings(&mut self.world);
        let sweep_reads = take_sweep_reads(&mut self.world);
        let objects = &self.objects;
        let name = |pairs: Vec<(i32, i32)>| -> Vec<(ObjectId, ObjectId)> {
            pairs
                .into_iter()
                .filter_map(|(a, b)| Some(ordered(*objects.get(&(a + 1))?, *objects.get(&(b + 1))?)))
                .collect()
        };
        let (began, ended) = (name(began), name(ended));
        let log = self.couplings.as_mut().unwrap();
        log.began.extend(began);
        log.ended.extend(ended);
        log.read.extend(name(sweep_reads));
    }

    /// Whether what a player's move reads is noted at all.
    pub(crate) fn notes_reads(&self) -> bool {
        self.couplings.is_some() || self.looked.is_some() || self.waits.is_some()
    }

    /// A player's move read the world inside `area` (Box3D's broad-phase boxes) and the players in `players` (those its
    /// step out of others found overlapping): each such object is coupled to `player` for this frame.
    pub(crate) fn note_move_reads(&mut self, player: ObjectId, area: Aabb, players: &[ObjectId]) {
        if !self.notes_reads() {
            return;
        }
        let world = &self.world;
        let mut met: BTreeSet<ObjectId> = players.iter().copied().filter(|&o| o != player).collect();
        world_overlap_aabb(world, area, &box3d_rust::types::default_query_filter(), |shape| {
            let body = box3d_rust::shape::shape_get_body(world, shape);
            if box3d_rust::body::body_get_type(world, body) != BodyType::Static
                && let Some(&o) = self.objects.get(&body.index1)
                && o != player
            {
                met.insert(o);
            }
            true
        });
        if let Some(looked) = &mut self.looked {
            looked.looks.push(crate::looked::Look { object: player, bounds: Bounds::of(area), opens: true });
        }
        let joined = met.iter().copied().chain([player]).collect();
        self.note_links(crate::looked::Links { joined: vec![joined], ..Default::default() });
        if let Some(log) = &mut self.couplings {
            log.read.extend(met.into_iter().map(|o| ordered(player, o)));
            log.areas.push((player, Bounds::of(area)));
        }
    }

    /// Each non-static body's box now, by object: the union of its shapes' fat boxes (`World::fat_aabbs`) and their
    /// boxes in the broad-phase tree, which is what any pair or query with it is found from. A body with no shape has
    /// none. In object id order, never the tree's order. Read-only, and on or off the coupling log.
    pub fn body_boxes(&self) -> BTreeMap<ObjectId, Bounds> {
        self.bodies.keys().filter_map(|&id| Some((id, self.body_box(id)?))).collect()
    }

    /// One non-static body's box, as [`Self::body_boxes`] has it.
    pub fn body_box(&self, id: ObjectId) -> Option<Bounds> {
        let world = &self.world;
        let body = &world.bodies[(self.bodies.get(&id)?.index1 - 1) as usize];
        if body.set_index == box3d_rust::solver_set::STATIC_SET {
            return None;
        }
        let mut acc: Option<Bounds> = None;
        let mut s = body.head_shape_id;
        while s != box3d_rust::core::NULL_INDEX {
            let shape = &world.shapes[s as usize];
            let tree = &world.broad_phase.trees[box3d_rust::broad_phase::proxy_type(shape.proxy_key) as usize];
            let tree_box = Bounds::of(tree.aabb(box3d_rust::broad_phase::proxy_id(shape.proxy_key)));
            let one = Bounds::of(world.fat_aabbs[s as usize]).union(tree_box);
            acc = Some(acc.map_or(one, |a| a.union(one)));
            s = shape.next_shape_id;
        }
        acc
    }

    /// The islands now: each one's non-static bodies by object, in id order, and the islands in order of their least
    /// object. A non-static body in no island (a disabled one) is an island of its own. Read-only.
    pub fn islands(&self) -> Vec<Vec<ObjectId>> {
        let world = &self.world;
        let mut by_island: BTreeMap<i32, Vec<ObjectId>> = BTreeMap::new();
        let mut alone = Vec::new();
        for (&id, b) in &self.bodies {
            let body = &world.bodies[(b.index1 - 1) as usize];
            if body.set_index == box3d_rust::solver_set::STATIC_SET {
                continue;
            }
            if body.island_id == box3d_rust::core::NULL_INDEX {
                alone.push(vec![id]);
            } else {
                by_island.entry(body.island_id).or_default().push(id);
            }
        }
        let mut out: Vec<Vec<ObjectId>> = by_island.into_values().chain(alone).collect();
        for i in &mut out {
            i.sort();
        }
        out.sort();
        out
    }
}
