//! The built-in [`Transform`] component and world-transform propagation (design 16.2, 25.2).
//!
//! * Position is `f64`, rotation and scale `f32` (25.2: the same split as box3d's double-precision mode).
//! * An object's *frame* is its nearest ancestor that has a `Transform`. An object with no frame is placed
//!   as a root: its `chunk` (level-0 chunk, `i64`) plus `pos` from that chunk's corner. An object with a
//!   frame is placed relative to it, and its `chunk` must be zero.
//! * **Precision.** A root has the chunk system's precision everywhere. A child's position is an `f64`
//!   offset from its frame, so its precision is that offset's ulp: about 1e-13 m at 1 km, 1e-10 m at
//!   1,000 km, 1 um out to about 4e9 m. Keep children within about 10^6 km of their frame; far content
//!   belongs in its own root.
//! * **Plain edits are data edits** (review P21R-3), each costing O(depth) for its frame lookups (review
//!   P21S-4): `insert`/`insert_raw` and `remove` of a `Transform`,
//!   and [`SimStore::set_parent`], store exactly what they are given and never rewrite other objects. So a
//!   state rebuilt by a loader is the same whatever order it inserts in. An edit that would leave an object
//!   with a frame and a non-zero `chunk` is refused.
//! * **Keep-world edits are explicit** (review P21-6): [`SimStore::set_parent_keep_world`],
//!   [`SimStore::insert_transform_keep_world`] and [`SimStore::remove_transform_keep_world`] rewrite the
//!   affected local transforms so their world transforms stay where they were (up to rounding), with the
//!   root chunk recomputed exactly. Each computes the old and new frame once, so its cost is linear in the
//!   objects it moves (review P21R-2). An edit whose rewritten transforms would break the limits is refused,
//!   and nothing changes.
//! * **Limits** (review P21-2), checked on insert, in `check_values` and on loading bytes, on the stored form:
//!   `|pos| <= 2^50` m; a root's `|chunk| <= 2^61`, so a root's position never saturates; scale components
//!   non-zero with magnitude in [2^-40, 2^40]; the rotation's squared norm within 2% of 1; `_pad` zero.
//!   Deep chains of maximal scales and offsets can still saturate a *world* position at the chunk limit;
//!   that is deterministic.
//! * **Maintenance** (reviews P21-7, P21R-5): [`SimStore::maintain_transforms`] (also the system
//!   [`maintain_transforms`]) rebases root positions into their chunk when the rebased form is within the
//!   limits, and repairs out-of-limit values written through `get_mut` (clamped, renormalized, zeroed), so
//!   the state stays loadable by joiners.
//! * Composition: `world.pos = frame.pos + rotate(frame.rot, frame.scale * local.pos)` in `f64`, then
//!   renormalized into its chunk; `world.rot = normalize(frame.rot * local.rot)` and `world.scale =
//!   frame.scale * local.scale` (clamped to [2^-100, 2^100] in magnitude) in `f32`. `rotate` normalizes the
//!   quaternion in `f64` (review P21R-4). Non-uniform scale under rotation does not shear children; it
//!   multiplies per axis, as in most engines. Every step is plain IEEE arithmetic in a fixed order and never
//!   panics, so [`SimStore::world_transform`] and [`SimStore::world_transforms`] give the same bits
//!   everywhere.

use bytemuck::{Pod, Zeroable};
use core::mem::offset_of;

use pe_core::coords::{Offset, Pos};
use pe_core::idmap::IdTree;
use pe_core::{Error, ObjectId};

use crate::column::Block;
use crate::hierarchy::Node;
use crate::registry::{Component, ComponentId, FieldDesc, FieldKind};
use crate::schedule::TickCtx;
use crate::store::SimStore;

/// The largest local position component, in metres: 2^50.
pub const POS_LIMIT: f64 = 1_125_899_906_842_624.0;
/// The largest root chunk index: 2^61, so a root plus its offset stays far from the chunk limit (2^62).
pub const ROOT_CHUNK_LIMIT: i64 = 1 << 61;
/// Scale component magnitudes: [2^-40, 2^40].
pub const SCALE_MIN: f32 = f32::from_bits((127 - 40) << 23);
pub const SCALE_MAX: f32 = f32::from_bits((127 + 40) << 23);
const WORLD_SCALE_MIN: f32 = f32::from_bits((127 - 100) << 23);
const WORLD_SCALE_MAX: f32 = f32::from_bits((127 + 100) << 23);

/// A local transform. 80 bytes, no implicit padding.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Transform {
    /// Objects without a frame only: the level-0 chunk the position is measured from.
    pub chunk: [i64; 3],
    pub pos: [f64; 3],
    /// Unit quaternion `[x, y, z, w]`.
    pub rot: [f32; 4],
    pub scale: [f32; 3],
    /// Always zero.
    pub _pad: u32,
}

impl Default for Transform {
    fn default() -> Self {
        Transform::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Transform =
        Transform { chunk: [0; 3], pos: [0.0; 3], rot: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3], _pad: 0 };

    /// A transform at `pos` relative to the object's frame.
    pub fn local(pos: [f64; 3]) -> Transform {
        Transform { pos, ..Transform::IDENTITY }
    }

    /// A root transform at a canonical world position.
    /// A root placement at `p`: its chunk index, and the offset from that chunk's corner (`p - corner`, exact).
    pub fn at(p: Pos) -> Transform {
        let (chunk, local) = split(p);
        Transform { chunk, pos: local, ..Transform::IDENTITY }
    }

    pub fn with_rot(mut self, rot: [f32; 4]) -> Transform {
        self.rot = rot;
        self
    }

    pub fn with_scale(mut self, scale: [f32; 3]) -> Transform {
        self.scale = scale;
        self
    }

    /// Checks the limits in the module docs. `has_frame` says whether the object has a transformed
    /// ancestor. Returns the offending field's name.
    pub fn validate(&self, has_frame: bool) -> Result<(), &'static str> {
        if has_frame {
            if self.chunk != [0; 3] {
                return Err("chunk");
            }
        } else if self.chunk.iter().any(|c| c.unsigned_abs() > ROOT_CHUNK_LIMIT as u64) {
            return Err("chunk");
        }
        if !self.pos.iter().all(|p| p.is_finite() && p.abs() <= POS_LIMIT) {
            return Err("pos");
        }
        let n2: f32 = self.rot.iter().map(|q| q * q).sum();
        if !(self.rot.iter().all(|q| q.is_finite()) && (0.98..=1.02).contains(&n2)) {
            return Err("rot");
        }
        if !self.scale.iter().all(|s| s.is_finite() && (SCALE_MIN..=SCALE_MAX).contains(&s.abs())) {
            return Err("scale");
        }
        if self._pad != 0 {
            return Err("_pad");
        }
        Ok(())
    }

    /// The position a root placement denotes: `chunk`'s corner moved by `pos`. `None` if out of range.
    pub fn root_pos(&self) -> Option<Pos> {
        Pos::at_chunk(self.chunk).ok()?.checked_add(Offset(self.pos)).ok()
    }

    /// The same root placement with `pos` moved inside its chunk (exact). Unchanged if out of range.
    pub fn rebased(&self) -> Transform {
        match self.root_pos() {
            Some(p) => {
                let (chunk, local) = split(p);
                Transform { chunk, pos: local, ..*self }
            }
            None => *self,
        }
    }
}

impl Component for Transform {
    const ID: ComponentId = ComponentId::TRANSFORM;
    const NAME: &'static str = "Transform";
    fn fields() -> Vec<FieldDesc> {
        vec![
            FieldDesc::new("chunk", FieldKind::I64, offset_of!(Transform, chunk), 3),
            FieldDesc::new("pos", FieldKind::F64, offset_of!(Transform, pos), 3).with_unit("m"),
            FieldDesc::new("rot", FieldKind::F32, offset_of!(Transform, rot), 4),
            FieldDesc::new("scale", FieldKind::F32, offset_of!(Transform, scale), 3),
            FieldDesc::new("_pad", FieldKind::U32, offset_of!(Transform, _pad), 1),
        ]
    }
}

/// A `Pos` as a chunk index and the offset from that chunk's corner. Only the wall's own operations are used:
/// the integer cell at level 0, and `p - corner` (world-model.md 4.2).
fn split(p: Pos) -> ([i64; 3], [f64; 3]) {
    let chunk = p.chunk_index();
    let corner = Pos::at_chunk(chunk).expect("a valid Pos's chunk is valid");
    (chunk, (p - corner).0)
}

/// A world transform: derived from the hierarchy and the local transforms, never stored or hashed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldTransform {
    pub pos: Pos,
    pub rot: [f32; 4],
    pub scale: [f32; 3],
}

/// Hamilton product `a * b` (apply `b`, then `a`).
pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

/// `q / |q|`; the identity if `q` is zero or not finite, so propagation never produces NaN.
pub fn quat_normalize(q: [f32; 4]) -> [f32; 4] {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if !(n.is_finite() && n > 0.0) {
        return [0.0, 0.0, 0.0, 1.0];
    }
    [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
}

fn quat_conj(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

/// Rotates `v` by the quaternion `q`, normalized in `f64` first (review P21R-4: an `f32` quaternion is
/// unit only to about 1e-7): `v + 2w (u x v) + 2 u x (u x v)`.
pub fn rotate(q: [f32; 4], v: [f64; 3]) -> [f64; 3] {
    let (x, y, z, w) = (q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64);
    let n = (x * x + y * y + z * z + w * w).sqrt();
    if !(n.is_finite() && n > 0.0) {
        return v;
    }
    let (ux, uy, uz, w) = (x / n, y / n, z / n, w / n);
    let cross =
        |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let u = [ux, uy, uz];
    let t = cross(u, v);
    let t2 = cross(u, t);
    [v[0] + 2.0 * (w * t[0] + t2[0]), v[1] + 2.0 * (w * t[1] + t2[1]), v[2] + 2.0 * (w * t[2] + t2[2])]
}

/// Clamps a world scale component's magnitude to [2^-100, 2^100], keeping its sign; NaN becomes 1.
fn clamp_scale(s: f32) -> f32 {
    if s.is_nan() {
        return 1.0;
    }
    let m = s.abs().clamp(WORLD_SCALE_MIN, WORLD_SCALE_MAX);
    if s < 0.0 { -m } else { m }
}

impl WorldTransform {
    /// The world transform of an object without a frame. `None` if its position is out of range (a stored root
    /// within the limits never is).
    pub fn root(t: &Transform) -> Option<WorldTransform> {
        Some(WorldTransform { pos: t.root_pos()?, rot: quat_normalize(t.rot), scale: t.scale.map(clamp_scale) })
    }

    /// The world transform of an object with local transform `t` in this frame. `None` if the composed position
    /// leaves the range: refused, never clamped (world-model.md 4.3).
    pub fn compose(&self, t: &Transform) -> Option<WorldTransform> {
        let scaled =
            [self.scale[0] as f64 * t.pos[0], self.scale[1] as f64 * t.pos[1], self.scale[2] as f64 * t.pos[2]];
        Some(WorldTransform {
            pos: self.pos.checked_add(Offset(rotate(self.rot, scaled))).ok()?,
            rot: quat_normalize(quat_mul(self.rot, t.rot)),
            scale: [
                clamp_scale(self.scale[0] * t.scale[0]),
                clamp_scale(self.scale[1] * t.scale[1]),
                clamp_scale(self.scale[2] * t.scale[2]),
            ],
        })
    }

    /// The local transform that places an object at `self` in the frame `frame` (the inverse of
    /// [`WorldTransform::compose`], up to rounding), or as a root if `frame` is `None`.
    pub fn local_in(&self, frame: Option<&WorldTransform>) -> Transform {
        let Some(f) = frame else {
            let (chunk, local) = split(self.pos);
            return Transform { chunk, pos: local, rot: self.rot, scale: self.scale, _pad: 0 };
        };
        let inv = quat_conj(f.rot);
        let d = rotate(inv, (self.pos - f.pos).0);
        Transform {
            chunk: [0; 3],
            pos: [d[0] / f.scale[0] as f64, d[1] / f.scale[1] as f64, d[2] / f.scale[2] as f64],
            rot: quat_normalize(quat_mul(inv, self.rot)),
            scale: [self.scale[0] / f.scale[0], self.scale[1] / f.scale[1], self.scale[2] / f.scale[2]],
            _pad: 0,
        }
    }
}

fn invalid(object: ObjectId, field: &str) -> Error {
    Error::InvalidValue { component: ComponentId::TRANSFORM.0, object, field: field.to_string() }
}

/// `q` normalized in `f64` (review P21S-1: in `f32`, a tiny `q` has a subnormal `q.q` and normalizes to a
/// norm far from 1), or the identity if the result still fails the norm limit.
fn repaired_rot(q: [f32; 4]) -> [f32; 4] {
    let d = q.map(|x| x as f64);
    let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2] + d[3] * d[3]).sqrt();
    if n.is_finite() && n > 0.0 {
        let r = d.map(|x| (x / n) as f32);
        let n2: f32 = r.iter().map(|x| x * x).sum();
        if (0.98..=1.02).contains(&n2) {
            return r;
        }
    }
    [0.0, 0.0, 0.0, 1.0]
}

/// The nearest value to `t` that passes [`Transform::validate`] (`maintain_transforms`' repair).
fn repaired(t: &Transform, has_frame: bool) -> Transform {
    let mut r = *t;
    if has_frame {
        r.chunk = [0; 3];
    } else {
        r.chunk = r.chunk.map(|c| c.clamp(-ROOT_CHUNK_LIMIT, ROOT_CHUNK_LIMIT));
    }
    r.pos = r.pos.map(|p| if p.is_finite() { p.clamp(-POS_LIMIT, POS_LIMIT) } else { 0.0 });
    r.rot = repaired_rot(r.rot);
    r.scale = r.scale.map(|v| {
        if !v.is_finite() || v == 0.0 {
            1.0
        } else {
            let m = v.abs().clamp(SCALE_MIN, SCALE_MAX);
            if v < 0.0 { -m } else { m }
        }
    });
    r._pad = 0;
    r
}

impl SimStore {
    /// The nearest ancestor of `id` that has a `Transform` (its frame).
    pub fn frame_of(&self, id: ObjectId) -> Option<ObjectId> {
        let mut at = self.parent(id);
        while let Some(a) = at {
            if self.has::<Transform>(a) {
                return Some(a);
            }
            at = self.parent(a);
        }
        None
    }

    /// `id` itself if it has a `Transform`, else its frame.
    pub(crate) fn frame_or_self(&self, id: ObjectId) -> Option<ObjectId> {
        if self.has::<Transform>(id) { Some(id) } else { self.frame_of(id) }
    }

    /// The transformed objects whose frame is `id` or would be `id` if it had a `Transform`: descendants
    /// reached without passing another transformed object. In depth-first order; linear in what it visits.
    pub(crate) fn frame_children(&self, id: ObjectId) -> Vec<ObjectId> {
        let mut out = Vec::new();
        let mut stack: Vec<ObjectId> = self.children(id).collect::<Vec<_>>().into_iter().rev().collect();
        while let Some(x) = stack.pop() {
            if self.has::<Transform>(x) {
                out.push(x);
            } else {
                stack.extend(self.children(x).collect::<Vec<_>>().into_iter().rev());
            }
        }
        out
    }

    /// The objects with a `Transform` that have a frame, in id order. One depth-first pass from the roots (review P21R-2).
    pub(crate) fn framed(&self) -> Vec<ObjectId> {
        let mut out = Vec::new();
        let mut stack: Vec<(ObjectId, bool)> = self.roots().map(|r| (r, false)).collect();
        while let Some((id, above)) = stack.pop() {
            let here = self.has::<Transform>(id);
            if here && above {
                out.push(id);
            }
            stack.extend(self.children(id).map(|k| (k, above || here)));
        }
        out.sort_unstable();
        out
    }

    /// The world transform of one object, composed from the top down. `None` if it has no `Transform`, or if its
    /// world position is out of range (an edit can never produce one: pe-world refuses it).
    pub fn world_transform(&self, id: ObjectId) -> Option<WorldTransform> {
        let t = self.get::<Transform>(id)?;
        // The transformed ancestors, nearest first; then compose from the top down (no recursion, so any
        // depth works).
        let mut chain = vec![t];
        let mut at = self.parent(id);
        while let Some(a) = at {
            if let Some(ta) = self.get::<Transform>(a) {
                chain.push(ta);
            }
            at = self.parent(a);
        }
        let mut w = WorldTransform::root(chain.pop().unwrap())?;
        while let Some(t) = chain.pop() {
            w = w.compose(t)?;
        }
        Some(w)
    }

    /// Every object's world transform, in depth-first order (objects without a `Transform` are skipped).
    /// One pass: each frame is computed once. An object whose world position is out of range is skipped with
    /// its whole subtree (deterministic; an edit can never produce one).
    pub fn world_transforms(&self) -> Vec<(ObjectId, WorldTransform)> {
        let mut out = Vec::with_capacity(self.count(ComponentId::TRANSFORM));
        let roots: Vec<ObjectId> = self.roots().collect();
        let mut stack: Vec<(ObjectId, Option<WorldTransform>)> = roots.into_iter().rev().map(|r| (r, None)).collect();
        while let Some((id, frame)) = stack.pop() {
            let frame = match self.get::<Transform>(id) {
                Some(t) => {
                    let w = match &frame {
                        Some(p) => p.compose(t),
                        None => WorldTransform::root(t),
                    };
                    let Some(w) = w else { continue };
                    out.push((id, w));
                    Some(w)
                }
                None => frame,
            };
            let kids: Vec<ObjectId> = self.children(id).collect();
            stack.extend(kids.into_iter().rev().map(|k| (k, frame)));
        }
        out
    }

    /// New local transforms that keep `objects`, which all have the frame `old_frame` now, at their world
    /// transforms in the frame `new_frame` (`None`: placed as roots). Each frame's world transform is
    /// computed once. Validated; nothing is written.
    pub(crate) fn relocalize(
        &self,
        objects: &[ObjectId],
        old_frame: Option<ObjectId>,
        new_frame: Option<ObjectId>,
    ) -> Result<Vec<(ObjectId, Transform)>, Error> {
        let wt = |f: ObjectId| self.world_transform(f).ok_or(Error::OutOfRange { object: f });
        let old = old_frame.map(wt).transpose()?;
        let new = new_frame.map(wt).transpose()?;
        self.relocalize_in(objects, old.as_ref(), new.as_ref())
    }

    fn relocalize_in(
        &self,
        objects: &[ObjectId],
        old: Option<&WorldTransform>,
        new: Option<&WorldTransform>,
    ) -> Result<Vec<(ObjectId, Transform)>, Error> {
        objects
            .iter()
            .map(|&o| {
                let t = self.get::<Transform>(o).expect("relocalized objects have a Transform");
                let w = match old {
                    Some(f) => f.compose(t),
                    None => WorldTransform::root(t),
                }
                .ok_or(Error::OutOfRange { object: o })?;
                let lt = w.local_in(new);
                lt.validate(new.is_some()).map_err(|field| invalid(o, field))?;
                Ok((o, lt))
            })
            .collect()
    }

    /// Validates and writes a `Transform` as given (the path behind `insert::<Transform>` and `insert_raw`).
    /// A data edit: nothing else is rewritten, so objects below that take this object as their new frame
    /// keep their local values. Refused if one of them would then have a frame and a non-zero `chunk`.
    pub(crate) fn insert_transform(&mut self, id: ObjectId, t: Transform) -> Result<(), Error> {
        t.validate(self.frame_of(id).is_some()).map_err(|field| invalid(id, field))?;
        if !self.has::<Transform>(id) && self.frame_of(id).is_none() {
            // Objects below that had no frame gain one.
            for k in self.frame_children(id) {
                if self.get::<Transform>(k).unwrap().chunk != [0; 3] {
                    return Err(Error::ChunkUnderFrame { object: k });
                }
            }
        }
        self.put_row(ComponentId::TRANSFORM, id, bytemuck::bytes_of(&t));
        Ok(())
    }

    /// [`SimStore::place_many`] for those of `ids` (rising, none twice) that are roots. Returns, as places in `ids`, those that
    /// aren't roots or don't exist, with nothing done for them, and those not written.
    pub fn place_roots(
        &mut self,
        ids: &[ObjectId],
        mut place: impl FnMut(usize, &Transform) -> Option<Transform>,
    ) -> (Vec<usize>, Vec<usize>) {
        let mut roots = self.roots.iter();
        let (here, others): (Vec<usize>, Vec<usize>) = (0..ids.len()).partition(|&k| roots.seek(ids[k]).is_some());
        let at: Vec<ObjectId> = here.iter().map(|&k| ids[k]).collect();
        let not = self.place_many(&at, |_| false, |n, row| place(here[n], row));
        (others, not.into_iter().map(|n| here[n]).collect())
    }

    /// Writes many `Transform`s in one pass: for each of `ids` (rising, none twice) that has one, `place` gets its place in
    /// `ids` and its row, and gives the new one, or `None` to leave it. `has_frame` says of each whether it has a frame, by
    /// its place. As [`SimStore::insert`] for each, but nothing is noted as read: for trusted code that writes many (the
    /// physics write-back). Returns, as places in `ids`, those not written: no such object or `Transform`, `None` given, or a
    /// value outside the limits.
    ///
    /// A row written here needs no maintenance pass, so [`SimStore::maintain_transforms`] doesn't look at it again.
    pub fn place_many(
        &mut self,
        ids: &[ObjectId],
        has_frame: impl Fn(usize) -> bool,
        mut place: impl FnMut(usize, &Transform) -> Option<Transform>,
    ) -> Vec<usize> {
        debug_assert!(ids.windows(2).all(|w| w[0] < w[1]), "rising, none twice");
        debug_assert!(self.unrecorded(|| (0..ids.len()).all(|k| self.frame_of(ids[k]).is_some() == has_frame(k))));
        // What a pass would look at so far. Then it holds no copy of the rows, which a write would have to spare.
        self.owe_maintenance();
        let seen = self.maintenance.seen.take();
        let (mut written, mut again) = (vec![false; ids.len()], Vec::new());
        if let Some(col) = self.columns.get_mut(&ComponentId::TRANSFORM).filter(|_| !ids.is_empty()) {
            let nodes = seen.map(|(nodes, places)| {
                drop(places);
                nodes
            });
            col.rows_mut(ids, |k, row| {
                let row = bytemuck::from_bytes_mut::<Transform>(row);
                let framed = has_frame(k);
                let Some(t) = place(k, row).filter(|t| t.validate(framed).is_ok()) else { return };
                if maintained(&t, framed) != t {
                    again.push(ids[k]);
                }
                (*row, written[k]) = (t, true);
            });
            self.maintenance.seen = nodes.map(|nodes| (nodes, col.rows.clone()));
        } else {
            self.maintenance.seen = seen;
        }
        self.maintenance.owed.extend(again);
        let done: Vec<ObjectId> = ids.iter().zip(&written).filter(|(_, w)| **w).map(|(id, _)| *id).collect();
        self.touch_rising(&done);
        (0..ids.len()).filter(|&k| !written[k]).collect()
    }

    /// Removes a `Transform` (a data edit: objects below keep their local values in the frame above).
    pub(crate) fn remove_transform(&mut self, id: ObjectId) -> Result<bool, Error> {
        Ok(self.drop_row(ComponentId::TRANSFORM, id))
    }

    /// Inserts or overwrites a `Transform`; if the object had none, the transformed objects below it keep
    /// their world transforms in the new frame.
    pub fn insert_transform_keep_world(&mut self, id: ObjectId, t: Transform) -> Result<(), Error> {
        if !self.exists(id) {
            return Err(Error::UnknownObject(id));
        }
        let frame = self.frame_of(id);
        t.validate(frame.is_some()).map_err(|field| invalid(id, field))?;
        if self.has::<Transform>(id) {
            self.put_row(ComponentId::TRANSFORM, id, bytemuck::bytes_of(&t));
            return Ok(());
        }
        let old = frame.map(|f| self.world_transform(f).ok_or(Error::OutOfRange { object: f })).transpose()?;
        let new = match &old {
            Some(f) => f.compose(&t),
            None => WorldTransform::root(&t),
        }
        .ok_or(Error::OutOfRange { object: id })?;
        let kids = self.frame_children(id);
        let rewritten = self.relocalize_in(&kids, old.as_ref(), Some(&new))?;
        self.put_row(ComponentId::TRANSFORM, id, bytemuck::bytes_of(&t));
        for (k, lt) in rewritten {
            self.put_row(ComponentId::TRANSFORM, k, bytemuck::bytes_of(&lt));
        }
        Ok(())
    }

    /// Removes a `Transform`; the transformed objects below keep their world transforms in the frame above.
    pub fn remove_transform_keep_world(&mut self, id: ObjectId) -> Result<bool, Error> {
        if !self.has::<Transform>(id) {
            return Ok(false);
        }
        let kids = self.frame_children(id);
        let rewritten = self.relocalize(&kids, Some(id), self.frame_of(id))?;
        self.drop_row(ComponentId::TRANSFORM, id);
        for (k, lt) in rewritten {
            self.put_row(ComponentId::TRANSFORM, k, bytemuck::bytes_of(&lt));
        }
        Ok(true)
    }

    /// Rebases root positions into their chunk (exact; review P21-7) where the rebased form is within the
    /// limits, and repairs any `Transform` outside them (written through `get_mut`; review P21R-5). Returns
    /// how many rows it changed.
    ///
    /// It looks at the transforms written since the last pass, and at those that an edit of the hierarchy since then can
    /// have given a frame or taken it from ([`Maintenance`]), so it costs what changed. The first pass goes over all. The
    /// result is always that of a pass over all; debug builds check it.
    ///
    /// As a system it must run **after** every system that writes transforms through `get_mut`: schedule it last (review
    /// P21S-3), so every state that is snapshotted or sent to a joiner has been repaired.
    pub fn maintain_transforms(&mut self) -> usize {
        #[cfg(debug_assertions)]
        let full = {
            let mut s = self.clone();
            s.maintenance = Maintenance::default();
            (s.maintain_transforms_kept(), s)
        };
        let changed = self.maintain_transforms_kept();
        #[cfg(debug_assertions)]
        {
            assert_eq!(changed, full.0, "the maintenance pass changed as many rows as one over all");
            // As bytes: a NaN is not equal to itself.
            assert!(self.same_rows(&full.1, ComponentId::TRANSFORM), "and left the same rows");
        }
        changed
    }

    /// [`SimStore::maintain_transforms`], with what [`Maintenance`] keeps.
    pub(crate) fn maintain_transforms_kept(&mut self) -> usize {
        self.owe_maintenance();
        let (nodes, places) = self.maintained_rows();
        // The rows it looks at come in id order, so it walks both tables instead of looking each one up.
        let (mut place, mut node) = (places.iter(), nodes.iter());
        let mut check = |id: ObjectId, has_frame: &dyn Fn(Option<&Node>) -> bool| {
            let t = bytemuck::from_bytes::<Transform>(place.seek(id)?);
            let n = maintained(t, has_frame(node.seek(id).map(bytemuck::from_bytes)));
            (n != *t).then_some((id, n))
        };
        let mut look = std::mem::take(&mut self.maintenance.owed);
        look.sort_unstable();
        look.dedup();
        let changed: Vec<(ObjectId, Transform)> = self.unrecorded(|| match &self.maintenance.seen {
            Some(_) => {
                // A root has no frame, which its own row says.
                let below = |n: Option<&Node>| n.is_some_and(|n| n.parent.some().is_some());
                look.into_iter().filter_map(|id| check(id, &|n| below(n) && self.frame_of(id).is_some())).collect()
            }
            None => {
                let framed = self.framed();
                places.keys().filter_map(|&id| check(id, &|_| framed.binary_search(&id).is_ok())).collect()
            }
        });
        for (id, t) in &changed {
            self.put_row(ComponentId::TRANSFORM, *id, bytemuck::bytes_of(t));
        }
        // The next pass looks at those again, as one over all does. It has seen the rows with its own writes: were they
        // kept as before them, a row set back to what it was then (a repair) would look unchanged.
        self.maintenance.seen = Some(self.maintained_rows());
        self.maintenance.owed = changed.iter().map(|(id, _)| *id).collect();
        changed.len()
    }

    /// The `Node` and the `Transform` rows, as [`Maintenance`] keeps them.
    fn maintained_rows(&self) -> (IdTree<Block>, IdTree<Block>) {
        let now = |c: ComponentId| self.columns.get(&c).map_or_else(IdTree::new, |col| col.rows.clone());
        (now(ComponentId::NODE), now(ComponentId::TRANSFORM))
    }

    /// Notes what a pass would have to look at now, and that it has seen the rows as they are. Nothing before the first
    /// pass, which goes over all.
    fn owe_maintenance(&mut self) {
        let (nodes, places) = self.maintained_rows();
        let Some((had, was)) = &self.maintenance.seen else { return };
        if had.ptr_eq(&nodes) && was.ptr_eq(&places) {
            return;
        }
        let look = self.unrecorded(|| self.to_maintain(had, &nodes, was, &places));
        self.maintenance.owed.extend(look);
        self.maintenance.seen = Some((nodes, places));
    }

    /// The transforms a pass has to look at after one that saw the `Node` rows `had` and the `Transform` rows `was`: those
    /// written since, and those whose object may have a frame now and had none, or the other way round. In no order, and one
    /// may come twice.
    fn to_maintain(
        &self,
        had: &IdTree<Block>,
        nodes: &IdTree<Block>,
        was: &IdTree<Block>,
        places: &IdTree<Block>,
    ) -> Vec<ObjectId> {
        let mut look = Vec::new();
        was.diff(places, |id, before, after| {
            look.extend(after.is_some().then_some(id));
            // An object that got a `Transform` is a frame now for those below it, and one that lost it no longer is.
            if before.is_some() != after.is_some() {
                look.extend(self.frame_children(id));
            }
        });
        let parent = |row: Option<&[u8]>| row.map(|r| bytemuck::from_bytes::<Node>(r).parent);
        had.diff(nodes, |id, before, after| {
            // Moved to another parent, or made. (What is below a deleted object is deleted or moved with it.)
            if after.is_some() && parent(before) != parent(after) {
                look.extend(self.moved_by(id));
            }
        });
        look
    }
}

/// What saves the next maintenance pass work ([`SimStore::maintain_transforms`]). It is right in any copy or restore of the
/// store. Local: never hashed, saved or sent.
#[derive(Clone, Default)]
pub(crate) struct Maintenance {
    /// The `Node` and `Transform` rows as the last pass saw them, or a later look ([`SimStore::owe_maintenance`]). The next
    /// one compares them with what is there now, so nothing has to mark a write. It shares the rows, so keeping it costs
    /// nothing. `None` before the first pass.
    seen: Option<(IdTree<Block>, IdTree<Block>)>,
    /// The transforms the next pass looks at beside those that differ from `seen`. In no order, and one may come twice.
    owed: Vec<ObjectId>,
}

impl std::fmt::Debug for Maintenance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Maintenance").field("seen", &self.seen.is_some()).field("owed", &self.owed).finish()
    }
}

/// What a maintenance pass makes of `t`: itself, or the nearest value within the limits; and a root's position moved
/// into its chunk, where that form is within them too.
fn maintained(t: &Transform, has_frame: bool) -> Transform {
    let n = if t.validate(has_frame).is_ok() { *t } else { repaired(t, has_frame) };
    if !has_frame {
        let r = n.rebased();
        if r.validate(false).is_ok() {
            return r;
        }
    }
    n
}

/// [`SimStore::maintain_transforms`] as a system, for schedules whose systems write transforms through
/// `get_mut`. Add it **last** (review P21S-3).
pub fn maintain_transforms(store: &mut SimStore, _ctx: &TickCtx) {
    store.maintain_transforms();
}
