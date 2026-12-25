//! Where a step looked, for a machine that holds only a part of the world (regions, step 3a). Opt-in
//! ([`PhysicsWorld::set_looking`]), in no image or hash, and read-only for the physics: on or off, every result is the same.
//!
//! **The rule:** a step was exact for everything held if each box in [`Looked::looks`] lies in places that are held whole,
//! which means every body with a box reaching into them, its group with it. A body's outcome can depend on one it has no
//! contact with only by finding it in one of these boxes. What comes in from a place that isn't held isn't among them: it
//! looks for itself, where it is held.
//!
//! Physics knows no places: the caller asks its map. Where a box reaches into one that isn't here, the body's outcome is
//! open from that step on, if the look [opens](Look::opens) it, and so is what it may have acted on
//! ([`PhysicsWorld::joined_to`]).
//!
//! Not covered are questions a caller asks between steps ([`PhysicsWorld::static_in_way`],
//! [`PhysicsWorld::nearest_point`]): it knows itself where it asks.

use std::collections::{BTreeMap, BTreeSet};

use box3d_rust::contact::contact_flags;
use box3d_rust::core::NULL_INDEX;
use box3d_rust::id::BodyId;
use box3d_rust::joint::joint_get_body_a;
use box3d_rust::math_functions::{Aabb, Vec3};
use box3d_rust::step_log::{bodies_moved, bodies_reaching, set_step_log, statics_reaching};
use box3d_rust::types::BodyType;
use pe_core::ids::ObjectId;

use crate::coupling::Bounds;
use crate::world::{Carried, PhysicsWorld, Rider};

/// A box in which something to touch was searched for `object`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub object: ObjectId,
    pub bounds: Bounds,
    /// Whether what lies there can change what becomes of `object`: not of a lift or a hand, which nothing it meets moves.
    /// Such a look only says where it comes to, for whoever has to hear of it: what it pushes there looks for itself, where
    /// it is held.
    pub opens: bool,
}

/// What the steps and player moves since the last [`PhysicsWorld::take_looked`] did ([module docs](self)).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Looked {
    /// In any order, some perhaps twice. Only what moved looks, so a body at rest has none.
    pub looks: Vec<Look>,
    /// Pairs whose touch began.
    pub(crate) touched: Vec<[ObjectId; 2]>,
    pub(crate) links: Links,
}

impl Looked {
    /// Everything that met something new: a touch began, or one read or hit the other on its way. In id order.
    ///
    /// Whoever computed the step tells of these too, besides what looked, to those who hold them and have them open: something
    /// that hasn't left its box doesn't look, and may touch what the others hold while it is elsewhere with them.
    pub fn met(&self) -> BTreeSet<ObjectId> {
        self.links.joined.iter().flatten().chain(self.touched.iter().flatten()).copied().collect()
    }
}

/// Who hung on whom in a step, or in the player moves before it, with nothing to show for it in the world after it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Links {
    /// The islands a step split, whole: one fell asleep and woke together until then.
    pub(crate) split: Vec<Vec<ObjectId>>,
    /// Objects that met with nothing to show for it now: what fast bodies could meet on their way, what a player's move read,
    /// and touches of a wall that ended.
    pub(crate) joined: Vec<Vec<ObjectId>>,
    /// The one hangs on the other: a hand on the player who carries it, and a player on a hand that holds something, which
    /// pulls on their body.
    pub(crate) follows: Vec<(ObjectId, ObjectId)>,
}

impl Links {
    /// The split islands, then what met.
    pub(crate) fn groups(&self) -> impl Iterator<Item = &Vec<ObjectId>> {
        self.split.iter().chain(&self.joined)
    }

    pub(crate) fn add(&mut self, other: Links) {
        self.split.extend(other.split);
        self.joined.extend(other.joined);
        self.follows.extend(other.follows);
    }
}

impl PhysicsWorld {
    /// Switches the noting of looks on (starting over) or off.
    pub fn set_looking(&mut self, on: bool) {
        self.looked = on.then(Looked::default);
        self.set_links_noted();
    }

    /// Box3D's log is on while anything here reads it, and starts over.
    pub(crate) fn set_links_noted(&mut self) {
        let on = self.looked.is_some() || self.waits.is_some();
        set_step_log(&mut self.world, on);
    }

    /// Notes `links` for whoever reads them.
    pub(crate) fn note_links(&mut self, links: Links) {
        if let Some(w) = &mut self.waits {
            w.note(links.clone());
        }
        if let Some(looked) = &mut self.looked {
            looked.links.add(links);
        }
    }

    /// Whether looks are noted.
    pub fn looking(&self) -> bool {
        self.looked.is_some()
    }

    /// Every box searched since the last call, by the steps and the players' moves. Call it after each step. Empty when off.
    pub fn take_looked(&mut self) -> Looked {
        self.looked.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Notes who hung on whom in a step of [`Self::step_carrying`].
    pub(crate) fn note_carried(&mut self, carried: &[Carried], riders: &[Rider]) {
        if self.looked.is_none() && self.waits.is_none() {
            return;
        }
        let mut follows: Vec<_> = riders.iter().map(|r| (r.hand, r.player)).collect();
        for c in carried {
            let held_by = self.joints.get(&c.hold).map(|j| joint_get_body_a(&self.world, j.id).index1);
            follows.extend(held_by.and_then(|b| self.objects.get(&b)).map(|&player| (player, c.hand)));
        }
        self.note_links(Links { follows, ..Links::default() });
    }

    /// Debug builds: the searches a player's move makes from here on, if looks are noted.
    #[cfg(debug_assertions)]
    pub(crate) fn watch_reads(&self) -> Option<box3d_rust::step_log::Watch> {
        self.looked.is_some().then(box3d_rust::step_log::Watch::new)
    }

    /// Names what Box3D logged in a step, or as a body is removed, while the bodies still have their objects.
    pub(crate) fn drain_step_log(&mut self) {
        if self.looked.is_none() && self.waits.is_none() {
            return;
        }
        // Emptied and put back, so that it keeps its room.
        let Some(mut log) = self.world.step_log.take() else { return };
        let name = |b: i32| self.objects.get(&(b + 1)).copied();
        let look = |(b, a): (i32, Aabb)| {
            let object = name(b);
            debug_assert!(object.is_some(), "a body with no object looked at {a:?}");
            let object = object?;
            // As `is_moved`, without looking the body up by its object.
            let dynamic = self.world.bodies[b as usize].type_ == BodyType::Dynamic;
            Some(Look { object, bounds: Bounds::of(a), opens: dynamic || self.players.contains_key(&object) })
        };
        let mut looks = Vec::with_capacity(log.looks.len());
        looks.extend(log.looks.drain(..).filter_map(look));
        let split: Vec<Vec<ObjectId>> =
            log.split.drain(..).map(|bodies| bodies.into_iter().filter_map(name).collect()).collect();
        let joined: Vec<Vec<ObjectId>> =
            log.met.drain(..).map(|(a, b)| [a, b].into_iter().filter_map(name).collect()).collect();
        let touched: Vec<[ObjectId; 2]> =
            log.touched.drain(..).filter_map(|(a, b)| Some([name(a)?, name(b)?])).collect();
        if let Some(looked) = &mut self.looked {
            // Mostly the only step since they were taken.
            if looked.looks.is_empty() {
                looked.looks = looks;
            } else {
                looked.looks.extend(looks);
            }
            looked.touched.extend(touched);
        }
        self.world.step_log = Some(log);
        self.note_links(Links { split, joined, follows: Vec::new() });
    }

    /// `ids` and everything whose outcome may hang on theirs after the steps `looked` tells of, in id order: through
    /// touching contacts, joints and islands, before each step and after it, and what fast bodies could meet on their way.
    ///
    /// **An island goes as one, whatever is in it.** A lift or a hand is moved by nothing it touches, but it is in one island
    /// with that: they sleep and wake together, and the hash is the island's. What only met one of them, without a touch, leaves
    /// it as it is; not so a player, whose move reads what is around, and a hand goes along with the player who carries it. A
    /// wall is in no island. It is there only if `ids` names it, and then passes on to all it touched: where it was itself is
    /// in question.
    ///
    /// Costs what it names, with what `looked` holds.
    pub fn joined_to(&self, ids: &[ObjectId], looked: &Looked) -> BTreeSet<ObjectId> {
        let mut out: BTreeSet<ObjectId> = ids.iter().copied().collect();
        if out.is_empty() {
            return out;
        }
        // The split islands, then what met.
        let mut of: BTreeMap<ObjectId, Vec<usize>> = BTreeMap::new();
        let groups: Vec<&Vec<ObjectId>> = looked.links.groups().collect();
        for (i, joined) in groups.iter().enumerate() {
            joined.iter().for_each(|&m| of.entry(m).or_default().push(i));
        }
        let (mut taken, mut islands) = (vec![false; groups.len()], BTreeSet::new());
        let mut left: Vec<ObjectId> = out.iter().copied().collect();
        while let Some(id) = left.pop() {
            let mut next: Vec<ObjectId> = Vec::new();
            for &i in of.get(&id).into_iter().flatten() {
                if !std::mem::replace(&mut taken[i], true) {
                    next.extend(groups[i].iter().filter(|m| i < looked.links.split.len() || self.is_moved(**m)));
                }
            }
            if let Some(b) = self.bodies.get(&id) {
                self.neighbours(b.index1 - 1, &mut islands, &mut next);
            }
            left.extend(next.into_iter().filter(|&m| self.static_body(m).is_none() && out.insert(m)));
            left.extend(looked.links.follows.iter().filter(|f| f.1 == id && out.insert(f.0)).map(|f| f.0));
        }
        out
    }

    /// Whether what `id` meets can change it: a player's move reads what is around, whatever moves their body.
    pub(crate) fn is_moved(&self, id: ObjectId) -> bool {
        let dynamic = |b: &BodyId| self.world.bodies[(b.index1 - 1) as usize].type_ == BodyType::Dynamic;
        self.bodies.get(&id).is_some_and(dynamic) || self.players.contains_key(&id)
    }

    /// The objects of body `b`'s island, if `islands` hasn't got it yet, and those it touches or is joined to.
    fn neighbours(&self, b: i32, islands: &mut BTreeSet<i32>, out: &mut Vec<ObjectId>) {
        let w = &self.world;
        let body = &w.bodies[b as usize];
        let name = |b: i32| self.objects.get(&(b + 1)).copied();
        if body.island_id != NULL_INDEX && islands.insert(body.island_id) {
            out.extend(w.islands[body.island_id as usize].bodies.iter().filter_map(|&b| name(b)));
        }
        let mut key = body.head_contact_key;
        while key != NULL_INDEX {
            let contact = &w.contacts[(key >> 1) as usize];
            if contact.flags & contact_flags::TOUCHING != 0 {
                out.extend(name(contact.edges[(1 - (key & 1)) as usize].body_id));
            }
            key = contact.edges[(key & 1) as usize].next_key;
        }
        let mut key = body.head_joint_key;
        while key != NULL_INDEX {
            let edges = &w.joints[(key >> 1) as usize].edges;
            out.extend(name(edges[(1 - (key & 1)) as usize].body_id));
            key = edges[(key & 1) as usize].next_key;
        }
    }

    /// The moving objects whose boxes changed in the last step, or were changed since, each with its whole box now, in id
    /// order: what may have come near something. The next step looks around exactly these, so [`Looked`] names them only
    /// after it. A box has some room to spare, so one that moves slowly isn't here at every step.
    ///
    /// Costs what is in it. Looks needn't be noted.
    pub fn moved_boxes(&self) -> Vec<(ObjectId, Bounds)> {
        let moved: BTreeSet<ObjectId> =
            bodies_moved(&self.world).into_iter().filter_map(|b| self.objects.get(&(b + 1)).copied()).collect();
        moved.into_iter().filter_map(|id| Some((id, self.body_box(id)?))).collect()
    }

    /// The static bodies with a box that reaches into `bounds`, in id order: what something about to move there may run into.
    /// The world's own anchor has no object and isn't named.
    pub fn fixed_reaching(&self, bounds: &Bounds) -> Vec<ObjectId> {
        let corner = |c: [f32; 3]| Vec3 { x: c[0], y: c[1], z: c[2] };
        let bounds = Aabb { lower_bound: corner(bounds.lower), upper_bound: corner(bounds.upper) };
        let mut out: Vec<ObjectId> = statics_reaching(&self.world, bounds)
            .into_iter()
            .filter_map(|b| self.objects.get(&(b + 1)).copied())
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The moving objects, at rest or not, with a box that reaches into `bounds`, in id order: before a place is dropped,
    /// what of the rest would then lean on something that isn't here.
    pub fn reaching(&self, bounds: &Bounds) -> Vec<ObjectId> {
        let corner = |c: [f32; 3]| Vec3 { x: c[0], y: c[1], z: c[2] };
        let bounds = Aabb { lower_bound: corner(bounds.lower), upper_bound: corner(bounds.upper) };
        let mut out: Vec<ObjectId> = bodies_reaching(&self.world, bounds)
            .into_iter()
            .filter_map(|b| self.objects.get(&(b + 1)).copied())
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// Debug builds: every search since `watch` began lies in `area`, the box noted for the player's move.
#[cfg(debug_assertions)]
pub(crate) fn check_reads(watch: Option<box3d_rust::step_log::Watch>, area: Option<Aabb>) {
    if let (Some(watch), Some(area)) = (watch, area) {
        let missed = watch.missed(&[area]);
        assert!(missed.is_empty(), "a player's move searched outside the box it notes, {area:?}: {missed:?}");
    }
}
