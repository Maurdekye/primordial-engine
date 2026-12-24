//! The pool table as starter content (pe-world `preset::pool`; @ticket:primordial-engine/m2-pool-table-a-playable-physics-pool-table-vr-a):
//! the home builds it through the edit path, with one compound table body, 16 bullet balls and a cue.

use pe_core::{LineId, Pos};
use pe_world::BlobStore;
use pe_world::components::{Collider, Name, RigidBody, body_kind};
use pe_world::preset::genesis_line;
use pe_world::preset::home::{home_on, starter};
use pe_world::preset::pool::{self, names};

fn line() -> LineId {
    genesis_line(b"a pool table's home")
}

#[test]
fn the_home_builds_the_pool_table_with_its_balls_and_cue() {
    let blobs = BlobStore::default();
    let home = home_on(line(), 9, blobs.clone(), Pos::ORIGIN, &starter()).expect("the home");
    let w = &home.world;
    let named = |text: &str| {
        w.store()
            .iter::<Name>()
            .filter(|(_, n)| blobs.get(&n.text).as_deref() == Some(text.as_bytes()))
            .map(|(id, _)| id)
            .collect::<Vec<_>>()
    };
    assert_eq!(named(names::ROOT).len(), 1);
    let table = named(names::TABLE);
    assert_eq!(table.len(), 1);
    let body = |id| *w.store().get::<RigidBody>(id).expect("a body");
    assert_eq!(body(table[0]).kind, body_kind::DYNAMIC, "physics on by default");
    assert_eq!(body(table[0]).bullet, 0);
    let mut balls = named(names::CUE_BALL);
    for n in 1..=15 {
        balls.extend(named(&format!("{}{n}", names::BALL_PREFIX)));
    }
    assert_eq!(balls.len(), 16);
    for b in balls {
        assert_eq!((body(b).kind, body(b).bullet), (body_kind::DYNAMIC, 1), "every ball is a bullet (C1)");
        let s = w.store().get::<Collider>(b).expect("a shape");
        assert_eq!(s.size[0], pool::BALL_R);
    }
    assert_eq!(named(names::CUE).len(), 1);
}

#[test]
fn the_rack_starts_with_no_two_balls_touching() {
    let p = pool::rack_positions();
    let mut all = p.to_vec();
    all.push(pool::cue_ball_position());
    for i in 0..all.len() {
        for j in i + 1..all.len() {
            let d = (0..3).map(|k| (all[i][k] - all[j][k]).powi(2)).sum::<f64>().sqrt();
            assert!(d > 2.0 * f64::from(pool::BALL_R), "{i} {j} {d}");
        }
    }
}
