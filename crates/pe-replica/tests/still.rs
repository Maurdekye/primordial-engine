//! (Regions, step 4) Where nobody is, time stands still, in a place that is loaded too: what moved stops in mid-air, a roll-back
//! stops it at the same frame, and what something that runs touches goes on.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_core::coords::CellKey;
use pe_replica::mock::MockClock;
use pe_replica::replica::cells::Arrival;
use pe_replica::replica::stood::CAUGHT_UP;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, DomainId, EntrySource, Frame, HostTime, ObjectId, Offset, Pos, Replica, SignedEntry, SimRate};
use pe_sim::Transform;
use pe_world::components::{Access, Collider, Light, Playback, RigidBody, body_kind, shape_kind};
use pe_world::here::{CellState, Here, Known};
use pe_world::{BlobStore, GENESIS, Input, InputSettings, World, perm};

/// Is thrown up beside the slab's way, and another in it.
const FLIES: u128 = 20;
const UNDER: u128 = 21;
/// Rests on the ground below the slab, and another elsewhere.
const RESTS: u128 = 22;
const BESIDE: u128 = 23;
/// 8 m wide, so its places are 16 times as wide as the boxes', and are in range from far away. It falls from 40 m up.
const SLAB: u128 = 24;
const FAR: u128 = 25;
const THINGS: [u128; 6] = [FLIES, UNDER, RESTS, BESIDE, SLAB, FAR];
/// The frame at which the only player goes to 300 m away.
const GOES: u64 = 20;
const MASS: f32 = 62.5;
/// Cells of 32 m, one for each site.
const SITE: i32 = -5;
/// From 256 m on, every cell is here: the floor lies in one.
const ALL_FROM: i32 = -2;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn pos(x: f64, y: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, 16.0])).expect("in range")
}

/// Without the slab, `alone`.
fn genesis(keys: &TestKeys, alone: bool) -> World {
    let mut w = World::new(1, BlobStore::default());
    let k = keys.key(0);
    w.set_member(k, perm::EDITOR | perm::ADMIN);
    w.create(oid(8), None, k, GENESIS).expect("made");
    w.set_access(oid(8), Access::default()).expect("the settings");
    w.set_sim_range(1).expect("a range");
    let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
    w.set_input_settings(settings).expect("within what is allowed");
    let mut make = |id: u128, at: Pos, kind: u32, half: [f32; 3], density: f32| {
        let id = oid(id);
        w.create(id, None, k, GENESIS).expect("made");
        w.insert(id, Transform::at(at)).expect("placed");
        let body =
            RigidBody { kind, friction: 0.6, gravity_scale: 1.0, may_sleep: 1, density, ..RigidBody::DYNAMIC_DEFAULT };
        w.insert(id, body).expect("a body");
        w.insert(id, Collider { kind: shape_kind::BOX, size: half, ..Collider::default() }).expect("a shape");
    };
    make(1, pos(144.0, -0.5), body_kind::STATIC, [200.0, 0.5, 20.0], 0.0);
    for (id, x) in [(FLIES, 40.0), (UNDER, 51.0), (RESTS, 49.0), (BESIDE, 30.0), (FAR, 300.0)] {
        make(id, pos(x, 0.25), body_kind::DYNAMIC, [0.25; 3], 500.0);
    }
    if !alone {
        make(SLAB, pos(50.0, 40.0), body_kind::DYNAMIC, [4.0, 0.5, 4.0], 50.0);
    }
    let song = Playback { position: 0, anchor: 5, duration: 9_000_000, period: 0, playing: 1, _pad: 0 };
    w.insert(oid(RESTS), song).expect("a song");
    w
}

/// Every cell that anything here reaches into, with all that is smaller in those of the boxes.
fn all_here() -> Here {
    let mut here = Here::only_from(ALL_FROM);
    for level in SITE..ALL_FROM {
        let known = Known { state: CellState::Whole { since: Frame(0) }, within: level == SITE };
        for (x, y, z) in (-3..12).flat_map(|x| (-1..=1).flat_map(move |y| (-1..=1).map(move |z| (x, y, z)))) {
            here.set(CellKey { level, c: [x, y, z] }, known);
        }
    }
    here
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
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

const CLOCK: MockClock = MockClock { rate: SimRate::DEFAULT, start: HostTime(1_234_567_891) };

struct Game {
    r: ReplicaImpl<PeWorld>,
    source: Source,
    by: EntryBuilder,
}

impl Game {
    fn new() -> Game {
        Game::of(|keys| genesis(keys, false))
    }

    /// The slab falls on whatever hangs there meanwhile.
    fn without_the_slab() -> Game {
        Game::of(|keys| genesis(keys, true))
    }

    /// A part of the world that has all of it, cell by cell: so a place can come in. Without the slab.
    fn part() -> Game {
        Game::of(|keys| {
            let mut w = genesis(keys, true);
            w.set_here(all_here());
            w
        })
    }

    fn of(genesis: impl Fn(&TestKeys) -> World) -> Game {
        let keys = TestKeys::new(41, 1);
        let mut config = ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = u64::MAX;
        let r = ReplicaImpl::new(PeWorld::new(genesis(&keys), DomainId(0)), config).expect("a replica").with_places();
        let mut g = Game { r, source: Source::default(), by: EntryBuilder::new(&keys, 0) };
        let (comes, up) = (g.stands(2, 48.0), |v: f32| [0.0, v * MASS, 0.0]);
        g.know(comes);
        for (id, v) in [(FLIES, 6.0), (UNDER, 8.0)] {
            let push = g.signed(3, Input::Push { object: oid(id), impulse: up(v), at: None });
            g.know(push);
        }
        g
    }

    fn signed(&mut self, f: u64, input: Input) -> SignedEntry {
        self.by.next(Class::Input, Frame(f), Bytes::from(input.encode()))
    }

    fn stands(&mut self, f: u64, x: f64) -> SignedEntry {
        let centres = Centres::of(pos(x, 1.0), ORDINARY).expect("a place");
        // They come without one, since the next would be too soon after it.
        self.signed(f, Input::Present { centres, jumps: f > 2 })
    }

    fn know(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        self.source.entries.entry(f).or_default().push(e);
        self.source.changed = Some(self.source.changed.map_or(f, |c| c.min(f)));
    }

    fn to(&mut self, f: u64) {
        self.r.advance(Frame(f), &mut self.source);
        assert_eq!((self.r.frame(), self.r.faults()), (Frame(f), 0));
    }

    fn world(&self) -> &World {
        self.r.world().world()
    }

    /// Where each thing is, and its speed.
    fn all(&self) -> Vec<(Transform, [f32; 3])> {
        let pose = |x| *self.world().store().get::<Transform>(oid(x)).expect("placed");
        THINGS.map(|x| (pose(x), self.r.physics().velocity(oid(x)).expect("a body").0)).to_vec()
    }

    fn height(&self, x: u128) -> f64 {
        (self.world().store().get::<Transform>(oid(x)).expect("placed").pos)[1]
    }
}

/// Their player gone, the boxes stop where they are and the slab, whose places are larger, falls on. Red without the question.
#[test]
fn what_nobody_is_with_stops_in_the_air() {
    let mut g = Game::new();
    let goes = g.stands(GOES, 300.0);
    g.know(goes);
    g.to(GOES);
    let left = g.all();
    assert!(g.height(FLIES) > 1.0 && left[0].1[1] > 1.0, "it flies up");
    assert!(g.r.runs(oid(FLIES)) && g.r.runs(oid(RESTS)));
    g.to(GOES + 60);
    let now = g.all();
    assert_eq!(now[..4], left[..4], "they stand, with their speeds");
    assert!(g.height(SLAB) < 38.0, "it falls");
    assert_eq!(
        [FLIES, UNDER, RESTS, BESIDE, SLAB, FAR].map(|x| g.r.runs(oid(x))),
        [false, false, false, false, true, false],
        "the last one was left when they came, and stands until its state of now is in"
    );
    assert!(g.r.physics().stands(oid(FLIES)) && !g.r.physics().stands(oid(SLAB)));
    assert_eq!([FLIES, RESTS].map(|x| g.world().stands_since(&[oid(x)])), [Some(GOES); 2]);
    assert_eq!([SLAB, FAR].map(|x| g.world().stands_since(&[oid(x)])), [None, Some(2)]);
}

/// The first frame at whose start `g` has `x` in another cell than now, looked at up to `most` frames on, and that cell.
fn crosses(g: &mut Game, x: u128, most: u64) -> (u64, CellKey) {
    let cell = |g: &Game| g.world().places().cell(oid(x)).expect("it lies somewhere");
    let from = cell(g);
    for _ in 0..most {
        let f = g.r.frame().0 + 1;
        g.to(f);
        if cell(g) != from {
            return (f, cell(g));
        }
    }
    panic!("{x} stays in {from:?}, at {:?}", g.world().store().get::<Transform>(oid(x)));
}

/// The player goes 60 m on, and a box flies back into the place they left, where another has stood since. The state of the very frame
/// at which it is in says that it stopped only now, so whoever gets that place then has it as everybody else does. Red without a row
/// from the end of the frame: they take it for one that stood since the player left.
#[test]
fn what_flies_into_a_standing_place_stopped_as_it_came() {
    // A second after the first pushes: they took most of what somebody may push in one.
    const LEAVES: u64 = 72;
    let acts = |g: &mut Game| {
        let e = g.signed(70, Input::Push { object: oid(FLIES), impulse: [-14.0 * MASS, 3.5 * MASS, 0.0], at: None });
        [e, g.stands(LEAVES, 90.0)].into_iter().for_each(|e| g.know(e));
    };
    let mut scout = Game::part();
    acts(&mut scout);
    scout.to(LEAVES + 1);
    let (x, cell) = crosses(&mut scout, FLIES, 60);
    assert_eq!(scout.world().places().cell(oid(BESIDE)), Some(cell), "the other one's place");
    assert_eq!(scout.world().cell_stands(&cell), Some(LEAVES));

    let mut has = Game::part();
    acts(&mut has);
    has.r.keep_state(Frame(x));
    has.to(x);
    let rows = |g: &Game| [FLIES, BESIDE].map(|x| g.world().stands_since(&[oid(x)]));
    assert_eq!(rows(&has), [Some(x), Some(LEAVES)], "in the state already");
    has.to(x + 1);
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: true };
    let place = has.r.cells_at(Frame(x), &[(cell, known)]).expect("a kept state");

    // Without that place, until now.
    let mut gets = Game::of(|keys| {
        let w = genesis(keys, true);
        let there = w.things_in(&[(cell, true)]);
        assert_eq!(there, [oid(BESIDE)].into());
        let mut here = all_here();
        here.forget(cell, true);
        let mut p = w.part(w.store().objects().filter(|x| !there.contains(x))).expect("a part");
        p.set_here(here);
        p
    });
    acts(&mut gets);
    gets.to(x + 1);
    gets.r.arrive(place).expect("a frame it still has");
    for f in [x + 2, x + 40] {
        has.to(f);
        gets.to(f);
        assert_eq!((rows(&gets), poses_of(&gets, &[FLIES, BESIDE])), (rows(&has), poses_of(&has, &[FLIES, BESIDE])));
    }
    assert_eq!(rows(&has), [Some(x), Some(LEAVES)]);
}

/// The player goes away from a place with nothing in it, and a box flies in there and stops. When they come back it is woken as any
/// other, and falls on. Red without a mark from what stopped there: nothing wakes the place, and the box hangs in the air.
#[test]
fn what_flies_into_an_empty_place_is_woken() {
    let mut g = Game::of(|keys| genesis(keys, true));
    let push = g.signed(110, Input::Push { object: oid(UNDER), impulse: [11.0 * MASS, 8.0 * MASS, 0.0], at: None });
    let (goes, back) = (g.stands(112, 16.0), g.stands(300, 48.0));
    [push, goes, back].into_iter().for_each(|e| g.know(e));
    g.to(113);
    let (x, cell) = crosses(&mut g, UNDER, 150);
    assert_eq!(g.world().cell_stands(&cell), Some(x));
    g.to(299);
    let hangs = poses_of(&g, &[UNDER]);
    assert!(g.height(UNDER) > 1.0 && !g.r.runs(oid(UNDER)), "it hangs at {} m", g.height(UNDER));
    g.to(305);
    assert_eq!(poses_of(&g, &[UNDER]), hangs, "until its state of 300 is in");
    assert!(wake(&mut g) >= 1);
    g.to(380);
    assert!(g.height(UNDER) < 1.0, "down again, not at {} m", g.height(UNDER));
}

/// Somebody hears late that the player went, and of another act before it: they stop everything at the same frame, bit for bit.
/// Red with the frame at which it was heard taken for the one at which it was so.
#[test]
fn whoever_hears_of_it_late_stops_it_at_the_same_frame() {
    let (mut early, mut late) = (Game::new(), Game::new());
    let both = |g: &mut Game| {
        let push = g.signed(12, Input::Push { object: oid(FAR), impulse: [0.0, 200.0, 0.0], at: None });
        [push, g.stands(GOES, 300.0)]
    };
    let [first, second] = [&mut early, &mut late].map(both);
    first.into_iter().for_each(|e| early.know(e));
    early.to(150);
    late.to(55);
    assert!(late.r.runs(oid(FLIES)));
    second.into_iter().for_each(|e| late.know(e));
    late.to(56);
    assert!(!late.r.runs(oid(FLIES)));
    late.to(150);
    assert_eq!(late.all(), early.all());
    assert_eq!(late.r.physics().physics_hash().unwrap(), early.r.physics().physics_hash().unwrap());
    let rows = |g: &Game| [FLIES, UNDER, RESTS].map(|x| g.world().stands_since(&[oid(x)]));
    assert_eq!(rows(&late), rows(&early));
}

/// The slab hits what hangs in its way: that goes on with it, and nothing says any more that it stood. What it doesn't touch
/// stays. Red with standing things passed through.
#[test]
fn what_is_touched_goes_on() {
    let mut g = Game::new();
    let goes = g.stands(GOES, 300.0);
    g.know(goes);
    g.to(GOES + 1);
    let (hangs, beside) = (g.height(UNDER), g.height(FLIES));
    assert!(hangs > 1.5, "it hangs at {hangs} m");
    let mut f = GOES + 1;
    while !g.r.runs(oid(UNDER)) {
        f += 1;
        assert!(f < 220, "the slab at {} m never got to it", g.height(SLAB));
        g.to(f);
    }
    assert!((g.height(SLAB) - hangs).abs() < 2.0, "as the slab comes: {}", g.height(SLAB));
    let taken_along = g.r.physics().island_of(oid(UNDER));
    assert!(taken_along.contains(&oid(SLAB)));
    assert_eq!(g.world().stands_since(&taken_along), None);
    g.to(f + 90);
    assert!(g.height(UNDER) < 1.0 && g.r.physics().is_awake(oid(RESTS)).is_ok(), "down with it");
    assert_eq!(g.height(FLIES), beside, "it wasn't touched");
}

/// Somebody comes back after `back - GOES` frames. Whoever had the place loaded all the while and whoever has it from a copy kept
/// long before that make the same of it, bit for bit. Gives who is back, and whoever never left.
fn comes_back(back: u64) -> (Game, Game) {
    let (mut g, mut stayed) = (Game::part(), Game::part());
    let goes = g.stands(GOES, 300.0);
    g.know(goes);
    g.r.keep_state(Frame(GOES + 9));
    g.to(GOES + 10);
    let places = g.world().places();
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: true };
    let cells: BTreeSet<_> = [FLIES, UNDER, RESTS, BESIDE].iter().filter_map(|&x| places.cell(oid(x))).collect();
    let cells: Vec<_> = cells.into_iter().map(|c| (c, known)).collect();
    assert!(cells.iter().all(|(c, _)| g.world().cell_stands(c) == Some(GOES)));
    let kept = g.r.cells_at(Frame(GOES + 9), &cells).expect("a kept state");

    let e = g.stands(back, 48.0);
    g.know(e);
    g.r.keep_state(Frame(back));
    g.to(back + 1);
    assert!(!g.r.runs(oid(FLIES)), "it stands until its state of this frame is in");
    let loaded = g.r.cells_at(Frame(back), &cells).expect("a kept state");
    let woken = [&kept, &loaded].map(|a| {
        let s = g.r.stood_still(a, Frame(back), CAUGHT_UP, &BTreeSet::new()).expect("a frame it has");
        s.run().expect("stepped")
    });
    assert!(woken[0].to_bytes().expect("bytes") == woken[1].to_bytes().expect("bytes"), "loaded or fetched");

    let [_, woken] = woken;
    g.r.arrive(woken).expect("kept");
    g.to(back + 60);
    stayed.to(back + 60);
    assert!([FLIES, RESTS].iter().all(|&x| g.r.runs(oid(x)) && g.world().stands_since(&[oid(x)]).is_none()));
    (g, stayed)
}

fn song(g: &Game) -> Playback {
    *g.world().store().get::<Playback>(oid(RESTS)).expect("a song")
}

/// After 3 s all of it is caught up, so it is as if nobody had gone. Red with the time it stood reckoned from the copy's frame.
#[test]
fn loaded_or_fetched_it_wakes_alike() {
    let (g, stayed) = comes_back(200);
    let pose = |g: &Game, x| *g.world().store().get::<Transform>(oid(x)).expect("placed");
    for x in [FLIES, UNDER, RESTS, BESIDE] {
        assert_eq!(pose(&g, x), pose(&stayed, x), "{x}: as if nobody had gone");
    }
    assert_eq!(song(&g), song(&stayed));
}

/// After longer than a minute a minute is caught up, and a song goes on from where it was then: for whoever only fetched the
/// place too, in which everything rests. Red with its time moved by the age of the copy.
#[test]
fn a_song_goes_on_after_a_minute() {
    let back = GOES + 3_600 + 400;
    let (g, stayed) = comes_back(back);
    assert_eq!(song(&g).anchor, song(&stayed).anchor + 400);
}

/// Every place here that is to wake gets its minute, and what comes of it goes in. How many there were.
fn wake(g: &mut Game) -> usize {
    let places = g.r.places().expect("with places");
    let jobs = places.wake_here(64);
    let n = jobs.len();
    for job in jobs {
        places.put_in(job().expect("stepped")).expect("it goes in");
    }
    n
}

fn poses(g: &Game) -> Vec<Transform> {
    poses_of(g, &[FLIES, UNDER, RESTS, BESIDE])
}

fn poses_of(g: &Game, things: &[u128]) -> Vec<Transform> {
    things.iter().map(|&x| *g.world().store().get::<Transform>(oid(x)).expect("placed")).collect()
}

/// (Piece g) Whoever has the place wakes it without being told: until it is in, it counts as on its way, and after 3 s it is as if nobody had
/// gone. Red if nothing wakes it, and if it isn't on its way meanwhile.
#[test]
fn a_place_that_is_here_wakes_by_itself() {
    let (mut g, mut stayed) = (Game::without_the_slab(), Game::without_the_slab());
    let [goes, comes] = [g.stands(GOES, 300.0), g.stands(200, 48.0)];
    g.know(goes);
    g.know(comes);
    g.to(GOES + 1);
    assert_eq!(wake(&mut g), 1, "the place they went to, where nobody was");
    g.to(199);
    assert_eq!(wake(&mut g), 0);
    g.to(210);
    let cell = g.world().places().cell(oid(FLIES)).expect("it lies somewhere");
    let on_its_way = |g: &Game| g.world().here().known(&cell).is_some_and(|k| !k.state.is_here());
    assert!(on_its_way(&g) && !g.r.runs(oid(FLIES)));
    assert!(wake(&mut g) >= 1);
    g.to(260);
    stayed.to(260);
    assert!(!on_its_way(&g) && g.r.runs(oid(FLIES)));
    assert_eq!((wake(&mut g), poses(&g), song(&g)), (0, poses(&stayed), song(&stayed)));
    assert_eq!(g.r.cell_counts().woke_late, 0);
}

/// A group without a body, `by` off along x, with a crate and a lamp at 47 m in it, and others at 302 m.
fn with_a_group(keys: &TestKeys, by: f64) -> World {
    let mut w = genesis(keys, true);
    let mut make = |id: u128, above: Option<ObjectId>, at: Pos| {
        w.create(oid(id), above, keys.key(0), GENESIS).expect("made");
        w.insert(oid(id), Transform::at(at)).expect("placed");
    };
    make(GROUP, None, Pos::ORIGIN.checked_add(Offset([by, 0.0, 0.0])).expect("in range"));
    for (id, x) in [(CRATES[0], 47.0), (CRATES[1], 302.0), (LAMPS[0], 46.0), (LAMPS[1], 304.0)] {
        make(id, Some(oid(GROUP)), pos(x, 0.25));
    }
    for x in CRATES.map(oid) {
        w.insert(x, RigidBody { friction: 0.6, density: 500.0, ..RigidBody::DYNAMIC_DEFAULT }).expect("a body");
        let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
        w.insert(x, shape).expect("a shape");
    }
    let light = Light { intensity: 1.0, range: 2.0, color: [1.0; 3], ..Light::default() };
    LAMPS.map(oid).into_iter().for_each(|x| w.insert(x, light).expect("a light"));
    w
}

const GROUP: u128 = 60;
const CRATES: [u128; 2] = [61, 62];
const LAMPS: [u128; 2] = [63, 64];

/// (@shader-reviewer) Two crates and two lamps in one group, far from each other. Where the first ones are wakes: that says nothing of the others.
/// Red with the group taken out with the place and put in again: then all else that hangs in it is a guess for good.
#[test]
fn a_place_that_wakes_leaves_the_rest_of_its_groups_alone() {
    let mut g = Game::of(|keys| with_a_group(keys, 0.0));
    let [goes, comes] = [g.stands(GOES, 300.0), g.stands(200, 48.0)];
    g.know(goes);
    g.know(comes);
    g.to(GOES + 1);
    let mut woke = wake(&mut g);
    g.to(199);
    woke += wake(&mut g);
    assert!(woke >= 1, "the place of the others, as they come there");
    g.to(210);
    assert!(wake(&mut g) >= 1);
    g.to(260);
    let (w, all) = (g.world(), CRATES.into_iter().chain(LAMPS).chain([GROUP]));
    assert!(!w.here().is_all(), "a part by now");
    for x in all {
        assert!(!w.open().things.contains_key(&oid(x)), "{x} is a guess");
        let cell = w.places().cell(oid(x));
        assert!(cell.is_none_or(|c| !w.open().cells.contains_key(&c)), "the cell of {x} is partly a guess");
    }
    assert!(g.r.runs(oid(CRATES[0])));
}

/// A place comes in which the group that something in it hangs in has been moved: so what else hangs in it is somewhere else too, and is a guess.
/// Red with the group staying as it was.
#[test]
fn a_group_that_was_moved_moves_what_else_hangs_in_it() {
    let [mut g, mut theirs] = [0.0, 1.0].map(|by| {
        Game::of(|keys| {
            let mut w = with_a_group(keys, by);
            w.set_here(all_here());
            w
        })
    });
    // The state of a frame is kept with the step after it.
    theirs.r.keep_state(Frame(30));
    g.to(30);
    theirs.to(31);
    let cells = [CRATES[0], LAMPS[0]].map(|x| theirs.world().places().cell(oid(x)).expect("it lies somewhere"));
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    let cells: BTreeSet<CellKey> = cells.into_iter().collect();
    let cells: Vec<_> = cells.into_iter().map(|c| (c, known)).collect();
    let came = theirs.r.cells_at(Frame(30), &cells).expect("a kept state");
    assert!(came.ids.contains(&oid(GROUP)) && !came.ids.contains(&oid(CRATES[1])));
    g.r.arrive(Arrival { replaces: true, ..came }).expect("a frame it still has");
    g.to(31);
    let places = g.world().places();
    let at = |x: u128| {
        let at = places.thing(oid(x)).and_then(|t| t.at.as_ref()).expect("it lies somewhere");
        (at.pos - Pos::ORIGIN).0[0]
    };
    for (x, was) in [(CRATES[0], 47.0), (LAMPS[0], 46.0), (CRATES[1], 302.0), (LAMPS[1], 304.0)] {
        assert!((at(x) - was - 1.0).abs() < 0.01, "{x} is at {} m", at(x));
    }
    let open = |x: u128| g.world().open().things.contains_key(&oid(x));
    assert_eq!([CRATES[0], LAMPS[0], CRATES[1], LAMPS[1]].map(open), [false, false, true, true]);
}

/// An action from before the player went comes only after the place woke: it is woken anew, from what lay there with it. Red with
/// what came of the first time put in once more.
#[test]
fn a_late_action_from_before_wakes_it_anew() {
    let (mut g, mut stayed) = (Game::without_the_slab(), Game::without_the_slab());
    let acts = |g: &mut Game| {
        let push = g.signed(12, Input::Push { object: oid(BESIDE), impulse: [0.0, 300.0, 0.0], at: None });
        [push, g.stands(GOES, 300.0), g.stands(200, 48.0)]
    };
    let [late, goes, comes] = acts(&mut g);
    let [push, ..] = acts(&mut stayed);
    stayed.know(push);
    g.know(goes);
    g.know(comes);
    g.to(205);
    assert!(wake(&mut g) >= 1);
    g.to(210);
    g.know(late);
    g.to(215);
    assert_eq!(wake(&mut g), 1, "the one place that it changed");
    g.to(260);
    stayed.to(260);
    assert_eq!(poses(&g), poses(&stayed));
    assert_eq!(wake(&mut g), 0);
}

/// The word that somebody came turns out void: the place stands again as it did, and doesn't go on by itself.
#[test]
fn if_nobody_came_after_all_it_stands_again() {
    let mut g = Game::without_the_slab();
    let [goes, comes] = [g.stands(GOES, 300.0), g.stands(200, 48.0)];
    g.know(goes);
    g.know(comes);
    g.to(150);
    let stood = poses(&g);
    g.to(205);
    assert!(wake(&mut g) >= 1);
    g.to(230);
    assert_ne!(poses(&g), stood);
    g.source.entries.remove(&Frame(200));
    g.source.changed = Some(Frame(200));
    g.to(231);
    g.to(232);
    assert_eq!(poses(&g), stood);
    assert!(!g.r.runs(oid(FLIES)));
}

/// What asking for whom time runs costs a step in which much moves, all of it where somebody is.
#[test]
#[ignore = "a table, release only"]
fn what_asking_costs() {
    println!("moving | step, asking (with what moved placed already) | us, medians of 100");
    for n in [100u32, 1_000, 4_000] {
        let mut g = Game::of(|keys| {
            let mut w = genesis(keys, true);
            for i in 0..n {
                let id = oid(10_000 + u128::from(i));
                let at = pos(40.0 + f64::from(i % 20), 3.0 + f64::from(i / 200));
                let at = at.checked_add(Offset([0.0, 0.0, f64::from(i / 20 % 10) - 5.0])).expect("in range");
                w.create(id, None, keys.key(0), GENESIS).expect("made");
                w.insert(id, Transform::at(at)).expect("placed");
                w.insert(id, RigidBody { density: 500.0, ..RigidBody::DYNAMIC_DEFAULT }).expect("a body");
                let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
                w.insert(id, shape).expect("a shape");
            }
            w
        });
        g.to(20);
        let (mut steps, mut asks) = (Vec::new(), Vec::new());
        for f in 21..121 {
            let t = std::time::Instant::now();
            g.to(f);
            steps.push(t.elapsed());
            let t = std::time::Instant::now();
            g.r.ask_again();
            asks.push(t.elapsed());
        }
        [&mut steps, &mut asks].into_iter().for_each(|t| t.sort_unstable());
        println!("{n:6} | {:8.1} {:8.1}", steps[50].as_secs_f64() * 1e6, asks[50].as_secs_f64() * 1e6);
        assert!(g.r.runs(oid(10_000)));
    }
}
