use pe_core::rng::{Rng, mix64};
use pe_world::BlobRef;
use pe_world::components::{Active, Folder, Name, engine_registry, ids, register_folder};
use pe_world::templates::FOLDER;

use super::*;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn store() -> SimStore {
    let mut s = SimStore::new(Arc::new(engine_registry()), 1);
    register_folder(&mut s);
    s
}

fn named(text: &str) -> Name {
    Name { text: BlobRef::of(text.as_bytes()) }
}

/// By going over the world, with a walk up from each object.
fn plainly(s: &SimStore) -> BTreeMap<ObjectId, State> {
    s.rows(ComponentId::NODE).map(|r| (r.0, State::of(s, r.0))).filter(|(_, s)| s.away()).collect()
}

fn listed(out: &Out) -> BTreeMap<ObjectId, State> {
    out.iter().map(|(&id, &s)| (id, s)).collect()
}

/// Isolation Invariance: switching one object off costs the list about as much with 4,000 templates on it as with 40.
#[test]
fn a_switch_costs_the_list_no_more_the_more_is_out_of_play() {
    let cost = |n: u128| {
        let mut s = store();
        s.create(oid(1)).unwrap();
        s.insert(oid(1), Folder::default()).unwrap();
        for k in 2..=n + 10 {
            let id = oid(k.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835));
            s.create(id).unwrap();
            if k <= n {
                s.set_parent(id, Some(oid(1)), None).unwrap();
            }
        }
        let loose = s.objects().find(|&o| o != oid(1) && s.parent(o).is_none()).unwrap();
        // As a release build does: it compares a few and not all of them.
        let mut away = Away { spoiled: true, ..Away::default() };
        let was = away.follow(&s);
        assert_eq!(was.len() as u128, n - 1);
        s.insert(loose, Active { on: 0, ..Active::default() }).unwrap();
        let from = pe_core::idmap::visits();
        let now = away.follow(&s);
        assert_eq!(between(&was, &now), [loose]);
        pe_core::idmap::visits() - from
    };
    let (small, large) = (cost(40), cost(4_000));
    assert!(small > 0 && large <= 3 * small, "{small} blocks with 40 on the list, {large} with 4,000");
}

/// Through switches, folders, names, moves, objects made and deleted, and jumps back to older states: the kept list is the
/// world's, a new one is the same, and it stays the very same list while nothing on it changes.
#[test]
fn a_kept_list_is_the_worlds() {
    let mut out_of_play = 0;
    for seed in 0..8u64 {
        let mut rng = Rng::for_frame(seed, mix64(seed), 0);
        let mut n = |below: u64| rng.next_u64() % below;
        let mut s = store();
        (1..=40).for_each(|k| s.create(oid(k)).unwrap());
        let (mut away, mut old) = (Away::default(), Vec::new());
        for step in 0..400 {
            let k = oid(1 + u128::from(n(40)));
            let there = s.exists(k);
            match n(10) {
                0 | 1 if there => {
                    let a = s.get::<Active>(k).copied().unwrap_or_default();
                    s.insert(k, Active { on: 1 - a.on, ..a }).unwrap();
                }
                2 if there => {
                    let listed = Active::default().listing([ids::FOLDER, ids::NAME].into_iter().skip(n(3) as usize));
                    s.insert(k, listed.unwrap()).unwrap();
                }
                3 if there => {
                    if !s.remove::<Folder>(k).unwrap() {
                        s.insert(k, Folder::default()).unwrap();
                    }
                }
                4 if there => s.insert(k, named([FOLDER, "Lamp"][n(2) as usize])).unwrap(),
                5 | 6 if there => {
                    let up = (n(4) > 0).then(|| oid(1 + u128::from(n(40)))).filter(|&p| s.exists(p));
                    // Refused where it would make a ring.
                    let _ = s.set_parent(k, up, None);
                }
                7 if there => {
                    let _ = s.destroy(k);
                }
                7 => s.create(k).unwrap(),
                8 => old.push(s.clone()),
                9 if !old.is_empty() => s = old[n(old.len() as u64) as usize].clone(),
                _ => {}
            }
            away.frame();
            let was = Arc::clone(&away.out);
            let now = away.follow(&s);
            assert_eq!(listed(&now), plainly(&s), "seed {seed}, step {step}");
            assert_eq!(Arc::ptr_eq(&was, &now), listed(&was) == listed(&now), "seed {seed}, step {step}");
            assert_eq!(listed(&Away::default().follow(&s)), listed(&now), "seed {seed}, step {step}");
            let differ: BTreeSet<ObjectId> = between(&was, &now).into_iter().collect();
            let all = was.keys().chain(now.keys()).copied().filter(|k| was.get(k) != now.get(k)).collect();
            assert_eq!(differ, all);
            out_of_play += now.len();
        }
        assert_eq!(away.counts().1, 0);
    }
    assert!(out_of_play > 1_000, "the steps do take objects out of play: {out_of_play}");
}

/// An object wrongly on the list, one wrongly left out, and one that is gone from the world: each is found within a round,
/// and from then on the list is right.
#[test]
fn a_wrong_list_is_found_within_a_round_and_given_up() {
    const N: u128 = 40;
    let mut s = store();
    (1..=N).for_each(|k| s.create(oid(k)).unwrap());
    s.insert(oid(7), Active { on: 0, ..Active::default() }).unwrap();
    s.set_parent(oid(9), Some(oid(7)), None).unwrap();
    for (what, wrong) in [("in play, but listed", 20), ("off, but left out", 9), ("gone, but listed", N + 5)] {
        let mut away = Away::default();
        for _ in 0..12 {
            away.frame();
            assert_eq!(listed(&away.follow(&s)), plainly(&s));
        }
        assert_eq!(away.counts().1, 0);
        away.spoil(oid(wrong));
        let mut steps = 0;
        while !away.given_up {
            away.frame();
            steps += 1;
            assert!(steps <= N / 4 + 1, "{what}: a round without a find");
            assert_eq!(listed(&away.follow(&s)) == plainly(&s), away.given_up, "{what}: right from the find on");
        }
        let mut s = s.clone();
        s.insert(oid(30), Active { on: 0, ..Active::default() }).unwrap();
        s.destroy(oid(7)).unwrap();
        away.frame();
        assert_eq!(listed(&away.follow(&s)), plainly(&s), "{what}");
        assert_eq!(away.counts().1, 1, "{what}: found once");
    }
}
