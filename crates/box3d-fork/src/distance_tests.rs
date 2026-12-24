// Port of box3d-cpp-reference/test/test_distance.c
// SPDX-FileCopyrightText: 2026 Erin Catto
// SPDX-License-Identifier: MIT

use crate::distance::{
    make_proxy, shape_cast, shape_distance, time_of_impact, DistanceInput, ShapeCastPairInput,
    SimplexCache, Sweep, ToiInput, ToiState,
};
use crate::math_functions::{segment_distance, Vec3, QUAT_IDENTITY, TRANSFORM_IDENTITY, VEC3_ZERO};

fn ensure_small(value: f32, tolerance: f32) {
    // Matches the C ENSURE_SMALL macro, which is inclusive: pass when
    // -tol <= value <= tol.
    assert!(
        !(value < -tolerance || tolerance < value),
        "|{value}| > tolerance {tolerance}"
    );
}

fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
}

#[test]
fn segment_distance_test() {
    // C designated initializers leave unspecified components as zero.
    let p1 = v(-1.0, -1.0, 0.0);
    let q1 = v(-1.0, 1.0, 0.0);
    let p2 = v(2.0, 0.0, 0.0);
    let q2 = v(1.0, 0.0, 0.0);

    let result = segment_distance(p1, q1, p2, q2);

    ensure_small(result.fraction1 - 0.5, f32::EPSILON);
    ensure_small(result.fraction2 - 1.0, f32::EPSILON);
    ensure_small(result.point1.x + 1.0, f32::EPSILON);
    ensure_small(result.point1.y, f32::EPSILON);
    ensure_small(result.point1.z, f32::EPSILON);
    ensure_small(result.point2.x - 1.0, f32::EPSILON);
    ensure_small(result.point2.y, f32::EPSILON);
    ensure_small(result.point2.z, f32::EPSILON);
}

#[test]
fn shape_distance_test() {
    let vas = [
        v(-1.0, -1.0, 0.0),
        v(1.0, -1.0, 0.0),
        v(1.0, 1.0, 0.0),
        v(-1.0, 1.0, 0.0),
    ];
    let vbs = [v(2.0, -1.0, 0.0), v(2.0, 1.0, 0.0)];

    let input = DistanceInput {
        proxy_a: make_proxy(&vas, 0.0),
        proxy_b: make_proxy(&vbs, 0.0),
        transform: TRANSFORM_IDENTITY,
        use_radii: false,
    };

    let mut cache = SimplexCache::default();
    let output = shape_distance(&input, &mut cache, None);

    ensure_small(output.distance - 1.0, f32::EPSILON);
}

#[test]
fn shape_cast_test() {
    let vas = [
        v(-1.0, -1.0, 0.0),
        v(1.0, -1.0, 0.0),
        v(1.0, 1.0, 0.0),
        v(-1.0, 1.0, 0.0),
    ];
    let vbs = [v(2.0, -1.0, 0.0), v(2.0, 1.0, 0.0)];

    let input = ShapeCastPairInput {
        proxy_a: make_proxy(&vas, 0.0),
        proxy_b: make_proxy(&vbs, 0.0),
        transform: TRANSFORM_IDENTITY,
        translation_b: v(-2.0, 0.0, 0.0),
        max_fraction: 1.0,
        can_encroach: false,
    };

    let output = shape_cast(&input);

    assert!(output.hit);
    ensure_small(output.fraction - 0.5, 0.005);
}

// unit box with a segment resting 2mm from its +x face: inside the cast
// target distance, not overlapped
const ENCROACH_VAS: [Vec3; 4] = [
    Vec3 {
        x: -1.0,
        y: -1.0,
        z: 0.0,
    },
    Vec3 {
        x: 1.0,
        y: -1.0,
        z: 0.0,
    },
    Vec3 {
        x: 1.0,
        y: 1.0,
        z: 0.0,
    },
    Vec3 {
        x: -1.0,
        y: 1.0,
        z: 0.0,
    },
];
const ENCROACH_VBS: [Vec3; 2] = [
    Vec3 {
        x: 1.002,
        y: -1.0,
        z: 0.0,
    },
    Vec3 {
        x: 1.002,
        y: 1.0,
        z: 0.0,
    },
];
// 5mm gap segment
const ENCROACH_VBS_5MM: [Vec3; 2] = [
    Vec3 {
        x: 1.005,
        y: -1.0,
        z: 0.0,
    },
    Vec3 {
        x: 1.005,
        y: 1.0,
        z: 0.0,
    },
];

fn encroach_cast_input(translation_b: Vec3) -> ShapeCastPairInput {
    ShapeCastPairInput {
        proxy_a: make_proxy(&ENCROACH_VAS, 0.0),
        proxy_b: make_proxy(&ENCROACH_VBS, 0.0),
        transform: TRANSFORM_IDENTITY,
        translation_b,
        max_fraction: 1.0,
        can_encroach: true,
    }
}

#[test]
fn shape_cast_encroach_recede_test() {
    let input = encroach_cast_input(v(1.0, 0.0, 0.0));
    let output = shape_cast(&input);
    assert!(!output.hit);
}

#[test]
fn shape_cast_encroach_slide_test() {
    let input = encroach_cast_input(v(0.0, 2.0, 0.0));
    let output = shape_cast(&input);
    assert!(!output.hit);
}

#[test]
fn shape_cast_encroach_closing_test() {
    let input = encroach_cast_input(v(-1.0, 0.0, 0.0));
    let output = shape_cast(&input);
    assert!(output.hit);
    ensure_small(output.fraction, f32::EPSILON);
    ensure_small(output.normal.x - 1.0, 0.001);
}

#[test]
fn shape_cast_encroach_graded_test() {
    // 5mm gap: closing consumes the gap down to the retained rest separation
    let mut input = encroach_cast_input(v(-1.0, 0.0, 0.0));
    input.proxy_b = make_proxy(&ENCROACH_VBS_5MM, 0.0);
    let output = shape_cast(&input);
    assert!(output.hit);
    ensure_small(output.fraction - 0.0025, 0.0005);
    ensure_small(output.normal.x - 1.0, 0.001);
}

#[test]
fn shape_cast_encroach_max_fraction_test() {
    // 5mm gap closes at fraction 0.0025
    let mut input = encroach_cast_input(v(-1.0, 0.0, 0.0));
    input.proxy_b = make_proxy(&ENCROACH_VBS_5MM, 0.0);
    input.max_fraction = 0.002;
    let output = shape_cast(&input);
    assert!(!output.hit);

    input.max_fraction = 0.003;
    let output = shape_cast(&input);
    assert!(output.hit);
    ensure_small(output.fraction - 0.0025, 0.0005);
}

#[test]
fn shape_cast_encroach_graze_test() {
    // mostly tangential slide with a slight closing component: free
    let mut input = encroach_cast_input(v(-0.001, 2.0, 0.0));
    input.proxy_b = make_proxy(&ENCROACH_VBS_5MM, 0.0);
    let output = shape_cast(&input);
    assert!(!output.hit);
}

#[test]
fn shape_cast_start_touching_default_test() {
    let mut input = encroach_cast_input(v(1.0, 0.0, 0.0));
    input.can_encroach = false;
    let output = shape_cast(&input);
    assert!(output.hit);
}

#[test]
fn shape_cast_encroach_overlap_test() {
    let vcs = [v(0.5, -1.0, 0.0), v(0.5, 1.0, 0.0)];

    let mut input = encroach_cast_input(v(1.0, 0.0, 0.0));
    input.proxy_b = make_proxy(&vcs, 0.0);
    let output = shape_cast(&input);
    assert!(output.hit);
}

#[test]
fn time_of_impact_test() {
    let vas = [
        v(-1.0, -1.0, 0.0),
        v(1.0, -1.0, 0.0),
        v(1.0, 1.0, 0.0),
        v(-1.0, 1.0, 0.0),
    ];
    let vbs = [v(2.0, -1.0, 0.0), v(2.0, 1.0, 0.0)];

    let input = ToiInput {
        proxy_a: make_proxy(&vas, 0.0),
        proxy_b: make_proxy(&vbs, 0.0),
        sweep_a: Sweep {
            local_center: VEC3_ZERO,
            c1: VEC3_ZERO,
            c2: VEC3_ZERO,
            q1: QUAT_IDENTITY,
            q2: QUAT_IDENTITY,
        },
        sweep_b: Sweep {
            local_center: VEC3_ZERO,
            c1: VEC3_ZERO,
            c2: v(-2.0, 0.0, 0.0),
            q1: QUAT_IDENTITY,
            q2: QUAT_IDENTITY,
        },
        max_fraction: 1.0,
    };

    let output = time_of_impact(&input);

    assert!(output.state == ToiState::Hit);
    ensure_small(output.fraction - 0.5, 0.005);
}

/// Primordial Engine fork: a cube lying on a floor 1 km wide, turning as it slides. In single precision the distance comes out
/// larger than the target though they touch, so the search has nothing to stand on: it says so, stops nothing, and doesn't
/// panic in a debug build as C does. (Captured in play: pe-physics tests/swept_local.rs.)
#[test]
fn a_search_from_a_wrong_distance_fails_quietly() {
    let corners = |h: Vec3| -> Vec<Vec3> {
        let four = [(1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)];
        let all = [1.0, -1.0].into_iter().flat_map(|z| four.map(|(x, y)| (x, y, z)));
        all.map(|(x, y, z)| v(x * h.x, y * h.y, z * h.z)).collect()
    };
    let still = v(-1.8733437, -1.2756511, 1.6018474);
    let quat = |x, y, z, s| crate::math_functions::Quat { v: v(x, y, z), s };
    let input = ToiInput {
        proxy_a: make_proxy(&corners(v(500.0, 1.0, 500.0)), 0.0),
        proxy_b: make_proxy(&corners(v(0.25, 0.25, 0.25)), 0.0),
        sweep_a: Sweep { c1: still, c2: still, ..Sweep::default() },
        sweep_b: Sweep {
            c2: v(0.13212362, 0.0008629899, 0.18078247),
            q1: quat(0.016215399, -0.99867374, 0.036283728, -0.03273056),
            q2: quat(0.013788121, -0.99656177, 0.039608307, -0.07145485),
            ..Sweep::default()
        },
        max_fraction: 1.0,
    };
    let output = time_of_impact(&input);
    assert_eq!((output.state, output.fraction), (ToiState::Failed, 0.0), "{output:?}");
    assert!(output.distance > 0.006, "though they touch: {output:?}");
}
