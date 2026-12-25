//! The home courtyard (m8): the model the user accepted for the home domain (m5, with its outer ground a 1 km
//! octagon in m6, and a third terrace ring in m8), as ordinary content (the user's ruling:
//! "authored as a selection of ingame assets and objects so it can be freely modified").
//!
//! `courtyard/` holds what `scripts/home_glb.py` made from the model (`courtyard/model.glb`): one mesh v1 blob
//! (`PEM1`, world-model.md 3.2) per primitive of each of its meshes, and the table of its pieces (`pieces.rs`). The
//! converter copies the model's f32 bytes and does no arithmetic, so the content is the same on every machine.
//!
//! **One `Courtyard` object** (top-level, at the origin, no body) holds the pieces, so My Domain lists and maps the
//! courtyard as one thing; beside it, the [`super::ARRIVAL`] marker. **One object per piece** under it, named as in the model, at the model's place and turn, with one child per part, named after
//! its material (`paving`, `wall`, `coping` ...): the part's `Collider` and `Renderer` (a mesh, its blob) and `Standard` (the material's
//! flat colour). A piece whose parts all collide carries a static `Body`, so its parts are one compound collider. The
//! pond is the one that doesn't: its water surface is drawn and never collides (no `Body` above it), and its basin's
//! walls and floor, which the model lacks and the converter adds (@coordinator-opus with @fable-reviewer), each carry
//! their own static `Body`. Every mesh sits at its body's origin, unturned, as Box3D's mesh needs (3.2).

use pe_sim::Transform;

use super::row;
use crate::components::{
    BlobRef, Collider, Material, Renderer, RigidBody, Sound, Standard, shape_kind, sound_flags, sound_gen, sound_kind,
};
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

/// The court floor's height, in metres from the home's origin. The origin is the surrounding platform's top, straight
/// above the pond's centre (m6 rebased, 2026-12-03, the user's rulings: "the y height of the origin be at the level of
/// the surrounding plane rather than the pool", and the source model has the same basis). Three terrace rings (m8,
/// 2026-12-04) rise [`RING_RISE`] each from the court to the platform, so the court lies 3.9 m below the origin, the
/// first terrace 2.6 m and the second 1.3 m below, and the third is level with the platform. Every court-level piece
/// of the model (the pond, the court floor) stands at this height, as its f32.
pub const COURT_FLOOR_Y: f64 = -3.9;

/// How far each terrace ring rises above the one inside it (the first above the court), in metres.
pub const RING_RISE: f64 = 1.3;

/// How far pe-app's home lowers a courtyard placed before the origin moved (v0.2.0, m6 before 2026-12-03), once:
/// the height of its platform above its court, two rings, as every such courtyard was made. A constant, not read from
/// the content, so an owner's removed ring pieces can't change it (@engine-architect's L1) and a home lowered by it
/// never has its court at the origin again (@neon-reviewer's 1).
pub const V0_2_0_TOP: f64 = 2.0 * RING_RISE;

/// Where members arrive, relative to the home's origin: on the court's south path (on the court floor, below the
/// origin by [`COURT_FLOOR_Y`]), between the pond's kerb and the south bench, facing the pond. The courtyard's
/// [`super::ARRIVAL`] object stands here.
pub const ARRIVAL_AT: [f64; 3] = [0.0, COURT_FLOOR_Y, 4.5];

/// The half-width of the court's clear ground, in metres from the origin along x and z ([`on_the_court`]).
pub const COURT_CLEAR: f64 = 5.5;
/// The clear ground's bound on the diagonals: `|x| + |z|` at most this, in metres.
pub const COURT_CLEAR_DIAGONAL: f64 = 9.0;

/// Whether (`x`, `z`), in metres from the origin, is over the court's clear ground: the court floor
/// ([`COURT_FLOOR_Y`]), the pond (its basin 0.27 m below the court) or a grass plot (5 cm up), with no piece standing
/// over it. Clear of the benches (from 6.07 m out), the first terrace's walls (6.93 m) and the stair flights' feet
/// (`|x| + |z|` 11.3 m); outside it the ground is a terrace (its hollow shell below), a flight, or the platform at the
/// origin's height, 3.9 m above the court.
pub fn on_the_court(x: f64, z: f64) -> bool {
    x.abs() <= COURT_CLEAR && z.abs() <= COURT_CLEAR && x.abs() + z.abs() <= COURT_CLEAR_DIAGONAL
}

/// Each part blob of a mesh the model uses at one level only, with that level's height in the model (its pieces'
/// `at` y): where an object with that shape stands says where the court is. A part sits at its piece's origin, so the
/// object's height is its piece's. Meshes used at more than one level (the benches, the stair flights) and any blob
/// shared between meshes are left out.
fn levels() -> &'static std::collections::BTreeMap<[u8; 32], f64> {
    static LEVELS: std::sync::LazyLock<std::collections::BTreeMap<[u8; 32], f64>> =
        std::sync::LazyLock::new(measure_levels);
    &LEVELS
}

/// Whether an object with these rows is one of the courtyard's pieces that [`court_y`] reads.
pub fn is_piece(rows: &[(pe_sim::ComponentId, Vec<u8>)]) -> bool {
    use pe_sim::Component;
    let row = rows.iter().find(|r| r.0 == Collider::ID);
    let shape = row.and_then(|r| bytemuck::try_pod_read_unaligned::<Collider>(&r.1).ok());
    shape.is_some_and(|s| s.kind == shape_kind::MESH && levels().contains_key(&s.mesh.hash))
}

fn measure_levels() -> std::collections::BTreeMap<[u8; 32], f64> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut levels = BTreeMap::new();
    let mut shared = BTreeSet::new();
    for (m, (_, parts)) in MESHES.iter().enumerate() {
        let ys: BTreeSet<u32> = PIECES.iter().filter(|p| p.mesh == m).map(|p| p.at[1].to_bits()).collect();
        for part in *parts {
            let hash = crate::components::BlobRef::of(part.blob).hash;
            match ys.iter().next() {
                Some(&y) if ys.len() == 1 && levels.insert(hash, f64::from(f32::from_bits(y))).is_none() => {}
                _ => {
                    shared.insert(hash);
                }
            }
        }
    }
    levels.retain(|h, _| !shared.contains(h));
    levels
}

/// The court floor's height and the top ring's from the courtyard objects found at `found` (each a shape's mesh blob
/// hash and its object's height from the origin), in metres from the origin. Each object says the court is where it
/// stands less its level in the model, plus [`COURT_FLOOR_Y`]; the height most of them agree on, to the centimetre,
/// counts (the lower on a tie), so a stray copied piece or one its owner moved doesn't decide, and the order they are
/// found in doesn't matter. The top is the highest level of the objects that agree on that court: the platform's
/// height in a courtyard with all its rings (three now; two in one placed before m8, 2026-12-04).
fn court_of(found: impl Iterator<Item = ([u8; 32], f64)>) -> Option<(f64, f64)> {
    let levels = levels();
    let cm = |y: f64| (y * 100.0).round() as i64;
    let mut votes = std::collections::BTreeMap::<i64, u32>::new();
    let mut seen = Vec::new();
    for (hash, y) in found {
        if let Some(level) = levels.get(&hash) {
            *votes.entry(cm(y - level + COURT_FLOOR_Y)).or_default() += 1;
            seen.push((cm(y - level + COURT_FLOOR_Y), cm(level - COURT_FLOOR_Y)));
        }
    }
    let most = *votes.values().max()?;
    let court = votes.into_iter().find(|&(_, n)| n == most)?.0;
    let rise = seen.iter().filter(|&&(c, _)| c == court).map(|&(_, r)| r).max()?;
    Some((court as f64 / 100.0, (court + rise) as f64 / 100.0))
}

/// The court floor's height in `content`, in metres from its origin, read from the content itself: from where its
/// courtyard pieces stand ([`court_of`]: each matched by its mesh's bytes, so renaming or moving the courtyard, or
/// removing some of its pieces, doesn't hide it), through every parent's transform. `None` without any. A new
/// courtyard has it at [`COURT_FLOOR_Y`]; one made before the origin moved (m6 rebased, 2026-12-03) at 0, which is how
/// pe-app's home knows to lower an older save whatever its settings file says (@engine-architect's M1 and Low A).
pub fn court_y(content: &Content) -> Option<f64> {
    survey(content).map(|(court, _)| court)
}

/// The top ring's height in `content`, in metres from its origin: the highest level of the courtyard pieces that
/// agree on its court ([`court_y`]), the platform's height while its rings stand. A new courtyard has it at the
/// origin; one placed before the origin moved [`RING_RISE`] above its court for each of its rings (two then, so
/// [`V0_2_0_TOP`]). It follows what the owner did: with a ring's pieces removed it reads lower. `None` without any.
pub fn top_y(content: &Content) -> Option<f64> {
    survey(content).map(|(_, top)| top)
}

/// [`court_of`] on `content`'s objects, through every parent's transform.
fn survey(content: &Content) -> Option<(f64, f64)> {
    use pe_core::ObjectId;
    use pe_sim::{Component, ComponentId, SimStore};
    let mut store = SimStore::new(std::sync::Arc::new(crate::components::engine_registry()), 0);
    let id = |i: usize| ObjectId::from_u128(i as u128 + 1);
    for i in 0..content.items.len() {
        store.create(id(i)).ok()?;
    }
    for (i, it) in content.items.iter().enumerate() {
        if let Some(p) = it.parent {
            store.set_parent(id(i), Some(id(p as usize)), None).ok()?;
        }
        if let Some((_, t)) = it.rows.iter().find(|(c, _)| *c == ComponentId::TRANSFORM) {
            // A place the store refuses (a crafted file's) is that object's fault alone: it is left out below.
            let _ = store.insert_raw(ComponentId::TRANSFORM, id(i), t);
        }
    }
    let found = content.items.iter().enumerate().filter_map(|(i, it)| {
        let (_, b) = it.rows.iter().find(|(c, _)| *c == Renderer::ID)?;
        let s = bytemuck::try_pod_read_unaligned::<Renderer>(b).ok()?;
        let at = store.world_transform(id(i))?.pos;
        Some((s.mesh.hash, (at - pe_core::Pos::ORIGIN).0[1]))
    });
    court_of(found)
}

impl crate::World {
    /// The court floor's height in this world, in metres from its origin: [`court_y`]'s rule, on its objects as they
    /// stand. `None` without any courtyard piece.
    pub fn court_y(&self) -> Option<f64> {
        let found = self
            .store
            // In a part: never, since it is for a world being made.
            .iter::<Renderer>()
            .filter_map(|(id, s)| Some((s.mesh.hash, (self.store.world_transform(id)?.pos - self.origin).0[1])));
        court_of(found).map(|(court, _)| court)
    }
}

impl crate::WorldSnapshot {
    /// [`crate::World::court_y`] of the world this snapshot shows.
    pub fn court_y(&self) -> Option<f64> {
        self.world.court_y()
    }
}

/// The name of the object holding the pieces.
pub const ROOT: &str = "Courtyard";

/// The name of the home's ambient sound object ([`dawn_ambience`]).
pub const AMBIENCE: &str = "Dawn ambience";

/// How far from the ambience object its bed plays at full level, in metres (the coordinator, 2026-12-08): from the
/// court's centre it covers every ring (the third's outer edge lies 18.2 m out across its flats, 19.7 m at its corners,
/// 3.9 m up), and fades to silence by 1.5 times it, 36 m, out on the platform.
pub const AMBIENCE_RADIUS: f32 = 24.0;

/// The home's ambience as a `Sound` row (world-model.md 3.2; the home ambience item): the built-in dawn generator at
/// its reference mix and level, enabled, unpositioned (a bed heard near the object), seed 0, over [`AMBIENCE_RADIUS`].
pub fn dawn_sound() -> Sound {
    Sound {
        kind: sound_kind::GENERATOR,
        generator: sound_gen::DAWN_V8,
        flags: sound_flags::ENABLED,
        seed: 0,
        gain: 1.0,
        radius: AMBIENCE_RADIUS,
        params: [1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        asset: BlobRef::NONE,
    }
}

/// The home's ambience as content: one top-level object named [`AMBIENCE`] at the court's centre on its floor, `(0,
/// court_y, 0)` from the origin, holding [`dawn_sound`]. It draws nothing (no `Renderer`: invisible by
/// default, the user's ruling 2026-12-03) and is found through the inspector. A new courtyard brings it; pe-app's
/// home adds it, once, to a home it lowers (an older one has no ambience), at that home's court.
pub fn dawn_ambience(court_y: f64) -> Content {
    let mut b = Builder::default();
    add_ambience(&mut b, court_y);
    b.finish()
}

fn add_ambience(b: &mut Builder, court_y: f64) {
    b.top(&[row(Transform::local([0.0, court_y, 0.0])), row(dawn_sound())], AMBIENCE);
}

/// The courtyard as content (module doc): the [`ROOT`] object with every piece under it, in the model's order, then the
/// [`super::ARRIVAL`] marker and the [`dawn_ambience`] at the court's centre.
pub fn courtyard() -> Content {
    let mut b = Builder::default();
    add(&mut b);
    b.finish()
}

/// Adds the courtyard to `b`: its root, each piece under it followed by its parts, the arrival marker and the
/// [`dawn_ambience`].
pub fn add(b: &mut Builder) {
    add_pieces(b, |_| true, 0.0);
    add_ambience(b, COURT_FLOOR_Y);
}

/// Whether a piece of the model belongs to its third terrace ring (m8, 2026-12-04): that ring's terrace, plots,
/// benches and stair flights.
pub fn third_ring(piece: &Piece) -> bool {
    piece.name.starts_with("terrace3") || piece.name.contains("_t3_")
}

/// The courtyard as a home given it by v0.2.0 holds it (m6 before the origin moved, 2026-12-03), for tests of pe-app's
/// one-time lowering: the court floor at the origin and two terrace rings, so the platform 2.6 m up. Made from
/// today's pieces, which are m6's lowered 1.3 m with a third ring added: the third ring's pieces are left out and the
/// rest raised by the court's depth ([`COURT_FLOOR_Y`]), the arrival marker with them. The outer ground is left out
/// too: v0.2.0's mesh for it (a narrower hole) isn't shipped any more, so it is no piece the court is read from. No
/// ambience: v0.2.0 had none.
pub fn v0_2_0_courtyard() -> Content {
    let mut b = Builder::default();
    add_pieces(&mut b, |p| !third_ring(p) && p.name != "ground_outer", -COURT_FLOOR_Y);
    b.finish()
}

/// [`v0_2_0_courtyard`] as an owner could leave it after removing both its rings: only the pieces on the court's level
/// (the pond, the court floor), so its court and its top read the same height, the origin. For tests of pe-app's
/// one-time lowering (@neon-reviewer's 1).
pub fn v0_2_0_court_only() -> Content {
    let mut b = Builder::default();
    let court_level = |p: &Piece| (f64::from(p.at[1]) - COURT_FLOOR_Y).abs() < 1e-3;
    add_pieces(&mut b, |p| !third_ring(p) && p.name != "ground_outer" && court_level(p), -COURT_FLOOR_Y);
    b.finish()
}

/// [`add`] for the pieces `keep` keeps, each and the arrival marker raised by `dy` metres.
fn add_pieces(b: &mut Builder, keep: impl Fn(&Piece) -> bool, dy: f64) {
    // Unraised, a height keeps its bits (-0.0 + 0.0 would be +0.0).
    let up = |at: [f64; 3]| if dy == 0.0 { at } else { [at[0], at[1] + dy, at[2]] };
    let root = b.top(&[row(Transform::local([0.0; 3]))], ROOT);
    for piece in PIECES.iter().filter(|p| keep(p)) {
        let parts = piece.parts();
        let solid = parts.iter().all(|p| p.collides);
        let mut rows = vec![row(Transform::local(up(piece.at.map(f64::from))).with_rot(piece.rot))];
        if solid {
            rows.push(row(RigidBody::STATIC_DEFAULT));
        }
        let top = b.child(root, &rows, piece.name);
        for part in parts {
            let mesh = b.blob(part.blob);
            let size = half_extents(part.blob);
            let mut rows = vec![
                row(Transform::local([0.0; 3])),
                row(Collider { kind: shape_kind::MESH, size, mesh, ..Collider::default() }),
                row(Renderer { mesh, size, ..Renderer::default() }),
                row(Material::default()),
                row(Standard { color: part.colour, roughness: 0.9, ..Standard::default() }),
            ];
            if !solid && part.collides {
                rows.push(row(RigidBody::STATIC_DEFAULT));
            }
            b.child(top, &rows, part.material);
        }
    }
    b.top(&[row(Transform::local(up(ARRIVAL_AT)))], super::ARRIVAL);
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
