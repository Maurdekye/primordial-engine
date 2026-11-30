//! The tower-and-cannon game's towers (pe-world `preset::tower`) on the replica's own body path, as a session builds
//! them: each tower stands still on the base, a player can stand on its top pieces, and a cannonball from the deck
//! knocks the jenga tower down, the same on 1 and 4 workers.

use pe_physics::{BodyDesc, BodyKind, Geometry, ObjectId, PLAYER, PhysicsConfig, PhysicsWorld, ShapeDesc};
use pe_replica::PeWorld;
use pe_replica::bodies::desc;
use pe_replica::world::WorldModel;
use pe_seams::{DomainId, Frame, LineId, Pos};
use pe_world::BlobStore;
use pe_world::preset::tower::{self, BASE_AT, BASE_HALF, DECK_AT, DECK_HALF, Kind, names};
use pe_world::preset::{find, tower_on};

/// The shot: level, straight at the base, 25 m/s.
const LAUNCH: [f32; 3] = [0.0, 0.0, 25.0];

const LINE: LineId = LineId(pe_seams::Hash([9; 32]));

/// A physics world built from the tower world with `kind` standing, its tower's pieces, and the cannonball template's
/// id when `with_ball`.
fn build(kind: Kind, workers: i32, with_ball: bool) -> (PhysicsWorld, Vec<ObjectId>, Option<ObjectId>) {
    let world = tower_on(LINE, 3, BlobStore::default(), Pos::ORIGIN, Some(kind));
    let standing = find(&world, names::TOWER).expect("the tower");
    let ball = find(&world, names::CANNONBALL).expect("the cannonball template");
    let snap = world.snapshot(world.frame());
    let mut pieces = snap.children(standing);
    pieces.sort();
    let pe = PeWorld::new(world, DomainId(0));
    let settings = pe.settings();
    let config =
        PhysicsConfig { gravity: settings.gravity, ..PhysicsConfig::engine() }.with_tick_rate(60).expect("60 Hz");
    let mut pw = PhysicsWorld::new(config).expect("a world");
    pw.set_workers(workers);
    for id in pe.physical() {
        if let Ok(Some(row)) = pe.body(id) {
            pw.add_body(id, &desc(&row, settings.origin)).expect("a body");
        }
    }
    let ball = with_ball.then_some(ball);
    (pw, pieces, ball)
}

fn run(pw: &mut PhysicsWorld, frames: usize) {
    for _ in 0..frames {
        pw.step(1.0 / 60.0).expect("a step");
    }
}

fn at(pw: &PhysicsWorld, id: ObjectId) -> [f64; 3] {
    pw.pose(id).expect("a pose").position
}

#[test]
fn every_tower_stands_still_on_the_base() {
    for kind in Kind::ALL {
        let (mut pw, pieces, _) = build(kind, 1, false);
        let start: Vec<_> = pieces.iter().map(|&p| at(&pw, p)).collect();
        run(&mut pw, 120);
        let settled: Vec<_> = pieces.iter().map(|&p| at(&pw, p)).collect();
        run(&mut pw, 60);
        let dist =
            |a: [f64; 3], b: [f64; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        for (i, &p) in pieces.iter().enumerate() {
            let end = at(&pw, p);
            // Contacts settle by a few millimetres first (Box3D's slop), then nothing moves.
            assert!(dist(end, start[i]) < 0.01, "{kind:?} piece {i} sank or slid {} mm", dist(end, start[i]) * 1000.0);
            assert!(dist(end, settled[i]) < 0.0005, "{kind:?} piece {i} still moves after 2 s");
        }
    }
}

#[test]
fn a_player_can_stand_on_every_towers_top() {
    // A dynamic body lighter than the mover's heavy mass is shoved, not stood on (pe-physics `PLAYER`).
    for kind in Kind::ALL {
        let ps = tower::pieces(kind);
        let top = tower::height(kind);
        for p in ps.iter().filter(|p| (p.at[1] + f64::from(p.half[1]) - top).abs() < 1e-9) {
            assert!(p.mass() >= PLAYER.heavy_mass, "{kind:?}: a top piece weighs {} kg", p.mass());
        }
    }
}

/// The cannonball a script's launch would make (G3): the template's ball as a live body at the deck's front, 1 m above
/// it, at [`LAUNCH`]. The template folder is inert, so its ball has no live body row; the body is built from the
/// template's constants, under the id a copy of it at `frame` would get.
fn fire(pw: &mut PhysicsWorld, template: ObjectId, frame: u64) {
    let deck_top = DECK_AT[1] + f64::from(DECK_HALF[1]);
    let from = [0.0, deck_top + 1.0, DECK_AT[2] + f64::from(DECK_HALF[2]) + 0.5];
    let mut d = BodyDesc::new(BodyKind::Dynamic, from);
    d.linear_velocity = LAUNCH;
    d.bullet = true;
    d.gravity_scale = 1.0;
    let mut shape = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: tower::BALL_R });
    shape.density = tower::IRON;
    shape.friction = 0.4;
    shape.restitution = 0.1;
    d.shapes.push(shape);
    pw.add_body(ObjectId::spawned(LINE, template, Frame(frame), 0), &d).expect("the ball");
}

/// Fires `shots` cannonballs at the jenga tower, one a second, then waits 3 s. Returns how many of its pieces end off
/// the base, the top layer's highest point above the base's top, m, and the state hash.
fn volley(shots: u64, workers: i32) -> (usize, f64, u64) {
    let (mut pw, pieces, template) = build(Kind::Jenga, workers, true);
    let template = template.expect("the template");
    // The top layer: the pieces that start highest (ids are hashes, so their order says nothing about height).
    let start_top = pieces.iter().map(|&p| at(&pw, p)[1]).fold(f64::MIN, f64::max);
    let top_layer: Vec<_> = pieces.iter().copied().filter(|&p| at(&pw, p)[1] > start_top - 0.01).collect();
    assert_eq!(top_layer.len(), 3, "the jenga's top layer is 3 blocks");
    for k in 0..shots {
        fire(&mut pw, template, 60 * k);
        run(&mut pw, 60);
    }
    run(&mut pw, 180);
    let base_top = BASE_AT[1] + f64::from(BASE_HALF[1]);
    let off = |a: [f64; 3]| {
        a[1] < base_top - 0.5
            || a[0].abs() > f64::from(BASE_HALF[0])
            || (a[2] - BASE_AT[2]).abs() > f64::from(BASE_HALF[2])
    };
    let fallen = pieces.iter().filter(|&&p| off(at(&pw, p))).count();
    let top = top_layer.iter().map(|&p| at(&pw, p)[1] - base_top).fold(f64::MIN, f64::max);
    (fallen, top, pw.box3d_hash().expect("the hash"))
}

#[test]
fn three_cannonballs_bring_the_jenga_tower_down_the_same_on_every_worker_count() {
    let n = tower::pieces(Kind::Jenga).len();
    // One shot knocks blocks out and leaves the tower standing; three, a second apart, bring it down.
    let (fallen1, top1, h1) = volley(1, 1);
    println!("1 shot: {fallen1} of {n} pieces off the base, the top layer's highest point {top1:.2} m up");
    assert!(fallen1 >= 2 && top1 > 1.0, "one shot knocks pieces out: {fallen1} off, the top at {top1:.2} m");
    let (fallen3, top3, _) = volley(3, 1);
    println!("3 shots: {fallen3} of {n} pieces off the base, the top layer's highest point {top3:.2} m up");
    assert!(fallen3 > fallen1 && top3 < 1.0, "three shots bring it down: {fallen3} off, the top at {top3:.2} m");
    let (fallen4, _, h4) = volley(1, 4);
    assert_eq!((fallen1, h1), (fallen4, h4), "1 and 4 workers agree");
}
