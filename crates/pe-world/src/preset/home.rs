//! The local home domain, "My Domain" (design domain-eng d1, 1.1-1.4; the user's rulings, 11-27; @coordinator-opus).
//!
//! - **A home is an ordinary world** built at frame 0 from two parts: its **scenery** (a static floor, a lamp and the
//!   `World settings` root holding its limits), which genesis always makes and the save never keeps, and its
//!   **content** ([`crate::content::Content`]), the player's own objects, which the save keeps. A new home's content
//!   is the courtyard ([`super::courtyard`], v0.2.0), whose pieces are the ground: the floor then lies just under it
//!   ([`FLOOR_UNDER`]), hidden by the court and inside the terraces' shells and the platform, and catches whatever a
//!   removed piece no longer holds up, so nothing falls into the void; content without ground (the built-ins) has the
//!   floor at the origin.
//! - **Meshes are built:** a home world has the blob-shapes setting on (world-model.md 6.6 item 8), so the courtyard's
//!   mesh pieces collide; the other presets keep it off.
//! - **The built-ins** ([`starter`]): the objects shipped with the game, each a ready physical object (physics on by
//!   default), laid out in a row ahead of where players stand. They are the content of the built-ins domain, a local
//!   read-only domain the game ships with (pe-app's sandbox); a new home starts with none of them (in the courtyard,
//!   v0.2.0), and an object added to it from the built-ins is a plain copy that never follows the built-in's later
//!   versions (the user's ruling, 11-28). Later built-ins (artifacts, the pool table) are added here.
//! - **Built through the edit path:** the scenery is one transaction by world logic, as for the plane; the content
//!   follows as further transactions ([`crate::content::Content::transactions`]) on the same chain, so every row is
//!   checked as an edit's would be. The scenery's ids are the same in every home, and an object's is the one it was saved
//!   with; one that has none yet gets it from the session's line (2.1).
//! - **Top-level objects are live, deeper ones too:** every object of the content takes part in play unless an
//!   explicit setting says otherwise: a static body, or a folder ([`crate::components::Folder`]), whose contents are
//!   stored, not played (the user's "by default they are rendered if saved in the top level").

use pe_core::{Frame, LineId, MemberKey, ObjectId, Pos};
use pe_sim::{Component, Transform};

use super::{BOX_HALF, CAPSULE_HALF, CAPSULE_R, HEAVY, HEAVY_FRICTION, SPHERE_R, STACK_GAP, STACK_HALF, plane_names};
use super::{draft_in, moving, name, row, static_box, template_body, thing, with};
use crate::components::{Light, RigidBody, Starter, light_kind, shape_kind, starter_key};
use crate::content::{Builder, Content, ContentError, Placed};
use crate::edit::{Actor, Op, Target, Transaction};
use crate::piles::{On, Rows};
use crate::world::{BlobStore, World, perm};

/// The names the home gives its scenery.
pub mod names {
    pub const FLOOR: &str = "Floor";
    pub const LAMP: &str = "Lamp";
    pub const SETTINGS: &str = "World settings";
}

/// The side of the home's square floor, in metres (its top at the world's origin), and of My Domain's map.
pub const HOME_SIDE: f64 = 32.0;
/// The z of the starter row, relative to the origin (forward is -z; players stand at z +1.5).
pub const STARTER_ROW_Z: f64 = -1.0;
/// The spacing of the starter row along x.
pub const STARTER_STEP: f64 = 0.6;

/// The chain context of a home's genesis.
const CHAIN: &str = "pe.home.chain";
/// The line the scenery's ids derive from, whatever the home's own: the order of things in the physics follows their ids,
/// and a pile is to open on the floor it stood on.
const SCENERY: LineId = LineId(pe_core::Hash(*b"pe.home.scenery, every home's.  "));

/// A home domain at frame 0, with the ids of its scenery roots (which the save leaves out).
#[derive(Clone, Debug)]
pub struct Home {
    pub world: World,
    /// The scenery's roots: the floor, the lamp and `World settings`, in that order.
    pub scenery: Vec<ObjectId>,
    /// What of the content the world refused ([`Content::place`]). A home opens without it.
    pub left: Placed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HomeError {
    /// The content can't be turned into transactions (a malformed placement, or a subtree too large for one edit).
    Content(ContentError),
    /// The edit path refused a transaction of the content: the content holds a row this build refuses.
    Refused(String),
}

impl From<ContentError> for HomeError {
    fn from(e: ContentError) -> Self {
        HomeError::Content(e)
    }
}

/// The home on line `line`: its scenery, then `content` placed at `origin` (the floor's top). Deterministic: the same
/// arguments give the same world and root on every machine. `seed` seeds the ids' chain.
///
/// # Panics
/// If the scenery's own transaction is refused (a bug here; a test applies it), or if `line` is the origin.
pub fn home_on(line: LineId, seed: u64, blobs: BlobStore, origin: Pos, content: &Content) -> Result<Home, HomeError> {
    assert_ne!(line, LineId::origin(), "a home is never on the origin's line");
    let mut w = World::new(seed, blobs.clone());
    w.set_origin(origin);
    w.line = line;
    crate::components::register_player(&mut w.store);
    crate::components::register_limits(&mut w.store);
    // Who may join by address (M2), beside the limits: LAN and VPN until an admin changes it (the user's 2a).
    crate::components::register_access(&mut w.store);
    crate::components::register_folder(&mut w.store);
    w.set_blob_shapes(true);
    let draft = draft_in(CHAIN, line, seed);
    // A part doesn't show how high its ground is.
    let [ground, floor] =
        content.part.as_ref().map_or_else(|| [ground_y(content), floor_top(content)], |p| p.wide.ground);
    let tx = scenery(&blobs, origin, floor, ground);
    let scenery = scenery_ids().to_vec();
    debug_assert_eq!(tx.ops.len(), scenery.len());
    w.set_member(MemberKey::LOGIC, perm::EDITOR);
    let made = w.apply_unsent(Frame(0), &draft, &tx, &scenery);
    assert!(made.is_ok(), "the home's scenery was refused: {made:?}");
    w.set_steps_before(content.steps_before());
    let left = content.place(&mut w, Frame(0), origin, &placed_by(line, seed));
    if let Some(p) = &content.part {
        p.finish(&mut w);
    }
    if let Some(p) = &content.late {
        p.finish_whole(&mut w);
    }
    w.set_member(MemberKey::LOGIC, 0);
    Ok(Home { world: w, scenery, left })
}

/// The ids of a home's scenery roots (the floor, the lamp, `World settings`), the same in every home: what a save leaves
/// out ([`crate::World::content_roots`]).
pub fn scenery_ids() -> [ObjectId; 3] {
    let d = draft_in(CHAIN, SCENERY, 0);
    [0, 1, 2].map(|k| ObjectId::created(d.line, d.author, d.chain, d.seq, k))
}

/// The ids [`home_on`] gave the objects of `content` on `line` with `seed`, one for each item, for the saver that writes
/// only what changed ([`crate::savelog`]). An object it left out has the id it would have had.
pub fn content_ids(line: LineId, seed: u64, content: &Content) -> Vec<ObjectId> {
    content.placed_ids(&placed_by(line, seed))
}

/// The saved piles of `content` ([`Content::piles`]) by the ids [`home_on`] gives their things on `line` with `seed`, for the
/// physics to put back before the first frame. One that names a scenery there isn't counts for nothing.
pub fn content_piles(line: LineId, seed: u64, content: &Content) -> Vec<Rows> {
    if content.piles.is_empty() {
        return Vec::new();
    }
    let (ids, scenery) = (content_ids(line, seed, content), scenery_ids());
    let thing = |n: u64| usize::try_from(n).ok().and_then(|n| ids.get(n)).copied();
    let rows = content.piles.iter().filter_map(|p| {
        let on = p.on.iter().map(|o| match *o {
            On::Thing(n) => thing(n),
            On::Scenery(k) => scenery.get(usize::from(k)).copied(),
        });
        let members = p.members.iter().map(|&n| thing(n)).collect::<Option<_>>()?;
        Some(Rows { members, on: on.collect::<Option<_>>()?, bytes: p.bytes.clone() })
    });
    rows.collect()
}

/// The draft that places a home's content, after its scenery's.
pub(crate) fn placed_by(line: LineId, seed: u64) -> crate::apply::Draft {
    crate::apply::Draft { seq: 1, ..draft_in(CHAIN, line, seed) }
}

/// How far under the court floor ([`super::courtyard::COURT_FLOOR_Y`]) the floor's top lies when the content brings
/// its own ground ([`has_ground`]), in metres: below the pond's basin floor (0.27 m under the court), so it never shows
/// through the court.
pub const FLOOR_UNDER: f64 = 0.3;

/// Whether `content` brings its own ground: an object with a static `Body` (the courtyard's pieces). Then the home's
/// floor lies [`FLOOR_UNDER`] the court floor, under it. A function of the content alone, so every member building the
/// home agrees.
pub fn has_ground(content: &Content) -> bool {
    content.items.iter().any(|it| {
        it.rows.iter().any(|(c, bytes)| {
            *c == RigidBody::ID
                && bytemuck::try_from_bytes::<RigidBody>(bytes)
                    .is_ok_and(|b| b.kind == crate::components::body_kind::STATIC)
        })
    })
}

/// The height things stand at in a home with `content`, in metres from the origin: the court floor where the content
/// has the courtyard's ([`super::courtyard::court_y`], read from the content), else the origin. One rule for every
/// reader (pe-app's moves and keeps read it too, on the content or the running world; @engine-architect's L1).
pub fn ground_y(content: &Content) -> f64 {
    super::courtyard::court_y(content).unwrap_or(0.0)
}

/// The floor's top in a home with `content`, in metres from the origin: [`FLOOR_UNDER`] under the ground the content
/// brings ([`has_ground`]): under its court floor where it has the courtyard's ([`ground_y`]), under the origin where
/// its ground is something else (as before the origin moved, @engine-architect's Low A); at the origin without ground.
pub fn floor_top(content: &Content) -> f64 {
    if has_ground(content) { ground_y(content) - FLOOR_UNDER } else { 0.0 }
}

/// The scenery's one transaction: `Floor`, `Lamp` and `World settings`, each a root, in that order; the floor's top at
/// `top` ([`floor_top`]) and the lamp 3 m over `ground` ([`ground_y`]).
fn scenery(blobs: &BlobStore, origin: Pos, top: f64, ground: f64) -> Transaction {
    let mut used = Vec::new();
    let half = (HOME_SIDE / 2.0) as f32;
    let floor_at = origin.checked_add(pe_core::Offset([0.0, top - 0.5, 0.0])).expect("the home's floor fits");
    let mut floor = vec![row(Transform::at(floor_at)), name(blobs, &mut used, names::FLOOR)];
    floor.extend(static_box([half, 0.5, half], [0.42, 0.46, 0.44]));
    let lamp_at = origin.checked_add(pe_core::Offset([0.0, ground + 3.0, 0.0])).expect("the home's lamp fits");
    let lamp =
        Light { kind: light_kind::POINT, intensity: 80.0, range: 16.0, color: [1.0, 0.95, 0.85], ..Light::default() };
    let lamp = vec![row(Transform::at(lamp_at)), name(blobs, &mut used, names::LAMP), row(lamp)];
    let limits = crate::components::Limits { max_shapes: crate::edit::MAX_SHAPES as u32 };
    let access = crate::components::Access::default();
    let settings = vec![row(Transform::at(origin)), name(blobs, &mut used, names::SETTINGS), row(limits), row(access)];
    let ops = [floor, lamp, settings]
        .into_iter()
        .enumerate()
        .map(|(k, rows)| Op::Create { new: k as u32, parent: Target::Root, index: None, rows })
        .collect();
    Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: Some("My Domain (scenery)".into()),
        preconditions: Vec::new(),
        ops,
        blobs: used,
    }
}

/// The built-ins: the content of the built-ins domain (module doc). Each object is top-level, physical and grabbable:
/// the box, sphere and capsule of the plane's templates, its stack of boxes, its three heavy objects and the
/// artifacts ([`ARTIFACTS`]), in one row along [`STARTER_ROW_Z`], each resting on the floor.
pub fn starter() -> Content {
    use plane_names as n;
    let mut b = Builder::default();
    let (bx, r, c) = (f64::from(BOX_HALF), f64::from(SPHERE_R), f64::from(CAPSULE_R + CAPSULE_HALF));
    let singles = [
        (n::BOX, bx, [0.85, 0.2, 0.15], shape_kind::BOX, [BOX_HALF; 3]),
        (n::SPHERE, r, [0.2, 0.45, 0.9], shape_kind::SPHERE, [SPHERE_R, 0.0, 0.0]),
        (n::CAPSULE, c, [0.2, 0.7, 0.3], shape_kind::CAPSULE, [CAPSULE_R, CAPSULE_HALF, 0.0]),
    ];
    let mut x = -2.0 * STARTER_STEP;
    for (label, up, rgb, kind, size) in singles {
        let rows = vec![row(Transform::local([x, up, STARTER_ROW_Z])), starter_row(label)];
        b.top(&with(rows, thing(kind, size, rgb, template_body())), label);
        x += STARTER_STEP;
    }
    let stack = b.top(&[row(Transform::local([x, 0.0, STARTER_ROW_Z])), starter_row(n::STACK)], n::STACK);
    let side = 2.0 * f64::from(STACK_HALF) + STACK_GAP;
    for k in 0..n::STACK_BOXES {
        let rows = vec![row(Transform::local([0.0, f64::from(STACK_HALF) + STACK_GAP + k as f64 * side, 0.0]))];
        let rows = with(rows, thing(shape_kind::BOX, [STACK_HALF; 3], [0.95, 0.6, 0.15], template_body()));
        b.child(stack, &rows, &format!("{}{}", n::STACK_BOX_PREFIX, k + 1));
    }
    x += STARTER_STEP;
    for (label, half, density, rgb) in HEAVY {
        x += f64::from(half[0]);
        let rows = vec![row(Transform::local([x, f64::from(half[1]), STARTER_ROW_Z])), starter_row(label)];
        b.top(&with(rows, thing(shape_kind::BOX, half, rgb, moving(HEAVY_FRICTION, density))), label);
        x += f64::from(half[0]) + STARTER_STEP;
    }
    // The artifacts, from the row's near end outwards: a box each, which pe-app knows by its name.
    let mut x = -2.0 * STARTER_STEP;
    for (label, half, rgb) in ARTIFACTS {
        x -= STARTER_STEP;
        let rows = vec![row(Transform::local([x, f64::from(half[1]), STARTER_ROW_Z])), starter_row(label)];
        b.top(&with(rows, thing(shape_kind::BOX, half, rgb, template_body())), label);
    }
    // The pool table, on a spot of its own ahead of the row (@domain-eng).
    super::pool::pool_table(&mut b, POOL_TABLE_AT, &[starter_row(super::pool::names::ROOT)]);
    b.finish()
}

/// The inspector's name: pe-app takes any object of this name as one (its `index` module).
pub const INDEX: &str = "Index";
/// The file browser's, likewise (pe-app's `archive`). A placeholder.
pub const ARCHIVE: &str = "Archive";
/// The built-in artifacts: name, box half extents in metres, and linear RGB. The Index is a gold rod 16 cm long, the
/// Archive a lapis slab like a closed book, standing on its edge.
pub const ARTIFACTS: [(&str, [f32; 3], [f32; 3]); 2] =
    [(INDEX, [0.015, 0.015, 0.08], [0.85, 0.62, 0.18]), (ARCHIVE, [0.09, 0.12, 0.02], [0.10, 0.18, 0.55])];

/// Where the starter pool table stands: its floor point, relative to the origin, long axis along x.
pub const POOL_TABLE_AT: [f64; 3] = [0.0, 0.0, -4.0];

fn starter_row(name: &str) -> crate::edit::Row {
    row(Starter { key: starter_key(name) })
}
