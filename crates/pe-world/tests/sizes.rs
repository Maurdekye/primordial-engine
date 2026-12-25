//! How large a thing may count as, and be, where everybody has only a part of the world (world-model.md 3.5): one can always
//! get away from anything.

use bytes::Bytes;
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Outcome, Reason};
use pe_sim::{Component, Transform};
use pe_world::components::{
    BuiltinMesh, Collider, Light, OneThing, Renderer, RigidBody, SimSize, body_kind, light_kind, shape_kind,
};
use pe_world::content::Content;
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::test_util::{everywhere, give_range};
use pe_world::walk::ALL_FROM;
use pe_world::{BlobStore, GENESIS, World, perm};

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn on(x: ObjectId) -> Target {
    Target::Existing(x)
}

fn at(x: f64, z: f64) -> Transform {
    Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.0, z])).expect("in range"))
}

fn far(x: f64) -> Transform {
    Transform::local([x, 0.0, 0.0])
}

fn row<T: Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

fn cube(half: f32) -> Collider {
    Collider { kind: shape_kind::BOX, size: [half; 3], ..Collider::default() }
}

fn body(kind: u32) -> RigidBody {
    RigidBody { kind, ..RigidBody::default() }
}

fn scaled(t: Transform, by: f32) -> Transform {
    Transform { scale: [by; 3], ..t }
}

struct Game {
    w: World,
    by: EntryBuilder,
    me: MemberKey,
}

impl Game {
    /// An empty domain of one admin, who has all of it.
    fn new() -> Game {
        let keys = TestKeys::new(1, 1);
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        w.create(oid(1), None, keys.key(0), GENESIS).expect("made");
        w.set_access(oid(1), pe_world::components::Access::default()).expect("the settings");
        w.set_member(keys.key(0), perm::ADMIN | perm::EDITOR);
        Game { w, by: EntryBuilder::new(&keys, 0), me: keys.key(0) }
    }

    /// The same where everybody has a part, and nothing may reach farther than 512 m.
    fn in_parts() -> Game {
        Game::with_largest(512)
    }

    fn with_largest(largest: u32) -> Game {
        let mut g = Game::new();
        g.w.set_sim_range_and_largest(2, largest).expect("a range");
        give_range(&mut g.w);
        g
    }

    /// Puts an object there past every rule, as what a domain begins with.
    fn has(&mut self, n: u128, parent: Option<u128>, t: Transform) -> ObjectId {
        self.w.create(oid(n), parent.map(oid), MemberKey::LOGIC, GENESIS).expect("made");
        self.w.insert(oid(n), t).expect("placed");
        self.w.insert(oid(n), SimSize { metres: 1.0 }).expect("sized");
        oid(n)
    }

    fn edit(&mut self, ops: Vec<Op>) -> Outcome {
        let t = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let e = self.by.next(Class::Edit, Frame(1), Bytes::from(t.encode()));
        self.w.apply_edit(Frame(1), &e).0
    }

    /// What it made, by an edit that counts.
    fn does(&mut self, ops: Vec<Op>) -> Vec<ObjectId> {
        let said = self.edit(ops.clone());
        let Outcome::Applied { created, .. } = said else { panic!("{ops:?}: {said:?}") };
        created
    }

    /// That everybody refuses it for its size, and nothing happens.
    fn is_too_wide(&mut self, ops: Vec<Op>, limit: u32) {
        let before = self.w.store().objects().count();
        let said = self.edit(ops.clone());
        assert!(
            matches!(&said, Outcome::Refused { op: None, reason: Reason::TooWide { limit: l, .. } } if *l == limit),
            "{ops:?}: {said:?}"
        );
        assert_eq!(self.w.store().objects().count(), before);
    }

    fn level(&self, x: ObjectId) -> i32 {
        self.w.places().cell(x).expect("a cell").level
    }
}

fn set<T: Component>(x: ObjectId, v: T) -> Op {
    Op::SetRow { id: on(x), row: row(v) }
}

fn make(new: u32, parent: Target, rows: Vec<Row>) -> Op {
    Op::Create { new, parent, index: None, rows }
}

/// A 10 cm ball that says it is as large as can be counts as 64 m, however it came to say so. Red with the number as it is.
#[test]
fn a_number_alone_makes_nothing_be_everywhere() {
    let mut g = Game::in_parts();
    let ball = Collider { kind: shape_kind::SPHERE, size: [0.05, 0.0, 0.0], ..Collider::default() };
    let huge = SimSize { metres: 1.0e300 };
    let made = g.does(vec![make(0, Target::Root, vec![row(at(5.0, 5.0)), row(ball), row(huge)])])[0];
    // 64 m call for cells of 2 km.
    assert_eq!(g.level(made), 1);
    let was = g.has(20, None, at(9.0, 9.0));
    for metres in [65.0, 1.0e6, 1.0e300, f64::MAX] {
        g.w.insert(was, SimSize { metres }).expect("a number");
        assert_eq!(g.level(was), 1, "{metres}");
    }
    assert!(1 < ALL_FROM);
    // What an old file may hold is the usual size.
    for metres in [0.0, -3.0] {
        g.w.insert(was, SimSize { metres }).expect("a number");
        assert_eq!(g.level(was), -5, "{metres}");
    }
}

/// An edit writes any size from the smallest to 64 m, and no other, also where everybody has all. Red without the rule for the row.
#[test]
fn an_edit_sets_a_size_within_bounds() {
    for mut g in [Game::new(), Game::in_parts()] {
        let x = g.has(20, None, at(9.0, 9.0));
        for metres in [0.0, -1.0, 1.0e-300, 64.1, 1.0e300, f64::NAN, f64::INFINITY] {
            let said = g.edit(vec![set(x, SimSize { metres })]);
            assert!(matches!(said, Outcome::Refused { reason: Reason::Invalid { .. }, .. }), "{metres}: {said:?}");
        }
        for metres in [1.0e-6, 0.1, 64.0] {
            g.does(vec![set(x, SimSize { metres })]);
        }
        for metres in [0.0, -1.0] {
            let said = g.edit(vec![make(0, Target::Root, vec![row(at(5.0, 5.0)), row(SimSize { metres })])]);
            assert!(matches!(said, Outcome::Refused { reason: Reason::Invalid { .. }, .. }), "{metres}: {said:?}");
        }
    }
}

/// Whatever makes a thing reach farther than 512 m is refused, and 512 m itself isn't. Red without the look at what hangs below
/// something scaled, and without the one at new things.
#[test]
fn no_edit_makes_a_thing_too_large() {
    let mut g = Game::in_parts();
    let table = g.has(20, None, at(5.0, 5.0));
    let leg = g.has(21, Some(20), far(0.5));
    let loose = g.has(22, Some(20), far(1.0));
    g.w.insert(table, cube(0.5)).expect("solid");
    g.w.insert(leg, cube(0.1)).expect("solid");
    g.w.insert(loose, body(body_kind::DYNAMIC)).expect("a body");
    g.w.insert(loose, cube(0.1)).expect("solid");
    // A mere group with two lamps 600 m apart: each of them is a thing of its own.
    let group = g.has(30, None, at(5.0, 50.0));
    let lamps = [31, 32].map(|n| g.has(n, Some(30), far(if n == 31 { 0.0 } else { 600.0 })));
    for x in lamps {
        g.w.insert(x, Light { kind: light_kind::POINT, ..Light::default() }).expect("a lamp");
    }
    g.w.insert(lamps[0], cube(0.5)).expect("solid");
    g.w.settle_apart_anew();
    let new = |rows: Vec<Row>| make(0, Target::Root, [vec![row(at(5.0, 5.0))], rows].concat());
    let off = Collider { active: 0, ..cube(400.0) };
    let too_wide = [
        vec![set(leg, far(20_000.0))],
        vec![set(leg, cube(400.0))],
        vec![set(leg, off)],
        vec![set(leg, Renderer { mesh: BuiltinMesh::Box.blob(), size: [400.0; 3], ..Renderer::default() })],
        vec![new(vec![row(cube(400.0))])],
        vec![new(vec![row(cube(0.1))]), make(1, Target::New(0), vec![row(far(600.0)), row(cube(0.1))])],
    ];
    for ops in too_wide {
        g.is_too_wide(ops, 512);
    }
    // What makes one thing of a group with others in it, or scales it, is refused before that: nobody can tell what else hangs there.
    for op in [set(group, OneThing::default()), set(group, scaled(at(5.0, 50.0), 2_000.0))] {
        let said = g.edit(vec![op]);
        assert!(matches!(said, Outcome::Refused { reason: Reason::MoreBelow, .. }), "{said:?}");
    }
    // Scaled as a whole, by itself or by what it hangs on. A loose thing on it may be anywhere, so without that one.
    g.does(vec![Op::Delete { id: on(loose) }]);
    g.w.settle_apart_anew();
    g.is_too_wide(vec![set(table, scaled(at(5.0, 5.0), 2_000.0))], 512);
    // A half extent of 295 m makes 511 m to a corner.
    g.does(vec![set(table, cube(295.0))]);
    assert_eq!(g.level(table), ALL_FROM - 1);
}

/// What is too large already is moved, made smaller and deleted, and comes back by an undo; only larger it can't get. Red with every thing above
/// the limit refused.
#[test]
fn what_is_too_large_already_stays_and_shrinks() {
    let mut g = Game::in_parts();
    let ground = g.has(20, None, at(5.0, 5.0));
    g.w.insert(ground, cube(1_000.0)).expect("solid");
    assert_eq!(g.level(ground), 6);
    g.does(vec![set(ground, at(80.0, 5.0))]);
    g.does(vec![set(ground, cube(900.0))]);
    assert_eq!(g.level(ground), 6, "in its true cell");
    g.is_too_wide(vec![set(ground, cube(3_000.0))], 512);
    let copy =
        Op::Copy { source: on(ground), new: 0, parent: Target::Root, index: None, size: 1, of: copied(&g, ground) };
    g.is_too_wide(vec![copy], 512);
    g.does(vec![Op::Delete { id: on(ground) }]);
    g.does(vec![Op::Undelete { id: ground }]);
    g.does(vec![set(ground, cube(1.0))]);
    assert!(g.level(ground) < 0);
    g.is_too_wide(vec![set(ground, cube(900.0))], 512);
}

fn copied(g: &Game, x: ObjectId) -> u128 {
    pe_world::edit::copied_mark(&g.w.store().subtree(x))
}

/// A domain says how large things may be, as the next power of two. Without a word of it they may have any size, and so where
/// everybody has all. Red with a limit by itself.
#[test]
fn a_domain_says_how_large() {
    for (largest, takes, too_much) in
        [(512, 290.0, 300.0), (600, 580.0, 600.0), (2_048, 1_180.0, 1_190.0), (16, 9.0, 9.5)]
    {
        let mut g = Game::with_largest(largest);
        let x = g.has(20, None, at(5.0, 5.0));
        g.does(vec![set(x, cube(takes))]);
        g.does(vec![set(x, cube(0.5))]);
        g.is_too_wide(vec![set(x, cube(too_much))], largest);
    }
    let (mut free, mut all) = (Game::with_largest(0), Game::in_parts());
    let me = all.me;
    everywhere(&mut all.w, &[me]);
    for g in [&mut free, &mut all] {
        assert!(g.w.largest_reach().is_none() || !g.w.in_parts());
        let x = g.has(20, None, at(5.0, 5.0));
        g.does(vec![set(x, cube(5_000.0))]);
        g.does(vec![set(x, scaled(at(5.0, 5.0), 1_000.0))]);
        let check = g.w.script_row_checker();
        assert!(check(Transform::ID, x, bytemuck::bytes_of(&scaled(at(5.0, 5.0), 1.0e6))).is_ok());
        // The number alone never does it.
        let ball = g.has(21, None, at(5.0, 5.0));
        g.w.insert(ball, SimSize { metres: 1.0e300 }).expect("a number");
        assert_eq!(g.level(ball), 1);
    }
}

/// Somebody who has only a box on a house, with the shelf and the house's topmost object below it but not its far wall, comes to
/// the same as whoever has all of it.
#[test]
fn who_has_only_some_of_it_refuses_alike() {
    let mut g = Game::in_parts();
    let house = g.has(20, None, at(5.0, 5.0));
    let shelf = g.has(21, Some(20), far(1.0));
    let wall = g.has(22, Some(20), far(12.0));
    let box_ = g.has(23, Some(21), far(200.0));
    for (x, kind) in [(house, body_kind::STATIC), (box_, body_kind::DYNAMIC)] {
        g.w.insert(x, body(kind)).expect("a body");
    }
    for x in [house, shelf, wall, box_] {
        g.w.insert(x, cube(0.2)).expect("solid");
    }
    g.w.settle_apart_anew();
    let whole = g.w.clone();
    let mut some = whole.part([box_]).expect("the same registry");
    let mut here = pe_world::here::Here::only_from(ALL_FROM);
    let known = pe_world::here::Known { state: pe_world::here::CellState::Whole { since: Frame(1) }, within: false };
    here.set(whole.places().cell(box_).expect("a cell"), known);
    some.set_here(here);
    assert_eq!([house, shelf, wall, box_].map(|x| some.store().exists(x)), [true, true, false, true]);
    let drawn = Renderer { mesh: BuiltinMesh::Box.blob(), size: [400.0; 3], ..Renderer::default() };
    // The shelf can't be moved at all while a loose thing hangs on it.
    for (ops, moves) in [
        (vec![set(shelf, cube(400.0))], false),
        (vec![set(shelf, drawn)], false),
        (vec![set(shelf, far(20_000.0))], true),
    ] {
        let t = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let e = g.by.next(Class::Edit, Frame(1), Bytes::from(t.encode()));
        let said = [&whole, &some].map(|w| w.clone().apply_edit(Frame(1), &e).0);
        let as_it_must = match &said[0] {
            Outcome::Refused { reason: Reason::TooWide { .. }, .. } => !moves,
            Outcome::Refused { reason: Reason::MoreBelow, .. } => moves,
            _ => false,
        };
        assert!(as_it_must, "{said:?}");
        assert_eq!(said[0], said[1]);
    }
}

/// A saved home with a ground too large for its range opens with it, and it can be made smaller.
#[test]
fn a_home_opens_with_what_is_too_large() {
    use pe_world::preset::{HomeAccess, m1_session_home};
    let mut g = Game::new();
    let ground = g.has(20, None, at(5.0, 5.0));
    g.w.insert(ground, cube(1_000.0)).expect("solid");
    g.w.insert(ground, SimSize { metres: 1.0e300 }).expect("a number");
    let home = Content::from_world(&g.w, &[ground], Pos::ORIGIN, None).expect("content");
    let s = home_session();
    let access = HomeAccess { range: 2, largest: 256, ..HomeAccess::default() };
    let (w, left) = m1_session_home(&s, BlobStore::default(), Some(&home), Some(&access)).expect("it opens");
    assert_eq!((w.largest_reach(), left.left.len()), (Some(256), 0));
    let wide = |r: &Collider| r.size == [1_000.0; 3];
    let there = w.store().iter::<Collider>().find(|(_, c)| wide(c)).expect("its ground").0;
    assert!(w.places().cell(there).expect("a cell").level >= ALL_FROM);
    g.w = w;
    give_range(&mut g.w);
    g.is_too_wide(vec![set(there, cube(3_000.0))], 256);
    g.does(vec![set(there, cube(100.0))]);
    assert!(g.level(there) < ALL_FROM);
}

fn home_session() -> pe_world::preset::Session {
    let keys = TestKeys::new(1, 1);
    pe_world::preset::Session {
        line: pe_core::LineId(pe_core::Hash([7; 32])),
        seed: 1,
        preset: pe_world::preset::Preset::Home,
        origin: Pos::ORIGIN,
        rate: pe_seams::SimRate::new(60).expect("60 Hz"),
        gravity: [0.0, -9.81, 0.0],
        agree: vec![0; 32],
        members: vec![(keys.key(0), perm::ADMIN | perm::EDITOR)],
    }
}

/// A script's write fails if its scale alone makes something too large, whatever hangs there; smaller, moved and turned it goes. Red without
/// what hangs below.
#[test]
fn a_script_scales_nothing_past_the_limit() {
    let mut g = Game::in_parts();
    let group = g.has(20, None, at(5.0, 5.0));
    let lamp = g.has(21, Some(20), far(2.0));
    g.w.insert(lamp, cube(0.5)).expect("solid");
    let ground = g.has(30, None, at(5.0, 50.0));
    g.w.insert(ground, cube(1_000.0)).expect("solid");
    let check = g.w.script_row_checker();
    let write = |x, t: Transform| check(Transform::ID, x, bytemuck::bytes_of(&t));
    assert!(write(lamp, scaled(far(2.0), 500.0)).is_ok());
    assert!(write(lamp, scaled(far(2.0), 2_000.0)).expect_err("too large").contains("512 m"));
    assert!(write(group, scaled(at(5.0, 5.0), 2_000.0)).is_err(), "by what it hangs on");
    assert!(write(lamp, far(20.0)).is_ok());
    assert!(write(ground, at(80.0, 50.0)).is_ok() && write(ground, scaled(at(5.0, 50.0), 0.5)).is_ok());
    assert!(write(ground, scaled(at(5.0, 50.0), 1.5)).is_err());
}

/// A script that moves the parts of a thing far apart makes it as large as it likes.
#[test]
#[ignore = "known gap (world-model.md 3.5): of what scripts write only the scale is looked at"]
fn a_script_moves_no_part_too_far_away() {
    let mut g = Game::in_parts();
    let table = g.has(20, None, at(5.0, 5.0));
    let leg = g.has(21, Some(20), far(0.5));
    for x in [table, leg] {
        g.w.insert(x, cube(0.1)).expect("solid");
    }
    let check = g.w.script_row_checker();
    assert!(check(Transform::ID, leg, bytemuck::bytes_of(&far(20_000.0))).is_err());
}
