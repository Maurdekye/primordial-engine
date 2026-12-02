//! Vectors, quaternions and rigid transforms, in scalar `f32`, on IEEE `+ - * /` and `sqrt` only (exact or correctly
//! rounded on every target) plus pe-core's [`dmath`](pe_core::dmath) for anything transcendental. No fused
//! multiply-add, no estimated reciprocals, no platform libm: the same inputs give the same bits on every platform.
//!
//! Every function here is total. A normalisation of a zero or non-finite vector returns a stated fallback instead of
//! NaN, so no NaN leaves this crate for finite inputs.

/// A 3-vector.
pub type Vec3 = [f32; 3];
/// A unit quaternion, `[x, y, z, w]`.
pub type Quat = [f32; 4];

/// A 4x4 matrix, column-major: `m[column][row]`.
pub type Mat4 = [[f32; 4]; 4];

/// `a b` (apply `b`, then `a`).
pub fn mat4_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut o = [[0.0f32; 4]; 4];
    for (c, col) in b.iter().enumerate() {
        for r in 0..4 {
            o[c][r] = a[0][r] * col[0] + a[1][r] * col[1] + a[2][r] * col[2] + a[3][r] * col[3];
        }
    }
    o
}

/// The identity rotation.
pub const QUAT_ID: Quat = [0.0, 0.0, 0.0, 1.0];

/// Below this squared length a vector counts as zero (no direction).
pub const EPS2: f32 = 1e-12;

#[inline]
pub fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
#[inline]
pub fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
#[inline]
pub fn scale(a: Vec3, s: f32) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
#[inline]
pub fn mul3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2]]
}
#[inline]
pub fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
#[inline]
pub fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
#[inline]
pub fn len2(a: Vec3) -> f32 {
    dot(a, a)
}
#[inline]
pub fn len(a: Vec3) -> f32 {
    len2(a).sqrt()
}
#[inline]
pub fn lerp3(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Whether every component is finite.
pub fn finite3(a: Vec3) -> bool {
    a.iter().all(|x| x.is_finite())
}
/// Whether every component is finite.
pub fn finite4(a: Quat) -> bool {
    a.iter().all(|x| x.is_finite())
}

/// `a` scaled to unit length, or `fallback` when `a` is (nearly) zero or not finite.
pub fn normalize_or(a: Vec3, fallback: Vec3) -> Vec3 {
    let l2 = len2(a);
    if l2.is_nan() || l2 <= EPS2 || !l2.is_finite() {
        return fallback;
    }
    scale(a, 1.0 / l2.sqrt())
}

/// A unit vector orthogonal to the unit vector `a`, by a fixed rule: `a × X`, or `a × Y` when `a` is within about
/// 25 degrees of X. The tie rule for every "no preferred direction" case in this crate.
pub fn any_orthogonal(a: Vec3) -> Vec3 {
    let axis = if a[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
    normalize_or(cross(a, axis), [0.0, 0.0, 1.0])
}

/// The Hamilton product `a b` (apply `b`, then `a`).
#[inline]
pub fn qmul(a: Quat, b: Quat) -> Quat {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}
/// The inverse of a unit quaternion.
#[inline]
pub fn qconj(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}
#[inline]
pub fn qdot(a: Quat, b: Quat) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}
/// `q` scaled to unit length, or the identity when it is (nearly) zero or not finite.
pub fn qnormalize(q: Quat) -> Quat {
    let l2 = qdot(q, q);
    if l2.is_nan() || l2 <= EPS2 || !l2.is_finite() {
        return QUAT_ID;
    }
    let s = 1.0 / l2.sqrt();
    [q[0] * s, q[1] * s, q[2] * s, q[3] * s]
}
/// `v` rotated by the unit quaternion `q`.
pub fn rotate(q: Quat, v: Vec3) -> Vec3 {
    let u = [q[0], q[1], q[2]];
    let t = scale(cross(u, v), 2.0);
    add(add(v, scale(t, q[3])), cross(u, t))
}
/// Normalised linear interpolation along the shorter arc: `a` at 0, `b` at 1.
pub fn nlerp(a: Quat, b: Quat, t: f32) -> Quat {
    let b = if qdot(a, b) < 0.0 { [-b[0], -b[1], -b[2], -b[3]] } else { b };
    qnormalize([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t])
}
/// A rotation of `angle` radians about the unit `axis`.
pub fn from_axis_angle(axis: Vec3, angle: f32) -> Quat {
    let (s, c) = pe_core::dmath::sin_cos(angle * 0.5);
    [axis[0] * s, axis[1] * s, axis[2] * s, c]
}

/// The shortest rotation taking direction `from` to direction `to` (neither need be unit). Zero or non-finite
/// directions give the identity. Opposite directions turn half a turn about [`any_orthogonal`] of `from`.
pub fn arc(from: Vec3, to: Vec3) -> Quat {
    let f = normalize_or(from, [0.0; 3]);
    let t = normalize_or(to, [0.0; 3]);
    if len2(f) == 0.0 || len2(t) == 0.0 {
        return QUAT_ID;
    }
    let d = dot(f, t);
    if d < -0.999_999 {
        let a = any_orthogonal(f);
        return [a[0], a[1], a[2], 0.0];
    }
    // q = (f × t, 1 + f·t), normalised: the half-angle form, with no trigonometry.
    let c = cross(f, t);
    qnormalize([c[0], c[1], c[2], 1.0 + d])
}

/// A rigid transform with scale: scale, then rotate, then translate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub t: Vec3,
    pub r: Quat,
    pub s: Vec3,
}

impl Default for Transform {
    fn default() -> Self {
        Transform::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Transform = Transform { t: [0.0; 3], r: QUAT_ID, s: [1.0; 3] };

    /// `self ∘ child`: `child` expressed in the space `self` maps from. Exact for uniform scale, which is all a
    /// skeleton here uses; with non-uniform scale it is the usual TRS approximation (no shear).
    pub fn mul(&self, child: &Transform) -> Transform {
        Transform {
            t: add(self.t, rotate(self.r, mul3(self.s, child.t))),
            r: qnormalize(qmul(self.r, child.r)),
            s: mul3(self.s, child.s),
        }
    }

    /// A point mapped by this transform.
    pub fn point(&self, p: Vec3) -> Vec3 {
        add(self.t, rotate(self.r, mul3(self.s, p)))
    }

    /// The inverse, exact for uniform scale.
    pub fn inverse(&self) -> Transform {
        let inv_s = [recip(self.s[0]), recip(self.s[1]), recip(self.s[2])];
        let r = qconj(self.r);
        Transform { t: mul3(inv_s, rotate(r, scale(self.t, -1.0))), r, s: inv_s }
    }

    /// Column-major 4x4 matrix, for a GPU.
    pub fn to_mat4(&self) -> Mat4 {
        let x = scale(rotate(self.r, [1.0, 0.0, 0.0]), self.s[0]);
        let y = scale(rotate(self.r, [0.0, 1.0, 0.0]), self.s[1]);
        let z = scale(rotate(self.r, [0.0, 0.0, 1.0]), self.s[2]);
        [
            [x[0], x[1], x[2], 0.0],
            [y[0], y[1], y[2], 0.0],
            [z[0], z[1], z[2], 0.0],
            [self.t[0], self.t[1], self.t[2], 1.0],
        ]
    }
}

/// `1 / x`, or 0 for a zero or non-finite `x` (a collapsed joint stays collapsed instead of going infinite).
fn recip(x: f32) -> f32 {
    if x != 0.0 && x.is_finite() { 1.0 / x } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        len(sub(a, b)) < 1e-5
    }

    #[test]
    fn arc_takes_from_to_to_and_handles_the_degenerate_cases() {
        let q = arc([1.0, 0.0, 0.0], [0.0, 2.0, 0.0]);
        assert!(close(rotate(q, [1.0, 0.0, 0.0]), [0.0, 1.0, 0.0]));
        let q = arc([1.0, 0.0, 0.0], [-3.0, 0.0, 0.0]);
        assert!(close(rotate(q, [1.0, 0.0, 0.0]), [-1.0, 0.0, 0.0]));
        assert_eq!(arc([0.0; 3], [1.0, 0.0, 0.0]), QUAT_ID);
        assert_eq!(arc([f32::NAN, 0.0, 0.0], [1.0, 0.0, 0.0]), QUAT_ID);
        assert_eq!(arc([1.0, 0.0, 0.0], [1.0, 0.0, 0.0]), QUAT_ID);
    }

    #[test]
    fn transforms_compose_and_invert() {
        let a = Transform { t: [1.0, 2.0, 3.0], r: from_axis_angle([0.0, 1.0, 0.0], 0.7), s: [2.0; 3] };
        let b = Transform { t: [-0.5, 0.25, 4.0], r: from_axis_angle([1.0, 0.0, 0.0], -1.1), s: [1.0; 3] };
        let p = [0.3, -0.2, 0.9];
        assert!(close(a.mul(&b).point(p), a.point(b.point(p))));
        assert!(close(a.inverse().point(a.point(p)), p));
        assert_eq!(qnormalize([0.0; 4]), QUAT_ID);
        assert_eq!(normalize_or([f32::INFINITY, 0.0, 0.0], [0.0, 1.0, 0.0]), [0.0, 1.0, 0.0]);
    }
}
