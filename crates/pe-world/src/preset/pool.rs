//! The pool table (@ticket:primordial-engine/m2-pool-table-a-playable-physics-pool-table-vr-a; the user's
//! "create a pool table object to test the physics with"): a 9-ft table at real scale, its 16 balls
//! racked for a break and a cue, as content ([`crate::content::Builder`]) for the home's starter set and any other
//! preset.
//!
//! - **One plain parent, `Pool table`,** holding the table, the balls and the cue, each its own body, as the box
//!   stack holds its boxes. Everything is a dynamic body (the user's ruling): the table weighs about 300 kg
//!   and may sleep, so it stands still under play but a hard enough shove moves it (@coordinator-opus C2).
//! - **The table is one compound body of boxes:** its own shape is the bed, and every cushion, the catch tray, the
//!   apron and the legs are shapes on unnamed-body children (world-model 3.2: a body's shapes include its
//!   descendants without a `Body`). Meshes stay off in presets (config item 8), so pockets are gaps in the cushions
//!   over the bed's edge: a ball whose centre crosses the edge there falls into the tray under the bed, which is
//!   walled and holds every pocketed ball (C7).
//! - **Materials are per body** (`Body.friction`, `Body.restitution`), so the cloth, cushions and rails share one.
//!   Box3D mixes friction by the geometric mean and restitution by the maximum: ball on cloth sqrt(0.05 x 0.8) =
//!   0.2, ball on ball 0.05; every ball contact bounces at the ball's 0.93, against the bed too, so a ball dropped
//!   or jumped onto the slate bounces far higher than on a real table (a per-pair fix needs per-shape materials).
//! - **Every ball is a bullet** (@coordinator-opus C1, after the break spike, pe-physics `examples/pool_break.rs`).
//!   A bullet is swept against the table and the cue, so a ball doesn't tunnel into the table. It isn't swept against
//!   another bullet (the fork's continuous pass skips bullet pairs, as upstream Box3D does), so ball against ball
//!   still rests on the discrete contact. All-bullets still helps a lot: across the spike's 16 break cases (60 and
//!   120 Hz, 4-16 m/s) balls passing through each other fell from up to 15 per case (no bullets) and 6 (the cue ball
//!   alone) to 0-2. Known leftovers at break speed in that run: 2 passes in each of 3 cases (overlaps 10-12 mm), one
//!   ball beyond a cushion (120 Hz, 16 m/s), one sunk into the bed (120 Hz, 8 m/s) and one lost (60 Hz, 16 m/s).
//! - **Deterministic:** every number is a constant or `+ - * /` and `sqrt` of constants.
//! - **Looks (C6):** solids by colour; stripes, until a band can be drawn, are the same colour lightened.

use pe_sim::Transform;

use super::{colour, row};
use crate::components::{Body, Shape, body_kind, shape_kind};
use crate::content::Builder;
use crate::edit::Row;

/// The names the pool table gives its parts.
pub mod names {
    pub const ROOT: &str = "Pool table";
    pub const TABLE: &str = "Table";
    pub const CUE_BALL: &str = "Cue ball";
    pub const BALL_PREFIX: &str = "Ball ";
    pub const CUE: &str = "Cue";
}

/// A ball's radius (57.15 mm across) and mass.
pub const BALL_R: f32 = 0.028_575;
pub const BALL_KG: f32 = 0.17;
/// Half the playing area, between the cushions' noses: 2.54 x 1.27 m, the long axis along x.
pub const HALF_X: f32 = 1.27;
pub const HALF_Z: f32 = 0.635;
/// The bed's top above the floor.
pub const BED_TOP: f32 = 0.80;
/// The corner pocket's gap along each side from the corner, and half the side pocket's gap.
pub const CORNER_GAP: f32 = 0.08;
pub const SIDE_GAP: f32 = 0.065;
/// The cushions' nose height above the bed (0.635 of a ball's diameter) and their half-height.
pub const NOSE: f32 = 0.0363;
const CUSHION_HALF_H: f32 = 0.02;
/// The cushion-and-rail width outward from the nose.
pub const RAIL_W: f32 = 0.15;
/// The catch tray's height above the floor.
const TRAY_Y: f32 = 0.55;
const BED_HALF_H: f32 = 0.025;
const SLATE: f32 = 1600.0;
const WOOD: f32 = 600.0;
/// The gap between racked balls, so none starts in contact.
const RACK_GAP: f64 = 0.0002;
/// The cue: 1.47 m long, about 0.55 kg.
const CUE_R: f32 = 0.012;
const CUE_HALF: f32 = 0.723;
const CUE_DENSITY: f32 = 830.0;

/// The rack, apex first, row by row (8 in the middle, a solid and a stripe in the back corners), as ball numbers.
const RACK: [u32; 15] = [1, 9, 2, 10, 8, 3, 11, 4, 12, 5, 6, 13, 14, 7, 15];

/// Ball colours 1-8 (linear RGB); 9-15 are 1-7's, lightened.
const COLOURS: [[f32; 3]; 8] = [
    [0.95, 0.75, 0.05],
    [0.05, 0.15, 0.7],
    [0.8, 0.05, 0.05],
    [0.35, 0.05, 0.5],
    [0.95, 0.35, 0.02],
    [0.02, 0.45, 0.1],
    [0.4, 0.05, 0.05],
    [0.02, 0.02, 0.02],
];

/// Ball `n`'s colour (1-15).
pub fn ball_colour(n: u32) -> [f32; 3] {
    if n <= 8 { COLOURS[n as usize - 1] } else { COLOURS[n as usize - 9].map(|c| c + (1.0 - c) * 0.45) }
}

/// The table's shapes beyond the bed: each a box's centre in the table body's frame (the bed's centre) and half
/// extents, and its density.
fn table_parts() -> Vec<([f64; 3], [f32; 3], f32)> {
    let mut b = Vec::new();
    let origin_y = BED_TOP - BED_HALF_H;
    let at = |x: f32, y: f32, z: f32| [f64::from(x), f64::from(y - origin_y), f64::from(z)];
    let cy = BED_TOP + NOSE;
    let w = RAIL_W / 2.0;
    // Long cushions, two per side, from the corner gap to the side gap.
    let long_half = (HALF_X - CORNER_GAP - SIDE_GAP) / 2.0;
    let long_cx = SIDE_GAP + long_half;
    for sx in [-1.0, 1.0] {
        for sz in [-1.0, 1.0] {
            b.push((at(sx * long_cx, cy, sz * (HALF_Z + w)), [long_half, CUSHION_HALF_H, w], WOOD));
        }
    }
    // Short cushions, one per end.
    for sx in [-1.0, 1.0] {
        b.push((at(sx * (HALF_X + w), cy, 0.0), [w, CUSHION_HALF_H, HALF_Z - CORNER_GAP], WOOD));
    }
    // The catch tray under the bed, walled by the apron up to the rails' top, so the apron is also every pocket's
    // back: a fast ball through a pocket's gap stops on it and drops into the tray.
    let (ox, oz) = (HALF_X + RAIL_W, HALF_Z + RAIL_W);
    b.push((at(0.0, TRAY_Y, 0.0), [ox, 0.02, oz], WOOD));
    let rail_top = BED_TOP + NOSE + CUSHION_HALF_H;
    let apron_y = (TRAY_Y + rail_top) / 2.0;
    let apron_h = (rail_top - TRAY_Y) / 2.0;
    for sz in [-1.0, 1.0] {
        b.push((at(0.0, apron_y, sz * (oz - 0.02)), [ox, apron_h, 0.02], WOOD));
    }
    for sx in [-1.0, 1.0] {
        b.push((at(sx * (ox - 0.02), apron_y, 0.0), [0.02, apron_h, oz - 0.04], WOOD));
    }
    // Four legs, from the floor to the tray's underside.
    let leg_h = (TRAY_Y - 0.02) / 2.0;
    for sx in [-1.0, 1.0] {
        for sz in [-1.0, 1.0] {
            b.push((at(sx * (HALF_X - 0.1), leg_h, sz * (HALF_Z - 0.1)), [0.06, leg_h, 0.06], WOOD));
        }
    }
    b
}

fn box_shape(half: [f32; 3], density: f32) -> Row {
    row(Shape { kind: shape_kind::BOX, density, size: half, ..Shape::default() })
}

fn table_body() -> Row {
    row(Body {
        kind: body_kind::DYNAMIC,
        friction: 0.8,
        restitution: 0.75,
        linear_damping: 0.1,
        angular_damping: 0.3,
        gravity_scale: 1.0,
        may_sleep: 1,
        grabbable: 1,
        ..Body::default()
    })
}

fn ball_body() -> Row {
    row(Body {
        kind: body_kind::DYNAMIC,
        friction: 0.05,
        restitution: 0.93,
        linear_damping: 0.0,
        angular_damping: 0.05,
        rolling_resistance: 0.01,
        gravity_scale: 1.0,
        bullet: 1,
        may_sleep: 1,
        grabbable: 1,
        ..Body::default()
    })
}

fn ball_density() -> f32 {
    BALL_KG / (4.0 / 3.0 * std::f32::consts::PI * BALL_R * BALL_R * BALL_R)
}

/// The racked balls' centres relative to the table's floor point, apex at the foot spot (+x), in [`RACK`] order.
pub fn rack_positions() -> [[f64; 3]; 15] {
    let d = 2.0 * f64::from(BALL_R) + RACK_GAP;
    let apex = f64::from(HALF_X) / 2.0;
    let y = f64::from(BED_TOP + BALL_R);
    let mut out = [[0.0; 3]; 15];
    let mut i = 0;
    for k in 0..5 {
        for j in 0..=k {
            out[i] = [apex + f64::from(k) * d * 3f64.sqrt() / 2.0, y, (f64::from(j) - f64::from(k) / 2.0) * d];
            i += 1;
        }
    }
    out
}

/// The cue ball's spot: the head spot (-x).
pub fn cue_ball_position() -> [f64; 3] {
    [-f64::from(HALF_X) / 2.0, f64::from(BED_TOP + BALL_R), 0.0]
}

/// Adds the pool table at `at` (its floor point, relative to the content's origin; long axis along x) as one
/// top-level object with `extra` rows on its root (a home's `Starter` row, say), and returns its item index.
pub fn pool_table(b: &mut Builder, at: [f64; 3], extra: &[Row]) -> u32 {
    let mut root = vec![row(Transform::local(at))];
    root.extend_from_slice(extra);
    let top = b.top(&root, names::ROOT);
    let bed_y = f64::from(BED_TOP - BED_HALF_H);
    let table = b.child(
        top,
        &[
            row(Transform::local([0.0, bed_y, 0.0])),
            colour([0.05, 0.35, 0.15]),
            table_body(),
            box_shape([HALF_X, BED_HALF_H, HALF_Z], SLATE),
        ],
        names::TABLE,
    );
    for (k, (c, half, density)) in table_parts().into_iter().enumerate() {
        let wood = if k < 6 { [0.05, 0.3, 0.12] } else { [0.3, 0.16, 0.07] };
        b.child(table, &[row(Transform::local(c)), colour(wood), box_shape(half, density)], &format!("Part {}", k + 1));
    }
    let ball = |n: Option<u32>| {
        let rgb = n.map_or([0.92, 0.9, 0.85], ball_colour);
        vec![
            colour(rgb),
            ball_body(),
            row(Shape {
                kind: shape_kind::SPHERE,
                density: ball_density(),
                size: [BALL_R, 0.0, 0.0],
                ..Shape::default()
            }),
        ]
    };
    let mut cue_ball = vec![row(Transform::local(cue_ball_position()))];
    cue_ball.extend(ball(None));
    b.child(top, &cue_ball, names::CUE_BALL);
    for (n, p) in RACK.iter().zip(rack_positions()) {
        let mut rows = vec![row(Transform::local(p))];
        rows.extend(ball(Some(*n)));
        b.child(top, &rows, &format!("{}{}", names::BALL_PREFIX, n));
    }
    // The cue lies on the floor beside the table, along x (the capsule's axis is its local y, turned a quarter about z).
    let h = std::f32::consts::FRAC_1_SQRT_2;
    let cue_at = [0.0, f64::from(CUE_R), f64::from(HALF_Z + RAIL_W) + 0.3];
    let cue_tf = Transform { rot: [0.0, 0.0, h, h], ..Transform::local(cue_at) };
    b.child(
        top,
        &[
            row(cue_tf),
            colour([0.55, 0.38, 0.2]),
            row(Body {
                kind: body_kind::DYNAMIC,
                friction: 0.4,
                restitution: 0.5,
                linear_damping: 0.1,
                angular_damping: 0.3,
                gravity_scale: 1.0,
                may_sleep: 1,
                grabbable: 1,
                ..Body::default()
            }),
            row(Shape {
                kind: shape_kind::CAPSULE,
                density: CUE_DENSITY,
                size: [CUE_R, CUE_HALF, 0.0],
                ..Shape::default()
            }),
        ],
        names::CUE,
    );
    top
}
