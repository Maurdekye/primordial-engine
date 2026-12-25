//! Primordial Engine fork (regions, step 4): an island that stands still. Time doesn't run where nobody is, so its bodies
//! stop as they are, in mid-air too, and go on later as if there had been nothing in between.
//!
//! It is a sleeping island that keeps what sleep forgets: its bodies' states (speeds) and how long each has been at rest, the
//! colours of its contacts and joints (their solving order), and its shapes' moved marks (the pairs the next step was due to
//! look for). Like any other sleeping island it costs a step nothing, is met by whatever moves, and wakes when something awake
//! touches it, is joined to it, or a caller wakes it. Waking gives all of it back.
//!
//! **What is touched goes on in that very step** with the contact points of when it stopped, since the step has looked for
//! contacts by then; the next one finds the new ones. It is so with sleep too, and the same everywhere.
//!
//! **Whoever changes a body's kind, its locks or whether it is switched on wakes it first** (pe-physics changes none of a body
//! that is there): it goes on with the flags it stopped with.
//!
//! What is read of it from outside a step says what it was when it stopped: awake, with its speeds. So an image or a hash of it
//! stays what it was then (`crate::group`, `crate::id_free`). A snapshot of a whole world can't hold one.

use super::{SavedColors, AWAKE_SET, DISABLED_SET, FIRST_SLEEPING_SET};
use crate::body::BodyState;
use crate::broad_phase::{proxy_id, proxy_type};
use crate::core::NULL_INDEX;
use crate::world::World;

/// What a set that stands still keeps beside its bodies' states (its `body_states`, by its `body_sims`).
#[derive(Debug, Clone, Default)]
pub struct Stood {
    /// Sorted by id.
    pub(crate) colors: SavedColors,
    /// The shapes with a moved mark, sorted.
    marks: Vec<i32>,
}

/// Whether the body stands still.
#[inline]
pub fn stands(world: &World, body_id: i32) -> bool {
    !world.stood.is_empty() && world.stood.contains_key(&world.bodies[body_id as usize].set_index)
}

/// The solver set the body is in, or the awake one where it stands still: it was awake then.
pub fn set_when_stopped(world: &World, body_id: i32) -> i32 {
    if stands(world, body_id) { AWAKE_SET } else { world.bodies[body_id as usize].set_index }
}

/// The body's state if it is awake, or that of when it stopped if it stands still.
pub fn state_when_stopped(world: &World, body_id: i32) -> Option<&BodyState> {
    let body = &world.bodies[body_id as usize];
    let has = body.set_index == AWAKE_SET || stands(world, body_id);
    has.then(|| &world.solver_sets[body.set_index as usize].body_states[body.local_index as usize])
}

/// Whether the shape's leaf has the moved mark, or had it when its body stopped.
pub fn marked_when_stopped(world: &World, shape_id: i32) -> bool {
    let shape = &world.shapes[shape_id as usize];
    world.broad_phase.trees[proxy_type(shape.proxy_key) as usize].is_proxy_moved(proxy_id(shape.proxy_key))
        || (!world.stood.is_empty()
            && (world.stood.get(&world.bodies[shape.body_id as usize].set_index))
                .is_some_and(|s| s.marks.binary_search(&shape_id).is_ok()))
}

/// A contact's solver set and colour, as they were when its bodies stopped if one of them stands still.
pub fn contact_when_stopped(world: &World, contact_id: i32) -> (i32, i32) {
    let c = &world.contacts[contact_id as usize];
    if let Some(s) = world.stood.get(&c.set_index) {
        return (AWAKE_SET, color_of(&s.colors.0, contact_id));
    }
    if c.set_index == DISABLED_SET && c.edges.iter().any(|e| stands(world, e.body_id)) {
        return (AWAKE_SET, c.color_index);
    }
    (c.set_index, c.color_index)
}

/// [`contact_when_stopped`] of a joint.
pub fn joint_when_stopped(world: &World, joint_id: i32) -> (i32, i32) {
    let j = &world.joints[joint_id as usize];
    match world.stood.get(&j.set_index) {
        Some(s) => (AWAKE_SET, color_of(&s.colors.1, joint_id)),
        None => (j.set_index, j.color_index),
    }
}

fn color_of(colors: &[(i32, i32)], id: i32) -> i32 {
    colors.binary_search_by_key(&id, |c| c.0).map_or(NULL_INDEX, |k| colors[k].1)
}

/// Lets the awake island stand still, between steps. Its new solver set. Refused (`None`) for one that isn't awake, while the
/// world is stepping or parked, and without the canonical rules, under which a colour is content and no slot is.
pub fn stand_still(world: &mut World, island_id: i32) -> Option<i32> {
    if world.locked || world.park.is_some() || !world.canonical_contact_order {
        return None;
    }
    let island = world.islands.get(island_id as usize).filter(|i| i.island_id == island_id && i.set_index == AWAKE_SET)?;
    let bodies = island.bodies.clone();
    let mut contacts: Vec<_> =
        island.contacts.iter().map(|c| (c.contact_id, world.contacts[c.contact_id as usize].color_index)).collect();
    let mut joints: Vec<_> =
        island.joints.iter().map(|j| (j.joint_id, world.joints[j.joint_id as usize].color_index)).collect();
    contacts.sort_unstable();
    joints.sort_unstable();
    let (mut states, mut marks) = (Vec::with_capacity(bodies.len()), Vec::new());
    for &b in &bodies {
        let body = &mut world.bodies[b as usize];
        body.body_move_index = NULL_INDEX;
        states.push(world.solver_sets[AWAKE_SET as usize].body_states[body.local_index as usize]);
        let mut s = body.head_shape_id;
        while s != NULL_INDEX {
            let shape = &world.shapes[s as usize];
            if shape.proxy_key != NULL_INDEX {
                let tree = &mut world.broad_phase.trees[proxy_type(shape.proxy_key) as usize];
                if tree.is_proxy_moved(proxy_id(shape.proxy_key)) {
                    tree.unmark_proxy(proxy_id(shape.proxy_key));
                    marks.push(s);
                }
            }
            s = shape.next_shape_id;
        }
    }
    marks.sort_unstable();
    // Its bodies come into the set in the island's order.
    let set = super::park_island(world, island_id);
    world.solver_sets[set as usize].body_states = states;
    world.stood.insert(set, Stood { colors: (contacts, joints), marks });
    world.validate_solver_sets();
    Some(set)
}

/// What the set keeps if it stands still, for whoever wakes it; its shapes have their marks again.
pub(super) fn take_stood(world: &mut World, set_index: i32) -> Option<(SavedColors, Vec<BodyState>)> {
    if world.stood.is_empty() {
        return None;
    }
    let stood = world.stood.remove(&set_index)?;
    // One may have gone meanwhile.
    let its = |s: &i32| {
        let shape = &world.shapes[*s as usize];
        let has = shape.id == *s && shape.proxy_key != NULL_INDEX;
        has && world.bodies[shape.body_id as usize].set_index == set_index
    };
    let marks: Vec<i32> = stood.marks.iter().copied().filter(its).collect();
    match &mut world.marks_due {
        // Touched in a step, it is after this one's pair update: the marks are for the next.
        Some(due) => due.extend(marks),
        None => put_marks(world, marks),
    }
    let set = &mut world.solver_sets[set_index as usize];
    Some((stood.colors, std::mem::take(&mut set.body_states)))
}

/// The shapes have a moved mark.
pub(crate) fn put_marks(world: &mut World, shapes: Vec<i32>) {
    for s in shapes {
        let key = world.shapes[s as usize].proxy_key;
        world.broad_phase.trees[proxy_type(key) as usize].mark_proxy_moved_serial(proxy_id(key));
    }
}

/// Every island that stands still, by solver set.
pub fn standing_sets(world: &World) -> impl Iterator<Item = i32> + '_ {
    debug_assert!(world.stood.keys().all(|&s| s >= FIRST_SLEEPING_SET));
    world.stood.keys().copied()
}

/// Each island that stood still and went on since the last call, and with `World::notes_wakes` each that woke.
pub fn take_went_on(world: &mut World) -> Vec<Vec<i32>> {
    std::mem::take(&mut world.went_on)
}
