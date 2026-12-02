//! Basic IK: analytic two-bone and aim, the two solvers the 11-26 review recommends first (FABRIK and general IK are
//! M3+). Both are closed-form, keep no state between calls, and are total: every input, degenerate or not finite,
//! gives a defined result with no NaN, by the tie rules stated on each function. Ideas from ozz-animation's IK jobs;
//! our own code, on this crate's math.

use crate::math::{
    EPS2, QUAT_ID, Quat, Transform, Vec3, add, any_orthogonal, arc, dot, finite3, len, len2, nlerp, normalize_or,
    qconj, qmul, qnormalize, rotate, scale, sub,
};
use crate::skeleton::{Pose, Skeleton};

/// Below this a bone or a distance counts as zero length, m.
pub const MIN_LEN: f32 = 1e-6;

/// A two-bone solve: the model-space rotations to apply, `start` at the start joint (it moves the whole chain) and
/// then `mid` at the middle joint (after `start`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TwoBone {
    pub start: Quat,
    pub mid: Quat,
    /// Whether the end reaches the target: false when the target was beyond the chain's reach (the chain points
    /// straight at it) or inside its fold (the chain folds as far as its bone lengths allow).
    pub reached: bool,
}

impl TwoBone {
    const NONE: TwoBone = TwoBone { start: QUAT_ID, mid: QUAT_ID, reached: false };
}

/// Solve a two-bone chain (shoulder `a`, elbow `b`, wrist `c`, in model space) so the end reaches `target`, the middle
/// joint bending toward `pole` (a direction, model space).
///
/// - The target's distance is clamped to what the bones reach: `[|l1 - l2|, l1 + l2]`, at least [`MIN_LEN`].
/// - Ties: a target at the start joint keeps the chain's current direction (start to end), or the pole's if that is
///   zero too, or -Y. A pole in line with the target direction uses the current bend (the middle joint's offset), or
///   [`any_orthogonal`] of the target direction if the chain is straight.
/// - A zero-length bone, or any non-finite input, returns no rotation and `reached: false`.
pub fn two_bone(a: Vec3, b: Vec3, c: Vec3, target: Vec3, pole: Vec3) -> TwoBone {
    if ![a, b, c, target, pole].iter().all(|v| finite3(*v)) {
        return TwoBone::NONE;
    }
    let (l1, l2) = (len(sub(b, a)), len(sub(c, b)));
    if l1 < MIN_LEN || l2 < MIN_LEN {
        return TwoBone::NONE;
    }
    let to_target = sub(target, a);
    let want = len(to_target);
    let fallback_dir = normalize_or(sub(c, a), normalize_or(pole, [0.0, -1.0, 0.0]));
    let u = normalize_or(to_target, fallback_dir);
    let (lo, hi) = ((l1 - l2).abs().max(MIN_LEN), l1 + l2);
    let d = want.clamp(lo, hi);
    let reached = want >= lo && want <= hi;
    // The middle joint: `x` along u from the start, `h` off it toward the pole.
    let x = (l1 * l1 - l2 * l2 + d * d) / (2.0 * d);
    let h = (l1 * l1 - x * x).max(0.0).sqrt();
    let off = |v: Vec3| sub(v, scale(u, dot(v, u)));
    let p = off(pole);
    let p = if len2(p) > EPS2 { normalize_or(p, [0.0; 3]) } else { normalize_or(off(sub(b, a)), any_orthogonal(u)) };
    let b2 = add(add(a, scale(u, x)), scale(p, h));
    let c2 = add(a, scale(u, d));
    let start = arc(sub(b, a), sub(b2, a));
    let mid = arc(rotate(start, sub(c, b)), sub(c2, b2));
    TwoBone { start, mid, reached }
}

/// The rotation turning the direction `forward` (model space, as the joint holds it now) toward `target` from
/// `from`, scaled by `weight` (0: none, 1: all the way) along the shorter arc. A zero direction, a target at `from`,
/// or a non-finite input turns nothing.
pub fn aim(from: Vec3, forward: Vec3, target: Vec3, weight: f32) -> Quat {
    if ![from, forward, target].iter().all(|v| finite3(*v)) || !weight.is_finite() {
        return QUAT_ID;
    }
    nlerp(QUAT_ID, arc(forward, sub(target, from)), weight.clamp(0.0, 1.0))
}

/// Turn joint `j` by `delta` in model space: its local rotation is rewritten so its model rotation becomes
/// `delta × model[j].r`, and `model` is recomputed for the whole pose (descendants move with it).
pub fn rotate_joint(skel: &Skeleton, pose: &mut Pose, model: &mut Vec<Transform>, j: usize, delta: Quat) {
    set_model_rotation(skel, pose, model, j, qmul(delta, model[j].r));
}

/// Give joint `j` the model-space rotation `r`, and recompute `model`.
pub fn set_model_rotation(skel: &Skeleton, pose: &mut Pose, model: &mut Vec<Transform>, j: usize, r: Quat) {
    let parent = skel.parent(j).map_or(QUAT_ID, |p| model[p].r);
    pose.0[j].r = qnormalize(qmul(qconj(parent), r));
    skel.model(pose, model);
}

/// Solve and apply a two-bone chain of joints `(start, mid, end)` toward `target`, bending toward `pole`.
pub fn two_bone_apply(
    skel: &Skeleton,
    pose: &mut Pose,
    model: &mut Vec<Transform>,
    joints: [usize; 3],
    target: Vec3,
    pole: Vec3,
) -> bool {
    let [s, m, e] = joints;
    let sol = two_bone(model[s].t, model[m].t, model[e].t, target, pole);
    rotate_joint(skel, pose, model, s, sol.start);
    rotate_joint(skel, pose, model, m, sol.mid);
    sol.reached
}

/// Aim a chain of joints, root first, so `forward` (each joint's own local axis) turns toward `target`, each by its
/// weight: the usual neck-and-spine share of a look (a chest a little, the neck more).
pub fn aim_chain(
    skel: &Skeleton,
    pose: &mut Pose,
    model: &mut Vec<Transform>,
    chain: &[(usize, f32)],
    forward: Vec3,
    target: Vec3,
) {
    for &(j, w) in chain {
        let f = rotate(model[j].r, forward);
        let q = aim(model[j].t, f, target, w);
        rotate_joint(skel, pose, model, j, q);
    }
}

/// The angle between two directions, radians (for tests and tuning), on pe-core's acos.
pub fn angle_between(a: Vec3, b: Vec3) -> f32 {
    let (a, b) = (normalize_or(a, [0.0; 3]), normalize_or(b, [0.0; 3]));
    if len2(a) == 0.0 || len2(b) == 0.0 {
        return 0.0;
    }
    pe_core::dmath::acos(dot(a, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Vec3 = [0.0, 0.0, 0.0];
    const B: Vec3 = [0.3, 0.0, 0.0];
    const C: Vec3 = [0.55, 0.0, 0.0];
    const DOWN: Vec3 = [0.0, -1.0, 0.0];

    /// Where the chain's joints end after the solve.
    fn solved(t: TwoBone) -> (Vec3, Vec3) {
        let b2 = add(A, rotate(t.start, sub(B, A)));
        let c2 = add(b2, rotate(qmul(t.mid, t.start), sub(C, B)));
        (b2, c2)
    }

    fn near(a: Vec3, b: Vec3, tol: f32) -> bool {
        len(sub(a, b)) < tol
    }

    #[test]
    fn reaches_a_target_in_range_bending_toward_the_pole_and_keeping_bone_lengths() {
        let target = [0.2, 0.1, 0.3];
        let t = two_bone(A, B, C, target, DOWN);
        assert!(t.reached);
        let (b2, c2) = solved(t);
        assert!(near(c2, target, 1e-5), "{c2:?}");
        assert!((len(sub(b2, A)) - 0.3).abs() < 1e-5 && (len(sub(c2, b2)) - 0.25).abs() < 1e-5);
        // The elbow sits on the pole's side of the shoulder-target line.
        let u = normalize_or(target, [0.0; 3]);
        let off = sub(b2, scale(u, dot(b2, u)));
        assert!(dot(off, DOWN) > 0.0);
    }

    #[test]
    fn beyond_reach_points_straight_at_the_target() {
        let target = [0.0, 0.0, 2.0];
        let t = two_bone(A, B, C, target, DOWN);
        assert!(!t.reached);
        let (b2, c2) = solved(t);
        assert!(near(c2, [0.0, 0.0, 0.55], 1e-5) && near(b2, [0.0, 0.0, 0.3], 1e-5), "{b2:?} {c2:?}");
    }

    #[test]
    fn the_degenerate_cases_are_defined_and_never_nan() {
        let ok = |t: TwoBone| t.start.iter().chain(&t.mid).all(|x| x.is_finite());
        // Target at the shoulder: folded as far as the bones allow, along the current direction.
        let t = two_bone(A, B, C, A, DOWN);
        assert!(ok(t) && !t.reached);
        let (_, c2) = solved(t);
        assert!(near(c2, [0.05, 0.0, 0.0], 1e-4), "{c2:?}");
        // Pole in line with the target and a straight arm: the fixed orthogonal tie, still a valid solve.
        let t = two_bone(A, B, C, [0.4, 0.0, 0.0], [1.0, 0.0, 0.0]);
        assert!(ok(t) && t.reached);
        assert!(near(solved(t).1, [0.4, 0.0, 0.0], 1e-5));
        // Zero pole.
        let t = two_bone(A, B, C, [0.0, 0.4, 0.0], [0.0; 3]);
        assert!(ok(t) && near(solved(t).1, [0.0, 0.4, 0.0], 1e-5));
        // A zero-length bone, a NaN, an infinity: no rotation.
        assert_eq!(two_bone(A, A, C, [0.1; 3], DOWN), TwoBone::NONE);
        assert_eq!(two_bone(A, B, C, [f32::NAN, 0.0, 0.0], DOWN), TwoBone::NONE);
        assert_eq!(two_bone(A, B, C, [0.1; 3], [f32::INFINITY, 0.0, 0.0]), TwoBone::NONE);
        // Aim: a target at the joint, a zero forward, a NaN weight.
        assert_eq!(aim(A, [0.0, 0.0, 1.0], A, 1.0), QUAT_ID);
        assert_eq!(aim(A, [0.0; 3], [1.0, 0.0, 0.0], 1.0), QUAT_ID);
        assert_eq!(aim(A, [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], f32::NAN), QUAT_ID);
    }

    #[test]
    fn aim_turns_by_its_weight() {
        let full = aim(A, [0.0, 0.0, 1.0], [5.0, 0.0, 0.0], 1.0);
        assert!(near(rotate(full, [0.0, 0.0, 1.0]), [1.0, 0.0, 0.0], 1e-6));
        let half = aim(A, [0.0, 0.0, 1.0], [5.0, 0.0, 0.0], 0.5);
        let a = angle_between(rotate(half, [0.0, 0.0, 1.0]), [0.0, 0.0, 1.0]);
        assert!((a - std::f32::consts::FRAC_PI_4).abs() < 1e-3, "{a}");
    }
}
