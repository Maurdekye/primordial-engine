//! (Regions, step S) A machine that has a part of a domain takes another place in from the domain's file: its towers stand as they
//! were saved, whole, wherever the cells' borders run, and time goes on there from where it stopped.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use pe_core::coords::CellKey;
use pe_physics::{Keyframe, PileRows};
use pe_replica::mock::MockClock;
use pe_replica::replica::stood::CAUGHT_UP;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::TestKeys;
use pe_seams::{DomainId, EntrySource, Frame, Hash, HostTime, LineId, ObjectId, Pos, Replica, SignedEntry};
use pe_sim::{Component, Transform};
use pe_world::components::{Collider, RigidBody, shape_kind};
use pe_world::content::{Builder, Content};
use pe_world::edit::Row;
use pe_world::here::{CellState, Here, Known};
use pe_world::piles::{Rows, Since as Piles};
use pe_world::preset::home::{content_ids, content_piles, scenery_ids};
use pe_world::preset::{Preset, Session, m1_session_with};
use pe_world::savelog::by_place::{ByPlace, Since};
use pe_world::savelog::{At, Contents, State, Tracker, encode_base, read};
use pe_world::{BlobStore, World, WorldSnapshot, perm};

const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };
const SEED: u64 = 5;

struct Quiet;

impl EntrySource for Quiet {
    fn entries_at(&self, _: Frame) -> Option<&[SignedEntry]> {
        Some(&[])
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

fn row<T: Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

/// Cells of 32 m, and from which level on every cell is here: the floor lies in one.
const SITE: i32 = -5;
const ALL_FROM: i32 = -2;
/// How far out the towers are, clear of the home's own floor.
const OUT: f64 = 320.0;

fn middle(site: u32) -> f64 {
    OUT + 32.0 * f64::from(site) + 16.0
}

/// Four towers of ten, a cell each, a wall over the border between cells 1 and 2, all on one long floor, and a box high in the air
/// over cell 3.
fn content() -> Content {
    let mut b = Builder::default();
    let mut boxed = |x: f64, y: f64, half: [f32; 3], body: RigidBody| {
        let c = Collider { kind: shape_kind::BOX, size: half, ..Collider::default() };
        b.top(&[row(Transform::local([x, y, 16.0])), row(body), row(c)], "Box");
    };
    boxed(OUT + 64.0, -0.5, [90.0, 0.5, 20.0], RigidBody::STATIC_DEFAULT);
    for site in 0..4 {
        for n in 0..10 {
            let off = 0.02 * f64::from((n * 7 + site * 3) % 5);
            boxed(middle(site) + off, 0.1 + 0.2 * f64::from(n), [0.1; 3], RigidBody::default());
        }
    }
    for n in 0..32 {
        let x = OUT + 64.0 + 0.41 * (f64::from(n % 8) - 3.5) + 0.2 * f64::from(n / 8 % 2);
        boxed(x, 0.2 + 0.4 * f64::from(n / 8), [0.2; 3], RigidBody::default());
    }
    boxed(middle(3) + 5.0, 300.0, [0.1; 3], RigidBody::default());
    b.finish()
}

fn session(line: u8, content: &Content) -> World {
    let keys = TestKeys::new(3, 1);
    let s = Session {
        seed: SEED,
        origin: Pos::ORIGIN,
        preset: Preset::Home,
        line: LineId(Hash([line; 32])),
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(keys.key(0), perm::ADMIN | perm::EDIT)],
    };
    m1_session_with(&s, BlobStore::default(), Some(content)).expect("the home")
}

fn replica(w: World, piles: Vec<Rows>) -> ReplicaImpl<PeWorld> {
    let config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    let config = ReplicaConfig { on_loop_cap: u64::MAX, cut_every: 8, ..config };
    let row = |p: Rows| PileRows { members: p.members, statics: p.on, bytes: p.bytes };
    let piles: Vec<PileRows> = piles.into_iter().map(row).collect();
    let r = ReplicaImpl::opened(PeWorld::new(w, DomainId(0)), config, &piles).expect("a replica");
    assert_eq!(r.refused_piles(), (0, None));
    r
}

fn to(r: &mut ReplicaImpl<PeWorld>, f: u64) {
    r.advance(Frame(f), &mut Quiet);
    assert_eq!((r.frame(), r.faults()), (Frame(f), 0));
}

/// The boxes of a world that move, by their ids: their places.
fn places(w: &World) -> BTreeMap<ObjectId, [f64; 3]> {
    let moving = w.store().iter::<RigidBody>().filter(|(_, b)| b.kind == RigidBody::default().kind).map(|b| b.0);
    let place = |x| (w.store().world_transform(x).expect("placed").pos - Pos::ORIGIN).0;
    moving.filter(|x| w.store().get::<Collider>(*x).is_some_and(|c| c.size[0] < 1.0)).map(|x| (x, place(x))).collect()
}

/// The home's file with a table, saved once from the state `r` is in.
fn saved(r: &mut ReplicaImpl<PeWorld>, line: u8, from: &Content) -> Vec<u8> {
    let state = r.state_to_save().expect("a state");
    let snap = state.world.downcast::<WorldSnapshot>().expect("pe-world's");
    let physics = state.physics.and_then(|p| p.downcast::<Keyframe>().ok()).expect("by group");
    let Keyframe::Grouped(now) = &*physics else { panic!("by group") };
    let ids = content_ids(LineId(Hash([line; 32])), SEED, from);
    let made = State::default().change_to(from);
    let mut was = State::default();
    was.apply(made.change, made.next);
    let mut t = Tracker::open(&was, &ids, &made.numbers, scenery_ids().to_vec());
    t.keep_wide(&State::default(), [0.0; 2]);
    let mut next = t.next(&snap, true).expect("a save");
    let since = now.piles_since(None, t.keeps(&next));
    let rows = since.rows.into_iter().map(|r| Rows { members: r.members, on: r.statics, bytes: r.bytes });
    t.add_piles(&mut next, Piles { all: true, gone: Vec::new(), rows: rows.collect() });
    let mut contents = Contents::default();
    contents.prepare(&snap, &t, &mut next);
    let mut at = At::first([7; 8]).with_tables();
    let mut file = at.header();
    file.extend(encode_base(&mut at, &next.change, next.next, 0, &contents.order(&next)));
    t.saved(next);
    contents.new_file(Since::of(&file, file.len() as u64, &at).expect("a base"));
    let len = file.len() as u64;
    file.extend(contents.table(&file, len, &mut at, &t, 0).expect("a table").0);
    file
}

fn known(within: bool) -> Known {
    Known { state: CellState::Whole { since: Frame(0) }, within }
}

fn cells(site: u32) -> Vec<(CellKey, bool)> {
    let x = (OUT / 32.0) as i128 + i128::from(site);
    // Over the last one something falls from 300 m.
    let up = if site == 3 { 9 } else { 1 };
    (-1..=up).map(|y| (CellKey { level: SITE, c: [x, y, 0] }, true)).collect()
}

/// The part of `w` with site 0 and no other, and the larger cells.
fn part(w: &World) -> World {
    let first = places(w).into_iter().filter(|(_, p)| p[0] < OUT + 32.0).map(|p| p.0);
    let large = w.store().objects().filter(|&x| w.store().get::<Collider>(x).is_some_and(|c| c.size[0] > 1.0));
    let mut p = w.part(first.chain(large)).expect("the same registry");
    let mut here = Here::only_from(ALL_FROM);
    for level in SITE + 1..ALL_FROM {
        let at = |v: f64| (v / (1024.0 * 2f64.powi(level))).floor() as i128;
        for x in at(OUT) - 2..=at(OUT + 160.0) + 2 {
            for (y, z) in (-2..=2).flat_map(|y| (-2..=2).map(move |z| (y, z))) {
                here.set(CellKey { level, c: [x, y, z] }, known(false));
            }
        }
    }
    cells(0).into_iter().for_each(|(c, within)| here.set(c, known(within)));
    p.set_here(here);
    p
}

/// Red without what a pile rests on, with the least of a pile alone leading to it, and with its piles left out.
#[test]
fn a_place_comes_from_the_file_as_it_was_saved() {
    let made = content();
    let mut whole = replica(session(1, &made), Vec::new());
    to(&mut whole, 60 * 5);
    let stood = places(whole.world().world());
    let file = saved(&mut whole, 1, &made);
    let steps = whole.world().world().steps();

    // The next session has site 0 alone, and runs for a while.
    let state = read(&file).expect("a file").state;
    assert_eq!((state.steps, state.piles.len() >= 5), (steps, true));
    let content = state.content().0;
    let line = LineId(Hash([2; 32]));
    let w = session(2, &content);
    assert_eq!(w.steps(), steps, "the domain's steps count on");
    let p = part(&w);
    let mine: BTreeSet<ObjectId> = places(&p).into_keys().collect();
    assert_eq!(mine.len(), 10);
    let piles = content_piles(line, SEED, &content).into_iter().filter(|p| p.members.iter().all(|m| mine.contains(m)));
    let mut r = replica(p, piles.collect());
    to(&mut r, 90);

    // Site 1, the wall over its border with it, and nothing else. Then site 3 with the box that was falling.
    let mut f = ByPlace::open(&file, file.len() as u64).expect("a table");
    let mut wants = BTreeSet::from_iter(mine);
    for (site, least) in [(1u32, 40), (3, 11)] {
        // Its boxes, and whatever has a contact with one: of the wall one may have fallen off beyond the border.
        let west = OUT + 32.0 * f64::from(site);
        let lie = stood.iter().filter(|(_, p)| (west..west + 32.0).contains(&p[0])).map(|(x, _)| *x);
        let group = whole.physics().group_of(&lie.collect::<Vec<_>>(), false).expect("there").0;
        let more: BTreeSet<ObjectId> = group.into_iter().filter(|x| stood.contains_key(x)).collect();
        println!("site {site}: {} boxes", more.len());
        assert!(more.len() >= least);
        let keys: Vec<CellKey> = cells(site).into_iter().map(|c| c.0).collect();
        let place = f.near(&keys).expect("a place").as_world(r.world().world(), &cells(site)).expect("it fits");
        assert_eq!(place.world.steps(), steps);
        let (a, refused) = r.from_file().build(place).expect("built");
        assert_eq!(refused, 0);
        // Whole things and no others: each is new here.
        let came: BTreeSet<ObjectId> = a.ids.iter().copied().filter(|x| stood.contains_key(x)).collect();
        assert_eq!(came, more, "site {site}");
        assert!(came.is_disjoint(&wants));
        for x in &came {
            let there = (a.world.store().world_transform(*x).expect("placed").pos - Pos::ORIGIN).0;
            assert!((0..3).all(|k| (there[k] - stood[x][k]).abs() < 1e-6), "site {site}: as it was saved");
        }
        wants.extend(came);

        let wakes = Frame(r.frame().0 + 1);
        r.keep_state(wakes);
        to(&mut r, wakes.0 + 1);
        let now = r.frame().0;
        let woken = r.stood_still(&a, wakes, CAUGHT_UP, &BTreeSet::new()).expect("a kept state");
        r.arrive(woken.run().expect("its minute")).expect("taken in");
        to(&mut r, now + 30);
        let here = places(r.world().world());
        assert_eq!(here.keys().copied().collect::<BTreeSet<_>>(), wants, "site {site}");
        for (x, p) in &here {
            let off = (0..3).map(|k| (p[k] - stood[x][k]).abs()).fold(0.0, f64::max);
            if stood[x][1] > 100.0 {
                // It has fallen for as long as this session runs, with the speed it had.
                assert!(off > 1.0 && !r.physics().is_awake(*x).is_ok_and(|a| !a), "it goes on falling");
            } else {
                assert!(off < 1e-5, "site {site}: {x:?} moved {off} m");
                assert!(!r.physics().is_awake(*x).expect("a body"), "site {site}: {x:?} woke");
            }
        }
        assert!(r.world().world().open().is_empty(), "{:?}", r.world().world().open());
    }
}
