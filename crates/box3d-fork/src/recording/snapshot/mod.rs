//! World snapshot serialize/deserialize.
//! Port of world_snapshot.c — field-by-field for Vec-backed Rust pools.
//!
//! SPDX-FileCopyrightText: 2026 Erin Catto
//! SPDX-License-Identifier: MIT

pub(crate) mod joints;
pub(crate) mod pod_bodies;
pub(crate) mod pod_contacts;
pub(crate) mod pods;
#[cfg(test)]
mod record_tests;

use crate::compound::{
    COMPOUND_CAPSULE_SIZE, COMPOUND_DATA_SIZE, COMPOUND_SPHERE_SIZE, COMPOUND_VERSION,
};
use crate::constants::GRAPH_COLOR_COUNT;
use crate::constraint_graph::OVERFLOW_INDEX;
use crate::height_field::{HEIGHT_FIELD_DATA_SIZE, HEIGHT_FIELD_VERSION};
use crate::hull::{HULL_DATA_SIZE, HULL_VERSION};
use crate::island::Island;
use crate::mesh::{MESH_DATA_SIZE, MESH_NODE_SIZE, MESH_TRIANGLE_SIZE, MESH_VERSION};
use crate::recording::buffer::{RecBuffer, SnapReader};
use crate::recording::registry::GeometryRegistry;
use crate::sensor::Sensor;
use crate::types::{default_world_def, BODY_TYPE_COUNT};
use crate::world::World;

use pod_bodies::*;
use pod_contacts::*;
use pods::*;

/// Snapshot image magic 'BNS3'. (B3_SNAP_MAGIC)
pub const SNAP_MAGIC: u32 = 0x3353_4E42;
/// Snapshot format version — v2 added the name cache, v3 added `Body::safety_factor`, v5
/// moved the broad phase to the tree against tree pair traversal (move buffer removed), v7
/// split the fat AABBs into a world array and kept the contact body sim locators (same-step
/// restitution), v10 stores the world restitution iterations and the restitution propagation
/// flag (0x10) in the world config (post solve restitution), v11 stores the world isotropic
/// inertia tolerance in the world config (isotropic inertia tolerance).
/// (B3_SNAP_VERSION)
pub const SNAP_VERSION: u32 = 11;
/// Rust field-layout version — bump when serialized record layouts change.
/// v2: `Body` record gained `safety_factor` (C gets the equivalent change for free because
/// b3ComputeLayoutHash hashes `sizeof( b3Body )`).
/// v3: the tree record gained parents and proxies with the new 32-byte node (C: sizeof(
/// b3TreeNode ) changes and b3ComputeLayoutHash mixes in sizeof( b3TreeProxy )).
/// v4: the shape record lost `fat_aabb` (now the `World::fat_aabbs` section) and the contact
/// record stores the encoded body sim locators (C: sizeof( b3Shape ) changes).
/// v5: the local inertia moved from the body record to the body sim record (C: sizeof( b3Body )
/// and sizeof( b3BodySim ) change).
pub const SNAP_LAYOUT_VERSION: u32 = 5;

pub const SNAP_FLAG_VALIDATION: u32 = 0x1;
pub const SNAP_FLAG_DOUBLE_PRECISION: u32 = 0x2;

/// Layout hash for the Rust field-by-field format. (adapted from b3ComputeLayoutHash)
pub fn compute_layout_hash() -> u32 {
    let mut h = 2166136261u32;
    macro_rules! mix {
        ($x:expr) => {{
            h ^= $x as u32;
            h = h.wrapping_mul(16777619);
        }};
    }
    mix!(SNAP_LAYOUT_VERSION);
    mix!(GRAPH_COLOR_COUNT);
    mix!(BODY_TYPE_COUNT);
    mix!(core::mem::size_of::<i32>());
    mix!(core::mem::size_of::<f32>());
    mix!(core::mem::size_of::<u64>());
    // Upstream 5d83df8 mixes in the geometry blob layouts and versions, since snapshot images
    // reference registry blobs. The port mixes the C blob sizes it tracks (the per-element
    // hull vertex, half edge, face, and plane sizes have no port constant; a change to them
    // changes HULL_VERSION) and the four geometry versions.
    mix!(HULL_DATA_SIZE);
    mix!(MESH_DATA_SIZE);
    mix!(MESH_NODE_SIZE);
    mix!(MESH_TRIANGLE_SIZE);
    mix!(HEIGHT_FIELD_DATA_SIZE);
    mix!(COMPOUND_DATA_SIZE);
    mix!(COMPOUND_CAPSULE_SIZE);
    mix!(COMPOUND_SPHERE_SIZE);
    mix!(HULL_VERSION & 0xFFFF_FFFF);
    mix!(HULL_VERSION >> 32);
    mix!(MESH_VERSION & 0xFFFF_FFFF);
    mix!(MESH_VERSION >> 32);
    mix!(HEIGHT_FIELD_VERSION & 0xFFFF_FFFF);
    mix!(HEIGHT_FIELD_VERSION >> 32);
    mix!(COMPOUND_VERSION & 0xFFFF_FFFF);
    mix!(COMPOUND_VERSION >> 32);
    #[cfg(feature = "double-precision")]
    mix!(1u32);
    #[cfg(not(feature = "double-precision"))]
    mix!(0u32);
    h
}

/// Serialize the live world into `buf`, interning shape geometry into `registry`.
/// Returns the byte count written. (b3SerializeWorld)
pub fn serialize_world(world: &World, buf: &mut RecBuffer, registry: &mut GeometryRegistry) -> i32 {
    let start = buf.size();

    buf.append_u32(SNAP_MAGIC);
    buf.append_u32(SNAP_VERSION);
    buf.append_u32(compute_layout_hash());
    // Built without `mut` so release float builds (both flags compiled out) don't warn.
    let validation_flag = if cfg!(debug_assertions) {
        SNAP_FLAG_VALIDATION
    } else {
        0
    };
    let precision_flag = if cfg!(feature = "double-precision") {
        SNAP_FLAG_DOUBLE_PRECISION
    } else {
        0
    };
    let flags = validation_flag | precision_flag;
    buf.append_u32(flags);

    ser_world_config(buf, world);

    ser_id_pool(buf, &world.body_id_pool);
    ser_id_pool(buf, &world.shape_id_pool);
    ser_id_pool(buf, &world.contact_id_pool);
    ser_id_pool(buf, &world.joint_id_pool);
    ser_id_pool(buf, &world.island_id_pool);
    ser_id_pool(buf, &world.solver_set_id_pool);

    buf.append_i32(world.solver_sets.len() as i32);
    for set in &world.solver_sets {
        ser_solver_set(buf, set);
    }

    buf.append_i32(world.bodies.len() as i32);
    for body in &world.bodies {
        ser_body(buf, body);
    }

    ser_shapes(buf, world, registry);
    ser_fat_aabbs(buf, world);
    ser_contacts(buf, world);

    buf.append_i32(world.joints.len() as i32);
    for joint in &world.joints {
        ser_joint(buf, joint);
    }

    buf.append_i32(world.sensors.len() as i32);
    for s in &world.sensors {
        buf.append_i32(s.shape_id);
        ser_visitors(buf, &s.hits);
        ser_visitors(buf, &s.overlaps1);
        ser_visitors(buf, &s.overlaps2);
    }

    buf.append_i32(world.islands.len() as i32);
    for island in &world.islands {
        buf.append_i32(island.set_index);
        buf.append_i32(island.local_index);
        buf.append_i32(island.island_id);
        buf.append_i32(island.constraint_remove_count);
        ser_i32_array(buf, &island.bodies);
        ser_contact_links(buf, &island.contacts);
        ser_joint_links(buf, &island.joints);
    }

    for t in 0..BODY_TYPE_COUNT {
        ser_tree(buf, &world.broad_phase.trees[t]);
    }
    ser_hash_set(buf, &world.broad_phase.pair_set);

    for c in 0..GRAPH_COLOR_COUNT as usize {
        ser_graph_color(
            buf,
            &world.constraint_graph.colors[c],
            c == OVERFLOW_INDEX as usize,
        );
    }

    ser_names(buf, &world.names);

    buf.size() - start
}

/// Serialize the world name cache. (b3SerNames)
fn ser_names(buf: &mut RecBuffer, cache: &crate::name_cache::NameCache) {
    buf.append_i32(cache.entries.len() as i32);
    for entry in &cache.entries {
        buf.append_u32(entry.hash);
        buf.append_i32(entry.length);
        buf.append(entry.name.as_bytes());
    }
}

/// Deserialize the world name cache. (b3DesNames)
fn des_names(r: &mut SnapReader, cache: &mut crate::name_cache::NameCache) {
    let count = r.i32();

    // sizeof(b3NameEntry) == 16, minimum 8 stream bytes per entry (hash + length).
    if r.ok && !r.check_count(count, 16, 8) {
        r.ok = false;
    }

    if !r.ok {
        return;
    }

    cache.entries.reserve(count.max(0) as usize);
    for _ in 0..count {
        let hash = r.u32();
        let length = r.i32();
        if !r.ok || length < 0 {
            r.ok = false;
            return;
        }
        let bytes = match r.bytes(length as usize) {
            Some(b) => b,
            None => {
                r.ok = false;
                return;
            }
        };
        let name = String::from_utf8_lossy(bytes).into_owned();
        cache.load_name(hash, name, length);
    }
}

/// Overwrite a freshly-created (shell) world with the simulation state in the
/// snapshot image. Geometry references resolve via `slots`. (b3DeserializeIntoShell)
pub fn deserialize_into_shell(
    data: &[u8],
    world: &mut World,
    slots: &mut [crate::recording::registry::RegistrySlot],
) -> bool {
    if data.len() < 16 {
        return false;
    }

    let mut r = SnapReader::new(data);
    let magic = r.u32();
    let version = r.u32();
    let layout_hash = r.u32();
    let flags = r.u32();
    if magic != SNAP_MAGIC || version != SNAP_VERSION {
        return false;
    }
    let image_double = (flags & SNAP_FLAG_DOUBLE_PRECISION) != 0;
    #[cfg(feature = "double-precision")]
    let build_double = true;
    #[cfg(not(feature = "double-precision"))]
    let build_double = false;
    if image_double != build_double {
        return false;
    }
    if layout_hash != compute_layout_hash() {
        return false;
    }

    free_live_shapes(world);
    // Clear contact/sensor/island heap before overwrite
    world.contacts.clear();
    world.sensors.clear();
    world.islands.clear();

    des_world_config(&mut r, world);

    world.body_id_pool = des_id_pool(&mut r);
    world.shape_id_pool = des_id_pool(&mut r);
    world.contact_id_pool = des_id_pool(&mut r);
    world.joint_id_pool = des_id_pool(&mut r);
    world.island_id_pool = des_id_pool(&mut r);
    world.solver_set_id_pool = des_id_pool(&mut r);

    let set_count = r.i32();
    if r.ok && !r.check_count(set_count, 24, 24) {
        r.ok = false;
    }
    if !r.ok {
        return false;
    }
    world.solver_sets.clear();
    world.solver_sets.reserve(set_count.max(0) as usize);
    for _ in 0..set_count.max(0) {
        world.solver_sets.push(des_solver_set(&mut r));
    }
    crate::solver_set::order_sleeping_sets(world);
    // No snapshot holds one that stands still.
    world.stood.clear();
    world.went_on.clear();
    if !r.ok {
        return false;
    }

    let body_count = r.i32();
    if r.ok && !r.check_count(body_count, 64, 64) {
        r.ok = false;
    }
    if !r.ok {
        return false;
    }
    world.bodies.clear();
    world.bodies.reserve(body_count.max(0) as usize);
    for _ in 0..body_count.max(0) {
        world.bodies.push(des_body(&mut r));
    }
    if !r.ok {
        return false;
    }

    des_shapes(&mut r, world, slots);
    if !r.ok {
        return false;
    }

    des_fat_aabbs(&mut r, world);
    if !r.ok {
        return false;
    }

    world.contacts = des_contacts(&mut r);
    if !r.ok {
        return false;
    }

    let joint_count = r.i32();
    if r.ok && !r.check_count(joint_count, 32, 32) {
        r.ok = false;
    }
    if !r.ok {
        return false;
    }
    world.joints.clear();
    world.joints.reserve(joint_count.max(0) as usize);
    for _ in 0..joint_count.max(0) {
        world.joints.push(des_joint(&mut r));
    }

    // Each sensor takes at least its shape id and three visitor counts.
    let sensor_count = r.count(16);
    world.sensors.clear();
    world.sensors.reserve(sensor_count as usize);
    for _ in 0..sensor_count {
        let shape_id = r.i32();
        let hits = des_visitors(&mut r);
        let overlaps1 = des_visitors(&mut r);
        let overlaps2 = des_visitors(&mut r);
        world.sensors.push(Sensor {
            shape_id,
            hits,
            overlaps1,
            overlaps2,
        });
    }

    // Each island takes at least four scalars and three array counts.
    let island_count = r.count(28);
    world.islands.clear();
    world.islands.reserve(island_count as usize);
    for _ in 0..island_count {
        let set_index = r.i32();
        let local_index = r.i32();
        let island_id = r.i32();
        let constraint_remove_count = r.i32();
        let bodies = des_i32_array(&mut r);
        let contacts = des_contact_links(&mut r);
        let joints = des_joint_links(&mut r);
        world.islands.push(Island {
            set_index,
            local_index,
            island_id,
            constraint_remove_count,
            bodies,
            contacts,
            joints,
        });
    }

    for t in 0..BODY_TYPE_COUNT {
        world.broad_phase.trees[t] = des_tree(&mut r);
    }
    world.broad_phase.pair_set = des_hash_set(&mut r);
    // The gathered moved siblings are per step scratch and stay empty
    world.broad_phase.moved_siblings.clear();

    for c in 0..GRAPH_COLOR_COUNT as usize {
        world.constraint_graph.colors[c] = des_graph_color(&mut r, c == OVERFLOW_INDEX as usize);
    }

    des_names(&mut r, &mut world.names);

    // Primordial Engine fork (D3): the swept list is derived from the bodies' flags.
    crate::solver::swept::rebuild_swept_list(world);

    // Primordial Engine fork: the image must be consumed exactly, so no bytes ride along that
    // the state does not hold (a joiner's image is confirmed by hashing all of its bytes).
    r.ok && r.cursor() == data.len()
}

/// Primordial Engine fork: a world's settings (gravity, solver and contact parameters, flags,
/// contact recycling) as image bytes, without the step state. Two worlds with equal settings
/// bytes simulate alike.
pub fn world_settings(world: &World) -> Vec<u8> {
    let mut buf = RecBuffer::new();
    ser_world_settings(&mut buf, world);
    buf.data
}

/// Primordial Engine fork: the settings bytes of a snapshot image (as [`world_settings`] of the
/// world it was saved from), read without restoring it. `None` if the image is too short.
/// A peer restoring an image from elsewhere compares these with its own world's settings
/// before anything is overwritten.
pub fn image_world_settings(data: &[u8]) -> Option<Vec<u8>> {
    // Header (magic, version, layout hash, flags), then ser_world_config: the settings head,
    // the step state, the capacity, then the settings tail (flags byte, recycling parameters
    // if flag 0x20 is set).
    const HEADER: usize = 16;
    const HEAD: usize = 12 + 9 * 4;
    const STEP_STATE: usize = 8 + 5 * 4;
    const CAPACITY: usize = 5 * 4;
    const SCALING: usize = 3 * 4 + 1;
    let tail = HEADER + HEAD + STEP_STATE + CAPACITY;
    let flags = *data.get(tail)?;
    let tail_len = 1 + if flags & 0x20 != 0 { SCALING } else { 0 };
    let mut out = data.get(HEADER..HEADER + HEAD)?.to_vec();
    out.extend_from_slice(data.get(tail..tail + tail_len)?);
    Some(out)
}

/// Convenience: serialize then deserialize into a fresh shell world.
pub fn clone_world_via_snapshot(world: &World) -> Option<World> {
    let mut registry = GeometryRegistry::new();
    let mut buf = RecBuffer::new();
    serialize_world(world, &mut buf, &mut registry);
    let mut slots = registry.to_slots();
    let mut shell = World::new(&default_world_def());
    if deserialize_into_shell(&buf.data, &mut shell, &mut slots) {
        Some(shell)
    } else {
        None
    }
}
