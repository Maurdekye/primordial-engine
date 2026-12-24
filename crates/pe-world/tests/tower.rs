//! The tower-and-cannon game's world (`preset::tower`): the towers' layouts rest without gaps or overlaps on the base,
//! and the world builds with its lobby, arena and template folder. The physics side (each tower stands, a cannonball
//! knocks it down) is pe-replica's `tests/tower.rs`.

use pe_core::{LineId, MemberKey, ObjectId, Pos};
use pe_seams::test_util::TestKeys;
use pe_world::components::RigidBody;
use pe_world::preset::tower::{self, BASE_AT, BASE_HALF, Kind, LOBBY_AT, LOBBY_HALF, names};
use pe_world::preset::{Preset, Session, find, m1_session};
use pe_world::{BlobStore, World, perm};

const LINE: LineId = LineId(pe_core::Hash([7; 32]));

fn session(members: usize) -> Session {
    let keys = TestKeys::new(5, members as u32);
    Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Tower,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: (0..members).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect::<Vec<(MemberKey, u32)>>(),
    }
}

fn subtree(w: &World, top: ObjectId) -> Vec<ObjectId> {
    let snap = w.snapshot(w.frame());
    let mut out = vec![];
    let mut stack = vec![top];
    while let Some(x) = stack.pop() {
        out.push(x);
        stack.extend(snap.children(x));
    }
    out
}

fn y(w: &World, id: ObjectId) -> f64 {
    (w.store().world_transform(id).expect("placed").pos - Pos::ORIGIN).0[1]
}

#[test]
fn every_tower_rests_piece_on_piece_inside_the_base() {
    const EPS: f64 = 1e-9;
    for kind in Kind::ALL {
        let ps = tower::pieces(kind);
        for (i, p) in ps.iter().enumerate() {
            let h = p.half.map(f64::from);
            // Inside the base's top, with room to spare.
            assert!(
                p.at[0].abs() + h[0] < f64::from(BASE_HALF[0]) + EPS
                    && p.at[2].abs() + h[2] < f64::from(BASE_HALF[2]) + EPS,
                "{kind:?} piece {i} hangs over the base's edge"
            );
            let bottom = p.at[1] - h[1];
            // Supported: on the base's top, or on the top of a piece below that it overlaps horizontally.
            let supported = bottom.abs() < EPS
                || ps.iter().any(|q| {
                    let g = q.half.map(f64::from);
                    (q.at[1] + g[1] - bottom).abs() < EPS
                        && (q.at[0] - p.at[0]).abs() < g[0] + h[0] - EPS
                        && (q.at[2] - p.at[2]).abs() < g[2] + h[2] - EPS
                });
            assert!(supported, "{kind:?} piece {i} rests on nothing");
            for (j, q) in ps.iter().enumerate().skip(i + 1) {
                let g = q.half.map(f64::from);
                let apart = (0..3).any(|a| (q.at[a] - p.at[a]).abs() >= g[a] + h[a] - EPS);
                assert!(apart, "{kind:?} pieces {i} and {j} overlap");
            }
        }
    }
    // Every seat is on the tower's top, over a top piece, and inside the base.
    for kind in Kind::ALL {
        let ps = tower::pieces(kind);
        for s in tower::seats(kind) {
            assert!(
                ps.iter().any(|p| (p.at[1] + f64::from(p.half[1]) - s[1]).abs() < EPS
                    && (p.at[0] - s[0]).abs() <= f64::from(p.half[0])
                    && (p.at[2] - s[2]).abs() <= f64::from(p.half[2])),
                "{kind:?} seat {s:?} is over no top piece"
            );
        }
    }
    assert!((tower::height(Kind::Jenga) - 1.8).abs() < 1e-6);
    assert!((tower::height(Kind::Scaffold) - 4.0).abs() < 1e-6);
    assert!((tower::height(Kind::Pyramid) - 1.5).abs() < 1e-6);
}

/// The user's spec (2026-11-28): the base is "barely large enough to house the physics tower itself", so every tower
/// spans the base, leaving no ring of bare base a tower player can step down onto (the 12-21 test: Jenga stood 1.2 m
/// wide on the 2.1 m base).
#[test]
fn every_tower_spans_the_base() {
    const SPARE: f64 = 0.1;
    for kind in Kind::ALL {
        let ps = tower::pieces(kind);
        for a in [0, 2] {
            let lo = ps.iter().map(|p| p.at[a] - f64::from(p.half[a])).fold(f64::MAX, f64::min);
            let hi = ps.iter().map(|p| p.at[a] + f64::from(p.half[a])).fold(f64::MIN, f64::max);
            let base = 2.0 * f64::from(BASE_HALF[a]);
            assert!(
                hi - lo >= base - SPARE - 1e-6,
                "{kind:?} spans {:.2} m of the base's {base:.2} m on axis {a}",
                hi - lo
            );
        }
    }
}

#[test]
fn the_world_has_its_lobby_arena_and_templates_and_the_members_stand_in_the_lobby() {
    let w = m1_session(&session(4), BlobStore::default()).expect("the tower world");
    // Deterministic: the same session builds the same root.
    let again = m1_session(&session(4), BlobStore::default()).expect("the tower world");
    assert_eq!(w.root_hash(pe_seams::DomainId(0)), again.root_hash(pe_seams::DomainId(0)));
    for label in [names::ROOT, names::LOBBY, names::START, names::START_CAP, names::BASE, names::DECK, names::CANNON] {
        assert!(find(&w, label).is_some(), "{label} is missing");
    }
    for kind in Kind::ALL {
        let label = format!("{}{}", names::PEDESTAL_PREFIX, kind.name());
        assert!(find(&w, &label).is_some(), "{label} is missing");
    }
    // The base is empty (each round's world logic copies its tower onto it); its top is at the origin's height.
    let base = find(&w, names::BASE).expect("the base");
    assert!((y(&w, base) - BASE_AT[1]).abs() < 1e-9 && (BASE_AT[1] + f64::from(BASE_HALF[1])).abs() < 1e-9);
    assert!(find(&w, names::TOWER).is_none(), "no tower stands on the base until a round copies one there");
    let physical = w.physical();
    // The template folder holds the three towers and the cannonball, inert and parked below the void.
    let folder = find(&w, names::TEMPLATES).expect("the template folder");
    assert!(y(&w, folder) < -40.0);
    let held: Vec<_> = subtree(&w, folder).into_iter().filter(|&id| w.store().get::<RigidBody>(id).is_some()).collect();
    let want: usize = Kind::ALL.iter().map(|&k| tower::pieces(k).len()).sum::<usize>() + 1;
    assert_eq!(held.len(), want);
    assert!(held.iter().all(|&id| w.inert(id) && !physical.contains(&id)));
    // Every member's player body starts on the lobby floor.
    let (lx, lz) = (LOBBY_AT[0], LOBBY_AT[2]);
    for p in w.players() {
        let at = (w.store().world_transform(p.body).expect("placed").pos - Pos::ORIGIN).0;
        assert!(
            (at[0] - lx).abs() < f64::from(LOBBY_HALF[0]) && (at[2] - lz).abs() < f64::from(LOBBY_HALF[2]),
            "a member starts off the lobby: {at:?}"
        );
    }
    assert_eq!(w.players().len(), 4);
}

/// The game script places things by constants relative to the game root (it reads no names): they must be the
/// preset's. Each is read out of the script's source, so a change to the preset that the script misses fails here.
#[test]
fn the_game_scripts_places_are_the_presets() {
    let script = tower::SCRIPT;
    let consts = |name: &str| -> Vec<f64> {
        let line = script.lines().find(|l| l.contains(&format!("const {name}:"))).unwrap_or_else(|| panic!("{name}"));
        let value = line.split('=').nth(1).expect("a value");
        value
            .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
            .filter(|t| !t.is_empty() && t.parse::<f64>().is_ok())
            .map(|t| t.parse().unwrap())
            .collect()
    };
    let near = |a: &[f64], b: &[f64]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6);
    let base_top = [BASE_AT[0], BASE_AT[1] + f64::from(BASE_HALF[1]), BASE_AT[2]];
    assert!(near(&consts("BASE_TOP"), &base_top), "BASE_TOP");
    assert!(near(&consts("BASE_HALF_XZ"), &[f64::from(BASE_HALF[0])]), "BASE_HALF_XZ");
    assert!((f64::from(BASE_HALF[0]) - f64::from(BASE_HALF[2])).abs() < 1e-9, "the base is square");
    let tops: Vec<f64> = Kind::ALL.iter().map(|&k| tower::height(k)).collect();
    assert!(near(&consts("TOWER_TOP"), &tops), "TOWER_TOP");
    let grids: Vec<f64> = Kind::ALL.iter().map(|&k| tower::seats(k)[3][0]).collect();
    assert!(near(&consts("SEAT_GRID"), &grids), "SEAT_GRID");
    let start = tower::START_AT;
    assert!(near(&consts("START_CAP"), &[start[0], start[1] + 0.55, start[2]]), "START_CAP: the cap's centre");
    let peds: Vec<f64> = tower::PEDESTAL_X.iter().flat_map(|&x| [x, 0.9, -1.0]).collect();
    assert!(near(&consts("PEDESTALS"), &peds), "PEDESTALS: each pedestal's top");
    let deck_top = tower::DECK_AT[1] + f64::from(tower::DECK_HALF[1]);
    let stand = consts("DECK_STAND");
    assert!(
        (stand[1] - deck_top).abs() < 1e-6 && (stand[2] - tower::DECK_AT[2]).abs() <= f64::from(tower::DECK_HALF[2])
    );
    let lx = [LOBBY_AT[0] - f64::from(LOBBY_HALF[0]), LOBBY_AT[0] + f64::from(LOBBY_HALF[0])];
    let lz = [LOBBY_AT[2] - f64::from(LOBBY_HALF[2]), LOBBY_AT[2] + f64::from(LOBBY_HALF[2])];
    assert!(near(&consts("LOBBY_X"), &lx) && near(&consts("LOBBY_Z"), &lz), "the lobby floor");
}
