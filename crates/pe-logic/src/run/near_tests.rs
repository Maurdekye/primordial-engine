use std::sync::Arc;

use pe_core::Offset;
use pe_core::rng::{Rng, mix64};
use pe_sim::{ComponentDesc, FieldDesc, FieldKind, Registry, Transform};

use pe_world::components::Active;

use super::*;

const MARK: ComponentId = ComponentId(ComponentId::FIRST_USER + 7);

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn store() -> SimStore {
    let mut r = Registry::new();
    r.register_type::<Active>().unwrap();
    r.register(ComponentDesc::new(MARK, "Mark", vec![FieldDesc::new("n", FieldKind::U32, 0, 1)]).unwrap()).unwrap();
    SimStore::new(Arc::new(r), 1)
}

fn at(p: [f64; 3]) -> Transform {
    Transform::at(Pos::ORIGIN.checked_add(Offset(p)).unwrap())
}

fn object(s: &mut SimStore, n: u128, p: [f64; 3], marked: bool) {
    s.create(oid(n)).unwrap();
    s.insert(oid(n), at(p)).unwrap();
    if marked {
        s.insert_raw(MARK, oid(n), &1u32.to_le_bytes()).unwrap();
    }
}

/// What is out of play, by going over the world.
fn view(s: &SimStore) -> View {
    let out = s.rows(ComponentId::NODE).map(|r| (r.0, super::super::away::State::of(s, r.0)));
    View { out: Arc::new(out.filter(|(_, s)| s.off || s.inert).collect()), tags: Arc::default() }
}

impl From<ComponentId> for Sought {
    fn from(component: ComponentId) -> Sought {
        Sought { component, disabled: false }
    }
}

type Hits = Vec<(f64, ObjectId, [f64; 3])>;

/// The search, its hits in order, and what it charged.
fn search(near: &mut Near, s: &SimStore, what: impl Into<Sought>, centre: u128, radius: f32) -> (Hits, i64) {
    let mut fuel = 1_000_000_000;
    let from = s.world_transform(oid(centre)).expect("placed").pos;
    let mut hits = near.search(s, &view(s), what.into(), (from, oid(centre)), radius, &mut fuel).unwrap();
    hits.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    (hits, 1_000_000_000 - fuel)
}

/// By going over the world.
fn plainly(s: &SimStore, what: Sought, centre: u128, radius: f32) -> Hits {
    let c = what.component;
    let from = s.world_transform(oid(centre)).expect("placed").pos;
    let mut out: Hits = (s.rows(table(c)).filter(|(id, _)| *id != oid(centre)))
        .filter_map(|(id, _)| {
            let d = (s
                .world_transform(id)
                .filter(|_| what.disabled || !off_in(s, id) && !listed_off(s, id, table(c), None))?
                .pos
                - from)
                .0;
            let far = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
            (far <= f64::from(radius) * f64::from(radius)).then_some((far, id, d))
        })
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    out
}

/// Through moves, reparenting, marks that come and go, objects made and deleted, and jumps back to older states: what a
/// kept grid finds is what a look at every object finds, and a new grid charges the same.
#[test]
fn a_kept_grid_finds_what_a_look_at_every_object_does() {
    for seed in 0..6u64 {
        let mut rng = Rng::for_frame(seed, mix64(seed), 0);
        let mut n = |below: u64| rng.next_u64() % below;
        let mut s = store();
        // Around a chunk's border, so cells of negative chunks are searched too.
        let place = |n: &mut dyn FnMut(u64) -> u64| std::array::from_fn(|_| n(4000) as f64 / 100.0 - 20.0);
        for k in 1..=60 {
            let p = place(&mut n);
            object(&mut s, k, p, k % 3 != 0);
        }
        let (mut near, mut old) = (Near::default(), Vec::new());
        for step in 0..300 {
            let k = 1 + u128::from(n(60));
            let there = s.exists(oid(k));
            match n(11) {
                // Below another object a place is measured from that one, and has no chunk.
                0..=3 if there && s.parent(oid(k)).is_some() => {
                    s.insert(oid(k), Transform::local(place(&mut n))).unwrap();
                }
                0..=3 if there => s.insert(oid(k), at(place(&mut n))).unwrap(),
                4 if there => {
                    let up = 1 + u128::from(n(60));
                    // Refused where it would make a ring.
                    if s.exists(oid(up)) {
                        let _ = s.set_parent(oid(k), Some(oid(up)), None);
                    }
                }
                5 if there => {
                    if !s.remove_raw(MARK, oid(k)).unwrap() {
                        s.insert_raw(MARK, oid(k), &2u32.to_le_bytes()).unwrap();
                    }
                }
                6 if there => {
                    let _ = s.destroy(oid(k));
                }
                6 => object(&mut s, k, place(&mut n), true),
                7 => old.push(s.clone()),
                // Off or on, or its mark alone.
                9 | 10 if there => {
                    let a = s.get::<Active>(oid(k)).copied().unwrap_or_default();
                    let a = match n(2) {
                        0 => Active { on: 1 - a.on, ..a },
                        _ => a.listing((!a.lists(MARK)).then_some(MARK)).unwrap(),
                    };
                    s.insert(oid(k), a).unwrap();
                }
                8 if !old.is_empty() => s = old[n(old.len() as u64) as usize].clone(),
                _ => {}
            }
            near.frame();
            let c = Sought { component: [MARK, pose::ID][n(2) as usize], disabled: n(3) == 0 };
            let radius = [0.0, 0.1, 0.25, 1.0, 1.5, 7.0, 64.0][n(7) as usize];
            let Some((centre, _)) = s.rows(ComponentId::TRANSFORM).nth(n(5) as usize) else { continue };
            let centre = centre.to_u128();
            if s.world_transform(oid(centre)).is_none() {
                continue;
            }
            let (found, paid) = search(&mut near, &s, c, centre, radius);
            assert_eq!(found, plainly(&s, c, centre, radius), "seed {seed}, step {step}, radius {radius}");
            assert_eq!(search(&mut Near::default(), &s, c, centre, radius), (found, paid), "seed {seed}, step {step}");
        }
    }
}

/// A 1 m search with nothing else, 4,000 objects 30 m away and 100,000 farther off: the same finds and the same charge.
/// Afterwards a step in which one object moves places that one.
#[test]
fn a_search_costs_the_same_however_large_the_world_is() {
    let mut near_ones = store();
    for k in 1..=5 {
        object(&mut near_ones, k, [k as f64 * 0.3, 0.0, 0.0], true);
    }
    let alone = search(&mut Near::default(), &near_ones, MARK, 1, 1.0);
    assert_eq!((alone.0.len(), alone.1), (3, 5 * work::NEAR_LOOKED as i64));
    for (others, away) in [(4_000u128, 30.0), (100_000, 5_000.0)] {
        let mut s = near_ones.clone();
        for k in 0..others {
            let p = [away + (k % 50) as f64 * 0.5, (k / 2_500) as f64 * 0.5, (k / 50 % 50) as f64 * 0.5];
            object(&mut s, 1_000 + k, p, true);
        }
        let mut near = Near::default();
        assert_eq!(search(&mut near, &s, MARK, 1, 1.0), alone, "{others} at {away} m");
        let before = near.placed;
        near.frame();
        s.insert(oid(2), at([0.5, 0.0, 0.0])).unwrap();
        search(&mut near, &s, MARK, 1, 1.0);
        assert_eq!(near.placed - before, 1, "only what moved is placed");
        near.frame();
        search(&mut near, &s, MARK, 1, 1.0);
        assert_eq!(near.placed - before, 1, "nothing moved");
    }
}

/// An object the grid has in the wrong place, one it lacks, one that is gone from the world, one in the wrong cell, one
/// left over in another: each is found within one round, in a step in which the search is right already, and later searches
/// are right and charge the same without the grid.
#[test]
fn a_wrong_grid_is_found_within_a_round_and_given_up() {
    const N: u128 = 40;
    let mut s = store();
    (1..=N).for_each(|k| object(&mut s, k, [k as f64 * 0.1, 0.0, 0.0], true));
    let right = |s: &SimStore| search(&mut Near::default(), s, MARK, 1, 2.0);
    let spoils: [fn(&mut Points); 5] = [
        |p| p.put(oid(9), Some(Pos::ORIGIN.checked_add(Offset([50.0, 0.0, 0.0])).unwrap())),
        |p| p.put(oid(9), None),
        |p| p.put(oid(N + 5), Some(Pos::ORIGIN)),
        |p| {
            let cells = p.sizes.values_mut().next().unwrap();
            let key = *cells.at.keys().find(|k| k.1 == oid(9)).unwrap();
            let at = cells.at.remove(&key).unwrap();
            cells.at.insert(([key.0[0] + 90, 0, 0], oid(9)), at);
        },
        |p| {
            let cells = p.sizes.values_mut().next().unwrap();
            let (&(cell, id), &at) = cells.at.iter().find(|(k, _)| k.1 == oid(9)).unwrap();
            cells.at.insert(([cell[0] - 1, cell[1], cell[2]], id), at);
        },
    ];
    for (which, spoil) in spoils.into_iter().enumerate() {
        let mut near = Near::default();
        for _ in 0..12 {
            near.frame();
            assert_eq!(search(&mut near, &s, MARK, 1, 2.0), right(&s));
        }
        let (compared, missed) = near.counts();
        assert_eq!((compared, missed), (4 * 11, 0), "4 a step, from the second on");
        spoil(near.of.values_mut().next().unwrap());
        let mut steps = 0;
        while near.counts.1 == 0 {
            near.frame();
            steps += 1;
            assert!(steps <= N / 4 + 1, "{which}: a round without a find");
            let found = search(&mut near, &s, MARK, 1, 2.0);
            assert_eq!(near.counts.1 == 1, found == right(&s), "{which}: right from the find on");
        }
        let mut s = s.clone();
        s.insert(oid(30), at([0.2, 0.0, 0.0])).unwrap();
        s.destroy(oid(3)).unwrap();
        near.frame();
        assert_eq!(search(&mut near, &s, MARK, 1, 2.0), right(&s), "{which}");
        assert_eq!((near.counts.1, near.of.len()), (1, 0), "{which}: found once, and nothing kept");
    }
}

/// What no search asks for any more is dropped, and made anew when one does.
#[test]
fn an_unused_grid_is_dropped() {
    let mut s = store();
    (1..=3).for_each(|k| object(&mut s, k, [k as f64, 0.0, 0.0], true));
    let mut near = Near::default();
    let first = search(&mut near, &s, MARK, 1, 2.0);
    (0..UNUSED).for_each(|_| near.frame());
    assert!(near.of.is_empty() && near.kept.is_none());
    assert_eq!(search(&mut near, &s, MARK, 1, 2.0), first);
}
