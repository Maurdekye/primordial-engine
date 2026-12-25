//! A replica of a part of the world (world-model.md 3.5a) beside one that has all of it: the same entries, some of them late,
//! and cells that come and go. Whatever is here and no guess is the same to the bit, at every frame.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_core::coords::CellKey;
use pe_physics::Pose;
use pe_replica::arriving::Portion;
use pe_replica::mock::MockClock;
use pe_replica::replica::cells::{Arrival, ArriveError};
use pe_replica::replica::stood::CAUGHT_UP;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, DomainId, EntrySource, Frame, HostTime, ObjectId, Offset, Outcome, Pos, Replica, SignedEntry};
use pe_sim::{Component, Transform};
use pe_world::components::{Access, Collider, Light, Playback, RigidBody, SimSize, shape_kind};
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::here::{CellState, Here, Known};
use pe_world::open::CellHash;
use pe_world::{BlobStore, GENESIS, Input, InputSettings, World, perm};

/// Cells of 32 m, one for each site.
const SITE: i32 = -5;
/// From 256 m on, every cell is here: the floor lies in one.
const ALL_FROM: i32 = -2;
const SITES: u128 = 5;
/// Boxes in each site's tower.
const HIGH: u128 = 5;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

/// Box `k` of a site.
fn brick(site: u128, k: u128) -> ObjectId {
    oid(100 * (site + 1) + k)
}

fn pos(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

fn middle(site: u128) -> f64 {
    32.0 * site as f64 + 16.0
}

fn cuboid(half: [f32; 3]) -> Collider {
    Collider { kind: shape_kind::BOX, size: half, ..Collider::default() }
}

/// Nothing brakes it but what it touches.
fn dynamic() -> RigidBody {
    let free = RigidBody { linear_damping: 0.0, angular_damping: 0.0, rolling_resistance: 0.0, ..RigidBody::default() };
    RigidBody { density: 200.0, ..free }
}

fn genesis(keys: &TestKeys) -> World {
    let mut w = World::new(1, BlobStore::default());
    // 1,000 N s in a second: a brick weighs 25 kg.
    let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
    w.set_input_settings(settings).expect("within what is allowed");
    let k = keys.key(0);
    for m in 0..2 {
        w.set_member(keys.key(m), perm::EDITOR | perm::ADMIN);
    }
    let mut make = |id: ObjectId, at: Pos, body: RigidBody, half: [f32; 3]| {
        w.create(id, None, k, GENESIS).expect("made");
        w.insert(id, Transform::at(at)).expect("placed");
        w.insert(id, body).expect("a body");
        w.insert(id, cuboid(half)).expect("a shape");
    };
    make(oid(1), pos(80.0, -0.5, 16.0), RigidBody::STATIC_DEFAULT, [90.0, 0.5, 20.0]);
    for site in 0..SITES {
        for n in 0..HIGH {
            // Not quite straight, so that a push does more than one thing.
            let off = 0.05 * ((n * 7 + site * 3) % 5) as f64;
            make(brick(site, n), pos(middle(site) + off, 0.25 + 0.5 * n as f64, 16.0 - off), dynamic(), [0.25; 3]);
        }
    }
    w
}

/// The cells of a site: its own on the ground, below it and above.
fn cells(site: u128) -> Vec<(CellKey, Known)> {
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: true };
    (-1..=1).map(|y| (CellKey { level: SITE, c: [site as i128, y, 0] }, known)).collect()
}

/// A map with these sites and the larger cells, which hold nothing.
fn map(sites: impl IntoIterator<Item = u128>) -> Here {
    let mut here = Here::only_from(ALL_FROM);
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    for level in SITE + 1..ALL_FROM {
        for (x, y, z) in (-1..4).flat_map(|x| (-1..=1).flat_map(move |y| (-1..=1).map(move |z| (x, y, z)))) {
            here.set(CellKey { level, c: [x, y, z] }, known);
        }
    }
    sites.into_iter().flat_map(cells).for_each(|(c, k)| here.set(c, k));
    here
}

/// The world with only these sites.
fn part(w: &World, sites: &[u128]) -> World {
    let ids = sites.iter().flat_map(|&s| (0..HIGH).map(move |n| brick(s, n))).chain([oid(1)]);
    let mut p = w.part(ids).expect("the same registry");
    p.set_here(map(sites.iter().copied()));
    p
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
    horizon: Option<Frame>,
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
    fn horizon(&self) -> Option<Frame> {
        self.horizon
    }
}

const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };
const CUT: u64 = 8;

struct Machine {
    r: ReplicaImpl<PeWorld>,
    source: Source,
}

impl Machine {
    /// One that goes back at most this many frames itself: what comes in from further back is stepped beside it, on a thread.
    fn beside(w: World, frames: u64) -> Machine {
        let mut m = Machine::new(w);
        m.r.set_on_loop_cap(frames);
        m.r = m.r.with_threaded_reruns(None).with_swaps(15);
        m.source.horizon = Some(Frame(0));
        m
    }

    fn new(w: World) -> Machine {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = u64::MAX;
        config.cut_every = CUT;
        config.skip_replay_roots = false;
        let r = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica");
        Machine { r, source: Source::default() }
    }

    /// One that keeps a state every so many frames only.
    fn seldom(w: World, every: u64) -> Machine {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = u64::MAX;
        config.cut_every = CUT;
        config.policy.spacing = every;
        let r = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica");
        Machine { r, source: Source::default() }
    }

    fn world(&self) -> &World {
        self.r.world().world()
    }

    fn to(&mut self, f: u64) {
        self.r.advance(Frame(f), &mut self.source);
        assert_eq!((self.r.frame(), self.r.faults()), (Frame(f), 0));
    }
}

fn push(b: &mut EntryBuilder, f: u64, object: ObjectId, impulse: [f32; 3]) -> SignedEntry {
    b.next(Class::Input, Frame(f), Bytes::from(Input::Push { object, impulse, at: None }.encode()))
}

/// All that `p` has of these sites is what `w` has, to the bit, and nothing of it is a guess.
fn same(what: &str, p: &Machine, w: &Machine, sites: &BTreeSet<u128>) {
    assert!(p.world().open().is_empty(), "{what}: {:?}", p.world().open());
    let f = p.r.frame();
    assert_eq!(w.r.frame(), f);
    for n in sites.iter().flat_map(|&s| (0..HIGH).map(move |n| brick(s, n))) {
        let of = |m: &Machine| {
            let ph = m.r.physics();
            let at = m.world().store().get::<Transform>(n).copied();
            (ph.pose(n).ok(), ph.velocity(n).ok(), ph.is_awake(n).ok(), at)
        };
        assert_eq!(of(p), of(w), "{what}, frame {f:?}: {n:?}");
    }
    if f.0.is_multiple_of(CUT) {
        for (c, _) in sites.iter().flat_map(|&s| cells(s)) {
            let (here, there) = (p.world().cell_hash(&c), w.world().cell_hash(&c));
            assert_eq!(here, there, "{what}, frame {f:?}: {c:?}");
            assert!(matches!(here, CellHash::Is(_) | CellHash::Empty));
        }
    }
}

fn random(mut seed: u64) -> impl FnMut(u64) -> u64 {
    seed = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    move |n| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    }
}

/// Towers are pushed about in every site, up to 20 frames late; sites come in as of 20 to 30 frames ago, and go. Nothing leaves
/// its site, so nothing is ever open.
#[test]
fn sites_come_and_go_and_whatever_is_here_is_what_it_is_everywhere() {
    let (mut came, mut went, mut far_back) = (0, 0, 0);
    for seed in 0..6 {
        let mut next = random(seed + 1);
        let keys = TestKeys::new(5, 2);
        let genesis = genesis(&keys);
        // One that asks no map at all, one with a map of everything, and one with two sites.
        let mut everything = genesis.clone();
        everything.set_here(map(0..SITES));
        let mut whole = Machine::new(genesis.clone());
        let mut w = Machine::new(everything);
        let mut p = Machine::new(part(&genesis, &[0, 1]));
        let mut b = [0, 1].map(|m| EntryBuilder::new(&keys, m));
        let mut here = BTreeSet::from([0u128, 1]);
        // As the first view has them, but for what goes before it.
        let bricks = [0, 1].into_iter().flat_map(|s| (0..HIGH).map(move |n| brick(s, n)));
        let mut shown: BTreeSet<ObjectId> = bricks.chain([oid(1)]).collect();
        let mut told = Told::default();
        let mut late: Vec<(u64, SignedEntry)> = Vec::new();
        // Each author's stamps rise, so the late one is an author of its own.
        let mut last = [0u64; 2];
        for f in 1..=400u64 {
            if next(6) == 0 {
                let who = next(2) as usize;
                let at = if who == 0 { f } else { f.saturating_sub(next(20)).max(last[1] + 1) };
                if at > last[who] && at >= 2 {
                    last[who] = at;
                    let object = brick(u128::from(next(SITES as u64)), u128::from(next(HIGH as u64)));
                    let along = |next: &mut dyn FnMut(u64) -> u64| next(40) as f32 - 20.0;
                    let impulse = [along(&mut next), 0.0, along(&mut next)];
                    late.push((f, push(&mut b[who], at, object, impulse)));
                }
            }
            for (_, e) in late.drain(..) {
                [&mut whole, &mut w, &mut p].into_iter().for_each(|m| m.source.add(e.clone()));
            }
            whole.to(f);
            w.to(f);
            match next(12) {
                0 => {
                    // As of a kept state of the other's, but at least of one this machine still has. And from before any entry
                    // that may still come: one from before it isn't in it, and nobody else could tell this machine.
                    let site = u128::from(next(SITES as u64));
                    let from = Frame(f.saturating_sub(20 + next(4)) / 8 * 8);
                    if !here.contains(&site)
                        && let Some(a) = w.r.cells_at(from, &cells(site))
                        && p.r.arrive(a).is_ok()
                    {
                        far_back += u64::from(from.0 + 4 < f);
                        here.insert(site);
                        came += 1;
                    }
                }
                1 if here.len() > 1 => {
                    let site = *here.iter().nth(next(here.len() as u64) as usize).expect("one of them");
                    here.remove(&site);
                    p.r.let_go(cells(site).into_iter().map(|(c, k)| (c, k.within)));
                    went += 1;
                }
                _ => {}
            }
            p.to(f);
            same(&format!("seed {seed}"), &p, &w, &here);
            // Nobody makes or deletes anything: whatever the view has more or less than the last one came or left with its place.
            told.next(f, &p, &shown);
            shown = ids(&p);
            let gone = (0..SITES).filter(|s| !here.contains(s));
            for n in gone.flat_map(|s| (0..HIGH).map(move |n| brick(s, n))) {
                assert!(!p.r.physics().has_body(n) && !p.world().store().exists(n), "seed {seed}, frame {f}: {n:?}");
            }
            same(&format!("seed {seed}, no map"), &w, &whole, &(0..SITES).collect());
        }
        // With a map of everything, what is signed is the same as without one.
        assert_eq!(w.r.live_root(Frame(400)), whole.r.live_root(Frame(400)));
    }
    println!("{came} came, {far_back} of them from more than 4 frames back, {went} went");
    assert!(came > 30 && went > 20 && far_back > 10, "{came}, {far_back}, {went}");
}

/// A brick flies out of the last site that is here. It's open from the frame it looks over the border, with all it has touched
/// since and the cell it left; once the next site has come, as of before that, it's what it is for everybody.
#[test]
fn what_flies_into_a_missing_place_is_open_until_the_place_is_here() {
    let keys = TestKeys::new(5, 2);
    let genesis = genesis(&keys);
    let mut everything = genesis.clone();
    everything.set_here(map(0..SITES));
    let mut w = Machine::new(everything);
    let mut p = Machine::new(part(&genesis, &[0, 1]));
    let mut b = EntryBuilder::new(&keys, 0);
    // The top brick is lifted out of its tower's way and thrown at the next one, 32 m on.
    let top = brick(1, HIGH - 1);
    let thrown = push(&mut b, 5, top, [900.0, 60.0, 0.0]);
    [&mut w, &mut p].into_iter().for_each(|m| m.source.add(thrown.clone()));
    let mut before = None;
    let mut opened = None;
    for f in 1..=120u64 {
        w.to(f);
        p.to(f);
        if opened.is_none() && !p.world().open().is_empty() {
            let since = p.world().open().things[&top];
            opened = Some((since, w.r.cells_at(Frame(since.0 / 4 * 4), &cells(2)).expect("a kept state")));
        }
        if opened.is_none() {
            before = Some(f);
            same("before it", &p, &w, &BTreeSet::from([0, 1]));
        }
    }
    let ((since, next), before) = (opened.expect("it left"), before.expect("not at once"));
    assert_eq!(since, Frame(before), "the state at the start of that frame is right");
    let x = w.r.physics().pose(top).expect("a body").position[0];
    assert!(x > 66.0, "it went over the border: {x}");
    assert_ne!(p.r.physics().pose(top), w.r.physics().pose(top), "and met something there that isn't here");
    assert!(matches!(p.world().cell_hash(&cells(1)[1].0), CellHash::Open(at) if at == since));
    assert_eq!(p.world().cell_hash(&cells(2)[1].0), CellHash::NotHere);
    assert_eq!(p.world().cell_hash(&cells(0)[1].0), w.world().cell_hash(&cells(0)[1].0), "elsewhere nothing is");
    assert!(p.r.cells_at(Frame(120), &cells(1)).is_none(), "it isn't given on");

    p.r.arrive(next).expect("a frame it still has");
    [&mut w, &mut p].into_iter().for_each(|m| m.to(121));
    let now: BTreeSet<u128> = [0, 1, 2].into();
    same("once it has come", &p, &w, &now);
    // A late entry from before all of it goes back over the arrival.
    let mut late = EntryBuilder::new(&keys, 1);
    let e = push(&mut late, 3, brick(1, 1), [30.0, 0.0, 10.0]);
    [&mut w, &mut p].into_iter().for_each(|m| m.source.add(e.clone()));
    for f in 122..=200 {
        w.to(f);
        p.to(f);
        same("after a late entry", &p, &w, &now);
    }
    assert!(p.r.cell_counts().put_in >= 2, "{:?}", p.r.cell_counts());
}

/// An edit that moves something here and something that isn't: no verdict, and what is here is open. An older state than is kept
/// is refused, and so is a part for a machine with everything.
#[test]
fn an_edit_that_needs_what_is_missing_has_no_verdict_here() {
    let keys = TestKeys::new(5, 2);
    let genesis = genesis(&keys);
    let mut everything = genesis.clone();
    everything.set_here(map(0..SITES));
    let (mut w, mut p) = (Machine::new(everything), Machine::new(part(&genesis, &[0])));
    let mut b = EntryBuilder::new(&keys, 0);
    let row = |t: Transform| Row {
        component: pe_sim::ComponentId::TRANSFORM,
        instance: 0,
        bytes: bytemuck::bytes_of(&t).to_vec(),
    };
    let to = |site: u128| row(Transform::at(pos(middle(site) + 3.0, 0.25, 16.0)));
    let ops = [0, 2].map(|s| Op::SetRow { id: Target::Existing(brick(s, 4)), row: to(s) }).to_vec();
    let tx =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    let e = b.next(Class::Edit, Frame(6), Bytes::from(tx.encode()));
    w.to(5);
    let site = w.r.cells_at(Frame(4), &cells(2)).expect("a kept state");
    for m in [&mut w, &mut p] {
        m.source.add(e.clone());
        m.to(40);
    }
    assert!(matches!(w.r.outcome(&e.id()), Some((Frame(6), Outcome::Applied { .. }))));
    let said = p.r.outcome(&e.id());
    assert!(matches!(said, Some((Frame(6), Outcome::NotHere { .. }))), "{said:?}");
    assert_eq!(p.world().open().things.get(&brick(0, 4)), Some(&Frame(6)));
    p.r.arrive(site).expect("kept");
    for m in [&mut w, &mut p] {
        m.to(41);
    }
    assert_eq!(p.r.outcome(&e.id()), w.r.outcome(&e.id()));
    same("with both", &p, &w, &[0, 2].into());

    let part: Arrival = w.r.cells_at(Frame(40), &cells(3)).expect("kept");
    let mut whole = Machine::new(genesis);
    assert_eq!(whole.r.arrive(part.clone()), Err(ArriveError::Whole));
    whole.to(1);
    assert_eq!(p.r.arrive(Arrival { at: Frame(99), ..part }), Err(ArriveError::Ahead));
}

/// Every cell that reaches into the box from `lo` to `hi`, with all in it for those of 32 m.
fn boxed(lo: [f64; 3], hi: [f64; 3]) -> BTreeMap<CellKey, Known> {
    let mut out = BTreeMap::new();
    for level in SITE..ALL_FROM {
        let edge = pe_core::coords::cell_size(level).expect("a level");
        let axis = |a: usize| {
            let at = |v: f64| (v / edge).floor() as i128;
            at(lo[a] - edge / 8.0)..=at(hi[a] + edge / 8.0)
        };
        let known = Known { state: CellState::Whole { since: Frame(0) }, within: level == SITE };
        for (x, y, z) in axis(0).flat_map(|x| axis(1).flat_map(move |y| axis(2).map(move |z| (x, y, z)))) {
            out.insert(CellKey { level, c: [x, y, z] }, known);
        }
    }
    out
}

/// A player falls out of the world where the place to come back to isn't here: their body is gone for this machine, as it is
/// for one that never saw it there, and nothing is a guess. With that place it's there, and a roll-back over all of it says
/// the same.
#[test]
fn a_player_who_falls_into_the_void_goes_to_the_place_they_come_back_to() {
    use pe_world::preset::{Preset, Session, m1_session};
    let keys = TestKeys::new(3, 1);
    let who = keys.key(0);
    let plane = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line: pe_seams::LineId(pe_seams::Hash([7; 32])),
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: Vec::new(),
        members: vec![(who, perm::ADMIN | perm::EDITOR)],
    };
    let mut genesis = m1_session(&plane, BlobStore::default()).expect("the plane");
    let body = genesis.body_of(who).expect("a body");
    genesis.insert(body, Transform::at(pos(-50.0, 0.0, 0.0))).expect("beside the floor");

    let (falls, returns) = (boxed([-51.0, -40.0, -1.0], [-49.0, 3.0, 1.0]), boxed([-1.0, -3.0, 0.0], [1.0, 5.0, 3.0]));
    let with = |cells: &BTreeMap<CellKey, Known>| {
        let mut here = Here::only_from(ALL_FROM);
        cells.iter().for_each(|(&c, &k)| here.set(c, k));
        let places = genesis.places();
        let mut p = genesis
            .part(genesis.store().objects().filter(|&x| places.cell(x).is_some_and(|c| here.has(&c))))
            .expect("the same registry");
        p.set_here(here);
        p
    };
    let both: BTreeMap<_, _> = falls.iter().chain(&returns).map(|(&c, &k)| (c, k)).collect();
    let (mut w, mut p) = (Machine::new(with(&both)), Machine::new(with(&falls)));
    assert!(p.world().store().exists(body) && w.world().arrival_spot().is_some() && p.world().arrival_spot().is_none());
    let at = |m: &Machine| (m.world().store().get::<Transform>(body).copied(), m.r.physics().pose(body).ok());
    let place: Vec<(CellKey, Known)> = returns.into_iter().filter(|(c, _)| !p.world().here().has(c)).collect();
    let (mut back, mut comes) = (None, None);
    for f in 1..=150 {
        w.to(f);
        p.to(f);
        if let Some(back) = back.filter(|b| f == (b + 4) / 4 * 4 + 1) {
            comes = Some(w.r.cells_at(Frame((back + 4) / 4 * 4), &place).expect("a kept state"));
        }
        assert!(p.world().open().is_empty(), "frame {f}: {:?}", p.world().open());
        if back.is_none() && w.r.physics().pose(body).expect("a body").position[0] > -1.0 {
            back = Some(f);
        }
        match back {
            None => assert_eq!(at(&p), at(&w), "frame {f}"),
            Some(_) => {
                assert_eq!(at(&p), (None, None), "frame {f}");
                assert!(p.world().permits(who, perm::EDITOR), "a member all the same");
            }
        }
    }
    let back = back.expect("it fell for 30 m");
    p.r.arrive(comes.expect("it was back in time")).expect("kept");
    let late = EntryBuilder::new(&keys, 0).next(
        Class::Input,
        Frame(back - 10),
        Bytes::from(Input::Release { object: oid(99) }.encode()),
    );
    for f in 151..=180 {
        if f == 160 {
            [&mut w, &mut p].into_iter().for_each(|m| m.source.add(late.clone()));
        }
        w.to(f);
        p.to(f);
        assert_eq!(at(&p), at(&w), "frame {f}");
        assert!(at(&p).0.is_some() && p.world().open().is_empty());
    }
    assert!(p.r.cell_counts().put_in >= 2, "{:?}", p.r.cell_counts());
}

/// Cells and single groups over the network: what is read is what was sent, and nothing else is taken for one.
#[test]
fn an_arrivals_bytes_are_read_as_what_was_sent() {
    let keys = TestKeys::new(5, 2);
    let genesis = genesis(&keys);
    let mut everything = genesis.clone();
    everything.set_here(map(0..SITES));
    let (mut w, mut p) = (Machine::new(everything), Machine::new(part(&genesis, &[0])));
    let mut b = EntryBuilder::new(&keys, 0);
    let shove = push(&mut b, 5, brick(2, 3), [25.0, 0.0, 5.0]);
    let grab = b.next(Class::Input, Frame(6), Bytes::from(Input::Grab { object: brick(2, 0), hand: None }.encode()));
    for m in [&mut w, &mut p] {
        m.source.add(shove.clone());
        m.source.add(grab.clone());
        m.to(40);
    }
    let sent = w.r.cells_at(Frame(36), &cells(2)).expect("kept");
    let bytes = sent.to_bytes().expect("no compound shapes");
    println!("a site of {HIGH} bricks: {} bytes", bytes.len());
    let read = p.r.read_arrival(&bytes).expect("right");
    assert_eq!((read.at, &read.cells, &read.ids), (sent.at, &sent.cells, &sent.ids));
    for &x in &sent.ids {
        assert!(read.world.same_object(&sent.world, x), "{x:?}");
    }
    assert_eq!(read.image.physics_hash(), sent.image.physics_hash());
    assert_eq!(read.to_bytes().as_deref(), Some(&bytes[..]));
    // Cut short anywhere, too long, or with anything changed in it: refused, or at least never a panic.
    for n in (0..bytes.len()).step_by(7) {
        assert!(p.r.read_arrival(&bytes[..n]).is_err(), "{n}");
        let mut other = bytes.clone();
        other[n] ^= 1 << (n % 8);
        let _ = p.r.read_arrival(&other);
    }
    assert!(p.r.read_arrival(&[&bytes[..], &[0]].concat()).is_err());

    p.r.arrive(read).expect("kept");
    [&mut w, &mut p].into_iter().for_each(|m| m.to(60));
    same("from bytes", &p, &w, &[0, 2].into());

    // A group on its own, whose cell isn't here: told, then not needed any more.
    let top = brick(3, HIGH - 1);
    let told = w.r.things_at(Frame(56), [top]).expect("kept");
    assert!(
        told.cells.is_empty() && told.ids.contains(&top) && told.ids.contains(&brick(3, 0)),
        "with what it lies on"
    );
    p.r.arrive(p.r.read_arrival(&told.to_bytes().expect("bytes")).expect("right")).expect("kept");
    [&mut w, &mut p].into_iter().for_each(|m| m.to(61));
    let pose = |m: &Machine| (m.r.physics().pose(top).ok(), m.r.physics().velocity(top).ok());
    assert!(pose(&p).0.is_some());
    assert_eq!(pose(&p), pose(&w));
    p.r.let_go_things([top, brick(0, 0)]);
    [&mut w, &mut p].into_iter().for_each(|m| m.to(62));
    assert_eq!(pose(&p), (None, None));
    assert!((0..HIGH).all(|n| !p.world().store().exists(brick(3, n))), "the whole group goes");
    assert!((0..HIGH).all(|n| p.world().store().exists(brick(0, n))), "what lies in a cell that is here stays");
}

/// Where somebody else answers for the next place, what looks over there is no guess; what comes back from there they tell.
#[test]
fn a_look_into_a_place_somebody_answers_for_opens_nothing() {
    let keys = TestKeys::new(5, 2);
    let genesis = genesis(&keys);
    let mut everything = genesis.clone();
    everything.set_here(map(0..SITES));
    let (mut w, mut p) = (Machine::new(everything), Machine::new(part(&genesis, &[0, 1])));
    // Somebody is at site 2, from the 5th frame on.
    let border = pos(64.0, 0.0, 0.0);
    p.r.ask_who_tells(Arc::new(move |f, lo, hi| f.0 >= 5 && (lo - border).0[0] > -5.0 && (hi - border).0[0] < 27.0));
    let mut b = EntryBuilder::new(&keys, 0);
    // The brick at the foot of the next tower, thrown at this one's side: it stays this side of the border until it stops.
    let top = brick(1, HIGH - 1);
    let thrown = push(&mut b, 5, top, [340.0, 40.0, 0.0]);
    [&mut w, &mut p].into_iter().for_each(|m| m.source.add(thrown.clone()));
    let mut over = 0.0f64;
    for f in 1..=60u64 {
        w.to(f);
        p.to(f);
        over = over.max(w.r.physics().pose(top).expect("a body").position[0]);
        if over < 63.0 {
            same("near the border", &p, &w, &BTreeSet::from([0, 1]));
        }
    }
    assert!(over > 59.8, "it came to where the next place reaches: {over}");
}

/// Cells and entries from further back than the live line goes: they're stepped on a thread beside it, and come in with it. It
/// ends as whoever had everything all along.
#[test]
fn what_comes_in_from_far_back_is_stepped_beside_the_live_line() {
    let (mut came, mut swaps) = (0, 0);
    for seed in 0..3 {
        let mut next = random(seed + 77);
        let keys = TestKeys::new(5, 2);
        let genesis = genesis(&keys);
        let mut everything = genesis.clone();
        everything.set_here(map(0..SITES));
        let (mut w, mut p) = (Machine::new(everything), Machine::beside(part(&genesis, &[0]), CUT));
        let mut b = EntryBuilder::new(&keys, 0);
        let mut here = BTreeSet::from([0u128]);
        let (mut last, mut f) = (1, 0u64);
        let settled = |p: &Machine| {
            let s = p.r.rerun_status();
            s.job.is_none() && !s.under_way
        };
        let mut turns = 0;
        while f < 300 || !settled(&p) {
            turns += 1;
            assert!(turns < 30_000, "seed {seed}: {:?}", p.r.rerun_status());
            // The present waits for whatever is stepped beside it, however busy this machine is.
            if f < 300 || turns % 100 == 0 {
                f += 1;
            }
            if f < 300 && next(9) == 0 {
                let at = f.saturating_sub(next(40)).max(last + 1);
                if at <= f {
                    last = at;
                    let object = brick(u128::from(next(SITES as u64)), u128::from(next(HIGH as u64)));
                    let e = push(&mut b, at, object, [next(40) as f32 - 20.0, 0.0, next(40) as f32 - 20.0]);
                    [&mut w, &mut p].into_iter().for_each(|m| m.source.add(e.clone()));
                }
            }
            w.to(f);
            if f < 300 && f % 40 == 30 {
                let site = u128::from(f / 40 % SITES as u64);
                // From before any entry that may still come, as above.
                let from = Frame(f.saturating_sub(40) / 16 * 16);
                if let Some(a) = w.r.cells_at(from, &cells(site)).filter(|_| !here.contains(&site)) {
                    p.r.arrive(a).expect("within what is kept");
                    here.insert(site);
                    came += 1;
                }
            }
            // After a swap it stands where that was, and catches up over a few turns.
            for _ in 0..1_000 {
                p.r.advance(Frame(f), &mut p.source);
                if p.r.frame() == Frame(f) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!((p.r.frame(), p.r.faults()), (Frame(f), 0));
            std::thread::sleep(Duration::from_millis(1));
        }
        same(&format!("seed {seed}"), &p, &w, &here);
        w.to(f.next_multiple_of(CUT));
        p.to(f.next_multiple_of(CUT));
        same(&format!("seed {seed}, a cut"), &p, &w, &here);
        swaps += p.r.resim_report().routing.swaps;
    }
    println!("{came} came, {swaps} re-runs came in");
    assert!(came >= 9 && swaps >= 6, "{came}, {swaps}");
}

/// Two machines of 5 sites, one with all of them, one with the first two; site 2 was pushed about up to the frame its state is
/// from.
fn left_alone(keys: &TestKeys, pushes: &[(u64, ObjectId, [f32; 3])], at: u64) -> (Machine, Machine, Arrival) {
    let genesis = genesis(keys);
    let mut everything = genesis.clone();
    everything.set_here(map(0..SITES));
    let (mut w, mut p) = (Machine::new(everything), Machine::new(part(&genesis, &[0, 1])));
    let mut b = EntryBuilder::new(keys, 0);
    for &(f, x, impulse) in pushes {
        let e = push(&mut b, f, x, impulse);
        [&mut w, &mut p].into_iter().for_each(|m| m.source.add(e.clone()));
    }
    [&mut w, &mut p].into_iter().for_each(|m| (1..=at + 4).for_each(|f| m.to(f)));
    let a = w.r.cells_at(Frame(at), &cells(2)).expect("a kept state");
    (w, p, a)
}

/// A place where nobody was, caught up by itself, comes to what it would have been: here it is in the world of somebody who
/// stepped it all along. One that stood still for longer than a minute gets the first minute of it.
#[test]
fn a_place_that_stood_still_catches_up_a_minute() {
    let keys = TestKeys::new(5, 2);
    let pushes =
        [(5, brick(2, 4), [120.0, 90.0, 0.0]), (9, brick(2, 2), [40.0, 0.0, 60.0]), (50, brick(0, 3), [9.0; 3])];
    let (mut w, mut p, a) = left_alone(&keys, &pushes, 40);
    let mut a_minute = None;
    for f in 45..=4_000 {
        if w.r.frame() < Frame(f) {
            w.to(f);
        }
        p.to(f);
        if f == 40 + 3_600 {
            a_minute = Some((0..HIGH).map(|n| w.r.physics().pose(brick(2, n)).expect("a body")).collect::<Vec<_>>());
        }
        if f == 101 {
            // Within the minute it is as if it had never stood still.
            let mut q = Machine::new(part(&genesis(&keys), &[0, 1]));
            q.source.entries = p.source.entries.clone();
            (1..=f).for_each(|f| q.to(f));
            let s =
                q.r.stood_still(&a, Frame(96), CAUGHT_UP, &BTreeSet::new())
                    .expect("a frame it has")
                    .run()
                    .expect("stepped");
            assert_eq!(s.at, Frame(96));
            q.r.arrive(s).expect("kept");
            for f in 102..=130 {
                w.to(f);
                q.to(f);
                same("caught up", &q, &w, &[0, 1, 2].into());
            }
        }
    }
    // By then all lies still, but a song says how much time went by: it is moved along by what isn't caught up.
    let mut a = a;
    let song = Playback { position: 0, anchor: 7, duration: 9_000_000, period: 0, playing: 1, _pad: 0 };
    a.world.insert(brick(2, 0), song).expect("a song");
    let s =
        p.r.stood_still(&a, Frame(3_996), CAUGHT_UP, &BTreeSet::new()).expect("a frame it has").run().expect("stepped");
    let anchor = s.world.store().get::<Playback>(brick(2, 0)).expect("a song").anchor;
    assert_eq!(anchor, 7 + (3_996 - 3_600) - 40, "a minute was caught up, and no more");
    let poses: Vec<_> = (0..HIGH).map(|n| s.world.store().world_transform(brick(2, n)).expect("placed").pos).collect();
    let want = a_minute.expect("it came by");
    for (at, want) in poses.iter().zip(&want) {
        let far = (*at - Pos::ORIGIN).0.iter().zip(want.position).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        assert!(far < 1e-4, "{at:?}, {want:?}");
    }
    p.r.arrive(s).expect("kept");
    p.to(4_001);
    assert!(p.world().open().is_empty(), "{:?}", p.world().open());
}

/// One whose player jumps ahead goes on as it stood, with nothing caught up: only the times in its rows have moved along.
#[test]
fn a_place_can_go_on_as_it_stood() {
    let keys = TestKeys::new(5, 2);
    let (mut w, mut p, a) = left_alone(&keys, &[(30, brick(2, 4), [120.0, 90.0, 0.0])], 40);
    [&mut w, &mut p].into_iter().for_each(|m| m.to(101));
    let s =
        p.r.stood_still(&a, Frame(96), Duration::ZERO, &BTreeSet::new()).expect("a frame it has").run().expect("made");
    let pose = |a: &Arrival, n| a.world.store().world_transform(brick(2, n)).expect("placed");
    assert_eq!(s.at, Frame(96));
    assert!((0..HIGH).all(|n| pose(&s, n) == pose(&a, n)));
    p.r.arrive(s).expect("kept");
    p.to(102);
    let speed = p.r.physics().velocity(brick(2, 4)).expect("a body").0;
    assert!(speed.iter().any(|v| v.abs() > 0.5), "it goes on with its speed: {speed:?}");
}

/// What rolls out of the cell in that minute stands where it crossed, with its speed, and whoever has other neighbours loaded
/// gets the same bytes. Red with the neighbours of whoever steps it.
#[test]
fn what_leaves_a_place_in_its_minute_stands_at_the_border() {
    let keys = TestKeys::new(5, 2);
    let top = brick(2, HIGH - 1);
    let (mut w, mut p, a) = left_alone(&keys, &[(38, top, [900.0, 60.0, 0.0])], 40);
    let mut q = Machine::new(part(&genesis(&keys), &[0, 3, 4]));
    q.source.entries = p.source.entries.clone();
    (1..=161).for_each(|f| {
        if f > 44 {
            w.to(f);
            p.to(f);
        }
        q.to(f)
    });
    let of = |m: &Machine| {
        m.r.stood_still(&a, Frame(160), CAUGHT_UP, &BTreeSet::new()).expect("a frame it has").run().expect("stepped")
    };
    let (s, others) = (of(&p), [of(&w), of(&q)]);
    for o in &others {
        assert!(o.to_bytes().expect("bytes") == s.to_bytes().expect("bytes"), "the same, whatever else is here");
    }
    let x = (s.world.store().world_transform(top).expect("placed").pos - Pos::ORIGIN).0[0];
    assert!((96.0..97.0).contains(&x), "it stands past the border at 96 m: {x}");
    assert!(s.world.open().is_empty(), "and nothing is a guess");
    p.r.arrive(s).expect("kept");
    p.to(162);
    let v = p.r.physics().velocity(top).expect("a body").0[0];
    assert!(v > 5.0, "it goes on with the speed it had: {v}");
}

/// A group that gets its minute with another cell stands there immovable: what falls on it lies on it, and it doesn't come out.
#[test]
fn a_group_that_moves_elsewhere_holds_up_what_falls_on_it() {
    let keys = TestKeys::new(5, 2);
    let top = brick(2, HIGH - 1);
    let (mut w, p, a) = left_alone(&keys, &[(30, top, [0.0, 150.0, 0.0])], 40);
    let below: BTreeSet<ObjectId> = (0..HIGH - 1).map(|n| brick(2, n)).collect();
    let y = |w: &World| (w.store().world_transform(top).expect("placed").pos - Pos::ORIGIN).0[1];
    assert!(y(&a.world) > 2.4, "it is in the air: {}", y(&a.world));
    (45..=401).for_each(|f| w.to(f));
    let s = w.r.stood_still(&a, Frame(400), CAUGHT_UP, &below).expect("a frame it has").run().expect("stepped");
    assert!((2.2..2.4).contains(&y(&s.world)), "it lies on them: {}", y(&s.world));
    assert!(s.ids.contains(&top) && s.ids.is_disjoint(&below), "{:?}", s.ids);
    assert_eq!(p.r.frame(), Frame(44));
}

/// A cell that turned out to be wrong here is replaced whole, though nothing in it was marked. Red without `replaces`.
#[test]
fn a_wrong_cell_is_replaced() {
    let keys = TestKeys::new(5, 2);
    let genesis = genesis(&keys);
    let mut everything = genesis.clone();
    everything.set_here(map(0..SITES));
    let mut w = Machine::new(everything);
    let mut wrong = part(&genesis, &[0, 1]);
    wrong.insert(brick(1, 4), Transform::at(pos(middle(1) + 3.0, 0.25, 10.0))).expect("placed");
    for replaces in [false, true] {
        let mut p = Machine::new(wrong.clone());
        p.to(41);
        if w.r.frame() < Frame(41) {
            w.to(41);
        }
        let a = w.r.cells_at(Frame(40), &cells(1)).expect("a kept state");
        p.r.arrive(Arrival { replaces, ..a }).expect("kept");
        p.to(42);
        let pose = |m: &Machine| m.r.physics().pose(brick(1, 4)).expect("a body").position[0];
        if replaces {
            w.to(42);
            same("replaced", &p, &w, &[0, 1].into());
        } else {
            assert!(pose(&p) > pose(&w) + 1.0, "what is here and no guess stays");
        }
    }
}

/// How deep two boxes of half this size are in each other: along the axis that parts them soonest, 0 if one parts them now.
fn depth(a: &Pose, b: &Pose, half: f64) -> f64 {
    let axes = |p: &Pose| {
        let [x, y, z, w] = p.rotation.map(f64::from);
        [
            [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y + z * w), 2.0 * (x * z - y * w)],
            [2.0 * (x * y - z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + x * w)],
            [2.0 * (x * z + y * w), 2.0 * (y * z - x * w), 1.0 - 2.0 * (x * x + y * y)],
        ]
    };
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let cross =
        |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let (u, v) = (axes(a), axes(b));
    let apart = [0, 1, 2].map(|i| a.position[i] - b.position[i]);
    let edges = u.iter().flat_map(|&x| v.iter().map(move |&y| cross(x, y)));
    let mut least = f64::MAX;
    for n in u.iter().chain(&v).copied().chain(edges) {
        let len = dot(n, n).sqrt();
        if len < 1e-6 {
            continue;
        }
        let reach: f64 = u.iter().chain(&v).map(|&x| half * dot(n, x).abs()).sum();
        least = least.min((reach - dot(n, apart).abs()) / len);
    }
    least.max(0.0)
}

/// Two neighbouring places wake at the same frame, with a pile over the border between them that was falling when time stopped.
/// Each gets its minute alone. Every box comes from one of them only, in whichever order they come in, and what then lies in
/// one another is pushed apart gently. Red where both move the boxes they share.
#[test]
fn two_places_that_wake_together_share_a_pile() {
    const PILE: u128 = 24;
    let keys = TestKeys::new(5, 2);
    let piled = |n: u128| oid(10_000 + n);
    let (mut pairs, mut deepest, mut fastest, mut shared) = (0, 0.0f64, 0.0f64, 0);
    for seed in 1..=10 {
        let mut rnd = random(seed);
        let mut g = genesis(&keys);
        for n in 0..PILE {
            let mut off = |by: f64| by * (rnd(2_001) as f64 / 1_000.0 - 1.0);
            let at = pos(96.0 + off(1.2), 0.4 + 0.3 * n as f64, 16.0 + off(1.2));
            g.create(piled(n), None, keys.key(0), GENESIS).expect("made");
            g.insert(piled(n), Transform::at(at)).expect("placed");
            g.insert(piled(n), dynamic()).expect("a body");
            g.insert(piled(n), cuboid([0.25; 3])).expect("a shape");
        }
        let mut everything = g.clone();
        everything.set_here(map(0..SITES));
        let stops = 20 + 4 * rnd(30);
        let mut w = Machine::new(everything);
        (1..=stops + 4).for_each(|f| w.to(f));
        let [left, right] = [2, 3].map(|s| w.r.cells_at(Frame(stops), &cells(s)).expect("a kept state"));
        // The first cell's by its key, as they wake together.
        let both: BTreeSet<ObjectId> =
            left.ids.intersection(&right.ids).copied().filter(|&x| !w.r.physics().is_static(x)).collect();
        shared += both.len();
        let come = |first_left: bool| {
            let mut p = Machine::new(part(&g, &[0, 1]));
            (1..=401).for_each(|f| p.to(f));
            let of = |a: &Arrival, not: &BTreeSet<ObjectId>| {
                p.r.stood_still(a, Frame(400), CAUGHT_UP, not).expect("a frame it has").run().expect("stepped")
            };
            let (l, r) = (of(&left, &BTreeSet::new()), of(&right, &both));
            let twice: Vec<_> = l.ids.intersection(&r.ids).filter(|&&x| !w.r.physics().is_static(x)).collect();
            assert!(twice.is_empty(), "seed {seed}: in both {twice:?}");
            let mut all = [l, r];
            if !first_left {
                all.reverse();
            }
            all.into_iter().for_each(|a| p.r.arrive(a).expect("kept"));
            p.to(401);
            p
        };
        let (mut p, mut q) = (come(true), come(false));
        let pose = |m: &Machine, n: u128| m.r.physics().pose(piled(n)).expect("a body");
        let mut hit = BTreeSet::new();
        for (a, b) in (0..PILE).flat_map(|a| (0..a).map(move |b| (a, b))) {
            let d = depth(&pose(&p, a), &pose(&p, b), 0.25);
            // Whatever lies on something is a little in it.
            if d > 0.02 {
                pairs += 1;
                deepest = deepest.max(d);
                hit.extend([a, b]);
            }
        }
        for f in 402..=520 {
            p.to(f);
            q.to(f);
            for &n in &hit {
                let v = p.r.physics().velocity(piled(n)).expect("a body").0;
                fastest = fastest.max(v.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>().sqrt());
            }
        }
        assert!((0..PILE).all(|n| pose(&p, n) == pose(&q, n)), "seed {seed}: the order they came in doesn't matter");
        assert!(p.world().open().is_empty(), "seed {seed}: {:?}", p.world().open());
        let still = |a: u128, b: u128| depth(&pose(&p, a), &pose(&p, b), 0.25);
        let left_in = (0..PILE).flat_map(|a| (0..a).map(move |b| (a, b))).map(|(a, b)| still(a, b)).fold(0.0, f64::max);
        assert!(left_in < 0.05, "seed {seed}: two seconds later nothing lies in anything: {left_in}");
    }
    println!(
        "{shared} shared, {pairs} pairs in one another at once, {deepest:.3} m at most, {fastest:.2} m/s at most after"
    );
    assert!(shared > 0, "none lay over the border");
    assert!(fastest < 6.0, "{fastest}");
}

/// A presence that comes in late wakes a place at a frame whose state would be gone by then, on a PC that keeps only every
/// eighth of them: asked for, it is there once that frame is stepped again. Red without the asking.
#[test]
fn the_state_a_place_wakes_with_is_kept() {
    let keys = TestKeys::new(5, 2);
    let (mut w, _, a) = left_alone(&keys, &[(30, brick(2, 4), [120.0, 90.0, 0.0])], 40);
    let mut p = Machine::seldom(part(&genesis(&keys), &[0, 1]), 8);
    p.to(220);
    let none = BTreeSet::new();
    assert!(p.r.stood_still(&a, Frame(180), CAUGHT_UP, &none).is_none(), "it isn't one of its frames");
    p.r.keep_state(Frame(180));
    let late = push(&mut EntryBuilder::new(&keys, 1), 178, brick(0, 3), [9.0, 0.0, 0.0]);
    [&mut w, &mut p].into_iter().for_each(|m| m.source.add(late.clone()));
    (221..=300).for_each(|f| p.to(f));
    (45..=301).for_each(|f| w.to(f));
    let s = p.r.stood_still(&a, Frame(180), CAUGHT_UP, &none).expect("it was kept").run().expect("stepped");
    p.r.arrive(s).expect("kept");
    p.to(301);
    same("woken late", &p, &w, &[0, 1, 2].into());
}

/// Something is guessed to lie in a small cell. The cube around that comes, which has nothing small in it: the thing goes, and the
/// small cell is a guess no more. Red with the cells compared one by one.
#[test]
fn a_cube_settles_what_was_guessed_in_the_small_cells_in_it() {
    let keys = TestKeys::new(5, 2);
    let genesis = genesis(&keys);
    let mut everything = genesis.clone();
    everything.set_here(map(0..SITES));
    let mut w = Machine::new(everything);
    let mut wrong = part(&genesis, &[0, 1]);
    let pebble = oid(9_000);
    wrong.create(pebble, None, keys.key(0), GENESIS).expect("made");
    wrong.insert(pebble, Transform::at(pos(middle(1) + 5.0, 0.02, 10.0))).expect("placed");
    wrong.insert(pebble, dynamic()).expect("a body");
    wrong.insert(pebble, cuboid([0.02; 3])).expect("a shape");
    wrong.insert(pebble, SimSize { metres: 1.0 / 16.0 }).expect("sized");
    let small = wrong.places().cell(pebble).expect("it lies in one");
    assert!(small.level < SITE, "{small:?}");
    wrong.mark_open([pebble], Frame(1));
    let mut p = Machine::new(wrong);
    [&mut w, &mut p].into_iter().for_each(|m| m.to(41));
    assert!(matches!(p.world().cell_hash(&small), CellHash::Open(_)));
    // As of after the guess.
    let a = w.r.cells_at(Frame(40), &cells(1)).expect("a kept state");
    p.r.arrive(a).expect("kept");
    for f in 42..=60 {
        [&mut w, &mut p].into_iter().for_each(|m| m.to(f));
        assert!(!p.world().store().exists(pebble) && !p.r.physics().has_body(pebble), "frame {f}");
        same("the cube", &p, &w, &[0, 1].into());
    }
}

/// A small cell went, and later the whole cube around it comes: the small one stays with it. Red with only the very cells that came
/// taken off the list.
#[test]
fn a_cube_that_comes_brings_back_the_small_cells_in_it() {
    let keys = TestKeys::new(5, 2);
    let genesis = genesis(&keys);
    let mut everything = genesis.clone();
    everything.set_here(map(0..SITES));
    let (mut w, mut p) = (Machine::new(everything), Machine::new(part(&genesis, &[0, 1])));
    [&mut w, &mut p].into_iter().for_each(|m| m.to(20));
    // In a corner of the cube, far from the tower.
    let small = CellKey { level: SITE - 3, c: [8 + 7, 7, 7] };
    p.r.let_go([(small, true)]);
    [&mut w, &mut p].into_iter().for_each(|m| m.to(41));
    assert!(!p.world().here().has(&small) && p.world().here().has(&cells(1)[1].0));
    p.r.arrive(w.r.cells_at(Frame(40), &cells(1)).expect("a kept state")).expect("kept");
    for f in 42..=60 {
        [&mut w, &mut p].into_iter().for_each(|m| m.to(f));
        assert!(p.world().here().has(&small), "frame {f}");
    }
    same("whole again", &p, &w, &[0, 1].into());
}

/// Bricks fly over the border and edits move them there, make new ones and take some away, in whatever is here. After every frame,
/// whatever is here and isn't what it is for everybody is a guess by its own word, and a cell that has a hash has everybody's. A
/// game ends once something comes in from a place that isn't here: that is for others to tell, and here nobody does.
#[test]
fn whatever_differs_is_a_guess_by_its_own_word() {
    let (mut frames, mut opened, mut edits, mut hashes, mut told) = (0, 0, 0, 0, 0);
    for seed in 0..12 {
        let mut next = random(seed + 501);
        let keys = TestKeys::new(5, 2);
        let genesis = genesis(&keys);
        let mut everything = genesis.clone();
        everything.set_here(map(0..SITES));
        let (mut w, mut p) = (Machine::new(everything), Machine::new(part(&genesis, &[1, 2])));
        let mut b = EntryBuilder::new(&keys, 0);
        let mut ids: Vec<ObjectId> = (1..=2).flat_map(|s| (0..HIGH).map(move |n| brick(s, n))).collect();
        let mut made: Vec<pe_seams::EntryRef> = Vec::new();
        for f in 2..=160u64 {
            let any = |next: &mut dyn FnMut(u64) -> u64| ids[next(ids.len() as u64) as usize];
            let e = match next(30) {
                0 | 1 => {
                    let along = |next: &mut dyn FnMut(u64) -> u64| next(900) as f32 - 450.0;
                    let impulse = [along(&mut next), next(100) as f32, along(&mut next) / 4.0];
                    Some(push(&mut b, f, any(&mut next), impulse))
                }
                2 | 3 => {
                    // From a site that isn't here to one that isn't, over those that are.
                    let to = Transform::at(pos(16.0 + next(128) as f64, 0.25 + next(4) as f64, 10.0 + next(12) as f64));
                    let row = |c, bytes: &[u8]| Row { component: c, instance: 0, bytes: bytes.to_vec() };
                    let at = row(pe_sim::ComponentId::TRANSFORM, bytemuck::bytes_of(&to));
                    let id = Target::Existing(any(&mut next));
                    let op = match next(5) {
                        0 => Op::Delete { id },
                        1 => Op::Undelete { id: any(&mut next) },
                        2 => {
                            let body = row(<RigidBody as pe_sim::Component>::ID, bytemuck::bytes_of(&dynamic()));
                            let shape = cuboid([0.25; 3]);
                            let shape = row(<Collider as pe_sim::Component>::ID, bytemuck::bytes_of(&shape));
                            Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![at, body, shape] }
                        }
                        _ => Op::SetRow { id, row: at },
                    };
                    let ops = vec![op];
                    let (inline, actor, label) = (vec![], Actor::Person, None);
                    let t = Transaction { inline, actor, label, preconditions: vec![], ops, blobs: vec![] };
                    let e = b.next(Class::Edit, Frame(f), Bytes::from(t.encode()));
                    made.push(e.id());
                    edits += 1;
                    Some(e)
                }
                _ => None,
            };
            e.iter().for_each(|e| [&mut w, &mut p].into_iter().for_each(|m| m.source.add(e.clone())));
            [&mut w, &mut p].into_iter().for_each(|m| m.to(f + 1));
            made.retain(|e| {
                let Some((_, Outcome::Applied { created, .. })) = w.r.outcome(e) else { return true };
                let new: Vec<ObjectId> = created.iter().copied().filter(|x| !ids.contains(x)).collect();
                ids.extend(new);
                false
            });
            let (here, all) = (p.world(), w.world());
            let mine: Vec<(CellKey, bool)> = (1..=2).flat_map(cells).map(|(c, k)| (c, k.within)).collect();
            if all.things_in(&mine).iter().any(|x| !here.store().exists(*x) && here.went_from(*x).is_none()) {
                told += 1;
                break;
            }
            frames += 1;
            let of = |m: &Machine, x| (m.r.physics().pose(x).ok(), m.r.physics().velocity(x).ok());
            let (open, places) = (here.open(), here.places());
            opened = opened.max(open.things.len());
            for x in here.store().objects().filter(|&x| of(&p, x) != of(&w, x)) {
                assert!(
                    open.things.contains_key(&x),
                    "seed {seed}, frame {f}: {x:?} differs and is no guess: {open:?}"
                );
                let hash = here.cell_hash(&places.cell(x).expect("it lies in one"));
                assert!(
                    matches!(hash, CellHash::Open(_) | CellHash::NotHere),
                    "seed {seed}, frame {f}: {x:?}: {hash:?}"
                );
            }
            if (f + 1).is_multiple_of(CUT) {
                for (c, within) in &mine {
                    // Where an open thing really lies is for others to tell too.
                    let lies = all.things_in(&[(*c, *within)]);
                    if lies.iter().any(|x| open.things.contains_key(x) || !here.store().exists(*x)) {
                        continue;
                    }
                    let hash = here.cell_hash(c);
                    if !matches!(hash, CellHash::Open(_)) {
                        assert_eq!(hash, all.cell_hash(c), "seed {seed}, frame {f}: {c:?}");
                        hashes += 1;
                    }
                }
            }
        }
    }
    println!("{frames} frames, {edits} edits, {opened} open at most, {hashes} hashes, {told} games ended early");
    assert!(frames > 400 && edits > 30 && opened > 3 && hashes > 100, "{frames}, {edits}, {opened}, {hashes}");
}

/// The things of a house whose cell isn't here: its topmost object, which has the body, a shelf 2 m from there with a shape and no
/// body, and two boxes that hang below the shelf and move freely. What carries them is the board: nothing hangs below it, so it doesn't
/// come with them.
const HOUSE: u128 = 900;
const SHELF: u128 = 901;
const BOXES: [u128; 2] = [902, 903];
const BOARD: u128 = 904;

/// The world with that house at a site, clear of the tower. One box stands on the board; the other is in the air above it.
fn with_house(keys: &TestKeys, site: u128) -> World {
    let mut w = genesis(keys);
    let k = keys.key(0);
    let mut make = |id: u128, parent: Option<u128>, t: Transform, body: Option<RigidBody>, half: [f32; 3]| {
        w.create(oid(id), parent.map(oid), k, GENESIS).expect("made");
        w.insert(oid(id), t).expect("placed");
        if let Some(b) = body {
            w.insert(oid(id), b).expect("a body");
        }
        w.insert(oid(id), cuboid(half)).expect("a shape");
    };
    // An eighth of a cell from the border and more: what looks nearer to it looks beyond.
    make(HOUSE, None, Transform::at(pos(middle(site) - 6.0, 0.5, 6.0)), Some(RigidBody::STATIC_DEFAULT), [0.2; 3]);
    make(SHELF, Some(HOUSE), Transform::local([1.6, 1.2, 0.0]), None, [0.1, 0.02, 0.1]);
    make(BOARD, Some(HOUSE), Transform::local([1.6, 1.2, 0.0]), None, [0.8, 0.05, 0.5]);
    for (id, x, y) in [(BOXES[0], -0.4, 0.3), (BOXES[1], 0.4, 3.0)] {
        make(id, Some(SHELF), Transform::local([x, y, 0.0]), Some(dynamic()), [0.25; 3]);
    }
    w.settle_apart_anew();
    w
}

/// The cell the house lies in, by the whole world.
fn cell_of_house(w: &World) -> CellKey {
    w.places().cell(oid(HOUSE)).expect("it lies somewhere")
}

/// A map with the first site and without the house's cell.
fn map_without_house(w: &World) -> Here {
    let mut here = map([0]);
    let c = cell_of_house(w);
    assert!(c.level > SITE && c.level < ALL_FROM, "{c:?}");
    here.forget(c, false);
    here
}

/// Two machines: one with everything, the house at `site`, and one with the first site and no cell of the house. It got `boxes` as somebody with everything had them
/// at frame 4, by bytes. Others answer for what isn't here.
fn beside_a_house(keys: &TestKeys, site: u128, boxes: &[u128]) -> (Machine, Machine) {
    let whole = with_house(keys, site);
    let mut everything = whole.clone();
    everything.set_here(map(0..SITES));
    let mut bare = whole.part((0..HIGH).map(|n| brick(0, n)).chain([oid(1)])).expect("the same registry");
    bare.set_here(map_without_house(&whole));
    let (mut w, mut p) = (Machine::new(everything), Machine::new(bare));
    p.r.ask_who_tells(Arc::new(|_, _, _| true));
    [&mut w, &mut p].into_iter().for_each(|m| m.to(6));
    assert!(!p.world().store().exists(oid(HOUSE)));
    assert!(w.world().open().is_empty(), "who has everything guesses nothing: {:?}", w.world().open());
    let told = w.r.things_at(Frame(4), boxes.iter().map(|&b| oid(b))).expect("kept");
    let read = p.r.read_arrival(&told.to_bytes().expect("bytes")).expect("right");
    p.r.arrive(read).expect("kept");
    [&mut w, &mut p].into_iter().for_each(|m| m.to(7));
    (w, p)
}

fn is_as(p: &Machine, w: &Machine, x: u128) -> bool {
    let of = |m: &Machine| (m.r.physics().pose(oid(x)).ok(), m.r.physics().velocity(oid(x)).ok());
    of(p).0.is_some() && of(p) == of(w)
}

fn no_guess_and_every_cell_right(what: &str, p: &Machine, w: &Machine) {
    assert!(p.world().open().is_empty(), "{what}: {:?}", p.world().open());
    assert_eq!(p.world().cell_hash(&cell_of_house(w.world())), CellHash::NotHere, "{what}");
    for level in SITE..ALL_FROM {
        for (x, y, z) in (-1..4).flat_map(|x| (-1..=1).flat_map(move |y| (-1..=1).map(move |z| (x, y, z)))) {
            let c = CellKey { level, c: [x, y, z] };
            let here = p.world().cell_hash(&c);
            assert!(here == CellHash::NotHere || here == w.world().cell_hash(&c), "{what}: {c:?}");
        }
    }
}

/// Two boxes come with the topmost object of their house and with the shelf they hang below, but not with the house's cell. They come
/// to rest on the board as they do for everybody, though only the body that came has the board's shape, and every cell that is here has
/// everybody's hash, the one they lie in among them. A third machine that gets the boxes from this one is as right. Red if the bytes
/// don't say where the house really lies.
#[test]
fn a_box_comes_without_its_house() {
    let keys = TestKeys::new(5, 2);
    let (mut w, mut p) = beside_a_house(&keys, 0, &BOXES);
    assert!(p.world().is_alone(oid(HOUSE)) && p.world().is_alone(oid(SHELF)));
    assert!(!p.world().store().exists(oid(BOARD)), "the board comes with its house");
    let one = w.r.things_at(Frame(4), [oid(BOXES[0])]).expect("kept");
    assert!(!one.ids.contains(&oid(BOXES[1])), "each box comes by itself");
    let mut q = beside_a_house(&keys, 0, &[]).1;
    for f in 8..=80 {
        [&mut w, &mut p, &mut q].into_iter().for_each(|m| m.to(f));
        assert!(BOXES.iter().all(|&x| is_as(&p, &w, x)), "frame {f}");
        if f == 52 {
            let from_p = p.r.things_at(Frame(48), BOXES.map(oid)).expect("kept");
            let bytes = from_p.to_bytes().expect("bytes");
            assert_eq!(Some(&bytes), w.r.things_at(Frame(48), BOXES.map(oid)).expect("kept").to_bytes().as_ref());
            q.r.arrive(q.r.read_arrival(&bytes).expect("right")).expect("kept");
            // Whether it's a guess goes along.
            let size = pe_world::open::Size { since: Frame(40), at: cell_of_house(w.world()) };
            // So does whether a cell is one only for what lay in it.
            let [visited, other] = [0, 1].map(|x| CellKey { level: SITE, c: [x, 0, 0] });
            let marks = pe_world::open::Open {
                sizes: [(oid(HOUSE), size)].into(),
                cells: [(visited, Frame(40)), (other, Frame(41))].into(),
                visited: [visited].into(),
                ..Default::default()
            };
            let mut guess = from_p.clone();
            guess.world.open_too(&marks);
            let read = q.r.read_arrival(&guess.to_bytes().expect("bytes")).expect("right");
            assert_eq!((read.world.open(), read.world.alone()), (&marks, from_p.world.alone()));
            // But not if something lay in it that doesn't come along: whoever reads it couldn't know what it waits for.
            let been = pe_world::open::Been { cells: [visited].into(), reached: None };
            guess.world.open_too(&pe_world::open::Open {
                cells: [(visited, Frame(40))].into(),
                visited: [visited].into(),
                been: [(oid(9_999), been)].into(),
                ..Default::default()
            });
            let read = q.r.read_arrival(&guess.to_bytes().expect("bytes")).expect("right");
            assert_eq!(read.world.open(), &pe_world::open::Open { visited: BTreeSet::new(), ..marks.clone() });
            // A size no cell has is refused.
            for level in [pe_core::coords::MIN_LEVEL - 1, pe_core::coords::MAX_LEVEL + 1] {
                let mut odd = from_p.clone();
                let sizes = from_p.world.alone().keys().map(|&x| (x, level)).collect();
                odd.world.set_alone(sizes);
                assert!(q.r.read_arrival(&odd.to_bytes().expect("bytes")).is_err(), "level {level}");
            }
        }
        if u64::is_multiple_of(f, CUT) {
            no_guess_and_every_cell_right("the second", &p, &w);
        }
    }
    assert!(BOXES.iter().all(|&x| is_as(&q, &w, x)));
    no_guess_and_every_cell_right("the third", &q, &w);
}

/// Somebody changes the friction of a house that is here only above a box. Here the body can't be made anew without its board, so it
/// stays as it is: the box stays up, as a guess, from that frame on. Once the house's cell and the box's have come all is right. Red with
/// the body built from what is here (the box falls through), and with no mark.
#[test]
fn a_house_that_is_not_here_is_never_built_from_what_is() {
    let keys = TestKeys::new(5, 2);
    let (mut w, mut p) = beside_a_house(&keys, 0, &[BOXES[0]]);
    [&mut w, &mut p].into_iter().for_each(|m| m.to(60));
    let mut b = EntryBuilder::new(&keys, 0);
    let body = RigidBody { friction: 0.05, ..RigidBody::STATIC_DEFAULT };
    let row = Row { component: RigidBody::ID, instance: 0, bytes: bytemuck::bytes_of(&body).to_vec() };
    let ops = vec![Op::SetRow { id: Target::Existing(oid(HOUSE)), row }];
    let tx =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    let e = b.next(Class::Edit, Frame(61), Bytes::from(tx.encode()));
    let height = |m: &Machine| m.r.physics().pose(oid(BOXES[0])).expect("a body").position[1];
    let before = height(&p);
    for m in [&mut w, &mut p] {
        m.source.add(e.clone());
        m.to(100);
        assert_eq!(m.world().store().get::<RigidBody>(oid(HOUSE)), Some(&body), "the edit counts");
    }
    assert!((height(&p) - before).abs() < 0.01, "{before} {}", height(&p));
    let open = &p.world().open().things;
    assert_eq!([HOUSE, BOXES[0]].map(|x| open.get(&oid(x)).copied()), [Some(Frame(61)); 2], "{open:?}");
    assert!((0..HIGH).all(|n| !open.contains_key(&brick(0, n))), "not the tower beside it: {open:?}");
    // The house's cell, with everything that is a guess here.
    let whole = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    let mut asked = vec![(cell_of_house(w.world()), whole)];
    asked.extend(p.world().open().cells.keys().filter(|c| **c != asked[0].0).map(|&c| (c, whole)).collect::<Vec<_>>());
    let a = w.r.cells_at(Frame(100), &asked).expect("kept");
    assert!(a.ids.contains(&oid(HOUSE)) && a.ids.contains(&oid(BOXES[0])));
    p.r.arrive(Arrival { replaces: true, ..a }).expect("kept");
    for f in 101..=140 {
        [&mut w, &mut p].into_iter().for_each(|m| m.to(f));
        assert!(BOXES.iter().all(|&x| is_as(&p, &w, x)), "frame {f}");
    }
    assert!(!p.world().is_alone(oid(HOUSE)) && p.world().open().is_empty(), "{:?}", p.world().open());
}

/// Two boxes in one house of which nothing else is here. The first goes while the second is in the air: the house keeps its body, and the
/// second lands where it does for everybody. With the second gone, nothing is left of the house (@world-chunks). Red if the bodies of all
/// that is named are taken out.
#[test]
fn a_house_keeps_its_body_until_the_last_box_goes() {
    let keys = TestKeys::new(5, 2);
    let (mut w, mut p) = beside_a_house(&keys, 2, &BOXES);
    [&mut w, &mut p].into_iter().for_each(|m| m.to(10));
    let stands = |m: &Machine| m.r.physics().pose(oid(BOXES[1])).expect("a body").position[1];
    let from = stands(&p);
    p.r.let_go_things([oid(BOXES[0])]);
    for f in 11..=140 {
        [&mut w, &mut p].into_iter().for_each(|m| m.to(f));
        assert!(is_as(&p, &w, BOXES[1]), "frame {f}");
        assert!(p.r.physics().has_body(oid(HOUSE)) && !p.r.physics().has_body(oid(BOXES[0])), "frame {f}");
    }
    assert!(stands(&p) < from - 2.0 && stands(&p) > 1.9, "it fell onto the board: {from} {}", stands(&p));
    no_guess_and_every_cell_right("one box", &p, &w);
    p.r.let_go_things([oid(BOXES[1])]);
    p.to(141);
    assert!([HOUSE, SHELF].iter().chain(&BOXES).all(|&x| !p.world().store().exists(oid(x))));
    assert!(!p.r.physics().has_body(oid(HOUSE)) && p.world().alone().is_empty());
}

fn row<C: Component + bytemuck::Pod>(c: C) -> Row {
    Row { component: C::ID, instance: 0, bytes: bytemuck::bytes_of(&c).to_vec() }
}

/// The objects of `m`'s view.
fn ids(m: &Machine) -> BTreeSet<ObjectId> {
    m.r.view().objects.iter().map(|o| o.id).collect()
}

/// What the views should name as having come or left with its place.
#[derive(Default)]
struct Told(Vec<(u64, BTreeSet<ObjectId>)>);

impl Told {
    /// `m`'s view of `f` names what it has more or less than `shown`, the last one, and what those of the last 15 frames named so.
    fn next(&mut self, f: u64, m: &Machine, shown: &BTreeSet<ObjectId>) {
        self.0.push((f, ids(m).symmetric_difference(shown).copied().collect()));
        self.0.retain(|(at, _)| at + 15 >= f);
        let all: BTreeSet<ObjectId> = self.0.iter().flat_map(|(_, ids)| ids).copied().collect();
        assert_eq!(*m.r.view().places.as_ref().expect("a part").with_place, all, "frame {f}");
    }
}

fn site_of(m: &Machine, site: u128) -> usize {
    ids(m).iter().filter(|x| (0..HIGH).any(|n| brick(site, n) == **x)).count()
}

/// `world`, a part, for a player in the first site, whose views take so much of a place at once.
fn in_portions(world: World, comes: usize, goes: usize, keep_view: bool) -> Machine {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.on_loop_cap = u64::MAX;
    config.cut_every = CUT;
    config.view_portion = Some(Portion { comes, goes });
    config.keep_view = keep_view;
    let r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    let mut m = Machine { r, source: Source::default() };
    m.r.look_from(pos(middle(0), 1.0, 16.0));
    m
}

/// What somebody makes or deletes is never told of as having come with a place, also right beside one that comes.
#[test]
fn what_is_made_or_deleted_did_not_come_with_its_place() {
    let keys = TestKeys::new(5, 2);
    let genesis = genesis(&keys);
    let mut everything = genesis.clone();
    everything.set_here(map(0..SITES));
    let (mut w, mut p) = (Machine::new(everything), Machine::new(part(&genesis, &[0, 1])));
    let mut b = EntryBuilder::new(&keys, 0);
    w.to(20);
    p.to(20);
    p.r.arrive(w.r.cells_at(Frame(16), &cells(3)).expect("a kept state")).expect("kept");
    let before = ids(&p);
    let rows = vec![
        row(Transform::at(pos(middle(0) + 5.0, 1.0, 16.0))),
        row(RigidBody::STATIC_DEFAULT),
        row(cuboid([0.25; 3])),
    ];
    let ops = vec![
        Op::Create { new: 0, parent: Target::Root, index: None, rows },
        Op::Delete { id: Target::Existing(brick(1, HIGH - 1)) },
    ];
    let t =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    p.source.add(b.next(Class::Edit, Frame(20), Bytes::from(t.encode())));
    p.to(21);
    let v = p.r.view();
    let came: BTreeSet<ObjectId> = (0..HIGH).map(|n| brick(3, n)).collect();
    let now = ids(&p);
    let new = now.difference(&before).filter(|x| !came.contains(x)).count();
    assert_eq!((new, now.contains(&brick(1, HIGH - 1))), (1, false), "the edit is in");
    let places = v.places.as_ref().expect("a part");
    assert_eq!(*places.with_place, came);
    assert!(!places.ranged, "the rest is only on its way");
    p.to(37);
    assert!(p.r.view().places.as_ref().expect("a part").with_place.is_empty(), "it is told of for a moment only");
    // One of them is deleted, and that is undone.
    let x = brick(3, HIGH - 1);
    for (f, op, there) in [(37, Op::Delete { id: Target::Existing(x) }, false), (38, Op::Undelete { id: x }, true)] {
        let t = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![op],
            blobs: vec![],
        };
        p.source.add(b.next(Class::Edit, Frame(f), Bytes::from(t.encode())));
        p.to(f + 1);
        assert_eq!(ids(&p).contains(&x), there, "frame {f}");
        assert!(p.r.view().places.as_ref().expect("a part").with_place.is_empty(), "frame {f}");
    }
}

/// A place comes into the view a portion a step and leaves it so, whatever is stepped again meanwhile; what is touched goes first;
/// one that comes back as it leaves is never missing. The same where every object of each view is built anew. Each view is checked against one built whole (`check_kept_view`).
#[test]
fn a_place_comes_into_the_view_and_leaves_it_in_portions() {
    [true, false].into_iter().for_each(comes_and_leaves_in_portions);
}

fn comes_and_leaves_in_portions(keep_view: bool) {
    let keys = TestKeys::new(5, 2);
    let genesis = genesis(&keys);
    let mut everything = genesis.clone();
    everything.set_here(map(0..SITES));
    let mut w = Machine::new(everything);
    let mut p = in_portions(part(&genesis, &[0, 1]), 2, 1, keep_view);
    let mut b = EntryBuilder::new(&keys, 0);
    let step = |p: &mut Machine, w: &mut Machine, f: u64, e: Option<SignedEntry>| {
        for m in [w, p] {
            e.iter().for_each(|e| m.source.add(e.clone()));
            m.to(f);
        }
    };
    (1..=120).for_each(|f| step(&mut p, &mut w, f, None));
    p.r.arrive(w.r.cells_at(Frame(104), &cells(4)).expect("a kept state")).expect("kept");
    // Something late in another place: this one is put in again, and still waits.
    let counts: Vec<usize> = (121..=124)
        .map(|f| {
            let late = (f == 122).then(|| push(&mut b, 100, brick(0, 2), [30.0, 0.0, 0.0]));
            step(&mut p, &mut w, f, late);
            assert!(p.world().store().exists(brick(4, 0)), "the world has it at once");
            site_of(&p, 4)
        })
        .collect();
    assert_eq!(counts, [2, 4, 5, 5]);
    // It leaves one by one. On the way it is back: those that were still seen never left.
    p.r.let_go(cells(4).into_iter().map(|(c, k)| (c, k.within)));
    let counts: Vec<usize> = (125..=126)
        .map(|f| {
            step(&mut p, &mut w, f, None);
            assert!(!p.world().store().exists(brick(4, 0)), "the world lacks it at once");
            site_of(&p, 4)
        })
        .collect();
    assert_eq!(counts, [4, 3]);
    let left = ids(&p);
    p.r.arrive(w.r.cells_at(Frame(120), &cells(4)).expect("a kept state")).expect("kept");
    for (f, n) in [(127, 5), (128, 5)] {
        step(&mut p, &mut w, f, None);
        assert!(left.is_subset(&ids(&p)), "frame {f}");
        assert_eq!(site_of(&p, 4), n, "frame {f}");
    }
    // Pushed as it comes, it is seen at once.
    p.r.let_go(cells(4).into_iter().map(|(c, k)| (c, k.within)));
    (129..=136).for_each(|f| step(&mut p, &mut w, f, None));
    assert_eq!(site_of(&p, 4), 0);
    p.r.arrive(w.r.cells_at(Frame(128), &cells(4)).expect("a kept state")).expect("kept");
    step(&mut p, &mut w, 137, None);
    let missing = (0..HIGH).map(|n| brick(4, n)).filter(|x| !ids(&p).contains(x)).collect::<Vec<_>>();
    assert_eq!(missing.len(), 3);
    let hit = push(&mut b, 137, missing[2], [40.0, 0.0, 0.0]);
    step(&mut p, &mut w, 138, Some(hit));
    assert!(ids(&p).contains(&missing[2]), "it moves");
    assert_eq!((p.r.most_waited(), w.r.most_waited()), (5, 0));
}

/// What is back before its turn to go came waits as any other: it moves in the next view if it is pushed, and if it leaves again
/// it goes in portions.
#[test]
fn what_comes_back_while_it_waits_to_go_waits_as_any_other() {
    for keep_view in [true, false] {
        let keys = TestKeys::new(5, 2);
        let genesis = genesis(&keys);
        let mut everything = genesis.clone();
        everything.set_here(map(0..SITES));
        let (mut w, mut p) = (Machine::new(everything), in_portions(part(&genesis, &[0, 1]), 1, 1, keep_view));
        let mut b = EntryBuilder::new(&keys, 0);
        [&mut w, &mut p].into_iter().for_each(|m| m.to(120));
        let mut steps = |p: &mut Machine, frames: std::ops::RangeInclusive<u64>| -> Vec<usize> {
            frames
                .map(|f| {
                    [&mut w, &mut *p].into_iter().for_each(|m| m.to(f));
                    site_of(p, 4)
                })
                .collect()
        };
        let away = |p: &mut Machine| p.r.let_go(cells(4).into_iter().map(|(c, k)| (c, k.within)));
        let kept = {
            let mut all = genesis.clone();
            all.set_here(map(0..SITES));
            let mut m = Machine::new(all);
            m.to(126);
            m.r.cells_at(Frame(120), &cells(4)).expect("a kept state")
        };
        p.r.arrive(kept.clone()).expect("kept");
        assert_eq!(steps(&mut p, 121..=125), [1, 2, 3, 4, 5]);
        away(&mut p);
        assert_eq!(steps(&mut p, 126..=126), [4]);
        p.r.arrive(kept.clone()).expect("kept");
        assert_eq!(steps(&mut p, 127..=127), [5], "four of them wait, and are seen");
        away(&mut p);
        assert_eq!(steps(&mut p, 128..=129), [4, 3], "away again: in portions");
        p.r.arrive(kept).expect("kept");
        assert_eq!(steps(&mut p, 130..=131), [4, 5]);
        let at = |p: &Machine, n: u128| p.r.view().object(brick(4, n)).expect("in the view").pos;
        let before: Vec<Pos> = (0..HIGH).map(|n| at(&p, n)).collect();
        (0..HIGH).for_each(|n| p.source.add(push(&mut b, 131, brick(4, n), [40.0, 0.0, 0.0])));
        steps(&mut p, 132..=132);
        for n in 0..HIGH {
            let now = p.world().store().world_transform(brick(4, n)).expect("a place").pos;
            assert_eq!(at(&p, n), now, "brick {n}, {keep_view}");
            assert_ne!(now, before[n as usize], "brick {n} was pushed");
        }
    }
}

/// What was moved elsewhere while it was away, and is back before its turn to go came, is seen where it was until its turn. That is no
/// correction, also where a late entry makes the last view's frame be stepped again.
#[test]
fn what_is_back_in_another_place_and_waits_is_no_correction() {
    let keys = TestKeys::new(5, 2);
    let mut genesis = genesis(&keys);
    let stands = |n: u128, y: f64| Transform::at(pos(middle(4) + 2.0 + n as f64, y, 20.0));
    let posts: Vec<ObjectId> = (0..8).map(|n| oid(700 + n)).collect();
    for (n, id) in (0..).zip(&posts) {
        genesis.create(*id, None, keys.key(0), GENESIS).expect("made");
        genesis.insert(*id, stands(n, 1.0)).expect("placed");
        genesis.insert(*id, RigidBody::STATIC_DEFAULT).expect("a body");
        genesis.insert(*id, cuboid([0.25; 3])).expect("a shape");
    }
    let mut everything = genesis.clone();
    everything.set_here(map(0..SITES));
    let (mut w, mut p) = (Machine::new(everything), in_portions(part(&genesis, &[0, 1]), 4, 1, true));
    let (mut b, mut other) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let to = |w: &mut Machine, p: &mut Machine, f: u64| [w, p].into_iter().for_each(|m| m.to(f));
    to(&mut w, &mut p, 120);
    p.r.arrive(w.r.cells_at(Frame(104), &cells(4)).expect("a kept state")).expect("kept");
    (121..=125).for_each(|f| to(&mut w, &mut p, f));
    assert!(posts.iter().all(|x| ids(&p).contains(x)));
    p.r.let_go(cells(4).into_iter().map(|(c, k)| (c, k.within)));
    let up = |(n, x): (u128, &ObjectId)| Op::SetRow { id: Target::Existing(*x), row: row(stands(n, 2.0)) };
    let ops = (0..).zip(&posts).map(up).collect();
    let t =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    w.source.add(other.next(Class::Edit, Frame(126), Bytes::from(t.encode())));
    (126..=132).for_each(|f| to(&mut w, &mut p, f));
    p.r.arrive(w.r.cells_at(Frame(128), &cells(4)).expect("a kept state")).expect("kept");
    to(&mut w, &mut p, 133);
    // Those that the view has where they aren't.
    let elsewhere = |p: &Machine| {
        let is = |x: &&ObjectId| {
            let now = p.world().store().world_transform(**x).expect("it is back").pos;
            p.r.view().object(**x).is_some_and(|o| o.pos != now)
        };
        posts.iter().filter(is).count()
    };
    assert!(elsewhere(&p) > 0, "some wait");
    let late = push(&mut b, 132, brick(0, 2), [30.0, 0.0, 0.0]);
    [&mut w, &mut p].into_iter().for_each(|m| m.source.add(late.clone()));
    (134..=138).for_each(|f| to(&mut w, &mut p, f));
    assert_eq!((elsewhere(&p), posts.iter().filter(|x| ids(&p).contains(x)).count()), (0, posts.len()));
}

/// A lamp whose place left keeps its cell until its turn to go, so it doesn't light up again before.
#[test]
fn a_lamp_that_waits_to_go_keeps_its_cell() {
    for keep_view in [true, false] {
        let keys = TestKeys::new(5, 2);
        let mut genesis = genesis(&keys);
        genesis.create(oid(9), None, keys.key(0), GENESIS).expect("made");
        genesis.set_access(oid(9), Access::default()).expect("the settings");
        genesis.set_sim_range(2).expect("a settings object");
        // On a post, in the farthest of the cells of 16 m and with the highest id there: the last of its place to go.
        let lamp = oid(700);
        genesis.create(lamp, None, keys.key(0), GENESIS).expect("made");
        genesis.insert(lamp, Transform::at(pos(middle(4) + 6.0, 1.0, 22.0))).expect("placed");
        genesis.insert(lamp, Light::default()).expect("a lamp");
        let own = [0, 4].into_iter().flat_map(|s| (0..HIGH).map(move |n| brick(s, n)));
        let mut world = genesis.part(own.chain([oid(1), oid(9), lamp])).expect("the same registry");
        world.set_here(map([0, 4]));
        let mut p = in_portions(world, 1, 1, keep_view);
        p.to(1);
        let cell_of = |p: &Machine| p.r.view().places.as_ref().expect("a part").cells.get(&lamp).copied();
        let cell = cell_of(&p).expect("a lamp");
        p.r.let_go(cells(4).into_iter().map(|(c, k)| (c, k.within)));
        for (f, seen) in [(2, 4), (3, 3), (4, 2), (5, 1), (6, 0)] {
            p.to(f);
            assert_eq!((site_of(&p, 4), ids(&p).contains(&lamp)), (seen, true), "frame {f}");
            assert_eq!(cell_of(&p), Some(cell), "frame {f}, {keep_view}");
        }
        p.to(7);
        assert_eq!((ids(&p).contains(&lamp), cell_of(&p)), (false, None));
    }
}

/// Of a lamp the views say which cell it goes by, and share that list until one is in another cell.
#[test]
fn the_view_has_the_cells_of_its_lamps() {
    let keys = TestKeys::new(5, 2);
    let mut genesis = genesis(&keys);
    let k = keys.key(0);
    genesis.create(oid(9), None, k, GENESIS).expect("made");
    genesis.set_access(oid(9), Access::default()).expect("the settings");
    genesis.set_sim_range(2).expect("a settings object");
    let lamp = Light::default();
    genesis.insert(brick(0, 4), lamp).expect("a lamp");
    genesis.insert(brick(1, 4), lamp).expect("a lamp");
    let own = [0, 1].into_iter().flat_map(|s| (0..HIGH).map(move |n| brick(s, n)));
    let mut world = genesis.part(own.chain([oid(1), oid(9)])).expect("the same registry");
    world.set_here(map([0, 1]));
    let mut p = Machine::new(world);
    let me = pos(middle(0), 1.0, 16.0);
    p.r.look_from(me);
    let mut b = EntryBuilder::new(&keys, 0);
    p.to(1);
    let first = p.r.view().places.clone().expect("a part");
    assert_eq!((first.me, first.around, first.ranged), (me, 2, true));
    let cell = |s: u128| (brick(s, 4), p.world().places().cell(brick(s, 4)).expect("a place"));
    assert_eq!(*first.cells, BTreeMap::from([cell(0), cell(1)]));
    // It moves, within its cell.
    p.source.add(push(&mut b, 1, brick(0, 4), [30.0, 0.0, 0.0]));
    p.to(20);
    let now = p.r.view().places.clone().expect("a part");
    assert!(Arc::ptr_eq(&first.cells, &now.cells), "nothing of it changed");
    p.r.let_go(cells(1).into_iter().map(|(c, k)| (c, k.within)));
    p.to(21);
    assert_eq!(p.r.view().places.as_ref().expect("a part").cells.keys().copied().collect::<Vec<_>>(), [brick(0, 4)]);
}

/// What a full place costs the step it arrives in, those in which it comes into the view, and the one in which it goes; and what
/// many lamps at rest cost. Prints, asserts nothing: by hand, in release.
#[test]
#[ignore = "a measurement"]
fn how_long_a_full_place_takes() {
    let keys = TestKeys::new(5, 2);
    let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e3;
    for (things, lamps) in [(0u128, 0u128), (0, 1_000), (0, 4_000), (10_000, 0)] {
        for portion in [None, Some(pe_replica::arriving::PORTION)] {
            let mut g = genesis(&keys);
            let mut fill = |site: u128, count: u128, lamp: bool| {
                for n in 0..count {
                    let id = oid(1_000_000 * (site + 1) + n);
                    let at = pos(middle(site) - 14.0 + 0.28 * (n % 100) as f64, 2.0, 2.0 + 0.28 * (n / 100) as f64);
                    g.create(id, None, keys.key(0), GENESIS).expect("made");
                    g.insert(id, Transform::at(at)).expect("placed");
                    if lamp {
                        g.insert(id, Light { intensity: 1.0, range: 2.0, ..Light::default() }).expect("a lamp");
                    } else {
                        g.insert(id, RigidBody::STATIC_DEFAULT).expect("a body");
                        g.insert(id, cuboid([0.1; 3])).expect("a shape");
                    }
                }
            };
            fill(4, things, false);
            fill(1, lamps, true);
            let mut everything = g.clone();
            everything.set_here(map(0..SITES));
            let mut config =
                ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
            config.on_loop_cap = u64::MAX;
            config.view_portion = portion;
            let own = (0..SITES).filter(|s| *s < 2).flat_map(|s| (0..HIGH).map(move |n| brick(s, n)));
            let own: Vec<_> = own.chain([oid(1)]).chain((0..lamps).map(|n| oid(2_000_000 + n))).collect();
            let mut world = g.part(own).expect("the same registry");
            world.set_here(map([0, 1]));
            let r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
            let (mut p, mut w) = (Machine { r, source: Source::default() }, Machine::new(everything));
            p.r.look_from(pos(middle(0), 1.0, 16.0));
            p.to(40);
            w.to(40);
            let step = |p: &mut Machine, f: u64| {
                let t = std::time::Instant::now();
                p.to(f);
                ms(t)
            };
            let mut rest: Vec<f64> = (41..=100).map(|f| step(&mut p, f)).collect();
            rest.sort_by(f64::total_cmp);
            let mut line = format!("{things} things, {lamps} lamps, {portion:?}: at rest {:.3} ms", rest[30]);
            if things > 0 {
                w.to(100);
                let a = w.r.cells_at(Frame(96), &cells(4)).expect("a kept state");
                p.r.arrive(a).expect("kept");
                let came: Vec<String> = (101..=130).map(|f| format!("{:.2}", step(&mut p, f))).collect();
                p.r.let_go(cells(4).into_iter().map(|(c, k)| (c, k.within)));
                let went: Vec<String> = (131..=190).map(|f| format!("{:.2}", step(&mut p, f))).collect();
                line +=
                    &format!("; comes {}; goes {}; most waited {}", came.join(" "), went.join(" "), p.r.most_waited());
            }
            println!("{line}");
        }
    }
}

/// After a full place came, a thread hashes it: whoever asks next which things lie in a cell doesn't, in their step. Red without
/// that thread.
#[test]
fn a_full_place_is_hashed_beside_the_steps() {
    const THINGS: u128 = 300;
    let keys = TestKeys::new(5, 2);
    let mut g = genesis(&keys);
    for n in 0..THINGS {
        let id = oid(5_000_000 + n);
        let at = pos(middle(3) - 14.0 + 0.28 * (n % 100) as f64, 2.0, 2.0 + 0.28 * (n / 100) as f64);
        g.create(id, None, keys.key(0), GENESIS).expect("made");
        g.insert(id, Transform::at(at)).expect("placed");
        g.insert(id, RigidBody::STATIC_DEFAULT).expect("a body");
        g.insert(id, cuboid([0.1; 3])).expect("a shape");
    }
    let mut everything = g.clone();
    everything.set_here(map(0..SITES));
    let mut p = Machine::new(part(&g, &[0, 1]));
    p.r = p.r.with_sig_thread(None);
    let mut w = Machine::new(everything);
    [&mut p, &mut w].into_iter().for_each(|m| (1..=10).for_each(|f| m.to(f)));
    p.r.finish_sig_roots();
    p.r.arrive(w.r.cells_at(Frame(8), &cells(3)).expect("a kept state")).expect("kept");
    p.to(11);
    p.r.finish_sig_roots();
    let of: Vec<_> = cells(3).into_iter().map(|(c, k)| (c, k.within)).collect();
    let before = pe_seams::trie::nodes_hashed();
    assert!(p.world().things_in(&of).len() >= THINGS as usize);
    let hashed = pe_seams::trie::nodes_hashed() - before;
    assert!(hashed < 30, "{hashed} nodes hashed for a question about {THINGS} things");
}

/// Lies near the border to the third site, and another one, which is pushed over that border 5 cm beside it.
const LIES: u128 = 50;
const SLIDES: u128 = 51;

/// Two machines: one with everything, and one that let the third site go once all of it was at rest, so that what lies near it is no guess. Then a
/// crate slides over that border, past another one, up to the first frame at which it is over there, the physics has the two near each other and they
/// don't touch. `held`: another push stops it for whoever has everything, and the other one never hears of that.
fn past_what_lies_there(held: bool) -> (Machine, Machine) {
    let keys = TestKeys::new(5, 2);
    let mut genesis = genesis(&keys);
    for (id, x, z) in [(LIES, 63.5, 10.0), (SLIDES, 62.0, 10.55)] {
        genesis.create(oid(id), None, keys.key(0), GENESIS).expect("made");
        genesis.insert(oid(id), Transform::at(pos(x, 0.25, z))).expect("placed");
        genesis.insert(oid(id), dynamic()).expect("a body");
        genesis.insert(oid(id), cuboid([0.25; 3])).expect("a shape");
    }
    genesis.set_here(map(0..SITES));
    let (mut w, mut p) = (Machine::new(genesis.clone()), Machine::new(genesis));
    let mut b = EntryBuilder::new(&keys, 0);
    let pushed = push(&mut b, 125, oid(SLIDES), [130.0, 0.0, 0.0]);
    [&mut w, &mut p].into_iter().for_each(|m| m.source.add(pushed.clone()));
    if held {
        w.source.add(push(&mut b, 125, oid(SLIDES), [-130.0, 0.0, 0.0]));
    }
    [&mut w, &mut p].into_iter().for_each(|m| (1..=120).for_each(|f| m.to(f)));
    p.r.let_go(cells(2).into_iter().map(|(c, k)| (c, k.within)));
    let there = cells(2)[1].0;
    let (near, touches) = (false, true);
    for f in 121..=240u64 {
        [&mut w, &mut p].into_iter().for_each(|m| m.to(f));
        let open = |x: u128| p.world().open().things.contains_key(&oid(x));
        assert!(!open(LIES), "frame {f}: nothing touched it, and it rests");
        assert!(!p.world().here().has(&there), "frame {f}: that place went");
        let with = |only: bool| p.r.physics().group_of(&[oid(SLIDES)], only).expect("a body").0.contains(&oid(LIES));
        let over = p.world().places().cell(oid(SLIDES)).is_some_and(|c| c.c[0] == there.c[0]);
        if over && open(SLIDES) && with(near) && !with(touches) {
            return (w, p);
        }
    }
    panic!("it slides past the other one, over the border, without a touch");
}

/// Where a crate is, how fast, and whether it is awake.
fn state(m: &Machine, x: u128) -> impl PartialEq + std::fmt::Debug + use<> {
    let ph = m.r.physics();
    (ph.pose(oid(x)).ok(), ph.velocity(oid(x)).ok(), ph.is_awake(oid(x)).ok())
}

/// A crate is pushed over the border into a place that isn't here, past another one that lies 5 cm beside its way: it is a guess, and the other
/// one isn't, for they never touch. But to the physics the two are near each other. The place comes in all the same, and both are what they are
/// for everybody. Red with only the guess taken out, which is refused as the other one is near it: then the place never comes in.
#[test]
fn a_place_comes_in_beside_what_only_lies_near_a_guess() {
    let (mut w, mut p) = past_what_lies_there(false);
    let f = p.r.frame();
    let a = w.r.cells_at(f, &cells(2)).expect("a kept state");
    assert!(a.ids.contains(&oid(SLIDES)), "{f:?}");
    p.r.arrive(a).expect("a kept state");
    [&mut w, &mut p].into_iter().for_each(|m| m.to(f.0 + 80));
    for x in [LIES, SLIDES] {
        assert!(p.r.physics().has_body(oid(x)));
        assert_eq!(state(&p, x), state(&w, x), "{x}");
    }
    same("after it", &p, &w, &BTreeSet::from([0, 1, 2]));
}

/// The same with a guess that isn't true: the crate that slid over the border here was held up elsewhere, by an action that this machine lacks. So
/// what comes doesn't have it, and it goes, though the other one is near it and stays. That one is no guess for it. Red as before.
#[test]
fn a_guess_that_was_never_there_goes_from_beside_what_stays() {
    let (mut w, mut p) = past_what_lies_there(true);
    let f = p.r.frame();
    let a = w.r.cells_at(f, &cells(2)).expect("a kept state");
    assert!(!a.ids.contains(&oid(SLIDES)), "{f:?}: for the others it never came there");
    p.r.arrive(a).expect("a kept state");
    [&mut w, &mut p].into_iter().for_each(|m| m.to(f.0 + 80));
    assert!(!p.world().store().exists(oid(SLIDES)) && !p.r.physics().has_body(oid(SLIDES)));
    assert_eq!(state(&p, LIES), state(&w, LIES));
    // For the others it still is where it came from: that place is in doubt now, no other one, and once it comes anew all is as it is for them.
    let doubt: Vec<_> = p.world().open().cells.keys().copied().collect();
    assert_eq!(doubt, [cells(1)[1].0]);
    let f = p.r.frame();
    p.r.arrive(w.r.cells_at(f, &cells(1)).expect("a kept state")).expect("a kept state");
    [&mut w, &mut p].into_iter().for_each(|m| m.to(f.0 + 40));
    for x in [LIES, SLIDES] {
        assert!(p.r.physics().has_body(oid(x)));
        assert_eq!(state(&p, x), state(&w, x), "{x}");
    }
    same("after both", &p, &w, &BTreeSet::from([0, 1, 2]));
}
