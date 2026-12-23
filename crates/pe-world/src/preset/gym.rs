//! The gym: the test world of the physics-based player ([`crate::PlayerKind::Physical`]). The plane as it is, with its
//! course and its templates to spawn, and in the open ground ahead of the spawn row the things such a player's strength
//! is judged by: a row of crates either side of what one hand and two hands lift ([`CRATES`]), a plank, a heavy ball
//! that rolls away underfoot, and small balls to walk through.

use pe_core::{Frame, LineId, MemberKey, Pos};
use pe_seams::Outcome;
use pe_sim::Transform;

use super::{colour, draft_in, dynamic_body_with, name, plane_on, row};
use crate::components::{BlobRef, Shape, shape_kind};
use crate::edit::{Actor, Op, Row, Target, Transaction};
use crate::player::PlayerKind;
use crate::world::{BlobStore, World, perm};

/// The crates, lightest first: each one's name, side in metres and mass in kg. A hand of 1,500 N lifts about 150 kg and
/// two on one crate about 300.
pub const CRATES: [(&str, f32, f32); 6] = [
    ("Crate 5 kg", 0.3, 5.0),
    ("Crate 20 kg", 0.4, 20.0),
    ("Crate 60 kg", 0.6, 60.0),
    ("Crate 120 kg", 0.7, 120.0),
    ("Crate 200 kg", 0.8, 200.0),
    ("Crate 400 kg", 1.0, 400.0),
];
/// The plank's name, half extents and mass: 2.4 m long and light enough to swing.
pub const PLANK: (&str, [f32; 3], f32) = ("Plank", [1.2, 0.03, 0.15], 12.0);
/// The heavy ball's name, radius and mass: the tower game's cannonball.
pub const HEAVY_BALL: (&str, f32, f32) = ("Heavy ball", 0.15, 99.0);
/// The small balls' name, how many, their radius and mass: the ball pit's.
pub const SMALL_BALLS: (&str, usize, f32, f32) = ("Small ball", 15, 0.06, 0.018);

const FRICTION: f32 = 0.6;

/// The gym on `line` at `origin` ([`plane_on`]'s arguments, and its conditions). Its players are physics-based, set
/// before the first member is admitted, so their hands are made with that kind's strength.
pub fn gym_on(line: LineId, seed: u64, blobs: BlobStore, origin: Pos) -> World {
    let mut w = plane_on(line, seed, blobs.clone(), origin);
    w.set_player_kind(PlayerKind::Physical);
    let tx = transaction(&blobs, origin);
    w.set_member(MemberKey::LOGIC, perm::EDITOR);
    let (outcome, mut w) = w.dry_run_draft_state(Frame(0), &draft_in("pe.a4.gym.chain", line, seed), &tx);
    assert!(matches!(outcome, Outcome::Applied { .. }), "the gym's transaction was refused: {outcome:?}");
    w.set_member(MemberKey::LOGIC, 0);
    w
}

/// A dynamic body of `mass` kg: its density comes from its volume `m3`.
fn thing(kind: u32, size: [f32; 3], m3: f32, mass: f32, at: [f64; 3], label: Row, rgb: [f32; 3]) -> Vec<Row> {
    let shape = Shape { kind, density: mass / m3, size, ..Shape::default() };
    vec![row(Transform::local(at)), label, colour(rgb), dynamic_body_with(FRICTION), row(shape)]
}

/// One transaction: a root `Gym` at `origin`, and everything under it on the floor, within the course's
/// [`super::course::GRID_CLEAR`].
fn transaction(blobs: &BlobStore, origin: Pos) -> Transaction {
    let mut used: Vec<BlobRef> = Vec::new();
    let rows = vec![row(Transform::at(origin)), name(blobs, &mut used, ROOT)];
    let mut ops = vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }];
    let mut add = |rows: Vec<Row>| {
        let new = ops.len() as u32;
        ops.push(Op::Create { new, parent: Target::New(0), index: None, rows });
    };
    let sphere = |r: f32| 4.0 / 3.0 * std::f32::consts::PI * r * r * r;
    for (i, (label, side, mass)) in CRATES.into_iter().enumerate() {
        let half = side / 2.0;
        let at = [-4.0 + 1.5 * i as f64, f64::from(half), -4.5];
        let shade = 0.75 - 0.1 * i as f32;
        let rgb = [shade, shade * 0.75, shade * 0.45];
        add(thing(shape_kind::BOX, [half; 3], side * side * side, mass, at, name(blobs, &mut used, label), rgb));
    }
    let (label, half, mass) = PLANK;
    let m3 = 8.0 * half[0] * half[1] * half[2];
    let label = name(blobs, &mut used, label);
    add(thing(shape_kind::BOX, half, m3, mass, [-2.0, f64::from(half[1]), -6.5], label, [0.72, 0.56, 0.34]));
    let (label, r, mass) = HEAVY_BALL;
    let label = name(blobs, &mut used, label);
    add(thing(shape_kind::SPHERE, [r, 0.0, 0.0], sphere(r), mass, [1.0, f64::from(r), -6.5], label, [0.2, 0.2, 0.23]));
    let (label, count, r, mass) = SMALL_BALLS;
    for i in 0..count {
        let at = [3.0 + 0.25 * (i % 5) as f64, f64::from(r), -6.0 - 0.25 * (i / 5) as f64];
        let label = name(blobs, &mut used, label);
        add(thing(shape_kind::SPHERE, [r, 0.0, 0.0], sphere(r), mass, at, label, [0.85, 0.35, 0.2]));
    }
    Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: Some("The gym (disposable genesis)".into()),
        preconditions: Vec::new(),
        ops,
        blobs: used,
    }
}

/// The root everything here is under.
pub const ROOT: &str = "Gym";
