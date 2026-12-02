//! The home courtyard (m6): the model the user accepted for the home domain (m5, with its outer ground a 1 km
//! octagon), as ordinary content (the user's ruling:
//! "authored as a selection of ingame assets and objects so it can be freely modified").
//!
//! `courtyard/` holds what `scripts/home_glb.py` made from the model (`courtyard/model.glb`): one mesh v1 blob
//! (`PEM1`, world-model.md 3.2) per primitive of each of its meshes, and the table of its pieces (`pieces.rs`). The
//! converter copies the model's f32 bytes and does no arithmetic, so the content is the same on every machine.
//!
//! **One `Courtyard` object** (top-level, at the origin, no body) holds the pieces, so My Domain lists and maps the
//! courtyard as one thing; beside it, the [`super::ARRIVAL`] marker. **One object per piece** under it, named as in the model, at the model's place and turn, with one child per part, named after
//! its material (`paving`, `wall`, `coping` ...): the part's `Shape` (a mesh, its blob) and `Appearance` (the material's
//! flat colour). A piece whose parts all collide carries a static `Body`, so its parts are one compound collider. The
//! pond is the one that doesn't: its water surface is drawn and never collides (no `Body` above it), and its basin's
//! walls and floor, which the model lacks and the converter adds (@coordinator-opus with @fable-reviewer), each carry
//! their own static `Body`. Every mesh sits at its body's origin, unturned, as Box3D's mesh needs (3.2).

use pe_sim::Transform;

use super::row;
use crate::components::{Appearance, Body, Shape, shape_kind};
use crate::content::{Builder, Content};

// Generated (scripts/home_glb.py): laid out by the converter, not rustfmt.
#[rustfmt::skip]
#[path = "courtyard/pieces.rs"]
mod pieces;
pub use pieces::{BASIN_FLOOR_Y, MESHES, PIECES};

/// One primitive of a mesh: its material's name and base colour, whether it collides, and its `PEM1` blob.
#[derive(Clone, Copy, Debug)]
pub struct Part {
    pub material: &'static str,
    pub colour: [f32; 4],
    pub collides: bool,
    pub blob: &'static [u8],
}

/// One node of the model: its name, its mesh (an index into [`MESHES`]), its translation and its rotation (`[x, y, z,
/// w]`), in metres and relative to the home's origin.
#[derive(Clone, Copy, Debug)]
pub struct Piece {
    pub name: &'static str,
    pub mesh: usize,
    pub at: [f32; 3],
    pub rot: [f32; 4],
}

impl Piece {
    pub fn parts(&self) -> &'static [Part] {
        MESHES[self.mesh].1
    }
}

/// Where members arrive, relative to the home's origin (the pond's centre): on the court's south path, between the
/// pond's kerb and the south bench, facing the pond. The courtyard's [`super::ARRIVAL`] object stands here.
pub const ARRIVAL_AT: [f64; 3] = [0.0, 0.0, 4.5];

/// The half-width of the court's clear ground, in metres from the origin along x and z ([`on_the_court`]).
pub const COURT_CLEAR: f64 = 5.5;
/// The clear ground's bound on the diagonals: `|x| + |z|` at most this, in metres.
pub const COURT_CLEAR_DIAGONAL: f64 = 9.0;

/// Whether (`x`, `z`), in metres from the origin, is over the court's clear ground: the court floor at y 0, the pond
/// (its basin 0.27 m down) or a grass plot (5 cm up), with no piece standing over it. Clear of the benches (from
/// 6.07 m out), the first terrace's walls (6.93 m) and the stair flights' feet (`|x| + |z|` 11.3 m); outside it the
/// ground is a terrace (its hollow shell below), a flight, or the platform 2.6 m up.
pub fn on_the_court(x: f64, z: f64) -> bool {
    x.abs() <= COURT_CLEAR && z.abs() <= COURT_CLEAR && x.abs() + z.abs() <= COURT_CLEAR_DIAGONAL
}

/// The name of the object holding the pieces.
pub const ROOT: &str = "Courtyard";

/// The courtyard as content (module doc): the [`ROOT`] object with every piece under it, in the model's order, then the
/// [`super::ARRIVAL`] marker.
pub fn courtyard() -> Content {
    let mut b = Builder::default();
    add(&mut b);
    b.finish()
}

/// Adds the courtyard to `b`: its root, each piece under it followed by its parts, and the arrival marker.
pub fn add(b: &mut Builder) {
    let root = b.top(&[row(Transform::local([0.0; 3]))], ROOT);
    for piece in &PIECES {
        let parts = piece.parts();
        let solid = parts.iter().all(|p| p.collides);
        let mut rows = vec![row(Transform::local(piece.at.map(f64::from)).with_rot(piece.rot))];
        if solid {
            rows.push(row(Body::STATIC_DEFAULT));
        }
        let top = b.child(root, &rows, piece.name);
        for part in parts {
            let mesh = b.blob(part.blob);
            let shape =
                Shape { kind: shape_kind::MESH, density: 1.0, size: half_extents(part.blob), mesh, ..Shape::default() };
            let mut rows = vec![
                row(Transform::local([0.0; 3])),
                row(shape),
                row(Appearance { base: part.colour, roughness: 0.9, ..Appearance::default() }),
            ];
            if !solid && part.collides {
                rows.push(row(Body::STATIC_DEFAULT));
            }
            b.child(top, &rows, part.material);
        }
    }
    b.top(&[row(Transform::local(ARRIVAL_AT))], super::ARRIVAL);
}

/// The half extents of a `PEM1` blob's bounding box about its origin: each axis's largest magnitude (3.2's `size`).
/// Exact: an absolute value and a maximum round nothing.
///
/// # Panics
/// If the blob is not a well-formed `PEM1` (the converter's output always is; a test reads every one).
pub fn half_extents(blob: &[u8]) -> [f32; 3] {
    let n = u32::from_le_bytes(blob[4..8].try_into().expect("a PEM1 blob")) as usize;
    let mut half = [0.0f32; 3];
    for v in blob[8..8 + 12 * n].as_chunks::<12>().0 {
        for (k, h) in half.iter_mut().enumerate() {
            let c = f32::from_le_bytes(v[4 * k..4 * k + 4].try_into().expect("four bytes"));
            *h = h.max(c.abs());
        }
    }
    half
}
