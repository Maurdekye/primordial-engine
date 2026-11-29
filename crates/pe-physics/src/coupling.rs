//! Re-solve step 4, track P: the couplings between objects' futures, for the replica's reach (track R; agreed with
//! @engine-architect). Opt-in ([`PhysicsWorld::set_couplings`]), local, outside
//! every image, digest and hash, and read-only for the physics: on or off, every result is the same.
//!
//! A coupling is a pair of objects, lower id first. Static bodies (the ground, the grab anchor) are never in one.
//! - **Links** (Box3D's coupling log, `box3d_rust::coupling`): a contact from its creation to its destruction,
//!   touching or not; a joint; and an island link, which keeps a gone contact or joint until the split that puts its
//!   two bodies in different islands (or until one of them goes). Each pair begins at its first link and ends at its
//!   last. So at any moment the closure of the active pairs over a body holds its whole island.
//! - **Reads**, for one frame only: a player's move (its probe, plane and cast queries, its shoves and weight, and
//!   its step out of other players) couples the player to every object its query volumes may have met: every
//!   non-static object whose fat box meets the box around the whole move, and every other player near it [I: a
//!   superset of what the queries see, by construction].

use std::collections::{BTreeMap, BTreeSet};

use box3d_rust::coupling::{active_couplings, disable_couplings, enable_couplings, take_couplings, take_sweep_reads};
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
    fn of(a: Aabb) -> Bounds {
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

    /// A player's move read the world inside `area` (Box3D's broad-phase boxes) and the players in `players` (those its
    /// step out of others found overlapping): each such object is coupled to `player` for this frame.
    pub(crate) fn note_move_reads(&mut self, player: ObjectId, area: Aabb, players: &[ObjectId]) {
        if self.couplings.is_none() {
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
        let log = self.couplings.as_mut().unwrap();
        log.read.extend(met.into_iter().map(|o| ordered(player, o)));
        log.areas.push((player, Bounds::of(area)));
    }

    /// Each non-static body's box now, by object: the union of its shapes' fat boxes (`World::fat_aabbs`) and their
    /// boxes in the broad-phase tree, which is what any pair or query with it is found from. A body with no shape has
    /// none. In object id order, never the tree's order. Read-only, and on or off the coupling log.
    pub fn body_boxes(&self) -> BTreeMap<ObjectId, Bounds> {
        let world = &self.world;
        let mut out = BTreeMap::new();
        for (&id, b) in &self.bodies {
            let body = &world.bodies[(b.index1 - 1) as usize];
            if body.set_index == box3d_rust::solver_set::STATIC_SET {
                continue;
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
            if let Some(a) = acc {
                out.insert(id, a);
            }
        }
        out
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
