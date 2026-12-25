//! Primordial Engine fork, re-solve step 4 (route b): one group of bodies saved out of a world and put into another
//! (or back into the same world, once removed), with its solver state intact.
//!
//! A *group* is a set of dynamic or kinematic bodies closed under contacts (touching or not) and joints, apart from
//! static bodies, which it only refers to. Under `World::canonical_contact_order` a group's step depends only on the
//! group (the spike's measurements, in the step-4 groundwork's comparison on its docket item), so a group stepped in a world of
//! its own and put back gives the world a full replay would give, up to Box3D's ids and array slots.
//!
//! [`save_group`] copies the group's records whole: bodies and their sims, shapes with their fat boxes and moved
//! marks, contacts with manifolds, caches and colours, joints with their sims and colours, and the islands as sets
//! with their pending removals. [`insert_group`] makes them again in a world that lacks them, with fresh ids, every
//! cross-reference rewired, contacts and joints put back in their saved colours, the islands rebuilt as they were,
//! and asleep islands put to sleep the way Box3D does it. Bodies' and shapes' names travel by value (the target's
//! name table may lack them), and the world's `step_index` with the image (taken by `insert_group_into_fresh`). Removing a group is Box3D's own
//! `destroy_body`. The overflow colour's order needs nothing here: under the canonical rules the step sorts it.
//!
//! Not covered yet: sensors and chains (refused), mesh and compound contacts' caches beyond the clone.

use crate::math_functions::Aabb;
use crate::body::{Body, BodySim, BodyState, IDENTITY_BODY_STATE};
use crate::core::NULL_INDEX;
use crate::contact::{contact_flags, Contact};
use crate::joint::{Joint, JointSim};
use crate::shape::Shape;
use crate::solver_set::{AWAKE_SET, FIRST_SLEEPING_SET, STATIC_SET};
use crate::types::BodyType;
use crate::world::World;

/// A body a group record refers to: one of the group's own (by its place in [`GroupImage::bodies`]) or an outside
/// static body (by its place in the `statics` the caller gives).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupRef {
    Member(usize),
    Static(usize),
}

#[derive(Clone, Debug)]
pub struct GroupShape {
    pub shape: Shape,
    /// The shape's fat box (`World::fat_aabbs`, which the narrow phase reads), its box in the broad-phase tree, and
    /// whether its leaf carries the moved mark.
    pub fat: Aabb,
    pub tree_box: Aabb,
    pub moved: bool,
    /// The shape's name: the target world's name table may lack it, and pe-physics tells a mesh's back by its name.
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct GroupBody {
    pub body: Body,
    pub sim: BodySim,
    /// The awake state; `None` for a body in a sleeping set.
    pub state: Option<BodyState>,
    /// In the body's shape list order.
    pub shapes: Vec<GroupShape>,
    /// The body's name.
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct GroupContact {
    pub contact: Contact,
    /// Each side's body, and the shape's place on that body's shape list.
    pub a: (GroupRef, usize),
    pub b: (GroupRef, usize),
}

#[derive(Clone, Debug)]
pub struct GroupJoint {
    pub joint: Joint,
    pub sim: JointSim,
    pub a: GroupRef,
    pub b: GroupRef,
}

#[derive(Clone, Debug)]
pub struct GroupIsland {
    /// Members, in the island's body order.
    pub bodies: Vec<usize>,
    pub constraint_remove_count: i32,
    pub asleep: bool,
    /// It stands still (`crate::solver_set::stand_still`): awake in every other record of the image, as when it stopped. Local:
    /// in no hash or bytes.
    pub stands: bool,
}

/// One group's solver state, with no Box3D id in it that [`insert_group`] reads.
#[derive(Clone, Debug, Default)]
pub struct GroupImage {
    pub bodies: Vec<GroupBody>,
    pub contacts: Vec<GroupContact>,
    pub joints: Vec<GroupJoint>,
    pub islands: Vec<GroupIsland>,
    /// The saved world's `step_index`: the canonical swept pass rotates each island's start by it, so a group stepped
    /// in another world steps as in the saved one only at the same index ([`insert_group`]).
    pub step_index: u64,
}

impl GroupImage {
    /// Its size in memory, in bytes: every record, the vectors they own (shapes, materials, manifolds, a mesh
    /// contact's triangle cache, islands' member lists) and names. Hull and mesh data are shared with the world and
    /// not counted.
    pub fn bytes(&self) -> usize {
        use std::mem::size_of;
        let shape = |s: &GroupShape| {
            size_of::<GroupShape>()
                + s.name.len()
                + s.shape.materials.len() * size_of::<crate::geometry::types::SurfaceMaterial>()
        };
        let body = |b: &GroupBody| size_of::<GroupBody>() + b.name.len() + b.shapes.iter().map(shape).sum::<usize>();
        let contact = |c: &GroupContact| {
            let mesh = match &c.contact.geometry {
                crate::contact::ContactGeometry::Mesh(m) => {
                    m.triangle_cache.len() * size_of::<crate::contact::TriangleCache>()
                }
                crate::contact::ContactGeometry::Convex(_) => 0,
            };
            size_of::<GroupContact>() + c.contact.manifolds.len() * size_of::<crate::manifold::Manifold>() + mesh
        };
        size_of::<GroupImage>()
            + self.bodies.iter().map(body).sum::<usize>()
            + self.contacts.iter().map(contact).sum::<usize>()
            + self.joints.len() * size_of::<GroupJoint>()
            + self.islands.iter().map(|i| size_of::<GroupIsland>() + i.bodies.len() * size_of::<usize>()).sum::<usize>()
    }
}

/// Why a group can't be saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupError {
    /// A record joins a member to a non-static body outside the group: the group isn't closed.
    NotClosed { body: i32 },
    /// A record refers to a static body the caller didn't list.
    UnlistedStatic { body: i32 },
    /// A member is a static body, or not a live body.
    BadMember { body: i32 },
    /// The group has a sensor shape or a chain (not covered yet).
    Unsupported { body: i32 },
}

/// The group around `seeds`: every non-static body reachable through contacts (touching or not), joints and island
/// membership, and the static bodies those touch, each sorted by Box3D id. Islands count because Box3D splits them
/// lazily: an island can hold bodies no contact joins any more, and it sleeps (and splits) only as a whole, so its
/// bodies' futures depend on each other until it splits [V, spike w2].
pub fn group_closure(world: &World, seeds: &[i32]) -> (Vec<i32>, Vec<i32>) {
    closure(world, seeds, false)
}

/// As [`group_closure`], through touching contacts and joints only: the reach of a change, for measurement.
pub fn touching_closure(world: &World, seeds: &[i32]) -> (Vec<i32>, Vec<i32>) {
    closure(world, seeds, true)
}

/// The groups holding `seeds`, each as [`group_closure`] of any of its members gives it, in the order the seeds first
/// name them. One table of marks serves them all: groups share no non-static body.
pub fn group_partition(world: &World, seeds: &[i32]) -> Vec<Vec<i32>> {
    with_marks(world, |seen| {
        let mut out = Vec::new();
        for &s in seeds {
            let (members, _) = flood(world, seen, &[s], false);
            if !members.is_empty() {
                out.push(members);
            }
        }
        out
    })
}

/// A mark for each body slot and each island slot, all clear at the start of each use without going over them: a slot is
/// marked when it holds the use's own number.
struct Marks {
    of: Vec<u32>,
    islands: Vec<u32>,
    now: u32,
    /// How many bodies this use asked about, each as often as it was asked: what a walk costs, for a test.
    #[cfg(test)]
    asked: usize,
}

impl Marks {
    /// Whether body `slot` was marked; it is now.
    fn mark(&mut self, slot: i32) -> bool {
        #[cfg(test)]
        {
            self.asked += 1;
        }
        std::mem::replace(&mut self.of[slot as usize], self.now) == self.now
    }

    /// Whether island `slot` was marked; it is now.
    fn mark_island(&mut self, slot: i32) -> bool {
        std::mem::replace(&mut self.islands[slot as usize], self.now) == self.now
    }
}

/// `f` with clear marks for `world`'s slots, from tables this thread keeps: a small group costs its own size, not the
/// world's (Isolation Invariance).
fn with_marks<T>(world: &World, f: impl FnOnce(&mut Marks) -> T) -> T {
    const NONE: Marks = Marks {
        of: Vec::new(),
        islands: Vec::new(),
        now: 0,
        #[cfg(test)]
        asked: 0,
    };
    thread_local! {
        static MARKS: std::cell::RefCell<Marks> = const { std::cell::RefCell::new(NONE) };
    }
    MARKS.with_borrow_mut(|m| {
        for (table, slots) in [(&mut m.of, world.bodies.len()), (&mut m.islands, world.islands.len())] {
            if table.len() < slots {
                table.resize(slots.next_power_of_two(), 0);
            }
        }
        m.now = m.now.wrapping_add(1);
        if m.now == 0 {
            m.of.fill(0);
            m.islands.fill(0);
            m.now = 1;
        }
        #[cfg(test)]
        {
            m.asked = 0;
        }
        f(m)
    })
}

fn closure(world: &World, seeds: &[i32], touching_only: bool) -> (Vec<i32>, Vec<i32>) {
    with_marks(world, |seen| flood(world, seen, seeds, touching_only))
}

/// The bodies reached from `seeds` and not marked `seen` yet, which it marks.
fn flood(world: &World, seen: &mut Marks, seeds: &[i32], touching_only: bool) -> (Vec<i32>, Vec<i32>) {
    let mut statics = Vec::new();
    let mut stack: Vec<i32> = Vec::new();
    for &s in seeds {
        if world.bodies[s as usize].set_index != STATIC_SET && !seen.mark(s) {
            stack.push(s);
        }
    }
    let mut members = Vec::new();
    while let Some(b) = stack.pop() {
        members.push(b);
        let mut others = Vec::new();
        let mut key = world.bodies[b as usize].head_contact_key;
        while key != NULL_INDEX {
            let c = &world.contacts[(key >> 1) as usize];
            if !touching_only || (c.flags & contact_flags::TOUCHING) != 0 {
                others.push(c.edges[(1 - (key & 1)) as usize].body_id);
            }
            key = c.edges[(key & 1) as usize].next_key;
        }
        let mut key = world.bodies[b as usize].head_joint_key;
        while key != NULL_INDEX {
            let j = &world.joints[(key >> 1) as usize];
            others.push(j.edges[(1 - (key & 1)) as usize].body_id);
            key = j.edges[(key & 1) as usize].next_key;
        }
        if !touching_only {
            let island = world.bodies[b as usize].island_id;
            // Once for the island, by the first of its bodies the walk comes to: once for each made a pile cost its square.
            if island != NULL_INDEX && !seen.mark_island(island) {
                others.extend(world.islands[island as usize].bodies.iter().copied());
            }
        }
        for o in others {
            if seen.mark(o) {
                continue;
            }
            if world.bodies[o as usize].set_index == STATIC_SET {
                statics.push(o);
            } else {
                stack.push(o);
            }
        }
    }
    members.sort_unstable();
    statics.sort_unstable();
    (members, statics)
}

fn shape_place(world: &World, shape_id: i32) -> usize {
    let mut x = world.bodies[world.shapes[shape_id as usize].body_id as usize].head_shape_id;
    let mut n = 0;
    while x != shape_id {
        x = world.shapes[x as usize].next_shape_id;
        n += 1;
    }
    n
}

fn shape_at(world: &World, body_id: i32, place: usize) -> i32 {
    let mut x = world.bodies[body_id as usize].head_shape_id;
    for _ in 0..place {
        x = world.shapes[x as usize].next_shape_id;
    }
    x
}

/// One body with its shapes, as an image holds it. Refused with what no image can hold (chains, sensors).
pub fn save_body(world: &World, b: i32) -> Result<GroupBody, GroupError> {
    let body = &world.bodies[b as usize];
    if body.head_chain_id != NULL_INDEX {
        return Err(GroupError::Unsupported { body: b });
    }
    let set = &world.solver_sets[body.set_index as usize];
    let sim = set.body_sims[body.local_index as usize];
    let state = crate::solver_set::state_when_stopped(world, b).copied();
    // Room for just what it holds, here and in [`save_group`]: a saved group is kept for a while, and there are many.
    let mut shapes = Vec::with_capacity(body.shape_count.max(0) as usize);
    let mut s = body.head_shape_id;
    while s != NULL_INDEX {
        let shape = &world.shapes[s as usize];
        if shape.sensor_index != NULL_INDEX {
            return Err(GroupError::Unsupported { body: b });
        }
        let tree = &world.broad_phase.trees[crate::broad_phase::proxy_type(shape.proxy_key) as usize];
        let id = crate::broad_phase::proxy_id(shape.proxy_key);
        shapes.push(GroupShape {
            shape: shape.clone(),
            fat: world.fat_aabbs[s as usize],
            tree_box: tree.aabb(id),
            moved: crate::solver_set::marked_when_stopped(world, s),
            name: world.names.find_name_with_default(shape.name_id, "").to_string(),
        });
        s = shape.next_shape_id;
    }
    let name = world.names.find_name_with_default(body.name_id, "").to_string();
    let mut body = body.clone();
    body.set_index = crate::solver_set::set_when_stopped(world, b);
    Ok(GroupBody { body, sim, state, shapes, name })
}

/// Saves the static body `b` with its shapes, for [`insert_static`]. What it touches is in no record of it: its contacts
/// and joints are the other bodies' groups', and its counts of them and its lists are left out, so what it gives changes
/// only with the body itself. A joint between two statics is in neither ([`static_joints`]).
pub fn save_static(world: &World, b: i32) -> Result<GroupBody, GroupError> {
    let is_static = world.bodies.get(b as usize).is_some_and(|body| body.id == b && body.set_index == STATIC_SET);
    if !is_static {
        return Err(GroupError::BadMember { body: b });
    }
    let mut out = save_body(world, b)?;
    if out.shapes.iter().any(|s| matches!(s.shape.geometry, crate::shape::ShapeGeometry::Compound(_))) {
        return Err(GroupError::Unsupported { body: b });
    }
    let body = &mut out.body;
    (body.contact_count, body.joint_count) = (0, 0);
    (body.head_contact_key, body.head_joint_key) = (NULL_INDEX, NULL_INDEX);
    Ok(out)
}

/// How many joints join two static bodies: no image by groups and statics holds one.
pub fn static_joints(world: &World) -> usize {
    world.solver_sets[STATIC_SET as usize].joint_sims.len()
}

/// Makes a static body as [`save_static`] gave it. Its new Box3D id. No contact comes with it: a group that touches it is
/// put in after it. A shape saved with the moved mark has it again, so its first pairs are still found.
pub fn insert_static(world: &mut World, saved: &GroupBody) -> i32 {
    let body_id = world.body_id_pool.alloc_id();
    if body_id == world.bodies.len() as i32 {
        world.bodies.push(Body::default());
    }
    let mut sim = saved.sim;
    sim.body_id = body_id;
    let set = &mut world.solver_sets[STATIC_SET as usize];
    set.body_sims.push(sim);
    let local_index = set.body_sims.len() as i32 - 1;
    fill_body(world, body_id, saved, STATIC_SET, local_index);
    insert_shapes(world, body_id, saved);
    body_id
}

/// The body record of slot `body_id`, from a saved one, with no contact, shape, joint or island yet.
fn fill_body(world: &mut World, body_id: i32, saved: &GroupBody, set_index: i32, local_index: i32) {
    let generation = world.bodies[body_id as usize].generation.wrapping_add(1);
    let name_id = world.names.add_name(&saved.name);
    let mut body = saved.body.clone();
    body.id = body_id;
    body.generation = generation;
    body.set_index = set_index;
    body.local_index = local_index;
    body.head_contact_key = NULL_INDEX;
    body.contact_count = 0;
    body.head_shape_id = NULL_INDEX;
    body.shape_count = 0;
    body.head_joint_key = NULL_INDEX;
    body.joint_count = 0;
    body.island_id = NULL_INDEX;
    body.island_index = NULL_INDEX;
    body.body_move_index = NULL_INDEX;
    body.name_id = name_id;
    world.bodies[body_id as usize] = body;
}

/// `saved`'s shapes, on the body `body_id`.
fn insert_shapes(world: &mut World, body_id: i32, saved: &GroupBody) {
    // From the last, each put at the head, so the list comes out in the saved order.
    let proxy_type = saved.body.type_;
    for gs in saved.shapes.iter().rev() {
        let shape_id = world.shape_id_pool.alloc_id();
        if shape_id == world.shapes.len() as i32 {
            world.shapes.push(Shape::default());
            world.fat_aabbs.push(gs.fat);
        }
        world.fat_aabbs[shape_id as usize] = gs.fat;
        let head = world.bodies[body_id as usize].head_shape_id;
        // A new generation, as Box3D's create gives one (bodies, contacts and joints here do too): an id of the
        // slot's previous shape, held by an event of the last step, must not name this one.
        let generation = world.shapes[shape_id as usize].generation.wrapping_add(1);
        let mut shape = gs.shape.clone();
        shape.id = shape_id;
        shape.generation = generation;
        shape.name_id = world.names.add_name(&gs.name);
        shape.body_id = body_id;
        shape.prev_shape_id = NULL_INDEX;
        shape.next_shape_id = head;
        let proxy = world.broad_phase.trees[proxy_type as usize].create_proxy_internal(
            gs.tree_box,
            shape.filter.category_bits,
            shape_id as u64,
            gs.moved,
        );
        shape.proxy_key = crate::broad_phase::proxy_key(proxy, proxy_type);
        world.shapes[shape_id as usize] = shape;
        if head != NULL_INDEX {
            world.shapes[head as usize].prev_shape_id = shape_id;
        }
        let body = &mut world.bodies[body_id as usize];
        body.head_shape_id = shape_id;
        body.shape_count += 1;
    }
}

/// Saves the group `members` (closed, as [`group_closure`] gives it), whose records may refer to `statics`.
pub fn save_group(world: &World, members: &[i32], statics: &[i32]) -> Result<GroupImage, GroupError> {
    // Each member's place, by body id: looked up, so that a save costs its group and not the world.
    let mut place: Vec<(i32, usize)> = members.iter().enumerate().map(|(i, &b)| (b, i)).collect();
    place.sort_unstable();
    let place_of = |b: i32| place.binary_search_by_key(&b, |&(m, _)| m).ok().map(|k| place[k].1);
    for &b in members {
        let body = world.bodies.get(b as usize).filter(|body| body.id == b && body.set_index != STATIC_SET);
        if body.is_none() {
            return Err(GroupError::BadMember { body: b });
        }
    }
    let refer = |b: i32| -> Result<GroupRef, GroupError> {
        if let Some(i) = place_of(b) {
            Ok(GroupRef::Member(i))
        } else if world.bodies[b as usize].set_index == STATIC_SET {
            statics.iter().position(|&s| s == b).map(GroupRef::Static).ok_or(GroupError::UnlistedStatic { body: b })
        } else {
            Err(GroupError::NotClosed { body: b })
        }
    };
    let mut image = GroupImage { step_index: world.step_index, ..GroupImage::default() };
    image.bodies.reserve_exact(members.len());
    for &b in members {
        image.bodies.push(save_body(world, b)?);
    }
    // The contacts and joints on the members' own lists, in id order, as the world's tables hold them.
    let total = |count: fn(&Body) -> i32| -> usize {
        members.iter().map(|&b| count(&world.bodies[b as usize]).max(0) as usize).sum()
    };
    let mut contacts = Vec::with_capacity(total(|b| b.contact_count));
    let mut joints = Vec::with_capacity(total(|b| b.joint_count));
    for &b in members {
        let mut key = world.bodies[b as usize].head_contact_key;
        while key != NULL_INDEX {
            contacts.push(key >> 1);
            key = world.contacts[(key >> 1) as usize].edges[(key & 1) as usize].next_key;
        }
        let mut key = world.bodies[b as usize].head_joint_key;
        while key != NULL_INDEX {
            joints.push(key >> 1);
            key = world.joints[(key >> 1) as usize].edges[(key & 1) as usize].next_key;
        }
    }
    for ids in [&mut contacts, &mut joints] {
        ids.sort_unstable();
        ids.dedup();
    }
    image.contacts.reserve_exact(contacts.len());
    image.joints.reserve_exact(joints.len());
    for c in contacts.iter().map(|&c| &world.contacts[c as usize]) {
        let (ba, bb) = (c.edges[0].body_id, c.edges[1].body_id);
        let mut contact = c.clone();
        (contact.set_index, contact.color_index) = crate::solver_set::contact_when_stopped(world, c.contact_id);
        image.contacts.push(GroupContact {
            contact,
            a: (refer(ba)?, shape_place(world, c.shape_id_a)),
            b: (refer(bb)?, shape_place(world, c.shape_id_b)),
        });
    }
    for j in joints.iter().map(|&j| &world.joints[j as usize]) {
        let (ba, bb) = (j.edges[0].body_id, j.edges[1].body_id);
        let sim = if j.set_index == AWAKE_SET {
            world.constraint_graph.colors[j.color_index as usize].joint_sims[j.local_index as usize]
        } else {
            world.solver_sets[j.set_index as usize].joint_sims[j.local_index as usize]
        };
        let mut joint = j.clone();
        (joint.set_index, joint.color_index) = crate::solver_set::joint_when_stopped(world, j.joint_id);
        image.joints.push(GroupJoint { joint, sim, a: refer(ba)?, b: refer(bb)? });
    }
    let mut islands: Vec<i32> = members.iter().map(|&b| world.bodies[b as usize].island_id).collect();
    islands.sort_unstable();
    islands.dedup();
    image.islands.reserve_exact(islands.len());
    for island_id in islands.into_iter().filter(|&i| i != NULL_INDEX) {
        let island = &world.islands[island_id as usize];
        let mut bodies = Vec::with_capacity(island.bodies.len());
        for &b in &island.bodies {
            match refer(b)? {
                GroupRef::Member(i) => bodies.push(i),
                GroupRef::Static(_) => return Err(GroupError::NotClosed { body: b }),
            }
        }
        image.islands.push(GroupIsland {
            bodies,
            constraint_remove_count: island.constraint_remove_count,
            asleep: island.set_index >= FIRST_SLEEPING_SET && !world.stood.contains_key(&island.set_index),
            stands: world.stood.contains_key(&island.set_index),
        });
    }
    Ok(image)
}

/// [`insert_group`] into a fresh scratch world, which also takes the image's `step_index`, so the group steps there as
/// it would have in the saved world, and the end-event buffer index with it (Box3D flips that once a step, so it goes
/// by the parity of the move). The world must hold no non-static body (panics otherwise): the index is the whole
/// world's, and moving it under other bodies would change their steps.
pub fn insert_group_into_fresh(world: &mut World, image: &GroupImage, statics: &[i32]) -> (Vec<i32>, Vec<i32>) {
    let moving: usize = world
        .solver_sets
        .iter()
        .enumerate()
        .filter(|(i, _)| *i as i32 != STATIC_SET)
        .map(|(_, s)| s.body_sims.len())
        .sum();
    assert_eq!(moving, 0, "insert_group_into_fresh: the world holds moving bodies");
    if world.step_index.wrapping_sub(image.step_index) & 1 == 1 {
        world.end_event_array_index = 1 - world.end_event_array_index;
    }
    world.step_index = image.step_index;
    insert_group(world, image, statics)
}

/// Makes `image`'s group in `world`, which must not hold it, with `statics` the world's ids of the static bodies its
/// records refer to. Returns the new Box3D ids of its bodies and joints, in `image`'s order. The world's `step_index`
/// is left as it is: a write-back inserts at the step the group was saved for, and a fresh scratch world takes the
/// image's with [`insert_group_into_fresh`]. It doesn't count compound shapes into `compound_shape_count`: an image
/// never holds one, as a compound shape is only ever on a static body, and a group's members are never static
/// (pinned by the `a_group_can_never_hold_a_compound_shape` test).
pub fn insert_group(world: &mut World, image: &GroupImage, statics: &[i32]) -> (Vec<i32>, Vec<i32>) {
    use crate::constraint_graph::{place_contact_in_color, place_joint_in_color};
    use crate::island::{link_contact, link_joint, merge_islands};

    // Bodies, each awake and in an island of its own for now, and their shapes.
    let mut ids = Vec::with_capacity(image.bodies.len());
    for gb in &image.bodies {
        let body_id = world.body_id_pool.alloc_id();
        if body_id == world.bodies.len() as i32 {
            world.bodies.push(Body::default());
        }
        let mut sim = gb.sim;
        sim.body_id = body_id;
        let awake = &mut world.solver_sets[AWAKE_SET as usize];
        awake.body_sims.push(sim);
        let mut state = gb.state.unwrap_or(IDENTITY_BODY_STATE);
        if gb.state.is_none() {
            state.flags = sim.flags;
        }
        awake.body_states.push(state);
        let local_index = awake.body_sims.len() as i32 - 1;
        fill_body(world, body_id, gb, AWAKE_SET, local_index);
        crate::body::create_island_for_body(world, AWAKE_SET, body_id);
        if (sim.flags & crate::body::body_flags::SWEPT) != 0 {
            crate::solver::swept::list_swept_body(world, body_id, true);
        }
        insert_shapes(world, body_id, gb);
        ids.push(body_id);
    }
    let resolve = |r: GroupRef| match r {
        GroupRef::Member(i) => ids[i],
        GroupRef::Static(j) => statics[j],
    };

    // Contacts: linked to both bodies, in the pair set, touching ones in their islands and saved colours.
    for gc in &image.contacts {
        let (body_a, body_b) = (resolve(gc.a.0), resolve(gc.b.0));
        let shape_a = shape_at(world, body_a, gc.a.1);
        let shape_b = shape_at(world, body_b, gc.b.1);
        let contact_id = world.contact_id_pool.alloc_id();
        if contact_id == world.contacts.len() as i32 {
            world.contacts.push(Contact::default());
        }
        let generation = world.contacts[contact_id as usize].generation.wrapping_add(1);
        let mut c = gc.contact.clone();
        c.contact_id = contact_id;
        c.generation = generation;
        c.shape_id_a = shape_a;
        c.shape_id_b = shape_b;
        c.island_id = NULL_INDEX;
        c.island_index = NULL_INDEX;
        c.color_index = NULL_INDEX;
        c.set_index = AWAKE_SET;
        for (edge, body_id) in [(0usize, body_a), (1usize, body_b)] {
            let head = world.bodies[body_id as usize].head_contact_key;
            c.edges[edge].body_id = body_id;
            c.edges[edge].prev_key = NULL_INDEX;
            c.edges[edge].next_key = head;
            let key = (contact_id << 1) | edge as i32;
            if head != NULL_INDEX {
                if head >> 1 == contact_id {
                    c.edges[(head & 1) as usize].prev_key = key;
                } else {
                    world.contacts[(head >> 1) as usize].edges[(head & 1) as usize].prev_key = key;
                }
            }
            let body = &mut world.bodies[body_id as usize];
            body.head_contact_key = key;
            body.contact_count += 1;
        }
        c.encoded_body_sim_a = crate::body::encode_body_sim_index(&world.bodies[body_a as usize]);
        c.encoded_body_sim_b = crate::body::encode_body_sim_index(&world.bodies[body_b as usize]);
        let touching = (c.flags & contact_flags::TOUCHING) != 0;
        let saved_color = gc.contact.color_index;
        world.contacts[contact_id as usize] = c;
        world.broad_phase.pair_set.add_key(crate::table::shape_pair_key(shape_a, shape_b, gc.contact.child_index));
        if touching {
            link_contact(world, contact_id);
            if saved_color != NULL_INDEX {
                set_contact_bits(world, contact_id, saved_color);
                place_contact_in_color(world, contact_id, saved_color);
            } else {
                // Asleep when saved: it leaves the graph again when its island sleeps below.
                crate::constraint_graph::add_contact_to_graph(world, contact_id);
            }
        } else {
            let awake = &mut world.solver_sets[AWAKE_SET as usize];
            world.contacts[contact_id as usize].local_index = awake.contact_indices.len() as i32;
            awake.contact_indices.push(contact_id);
        }
    }

    // Joints: linked to both bodies, in their islands and saved colours.
    let mut joint_ids = Vec::with_capacity(image.joints.len());
    for gj in &image.joints {
        let (body_a, body_b) = (resolve(gj.a), resolve(gj.b));
        let joint_id = world.joint_id_pool.alloc_id();
        if joint_id == world.joints.len() as i32 {
            world.joints.push(Joint::default());
        }
        let generation = world.joints[joint_id as usize].generation.wrapping_add(1);
        let mut j = gj.joint.clone();
        j.joint_id = joint_id;
        j.generation = generation;
        j.island_id = NULL_INDEX;
        j.island_index = NULL_INDEX;
        j.set_index = AWAKE_SET;
        for (edge, body_id) in [(0usize, body_a), (1usize, body_b)] {
            let head = world.bodies[body_id as usize].head_joint_key;
            j.edges[edge].body_id = body_id;
            j.edges[edge].prev_key = NULL_INDEX;
            j.edges[edge].next_key = head;
            let key = (joint_id << 1) | edge as i32;
            if head != NULL_INDEX {
                if head >> 1 == joint_id {
                    j.edges[(head & 1) as usize].prev_key = key;
                } else {
                    world.joints[(head >> 1) as usize].edges[(head & 1) as usize].prev_key = key;
                }
            }
            let body = &mut world.bodies[body_id as usize];
            body.head_joint_key = key;
            body.joint_count += 1;
        }
        world.joints[joint_id as usize] = j;
        joint_ids.push(joint_id);
        let mut sim = gj.sim;
        sim.joint_id = joint_id;
        sim.body_id_a = body_a;
        sim.body_id_b = body_b;
        let color = if gj.joint.set_index == AWAKE_SET { gj.joint.color_index } else { NULL_INDEX };
        if color != NULL_INDEX {
            place_joint_in_color(world, sim, joint_id, color);
        } else {
            crate::constraint_graph::add_joint_to_graph(world, sim, joint_id);
        }
        let dynamic = |b: i32| world.bodies[b as usize].type_ == BodyType::Dynamic;
        if dynamic(body_a) || dynamic(body_b) {
            link_joint(world, joint_id);
        }
    }

    // Islands as saved: merge what the links left apart (a pending split), then the pending removals.
    for gi in &image.islands {
        let mut island = world.bodies[ids[gi.bodies[0]] as usize].island_id;
        for &m in &gi.bodies[1..] {
            island = merge_islands(world, island, world.bodies[ids[m] as usize].island_id);
        }
        world.islands[island as usize].constraint_remove_count = gi.constraint_remove_count;
    }
    // Then asleep islands go to sleep, as Box3D puts an island to sleep.
    for gi in image.islands.iter().filter(|gi| gi.asleep) {
        let island = world.bodies[ids[gi.bodies[0]] as usize].island_id;
        crate::solver_set::try_sleep_island(world, island);
    }
    for gi in image.islands.iter().filter(|gi| gi.stands) {
        let island = world.bodies[ids[gi.bodies[0]] as usize].island_id;
        let stands = crate::solver_set::stand_still(world, island);
        debug_assert!(stands.is_some(), "put in between steps, under the canonical rules");
    }
    crate::coupling::seed_couplings(world, &ids);
    world.validate_solver_sets();
    (ids, joint_ids)
}

/// Sets a contact's bodies' bits in `color` as `add_contact_to_graph` does when it picks that colour: both bodies for
/// a contact between two dynamic bodies, the dynamic one otherwise, none in the overflow colour.
pub(crate) fn set_contact_bits(world: &mut World, contact_id: i32, color: i32) {
    if color == crate::constraint_graph::OVERFLOW_INDEX {
        return;
    }
    let c = &world.contacts[contact_id as usize];
    let (a, b) = (c.edges[0].body_id, c.edges[1].body_id);
    let dynamic = |x: i32| world.bodies[x as usize].type_ == BodyType::Dynamic;
    let (da, db) = (dynamic(a), dynamic(b));
    let set = &mut world.constraint_graph.colors[color as usize].body_set;
    if da {
        set.set_bit_grow(a as u32);
    }
    if db {
        set.set_bit_grow(b as u32);
    }
}

/// Re-solve step 4 (L0): where shape `shape_id` comes in a choice among shapes, for callers outside Box3D that settle
/// ties by shape (pe-physics' mover). Under `World::canonical_contact_order`, its canonical key (from its owner's
/// object id, so the same in a group replayed alone and in the whole world); otherwise its id + 1, the order of
/// `ShapeId::index1`.
pub fn shape_order(world: &World, shape_id: i32) -> crate::shape::CanonicalKey {
    if world.canonical_contact_order {
        crate::contact::collide::canonical_shape_key(world, shape_id)
    } else {
        (0, shape_id as u32 + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::create_body;
    use crate::hull::make_box_hull;
    use crate::math_functions::Pos;
    use crate::shape::create_hull_shape;
    use crate::types::{default_body_def, default_shape_def, default_world_def, BodyType};

    /// A walk over a group asks about each of its bodies once for its island and once for each contact, however many the
    /// island holds: 60 cubes in a row, all of one island.
    #[test]
    fn a_walk_goes_over_an_island_once() {
        let mut world = World::new(&default_world_def());
        let mut add = |type_: BodyType, x: f32, y: f32, half: [f32; 3]| {
            let mut def = default_body_def();
            def.type_ = type_;
            def.position = Pos { x: x as _, y: y as _, z: 0.0 };
            let id = create_body(&mut world, &def);
            create_hull_shape(&mut world, id, &default_shape_def(), &make_box_hull(half[0], half[1], half[2]).base);
            crate::body::get_body_full_id(&world, id)
        };
        add(BodyType::Static, 0.0, -0.5, [100.0, 0.5, 5.0]);
        let cubes: Vec<i32> = (0..60).map(|n| add(BodyType::Dynamic, n as f32, 0.5, [0.5; 3])).collect();
        for _ in 0..5 {
            world.step(1.0 / 60.0, 4);
        }
        let island = world.bodies[cubes[0] as usize].island_id;
        assert!(cubes.iter().all(|&c| world.bodies[c as usize].island_id == island), "one island");

        let ends: usize = cubes.iter().map(|&c| world.bodies[c as usize].contact_count as usize).sum();
        let (members, asked) = with_marks(&world, |seen| (flood(&world, seen, &cubes[..1], false).0, seen.asked));
        assert_eq!(members, cubes);
        assert_eq!(asked, 1 + ends + cubes.len(), "the seed, each contact's other end, and the island's bodies");
    }
}
