//! Weighted blending of local poses, with optional per-joint masks. The rule is ozz-animation's blending job's
//! (ideas only, our own code): per joint, each layer contributes `weight × mask`; when the contributions sum to less
//! than one, the rest pose fills the remainder, so a joint no layer drives keeps its rest transform. Rotations are
//! summed on one hemisphere (each flipped to agree with the first contributor) and normalised.

use crate::math::{Quat, Transform, Vec3, qdot, qnormalize};
use crate::skeleton::Pose;

/// One blend input.
pub struct Layer<'a> {
    pub pose: &'a Pose,
    /// Non-negative; a non-finite or negative weight counts as zero.
    pub weight: f32,
    /// Per joint, from 0 to 1 (`None`: every joint at 1).
    pub mask: Option<&'a [f32]>,
}

/// One joint's running weighted sums.
#[derive(Default)]
struct Sum {
    t: Vec3,
    s: Vec3,
    r: Quat,
    first: Option<Quat>,
    total: f32,
}

impl Sum {
    fn add(&mut self, x: &Transform, w: f32) {
        // Also refuses NaN.
        if w.is_nan() || w <= 0.0 {
            return;
        }
        let q = match self.first {
            None => {
                self.first = Some(x.r);
                x.r
            }
            Some(f) if qdot(f, x.r) < 0.0 => [-x.r[0], -x.r[1], -x.r[2], -x.r[3]],
            Some(_) => x.r,
        };
        for k in 0..3 {
            self.t[k] += x.t[k] * w;
            self.s[k] += x.s[k] * w;
        }
        for (acc, x) in self.r.iter_mut().zip(q) {
            *acc += x * w;
        }
        self.total += w;
    }
}

/// Blend `layers` over `rest` into `out` (resized to `rest`'s joint count).
pub fn blend(rest: &Pose, layers: &[Layer<'_>], out: &mut Pose) {
    out.0.clear();
    for (j, rest_j) in rest.0.iter().enumerate() {
        let mut sum = Sum::default();
        for l in layers {
            let w = if l.weight.is_finite() { l.weight } else { 0.0 };
            let m = l.mask.map_or(1.0, |m| m.get(j).copied().filter(|x| x.is_finite()).unwrap_or(0.0));
            if let Some(x) = l.pose.0.get(j) {
                sum.add(x, w * m.clamp(0.0, 1.0));
            }
        }
        if sum.total < 1.0 {
            sum.add(rest_j, 1.0 - sum.total);
        }
        let inv = 1.0 / sum.total;
        out.0.push(Transform {
            t: [sum.t[0] * inv, sum.t[1] * inv, sum.t[2] * inv],
            r: qnormalize(sum.r),
            s: [sum.s[0] * inv, sum.s[1] * inv, sum.s[2] * inv],
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{QUAT_ID, from_axis_angle};

    fn pose(t: f32, angle: f32) -> Pose {
        Pose(vec![Transform { t: [t, 0.0, 0.0], r: from_axis_angle([0.0, 0.0, 1.0], angle), s: [1.0; 3] }; 2])
    }

    #[test]
    fn half_and_half_and_rest_fill_and_masks() {
        let rest = Pose(vec![Transform::IDENTITY; 2]);
        let (a, b) = (pose(2.0, 0.0), pose(4.0, 1.0));
        let mut out = Pose(Vec::new());
        blend(
            &rest,
            &[Layer { pose: &a, weight: 0.5, mask: None }, Layer { pose: &b, weight: 0.5, mask: None }],
            &mut out,
        );
        assert_eq!(out.0[0].t, [3.0, 0.0, 0.0]);
        let half = from_axis_angle([0.0, 0.0, 1.0], 0.5);
        assert!((qdot(out.0[0].r, half).abs() - 1.0).abs() < 1e-6);
        // A quarter of `b`: the rest pose takes the other three quarters.
        blend(&rest, &[Layer { pose: &b, weight: 0.25, mask: None }], &mut out);
        assert_eq!(out.0[0].t, [1.0, 0.0, 0.0]);
        // Masked off for joint 0: rest there, `b` at joint 1.
        let mask = [0.0, 1.0];
        blend(&rest, &[Layer { pose: &b, weight: 1.0, mask: Some(&mask) }], &mut out);
        assert_eq!(out.0[0], Transform::IDENTITY);
        assert_eq!(out.0[1].t, [4.0, 0.0, 0.0]);
        // Nothing usable: the rest pose, no NaN.
        blend(&rest, &[Layer { pose: &b, weight: f32::NAN, mask: None }], &mut out);
        assert_eq!(out.0[0].r, QUAT_ID);
    }

    #[test]
    fn opposite_hemisphere_quaternions_blend_as_the_same_rotation() {
        let rest = Pose(vec![Transform::IDENTITY]);
        let q = from_axis_angle([0.0, 1.0, 0.0], 0.8);
        let a = Pose(vec![Transform { r: q, ..Transform::IDENTITY }]);
        let b = Pose(vec![Transform { r: [-q[0], -q[1], -q[2], -q[3]], ..Transform::IDENTITY }]);
        let mut out = Pose(Vec::new());
        blend(
            &rest,
            &[Layer { pose: &a, weight: 0.5, mask: None }, Layer { pose: &b, weight: 0.5, mask: None }],
            &mut out,
        );
        assert!((qdot(out.0[0].r, q).abs() - 1.0).abs() < 1e-6);
    }
}
