//! Re-solve step 4, L1: an encoding of the world's state that doesn't depend on Box3D's ids or slots, by group.
//!
//! The world image ([`crate::recording::serialize_world`]) is complete by construction: restoring it reproduces the
//! future. This encoding covers the same content, keyed by the owner's keys instead of Box3D's pool ids and array
//! slots: it copies each record, sets its id, slot and link fields to fixed values, and runs the image's own
//! serializer on the copy. So every field the image carries is in it unless it is masked here, and each masked field
//! is one line of the L1 audit (why it can't change a future under the canonical rules).
//!
//! A group is d2 L2's: an island (awake or sleeping) or a non-static body with no island. Static bodies are in no
//! group: each has its records to itself. The shared part is the world's own state. A contact or joint between two
//! groups belongs to the group with the lesser key (its least member's key); one with a static body belongs to the other
//! body's group.
//!
//! Records are sorted by their bytes (a class tag and the record's keys come first), so the order Box3D keeps them in
//! never reaches the encoding. Where an order can matter to a future it must be canonical under the rules (track P);
//! the encoding treats arrays as sets. The broad phase's pair set is not encoded: it is exactly the contacts' pair
//! keys, added and removed with them.

use crate::body::{Body, BodySim, BodyState};
use crate::core::NULL_INDEX;
use crate::group::{GroupBody, GroupImage, GroupRef};
use crate::joint::{Joint, JointSim, JointUnion};
use crate::math_functions::Aabb;
use crate::recording::RecBuffer;
use crate::recording::snapshot::{joints as sj, pod_bodies as sb, pod_contacts as sc};
use crate::solver_set::{AWAKE_SET, FIRST_SLEEPING_SET};
use crate::types::BodyType;
use crate::world::World;

/// A record's class, the first byte of its bytes. A red control drops one class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Class {
    /// A body: its organisation, sim and (awake) state.
    Body = 1,
    /// A shape: its scalars, geometry, fat box and the broad phase's moved mark.
    Shape = 2,
    /// A contact, touching or not: flags, manifolds, caches.
    Contact = 3,
    /// A joint and its sim.
    Joint = 4,
    /// An island: its members and pending removals; a sleeping one's set.
    Island = 5,
    /// The world's state that steps (step count, the island waiting on a split).
    World = 6,
}

impl Class {
    pub const ALL: [Class; 6] = [Class::Body, Class::Shape, Class::Contact, Class::Joint, Class::Island, Class::World];
}

/// The keys the owner gives Box3D's bodies and joints, and the owner's own state that goes with them. Every live
/// body needs a distinct non-zero key.
pub struct Keys<'a> {
    /// A body's key by its index.
    pub body: &'a dyn Fn(i32) -> u128,
    /// The owner's state of a body (a player's), appended to its record; empty for none.
    pub body_extra: &'a dyn Fn(i32) -> Vec<u8>,
    /// A joint's key by its index, and the owner's state of it (its kind), appended to its record.
    pub joint: &'a dyn Fn(i32) -> (u64, Vec<u8>),
}

/// One group's encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupRecords {
    /// The members' body keys, sorted. The first is the group's key.
    pub members: Vec<u128>,
    /// Its records, sorted.
    pub records: Vec<Vec<u8>>,
}

/// The world's encoding: its groups by key, its static bodies by key (each with its shapes), and the shared records
/// (joints between two static bodies, world state).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoding {
    pub groups: Vec<GroupRecords>,
    pub statics: Vec<GroupRecords>,
    pub shared: Vec<Vec<u8>>,
}

/// Faults the encoding refuses to paper over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncodeError {
    /// Two live bodies have one key, or a body has key 0.
    BodyKey { body: i32 },
    /// A sleeping solver set holds other than one island (the encoding's groups assume one).
    SleepingSet { set: i32, islands: usize },
    /// A joint's sim isn't where its set says: an awake joint with no graph colour, or a slot past its store.
    JointSim { joint: i32 },
}

/// The groups of the world: each island's members, then each non-static body with no island, as body indices.
pub fn groups(world: &World) -> Vec<Vec<i32>> {
    let mut out: Vec<Vec<i32>> = Vec::new();
    for island in world.islands.iter().filter(|i| i.island_id != NULL_INDEX) {
        out.push(island.bodies.clone());
    }
    for (b, body) in world.bodies.iter().enumerate() {
        if body.id != NULL_INDEX && body.type_ != BodyType::Static && body.island_id == NULL_INDEX {
            out.push(vec![b as i32]);
        }
    }
    out
}

/// Encode the world, masking `drop`'s classes (a red control; empty for the real encoding).
pub fn encode(world: &World, keys: &Keys<'_>, drop: &[Class]) -> Result<Encoding, EncodeError> {
    let live = |b: i32| world.bodies[b as usize].id != NULL_INDEX;
    let is_static = |b: i32| world.bodies[b as usize].type_ == BodyType::Static;
    // Every live body's key, read once (0 for a free slot). Keys must name bodies one to one.
    let bkey: Vec<u128> =
        (0..world.bodies.len() as i32).map(|b| if live(b) { (keys.body)(b) } else { 0 }).collect();
    let mut seen: Vec<(u128, i32)> =
        (0..world.bodies.len() as i32).filter(|&b| live(b)).map(|b| (bkey[b as usize], b)).collect();
    seen.sort_unstable();
    if let Some(&(_, b)) = seen.first().filter(|(k, _)| *k == 0) {
        return Err(EncodeError::BodyKey { body: b });
    }
    if let Some(w) = seen.windows(2).find(|w| w[0].0 == w[1].0) {
        return Err(EncodeError::BodyKey { body: w[0].1.max(w[1].1) });
    }
    // Every shape's key: its body's key and its place on the body (0 first).
    let mut skey = vec![(0u128, 0u32); world.shapes.len()];
    for b in (0..world.bodies.len() as i32).filter(|&b| live(b)) {
        let (mut s, mut n) = (world.bodies[b as usize].head_shape_id, 0u32);
        while s != NULL_INDEX {
            skey[s as usize] = (bkey[b as usize], n);
            s = world.shapes[s as usize].next_shape_id;
            n += 1;
        }
    }
    for (s, set) in world.solver_sets.iter().enumerate() {
        if s as i32 >= FIRST_SLEEPING_SET && set.set_index != NULL_INDEX && set.island_sims.len() != 1 {
            return Err(EncodeError::SleepingSet { set: s as i32, islands: set.island_sims.len() });
        }
    }

    // Each body's group (by position in `groups`), and each group's key.
    let groups = groups(world);
    let mut group_of = vec![usize::MAX; world.bodies.len()];
    let mut members: Vec<Vec<u128>> = Vec::with_capacity(groups.len());
    for (g, bodies) in groups.iter().enumerate() {
        for &b in bodies {
            group_of[b as usize] = g;
        }
        let mut m: Vec<u128> = bodies.iter().map(|&b| bkey[b as usize]).collect();
        m.sort_unstable();
        members.push(m);
    }
    // The group a two-body record belongs to: the lesser key's, or the non-static one's; None between statics.
    let owner = |a: i32, b: i32| -> Option<usize> {
        let ga = (!is_static(a)).then(|| group_of[a as usize]);
        let gb = (!is_static(b)).then(|| group_of[b as usize]);
        match (ga, gb) {
            (Some(x), Some(y)) => Some(if members[x][0] <= members[y][0] { x } else { y }),
            (x, y) => x.or(y),
        }
    };

    let mut records: Vec<Vec<Vec<u8>>> = vec![Vec::new(); groups.len()];
    let mut statics: Vec<GroupRecords> = Vec::new();
    let mut shared: Vec<Vec<u8>> = Vec::new();
    let keep = |c: Class| !drop.contains(&c);
    let shape_key = |s: i32| skey[s as usize];

    // Bodies and their shapes.
    for b in (0..world.bodies.len() as i32).filter(|&b| live(b)) {
        let body = &world.bodies[b as usize];
        let out = if is_static(b) {
            statics.push(GroupRecords { members: vec![bkey[b as usize]], records: Vec::new() });
            &mut statics.last_mut().expect("just pushed").records
        } else {
            &mut records[group_of[b as usize]]
        };
        if keep(Class::Body) {
            out.push(world_body_record(world, keys, bkey[b as usize], b));
        }
        if keep(Class::Shape) {
            let mut s = body.head_shape_id;
            while s != NULL_INDEX {
                out.push(world_shape_record(world, s, shape_key(s)));
                s = world.shapes[s as usize].next_shape_id;
            }
        }
    }
    // Contacts.
    if keep(Class::Contact) {
        for c in world.contacts.iter().filter(|c| c.contact_id != NULL_INDEX) {
            let (a, b) = (c.edges[0].body_id, c.edges[1].body_id);
            let Some(g) = owner(a, b) else { continue };
            let (set_index, color_index) = crate::solver_set::contact_when_stopped(world, c.contact_id);
            let c = if (set_index, color_index) == (c.set_index, c.color_index) {
                std::borrow::Cow::Borrowed(c)
            } else {
                std::borrow::Cow::Owned(crate::contact::Contact { set_index, color_index, ..c.clone() })
            };
            records[g].push(contact_record(&c, shape_key(c.shape_id_a), shape_key(c.shape_id_b)));
        }
    }
    // Joints.
    if keep(Class::Joint) {
        for j in world.joints.iter().filter(|j| j.joint_id != NULL_INDEX) {
            let (a, b) = (j.edges[0].body_id, j.edges[1].body_id);
            let rec = world_joint_record(world, keys, &bkey, j.joint_id)?;
            match owner(a, b) {
                Some(g) => records[g].push(rec),
                None => shared.push(rec),
            }
        }
    }
    // Islands.
    if keep(Class::Island) {
        for island in world.islands.iter().filter(|i| i.island_id != NULL_INDEX) {
            // Every field, so a new one fails to compile here. Masked: its slots (set, local and its own id). Its
            // members are the group's (`members`, hashed with the group); its contacts and joints are the group's
            // records. What's left: the pending removals, and whether it sleeps.
            let crate::island::Island {
                set_index,
                local_index: _,
                island_id: _,
                constraint_remove_count,
                bodies,
                contacts: _,
                joints: _,
            } = island;
            let Some(&first) = bodies.first() else { continue };
            let g = group_of[first as usize];
            let awake = *set_index == AWAKE_SET || world.stood.contains_key(set_index);
            records[g].push(island_record(*constraint_remove_count, awake));
        }
    }
    // The world's settings and the state that steps (`ser_world_config`'s fields). Masked: the capacity high-water
    // marks, which size allocations only and grow with history.
    if keep(Class::World) {
        // The island waiting on a split, by its least member's key. Masked under the canonical rules: the end of a
        // solve picks it with ties broken by island id (a slot), and the next solve overwrites it unread (it splits
        // every ready island instead).
        let split = match world.split_island_id {
            _ if world.canonical_contact_order => 0,
            NULL_INDEX => 0,
            id => world.islands[id as usize].bodies.iter().map(|&b| bkey[b as usize]).min().unwrap_or(0),
        };
        shared.push(world_record_with(world, split));
    }

    let mut groups: Vec<GroupRecords> = (members.into_iter().zip(records))
        .map(|(members, mut records)| {
            records.sort_unstable();
            GroupRecords { members, records }
        })
        .collect();
    groups.sort_unstable_by(|x, y| x.members[0].cmp(&y.members[0]));
    statics.iter_mut().for_each(|s| s.records.sort_unstable());
    statics.sort_unstable_by(|x, y| x.members[0].cmp(&y.members[0]));
    shared.sort_unstable();
    Ok(Encoding { groups, statics, shared })
}

fn world_record_with(world: &World, split: u128) -> Vec<u8> {
    let mut buf = RecBuffer::new();
    buf.append_u8(Class::World as u8);
    buf.append(&crate::recording::snapshot::world_settings(world));
    buf.append_u64(world.step_index);
    buf.append(&split.to_le_bytes());
    buf.append_f32(world.inv_h);
    buf.append_f32(world.inv_dt);
    buf.append_i32(world.end_event_array_index);
    buf.append_i32(world.compound_shape_count);
    buf.data
}

/// The shared part's record of the world's settings and stepping state, as [`encode`] gives it under the canonical
/// rules: all of the shared part in a world with no joint between two statics. O(1), and of one size in every world.
pub fn world_record(world: &World) -> Vec<u8> {
    debug_assert!(world.canonical_contact_order);
    world_record_with(world, 0)
}

/// What a [`world_record`] says, apart from the settings: what a grouped restore puts back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldRecordState {
    pub step: u64,
    pub inv_h: f32,
    pub inv_dt: f32,
    pub end_events: i32,
}

/// How long what a [`world_record`] says after the settings is: the step, the split, two rates, the end-event index and the compound count.
const RECORD_STATE: usize = 8 + 16 + 4 * 4;

/// `record`, a [`world_record`], as of another step and with this end-event index. `None` if it is too short to be one.
pub fn world_record_as_of(record: &[u8], step: u64, end_events: i32) -> Option<Vec<u8>> {
    let (at, events) = (record.len().checked_sub(RECORD_STATE)?, record.len() - 8);
    let mut out = record.to_vec();
    out[at..at + 8].copy_from_slice(&step.to_le_bytes());
    out[events..events + 4].copy_from_slice(&end_events.to_le_bytes());
    Some(out)
}

/// Reads a [`world_record`] from another machine. `None` unless it is one whose settings are `own`'s, a record of this
/// world.
pub fn read_world_record(record: &[u8], own: &[u8]) -> Option<WorldRecordState> {
    let at = own.len().checked_sub(RECORD_STATE)?;
    let compounds = |r: &[u8]| r[r.len() - 4..].to_vec();
    if record.len() != own.len()
        || record[..at] != own[..at]
        || record[at + 8..at + 24] != own[at + 8..at + 24]
        || compounds(record) != compounds(own)
    {
        return None;
    }
    let mut r = crate::recording::SnapReader::new(&record[at..]);
    let step = r.u64();
    let _split = (r.u64(), r.u64());
    let state = WorldRecordState { step, inv_h: r.f32(), inv_dt: r.f32(), end_events: r.i32() };
    (r.ok && state.inv_h.is_finite() && state.inv_dt.is_finite() && (0..2).contains(&state.end_events)).then_some(state)
}

/// The records of a saved static body ([`crate::group::save_static`]) with key `key`, as [`encode`] gives them: itself and
/// its shapes.
pub fn encode_static(saved: &GroupBody, key: u128) -> GroupRecords {
    let mut records = encode_body(saved, key, &[]);
    records.sort_unstable();
    GroupRecords { members: vec![key], records }
}

/// The records of one saved body and its shapes, with the owner's state `extra` of it, as [`encode`] gives them.
pub fn encode_body(saved: &GroupBody, key: u128, extra: &[u8]) -> Vec<Vec<u8>> {
    let mut out = vec![body_record(&saved.body, &saved.sim, saved.state.as_ref(), key, extra)];
    out.extend(saved_shape_records(saved, key));
    out
}

fn saved_shape_records(saved: &GroupBody, key: u128) -> impl Iterator<Item = Vec<u8>> + '_ {
    saved.shapes.iter().enumerate().map(move |(n, s)| {
        let flags = crate::dynamic_tree::LEAF_NODE | if s.moved { crate::dynamic_tree::MOVED_NODE } else { 0 };
        let leaf = Leaf { aabb: s.tree_box, flags, category_bits: s.shape.filter.category_bits };
        shape_record(&s.shape, (key, n as u32), s.fat, leaf)
    })
}

/// The keys the owner gives a saved group's bodies and joints ([`Keys`]), by their place in its [`GroupImage`].
pub struct GroupKeys<'a> {
    pub members: &'a [u128],
    pub statics: &'a [u128],
    /// The owner's state of a member, as [`Keys::body_extra`].
    pub body_extra: &'a dyn Fn(usize) -> Vec<u8>,
    /// As [`Keys::joint`].
    pub joint: &'a dyn Fn(usize) -> (u64, Vec<u8>),
}

/// The encoding of a saved group: what [`encode`] gives, in the world it was saved from and at that step, for the groups
/// its members are in (an image closed over contacts can hold several islands), by key. From the image alone, so on any
/// thread and with no world. Both go through the same record functions.
pub fn encode_group(image: &GroupImage, keys: &GroupKeys<'_>) -> Vec<GroupRecords> {
    let mut group_of = vec![usize::MAX; image.bodies.len()];
    let mut members: Vec<Vec<u128>> = Vec::new();
    let mut add = |bodies: &[usize]| {
        for &b in bodies {
            group_of[b] = members.len();
        }
        let mut m: Vec<u128> = bodies.iter().map(|&b| keys.members[b]).collect();
        m.sort_unstable();
        members.push(m);
    };
    for island in &image.islands {
        add(&island.bodies);
    }
    for (b, body) in image.bodies.iter().enumerate().filter(|(_, b)| b.body.island_id == NULL_INDEX) {
        debug_assert!(body.body.type_ != BodyType::Static);
        add(&[b]);
    }
    debug_assert!(!group_of.contains(&usize::MAX), "a saved island lists each of its members");
    let key = |r: GroupRef| match r {
        GroupRef::Member(m) => keys.members[m],
        GroupRef::Static(s) => keys.statics[s],
    };
    // As `encode`'s: the lesser key's group, or the non-static body's.
    let owner = |a: GroupRef, b: GroupRef| -> usize {
        match (a, b) {
            (GroupRef::Member(a), GroupRef::Member(b)) => {
                let (x, y) = (group_of[a], group_of[b]);
                if members[x][0] <= members[y][0] { x } else { y }
            }
            (GroupRef::Member(m), _) | (_, GroupRef::Member(m)) => group_of[m],
            _ => unreachable!("a saved group's record has a member at one end"),
        }
    };
    let mut records: Vec<Vec<Vec<u8>>> = vec![Vec::new(); members.len()];
    for (b, body) in image.bodies.iter().enumerate() {
        let out = &mut records[group_of[b]];
        out.push(body_record(&body.body, &body.sim, body.state.as_ref(), keys.members[b], &(keys.body_extra)(b)));
        out.extend(saved_shape_records(body, keys.members[b]));
    }
    for c in &image.contacts {
        let (a, b) = ((key(c.a.0), c.a.1 as u32), (key(c.b.0), c.b.1 as u32));
        records[owner(c.a.0, c.b.0)].push(contact_record(&c.contact, a, b));
    }
    for (j, joint) in image.joints.iter().enumerate() {
        let rec = joint_record(&joint.joint, &joint.sim, (keys.joint)(j), key(joint.a), key(joint.b));
        records[owner(joint.a, joint.b)].push(rec);
    }
    for (g, island) in image.islands.iter().enumerate() {
        records[g].push(island_record(island.constraint_remove_count, !island.asleep));
    }
    let mut out: Vec<GroupRecords> = (members.into_iter().zip(records))
        .map(|(members, mut records)| {
            records.sort_unstable();
            GroupRecords { members, records }
        })
        .collect();
    out.sort_unstable_by(|x, y| x.members[0].cmp(&y.members[0]));
    out
}

/// How many leading bytes of a record of `class` are its key (its class tag included), for a diagnostic view.
pub fn record_key_len(class: u8) -> usize {
    match class {
        c if c == Class::Body as u8 => 1 + 16,
        c if c == Class::Shape as u8 => 1 + 20,
        c if c == Class::Contact as u8 => 1 + 20 + 20 + 4,
        c if c == Class::Joint as u8 => 1 + 8 + 16 + 16,
        _ => 1,
    }
}

/// A record's buffer, sized for a typical record so it grows rarely.
fn record_buffer() -> RecBuffer {
    let mut buf = RecBuffer::new();
    buf.data.reserve(512);
    buf
}

fn put_shape_key(buf: &mut RecBuffer, k: (u128, u32)) {
    buf.append(&k.0.to_le_bytes());
    buf.append_u32(k.1);
}

fn world_body_record(world: &World, keys: &Keys<'_>, key: u128, b: i32) -> Vec<u8> {
    let body = &world.bodies[b as usize];
    let set = &world.solver_sets[body.set_index as usize];
    let local = body.local_index as usize;
    let state = crate::solver_set::state_when_stopped(world, b);
    let body = Body { set_index: crate::solver_set::set_when_stopped(world, b), ..body.clone() };
    body_record(&body, &set.body_sims[local], state, key, &(keys.body_extra)(b))
}

/// `body` as the record holds it.
pub(crate) fn masked_body(body: &Body) -> Body {
    // Masked: where Box3D keeps it (set and slot, island and its slot, the move-event slot), its list heads, its own
    // id and generation, and its debug name. Kept: its counts, sleep values, mass, flags and type.
    //
    // A static body's contact and joint counts are masked too. A static is in the shared part, but its counts are
    // totals over every group's contacts and joints with it, so the shared part couldn't be composed from parts (a
    // masked replay's root takes some groups from another frame). Nothing is lost: each count is the number of
    // contact or joint records with an edge on that static, and every such record is hashed, in the other body's
    // group or (a joint between two statics) in the shared part. Box3D reads the counts only to pick which body's list
    // to walk: when it looks for a joint between two bodies (body/lifecycle.rs, should_bodies_collide) and when a new
    // joint destroys the contacts between its bodies (joint/lifecycle.rs, destroy_contacts_between_bodies). Either
    // walk finds the same joints or contacts. A non-static body's counts stay: its contacts and joints are all in its
    // own group.
    let is_static = body.type_ == BodyType::Static;
    Body {
        contact_count: if is_static { 0 } else { body.contact_count },
        joint_count: if is_static { 0 } else { body.joint_count },
        set_index: 0,
        local_index: 0,
        head_contact_key: 0,
        head_shape_id: 0,
        head_chain_id: 0,
        head_joint_key: 0,
        island_id: 0,
        island_index: 0,
        body_move_index: 0,
        id: 0,
        name_id: 0,
        generation: 0,
        ..body.clone()
    }
}

/// A body: `Body` with its slots and links masked, its sim, and its state when awake.
fn body_record(body: &Body, sim: &BodySim, state: Option<&BodyState>, key: u128, extra: &[u8]) -> Vec<u8> {
    let mut buf = record_buffer();
    buf.append_u8(Class::Body as u8);
    buf.append(&key.to_le_bytes());
    let masked = masked_body(body);
    // Which kind of set it is in: awake, static, disabled or a sleeping one (which one is a slot).
    buf.append_i32(body.set_index.min(FIRST_SLEEPING_SET));
    sb::ser_body(&mut buf, &masked);
    sb::ser_body_sim(&mut buf, &BodySim { body_id: 0, ..*sim });
    if let Some(state) = state {
        sb::ser_body_state(&mut buf, state);
    }
    buf.append_u32(extra.len() as u32);
    buf.append(extra);
    buf.data
}

/// A shape's leaf in the broad phase: its box, its flags (leaf, moved) and its category. The tree's shape and its node
/// slots are masked: queries find the same overlaps whatever the tree's shape, and the canonical rules order what they
/// find.
struct Leaf {
    aabb: Aabb,
    flags: u32,
    category_bits: u64,
}

fn world_shape_record(world: &World, s: i32, key: (u128, u32)) -> Vec<u8> {
    let shape = &world.shapes[s as usize];
    let tree = &world.broad_phase.trees[crate::broad_phase::proxy_type(shape.proxy_key) as usize];
    let proxy = &tree.proxies[crate::broad_phase::proxy_id(shape.proxy_key) as usize];
    let node = &tree.nodes[proxy.node as usize];
    // Only the flag bits: the low 30 bits are the proxy id (a slot).
    let mut flags = node.flag_index & !crate::dynamic_tree::NODE_INDEX_MASK;
    if crate::solver_set::marked_when_stopped(world, s) {
        flags |= crate::dynamic_tree::MOVED_NODE;
    }
    let leaf = Leaf { aabb: node.aabb, flags, category_bits: proxy.category_bits };
    shape_record(shape, key, world.fat_aabbs[s as usize], leaf)
}

/// `shape`'s scalars as the record holds them; its materials and its geometry are written beside them.
pub(crate) fn masked_shape(shape: &crate::shape::Shape) -> crate::shape::Shape {
    // Every field, so a new one fails to compile here until it is written or masked. Masked: its id, body, neighbours
    // on the body (its place is in the key), sensor slot, broad-phase proxy, debug name and generation; its canonical
    // key (re-derived, never in the image); the user words (the image scrubs them).
    let crate::shape::Shape {
        id: _,
        body_id: _,
        prev_shape_id: _,
        next_shape_id: _,
        sensor_index: _,
        proxy_key: _,
        density,
        explosion_scale,
        aabb_margin,
        aabb,
        local_centroid,
        material,
        materials: _,
        filter,
        canonical_key: _,
        user_data: _,
        user_shape: _,
        name_id: _,
        generation: _,
        flags,
        geometry: _,
    } = shape;
    // `ser_shape_scalars` writes `id` and the links; a copy with them zeroed stands in.
    crate::shape::Shape {
        density: *density,
        explosion_scale: *explosion_scale,
        aabb_margin: *aabb_margin,
        aabb: *aabb,
        local_centroid: *local_centroid,
        material: *material,
        filter: *filter,
        flags: *flags,
        id: 0,
        body_id: 0,
        prev_shape_id: 0,
        next_shape_id: 0,
        sensor_index: 0,
        proxy_key: 0,
        name_id: 0,
        generation: 0,
        ..Default::default()
    }
}

/// A shape: its scalars with its ids and links masked, its geometry by content, its fat box and its leaf.
fn shape_record(shape: &crate::shape::Shape, key: (u128, u32), fat: Aabb, leaf: Leaf) -> Vec<u8> {
    let mut buf = record_buffer();
    buf.append_u8(Class::Shape as u8);
    put_shape_key(&mut buf, key);
    let crate::shape::Shape { materials, geometry, .. } = shape;
    sc::ser_shape_scalars(&mut buf, &masked_shape(shape), false);
    buf.append_i32(shape.shape_type() as i32);
    buf.append_i32(materials.len() as i32);
    for m in materials {
        buf.append_material(*m);
    }
    sc::ser_geometry_content(&mut buf, geometry);
    buf.append_aabb(fat);
    buf.append_aabb(leaf.aabb);
    buf.append_u32(leaf.flags);
    buf.append(&leaf.category_bits.to_le_bytes());
    buf.data
}

/// `c`'s scalars as the record holds them; its manifolds and a mesh's triangle caches are written beside them.
pub(crate) fn masked_contact(c: &crate::contact::Contact) -> crate::contact::Contact {
    // Masked: its set and slot, its edges (body ids and list keys), shape ids, island and slot, id, the solver's
    // encoded body slots, and generation. Kept: colour (a contact's colour is content under the canonical rules),
    // flags, cached poses, material values, tangent velocity, the convex cache or mesh query bounds.
    // Every field is named (no `..`), so a field Box3D adds must be classed here before this compiles. The manifolds
    // and the mesh triangle cache are written below, so the copy leaves them empty rather than cloning them.
    let crate::contact::Contact {
        set_index,
        color_index,
        local_index: _,
        edges,
        shape_id_a: _,
        shape_id_b: _,
        child_index,
        island_id: _,
        island_index: _,
        contact_id: _,
        encoded_body_sim_a: _,
        encoded_body_sim_b: _,
        flags,
        manifolds: _,
        cached_rotation_a,
        cached_rotation_b,
        cached_relative_pose,
        friction,
        restitution,
        rolling_resistance,
        tangent_velocity,
        geometry,
        generation: _,
    } = c;
    let mut edges = *edges;
    for e in &mut edges {
        (e.body_id, e.prev_key, e.next_key) = (0, 0, 0);
    }
    crate::contact::Contact {
        set_index: (*set_index).min(FIRST_SLEEPING_SET),
        color_index: *color_index,
        local_index: 0,
        edges,
        shape_id_a: 0,
        shape_id_b: 0,
        child_index: *child_index,
        island_id: 0,
        island_index: 0,
        contact_id: 0,
        encoded_body_sim_a: 0,
        encoded_body_sim_b: 0,
        flags: *flags,
        manifolds: Vec::new(),
        cached_rotation_a: *cached_rotation_a,
        cached_rotation_b: *cached_rotation_b,
        cached_relative_pose: *cached_relative_pose,
        friction: *friction,
        restitution: *restitution,
        rolling_resistance: *rolling_resistance,
        tangent_velocity: *tangent_velocity,
        geometry: match geometry {
            crate::contact::ContactGeometry::Convex(cv) => crate::contact::ContactGeometry::Convex(*cv),
            crate::contact::ContactGeometry::Mesh(m) => crate::contact::ContactGeometry::Mesh(
                crate::contact::MeshContact { triangle_cache: Vec::new(), query_bounds: m.query_bounds },
            ),
        },
        generation: 0,
    }
}

/// A contact: its scalars with slots and links masked, keyed by its shapes (and which is first), its manifolds and a
/// mesh contact's triangle caches (as a set, by triangle).
fn contact_record(c: &crate::contact::Contact, ka: (u128, u32), kb: (u128, u32)) -> Vec<u8> {
    let mut buf = record_buffer();
    buf.append_u8(Class::Contact as u8);
    let first = ka <= kb;
    let (lo, hi) = if first { (ka, kb) } else { (kb, ka) };
    put_shape_key(&mut buf, lo);
    put_shape_key(&mut buf, hi);
    buf.append_i32(c.child_index);
    buf.append_bool(first);
    sc::ser_contact_scalars(&mut buf, &masked_contact(c));
    buf.append_i32(c.manifolds.len() as i32);
    for m in &c.manifolds {
        sc::ser_manifold(&mut buf, m);
    }
    if let crate::contact::ContactGeometry::Mesh(mesh) = &c.geometry {
        let mut tris: Vec<Vec<u8>> = (mesh.triangle_cache.iter())
            .map(|t| {
                let mut b = RecBuffer::new();
                b.append_i32(t.triangle_index);
                sc::ser_contact_cache(&mut b, &t.cache);
                b.data
            })
            .collect();
        tris.sort_unstable();
        buf.append_i32(tris.len() as i32);
        for t in tris {
            buf.append(&t);
        }
    }
    buf.data
}

/// An island: its pending removals, and whether it is awake. Its members are the group's.
fn island_record(constraint_remove_count: i32, awake: bool) -> Vec<u8> {
    let mut buf = RecBuffer::new();
    buf.append_u8(Class::Island as u8);
    buf.append_i32(constraint_remove_count);
    buf.append_bool(awake);
    buf.data
}

/// `joint`'s sim: an awake joint's is in its graph colour (the overflow colour is one), any other's in its set.
fn joint_sim<'a>(world: &'a World, joint: &Joint) -> Result<&'a JointSim, EncodeError> {
    let sims = if joint.set_index == AWAKE_SET {
        usize::try_from(joint.color_index).ok().and_then(|c| world.constraint_graph.colors.get(c)).map(|c| &c.joint_sims)
    } else {
        usize::try_from(joint.set_index).ok().and_then(|s| world.solver_sets.get(s)).map(|s| &s.joint_sims)
    };
    sims.and_then(|sims| usize::try_from(joint.local_index).ok().and_then(|l| sims.get(l)))
        .ok_or(EncodeError::JointSim { joint: joint.joint_id })
}

fn world_joint_record(world: &World, keys: &Keys<'_>, bkey: &[u128], j: i32) -> Result<Vec<u8>, EncodeError> {
    let joint = &world.joints[j as usize];
    let (a, b) = (joint.edges[0].body_id, joint.edges[1].body_id);
    let (set_index, color_index) = crate::solver_set::joint_when_stopped(world, j);
    let stopped = Joint { set_index, color_index, ..joint.clone() };
    Ok(joint_record(&stopped, joint_sim(world, joint)?, (keys.joint)(j), bkey[a as usize], bkey[b as usize]))
}

/// `joint` as the record holds it.
pub(crate) fn masked_joint(joint: &Joint) -> Joint {
    let mut masked = joint.clone();
    masked.set_index = joint.set_index.min(FIRST_SLEEPING_SET);
    masked.local_index = 0;
    for e in &mut masked.edges {
        (e.body_id, e.prev_key, e.next_key) = (0, 0, 0);
    }
    (masked.joint_id, masked.island_id, masked.island_index, masked.generation) = (0, 0, 0, 0);
    masked
}

/// A joint: its key, its bodies' keys, `Joint` with slots and links masked, and its sim with the solver's slots
/// masked.
fn joint_record(joint: &Joint, sim: &JointSim, (key, extra): (u64, Vec<u8>), a: u128, b: u128) -> Vec<u8> {
    let mut buf = record_buffer();
    buf.append_u8(Class::Joint as u8);
    buf.append_u64(key);
    buf.append(&a.to_le_bytes());
    buf.append(&b.to_le_bytes());
    sj::ser_joint(&mut buf, &masked_joint(joint));
    sj::ser_joint_sim(&mut buf, &masked_joint_sim(sim));
    buf.append_u32(extra.len() as u32);
    buf.append(&extra);
    buf.data
}

/// A joint sim with its ids and the awake set's solver slots (`index_a`, `index_b`, rebuilt at each prepare) masked.
pub(crate) fn masked_joint_sim(s: &JointSim) -> JointSim {
    let mut m = JointSim { joint_id: 0, body_id_a: 0, body_id_b: 0, ..*s };
    match &mut m.union_ {
        JointUnion::Distance(j) => (j.index_a, j.index_b) = (0, 0),
        JointUnion::Leg(j) => (j.index_a, j.index_b) = (0, 0),
        JointUnion::Motor(j) => (j.index_a, j.index_b) = (0, 0),
        JointUnion::Parallel(j) => (j.index_a, j.index_b) = (0, 0),
        JointUnion::Revolute(j) => (j.index_a, j.index_b) = (0, 0),
        JointUnion::Spherical(j) => (j.index_a, j.index_b) = (0, 0),
        JointUnion::Prismatic(j) => (j.index_a, j.index_b) = (0, 0),
        JointUnion::Weld(j) => (j.index_a, j.index_b) = (0, 0),
        JointUnion::Wheel(j) => (j.index_a, j.index_b) = (0, 0),
        JointUnion::Filter => {}
    }
    m
}


/// L1's shadow (d2 L1 (d), @design-reviewer's addition): fingerprints of what the encoding masks, by kind, so a frame
/// where two worlds' images differ but their encodings don't can name what differed. Diagnostic only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MaskedPrints {
    /// Array slots: each live body's index and each live shape's id, by owner key.
    pub slots: u64,
    /// Pool ids: each contact's, joint's and island's id, and each body's, contact's, joint's and island's solver set,
    /// by owner key.
    pub ids: u64,
    /// Order: each body's, contact's, joint's and island's place in its array, and each contact's and joint's colour.
    pub order: u64,
}

/// The masked parts' fingerprints ([`MaskedPrints`]) of `world`, keyed by `keys`' body keys and the shapes' and
/// joints' canonical keys. Free slots are skipped.
pub fn masked_prints(world: &World, keys: &Keys<'_>) -> MaskedPrints {
    let bkey = |b: i32| if b >= 0 && world.bodies[b as usize].id != NULL_INDEX { (keys.body)(b) } else { 0 };
    let skey = |s: i32| {
        let k = crate::contact::collide::canonical_shape_key(world, s);
        let b = world.shapes[s as usize].body_id;
        (bkey(b), k.0, k.1)
    };
    let mut slots: Vec<Vec<u8>> = Vec::new();
    let mut ids: Vec<Vec<u8>> = Vec::new();
    let mut order: Vec<Vec<u8>> = Vec::new();
    let rec = |tag: u8, key: &[u8], vals: &[i32]| {
        let mut v = vec![tag];
        v.extend_from_slice(key);
        for x in vals {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v
    };
    for (b, body) in world.bodies.iter().enumerate().filter(|(_, b)| b.id != NULL_INDEX) {
        let k = bkey(b as i32).to_le_bytes();
        slots.push(rec(1, &k, &[b as i32]));
        ids.push(rec(1, &k, &[body.set_index]));
        order.push(rec(1, &k, &[body.local_index]));
    }
    for (s, shape) in world.shapes.iter().enumerate().filter(|(_, s)| s.id != NULL_INDEX) {
        let (b, o, p) = skey(s as i32);
        let mut k = b.to_le_bytes().to_vec();
        k.extend_from_slice(&o.to_le_bytes());
        k.extend_from_slice(&p.to_le_bytes());
        slots.push(rec(2, &k, &[shape.id]));
    }
    for c in world.contacts.iter().filter(|c| c.contact_id != NULL_INDEX) {
        let (a, b) = (skey(c.shape_id_a), skey(c.shape_id_b));
        let (lo, hi) = (a.min(b), a.max(b));
        let mut k = Vec::new();
        for (x, y, z) in [lo, hi] {
            k.extend_from_slice(&x.to_le_bytes());
            k.extend_from_slice(&y.to_le_bytes());
            k.extend_from_slice(&z.to_le_bytes());
        }
        k.extend_from_slice(&c.child_index.to_le_bytes());
        ids.push(rec(3, &k, &[c.contact_id, c.set_index]));
        order.push(rec(3, &k, &[c.local_index, c.color_index]));
    }
    for j in world.joints.iter().filter(|j| j.joint_id != NULL_INDEX) {
        let k = j.canonical_key.to_le_bytes();
        ids.push(rec(4, &k, &[j.joint_id, j.set_index]));
        order.push(rec(4, &k, &[j.local_index, j.color_index]));
    }
    for i in world.islands.iter().filter(|i| i.island_id != NULL_INDEX) {
        let k = i.bodies.iter().map(|&b| bkey(b)).min().unwrap_or(0).to_le_bytes();
        ids.push(rec(5, &k, &[i.island_id, i.set_index]));
        order.push(rec(5, &k, &[i.local_index]));
    }
    let print = |mut v: Vec<Vec<u8>>| {
        v.sort_unstable();
        crate::core::hash64_non_zero(&v.concat())
    };
    MaskedPrints { slots: print(slots), ids: print(ids), order: print(order) }
}
