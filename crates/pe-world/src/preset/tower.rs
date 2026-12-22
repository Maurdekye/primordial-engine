//! The tower-and-cannon game's world (the user's second test world, 2026-11-28): a lobby, a small static base platform
//! over the void with a tower of dynamic pieces on it, and a cannon deck 12 m away. The game itself is world logic
//! (scripts); this module builds only the scene and the towers' layouts.
//!
//! - **The lobby** is a static floor around the spawn row (`m1_session`'s slots, x 0..9 m, z 1.5 m), with a start
//!   button and one pedestal per tower, the lobby's picker panel. Each pedestal has a lamp above it, and the arena has a
//!   result lamp over the base, for the scripts to light (v1 shows results by light colour).
//! - **The base platform** is barely larger than the towers ([`BASE_HALF`]), its top at the origin's height, and
//!   nothing is under it: a player who falls off drops into the void and the replica puts them back at the spawn row
//!   (pe-replica's `VOID_DEPTH`, 30 m).
//! - **The towers** ([`Kind`]): a jenga stack, scaffolding (platforms on corner beams) and a crate pyramid. Every
//!   piece a player may stand on weighs at least the mover's `heavy_mass` (40 kg, pe-physics `PLAYER`), or the player
//!   shoves it instead of standing on it. The base starts empty: all three towers, and a cannonball, are templates
//!   in a parked template folder ([`crate::templates`]), and each round's world logic copies its tower onto the base.
//!
//! **Deterministic on every machine:** the layout is constants and `+ - * /` on f64, no trigonometry.

use pe_core::Offset;
use pe_sim::Transform;

use super::course::Create;
use super::{colour, name, row, static_box};
use crate::components::{BlobRef, Body, Light, Shape, body_kind, light_kind, shape_kind};
use crate::edit::{Op, Row, Target};
use crate::world::BlobStore;

/// The names of the world's objects. The tower pieces themselves are unnamed.
pub mod names {
    pub const ROOT: &str = "Tower game";
    pub const LOBBY: &str = "Lobby";
    pub const LOBBY_LAMP: &str = "Lobby lamp";
    pub const START: &str = "Start button";
    /// The start button's cap, the part a hand presses.
    pub const START_CAP: &str = "Start cap";
    /// The picker's pedestals are named this followed by the tower's [`super::Kind::name`]; each has a child lamp,
    /// [`PEDESTAL_LAMP`].
    pub const PEDESTAL_PREFIX: &str = "Pedestal: ";
    pub const PEDESTAL_LAMP: &str = "Pedestal lamp";
    pub const BASE: &str = "Base platform";
    pub const RESULT_LAMP: &str = "Result lamp";
    pub const ARENA_LAMP: &str = "Arena lamp";
    pub const DECK: &str = "Cannon deck";
    pub const CANNON: &str = "Cannon";
    /// The tower standing on the base: a plain frame at the base's top centre over its pieces.
    pub const TOWER: &str = "Tower";
    pub const TEMPLATES: &str = crate::templates::FOLDER;
    /// The cannonball template, in the folder after the three towers.
    pub const CANNONBALL: &str = "Cannonball";
    /// The root that carries the world's `Limits` row (7.1).
    pub const SETTINGS: &str = "World settings";
}

/// The tower presets (the user's, 2026-11-28: "a jenga like organization, a series of platforms on corner beams
/// like scaffolding, etc.").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Jenga,
    Scaffold,
    Pyramid,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Jenga, Kind::Scaffold, Kind::Pyramid];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Jenga => "Jenga",
            Kind::Scaffold => "Scaffolding",
            Kind::Pyramid => "Crate pyramid",
        }
    }

    /// The pedestal's colour, and the tower pieces' colour.
    pub fn rgb(self) -> [f32; 3] {
        match self {
            Kind::Jenga => [0.86, 0.68, 0.42],
            Kind::Scaffold => [0.55, 0.58, 0.62],
            Kind::Pyramid => [0.62, 0.42, 0.22],
        }
    }
}

/// The base platform's centre, relative to the origin: its top is at the origin's height, 12 m ahead (-z) of the
/// lobby's front edge.
pub const BASE_AT: [f64; 3] = [0.0, -0.5, -14.0];
/// The base's half extents, m: 2.1 m square, 0.1 m wider than the towers (each 2.0 m square).
pub const BASE_HALF: [f32; 3] = [1.05, 0.5, 1.05];
/// The cannon deck's centre: 12 m past the base, its top 1 m above the base's top, so the cannon looks down on the
/// tower's middle.
pub const DECK_AT: [f64; 3] = [0.0, 0.5, -26.0];
pub const DECK_HALF: [f32; 3] = [1.5, 0.5, 1.5];
/// The lobby floor's centre and half extents: x -2.5..10.5 m, z -2..6 m, its top at the origin's height; the spawn
/// row (x 0..9 m at z 1.5 m) is on it.
pub const LOBBY_AT: [f64; 3] = [4.0, -0.25, 2.0];
pub const LOBBY_HALF: [f32; 3] = [6.5, 0.25, 4.0];
/// The start button's pedestal centre and the picker's pedestals' x positions, all along the lobby's front edge
/// (z -1 m), facing the arena.
pub const START_AT: [f64; 3] = [-1.0, 0.5, -1.0];
pub const PEDESTAL_X: [f64; 3] = [2.5, 4.0, 5.5];
const PEDESTAL_Z: f64 = -1.0;
const PEDESTAL_HALF: [f32; 3] = [0.3, 0.45, 0.3];
/// The template folder's place, 50 m under the origin (below the void, where nothing is ever live).
pub const TEMPLATES_DEPTH: f64 = 50.0;

/// The jenga blocks' wood, kg/m³: light, so a block as wide as the base still weighs what a cannonball can knock out.
pub const JENGA_WOOD: f32 = 216.0;
/// The scaffolding's floors, kg/m³: light for the same reason.
pub const FLOOR_WOOD: f32 = 294.0;
/// The scaffolding's beams, kg/m³ (steel tube, as a solid box a little lighter than steel).
pub const BEAM: f32 = 2400.0;
/// The crates, kg/m³ (filled crates).
pub const CRATE: f32 = 400.0;
/// The cannonball: radius, m, and density, kg/m³ (cast iron), about 99 kg.
pub const BALL_R: f32 = 0.15;
pub const IRON: f32 = 7000.0;
/// The darker shade's factor on the tower's colour.
const DARK: f32 = 0.7;
/// Tower friction: wood on wood.
pub const TOWER_FRICTION: f32 = 0.7;

/// One tower piece: a dynamic box, its centre relative to the base's top centre, axis-aligned.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Piece {
    pub at: [f64; 3],
    pub half: [f32; 3],
    pub density: f32,
    /// Drawn in the darker of the tower's two shades, so neighbouring pieces read apart.
    pub dark: bool,
}

impl Piece {
    /// The piece's mass, kg.
    pub fn mass(&self) -> f32 {
        8.0 * self.half[0] * self.half[1] * self.half[2] * self.density
    }
}

/// Jenga: 9 layers of 3 blocks 2.0 m × 0.2 m × 2/3 m (58 kg each), each layer turned 90° from the
/// one below. 1.8 m tall, 2.0 m square, so it spans the base (the user's "barely large enough to house the physics
/// tower itself"; the 12-21 test found the 1.2 m tower left bare base around it).
pub const JENGA_LAYERS: usize = 9;
/// Scaffolding: 4 storeys, each 4 corner beams 0.15 m square and 0.9 m tall (49 kg) under a floor 2.0 m square and
/// 0.1 m thick (118 kg). 4 m tall, and as wide as the jenga and the pyramid.
pub const SCAFFOLD_STOREYS: usize = 4;
/// The crate pyramid: 0.5 m crates (50 kg), 4 × 4, then 3 × 3 and 2 × 2 on the joints, so its top seats 4 like the
/// others. 1.5 m tall, 2.0 m square.
pub const CRATE_HALF: f32 = 0.25;

/// A tower's pieces, bottom first. Each rests on the one below with no gap and no overlap, so the tower starts at
/// rest.
pub fn pieces(kind: Kind) -> Vec<Piece> {
    let mut out = Vec::new();
    match kind {
        Kind::Jenga => {
            let (long, tall, wide) = (1.0f32, 0.1f32, 1.0f32 / 3.0);
            for layer in 0..JENGA_LAYERS {
                let y = f64::from(tall) * (2 * layer + 1) as f64;
                for k in 0..3 {
                    let off = f64::from(wide) * 2.0 * (k as f64 - 1.0);
                    let (at, half) = if layer % 2 == 0 {
                        ([0.0, y, off], [long, tall, wide])
                    } else {
                        ([off, y, 0.0], [wide, tall, long])
                    };
                    out.push(Piece { at, half, density: JENGA_WOOD, dark: (layer * 3 + k) % 2 == 1 });
                }
            }
        }
        Kind::Scaffold => {
            let (beam, post, floor, slab) = (0.075f32, 0.45f32, 1.0f32, 0.05f32);
            let corner = f64::from(floor - beam);
            let storey = 2.0 * (f64::from(post) + f64::from(slab));
            for s in 0..SCAFFOLD_STOREYS {
                let y0 = storey * s as f64;
                for (sx, sz) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                    out.push(Piece {
                        at: [sx * corner, y0 + f64::from(post), sz * corner],
                        half: [beam, post, beam],
                        density: BEAM,
                        dark: true,
                    });
                }
                out.push(Piece {
                    at: [0.0, y0 + 2.0 * f64::from(post) + f64::from(slab), 0.0],
                    half: [floor, slab, floor],
                    density: FLOOR_WOOD,
                    dark: false,
                });
            }
        }
        Kind::Pyramid => {
            let c = f64::from(CRATE_HALF);
            for (level, n) in [4usize, 3, 2].into_iter().enumerate() {
                let y = c * (2 * level + 1) as f64;
                let start = -c * (n as f64 - 1.0);
                for i in 0..n {
                    for j in 0..n {
                        out.push(Piece {
                            at: [start + 2.0 * c * i as f64, y, start + 2.0 * c * j as f64],
                            half: [CRATE_HALF; 3],
                            density: CRATE,
                            dark: (level + i + j) % 2 == 1,
                        });
                    }
                }
            }
        }
    }
    out
}

/// A tower's height above the base's top, m: where a tower player stands.
pub fn height(kind: Kind) -> f64 {
    pieces(kind).iter().map(|p| p.at[1] + f64::from(p.half[1])).fold(0.0, f64::max)
}

/// Where tower players' feet go when a round seats them (G2), relative to the base's top centre: on the tower's top,
/// 4 players on a 2 × 2 grid, 0.6 m apart on the jenga and the pyramid and 0.7 m on the scaffolding (a player's
/// capsule is 0.5 m across). A round seats at most this many; the other lobby players watch that round (ruling
/// 2026-11-28).
pub fn seats(kind: Kind) -> Vec<[f64; 3]> {
    let top = height(kind);
    let grid = |d: f64| vec![[-d, top, -d], [d, top, -d], [-d, top, d], [d, top, d]];
    match kind {
        Kind::Jenga | Kind::Pyramid => grid(0.3),
        Kind::Scaffold => grid(0.35),
    }
}

fn piece_body() -> Row {
    row(Body {
        kind: body_kind::DYNAMIC,
        friction: TOWER_FRICTION,
        linear_damping: 0.05,
        angular_damping: 0.1,
        rolling_resistance: 0.05,
        gravity_scale: 1.0,
        may_sleep: 1,
        grabbable: 1,
        ..Body::default()
    })
}

/// The creates for one tower under `parent`: a plain frame named `label` at `at`, and each piece under it.
#[allow(clippy::too_many_arguments)]
fn tower(
    kind: Kind,
    label: &str,
    at: [f64; 3],
    parent: Target,
    blobs: &BlobStore,
    used: &mut Vec<BlobRef>,
    ops: &mut Vec<Op>,
    create: &mut Create<'_>,
) {
    let frame = create(ops, parent, vec![row(Transform::local(at)), name(blobs, used, label)]);
    for p in pieces(kind) {
        let shape = Shape { kind: shape_kind::BOX, density: p.density, size: p.half, ..Shape::default() };
        let rows = vec![
            row(Transform::local(p.at)),
            colour(if p.dark { kind.rgb().map(|c| c * DARK) } else { kind.rgb() }),
            piece_body(),
            row(shape),
        ];
        create(ops, Target::New(frame), rows);
    }
}

fn lamp(intensity: f32, range: f32, rgb: [f32; 3]) -> Row {
    row(Light { kind: light_kind::POINT, intensity, range, color: rgb, ..Light::default() })
}

/// The world's creates, under the world root `root` (new index 0, at the origin) and as new roots: the lobby, the
/// arena, the tower `standing` on the base (if any), then the template folder at `parked` and the settings root at the
/// origin. Returns nothing; `create` makes one object and returns its new index.
#[allow(clippy::too_many_arguments)]
pub(super) fn ops(
    root: Target,
    standing: Option<Kind>,
    origin_parked: (pe_core::Pos, pe_core::Pos),
    blobs: &BlobStore,
    used: &mut Vec<BlobRef>,
    ops: &mut Vec<Op>,
    create: &mut Create<'_>,
) {
    let (origin, parked) = origin_parked;
    let mut rows = vec![row(Transform::local(LOBBY_AT)), name(blobs, used, names::LOBBY), colour([0.40, 0.42, 0.45])];
    rows.extend(static_box(LOBBY_HALF));
    let lobby = create(ops, root, rows);
    create(
        ops,
        Target::New(lobby),
        vec![
            row(Transform::local([0.0, 3.25, 0.0])),
            name(blobs, used, names::LOBBY_LAMP),
            lamp(80.0, 16.0, [1.0, 0.95, 0.85]),
        ],
    );
    // The start button: a grey pedestal with a red cap on top. Positions under the lobby are relative to its centre.
    let rel = |p: [f64; 3]| [p[0] - LOBBY_AT[0], p[1] - LOBBY_AT[1], p[2] - LOBBY_AT[2]];
    let mut rows =
        vec![row(Transform::local(rel(START_AT))), name(blobs, used, names::START), colour([0.3, 0.3, 0.32])];
    rows.extend(static_box([0.3, 0.5, 0.3]));
    let start = create(ops, Target::New(lobby), rows);
    let mut rows =
        vec![row(Transform::local([0.0, 0.55, 0.0])), name(blobs, used, names::START_CAP), colour([0.85, 0.12, 0.1])];
    rows.extend(static_box([0.25, 0.05, 0.25]));
    create(ops, Target::New(start), rows);
    for (kind, x) in Kind::ALL.into_iter().zip(PEDESTAL_X) {
        let at = rel([x, f64::from(PEDESTAL_HALF[1]), PEDESTAL_Z]);
        let label = format!("{}{}", names::PEDESTAL_PREFIX, kind.name());
        let mut rows = vec![row(Transform::local(at)), name(blobs, used, &label), colour(kind.rgb())];
        rows.extend(static_box(PEDESTAL_HALF));
        let p = create(ops, Target::New(lobby), rows);
        // Unlit until the picker lights the chosen tower's lamp.
        create(
            ops,
            Target::New(p),
            vec![
                row(Transform::local([0.0, 0.85, 0.0])),
                name(blobs, used, names::PEDESTAL_LAMP),
                lamp(0.0, 1.5, [1.0, 1.0, 1.0]),
            ],
        );
    }
    // The arena: the base with the tower on it and the result lamp over it, the arena lamp, the deck and its cannon.
    let mut rows = vec![row(Transform::local(BASE_AT)), name(blobs, used, names::BASE), colour([0.30, 0.30, 0.34])];
    rows.extend(static_box(BASE_HALF));
    let base = create(ops, root, rows);
    let base_top = f64::from(BASE_HALF[1]);
    if let Some(kind) = standing {
        tower(kind, names::TOWER, [0.0, base_top, 0.0], Target::New(base), blobs, used, ops, create);
    }
    create(
        ops,
        Target::New(base),
        vec![
            row(Transform::local([0.0, base_top + 5.5, 0.0])),
            name(blobs, used, names::RESULT_LAMP),
            lamp(0.0, 10.0, [1.0, 1.0, 1.0]),
        ],
    );
    create(
        ops,
        root,
        vec![
            row(Transform::local([0.0, 6.0, -20.0])),
            name(blobs, used, names::ARENA_LAMP),
            lamp(150.0, 24.0, [1.0, 0.95, 0.85]),
        ],
    );
    let mut rows = vec![row(Transform::local(DECK_AT)), name(blobs, used, names::DECK), colour([0.35, 0.32, 0.30])];
    rows.extend(static_box(DECK_HALF));
    let deck = create(ops, root, rows);
    // The cannon: a dark block at the deck's front edge, scenery only (v1 aims where its player looks).
    let mut rows = vec![
        row(Transform::local([0.0, f64::from(DECK_HALF[1]) + 0.3, f64::from(DECK_HALF[2]) - 0.4])),
        name(blobs, used, names::CANNON),
        colour([0.12, 0.12, 0.13]),
    ];
    rows.extend(static_box([0.3, 0.3, 0.4]));
    create(ops, Target::New(deck), rows);
    // The template folder: the three towers side by side, then the cannonball, each at rest on nothing (inert).
    let folder = create(ops, Target::Root, vec![row(Transform::at(parked)), name(blobs, used, names::TEMPLATES)]);
    for (i, kind) in Kind::ALL.into_iter().enumerate() {
        tower(kind, kind.name(), [3.0 * i as f64, 0.0, 0.0], Target::New(folder), blobs, used, ops, create);
    }
    let ball = Body {
        kind: body_kind::DYNAMIC,
        friction: 0.4,
        restitution: 0.1,
        angular_damping: 0.05,
        gravity_scale: 1.0,
        bullet: 1,
        may_sleep: 1,
        grabbable: 1,
        ..Body::default()
    };
    let rows = vec![
        row(Transform::local([9.0, f64::from(BALL_R), 0.0])),
        name(blobs, used, names::CANNONBALL),
        colour([0.1, 0.1, 0.11]),
        row(ball),
        row(Shape { kind: shape_kind::SPHERE, density: IRON, size: [BALL_R, 0.0, 0.0], ..Shape::default() }),
    ];
    create(ops, Target::New(folder), rows);
    let limits = crate::components::Limits { max_shapes: crate::edit::MAX_SHAPES as u32 };
    let access = crate::components::Access::default();
    let settings = vec![row(Transform::at(origin)), name(blobs, used, names::SETTINGS), row(limits), row(access)];
    create(ops, Target::Root, settings);
}

/// Where the template folder goes for a world at `origin`.
pub(super) fn parked(origin: pe_core::Pos) -> pe_core::Pos {
    origin.checked_add(Offset([0.0, -TEMPLATES_DEPTH, 0.0])).expect("the template folder fits")
}

/// The game's world script (one file, `src/lib.rs`; pe-api's `code` op commits it), which the install attaches to the
/// fixtures by their [`names`].
pub const SCRIPT: &str = include_str!("../../assets/tower/script/src/lib.rs");
/// The install as data: the two edits' ops with placeholders (the file's `about` says which), filled and applied by
/// the opener's app.
pub const INSTALL: &str = include_str!("../../assets/tower/install.json");
