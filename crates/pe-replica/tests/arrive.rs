//! A player's body comes in on the real replica (world-model.md 8.2a): the physics says whether it has room and gets there, before
//! the entry is applied. On the plane, with walls.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, Frame, Hash, HostTime, LineId, MemberKey, ObjectId, Offset, Pos, Replica, SignedEntry,
};
use pe_sim::Transform;
use pe_world::arrive::Arrive;
use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, GENESIS, Input, PlayerKind, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const K: u64 = 8;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

fn member(i: usize) -> MemberKey {
    keys().key(i)
}

/// An admin at the first slot and an editor at the second, 0.6 m along x.
fn plane(kind: PlayerKind) -> World {
    let s = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"none".to_vec(),
        members: vec![(member(0), perm::ADMIN | perm::EDITOR), (member(1), perm::EDITOR)],
    };
    let mut w = m1_session(&s, BlobStore::default()).expect("the plane");
    w.set_player_kind(kind);
    w
}

fn pos(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

/// Something fixed: a box, with its half-extents.
fn wall(w: &mut World, id: u128, at: Pos, half: [f32; 3]) {
    let id = ObjectId::from_u128(id);
    w.create(id, None, MemberKey::LOGIC, GENESIS).expect("a box");
    w.insert(id, Transform::at(at)).expect("its place");
    w.insert(id, RigidBody { kind: body_kind::STATIC, ..RigidBody::STATIC_DEFAULT }).expect("its body");
    w.insert(id, Collider { kind: shape_kind::BOX, size: half, ..Collider::default() }).expect("its shape");
}

fn replica_of(world: World) -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica")
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }
}

impl EntrySource for Source {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
}

fn input(b: &mut EntryBuilder, at: u64, i: &Input) -> SignedEntry {
    b.next(Class::Input, Frame(at), Bytes::from(i.encode()))
}

fn anew(place: Option<Pos>) -> Input {
    Input::Arrive(Arrive::Anew { place, heading: 0 })
}

fn builder(i: usize) -> EntryBuilder {
    EntryBuilder::on_line(&keys(), i, LINE)
}

fn feet(r: &ReplicaImpl<PeWorld>, i: usize) -> Option<Pos> {
    let w = r.world().world();
    w.store().world_transform(w.body_of(member(i))?).map(|t| t.pos)
}

/// How far apart on the floor.
fn apart(a: Pos, b: Pos) -> f64 {
    let d = (a - b).0;
    (d[0] * d[0] + d[2] * d[2]).sqrt()
}

/// An away body comes back a little further on, but not on the other side of a wall, however thin. Then it wakes where it stood.
#[test]
fn nobody_wakes_behind_a_wall() {
    for kind in [PlayerKind::Walked, PlayerKind::Physical] {
        for thick in [None, Some(0.5f32), Some(0.005)] {
            let mut w = plane(kind);
            let body = w.body_of(member(1)).expect("a body");
            let at = pos(0.6, 0.0, 1.5);
            if let Some(t) = thick {
                wall(&mut w, 0xA, pos(0.6, 1.5, 1.5 + 0.45 + f64::from(t) / 2.0), [2.0, 1.5, t / 2.0]);
            }
            let (mut s, mut b) = (Source::default(), builder(1));
            s.add(input(&mut b, 2, &Input::Away { body }));
            let there = pos(0.6, 0.0, 2.4);
            s.add(input(&mut b, 70, &Input::Arrive(Arrive::Wakes { body, place: Some(there), heading: 0 })));
            let mut r = replica_of(w);
            r.advance(Frame(69), &mut s);
            assert!(apart(feet(&r, 1).expect("a body"), at) < 0.05);
            r.advance(Frame(80), &mut s);
            let went = apart(feet(&r, 1).expect("a body"), at);
            let far = if thick.is_some() { 0.0 } else { 0.9 };
            assert!((went - far).abs() < 0.05, "{kind:?}, {thick:?}: {went}");
            assert_eq!((r.world().world().body_of(member(1)), r.faults()), (Some(body), 0));
            assert!(r.physics().has_body(body));
        }
    }
}

/// An admin comes in where they chose. In a wall there is no room, and no body; beside somebody who stands there there is. Their
/// earlier body is gone from the physics too.
#[test]
fn an_admin_comes_in_where_there_is_room() {
    let chosen = pos(12.0, 0.0, 4.0);
    let old = plane(PlayerKind::Walked).body_of(member(0)).expect("a body");
    let run = |w: World, before: Vec<SignedEntry>, b: &mut EntryBuilder, place: Option<Pos>| {
        let mut s = Source::default();
        before.into_iter().for_each(|e| s.add(e));
        s.add(input(b, 20, &anew(place)));
        let mut r = replica_of(w);
        r.advance(Frame(30), &mut s);
        assert_eq!((r.faults(), r.physics().has_body(old)), (0, false));
        r
    };
    let r = run(plane(PlayerKind::Walked), vec![], &mut builder(0), Some(chosen));
    assert!(apart(feet(&r, 0).expect("a body"), chosen) < 0.01);
    let new = ObjectId::body(LINE, member(0), 0, Frame(20));
    assert!(r.world().world().body_of(member(0)) == Some(new) && r.physics().has_body(new));

    let mut w = plane(PlayerKind::Walked);
    wall(&mut w, 0xA, pos(12.0, 1.0, 4.0), [2.0, 1.0, 2.0]);
    let r = run(w, vec![], &mut builder(0), Some(chosen));
    assert_eq!(feet(&r, 0), None, "inside a wall");

    let there = pos(0.6, 0.0, 1.5);
    let r = run(plane(PlayerKind::Walked), vec![], &mut builder(0), Some(there));
    let d = apart(feet(&r, 0).expect("a body"), there);
    assert!((0.45..2.0).contains(&d), "beside the other player: {d}");
}

/// Beside the place counts only where nothing stands between: with a wall on one side it is the other one.
#[test]
fn beside_is_on_this_side_of_the_wall() {
    let mut w = plane(PlayerKind::Walked);
    // The other player stands at 0.6 m; behind a thin wall at 0.95 m there would be room.
    wall(&mut w, 0xA, pos(0.95, 1.5, 1.5), [0.005, 1.5, 6.0]);
    let (mut s, mut b) = (Source::default(), builder(0));
    s.add(input(&mut b, 20, &anew(Some(pos(0.6, 0.0, 1.5)))));
    let mut r = replica_of(w);
    r.advance(Frame(30), &mut s);
    let x = (feet(&r, 0).expect("a body") - Pos::ORIGIN).0[0];
    assert!(x < 0.95 - 0.2, "{x}");
}

/// At the arrival spot a body always comes in, though everything around it is built over.
#[test]
fn the_arrival_spot_never_fails() {
    let mut w = plane(PlayerKind::Walked);
    wall(&mut w, 0xA, pos(1.2, 1.0, 1.5), [0.2, 1.0, 4.0]);
    let (mut s, mut b) = (Source::default(), builder(0));
    s.add(input(&mut b, 20, &anew(None)));
    let mut r = replica_of(w.clone());
    r.advance(Frame(19), &mut s);
    let spot = r.world().world().join_spawn();
    r.advance(Frame(21), &mut s);
    assert!(apart(feet(&r, 0).expect("a body"), spot) < 2.1);
    // Nowhere at all within two metres.
    wall(&mut w, 0xB, pos(1.2, 1.0, 1.5), [4.0, 1.0, 4.0]);
    let (mut s, mut b) = (Source::default(), builder(0));
    s.add(input(&mut b, 20, &anew(None)));
    let mut r = replica_of(w);
    r.advance(Frame(21), &mut s);
    assert!(apart(feet(&r, 0).expect("a body"), spot) < 0.6, "whatever is in the way");
}

/// In a domain of which everybody has a part, player 1 comes in anew, standing still, 0.9 m from the arrival spot. Something of 10 cm is
/// no obstacle, at that place or 2 m from it, also on a machine that has it; another doesn't have it and knows of nothing that
/// small. Half a metre is one for both: they put the body beside it, in the same place. Red with small things asked of the physics.
#[test]
fn small_things_are_no_obstacle_where_not_everybody_has_them() {
    use pe_seams::presence::Going;
    use pe_world::components::SimSize;
    use pe_world::here::Here;
    // Cells of 8 m, the smallest that count.
    const LEAST: i32 = pe_seams::presence::ORDINARY - 2;
    for (half, x) in [(0.05f32, 0.0), (0.05, 2.0), (0.25, 0.0)] {
        let mut w = plane(PlayerKind::Walked);
        w.set_sim_range(1).expect("a range");
        let spot = w.join_spawn();
        let place = spot.checked_add(Offset([0.0, 0.0, 0.9])).expect("in range");
        let thing = ObjectId::from_u128(0xA);
        wall(&mut w, 0xA, place.checked_add(Offset([x, 1.0, 0.0])).expect("in range"), [half; 3]);
        w.insert(thing, SimSize { metres: 2.0 * f64::from(half) }).expect("a size");
        let small = w.places().cell(thing).expect("a cell").level < LEAST;
        assert_eq!(small, half < 0.1);
        let mut part =
            w.part(w.store().objects().filter(|o| !small || *o != thing).collect::<Vec<_>>()).expect("a part");
        part.set_here(Here::only_from(LEAST));
        let came = [w, part].map(|w| {
            let (mut s, mut b, mut other) = (Source::default(), builder(1), builder(0));
            let centres = Going { at: spot, speed: 0.0, scale: 1.0 }.signs(None, Frame(2), 60).expect("a place");
            let here = Input::Present { centres, jumps: false, angle: None };
            s.add(input(&mut b, 2, &here));
            s.add(input(&mut other, 2, &here));
            s.add(input(&mut b, 20, &anew(Some(place))));
            let mut r = replica_of(w);
            r.ask_who_tells(Arc::new(|_, _, _| true));
            r.advance(Frame(21), &mut s);
            assert_eq!(r.faults(), 0, "{half}, {x}");
            let new = ObjectId::body(LINE, member(1), 0, Frame(20));
            assert_eq!(r.world().world().body_of(member(1)), Some(new), "{half}, {x}");
            feet(&r, 1).expect("a body")
        });
        let far = came.map(|at| apart(at, place));
        match (small, x == 0.0) {
            // Whoever has it steps out of it at once.
            (true, true) => assert!(far[0] < 0.4 && far[1] < 0.01, "{far:?}"),
            (true, false) => assert!(far[0] < 0.01 && came[0] == came[1], "{far:?}"),
            (false, _) => assert!((0.55..2.0).contains(&far[0]) && came[0] == came[1], "{far:?}"),
        }
    }
}

/// An arrival that comes late gives the same world as one in time: the physics is asked at its frame.
#[test]
fn a_late_arrival_gives_the_same_world() {
    let entries = || {
        let (mut a, mut b) = (builder(0), builder(1));
        [input(&mut a, 20, &anew(Some(pos(0.6, 0.0, 1.5)))), input(&mut b, 24, &anew(None))]
    };
    let run = |late: bool| {
        let (mut s, mut r) = (Source::default(), replica_of(plane(PlayerKind::Walked)));
        if late {
            r.advance(Frame(40), &mut s);
        }
        entries().into_iter().for_each(|e| s.add(e));
        r.advance(Frame(60), &mut s);
        assert_eq!(r.faults(), 0);
        (feet(&r, 0), feet(&r, 1), r.grid_root(Frame(56)))
    };
    let (late, at_once) = (run(true), run(false));
    assert!(at_once.0.is_some() && at_once.1.is_some() && at_once.2.is_some());
    assert_eq!(late, at_once);
}
