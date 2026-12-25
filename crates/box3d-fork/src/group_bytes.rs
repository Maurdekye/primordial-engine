//! Primordial Engine fork: a saved group ([`GroupImage`]) and a saved static body ([`GroupBody`]) as bytes, for another
//! machine.
//!
//! The bytes hold what the id-free encoding holds ([`crate::id_free`]: through the same masks, so that a field Box3D adds
//! is classed once), and nothing it masks but the shapes' names and the order of what it reads as a set. So a hash of what
//! was read, against one that is trusted, vouches for every value an insert goes by.
//!
//! **Two worlds with the same group write the same bytes,** whatever happened in each before: what is read as a set (contacts, joints, islands,
//! the static bodies) is written in an order that comes from what it is, never from Box3D's ids or slots. And what one body has says nothing
//! of another one's geometry ([`Shared`]). So somebody who has most of a state gets only what differs, by its bytes.
//!
//! **The reader takes bytes from anyone.** It gives `None` rather than panic, reserves nothing the bytes left can't fill,
//! and checks what hashing the result leans on: that every reference names a body the image has, that no body is in two
//! islands, and that geometry gives back the bytes it was read from. What only an insert leans on (a contact's colour, a
//! hull's edges) is the hash's to vouch for: nothing read goes into a world before its hash is compared.
//!
//! SPDX-License-Identifier: MIT

use crate::contact::ContactGeometry;
use crate::contact::TriangleCache;
use crate::core::NULL_INDEX;
use crate::group::{GroupBody, GroupContact, GroupImage, GroupIsland, GroupJoint, GroupRef, GroupShape};
use crate::height_field::{HEIGHT_FIELD_DATA_SIZE, convert_bytes_to_height_field};
use crate::hull::{HULL_DATA_SIZE, convert_bytes_to_hull};
use crate::id_free::{masked_body, masked_contact, masked_joint, masked_joint_sim, masked_shape};
use crate::mesh::{MESH_DATA_SIZE, convert_bytes_to_mesh};
use crate::recording::snapshot::{joints as sj, pod_bodies as sb, pod_contacts as sc};
use crate::recording::{GeometryKind, GeometryRegistry, RecBuffer, SnapReader};
use crate::shape::ShapeGeometry;
use crate::solver_set::{AWAKE_SET, DISABLED_SET, FIRST_SLEEPING_SET, STATIC_SET};
use crate::types::BodyType;

use std::collections::BTreeSet;

/// The fewest bytes one of each takes, for the count checks.
const BODY_MIN: i32 = 64 + sb::BODY_SIM_MIN_BYTES;
const SHAPE_MIN: i32 = 64 + 2 * 24;
const CONTACT_MIN: i32 = 128;
const JOINT_MIN: i32 = 32 + sj::JOINT_SIM_MIN_BYTES;
const ISLAND_MIN: i32 = 4 + 1 + 4 + 4;

fn put_len(buf: &mut RecBuffer, n: usize) {
    buf.append_i32(i32::try_from(n).expect("a count of what one world holds"));
}

/// Bytes with their length before them.
pub fn put_bytes(buf: &mut RecBuffer, bytes: &[u8]) {
    put_len(buf, bytes.len());
    buf.append(bytes);
}

/// [`put_bytes`]' bytes.
pub fn take_bytes<'a>(r: &mut SnapReader<'a>) -> Option<&'a [u8]> {
    let n = r.count(1);
    r.bytes(usize::try_from(n).ok()?)
}

/// The geometry that the shapes of some bodies share. Each has a name that comes from what it is, not from its place: one more or one fewer
/// would change every place after it, and with them the bytes of bodies that nothing happened to.
#[derive(Debug, Default)]
pub struct Shared {
    registry: GeometryRegistry,
    /// By place in the registry.
    names: Vec<u32>,
    taken: BTreeSet<u32>,
}

impl Shared {
    /// The name of the registry's `at`-th, which is the newest one or one that has its name.
    fn name(&mut self, at: u32) -> u32 {
        if let Some(name) = self.names.get(at as usize) {
            return *name;
        }
        debug_assert_eq!(at as usize, self.names.len(), "each is named as it comes");
        let mut name = self.registry.entries[at as usize].content_hash as u32;
        while !self.taken.insert(name) {
            name = name.wrapping_add(1);
        }
        self.names.push(name);
        name
    }
}

/// The geometry shapes share, by name, written once ahead of the bodies that name it.
pub fn write_geometry(buf: &mut RecBuffer, shared: &Shared) {
    let mut all: Vec<_> = shared.names.iter().zip(&shared.registry.entries).collect();
    all.sort_unstable_by_key(|(name, _)| **name);
    put_len(buf, all.len());
    for (name, e) in all {
        buf.append_u32(*name);
        buf.append_u8(e.kind as u8);
        put_bytes(buf, &e.bytes);
    }
}

/// [`write_geometry`]'s, for the bodies after it. A hull is one allocation for all shapes that have it.
pub struct Geometries {
    /// By name, rising.
    all: Vec<(u32, ShapeGeometry)>,
    /// What each takes in bytes, and how many bytes shapes may still copy: a mesh or a height field is copied for each
    /// shape that has it, so a few bytes a shape could ask for any amount.
    sizes: Vec<usize>,
    copies_left: std::cell::Cell<usize>,
}

/// The most mesh and height field bytes one reader copies: this many times the bytes it reads from, so that a few bytes
/// can't ask for any amount, and [`LEAST_COPIED`] in any case. Past that it refuses, and its caller asks for the whole image.
const COPIED_PER_BYTE: usize = 16;
const LEAST_COPIED: usize = 16 << 20;

impl Geometries {
    /// The one of this name, for one shape.
    fn get(&self, name: u32) -> Option<ShapeGeometry> {
        let at = self.all.binary_search_by_key(&name, |(n, _)| *n).ok()?;
        let g = &self.all[at].1;
        if !matches!(g, ShapeGeometry::Hull(_)) {
            self.copies_left.set(self.copies_left.get().checked_sub(self.sizes[at])?);
        }
        Some(g.clone())
    }
}

pub fn read_geometry(r: &mut SnapReader<'_>) -> Option<Geometries> {
    let n = r.count(4 + 1 + 4);
    let (mut all, mut sizes) = (Vec::<(u32, ShapeGeometry)>::new(), Vec::new());
    for _ in 0..n {
        let name = r.u32();
        if all.last().is_some_and(|(before, _)| *before >= name) {
            return None;
        }
        let kind = r.u8();
        let bytes = take_bytes(r)?;
        let (geometry, back) = match kind {
            k if k == GeometryKind::Hull as u8 => {
                let h = convert_bytes_to_hull(bytes)?;
                let ends = [
                    (h.vertex_offset, h.vertices.len()),
                    (h.point_offset, 12 * h.points.len()),
                    (h.edge_offset, 4 * h.edges.len()),
                    (h.plane_offset, 16 * h.planes.len()),
                    (h.face_offset, h.faces.len()),
                    (h.soa_vertex_offset, 4 * h.soa_vertices.len()),
                    (h.soa_normal_offset, 4 * h.soa_normals.len()),
                    (h.edge_cosine_offset, 4 * h.edge_cosines.len()),
                ];
                let back = in_order(HULL_DATA_SIZE, &ends, bytes.len()).then(|| h.to_bytes());
                (ShapeGeometry::Hull(std::sync::Arc::new(h)), back)
            }
            k if k == GeometryKind::Mesh as u8 => {
                let m = convert_bytes_to_mesh(bytes)?;
                let ends = [
                    (m.node_offset, 32 * m.nodes.len()),
                    (m.vertex_offset, 12 * m.vertices.len()),
                    (m.triangle_offset, 12 * m.triangles.len()),
                    (m.material_offset, m.material_indices.len()),
                    (m.flags_offset, m.flags.len()),
                ];
                let back = in_order(MESH_DATA_SIZE, &ends, bytes.len()).then(|| m.to_bytes());
                (ShapeGeometry::Mesh { data: m, scale: crate::math_functions::VEC3_ZERO }, back)
            }
            k if k == GeometryKind::HeightField as u8 => {
                let f = convert_bytes_to_height_field(bytes)?;
                let ends = [
                    (f.heights_offset, 2 * f.compressed_heights.len()),
                    (f.material_offset, f.material_indices.len()),
                    (f.flags_offset, f.flags.len()),
                ];
                let back = in_order(HEIGHT_FIELD_DATA_SIZE, &ends, bytes.len()).then(|| f.to_bytes());
                (ShapeGeometry::HeightField(f), back)
            }
            _ => return None,
        };
        // What goes into the hash is what the geometry writes, so it has to be all there was.
        if back.as_deref() != Some(bytes) {
            return None;
        }
        all.push((name, geometry));
        sizes.push(bytes.len());
    }
    let most = r.size().saturating_mul(COPIED_PER_BYTE).max(LEAST_COPIED);
    r.ok.then_some(Geometries { all, sizes, copies_left: std::cell::Cell::new(most) })
}

/// Whether sections written one after another behind `header` bytes, each at its offset or behind the one before, end
/// within `total`: else `to_bytes` would give more bytes than it says.
fn in_order(header: usize, sections: &[(i32, usize)], total: usize) -> bool {
    let end = sections.iter().fold(header, |at, &(offset, len)| at.max(offset.max(0) as usize).saturating_add(len));
    end <= total
}

/// A body with its shapes ([`crate::group::save_static`]'s, or a group's member), its shared geometry put into `geometry`.
/// `None` for a compound shape, which no image holds.
pub fn write_body(buf: &mut RecBuffer, b: &GroupBody, geometry: &mut Shared) -> Option<()> {
    buf.append_i32(b.body.set_index.min(FIRST_SLEEPING_SET));
    sb::ser_body(buf, &masked_body(&b.body));
    sb::ser_body_sim(buf, &crate::body::BodySim { body_id: 0, ..b.sim });
    buf.append_bool(b.state.is_some());
    if let Some(state) = &b.state {
        sb::ser_body_state(buf, state);
    }
    put_len(buf, b.shapes.len());
    for s in &b.shapes {
        sc::ser_shape_scalars(buf, &masked_shape(&s.shape), false);
        put_len(buf, s.shape.materials.len());
        for m in &s.shape.materials {
            buf.append_material(*m);
        }
        let mut shared = |buf: &mut RecBuffer, put: &dyn Fn(&mut GeometryRegistry) -> u32| {
            let at = put(&mut geometry.registry);
            buf.append_u8(2);
            buf.append_u32(geometry.name(at));
        };
        match &s.shape.geometry {
            ShapeGeometry::Sphere(g) => {
                buf.append_u8(0);
                buf.append_sphere(*g);
            }
            ShapeGeometry::Capsule(g) => {
                buf.append_u8(1);
                buf.append_capsule(*g);
            }
            ShapeGeometry::Hull(g) => shared(buf, &|r| r.intern_hull(g)),
            ShapeGeometry::Mesh { data, scale } => {
                shared(buf, &|r| r.intern_mesh(data));
                buf.append_vec3(*scale);
            }
            ShapeGeometry::HeightField(g) => shared(buf, &|r| r.intern_height_field(g)),
            ShapeGeometry::Compound(_) => return None,
        }
        buf.append_aabb(s.fat);
        buf.append_aabb(s.tree_box);
        buf.append_bool(s.moved);
        put_bytes(buf, s.name.as_bytes());
    }
    Some(())
}

/// [`write_body`]'s, a static one or a moving one. Its slots and links are none.
pub fn read_body(r: &mut SnapReader<'_>, geometry: &Geometries, is_static: bool) -> Option<GroupBody> {
    let set_index = r.i32();
    let mut body = sb::des_body(r);
    let kind_fits = if is_static {
        set_index == STATIC_SET && body.type_ == BodyType::Static
    } else {
        [DISABLED_SET, AWAKE_SET, FIRST_SLEEPING_SET].contains(&set_index) && body.type_ != BodyType::Static
    };
    if !kind_fits {
        return None;
    }
    body.set_index = set_index;
    (body.local_index, body.body_move_index, body.id) = (NULL_INDEX, NULL_INDEX, NULL_INDEX);
    (body.head_contact_key, body.head_shape_id) = (NULL_INDEX, NULL_INDEX);
    (body.head_chain_id, body.head_joint_key) = (NULL_INDEX, NULL_INDEX);
    (body.island_id, body.island_index) = (NULL_INDEX, NULL_INDEX);
    (body.name_id, body.generation) = (0, 0);
    let sim = sb::des_body_sim(r);
    let has_state = r.bool();
    if has_state != (set_index == AWAKE_SET) {
        return None;
    }
    let state = has_state.then(|| sb::des_body_state(r));
    let n = r.count(SHAPE_MIN);
    let mut shapes = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let mut shape = sc::des_shape_scalars(r);
        (shape.id, shape.body_id, shape.name_id, shape.generation) = (NULL_INDEX, NULL_INDEX, 0, 0);
        (shape.prev_shape_id, shape.next_shape_id) = (NULL_INDEX, NULL_INDEX);
        (shape.sensor_index, shape.proxy_key) = (NULL_INDEX, NULL_INDEX);
        shape.materials = (0..r.count(sc::MATERIAL_MIN_BYTES)).map(|_| r.material()).collect();
        shape.geometry = match r.u8() {
            0 => ShapeGeometry::Sphere(r.sphere()),
            1 => ShapeGeometry::Capsule(r.capsule()),
            2 => match geometry.get(r.u32())? {
                ShapeGeometry::Mesh { data, .. } => ShapeGeometry::Mesh { data, scale: r.vec3() },
                other => other,
            },
            _ => return None,
        };
        let (fat, tree_box, moved) = (r.aabb(), r.aabb(), r.bool());
        let name = std::str::from_utf8(take_bytes(r)?).ok()?.to_string();
        shapes.push(GroupShape { shape, fat, tree_box, moved, name });
    }
    r.ok.then_some(GroupBody { body, sim, state, shapes, name: String::new() })
}

/// What a reference is written as, with the static bodies where they are written.
fn as_written(r: GroupRef, statics: &[usize]) -> (u8, usize) {
    match r {
        GroupRef::Member(m) => (0, m),
        GroupRef::Static(s) => (1, statics[s]),
    }
}

fn put_ref(buf: &mut RecBuffer, (tag, at): (u8, usize)) {
    buf.append_u8(tag);
    put_len(buf, at);
}

/// A reference to one of `members` bodies or `statics` static ones.
fn take_ref(r: &mut SnapReader<'_>, members: usize, statics: usize) -> Option<GroupRef> {
    let tag = r.u8();
    let at = usize::try_from(r.i32()).ok()?;
    match tag {
        0 if at < members => Some(GroupRef::Member(at)),
        1 if at < statics => Some(GroupRef::Static(at)),
        _ => None,
    }
}

/// A group, its shared geometry put into `geometry`. Its bodies are in an order that doesn't come from Box3D already. The caller says what only their keys tell: where among the static
/// bodies each of those that its records refer to is written, and in what order its `joints` are.
pub fn write_group(
    buf: &mut RecBuffer,
    image: &GroupImage,
    (statics, joints): (&[usize], &[usize]),
    geometry: &mut Shared,
) -> Option<()> {
    put_len(buf, image.bodies.len());
    for b in &image.bodies {
        write_body(buf, b, geometry)?;
    }
    let written = |r: GroupRef| as_written(r, statics);
    // No two are between the same shapes with the same child.
    let mut contacts: Vec<&GroupContact> = image.contacts.iter().collect();
    contacts.sort_unstable_by_key(|c| (written(c.a.0), c.a.1, written(c.b.0), c.b.1, c.contact.child_index));
    put_len(buf, contacts.len());
    for c in contacts {
        for (body, place) in [c.a, c.b] {
            put_ref(buf, written(body));
            put_len(buf, place);
        }
        sc::ser_contact_scalars(buf, &masked_contact(&c.contact));
        put_len(buf, c.contact.manifolds.len());
        for m in &c.contact.manifolds {
            sc::ser_manifold(buf, m);
        }
        if let ContactGeometry::Mesh(m) = &c.contact.geometry {
            // No set: they are gone through by rising number, and so they lie in every world (`contact::mesh_cache`).
            debug_assert!(m.triangle_cache.windows(2).all(|w| w[0].triangle_index < w[1].triangle_index));
            let mut triangles: Vec<&TriangleCache> = m.triangle_cache.iter().collect();
            triangles.sort_unstable_by_key(|t| t.triangle_index);
            put_len(buf, triangles.len());
            for t in triangles {
                buf.append_i32(t.triangle_index);
                sc::ser_contact_cache(buf, &t.cache);
            }
        }
    }
    put_len(buf, joints.len());
    for j in joints.iter().map(|&j| &image.joints[j]) {
        put_ref(buf, written(j.a));
        put_ref(buf, written(j.b));
        sj::ser_joint(buf, &masked_joint(&j.joint));
        sj::ser_joint_sim(buf, &masked_joint_sim(&j.sim));
    }
    let members = |i: &GroupIsland| {
        let mut bodies = i.bodies.clone();
        bodies.sort_unstable();
        bodies
    };
    // No body is in two of them.
    let mut islands: Vec<_> = image.islands.iter().map(|i| (members(i), i)).collect();
    islands.sort_unstable_by(|x, y| x.0.cmp(&y.0));
    put_len(buf, islands.len());
    for (bodies, i) in islands {
        buf.append_i32(i.constraint_remove_count);
        buf.append_bool(i.asleep);
        put_len(buf, bodies.len());
        bodies.into_iter().for_each(|b| put_len(buf, b));
    }
    Some(())
}

/// [`write_group`]'s, whose records may refer to `statics` static bodies, as saved at `step`.
pub fn read_group(r: &mut SnapReader<'_>, geometry: &Geometries, statics: usize, step: u64) -> Option<GroupImage> {
    let n = r.count(BODY_MIN);
    let mut bodies = Vec::with_capacity(n as usize);
    for _ in 0..n {
        bodies.push(read_body(r, geometry, false)?);
    }
    // One end is a member, and a member has the shape named.
    let joins = |a: GroupRef, b: GroupRef| !matches!((a, b), (GroupRef::Static(_), GroupRef::Static(_)));
    let n = r.count(CONTACT_MIN);
    let mut contacts = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let mut side = || -> Option<(GroupRef, usize)> {
            let body = take_ref(r, bodies.len(), statics)?;
            let place = usize::try_from(r.i32()).ok()?;
            let there = match body {
                GroupRef::Member(m) => place < bodies[m].shapes.len(),
                GroupRef::Static(_) => true,
            };
            there.then_some((body, place))
        };
        let (a, b) = (side()?, side()?);
        if !joins(a.0, b.0) {
            return None;
        }
        let mut contact = sc::des_contact_scalars(r);
        contact.manifolds = (0..r.count(sc::MANIFOLD_MIN_BYTES)).map(|_| sc::des_manifold(r)).collect();
        if let ContactGeometry::Mesh(m) = &mut contact.geometry {
            m.triangle_cache = (0..r.count(8))
                .map(|_| TriangleCache { triangle_index: r.i32(), cache: sc::des_contact_cache(r) })
                .collect();
            // Their order counts, and the hash doesn't tell it.
            if !m.triangle_cache.windows(2).all(|w| w[0].triangle_index < w[1].triangle_index) {
                return None;
            }
        }
        contacts.push(GroupContact { contact, a, b });
    }
    let n = r.count(JOINT_MIN);
    let mut joints = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let (a, b) = (take_ref(r, bodies.len(), statics)?, take_ref(r, bodies.len(), statics)?);
        if !joins(a, b) {
            return None;
        }
        joints.push(GroupJoint { joint: sj::des_joint(r), sim: sj::des_joint_sim(r), a, b });
    }
    let n = r.count(ISLAND_MIN);
    let mut islands = Vec::with_capacity(n as usize);
    let mut in_one = vec![false; bodies.len()];
    for _ in 0..n {
        let (constraint_remove_count, asleep) = (r.i32(), r.bool());
        let members: Vec<usize> = (0..r.count(4)).map(|_| usize::try_from(r.i32()).unwrap_or(usize::MAX)).collect();
        for &m in &members {
            if std::mem::replace(in_one.get_mut(m)?, true) {
                return None;
            }
        }
        if members.is_empty() {
            return None;
        }
        islands.push(GroupIsland { bodies: members, constraint_remove_count, asleep, stands: false });
    }
    // Which bodies are in an island is told by the islands alone: the reader's bodies name none.
    for (b, _) in bodies.iter_mut().zip(&in_one).filter(|(_, i)| **i) {
        b.body.island_id = 0;
    }
    r.ok.then_some(GroupImage { bodies, contacts, joints, islands, step_index: step })
}
