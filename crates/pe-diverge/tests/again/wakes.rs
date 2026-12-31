//! The same where time stands still in a place that nobody is in: the small world wakes it by itself, when the first of either side came.
//! The machine that had everything woke it as a game does. The boxes lie in cells of 32 m. Range of a player: the cell they are in and the
//! ones beside it. A box that gets v m/s slides about v² / 12 metres.

use pe_replica::replica::cells::Arrival;
use pe_seams::presence::{Centres, ORDINARY};
use pe_world::arrive::Arrive;
use pe_world::components::Access;
use pe_world::here::{CellState, Here, Known};

use super::*;

const A: usize = 0;
const B: usize = 1;
const MASS: f32 = 6.25;
/// Where neither has anything.
const AWAY: [f64; 2] = [3_000.0, 5_000.0];
/// How long the row is, m: six cells, so that somebody at one end isn't in all of them.
const ROW: f64 = 192.0;

/// Somewhere along the row, mostly within two metres of a border between two cells.
fn along(r: &mut Random) -> f64 {
    if r.below(3) == 0 { 1.0 + r.part() * (ROW - 2.0) } else { 32.0 * (1 + r.below(5)) as f64 + 4.0 * r.part() - 2.0 }
}

struct Made {
    w: World,
    by: [EntryBuilder; 2],
    doings: [Vec<SignedEntry>; 2],
}

impl Made {
    fn new() -> Made {
        let keys = TestKeys::new(3, 2);
        let mut w = World::new(1, BlobStore::default());
        for m in 0..2 {
            w.set_member(keys.key(m), perm::EDITOR | perm::ADMIN);
        }
        w.create(oid(8), None, keys.key(0), GENESIS).expect("made");
        w.set_access(oid(8), Access::default()).expect("the settings");
        w.set_sim_range(1).expect("a range");
        let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
        w.set_input_settings(settings).expect("within what is allowed");
        let by = [0, 1].map(|n| EntryBuilder::new(&keys, n));
        let mut m = Made { w, by, doings: Default::default() };
        let half = ROW / 2.0;
        m.body(FLOOR, Transform::at(pos(half, -0.5, 8.0)), RigidBody::STATIC_DEFAULT, [half as f32 + 20.0, 0.5, 30.0]);
        m
    }

    fn body(&mut self, id: u128, at: Transform, body: RigidBody, half: [f32; 3]) {
        self.w.create(oid(id), None, TestKeys::new(3, 2).key(0), GENESIS).expect("made");
        self.w.insert(oid(id), at).expect("placed");
        self.w.insert(oid(id), body).expect("a body");
        let shape = Collider { kind: shape_kind::BOX, size: half, ..Collider::default() };
        self.w.insert(oid(id), shape).expect("a shape");
    }

    /// A box at rest at `x` along the row and `z` across it.
    fn cube(&mut self, id: u128, x: f64, z: f64) {
        self.cube_at(id, pos(x, 0.25, z));
    }

    fn cube_at(&mut self, id: u128, at: Pos) {
        let free =
            RigidBody { linear_damping: 0.0, angular_damping: 0.0, rolling_resistance: 0.0, ..RigidBody::default() };
        self.body(id, Transform::at(at), RigidBody { density: MASS / 0.125, ..free }, [0.25; 3]);
    }

    fn signs(&mut self, s: usize, f: u64, input: Input) {
        let e = self.by[s].next(Class::Input, Frame(f), Bytes::from(input.encode()));
        self.doings[s].push(e);
    }

    /// From this frame on side `s` is at `x`.
    fn stands(&mut self, s: usize, f: u64, x: f64) {
        let centres = Centres::of(pos(x, 1.0, 8.0), ORDINARY).expect("a place");
        // Whoever comes for the first time doesn't jump, and a second one within a second is refused.
        let jumps = !self.doings[s].is_empty();
        self.signs(s, f, Input::Present { centres, jumps, angle: None });
    }

    fn push(&mut self, s: usize, f: u64, id: u128, speed: f32) {
        self.signs(s, f, Input::Push { object: oid(id), impulse: [speed * MASS, 0.0, 0.0], at: None });
    }

    /// It has to come out as for whoever had everything, however the small world is made. `woken`: things that a minute moved, and that
    /// neither side has right.
    fn check(self, woken: &[u128]) {
        for how in [How::Asking, How::Divided] {
            let mut tally = Tally::default();
            let (truth, sides) = compare(0, &self.w, &self.doings, None, None, how, &mut tally);
            assert!(tally.failed.is_empty(), "{how:?}: {:?}", tally.failed);
            assert!(tally.wrong.is_empty(), "{how:?}: {}", tally.wrong.join("; "));
            assert_eq!(tally.again, 1, "something is worked out");
            assert!(truth.r.cell_counts().woke > 0, "a place woke");
            for &x in woken {
                let wrong = |m: &Machine| state(&m.r, oid(x)) != state(&truth.r, oid(x));
                assert!(sides.iter().all(wrong), "{how:?}: one side has {x} right by itself");
            }
        }
    }
}

/// A box slides as the last one leaves. A comes back before B does, on their own sides, and each of them pushes it on. It wakes when A
/// comes, whatever B saw. Red with nothing woken in the small world, and with a place woken when somebody comes who isn't the first.
#[test]
fn a_place_that_stood_wakes_when_the_first_of_either_side_comes() {
    let mut m = Made::new();
    m.cube(100, 38.0, 8.0);
    m.stands(A, 2, 40.0);
    m.stands(B, 2, AWAY[B]);
    m.push(A, 20, 100, 8.0);
    m.stands(A, 30, AWAY[A]);
    m.stands(A, 100, 40.0);
    m.push(A, 150, 100, 3.0);
    m.stands(B, 160, 40.0);
    m.push(B, 200, 100, 3.0);
    m.check(&[100]);
}

/// (@step4-scripts, @chunks-reviewer) The same with a script that counts the box, and one that nobody touches: on A's side time ran there while it stood on B's. Both are counted as for whoever had
/// everything: while somebody was there, on either side, and in the minute. Red with a small world in which scripts run where nobody is.
#[test]
fn a_script_in_a_place_that_stood_on_one_side_counts_as_for_whoever_had_everything() {
    let mut m = Made::new();
    m.cube(100, 38.0, 8.0);
    m.cube(101, 44.0, 12.0);
    scripts::counts_up(&mut m.w, &[100, 101]);
    m.stands(A, 2, 40.0);
    m.stands(B, 2, AWAY[B]);
    m.push(A, 20, 100, 8.0);
    m.stands(A, 30, AWAY[A]);
    m.stands(A, 100, 40.0);
    m.push(A, 150, 100, 3.0);
    m.stands(B, 160, 40.0);
    m.push(B, 200, 100, 3.0);
    m.check(&[100]);
}

/// Two boxes lean on each other across the border of two places that wake together. The group has one minute, with the lower place, and
/// the other place leaves it as it is. Red where that one clears away what lies in it.
#[test]
fn a_group_in_two_places_that_wake_together_has_one_minute() {
    let mut m = Made::new();
    m.cube(100, 31.7, 8.0);
    m.cube(101, 32.21, 8.0);
    m.cube(102, 40.0, 4.0);
    m.stands(A, 2, 40.0);
    m.stands(B, 2, AWAY[B]);
    m.push(A, 24, 100, 5.0);
    m.push(A, 24, 102, 5.0);
    m.stands(A, 30, AWAY[A]);
    m.stands(A, 100, 40.0);
    m.stands(B, 130, 24.0);
    m.push(A, 170, 101, 2.0);
    m.push(B, 170, 100, 5.0);
    m.check(&[100, 101]);
}

/// Both push a box, and with both pushes it slides on past B's range into a place where time stands, and stops there. Then B comes to that
/// place: what slid there and what always was there have their minute together, and hit each other. B is right about that place, and has it
/// wrong all the same. Red where only what joined is there when it wakes.
#[test]
fn a_place_outside_joins_as_a_whole_when_it_wakes() {
    let mut m = Made::new();
    m.cube(100, 62.0, 8.0);
    m.cube(101, 120.0, 8.0);
    m.stands(A, 2, 104.0);
    m.stands(B, 2, 40.0);
    m.push(A, 20, 101, -9.0);
    m.stands(A, 30, 16.0);
    m.push(A, 70, 100, 12.5);
    m.push(B, 70, 100, 12.5);
    m.stands(B, 220, 104.0);
    m.check(&[100, 101]);
}

/// With both pushes a box slides on into a place that B then leaves: there it stands, and somebody has to say since when, which B, who
/// never had anything there, can't. Red where what is left in a place outside is nobody's.
#[test]
fn a_place_outside_joins_when_the_last_one_leaves_it() {
    let mut m = Made::new();
    m.cube(100, 46.0, 8.0);
    m.stands(A, 2, 16.0);
    m.stands(B, 2, 40.0);
    m.push(A, 70, 100, 8.5);
    m.push(B, 70, 100, 8.5);
    m.stands(B, 200, AWAY[B]);
    let mut tally = Tally::default();
    let (truth, sides) = compare(0, &m.w, &m.doings, None, None, How::Asking, &mut tally);
    assert!(tally.failed.is_empty() && tally.wrong.is_empty(), "{:?} {}", tally.failed, tally.wrong.join("; "));
    let c = truth.world().places().cell(oid(100)).expect("it lies somewhere");
    assert_eq!((truth.world().cell_stands(&c), sides[B].world().cell_stands(&c)), (Some(200), None));
}

/// (@chunks-reviewer) Both push a box at the one end of the row, go to its other end together and push one there. With both pushes each
/// slides into the place between the two, where time stands: to opposite ends of it, so they never come near each other. Then A goes there. So
/// each of two small worlds takes that place in, with all in it, and they have to become one. Red without that: each of them says that what
/// it has is all there is.
#[test]
fn two_small_worlds_that_take_in_the_same_place_become_one() {
    let mut m = Made::new();
    m.cube(100, 120.0, 8.0);
    m.cube(101, 168.0, 8.0);
    for s in [A, B] {
        m.stands(s, 2, 80.0);
        m.push(s, 70, 100, 7.0);
        m.stands(s, 140, 208.0);
        m.push(s, 150, 101, -7.0);
    }
    m.stands(A, 230, 144.0);
    m.check(&[100, 101]);
}

/// (Batch 664, @engine-architect) A comes in where members arrive while B pushes a box a few metres off, so that this place is worked out again, and only this one of those around the spot. The body is there in the
/// end, on the floor, as for whoever had everything, and nothing stays open. Red where the small world judges an arrival by what it has: it lacks what is around the spot, says that nobody can tell, and the
/// place is a guess to the end.
#[test]
fn whoever_arrives_where_it_is_worked_out_has_their_body() {
    const CAME: u64 = 100;
    let mut m = Made::new();
    pe_world::test_util::register_player(&mut m.w);
    m.cube(100, 5.0, 8.0);
    for s in [A, B] {
        m.stands(s, 2, 16.0);
        m.push(s, 70, 100, 2.0);
    }
    m.signs(A, CAME, Input::Arrive(Arrive::Anew { place: None, heading: 0 }));
    m.push(B, 150, 100, 2.0);
    for how in [How::Asking, How::Divided] {
        let mut tally = Tally::default();
        let (truth, sides) = compare(0, &m.w, &m.doings, None, None, how, &mut tally);
        assert!(
            tally.failed.is_empty() && tally.wrong.is_empty(),
            "{how:?}: {:?} {}",
            tally.failed,
            tally.wrong.join("; ")
        );
        assert_eq!(tally.again, 1, "{how:?}: something is worked out");
        let who = TestKeys::new(3, 2).key(A);
        let body = truth.world().body_of(who).expect("whoever had everything has them");
        let c = truth.world().places().cell(body).expect("it stands somewhere");
        assert!(tally.cells.contains(&c), "{how:?}: {c:?} isn't worked out, so it tests nothing");
        assert_eq!((sides[A].world().body_of(who), sides[B].world().body_of(who)), (Some(body), None), "{how:?}");
    }
}

/// (Case 4, @provenance-eng) A comes in anew, and B, who doesn't hear of it, still sees the body from before and slides a box against it. A body that goes that way leaves no mark. In the small world it is gone, and
/// what B still has of it isn't outside. Red with only the world's own marks asked.
#[test]
fn a_body_that_went_doesn_t_come_in_again() {
    const AGAIN: u64 = 10 + 11 * 60;
    let mut m = Made::new();
    pe_world::test_util::register_player(&mut m.w);
    m.cube(100, 5.0, 8.0);
    // Members arrive with their feet at z = 1.5. It slides past there, unless somebody still stands there.
    m.cube(101, 3.0, 1.5);
    for s in [A, B] {
        m.stands(s, 2, 16.0);
    }
    m.signs(A, 10, Input::Arrive(Arrive::Anew { place: None, heading: 0 }));
    m.push(A, 70, 100, 2.0);
    m.push(B, 70, 100, 2.0);
    m.signs(A, AGAIN, Input::Arrive(Arrive::Anew { place: Some(pos(0.0, 0.0, 4.5)), heading: 0 }));
    m.push(B, AGAIN + 60, 101, -7.0);
    for how in [How::Asking, How::Divided] {
        let mut tally = Tally::default();
        let (truth, sides) = compare_at((AGAIN + 180, &[]), 0, &m.w, &m.doings, None, None, how, &mut tally);
        let who = TestKeys::new(3, 2).key(A);
        let [now, before] = [&truth, &sides[B]].map(|m| m.world().body_of(who).expect("they have a body"));
        assert_ne!(now, before, "A came in anew, and B didn't hear of it");
        assert!(!truth.world().store().exists(before) && truth.world().went_from(before).is_none(), "no mark of it");
        let [slid, stopped] = [&truth, &sides[B]].map(|m| {
            let at = |x: ObjectId| (m.world().store().world_transform(x).expect("it is there").pos - Pos::ORIGIN).0;
            (at(oid(101)), at(m.world().body_of(who).expect("a body")))
        });
        assert!(slid.0[0] < -0.5 && stopped.0[0] > 0.2, "on B's side the box stops at the body: {slid:?}, {stopped:?}");
        assert!(tally.failed.is_empty(), "{how:?}: {:?}", tally.failed);
        assert!(tally.wrong.is_empty(), "{how:?}: {}", tally.wrong.join("; "));
        assert_eq!(tally.again, 1, "{how:?}: something is worked out");
    }
}

/// A song plays in a place where time stood: nobody touches it, and it goes on from where it was.
#[test]
fn what_says_a_frame_is_moved_along() {
    let mut m = Made::new();
    m.cube(100, 38.0, 8.0);
    m.cube(101, 44.0, 8.0);
    let song = Playback { position: 0, anchor: 5, duration: 9_000_000, period: 0, playing: 1, _pad: 0 };
    m.w.insert(oid(101), song).expect("a song");
    m.stands(A, 2, 40.0);
    m.stands(B, 2, AWAY[B]);
    m.push(A, 20, 100, 6.0);
    m.stands(A, 30, AWAY[A]);
    m.stands(B, 110, 40.0);
    m.stands(A, 150, 40.0);
    m.push(A, 200, 100, -3.0);
    m.push(B, 204, 100, -3.0);
    m.check(&[100]);
}

/// Both push a box against a fixed radio, which stands just across the border. Nobody was there for hours, until A comes: the song goes on
/// from where it was. Nothing else of that place is in the small world. Red where what is fixed and wasn't touched counts for nothing.
#[test]
fn a_song_in_the_wall_of_a_place_outside_is_moved_along() {
    let mut m = Made::new();
    m.cube(100, 38.0, 8.0);
    m.body(102, Transform::at(pos(31.9, 0.25, 8.0)), RigidBody::STATIC_DEFAULT, WALL);
    let song = Playback { position: 0, anchor: 5, duration: 9_000_000, period: 0, playing: 1, _pad: 0 };
    m.w.insert(oid(102), song).expect("a song");
    // What was missed is caught up by a minute at most, and by no more than was played: only what is beyond that moves a song.
    m.w.set_steps_before(1_000_000);
    m.w.stands_from(&[CellKey { level: -5, c: [0; 3] }], 1);
    m.stands(A, 2, 72.0);
    m.stands(B, 2, 72.0);
    m.push(A, 70, 100, -5.0);
    m.push(B, 70, 100, -5.0);
    m.stands(A, 200, 40.0);
    m.check(&[100]);
}

/// Two boxes nearly touch across the border of two places. In the one both did something, so it is worked out from the parting on, and the
/// other box comes with it. The other place is worked out only from when A comes there and it wakes, and the state of that frame has its
/// minute already. Red where it begins with that state: the box that was here is left without its minute.
#[test]
fn what_came_before_its_place_wakes_with_it() {
    came_before(true);
}

/// The same where B never comes there again, so that the other place isn't worked out by itself: it joins because the box lies in it as it
/// wakes.
#[test]
fn what_came_before_its_place_joins_wakes_with_it() {
    came_before(false);
}

fn came_before(both_come: bool) {
    let mut m = Made::new();
    m.cube(100, 95.72, 8.0);
    // Near enough to belong to each other in a state, and too far to touch: else they run as one.
    m.cube(101, 96.245, 8.0);
    m.cube(102, 112.0, 8.0);
    m.stands(A, 2, 136.0);
    m.stands(B, 2, 136.0);
    m.push(A, 70, 102, 3.0);
    m.push(B, 74, 102, 3.0);
    // It is A's state that the place is taken from, so A has to be who wakes it.
    m.stands(A, 92, 72.0);
    if both_come {
        m.stands(B, 92, AWAY[B]);
        m.stands(B, 230, 40.0);
    } else {
        // Only a frame of which both have a state counts, so B wakes a place then too, at the other end.
        m.cube(105, 200.0, 8.0);
        m.stands(B, 92, 168.0);
    }
    m.check(&[]);
}

/// In a place where nobody is a box hangs in the air above another one, as time stands there. Both push a third box along its border, next
/// door: with one push it stops well before, and with both it hits the lower box and pushes it out of there. (Had it gone in itself, it would
/// stand there too.) Then A comes to that place and it wakes. On A's side the upper box fell on the lower one in that minute, and the state
/// of that frame has it so. The lower box comes in with its whole place, from before that.
#[test]
fn what_is_pushed_out_of_a_place_isn_t_in_its_minute() {
    pushed_out(Made::new());
}

/// The same with another box right beside the lower one, next door: so the lower one is there from the start, with that one, and its place
/// isn't. Red where only what lies in the place by now counts as having been in it.
#[test]
fn what_is_gone_from_a_place_by_now_isn_t_in_its_minute() {
    let mut m = Made::new();
    m.cube(101, 96.225, 31.95);
    pushed_out(m);
}

fn pushed_out(mut m: Made) {
    // The place goes up to x = 96 and to z = 32.
    let (x, z) = (95.7, 31.95);
    m.cube(100, x, z);
    m.cube_at(103, pos(x, 3.0, z));
    m.cube(102, 96.1, 26.0);
    m.stands(A, 2, 136.0);
    m.stands(B, 2, 136.0);
    for s in [A, B] {
        m.signs(s, 65, Input::Push { object: oid(102), impulse: [0.0, 0.0, 7.0 * MASS], at: None });
    }
    m.stands(B, 150, AWAY[B]);
    m.stands(A, 150, 72.0);
    m.stands(B, 230, 40.0);
    m.check(&[103]);
}

/// Somebody at random places, who pushes what is near.
fn walks(m: &mut Made, r: &mut Random, s: usize) {
    let at = |r: &mut Random| if r.below(4) == 0 { AWAY[s] } else { along(r) };
    let (mut x, mut jumped) = (at(r), 0);
    m.stands(s, 1, x);
    let mut f = 2;
    while f < MEET - 60 {
        f += 1 + r.below(45);
        // The parting is no frame of theirs: what they do is on both sides before it, and on their own from it on.
        match r.below(3) {
            0 if jumped == 0 || f >= jumped + 60 => {
                (x, jumped) = (at(r), f);
                m.stands(s, f, x);
            }
            _ => {
                let lies = |m: &Made, id: u128| {
                    let at = m.w.store().world_transform(oid(id)).expect("placed").pos;
                    (at - Pos::ORIGIN).0[0]
                };
                let near: Vec<u128> = LOOSE.filter(|&id| (lies(m, id) - x).abs() < 14.0).collect();
                if !near.is_empty() {
                    let speed = (4.0 + 8.0 * r.part()) as f32 * if r.below(2) == 0 { 1.0 } else { -1.0 };
                    m.push(s, f, near[r.below(near.len() as u64) as usize], speed);
                }
            }
        }
    }
}

fn random(worlds: std::ops::Range<u64>, how: How) -> (Tally, u64) {
    let (mut tally, mut woke) = (Tally::default(), 0);
    let one: Option<u64> = std::env::var("PE_SEED").ok().and_then(|s| s.parse().ok());
    for seed in one.map_or(worlds, |s| s..s + 1) {
        let (mut m, mut r) = (Made::new(), Random::new(seed));
        for id in LOOSE {
            let (x, z) = (along(&mut r), 7.0 + 2.0 * r.part());
            m.cube(id, x, z);
        }
        [A, B].into_iter().for_each(|s| walks(&mut m, &mut r, s));
        let (truth, _) = compare(seed, &m.w, &m.doings, None, None, how, &mut tally);
        woke += truth.r.cell_counts().woke;
        if tally.wrong.len() > 3 {
            break;
        }
    }
    println!(
        "{} worlds, {} with something to work out, {woke} places woke; {} joined, {} times back, {} came out as on neither side; {} places passed over; failed {:?}; {} wrong",
        tally.worlds,
        tally.again,
        tally.joined,
        tally.back,
        tally.new,
        tally.passed_over,
        tally.failed,
        tally.wrong.len()
    );
    (tally, woke)
}

/// Random worlds in which both come and go. Red with any one of the rules above left out.
#[test]
fn places_that_wake_come_out_as_if_the_two_had_never_been_apart() {
    let (tally, woke) = random(1..41, How::Asking);
    assert!(tally.wrong.is_empty(), "{}", tally.wrong.join("; "));
    assert!(tally.failed.is_empty(), "{:?}", tally.failed);
    assert!(tally.again > 15 && tally.new > 15 && woke > 40);
}

/// The same with several small worlds.
#[test]
fn several_small_worlds_wake_their_places_alike() {
    let (tally, woke) = random(1..41, How::Divided);
    assert!(tally.wrong.is_empty(), "{}", tally.wrong.join("; "));
    assert!(tally.failed.is_empty(), "{:?}", tally.failed);
    assert!(tally.again > 15 && woke > 40);
}

/// A pushed a box and left, and only A's copy of the place knows. B has the place as it was before that, comes there later and pushes the box too. With
/// the copy it comes out as if B had had the real place all along: from where A's push left it, with the minute that ran as somebody
/// came again. Red with the place begun from this machine's own state, and with the copy put in as it was, without its minute.
#[test]
fn a_place_begins_with_its_real_state_when_somebody_has_it() {
    const COME: u64 = 100;
    let mut m = Made::new();
    m.cube(100, 38.0, 8.0);
    m.stands(A, 2, 40.0);
    m.push(A, 20, 100, 8.0);
    m.stands(A, 30, AWAY[A]);
    m.stands(B, 2, AWAY[B]);
    m.stands(B, COME, 40.0);
    m.push(B, 150, 100, 3.0);
    let source = |of: &[usize]| {
        let mut out = Source::default();
        of.iter().flat_map(|s| &m.doings[*s]).for_each(|e| out.add(e.clone()));
        out
    };
    let (mut truth, mut mine, mut keeper) =
        (Machine::new(&m.w, source(&[A, B])), Machine::new(&m.w, source(&[B])), Machine::new(&m.w, source(&[A])));
    truth.to(MEET);
    mine.to(MEET);
    keeper.r.keep_state(Frame(64));
    keeper.to(64);
    let c = keeper.world().places().cell(oid(100)).expect("it lies somewhere");
    assert_eq!(truth.world().places().cell(oid(100)), Some(c), "it stays in one place");
    assert!(state(&mine.r, oid(100)) != state(&truth.r, oid(100)), "this machine had an old copy");
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    let copy = keeper.r.cells_at(Frame(64), &[(c, known)]).expect("a kept state");

    let past = mine.r.past().expect("notes and states");
    let about = |copies| {
        let entries = mine.source.entries.clone();
        About::new(Frame(COME), [(c, Frame(COME))].into(), BTreeMap::new(), entries).with_copies(copies)
    };
    let mut again = mine
        .r
        .again_about(about(vec![Arc::new(copy.clone())]), [past.clone(), past.clone()])
        .expect("a state from before");
    assert_eq!(again.run(Frame(MEET), u64::MAX), Ok(true));
    assert_eq!(state(again.replica(), oid(100)), state(&truth.r, oid(100)));
    assert!(again.worked().expect("nothing is open").arrival.cells.iter().any(|(is, _)| *is == c));

    // One with a cell more than is to be worked out goes with nothing.
    let more = Arrival { cells: vec![(c, known), (cell(90, 0), known)], ..copy };
    let refused = mine.r.again_about(about(vec![Arc::new(more)]), [past.clone(), past]);
    assert_eq!(refused.err(), Some(Failed::Refused));
}

/// The same with a box that B put elsewhere from afar before they came: within the place or out of it. Its real state still has the box where A's push left it, and as the place wakes it stays where B put it. B
/// put another box there too, so what came there before goes on together with the place. Red with only what went counted as newer: then that box was gone.
#[test]
fn what_was_moved_before_a_place_woke_with_its_real_state_stays_where_it_was_put() {
    const COME: u64 = 160;
    for to in [44.0, 70.0] {
        let mut m = Made::new();
        m.cube(100, 38.0, 8.0);
        m.cube(101, 90.0, 8.0);
        m.stands(A, 2, 40.0);
        m.push(A, 20, 100, 3.0);
        m.stands(A, 62, AWAY[A]);
        m.stands(B, 2, AWAY[B]);
        for (n, (id, x)) in [(100, to), (101, 50.0)].into_iter().enumerate() {
            let ops = vec![Op::SetRow { id: Target::Existing(oid(id)), row: row(Transform::at(pos(x, 0.25, 8.0))) }];
            let (preconditions, blobs) = (vec![], vec![]);
            let t = Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions, ops, blobs };
            let e = m.by[B].next(Class::Edit, Frame(120 + n as u64), Bytes::from(t.encode()));
            m.doings[B].push(e);
        }
        m.stands(B, COME, 40.0);
        let source = |of: &[usize]| {
            let mut out = Source::default();
            of.iter().flat_map(|s| &m.doings[*s]).for_each(|e| out.add(e.clone()));
            out
        };
        let (mut truth, mut mine, mut keeper) =
            (Machine::new(&m.w, source(&[A, B])), Machine::new(&m.w, source(&[B])), Machine::new(&m.w, source(&[A])));
        truth.to(MEET);
        mine.to(MEET);
        keeper.r.keep_state(Frame(64));
        keeper.to(64);
        let c = keeper.world().places().cell(oid(100)).expect("it lies somewhere");
        let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
        let copy = keeper.r.cells_at(Frame(64), &[(c, known)]).expect("a kept state");
        let past = mine.r.past().expect("notes and states");
        let about = About::new(Frame(90), [(c, Frame(COME))].into(), BTreeMap::new(), mine.source.entries.clone())
            .with_copies(vec![Arc::new(copy)]);
        let mut again = mine.r.again_about(about, [past.clone(), past]).expect("a state from before");
        assert_eq!(again.run(Frame(MEET), u64::MAX), Ok(true), "{to}");
        let at = |w: &World, id: u128| w.store().get::<Transform>(oid(id)).map(|t| t.pos);
        for id in [100, 101] {
            let (lies, should) = (at(again.replica().world().world(), id), at(truth.world(), id).expect("it is there"));
            let near = lies.is_some_and(|l| l.iter().zip(should).all(|(a, b)| (a - b).abs() < 0.01));
            assert!(near, "{to}: {id} lies at {lies:?} and not at {should:?}");
        }
    }
}

/// (@engine-architect) B never had a place and threw a box into it, where it waited. Then B came there, and only later the place's real state
/// turned up, with another box in it that A had pushed. Both boxes are there, and lie where they do for whoever had everything. Red with
/// what had come there before the place itself left out: then B's box is gone.
#[test]
fn what_waited_in_a_place_stays_when_its_real_state_comes() {
    const COME: u64 = 160;
    let mut m = Made::new();
    m.cube(100, 38.0, 8.0);
    m.cube(101, 66.0, 8.0);
    m.stands(A, 2, 40.0);
    m.push(A, 20, 100, 6.0);
    m.stands(A, 30, AWAY[A]);
    m.stands(B, 2, 112.0);
    m.push(B, 40, 101, -8.0);
    m.stands(B, COME, 40.0);
    let source = |of: &[usize]| {
        let mut out = Source::default();
        of.iter().flat_map(|s| &m.doings[*s]).for_each(|e| out.add(e.clone()));
        out
    };
    let (mut truth, mut keeper) = (Machine::new(&m.w, source(&[A, B])), Machine::new(&m.w, source(&[A])));
    truth.to(MEET);
    keeper.r.keep_state(Frame(64));
    keeper.to(64);
    let c = keeper.world().places().cell(oid(100)).expect("it lies somewhere");
    let there = |x: u128| truth.world().places().cell(oid(x));
    assert_eq!([there(100), there(101)], [Some(c); 2], "both end up there");
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    let copy = keeper.r.cells_at(Frame(64), &[(c, known)]).expect("a kept state");

    let mut here = Here::only_from(-2);
    for level in c.level..-2 {
        for (x, y, z) in (-3..9).flat_map(|x| (-2..=2).flat_map(move |y| (-2..=2).map(move |z| (x, y, z)))) {
            here.set(CellKey { level, c: [x, y, z] }, Known { within: level == c.level, ..known });
        }
    }
    here.forget(c, true);
    let mut part = m.w.part(m.w.store().objects().filter(|x| *x != oid(100))).expect("a part");
    part.set_here(here);
    let mut mine = Machine::new(&part, source(&[B]));
    mine.to(MEET);
    let past = mine.r.past().expect("notes and states");
    let waited = past
        .states
        .range(..Frame(COME))
        .next_back()
        .is_some_and(|(_, (w, _))| w.places().cell(oid(101)) == Some(c) && !w.here().has(&c));
    assert!(waited, "it lay there before anybody came");

    let about = About::new(Frame(COME), [(c, Frame(COME))].into(), BTreeMap::new(), mine.source.entries.clone())
        .with_copies(vec![Arc::new(copy)]);
    let mut again = mine.r.again_about(about, [past.clone(), past]).expect("a state from before");
    // What it asks for on the way nobody has any more of.
    let there = (0..20).map(|_| again.run(Frame(MEET), u64::MAX)).find(|r| *r != Err(Failed::Lacks));
    assert_eq!(there, Some(Ok(true)));
    let worked = again.worked().expect("nothing is open").arrival;
    let at = |w: &World, x: u128| w.store().get::<Transform>(oid(x)).expect("it is there").pos;
    for x in [100, 101] {
        let (lies, should) = (at(&worked.world, x), at(truth.world(), x));
        assert!(
            lies.iter().zip(should).all(|(a, b)| (a - b).abs() < 0.05),
            "{x} lies at {lies:?} and not at {should:?}"
        );
    }
}
