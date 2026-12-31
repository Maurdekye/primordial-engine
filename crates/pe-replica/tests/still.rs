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
use pe_seams::presence::walking::{Came, CellAsk, Says, Zone};
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, Frame, Hash, HostTime, ObjectId, Offset, Pos, Replica, Sealed, SignedEntry, SimRate,
};
use pe_sim::{Component, Transform};
use pe_world::components::{Access, Collider, Light, Playback, RigidBody, body_kind, shape_kind};
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::here::{CellState, Here, Known};
use pe_world::presence::{Start, Started};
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
    horizon: Option<Frame>,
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
    fn horizon(&self) -> Option<Frame> {
        self.horizon
    }
}

const CLOCK: MockClock = MockClock { rate: SimRate::DEFAULT, start: HostTime(1_234_567_891) };

struct Game {
    r: ReplicaImpl<PeWorld>,
    source: Source,
    by: EntryBuilder,
    /// Whether a copy steps whatever is older than a few frames beside it.
    beside: bool,
}

impl Game {
    fn new() -> Game {
        Game::of(|keys| genesis(keys, false))
    }

    /// The slab falls on whatever hangs there meanwhile.
    fn without_the_slab() -> Game {
        Game::of(|keys| genesis(keys, true))
    }

    /// The same, with a copy that steps older changes beside the game.
    fn without_the_slab_beside() -> Game {
        let mut g = Game::set_up(|keys| genesis(keys, true), 6);
        g.beside = true;
        g.r = g.r.with_reruns().with_swaps(15);
        g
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
        Game::set_up(genesis, u64::MAX)
    }

    /// `cap`: how many frames the game itself steps again at most.
    fn set_up(genesis: impl Fn(&TestKeys) -> World, cap: u64) -> Game {
        let keys = TestKeys::new(41, 1);
        let mut config = ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = cap;
        if cap < u64::MAX {
            // A copy takes the running world's place only at one of these.
            config.cut_every = 8;
        }
        let r = ReplicaImpl::new(PeWorld::new(genesis(&keys), DomainId(0)), config).expect("a replica").with_places();
        let mut g = Game { r, source: Source::default(), by: EntryBuilder::new(&keys, 0), beside: false };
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
        self.signed(f, Input::Present { centres, jumps: f > 2, angle: None })
    }

    fn know(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        self.source.entries.entry(f).or_default().push(e);
        self.source.changed = Some(self.source.changed.map_or(f, |c| c.min(f)));
    }

    fn to(&mut self, f: u64) {
        self.source.horizon = self.beside.then(|| Frame(f.saturating_sub(120)));
        self.r.advance(Frame(f), &mut self.source);
        // A copy that has just taken the running world's place stands some frames back, and is stepped on by the next call.
        if self.beside && self.r.frame() < Frame(f) {
            self.r.advance(Frame(f), &mut self.source);
        }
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
        let at = self.world().store().get::<Transform>(oid(x)).expect("placed").root_pos().expect("a root");
        (at - Pos::ORIGIN).0[1]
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

/// (@engine-architect) A box flies into a place that isn't here and where nobody is, and waits there as a guess. Later the player comes, and
/// nobody has the place: it begins with nothing, or from a copy that somebody had. No copy can have the box, and it is there all the same,
/// goes on from where it waited, and is no guess any more. Red with whatever isn't among what comes gone, and with the box left hanging.
#[test]
fn what_waited_in_a_place_that_was_never_here_stays_once_it_begins() {
    // Once the box lies on the floor again after its first push, so it is still high up where it stops.
    const LEAVES: u64 = 102;
    let acts = |g: &mut Game| {
        let e = g.signed(100, Input::Push { object: oid(FLIES), impulse: [-14.0 * MASS, 5.5 * MASS, 0.0], at: None });
        [e, g.stands(LEAVES, 90.0), g.stands(300, 48.0)].into_iter().for_each(|e| g.know(e));
    };
    let mut has = Game::part();
    acts(&mut has);
    has.r.keep_state(Frame(LEAVES + 1));
    has.to(LEAVES + 2);
    let cell = has.world().places().cell(oid(BESIDE)).expect("it lies there");
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    for from_a_copy in [false, true] {
        let mut g = Game::of(|keys| {
            let w = genesis(keys, true);
            let mut here = all_here();
            // Only this one. What is smaller in it is known to be empty: in the game a player asks for that where something of theirs looks into it,
            // and as long as it is missing the box is a guess.
            here.forget(cell, false);
            let mut p = w.part(w.store().objects().filter(|x| *x != oid(BESIDE))).expect("a part");
            p.set_here(here);
            p
        });
        acts(&mut g);
        g.r.keep_state(Frame(300));
        g.to(310);
        assert_eq!(g.world().places().cell(oid(FLIES)), Some(cell), "it is over there");
        assert!(g.world().open().things.contains_key(&oid(FLIES)) && !g.world().here().has(&cell));
        let hangs = g.height(FLIES);
        assert!(hangs > 1.0, "it hangs at {hangs} m");
        let copy = has.r.cells_at(Frame(LEAVES + 1), &[(cell, known)]).expect("a kept state");
        let places = g.r.places().expect("with places");
        let begins = if from_a_copy {
            let copy: Sealed = Box::new(copy);
            let run = places.wake(&copy, Frame(300)).expect("a state of that frame");
            run().expect("stepped")
        } else {
            places.empty_place(&[cell], Frame(300)).expect("a state of that frame")
        };
        places.put_in(begins).expect("it goes in");
        let is = |g: &Game| {
            let (w, pos) = (g.world(), g.world().store().get::<Transform>(oid(FLIES)).map(|t| t.pos));
            let known = w.here().known(&cell);
            format!(
                "{}: {pos:?} in {:?}, {known:?}, {:?}, {:?}",
                g.r.frame().0,
                w.places().cell(oid(FLIES)),
                w.cell_stands(&cell),
                w.open()
            )
        };
        g.to(311);
        let began = is(&g);
        g.to(420);
        assert!(
            g.world().here().has(&cell) && !g.world().open().things.contains_key(&oid(FLIES)),
            "{from_a_copy}: hung at {hangs}, then {began}, now {}",
            is(&g)
        );
        assert_eq!(g.world().places().cell(oid(FLIES)), Some(cell), "{from_a_copy}: once, and where it was");
        assert!(g.height(FLIES) < 1.0, "{from_a_copy}: it fell down, and isn't at {} m", g.height(FLIES));
        assert_eq!(g.world().store().exists(oid(BESIDE)), from_a_copy, "as in the copy");
    }
}

/// (@engine-architect, @diverge-eng) Somebody is in a place with an older copy of it while a newer one is fetched, which takes longer than states
/// are kept. A box flies in there meanwhile. The newer copy goes in as of now: what was in the place before is as that has it, and the box
/// stays, since whoever had the copy couldn't know of it. Red with everything cleared that the copy hasn't got.
#[test]
fn what_came_into_an_older_copy_stays_when_the_newer_one_comes() {
    const PUSHED: u64 = 70;
    let z = |g: &Game| g.world().store().get::<Transform>(oid(BESIDE)).expect("placed").pos[2];
    // Whoever had it last pushed the one that lies there.
    let mut has = Game::part();
    let cell = has.world().places().cell(oid(BESIDE)).expect("it lies there");
    let first = z(&has);
    let push = has.signed(10, Input::Push { object: oid(BESIDE), impulse: [0.0, 0.0, 1.9 * MASS], at: None });
    has.know(push);
    has.r.keep_state(Frame(PUSHED));
    has.to(PUSHED);
    assert!((z(&has) - first).abs() > 0.2, "it was pushed: {} from {first}", z(&has));
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    let mut copy = has.r.cells_at(Frame(PUSHED), &[(cell, known)]).expect("a kept state");
    copy.replaces = true;
    assert!(copy.ids.contains(&oid(BESIDE)) && !copy.ids.contains(&oid(FLIES)));

    let mut g = Game::part();
    // Past the one that lies there, not against it.
    let push = Input::Push { object: oid(FLIES), impulse: [-14.0 * MASS, 3.5 * MASS, 4.0 * MASS], at: None };
    let push = g.signed(PUSHED, push);
    g.know(push);
    g.to(60);
    g.r.places().expect("with places").uses_older(&[(cell, Frame(50))].into());
    g.r.keep_state(Frame(200));
    g.to(201);
    assert_eq!(g.world().places().cell(oid(FLIES)), Some(cell), "it is over there");
    assert!((z(&g) - first).abs() < 0.05, "the other one lies where the older copy has it: {first}, not {}", z(&g));
    let copy: Sealed = Box::new(copy);
    let places = g.r.places().expect("with places");
    let run = places.wake(&copy, Frame(200)).expect("a state of that frame");
    places.put_in(run().expect("stepped")).expect("it goes in");
    g.to(260);
    assert!((z(&g) - z(&has)).abs() < 0.05, "as the newer copy has it, not at {}", z(&g));
    assert_eq!(g.world().places().cell(oid(FLIES)), Some(cell), "it is still there");
    assert!(!g.world().open().things.contains_key(&oid(FLIES)), "and no guess");
    assert!(g.height(FLIES) < 1.0 && g.r.physics().has_body(oid(FLIES)));
}

/// (`986p1`) Somebody builds something in a place just after the frame of the copy that it goes on from, while nobody is there: they are only on their way over. It lies there already as the older copy begins to be used,
/// and it stays all the same. Red with what lay there then taken for part of the older copy: then it was gone for whoever built it, and for nobody else.
#[test]
fn what_was_built_just_after_the_copy_stays_as_the_place_wakes() {
    const COPIED: u64 = 70;
    let mut has = Game::part();
    let cell = has.world().places().cell(oid(BESIDE)).expect("it lies there");
    let mut at = *has.world().store().get::<Transform>(oid(BESIDE)).expect("placed");
    at.pos[1] += 2.0;
    has.r.keep_state(Frame(COPIED));
    has.to(COPIED);
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    let mut copy = has.r.cells_at(Frame(COPIED), &[(cell, known)]).expect("a kept state");
    copy.replaces = true;

    let mut g = Game::part();
    // Only whoever has the whole domain keeps the edits that an older copy lacks, and by now everybody has.
    g.to(1);
    g.r.hold_everything();
    assert!(g.world().holds_all().is_some());
    let before: BTreeSet<ObjectId> = g.world().store().objects().collect();
    let rows = vec![Row::of(&at)];
    let ops = vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }];
    let t =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    let builds = g.by.next(Class::Edit, Frame(COPIED + 5), Bytes::from(t.encode()));
    g.know(builds);
    g.to(150);
    let built: Vec<ObjectId> = g.world().store().objects().filter(|x| !before.contains(x)).collect();
    assert!(matches!(built[..], [x] if g.world().places().cell(x) == Some(cell)), "it is there: {built:?}");
    g.r.places().expect("with places").uses_older(&[(cell, Frame(140))].into());
    g.r.keep_state(Frame(200));
    g.to(201);
    let copy: Sealed = Box::new(copy);
    let places = g.r.places().expect("with places");
    let run = places.wake(&copy, Frame(200)).expect("a state of that frame");
    places.put_in(run().expect("stepped")).expect("it goes in");
    g.to(260);
    assert!(g.world().store().exists(built[0]), "it is gone");
    assert_eq!(g.world().places().cell(built[0]), Some(cell));
    assert!(!g.world().open().things.contains_key(&built[0]), "and no guess");
}

/// (@chunks-reviewer) Somebody else deleted a box there before the copy that a place goes on from, and this player, who hasn't heard of it, has only changed theirs since then. It goes. Red with everything kept that
/// an edit since the copy had to do with.
#[test]
fn what_was_only_changed_after_the_copy_goes_if_the_copy_lacks_it() {
    const COPIED: u64 = 70;
    let edit = |g: &mut Game, f: u64, op: Op| {
        let (actor, ops) = (Actor::Person, vec![op]);
        let t = Transaction { inline: vec![], actor, label: None, preconditions: vec![], ops, blobs: vec![] };
        let e = g.by.next(Class::Edit, Frame(f), Bytes::from(t.encode()));
        g.know(e);
    };
    let mut has = Game::part();
    let cell = has.world().places().cell(oid(BESIDE)).expect("it lies there");
    edit(&mut has, 10, Op::Delete { id: Target::Existing(oid(BESIDE)) });
    has.r.keep_state(Frame(COPIED));
    has.to(COPIED);
    assert!(!has.world().store().exists(oid(BESIDE)), "it is deleted there");
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    let mut copy = has.r.cells_at(Frame(COPIED), &[(cell, known)]).expect("a kept state");
    copy.replaces = true;

    let mut g = Game::part();
    // Only whoever has the whole domain keeps the edits that an older copy lacks, and by now everybody has.
    g.to(1);
    g.r.hold_everything();
    assert!(g.world().holds_all().is_some());
    let light = Light { intensity: 3.0, ..Light::default() };
    edit(&mut g, COPIED + 5, Op::SetRow { id: Target::Existing(oid(BESIDE)), row: Row::of(&light) });
    g.to(150);
    assert!(g.world().store().has::<Light>(oid(BESIDE)), "it is there, and changed");
    g.r.places().expect("with places").uses_older(&[(cell, Frame(140))].into());
    g.r.keep_state(Frame(200));
    g.to(201);
    let copy: Sealed = Box::new(copy);
    let places = g.r.places().expect("with places");
    let run = places.wake(&copy, Frame(200)).expect("a state of that frame");
    places.put_in(run().expect("stepped")).expect("it goes in");
    g.to(260);
    assert!(!g.world().store().exists(oid(BESIDE)), "it is still here");
}

/// (@chunks-reviewer) A box stops in the air over a high floor. As the place wakes it comes down on that floor: whether the place was here all
/// the time, or begins only now, with nothing or from a copy. Red with its minute made without the floor, which lies in a larger cell: then the
/// box falls through it. And with what the floor hangs on coming out of the minute too: then all else that hangs on it is a guess.
#[test]
fn what_hung_over_a_high_floor_comes_down_on_it() {
    const LEAVES: u64 = 102;
    let acts = |g: &mut Game| {
        let e = g.signed(100, Input::Push { object: oid(FLIES), impulse: [-14.0 * MASS, 5.5 * MASS, 0.0], at: None });
        [e, g.stands(LEAVES, 90.0), g.stands(300, 48.0)].into_iter().for_each(|e| g.know(e));
    };
    let mut scout = Game::part();
    acts(&mut scout);
    scout.to(290);
    let (hangs, cell) = (scout.height(FLIES), scout.world().places().cell(oid(FLIES)).expect("it is somewhere"));
    let top = hangs - 0.7;
    assert!(top > 0.6, "it hangs too low: at {hangs} m");
    let with_a_floor = |keys: &TestKeys| {
        let mut w = genesis(keys, true);
        w.create(oid(41), None, keys.key(0), GENESIS).expect("made");
        w.insert(oid(41), Transform::at(Pos::ORIGIN)).expect("placed");
        w.create(oid(40), Some(oid(41)), keys.key(0), GENESIS).expect("made");
        w.insert(oid(40), Transform::at(pos(15.0, top - 0.1))).expect("placed");
        w.insert(oid(40), RigidBody { friction: 0.9, ..RigidBody::STATIC_DEFAULT }).expect("a body");
        let shape = Collider { kind: shape_kind::BOX, size: [15.5, 0.1, 6.0], ..Collider::default() };
        w.insert(oid(40), shape).expect("a shape");
        // The floor is in a group, with something that has nothing to do with it.
        w.create(oid(42), Some(oid(41)), keys.key(0), GENESIS).expect("made");
        w.insert(oid(42), Transform::at(pos(70.0, 0.25))).expect("placed");
        w.insert(oid(42), RigidBody { friction: 0.6, ..RigidBody::DYNAMIC_DEFAULT }).expect("a body");
        let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
        w.insert(oid(42), shape).expect("a shape");
        w
    };
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    for how in ["here", "begins empty", "from a copy"] {
        let mut g = Game::of(|keys| {
            let w = with_a_floor(keys);
            let mut here = all_here();
            if how == "here" {
                return w;
            }
            here.forget(cell, true);
            let mut p = w.part(w.store().objects().filter(|x| *x != oid(BESIDE))).expect("a part");
            p.set_here(here);
            p
        });
        acts(&mut g);
        g.r.keep_state(Frame(300));
        g.to(301);
        assert!((g.height(FLIES) - hangs).abs() < 0.01, "{how}: it hangs as before");
        if how == "here" {
            assert!(wake(&mut g) >= 1);
        } else {
            let mut has = Game::of(with_a_floor);
            has.r.keep_state(Frame(60));
            has.to(61);
            let copy: Sealed = Box::new(has.r.cells_at(Frame(60), &[(cell, known)]).expect("a kept state"));
            let places = g.r.places().expect("with places");
            let begins = match how {
                "from a copy" => places.wake(&copy, Frame(300)).expect("a kept state")().expect("stepped"),
                _ => places.empty_place(&[cell], Frame(300)).expect("a kept state"),
            };
            places.put_in(begins).expect("it goes in");
        }
        g.to(480);
        let lies = g.height(FLIES);
        assert!((lies - top - 0.25).abs() < 0.1, "{how}: it lies at {lies} m, and the floor at {top} m");
        assert!(
            !g.world().open().things.contains_key(&oid(42)),
            "{how}: what else is in the floor's group is no guess"
        );
    }
}

/// (@engine-architect) Somebody else begins the place in which a box of this player's waits, and knows nothing of it. What they give doesn't take
/// the box away: it stays a guess until they have been told, however often the place comes, and whatever made it a guess. Red with whatever isn't
/// among what comes gone, and the second time with only the first look at the place sparing it.
#[test]
fn what_waits_in_a_place_that_somebody_else_begins_stays() {
    [false, true].into_iter().for_each(begun_by_somebody_else);
}

/// `before`: whether the box was a guess for another reason already.
fn begun_by_somebody_else(before: bool) {
    const LEAVES: u64 = 102;
    let part = |keys: &TestKeys, but: u128, cell: Option<CellKey>| {
        let w = genesis(keys, true);
        let mut here = all_here();
        cell.into_iter().for_each(|c| here.forget(c, true));
        let mut p = w.part(w.store().objects().filter(|x| *x != oid(but))).expect("a part");
        p.set_here(here);
        p
    };
    let cell = Game::part().world().places().cell(oid(BESIDE)).expect("it lies there");
    // The other one's world, in which nobody ever saw the box.
    let mut theirs = Game::of(|keys| part(keys, FLIES, None));
    let mut g = Game::of(|keys| {
        let mut p = part(keys, BESIDE, Some(cell));
        p.mark_open(before.then_some(oid(FLIES)), Frame(0));
        p
    });
    let push = g.signed(100, Input::Push { object: oid(FLIES), impulse: [-14.0 * MASS, 5.5 * MASS, 0.0], at: None });
    let begins = Started::From(vec![Start::Empty { lowest: cell, size: [1; 3] }]);
    let all = [g.stands(LEAVES, 90.0), g.stands(300, 48.0), g.signed(301, Input::Started(begins))];
    g.know(push);
    for e in all {
        [&mut g, &mut theirs].into_iter().for_each(|m| m.know(e.clone()));
    }
    theirs.r.keep_state(Frame(312));
    theirs.r.keep_state(Frame(300));
    // Where they have it, it gets its minute, and until then nobody can be given it.
    theirs.to(305);
    assert!(wake(&mut theirs) >= 1);
    [&mut g, &mut theirs].into_iter().for_each(|m| m.to(312));
    assert_eq!(g.world().places().cell(oid(FLIES)), Some(cell));
    assert!(g.world().used_since(&cell).is_some(), "it has begun, by everybody's word");
    let known = Known { state: CellState::Started { since: Frame(312) }, within: false };
    // Beside it lies one that is here, so all that comes takes the place of what is.
    let beside = g.world().places().cell(oid(FAR)).expect("it lies somewhere");
    assert!(beside != cell && g.world().here().has(&beside));
    for (f, cells) in [(312, vec![cell]), (330, vec![cell]), (345, vec![cell, beside])] {
        theirs.r.keep_state(Frame(f));
        g.to(f);
        theirs.to(f + 1);
        let known: Vec<_> = cells.iter().map(|c| (*c, known)).collect();
        let came = theirs.r.cells_at(Frame(f), &known);
        let has: Vec<_> = cells.iter().map(|c| theirs.world().here().known(c)).collect();
        let came = came.unwrap_or_else(|| {
            panic!("before {before}, {f}: {has:?}, nothing kept, or a guess: {:?}", theirs.world().open())
        });
        assert!(!came.ids.contains(&oid(FLIES)));
        let replaces = f > 312;
        g.r.arrive(Arrival { replaces, ..came }).expect("a frame it still has");
        [&mut g, &mut theirs].into_iter().for_each(|m| m.to(f + 5));
        assert!(g.world().store().exists(oid(BESIDE)), "{f}: the place came");
        assert_eq!(g.world().places().cell(oid(FLIES)), Some(cell), "{f}: the box is there still");
        assert!(g.world().open().things.contains_key(&oid(FLIES)), "{f}: as a guess, since nobody else knows of it");
    }
}

/// (@chunks-reviewer) A box that is a guess for another reason flies into a place that nobody has, and the place begins on this very machine. The
/// box doesn't come along as something certain, and it isn't dropped either: it stays where it is, as a guess, until somebody says how it is or
/// something touches it. Red with only what is a guess for that place alone waiting.
#[test]
fn what_was_a_guess_before_waits_too() {
    const LEAVES: u64 = 102;
    let cell = Game::part().world().places().cell(oid(BESIDE)).expect("it lies there");
    let mut g = Game::of(|keys| {
        let w = genesis(keys, true);
        let mut here = all_here();
        here.forget(cell, true);
        let mut p = w.part(w.store().objects().filter(|x| *x != oid(BESIDE))).expect("a part");
        p.set_here(here);
        p.mark_open([oid(FLIES)], Frame(0));
        p
    });
    let push = g.signed(100, Input::Push { object: oid(FLIES), impulse: [-14.0 * MASS, 5.5 * MASS, 0.0], at: None });
    [push, g.stands(LEAVES, 90.0), g.stands(300, 48.0)].into_iter().for_each(|e| g.know(e));
    g.r.keep_state(Frame(300));
    g.to(310);
    let open = g.world().open();
    assert!(
        open.things.contains_key(&oid(FLIES)) && !open.away.contains(&oid(FLIES)),
        "a guess, and not for that place"
    );
    assert_eq!(g.world().places().cell(oid(FLIES)), Some(cell), "it is over there");
    let hangs = g.height(FLIES);
    let places = g.r.places().expect("with places");
    let begins = places.empty_place(&[cell], Frame(300)).expect("a state of that frame");
    places.put_in(begins).expect("it goes in");
    g.to(311);
    assert_eq!(wake(&mut g), 0, "nothing of it stood there with a mark");
    g.to(420);
    assert!(g.world().here().has(&cell), "the place is here");
    assert_eq!(g.world().places().cell(oid(FLIES)), Some(cell), "and so is the box");
    assert!(g.world().open().things.contains_key(&oid(FLIES)), "still as a guess");
    assert!(hangs > 1.0 && g.height(FLIES) == hangs, "it waits at {hangs} m, and isn't at {} m", g.height(FLIES));
}

/// (@world-chunks) A place that nobody has comes in standing still, from an older copy or with nothing in it, and nobody signs that it began. A box
/// that had been thrown in there stands on as it was, and is no guess any more. Once somebody comes it falls down. Red with it dropped as
/// the place comes, and without a mark: then nothing wakes it.
#[test]
fn what_waited_in_a_place_that_comes_in_standing_stands_on() {
    const LEAVES: u64 = 102;
    let part = |keys: &TestKeys, but: &[u128], cell: Option<CellKey>| {
        let w = genesis(keys, true);
        let mut here = all_here();
        cell.into_iter().for_each(|c| here.forget(c, true));
        let mut p = w.part(w.store().objects().filter(|x| but.iter().all(|b| *x != oid(*b)))).expect("a part");
        p.set_here(here);
        p
    };
    let cell = Game::part().world().places().cell(oid(BESIDE)).expect("it lies there");
    for empty in [false, true] {
        let without: &[u128] = if empty { &[FLIES, BESIDE] } else { &[FLIES] };
        let mut theirs = Game::of(|keys| part(keys, without, None));
        let mut g = Game::of(|keys| part(keys, &[BESIDE], Some(cell)));
        let push =
            g.signed(100, Input::Push { object: oid(FLIES), impulse: [-14.0 * MASS, 5.5 * MASS, 0.0], at: None });
        g.know(push);
        for e in [g.stands(LEAVES, 90.0), g.stands(300, 48.0)] {
            [&mut g, &mut theirs].into_iter().for_each(|m| m.know(e.clone()));
        }
        theirs.r.keep_state(Frame(250));
        g.to(250);
        theirs.to(251);
        assert_eq!(g.world().places().cell(oid(FLIES)), Some(cell), "it is over there");
        assert!(g.world().open().away.contains(&oid(FLIES)));
        let hangs = g.height(FLIES);
        assert!(hangs > 1.0, "it hangs at {hangs} m");
        let known = Known { state: CellState::Started { since: Frame(250) }, within: false };
        let came = theirs.r.cells_at(Frame(250), &[(cell, known)]).expect("a kept state");
        assert!(!came.woke && came.ids.contains(&oid(BESIDE)) != empty);
        g.r.arrive(came).expect("a frame it still has");
        g.to(290);
        assert_eq!(g.height(FLIES), hangs, "empty {empty}: it stands on");
        assert!(!g.world().open().things.contains_key(&oid(FLIES)), "empty {empty}: and is no guess any more");
        assert!(!g.world().open().cells.contains_key(&cell), "empty {empty}: nor is its place");
        assert!(g.world().cell_stands(&cell).is_some(), "empty {empty}: something says since when it stands");
        g.to(301);
        assert!(wake(&mut g) >= 1, "empty {empty}: it wakes");
        g.to(420);
        assert!(g.height(FLIES) < 1.0, "empty {empty}: it fell down, and isn't at {} m", g.height(FLIES));
        assert_eq!(g.world().store().exists(oid(BESIDE)), !empty);
    }
}

/// (@chunks-reviewer) A place stands in from an older copy, and a box is thrown in there. Then somebody turns up who has a newer one, which goes in
/// instead: what lay there is as that has it, and the box stays where it is and is no guess. Once somebody comes it falls down. The same where
/// somebody had begun the place once and is gone, and if the newer copy comes twice. Red with the newer one put over it, and with what lies there
/// remembered only from when somebody is there.
#[test]
fn what_was_thrown_into_a_place_that_stands_in_stays_when_a_newer_copy_comes() {
    const LEAVES: u64 = 102;
    let z = |g: &Game| g.world().store().get::<Transform>(oid(BESIDE)).expect("placed").pos[2];
    let cell = Game::part().world().places().cell(oid(BESIDE)).expect("it lies there");
    let part = |keys: &TestKeys, but: u128, cell: Option<CellKey>| {
        let w = genesis(keys, true);
        let mut here = all_here();
        // Only this one: a player who comes near has the smaller ones in it too, and as long as those are missing the box is a guess.
        cell.into_iter().for_each(|c| here.forget(c, false));
        let mut p = w.part(w.store().objects().filter(|x| *x != oid(but))).expect("a part");
        p.set_here(here);
        p
    };
    let copy = |pushed: bool| {
        let mut has = Game::of(|keys| part(keys, FLIES, None));
        if pushed {
            let push = Input::Push { object: oid(BESIDE), impulse: [0.0, 0.0, 1.9 * MASS], at: None };
            let push = has.signed(10, push);
            has.know(push);
        }
        has.r.keep_state(Frame(60));
        has.to(61);
        let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
        let mut a = has.r.cells_at(Frame(60), &[(cell, known)]).expect("a kept state");
        a.replaces = true;
        assert!(a.ids.contains(&oid(BESIDE)) && !a.ids.contains(&oid(FLIES)));
        (z(&has), a)
    };
    let ((older_z, older), (newer_z, newer)) = (copy(false), copy(true));
    assert!((older_z - newer_z).abs() > 0.2, "it was pushed: {newer_z} from {older_z}");
    for (begun, times) in [(false, 1), (true, 1), (false, 2)] {
        let how = format!("begun before {begun}, comes {times} times");
        let mut g = Game::of(|keys| part(keys, BESIDE, Some(cell)));
        let push = Input::Push { object: oid(FLIES), impulse: [-14.0 * MASS, 5.5 * MASS, 0.0], at: None };
        let mut all = vec![g.signed(100, push), g.stands(LEAVES, 90.0)];
        if begun {
            let begins = Started::From(vec![Start::Empty { lowest: cell, size: [1; 3] }]);
            all.push(g.signed(105, Input::Started(begins)));
        }
        all.push(g.stands(400, 48.0));
        all.into_iter().for_each(|e| g.know(e));
        let stands = |g: &mut Game, a: &Arrival, at: u64| {
            g.r.keep_state(Frame(at));
            g.to(at + 1);
            // Whatever stands in does so as of a stated frame.
            assert!(g.r.count_as_stated(Frame(at)), "{at}");
            let place: Sealed = Box::new(a.clone());
            let places = g.r.places().expect("with places");
            let stands = places.stands(&place, Frame(at), &|_| false).expect("a state of that frame");
            places.put_in(stands).expect("it goes in");
        };
        stands(&mut g, &older, 110);
        g.to(115);
        assert_eq!(g.world().used_since(&cell).is_some(), begun, "{how}");
        assert_eq!(z(&g), older_z, "{how}");
        let came = |g: &mut Game| g.r.places().expect("with places").came_into(&[cell].into());
        assert!(came(&mut g).is_empty(), "{how}: only what came with it");
        g.to(249);
        let hangs = g.height(FLIES);
        assert_eq!((g.world().places().cell(oid(FLIES)), came(&mut g)), (Some(cell), [cell].into()), "{how}");
        assert!(hangs > 1.0 && !g.r.runs(oid(FLIES)), "{how}: it hangs at {hangs} m");
        // Of all places around it at once the answer is the one that each has by itself.
        let around = |a: usize| (cell.c[a] - 1)..=(cell.c[a] + 1);
        let all = around(0).flat_map(|x| around(1).flat_map(move |y| around(2).map(move |z| [x, y, z])));
        let all: BTreeSet<CellKey> = all.map(|c| CellKey { c, ..cell }).collect();
        let places = g.r.places().expect("with places");
        places.uses_older(&all.iter().map(|c| (*c, Frame(111))).collect());
        let each: BTreeSet<CellKey> = all.iter().flat_map(|c| places.came_into(&[*c].into())).collect();
        assert_eq!((places.came_into(&all), each), ([cell].into(), [cell].into()), "{how}");
        // The place is named all the while, as whoever plays here does.
        g.r.places().expect("with places").uses_older(&[(cell, Frame(111))].into());
        for i in 0..times {
            stands(&mut g, &newer, 250 + 40 * i);
            g.to(280 + 40 * i);
            assert_eq!(z(&g), newer_z, "{how}: as the newer one has it");
            assert_eq!(g.height(FLIES), hangs, "{how}: it stays");
            assert!(!g.world().open().things.contains_key(&oid(FLIES)), "{how}: and is no guess");
            assert_eq!(came(&mut g), [cell].into(), "{how}: it didn't come with this one either");
        }
        g.to(401);
        assert!(wake(&mut g) >= 1, "{how}: it wakes");
        g.to(520);
        assert!(g.height(FLIES) < 1.0, "{how}: it fell down, and isn't at {} m", g.height(FLIES));
    }
}

/// (@engine-architect) What nobody has comes in from an older copy with nothing in it, where nobody is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Empty {
    /// Nothing was ever there.
    Always,
    /// A box flew in there while the place was missing.
    FlownInto,
    /// The same, and somebody took it out again: at none of the two frames that are looked at it lies there, but it was a guess all the while.
    FlownThrough,
    /// An older copy with a box in it stands there, and the newer one says that it is gone.
    Older,
}

/// An older copy with nothing in it goes in as of the last frame that has settled. Where nothing has been since either, nothing is stepped again for it, and the
/// place is known from then on all the same: on a slow machine all since was stepped again for each such place, and so it never got to state the next frame
/// (`l46-1100g`). If something did fly in there meanwhile, or lies there, everything is stepped again. Each time all of it is as if it had been, now, after an action
/// that comes late, and once somebody comes there. Red with every such copy stepped (always), without the look at the guesses (flown into, flown
/// through), and without the look at what lies here (older).
#[test]
fn an_empty_older_copy_is_stepped_only_where_something_was() {
    const LEAVES: u64 = 102;
    const AS_OF: u64 = 110;
    let cell = Game::part().world().places().cell(oid(BESIDE)).expect("it lies there");
    let part = |keys: &TestKeys, but: &[u128], missing: bool| {
        let w = genesis(keys, true);
        let mut here = all_here();
        if missing {
            here.forget(cell, true);
        }
        let mut p = w.part(w.store().objects().filter(|x| but.iter().all(|b| *x != oid(*b)))).expect("a part");
        p.set_here(here);
        p
    };
    let copy = |but: &[u128]| {
        let mut has = Game::of(|keys| part(keys, but, false));
        has.r.keep_state(Frame(60));
        has.to(61);
        let known = Known { state: CellState::Whole { since: Frame(0) }, within: true };
        let mut a = has.r.cells_at(Frame(60), &[(cell, known)]).expect("a kept state");
        a.replaces = true;
        a
    };
    let (empty, older) = (copy(&[FLIES, BESIDE]), copy(&[FLIES]));
    assert!(empty.ids.is_empty() && older.ids.contains(&oid(BESIDE)), "{:?}, {:?}", empty.ids, older.ids);
    for how in [Empty::Always, Empty::FlownInto, Empty::FlownThrough, Empty::Older] {
        // `stepped`: as if everything were stepped again for it, whatever it brings.
        let played = |stepped: bool| {
            let mut g = Game::of(|keys| part(keys, &[BESIDE], true));
            let flies = matches!(how, Empty::FlownInto | Empty::FlownThrough);
            if flies {
                let push = Input::Push { object: oid(FLIES), impulse: [-14.0 * MASS, 5.5 * MASS, 0.0], at: None };
                let push = g.signed(100, push);
                g.know(push);
            }
            let leaves = g.stands(LEAVES, 90.0);
            g.know(leaves);
            let stands = |g: &mut Game, a: &Arrival, at: u64, stepped: bool| {
                let place: Sealed = Box::new(a.clone());
                let places = g.r.places().expect("with places");
                let stands = places.stands(&place, Frame(at), &|_| false).expect("a state of that frame");
                if stepped {
                    let a = stands.downcast::<Arrival>().expect("an arrival");
                    g.r.arrive(*a).expect("a frame it still has");
                } else {
                    places.put_in(stands).expect("it goes in");
                }
            };
            let as_of = if how == Empty::Older { AS_OF + 40 } else { AS_OF };
            for at in [AS_OF, as_of] {
                g.r.keep_state(Frame(at));
            }
            g.to(AS_OF + 1);
            assert!(g.r.count_as_stated(Frame(AS_OF)));
            if how == Empty::Older {
                stands(&mut g, &older, AS_OF, false);
                g.to(as_of + 1);
                assert!(g.r.count_as_stated(Frame(as_of)));
                assert!(g.world().store().exists(oid(BESIDE)), "it lies there by the older one");
            }
            g.to(249);
            let lies = g.world().places().cell(oid(FLIES));
            assert_eq!((lies == Some(cell), g.world().open().away.contains(&oid(FLIES))), (flies, flies), "{how:?}");
            if how == Empty::FlownThrough {
                let row = Row::of(&Transform::at(pos(60.0, 0.25)));
                let ops = vec![Op::SetRow { id: Target::Existing(oid(FLIES)), row }];
                let actor = Actor::Person;
                let t = Transaction { inline: vec![], actor, label: None, preconditions: vec![], ops, blobs: vec![] };
                let e = g.by.next(Class::Edit, Frame(255), Bytes::from(t.encode()));
                g.know(e);
            }
            g.to(260);
            let lies = g.world().places().cell(oid(FLIES));
            assert_eq!(lies == Some(cell), how == Empty::FlownInto, "{how:?}: {lies:?}");
            assert_eq!(g.world().here().has(&cell), how == Empty::Older, "{how:?}");
            stands(&mut g, &empty, as_of, stepped);
            let out = g.r.advance(Frame(261), &mut g.source);
            let seen = |g: &Game| {
                let w = g.world();
                let x: Vec<_> = [FLIES, UNDER, RESTS, BESIDE]
                    .map(|x| (w.store().get::<Transform>(oid(x)).copied(), g.r.physics().velocity(oid(x)).ok()))
                    .to_vec();
                (x, w.open().clone(), w.here().known(&cell), w.cell_stands(&cell).is_some())
            };
            let mut all = vec![seen(&g)];
            // An action that comes late: what is stepped again for it has the place too.
            let push = g.signed(300, Input::Push { object: oid(RESTS), impulse: [0.0, 4.0 * MASS, 0.0], at: None });
            g.to(310);
            g.know(push);
            g.to(311);
            all.push(seen(&g));
            let comes = g.stands(320, 20.0);
            g.know(comes);
            g.to(321);
            wake(&mut g);
            g.to(420);
            all.push(seen(&g));
            assert_eq!(g.r.faults(), 0, "{how:?}");
            (out.resimulated, all)
        };
        let ((steps, is), (all_steps, as_stepped)) = (played(false), played(true));
        println!("{how:?}: {steps} steps again, {all_steps} if each such copy is stepped");
        assert!(all_steps >= 100, "{how:?}: it tests nothing");
        for (n, (is, was)) in is.iter().zip(&as_stepped).enumerate() {
            assert_eq!(is, was, "{how:?}, {n}: all is as if it had been stepped again");
        }
        assert!(is[0].1.things.is_empty(), "{how:?}: nothing is a guess any more: {:?}", is[0].1.things);
        assert!(is[0].0[3].0.is_none(), "{how:?}: nothing lies there by that copy");
        assert_eq!(steps == 0, how == Empty::Always, "{how:?}: {steps} steps again");
    }
}

/// A crate that lies on [`BESIDE`], or 14 m from there in another place; and one that hangs in a group whose own place is that other one.
const LOW: u128 = 70;
const HIGH: u128 = 71;
const HUNG: u128 = 72;
const HANGS_IN: u128 = 73;

/// With those. `carried`: the lower one of the two lies in the other place.
fn with_crates(keys: &TestKeys, carried: bool) -> World {
    let mut w = genesis(keys, true);
    w.create(oid(HANGS_IN), None, keys.key(0), GENESIS).expect("made");
    w.insert(oid(HANGS_IN), Transform::at(pos(40.0, 0.0))).expect("placed");
    let mut make = |id: u128, above: Option<ObjectId>, at: Transform| {
        w.create(oid(id), above, keys.key(0), GENESIS).expect("made");
        w.insert(oid(id), at).expect("placed");
        w.insert(oid(id), RigidBody { friction: 0.6, density: 500.0, ..RigidBody::DYNAMIC_DEFAULT }).expect("a body");
        let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
        w.insert(oid(id), shape).expect("a shape");
    };
    make(LOW, None, Transform::at(pos(if carried { 44.0 } else { 20.0 }, 0.25)));
    make(HIGH, None, Transform::at(pos(20.0, 0.75)));
    make(HUNG, Some(oid(HANGS_IN)), Transform::local([-15.0, 0.25, 0.0]));
    w
}

/// `copy`, of one cell, as somebody hands over an older copy that nobody has a newer one of.
fn handed_over(g: &mut Game, copy: &Arrival) -> Sealed {
    let cell = copy.cells[0].0;
    let places = g.r.places().expect("with places");
    let kept: Sealed = Box::new(copy.clone());
    let one = places.copy_in(&kept, &cell).expect("a copy of it");
    let zone = Zone { centres: Centres::of(pos(16.0, 1.0), ORDINARY).expect("a place"), cells: 2 };
    let cells = [(CellAsk { cell, within: false, have: None }, Says::Here(one.hash))];
    let came = Came { at: copy.at, cells: &cells, zone: &zone, rest: Hash::ZERO, bytes: &one.bytes };
    places.handed_older(&came).expect("as its giver says")
}

/// Somebody had a place, and left. Later the player comes there, and the place begins from that copy: from another player, or from the file.
/// Three crates lie in it, on a floor that lies in a larger cell. One of them hangs in a group from the next place, and one lies on another.
/// Meanwhile somebody may have lowered that floor, or carried the lower one of the two over there: then the floor and that crate are as they
/// are now, and the others come down on it. Whoever gets the place half a second later has all of it to the bit. Red with the floor taken out of
/// the minute: that is refused, as something lies on it; with what hangs in the group gone with it; with the floor as the copy has it; and with
/// the crate that was carried off in two places at once.
#[test]
fn an_older_copy_goes_on_with_what_lies_elsewhere_as_it_is_now() {
    let cell = Game::part().world().places().cell(oid(BESIDE)).expect("it lies there");
    let its = [BESIDE, LOW, HIGH, HUNG];
    let mut has = Game::of(|keys| with_crates(keys, false));
    has.r.keep_state(Frame(60));
    has.to(61);
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    let copy = has.r.cells_at(Frame(60), &[(cell, known)]).expect("a kept state");
    assert!(its.iter().all(|x| copy.ids.contains(&oid(*x))) && copy.ids.contains(&oid(1)), "{:?}", copy.ids);
    for (lowered, carried, from_file) in [(false, false), (true, false), (false, true), (true, true)]
        .into_iter()
        .flat_map(|(l, c)| [(l, c, false), (l, c, true)])
    {
        let how = format!("lowered {lowered}, carried {carried}, from the file {from_file}");
        let gets = |late: u64| {
            let mut g = Game::of(|keys| {
                let w = with_crates(keys, carried);
                let mut here = all_here();
                // Not the smaller ones in it: nobody brings those here, and what is awake would look into them.
                here.forget(cell, false);
                let there = w.things_in(&[(cell, true)]);
                let mut p = w.part(w.store().objects().filter(|x| !there.contains(x))).expect("a part");
                p.set_here(here);
                p
            });
            let away = g.stands(72, 90.0);
            g.know(away);
            if lowered {
                let floor = Transform::at(pos(144.0, -1.0));
                let row = Row { component: Transform::ID, instance: 0, bytes: bytemuck::bytes_of(&floor).to_vec() };
                let t = Transaction {
                    inline: vec![],
                    actor: Actor::Person,
                    label: None,
                    preconditions: vec![],
                    ops: vec![Op::SetRow { id: Target::Existing(oid(1)), row }],
                    blobs: vec![],
                };
                let lowers = g.by.next(Class::Edit, Frame(80), Bytes::from(t.encode()));
                g.know(lowers);
            }
            let comes = g.stands(300, 48.0);
            g.know(comes);
            g.r.keep_state(Frame(300));
            g.to(301 + late);
            let floor = *g.world().store().get::<Transform>(oid(1)).expect("a floor");
            let place = if from_file { Box::new(copy.clone()) as Sealed } else { handed_over(&mut g, &copy) };
            let places = g.r.places().expect("with places");
            assert!(!places.waits_for(&place, Frame(300)), "{how}: all it lies on is here");
            let woken = places.wake(&place, Frame(300)).expect("a state of that frame")();
            places.put_in(woken.unwrap_or_else(|| panic!("{how}: it couldn't be stepped"))).expect("it goes in");
            g.to(480);
            assert_eq!(g.world().store().get::<Transform>(oid(1)), Some(&floor), "{how}: the floor stays as it is");
            g
        };
        let (g, later) = (gets(0), gets(30));
        let top = if lowered { -0.5 } else { 0.0 };
        let on = |x: u128| if x == HIGH && !carried { top + 0.75 } else { top + 0.25 };
        for x in its {
            assert!(!g.world().open().things.contains_key(&oid(x)), "{how}: {x} is a guess");
            assert!((g.height(x) - on(x)).abs() < 0.05, "{how}: {x} lies at {} m, not at {}", g.height(x), on(x));
        }
        let x = |g: &Game, id: u128| {
            g.world().store().world_transform(oid(id)).map(|t| (t.pos - Pos::ORIGIN).0[0]).expect("placed")
        };
        assert!((x(&g, LOW) - if carried { 44.0 } else { 20.0 }).abs() < 0.1, "{how}: once, at {}", x(&g, LOW));
        assert_eq!(poses_of(&g, &its), poses_of(&later, &its), "{how}: the same for whoever gets it later");
    }
}

/// The floor under a place is a guess here, or its cell is missing: a place that lies on it waits. Not for what it only hangs in, far away.
/// Red without either question.
#[test]
fn a_place_waits_for_the_floor_it_lies_on() {
    let cell = Game::part().world().places().cell(oid(BESIDE)).expect("it lies there");
    let mut has = Game::of(|keys| with_crates(keys, false));
    has.r.keep_state(Frame(60));
    has.to(61);
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    let copy: Sealed = Box::new(has.r.cells_at(Frame(60), &[(cell, known)]).expect("a kept state"));
    for (how, waits) in [("here", false), ("a guess", true), ("missing", true), ("the group's place missing", false)] {
        let mut g = Game::of(|keys| {
            let w = with_crates(keys, false);
            let mut here = all_here();
            here.forget(cell, false);
            let lacks = match how {
                "missing" => Some(w.places().cell(oid(1)).expect("a cell")),
                "the group's place missing" => Some(w.places().cell(oid(HANGS_IN)).expect("a cell")),
                _ => None,
            };
            if let Some(c) = lacks {
                // The floor's cell is of a level that everybody has all of, in this small world.
                here = if c.level >= ALL_FROM { Here::only_from(c.level + 1) } else { here };
                here.forget(c, false);
            }
            let there = w.things_in(&[(cell, true)]);
            let but = |x: &ObjectId| !there.contains(x) && !(how == "missing" && *x == oid(1));
            let mut p = w.part(w.store().objects().filter(but)).expect("a part");
            p.set_here(here);
            if how == "a guess" {
                p.mark_open([oid(1)], Frame(0));
            }
            p
        });
        g.r.keep_state(Frame(30));
        g.to(31);
        assert_eq!(g.r.places().expect("with places").waits_for(&copy, Frame(30)), waits, "{how}");
    }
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

/// (@engine-architect) A place says how far it is with waking, for the log: nothing is begun, then all steps that it missed are made, and nothing any more once it is in. Red with nothing said.
#[test]
fn a_place_says_how_far_it_is_with_waking() {
    let mut g = Game::without_the_slab();
    let [goes, comes] = [g.stands(GOES, 300.0), g.stands(200, 48.0)];
    g.know(goes);
    g.know(comes);
    g.to(GOES + 1);
    wake(&mut g);
    g.to(210);
    let cell = g.world().places().cell(oid(FLIES)).expect("it lies somewhere");
    let is = |g: &mut Game| g.r.places().expect("with places").waking(&cell).map(|w| (w.from, w.made, w.late));
    assert_eq!(is(&mut g), Some((Frame(200), None, 0)));
    let done: Vec<_> = g.r.places().expect("with places").wake_here(64).into_iter().map(|job| job()).collect();
    let steps = 200 - GOES;
    assert_eq!(is(&mut g), Some((Frame(200), Some((steps, steps)), 0)));
    for woken in done {
        g.r.places().expect("with places").put_in(woken.expect("stepped")).expect("it goes in");
    }
    g.to(211);
    assert_eq!(is(&mut g), None, "it is awake");
}

/// A copy that is older than somebody else's doesn't become the newest by waking, however often that happens and also if it is stepped again:
/// it is known as right since when it was, so it is still asked for and isn't stored over what the other one did (@domain-eng). Red with
/// the frame at which it woke in its place.
#[test]
fn a_place_that_wakes_is_as_old_as_it_was() {
    let mut g = Game::part();
    let place = g.world().places().cell(oid(FLIES)).expect("it lies somewhere");
    let since = |g: &Game| g.world().here().known(&place).map(|k| k.state);
    let was = since(&g);
    assert_eq!(was, Some(CellState::Whole { since: Frame(0) }));
    let [goes, comes] = [g.stands(GOES, 300.0), g.stands(200, 48.0)];
    g.know(goes);
    g.know(comes);
    g.to(210);
    assert!(since(&g).is_some_and(|s| !s.is_here()), "on its way");
    assert!(wake(&mut g) >= 1);
    g.to(230);
    assert!(g.r.runs(oid(FLIES)));
    assert_eq!(since(&g), was, "once");
    // Something from before that comes late, so it wakes anew, while it is on its way or awake already.
    let push = Input::Push { object: oid(BESIDE), impulse: [MASS, 0.0, 0.0], at: None }.encode();
    let late = g.by.next(Class::Input, Frame(GOES - 5), Bytes::from(push));
    g.know(late);
    g.to(235);
    assert!(wake(&mut g) >= 1, "anew");
    g.to(240);
    assert_eq!(since(&g), was, "and again");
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

/// The same where a copy steps that action beside the game, since it is from too long ago: only the copy finds another place there, and leaves out what came of it the first time. When it takes
/// the running world's place, the place is woken anew all the same. Red with only those looked for then that no step of the game itself had noted: it stays on its way for good, and with it
/// all around it a guess.
#[test]
fn a_late_action_from_before_wakes_it_anew_beside_the_game_too() {
    let (mut g, mut stayed) = (Game::without_the_slab_beside(), Game::without_the_slab());
    let acts = |g: &mut Game| {
        let push = g.signed(12, Input::Push { object: oid(BESIDE), impulse: [0.0, 300.0, 0.0], at: None });
        [push, g.stands(GOES, 300.0), g.stands(90, 48.0)]
    };
    let [late, goes, comes] = acts(&mut g);
    let [push, ..] = acts(&mut stayed);
    stayed.know(push);
    g.know(goes);
    g.know(comes);
    let on_its_way = |g: &Game| g.world().here().coming().len();
    let mut woken = 0;
    for f in 1..=110 {
        g.to(f);
        woken += wake(&mut g);
    }
    assert!(woken >= 2 && on_its_way(&g) == 0, "{woken}");
    g.know(late);
    let mut anew = 0;
    for f in 111..=200 {
        g.to(f);
        anew += wake(&mut g);
    }
    assert!(anew >= 1, "it tests nothing");
    assert_eq!(on_its_way(&g), 0, "woken anew {anew} times");
    stayed.to(200);
    assert_eq!(poses(&g), poses(&stayed));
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

/// A hall that is one thing: a floor of 200 m with `n` fixed parts on it, 2 m apart, each a body of its own if `bodies`: else they are shapes of
/// the floor's, which takes 64 with its own. And 100 cells of 8 m in it.
fn hall(n: u32, bodies: bool) -> (Game, Vec<CellKey>) {
    let mut g = Game::of(|keys| {
        let mut w = genesis(keys, true);
        let mut make = |id: u128, above: Option<ObjectId>, at: Offset, half: [f32; 3], body: bool| {
            w.create(oid(id), above, keys.key(0), GENESIS).expect("made");
            w.insert(oid(id), Transform::at(Pos::ORIGIN.checked_add(at).expect("in range"))).expect("placed");
            if body {
                w.insert(oid(id), RigidBody::STATIC_DEFAULT).expect("a body");
            }
            let shape = Collider { kind: shape_kind::BOX, size: half, ..Collider::default() };
            w.insert(oid(id), shape).expect("a shape");
        };
        make(50, None, Offset([0.0, 50.0, 0.0]), [200.0, 0.5, 200.0], true);
        for i in 0..n {
            let at = Offset([f64::from(i % 40) * 2.0 + 1.0, 2.0, f64::from(i / 40) * 2.0 + 1.0]);
            make(10_000 + u128::from(i), Some(oid(50)), at, [0.25; 3], bodies);
        }
        w
    });
    g.r.keep_state(Frame(5));
    g.to(10);
    let cells = (0..100).map(|i| CellKey { level: SITE - 2, c: [i % 10, 6, i / 10] });
    (g, cells.collect())
}

/// (@engine-architect) What is fixed around places that wake together is looked up once for all of them, and it is the same as for each alone.
/// Red with the small cells that things lie in without a corner: then nothing is found around any place.
#[test]
fn what_is_fixed_around_places_is_looked_up_once() {
    for (n, bodies) in [(200, true), (60, false)] {
        let (g, cells) = hall(n, bodies);
        let each = |together| g.r.fixed_around_each(Frame(5), &cells, together).expect("a kept state");
        let (together, alone) = (each(true), each(false));
        assert_eq!(together, alone);
        let floor = g.world().places().cell(oid(50));
        assert!(
            alone.iter().all(|a| a.contains(&oid(50))),
            "bodies {bodies}: the hall's floor in {floor:?} is around each: {alone:?}"
        );
        // The ground far below is within the ball it goes by, so it is around each too.
        let parts = |a: &BTreeSet<ObjectId>| a.iter().filter(|x| ![oid(1), oid(50)].contains(x)).count();
        let most = alone.iter().map(parts).max();
        assert_eq!(most > Some(0), bodies, "its parts too, where they lie: at most {most:?}");
        assert!(alone.iter().any(|a| parts(a) == 0), "and not where they don't");
    }
}

/// However many cells lie around a place that wakes, up to the largest level, the world's tries are brought up to date once for all of them. Red
/// with each cell asked of the world by itself: hundreds of times for one place, and a game stood still for seconds when many woke at once.
#[test]
fn whatever_lies_around_a_place_the_world_is_asked_once() {
    let (g, cells) = hall(200, true);
    // The first one is beside the origin, where the borders of all levels meet.
    for of in [&cells[..1], &cells[..]] {
        let before = pe_world::tree::taken();
        let found = g.r.fixed_around_each(Frame(5), of, false).expect("a kept state");
        assert!(found.iter().all(|f| !f.is_empty()));
        assert_eq!(pe_world::tree::taken() - before, of.len() as u64, "for {} places", of.len());
    }
}

/// What it costs that 100 places wake in a hall that is one thing. Aim: 2 ms with 1,000 parts (@engine-architect).
#[test]
#[ignore = "a table, release only"]
fn what_is_fixed_around_costs() {
    println!("parts, own bodies | ms for 100 cells: looked up once, and for each cell; medians of 21");
    for (n, bodies) in [(60, false), (1_000, true), (4_000, true)] {
        let (g, cells) = hall(n, bodies);
        let ms = |together| {
            let mut all: Vec<Duration> = (0..21)
                .map(|_| {
                    let t = std::time::Instant::now();
                    assert!(g.r.fixed_around_each(Frame(5), &cells, together).is_some());
                    t.elapsed()
                })
                .collect();
            all.sort_unstable();
            all[10].as_secs_f64() * 1e3
        };
        let (once, each) = (ms(true), ms(false));
        println!("{n:5} {bodies:5} | {once:8.2} {each:8.2}");
        assert!(n > 1_000 || once <= 2.0, "{once} ms");
    }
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
