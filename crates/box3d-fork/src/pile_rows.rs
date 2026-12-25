//! Primordial Engine fork: what a file keeps of a pile of touching things beside the things themselves, so that a world
//! built anew from the file holds the pile as if it had never been closed.
//!
//! The file says what each thing is and where, and the world is built from that. The rows hold what is lost then: speeds,
//! sleep, and of each touching contact the points it works with and the forces on them. (The forces alone don't do: a
//! contact keeps its points where they first were until its bodies have moved a little, and new points in slightly other
//! places can't carry the old forces: an uneven tower of 40 fell at the first push.) A contact that doesn't touch isn't
//! kept: the first step finds it again.
//!
//! **The reader takes bytes from anyone.** [`read`] gives an error rather than panic and reserves nothing the bytes left
//! can't fill; [`check`] looks at every value [`put`] or a step goes by, and changes nothing. After it, [`put`] can't fail,
//! so a pile is put back whole or not at all.
//!
//! In the bytes a body is its place in the pile: the members first, then the static bodies.
//!
//! SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use crate::body::BodySim;
use crate::constants::MAX_MANIFOLD_POINTS;
use crate::constraint_graph::{DYNAMIC_COLOR_COUNT, OVERFLOW_INDEX};
use crate::contact::{Contact, ContactCache, ContactGeometry, ConvexContact, contact_flags};
use crate::core::NULL_INDEX;
use crate::distance::SimplexCache;
use crate::group::{GroupBody, GroupContact, GroupImage, GroupRef};
use crate::hull::HullData;
use crate::manifold::{Manifold, SatCache, SeparatingFeature};
use crate::math_functions::{
    Pos, Quat, Transform, Vec3, is_normalized, is_normalized_quat, length, make_matrix_from_quat, mul_mm, neg, offset_pos,
    rotate_vector, sub_pos, transpose,
};
use crate::recording::snapshot::pod_contacts as sc;
use crate::recording::{RecBuffer, SnapReader};
use crate::shape::{ShapeGeometry, shape_flags};
use crate::solver_set::{AWAKE_SET, STATIC_SET};
use crate::types::BodyType;
use crate::world::World;

/// The rows' form. It goes up with every change to what a contact keeps from step to step, too: rows of another form are
/// refused, and their pile opens awake.
pub const VERSION: u32 = 1;

/// The largest values taken, as the engine's own calls hold them (pe-physics' `limits`): a speed (m/s, rad/s), an impulse
/// (N s), a length (m), a friction or a restitution.
const MAX_SPEED: f32 = 1.0e4;
const MAX_IMPULSE: f32 = 1.0e9;
const MAX_LENGTH: f32 = 1.0e5;
const MAX_MATERIAL: f32 = 100.0;
/// Rolling resistance is a material's times a radius.
const MAX_ROLLING: f32 = 1.0e6;
/// How far a member may stand (m) and be turned (each part of the rotation) from where its new body is: what a file loses. A
/// thing under a parent is kept relative to that, so putting the two together rounds in single precision over the way
/// between them: 0.01 mm at 100 m.
const MAX_OFF: f32 = 1.0e-4;
const MAX_TURNED: f32 = 1.0e-5;
/// The most speed (m/s) and spin (rad/s) that all the forces kept on a thing may give it: above what any pile holds (a tonne
/// on a grain of 1 mg could spin it at some 1e11). A limit on the forces alone wouldn't do: a grain under a heavy block bears
/// the block's weight, and the point where a thing is stuck in a wall can lie far outside the thing.
///
/// A step's speed limit doesn't help, as friction and turning forces are let go after it. Squared, and at a point 100 km away,
/// it still is a number.
const MAX_GIVEN: f64 = 1.0e12;

/// The fewest bytes one of each takes, for the count checks.
const MEMBER_MIN: i32 = 4 + 4 + 24 + 16 + 24;
const ISLAND_MIN: i32 = 2;
const CONTACT_MIN: i32 = 128;
/// A contact of a pile at rest has no colour; it gets one when the pile wakes.
const NO_COLOR: u8 = u8::MAX;
const NO_ISLAND: u32 = u32::MAX;

/// Why a pile isn't put back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Rows of another form ([`VERSION`]).
    Version(u32),
    /// The bytes end early, go on too long, or name something the pile hasn't got.
    Malformed,
    /// The body at this place stands or is turned otherwise than when the rows were written.
    Moved(usize),
    /// The body at this place isn't newly built: it touches something, or is asleep, or has a joint.
    NotNew(usize),
    /// A joint holds two of its things: nothing puts one back yet.
    Joints,
    /// A value no step could have left, by its kind.
    Value(&'static str),
    /// A contact its two shapes can't have.
    Contact,
}

/// One member's motion.
#[derive(Clone, Copy, Debug)]
struct Motion {
    island: u32,
    sleep_time: f32,
    /// Its centre of mass and its rotation to the last bit: a file rounds what it holds of them.
    center: Pos,
    rotation: Quat,
    linear: Vec3,
    angular: Vec3,
}

#[derive(Clone, Copy, Debug)]
struct Island {
    /// Something was taken out of it, so it's split before it may sleep. The world counts how much, but asks only whether; a
    /// count from a file could run over.
    lost: bool,
    asleep: bool,
}

/// A touching contact: each side's body by its place and the shape by its place on the body, and of the contact its
/// cached poses, its material values, its manifolds and its convex cache.
#[derive(Clone, Debug)]
struct Kept {
    a: (usize, usize),
    b: (usize, usize),
    color: u8,
    contact: Contact,
}

/// A pile's rows as read.
#[derive(Clone, Debug)]
pub struct Pile {
    /// What physics had built of each body ([`built_bytes`], hashed by the caller), the members' first.
    pub built: Vec<u64>,
    members: Vec<Motion>,
    statics: usize,
    islands: Vec<Island>,
    contacts: Vec<Kept>,
    joints: u32,
}

impl Pile {
    /// How many members and static bodies it has.
    pub fn bodies(&self) -> (usize, usize) {
        (self.members.len(), self.statics)
    }

    pub fn contacts(&self) -> usize {
        self.contacts.len()
    }

    /// The one island of a contact's members; `None` if they are in two or in none.
    fn island_of(&self, k: &Kept) -> Option<usize> {
        let mut of = [k.a.0, k.b.0].into_iter().filter_map(|at| self.members.get(at)).map(|m| m.island);
        let first = of.next()?;
        (first != NO_ISLAND && of.all(|i| i == first)).then_some(first as usize)
    }

    pub fn asleep(&self) -> bool {
        self.members.iter().all(|m| self.islands.get(m.island as usize).is_some_and(|i| i.asleep))
    }
}

/// A body's place from its centre of mass, as a step works it out at its end.
fn place_of(center: Pos, q: Quat, local_center: Vec3) -> Pos {
    offset_pos(center, neg(rotate_vector(q, local_center)))
}

/// What [`write`] gives of one pile.
pub struct Written {
    /// Which of the image's members and static bodies the bytes name, in the order of their places.
    pub members: Vec<usize>,
    pub statics: Vec<usize>,
    pub bytes: Vec<u8>,
}

/// What physics built of a body, for the hash that tells whether a new one is the same: its kind, its mass and its shapes
/// with their densities and materials. No id, and nothing that a step changes. Where it is and how it's turned is in the
/// rows for a member; the caller adds it for a static body.
pub fn built_bytes(b: &GroupBody) -> Vec<u8> {
    let mut buf = RecBuffer::new();
    buf.append_u8(b.body.type_ as u8);
    buf.append_f32(b.body.mass);
    buf.append_i32(b.shapes.len() as i32);
    for s in &b.shapes {
        buf.append_f32(s.shape.density);
        buf.append_material(s.shape.material);
        buf.append_i32(s.shape.materials.len() as i32);
        for m in &s.shape.materials {
            buf.append_material(*m);
        }
        sc::ser_geometry_content(&mut buf, &s.shape.geometry);
    }
    buf.data
}

/// One pile of an image, as [`write`] gathers it.
#[derive(Default)]
struct Part<'a> {
    members: Vec<usize>,
    contacts: Vec<&'a GroupContact>,
    joints: u32,
}

/// The least of the members joined with `i`.
fn root(joined: &mut [usize], mut i: usize) -> usize {
    while joined[i] != i {
        joined[i] = joined[joined[i]];
        i = joined[i];
    }
    i
}

/// The rows of `image`'s members that `keep` keeps, with the static bodies they touch of those `static_key` names, one
/// [`Written`] for each pile, by its first member. The rest is left out as if it had just left the world: what it touched is
/// awake. `built` and `built_static` give the hash of a member and of a static body.
///
/// A pile is what touches, a joint holds or an island has together. An image can hold several, joined only by contacts that
/// don't touch, which a file doesn't keep.
///
/// **The bytes say nothing of the world they were written in**: the static bodies come in `static_key`'s order and the
/// islands in that of their first members, so a pile at rest that was put back gives the same bytes again. (The contacts come
/// in the order of their ids, which [`put`] gives them anew in the rows' order.)
pub fn write<K: Ord>(
    image: &GroupImage,
    keep: impl Fn(usize) -> bool,
    static_key: impl Fn(usize) -> Option<K>,
    built: impl Fn(usize) -> u64,
    built_static: impl Fn(usize) -> u64,
) -> Vec<Written> {
    let all = image.bodies.len();
    let keeps: Vec<bool> = (0..all).map(keep).collect();
    let mut island_of = vec![None; all];
    for (n, i) in image.islands.iter().enumerate() {
        i.bodies.iter().for_each(|&b| island_of[b] = Some(n));
    }
    // Which islands lose something with the bodies left out.
    let mut lost = vec![false; image.islands.len()];
    let mut joined: Vec<usize> = (0..all).collect();
    // The member a contact or joint between `a` and `b` is found by, where both are kept; it joins them. Both sides are in one
    // island, or one is static.
    let mut kept = |a: GroupRef, b: GroupRef| -> Option<usize> {
        let stays = |r: GroupRef| match r {
            GroupRef::Member(i) => keeps[i],
            GroupRef::Static(s) => static_key(s).is_some(),
        };
        let member = match (a, b) {
            (GroupRef::Member(i), _) | (_, GroupRef::Member(i)) => i,
            _ => return None,
        };
        if !stays(a) || !stays(b) {
            if let Some(n) = island_of[member] {
                lost[n] = true;
            }
            return None;
        }
        if let (GroupRef::Member(i), GroupRef::Member(j)) = (a, b) {
            join(&mut joined, i, j);
        }
        Some(member)
    };
    let touching = image.contacts.iter().filter(|c| c.contact.flags & contact_flags::TOUCHING != 0);
    let contacts: Vec<_> = touching.filter_map(|c| kept(c.a.0, c.b.0).map(|m| (m, c))).collect();
    let joints: Vec<_> = image.joints.iter().filter_map(|j| kept(j.a, j.b)).collect();
    for i in &image.islands {
        let mut of = i.bodies.iter().copied().filter(|&b| keeps[b]);
        if let Some(first) = of.next() {
            of.for_each(|b| join(&mut joined, first, b));
        }
    }
    let mut parts: BTreeMap<usize, Part<'_>> = BTreeMap::new();
    for i in (0..all).filter(|&i| keeps[i]) {
        parts.entry(root(&mut joined, i)).or_default().members.push(i);
    }
    for (m, c) in contacts {
        parts.entry(root(&mut joined, m)).or_default().contacts.push(c);
    }
    for m in joints {
        parts.entry(root(&mut joined, m)).or_default().joints += 1;
    }
    let rows = |p: Part<'_>| write_part(image, p, &island_of, &lost, &static_key, &built, &built_static);
    parts.into_values().map(rows).collect()
}

fn join(joined: &mut [usize], a: usize, b: usize) {
    let (a, b) = (root(joined, a), root(joined, b));
    joined[a.max(b)] = a.min(b);
}

fn write_part<K: Ord>(
    image: &GroupImage,
    part: Part<'_>,
    island_of: &[Option<usize>],
    lost: &[bool],
    static_key: impl Fn(usize) -> Option<K>,
    built: impl Fn(usize) -> u64,
    built_static: impl Fn(usize) -> u64,
) -> Written {
    let Part { members, contacts, joints } = part;
    let touched = contacts.iter().flat_map(|c| [c.a.0, c.b.0]).filter_map(|r| match r {
        GroupRef::Static(s) => Some((static_key(s), s)),
        GroupRef::Member(_) => None,
    });
    let statics: BTreeMap<Option<K>, usize> = touched.collect();
    let statics: Vec<usize> = statics.into_values().collect();
    let place: BTreeMap<usize, usize> = statics.iter().enumerate().map(|(at, &s)| (s, members.len() + at)).collect();

    let mut buf = RecBuffer::new();
    buf.append_u32(VERSION);
    let len = |buf: &mut RecBuffer, n: usize| buf.append_u32(u32::try_from(n).expect("a count of what one world holds"));
    len(&mut buf, members.len());
    len(&mut buf, statics.len());
    len(&mut buf, contacts.len());
    buf.append_u32(joints);
    members.iter().for_each(|&i| buf.append_u64(built(i)));
    statics.iter().for_each(|&s| buf.append_u64(built_static(s)));

    let mut numbers = BTreeMap::new();
    let mut islands = Vec::new();
    for n in members.iter().filter_map(|&i| island_of[i]) {
        numbers.entry(n).or_insert_with(|| {
            islands.push(n);
            islands.len() as u32 - 1
        });
    }
    len(&mut buf, islands.len());
    let asleep = |n: usize| image.islands[n].asleep && !lost[n];
    for &n in &islands {
        buf.append_bool(image.islands[n].constraint_remove_count > 0 || lost[n]);
        buf.append_bool(asleep(n));
    }
    for &i in &members {
        let b = &image.bodies[i];
        let island = island_of[i];
        buf.append_u32(island.map_or(NO_ISLAND, |n| numbers[&n]));
        // What just lost something wakes, and its timer starts anew.
        let woken = island.is_some_and(|n| image.islands[n].asleep && !asleep(n));
        buf.append_f32(if woken { 0.0 } else { b.body.sleep_time });
        let still = (crate::math_functions::VEC3_ZERO, crate::math_functions::VEC3_ZERO);
        let (linear, angular) = b.state.as_ref().map_or(still, |s| (s.linear_velocity, s.angular_velocity));
        buf.append_pos(b.sim.center);
        buf.append_quat(b.sim.transform.q);
        buf.append_vec3(linear);
        buf.append_vec3(angular);
    }
    for c in contacts {
        for (body, shape) in [c.a, c.b] {
            let at = match body {
                GroupRef::Member(i) => members.binary_search(&i).expect("a member of the pile"),
                GroupRef::Static(s) => place[&s],
            };
            len(&mut buf, at);
            len(&mut buf, shape);
        }
        write_contact(&mut buf, &c.contact);
    }
    Written { members, statics, bytes: buf.data }
}

fn write_contact(buf: &mut RecBuffer, c: &Contact) {
    buf.append_u8(u8::try_from(c.color_index).unwrap_or(NO_COLOR));
    buf.append_f32(c.friction);
    buf.append_f32(c.restitution);
    buf.append_f32(c.rolling_resistance);
    buf.append_vec3(c.tangent_velocity);
    buf.append_quat(c.cached_rotation_a);
    buf.append_quat(c.cached_rotation_b);
    buf.append_transform(c.cached_relative_pose);
    // A mesh contact's list of triangles near it is found again at the next look.
    let cache = match &c.geometry {
        ContactGeometry::Convex(v) => v.cache,
        ContactGeometry::Mesh(_) => ContactCache::default(),
    };
    sc::ser_contact_cache(buf, &cache);
    buf.append_u16(u16::try_from(c.manifolds.len()).expect("a contact's manifolds"));
    for m in &c.manifolds {
        buf.append_u8(m.point_count as u8);
        buf.append_vec3(m.normal);
        buf.append_f32(m.twist_impulse);
        buf.append_vec3(m.friction_impulse);
        buf.append_vec3(m.rolling_impulse);
        // The rest of a point is worked out before a step reads it.
        for p in &m.points[..m.point_count as usize] {
            buf.append_vec3(p.anchor_a);
            buf.append_vec3(p.anchor_b);
            buf.append_f32(p.base_separation);
            buf.append_f32(p.normal_impulse);
            buf.append_u32(p.feature_id);
            buf.append_i32(p.triangle_index);
        }
    }
}

fn read_contact(r: &mut SnapReader<'_>) -> Option<(u8, Contact)> {
    let color = r.u8();
    let mut c = Contact {
        friction: r.f32(),
        restitution: r.f32(),
        rolling_resistance: r.f32(),
        tangent_velocity: r.vec3(),
        cached_rotation_a: r.quat(),
        cached_rotation_b: r.quat(),
        cached_relative_pose: r.transform(),
        ..Contact::default()
    };
    c.geometry = ContactGeometry::Convex(ConvexContact { cache: sc::des_contact_cache(r) });
    let n = i32::from(r.u16());
    // Reserves nothing: the bytes left are looked at one manifold at a time.
    for _ in 0..n {
        let mut m = Manifold { point_count: i32::from(r.u8()), ..Manifold::default() };
        if !r.ok || !(1..=MAX_MANIFOLD_POINTS as i32).contains(&m.point_count) {
            return None;
        }
        m.normal = r.vec3();
        m.twist_impulse = r.f32();
        m.friction_impulse = r.vec3();
        m.rolling_impulse = r.vec3();
        for p in &mut m.points[..m.point_count as usize] {
            p.anchor_a = r.vec3();
            p.anchor_b = r.vec3();
            p.base_separation = r.f32();
            p.separation = p.base_separation;
            p.normal_impulse = r.f32();
            p.feature_id = r.u32();
            p.triangle_index = r.i32();
            p.persisted = true;
        }
        c.manifolds.push(m);
    }
    (r.ok && !c.manifolds.is_empty()).then_some((color, c))
}

/// [`write`]'s bytes, all of them. Every place it names is one the pile has; [`check`] looks at the rest.
pub fn read(bytes: &[u8]) -> Result<Pile, Refusal> {
    let r = &mut SnapReader::new(bytes);
    let version = r.u32();
    if !r.ok {
        return Err(Refusal::Malformed);
    }
    if version != VERSION {
        return Err(Refusal::Version(version));
    }
    read_rows(r, bytes.len()).ok_or(Refusal::Malformed)
}

fn read_rows(r: &mut SnapReader<'_>, size: usize) -> Option<Pile> {
    let mut count = |least: i32| -> Option<usize> {
        let n = r.u32() as usize;
        (r.ok && n.saturating_mul(least as usize) <= size).then_some(n)
    };
    let (members, statics, contacts) = (count(MEMBER_MIN + 8)?, count(8)?, count(CONTACT_MIN)?);
    let joints = r.u32();
    let built = (0..members + statics).map(|_| r.u64()).collect();
    let islands = r.count(ISLAND_MIN);
    let islands: Vec<Island> = (0..islands).map(|_| Island { lost: r.bool(), asleep: r.bool() }).collect();
    let motions: Vec<Motion> = (0..members)
        .map(|_| Motion { island: r.u32(), sleep_time: r.f32(), center: r.pos(), rotation: r.quat(), linear: r.vec3(), angular: r.vec3() })
        .collect();
    if !r.ok || motions.iter().any(|m| m.island != NO_ISLAND && m.island as usize >= islands.len()) {
        return None;
    }
    let mut kept = Vec::with_capacity(contacts);
    for _ in 0..contacts {
        let mut side = || {
            let (body, shape) = (r.u32() as usize, r.u32() as usize);
            (body < members + statics).then_some((body, shape))
        };
        let (a, b) = (side()?, side()?);
        // One of the two is a member.
        if a.0 == b.0 || a.0.min(b.0) >= members {
            return None;
        }
        let (color, contact) = read_contact(r)?;
        kept.push(Kept { a, b, color, contact });
    }
    // Nothing may be left over: rows that lost or gained some don't fit their count.
    if !r.ok || r.cursor() != size {
        return None;
    }
    Some(Pile { built, members: motions, statics, islands, contacts: kept, joints })
}

fn within(v: f32, max: f32) -> bool {
    v.abs() <= max // Not-a-number isn't.
}

fn all_within(v: Vec3, max: f32) -> bool {
    [v.x, v.y, v.z].into_iter().all(|c| within(c, max))
}

fn from_zero(v: f32, max: f32) -> bool {
    (0.0..=max).contains(&v)
}

/// Whether a step could have left `m`.
fn check_motion(m: &Motion) -> Result<(), Refusal> {
    if !all_within(m.linear, MAX_SPEED) || !all_within(m.angular, MAX_SPEED) {
        return Err(Refusal::Value("speed"));
    }
    if !(m.sleep_time.is_finite() && m.sleep_time >= 0.0) {
        return Err(Refusal::Value("sleep timer"));
    }
    if !is_normalized_quat(m.rotation) {
        return Err(Refusal::Value("rotation"));
    }
    Ok(())
}

/// Whether a step could have left `c`'s numbers.
fn check_values(c: &Contact) -> Result<(), Refusal> {
    let rotation = |q: Quat| is_normalized_quat(q);
    let Transform { p, q } = c.cached_relative_pose;
    if !rotation(c.cached_rotation_a) || !rotation(c.cached_rotation_b) || !rotation(q) || !all_within(p, MAX_LENGTH) {
        return Err(Refusal::Value("contact's pose"));
    }
    if !from_zero(c.friction, MAX_MATERIAL)
        || !from_zero(c.restitution, MAX_MATERIAL)
        || !from_zero(c.rolling_resistance, MAX_ROLLING)
        || !all_within(c.tangent_velocity, MAX_SPEED)
    {
        return Err(Refusal::Value("contact's material"));
    }
    for m in &c.manifolds {
        if !is_normalized(m.normal) {
            return Err(Refusal::Value("contact's direction"));
        }
        if !within(m.twist_impulse, MAX_IMPULSE)
            || !all_within(m.friction_impulse, MAX_IMPULSE)
            || !all_within(m.rolling_impulse, MAX_IMPULSE)
        {
            return Err(Refusal::Value("contact's friction"));
        }
        for p in &m.points[..m.point_count as usize] {
            if !from_zero(p.normal_impulse, MAX_IMPULSE) {
                return Err(Refusal::Value("contact's force"));
            }
            if !all_within(p.anchor_a, MAX_LENGTH)
                || !all_within(p.anchor_b, MAX_LENGTH)
                || !within(p.base_separation, MAX_LENGTH)
            {
                return Err(Refusal::Value("contact's point"));
            }
        }
    }
    Ok(())
}

/// How many triangles `g` has, if it's made of them.
fn triangles(g: &ShapeGeometry) -> Option<i32> {
    match g {
        ShapeGeometry::Mesh { data, .. } => Some(data.triangle_count),
        ShapeGeometry::HeightField(h) => Some(2 * (h.row_count - 1) * (h.column_count - 1)),
        _ => None,
    }
}

/// The most speed and spin the forces kept in `c` can give `sim`, which is its second body if `second`.
fn given(sim: &BodySim, c: &Contact, second: bool) -> [f64; 2] {
    let size = |v: Vec3| [v.x, v.y, v.z].into_iter().map(|c| f64::from(c) * f64::from(c)).sum::<f64>().sqrt();
    let (mut push, mut turn) = (0.0, 0.0);
    for m in &c.manifolds {
        let friction = size(m.friction_impulse);
        push += friction;
        turn += f64::from(m.twist_impulse).abs() + size(m.rolling_impulse);
        for p in &m.points[..m.point_count as usize] {
            let force = f64::from(p.normal_impulse);
            push += force;
            turn += size(if second { p.anchor_b } else { p.anchor_a }) * (force + friction);
        }
    }
    let i = &sim.inv_inertia_local;
    let inertia = [i.cx, i.cy, i.cz].map(size).into_iter().map(|c| c * c).sum::<f64>().sqrt();
    [push * f64::from(sim.inv_mass), turn * inertia]
}

/// Whether the search between `a` and `b` can start from `cache`: it goes straight to the faces, edges and corners it names.
fn cache_fits(a: &ShapeGeometry, b: &ShapeGeometry, cache: &ContactCache) -> bool {
    let faces = |h: &HullData, i: u8| i32::from(i) < h.face_count;
    let edge = |h: &HullData, i: u8| {
        let i = usize::from(i);
        h.edges.get(i).is_some_and(|e| usize::from(e.twin) == i + 1)
            && h.edges.get(i + 1).is_some_and(|e| usize::from(e.twin) == i)
    };
    let simplex = |s: &SimplexCache, h: &HullData, points: u8| {
        let n = usize::from(s.count);
        n <= 4
            && s.metric.is_finite()
            && s.index_a[..n].iter().all(|&i| i32::from(i) < h.vertex_count)
            && s.index_b[..n].iter().all(|&i| i < points)
    };
    match (a, b, cache) {
        (ShapeGeometry::Hull(a), ShapeGeometry::Hull(b), ContactCache::Sat(SatCache { separation, type_, index_a, index_b, .. })) => {
            separation.is_finite()
                && match *type_ {
                    t if t == SeparatingFeature::InvalidAxis as u8 => true,
                    t if t == SeparatingFeature::FaceAxisA as u8 => faces(a, *index_a),
                    t if t == SeparatingFeature::FaceAxisB as u8 => faces(b, *index_b),
                    t if t == SeparatingFeature::EdgePairAxis as u8 => edge(a, *index_a) && edge(b, *index_b),
                    _ => false,
                }
        }
        (ShapeGeometry::Hull(a), ShapeGeometry::Sphere(_), ContactCache::Simplex(s)) => simplex(s, a, 1),
        (ShapeGeometry::Hull(a), ShapeGeometry::Capsule(_), ContactCache::Simplex(s)) => simplex(s, a, 2),
        // The others start from none, as a new contact does.
        _ => *cache == ContactCache::default(),
    }
}

/// The shape at `place` on `body`'s list.
fn shape_at(world: &World, body: i32, place: usize) -> Option<i32> {
    let mut shape = world.bodies[body as usize].head_shape_id;
    for _ in 0..place {
        if shape == NULL_INDEX {
            return None;
        }
        shape = world.shapes[shape as usize].next_shape_id;
    }
    (shape != NULL_INDEX).then_some(shape)
}

/// Whether `pile` can be put into `world`, whose `bodies` are its members and its static bodies by their places, each named
/// once, all newly built and never stepped. It changes nothing.
pub fn check(world: &World, pile: &Pile, bodies: &[i32]) -> Result<(), Refusal> {
    let (members, statics) = pile.bodies();
    if bodies.len() != members + statics {
        return Err(Refusal::Malformed);
    }
    if pile.joints != 0 {
        return Err(Refusal::Joints);
    }
    for (at, &b) in bodies.iter().enumerate() {
        let b = &world.bodies[b as usize];
        let new = if at < members {
            b.set_index == AWAKE_SET && b.type_ != BodyType::Static && b.contact_count == 0 && b.joint_count == 0
        } else {
            b.set_index == STATIC_SET
        };
        if !new {
            return Err(Refusal::NotNew(at));
        }
    }
    let dynamic = |at: usize| world.bodies[bodies[at] as usize].type_ == BodyType::Dynamic;
    for (at, m) in pile.members.iter().enumerate() {
        check_motion(m)?;
        let sim = &world.solver_sets[AWAKE_SET as usize].body_sims[world.bodies[bodies[at] as usize].local_index as usize];
        let q = sim.transform.q;
        let turned = [(m.rotation.v.x, q.v.x), (m.rotation.v.y, q.v.y), (m.rotation.v.z, q.v.z), (m.rotation.s, q.s)];
        if !within(length(sub_pos(place_of(m.center, m.rotation, sim.local_center), sim.transform.p)), MAX_OFF)
            || !turned.into_iter().all(|(then, now)| within(then - now, MAX_TURNED))
        {
            return Err(Refusal::Moved(at));
        }
        // What has an island in the world has one in the pile.
        if (world.bodies[bodies[at] as usize].island_id == NULL_INDEX) != (m.island == NO_ISLAND) {
            return Err(Refusal::Malformed);
        }
    }
    let mut held = vec![0; pile.islands.len()];
    pile.members.iter().filter(|m| m.island != NO_ISLAND).for_each(|m| held[m.island as usize] += 1);
    for (i, held) in pile.islands.iter().zip(held) {
        // An island with something taken out of it is split before it may sleep, unless it's one body alone.
        if i.asleep && i.lost && held > 1 {
            return Err(Refusal::Value("island"));
        }
    }
    let (mut pairs, mut colored) = (BTreeSet::new(), BTreeSet::new());
    let mut bare = vec![None; pile.islands.len()];
    let mut all_given = vec![[0.0; 2]; members];
    for k in &pile.contacts {
        let shape = |(body, place): (usize, usize)| shape_at(world, bodies[body], place).ok_or(Refusal::Contact);
        let (a, b) = (shape(k.a)?, shape(k.b)?);
        if !crate::contact::makes_contact(world, a, b)
            || !crate::broad_phase::passes_pair_gauntlet(world, a, b)
            || !pairs.insert((a, b))
        {
            return Err(Refusal::Contact);
        }
        // One of the two can be moved, and touching things are in one island.
        let ends: Vec<usize> = [k.a.0, k.b.0].into_iter().filter(|&at| at < members && dynamic(at)).collect();
        if ends.is_empty() {
            return Err(Refusal::Contact);
        }
        let island = pile.island_of(k).ok_or(Refusal::Malformed)?;
        check_values(&k.contact)?;
        let ContactGeometry::Convex(ConvexContact { cache }) = &k.contact.geometry else {
            return Err(Refusal::Malformed);
        };
        let (ga, gb) = (&world.shapes[a as usize].geometry, &world.shapes[b as usize].geometry);
        let triangles = triangles(ga);
        if !cache_fits(ga, gb, cache) || (triangles.is_none() && k.contact.manifolds.len() != 1) {
            return Err(Refusal::Contact);
        }
        // A hit looks the triangle's material up.
        let points = k.contact.manifolds.iter().flat_map(|m| &m.points[..m.point_count as usize]);
        if !points.map(|p| p.triangle_index).all(|t| triangles.map_or(t == NULL_INDEX, |n| (0..n).contains(&t))) {
            return Err(Refusal::Value("contact's triangle"));
        }
        for &at in &ends {
            let sim = &world.solver_sets[AWAKE_SET as usize].body_sims[world.bodies[bodies[at] as usize].local_index as usize];
            for (all, more) in all_given[at].iter_mut().zip(given(sim, &k.contact, at == k.b.0)) {
                *all += more;
                if !(0.0..=MAX_GIVEN).contains(&*all) {
                    return Err(Refusal::Value("contact's force on so light a thing"));
                }
            }
        }
        if pile.islands[island].asleep {
            continue;
        }
        // An island that is awake only because something just left it has no colours yet: `put` gives them, to all of it.
        let none = k.color == NO_COLOR;
        if *bare[island].get_or_insert(none) != none {
            return Err(Refusal::Value("colour"));
        }
        if none {
            continue;
        }
        // Awake, each colour holds a body once, or two threads would move it at once.
        let color = i32::from(k.color);
        let most = if ends.len() == 2 { DYNAMIC_COLOR_COUNT } else { OVERFLOW_INDEX };
        let least = if ends.len() == 2 { 0 } else { 1 };
        if color != OVERFLOW_INDEX
            && (!(least..most).contains(&color) || ends.iter().any(|&at| !colored.insert((color, at))))
        {
            return Err(Refusal::Value("colour"));
        }
    }
    Ok(())
}

/// Puts `pile` into `world`, as [`check`] has allowed for the same `bodies`: speeds, touching contacts with their points and
/// forces, islands and sleep. It makes no step, no event and no hit.
pub fn put(world: &mut World, pile: &Pile, bodies: &[i32]) {
    use crate::constraint_graph::{add_contact_to_graph, place_contact_in_color};
    for (m, &b) in pile.members.iter().zip(bodies) {
        let local = world.bodies[b as usize].local_index as usize;
        world.bodies[b as usize].sleep_time = m.sleep_time;
        let awake = &mut world.solver_sets[AWAKE_SET as usize];
        let sim = &mut awake.body_sims[local];
        (sim.center, sim.center0) = (m.center, m.center);
        (sim.transform.q, sim.rotation0) = (m.rotation, m.rotation);
        sim.transform.p = place_of(m.center, m.rotation, sim.local_center);
        let turned = make_matrix_from_quat(m.rotation);
        sim.inv_inertia_world = mul_mm(mul_mm(turned, sim.inv_inertia_local), transpose(turned));
        let state = &mut awake.body_states[local];
        (state.linear_velocity, state.angular_velocity) = (m.linear, m.angular);
    }
    for k in &pile.contacts {
        let shape = |(body, place): (usize, usize)| shape_at(world, bodies[body], place).expect("checked");
        let (a, b) = (shape(k.a), shape(k.b));
        crate::contact::create_contact(world, a, b, 0);
        // The newest contact is at the head of both bodies' lists.
        let id = world.bodies[bodies[k.b.0] as usize].head_contact_key >> 1;
        let c = &mut world.contacts[id as usize];
        debug_assert!((c.shape_id_a, c.shape_id_b) == (a, b));
        c.flags |=
            contact_flags::TOUCHING | contact_flags::SIM_TOUCHING | contact_flags::RELATIVE_TRANSFORM_VALID;
        c.manifolds.clone_from(&k.contact.manifolds);
        (c.cached_rotation_a, c.cached_rotation_b) = (k.contact.cached_rotation_a, k.contact.cached_rotation_b);
        c.cached_relative_pose = k.contact.cached_relative_pose;
        (c.friction, c.restitution) = (k.contact.friction, k.contact.restitution);
        (c.rolling_resistance, c.tangent_velocity) = (k.contact.rolling_resistance, k.contact.tangent_velocity);
        if c.flags & contact_flags::SIM_MESH_CONTACT == 0 {
            c.geometry = k.contact.geometry.clone();
        }
        let local = c.local_index;
        let hits = [a, b].into_iter().any(|s| world.shapes[s as usize].flags & shape_flags::ENABLE_HIT_EVENTS != 0);
        if hits {
            world.contacts[id as usize].flags |= contact_flags::SIM_ENABLE_HIT_EVENT;
        }
        crate::island::link_contact(world, id);
        if k.color == NO_COLOR || pile.islands[pile.island_of(k).expect("checked")].asleep {
            // As on waking. One asleep leaves the graph again below.
            add_contact_to_graph(world, id);
        } else {
            crate::group::set_contact_bits(world, id, i32::from(k.color));
            place_contact_in_color(world, id, i32::from(k.color));
        }
        crate::contact::remove_non_touching_contact(world, AWAKE_SET, local);
    }
    // Islands as they were: what the contacts left apart (a pending split), then what is pending.
    let mut islands: Vec<Vec<i32>> = vec![Vec::new(); pile.islands.len()];
    for (m, &b) in pile.members.iter().zip(bodies).filter(|(m, _)| m.island != NO_ISLAND) {
        islands[m.island as usize].push(b);
    }
    for (i, bodies) in pile.islands.iter().zip(&islands) {
        let Some((&first, others)) = bodies.split_first() else { continue };
        let mut island = world.bodies[first as usize].island_id;
        for &b in others {
            island = crate::island::merge_islands(world, island, world.bodies[b as usize].island_id);
        }
        world.islands[island as usize].constraint_remove_count = i32::from(i.lost);
        if i.asleep {
            crate::solver_set::try_sleep_island(world, island);
        }
    }
    world.validate_solver_sets();
}
