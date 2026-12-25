//! One small world for each way in which something outside has to do with what is worked out again. In each of them the side that is
//! right about a place has a thing there that is wrong all the same, since something that comes of both sides' actions touches it. Red
//! without that one line of the rule.
//!
//! A row 96 m long: the player of side A is from 0 to 64 m, the one of side B from 32 to 96 m. The boxes lie in cells of 32 m, so the
//! first is A's alone, and what is worked out begins at 32 m. The sorting looks 3 m and an eighth of a cell around whatever B did, so nothing of
//! B's comes below 39 m, or A's place would be worked out from the start. Boxes of half a metre slide on a floor with a friction of 0.6: at v m/s,
//! about v² / 12 metres.

use pe_seams::EntryRef;
use pe_world::components::Active;

use super::*;

const A: usize = 0;
const B: usize = 1;
/// What a box weighs, kg. A light one, so that a player may push many at once.
const MASS: f32 = 6.25;

struct Made {
    w: World,
    by: [EntryBuilder; 2],
    doings: [Vec<SignedEntry>; 2],
    /// The frame at which they meet.
    meet: u64,
}

impl Made {
    fn new() -> Made {
        let keys = TestKeys::new(3, 2);
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
        w.set_input_settings(settings).expect("within what is allowed");
        for m in 0..2 {
            w.set_member(keys.key(m), perm::EDITOR | perm::ADMIN);
        }
        let by = [0, 1].map(|n| EntryBuilder::new(&keys, n));
        let mut m = Made { w, by, doings: Default::default(), meet: MEET };
        let half = WIDE * CELLS as f64 / 2.0;
        m.fixed(FLOOR, None, Transform::at(pos(half, -0.5, 8.0)), [half as f32 + 20.0, 0.5, 30.0]);
        m
    }

    fn bare(&mut self, id: u128, below: Option<u128>, at: Transform) {
        let key = TestKeys::new(3, 2).key(0);
        self.w.create(oid(id), below.map(oid), key, GENESIS).expect("made");
        self.w.insert(oid(id), at).expect("placed");
    }

    fn body(&mut self, id: u128, below: Option<u128>, at: Transform, body: RigidBody, half: [f32; 3]) {
        self.bare(id, below, at);
        self.w.insert(oid(id), body).expect("a body");
        let shape = Collider { kind: shape_kind::BOX, size: half, ..Collider::default() };
        self.w.insert(oid(id), shape).expect("a shape");
    }

    fn fixed(&mut self, id: u128, below: Option<u128>, at: Transform, half: [f32; 3]) {
        self.body(id, below, at, RigidBody::STATIC_DEFAULT, half);
    }

    fn wall(&mut self, id: u128, x: f64) {
        self.fixed(id, None, Transform::at(pos(x, 0.25, 8.0)), WALL);
    }

    /// A box at rest at `x` along the row and `z` across it.
    fn cube(&mut self, id: u128, x: f64, z: f64) {
        let free =
            RigidBody { linear_damping: 0.0, angular_damping: 0.0, rolling_resistance: 0.0, ..RigidBody::default() };
        let body = RigidBody { density: MASS / 0.125, ..free };
        self.body(id, None, Transform::at(pos(x, 0.25, z)), body, [0.25; 3]);
    }

    /// Side `s` gives a box this speed along the row.
    fn push(&mut self, s: usize, f: u64, id: u128, speed: f32) {
        let input = Input::Push { object: oid(id), impulse: [speed * MASS, 0.0, 0.0], at: None };
        let e = self.by[s].next(Class::Input, Frame(f), Bytes::from(input.encode()));
        self.doings[s].push(e);
    }

    /// Side `s` does `op`; only if each of `stands` stands where it says.
    fn edit(&mut self, s: usize, f: u64, stands: &[(u128, Transform)], op: Op) -> EntryRef {
        self.edits(s, f, stands, vec![op])
    }

    fn edits(&mut self, s: usize, f: u64, stands: &[(u128, Transform)], ops: Vec<Op>) -> EntryRef {
        let if_there = |&(id, at): &(u128, Transform)| {
            let hash = Hash::of("pe.content", bytemuck::bytes_of(&at));
            Precondition::Content { id: oid(id), component: Transform::ID, instance: 0, hash }
        };
        let preconditions = stands.iter().map(if_there).collect();
        let t = Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions, ops, blobs: vec![] };
        let e = self.by[s].next(Class::Edit, Frame(f), Bytes::from(t.encode()));
        let id = e.id();
        self.doings[s].push(e);
        id
    }

    fn put(&mut self, s: usize, f: u64, stands: &[(u128, Transform)], id: ObjectId, at: Transform) {
        self.edit(s, f, stands, puts(id, at));
    }

    /// It has to come out as for whoever had everything, in each of the three ways. `about`: the things that side A is right about, by the
    /// place they lie in, and has wrong all the same. Otherwise this shows nothing.
    fn check(self, about: &[ObjectId]) -> Machines {
        self.check_all(&[How::Whole, How::Asking, How::Divided], about, true)
    }

    /// The same in these ways, wherever the things lie.
    fn check_ways(self, ways: &[How], about: &[ObjectId]) -> Machines {
        self.check_all(ways, about, false)
    }

    fn check_all(self, ways: &[How], about: &[ObjectId], outside: bool) -> Machines {
        let mut all = ways.iter().map(|&how| {
            let (machines, tally) = self.check_in(PRESENT.map(places), how);
            let (truth, sides) = &machines;
            let wrong = |x: &ObjectId| state(&sides[A].r, *x) != state(&truth.r, *x);
            assert!(about.is_empty() || about.iter().any(wrong), "nothing comes of it");
            for x in about.iter().filter(|_| outside) {
                let c = sides[A].world().places().cell(*x);
                assert!(
                    c.is_none_or(|c| !tally.cells.contains(&c)),
                    "{x:?} is worked out whatever the rule says: {c:?}"
                );
            }
            machines
        });
        let first = all.next().expect("one way");
        all.last().unwrap_or(first)
    }

    fn check_in(&self, present: [BTreeSet<CellKey>; 2], how: How) -> (Machines, Tally) {
        let mut tally = Tally::default();
        let machines = compare_at(self.meet, 0, &self.w, &self.doings, Some(present), None, how, &mut tally);
        assert!(tally.failed.is_empty(), "{how:?}: {:?}", tally.failed);
        assert!(
            tally.wrong.is_empty(),
            "{how:?}: {}",
            tally.wrong.join(
                "
"
            )
        );
        assert_eq!(tally.again, 1, "something is worked out");
        (machines, tally)
    }
}

fn puts(id: ObjectId, at: Transform) -> Op {
    Op::SetRow { id: Target::Existing(id), row: row(at) }
}

fn wall_at(x: f64) -> Transform {
    Transform::at(pos(x, 0.25, 8.0))
}

/// Both push a box the same way. For neither it gets far, but with both pushes it slides into A's place and hits what rests there.
/// (Line 1, in the new history.)
#[test]
fn what_moves_now_meets_what_rests() {
    let mut m = Made::new();
    m.cube(100, 43.0, 8.0);
    m.cube(101, 30.7, 8.0);
    m.push(A, 70, 100, -6.05);
    m.push(B, 70, 100, -6.05);
    m.check(&[oid(101)]);
}

/// A pushes a box so that it just touches another one, which moves by so little that nobody notes it. B holds against it at the same
/// time. So it never came, and the other one lies where it lay. (Line 2: what moved there in the old history.) Sixteen of them, since only
/// a touch as light as that shows it.
#[test]
fn what_no_longer_moves_met_what_rests() {
    let mut m = Made::new();
    for n in 0..16 {
        let z = 1.0 + 1.9 * n as f64;
        m.cube(100 + n, 40.0, z);
        m.cube(120 + n, 30.7, z);
        let speed = 9.8 + 0.05 * n as f32;
        m.push(A, 70, 100 + n, -speed);
        m.push(B, 70, 100 + n, speed);
    }
    let about: Vec<ObjectId> = (120..136).map(oid).collect();
    let (truth, sides) = m.check(&about);
    let light = about.iter().filter(|x| {
        let notes = sides[A].r.notes().expect("taken");
        state(&sides[A].r, **x) != state(&truth.r, **x) && notes.trails(Frame(APART), Frame(MEET)).all(|t| t.id != **x)
    });
    assert!(light.count() > 0, "one was touched so lightly that nothing says it moved");
}

/// Both push a box into A's place, where neither had it. Later A pushes another one past there, which now hits it. (Line 3: something
/// outside moves, and looks to where something inside is.)
#[test]
fn what_moves_outside_meets_what_came_there() {
    let mut m = Made::new();
    m.cube(100, 43.0, 8.0);
    m.cube(101, 21.0, 8.0);
    m.push(A, 70, 100, -6.05);
    m.push(B, 70, 100, -6.05);
    m.push(A, 200, 101, 11.0);
    m.check(&[oid(101)]);
}

/// A pushes boxes into its own place and later others up to them, so that they just touch. B held against the first ones, so they
/// aren't there: the later ones slide on. (Line 3: something outside looks to where something inside was.)
#[test]
fn what_moves_outside_met_what_is_no_longer_there() {
    let mut m = Made::new();
    for n in 0..8 {
        let z = 1.0 + 2.0 * n as f64;
        m.cube(100 + n, 40.0, z);
        m.cube(110 + n, 24.0, z);
        m.push(A, 66, 100 + n, -10.05);
        m.push(B, 66, 100 + n, 10.05);
        m.push(A, 180, 110 + n, 8.2 + 0.2 * n as f32);
    }
    let about: Vec<ObjectId> = (110..118).map(oid).collect();
    m.check(&about);
}

/// A moves a wall, and B moves the one that hangs below it. So that one comes to stand in A's place, where neither had it, in the way of
/// a box that A pushes later. (Something fixed that isn't as it was counts like something that moves.)
#[test]
fn what_is_fixed_counts_once_it_was_changed() {
    let mut m = Made::new();
    m.wall(200, 52.0);
    m.fixed(206, Some(200), Transform::local([5.0, 0.0, 0.0]), WALL);
    m.cube(101, 23.0, 8.0);
    m.put(A, 70, &[], oid(200), wall_at(41.0));
    m.put(B, 70, &[], oid(206), Transform::local([-12.0, 0.0, 0.0]));
    m.push(A, 150, 101, 9.0);
    m.check(&[oid(101)]);
}

/// A does two things, the second only if the first one is done, and the first only if a wall stands that B took away. B has nothing to do
/// with the second one, but it doesn't count either. (Line 5: a verdict that went by something inside.)
#[test]
fn an_action_outside_that_went_by_something_inside() {
    let mut m = Made::new();
    m.wall(200, 40.0);
    m.wall(201, 44.0);
    m.wall(202, 25.0);
    m.put(B, 70, &[], oid(200), wall_at(42.0));
    m.put(A, 100, &[(200, wall_at(40.0))], oid(201), wall_at(45.0));
    m.put(A, 150, &[(201, wall_at(45.0))], oid(202), wall_at(27.0));
    m.check(&[oid(202)]);
}

/// (@chunks-reviewer) B takes a wall away. A moves a second one only if the first stands where it stood, so that doesn't count. And A moves
/// a third one, in A's own place, only if the second still stands: for A alone it was refused, and now it counts. Red where only what an
/// action did comes in, and not what it was meant for: a refused one did nothing.
#[test]
fn an_action_outside_that_was_refused_and_counts_now() {
    let mut m = Made::new();
    m.wall(200, 40.0);
    m.wall(201, 44.0);
    m.wall(202, 25.0);
    m.put(B, 70, &[], oid(200), wall_at(42.0));
    m.put(A, 100, &[(200, wall_at(40.0))], oid(201), wall_at(45.0));
    m.put(A, 150, &[(201, wall_at(44.0))], oid(202), wall_at(27.0));
    let (truth, _) = m.check(&[oid(202)]);
    let at = truth.world().store().get::<Transform>(oid(202)).copied();
    assert_eq!(at, Some(wall_at(27.0)), "it was moved");
}

/// A moves a wall only if one stands that B took away, and then a group only if that second wall was moved. Of the group's two walls one is where
/// both are and one in A's own place, and nothing of B's says anything about that one. The group stays, with both. (Line 6: what hangs below
/// something that was written.) Red as well if the action is only refused here, and nobody asks what it did there.
#[test]
fn what_hangs_below_something_inside() {
    let mut m = Made::new();
    m.wall(200, 40.0);
    m.wall(201, 44.0);
    m.bare(300, None, Transform::at(pos(47.0, 0.0, 8.0)));
    m.fixed(301, Some(300), Transform::local([-23.0, 0.25, 0.0]), WALL);
    m.fixed(302, Some(300), Transform::local([0.0, 0.25, 0.0]), WALL);
    m.put(B, 70, &[], oid(200), wall_at(42.0));
    m.put(A, 100, &[(200, wall_at(40.0))], oid(201), wall_at(45.0));
    m.put(A, 150, &[(201, wall_at(45.0))], oid(300), Transform::at(pos(48.0, 0.0, 8.0)));
    m.check(&[oid(301)]);
}

/// A box of A's slides out of its place into the next one, which is worked out since both did something at its other end. It meets
/// nothing there. (Line 7.)
#[test]
fn what_goes_into_a_place_that_is_worked_out() {
    let mut m = Made::new();
    m.cube(100, 44.0, 13.0);
    m.cube(101, 29.0, 2.0);
    m.push(A, 70, 100, 2.0);
    m.push(B, 70, 100, 2.0);
    m.push(A, 100, 101, 9.0);
    m.check(&[]);
}

/// A makes a wall, only if one stands that B took away, and carries it to its own place, and in the same action a second wall a little further. So
/// the first one never was, nobody can have carried it, and the second one stays. Red where the first one is taken in from A's history
/// again, and where the small world can't say that it never was: then the second one is a guess.
#[test]
fn what_was_never_made_is_nowhere() {
    let mut m = Made::new();
    m.wall(200, 40.0);
    m.wall(201, 48.0);
    m.put(B, 70, &[], oid(200), wall_at(42.0));
    let shape = Collider { kind: shape_kind::BOX, size: WALL, ..Collider::default() };
    let rows = vec![row(wall_at(44.0)), row(RigidBody::STATIC_DEFAULT), row(shape)];
    let make = Op::Create { new: 0, parent: Target::Root, index: None, rows };
    let made = m.edit(A, 100, &[(200, wall_at(40.0))], make);
    // What it is called shows once it was made.
    let mut source = Source::default();
    m.doings[A].iter().for_each(|e| source.add(e.clone()));
    let mut alone = Machine::new(&m.w, source);
    alone.to(101);
    let Some((_, pe_seams::Outcome::Applied { created, .. })) = alone.r.outcome(&made) else { panic!("it's made") };
    m.edits(A, 150, &[], vec![puts(created[0], wall_at(26.0)), puts(oid(201), wall_at(49.0))]);
    m.cube(101, 21.0, 8.0);
    m.push(A, 160, 101, 7.0);
    m.check(&[created[0], oid(101)]);
}

/// B switches a group off that lies in a place that is worked out, and part of which lies in A's. The small world has to know when it has
/// all that hangs below it. Only a side that has all of the world can say so.
#[test]
fn a_group_that_is_switched_off_comes_with_all_of_it() {
    let mut m = Made::new();
    m.wall(200, 40.0);
    m.bare(300, None, Transform::at(pos(44.0, 0.0, 8.0)));
    m.fixed(301, Some(300), Transform::local([-20.0, 0.25, 0.0]), WALL);
    m.put(A, 70, &[], oid(200), wall_at(41.0));
    m.put(B, 72, &[], oid(200), wall_at(42.0));
    let off = row(Active { on: 0, ..Active::default() });
    m.edit(B, 150, &[], Op::SetRow { id: Target::Existing(oid(300)), row: off });
    m.check_ways(&[How::Whole, How::Divided], &[oid(301)]);
}

/// (@chunks-reviewer) Both players push a box here and one a kilometre away, on one long floor. That is two small worlds, each of one box
/// and the floor, and what lies between them is in neither.
#[test]
fn two_places_far_apart_are_two_small_worlds() {
    let mut m = Made::new();
    m.fixed(2, None, Transform::at(pos(600.0, -0.5, 8.0)), [450.0, 0.5, 30.0]);
    for (id, x) in [(100, 40.0), (101, 1_032.0), (102, 300.0), (103, 700.0)] {
        m.cube(id, x, 8.0);
    }
    for id in [100, 101] {
        m.push(A, 70, id, 2.0);
        m.push(B, 75, id, 2.0);
    }
    let both: BTreeSet<CellKey> = places((2, 3)).into_iter().chain(places((64, 65))).collect();
    let small = |c: &CellKey| c.level < LEVEL + 4;
    let both: BTreeSet<CellKey> = both.into_iter().filter(small).collect();
    let (_, tally) = m.check_in([both.clone(), both], How::Divided);
    // The places on the other levels have one each as well, with nothing in it.
    assert_eq!(tally.full, 2, "two small worlds with a box");
}

/// B pushes a box in its own place as hard as it may, and in the same second one in the place of both, which is too much. A pushes that
/// one, too, so it is worked out. The small world has nothing to do with the first box, but the push counts against what B may do.
#[test]
fn a_push_elsewhere_counts_for_how_much_its_author_may_push() {
    let mut m = Made::new();
    let settings = InputSettings { push_budget: 30_000, ..m.w.input_settings() };
    m.w.set_input_settings(settings).expect("within what is allowed");
    m.cube(100, 48.0, 8.0);
    m.cube(101, 80.0, 8.0);
    // First, so that B's lie after where the small world begins.
    m.push(A, 68, 100, 3.0);
    m.push(B, 74, 101, 4.0);
    m.push(B, 80, 100, 2.0);
    let (truth, _) = m.check(&[]);
    assert_eq!(refused(&truth), 1, "B's second push is too much");
}

/// How many actions the one who had everything refused.
fn refused(m: &Machine) -> usize {
    let all = m.source.entries.values().flatten();
    all.filter(|e| matches!(m.r.outcome(&e.id()), Some((_, pe_seams::Outcome::Refused { .. })))).count()
}

/// Both push a box here and another one 50 m further on, towards each other. On neither side the two leave their places. With both
/// pushes they meet half way, where nothing is worked out and nobody ever had one of them. So the two small worlds have to become one.
#[test]
fn two_small_worlds_whose_things_come_near_each_other_become_one() {
    let mut m = Made::new();
    m.fixed(2, None, Transform::at(pos(100.0, -0.5, 8.0)), [100.0, 0.5, 30.0]);
    m.cube(100, 55.0, 8.0);
    m.cube(101, 105.0, 8.0);
    for s in [A, B] {
        m.push(s, 70, 100, 9.5);
        m.push(s, 70, 101, -9.5);
    }
    let both: BTreeSet<CellKey> = places((2, 4)).into_iter().chain(places((6, 8))).collect();
    let both: BTreeSet<CellKey> = both.into_iter().filter(|c| c.level <= LEVEL + 1).collect();
    let ((truth, sides), tally) = m.check_in([both.clone(), both], How::Divided);
    let at = |m: &Machine, id: u128| m.r.physics().pose(oid(id)).expect("a body").position[0];
    assert!(sides.iter().all(|m| at(m, 100) < 64.0 && at(m, 101) > 96.0), "nobody saw them leave their places");
    assert!(at(&truth, 101) - at(&truth, 100) < 20.0 && at(&truth, 100) < at(&truth, 101), "they met");
    assert_eq!(tally.full, 1, "one small world with both");
}

/// (Case 4, @provenance-eng) A deletes a box that B still has. What a deletion leaves in the world lasts 90 s, and only after that B slides another box to where it lay, so that on B's side the two touch. In the small
/// world it went long ago, and stays gone. Red with only the world's own mark asked: the box is taken for something outside, comes in, is deleted again, and so on ([`Failed::Stuck`]).
#[test]
fn what_was_deleted_long_ago_doesn_t_come_in_again() {
    const LATE: u64 = 70 + 91 * 60;
    let mut m = Made::new();
    m.cube(100, 41.0, 8.0);
    m.cube(101, 43.0, 8.0);
    m.edit(A, 70, &[], Op::Delete { id: Target::Existing(oid(100)) });
    m.push(B, 80, 101, 1.0);
    m.push(B, LATE, 101, -6.05);
    for how in [How::Whole, How::Asking, How::Divided] {
        let mut tally = Tally::default();
        let present = Some(PRESENT.map(places));
        let (truth, sides) = compare_at(LATE + 120, 0, &m.w, &m.doings, present, None, how, &mut tally);
        assert!(tally.failed.is_empty(), "{how:?}: {:?}", tally.failed);
        assert!(tally.wrong.is_empty(), "{how:?}: {}", tally.wrong.join("; "));
        assert_eq!(tally.again, 1, "{how:?}: something is worked out");
        assert!(state(&truth.r, oid(100)).is_none() && state(&sides[B].r, oid(100)).is_some(), "only B has it");
        assert!(truth.world().went_from(oid(100)).is_none(), "its mark is gone, or this shows nothing");
        assert_ne!(state(&truth.r, oid(101)), state(&sides[B].r, oid(101)), "on B's side the two touch");
    }
}

/// (Case 4, @provenance-eng) They are apart for longer than the mark of a deletion lasts, 90 s. A deleted a wall early on, which B still has. After the mark has ended,
/// a box slides through where it stood, or B moves it: it is gone all the same, and B's move counts for nothing. The mark ends before the last kept state
/// or after it. Red where only the mark says that something went here: the wall is back, or the small world takes it in again and again
/// ([`Failed::Stuck`]). Red with B's move where an action about it finds that it isn't known here, and asks for it.
#[test]
fn what_went_long_ago_doesn_t_come_back() {
    const LASTS: u64 = 90 * 60;
    let late = 200 + LASTS;
    for (deleted, moved) in [(80, false), (late - 20 - LASTS, false), (late - 20 - LASTS, true)] {
        let mut m = Made::new();
        m.meet = late + 160;
        m.wall(200, 44.0);
        m.cube(100, 41.5, 8.0);
        m.cube(101, 44.0, 13.0);
        m.edit(A, deleted, &[], Op::Delete { id: Target::Existing(oid(200)) });
        if moved {
            m.put(B, late, &[], oid(200), wall_at(47.0));
        } else {
            m.push(A, late, 100, 8.0);
        }
        m.push(B, late + 40, 101, 2.0);
        let (truth, sides) = m.check_ways(&[How::Whole, How::Asking], &[]);
        let there = |m: &Machine| state(&m.r, oid(200)).is_some();
        assert_eq!([&truth, &sides[A], &sides[B]].map(there), [false, false, true], "deleted at {deleted}");
        assert!(truth.world().went_from(oid(200)).is_none(), "its mark is there still");
        let states: Vec<u64> = sides[A].r.past().expect("a history").states.keys().map(|f| f.0).collect();
        let before = states.iter().filter(|f| (deleted + LASTS..late).contains(f)).count();
        assert_eq!(before > 0, deleted == 80, "a state is kept between the end of its mark and the push: {states:?}");
    }
}
