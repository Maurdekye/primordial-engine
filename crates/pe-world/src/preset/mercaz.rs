//! The Mercaz: a low-poly city at twilight, 212 m across, lit mostly by its lamps. It ships with the game as one of
//! the worlds the Domains list offers (the user, 2026-12-22: "also add the mercaz to the built in domain list").
//!
//! `mercaz/city.bin` holds the city as `scripts/mercaz_export.py` wrote it from the Blender model the user walked
//! through in VRChat: its materials, meshes (`PEM1` blobs, world-model.md 3.2), pieces and lamps, and where its flights run. Nothing
//! here computes a vertex, so the world is the same on every machine.
//!
//! - **One top-level object a block** ([`city`]): a building with its walls, sidewalk, railings, lamps and trees, or an
//!   open court. So one wrong delete takes a block, not the city (@coordinator-opus). Nothing is protected: the land is
//!   open to whoever may edit, and the world starts fresh each time.
//! - **One object a piece** under it. What is drawn is a child per material, which never collides; what is solid is one
//!   more child, [`SOLID`], which draws nothing: the piece's own triangles in one fixed mesh, without the foliage and the
//!   lamps' flames. Apart, so that how the city is drawn can change without changing what it is to walk on.
//! - **Each lamp's light** is a child of the lamp, so they go together.
//! - **Stairs and ramps are walked as they are:** the flights rise at 45 degrees, in steps of 0.25 m or none, and the
//!   mover takes 0.3 m steps and about 50 degrees (pe-physics `PLAYER`). A test walks them all.

use pe_core::{LineId, MemberKey, Pos};
use pe_sim::Transform;

use super::{Frame, draft_in, row};
use crate::components::{
    BlobRef, Collider, Light, Material, Renderer, RigidBody, Sound, Standard, light_kind, shape_kind, sound_flags,
    sound_gen, sound_kind,
};
use crate::content::{Builder, Content};
use crate::world::{BlobStore, World, perm};

/// The city as exported (module doc).
const CITY: &[u8] = include_bytes!("mercaz/city.bin");

/// The names the preset gives its objects.
pub mod names {
    /// The ground under the whole city, a top-level object: the world is known by it.
    pub const GROUND: &str = "City ground";
    pub const SETTINGS: &str = "World settings";
    pub const AMBIENCE: &str = "Night ambience";
}

/// The name of a piece's collider.
pub const SOLID: &str = "Solid";

/// Where members arrive, as in the VRChat version: the open court at the city's middle, on its paving.
pub const ARRIVAL_AT: [f64; 3] = [8.0, 0.25, 0.0];

/// How far from the city's middle its night bed plays at full level, in metres: the city's corners are 150 m out.
pub const AMBIENCE_RADIUS: f32 = 160.0;

/// How each kind of lamp lights the city: how far it reaches, in metres; its strength, as a part of the power it has in the
/// model; and its colour. A lamp casts no shadow, so its light passes through walls: no farther than the ground and walls
/// it is there for. Strength and colour are fitted to pictures of the VRChat version from the same places, whose light is
/// baked and so softer near a lamp than a point's; no picture shows a room there, so `interior` is judged by eye [I].
fn kind_of(lamp: &str) -> (f32, f32, [f32; 3]) {
    match lamp {
        "street" => (18.0, 1.09, [1.0, 0.51, 0.24]),
        "arch" => (16.0, 0.75, [1.0, 0.44, 0.21]),
        "interior" => (9.0, 0.60, [1.0, 0.53, 0.25]),
        "sukkah" => (8.0, 0.27, [1.0, 0.50, 0.19]),
        _ => (13.0, 0.36, [1.0, 0.68, 0.43]),
    }
}

/// How much of a lantern's own blue glow is left: with all of it the lanterns are drawn nearly white, and the VRChat
/// version's are yellow.
const GLOW_BLUE: f32 = 0.12;

/// A lamp's intensity for the power it has in the model, in Blender's watts: a point's power spread over the sphere.
const PER_WATT: f32 = 1.0 / (4.0 * std::f32::consts::PI);

/// Reads the city's file. It is this build's own, so a bad one is a bug that a test finds.
struct Reader(&'static [u8]);

impl Reader {
    fn take(&mut self, n: usize) -> &'static [u8] {
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        a
    }

    fn u8(&mut self) -> u8 {
        self.take(1)[0]
    }

    fn count(&mut self) -> usize {
        u32::from_le_bytes(self.take(4).try_into().expect("four bytes")) as usize
    }

    fn f32s<const N: usize>(&mut self) -> [f32; N] {
        std::array::from_fn(|_| f32::from_le_bytes(self.take(4).try_into().expect("four bytes")))
    }

    fn text(&mut self) -> &'static str {
        let n = usize::from(self.u8());
        std::str::from_utf8(self.take(n)).expect("a name")
    }
}

/// A material as the model has it.
struct Paint {
    name: &'static str,
    look: Standard,
}

/// One material of a mesh, drawn.
struct Part {
    material: usize,
    blob: &'static [u8],
}

/// A piece's mesh.
struct Mesh {
    /// Its collider's blob; empty for one with nothing solid.
    solid: &'static [u8],
    parts: Vec<Part>,
}

/// A piece, or a child of one: where it stands in its parent, and its turn (`[x, y, z, w]`).
struct Placed {
    at: [f64; 3],
    rot: [f32; 4],
}

impl Placed {
    fn read(r: &mut Reader) -> Placed {
        Placed { at: r.f32s::<3>().map(f64::from), rot: r.f32s() }
    }

    fn row(&self) -> crate::edit::Row {
        row(Transform::local(self.at).with_rot(self.rot))
    }
}

/// A lamp of the model: the piece its light belongs to, what kind of lamp it is, and its light and place there.
struct Lamp {
    piece: usize,
    kind: &'static str,
    at: [f64; 3],
    light: Light,
}

/// The city's file, read.
struct City {
    materials: Vec<Paint>,
    meshes: Vec<Mesh>,
    /// Each block's name and place.
    blocks: Vec<(&'static str, [f64; 3])>,
    /// Each piece's block, name, mesh and place in its block.
    pieces: Vec<(usize, &'static str, usize, Placed)>,
    lamps: Vec<Lamp>,
    flights: Vec<Flight>,
}

/// A stair or ramp of the city, for tests that walk it: its name, and its foot and top on its middle line, in metres from
/// the origin.
#[derive(Clone, Copy, Debug)]
pub struct Flight {
    pub name: &'static str,
    pub foot: [f64; 3],
    pub top: [f64; 3],
}

impl City {
    fn read() -> City {
        let mut r = Reader(CITY);
        assert_eq!(r.take(8), b"PECITY1\0", "city.bin");
        let materials = (0..r.count())
            .map(|_| {
                let name = r.text();
                let [x, y, z] = r.f32s();
                let [red, green, blue] = r.f32s();
                let emissive = [red, green, blue * GLOW_BLUE];
                let [roughness] = r.f32s();
                Paint { name, look: Standard { color: [x, y, z, 1.0], emissive, roughness, ..Standard::default() } }
            })
            .collect();
        let blob = |r: &mut Reader| {
            let n = r.count();
            r.take(n)
        };
        let part = |r: &mut Reader| Part { material: usize::from(r.u8()), blob: blob(r) };
        let meshes = (0..r.count())
            .map(|_| Mesh { solid: blob(&mut r), parts: (0..r.count()).map(|_| part(&mut r)).collect() })
            .collect();
        let blocks = (0..r.count()).map(|_| (r.text(), r.f32s().map(f64::from))).collect();
        let pieces = (0..r.count()).map(|_| (usize::from(r.u8()), r.text(), r.count(), Placed::read(&mut r))).collect();
        let lamps = (0..r.count())
            .map(|_| {
                let (kind, piece, at) = (r.text(), r.count(), r.f32s().map(f64::from));
                // The model's own colour is for Blender's light.
                let ([_, _, _], [watts]) = (r.f32s(), r.f32s());
                let (range, strength, color) = kind_of(kind);
                let intensity = watts * PER_WATT * strength;
                let light = Light { kind: light_kind::POINT, intensity, range, color, ..Light::default() };
                Lamp { piece, kind, at, light }
            })
            .collect();
        let flights = (0..r.count())
            .map(|_| Flight { name: r.text(), foot: r.f32s().map(f64::from), top: r.f32s().map(f64::from) })
            .collect();
        assert!(r.0.is_empty(), "city.bin has more in it");
        City { materials, meshes, blocks, pieces, lamps, flights }
    }
}

/// The city's stairs and ramps ([`Flight`]).
pub fn flights() -> Vec<Flight> {
    City::read().flights
}

/// Where the lamp of each of the city's rooms hangs, in metres from the origin, for tests that go in.
pub fn room_lamps() -> Vec<[f64; 3]> {
    let c = City::read();
    let rooms = c.lamps.iter().filter(|l| l.kind == "interior");
    rooms
        .map(|l| {
            let (block, _, _, piece) = &c.pieces[l.piece];
            // A room's lamp hangs from an unturned piece.
            std::array::from_fn(|k| c.blocks[*block].1[k] + piece.at[k] + l.at[k])
        })
        .collect()
}

/// The city as content: a top-level object for the ground and for each block (module doc), then the
/// [`super::ARRIVAL`] marker and the night's [`names::AMBIENCE`].
pub fn city() -> Content {
    let c = City::read();
    let mut b = Builder::default();
    for (k, (name, at)) in c.blocks.iter().enumerate() {
        let block = b.top(&[row(Transform::local(*at))], name);
        for (i, (_, name, mesh, placed)) in c.pieces.iter().enumerate().filter(|(_, p)| p.0 == k) {
            let mesh = &c.meshes[*mesh];
            let piece = b.child(block, &[placed.row()], name);
            if !mesh.solid.is_empty() {
                let (mesh, size) = stored(&mut b, mesh.solid);
                let solid = Collider { kind: shape_kind::MESH, size, mesh, ..Collider::default() };
                let rows = [row(Transform::local([0.0; 3])), row(RigidBody::STATIC_DEFAULT), row(solid)];
                b.child(piece, &rows, SOLID);
            }
            for part in &mesh.parts {
                let (paint, (mesh, size)) = (&c.materials[part.material], stored(&mut b, part.blob));
                let drawn = Renderer { mesh, size, ..Renderer::default() };
                let rows = [row(Transform::local([0.0; 3])), row(drawn), row(Material::default()), row(paint.look)];
                b.child(piece, &rows, paint.name);
            }
            for l in c.lamps.iter().filter(|l| l.piece == i) {
                b.child(piece, &[row(Transform::local(l.at)), row(l.light)], "Light");
            }
        }
    }
    b.top(&[row(Transform::local(ARRIVAL_AT))], super::ARRIVAL);
    b.top(&[row(Transform::local([0.0; 3])), row(night_sound())], names::AMBIENCE);
    b.finish()
}

/// The mesh `blob`, which goes into `b`, and half its extents.
fn stored(b: &mut Builder, blob: &[u8]) -> (BlobRef, [f32; 3]) {
    (b.blob(blob), super::courtyard::half_extents(blob))
}

/// The night's bed: the home's generator ([`super::courtyard::dawn_sound`]) with its birds off, so a breeze and faint
/// crickets. The city's own sounds (cicadas, grasshoppers) have no generator here yet.
fn night_sound() -> Sound {
    Sound {
        kind: sound_kind::GENERATOR,
        generator: sound_gen::DAWN_V8,
        flags: sound_flags::ENABLED,
        seed: 0,
        gain: 1.0,
        radius: AMBIENCE_RADIUS,
        params: [0.5, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        asset: BlobRef::NONE,
    }
}

/// The world on line `line`, the road's surface at `origin`: its `World settings` root, then [`city`]. Each member gets a
/// player body. Deterministic: the same arguments give the same world and root on every machine. `seed` only seeds the
/// ids' chain.
///
/// # Panics
/// As [`super::plane_on`]: if a part of the city is refused (a bug here; a test places it all), if `origin` is
/// so near the edge of the position range that the city doesn't fit, or if `line` is the origin.
pub fn mercaz_on(line: LineId, seed: u64, blobs: BlobStore, origin: Pos) -> World {
    assert_ne!(line, LineId::origin(), "an M1 world is never on the origin's line");
    let mut w = World::new(seed, blobs.clone());
    w.set_origin(origin);
    w.m1_marker = Some(super::m1_line());
    w.line = line;
    w.set_blob_shapes(true);
    crate::components::register_player(&mut w.store);
    crate::components::register_limits(&mut w.store);
    // Who may join by address (M2), beside the limits: LAN and VPN until an admin changes it.
    crate::components::register_access(&mut w.store);
    let mut settings = Builder::default();
    let limits = crate::components::Limits { max_shapes: crate::edit::MAX_SHAPES as u32 };
    let access = crate::components::Access::default();
    settings.top(&[row(Transform::local([0.0; 3])), row(limits), row(access)], names::SETTINGS);
    w.set_member(MemberKey::LOGIC, perm::EDIT);
    // The settings are one edit, so the city's come after it on the chain.
    for (seq, content) in (0..).zip([settings.finish(), city()]) {
        let d = crate::apply::Draft { seq, ..draft_in("pe.m1.mercaz.chain", line, seed) };
        let placed = content.place(&mut w, Frame(0), origin, &d);
        assert!(placed.whole(), "a part of the city was refused: {placed:?}");
    }
    w.set_member(MemberKey::LOGIC, 0);
    w
}
