//! A part of a world (world-model.md 3.5a): the same entries applied to a whole world and to a part of it. Whatever the
//! part gives a verdict on is the whole world's verdict, and whatever it doesn't call open is the same to the byte.

use std::collections::BTreeSet;

use bytes::Bytes;
use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_core::{Frame, LineId, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Needs, Outcome, Reason, SignedEntry};
use pe_sim::{Component, Transform};
use pe_world::called::Calls;
use pe_world::components::{
    Active, BlobRef, Collider, Folder, Hand, Light, Name, OneThing, Playback, Player, Protection, RigidBody, SimSize,
    body_kind, light_kind, shape_kind,
};
use pe_world::edit::{Actor, Op, Precondition, Row, Target, Transaction};
use pe_world::here::{CellState, Found, Here, Known, Place};
use pe_world::open::CellHash;
use pe_world::per_player::{Mode, ModeRow, Selector};
use pe_world::places::Places;
use pe_world::preset::ARRIVAL;
use pe_world::script::LogicReport;
use pe_world::test_util::{give_range, stand_at};
use pe_world::{BlobStore, BodyHandPose, Claim, GENESIS, HandPose, Input, MoveSample, World, perm};

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn at_pos(x: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, 0.0, z])).expect("in range")
}

fn at(x: f64, z: f64) -> Transform {
    Transform::at(at_pos(x, z))
}

fn row<T: pe_sim::Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

fn edit(b: &mut EntryBuilder, t: &Transaction) -> SignedEntry {
    b.next(Class::Edit, Frame(1), Bytes::from(t.encode()))
}

fn input(b: &mut EntryBuilder, i: &Input) -> SignedEntry {
    b.next(Class::Input, Frame(1), Bytes::from(i.encode()))
}

/// Every object of `before` is as it was in `after`. All that a refused action leaves is its trace on what it named.
fn nothing_done(after: &World, before: &World) {
    for x in before.store().objects() {
        assert!(after.object_record(x) == before.object_record(x), "{x:?} was changed");
        assert!(
            after.same_object(before, x) || after.trace_of(x) != before.trace_of(x),
            "{x:?}: a row of it was changed"
        );
    }
}

fn apply(w: &mut World, e: &SignedEntry) -> Outcome {
    match e.entry.class {
        Class::Edit => w.apply_edit(Frame(1), e).0,
        _ => w.apply_input(Frame(1), e).0,
    }
}

const HANDS: u128 = 900;

/// `cars` of a body, a seat on it, a crate that lies on the seat and moves by itself, and a chest with a coin in it; 40 m
/// apart, and small enough that each lies in a cell of 32 m of its own. A hand for each of `keys`, within reach of a car and its
/// crate.
fn world(cars: u128, keys: &[MemberKey]) -> World {
    let mut w = World::new(1, BlobStore::default());
    w.register_folders();
    let body = |kind| RigidBody { kind, ..RigidBody::default() };
    let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
    let mut make = |id: u128, parent: Option<u128>, t: Transform| {
        w.create(oid(id), parent.map(oid), keys[0], GENESIS).expect("made");
        w.insert(oid(id), t).expect("placed");
    };
    for n in 0..cars {
        let car = 10 * n + 10;
        make(car, None, at(40.0 * n as f64 + 5.0, 5.0));
        make(car + 1, Some(car), Transform::local([0.0, 0.4, 0.0]));
        make(car + 2, Some(car + 1), Transform::local([0.0, 0.4, 0.0]));
        make(car + 3, Some(car), Transform::local([0.4, 0.0, 0.0]));
        make(car + 4, Some(car + 3), Transform::local([0.1, 0.0, 0.0]));
    }
    for (k, _) in keys.iter().enumerate() {
        let by_car = Pos::ORIGIN.checked_add(Offset([40.0 * k as f64 + 5.0, 0.4, 5.4])).expect("in range");
        make(HANDS + k as u128, None, Transform::at(by_car));
    }
    for n in 0..cars {
        let car = 10 * n + 10;
        w.insert(oid(car), body(body_kind::DYNAMIC)).expect("a body");
        w.insert(oid(car), shape).expect("a shape");
        w.insert(oid(car + 1), shape).expect("a shape");
        w.insert(oid(car + 2), body(body_kind::DYNAMIC)).expect("a body");
        w.insert(oid(car + 2), shape).expect("a shape");
        w.insert(oid(car + 3), Folder::default()).expect("a chest");
    }
    for (k, &owner) in keys.iter().enumerate() {
        // The last of three is a guest, who changes only what they made.
        w.set_member(owner, if k == 2 { perm::EDIT } else { perm::EDITOR });
        w.insert(oid(HANDS + k as u128), Hand { owner, ..Hand::default() }).expect("a hand");
    }
    w.settle_apart_anew();
    w
}

/// The cells of 32 m, each with everything in it, and of 1 km, from which on everything is here.
const SITE: i32 = -5;
const ALL_FROM: i32 = 0;

/// The part of `w` in the 32 m cells of `things` and the ones below them, with the map that says so. The larger cells around
/// them are here too, and hold nothing.
fn part(w: &World, things: &[u128]) -> World {
    let places = Places::new(w);
    let up = |c: CellKey, level: i32| CellKey { level, c: c.c.map(|v| v >> (level - c.level)) };
    let site = |x: ObjectId| places.cell(x).filter(|c| c.level <= SITE).map(|c| up(c, SITE));
    let sites: BTreeSet<_> = things.iter().map(|&t| site(oid(t)).expect("it lies in one")).collect();
    let marks = w.gone_in(&sites.iter().map(|&c| (c, true)).collect::<Vec<_>>());
    let of_them = w.store().objects().filter(|&x| site(x).is_some_and(|c| sites.contains(&c))).chain(marks);
    let mut p = w.part(of_them).expect("the same registry");
    let known = |within| Known { state: CellState::Whole { since: Frame(1) }, within };
    let mut here = Here::only_from(ALL_FROM);
    for &s in &sites {
        for level in SITE + 1..ALL_FROM {
            let c = up(s, level).c;
            let beside = |a: usize| c[a] - 1..=c[a] + 1;
            for (x, y, z) in beside(0).flat_map(|x| beside(1).flat_map(move |y| beside(2).map(move |z| (x, y, z)))) {
                here.set(CellKey { level, c: [x, y, z] }, known(false));
            }
        }
    }
    for s in sites {
        here.set(s, known(true));
        here.set(CellKey { c: [s.c[0], s.c[1] - 1, s.c[2]], ..s }, known(true));
    }
    p.set_here(here);
    p
}

#[test]
fn a_part_has_what_belongs_together_and_the_objects_above_it() {
    let keys = TestKeys::new(1, 1);
    let mut w = world(2, &[keys.key(0)]);
    // A town that only groups, with a lamp and a house far apart, and a street in between with another lamp.
    for (id, parent, x) in [(500, None, 0.0), (501, Some(500), 200.0), (502, Some(500), 300.0), (503, Some(501), 100.0)]
    {
        w.create(oid(id), parent.map(oid), keys.key(0), GENESIS).expect("made");
        let t = if parent.is_none() { at(x, 0.0) } else { Transform::local([x, 0.0, 0.0]) };
        w.insert(oid(id), t).expect("placed");
    }
    w.settle_apart_anew();
    let units =
        |ids: &[u128]| -> Vec<u128> { w.units(ids.iter().map(|&x| oid(x))).iter().map(|x| x.to_u128()).collect() };
    assert_eq!(units(&[12]), [10, 11, 12, 13, 14], "the crate brings the car, and the coin with it");
    assert_eq!(units(&[503]), [500, 501, 503], "a lamp brings the street and the town, not the house");
    assert_eq!(units(&[500]), [500], "and the town nothing");
    assert_eq!(units(&[77]), [0u128; 0]);

    let p = part(&w, &[10]);
    for x in [10, 11, 12, 13, 14] {
        assert_eq!(p.find(oid(x)), Found::Here);
        assert!(p.same_object(&w, oid(x)), "{x}");
    }
    assert_eq!((p.find(oid(20)), w.find(oid(77)), p.find(oid(77))), (Found::NotHere, Found::Never, Found::NotHere));
    assert!(p.children_whole(oid(11)) && p.children_whole(oid(13)), "below a body or in a folder nothing is missing");
    let q = part(&w, &[503]);
    assert!(!q.children_whole(oid(500)) && w.children_whole(oid(500)), "a town may have more");
    let pos = |x: f64, z: f64| Pos::ORIGIN.checked_add(Offset([x, 0.0, z])).expect("in range");
    let near = |x: f64| [pos(x - 0.5, 4.5), pos(x + 0.5, 5.5)];
    let around = |x: f64| p.here().around(near(x)[0], near(x)[1]);
    assert_eq!(around(10.0), Place::Here);
    assert!(matches!(around(45.0), Place::Missing(_)));
}

/// Out and in again, a world is what it was.
#[test]
fn what_is_taken_out_and_put_in_again_is_as_it_was() {
    let keys = TestKeys::new(1, 3);
    let mut w = world(3, &[0, 1, 2].map(|k| keys.key(k)));
    let mut a = EntryBuilder::new(&keys, 0);
    let grab = Input::Grab { object: oid(12), hand: Some(oid(HANDS)) };
    assert!(matches!(apply(&mut w, &input(&mut a, &grab)), Outcome::Applied { .. }));
    // A guest's thing counts for them wherever it is.
    let make = Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![row(at(6.0, 6.0))] };
    let made = apply(&mut w, &edit(&mut EntryBuilder::new(&keys, 2), &tx(vec![make])));
    let Outcome::Applied { created, .. } = made else { panic!("{made:?}") };
    assert_eq!(w.guests_anew().members[&keys.key(2)].things, 1);
    let (whole, d) = (w.root_hash(pe_seams::DomainId(0)), pe_seams::DomainId(0));
    let gone = w.part([oid(12), created[0]]).expect("a part");
    let mut less = w.clone();
    let went = less.unload([oid(12), created[0]]).expect("taken");
    assert_eq!(went.len(), 6);
    assert!(went.iter().all(|&x| !less.store().exists(x)) && less.claims().next().is_none(), "with the hold on it");
    assert_ne!(less.root_hash(d), whole);
    less.put_in(&gone, &went).expect("put in");
    assert_eq!((less.root_hash(d), less.root_hash_anew(d)), (whole, whole));
}

/// An edit of two things, one here and one not, counts as a whole or not at all: the one that is here is left as it is, and
/// is open.
#[test]
fn an_edit_with_something_missing_has_no_verdict() {
    let keys = TestKeys::new(1, 1);
    let mut w = world(2, &[keys.key(0)]);
    let mut p = part(&w, &[10]);
    let mut a = EntryBuilder::new(&keys, 0);
    let moved = |x: u128| Op::SetRow { id: Target::Existing(oid(x)), row: row(at(6.0, 6.0)) };
    let e = edit(&mut a, &tx(vec![moved(10), moved(20)]));
    let before = p.root_hash(pe_seams::DomainId(0));
    assert!(matches!(apply(&mut w, &e), Outcome::Applied { .. }));
    assert_eq!(apply(&mut p, &e), Outcome::NotHere { needs: vec![Needs::Object(oid(20))] });
    assert_eq!(p.root_hash(pe_seams::DomainId(0)), before);
    let open: Vec<u128> = p.may_change(&e).iter().map(|x| x.to_u128()).collect();
    assert_eq!(open, [10, 11, 12, 13, 14]);
    // What needs nothing that is missing has its verdict, a refusal too.
    assert!(matches!(apply(&mut p, &edit(&mut a, &tx(vec![moved(10)]))), Outcome::Applied { .. }));
    let nobody = EntryBuilder::new(&TestKeys::new(9, 1), 0).next(
        Class::Edit,
        Frame(1),
        Bytes::from(tx(vec![moved(20)]).encode()),
    );
    assert_eq!(apply(&mut p, &nobody), Outcome::Refused { op: None, reason: Reason::NoPermission });
}

/// An edit counts only where its author is in range, an admin's too: what it changes, what goes along with that, and where it puts
/// things. Red without the question at all, with only what it names asked about, and with only the state before it.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn an_edit_counts_only_where_its_author_is_in_range() {
    let keys = TestKeys::new(1, 2);
    let (near, far) = (keys.key(0), keys.key(1));
    let mut w = world(5, &[near, far]);
    w.set_member(near, perm::EDITOR | perm::ADMIN);
    // Cells of 32 m, one on every side: she stands at the cars at 5 and 45 m, and he at the one at 165. A group (500) at her
    // place has the first car and the last one, and another there (510) only the first one's neighbour.
    for (group, cars) in [(500, &[10, 50][..]), (510, &[20])] {
        w.create(oid(group), None, near, GENESIS).expect("made");
        w.insert(oid(group), at(5.0, 5.0)).expect("placed");
        w.insert(oid(group), SimSize { metres: 0.8 }).expect("sized");
        let under = |x: &u128| {
            let (id, parent) = (Target::Existing(oid(*x)), Target::Existing(oid(group)));
            Op::Reparent { id, parent, index: None, keep_world: true }
        };
        let e = edit(&mut EntryBuilder::new(&keys, 0), &tx(cars.iter().map(under).collect()));
        assert!(matches!(apply(&mut w, &e), Outcome::Applied { .. }));
    }
    // And a cart with a crate that hangs behind it as far as the fifth car.
    for (id, parent, t) in [(600, None, at(6.0, 5.0)), (601, Some(600), Transform::local([160.0, 0.0, 0.0]))] {
        w.create(oid(id), parent.map(oid), near, GENESIS).expect("made");
        w.insert(oid(id), t).expect("placed");
        w.insert(oid(id), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
    }
    // A lamp by itself, beside the fifth car. An object's id is a hash, far above any number.
    let [carried, new] = [1, 2].map(|n| oid((1 << 100) + n));
    w.create(carried, None, near, GENESIS).expect("made");
    w.insert(carried, at(166.0, 6.0)).expect("placed");
    w.insert(carried, lamp()).expect("a lamp");
    assert!(w.apart_holds() && w.may_have_more(oid(500)) && !w.may_have_more(oid(600)));
    let pos = |x: f64| at(x, 5.0).root_pos().expect("a root");
    stand_at(&mut w, 1, &[(near, pos(5.0)), (far, pos(165.0))], Frame(1));

    let id = |x: u128| Target::Existing(oid(x));
    let put = |x: u128, to: f64| Op::SetRow { id: id(x), row: row(at(to, 5.0)) };
    let paint = |x: u128| Op::SetRow { id: id(x), row: row(Collider { density: 3.0, ..Collider::default() }) };
    let sized = |x: u128| Op::SetRow { id: id(x), row: row(SimSize { metres: 0.9 }) };
    let make = |to: f64| Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![row(at(to, 5.0))] };
    let off = |x: u128| Op::SetRow { id: id(x), row: row(Active { on: 0, ..Active::default() }) };
    let make_in = |group: u128, to: f64| Op::Create {
        new: 0,
        parent: id(group),
        index: None,
        rows: vec![row(Transform::local([to, 0.0, 0.0]))],
    };
    let bring = |x: ObjectId, to: f64| Op::Bring {
        id: x,
        parent: Target::Root,
        index: None,
        creator: near,
        made: 0,
        rows: vec![row(at(to, 5.0))],
    };
    // What `who` does with `ops` to `w`: whether it counts, and else whether it's for being too far.
    let does = |w: &World, who: usize, ops: Vec<Op>| {
        let mut after = w.clone();
        let out = apply(&mut after, &edit(&mut EntryBuilder::new(&keys, who), &tx(ops)));
        match out {
            Outcome::Applied { .. } => "counts",
            Outcome::Refused { reason: Reason::TooFar { .. }, .. } => {
                nothing_done(&after, w);
                assert_eq!(after.store().objects().count(), w.store().objects().count());
                "too far"
            }
            Outcome::Refused { reason: Reason::MoreBelow, .. } => "more below",
            Outcome::NotHere { .. } => "no verdict",
            o => panic!("{o:?}"),
        }
    };
    for (who, ops, is) in [
        (0, vec![paint(30)], "too far"),
        (0, vec![put(30, 85.0)], "too far"),
        (0, vec![put(20, 6.0)], "counts"),
        (0, vec![put(20, 200.0)], "too far"),
        (0, vec![make(6.0)], "counts"),
        (0, vec![make(200.0)], "too far"),
        (1, vec![make(165.0)], "counts"),
        (1, vec![put(10, 165.0)], "too far"),
        (0, vec![make(6.0), paint(50)], "too far"),
        // With the cart goes the crate far away. The cart alone she may change.
        (0, vec![Op::Delete { id: id(600) }], "too far"),
        (0, vec![put(600, 7.0)], "too far"),
        (0, vec![off(600)], "too far"),
        (0, vec![paint(600)], "counts"),
        (1, vec![paint(601)], "counts"),
        // What the groups have nobody knows, wherever it is.
        (0, vec![put(500, 6.0)], "more below"),
        (0, vec![off(510)], "more below"),
        (1, vec![off(510)], "more below"),
        (0, vec![sized(500)], "counts"),
        // One that is deleted lets go of them, and is asked about alone.
        (0, vec![Op::Delete { id: id(500) }], "counts"),
        (1, vec![Op::Delete { id: id(500) }], "too far"),
        // An admin puts a place back only where they are, and what belongs there comes from wherever it is.
        (0, vec![bring(new, 6.0)], "counts"),
        (0, vec![bring(new, 200.0)], "too far"),
        (0, vec![bring(carried, 6.0)], "counts"),
        // He puts something beside him into the group, though its own place is far from him.
        (1, vec![make_in(500, 160.0)], "counts"),
        (1, vec![make_in(500, 0.0)], "too far"),
        (1, vec![sized(500)], "too far"),
    ] {
        assert_eq!(does(&w, who, ops.clone()), is, "{who}: {ops:?}");
    }

    // A part of it. Whoever has something for certain that is too far refuses, whatever else is missing; whoever may only lack
    // it has no verdict.
    let p = part(&w, &[10, 30]);
    let missing = || put(40, 125.0);
    assert_eq!(does(&p, 0, vec![paint(30), missing()]), "too far");
    assert_eq!(does(&p, 0, vec![paint(10), missing()]), "no verdict");
    assert_eq!(does(&p, 0, vec![paint(10)]), "counts");
    for op in [put(500, 6.0), off(500)] {
        assert_eq!(does(&p, 0, vec![op.clone()]), "more below", "{op:?}");
    }
    for (who, is) in [(0, "counts"), (1, "too far")] {
        assert_eq!(does(&p, who, vec![Op::Delete { id: id(500) }]), is);
    }

    // Time has ended because of him, and what he did last still counts. Somebody who has yet to sign where they are does nothing.
    let mut gone = w.clone();
    gone.end_presence(far);
    assert_eq!(does(&gone, 1, vec![paint(50)]), "counts");
    let mut nowhere = w.clone();
    let third = TestKeys::new(1, 3);
    nowhere.set_member(third.key(2), perm::EDITOR);
    let e = edit(&mut EntryBuilder::new(&third, 2), &tx(vec![paint(10)]));
    assert!(matches!(apply(&mut nowhere, &e), Outcome::Refused { reason: Reason::TooFar { .. }, .. }));
    // Where everybody has the whole world, all of it counts.
    let mut whole = w.clone();
    pe_world::test_util::everywhere(&mut whole, &[near, far]);
    assert_eq!(does(&whole, 0, vec![paint(50)]), "counts");
}

/// What a player grabs, pushes and publishes to counts only where they are in range, and their hand goes nowhere else. Letting go
/// counts from anywhere, and a push is spent whatever becomes of it. Red without the question at each of the four, with only a
/// hand's first pose asked about, and with a hand that renews what it holds wherever that is.
#[test]
fn hands_and_pushes_count_only_in_range() {
    let keys = TestKeys::new(1, 2);
    let (near, far) = (keys.key(0), keys.key(1));
    let mut w = world(5, &[near, far]);
    // Cells of 32 m, one on every side: she stands at the cars at 5 and 45 m, and he at the one at 165. Her hand is at the first
    // one, and his at the second.
    let pos = |x: f64| at(x, 5.4).root_pos().expect("a root");
    let intensity = 1;
    let shared = |x: u128| Op::SetFieldMode {
        id: Target::Existing(oid(x)),
        component: Light::ID,
        field: intensity,
        mode: Some(ModeRow { mode: Mode::Decoupled, selector: Selector::Latest }),
    };
    for x in [10, 30] {
        let light = Light { kind: light_kind::POINT, intensity: 1.0, range: 5.0, color: [1.0; 3], ..Light::default() };
        w.insert(oid(x), light).expect("a light");
    }
    let modes = edit(&mut EntryBuilder::new(&keys, 0), &tx(vec![shared(10), shared(30)]));
    assert!(matches!(apply(&mut w, &modes), Outcome::Applied { .. }));
    stand_at(&mut w, 1, &[(near, pos(5.0)), (far, pos(165.0))], Frame(1));

    let pose = |x: f64| HandPose { pos: pos(x), rot: [0.0, 0.0, 0.0, 1.0], grip: 0.0, engaged: true, fingers: None };
    let hand = |h: u128, to: &[f64]| Input::Hand {
        hand: oid(HANDS + h),
        poses: to.iter().map(|&x| pose(x)).collect(),
        hold: 0,
    };
    let grab = |x: u128, h: Option<u128>| Input::Grab { object: oid(x), hand: h.map(|h| oid(HANDS + h)) };
    let push = |x: u128, much: f32| Input::Push { object: oid(x), impulse: [much, 0.0, 0.0], at: None };
    let publish = |x: u128| Input::Publish {
        object: oid(x),
        component: Light::ID,
        field: intensity,
        value: 3.0f32.to_le_bytes().to_vec(),
    };
    // What `who` does with `i` to `w`.
    let does = |w: &mut World, who: usize, i: &Input| {
        let before = w.clone();
        match apply(w, &input(&mut EntryBuilder::new(&keys, who), i)) {
            Outcome::Applied { .. } => "counts",
            Outcome::Refused { reason: Reason::TooFar { .. }, .. } => {
                nothing_done(w, &before);
                assert!(w.claims().eq(before.claims()));
                "too far"
            }
            Outcome::Refused { reason: Reason::Invalid { .. }, .. } => "over the budget",
            o => panic!("{o:?}"),
        }
    };
    let p = part(&w, &[10, 30]);
    for (who, i, is) in [
        (0, grab(10, Some(0)), "counts"),
        (0, grab(10, None), "counts"),
        (0, grab(30, None), "too far"),
        (1, grab(10, None), "too far"),
        (0, push(10, 1.0), "counts"),
        (0, push(30, 1.0), "too far"),
        (0, publish(10), "counts"),
        (0, publish(30), "too far"),
        (0, hand(0, &[5.1, 5.2]), "counts"),
        (0, hand(0, &[85.0]), "too far"),
        (0, hand(0, &[5.1, 85.0]), "too far"),
    ] {
        for w in [&w, &p] {
            assert_eq!(does(&mut w.clone(), who, &i), is, "{who}: {i:?}");
        }
    }
    // His hand comes to him from where he isn't.
    assert_eq!(does(&mut w.clone(), 1, &hand(1, &[165.0])), "counts");
    // The push that was refused is spent.
    for mut w in [w.clone(), p.clone()] {
        assert_eq!(does(&mut w, 0, &push(30, 1.5)), "too far");
        assert_eq!(does(&mut w, 0, &push(10, 1.0)), "over the budget");
        assert_eq!(does(&mut w, 0, &push(10, 0.5)), "counts");
    }
    // What she holds gets out of her range: she can let go of it or throw it, and not keep it by asking for it again.
    let [linear, angular] = [[1.0, 0.0, 0.0], [0.0; 3]];
    let holds = |w: &World| w.claims().any(|(o, _)| o == oid(10));
    for by in [Some(0), None] {
        let mut held = w.clone();
        assert_eq!(does(&mut held, 0, &grab(10, by)), "counts");
        held.insert(oid(10), at(200.0, 5.0)).expect("moved");
        assert_eq!(does(&mut held, 0, &grab(10, by)), "too far");
        for i in [Input::Release { object: oid(10) }, Input::Throw { object: oid(10), linear, angular }] {
            let mut after = held.clone();
            assert!(holds(&after));
            assert_eq!(does(&mut after, 0, &i), "counts");
            assert!(!holds(&after), "{i:?}");
        }
        // Nor does her hand keep it any longer, though it is closed and in range. Where the thing is with her, it does.
        for (at_, longer) in [(200.0, false), (5.0, true)] {
            let mut held = held.clone();
            held.insert(oid(10), at(at_, 5.0)).expect("moved");
            let until = |w: &World| w.claims().find(|(o, _)| *o == oid(10)).map(|(_, c)| c.until);
            let was = until(&held).expect("held");
            let pose = Bytes::from(hand(0, &[5.1]).encode());
            let e = EntryBuilder::new(&keys, 0).next(Class::Input, Frame(20), pose);
            let said = held.apply_input(Frame(20), &e).0;
            assert!(matches!(said, Outcome::Applied { .. }), "{said:?}");
            assert_eq!(until(&held).expect("held") > was, longer && by.is_some(), "{by:?} at {at_}");
        }
    }
    // Where everybody has the whole world, all of it counts.
    pe_world::test_util::everywhere(&mut w, &[near, far]);
    for i in [grab(30, None), push(30, 1.0), publish(30), hand(0, &[85.0])] {
        assert_eq!(does(&mut w.clone(), 0, &i), "counts", "{i:?}");
    }
}

/// What a player holds stays in their hand however fast they go. Something small lies in a cell of 4 m, and who runs takes part in
/// none so small: it counts by the cell around it. They can't take anything so small then, and what is far away they still can't
/// keep. Red where a hold goes by the thing's own cell.
#[test]
fn a_small_thing_stays_in_the_hand_of_somebody_who_runs() {
    let keys = TestKeys::new(1, 1);
    let who = keys.key(0);
    let mut whole = world(1, &[who]);
    // A coin of a small maker, in the hand: 2 cm, in a cell of 4 m.
    const COIN: u128 = 700;
    let pos = Pos::ORIGIN.checked_add(Offset([5.0, 0.4, 5.4])).expect("in range");
    let small = Collider { kind: shape_kind::SPHERE, size: [0.02, 0.0, 0.0], ..Collider::default() };
    whole.create(oid(COIN), None, who, GENESIS).expect("made");
    whole.insert(oid(COIN), Transform::at(pos)).expect("placed");
    whole.insert(oid(COIN), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
    whole.insert(oid(COIN), small).expect("a shape");
    whole.insert(oid(COIN), SimSize { metres: 0.1 }).expect("sized");
    let cell = whole.places().cell(oid(COIN)).expect("a place");
    assert_eq!(cell.level, SITE - 3);
    let grab = Input::Grab { object: oid(COIN), hand: Some(oid(HANDS)) };
    let pose = HandPose { pos, rot: [0.0, 0.0, 0.0, 1.0], grip: 0.0, engaged: true, fingers: None };
    let closed = Input::Hand { hand: oid(HANDS), poses: vec![pose], hold: 0 };
    let until = |w: &World| w.claims().find(|(o, _)| *o == oid(COIN)).map(|(_, c)| c.until);
    let does = |w: &mut World, i: &Input| {
        let e = EntryBuilder::new(&keys, 0).next(Class::Input, Frame(20), Bytes::from(i.encode()));
        w.apply_input(Frame(20), &e).0
    };
    // They run: from the cells of ordinary things up. It was taken before.
    let mut held = whole.clone();
    assert!(matches!(apply(&mut held, &input(&mut EntryBuilder::new(&keys, 0), &grab)), Outcome::Applied { .. }));
    let was = until(&held).expect("held");
    for w in [&mut whole, &mut held] {
        stand_at(w, 1, &[(who, pos)], Frame(2));
        assert!(!w.presences().may_act(&who, &cell));
    }
    assert!(matches!(does(&mut whole, &grab), Outcome::Refused { reason: Reason::TooFar { .. }, .. }));
    for i in [&closed, &grab] {
        let mut held = held.clone();
        assert!(matches!(does(&mut held, i), Outcome::Applied { .. }), "{i:?}");
        assert!(until(&held).expect("held") > was, "{i:?}");
    }
    // It is far away.
    held.insert(oid(COIN), at(200.0, 5.0)).expect("moved");
    assert!(matches!(does(&mut held.clone(), &grab), Outcome::Refused { reason: Reason::TooFar { .. }, .. }));
    assert!(matches!(does(&mut held, &closed), Outcome::Applied { .. }));
    assert_eq!(until(&held), Some(was));
}

/// A group that only groups may have something elsewhere that somebody holds, or a member's hand: whether it can be switched
/// off is not for a part of it to say. A car is one thing, here with all it has.
#[test]
fn a_group_is_switched_off_only_where_all_of_it_is() {
    let keys = TestKeys::new(1, 2);
    let mut w = world(2, &[keys.key(0), keys.key(1)]);
    w.create(oid(500), None, keys.key(0), GENESIS).expect("made");
    w.insert(oid(500), at(0.0, 0.0)).expect("placed");
    let mut a = EntryBuilder::new(&keys, 0);
    let under = |x: u128| {
        let (id, parent) = (Target::Existing(oid(x)), Target::Existing(oid(500)));
        Op::Reparent { id, parent, index: None, keep_world: true }
    };
    let into = edit(&mut a, &tx(vec![under(10), under(20)]));
    assert!(matches!(apply(&mut w, &into), Outcome::Applied { .. }));
    let grab = Input::Grab { object: oid(20), hand: Some(oid(HANDS + 1)) };
    let held = input(&mut EntryBuilder::new(&keys, 1), &grab);
    assert!(matches!(apply(&mut w, &held), Outcome::Applied { .. }));
    let mut p = part(&w, &[10]);
    let off = |x: u128| Op::SetRow { id: Target::Existing(oid(x)), row: row(Active { on: 0, ..Active::default() }) };
    let town = edit(&mut a, &tx(vec![off(500)]));
    assert_eq!(apply(&mut w, &town), Outcome::Refused { op: None, reason: Reason::Held { by: keys.key(1) } });
    assert_eq!(apply(&mut p, &town), Outcome::NotHere { needs: vec![Needs::ChildrenOf(oid(500))] });
    assert!(!p.off(oid(10)) && p.open().things.contains_key(&oid(10)), "whether it's off is a guess");
    // Whether it can become a folder, in which nothing moves, is asked of all below it as well.
    let mut p = part(&w, &[10]);
    let folder = Op::SetRow { id: Target::Existing(oid(500)), row: row(Folder::default()) };
    let folder = edit(&mut a, &tx(vec![folder]));
    assert_eq!(apply(&mut p, &folder), Outcome::NotHere { needs: vec![Needs::ChildrenOf(oid(500))] });
    let mut p = part(&w, &[10]);
    let car = edit(&mut a, &tx(vec![off(10)]));
    assert!(matches!(apply(&mut p, &car), Outcome::Applied { .. }));
    assert!(matches!(apply(&mut w, &car), Outcome::Applied { .. }));
    assert!(p.off(oid(12)) && p.same_object(&w, oid(12)));
}

/// An admin's `Clear` takes what is here and is all here. A group whose rest is elsewhere may stay there for something in it,
/// so it stays here too, as a guess. Where everything is here it goes, though there is a map.
#[test]
fn a_clear_guesses_at_a_group_that_is_not_all_here() {
    let keys = TestKeys::new(1, 2);
    let mut w = world(3, &[keys.key(0), keys.key(1)]);
    w.set_member(keys.key(1), perm::ADMIN);
    w.create(oid(500), None, keys.key(0), GENESIS).expect("made");
    w.insert(oid(500), at(0.0, 0.0)).expect("placed");
    let under = |x: u128| {
        let (id, parent) = (Target::Existing(oid(x)), Target::Existing(oid(500)));
        Op::Reparent { id, parent, index: None, keep_world: true }
    };
    let into = edit(&mut EntryBuilder::new(&keys, 0), &tx(vec![under(10), under(20)]));
    assert!(matches!(apply(&mut w, &into), Outcome::Applied { .. }));
    let mut p = part(&w, &[10, 30]);
    let mut held = w.clone();
    held.set_here(p.here().clone());
    held.hold_all(Frame(1));
    let clear = input(&mut EntryBuilder::new(&keys, 1), &Input::Clear { maker: keys.key(0) });
    for m in [&mut w, &mut p, &mut held] {
        assert!(matches!(apply(m, &clear), Outcome::Applied { .. }));
        assert!(!m.store().exists(oid(30)) && m.cleared().contains_key(&keys.key(0)));
    }
    assert!(!w.store().exists(oid(10)) && p.store().exists(oid(10)));
    for x in [500, 10, 14] {
        assert!(p.open().things.contains_key(&oid(x)), "{x}");
    }
    assert!(held.open().is_empty(), "{:?}", held.open());
    assert!([10, 14, 20, 30, 500].iter().all(|&x| !held.store().exists(oid(x))) && held.cleared() == w.cleared());
}

/// Whatever is another in the part than in the whole world is a guess there by its own word, with the cell it lies in; and so is
/// the cell of a mark that is another one, or none.
fn differences_are_open(p: &World, w: &World, ids: &[ObjectId], what: &str) {
    let places = p.places();
    // It may have gone where the part has nothing.
    let is_open = |c: &CellKey| matches!(p.cell_hash(c), CellHash::Open(_) | CellHash::NotHere);
    for x in p.store().objects().filter(|&x| !p.same_object(w, x)) {
        assert!(p.open().things.contains_key(&x), "{what}: {x:?} differs and is no guess: {:?}", p.open());
        assert!(places.cell(x).is_none_or(|c| is_open(&c)), "{what}: the cell of {x:?}");
    }
    let gone = ids.iter().filter(|x| !p.store().exists(**x) && !p.same_object(w, **x));
    for (x, c) in gone.filter_map(|&x| Some((x, p.went_from(x)?))) {
        let hash = p.cell_hash(&c);
        assert!(matches!(hash, CellHash::Open(_) | CellHash::NotHere), "{what}: the mark of {x:?} in {c:?}: {hash:?}");
    }
}

/// Three cars, two of them in the part.
fn two_of_three(keys: &TestKeys) -> (World, World) {
    let w = world(3, &[0, 1, 2].map(|k| keys.key(k)));
    let p = part(&w, &[10, 20]);
    (w, p)
}

fn on(x: u128) -> Target {
    Target::Existing(oid(x))
}

fn under(x: u128, parent: u128) -> Op {
    Op::Reparent { id: on(x), parent: on(parent), index: None, keep_world: true }
}

/// Applied to both: what the whole world says, and the part.
fn both(w: &mut World, p: &mut World, e: &SignedEntry) -> (Outcome, Outcome) {
    let said = (apply(w, e), apply(p, e));
    p.follow_open();
    differences_are_open(p, w, &(0..1000).map(oid).collect::<Vec<_>>(), "after it");
    said
}

/// That something is gone may be a guess too: brought back by an edit without a verdict here, or a guess when it was deleted here.
/// What another edit then does with it is one as well.
#[test]
fn what_is_gone_may_be_a_guess() {
    let keys = TestKeys::new(1, 3);
    let far = || Op::SetRow { id: on(30), row: row(at(86.0, 6.0)) };

    // The second car goes, and comes back together with a change to the third, which isn't here.
    let (mut w, mut p) = two_of_three(&keys);
    let mut a = EntryBuilder::new(&keys, 0);
    let away = edit(&mut a, &tx(vec![Op::Delete { id: on(20) }]));
    let (there, here) = both(&mut w, &mut p, &away);
    assert!(matches!(there, Outcome::Applied { .. }) && here == there);
    let back = edit(&mut a, &tx(vec![Op::Undelete { id: oid(20) }, far()]));
    let (there, here) = both(&mut w, &mut p, &back);
    assert!(matches!((there, here), (Outcome::Applied { .. }, Outcome::NotHere { .. })));
    assert!(!p.open().things.contains_key(&oid(10)));
    let (mut w2, mut p2) = (w.clone(), p.clone());
    // Here it hangs below nothing: what it was to hang below was deleted, and its deletion noted.
    let (there, here) = both(&mut w, &mut p, &edit(&mut a, &tx(vec![under(10, 20)])));
    assert!(matches!((&there, &here), (Outcome::Applied { .. }, Outcome::Applied { notes, .. }) if !notes.is_empty()));
    assert!(p.open().things.contains_key(&oid(12)), "the whole first car may be elsewhere");
    // Something else that the same edit does, with a new part for the one that is gone.
    let onto = Op::Create { new: 0, parent: on(20), index: None, rows: vec![] };
    let and = Op::SetRow { id: on(13), row: row(Transform::local([1.0, 0.0, 0.0])) };
    let (there, here) = both(&mut w2, &mut p2, &edit(&mut a, &tx(vec![onto, and])));
    assert!(matches!(there, Outcome::Applied { .. }) && here != there, "{here:?}");
    assert!(p2.open().things.contains_key(&oid(13)) && !p2.open().things.contains_key(&oid(12)));

    // The second car is moved by an edit without a verdict here, so here it can still be deleted as it lay before.
    let (mut w, mut p) = two_of_three(&keys);
    let stood = *w.store().get::<Transform>(oid(20)).expect("placed");
    let hash = pe_seams::Hash::of("pe.content", bytemuck::bytes_of(&stood));
    let moved = Op::SetRow { id: on(20), row: row(at(46.0, 6.0)) };
    let (there, here) = both(&mut w, &mut p, &edit(&mut a, &tx(vec![moved, far()])));
    assert!(matches!((there, here), (Outcome::Applied { .. }, Outcome::NotHere { .. })));
    let mut delete = tx(vec![Op::Delete { id: on(20) }]);
    delete.preconditions.push(Precondition::Content {
        id: oid(20),
        component: pe_sim::ComponentId::TRANSFORM,
        instance: 0,
        hash,
    });
    let (there, here) = both(&mut w, &mut p, &edit(&mut a, &delete));
    assert!(matches!((&there, &here), (Outcome::Refused { .. }, Outcome::Applied { .. })), "{there:?}, {here:?}");
    let (there, here) = both(&mut w, &mut p, &edit(&mut a, &tx(vec![under(10, 20)])));
    assert!(matches!(there, Outcome::Applied { .. }) && here != there, "{here:?}");
    assert!(p.open().things.contains_key(&oid(12)));
}

/// An edit that rests on a guess and brings something back here, which it doesn't in truth.
#[test]
fn what_comes_back_on_a_guess_is_one() {
    let keys = TestKeys::new(1, 3);
    let (mut w, mut p) = two_of_three(&keys);
    let mut a = EntryBuilder::new(&keys, 0);
    let away = |x: u128| Op::Delete { id: on(x) };
    let lay = p.places().cell(oid(10)).expect("it lies in one");
    both(&mut w, &mut p, &edit(&mut a, &tx(vec![away(10)])));
    // In truth the second car is gone too.
    let (there, here) = both(&mut w, &mut p, &edit(&mut a, &tx(vec![away(20), away(30)])));
    assert!(matches!((there, here), (Outcome::Applied { .. }, Outcome::NotHere { .. })));
    assert!(matches!(p.cell_hash(&lay), CellHash::Is(_)));
    let moved = Op::SetRow { id: on(20), row: row(at(46.0, 6.0)) };
    let (there, here) = both(&mut w, &mut p, &edit(&mut a, &tx(vec![moved, Op::Undelete { id: oid(10) }])));
    assert!(matches!((there, here), (Outcome::Refused { .. }, Outcome::Applied { .. })));
    assert!((10..15).all(|x| p.store().exists(oid(x)) && p.open().things.contains_key(&oid(x))));
    assert!(matches!(p.cell_hash(&lay), CellHash::Open(_)));
}

/// A box with a lamp on it is a guess only for the place it flew to, which isn't here. Whoever pushes it there, or paints its lamp, gives it no other
/// reason to be one: it is as right as before, and certain once the place is here. Whoever takes hold of it, deletes it or hangs it on something does,
/// and so does an edit about two such things. Letting go doesn't, and neither does an edit by somebody far away: one counts from anywhere. Red if whatever is done to it makes it a guess for good: then nobody ever has it for certain.
#[test]
fn what_is_done_to_a_thing_that_flew_off_is_no_other_reason() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let body = || vec![row(RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }), row(lamp())];
    let ops = vec![
        makes(0, Target::Root, at(8.0, 8.0), body()),
        makes(1, Target::New(0), Transform::local([0.5, 0.0, 0.0]), vec![row(lamp())]),
        makes(2, Target::Root, at(12.0, 8.0), body()),
    ];
    let made = done(&mut w, &mut a, ops);
    let [flew, on_it, other] = made[..] else { panic!("{made:?}") };
    let mut p = part(&w, &[10]);
    p.mark_away(made.iter().copied(), Frame(1));
    let id = Target::Existing;
    let paint = |x: ObjectId| Op::SetRow { id: id(x), row: row(Light { intensity: 7.0, ..lamp() }) };
    let hang = Op::Reparent { id: id(flew), parent: id(other), index: None, keep_world: true };
    let acts = [
        (input(&mut a, &Input::Push { object: flew, impulse: [0.5, 0.0, 0.0], at: None }), vec![]),
        (edit(&mut a, &tx(vec![paint(on_it)])), vec![]),
        (edit(&mut a, &tx(vec![paint(on_it), paint(flew)])), vec![]),
        (edit(&mut a, &tx(vec![paint(on_it), paint(other)])), vec![on_it, other]),
        (input(&mut a, &Input::Release { object: flew }), vec![]),
        (input(&mut a, &Input::Grab { object: flew, hand: None }), vec![flew, on_it]),
        (edit(&mut a, &tx(vec![Op::Delete { id: id(flew) }])), vec![flew, on_it]),
        (edit(&mut a, &tx(vec![hang])), vec![flew, on_it]),
    ];
    for (n, (act, not_only)) in acts.iter().enumerate() {
        let mut p = p.clone();
        let is = apply(&mut p, act);
        assert!(matches!(is, Outcome::Applied { .. }), "{n}: {is:?}");
        for x in &made {
            assert!(p.open().things.contains_key(x), "{n}: {x:?} is a guess as before");
            // What something is hung on may get a mark of that.
            let is_under = *x == other && n == acts.len() - 1;
            assert!(is_under || p.open().away.contains(x) != not_only.contains(x), "{n}: {x:?}");
        }
    }
    for x in [5.0, 165.0] {
        let mut p = p.clone();
        stand_at(&mut p, 1, &[(keys.key(0), at_pos(x, 5.0))], Frame(1));
        let is = apply(&mut p, &acts[1].0);
        assert!(matches!(is, Outcome::Applied { .. }), "{x}: {is:?}");
        assert!(p.open().away.contains(&on_it), "from {x} m");
    }
    // One that was a guess for another reason stays that.
    p.mark_open([flew, on_it], Frame(1));
    assert!(matches!(apply(&mut p, &acts[0].0), Outcome::Applied { .. }));
    assert_eq!(p.open().away, [other].into());
}

/// Everything is here, and what lies in one cell only as it was.
struct OldPlace(CellKey, BTreeSet<ObjectId>);

impl pe_world::stage_part::Others for OldPlace {
    fn thing(&self, id: ObjectId) -> bool {
        self.1.contains(&id)
    }
    fn runs_elsewhere(&self, id: ObjectId) -> bool {
        self.thing(id)
    }
    fn followed_since(&self, id: ObjectId, _: Frame) -> bool {
        !self.thing(id)
    }
    fn place(&self, cell: &CellKey) -> bool {
        *cell == self.0
    }
    fn around(&self, _: Pos, _: f32) -> bool {
        false
    }
}

/// (Everybody holds the whole domain; @world-chunks, @chunks-reviewer) Somebody far away drives a cart, and what is here of it is old. A crate that hangs behind it,
/// just over the edge of its place, is taken off: it lies in a place where nobody is, by where the cart was. So it is a guess there, with its place, and the cart's newest state is wanted, by
/// whoever took it off and by everybody else. The cart is no guess for it, and nor is what has nothing to do with it. Red with what was read never asked whether it is
/// old, and with whatever was old before the edit left without a mark.
#[test]
fn what_is_taken_off_an_old_cart_is_a_guess_where_it_lands() {
    let keys = TestKeys::new(12, 2);
    let mut w = world(6, &[keys.key(0), keys.key(1)]);
    for (id, parent, t) in [(600, None, at(31.7, 5.0)), (601, Some(600), Transform::local([0.8, 0.0, 0.0]))] {
        w.create(oid(id), parent.map(oid), keys.key(0), GENESIS).expect("made");
        w.insert(oid(id), t).expect("placed");
    }
    // All that hangs on what can move is one thing with it. One larger than a metre would lie in a larger place than [`part`] takes in.
    w.insert(oid(600), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
    w.settle_apart_anew();
    let mut p = part(&w, &[10, 20, 30, 40, 50, 60]);
    let old = p.places().cell(oid(600)).expect("a cell");
    let there: BTreeSet<ObjectId> = p.store().objects().filter(|x| p.places().cell(*x) == Some(old)).collect();
    assert!(there.contains(&oid(601)) && !there.contains(&oid(20)), "{there:?}");
    p.set_others(Some(std::sync::Arc::new(OldPlace(old, there))));
    let mut b = EntryBuilder::new(&keys, 0);
    let paint = |x: u128| Op::SetRow { id: on(x), row: row(Light { intensity: 3.0, ..lamp() }) };

    let e = edit(&mut b, &tx(vec![paint(20)]));
    assert!(matches!(apply(&mut p, &e), Outcome::Applied { .. }));
    assert!(p.open().is_empty() && p.wants_newest().is_empty(), "it rests on nothing old: {:?}", p.open());

    let off = Op::Reparent { id: on(601), parent: Target::Root, index: None, keep_world: true };
    let e = edit(&mut b, &tx(vec![off]));
    let is = apply(&mut p, &e);
    assert!(matches!(is, Outcome::Applied { .. }), "{is:?}");
    let lands = p.places().cell(oid(601)).expect("a cell");
    assert_ne!(lands, old);
    let open: Vec<ObjectId> = p.open().things.keys().copied().collect();
    assert_eq!(open, [oid(601)]);
    assert_eq!(*p.wants_newest(), [(old, Frame(1))].into());
    // As at every frame's end. The place it lay in is marked with it, as for every guess.
    p.follow_open();
    assert_eq!(p.open().cells.keys().copied().collect::<BTreeSet<_>>(), [lands, old].into());
    // Both marks end with it.
    p.are_certain([oid(601)]);
    p.follow_open();
    assert!(p.open().is_empty(), "{:?}", p.open());
}

/// (Case 32; @physics-2, @engine-architect) All of a home hangs on one group, and somebody stands where that lies. Somebody else, far from there, moves what hangs on it, or makes something new on it: that is no guess.
/// It is one if the group is more than that, such as a cart, and if something is taken off the group: where it lies then follows from where the group is. Red with every
/// edit that reads something old taken for a guess, and with none that comes by something it doesn't write.
#[test]
fn what_hangs_on_a_group_that_lies_elsewhere_is_edited_for_certain() {
    let keys = TestKeys::new(12, 2);
    // `cart`: whether it can move by itself.
    let after = |cart: bool, op: Op| {
        let mut w = world(6, &[keys.key(0), keys.key(1)]);
        for (id, parent, t) in [(600, None, at(20.0, 5.0)), (601, Some(600), Transform::local([145.0, 0.0, 0.0]))] {
            w.create(oid(id), parent.map(oid), keys.key(0), GENESIS).expect("made");
            w.insert(oid(id), t).expect("placed");
        }
        let body = RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() };
        w.insert(oid(601), body).expect("a body");
        if cart {
            w.insert(oid(600), lamp()).expect("it shines");
        }
        w.settle_apart_anew();
        let mut p = part(&w, &[10, 20, 30, 40, 50, 60]);
        let [old, here] = [600, 601].map(|x| p.places().cell(oid(x)).expect("a cell"));
        assert_ne!(old, here, "it tests nothing");
        let there: BTreeSet<ObjectId> = p.store().objects().filter(|x| p.places().cell(*x) == Some(old)).collect();
        assert!(there.contains(&oid(600)) && !there.contains(&oid(601)), "{there:?}");
        p.set_others(Some(std::sync::Arc::new(OldPlace(old, there))));
        let is = apply(&mut p, &edit(&mut EntryBuilder::new(&keys, 0), &tx(vec![op])));
        assert!(matches!(is, Outcome::Applied { .. }), "{is:?}");
        assert_eq!(p.open().things.is_empty(), p.wants_newest().is_empty(), "{:?}", p.open());
        !p.open().things.is_empty()
    };
    let moves = || Op::SetRow { id: on(601), row: row(Transform::local([145.0, 1.0, 0.0])) };
    let rows = vec![row(Transform::local([145.0, 2.0, 0.0]))];
    let makes = Op::Create { new: 0, parent: on(600), index: None, rows };
    let off = || Op::Reparent { id: on(601), parent: Target::Root, index: None, keep_world: true };
    assert!(!after(false, moves()), "it was moved");
    assert!(!after(false, makes), "it was made");
    assert!(after(false, off()), "it was taken off");
    assert!(after(true, moves()), "it was moved, on something that is more than a group");
}

/// A player and their hands are a guess only for a place that isn't here. What they do themselves gives them no other reason to be one: a hand is a
/// thing of its own, but always where the body is. Red with the two taken for two things, and with a movement taken for more than writing rows: whoever
/// moved while a place beside them was missing stayed a guess for good. Somebody else's hand has nothing to do with that body, and stays one by itself.
#[test]
fn a_player_who_moves_stays_a_guess_for_the_missing_place_alone() {
    let keys = TestKeys::new(1, 2);
    let mut w = world(1, &[keys.key(0), keys.key(1)]);
    pe_world::test_util::give_bodies(&mut w);
    let (body, hands) = (oid(700), [701, 702, 703].map(oid));
    w.create(body, None, keys.key(0), GENESIS).expect("made");
    w.insert(body, at(6.0, 6.0)).expect("placed");
    w.insert(body, Player { owner: keys.key(0), ..Player::default() }).expect("a player");
    for (n, hand) in hands.into_iter().enumerate() {
        w.create(hand, Some(body), keys.key(0), GENESIS).expect("made");
        w.insert(hand, Transform::local([0.2, 1.0, 0.0])).expect("placed");
        // The last one isn't theirs, though it hangs there.
        w.insert(hand, Hand { owner: keys.key(n / 2), ..Hand::default() }).expect("a hand");
    }
    let mut p = part(&w, &[10]);
    assert_eq!(hands.map(|h| p.body_with(h)), [body, body, hands[2]]);
    assert_eq!(p.body_with(body), body);
    let all = [body, hands[0], hands[1], hands[2]];
    p.mark_away(all, Frame(1));
    let pos = at(6.1, 6.1).root_pos().expect("a root");
    let pose = HandPose { pos, rot: [0.0, 0.0, 0.0, 1.0], grip: 0.0, engaged: true, fingers: None };
    let moves = |hand: ObjectId| Input::Hand { hand, poses: vec![pose], hold: 0 };
    let mut a = EntryBuilder::new(&keys, 0);
    for hand in &hands[..2] {
        let is = apply(&mut p, &input(&mut a, &moves(*hand)));
        assert!(matches!(is, Outcome::Applied { .. }), "{is:?}");
        assert_eq!(p.open().away, all.into(), "after {hand:?}");
    }
    // Each step's own movement, and going away, which lets go of all they hold.
    let head = [0.0, 0.0, 0.0, 1.0];
    let step = MoveSample {
        stick: [127, 0],
        stick_yaw: 0,
        heading: 7,
        jumps: 0,
        head_pos: [0.0, 1.6, 0.0],
        head_rot: head,
        tracked: true,
    };
    let in_body =
        BodyHandPose { offset: Offset([0.3, 1.0, -0.4]), rot: head, grip: 0.0, engaged: false, fingers: None };
    for by in [
        Input::Move { body, samples: vec![step], hold: 0 },
        Input::BodyHand { hand: hands[0], poses: vec![in_body], hold: 0 },
        Input::Away { body },
    ] {
        let is = apply(&mut p, &input(&mut a, &by));
        assert!(matches!(is, Outcome::Applied { .. }), "{by:?}: {is:?}");
        assert_eq!(p.open().away, all.into(), "after {by:?}");
    }
    let is = apply(&mut p, &input(&mut EntryBuilder::new(&keys, 1), &moves(hands[2])));
    assert!(matches!(is, Outcome::Applied { .. }), "{is:?}");
    assert_eq!(p.open().away, all.into(), "a hand that isn't theirs");
}

/// (Batch 520) Somebody moves where they are, and here that place is only a copy. Nothing here goes by it, so nothing is wished for: they do so in every step, and it would be fetched for as
/// long as they are there. If their hand gets to a place that is right here or takes something that is, or they edit something, the place that this went by is wanted. Red with it wanted each time.
#[test]
fn whoever_moves_in_their_own_place_makes_nobody_wish_for_it() {
    let keys = TestKeys::new(1, 2);
    let mut w = world(2, &[keys.key(0), keys.key(1)]);
    pe_world::test_util::give_bodies(&mut w);
    let body = oid(700);
    w.create(body, None, keys.key(0), GENESIS).expect("made");
    w.insert(body, at(6.0, 6.0)).expect("placed");
    w.insert(body, Player { owner: keys.key(0), ..Player::default() }).expect("a player");
    let p = part(&w, &[10, 20]);
    let old = p.places().cell(body).expect("a cell");
    let mut there: BTreeSet<ObjectId> = p.store().objects().filter(|x| p.places().cell(*x) == Some(old)).collect();
    let (hand, its) = (oid(HANDS), p.places().cell(oid(HANDS)).expect("a cell"));
    there.insert(hand);
    let mut a = EntryBuilder::new(&keys, 0);
    let step = MoveSample {
        stick: [127, 0],
        stick_yaw: 0,
        heading: 7,
        jumps: 0,
        head_pos: [0.0, 1.6, 0.0],
        head_rot: [0.0, 0.0, 0.0, 1.0],
        tracked: true,
    };
    let pose = |x: f64| HandPose {
        pos: at(x, 5.4).root_pos().expect("a root"),
        rot: [0.0, 0.0, 0.0, 1.0],
        grip: 0.0,
        engaged: true,
        fingers: None,
    };
    let puts = |x: f64| Input::Hand { hand, poses: vec![pose(x)], hold: 0 };
    let paint = Op::SetRow { id: on(10), row: row(Light { intensity: 3.0, ..lamp() }) };
    let moves = Input::Move { body, samples: vec![step], hold: 0 };
    // Their hand is an old copy here, and the crate isn't.
    let takes = Input::Grab { object: oid(12), hand: Some(hand) };
    let of_car = p.places().cell(oid(10)).expect("a cell");
    let all = [
        ("a step", old, &there, input(&mut a, &moves), false),
        ("a hand", its, &there, input(&mut a, &puts(5.1)), false),
        ("a hand that goes elsewhere", its, &there, input(&mut a, &puts(45.0)), true),
        ("a hand that takes what is right here", its, &BTreeSet::from([hand]), input(&mut a, &takes), true),
        ("an edit", of_car, &there, edit(&mut a, &tx(vec![paint])), true),
    ];
    for (what, place, there, e, wished) in all {
        let mut p = p.clone();
        p.set_others(Some(std::sync::Arc::new(OldPlace(place, there.clone()))));
        let is = apply(&mut p, &e);
        assert!(matches!(is, Outcome::Applied { .. }), "{what}: {is:?}");
        assert!(p.went_by_old(), "{what}: it tests nothing");
        assert_eq!(p.wants_newest().contains_key(&place), wished, "{what}: {:?}", p.wants_newest());
        assert!(wished || p.open().is_empty(), "{what}: {:?}", p.open());
    }
}

/// Somebody holds a thing that is a guess. That makes no guess of an edit or a grab elsewhere, but it does of one that may take it
/// out of their hand.
#[test]
fn a_held_guess_spoils_nothing_elsewhere() {
    let keys = TestKeys::new(1, 3);
    let (mut w, mut p) = two_of_three(&keys);
    let mut b = EntryBuilder::new(&keys, 1);
    let grab = |object: u128, hand: u128| Input::Grab { object: oid(object), hand: Some(oid(HANDS + hand)) };
    let (there, here) = both(&mut w, &mut p, &input(&mut b, &grab(22, 1)));
    assert!(matches!(there, Outcome::Applied { .. }) && here == there);
    p.mark_open([oid(22)], Frame(1));
    let cell = p.places().cell(oid(10)).expect("it lies in one");
    let mut a = EntryBuilder::new(&keys, 0);
    let make = Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![row(at(6.0, 6.0))] };
    let off = Op::SetRow { id: on(14), row: row(Active { on: 0, ..Active::default() }) };
    let seat = Op::Reparent { id: on(14), parent: on(11), index: None, keep_world: true };
    for e in [
        edit(&mut a, &tx(vec![make])),
        edit(&mut a, &tx(vec![off])),
        edit(&mut a, &tx(vec![seat])),
        input(&mut a, &grab(12, 0)),
    ] {
        let (there, here) = both(&mut w, &mut p, &e);
        assert!(matches!(there, Outcome::Applied { .. }) && here == there, "{there:?}, {here:?}");
        assert_eq!(p.open().things.keys().copied().collect::<Vec<_>>(), [oid(22)]);
        assert!(matches!(p.cell_hash(&cell), CellHash::Is(_)));
    }
    // The second car goes off, with what may be held on it.
    let off = Op::SetRow { id: on(20), row: row(Active { on: 0, ..Active::default() }) };
    let (there, here) = both(&mut w, &mut p, &edit(&mut a, &tx(vec![off])));
    assert!(matches!(there, Outcome::Refused { reason: Reason::Held { .. }, .. }) && here == there);
    assert!(p.open().things.contains_key(&oid(20)), "whether it is off is a guess");
    // Nor does it take a hold here to make one: whether there is one is a guess as well.
    let (mut w, mut p) = two_of_three(&keys);
    let mut b = EntryBuilder::new(&keys, 1);
    assert!(matches!(apply(&mut w, &input(&mut b, &grab(22, 1))), Outcome::Applied { .. }));
    p.mark_open([oid(22)], Frame(1));
    let folder = Op::SetRow { id: on(20), row: row(Folder::default()) };
    let (there, here) = both(&mut w, &mut p, &edit(&mut EntryBuilder::new(&keys, 0), &tx(vec![folder])));
    assert!(matches!((there, here), (Outcome::Refused { .. }, Outcome::Applied { .. })));
    assert!(p.open().things.contains_key(&oid(20)));
}

#[test]
fn a_part_judges_as_the_whole_world_does_or_not_at_all() {
    judges_alike(Range::None);
}

/// Where everybody has only a part, an edit never waits for somebody who has all that hangs below something: there may be
/// nobody. Whoever has the whole world refuses it too.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn where_everybody_has_a_part_no_edit_waits_for_a_whole_list() {
    judges_alike(Range::Everywhere);
}

/// Where each of them stands somewhere, what they do far away is refused, and nobody lets through what another refuses.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn where_everybody_stands_somewhere_all_refuse_alike() {
    judges_alike(Range::Near);
}

/// In the random worlds below: whether the domain has a range, and whether its members have signed where they are.
#[derive(Clone, Copy, PartialEq)]
enum Range {
    None,
    Everywhere,
    Near,
}

fn judges_alike(range: Range) {
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let keys = TestKeys::new(1, 3);
    let members = [0, 1, 2].map(|k| keys.key(k));
    let (mut applied, mut refused, mut too_far, mut none, mut guessed, mut opened, mut more) = (0, 0, 0, 0, 0, 0, 0);
    for round in 0..60 {
        let mut b = [0, 1, 2].map(|k| EntryBuilder::new(&keys, k));
        let mut w = world(6, &members);
        if range != Range::None {
            // Fixed things with a loose one each, which hangs beside the next car.
            for n in 0..3u128 {
                let (house, box_) = (oid(700 + 10 * n), oid(701 + 10 * n));
                w.create(house, None, members[0], GENESIS).expect("made");
                w.insert(house, at(40.0 * n as f64 + 6.0, 8.0)).expect("placed");
                w.insert(house, RigidBody { kind: body_kind::STATIC, ..RigidBody::default() }).expect("a body");
                w.create(box_, Some(house), members[0], GENESIS).expect("made");
                w.insert(box_, Transform::local([40.0, 0.0, 0.0])).expect("placed");
                w.insert(box_, RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
            }
            w.settle_apart_anew();
        }
        match range {
            Range::None => {}
            Range::Everywhere => give_range(&mut w),
            Range::Near => {
                let stand = members.map(|m| (m, at(next(240) as f64, 5.0).root_pos().expect("a root")));
                stand_at(&mut w, 1, &stand, Frame(1));
            }
        }
        // A hand is a root of its own and lies in the cell of the car beside it.
        let cars: Vec<u128> = (1..=6).filter(|_| next(2) == 0).map(|n| 10 * n).chain([10]).collect();
        let mut p = part(&w, &cars);
        let mut ids: Vec<ObjectId> = w.store().objects().collect();
        ids.push(oid(12_345));
        for step in 0..60 {
            let who = next(3) as usize;
            let any = |next: &mut dyn FnMut(u64) -> u64| ids[next(ids.len() as u64) as usize];
            let e = if next(4) == 0 {
                let (object, hand) =
                    (any(&mut next), oid(HANDS + if next(5) == 0 { u128::from(next(3)) } else { who as u128 }));
                let i = match next(4) {
                    0 | 1 => Input::Grab { object, hand: (next(4) > 0).then_some(hand) },
                    2 => Input::Release { object },
                    _ => Input::Push { object, impulse: [0.1, 0.0, 0.0], at: None },
                };
                input(&mut b[who], &i)
            } else {
                let mut ops = Vec::new();
                for new in 0..1 + next(2) as u32 {
                    let id = Target::Existing(any(&mut next));
                    let (x, z) = (next(240) as f64, next(10) as f64);
                    let op = match next(11) {
                        10 => {
                            let Target::Existing(x) = id else { continue };
                            let seen = |x: ObjectId| {
                                let all = w.copied_with(x, usize::MAX);
                                (all.len() as u32, pe_world::edit::copied_mark(&all), all)
                            };
                            let (size, of, taken) = seen(x);
                            ops.push(Op::Copy { source: id, new, parent: Target::Root, index: None, size, of });
                            // Something loose on it, on the copy of what it hangs on.
                            let on = |x: ObjectId| w.store().children(x).find(|c| !taken.contains(c));
                            let loose = taken.iter().zip(new..).find_map(|(x, n)| Some((n, on(*x)?)));
                            let Some((n, c)) = loose else { continue };
                            let (size, of, _) = seen(c);
                            let (source, parent, new) = (Target::Existing(c), Target::New(n), 100 * (new + 1));
                            Op::Copy { source, new, parent, index: None, size, of }
                        }
                        9 => Op::SetRow { id, row: row(Active { on: next(2) as u8, ..Active::default() }) },
                        0 | 1 => Op::SetRow { id, row: row(at(x, z)) },
                        2 => Op::SetRow { id, row: row(Transform::local([next(3) as f64, 0.0, 0.0])) },
                        3 => Op::SetRow { id, row: row(Protection { owner: members[who] }) },
                        4 => Op::Delete { id },
                        5 => Op::Undelete { id: any(&mut next) },
                        6 => Op::Create { new, parent: Target::Root, index: None, rows: vec![row(at(x, z))] },
                        7 => {
                            let parent = Target::Existing(any(&mut next));
                            Op::Create { new, parent, index: None, rows: vec![row(Transform::local([1.0, 0.0, 0.0]))] }
                        }
                        _ => {
                            let parent = Target::Existing(any(&mut next));
                            Op::Reparent { id, parent, index: None, keep_world: next(2) == 0 }
                        }
                    };
                    ops.push(op);
                }
                let mut t = tx(ops);
                if next(5) == 0 {
                    t.preconditions.push(match next(2) {
                        0 => Precondition::Exists(any(&mut next)),
                        _ => Precondition::Absent(any(&mut next)),
                    });
                }
                edit(&mut b[who], &t)
            };
            let what = format!("round {round}, step {step}: {:?}", Transaction::decode(&e.entry.payload));
            let before = p.clone();
            let (whole, here) = (apply(&mut w, &e), apply(&mut p, &e));
            // As at a frame's end.
            p.follow_open();
            if let Outcome::Applied { created, .. } = &whole {
                ids.extend(created);
            }
            match &here {
                Outcome::NotHere { needs } => {
                    assert!(!needs.is_empty(), "{what}");
                    let list = |n: &Needs| matches!(n, Needs::ChildrenOf(x) if before.store().exists(*x));
                    assert!(
                        range == Range::None || e.entry.class != Class::Edit || !needs.iter().any(list),
                        "{what}: {needs:?}"
                    );
                    assert!(p.store().objects().all(|x| p.same_object(&before, x)), "{what}: it changed something");
                    none += 1;
                }
                // Each names what it has, and to the other something else may have come first.
                Outcome::Refused { reason: Reason::TooFar { .. }, .. } if matches!(whole, Outcome::Refused { .. }) => {
                    too_far += 1
                }
                // Then it rested on a guess, and so all it names here is one.
                _ if here != whole => {
                    assert!(!before.open().is_empty(), "{what}: {here:?} here, {whole:?} there");
                    let named = p.may_change(&e);
                    assert!(named.iter().all(|x| p.open().things.contains_key(x)), "{what}: {named:?} {:?}", p.open());
                    guessed += 1;
                }
                Outcome::Applied { .. } => applied += 1,
                Outcome::Refused { reason: Reason::MoreBelow, .. } => more += 1,
                _ => refused += 1,
            }
            opened = opened.max(p.open().things.len());
            differences_are_open(&p, &w, &ids, &what);
        }
    }
    println!("{applied} applied, {refused} refused, {none} without a verdict, {guessed} guessed wrong; {opened} open");
    println!("{more} refused for what may be below, {too_far} as too far");
    let all = match range {
        Range::None => [(applied, 100), (refused, 100), (none, 300), (guessed, 20)],
        Range::Everywhere => [(applied, 100), (refused, 100), (none, 100), (more, 20)],
        Range::Near => [(applied, 50), (refused, 50), (none, 20), (too_far, 100)],
    };
    assert!(range != Range::None || more == 0);
    assert!((range == Range::Near) == (too_far > 0));
    assert!(all.iter().all(|(n, least)| n > least), "all came up: {all:?}");
}

/// A member's pushes add up to the same wherever they were judged: a push far away counts here too.
#[test]
fn a_push_at_something_missing_is_spent() {
    let keys = TestKeys::new(1, 1);
    let push = |id: u128, x: f32| Input::Push { object: oid(id), impulse: [x, 0.0, 0.0], at: None };
    let mut w = world(2, &[keys.key(0)]);
    let mut p = part(&w, &[10]);
    let mut a = EntryBuilder::new(&keys, 0);
    let far = input(&mut a, &push(20, 1.5));
    assert!(matches!(apply(&mut w, &far), Outcome::Applied { .. }));
    assert!(matches!(apply(&mut p, &far), Outcome::NotHere { .. }));
    let near = input(&mut a, &push(10, 1.0));
    let (there, here) = (apply(&mut w, &near), apply(&mut p, &near));
    assert!(matches!(there, Outcome::Refused { .. }), "over the budget: {there:?}");
    assert_eq!(here, there);
    let less = input(&mut a, &push(10, 0.5));
    assert!(matches!(apply(&mut p, &less), Outcome::Applied { .. }));
}

/// Where members arrive is known only with that place here; without it a member is recorded, and the body is elsewhere. What
/// marks the place is in every part, or nobody could say that there is none.
#[test]
fn a_member_arrives_only_where_the_place_is_here() {
    let keys = TestKeys::new(1, 5);
    let line = pe_core::LineId(pe_core::Hash([7; 32]));
    let mut w = world(3, &[keys.key(0), keys.key(1)]);
    let pos = |x: f64, y: f64, z: f64| Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range");
    let called = Name { text: BlobRef::of(ARRIVAL.as_bytes()) };
    let make = |w: &mut World, id: u128, p: Pos| {
        w.create(oid(id), None, keys.key(0), GENESIS).expect("made");
        w.insert(oid(id), Transform::at(p)).expect("placed");
    };
    let mark = 600;
    make(&mut w, mark, pos(45.0, 0.0, 8.0));
    w.insert(oid(mark), called).expect("named");
    // One hand takes the first slot, and one far above the second takes none.
    for (id, p) in [(601, pos(45.0, 1.2, 8.3)), (602, pos(45.6, 9.0, 8.3))] {
        make(&mut w, id, p);
        w.insert(oid(id), Hand { owner: keys.key(1), ..Hand::default() }).expect("a hand");
    }
    let second = pos(45.6, 0.0, 8.0);
    assert_eq!((w.join_spawn(), w.arrival_spot()), (second, Some(second)));
    let (near, far) = (part(&w, &[20]), part(&w, &[10]));
    assert_eq!((near.arrival_spot(), far.arrival_spot()), (Some(second), None));
    assert!(near.same_object(&w, oid(mark)) && far.same_object(&w, oid(mark)));

    let who = keys.key(2);
    for (mut m, there) in [(w.clone(), true), (near.clone(), true), (far.clone(), false)] {
        let mut gov = m.gov_for(who, None).clone();
        gov.set_rights(who, perm::EDIT, Frame(1));
        let done = m.arrive(line, who, Some(gov), Frame(1)).expect("a member");
        assert_eq!((done.hands.is_some(), done.spawn_failed), (there, None));
        assert!(m.permits(who, perm::EDIT));
        let hand = ObjectId::hand(line, who, 0, Frame(1));
        assert_eq!(m.store().world_transform(hand).map(|t| t.pos), there.then(|| pos(45.35, 1.2, 8.3)));
        // Once more: the same body, or still elsewhere.
        let again = m.arrive(line, who, None, Frame(2)).expect("a member");
        assert_eq!(again.hands, done.hands);
    }
    // A hand that is a guess may take it or not, and so may anything be there while its cell is one.
    let mut unsure = near.clone();
    unsure.mark_open([oid(601)], Frame(1));
    assert_eq!(unsure.arrival_spot(), None);

    // Something that isn't here becomes the place, by its lower id.
    let name = tx(vec![Op::SetRow { id: Target::Existing(oid(30)), row: row(called) }]);
    let e = edit(
        &mut EntryBuilder::new(&keys, 0),
        &Transaction { blobs: vec![called.text], inline: vec![ARRIVAL.as_bytes().to_vec()], ..name },
    );
    let (mut w2, mut near2) = (w.clone(), near.clone());
    assert!(matches!(apply(&mut w2, &e), Outcome::Applied { .. }));
    assert!(matches!(apply(&mut near2, &e), Outcome::NotHere { .. }));
    assert_ne!(w2.arrival_spot(), Some(second));
    assert_eq!((near2.arrival_spot(), near2.open().arrivals), (None, Some(Frame(1))));
    let told = near2.arrivals_from(&w2);
    assert!(told.contains(&oid(30)));
    near2.put_in(&w2, &told).expect("put in");
    assert!(near2.open().arrivals.is_none() && near2.same_object(&w2, oid(30)));
    assert_eq!(near2.arrival_spot(), None, "it's another place now, which isn't here");

    // With a body it moves by itself: without its place it's a guess, from the start or once that goes.
    w.insert(oid(mark), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
    let (mut near, far) = (part(&w, &[20]), part(&w, &[10]));
    assert!(far.open().things.contains_key(&oid(mark)) && !near.open().things.contains_key(&oid(mark)));
    assert_eq!(near.arrival_spot(), Some(second));
    let went = near.unload([oid(20), oid(mark)]).expect("taken");
    assert!(went.contains(&oid(20)) && !went.contains(&oid(mark)));
    assert!(near.open().things.contains_key(&oid(mark)) && near.arrival_spot().is_none());
}

/// The hash of the cell that the first car lies in, had that never been there: a hand is in it too.
fn without_the_car(w: &World, cell: &CellKey) -> CellHash {
    let mut w = w.clone();
    w.unload(w.units([oid(10)])).expect("taken");
    w.cell_hash(cell)
}

/// The mark of a removed thing lies in the cell where that was, so whoever has the cell can say that it's gone, and nobody else.
#[test]
fn a_mark_comes_and_goes_with_its_cell() {
    let keys = TestKeys::new(1, 1);
    let mut w = world(3, &[keys.key(0)]);
    let first = w.places().cell(oid(10)).expect("it lies in one");
    let empty = without_the_car(&w, &first);
    let mut p = part(&w, &[10, 20]);
    let mut a = EntryBuilder::new(&keys, 0);
    let away = edit(&mut a, &tx(vec![Op::Delete { id: Target::Existing(oid(10)) }]));
    for m in [&mut w, &mut p] {
        assert!(matches!(apply(m, &away), Outcome::Applied { .. }));
        assert!(matches!(m.find(oid(10)), Found::Gone { .. }) && matches!(m.find(oid(12)), Found::Gone { .. }));
    }
    assert!(matches!(p.cell_hash(&first), CellHash::Is(_)), "a cell with a mark isn't empty");
    assert_eq!(p.cell_hash(&first), w.cell_hash(&first));
    let far = part(&w, &[20]);
    assert_eq!(far.find(oid(10)), Found::NotHere, "never gone, for one who doesn't have that cell");

    let up = |c: CellKey| CellKey { level: SITE, c: c.c.map(|v| v >> (SITE - c.level)) };
    let marks = p.gone_in(&[(up(first), true)]);
    assert_eq!(marks.iter().map(|x| x.to_u128()).collect::<Vec<_>>(), [10, 11, 12, 13, 14]);
    let before = p.clone();
    assert_eq!(p.unload(marks.iter().copied()).expect("taken"), marks);
    assert_eq!((p.find(oid(10)), p.cell_hash(&first)), (Found::NotHere, empty));
    let (records, blobs) = w.records_of(marks.iter().copied());
    let (records, blobs): (Vec<&[u8]>, Vec<&[u8]>) =
        (records.iter().map(|r| &r[..]).collect(), blobs.iter().map(|b| &b[..]).collect());
    let told = p.from_records(Frame(1), &records, &blobs).expect("records");
    p.put_in(&told, &marks).expect("put in");
    assert_eq!(p.root_hash(pe_seams::DomainId(0)), before.root_hash(pe_seams::DomainId(0)));
}

/// A delete can be taken back for a minute. Until half an hour after it a trace says that the thing went, and nothing else: to an
/// edit it's unknown. That of what hung on it lasts half a minute. In a world that goes by id nothing is left after the minute.
#[test]
fn a_mark_leaves_a_trace_for_half_an_hour() {
    let keys = TestKeys::new(1, 1);
    let mut w = world(2, &[keys.key(0)]);
    let first = w.places().cell(oid(10)).expect("it lies in one");
    let empty = without_the_car(&w, &first);
    let mut p = part(&w, &[10]);
    let early = p.clone();
    let mut by_id = w.clone();
    by_id.go_by_cell(false);
    let mut a = EntryBuilder::new(&keys, 0);
    let away = edit(&mut a, &tx(vec![Op::Delete { id: Target::Existing(oid(10)) }]));
    let back = edit(&mut a, &tx(vec![Op::Undelete { id: oid(10) }]));
    let onto = Op::Create { new: 0, parent: Target::Existing(oid(12)), index: None, rows: vec![] };
    let onto = edit(&mut a, &tx(vec![onto]));
    let unknown = |x| Outcome::Refused { op: Some(0), reason: Reason::Unknown(oid(x)) };
    for m in [&mut w, &mut p, &mut by_id] {
        assert!(matches!(apply(m, &away), Outcome::Applied { .. }));
    }
    let minute = w.tombstone(oid(10)).expect("a mark").expires.0;
    for m in [&mut w, &mut p, &mut by_id] {
        m.end_frame(Frame(minute - 1));
        assert!(matches!(apply(&mut m.clone(), &back), Outcome::Applied { .. }), "still within the minute");
        m.end_frame(Frame(minute));
        assert!(m.tombstone(oid(10)).is_none());
        assert_eq!((apply(m, &back), apply(m, &onto)), (unknown(10), unknown(12)));
    }
    assert_eq!(by_id.find(oid(10)), Found::Never);
    for m in [&w, &p] {
        assert_eq!((m.find(oid(10)), m.find(oid(14))), (Found::Gone { by: away.id() }, Found::Gone { by: away.id() }));
    }
    assert!(matches!(p.cell_hash(&first), CellHash::Is(_)) && p.cell_hash(&first) == w.cell_hash(&first));
    let d = pe_seams::DomainId(0);
    assert_eq!(w.root_hash(d), w.root_hash_anew(d));
    // It comes and goes with its cell, as a mark does.
    let up = CellKey { level: SITE, c: first.c.map(|v| v >> (SITE - first.level)) };
    let marks = p.gone_in(&[(up, true)]);
    assert_eq!(marks.len(), 5);
    let before = p.root_hash(d);
    assert_eq!(p.unload(marks.iter().copied()).expect("taken"), marks);
    assert_eq!((p.find(oid(10)), p.cell_hash(&first)), (Found::NotHere, empty));
    let (records, blobs) = w.records_of(marks.iter().copied());
    let (records, blobs): (Vec<&[u8]>, Vec<&[u8]>) =
        (records.iter().map(|r| &r[..]).collect(), blobs.iter().map(|b| &b[..]).collect());
    let told = p.from_records(Frame(1), &records, &blobs).expect("records");
    p.put_in(&told, &marks).expect("put in");
    assert_eq!(p.root_hash(d), before);
    // The half minute, for what hung on something that went along.
    let ends = minute + (minute - 1) / 2;
    for m in [&mut w, &mut p] {
        m.end_frame(Frame(ends - 1));
        assert!(matches!(m.find(oid(14)), Found::Gone { .. }));
        m.end_frame(Frame(ends));
        assert!(!matches!(m.find(oid(14)), Found::Gone { .. }));
    }
    assert_eq!(p.cell_hash(&first), w.cell_hash(&first));
    // Whoever lacked all of it until now takes out what hung on it too, though that has no mark any more.
    assert_eq!(w.gone_in(&[(up, true)]), [oid(10)].into());
    let below = early.below_gone(&w, &w.gone_in(&[(up, true)]));
    assert_eq!(below, [10, 11, 12, 13, 14].map(|x| (oid(x), oid(10))).into());
    // And it knows then that they went, though nobody else could say so.
    let mut late = early.clone();
    late.put_in(&w, &below.keys().copied().collect()).expect("put in");
    assert_eq!(late.find(oid(14)), Found::NotHere);
    late.went_along(&below, &w);
    assert_eq!((late.find(oid(14)), late.cell_hash(&first)), (Found::Gone { by: away.id() }, w.cell_hash(&first)));
    let back: BTreeSet<ObjectId> = [10, 11, 12, 13, 14].map(oid).into();
    late.put_in(&early, &back).expect("put in");
    let mut without = early.clone();
    assert_eq!(without.unload(back.iter().copied()).expect("taken"), back);
    late.put_in(&without, &back).expect("taken out");
    assert_eq!(late.find(oid(14)), Found::NotHere, "that ends once it has come again");
    // What it hung on: half an hour from the delete.
    let ends = 1 + (minute - 1) * 30;
    for m in [&mut w, &mut p] {
        m.end_frame(Frame(ends - 1));
        assert!(matches!(m.find(oid(10)), Found::Gone { .. }));
        m.end_frame(Frame(ends));
        assert_eq!(m.cell_hash(&first), empty);
    }
    assert_eq!((w.find(oid(10)), p.find(oid(10))), (Found::Never, Found::NotHere));
    assert_eq!(w.root_hash(d), w.root_hash_anew(d));
}

/// Where an admin takes away everything of one player's and there's no room for the marks, their traces are left at least.
#[test]
fn a_clear_past_the_limit_leaves_traces() {
    let keys = TestKeys::new(1, 2);
    let mut w = world(1, &[keys.key(0), keys.key(1)]);
    w.set_member(keys.key(0), perm::ADMIN);
    w.create(oid(800), None, keys.key(1), GENESIS).expect("made");
    w.insert(oid(800), at(3.0, 3.0)).expect("placed");
    let mut by_id = w.clone();
    by_id.go_by_cell(false);
    pe_world::test_util::set_record_limit(40);
    let mut a = EntryBuilder::new(&keys, 0);
    let clear = input(&mut a, &Input::Clear { maker: keys.key(1) });
    let back = edit(&mut a, &tx(vec![Op::Undelete { id: oid(800) }]));
    for (m, find) in [(&mut w, Found::Gone { by: clear.id() }), (&mut by_id, Found::Never)] {
        assert!(matches!(apply(m, &clear), Outcome::Applied { .. }));
        assert_eq!((m.find(oid(800)), m.tombstone(oid(800))), (find, None));
        assert_eq!(apply(m, &back), Outcome::Refused { op: Some(0), reason: Reason::Unknown(oid(800)) });
    }
}

/// An undelete brings everything back that went with it. Where some of that lay in cells that aren't here, it has no verdict,
/// and the cells it may have filled again are a guess.
#[test]
fn an_undelete_needs_all_that_went() {
    let keys = TestKeys::new(1, 1);
    let mut w = world(3, &[keys.key(0)]);
    w.create(oid(500), None, keys.key(0), GENESIS).expect("made");
    w.insert(oid(500), at(5.0, 5.0)).expect("placed");
    let mut a = EntryBuilder::new(&keys, 0);
    let under = |x: u128| {
        let (id, parent) = (Target::Existing(oid(x)), Target::Existing(oid(500)));
        Op::Reparent { id, parent, index: None, keep_world: true }
    };
    let into = edit(&mut a, &tx(vec![under(10), under(20)]));
    assert!(matches!(apply(&mut w, &into), Outcome::Applied { .. }));
    let first = w.places().cell(oid(10)).expect("it lies in one");
    let mut p = part(&w, &[10]);
    let before = w.clone();
    assert!(matches!(
        apply(&mut w, &edit(&mut a, &tx(vec![Op::Delete { id: Target::Existing(oid(500)) }]))),
        Outcome::Applied { .. }
    ));
    let here: BTreeSet<ObjectId> = [500, 10, 11, 12, 13, 14].map(oid).into();
    p.put_in(&w, &here).expect("put in");
    let (mut w2, mut p2) = (w.clone(), p.clone());
    let back = edit(&mut a, &tx(vec![Op::Undelete { id: oid(500) }]));
    assert!(matches!(apply(&mut w, &back), Outcome::Applied { .. }));
    assert!(w.store().exists(oid(20)));
    assert_eq!(apply(&mut p, &back), Outcome::NotHere { needs: vec![Needs::ChildrenOf(oid(500))] });
    assert_eq!(p.cell_hash(&first), CellHash::Open(Frame(1)));
    // One who has the other car alone sees only that its mark hangs below something that isn't here.
    let up = |c: CellKey| CellKey { level: SITE, c: c.c.map(|v| v >> (SITE - c.level)) };
    let mut q = part(&before, &[10, 20]);
    q.unload(before.units([oid(10)])).expect("taken");
    let mut here = q.here().clone();
    here.forget(up(first), true);
    q.set_here(here);
    let theirs: BTreeSet<ObjectId> = [20, 21, 22, 23, 24].map(oid).into();
    q.put_in(&w2, &theirs).expect("put in");
    let _ = q.unload([oid(500)]).expect("taken");
    let lies = w2.went_from(oid(20)).expect("it lay in one");
    assert_eq!((q.find(oid(500)), q.cell_hash(&lies)), (Found::NotHere, w2.cell_hash(&lies)));
    assert!(matches!(apply(&mut q, &back), Outcome::NotHere { .. }));
    assert_eq!(q.cell_hash(&lies), CellHash::Open(Frame(1)));
    // All that went with the car is here.
    let car = edit(&mut a, &tx(vec![Op::Undelete { id: oid(10) }]));
    let (whole, here) = (apply(&mut w2, &car), apply(&mut p2, &car));
    assert!(matches!(whole, Outcome::Applied { .. }));
    assert_eq!(here, whole);
    assert!((10..15).all(|x| p2.same_object(&w2, oid(x))) && p2.cell_hash(&first) == w2.cell_hash(&first));
    // And after it the rest comes back wherever all cells are, though the car is no longer among them.
    let mut all = part(&before, &[10, 20]);
    let town: BTreeSet<ObjectId> = (10..15).chain(20..25).chain([500]).map(oid).collect();
    all.put_in(&w2, &town).expect("put in");
    let both = [apply(&mut w2, &back), apply(&mut all, &back)];
    assert!(matches!(both[0], Outcome::Applied { .. }) && both[0] == both[1], "{both:?}");
}

/// What stood still goes on at a later frame as if no time had gone by: whatever its rows say of a frame says it of one that
/// much later. What an admin took away meanwhile goes first, and leaves its mark as of now.
#[test]
fn what_stood_still_goes_on_later() {
    let keys = TestKeys::new(1, 2);
    let (admin, sam) = (keys.key(0), keys.key(1));
    let mut w = world(2, &[admin, sam]);
    w.set_member(admin, perm::EDITOR | perm::ADMIN);
    w.create(oid(15), None, sam, GENESIS).expect("made");
    w.insert(oid(15), at(6.0, 6.0)).expect("placed");
    // A thing of its own: what only groups others may have more elsewhere, and stays.
    w.insert(oid(15), RigidBody::default()).expect("a body");
    let song = Playback { position: 0, anchor: 0, duration: 9_000_000, period: 0, playing: 1, _pad: 0 };
    w.insert(oid(13), song).expect("a song");
    w.cooldown_for_test(sam, oid(12), Frame(50));
    let mut a = EntryBuilder::new(&keys, 0);
    let coin = edit(&mut a, &tx(vec![Op::Delete { id: Target::Existing(oid(14)) }]));
    assert!(matches!(apply(&mut w, &coin), Outcome::Applied { .. }));
    w.set_frame(Frame(10));
    let stood = part(&w, &[10]);
    let ids: BTreeSet<ObjectId> = (10..=15).map(oid).collect();

    let clear = Input::Clear { maker: sam };
    let clear = a.next(Class::Input, Frame(5_000), Bytes::from(clear.encode()));
    w.set_frame(Frame(5_000));
    assert!(matches!(w.apply_input(Frame(5_000), &clear).0, Outcome::Applied { .. }));
    assert!(!w.store().exists(oid(15)), "{:?}", w.cleared());
    w.set_frame(Frame(9_010));
    let woken = w.woken(&stood, &ids, stood.here().clone(), Frame(9_010), &[]).expect("the same registry");
    let n = &woken.world;
    assert_eq!((n.frame(), n.here()), (Frame(9_010), stood.here()));
    assert_eq!(n.cooldown(sam, oid(12)), Some(Frame(9_050)));
    let anchor = |w: &World| w.store().get::<Playback>(oid(13)).expect("a song").anchor;
    assert_eq!(anchor(n), anchor(&stood) + 9_000);
    let [then, now] = [&stood, n].map(|w| w.tombstone(oid(14)).expect("a mark").clone());
    assert_eq!((now.frame.0, now.expires.0), (then.frame.0 + 9_000, then.expires.0 + 9_000));
    assert_eq!((now.cell, &now.rows), (then.cell, &then.rows));
    assert_eq!(woken.went, [oid(15)].into());
    assert!(matches!(n.find(oid(15)), Found::Gone { .. }) && woken.ids == ids);
    assert_eq!(n.tombstone(oid(15)).expect("a mark").frame, Frame(9_010));
    assert!((10..14).all(|x| n.same_object(&stood, oid(x)) || [12, 13].contains(&x)), "all the rest is as it was");
}

/// The trace that a mark leaves until half an hour after the delete lasts as much longer as the place stood still.
#[test]
fn a_trace_lasts_longer_where_time_stood_still() {
    let keys = TestKeys::new(1, 1);
    let mut w = world(1, &[keys.key(0)]);
    let coin = edit(&mut EntryBuilder::new(&keys, 0), &tx(vec![Op::Delete { id: Target::Existing(oid(14)) }]));
    assert!(matches!(apply(&mut w, &coin), Outcome::Applied { .. }));
    let mark = w.tombstone(oid(14)).expect("a mark").clone();
    let (gone, ends) = (mark.expires.0 + 1, mark.frame.0 + (mark.expires.0 - mark.frame.0) * 30);
    w.end_frame(Frame(gone));
    w.set_frame(Frame(gone));
    assert!(w.tombstone(oid(14)).is_none() && w.find(oid(14)) == Found::Gone { by: coin.id() });
    let stood = part(&w, &[10]);
    let ids = (10..=14).map(oid).collect();
    let woken = w.woken(&stood, &ids, stood.here().clone(), Frame(gone + 9_000), &[]).expect("the same registry");
    let mut n = woken.world;
    assert!(woken.ids == ids && n.tombstone(oid(14)).is_none());
    n.end_frame(Frame(ends + 8_999));
    assert_eq!(n.find(oid(14)), Found::Gone { by: coin.id() });
    n.end_frame(Frame(ends + 9_000));
    assert_eq!(n.find(oid(14)), Found::NotHere);
}

/// How many marks there may be goes by the cell, so whoever has it refuses the same deletes as everybody. Red with a limit over
/// all of them: the part, which lacks the first car's, lets the second car go, and the whole world doesn't.
#[test]
fn the_limit_of_marks_goes_by_cell() {
    let keys = TestKeys::new(1, 1);
    let mut w = world(3, &[keys.key(0)]);
    w.create(oid(700), None, keys.key(0), GENESIS).expect("made");
    w.insert(oid(700), at(45.5, 5.0)).expect("placed");
    w.insert(oid(700), RigidBody::default()).expect("a body");
    let shape = Collider { kind: shape_kind::BOX, size: [0.4; 3], ..Collider::default() };
    w.insert(oid(700), shape).expect("a shape");
    assert_eq!(w.places().cell(oid(700)), w.places().cell(oid(20)), "in one cell with the second car");
    let mut p = part(&w, &[20]);
    let mut a = EntryBuilder::new(&keys, 0);
    let mut away = |x: u128| edit(&mut a, &tx(vec![Op::Delete { id: Target::Existing(oid(x)) }]));
    assert!(matches!(apply(&mut w, &away(10)), Outcome::Applied { .. }));
    pe_world::test_util::set_record_limit(pe_world::tree::tombstones_record_len(&w) + 4);
    let (second, third) = (away(20), away(700));
    for m in [&mut w, &mut p] {
        assert!(matches!(apply(m, &second), Outcome::Applied { .. }), "its cell has none yet");
        let done = apply(m, &third);
        assert!(
            matches!(done, Outcome::Refused { reason: Reason::TooLarge { .. }, .. }),
            "all of it {}: {done:?}",
            m.here().is_all()
        );
    }
}

/// What is open is never signed, wherever it goes, and a cell that isn't here is never called empty.
#[test]
fn an_open_thing_opens_every_cell_it_has_been_in() {
    let keys = TestKeys::new(1, 1);
    let mut w = world(3, &[keys.key(0)]);
    let cell = |w: &World, x: u128| w.places().cell(oid(x)).expect("it lies in one");
    let (first, second, third) = (cell(&w, 10), cell(&w, 20), cell(&w, 30));
    let mut p = part(&w, &[10, 20]);
    assert_eq!(p.cell_hash(&third), CellHash::NotHere);
    for c in [first, second] {
        assert_eq!(p.cell_hash(&c), w.cell_hash(&c), "the whole world's hash");
        assert!(matches!(p.cell_hash(&c), CellHash::Is(_)));
    }
    let nothing = CellKey { c: [first.c[0], first.c[1] + 7, first.c[2]], ..first };
    assert_eq!((w.cell_hash(&nothing), p.cell_hash(&nothing)), (CellHash::Empty, CellHash::NotHere));
    let kept = p.clone();
    p.mark_open([oid(10)], Frame(5));
    assert_eq!(p.cell_hash(&first), CellHash::Open(Frame(5)));
    assert_eq!(p.cell_hash(&second), w.cell_hash(&second));
    // It goes next door: both are open.
    p.insert(oid(10), at(45.0, 9.0)).expect("moved");
    p.follow_open();
    assert_eq!((p.cell_hash(&first), p.cell_hash(&second)), (CellHash::Open(Frame(5)), CellHash::Open(Frame(5))));
    // Taken out and put into another world, it's still a guess.
    let mut other = w.clone();
    other.put_in(&p, &p.units([oid(10)])).expect("put in");
    assert_eq!(other.cell_hash(&second), CellHash::Open(Frame(5)));
    assert_eq!(kept.cell_hash(&first), w.cell_hash(&first), "a state from before it is as it was");
    w.mark_open([], Frame(1));
    assert!(w.open().is_empty());
}

/// A search over all rows of a kind finds fewer in a part, and no read notes that. So each in the code that judges or steps says
/// why a part may use it, in a comment above it that begins "In a part:".
#[test]
fn every_search_over_all_rows_says_why_a_part_may_use_it() {
    // The hash tree, saving, the part itself and the checks of what is kept have all rows of whatever world they are given.
    let about_all = ["tree.rs", "savelog.rs", "part.rs", "follow.rs", "places.rs", "import.rs", "test_util.rs"];
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files: Vec<_> = std::fs::read_dir(&src).expect("the sources").map(|f| f.expect("a file").path()).collect();
    for of in ["preset", "tree", "savelog", "components"] {
        files.extend(std::fs::read_dir(src.join(of)).expect("a folder").map(|f| f.expect("a file").path()));
    }
    let (mut found, mut silent) = (0, Vec::new());
    for path in files.iter().filter(|p| p.extension().is_some_and(|e| e == "rs")) {
        if about_all.iter().any(|n| path.file_name().is_some_and(|f| f == *n)) {
            continue;
        }
        let text = std::fs::read_to_string(path).expect("text");
        let lines: Vec<&str> = text.lines().take_while(|l| !l.starts_with("#[cfg(test)]")).collect();
        for (n, line) in lines.iter().enumerate().filter(|(_, l)| !l.trim_start().starts_with("//")) {
            // The tables whose rows name an object have those of what is here, as the components do.
            let tables = ["claims", "cooldowns", "grounds", "tombstones"];
            let ways = [".iter()", ".keys()", ".values()", ".with(", ".traces()"];
            let of_table = |t: &&str| ways.iter().any(|w| line.contains(&format!(".{t}{w}")));
            let over_all = [".iter::<", "store.count(ids", "store.objects()", ".rows_after(", "store.rows("];
            if !over_all.iter().any(|w| line.contains(w)) && !tables.iter().any(of_table) {
                continue;
            }
            found += 1;
            if !lines[n.saturating_sub(4)..n].iter().any(|l| l.contains("// In a part:")) {
                silent.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
            }
        }
    }
    assert!(found > 70, "it finds them: {found}");
    assert!(silent.is_empty(), "these don't say it:\n{}", silent.join("\n"));
}

/// A thing that was carried away is brought back (7.8c). Whoever has only the place to which it comes doesn't have it, and still brings it;
/// whoever has neither place has a verdict on the call too. Red with a missing one counted as a miss: then nobody but the whole world
/// has a verdict, and it never comes back.
#[test]
fn what_is_brought_back_need_not_be_here() {
    let keys = TestKeys::new(1, 1);
    let mut w = world(3, &[keys.key(0)]);
    // An object's id is a hash, far above any number.
    let id = oid((1 << 100) + 950);
    w.set_member(keys.key(0), perm::ADMIN);
    w.create(id, None, keys.key(0), GENESIS).expect("made");
    w.insert(id, at(6.0, 6.0)).expect("placed");
    let (mut there, mut neither) = (part(&w, &[20]), part(&w, &[30]));
    assert_eq!((there.find(id), neither.find(id)), (Found::NotHere, Found::NotHere));
    let mut a = EntryBuilder::new(&keys, 0);
    let (parent, creator) = (Target::Root, keys.key(0));
    let bring = Op::Bring { id, parent, index: None, creator, made: 7, rows: vec![row(at(46.0, 6.0))] };
    let e = edit(&mut a, &tx(vec![bring]));
    let calls = pe_world::called::Calls { by: e.id(), cells: vec![], ids: vec![id] };
    let calls = input(&mut a, &Input::Calls(calls));
    for p in [&mut w, &mut there] {
        for e in [&e, &calls] {
            let out = apply(p, e);
            assert!(matches!(out, Outcome::Applied { .. }), "{out:?}");
        }
        assert_eq!((p.store().node(id).made, p.find(id)), (7, Found::Here));
        assert_eq!(p.store().world_transform(id).map(|t| (t.pos - Pos::ORIGIN).0[0]), Some(46.0));
    }
    let out = apply(&mut neither, &calls);
    assert!(matches!(out, Outcome::Applied { .. }), "{out:?}");
}

/// Nobody can put something back with the id of a player's hand or body, or right under a body: whoever has them there, whoever has
/// not, and before that player has come all say the same. An ordinary thing still comes back. Red where only what is here tells what an
/// id is.
#[test]
fn nothing_is_put_back_as_a_players_hand_or_body() {
    let keys = TestKeys::new(1, 1);
    let mut w = world(3, &[keys.key(0)]);
    w.set_member(keys.key(0), perm::ADMIN);
    let (line, ann) = (LineId::origin(), MemberKey([9; 32]));
    let hands = [0, 1].map(|side| ObjectId::hand(line, ann, side, Frame(40)));
    let [body, shape] = [0, 1].map(|part| ObjectId::body(line, ann, part, Frame(40)));
    let there = {
        // As if she had come: their own rows don't matter here, only that the objects are there.
        let mut w = w.clone();
        for x in [body, shape, hands[0], hands[1]] {
            w.create(x, (x != body).then_some(body), ann, GENESIS).expect("made");
            w.insert(x, at(6.0, 6.0)).expect("placed");
        }
        w
    };
    let mut b = EntryBuilder::new(&keys, 0);
    let mut bring = |id: ObjectId, parent: Target| {
        let rows = vec![row(at(46.0, 6.0))];
        edit(&mut b, &tx(vec![Op::Bring { id, parent, index: None, creator: ann, made: 7, rows }]))
    };
    let plain = oid((1 << 100) + 950);
    let refused = [body, shape, hands[0], hands[1]].map(|x| (x, Target::Root)).into_iter();
    for (id, parent) in refused.chain([(plain, Target::Existing(body))]) {
        let e = bring(id, parent);
        let said = [there.clone(), part(&there, &[20]), part(&there, &[30]), w.clone()].map(|mut p| apply(&mut p, &e));
        assert!(matches!(said[0], Outcome::Refused { .. }), "{id:?}: {said:?}");
        assert!(said.iter().all(|s| *s == said[0]), "{id:?}: {said:?}");
    }
    let e = bring(plain, Target::Root);
    assert!(matches!(apply(&mut w, &e), Outcome::Applied { .. }));
}

/// The ids of what an edit will make can be worked out before. Somebody put things with those ids elsewhere, so some have them, some have
/// nothing of the kind, and some a tombstone. All take the edit alike, and what it makes is there once. What hung on the false one stays,
/// by itself. The same for a copy. Red with a taken id refused.
#[test]
fn whoever_makes_an_id_gets_it() {
    let keys = TestKeys::new(1, 2);
    let w = world(3, &[keys.key(0)]);
    let (mut a, bob) = (EntryBuilder::new(&keys, 0), MemberKey([9; 32]));
    let create = makes(0, Target::Root, at(6.0, 6.0), vec![]);
    let all = w.copied_with(oid(10), 100);
    let (size, of) = (all.len() as u32, pe_world::edit::copied_mark(&all));
    let copy = Op::Copy { source: Target::Existing(oid(10)), new: 0, parent: Target::Root, index: None, size, of };
    assert!(size > 1);
    for (op, k) in [(create, 0), (copy.clone(), 0), (copy, size - 1)] {
        let e = edit(&mut a, &tx(vec![op.clone()]));
        let id = ObjectId::created(e.entry.line, e.entry.author, e.entry.chain, e.entry.seq, k);
        let mut there = w.clone();
        for (x, parent, t) in [(id, None, at(86.0, 6.0)), (oid(700), Some(id), Transform::local([0.0, 1.0, 0.0]))] {
            there.create(x, parent, bob, GENESIS).expect("made");
            there.insert(x, t).expect("placed");
        }
        let mut gone = there.clone();
        let delete = edit(&mut EntryBuilder::new(&keys, 1), &tx(vec![Op::Delete { id: Target::Existing(id) }]));
        gone.set_member(keys.key(1), perm::ADMIN | perm::EDITOR);
        assert!(matches!(apply(&mut gone, &delete), Outcome::Applied { .. }));
        assert!(gone.tombstone(id).is_some());

        let mut right = w.clone();
        let (said, did) = right.apply_edit(Frame(1), &e);
        assert!(matches!(said, Outcome::Applied { .. }) && did.pushed_out.is_empty(), "{op:?}: {said:?}");
        let lay = there.store().world_transform(oid(700));
        for (mut p, had) in [(there.clone(), true), (gone.clone(), true), (part(&there, &[10]), false)] {
            let (said_here, did) = p.apply_edit(Frame(1), &e);
            assert_eq!(said_here, said, "{op:?}");
            assert_eq!(did.pushed_out, if had { vec![id] } else { vec![] }, "{op:?}");
            assert!(p.same_object(&right, id) && p.tombstone(id).is_none(), "{op:?}: the edit's own");
            assert!(p.apart_holds());
        }
        let mut p = there.clone();
        apply(&mut p, &e);
        assert_eq!((p.store().parent(oid(700)), p.store().world_transform(oid(700))), (None, lay), "{op:?}");
        // Whoever has only the place where the false one lies either drops it or has no say.
        let mut far = part(&there, &[30]);
        assert_eq!(far.find(id), Found::Here);
        match apply(&mut far, &e) {
            Outcome::NotHere { .. } => assert_eq!(far.find(id), Found::Here),
            o => assert!(o == said && far.same_object(&right, id), "{op:?}: {o:?}"),
        }
    }
}

/// What an edit makes twice is refused, and so is one that asks that what it makes isn't there, or what it brings: whoever has something
/// with that id says the same as who hasn't. Red with the question answered from what is here.
#[test]
fn whoever_has_something_with_the_id_judges_the_edit_alike() {
    let keys = TestKeys::new(1, 1);
    let mut w = world(3, &[keys.key(0)]);
    w.set_member(keys.key(0), perm::ADMIN);
    let mut a = EntryBuilder::new(&keys, 0);
    let make = |new| makes(new, Target::Root, at(6.0, 6.0), vec![]);
    let own = |a: &EntryBuilder, k| {
        let e = edit(&mut a.clone(), &tx(vec![make(0)]));
        ObjectId::created(e.entry.line, e.entry.author, e.entry.chain, e.entry.seq, k)
    };
    let absent = |x, ops| Transaction { preconditions: vec![Precondition::Absent(x)], ..tx(ops) };
    let bring = |id| Op::Bring { id, parent: Target::Root, index: None, creator: keys.key(0), made: 7, rows: vec![] };
    let old = oid((1 << 100) + 950);
    for n in 0..5 {
        let (first, last) = (own(&a, 0), own(&a, u32::MAX));
        let (x, t) = match n {
            0 => (first, tx(vec![make(0), make(0)])),
            1 => (first, absent(first, vec![make(0)])),
            2 => (last, absent(last, vec![make(u32::MAX)])),
            3 => (old, absent(old, vec![bring(old)])),
            // By another way: the first op brings what the second makes.
            _ => (first, tx(vec![bring(first), make(0)])),
        };
        let e = edit(&mut a, &t);
        let mut there = w.clone();
        there.create(x, None, keys.key(0), GENESIS).expect("made");
        there.insert(x, at(86.0, 6.0)).expect("placed");
        let said = [w.clone(), part(&w, &[10]), part(&there, &[10]), there].map(|mut p| apply(&mut p, &e));
        assert!(matches!(said[0], Outcome::Refused { .. }), "{n}: {said:?}");
        assert!(said.iter().all(|s| *s == said[0]), "{n}: {said:?}");
    }
}

fn lamp() -> Light {
    Light { kind: light_kind::POINT, ..Light::default() }
}

fn makes(new: u32, parent: Target, t: Transform, more: Vec<Row>) -> Op {
    Op::Create { new, parent, index: None, rows: [vec![row(t)], more].concat() }
}

/// Applies `ops` to `w`, which takes them, and gives what they made.
fn done(w: &mut World, b: &mut EntryBuilder, ops: Vec<Op>) -> Vec<ObjectId> {
    let said = apply(w, &edit(b, &tx(ops)));
    let Outcome::Applied { created, .. } = said else { panic!("{said:?}") };
    assert!(w.apart_holds());
    created
}

/// The part of `w` with `x`, what comes along with it, and its cell alone, however large that is.
fn holding(w: &World, x: ObjectId) -> World {
    holding_all(w, &[x])
}

/// The same with several.
fn holding_all(w: &World, all: &[ObjectId]) -> World {
    let mut p = w.part(all.iter().copied()).expect("a part");
    let mut here = Here::only_from(MAX_LEVEL + 1);
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    all.iter().for_each(|&x| here.set(w.places().cell(x).expect("a cell"), known));
    p.set_here(here);
    p
}

/// The part of `w` around `x` and nothing else.
fn around(w: &World, x: ObjectId) -> World {
    part(w, &[x.to_u128()])
}

/// A town is gone, and one has its tombstone with one car's, but not the cell it lay in any more, and nothing of the other car.
/// Whether the town comes back they can't judge. So that it is gone is a guess from there on, and so is
/// what the next edit of it comes to here. Red with the mark of a cell that isn't here ended because nothing open lies there.
#[test]
fn what_went_from_a_cell_that_is_not_here_stays_a_guess() {
    let keys = TestKeys::new(1, 1);
    let mut w = world(3, &[keys.key(0)]);
    w.create(oid(500), None, keys.key(0), GENESIS).expect("made");
    w.insert(oid(500), at(5.0, 5.0)).expect("placed");
    let mut a = EntryBuilder::new(&keys, 0);
    let under = |x: u128| {
        let (id, parent) = (Target::Existing(oid(x)), Target::Existing(oid(500)));
        Op::Reparent { id, parent, index: None, keep_world: true }
    };
    let into = edit(&mut a, &tx(vec![under(10), under(20)]));
    assert!(matches!(apply(&mut w, &into), Outcome::Applied { .. }));
    let mut p = part(&w, &[10]);
    let gone = edit(&mut a, &tx(vec![Op::Delete { id: Target::Existing(oid(500)) }]));
    assert!(matches!(apply(&mut w, &gone), Outcome::Applied { .. }));
    let theirs: BTreeSet<ObjectId> = [500, 10, 11, 12, 13, 14].map(oid).into();
    p.put_in(&w, &theirs).expect("put in");
    let lay = p.went_from(oid(500)).expect("it lay in one");
    let mut here = p.here().clone();
    here.forget(CellKey { level: SITE, c: lay.c.map(|v| v >> (SITE - lay.level)) }, true);
    p.set_here(here);
    p.follow_open();
    assert!(!p.here().has(&lay) && p.open().is_empty());
    let moved = |a: &mut EntryBuilder, x| {
        edit(a, &tx(vec![Op::SetRow { id: Target::Existing(oid(500)), row: row(at(x, 5.0)) }]))
    };
    let e = moved(&mut a, 6.0);
    assert_eq!(apply(&mut p, &e), apply(&mut w, &e), "it is gone for certain");
    let back = edit(&mut a, &tx(vec![Op::Undelete { id: oid(500) }]));
    assert!(matches!(apply(&mut w, &back), Outcome::Applied { .. }));
    assert!(matches!(apply(&mut p, &back), Outcome::NotHere { .. }));
    p.follow_open();
    assert!(p.open().cells.contains_key(&lay));
    let e = moved(&mut a, 7.0);
    let (there, here) = (apply(&mut w, &e), apply(&mut p, &e));
    p.follow_open();
    assert!(matches!(there, Outcome::Applied { .. }) && here != there, "{here:?}");
    assert!(p.open().cells.contains_key(&lay), "that it does nothing is a guess too");
}

/// A lone lamp has nothing below it but what is here, so whoever is near it deletes it, whether it shines or not. With a picture
/// below it, the two are one thing. Red with what is above a body alone taking things along, and with a light that is off for none.
#[test]
fn a_lone_lamp_is_deleted_where_it_is() {
    let keys = TestKeys::new(1, 1);
    let mut a = EntryBuilder::new(&keys, 0);
    for (off, below) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut w = world(1, &[keys.key(0)]);
        let far = done(&mut w, &mut a, vec![makes(0, Target::Root, at(405.0, 5.0), vec![row(lamp())])])[0];
        if off {
            let list = Active::default().listing([Light::ID]).expect("a list");
            done(&mut w, &mut a, vec![Op::SetRow { id: Target::Existing(far), row: row(list) }]);
        }
        let mut both = vec![far];
        if below {
            let ops = vec![makes(0, Target::Existing(far), Transform::local([0.0, 3.0, 0.0]), vec![])];
            both.extend(done(&mut w, &mut a, ops));
            let places = w.places();
            assert_eq!(places.cell(both[1]), places.cell(far), "one thing");
            assert_eq!(w.units([far]), both.iter().copied().collect());
        }
        let mut p = holding(&w, far);
        assert!(both.iter().all(|&x| p.children_whole(x)));
        let e = edit(&mut a, &tx(vec![Op::Delete { id: Target::Existing(far) }]));
        let (there, here) = (apply(&mut w, &e), apply(&mut p, &e));
        assert!(matches!(there, Outcome::Applied { .. }) && here == there, "{here:?}");
        assert!(both.iter().all(|&x| !p.store().exists(x)));
    }
}

/// An object nobody ever hung anything below can be made something, and deleted; one that had something can't, not even once
/// that is gone: something may hang below it elsewhere. Red with the mark taken off again, or with an empty list for enough.
#[test]
fn a_group_is_known_whole_until_something_hangs_below_it() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let g = done(&mut w, &mut a, vec![makes(0, Target::Root, at(405.0, 5.0), vec![])])[0];
    let on = Target::Existing(g);
    let shine = Op::SetRow { id: on, row: row(lamp()) };
    let delete = Op::Delete { id: on };
    let verdict = |w: &World, a: &mut EntryBuilder, op: &Op| {
        let e = edit(a, &tx(vec![op.clone()]));
        let (mut w, mut p) = (w.clone(), around(w, g));
        let (there, here) = (apply(&mut w, &e), apply(&mut p, &e));
        assert!(matches!(there, Outcome::Applied { .. }), "{there:?}");
        assert!(here == there || here == Outcome::NotHere { needs: vec![Needs::ChildrenOf(g)] }, "{here:?}");
        assert!(here != there || p.same_object(&w, g));
        here == there
    };
    assert!(!w.may_have_more(g) && verdict(&w, &mut a, &shine) && verdict(&w, &mut a, &delete));
    // The first thing below it is a change of the group itself: whoever has only the group learns of it by its cell.
    let (mut p, was) = (around(&w, g), w.object_record(g));
    let box_ = makes(0, on, Transform::local([300.0, 0.0, 0.0]), vec![row(lamp())]);
    let e = edit(&mut a, &tx(vec![box_]));
    let (there, fp) = w.apply_edit(Frame(1), &e);
    let Outcome::Applied { created, .. } = there else { panic!("{there:?}") };
    assert_eq!(fp.touched, [g]);
    assert!(matches!(apply(&mut p, &e), Outcome::Applied { .. }) && p.same_object(&w, g));
    assert!(w.may_have_more(g) && w.object_record(g) != was && w.apart_holds());
    let count = w.object_record(g);
    assert!(!verdict(&w, &mut a, &shine) && !verdict(&w, &mut a, &delete));
    // A second one changes nothing of it, and with both gone it stays as it is.
    let ops = vec![makes(0, on, Transform::local([0.0, 0.0, 300.0]), vec![])];
    let more = done(&mut w, &mut a, ops)[0];
    assert_eq!(w.object_record(g), count);
    let away = [created[0], more].map(|x| Op::Delete { id: Target::Existing(x) });
    done(&mut w, &mut a, away.to_vec());
    assert!(w.store().children(g).next().is_none() && w.may_have_more(g));
    assert!(!verdict(&w, &mut a, &delete));
}

/// A script hangs the first thing below a group. That changes the group itself, so whoever has only the group learns of it by its
/// cell. Red without the marks at the end of the scripts' step.
#[test]
fn a_script_s_first_thing_below_a_group_marks_it() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let g = done(&mut w, &mut a, vec![makes(0, Target::Root, at(405.0, 5.0), vec![])])[0];
    let (was, cell) = (w.object_record(g), w.places().cell(g).expect("a cell"));
    let (hash, new) = (w.cell_hash(&cell), oid(5_000));
    w.logic_stage(|s, _, _, _, _| {
        s.create(new).expect("made");
        s.set_parent(new, Some(g), None).expect("hung");
        s.insert(new, Transform::local([300.0, 0.0, 0.0])).expect("placed");
        s.insert(new, lamp()).expect("a lamp");
    });
    let fp = w.after_logic(Frame(1), &LogicReport { created: vec![(new, g)], ..LogicReport::default() });
    assert_eq!(fp.touched, [g]);
    assert!(w.may_have_more(g) && w.apart_holds() && !w.may_have_more(new));
    assert!(w.object_record(g) != was && w.cell_hash(&cell) != hash && w.places().cell(new) != Some(cell));
    // Nothing more of it in a step that hangs nothing.
    w.logic_stage(|s, _, _, _, _| s.insert(new, Transform::local([301.0, 0.0, 0.0])).expect("moved"));
    let moved = LogicReport { written: vec![(Transform::ID, new)], ..LogicReport::default() };
    assert!(w.after_logic(Frame(2), &moved).touched.is_empty());
}

/// (@pushout-eng) A script deletes something as a guess. It may still be there for the others, so that it went is a guess as well, and nobody is
/// told of it as certain. Something that it made and deleted in the same step was never there for anybody. Red with every mark of what
/// went taken away.
#[test]
fn what_a_script_deletes_as_a_guess_is_still_one() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let g = done(&mut w, &mut a, vec![makes(0, Target::Root, at(405.0, 5.0), vec![row(lamp())])])[0];
    let (mut p, new) = (around(&w, g), oid(5_000));
    let cell = p.places().cell(g).expect("a cell");
    p.logic_stage(|s, _, _, _, _| s.destroy(g).expect("it was there"));
    let report =
        LogicReport { created: vec![(new, g)], removed: vec![g, new], open: vec![g, new], ..LogicReport::default() };
    p.after_logic(Frame(1), &report);
    assert!(!p.store().exists(g) && p.open().things.contains_key(&g), "{:?}", p.open());
    assert!(!p.open().things.contains_key(&new) && p.open().cells.contains_key(&cell));
}

/// Scripts change something of which not all is here: a group with a lamp far below it gets a light of its own, a house with a
/// box far away is made three times as large elsewhere, its shelf is moved in it, or made large. Which cell it lies in by that, only others can
/// tell, so it is a guess here, with the cell it lay in and all it may lie in now. Where all of it is here, nothing is, and neither is a house that was only
/// moved: it lies where everybody has it. Red with nothing opened, with a map taken for something missing, and with the cell worked out here left as sure.
#[test]
fn what_scripts_make_of_half_a_thing_is_a_guess() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let solid = |size| Collider { kind: shape_kind::BOX, size, ..Collider::default() };
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    let far = |x: f64| Transform::local([x, 0.0, 0.0]);
    let ops = vec![
        makes(0, Target::Root, at(405.0, 5.0), vec![]),
        makes(1, Target::New(0), far(300.0), vec![row(lamp())]),
        makes(2, Target::Root, at(405.0, 405.0), vec![body(body_kind::STATIC), row(solid([0.5; 3]))]),
        makes(3, Target::New(2), far(0.7), vec![row(solid([0.5; 3]))]),
        makes(4, Target::New(3), far(300.0), vec![body(body_kind::DYNAMIC), row(solid([0.1; 3]))]),
        makes(5, Target::New(2), far(-20.0), vec![row(solid([0.5; 3]))]),
    ];
    let made = done(&mut w, &mut a, ops);
    let [group, light, house, shelf, box_, wall] = made[..] else { panic!("{made:?}") };
    let large = Transform { scale: [3.0; 3], ..at(1405.0, 405.0) };
    type Write<'a> = &'a dyn Fn(&mut World);
    let cases: [(ObjectId, ObjectId, bool, Write); 5] = [
        (group, group, true, &|m| m.insert(group, lamp()).expect("lit")),
        (house, box_, true, &|m| m.insert(house, large).expect("scaled")),
        (shelf, box_, true, &|m| m.insert(shelf, far(9.0)).expect("moved in it")),
        (shelf, box_, true, &|m| m.insert(shelf, solid([90.0; 3])).expect("grown")),
        (house, box_, false, &|m| m.insert(house, at(1405.0, 405.0)).expect("moved")),
    ];
    for (n, (x, near, unsure, write)) in cases.into_iter().enumerate() {
        let step = |m: &mut World| {
            m.logic_stage(|_, _, _, _, _| ());
            let was = m.clone();
            write(m);
            // As the stage's store has it.
            let report = LogicReport { written: vec![(Transform::ID, x)], ..LogicReport::default() };
            m.after_logic(Frame(3), &report);
            was
        };
        let (mut whole, mut p) = (w.clone(), around(&w, near));
        assert!(!p.children_whole(x) && !p.store().exists(wall));
        step(&mut whole);
        let was = step(&mut p);
        assert!(whole.open().is_empty(), "{n}");
        assert_eq!(p.open().things.contains_key(&x), unsure, "{n}: {:?}", p.open());
        let cells = [was.places().cell(x), p.places().cell(x)].map(|c| c.expect("a cell"));
        assert!(cells.iter().all(|c| p.open().cells.contains_key(c) == unsure), "{n}: {cells:?}, {:?}", p.open());
        assert!(unsure || cells[0] != cells[1] && whole.places().cell(x) == Some(cells[1]), "{n}");
        // Wherever it lies in truth is a guess here. Not so of the group: what hangs on it may be anywhere.
        let real = whole.places().cell(x).expect("a cell");
        assert!(!unsure || x == group || p.open().cells.contains_key(&real), "{n}: {real:?}, {:?}", p.open());
        // (Everybody holds the whole domain) It has a map all the same, and nothing is a guess for that: only if what hangs there is old, and then
        // that is wanted.
        let mut held = w.clone();
        held.set_here(p.here().clone());
        held.hold_all(Frame(1));
        let mut old = held.clone();
        step(&mut held);
        assert!(held.open().is_empty() && held.wants_newest().is_empty(), "{n}: {:?}", held.open());
        let far = if x == group { light } else { box_ };
        let place = w.places().cell(far).expect("a cell");
        old.set_others(Some(std::sync::Arc::new(OldPlace(place, [far].into()))));
        step(&mut old);
        assert_eq!(old.open().things.contains_key(&x), unsure, "{n}: {:?}", old.open());
        assert_eq!(old.wants_newest().contains_key(&place), unsure, "{n}: {:?}", old.wants_newest());
    }
}

/// A thousand boxes on one floor: near one of them, there is that box and the floor alone. And nobody there may say what a delete
/// of the floor does. A car with what is on it comes whole, and is deleted anywhere.
#[test]
fn a_loose_box_on_a_floor_comes_by_itself() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let solid = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    let fixed = vec![body(body_kind::STATIC), row(solid)];
    let floor = done(&mut w, &mut a, vec![makes(0, Target::Root, at(5.0, 405.0), fixed.clone())])[0];
    let on = Target::Existing(floor);
    let ledge = done(&mut w, &mut a, vec![makes(0, on, Transform::local([1.0, 0.0, 0.0]), fixed)])[0];
    assert!(holding(&w, floor).children_whole(floor) && w.units([ledge]).len() == 2, "nothing loose yet");
    let loose = |n: u32| {
        let t = Transform::local([40.0 * f64::from(n) + 40.0, 0.0, 0.0]);
        makes(n, Target::Existing(ledge), t, vec![body(body_kind::DYNAMIC), row(solid)])
    };
    let e = edit(&mut a, &tx((0..20).map(loose).collect()));
    let Outcome::Applied { created: boxes, .. } = apply(&mut w, &e) else { panic!("they are made") };
    assert!(w.may_have_more(floor) && w.may_have_more(ledge) && w.apart_holds());
    assert!(w.units([boxes[7]]).into_iter().eq(BTreeSet::from([floor, ledge, boxes[7]])));
    assert!(w.units([floor]).into_iter().eq(BTreeSet::from([floor, ledge])));
    let p = around(&w, boxes[7]);
    assert!(p.store().exists(boxes[7]) && !p.store().exists(boxes[8]));
    let gone = edit(&mut a, &tx(vec![Op::Delete { id: on }]));
    let said = apply(&mut p.clone(), &gone);
    assert!(matches!(&said, Outcome::NotHere { needs } if needs.contains(&Needs::ChildrenOf(floor))), "{said:?}");
    // The floor's mark is no matter to the box itself: it is moved, painted and deleted where it is.
    let of_box = Target::Existing(boxes[7]);
    let moved = Op::SetRow { id: of_box, row: row(Transform::local([320.0, 1.0, 0.0])) };
    for op in [moved, Op::SetRow { id: of_box, row: row(lamp()) }, Op::Delete { id: of_box }] {
        let e = edit(&mut a, &tx(vec![op]));
        let (mut w, mut p) = (w.clone(), p.clone());
        let (there, here) = (apply(&mut w, &e), apply(&mut p, &e));
        assert!(matches!(there, Outcome::Applied { .. }) && here == there, "{here:?}");
        assert!(p.same_object(&w, boxes[7]) && p.same_object(&w, floor));
    }
    // Taken out of the world with its cell, a box leaves the floor where another one is.
    let mut less = w.clone();
    let went = less.unload([floor, boxes[7]]).expect("taken");
    assert!(went.contains(&boxes[7]) && !went.contains(&floor) && less.store().exists(floor));

    // The car's crate moves by itself, below something that can move.
    let car = oid(10);
    let mut q = part(&w, &[10]);
    assert!(!w.may_have_more(car) && q.children_whole(oid(11)));
    let e = edit(&mut a, &tx(vec![Op::Delete { id: Target::Existing(car) }]));
    assert!(matches!(apply(&mut q, &e), Outcome::Applied { .. }));
    // One whose body is fixed from now on has a loose crate on it.
    let fix = Op::SetRow { id: Target::Existing(car), row: body(body_kind::STATIC) };
    done(&mut w, &mut a, vec![fix]);
    assert!([10, 11].iter().all(|&x| w.may_have_more(oid(x))) && !w.may_have_more(oid(13)), "and so has its seat");
    // So has a floor of which a part becomes loose.
    let mut w = world(1, &[keys.key(0)]);
    let slab = done(&mut w, &mut a, vec![makes(0, Target::Root, at(5.0, 405.0), vec![body(body_kind::STATIC)])])[0];
    let tile = makes(0, Target::Existing(slab), Transform::local([1.0, 0.0, 0.0]), vec![body(body_kind::STATIC)]);
    let tile = done(&mut w, &mut a, vec![tile])[0];
    assert!(!w.may_have_more(slab));
    let mut p = around(&w, slab);
    let free = edit(&mut a, &tx(vec![Op::SetRow { id: Target::Existing(tile), row: body(body_kind::DYNAMIC) }]));
    for m in [&mut w, &mut p] {
        assert!(matches!(apply(m, &free), Outcome::Applied { .. }));
        assert!(m.may_have_more(slab) && m.apart_holds());
    }
    assert!(p.same_object(&w, slab));
}

/// A house on which a loose box stands far away is protected and released by whoever made it and is near, alike with all of it and
/// with a part. The box is protected with it, also for somebody who gets it later. Red with what hangs below asked about.
#[test]
fn a_house_is_protected_whatever_stands_on_it_far_away() {
    let keys = TestKeys::new(1, 1);
    let me = keys.key(0);
    let (mut w, mut a) = (world(1, &[me]), EntryBuilder::new(&keys, 0));
    let body = |kind| vec![row(RigidBody { kind, ..RigidBody::default() }), row(Collider::default())];
    let place = at(5.0, 405.0);
    let house = done(&mut w, &mut a, vec![makes(0, Target::Root, place, body(body_kind::STATIC))])[0];
    let on = Transform::local([300.0, 0.0, 0.0]);
    let far = done(&mut w, &mut a, vec![makes(0, Target::Existing(house), on, body(body_kind::DYNAMIC))])[0];
    stand_at(&mut w, 1, &[(me, place.root_pos().expect("a root"))], Frame(1));
    let mut p = around(&w, house);
    assert!(w.may_have_more(house) && p.store().exists(house) && !p.store().exists(far));
    let cell = w.places().cell(house).expect("it lies in one");
    let id = Target::Existing(house);
    let protect = Op::SetRow { id, row: row(Protection { owner: me }) };
    for owner in [Some(me), None] {
        let op = match w.store().row_version(Protection::ID, house) {
            None => protect.clone(),
            Some(v) => Op::RemoveRow { id, component: Protection::ID, instance: 0, tag: v.tag() },
        };
        let e = edit(&mut a, &tx(vec![op]));
        let (there, here) = (apply(&mut w, &e), apply(&mut p, &e));
        assert!(matches!(there, Outcome::Applied { .. }) && here == there, "{there:?}, {here:?}");
        assert!(p.same_object(&w, house) && p.cell_hash(&cell) == w.cell_hash(&cell) && p.open().is_empty());
        // The box comes after it.
        let mut q = p.clone();
        q.put_in(&w, &w.units([far])).expect("put in");
        for m in [&w, &q] {
            let now = m.snapshot(Frame(1));
            assert_eq!([house, far].map(|x| now.protected_by(x)), [owner; 2]);
        }
    }
}

/// A car that stood on fixed wheels for a while, with a loose crate on its seat, has the mark from then. Now that it can move
/// again, all of it comes with it, so it is moved, switched off and deleted wherever it is, and its seat by itself, too. Red with
/// the mark alone asked, and with nothing above the seat looked at.
#[test]
fn what_can_move_comes_whole_whatever_its_mark() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let (car, seat) = (oid(10), oid(11));
    let set = |x, row| Op::SetRow { id: Target::Existing(x), row };
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    done(&mut w, &mut a, vec![set(car, body(body_kind::STATIC))]);
    let p = part(&w, &[10]);
    assert!([car, seat].iter().all(|&x| p.may_have_more(x) && !p.children_whole(x)));
    done(&mut w, &mut a, vec![set(car, body(body_kind::DYNAMIC))]);
    let p = part(&w, &[10]);
    assert!([car, seat].iter().all(|&x| p.may_have_more(x) && p.children_whole(x)));
    let ops = [
        set(car, row(at(7.0, 5.0))),
        set(car, row(Active { on: 0, ..Active::default() })),
        set(seat, row(Transform::local([0.0, 0.5, 0.0]))),
        Op::Delete { id: Target::Existing(seat) },
        Op::Delete { id: Target::Existing(car) },
    ];
    for op in ops {
        let e = edit(&mut a, &tx(vec![op]));
        let (mut w, mut p) = (w.clone(), p.clone());
        let (there, here) = (apply(&mut w, &e), apply(&mut p, &e));
        assert!(matches!(there, Outcome::Applied { .. }) && here == there, "{there:?}, {here:?}");
        assert!((10..15).all(|x| p.same_object(&w, oid(x))));
    }
}

/// A house whose topmost object has a body and no shape, with a wall 40 m away (@physics-2), and a box near the middle. Whoever has the box
/// alone puts the house where everybody else has it, though nothing here tells how large it is, and so does whoever gets that
/// from them, also once something moved it. Red with the cell worked out from what is here: the house then counts in a small cell
/// that is here, and its hash is nobody else's. And red with a move of it judged here.
#[test]
fn a_house_without_its_walls_lies_where_it_really_does() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let solid = |size| row(Collider { kind: shape_kind::BOX, size, ..Collider::default() });
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    let ops = vec![
        makes(0, Target::Root, at(0.0, 0.0), vec![]),
        makes(1, Target::New(0), Transform::local([405.0, 0.0, 405.0]), vec![body(body_kind::STATIC)]),
        makes(2, Target::New(1), Transform::local([40.0, 0.0, 0.0]), vec![solid([0.1, 2.0, 5.0])]),
        makes(3, Target::New(1), Transform::local([1.0, 0.0, 0.0]), vec![solid([0.5; 3])]),
        makes(4, Target::New(3), Transform::local([0.0, 1.0, 0.0]), vec![body(body_kind::DYNAMIC), solid([0.1; 3])]),
    ];
    let made = done(&mut w, &mut a, ops);
    let [block, house, wall, shelf, box_] = made[..] else { panic!("{made:?}") };
    let real = w.places();
    let right = |p: &World| {
        let places = p.places();
        p.store().objects().all(|x| places.cell(x) == real.cell(x))
    };
    // Without what comes along, this is what goes wrong.
    let own = real.cell(box_).expect("a cell");
    let mut lost = w.part([box_]).expect("a part");
    lost.set_alone(Default::default());
    let wrong = lost.places().cell(house).expect("a cell");
    assert!(!right(&lost) && wrong != own && matches!(lost.cell_hash(&wrong), CellHash::Is(_)));
    let here = || {
        let mut here = Here::only_from(MAX_LEVEL + 1);
        [own, wrong]
            .iter()
            .for_each(|&c| here.set(c, Known { state: CellState::Whole { since: Frame(0) }, within: false }));
        here
    };
    let mut p = w.part([box_]).expect("a part");
    p.set_here(here());
    assert!(!p.store().exists(wall) && p.store().exists(shelf) && right(&p));
    assert!(p.is_alone(house) && p.is_alone(shelf) && !p.is_alone(box_) && w.alone().is_empty());
    // Its cells are what they are in the whole world, here and on a machine that has it from here.
    let third = p.part([box_]).expect("a part");
    for m in [&p, &third] {
        assert!(m.is_alone(house) && right(m));
        assert!([own, wrong].iter().all(|c| m.cell_hash(c) == w.cell_hash(c)));
    }
    // The house comes whole, and it is here alone no more.
    let mut q = p.clone();
    q.put_in(&w, &w.units([house])).expect("put in");
    assert!(q.store().exists(wall) && !q.is_alone(house) && right(&q));
    // The box comes once more from one who has it alone.
    q.put_in(&p, &p.units([box_])).expect("put in");
    assert!(!q.is_alone(house) && right(&q), "what is here whole stays so");
    // It goes, and the box stays.
    let would = q.would_go([house]);
    let went = q.unload([house]).expect("taken");
    assert_eq!(would, went);
    assert!(went.contains(&wall) && !went.contains(&house) && q.is_alone(house) && right(&q));
    q.unload([box_, house]).expect("taken");
    assert!(!q.store().exists(house) && q.alone().is_empty());
    // A script moves the house, or what it hangs on: it lies in the same cell for everybody, another one than before.
    for (x, to) in [(house, Transform::local([3405.0, 0.0, 405.0])), (block, at(9000.0, 0.0))] {
        let (mut w, mut p) = (w.clone(), p.clone());
        for m in [&mut w, &mut p] {
            m.insert(x, to).expect("moved");
        }
        let (there, here) = (w.places(), p.places());
        assert!([house, shelf, box_].iter().all(|&x| here.cell(x) == there.cell(x) && here.cell(x) != real.cell(x)));
    }
    // Whoever has it alone paints the shelf, and can tell where the house lies once the shelf is larger than the rest. But they
    // neither move it nor switch it off, by itself or with what is above it: its walls and other boxes would go along unseen.
    let set = |x, row| Op::SetRow { id: Target::Existing(x), row };
    let turned = Transform { scale: [3.0; 3], ..Transform::local([405.0, 0.0, 405.0]) };
    let ops = [
        (set(shelf, row(lamp())), true),
        (set(shelf, solid([90.0; 3])), true),
        (set(house, row(Transform::local([1405.0, 0.0, 405.0]))), false),
        (set(house, row(turned)), false),
        (set(shelf, row(Transform::local([2.0, 0.0, 0.0]))), false),
        (set(block, row(at(1000.0, 0.0))), false),
        (set(block, row(Active { on: 0, ..Active::default() })), false),
        (set(box_, row(Transform::local([0.0, 1.5, 0.0]))), true),
    ];
    for (op, told) in ops {
        let e = edit(&mut a, &tx(vec![op]));
        let (mut w, mut q) = (w.clone(), p.clone());
        let (there, here) = (apply(&mut w, &e), apply(&mut q, &e));
        assert!(matches!(there, Outcome::Applied { .. }), "{there:?}");
        assert_eq!(here == there, told, "{here:?}");
        assert!(!told || q.places().cell(house) == w.places().cell(house));
        assert!(told || made.iter().all(|&x| q.object_record(x) == p.object_record(x)), "nothing changed");
    }
}

/// A fixed house with a shelf and a loose box on it, where everybody has only a part of the world: whoever has just the box, the
/// one with the house and the one with everything give the same answer at once. They all refuse whatever would take along what
/// others may have hung there, and let through the rest. Red with whoever has everything letting it through, and with a refusal
/// that goes by what is here.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn everybody_refuses_alike_what_may_have_more_below() {
    let keys = TestKeys::new(1, 2);
    let (mut w, mut a) = (world(1, &[keys.key(0), keys.key(1)]), EntryBuilder::new(&keys, 0));
    let solid = |size| row(Collider { kind: shape_kind::BOX, size, ..Collider::default() });
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    let ops = vec![
        makes(0, Target::Root, at(405.0, 405.0), vec![body(body_kind::STATIC)]),
        makes(1, Target::New(0), Transform::local([40.0, 0.0, 0.0]), vec![solid([0.1, 2.0, 5.0])]),
        makes(2, Target::New(0), Transform::local([1.0, 0.0, 0.0]), vec![solid([0.5; 3])]),
        makes(3, Target::New(2), Transform::local([0.0, 1.0, 0.0]), vec![body(body_kind::DYNAMIC), solid([0.1; 3])]),
        // In a cell of its own: whoever has the box's has all that is in it.
        makes(4, Target::Root, at(505.0, 405.0), vec![row(lamp())]),
    ];
    let made = done(&mut w, &mut a, ops);
    let [house, wall, shelf, box_, lone] = made[..] else { panic!("{made:?}") };
    w.set_member(keys.key(1), perm::ADMIN);
    let whole = w.clone();
    give_range(&mut w);
    let (near, all) = (holding(&w, box_), holding_all(&w, &[house, box_]));
    let set = |x, row| Op::SetRow { id: Target::Existing(x), row };
    let under = |x, p| Op::Reparent { id: Target::Existing(x), parent: p, index: None, keep_world: true };
    let refused = [
        set(house, row(at(1405.0, 405.0))),
        set(house, row(Active { on: 0, ..Active::default() })),
        set(shelf, row(Transform::local([2.0, 0.0, 0.0]))),
        set(shelf, solid([90.0; 3])),
        set(house, row(Folder::default())),
        set(house, body(body_kind::DYNAMIC)),
        under(shelf, Target::Root),
    ];
    let through = [
        set(shelf, row(lamp())),
        set(house, row(Protection { owner: keys.key(0) })),
        set(box_, row(Transform::local([0.0, 1.5, 0.0]))),
        under(box_, Target::Root),
        Op::Delete { id: Target::Existing(box_) },
        Op::Delete { id: Target::Existing(shelf) },
        Op::Delete { id: Target::Existing(house) },
    ];
    let cells: BTreeSet<CellKey> = made.iter().filter_map(|&x| w.places().cell(x)).collect();
    for (ops, taken) in [(&refused[..], false), (&through[..], true)] {
        for op in ops {
            let e = edit(&mut a, &tx(vec![op.clone()]));
            assert!(
                matches!(apply(&mut whole.clone(), &e), Outcome::Applied { .. }),
                "where all is there for everybody: {op:?}"
            );
            let mut there = w.clone();
            let said = apply(&mut there, &e);
            assert_eq!(matches!(said, Outcome::Applied { .. }), taken, "{op:?}: {said:?}");
            assert!(taken || said == Outcome::Refused { op: None, reason: Reason::MoreBelow }, "{op:?}: {said:?}");
            for p in [&near, &all] {
                let mut p = p.clone();
                assert_eq!(apply(&mut p, &e), said, "{op:?}");
                assert!(p.open().is_empty() && p.store().objects().all(|x| p.same_object(&there, x)), "{op:?}");
                assert_eq!(p.freed(), there.freed(), "{op:?}");
                let hash = |m: &World, c: &CellKey| (m.here().has(c)).then(|| m.cell_hash(c));
                assert!(cells.iter().all(|c| hash(&p, c).is_none_or(|h| h == there.cell_hash(c))), "{op:?}");
            }
        }
    }
    // Nor does another part of the same edit let it through: what hangs loose on the house, unseen, would stay where it was.
    let (away, larger) = (set(house, row(at(1405.0, 405.0))), set(house, solid([90.0; 3])));
    let gone = Op::Delete { id: Target::Existing(house) };
    let off = set(house, row(Active { on: 0, ..Active::default() }));
    let copy_in = |w: &World| {
        let all = w.copied_with(house, 100);
        let (size, of) = (all.len() as u32, pe_world::edit::copied_mark(&all));
        Op::Copy { source: Target::Existing(house), new: 0, parent: Target::Root, index: None, size, of }
    };
    let (copy, all_below) = (copy_in(&w), copy_in(&whole));
    let first = [away, larger, off, under(house, Target::Existing(lone))];
    let with_copy = first.iter().flat_map(|op| [[op.clone(), copy.clone()], [copy.clone(), op.clone()]]);
    for ops in first.iter().map(|op| [op.clone(), gone.clone()]).chain(with_copy) {
        // Where all is there for everybody, a copy takes all that hangs there.
        let there = ops.clone().map(|op| if op == copy { all_below.clone() } else { op });
        let e = edit(&mut a, &tx(ops.to_vec()));
        let said = apply(&mut whole.clone(), &edit(&mut a, &tx(there.to_vec())));
        assert!(matches!(said, Outcome::Applied { .. }), "{ops:?}: {said:?}");
        for m in [&w, &near, &all] {
            let said = apply(&mut m.clone(), &e);
            // Whoever has the house for its place alone, or lacks what it is hung on, can't say.
            let copies = ops.contains(&copy) && m.is_alone(house);
            let hangs = ops.iter().any(|op| matches!(op, Op::Reparent { .. }));
            let known = !copies && (m.store().exists(lone) || !hangs);
            assert!(!known || said == Outcome::Refused { op: None, reason: Reason::MoreBelow }, "{ops:?}: {said:?}");
        }
    }
    // An author who asks that the house has just the children they saw: nobody but the one with everything could tell, so they are
    // refused too, though the edit deletes the house. Red with the question gone with what the delete puts aside.
    for (x, taken) in [(house, false), (box_, true)] {
        let is = whole.store().children_mark(x);
        let t = tx(vec![Op::Delete { id: Target::Existing(x) }]);
        let e = edit(&mut a, &Transaction { preconditions: vec![Precondition::Children { id: x, is }], ..t });
        assert!(matches!(apply(&mut whole.clone(), &e), Outcome::Applied { .. }), "where all is there for everybody");
        for m in [&w, &near, &all] {
            let said = apply(&mut m.clone(), &e);
            assert_eq!(matches!(said, Outcome::Applied { .. }), taken, "{x:?}: {said:?}");
            assert!(taken || said == Outcome::Refused { op: None, reason: Reason::MoreBelow }, "{x:?}: {said:?}");
        }
    }
    // Somebody holds a box far away on the house. Whoever has all of it could say that they do, but not everybody.
    let mut held = w.clone();
    let far = done(
        &mut held,
        &mut a,
        vec![makes(0, Target::Existing(house), Transform::local([300.0, 0.0, 0.0]), vec![body(body_kind::DYNAMIC)])],
    )[0];
    let claim = Claim { hand: oid(HANDS + 1), member: keys.key(1), since: Frame(0), until: Frame(1_000) };
    held.set_claim(far, claim).expect("held");
    let off = edit(&mut a, &tx(vec![set(house, row(Active { on: 0, ..Active::default() }))]));
    let mut p = holding(&held, box_);
    assert!(!p.store().exists(far));
    for m in [&mut held, &mut p] {
        assert_eq!(apply(m, &off), Outcome::Refused { op: None, reason: Reason::MoreBelow });
    }
    // An admin's clear takes all of it, and so does everybody with what they have of it.
    let clear = input(&mut EntryBuilder::new(&keys, 1), &Input::Clear { maker: keys.key(0) });
    for mut m in [w, near, all] {
        assert!(matches!(apply(&mut m, &clear), Outcome::Applied { .. }));
        assert!([house, wall, shelf, box_, lone].iter().all(|&x| !m.store().exists(x)) && m.open().is_empty());
    }
}

/// A house with a wall and a shelf, and a box on the shelf that comes by itself. Copied in a domain with a range, the house takes its
/// parts along and not the box, for everybody who has them, whether the box is there or not; whoever has the house for its place
/// alone can't tell. The box gets a copy of its own on the copied shelf. Undone, nothing of either is left. Red with all below it
/// copied, and with the list asked for.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn a_copy_takes_the_parts_and_nothing_loose() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let solid = |size| row(Collider { kind: shape_kind::BOX, size, ..Collider::default() });
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    let by = |x: f64| Transform::local([x, 0.0, 0.0]);
    let ops = vec![
        makes(0, Target::Root, at(405.0, 405.0), vec![body(body_kind::STATIC)]),
        makes(1, Target::New(0), by(1.0), vec![solid([0.1, 2.0, 5.0])]),
        makes(2, Target::New(0), by(2.0), vec![solid([0.5; 3])]),
        makes(3, Target::New(2), by(300.0), vec![body(body_kind::DYNAMIC), solid([0.1; 3])]),
        makes(4, Target::Root, at(405.0, 415.0), vec![]),
        makes(5, Target::New(4), by(300.0), vec![row(lamp())]),
    ];
    let [house, wall, shelf, box_, group, light] = done(&mut w, &mut a, ops)[..] else { panic!("six") };
    assert_eq!(w.copied_with(house, 100), [house, wall, shelf, box_], "where all is there for everybody");
    give_range(&mut w);
    assert_eq!((w.copied_with(house, 100), w.copied_with(shelf, 100)), (vec![house, wall, shelf], vec![shelf]));
    assert_eq!(
        (w.copied_with(group, 100), w.copied_with(box_, 100), w.copied_with(light, 100)),
        (vec![group], vec![box_], vec![light])
    );

    let copy = |new, parent, all: &[ObjectId]| {
        let (source, size) = (Target::Existing(all[0]), all.len() as u32);
        Op::Copy { source, new, parent, index: None, size, of: pe_world::edit::copied_mark(all) }
    };
    let its = [house, wall, shelf];
    let e = edit(&mut a, &tx(vec![copy(0, Target::Root, &its)]));
    let mut there = w.clone();
    let said = apply(&mut there, &e);
    let Outcome::Applied { created, .. } = &said else { panic!("{said:?}") };
    let s = there.store();
    assert_eq!(created.iter().map(|x| s.parent(*x)).collect::<Vec<_>>(), [None, Some(created[0]), Some(created[0])]);
    assert!(there.apart_holds() && !there.may_have_more(created[0]) && there.may_have_more(house));
    let mut p = holding(&w, house);
    assert!(!p.store().exists(box_));
    assert_eq!(apply(&mut p, &e), said);
    assert!(p.open().is_empty() && p.store().objects().all(|x| p.same_object(&there, x)));
    let mut far = holding(&w, box_);
    assert!(far.is_alone(house));
    // Not that it's another than they see: they don't know what there is.
    assert_eq!(apply(&mut far, &e), Outcome::NotHere { needs: vec![Needs::ChildrenOf(house)] });
    let all_below = edit(&mut a, &tx(vec![copy(0, Target::Root, &[house, wall, shelf, box_])]));
    assert!(matches!(apply(&mut w.clone(), &all_below), Outcome::Refused { reason: Reason::Stale { .. }, .. }));

    // With the box, on the copy of what it hangs on.
    let both = edit(&mut a, &tx(vec![copy(0, Target::Root, &its), copy(3, Target::New(2), &[box_])]));
    let mut there = w.clone();
    let Outcome::Applied { created, inverse: Some(undo), .. } = apply(&mut there, &both) else { panic!("applied") };
    assert_eq!(there.store().parent(created[3]), Some(created[2]));
    assert!(there.apart_holds() && there.may_have_more(created[0]));
    let undo = Transaction::decode(&undo).expect("an edit");
    assert!(matches!(apply(&mut there, &edit(&mut a, &undo)), Outcome::Applied { .. }));
    assert!(created.iter().all(|x| !there.store().exists(*x)));
    assert!([house, wall, shelf, box_].iter().all(|&x| there.same_object(&w, x)));
}

/// What one edit costs that copies a floor as often as an edit may, with very many loose boxes on it: each copy looks at every box to see
/// that it doesn't come along (@chunks-reviewer). Measured, not gated.
#[test]
#[ignore = "a measurement: cargo test --release -p pe-world --test parts what_copying_a_full_floor -- --ignored --nocapture"]
fn what_copying_a_full_floor_often_costs() {
    let keys = TestKeys::new(1, 1);
    for boxes in [0u128, 400, 4_000] {
        let (mut w, mut a) = (world(0, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
        let floor = oid(1 << 100);
        w.create(floor, None, keys.key(0), GENESIS).expect("made");
        w.insert(floor, at(5.0, 5.0)).expect("placed");
        w.insert(floor, RigidBody { kind: body_kind::STATIC, ..RigidBody::default() }).expect("a body");
        for n in 0..boxes {
            let id = oid((1 << 100) + 1 + n);
            w.create(id, Some(floor), keys.key(0), GENESIS).expect("made");
            w.insert(id, Transform::local([n as f64, 0.0, 0.0])).expect("placed");
            w.insert(id, RigidBody::DYNAMIC_DEFAULT).expect("a body");
        }
        w.settle_apart_anew();
        give_range(&mut w);
        let of = pe_world::edit::copied_mark(&[floor]);
        let copy =
            |new| Op::Copy { source: Target::Existing(floor), new, parent: Target::Root, index: None, size: 1, of };
        for copies in [1, 4_096] {
            let e = edit(&mut a, &tx((0..copies).map(copy).collect()));
            let mut took: Vec<_> = (0..5)
                .map(|_| {
                    let mut w = w.clone();
                    let from = std::time::Instant::now();
                    let said = apply(&mut w, &e);
                    let took = from.elapsed();
                    assert!(matches!(said, Outcome::Applied { .. }), "{said:?}");
                    took
                })
                .collect();
            took.sort_unstable();
            println!(
                "{boxes} loose boxes, {copies} copies in one edit: {:?} (median), {:?} (longest)",
                took[2], took[4]
            );
        }
    }
}

/// A guest's house with a wall and a box of theirs far away, a picture that somebody else hung in it and a cup of theirs, far away
/// too, and a crumb of theirs on the picture. The guest deletes it, an editor does, or an admin clears what the guest made: for each it comes out as in the whole
/// world for whoever has only the house, or only one of the loose things. What isn't the guest's stays where it is, hanging
/// nowhere, and so does what comes by itself, off the picture too, unless it's the guest's and cleared. Where the box stood still
/// meanwhile, it loses the house as it goes on, also if that came back in between, and a house from later stays. Red with the
/// delete refused for the picture, with the lists asked for, with only the box itself looked for in the rows, and with the
/// house judged by when the box stood still.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn what_is_deleted_lets_go_of_what_hangs_on_it_elsewhere() {
    let keys = TestKeys::new(1, 3);
    let mut w = world(1, &[0, 1, 2].map(|k| keys.key(k)));
    w.set_member(keys.key(1), perm::ADMIN | perm::EDITOR);
    let [mut editor, mut admin, mut guest] = [0, 1, 2].map(|k| EntryBuilder::new(&keys, k));
    let solid = |size| row(Collider { kind: shape_kind::BOX, size, ..Collider::default() });
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    let by = |x: f64| Transform::local([x, 0.0, 0.0]);
    let ops = vec![
        makes(0, Target::Root, at(405.0, 405.0), vec![body(body_kind::STATIC), solid([0.5; 3])]),
        makes(1, Target::New(0), by(1.0), vec![solid([0.5; 3])]),
        makes(2, Target::New(0), by(300.0), vec![body(body_kind::DYNAMIC), solid([0.1; 3])]),
    ];
    let [house, wall, box_] = done(&mut w, &mut guest, ops)[..] else { panic!("three") };
    let on = Target::Existing(house);
    let ops = vec![
        makes(0, on, by(-1.0), vec![solid([0.3; 3])]),
        makes(1, on, by(600.0), vec![body(body_kind::DYNAMIC), solid([0.1; 3])]),
    ];
    let [picture, cup] = done(&mut w, &mut editor, ops)[..] else { panic!("two") };
    let on_it = makes(0, Target::Existing(picture), by(900.0), vec![body(body_kind::DYNAMIC), solid([0.1; 3])]);
    let crumb = done(&mut w, &mut editor, vec![on_it])[0];
    give_range(&mut w);
    let old = holding(&w, box_);
    let all = [house, wall, box_, picture, cup, crumb];
    let delete = tx(vec![Op::Delete { id: on }]);
    let cases = [
        (edit(&mut guest, &delete), &[box_, picture, cup, crumb][..]),
        (edit(&mut editor, &delete), &[box_, cup, crumb][..]),
        (input(&mut admin, &Input::Clear { maker: keys.key(2) }), &[picture, cup, crumb][..]),
    ];
    for (n, (e, stay)) in cases.iter().enumerate() {
        let mut there = w.clone();
        let said = apply(&mut there, e);
        assert!(matches!(said, Outcome::Applied { .. }), "{n}: {said:?}");
        for x in all {
            let s = there.store();
            assert_eq!(s.exists(x), stay.contains(&x), "{n}: {x:?}");
            if s.exists(x) {
                assert!(s.parent(x).is_none() && s.world_transform(x) == w.store().world_transform(x), "{n}: {x:?}");
            }
        }
        let mut once = BTreeSet::new();
        assert!(there.counted().iter().all(|c| once.insert((c.what, c.up))), "{n}: {:?}", there.counted());
        for near in [house, box_, cup, crumb] {
            let mut p = holding(&w, near);
            assert_eq!(apply(&mut p, e), said, "{n}: {near:?}");
            assert!(p.store().objects().all(|x| p.same_object(&there, x)), "{n}: {near:?}");
            // The picture is a thing of its own now. Whoever has just the crumb can't tell how large it is.
            let unsure: Vec<ObjectId> = p.open().things.keys().copied().collect();
            let picture = (near == crumb && stay.contains(&picture)).then_some(picture);
            assert_eq!(unsure, Vec::from_iter(picture), "{n}: {near:?}");
            assert_eq!((p.freed(), p.cleared()), (there.freed(), there.cleared()), "{n}: {near:?}");
        }
        // The house comes back with what went, and the rest hangs nowhere all the same.
        let mut back = there.clone();
        if n == 0 {
            done(&mut back, &mut guest, vec![Op::Undelete { id: house }]);
            assert!(back.store().parent(wall) == Some(house) && back.store().parent(picture).is_none());
            assert_eq!(back.freed(), there.freed());
        }
        // Where the box is, time stood still.
        for now in [&there, &back] {
            let mut late = around(now, oid(10));
            late.put_in(&old, &old.units([box_])).expect("put in");
            assert_eq!(late.store().parent(box_), Some(house));
            late.free_late(&[box_], |_| 0);
            late.clear_late(&[box_], |_| 0, Frame(3));
            assert!(!late.store().exists(house) && late.store().exists(box_) == stay.contains(&box_), "{n}");
            assert_eq!(late.store().world_transform(box_), there.store().world_transform(box_), "{n}");
        }
        // The house's own place ran on: it came back since, or was left for what somebody held.
        let from = if n == 0 { &back } else { &w };
        let mut both = around(&there, oid(10));
        both.put_in(&old, &old.units([box_])).expect("put in");
        both.put_in(from, &from.units([house])).expect("put in");
        assert!(both.store().parent(box_) == Some(house) && both.store().exists(wall), "{n}");
        let stood = |x: ObjectId| if x == box_ { 0 } else { 100 };
        if n == 0 {
            // The cup was hung there again since, with the crumb, whose own cell stopped long ago.
            let mut both = back.clone();
            let hang = |x, on| Op::Reparent {
                id: Target::Existing(x),
                parent: Target::Existing(on),
                index: None,
                keep_world: true,
            };
            done(&mut both, &mut editor, vec![hang(cup, house), hang(crumb, cup)]);
            both.free_late(&[house, wall, cup, crumb], |x| if x == crumb { 0 } else { 100 });
            assert!(both.store().parent(cup) == Some(house) && both.store().parent(crumb) == Some(cup));
        }
        both.free_late(&[house, wall, box_], stood);
        both.clear_late(&[house, wall, box_], stood, Frame(3));
        assert!(both.store().exists(house) && both.store().parent(wall) == Some(house), "{n}");
        assert_eq!(both.store().world_transform(box_), there.store().world_transform(box_), "{n}");
        if n == 2 {
            // Time stood still where the house is, and the box is from later: it stays, though the same guest made both.
            let mut both = around(&there, oid(10));
            both.put_in(&w, &w.units([house, box_])).expect("put in");
            both.clear_late(&[house, wall, box_], |x| if x == box_ { 100 } else { 0 }, Frame(3));
            assert!(!both.store().exists(house) && both.store().parent(box_).is_none());
            assert_eq!(both.store().world_transform(box_), w.store().world_transform(box_), "where it was");
        }
    }
}

/// A group without a place of its own goes by the house's. It stays when a guest deletes that, and stands where the house stood from
/// then on, so what hangs on it needn't be written anew, wherever that is. Red without a place given to it.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn a_group_without_a_place_gets_one_when_it_is_let_go() {
    let keys = TestKeys::new(1, 3);
    let mut w = world(1, &[0, 1, 2].map(|k| keys.key(k)));
    let [mut editor, mut guest] = [0, 2].map(|k| EntryBuilder::new(&keys, k));
    let turned = Transform { rot: [0.0, 1.0, 0.0, 0.0], ..at(405.0, 405.0) };
    let body = row(RigidBody { kind: body_kind::STATIC, ..RigidBody::default() });
    let house = done(&mut w, &mut guest, vec![makes(0, Target::Root, turned, vec![body])])[0];
    let ops = vec![
        Op::Create { new: 0, parent: Target::Existing(house), index: None, rows: vec![] },
        makes(1, Target::New(0), Transform::local([0.3, 0.0, 0.0]), vec![row(lamp())]),
    ];
    let [group, light] = done(&mut w, &mut editor, ops)[..] else { panic!("two") };
    let far =
        makes(0, Target::Existing(group), Transform::local([300.0, 0.0, 0.0]), vec![row(RigidBody::DYNAMIC_DEFAULT)]);
    let far = done(&mut w, &mut editor, vec![far])[0];
    give_range(&mut w);
    let place = |w: &World, x| w.store().world_transform(x).expect("placed");
    let was = [house, light, far].map(|x| place(&w, x));
    let own = *w.store().get::<Transform>(light).expect("a row");
    let mut p = holding(&w, far);
    let e = edit(&mut guest, &tx(vec![Op::Delete { id: Target::Existing(house) }]));
    let said = apply(&mut w, &e);
    assert!(matches!(said, Outcome::Applied { .. }) && apply(&mut p, &e) == said);
    assert!(!w.store().exists(house) && w.store().parent(group).is_none() && w.store().parent(light) == Some(group));
    assert_eq!([group, light, far].map(|x| place(&w, x)), was);
    assert_eq!(w.store().get::<Transform>(light), Some(&own), "it stands on the group as it stood");
    assert!([group, far].iter().all(|&x| p.same_object(&w, x)));
}

/// A house without a shape of its own, a wall far out, a shelf, and a box on that which moves by itself, in a world of which everybody has everything. [`house_of`]
struct House {
    w: World,
    a: EntryBuilder,
    house: ObjectId,
    wall: ObjectId,
    shelf: ObjectId,
    box_: ObjectId,
}

fn house_of(keys: &TestKeys) -> House {
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(keys, 0));
    let solid = |size| row(Collider { kind: shape_kind::BOX, size, ..Collider::default() });
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    let ops = vec![
        makes(0, Target::Root, at(405.0, 405.0), vec![body(body_kind::STATIC)]),
        makes(1, Target::New(0), Transform::local([40.0, 0.0, 0.0]), vec![solid([0.1, 2.0, 5.0])]),
        makes(2, Target::New(0), Transform::local([1.0, 0.0, 0.0]), vec![solid([0.5; 3])]),
        makes(3, Target::New(2), Transform::local([0.0, 1.0, 0.0]), vec![body(body_kind::DYNAMIC), solid([0.1; 3])]),
    ];
    let made = done(&mut w, &mut a, ops);
    let [house, wall, shelf, box_] = made[..] else { panic!("{made:?}") };
    w.hold_all(Frame(0));
    House { w, a, house, wall, shelf, box_ }
}

fn deletes(x: ObjectId) -> Op {
    Op::Delete { id: Target::Existing(x) }
}

/// The wall of a house was deleted here, or taken off it, and somebody who still has it there says how the house lies. Nothing of it is missing here: it is as large as what is here of it, and lies in the
/// same place as for everybody who has that. Red with whatever the other one has besides taken for missing: then it was as large as with its wall, and lay in another place.
#[test]
fn what_was_taken_off_a_house_here_isn_t_missing() {
    let keys = TestKeys::new(1, 1);
    let House { w, mut a, house, wall, shelf, .. } = house_of(&keys);
    let mut came = w.clone();
    came.insert(house, at(405.0, 415.0)).expect("moved");
    let off = Op::Reparent { id: Target::Existing(wall), parent: Target::Root, index: None, keep_world: true };
    for op in [deletes(wall), off] {
        let mut m = w.clone();
        done(&mut m, &mut a, vec![op]);
        let real = m.places().cell(house);
        assert_ne!(real, w.places().cell(house), "it tests nothing");
        let mut same = m.clone();
        same.insert(house, at(405.0, 415.0)).expect("moved");
        m.put_in(&came, &[house].into()).expect("the same registry");
        assert!(m.alone().is_empty(), "{:?}", m.alone());
        for x in [house, shelf] {
            assert_eq!(m.places().cell(x), same.places().cell(x));
        }
    }
}

/// An edit made the wall here, and judged again it makes none: whoever says so has the house without its wall's place, as large as with the wall, and among what they tell is that there is no wall. Nobody has
/// one then, so the house is as large as without. Red where only the parts are counted: then it stayed as large as whoever told it said.
#[test]
fn a_wall_that_was_never_made_isn_t_missing() {
    let keys = TestKeys::new(1, 1);
    let House { w, house, wall, box_, .. } = house_of(&keys);
    let from = w.part([box_]).expect("a part");
    assert!(from.is_alone(house) && !from.store().exists(wall));
    let mut never = w.clone();
    never.unload([wall, house]).expect("taken");
    never.set_alone(Default::default());
    let mut m = w.clone();
    let mut ids = w.units([box_]);
    ids.insert(wall);
    m.put_in(&from, &ids).expect("the same registry");
    assert!(!m.store().exists(wall) && m.store().exists(house));
    assert!(m.alone().is_empty(), "{:?}", m.alone());
    assert_ne!(m.places().cell(house), w.places().cell(house), "it tests nothing");
    assert_eq!(m.places().cell(house), never.places().cell(house));
    // Without a word of the wall it stays, and so does the size.
    let mut m = w.clone();
    m.put_in(&from, &w.units([box_])).expect("the same registry");
    assert!(m.store().exists(wall) && m.alone().is_empty());
    assert_eq!(m.places().cell(house), w.places().cell(house));
}

/// Whoever gives a box away in such a world gives the house it lies in without its walls, and says how large that is. Red if nothing can be missing from anything in a world of which everybody has everything:
/// what is given away is made as one that has nothing yet.
#[test]
fn a_part_of_a_world_that_holds_everything_says_what_it_lacks() {
    let keys = TestKeys::new(1, 1);
    let House { w, house, wall, shelf, box_, .. } = house_of(&keys);
    let p = w.part([box_]).expect("a part");
    let third = p.part([box_]).expect("a part");
    for m in [&p, &third] {
        assert!(!m.store().exists(wall) && m.is_alone(house));
        for x in [house, shelf, box_] {
            assert_eq!(m.places().cell(x), w.places().cell(x));
        }
    }
}

/// The house's place is taken out and is on its way again, and a box in another place stays with the shelf under it: the shelf lies where it does for everybody all the while. Once the place is back
/// nothing is missing. If its wall was deleted since, the house is as large as without it then, whether whoever gives the place has that already or it is done here again. Red with nothing missing in
/// a world of which everybody has everything, and with what was missing once missing for good.
#[test]
fn a_house_keeps_its_size_until_its_place_is_back() {
    let keys = TestKeys::new(1, 1);
    let House { w, mut a, house, wall, shelf, box_ } = house_of(&keys);
    let mut q = w.clone();
    let went = q.unload([house]).expect("taken");
    assert!(went.contains(&wall) && !went.contains(&house) && !went.contains(&shelf));
    assert!(q.is_alone(house));
    for x in [house, shelf, box_] {
        assert_eq!(q.places().cell(x), w.places().cell(x));
    }
    let same = |m: &World, w: &World, what: &str| {
        assert!(m.alone().is_empty(), "{what}: {:?}", m.alone());
        assert_eq!(m.places().cell(house), w.places().cell(house), "{what}");
        assert_eq!(m.root_hash_anew(pe_seams::DomainId(0)), w.root_hash_anew(pe_seams::DomainId(0)), "{what}");
    };
    let mut back = q.clone();
    back.put_in(&w, &w.units([house])).expect("the same registry");
    same(&back, &w, "as it was");
    let mut later = w.clone();
    let e = edit(&mut a, &tx(vec![deletes(wall)]));
    assert!(matches!(apply(&mut later, &e), Outcome::Applied { .. }));
    let mut back = q.clone();
    let mut ids = later.units([house]);
    ids.insert(wall);
    back.put_in(&later, &ids).expect("the same registry");
    same(&back, &later, "without its wall");
    let mut back = q;
    back.put_in(&w, &w.units([house])).expect("the same registry");
    assert!(matches!(apply(&mut back, &e), Outcome::Applied { .. }));
    same(&back, &later, "its wall deleted again");
}

/// A box lies on the largest part of a house, a wall far out, and whoever has just the box doesn't have the house's shelf. A part
/// larger still is hung on the house: they know which cell the house lies in then. The wall is deleted: they have the same
/// answer as everybody at once, and the box is as sure as before. How large the house is without its wall, they can't tell, so
/// that is a guess, and so is the small cell it lies in now, if they have that one. Red with the rest of the house waited for, with
/// the house taken for as large as before, with no guess, and with only the cell it lay in opened.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn a_house_that_lost_its_largest_part_is_a_guess_to_whoever_lacks_the_rest() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let solid = |size| row(Collider { kind: shape_kind::BOX, size, ..Collider::default() });
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    let ops = vec![
        makes(0, Target::Root, at(405.0, 405.0), vec![body(body_kind::STATIC)]),
        makes(1, Target::New(0), Transform::local([1.0, 0.0, 0.0]), vec![solid([0.5; 3])]),
        makes(2, Target::New(0), Transform::local([40.0, 0.0, 0.0]), vec![solid([0.1, 2.0, 5.0])]),
        makes(3, Target::New(2), Transform::local([0.0, 2.1, 0.0]), vec![body(body_kind::DYNAMIC), solid([0.1; 3])]),
    ];
    let made = done(&mut w, &mut a, ops);
    let [house, shelf, wall, box_] = made[..] else { panic!("{made:?}") };
    give_range(&mut w);
    let p = holding(&w, box_);
    assert!(p.store().exists(wall) && !p.store().exists(shelf) && p.is_alone(house));
    let both = |e: &SignedEntry| {
        let (mut w, mut p) = (w.clone(), p.clone());
        let said = apply(&mut w, e);
        assert!(matches!(said, Outcome::Applied { .. }), "{said:?}");
        assert_eq!(apply(&mut p, e), said);
        (w, p)
    };
    let hall = makes(0, Target::Existing(house), Transform::local([0.0; 3]), vec![solid([200.0; 3])]);
    let (there, here) = both(&edit(&mut a, &tx(vec![hall])));
    assert!(there.places().cell(house) != w.places().cell(house) && here.open().is_empty());
    assert_eq!(here.places().cell(house), there.places().cell(house));

    let gone = edit(&mut a, &tx(vec![Op::Delete { id: Target::Existing(wall) }]));
    let (there, here) = both(&gone);
    let said = apply(&mut w.clone(), &gone);
    assert_ne!(there.places().cell(house), w.places().cell(house));
    let lay = w.places().cell(house).expect("a cell");
    assert!(here.open().things.is_empty() && here.open().cells.contains_key(&lay) && here.same_object(&there, house));
    let cell = there.places().cell(box_).expect("a cell");
    assert!(here.same_object(&there, box_) && matches!(here.cell_hash(&cell), CellHash::Is(_)));
    assert_eq!(here.cell_hash(&cell), there.cell_hash(&cell));
    // By its shelf, it lies in a cell between that of its topmost object alone and the one it lay in.
    let now = there.places().cell(house).expect("a cell");
    let own = w.places().cell(box_).expect("a cell").level;
    assert!(
        own < now.level && now.level < lay.level,
        "the topmost one alone is as small as the box: {own}, {now:?}, {lay:?}"
    );
    let mut p = p.clone();
    let mut map = p.here().clone();
    map.set(now, Known { state: CellState::Whole { since: Frame(0) }, within: false });
    p.set_here(map);
    assert_eq!(p.cell_hash(&now), w.cell_hash(&now));
    assert_eq!(apply(&mut p, &gone), said);
    assert!(matches!(p.cell_hash(&now), CellHash::Open(_)), "they don't have it in there");

    // It comes in as it is by now, without the house for once. A script moves the house on: where it may lie then is a guess, too, but
    // not that place again, which hasn't got it.
    p.close_cells(&[(now, false)].into());
    p.follow_open();
    assert!(!p.open().cells.contains_key(&now));
    let mut there = w.clone();
    assert_eq!(apply(&mut there, &gone), said);
    let far = at(1405.0, 405.0);
    for m in [&mut there, &mut p] {
        m.logic_stage(|s, _, _, _, _| s.insert(house, far).expect("moved"));
        let report = LogicReport { written: vec![(Transform::ID, house)], ..LogicReport::default() };
        m.after_logic(Frame(3), &report);
        m.follow_open();
    }
    assert!(!p.open().things.contains_key(&house), "that it was moved is no guess");
    let real = there.places().cell(house).expect("a cell");
    assert!(real != now && p.open().cells.contains_key(&real), "{real:?}: {:?}", p.open());
}

/// Two boxes lie on two walls of a house, and whoever has just these lacks its shelf. The larger wall goes, and then the cell the house
/// lay in. The other wall goes: how large the house is is a guess still, and it may lie in a smaller cell now than it might
/// before. Red with the first guess told by the cell that is open, which is gone by then.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn how_large_a_house_is_stays_a_guess() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let solid = |size| row(Collider { kind: shape_kind::BOX, size, ..Collider::default() });
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    let loose = || vec![body(body_kind::DYNAMIC), solid([0.1; 3])];
    let ops = vec![
        makes(0, Target::Root, at(405.0, 405.0), vec![body(body_kind::STATIC)]),
        makes(1, Target::New(0), Transform::local([1.0, 0.0, 0.0]), vec![solid([0.5; 3])]),
        makes(2, Target::New(0), Transform::local([40.0, 0.0, 0.0]), vec![solid([0.5; 3])]),
        makes(3, Target::New(0), Transform::local([0.0, 0.0, 10.0]), vec![solid([0.5; 3])]),
        makes(4, Target::New(2), Transform::local([0.0, 0.7, 0.0]), loose()),
        makes(5, Target::New(3), Transform::local([0.0, 0.7, 0.0]), loose()),
    ];
    let made = done(&mut w, &mut a, ops);
    let [house, shelf, first, second, one, two] = made[..] else { panic!("{made:?}") };
    give_range(&mut w);
    let mut p = holding_all(&w, &[one, two]);
    assert!(!p.store().exists(shelf) && p.is_alone(house));
    let lay = w.places().cell(house).expect("a cell");
    let before = w.clone();
    let gone = [first, second].map(|x| edit(&mut a, &tx(vec![Op::Delete { id: Target::Existing(x) }])));
    let said = apply(&mut w, &gone[0]);
    assert!(matches!(said, Outcome::Applied { .. }) && apply(&mut p, &gone[0]) == said);
    p.close_cells(&[(lay, false)].into());
    assert!(!p.open().cells.contains_key(&lay));
    // Whoever gets the second box from here learns that it is one, and whoever has the house is sure.
    let mut third = p.part([two]).expect("a part");
    assert_eq!(third.open().sizes.keys().copied().collect::<Vec<_>>(), [house]);
    third.put_in(&w, &w.units([house])).expect("put in");
    assert!(third.open().sizes.is_empty() && !third.is_alone(house));
    // Ben has just the other box, and no verdict on what went, so he takes the size he knows for right. Whichever of them gets the
    // box from the other, it's a guess.
    let mut ben = holding(&before, two);
    assert!(matches!(apply(&mut ben, &gone[0]), Outcome::NotHere { .. }) && ben.open().sizes.is_empty());
    let mut ana = holding(&before, one);
    assert!(apply(&mut ana, &gone[0]) == said && ana.open().sizes.contains_key(&house));
    for (mut to, from) in [(ana.clone(), &ben), (ben.clone(), &ana)] {
        to.put_in(from, &from.units([house, two])).expect("put in");
        assert!(to.is_alone(house) && to.open().sizes.contains_key(&house), "{:?}", to.open());
        assert_eq!(to.alone()[&house], lay.level);
        assert!(to.open().cells.contains_key(&w.places().cell(house).expect("a cell")));
    }
    let said = apply(&mut w, &gone[1]);
    assert!(matches!(said, Outcome::Applied { .. }) && apply(&mut p, &gone[1]) == said);
    let real = w.places().cell(house).expect("a cell");
    assert!(p.open().cells.contains_key(&real), "{real:?}: {:?}", p.open());
}

/// Whoever has just the box on a house doesn't hear that the largest part of the house was deleted elsewhere: they have nothing of
/// that. Then the cell comes in that the house lay in. It isn't in there, so it is smaller by now, and doesn't count in that
/// cell here either. Red with the level kept that was once known.
#[test]
fn a_house_that_isn_t_in_its_cell_has_another_size() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let solid = |size| row(Collider { kind: shape_kind::BOX, size, ..Collider::default() });
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    let ops = vec![
        makes(0, Target::Root, at(405.0, 405.0), vec![body(body_kind::STATIC)]),
        makes(1, Target::New(0), Transform::local([1.0, 0.0, 0.0]), vec![solid([0.5; 3])]),
        makes(2, Target::New(0), Transform::local([100.0, 0.0, 0.0]), vec![solid([0.1, 2.0, 5.0])]),
        makes(3, Target::New(1), Transform::local([0.0, 1.0, 0.0]), vec![body(body_kind::DYNAMIC), solid([0.1; 3])]),
    ];
    let made = done(&mut w, &mut a, ops);
    let [house, _, gate, box_] = made[..] else { panic!("{made:?}") };
    give_range(&mut w);
    let mut p = holding(&w, box_);
    let (lay, cell) = (w.places().cell(house).expect("a cell"), w.places().cell(box_).expect("a cell"));
    let gone = edit(&mut a, &tx(vec![Op::Delete { id: Target::Existing(gate) }]));
    assert!(matches!(apply(&mut w, &gone), Outcome::Applied { .. }));
    assert_eq!(apply(&mut p, &gone), Outcome::NotHere { needs: vec![Needs::Object(gate)] });
    assert!(w.places().cell(house) != Some(lay) && p.places().cell(house) == Some(lay));

    let came = [(lay, false)];
    let ids = &w.units(w.things_in(&came)) | &w.gone_in(&came);
    p.put_in(&w, &ids).expect("put in");
    let mut map = p.here().clone();
    map.set(lay, Known { state: CellState::Whole { since: Frame(1) }, within: false });
    p.set_here(map);
    p.close_cells(&came.into());
    p.follow_open();
    for c in [lay, cell] {
        assert_eq!(p.cell_hash(&c), w.cell_hash(&c), "{c:?}: {:?}", p.open());
    }
    assert!(p.is_alone(house) && p.places().cell(house).is_some_and(|c| !p.here().has(&c)));
}

/// A plain group with another one in it, which has no place of its own, is deleted and comes back. The inner one, from a place that
/// stood still since before, is let go, and stands where it did. Red with a place given only to what is let go at once.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn a_group_from_an_old_place_gets_one_too() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let ops = vec![
        makes(0, Target::Root, at(405.0, 405.0), vec![]),
        Op::Create { new: 1, parent: Target::New(0), index: None, rows: vec![] },
        makes(2, Target::New(1), Transform::local([0.3, 0.0, 0.0]), vec![row(lamp())]),
    ];
    let [outer, inner, light] = done(&mut w, &mut a, ops)[..] else { panic!("three") };
    give_range(&mut w);
    let mut now = w.clone();
    done(&mut now, &mut a, vec![Op::Delete { id: Target::Existing(outer) }]);
    assert!(now.store().parent(inner).is_none() && now.store().parent(light) == Some(inner));
    done(&mut now, &mut a, vec![Op::Undelete { id: outer }]);
    // The outer one as it is now, the others as they were.
    let mut late = around(&now, oid(10));
    late.put_in(&w, &w.units([inner, light])).expect("put in");
    late.put_in(&now, &now.units([outer])).expect("put in");
    assert_eq!(late.store().parent(inner), Some(outer));
    late.free_late(&[outer, inner, light], |x| if x == outer { 100 } else { 0 });
    assert!(late.store().exists(outer) && late.store().parent(inner).is_none());
    for x in [inner, light] {
        assert!(late.store().world_transform(x).is_some());
        assert_eq!(late.store().world_transform(x), now.store().world_transform(x));
        assert_eq!(late.store().get::<Transform>(x), now.store().get::<Transform>(x));
    }
    assert_eq!(late.store().world_transform(light), w.store().world_transform(light));
}

/// A crate on a car lies in a smaller cell than the car. Wherever one of them takes part, so does the other. Red with each one's own
/// cell alone, and with the car's alone.
#[test]
fn what_comes_along_takes_part_wherever_that_is() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(0, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let solid = |size| row(Collider { kind: shape_kind::BOX, size, ..Collider::default() });
    let moves = || row(RigidBody::DYNAMIC_DEFAULT);
    let ops = vec![
        makes(0, Target::Root, at(5.0, 5.0), vec![moves(), solid([3.0; 3])]),
        makes(1, Target::New(0), Transform::local([0.0, 3.1, 0.0]), vec![moves(), solid([0.1; 3])]),
    ];
    let [car, crate_] = done(&mut w, &mut a, ops)[..] else { panic!("two") };
    let places = w.places();
    let large = places.cell(car).expect("a cell");
    assert_ne!(places.cell(crate_), Some(large));
    for (car_stood, crate_stood) in [(100, 30), (30, 100)] {
        let stood = |c: &CellKey| if *c == large { car_stood } else { crate_stood };
        let steps = w.took_part(&places, [car, crate_], stood);
        assert_eq!(steps, [(car, Some(100)), (crate_, Some(100))].into(), "{car_stood}, {crate_stood}");
    }
}

/// A place is put back to how it was, with a house on which loose things hang by now, in cells of their own. Nobody waits for who
/// has them: whoever has one lets it hang nowhere, as in the whole world, also if its place goes on only later. The house
/// was smaller now than it was then, and could move: all it is made of comes with it, so everybody knows how large it is. Red
/// with the lists of what is taken out asked for, with a tray that lost its house, and of which not all is here, taken for right,
/// and with a house that is brought as another refused, or taken for as large as with its tray.
#[test]
fn a_house_is_put_back_whatever_hangs_on_it_elsewhere() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    w.set_member(keys.key(0), perm::ADMIN | perm::EDITOR);
    let solid = |size| row(Collider { kind: shape_kind::BOX, size, ..Collider::default() });
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    let far = |x: f64| Transform::local([x, 0.0, 0.0]);
    let ops = vec![
        makes(0, Target::Root, at(405.0, 405.0), vec![body(body_kind::STATIC), solid([0.5; 3])]),
        makes(1, Target::New(0), far(300.0), vec![body(body_kind::DYNAMIC), solid([0.1; 3])]),
        makes(2, Target::New(0), far(600.0), vec![solid([0.5; 3])]),
        makes(3, Target::New(2), far(20.0), vec![solid([0.5; 3])]),
        makes(4, Target::New(2), far(-1.0), vec![body(body_kind::DYNAMIC), solid([0.1; 3])]),
    ];
    let made = done(&mut w, &mut a, ops);
    let [house, box_, tray, sign, cup] = made[..] else { panic!("{made:?}") };
    give_range(&mut w);
    let mut parts = [house, box_, cup].map(|x| holding(&w, x));
    let (first, old) = ([&parts[..], &[holding(&w, oid(10))]].concat(), parts[1].clone());
    let was = w.clone();
    assert!(!parts[0].store().exists(box_) && !parts[1].store().exists(sign) && !parts[2].store().exists(sign));
    let back = Op::Bring {
        id: house,
        parent: Target::Root,
        index: None,
        creator: keys.key(0),
        made: 0,
        rows: vec![row(at(455.0, 405.0)), body(body_kind::DYNAMIC), solid([2.0; 3])],
    };
    // What else the edit does to the house it brought is about that one alone, also for whoever had none.
    let moved = Op::SetRow { id: Target::Existing(house), row: row(at(465.0, 405.0)) };
    let hung = Op::Reparent { id: Target::Existing(house), parent: Target::Root, index: None, keep_world: true };
    for then in [moved, hung] {
        let e = edit(&mut a, &tx(vec![back.clone(), then]));
        let mut there = was.clone();
        let said = apply(&mut there, &e);
        assert!(matches!(said, Outcome::Applied { .. }), "{said:?}");
        for p in &first {
            let mut p = p.clone();
            assert_eq!(apply(&mut p, &e), said);
            assert!(p.same_object(&there, house));
        }
    }
    let bring = edit(&mut a, &tx(vec![back]));
    let cell = at_pos(455.0, 405.0).cell(SITE).expect("a cell");
    let calls = input(&mut a, &Input::Calls(Calls { by: bring.id(), cells: vec![cell], ids: vec![house] }));
    for e in [&bring, &calls] {
        let there = apply(&mut w, e);
        assert!(matches!(there, Outcome::Applied { .. }), "{there:?}");
        for p in &mut parts {
            assert_eq!(apply(p, e), there);
        }
    }
    assert!([box_, tray].iter().all(|&x| w.store().parent(x).is_none()) && w.store().parent(cup) == Some(tray));
    for (p, x) in parts.iter().zip([house, box_, cup]) {
        assert!(p.same_object(&w, x) && p.same_object(&w, house), "{x:?}");
        assert_eq!(p.places().cell(house), w.places().cell(house), "{x:?}");
        // The tray is a thing of its own now, and how large it is with its sign, whoever has just the cup can't tell.
        assert_eq!(p.open().things.contains_key(&tray), x == cup, "{:?}", p.open());
    }
    // The box's place stood still meanwhile.
    let mut later = around(&w, oid(10));
    later.put_in(&old, &old.units([box_])).expect("put in");
    assert_eq!(later.store().parent(box_), Some(house));
    later.call_late(&[house, box_], 0);
    assert!(!later.store().exists(house) && later.store().object_rows(box_) == w.store().object_rows(box_));
}

/// Somebody hangs a crate from far away on the shelf of a house, the first loose thing there. Whoever has the house and not the
/// crate can't tell, and all that got the mark is a guess for them, the house above the shelf too, until its real state comes.
/// Red with only what is below the shelf opened: they would keep the house without its mark.
#[test]
fn what_may_have_got_a_mark_is_a_guess() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let body = |kind| row(RigidBody { kind, ..RigidBody::default() });
    let ops = vec![
        makes(0, Target::Root, at(405.0, 405.0), vec![body(body_kind::STATIC)]),
        makes(1, Target::New(0), Transform::local([0.5, 0.0, 0.0]), vec![row(lamp())]),
        makes(2, Target::Root, at(5.0, 805.0), vec![body(body_kind::DYNAMIC)]),
    ];
    let made = done(&mut w, &mut a, ops);
    let [house, shelf, crate_] = made[..] else { panic!("{made:?}") };
    let mut p = around(&w, house);
    let cell = w.places().cell(house).expect("a cell");
    let (id, parent) = (Target::Existing(crate_), Target::Existing(shelf));
    let hang = edit(&mut a, &tx(vec![Op::Reparent { id, parent, index: None, keep_world: true }]));
    assert!(matches!(apply(&mut w, &hang), Outcome::Applied { .. }));
    assert!(w.may_have_more(house) && w.may_have_more(shelf));
    assert_eq!(apply(&mut p, &hang), Outcome::NotHere { needs: vec![Needs::Object(crate_)] });
    assert!(!p.same_object(&w, house));
    assert!([house, shelf].iter().all(|x| p.open().things.contains_key(x)), "{:?}", p.open());
    assert!(matches!(p.cell_hash(&cell), CellHash::Open(_)));
}

/// A sun is on every machine. What hangs below it isn't. Red with a sun that takes things along as a lamp does.
#[test]
fn a_sun_takes_nothing_along() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let light = Light { kind: light_kind::DIRECTIONAL, ..Light::default() };
    let sun = done(&mut w, &mut a, vec![makes(0, Target::Root, at(0.0, 0.0), vec![row(light)])])[0];
    let house = makes(0, Target::Existing(sun), Transform::local([5.0, 0.0, 405.0]), vec![row(lamp())]);
    let house = done(&mut w, &mut a, vec![house])[0];
    assert!(w.units([sun]).into_iter().eq([sun]) && w.may_have_more(sun));
    let places = w.places();
    assert_ne!(places.cell(house), places.cell(sun));
    // Below a house it is a part of the house, and the house takes it along.
    let inside =
        done(&mut w, &mut a, vec![makes(0, Target::Existing(house), Transform::IDENTITY, vec![row(light)])])[0];
    assert_eq!(w.places().cell(inside), w.places().cell(house));
    assert!(!w.may_have_more(house));
}

/// An import with two fixed bodies and a loose one, said to be one thing, comes out with its cell and goes in on another machine
/// as it was. Red without `OneThing` among what takes things along.
#[test]
fn an_import_of_several_bodies_comes_whole() {
    let keys = TestKeys::new(1, 1);
    let (mut w, mut a) = (world(1, &[keys.key(0)]), EntryBuilder::new(&keys, 0));
    let body = |kind| vec![row(RigidBody { kind, ..RigidBody::default() })];
    let wall = |n: u32, kind| makes(n, Target::New(0), Transform::local([f64::from(n), 0.0, 0.0]), body(kind));
    let top = makes(0, Target::Root, at(405.0, 5.0), vec![row(OneThing::default())]);
    let ops = vec![top, wall(1, body_kind::STATIC), wall(2, body_kind::STATIC), wall(3, body_kind::DYNAMIC)];
    let made = done(&mut w, &mut a, ops);
    assert_eq!(w.units([made[1]]), made[..3].iter().copied().collect());
    assert!(w.may_have_more(made[0]), "a loose one");
    let d = pe_seams::DomainId(0);
    let whole = w.root_hash(d);
    let taken = w.part(made.iter().copied()).expect("a part");
    let mut less = w.clone();
    let went = less.unload(made.iter().copied()).expect("taken");
    assert_eq!(went, made.iter().copied().collect());
    less.put_in(&taken, &went).expect("put in");
    assert_eq!((less.root_hash(d), less.root_hash_anew(d)), (whole, whole));
}
