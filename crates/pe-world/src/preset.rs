//! M1's ball pit and member admission (world-model.md 2.4: @coordinator-opus, option
//! (a) with @fable-reviewer's conditions).
//!
//! The ball pit is **disposable genesis code**, not the branch entries of a preset line (2.3): [`ball_pit`] builds one
//! world at frame 0 by applying a single ordinary edit transaction through the normal edit path, authored by world
//! logic on a reserved line, [`m1_line`]. Nothing here is the origin, or stands for it. A world made here carries the
//! M1 marker ([`World::m1_marker`]), so a later build recognises it and refuses it or imports it as unrelated
//! content. The content holds no hands: a member's hands come from [`World::admit`], as for anyone who joins.
//!
//! Nothing outside this module may depend on the preset's ids: find its objects by name ([`names`]).

use pe_core::commit::Hasher;
use pe_core::{ChainId, Frame, Hash, LineId, MemberKey, ObjectId, Offset, Pos};
use pe_seams::{Outcome, SimRate};
use pe_sim::{Component, Transform};

use crate::apply::Draft;
use crate::components::{
    BlobRef, BuiltinMesh, Collider, Hand, Light, Material, Name, Player, Renderer, RigidBody, SimSize, Standard,
    light_kind, shape_kind,
};
use crate::edit::{Actor, Op, Row, Target, Transaction};
use crate::world::{BlobStore, World, perm};

pub mod course;
pub mod courtyard;
pub mod gym;
pub mod home;
pub mod mercaz;
pub mod pool;
pub mod tower;

/// The context of the reserved line M1's disposable worlds are made on.
pub const M1_LINE_CONTEXT: &str = "pe.m1.disposable";

/// The reserved line M1's ball pit is made on: `BLAKE3("pe.m1.disposable" ‖ "ball-pit")`. It marks an M1 world (the
/// marker a saved world carries), and is neither the origin nor a preset line.
pub fn m1_line() -> LineId {
    LineId(Hash::of(M1_LINE_CONTEXT, b"ball-pit"))
}

/// The line an M1 interim session's world is on (world-model.md 2.4, interim sessions): the hash of the session's
/// genesis record without its root, `Hasher::new("pe.m1.genesis.line").write_len_prefixed(record)`. The record is
/// pe-app's (`pe_app::genesis`); it cannot cover the root, since the frame-0 root covers the line. Like a branch
/// entry's line (2.3), the line is the hash of the record that makes the world, so two sessions never share a line,
/// and it is neither the origin nor a preset line.
pub fn genesis_line(record_without_root: &[u8]) -> LineId {
    let mut h = Hasher::new("pe.m1.genesis.line");
    h.write_len_prefixed(record_without_root);
    LineId(h.finish())
}

/// How many balls [`ball_pit`] makes.
pub const BALLS: usize = 200;
/// The most balls [`ball_pit_with`] makes (the old prototype's bound).
pub const MAX_BALLS: usize = 500;

/// The ball radius, in metres (the old prototype's `BALL_R`).
pub const BALL_R: f64 = 0.06;
/// The ball density, kg/m³: a real 12 cm ball-pit ball of about 18 g (`20 × 4/3 π 0.06³` = 0.0181 kg). The old
/// prototype's 0.2 gave 0.18 g, lighter than air (@design-reviewer's Medium on b461fddd).
pub const BALL_DENSITY: f32 = 20.0;
/// The pit's inner half width, in metres, and its walls' half height.
const PIT_W: f64 = 1.2;
const WALL_H: f64 = 0.6;
const BALLS_PER_ROW: usize = 16;

/// The names the preset gives its objects. Tests, the harness and API examples find the objects by these.
pub mod names {
    pub const ROOT: &str = "Ball pit";
    pub const FLOOR: &str = "Floor";
    pub const WALLS: [&str; 4] = ["Wall +x", "Wall -x", "Wall +z", "Wall -z"];
    pub const LAMP: &str = "Lamp";
    /// Ball `i` is `Ball <i>`, from 0.
    pub const BALL_PREFIX: &str = "Ball ";
    /// The root that carries the world's `Access` row (M2), the preset's last object.
    pub const SETTINGS: &str = "World settings";
}

/// The M1 ball pit with [`BALLS`] balls: see [`ball_pit_with`].
pub fn ball_pit(seed: u64, blobs: BlobStore, origin: Pos) -> World {
    ball_pit_with(seed, blobs, origin, BALLS)
}

/// The M1 ball pit at frame 0, with `balls` balls (clamped to `1..=MAX_BALLS`), centred on `origin` (its floor's top
/// at `origin`). `origin` is also the domain's physics origin. Deterministic: the same arguments give the same world
/// and the same state root on every machine. The world has no members and no hands; admit them with
/// [`World::admit`].
///
/// # Panics
/// If the preset's own transaction is refused, which is a bug in this module (a test applies it), or if `origin` is
/// so near the edge of the position range that the pit does not fit.
pub fn ball_pit_with(seed: u64, blobs: BlobStore, origin: Pos, balls: usize) -> World {
    ball_pit_on(m1_line(), seed, blobs, origin, balls)
}

/// [`ball_pit_with`] and an annex beside it, for measurements (L4's default-on piece 4's "own area" scene): a second,
/// smaller pit of `annex` balls whose centre is `at` from `origin`, its object ids from a chain of its own, without a
/// second settings root. Its floor and walls are the pit's (2.4 m inside), so at 9 m along x its wall stands 6.4 m off
/// the pit's.
///
/// # Panics
/// As [`ball_pit_with`], and if the annex's transaction is refused.
pub fn ball_pit_with_annex(
    seed: u64,
    blobs: BlobStore,
    origin: Pos,
    balls: usize,
    at: [f64; 3],
    annex: usize,
) -> World {
    let w = ball_pit_with(seed, blobs.clone(), origin, balls);
    let mut tx = transaction(seed, &blobs, origin.checked_add(Offset(at)).unwrap_or(origin), annex);
    // The pit's settings root is the transaction's last op: the annex has none.
    tx.ops.pop();
    tx.label = Some("M1 ball pit annex (measurement)".into());
    let mut w = w;
    w.set_member(MemberKey::LOGIC, perm::EDITOR);
    let (outcome, mut w) = w.dry_run_draft_state(Frame(0), &draft_in("pe.m1.ball-pit.annex", m1_line(), seed), &tx);
    assert!(matches!(outcome, Outcome::Applied { .. }), "the annex's transaction was refused: {outcome:?}");
    w.set_member(MemberKey::LOGIC, 0);
    w
}

/// [`ball_pit_with`] on line `line`: the world's line, and the line the pit's object ids derive from (2.1). An M1
/// interim session passes [`genesis_line`] of its genesis record, before admitting anyone, so the hands' ids derive
/// from it too. The world still carries the M1 marker, `Some(m1_line())`, whatever its line.
///
/// # Panics
/// As [`ball_pit_with`], and if `line` is the origin (`LineId::origin()`): nothing M1 makes is the origin (2.4).
pub fn ball_pit_on(line: LineId, seed: u64, blobs: BlobStore, origin: Pos, balls: usize) -> World {
    assert_ne!(line, LineId::origin(), "an M1 world is never on the origin's line");
    let balls = balls.clamp(1, MAX_BALLS);
    let mut w = World::new(seed, blobs.clone());
    w.set_origin(origin);
    w.m1_marker = Some(m1_line());
    w.line = line;
    // Who may join by address (M2), on a `World settings` root: LAN and VPN until an admin changes it (the user's 2a).
    crate::components::register_access(&mut w.store);
    let tx = transaction(seed, &blobs, origin, balls);
    // World logic authors the preset. Logic is no member, so it holds `EDIT` only while the transaction applies.
    w.set_member(MemberKey::LOGIC, perm::EDITOR);
    let (outcome, mut w) = w.dry_run_draft_state(Frame(0), &draft(line, seed), &tx);
    assert!(matches!(outcome, Outcome::Applied { .. }), "the ball-pit transaction was refused: {outcome:?}");
    w.set_member(MemberKey::LOGIC, 0);
    w
}

/// Which world a session's genesis builds (world-model.md 2.4): the ball pit, or the friend test's flat plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    /// [`ball_pit_on`] with this many balls.
    BallPit { balls: usize },
    /// [`plane_on`].
    Plane,
    /// A home domain ([`home::home_on`]): its content is given beside the session ([`m1_session_with`]), and the
    /// frame-0 root covers it.
    Home,
    /// The tower-and-cannon game ([`tower_on`]), its base empty: each round copies the picked tower onto it.
    Tower,
    /// The physics-based player's test world ([`gym::gym_on`]).
    Gym,
    /// The city at twilight ([`mercaz::mercaz_on`]).
    Mercaz,
}

/// What M1's session genesis is built from ([`m1_session`]): the preset and its arguments, and the settings and
/// members a session's genesis record carries (pe-app's `genesis`).
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub seed: u64,
    /// The floor's top and the domain's physics origin, as for [`ball_pit_with`] and [`plane_on`].
    pub origin: Pos,
    pub preset: Preset,
    /// The session's line: [`genesis_line`] of its genesis record without the root, never [`m1_line`].
    pub line: LineId,
    pub rate: SimRate,
    /// Metres per second squared, in the world frame.
    pub gravity: [f32; 3],
    /// pe-agree's settings record (6.6, config item 4), opaque here. M1's genesis passes pe-agree's 32-byte
    /// `NodeConfig::consensus_hash`, so in M1 config item 4 holds that hash.
    pub agree: Vec<u8>,
    /// Every member with its permission bits ([`perm`]), in any order; they are admitted in key order. The genesis
    /// record decides the bits (pe-app maps each member's role to them), so a change to them moves the root.
    pub members: Vec<(MemberKey, u32)>,
}

/// M1's session genesis with every member at frame 0: the interim until a join from a cut exists (@coordinator-opus). The preset's world ([`ball_pit_on`] or [`plane_on`]) on the session's line ([`genesis_line`]), at
/// its rate, with its gravity and pe-agree's settings record. Each member is admitted at frame 0 with its permission
/// bits through [`World::admit`] (the function a join entry calls), in key order, standing 0.6 m apart along the
/// genesis row (just outside the pit's near wall; on the plane, the same spots). Deterministic: the same `Session` gives the same world and the same root on every machine, which is what a
/// second machine checks against its record before it starts. A key listed twice is refused (`WorldError::Duplicate`,
/// from its second admission).
pub fn m1_session(s: &Session, blobs: BlobStore) -> Result<World, crate::WorldError> {
    m1_session_with(s, blobs, None).map_err(|e| match e {
        SessionError::World(e) => e,
        // Without content a home is empty, never refused.
        SessionError::Home(e) => unreachable!("an empty home was refused: {e:?}"),
    })
}

/// Why [`m1_session_with`] built no world.
#[derive(Clone, Debug, PartialEq)]
pub enum SessionError {
    World(crate::WorldError),
    /// The home's content was refused (only for [`Preset::Home`]).
    Home(home::HomeError),
}

/// [`m1_session`], with the content a [`Preset::Home`] session starts from (`None`: an empty home). Other presets
/// ignore `home`.
pub fn m1_session_with(
    s: &Session,
    blobs: BlobStore,
    home: Option<&crate::content::Content>,
) -> Result<World, SessionError> {
    m1_session_home(s, blobs, home, None).map(|(w, _)| w)
}

/// (The Private item) Who may join a home, and its invited list, as its `domain.toml` keeps them: world logic sets them
/// at genesis ([`World::set_home_access`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HomeAccess {
    pub who: crate::components::Who,
    pub invited: Vec<MemberKey>,
    /// The home opens without its scripts ([`crate::components::ScriptsHeld`]): for this opening, never from
    /// `domain.toml`.
    pub hold_scripts: bool,
    /// Those of `invited` whom an admin invited by name ([`World::invited_by_name`]).
    pub by_name: Vec<MemberKey>,
    /// How small something may look ([`crate::components::SimRange::angle`]); `None` for a world without ranges.
    pub angle: Option<u32>,
    /// And how small for a player who chooses it themselves ([`crate::components::SimRange::finest`]).
    pub finest: u32,
    /// How large things may be there ([`crate::components::SimRange::largest`]); 0 for any size.
    pub largest: u32,
    /// A world with the home's preset that is nobody's home, as the built-ins are: it takes only the range from here, and who may join
    /// it is as in any other world.
    pub only_range: bool,
}

impl HomeAccess {
    pub(crate) fn range(&self) -> Option<crate::components::SimRange> {
        let (finest, largest) = (self.finest, self.largest);
        self.angle.map(|angle| crate::components::SimRange { angle, finest, largest })
    }
}

/// [`m1_session_with`], with a [`Preset::Home`]'s access (`None`: as the preset has it, not Private and no list),
/// set after the members are admitted so a Private home's owner is on its list, and what of `home` was left out
/// ([`home::Home::left`]). Other presets take only the range from `access`,
/// and so does a home's that is nobody's ([`HomeAccess::only_range`]).
pub fn m1_session_home(
    s: &Session,
    blobs: BlobStore,
    home: Option<&crate::content::Content>,
    access: Option<&HomeAccess>,
) -> Result<(World, crate::content::Placed), SessionError> {
    let mut left = crate::content::Placed::default();
    let mut w = match s.preset {
        Preset::BallPit { balls } => ball_pit_on(s.line, s.seed, blobs, s.origin, balls),
        Preset::Plane => plane_on(s.line, s.seed, blobs, s.origin),
        Preset::Tower => tower_on(s.line, s.seed, blobs, s.origin, None),
        Preset::Gym => gym::gym_on(s.line, s.seed, blobs, s.origin),
        Preset::Mercaz => mercaz::mercaz_on(s.line, s.seed, blobs, s.origin),
        Preset::Home => {
            let empty = crate::content::Content::default();
            let h =
                home::home_on(s.line, s.seed, blobs, s.origin, home.unwrap_or(&empty)).map_err(SessionError::Home)?;
            left = h.left;
            h.world
        }
    };
    w.set_rate(s.rate);
    w.set_gravity(s.gravity);
    w.set_agree_settings(&s.agree);
    let mut members = s.members.clone();
    members.sort_by_key(|m| m.0);
    // A key listed twice: `admit` would take the second as a returning member, so it is refused here.
    if let Some(w2) = members.windows(2).find(|w2| w2[0].0 == w2[1].0) {
        return Err(SessionError::World(crate::WorldError::Duplicate(ObjectId::hand(s.line, w2[1].0, 0, Frame(0)))));
    }
    let feet = slots(&w);
    for (i, &(m, perms)) in members.iter().enumerate() {
        let feet = feet(i);
        w.admit(s.line, m, perms, Frame(0), feet).map_err(SessionError::World)?;
    }
    if let (Preset::Home, Some(a)) = (s.preset, access.filter(|a| !a.only_range)) {
        w.set_home_access(a).map_err(|e| SessionError::Home(home::HomeError::Refused(format!("its access: {e:?}"))))?;
        if a.hold_scripts {
            w.hold_scripts().map_err(SessionError::World)?;
        }
    } else if let Some(range) = access.and_then(HomeAccess::range) {
        w.set_angle(range).map_err(SessionError::World)?;
    }
    Ok((w, left))
}

/// The coordinates the ball pit's ids derive from (2.1): world logic on `line`, with a chain from the seed.
fn draft(line: LineId, seed: u64) -> Draft {
    draft_in("pe.m1.ball-pit.chain", line, seed)
}

fn draft_in(context: &str, line: LineId, seed: u64) -> Draft {
    let mut h = Hasher::new(context);
    h.write_u64(seed);
    Draft { author: MemberKey::LOGIC, line, chain: ChainId(h.finish()), seq: 0 }
}

// ---- the plane ----------------------------------------------------------------------------------------------------

/// The names the plane preset gives its objects (world-model.md 2.4, "The plane"): pe-app's spawn buttons and the
/// self-tests find them by these. `Templates` is a template folder ([`crate::templates::FOLDER`]).
pub mod plane_names {
    pub const ROOT: &str = "Plane";
    pub const FLOOR: &str = "Floor";
    pub const LAMP: &str = "Lamp";
    /// The empty root spawned objects go under.
    pub const SPAWNED: &str = "Spawned";
    /// The root that carries the world's `Limits` row (7.1) and its `Access` row (M2).
    pub const SETTINGS: &str = "World settings";
    pub const TEMPLATES: &str = crate::templates::FOLDER;
    /// The templates, in their folder's order.
    pub const BOX: &str = "Box";
    pub const SPHERE: &str = "Sphere";
    pub const CAPSULE: &str = "Capsule";
    /// A plain parent over [`STACK_BOXES`] box bodies, `Box 1` at the bottom.
    pub const STACK: &str = "Box stack";
    pub const STACK_BOX_PREFIX: &str = "Box ";
    pub const STACK_BOXES: usize = 5;
    /// The heavy templates ([`super::HEAVY`]), after the stack: solid ground a player can stand and walk on.
    pub const BIG_CRATE: &str = "Big crate";
    pub const PLATFORM: &str = "Platform";
    pub const SLAB: &str = "Slab";
    /// The mid-weight templates ([`super::MID`]), after the heavy ones: too heavy to lift, light enough to drag.
    pub const SACK: &str = "Sack";
    pub const BARREL: &str = "Barrel";
    pub const LOW_CRATE: &str = "Low crate";
}

/// The plane's floor: a static box this many metres on a side, 1 m thick, its top at the origin. Room for the test
/// course ([`course`]) around the open ground at the spawn row.
pub const PLANE_SIDE: f64 = 64.0;
/// How far below the floor's top the template folder is parked, in metres: out of sight, though it is inert anyway.
pub const TEMPLATES_DEPTH: f64 = 50.0;
/// A player body's drawn capsule (8.2): its radius and half-height in metres, its centre's height above the feet,
/// and its colour (linear RGBA). Drawn only; the physical capsule comes from pe-physics's `PLAYER` tuning.
pub const BODY_SHAPE_R: f32 = 0.25;
pub const BODY_SHAPE_HALF: f32 = 0.6;
pub const BODY_SHAPE_UP: f64 = 0.85;
pub const BODY_SHAPE_COLOR: [f32; 4] = [0.35, 0.55, 0.85, 1.0];
/// The templates' density, kg/m³: a 0.2 m box is 2.4 kg, light enough to throw and heavy enough to stack.
pub const TEMPLATE_DENSITY: f32 = RigidBody::DEFAULT_DENSITY;
/// The template box's half extent, in metres.
pub const BOX_HALF: f32 = 0.1;
/// The template sphere's radius, in metres.
pub const SPHERE_R: f32 = 0.1;
/// The template capsule's radius and the half length of its segment, in metres.
pub const CAPSULE_R: f32 = 0.07;
pub const CAPSULE_HALF: f32 = 0.1;
/// A stack box's half extent, in metres.
pub const STACK_HALF: f32 = 0.075;
/// The gap under each box of the stack as it is copied, in metres, so none starts in contact with the next.
const STACK_GAP: f64 = 0.002;
/// The heavy templates (the friend test of 11-27, @ticket:primordial-engine/friend-test-11-27-own-body-stops-pushing-objects:
/// "larger spawnable objects that are harder to move / can be walked on top of"): each a box body's name, half
/// extents in metres, density in kg/m³ and colour. Every one is far above the mover's `heavy_mass` (40 kg), so a
/// player stands and walks on it as on the floor and never shoves it: a 1 m crate of 300 kg, a 2 × 0.3 × 2 m platform
/// of 240 kg and a 1.5 × 0.2 × 1.5 m slab of 180 kg. Still dynamic and grabbable (ruled 11-27).
pub const HEAVY: [(&str, [f32; 3], f32, [f32; 3]); 3] = [
    (plane_names::BIG_CRATE, [0.5, 0.5, 0.5], 300.0, [0.55, 0.38, 0.22]),
    (plane_names::PLATFORM, [1.0, 0.15, 1.0], 200.0, [0.3, 0.32, 0.36]),
    (plane_names::SLAB, [0.75, 0.1, 0.75], 400.0, [0.6, 0.6, 0.62]),
];
/// The heavy templates' friction: higher than the light ones' 0.6, so a player's weight doesn't slide one along.
pub const HEAVY_FRICTION: f32 = 0.9;
/// One mid-weight template ([`MID`]): its body's name, shape kind (`shape_kind`), `size`, density in kg/m³ and colour.
pub type MidTemplate = (&'static str, u32, [f32; 3], f32, [f32; 3]);

/// The mid-weight templates (the user after the 11-27 test: "things that are too heavy to pick up, but
/// light enough to drag on the floor"; @coordinator-opus): each a body's name, shape kind, `size`,
/// density in kg/m³ and colour. A hand's grip (110 N) lifts about 11 kg and one object takes one hand's claim, so
/// none of these lifts; on [`MID_FRICTION`] each slides for a drag of 50-90 N; and each is under the mover's 40 kg
/// `heavy_mass`, so a player's body pushes it too. An 18 kg sack (0.6 × 0.3 × 0.4 m), a 25 kg barrel (a capsule of
/// radius 0.25 m about a 0.4 m segment, 0.9 m tall; there is no cylinder shape) and a 30 kg low crate
/// (0.8 × 0.4 × 0.6 m). The barrel stands on its round end, balanced only upright: the first push tips it, and on its
/// side it rolls rather than drags (accepted for now, @coordinator-opus; @chunks-reviewer's Low).
pub const MID: [MidTemplate; 3] = [
    (plane_names::SACK, shape_kind::BOX, [0.3, 0.15, 0.2], 250.0, [0.72, 0.62, 0.42]),
    (plane_names::BARREL, shape_kind::CAPSULE, [0.25, 0.2, 0.0], 173.6, [0.45, 0.28, 0.16]),
    (plane_names::LOW_CRATE, shape_kind::BOX, [0.4, 0.2, 0.3], 156.25, [0.62, 0.48, 0.3]),
];
/// The mid-weight templates' friction: low, so a hand can drag one along the floor.
pub const MID_FRICTION: f32 = 0.3;

/// The friend test's flat plane at frame 0 on line `line` (world-model.md 2.4, "The plane"; the friend-test
/// prototype): a root `Plane` holding a static floor [`PLANE_SIDE`] m square with its top at `origin`, a lamp, and the
/// movement test course ([`course`], all static) around the open ground at the spawn row; an empty root `Spawned`; and a template folder `Templates` [`TEMPLATES_DEPTH`] m below, holding a box, a sphere, a
/// capsule and a stack of boxes, each a ready dynamic, grabbable body. Spawning is a copy of a template under
/// `Spawned` (pe-api's `create` with `template`); the folder itself is inert ([`crate::templates`]). One genesis
/// transaction by world logic, as for [`ball_pit_on`], with the M1 marker. Deterministic: the same arguments give the
/// same world and root on every machine. `seed` only seeds the ids' chain.
///
/// # Panics
/// As [`ball_pit_on`]: if the preset's transaction is refused (a bug here; a test applies it), if `origin` is so near
/// the edge of the position range that the plane does not fit, or if `line` is the origin.
pub fn plane_on(line: LineId, seed: u64, blobs: BlobStore, origin: Pos) -> World {
    assert_ne!(line, LineId::origin(), "an M1 world is never on the origin's line");
    let mut w = World::new(seed, blobs.clone());
    w.set_origin(origin);
    w.m1_marker = Some(m1_line());
    w.line = line;
    // Meshes and hulls are built here (6.6, config item 8): an imported object is a physics object.
    w.set_blob_shapes(true);
    // The plane gives each member a player body (8.2).
    crate::components::register_player(&mut w.store);
    // The world's limits as a row on their own `World settings` root, so an edit can change them mid-session (7.1).
    crate::components::register_limits(&mut w.store);
    // Who may join by address (M2), on the same root: LAN and VPN until an admin changes it (the user's 2a).
    crate::components::register_access(&mut w.store);
    let tx = plane_transaction(&blobs, origin);
    w.set_member(MemberKey::LOGIC, perm::EDITOR);
    let (outcome, mut w) = w.dry_run_draft_state(Frame(0), &draft_in("pe.m1.plane.chain", line, seed), &tx);
    assert!(matches!(outcome, Outcome::Applied { .. }), "the plane transaction was refused: {outcome:?}");
    w.set_member(MemberKey::LOGIC, 0);
    w
}

/// The tower-and-cannon game's world ([`tower`]): its lobby, arena and template folder, and the `standing` tower on
/// the base if one is given (the game's world has none: each round copies its tower there; tests stand one). Each member gets a player body, and the world carries its `Limits` row, as on [`plane_on`]. One genesis
/// transaction by world logic, with the M1 marker. Deterministic: the same arguments give the same world and root on
/// every machine. `seed` only seeds the ids' chain.
///
/// # Panics
/// As [`plane_on`].
pub fn tower_on(line: LineId, seed: u64, blobs: BlobStore, origin: Pos, standing: Option<tower::Kind>) -> World {
    assert_ne!(line, LineId::origin(), "an M1 world is never on the origin's line");
    let mut w = World::new(seed, blobs.clone());
    w.set_origin(origin);
    w.m1_marker = Some(m1_line());
    w.line = line;
    crate::components::register_player(&mut w.store);
    crate::components::register_limits(&mut w.store);
    // Who may join by address (M2), beside the limits: LAN and VPN until an admin changes it (the user's 2a).
    crate::components::register_access(&mut w.store);
    let mut used = Vec::new();
    let mut ops = Vec::new();
    let mut next = 0u32;
    let mut create = |ops: &mut Vec<Op>, parent: Target, rows: Vec<Row>| {
        let new = next;
        next += 1;
        ops.push(Op::Create { new, parent, index: None, rows });
        new
    };
    let root =
        create(&mut ops, Target::Root, vec![row(Transform::at(origin)), name(&blobs, &mut used, tower::names::ROOT)]);
    tower::ops(Target::New(root), standing, (origin, tower::parked(origin)), &blobs, &mut used, &mut ops, &mut create);
    let tx = Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: Some("Tower game (disposable genesis)".into()),
        preconditions: Vec::new(),
        ops,
        blobs: used,
    };
    w.set_member(MemberKey::LOGIC, perm::EDITOR);
    let (outcome, mut w) = w.dry_run_draft_state(Frame(0), &draft_in("pe.m1.tower.chain", line, seed), &tx);
    assert!(matches!(outcome, Outcome::Applied { .. }), "the tower transaction was refused: {outcome:?}");
    w.set_member(MemberKey::LOGIC, 0);
    w
}

/// A body that moves, of this friction and density.
fn moving(friction: f32, density: f32) -> RigidBody {
    RigidBody { friction, density, ..RigidBody::DYNAMIC_DEFAULT }
}

/// The templates' body.
fn template_body() -> RigidBody {
    moving(0.6, TEMPLATE_DENSITY)
}

/// The plane's one transaction: `Plane`, its floor, lamp and course; `Spawned`; `Templates` and its templates. New index 0
/// is `Plane`; the rest follow in op order.
fn plane_transaction(blobs: &BlobStore, origin: Pos) -> Transaction {
    use plane_names as n;
    let mut used = Vec::new();
    let mut ops = Vec::new();
    let mut next = 0u32;
    let mut create = |ops: &mut Vec<Op>, parent: Target, rows: Vec<Row>| {
        let new = next;
        next += 1;
        ops.push(Op::Create { new, parent, index: None, rows });
        new
    };
    let plane = create(&mut ops, Target::Root, vec![row(Transform::at(origin)), name(blobs, &mut used, n::ROOT)]);
    let half = (PLANE_SIDE / 2.0) as f32;
    let mut rows = vec![row(Transform::local([0.0, -0.5, 0.0])), name(blobs, &mut used, n::FLOOR)];
    rows.extend(static_box([half, 0.5, half], [0.42, 0.44, 0.46]));
    create(&mut ops, Target::New(plane), rows);
    let lamp =
        Light { kind: light_kind::POINT, intensity: 80.0, range: 16.0, color: [1.0, 0.95, 0.85], ..Light::default() };
    create(
        &mut ops,
        Target::New(plane),
        vec![row(Transform::local([0.0, 3.0, 0.0])), name(blobs, &mut used, n::LAMP), row(lamp)],
    );
    course::ops(Target::New(plane), blobs, &mut used, &mut ops, &mut create);
    create(&mut ops, Target::Root, vec![row(Transform::at(origin)), name(blobs, &mut used, n::SPAWNED)]);
    let parked = origin.checked_add(Offset([0.0, -TEMPLATES_DEPTH, 0.0])).expect("the template folder fits");
    let folder = create(&mut ops, Target::Root, vec![row(Transform::at(parked)), name(blobs, &mut used, n::TEMPLATES)]);
    let under = Target::New(folder);
    let (b, r, c) = (f64::from(BOX_HALF), f64::from(SPHERE_R), f64::from(CAPSULE_R + CAPSULE_HALF));
    let singles = [
        (n::BOX, [-1.5, b, 0.0], [0.85, 0.2, 0.15], shape_kind::BOX, [BOX_HALF; 3]),
        (n::SPHERE, [-0.5, r, 0.0], [0.2, 0.45, 0.9], shape_kind::SPHERE, [SPHERE_R, 0.0, 0.0]),
        (n::CAPSULE, [0.5, c, 0.0], [0.2, 0.7, 0.3], shape_kind::CAPSULE, [CAPSULE_R, CAPSULE_HALF, 0.0]),
    ];
    for (label, at, rgb, kind, size) in singles {
        let rows = vec![row(Transform::local(at)), name(blobs, &mut used, label)];
        create(&mut ops, under, with(rows, thing(kind, size, rgb, template_body())));
    }
    let stack = create(&mut ops, under, vec![row(Transform::local([1.5, 0.0, 0.0])), name(blobs, &mut used, n::STACK)]);
    let side = 2.0 * f64::from(STACK_HALF) + STACK_GAP;
    for k in 0..n::STACK_BOXES {
        let rows = vec![
            row(Transform::local([0.0, f64::from(STACK_HALF) + STACK_GAP + k as f64 * side, 0.0])),
            name(blobs, &mut used, &format!("{}{}", n::STACK_BOX_PREFIX, k + 1)),
        ];
        let stacked = thing(shape_kind::BOX, [STACK_HALF; 3], [0.95, 0.6, 0.15], template_body());
        create(&mut ops, Target::New(stack), with(rows, stacked));
    }
    // The heavy templates, after the stack so that every earlier object keeps its id, spaced along +x in the folder.
    let mut x = 3.0;
    for (label, half, density, rgb) in HEAVY {
        x += f64::from(half[0]);
        let rows = vec![row(Transform::local([x, f64::from(half[1]), 0.0])), name(blobs, &mut used, label)];
        create(&mut ops, under, with(rows, thing(shape_kind::BOX, half, rgb, moving(HEAVY_FRICTION, density))));
        x += f64::from(half[0]) + 1.0;
    }
    // The mid-weight templates, after the heavy ones so that every earlier object keeps its id; each stands on its
    // lowest point (a capsule's is its radius plus its half segment below the centre).
    for (label, kind, size, density, rgb) in MID {
        x += f64::from(size[0]);
        let up = if kind == shape_kind::CAPSULE { size[0] + size[1] } else { size[1] };
        let rows = vec![row(Transform::local([x, f64::from(up), 0.0])), name(blobs, &mut used, label)];
        create(&mut ops, under, with(rows, thing(kind, size, rgb, moving(MID_FRICTION, density))));
        x += f64::from(size[0]) + 1.0;
    }
    // The world's limits, on a root of their own and as the last op, so the course's and the templates' objects
    // keep their ids (@world-model).
    let limits = crate::components::Limits { max_shapes: crate::edit::MAX_SHAPES as u32 };
    let access = crate::components::Access::default();
    create(
        &mut ops,
        Target::Root,
        vec![row(Transform::at(origin)), name(blobs, &mut used, n::SETTINGS), row(limits), row(access)],
    );
    Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: Some("M1 plane (disposable genesis)".into()),
        preconditions: Vec::new(),
        ops,
        blobs: used,
    }
}

fn row<T: Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

fn name(blobs: &BlobStore, used: &mut Vec<BlobRef>, text: &str) -> Row {
    let r = blobs.put(text.as_bytes());
    if !used.contains(&r) {
        used.push(r);
    }
    row(Name { text: r })
}

/// `rows` and then `more`.
fn with(mut rows: Vec<Row>, more: impl IntoIterator<Item = Row>) -> Vec<Row> {
    rows.extend(more);
    rows
}

/// A solid part of a body above it, drawn as it is shaped, in a colour of its own.
fn part(kind: u32, size: [f32; 3], rgb: [f32; 3]) -> [Row; 4] {
    let mesh = BuiltinMesh::of_shape(kind).expect("a primitive").blob();
    let [material, standard] = colour(rgb);
    [
        row(Collider { kind, size, ..Collider::default() }),
        row(Renderer { mesh, size, ..Renderer::default() }),
        material,
        standard,
    ]
}

/// [`part`] with a body of its own.
fn thing(kind: u32, size: [f32; 3], rgb: [f32; 3], body: RigidBody) -> [Row; 5] {
    let [collider, renderer, material, standard] = part(kind, size, rgb);
    [collider, renderer, material, standard, row(body)]
}

fn static_box(half: [f32; 3], rgb: [f32; 3]) -> [Row; 5] {
    thing(shape_kind::BOX, half, rgb, RigidBody::STATIC_DEFAULT)
}

/// A plain material, on the object that uses it.
fn colour([r, g, b]: [f32; 3]) -> [Row; 2] {
    [row(Material::default()), row(Standard { color: [r, g, b, 1.0], roughness: 0.6, ..Standard::default() })]
}

/// The ball colours, cycled.
const PALETTE: [[f32; 3]; 6] =
    [[0.85, 0.15, 0.15], [0.95, 0.65, 0.1], [0.95, 0.9, 0.2], [0.2, 0.7, 0.3], [0.2, 0.45, 0.9], [0.6, 0.3, 0.8]];

/// The preset's one transaction: the pit's root, its floor, four walls and lamp, then the balls, each a `Create`
/// under the root. New index 0 is the root; the rest follow in op order.
fn transaction(seed: u64, blobs: &BlobStore, origin: Pos, balls: usize) -> Transaction {
    let mut used = Vec::new();
    let mut ops = Vec::new();
    let mut next = 0u32;
    let mut create = |ops: &mut Vec<Op>, parent: Target, rows: Vec<Row>| {
        let new = next;
        next += 1;
        ops.push(Op::Create { new, parent, index: None, rows });
        new
    };
    let root = create(&mut ops, Target::Root, vec![row(Transform::at(origin)), name(blobs, &mut used, names::ROOT)]);
    let under = Target::New(root);
    let (w, h) = (PIT_W, WALL_H);
    let mut rows = vec![row(Transform::local([0.0, -0.5, 0.0])), name(blobs, &mut used, names::FLOOR)];
    rows.extend(static_box([2.0, 0.5, 2.0], [0.35, 0.35, 0.38]));
    create(&mut ops, under, rows);
    let walls: [([f64; 3], [f32; 3]); 4] = [
        ([w + 0.1, h, 0.0], [0.1, h as f32, (w + 0.2) as f32]),
        ([-w - 0.1, h, 0.0], [0.1, h as f32, (w + 0.2) as f32]),
        ([0.0, h, w + 0.1], [(w + 0.2) as f32, h as f32, 0.1]),
        ([0.0, h, -w - 0.1], [(w + 0.2) as f32, h as f32, 0.1]),
    ];
    for (k, (p, half)) in walls.into_iter().enumerate() {
        let mut rows = vec![row(Transform::local(p)), name(blobs, &mut used, names::WALLS[k])];
        rows.extend(static_box(half, [0.55, 0.5, 0.45]));
        create(&mut ops, under, rows);
    }
    let lamp =
        Light { kind: light_kind::POINT, intensity: 40.0, range: 8.0, color: [1.0, 0.95, 0.85], ..Light::default() };
    create(
        &mut ops,
        under,
        vec![row(Transform::local([0.0, 2.5, 0.0])), name(blobs, &mut used, names::LAMP), row(lamp)],
    );
    // The old prototype's layout: rows of 16 across the pit, layered upwards, with a small jitter (here from the
    // seed too) so the pile settles unevenly.
    let spacing = 2.0 * w / BALLS_PER_ROW as f64;
    let phase = (seed % 1_000_003) as f64;
    for i in 0..balls {
        let (ix, iz, iy) =
            (i % BALLS_PER_ROW, (i / BALLS_PER_ROW) % BALLS_PER_ROW, i / (BALLS_PER_ROW * BALLS_PER_ROW));
        let jitter = ((i as f64 + phase) * 0.618_034).fract() * 0.02 - 0.01;
        let p = [
            -w + spacing * (ix as f64 + 0.5) + jitter,
            BALL_R + 0.01 + iy as f64 * (2.0 * BALL_R + 0.01),
            -w + spacing * (iz as f64 + 0.5) - jitter,
        ];
        let body = RigidBody { rolling_resistance: 0.2, density: BALL_DENSITY, ..RigidBody::DYNAMIC_DEFAULT };
        let mut rows = vec![row(Transform::local(p)), name(blobs, &mut used, &format!("{}{i}", names::BALL_PREFIX))];
        rows.extend(thing(shape_kind::SPHERE, [BALL_R as f32, 0.0, 0.0], PALETTE[i % PALETTE.len()], body));
        create(&mut ops, under, rows);
    }
    // Who may join by address, on a root of its own and as the last op, so the pit's objects keep their ids.
    let access = crate::components::Access::default();
    create(
        &mut ops,
        Target::Root,
        vec![row(Transform::at(origin)), name(blobs, &mut used, names::SETTINGS), row(access)],
    );
    Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: Some("M1 ball pit (disposable genesis)".into()),
        preconditions: Vec::new(),
        ops,
        blobs: used,
    }
}

/// Where a member's hands start, relative to the spawn point: left, then right.
pub(crate) const HAND_OFFSETS: [[f64; 3]; 2] = [[-0.25, 1.2, 0.3], [0.25, 1.2, 0.3]];

/// The spacing of the spawn slots along the row just outside the pit's near wall.
const SLOT_SPACING: f64 = 0.6;

/// Slot `i`'s feet: `origin + (0.6 i, 0, 1.5)`, the row genesis admits its members along ([`m1_session`]).
fn slot_feet(origin: Pos, i: usize) -> Pos {
    origin.checked_add(Offset([SLOT_SPACING * i as f64, 0.0, 1.5])).unwrap_or(origin)
}

/// The name of the object members arrive at (world-model.md 2.4): a top-level object so named puts the arrival row at
/// its own place, `(0.6 i, 0, 0)` from it, instead of 1.5 m ahead of the origin. A physical marker the domain's owner
/// can move like any object (the home courtyard has one on the court floor); where several exist, the lowest id's.
pub const ARRIVAL: &str = "Arrival";

/// The world's [`ARRIVAL`] object. It goes over every name.
pub(crate) fn arrival_marker(w: &World) -> Option<ObjectId> {
    // A part has the marker too (`World::arrival_objects`).
    w.places().arrivals().filter(|&id| w.store.unrecorded(|| w.store.parent(id)).is_none()).min()
}

/// The feet of the slots in `w`, by their number: along the row at the arrival object, if the world has one ([`ARRIVAL`]),
/// else [`slot_feet`] at the origin.
fn slots(w: &World) -> impl Fn(usize) -> Pos + use<> {
    let marker = arrival_marker(w).and_then(|id| w.store.world_transform(id)).map(|t| t.pos);
    let origin = w.origin;
    move |i| match marker {
        Some(at) => at.checked_add(Offset([SLOT_SPACING * i as f64, 0.0, 0.0])).unwrap_or(at),
        None => slot_feet(origin, i),
    }
}

/// How far above or below where a slot's hands start a hand may be and still take it, m. Who is a floor higher or flies over
/// it doesn't; and a machine that has the place around the slot knows every hand that counts.
pub(crate) const SLOT_HEIGHT: f64 = 3.0;

/// Whether a hand at `hand` takes the slot whose feet are `feet`: it is horizontally (x, z) closer than half the
/// spacing to the midpoint of where that slot's two hands start, and within [`SLOT_HEIGHT`] of them. A hand takes at most one
/// slot that way.
fn takes(hand: Pos, feet: Pos) -> bool {
    let mid = [(HAND_OFFSETS[0][0] + HAND_OFFSETS[1][0]) / 2.0, (HAND_OFFSETS[0][2] + HAND_OFFSETS[1][2]) / 2.0];
    let d = hand - feet;
    let (dx, dz) = (d.0[0] - mid[0], d.0[2] - mid[1]);
    let r = SLOT_SPACING / 2.0;
    dx * dx + dz * dz < r * r && (d.0[1] - HAND_OFFSETS[0][1]).abs() < SLOT_HEIGHT
}

impl World {
    /// Where a member admitted now stands (world-model.md 2.4, @engine-architect): the feet of the
    /// lowest slot along the genesis row (at the [`ARRIVAL`] object, if the world has one) that no current member's hand takes ([`takes`]). A function of the world
    /// alone, since the hands' poses are hashed state, so every replica applying an `Admit` at the same frame admits
    /// at the same spot; it keeps no counter, so it changes no root. A leaver's slot comes free when its hands go,
    /// and a slot someone's tracked hands still crowd is skipped. `n` hands take at most `n` slots, so one of the
    /// first `n + 1` is free.
    pub fn join_spawn(&self) -> Pos {
        let hands = self.hands_at();
        let feet = slots(self);
        (0..=hands.len())
            .map(&feet)
            .find(|&feet| !hands.iter().any(|&(_, h)| takes(h, feet)))
            .unwrap_or_else(|| feet(hands.len()))
    }

    /// The first slot, whether it is free or not.
    pub(crate) fn first_slot(&self) -> Pos {
        slots(self)(0)
    }

    fn hands_at(&self) -> Vec<(ObjectId, Pos)> {
        let s = &self.store;
        // In a part: `arrival_spot` asks whether those that count are here.
        s.iter::<Hand>().filter_map(|(id, _)| s.world_transform(id).map(|t| (id, t.pos))).collect()
    }

    /// [`Self::join_spawn`], if this machine has what it takes to say so (3.5a): what marks the place, and every slot up to the
    /// free one with what is around it, none of it a guess. In a whole world always. Where players have bodies, their hands lie in the
    /// bodies' cells, so the small ones don't count ([`Self::least_for_arrivals`]).
    pub fn arrival_spot(&self) -> Option<Pos> {
        let at = self.join_spawn();
        let open = self.open();
        if self.here().is_all() && open.is_empty() {
            return Some(at);
        }
        if open.arrivals.is_some() || arrival_marker(self).is_some_and(|m| open.things.contains_key(&m)) {
            return None;
        }
        let guessed: Vec<Pos> =
            self.hands_at().into_iter().filter(|(id, _)| open.things.contains_key(id)).map(|(_, h)| h).collect();
        let least = self.least_for_arrivals();
        let known = |feet: Pos| {
            let r = SLOT_SPACING / 2.0;
            let corner = |s: f64| {
                feet.checked_add(Offset([s * r, HAND_OFFSETS[0][1] + s * SLOT_HEIGHT, HAND_OFFSETS[0][2] + s * r]))
            };
            matches!((corner(-1.0), corner(1.0)), (Ok(lo), Ok(hi))
                if self.here().around_from(lo, hi, least).is_here() && !self.open_around(&lo, &hi, least))
                && !guessed.iter().any(|&h| takes(h, feet))
        };
        let feet = slots(self);
        let mut upto = (0..).map(feet);
        upto.by_ref().take_while(|&f| f != at).chain([at]).all(known).then_some(at)
    }

    /// The admission of `member`, with the table as their entry left it (`None`: it stays). Where players have bodies it only
    /// records them: the body comes in by an entry of their own ([`crate::arrive`]). Where they have hands alone, those are made
    /// where members arrive now ([`Self::join_spawn`]); on a machine that can't say where that is ([`Self::arrival_spot`]), or
    /// doesn't have the hands of one who is a member already, they are elsewhere and come with their cell.
    pub fn arrive(
        &mut self,
        line: LineId,
        member: MemberKey,
        gov: Option<pe_seams::GovTable>,
        frame: Frame,
    ) -> Result<Admitted, crate::WorldError> {
        let was = self.members.contains_key(&member);
        let theirs = || {
            // In a part: that is the question: whether they are here.
            self.store.iter::<Hand>().any(|(_, h)| h.owner == member)
        };
        let bodies = self.store.registry().get(crate::components::ids::PLAYER).is_some();
        let sure = !bodies && (self.here().is_all() || if was { theirs() } else { self.arrival_spot().is_some() });
        match gov {
            Some(gov) if sure => return self.admission_by(gov, line, member, frame, self.join_spawn()),
            None if sure => return self.admission(line, member, 0, frame, self.join_spawn()),
            Some(gov) => self.record_by(gov, member),
            None if !was => return Err(crate::WorldError::NoRole(member)),
            None => {}
        }
        Ok(Admitted { hands: None, spawn_failed: None })
    }

    /// The M1 marker (`Some(m1_line())`) if this world was made by M1's disposable genesis code ([`ball_pit`]).
    pub fn m1_marker(&self) -> Option<LineId> {
        self.m1_marker
    }

    /// A member's join taking effect at `frame` (section 8): world logic records the member with `perms` and creates
    /// its two hands, owned by its key, with ids `ObjectId::hand(line, member, side, frame)`, as roots near `spawn`.
    /// Every replica calls it at the same frame (it is not an edit, since no edit writes a `Hand` row, 7.6). Returns
    /// the hands, left then right.
    ///
    /// **A player body** (8.2), in a world whose preset registered [`Player`] (the plane): the member also gets a body,
    /// `ObjectId::body(line, member, 0, frame)`, a root with its feet at `spawn`, owned by its key: the avatar root
    /// (3.5). Its hands are its children, at the same offsets from the feet. A world without `Player` (the ball pit)
    /// makes root hands as before, so its roots do not change.
    ///
    /// A rejoin at a later frame makes new hands (and a new body; the ids include the frame), once [`World::leave`]
    /// has removed the old ones.
    ///
    /// **A returning member** (F3's n = 2 branch, world-model.md 8; @diverge-eng's design v5, L3): a key that is
    /// already a member of this world keeps its permissions, its hands and what they hold. Only a hand side it lacks
    /// is created, with this admission's id; one with both hands changes nothing, and the hands it had are returned.
    /// A branch removes no member, so B's admission on the new line finds B's rows from the old one. pe-agree's
    /// epoch, not the world, decides whether a key votes.
    ///
    /// All or nothing: an `Err` (an id already taken, a spawn out of range, a refused write, or [`crate::WorldError::NoRole`])
    /// changes nothing, not even the member table. For setting a world up (genesis, demos, tests). An admission the
    /// agreed log carries goes through [`World::admission`], which records the member whatever the spawn does.
    pub fn admit(
        &mut self,
        line: LineId,
        member: MemberKey,
        perms: u32,
        frame: Frame,
        spawn: Pos,
    ) -> Result<[ObjectId; 2], crate::WorldError> {
        let (w, ids) = self.spawn_member(line, member, perms, frame, spawn)?;
        if let Some(w) = w {
            *self = w;
        }
        Ok(ids)
    }

    /// An admission the agreed log carries (M2 F4b, @ticket:primordial-engine/m2-f4-membership-by-stamp-admit-leave-kick-take-e):
    /// [`World::admit`], except that the member is recorded whatever its spawn does, so the member table is a function
    /// of the governance entries alone, as pe-seams' membership fold reads it (@world-chunks' proposal). The body and
    /// hands stay all or nothing: when they can't be made (an id already taken, a spawn out of range, a refused write),
    /// the world gets none of them, the member row is written (a returning key keeps its own), and the report says
    /// why. Such a member is a member like any other, without hands until a later admission makes the sides it lacks
    /// (as for any returning key), or until it leaves. `Err` only for [`crate::WorldError::NoRole`], which changes nothing.
    pub fn admission(
        &mut self,
        line: LineId,
        member: MemberKey,
        perms: u32,
        frame: Frame,
        spawn: Pos,
    ) -> Result<Admitted, crate::WorldError> {
        let before = (!self.members.contains_key(&member)).then(|| self.members.clone());
        let admitted = self.admission_of(line, member, perms, frame, spawn)?;
        if let Some(before) = before {
            self.members_changed_from(before);
        }
        Ok(admitted)
    }

    /// [`World::admission`] of a player a membership entry lets in: the table as that entry left it, with their row, and
    /// then their body and hands.
    pub fn admission_by(
        &mut self,
        gov: pe_seams::GovTable,
        line: LineId,
        member: MemberKey,
        frame: Frame,
        spawn: Pos,
    ) -> Result<Admitted, crate::WorldError> {
        self.record_by(gov, member);
        self.admission_of(line, member, 0, frame, spawn)
    }

    /// The table becomes `gov`, in which `member` has a row.
    fn record_by(&mut self, gov: pe_seams::GovTable, member: MemberKey) {
        let before = (!self.members.contains_key(&member)).then(|| self.members.clone());
        self.set_gov(gov);
        if let Some(before) = before {
            self.members_changed_from(before);
        }
    }

    /// [`World::admission`]'s work.
    fn admission_of(
        &mut self,
        line: LineId,
        member: MemberKey,
        perms: u32,
        frame: Frame,
        spawn: Pos,
    ) -> Result<Admitted, crate::WorldError> {
        match self.spawn_member(line, member, perms, frame, spawn) {
            Ok((w, ids)) => {
                if let Some(w) = w {
                    *self = w;
                }
                Ok(Admitted { hands: Some(ids), spawn_failed: None })
            }
            Err(e @ crate::WorldError::NoRole(_)) => Err(e),
            Err(e) => {
                // A returning key keeps its own row (and the map isn't copied for it).
                if !self.members.contains_key(&member) {
                    self.set_member_since(member, perms, frame);
                }
                Ok(Admitted { hands: None, spawn_failed: Some(e) })
            }
        }
    }

    /// [`World::admit`]'s work on a copy: the world with the member recorded and its missing body and hands made,
    /// or `None` when a returning key already has them all, and the hands, left then right. `Err` leaves `self` as
    /// it was.
    pub(crate) fn spawn_member(
        &self,
        line: LineId,
        member: MemberKey,
        perms: u32,
        frame: Frame,
        spawn: Pos,
    ) -> Result<(Option<World>, [ObjectId; 2]), crate::WorldError> {
        let returning = self.members.get(&member).copied();
        if returning.is_none() && perms == 0 {
            return Err(crate::WorldError::NoRole(member));
        }
        let bodies = self.store.registry().get(crate::components::ids::PLAYER).is_some();
        let had_body = if bodies && returning.is_some() {
            // In a part: called only for a member whose body is here, or a new one (`arrive`).
            self.store.iter::<Player>().filter(|(_, p)| p.owner == member).map(|(b, _)| b).min()
        } else {
            None
        };
        let body = bodies.then(|| had_body.unwrap_or_else(|| ObjectId::body(line, member, 0, frame)));
        if let Some(b) = body
            && had_body.is_none()
            && self.store.exists(b)
        {
            return Err(crate::WorldError::Duplicate(b));
        }
        let mut had: [Option<ObjectId>; 2] = [None, None];
        if returning.is_some() {
            // In a part: as their body.
            for (id, h) in self.store.iter::<Hand>() {
                if h.owner == member
                    && let Some(slot) = had.get_mut(h.side as usize)
                {
                    *slot = Some(slot.map_or(id, |s: ObjectId| s.min(id)));
                }
            }
        }
        let ids = [0u8, 1].map(|side| had[side as usize].unwrap_or_else(|| ObjectId::hand(line, member, side, frame)));
        for (side, id) in ids.into_iter().enumerate() {
            if had[side].is_none() && self.store.exists(id) {
                return Err(crate::WorldError::Duplicate(id));
            }
        }
        let place = |side: usize| {
            spawn
                .checked_add(Offset(HAND_OFFSETS[side]))
                .map_err(|_| crate::WorldError::Store(pe_core::Error::OutOfRange { object: ids[side] }))
        };
        // A returning key with its body and both hands needs no spawn, so no spawn point is checked for it
        // (@neon-reviewer's Low 2).
        if had.iter().all(Option::is_some) && body.is_none_or(|_| had_body.is_some()) {
            return Ok((None, ids));
        }
        let places = [place(0)?, place(1)?];
        // Everything that can refuse was checked above, so the writes below cannot fail; they go to a copy anyway,
        // swapped in only when all succeed, so an `Err` never leaves a member with one hand (@chunks-reviewer's Low 1).
        let mut w = self.clone();
        if let Some(b) = body
            && had_body.is_none()
        {
            w.create(b, None, MemberKey::LOGIC, crate::GENESIS)?;
            w.insert(b, Transform::at(spawn))?;
            w.insert(b, Player { owner: member, prev_feet: (spawn - Pos::ORIGIN).0, ..Player::default() })?;
            w.insert(b, SimSize { metres: 1.0 })?;
            // Its drawn shape (8.2): a capsule child with no `Body`, so never physical; pe-physics builds the player's
            // own capsule from its tuning. It is what the view draws of another player.
            let shape = ObjectId::body(line, member, 1, frame);
            if w.store.exists(shape) {
                return Err(crate::WorldError::Duplicate(shape));
            }
            w.create(shape, Some(b), MemberKey::LOGIC, crate::GENESIS)?;
            w.insert(shape, Transform { pos: [0.0, BODY_SHAPE_UP, 0.0], ..Transform::IDENTITY })?;
            let size = [BODY_SHAPE_R, BODY_SHAPE_HALF, 0.0];
            w.insert(shape, Collider { kind: shape_kind::CAPSULE, size, ..Collider::default() })?;
            w.insert(shape, Renderer { mesh: BuiltinMesh::Capsule.blob(), size, ..Renderer::default() })?;
            w.insert(shape, Material::default())?;
            w.insert(shape, Standard { color: BODY_SHAPE_COLOR, roughness: 0.8, ..Standard::default() })?;
        }
        for (side, (id, at)) in ids.into_iter().zip(places).enumerate() {
            if had[side].is_some() {
                continue;
            }
            w.create(id, body, MemberKey::LOGIC, crate::GENESIS)?;
            match body {
                Some(_) => w.insert(id, Transform { pos: HAND_OFFSETS[side], ..Transform::IDENTITY })?,
                None => w.insert(id, Transform::at(at))?,
            }
            // Its player's strength, by the world's kind of player (6.6, config item 9). A member that comes back keeps
            // the hands it had; the kind can't have changed.
            let strength = w.player_kind.strength();
            w.insert(id, Hand { owner: member, side: side as u32, strength, ..Hand::default() })?;
            w.insert(id, SimSize { metres: 1.0 })?;
        }
        if returning.is_none() {
            w.set_member_since(member, perms, frame);
        }
        Ok((Some(w), ids))
    }
}

/// What [`World::admission`] did: the member's hands, left then right, or `None` with why its body and hands
/// couldn't be made (the member is recorded either way).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admitted {
    pub hands: Option<[ObjectId; 2]>,
    pub spawn_failed: Option<crate::WorldError>,
}

/// The first object named `name` in a depth-first walk of the world's roots and their subtrees, children in their
/// order. How tests, the harness and examples find the preset's objects, never by id.
pub fn find(world: &World, name: &str) -> Option<ObjectId> {
    let snap = world.snapshot(world.frame());
    let mut stack: Vec<ObjectId> = snap.roots();
    stack.reverse();
    while let Some(id) = stack.pop() {
        if snap.name(id).as_deref() == Some(name) {
            return Some(id);
        }
        let mut kids = snap.children(id);
        kids.reverse();
        stack.extend(kids);
    }
    None
}
